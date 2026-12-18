//! Three terminal numeric-local addition assignments, each with an exact
//! resolver-bound shape and a separately pinned bytecode projection.
//!
//! The self-add source emits two loads of one slot, one `Add`, a store back to
//! that slot and a terminal read of the slot. The local-plus-literal form
//! permits only the local on the left. The two-local form loads the target
//! local first, then the other local, stores to the first slot and reads that
//! slot at the end. None of these sums is folded.
//!
//! Ten plan-phase refusal categories are pinned below. The return-self sum and
//! two-local return sum are adapted to wider chunks; the local-plus-literal
//! return keeps its one-operator boundary, with the longer chain refused. The
//! three exact return sums remain with their existing seals and halt at 10, 6
//! and 3. Self-multiply, literal-multiply and two-local multiply-assign stay
//! with their existing seals and halt at 25, 10 and 10 respectively. Reversed
//! operands, literal-on-left, a longer chain and a string operand remain
//! ordinary planner refusals.

use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const ZERO_SELF_SUM: &str = "local x = 0\nx = x + x\nreturn x\n";
const TWO_SELF_SUM: &str = "local x = 2\nx = x + x\nreturn x\n";
const FIVE_PLUS_SEVEN: &str = "local a = 5\nlocal b = 7\na = a + b\nreturn a\n";

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit")
        .join(name)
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
        "lua52-terminal-add-assign-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write terminal-add-assign source");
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

#[derive(Clone, Copy)]
enum RightOperand {
    Local(usize),
    Literal(f64),
}

