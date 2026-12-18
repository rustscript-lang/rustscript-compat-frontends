//! A terminal assignment of one numeric local compared with another.
//!
//! `local a = 1; local b = 2; a = a < b; return a` halts at `Bool(true)`.
//! The other five operators halt on the same four-statement shape: `==`,
//! `<=`, `~=`, `>` and `>=`. The emitter loads the left slot and then the
//! right slot, applies that comparison in source order, stores the boolean
//! back into the left slot, and the last statement reads that slot. It does
//! not fold the boolean into `1` or `0`. IR has no `Le`, `Ne` or `Ge`: `<=`
//! is `Not(Gt(left, right))`, `~=` is `Not(Eq(left, right))`, and `>=` is
//! `Not(Lt(left, right))`.
//!
//! Fourteen runtime halts. The fixture is less-than true. Less-than false,
//! equal true, equal false, less-or-equal true, less-or-equal of equals,
//! less-or-equal false, not-equal true, not-equal false, greater true,
//! greater false, greater-or-equal true, greater-or-equal of equals, and
//! greater-or-equal false are the other thirteen. Each pins the bytecode
//! projection. The two equal cases pin the negated encodings: `2 <= 2` is
//! true only as `Not(Gt)`, and `2 >= 2` is true only as `Not(Lt)`.
//!
//! Ten plan-phase refusals. Three listed shapes belong to a sibling seal, so
//! those refusals are near misses that sibling declines. Each of those
//! categories is also split: the unadapted source is a sibling halt, and the
//! refusal keeps the offending expression as the pinned span.
//! - `a = a * b` stays with the two-local mul-assign seal, which requires one
//!   `*` of the first binding with the second in a four-statement chunk, and
//!   halts at 18. The refusal adds a third local, which that seal declines,
//!   and this seal requires a comparison.
//! - `a = a / b` stays with the two-local div-assign seal, which requires one
//!   `/`, and halts at 4. The refusal adds a third local.
//! - `a = a % b` stays with the two-local mod-assign seal, which requires one
//!   `%`, and halts at 1. The refusal adds a third local.
//!
//! The other seven are not adapted. No sibling owns them, so they stay
//! ordinary refusals and are not near misses:
//! - `a = b < a` is the operands reversed. The target is not the left operand.
//! - `a = a < a` compares one binding with itself.
//! - `a = a < 2` has a literal right operand.
//! - a three-operand chain, a float initialiser, a non-numeric local and a
//!   const local. This seal requires one comparison of two distinct names.
//!   A three-operand chain is not that. A float initialiser is not a
//!   canonical integer. A string target is refused at the assignment name. A
//!   const declaration is refused at the const name.
//!
//! Spans are derived from each source's own bytes.
//!
//! A five-statement comparison, a return of the right operand, an assignment
//! whose target is the second binding, the right operand declared first, and
//! `!=` in place of `~=` are extra ordinary-path controls, not part of those
//! ten and not near misses. A sum and a difference of the two locals stay on
//! the ordinary path and halt. The frozen empty-then chunks are declined in a
//! separate structural test and stay with the ordinary planner. That test is
//! not an eleventh refusal category.
//!
use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const LESS_THAN_FALSE: &str = "local a = 2\nlocal b = 1\na = a < b\nreturn a\n";
const EQUAL_TRUE: &str = "local a = 1\nlocal b = 1\na = a == b\nreturn a\n";
const EQUAL_FALSE: &str = "local a = 1\nlocal b = 2\na = a == b\nreturn a\n";
const LESS_OR_EQUAL_TRUE: &str = "local a = 1\nlocal b = 2\na = a <= b\nreturn a\n";
const LESS_OR_EQUAL_EQUAL: &str = "local a = 2\nlocal b = 2\na = a <= b\nreturn a\n";
const LESS_OR_EQUAL_FALSE: &str = "local a = 2\nlocal b = 1\na = a <= b\nreturn a\n";
const NOT_EQUAL_TRUE: &str = "local a = 1\nlocal b = 2\na = a ~= b\nreturn a\n";
const NOT_EQUAL_FALSE: &str = "local a = 1\nlocal b = 1\na = a ~= b\nreturn a\n";
const GREATER_TRUE: &str = "local a = 2\nlocal b = 1\na = a > b\nreturn a\n";
const GREATER_FALSE: &str = "local a = 1\nlocal b = 2\na = a > b\nreturn a\n";
const GREATER_OR_EQUAL_TRUE: &str = "local a = 2\nlocal b = 1\na = a >= b\nreturn a\n";
const GREATER_OR_EQUAL_EQUAL: &str = "local a = 2\nlocal b = 2\na = a >= b\nreturn a\n";
const GREATER_OR_EQUAL_FALSE: &str = "local a = 1\nlocal b = 2\na = a >= b\nreturn a\n";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-two-local-cmp-assign.lua")
}

