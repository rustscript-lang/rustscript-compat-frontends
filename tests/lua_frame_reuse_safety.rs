//! Semantic safety regressions for frame-local helper/scratch slot reuse.
//!
//! Every case compiles real Lua through `strict_lua_compile_options`,
//! roundtrips the Core `Program` through VMBC (`encode_program` -> `decode_program`),
//! and executes on the real `Vm` + `HostFunctionRegistry` + `LuaCollection`
//! under both normal execution and `fuel = 1` stepping.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use pd_vm_compat_frontends::{
    LuaCollection, install_lua_runtime, register_lua_hosts, strict_lua_compile_options,
};
use vm::{HostFunctionRegistry, JitConfig, Value, Vm, VmStatus, compile_source_file_with_options};

fn exclusive_dir(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let root = std::env::var_os("TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    loop {
        let ticket = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = root.join(format!("{label}-{}-{ticket}", std::process::id()));
        match std::fs::create_dir(&dir) {
            Ok(()) => return dir,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => panic!("claim {label} dir: {error}"),
        }
    }
}

fn compile_roundtrip_vmbc(name: &str, source: &str) -> vm::Program {
    let dir = exclusive_dir("lua-frame-reuse");
    let path = dir.join(name);
    std::fs::write(&path, source).expect("write lua source");
    let compiled = compile_source_file_with_options(
        &path,
        strict_lua_compile_options().expect("strict options"),
    )
    .unwrap_or_else(|error| panic!("{name} failed to compile through SourcePlugin: {error}"));
    let wire = vm::vmbc::encode_program(&compiled.program)
        .unwrap_or_else(|error| panic!("{name} VMBC encode failed: {error}"));
    vm::vmbc::decode_program(&wire)
        .unwrap_or_else(|error| panic!("{name} VMBC decode failed: {error}"))
}

fn execute_program(name: &str, program: vm::Program, fuel_per_slice: Option<u64>) -> Vec<Value> {
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("register lua hosts");
    let mut vm = Vm::new_with_jit_config(
        program,
        JitConfig {
            enabled: false,
            ..Default::default()
        },
    );
    let imports = vm.program().imports.clone();
    let schemas = vm.program().host_import_schemas().to_vec();
    let plan = registry
        .prepare_shared_plan_with_schemas(&imports, &schemas)
        .unwrap_or_else(|error| panic!("{name} exact bind plan: {error}"));
    registry
        .bind_vm_with_plan(&mut vm, &plan)
        .unwrap_or_else(|error| panic!("{name} exact bind: {error}"));
    let status = match fuel_per_slice {
        None => LuaCollection::run_vm(&mut vm, None)
            .unwrap_or_else(|error| panic!("{name} run failed: {error}")),
        Some(slice) => {
            install_lua_runtime(&mut vm, LuaCollection::Enabled).expect("install lua runtime");
            vm.set_fuel_check_interval(1).expect("fuel check interval");
            loop {
                vm.set_fuel(slice);
                match vm
                    .run()
                    .unwrap_or_else(|error| panic!("{name} fuel={slice} run failed: {error}"))
                {
                    VmStatus::Yielded => continue,
                    other => break other,
                }
            }
        }
    };
    assert_eq!(status, VmStatus::Halted, "{name} must halt");
    LuaCollection::product_values(&mut vm)
        .unwrap_or_else(|error| panic!("{name} product projection failed: {error}"))
}

