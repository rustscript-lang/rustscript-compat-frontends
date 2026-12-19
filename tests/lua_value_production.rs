//! Production SourcePlugin path for the single-slot Lua value shell.
//!
//! Each case compiles through `strict_lua_compile_options`, exact-binds, and
//! runs with `LuaCollection::run_vm`. The stack handle is checked against the
//! carrier type key; the product is the projected Lua value, not a Debug
//! substring.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use pd_vm_compat_frontends::{
    install_lua_runtime, register_lua_hosts, strict_lua_compile_options, LuaCollection,
};
use vm::{
    compile_source_file_with_options, HostFunctionRegistry, ResourceCloseReason, ResourceHandle,
    ResourceTypeKey, Value, Vm, VmStatus, VmYieldReason,
};
use vm::resource::{HostResource, ResourceErrorCode};

fn exclusive_dir(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let root = std::env::var_os("TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    loop {
        let ticket = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = root.join(format!("{label}-{}-{ticket}", std::process::id()));
        match std::fs::create_dir(&dir) {
            Ok(()) => return dir,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => panic!("claim {label} dir: {error}"),
        }
    }
}

fn compile_source(name: &str, source: &str) -> vm::CompiledProgram {
    let dir = exclusive_dir("lua-value-production");
    let path = dir.join(name);
    std::fs::write(&path, source).expect("write source");
    compile_source_file_with_options(&path, strict_lua_compile_options().expect("strict options"))
        .unwrap_or_else(|error| panic!("strict compile failed for {name}: {error}"))
}

fn bind(compiled: vm::CompiledProgram) -> Vm {
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("register hosts");
    let mut vm = Vm::new(compiled.program.with_local_count(compiled.locals));
    let imports = vm.program().imports.clone();
    let schemas = vm.program().host_import_schemas().to_vec();
    let plan = registry
        .prepare_shared_plan_with_schemas(&imports, &schemas)
        .unwrap_or_else(|error| panic!("exact bind plan failed: {error}"));
    registry
        .bind_vm_with_plan(&mut vm, &plan)
        .unwrap_or_else(|error| panic!("exact bind failed: {error}"));
    install_lua_runtime(&mut vm, LuaCollection::Enabled).expect("install runtime");
    vm
}

fn halt(vm: &mut Vm) {
    let status = LuaCollection::run_vm(vm, None).expect("run");
    assert_eq!(status, VmStatus::Halted);
}

fn assert_carrier_stack(vm: &mut Vm, expected_len: usize) -> Vec<i64> {
    let stack = vm.stack().to_vec();
    assert_eq!(
        stack.len(),
        expected_len,
        "halt stack length, got {stack:?}"
    );
    let key = ResourceTypeKey::new("lua.value").expect("lua.value key");
    let mut raws = Vec::new();
    for value in &stack {
        let Value::Int(raw) = value else {
            panic!("stack slot is not a resource handle: {value:?}");
        };
        assert!(*raw > 0, "handle must be a positive token, got {raw}");
        let handle = ResourceHandle::from_raw(*raw as u64).expect("handle");
        vm.execution_scope()
            .resources()
            .validate_resource_type_key(handle, &key)
            .unwrap_or_else(|error| {
                panic!("stack handle {raw} is not a lua.value carrier: {error}")
            });
        raws.push(*raw);
    }
    raws
}

fn run_chunk(name: &str, source: &str) -> (Vec<i64>, Vec<Value>) {
    let compiled = compile_source(name, source);
    let mut vm = bind(compiled);
    halt(&mut vm);
    let raws = assert_carrier_stack(&mut vm, 1);
    let product = LuaCollection::product_values(&mut vm).expect("project product");
    (raws, product)
}

#[test]
fn dead_return_of_one_finishes_as_nil() {
    let (_raws, product) = run_chunk("dead-return-one.lua", "if false then return 1 end\n");
    assert_eq!(
        product,
        vec![Value::Null],
        "implicit chunk tail is nil, got {product:?}"
    );
}

fn float_of(product: &[Value]) -> f64 {
    match product {
        [Value::Float(value)] => *value,
        other => panic!("expected one float, got {other:?}"),
    }
}

