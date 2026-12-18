//! A terminal return of one numeric chunk local divided by itself.
//!
//! `local x = 5; return x / x` halts at 1. `local x = 0` is 0/0 and halts at
//! NaN, printed `[Float(NaN)]`, not at 1. `local x = 2` halts at 1. `local x
//! = 1` stays 1. Both operand positions are the same binding. The emitter
//! loads that slot twice, divides the first load by the second into a fresh
//! return slot, and does not fold. The fixture pins the bytecode: two `Ldloc`
//! of the same slot, one `Div`, a distinct return slot, and no folded 1.
//!
//! Four runtime halts: the fixture, zero, two, and one. The fixture and the
//! two-over-two case pin that the folded 1 is not a constant. Zero pins that
//! neither 1 nor NaN is a constant: the NaN comes from `Div`. One cannot
//! reject a constant 1: the quotient equals the initialiser, so the two loads
//! and the `Div` are the pin.
//!
//! Ten plan-phase refusals. Five listed shapes belong to a sibling seal, so
//! those refusals are near misses that sibling declines. Each of those
//! categories is also split: the unadapted source is a sibling halt, and the
//! refusal keeps the offending expression as the pinned span.
//! - `return x / 2` stays with the local-div-literal seal, which requires one
//!   `/` of one name and one canonical integer in a two-statement chunk. The
//!   refusal adds a second local. The unadapted source halts at 2.5.
//! - `return a / b` stays with the return-product seal, which requires exactly
//!   two distinct locals and three statements. The refusal adds a third local.
//!   `local a = 6` / `local b = 3` / `return a / b` stays at 2.
//! - `return x + x` stays with the self-sum seal, which requires one `+` of
//!   one name with itself. The refusal adds a second local. The unadapted
//!   source halts at 10.
//! - `return x - x` stays with the self-diff seal, which requires one `-` of
//!   one name with itself. The refusal adds a second local. The unadapted
//!   source halts at 0.
//! - `return x * x` stays with the self-product seal, which requires one `*`
//!   of one name with itself, and halts at 25. The refusal adds a second local.
//!
//! The other five are not adapted: `return x / x / x`, `return 5 / 5`, a const
//! local, a float initialiser and a non-numeric local. No sibling owns those:
//! the product seals require one operator of two names or a name and a
//! canonical integer, and a three-operand chain is neither. Spans are derived
//! from each source's own bytes.
//!
//! The frozen empty-then chunks are declined here and stay with the ordinary
//! planner. Self-diff, self-product, self-sum and the return-product tests do
//! not pin the two-statement `return x / x` as a refusal, so none of those
//! pins moved.
//!
use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const ZERO: &str = "local x = 0\nreturn x / x\n";
const TWO: &str = "local x = 2\nreturn x / x\n";
const ONE: &str = "local x = 1\nreturn x / x\n";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-return-local-self-quotient.lua")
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
        "lua52-return-local-self-quotient-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write return-local-self-quotient source");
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

/// The quotient loads the declared slot twice and stores the result in a
/// different slot. The first load is the dividend and the second is the
/// divisor. The folded quotient is not a constant when it differs from the
/// initialiser. A NaN constant is never this shape: 0/0 must come from `Div`.
fn assert_self_quotient_is_not_folded(source: &str, initialiser: f64, folded: Option<f64>) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Div), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Add), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Sub), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Mul), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Mod), 0, "{listing}");
    assert_eq!(
        count(&code, OpCode::Ldloc),
        3,
        "two operand loads plus the return slot\n{listing}"
    );
    let index = code
        .iter()
        .position(|insn| insn.op == OpCode::Div)
        .expect("div");
    assert!(index >= 2, "{listing}");
    let (left_load, right_load) = (&code[index - 2], &code[index - 1]);
    assert_eq!(left_load.op, OpCode::Ldloc, "{listing}");
    assert_eq!(right_load.op, OpCode::Ldloc, "{listing}");
    assert_eq!(
        slot_byte(left_load),
        slot_byte(right_load),
        "both loads must be the same slot\n{listing}"
    );
    let stored = code.get(index + 1).expect("store after the quotient");
    assert_eq!(stored.op, OpCode::Stloc, "{listing}");
    let result = slot_byte(stored);
    let local_slot = slot_byte(left_load);
    assert_ne!(
        result, local_slot,
        "the quotient must use a fresh slot\n{listing}"
    );
    assert!(
        code[index + 2..]
            .iter()
            .any(|insn| insn.op == OpCode::Ldloc && slot_byte(insn) == result),
        "the return must load the quotient slot\n{listing}"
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
                "the quotient was folded into a constant\n{listing}"
            );
        }
        if let Value::Float(bits) = value {
            assert!(
                !bits.is_nan(),
                "the quotient was folded into NaN\n{listing}"
            );
        }
    }
}