#[test]
fn frame_reuse_direct_recursive_and_mutual_sentinel_isolation_vmbc_and_fuel1() {
    let cases: &[(&str, &str, Vec<Value>)] = &[
        (
            "recursive_sentinel_frames.lua",
            concat!(
                "local function walk(depth, outer_tag)\n",
                "  local sentinel = { id = depth * 100 + outer_tag, inner = { depth = depth } }\n",
                "  if depth == 0 then\n",
                "    collectgarbage('collect')\n",
                "    return sentinel.id, sentinel.inner.depth\n",
                "  end\n",
                "  local sub_id, sub_depth = walk(depth - 1, outer_tag + 7)\n",
                "  assert(sentinel.id == depth * 100 + outer_tag)\n",
                "  assert(sentinel.inner.depth == depth)\n",
                "  return sentinel.id + sub_id, sub_depth + sentinel.inner.depth\n",
                "end\n",
                "return walk(4, 3)\n",
            ),
            // depth 4: 403, depth 3: 310, depth 2: 217, depth 1: 124, depth 0: 31 -> sum=1085; depth sum=10
            vec![Value::Float(1085.0), Value::Float(10.0)],
        ),
        (
            "mutual_recursion_sentinels.lua",
            concat!(
                "local even, odd\n",
                "even = function(n, mark)\n",
                "  local box = { kind = 'e', n = n, mark = mark }\n",
                "  if n == 0 then return box.n + box.mark, box.kind == 'e' end\n",
                "  local s, ok = odd(n - 1, mark + 10)\n",
                "  assert(box.kind == 'e' and box.n == n and box.mark == mark)\n",
                "  return s + box.n, ok\n",
                "end\n",
                "odd = function(n, mark)\n",
                "  local box = { kind = 'o', n = n, mark = mark }\n",
                "  collectgarbage('collect')\n",
                "  local s, ok = even(n - 1, mark + 20)\n",
                "  assert(box.kind == 'o' and box.n == n and box.mark == mark)\n",
                "  return s + box.n * 2, ok\n",
                "end\n",
                "return even(4, 1)\n",
            ),
            // marks: e(4,1)->o(3,11)->e(2,31)->o(1,41)->e(0,61) => base 61
            // returns: 61 + 1*2 + 2 + 3*2 + 4 = 75
            vec![Value::Float(75.0), Value::Bool(true)],
        ),
    ];

    for (name, source, expected) in cases {
        let program = compile_roundtrip_vmbc(name, source);
        let default_out = execute_program(name, program.clone(), None);
        assert_eq!(default_out, *expected, "{name} default fuel mismatch");
        let fuel1_out = execute_program(name, program, Some(1));
        assert_eq!(fuel1_out, *expected, "{name} fuel=1 mismatch");
    }
}

