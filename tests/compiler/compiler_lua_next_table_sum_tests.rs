//! The `next`-driven generic-for sum at the production strict file entry.
//!
//! The sealed shape is `local t = {}` / one literal numeric write /
//! `local total = INITIAL` / `for k, v in next, t do total = total + v end` /
//! `return total`. `INITIAL` is a decimal literal or one unary minus of a
//! decimal literal. Lua 5.2 evaluates `for k, v in next, t` as one `next(t,
//! nil)` step per live entry, so a private table with exactly one literal
//! entry yields exactly one iteration with the literal key and the stored
//! value. The fixtures pin eight parameter points of that same shape:
//! `strict-next-table-sum.lua` is key 1 with value 7 and a zero seed and
//! halts at `[Float(7.0)]`; `strict-next-table-sum-key-zero.lua` is key 0
//! with value 5 and a zero seed and halts at `[Float(5.0)]`;
//! `strict-next-table-sum-key-three-initial-ten.lua` is key 3 with value 7
//! and a seed of 10 and halts at `[Float(17.0)]`;
//! `strict-next-table-sum-key-thirty-two.lua` is key 32 with value 4 and a
//! zero seed and halts at `[Float(4.0)]`;
//! `strict-next-table-sum-key-sixteen-initial-seven.lua` is key 16 with
//! value 3 and a seed of 7 and halts at `[Float(10.0)]`;
//! `strict-next-table-sum-key-zero-initial-minus-ten.lua` is key 0 with
//! value 5 and a seed of -10 and halts at `[Float(-5.0)]`;
//! `strict-next-table-sum-key-three-initial-minus-ten.lua` is key 3 with
//! value 7 and a seed of -10 and halts at `[Float(-3.0)]`;
//! `strict-next-table-sum-key-one-initial-minus-five.lua` is key 1 with
//! value 5 and a seed of -5 and halts at `[Float(0.0)]`.
//!
//! The control test steps the product VM at fuel 1 to the numeric-read
//! boundary, so the emitted program is observed passing the literal key and
//! receiving the stored value rather than returning a folded constant. A
//! near-miss that still reaches the loop keeps the original strict refusal at
//! plan phase over the whole generic-for statement. A seed that is a unary
//! minus over a variable, `-(2^53)`, or a double negation is refused at plan
//! phase on the initializer itself.

use std::path::{Path, PathBuf};

use pd_vm_compat_frontends::{
    LuaCollection, install_lua_runtime, register_lua_hosts, strict_lua_compile_options,
};
use vm::{
    CompileSourceFileOptions, HostFunctionRegistry, OpCode, SourceError, SourceFlavor,
    SourcePathError, Value, Vm, VmStatus, VmYieldReason,
};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/luajit/strict-next-table-sum.lua")
}

fn strict_options() -> CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn compile_fixture() -> vm::CompiledProgram {
    vm::compile_source_file_with_options(fixture(), strict_options())
        .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
}

fn bind(compiled: vm::CompiledProgram) -> Vm {
    let mut vm = Vm::new(compiled.program.with_local_count(compiled.locals));
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("canonical host registration");
    registry
        .bind_vm_cached(&mut vm)
        .expect("exact schema binding");
    install_lua_runtime(&mut vm, LuaCollection::Enabled).expect("canonical per-VM state");
    vm
}

/// One decoded VMBC instruction: absolute ip, opcode and its raw operands.
type Decoded = (usize, OpCode, Vec<u8>);

fn decode(code: &[u8]) -> Vec<Decoded> {
    let mut ip = 0;
    let mut out = Vec::new();
    while ip < code.len() {
        let op = OpCode::try_from(code[ip]).expect("known opcode");
        let next = ip + 1 + op.operand_len();
        out.push((ip, op, code[ip + 1..next].to_vec()));
        ip = next;
    }
    out
}

/// The static `Call` operand is `import:u16` little-endian then `argc:u8`.
fn call_import(operands: &[u8]) -> usize {
    usize::from(operands[0]) | (usize::from(operands[1]) << 8)
}

fn import_index(program: &vm::Program, name: &str) -> usize {
    program
        .imports
        .iter()
        .position(|import| import.name == name)
        .unwrap_or_else(|| panic!("program has no {name} import"))
}

/// The sealed chunk imports exactly the four compiler operations in
/// first-use order and keeps two locals: the private table and the sum.
#[test]
fn strict_next_table_sum_projects_the_four_compiler_operations() {
    let compiled = compile_fixture();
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
        ]
    );
    assert_eq!(compiled.locals, 2, "the loop variables take no slot");
    eprintln!(
        "NEXT_TABLE_SUM imports={names:?} locals={}",
        compiled.locals
    );
}

