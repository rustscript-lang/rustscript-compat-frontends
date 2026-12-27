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
    bind_config(
        program,
        JitConfig {
            enabled,
            ..Default::default()
        },
    )
}

fn bind_config(program: Program, config: JitConfig) -> Vm {
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).unwrap();
    let plan = registry
        .prepare_shared_plan_with_schemas(&program.imports, program.host_import_schemas())
        .unwrap();
    let mut vm = Vm::new_with_jit_config(program, config);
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
fn original_numeric_for_executes_a_complete_native_loop() {
    let original = include_str!("fixtures/lua-cpu-profile/arith/run.lua");
    assert_eq!(original.len(), 276);
    let program = compile(original);
    let want = [Value::Float(65_375_500.5)];
    assert_eq!(execute(&program), want);
    let mut observe = bind_config(
        program.clone(),
        JitConfig {
            hot_loop_threshold: 100_000_000,
            ..JitConfig::default()
        },
    );
    assert_eq!(
        LuaCollection::run_vm(&mut observe, None).unwrap(),
        VmStatus::Halted
    );
    assert_eq!(LuaCollection::product_values(&mut observe).unwrap(), want);
    assert_eq!(observe.jit_native_exec_count(), 0);
    let mut vm = bind(program, true);
    assert_eq!(
        LuaCollection::run_vm(&mut vm, None).unwrap(),
        VmStatus::Halted
    );
    assert_eq!(LuaCollection::product_values(&mut vm).unwrap(), want);
    let snapshot = vm.jit_snapshot();
    let trace = snapshot.traces.iter().find(|trace| {
        trace.terminal == vm::JitTraceTerminal::LoopBack
            && trace.start_line == Some(6)
            && trace.executions > 0
    });
    let trace = trace.unwrap_or_else(|| {
        panic!(
            "no executed numeric-for LoopBack:\n{}",
            vm.dump_jit_info_with_machine_code(false)
        )
    });
    assert!(snapshot.metrics.native_loop_back_count > 0);
    assert!(!trace.has_call);
    let ssa = trace.ssa_text();
    assert!(ssa.contains("fcmp_lt") && ssa.contains("fadd"), "{ssa}");
    println!(
        "numeric-for trace {} at {}: executions={} loopbacks={}\n{ssa}",
        trace.id, trace.root_ip, trace.executions, snapshot.metrics.native_loop_back_count
    );
    let (id, executions) = (trace.id, trace.executions);
    vm.reset_for_reuse().unwrap();
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(matches!(
        vm.poll_reset_for_reuse(&mut cx),
        std::task::Poll::Ready(Ok(()))
    ));
    assert_eq!(vm.execution_scope().resources().len(), 0);
    assert_eq!(
        LuaCollection::run_vm(&mut vm, None).unwrap(),
        VmStatus::Halted
    );
    assert_eq!(LuaCollection::product_values(&mut vm).unwrap(), want);
    let reset = vm.jit_snapshot();
    assert!(reset.metrics.native_trace_exec_count > snapshot.metrics.native_trace_exec_count);
    assert!(
        reset
            .traces
            .iter()
            .any(|trace| trace.id == id && trace.executions > executions)
    );
}