#[test]
fn public_cli_returns_the_fixture_quotient() {
    let source = std::fs::read_to_string(fixture()).expect("fixture");
    assert_cli_stack("self-quotient", &fixture(), "[Float(1.0)]");
    assert_self_quotient_is_not_folded(&source, 5.0, Some(1.0));
    let compiled = compile_path(&fixture());
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Div), 1);
}

#[test]
fn public_cli_returns_zero_over_zero_as_nan() {
    assert_source_stack("zero", ZERO, "[Float(NaN)]");
    assert_self_quotient_is_not_folded(ZERO, 0.0, Some(1.0));
}

#[test]
fn public_cli_returns_two_over_two() {
    assert_source_stack("two", TWO, "[Float(1.0)]");
    assert_self_quotient_is_not_folded(TWO, 2.0, Some(1.0));
}

#[test]
fn public_cli_returns_one_over_one() {
    assert_source_stack("one", ONE, "[Float(1.0)]");
    assert_self_quotient_is_not_folded(ONE, 1.0, None);
}

/// `return x / 2` in a two-statement chunk belongs to the local-div-literal
/// seal. A second local makes three statements, which that seal declines.
#[test]
fn literal_divisor_after_a_second_local_keeps_the_non_call_refusal() {
    let source = "local x = 5\nlocal y = 1\nreturn x / 2\n";
    refuse_expr(source, "x / 2", "non-call return value");
}

#[test]
fn local_div_literal_stays_with_the_local_div_literal_seal() {
    assert_source_stack("div-kept", "local x = 5\nreturn x / 2\n", "[Float(2.5)]");
}

/// `return a / b` of two distinct locals belongs to the return-product seal.
/// A third local makes four statements, which that seal declines.
#[test]
fn two_local_quotient_after_a_third_local_keeps_the_non_call_refusal() {
    let source = "local a = 6\nlocal b = 3\nlocal c = 1\nreturn a / b\n";
    refuse_expr(source, "a / b", "non-call return value");
}

#[test]
fn two_distinct_locals_stay_with_the_return_product_seal() {
    assert_source_stack(
        "return-product-kept",
        "local a = 6\nlocal b = 3\nreturn a / b\n",
        "[Float(2.0)]",
    );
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

#[test]
fn three_operand_chain_keeps_the_non_call_refusal() {
    let source = "local x = 5\nreturn x / x / x\n";
    refuse_expr(source, "x / x / x", "non-call return value");
}

#[test]
fn two_literals_keep_the_non_call_refusal() {
    let source = "local x = 5\nreturn 5 / 5\n";
    refuse_expr(source, "5 / 5", "non-call return value");
}

/// Observed on the sibling seals: a const local is refused at the const name,
/// not at the quotient.
#[test]
fn const_local_keeps_the_const_declaration_refusal() {
    let source = "const x = 5\nreturn x / x\n";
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
    let source = "local x = 1.5\nreturn x / x\n";
    refuse_expr(source, "x / x", "non-call return value");
}

#[test]
fn non_numeric_local_keeps_the_non_call_refusal() {
    let source = "local x = \"a\"\nreturn x / x\n";
    refuse_expr(source, "x / x", "non-call return value");
}

/// A statement after an empty `if` is a frozen pin. This seal declines both.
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
