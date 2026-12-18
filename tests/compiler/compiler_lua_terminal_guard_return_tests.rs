//! The sealed terminal less-than whose sole arm returns a literal, at the
//! production strict file entry.
//!
//! The admitted chunk is `local x = 3` and `if x < 5 then return 1 end`. The
//! projection is one source-order less-than, one conditional branch to the
//! chunk end, one literal return and one local slot. The fixture comparison
//! holds, so the chunk halts at `[Float(1.0)]`. `local x = 7` makes `x < 5`
//! false and the chunk falls off its end; the real VM halts with an empty
//! stack. `if 5 < x` is the other admitted operand order. With `x = 7` it
//! halts at 1, and with `x = 1` the comparison fails and the stack is empty.
//! Source order stays literal then name.
//!
//! Counts, kept apart: one fixture projection; four runtime cases; ten
//! plan-phase refusals; two frozen-pin coexistence checks. The ten refusals
//! are an `else` arm, an `elseif`, a less-or-equal predicate, an equality
//! predicate, a not-equal predicate, two literals, a float then return, a
//! literal instead of the local, a const local and a statement after the if.
//! One of those is adapted so a sibling seal does not own it: a canonical `<`
//! with a canonical integer in each arm belongs to the local-literal seal, so
//! the else pin returns `0.0`. The other nine are already near misses. A
//! less-or-equal, equality or not-equal with no else is not owned by those
//! seals, all of which require an else.
//!
//! The empty-arm chunks `local n = 2` / `if n == 3 then end` / `return n` and
//! `local n = 2` / `if n <= 3 then end` / `return n` are three statements with
//! an empty arm. This seal declines both. The ordinary planner keeps `if
//! condition compares against a non-nil value` and `if condition does not
//! support the <= operator`.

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
        .join("tests/fixtures/luajit/strict-terminal-guard-return.lua")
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

fn halt(source: &str) -> Vec<Value> {
    let mut guest = bind(compile_source(source));
    assert_eq!(guest.run().expect("source run"), VmStatus::Halted);
    guest.stack().to_vec()
}

struct Insn {
    ip: usize,
    op: OpCode,
    operand: Vec<u8>,
}

fn decode(code: &[u8]) -> Vec<Insn> {
    let mut ip = 0;
    let mut out = Vec::new();
    while ip < code.len() {
        let op = OpCode::try_from(code[ip]).expect("known opcode");
        let next = ip + 1 + op.operand_len();
        assert!(next <= code.len(), "truncated operand at {ip}");
        out.push(Insn {
            ip,
            op,
            operand: code[ip + 1..next].to_vec(),
        });
        ip = next;
    }
    out
}

fn jump_target(insn: &Insn) -> usize {
    let bytes: [u8; 4] = insn.operand.as_slice().try_into().expect("branch operand");
    u32::from_le_bytes(bytes) as usize
}

fn count(code: &[Insn], op: OpCode) -> usize {
    code.iter().filter(|insn| insn.op == op).count()
}

fn constant_index(insn: &Insn) -> usize {
    u32::from_le_bytes(insn.operand.as_slice().try_into().expect("ldc operand")) as usize
}

fn constant<'a>(compiled: &'a vm::CompiledProgram, insn: &Insn) -> Option<&'a Value> {
    compiled.program.constants.get(constant_index(insn))
}

