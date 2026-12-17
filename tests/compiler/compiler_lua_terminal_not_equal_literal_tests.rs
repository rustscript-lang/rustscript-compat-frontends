//! The sealed terminal not-equal of one local and one literal.
//!
//! The admitted chunk is `local x = 3` and `if x ~= 5 then return 1 else
//! return 0 end`. The projection is one not-equal in source order, one
//! conditional branch, two scalar arm values and one local slot. Existing IR
//! has no not-equal node, so the comparison is `Not(Eq)`: one `ceq`, one
//! `not`, and no `cgt` or `clt`. The fixture halts at `[Float(1.0)]`.
//! `local x = 5` takes the else arm and halts at 0. `if 5 ~= x` is the other
//! admitted operand order: it halts at 0 when `x` is 5 and at 1 when `x` is 4.
//!
//! Counts, kept apart: one fixture projection and one reversed-order
//! projection; four runtime cases; two moved runtime pins; twelve plan-phase
//! refusals; one frozen-pin coexistence check. The twelve refusals are a
//! less-than predicate, a less-or-equal predicate, an equality predicate, two
//! literals, two names, a literal in the local's place, a non-canonical arm
//! value, a two-statement arm, an `elseif`, a const local, a float initialiser
//! and a statement after the if.
//!
//! A near-miss keeps the original strict plan refusal. This module does not
//! admit those chunks, and it does not change the ordinary if-arm refusal.
//! The arm check runs before the condition is planned, so a wrong predicate,
//! two literals, two names, a literal in the local's place, a non-canonical
//! arm, a float initialiser and a statement after the if still report `return
//! in if/else arm`. A two-statement arm reports `local declaration in if/else
//! arm` at the inner local. An `elseif` and a const local keep their own
//! messages. Canonical `name < integer` belongs to the local-literal seal, so
//! the less-than refusal uses a non-canonical compared literal. Canonical
//! `name <= integer` belongs to the less-or-equal literal seal, so that
//! refusal does the same. Canonical `name == integer` belongs to the equality
//! seal, so that refusal does the same.
//!
//! `strict_terminal_local_literal_refuses_a_not_equal_predicate` and
//! `strict_terminal_equality_refuses_a_not_equal_condition` pinned this
//! admitted shape as `return in if/else arm`. They moved here as runtime
//! pins. The two-local not-equal seal and the frozen empty-then pin stay
//! where they are.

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
        .join("tests/fixtures/luajit/strict-terminal-not-equal-literal.lua")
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

/// One not-equal, one conditional branch, two scalar returns and one slot.
///
/// `x ~= 5` lowers as one `ceq` of the local and the literal, in that order,
/// followed by `not`. The if lowers as one `brfalse` and the join `br` that
/// existing if codegen always emits. The then arm loads 1; the else arm loads
/// 0. Both join before the chunk `ret`. Codegen then drops that same slot;
/// those stores are not a second local. No host import is projected.
#[test]
fn strict_terminal_not_equal_literal_projects_one_negated_equality_one_branch_and_two_scalar_returns()
 {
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
    assert_eq!(
        count(&code, OpCode::Ceq),
        1,
        "one not-equal, encoded as not-equal\n{listing}"
    );
    assert_eq!(count(&code, OpCode::Not), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Clt), 0, "not a less-than\n{listing}");
    assert_eq!(
        count(&code, OpCode::Cgt),
        0,
        "not a greater-than\n{listing}"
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
        .position(|insn| insn.op == OpCode::Ceq)
        .expect("not-equal");
    let inverted = code.get(compared + 1).expect("not");
    assert_eq!(inverted.op, OpCode::Not, "~= is not-equal\n{listing}");
    assert_eq!(
        inverted.ip,
        code[compared].ip + 1,
        "the not belongs to the comparison\n{listing}"
    );
    let left = code.get(compared - 2).expect("left operand");
    let right = code.get(compared - 1).expect("right operand");
    assert_eq!(
        left.op,
        OpCode::Ldloc,
        "name ~= literal loads the local\n{listing}"
    );
    assert_eq!(left.operand, slot, "{listing}");
    assert_eq!(
        right.op,
        OpCode::Ldc,
        "name ~= literal loads the literal\n{listing}"
    );
    assert_eq!(
        compiled.program.constants.get(constant_index(right)),
        Some(&Value::Float(5.0)),
        "compared with 5\n{listing}"
    );
    let branch = code
        .iter()
        .find(|insn| insn.op == OpCode::Brfalse)
        .expect("branch");
    assert_eq!(
        branch.ip,
        inverted.ip + 1,
        "the branch consumes the not-equal\n{listing}"
    );
    let join = code
        .iter()
        .find(|insn| insn.op == OpCode::Br)
        .expect("join");
    let ret = code
        .iter()
        .find(|insn| insn.op == OpCode::Ret)
        .expect("ret");
    let else_ip = jump_target(branch);
    let join_ip = jump_target(join);
    assert!(
        join_ip > else_ip,
        "the join is past the else arm\n{listing}"
    );
    assert!(join_ip <= ret.ip, "the join reaches ret\n{listing}");
    let else_arm = code
        .iter()
        .find(|insn| insn.ip == else_ip)
        .expect("else arm");
    assert_eq!(else_arm.op, OpCode::Ldc, "else returns a scalar\n{listing}");
    assert_eq!(
        compiled.program.constants.get(constant_index(else_arm)),
        Some(&Value::Float(0.0)),
        "else returns 0\n{listing}"
    );
    let then_arm = code
        .iter()
        .find(|insn| insn.ip == branch.ip + 1 + branch.operand.len())
        .expect("then arm");
    assert_eq!(then_arm.op, OpCode::Ldc, "then returns a scalar\n{listing}");
    assert_eq!(
        compiled.program.constants.get(constant_index(then_arm)),
        Some(&Value::Float(1.0)),
        "then returns 1\n{listing}"
    );
    assert!(
        compiled.program.constants.contains(&Value::Float(3.0)),
        "initialiser constant\n{listing}"
    );
    eprintln!(
        "TERMINAL_NOT_EQUAL_LITERAL imports=[] locals=1 comparison=ceq+not branch=brfalse->{else_ip} returns=2"
    );
}

