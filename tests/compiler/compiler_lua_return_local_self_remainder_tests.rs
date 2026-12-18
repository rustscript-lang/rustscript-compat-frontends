//! A terminal return of one numeric chunk local modulo itself.
//!
//! `local x = 5; return x % x` halts at 0. `local x = 0` is 0%0 and halts at
//! NaN, printed `[Float(NaN)]`, not at 0. `local x = 2` halts at 0. `local x
//! = 1` halts at 0. Both operand positions are the same binding. The emitter
//! loads that slot twice, applies modulo of the first load by the second into
//! a fresh return slot, and does not fold. The fixture pins the bytecode
//! projection: two `Ldloc` of the same slot, one `Mod`, a distinct return
//! slot, and no folded 0.
//!
//! Four runtime halts: the fixture, zero, two, and one. Nonzero values all
//! give 0, so each of those three pins that the folded 0 is not a constant.
//! Zero pins that neither 0 nor NaN is the folded remainder: the declaration
//! is the only 0, and the NaN comes from `Mod`.
//!
//! Ten plan-phase refusals. Six listed shapes have an owner for the unadapted
//! source. Five of those owners are sibling seals, and the three-statement
//! `return a % b` belongs to the two-local modulo seal. Each of those
//! categories is also split: the unadapted source stays with its owner, and
//! the refusal keeps the offending expression as the pinned span. The
//! two-local refusal adds a third local, which no seal owns, so that category
//! stays an ordinary refusal rather than a near miss.
//! - `return x % 2` stays with the local-mod-literal seal, which requires one
//!   `%` of one name and one canonical integer in a two-statement chunk, and
//!   halts at 1. The refusal adds a second local.
//! - `return a % b` of two distinct locals in a three-statement chunk belongs
//!   to the two-local modulo seal and halts at 1. This seal requires one
//!   local. The refusal adds a third local, which neither seal owns, so it
//!   stays an ordinary refusal.
//! - `return x + x` stays with the self-sum seal, which requires one `+` of
//!   one name with itself, and halts at 10. The refusal adds a second local.
//! - `return x - x` stays with the self-diff seal, which requires one `-` of
//!   one name with itself, and halts at 0. The refusal adds a second local.
//! - `return x * x` stays with the self-product seal, which requires one `*`
//!   of one name with itself, and halts at 25. The refusal adds a second local.
//! - `return x / x` stays with the self-quotient seal, which requires one `/`
//!   of one name with itself, and halts at 1. The refusal adds a second local.
//!
//! The other four are not adapted: `return x % x % x`, `return 5 % 5`, a const
//! local and a float initialiser. No sibling owns those: the remainder seals
//! require one `%` of two names of one binding, or of one name and a canonical
//! integer, and a three-operand chain is neither. A non-numeric local is not
//! a fifth unadapted category; the ten above already cover the list. Spans are
//! derived from each source's own bytes.
//!
//! The frozen empty-then chunks are declined in a separate structural test
//! and stay with the ordinary planner. That test is not an eleventh refusal
//! category. No sibling test pinned the two-statement `return x % x` as a
//! refusal, so none of those pins moved.
//!
use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const ZERO: &str = "local x = 0\nreturn x % x\n";
const TWO: &str = "local x = 2\nreturn x % x\n";
const ONE: &str = "local x = 1\nreturn x % x\n";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-return-local-self-remainder.lua")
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
        "lua52-return-local-self-remainder-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write return-local-self-remainder source");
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

/// The remainder loads the declared slot twice and stores the result in a
/// different slot. The first load is the dividend and the second is the
/// divisor. The folded remainder is not a constant when it differs from the
/// initialiser. A NaN constant is never this shape: 0%0 must come from `Mod`.
fn assert_self_remainder_is_not_folded(source: &str, initialiser: f64, folded: Option<f64>) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Mod), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Add), 0, "{listing}");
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
        .position(|insn| insn.op == OpCode::Mod)
        .expect("mod");
    assert!(index >= 2, "{listing}");
    let (left_load, right_load) = (&code[index - 2], &code[index - 1]);
    assert_eq!(left_load.op, OpCode::Ldloc, "{listing}");
    assert_eq!(right_load.op, OpCode::Ldloc, "{listing}");
    assert_eq!(
        slot_byte(left_load),
        slot_byte(right_load),
        "both loads must be the same slot\n{listing}"
    );
    let stored = code.get(index + 1).expect("store after the remainder");
    assert_eq!(stored.op, OpCode::Stloc, "{listing}");
    let result = slot_byte(stored);
    let local_slot = slot_byte(left_load);
    assert_ne!(
        result, local_slot,
        "the remainder must use a fresh slot\n{listing}"
    );
    assert!(
        code[index + 2..]
            .iter()
            .any(|insn| insn.op == OpCode::Ldloc && slot_byte(insn) == result),
        "the return must load the remainder slot\n{listing}"
    );
    let mut declared = Vec::new();
    for window in code.windows(2) {
        if window[0].op == OpCode::Ldc && window[1].op == OpCode::Stloc {
            declared.push((
                slot_byte(&window[1]),
                constant(&compiled.program, &window[0]),
            ));
        }
    }
    assert!(
        declared.contains(&(local_slot, Value::Float(initialiser))),
        "local slot was not the declared literal {initialiser}\n{listing}"
    );
    for insn in code.iter().filter(|insn| insn.op == OpCode::Ldc) {
        let value = constant(&compiled.program, insn);
        if let Some(folded) = folded {
            assert_ne!(
                value,
                Value::Float(folded),
                "the remainder was folded into a constant\n{listing}"
            );
        }
        if let Value::Float(bits) = value {
            assert!(
                !bits.is_nan(),
                "the remainder was folded into NaN\n{listing}"
            );
        }
    }
}

