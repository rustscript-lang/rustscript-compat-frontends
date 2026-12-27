//! Table-index parallel assignment through the strict file entry.
//!
//! Verifies that parallel assignments evaluate all left-hand targets and
//! right-hand values before any store takes effect.

use std::path::{Path, PathBuf};

use pd_vm_compat_frontends::{
    LuaCollection, install_lua_runtime, register_lua_hosts, strict_lua_compile_options,
};
use vm::{CompileSourceFileOptions, HostFunctionRegistry, Value, Vm, VmStatus};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/parallel-index")
        .join(name)
}

fn strict_options() -> CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn run_compiled(compiled: vm::CompiledProgram) -> Vec<Value> {
    let mut vm = Vm::new(compiled.program.with_local_count(compiled.locals));
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("canonical host registration");
    registry
        .bind_vm_cached(&mut vm)
        .expect("exact schema binding");
    install_lua_runtime(&mut vm, LuaCollection::Enabled).expect("canonical per-VM state");
    assert_eq!(vm.run().expect("fixture run"), VmStatus::Halted);
    LuaCollection::product_values(&mut vm).expect("project lua values")
}

fn run_fixture(name: &str) -> Vec<Value> {
    let compiled = vm::compile_source_file_with_options(fixture(name), strict_options())
        .expect("strict fixture compiles");
    run_compiled(compiled)
}

fn run_source(source: &str) -> Vec<Value> {
    let compiled = vm::compile_source_with_flavor_and_options(
        source,
        pd_vm_compat_frontends::LUA_FLAVOR,
        strict_options(),
    )
    .expect("strict source compiles");
    run_compiled(compiled)
}

#[test]
fn strict_index_value_swap_halts_at_4207() {
    let stack = run_fixture("value-swap.lua");
    assert_eq!(stack, vec![Value::Float(4207.0)]);
    eprintln!("PARALLEL_INDEX fixture=value-swap.lua status=Halted result=4207");
}

#[test]
fn strict_saved_index_write_halts_at_1322() {
    let stack = run_fixture("index-save.lua");
    assert_eq!(stack, vec![Value::Float(1322.0)]);
    eprintln!("PARALLEL_INDEX fixture=index-save.lua status=Halted result=1322");
}

#[test]
fn unswapped_index_copy_preserves_order() {
    let source = "local t = {7, 42}\nt[1], t[2] = t[1], t[2]\nreturn t[1] * 100 + t[2]\n";
    assert_eq!(run_source(source), vec![Value::Float(742.0)]);
}

#[test]
fn renamed_table_index_swap_halts_at_4207() {
    let source = "local u = {7, 42}\nu[1], u[2] = u[2], u[1]\nreturn u[1] * 100 + u[2]\n";
    assert_eq!(run_source(source), vec![Value::Float(4207.0)]);
}

#[test]
fn parallel_index_write_with_updated_index_uses_saved_index() {
    let source =
        "local t = {7, 42}\nlocal i = 1\nt[i], i = 9, 3\nreturn t[1] * 100 + t[2] * 10 + i\n";
    assert_eq!(run_source(source), vec![Value::Float(1323.0)]);
}