#[test]
fn dead_return_of_true_and_string_finish_as_nil() {
    let (_, truth) = run_chunk("dead-return-true.lua", "if false then return true end\n");
    let (_, text) = run_chunk("dead-return-string.lua", "if false then return \"a\" end\n");
    assert_eq!(truth, vec![Value::Null]);
    assert_eq!(text, vec![Value::Null]);
}

#[test]
fn taken_branch_and_untaken_loop_keep_the_real_completion() {
    let (_, branch) = run_chunk(
        "taken-branch.lua",
        "if false then return 1 elseif false then return 2 else return 3 end\n",
    );
    let (_, dead_while) = run_chunk("dead-while.lua", "while false do return 1 end\n");
    let (_, dead_for) = run_chunk("dead-for.lua", "for i = 1, 0 do return i end\n");
    assert_eq!(branch, vec![Value::Float(3.0)]);
    assert_eq!(dead_while, vec![Value::Null]);
    assert_eq!(dead_for, vec![Value::Null]);
}

#[test]
fn three_sequential_numeric_fors_reuse_temps_and_return_the_sum() {
    let source = "\
local n = 0
for i = 1, 2 do
  n = n + i
end
for i = 1, 2 do
  n = n + i
end
for i = 1, 2 do
  n = n + i
end
return n
";
    let (_, product) = run_chunk("three-fors.lua", source);
    assert_eq!(product, vec![Value::Float(9.0)]);
}

#[test]
fn literal_and_runtime_overflow_are_infinity() {
    let (_, literal) = run_chunk("literal-inf.lua", "return 1e999\n");
    let (_, coerced) = run_chunk("runtime-inf.lua", "return \"1e999\" + 0\n");
    assert!(float_of(&literal).is_infinite() && float_of(&literal).is_sign_positive());
    assert_eq!(float_of(&literal).to_bits(), f64::INFINITY.to_bits());
    assert_eq!(float_of(&coerced).to_bits(), f64::INFINITY.to_bits());
}

#[test]
fn negative_zero_nan_and_raw_bytes_keep_identity() {
    let (_, neg) = run_chunk("neg-zero.lua", "return -0\n");
    let (_, nan) = run_chunk("div-zero.lua", "return 0/0\n");
    let (_, bytes) = run_chunk("raw-bytes.lua", "return \"\\0\\255\"\n");
    assert_eq!(float_of(&neg).to_bits(), (-0.0f64).to_bits());
    assert!(float_of(&nan).is_nan());
    assert_eq!(bytes, vec![Value::bytes(vec![0, 255])]);
}

#[test]
fn thirty_locals_do_not_exhaust_the_old_temp_pool() {
    let mut source = String::new();
    for index in 0..30 {
        source.push_str(&format!("local l{index} = {index}\n"));
    }
    source.push_str("return l29\n");
    let (_, product) = run_chunk("thirty-locals.lua", &source);
    assert_eq!(product, vec![Value::Float(29.0)]);
}

#[test]
fn near_lua_local_cap_still_returns_the_last_local() {
    let mut source = String::new();
    for index in 0..190 {
        source.push_str(&format!("local l{index} = {index}\n"));
    }
    source.push_str("return l189\n");
    let compiled = compile_source("near-local-cap.lua", &source);
    let mut vm = bind(compiled);
    halt(&mut vm);
    let live = active_resources(&mut vm);
    assert_eq!(
        live, 1,
        "terminal chunk must keep one result shell, not a nil replacement per local, got {live}"
    );
    let product = LuaCollection::product_values(&mut vm).expect("project product");
    assert_eq!(product, vec![Value::Float(189.0)]);
    let again = LuaCollection::product_values(&mut vm).expect("repeat projection");
    assert_eq!(again, product);
}

#[test]
fn arithmetic_on_a_string_is_a_guest_fault() {
    let compiled = compile_source("guest-add.lua", "return 1 + \"x\"\n");
    let mut vm = bind(compiled);
    let error = LuaCollection::run_vm(&mut vm, None).expect_err("guest arithmetic must fail");
    assert_eq!(
        vm.execution_scope().resources().len(),
        0,
        "guest fault must leave no live shell before reset, error={error}"
    );
    assert_eq!(LuaCollection::fault_class(&error), "guest", "{error}");
    assert!(
        error.to_string().contains("lua guest:"),
        "original guest error must survive the close, got {error}"
    );
}

