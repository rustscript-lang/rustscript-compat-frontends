//! The sealed terminal less-than whose arms return the two numeric locals.
//!
//! The admitted chunk is `local a = 1`, `local b = 2` and `if a < b then
//! return a else return b end`. The projection is one less-than comparison in
//! source order, one conditional branch, and two arm loads of the named slots.
//! The fixture halts at `[Float(1.0)]`. The same arms with `local a = 2` and
//! `local b = 1` halt at `[Float(1.0)]`, because the else arm returns `b`.
//! `local a = 3` and `local b = 7` halt at `[Float(3.0)]`.
//!
//! A near-miss keeps the original strict plan refusal. This module does not
//! admit those chunks, and it does not change the ordinary if-arm refusal.
//! The arm check runs before the condition is planned, so an equality the
//! named-arms seal declines, here a float operand, an undeclared name, a float
//! initialiser and a statement after the if all still report `return in
//! if/else arm`. An arm
//! returning a literal, or one arm returning a binding and the other a
//! canonical integer, belongs to the two-name less-than mixed-arms seal. A
//! named-arm inequality belongs to the two-name inequality seal. Canonical
//! integer arms stay with the less-than seal, so the
//! two-literal-arm refusal here uses float literals that seal declines.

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
        .join("tests/fixtures/luajit/strict-terminal-local-arms.lua")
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

/// One less-than comparison in source order, one conditional branch, and two
/// arm loads of the named slots.
///
/// `a < b` lowers as one `clt` of the two locals, left then right. The if
/// lowers as one `brfalse` and the join `br` that existing if codegen always
/// emits. The then arm loads `a`; the else arm loads `b`. Neither arm folds
/// the initialiser into a constant. Both join before the chunk `ret`. No host
/// import is projected, and no third local is allocated.
#[test]
fn strict_terminal_local_arms_projects_one_comparison_one_branch_and_two_slot_reads() {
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
    assert_eq!(count(&code, OpCode::Clt), 1, "one less-than\n{listing}");
    assert_eq!(count(&code, OpCode::Ceq), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Cgt), 0, "{listing}");
    assert_eq!(
        count(&code, OpCode::Not),
        0,
        "less-than is not a negated compare\n{listing}"
    );
    assert_eq!(count(&code, OpCode::Brfalse), 1, "one branch\n{listing}");
    assert_eq!(count(&code, OpCode::Br), 1, "the if join\n{listing}");
    assert_eq!(count(&code, OpCode::Ret), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Call), 0, "{listing}");
    assert_eq!(count(&code, OpCode::CallValue), 0, "{listing}");

    let stores = code
        .iter()
        .filter(|insn| insn.op == OpCode::Stloc)
        .map(|insn| insn.operand.clone())
        .collect::<Vec<_>>();
    assert!(stores.len() >= 2, "two initialiser stores\n{listing}");
    let first = &stores[0];
    let second = &stores[1];
    assert_ne!(
        first, second,
        "the two locals are distinct slots\n{listing}"
    );
    assert!(
        stores
            .iter()
            .all(|operand| operand == first || operand == second),
        "every store is one of the two local slots\n{listing}"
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
        "a < b loads the left local\n{listing}"
    );
    assert_eq!(left.operand, *first, "left is the first local\n{listing}");
    assert_eq!(
        right.op,
        OpCode::Ldloc,
        "a < b loads the right local\n{listing}"
    );
    assert_eq!(
        right.operand, *second,
        "right is the second local\n{listing}"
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
        "else returns the named slot, not a folded constant\n{listing}"
    );
    assert_eq!(else_arm.operand, *second, "else returns b\n{listing}");
    let then_arm = code
        .iter()
        .find(|insn| insn.ip == branch.ip + 1 + branch.operand.len())
        .expect("then arm");
    assert_eq!(
        then_arm.op,
        OpCode::Ldloc,
        "then returns the named slot, not a folded constant\n{listing}"
    );
    assert_eq!(then_arm.operand, *first, "then returns a\n{listing}");
    assert!(
        compiled.program.constants.contains(&Value::Float(1.0)),
        "first initialiser constant\n{listing}"
    );
    assert!(
        compiled.program.constants.contains(&Value::Float(2.0)),
        "second initialiser constant\n{listing}"
    );
    eprintln!(
        "TERMINAL_LOCAL_ARMS imports=[] locals=2 comparison=clt branch=brfalse->{else_ip} slot_reads=2"
    );
}

