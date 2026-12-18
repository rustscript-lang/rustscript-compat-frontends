//! A terminal return of one numeric chunk local minus a canonical integer.
//!
//! `local x = 5; return x - 1` halts at 4. `return 1 - x` halts at -4. The
//! literal is loaded on the side the source writes it. `local x = 0; return
//! 0 - x` halts at positive zero: Lua subtraction of two zeros is `+0.0`, not
//! the negative zero unary negation would produce. The emitter reads the local
//! slot and the literal and subtracts; it does not fold the difference.
//!
//! Three runtime halts: the fixture, the reversed operands, and the zero case.
//! The first two also pin the bytecode projection. The zero case pins the
//! projection and the exact result bits.
//!
//! Ten plan-phase refusals. Two listed shapes are not refusals of this seal,
//! so those categories are adapted:
//! - `return x + 1` in a two-statement chunk stays with the return-add seal
//!   and halts. The refusal keeps the expression `x + 1` after two further
//!   locals, which that seal declines.
//! - A numeric bare name stays on the ordinary number-local path and halts.
//!   The refusal is a non-numeric bare name.
//!
//! A two-statement `return x - x` belongs to the self-diff seal and halts at
//! 0. The refusal keeps `x - x` after a second local, which that seal declines
//! and which this seal declines because it requires a literal operand. A
//! one-local product belongs to the
//! local-times-literal seal and halts; the refusal is that product after a
//! second local. The other refusals are the listed shapes: `1 - 2`,
//! a float literal operand, `x - 1 - 2`, a const local, a float initialiser
//! and a non-numeric local. Spans are derived from the fixture bytes.
//!
//! The frozen empty-then chunks are declined here and stay with the ordinary
//! planner. A two-local difference stays with the return-sub seal.

use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const LITERAL_ON_LEFT: &str = "local x = 5\nreturn 1 - x\n";
const ZERO_MINUS_LOCAL: &str = "local x = 0\nreturn 0 - x\n";
/// binary64 `+0.0`. Subtraction of two zeros yields these bits.
const POSITIVE_ZERO_BITS: u64 = 0x0000_0000_0000_0000;
/// binary64 `-0.0`. Unary negation of zero yields these bits; this seal must not.
const NEGATIVE_ZERO_BITS: u64 = 0x8000_0000_0000_0000;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-return-local-minus-literal.lua")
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
        "lua52-return-local-minus-literal-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write return-local-minus-literal source");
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

/// The subtraction reads the declared slot and the literal in source order and
/// stores the result in a different slot. The folded difference is not a
/// constant when it differs from both operands.
fn assert_difference_is_not_folded(
    source: &str,
    initialiser: f64,
    literal: f64,
    folded: Option<f64>,
    literal_on_left: bool,
) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Sub), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Add), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Mul), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Div), 0, "{listing}");
    let index = code
        .iter()
        .position(|insn| insn.op == OpCode::Sub)
        .expect("sub");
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
    let stored = code.get(index + 1).expect("store after the subtraction");
    assert_eq!(stored.op, OpCode::Stloc, "{listing}");
    let result = slot_byte(stored);
    let local_slot = slot_byte(local_load);
    assert_ne!(
        result, local_slot,
        "the difference must use a fresh slot\n{listing}"
    );
    assert!(
        code[index + 2..]
            .iter()
            .any(|insn| insn.op == OpCode::Ldloc && slot_byte(insn) == result),
        "the return must load the difference slot\n{listing}"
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
        declared.contains(&(local_slot, Value::Float(initialiser))),
        "local slot was not the declared literal {initialiser}\n{listing}"
    );
    if let Some(folded) = folded {
        for insn in code.iter().filter(|insn| insn.op == OpCode::Ldc) {
            assert_ne!(
                constant(&compiled.program, insn),
                Value::Float(folded),
                "the difference was folded into a constant\n{listing}"
            );
        }
    }
}

fn halted_float_bits(source: &str) -> u64 {
    let compiled = compile(source);
    let mut vm = vm::Vm::new(compiled.program);
    let status = vm
        .run()
        .unwrap_or_else(|error| panic!("vm run failed: {error}"));
    assert_eq!(status, vm::VmStatus::Halted);
    let [Value::Float(value)] = vm.stack() else {
        panic!("expected one float, got {:?}", vm.stack());
    };
    value.to_bits()
}

#[test]
fn public_cli_returns_local_minus_literal() {
    let source = std::fs::read_to_string(fixture()).expect("fixture");
    assert_cli_stack("minus-right", &fixture(), "[Float(4.0)]");
    assert_difference_is_not_folded(&source, 5.0, 1.0, Some(4.0), false);
    let compiled = compile_path(&fixture());
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Sub), 1);
}

