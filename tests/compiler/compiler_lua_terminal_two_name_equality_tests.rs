//! The sealed terminal two-name equality if/else at the production strict file entry.
//!
//! The admitted chunk is `local a = 1`, `local b = 1` and `if a == b then
//! return 1 else return 0 end`. The projection is one equality comparison in
//! source order, one conditional branch, two scalar arm values and two local
//! slots. The fixture halts at `[Float(1.0)]`. The same arms with `local b = 2`
//! halt at `[Float(0.0)]`. `if b == a` with equal values still halts at 1, and
//! the loads keep source order.
//!
//! Ten near-misses keep the original strict plan refusal. This module does not
//! admit those chunks, and it does not change the ordinary if-arm refusal.
//! The arm check runs before the condition is planned, so a literal operand,
//! two tables, a non-canonical literal arm, a float initialiser and a
//! statement after the if all still report `return in if/else arm`. A
//! two-statement arm reports `local declaration in if/else arm`. An `elseif`
//! reports `if with elseif`. A const local reports `const local` at the name.
//! A two-local `<` or `~=` with canonical integer arms is not a refusal: those
//! seals already own those chunks. The less-than and not-equal refusals here
//! are the same predicates with a non-literal else arm, which those seals
//! decline, so the arm check still reports `return in if/else arm`.
//!
//! One projection test, three runtime cases, ten plan-phase refusals and three
//! structural pins that the equality, less-than and not-equal fixtures stay
//! with those seals.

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
        .join("tests/fixtures/luajit/strict-terminal-two-name-equality.lua")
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

/// `left == right` lowers as one `ceq` of the two locals, in source order.
/// The branch consumes that equality immediately. It is not a negated compare.
fn assert_equality(code: &[Insn], left_slot: &[u8], right_slot: &[u8], listing: &str) {
    assert_eq!(count(code, OpCode::Ceq), 1, "one equality\n{listing}");
    assert_eq!(
        count(code, OpCode::Not),
        0,
        "equality is not negated\n{listing}"
    );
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

/// One equality comparison in source order, one conditional branch, two
/// scalar returns and two slots.
///
/// `a == b` lowers as one `ceq` of the two locals, left then right. The if
/// lowers as one `brfalse` and the join `br` that existing if codegen always
/// emits. The then arm loads 1; the else arm loads 0. Both join before the
/// chunk `ret`. No host import is projected.
#[test]
fn strict_terminal_two_name_equality_projects_one_comparison_one_branch_and_two_scalar_returns() {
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
    assert_equality(&code, &first, &second, &listing);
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
    eprintln!(
        "TERMINAL_TWO_NAME_EQUALITY imports=[] locals=2 comparison=ceq branch=brfalse->{else_ip} returns=2"
    );
}

/// `a` and `b` are both 1, so the then arm returns 1.
#[test]
fn strict_terminal_two_name_equality_halts_with_one() {
    let mut guest = bind(compile_fixture());
    assert_eq!(guest.run().expect("fixture run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(1.0)]);
    eprintln!(
        "TERMINAL_TWO_NAME_EQUALITY fixture=strict-terminal-two-name-equality.lua status=Halted result=1"
    );
}

/// The same arms with `local b = 2` take the else return.
///
/// The less-than and not-equal modules used to pin this source as `return in
/// if/else arm`. It moved here as a runtime pin rather than being deleted.
#[test]
fn strict_terminal_two_name_equality_unequal_values_halt_with_zero() {
    let source = "\
local a = 1
local b = 2
if a == b then
  return 1
else
  return 0
end
";
    assert_eq!(halt(source), vec![Value::Float(0.0)]);
    eprintln!("TERMINAL_TWO_NAME_EQUALITY initial=1,2 status=Halted result=0");
}

/// The predicate may put the later binding on the left. Halt values cannot
/// prove that order, because `==` is commutative. The loads do. Equal values
/// still take the then arm.
#[test]
fn strict_terminal_two_name_equality_reads_the_operands_in_source_order() {
    let source = "\
local a = 1
local b = 1
if b == a then
  return 1
else
  return 0
end
";
    let compiled = compile_source(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    let (first, second) = slot_pair(&code);
    assert_equality(&code, &second, &first, &listing);
    assert_eq!(halt(source), vec![Value::Float(1.0)]);
    eprintln!("TERMINAL_TWO_NAME_EQUALITY reversed_operands status=Halted result=1");
}

/// Canonical `name == integer` stays with the equality seal.
#[test]
fn strict_terminal_two_name_equality_leaves_the_equality_seal_its_chunk() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-equality.lua");
    let compiled = vm::compile_source_file_with_options(path, strict_options())
        .unwrap_or_else(|error| panic!("equality fixture refused: {error}"));
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Ceq), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Not), 0, "{listing}");
    assert_eq!(compiled.locals, 1, "{listing}");
    let mut guest = bind(compiled);
    assert_eq!(guest.run().expect("equality run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(7.0)]);
}

/// Two-local `<` with literal arms belongs to the less-than seal.
#[test]
fn strict_terminal_two_name_equality_leaves_the_less_than_seal_its_chunk() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-less-than.lua");
    let compiled = vm::compile_source_file_with_options(path, strict_options())
        .unwrap_or_else(|error| panic!("less-than fixture refused: {error}"));
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Clt), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Ceq), 0, "{listing}");
    let mut guest = bind(compiled);
    assert_eq!(guest.run().expect("less-than run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(1.0)]);
}

/// Two-local `~=` with literal arms belongs to the not-equal seal.
#[test]
fn strict_terminal_two_name_equality_leaves_the_not_equal_seal_its_chunk() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-not-equal.lua");
    let compiled = vm::compile_source_file_with_options(path, strict_options())
        .unwrap_or_else(|error| panic!("not-equal fixture refused: {error}"));
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Ceq), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Not), 1, "{listing}");
    let mut guest = bind(compiled);
    assert_eq!(guest.run().expect("not-equal run"), VmStatus::Halted);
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

