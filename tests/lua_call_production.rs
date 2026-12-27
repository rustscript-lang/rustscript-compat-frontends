//! Production calls, closures, and protected errors on the strict SourcePlugin.
//!
//! Ordinary Lua only. The library plugin lowers it, Core runs the script
//! functions, and product projection reads the halted `lua.value` shell.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use pd_vm_compat_frontends::{
    LuaCollection, install_lua_runtime, register_lua_hosts, strict_lua_compile_options,
};
use vm::resource::{HostResource, ResourceErrorCode};
use vm::{
    HostFunctionRegistry, ResourceCloseReason, ResourceHandle, ResourceTypeKey, Value, Vm,
    VmStatus, compile_source_file_with_options,
};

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

fn run_chunk(name: &str, source: &str) -> Result<Vec<Value>, vm::VmError> {
    let dir = exclusive_dir("lua-call-production");
    let path = dir.join(name);
    std::fs::write(&path, source).expect("write lua source");
    let compiled = compile_source_file_with_options(
        &path,
        strict_lua_compile_options().expect("strict options"),
    )
    .unwrap_or_else(|error| panic!("{name} failed to compile through SourcePlugin: {error}"));
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("register lua hosts");
    let mut vm = Vm::new(compiled.program);
    let imports = vm.program().imports.clone();
    let schemas = vm.program().host_import_schemas().to_vec();
    let plan = registry
        .prepare_shared_plan_with_schemas(&imports, &schemas)
        .unwrap_or_else(|error| panic!("{name} exact bind plan: {error}"));
    registry
        .bind_vm_with_plan(&mut vm, &plan)
        .unwrap_or_else(|error| panic!("{name} exact bind: {error}"));
    let _ = install_lua_runtime;
    let status = LuaCollection::run_vm(&mut vm, None)?;
    assert_eq!(status, VmStatus::Halted, "{name} must halt");
    LuaCollection::product_values(&mut vm)
}

fn number(name: &str, source: &str) -> f64 {
    match run_chunk(name, source).expect(name).as_slice() {
        [Value::Float(value)] => *value,
        other => panic!("{name} projected {other:?}"),
    }
}

#[test]
fn local_function_call_returns_number() {
    assert_eq!(
        number(
            "local-function.lua",
            "local function f() return 7 end return f()\n"
        ),
        7.0
    );
}

#[test]
fn local_function_adds_two_arguments() {
    assert_eq!(
        number(
            "add-arguments.lua",
            "local function add(a, b) return a + b end return add(2, 5)\n"
        ),
        7.0
    );
}

#[test]
fn local_function_recurses_to_base() {
    assert_eq!(
        number(
            "recurse.lua",
            "local function down(n) if n == 0 then return 1 else return down(n - 1) end end return down(3)\n"
        ),
        1.0
    );
}

#[test]
fn two_closures_share_one_mutable_upvalue() {
    assert_eq!(
        number(
            "shared-upvalue.lua",
            "local x = 1\nlocal function inc() x = x + 1 end\nlocal function read() return x end\ninc()\ninc()\nreturn read()\n"
        ),
        3.0
    );
}

#[test]
fn parameter_callee_adds_one() {
    assert_eq!(
        number(
            "param-callee.lua",
            "local function apply(f, x) return f(x) end local function inc(x) return x + 1 end return apply(inc, 2)\n"
        ),
        3.0
    );
}

#[test]
fn returned_closure_adds_one() {
    assert_eq!(
        number(
            "returned-closure.lua",
            "local function make() return function(x) return x + 1 end end return make()(2)\n"
        ),
        3.0
    );
}

#[test]
fn missing_argument_is_nil() {
    assert_eq!(
        number(
            "missing-arg.lua",
            "local function second(a, b) if b == nil then return 1 else return 2 end end return second(7)\n"
        ),
        1.0
    );
}

#[test]
fn extra_argument_runs_before_body() {
    assert_eq!(
        number(
            "extra-arg.lua",
            "local x = 1\nlocal function bump() x = x + 1 return 9 end\nlocal function take(a) return a end\nreturn take(4, bump()) + x\n"
        ),
        6.0
    );
}

#[test]
fn table_field_callee_adds_one() {
    assert_eq!(
        number(
            "table-field-callee.lua",
            "local t = {}\nt.f = function(x) return x + 1 end\nreturn t.f(2)\n"
        ),
        3.0
    );
}

#[test]
fn method_call_passes_receiver_once() {
    assert_eq!(
        number(
            "method-call.lua",
            "local n = 0\nlocal function recv()\n  n = n + 1\n  return { m = function(self, x) return x + n end }\nend\nreturn recv():m(5) + n\n"
        ),
        7.0
    );
}