/// Pin left-to-right operands, one add, storage to the target slot and the
/// final read from that slot. The only constants are declarations and a
/// possible right-hand literal; the folded result is never introduced.
fn assert_add_is_stored_back(
    source: &str,
    initialisers: &[f64],
    right_operand: RightOperand,
    folded: f64,
) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Add), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Mul), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Sub), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Div), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Mod), 0, "{listing}");

    let declared = code
        .windows(2)
        .filter_map(|window| {
            if window[0].op != OpCode::Ldc || window[1].op != OpCode::Stloc {
                return None;
            }
            match constant(&compiled.program, &window[0]) {
                Value::Float(value) => Some((slot_byte(&window[1]), value)),
                Value::Null => None,
                other => panic!("unexpected declaration constant {other:?}\n{listing}"),
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(declared.len(), initialisers.len(), "{listing}");
    for (index, (slot, value)) in declared.iter().enumerate() {
        assert_eq!(*slot, u8::try_from(index).expect("local slot"), "{listing}");
        assert_eq!(*value, initialisers[index], "slot {index}\n{listing}");
    }

    let index = code
        .iter()
        .position(|insn| insn.op == OpCode::Add)
        .expect("add");
    assert!(index >= 2, "{listing}");
    let (left_load, right_load) = (&code[index - 2], &code[index - 1]);
    assert_eq!(left_load.op, OpCode::Ldloc, "{listing}");
    let target_slot = declared[0].0;
    assert_eq!(slot_byte(left_load), target_slot, "left operand\n{listing}");
    match right_operand {
        RightOperand::Local(slot_index) => {
            assert_eq!(right_load.op, OpCode::Ldloc, "{listing}");
            assert_eq!(
                slot_byte(right_load),
                declared[slot_index].0,
                "right operand\n{listing}"
            );
        }
        RightOperand::Literal(value) => {
            assert_eq!(right_load.op, OpCode::Ldc, "{listing}");
            assert_eq!(
                constant(&compiled.program, right_load),
                Value::Float(value),
                "{listing}"
            );
        }
    }

    let stored = code.get(index + 1).expect("store after the add");
    assert_eq!(stored.op, OpCode::Stloc, "{listing}");
    assert_eq!(
        slot_byte(stored),
        target_slot,
        "store to target slot\n{listing}"
    );
    assert!(
        code[index + 2..]
            .iter()
            .any(|insn| insn.op == OpCode::Ldloc && slot_byte(insn) == target_slot),
        "the terminal read must load the target slot\n{listing}"
    );
    let expected_loads = match right_operand {
        RightOperand::Local(_) => 3,
        RightOperand::Literal(_) => 2,
    };
    assert_eq!(count(&code, OpCode::Ldloc), expected_loads, "{listing}");

    let mut expected_constants = initialisers.to_vec();
    if let RightOperand::Literal(value) = right_operand {
        expected_constants.push(value);
    }
    for value in expected_constants.iter().copied() {
        let actual_count = code
            .iter()
            .filter(|insn| {
                insn.op == OpCode::Ldc && constant(&compiled.program, insn) == Value::Float(value)
            })
            .count();
        let expected_count = expected_constants
            .iter()
            .filter(|expected| **expected == value)
            .count();
        assert_eq!(
            actual_count, expected_count,
            "constant {value} was folded\n{listing}"
        );
    }
    for insn in code.iter().filter(|insn| insn.op == OpCode::Ldc) {
        match constant(&compiled.program, insn) {
            Value::Float(value) => assert!(
                expected_constants.contains(&value),
                "unexpected or folded constant {value}\n{listing}"
            ),
            // The compiler clears live locals to null after capturing the
            // terminal return value; these are not arithmetic constants.
            Value::Null => {}
            other => panic!("unexpected addition constant {other:?}\n{listing}"),
        }
    }
    let folded_count = code
        .iter()
        .filter(|insn| {
            insn.op == OpCode::Ldc && constant(&compiled.program, insn) == Value::Float(folded)
        })
        .count();
    let expected_folded_count = expected_constants
        .iter()
        .filter(|value| **value == folded)
        .count();
    assert_eq!(
        folded_count, expected_folded_count,
        "folded sum constant\n{listing}"
    );
}

#[test]
fn self_add_assignment_runs_and_stores_back_without_folding() {
    let path = fixture("strict-terminal-local-self-add-assign.lua");
    let source = std::fs::read_to_string(&path).expect("self-add fixture");
    assert_cli_stack("self-add-five", &path, "[Float(10.0)]");
    assert_add_is_stored_back(&source, &[5.0], RightOperand::Local(0), 10.0);

    assert_source_stack("self-add-zero", ZERO_SELF_SUM, "[Float(0.0)]");
    assert_add_is_stored_back(ZERO_SELF_SUM, &[0.0], RightOperand::Local(0), 0.0);
    assert_source_stack("self-add-two", TWO_SELF_SUM, "[Float(4.0)]");
    assert_add_is_stored_back(TWO_SELF_SUM, &[2.0], RightOperand::Local(0), 4.0);
}

#[test]
fn local_plus_literal_runs_and_stores_back_without_folding() {
    let path = fixture("strict-terminal-local-add-assign.lua");
    let source = std::fs::read_to_string(&path).expect("local-add fixture");
    assert_cli_stack("local-add-five-one", &path, "[Float(6.0)]");
    assert_add_is_stored_back(&source, &[5.0], RightOperand::Literal(1.0), 6.0);
}

#[test]
fn two_local_sum_runs_and_stores_back_without_folding() {
    let path = fixture("strict-terminal-two-local-add-assign.lua");
    let source = std::fs::read_to_string(&path).expect("two-local-add fixture");
    assert_cli_stack("two-local-add-one-two", &path, "[Float(3.0)]");
    assert_add_is_stored_back(&source, &[1.0, 2.0], RightOperand::Local(1), 3.0);

    assert_source_stack("two-local-add-five-seven", FIVE_PLUS_SEVEN, "[Float(12.0)]");
    assert_add_is_stored_back(FIVE_PLUS_SEVEN, &[5.0, 7.0], RightOperand::Local(1), 12.0);
}

#[test]
fn existing_return_add_seals_keep_their_results() {
    assert_source_stack(
        "return-self-sum",
        "local x = 5\nreturn x + x\n",
        "[Float(10.0)]",
    );
    assert_source_stack(
        "return-local-literal-sum",
        "local x = 5\nreturn x + 1\n",
        "[Float(6.0)]",
    );
    assert_source_stack(
        "return-two-local-sum",
        "local a = 1\nlocal b = 2\nreturn a + b\n",
        "[Float(3.0)]",
    );
}

#[test]
fn existing_multiply_assignment_seals_keep_their_results() {
    assert_source_stack(
        "self-multiply",
        "local x = 5\nx = x * x\nreturn x\n",
        "[Float(25.0)]",
    );
    assert_source_stack(
        "literal-multiply",
        "local x = 5\nx = x * 2\nreturn x\n",
        "[Float(10.0)]",
    );
    assert_source_stack(
        "two-local-multiply",
        "local a = 5\nlocal b = 2\na = a * b\nreturn a\n",
        "[Float(10.0)]",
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
        other => panic!("expected a Lua plan refusal, got {other:?}"),
    }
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

/// Derive the source span from the fixture bytes; the surfaced line span is
/// the first complete source line containing the refused expression.
fn refuse_expr(source: &str, needle: &str) {
    let (start, end) = at(source, needle);
    let line_start = source[..start]
        .rfind('\n')
        .map(|index| index + 1)
        .unwrap_or(0);
    let line_end = source[start..]
        .find('\n')
        .map(|offset| start + offset)
        .unwrap_or(source.len());
    let error = refusal(source);
    assert!(
        error
            .message
            .starts_with(&format!("Plan refusal at bytes {start}..{end} ")),
        "{source}\n{}",
        error.message
    );
    let span = error.span.expect("plan refusal span");
    assert_eq!(span.lo, line_start, "{source}\n{}", error.message);
    assert_eq!(span.hi, line_end, "{source}\n{}", error.message);
    assert_eq!(
        error.line,
        source[..start].matches('\n').count() + 1,
        "{source}"
    );
}

#[test]
fn self_sum_return_with_an_extra_local_keeps_its_plan_refusal() {
    refuse_expr("local x = 5\nlocal y = 1\nreturn x + x\n", "x + x");
}

#[test]
fn local_literal_return_sum_chain_keeps_its_plan_refusal() {
    refuse_expr("local x = 5\nreturn x + 1 + 2\n", "x + 1 + 2");
}

#[test]
fn two_local_return_sum_with_a_third_local_keeps_its_plan_refusal() {
    refuse_expr(
        "local a = 1\nlocal b = 2\nlocal c = 3\nreturn a + b\n",
        "a + b",
    );
}

#[test]
fn self_multiply_after_an_extra_local_keeps_its_plan_refusal() {
    refuse_expr("local x = 5\nlocal y = 1\nx = x * x\nreturn x\n", "x * x");
}

#[test]
fn literal_multiply_after_an_extra_local_keeps_its_plan_refusal() {
    refuse_expr("local x = 5\nlocal y = 1\nx = x * 2\nreturn x\n", "x * 2");
}

#[test]
fn two_local_multiply_after_a_third_local_keeps_its_plan_refusal() {
    refuse_expr(
        "local a = 1\nlocal b = 2\nlocal c = 3\na = a * b\nreturn a\n",
        "a * b",
    );
}

#[test]
fn reversed_two_local_addition_keeps_the_ordinary_refusal() {
    refuse_expr("local a = 1\nlocal b = 2\na = b + a\nreturn a\n", "b + a");
}

#[test]
fn literal_on_the_left_keeps_the_ordinary_refusal() {
    refuse_expr("local x = 5\nx = 1 + x\nreturn x\n", "1 + x");
}

#[test]
fn longer_addition_chain_keeps_the_plan_refusal() {
    refuse_expr("local x = 5\nx = x + 1 + 2\nreturn x\n", "x + 1 + 2");
}

#[test]
fn string_operand_keeps_the_ordinary_refusal() {
    refuse_expr("local x = 5\nx = x + \"a\"\nreturn x\n", "\"a\"");
}
