//! Feature-exit production composition evidence on the single
//! `SourcePlugin -> Core Program -> Product VM` pipeline and `LuaHeap`.
//!
//! Covers observations 1, 2, 3, 5, 6, 7, and 8 from the functional-exit batch.
//! Observation 4 (private typed host adapter pin/userdata) lives in the
//! included-owner harness (`src/frontends/lua/host_owner/gc_production_tests.rs`)
//! and observation 6/7 private stage/local-budget verification lives in
//! `src/frontends/lua/execute.rs` `#[cfg(test)] mod feature_exit_stage_tests`
//! (compiled via `tests/lua_feature_exit_stage_proof.rs`).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use pd_vm_compat_frontends::{LuaCollection, register_lua_hosts, strict_lua_compile_options};
use vm::{
    HostFunctionRegistry, MAX_FRAME_LOCAL_COUNT, Value, Vm, VmStatus,
    compile_source_file_with_options,
};

/// Core compiler short-bytecode operand physical-slot ceiling (`u8::MAX + 1`,
/// enforced in `pd-vm` `src/compiler/lifetime/liveness.rs` and `codegen.rs`).
const CORE_SHORT_OPERAND_PHYSICAL_FRAME_LIMIT: usize = (u8::MAX as usize) + 1;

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

fn feature_exit_fixture(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/feature_exit")
        .join(rel)
}

fn write_case_files(root: &Path, files: &[(String, String)]) {
    for (rel, text) in files {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create fixture directory");
        }
        std::fs::write(&path, text).expect("write fixture file");
    }
}

fn compile_file(entry: &Path) -> vm::CompiledProgram {
    compile_source_file_with_options(entry, strict_lua_compile_options().expect("strict options"))
        .unwrap_or_else(|error| panic!("{} failed to compile: {error}", entry.display()))
}

