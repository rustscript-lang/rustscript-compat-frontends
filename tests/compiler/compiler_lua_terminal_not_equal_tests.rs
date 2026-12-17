//! The sealed terminal not-equal if/else at the production strict file entry.
//!
//! The admitted chunk is `local a = 1`, `local b = 2` and `if a ~= b then
//! return 1 else return 0 end`. The projection is one not-equal comparison in
//! source order, one conditional branch, two scalar arm values and two local
//! slots. The fixture halts at `[Float(1.0)]`. The same arms with both locals
//! equal halt at `[Float(0.0)]`.
//!
//! `~=` is commutative, so a reversed predicate cannot be proved by the halt
//! value. The later-binding-on-the-left case pins the load order instead.
//!
//! A near-miss keeps the original strict plan refusal. This module does not
//! admit those chunks, and it does not change the ordinary if-arm refusal.
//! The arm check runs before the condition is planned, so two literals, a
//! comparison against a literal, a float initialiser,
//! a statement after the if and a return outside the if all still report
//! `return in if/else arm`. An arm returning one of the two bindings belongs
//! to the two-name less-than mixed-arms seal and is pinned there as a halt at
//! 1, and a two-name `==` with canonical integer arms is not
//! a near-miss of this seal. That chunk belongs to the two-name equality seal
//! and is pinned there as a halt at 0. A one-armed `t ~= nil` whose body is a
//! local declaration still reports `if condition does not support the ~=
//! operator`. The same comparison with two return arms reports `return in
//! if/else arm` instead, because the arm gate runs earlier. A two-local `<`
//! with named arms belongs to the local-arms seal, the literal-arm form to the
//! less-than seal, and the form mixing one named arm with one literal arm to
//! the two-name less-than mixed-arms seal. The two-local `~=` mixing one named
//! arm with one canonical integer belongs to the two-name not-equal mixed-arms
//! seal. The refusal pin moved to
//! `strict_terminal_two_name_ne_mixed_halts_with_one`.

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
        .join("tests/fixtures/luajit/strict-terminal-not-equal.lua")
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

/// `left ~= right` lowers as one `ceq` of the two locals, in source order,
/// then one `not`. The branch consumes that not-equal immediately.
fn assert_not_equal(code: &[Insn], left_slot: &[u8], right_slot: &[u8], listing: &str) {
    assert_eq!(
        count(code, OpCode::Ceq),
        1,
        "one equality under the not\n{listing}"
    );
    assert_eq!(count(code, OpCode::Not), 1, "one not\n{listing}");
    assert_eq!(count(code, OpCode::Clt), 0, "{listing}");
    assert_eq!(count(code, OpCode::Cgt), 0, "{listing}");
    let compared = code
        .iter()
        .position(|insn| insn.op == OpCode::Ceq)
        .expect("not-equal");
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
        "not-equal is ceq then not\n{listing}"
    );
    let branch = code.get(compared + 2).expect("branch");
    assert_eq!(
        branch.op,
        OpCode::Brfalse,
        "the branch consumes the not-equal\n{listing}"
    );
}

/// One not-equal comparison in source order, one conditional branch, two
/// scalar returns and two slots.
///
/// `a ~= b` lowers as one `ceq` of the two locals, left then right, then one
/// `not`. The if lowers as one `brfalse` and the join `br` that existing if
/// codegen always emits. The then arm loads 1; the else arm loads 0. Both
/// join before the chunk `ret`. No host import is projected.
#[test]
fn strict_terminal_not_equal_projects_one_comparison_one_branch_and_two_scalar_returns() {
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
    assert_not_equal(&code, &first, &second, &listing);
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
        "TERMINAL_NOT_EQUAL imports=[] locals=2 comparison=ceq+not branch=brfalse->{else_ip} returns=2"
    );
}

/// `a` is 1 and `b` is 2, so the then arm returns 1.
#[test]
fn strict_terminal_not_equal_halts_with_one() {
    let mut guest = bind(compile_fixture());
    assert_eq!(guest.run().expect("fixture run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(1.0)]);
    eprintln!("TERMINAL_NOT_EQUAL fixture=strict-terminal-not-equal.lua status=Halted result=1");
}

/// Both locals equal, so the else arm returns 0.
#[test]
fn strict_terminal_not_equal_equal_values_halt_with_zero() {
    let source = "\
local a = 2
local b = 2
if a ~= b then
  return 1
else
  return 0
end
";
    assert_eq!(halt(source), vec![Value::Float(0.0)]);
    eprintln!("TERMINAL_NOT_EQUAL initial=2,2 status=Halted result=0");
}

/// The predicate may put the later binding on the left. Halt values cannot
/// prove that order, because `~=` is commutative. The loads do.
#[test]
fn strict_terminal_not_equal_reads_the_operands_in_source_order() {
    let unequal = "\
local a = 1
local b = 2
if b ~= a then
  return 1
else
  return 0
end
";
    let compiled = compile_source(unequal);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    let (first, second) = slot_pair(&code);
    assert_not_equal(&code, &second, &first, &listing);
    assert_eq!(halt(unequal), vec![Value::Float(1.0)]);
    let equal = "\
local a = 2
local b = 2
if b ~= a then
  return 1
else
  return 0
end
";
    let compiled = compile_source(equal);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    let (first, second) = slot_pair(&code);
    assert_not_equal(&code, &second, &first, &listing);
    assert_eq!(halt(equal), vec![Value::Float(0.0)]);
    eprintln!("TERMINAL_NOT_EQUAL reversed_operands status=Halted results=1,0");
}

/// Two-local `<` belongs to the less-than seal. This seal must decline it,
/// and that earlier seal must still emit one `clt` and halt at 1.
#[test]
fn strict_terminal_not_equal_leaves_the_less_than_seal_its_chunk() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-less-than.lua");
    let compiled = vm::compile_source_file_with_options(path, strict_options())
        .unwrap_or_else(|error| panic!("less-than fixture refused: {error}"));
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Clt), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Ceq), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Not), 0, "{listing}");
    let mut guest = bind(compiled);
    assert_eq!(guest.run().expect("less-than run"), VmStatus::Halted);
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

