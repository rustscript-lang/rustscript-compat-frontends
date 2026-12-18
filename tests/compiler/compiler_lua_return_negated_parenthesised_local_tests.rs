//! A terminal return of one negated parenthesised numeric chunk local.
//!
//! `local x = 5` / `return -(x)` halts at -5. `local x = 2` halts at -2.
//! `local x = 7` halts at -7. The sealed strict emitter has no negate path, so
//! it subtracts one load of the declared slot from `0.0` and stores that
//! difference in a fresh return slot. The fixture pins that bytecode: one
//! `Ldc` of `0.0`, one `Ldloc` of the declared slot, one `Sub`, one `Stloc`
//! into a different return slot, and a later `Ldloc` of that return slot. The
//! negation of the initialiser is not a constant.
//!
//! The seal excludes a zero initialiser. `0 - 0` is `+0.0`, while Lua unary
//! minus of zero is `-0.0`, so admitting zero would misreport the sign. That
//! refusal is not one of the ten plan-phase categories.
//!
//! Three runtime halts: the fixture, two, and seven. Each pins the subtract,
//! so a folded -5, -2 or -7 cannot satisfy the load.
//!
//! Ten plan-phase refusals, spans derived from each source's own bytes. None
//! were adapted. A negative literal initialiser, a float initialiser, a
//! non-numeric local, a second local, `return -(-(x))`, `return -((x))`,
//! `return -(1)` and an extra `do` block keep the non-chain refusal.
//! `return -(x) + 1` keeps the non-call return refusal. A const local is
//! refused at its name. The sibling negated-local pin that named this source
//! now adds an unused local so the two-statement form stays this halt.
//!
//! `return -x` stays the negated-local seal and `return (x)` stays the
//! parenthesised-return seal. Those checks are not extra refusal categories.
//! The frozen empty-then chunks are declined in a separate structural test
//! and stay with the ordinary planner. That test is not a refusal category.
//!
use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const TWO: &str = "local x = 2\nreturn -(x)\n";
const SEVEN: &str = "local x = 7\nreturn -(x)\n";
const ZERO: &str = "local x = 0\nreturn -(x)\n";
const NON_CHAIN: &str = "non-chain call expression";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-return-negated-parenthesised-local.lua")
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
        "lua52-return-negated-parenthesised-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write negated-paren source");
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

/// `0.0` minus one load of the declared slot, stored in a fresh return slot.
fn assert_negation(source: &str, initialiser: f64) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert!(
        compiled.program.imports.is_empty(),
        "unary minus became a host call\n{listing}"
    );
    assert_eq!(count(&code, OpCode::Call), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Neg), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Sub), 1, "{listing}");
    let ops: Vec<OpCode> = code.iter().map(|insn| insn.op).collect();
    assert_eq!(
        ops,
        vec![
            OpCode::Ldc,
            OpCode::Stloc,
            OpCode::Ldc,
            OpCode::Ldloc,
            OpCode::Sub,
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
    let return_slot = slot_byte(&code[5]);
    assert_ne!(return_slot, local_slot, "{listing}");
    assert_eq!(slot_byte(&code[3]), local_slot, "{listing}");
    assert_eq!(slot_byte(&code[8]), return_slot, "{listing}");
    assert_eq!(
        constant(&compiled.program, &code[0]),
        Value::Float(initialiser),
        "{listing}"
    );
    match constant(&compiled.program, &code[2]) {
        Value::Float(zero) => assert_eq!(zero.to_bits(), 0.0f64.to_bits(), "{listing}"),
        other => panic!("expected +0.0, got {other:?}\n{listing}"),
    }
    let negated = -initialiser;
    for insn in code.iter().filter(|insn| insn.op == OpCode::Ldc) {
        assert_ne!(
            constant(&compiled.program, insn),
            Value::Float(negated),
            "the negation was folded into a constant\n{listing}"
        );
    }
}

#[test]
fn public_cli_returns_the_fixture() {
    let source = std::fs::read_to_string(fixture()).expect("fixture");
    assert_cli_stack("fixture", &fixture(), "[Float(-5.0)]");
    assert_negation(&source, 5.0);
}

#[test]
fn public_cli_returns_negated_two() {
    assert_source_stack("two", TWO, "[Float(-2.0)]");
    assert_negation(TWO, 2.0);
}

#[test]
fn public_cli_returns_negated_seven() {
    assert_source_stack("seven", SEVEN, "[Float(-7.0)]");
    assert_negation(SEVEN, 7.0);
}

/// Zero stays refused. Subtracting zero from zero would halt at `+0.0`.
#[test]
fn zero_initialiser_keeps_the_non_chain_refusal() {
    refuse_call(ZERO, "-(x)");
}

#[test]
fn bare_unary_return_stays_with_the_negated_local_seal() {
    assert_source_stack("kept-neg", "local x = 5\nreturn -x\n", "[Float(-5.0)]");
}

#[test]
fn parenthesised_return_stays_with_the_parenthesised_seal() {
    assert_source_stack("kept-paren", "local x = 5\nreturn (x)\n", "[Float(5.0)]");
}

#[test]
fn negative_literal_initialiser_keeps_the_non_chain_refusal() {
    refuse_call("local x = -5\nreturn -(x)\n", "-(x)");
}

#[test]
fn float_initialiser_keeps_the_non_chain_refusal() {
    refuse_call("local x = 5.0\nreturn -(x)\n", "-(x)");
}

#[test]
fn non_numeric_local_keeps_the_non_chain_refusal() {
    refuse_call("local x = \"a\"\nreturn -(x)\n", "-(x)");
}

#[test]
fn const_local_keeps_the_const_declaration_refusal() {
    let source = "const x = 5\nreturn -(x)\n";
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
fn second_local_keeps_the_non_chain_refusal() {
    refuse_call("local y = 1\nlocal x = 5\nreturn -(x)\n", "-(x)");
}

#[test]
fn nested_minus_keeps_the_non_chain_refusal() {
    refuse_call("local x = 5\nreturn -(-(x))\n", "-(-(x))");
}

#[test]
fn double_parentheses_keep_the_non_chain_refusal() {
    refuse_call("local x = 5\nreturn -((x))\n", "-((x))");
}

#[test]
fn sum_keeps_the_non_call_return_refusal() {
    let source = "local x = 5\nreturn -(x) + 1\n";
    let (start, end) = at(source, "-(x) + 1");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedExpression",
        "non-call return value",
    );
}

#[test]
fn negated_literal_keeps_the_non_chain_refusal() {
    refuse_call("local x = 5\nreturn -(1)\n", "-(1)");
}

#[test]
fn extra_do_block_keeps_the_non_chain_refusal() {
    refuse_call("local x = 5\ndo end\nreturn -(x)\n", "-(x)");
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

fn refuse_call(source: &str, needle: &str) {
    let (start, end) = at(source, needle);
    assert_plan_refusal(source, start, end, "UnsupportedCall", NON_CHAIN);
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
