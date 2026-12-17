//! The sealed two-local numeric swap at the production strict file entry.
//!
//! The admitted chunk is two one-name decimal locals, one exchange of those
//! bindings, and a terminal return of the first local. The projection reads
//! both slots before either store. The fixture halts at `[Float(2.0)]`.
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
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/luajit/strict-swap.lua")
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

/// Both declared slots are copied out before either is written back.
///
/// The two decimal initialisers stay two constants. After those stores, each
/// declared slot is loaded and stored into a distinct held slot, and both of
/// those loads precede either write-back. The compiler then stores Null into
/// a declared slot whose live range has ended; that clear is not a write-back.
/// A left-to-right `a = b; b = a` would store the first slot from the second
/// before the first slot had been copied out, and the halt value alone cannot
/// show that collapse.
fn assert_exchange(compiled: &vm::CompiledProgram, first: f64, second: f64) {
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
    assert_eq!(
        compiled.locals, 4,
        "two declared slots and two read temporaries\n{listing}"
    );
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Ret), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Call), 0, "{listing}");
    assert_eq!(count(&code, OpCode::CallValue), 0, "{listing}");

    let literals: Vec<_> = code.iter().filter(|insn| insn.op == OpCode::Ldc).collect();
    let stores: Vec<_> = code
        .iter()
        .filter(|insn| insn.op == OpCode::Stloc)
        .collect();
    assert!(literals.len() >= 2, "the two literals\n{listing}");
    assert!(stores.len() >= 2, "the two literal lets\n{listing}");
    assert_eq!(
        constant(&compiled.program, literals[0]),
        Value::Float(first),
        "{listing}"
    );
    assert_eq!(
        constant(&compiled.program, literals[1]),
        Value::Float(second),
        "{listing}"
    );
    assert!(
        literals[0].ip < stores[0].ip && stores[0].ip < literals[1].ip,
        "the first literal is stored before the second\n{listing}"
    );
    assert!(
        literals[1].ip < stores[1].ip,
        "the second literal is stored before the exchange\n{listing}"
    );
    let left = slot_byte(stores[0]);
    let right = slot_byte(stores[1]);
    assert_ne!(left, right, "{listing}");

    let mut copies = Vec::new();
    for pair in code.windows(2) {
        if pair[0].op == OpCode::Ldloc
            && pair[0].ip > stores[1].ip
            && (slot_byte(&pair[0]) == left || slot_byte(&pair[0]) == right)
            && pair[1].op == OpCode::Stloc
            && slot_byte(&pair[1]) != left
            && slot_byte(&pair[1]) != right
        {
            copies.push((slot_byte(&pair[0]), slot_byte(&pair[1]), pair[0].ip));
        }
    }
    assert_eq!(
        copies.len(),
        2,
        "each declared slot is copied into a held slot\n{listing}"
    );
    assert_ne!(
        copies[0].0, copies[1].0,
        "both declared slots are copied\n{listing}"
    );
    assert_ne!(
        copies[0].1, copies[1].1,
        "the held slots are distinct\n{listing}"
    );
    let held = |declared: u8| {
        copies
            .iter()
            .find(|copy| copy.0 == declared)
            .expect("copy")
            .1
    };

    let mut write_backs = Vec::new();
    for pair in code.windows(2) {
        if pair[1].op != OpCode::Stloc || pair[0].op != OpCode::Ldloc || pair[1].ip <= stores[1].ip
        {
            continue;
        }
        let stored = slot_byte(&pair[1]);
        let loaded = slot_byte(&pair[0]);
        if (stored == left || stored == right) && (loaded == held(left) || loaded == held(right)) {
            write_backs.push((stored, loaded, pair[0].ip, pair[1].ip));
        }
    }
    assert_eq!(
        write_backs.len(),
        2,
        "both declared slots are written back from a held slot\n{listing}"
    );
    assert!(
        copies[0].2 < copies[1].2 && copies[1].2 < write_backs[0].2,
        "both slots are read before either exchange store\n{listing}"
    );
    assert_ne!(
        write_backs[0].0, write_backs[1].0,
        "the two stores are the two declared slots\n{listing}"
    );
    for (stored, loaded, _, _) in &write_backs {
        let expected = if *stored == left {
            held(right)
        } else {
            held(left)
        };
        assert_eq!(
            *loaded, expected,
            "each write-back loads the other slot's held copy\n{listing}"
        );
    }
    let ret = code
        .iter()
        .find(|insn| insn.op == OpCode::Ret)
        .expect("ret");
    let returned = code
        .iter()
        .rev()
        .find(|insn| {
            insn.op == OpCode::Ldloc && slot_byte(insn) == left && insn.ip > write_backs[1].3
        })
        .expect("the return loads the first declared slot");
    assert!(
        write_backs[1].3 < returned.ip && returned.ip < ret.ip,
        "the scalar return follows both stores\n{listing}"
    );
}

