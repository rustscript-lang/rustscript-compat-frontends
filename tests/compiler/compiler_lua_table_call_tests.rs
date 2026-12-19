//! Table `__call` through the strict file entry.
//!
//! `call.lua` stores one function as `mt.__call`, sets that metatable, and
//! calls the table. The receiver is the first argument. The halted stack is
//! `42`. A function expression outside this chunk stays refused.

use std::path::{Path, PathBuf};

use pd_vm_compat_frontends::{
    LuaCollection, install_lua_runtime, register_lua_hosts, strict_lua_compile_options,
};
use vm::{
    CompileSourceFileOptions, HostFunctionRegistry, SourceError, SourceFlavor, SourcePathError,
    Value, Vm, VmStatus,
};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/table-call")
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
    assert_eq!(vm.run().expect("fixture run"), VmStatus::Halted);
    vm.stack().to_vec()
}

#[test]
fn strict_table_call_halts_at_forty_two() {
    let stack = run_fixture("call.lua");
    assert_eq!(stack, vec![Value::Float(42.0)]);
    eprintln!("TABLE_CALL fixture=call.lua status=Halted result=42");
}

#[test]
fn function_value_without_the_call_keeps_the_value_refusal() {
    let source = "local obj = {}\nlocal mt = {}\nmt.__call = function(self, x) return x + 1 end\n";
    let (start, end) = at(source, "function(self, x) return x + 1 end");
    assert_plan_refusal(source, start, end, "UnsupportedExpression", "value expression");
}

#[test]
fn table_call_without_metatable_keeps_the_bound_callee_refusal() {
    let source = "local obj = {}\nreturn obj(41)\n";
    let start = source.rfind("obj(").expect("call");
    assert_plan_refusal(
        source,
        start,
        start + "obj".len(),
        "UnsupportedCall",
        "lexically bound callee",
    );
}

#[test]
fn bare_add_keeps_the_non_call_return_refusal() {
    let source = "return 1 + 1\n";
    let (start, end) = at(source, "1 + 1");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedExpression",
        "non-call return value",
    );
}

#[test]
fn literal_on_the_left_of_the_body_keeps_the_value_refusal() {
    let source = "local obj = {}\nlocal mt = {}\nmt.__call = function(self, x) return 1 + x end\nsetmetatable(obj, mt)\nreturn obj(41)\n";
    let (start, end) = at(source, "function(self, x) return 1 + x end");
    assert_plan_refusal(source, start, end, "UnsupportedExpression", "value expression");
}

fn assert_plan_refusal(source: &str, start: usize, end: usize, kind: &str, shape: &str) {
    let line_start = source[..start]
        .rfind('\n')
        .map(|index| index + 1)
        .unwrap_or(0);
    let line_end = source[start..]
        .find('\n')
        .map(|offset| start + offset)
        .unwrap_or(source.len());
    let error = refusal(source);
    let span_text = format!("Plan refusal at bytes {start}..{end} ");
    assert!(
        error.message.starts_with(&span_text),
        "{source}\n{}",
        error.message
    );
    assert!(
        error
            .message
            .contains(&format!("{kind} {{ shape: \"{shape}\" }}")),
        "{source}\n{}",
        error.message
    );
    let span = error.span.expect("plan span");
    assert_eq!(span.lo, line_start, "{source}\n{}", error.message);
    assert_eq!(span.hi, line_end, "{source}\n{}", error.message);
    assert_eq!(
        error.line,
        source[..start].matches('\n').count() + 1,
        "{source}"
    );
}

fn at(source: &str, needle: &str) -> (usize, usize) {
    assert_eq!(
        source.matches(needle).count(),
        1,
        "needle must occur once: {needle:?} in {source:?}"
    );
    let start = source.find(needle).expect("needle");
    (start, start + needle.len())
}

fn refusal(source: &str) -> vm::ParseError {
    let error = match vm::compile_source_with_flavor_and_options(
        source,
        SourceFlavor::Lua,
        strict_options(),
    ) {
        Ok(_) => panic!("strict source admitted: {source}"),
        Err(error) => error,
    };
    match error {
        SourcePathError::Source(SourceError::Parse(parse))
        | SourcePathError::SourceWithMap {
            error: SourceError::Parse(parse),
            ..
        } => parse,
        other => panic!("expected a Lua plan refusal, got {other:?}"),
    }
}
