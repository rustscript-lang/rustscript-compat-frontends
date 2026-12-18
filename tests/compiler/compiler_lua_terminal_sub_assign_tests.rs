//! Three terminal subtraction-assignment shapes. The self form, local-minus-
//! literal form, and two-local form each use one subtraction, store back into
//! the assignment target slot, and read that slot as the final statement.
//!
//! Ten unsupported variants are checked in `ten_near_misses_keep_plan_refusals`.
//! Their reported byte ranges are read from each source's own diagnostic.
//! Existing return and multiplication-assignment shapes are checked separately
//! so they remain owned by their original routes.

use std::path::PathBuf;
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

fn strict_options() -> vm::CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn compile(source: &str) -> vm::CompiledProgram {
    vm::compile_source_with_flavor_and_options(source, SourceFlavor::Lua, strict_options())
        .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
}

fn write_source(label: &str, source: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "lua52-terminal-sub-assign-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write terminal subtraction-assignment source");
    path
}

fn assert_source_stack(label: &str, source: &str, stack: &str) {
    let output = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(write_source(label, source))
        .output()
        .expect("run public CLI");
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

fn decode(program: &vm::Program) -> Vec<Insn> {
    let mut ip = 0;
    let mut out = Vec::new();
    while ip < program.code.len() {
        let op = OpCode::try_from(program.code[ip]).expect("known opcode");
        let next = ip + 1 + op.operand_len();
        assert!(next <= program.code.len(), "truncated operand at {ip}");
        out.push(Insn {
            op,
            operand: program.code[ip + 1..next].to_vec(),
        });
        ip = next;
    }
    out
}

fn count(code: &[Insn], op: OpCode) -> usize {
    code.iter().filter(|insn| insn.op == op).count()
}

fn slot(insn: &Insn) -> u8 {
    assert_eq!(insn.operand.len(), 1, "local slot operand");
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

fn assert_self_subtract_is_stored_back(source: &str) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program);
    assert_eq!(count(&code, OpCode::Sub), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Add), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Mul), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Ldloc), 3, "{listing}");
    let index = code
        .iter()
        .position(|insn| insn.op == OpCode::Sub)
        .expect("sub");
    let left = code.get(index.wrapping_sub(2)).expect("left load");
    let right = code.get(index.wrapping_sub(1)).expect("right load");
    assert_eq!(left.op, OpCode::Ldloc, "{listing}");
    assert_eq!(right.op, OpCode::Ldloc, "{listing}");
    let target = slot(left);
    assert_eq!(
        slot(right),
        target,
        "self subtraction must read the same slot"
    );
    let stored = code.get(index + 1).expect("store after sub");
    assert_eq!(stored.op, OpCode::Stloc, "{listing}");
    assert_eq!(
        slot(stored),
        target,
        "difference must overwrite its source slot"
    );
    let returned = code[index + 2..]
        .iter()
        .rev()
        .find(|insn| insn.op == OpCode::Ldloc)
        .expect("terminal target read");
    assert_eq!(
        slot(returned),
        target,
        "terminal statement must read the target slot"
    );
    let initial = code
        .windows(2)
        .find(|pair| pair[0].op == OpCode::Ldc && pair[1].op == OpCode::Stloc)
        .expect("declared initialiser");
    assert_eq!(
        slot(&initial[1]),
        target,
        "initialiser must use the target slot"
    );
}

fn assert_local_literal_subtract_is_stored_back(source: &str, literal: f64) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program);
    assert_eq!(count(&code, OpCode::Sub), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Add), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Mul), 0, "{listing}");
    let index = code
        .iter()
        .position(|insn| insn.op == OpCode::Sub)
        .expect("sub");
    let left = code.get(index.wrapping_sub(2)).expect("left operand");
    let right = code.get(index.wrapping_sub(1)).expect("right operand");
    assert_eq!(left.op, OpCode::Ldloc, "{listing}");
    assert_eq!(right.op, OpCode::Ldc, "{listing}");
    let target = slot(left);
    assert_eq!(
        constant(&compiled.program, right),
        Value::Float(literal),
        "{listing}"
    );
    let stored = code.get(index + 1).expect("store after sub");
    assert_eq!(stored.op, OpCode::Stloc, "{listing}");
    assert_eq!(
        slot(stored),
        target,
        "difference must overwrite the local slot"
    );
    let returned = code[index + 2..]
        .iter()
        .rev()
        .find(|insn| insn.op == OpCode::Ldloc)
        .expect("terminal target read");
    assert_eq!(
        slot(returned),
        target,
        "terminal statement must read the target slot"
    );
}

fn assert_two_local_subtract_is_stored_back(source: &str) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program);
    assert_eq!(count(&code, OpCode::Sub), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Add), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Mul), 0, "{listing}");
    assert_eq!(count(&code, OpCode::Ldloc), 3, "{listing}");
    let index = code
        .iter()
        .position(|insn| insn.op == OpCode::Sub)
        .expect("sub");
    let left = code.get(index.wrapping_sub(2)).expect("left operand");
    let right = code.get(index.wrapping_sub(1)).expect("right operand");
    assert_eq!(left.op, OpCode::Ldloc, "{listing}");
    assert_eq!(right.op, OpCode::Ldloc, "{listing}");
    let target = slot(left);
    assert_ne!(target, slot(right), "two locals must use distinct slots");
    let stored = code.get(index + 1).expect("store after sub");
    assert_eq!(stored.op, OpCode::Stloc, "{listing}");
    assert_eq!(
        slot(stored),
        target,
        "difference must overwrite the left slot"
    );
    let returned = code[index + 2..]
        .iter()
        .rev()
        .find(|insn| insn.op == OpCode::Ldloc)
        .expect("terminal target read");
    assert_eq!(
        slot(returned),
        target,
        "terminal statement must read the target slot"
    );
}

