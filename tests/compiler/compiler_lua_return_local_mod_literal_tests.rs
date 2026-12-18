//! A terminal return of one numeric chunk local modulo a canonical integer.
//!
//! `local x = 5; return x % 2` halts at 1. `local x = 7; return x % 3` halts
//! at 1. `local x = 5; return 2 % x` halts at 2 with the literal loaded on the
//! left. `return 6 % x` halts at 1, and `return 0 % x` halts at 0. Modulo is
//! not commutative: the two source orders are separate pins. The emitter reads
//! the local slot and the literal in source order and stores Core `Mod` into a
//! fresh return slot; it does not fold the remainder. The admitted operands
//! are non-negative, so Core `Mod` agrees with Lua floor modulo.
//!
//! A literal zero divisor is a canonical integer, so this seal owns it. It is
//! not an ordinary refusal. `local x = 0; return x % 0` and `local x = 5;
//! return x % 0` both halt at `Float(NaN)`. Core float `Mod` does not trap.
//!
//! Five runtime halts of the non-zero cases, plus those two zero-divisor
//! stacks. Both source orders pin the bytecode projection. `return 6 % x` also
//! pins the projection, so a fold to 1 cannot hide behind a value that is
//! neither operand.
//!
//! Ten plan-phase refusals. Four listed shapes belong to a sibling seal, so
//! those refusals are near misses that sibling declines. Each of those
//! categories is also split: the unadapted source is a sibling halt, and the
//! refusal keeps the offending expression as the pinned span.
//! - `return x + 2` stays with the return-add seal, which admits at most one
//!   other local. The refusal adds two further locals.
//! - `return x - 2` stays with the local-minus-literal seal, which requires
//!   exactly two statements. The refusal adds two further locals.
//! - `return x * 2` stays with the local-times-literal seal, which requires
//!   exactly two statements. The refusal adds a second local.
//! - `return x / 2` stays with the local-div-literal seal, which requires
//!   exactly two statements. The refusal adds a second local.
//!
//! The other six are not adapted: `return 5 % 2`, a float literal operand,
//! `return 2 % x % 3`, a const local, a float initialiser and a non-numeric
//! local. Spans are derived from the fixture bytes. A three-statement
//! `return a % b` belongs to the two-local modulo seal and halts at 1. The
//! eleventh control adds a third local, which that seal declines, so the
//! ordinary planner keeps the refusal.
//!
//! The frozen empty-then chunks are declined here and stay with the ordinary
//! planner. No sibling pin asserted `return x % 2` as a refusal, so none moved.
//! `x = x % 2` stays with the mod-assign seal; that shape is an assignment, not
//! this return.

use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const SEVEN_MOD_THREE: &str = "local x = 7\nreturn x % 3\n";
const LITERAL_ON_LEFT: &str = "local x = 5\nreturn 2 % x\n";
const SIX_MOD_LOCAL: &str = "local x = 5\nreturn 6 % x\n";
const ZERO_MOD_LOCAL: &str = "local x = 5\nreturn 0 % x\n";
const ZERO_DIVISOR: &str = "local x = 5\nreturn x % 0\n";
const ZERO_MOD_ZERO: &str = "local x = 0\nreturn x % 0\n";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-return-local-mod-literal.lua")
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
        "lua52-return-local-mod-literal-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write return-local-mod-literal source");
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

/// The remainder reads the declared slot and the literal in source order and
/// stores the result in a different slot. The folded remainder is not a
/// constant when it differs from both operands.
fn assert_remainder_is_not_folded(
    source: &str,
    initialiser: f64,
    literal: f64,
    folded: Option<f64>,
    literal_on_left: bool,
) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Mod), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Div), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Mul), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Add), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Sub), 0, "{listing}");
    let index = code
        .iter()
        .position(|insn| insn.op == OpCode::Mod)
        .expect("mod");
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
    let stored = code.get(index + 1).expect("store after the remainder");
    assert_eq!(stored.op, OpCode::Stloc, "{listing}");
    let result = slot_byte(stored);
    let local_slot = slot_byte(local_load);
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
    if let Some(folded) = folded {
        for insn in code.iter().filter(|insn| insn.op == OpCode::Ldc) {
            assert_ne!(
                constant(&compiled.program, insn),
                Value::Float(folded),
                "the remainder was folded into a constant\n{listing}"
            );
        }
    }
}

#[test]
fn public_cli_returns_local_modulo_literal() {
    let source = std::fs::read_to_string(fixture()).expect("fixture");
    assert_cli_stack("mod-right", &fixture(), "[Float(1.0)]");
    assert_remainder_is_not_folded(&source, 5.0, 2.0, Some(1.0), false);
    let compiled = compile_path(&fixture());
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Mod), 1);
}

