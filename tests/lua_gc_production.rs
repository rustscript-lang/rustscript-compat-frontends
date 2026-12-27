//! Production Lua GC scheduling, weak references, and userdata finalizer tests.
//!
//! Every case executes real `.lua` files through `strict_lua_compile_options`,
//! Core compilation, and the single product `Vm` + `ExecutionScope`-owned `LuaHeap`.

use std::path::{Path, PathBuf};

use pd_vm_compat_frontends::{LuaCollection, register_lua_hosts, strict_lua_compile_options};
use vm::{HostFunctionRegistry, Value, Vm, VmStatus, compile_source_file_with_options};

fn fixture_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/gc")
        .join(rel)
}

fn run_lua_file(path: &Path) -> Result<Vec<Value>, vm::VmError> {
    let compiled = compile_source_file_with_options(
        path,
        strict_lua_compile_options().expect("strict options"),
    )
    .unwrap_or_else(|error| {
        panic!(
            "{} failed to compile through SourcePlugin: {error}",
            path.display()
        )
    });
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("register lua hosts");
    let mut vm = Vm::new(compiled.program);
    let imports = vm.program().imports.clone();
    let schemas = vm.program().host_import_schemas().to_vec();
    let plan = registry
        .prepare_shared_plan_with_schemas(&imports, &schemas)
        .unwrap_or_else(|error| panic!("{} exact bind plan: {error}", path.display()));
    registry
        .bind_vm_with_plan(&mut vm, &plan)
        .unwrap_or_else(|error| panic!("{} exact bind: {error}", path.display()));
    let status = LuaCollection::run_vm(&mut vm, None)?;
    assert_eq!(status, VmStatus::Halted, "{} must halt", path.display());
    LuaCollection::product_values(&mut vm)
}

// ---------------------------------------------------------------------------
// Family 1: control_params (7 cases)
// ---------------------------------------------------------------------------

#[test]
fn control_params_stop_restart_isrunning() {
    let values = run_lua_file(&fixture_path("control_params/stop_restart_isrunning.lua"))
        .expect("should succeed");
    assert_eq!(
        values,
        vec![
            Value::Bool(true),
            Value::Float(0.0),
            Value::Bool(false),
            Value::Bool(false),
            Value::Bool(false),
            Value::Bool(false),
            Value::Float(0.0),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
        ]
    );
}

#[test]
fn control_params_stopped_explicit_collect_and_step() {
    let values = run_lua_file(&fixture_path(
        "control_params/stopped_explicit_collect_and_step.lua",
    ))
    .expect("should succeed");
    assert_eq!(
        values,
        vec![
            Value::Bool(false),
            Value::Float(0.0),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(false),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
        ]
    );
}

#[test]
fn control_params_setpause_setstepmul_roundtrip() {
    let values = run_lua_file(&fixture_path(
        "control_params/setpause_setstepmul_roundtrip.lua",
    ))
    .expect("should succeed");
    assert_eq!(
        values,
        vec![
            Value::Bool(true),
            Value::Float(200.0),
            Value::Float(150.0),
            Value::Float(300.0),
            Value::Float(0.0),
            Value::Bool(true),
            Value::Float(200.0),
            Value::Float(250.0),
            Value::Float(400.0),
            Value::Float(0.0),
        ]
    );
}

#[test]
fn control_params_count_invariants_and_repeatability() {
    let values = run_lua_file(&fixture_path(
        "control_params/count_invariants_and_repeatability.lua",
    ))
    .expect("should succeed");
    assert_eq!(
        values,
        vec![
            Value::Float(1.0),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
        ]
    );
}

#[test]
fn control_params_alias_shadow_and_pcall_errors() {
    let values = run_lua_file(&fixture_path(
        "control_params/alias_shadow_and_pcall_errors.lua",
    ))
    .expect("should succeed");
    assert_eq!(
        values,
        vec![
            Value::Bytes(b"shadowed".to_vec().into()),
            Value::Bool(true),
            Value::Float(0.0),
            Value::Bool(true),
            Value::Float(0.0),
            Value::Bool(false),
            Value::Bool(true),
            Value::Bool(false),
            Value::Bool(true),
            Value::Bool(false),
            Value::Bool(true),
            Value::Bool(false),
            Value::Bool(true),
        ]
    );
}

#[test]
fn control_params_invalid_option_unprotected_error() {
    let err = run_lua_file(&fixture_path(
        "control_params/invalid_option_unprotected_error.lua",
    ))
    .expect_err("invalid option must error");
    let msg = err.to_string();
    assert!(
        msg.contains("invalid option") && msg.contains("no_such_gc_option"),
        "unexpected error message: {msg}"
    );
}

#[test]
fn control_params_zero_return_after_collect() {
    let values = run_lua_file(&fixture_path(
        "control_params/zero_return_after_collect.lua",
    ))
    .expect("should succeed");
    assert_eq!(values, Vec::<Value>::new());
}

// ---------------------------------------------------------------------------
// Family 2: step_scheduler (5 cases)
// ---------------------------------------------------------------------------

#[test]
fn step_scheduler_step_arg_variants_and_types() {
    let values = run_lua_file(&fixture_path(
        "step_scheduler/step_arg_variants_and_types.lua",
    ))
    .expect("should succeed");
    assert_eq!(
        values,
        vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Float(0.0),
        ]
    );
}

#[test]
fn step_scheduler_bounded_step_cycle_clears_weak() {
    let values = run_lua_file(&fixture_path(
        "step_scheduler/bounded_step_cycle_clears_weak.lua",
    ))
    .expect("should succeed");
    assert_eq!(
        values,
        vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
        ]
    );
}