#[test]
fn fuel_pause_is_not_a_guest_fault_and_resume_finishes() {
    const ITERATIONS: i64 = 1_200;
    let compiled = compile_source(
        "fuel-loop.lua",
        &format!("local n = 0\nfor i = 1, {ITERATIONS} do\n  n = n + 1\nend\nreturn n\n"),
    );
    let place_bound = compiled.locals;
    assert!(
        place_bound < ITERATIONS as usize,
        "place bound must stay fixed, not grow with iterations: places={place_bound}"
    );
    assert!(
        place_bound.saturating_mul(ITERATIONS as usize) > 1_024,
        "leaking one shell per iteration must exceed 1024: places={place_bound}"
    );
    let chunk = u64::try_from(place_bound.saturating_mul(4_000)).expect("fuel chunk");
    let mut vm = bind(compiled);
    vm.set_fuel(chunk);
    let mut pauses = Vec::new();
    let mut peak = 0usize;
    loop {
        let status = LuaCollection::run_vm(&mut vm, None).expect("fuel pause is a status");
        match status {
            VmStatus::Halted => break,
            VmStatus::Yielded => {
                assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
                let live = active_resources(&mut vm);
                peak = peak.max(live);
                pauses.push((vm.ip(), live));
                assert!(
                    pauses.len() <= 24,
                    "fuel chunk {chunk} paused too often: peak={peak} pauses={pauses:?}"
                );
                vm.set_fuel(chunk);
            }
            other => panic!("unexpected status {other:?}"),
        }
    }
    assert!(
        pauses.len() >= 2,
        "need multiple fuel pauses, got {pauses:?}"
    );
    let first_ip = pauses[0].0;
    let deepest = pauses.iter().map(|sample| sample.0).max().expect("pause");
    assert!(
        deepest > first_ip,
        "a later pause must advance past the first yield, pauses={pauses:?}"
    );
    assert!(
        pauses.iter().skip(1).any(|sample| sample.1 > 0),
        "a later pause must see a live shell, not only a preamble yield: {pauses:?}"
    );
    assert!(peak > 0, "peak must observe a live shell");
    assert!(
        peak <= place_bound,
        "resource peak {peak} exceeded the fixed place bound {place_bound}"
    );
    let live = active_resources(&mut vm);
    assert_eq!(
        live, 1,
        "terminal fuel resume must keep one result shell, got {live}"
    );
    let product = LuaCollection::product_values(&mut vm).expect("product after fuel");
    assert_eq!(product, vec![Value::Float(ITERATIONS as f64)]);
    let again = LuaCollection::product_values(&mut vm).expect("repeat projection");
    assert_eq!(again, product);
    eprintln!(
        "fuel peak={peak} pauses={} place_bound={place_bound} chunk={chunk} samples={pauses:?}",
        pauses.len()
    );
}

#[test]
fn epoch_cancel_is_not_a_guest_fault() {
    let compiled = compile_source("cancel.lua", "return 1\n");
    let mut vm = bind(compiled);
    vm.set_epoch_deadline(0).expect("arm cancel");
    let status = LuaCollection::run_vm(&mut vm, None).expect("cancel is a status");
    assert_eq!(status, VmStatus::Yielded);
    assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Epoch));
}

#[test]
fn foreign_and_closed_completion_handles_are_rejected() {
    let mut live = bind(compile_source("live-one.lua", "return 1\n"));
    halt(&mut live);
    let raws = assert_carrier_stack(&mut live, 1);
    let product = LuaCollection::product_values(&mut live).expect("live product");
    assert_eq!(product, vec![Value::Float(1.0)]);
    let cross = project_injected(Value::Int(raws[0]));
    assert!(
        cross.is_err(),
        "foreign live token leaked through product projection: {cross:?}"
    );
    let mut owner = bind(compile_source("close-me.lua", "return 1\n"));
    halt(&mut owner);
    let raw = assert_carrier_stack(&mut owner, 1)[0];
    close_scope(&mut owner);
    assert_closed_product_rejected(&mut owner, raw);
    let mut reset_vm = bind(compile_source("reset-token.lua", "return 1\n"));
    halt(&mut reset_vm);
    let stale = assert_carrier_stack(&mut reset_vm, 1)[0];
    assert_reset_invalidates(stale, &mut reset_vm);
}