/// One live entry means one traversal step: the read is performed once with
/// the literal key and the stored value, and the chunk halts with 7.
#[test]
fn strict_next_table_sum_halts_with_seven() {
    let compiled = compile_fixture();
    let mut guest = bind(compiled);
    assert_eq!(guest.run().expect("fixture run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(7.0)]);
    eprintln!("NEXT_TABLE_SUM fixture=strict-next-table-sum.lua status=Halted result=7");
}

/// The same program observed at the single numeric-read boundary: the pushed
/// key is the literal index 1 and the returned value is the stored 7. A
/// second read boundary does not exist for this chunk.
#[test]
fn strict_next_table_sum_reads_the_live_entry_once() {
    let compiled = compile_fixture();
    let read = import_index(&compiled.program, "lua_internal::read_number");
    let code = decode(&compiled.program.code);
    let reads = code
        .windows(2)
        .filter_map(|rows| match rows {
            [(ip, OpCode::Call, operands), (next_ip, ..)] if call_import(operands) == read => {
                assert_eq!(operands[2], 2, "the read takes the owner and one key");
                Some((*ip, *next_ip))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(reads.len(), 1, "one live entry is one traversal step");
    let [(read_ip, after_ip)] = reads[..] else {
        unreachable!("exactly one read boundary")
    };

    let mut guest = bind(compiled);
    guest.set_fuel_check_interval(1).unwrap();
    let run_to = |guest: &mut Vm, target| {
        for _ in 0..128 {
            guest.set_fuel(1);
            assert_eq!(guest.run().unwrap(), VmStatus::Yielded);
            assert_eq!(guest.last_yield_reason(), Some(VmYieldReason::Fuel));
            if guest.ip() == target {
                return;
            }
        }
        panic!("did not reach the numeric-read boundary at {target}");
    };
    run_to(&mut guest, read_ip);
    assert_eq!(
        guest.stack().last(),
        Some(&Value::Float(1.0)),
        "the traversal passes the literal key as `k`"
    );
    run_to(&mut guest, after_ip);
    assert_eq!(
        guest.stack().last(),
        Some(&Value::Float(7.0)),
        "the traversal yields the stored value as `v`"
    );
    guest.clear_fuel();
    assert_eq!(guest.run().unwrap(), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(7.0)]);
}

/// Compile one inline source through the strict entry. A shape outside the
/// seal keeps the original plan refusal, which the entry reports as a parse
/// error with the plan message.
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

/// A near-miss keeps the plan refusal over the whole generic-for statement,
/// whose span starts at the loop header in these sources.
fn assert_refused(source: &str) {
    let loop_header = source.find("for ").expect("loop header");
    let error = refusal(source);
    assert!(
        error.message.contains("Plan refusal at bytes"),
        "{source}\n{}",
        error.message
    );
    assert!(
        error
            .message
            .contains(r#"UnsupportedStatement { shape: "generic for" }"#),
        "{source}\n{}",
        error.message
    );
    let span = error.span.expect("plan span");
    assert_eq!(span.lo, loop_header, "{source}\n{}", error.message);
    assert_eq!(
        error.line,
        source[..loop_header].matches('\n').count() + 1,
        "{source}"
    );
}

/// A signed seed that is not one unary minus of a number literal stays a plan
/// refusal. The plan message cites the initializer; the entry then reports the
/// whole line. Both spans are taken from the source bytes.
fn assert_signed_seed_refused(source: &str, initial: &str) {
    let marker = format!("local total = {initial}");
    let line_start = source.find(&marker).expect("initializer");
    let start = line_start + "local total = ".len();
    let end = start + initial.len();
    let line_end = source[line_start..]
        .find('\n')
        .map(|offset| line_start + offset)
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
            .contains(r#"UnsupportedExpression { shape: "non-table local initializer" }"#),
        "{source}\n{}",
        error.message
    );
    let span = error.span.expect("plan span");
    assert_eq!(span.lo, line_start, "{source}\n{}", error.message);
    assert_eq!(span.hi, line_end, "{source}\n{}", error.message);
    assert_eq!(
        source.get(start..end),
        Some(initial),
        "{source}\n{}",
        error.message
    );
    assert_eq!(
        error.line,
        source[..start].matches('\n').count() + 1,
        "{source}"
    );
}

#[test]
fn strict_next_table_sum_refuses_a_unary_minus_over_a_variable() {
    assert_signed_seed_refused(
        "local t = {}\nt[1] = 5\nlocal total = -t\nfor k, v in next, t do\n  total = total + v\nend\nreturn total\n",
        "-t",
    );
}

#[test]
fn strict_next_table_sum_refuses_a_unary_minus_of_two_to_the_fifty_three() {
    assert_signed_seed_refused(
        "local t = {}\nt[1] = 5\nlocal total = -(2^53)\nfor k, v in next, t do\n  total = total + v\nend\nreturn total\n",
        "-(2^53)",
    );
}

#[test]
fn strict_next_table_sum_refuses_a_double_negation() {
    assert_signed_seed_refused(
        "local t = {}\nt[1] = 5\nlocal total = -(-10)\nfor k, v in next, t do\n  total = total + v\nend\nreturn total\n",
        "-(-10)",
    );
}

#[test]
fn strict_next_table_sum_keeps_the_single_entry_boundary() {
    let cases = [
        // A second live entry cannot be one traversal step.
        "local t = {}\nt[1] = 7\nt[2] = 9\nlocal total = 0\nfor k, v in next, t do\n  total = total + v\nend\nreturn total\n",
        // A constructor with fields is not the empty private table.
        "local t = {7}\nlocal total = 0\nfor k, v in next, t do\n  total = total + v\nend\nreturn total\n",
        // The accumulator must follow the certified table schedule.
        "local total = 0\nlocal t = {}\nt[1] = 7\nfor k, v in next, t do\n  total = total + v\nend\nreturn total\n",
        // A non-integer key leaves the bounded integer schedule.
        "local t = {}\nt[1.5] = 7\nlocal total = 0\nfor k, v in next, t do\n  total = total + v\nend\nreturn total\n",
        // Keys are bounded to 0..=32.
        "local t = {}\nt[33] = 7\nlocal total = 0\nfor k, v in next, t do\n  total = total + v\nend\nreturn total\n",
        // Three loop variables are not the two-variable traversal.
        "local t = {}\nt[1] = 7\nlocal total = 0\nfor k, v, w in next, t do\n  total = total + v\nend\nreturn total\n",
        // The iterator triple must be the two expressions `next, t`.
        "local t = {}\nt[1] = 7\nlocal total = 0\nfor k, v in next(t) do\n  total = total + v\nend\nreturn total\n",
        // The body may read only the value, never the key.
        "local t = {}\nt[1] = 7\nlocal total = 0\nfor k, v in next, t do\n  total = total + k\nend\nreturn total\n",
        // The accumulator is the left operand and the only target.
        "local t = {}\nt[1] = 7\nlocal total = 0\nfor k, v in next, t do\n  total = v + total\nend\nreturn total\n",
        // A shadowed `next` selects a different callable.
        "local t = {}\nt[1] = 7\nlocal total = 0\nlocal next = 1\nfor k, v in next, t do\n  total = total + v\nend\nreturn total\n",
        // A visible lexical `_ENV` moves the free-name lookup out of reach.
        "local t = {}\nt[1] = 7\nlocal total = 0\nlocal _ENV = 1\nfor k, v in next, t do\n  total = total + v\nend\nreturn total\n",
        // The loop must be the penultimate statement.
        "local t = {}\nt[1] = 7\nlocal total = 0\nfor k, v in next, t do\n  total = total + v\nend\nt[1] = 9\nreturn total\n",
        // A missing terminal return is outside the witness.
        "local t = {}\nt[1] = 7\nlocal total = 0\nfor k, v in next, t do\n  total = total + v\nend\n",
    ];
    for source in cases {
        assert_refused(source);
    }
}

/// A fixture path under the shared strict LuaJIT fixture directory.
fn named_fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit")
        .join(name)
}

/// Compile one parameterised fixture through the same strict file entry.
fn compile_named_fixture(name: &str) -> vm::CompiledProgram {
    vm::compile_source_file_with_options(named_fixture(name), strict_options())
        .unwrap_or_else(|error| panic!("strict compile failed for {name}: {error}"))
}

/// The admitted five-statement shape: an empty private table, one literal
/// numeric write, the literal accumulator seed, the `next` traversal and the
/// terminal return. The bytes must match exactly, so a fixture cannot drift
/// into a shape the witness would refuse.
fn assert_admitted_shape(name: &str, key: &str, value: &str, initial: &str) {
    let source = std::fs::read_to_string(named_fixture(name))
        .unwrap_or_else(|error| panic!("read {name}: {error}"));
    assert_eq!(
        source,
        format!(
            "local t = {{}}\nt[{key}] = {value}\nlocal total = {initial}\n\
             for k, v in next, t do\n    total = total + v\nend\nreturn total\n"
        ),
        "{name} left the admitted five-statement shape"
    );
}

/// The parameterised witness still projects exactly the four compiler
/// operations in first-use order and two emitted locals.
fn assert_four_operation_projection(compiled: &vm::CompiledProgram) {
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
        ]
    );
    assert_eq!(compiled.locals, 2, "the loop variables take no slot");
}

/// Key 0 is inside the admitted numeric schedule: the one traversal step
/// reads the stored 5 and the zero seed leaves the sum at 5.
#[test]
fn strict_next_table_sum_halts_with_five_at_key_zero() {
    assert_admitted_shape("strict-next-table-sum-key-zero.lua", "0", "5", "0");
    let compiled = compile_named_fixture("strict-next-table-sum-key-zero.lua");
    assert_four_operation_projection(&compiled);
    let mut guest = bind(compiled);
    assert_eq!(guest.run().expect("fixture run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(5.0)]);
}

/// A non-zero seed proves the accumulator initialiser participates: key 3
/// stores 7, the seed is 10, and the chunk halts with 17.
#[test]
fn strict_next_table_sum_halts_with_seventeen_from_initial_ten() {
    assert_admitted_shape(
        "strict-next-table-sum-key-three-initial-ten.lua",
        "3",
        "7",
        "10",
    );
    let compiled = compile_named_fixture("strict-next-table-sum-key-three-initial-ten.lua");
    assert_four_operation_projection(&compiled);
    let mut guest = bind(compiled);
    assert_eq!(guest.run().expect("fixture run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(17.0)]);
}

/// Key 32 is the inclusive upper bound of the admitted numeric schedule: the
/// one traversal step reads the stored 4 and the zero seed leaves the sum at 4.
#[test]
fn strict_next_table_sum_halts_with_four_at_key_thirty_two() {
    assert_admitted_shape("strict-next-table-sum-key-thirty-two.lua", "32", "4", "0");
    let compiled = compile_named_fixture("strict-next-table-sum-key-thirty-two.lua");
    assert_four_operation_projection(&compiled);
    let mut guest = bind(compiled);
    assert_eq!(guest.run().expect("fixture run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(4.0)]);
}

/// Key 16 with a non-zero seed: the stored 3 is added to 7 and the chunk halts
/// with 10.
#[test]
fn strict_next_table_sum_halts_with_ten_from_initial_seven() {
    assert_admitted_shape(
        "strict-next-table-sum-key-sixteen-initial-seven.lua",
        "16",
        "3",
        "7",
    );
    let compiled = compile_named_fixture("strict-next-table-sum-key-sixteen-initial-seven.lua");
    assert_four_operation_projection(&compiled);
    let mut guest = bind(compiled);
    assert_eq!(guest.run().expect("fixture run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(10.0)]);
}

/// Key 0 with a negative seed: the stored 5 is added to -10 and the chunk
/// halts with -5.
#[test]
fn strict_next_table_sum_halts_with_minus_five_from_initial_minus_ten() {
    assert_admitted_shape(
        "strict-next-table-sum-key-zero-initial-minus-ten.lua",
        "0",
        "5",
        "-10",
    );
    let compiled = compile_named_fixture("strict-next-table-sum-key-zero-initial-minus-ten.lua");
    assert_four_operation_projection(&compiled);
    let mut guest = bind(compiled);
    assert_eq!(guest.run().expect("fixture run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(-5.0)]);
}

/// Key 3 with a negative seed: the stored 7 is added to -10 and the chunk
/// halts with -3.
#[test]
fn strict_next_table_sum_halts_with_minus_three_from_initial_minus_ten() {
    assert_admitted_shape(
        "strict-next-table-sum-key-three-initial-minus-ten.lua",
        "3",
        "7",
        "-10",
    );
    let compiled = compile_named_fixture("strict-next-table-sum-key-three-initial-minus-ten.lua");
    assert_four_operation_projection(&compiled);
    let mut guest = bind(compiled);
    assert_eq!(guest.run().expect("fixture run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(-3.0)]);
}

/// Key 1 with a seed that cancels the stored value: 5 added to -5 halts at 0.
#[test]
fn strict_next_table_sum_halts_with_zero_from_initial_minus_five() {
    assert_admitted_shape(
        "strict-next-table-sum-key-one-initial-minus-five.lua",
        "1",
        "5",
        "-5",
    );
    let compiled = compile_named_fixture("strict-next-table-sum-key-one-initial-minus-five.lua");
    assert_four_operation_projection(&compiled);
    let mut guest = bind(compiled);
    assert_eq!(guest.run().expect("fixture run"), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(0.0)]);
}
