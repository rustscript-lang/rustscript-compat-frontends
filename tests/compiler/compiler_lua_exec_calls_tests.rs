//! Call-boundary shapes at the production strict file entry.
//!
//! `select-count.lua` distinguishes a zero-result call from a call that
//! returns one nil. The pcall fixtures return a guest completion value.
//! Fuel and epoch yields stay VM statuses; this shape has no host call, so
//! a transport fault is not reachable here.

use std::path::{Path, PathBuf};

use pd_vm_compat_frontends::{
    LuaCollection, install_lua_runtime, register_lua_hosts, strict_lua_compile_options,
};
use vm::{CompileSourceFileOptions, HostFunctionRegistry, Value, Vm, VmStatus, VmYieldReason};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/exec-calls")
        .join(name)
}

fn strict_options() -> CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn prepare(name: &str) -> Vm {
    let compiled = vm::compile_source_file_with_options(fixture(name), strict_options())
        .expect("strict fixture compiles");
    let mut vm = Vm::new(compiled.program.with_local_count(compiled.locals));
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("canonical host registration");
    registry
        .bind_vm_cached(&mut vm)
        .expect("exact schema binding");
    install_lua_runtime(&mut vm, LuaCollection::Enabled).expect("canonical per-VM state");
    vm
}

fn run_fixture(name: &str) -> Vec<Value> {
    let mut vm = prepare(name);
    assert_eq!(
        LuaCollection::run_vm(&mut vm, None).expect("fixture run"),
        VmStatus::Halted
    );
    LuaCollection::product_values(&mut vm).expect("lua value projection")
}

#[test]
fn select_count_distinguishes_zero_results_from_one_nil() {
    assert_eq!(
        run_fixture("select-count.lua"),
        vec![Value::Float(1.0)],
        "0 * 10 + 1 distinguishes a zero-result call from one nil"
    );
}

#[test]
fn pcall_success_returns_true_and_the_callee_values() {
    assert_eq!(
        run_fixture("pcall-success.lua"),
        vec![Value::Float(16.0)],
        "true status forwards 7 + 9; a false status would return 0"
    );
}

#[test]
fn pcall_guest_error_returns_false_and_the_message() {
    let stack = run_fixture("pcall-guest-error.lua");
    assert_eq!(
        stack.len(),
        1,
        "a true status would return the string ok, not an empty stack"
    );
    match &stack[0] {
        Value::Bytes(message) => assert_eq!(message.as_ref(), b"guest"),
        Value::String(message) => assert_eq!(message.as_str(), "guest"),
        other => panic!("guest error must halt with the message, got {other:?}"),
    }
}

#[test]
fn xpcall_handler_is_called_with_the_guest_error() {
    assert_eq!(
        run_fixture("xpcall-handler.lua"),
        vec![Value::Float(41.0)],
        "41 is the handler result; the original message or 0 means it did not run"
    );
}

#[test]
fn pcall_fuel_yield_is_not_the_guest_message() {
    let mut vm = prepare("pcall-guest-error.lua");
    vm.set_fuel_check_interval(1).expect("fuel interval");
    vm.set_fuel(1);
    assert_eq!(vm.run().expect("fuel run"), VmStatus::Yielded);
    assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
    assert!(
        !vm.stack()
            .iter()
            .any(|value| matches!(value, Value::String(message) if message.as_str() == "guest")),
        "fuel exhaustion must stay a VM yield, not the guest message"
    );
}

#[test]
fn pcall_epoch_yield_is_not_the_guest_message() {
    let mut vm = prepare("pcall-guest-error.lua");
    vm.clear_fuel();
    vm.set_epoch_check_interval(1).expect("epoch interval");
    vm.set_epoch_deadline(0).expect("epoch deadline");
    assert_eq!(vm.run().expect("epoch run"), VmStatus::Yielded);
    assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Epoch));
    assert!(
        !vm.stack()
            .iter()
            .any(|value| matches!(value, Value::String(message) if message.as_str() == "guest")),
        "cancellation must stay a VM yield, not the guest message"
    );
}
