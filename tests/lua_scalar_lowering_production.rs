//! Strict Lua → Core VMBC → exact Lua registry → VM.
use pd_vm_compat_frontends::{LuaCollection, register_lua_hosts, strict_lua_compile_options};
use vm::bytecode::OpCode;
use vm::{HostFunctionRegistry, JitConfig, Program, Value, Vm, VmStatus};

fn compile(source: &str) -> Program {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "a1-scalar-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("main.lua");
    std::fs::write(&path, source).unwrap();
    let result = vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap());
    std::fs::remove_dir_all(dir).unwrap();
    let compiled = result.unwrap();
    vm::vmbc::decode_program(&vm::vmbc::encode_program(&compiled.program).unwrap()).unwrap()
}

fn bind(program: Program, enabled: bool) -> Vm {
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).unwrap();
    let plan = registry
        .prepare_shared_plan_with_schemas(&program.imports, program.host_import_schemas())
        .unwrap();
    let mut vm = Vm::new_with_jit_config(
        program,
        JitConfig {
            enabled,
            ..Default::default()
        },
    );
    registry.bind_vm_with_plan(&mut vm, &plan).unwrap();
    vm
}

fn execute(program: &Program) -> Vec<Value> {
    let mut vm = bind(program.clone(), false);
    assert_eq!(
        LuaCollection::run_vm(&mut vm, None).unwrap(),
        VmStatus::Halted
    );
    LuaCollection::product_values(&mut vm).unwrap()
}

fn instructions(
    program: &Program,
    lines: std::ops::RangeInclusive<u32>,
) -> Vec<(OpCode, Option<&str>)> {
    let debug = program.debug.as_ref().expect("compiler source map");
    let mut result = Vec::new();
    let mut ip = 0;
    while ip < program.code.len() {
        let op = OpCode::try_from(program.code[ip]).unwrap();
        if debug
            .line_for_offset(ip)
            .is_some_and(|line| lines.contains(&line))
        {
            let host = if op == OpCode::Call {
                let slot = u16::from_le_bytes([program.code[ip + 1], program.code[ip + 2]]);
                program
                    .imports
                    .get(usize::from(slot))
                    .map(|import| import.name.as_str())
            } else {
                None
            };
            result.push((op, host));
        }
        ip += 1 + op.operand_len();
    }
    result
}

#[test]
fn parallel_numbers_snapshot_before_reverse_commit() {
    let program = compile(concat!(
        "local a, b = 2, 7\n",
        "a, b = b, a\n",
        "a, a = a + b, 50\n",
        "a, b = b + a, b - a\n",
        "return a, b\n",
    ));
    assert_eq!(execute(&program), [Value::Float(11.0), Value::Float(-7.0)]);
    assert!(
        instructions(&program, 2..=4)
            .iter()
            .all(|(op, _)| *op != OpCode::Call),
        "proved parallel assignment still boxes or builds a pack"
    );
}

#[test]
fn proved_local_arithmetic_and_branch_avoid_guest_completion() {
    let program = compile(
        "local a = 1.5\nlocal b = 3.25\na = (a + b) * b - 1\nif a < 20 then\n  a = a + 2\nend\nreturn a\n",
    );
    assert_eq!(execute(&program), [Value::Float(16.4375)]);
    let hot = instructions(&program, 3..=5);
    assert!(
        !hot.iter()
            .any(|(_, name)| *name == Some("lua_call::guest_bin")),
        "proved region still invokes guest_bin"
    );
    for op in [
        OpCode::Add,
        OpCode::Sub,
        OpCode::Mul,
        OpCode::Clt,
        OpCode::Brfalse,
    ] {
        assert!(
            hot.iter().any(|(actual, _)| *actual == op),
            "missing {op:?}"
        );
    }
}

#[test]
fn numeric_for_body_is_scalar_with_boxed_control_and_real_live_out() {
    let original = include_str!("fixtures/lua-cpu-profile/arith/run.lua");
    let short = original
        .replace("work(10000)", "work(19)")
        .replace(" c ", " delta ")
        .replace(" c\n", " delta\n");
    let adjacent = original
        .replace("work(10000)", "work(10001)")
        .replace(" s ", " total ")
        .replace(" s\n", " total\n");
    // Expected values independently observed with the pinned LuaJIT -joff oracle.
    for (source, expected) in [
        (original, 65_375_500.5),
        (short.as_str(), 352.000_002_861_022_95),
        (adjacent.as_str(), 65_389_505.5),
    ] {
        let program = compile(source);
        assert_eq!(execute(&program), [Value::Float(expected)]);
        let body = instructions(&program, 7..=12);
        for op in [OpCode::Add, OpCode::Sub, OpCode::Mul, OpCode::Cgt] {
            assert!(
                body.iter().any(|(actual, _)| *actual == op),
                "loop body missing {op:?}"
            );
        }
        assert!(
            body.iter().all(|(op, _)| *op != OpCode::Call),
            "loop body still calls a host"
        );
        let control = instructions(&program, 6..=6);
        for host in [
            "lua_value::coerce",
            "lua_value::holds",
            "lua_call::guest_bin",
        ] {
            assert!(
                control.iter().any(|(_, actual)| *actual == Some(host)),
                "loop control lost {host}"
            );
        }
        assert_eq!(
            instructions(&program, 15..=15)
                .iter()
                .filter(|(_, name)| *name == Some("lua_value::number"))
                .count(),
            1
        );
    }
}