fn bridge_error(name: &str, mut mutate: impl FnMut(&mut vm::CallablePrototype)) -> String {
    let dir = exclusive_dir("lua-call-production");
    let path = dir.join(name);
    std::fs::write(&path, "local function f() return 1 end return f()\n")
        .expect("write lua source");
    let mut compiled = compile_source_file_with_options(
        &path,
        strict_lua_compile_options().expect("strict options"),
    )
    .unwrap_or_else(|error| panic!("{name} failed to compile: {error}"));
    let mut found = false;
    for prototype in &mut compiled.program.callable_prototypes {
        if prototype.kind == vm::CallableKind::FunctionItem
            && prototype.arity == 2
            && prototype.capture_slots.is_empty()
        {
            mutate(prototype);
            found = true;
        }
    }
    assert!(found, "{name} compiled no function-item prototype");
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("register lua hosts");
    let mut vm = Vm::new(compiled.program);
    let imports = vm.program().imports.clone();
    let schemas = vm.program().host_import_schemas().to_vec();
    let plan = registry
        .prepare_shared_plan_with_schemas(&imports, &schemas)
        .unwrap_or_else(|error| panic!("{name} exact bind plan: {error}"));
    registry
        .bind_vm_with_plan(&mut vm, &plan)
        .unwrap_or_else(|error| panic!("{name} exact bind: {error}"));
    let _ = install_lua_runtime;
    match LuaCollection::run_vm(&mut vm, None) {
        Err(error) => format!("{error:?}"),
        Ok(_) => panic!("{name} accepted a broken callable bridge"),
    }
}

#[test]
fn bridge_rejects_core_closure_kind() {
    let error = bridge_error("bridge-kind.lua", |prototype| {
        prototype.kind = vm::CallableKind::Closure;
    });
    assert!(
        error.contains("lua call publish requires a function item"),
        "{error}"
    );
}

#[test]
fn bridge_rejects_host_function_kind() {
    let error = bridge_error("bridge-host-kind.lua", |prototype| {
        prototype.kind = vm::CallableKind::HostFunction;
    });
    assert!(
        error.contains("lua call publish requires a function item"),
        "{error}"
    );
}

#[test]
fn bridge_rejects_missing_schema() {
    let error = bridge_error("bridge-schema.lua", |prototype| {
        prototype.schema = None;
    });
    assert!(
        error.contains("lua call bridge schema does not match the nominal callable"),
        "{error}"
    );
}

#[test]
fn bridge_rejects_host_import_target() {
    let error = bridge_error("bridge-target.lua", |prototype| {
        prototype.target = vm::CallableTarget::HostImport(0);
    });
    assert!(
        error.contains("lua call bridge target is not a script function"),
        "{error}"
    );
}

#[test]
fn bridge_rejects_non_bridge_arity() {
    let error = bridge_error("bridge-arity.lua", |prototype| {
        prototype.arity = 1;
    });
    assert!(
        error.contains("lua call bridge signature is not env plus pack"),
        "{error}"
    );
}

#[test]
fn bridge_rejects_core_capture() {
    let error = bridge_error("bridge-capture.lua", |prototype| {
        prototype.capture_source_slots.push(0);
        prototype.capture_slots.push(0);
        prototype.capture_modes.push(vm::CaptureBindingMode::Copy);
    });
    // FunctionRef has no BindCallable. Core does not reject this mutation
    // before the adapter; the adapter itself refuses the escaping capture.
    assert!(
        error.contains("lua call bridge has an escaping core capture"),
        "{error}"
    );
}

#[test]
fn call_uses_metatable_call_field() {
    assert_eq!(
        number(
            "call-metatable.lua",
            "local t = {}\nlocal mt = {}\nmt.__call = function(self, x) return x + 1 end\nsetmetatable(t, mt)\nreturn t(2)\n",
        ),
        3.0
    );
}

#[test]
fn returned_closure_shares_mutable_upvalue() {
    assert_eq!(
        number(
            "returned-capture.lua",
            "local x = 1\nlocal function make() return function() x = x + 1 return x end end\nlocal inc = make()\ninc()\nreturn inc()\n"
        ),
        3.0
    );
}

#[test]
fn pcall_returns_target_result() {
    assert_eq!(
        number(
            "pcall-add.lua",
            "local function add(a, b) return a + b end\nlocal ok, n = pcall(add, 2, 3)\nif ok then return n else return 0 end\n"
        ),
        5.0
    );
}

#[test]
fn protected_pcall_alias_calls_target() {
    assert_eq!(
        number(
            "pcall-alias.lua",
            "local call = pcall\nlocal function add(a, b) return a + b end\nlocal ok, n = call(add, 2, 3)\nif ok then return n else return 0 end\n"
        ),
        5.0
    );
}

#[test]
fn protected_pcall_error_is_false() {
    assert_eq!(
        number(
            "pcall-error.lua",
            "local ok = pcall(function() error(\"boom\") end)\nif ok then return 1 else return 0 end\n"
        ),
        0.0
    );
}

#[test]
fn protected_pcall_arithmetic_is_false() {
    assert_eq!(
        number(
            "pcall-add-nil.lua",
            "local ok = pcall(function() return 1 + nil end)\nif ok then return 1 else return 0 end\n"
        ),
        0.0
    );
}

#[test]
fn protected_xpcall_success_skips_handler() {
    assert_eq!(
        number(
            "xpcall-success.lua",
            "local n = 0\nlocal function handler() n = 1 return 0 end\nlocal ok, v = xpcall(function(x) return x + 1 end, handler, 4)\nif ok and n == 0 then return v else return 0 end\n"
        ),
        5.0
    );
}

#[test]
fn protected_xpcall_handler_first_only() {
    assert_eq!(
        number(
            "xpcall-handler.lua",
            "local ok, v = xpcall(function() error(\"x\") end, function() return 9, 8 end)\nif ok then return 0 else return v end\n"
        ),
        9.0
    );
}

