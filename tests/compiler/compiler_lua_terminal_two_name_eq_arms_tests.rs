//! The sealed terminal equality whose arms return the two numeric locals.
//!
//! The admitted chunk is `local a = 1`, `local b = 2` and `if a == b then
//! return a else return b end`. The projection is one equality in source
//! order, one conditional branch, and two arm loads of the named slots. The
//! fixture takes the else arm and halts at `[Float(2.0)]`. The same condition
//! with the arms swapped takes the else arm and halts at `[Float(1.0)]`.
//! Equal locals take the then arm. Neither halt is enough on its own: `1 == 2`
//! is false, so an unequal pair never executes the then arm. The tests pin the
//! slot each arm loads.
//!
//! Eight near-misses keep the original strict plan refusal. This module does
//! not admit those chunks, and it does not change the ordinary if-arm
//! refusal. The arm check runs before the condition is planned, so a less-than
//! the local-arms seal declines, a not-equal the two-name inequality seal
//! declines, a literal operand, and a float initialiser all still report
//! `return in if/else arm`. A two-statement arm reports `local declaration in
//! if/else arm`. An `elseif` reports `if with elseif`. A const local reports
//! `const local` at the name. A statement after the if still reports `return
//! in if/else arm`, because the arm gate runs first. `return 1 + 1` keeps
//! `non-call return value`. The frozen `if n < 1` arm that returns `n` is not
//! this shape. Canonical integer arms belong to the two-name equality seal.
//! One named arm and one canonical integer belong to the two-name equality
//! mixed-arms seal. One local compared with `==` against a canonical integer,
//! returning that local from the then arm, belongs to the equality name-then
//! seal. Those are not among the eight refusals.
//!
//! Two projection tests pin the arm slots. A third projection pins reversed
//! operands. Four runtime halts cover the unequal else arm, the swapped else
//! arm, and both then arms when the locals are equal. Eight plan-phase
//! refusals, one `return 1 + 1` pin, one frozen-spelling pin and three
//! structural pins that the two-name equality, equality name-then and equality
//! mixed-arms fixtures stay with those seals.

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
        .join("tests/fixtures/luajit/strict-terminal-two-name-eq-arms.lua")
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

fn slot_pair(code: &[Insn]) -> (Vec<u8>, Vec<u8>) {
    let stores = code
        .iter()
        .filter(|insn| insn.op == OpCode::Stloc)
        .map(|insn| insn.operand.clone())
        .collect::<Vec<_>>();
    assert!(stores.len() >= 2, "two initialiser stores");
    let first = stores[0].clone();
    let second = stores[1].clone();
    assert_ne!(first, second, "the two locals are distinct slots");
    assert!(
        stores
            .iter()
            .all(|operand| operand == &first || operand == &second),
        "every store is one of the two local slots"
    );
    (first, second)
}

/// `left == right` lowers as one `ceq` of the two locals, in source order.
/// The branch consumes that equality immediately. There is no `not`.
fn assert_equal(code: &[Insn], left_slot: &[u8], right_slot: &[u8], listing: &str) {
    assert_eq!(count(code, OpCode::Ceq), 1, "one equality\n{listing}");
    assert_eq!(count(code, OpCode::Not), 0, "equality is not negated\n{listing}");
    assert_eq!(count(code, OpCode::Clt), 0, "{listing}");
    assert_eq!(count(code, OpCode::Cgt), 0, "{listing}");
    let compared = code
        .iter()
        .position(|insn| insn.op == OpCode::Ceq)
        .expect("equality");
    let left = code.get(compared - 2).expect("left operand");
    let right = code.get(compared - 1).expect("right operand");
    assert_eq!(left.op, OpCode::Ldloc, "left load\n{listing}");
    assert_eq!(left.operand, left_slot, "left slot\n{listing}");
    assert_eq!(right.op, OpCode::Ldloc, "right load\n{listing}");
    assert_eq!(right.operand, right_slot, "right slot\n{listing}");
    let branch = code.get(compared + 1).expect("branch");
    assert_eq!(
        branch.op,
        OpCode::Brfalse,
        "the branch consumes the equality\n{listing}"
    );
}

fn assert_arm_slots(
    code: &[Insn],
    then_slot: &[u8],
    else_slot: &[u8],
    listing: &str,
) {
    let branch = code
        .iter()
        .find(|insn| insn.op == OpCode::Brfalse)
        .expect("branch");
    let then_arm = code
        .iter()
        .find(|insn| insn.ip == branch.ip + 1 + branch.operand.len())
        .expect("then arm");
    assert_eq!(
        then_arm.op,
        OpCode::Ldloc,
        "then returns the named slot, not a folded constant\n{listing}"
    );
    assert_eq!(then_arm.operand, then_slot, "then slot\n{listing}");
    let else_arm = code
        .iter()
        .find(|insn| insn.ip == jump_target(branch))
        .expect("else arm");
    assert_eq!(
        else_arm.op,
        OpCode::Ldloc,
        "else returns the named slot, not a folded constant\n{listing}"
    );
    assert_eq!(else_arm.operand, else_slot, "else slot\n{listing}");
}

