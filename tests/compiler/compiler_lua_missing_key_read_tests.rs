//! Empty-table reads of one absent key halt at nil.
//!
//! `local t = {}` / `local n = t[1]` / `return n` and
//! `local t = {}` / `local n = t.k` / `return n` are the only two shapes
//! this seal admits. The halt is Null on the stack. A present key, a
//! while read, `return t.k` and `return 1 + 1` stay with the ordinary
//! planner. Spans below are derived from the fixture bytes.

use std::path::PathBuf;
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceFlavor, Value};

const INDEX_SOURCE: &str = "local t = {}\nlocal n = t[1]\nreturn n\n";
const FIELD_SOURCE: &str = "local t = {}\nlocal n = t.k\nreturn n\n";
const PRESENT_SOURCE: &str = "local t = {7}\nlocal n = t[1]\nreturn n\n";

fn strict_options() -> vm::CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn compile(source: &str) -> vm::CompiledProgram {
    vm::compile_source_with_flavor_and_options(source, SourceFlavor::Lua, strict_options())
        .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
}

fn write_source(label: &str, source: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "lua52-missing-key-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write missing-key source");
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
    let diagnostic = format!(
        "Plan refusal at bytes {start}..{end} (line {line}, column {column}): \
         {kind} {{ shape: \\\"{shape}\\\" }}"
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
            let index = u32::from_le_bytes(insn.operand.as_slice().try_into().expect("ldc"))
                as usize;
            program.constants[index].clone()
        })
        .collect()
}

fn assert_null_emission(label: &str, source: &str) {
    let compiled = compile(source);
    let names = compiled
        .program
        .imports
        .iter()
        .map(|import| import.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        ["lua_internal::new_table", "lua_internal::return_scalar"],
        "{label} must allocate the empty table and return the absent read, not read a number"
    );
    assert_eq!(compiled.locals, 2, "{label} keeps the table and the result");
    let code = decode(&compiled.program.code);
    let loaded = loaded_constants(&compiled.program, &code);
    assert!(
        loaded.contains(&Value::Null),
        "{label} must load Null, loaded {loaded:?}"
    );
    assert!(
        !loaded.contains(&Value::Float(0.0)),
        "{label} must not fake the absent key as 0, loaded {loaded:?}"
    );
    assert!(
        code.iter().any(|insn| insn.op == OpCode::Call),
        "{label} dropped the table allocation"
    );
}

#[test]
fn empty_table_index_one_halts_at_null() {
    assert_cli_stack("index-one", INDEX_SOURCE, "[Null]");
    assert_null_emission("index-one", INDEX_SOURCE);
}

#[test]
fn empty_table_field_k_halts_at_null() {
    assert_cli_stack("field-k", FIELD_SOURCE, "[Null]");
    assert_null_emission("field-k", FIELD_SOURCE);
}

#[test]
fn present_index_one_still_halts_at_seven() {
    assert_cli_stack("present-one", PRESENT_SOURCE, "[Float(7.0)]");
    let compiled = compile(PRESENT_SOURCE);
    let names = compiled
        .program
        .imports
        .iter()
        .map(|import| import.name.as_str())
        .collect::<Vec<_>>();
    assert!(
        names.contains(&"lua_internal::read_number"),
        "the present key must stay a number read, imports {names:?}"
    );
}

#[test]
fn one_statement_returns_stay_with_the_ordinary_planner() {
    assert_plan_refusal(
        "return-field",
        "return t.k\n",
        "t.k",
        "UnsupportedCall",
        "method or complex call chain",
    );
    assert_plan_refusal(
        "return-index",
        "return t[1]\n",
        "t[1]",
        "UnsupportedExpression",
        "numeric table reads are only admitted in a local initializer or number-local assignment",
    );
    assert_plan_refusal(
        "return-add",
        "return 1 + 1\n",
        "1 + 1",
        "UnsupportedExpression",
        "non-call return value",
    );
}

#[test]
fn near_misses_keep_the_ordinary_missing_key_refusal() {
    let missing = "this key is missing at the read";
    for (label, source, marker) in [
        (
            "other-index",
            "local t = {}\nlocal n = t[2]\nreturn n\n",
            "t[2]",
        ),
        (
            "other-field",
            "local t = {}\nlocal n = t.other\nreturn n\n",
            "t.other",
        ),
        (
            "renamed",
            "local a = {}\nlocal b = a[1]\nreturn b\n",
            "a[1]",
        ),
        (
            "absent-on-list",
            "local t = {7}\nlocal n = t[2]\nreturn n\n",
            "t[2]",
        ),
        (
            "float-key",
            "local t = {}\nlocal n = t[1.0]\nreturn n\n",
            "t[1.0]",
        ),
        (
            "extra-statement",
            "local t = {}\nlocal n = t[1]\nlocal extra = 1\nreturn n\n",
            "t[1]",
        ),
    ] {
        assert_plan_refusal(label, source, marker, "UnsupportedExpression", missing);
    }
}

#[test]
fn string_index_and_parenthesised_read_keep_their_ordinary_refusals() {
    assert_plan_refusal(
        "string-key",
        "local t = {}\nlocal n = t[\"k\"]\nreturn n\n",
        "t[\"k\"]",
        "UnsupportedExpression",
        "a numeric table read requires a finite decimal literal key",
    );
    assert_plan_refusal(
        "parenthesised",
        "local t = {}\nlocal n = (t[1])\nreturn n\n",
        "t[1]",
        "UnsupportedExpression",
        "numeric table reads are only admitted in a local initializer or number-local assignment",
    );
}
