//! One sealed return of `"a" .. "b" .. "c"`.
//!
//! The parser already nests the right concatenation. The emitter calls
//! `concat_strings` on `"b"` and `"c"` first, then calls it again with `"a"`
//! and that result. The halt is `String("abc")`. The three literals are not
//! folded, and the chain is not associated left.
//!
//! One admitted runtime halt, which also pins that call order. One ordinary
//! two-literal halt stays with the ordinary planner: `return "ab" .. "cd"`
//! still stops at `String("abcd")`.
//!
//! Eight refusal categories, none adapted. No sibling owns them:
//! - another three-literal spelling
//! - an escaped left literal
//! - the single-quoted spelling
//! - a four-literal chain
//! - a parenthesized left operand
//! - a parenthesized inner concatenation
//! - a local initializer chain
//! - `return 1 + 1`
//!
//! The frozen `return 'a' .. 'b' .. 'c'` still refuses through `plan::plan`.

use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const CONCAT: &str = "lua_internal::concat_strings";
const CHAIN: &str =
    "string concatenation chains are not admitted; bind an inner result to a local first";
const PARENTHESIZED: &str = "string concatenation does not admit parenthesized operands";
const ADMITTED: &str = "return \"a\" .. \"b\" .. \"c\"\n";
const TWO_LITERALS: &str = "return \"ab\" .. \"cd\"\n";

fn strict_options() -> vm::CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn compile(source: &str) -> vm::CompiledProgram {
    vm::compile_source_with_flavor_and_options(source, SourceFlavor::Lua, strict_options())
        .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
}

fn write_source(label: &str, source: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "lua52-return-literal-concat-chain-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write return-literal-concat-chain source");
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

fn constant(program: &vm::Program, insn: &Insn) -> Value {
    let index = u32::from_le_bytes(insn.operand.as_slice().try_into().expect("ldc operand")) as usize;
    program
        .constants
        .get(index)
        .cloned()
        .unwrap_or_else(|| panic!("missing constant {index}"))
}

fn concat_calls(program: &vm::Program, code: &[Insn]) -> Vec<(usize, u8)> {
    let mut hits = Vec::new();
    for (index, insn) in code.iter().enumerate() {
        if insn.op != OpCode::Call {
            continue;
        }
        assert!(insn.operand.len() >= 3, "call operand");
        let import = u16::from_le_bytes(insn.operand[..2].try_into().expect("import index"));
        let name = program.imports[usize::from(import)].name.as_str();
        if name == CONCAT {
            hits.push((index, insn.operand[2]));
        }
    }
    hits
}

fn loaded_before(program: &vm::Program, code: &[Insn], end: usize) -> Vec<Value> {
    code[..end]
        .iter()
        .filter(|insn| insn.op == OpCode::Ldc)
        .map(|insn| constant(program, insn))
        .collect()
}

fn assert_right_associative(source: &str) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    let calls = concat_calls(&compiled.program, &code);
    assert_eq!(calls.len(), 2, "two concatenations, not a folded literal\n{listing}");
    assert_eq!(calls[0].1, 2, "inner concatenation arity\n{listing}");
    assert_eq!(calls[1].1, 2, "outer concatenation arity\n{listing}");
    assert!(calls[0].0 < calls[1].0, "{listing}");
    assert_eq!(
        loaded_before(&compiled.program, &code, calls[0].0),
        vec![Value::string("a"), Value::string("b"), Value::string("c")],
        "the right pair must be loaded before the first concatenation\n{listing}"
    );
    let between = &code[calls[0].0 + 1..calls[1].0];
    assert!(
        between.iter().all(|insn| insn.op != OpCode::Ldc),
        "a left-associative chain would load the third literal between the calls\n{listing}"
    );
    for folded in ["ab", "bc", "abc"] {
        for insn in code.iter().filter(|insn| insn.op == OpCode::Ldc) {
            assert_ne!(
                constant(&compiled.program, insn),
                Value::string(folded),
                "the concatenation was folded into {folded:?}\n{listing}"
            );
        }
    }
    let imports = compiled
        .program
        .imports
        .iter()
        .filter(|import| import.name == CONCAT)
        .count();
    assert_eq!(imports, 1, "the two calls share one concat_strings import\n{listing}");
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

fn refuse_expr(source: &str, needle: &str, shape: &str) {
    let (start, end) = at(source, needle);
    assert_plan_refusal(source, start, end, "UnsupportedExpression", shape);
}

#[test]
fn public_cli_concatenates_the_right_hand_side_first() {
    assert_source_stack("admitted", ADMITTED, "[String(\"abc\")]");
    assert_right_associative(ADMITTED);
}

#[test]
fn two_literal_return_stays_with_the_ordinary_planner() {
    assert_source_stack("two-literals", TWO_LITERALS, "[String(\"abcd\")]");
    let compiled = compile(TWO_LITERALS);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    let calls = concat_calls(&compiled.program, &code);
    assert_eq!(
        calls.len(),
        1,
        "a two-literal return is one concatenation, not this chain\n{listing}"
    );
    assert_eq!(calls[0].1, 2, "{listing}");
    let loaded = loaded_before(&compiled.program, &code, calls[0].0);
    assert!(
        loaded.contains(&Value::string("ab")) && loaded.contains(&Value::string("cd")),
        "the ordinary return must keep both literals\n{listing}"
    );
    assert!(
        !loaded.contains(&Value::string("abcd")),
        "the ordinary return must not fold\n{listing}"
    );
}

#[test]
fn another_three_literal_spelling_keeps_the_chain_refusal() {
    let source = "return \"x\" .. \"y\" .. \"z\"\n";
    refuse_expr(source, "\"y\" .. \"z\"", CHAIN);
}

#[test]
fn escaped_left_literal_keeps_the_chain_refusal() {
    let source = "return \"\\x61\" .. \"b\" .. \"c\"\n";
    refuse_expr(source, "\"b\" .. \"c\"", CHAIN);
}

#[test]
fn single_quoted_spelling_keeps_the_chain_refusal() {
    let source = "return 'a' .. 'b' .. 'c'\n";
    refuse_expr(source, "'b' .. 'c'", CHAIN);
}

#[test]
fn four_literal_chain_keeps_the_chain_refusal() {
    let source = "return \"a\" .. \"b\" .. \"c\" .. \"d\"\n";
    refuse_expr(source, "\"b\" .. \"c\" .. \"d\"", CHAIN);
}

#[test]
fn parenthesized_left_keeps_the_parenthesis_refusal() {
    let source = "return (\"a\") .. \"b\" .. \"c\"\n";
    refuse_expr(source, "(\"a\")", PARENTHESIZED);
}

#[test]
fn parenthesized_inner_keeps_the_parenthesis_refusal() {
    let source = "return \"a\" .. (\"b\" .. \"c\")\n";
    refuse_expr(source, "(\"b\" .. \"c\")", PARENTHESIZED);
}

#[test]
fn local_initializer_chain_keeps_the_chain_refusal() {
    let source = "local s = \"a\" .. \"b\" .. \"c\"\n";
    refuse_expr(source, "\"b\" .. \"c\"", CHAIN);
}

#[test]
fn one_plus_one_stays_a_non_call_refusal() {
    let source = "return 1 + 1\n";
    refuse_expr(source, "1 + 1", "non-call return value");
}
