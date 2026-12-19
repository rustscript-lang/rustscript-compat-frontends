//! One sealed return of `2 <= 1`.
//!
//! Two is not less than or equal to one, so the halt is `Bool(false)`.
//! IR has no `Le`. The emitter lowers `Not(Gt(2, 1))` in source order.
//! Core emits `Cgt` then `Not`. The comparison is not folded to
//! `Bool(false)`, and this path does not emit `Or` / `Eq`.
//!
//! One admitted runtime halt, which also pins `Not`, `Cgt`, the operand
//! order, and the absent `Clt` / `Ceq` / `Or` / `Call`. Seven sibling
//! returns stay with their seals: `return 1 < 2` still stops at
//! `Bool(true)`, `return 2 < 1` still stops at `Bool(false)`,
//! `return 1 > 2` still stops at `Bool(false)`, `return 2 > 1` still
//! stops at `Bool(true)`, `return 1 >= 2` still stops at `Bool(false)`,
//! `return 2 >= 1` still stops at `Bool(true)`, and `return 1 <= 2`
//! still stops at `Bool(true)`. Those sibling halts are not refusals.
//!
//! Four refusal categories, none adapted. No sibling owns them:
//! - `return 4 <= 1` stays `UnsupportedExpression { shape: "non-call return value" }`
//! - `return 3 <= 1` stays that same expression refusal
//! - `return 2 == 1` stays that same expression refusal
//! - `return 1 + 1` stays that same expression refusal

use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const NON_CALL: &str = "non-call return value";
const ADMITTED: &str = "return 2 <= 1\n";

fn strict_options() -> vm::CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn compile(source: &str) -> vm::CompiledProgram {
    vm::compile_source_with_flavor_and_options(source, SourceFlavor::Lua, strict_options())
        .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
}

fn write_source(label: &str, source: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "lua52-return-two-le-one-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write return-two-le-one source");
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
    let path = write_source(label, source);
    assert_cli_stack(label, &path, stack);
    let _ = std::fs::remove_file(path);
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

fn constant(program: &vm::Program, insn: &Insn) -> Value {
    let index =
        u32::from_le_bytes(insn.operand.as_slice().try_into().expect("ldc operand")) as usize;
    program
        .constants
        .get(index)
        .cloned()
        .unwrap_or_else(|| panic!("missing constant {index}"))
}

fn assert_compared_not_folded(source: &str) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Not), 1, "one not\n{listing}");
    assert_eq!(count(&code, OpCode::Cgt), 1, "one greater-than\n{listing}");
    assert_eq!(
        count(&code, OpCode::Clt),
        0,
        "`<=` is not a less-than\n{listing}"
    );
    assert_eq!(
        count(&code, OpCode::Ceq),
        0,
        "this path has no equality\n{listing}"
    );
    assert_eq!(
        count(&code, OpCode::Or),
        0,
        "this path does not emit Or(Lt, Eq)\n{listing}"
    );
    assert_eq!(
        count(&code, OpCode::Call),
        0,
        "no return_scalar and no new host operation\n{listing}"
    );
    let cgt = code
        .iter()
        .position(|insn| insn.op == OpCode::Cgt)
        .expect("cgt");
    assert!(cgt >= 2, "the comparison needs both operands\n{listing}");
    assert_eq!(code[cgt - 2].op, OpCode::Ldc, "left load\n{listing}");
    assert_eq!(code[cgt - 1].op, OpCode::Ldc, "right load\n{listing}");
    assert_eq!(
        code[cgt + 1].op,
        OpCode::Not,
        "`<=` is not-greater-than, and Not follows Cgt\n{listing}"
    );
    assert_eq!(
        constant(&compiled.program, &code[cgt - 2]),
        Value::Float(2.0),
        "left operand is 2, in source order\n{listing}"
    );
    assert_eq!(
        constant(&compiled.program, &code[cgt - 1]),
        Value::Float(1.0),
        "right operand is 1, in source order\n{listing}"
    );
    let loaded: Vec<_> = code
        .iter()
        .filter(|insn| insn.op == OpCode::Ldc)
        .map(|insn| constant(&compiled.program, insn))
        .collect();
    assert!(
        !loaded.contains(&Value::Bool(true)),
        "the comparison was folded to Bool(true)\n{listing}"
    );
    assert!(
        !loaded.contains(&Value::Bool(false)),
        "the comparison was folded to Bool(false)\n{listing}"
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

fn refuse_expr(source: &str, needle: &str) {
    let (start, end) = at(source, needle);
    assert_plan_refusal(source, start, end, "UnsupportedExpression", NON_CALL);
}

#[test]
fn public_cli_halts_at_false() {
    assert_source_stack("admitted", ADMITTED, "[Bool(false)]");
    assert_compared_not_folded(ADMITTED);
}

#[test]
fn one_less_than_two_stays_with_its_seal() {
    assert_source_stack("one-lt-two", "return 1 < 2\n", "[Bool(true)]");
}

#[test]
fn two_less_than_one_stays_with_its_seal() {
    assert_source_stack("two-lt-one", "return 2 < 1\n", "[Bool(false)]");
}

#[test]
fn one_greater_than_two_stays_with_its_seal() {
    assert_source_stack("one-gt-two", "return 1 > 2\n", "[Bool(false)]");
}

#[test]
fn two_greater_than_one_stays_with_its_seal() {
    assert_source_stack("two-gt-one", "return 2 > 1\n", "[Bool(true)]");
}

#[test]
fn one_greater_or_equal_two_stays_with_its_seal() {
    assert_source_stack("one-ge-two", "return 1 >= 2\n", "[Bool(false)]");
}

#[test]
fn two_greater_or_equal_one_stays_with_its_seal() {
    assert_source_stack("two-ge-one", "return 2 >= 1\n", "[Bool(true)]");
}

#[test]
fn one_less_or_equal_two_stays_with_its_seal() {
    assert_source_stack("one-le-two", "return 1 <= 2\n", "[Bool(true)]");
}

#[test]
fn four_less_or_equal_one_keeps_the_expression_refusal() {
    let source = "return 4 <= 1\n";
    refuse_expr(source, "4 <= 1");
}

#[test]
fn three_less_or_equal_one_keeps_the_expression_refusal() {
    let source = "return 3 <= 1\n";
    refuse_expr(source, "3 <= 1");
}

#[test]
fn two_equal_one_keeps_the_expression_refusal() {
    let source = "return 2 == 1\n";
    refuse_expr(source, "2 == 1");
}

#[test]
fn one_plus_one_keeps_the_expression_refusal() {
    let source = "return 1 + 1\n";
    refuse_expr(source, "1 + 1");
}
