//! Production Lua standard-library families on the strict SourcePlugin and Core VM.
//!
//! Every library function is installed as a real Lua closure in `_ENV` (or its
//! library table) on the one execution-scope `LuaHeap`, so aliasing, shadowing,
//! `type(...) == 'function'`, and `pcall`/`xpcall` error completions work
//! uniformly without source-spelling interception.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use pd_vm_compat_frontends::{LuaCollection, register_lua_hosts, strict_lua_compile_options};
use vm::{HostFunctionRegistry, Value, Vm, VmStatus, compile_source_file_with_options};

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

fn run_chunk(name: &str, source: &str) -> Result<Vec<Value>, vm::VmError> {
    let dir = exclusive_dir("lua-stdlib-production");
    let path = dir.join(name);
    std::fs::write(&path, source).expect("write lua source");
    let compiled = compile_source_file_with_options(
        &path,
        strict_lua_compile_options().expect("strict options"),
    )
    .unwrap_or_else(|error| panic!("{name} failed to compile through SourcePlugin: {error}"));
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("register lua hosts");
    let mut vm = Vm::new(compiled.program);
    let imports = vm.program().imports.clone();
    let schemas = vm.program().host_import_schemas().to_vec();
    let plan = registry
        .prepare_shared_plan_with_schemas(&imports, &schemas)
        .unwrap_or_else(|error| panic!("{name} exact bind plan: {error}"));
    registry
        .bind_vm_with_plan(&mut vm, &plan)
        .unwrap_or_else(|error| panic!("{name} exact bind: {error}"));
    let status = LuaCollection::run_vm(&mut vm, None)?;
    assert_eq!(status, VmStatus::Halted, "{name} must halt");
    LuaCollection::product_values(&mut vm)
}

fn values(name: &str, source: &str) -> Vec<Value> {
    run_chunk(name, source).unwrap_or_else(|error| panic!("{name} failed: {error}"))
}

fn guest_error(name: &str, source: &str) -> String {
    let error = run_chunk(name, source).expect_err(name);
    assert_eq!(
        LuaCollection::fault_class(&error),
        "guest",
        "{name}: {error}"
    );
    error.to_string()
}

#[derive(Debug, PartialEq)]
enum OracleVal {
    Nil,
    Bool(bool),
    NumBits(u64),
    Nan,
    Bytes(Vec<u8>),
}

fn value_to_oracle(value: &Value) -> OracleVal {
    match value {
        Value::Null => OracleVal::Nil,
        Value::Bool(b) => OracleVal::Bool(*b),
        Value::Float(f) => {
            if f.is_nan() {
                OracleVal::Nan
            } else {
                OracleVal::NumBits(f.to_bits())
            }
        }
        Value::Bytes(bytes) => OracleVal::Bytes(bytes.as_slice().to_vec()),
        Value::String(s) => OracleVal::Bytes(s.as_bytes().to_vec()),
        other => panic!("unexpected product value for oracle comparison: {other:?}"),
    }
}

const LUAJIT_WRAPPER: &str = r#"local _loadfile = loadfile
local _write = io.write
local _stderr = io.stderr
local _exit = os.exit
local _type = type
local _tostring = tostring
local _select = select
local _format = string.format
local _byte = string.byte
local _huge = math.huge

local fn, err = _loadfile(arg[1])
if not fn then
  _stderr:write(_tostring(err))
  _exit(2)
end
local function pack(...)
  return { n = _select('#', ...), ... }
