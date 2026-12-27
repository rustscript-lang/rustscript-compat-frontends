//! Real SourcePlugin proof for the Lua value shell.
//!
//! The chunk is ordinary Lua. Assignment clones the shell; `0` stays a number.
//! Projection borrows and can be repeated. Reset, close, and a foreign VM reject
//! the old handle.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use pd_vm_compat_frontends::{LuaCollection, register_lua_hosts, strict_lua_compile_options};
use vm::resource::ResourceErrorCode;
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

fn compile_chunk(name: &str, source: &str) -> vm::CompiledProgram {
    let dir = exclusive_dir("lua-value-carrier-probe");
    let path = dir.join(name);
    std::fs::write(&path, source).expect("write probe source");
    compile_source_file_with_options(&path, strict_lua_compile_options().expect("strict options"))
        .expect("compile carrier probe through the real SourcePlugin")
}

fn bind(program: vm::Program) -> Vm {
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("register carrier hosts");
    let mut vm = Vm::new(program);
    let imports = vm.program().imports.clone();
    let schemas = vm.program().host_import_schemas().to_vec();
    let plan = registry
        .prepare_shared_plan_with_schemas(&imports, &schemas)
        .expect("exact bind plan");
    registry
        .bind_vm_with_plan(&mut vm, &plan)
        .expect("exact bind");
    vm
}

fn halt(vm: &mut Vm) {
    let status = LuaCollection::run_vm(vm, None).expect("run probe");
    assert_eq!(status, VmStatus::Halted, "probe must halt");
}

#[test]
fn value_carrier_compiles_binds_clones_and_rejects_stale_handles() {
    let compiled = compile_chunk(
        "clone-zero.lua",
        // A table read is dynamically typed, so the assignment must copy a
        // boxed Lua value even though this particular input yields zero.
        "local t = {0}\nlocal n = t[1]\nlocal copy = n\nif copy == 0 then\n  copy = n\nend\nreturn copy\n",
    );
    let completion_key = ResourceTypeKey::new("lua.completion").expect("lua.completion key");
    assert!(
        compiled
            .program
            .imports
            .iter()
            .any(|import| import.name == "lua_value::clone"),
        "assignment must clone through lua_value::clone, imports: {:?}",
        compiled.program.imports
    );
    assert!(
        compiled
            .program
            .host_import_schemas()
            .iter()
            .any(|schema| schema
                .as_ref()
                .is_some_and(|schema| schema.name == "lua_value::clone")),
        "program schemas must name the real clone import"
    );

    let mut vm = bind(compiled.program);
    halt(&mut vm);

    let stack = vm.stack().to_vec();
    assert_eq!(
        stack.len(),
        1,
        "halt keeps the returned transport, got {stack:?}"
    );
    let Value::Int(raw) = stack[0] else {
        panic!("completion slot is not a resource handle: {stack:?}");
    };
    // Current completion protocol: the halted stack carries one lua.completion
    // transport, while lua.value shells belong to the product projection.
    let handle = ResourceHandle::from_raw(raw as u64).expect("handle");
    vm.execution_scope()
        .resources()
        .validate_resource_type_key(handle, &completion_key)
        .expect("returned transport is lua.completion");

    let product = LuaCollection::product_values(&mut vm).expect("project live shell");
    assert_eq!(
        product,
        vec![Value::Float(0.0)],
        "cloned zero stays a number"
    );
    let again = LuaCollection::product_values(&mut vm).expect("projection does not consume");
    assert_eq!(again, product);

    let foreign = project_injected(Value::Int(raw));
    assert!(
        foreign.is_err(),
        "a live handle from another VM must be rejected, got {foreign:?}"
    );

    close_scope(&mut vm);
    assert_eq!(
        vm.stack(),
        &[Value::Int(raw)],
        "scope close must keep the original halt stack"
    );
    let closed = LuaCollection::product_values(&mut vm);
    assert!(
        closed.is_err(),
        "a closed shell must be rejected by product projection, got {closed:?}"
    );

    let fresh = compile_chunk("reset.lua", "return 0\n");
    let mut reset_vm = bind(fresh.program);
    halt(&mut reset_vm);
    let Value::Int(stale_raw) = reset_vm.stack()[0] else {
        panic!("reset fixture did not halt on a handle");
    };
    let handle = ResourceHandle::from_raw(stale_raw as u64).expect("handle");
    reset_vm.reset_for_reuse().expect("start reset");
    let waker = std::task::Waker::noop();
    let mut context = std::task::Context::from_waker(&waker);
    assert!(
        matches!(
            reset_vm.poll_reset_for_reuse(&mut context),
            std::task::Poll::Ready(Ok(()))
        ),
        "reset must finish"
    );
    let stale = reset_vm
        .execution_scope()
        .resources()
        .validate_resource_type_key(handle, &completion_key)
        .expect_err("a handle after reset must be invalid");
    assert_eq!(stale.code(), ResourceErrorCode::ResourceHandleWrongTable);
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
