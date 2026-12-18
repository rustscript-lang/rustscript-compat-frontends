//! A terminal assignment of one numeric local's quotient by another.
//!
//! `local a = 8; local b = 2; a = a / b; return a` halts at 4. `local a = 6;
//! local b = 3; a = a / b; return a` halts at 2. `local a = 0; local b = 0;
//! a = a / b; return a` halts at `Float(NaN)`. `local a = 5; local b = 0;
//! a = a / b; return a` halts at `Float(inf)`: Core float division does not
//! trap. The emitter loads the dividend slot and then the divisor slot,
//! applies one `Div`, stores the quotient back into the dividend slot, and
//! the last statement reads that slot. It does not fold.
//!
//! Four runtime halts: the fixture, six divided by three, zero divided by
//! zero, and five divided by zero. Each pins the bytecode projection. Zero
//! pins the exact NaN stack and that NaN is not a constant. Five divided by
//! zero pins the exact inf stack and that inf is not a constant. `local x = 5`
//! / `local y = 2` / `x = x / y` / `return x` is the same shape and halts at
//! 2.5; that source used to be a refusal pin in the self-div-assign and
//! div-assign tests.
//!
//! Ten plan-phase refusals. Five listed shapes belong to a sibling seal, so
//! those refusals are near misses that sibling declines. Each of those
//! categories is also split: the unadapted source is a sibling halt, and the
//! refusal keeps the offending expression as the pinned span.
//! - `a = a / a` stays with the self-div-assign seal, which requires one `/`
//!   of one name with itself in a three-statement chunk, and halts at 1. The
//!   refusal adds an unused local.
//! - `a = a / 2` stays with the div-assign seal, which requires one `/` of one
//!   name and one canonical integer in a three-statement chunk, and halts at
//!   4 for eight divided by two. The refusal adds an unused local.
//! - `return a / b` stays with the return-product seal, which requires one `/`
//!   of two names in a three-statement return and no assignment, and halts at
//!   4. The refusal adds a third local.
//! - `a = a % b` stays with the two-local mod-assign seal, which requires one
//!   `%` of the first binding over the second in a four-statement chunk, and
//!   halts at 1 for seven and three. The refusal adds a third local.
//! - `a = a * b` stays with the two-local mul-assign seal, which requires one
//!   `*` of the first binding by the second in a four-statement chunk, and
//!   halts at 16 for eight and two. The refusal adds a third local.
//!
//! The other five are not adapted. No sibling owns them, so they stay ordinary
//! refusals and are not near misses:
//! - `a = b / a` is the operands reversed. Division is not commutative, and no
//!   assignment seal owns a quotient of the second binding by the first.
//! - a three-operand chain, a float initialiser, a non-numeric local and a
//!   const divisor. The quotient seals require one `/` of two names, or of
//!   one name with itself, or of one name and a canonical integer. A
//!   three-operand chain is none of those. A float initialiser is not a
//!   canonical integer. A string target is refused at the assignment name. A
//!   const declaration is refused at the const name.
//!
//! Spans are derived from each source's own bytes.
//!
//! A five-statement `a = a / b`, a return of the divisor, an assignment whose
//! target is the second binding, and the divisor declared first are extra
//! ordinary-path controls, not part of those ten and not near misses. No seal
//! owns a two-distinct-local quotient once a third local is present, and no
//! seal owns those other three shapes. A sum and a difference of the two
//! locals stay on the ordinary path and halt. The frozen empty-then chunks
//! are declined in a separate structural test and stay with the ordinary
//! planner. That test is not an eleventh refusal category.
//!
use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const SIX_DIV_THREE: &str = "local a = 6\nlocal b = 3\na = a / b\nreturn a\n";
const ZERO_DIV_ZERO: &str = "local a = 0\nlocal b = 0\na = a / b\nreturn a\n";
const FIVE_DIV_ZERO: &str = "local a = 5\nlocal b = 0\na = a / b\nreturn a\n";
const FIVE_DIV_TWO: &str = "local x = 5\nlocal y = 2\nx = x / y\nreturn x\n";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-two-local-div-assign.lua")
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
        "lua52-terminal-two-local-div-assign-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write terminal-two-local-div-assign source");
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