end
local r = pack(fn())
_write('OK\n', _tostring(r.n), '\n')
for i = 1, r.n do
  local v = r[i]
  local t = _type(v)
  if t == 'nil' then
    _write('N\n')
  elseif t == 'boolean' then
    _write('B ', v and '1' or '0', '\n')
  elseif t == 'number' then
    if v ~= v then
      _write('D nan\n')
    elseif v == 0 and 1 / v < 0 then
      _write('D -0\n')
    elseif v == _huge then
      _write('D inf\n')
    elseif v == -_huge then
      _write('D -inf\n')
    else
      _write(_format('D %.17g\n', v))
    end
  elseif t == 'string' then
    _write('S ', _tostring(#v))
    for j = 1, #v do
      _write(' ', _tostring(_byte(v, j)))
    end
    _write('\n')
  else
    _stderr:write('unsupported oracle type: ' .. t)
    _exit(3)
  end
end
"#;

fn run_luajit_oracle(name: &str, source: &str) -> Option<Result<Vec<OracleVal>, String>> {
    let oracle = match std::env::var("LUAJIT_ORACLE") {
        Ok(path) if !path.is_empty() => path,
        _ => {
            assert!(
                !matches!(std::env::var("LUAJIT_ORACLE_REQUIRED").as_deref(), Ok("1")),
                "LUAJIT_ORACLE is unset while LUAJIT_ORACLE_REQUIRED=1"
            );
            return None;
        }
    };
    let dir = exclusive_dir("lua-stdlib-oracle");
    let chunk_path = dir.join(name);
    std::fs::write(&chunk_path, source).expect("write oracle chunk");
    let wrapper_path = dir.join("wrapper.lua");
    let wrapper = LUAJIT_WRAPPER;
    std::fs::write(&wrapper_path, wrapper).expect("write oracle wrapper");
    let output = Command::new(&oracle)
        .arg("-joff")
        .arg(&wrapper_path)
        .arg(&chunk_path)
        .output()
        .unwrap_or_else(|error| panic!("failed to spawn LUAJIT_ORACLE {oracle}: {error}"));
    if !output.status.success() {
        return Some(Err(String::from_utf8_lossy(&output.stderr).into_owned()));
    }
    let stdout = String::from_utf8(output.stdout).expect("oracle stdout utf8");
    let mut lines = stdout.lines();
    assert_eq!(
        lines.next(),
        Some("OK"),
        "oracle header for {name}: {stdout}"
    );
    let count: usize = lines
        .next()
        .expect("oracle count")
        .parse()
        .expect("oracle count usize");
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let line = lines.next().expect("oracle value line");
        if line == "N" {
            out.push(OracleVal::Nil);
        } else if let Some(rest) = line.strip_prefix("B ") {
            out.push(OracleVal::Bool(rest == "1"));
        } else if let Some(rest) = line.strip_prefix("D ") {
            let val = match rest {
                "nan" => OracleVal::Nan,
                "-0" => OracleVal::NumBits((-0.0f64).to_bits()),
                "inf" => OracleVal::NumBits(f64::INFINITY.to_bits()),
                "-inf" => OracleVal::NumBits(f64::NEG_INFINITY.to_bits()),
                other => OracleVal::NumBits(other.parse::<f64>().expect("oracle float").to_bits()),
            };
            out.push(val);
        } else if let Some(rest) = line.strip_prefix("S ") {
            let mut parts = rest.split_whitespace();
            let len: usize = parts.next().expect("len").parse().expect("len usize");
            let bytes: Vec<u8> = parts.map(|p| p.parse::<u8>().expect("byte")).collect();
            assert_eq!(bytes.len(), len);
            out.push(OracleVal::Bytes(bytes));
        } else {
            panic!("unexpected oracle line for {name}: {line}");
        }
    }
    Some(Ok(out))
}

fn assert_matches_oracle(name: &str, source: &str) -> Vec<Value> {
    let actual = values(name, source);
    if let Some(expected) = run_luajit_oracle(name, source) {
        let expected = expected.unwrap_or_else(|err| panic!("oracle failed for {name}: {err}"));
        let actual_oracle: Vec<OracleVal> = actual.iter().map(value_to_oracle).collect();
        assert_eq!(actual_oracle, expected, "oracle mismatch for {name}");
    }
    actual
}

fn assert_guest_error_matches_oracle(name: &str, source: &str) -> String {
    let actual = guest_error(name, source);
    if let Some(oracle) = run_luajit_oracle(name, source) {
        assert!(
            oracle.is_err(),
            "oracle succeeded for {name} where product raised guest error: {actual}"
        );
    }
    actual
}

fn fixture_source(rel: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/stdlib_require")
        .join(rel);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("read fixture {}: {err}", path.display()))
}

fn assert_fixture_matches_oracle(rel: &str) {
    let source = fixture_source(rel);
    let name = rel.replace('/', "__");
    let _ = assert_matches_oracle(&name, &source);
}

fn assert_fixture_error_matches_oracle(rel: &str, expected_substring: &str) {
    let source = fixture_source(rel);
    let name = rel.replace('/', "__");
    let msg = assert_guest_error_matches_oracle(&name, &source);
    assert!(
        msg.contains(expected_substring),
        "expected guest error for {rel} to contain {expected_substring:?}, got: {msg}"
    );
}

