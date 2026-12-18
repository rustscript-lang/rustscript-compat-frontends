//! A terminal return of a numeric chunk local plus a canonical decimal integer.
//!
//! `return x + 1` and `return 1 + x` halt at 6 when `x` is a non-const numeric
//! chunk local. `local x = -5; return x + 2` halts at -3. The emitter reads
//! the local slot and adds the literal; it does not fold the sum. Earlier
//! statements may be that local's declaration and at most one other numeric
//! local declared from a literal.
//!
//! A near-miss keeps the original strict plan refusal. A sum of two distinct
//! numeric locals stays with the two-local-sum seal and halts. A bare
//! `return x` stays on the admitted number-local path and halts. A one-local
//! product belongs to the local-times-literal seal; the multiplication refusal
//! is that product after a second local.

use std::path::PathBuf;
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const ADD_RIGHT: &str = "local x = 5\nreturn x + 1\n";
const ADD_LEFT: &str = "local x = 5\nreturn 1 + x\n";
const ADD_NEGATIVE: &str = "local x = -5\nreturn x + 2\n";
const BARE_NAME: &str = "local x = 5\nreturn x\n";

fn strict_options() -> vm::CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn compile(source: &str) -> vm::CompiledProgram {
    vm::compile_source_with_flavor_and_options(source, SourceFlavor::Lua, strict_options())
        .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
}

fn write_source(label: &str, source: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "lua52-return-local-add-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write return-local-add source");
    path
}

fn run_cli(label: &str, source: &str) -> std::process::Output {
    let path = write_source(label, source);
    Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(&path)
        .output()
        .expect("run public CLI")
}

fn assert_cli_stack(label: &str, source: &str, stack: &str) {
    let output = run_cli(label, source);
    let stdout = String::from_utf8(output.stdout).expect("cli stdout");
    let stderr = String::from_utf8(output.stderr).expect("cli stderr");
    assert_eq!(output.status.code(), Some(0), "{label}: {stderr}");
    assert!(stderr.is_empty(), "{label}: {stderr}");
    assert_eq!(stdout, format!("vm halted\nstack: {stack}\n"), "{label}");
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

/// The add reads the declared slot and the literal. The folded sum is not a
/// constant, and the operand order is the source order.
fn assert_add_is_not_folded(source: &str, addend: f64, folded: f64, literal_on_left: bool) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Add), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Sub), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Mul), 0, "{listing}");
    let index = code
        .iter()
        .position(|insn| insn.op == OpCode::Add)
        .expect("add");
    assert!(index >= 2, "{listing}");
    let (left, right) = (&code[index - 2], &code[index - 1]);
    let (literal, local) = if literal_on_left {
        (left, right)
    } else {
        (right, left)
    };
    assert_eq!(literal.op, OpCode::Ldc, "{listing}");
    assert_eq!(local.op, OpCode::Ldloc, "{listing}");
    assert_eq!(
        constant(&compiled.program, literal),
        Value::Float(addend),
        "{listing}"
    );
    for insn in code.iter().filter(|insn| insn.op == OpCode::Ldc) {
        assert_ne!(
            constant(&compiled.program, insn),
            Value::Float(folded),
            "the addition was folded into a constant\n{listing}"
        );
    }
    let _ = slot_byte(local);
}

#[test]
fn public_cli_returns_local_plus_literal() {
    assert_cli_stack("add-right", ADD_RIGHT, "[Float(6.0)]");
    assert_add_is_not_folded(ADD_RIGHT, 1.0, 6.0, false);
}

#[test]
fn public_cli_returns_literal_plus_local() {
    assert_cli_stack("add-left", ADD_LEFT, "[Float(6.0)]");
    assert_add_is_not_folded(ADD_LEFT, 1.0, 6.0, true);
}

#[test]
fn public_cli_returns_negated_local_plus_literal() {
    assert_cli_stack("add-negative", ADD_NEGATIVE, "[Float(-3.0)]");
    assert_add_is_not_folded(ADD_NEGATIVE, 2.0, -3.0, false);
}

#[test]
fn public_cli_returns_the_named_local_when_another_literal_local_is_present() {
    assert_cli_stack(
        "other-first",
        "local y = 4\nlocal x = 5\nreturn x + 1\n",
        "[Float(6.0)]",
    );
    assert_cli_stack(
        "other-second",
        "local x = 5\nlocal y = 9\nreturn 1 + x\n",
        "[Float(6.0)]",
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

fn refuse_expr(source: &str, needle: &str, shape: &str) {
    let (start, end) = at(source, needle);
    assert_plan_refusal(source, start, end, "UnsupportedExpression", shape);
}

/// `local x = 5; return x - 1` belongs to the local-minus-literal seal.
/// A subtraction after a second numeric local is not that seal and not this one.
#[test]
fn subtraction_after_a_second_local_keeps_the_non_call_refusal() {
    let source = "local x = 5\nlocal y = 2\nreturn x - 1\n";
    refuse_expr(source, "x - 1", "non-call return value");
}

/// A one-local product belongs to the local-times-literal seal. A product
/// after a second numeric local is not that seal and not this one.
#[test]
fn multiplication_after_a_second_local_keeps_the_non_call_refusal() {
    let source = "local x = 5\nlocal y = 1\nreturn x * 2\n";
    refuse_expr(source, "x * 2", "non-call return value");
}

/// A sum of two distinct numeric locals belongs to the two-local-sum seal.
/// This module requires a literal operand, so it does not own the chunk.
#[test]
fn two_names_in_the_return_stay_with_the_two_local_sum_seal() {
    assert_cli_stack(
        "two-names",
        "local x = 5\nlocal y = 1\nreturn x + y\n",
        "[Float(6.0)]",
    );
}

#[test]
fn literal_plus_call_keeps_the_non_call_refusal() {
    let source = "local x = 5\nreturn 1 + f()\n";
    refuse_expr(source, "1 + f()", "non-call return value");
}

#[test]
fn global_name_operand_keeps_the_non_call_refusal() {
    let source = "local x = 5\nreturn g + 1\n";
    refuse_expr(source, "g + 1", "non-call return value");
}

#[test]
fn const_local_is_still_refused_at_the_declaration() {
    let source = "const x = 5\nreturn x + 1\n";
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
fn table_field_operand_keeps_the_non_call_refusal() {
    let source = "local t = {}\nreturn t.x + 1\n";
    refuse_expr(source, "t.x + 1", "non-call return value");
}

/// A bare name stays on the admitted number-local path. It must halt, not
/// pick up the addition seal or the non-call refusal.
#[test]
fn bare_name_return_still_halts() {
    assert_cli_stack("bare-name", BARE_NAME, "[Float(5.0)]");
    let compiled = compile(BARE_NAME);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Add), 0, "{listing}");
    assert!(
        !compiled.program.imports.is_empty(),
        "the ordinary return still projects ReturnScalar\n{listing}"
    );
}
