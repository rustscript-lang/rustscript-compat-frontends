//! The sealed terminal less-or-equal whose arms return canonical integers.
//!
//! The admitted chunk is `local a = 1`, `local b = 2` and `if a <= b then
//! return 1 else return 0 end`. The projection is one less-or-equal in source
//! order, one conditional branch, and two scalar arm values. Existing IR has
//! no less-or-equal node, so the comparison is `Not(Gt)`: one `cgt` of the
//! two locals, left then right, then one `not`. The fixture halts at
//! `[Float(1.0)]`. `local a = 2` and `local b = 2` halt at `[Float(1.0)]`:
//! equality is true, so the then arm returns `1`. `if b <= a` with `a` 1 and
//! `b` 2 halts at `[Float(0.0)]`, and the loads keep source order.
//!
//! Counts, kept apart: two bytecode projections (source order, and the
//! reversed operand order); three runtime halts (fixture `1`, equal pair `1`,
//! reversed operands `0`, the last asserted inside the reversed projection);
//! ten plan-phase refusals; one frozen empty-arm pin. The ten refusals are a
//! less-than the less-than seal declines, an equality the two-name equality
//! seal declines, a not-equal the not-equal seal declines, two literals, a
//! literal arm, a two-statement arm, an `elseif`, a const local, a float
//! initialiser and a statement after the if.
//!
//! A near-miss keeps the original strict plan refusal. This module does not
//! admit those chunks, and it does not change the ordinary if-arm refusal.
//! The arm check runs before the condition is planned, so a less-than the
//! less-than seal declines, an equality the two-name equality seal declines,
//! a not-equal the not-equal seal declines, two literals, a literal arm and a
//! float initialiser all still report `return in if/else arm`. A
//! two-statement arm reports `local declaration in if/else arm`. An `elseif`
//! reports `if with elseif`. A const local reports `const local` at the name.
//! A statement after the if still reports `return in if/else arm`, because
//! the arm gate runs first. The exact two-local `<` with literal arms belongs
//! to the less-than seal. The exact two-local `==` with literal arms belongs
//! to the two-name equality seal. The exact two-local `~=` with literal arms
//! belongs to the not-equal seal. The exact two-local `<=` with named arms
//! belongs to the two-name less-or-equal seal. The exact one-local `<=` with
//! canonical integer arms belongs to the less-or-equal literal seal. Those
//! five are not among the ten refusals. The empty-then chunk `local n = 2` /
//! `if n <= 3 then end` / `return n` is a separate plan-phase pin: this seal
//! declines it, and the ordinary planner keeps `if condition does not support
//! the <= operator` on the condition span.
//!
//! `strict_terminal_less_than_refuses_a_less_or_equal_predicate` pinned this
//! admitted shape as `return in if/else arm`. It moved here as the fixture
//! halt. The less-than module header still names that refusal; that comment
//! was left in place.
//!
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
        .join("tests/fixtures/luajit/strict-terminal-two-name-le-literal.lua")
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

/// `left <= right` lowers as one `cgt` of the two locals, in source order,
/// then one `not`. The branch consumes that less-or-equal immediately.
fn assert_less_or_equal(code: &[Insn], left_slot: &[u8], right_slot: &[u8], listing: &str) {
    assert_eq!(
        count(code, OpCode::Cgt),
        1,
        "one greater-than under the not\n{listing}"
    );
    assert_eq!(count(code, OpCode::Not), 1, "one not\n{listing}");
    assert_eq!(count(code, OpCode::Clt), 0, "not a less-than\n{listing}");
    assert_eq!(count(code, OpCode::Ceq), 0, "{listing}");
    let compared = code
        .iter()
        .position(|insn| insn.op == OpCode::Cgt)
        .expect("less-or-equal");
    let left = code.get(compared - 2).expect("left operand");
    let right = code.get(compared - 1).expect("right operand");
    assert_eq!(left.op, OpCode::Ldloc, "left load\n{listing}");
    assert_eq!(left.operand, left_slot, "left slot\n{listing}");
    assert_eq!(right.op, OpCode::Ldloc, "right load\n{listing}");
    assert_eq!(right.operand, right_slot, "right slot\n{listing}");
    let negated = code.get(compared + 1).expect("not");
    assert_eq!(
        negated.op,
        OpCode::Not,
        "less-or-equal is cgt then not\n{listing}"
    );
    assert_eq!(
        negated.ip,
        code[compared].ip + 1,
        "the not belongs to the comparison\n{listing}"
    );
    let branch = code.get(compared + 2).expect("branch");
    assert_eq!(
        branch.op,
        OpCode::Brfalse,
        "the branch consumes the less-or-equal\n{listing}"
    );
    assert_eq!(
        branch.ip,
        negated.ip + 1,
        "the branch follows the not\n{listing}"
    );
}