#[test]
fn original_four_call_corpus_dependencies_pass_unchanged() {
    let dynamic_callee = concat!(
        "-- Callee expression comes from a local, a parameter, a field, or a returned closure.\n",
        "-- The log is produced by those evaluations, not by parsing the source text.\n\n",
        "local log = {}\n",
        "local function mark(tag)\n",
        "  log[#log + 1] = tag\n",
        "end\n\n",
        "local function local_body(x)\n",
        "  mark(\"ran-local\")\n",
        "  return x + 1\n",
        "end\n\n",
        "local function call_param(f, x)\n",
        "  mark(\"enter-param\")\n",
        "  return f(x)\n",
        "end\n\n",
        "local function produce_param()\n",
        "  mark(\"eval-param\")\n",
        "  return function(x)\n",
        "    mark(\"ran-param\")\n",
        "    return x + 2\n",
        "  end\n",
        "end\n\n",
        "local box = {\n",
        "  fn = function(x)\n",
        "    mark(\"ran-field\")\n",
        "    return x + 3\n",
        "  end,\n",
        "}\n\n",
        "local function field_receiver()\n",
        "  mark(\"eval-field-recv\")\n",
        "  return box\n",
        "end\n\n",
        "local function produce_return()\n",
        "  mark(\"eval-return\")\n",
        "  return function(x)\n",
        "    mark(\"ran-return\")\n",
        "    return x + 4\n",
        "  end\n",
        "end\n\n",
        "local a = local_body(10)\n",
        "local b = call_param(produce_param(), 20)\n",
        "local c = field_receiver().fn(30)\n",
        "local d = produce_return()(40)\n\n",
        "assert(a == 11)\n",
        "assert(b == 22)\n",
        "assert(c == 33)\n",
        "assert(d == 44)\n",
        "assert(#log == 8)\n",
        "return a, b, c, d, table.concat(log, \",\")\n",
    );
    assert_eq!(
        assert_matches_oracle("dynamic_callee_local_param_field_return.lua", dynamic_callee),
        vec![
            Value::Float(11.0),
            Value::Float(22.0),
            Value::Float(33.0),
            Value::Float(44.0),
            Value::bytes(
                b"ran-local,eval-param,enter-param,ran-param,eval-field-recv,ran-field,eval-return,ran-return"
            ),
        ]
    );

    let adjust_parallel = concat!(
        "-- Assignment and table-constructor explists. Only the last call expands.\n",
        "-- A nil inside that expansion is a real hole, and the value after it is stored.\n",
        "-- Length is not the observation.\n\n",
        "local order = {}\n",
        "local function mark(tag)\n",
        "  order[#order + 1] = tag\n",
        "end\n\n",
        "local function multi()\n",
        "  mark(\"multi\")\n",
        "  return 10, nil, 20\n",
        "end\n\n",
        "local function single()\n",
        "  mark(\"single\")\n",
        "  return 7\n",
        "end\n\n",
        "local a, b, c, d = single(), multi()\n",
        "local e, f, g = multi(), single()\n",
        "local t = { single(), multi() }\n",
        "local u = { multi(), single() }\n",
        "local joined = table.concat(order, \",\")\n",
        "assert(joined == \"single,multi,multi,single,single,multi,multi,single\")\n",
        "assert(a == 7 and b == 10 and c == nil and d == 20)\n",
        "assert(e == 10 and f == 7 and g == nil)\n",
        "assert(t[1] == 7 and t[2] == 10 and t[3] == nil and t[4] == 20)\n",
        "assert(u[1] == 10 and u[2] == 7 and u[3] == nil)\n",
        "return a, b, c, d, e, f, g, t[1], t[2], t[3], t[4], u[1], u[2], u[3], joined",
    );
    assert_eq!(
        assert_matches_oracle("adjust_parallel_and_constructor.lua", adjust_parallel),
        vec![
            Value::Float(7.0),
            Value::Float(10.0),
            Value::Null,
            Value::Float(20.0),
            Value::Float(10.0),
            Value::Float(7.0),
            Value::Null,
            Value::Float(7.0),
            Value::Float(10.0),
            Value::Null,
            Value::Float(20.0),
            Value::Float(10.0),
            Value::Float(7.0),
            Value::Null,
            Value::bytes(b"single,multi,multi,single,single,multi,multi,single"),
        ]
    );

    let pcall_success = concat!(
        "-- pcall success keeps every result, including interior nil, raw bytes, and trailing nil.\n\n",
        "local function multi()\n",
        "  return 1, nil, \"\\0\\255\", nil\n",
        "end\n\n",
        "local function widths(...)\n",
        "  return select(\"#\", ...), ...\n",
        "end\n\n",
        "local n, ok, a, b, c, d = widths(pcall(multi))\n",
        "assert(n == 5)\n",
        "assert(ok == true)\n",
        "assert(a == 1 and b == nil and d == nil)\n",
        "assert(type(c) == \"string\" and #c == 2 and string.byte(c, 1) == 0 and string.byte(c, 2) == 255)\n",
        "return ok, a, b, c, d",
    );
    assert_eq!(
        assert_matches_oracle("protected_pcall_success_multi.lua", pcall_success),
        vec![
            Value::Bool(true),
            Value::Float(1.0),
            Value::Null,
            Value::bytes([0, 255]),
            Value::Null,
        ]
    );

    let xpcall_success = concat!(
        "-- Measured on this LuaJIT: xpcall forwards extra arguments, including a nil.\n",
        "-- A successful body does not call the handler. Results after true keep nil and bytes.\n\n",
        "local hcalls = 0\n",
        "local forwarded = -1\n",
        "local function body(...)\n",
        "  forwarded = select(\"#\", ...)\n",
        "  return ...\n",
        "end\n\n",
        "local function handler()\n",
        "  hcalls = hcalls + 1\n",
        "  return \"no\"\n",
        "end\n\n",
        "local function widths(...)\n",
        "  return select(\"#\", ...), ...\n",
        "end\n\n",
        "local width, ok, a, b, c = widths(xpcall(body, handler, 10, nil, \"\\0\\255\"))\n",
        "assert(hcalls == 0)\n",
        "assert(forwarded == 3)\n",
        "assert(width == 4)\n",
        "assert(ok == true)\n",
        "assert(a == 10 and b == nil)\n",
        "assert(type(c) == \"string\" and #c == 2 and string.byte(c, 1) == 0 and string.byte(c, 2) == 255)\n",
        "return hcalls, forwarded, width, ok, a, b, c",
    );
    assert_eq!(
        assert_matches_oracle("protected_xpcall_forward_and_success.lua", xpcall_success),
        vec![
            Value::Float(0.0),
            Value::Float(3.0),
            Value::Float(4.0),
            Value::Bool(true),
            Value::Float(10.0),
            Value::Null,
            Value::bytes([0, 255]),
        ]
    );
}

