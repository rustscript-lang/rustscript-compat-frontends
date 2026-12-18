//! A terminal return of one numeric chunk local wrapped in parentheses.
//!
//! `local x = 5; return (x)` halts at 5. `local x = 0` halts at 0. `local x
//! = 2` halts at 2. The parentheses are an `Expr::Paren` around the name, not
//! a call. The emitter reads the declared slot once into a fresh return slot
//! and does not fold. The fixture pins that bytecode: one `Ldloc` of the
//! local slot, one `Stloc` of a different return slot, a later `Ldloc` of
//! that return slot, the initialiser as the only float constant, and no call.
//!
//! Three runtime halts: the fixture, zero, and two. Each pins the copy, so a
//! folded 5, 0 or 2 cannot satisfy the load.
//!
//! Ten plan-phase refusals. The unary-minus pin was rewritten: the two-statement
//! `local x = 5` / `return -x` is now the negated-local seal, so this pin adds
//! a second local and stays a non-chain refusal. The three parenthesised
//! arithmetic forms are already outside the sibling seals: a self-sum,
//! self-diff or self-product requires an unparenthesised chain, and adding a
//! second local makes the chunk three statements, so the sibling declines by
//! statement count. A parenthesised literal, a parenthesised string, a const
//! local, a float initialiser, a non-numeric local and a second local are not
//! shapes any sibling admits. Spans are derived from each source's own bytes.
//!
//! `return x` stays the ordinary bare-name return: it still halts at 5 and
//! still calls `return_scalar`. That check is not an eleventh refusal. The
//! frozen empty-then chunks are declined in a separate structural test and
//! stay with the ordinary planner. That test is not a refusal category. No
//! sibling test pinned the two-statement `return (x)` as a refusal, so none
//! of those pins moved.
//!
use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const ZERO: &str = "local x = 0\nreturn (x)\n";
const TWO: &str = "local x = 2\nreturn (x)\n";
const BARE: &str = "local x = 5\nreturn x\n";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-return-parenthesised-self.lua")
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
        "lua52-return-parenthesised-self-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write return-parenthesised-self source");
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

/// The copy loads the declared slot once and stores that load in a different
/// slot. The chunk result loads the return slot. There is no call, no
/// arithmetic, and no second float constant. The compiler then clears both
/// slots before `Ret`; those null stores are not a second read.
fn assert_parenthesised_copy(source: &str, initialiser: f64) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert!(
        compiled.program.imports.is_empty(),
        "parentheses became a host call\n{listing}"
    );
    assert_eq!(count(&code, OpCode::Call), 0, "{listing}");
    assert_eq!(count(&code, OpCode::CallValue), 0, "{listing}");
    assert_eq!(count(&code, OpCode::CallScript), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Add), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Sub), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Mul), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Div), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Mod), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Neg), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Dup), 0, "{listing}");
    assert_eq!(
        compiled
            .program
            .constants
            .iter()
            .filter(|value| matches!(value, Value::Float(_)))
            .count(),
        1,
        "the value was folded into another float constant\n{listing}"
    );
    let ops: Vec<OpCode> = code.iter().map(|insn| insn.op).collect();
    assert_eq!(
        ops,
        vec![
            OpCode::Ldc,
            OpCode::Stloc,
            OpCode::Ldloc,
            OpCode::Stloc,
            OpCode::Ldc,
            OpCode::Stloc,
            OpCode::Ldloc,
            OpCode::Ldc,
            OpCode::Stloc,
            OpCode::Ret,
        ],
        "{listing}"
    );
    let local_slot = slot_byte(&code[1]);
    let return_slot = slot_byte(&code[3]);
    assert_ne!(
        return_slot, local_slot,
        "the copy must use a fresh slot\n{listing}"
    );
    assert_eq!(code[0].op, OpCode::Ldc, "{listing}");
    assert_eq!(
        constant(&compiled.program, &code[0]),
        Value::Float(initialiser),
        "{listing}"
    );
    assert_eq!(slot_byte(&code[2]), local_slot, "{listing}");
    assert_eq!(
        count(&code, OpCode::Ldloc),
        2,
        "one local load plus the return slot\n{listing}"
    );
    assert_eq!(
        code.iter()
            .filter(|insn| insn.op == OpCode::Ldloc && slot_byte(insn) == local_slot)
            .count(),
        1,
        "the local slot is read once\n{listing}"
    );
    assert_eq!(slot_byte(&code[6]), return_slot, "{listing}");
    assert_eq!(
        constant(&compiled.program, &code[4]),
        Value::Null,
        "{listing}"
    );
    assert_eq!(slot_byte(&code[5]), local_slot, "{listing}");
    assert_eq!(
        constant(&compiled.program, &code[7]),
        Value::Null,
        "{listing}"
    );
    assert_eq!(slot_byte(&code[8]), return_slot, "{listing}");
    assert_eq!(compiled.program.local_count, 2, "{listing}");
}

