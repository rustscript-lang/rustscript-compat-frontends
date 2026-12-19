//! One sealed return of `1 == 2`.
//!
//! One is not equal to two, so the halt is `Bool(false)`. The emitter
//! lowers `Eq(1, 2)` in source order, the same mapping `compare_expr`
//! records for `==`. Core emits `Ceq`. `==` is not wrapped in `Not`, and
//! the comparison is not folded to `Bool(false)`.
//!
//! One admitted runtime halt, which also pins `Ceq`, the operand order,
//! and the absent `Not` / `Clt` / `Cgt` / `Or` / `Call`. Eight sibling
//! returns stay with their seals: `return 1 < 2` still stops at
//! `Bool(true)`, `return 2 < 1` still stops at `Bool(false)`,
//! `return 1 > 2` still stops at `Bool(false)`, `return 2 > 1` still
//! stops at `Bool(true)`, `return 1 >= 2` still stops at `Bool(false)`,
//! `return 2 >= 1` still stops at `Bool(true)`, `return 1 <= 2` still
//! stops at `Bool(true)`, and `return 2 <= 1` still stops at
//! `Bool(false)`.
//!
//! Four refusal categories, none adapted. No sibling owns them:
//! - `return 1 == 3` stays `UnsupportedExpression { shape: "non-call return value" }`
//! - `return 2 == 1` stays that same expression refusal
//! - `return 1 ~= 2` stays that same expression refusal
//! - `return 1 + 1` stays that same expression refusal
//!
use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const NON_CALL: &str = "non-call return value";
const ADMITTED: &str = "return 1 == 2\n";

fn strict_options() -> vm::CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn compile(source: &str) -> vm::CompiledProgram {
    vm::compile_source_with_flavor_and_options(source, SourceFlavor::Lua, strict_options())
        .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
}

fn write_source(label: &str, source: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "lua52-return-one-eq-two-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write return-one-eq-two source");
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
    assert_eq!(count(&code, OpCode::Ceq), 1, "one equality\n{listing}");
    assert_eq!(
        count(&code, OpCode::Not),
        0,
        "`==` is not wrapped in Not\n{listing}"
    );
    assert_eq!(
        count(&code, OpCode::Clt),
        0,
        "`==` is not a less-than\n{listing}"
    );
    assert_eq!(
        count(&code, OpCode::Cgt),
        0,
        "`==` is not a greater-than\n{listing}"
    );
    assert_eq!(
        count(&code, OpCode::Or),
        0,
        "this path does not emit Or\n{listing}"
    );
    assert_eq!(
        count(&code, OpCode::Call),
        0,
        "no return_scalar and no new host operation\n{listing}"
    );
    let ceq = code
        .iter()
        .position(|insn| insn.op == OpCode::Ceq)
        .expect("ceq");
    assert!(ceq >= 2, "the comparison needs both operands\n{listing}");
    assert_eq!(code[ceq - 2].op, OpCode::Ldc, "left load\n{listing}");
    assert_eq!(code[ceq - 1].op, OpCode::Ldc, "right load\n{listing}");
    assert_eq!(
        constant(&compiled.program, &code[ceq - 2]),
        Value::Float(1.0),
        "left operand is 1, in source order\n{listing}"
    );
    assert_eq!(
        constant(&compiled.program, &code[ceq - 1]),
        Value::Float(2.0),
        "right operand is 2, in source order\n{listing}"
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
fn two_less_or_equal_one_stays_with_its_seal() {
    assert_source_stack("two-le-one", "return 2 <= 1\n", "[Bool(false)]");
}

#[test]
fn one_equal_three_keeps_the_expression_refusal() {
    let source = "return 1 == 3\n";
    refuse_expr(source, "1 == 3");
}

#[test]
fn two_equal_one_keeps_the_expression_refusal() {
    let source = "return 2 == 1\n";
    refuse_expr(source, "2 == 1");
}

#[test]
fn one_not_equal_two_keeps_the_expression_refusal() {
    let source = "return 1 ~= 2\n";
    refuse_expr(source, "1 ~= 2");
}

#[test]
fn one_plus_one_keeps_the_expression_refusal() {
    let source = "return 1 + 1\n";
    refuse_expr(source, "1 + 1");
}