fn assert_arm_refusal(source: &str, needle: &str, shape: &str) {
    let (start, end) = at(source, needle);
    assert_plan_refusal(source, start, end, "UnsupportedStatement", shape);
}

// `if a < b then return 1 else return a end` is admitted by the two-name
// less-than mixed-arms seal. The refusal pin moved to
// `strict_terminal_two_name_lt_mixed_named_else_of_first_halts_with_one`.

#[test]
fn strict_terminal_not_equal_refuses_two_literals() {
    let source = "\
local a = 1
local b = 2
if 1 ~= 2 then
  return 1
else
  return 0
end
";
    assert_arm_refusal(source, "return 1", "return in if/else arm");
}

#[test]
fn strict_terminal_not_equal_refuses_a_comparison_against_a_literal() {
    let source = "\
local a = 1
local b = 2
if a ~= 1 then
  return 1
else
  return 0
end
";
    assert_arm_refusal(source, "return 1", "return in if/else arm");
}

// `if a ~= b then return a else return 0 end` is admitted by the two-name
// not-equal mixed-arms seal. The refusal pin moved to
// `strict_terminal_two_name_ne_mixed_halts_with_one`.

#[test]
fn strict_terminal_not_equal_refuses_a_two_statement_arm() {
    let source = "\
local a = 1
local b = 2
if a ~= b then
  local c = 1
  return 1
else
  return 0
end
";
    assert_arm_refusal(source, "local c = 1", "local declaration in if/else arm");
}

#[test]
fn strict_terminal_not_equal_refuses_an_if_with_an_elseif() {
    let source = "\
local a = 1
local b = 2
if a ~= b then
  return 1
elseif a ~= b then
  return 0
else
  return 0
end
";
    let start = source.find("if a ~= b then").expect("if");
    let end = start + source[start..].find("end").expect("end") + "end".len();
    assert_plan_refusal(source, start, end, "UnsupportedStatement", "if with elseif");
}

#[test]
fn strict_terminal_not_equal_refuses_a_const_local() {
    let source = "\
const a = 1
local b = 2
if a ~= b then
  return 1
else
  return 0
end
";
    let start = source.find("const ").expect("const") + "const ".len();
    assert_eq!(&source[start..start + 1], "a");
    assert_plan_refusal(
        source,
        start,
        start + 1,
        "UnsupportedStatement",
        "const local",
    );
}

#[test]
fn strict_terminal_not_equal_refuses_a_float_initialiser() {
    let source = "\
local a = 1.0
local b = 2
if a ~= b then
  return 1
else
  return 0
end
";
    assert_arm_refusal(source, "return 1", "return in if/else arm");
}

#[test]
fn strict_terminal_not_equal_refuses_a_statement_after_the_if() {
    let source = "\
local a = 1
local b = 2
if a ~= b then
  return 1
else
  return 0
end
local c = 3
";
    assert_arm_refusal(source, "return 1", "return in if/else arm");
}

#[test]
fn strict_terminal_not_equal_refuses_a_trailing_return() {
    let source = "\
local a = 1
local b = 2
if a ~= b then
  return 1
else
  return 0
end
return a
";
    assert_arm_refusal(source, "return 1", "return in if/else arm");
}

/// The frozen pin: no else, body is a local declaration. The condition guard
/// still reports the original `~=` message at the condition span.
#[test]
fn strict_terminal_not_equal_refuses_a_table_compared_with_nil() {
    let source = "local t = {}\nif t ~= nil then\n  local mode = {}\nend\n";
    let (start, end) = at(source, "t ~= nil");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedExpression",
        "if condition does not support the ~= operator",
    );
}

/// Two return arms hit the arm gate before the condition is planned, so the
/// same `t ~= nil` comparison does not reach the `~=` message.
#[test]
fn strict_terminal_not_equal_table_return_arms_keep_the_arm_refusal() {
    let source = "\
local t = {}
if t ~= nil then
  return 1
else
  return 0
end
";
    assert_arm_refusal(source, "return 1", "return in if/else arm");
}