#[test]
fn raw_ops_family_matches_luajit_oracle() {
    assert_fixture_matches_oracle("raw_ops/rawget_rawset_bypass_meta.lua");
    assert_fixture_matches_oracle("raw_ops/rawequal_bypass_eq_meta.lua");
    assert_fixture_matches_oracle("raw_ops/rawlen_vs_meta_len.lua");
    assert_fixture_matches_oracle("raw_ops/meta_len_error_and_alias.lua");
    assert_fixture_error_matches_oracle("raw_ops/rawset_nil_key_error.lua", "table index is nil");
}

#[test]
fn iterators_family_matches_luajit_oracle() {
    assert_fixture_matches_oracle("iterators/next_empty_and_unordered_set.lua");
    assert_fixture_matches_oracle("iterators/pairs_default_and_meta.lua");
    assert_fixture_matches_oracle("iterators/ipairs_sequence_and_meta.lua");
    assert_fixture_matches_oracle("iterators/alias_and_shadow.lua");
    assert_fixture_matches_oracle("iterators/invalid_next_key_and_bad_arg.lua");
    assert_fixture_error_matches_oracle(
        "iterators/pairs_no_arg_error.lua",
        "bad argument #1 to 'pairs'",
    );
}

#[test]
fn table_lib_family_matches_luajit_oracle() {
    assert_fixture_matches_oracle("table_lib/pack_n_and_holes.lua");
    assert_fixture_matches_oracle("table_lib/unpack_default_range_multi.lua");
    assert_fixture_matches_oracle("table_lib/concat_numbers_bytes_range.lua");
    assert_fixture_error_matches_oracle(
        "table_lib/concat_invalid_value_error.lua",
        "invalid value",
    );
    assert_fixture_matches_oracle("table_lib/insert_remove_sequence.lua");
    assert_fixture_matches_oracle("table_lib/insert_remove_bounds_pcall.lua");
    assert_fixture_matches_oracle("table_lib/maxn_and_move_sequence.lua");
    assert_fixture_matches_oracle("table_lib/sort_default_lt_meta.lua");
    assert_fixture_matches_oracle("table_lib/compare_error_identity.lua");
}