fn strict_options() -> vm::CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn compile(source: &str) -> vm::CompiledProgram {
    vm::compile_source_with_flavor_and_options(source, SourceFlavor::Lua, strict_options())
        .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
}

fn write_source(label: &str, source: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "lua52-terminal-two-local-cmp-assign-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write terminal-two-local-cmp-assign source");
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

/// The comparison loads the left slot and then the right slot, and stores the
/// boolean back into the left slot. The terminal read loads that same slot.
/// A folded `1` or `0` is not among the constants. `negated` requires `Not`
/// immediately after the compare opcode: `<=` is `Cgt` then `Not`, `~=` is
/// `Ceq` then `Not`, and `>=` is `Clt` then `Not`.
fn assert_compare_is_stored_back(
    source: &str,
    compare: OpCode,
    negated: bool,
    left: f64,
    right: f64,
) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    for op in [OpCode::Ceq, OpCode::Clt, OpCode::Cgt] {
        let expected = usize::from(op == compare);
        assert_eq!(count(&code, op), expected, "{listing}");
    }
    assert_eq!(count(&code, OpCode::Not), usize::from(negated), "{listing}");
    assert_eq!(count(&code, OpCode::Mul), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Add), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Sub), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Div), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Mod), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Brfalse), 0, "{listing}");
    assert_eq!(
        count(&code, OpCode::Ldloc),
        3,
        "two operand loads plus the terminal read\n{listing}"
    );
    let index = code
        .iter()
        .position(|insn| insn.op == compare)
        .expect("compare");
    assert!(index >= 2, "{listing}");
    let (left_load, right_load) = (&code[index - 2], &code[index - 1]);
    assert_eq!(left_load.op, OpCode::Ldloc, "{listing}");
    assert_eq!(right_load.op, OpCode::Ldloc, "{listing}");
    let left_slot = slot_byte(left_load);
    let right_slot = slot_byte(right_load);
    assert_ne!(
        left_slot, right_slot,
        "the operands must be distinct slots\n{listing}"
    );
    let store_at = if negated {
        assert_eq!(code[index + 1].op, OpCode::Not, "{listing}");
        index + 2
    } else {
        index + 1
    };
    let stored = code.get(store_at).expect("store after the comparison");
    assert_eq!(stored.op, OpCode::Stloc, "{listing}");
    assert_eq!(
        slot_byte(stored),
        left_slot,
        "the boolean must be stored back into the left slot\n{listing}"
    );
    assert!(
        code[store_at + 1..]
            .iter()
            .any(|insn| insn.op == OpCode::Ldloc && slot_byte(insn) == left_slot),
        "the return must load the left slot\n{listing}"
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
        declared.contains(&(left_slot, Value::Float(left))),
        "left slot was not the declared literal {left}\n{listing}"
    );
    assert!(
        declared.contains(&(right_slot, Value::Float(right))),
        "right slot was not the declared literal {right}\n{listing}"
    );
    let mut left_constants = 0;
    let mut right_constants = 0;
    for insn in code.iter().filter(|insn| insn.op == OpCode::Ldc) {
        let value = constant(&compiled.program, insn);
        match value {
            Value::Float(bits) if bits == left => left_constants += 1,
            Value::Float(bits) if bits == right => right_constants += 1,
            Value::Null => {}
            other => panic!("a comparison result was folded into a constant {other:?}\n{listing}"),
        }
    }
    if left == right {
        assert_eq!(
            left_constants, 2,
            "both declarations are the only copies of {left}\n{listing}"
        );
    } else {
        assert_eq!(left_constants, 1, "left literal copied\n{listing}");
        assert_eq!(right_constants, 1, "right literal copied\n{listing}");
    }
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
fn fixture_less_than_halts_at_true() {
    let path = fixture();
    let source = std::fs::read_to_string(&path).expect("fixture");
    assert_compare_is_stored_back(&source, OpCode::Clt, false, 1.0, 2.0);
    assert_cli_stack("fixture", &path, "[Bool(true)]");
}

#[test]
fn less_than_false_halts_at_false() {
    assert_compare_is_stored_back(LESS_THAN_FALSE, OpCode::Clt, false, 2.0, 1.0);
    assert_source_stack("lt-false", LESS_THAN_FALSE, "[Bool(false)]");
}

#[test]
fn equal_true_halts_at_true() {
    assert_compare_is_stored_back(EQUAL_TRUE, OpCode::Ceq, false, 1.0, 1.0);
    assert_source_stack("eq-true", EQUAL_TRUE, "[Bool(true)]");
}

#[test]
fn equal_false_halts_at_false() {
    assert_compare_is_stored_back(EQUAL_FALSE, OpCode::Ceq, false, 1.0, 2.0);
    assert_source_stack("eq-false", EQUAL_FALSE, "[Bool(false)]");
}

