//! The sealed terminal equality whose then arm returns the local, at the
//! production strict file entry.
//!
//! The admitted chunk is `local x = 5` and `if x == 5 then return x else
//! return 0 end`. The projection is one equality comparison in source order,
//! one conditional branch, one named-slot return, one literal return and one
//! local slot. The fixture halts at `[Float(5.0)]`. The same arms with
//! `local x = 4` halt at `[Float(0.0)]`. `if 5 == x` is the other admitted
//! operand order and also halts at 5.
//!
//! `local x = 3` / `if x == 5 then return x else return 0 end` used to be the
//! mixed-arms seal's equality refusal. That shape is this seal, so the case
//! moved here as a halt at 0. `local x = 1` / `if x == 1 then return x else
//! return 8 end` used to be the equality seal's non-literal-then refusal.
//! That shape is this seal too, so it moved here as a halt at 1.
//!
//! Ten refusal categories keep the original strict plan refusal. This module
//! does not admit those chunks, and it does not change the ordinary if-arm
//! refusal. The arm check runs before the condition is planned, so a
//! less-or-equal, a not-equal, two literals, two names, a non-canonical
//! literal then value, a float initialiser and a statement after the if still
//! report `return in if/else arm`. A two-statement arm reports `local
//! declaration in if/else arm`. An `elseif` reports `if with elseif`. A const
//! local reports `const local`. A canonical integer then belongs to the
//! equality seal, so the literal-then pin uses a float spelling that seal
//! declines.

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
        .join("tests/fixtures/luajit/strict-terminal-eq-name-then.lua")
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

