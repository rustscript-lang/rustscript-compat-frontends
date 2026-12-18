//! A terminal return of one numeric chunk local plus another.
//!
//! `local a = 1; local b = 2; return a + b` halts at 3. `local a = 5; local
//! b = 7` halts at 12, and `return b + a` halts at the same value with the
//! loads kept in source order. Equal initialisers still load both slots. The
//! emitter reads both slots and adds; it does not fold the sum.
//!
//! Six runtime halts: the fixture, five plus seven, the reversed operands, the
//! equal initials, and the two sums previously refused by the add, sub and
//! product modules (`5 + 2` and `x + y`). The fixture, the reversed return and
//! the equal initials also pin the bytecode projection.
//!
//! Ten plan-phase refusals. Five listed shapes are not refusals of this seal,
//! so those categories are adapted:
//! - `a - b` stays with the return-sub seal and halts. The refusal is `a - a`,
//!   which that seal declines.
//! - `a * b` stays with the return-product seal and halts. The refusal is
//!   `a * a`, which that seal declines.
//! - `a + 1` in a two- or three-statement chunk stays with the return-add seal
//!   and halts. The refusal keeps the expression `a + 1` after a third local,
//!   which that seal declines.
//! - A numeric bare name stays on the ordinary number-local path and halts.
//!   The refusal is a non-numeric bare name.
//! - A statement after `return` is an Analyze `expected end of file`, not a
//!   plan refusal. The plan-phase trailing category is the frozen empty-then
//!   chunk with a trailing return. This seal declines both pins.
//!
//! The other five refusals are the listed shapes: `a + a`, `a + b + a`, a
//! const local, a float initialiser and a non-numeric local. Spans are derived
//! from each source's own bytes.

use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const FIVE_SEVEN: &str = "local a = 5\nlocal b = 7\nreturn a + b\n";
const REVERSED: &str = "local a = 5\nlocal b = 7\nreturn b + a\n";
const EQUAL: &str = "local a = 4\nlocal b = 4\nreturn a + b\n";
const MOVED_FIVE_TWO: &str = "local a = 5\nlocal b = 2\nreturn a + b\n";
const MOVED_NAMES: &str = "local x = 5\nlocal y = 1\nreturn x + y\n";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-return-two-local-sum.lua")
}

fn strict_options() -> vm::CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn compile(source: &str) -> vm::CompiledProgram {
    vm::compile_source_with_flavor_and_options(source, SourceFlavor::Lua, strict_options())
        .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
}

fn compile_path(path: &Path) -> vm::CompiledProgram {
    vm::compile_source_file_with_options(path, strict_options())
        .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
}

fn write_source(label: &str, source: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "lua52-return-two-local-sum-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write return-two-local-sum source");
    path
}

fn run_cli(path: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(path)
        .output()
        .expect("run public CLI")
}

fn assert_cli_stack(label: &str, path: &Path, stack: &str) {
    let output = run_cli(path);
    let stdout = String::from_utf8(output.stdout).expect("cli stdout");
    let stderr = String::from_utf8(output.stderr).expect("cli stderr");
    assert_eq!(output.status.code(), Some(0), "{label}: {stderr}");
    assert!(stderr.is_empty(), "{label}: {stderr}");
    assert_eq!(stdout, format!("vm halted\nstack: {stack}\n"), "{label}");
}

fn assert_source_stack(label: &str, source: &str, stack: &str) {
    assert_cli_stack(label, &write_source(label, source), stack);
}

