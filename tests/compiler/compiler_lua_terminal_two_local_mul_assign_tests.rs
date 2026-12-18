//! A terminal assignment of one numeric local's product with another.
//!
//! `local a = 6; local b = 3; a = a * b; return a` halts at 18. `local a = 7;
//! local b = 5; a = a * b; return a` halts at 35. `local a = 0; local b = 0;
//! a = a * b; return a` halts at 0. `local a = 1; local b = 1; a = a * b;
//! return a` halts at 1. The emitter loads the left slot and then the right
//! slot, applies one `Mul`, stores the product back into the left slot, and
//! the last statement reads that slot. It does not fold.
//!
//! Four runtime halts: the fixture, seven times five, zero times zero, and
//! one times one. Each pins the bytecode projection. Zero pins that the
//! product 0 is not a third copy of the declared 0. One pins the same for 1.
//! Three former refusal pins are the same shape and now halt: eight times two
//! at 16, seven times three at 21, and `local x = 5` / `local y = 2` /
//! `x = x * y` / `return x` at 10.
//!
//! Ten plan-phase refusals. Four listed shapes belong to a sibling seal, so
//! those refusals are near misses that sibling declines. Each of those
//! categories is also split: the unadapted source is a sibling halt, and the
//! refusal keeps the offending expression as the pinned span.
//! - `a = a * a` stays with the self-mul-assign seal, which requires one `*`
//!   of one name with itself in a three-statement chunk, and halts at 25 for
//!   a five initialiser. The refusal adds an unused local, which that seal
//!   declines, and the two operands are the same binding.
//! - `a = a * 2` stays with the mul-assign seal, which requires one `*` of one
//!   name and one canonical integer in a three-statement chunk, and halts at
//!   10. The refusal adds an unused local, which that seal declines, and one
//!   operand is a literal.
//! - `return a * b` stays with the return-product seal, which requires one `*`
//!   of two names in a three-statement return and no assignment, and halts at
//!   18. The refusal adds a third local, which that seal declines, and this
//!   seal requires an assignment.
//! - `a = a / b` stays with the two-local div-assign seal, which requires one
//!   `/` of the first binding by the second in a four-statement chunk, and
//!   halts at 4 for eight and two. The refusal adds a third local, which that
//!   seal declines, and this seal requires `*`.
//!
//! The other six are not adapted. No sibling owns them, so they stay ordinary
//! refusals and are not near misses:
//! - `a = b * a` is the operands reversed. Finite multiplication is
//!   commutative, but no assignment seal owns a product whose left operand is
//!   the second binding.
//! - `a = a ^ b` is a power of two distinct locals. No assignment seal owns
//!   `^`.
//! - a three-operand chain, a float initialiser, a non-numeric local and a
//!   const factor. The product seals require one `*` of two distinct names, or
//!   of one name with itself, or of one name and a canonical integer. A
//!   three-operand chain is none of those. A float initialiser is not a
//!   canonical integer. A string target is refused at the assignment name. A
//!   const declaration is refused at the const name.
//!
//! Spans are derived from each source's own bytes.
//!
//! A five-statement `a = a * b`, a return of the right operand, an assignment
//! whose target is the second binding, and the right operand declared first
//! are extra ordinary-path controls, not part of those ten and not near
//! misses. No seal owns a two-distinct-local product once a third local is
//! present, and no seal owns those other three shapes. A sum and a difference
//! of the two locals stay on the ordinary path and halt. `a = a % b` stays
//! with the two-local mod-assign seal and is not one of those ten. The frozen
//! empty-then chunks are declined in a separate structural test and stay with
//! the ordinary planner. That test is not an eleventh refusal category.
//!
use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const SEVEN_TIMES_FIVE: &str = "local a = 7\nlocal b = 5\na = a * b\nreturn a\n";
const ZERO_TIMES_ZERO: &str = "local a = 0\nlocal b = 0\na = a * b\nreturn a\n";
const ONE_TIMES_ONE: &str = "local a = 1\nlocal b = 1\na = a * b\nreturn a\n";
const EIGHT_TIMES_TWO: &str = "local a = 8\nlocal b = 2\na = a * b\nreturn a\n";
const SEVEN_TIMES_THREE: &str = "local a = 7\nlocal b = 3\na = a * b\nreturn a\n";
const FIVE_TIMES_TWO: &str = "local x = 5\nlocal y = 2\nx = x * y\nreturn x\n";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-two-local-mul-assign.lua")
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
        "lua52-terminal-two-local-mul-assign-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write terminal-two-local-mul-assign source");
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

