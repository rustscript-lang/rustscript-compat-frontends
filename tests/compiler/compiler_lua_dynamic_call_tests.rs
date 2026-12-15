//! The Lua dynamic call boundary at the production strict file entry.
//!
//! Three real `.lua` fixtures state the boundary rules this slice observes:
//!
//! - `extra-argument-side-effect.lua`: the callee reads one parameter and the
//!   call supplies a second argument whose table write must still run;
//! - `missing-argument-nil.lua`: the callee reads two parameters and the call
//!   supplies one, so the missing parameter must read as nil;
//! - `parenthesized-call-one-value.lua`: parentheses must force a two-result
//!   call to one value, leaving the second destination nil.
//!
//! Observation at candidate `d259b55`: the sealed S1a profile refuses each
//! source at Plan phase before any IR or VM exists. The earliest unsupported
//! node is the plain `local function` declaration, reported as
//! `UnsupportedStatement { shape: "local function" }` over the whole
//! declaration. The file entry keeps that full span in the message and maps
//! `ParseError::span` to the declaration's first line.
//!
//! These tests pin the refusal, not the Lua rules: there is no product program
//! to run for (a), (b) or (c) until the sealed profile admits a plain local
//! function with a dynamic call site. The control test runs an admitted scalar
//! chunk through the same options and the same product VM, so a refusal is not
//! a harness failure.

use std::path::{Path, PathBuf};

use pd_vm_compat_frontends::{
    install_lua_runtime, register_lua_hosts, strict_lua_compile_options, LuaCollection,
};
use vm::{
    CompileSourceFileOptions, HostFunctionRegistry, ParseError, SourceError, SourcePathError, Span,
    Value, Vm, VmStatus,
};

/// Whole `local function` statement refused first in each boundary fixture.
const EXTRA_CALLEE: &str = concat!("local function callee(value)\n", "  return value\n", "end",);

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
    let compiled = compile("admitted-control.lua").expect("admitted control compiles");
    let mut vm = Vm::new(compiled.program.with_local_count(compiled.locals));
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("canonical host registration");
    registry
        .bind_vm_cached(&mut vm)
        .expect("exact schema binding");
    install_lua_runtime(&mut vm, LuaCollection::Enabled).expect("canonical per-VM state");
    assert_eq!(vm.run().expect("control run"), VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Float(7.0)]);
}

#[test]
fn strict_extra_side_effect_argument_is_refused_at_plan() {
    assert_plan_refusal("extra-argument-side-effect.lua", EXTRA_CALLEE);
}

#[test]
fn strict_missing_argument_is_refused_at_plan() {
    assert_plan_refusal("missing-argument-nil.lua", MISSING_PROBE);
}

#[test]
fn strict_parenthesized_call_is_refused_at_plan() {
    assert_plan_refusal("parenthesized-call-one-value.lua", PARENTHESIZED_PAIR);
}