/// Two literal lets, two reads into temporaries, two write-backs, one return.
#[test]
fn strict_swap_reads_both_slots_before_either_store() {
    let compiled = compile_fixture();
    assert_exchange(&compiled, 1.0, 2.0);
    eprintln!("LOCAL_SWAP imports=[] locals=4 reads=2 stores-after-reads=2 return=1");
}

/// `a` starts at 1 and receives `b`, so the returned first local is 2.
#[test]
fn strict_swap_halts_with_two() {
    let mut guest = bind(compile_fixture());
    assert_eq!(guest.run().expect("fixture run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(2.0)]);
    eprintln!("LOCAL_SWAP fixture=strict-swap.lua status=Halted result=2");
}

/// The other target order, with the initial values flipped so the result is
/// not the identity assignment `a, b = a, b`.
#[test]
fn strict_swap_other_target_order_halts_with_one() {
    let source = "\
local a = 2
local b = 1
b, a = a, b
return a
";
    let compiled = compile_source(source);
    assert_exchange(&compiled, 2.0, 1.0);
    let mut guest = bind(compiled);
    assert_eq!(guest.run().expect("other-order run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(1.0)]);
    eprintln!("LOCAL_SWAP other-order status=Halted result=1");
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
fn strict_swap_refuses_one_target() {
    let source = "\
local a = 1
local b = 2
a = b
return a
";
    let (start, end) = at(source, "a = b");
    let start = start + "a = ".len();
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedExpression",
        "number local assignment value must be a decimal number literal, not a number local",
    );
}

#[test]
fn strict_swap_refuses_three_targets() {
    let source = "\
local a = 1
local b = 2
a, b, c = b, a, 1
return a
";
    let (start, end) = at(source, "a, b, c = b, a, 1");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "assignment width",
    );
}

#[test]
fn strict_swap_refuses_targets_that_are_not_the_two_locals() {
    let source = "\
local a = 1
local b = 2
a, c = b, a
return a
";
    let (start, end) = at(source, "a, c = b, a");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "assignment width",
    );
}

#[test]
fn strict_swap_refuses_the_unswapped_order() {
    let source = "\
local a = 1
local b = 2
a, b = a, b
return a
";
    let (start, end) = at(source, "a, b = a, b");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "assignment width",
    );
}

#[test]
fn strict_swap_refuses_a_literal_value() {
    let source = "\
local a = 1
local b = 2
a, b = b, 1
return a
";
    let (start, end) = at(source, "a, b = b, 1");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "assignment width",
    );
}

#[test]
fn strict_swap_refuses_a_third_name_value() {
    let source = "\
local a = 1
local b = 2
a, b = b, c
return a
";
    let (start, end) = at(source, "a, b = b, c");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "assignment width",
    );
}

#[test]
fn strict_swap_refuses_a_const_declaration() {
    // Assigning the const is a resolver error, so the plan-phase pin is the
    // declaration the ordinary planner refuses before any later statement.
    let source = "\
const a = 1
local b = 2
return a
";
    let (start, end) = at(source, "a");
    assert_plan_refusal(source, start, end, "UnsupportedStatement", "const local");
}

#[test]
fn strict_swap_refuses_a_reassignment_of_a_third_local() {
    let source = "\
local a = 1
local b = 2
local c = 3
c = 4
a, b = b, a
return a
";
    let (start, end) = at(source, "a, b = b, a");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "assignment width",
    );
}

#[test]
fn strict_swap_refuses_an_extra_statement() {
    let source = "\
local a = 1
local b = 2
local extra = 0
a, b = b, a
return a
";
    let (start, end) = at(source, "a, b = b, a");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "assignment width",
    );
}

#[test]
fn strict_swap_refuses_a_terminal_return_of_b() {
    let source = "\
local a = 1
local b = 2
a, b = b, a
return b
";
    let (start, end) = at(source, "a, b = b, a");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedStatement",
        "assignment width",
    );
}