#[test]
fn numeric_for_keeps_scalar_body_and_real_live_out() {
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
        (&original.replace("work(10000)", "work(0)"), 6.0),
        (&original.replace("work(10000)", "work(1)"), 6.25),
        (&original.replace("work(10000)", "work(8)"), 82.505_859_375),
        (
            &original.replace("work(10000)", "work(32)"),
            904.500_000_000_349_2,
        ),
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
            "lua_internal::numeric_for_payload_admitted",
            "lua_internal::read_number_payload",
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
fn numeric_for_headers_and_visible_indices_are_independent() {
    let program = compile(
        r#"
local log = 0
local function header(tag, value)
  log = log * 10 + tag
  return value
end
local total = 0
for i = header(1, "5"), header(2, "1"), header(3, "-2") do
  for j = 1, 2 do
    total = total + i * j
    j = 100
  end
  i = i + 100
  i = i + 1
  total = total + i
end
return log, total
"#,
    );
    assert_eq!(
        execute(&program),
        [Value::Float(123.0), Value::Float(339.0)]
    );
    let control = instructions(&program, 8..=8);
    assert_eq!(
        control
            .iter()
            .filter(|(_, host)| *host == Some("lua_internal::numeric_for_payload_admitted"))
            .count(),
        1
    );
    for line in [11, 13, 14] {
        assert!(
            instructions(&program, line..=line)
                .iter()
                .all(|(op, _)| *op != OpCode::Call),
            "line {line}"
        );
    }
}

#[test]
fn numeric_for_rejected_indices_retain_boxed_control_and_fresh_capture() {
    for (body, result) in [
        (
            "local f = function() return i end; saved[i] = f; i = i + 10",
            36.0,
        ),
        (
            "local j = i; i = 'changed'; saved[j] = function() return 12 end",
            36.0,
        ),
        (
            "local j = i; i, total = 7, 8; saved[j] = function() return 12 end",
            36.0,
        ),
    ] {
        let program = compile(&format!(
            "local saved = {{}}; local total = 0\nfor i = 1, 3 do {body} end\nreturn saved[1]() + saved[2]() + saved[3]()"
        ));
        assert_eq!(execute(&program), [Value::Float(result)], "{body}");
        assert!(
            !program.imports.iter().any(|imp| imp
                .name
                .starts_with("lua_internal::numeric_for_payload")
                || imp.name == "lua_internal::read_number_payload"),
            "{body}"
        );
    }
}

#[test]
fn numeric_for_private_reader_preserves_payload_and_borrow() {
    // Obtain the real exact import schemas from a production loop. This small
    // caller exercises invalid resources that Lua's coerce gate cannot pass.
    let compiled = compile("for i = '1', 2 do break end; return 0");
    let build = |issue: &str, arg: Option<Value>, close_first: bool| {
        let names = [
            issue,
            "lua_internal::read_number_payload",
            "lua_value::close",
        ];
        let schemas = names.map(|name| {
            compiled
                .host_import_schemas()
                .iter()
                .flatten()
                .find(|item| item.name == name)
                .unwrap()
                .clone()
        });
        let mut code = vm::BytecodeBuilder::new();
        if arg.is_some() {
            code.ldc(0);
        }
        code.call(0, u8::from(arg.is_some()));
        code.stloc(0);
        if close_first {
            code.ldloc(0);
            code.call(2, 1);
            code.pop();
        }
        for _ in 0..2 {
            code.ldloc(0);
            code.call(1, 1);
            code.stloc(1);
        }
        code.ldloc(0);
        code.call(2, 1);
        code.pop();
        code.ldloc(1);
        code.ret();
        let mut program = Program::new(arg.into_iter().collect(), code.finish());
        program.imports = names
            .into_iter()
            .map(|name| {
                compiled
                    .imports
                    .iter()
                    .find(|item| item.name == name)
                    .unwrap()
                    .clone()
            })
            .collect();
        bind(
            program.with_host_import_schemas(schemas.into()).unwrap(),
            false,
        )
    };
    for bits in [(-0.0_f64).to_bits(), 0x7ff8_0000_0000_1234] {
        let mut vm = build(
            "lua_value::number",
            Some(Value::Float(f64::from_bits(bits))),
            false,
        );
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        let [Value::Float(actual)] = vm.stack() else {
            panic!("{:?}", vm.stack())
        };
        assert_eq!(actual.to_bits(), bits);
        assert_eq!(vm.execution_scope().resources().len(), 0);
    }
    let mut nil = build("lua_value::nil", None, false);
    assert!(
        matches!(nil.run(), Err(vm::VmError::HostError(message)) if message.contains("payload is not a Number"))
    );
    let mut string = build("lua_value::bytes", Some(Value::bytes(b"1".to_vec())), false);
    assert!(
        matches!(string.run(), Err(vm::VmError::HostError(message)) if message.contains("payload is not a Number"))
    );
    let mut stale = build("lua_value::number", Some(Value::Float(1.0)), true);
    assert!(stale.run().is_err());
}

#[test]
fn numeric_for_runtime_fallback_preserves_inclusive_bounds_and_zero_step() {
    let program = compile(
        r#"
local function step(start, limit, increment)
  local count = 0
  local last = -1
  for i = start, limit, increment do
    count = count + 1
    last = i
    if count == 3 then break end
  end
  return count * 10 + last
end
local inf = 1e308 * 1e308
local nan = inf - inf
return step(3, 3, 0.0), step(3, 3, -0.0), step(3, 2, nan),
       step(3, 3, inf), step(3, 3, -inf), step(nan, 3, 1),
       step(3, nan, 1), step("1", "3", "2"), step(5, 1, -2)
"#,
    );
    let want = [33.0, 33.0, 13.0, 13.0, 13.0, -1.0, -1.0, 23.0, 31.0].map(Value::Float);
    assert_eq!(execute(&program), want);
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
        "for unused = 1, 6 do\n",
        "  total = total + i\n",
        "  i = i + 1\n",
        "end\n",
        "return f(4), total\n",
    ));
    let want = [Value::Float(25.0), Value::Float(121.0)];
    for enabled in [true, false] {
        let mut vm = bind(program.clone(), enabled);
        let config = *vm.jit_config();
        assert_eq!(config.enabled, enabled);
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
                assert_eq!(
                    LuaCollection::run_vm(&mut vm, None).unwrap(),
                    VmStatus::Yielded
                );
                assert_eq!(vm.last_yield_reason(), Some(vm::VmYieldReason::Epoch));
                vm.clear_epoch_deadline();
                epoch_seen = true;
            }
            assert_eq!(*vm.jit_config(), config);
            vm.set_fuel(1);
            match LuaCollection::run_vm(&mut vm, None).unwrap() {
                VmStatus::Yielded => {
                    assert_eq!(vm.last_yield_reason(), Some(vm::VmYieldReason::Fuel));
                    yielded += 1;
                }
                VmStatus::Halted => {
                    halted = true;
                    break;
                }
                status => panic!("unexpected status: {status:?}"),
            }
        }
        assert!(halted && epoch_seen && yielded > 1);
        assert_eq!(*vm.jit_config(), config);
        if !config.enabled {
            assert_eq!(vm.jit_native_exec_count(), 0);
        }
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
        eprintln!(
            "default JIT={}: fuel=1: {yielded} pauses, epoch={epoch_seen}, resources={resources}, native={}",
            config.enabled,
            vm.jit_native_exec_count()
        );
        assert_eq!(*vm.jit_config(), config);
    }
}

