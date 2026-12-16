//! The Lua dynamic call boundary at the production strict file entry.
//!
//! The real `.lua` fixtures state the boundary rules this slice observes:
//!
//! - `extra-argument-kept-value.lua`: the callee reads one parameter and the
//!   call supplies a second argument whose expression is evaluated first; the
//!   callee reads only `value`, so the chunk returns 1;
//! - `extra-argument-side-effect.lua`: the same call, but the chunk reads the
//!   table entry the extra argument wrote, so a returned 78 = 1 + 77 proves
//!   both that the side effect ran and that the callee ignored its extra
//!   argument's value;
//! - `missing-argument-executes.lua`: the callee reads two parameters and the
//!   call supplies one, so the missing parameter must read as nil; the callee
//!   returns its second parameter, so the chunk result is nil and the halted
//!   stack holds `Null`;
//! - `parenthesized-call-single-result.lua`: a zero-parameter callee returns
//!   two literals and its parenthesized call binds one value plus nil, so the
//!   chunk returns 11 even though the callee produced 11 and 22;
//! - `tail-collect-two-values.lua`: a zero-parameter `tail` returns `pair()`
//!   in tail position, which forwards both of `pair`'s values, so a two-name
//!   assignment binds 11 and 22 and the chunk returns 11 + 22 = 33;
//! - `missing-argument-nil.lua`: a two-parameter probe whose body branches on
//!   nil — still refused, because its body is not the sealed `return second`
//!   shape;
//! - `parenthesized-call-one-value.lua`: parentheses must force a two-result
//!   call to one value — still refused, because its multi-statement body
//!   (`if second == nil then ...`) is outside the sealed grammar.
//!
//! The admitted grammars are documented in `plan/dynamic_call.rs`: four narrow
//! `local function`/call/terminal shapes. Shapes outside those grammars keep
//! the original strict refusal at plan phase, reported over the whole
//! declaration as `UnsupportedStatement { shape: "local function" }`. The file
//! entry keeps that full span in the message and maps `ParseError::span` to
//! the declaration's first line.
//!
//! The control test runs an admitted scalar chunk through the same options and
//! the same product VM, so a refusal is not a harness failure.

use std::path::{Path, PathBuf};

use pd_vm_compat_frontends::{
    LuaCollection, install_lua_runtime, register_lua_hosts, strict_lua_compile_options,
};
use vm::{
    CompileSourceFileOptions, HostFunctionRegistry, ParseError, SourceError, SourcePathError, Span,
    Value, Vm, VmStatus,
};

const MISSING_PROBE: &str = concat!(
    "local function probe(first, second)\n",
    "  if second == nil then\n",
    "    return first\n",
    "  end\n",
    "  return 0\n",
    "end",
);

const PARENTHESIZED_PAIR: &str = concat!("local function pair()\n", "  return 11, 22\n", "end",);

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/dynamic-call-boundary")
        .join(name)
}

fn strict_options() -> CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn compile(name: &str) -> Result<vm::CompiledProgram, SourcePathError> {
    vm::compile_source_file_with_options(fixture(name), strict_options())
}