fn assert_plan_refusal(source: &str) -> String {
    let error = match vm::compile_source_with_flavor_and_options(
        source,
        SourceFlavor::Lua,
        strict_options(),
    ) {
        Ok(_) => panic!("strict source admitted: {source}"),
        Err(error) => error,
    };
    let error = match error {
        SourcePathError::Source(SourceError::Parse(parse))
        | SourcePathError::SourceWithMap {
            error: SourceError::Parse(parse),
            ..
        } => parse,
        other => panic!("expected a Lua plan refusal, got {other:?}"),
    };
    let range = error
        .message
        .strip_prefix("Plan refusal at bytes ")
        .and_then(|message| message.split_once(' ').map(|(range, _)| range))
        .expect("plan-phase diagnostic with source byte range");
    let (start, end) = range.split_once("..").expect("half-open source byte range");
    let start = start.parse::<usize>().expect("range start");
    let end = end.parse::<usize>().expect("range end");
    let reported = source
        .get(start..end)
        .expect("diagnostic range is source-derived");
    assert!(
        !reported.is_empty(),
        "diagnostic span must identify source bytes: {source}"
    );
    let line_start = source[..start].rfind('\n').map_or(0, |index| index + 1);
    let line_end = source[start..]
        .find('\n')
        .map_or(source.len(), |offset| start + offset);
    let line = source[..start].matches('\n').count() + 1;
    let span = error.span.expect("plan source span");
    assert_eq!(span.lo, line_start, "{source}\n{}", error.message);
    assert_eq!(span.hi, line_end, "{source}\n{}", error.message);
    assert_eq!(error.line, line, "{source}\n{}", error.message);
    error.message
}

#[test]
fn self_subtract_assignment_runs_for_five_zero_and_seven() {
    let five = "local x = 5\nx = x - x\nreturn x\n";
    let zero = "local x = 0\nx = x - x\nreturn x\n";
    let seven = "local x = 7\nx = x - x\nreturn x\n";
    assert_source_stack("self-five", five, "[Float(0.0)]");
    assert_source_stack("self-zero", zero, "[Float(0.0)]");
    assert_source_stack("self-seven", seven, "[Float(0.0)]");
    assert_self_subtract_is_stored_back(five);
    assert_self_subtract_is_stored_back(zero);
    assert_self_subtract_is_stored_back(seven);
}

#[test]
fn local_minus_literal_assignment_runs_and_reads_back_the_slot() {
    let source = "local x = 5\nx = x - 1\nreturn x\n";
    assert_source_stack("literal-right", source, "[Float(4.0)]");
    assert_local_literal_subtract_is_stored_back(source, 1.0);
}

#[test]
fn two_local_assignment_preserves_subtraction_order_and_reads_back_the_left_slot() {
    let positive = "local a = 5\nlocal b = 2\na = a - b\nreturn a\n";
    let negative = "local a = 2\nlocal b = 5\na = a - b\nreturn a\n";
    assert_source_stack("two-positive", positive, "[Float(3.0)]");
    assert_source_stack("two-negative", negative, "[Float(-3.0)]");
    assert_two_local_subtract_is_stored_back(positive);
    assert_two_local_subtract_is_stored_back(negative);
}

#[test]
fn existing_return_and_multiplication_seals_keep_their_values() {
    assert_source_stack(
        "return-self-diff",
        "local x = 5\nreturn x - x\n",
        "[Float(0.0)]",
    );
    assert_source_stack(
        "return-local-literal",
        "local x = 5\nreturn x - 1\n",
        "[Float(4.0)]",
    );
    assert_source_stack(
        "return-two-local-diff",
        "local a = 5\nlocal b = 2\nreturn a - b\n",
        "[Float(3.0)]",
    );
    assert_source_stack(
        "self-product",
        "local x = 5\nx = x * x\nreturn x\n",
        "[Float(25.0)]",
    );
    assert_source_stack(
        "literal-product",
        "local x = 5\nx = x * 2\nreturn x\n",
        "[Float(10.0)]",
    );
    assert_source_stack(
        "two-local-product",
        "local a = 5\nlocal b = 2\na = a * b\nreturn a\n",
        "[Float(10.0)]",
    );
}

#[test]
fn ten_near_misses_keep_plan_refusals() {
    let refusals = [
        "local x = 5\nx = 1 - x\nreturn x\n",
        "local a = 5\nlocal b = 2\na = b - a\nreturn a\n",
        "local x = 5\nx = x - x - x\nreturn x\n",
        "local x = 5\nx = x - 1 - 1\nreturn x\n",
        "local a = 5\nlocal b = 2\na = a - b - a\nreturn a\n",
        "local x = 5\nlocal y = 1\nx = x - x\nreturn x\n",
        "local a = 5\nlocal b = 2\nlocal c = 1\na = a - b\nreturn a\n",
        "local a = 5\nlocal b = 2\nb = a - b\nreturn b\n",
        "local a = 5\nlocal b = 2\na = a - b\nreturn b\n",
        "local x = 5\nx = x - x * 2\nreturn x\n",
    ];
    for source in refusals {
        let diagnostic = assert_plan_refusal(source);
        if source.contains("x = 1 - x") || source.contains("a = b - a") {
            assert!(
                diagnostic.contains(
                    "number subtraction assignment requires the target local on the left"
                ),
                "reversed operands must be refused by the ordinary assignment planner: {diagnostic}"
            );
        }
    }
}