fn poll_reset(vm: &mut Vm) {
    vm.reset_for_reuse().unwrap();
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(matches!(
        vm.poll_reset_for_reuse(&mut cx),
        std::task::Poll::Ready(Ok(()))
    ));
    assert_eq!(vm.execution_scope().resources().len(), 0);
}

#[derive(Clone, Copy, Debug)]
enum NativeMeter {
    Fuel,
    Epoch,
}

fn run_metered_numeric_for(
    vm: &mut Vm,
    meter: NativeMeter,
    loop_line: u32,
    callable: bool,
    want: &[Value],
) {
    use vm::{JitTraceTerminal, VmYieldReason};
    let config = *vm.jit_config();
    let reason = match meter {
        NativeMeter::Fuel => {
            vm.set_fuel_check_interval(1).unwrap();
            vm.set_fuel(12_000);
            VmYieldReason::Fuel
        }
        NativeMeter::Epoch => {
            // An already reached deadline with a nontrivial polling interval
            // interrupts reproducibly and is rearmed by Core on every resume.
            vm.set_epoch_check_interval(12_000).unwrap();
            vm.set_epoch_deadline(0).unwrap();
            VmYieldReason::Epoch
        }
    };
    let wanted_trace = |t: &&vm::JitTrace| {
        t.terminal == JitTraceTerminal::LoopBack
            && t.start_line == Some(loop_line)
            && (t.frame_key != u64::MAX) == callable
    };
    let initial_execs = vm.jit_native_exec_count();
    let mut last_execs = initial_execs;
    let mut last_trace = vm
        .jit_snapshot()
        .traces
        .iter()
        .find(wanted_trace)
        .map(|trace| (trace.id, trace.executions));
    let mut native_pauses = 0;
    let mut native_headers = 0;
    let mut peak = 0;
    let mut slices = Vec::new();
    for slice in 0..256 {
        let status = LuaCollection::run_vm(vm, None).unwrap();
        assert_eq!(*vm.jit_config(), config);
        let snapshot = vm.jit_snapshot();
        let trace = snapshot.traces.iter().find(wanted_trace);
        if let Some((id, executions)) = last_trace {
            let trace = trace.expect("metered entry discarded the numeric-for trace");
            assert_eq!(trace.id, id);
            assert!(trace.executions >= executions);
        }
        let native = vm.jit_native_exec_count();
        let live = vm.execution_scope().resources().len();
        peak = peak.max(live);
        assert!(peak < 128, "metered {meter:?} leaked resources: {slices:?}");
        slices.push((
            vm.ip(),
            vm.call_depth(),
            native - last_execs,
            live,
            vm.get_fuel(),
        ));
        match status {
            VmStatus::Halted => {
                assert_eq!(LuaCollection::product_values(vm).unwrap(), want);
                assert_eq!(LuaCollection::product_values(vm).unwrap(), want);
                println!(
                    "{meter:?} callable={callable}: slices={} native_pauses={native_pauses} native_headers={native_headers} native_delta={} peak={peak} first={:?}",
                    slices.len(),
                    native - initial_execs,
                    &slices[..slices.len().min(12)]
                );
                assert!(
                    slices.len() > 2 && native_pauses >= 2 && native_headers > 0,
                    "expected repeated metered native execution and a native header interrupt: {meter:?}, callable={callable}, slices={slices:?}"
                );
                assert!(live > 0 && trace.is_some_and(|t| t.executions > 0));
                return;
            }
            VmStatus::Yielded => {
                assert_eq!(vm.last_yield_reason(), Some(reason));
                if native > last_execs {
                    native_pauses += 1;
                    if trace.is_some_and(|t| t.root_ip == vm.ip() && t.executions > 0) {
                        native_headers += 1;
                    }
                }
                match meter {
                    NativeMeter::Fuel => {
                        // Force instruction-granular progress after native has
                        // already interrupted; then return to ordinary slices.
                        let refill = if (1..=3).contains(&slice) { 1 } else { 12_000 };
                        vm.recharge_fuel(refill).unwrap();
                    }
                    NativeMeter::Epoch => assert_eq!(vm.epoch_deadline(), Some(vm.current_epoch())),
                }
            }
            other => panic!("unexpected status {other:?}"),
        }
        last_execs = native;
        last_trace = trace.map(|t| (t.id, t.executions));
    }
    panic!("{meter:?} callable={callable} failed to finish: {slices:?}");
}