/// Compile one fixture through the strict file entry and run it on the product
/// VM with the canonical host registration. Returns the halted stack.
fn run_fixture(name: &str) -> Vec<Value> {
    let compiled = compile(name).expect("strict fixture compiles");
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

fn parse_refusal(error: &SourcePathError) -> &ParseError {
    match error {
        SourcePathError::Source(SourceError::Parse(parse))
        | SourcePathError::SourceWithMap {
            error: SourceError::Parse(parse),
            ..
        } => parse,
        other => panic!("expected a Lua parse refusal, got {other:?}"),
    }
}

/// Compiles the fixture through the strict file entry and requires the exact
/// Plan refusal at the single `declaration` statement.
///
/// The expected span is derived from the fixture bytes, and the declaration
/// must occur exactly once, so the pinned numbers cannot silently drift.
fn assert_plan_refusal(name: &str, declaration: &str) {
    let source = std::fs::read_to_string(fixture(name)).expect("read boundary fixture");
    assert_eq!(
        source.matches(declaration).count(),
        1,
        "{name}: the declaration must occur exactly once"
    );
    let start = source.find(declaration).expect("declaration start");
    let end = start + declaration.len();
    let line = source[..start].matches('\n').count() + 1;
    let mapped_end = start + declaration.split('\n').next().expect("first line").len();
    let message = format!(
        "Plan refusal at bytes {start}..{end} (line {line}, column 1): \
         UnsupportedStatement {{ shape: \"local function\" }}"
    );
    let error = match compile(name) {
        Ok(_) => panic!("{name}: strict source admitted; the boundary fixture must stay refused"),
        Err(error) => error,
    };
    let parse = parse_refusal(&error);
    assert_eq!(parse.message, message, "{name}: refusal message");
    assert_eq!(parse.line, line, "{name}: refusal line");
    assert_eq!(
        parse.span,
        Some(Span::new(0, start, mapped_end)),
        "{name}: mapped refusal span"
    );
    eprintln!(
        "DYNAMIC_CALL fixture={name} phase=Plan planner_span={start}..{end} \
         mapped_span={start}..{mapped_end} message={message:?}"
    );
}

#[test]
fn strict_admitted_control_halts_on_the_product_vm() {
    assert_eq!(run_fixture("admitted-control.lua"), vec![Value::Float(7.0)]);
}

/// The exact target shape: the callee reads only `value`, so the returned
/// scalar is the first argument even though a second argument expression was
/// evaluated.
#[test]
fn strict_extra_argument_kept_value_returns_one() {
    let stack = run_fixture("extra-argument-kept-value.lua");
    assert_eq!(stack, vec![Value::Float(1.0)]);
    eprintln!("DYNAMIC_CALL fixture=extra-argument-kept-value.lua status=Halted result=1");
}

/// The side effect must land before the one-argument call, and its 9 must not
/// be passed to the callee. The chunk reads the written entry back through the
/// captured table, so 1 + 77 = 78 proves both rules at once.
#[test]
fn strict_extra_argument_side_effect_writes_the_captured_table() {
    let stack = run_fixture("extra-argument-side-effect.lua");
    assert_eq!(stack, vec![Value::Float(78.0)]);
    eprintln!(
        "DYNAMIC_CALL fixture=extra-argument-side-effect.lua status=Halted \
         kept=1 observed=77 sum=78"
    );
}

#[test]
fn strict_missing_argument_binds_nil_and_returns_null() {
    let stack = run_fixture("missing-argument-executes.lua");
    assert_eq!(stack, vec![Value::Null]);
    eprintln!("DYNAMIC_CALL fixture=missing-argument-executes.lua status=Halted result=nil");
}

#[test]
fn strict_missing_argument_is_refused_at_plan() {
    assert_plan_refusal("missing-argument-nil.lua", MISSING_PROBE);
}

/// `local first, second = (pair())` where `pair` returns `11, 22`: the
/// parentheses force the call to exactly one value, so the chunk returns 11
/// and the second binding holds nil.
#[test]
fn strict_parenthesized_call_binds_one_value_and_nil() {
    let stack = run_fixture("parenthesized-call-single-result.lua");
    assert_eq!(stack, vec![Value::Float(11.0)]);
    eprintln!(
        "DYNAMIC_CALL fixture=parenthesized-call-single-result.lua status=Halted \
         first=11 second=nil"
    );
}

#[test]
fn strict_parenthesized_call_is_refused_at_plan() {
    assert_plan_refusal("parenthesized-call-one-value.lua", PARENTHESIZED_PAIR);
}

/// `local function tail() return pair() end` forwards every result of `pair()`
/// because the call sits in tail position, so `local first, second = tail()`
/// binds 11 and 22 and the chunk returns 11 + 22 = 33.
#[test]
fn strict_tail_call_forwards_both_results() {
    let stack = run_fixture("tail-collect-two-values.lua");
    assert_eq!(stack, vec![Value::Float(33.0)]);
    eprintln!(
        "DYNAMIC_CALL fixture=tail-collect-two-values.lua status=Halted first=11 second=22 sum=33"
    );
}