#[test]
fn less_or_equal_true_halts_at_true() {
    assert_compare_is_stored_back(LESS_OR_EQUAL_TRUE, OpCode::Cgt, true, 1.0, 2.0);
    assert_source_stack("le-true", LESS_OR_EQUAL_TRUE, "[Bool(true)]");
}

/// Equals must be true. `Gt(2, 2)` is false, so only `Not` after `Cgt` yields
/// true. A swapped `Lt` would halt at false.
#[test]
fn less_or_equal_of_equals_halts_at_true() {
    assert_compare_is_stored_back(LESS_OR_EQUAL_EQUAL, OpCode::Cgt, true, 2.0, 2.0);
    assert_source_stack("le-equal", LESS_OR_EQUAL_EQUAL, "[Bool(true)]");
}

#[test]
fn less_or_equal_false_halts_at_false() {
    assert_compare_is_stored_back(LESS_OR_EQUAL_FALSE, OpCode::Cgt, true, 2.0, 1.0);
    assert_source_stack("le-false", LESS_OR_EQUAL_FALSE, "[Bool(false)]");
}

#[test]
fn not_equal_true_halts_at_true() {
    assert_compare_is_stored_back(NOT_EQUAL_TRUE, OpCode::Ceq, true, 1.0, 2.0);
    assert_source_stack("ne-true", NOT_EQUAL_TRUE, "[Bool(true)]");
}

#[test]
fn not_equal_false_halts_at_false() {
    assert_compare_is_stored_back(NOT_EQUAL_FALSE, OpCode::Ceq, true, 1.0, 1.0);
    assert_source_stack("ne-false", NOT_EQUAL_FALSE, "[Bool(false)]");
}

#[test]
fn greater_true_halts_at_true() {
    assert_compare_is_stored_back(GREATER_TRUE, OpCode::Cgt, false, 2.0, 1.0);
    assert_source_stack("gt-true", GREATER_TRUE, "[Bool(true)]");
}

#[test]
fn greater_false_halts_at_false() {
    assert_compare_is_stored_back(GREATER_FALSE, OpCode::Cgt, false, 1.0, 2.0);
    assert_source_stack("gt-false", GREATER_FALSE, "[Bool(false)]");
}

#[test]
fn greater_or_equal_true_halts_at_true() {
    assert_compare_is_stored_back(GREATER_OR_EQUAL_TRUE, OpCode::Clt, true, 2.0, 1.0);
    assert_source_stack("ge-true", GREATER_OR_EQUAL_TRUE, "[Bool(true)]");
}

/// Equals must be true. `Lt(2, 2)` is false, so only `Not` after `Clt` yields
/// true. A swapped `Gt` would halt at false.
#[test]
fn greater_or_equal_of_equals_halts_at_true() {
    assert_compare_is_stored_back(GREATER_OR_EQUAL_EQUAL, OpCode::Clt, true, 2.0, 2.0);
    assert_source_stack("ge-equal", GREATER_OR_EQUAL_EQUAL, "[Bool(true)]");
}

#[test]
fn greater_or_equal_false_halts_at_false() {
    assert_compare_is_stored_back(GREATER_OR_EQUAL_FALSE, OpCode::Clt, true, 1.0, 2.0);
    assert_source_stack("ge-false", GREATER_OR_EQUAL_FALSE, "[Bool(false)]");
}

/// A four-statement `a = a * b` belongs to the two-local mul-assign seal and
/// halts at 18. A third local makes five statements, which that seal declines,
/// and this seal requires a comparison.
#[test]
fn two_local_product_after_a_third_local_keeps_the_operator_refusal() {
    let source = "local a = 6\nlocal b = 3\nlocal c = 1\na = a * b\nreturn a\n";
    refuse_expr(
        source,
        "a * b",
        "binary chain operator is not addition or subtraction",
    );
}

#[test]
fn two_local_product_stays_with_the_two_local_mul_assign_seal() {
    assert_source_stack(
        "mul-assign-kept",
        "local a = 6\nlocal b = 3\na = a * b\nreturn a\n",
        "[Float(18.0)]",
    );
}

/// A four-statement `a = a / b` belongs to the two-local div-assign seal and
/// halts at 4. A third local makes five statements, which that seal declines.
#[test]
fn two_local_quotient_after_a_third_local_keeps_the_operator_refusal() {
    let source = "local a = 8\nlocal b = 2\nlocal c = 1\na = a / b\nreturn a\n";
    refuse_expr(
        source,
        "a / b",
        "binary chain operator is not addition or subtraction",
    );
}

#[test]
fn two_local_quotient_stays_with_the_two_local_div_assign_seal() {
    assert_source_stack(
        "div-assign-kept",
        "local a = 8\nlocal b = 2\na = a / b\nreturn a\n",
        "[Float(4.0)]",
    );
}

