//! A terminal return of one numeric chunk local modulo another.
//!
//! `local a = 7; local b = 3; return a % b` halts at 1. `local a = 6; local b
//! = 3; return a % b` halts at 0. `return b % a` with those first initialisers
//! halts at 3, and the two `Ldloc`s stay in that source order. `local a = 0;
//! local b = 0; return a % b` halts at `Float(NaN)`. The emitter loads the two
//! declared slots in source order, applies one `Mod` into a fresh return slot,
//! and does not fold.
//!
//! Four runtime halts: the fixture, six modulo three, the reversed operands,
//! and zero modulo zero. Each pins the bytecode projection. Zero pins the
//! exact NaN stack and that NaN is not a constant.
//!
//! Ten plan-phase refusals. Six listed shapes belong to a sibling seal, so
//! those refusals are near misses that sibling declines. Each of those
//! categories is also split: the unadapted source is a sibling halt, and the
//! refusal keeps the offending expression as the pinned span.
//! - `return a % a` stays with the self-remainder seal, which requires one `%`
//!   of one name with itself in a two-statement chunk, and halts at 0. The
//!   refusal adds a second local.
//! - `return a % 2` stays with the local-mod-literal seal, which requires one
//!   `%` of one name and one canonical integer in a two-statement chunk, and
//!   halts at 1. The refusal adds a second local.
//! - `return a * b` stays with the return-product seal, which requires one `*`
//!   of two names in a three-statement chunk, and halts at 21. The refusal
//!   adds a third local.
//! - `return a / b` stays with the return-product seal, which requires one `/`
//!   of two names in a three-statement chunk, and halts at 2. The refusal
//!   adds a third local.
//! - `return a + b` stays with the two-local-sum seal, which requires one `+`
//!   of two names in a three-statement chunk, and halts at 10. The refusal
//!   adds a third local.
//! - `return a - b` stays with the return-sub seal, which requires one `-` of
//!   two names in a three-statement chunk, and halts at 4. The refusal adds a
//!   third local.
//!
//! The other four are not adapted: a three-operand chain, a float initialiser,
//! a non-numeric local and a const local. No sibling owns those. The remainder
//! seals require one `%` of two names, or of one name and a canonical integer,
//! or of one name with itself, and a three-operand chain is none of those. A
//! float initialiser and a string initialiser are not canonical integers. A
//! const declaration is refused at the const name. Spans are derived from each
//! source's own bytes.
//!
//! A four-statement `return a % b` is an extra ordinary-path control, not one
//! of those ten and not a near miss of a sibling seal. No seal owns a
//! two-distinct-local remainder once a third local is present. The frozen
//! empty-then chunks are declined in a separate structural test and stay with
//! the ordinary planner. That test is not an eleventh refusal category.
//!
use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const SIX_MOD_THREE: &str = "local a = 6\nlocal b = 3\nreturn a % b\n";
const REVERSED: &str = "local a = 7\nlocal b = 3\nreturn b % a\n";
const ZERO_MOD_ZERO: &str = "local a = 0\nlocal b = 0\nreturn a % b\n";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-return-two-local-mod.lua")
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
        "lua52-return-two-local-mod-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write return-two-local-mod source");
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

