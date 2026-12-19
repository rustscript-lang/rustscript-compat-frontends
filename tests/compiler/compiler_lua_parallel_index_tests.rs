//! Table-index parallel assignment through the strict file entry.
//!
//! Both chunks save every right-hand value and every left-hand index before
//! either write. `value-swap.lua` halts at `4207`. Writing the first slot
//! before reading the second would halt at `4242`. `index-save.lua` halts at
//! `1322`, which is `9 * 100 + 42 * 10 + 2`. Updating `i` before the left
//! index is read would write `t[2]` and halt at `792`.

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
        .join("tests/fixtures/luajit/parallel-index")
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
fn unswapped_index_copy_keeps_the_width_refusal() {
    let source = "local t = {7, 42}\nt[1], t[2] = t[1], t[2]\nreturn t[1] * 100 + t[2]\n";
    let (start, end) = at(source, "t[1], t[2] = t[1], t[2]");
    assert_plan_refusal(source, start, end, "UnsupportedStatement", "assignment width");
}

#[test]
fn renamed_table_keeps_the_width_refusal() {
    let source = "local u = {7, 42}\nu[1], u[2] = u[2], u[1]\nreturn u[1] * 100 + u[2]\n";
    let (start, end) = at(source, "u[1], u[2] = u[2], u[1]");
    assert_plan_refusal(source, start, end, "UnsupportedStatement", "assignment width");
}

#[test]
fn other_assigned_literal_keeps_the_width_refusal() {
    let source = "local t = {7, 42}\nlocal i = 1\nt[i], i = 9, 3\nreturn t[1] * 100 + t[2] * 10 + i\n";
    let (start, end) = at(source, "t[i], i = 9, 3");
    assert_plan_refusal(source, start, end, "UnsupportedStatement", "assignment width");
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
