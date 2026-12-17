//! The sealed two-name numeric local at the production strict file entry.
//!
//! The admitted chunk is `local a, b = 1, 2`, `local total = a + b` and
//! `return total`. The projection is two literal lets, one add of those
//! slots, one sum let and one scalar return. The fixture halts at
//! `[Float(3.0)]`.
//!
//! A near-miss keeps the original strict plan refusal. This module does not
//! admit those chunks, and it does not change the ordinary width refusal.

use std::path::{Path, PathBuf};

use pd_vm_compat_frontends::{
    LuaCollection, install_lua_runtime, register_lua_hosts, strict_lua_compile_options,
};
use vm::{
    CompileSourceFileOptions, HostFunctionRegistry, OpCode, SourceError, SourceFlavor,
    SourcePathError, Value, Vm, VmStatus,
};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/luajit/strict-two-name-local.lua")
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

fn count(code: &[Insn], op: OpCode) -> usize {
    code.iter().filter(|insn| insn.op == op).count()
}

fn slot_byte(insn: &Insn) -> u8 {
    assert_eq!(insn.operand.len(), 1, "slot operand");
    insn.operand[0]
}

fn constant(program: &vm::Program, insn: &Insn) -> Value {
    let index =
        u32::from_le_bytes(insn.operand.as_slice().try_into().expect("ldc operand")) as usize;
    program
        .constants
        .get(index)
        .cloned()
        .unwrap_or_else(|| panic!("missing constant {index}"))
}

/// Two literal lets, one add of those slots, one sum let and one scalar return.
///
/// The two decimal initialisers stay two constants. The add reads the two
/// stored slots; it does not fold the literals. The sum is a third slot, and
/// the chunk result loads that slot. No host import is projected.
#[test]
fn strict_two_name_local_projects_two_literal_lets_one_add_and_a_scalar_return() {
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
    assert_eq!(compiled.locals, 3, "two operands and the sum\n{listing}");
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Add), 1, "one add\n{listing}");
    assert_eq!(count(&code, OpCode::Ret), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Call), 0, "{listing}");
    assert_eq!(count(&code, OpCode::CallValue), 0, "{listing}");

    let stores: Vec<_> = code
        .iter()
        .filter(|insn| insn.op == OpCode::Stloc)
        .collect();
    let loads: Vec<_> = code
        .iter()
        .filter(|insn| insn.op == OpCode::Ldloc)
        .collect();
    let literals: Vec<_> = code.iter().filter(|insn| insn.op == OpCode::Ldc).collect();
    assert!(
        stores.len() >= 3,
        "two literal lets and the sum let\n{listing}"
    );
    assert!(
        loads.len() >= 3,
        "two add operands and the return\n{listing}"
    );
    assert!(literals.len() >= 2, "the two literals\n{listing}");
    let left = slot_byte(stores[0]);
    let right = slot_byte(stores[1]);
    let total = slot_byte(stores[2]);
    assert_ne!(left, right, "{listing}");
    assert_ne!(left, total, "{listing}");
    assert_ne!(right, total, "{listing}");
    assert_eq!(
        constant(&compiled.program, literals[0]),
        Value::Float(1.0),
        "{listing}"
    );
    assert_eq!(
        constant(&compiled.program, literals[1]),
        Value::Float(2.0),
        "{listing}"
    );
    assert!(
        literals[0].ip < stores[0].ip && stores[0].ip < literals[1].ip,
        "the first literal is stored before the second\n{listing}"
    );
    assert!(
        literals[1].ip < stores[1].ip && stores[1].ip < loads[0].ip,
        "both literals are stored before the add\n{listing}"
    );
    let add = code
        .iter()
        .find(|insn| insn.op == OpCode::Add)
        .expect("add");
    assert_eq!(
        slot_byte(loads[0]),
        left,
        "add reads the first slot\n{listing}"
    );
    assert_eq!(
        slot_byte(loads[1]),
        right,
        "add reads the second slot\n{listing}"
    );
    assert!(
        loads[0].ip < loads[1].ip && loads[1].ip < add.ip && add.ip < stores[2].ip,
        "the add of the two slots is stored in the third\n{listing}"
    );
    let ret = code
        .iter()
        .find(|insn| insn.op == OpCode::Ret)
        .expect("ret");
    let returned = loads
        .iter()
        .rev()
        .find(|insn| slot_byte(insn) == total && insn.ip > stores[2].ip)
        .expect("the return loads the sum");
    assert!(
        stores[2].ip < returned.ip && returned.ip < ret.ip,
        "the scalar return follows the sum let\n{listing}"
    );
    for store in stores.iter().skip(3) {
        let cleared = literals.iter().find(|insn| {
            insn.ip < store.ip
                && code[code.iter().position(|item| item.ip == insn.ip).unwrap() + 1].ip == store.ip
        });
        let cleared = cleared.expect("a constant precedes each later store");
        assert_eq!(
            constant(&compiled.program, cleared),
            Value::Null,
            "later stores only clear a dead slot\n{listing}"
        );
    }
    eprintln!("TWO_NAME_LOCAL imports=[] locals=3 lets=2+1 add=1 return=1");
}

