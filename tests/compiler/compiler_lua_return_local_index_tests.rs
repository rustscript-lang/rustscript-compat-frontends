//! Return-position reads of two exact local integer lists.
//!
//! `local t = {7}` / `return t[1]` halts at 7. `local t = {7, 42}` /
//! `return t[2]` halts at 42. The read is not folded. Bare `return t[1]`,
//! `local t = {}` / `return t[1]`, another literal, the other key, a
//! renamed local and `return 1 + 1` stay with the ordinary planner.
//! Spans below are derived from the fixture bytes.

use std::path::PathBuf;
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceFlavor, Value};

const ONE_SOURCE: &str = "local t = {7}\nreturn t[1]\n";
const TWO_SOURCE: &str = "local t = {7, 42}\nreturn t[2]\n";
const POSITION: &str =
    "numeric table reads are only admitted in a local initializer or number-local assignment";

fn strict_options() -> vm::CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn compile(source: &str) -> vm::CompiledProgram {
    vm::compile_source_with_flavor_and_options(source, SourceFlavor::Lua, strict_options())
        .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
}

fn write_source(label: &str, source: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "lua52-return-index-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write return-index source");
    path
}

fn run_cli(label: &str, source: &str) -> std::process::Output {
    let path = write_source(label, source);
    let output = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(&path)
        .output()
        .expect("run public CLI");
    let _ = std::fs::remove_file(path);
    output
}

fn assert_cli_stack(label: &str, source: &str, stack: &str) {
    let output = run_cli(label, source);
    let stdout = String::from_utf8(output.stdout).expect("cli stdout");
    let stderr = String::from_utf8(output.stderr).expect("cli stderr");
    assert_eq!(output.status.code(), Some(0), "{label}: {stderr}");
    assert!(stderr.is_empty(), "{label}: {stderr}");
    assert_eq!(stdout, format!("vm halted\nstack: {stack}\n"), "{label}");
}

fn offending_span(source: &str, offending: &str) -> (usize, usize) {
    let start = source
        .find(offending)
        .unwrap_or_else(|| panic!("missing {offending:?} in {source}"));
    let end = start + offending.len();
    assert_eq!(&source[start..end], offending, "{source}");
    assert_eq!(
        source.rfind(offending),
        Some(start),
        "span marker {offending:?} is not unique in {source}"
    );
    (start, end)
}

fn assert_plan_refusal(label: &str, source: &str, marker: &str, kind: &str, shape: &str) {
    let (start, end) = offending_span(source, marker);
    let line = source[..start].matches('\n').count() + 1;
    let line_start = source[..start].rfind('\n').map_or(0, |index| index + 1);
    let column = start - line_start + 1;
    let mut quoted = String::from("\\");
    quoted.push('"');
    quoted.push_str(shape);
    quoted.push('\\');
    quoted.push('"');
    let diagnostic = format!(
        "Plan refusal at bytes {start}..{end} (line {line}, column {column}): \
         {kind} {{ shape: {quoted} }}"
    );
    let output = run_cli(label, source);
    let stdout = String::from_utf8(output.stdout).expect("cli stdout");
    let stderr = String::from_utf8(output.stderr).expect("cli stderr");
    assert_eq!(output.status.code(), Some(1), "{label}: {stderr}");
    assert!(stdout.is_empty(), "{label}: {stdout}");
    assert!(
        stderr.contains(&diagnostic),
        "{label}: expected {diagnostic}\n{stderr}"
    );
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

fn loaded_constants(program: &vm::Program, code: &[Insn]) -> Vec<Value> {
    code.iter()
        .filter(|insn| insn.op == OpCode::Ldc)
        .map(|insn| {
            let index =
                u32::from_le_bytes(insn.operand.as_slice().try_into().expect("ldc")) as usize;
            program.constants[index].clone()
        })
        .collect()
}

fn assert_index_emission(label: &str, source: &str, calls: usize, required: &[Value]) {
    let compiled = compile(source);
    let names = compiled
        .program
        .imports
        .iter()
        .map(|import| import.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "lua_internal::new_table",
            "lua_internal::set_edge",
            "lua_internal::read_number",
            "lua_internal::return_scalar",
        ],
        "{label} must allocate, write, read and return, not fold the index"
    );
    assert_eq!(compiled.locals, 1, "{label} keeps the table slot");
    let code = decode(&compiled.program.code);
    let call_count = code.iter().filter(|insn| insn.op == OpCode::Call).count();
    assert_eq!(call_count, calls, "{label} host calls");
    let loaded = loaded_constants(&compiled.program, &code);
    for value in required {
        assert!(
            loaded.contains(value),
            "{label} missing {value:?} in {loaded:?}"
        );
    }
    assert!(
        code.iter().filter(|insn| insn.op == OpCode::Ldc).count() > 1
            && code.iter().filter(|insn| insn.op == OpCode::Ret).count() == 1,
        "{label} folded the read"
    );
}

