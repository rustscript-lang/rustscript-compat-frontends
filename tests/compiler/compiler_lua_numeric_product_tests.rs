//! Same-operator multiplication and division of numeric chunk locals.
//!
//! `local z = x * y` and `local z = x / y` plan as a fresh number when every
//! factor is a non-const numeric chunk local or a canonical decimal integer,
//! and at least one factor is such a local. A chain may have two or three
//! factors of one operator. The emitter reads those slots and does not fold
//! the product. Addition, subtraction, modulo, exponentiation, a mixed chain
//! and a four-factor chain keep their plan refusals.

use std::path::PathBuf;
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const MUL: &str = "\
local x = 2
local y = 3
local z = x * y
return z
";

const DIV: &str = "\
local x = 7
local y = 2
local z = x / y
return z
";

const CHAIN: &str = "\
local x = 2
local y = 3
local z = 2 * x * y
return z
";

fn strict_options() -> vm::CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn compile(source: &str) -> vm::CompiledProgram {
    vm::compile_source_with_flavor_and_options(source, SourceFlavor::Lua, strict_options())
        .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
}

fn write_source(label: &str, source: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "lua52-numeric-product-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write product source");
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

fn assert_no_folded(program: &vm::Program, code: &[Insn], folded: f64, listing: &str) {
    for insn in code.iter().filter(|insn| insn.op == OpCode::Ldc) {
        assert_ne!(
            constant(program, insn),
            Value::Float(folded),
            "the product was folded into a constant\n{listing}"
        );
    }
}

/// The two loads immediately before `op` are slot reads, not a folded constant.
fn assert_reads_slots(code: &[Insn], op: OpCode, listing: &str) {
    let index = code
        .iter()
        .position(|insn| insn.op == op)
        .unwrap_or_else(|| panic!("missing {op:?}\n{listing}"));
    assert!(index >= 2, "{listing}");
    assert_eq!(code[index - 2].op, OpCode::Ldloc, "{listing}");
    assert_eq!(code[index - 1].op, OpCode::Ldloc, "{listing}");
    assert_ne!(
        slot_byte(&code[index - 2]),
        slot_byte(&code[index - 1]),
        "the two factors are distinct slots\n{listing}"
    );
}

#[test]
fn public_cli_multiplies_two_numeric_locals() {
    assert_cli_stack("mul", MUL, "[Float(6.0)]");
}

#[test]
fn public_cli_divides_two_numeric_locals() {
    assert_cli_stack("div", DIV, "[Float(3.5)]");
}

#[test]
fn public_cli_multiplies_a_three_factor_chain() {
    assert_cli_stack("chain", CHAIN, "[Float(12.0)]");
}

#[test]
fn public_cli_accepts_a_literal_on_either_side() {
    assert_cli_stack(
        "mul-right",
        "local x = 3\nlocal z = x * 2\nreturn z\n",
        "[Float(6.0)]",
    );
    assert_cli_stack(
        "div-left",
        "local x = 8\nlocal z = 2 / x\nreturn z\n",
        "[Float(0.25)]",
    );
}

#[test]
fn emitter_reads_slots_and_does_not_fold() {
    let compiled = compile(MUL);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Mul), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Div), 0, "{listing}");
    assert_reads_slots(&code, OpCode::Mul, &listing);
    assert_no_folded(&compiled.program, &code, 6.0, &listing);

    let compiled = compile(DIV);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Div), 1, "{listing}");
    assert_eq!(count(&code, OpCode::Mul), 0, "{listing}");
    assert_reads_slots(&code, OpCode::Div, &listing);
    assert_no_folded(&compiled.program, &code, 3.5, &listing);

    let compiled = compile(CHAIN);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    assert_eq!(count(&code, OpCode::Mul), 2, "{listing}");
    assert_no_folded(&compiled.program, &code, 12.0, &listing);
    assert_no_folded(&compiled.program, &code, 6.0, &listing);
    let loads: Vec<_> = code
        .iter()
        .filter(|insn| insn.op == OpCode::Ldloc)
        .map(slot_byte)
        .collect();
    assert!(loads.len() >= 2, "the chain reads both locals\n{listing}");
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

#[test]
fn modulo_keeps_the_addition_refusal() {
    let source = "local x = 2\nlocal y = 3\nlocal z = x % y\nreturn z\n";
    refuse_expr(
        source,
        "x % y",
        "binary chain operator is not addition or subtraction",
    );
}

#[test]
fn exponentiation_keeps_the_right_associative_refusal() {
    let source = "local x = 2\nlocal y = 3\nlocal z = x ^ y\nreturn z\n";
    refuse_expr(source, "x ^ y", "right-associative binary operator");
}

#[test]
fn mixed_product_chain_is_refused_at_the_chain() {
    let source = "local x = 2\nlocal y = 3\nlocal z = x * y / 2\nreturn z\n";
    refuse_expr(
        source,
        "x * y / 2",
        "product chain mixes multiplication and division",
    );
}

#[test]
fn four_factor_chain_is_refused_at_the_chain() {
    let source = "local x = 2\nlocal z = x * 2 * 3 * 4\nreturn z\n";
    refuse_expr(
        source,
        "x * 2 * 3 * 4",
        "product chain has more than three factors",
    );
}

#[test]
fn string_boolean_and_table_operands_are_refused_at_the_operand() {
    let source = "local x = 2\nlocal z = x * \"a\"\nreturn z\n";
    refuse_expr(source, "\"a\"", "product operand is a string");
    let source = "local x = 2\nlocal z = x * true\nreturn z\n";
    refuse_expr(source, "true", "product operand is a boolean");
    let source = "local x = 2\nlocal z = x * {}\nreturn z\n";
    refuse_expr(source, "{}", "product operand is a table");
}

#[test]
fn global_name_operand_is_refused_at_the_name() {
    let source = "local x = 2\nlocal z = x * g\nreturn z\n";
    refuse_expr(source, "g", "product operand is a global name");
}

#[test]
fn const_local_operand_is_refused_at_the_use() {
    let source = "const x = 2\nlocal y = 3\nlocal z = x * y\nreturn z\n";
    let (chain, _) = at(source, "x * y");
    assert_plan_refusal(
        source,
        chain,
        chain + 1,
        "UnsupportedExpression",
        "product operand is a const local",
    );
}

#[test]
fn const_local_used_in_addition_is_still_refused_at_the_declaration() {
    let source = "const x = 2\nlocal y = 3\nlocal z = x + y\nreturn z\n";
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
fn all_literal_product_is_not_folded() {
    let source = "local z = 2 * 3\nreturn z\n";
    refuse_expr(
        source,
        "2 * 3",
        "binary chain operator is not addition or subtraction",
    );
}

#[test]
fn addition_of_two_locals_is_unchanged() {
    assert_cli_stack(
        "add",
        "local x = 2\nlocal y = 3\nlocal z = x + y\nreturn z\n",
        "[Float(5.0)]",
    );
}