#[test]
fn table_sort_original_record_comparison_budget() {
    let actual = values(
        "count.lua",
        include_str!("fixtures/lua-cpu-profile/count/run.lua"),
    );
    let [Value::Float(count)] = actual.as_slice() else {
        panic!("expected a comparison count, got {actual:?}");
    };
    println!("I1 original records n=200 comparisons={count} budget=4000");
    assert!(
        (1.0..=4000.0).contains(count),
        "200 original records took {count} comparisons (budget 4000)"
    );
}

#[test]
fn table_sort_record_identity_order_and_comparison_growth() {
    let mut over_budget = Vec::new();
    for n in [100_usize, 200, 400] {
        for order in [
            "original",
            "ascending",
            "descending",
            "duplicates",
            "ordered_ties",
        ] {
            let mut ids: Vec<_> = (1..=n).collect();
            if order == "ordered_ties" {
                ids.sort_by_key(|&i| std::cmp::Reverse(i % 5));
            } else if matches!(order, "ascending" | "descending") {
                ids.sort_unstable_by_key(|&i| (std::cmp::Reverse(i % 17), i * 7919 % 1000));
                if order == "descending" {
                    ids.reverse();
                }
            }
            let ids: String = ids.iter().map(|i| format!("{i:03}")).collect();
            let source = r#"
local n, ids, duplicates = @N@, "@IDS@", @DUPLICATES@
local records, live = { outside = 713 }, {}
for i = 1, n do
    local id = tonumber(string.sub(ids, i * 3 - 2, i * 3))
    local weight, value = (id % 17) + 1, (id * 7919) % 1000
    if duplicates then weight, value = id % 5, 0 end
    local record = { id = id, weight = weight, value = value }
    live[id] = record
    records[i] = record
end
local count = 0
local function less(a, b)
    count = count + 1
    if a.weight == b.weight then return a.value < b.value end
    return a.weight > b.weight
end
local alias = records
table.sort(records, less)
local permutation = #alias == n and alias.outside == 713
local ordered = true
for i = 1, n do
    local r = alias[i]
    permutation = permutation and rawequal(r, live[r.id])
    live[r.id] = nil
    if i > 1 then
        local prev = alias[i - 1]
        if prev.weight < r.weight or (prev.weight == r.weight and prev.value > r.value) then
            ordered = false
        end
    end
end
return permutation and next(live) == nil, ordered, count
"#
            .replace("@N@", &n.to_string())
            .replace("@IDS@", &ids)
            .replace(
                "@DUPLICATES@",
                &matches!(order, "duplicates" | "ordered_ties").to_string(),
            );
            let actual = values("record_sort.lua", &source);
            let [Value::Bool(true), Value::Bool(true), Value::Float(count)] = actual.as_slice()
            else {
                panic!("{order} n={n}: expected ordered record identities, got {actual:?}");
            };
            // At most two comparisons per level of a sift, at most n sifts plus
            // a linear bottom-up heap build. A loose structural bound, not a clock.
            let sorted = matches!(order, "ascending" | "ordered_ties");
            let budget = if sorted {
                n - 1
            } else {
                n * (2 * n.ilog2() as usize + 2)
            };
            println!("I1 {order} n={n} comparisons={count} budget={budget}");
            if (sorted && *count != budget as f64)
                || (!sorted && !(1.0..=budget as f64).contains(count))
            {
                over_budget.push((order, n, *count, budget));
            }
        }
    }
    assert!(
        over_budget.is_empty(),
        "comparison budgets exceeded (order, n, actual, budget): {over_budget:?}"
    );
}

#[test]
fn table_sort_first_inversion_enters_heap_immediately() {
    let actual = values(
        "sort-first-inversion.lua",
        r#"
local t = {2, 1, 4, 3}
local calls, first, second = 0, 0, 0
table.sort(t, function(a, b)
    calls = calls + 1
    if calls == 1 then first = a * 10 + b end
    if calls == 2 then second = a * 10 + b end
    if a < b then return 0, false end
    return nil, true
end)
return first, second, table.concat(t, ',')
"#,
    );
    // The first adjacent pair is (1, 2); the original heap's first pair is
    // (1, 3). Continuing the precheck would compare (4, 1) instead.
    assert_eq!(
        actual,
        vec![
            Value::Float(12.0),
            Value::Float(13.0),
            Value::bytes(b"1,2,3,4".to_vec())
        ]
    );
}

