//! A terminal return of one numeric chunk local under unary minus.
//!
//! `local x = 5; return -x` halts at -5. `local x = 2` halts at -2. `local x
//! = 7` halts at -7. The sealed strict emitter has no negate path, so it
//! subtracts the loaded slot from `0.0` and stores that difference in a fresh return
//! slot. The fixture pins that bytecode: one `Ldc` of `0.0`, one `Ldloc` of
//! the declared slot, one `Sub`, one `Stloc` into a different return slot, and
//! a later `Ldloc` of that return slot. The negation of the initialiser is
//! not a constant.
//!
//! The seal excludes a zero initialiser. `0 - 0` is `+0.0`, while Lua unary
//! minus of zero is `-0.0`, so admitting zero would misreport the sign. That
//! refusal is not one of the ten plan-phase categories.
//!
//! Three runtime halts: the fixture, two, and seven. Each pins the subtract,
//! so a folded -5, -2 or -7 cannot satisfy the load.
//!
//! Ten plan-phase refusals, spans derived from each source's own bytes. One of
//! the ten is adapted: the parenthesised operand adds an unused local, because
//! the two-statement `return -(x)` belongs to the negated-parenthesised seal.
//! The other nine were not adapted. No sibling seal owns a negative
//! initialiser returned under unary minus, a float or non-numeric local in
//! that position, a const local, a second local, `return -x + 1`, `return
//! -(-x)`, `return -1` or `return -x` after an extra statement. A const local
//! is refused at its name. The others keep the ordinary return refusal.
//!
//! `return x` stays the ordinary bare-name return and `return (x)` stays the
//! parenthesised return. Those checks are not extra refusal categories. The
//! frozen empty-then chunks are declined in a separate structural test and
//! stay with the ordinary planner. That test is not a refusal category. The
//! parenthesised-self pin that named this admitted source now adds a second
//! local so it stays refused.
//!
use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const TWO: &str = "local x = 2\nreturn -x\n";
const SEVEN: &str = "local x = 7\nreturn -x\n";
const ZERO: &str = "local x = 0\nreturn -x\n";
const BARE: &str = "local x = 5\nreturn x\n";
const PAREN: &str = "local x = 5\nreturn (x)\n";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-return-negated-local.lua")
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
        "lua52-return-negated-local-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write return-negated-local source");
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
/// The chunk result loads that return slot. The negation of the initialiser
/// is not a constant, and the declared slot is read once.
fn assert_negation(source: &str, initialiser: f64) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert!(
        compiled.program.imports.is_empty(),
        "unary minus became a host call\n{listing}"
    );
    assert_eq!(count(&code, OpCode::Call), 0, "{listing}");
    assert_eq!(count(&code, OpCode::CallValue), 0, "{listing}");
    assert_eq!(count(&code, OpCode::CallScript), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Neg), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Add), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Mul), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Div), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Mod), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Sub), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Dup), 0, "{listing}");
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
    assert_ne!(
        return_slot, local_slot,
        "the difference must use a fresh slot\n{listing}"
    );
    assert_eq!(
        constant(&compiled.program, &code[0]),
        Value::Float(initialiser),
        "{listing}"
    );
    assert_eq!(slot_byte(&code[3]), local_slot, "{listing}");
    match constant(&compiled.program, &code[2]) {
        Value::Float(zero) => assert_eq!(
            zero.to_bits(),
            0.0f64.to_bits(),
            "the left operand must be +0.0, not a folded negation\n{listing}"
        ),
        other => panic!("expected +0.0, got {other:?}\n{listing}"),
    }
    assert_eq!(
        code.iter()
            .filter(|insn| {
                insn.op == OpCode::Ldc
                    && matches!(
                        constant(&compiled.program, insn),
                        Value::Float(value) if value.to_bits() == 0.0f64.to_bits()
                    )
            })
            .count(),
        1,
        "one load of +0.0\n{listing}"
    );
    assert_eq!(
        code.iter()
            .filter(|insn| insn.op == OpCode::Ldloc && slot_byte(insn) == local_slot)
            .count(),
        1,
        "the declared slot is read once\n{listing}"
    );
    assert_eq!(slot_byte(&code[8]), return_slot, "{listing}");
    let negated = -initialiser;
    for insn in code.iter().filter(|insn| insn.op == OpCode::Ldc) {
        assert_ne!(
            constant(&compiled.program, insn),
            Value::Float(negated),
            "the negation was folded into a constant\n{listing}"
        );
    }
    assert_eq!(
        constant(&compiled.program, &code[6]),
        Value::Null,
        "{listing}"
    );
    assert_eq!(slot_byte(&code[7]), local_slot, "{listing}");
    assert_eq!(
        constant(&compiled.program, &code[9]),
        Value::Null,
        "{listing}"
    );
    assert_eq!(slot_byte(&code[10]), return_slot, "{listing}");
    assert_eq!(compiled.program.local_count, 2, "{listing}");
}