struct Insn {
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

/// The add reads the two declared slots in source order and stores the result
/// in a different slot. The folded sum is not a constant. Equal initialisers
/// still produce two loads.
fn assert_sum_is_not_folded(source: &str, left: f64, right: f64, folded: f64) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Add), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Sub), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Mul), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Div), 0, "{listing}");
    assert_eq!(
        count(&code, OpCode::Ldloc),
        3,
        "two operand loads plus the return slot\n{listing}"
    );
    let index = code
        .iter()
        .position(|insn| insn.op == OpCode::Add)
        .expect("add");
    assert!(index >= 2, "{listing}");
    let (left_load, right_load) = (&code[index - 2], &code[index - 1]);
    assert_eq!(left_load.op, OpCode::Ldloc, "{listing}");
    assert_eq!(right_load.op, OpCode::Ldloc, "{listing}");
    assert_ne!(
        slot_byte(left_load),
        slot_byte(right_load),
        "the operands must be distinct slots\n{listing}"
    );
    let stored_slot = code.get(index + 1).expect("store after the add");
    assert_eq!(stored_slot.op, OpCode::Stloc, "{listing}");
    let result = slot_byte(stored_slot);
    assert_ne!(result, slot_byte(left_load), "{listing}");
    assert_ne!(result, slot_byte(right_load), "{listing}");
    let mut stored = Vec::new();
    for window in code.windows(2) {
        if window[0].op == OpCode::Ldc && window[1].op == OpCode::Stloc {
            stored.push((
                slot_byte(&window[1]),
                constant(&compiled.program, &window[0]),
            ));
        }
    }
    assert!(
        stored.contains(&(slot_byte(left_load), Value::Float(left))),
        "left slot was not the declared literal {left}\n{listing}"
    );
    assert!(
        stored.contains(&(slot_byte(right_load), Value::Float(right))),
        "right slot was not the declared literal {right}\n{listing}"
    );
    for insn in code.iter().filter(|insn| insn.op == OpCode::Ldc) {
        assert_ne!(
            constant(&compiled.program, insn),
            Value::Float(folded),
            "the sum was folded into a constant\n{listing}"
        );
    }
}

#[test]
fn public_cli_returns_the_fixture_sum() {
    let source = std::fs::read_to_string(fixture()).expect("fixture");
    assert_cli_stack("sum", &fixture(), "[Float(3.0)]");
    assert_sum_is_not_folded(&source, 1.0, 2.0, 3.0);
    let compiled = compile_path(&fixture());
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Add), 1);
}

#[test]
fn public_cli_returns_five_plus_seven() {
    assert_source_stack("five-seven", FIVE_SEVEN, "[Float(12.0)]");
    assert_sum_is_not_folded(FIVE_SEVEN, 5.0, 7.0, 12.0);
}

#[test]
fn public_cli_returns_the_operands_in_source_order() {
    assert_source_stack("reversed", REVERSED, "[Float(12.0)]");
    assert_sum_is_not_folded(REVERSED, 7.0, 5.0, 12.0);
}

#[test]
fn equal_initialisers_still_load_both_slots() {
    assert_source_stack("equal", EQUAL, "[Float(8.0)]");
    assert_sum_is_not_folded(EQUAL, 4.0, 4.0, 8.0);
}

/// Moved from the return-sub and return-product modules. Those seals no longer
/// own this chunk; this one halts at 7.
#[test]
fn five_plus_two_halts_at_seven() {
    assert_source_stack("five-two", MOVED_FIVE_TWO, "[Float(7.0)]");
    assert_sum_is_not_folded(MOVED_FIVE_TWO, 5.0, 2.0, 7.0);
}

/// Moved from the return-add module. That seal requires a literal operand.
#[test]
fn differently_named_locals_halt_at_six() {
    assert_source_stack("names", MOVED_NAMES, "[Float(6.0)]");
    assert_sum_is_not_folded(MOVED_NAMES, 5.0, 1.0, 6.0);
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
    assert_eq!(
        source.matches(needle).count(),
        1,
        "needle must occur once: {needle:?} in {source:?}"
    );
    let start = source.find(needle).expect("needle");
    (start, start + needle.len())
}

fn refuse_expr(source: &str, needle: &str, shape: &str) {
    let (start, end) = at(source, needle);
    assert_plan_refusal(source, start, end, "UnsupportedExpression", shape);
}

#[test]
fn same_local_sum_keeps_the_non_call_refusal() {
    let source = "local a = 1\nlocal b = 2\nreturn a + a\n";
    refuse_expr(source, "a + a", "non-call return value");
}

/// `a - b` belongs to the return-sub seal. A same-local difference with an
/// unused second local is not that seal, not this one, and not the self-diff
/// seal: that seal requires one local and two statements.
#[test]
fn same_local_difference_keeps_the_non_call_refusal() {
    let source = "local a = 1\nlocal b = 2\nreturn a - a\n";
    refuse_expr(source, "a - a", "non-call return value");
}