/// The plan message cites the offending span. The entry then reports the first
/// line of that span, from column 1 through the newline, the same split the
/// other sealed-shape refusals already lock.
fn assert_plan_refusal(source: &str, start: usize, end: usize, shape: &str) {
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
            .contains(&format!("UnsupportedStatement {{ shape: \"{shape}\" }}")),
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

/// A two-local `<` with literal arms belongs to the less-than seal and is
/// pinned by `leaves_the_less_than_seal_its_chunk`. A less-than that seal
/// declines, here a non-literal else arm, falls through to the arm refusal.
#[test]
fn strict_terminal_two_name_equality_refuses_a_less_than_predicate() {
    let source = "\
local a = 1
local b = 2
if a < b then
  return 1
else
  return a
end
";
    let (start, end) = at(source, "return 1");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

/// A two-local `~=` with literal arms belongs to the not-equal seal and is
/// pinned by `leaves_the_not_equal_seal_its_chunk`. A not-equal that seal
/// declines, here a non-literal else arm, falls through to the arm refusal.
/// The `~=` operator message is not reached: the arm gate runs first.
#[test]
fn strict_terminal_two_name_equality_refuses_a_not_equal_predicate() {
    let source = "\
local a = 1
local b = 2
if a ~= b then
  return 1
else
  return a
end
";
    let (start, end) = at(source, "return 1");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_two_name_equality_refuses_a_literal_operand() {
    let source = "\
local a = 1
local b = 1
if a == 1 then
  return 1
else
  return 0
end
";
    let (start, end) = at(source, "return 1");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_two_name_equality_refuses_two_tables() {
    let source = "\
local a = {}
local b = {}
if a == b then
  return 1
else
  return 0
end
";
    let (start, end) = at(source, "return 1");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

/// `1.0` is a literal arm value, but not a canonical decimal integer. The arm
/// gate runs before that spelling is classified.
#[test]
fn strict_terminal_two_name_equality_refuses_a_literal_arm_value() {
    let source = "\
local a = 1
local b = 1
if a == b then
  return 1.0
else
  return 0
end
";
    let (start, end) = at(source, "return 1.0");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_two_name_equality_refuses_a_two_statement_arm() {
    let source = "\
local a = 1
local b = 1
if a == b then
  local c = 1
  return 1
else
  return 0
end
";
    let (start, end) = at(source, "local c = 1");
    assert_plan_refusal(source, start, end, "local declaration in if/else arm");
}

#[test]
fn strict_terminal_two_name_equality_refuses_an_if_with_an_elseif() {
    let source = "\
local a = 1
local b = 1
if a == b then
  return 1
elseif a == b then
  return 0
else
  return 0
end
";
    let start = source.find("if a == b then").expect("if");
    let end = start + source[start..].find("end").expect("end") + "end".len();
    assert_plan_refusal(source, start, end, "if with elseif");
}

#[test]
fn strict_terminal_two_name_equality_refuses_a_const_local() {
    let source = "\
const a = 1
local b = 1
if a == b then
  return 1
else
  return 0
end
";
    let start = source.find("const ").expect("const") + "const ".len();
    assert_eq!(&source[start..start + 1], "a");
    assert_plan_refusal(source, start, start + 1, "const local");
}

#[test]
fn strict_terminal_two_name_equality_refuses_a_float_initialiser() {
    let source = "\
local a = 1.0
local b = 1
if a == b then
  return 1
else
  return 0
end
";
    let (start, end) = at(source, "return 1");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_two_name_equality_refuses_a_statement_after_the_if() {
    let source = "\
local a = 1
local b = 1
if a == b then
  return 1
else
  return 0
end
local c = 3
";
    let (start, end) = at(source, "return 1");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}
