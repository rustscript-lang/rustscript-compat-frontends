//! Production multi-file Lua `require` and `package` semantics on the single
//! `SourcePlugin -> Core Program -> Product VM` pipeline and single `LuaHeap`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use pd_vm_compat_frontends::{LuaCollection, register_lua_hosts, strict_lua_compile_options};
use vm::{
    HostFunctionRegistry, ResourceHandle, ResourceTypeKey, Value, Vm, VmStatus,
    compile_source_file_with_options,
};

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

fn require_fixture_dir(case: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/stdlib_require/require")
        .join(case)
}

fn compile_and_run_file(entry: &Path) -> Result<Vec<Value>, vm::VmError> {
    let compiled = compile_source_file_with_options(
        entry,
        strict_lua_compile_options().expect("strict options"),
    )
    .unwrap_or_else(|error| panic!("{} failed to compile: {error}", entry.display()));
    run_compiled_program(&compiled.program, entry)
}

fn run_compiled_program(program: &vm::Program, label: &Path) -> Result<Vec<Value>, vm::VmError> {
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("register lua hosts");
    let mut vm = Vm::new(program.clone());
    let imports = vm.program().imports.clone();
    let schemas = vm.program().host_import_schemas().to_vec();
    let plan = registry
        .prepare_shared_plan_with_schemas(&imports, &schemas)
        .unwrap_or_else(|error| panic!("{} exact bind plan: {error}", label.display()));
    registry
        .bind_vm_with_plan(&mut vm, &plan)
        .unwrap_or_else(|error| panic!("{} exact bind: {error}", label.display()));
    let status = LuaCollection::run_vm(&mut vm, None)?;
    assert_eq!(status, VmStatus::Halted, "{} must halt", label.display());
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
    _write('OTHER ', t, '\n')
  end
end
"#;

enum OracleRun {
    Ok(Vec<OracleVal>),
    Err(String),
}

fn run_luajit_oracle_in_dir(case_dir: &Path, entry_file: &str) -> OracleRun {
    let oracle_bin = std::env::var_os("LUAJIT_ORACLE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(
                "/mnt/TEMP/workspace/rustscript-lua/cache/oracle-luajit-96f7b29/LuaJIT/src/luajit",
            )
        });
    assert!(
        oracle_bin.exists(),
        "fixed LuaJIT 52compat oracle binary missing at {}",
        oracle_bin.display()
    );
    let wrapper_dir = exclusive_dir("luajit-require-oracle");
    let wrapper = wrapper_dir.join("_wrapper.lua");
    std::fs::write(&wrapper, LUAJIT_WRAPPER).expect("write wrapper");
    let output = Command::new(&oracle_bin)
        .arg("-joff")
        .arg(&wrapper)
        .arg(entry_file)
        .current_dir(case_dir)
        .output()
        .expect("spawn luajit oracle");
    if !output.status.success() {
        return OracleRun::Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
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
    OracleRun::Ok(out)
}

fn assert_require_case_matches_oracle(case: &str) {
    let dir = require_fixture_dir(case);
    let entry = dir.join("main.lua");
    match run_luajit_oracle_in_dir(&dir, "main.lua") {
        OracleRun::Ok(expected) => {
            let actual_vals = compile_and_run_file(&entry)
                .unwrap_or_else(|error| panic!("{case} failed unexpectedly: {error}"));
            let actual: Vec<OracleVal> = actual_vals.iter().map(value_to_oracle).collect();
            assert_eq!(actual, expected, "oracle mismatch for require/{case}");
        }
        OracleRun::Err(oracle_err) => {
            let err = compile_and_run_file(&entry).expect_err(&format!(
                "require/{case} must fail (oracle stderr: {oracle_err})"
            ));
            assert_eq!(
                LuaCollection::fault_class(&err),
                "guest",
                "require/{case} must be a guest error: {err}"
            );
            let msg = err.to_string();
            if oracle_err.contains("not found") {
                assert!(
                    msg.contains("not found"),
                    "require/{case}: expected 'not found' in guest error, got: {msg}"
                );
            } else if oracle_err.contains("loop or previous error") {
                assert!(
                    msg.contains("loop or previous error"),
                    "require/{case}: expected 'loop or previous error' in guest error, got: {msg}"
                );
            }
        }
    }
}