#[test]
fn third_result_alone_is_kept() {
    assert_eq!(
        values(
            "third-alone.lua",
            "local function multi() return 10, nil, 20 end\nlocal a, b, c = multi()\nreturn a, b, c\n"
        ),
        vec![Value::Float(10.0), Value::Null, Value::Float(20.0)]
    );
}

#[test]
fn stored_closure_is_callable() {
    assert_eq!(
        values(
            "stored-closure.lua",
            "local function make() return function(x) return x + 1 end end\nlocal f = make()\nreturn f(2)\n"
        ),
        vec![Value::Float(3.0)]
    );
}

fn values(name: &str, source: &str) -> Vec<Value> {
    run_chunk(name, source).unwrap_or_else(|error| panic!("{name}: {error}"))
}

#[test]
fn protected_xpcall_handler_none_is_nil() {
    assert_eq!(
        values(
            "xpcall-none.lua",
            "local ok, v = xpcall(function() error(\"x\") end, function() end)\nreturn ok, v\n"
        ),
        vec![Value::Bool(false), Value::Null]
    );
}

#[test]
fn protected_xpcall_handler_fail_is_measured_string() {
    match values(
        "xpcall-handler-fail.lua",
        "local ok, v = xpcall(function() error(\"x\") end, function() error(\"again\") end)\nreturn ok, v\n",
    )
    .as_slice()
    {
        [Value::Bool(false), Value::Bytes(bytes)] => {
            assert_eq!(bytes.as_slice(), b"error in error handling");
        }
        other => panic!("handler failure projected {other:?}"),
    }
}

#[test]
fn root_multi_exact_and_zero_versus_one_nil() {
    assert_eq!(
        values("root-multi.lua", "return 1, nil, 2\n"),
        vec![Value::Float(1.0), Value::Null, Value::Float(2.0)]
    );
    assert!(
        values(
            "root-zero.lua",
            "local function none() end\nreturn none()\n"
        )
        .is_empty()
    );
    assert_eq!(
        values("root-one-nil.lua", "return nil\n"),
        vec![Value::Null]
    );
}

#[test]
fn parenthesized_call_is_one_result() {
    assert_eq!(
        values(
            "paren.lua",
            "local function multi() return 10, nil, 20 end\nreturn (multi())\n"
        ),
        vec![Value::Float(10.0)]
    );
}

#[test]
fn vararg_forwards_interior_nil() {
    assert_eq!(
        values(
            "vararg.lua",
            "local function produce() return 1, nil, 3 end\nlocal function forward(...) return ... end\nreturn forward(produce())\n"
        ),
        vec![Value::Float(1.0), Value::Null, Value::Float(3.0)]
    );
}

#[test]
fn nontail_adjust_and_parallel_rhs() {
    assert_eq!(
        values(
            "adjust.lua",
            "local function multi() return 10, nil, 20 end\nlocal a, b, c = multi()\nlocal d, e = multi(), 5\nlocal x, y = 1, 2\nx, y = y, x\nreturn a, b, c, d, e, x, y\n"
        ),
        vec![
            Value::Float(10.0),
            Value::Null,
            Value::Float(20.0),
            Value::Float(10.0),
            Value::Float(5.0),
            Value::Float(2.0),
            Value::Float(1.0),
        ]
    );
}

#[test]
fn table_constructor_expands_only_last_item() {
    assert_eq!(
        values(
            "table-tail.lua",
            "local function multi() return 2, nil, 4 end\nlocal t = {1, multi()}\nreturn t[1], t[2], t[3], t[4]\n"
        ),
        vec![
            Value::Float(1.0),
            Value::Float(2.0),
            Value::Null,
            Value::Float(4.0),
        ]
    );
}

#[test]
fn same_depth_siblings_do_not_share_cells() {
    assert_eq!(
        values(
            "siblings.lua",
            "local function left()\n  local x = 1\n  return function() return x end\nend\nlocal function right()\n  local y = 2\n  return function() return y end\nend\nlocal a = left()\nlocal b = right()\nreturn a(), b()\n"
        ),
        vec![Value::Float(1.0), Value::Float(2.0)]
    );
}

#[test]
fn method_receiver_is_evaluated_once() {
    assert_eq!(
        values(
            "method.lua",
            "local n = 0\nlocal obj = { v = 4 }\nobj.m = function(self, x) return self.v + x end\nlocal function recv()\n  n = n + 1\n  return obj\nend\nreturn recv():m(3), n\n"
        ),
        vec![Value::Float(7.0), Value::Float(1.0)]
    );
}

fn prepare(name: &str, source: &str) -> Vm {
    let dir = exclusive_dir("lua-call-production");
    let path = dir.join(name);
    std::fs::write(&path, source).expect("write lua source");
    let compiled = compile_source_file_with_options(
        &path,
        strict_lua_compile_options().expect("strict options"),
    )
    .unwrap_or_else(|error| panic!("{name} failed to compile through SourcePlugin: {error}"));
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("register lua hosts");
    let mut vm = Vm::new(compiled.program);
    let imports = vm.program().imports.clone();
    let schemas = vm.program().host_import_schemas().to_vec();
    let plan = registry
        .prepare_shared_plan_with_schemas(&imports, &schemas)
        .unwrap_or_else(|error| panic!("{name} exact bind plan: {error}"));
    registry
        .bind_vm_with_plan(&mut vm, &plan)
        .unwrap_or_else(|error| panic!("{name} exact bind: {error}"));
    let _ = install_lua_runtime;
    vm
}