#[test]
fn public_cli_returns_the_fixture_negated_local() {
    let source = std::fs::read_to_string(fixture()).expect("fixture");
    assert_cli_stack("negated-local", &fixture(), "[Float(-5.0)]");
    assert_negation(&source, 5.0);
    let compiled = compile_path(&fixture());
    assert!(compiled.program.imports.is_empty());
    assert_eq!(count(&decode(&compiled.program.code), OpCode::Sub), 1);
    assert_eq!(count(&decode(&compiled.program.code), OpCode::Neg), 0);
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
    refuse_call(ZERO, "-x");
}

/// A bare name is not this unary minus. It stays the ordinary return, which
/// calls `return_scalar` rather than subtracting into a fresh slot.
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
    assert_eq!(
        count(&decode(&compiled.program.code), OpCode::Sub),
        0,
        "{listing}"
    );
}

/// Parentheses around the name are the parenthesised-local seal, not a unary
/// minus. That path copies the slot and does not subtract.
#[test]
fn parenthesised_return_stays_with_its_seal() {
    assert_source_stack("paren", PAREN, "[Float(5.0)]");
    let compiled = compile(PAREN);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Sub), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Neg), 0, "{listing}");
    assert!(compiled.program.imports.is_empty(), "{listing}");
}

#[test]
fn negative_literal_initialiser_keeps_the_non_chain_refusal() {
    let source = "local x = -5\nreturn -x\n";
    refuse_call(source, "-x");
}

#[test]
fn float_initialiser_keeps_the_non_chain_refusal() {
    let source = "local x = 1.5\nreturn -x\n";
    refuse_call(source, "-x");
}

#[test]
fn non_numeric_local_keeps_the_non_chain_refusal() {
    let source = "local x = \"a\"\nreturn -x\n";
    refuse_call(source, "-x");
}

/// Observed on the sibling seals: a const local is refused at the const name,
/// not at the unary minus.
#[test]
fn const_local_keeps_the_const_declaration_refusal() {
    let source = "const x = 5\nreturn -x\n";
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
    let source = "local x = 5\nlocal y = 1\nreturn -x\n";
    refuse_call(source, "-x");
}

#[test]
fn unary_of_a_sum_keeps_the_non_call_return_refusal() {
    let source = "local x = 5\nreturn -x + 1\n";
    let (start, end) = at(source, "-x + 1");
    assert_plan_refusal(
        source,
        start,
        end,
        "UnsupportedExpression",
        "non-call return value",
    );
}

#[test]
fn nested_unary_keeps_the_non_chain_refusal() {
    let source = "local x = 5\nreturn -(-x)\n";
    refuse_call(source, "-(-x)");
}

#[test]
fn unary_of_parentheses_keeps_the_non_chain_refusal() {
    // The two-statement `return -(x)` belongs to the negated-parenthesised
    // seal. This category adds an unused local so the exact source stays that
    // seal's halt, and this pin keeps the original non-chain refusal.
    let source = "local unused = 1\nlocal x = 5\nreturn -(x)\n";
    refuse_call(source, "-(x)");
}

/// `return -1` keeps the ordinary unary refusal, a `non-chain call
/// expression`. A decimal literal under unary minus is not this local.
#[test]
fn unary_literal_keeps_the_non_chain_refusal() {
    let source = "return -1\n";
    refuse_call(source, "-1");
}

#[test]
fn extra_statement_keeps_the_non_chain_refusal() {
    let source = "local x = 5\ndo end\nreturn -x\n";
    refuse_call(source, "-x");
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
