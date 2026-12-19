//! One sealed return of `not true`.
//!
//! True is truthy, so `not` is false. The emitter compares that true with
//! nil, then with false. Neither comparison matches, so it returns
//! `Bool(false)` through `return_scalar`. A match returns `Bool(true)`.
//! The not is not folded to `Bool(false)`, and it is not Core's boolean not.
//!
//! One admitted runtime halt, which also pins the two comparisons and the
//! scalar returns. Eight sibling runtimes stay with their seals:
//! `return not false` still stops at `Bool(true)`,
//! `return false and "yes"` still stops at `Bool(false)`,
//! `return true or "yes"` still stops at `Bool(true)`,
//! `return 0 or "yes"` still stops at `Float(0.0)`,
//! `return nil or "yes"` still stops at `String("yes")`,
//! `return false or "yes"` still stops at `String("yes")`,
//! `return true and "yes"` still stops at `String("yes")`, and
//! `return 0 and "yes"` still stops at `String("yes")`.
//!
//! Five refusal categories, none adapted. No sibling owns them:
//! - `return not nil` stays `UnsupportedCall { shape: "non-chain call expression" }`
//! - `return not 0` stays that same call refusal
//! - `return not 1` stays that same call refusal
//! - `return not not true` stays that same call refusal
//! - `return 1 + 1` stays `UnsupportedExpression { shape: "non-call return value" }`

use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const NON_CALL: &str = "non-call return value";
const NON_CHAIN: &str = "non-chain call expression";
const RETURN_SCALAR: &str = "lua_internal::return_scalar";
const ADMITTED: &str = "return not true\n";

fn strict_options() -> vm::CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn compile(source: &str) -> vm::CompiledProgram {
    vm::compile_source_with_flavor_and_options(source, SourceFlavor::Lua, strict_options())
        .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
}

fn write_source(label: &str, source: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "lua52-return-not-true-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write return-not-true source");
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
    let index = u32::from_le_bytes(insn.operand.as_slice().try_into().expect("ldc operand")) as usize;
    program
        .constants
        .get(index)
        .cloned()
        .unwrap_or_else(|| panic!("missing constant {index}"))
}

fn loaded(program: &vm::Program, code: &[Insn]) -> Vec<Value> {
    code.iter()
        .filter(|insn| insn.op == OpCode::Ldc)
        .map(|insn| constant(program, insn))
        .collect()
}

fn assert_compared_not_folded(source: &str) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    let calls: Vec<_> = code
        .iter()
        .filter(|insn| insn.op == OpCode::Call)
        .collect();
    assert_eq!(
        calls.len(),
        3,
        "nil comparison, false comparison, and the miss, not a folded bool\n{listing}"
    );
    for call in &calls {
        assert!(call.operand.len() >= 3, "call operand\n{listing}");
        let import = u16::from_le_bytes(call.operand[..2].try_into().expect("import index"));
        let name = compiled.program.imports[usize::from(import)].name.as_str();
        assert_eq!(name, RETURN_SCALAR, "no new host operation\n{listing}");
        assert_eq!(call.operand[2], 1, "return_scalar takes the selected value\n{listing}");
    }
    assert!(
        count(&code, OpCode::Ceq) >= 2,
        "the operand must be compared with nil and with false\n{listing}"
    );
    assert!(
        count(&code, OpCode::Brfalse) >= 1,
        "the not must select, not fall through as a constant\n{listing}"
    );
    assert_eq!(
        count(&code, OpCode::Not),
        0,
        "Core boolean not is not this emission\n{listing}"
    );
    let values = loaded(&compiled.program, &code);
    assert!(
        values.contains(&Value::Bool(true)),
        "the true operand or the hit arm was folded away\n{listing}"
    );
    assert!(
        values.contains(&Value::Bool(false)),
        "the false comparison or the miss arm was folded away\n{listing}"
    );
    assert!(
        values.contains(&Value::Null),
        "the nil comparison was folded away\n{listing}"
    );
    assert!(
        !values.contains(&Value::Float(0.0)),
        "the operand is true, not integer zero\n{listing}"
    );
    assert!(
        !values.iter().any(|value| matches!(value, Value::String(_))),
        "this return is not a string arm\n{listing}"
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

fn refuse_call(source: &str, needle: &str) {
    let (start, end) = at(source, needle);
    assert_plan_refusal(source, start, end, "UnsupportedCall", NON_CHAIN);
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
fn not_false_stays_with_its_seal() {
    assert_source_stack("not-false", "return not false\n", "[Bool(true)]");
}

#[test]
fn false_and_yes_stays_with_its_seal() {
    assert_source_stack("false-and", "return false and \"yes\"\n", "[Bool(false)]");
}

#[test]
fn true_or_yes_stays_with_its_seal() {
    assert_source_stack("true-or", "return true or \"yes\"\n", "[Bool(true)]");
}

#[test]
fn zero_or_yes_stays_with_its_seal() {
    assert_source_stack("zero-or", "return 0 or \"yes\"\n", "[Float(0.0)]");
}

#[test]
fn nil_or_yes_stays_with_its_seal() {
    assert_source_stack("nil-or", "return nil or \"yes\"\n", "[String(\"yes\")]");
}

#[test]
fn false_or_yes_stays_with_its_seal() {
    assert_source_stack("false-or", "return false or \"yes\"\n", "[String(\"yes\")]");
}

#[test]
fn true_and_yes_stays_with_its_seal() {
    assert_source_stack("true-and", "return true and \"yes\"\n", "[String(\"yes\")]");
}

#[test]
fn zero_and_yes_stays_with_its_seal() {
    assert_source_stack("zero-and", "return 0 and \"yes\"\n", "[String(\"yes\")]");
}

#[test]
fn not_nil_keeps_the_call_refusal() {
    let source = "return not nil\n";
    refuse_call(source, "not nil");
}

#[test]
fn not_zero_keeps_the_call_refusal() {
    let source = "return not 0\n";
    refuse_call(source, "not 0");
}

#[test]
fn not_one_keeps_the_call_refusal() {
    let source = "return not 1\n";
    refuse_call(source, "not 1");
}

#[test]
fn double_not_keeps_the_call_refusal() {
    let source = "return not not true\n";
    refuse_call(source, "not not true");
}

#[test]
fn one_plus_one_stays_a_non_call_refusal() {
    let source = "return 1 + 1\n";
    refuse_expr(source, "1 + 1");
}
