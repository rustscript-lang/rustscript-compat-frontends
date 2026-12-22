//! Execution values the sealed entry must halt on.
//!
//! `return 7/2` is float division, not a folded 3.5. `return -5 % 3` is Lua
//! floor remainder, not Core truncating remainder. `return 0 and "yes"` keeps
//! the string because zero is truthy. `return -2^2` is the negation of a
//! power, and `return 2^3^2` is right-associative. None of those powers is
//! folded. `return 1 + 1` stays refused. A local plus two literal operands
//! stays with the existing non-call refusal.

use std::path::PathBuf;
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{OpCode, Value};

fn strict_options() -> vm::CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn compile(source: &str) -> vm::CompiledProgram {
    vm::compile_source_with_flavor_and_options(
        source,
        pd_vm_compat_frontends::LUA_FLAVOR,
        strict_options(),
    )
    .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
}

fn write_source(label: &str, source: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "lua52-exec-values-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write exec-values source");
    path
}

fn assert_cli_stack(label: &str, source: &str, stack: &str) {
    let path = write_source(label, source);
    let output = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(&path)
        .output()
        .expect("run public CLI");
    let stdout = String::from_utf8(output.stdout).expect("cli stdout");
    let stderr = String::from_utf8(output.stderr).expect("cli stderr");
    assert!(
        output.status.success(),
        "{label} failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains(stack),
        "{label} stack\nexpected {stack}\nstdout:\n{stdout}"
    );
    let _ = std::fs::remove_file(path);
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

fn constants(program: &vm::Program, code: &[Insn]) -> Vec<Value> {
    code.iter()
        .filter(|insn| insn.op == OpCode::Ldc)
        .map(|insn| {
            let index =
                u32::from_le_bytes(insn.operand.as_slice().try_into().expect("ldc")) as usize;
            program.constants[index].clone()
        })
        .collect()
}

fn host_call_positions(program: &vm::Program, code: &[Insn], import_name: &str) -> Vec<usize> {
    let Some(target) = program
        .imports
        .iter()
        .position(|import| import.name == import_name)
    else {
        return Vec::new();
    };
    code.iter()
        .enumerate()
        .filter_map(|(pos, insn)| {
            if insn.op != OpCode::Call || insn.operand.len() < 2 {
                return None;
            }
            let index = u16::from_le_bytes([insn.operand[0], insn.operand[1]]) as usize;
            (index == target).then_some(pos)
        })
        .collect()
}

#[test]
fn seven_divided_by_two_halts_at_three_and_a_half() {
    let source = "return 7/2\n";
    assert_cli_stack("div", source, "[Float(3.5)]");
    let compiled = compile(source);
    let code = decode(&compiled.program.code);
    let listing = vm::disassemble_program(&compiled.program);
    assert_eq!(
        host_call_positions(&compiled.program, &code, "lua_call::guest_bin").len(),
        1,
        "{listing}"
    );
    assert!(
        !constants(&compiled.program, &code).contains(&Value::Float(3.5)),
        "the quotient was folded\n{listing}"
    );
}

#[test]
fn negated_five_modulo_three_halts_at_one() {
    let source = "return -5 % 3\n";
    assert_cli_stack("mod", source, "[Float(1.0)]");
    let compiled = compile(source);
    let code = decode(&compiled.program.code);
    let listing = vm::disassemble_program(&compiled.program);
    assert!(
        !host_call_positions(&compiled.program, &code, "lua_call::guest_un").is_empty(),
        "{listing}"
    );
    assert!(
        !host_call_positions(&compiled.program, &code, "lua_call::guest_bin").is_empty(),
        "{listing}"
    );
    assert_eq!(count(&code, OpCode::Mod), 0, "{listing}");
    assert!(
        !constants(&compiled.program, &code).contains(&Value::Float(1.0)),
        "the remainder was folded\n{listing}"
    );
}

#[test]
fn zero_and_yes_halts_at_the_string() {
    let source = "return 0 and \"yes\"\n";
    assert_cli_stack("and", source, "[Bytes([121, 101, 115])]");
    let compiled = compile(source);
    let code = decode(&compiled.program.code);
    let listing = vm::disassemble_program(&compiled.program);
    assert!(count(&code, OpCode::Brfalse) >= 1, "{listing}");
    assert!(
        constants(&compiled.program, &code).contains(&Value::Bytes(b"yes".to_vec().into())),
        "{listing}"
    );
}

#[test]
fn negated_two_squared_halts_at_negative_four() {
    let source = "return -2^2\n";
    assert_cli_stack("neg-pow", source, "[Float(-4.0)]");
    let compiled = compile(source);
    let code = decode(&compiled.program.code);
    let listing = vm::disassemble_program(&compiled.program);
    let pow = *host_call_positions(&compiled.program, &code, "lua_call::guest_bin")
        .first()
        .expect("pow");
    let neg = *host_call_positions(&compiled.program, &code, "lua_call::guest_un")
        .first()
        .expect("neg");
    assert!(pow < neg, "negation must follow the power\n{listing}");
    assert!(
        !constants(&compiled.program, &code).contains(&Value::Float(-4.0)),
        "the power was folded\n{listing}"
    );
}

#[test]
fn two_to_the_three_to_the_two_halts_at_512() {
    let source = "return 2^3^2\n";
    assert_cli_stack("right-pow", source, "[Float(512.0)]");
    let compiled = compile(source);
    let code = decode(&compiled.program.code);
    let listing = vm::disassemble_program(&compiled.program);
    let pow_calls = host_call_positions(&compiled.program, &code, "lua_call::guest_bin");
    assert_eq!(pow_calls.len(), 2, "{listing}");
    let loaded: Vec<Value> = constants(&compiled.program, &code);
    assert!(
        !loaded.contains(&Value::Float(512.0)),
        "the power was folded\n{listing}"
    );
    assert!(
        !loaded.contains(&Value::Float(64.0)),
        "the power was associated left\n{listing}"
    );
    let first_call = pow_calls[0];
    let before_floats: Vec<Value> = code[..first_call]
        .iter()
        .filter(|insn| insn.op == OpCode::Ldc)
        .map(|insn| {
            let index =
                u32::from_le_bytes(insn.operand.as_slice().try_into().expect("ldc")) as usize;
            compiled.program.constants[index].clone()
        })
        .filter(|value| matches!(value, Value::Float(_)))
        .collect();
    assert_eq!(
        before_floats,
        vec![Value::Float(2.0), Value::Float(3.0), Value::Float(2.0)],
        "right-associative power evaluates the base, then the inner power\n{listing}"
    );
}

#[test]
fn parenthesised_list_index_halts_at_seven() {
    let source = "return ({7,42})[1]\n";
    assert_cli_stack("list-index", source, "[Float(7.0)]");
    let compiled = compile(source);
    let code = decode(&compiled.program.code);
    let listing = vm::disassemble_program(&compiled.program);
    assert!(count(&code, OpCode::Call) >= 4, "{listing}");
    let loaded = constants(&compiled.program, &code);
    assert!(loaded.contains(&Value::Float(7.0)), "{listing}");
    assert!(loaded.contains(&Value::Float(42.0)), "{listing}");
    assert!(
        !host_call_positions(&compiled.program, &code, "lua_table::new").is_empty()
            && !host_call_positions(&compiled.program, &code, "lua_call::guest_get").is_empty(),
        "the index was folded\n{listing}"
    );
}

#[test]
fn missing_object_key_halts_at_nil() {
    let source = "local owner = {}\nlocal absent = {}\nreturn rawget(owner, absent)\n";
    assert_cli_stack("missing-key", source, "[Null]");
}

#[test]
fn nil_deletes_the_key() {
    let source = "local t = {1, 2, 3}\nt[3] = nil\nreturn #t\n";
    assert_cli_stack("nil-delete", source, "[Float(2.0)]");
}

#[test]
fn alias_write_is_visible() {
    let source = "local t = {7}\nlocal alias = t\nalias[1] = 9\nlocal seen = t[1]\nreturn seen\n";
    assert_cli_stack("alias", source, "[Float(9.0)]");
}

#[test]
fn parallel_index_assignment_saves_values_first() {
    let source = "local t = {1, 2}\nt[1], t[2] = t[2], t[1]\nlocal seen = t[2]\nreturn seen\n";
    assert_cli_stack("parallel", source, "[Float(1.0)]");
}
