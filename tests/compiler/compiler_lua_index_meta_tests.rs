//! Table `__index` and `__newindex` through the strict file entry.
//!
//! `index.lua` reads `n` from the table stored in `mt.__index` and halts at
//! `7`. `newindex.lua` writes `9` through `mt.__newindex` and halts at the
//! value stored on `store`. A missing metatable, a function metamethod, a
//! different literal, `rawget`, and `return 1 + 1` stay refused.

use std::path::{Path, PathBuf};

use pd_vm_compat_frontends::{
    install_lua_runtime, register_lua_hosts, strict_lua_compile_options, LuaCollection,
};
use vm::{
    CompileSourceFileOptions, HostFunctionRegistry, SourceError, SourceFlavor, SourcePathError,
    Value, Vm, VmStatus,
};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/index-meta")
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
fn function_index_keeps_the_value_refusal() {
    let source = "local obj = {}\nlocal mt = {}\nmt.__index = function(self, key) return 7 end\nsetmetatable(obj, mt)\nreturn obj.n\n";
    let (start, end) = at(source, "function(self, key) return 7 end");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedExpression",
        "value expression",
    );
}

#[test]
fn function_newindex_keeps_the_value_refusal() {
    let source = "local obj = {}\nlocal store = {}\nlocal mt = {}\nmt.__newindex = function(self, key, value) end\nsetmetatable(obj, mt)\nobj.n = 9\nreturn store.n\n";
    let (start, end) = at(source, "function(self, key, value) end");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedExpression",
        "value expression",
    );
}

#[test]
fn index_without_metatable_keeps_the_constructor_refusal() {
    let source = "local fallback = { n = 7 }\nlocal obj = {}\nlocal mt = {}\nmt.__index = fallback\nreturn obj.n\n";
    let (start, end) = at(source, "n = 7");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedExpression",
        "numeric list item must be a finite decimal number literal",
    );
}

#[test]
fn other_index_literal_keeps_the_constructor_refusal() {
    let source = "local fallback = { n = 8 }\nlocal obj = {}\nlocal mt = {}\nmt.__index = fallback\nsetmetatable(obj, mt)\nreturn obj.n\n";
    let (start, end) = at(source, "n = 8");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedExpression",
        "numeric list item must be a finite decimal number literal",
    );
}

#[test]
fn rawget_keeps_the_constructor_refusal() {
    let source = "local fallback = { n = 7 }\nlocal obj = {}\nlocal mt = {}\nmt.__index = fallback\nsetmetatable(obj, mt)\nreturn rawget(obj, \"n\")\n";
    let (start, end) = at(source, "n = 7");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedExpression",
        "numeric list item must be a finite decimal number literal",
    );
}

#[test]
fn own_field_keeps_the_constructor_refusal() {
    let source = "local fallback = { n = 7 }\nlocal obj = { n = 1 }\nlocal mt = {}\nmt.__index = fallback\nsetmetatable(obj, mt)\nreturn obj.n\n";
    let (start, end) = at(source, "n = 7");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedExpression",
        "numeric list item must be a finite decimal number literal",
    );
}

#[test]
fn other_newindex_literal_keeps_the_field_read_refusal() {
    let source = "local obj = {}\nlocal store = {}\nlocal mt = {}\nmt.__newindex = store\nsetmetatable(obj, mt)\nobj.n = 8\nreturn store.n\n";
    let (start, end) = at(source, "store.n");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedCall",
        "method or complex call chain",
    );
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