#[test]
fn table_sort_precheck_error_keeps_identity_and_allows_reentry() {
    let actual = values(
        "sort-precheck-error.lua",
        r#"
local a, b, c = {k=1}, {k=2}, {k=3}
local t, sentinel = {a, b, c}, {}
local calls = 0
local function cmp(x, y)
    calls = calls + 1
    local inner = {3, 1, 2}
    table.sort(inner)
    collectgarbage('collect')
    assert(table.concat(inner, ',') == '1,2,3')
    if calls == 2 then error(sentinel, 0) end
    return x.k < y.k
end
local ok, err = pcall(table.sort, t, cmp)
local stopped = calls == 2
collectgarbage('collect')
local unchanged = rawequal(t[1], a) and rawequal(t[2], b) and rawequal(t[3], c)
local before = calls
table.sort(t, cmp)
return not ok, rawequal(err, sentinel), stopped, unchanged, calls - before
"#,
    );
    assert_eq!(
        actual,
        vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Float(2.0)
        ]
    );
}

#[test]
fn table_sort_default_and_explicit_nil_use_guest_lt() {
    let actual = assert_matches_oracle(
        "sort-default-nil.lua",
        r#"
local lt_calls = 0
local mt = { __lt = function(a, b)
    lt_calls = lt_calls + 1
    return a.k < b.k
end }
local a = setmetatable({k=1}, mt)
local b = setmetatable({k=2}, mt)
local c = setmetatable({k=3}, mt)
local src = {c, a, b}
local alias = src
local zero_results = select('#', table.sort(src)) == 0
local default_ok = lt_calls > 0 and rawequal(alias[1], a)
    and rawequal(alias[2], b) and rawequal(alias[3], c)
lt_calls = 0
src = {b, c, a}
table.sort(src, nil)
local nil_ok = lt_calls > 0 and rawequal(src[1], a)
    and rawequal(src[2], b) and rawequal(src[3], c)
return zero_results, default_ok, nil_ok
"#,
    );
    assert_eq!(actual, vec![Value::Bool(true); 3]);
}

#[test]
fn table_sort_empty_singleton_and_invalid_comparators() {
    let actual = assert_matches_oracle(
        "sort-small-invalid.lua",
        r#"
local function unexpected() error('comparison on short sequence') end
local rec = {}
local single = {rec}
local empty = {}
table.sort(empty, unexpected)
table.sort(single, unexpected)
local bad_empty, empty_err = pcall(table.sort, empty, false)
local bad_single, single_err = pcall(table.sort, single, 42)
local bad_pair, pair_err = pcall(table.sort, {2, 1}, {})
return next(empty) == nil, #single == 1 and rawequal(single[1], rec),
    not bad_empty and type(empty_err) == 'string',
    not bad_single and type(single_err) == 'string',
    not bad_pair and type(pair_err) == 'string'
"#,
    );
    assert_eq!(actual, vec![Value::Bool(true); 5]);
}

#[test]
fn table_sort_uses_first_result_and_lua_truthiness_from_closures() {
    let actual = assert_matches_oracle(
        "sort-truthiness.lua",
        r#"
local function trial(yes, no)
    local calls = 0
    local function cmp(a, b, extra)
        assert(extra == nil)
        calls = calls + 1
        if a > b then return yes, false end
        return no, true
    end
    local t = {1, 4, 3, 6, 2, 5}
    table.sort(t, cmp)
    return calls > 0 and table.concat(t, ',') == '6,5,4,3,2,1'
end
return trial(0, nil), trial('', false), trial({}, nil)
"#,
    );
    assert_eq!(actual, vec![Value::Bool(true); 3]);
}