#[test]
fn frame_reuse_nested_metamethod_reentry_and_closure_gc_vmbc_and_fuel1() {
    let cases: &[(&str, &str, Vec<Value>)] = &[
        (
            "nested_index_newindex_call_reentry.lua",
            concat!(
                "local log = {}\n",
                "local inner_box = { base = 100 }\n",
                "setmetatable(inner_box, {\n",
                "  __index = function(self, k)\n",
                "    local local_sentinel = { tag = 'inner_get', k = k }\n",
                "    collectgarbage('collect')\n",
                "    assert(local_sentinel.tag == 'inner_get' and local_sentinel.k == k)\n",
                "    return self.base + 5\n",
                "  end,\n",
                "  __newindex = function(self, k, v)\n",
                "    local local_sentinel = { tag = 'inner_set', v = v }\n",
                "    collectgarbage('collect')\n",
                "    assert(local_sentinel.tag == 'inner_set' and local_sentinel.v == v)\n",
                "    rawset(self, k, v + 1)\n",
                "  end,\n",
                "  __call = function(self, x)\n",
                "    local local_sentinel = { tag = 'inner_call', x = x }\n",
                "    collectgarbage('collect')\n",
                "    assert(local_sentinel.tag == 'inner_call' and local_sentinel.x == x)\n",
                "    return self.base + x\n",
                "  end,\n",
                "})\n",
                "local outer_box = { name = 'outer' }\n",
                "setmetatable(outer_box, {\n",
                "  __index = function(self, k)\n",
                "    local keep = { tag = 'outer_get', key = k }\n",
                "    local v = inner_box.missing\n",
                "    inner_box.written = v\n",
                "    local called = inner_box(7)\n",
                "    assert(keep.tag == 'outer_get' and keep.key == k and self.name == 'outer')\n",
                "    return v + rawget(inner_box, 'written') + called\n",
                "  end,\n",
                "  __call = function(self, a)\n",
                "    local keep = { tag = 'outer_call', a = a }\n",
                "    local r = self.trigger\n",
                "    assert(keep.tag == 'outer_call' and keep.a == a)\n",
                "    return r + a\n",
                "  end,\n",
                "})\n",
                "-- v=105, written=106, called=107 => r=318, r+2=320\n",
                "return outer_box(2)\n",
            ),
            vec![Value::Float(320.0)],
        ),
        (
            "closure_capture_pcall_gc_sentinel.lua",
            concat!(
                "local weak = setmetatable({}, { __mode = 'v' })\n",
                "local function make_pair(seed)\n",
                "  local held = { tag = seed, child = { n = seed + 1 } }\n",
                "  weak.held = held\n",
                "  local orphan = { tag = 999 }\n",
                "  weak.orphan = orphan\n",
                "  orphan = nil\n",
                "  local function read()\n",
                "    collectgarbage('collect')\n",
                "    return held.tag, held.child.n\n",
                "  end\n",
                "  return read\n",
                "end\n",
                "local reader = make_pair(41)\n",
                "local ok1, a, b = pcall(reader)\n",
                "local ok2, err = pcall(function()\n",
                "  local e = { code = 77 }\n",
                "  error(e)\n",
                "end)\n",
                "local orphan_gone = weak.orphan == nil\n",
                "local held_alive = weak.held ~= nil\n",
                "reader = nil\n",
                "collectgarbage('collect')\n",
                "collectgarbage('collect')\n",
                "local held_cleared = weak.held == nil\n",
                "return ok1, a, b, ok2, err.code, orphan_gone, held_alive, held_cleared\n",
            ),
            vec![
                Value::Bool(true),
                Value::Float(41.0),
                Value::Float(42.0),
                Value::Bool(false),
                Value::Float(77.0),
                Value::Bool(true),
                Value::Bool(true),
                Value::Bool(true),
            ],
        ),
        (
            "eq_metamethod_generic_for_return_and_error_dispatch.lua",
            concat!(
                "local eq_calls = 0\n",
                "local mt = {\n",
                "  __eq = function(a, b)\n",
                "    eq_calls = eq_calls + 1\n",
                "    if a.boom or b.boom then\n",
                "      error('eq_boom')\n",
                "    end\n",
                "    if a.nested and b.nested then\n",
                "      return a.nested == b.nested\n",
                "    end\n",
                "    return a.id == b.id\n",
                "  end,\n",
                "}\n",
                "local inner1 = setmetatable({ id = 7 }, mt)\n",
                "local inner2 = setmetatable({ id = 7 }, mt)\n",
                "local outer1 = setmetatable({ nested = inner1 }, mt)\n",
                "local outer2 = setmetatable({ nested = inner2 }, mt)\n",
                "local bad = setmetatable({ boom = true }, mt)\n",
                "local eq_same = (outer1 == outer2)\n",
                "local ne_same = (outer1 ~= outer2)\n",
                "local eq_ok, eq_err = pcall(function() return bad == outer1 end)\n",
                "local function make_iter(limit)\n",
                "  local function step(st, ctrl)\n",
                "    local next_i = (ctrl or 0) + 1\n",
                "    if next_i > st.limit then\n",
                "      return\n",
                "    end\n",
                "    return next_i, next_i * 10\n",
                "  end\n",
                "  return step, { limit = limit }, nil\n",
                "end\n",
                "local sum = 0\n",
                "for k, v in make_iter(3) do\n",
                "  sum = sum + k + v\n",
                "end\n",
                "local function empty_ret() return end\n",
                "local function one_ret(x) return x + 2 end\n",
                "local er = empty_ret()\n",
                "local orv = one_ret(5)\n",
                "return eq_same, ne_same, eq_calls, eq_ok, sum, er == nil, orv\n",
            ),
            vec![
                Value::Bool(true),
                Value::Bool(false),
                Value::Float(5.0),
                Value::Bool(false),
                Value::Float(66.0),
                Value::Bool(true),
                Value::Float(7.0),
            ],
        ),
    ];

    for (name, source, expected) in cases {
        let program = compile_roundtrip_vmbc(name, source);
        let default_out = execute_program(name, program.clone(), None);
        assert_eq!(default_out, *expected, "{name} default fuel mismatch");
        let fuel1_out = execute_program(name, program, Some(1));
        assert_eq!(fuel1_out, *expected, "{name} fuel=1 mismatch");
    }
}
