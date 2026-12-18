//! A terminal assignment of one numeric chunk local modulo a canonical integer.
//!
//! `local x = 5; x = x % 2; return x` halts at 1. `local x = 7; x = x % 3`
//! halts at 1. `local x = 0; x = x % 2` halts at 0. `local x = 5; x = x % 0`
//! halts at NaN: Core float `Mod` does not trap. The emitter loads the declared
//! slot and then the literal, applies modulo of that load over the literal, and
//! stores the remainder back into the same slot. It does not fold the remainder.
//!
//! The literal is the divisor, so it is the right operand. `x = 2 % x` is a
//! different remainder: modulo is not commutative, and that source makes the
//! literal the dividend. This seal refuses it. The use pin stays three
//! (assignment target, left operand, returned name). Four uses is the
//! self-remainder assignment, which requires both operands to be the binding.
//!
//! Four runtime halts: the fixture, seven modulo three, zero, and the zero
//! divisor. Each pins the bytecode projection.
//!
//! Ten plan-phase refusals. Six listed shapes are not plan refusals of this
//! seal as written, so those categories are adapted:
//! - `x = x % x` belongs to the self-rem-assign seal and halts at 0. The
//!   refusal adds an unused local, which that seal declines, and the ordinary
//!   planner still refuses `%`.
//! - `x = x * 2` belongs to the mul-assign seal and halts at 10. The refusal
//!   adds an unused local, which that seal declines, and the ordinary planner
//!   still refuses `*`.
//! - `x = x + 1` is an ordinary number-local add-assign and halts at 6. The
//!   refusal keeps addition but adds a second `+`, which that path refuses.
//! - Assigning to a const local is a resolve error, not a plan refusal. The
//!   refusal reads the const as the divisor of a different local, so the
//!   ordinary planner still refuses the const declaration.
//! - The three-statement `x = x / 2` belongs to the div-assign seal and halts
//!   at 2.5. The refusal adds an unused local, which that seal declines, and
//!   the ordinary planner still refuses `/`.
//! - The four-statement `x = x % y` belongs to the two-local mod-assign seal
//!   and halts at 1. The refusal adds a third local, which that seal declines,
//!   and the ordinary planner still refuses `%`.
//!
//! The other four are the listed shapes and are not adapted. No sibling seal
//! owns them: a three-operand chain, a float literal divisor, a float
//! initialiser and a non-numeric local. Spans are derived from each source's
//! own bytes.
//!
//! `x = 2 % x` is an extra ordinary-path control, not one of those ten. The
//! frozen empty-then chunks are declined here and stay with the ordinary
//! planner. `x = x % x` stays with the self-rem-assign seal. `x = x / x` stays
//! with the self-div-assign seal. `x = x * 2` stays with the mul-assign seal.
//! `x = x / 2` stays with the div-assign seal. `x = x + 1` stays the ordinary
//! add-assign.
//! `return x % 2` stays with the local-mod-literal seal.
//!
use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const SEVEN_MOD_THREE: &str = "local x = 7\nx = x % 3\nreturn x\n";
const ZERO_MOD_TWO: &str = "local x = 0\nx = x % 2\nreturn x\n";
const ZERO_DIVISOR: &str = "local x = 5\nx = x % 0\nreturn x\n";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-local-mod-literal-assign.lua")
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
        "lua52-terminal-local-mod-assign-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write terminal-local-mod-assign source");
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