/// The divide loads the dividend slot and then the divisor slot, and stores
/// the quotient back into the dividend slot. The terminal read loads that
/// same slot. A folded quotient is not a constant when it differs from both
/// operands. A NaN or inf constant would be a folded zero-divisor quotient.
fn assert_quotient_is_stored_back(source: &str, dividend: f64, divisor: f64, folded: Option<f64>) {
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
        "two operand loads plus the terminal read\n{listing}"
    );
    let index = code
        .iter()
        .position(|insn| insn.op == OpCode::Div)
        .expect("div");
    assert!(index >= 2, "{listing}");
    let (left_load, right_load) = (&code[index - 2], &code[index - 1]);
    assert_eq!(left_load.op, OpCode::Ldloc, "{listing}");
    assert_eq!(right_load.op, OpCode::Ldloc, "{listing}");
    let dividend_slot = slot_byte(left_load);
    let divisor_slot = slot_byte(right_load);
    assert_ne!(
        dividend_slot, divisor_slot,
        "the operands must be distinct slots\n{listing}"
    );
    let stored = code.get(index + 1).expect("store after the divide");
    assert_eq!(stored.op, OpCode::Stloc, "{listing}");
    assert_eq!(
        slot_byte(stored),
        dividend_slot,
        "the quotient must be stored back into the dividend slot\n{listing}"
    );
    assert!(
        code[index + 2..]
            .iter()
            .any(|insn| insn.op == OpCode::Ldloc && slot_byte(insn) == dividend_slot),
        "the return must load the dividend slot\n{listing}"
    );
    assert!(
        code.iter()
            .filter(|insn| insn.op == OpCode::Ldloc)
            .all(|insn| {
                let slot = slot_byte(insn);
                slot == dividend_slot || slot == divisor_slot
            }),
        "every load must be a declared slot\n{listing}"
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
        declared.contains(&(dividend_slot, Value::Float(dividend))),
        "dividend slot was not the declared literal {dividend}\n{listing}"
    );
    assert!(
        declared.contains(&(divisor_slot, Value::Float(divisor))),
        "divisor slot was not the declared literal {divisor}\n{listing}"
    );
    let mut dividend_constants = 0;
    let mut divisor_constants = 0;
    for insn in code.iter().filter(|insn| insn.op == OpCode::Ldc) {
        let value = constant(&compiled.program, insn);
        if let Value::Float(bits) = value {
            assert!(
                bits.is_finite(),
                "the quotient was folded into a non-finite constant\n{listing}"
            );
            if bits == dividend {
                dividend_constants += 1;
            }
            if bits == divisor {
                divisor_constants += 1;
            }
        }
        if let Some(folded) = folded
            && folded != dividend
            && folded != divisor
        {
            assert_ne!(
                value,
                Value::Float(folded),
                "the quotient was folded into a constant\n{listing}"
            );
        }
    }
    if dividend == divisor {
        assert_eq!(
            dividend_constants, 2,
            "both declarations are the only copies of {dividend}\n{listing}"
        );
    } else {
        assert_eq!(
            dividend_constants, 1,
            "the dividend literal must not be repeated as a fold\n{listing}"
        );
        assert_eq!(
            divisor_constants, 1,
            "the divisor literal must not be repeated as a fold\n{listing}"
        );
    }
}

#[test]
fn public_cli_takes_the_quotient_of_the_fixture() {
    let source = std::fs::read_to_string(fixture()).expect("fixture");
    assert_cli_stack("two-local-div-assign", &fixture(), "[Float(4.0)]");
    assert_quotient_is_stored_back(&source, 8.0, 2.0, Some(4.0));
    let compiled = compile_path(&fixture());
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Div), 1);
}

#[test]
fn public_cli_takes_six_divided_by_three() {
    assert_source_stack("six", SIX_DIV_THREE, "[Float(2.0)]");
    assert_quotient_is_stored_back(SIX_DIV_THREE, 6.0, 3.0, Some(2.0));
}

#[test]
fn public_cli_takes_zero_divided_by_zero_as_nan() {
    assert_source_stack("zero", ZERO_DIV_ZERO, "[Float(NaN)]");
    assert_quotient_is_stored_back(ZERO_DIV_ZERO, 0.0, 0.0, None);
}