/// The remainder loads the two declared slots in source order and stores the
/// result in a different slot. The first load is the dividend and the second
/// is the divisor. A folded remainder is not an extra constant. A NaN constant
/// is never this shape: `0 % 0` must come from `Mod`.
fn assert_remainder_is_not_folded(source: &str, left: f64, right: f64, folded: Option<f64>) {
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
    assert_ne!(
        slot_byte(left_load),
        slot_byte(right_load),
        "the operands must be distinct slots\n{listing}"
    );
    let stored = code.get(index + 1).expect("store after the remainder");
    assert_eq!(stored.op, OpCode::Stloc, "{listing}");
    let result = slot_byte(stored);
    assert_ne!(
        result,
        slot_byte(left_load),
        "the remainder must use a fresh slot\n{listing}"
    );
    assert_ne!(
        result,
        slot_byte(right_load),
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
        declared.contains(&(slot_byte(left_load), Value::Float(left))),
        "left slot was not the dividend {left}\n{listing}"
    );
    assert!(
        declared.contains(&(slot_byte(right_load), Value::Float(right))),
        "right slot was not the divisor {right}\n{listing}"
    );
    let mut left_constants = 0;
    let mut right_constants = 0;
    for insn in code.iter().filter(|insn| insn.op == OpCode::Ldc) {
        let value = constant(&compiled.program, insn);
        if let Value::Float(bits) = value {
            assert!(
                !bits.is_nan(),
                "the remainder was folded into NaN\n{listing}"
            );
            if bits == left {
                left_constants += 1;
            }
            if bits == right {
                right_constants += 1;
            }
        }
        if let Some(folded) = folded
            && folded != left
            && folded != right
        {
            assert_ne!(
                value,
                Value::Float(folded),
                "the remainder was folded into a constant\n{listing}"
            );
        }
    }
    if left == right {
        assert_eq!(
            left_constants, 2,
            "both declarations are the only copies of {left}\n{listing}"
        );
    } else {
        assert_eq!(
            left_constants, 1,
            "the dividend literal must not be repeated as a fold\n{listing}"
        );
        assert_eq!(
            right_constants, 1,
            "the divisor literal must not be repeated as a fold\n{listing}"
        );
    }
}

#[test]
fn public_cli_returns_the_fixture_remainder() {
    let source = std::fs::read_to_string(fixture()).expect("fixture");
    assert_cli_stack("two-local-mod", &fixture(), "[Float(1.0)]");
    assert_remainder_is_not_folded(&source, 7.0, 3.0, Some(1.0));
    let compiled = compile_path(&fixture());
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Mod), 1);
}

#[test]
fn public_cli_returns_six_modulo_three() {
    assert_source_stack("six", SIX_MOD_THREE, "[Float(0.0)]");
    assert_remainder_is_not_folded(SIX_MOD_THREE, 6.0, 3.0, Some(0.0));
}

#[test]
fn public_cli_returns_the_operands_in_source_order() {
    assert_source_stack("reversed", REVERSED, "[Float(3.0)]");
    assert_remainder_is_not_folded(REVERSED, 3.0, 7.0, Some(3.0));
}

#[test]
fn public_cli_returns_zero_modulo_zero_as_nan() {
    assert_source_stack("zero", ZERO_MOD_ZERO, "[Float(NaN)]");
    assert_remainder_is_not_folded(ZERO_MOD_ZERO, 0.0, 0.0, None);
}

/// A two-statement `return a % a` belongs to the self-remainder seal and
/// halts at 0. A second local makes three statements, which that seal
/// declines, and the two operands are not distinct bindings.
#[test]
fn same_local_remainder_after_a_second_local_keeps_the_non_call_refusal() {
    let source = "local a = 7\nlocal b = 3\nreturn a % a\n";
    refuse_expr(source, "a % a", "non-call return value");
}

#[test]
fn same_local_remainder_stays_with_the_self_remainder_seal() {
    assert_source_stack(
        "self-rem-kept",
        "local a = 7\nreturn a % a\n",
        "[Float(0.0)]",
    );
}

/// A two-statement `return a % 2` belongs to the local-mod-literal seal and
/// halts at 1. A second local makes three statements, which that seal
/// declines, and one operand is a literal.
#[test]
fn literal_divisor_after_a_second_local_keeps_the_non_call_refusal() {
    let source = "local a = 7\nlocal b = 3\nreturn a % 2\n";
    refuse_expr(source, "a % 2", "non-call return value");
}

#[test]
fn local_mod_literal_stays_with_the_local_mod_literal_seal() {
    assert_source_stack("mod-kept", "local a = 7\nreturn a % 2\n", "[Float(1.0)]");
}

