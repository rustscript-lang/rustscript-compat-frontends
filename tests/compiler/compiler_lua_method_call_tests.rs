//! Colon method call through the strict file entry.
//!
//! `method.lua` defines `obj:add` and calls it. `self` is the receiver, not a
//! source parameter. The call evaluates that receiver once. The halted stack
//! is `10`.

use std::path::{Path, PathBuf};

use pd_vm_compat_frontends::{
    LuaCollection, install_lua_runtime, register_lua_hosts, strict_lua_compile_options,
};
use vm::{CompileSourceFileOptions, HostFunctionRegistry, Value, Vm, VmStatus};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/method-call")
        .join(name)
}

fn strict_options() -> CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn run_fixture(name: &str) -> Vec<Value> {
    let compiled = vm::compile_source_file_with_options(fixture(name), strict_options())
        .expect("strict fixture compiles");
    let mut vm = Vm::new(compiled.program.with_local_count(compiled.locals));
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("canonical host registration");
    registry
        .bind_vm_cached(&mut vm)
        .expect("exact schema binding");
    install_lua_runtime(&mut vm, LuaCollection::Enabled).expect("canonical per-VM state");
    assert_eq!(
        LuaCollection::run_vm(&mut vm, None).expect("fixture run"),
        VmStatus::Halted
    );
    LuaCollection::product_values(&mut vm).expect("lua value projection")
}

#[test]
fn strict_method_call_halts_at_ten() {
    let stack = run_fixture("method.lua");
    assert_eq!(stack, vec![Value::Float(10.0)]);
    eprintln!("METHOD_CALL fixture=method.lua status=Halted result=10");
}