/// One less-than, one conditional branch to the chunk end, one literal return
/// and one slot.
///
/// `x < 5` lowers as one `clt` of the local and the literal, in that order.
/// The if lowers as one `brfalse` and the join `br` that existing if codegen
/// always emits. The else arm is empty, so both targets are the chunk end.
/// The then arm loads 1. The false path does not. Codegen then drops that same
/// slot; those stores are not a second local. No host import is projected.
#[test]
fn strict_terminal_guard_return_projects_one_comparison_and_one_branch() {
    let compiled = compile_fixture();
    let listing = vm::disassemble_program(&compiled.program);
    assert!(
        compiled.program.imports.is_empty(),
        "imports={:?}\n{listing}",
        compiled.program.imports
    );
    assert!(
        compiled.program.callable_prototypes.is_empty(),
        "prototypes={:?}\n{listing}",
        compiled.program.callable_prototypes
    );
    assert_eq!(compiled.locals, 1, "the local slot\n{listing}");
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Clt), 1, "one less-than\n{listing}");
    assert_eq!(count(&code, OpCode::Ceq), 0, "not an equality\n{listing}");
    assert_eq!(
        count(&code, OpCode::Cgt),
        0,
        "not a greater-than\n{listing}"
    );
    assert_eq!(
        count(&code, OpCode::Not),
        0,
        "source-order less-than\n{listing}"
    );
    assert_eq!(count(&code, OpCode::Brfalse), 1, "one branch\n{listing}");
    assert_eq!(count(&code, OpCode::Br), 1, "the if join\n{listing}");
    assert_eq!(count(&code, OpCode::Ret), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Call), 0, "{listing}");
    assert_eq!(count(&code, OpCode::CallValue), 0, "{listing}");

    let slot = code
        .iter()
        .find(|insn| insn.op == OpCode::Stloc)
        .expect("slot store")
        .operand
        .clone();
    assert_eq!(slot.len(), 1, "{listing}");
    assert!(
        code.iter()
            .filter(|insn| insn.op == OpCode::Stloc)
            .all(|insn| insn.operand == slot),
        "every store is the one local slot\n{listing}"
    );
    let compared = code
        .iter()
        .position(|insn| insn.op == OpCode::Clt)
        .expect("less-than");
    let left = code.get(compared - 2).expect("left operand");
    let right = code.get(compared - 1).expect("right operand");
    assert_eq!(
        left.op,
        OpCode::Ldloc,
        "name < literal loads the local first\n{listing}"
    );
    assert_eq!(left.operand, slot, "{listing}");
    assert_eq!(
        right.op,
        OpCode::Ldc,
        "name < literal loads the literal second\n{listing}"
    );
    assert_eq!(
        constant(&compiled, right),
        Some(&Value::Float(5.0)),
        "compared with 5\n{listing}"
    );
    let branch = code
        .iter()
        .find(|insn| insn.op == OpCode::Brfalse)
        .expect("branch");
    assert_eq!(
        branch.ip,
        code[compared].ip + 1,
        "the branch consumes the less-than\n{listing}"
    );
    let join = code
        .iter()
        .find(|insn| insn.op == OpCode::Br)
        .expect("join");
    let ret = code
        .iter()
        .find(|insn| insn.op == OpCode::Ret)
        .expect("ret");
    let end_ip = jump_target(branch);
    assert_eq!(
        end_ip,
        jump_target(join),
        "the empty else is the chunk end\n{listing}"
    );
    assert!(end_ip <= ret.ip, "the branch reaches ret\n{listing}");
    let then_arm = code
        .iter()
        .find(|insn| insn.ip == branch.ip + 1 + branch.operand.len())
        .expect("then arm");
    assert_eq!(
        then_arm.op,
        OpCode::Ldc,
        "then returns a literal\n{listing}"
    );
    assert_eq!(
        constant(&compiled, then_arm),
        Some(&Value::Float(1.0)),
        "then returns 1\n{listing}"
    );
    assert!(
        code.iter()
            .filter(|insn| insn.ip >= end_ip && insn.ip < ret.ip && insn.op == OpCode::Ldc)
            .all(|insn| constant(&compiled, insn) != Some(&Value::Float(1.0))),
        "the false path does not load the return\n{listing}"
    );
    assert!(
        compiled.program.constants.contains(&Value::Float(3.0)),
        "initialiser constant\n{listing}"
    );
    eprintln!(
        "TERMINAL_GUARD_RETURN imports=[] locals=1 comparison=clt branch=brfalse->{end_ip} literal_return=1 source_order=name<literal"
    );
}

/// `3 < 5` holds, so the then arm returns the literal.
#[test]
fn strict_terminal_guard_return_halts_with_one() {
    let mut guest = bind(compile_fixture());
    assert_eq!(guest.run().expect("fixture run"), VmStatus::Halted);
    let stack = guest.stack().to_vec();
    assert_eq!(stack, vec![Value::Float(1.0)]);
    eprintln!("TERMINAL_GUARD_RETURN taken-path stack={stack:?}");
}

/// `7 < 5` fails. The chunk falls off its end. The real VM leaves the stack empty.
#[test]
fn strict_terminal_guard_return_false_path_halts_with_an_empty_stack() {
    let source = "\
local x = 7
if x < 5 then
  return 1
end
";
    let stack = halt(source);
    assert!(
        stack.is_empty(),
        "fallen-off path must halt with an empty stack, observed {stack:?}"
    );
    eprintln!("TERMINAL_GUARD_RETURN fallen-off stack={stack:?}");
}

/// `5 < x` with `x` above the bound. Source order is literal then name.
#[test]
fn strict_terminal_guard_return_literal_on_left_above_bound_halts_with_one() {
    let source = "\
local x = 7
if 5 < x then
  return 1
end
";
    let compiled = compile_source(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    let compared = code
        .iter()
        .position(|insn| insn.op == OpCode::Clt)
        .expect("less-than");
    let left = code.get(compared - 2).expect("left operand");
    let right = code.get(compared - 1).expect("right operand");
    assert_eq!(
        left.op,
        OpCode::Ldc,
        "literal < name loads the literal first\n{listing}"
    );
    assert_eq!(
        constant(&compiled, left),
        Some(&Value::Float(5.0)),
        "compared with 5\n{listing}"
    );
    assert_eq!(
        right.op,
        OpCode::Ldloc,
        "literal < name loads the local second\n{listing}"
    );
    let mut guest = bind(compiled);
    assert_eq!(guest.run().expect("source run"), VmStatus::Halted);
    let stack = guest.stack().to_vec();
    assert_eq!(stack, vec![Value::Float(1.0)]);
    eprintln!("TERMINAL_GUARD_RETURN 5<x above-bound stack={stack:?} source_order=literal<name");
}

/// `5 < x` with `x` below the bound. The comparison fails and the stack is empty.
#[test]
fn strict_terminal_guard_return_literal_on_left_below_bound_halts_with_an_empty_stack() {
    let source = "\
local x = 1
if 5 < x then
  return 1
end
";
    let stack = halt(source);
    assert!(
        stack.is_empty(),
        "5 < x below the bound must halt with an empty stack, observed {stack:?}"
    );
    eprintln!("TERMINAL_GUARD_RETURN 5<x below-bound stack={stack:?}");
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
        other => panic!("expected a Lua parse refusal, got {other:?}"),
    }
}