#[test]
fn public_cli_takes_five_divided_by_zero_as_inf() {
    assert_source_stack("five-zero", FIVE_DIV_ZERO, "[Float(inf)]");
    assert_quotient_is_stored_back(FIVE_DIV_ZERO, 5.0, 0.0, Some(f64::INFINITY));
}

/// The four-statement form pinned by the self-div-assign and div-assign tests
/// is this shape. Five divided by two halts at 2.5 and is not folded.
#[test]
fn public_cli_takes_five_divided_by_two() {
    assert_source_stack("five-two", FIVE_DIV_TWO, "[Float(2.5)]");
    assert_quotient_is_stored_back(FIVE_DIV_TWO, 5.0, 2.0, Some(2.5));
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

/// A three-statement `a = a / a` belongs to the self-div-assign seal and
/// halts at 1. An unused local makes that seal decline, and the two operands
/// are not the two distinct bindings.
#[test]
fn self_quotient_after_an_unused_local_keeps_the_operator_refusal() {
    let source = "local a = 8\nlocal b = 1\na = a / a\nreturn a\n";
    refuse_expr(
        source,
        "a / a",
        "binary chain operator is not addition or subtraction",
    );
}

#[test]
fn self_quotient_stays_with_the_self_div_assign_seal() {
    assert_source_stack(
        "self-div-kept",
        "local a = 8\na = a / a\nreturn a\n",
        "[Float(1.0)]",
    );
}

/// A three-statement `a = a / 2` belongs to the div-assign seal and halts at
/// 4. An unused local makes that seal decline, and one operand is a literal.
#[test]
fn literal_divisor_after_an_unused_local_keeps_the_operator_refusal() {
    let source = "local a = 8\nlocal b = 2\na = a / 2\nreturn a\n";
    refuse_expr(
        source,
        "a / 2",
        "binary chain operator is not addition or subtraction",
    );
}

#[test]
fn literal_divisor_stays_with_the_div_assign_seal() {
    assert_source_stack(
        "div-assign-kept",
        "local a = 8\na = a / 2\nreturn a\n",
        "[Float(4.0)]",
    );
}

/// A three-statement `return a / b` belongs to the return-product seal and
/// halts at 4. A third local makes four statements, which that seal declines,
/// and this seal requires an assignment.
#[test]
fn two_local_return_after_a_third_local_keeps_the_non_call_refusal() {
    let source = "local a = 8\nlocal b = 2\nlocal c = 1\nreturn a / b\n";
    refuse_expr(source, "a / b", "non-call return value");
}

#[test]
fn two_local_return_stays_with_the_return_product_seal() {
    assert_source_stack(
        "return-div-kept",
        "local a = 8\nlocal b = 2\nreturn a / b\n",
        "[Float(4.0)]",
    );
}

/// A four-statement `a = a % b` belongs to the two-local mod-assign seal and
/// halts at 1. A third local makes five statements, which that seal declines,
/// and this seal requires `/`.
#[test]
fn two_local_remainder_after_a_third_local_keeps_the_operator_refusal() {
    let source = "local a = 7\nlocal b = 3\nlocal c = 1\na = a % b\nreturn a\n";
    refuse_expr(
        source,
        "a % b",
        "binary chain operator is not addition or subtraction",
    );
}

#[test]
fn two_local_remainder_stays_with_the_two_local_mod_assign_seal() {
    assert_source_stack(
        "mod-assign-kept",
        "local a = 7\nlocal b = 3\na = a % b\nreturn a\n",
        "[Float(1.0)]",
    );
}

/// `a = b / a` is not the quotient of the first binding by the second.
/// Division is not commutative, and no assignment seal owns this order.
#[test]
fn reversed_operands_keep_the_operator_refusal() {
    let source = "local a = 8\nlocal b = 2\na = b / a\nreturn a\n";
    refuse_expr(
        source,
        "b / a",
        "binary chain operator is not addition or subtraction",
    );
}

/// A four-statement `a = a * b` belongs to the two-local mul-assign seal and
/// halts at 16. A third local makes five statements, which that seal declines,
/// and this seal requires `/`.
#[test]
fn product_of_two_locals_after_a_third_local_keeps_the_operator_refusal() {
    let source = "local a = 8\nlocal b = 2\nlocal c = 1\na = a * b\nreturn a\n";
    refuse_expr(
        source,
        "a * b",
        "binary chain operator is not addition or subtraction",
    );
}

#[test]
fn product_of_two_locals_stays_with_the_two_local_mul_assign_seal() {
    assert_source_stack(
        "mul-assign-kept",
        "local a = 8\nlocal b = 2\na = a * b\nreturn a\n",
        "[Float(16.0)]",
    );
}

#[test]
fn three_operand_chain_keeps_the_chain_refusal() {
    let source = "local a = 8\nlocal b = 2\na = a / b / a\nreturn a\n";
    refuse_expr(
        source,
        "a / b / a",
        "binary chain with more than one operator",
    );
}

/// A float initialiser is a number local on the ordinary path. This seal
/// requires a canonical integer, so the division keeps the operator refusal.
#[test]
fn float_initialiser_keeps_the_operator_refusal() {
    let source = "local a = 8.0\nlocal b = 2\na = a / b\nreturn a\n";
    refuse_expr(
        source,
        "a / b",
        "binary chain operator is not addition or subtraction",
    );
}

/// The target class is judged before the operator, so a string local is
/// refused at the assignment name, not at the quotient.
#[test]
fn non_numeric_local_keeps_the_target_refusal() {
    let source = "local a = \"x\"\nlocal b = 2\na = a / b\nreturn a\n";
    let (start, _) = at(source, "a = a / b");
    assert_plan_refusal(
        source,
        start,
        start + 1,
        "UnsupportedTarget",
        "string locals cannot be reassigned",
    );
}

/// A const divisor is refused at the const name. This seal requires two
/// non-const locals, and no sibling owns a const in that position.
#[test]
fn const_divisor_keeps_the_const_declaration_refusal() {
    let source = "local a = 8\nconst b = 2\na = a / b\nreturn a\n";
    let (decl, _) = at(source, "const b");
    let name = decl + "const ".len();
    assert_plan_refusal(
        source,
        name,
        name + 1,
        "UnsupportedStatement",
        "const local",
    );
}

/// A fifth statement is not this seal. No sibling owns a two-distinct-local
/// quotient once a third local is present, so this stays an ordinary refusal
/// and is not a near miss.
#[test]
fn third_local_keeps_the_operator_refusal() {
    let source = "local a = 8\nlocal b = 2\nlocal c = 1\na = a / b\nreturn a\n";
    refuse_expr(
        source,
        "a / b",
        "binary chain operator is not addition or subtraction",
    );
}

/// Returning the divisor is not a return of the dividend. No sibling owns
/// that shape, so the operator refusal stays and this is not a near miss.
#[test]
fn return_of_the_divisor_keeps_the_operator_refusal() {
    let source = "local a = 8\nlocal b = 2\na = a / b\nreturn b\n";
    refuse_expr(
        source,
        "a / b",
        "binary chain operator is not addition or subtraction",
    );
}

/// An assignment whose target is the second binding is not this seal. No
/// sibling owns that shape, so the operator refusal stays and this is not a
/// near miss.
#[test]
fn second_binding_target_keeps_the_operator_refusal() {
    let source = "local a = 8\nlocal b = 2\nb = a / b\nreturn a\n";
    refuse_expr(
        source,
        "a / b",
        "binary chain operator is not addition or subtraction",
    );
}

/// The dividend must be the first declared binding. Declaring the divisor
/// first is a different chunk, and no sibling owns it.
#[test]
fn divisor_declared_first_keeps_the_operator_refusal() {
    let source = "local b = 2\nlocal a = 8\na = a / b\nreturn a\n";
    refuse_expr(
        source,
        "a / b",
        "binary chain operator is not addition or subtraction",
    );
}

#[test]
fn sum_stays_on_the_ordinary_path() {
    assert_source_stack(
        "sum-kept",
        "local a = 8\nlocal b = 2\na = a + b\nreturn a\n",
        "[Float(10.0)]",
    );
}

#[test]
fn difference_stays_on_the_ordinary_path() {
    assert_source_stack(
        "diff-kept",
        "local a = 8\nlocal b = 2\na = a - b\nreturn a\n",
        "[Float(6.0)]",
    );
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