/// One less-or-equal comparison in source order, one conditional branch, and
/// two literal arm returns.
///
/// `a <= b` lowers as one `cgt` of the two locals, left then right, then one
/// `not`. The if lowers as one `brfalse` and the join `br` that existing if
/// codegen always emits. The then arm loads 1; the else arm loads 0. Neither
/// arm folds an initialiser. Both join before the chunk `ret`. No host import
/// is projected, and no third local is allocated.
#[test]
fn strict_terminal_two_name_le_literal_projects_one_negated_greater_than() {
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
    assert_eq!(compiled.locals, 2, "the two local slots\n{listing}");
    let code = decode(&compiled.program.code);
    let (first, second) = slot_pair(&code);
    assert_less_or_equal(&code, &first, &second, &listing);
    assert_eq!(count(&code, OpCode::Brfalse), 1, "one branch\n{listing}");
    assert_eq!(count(&code, OpCode::Br), 1, "the if join\n{listing}");
    assert_eq!(count(&code, OpCode::Ret), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Call), 0, "{listing}");
    assert_eq!(count(&code, OpCode::CallValue), 0, "{listing}");

    let branch = code
        .iter()
        .find(|insn| insn.op == OpCode::Brfalse)
        .expect("branch");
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
        compiled.program.constants.contains(&Value::Float(2.0)),
        "second initialiser constant\n{listing}"
    );
    eprintln!(
        "TERMINAL_TWO_NAME_LE_LITERAL imports=[] locals=2 comparison=cgt+not branch=brfalse->{else_ip} returns=2"
    );
}

