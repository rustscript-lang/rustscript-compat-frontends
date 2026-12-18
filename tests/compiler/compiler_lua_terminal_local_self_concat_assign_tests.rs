//! A terminal assignment of one string local concatenated with itself.
//!
//! `local s = "ab"; s = s .. s; return s` halts at `"abab"`. An empty
//! initialiser halts at `""`. `local s = "a"` halts at `"aa"`. A renamed
//! binding halts at `"xyxy"`. The emitter loads the declared slot twice, calls
//! `concat_strings` once, stores the result back into that slot, and the last
//! statement reads it. It does not fold.
//!
//! Four runtime halts: the fixture, empty, one character and a renamed
//! binding. Each pins the bytecode projection.
//!
//! Ten plan-phase refusals. Two listed shapes belong to a sibling seal, so
//! those refusals are near misses that sibling declines. Each of those
//! categories is also split: the unadapted source is a sibling halt, and the
//! refusal keeps the offending expression as the pinned span.
//! - `s = s .. t` stays with the two-local concat-assign seal, which requires
//!   two bindings and `..` of the first with the second in a four-statement
//!   chunk, and halts at `"abcd"`. The refusal adds an unused local, which
//!   that seal declines, and this seal requires one binding concatenated with
//!   itself.
//! - `s = s .. "cd"` stays with the literal concat-assign seal, which requires
//!   one binding and a canonical literal on the right in a three-statement
//!   chunk, and halts at `"abcd"`. The refusal adds an unused local, which
//!   that seal declines, and this seal requires both operands to be the same
//!   binding.
//!
//! The other eight are not adapted. No sibling owns them, so they stay
//! ordinary refusals and are not near misses: reversed operands, a literal on
//! the left, a chain, parenthesized operands, an escaped initialiser, a
//! numeric initialiser, an extra local and a const declaration.
//!
//! `return s .. s` stays with the ordinary terminal-return concatenation and
//! halts at `"abab"`. The frozen empty-then chunks are declined here and stay
//! with the ordinary planner.

use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, SourceError, SourceFlavor, SourcePathError, Value};

const POSITION: &str =
    "string concatenation is only admitted as a local initializer or terminal return value";
const CONCAT: &str = "lua_internal::concat_strings";
const EMPTY: &str = "local s = \"\"\ns = s .. s\nreturn s\n";
const ONE: &str = "local s = \"a\"\ns = s .. s\nreturn s\n";
const RENAMED: &str = "local x = \"xy\"\nx = x .. x\nreturn x\n";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-terminal-local-self-concat-assign.lua")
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
        "lua52-terminal-local-self-concat-assign-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write terminal-local-self-concat-assign source");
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

fn concat_call(program: &vm::Program, code: &[Insn]) -> (usize, u8) {
    let mut hits = Vec::new();
    for (index, insn) in code.iter().enumerate() {
        if insn.op != OpCode::Call {
            continue;
        }
        assert!(insn.operand.len() >= 3, "call operand");
        let import = u16::from_le_bytes(insn.operand[..2].try_into().expect("import index"));
        let name = program.imports[usize::from(import)].name.as_str();
        hits.push((index, name, insn.operand[2]));
    }
    assert_eq!(hits.len(), 1, "one host call, the concatenation");
    let (index, name, argc) = hits[0];
    assert_eq!(name, CONCAT);
    assert_eq!(argc, 2);
    (index, slot_byte(&code[index + 1]))
}

/// One concatenation of the declared slot with itself, stored back into that
/// slot. The terminal read loads it again. The folded result is not a constant
/// when it differs from the initialiser; when it equals the initialiser, that
/// constant appears once, as the declaration.
fn assert_self_concat_is_stored_back(source: &str, initialiser: &str, result: &str) {
    let compiled = compile(source);
    let listing = vm::disassemble_program(&compiled.program);
    let code = decode(&compiled.program.code);
    let (index, stored) = concat_call(&compiled.program, &code);
    assert!(index >= 2, "{listing}");
    let (left_load, right_load) = (&code[index - 2], &code[index - 1]);
    assert_eq!(left_load.op, OpCode::Ldloc, "{listing}");
    assert_eq!(right_load.op, OpCode::Ldloc, "{listing}");
    let slot = slot_byte(left_load);
    assert_eq!(slot, slot_byte(right_load), "{listing}");
    assert_eq!(code[index + 1].op, OpCode::Stloc, "{listing}");
    assert_eq!(
        stored, slot,
        "the concatenation must be stored back\n{listing}"
    );
    assert!(
        code[index + 2..]
            .iter()
            .any(|insn| insn.op == OpCode::Ldloc && slot_byte(insn) == slot),
        "the return must load the same slot\n{listing}"
    );
    let mut declared = 0usize;
    for window in code.windows(2) {
        if window[0].op == OpCode::Ldc
            && window[1].op == OpCode::Stloc
            && slot_byte(&window[1]) == slot
            && constant(&compiled.program, &window[0]) == Value::string(initialiser)
        {
            declared += 1;
        }
    }
    assert_eq!(
        declared, 1,
        "the declared literal must be stored once\n{listing}"
    );
    if result != initialiser {
        for insn in code.iter().filter(|insn| insn.op == OpCode::Ldc) {
            assert_ne!(
                constant(&compiled.program, insn),
                Value::string(result),
                "the concatenation was folded into a constant\n{listing}"
            );
        }
    } else {
        let copies = code
            .iter()
            .filter(|insn| insn.op == OpCode::Ldc)
            .filter(|insn| constant(&compiled.program, insn) == Value::string(result))
            .count();
        assert_eq!(
            copies, 1,
            "the equal result must not be a second constant\n{listing}"
        );
    }
}