#[test]
fn public_cli_returns_the_fixture_parenthesised_local() {
    let source = std::fs::read_to_string(fixture()).expect("fixture");
    assert_cli_stack("parenthesised-self", &fixture(), "[Float(5.0)]");
    assert_parenthesised_copy(&source, 5.0);
    let compiled = compile_path(&fixture());
    assert!(compiled.program.imports.is_empty());
    assert_eq!(count(&decode(&compiled.program.code), OpCode::Call), 0);
}

#[test]
fn public_cli_returns_zero() {
    assert_source_stack("zero", ZERO, "[Float(0.0)]");
    assert_parenthesised_copy(ZERO, 0.0);
}

#[test]
fn public_cli_returns_two() {
    assert_source_stack("two", TWO, "[Float(2.0)]");
    assert_parenthesised_copy(TWO, 2.0);
}

/// A bare name is not this `Paren` shape. It stays the ordinary return, which
/// calls `return_scalar` rather than copying into a fresh slot.
#[test]
fn bare_name_return_stays_with_the_ordinary_planner() {
    assert_source_stack("bare", BARE, "[Float(5.0)]");
    let compiled = compile(BARE);
    let listing = vm::disassemble_program(&compiled.program);
    assert!(
        compiled
            .program
            .imports
            .iter()
            .any(|import| import.name.contains("return_scalar")),
        "{listing}"
    );
    assert_eq!(
        count(&decode(&compiled.program.code), OpCode::Call),
        1,
        "{listing}"
    );
}

/// A unary minus of the declared local is the negated-local seal when the
/// chunk is exactly that declaration and the return. Adding a second local
/// keeps this pin refused: that seal requires one binding.
#[test]
fn unary_minus_keeps_the_non_chain_refusal() {
    let source = "local x = 5\nlocal y = 1\nreturn -x\n";
    refuse_call(source, "-x");
}

#[test]
fn parenthesised_sum_keeps_the_non_chain_refusal() {
    let source = "local x = 5\nreturn (x + x)\n";
    refuse_call(source, "(x + x)");
}

#[test]
fn parenthesised_difference_keeps_the_non_chain_refusal() {
    let source = "local x = 5\nreturn (x - x)\n";
    refuse_call(source, "(x - x)");
}

#[test]
fn parenthesised_product_keeps_the_non_chain_refusal() {
    let source = "local x = 5\nreturn (x * x)\n";
    refuse_call(source, "(x * x)");
}

#[test]
fn parenthesised_literal_keeps_the_non_chain_refusal() {
    let source = "local x = 5\nreturn (5)\n";
    refuse_call(source, "(5)");
}

#[test]
fn parenthesised_string_keeps_the_non_chain_refusal() {
    let source = "local x = 5\nreturn (\"a\")\n";
    refuse_call(source, "(\"a\")");
}

/// Observed on the sibling seals: a const local is refused at the const name,
/// not at the parentheses.
#[test]
fn const_local_keeps_the_const_declaration_refusal() {
    let source = "const x = 5\nreturn (x)\n";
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
fn float_initialiser_keeps_the_non_chain_refusal() {
    let source = "local x = 1.5\nreturn (x)\n";
    refuse_call(source, "(x)");
}

#[test]
fn non_numeric_local_keeps_the_non_chain_refusal() {
    let source = "local x = \"a\"\nreturn (x)\n";
    refuse_call(source, "(x)");
}

#[test]
fn second_local_keeps_the_non_chain_refusal() {
    let source = "local x = 5\nlocal y = 1\nreturn (x)\n";
    refuse_call(source, "(x)");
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

fn refuse_call(source: &str, needle: &str) {
    let (start, end) = at(source, needle);
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedCall",
        "non-chain call expression",
    );
}
