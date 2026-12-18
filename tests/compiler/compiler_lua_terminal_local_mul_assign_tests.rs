//! A terminal assignment of one numeric chunk local times a canonical integer.
//!
//! `local x = 5; x = x * 2; return x` halts at 10. `x = 2 * x` halts at 10
//! with the literal loaded on the left. `local x = 0; x = x * 2; return x`
//! halts at 0. `x = x * 1` leaves 5 unchanged. The emitter reads the declared
//! slot and the literal, multiplies, and stores back into that same slot. It
//! does not fold the product.
//!
//! Four runtime halts: the fixture, the reversed operands, the zero case and
//! the identity factor. Each pins the bytecode projection.
//!
//! Ten plan-phase refusals. Seven listed shapes are not plan refusals of this
//! seal as written, so those categories are adapted:
//! - `x = x + 2` is an ordinary number-local add-assign and halts. The refusal
//!   keeps addition but adds a second `+`, which that path refuses.
//! - `x = x - 2` is an ordinary number-local sub-assign and halts. The refusal
//!   keeps subtraction but adds a second `-`.
//! - Assigning to a const local is a resolve error, not a plan refusal. The
//!   refusal reads the const as the factor of a different local's multiply, so
//!   the ordinary planner still refuses the const declaration.
//! - A statement after `return` in the same block is a syntax error. The
//!   refusal nests the return in `do`/`end` and places a local after that
//!   block, which parses and still is not this three-statement shape.
//! - The three-statement `x = x % 2` belongs to the mod-assign seal and halts
//!   at 1. The refusal adds an unused local, which that seal declines, and the
//!   ordinary planner still refuses `%`.
//! - The three-statement `x = x / 2` belongs to the div-assign seal and halts
//!   at 2.5. The refusal adds an unused local, which that seal declines, and
//!   the ordinary planner still refuses `/`.
//! - The four-statement `x = x * y` belongs to the two-local mul-assign seal
//!   and halts at 10. The refusal adds a third local, which that seal
//!   declines, and this seal requires one local and a literal factor.
//!
//! The other refusals are the listed shapes: a global name, a float literal
//! and a float initialiser. Spans are derived from each source's own bytes.
//!
//! The frozen empty-then chunks are declined here and stay with the ordinary
//! planner. An add-assign, a sub-assign and a literal assign stay on the
//! ordinary path and halt. `x = x * y` stays with the two-local mul-assign
//! seal. `x = x % 2` stays with the mod-assign seal. `x = x / 2` stays with
//! the div-assign seal.

use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const LITERAL_ON_LEFT: &str = "local x = 5\nx = 2 * x\nreturn x\n";
const ZERO_TIMES_TWO: &str = "local x = 0\nx = x * 2\nreturn x\n";
const TIMES_ONE: &str = "local x = 5\nx = x * 1\nreturn x\n";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-local-mul-assign.lua")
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
        "lua52-terminal-local-mul-assign-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write terminal-local-mul-assign source");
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

/// The multiply reads the declared slot and the literal in source order and
/// stores the product back into that same slot. The terminal read loads it
/// again. The folded product is not a constant when it differs from both
/// operands.
fn assert_product_is_stored_back(
    source: &str,
    initialiser: f64,
    literal: f64,
    folded: Option<f64>,
    literal_on_left: bool,
) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Mul), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Add), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Sub), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Div), 0, "{listing}");
    let index = code
        .iter()
        .position(|insn| insn.op == OpCode::Mul)
        .expect("mul");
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
    let stored = code.get(index + 1).expect("store after the multiply");
    assert_eq!(stored.op, OpCode::Stloc, "{listing}");
    let slot = slot_byte(stored);
    assert_eq!(
        slot,
        slot_byte(local_load),
        "the product must be stored back into the read slot\n{listing}"
    );
    assert!(
        code[index + 2..]
            .iter()
            .any(|insn| insn.op == OpCode::Ldloc && slot_byte(insn) == slot),
        "the return must load the same slot\n{listing}"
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
                "the product was folded into a constant\n{listing}"
            );
        }
    }
}

#[test]
fn public_cli_multiplies_local_by_literal() {
    let source = std::fs::read_to_string(fixture()).expect("fixture");
    assert_cli_stack("mul-right", &fixture(), "[Float(10.0)]");
    assert_product_is_stored_back(&source, 5.0, 2.0, Some(10.0), false);
    let compiled = compile_path(&fixture());
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Mul), 1);
}

#[test]
fn public_cli_multiplies_literal_by_local() {
    assert_source_stack("mul-left", LITERAL_ON_LEFT, "[Float(10.0)]");
    assert_product_is_stored_back(LITERAL_ON_LEFT, 5.0, 2.0, Some(10.0), true);
}

#[test]
fn zero_times_two_halts_at_zero() {
    assert_source_stack("zero", ZERO_TIMES_TWO, "[Float(0.0)]");
    assert_product_is_stored_back(ZERO_TIMES_TWO, 0.0, 2.0, None, false);
}