/// One equality, one conditional branch, one named-slot return, one literal
/// return and one slot.
///
/// `x == 5` lowers as one `ceq` of the local and the literal, in that order.
/// The if lowers as one `brfalse` and the join `br` that existing if codegen
/// always emits. The then arm loads the slot; the else arm loads 0. Both join
/// before the chunk `ret`. Codegen then drops that same slot; those stores
/// are not a second local. No host import is projected.
#[test]
fn strict_terminal_eq_name_then_projects_one_equality_one_branch_and_mixed_returns() {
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
    assert_eq!(count(&code, OpCode::Ceq), 1, "one equality\n{listing}");
    assert_eq!(count(&code, OpCode::Clt), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Cgt), 0, "{listing}");
    assert_eq!(
        count(&code, OpCode::Not),
        0,
        "equality is not a negated compare\n{listing}"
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
        .expect("equality");
    let left = code.get(compared - 2).expect("left operand");
    let right = code.get(compared - 1).expect("right operand");
    assert_eq!(
        left.op,
        OpCode::Ldloc,
        "name == literal loads the local\n{listing}"
    );
    assert_eq!(left.operand, slot, "{listing}");
    assert_eq!(
        right.op,
        OpCode::Ldc,
        "name == literal loads the literal\n{listing}"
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
    assert_eq!(
        else_arm.op,
        OpCode::Ldc,
        "else returns a literal\n{listing}"
    );
    assert_eq!(
        compiled.program.constants.get(constant_index(else_arm)),
        Some(&Value::Float(0.0)),
        "else returns 0\n{listing}"
    );
    let then_arm = code
        .iter()
        .find(|insn| insn.ip == branch.ip + 1 + branch.operand.len())
        .expect("then arm");
    assert_eq!(
        then_arm.op,
        OpCode::Ldloc,
        "then returns the named slot, not a folded constant\n{listing}"
    );
    assert_eq!(then_arm.operand, slot, "then returns x\n{listing}");
    assert!(
        compiled.program.constants.contains(&Value::Float(5.0)),
        "initialiser constant\n{listing}"
    );
    eprintln!(
        "TERMINAL_EQ_NAME_THEN imports=[] locals=1 comparison=ceq branch=brfalse->{else_ip} named_return=1 literal_return=1"
    );
}

/// `x` is 5, so `x == 5` takes the then arm and returns `x`.
#[test]
fn strict_terminal_eq_name_then_halts_with_five() {
    let mut guest = bind(compile_fixture());
    assert_eq!(guest.run().expect("fixture run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(5.0)]);
    eprintln!(
        "TERMINAL_EQ_NAME_THEN fixture=strict-terminal-eq-name-then.lua status=Halted result=5"
    );
}

/// The same arms with `local x = 4` take the else literal.
#[test]
fn strict_terminal_eq_name_then_other_initial_value_halts_with_zero() {
    let source = "\
local x = 4
if x == 5 then
  return x
else
  return 0
end
";
    assert_eq!(halt(source), vec![Value::Float(0.0)]);
    eprintln!("TERMINAL_EQ_NAME_THEN initial=4 status=Halted result=0");
}

/// `literal == name` is the other admitted order. `5 == 5` is true, so the
/// then name wins. The comparison still loads the literal first.
#[test]
fn strict_terminal_eq_name_then_literal_on_the_left_halts_with_five() {
    let source = "\
local x = 5
if 5 == x then
  return x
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
        "still one equality\n{listing}"
    );
    assert_eq!(count(&code, OpCode::Clt), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Not), 0, "{listing}");
    let compared = code
        .iter()
        .position(|insn| insn.op == OpCode::Ceq)
        .expect("equality");
    let left = code.get(compared - 2).expect("left operand");
    let right = code.get(compared - 1).expect("right operand");
    assert_eq!(
        left.op,
        OpCode::Ldc,
        "literal == name loads the literal first\n{listing}"
    );
    assert_eq!(
        compiled.program.constants.get(constant_index(left)),
        Some(&Value::Float(5.0)),
        "{listing}"
    );
    assert_eq!(
        right.op,
        OpCode::Ldloc,
        "literal == name loads the local second\n{listing}"
    );
    let mut guest = bind(compiled);
    assert_eq!(guest.run().expect("left-literal run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(5.0)]);
    eprintln!("TERMINAL_EQ_NAME_THEN order=literal==name initial=5 status=Halted result=5");
}

/// This source was `strict_terminal_mixed_arms_refuses_an_equality_predicate`.
/// The eq-name-then seal admits it. `3 == 5` is false, so the else literal
/// wins, and the comparison is `ceq`, not that seal's `clt`.
#[test]
fn strict_terminal_eq_name_then_moved_mixed_arms_equality_halts_with_zero() {
    let source = "\
local x = 3
if x == 5 then
  return x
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
        "equality, not less-than\n{listing}"
    );
    assert_eq!(count(&code, OpCode::Clt), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Cgt), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Not), 0, "{listing}");
    let mut guest = bind(compiled);
    assert_eq!(guest.run().expect("moved mixed-arms run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(0.0)]);
    eprintln!(
        "TERMINAL_EQ_NAME_THEN moved-from=mixed-arms-equality-refusal initial=3 status=Halted result=0"
    );
}

/// This source was `strict_terminal_equality_refuses_a_then_value_that_is_not_a_literal`.
/// The then arm returns the slot, not a folded literal. `1 == 1` takes that arm.
#[test]
fn strict_terminal_eq_name_then_moved_equality_then_name_halts_with_one() {
    let source = "\
local x = 1
if x == 1 then
  return x
else
  return 8
end
";
    let compiled = compile_source(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Ceq), 1, "one equality\n{listing}");
    let slot = code
        .iter()
        .find(|insn| insn.op == OpCode::Stloc)
        .expect("slot store")
        .operand
        .clone();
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
        "then returns the named slot\n{listing}"
    );
    assert_eq!(then_arm.operand, slot, "{listing}");
    let mut guest = bind(compiled);
    assert_eq!(guest.run().expect("moved equality run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(1.0)]);
    eprintln!(
        "TERMINAL_EQ_NAME_THEN moved-from=equality-then-name-refusal initial=1 status=Halted result=1"
    );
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

/// `<=` is the less-or-equal literal seal only when both arms are canonical
/// integers. A named then arm is not that seal, and it is not `==`, so the
/// arm refusal is preserved.
#[test]
fn strict_terminal_eq_name_then_refuses_a_less_or_equal_predicate() {
    let source = "\
local x = 5
if x <= 5 then
  return x
else
  return 0
end
";
    let (start, end) = at(source, "return x");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_eq_name_then_refuses_a_not_equal_predicate() {
    let source = "\
local x = 5
if x ~= 5 then
  return x
else
  return 0
end
";
    let (start, end) = at(source, "return x");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_eq_name_then_refuses_two_literals() {
    let source = "\
local x = 5
if 5 == 0 then
  return x
else
  return 0
end
";
    let (start, end) = at(source, "return x");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_eq_name_then_refuses_two_names() {
    let source = "\
local x = 5
if x == y then
  return x
else
  return 0
end
";
    let (start, end) = at(source, "return x");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

/// A canonical integer then belongs to the equality seal. A float spelling is
/// a literal, but not that seal's then arm, so the ordinary arm refusal is
/// preserved.
#[test]
fn strict_terminal_eq_name_then_refuses_a_literal_then_value() {
    let source = "\
local x = 5
if x == 5 then
  return 1.0
else
  return 0
end
";
    let (start, end) = at(source, "return 1.0");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_eq_name_then_refuses_a_two_statement_arm() {
    let source = "\
local x = 5
if x == 5 then
  local y = 1
  return x
else
  return 0
end
";
    let (start, end) = at(source, "local y = 1");
    assert_plan_refusal(source, start, end, "local declaration in if/else arm");
}

#[test]
fn strict_terminal_eq_name_then_refuses_an_elseif() {
    let source = "\
local x = 5
if x == 5 then
  return x
elseif x == 0 then
  return 0
else
  return 0
end
";
    let start = source.find("if x == 5 then").expect("if");
    let end = start + source[start..].find("end").expect("end") + "end".len();
    assert_plan_refusal(source, start, end, "if with elseif");
}

#[test]
fn strict_terminal_eq_name_then_refuses_a_const_local() {
    let source = "\
const x = 5
if x == 5 then
  return x
else
  return 0
end
";
    let start = source.find("const ").expect("const") + "const ".len();
    assert_eq!(&source[start..start + 1], "x");
    assert_plan_refusal(source, start, start + 1, "const local");
}

#[test]
fn strict_terminal_eq_name_then_refuses_a_float_initialiser() {
    let source = "\
local x = 5.0
if x == 5 then
  return x
else
  return 0
end
";
    let (start, end) = at(source, "return x");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_eq_name_then_refuses_a_statement_after_the_if() {
    let source = "\
local x = 5
if x == 5 then
  return x
else
  return 0
end
local y = 1
";
    let (start, end) = at(source, "return x");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}