/// `a` is 1 and `b` is 2, so `a <= b` takes the then arm and returns 1.
///
/// This is the runtime pin moved from
/// `strict_terminal_less_than_refuses_a_less_or_equal_predicate`.
#[test]
fn strict_terminal_two_name_le_literal_halts_with_one() {
    let mut guest = bind(compile_fixture());
    assert_eq!(guest.run().expect("fixture run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(1.0)]);
    eprintln!(
        "TERMINAL_TWO_NAME_LE_LITERAL fixture=strict-terminal-two-name-le-literal.lua status=Halted result=1"
    );
}

/// The bound is inclusive. `2 <= 2` is true, so the then arm returns 1.
/// The else arm is not taken. The comparison is still a negated greater-than
/// of the two slots, not a folded constant.
#[test]
fn strict_terminal_two_name_le_literal_equal_values_halt_with_one() {
    let source = "\
local a = 2
local b = 2
if a <= b then
  return 1
else
  return 0
end
";
    let compiled = compile_source(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    let (first, second) = slot_pair(&code);
    assert_less_or_equal(&code, &first, &second, &listing);
    assert_eq!(halt(source), vec![Value::Float(1.0)]);
    eprintln!("TERMINAL_TWO_NAME_LE_LITERAL initial=2,2 status=Halted result=1");
}

/// The predicate may put the later binding on the left. `b <= a` is false, so
/// the else arm returns 0. `<=` is not commutative, so the halt value does not
/// prove operand order. The loads do.
#[test]
fn strict_terminal_two_name_le_literal_reads_the_operands_in_source_order() {
    let source = "\
local a = 1
local b = 2
if b <= a then
  return 1
else
  return 0
end
";
    let compiled = compile_source(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    let (first, second) = slot_pair(&code);
    assert_less_or_equal(&code, &second, &first, &listing);
    assert_eq!(halt(source), vec![Value::Float(0.0)]);
    eprintln!("TERMINAL_TWO_NAME_LE_LITERAL reversed_operands status=Halted result=0");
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

fn assert_statement_refusal(source: &str, start: usize, end: usize, shape: &str) {
    assert_plan_refusal(source, start, end, "UnsupportedStatement", shape);
}

fn at(source: &str, needle: &str) -> (usize, usize) {
    let start = source
        .find(needle)
        .unwrap_or_else(|| panic!("missing {needle} in {source}"));
    (start, start + needle.len())
}

/// The exact two-local `<` with literal arms belongs to the less-than seal.
/// A less-than that seal declines, here a named then arm, falls through to
/// the arm refusal.
#[test]
fn strict_terminal_two_name_le_literal_refuses_a_less_than_predicate() {
    let source = "\
local a = 1
local b = 2
if a < b then
  return a
else
  return 0
end
";
    let (start, end) = at(source, "return a");
    assert_statement_refusal(source, start, end, "return in if/else arm");
}

/// Two-local `==` with literal arms belongs to the two-name equality seal.
/// An equality that seal declines, here a named then arm, falls through to
/// the arm refusal.
#[test]
fn strict_terminal_two_name_le_literal_refuses_an_equality_predicate() {
    let source = "\
local a = 1
local b = 2
if a == b then
  return a
else
  return 0
end
";
    let (start, end) = at(source, "return a");
    assert_statement_refusal(source, start, end, "return in if/else arm");
}

/// The exact two-local `~=` with literal arms belongs to the not-equal seal.
/// A not-equal that seal declines, here a named then arm, falls through to
/// the arm refusal.
#[test]
fn strict_terminal_two_name_le_literal_refuses_a_not_equal_predicate() {
    let source = "\
local a = 1
local b = 2
if a ~= b then
  return a
else
  return 0
end
";
    let (start, end) = at(source, "return a");
    assert_statement_refusal(source, start, end, "return in if/else arm");
}

/// A literal on both sides of `<=`. The arm gate runs before the condition is
/// planned, so this does not reach a comparison diagnostic.
#[test]
fn strict_terminal_two_name_le_literal_refuses_two_literals() {
    let source = "\
local a = 1
local b = 2
if 1 <= 2 then
  return 1
else
  return 0
end
";
    let (start, end) = at(source, "return 1");
    assert_statement_refusal(source, start, end, "return in if/else arm");
}

/// One arm is a literal and the other names a binding. Canonical integer arms
/// on a two-local `<=` are this seal; named arms belong to the two-name
/// less-or-equal seal. This near-miss is neither.
#[test]
fn strict_terminal_two_name_le_literal_refuses_a_literal_arm_value() {
    let source = "\
local a = 1
local b = 2
if a <= b then
  return 1
else
  return b
end
";
    let (start, end) = at(source, "return 1");
    assert_statement_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_two_name_le_literal_refuses_a_two_statement_arm() {
    let source = "\
local a = 1
local b = 2
if a <= b then
  local c = 1
  return 1
else
  return 0
end
";
    let (start, end) = at(source, "local c = 1");
    assert_statement_refusal(source, start, end, "local declaration in if/else arm");
}

#[test]
fn strict_terminal_two_name_le_literal_refuses_an_if_with_an_elseif() {
    let source = "\
local a = 1
local b = 2
if a <= b then
  return 1
elseif a <= b then
  return 0
else
  return 0
end
";
    let start = source.find("if a <= b then").expect("if");
    let end = start + source[start..].find("end").expect("end") + "end".len();
    assert_statement_refusal(source, start, end, "if with elseif");
}

#[test]
fn strict_terminal_two_name_le_literal_refuses_a_const_local() {
    let source = "\
const a = 1
local b = 2
if a <= b then
  return 1
else
  return 0
end
";
    let start = source.find("const ").expect("const") + "const ".len();
    assert_eq!(&source[start..start + 1], "a");
    assert_statement_refusal(source, start, start + 1, "const local");
}

#[test]
fn strict_terminal_two_name_le_literal_refuses_a_float_initialiser() {
    let source = "\
local a = 1.0
local b = 2
if a <= b then
  return 1
else
  return 0
end
";
    let (start, end) = at(source, "return 1");
    assert_statement_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_two_name_le_literal_refuses_a_statement_after_the_if() {
    let source = "\
local a = 1
local b = 2
if a <= b then
  return 1
else
  return 0
end
local c = 3
";
    let (start, end) = at(source, "return 1");
    assert_statement_refusal(source, start, end, "return in if/else arm");
}

/// The frozen pin is `local n = 2` / `if n <= 3 then end` / `return n`. An
/// empty then arm, no else and a trailing return is not this seal's chunk, so
/// the ordinary planner keeps the condition refusal on `n <= 3`.
#[test]
fn strict_terminal_two_name_le_literal_declines_the_empty_then_less_or_equal() {
    let source = "local n = 2\nif n <= 3 then end\nreturn n\n";
    let (start, end) = at(source, "n <= 3");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedExpression",
        "if condition does not support the <= operator",
    );
}
