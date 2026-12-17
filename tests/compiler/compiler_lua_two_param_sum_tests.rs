//! The two-parameter direct sum at the production strict file entry.
//!
//! The sealed shape is one two-parameter `local function` whose body is
//! exactly `return <first> + <second>`, followed by a terminal
//! `return <function>(<literal>, <literal>)`. Both arguments are canonical
//! decimal integers, or one unary minus of one. The chunk imports nothing:
//! the closure captures nothing and the call passes two arguments.
//!
//! A near-miss keeps the original strict refusal at plan phase. The surfaced
//! span is the first line of the `local function` statement; the plan message
//! cites the whole statement. Both ranges are derived from the source bytes.

use std::path::{Path, PathBuf};

use pd_vm_compat_frontends::{
    LuaCollection, install_lua_runtime, register_lua_hosts, strict_lua_compile_options,
};
use vm::{
    CompileSourceFileOptions, HostFunctionRegistry, OpCode, SourceError, SourceFlavor,
    SourcePathError, Value, Vm, VmStatus,
};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/luajit/strict-two-param-sum.lua")
}

fn strict_options() -> CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn compile_fixture() -> vm::CompiledProgram {
    vm::compile_source_file_with_options(fixture(), strict_options())
        .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
}

fn compile_source(source: &str) -> vm::CompiledProgram {
    vm::compile_source_with_flavor_and_options(source, SourceFlavor::Lua, strict_options())
        .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
}

fn bind(compiled: vm::CompiledProgram) -> Vm {
    let mut vm = Vm::new(compiled.program.with_local_count(compiled.locals));
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("canonical host registration");
    registry
        .bind_vm_cached(&mut vm)
        .expect("exact schema binding");
    install_lua_runtime(&mut vm, LuaCollection::Enabled).expect("canonical per-VM state");
    vm
}

fn decode(code: &[u8]) -> Vec<(OpCode, Vec<u8>)> {
    let mut ip = 0;
    let mut out = Vec::new();
    while ip < code.len() {
        let op = OpCode::try_from(code[ip]).expect("known opcode");
        let next = ip + 1 + op.operand_len();
        out.push((op, code[ip + 1..next].to_vec()));
        ip = next;
    }
    out
}

