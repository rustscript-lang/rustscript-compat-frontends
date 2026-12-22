//! Short-circuit side effects at the production strict file entry.
//!
//! Each fixture binds a table field at 0, then a zero-argument function that
//! increments that field. The chunk binds `false and`, `true or`, `0 and` or
//! `nil or` of that call and returns the field, not the `and`/`or` result.
//! A skipped call leaves 0. A taken call leaves 1, so a second evaluation
//! would be visible. The branch is a runtime truthiness test: the root code
//! still has `Ceq`, `Not` and `Brfalse`, and the call is not folded away.

use std::path::{Path, PathBuf};

use pd_vm_compat_frontends::{
    LuaCollection, install_lua_runtime, register_lua_hosts, strict_lua_compile_options,
};
use vm::{CompileSourceFileOptions, HostFunctionRegistry, OpCode, Value, Vm, VmStatus};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/short-circuit")
        .join(name)
}

fn strict_options() -> CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn compile(name: &str) -> vm::CompiledProgram {
    vm::compile_source_file_with_options(fixture(name), strict_options())
        .unwrap_or_else(|error| panic!("{name} must compile: {error}"))
}

fn run_fixture(name: &str) -> Vec<Value> {
    let compiled = compile(name);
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

fn count_op(code: &[u8], op: OpCode) -> usize {
    let mut ip = 0;
    let mut found = 0;
    while ip < code.len() {
        let decoded = OpCode::try_from(code[ip]).expect("known opcode");
        if decoded == op {
            found += 1;
        }
        ip += 1 + decoded.operand_len();
    }
    found
}

fn assert_runtime_branch(name: &str) {
    let compiled = compile(name);
    let listing = vm::disassemble_program(&compiled.program);
    assert!(
        compiled
            .program
            .imports
            .iter()
            .any(|import| import.name == "lua_value::truthy"),
        "{name} folded the truthiness test\n{listing}"
    );
    assert!(
        count_op(&compiled.program.code, OpCode::Brfalse) >= 1,
        "{name} folded the short-circuit branch\n{listing}"
    );
}

#[test]
fn false_and_skips_the_right_call() {
    assert_eq!(run_fixture("false-and.lua"), vec![Value::Float(0.0)]);
    assert_runtime_branch("false-and.lua");
}

#[test]
fn true_or_skips_the_right_call() {
    assert_eq!(run_fixture("true-or.lua"), vec![Value::Float(0.0)]);
    assert_runtime_branch("true-or.lua");
}

#[test]
fn zero_and_runs_the_right_call_once() {
    assert_eq!(
        run_fixture("zero-and.lua"),
        vec![Value::Float(1.0)],
        "0 is truthy, so bump must run once; 2 would mean the call ran twice"
    );
    assert_runtime_branch("zero-and.lua");
}

#[test]
fn nil_or_runs_the_right_call_once() {
    assert_eq!(
        run_fixture("nil-or.lua"),
        vec![Value::Float(1.0)],
        "nil is falsy, so bump must run once; 2 would mean the call ran twice"
    );
    assert_runtime_branch("nil-or.lua");
}