/// A factor of 1 must still be a multiply of the slot, not a folded skip.
#[test]
fn times_one_leaves_the_value_unchanged() {
    assert_source_stack("times-one", TIMES_ONE, "[Float(5.0)]");
    assert_product_is_stored_back(TIMES_ONE, 5.0, 1.0, None, false);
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

/// `x = x + 2` belongs to the ordinary add-assign path and halts. A second
/// add makes that path refuse the chain, and this seal requires one `*`.
#[test]
fn longer_addition_keeps_the_chain_refusal() {
    let source = "local x = 5\nx = x + 2 + 1\nreturn x\n";
    refuse_expr(
        source,
        "x + 2 + 1",
        "binary chain with more than one operator",
    );
}

#[test]
fn add_assign_stays_on_the_ordinary_path() {
    assert_source_stack(
        "add-kept",
        "local x = 5\nx = x + 2\nreturn x\n",
        "[Float(7.0)]",
    );
}

/// `x = x - 2` belongs to the ordinary sub-assign path and halts. A second
/// subtraction makes that path refuse the chain, and this seal requires `*`.
#[test]
fn longer_subtraction_keeps_the_chain_refusal() {
    let source = "local x = 5\nx = x - 2 - 1\nreturn x\n";
    refuse_expr(
        source,
        "x - 2 - 1",
        "binary chain with more than one operator",
    );
}

#[test]
fn sub_assign_stays_on_the_ordinary_path() {
    assert_source_stack(
        "sub-kept",
        "local x = 5\nx = x - 2\nreturn x\n",
        "[Float(3.0)]",
    );
}

/// The three-statement `x = x / 2` belongs to the div-assign seal and halts
/// at 2.5. An unused local makes that seal decline, and this seal requires `*`.
#[test]
fn division_after_an_extra_local_keeps_the_operator_refusal() {
    let source = "local x = 5\nlocal y = 1\nx = x / 2\nreturn x\n";
    refuse_expr(
        source,
        "x / 2",
        "binary chain operator is not addition or subtraction",
    );
}

#[test]
fn division_stays_with_the_div_assign_seal() {
    assert_source_stack(
        "div-assign-kept",
        "local x = 5\nx = x / 2\nreturn x\n",
        "[Float(2.5)]",
    );
}

/// The three-statement `x = x % 2` belongs to the mod-assign seal and halts
/// at 1. An unused local makes that seal decline, and this seal requires `*`.
#[test]
fn modulo_after_an_extra_local_keeps_the_operator_refusal() {
    let source = "local x = 5\nlocal y = 1\nx = x % 2\nreturn x\n";
    refuse_expr(
        source,
        "x % 2",
        "binary chain operator is not addition or subtraction",
    );
}

#[test]
fn modulo_stays_with_the_mod_assign_seal() {
    assert_source_stack(
        "mod-assign-kept",
        "local x = 5\nx = x % 2\nreturn x\n",
        "[Float(1.0)]",
    );
}

/// The operator is judged before the operand class, so a global factor is
/// refused at the chain, not at the name.
#[test]
fn global_name_keeps_the_operator_refusal() {
    let source = "local x = 5\nx = y * 2\nreturn x\n";
    refuse_expr(
        source,
        "y * 2",
        "binary chain operator is not addition or subtraction",
    );
}

/// Assigning the const is a resolve error. Reading it as the factor of a
/// different local keeps the plan refusal at the const name.
#[test]
fn const_local_keeps_the_const_declaration_refusal() {
    let source = "const x = 5\nlocal y = 1\ny = y * x\nreturn y\n";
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
fn float_literal_keeps_the_operator_refusal() {
    let source = "local x = 5\nx = x * 2.5\nreturn x\n";
    refuse_expr(
        source,
        "x * 2.5",
        "binary chain operator is not addition or subtraction",
    );
}

/// A float initialiser is a number local on the ordinary path. This seal
/// requires a canonical integer, so the multiply keeps the operator refusal.
#[test]
fn float_initialiser_keeps_the_operator_refusal() {
    let source = "local x = 5.0\nx = x * 2\nreturn x\n";
    refuse_expr(
        source,
        "x * 2",
        "binary chain operator is not addition or subtraction",
    );
}

/// The four-statement `x = x * y` belongs to the two-local mul-assign seal and
/// halts at 10. A third local makes that seal decline, and this seal requires
/// one local and a literal factor.
#[test]
fn two_locals_after_a_third_local_keep_the_operator_refusal() {
    let source = "local x = 5\nlocal y = 2\nlocal z = 1\nx = x * y\nreturn x\n";
    refuse_expr(
        source,
        "x * y",
        "binary chain operator is not addition or subtraction",
    );
}

#[test]
fn two_locals_stay_with_the_two_local_mul_assign_seal() {
    assert_source_stack(
        "two-local-mul-kept",
        "local x = 5\nlocal y = 2\nx = x * y\nreturn x\n",
        "[Float(10.0)]",
    );
}

#[test]
fn two_local_product_stays_with_the_return_product_seal() {
    assert_source_stack(
        "product-kept",
        "local x = 5\nlocal y = 2\nreturn x * y\n",
        "[Float(10.0)]",
    );
}

/// A statement after `return` in the same block does not parse. Nesting the
/// return and placing a local after that block is the plan-phase near miss.
#[test]
fn trailing_statement_after_the_return_keeps_the_operator_refusal() {
    let source = "local x = 5\nx = x * 2\ndo\n  return x\nend\nlocal y = 1\n";
    refuse_expr(
        source,
        "x * 2",
        "binary chain operator is not addition or subtraction",
    );
}

#[test]
fn literal_assign_stays_on_the_ordinary_path() {
    assert_source_stack(
        "literal-kept",
        "local x = 5\nx = 7\nreturn x\n",
        "[Float(7.0)]",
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