fn assert_halts(source: &str, expected: f64) {
    let mut guest = bind(compile_source(source));
    assert_eq!(guest.run().expect("inline run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(expected)], "{source}");
}

/// The sealed chunk imports no host operation. The closure takes two
/// parameters and captures nothing; the one call passes two arguments.
#[test]
fn strict_two_param_sum_projects_no_host_imports() {
    let compiled = compile_fixture();
    assert!(
        compiled.program.imports.is_empty(),
        "imports={:?}",
        compiled.program.imports
    );
    assert_eq!(compiled.locals, 3, "function and two parameters");
    let [prototype] = compiled.program.callable_prototypes.as_slice() else {
        panic!(
            "expected one prototype, got {}",
            compiled.program.callable_prototypes.len()
        );
    };
    assert_eq!(prototype.arity, 2);
    assert_eq!(prototype.parameter_slots, vec![1, 2]);
    assert!(
        prototype.capture_source_slots.is_empty(),
        "captures={:?}",
        prototype.capture_source_slots
    );
    assert!(
        prototype.capture_slots.is_empty(),
        "capture slots={:?}",
        prototype.capture_slots
    );
    assert_eq!(prototype.self_slot, None, "the body does not call itself");
    let calls = decode(&compiled.program.code)
        .into_iter()
        .filter_map(|(op, operands)| (op == OpCode::CallValue).then_some(operands))
        .collect::<Vec<_>>();
    assert_eq!(calls, vec![vec![2]], "one call, two arguments");
    eprintln!(
        "TWO_PARAM_SUM imports=[] locals={} self_slot={:?}",
        compiled.locals, prototype.self_slot
    );
}

/// `add(2, 3)` is `2 + 3`.
#[test]
fn strict_two_param_sum_halts_with_five() {
    let mut guest = bind(compile_fixture());
    assert_eq!(guest.run().expect("fixture run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(5.0)]);
    eprintln!("TWO_PARAM_SUM fixture=strict-two-param-sum.lua status=Halted result=5");
}

/// The same function with a different canonical pair. `40 + 2` is `42`.
#[test]
fn strict_two_param_sum_halts_with_forty_two() {
    assert_halts(
        "\
local function add(a, b)
  return a + b
end
return add(40, 2)
",
        42.0,
    );
}

/// A negative literal is one unary minus of a canonical decimal integer.
/// `-8 + -5` is `-13`.
#[test]
fn strict_two_param_sum_halts_at_the_negative_sum() {
    assert_halts(
        "\
local function add(a, b)
  return a + b
end
return add(-8, -5)
",
        -13.0,
    );
}

/// One side negated. `40 + -2` is `38`. This is the one-negation node count.
#[test]
fn strict_two_param_sum_halts_at_a_mixed_sign_sum() {
    assert_halts(
        "\
local function add(a, b)
  return a + b
end
return add(40, -2)
",
        38.0,
    );
}

/// Compile one inline source through the strict entry. A shape outside the
/// seal keeps the original plan refusal, which the entry reports as a parse
/// error with the plan message.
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
        other => panic!("expected a Lua parse refusal, got {other:?}"),
    }
}

/// The ordinary planner refuses the whole `local function` statement. The
/// plan message cites that statement, from `local` through the column-0
/// `end`. The entry then reports the first line, the same split the other
/// sealed-shape refusals already lock.
fn assert_local_function_refused(source: &str) {
    let start = source.find("local function").expect("local function");
    let close = source[start..].find("\nend").expect("function end");
    let end = start + close + "\nend".len();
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
            .contains(r#"UnsupportedStatement { shape: "local function" }"#),
        "{source}\n{}",
        error.message
    );
    let span = error.span.expect("plan span");
    assert_eq!(span.lo, start, "{source}\n{}", error.message);
    assert_eq!(span.hi, line_end, "{source}\n{}", error.message);
    assert_eq!(
        error.line,
        source[..start].matches('\n').count() + 1,
        "{source}"
    );
}

/// Historical one-parameter refusal. The statement is bytes 0..40.
#[test]
fn strict_two_param_sum_refuses_one_parameter() {
    let source = "\
local function inc(x)
  return x + 1
end
return inc(5)
";
    assert_eq!(
        source.find("\nend").expect("end") + "\nend".len(),
        40,
        "the historical one-parameter span moved"
    );
    assert_local_function_refused(source);
}

#[test]
fn strict_two_param_sum_refuses_three_parameters() {
    assert_local_function_refused(
        "\
local function add(a, b, c)
  return a + b
end
return add(2, 3)
",
    );
}

#[test]
fn strict_two_param_sum_refuses_a_body_that_subtracts() {
    assert_local_function_refused(
        "\
local function add(a, b)
  return a - b
end
return add(2, 3)
",
    );
}

#[test]
fn strict_two_param_sum_refuses_a_body_that_multiplies() {
    assert_local_function_refused(
        "\
local function add(a, b)
  return a * b
end
return add(2, 3)
",
    );
}

#[test]
fn strict_two_param_sum_refuses_a_body_returning_a_parameter_alone() {
    assert_local_function_refused(
        "\
local function add(a, b)
  return a
end
return add(2, 3)
",
    );
}

#[test]
fn strict_two_param_sum_refuses_a_body_with_two_statements() {
    assert_local_function_refused(
        "\
local function add(a, b)
  local c = a
  return a + b
end
return add(2, 3)
",
    );
}

#[test]
fn strict_two_param_sum_refuses_a_call_with_one_literal() {
    assert_local_function_refused(
        "\
local function add(a, b)
  return a + b
end
return add(2)
",
    );
}

#[test]
fn strict_two_param_sum_refuses_a_call_with_three_literals() {
    assert_local_function_refused(
        "\
local function add(a, b)
  return a + b
end
return add(2, 3, 4)
",
    );
}

#[test]
fn strict_two_param_sum_refuses_a_call_with_a_variable_argument() {
    assert_local_function_refused(
        "\
local function add(a, b)
  return a + b
end
return add(n, 3)
",
    );
}

/// The body calls its own binding. That is not `first + second`.
#[test]
fn strict_two_param_sum_refuses_uninitialised_recursion() {
    assert_local_function_refused(
        "\
local function add(a, b)
  return add(a, b)
end
return add(2, 3)
",
    );
}

/// A call statement followed by another statement is not a terminal return.
#[test]
fn strict_two_param_sum_refuses_a_statement_after_the_call() {
    assert_local_function_refused(
        "\
local function add(a, b)
  return a + b
end
add(2, 3)
return 1
",
    );
}

/// `2^53 + 1` is not an exact binary64 sum. The canonical re-render of the
/// planned sum would be `2^53`, so the pair stays with the ordinary planner.
#[test]
fn strict_two_param_sum_refuses_a_pair_whose_sum_rounds() {
    assert_local_function_refused(
        "\
local function add(a, b)
  return a + b
end
return add(9007199254740992, 1)
",
    );
}