#[test]
fn require_basic_and_nested_init_matches_oracle() {
    assert_require_case_matches_oracle("basic_and_nested_init");
}

#[test]
fn require_dynamic_name_construction_matches_oracle() {
    assert_require_case_matches_oracle("dynamic_name_construction");
}

#[test]
fn require_cache_once_and_shared_identity_matches_oracle() {
    assert_require_case_matches_oracle("cache_once_and_shared_identity");
}

#[test]
fn require_nil_and_false_and_preloaded_matches_oracle() {
    assert_require_case_matches_oracle("nil_and_false_and_preloaded");
}

#[test]
fn require_alias_name_cache_behavior_matches_oracle() {
    assert_require_case_matches_oracle("alias_name_cache_behavior");
}

#[test]
fn require_missing_and_runtime_error_pcall_matches_oracle() {
    assert_require_case_matches_oracle("missing_and_runtime_error_pcall");
}

#[test]
fn require_missing_module_error_matches_oracle() {
    assert_require_case_matches_oracle("missing_module_error");
}

#[test]
fn require_cycle_error_pcall_matches_oracle() {
    assert_require_case_matches_oracle("cycle_error_pcall");
}

#[test]
fn require_cycle_unprotected_error_matches_oracle() {
    assert_require_case_matches_oracle("cycle_unprotected_error");
}

#[test]
fn require_process_isolation_matches_oracle() {
    let dir = require_fixture_dir("process_isolation");
    let entry = dir.join("main.lua");
    let OracleRun::Ok(expected) = run_luajit_oracle_in_dir(&dir, "main.lua") else {
        panic!("process_isolation oracle must succeed");
    };
    let compiled = compile_source_file_with_options(
        &entry,
        strict_lua_compile_options().expect("strict options"),
    )
    .expect("compile process_isolation");
    let first: Vec<OracleVal> = run_compiled_program(&compiled.program, &entry)
        .expect("first VM run")
        .iter()
        .map(value_to_oracle)
        .collect();
    let second: Vec<OracleVal> = run_compiled_program(&compiled.program, &entry)
        .expect("second VM run")
        .iter()
        .map(value_to_oracle)
        .collect();
    assert_eq!(first, expected, "first VM run mismatch");
    assert_eq!(
        second, expected,
        "second VM run mismatch (VM state leaked!)"
    );
}

fn resource_key(name: &str) -> ResourceTypeKey {
    ResourceTypeKey::new(name).expect(name)
}

fn token_raw(value: &Value) -> i64 {
    match value {
        Value::Int(raw) => *raw,
        other => panic!("expected a canonical token, got {other:?}"),
    }
}

fn live_key(vm: &mut Vm, raw: i64, expected: &ResourceTypeKey) -> bool {
    let Ok(handle) = ResourceHandle::from_raw(raw as u64) else {
        return false;
    };
    vm.execution_scope()
        .resources()
        .validate_resource_type_key(handle, expected)
        .is_ok()
}