#[test]
fn child_fuel_stops_are_not_guest_and_resume_same_vm() {
    let mut vm = prepare(
        "fuel.lua",
        "local function spin()\n  local i = 0\n  while true do i = i + 1 end\n  return i\nend\nreturn spin()\n",
    );
    vm.set_fuel(4);
    vm.set_fuel_check_interval(1).expect("fuel interval");
    let first = LuaCollection::run_vm(&mut vm, None).expect("first fuel stop");
    assert_eq!(first, VmStatus::Yielded);
    assert_eq!(vm.last_yield_reason(), Some(vm::VmYieldReason::Fuel));
    assert_ne!(
        LuaCollection::fault_class(&vm::VmError::OutOfFuel {
            needed: 1,
            remaining: 0,
        }),
        "guest"
    );
    vm.set_fuel(4);
    let second = LuaCollection::run_vm(&mut vm, None).expect("second fuel stop");
    assert_eq!(second, VmStatus::Yielded);
    assert_eq!(vm.last_yield_reason(), Some(vm::VmYieldReason::Fuel));
}

#[test]
fn repeated_calls_do_not_grow_halted_resources() {
    let source = |count: i64| {
        format!(
            "local function add(a, b) return a + b end\nlocal n = 0\nlocal i = 0\nwhile i < {count} do\n  n = add(n, 1)\n  i = i + 1\nend\nreturn n\n"
        )
    };
    let mut small = prepare("repeat-small.lua", &source(4));
    let small_values = {
        let status = LuaCollection::run_vm(&mut small, None).expect("small");
        assert_eq!(status, VmStatus::Halted);
        LuaCollection::product_values(&mut small).expect("small product")
    };
    let small_live = small.host_context().resource_count();
    let mut large = prepare("repeat-large.lua", &source(40));
    let large_values = {
        let status = LuaCollection::run_vm(&mut large, None).expect("large");
        assert_eq!(status, VmStatus::Halted);
        LuaCollection::product_values(&mut large).expect("large product")
    };
    let large_live = large.host_context().resource_count();
    assert_eq!(small_values, vec![Value::Float(4.0)]);
    assert_eq!(large_values, vec![Value::Float(40.0)]);
    assert!(
        large_live <= small_live.saturating_add(2),
        "halted resources grew with call count: small={small_live} large={large_live}"
    );
}

fn cli_stack(path: &std::path::Path) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(path)
        .output()
        .expect("launch pd-vm-compat-run");
    assert!(
        output.status.success(),
        "cli failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("cli stdout")
}

fn assert_same_product(name: &str, source: &str, expected: &[Value]) {
    let dir = exclusive_dir("lua-call-cli-same");
    let path = dir.join(name);
    std::fs::write(&path, source).expect("write");
    let values = run_chunk(name, source).unwrap_or_else(|error| panic!("{name}: {error}"));
    let again = run_chunk(name, source).unwrap_or_else(|error| panic!("{name} again: {error}"));
    assert_eq!(values, again, "{name} repeated projection changed");
    assert_eq!(values, expected, "{name} library product");
    let cli = cli_stack(&path);
    let library = format!("vm halted\nstack: {values:?}\n");
    assert_eq!(cli, library, "{name} cli and library product_values differ");
}

#[test]
fn cli_and_library_share_zero_nil_bytes_and_signed_zero() {
    assert_same_product("root-zero.lua", "return\n", &[]);
    assert_same_product("root-one-nil.lua", "return nil\n", &[Value::Null]);
    let neg = -0.0f64;
    let pos = 0.0f64;
    assert!(neg.is_sign_negative() && !pos.is_sign_negative());
    assert_same_product("pos-zero.lua", "return 0\n", &[Value::Float(pos)]);
    assert_same_product("neg-zero.lua", "return -0\n", &[Value::Float(neg)]);
    let cli_pos = {
        let dir = exclusive_dir("lua-call-sign");
        let path = dir.join("pos.lua");
        std::fs::write(&path, "return 0\n").unwrap();
        cli_stack(&path)
    };
    let cli_neg = {
        let dir = exclusive_dir("lua-call-sign");
        let path = dir.join("neg.lua");
        std::fs::write(&path, "return -0\n").unwrap();
        cli_stack(&path)
    };
    assert_ne!(cli_pos, cli_neg, "cli collapsed signed zero");
    assert_same_product(
        "tail-shape.lua",
        "local function multi() return -0, nil, \"\\0\\255\\1\", nil end\nlocal function tail() return multi() end\nreturn tail()\n",
        &[
            Value::Float(neg),
            Value::Null,
            Value::bytes([0, 255, 1]),
            Value::Null,
        ],
    );
}

