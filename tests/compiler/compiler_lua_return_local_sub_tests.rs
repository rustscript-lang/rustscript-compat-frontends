//! A terminal return of one numeric chunk local minus another.
//!
//! `local a = 5; local b = 2; return a - b` halts at 3. Swapping the
//! initialisers halts at -3. Swapping the operands halts at -3. The emitter
//! reads both slots and subtracts; it does not fold the difference.
//!
//! A near-miss keeps the refusal the ordinary planner already produced. The
//! messages below were observed before this seal, then locked by deriving the
//! span from the fixture bytes. A sum of two distinct numeric locals stays
//! with the two-local-sum seal and halts.

use std::path::PathBuf;
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const SUB_POSITIVE: &str = "local a = 5\nlocal b = 2\nreturn a - b\n";
const SUB_NEGATIVE: &str = "local a = 2\nlocal b = 5\nreturn a - b\n";
const SUB_REVERSED: &str = "local a = 5\nlocal b = 2\nreturn b - a\n";

fn strict_options() -> vm::CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn compile(source: &str) -> vm::CompiledProgram {
    vm::compile_source_with_flavor_and_options(source, SourceFlavor::Lua, strict_options())
        .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
}

fn write_source(label: &str, source: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "lua52-return-local-sub-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write return-local-sub source");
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

/// The subtraction reads the two declared slots in source order. The folded
/// difference is not a constant.
fn assert_sub_is_not_folded(source: &str, left: f64, right: f64, folded: f64) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Sub), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Add), 0, "{listing}");
    let index = code
        .iter()
        .position(|insn| insn.op == OpCode::Sub)
        .expect("sub");
    assert!(index >= 2, "{listing}");
    let (left_load, right_load) = (&code[index - 2], &code[index - 1]);
    assert_eq!(left_load.op, OpCode::Ldloc, "{listing}");
    assert_eq!(right_load.op, OpCode::Ldloc, "{listing}");
    assert_ne!(
        slot_byte(left_load),
        slot_byte(right_load),
        "the operands must be distinct slots\n{listing}"
    );
    let mut stored = Vec::new();
    for window in code.windows(2) {
        if window[0].op == OpCode::Ldc && window[1].op == OpCode::Stloc {
            stored.push((
                slot_byte(&window[1]),
                constant(&compiled.program, &window[0]),
            ));
        }
    }
    assert!(
        stored.contains(&(slot_byte(left_load), Value::Float(left))),
        "left slot was not the declared literal {left}\n{listing}"
    );
    assert!(
        stored.contains(&(slot_byte(right_load), Value::Float(right))),
        "right slot was not the declared literal {right}\n{listing}"
    );
    for insn in code.iter().filter(|insn| insn.op == OpCode::Ldc) {
        assert_ne!(
            constant(&compiled.program, insn),
            Value::Float(folded),
            "the subtraction was folded into a constant\n{listing}"
        );
    }
}

#[test]
fn public_cli_returns_five_minus_two() {
    assert_cli_stack("sub-positive", SUB_POSITIVE, "[Float(3.0)]");
    assert_sub_is_not_folded(SUB_POSITIVE, 5.0, 2.0, 3.0);
}

#[test]
fn public_cli_returns_two_minus_five() {
    assert_cli_stack("sub-negative", SUB_NEGATIVE, "[Float(-3.0)]");
    assert_sub_is_not_folded(SUB_NEGATIVE, 2.0, 5.0, -3.0);
}

#[test]
fn public_cli_returns_the_operands_in_reverse_source_order() {
    assert_cli_stack("sub-reversed", SUB_REVERSED, "[Float(-3.0)]");
    assert_sub_is_not_folded(SUB_REVERSED, 2.0, 5.0, -3.0);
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

/// The two-local sum belongs to the two-local-sum seal. This module requires
/// `-`, so it does not own the chunk.
#[test]
fn addition_of_two_locals_stays_with_the_two_local_sum_seal() {
    assert_cli_stack(
        "sum-kept",
        "local a = 5\nlocal b = 2\nreturn a + b\n",
        "[Float(7.0)]",
    );
}

#[test]
fn local_minus_literal_keeps_the_non_call_refusal() {
    let source = "local a = 5\nlocal b = 2\nreturn a - 1\n";
    refuse_expr(source, "a - 1", "non-call return value");
}

#[test]
fn literal_minus_local_keeps_the_non_call_refusal() {
    let source = "local a = 5\nlocal b = 2\nreturn 1 - a\n";
    refuse_expr(source, "1 - a", "non-call return value");
}

#[test]
fn same_local_twice_keeps_the_non_call_refusal() {
    let source = "local a = 5\nlocal b = 2\nreturn a - a\n";
    refuse_expr(source, "a - a", "non-call return value");
}

#[test]
fn global_name_operand_keeps_the_non_call_refusal() {
    let source = "local a = 5\nlocal b = 2\nreturn a - g\n";
    refuse_expr(source, "a - g", "non-call return value");
}

/// Observed before this seal: a const operand is refused at the const name,
/// not at the subtraction.
#[test]
fn const_local_operand_keeps_the_const_declaration_refusal() {
    let source = "const a = 5\nlocal b = 2\nreturn a - b\n";
    let (decl, _) = at(source, "const a");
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
fn string_local_operand_keeps_the_non_call_refusal() {
    let source = "local a = \"x\"\nlocal b = 2\nreturn a - b\n";
    refuse_expr(source, "a - b", "non-call return value");
}

#[test]
fn three_operand_subtraction_keeps_the_non_call_refusal() {
    let source = "local a = 5\nlocal b = 2\nlocal c = 1\nreturn a - b - c\n";
    refuse_expr(source, "a - b - c", "non-call return value");
}
