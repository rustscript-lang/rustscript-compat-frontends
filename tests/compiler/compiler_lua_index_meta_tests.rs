//! Table `__index` and `__newindex` through the strict file entry.
//!
//! Covers both table-valued and function-valued `__index`/`__newindex`,
//! missing metatables, `rawget` bypass, and own-field shadowing through the
//! production strict Lua pipeline.

use std::path::{Path, PathBuf};

use pd_vm_compat_frontends::{
    LuaCollection, install_lua_runtime, register_lua_hosts, strict_lua_compile_options,
};
use vm::{CompileSourceFileOptions, HostFunctionRegistry, Value, Vm, VmStatus};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/index-meta")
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
fn strict_index_fallback_halts_at_seven() {
    let stack = run_fixture("index.lua");
    assert_eq!(stack, vec![Value::Float(7.0)]);
    eprintln!("INDEX_META fixture=index.lua status=Halted result=7");
}

#[test]
fn strict_newindex_store_halts_at_nine() {
    let stack = run_fixture("newindex.lua");
    assert_eq!(stack, vec![Value::Float(9.0)]);
    eprintln!("INDEX_META fixture=newindex.lua status=Halted result=9");
}

#[test]
fn function_index_dispatches_and_returns_value() {
    let source = "local obj = {}\nlocal mt = {}\nmt.__index = function(self, key) return 7 end\nsetmetatable(obj, mt)\nreturn obj.n\n";
    assert_eq!(run_source(source), vec![Value::Float(7.0)]);
}

#[test]
fn function_newindex_dispatches_with_receiver_key_and_value() {
    let source = "local obj = {}\nlocal store = {}\nlocal mt = {}\nmt.__newindex = function(self, key, value) store[key] = value end\nsetmetatable(obj, mt)\nobj.n = 9\nreturn store.n, rawget(obj, 'n')\n";
    assert_eq!(run_source(source), vec![Value::Float(9.0), Value::Null]);
}

#[test]
fn index_without_metatable_returns_nil() {
    let source = "local fallback = { n = 7 }\nlocal obj = {}\nlocal mt = {}\nmt.__index = fallback\nreturn obj.n\n";
    assert_eq!(run_source(source), vec![Value::Null]);
}

#[test]
fn other_index_literal_reads_fallback_value() {
    let source = "local fallback = { n = 8 }\nlocal obj = {}\nlocal mt = {}\nmt.__index = fallback\nsetmetatable(obj, mt)\nreturn obj.n\n";
    assert_eq!(run_source(source), vec![Value::Float(8.0)]);
}

#[test]
fn rawget_bypasses_index_metamethod() {
    let source = "local fallback = { n = 7 }\nlocal obj = {}\nlocal mt = {}\nmt.__index = fallback\nsetmetatable(obj, mt)\nreturn rawget(obj, \"n\")\n";
    assert_eq!(run_source(source), vec![Value::Null]);
}

#[test]
fn own_field_shadows_index_metamethod() {
    let source = "local fallback = { n = 7 }\nlocal obj = { n = 1 }\nlocal mt = {}\nmt.__index = fallback\nsetmetatable(obj, mt)\nreturn obj.n\n";
    assert_eq!(run_source(source), vec![Value::Float(1.0)]);
}

#[test]
fn other_newindex_literal_stores_value_on_backing_table() {
    let source = "local obj = {}\nlocal store = {}\nlocal mt = {}\nmt.__newindex = store\nsetmetatable(obj, mt)\nobj.n = 8\nreturn store.n\n";
    assert_eq!(run_source(source), vec![Value::Float(8.0)]);
}