#[test]
fn public_cli_returns_the_fixture_remainder() {
    let source = std::fs::read_to_string(fixture()).expect("fixture");
    assert_cli_stack("self-remainder", &fixture(), "[Float(0.0)]");
    assert_self_remainder_is_not_folded(&source, 5.0, Some(0.0));
    let compiled = compile_path(&fixture());
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Mod), 1);
}

#[test]
fn public_cli_returns_zero_modulo_zero_as_nan() {
    assert_source_stack("zero", ZERO, "[Float(NaN)]");
    assert_self_remainder_is_not_folded(ZERO, 0.0, None);
}

#[test]
fn public_cli_returns_two_modulo_two() {
    assert_source_stack("two", TWO, "[Float(0.0)]");
    assert_self_remainder_is_not_folded(TWO, 2.0, Some(0.0));
}

#[test]
fn public_cli_returns_one_modulo_one() {
    assert_source_stack("one", ONE, "[Float(0.0)]");
    assert_self_remainder_is_not_folded(ONE, 1.0, Some(0.0));
}

/// `return x % 2` in a two-statement chunk belongs to the local-mod-literal
/// seal. A second local makes three statements, which that seal declines.
#[test]
fn literal_divisor_after_a_second_local_keeps_the_non_call_refusal() {
    let source = "local x = 5\nlocal y = 1\nreturn x % 2\n";
    refuse_expr(source, "x % 2", "non-call return value");
}

#[test]
fn local_mod_literal_stays_with_the_local_mod_literal_seal() {
    assert_source_stack("mod-kept", "local x = 5\nreturn x % 2\n", "[Float(1.0)]");
}

/// `return a % b` of two distinct locals in three statements belongs to the
/// two-local modulo seal. A third local keeps that remainder an ordinary
/// refusal: no seal owns four statements of this shape.
#[test]
fn two_local_remainder_after_a_third_local_keeps_the_non_call_refusal() {
    let source = "local a = 7\nlocal b = 3\nlocal c = 1\nreturn a % b\n";
    refuse_expr(source, "a % b", "non-call return value");
}

/// A two-statement `return x + x` belongs to the self-sum seal. A second
/// local makes three statements, which that seal declines.
#[test]
fn same_local_sum_after_a_second_local_keeps_the_non_call_refusal() {
    let source = "local x = 5\nlocal y = 1\nreturn x + x\n";
    refuse_expr(source, "x + x", "non-call return value");
}

#[test]
fn same_local_sum_stays_with_the_self_sum_seal() {
    assert_source_stack(
        "self-sum-kept",
        "local x = 5\nreturn x + x\n",
        "[Float(10.0)]",
    );
}

/// A two-statement `return x - x` belongs to the self-diff seal. A second
/// local makes three statements, which that seal declines.
#[test]
fn same_local_difference_after_a_second_local_keeps_the_non_call_refusal() {
    let source = "local x = 5\nlocal y = 1\nreturn x - x\n";
    refuse_expr(source, "x - x", "non-call return value");
}

#[test]
fn same_local_difference_stays_with_the_self_diff_seal() {
    assert_source_stack(
        "self-diff-kept",
        "local x = 5\nreturn x - x\n",
        "[Float(0.0)]",
    );
}

/// A two-statement `return x * x` belongs to the self-product seal and halts
/// at 25. A second local makes three statements, which that seal declines.
#[test]
fn same_local_product_after_a_second_local_keeps_the_non_call_refusal() {
    let source = "local x = 5\nlocal y = 1\nreturn x * x\n";
    refuse_expr(source, "x * x", "non-call return value");
}

#[test]
fn same_local_product_stays_with_the_self_product_seal() {
    assert_source_stack(
        "self-product-kept",
        "local x = 5\nreturn x * x\n",
        "[Float(25.0)]",
    );
}

/// A two-statement `return x / x` belongs to the self-quotient seal and halts
/// at 1. A second local makes three statements, which that seal declines.
#[test]
fn same_local_quotient_after_a_second_local_keeps_the_non_call_refusal() {
    let source = "local x = 5\nlocal y = 1\nreturn x / x\n";
    refuse_expr(source, "x / x", "non-call return value");
}

#[test]
fn same_local_quotient_stays_with_the_self_quotient_seal() {
    assert_source_stack(
        "self-quotient-kept",
        "local x = 5\nreturn x / x\n",
        "[Float(1.0)]",
    );
}

#[test]
fn three_operand_chain_keeps_the_non_call_refusal() {
    let source = "local x = 5\nreturn x % x % x\n";
    refuse_expr(source, "x % x % x", "non-call return value");
}

#[test]
fn two_literals_keep_the_non_call_refusal() {
    let source = "local x = 5\nreturn 5 % 5\n";
    refuse_expr(source, "5 % 5", "non-call return value");
}

/// Observed on the sibling seals: a const local is refused at the const name,
/// not at the remainder.
#[test]
fn const_local_keeps_the_const_declaration_refusal() {
    let source = "const x = 5\nreturn x % x\n";
    let (decl, _) = at(source, "const x");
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
    let source = "local x = 1.5\nreturn x % x\n";
    refuse_expr(source, "x % x", "non-call return value");
}

/// A statement after an empty `if` is a frozen pin. This seal declines both.
/// This is not one of the ten refusal categories.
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