/// A three-statement `return a * b` belongs to the return-product seal and
/// halts at 21. A third local makes four statements, which that seal declines.
#[test]
fn product_after_a_third_local_keeps_the_non_call_refusal() {
    let source = "local a = 7\nlocal b = 3\nlocal c = 1\nreturn a * b\n";
    refuse_expr(source, "a * b", "non-call return value");
}

#[test]
fn distinct_local_product_stays_with_the_return_product_seal() {
    assert_source_stack(
        "product-kept",
        "local a = 7\nlocal b = 3\nreturn a * b\n",
        "[Float(21.0)]",
    );
}

/// A three-statement `return a / b` belongs to the return-product seal and
/// halts at 2. A third local makes four statements, which that seal declines.
#[test]
fn quotient_after_a_third_local_keeps_the_non_call_refusal() {
    let source = "local a = 6\nlocal b = 3\nlocal c = 1\nreturn a / b\n";
    refuse_expr(source, "a / b", "non-call return value");
}

#[test]
fn distinct_local_quotient_stays_with_the_return_product_seal() {
    assert_source_stack(
        "quotient-kept",
        "local a = 6\nlocal b = 3\nreturn a / b\n",
        "[Float(2.0)]",
    );
}

/// A three-statement `return a + b` belongs to the two-local-sum seal and
/// halts at 10. A third local makes four statements, which that seal declines.
#[test]
fn sum_after_a_third_local_keeps_the_non_call_refusal() {
    let source = "local a = 7\nlocal b = 3\nlocal c = 1\nreturn a + b\n";
    refuse_expr(source, "a + b", "non-call return value");
}

#[test]
fn distinct_local_sum_stays_with_the_two_local_sum_seal() {
    assert_source_stack(
        "sum-kept",
        "local a = 7\nlocal b = 3\nreturn a + b\n",
        "[Float(10.0)]",
    );
}

/// A three-statement `return a - b` belongs to the return-sub seal and halts
/// at 4. A third local makes four statements, which that seal declines.
#[test]
fn difference_after_a_third_local_keeps_the_non_call_refusal() {
    let source = "local a = 7\nlocal b = 3\nlocal c = 1\nreturn a - b\n";
    refuse_expr(source, "a - b", "non-call return value");
}

#[test]
fn distinct_local_difference_stays_with_the_return_sub_seal() {
    assert_source_stack(
        "sub-kept",
        "local a = 7\nlocal b = 3\nreturn a - b\n",
        "[Float(4.0)]",
    );
}

#[test]
fn three_operand_chain_keeps_the_non_call_refusal() {
    let source = "local a = 7\nlocal b = 3\nreturn a % b % a\n";
    refuse_expr(source, "a % b % a", "non-call return value");
}

#[test]
fn float_initialiser_keeps_the_non_call_refusal() {
    let source = "local a = 7.0\nlocal b = 3\nreturn a % b\n";
    refuse_expr(source, "a % b", "non-call return value");
}

#[test]
fn non_numeric_local_keeps_the_non_call_refusal() {
    let source = "local a = \"x\"\nlocal b = 3\nreturn a % b\n";
    refuse_expr(source, "a % b", "non-call return value");
}

/// Observed on the sibling seals: a const operand is refused at the const
/// name, not at the remainder.
#[test]
fn const_local_keeps_the_const_declaration_refusal() {
    let source = "const a = 7\nlocal b = 3\nreturn a % b\n";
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

/// A two-distinct-local remainder with a third local has no owner. It is an
/// ordinary refusal, not a near miss of the self-remainder or local-mod-literal
/// seals: those require one local, and this seal requires exactly three
/// statements.
#[test]
fn two_local_remainder_after_a_third_local_keeps_the_ordinary_refusal() {
    let source = "local a = 7\nlocal b = 3\nlocal c = 1\nreturn a % b\n";
    refuse_expr(source, "a % b", "non-call return value");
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