/// `1 + 2` is 3, returned through the sum local.
#[test]
fn strict_two_name_local_halts_with_three() {
    let mut guest = bind(compile_fixture());
    assert_eq!(guest.run().expect("fixture run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(3.0)]);
    eprintln!("TWO_NAME_LOCAL fixture=strict-two-name-local.lua status=Halted result=3");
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

#[test]
fn strict_two_name_local_refuses_one_name() {
    let source = "\
local a = 1
local total = a + b
return total
";
    let (start, end) = at(source, "b");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedExpression",
        "number operand is a global name",
    );
}

#[test]
fn strict_two_name_local_refuses_three_names() {
    let source = "\
local a, b, c = 1, 2, 3
local total = a + b
return total
";
    let (start, end) = at(source, "local a, b, c = 1, 2, 3");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "local declaration width",
    );
}

#[test]
fn strict_two_name_local_refuses_a_float_initialiser() {
    let source = "\
local a, b = 1.0, 2
local total = a + b
return total
";
    let (start, end) = at(source, "local a, b = 1.0, 2");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "local declaration width",
    );
}

#[test]
fn strict_two_name_local_refuses_a_hexadecimal_initialiser() {
    let source = "\
local a, b = 0x1, 2
local total = a + b
return total
";
    let (start, end) = at(source, "local a, b = 0x1, 2");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "local declaration width",
    );
}

#[test]
fn strict_two_name_local_refuses_a_non_literal_initialiser() {
    let source = "\
local a, b = 1, x
local total = a + b
return total
";
    let (start, end) = at(source, "local a, b = 1, x");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "local declaration width",
    );
}

#[test]
fn strict_two_name_local_refuses_the_other_add_order() {
    let source = "\
local a, b = 1, 2
local total = b + a
return total
";
    let (start, end) = at(source, "local a, b = 1, 2");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "local declaration width",
    );
}

#[test]
fn strict_two_name_local_refuses_a_return_of_a() {
    let source = "\
local a, b = 1, 2
local total = a + b
return a
";
    let (start, end) = at(source, "local a, b = 1, 2");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "local declaration width",
    );
}

#[test]
fn strict_two_name_local_refuses_a_reassignment_of_a() {
    let source = "\
local a, b = 1, 2
a = 3
local total = a + b
return total
";
    let (start, end) = at(source, "local a, b = 1, 2");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "local declaration width",
    );
}

#[test]
fn strict_two_name_local_refuses_a_const_declaration() {
    let source = "\
const a, b = 1, 2
local total = a + b
return total
";
    let (start, end) = at(source, "const a, b = 1, 2");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "local declaration width",
    );
}

#[test]
fn strict_two_name_local_refuses_an_extra_statement() {
    let source = "\
local a, b = 1, 2
local total = a + b
local extra = 0
return total
";
    let (start, end) = at(source, "local a, b = 1, 2");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "local declaration width",
    );
}