/// The multiply loads the left slot and then the right slot, and stores the
/// product back into the left slot. The terminal read loads that same slot. A
/// folded product is not a constant when it differs from both operands. When
/// the product equals an operand, that constant appears only as the two
/// declarations, not as a third folded copy.
fn assert_product_is_stored_back(source: &str, left: f64, right: f64, folded: f64) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Mul), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Add), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Sub), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Div), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Mod), 0, "{listing}");
    assert_eq!(
        count(&code, OpCode::Ldloc),
        3,
        "two operand loads plus the terminal read\n{listing}"
    );
    let index = code
        .iter()
        .position(|insn| insn.op == OpCode::Mul)
        .expect("mul");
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
    let stored = code.get(index + 1).expect("store after the multiply");
    assert_eq!(stored.op, OpCode::Stloc, "{listing}");
    assert_eq!(
        slot_byte(stored),
        left_slot,
        "the product must be stored back into the left slot\n{listing}"
    );
    assert!(
        code[index + 2..]
            .iter()
            .any(|insn| insn.op == OpCode::Ldloc && slot_byte(insn) == left_slot),
        "the return must load the left slot\n{listing}"
    );
    assert!(
        code.iter()
            .filter(|insn| insn.op == OpCode::Ldloc)
            .all(|insn| {
                let slot = slot_byte(insn);
                slot == left_slot || slot == right_slot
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
        if let Value::Float(bits) = value {
            assert!(
                bits.is_finite(),
                "the product was folded into a non-finite constant\n{listing}"
            );
            if bits == left {
                left_constants += 1;
            }
            if bits == right {
                right_constants += 1;
            }
        }
        if folded != left && folded != right {
            assert_ne!(
                value,
                Value::Float(folded),
                "the product was folded into a constant\n{listing}"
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
            "the left literal must not be repeated as a fold\n{listing}"
        );
        assert_eq!(
            right_constants, 1,
            "the right literal must not be repeated as a fold\n{listing}"
        );
    }
}

#[test]
fn public_cli_takes_the_product_of_the_fixture() {
    let source = std::fs::read_to_string(fixture()).expect("fixture");
    assert_cli_stack("two-local-mul-assign", &fixture(), "[Float(18.0)]");
    assert_product_is_stored_back(&source, 6.0, 3.0, 18.0);
    let compiled = compile_path(&fixture());
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Mul), 1);
}

#[test]
fn public_cli_takes_seven_times_five() {
    assert_source_stack("seven-five", SEVEN_TIMES_FIVE, "[Float(35.0)]");
    assert_product_is_stored_back(SEVEN_TIMES_FIVE, 7.0, 5.0, 35.0);
}

#[test]
fn public_cli_takes_zero_times_zero() {
    assert_source_stack("zero", ZERO_TIMES_ZERO, "[Float(0.0)]");
    assert_product_is_stored_back(ZERO_TIMES_ZERO, 0.0, 0.0, 0.0);
}

#[test]
fn public_cli_takes_one_times_one() {
    assert_source_stack("one", ONE_TIMES_ONE, "[Float(1.0)]");
    assert_product_is_stored_back(ONE_TIMES_ONE, 1.0, 1.0, 1.0);
}

/// The four-statement form pinned by the two-local div-assign test is this
/// shape. Eight times two halts at 16 and is not folded.
#[test]
fn public_cli_takes_eight_times_two() {
    assert_source_stack("eight-two", EIGHT_TIMES_TWO, "[Float(16.0)]");
    assert_product_is_stored_back(EIGHT_TIMES_TWO, 8.0, 2.0, 16.0);
}

/// The four-statement form pinned by the two-local mod-assign test is this
/// shape. Seven times three halts at 21 and is not folded.
#[test]
fn public_cli_takes_seven_times_three() {
    assert_source_stack("seven-three", SEVEN_TIMES_THREE, "[Float(21.0)]");
    assert_product_is_stored_back(SEVEN_TIMES_THREE, 7.0, 3.0, 21.0);
}

