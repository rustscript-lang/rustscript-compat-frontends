//! Table `__call` through the strict file entry.
//!
//! Covers `__call` metamethod dispatch (receiver passed as first argument),
//! function values without an immediate call, and runtime guest error when
//! calling a table without `__call`.

use std::path::{Path, PathBuf};

use pd_vm_compat_frontends::{
    LuaCollection, install_lua_runtime, register_lua_hosts, strict_lua_compile_options,
};
use vm::{CompileSourceFileOptions, HostFunctionRegistry, Value, Vm, VmError, VmStatus};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/table-call")
        .join(name)
}

fn strict_options() -> CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn run_compiled(compiled: vm::CompiledProgram) -> Result<Vec<Value>, VmError> {
    let mut vm = Vm::new(compiled.program.with_local_count(compiled.locals));
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("canonical host registration");
    registry
        .bind_vm_cached(&mut vm)
        .expect("exact schema binding");
    install_lua_runtime(&mut vm, LuaCollection::Enabled).expect("canonical per-VM state");
    assert_eq!(vm.run()?, VmStatus::Halted);
    LuaCollection::product_values(&mut vm)
}

fn run_fixture(name: &str) -> Vec<Value> {
    let compiled = vm::compile_source_file_with_options(fixture(name), strict_options())
        .expect("strict fixture compiles");
    run_compiled(compiled).expect("fixture run")
}

fn run_source(source: &str) -> Result<Vec<Value>, VmError> {
    let compiled = vm::compile_source_with_flavor_and_options(
        source,
        pd_vm_compat_frontends::LUA_FLAVOR,
        strict_options(),
    )
    .expect("strict source compiles");
    run_compiled(compiled)
}

#[test]
fn strict_table_call_halts_at_forty_two() {
    let stack = run_fixture("call.lua");
    assert_eq!(stack, vec![Value::Float(42.0)]);
    eprintln!("TABLE_CALL fixture=call.lua status=Halted result=42");
}

#[test]
fn function_value_without_call_executes_cleanly() {
    let source = "local obj = {}\nlocal mt = {}\nmt.__call = function(self, x) return x + 1 end\n";
    assert_eq!(run_source(source).expect("run"), Vec::<Value>::new());
}

#[test]
fn table_call_without_metatable_raises_guest_error() {
    let source = "local obj = {}\nreturn obj(41)\n";
    let err = run_source(source).expect_err("calling plain table must fail at runtime");
    let msg = err.to_string();
    assert!(
        msg.contains("attempt to call") && msg.contains("table value"),
        "unexpected error: {msg}"
    );
}

#[test]
fn table_call_with_literal_on_left_of_body_halts_at_forty_two() {
    let source = "local obj = {}\nlocal mt = {}\nmt.__call = function(self, x) return 1 + x end\nsetmetatable(obj, mt)\nreturn obj(41)\n";
    assert_eq!(run_source(source).expect("run"), vec![Value::Float(42.0)]);
}
