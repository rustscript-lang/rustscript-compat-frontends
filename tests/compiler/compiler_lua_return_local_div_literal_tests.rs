//! A terminal return of one numeric chunk local divided by a canonical integer.
//!
//! `local x = 5; return x / 2` halts at 2.5. `local x = 10; return x / 2`
//! halts at 5. `local x = 5; return 2 / x` halts at 0.4 with the literal
//! loaded on the left. Division is not commutative: the two source orders are
//! separate pins. `local y = 1; return 1 / y` stays 1. The emitter reads the
//! local slot and the literal in source order and divides into a fresh return
//! slot; it does not fold the quotient.
//!
//! `local x = 0; return 0 / x` is 0/0. The same `Div` prints `[Float(NaN)]`
//! for two zero locals, so this module pins that stack. It is not 0.0.
//!
//! A zero literal divisor is a canonical integer, so this seal owns it:
//! `local x = 2` / `return x / 0` prints `[Float(inf)]` through float
//! division. Two literals with no local, `return 2 / 0`, stay refused as
//! `non-call return value` over bytes 19..24.
//!
//! Six runtime halts of this seal, plus the two-local quotient that stays
//! with the return-product seal. Both source orders pin the bytecode
//! projection. The identity case pins the projection too, so a fold to the
//! initialiser cannot hide behind the unchanged value.
//!
//! Ten plan-phase refusal categories in eleven tests. Four listed shapes belong
//! to a sibling seal, so those refusals are near misses that sibling declines.
//! Each of those categories is also split: the unadapted source is a sibling
//! halt, and the refusal keeps the offending expression as the pinned span.
//! - `return a / b` of two locals stays with the return-product seal, which
//!   requires exactly two declarations. The refusal adds a third local.
//! - `return x + 2` stays with the return-add seal, which admits at most one
//!   other local. The refusal adds two further locals.
//! - `return x - 2` stays with the local-minus-literal seal, which requires
//!   exactly two statements. The refusal adds two further locals.
//! - `return x * 2` stays with the local-times-literal seal, which requires
//!   exactly two statements. The refusal adds a second local.
//!
//! The other six are not adapted: the two-literal category (`return 2 / 3` and
//! `return 2 / 0`, one test each), a float literal operand, `return 2 / x / 3`,
//! a const local, a float initialiser and a non-numeric local. Spans are derived
//! from the fixture bytes.
//!
//! The frozen empty-then chunks are declined here and stay with the ordinary
//! planner.

use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const TEN_OVER_TWO: &str = "local x = 10\nreturn x / 2\n";
const LITERAL_ON_LEFT: &str = "local x = 5\nreturn 2 / x\n";
const ZERO_OVER_LOCAL: &str = "local x = 0\nreturn 0 / x\n";
const ONE_OVER_ONE: &str = "local y = 1\nreturn 1 / y\n";
const TWO_OVER_ZERO_LITERAL: &str = "local x = 2\nreturn x / 0\n";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-return-local-div-literal.lua")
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
        "lua52-return-local-div-literal-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write return-local-div-literal source");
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

/// The quotient reads the declared slot and the literal in source order and
/// stores the result in a different slot. The folded quotient is not a constant
/// when it differs from both operands.
fn assert_quotient_is_not_folded(
    source: &str,
    initialiser: f64,
    literal: f64,
    folded: Option<f64>,
    literal_on_left: bool,
) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Div), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Mul), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Add), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Sub), 0, "{listing}");
    let index = code
        .iter()
        .position(|insn| insn.op == OpCode::Div)
        .expect("div");
    assert!(index >= 2, "{listing}");
    let (left, right) = (&code[index - 2], &code[index - 1]);
    let (literal_load, local_load) = if literal_on_left {
        (left, right)
    } else {
        (right, left)
    };
    assert_eq!(literal_load.op, OpCode::Ldc, "{listing}");
    assert_eq!(local_load.op, OpCode::Ldloc, "{listing}");
    assert_eq!(
        constant(&compiled.program, literal_load),
        Value::Float(literal),
        "{listing}"
    );
    let stored = code.get(index + 1).expect("store after the quotient");
    assert_eq!(stored.op, OpCode::Stloc, "{listing}");
    let result = slot_byte(stored);
    let local_slot = slot_byte(local_load);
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
    if let Some(folded) = folded {
        for insn in code.iter().filter(|insn| insn.op == OpCode::Ldc) {
            assert_ne!(
                constant(&compiled.program, insn),
                Value::Float(folded),
                "the quotient was folded into a constant\n{listing}"
            );
        }
    }
}

#[test]
fn public_cli_returns_local_divided_by_literal() {
    let source = std::fs::read_to_string(fixture()).expect("fixture");
    assert_cli_stack("div-right", &fixture(), "[Float(2.5)]");
    assert_quotient_is_not_folded(&source, 5.0, 2.0, Some(2.5), false);
    let compiled = compile_path(&fixture());
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Div), 1);
}

#[test]
fn ten_divided_by_two_halts_at_five() {
    assert_source_stack("ten", TEN_OVER_TWO, "[Float(5.0)]");
    assert_quotient_is_not_folded(TEN_OVER_TWO, 10.0, 2.0, Some(5.0), false);
}