/// The modulo loads the declared slot and then the literal, and stores the
/// remainder back into that same slot. The terminal read loads that slot
/// again. A folded remainder is not a constant when it differs from both
/// operands. A NaN constant would be a folded zero-divisor remainder.
fn assert_remainder_is_stored_back(
    source: &str,
    initialiser: f64,
    literal: f64,
    folded: Option<f64>,
) {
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
        2,
        "one operand load plus the terminal read\n{listing}"
    );
    let index = code
        .iter()
        .position(|insn| insn.op == OpCode::Mod)
        .expect("mod");
    assert!(index >= 2, "{listing}");
    let (local_load, literal_load) = (&code[index - 2], &code[index - 1]);
    assert_eq!(local_load.op, OpCode::Ldloc, "{listing}");
    assert_eq!(literal_load.op, OpCode::Ldc, "{listing}");
    assert_eq!(
        constant(&compiled.program, literal_load),
        Value::Float(literal),
        "{listing}"
    );
    let slot = slot_byte(local_load);
    let stored = code.get(index + 1).expect("store after the modulo");
    assert_eq!(stored.op, OpCode::Stloc, "{listing}");
    assert_eq!(
        slot_byte(stored),
        slot,
        "the remainder must be stored back into the read slot\n{listing}"
    );
    assert!(
        code[index + 2..]
            .iter()
            .any(|insn| insn.op == OpCode::Ldloc && slot_byte(insn) == slot),
        "the return must load the same slot\n{listing}"
    );
    assert!(
        code.iter()
            .filter(|insn| insn.op == OpCode::Ldloc)
            .all(|insn| slot_byte(insn) == slot),
        "every load must be the declared slot\n{listing}"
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
        declared.contains(&(slot, Value::Float(initialiser))),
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
    for insn in code.iter().filter(|insn| insn.op == OpCode::Ldc) {
        if let Value::Float(bits) = constant(&compiled.program, insn) {
            assert!(
                !bits.is_nan(),
                "the remainder was folded into NaN\n{listing}"
            );
        }
    }
}

#[test]
fn public_cli_takes_the_remainder_of_the_fixture() {
    let source = std::fs::read_to_string(fixture()).expect("fixture");
    assert_cli_stack("mod-right", &fixture(), "[Float(1.0)]");
    assert_remainder_is_stored_back(&source, 5.0, 2.0, Some(1.0));
    let compiled = compile_path(&fixture());
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Mod), 1);
}

#[test]
fn seven_modulo_three_halts_at_one() {
    assert_source_stack("seven", SEVEN_MOD_THREE, "[Float(1.0)]");
    assert_remainder_is_stored_back(SEVEN_MOD_THREE, 7.0, 3.0, Some(1.0));
}

#[test]
fn zero_modulo_two_halts_at_zero() {
    assert_source_stack("zero", ZERO_MOD_TWO, "[Float(0.0)]");
    assert_remainder_is_stored_back(ZERO_MOD_TWO, 0.0, 2.0, None);
}

