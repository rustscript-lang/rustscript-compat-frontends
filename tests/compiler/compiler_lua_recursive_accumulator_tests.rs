//! The self-recursive numeric accumulator at the production strict file entry.
//!
//! The sealed shape is one two-parameter `local function` whose body is
//! `if n <= 0 then return acc end` and `return total(n - 1, acc + n)`,
//! followed by `return total(3, 0)`. The pinned base-case spelling is
//! `n <= 0`, not `n < 0`. The chunk imports nothing: the closure captures its
//! own binding as the prototype self slot and both calls pass two arguments.
//! The fixture halts at `[Float(6.0)]`.
//!
//! A near-miss keeps the original strict refusal at plan phase over the whole
//! `local function` statement.

use std::path::{Path, PathBuf};

use pd_vm_compat_frontends::{
    LuaCollection, install_lua_runtime, register_lua_hosts, strict_lua_compile_options,
};
use vm::{
    CompileSourceFileOptions, HostFunctionRegistry, OpCode, SourceError, SourceFlavor,
    SourcePathError, Value, Vm, VmStatus,
};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-recursive-accumulator.lua")
}

fn strict_options() -> CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn compile_fixture() -> vm::CompiledProgram {
    vm::compile_source_file_with_options(fixture(), strict_options())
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

/// The sealed chunk imports no host operation. The closure captures its own
/// binding (slot 0) into the self slot (slot 3) and both calls pass two
/// arguments.
#[test]
fn strict_recursive_accumulator_projects_no_host_imports() {
    let compiled = compile_fixture();
    assert!(
        compiled.program.imports.is_empty(),
        "imports={:?}",
        compiled.program.imports
    );
    assert_eq!(
        compiled.locals, 4,
        "function, two parameters, and self slot"
    );
    let [prototype] = compiled.program.callable_prototypes.as_slice() else {
        panic!(
            "expected one prototype, got {}",
            compiled.program.callable_prototypes.len()
        );
    };
    assert_eq!(prototype.arity, 2);
    assert_eq!(prototype.parameter_slots, vec![1, 2]);
    assert_eq!(prototype.capture_source_slots, vec![0]);
    assert_eq!(prototype.capture_slots, vec![3]);
    assert_eq!(
        prototype.self_slot,
        Some(3),
        "the capture source is the function binding"
    );
    let calls = decode(&compiled.program.code)
        .into_iter()
        .filter_map(|(op, operands)| (op == OpCode::CallValue).then_some(operands))
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 2, "terminal call and recursive call");
    assert!(
        calls.iter().all(|operands| operands == &[2]),
        "each call passes two arguments: {calls:?}"
    );
    eprintln!(
        "RECURSIVE_ACCUMULATOR imports=[] locals={} self_slot={:?}",
        compiled.locals, prototype.self_slot
    );
}

/// `total(3, 0)` is `0 + 3 + 2 + 1`.
#[test]
fn strict_recursive_accumulator_halts_with_six() {
    let mut guest = bind(compile_fixture());
    assert_eq!(guest.run().expect("fixture run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(6.0)]);
    eprintln!(
        "RECURSIVE_ACCUMULATOR fixture=strict-recursive-accumulator.lua status=Halted result=6"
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

#[test]
fn strict_recursive_accumulator_refuses_one_parameter() {
    assert_local_function_refused(
        "\
local function total(n)
  if n <= 0 then
    return n
  end
  return total(n - 1, n + n)
end
return total(3, 0)
",
    );
}

#[test]
fn strict_recursive_accumulator_refuses_three_parameters() {
    assert_local_function_refused(
        "\
local function total(n, acc, extra)
  if n <= 0 then
    return acc
  end
  return total(n - 1, acc + n)
end
return total(3, 0)
",
    );
}

#[test]
fn strict_recursive_accumulator_refuses_a_less_than_zero_base() {
    assert_local_function_refused(
        "\
local function total(n, acc)
  if n < 0 then
    return acc
  end
  return total(n - 1, acc + n)
end
return total(3, 0)
",
    );
}

#[test]
fn strict_recursive_accumulator_refuses_a_then_branch_returning_the_first_parameter() {
    assert_local_function_refused(
        "\
local function total(n, acc)
  if n <= 0 then
    return n
  end
  return total(n - 1, acc + n)
end
return total(3, 0)
",
    );
}

#[test]
fn strict_recursive_accumulator_refuses_a_tail_whose_first_argument_is_first_plus_one() {
    assert_local_function_refused(
        "\
local function total(n, acc)
  if n <= 0 then
    return acc
  end
  return total(n + 1, acc + n)
end
return total(3, 0)
",
    );
}

#[test]
fn strict_recursive_accumulator_refuses_a_tail_whose_second_argument_is_second_plus_one() {
    assert_local_function_refused(
        "\
local function total(n, acc)
  if n <= 0 then
    return acc
  end
  return total(n - 1, acc + 1)
end
return total(3, 0)
",
    );
}

#[test]
fn strict_recursive_accumulator_refuses_a_terminal_call_with_one_argument() {
    assert_local_function_refused(
        "\
local function total(n, acc)
  if n <= 0 then
    return acc
  end
  return total(n - 1, acc + n)
end
return total(3)
",
    );
}

#[test]
fn strict_recursive_accumulator_refuses_a_terminal_call_with_other_literals() {
    assert_local_function_refused(
        "\
local function total(n, acc)
  if n <= 0 then
    return acc
  end
  return total(n - 1, acc + n)
end
return total(4, 1)
",
    );
}

#[test]
fn strict_recursive_accumulator_refuses_a_shadowed_recursive_name() {
    assert_local_function_refused(
        "\
local function total(n, total)
  if n <= 0 then
    return total
  end
  return total(n - 1, total + n)
end
return total(3, 0)
",
    );
}