/// The four-statement form pinned by the self-mul-assign and mul-assign tests
/// is this shape. Five times two halts at 10 and is not folded.
#[test]
fn public_cli_takes_five_times_two() {
    assert_source_stack("five-two", FIVE_TIMES_TWO, "[Float(10.0)]");
    assert_product_is_stored_back(FIVE_TIMES_TWO, 5.0, 2.0, 10.0);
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

/// A three-statement `a = a * a` belongs to the self-mul-assign seal and
/// halts at 25. An unused local makes that seal decline, and the two operands
/// are not two distinct bindings.
#[test]
fn self_product_after_an_unused_local_keeps_the_operator_refusal() {
    let source = "local a = 5\nlocal b = 1\na = a * a\nreturn a\n";
    refuse_expr(
        source,
        "a * a",
        "binary chain operator is not addition or subtraction",
    );
}

#[test]
fn self_product_stays_with_the_self_mul_assign_seal() {
    assert_source_stack(
        "self-mul-kept",
        "local a = 5\na = a * a\nreturn a\n",
        "[Float(25.0)]",
    );
}

/// A three-statement `a = a * 2` belongs to the mul-assign seal and halts at
/// 10. An unused local makes that seal decline, and one operand is a literal.
#[test]
fn literal_factor_after_an_unused_local_keeps_the_operator_refusal() {
    let source = "local a = 5\nlocal b = 1\na = a * 2\nreturn a\n";
    refuse_expr(
        source,
        "a * 2",
        "binary chain operator is not addition or subtraction",
    );
}

#[test]
fn literal_factor_stays_with_the_mul_assign_seal() {
    assert_source_stack(
        "mul-assign-kept",
        "local a = 5\na = a * 2\nreturn a\n",
        "[Float(10.0)]",
    );
}

/// A three-statement `return a * b` belongs to the return-product seal and
/// halts at 18. A third local makes four statements, which that seal declines,
/// and this seal requires an assignment.
#[test]
fn two_local_return_after_a_third_local_keeps_the_non_call_refusal() {
    let source = "local a = 6\nlocal b = 3\nlocal c = 1\nreturn a * b\n";
    refuse_expr(source, "a * b", "non-call return value");
}

#[test]
fn two_local_return_stays_with_the_return_product_seal() {
    assert_source_stack(
        "return-mul-kept",
        "local a = 6\nlocal b = 3\nreturn a * b\n",
        "[Float(18.0)]",
    );
}

/// A four-statement `a = a / b` belongs to the two-local div-assign seal and
/// halts at 4. A third local makes five statements, which that seal declines,
/// and this seal requires `*`.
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

/// `a = b * a` is not the product of the first binding and the second.
/// Finite multiplication is commutative, and no assignment seal owns this
/// order, so the operator refusal stays and this category is not adapted.
#[test]
fn reversed_operands_keep_the_operator_refusal() {
    let source = "local a = 6\nlocal b = 3\na = b * a\nreturn a\n";
    refuse_expr(
        source,
        "b * a",
        "binary chain operator is not addition or subtraction",
    );
}

/// A power of two distinct locals is not this seal. No assignment seal owns
/// `^`, so the right-associative refusal stays and this category is not
/// adapted.
#[test]
fn power_of_two_locals_keeps_the_right_associative_refusal() {
    let source = "local a = 6\nlocal b = 3\na = a ^ b\nreturn a\n";
    refuse_expr(source, "a ^ b", "right-associative binary operator");
}

#[test]
fn three_operand_chain_keeps_the_chain_refusal() {
    let source = "local a = 6\nlocal b = 3\na = a * b * a\nreturn a\n";
    refuse_expr(
        source,
        "a * b * a",
        "binary chain with more than one operator",
    );
}

/// A float initialiser is a number local on the ordinary path. This seal
/// requires a canonical integer, so the multiply keeps the operator refusal.
#[test]
fn float_initialiser_keeps_the_operator_refusal() {
    let source = "local a = 6.0\nlocal b = 3\na = a * b\nreturn a\n";
    refuse_expr(
        source,
        "a * b",
        "binary chain operator is not addition or subtraction",
    );
}

/// The target class is judged before the operator, so a string local is
/// refused at the assignment name, not at the product.
#[test]
fn non_numeric_local_keeps_the_target_refusal() {
    let source = "local a = \"x\"\nlocal b = 3\na = a * b\nreturn a\n";
    let (start, _) = at(source, "a = a * b");
    assert_plan_refusal(
        source,
        start,
        start + 1,
        "UnsupportedTarget",
        "string locals cannot be reassigned",
    );
}

/// A const factor is refused at the const name. This seal requires two
/// non-const locals, and no sibling owns a const in that position.
#[test]
fn const_factor_keeps_the_const_declaration_refusal() {
    let source = "local a = 6\nconst b = 3\na = a * b\nreturn a\n";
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
/// product once a third local is present, so this stays an ordinary refusal
/// and is not a near miss.
#[test]
fn third_local_keeps_the_operator_refusal() {
    let source = "local a = 6\nlocal b = 3\nlocal c = 1\na = a * b\nreturn a\n";
    refuse_expr(
        source,
        "a * b",
        "binary chain operator is not addition or subtraction",
    );
}

/// Returning the right operand is not a return of the left binding. No
/// sibling owns that shape, so the operator refusal stays and this is not a
/// near miss.
#[test]
fn return_of_the_right_operand_keeps_the_operator_refusal() {
    let source = "local a = 6\nlocal b = 3\na = a * b\nreturn b\n";
    refuse_expr(
        source,
        "a * b",
        "binary chain operator is not addition or subtraction",
    );
}

/// An assignment whose target is the second binding is not this seal. No
/// sibling owns that shape, so the operator refusal stays and this is not a
/// near miss.
#[test]
fn second_binding_target_keeps_the_operator_refusal() {
    let source = "local a = 6\nlocal b = 3\nb = a * b\nreturn a\n";
    refuse_expr(
        source,
        "a * b",
        "binary chain operator is not addition or subtraction",
    );
}

/// The left operand must be the first declared binding. Declaring the right
/// operand first is a different chunk, and no sibling owns it.
#[test]
fn right_operand_declared_first_keeps_the_operator_refusal() {
    let source = "local b = 3\nlocal a = 6\na = a * b\nreturn a\n";
    refuse_expr(
        source,
        "a * b",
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

/// A four-statement `a = a % b` belongs to the two-local mod-assign seal and
/// halts at 1. It is not one of the ten refusal categories.
#[test]
fn two_local_remainder_stays_with_the_two_local_mod_assign_seal() {
    assert_source_stack(
        "mod-assign-kept",
        "local a = 7\nlocal b = 3\na = a % b\nreturn a\n",
        "[Float(1.0)]",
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