#[test]
fn public_cli_concatenates_the_fixture_with_itself() {
    let source = std::fs::read_to_string(fixture()).expect("fixture");
    assert_cli_stack("fixture", &fixture(), "[String(\"abab\")]");
    assert_self_concat_is_stored_back(&source, "ab", "abab");
    let compiled = compile_path(&fixture());
    assert_eq!(compiled.program.imports.len(), 1);
}

#[test]
fn public_cli_concatenates_the_empty_string_with_itself() {
    assert_source_stack("empty", EMPTY, "[String(\"\")]");
    assert_self_concat_is_stored_back(EMPTY, "", "");
}

#[test]
fn public_cli_concatenates_one_character_with_itself() {
    assert_source_stack("one", ONE, "[String(\"aa\")]");
    assert_self_concat_is_stored_back(ONE, "a", "aa");
}

#[test]
fn public_cli_concatenates_a_renamed_binding_with_itself() {
    assert_source_stack("renamed", RENAMED, "[String(\"xyxy\")]");
    assert_self_concat_is_stored_back(RENAMED, "xy", "xyxy");
}

#[test]
fn return_of_a_self_concatenation_stays_with_the_ordinary_return() {
    assert_source_stack(
        "return-self",
        "local s = \"ab\"\nreturn s .. s\n",
        "[String(\"abab\")]",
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

/// A four-statement `s = s .. t` belongs to the two-local concat-assign seal
/// and halts at `"abcd"`. An unused local makes that seal decline, and the
/// two operands are not one binding.
#[test]
fn two_local_concat_after_an_unused_local_keeps_the_position_refusal() {
    let source = "local s = \"ab\"\nlocal t = \"cd\"\nlocal u = 1\ns = s .. t\nreturn s\n";
    refuse_expr(source, "s .. t", POSITION);
}

#[test]
fn two_local_concat_stays_with_the_two_local_concat_assign_seal() {
    assert_source_stack(
        "two-local-kept",
        "local s = \"ab\"\nlocal t = \"cd\"\ns = s .. t\nreturn s\n",
        "[String(\"abcd\")]",
    );
}

/// A three-statement `s = s .. "cd"` belongs to the literal concat-assign seal
/// and halts at `"abcd"`. An unused local makes that seal decline, and the
/// right operand is not the same binding.
#[test]
fn literal_concat_after_an_unused_local_keeps_the_position_refusal() {
    let source = "local s = \"ab\"\nlocal u = 1\ns = s .. \"cd\"\nreturn s\n";
    refuse_expr(source, "s .. \"cd\"", POSITION);
}

#[test]
fn literal_concat_stays_with_the_literal_concat_assign_seal() {
    assert_source_stack(
        "literal-kept",
        "local s = \"ab\"\ns = s .. \"cd\"\nreturn s\n",
        "[String(\"abcd\")]",
    );
}

#[test]
fn reversed_operands_keep_the_position_refusal() {
    let source = "local s = \"ab\"\nlocal t = \"cd\"\ns = t .. s\nreturn s\n";
    refuse_expr(source, "t .. s", POSITION);
}

#[test]
fn literal_on_the_left_keeps_the_position_refusal() {
    let source = "local s = \"ab\"\ns = \"cd\" .. s\nreturn s\n";
    refuse_expr(source, "\"cd\" .. s", POSITION);
}

#[test]
fn a_chain_keeps_the_position_refusal() {
    let source = "local s = \"ab\"\ns = s .. s .. s\nreturn s\n";
    refuse_expr(source, "s .. s .. s", POSITION);
}

#[test]
fn parenthesized_operands_keep_the_position_refusal() {
    let source = "local s = \"ab\"\ns = (s) .. s\nreturn s\n";
    refuse_expr(source, "(s) .. s", POSITION);
}

#[test]
fn an_escaped_initialiser_keeps_the_position_refusal() {
    let source = "local s = \"\\x61b\"\ns = s .. s\nreturn s\n";
    refuse_expr(source, "s .. s", POSITION);
}

#[test]
fn a_numeric_initialiser_keeps_the_position_refusal() {
    let source = "local s = 2\ns = s .. s\nreturn s\n";
    refuse_expr(source, "s .. s", POSITION);
}

#[test]
fn an_extra_local_keeps_the_position_refusal() {
    let source = "local s = \"ab\"\nlocal u = 1\ns = s .. s\nreturn s\n";
    refuse_expr(source, "s .. s", POSITION);
}

#[test]
fn const_local_keeps_the_const_declaration_refusal() {
    let source = "const s = \"ab\"\nlocal t = \"cd\"\nt = t .. s\nreturn t\n";
    let (decl, _) = at(source, "const s");
    let name = decl + "const ".len();
    assert_plan_refusal(
        source,
        name,
        name + 1,
        "UnsupportedStatement",
        "const local",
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