#[test]
fn completion_projection_rejects_foreign_wrong_type_closed_and_reset() {
    let mut vm = prepare("completion-one.lua", "return 1\n");
    let status = LuaCollection::run_vm(&mut vm, None).expect("run");
    assert_eq!(status, VmStatus::Halted);
    let raw = match vm.stack() {
        [Value::Int(raw)] => *raw,
        other => panic!("halt stack is not one completion handle: {other:?}"),
    };
    let handle = ResourceHandle::from_raw(raw as u64).expect("handle");
    let completion = ResourceTypeKey::new("lua.completion").expect("key");
    vm.execution_scope()
        .resources()
        .validate_resource_type_key(handle, &completion)
        .expect("halt stack must be the current completion");
    let first = LuaCollection::product_values(&mut vm).expect("product");
    let second = LuaCollection::product_values(&mut vm).expect("repeat product");
    assert_eq!(first, vec![Value::Float(1.0)]);
    assert_eq!(second, first, "projection consumed the completion");

    let foreign = project_injected(Value::Int(raw));
    assert!(foreign.is_err(), "foreign vm accepted the completion token");

    let wrong = reject_other_resource();
    assert!(wrong.is_err(), "wrong type key was projected");

    close_scope(&mut vm);
    let closed = LuaCollection::product_values(&mut vm);
    assert!(closed.is_err(), "closed completion was projected");
    vm.execution_scope()
        .resources()
        .validate_resource_type_key(handle, &completion)
        .expect_err("closed completion key must fail");

    let mut again = prepare("completion-reset.lua", "return 1\n");
    LuaCollection::run_vm(&mut again, None).expect("run");
    let saved = match again.stack() {
        [Value::Int(raw)] => *raw,
        other => panic!("{other:?}"),
    };
    let saved_handle = ResourceHandle::from_raw(saved as u64).expect("handle");
    again.reset_for_reuse().expect("start reset");
    let waker = std::task::Waker::noop();
    let mut context = std::task::Context::from_waker(&waker);
    assert!(matches!(
        again.poll_reset_for_reuse(&mut context),
        std::task::Poll::Ready(Ok(()))
    ));
    let error = again
        .execution_scope()
        .resources()
        .validate_resource_type_key(saved_handle, &completion)
        .expect_err("reset must invalidate the completion token");
    assert_eq!(error.code(), ResourceErrorCode::ResourceHandleWrongTable);
}

fn project_injected(value: Value) -> Result<Vec<Value>, vm::VmError> {
    let mut code = vm::BytecodeBuilder::new();
    code.ldloc(0);
    code.ret();
    let mut vm = Vm::new(vm::Program::new(Vec::new(), code.finish()));
    vm.set_local(0, value).expect("inject");
    assert_eq!(vm.run().expect("inject run"), VmStatus::Halted);
    LuaCollection::product_values(&mut vm)
}

fn reject_other_resource() -> Result<Vec<Value>, vm::VmError> {
    let mut code = vm::BytecodeBuilder::new();
    code.ldloc(0);
    code.ret();
    let mut vm = Vm::new(vm::Program::new(Vec::new(), code.finish()));
    let created = vm
        .execution_scope()
        .push_resource(OtherResource)
        .expect("other");
    vm.set_local(0, Value::Int(created.handle().raw() as i64))
        .expect("inject other");
    assert_eq!(vm.run().expect("other run"), VmStatus::Halted);
    LuaCollection::product_values(&mut vm)
}

struct OtherResource;

impl HostResource for OtherResource {
    fn resource_type_key() -> Option<ResourceTypeKey> {
        Some(ResourceTypeKey::new("test.call.other").expect("key"))
    }
}

fn close_scope(vm: &mut Vm) {
    vm.execution_scope()
        .begin_close(ResourceCloseReason::Requested)
        .expect("begin close");
    let waker = std::task::Waker::noop();
    let mut context = std::task::Context::from_waker(&waker);
    assert!(matches!(
        vm.execution_scope().poll_close(&mut context),
        std::task::Poll::Ready(Ok(_))
    ));
}