#[test]
fn public_cli_returns_literal_minus_local() {
    assert_source_stack("minus-left", LITERAL_ON_LEFT, "[Float(-4.0)]");
    assert_difference_is_not_folded(LITERAL_ON_LEFT, 5.0, 1.0, Some(-4.0), true);
}

/// `0 - 0` is `+0.0`. The sign bit stays clear; unary negation of zero is not
/// this result.
#[test]
fn zero_minus_local_halts_at_positive_zero() {
    assert_source_stack("zero", ZERO_MINUS_LOCAL, "[Float(0.0)]");
    assert_difference_is_not_folded(ZERO_MINUS_LOCAL, 0.0, 0.0, None, true);
    let bits = halted_float_bits(ZERO_MINUS_LOCAL);
    assert_eq!(bits, POSITIVE_ZERO_BITS, "subtraction must yield +0.0");
    assert_ne!(bits, NEGATIVE_ZERO_BITS, "subtraction must not yield -0.0");
    assert_eq!(0.0f64.to_bits(), POSITIVE_ZERO_BITS);
    assert_eq!((-0.0f64).to_bits(), NEGATIVE_ZERO_BITS);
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

/// A two-statement `return x - x` belongs to the self-diff seal. A second
/// local makes three statements, which that seal declines. This seal requires
/// a literal operand, so it does not own the chunk either.
#[test]
fn same_local_difference_keeps_the_non_call_refusal() {
    let source = "local x = 5\nlocal y = 1\nreturn x - x\n";
    refuse_expr(source, "x - x", "non-call return value");
}

/// `return x + 1` with at most one other local belongs to the return-add seal.
/// Two further locals make that seal decline, so the ordinary planner still
/// refuses the sum.
#[test]
fn sum_after_two_further_locals_keeps_the_non_call_refusal() {
    let source = "local x = 5\nlocal y = 2\nlocal z = 3\nreturn x + 1\n";
    refuse_expr(source, "x + 1", "non-call return value");
}

#[test]
fn local_plus_literal_stays_with_the_return_add_seal() {
    assert_source_stack("add-kept", "local x = 5\nreturn x + 1\n", "[Float(6.0)]");
}

/// A one-local product belongs to the local-times-literal seal. A product
/// after a second numeric local is not that seal and not this one.
#[test]
fn product_after_a_second_local_keeps_the_non_call_refusal() {
    let source = "local x = 5\nlocal y = 1\nreturn x * 1\n";
    refuse_expr(source, "x * 1", "non-call return value");
}

#[test]
fn literal_difference_keeps_the_non_call_refusal() {
    let source = "local x = 5\nreturn 1 - 2\n";
    refuse_expr(source, "1 - 2", "non-call return value");
}

#[test]
fn float_literal_operand_keeps_the_non_call_refusal() {
    let source = "local x = 5\nreturn x - 1.5\n";
    refuse_expr(source, "x - 1.5", "non-call return value");
}

#[test]
fn three_operand_chain_keeps_the_non_call_refusal() {
    let source = "local x = 5\nreturn x - 1 - 2\n";
    refuse_expr(source, "x - 1 - 2", "non-call return value");
}

/// Observed before this seal: a const operand is refused at the const name,
/// not at the subtraction.
#[test]
fn const_local_keeps_the_const_declaration_refusal() {
    let source = "const x = 5\nreturn x - 1\n";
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
fn float_initialiser_keeps_the_non_call_refusal() {
    let source = "local x = 5.0\nreturn x - 1\n";
    refuse_expr(source, "x - 1", "non-call return value");
}

#[test]
fn non_numeric_local_keeps_the_non_call_refusal() {
    let source = "local x = \"a\"\nreturn x - 1\n";
    refuse_expr(source, "x - 1", "non-call return value");
}

/// A numeric bare name stays on the ordinary path. A string name is not an
/// admitted return value, and the name, not the declaration, is the refusal.
#[test]
fn non_numeric_bare_name_keeps_the_non_call_refusal() {
    let source = "local x = \"a\"\nreturn x\n";
    let (ret, _) = at(source, "return x");
    let name = ret + "return ".len();
    assert_plan_refusal(
        source,
        name,
        name + 1,
        "UnsupportedExpression",
        "non-call return value",
    );
}

#[test]
fn numeric_bare_name_return_still_halts() {
    assert_source_stack("bare-name", "local x = 5\nreturn x\n", "[Float(5.0)]");
}

#[test]
fn two_local_difference_stays_with_the_return_sub_seal() {
    assert_source_stack(
        "sub-kept",
        "local a = 5\nlocal b = 2\nreturn a - b\n",
        "[Float(3.0)]",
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