#[test]
fn distinct_local_difference_stays_with_the_return_sub_seal() {
    assert_source_stack(
        "sub-kept",
        "local a = 5\nlocal b = 2\nreturn a - b\n",
        "[Float(3.0)]",
    );
}

/// `a * b` belongs to the return-product seal. A two-statement `return x * x`
/// belongs to the self-product seal. This refusal keeps two locals, which that
/// seal declines, and a same-local product, which the return-product seal
/// declines.
#[test]
fn same_local_product_keeps_the_non_call_refusal() {
    let source = "local a = 1\nlocal b = 2\nreturn a * a\n";
    refuse_expr(source, "a * a", "non-call return value");
}

#[test]
fn distinct_local_product_stays_with_the_return_product_seal() {
    assert_source_stack(
        "product-kept",
        "local a = 5\nlocal b = 2\nreturn a * b\n",
        "[Float(10.0)]",
    );
}

/// `return a + 1` with at most one other local belongs to the return-add seal.
/// A third local makes that seal decline, so the ordinary planner still
/// refuses the add.
#[test]
fn literal_operand_after_a_third_local_keeps_the_non_call_refusal() {
    let source = "local a = 1\nlocal b = 2\nlocal c = 3\nreturn a + 1\n";
    refuse_expr(source, "a + 1", "non-call return value");
}

#[test]
fn local_plus_literal_stays_with_the_return_add_seal() {
    assert_source_stack(
        "add-kept",
        "local a = 1\nlocal b = 2\nreturn a + 1\n",
        "[Float(2.0)]",
    );
}

#[test]
fn three_operand_chain_keeps_the_non_call_refusal() {
    let source = "local a = 1\nlocal b = 2\nreturn a + b + a\n";
    refuse_expr(source, "a + b + a", "non-call return value");
}

/// Observed before this seal: a const operand is refused at the const name,
/// not at the sum.
#[test]
fn const_local_keeps_the_const_declaration_refusal() {
    let source = "const a = 1\nlocal b = 2\nreturn a + b\n";
    let (decl, _) = at(source, "const a");
    let name = decl + "const ".len();
    assert_plan_refusal(
        source,
        name,
        name + 1,
        "UnsupportedStatement",
        "const local",
    );
}

#[test]
fn float_initialiser_keeps_the_non_call_refusal() {
    let source = "local a = 1.0\nlocal b = 2\nreturn a + b\n";
    refuse_expr(source, "a + b", "non-call return value");
}

#[test]
fn non_numeric_local_keeps_the_non_call_refusal() {
    let source = "local a = \"x\"\nlocal b = 2\nreturn a + b\n";
    refuse_expr(source, "a + b", "non-call return value");
}

/// A numeric bare name stays on the ordinary path. A string name is not an
/// admitted return value, and the name, not the declaration, is the refusal.
#[test]
fn non_numeric_bare_name_keeps_the_non_call_refusal() {
    let source = "local a = \"x\"\nlocal b = 2\nreturn a\n";
    let (ret, _) = at(source, "return a");
    let name = ret + "return ".len();
    assert_plan_refusal(
        source,
        name,
        name + 1,
        "UnsupportedExpression",
        "non-call return value",
    );
}

#[test]
fn numeric_bare_name_return_still_halts() {
    assert_source_stack(
        "bare-name",
        "local a = 1\nlocal b = 2\nreturn a\n",
        "[Float(1.0)]",
    );
}

/// A statement after `return` never reaches Plan. The frozen pins are a
/// statement after an empty `if`, and this seal declines both.
#[test]
fn trailing_statement_after_an_empty_if_keeps_the_ordinary_refusal() {
    let less_or_equal = "local n = 2\nif n <= 3 then end\nreturn n\n";
    let (start, end) = at(less_or_equal, "n <= 3");
    assert_plan_refusal(
        less_or_equal,
        start,
        end,
        "UnsupportedExpression",
        "if condition does not support the <= operator",
    );
    let equal = "local n = 2\nif n == 3 then end\nreturn n\n";
    let (start, end) = at(equal, "n == 3");
    assert_plan_refusal(
        equal,
        start,
        end,
        "UnsupportedExpression",
        "if condition compares against a non-nil value",
    );
}
