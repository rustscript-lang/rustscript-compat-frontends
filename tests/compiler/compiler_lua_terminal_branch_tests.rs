//! The sealed terminal if/else at the production strict file entry.
//!
//! The admitted chunk is `local n = 3` and `if n <= 0 then return 0 else
//! return n end`. The projection is one comparison, one conditional branch,
//! two scalar arm values and one local slot. The fixture halts at
//! `[Float(3.0)]`.
//!
//! A near-miss keeps the original strict plan refusal. This module does not
//! admit those chunks, and it does not change the ordinary if-arm refusal.

use std::path::{Path, PathBuf};

use pd_vm_compat_frontends::{
    LuaCollection, install_lua_runtime, register_lua_hosts, strict_lua_compile_options,
};
use vm::{
    CompileSourceFileOptions, HostFunctionRegistry, OpCode, SourceError, SourceFlavor,
    SourcePathError, Value, Vm, VmStatus,
};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/luajit/strict-terminal-branch.lua")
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

/// One comparison, one conditional branch, two scalar returns and one slot.
///
/// `n <= 0` lowers as one `cgt` plus `not`. The if lowers as one `brfalse`
/// and the join `br` that existing if codegen always emits. The then arm
/// loads the literal 0; the else arm loads the local. Both join before the
/// chunk `ret`. Codegen then drops that same slot; those stores are not a
/// second local. No host import is projected.
#[test]
fn strict_terminal_branch_projects_one_comparison_one_branch_and_two_scalar_returns() {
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
    assert_eq!(count(&code, OpCode::Cgt), 1, "one comparison\n{listing}");
    assert_eq!(count(&code, OpCode::Clt), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Ceq), 0, "{listing}");
    assert_eq!(
        count(&code, OpCode::Not),
        1,
        "<= lowers as not cgt\n{listing}"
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
        OpCode::Ldloc,
        "else returns the local\n{listing}"
    );
    assert_eq!(else_arm.operand, slot, "{listing}");
    let then_arm = code
        .iter()
        .find(|insn| insn.ip == branch.ip + 1 + branch.operand.len())
        .expect("then arm");
    assert_eq!(then_arm.op, OpCode::Ldc, "then returns a scalar\n{listing}");
    let then_index =
        u32::from_le_bytes(then_arm.operand.as_slice().try_into().expect("ldc operand")) as usize;
    assert_eq!(
        compiled.program.constants.get(then_index),
        Some(&Value::Float(0.0)),
        "then returns 0\n{listing}"
    );
    assert!(
        compiled.program.constants.contains(&Value::Float(3.0)),
        "initialiser constant\n{listing}"
    );
    eprintln!(
        "TERMINAL_BRANCH imports=[] locals=1 comparison=cgt branch=brfalse->{else_ip} returns=2"
    );
}

/// `n` is 3, so the else arm returns the local.
#[test]
fn strict_terminal_branch_halts_with_three() {
    let mut guest = bind(compile_fixture());
    assert_eq!(guest.run().expect("fixture run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(3.0)]);
    eprintln!("TERMINAL_BRANCH fixture=strict-terminal-branch.lua status=Halted result=3");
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

#[test]
fn strict_terminal_branch_refuses_a_one_statement_chunk() {
    let source = "\
if n <= 0 then
  return 0
else
  return n
end
";
    let (start, end) = at(source, "return 0");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_branch_refuses_a_const_local() {
    let source = "\
const n = 3
if n <= 0 then
  return 0
else
  return n
end
";
    let start = source.find("const ").expect("const") + "const ".len();
    assert_eq!(&source[start..start + 1], "n");
    assert_plan_refusal(source, start, start + 1, "const local");
}

#[test]
fn strict_terminal_branch_refuses_a_float_local_initialiser() {
    let source = "\
local n = 3.0
if n <= 0 then
  return 0
else
  return n
end
";
    let (start, end) = at(source, "return 0");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_branch_refuses_a_less_than_zero_condition() {
    let source = "\
local n = 3
if n < 0 then
  return 0
else
  return n
end
";
    let (start, end) = at(source, "return 0");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_branch_refuses_a_then_value_that_is_not_zero() {
    let source = "\
local n = 3
if n <= 0 then
  return 1
else
  return n
end
";
    let (start, end) = at(source, "return 1");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_branch_refuses_an_else_value_that_is_not_the_local() {
    let source = "\
local n = 3
if n <= 0 then
  return 0
else
  return 3
end
";
    let (start, end) = at(source, "return 0");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_branch_refuses_a_then_branch_with_two_statements() {
    let source = "\
local n = 3
if n <= 0 then
  local x = 1
  return 0
else
  return n
end
";
    let (start, end) = at(source, "local x = 1");
    assert_plan_refusal(source, start, end, "local declaration in if/else arm");
}

#[test]
fn strict_terminal_branch_refuses_an_if_with_an_elseif() {
    let source = "\
local n = 3
if n <= 0 then
  return 0
elseif n <= 1 then
  return 1
else
  return n
end
";
    let start = source.find("if n <= 0 then").expect("if");
    let end = start + source[start..].find("end").expect("end") + "end".len();
    assert_plan_refusal(source, start, end, "if with elseif");
}

#[test]
fn strict_terminal_branch_refuses_a_statement_after_the_if() {
    let source = "\
local n = 3
if n <= 0 then
  return 0
else
  return n
end
local x = 1
";
    let (start, end) = at(source, "return 0");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_branch_refuses_a_following_return_outside_the_if() {
    let source = "\
local n = 3
if n <= 0 then
  return 0
else
  return n
end
return n
";
    let (start, end) = at(source, "return 0");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}