fn finish_reset(vm: &mut Vm) {
    vm.reset_for_reuse().expect("start reset");
    let waker = std::task::Waker::noop();
    let mut context = std::task::Context::from_waker(&waker);
    assert!(
        matches!(
            vm.poll_reset_for_reuse(&mut context),
            std::task::Poll::Ready(Ok(()))
        ),
        "reset must finish"
    );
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

fn bound_vm(program: &vm::Program, label: &str) -> Vm {
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("register lua hosts");
    let mut vm = Vm::new(program.clone());
    let imports = vm.program().imports.clone();
    let schemas = vm.program().host_import_schemas().to_vec();
    let plan = registry
        .prepare_shared_plan_with_schemas(&imports, &schemas)
        .unwrap_or_else(|error| panic!("{label} exact bind plan: {error}"));
    registry
        .bind_vm_with_plan(&mut vm, &plan)
        .unwrap_or_else(|error| panic!("{label} exact bind: {error}"));
    vm
}

#[test]
fn require_environment_table_entry_matches_oracle() {
    assert_require_case_matches_oracle("env_table_entry");
}

#[test]
fn require_environment_key_entry_reaches_module_catalog() {
    let dir = require_fixture_dir("env_key_entry");
    let values =
        compile_and_run_file(&dir.join("main.lua")).expect("the _ENV entry must compile and run");
    assert_eq!(
        values,
        vec![
            Value::bytes(b"leaf1".to_vec()),
            Value::Bool(true),
            Value::bytes(b"function".to_vec()),
            Value::bytes(b"table".to_vec()),
        ],
        "_ENV must reach the same require and package objects"
    );
}

#[test]
fn require_invalid_and_missing_modules_matches_oracle() {
    assert_require_case_matches_oracle("invalid_and_missing_modules");
}

#[test]
fn require_module_gc_initializer_matches_oracle() {
    assert_require_case_matches_oracle("gc_initializer");
}

#[test]
fn require_unlowerable_module_reports_deferred_load_failure() {
    let dir = require_fixture_dir("unlowerable_requested");
    let entry = dir.join("main.lua");
    let values = compile_and_run_file(&entry)
        .expect("the entry must compile and run despite the unsupported module");
    assert_eq!(
        values,
        vec![
            Value::Bool(false),
            Value::Float(1.0),
            Value::Float(1.0),
            Value::Bool(false),
        ],
        "the first request must be a load error, the second a retry (no cached loop)"
    );
}

#[test]
fn require_module_catalog_file_size_limit_reports_deferred_load_error() {
    let root = exclusive_dir("lua-require-catalog-size");
    let oversized = format!("--{}\nreturn {{ tag = \"big\" }}\n", "x".repeat(66_000));
    write_case_files(
        &root,
        &[
            (
                "main.lua".to_string(),
                "local ok, err = pcall(require, \"lib.big\")\n\
                 local load = 0\n\
                 local notfound = 0\n\
                 if type(err) == \"string\" then\n\
                   if string.sub(err, 1, 21) == \"error loading module \" then load = 1 end\n\
                   if string.sub(err, 1, 7) == \"module \" then notfound = 1 end\n\
                 end\n\
                 local small = require(\"lib.small\")\n\
                 return ok, load, notfound, small.tag\n"
                    .to_string(),
            ),
            (
                "lib/small.lua".to_string(),
                "return { tag = \"small\" }\n".to_string(),
            ),
            ("lib/big.lua".to_string(), oversized),
        ],
    );
    let values = compile_and_run_file(&root.join("main.lua"))
        .expect("an oversized module must not abort entry compilation");
    assert_eq!(
        values,
        vec![
            Value::Bool(false),
            Value::Float(1.0),
            Value::Float(0.0),
            Value::bytes(b"small".to_vec()),
        ],
        "the oversized request is a load error, not a missing module"
    );
}

#[test]
fn require_module_catalog_file_count_limit_is_bounded_and_deterministic() {
    let root = exclusive_dir("lua-require-catalog-count");
    let mut files: Vec<(String, String)> = (0..70)
        .map(|index| {
            (
                format!("lib/m{index:03}.lua"),
                format!("return {{ tag = \"m{index:03}\" }}\n"),
            )
        })
        .collect();
    files.push((
        "main.lua".to_string(),
        "local ok_first, first = pcall(require, \"lib.m000\")\n\
         local ok_last_accepted, last_accepted = pcall(require, \"lib.m063\")\n\
         local ok_capped, capped_err = pcall(require, \"lib.m064\")\n\
         local capped_load = 0\n\
         local capped_notfound = 0\n\
         if type(capped_err) == \"string\" then\n\
           if string.sub(capped_err, 1, 21) == \"error loading module \" then capped_load = 1 end\n\
           if string.sub(capped_err, 1, 7) == \"module \" then capped_notfound = 1 end\n\
         end\n\
         local ok_outside, outside_err = pcall(require, \"lib.m069\")\n\
         local outside_load = 0\n\
         local outside_notfound = 0\n\
         if type(outside_err) == \"string\" then\n\
           if string.sub(outside_err, 1, 21) == \"error loading module \" then outside_load = 1 end\n\
           if string.sub(outside_err, 1, 7) == \"module \" then outside_notfound = 1 end\n\
         end\n\
         local ok_missing, missing_err = pcall(require, \"absent.missing\")\n\
         local missing_load = 0\n\
         local missing_notfound = 0\n\
         if type(missing_err) == \"string\" then\n\
           if string.sub(missing_err, 1, 21) == \"error loading module \" then missing_load = 1 end\n\
           if string.sub(missing_err, 1, 7) == \"module \" then missing_notfound = 1 end\n\
         end\n\
         return ok_first, first.tag, ok_last_accepted, last_accepted.tag, ok_capped, capped_load, capped_notfound, ok_outside, outside_load, outside_notfound, ok_missing, missing_load, missing_notfound\n"
            .to_string(),
    ));
    write_case_files(&root, &files);
    let values = compile_and_run_file(&root.join("main.lua")).expect("bounded catalog entry");
    assert_eq!(
        values,
        vec![
            Value::Bool(true),
            Value::bytes(b"m000".to_vec()),
            Value::Bool(true),
            Value::bytes(b"m063".to_vec()),
            Value::Bool(false),
            Value::Float(1.0),
            Value::Float(0.0),
            Value::Bool(false),
            Value::Float(1.0),
            Value::Float(0.0),
            Value::Bool(false),
            Value::Float(0.0),
            Value::Float(1.0),
        ],
        "files within the 64-file cap (m000..m063) load, files excluded by the scan file-count cap (m064..m069) report a loading/resource error, and unaffected absent modules remain not found"
    );
}

#[test]
fn require_module_catalog_local_budget_defers_oversized_sets() {
    let root = exclusive_dir("lua-require-catalog-budget");
    let module = "local state = { n = 0 }\n\
                  local child = { inner = state }\n\
                  local function make()\n\
                    state.n = state.n + 1\n\
                    local snap = { n = state.n, child = child }\n\
                    return snap\n\
                  end\n\
                  local loopy = state.n\n\
                  local i = state.n\n\
                  while i < 3 do\n\
                    loopy = loopy + i\n\
                    i = i + 1\n\
                  end\n\
                  return { make = make, state = state, child = child, sum = loopy }\n";
    // Keep the loop inputs dynamic so these modules really need distinct
    // boxed lexical slots even when proved Number bindings share frame roles.
    // The set therefore still exceeds the unchanged 176-local budget.
    let mut files: Vec<(String, String)> = (0..24)
        .map(|index| (format!("lib/m{index}.lua"), module.to_string()))
        .collect();
    files.push((
        "main.lua".to_string(),
        "local ok_first, first = pcall(require, \"lib.m0\")\n\
         local ok_last, last_err = pcall(require, \"lib.m23\")\n\
         local load = 0\n\
         local notfound = 0\n\
         if type(last_err) == \"string\" then\n\
           if string.sub(last_err, 1, 21) == \"error loading module \" then load = 1 end\n\
           if string.sub(last_err, 1, 7) == \"module \" then notfound = 1 end\n\
         end\n\
         return ok_first, first.sum, ok_last, load, notfound\n"
            .to_string(),
    ));
    write_case_files(&root, &files);
    let values = compile_and_run_file(&root.join("main.lua"))
        .expect("a module set over the local budget must not abort entry compilation");
    assert_eq!(
        values,
        vec![
            Value::Bool(true),
            Value::Float(3.0),
            Value::Bool(false),
            Value::Float(1.0),
            Value::Float(0.0),
        ],
        "modules beyond the shared local budget report a deferred catalog error"
    );
}

#[test]
fn require_module_catalog_oversized_directory_is_not_supported() {
    // Case A: the entry root itself exceeds 128 entries -> no absence proof in root,
    // so in-root requests report resource uncertainty while preload and out-of-root stay distinct.
    let oversized_root = exclusive_dir("lua-require-catalog-dir-root");
    let mut root_files: Vec<(String, String)> = (0..130)
        .map(|index| (format!("f{index:03}.txt"), String::new()))
        .collect();
    root_files.push((
        "lib/only.lua".to_string(),
        "return { tag = \"only\" }\n".to_string(),
    ));
    root_files.push((
        "main.lua".to_string(),
        "package.preload[\"pre.mod\"] = function() return { tag = \"preloaded\" } end\n\
         local pre = require(\"pre.mod\")\n\
         local ok_only, err_only = pcall(require, \"lib.only\")\n\
         local only_load = 0\n\
         local only_notfound = 0\n\
         if type(err_only) == \"string\" then\n\
           if string.sub(err_only, 1, 21) == \"error loading module \" then only_load = 1 end\n\
           if string.sub(err_only, 1, 7) == \"module \" then only_notfound = 1 end\n\
         end\n\
         local ok_uncertain, err_uncertain = pcall(require, \"other.absent\")\n\
         local uncertain_load = 0\n\
         if type(err_uncertain) == \"string\" and string.sub(err_uncertain, 1, 21) == \"error loading module \" then\n\
           uncertain_load = 1\n\
         end\n\
         package.path = \"../?.lua;/abs/?.lua\"\n\
         local ok_escape, err_escape = pcall(require, \"outside\")\n\
         local escape_notfound = 0\n\
         if type(err_escape) == \"string\" and string.sub(err_escape, 1, 7) == \"module \" then\n\
           escape_notfound = 1\n\
         end\n\
         return pre.tag, ok_only, only_load, only_notfound, ok_uncertain, uncertain_load, ok_escape, escape_notfound\n"
            .to_string(),
    ));
    write_case_files(&oversized_root, &root_files);
    let root_values = compile_and_run_file(&oversized_root.join("main.lua"))
        .expect("an oversized entry directory must not abort entry compilation");
    assert_eq!(
        root_values,
        vec![
            Value::bytes(b"preloaded".to_vec()),
            Value::Bool(false),
            Value::Float(1.0),
            Value::Float(0.0),
            Value::Bool(false),
            Value::Float(1.0),
            Value::Bool(false),
            Value::Float(1.0),
        ],
        "an oversized entry root reports resource uncertainty for in-root requests, keeps preload, and rejects traversal"
    );

    // Case B: an oversized subdirectory coexists with fully scanned unaffected regions.
    let sub_root = exclusive_dir("lua-require-catalog-dir-sub");
    let mut sub_files: Vec<(String, String)> = (0..130)
        .map(|index| (format!("big/f{index:03}.txt"), String::new()))
        .collect();
    sub_files.push((
        "big/only.lua".to_string(),
        "return { tag = \"only\" }\n".to_string(),
    ));
    sub_files.push((
        "big2/ok.lua".to_string(),
        "return { tag = \"big2\" }\n".to_string(),
    ));
    sub_files.push((
        "main.lua".to_string(),
        "local ok_big2, big2 = pcall(require, \"big2.ok\")\n\
         local ok_big, err_big = pcall(require, \"big.only\")\n\
         local big_load = 0\n\
         local big_notfound = 0\n\
         if type(err_big) == \"string\" then\n\
           if string.sub(err_big, 1, 21) == \"error loading module \" then big_load = 1 end\n\
           if string.sub(err_big, 1, 7) == \"module \" then big_notfound = 1 end\n\
         end\n\
         local ok_missing, err_missing = pcall(require, \"big2.missing\")\n\
         local missing_load = 0\n\
         local missing_notfound = 0\n\
         if type(err_missing) == \"string\" then\n\
           if string.sub(err_missing, 1, 21) == \"error loading module \" then missing_load = 1 end\n\
           if string.sub(err_missing, 1, 7) == \"module \" then missing_notfound = 1 end\n\
         end\n\
         return ok_big2, big2.tag, ok_big, big_load, big_notfound, ok_missing, missing_load, missing_notfound\n"
            .to_string(),
    ));
    write_case_files(&sub_root, &sub_files);
    let sub_values = compile_and_run_file(&sub_root.join("main.lua"))
        .expect("an oversized subdir must not abort entry compilation");
    assert_eq!(
        sub_values,
        vec![
            Value::Bool(true),
            Value::bytes(b"big2".to_vec()),
            Value::Bool(false),
            Value::Float(1.0),
            Value::Float(0.0),
            Value::Bool(false),
            Value::Float(0.0),
            Value::Float(1.0),
        ],
        "oversized subdir reports loading error while sibling big2 loads and proves missing"
    );
}

#[test]
fn require_module_catalog_depth_limit_is_documented_boundary() {
    let root = exclusive_dir("lua-require-catalog-depth");
    write_case_files(
        &root,
        &[
            (
                "main.lua".to_string(),
                "local ok, value = pcall(require, \"lib.a.ok\")\n\
                 local at8_ok, at8 = pcall(require, \"lib.a.b.c.d.e.f.g.at8\")\n\
                 local at8_miss_ok, at8_miss_err = pcall(require, \"lib.a.b.c.d.e.f.g.missing\")\n\
                 local at8_miss_notfound = 0\n\
                 if type(at8_miss_err) == \"string\" and string.sub(at8_miss_err, 1, 7) == \"module \" then\n\
                   at8_miss_notfound = 1\n\
                 end\n\
                 local deep_ok, deep_err = pcall(require, \"lib.a.b.c.d.e.f.g.h.deep\")\n\
                 local deep_load = 0\n\
                 local deep_notfound = 0\n\
                 if type(deep_err) == \"string\" then\n\
                   if string.sub(deep_err, 1, 21) == \"error loading module \" then deep_load = 1 end\n\
                   if string.sub(deep_err, 1, 7) == \"module \" then deep_notfound = 1 end\n\
                 end\n\
                 local shallow_miss_ok, shallow_miss_err = pcall(require, \"lib.a.missing\")\n\
                 local shallow_miss_notfound = 0\n\
                 if type(shallow_miss_err) == \"string\" and string.sub(shallow_miss_err, 1, 7) == \"module \" then\n\
                   shallow_miss_notfound = 1\n\
                 end\n\
                 return ok, value.tag, at8_ok, at8.tag, at8_miss_ok, at8_miss_notfound, deep_ok, deep_load, deep_notfound, shallow_miss_ok, shallow_miss_notfound\n"
                    .to_string(),
            ),
            (
                "lib/a/ok.lua".to_string(),
                "return { tag = \"shallow\" }\n".to_string(),
            ),
            (
                "lib/a/b/c/d/e/f/g/at8.lua".to_string(),
                "return { tag = \"at8\" }\n".to_string(),
            ),
            (
                "lib/a/b/c/d/e/f/g/h/deep.lua".to_string(),
                "return { tag = \"deep\" }\n".to_string(),
            ),
        ],
    );
    let values = compile_and_run_file(&root.join("main.lua")).expect("depth boundary entry");
    assert_eq!(
        values,
        vec![
            Value::Bool(true),
            Value::bytes(b"shallow".to_vec()),
            Value::Bool(true),
            Value::bytes(b"at8".to_vec()),
            Value::Bool(false),
            Value::Float(1.0),
            Value::Bool(false),
            Value::Float(1.0),
            Value::Float(0.0),
            Value::Bool(false),
            Value::Float(1.0),
        ],
        "depth-9 modules report a loading/resource error while depth-8 files load and unaffected absent names stay missing"
    );
}

#[test]
fn require_module_catalog_dir_count_limit_reports_resource_error() {
    let root = exclusive_dir("lua-require-catalog-dirs");
    let mut files: Vec<(String, String)> = Vec::new();
    for index in 0..66 {
        let dir = format!("d{index:02}");
        if index == 0 {
            files.push((
                format!("{dir}/ok.lua"),
                "return { tag = \"d00\" }\n".to_string(),
            ));
        } else if index == 65 {
            files.push((
                format!("{dir}/late.lua"),
                "return { tag = \"d65\" }\n".to_string(),
            ));
        } else {
            files.push((format!("{dir}/placeholder.txt"), String::new()));
        }
    }
    files.push((
        "main.lua".to_string(),
        "local ok_first, first = pcall(require, \"d00.ok\")\n\
         local ok_miss, err_miss = pcall(require, \"d00.missing\")\n\
         local miss_load = 0\n\
         local miss_notfound = 0\n\
         if type(err_miss) == \"string\" then\n\
           if string.sub(err_miss, 1, 21) == \"error loading module \" then miss_load = 1 end\n\
           if string.sub(err_miss, 1, 7) == \"module \" then miss_notfound = 1 end\n\
         end\n\
         local ok_late, err_late = pcall(require, \"d65.late\")\n\
         local late_load = 0\n\
         local late_notfound = 0\n\
         if type(err_late) == \"string\" then\n\
           if string.sub(err_late, 1, 21) == \"error loading module \" then late_load = 1 end\n\
           if string.sub(err_late, 1, 7) == \"module \" then late_notfound = 1 end\n\
         end\n\
         return ok_first, first.tag, ok_miss, miss_load, miss_notfound, ok_late, late_load, late_notfound\n"
            .to_string(),
    ));
    write_case_files(&root, &files);
    let values = compile_and_run_file(&root.join("main.lua"))
        .expect("directory-count cap must not abort entry compilation");
    assert_eq!(
        values,
        vec![
            Value::Bool(true),
            Value::bytes(b"d00".to_vec()),
            Value::Bool(false),
            Value::Float(0.0),
            Value::Float(1.0),
            Value::Bool(false),
            Value::Float(1.0),
            Value::Float(0.0),
        ],
        "directories skipped at the 64-dir cap report a loading/resource error while scanned dirs keep missing"
    );
}

#[test]
fn require_module_catalog_exclusion_precedence_and_prefix_safety() {
    let root = exclusive_dir("lua-require-catalog-precedence");
    let mut files: Vec<(String, String)> = (0..130)
        .map(|index| (format!("big/f{index:03}.txt"), String::new()))
        .collect();
    files.push((
        "big/foo.lua".to_string(),
        "return { tag = \"big-foo\" }\n".to_string(),
    ));
    files.push((
        "big/init.lua".to_string(),
        "return { tag = \"big-init\" }\n".to_string(),
    ));
    files.push((
        "big.lua".to_string(),
        "return { tag = \"big-file\" }\n".to_string(),
    ));
    files.push((
        "big2/ok.lua".to_string(),
        "return { tag = \"big2-ok\" }\n".to_string(),
    ));
    files.push((
        "ready/foo.lua".to_string(),
        "return { tag = \"ready-foo\" }\n".to_string(),
    ));
    files.push((
        "main.lua".to_string(),
        "local big_file = require(\"big\")\n\
         local big2 = require(\"big2.ok\")\n\
         local ok_b2m, err_b2m = pcall(require, \"big2.missing\")\n\
         local b2m_notfound = 0\n\
         if type(err_b2m) == \"string\" and string.sub(err_b2m, 1, 7) == \"module \" then b2m_notfound = 1 end\n\
         package.path = \"./big/?.lua;./ready/?.lua\"\n\
         local ok_first, err_first = pcall(require, \"foo\")\n\
         local first_load = 0\n\
         if type(err_first) == \"string\" and string.sub(err_first, 1, 21) == \"error loading module \" then first_load = 1 end\n\
         local ok_retry, err_retry = pcall(require, \"foo\")\n\
         local retry_load = 0\n\
         if type(err_retry) == \"string\" and string.sub(err_retry, 1, 21) == \"error loading module \" then retry_load = 1 end\n\
         package.path = \"./ready/?.lua;./big/?.lua\"\n\
         local ready = require(\"foo\")\n\
         package.path = \"./big/?.lua;./ready/?.lua\"\n\
         local cached = require(\"foo\")\n\
         package.preload[\"big.pre\"] = function() return { tag = \"pre-wins\" } end\n\
         local pre = require(\"big.pre\")\n\
         return big_file.tag, big2.tag, ok_b2m, b2m_notfound, ok_first, first_load, ok_retry, retry_load, ready.tag, cached.tag, pre.tag\n"
            .to_string(),
    ));
    write_case_files(&root, &files);
    let values =
        compile_and_run_file(&root.join("main.lua")).expect("precedence and prefix control entry");
    assert_eq!(
        values,
        vec![
            Value::bytes(b"big-file".to_vec()),
            Value::bytes(b"big2-ok".to_vec()),
            Value::Bool(false),
            Value::Float(1.0),
            Value::Bool(false),
            Value::Float(1.0),
            Value::Bool(false),
            Value::Float(1.0),
            Value::bytes(b"ready-foo".to_vec()),
            Value::bytes(b"ready-foo".to_vec()),
            Value::bytes(b"pre-wins".to_vec()),
        ],
        "unknown earlier candidate must not be skipped for later ready candidate; prefix match is whole-segment; cache and preload win"
    );
}

#[test]
fn require_module_same_vm_reset_retires_roots_and_reinitializes() {
    let table_key = resource_key("lua.table");
    let dir = require_fixture_dir("gc_reset");
    let entry = dir.join("main.lua");
    let compiled = compile_source_file_with_options(
        &entry,
        strict_lua_compile_options().expect("strict options"),
    )
    .expect("compile gc_reset");
    let mut vm = bound_vm(&compiled.program, "gc_reset");
    assert_eq!(
        LuaCollection::run_vm(&mut vm, None).expect("run gc_reset"),
        VmStatus::Halted
    );
    let first = LuaCollection::product_values(&mut vm).expect("first product");
    assert_eq!(first.len(), 6, "module, state, snapshot and three scalars");
    let module = token_raw(&first[0]);
    let state = token_raw(&first[1]);
    let snapshot = token_raw(&first[2]);
    for raw in [module, state, snapshot] {
        assert!(
            live_key(&mut vm, raw, &table_key),
            "module roots must be canonical lua.table tokens"
        );
    }
    assert_eq!(first[3], Value::Float(1.0));
    assert_eq!(first[4], Value::bytes(b"gc_child".to_vec()));
    assert_eq!(first[5], Value::bytes(b"child".to_vec()));

    finish_reset(&mut vm);
    for raw in [module, state, snapshot] {
        assert!(
            !live_key(&mut vm, raw, &table_key),
            "reset must retire the old module and cache roots"
        );
    }

    assert_eq!(
        LuaCollection::run_vm(&mut vm, None).expect("fresh run after reset"),
        VmStatus::Halted
    );
    let second = LuaCollection::product_values(&mut vm).expect("second product");
    assert_eq!(second.len(), 6);
    for value in &second[..3] {
        let raw = token_raw(value);
        assert!(
            live_key(&mut vm, raw, &table_key),
            "the fresh run must build its own module roots"
        );
    }
    assert_eq!(
        second[3],
        Value::Float(1.0),
        "the fresh run must initialize the module independently"
    );
    assert_eq!(second[4], Value::bytes(b"gc_child".to_vec()));
    assert_eq!(second[5], Value::bytes(b"child".to_vec()));
}