#[test]
fn seven_modulo_three_halts_at_one() {
    assert_source_stack("seven", SEVEN_MOD_THREE, "[Float(1.0)]");
    assert_remainder_is_not_folded(SEVEN_MOD_THREE, 7.0, 3.0, Some(1.0), false);
}

#[test]
fn public_cli_returns_literal_modulo_local() {
    assert_source_stack("mod-left", LITERAL_ON_LEFT, "[Float(2.0)]");
    assert_remainder_is_not_folded(LITERAL_ON_LEFT, 5.0, 2.0, None, true);
}

#[test]
fn six_modulo_local_halts_at_one() {
    assert_source_stack("six", SIX_MOD_LOCAL, "[Float(1.0)]");
    assert_remainder_is_not_folded(SIX_MOD_LOCAL, 5.0, 6.0, Some(1.0), true);
}

#[test]
fn zero_modulo_local_halts_at_zero() {
    assert_source_stack("zero", ZERO_MOD_LOCAL, "[Float(0.0)]");
    assert_remainder_is_not_folded(ZERO_MOD_LOCAL, 5.0, 0.0, None, true);
}

/// `0` is a canonical integer, so a zero divisor is this seal, not the
/// ordinary planner. Core float `Mod` yields NaN and does not trap.
#[test]
fn zero_divisor_prints_nan() {
    assert_source_stack("zero-divisor", ZERO_DIVISOR, "[Float(NaN)]");
    assert_remainder_is_not_folded(ZERO_DIVISOR, 5.0, 0.0, None, false);
    assert_source_stack("zero-mod-zero", ZERO_MOD_ZERO, "[Float(NaN)]");
    assert_remainder_is_not_folded(ZERO_MOD_ZERO, 0.0, 0.0, None, false);
    for source in [ZERO_DIVISOR, ZERO_MOD_ZERO] {
        let compiled = compile(source);
        let code = decode(&compiled.program.code);
        assert_eq!(count(&code, OpCode::Mod), 1, "{source}");
        for insn in code.iter().filter(|insn| insn.op == OpCode::Ldc) {
            let value = constant(&compiled.program, insn);
            assert!(
                !matches!(value, Value::Float(bits) if bits.is_nan()),
                "a zero divisor was folded to NaN\n{source}"
            );
        }
    }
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

/// `return x / 2` in a two-statement chunk belongs to the local-div-literal
/// seal. A second local makes three statements, which that seal declines.
#[test]
fn local_divided_by_literal_after_a_second_local_keeps_the_non_call_refusal() {
    let source = "local x = 5\nlocal y = 1\nreturn x / 2\n";
    refuse_expr(source, "x / 2", "non-call return value");
}

#[test]
fn local_divided_by_literal_stays_with_the_div_literal_seal() {
    assert_source_stack("div-kept", "local x = 5\nreturn x / 2\n", "[Float(2.5)]");
}

#[test]
fn two_literals_keep_the_non_call_refusal() {
    let source = "local x = 5\nreturn 5 % 2\n";
    refuse_expr(source, "5 % 2", "non-call return value");
}

#[test]
fn float_literal_operand_keeps_the_non_call_refusal() {
    let source = "local x = 5\nreturn x % 2.5\n";
    refuse_expr(source, "x % 2.5", "non-call return value");
}

#[test]
fn three_operand_chain_keeps_the_non_call_refusal() {
    let source = "local x = 5\nreturn 2 % x % 3\n";
    refuse_expr(source, "2 % x % 3", "non-call return value");
}

/// Observed on the sibling quotient seal: a const operand is refused at the
/// const name, not at the operator.
#[test]
fn const_local_keeps_the_const_declaration_refusal() {
    let source = "const x = 5\nreturn x % 2\n";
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
    let source = "local x = 5.0\nreturn x % 2\n";
    refuse_expr(source, "x % 2", "non-call return value");
}

#[test]
fn non_numeric_local_keeps_the_non_call_refusal() {
    let source = "local x = \"a\"\nreturn x % 2\n";
    refuse_expr(source, "x % 2", "non-call return value");
}

/// `local a = 7; local b = 3; return a % b` belongs to the two-local modulo
/// seal. A third local is not that seal and not this one. The ordinary
/// planner keeps the refusal.
#[test]
fn two_local_modulo_after_a_third_local_keeps_the_non_call_refusal() {
    let source = "local a = 7\nlocal b = 3\nlocal c = 1\nreturn a % b\n";
    refuse_expr(source, "a % b", "non-call return value");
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