#[test]
fn step_scheduler_stop_then_step_and_restart() {
    let values = run_lua_file(&fixture_path(
        "step_scheduler/stop_then_step_and_restart.lua",
    ))
    .expect("should succeed");
    assert_eq!(
        values,
        vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
        ]
    );
}

#[test]
fn step_scheduler_mutation_barrier_write_during_steps() {
    let values = run_lua_file(&fixture_path(
        "step_scheduler/mutation_barrier_write_during_steps.lua",
    ))
    .expect("should succeed");
    assert_eq!(
        values,
        vec![Value::Bool(true), Value::Bool(true), Value::Bool(true)]
    );
}

#[test]
fn step_scheduler_step_bad_arg_unprotected_error() {
    let err = run_lua_file(&fixture_path(
        "step_scheduler/step_bad_arg_unprotected_error.lua",
    ))
    .expect_err("bad step arg must error");
    let msg = err.to_string();
    assert!(
        msg.contains("bad argument #2") && msg.contains("number expected"),
        "unexpected error message: {msg}"
    );
}

// ---------------------------------------------------------------------------
// Family 3: weak_graph (7 cases)
// ---------------------------------------------------------------------------

#[test]
fn weak_graph_weak_k_strong_vs_unrooted() {
    let values = run_lua_file(&fixture_path("weak_graph/weak_k_strong_vs_unrooted.lua"))
        .expect("should succeed");
    assert_eq!(
        values,
        vec![
            Value::Float(2.0),
            Value::Bool(true),
            Value::Bool(true),
            Value::Float(101.0),
            Value::Float(202.0),
        ]
    );
}

#[test]
fn weak_graph_weak_v_self_cycle_and_closure_cycle() {
    let values = run_lua_file(&fixture_path(
        "weak_graph/weak_v_self_cycle_and_closure_cycle.lua",
    ))
    .expect("should succeed");
    assert_eq!(
        values,
        vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Float(1.0),
        ]
    );
}

#[test]
fn weak_graph_weak_kv_matrix() {
    let values =
        run_lua_file(&fixture_path("weak_graph/weak_kv_matrix.lua")).expect("should succeed");
    assert_eq!(
        values,
        vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Float(3.0),
        ]
    );
}

#[test]
fn weak_graph_weak_k_value_ref_key_ephemeron_diff() {
    let values = run_lua_file(&fixture_path(
        "weak_graph/weak_k_value_ref_key_ephemeron_diff.lua",
    ))
    .expect("should succeed");
    assert_eq!(
        values,
        vec![Value::Bool(true), Value::Bool(true), Value::Bool(false)]
    );
}

#[test]
fn weak_graph_weak_string_keys_and_values() {
    let values = run_lua_file(&fixture_path("weak_graph/weak_string_keys_and_values.lua"))
        .expect("should succeed");
    assert_eq!(
        values,
        vec![
            Value::Float(1.0),
            Value::Bool(true),
            Value::Float(1.0),
            Value::Bool(true),
            Value::Float(1.0),
            Value::Bool(true),
        ]
    );
}

#[test]
fn weak_graph_mode_mutation_strong_to_weak_and_back() {
    let values = run_lua_file(&fixture_path(
        "weak_graph/mode_mutation_strong_to_weak_and_back.lua",
    ))
    .expect("should succeed");
    assert_eq!(
        values,
        vec![Value::Bool(true), Value::Bool(true), Value::Bool(true)]
    );
}

#[test]
fn weak_graph_mode_raw_bytes_nul_and_ff() {
    let values = run_lua_file(&fixture_path("weak_graph/mode_raw_bytes_nul_and_ff.lua"))
        .expect("should succeed");
    assert_eq!(
        values,
        vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bytes(vec![0, b'v'].into()),
            Value::Bytes(vec![b'k', 0xff, b'v'].into()),
        ]
    );
}

#[test]
fn close_vm_lifecycle_and_second_vm_isolation() {
    let path = fixture_path("control_params/stop_restart_isrunning.lua");
    let compiled = compile_source_file_with_options(
        &path,
        strict_lua_compile_options().expect("strict options"),
    )
    .expect("compile");
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("register");

    let mut vm1 = Vm::new(compiled.program.clone());
    let imports = vm1.program().imports.clone();
    let schemas = vm1.program().host_import_schemas().to_vec();
    let plan = registry
        .prepare_shared_plan_with_schemas(&imports, &schemas)
        .expect("plan");
    registry.bind_vm_with_plan(&mut vm1, &plan).expect("bind1");
    assert_eq!(
        LuaCollection::run_vm(&mut vm1, None).expect("run1"),
        VmStatus::Halted
    );
    let out1 = LuaCollection::product_values(&mut vm1).expect("values1");
    LuaCollection::close_vm(&mut vm1).expect("close_vm1");
    assert_eq!(vm1.execution_scope().resources().len(), 0);
    LuaCollection::close_vm(&mut vm1).expect("close_vm1 again");
    assert_eq!(vm1.execution_scope().resources().len(), 0);

    // Second VM bound to the same compiled Program runs independently after vm1 close.
    let mut vm2 = Vm::new(compiled.program);
    registry.bind_vm_with_plan(&mut vm2, &plan).expect("bind2");
    assert_eq!(
        LuaCollection::run_vm(&mut vm2, None).expect("run2"),
        VmStatus::Halted
    );
    let out2 = LuaCollection::product_values(&mut vm2).expect("values2");
    assert_eq!(out1, out2);
    LuaCollection::close_vm(&mut vm2).expect("close_vm2");
}