#[test]
fn public_cli_returns_literal_divided_by_local() {
    assert_source_stack("div-left", LITERAL_ON_LEFT, "[Float(0.4)]");
    assert_quotient_is_not_folded(LITERAL_ON_LEFT, 5.0, 2.0, Some(0.4), true);
}

/// 0/0 through this `Div`: the same opcode prints `Float(NaN)` for two zero
/// locals, not a folded 0.0.
#[test]
fn zero_divided_by_zero_local_prints_nan() {
    assert_source_stack("zero-over-local", ZERO_OVER_LOCAL, "[Float(NaN)]");
    assert_quotient_is_not_folded(ZERO_OVER_LOCAL, 0.0, 0.0, None, true);
}

#[test]
fn local_divided_by_zero_literal_prints_inf() {
    assert_source_stack("local-over-zero", TWO_OVER_ZERO_LITERAL, "[Float(inf)]");
    assert_quotient_is_not_folded(TWO_OVER_ZERO_LITERAL, 2.0, 0.0, None, false);
}

#[test]
fn one_divided_by_one_stays_one() {
    assert_source_stack("one", ONE_OVER_ONE, "[Float(1.0)]");
    assert_quotient_is_not_folded(ONE_OVER_ONE, 1.0, 1.0, None, true);
}

/// `local a = 6; local b = 3; return a / b` is the return-product seal. This
/// module requires one local and a literal, so it does not own the chunk.
#[test]
fn two_local_quotient_stays_with_the_return_product_seal() {
    assert_source_stack(
        "product-kept",
        "local a = 6\nlocal b = 3\nreturn a / b\n",
        "[Float(2.0)]",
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
            .contains(&format!(r#"{kind} {{ shape: "{shape}" }}"#)),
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

/// The return-product seal requires exactly two declarations. A third local
/// makes four statements, so that seal declines and the ordinary planner still
/// refuses `a / b`.
#[test]
fn two_local_quotient_after_a_third_local_keeps_the_non_call_refusal() {
    let source = "local a = 6\nlocal b = 3\nlocal c = 1\nreturn a / b\n";
    refuse_expr(source, "a / b", "non-call return value");
}

/// `return x + 2` with at most one other local belongs to the return-add seal.
/// Two further locals make four statements, which that seal declines.
#[test]
fn sum_after_two_further_locals_keeps_the_non_call_refusal() {
    let source = "local x = 5\nlocal y = 2\nlocal z = 3\nreturn x + 2\n";
    refuse_expr(source, "x + 2", "non-call return value");
}

#[test]
fn local_plus_literal_stays_with_the_return_add_seal() {
    assert_source_stack("add-kept", "local x = 5\nreturn x + 2\n", "[Float(7.0)]");
}

/// `return x - 2` in a two-statement chunk belongs to the local-minus-literal
/// seal. Two further locals make four statements, which that seal declines.
#[test]
fn difference_after_two_further_locals_keeps_the_non_call_refusal() {
    let source = "local x = 5\nlocal y = 2\nlocal z = 3\nreturn x - 2\n";
    refuse_expr(source, "x - 2", "non-call return value");
}

#[test]
fn local_minus_literal_stays_with_the_minus_literal_seal() {
    assert_source_stack("minus-kept", "local x = 5\nreturn x - 2\n", "[Float(3.0)]");
}

/// `return x * 2` in a two-statement chunk belongs to the local-times-literal
/// seal. A second local makes three statements, which that seal declines.
#[test]
fn local_times_literal_after_a_second_local_keeps_the_non_call_refusal() {
    let source = "local x = 5\nlocal y = 1\nreturn x * 2\n";
    refuse_expr(source, "x * 2", "non-call return value");
}

#[test]
fn local_times_literal_stays_with_the_times_literal_seal() {
    assert_source_stack("times-kept", "local x = 5\nreturn x * 2\n", "[Float(10.0)]");
}

#[test]
fn two_literals_keep_the_non_call_refusal() {
    let source = "local x = 5\nreturn 2 / 3\n";
    refuse_expr(source, "2 / 3", "non-call return value");
}

#[test]
fn two_literal_zero_divisor_keeps_the_non_call_refusal() {
    let source = "local x = 5\nreturn 2 / 0\n";
    refuse_expr(source, "2 / 0", "non-call return value");
}

#[test]
fn float_literal_operand_keeps_the_non_call_refusal() {
    let source = "local x = 5\nreturn x / 2.5\n";
    refuse_expr(source, "x / 2.5", "non-call return value");
}

#[test]
fn three_operand_chain_keeps_the_non_call_refusal() {
    let source = "local x = 5\nreturn 2 / x / 3\n";
    refuse_expr(source, "2 / x / 3", "non-call return value");
}

/// Observed before this seal: a const operand is refused at the const name,
/// not at the quotient.
#[test]
fn const_local_keeps_the_const_declaration_refusal() {
    let source = "const x = 5\nreturn x / 2\n";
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
    let source = "local x = 5.0\nreturn x / 2\n";
    refuse_expr(source, "x / 2", "non-call return value");
}

#[test]
fn non_numeric_local_keeps_the_non_call_refusal() {
    let source = "local x = \"a\"\nreturn x / 2\n";
    refuse_expr(source, "x / 2", "non-call return value");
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