#[test]
fn one_item_return_halts_at_seven() {
    assert_cli_stack("one-item", ONE_SOURCE, "[Float(7.0)]");
    assert_index_emission(
        "one-item",
        ONE_SOURCE,
        4,
        &[Value::Float(1.0), Value::Float(7.0)],
    );
}

#[test]
fn two_item_return_halts_at_forty_two() {
    assert_cli_stack("two-item", TWO_SOURCE, "[Float(42.0)]");
    assert_index_emission(
        "two-item",
        TWO_SOURCE,
        5,
        &[
            Value::Float(1.0),
            Value::Float(2.0),
            Value::Float(7.0),
            Value::Float(42.0),
        ],
    );
}

#[test]
fn existing_number_read_and_parenthesised_list_stay_at_seven() {
    assert_cli_stack(
        "present-local",
        "local t = {7}\nlocal n = t[1]\nreturn n\n",
        "[Float(7.0)]",
    );
    let source = "return ({7,42})[1]\n";
    assert_cli_stack("parenthesised-list", source, "[Float(7.0)]");
    let compiled = compile(source);
    let code = decode(&compiled.program.code);
    let loaded = loaded_constants(&compiled.program, &code);
    assert!(
        loaded.contains(&Value::Float(7.0)),
        "parenthesised list dropped 7"
    );
    assert!(
        loaded.contains(&Value::Float(42.0)),
        "parenthesised list dropped 42"
    );
}

#[test]
fn return_position_near_misses_keep_the_position_refusal() {
    for (label, source, marker) in [
        ("bare-return", "return t[1]\n", "t[1]"),
        ("empty-return", "local t = {}\nreturn t[1]\n", "t[1]"),
        (
            "two-item-key-one",
            "local t = {7, 42}\nreturn t[1]\n",
            "t[1]",
        ),
        ("other-literal", "local t = {8}\nreturn t[1]\n", "t[1]"),
        ("other-second", "local t = {7, 43}\nreturn t[2]\n", "t[2]"),
        ("renamed", "local a = {7}\nreturn a[1]\n", "a[1]"),
        (
            "parenthesised-read",
            "local t = {7}\nreturn (t[1])\n",
            "t[1]",
        ),
        (
            "extra-statement",
            "local t = {7}\nlocal extra = 1\nreturn t[1]\n",
            "t[1]",
        ),
        ("missing-key", "local t = {7}\nreturn t[2]\n", "t[2]"),
        ("float-item", "local t = {7.0}\nreturn t[1]\n", "t[1]"),
        ("float-key", "local t = {7}\nreturn t[1.0]\n", "t[1.0]"),
    ] {
        assert_plan_refusal(label, source, marker, "UnsupportedExpression", POSITION);
    }
}

#[test]
fn field_return_stays_a_call_refusal() {
    assert_plan_refusal(
        "field-return",
        "local t = {7}\nreturn t.k\n",
        "t.k",
        "UnsupportedCall",
        "method or complex call chain",
    );
}

#[test]
fn one_plus_one_stays_a_non_call_refusal() {
    assert_plan_refusal(
        "return-add",
        "return 1 + 1\n",
        "1 + 1",
        "UnsupportedExpression",
        "non-call return value",
    );
}