/// `x` is 3, so `x ~= 5` takes the then arm and returns 1.
#[test]
fn strict_terminal_not_equal_literal_fixture_halts_with_one() {
    let mut guest = bind(compile_fixture());
    assert_eq!(guest.run().expect("fixture run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(1.0)]);
    eprintln!(
        "TERMINAL_NOT_EQUAL_LITERAL fixture=strict-terminal-not-equal-literal.lua status=Halted result=1"
    );
}

/// The same arms with `local x = 5` take the else return.
#[test]
fn strict_terminal_not_equal_literal_equal_value_halts_with_zero() {
    let source = "\
local x = 5
if x ~= 5 then
  return 1
else
  return 0
end
";
    assert_eq!(halt(source), vec![Value::Float(0.0)]);
    eprintln!("TERMINAL_NOT_EQUAL_LITERAL initial=5 status=Halted result=0");
}

/// `literal ~= name` is the other admitted order. `5 ~= 5` is false.
#[test]
fn strict_terminal_not_equal_literal_on_the_left_projects_source_order_and_halts_with_zero() {
    let source = "\
local x = 5
if 5 ~= x then
  return 1
else
  return 0
end
";
    let compiled = compile_source(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(
        count(&code, OpCode::Ceq),
        1,
        "still one not-equal\n{listing}"
    );
    assert_eq!(count(&code, OpCode::Not), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Clt), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Cgt), 0, "{listing}");
    let compared = code
        .iter()
        .position(|insn| insn.op == OpCode::Ceq)
        .expect("not-equal");
    assert_eq!(code[compared + 1].op, OpCode::Not, "{listing}");
    assert_eq!(
        code[compared + 1].ip,
        code[compared].ip + 1,
        "the not belongs to the comparison\n{listing}"
    );
    let left = code.get(compared - 2).expect("left operand");
    let right = code.get(compared - 1).expect("right operand");
    assert_eq!(
        left.op,
        OpCode::Ldc,
        "literal ~= name loads the literal first\n{listing}"
    );
    assert_eq!(
        compiled.program.constants.get(constant_index(left)),
        Some(&Value::Float(5.0)),
        "{listing}"
    );
    assert_eq!(
        right.op,
        OpCode::Ldloc,
        "literal ~= name loads the local second\n{listing}"
    );
    let mut guest = bind(compiled);
    assert_eq!(guest.run().expect("left-literal run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(0.0)]);
    eprintln!("TERMINAL_NOT_EQUAL_LITERAL order=literal~=name initial=5 status=Halted result=0");
}

/// `5 ~= 4` is true, so the literal-on-the-left order returns 1.
#[test]
fn strict_terminal_not_equal_literal_on_the_left_unequal_halts_with_one() {
    let source = "\
local x = 4
if 5 ~= x then
  return 1
else
  return 0
end
";
    assert_eq!(halt(source), vec![Value::Float(1.0)]);
    eprintln!("TERMINAL_NOT_EQUAL_LITERAL order=literal~=name initial=4 status=Halted result=1");
}

/// Moved from `strict_terminal_local_literal_refuses_a_not_equal_predicate`.
/// That pin asserted `return in if/else arm` for a shape this seal admits.
#[test]
fn strict_terminal_not_equal_literal_moved_local_literal_not_equal_halts_with_one() {
    let source = "\
local x = 1
if x ~= 5 then
  return 1
else
  return 0
end
";
    assert_eq!(halt(source), vec![Value::Float(1.0)]);
    eprintln!("TERMINAL_NOT_EQUAL_LITERAL moved_local_literal status=Halted result=1");
}

/// Moved from `strict_terminal_equality_refuses_a_not_equal_condition`. That
/// pin asserted `return in if/else arm` for a shape this seal admits. `1 ~= 1`
/// is false, so the else arm returns 8.
#[test]
fn strict_terminal_not_equal_literal_moved_equality_not_equal_halts_with_eight() {
    let source = "\
local x = 1
if x ~= 1 then
  return 7
else
  return 8
end
";
    assert_eq!(halt(source), vec![Value::Float(8.0)]);
    eprintln!("TERMINAL_NOT_EQUAL_LITERAL moved_equality status=Halted result=8");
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

fn assert_arm_refusal(source: &str, needle: &str) {
    let (start, end) = at(source, needle);
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "return in if/else arm",
    );
}

/// The frozen pin: empty then, no else, trailing return, `==`. This seal
/// declines it. The ordinary planner keeps the condition message.
#[test]
fn strict_terminal_not_equal_literal_declines_the_frozen_empty_then_pin() {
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

/// Canonical `name < integer` is the local-literal seal. A non-canonical
/// compared literal is a less-than that seal declines, so the arm refusal is
/// preserved.
#[test]
fn strict_terminal_not_equal_literal_refuses_a_less_than_predicate() {
    let source = "\
local x = 3
if x < 5.0 then
  return 1
else
  return 0
end
";
    assert_arm_refusal(source, "return 1");
}

/// Canonical `name <= integer` is the less-or-equal literal seal. A
/// non-canonical compared literal is a less-or-equal that seal declines.
#[test]
fn strict_terminal_not_equal_literal_refuses_a_less_or_equal_predicate() {
    let source = "\
local x = 3
if x <= 5.0 then
  return 1
else
  return 0
end
";
    assert_arm_refusal(source, "return 1");
}

/// Canonical `name == integer` is the equality seal. A non-canonical compared
/// literal is an equality that seal declines.
#[test]
fn strict_terminal_not_equal_literal_refuses_an_equality_predicate() {
    let source = "\
local x = 3
if x == 5.0 then
  return 1
else
  return 0
end
";
    assert_arm_refusal(source, "return 1");
}

#[test]
fn strict_terminal_not_equal_literal_refuses_two_literals() {
    let source = "\
local x = 3
if 5 ~= 3 then
  return 1
else
  return 0
end
";
    assert_arm_refusal(source, "return 1");
}

#[test]
fn strict_terminal_not_equal_literal_refuses_two_names() {
    let source = "\
local x = 3
if x ~= y then
  return 1
else
  return 0
end
";
    assert_arm_refusal(source, "return 1");
}

/// The declared local is not an operand. A literal stands where that local
/// belongs, next to a different name. Two literals and two names are separate
/// pins.
#[test]
fn strict_terminal_not_equal_literal_refuses_a_literal_instead_of_the_local() {
    let source = "\
local x = 3
if 5 ~= y then
  return 1
else
  return 0
end
";
    assert_arm_refusal(source, "return 1");
}

#[test]
fn strict_terminal_not_equal_literal_refuses_a_non_canonical_arm_value() {
    let source = "\
local x = 3
if x ~= 5 then
  return 1.0
else
  return 0
end
";
    assert_arm_refusal(source, "return 1.0");
}

#[test]
fn strict_terminal_not_equal_literal_refuses_a_two_statement_arm() {
    let source = "\
local x = 3
if x ~= 5 then
  local y = 1
  return 1
else
  return 0
end
";
    let (start, end) = at(source, "local y = 1");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "local declaration in if/else arm",
    );
}

#[test]
fn strict_terminal_not_equal_literal_refuses_an_elseif() {
    let source = "\
local x = 3
if x ~= 5 then
  return 1
elseif x ~= 9 then
  return 0
else
  return 0
end
";
    let start = source.find("if ").expect("if");
    let end = source[start..]
        .find("end")
        .map(|offset| start + offset + "end".len())
        .expect("end");
    assert_plan_refusal(source, start, end, "UnsupportedStatement", "if with elseif");
}

#[test]
fn strict_terminal_not_equal_literal_refuses_a_const_local() {
    let source = "\
const x = 3
if x ~= 5 then
  return 1
else
  return 0
end
";
    let (start, end) = at(source, "x");
    assert_plan_refusal(source, start, end, "UnsupportedStatement", "const local");
}

#[test]
fn strict_terminal_not_equal_literal_refuses_a_float_initialiser() {
    let source = "\
local x = 3.0
if x ~= 5 then
  return 1
else
  return 0
end
";
    assert_arm_refusal(source, "return 1");
}

#[test]
fn strict_terminal_not_equal_literal_refuses_a_statement_after_the_if() {
    let source = "\
local x = 3
if x ~= 5 then
  return 1
else
  return 0
end
return x
";
    assert_arm_refusal(source, "return 1");
}
