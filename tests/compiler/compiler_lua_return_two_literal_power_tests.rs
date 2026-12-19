//! One sealed return of `2^3`.
//!
//! The emitter calls `math::powf` once with the two literals and returns
//! that scalar. The halt is `Float(8.0)`. The power is not folded.
//!
//! One admitted runtime halt, which also pins that one builtin call.
//! `return -2^2` keeps `Float(-4.0)` through the negated-power seal.
//! `return 2^3^2` keeps `Float(512.0)` through the right-power seal.
//!
//! Six refusal categories, none adapted. No sibling owns them:
//! - the spaced spelling `return 2 ^ 3`
//! - another two-literal spelling
//! - a parenthesized power
//! - a local operand
//! - a four-segment chain
//! - `return 1 + 1`

use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{BuiltinFunction, OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const NON_CHAIN: &str = "non-chain call expression";
const NON_CALL: &str = "non-call return value";
const ADMITTED: &str = "return 2^3\n";

fn strict_options() -> vm::CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn compile(source: &str) -> vm::CompiledProgram {
    vm::compile_source_with_flavor_and_options(source, SourceFlavor::Lua, strict_options())
        .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
}

fn write_source(label: &str, source: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "lua52-return-two-literal-power-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write return-two-literal-power source");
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
    assert_eq!(output.status.code(), Some(0), "{label}: {stderr}{stdout}");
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

fn constant(program: &vm::Program, insn: &Insn) -> Value {
    let index = u32::from_le_bytes(insn.operand.as_slice().try_into().expect("ldc operand")) as usize;
    program
        .constants
        .get(index)
        .cloned()
        .unwrap_or_else(|| panic!("missing constant {index}"))
}

fn loaded_before(program: &vm::Program, code: &[Insn], end: usize) -> Vec<Value> {
    code[..end]
        .iter()
        .filter(|insn| insn.op == OpCode::Ldc)
        .map(|insn| constant(program, insn))
        .collect()
}

fn assert_one_pow(source: &str) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    let [lo, hi] = BuiltinFunction::MathPowF.call_index().to_le_bytes();
    let calls: Vec<_> = code
        .iter()
        .enumerate()
        .filter(|(_, insn)| insn.op == OpCode::Call)
        .collect();
    assert_eq!(calls.len(), 1, "one power, not a folded literal\n{listing}");
    let (index, call) = calls[0];
    assert!(
        call.operand.len() >= 3,
        "call operand\n{listing}"
    );
    assert_eq!(
        &call.operand[..2],
        &[lo, hi],
        "the call must be math::powf\n{listing}"
    );
    assert_eq!(call.operand[2], 2, "two literal arguments\n{listing}");
    assert_eq!(
        loaded_before(&compiled.program, &code, index),
        vec![Value::Float(2.0), Value::Float(3.0)],
        "the two literals must be loaded before the power\n{listing}"
    );
    assert!(
        !code.iter().any(|insn| insn.op == OpCode::Neg),
        "a two-literal power is not a negation\n{listing}"
    );
    for insn in code.iter().filter(|insn| insn.op == OpCode::Ldc) {
        assert_ne!(
            constant(&compiled.program, insn),
            Value::Float(8.0),
            "the power was folded\n{listing}"
        );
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

fn refuse_expr(source: &str, needle: &str, shape: &str) {
    let (start, end) = at(source, needle);
    assert_plan_refusal(source, start, end, "UnsupportedExpression", shape);
}

#[test]
fn public_cli_halts_at_eight() {
    assert_source_stack("admitted", ADMITTED, "[Float(8.0)]");
    assert_one_pow(ADMITTED);
}

#[test]
fn negated_power_stays_with_its_seal() {
    assert_source_stack("negated", "return -2^2\n", "[Float(-4.0)]");
}

#[test]
fn right_power_stays_with_its_seal() {
    assert_source_stack("right", "return 2^3^2\n", "[Float(512.0)]");
}

#[test]
fn spaced_spelling_keeps_the_call_refusal() {
    let source = "return 2 ^ 3\n";
    refuse_call(source, "2 ^ 3");
}

#[test]
fn another_two_literal_spelling_keeps_the_call_refusal() {
    let source = "return 4^2\n";
    refuse_call(source, "4^2");
}

#[test]
fn parenthesized_power_keeps_the_call_refusal() {
    let source = "return (2^3)\n";
    refuse_call(source, "(2^3)");
}

#[test]
fn local_operand_keeps_the_call_refusal() {
    let source = "local x = 2\nreturn x^3\n";
    refuse_call(source, "x^3");
}

#[test]
fn four_segment_chain_keeps_the_call_refusal() {
    let source = "return 2^3^2^1\n";
    refuse_call(source, "2^3^2^1");
}

#[test]
fn one_plus_one_stays_a_non_call_refusal() {
    let source = "return 1 + 1\n";
    refuse_expr(source, "1 + 1", NON_CALL);
}