#[test]
fn zero_divisor_halts_at_nan() {
    assert_source_stack("zero-divisor", ZERO_DIVISOR, "[Float(NaN)]");
    assert_remainder_is_stored_back(ZERO_DIVISOR, 5.0, 0.0, None);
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

/// `x = x % x` belongs to the self-rem-assign seal and halts. An unused local
/// makes that seal decline, and this seal requires one literal operand.
#[test]
fn self_remainder_after_an_extra_local_keeps_the_operator_refusal() {
    let source = "local x = 5\nlocal y = 1\nx = x % x\nreturn x\n";
    refuse_expr(
        source,
        "x % x",
        "binary chain operator is not addition or subtraction",
    );
}

#[test]
fn self_remainder_stays_with_the_self_rem_assign_seal() {
    assert_source_stack(
        "self-rem-kept",
        "local x = 5\nx = x % x\nreturn x\n",
        "[Float(0.0)]",
    );
}

/// `x = x * 2` belongs to the mul-assign seal and halts. An unused local makes
/// that seal decline, and this seal requires `%`.
#[test]
fn product_after_an_extra_local_keeps_the_operator_refusal() {
    let source = "local x = 5\nlocal y = 1\nx = x * 2\nreturn x\n";
    refuse_expr(
        source,
        "x * 2",
        "binary chain operator is not addition or subtraction",
    );
}

#[test]
fn product_stays_with_the_mul_assign_seal() {
    assert_source_stack(
        "mul-assign-kept",
        "local x = 5\nx = x * 2\nreturn x\n",
        "[Float(10.0)]",
    );
}

/// The three-statement `x = x / 2` belongs to the div-assign seal and halts
/// at 2.5. An unused local makes that seal decline, and this seal requires `%`.
#[test]
fn quotient_after_an_extra_local_keeps_the_operator_refusal() {
    let source = "local x = 5\nlocal y = 1\nx = x / 2\nreturn x\n";
    refuse_expr(
        source,
        "x / 2",
        "binary chain operator is not addition or subtraction",
    );
}

#[test]
fn quotient_stays_with_the_div_assign_seal() {
    assert_source_stack(
        "div-assign-kept",
        "local x = 5\nx = x / 2\nreturn x\n",
        "[Float(2.5)]",
    );
}

/// `x = x + 1` is an ordinary add-assign and halts. A second add makes that
/// path refuse the chain, and this seal requires `%`.
#[test]
fn longer_sum_keeps_the_chain_refusal() {
    let source = "local x = 5\nx = x + 1 + 1\nreturn x\n";
    refuse_expr(
        source,
        "x + 1 + 1",
        "binary chain with more than one operator",
    );
}

#[test]
fn add_assign_stays_on_the_ordinary_path() {
    assert_source_stack(
        "add-kept",
        "local x = 5\nx = x + 1\nreturn x\n",
        "[Float(6.0)]",
    );
}

/// The four-statement `x = x % y` belongs to the two-local mod-assign seal
/// and halts at 1. A third local makes that seal decline, and this seal
/// requires one literal operand.
#[test]
fn two_distinct_locals_after_an_extra_local_keep_the_operator_refusal() {
    let source = "local x = 5\nlocal y = 2\nlocal z = 1\nx = x % y\nreturn x\n";
    refuse_expr(
        source,
        "x % y",
        "binary chain operator is not addition or subtraction",
    );
}

#[test]
fn two_local_remainder_stays_with_the_two_local_mod_assign_seal() {
    assert_source_stack(
        "two-local-mod-assign-kept",
        "local x = 5\nlocal y = 2\nx = x % y\nreturn x\n",
        "[Float(1.0)]",
    );
}

#[test]
fn three_operand_chain_keeps_the_chain_refusal() {
    let source = "local x = 5\nx = x % 2 % 3\nreturn x\n";
    refuse_expr(
        source,
        "x % 2 % 3",
        "binary chain with more than one operator",
    );
}

/// The operator is judged before the operand class, so a float divisor is
/// refused at the chain, not at the literal.
#[test]
fn float_literal_divisor_keeps_the_operator_refusal() {
    let source = "local x = 5\nx = x % 2.5\nreturn x\n";
    refuse_expr(
        source,
        "x % 2.5",
        "binary chain operator is not addition or subtraction",
    );
}

/// Assigning the const is a resolve error. Reading it as the divisor of a
/// different local keeps the plan refusal at the const name.
#[test]
fn const_local_keeps_the_const_declaration_refusal() {
    let source = "const x = 5\nlocal y = 1\ny = y % x\nreturn y\n";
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

/// A float initialiser is a number local on the ordinary path. This seal
/// requires a canonical integer, so the modulo keeps the operator refusal.
#[test]
fn float_initialiser_keeps_the_operator_refusal() {
    let source = "local x = 5.0\nx = x % 2\nreturn x\n";
    refuse_expr(
        source,
        "x % 2",
        "binary chain operator is not addition or subtraction",
    );
}

/// The target class is judged before the operator, so a string local is
/// refused at the assignment name, not at the remainder.
#[test]
fn non_numeric_local_keeps_the_target_refusal() {
    let source = "local x = \"a\"\nx = x % 2\nreturn x\n";
    let (start, _) = at(source, "x = x % 2");
    assert_plan_refusal(
        source,
        start,
        start + 1,
        "UnsupportedTarget",
        "string locals cannot be reassigned",
    );
}

/// `x = 2 % x` is not the remainder of the binding over the literal. Modulo is
/// not commutative, so this order stays an ordinary refusal.
#[test]
fn literal_on_the_left_keeps_the_operator_refusal() {
    let source = "local x = 5\nx = 2 % x\nreturn x\n";
    refuse_expr(
        source,
        "2 % x",
        "binary chain operator is not addition or subtraction",
    );
}

#[test]
fn return_mod_literal_stays_with_the_local_mod_literal_seal() {
    assert_source_stack(
        "return-mod-kept",
        "local x = 5\nreturn x % 2\n",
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