fn compile_and_run_file(entry: &Path) -> Result<Vec<Value>, vm::VmError> {
    let compiled = compile_file(entry);
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("register lua hosts");
    let mut vm = Vm::new(compiled.program);
    let imports = vm.program().imports.clone();
    let schemas = vm.program().host_import_schemas().to_vec();
    let plan = registry
        .prepare_shared_plan_with_schemas(&imports, &schemas)
        .unwrap_or_else(|error| panic!("{} exact bind plan: {error}", entry.display()));
    registry
        .bind_vm_with_plan(&mut vm, &plan)
        .unwrap_or_else(|error| panic!("{} exact bind: {error}", entry.display()));
    let status = LuaCollection::run_vm(&mut vm, None)?;
    assert_eq!(status, VmStatus::Halted, "{} must halt", entry.display());
    LuaCollection::product_values(&mut vm)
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

package.path = "./?.lua;./?/init.lua"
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
    _write('NIL\n')
  elseif t == 'boolean' then
    _write(v and 'BOOL 1\n' or 'BOOL 0\n')
  elseif t == 'number' then
    if v ~= v then
      _write('NAN\n')
    elseif v == _huge then
      _write('NUM inf\n')
    elseif v == -_huge then
      _write('NUM -inf\n')
    elseif v == 0 then
      if (1 / v) < 0 then
        _write('NUM -0.0\n')
      else
        _write('NUM 0.0\n')
      end
    else
      _write(_format('NUM %.17g\n', v))
    end
  elseif t == 'string' then
    _write('STR ', _tostring(#v), ' ')
    for j = 1, #v do
      _write(_format('%02x', _byte(v, j)))
    end
    _write('\n')
  else
    _stderr:write('unsupported oracle type: ' .. t)
    _exit(3)
  end
end
"#;

fn run_luajit_oracle_in_dir(case_dir: &Path, entry_file: &str) -> Option<Vec<OracleVal>> {
    let oracle_bin = match std::env::var_os("LUAJIT_ORACLE") {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => {
            let default_bin = PathBuf::from(
                "/mnt/TEMP/workspace/rustscript-lua/cache/oracle-luajit-96f7b29/LuaJIT/src/luajit",
            );
            if default_bin.exists() {
                default_bin
            } else {
                assert!(
                    !matches!(std::env::var("LUAJIT_ORACLE_REQUIRED").as_deref(), Ok("1")),
                    "LUAJIT_ORACLE missing while LUAJIT_ORACLE_REQUIRED=1"
                );
                return None;
            }
        }
    };
    assert!(
        oracle_bin.exists(),
        "fixed LuaJIT oracle binary missing at {}",
        oracle_bin.display()
    );
    let wrapper_dir = exclusive_dir("luajit-feature-exit-oracle");
    let wrapper = wrapper_dir.join("_wrapper.lua");
    std::fs::write(&wrapper, LUAJIT_WRAPPER).expect("write wrapper");
    let output = Command::new(&oracle_bin)
        .arg("-joff")
        .arg(&wrapper)
        .arg(entry_file)
        .current_dir(case_dir)
        .output()
        .expect("spawn luajit oracle");
    assert!(
        output.status.success(),
        "luajit oracle failed for {entry_file}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8 oracle stdout");
    let mut lines = stdout.lines();
    assert_eq!(
        lines.next(),
        Some("OK"),
        "unexpected oracle output: {stdout}"
    );
    let count: usize = lines.next().expect("count").parse().expect("parse count");
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let line = lines.next().expect("value line");
        if line == "NIL" {
            out.push(OracleVal::Nil);
        } else if line == "BOOL 1" {
            out.push(OracleVal::Bool(true));
        } else if line == "BOOL 0" {
            out.push(OracleVal::Bool(false));
        } else if line == "NAN" {
            out.push(OracleVal::Nan);
        } else if let Some(rest) = line.strip_prefix("NUM ") {
            let val: f64 = match rest {
                "inf" => f64::INFINITY,
                "-inf" => f64::NEG_INFINITY,
                "-0.0" => -0.0,
                "0.0" => 0.0,
                other => other.parse().expect("parse oracle float"),
            };
            out.push(OracleVal::NumBits(val.to_bits()));
        } else if let Some(rest) = line.strip_prefix("STR ") {
            let mut parts = rest.splitn(2, ' ');
            let len: usize = parts.next().expect("len").parse().expect("parse len");
            let hex = parts.next().unwrap_or("");
            let mut bytes = Vec::with_capacity(len);
            for idx in 0..len {
                let byte = u8::from_str_radix(&hex[idx * 2..idx * 2 + 2], 16).expect("hex byte");
                bytes.push(byte);
            }
            out.push(OracleVal::Bytes(bytes));
        } else {
            panic!("unsupported oracle line: {line}");
        }
    }
    Some(out)
}

fn assert_entry_matches_oracle(entry: &Path) -> Vec<Value> {
    let actual = compile_and_run_file(entry)
        .unwrap_or_else(|error| panic!("{} failed: {error}", entry.display()));
    let case_dir = entry.parent().expect("entry parent dir");
    let entry_name = entry
        .file_name()
        .expect("entry filename")
        .to_str()
        .expect("utf8 entry filename");
    if let Some(expected) = run_luajit_oracle_in_dir(case_dir, entry_name) {
        let actual_oracle: Vec<OracleVal> = actual.iter().map(value_to_oracle).collect();
        assert_eq!(
            actual_oracle,
            expected,
            "oracle mismatch for {}",
            entry.display()
        );
    }
    actual
}

// ---------------------------------------------------------------------------
// Observation 1: Expression operand provenance (left-to-right, once each)
// ---------------------------------------------------------------------------

#[test]
fn obs1_expression_operand_provenance_matches_luajit_oracle() {
    let entry = feature_exit_fixture("expr_operand_provenance.lua");
    let actual = assert_entry_matches_oracle(&entry);
    let expected_trace = "L:add,R:add,L:sub,R:sub,L:mul,R:mul,L:div,R:div,L:mod,R:mod,L:pow,R:pow,L:cat,R:cat,L:lt,R:lt,L:le,R:le,L:eq,R:eq,L:ne,R:ne,L:gt,R:gt,L:ge,R:ge";
    assert_eq!(
        actual,
        vec![
            Value::Float(17.0),
            Value::Float(25.0),
            Value::Float(24.0),
            Value::Float(40.0 / 3.0),
            Value::Float(1.0),
            Value::Float(27.0),
            Value::bytes(b"abcd".to_vec()),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(false),
            Value::Float(13.0),
            Value::Float(13.0),
            Value::Float(26.0),
            Value::bytes(expected_trace.as_bytes().to_vec()),
        ]
    );
}

// ---------------------------------------------------------------------------
// Observation 2: Dynamic receiver/key + function __newindex/__index + real GC
// ---------------------------------------------------------------------------

#[test]
fn obs2_dynamic_receiver_key_metamethods_gc_matches_luajit_oracle() {
    let entry = feature_exit_fixture("dynamic_receiver_key_metamethods.lua");
    let actual = assert_entry_matches_oracle(&entry);
    assert_eq!(
        actual,
        vec![
            Value::Float(42.0),
            Value::bytes(b"w".to_vec()),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Float(2.0),
            Value::Float(2.0),
            Value::Float(1.0),
            Value::Float(1.0),
            Value::bytes(b"recv:w,key:w,newindex:w:alpha,recv:r,key:r,index:r:alpha".to_vec()),
        ]
    );
}

// ---------------------------------------------------------------------------
// Observation 3: Cached module closure + temp table arg + later-arg full GC
// ---------------------------------------------------------------------------

#[test]
fn obs3_cached_module_closure_and_call_pack_gc_matches_luajit_oracle() {
    let entry = feature_exit_fixture("cached_module_pack_gc/main.lua");
    let actual = assert_entry_matches_oracle(&entry);
    assert_eq!(
        actual,
        vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Float(8.0),
            Value::Bool(true),
            Value::Null,
            Value::bytes(b"ephemeral".to_vec()),
            Value::Float(77.0),
            Value::Float(1.0),
            Value::Bool(true),
            Value::bytes(b"tail".to_vec()),
            Value::Null,
            Value::Bool(true),
        ]
    );
}

// ---------------------------------------------------------------------------
// Observation 5: Default table.sort __lt sentinel identity via rawequal
// ---------------------------------------------------------------------------

#[test]
fn obs5_default_table_sort_lt_sentinel_identity_matches_luajit_oracle() {
    let entry = feature_exit_fixture("default_table_sort_lt_sentinel_identity.lua");
    let actual = assert_entry_matches_oracle(&entry);
    assert_eq!(
        actual,
        vec![
            Value::Bool(false),
            Value::bytes(b"table".to_vec()),
            Value::Bool(true),
            Value::bytes(b"lt-sentinel".to_vec()),
            Value::Float(909.0),
            Value::Float(1.0),
        ]
    );
}

// ---------------------------------------------------------------------------
// Observation 6: Deferred module lowering failure (unrequested ok + retry)
// ---------------------------------------------------------------------------

#[test]
fn obs6_deferred_module_lowering_failure_entry_and_retry() {
    let entry = feature_exit_fixture("deferred_lowering_failure/main.lua");
    let actual = compile_and_run_file(&entry)
        .expect("entry must compile and run when lib.bad_lower fails in probe_module_cost");
    assert_eq!(actual.len(), 8);
    assert_eq!(actual[0], Value::bytes(b"good".to_vec()));
    assert_eq!(actual[1], Value::Float(123.0));
    assert_eq!(actual[2], Value::Bool(false), "first require must fail");
    assert_eq!(
        actual[3],
        Value::Bool(true),
        "first failure must be error loading module"
    );
    assert_eq!(
        actual[4],
        Value::Bool(false),
        "second require must retry and fail"
    );
    assert_eq!(
        actual[5],
        Value::Bool(true),
        "second failure must stay error loading module"
    );
    assert_eq!(
        actual[6],
        Value::Bool(true),
        "retry must repeat the exact deferred failure"
    );
    let err_bytes = match &actual[7] {
        Value::Bytes(bytes) => String::from_utf8_lossy(bytes.as_slice()).into_owned(),
        other => panic!("expected bytes error string, got {other:?}"),
    };
    assert!(
        err_bytes.contains("number literal is not a Lua number: 1LL"),
        "deferred failure must preserve the module-lowering error detail, got: {err_bytes}"
    );
    assert!(
        !err_bytes.contains("loop or previous error"),
        "deferred failure must not poison package.loaded, got: {err_bytes}"
    );

    // Control: an entry that never requests lib.bad_lower compiles and succeeds.
    let dir = exclusive_dir("lua-feature-exit-obs6-unrequested");
    let bad_source = std::fs::read_to_string(feature_exit_fixture(
        "deferred_lowering_failure/lib/bad_lower.lua",
    ))
    .expect("read bad_lower.lua");
    write_case_files(
        &dir,
        &[
            (
                "main.lua".to_string(),
                "local good = require(\"lib.good\")\nreturn good.tag, good.n\n".to_string(),
            ),
            (
                "lib/good.lua".to_string(),
                "return { tag = \"good\", n = 123 }\n".to_string(),
            ),
            ("lib/bad_lower.lua".to_string(), bad_source),
        ],
    );
    let unrequested = compile_and_run_file(&dir.join("main.lua"))
        .expect("unrequested bad_lower module must not abort entry compilation");
    assert_eq!(
        unrequested,
        vec![Value::bytes(b"good".to_vec()), Value::Float(123.0)]
    );
}

// ---------------------------------------------------------------------------
// Observation 7: Near-176 module set + escaped _G/_ENV compile-only frame
// ---------------------------------------------------------------------------

#[test]
fn obs7_near_limit_module_set_with_escaped_env_compile_only() {
    // Matches `execute::feature_exit_stage_tests::obs7_near_limit_module_set_measures_real_lowering_budget_and_env_discovery`
    // where 4 copies of this compact module are all accepted under the unchanged 176
    // catalog lowering-local budget (peak checked 167/176, margin 9; a 5th exceeds 176).
    let module = "local base = 1\nlocal function calc(x)\n  return base + x\nend\nreturn { calc = calc, base = base }\n";

    let check_core_physical_frame = |label: &str,
                                     compiled: &vm::CompiledProgram|
     -> (usize, usize) {
        let root_slots = compiled.program.local_count;
        assert_eq!(
            compiled.locals, root_slots,
            "{label}: CompiledProgram.locals must match Program.local_count"
        );
        assert!(
            root_slots <= CORE_SHORT_OPERAND_PHYSICAL_FRAME_LIMIT,
            "{label}: post-color physical frame must stay <= {CORE_SHORT_OPERAND_PHYSICAL_FRAME_LIMIT} (u8::MAX + 1), got {root_slots}"
        );
        assert!(
            root_slots <= MAX_FRAME_LOCAL_COUNT,
            "{label}: post-color physical frame must stay <= vm::MAX_FRAME_LOCAL_COUNT ({MAX_FRAME_LOCAL_COUNT}), got {root_slots}"
        );
        let mut max_proto_slots = 0usize;
        for proto in &compiled.program.callable_prototypes {
            assert!(
                proto.frame_local_count <= CORE_SHORT_OPERAND_PHYSICAL_FRAME_LIMIT,
                "{label}: prototype frame must stay <= {CORE_SHORT_OPERAND_PHYSICAL_FRAME_LIMIT}, got {}",
                proto.frame_local_count
            );
            assert!(
                proto.frame_local_count <= MAX_FRAME_LOCAL_COUNT,
                "{label}: prototype frame must stay <= vm::MAX_FRAME_LOCAL_COUNT ({MAX_FRAME_LOCAL_COUNT}), got {}",
                proto.frame_local_count
            );
            if proto.frame_local_count > max_proto_slots {
                max_proto_slots = proto.frame_local_count;
            }
        }
        (root_slots, max_proto_slots)
    };

    // Genuine escaped _G discovery with the near-176-local 4-module set.
    let escaped_g_root = exclusive_dir("lua-feature-exit-obs7-escaped-g");
    let mut g_files: Vec<(String, String)> = (0..4)
        .map(|index| (format!("lib/m{index}.lua"), module.to_string()))
        .collect();
    g_files.push((
        "main.lua".to_string(),
        "local escaped = _G\nreturn escaped\n".to_string(),
    ));
    write_case_files(&escaped_g_root, &g_files);
    let compiled_g = compile_file(&escaped_g_root.join("main.lua"));
    let (g_frame_slots, g_max_proto_slots) = check_core_physical_frame("escaped _G", &compiled_g);

    // Genuine unshadowed _ENV discovery with the same near-limit 4-module set.
    let escaped_env_root = exclusive_dir("lua-feature-exit-obs7-escaped-env");
    let mut env_files: Vec<(String, String)> = (0..4)
        .map(|index| (format!("lib/m{index}.lua"), module.to_string()))
        .collect();
    env_files.push((
        "main.lua".to_string(),
        "local escaped = _ENV\nreturn escaped\n".to_string(),
    ));
    write_case_files(&escaped_env_root, &env_files);
    let compiled_env = compile_file(&escaped_env_root.join("main.lua"));
    let (env_frame_slots, env_max_proto_slots) =
        check_core_physical_frame("unshadowed _ENV", &compiled_env);

    // Contrast: lexical shadowing (`local _G`, `local _ENV`) must NOT trigger
    // standard-global module catalog discovery.
    let shadowed_root = exclusive_dir("lua-feature-exit-obs7-shadowed");
    let mut shadowed_files: Vec<(String, String)> = (0..4)
        .map(|index| (format!("lib/m{index}.lua"), module.to_string()))
        .collect();
    shadowed_files.push((
        "main.lua".to_string(),
        "local _G = { local_only = 1 }\nlocal _ENV = { local_only = 2 }\nreturn _G.local_only, _ENV.local_only\n".to_string(),
    ));
    write_case_files(&shadowed_root, &shadowed_files);
    let compiled_shadowed = compile_file(&shadowed_root.join("main.lua"));
    let (shadowed_frame_slots, shadowed_max_proto_slots) =
        check_core_physical_frame("shadowed control", &compiled_shadowed);

    println!(
        "OBS7_CORE_PHYSICAL_FRAME: short_operand_limit={} vm_max_frame_local_count={} g=(root_slots={}, max_proto_slots={}, code_bytes={}) env=(root_slots={}, max_proto_slots={}, code_bytes={}) shadowed=(root_slots={}, max_proto_slots={}, code_bytes={})",
        CORE_SHORT_OPERAND_PHYSICAL_FRAME_LIMIT,
        MAX_FRAME_LOCAL_COUNT,
        g_frame_slots,
        g_max_proto_slots,
        compiled_g.program.code.len(),
        env_frame_slots,
        env_max_proto_slots,
        compiled_env.program.code.len(),
        shadowed_frame_slots,
        shadowed_max_proto_slots,
        compiled_shadowed.program.code.len(),
    );
    assert!(
        compiled_g.program.code.len() > compiled_shadowed.program.code.len(),
        "escaped _G must lower the module catalog (code {} vs shadowed {})",
        compiled_g.program.code.len(),
        compiled_shadowed.program.code.len()
    );
    assert!(
        compiled_env.program.code.len() > compiled_shadowed.program.code.len(),
        "unshadowed _ENV must lower the module catalog (code {} vs shadowed {})",
        compiled_env.program.code.len(),
        compiled_shadowed.program.code.len()
    );
    assert!(
        g_frame_slots >= shadowed_frame_slots && env_frame_slots >= shadowed_frame_slots,
        "escaped _G/_ENV physical frame slots ({}, {}) must reflect catalog lowering vs shadowed ({})",
        g_frame_slots,
        env_frame_slots,
        shadowed_frame_slots
    );
}

// ---------------------------------------------------------------------------
// Observation 8: Entry-path isolation across identical main.lua bytes (A/B/A)
// ---------------------------------------------------------------------------

#[test]
fn obs8_entry_path_isolation_same_bytes_different_roots_aba() {
    let main_bytes = "local m = require(\"lib.identity\")\nreturn m.origin, m.code\n";
    let root_a = exclusive_dir("lua-feature-exit-obs8-root-a");
    let root_b = exclusive_dir("lua-feature-exit-obs8-root-b");
    write_case_files(
        &root_a,
        &[
            ("main.lua".to_string(), main_bytes.to_string()),
            (
                "lib/identity.lua".to_string(),
                "return { origin = \"root-A\", code = 101 }\n".to_string(),
            ),
        ],
    );
    write_case_files(
        &root_b,
        &[
            ("main.lua".to_string(), main_bytes.to_string()),
            (
                "lib/identity.lua".to_string(),
                "return { origin = \"root-B\", code = 202 }\n".to_string(),
            ),
        ],
    );
    assert_eq!(
        std::fs::read(root_a.join("main.lua")).expect("read A"),
        std::fs::read(root_b.join("main.lua")).expect("read B"),
        "main.lua bytes must be identical across both roots"
    );

    let run_a1 = assert_entry_matches_oracle(&root_a.join("main.lua"));
    assert_eq!(
        run_a1,
        vec![Value::bytes(b"root-A".to_vec()), Value::Float(101.0)]
    );

    let run_b = assert_entry_matches_oracle(&root_b.join("main.lua"));
    assert_eq!(
        run_b,
        vec![Value::bytes(b"root-B".to_vec()), Value::Float(202.0)]
    );

    let run_a2 = assert_entry_matches_oracle(&root_a.join("main.lua"));
    assert_eq!(
        run_a2,
        vec![Value::bytes(b"root-A".to_vec()), Value::Float(101.0)],
        "returning to root A after root B must not reuse root B's PENDING_ENTRY_PATH or catalog"
    );
}

// ---------------------------------------------------------------------------
// Standard Lua 5.2 shorthand string / table calls (unified dynamic-call path)
// ---------------------------------------------------------------------------

#[test]
fn shorthand_string_and_table_calls_match_luajit_oracle() {
    let entry = feature_exit_fixture("shorthand_calls.lua");
    let actual = assert_entry_matches_oracle(&entry);
    let expected_trace =
        "callee:str,callee:tbl,field:p1,field:k,field:ik,field:iv,multi,recv:ms,recv:mt,field:mf";
    assert_eq!(
        actual,
        vec![
            Value::Float(1.0),
            Value::bytes(b"hello".to_vec()),
            Value::Null,
            Value::bytes(b"tail".to_vec()),
            Value::Float(1.0),
            Value::Float(5.0),
            Value::bytes(vec![0u8, 255u8, b'a', b'\n', b'b']),
            Value::Float(1.0),
            Value::bytes(br"line1\n[[keep]]".to_vec()),
            Value::Float(1.0),
            Value::bytes(b"dyn".to_vec()),
            Value::Float(1.0),
            Value::Bool(true),
            Value::Float(80.0),
            Value::Float(2.0),
            Value::Bool(true),
            Value::bytes(b"m-str".to_vec()),
            Value::Float(2.0),
            Value::Bool(true),
            Value::Bool(true),
            Value::Float(2.0),
            Value::Bool(true),
            Value::bytes(b"c-str".to_vec()),
            Value::Float(2.0),
            Value::Bool(true),
            Value::Float(15.0),
            Value::bytes(b"new:swapped".to_vec()),
            Value::Bool(true),
            Value::bytes(b"callee-ok".to_vec()),
            Value::Bool(true),
            Value::bytes(b"elem-ok".to_vec()),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(false),
            Value::bytes(b"string".to_vec()),
            Value::Bool(false),
            Value::bytes(b"string".to_vec()),
            Value::Float(2.0),
            Value::Float(2.0),
            Value::Float(5.0),
            Value::Float(2.0),
            Value::bytes(expected_trace.as_bytes().to_vec()),
        ]
    );

    // Parameterized runtime non-callable controls: must compile and fail at
    // runtime as ordinary Lua guest errors, never as compile-time refusals.
    for (label, call_expr) in [
        ("string_shorthand", "nc \"arg\""),
        ("table_shorthand", "nc { 1 }"),
    ] {
        let dir = exclusive_dir(&format!("lua-shorthand-noncallable-{label}"));
        let main = dir.join("main.lua");
        std::fs::write(
            &main,
            format!("local nc = 123\nlocal ok, err = pcall(function() return {call_expr} end)\nreturn ok, err\n"),
        )
        .expect("write non-callable control");
        let res = compile_and_run_file(&main)
            .unwrap_or_else(|error| panic!("{label}: must run via pcall, got {error}"));
        assert_eq!(res.len(), 2, "{label}: expected (ok, err)");
        assert_eq!(res[0], Value::Bool(false), "{label}: must fail at runtime");
        let err_text = match &res[1] {
            Value::Bytes(bytes) => String::from_utf8_lossy(bytes.as_slice()).into_owned(),
            other => panic!("{label}: expected bytes error, got {other:?}"),
        };
        assert!(
            err_text.contains("attempt to call"),
            "{label}: expected 'attempt to call' guest error, got: {err_text}"
        );
    }
}