#[test]
fn number_proof_is_lexical_and_rejects_unknown_definitions_transitively() {
    let program = compile(concat!(
        "local x = 2\n",
        "local mixed = 3\n",
        "local dependent = mixed + 1\n",
        "if x > 1 then mixed = '6' end\n",
        "local empty\n",
        "local was_nil = empty == nil\n",
        "empty = 7\n",
        "do local x = '3'; dependent = x + mixed end\n",
        "local function rewrite() mixed = '11' end\n",
        "local callback = rewrite\n",
        "callback()\n",
        "mixed = mixed + dependent\n",
        "x = x * 4\n",
        "return x, mixed, dependent, empty, was_nil\n",
    ));
    assert_eq!(
        execute(&program),
        [
            Value::Float(8.0),
            Value::Float(20.0),
            Value::Float(9.0),
            Value::Float(7.0),
            Value::Bool(true)
        ]
    );
    for line in [3, 8, 12] {
        assert!(
            instructions(&program, line..=line)
                .iter()
                .any(|(_, name)| *name == Some("lua_call::guest_bin"))
        );
    }
    assert!(
        instructions(&program, 13..=13)
            .iter()
            .any(|(op, _)| *op == OpCode::Mul)
    );
}

#[test]
fn scalar_boxing_preserves_ieee_bits_and_lua_value_types() {
    let program = compile(concat!(
        "local z = (0 - 1) * 0.0\n",
        "local p = 1e308 * 1e308\n",
        "local nan = p - p\n",
        "local mask = 0\n",
        "if z then mask = mask + 1 end\n",
        "if nan <= p then mask = mask + 2 end\n",
        "if p >= nan then mask = mask + 4 end\n",
        "if nan == nan then mask = mask + 8 end\n",
        "if nan ~= nan then mask = mask + 16 end\n",
        "if z <= 0.0 then mask = mask + 32 end\n",
        "if p > 1e308 then mask = mask + 64 end\n",
        "local function cross(a) return a, 1 / a end\n",
        "local tab = {z}\n",
        "local nz, inverse = cross(tab[1])\n",
        "return nz, inverse, p, nan, z == 0, mask\n",
    ));
    let values = execute(&program);
    let [
        Value::Float(nz),
        Value::Float(inverse),
        Value::Float(infinity),
        Value::Float(nan),
        Value::Bool(equal),
        Value::Float(mask),
    ] = values.as_slice()
    else {
        panic!("unexpected Lua tags: {values:?}")
    };
    assert_eq!(nz.to_bits(), (-0.0_f64).to_bits());
    assert_eq!(inverse.to_bits(), f64::NEG_INFINITY.to_bits());
    assert_eq!(infinity.to_bits(), f64::INFINITY.to_bits());
    assert!(nan.is_nan());
    assert!(*equal);
    assert_eq!(*mask, 113.0);
    assert!(
        instructions(&program, 5..=11)
            .iter()
            .all(|(op, _)| *op != OpCode::Call)
    );
}

#[test]
fn float_frames_survive_calls_epoch_and_single_fuel_step_then_reset() {
    let program = compile(concat!(
        "local total = 100\n",
        "local function f(n)\n",
        "  local total = 2\n",
        "  if n > 0 then local sub = f(n - 1); return sub + total end\n",
        "  local function inner() local total = 3; return total * 5 end\n",
        "  return inner() + total\n",
        "end\n",
        "local i = 1\n",
        "while i < 7 do\n",
        "  total = total + i\n",
        "  i = i + 1\n",
        "end\n",
        "return f(4), total\n",
    ));
    let want = [Value::Float(25.0), Value::Float(121.0)];
    let mut vm = bind(program, false);
    pd_vm_compat_frontends::install_lua_runtime(&mut vm, LuaCollection::Enabled).unwrap();
    vm.set_fuel_check_interval(1).unwrap();
    vm.set_epoch_check_interval(1).unwrap();
    // Step to the compiled loop, then interrupt while its Float locals are live.
    let mut yielded = 0;
    let mut epoch_seen = false;
    let mut halted = false;
    for _ in 0..100_000 {
        if !epoch_seen
            && vm
                .program()
                .debug
                .as_ref()
                .and_then(|debug| debug.line_for_offset(vm.ip()))
                == Some(10)
        {
            vm.clear_fuel();
            vm.set_epoch_deadline(0).unwrap();
            assert_eq!(vm.run().unwrap(), VmStatus::Yielded);
            assert_eq!(vm.last_yield_reason(), Some(vm::VmYieldReason::Epoch));
            vm.clear_epoch_deadline();
            epoch_seen = true;
        }
        vm.set_fuel(1);
        match vm.run().unwrap() {
            VmStatus::Yielded => yielded += 1,
            VmStatus::Halted => {
                halted = true;
                break;
            }
            status => panic!("unexpected status: {status:?}"),
        }
    }
    assert!(halted && epoch_seen && yielded > 1);
    assert_eq!(LuaCollection::product_values(&mut vm).unwrap(), want);
    let resources = vm.execution_scope().resources().len();
    vm.reset_for_reuse().unwrap();
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(matches!(
        vm.poll_reset_for_reuse(&mut cx),
        std::task::Poll::Ready(Ok(()))
    ));
    assert_eq!(vm.execution_scope().resources().len(), 0);
    vm.clear_fuel();
    assert_eq!(
        LuaCollection::run_vm(&mut vm, None).unwrap(),
        VmStatus::Halted
    );
    assert_eq!(LuaCollection::product_values(&mut vm).unwrap(), want);
    assert_eq!(vm.execution_scope().resources().len(), resources);
}