#[test]
fn table_sort_error_identity_and_cleanup_survive_nested_sort_and_gc() {
    let actual = assert_matches_oracle(
        "sort-reenter-gc.lua",
        r#"
local sentinel, inner_sentinel = {}, {}
local calls = 0
local function cmp(a, b)
    calls = calls + 1
    collectgarbage('collect')
    if calls == 1 then
        local ok, err = pcall(table.sort, {1, 2, 3}, function()
            collectgarbage('collect')
            error(inner_sentinel, 0)
        end)
        assert(not ok and rawequal(err, inner_sentinel))
        local nested = {4, 1, 3, 2}
        table.sort(nested)
        assert(table.concat(nested, ',') == '1,2,3,4')
    end
    if calls == 4 then error(sentinel, 0) end
    return a.k < b.k
end
local t = {{k=5}, {k=4}, {k=3}, {k=2}, {k=1}}
local ok, err = pcall(table.sort, t, cmp)
local stopped = calls == 4
collectgarbage('collect')
local a, b, c = {k=1}, {k=2}, {k=3}
local subsequent = {c, a, b}
table.sort(subsequent, cmp)
return not ok, rawequal(err, sentinel), stopped,
    rawequal(subsequent[1], a) and rawequal(subsequent[2], b) and rawequal(subsequent[3], c)
"#,
    );
    assert_eq!(actual, vec![Value::Bool(true); 4]);
}

#[test]
fn table_sort_inconsistent_comparator_has_bounded_access() {
    // There is no sorted-order contract for a comparator that forms a cycle.
    // Check termination, the range and the permutation without pinning an order.
    let actual = values(
        "sort-inconsistent.lua",
        r#"
local t = {2, 3, 1, 2, 1, 3, 2, 1, 3, outside = 37}
local calls = 0
local function cyclic(a, b)
    assert(a and b and a >= 1 and a <= 3 and b >= 1 and b <= 3)
    calls = calls + 1
    assert(calls <= 64)
    return a % 3 + 1 == b
end
table.sort(t, cyclic)
local counts = {0, 0, 0}
for i = 1, #t do counts[t[i]] = counts[t[i]] + 1 end
return #t, t.outside, t[0], t[10], counts[1], counts[2], counts[3]
"#,
    );
    assert_eq!(
        actual,
        [9.0, 37.0]
            .map(Value::Float)
            .into_iter()
            .chain([
                Value::Null,
                Value::Null,
                Value::Float(3.0),
                Value::Float(3.0),
                Value::Float(3.0)
            ])
            .collect::<Vec<_>>()
    );
}

#[test]
fn table_sort_default_propagates_lt_callback_errors() {
    // Every element's default-order callback fails, so any comparison raises the
    // original guest error object and stops the sort. Product-only because the
    // pinned oracle's internal comparison pairs are not a stable observable.
    let values = values(
        "sort-boom.lua",
        "local function stamp() error(\"boom-sort\", 0) end\n\
         local mt = { __lt = stamp }\n\
         local t = { setmetatable({ n = 1 }, mt), setmetatable({ n = 2 }, mt), setmetatable({ n = 3 }, mt) }\n\
         local ok, err = pcall(table.sort, t)\n\
         return ok, tostring(err)\n",
    );
    assert_eq!(
        values,
        vec![Value::Bool(false), Value::bytes(b"boom-sort".to_vec())],
        "a failing default-order callback must keep its original guest error"
    );
}

#[test]
fn range_arguments_are_bounded_before_host_work() {
    // Non-finite and out-of-range arguments fail as guest errors instead of
    // unbounded host loops or checked-cast panics. Every payload here is one the
    // pre-fix candidate answers quickly (an error, a panic, or a short shift), so
    // the RED run never exercises the long host path.
    let cases: &[(&str, &str, &str)] = &[
        (
            "rep-nonfinite.lua",
            "return string.rep(\"ab\", math.huge)\n",
            "number out of range",
        ),
        (
            "rep-empty-count.lua",
            "return string.rep(\"\", 2097152)\n",
            "too many repetitions",
        ),
        (
            "unpack-nonfinite-range.lua",
            "return table.unpack({}, -9223372036854775808, 0)\n",
            "number out of range",
        ),
        (
            "unpack-wide.lua",
            "return table.unpack({}, 1, 1000000000)\n",
            "too many results to unpack",
        ),
        (
            "move-nonfinite-range.lua",
            "return table.move({}, -9223372036854775808, -9223372036854775807, 1)\n",
            "number out of range",
        ),
        (
            "concat-wide.lua",
            "local t = {}\nreturn table.concat(t, \"\", 1, 1000000000)\n",
            "too many values",
        ),
        (
            "insert-shift.lua",
            "local t = { 1, 2 }\ntable.insert(t, -7000, 7)\nreturn t[1]\n",
            "supported shift range",
        ),
    ];
    for (name, source, expected) in cases {
        let message = guest_error(name, source);
        assert!(message.contains(expected), "{name}: {message}");
    }
}