/// `a` is 1 and `b` is 2, so the then arm returns `a`.
#[test]
fn strict_terminal_local_arms_halts_with_one() {
    let mut guest = bind(compile_fixture());
    assert_eq!(guest.run().expect("fixture run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(1.0)]);
    eprintln!("TERMINAL_LOCAL_ARMS fixture=strict-terminal-local-arms.lua status=Halted result=1");
}

/// The same arms with the values reversed take the else return of `b`.
#[test]
fn strict_terminal_local_arms_reversed_values_halt_with_one() {
    let source = "\
local a = 2
local b = 1
if a < b then
  return a
else
  return b
end
";
    assert_eq!(halt(source), vec![Value::Float(1.0)]);
    eprintln!("TERMINAL_LOCAL_ARMS initial=2,1 status=Halted result=1");
}

/// A wider gap still returns the then local, not a folded comparison.
#[test]
fn strict_terminal_local_arms_larger_gap_halts_with_three() {
    let source = "\
local a = 3
local b = 7
if a < b then
  return a
else
  return b
end
";
    assert_eq!(halt(source), vec![Value::Float(3.0)]);
    eprintln!("TERMINAL_LOCAL_ARMS initial=3,7 status=Halted result=3");
}

/// The predicate may put the later binding on the left. With `a` 1 and `b` 2,
/// `b < a` is false, so the else arm returns `b`.
#[test]
fn strict_terminal_local_arms_reads_the_operands_in_source_order() {
    let source = "\
local a = 1
local b = 2
if b < a then
  return a
else
  return b
end
";
    assert_eq!(halt(source), vec![Value::Float(2.0)]);
    eprintln!("TERMINAL_LOCAL_ARMS reversed_operands status=Halted result=2");
}

/// Either binding may be returned from either arm. The then arm returns `b`.
#[test]
fn strict_terminal_local_arms_either_binding_may_return_from_either_arm() {
    let source = "\
local a = 3
local b = 7
if a < b then
  return b
else
  return a
end
";
    assert_eq!(halt(source), vec![Value::Float(7.0)]);
    eprintln!("TERMINAL_LOCAL_ARMS crossed_arms status=Halted result=7");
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

/// The exact two-local `==` with named arms belongs to the two-name equality
/// named-arms seal. This near-miss uses a float operand that seal declines.
#[test]
fn strict_terminal_local_arms_refuses_an_equality_predicate() {
    let source = "\
local a = 1
local b = 2
if a == 1.0 then
  return a
else
  return b
end
";
    let (start, end) = at(source, "return a");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

// `if a ~= b then return a else return b end` is admitted by the two-name
// inequality seal. The refusal pin moved to
// `strict_terminal_two_name_inequality_halts_with_one` as a runtime halt.

/// Both arms are literals. Canonical integer arms are the less-than seal's
/// chunk, so this near-miss uses float literals that seal declines. The arm
/// check still fires on the then return.
#[test]
fn strict_terminal_local_arms_refuses_two_literal_arms() {
    let source = "\
local a = 1
local b = 2
if a < b then
  return 1.0
else
  return 0.0
end
";
    let (start, end) = at(source, "return 1.0");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

// `if a < b then return 1 else return b end` is admitted by the two-name
// less-than mixed-arms seal. The refusal pin moved to
// `strict_terminal_two_name_lt_mixed_else_returns_the_second_binding`.

#[test]
fn strict_terminal_local_arms_refuses_an_arm_returning_an_undeclared_name() {
    let source = "\
local a = 1
local b = 2
if a < b then
  return c
else
  return b
end
";
    let (start, end) = at(source, "return c");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_local_arms_refuses_a_two_statement_arm() {
    let source = "\
local a = 1
local b = 2
if a < b then
  local c = 1
  return a
else
  return b
end
";
    let (start, end) = at(source, "local c = 1");
    assert_plan_refusal(source, start, end, "local declaration in if/else arm");
}

#[test]
fn strict_terminal_local_arms_refuses_an_if_with_an_elseif() {
    let source = "\
local a = 1
local b = 2
if a < b then
  return a
elseif a < b then
  return b
else
  return b
end
";
    let start = source.find("if a < b then").expect("if");
    let end = start + source[start..].find("end").expect("end") + "end".len();
    assert_plan_refusal(source, start, end, "if with elseif");
}

#[test]
fn strict_terminal_local_arms_refuses_a_const_local() {
    let source = "\
const a = 1
local b = 2
if a < b then
  return a
else
  return b
end
";
    let start = source.find("const ").expect("const") + "const ".len();
    assert_eq!(&source[start..start + 1], "a");
    assert_plan_refusal(source, start, start + 1, "const local");
}

#[test]
fn strict_terminal_local_arms_refuses_a_float_initialiser() {
    let source = "\
local a = 1.0
local b = 2
if a < b then
  return a
else
  return b
end
";
    let (start, end) = at(source, "return a");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}

#[test]
fn strict_terminal_local_arms_refuses_a_statement_after_the_if() {
    let source = "\
local a = 1
local b = 2
if a < b then
  return a
else
  return b
end
local c = 3
";
    let (start, end) = at(source, "return a");
    assert_plan_refusal(source, start, end, "return in if/else arm");
}