#[test]
fn optional_builtins_first_used_inside_nested_functions_work() {
    // First used only inside a local function body
    assert_eq!(
        values(
            "nested-select-body.lua",
            "local function f(...) return select('#', ...), select(2, ...) end
return f(10, nil, 30)
"
        ),
        vec![Value::Float(3.0), Value::Null, Value::Float(30.0)]
    );
    assert_eq!(
        values(
            "nested-type-body.lua",
            "local function f(x) return type(x) end
return f(nil), f(1), f('a'), f({})
"
        ),
        vec![
            Value::bytes(b"nil"),
            Value::bytes(b"number"),
            Value::bytes(b"string"),
            Value::bytes(b"table"),
        ]
    );
    // First used inside nested function branch and loop
    assert_eq!(
        values(
            "nested-select-type-branch-loop.lua",
            "local function outer(flag)
  local function inner(...)
    local n = 0
    for i = 1, 2 do
      if flag then
        n = n + select('#', ...)
      end
    end
    return n, type(inner)
  end
  return inner(1, nil)
end
return outer(true)
"
        ),
        vec![Value::Float(4.0), Value::bytes(b"function")]
    );
    // Top-level control and prior-top-level-use control
    assert_eq!(
        values(
            "top-level-select-type.lua",
            "return select('#', 1, nil), type(true)
"
        ),
        vec![Value::Float(2.0), Value::bytes(b"boolean")]
    );
    assert_eq!(
        values(
            "prior-top-then-nested-select-type.lua",
            "local a = select('#', 1)
local b = type(a)
local function f(...) return a, b, select('#', ...), type(...) end
return f(nil, 2)
"
        ),
        vec![
            Value::Float(1.0),
            Value::bytes(b"number"),
            Value::Float(2.0),
            Value::bytes(b"nil"),
        ]
    );
    // Aliases and local shadowing inside nested functions
    assert_eq!(
        values(
            "nested-builtin-alias-and-shadow.lua",
            "local function aliased()
  local s = select
  local t = type
  return s('#', 1, nil, 3), t(s)
end
local function shadowed()
  local select = function() return 42 end
  local type = function() return 'custom' end
  return select('#', 1), type(1)
end
return aliased(), shadowed()
"
        ),
        vec![
            Value::Float(3.0),
            Value::Float(42.0),
            Value::bytes(b"custom")
        ]
    );
    // Directly affected original cases: tail_zero, tail_one_nil, parenthesized_single, xpcall forwarding
    assert!(
        values(
            "affected-tail-zero.lua",
            "local n = 0
local function none() n = n + 1 end
local function tail() return none() end
local function go()
  local count = select('#', tail())
  assert(count == 0)
  assert(n == 1)
  return tail()
end
return go()
"
        )
        .is_empty()
    );
    assert_eq!(
        values(
            "affected-tail-one-nil.lua",
            "local function one() return nil end
local function tail() return one() end
local function go()
  assert(select('#', tail()) == 1)
  return tail()
end
return go()
"
        ),
        vec![Value::Null]
    );
    assert_eq!(
        values(
            "affected-parenthesized-single.lua",
            "local n = 0
local function multi() n = n + 1 return 10, nil, 'x' end
local function paren() return (multi()) end
local function go()
  assert(n == 0)
  assert(select('#', paren()) == 1)
  assert(n == 1)
  return paren()
end
return go()
"
        ),
        vec![Value::Float(10.0)]
    );
    assert_eq!(
        values(
            "affected-xpcall-forward.lua",
            "local hcalls = 0
local forwarded = -1
local function body(...)
  forwarded = select('#', ...)
  return ...
end
local function handler()
  hcalls = hcalls + 1
  return 'no'
end
local function widths(...)
  return select('#', ...), ...
end
local width, ok, a, b, c = widths(xpcall(body, handler, 10, nil, '\\0\\255'))
assert(hcalls == 0)
assert(forwarded == 3)
assert(width == 4)
assert(ok == true)
assert(a == 10 and b == nil)
assert(type(c) == 'string' and #c == 2)
return hcalls, forwarded, width, ok, a, b, c
"
        ),
        vec![
            Value::Float(0.0),
            Value::Float(3.0),
            Value::Float(4.0),
            Value::Bool(true),
            Value::Float(10.0),
            Value::Null,
            Value::bytes([0, 255]),
        ]
    );
}

#[test]
fn review_groups_declarations_cells_metamethods_and_builtins_work() {
    // Group 2: ordinary global, dotted, and method declarations (incl. self evaluated once)
    assert_eq!(
        values(
            "ordinary-function-decls.lua",
            "function g(x) return x + 1 end
local t = { base = 10 }
function t.add(a, b) return a + b end
local calls = 0
local function get_t() calls = calls + 1 return t end
function t:inc(d) return self.base + d end
local r = get_t():inc(5)
return g(2), t.add(3, 4), r, calls
"
        ),
        vec![
            Value::Float(3.0),
            Value::Float(7.0),
            Value::Float(15.0),
            Value::Float(1.0),
        ]
    );
    // Group 3a: per-iteration cells for numeric-for and loop locals
    assert_eq!(
        values(
            "per-iteration-cells.lua",
            "local fns = {}
for i = 1, 3 do
  local doubled = i * 2
  fns[i] = function() return i + doubled end
end
return fns[1](), fns[2](), fns[3]()
"
        ),
        vec![Value::Float(3.0), Value::Float(6.0), Value::Float(9.0)]
    );
    // Group 3b: argument-time __call replacement, pcall/xpcall callable receivers, and non-function __call rejection
    assert_eq!(
        values(
            "call-time-metamethod-and-receivers.lua",
            "local mt = { __call = function(self, x) return x + 1 end }
local obj = setmetatable({ tag = 10 }, mt)
local function swap()
  mt.__call = function(self, x) return self.tag + x end
  return 4
end
local r1 = obj(swap())
local ok_p, r2 = pcall(obj, 3)
local hmt = { __call = function(self, err) return self.prefix .. err end }
local h = setmetatable({ prefix = 'H:' }, hmt)
local ok_x, r3 = xpcall(function() error('boom') end, h)
local bad_outer = setmetatable({}, { __call = setmetatable({}, { __call = function() return 99 end }) })
local ok_bad, bad_err = pcall(bad_outer)
return r1, ok_p, r2, ok_x, r3, ok_bad, type(bad_err)
"
        ),
        vec![
            Value::Float(14.0),
            Value::Bool(true),
            Value::Float(13.0),
            Value::Bool(false),
            Value::bytes(b"H:boom"),
            Value::Bool(false),
            Value::bytes(b"string"),
        ]
    );
    // Group 3c: setmetatable/getmetatable/collectgarbage aliases, shadowing, override, and pcall-caught guest errors
    assert_eq!(
        values(
            "table-builtins-alias-shadow-pcall.lua",
            "local sm = setmetatable
local gm = getmetatable
local cg = collectgarbage
local t = {}
local mt = { k = 7 }
assert(sm(t, mt) == t)
assert(gm(t) == mt)
assert(gm(123) == nil)
local ok_sm1 = pcall(sm, 1, mt)
local ok_sm2 = pcall(sm, t, 42)
local ok_sm3 = pcall(sm, t)
local ok_cg = pcall(cg, 'bogus')
local ok_cg_ok, cg_val = pcall(cg, 'count')
local function shadowed()
  local setmetatable = function() return 99 end
  local getmetatable = function() return 88 end
  local collectgarbage = function() return 77 end
  return setmetatable(), getmetatable(), collectgarbage()
end
local s1, s2, s3 = shadowed()
return ok_sm1, ok_sm2, ok_sm3, ok_cg, ok_cg_ok, type(cg_val), s1, s2, s3
"
        ),
        vec![
            Value::Bool(false),
            Value::Bool(false),
            Value::Bool(false),
            Value::Bool(false),
            Value::Bool(true),
            Value::bytes(b"number"),
            Value::Float(99.0),
            Value::Float(88.0),
            Value::Float(77.0),
        ]
    );
}

#[test]
fn chj14_no_library_companions_prove_call_adjust_and_protected_semantics() {
    // No-library companion for dynamic_callee/local_param_field_return.lua (replaces table.concat with plain Lua join)
    assert_eq!(
        values(
            "companion-dynamic-callee-local-param-field-return.lua",
            "local log = {}
local function mark(tag)
  log[#log + 1] = tag
end
local function local_body(x)
  mark('ran-local')
  return x + 1
end
local function call_param(f, x)
  mark('enter-param')
  return f(x)
end
local function produce_param()
  mark('eval-param')
  return function(x)
    mark('ran-param')
    return x + 2
  end
end
local box = {
  fn = function(x)
    mark('ran-field')
    return x + 3
  end,
}
local function field_receiver()
  mark('eval-field-recv')
  return box
end
local function produce_return()
  mark('eval-return')
  return function(x)
    mark('ran-return')
    return x + 4
  end
end
local a = local_body(10)
local b = call_param(produce_param(), 20)
local c = field_receiver().fn(30)
local d = produce_return()(40)
assert(a == 11)
assert(b == 22)
assert(c == 33)
assert(d == 44)
assert(#log == 8)
local joined = ''
for i = 1, #log do
  if i > 1 then
    joined = joined .. ','
  end
  joined = joined .. log[i]
end
return a, b, c, d, joined
"
        ),
        vec![
            Value::Float(11.0),
            Value::Float(22.0),
            Value::Float(33.0),
            Value::Float(44.0),
            Value::bytes(
                b"ran-local,eval-param,enter-param,ran-param,eval-field-recv,ran-field,eval-return,ran-return"
            ),
        ]
    );

    // No-library companion for adjust/parallel_and_constructor.lua (replaces table.concat with plain Lua join)
    assert_eq!(
        values(
            "companion-adjust-parallel-and-constructor.lua",
            "local order = {}
local function mark(tag)
  order[#order + 1] = tag
end
local function multi()
  mark('multi')
  return 10, nil, 20
end
local function single()
  mark('single')
  return 7
end
local a, b, c, d = single(), multi()
local e, f, g = multi(), single()
local t = { single(), multi() }
local u = { multi(), single() }
local joined = ''
for i = 1, #order do
  if i > 1 then
    joined = joined .. ','
  end
  joined = joined .. order[i]
end
assert(joined == 'single,multi,multi,single,single,multi,multi,single')
assert(a == 7 and b == 10 and c == nil and d == 20)
assert(e == 10 and f == 7 and g == nil)
assert(t[1] == 7 and t[2] == 10 and t[3] == nil and t[4] == 20)
assert(u[1] == 10 and u[2] == 7 and u[3] == nil)
return a, b, c, d, e, f, g, t[1], t[2], t[3], t[4], u[1], u[2], u[3], joined
"
        ),
        vec![
            Value::Float(7.0),
            Value::Float(10.0),
            Value::Null,
            Value::Float(20.0),
            Value::Float(10.0),
            Value::Float(7.0),
            Value::Null,
            Value::Float(7.0),
            Value::Float(10.0),
            Value::Null,
            Value::Float(20.0),
            Value::Float(10.0),
            Value::Float(7.0),
            Value::Null,
            Value::bytes(b"single,multi,multi,single,single,multi,multi,single"),
        ]
    );

    // No-library companion for protected/pcall_success_multi.lua (replaces string.byte with raw byte string equality)
    assert_eq!(
        values(
            "companion-protected-pcall-success-multi.lua",
            "local function multi()
  return 1, nil, '\\0\\255', nil
end
local function widths(...)
  return select('#', ...), ...
end
local n, ok, a, b, c, d = widths(pcall(multi))
assert(n == 5)
assert(ok == true)
assert(a == 1 and b == nil and d == nil)
assert(type(c) == 'string' and #c == 2 and c == '\\0\\255')
return ok, a, b, c, d
"
        ),
        vec![
            Value::Bool(true),
            Value::Float(1.0),
            Value::Null,
            Value::bytes([0, 255]),
            Value::Null,
        ]
    );

    // No-library companion for protected/xpcall_forward_and_success.lua (replaces string.byte with raw byte string equality)
    assert_eq!(
        values(
            "companion-protected-xpcall-forward-and-success.lua",
            "local hcalls = 0
local forwarded = -1
local function body(...)
  forwarded = select('#', ...)
  return ...
end
local function handler()
  hcalls = hcalls + 1
  return 'no'
end
local function widths(...)
  return select('#', ...), ...
end
local width, ok, a, b, c = widths(xpcall(body, handler, 10, nil, '\\0\\255'))
assert(hcalls == 0)
assert(forwarded == 3)
assert(width == 4)
assert(ok == true)
assert(a == 10 and b == nil)
assert(type(c) == 'string' and #c == 2 and c == '\\0\\255')
return hcalls, forwarded, width, ok, a, b, c
"
        ),
        vec![
            Value::Float(0.0),
            Value::Float(3.0),
            Value::Float(4.0),
            Value::Bool(true),
            Value::Float(10.0),
            Value::Null,
            Value::bytes([0, 255]),
        ]
    );
}

#[test]
fn binary_weak_mode_matrix_roundtrip_and_transitions() {
    // Exact parent binary_mode counterexample plus raw-byte roundtrip.
    assert_eq!(
        values(
            "binary-mode-repro.lua",
            concat!(
                "local mt = { __mode = '\\255v' }\n",
                "local w = setmetatable({}, mt)\n",
                "local held = { tag = 1 }\n",
                "w.held = held\n",
                "do local t = {}; w[1] = t end\n",
                "local before = w[1] ~= nil\n",
                "collectgarbage()\n",
                "return before, w[1] == nil, w.held == held, mt.__mode == '\\255v', type(mt.__mode), #mt.__mode, mt.__mode\n",
            )
        ),
        vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::bytes(b"string"),
            Value::Float(2.0),
            Value::bytes([255, b'v']),
        ]
    );

    // Parameterized raw-byte __mode matrix matching fixed LuaJIT -joff.
    let matrix: &[(&str, &str, usize, bool, bool)] = &[
        ("empty", "", 0, false, false),
        ("x_only", "x", 1, false, false),
        ("ff_only", r"\255", 1, false, false),
        ("ff_v", r"\255v", 2, true, false),
        ("v_ff", r"v\255", 2, true, false),
        ("ff_k", r"\255k", 2, false, true),
        ("k_ff", r"k\255", 2, false, true),
        ("ff_kv", r"\255kv", 3, true, true),
        ("nul_v", r"\0v", 2, false, false),
        ("v_nul", r"v\0", 2, true, false),
        ("nul_k", r"\0k", 2, false, false),
        ("k_nul", r"k\0", 2, false, true),
        ("k_nul_v", r"k\0v", 3, false, true),
        ("v_nul_k", r"v\0k", 3, true, false),
        ("ff_nul_v", r"\255\0v", 3, false, false),
        ("ff_v_nul", r"\255v\0", 3, true, false),
        ("nul_ff_v", r"\0\255v", 3, false, false),
    ];
    for &(label, mode_lit, mode_len, expect_v_cleared, expect_k_cleared) in matrix {
        let source = format!(
            concat!(
                "local mode = '{mode_lit}'\n",
                "local mt = {{ __mode = mode }}\n",
                "local wv = setmetatable({{}}, mt)\n",
                "local wk = setmetatable({{}}, mt)\n",
                "local key_probe = setmetatable({{}}, {{ __mode = 'v' }})\n",
                "local held = {{ 9 }}\n",
                "wv.held = held\n",
                "do local tv = {{}}; wv[1] = tv; local tk = {{}}; wk[tk] = 1; key_probe[1] = tk end\n",
                "local pre = wv[1] ~= nil and key_probe[1] ~= nil\n",
                "collectgarbage('collect')\n",
                "collectgarbage('collect')\n",
                "local rt = mt.__mode == mode and type(mt.__mode) == 'string' and #mt.__mode == {mode_len}\n",
                "return pre, wv[1] == nil, key_probe[1] == nil, wv.held == held, rt\n",
            ),
            mode_lit = mode_lit,
            mode_len = mode_len,
        );
        assert_eq!(
            values(&format!("binary-mode-{label}.lua"), &source),
            vec![
                Value::Bool(true),
                Value::Bool(expect_v_cleared),
                Value::Bool(expect_k_cleared),
                Value::Bool(true),
                Value::Bool(true),
            ],
            "matrix case {label} mismatch"
        );
    }

    // Mode transitions on a single metatable: strong -> weak-v -> NUL-strong -> nil -> weak-k.
    assert_eq!(
        values(
            "binary-mode-transitions.lua",
            concat!(
                "local mt = { __mode = '\\255' }\n",
                "local w = setmetatable({}, mt)\n",
                "do local a = {}; w[1] = a end\n",
                "collectgarbage('collect')\n",
                "local s1 = w[1] ~= nil\n",
                "mt.__mode = '\\255v'\n",
                "collectgarbage('collect')\n",
                "local s2 = w[1] == nil\n",
                "mt.__mode = '\\255\\0v'\n",
                "do local b = {}; w[2] = b end\n",
                "collectgarbage('collect')\n",
                "local s3 = w[2] ~= nil\n",
                "mt.__mode = nil\n",
                "collectgarbage('collect')\n",
                "local s4 = w[2] ~= nil\n",
                "mt.__mode = '\\255k'\n",
                "local wk = setmetatable({}, mt)\n",
                "local key_probe = setmetatable({}, { __mode = 'v' })\n",
                "do local k = {}; wk[k] = 7; key_probe[1] = k end\n",
                "collectgarbage('collect')\n",
                "local s5 = key_probe[1] == nil\n",
                "return s1, s2, s3, s4, s5\n",
            )
        ),
        vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
        ]
    );
}