/// The plan message cites the offending span. The entry then reports the first
/// line of that span, from column 1 through the newline, the same split the
/// other sealed-shape refusals already lock.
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
    let start = source
        .find(needle)
        .unwrap_or_else(|| panic!("missing {needle} in {source}"));
    (start, start + needle.len())
}

/// A canonical `<` with a canonical integer in each arm belongs to the
/// local-literal seal. `0.0` is still an else arm, and that seal declines a
/// non-canonical else value. The arm check runs before the condition.
#[test]
fn strict_terminal_guard_return_refuses_an_else_arm() {
    let source = "\
local x = 3
if x < 5 then
  return 1
else
  return 0.0
end
";
    let (start, end) = at(source, "return 1");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "return in if/else arm",
    );
}

#[test]
fn strict_terminal_guard_return_refuses_an_elseif() {
    let source = "\
local x = 3
if x < 5 then
  return 1
elseif x < 9 then
  return 2
end
";
    let start = source.find("if x < 5 then").expect("if");
    let end = start + source[start..].find("end").expect("end") + "end".len();
    assert_plan_refusal(source, start, end, "UnsupportedStatement", "if with elseif");
}

#[test]
fn strict_terminal_guard_return_refuses_a_less_or_equal_predicate() {
    let source = "\
local x = 3
if x <= 5 then
  return 1
end
";
    let (start, end) = at(source, "x <= 5");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedExpression",
        "if condition does not support the <= operator",
    );
}

#[test]
fn strict_terminal_guard_return_refuses_an_equality_predicate() {
    let source = "\
local x = 3
if x == 5 then
  return 1
end
";
    let (start, end) = at(source, "x == 5");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedExpression",
        "if condition compares against a non-nil value",
    );
}

#[test]
fn strict_terminal_guard_return_refuses_a_not_equal_predicate() {
    let source = "\
local x = 3
if x ~= 5 then
  return 1
end
";
    let (start, end) = at(source, "x ~= 5");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedExpression",
        "if condition does not support the ~= operator",
    );
}

/// Two literals are a less-than the numeric planner admits. The arm check
/// then refuses the return. There is no else, so this is not the local-literal
/// seal.
#[test]
fn strict_terminal_guard_return_refuses_two_literals() {
    let source = "\
local x = 3
if 5 < 3 then
  return 1
end
";
    let (start, end) = at(source, "return 1");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "return inside if",
    );
}

#[test]
fn strict_terminal_guard_return_refuses_a_float_then_return() {
    let source = "\
local x = 3
if x < 5 then
  return 1.0
end
";
    let (start, end) = at(source, "return 1.0");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "return inside if",
    );
}

/// `y` is not the local. With no else the condition is planned before the arm,
/// so the operand check fires on `y`.
#[test]
fn strict_terminal_guard_return_refuses_a_literal_instead_of_the_local() {
    let source = "\
local x = 3
if 5 < y then
  return 1
end
";
    let (start, end) = at(source, "y");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedExpression",
        "number operand is a global name",
    );
}

#[test]
fn strict_terminal_guard_return_refuses_a_const_local() {
    let source = "\
const x = 3
if x < 5 then
  return 1
end
";
    let start = source.find("const ").expect("const") + "const ".len();
    assert_eq!(&source[start..start + 1], "x");
    assert_plan_refusal(
        source,
        start,
        start + 1,
        "UnsupportedStatement",
        "const local",
    );
}

/// The arm check fires on the then return before the following statement is
/// reached, so the refusal stays `return inside if`.
#[test]
fn strict_terminal_guard_return_refuses_a_statement_after_the_if() {
    let source = "\
local x = 3
if x < 5 then
  return 1
end
return 2
";
    let (start, end) = at(source, "return 1");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "return inside if",
    );
}

/// The frozen pin: empty then, no else, trailing return, `==`. This seal
/// declines it. The ordinary planner keeps the condition message.
#[test]
fn strict_terminal_guard_return_declines_the_frozen_empty_then_equality_pin() {
    let source = "\
local n = 2
if n == 3 then end
return n
";
    let (start, end) = at(source, "n == 3");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedExpression",
        "if condition compares against a non-nil value",
    );
}

/// The frozen pin: empty then, no else, trailing return, `<=`. This seal
/// declines it. The ordinary planner keeps the operator message.
#[test]
fn strict_terminal_guard_return_declines_the_frozen_empty_then_less_or_equal_pin() {
    let source = "\
local n = 2
if n <= 3 then end
return n
";
    let (start, end) = at(source, "n <= 3");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedExpression",
        "if condition does not support the <= operator",
    );
}