#[test]
fn bounded_move_range_is_rejected_before_copying() {
    // GREEN-only by design: the copy ceiling is checked before any element moves,
    // so a range over it costs one validation instead of host work. The pre-fix
    // candidate would copy these elements, so this case is not a RED input.
    let message = guest_error("move-count.lua", "return table.move({}, 1, 300000, 1)\n");
    assert!(
        message.contains("table.move range is too large"),
        "{message}"
    );
}

#[test]
fn string_lib_family_matches_luajit_oracle() {
    assert_fixture_matches_oracle("string_lib/byte_nul_ff_ranges.lua");
    assert_fixture_matches_oracle("string_lib/char_binary_and_empty.lua");
    assert_fixture_matches_oracle("string_lib/len_and_sub_binary_edges.lua");
    assert_fixture_error_matches_oracle(
        "string_lib/char_oob_error.lua",
        "bad argument #1 to 'char'",
    );
    assert_fixture_matches_oracle("string_lib/pcall_type_errors.lua");
}

#[test]
fn math_num_family_matches_luajit_oracle() {
    assert_fixture_matches_oracle("math_num/scalar_floor_ceil_abs_minmax.lua");
    assert_fixture_matches_oracle("math_num/sqrt_pow_log_exp_trig.lua");
    assert_fixture_matches_oracle("math_num/tonumber_tostring_edges.lua");
    assert_fixture_error_matches_oracle(
        "math_num/tonumber_bad_base_error.lua",
        "base out of range",
    );
}

#[test]
fn table_sort_and_stdlib_closure_types_match_luajit_oracle() {
    let sort_src = r#"
local t = { 5, 1, 4, 2, 3 }
table.sort(t)
local asc = table.concat(t, ",")

local desc_t = { 5, 1, 4, 2, 3 }
table.sort(desc_t, function(a, b) return a > b end)
local desc = table.concat(desc_t, ",")

local sentinel = { err = "cmp" }
local ok_err, err_val = pcall(table.sort, { 1, 2 }, function() error(sentinel) end)

local types_ok = type(rawget) == "function"
  and type(rawset) == "function"
  and type(rawequal) == "function"
  and type(rawlen) == "function"
  and type(tonumber) == "function"
  and type(tostring) == "function"
  and type(next) == "function"
  and type(pairs) == "function"
  and type(ipairs) == "function"
  and type(table.concat) == "function"
  and type(table.pack) == "function"
  and type(table.unpack) == "function"
  and type(table.insert) == "function"
  and type(table.remove) == "function"
  and type(table.sort) == "function"
  and type(string.byte) == "function"
  and type(string.char) == "function"
  and type(string.sub) == "function"
  and type(string.len) == "function"
  and type(math.floor) == "function"
  and type(math.sin) == "function"

return asc, desc, ok_err, rawequal(err_val, sentinel), types_ok
"#;
    assert_eq!(
        assert_matches_oracle("table_sort_and_closure_types.lua", sort_src),
        vec![
            Value::bytes(b"1,2,3,4,5".to_vec()),
            Value::bytes(b"5,4,3,2,1".to_vec()),
            Value::Bool(false),
            Value::Bool(true),
            Value::Bool(true),
        ]
    );
}

#[test]
fn table_concat_separator_edge_cases_match_oracle() {
    let src = r#"
local empty_elems = table.concat({ "", "", "" }, "--")
local single = table.concat({ "only" }, "--")
local empty_range = table.concat({ "a", "b" }, "--", 3, 2)
local ok_bad, err_bad = pcall(table.concat, { "a", false }, "--")
local bad_msg = type(err_bad) == "string" and string.sub(err_bad, 1, 13) == "invalid value"
return empty_elems, single, empty_range, ok_bad, bad_msg
"#;
    assert_eq!(
        assert_matches_oracle("table_concat_separator_edges.lua", src),
        vec![
            Value::bytes(b"----".to_vec()),
            Value::bytes(b"only".to_vec()),
            Value::bytes(b"".to_vec()),
            Value::Bool(false),
            Value::Bool(true),
        ]
    );
}