/// A four-statement `a = a % b` belongs to the two-local mod-assign seal and
/// halts at 1. A third local makes five statements, which that seal declines.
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

/// `a = b < a` is not a comparison whose left operand is the assignment
/// target. No assignment seal owns this order, so the operator refusal stays
/// and this category is not adapted.
#[test]
fn reversed_operands_keep_the_operator_refusal() {
    let source = "local a = 1\nlocal b = 2\na = b < a\nreturn a\n";
    refuse_expr(
        source,
        "b < a",
        "binary chain operator is not addition or subtraction",
    );
}

/// A comparison of one binding with itself is not two distinct locals.
#[test]
fn same_binding_keeps_the_operator_refusal() {
    let source = "local a = 1\nlocal b = 2\na = a < a\nreturn a\n";
    refuse_expr(
        source,
        "a < a",
        "binary chain operator is not addition or subtraction",
    );
}

/// A literal right operand is not the second binding.
#[test]
fn literal_operand_keeps_the_operator_refusal() {
    let source = "local a = 1\nlocal b = 2\na = a < 2\nreturn a\n";
    refuse_expr(
        source,
        "a < 2",
        "binary chain operator is not addition or subtraction",
    );
}

#[test]
fn three_operand_chain_keeps_the_chain_refusal() {
    let source = "local a = 1\nlocal b = 2\na = a < b < a\nreturn a\n";
    refuse_expr(
        source,
        "a < b < a",
        "binary chain with more than one operator",
    );
}

/// A float initialiser is a number local on the ordinary path. This seal
/// requires a canonical integer, so the comparison keeps the operator refusal.
#[test]
fn float_initialiser_keeps_the_operator_refusal() {
    let source = "local a = 1.0\nlocal b = 2\na = a < b\nreturn a\n";
    refuse_expr(
        source,
        "a < b",
        "binary chain operator is not addition or subtraction",
    );
}

/// The target class is judged before the operator, so a string local is
/// refused at the assignment name, not at the comparison.
#[test]
fn non_numeric_local_keeps_the_target_refusal() {
    let source = "local a = \"x\"\nlocal b = 2\na = a < b\nreturn a\n";
    let (start, _) = at(source, "a = a < b");
    assert_plan_refusal(
        source,
        start,
        start + 1,
        "UnsupportedTarget",
        "string locals cannot be reassigned",
    );
}

/// A const local is refused at the const name. This seal requires two
/// non-const locals, and no sibling owns a const in that position.
#[test]
fn const_local_keeps_the_const_declaration_refusal() {
    let source = "local a = 1\nconst b = 2\na = a < b\nreturn a\n";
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
/// comparison once a third local is present, so this stays an ordinary
/// refusal and is not a near miss.
#[test]
fn third_local_keeps_the_operator_refusal() {
    let source = "local a = 1\nlocal b = 2\nlocal c = 0\na = a < b\nreturn a\n";
    refuse_expr(
        source,
        "a < b",
        "binary chain operator is not addition or subtraction",
    );
}

/// Returning the right operand is not a return of the left binding.
#[test]
fn return_of_the_right_operand_keeps_the_operator_refusal() {
    let source = "local a = 1\nlocal b = 2\na = a < b\nreturn b\n";
    refuse_expr(
        source,
        "a < b",
        "binary chain operator is not addition or subtraction",
    );
}

/// An assignment whose target is the second binding is not this seal.
#[test]
fn second_binding_target_keeps_the_operator_refusal() {
    let source = "local a = 1\nlocal b = 2\nb = a < b\nreturn a\n";
    refuse_expr(
        source,
        "a < b",
        "binary chain operator is not addition or subtraction",
    );
}

/// The left operand must be the first declared binding.
#[test]
fn right_operand_declared_first_keeps_the_operator_refusal() {
    let source = "local b = 2\nlocal a = 1\na = a < b\nreturn a\n";
    refuse_expr(
        source,
        "a < b",
        "binary chain operator is not addition or subtraction",
    );
}

/// `!=` is not the `~=` spelling. It stays with the ordinary planner.
#[test]
fn bang_not_equal_keeps_the_operator_refusal() {
    let source = "local a = 1\nlocal b = 2\na = a != b\nreturn a\n";
    refuse_expr(
        source,
        "a != b",
        "binary chain operator is not addition or subtraction",
    );
}

#[test]
fn sum_stays_on_the_ordinary_path() {
    assert_source_stack(
        "sum-kept",
        "local a = 6\nlocal b = 3\na = a + b\nreturn a\n",
        "[Float(9.0)]",
    );
}

#[test]
fn difference_stays_on_the_ordinary_path() {
    assert_source_stack(
        "diff-kept",
        "local a = 6\nlocal b = 3\na = a - b\nreturn a\n",
        "[Float(3.0)]",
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