/// One equality in source order `a == b`, one branch, then loads `a`, else
/// loads `b`. The comparison is not folded, and neither arm is a constant.
#[test]
fn strict_terminal_two_name_eq_arms_projects_eq_of_a_then_b_and_both_arm_slots() {
    let compiled = compile_fixture();
    let listing = vm::disassemble_program(&compiled.program);
    assert!(
        compiled.program.imports.is_empty(),
        "imports={:?}\n{listing}",
        compiled.program.imports
    );
    assert_eq!(compiled.locals, 2, "the two local slots\n{listing}");
    let code = decode(&compiled.program.code);
    let (first, second) = slot_pair(&code);
    assert_equal(&code, &first, &second, &listing);
    assert_eq!(count(&code, OpCode::Brfalse), 1, "one branch\n{listing}");
    assert_eq!(count(&code, OpCode::Br), 1, "the if join\n{listing}");
    assert_eq!(count(&code, OpCode::Ret), 1, "{listing}");
    assert_arm_slots(&code, &first, &second, &listing);
}

/// The arms are swapped. The condition is still `a == b`. The then arm loads
/// `b` and the else arm loads `a`.
#[test]
fn strict_terminal_two_name_eq_arms_projects_swapped_arm_slots() {
    let source = "\
local a = 1
local b = 2
if a == b then
  return b
else
  return a
end
";
    let compiled = compile_source(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    let (first, second) = slot_pair(&code);
    assert_equal(&code, &first, &second, &listing);
    assert_arm_slots(&code, &second, &first, &listing);
}

/// `1 == 2` is false, so the else arm returns `b`.
///
/// This source was pinned as a refusal by
/// `strict_terminal_local_arms_refuses_an_equality_predicate`,
/// `strict_terminal_two_name_inequality_refuses_an_equality_predicate` and
/// `strict_terminal_two_name_le_refuses_an_equality_predicate`. Those pins
/// moved here.
#[test]
fn strict_terminal_two_name_eq_arms_halts_with_two() {
    let mut guest = bind(compile_fixture());
    assert_eq!(guest.run().expect("fixture run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(2.0)]);
}

/// The same initials with the arms swapped. The else arm returns `a`.
#[test]
fn strict_terminal_two_name_eq_arms_swapped_arms_halt_with_one() {
    let source = "\
local a = 1
local b = 2
if a == b then
  return b
else
  return a
end
";
    assert_eq!(halt(source), vec![Value::Float(1.0)]);
}

/// Equal locals take the then arm, so the halt is `a`, not the else slot.
#[test]
fn strict_terminal_two_name_eq_arms_equal_values_take_the_then_arm() {
    let source = "\
local a = 1
local b = 1
if a == b then
  return a
else
  return b
end
";
    assert_eq!(halt(source), vec![Value::Float(1.0)]);
}

/// Equal locals with swapped arms take the then arm, so the halt is `b`.
#[test]
fn strict_terminal_two_name_eq_arms_equal_swapped_arms_return_the_then_slot() {
    let source = "\
local a = 2
local b = 2
if a == b then
  return b
else
  return a
end
";
    assert_eq!(halt(source), vec![Value::Float(2.0)]);
}

/// `b == a` keeps source order. Equality is commutative, so the halt does not
/// prove the operand order. The loads do.
#[test]
fn strict_terminal_two_name_eq_arms_reads_the_operands_in_source_order() {
    let source = "\
local a = 1
local b = 2
if b == a then
  return a
else
  return b
end
";
    let compiled = compile_source(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    let (first, second) = slot_pair(&code);
    assert_equal(&code, &second, &first, &listing);
    assert_arm_slots(&code, &first, &second, &listing);
    assert_eq!(halt(source), vec![Value::Float(2.0)]);
}

/// Two-local `==` with canonical integer arms belongs to the two-name equality
/// seal. The unequal spelling halts at 2, and the arms are constants.
#[test]
fn strict_terminal_two_name_eq_arms_leaves_literal_arms_with_the_equality_seal() {
    let source = "\
local a = 1
local b = 2
if a == b then
  return 1
else
  return 2
end
";
    let compiled = compile_source(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Ceq), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Not), 0, "{listing}");
    let branch = code
        .iter()
        .find(|insn| insn.op == OpCode::Brfalse)
        .expect("branch");
    let then_arm = code
        .iter()
        .find(|insn| insn.ip == branch.ip + 1 + branch.operand.len())
        .expect("then arm");
    assert_ne!(
        then_arm.op,
        OpCode::Ldloc,
        "literal then arm is not a named slot\n{listing}"
    );
    assert_eq!(halt(source), vec![Value::Float(2.0)]);
}

/// One local, a named then arm and a literal else arm belong to the equality
/// name-then seal.
#[test]
fn strict_terminal_two_name_eq_arms_leaves_the_eq_name_then_seal_its_chunk() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-eq-name-then.lua");
    let compiled = vm::compile_source_file_with_options(path, strict_options())
        .unwrap_or_else(|error| panic!("eq-name-then fixture refused: {error}"));
    assert_eq!(compiled.locals, 1, "one local, not this seal's two");
    let mut guest = bind(compiled);
    assert_eq!(guest.run().expect("eq-name-then run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(5.0)]);
}

/// One named arm and one canonical integer belong to the two-name equality
/// mixed-arms seal.
#[test]
fn strict_terminal_two_name_eq_arms_leaves_the_mixed_arms_seal_its_chunk() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-two-name-eq-mixed.lua");
    let compiled = vm::compile_source_file_with_options(path, strict_options())
        .unwrap_or_else(|error| panic!("eq-mixed fixture refused: {error}"));
    let mut guest = bind(compiled);
    assert_eq!(guest.run().expect("eq-mixed run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(1.0)]);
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

fn assert_statement_refusal(source: &str, start: usize, end: usize, shape: &str) {
    assert_plan_refusal(source, start, end, "UnsupportedStatement", shape);
}

fn at(source: &str, needle: &str) -> (usize, usize) {
    let start = source
        .find(needle)
        .unwrap_or_else(|| panic!("missing {needle} in {source}"));
    (start, start + needle.len())
}

/// The exact two-local `<` with named arms belongs to the local-arms seal.
/// A less-than that seal declines, here a literal on the right, falls through
/// to the arm refusal.
#[test]
fn strict_terminal_two_name_eq_arms_refuses_a_less_than_predicate() {
    let source = "\
local a = 1
local b = 2
if a < 3 then
  return a
else
  return b
end
";
    let (start, end) = at(source, "return a");
    assert_statement_refusal(source, start, end, "return in if/else arm");
}

/// The exact two-local `~=` with named arms belongs to the two-name inequality
/// seal. A not-equal that seal declines, here a literal on the right, falls
/// through to the arm refusal.
#[test]
fn strict_terminal_two_name_eq_arms_refuses_a_not_equal_predicate() {
    let source = "\
local a = 1
local b = 2
if a ~= 1 then
  return a
else
  return b
end
";
    let (start, end) = at(source, "return a");
    assert_statement_refusal(source, start, end, "return in if/else arm");
}

/// A literal on the right of `==`. The arm gate runs before the condition is
/// planned, so this does not reach a comparison diagnostic. It is also not the
/// equality name-then chunk: that seal is two statements and one local.
#[test]
fn strict_terminal_two_name_eq_arms_refuses_a_literal_operand() {
    let source = "\
local a = 1
local b = 2
if a == 1 then
  return a
else
  return b
end
";
    let (start, end) = at(source, "return a");
    assert_statement_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_two_name_eq_arms_refuses_a_two_statement_arm() {
    let source = "\
local a = 1
local b = 2
if a == b then
  local c = 1
  return a
else
  return b
end
";
    let (start, end) = at(source, "local c = 1");
    assert_statement_refusal(source, start, end, "local declaration in if/else arm");
}

#[test]
fn strict_terminal_two_name_eq_arms_refuses_an_if_with_an_elseif() {
    let source = "\
local a = 1
local b = 2
if a == b then
  return a
elseif a == b then
  return b
else
  return b
end
";
    let start = source.find("if a == b then").expect("if");
    let end = start + source[start..].find("end").expect("end") + "end".len();
    assert_statement_refusal(source, start, end, "if with elseif");
}

#[test]
fn strict_terminal_two_name_eq_arms_refuses_a_const_local() {
    let source = "\
const a = 1
local b = 2
if a == b then
  return a
else
  return b
end
";
    let start = source.find("const ").expect("const") + "const ".len();
    assert_eq!(&source[start..start + 1], "a");
    assert_statement_refusal(source, start, start + 1, "const local");
}

#[test]
fn strict_terminal_two_name_eq_arms_refuses_a_float_initialiser() {
    let source = "\
local a = 1.0
local b = 2
if a == b then
  return a
else
  return b
end
";
    let (start, end) = at(source, "return a");
    assert_statement_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_two_name_eq_arms_refuses_a_statement_after_the_if() {
    let source = "\
local a = 1
local b = 2
if a == b then
  return a
else
  return b
end
local c = 3
";
    let (start, end) = at(source, "return a");
    assert_statement_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_two_name_eq_arms_refuses_return_one_plus_one() {
    let source = "return 1 + 1\n";
    let (start, end) = at(source, "1 + 1");
    assert_plan_refusal(source, start, end, "UnsupportedExpression", "non-call return value");
}

/// The frozen spike puts `return n` in an arm of `if n < 1`. That source is
/// not two names compared with `==`, so this seal declines it and the ordinary
/// planner keeps the arm refusal.
#[test]
fn strict_terminal_two_name_eq_arms_declines_the_frozen_less_than_return() {
    let source = "local t = {}\nlocal n = 0\nif n < 1 then\nreturn n\nelse\n\nend\nreturn n\n";
    let (start, end) = at(source, "return n");
    assert_statement_refusal(source, start, end, "return in if/else arm");
}