#[test]
fn numeric_for_runs_native_under_fuel_and_epoch_on_cold_and_reset() {
    let original = include_str!("fixtures/lua-cpu-profile/arith/run.lua");
    assert_eq!(original.len(), 276);
    let callable = compile(original);
    let root_source = original
        .trim_end()
        .strip_prefix("local function work(n)\n")
        .unwrap()
        .strip_suffix("\nend\nreturn work(10000)")
        .unwrap()
        .replace("1, n do", "1, 10000 do")
        .replace("return a + b + c + s", "return a + b + c + s, c");
    let root = compile(&root_source);
    let root_want = [Value::Float(65_375_500.5), Value::Float(15_000.5)];
    let callable_want = [Value::Float(65_375_500.5)];
    for (program, line, is_callable, want) in [
        (callable, 6, true, callable_want.as_slice()),
        (root, 5, false, root_want.as_slice()),
    ] {
        assert_eq!(execute(&program), want);
        for meter in [NativeMeter::Fuel, NativeMeter::Epoch] {
            let mut vm = bind(program.clone(), true);
            for pass in 0..2 {
                if pass > 0 {
                    poll_reset(&mut vm);
                }
                pd_vm_compat_frontends::install_lua_runtime(&mut vm, LuaCollection::Enabled)
                    .unwrap();
                run_metered_numeric_for(&mut vm, meter, line, is_callable, want);
            }
            poll_reset(&mut vm);
        }
    }
}