#[test]
fn uncomposed_table_is_not_restored_by_the_old_planner() {
    let dir = exclusive_dir("lua-value-production");
    let path = dir.join("table.lua");
    std::fs::write(&path, "return {}\n").expect("write");
    let error = match compile_source_file_with_options(
        &path,
        strict_lua_compile_options().expect("strict options"),
    ) {
        Ok(_) => panic!("table constructor must not compile through the old planner"),
        Err(error) => error,
    };
    let text = error.to_string();
    assert!(
        text.contains("uncomposed:"),
        "lowering must surface its own refusal, got {text}"
    );
}

fn active_resources(vm: &mut Vm) -> usize {
    vm.execution_scope().resources().len()
}

fn local_zero_program() -> vm::Program {
    let mut code = vm::BytecodeBuilder::new();
    code.ldloc(0);
    code.ret();
    vm::Program::new(Vec::new(), code.finish())
}

fn project_injected(value: Value) -> Result<Vec<Value>, vm::VmError> {
    let mut vm = Vm::new(local_zero_program());
    vm.set_local(0, value).expect("inject local 0");
    let status = vm.run().expect("local-return program");
    assert_eq!(status, VmStatus::Halted);
    LuaCollection::product_values(&mut vm)
}

struct OtherResource;

impl HostResource for OtherResource {
    fn resource_type_key() -> Option<ResourceTypeKey> {
        Some(ResourceTypeKey::new("test.other").expect("other key"))
    }
}

fn reject_same_vm_other_resource() -> Result<Vec<Value>, vm::VmError> {
    let mut vm = Vm::new(local_zero_program());
    let created = vm
        .execution_scope()
        .push_resource(OtherResource)
        .expect("other resource");
    let raw = i64::try_from(created.handle().raw()).expect("token fits in i64");
    vm.set_local(0, Value::Int(raw)).expect("inject other token");
    let status = vm.run().expect("local-return program");
    assert_eq!(status, VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Int(raw)]);
    LuaCollection::product_values(&mut vm)
}

fn close_scope(vm: &mut Vm) {
    vm.execution_scope()
        .begin_close(ResourceCloseReason::Requested)
        .expect("begin close");
    let waker = std::task::Waker::noop();
    let mut context = std::task::Context::from_waker(&waker);
    let outcome = vm.execution_scope().poll_close(&mut context);
    assert!(
        matches!(outcome, std::task::Poll::Ready(Ok(_))),
        "scope close must finish, got {outcome:?}"
    );
}

fn assert_closed_product_rejected(vm: &mut Vm, raw: i64) {
    assert_eq!(
        vm.stack(),
        &[Value::Int(raw)],
        "close must keep the original halt stack"
    );
    let closed = LuaCollection::product_values(vm);
    let error = closed.expect_err("closed halt stack must be rejected");
    assert_eq!(LuaCollection::fault_class(&error), "host");
    let text = error.to_string();
    assert!(
        text.contains("strict lua product rejected"),
        "closed rejection must come from product projection, got {text}"
    );
    assert!(
        text.contains("resource error"),
        "closed rejection must surface the Core resource error, got {text}"
    );
}

fn assert_reset_invalidates(raw: i64, vm: &mut Vm) {
    let handle = ResourceHandle::from_raw(raw as u64).expect("handle");
    let key = ResourceTypeKey::new("lua.value").expect("lua.value key");
    vm.reset_for_reuse().expect("start reset");
    let waker = std::task::Waker::noop();
    let mut context = std::task::Context::from_waker(&waker);
    assert!(
        matches!(
            vm.poll_reset_for_reuse(&mut context),
            std::task::Poll::Ready(Ok(()))
        ),
        "reset must finish"
    );
    let error = vm
        .execution_scope()
        .resources()
        .validate_resource_type_key(handle, &key)
        .expect_err("reset must invalidate the original token");
    assert_eq!(error.code(), ResourceErrorCode::ResourceHandleWrongTable);
}

