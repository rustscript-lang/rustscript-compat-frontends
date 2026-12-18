//! A terminal parenthesised copy of one numeric chunk local, stored back.
//!
//! `local x = 5` / `x = (x)` / `return x` halts at 5. A zero initialiser
//! halts at 0. `local x = 2` halts at 2. The parentheses are an `Expr::Paren`
//! around an `Expr::Name`, not a call. The emitter copies one load of the
//! declared slot back into that same slot through `Expr::Var`, not
//! `Expr::MoveVar`, and does not fold. The fixture pins that bytecode: one
//! `Ldloc` of the declared slot and one `Stloc` back into that slot, then a
//! later `Ldloc` of that same slot. No arithmetic is emitted.
//!
//! Three runtime halts: the fixture, zero, and two. Each pins the copy stored
//! back, so a folded skip of the load cannot satisfy the bytecode.
//!
//! Ten plan-phase refusals, spans derived from each source's own bytes. One
//! of the ten is adapted: assigning to a const local is a resolve error, so
//! the refusal reads the const as the operand of a different local. The other
//! nine were not adapted. A float initialiser, a second local, a
//! parenthesised sum, a parenthesised difference, a parenthesised literal, a
//! parenthesised string, a double pair and an extra `do` block keep the
//! compound-expression refusal. A string local is refused at the assignment
//! name.
//!
//! `return (x)` stays the parenthesised-return seal and `x = -x` stays the
//! neg-assign seal. Those checks are not extra refusal categories. The frozen
//! empty-then chunks are declined in a separate structural test and stay with
//! the ordinary planner. That test is not a refusal category.
//!
use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const ZERO: &str = "local x = 0\nx = (x)\nreturn x\n";
const TWO: &str = "local x = 2\nx = (x)\nreturn x\n";
const COMPOUND: &str =
    "number local assignment value must be a decimal number literal, not a compound expression";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-local-paren-assign.lua")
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
        "lua52-terminal-local-paren-assign-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write paren-assign source");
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

/// One load of the declared slot, stored back into that slot. The chunk
/// result loads that same slot. `Expr::MoveVar` would be a detach call.
fn assert_copy_stored_back(source: &str, initialiser: f64) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert!(
        compiled.program.imports.is_empty(),
        "parentheses became a host call\n{listing}"
    );
    assert_eq!(count(&code, OpCode::Call), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Sub), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Neg), 0, "{listing}");
    let ops: Vec<OpCode> = code.iter().map(|insn| insn.op).collect();
    assert_eq!(
        ops,
        vec![
            OpCode::Ldc,
            OpCode::Stloc,
            OpCode::Ldloc,
            OpCode::Stloc,
            OpCode::Ldloc,
            OpCode::Ldc,
            OpCode::Stloc,
            OpCode::Ret,
        ],
        "{listing}"
    );
    let local_slot = slot_byte(&code[1]);
    assert_eq!(slot_byte(&code[2]), local_slot, "{listing}");
    assert_eq!(
        slot_byte(&code[3]),
        local_slot,
        "the copy must be stored back into the declared slot\n{listing}"
    );
    assert_eq!(slot_byte(&code[6]), local_slot, "{listing}");
    assert_eq!(
        constant(&compiled.program, &code[0]),
        Value::Float(initialiser),
        "{listing}"
    );
    assert_eq!(
        compiled
            .program
            .constants
            .iter()
            .filter(|value| matches!(value, Value::Float(_)))
            .count(),
        1,
        "the copy was folded into another float constant\n{listing}"
    );
}

#[test]
fn public_cli_copies_the_fixture() {
    let source = std::fs::read_to_string(fixture()).expect("fixture");
    assert_cli_stack("fixture", &fixture(), "[Float(5.0)]");
    assert_copy_stored_back(&source, 5.0);
}

#[test]
fn public_cli_copies_zero() {
    assert_source_stack("zero", ZERO, "[Float(0.0)]");
    assert_copy_stored_back(ZERO, 0.0);
}

#[test]
fn public_cli_copies_two() {
    assert_source_stack("two", TWO, "[Float(2.0)]");
    assert_copy_stored_back(TWO, 2.0);
}

#[test]
fn parenthesised_return_stays_with_the_parenthesised_seal() {
    assert_source_stack("kept-paren", "local x = 5\nreturn (x)\n", "[Float(5.0)]");
}

#[test]
fn unary_assign_stays_with_the_neg_assign_seal() {
    assert_source_stack(
        "kept-neg",
        "local x = 5\nx = -x\nreturn x\n",
        "[Float(-5.0)]",
    );
}

#[test]
fn float_initialiser_keeps_the_compound_refusal() {
    refuse_expr("local x = 5.0\nx = (x)\nreturn x\n", "(x)", COMPOUND);
}

#[test]
fn non_numeric_local_keeps_the_target_refusal() {
    let source = "local x = \"a\"\nx = (x)\nreturn x\n";
    let (start, _) = at(source, "x = (x)");
    assert_plan_refusal(
        source,
        start,
        start + 1,
        "UnsupportedTarget",
        "string locals cannot be reassigned",
    );
}

/// Assigning the const is a resolve error. Reading it inside parentheses as
/// the value of a different local keeps the plan refusal at the const name.
#[test]
fn const_local_keeps_the_const_declaration_refusal() {
    let source = "const x = 5\nlocal y = 1\ny = (x)\nreturn y\n";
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
fn second_local_keeps_the_compound_refusal() {
    refuse_expr(
        "local y = 1\nlocal x = 5\nx = (x)\nreturn x\n",
        "(x)",
        COMPOUND,
    );
}

#[test]
fn parenthesised_sum_keeps_the_compound_refusal() {
    refuse_expr("local x = 5\nx = (x + x)\nreturn x\n", "(x + x)", COMPOUND);
}

#[test]
fn parenthesised_difference_keeps_the_compound_refusal() {
    refuse_expr("local x = 5\nx = (x - x)\nreturn x\n", "(x - x)", COMPOUND);
}

#[test]
fn parenthesised_literal_keeps_the_compound_refusal() {
    refuse_expr("local x = 5\nx = (5)\nreturn x\n", "(5)", COMPOUND);
}

#[test]
fn parenthesised_string_keeps_the_compound_refusal() {
    refuse_expr("local x = 5\nx = (\"a\")\nreturn x\n", "(\"a\")", COMPOUND);
}

#[test]
fn double_parentheses_keep_the_compound_refusal() {
    refuse_expr("local x = 5\nx = ((x))\nreturn x\n", "((x))", COMPOUND);
}

#[test]
fn extra_do_block_keeps_the_compound_refusal() {
    refuse_expr("local x = 5\ndo end\nx = (x)\nreturn x\n", "(x)", COMPOUND);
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
    let error = refusal(source);
    let line_start = source[..start]
        .rfind('\n')
        .map(|index| index + 1)
        .unwrap_or(0);
    let line_end = source[start..]
        .find('\n')
        .map(|index| start + index)
        .unwrap_or(source.len());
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
