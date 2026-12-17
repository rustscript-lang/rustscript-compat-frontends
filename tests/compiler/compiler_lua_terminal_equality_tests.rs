//! The sealed terminal equality if/else at the production strict file entry.
//!
//! The admitted chunk is `local x = 1` and `if x == 1 then return 7 else
//! return 8 end`. The projection is one equality comparison, one conditional
//! branch, two scalar arm values and one local slot. The fixture halts at
//! `[Float(7.0)]`. The same arms with `local x = 2` halt at `[Float(8.0)]`.
//! `if 1 == x` is the other admitted operand order and also halts at 7.
//!
//! A near-miss keeps the original strict plan refusal. This module does not
//! admit those chunks, and it does not change the ordinary if-arm refusal.
//! The arm check runs before the condition is planned, so a not-equal, a
//! comparison with another name, a non-literal then value, a float
//! initialiser, a statement after the if and a return outside the if all
//! still report `return in if/else arm`. Canonical `name < integer` with
//! literal arms belongs to the later local-literal seal. This module's
//! less-than pin uses a non-canonical compared literal, which that seal
//! declines, and still reports `return in if/else arm`.

use std::path::{Path, PathBuf};

use pd_vm_compat_frontends::{
    LuaCollection, install_lua_runtime, register_lua_hosts, strict_lua_compile_options,
};
use vm::{
    CompileSourceFileOptions, HostFunctionRegistry, OpCode, SourceError, SourceFlavor,
    SourcePathError, Value, Vm, VmStatus,
};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/luajit/strict-terminal-equality.lua")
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

/// One equality comparison, one conditional branch, two scalar returns and
/// one slot.
///
/// `x == 1` lowers as one `ceq` of the local and the literal. The if lowers
/// as one `brfalse` and the join `br` that existing if codegen always emits.
/// The then arm loads 7; the else arm loads 8. Both join before the chunk
/// `ret`. Codegen then drops that same slot; those stores are not a second
/// local. No host import is projected.
#[test]
fn strict_terminal_equality_projects_one_comparison_one_branch_and_two_scalar_returns() {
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
    assert_eq!(count(&code, OpCode::Cgt), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Clt), 0, "{listing}");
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
        Some(&Value::Float(1.0)),
        "compared with 1\n{listing}"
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
    assert_eq!(else_arm.op, OpCode::Ldc, "else returns a scalar\n{listing}");
    assert_eq!(
        compiled.program.constants.get(constant_index(else_arm)),
        Some(&Value::Float(8.0)),
        "else returns 8\n{listing}"
    );
    let then_arm = code
        .iter()
        .find(|insn| insn.ip == branch.ip + 1 + branch.operand.len())
        .expect("then arm");
    assert_eq!(then_arm.op, OpCode::Ldc, "then returns a scalar\n{listing}");
    assert_eq!(
        compiled.program.constants.get(constant_index(then_arm)),
        Some(&Value::Float(7.0)),
        "then returns 7\n{listing}"
    );
    assert!(
        compiled.program.constants.contains(&Value::Float(1.0)),
        "initialiser constant\n{listing}"
    );
    eprintln!(
        "TERMINAL_EQUALITY imports=[] locals=1 comparison=ceq branch=brfalse->{else_ip} returns=2"
    );
}

/// `x` is 1, so the then arm returns 7.
#[test]
fn strict_terminal_equality_halts_with_seven() {
    let mut guest = bind(compile_fixture());
    assert_eq!(guest.run().expect("fixture run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(7.0)]);
    eprintln!("TERMINAL_EQUALITY fixture=strict-terminal-equality.lua status=Halted result=7");
}

/// The same arms with a different initial value take the else return.
#[test]
fn strict_terminal_equality_other_initial_value_halts_with_eight() {
    let source = "\
local x = 2
if x == 1 then
  return 7
else
  return 8
end
";
    assert_eq!(halt(source), vec![Value::Float(8.0)]);
    eprintln!("TERMINAL_EQUALITY initial=2 status=Halted result=8");
}

/// The else arm may return the same local instead of a literal.
#[test]
fn strict_terminal_equality_else_local_halts_with_the_local() {
    let source = "\
local x = 2
if x == 1 then
  return 7
else
  return x
end
";
    assert_eq!(halt(source), vec![Value::Float(2.0)]);
    eprintln!("TERMINAL_EQUALITY else=local status=Halted result=2");
}

/// `literal == name` is the other admitted order. It is not a refusal.
#[test]
fn strict_terminal_equality_literal_on_the_left_halts_with_seven() {
    let source = "\
local x = 1
if 1 == x then
  return 7
else
  return 8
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
        Some(&Value::Float(1.0)),
        "{listing}"
    );
    assert_eq!(
        right.op,
        OpCode::Ldloc,
        "literal == name loads the local second\n{listing}"
    );
    let mut guest = bind(compiled);
    assert_eq!(guest.run().expect("left-literal run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(7.0)]);
    eprintln!("TERMINAL_EQUALITY order=literal==name status=Halted result=7");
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

/// Canonical `name < integer` with literal arms belongs to the later
/// local-literal seal. A less-than that seal declines, here a non-canonical
/// compared literal, falls through to the arm refusal.
#[test]
fn strict_terminal_equality_refuses_a_less_than_condition() {
    let source = "\
local x = 1
if x < 1.0 then
  return 7
else
  return 8
end
";
    let (start, end) = at(source, "return 7");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_equality_refuses_a_not_equal_condition() {
    let source = "\
local x = 1
if x ~= 1 then
  return 7
else
  return 8
end
";
    let (start, end) = at(source, "return 7");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_equality_refuses_a_comparison_against_another_name() {
    let source = "\
local x = 1
if x == y then
  return 7
else
  return 8
end
";
    let (start, end) = at(source, "return 7");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_equality_refuses_a_then_value_that_is_not_a_literal() {
    let source = "\
local x = 1
if x == 1 then
  return x
else
  return 8
end
";
    let (start, end) = at(source, "return x");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_equality_refuses_a_then_arm_with_two_statements() {
    let source = "\
local x = 1
if x == 1 then
  local y = 1
  return 7
else
  return 8
end
";
    let (start, end) = at(source, "local y = 1");
    assert_plan_refusal(source, start, end, "local declaration in if/else arm");
}

#[test]
fn strict_terminal_equality_refuses_an_if_with_an_elseif() {
    let source = "\
local x = 1
if x == 1 then
  return 7
elseif x == 2 then
  return 8
else
  return 9
end
";
    let start = source.find("if x == 1 then").expect("if");
    let end = start + source[start..].find("end").expect("end") + "end".len();
    assert_plan_refusal(source, start, end, "if with elseif");
}

#[test]
fn strict_terminal_equality_refuses_a_const_local() {
    let source = "\
const x = 1
if x == 1 then
  return 7
else
  return 8
end
";
    let start = source.find("const ").expect("const") + "const ".len();
    assert_eq!(&source[start..start + 1], "x");
    assert_plan_refusal(source, start, start + 1, "const local");
}

#[test]
fn strict_terminal_equality_refuses_a_float_initialiser() {
    let source = "\
local x = 1.0
if x == 1 then
  return 7
else
  return 8
end
";
    let (start, end) = at(source, "return 7");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_equality_refuses_a_statement_after_the_if() {
    let source = "\
local x = 1
if x == 1 then
  return 7
else
  return 8
end
local y = 1
";
    let (start, end) = at(source, "return 7");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_equality_refuses_a_following_return_outside_the_if() {
    let source = "\
local x = 1
if x == 1 then
  return 7
else
  return 8
end
return x
";
    let (start, end) = at(source, "return 7");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}