#[test]
fn long_loops_keep_a_constant_resource_bound() {
    let short_for = compile_source(
        "for-1.lua",
        "local n = 0\nfor i = 1, 1 do\n  n = n + 1\nend\nreturn n\n",
    );
    let mut short_vm = bind(short_for);
    halt(&mut short_vm);
    let short_live = active_resources(&mut short_vm);
    assert_eq!(
        short_live, 1,
        "terminal for must keep one result shell, got {short_live}"
    );
    assert_eq!(
        LuaCollection::product_values(&mut short_vm).expect("short for"),
        vec![Value::Float(1.0)]
    );

    let long = compile_source(
        "for-2000.lua",
        "local n = 0\nfor i = 1, 2000 do\n  n = n + 1\nend\nreturn n\n",
    );
    let mut long_vm = bind(long);
    halt(&mut long_vm);
    let long_live = active_resources(&mut long_vm);
    assert_eq!(
        long_live, 1,
        "terminal long for must keep one result shell, got {long_live}"
    );
    assert_eq!(
        long_live, short_live,
        "2000-step for grew the resource table: short={short_live} long={long_live}"
    );
    let again = LuaCollection::product_values(&mut long_vm).expect("projection must not consume");
    assert_eq!(again, vec![Value::Float(2000.0)]);
    let third = LuaCollection::product_values(&mut long_vm).expect("repeat projection");
    assert_eq!(third, again);

    let short_while = compile_source(
        "while-1.lua",
        "local i = 0\nwhile i < 1 do\n  i = i + 1\nend\nreturn i\n",
    );
    let mut short_while_vm = bind(short_while);
    halt(&mut short_while_vm);
    let while_base = active_resources(&mut short_while_vm);
    assert_eq!(
        while_base, 1,
        "terminal while must keep one result shell, got {while_base}"
    );

    let while_long = compile_source(
        "while-1000.lua",
        "local i = 0\nwhile i < 1000 do\n  i = i + 1\nend\nreturn i\n",
    );
    let mut while_vm = bind(while_long);
    halt(&mut while_vm);
    let while_live = active_resources(&mut while_vm);
    assert_eq!(
        while_live, 1,
        "terminal long while must keep one result shell, got {while_live}"
    );
    assert_eq!(
        while_live, while_base,
        "1000-step while grew the resource table: short={while_base} while={while_live}"
    );
    assert_eq!(
        LuaCollection::product_values(&mut while_vm).expect("while product"),
        vec![Value::Float(1000.0)]
    );
}

#[test]
fn strict_projection_rejects_non_carriers() {
    let mut live = bind(compile_source("zero.lua", "return 0\n"));
    halt(&mut live);
    let raws = assert_carrier_stack(&mut live, 1);
    let product = LuaCollection::product_values(&mut live).expect("zero product");
    assert_eq!(product, vec![Value::Float(0.0)]);
    for raw in [0_i64, -1, 42, i64::MAX] {
        let rejected = project_injected(Value::Int(raw));
        assert!(
            rejected.is_err(),
            "raw int {raw} must be refused, got {rejected:?}"
        );
    }
    for value in [
        Value::Float(1.0),
        Value::Null,
        Value::Bool(true),
        Value::Bytes(std::sync::Arc::new(vec![255])),
    ] {
        let rejected = project_injected(value.clone());
        assert!(
            rejected.is_err(),
            "non-resource {value:?} must be refused, got {rejected:?}"
        );
    }
    let other = reject_same_vm_other_resource();
    assert!(
        other.is_err(),
        "same-vm other resource leaked: {other:?}"
    );
    let first = LuaCollection::product_values(&mut live).expect("live product");
    let second = LuaCollection::product_values(&mut live).expect("repeat product");
    assert_eq!(first, second);
    assert_eq!(first, vec![Value::Float(0.0)]);
    let foreign = project_injected(Value::Int(raws[0]));
    assert!(
        foreign.is_err(),
        "wrong arena must be refused, got {foreign:?}"
    );
    close_scope(&mut live);
    assert_closed_product_rejected(&mut live, raws[0]);
}
