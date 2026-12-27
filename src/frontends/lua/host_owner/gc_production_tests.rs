//! Private included-owner production GC, finalizer, close-lifecycle, and
//! internal Core/LuaHeap measurement tests.
//!
//! Every test runs real `.lua` files through `strict_lua_compile_options`,
//! Core compilation, and the single product `Vm` + `ExecutionScope`-owned `LuaHeap`.

use std::path::{Path, PathBuf};

use vm::{ResourceHandle, Value, Vm, VmStatus, compile_source_file_with_options};

use super::super::heap::{self, HeapLimits, LuaHeap};
use super::call_runtime;
use super::stdlib_runtime::TestUserdataHostAdapter;
use super::value_carrier::Payload;
use super::{Collection, install, register};

fn fixture_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/gc")
        .join(rel)
}

fn build_bound_vm(
    path: &Path,
    collection: Collection,
    limits: Option<HeapLimits>,
    enable_userdata_adapter: bool,
) -> Vm {
    let compiled = compile_source_file_with_options(
        path,
        pd_vm_compat_frontends::strict_lua_compile_options().expect("strict options"),
    )
    .unwrap_or_else(|error| panic!("{} failed to compile: {error}", path.display()));
    let mut registry = super::empty_registry_for_test();
    register(&mut registry).expect("register lua hosts");
    let mut vm = Vm::new(compiled.program);
    let imports = vm.program().imports.clone();
    let schemas = vm.program().host_import_schemas().to_vec();
    let plan = registry
        .prepare_shared_plan_with_schemas(&imports, &schemas)
        .unwrap_or_else(|error| panic!("{} exact bind plan: {error}", path.display()));
    registry
        .bind_vm_with_plan(&mut vm, &plan)
        .unwrap_or_else(|error| panic!("{} exact bind: {error}", path.display()));
    install(&mut vm, collection).expect("install lua runtime");
    if let Some(custom_limits) = limits {
        let mut host = vm.host_context();
        heap::with_heap(&mut host, |h| {
            h.constrain_capture_limits(custom_limits);
            Ok(())
        })
        .expect("install custom heap limits");
    }
    if enable_userdata_adapter {
        vm.host_context()
            .scope_state_or_insert_with(TestUserdataHostAdapter::default)
            .expect("install userdata test adapter");
    }
    vm
}

fn run_adapted_fixture(rel: &str) -> (Vm, Vec<Value>) {
    let path = fixture_path(rel);
    let mut vm = build_bound_vm(&path, Collection::Enabled, None, true);
    let status = Collection::run_vm(&mut vm, None)
        .unwrap_or_else(|error| panic!("{rel} run_vm failed: {error}"));
    assert_eq!(status, VmStatus::Halted, "{rel} must halt");
    let values = Collection::product_values(&mut vm)
        .unwrap_or_else(|error| panic!("{rel} product_values failed: {error}"));
    (vm, values)
}

fn close_markers_handle(vm: &mut Vm) -> std::sync::Arc<std::sync::Mutex<Vec<String>>> {
    vm.host_context()
        .scope_state::<TestUserdataHostAdapter>()
        .map(|adapter| std::sync::Arc::clone(&adapter.close_markers))
        .expect("userdata adapter installed")
}

fn close_markers(vm: &mut Vm) -> Vec<String> {
    vm.host_context()
        .scope_state::<TestUserdataHostAdapter>()
        .map(|adapter| adapter.close_markers.lock().expect("lock").clone())
        .unwrap_or_default()
}

fn created_userdata(vm: &mut Vm) -> Vec<(heap::UserdataRef, i64)> {
    vm.host_context()
        .scope_state::<TestUserdataHostAdapter>()
        .map(|adapter| adapter.created_userdata.clone())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Family 4: finalizer (6 adapted cases — real LuaUserdataResource + same-VM __gc)
// ---------------------------------------------------------------------------

#[test]
fn finalizer_userdata_gc_once_and_second_collect_adapted() {
    let (mut vm, values) = run_adapted_fixture("finalizer/userdata_gc_once_and_second_collect.lua");
    assert_eq!(
        values,
        vec![
            Value::Float(1.0),
            Value::Float(1.0),
            Value::Float(0.0),
            Value::bytes(b"userdata".to_vec()),
        ]
    );
    let created = created_userdata(&mut vm);
    assert_eq!(
        created.len(),
        2,
        "must allocate 2 genuine LuaUserdataResource objects"
    );
    let (live_ud, live_token) = created[0];
    let (dead_ud, dead_token) = created[1];
    assert_ne!(live_token, dead_token);
    // Live userdata is still alive before explicit close; dead userdata was collected.
    let (live_alive, dead_alive) = {
        let mut host = vm.host_context();
        heap::with_heap(&mut host, |h| {
            Ok((h.userdata_alive(live_ud), h.userdata_alive(dead_ud)))
        })
        .expect("inspect heap")
    };
    assert!(live_alive, "live userdata must remain alive at Halt");
    assert!(
        !dead_alive,
        "dead userdata must be collected after second collect"
    );
    Collection::close_vm(&mut vm).expect("explicit close");
}

#[test]
fn finalizer_userdata_resurrection_and_drop_adapted() {
    let (mut vm, values) = run_adapted_fixture("finalizer/userdata_resurrection_and_drop.lua");
    assert_eq!(
        values,
        vec![
            Value::Float(1.0),
            Value::Bool(true),
            Value::Bool(false),
            Value::Float(1.0),
            Value::Bool(true),
        ]
    );
    let created = created_userdata(&mut vm);
    assert_eq!(created.len(), 1);
    let (ud, _) = created[0];
    let still_alive = {
        let mut host = vm.host_context();
        heap::with_heap(&mut host, |h| Ok(h.userdata_alive(ud))).expect("inspect heap")
    };
    assert!(
        !still_alive,
        "resurrected userdata must be collected after final drop"
    );
    Collection::close_vm(&mut vm).expect("explicit close");
}

#[test]
fn finalizer_userdata_gc_error_pcall_and_unprotected_adapted() {
    let (mut vm, values) =
        run_adapted_fixture("finalizer/userdata_gc_error_pcall_and_unprotected.lua");
    assert_eq!(
        values,
        vec![
            Value::Float(1.0),
            Value::Bool(true),
            Value::Float(0.0),
            Value::Float(1.0),
            Value::Float(0.0),
            Value::Bool(true),
        ]
    );
    let records = call_runtime::finalizer_error_records(&mut vm);
    assert_eq!(records.len(), 2, "must record both finalizer errors");
    assert!(
        records[0].reporter_line.starts_with("ERROR in finalizer: ")
            && records[0].reporter_line.contains("gc_pcall_boom"),
        "unexpected reporter_line[0]: {}",
        records[0].reporter_line
    );
    assert!(
        records[1].reporter_line.starts_with("ERROR in finalizer: ")
            && records[1].reporter_line.contains("gc_unprot_boom"),
        "unexpected reporter_line[1]: {}",
        records[1].reporter_line
    );
    Collection::close_vm(&mut vm).expect("explicit close");
}

#[test]
fn finalizer_userdata_gc_reentrant_collect_and_alloc_adapted() {
    let (mut vm, values) =
        run_adapted_fixture("finalizer/userdata_gc_reentrant_collect_and_alloc.lua");
    assert_eq!(
        values,
        vec![
            Value::Float(1.0),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
        ]
    );
    assert!(call_runtime::finalizer_error_records(&mut vm).is_empty());
    Collection::close_vm(&mut vm).expect("explicit close");
}

#[test]
fn finalizer_multiple_userdata_count_and_set_adapted() {
    let (mut vm, values) = run_adapted_fixture("finalizer/multiple_userdata_count_and_set.lua");
    assert_eq!(
        values,
        vec![
            Value::Float(3.0),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
        ]
    );
    assert_eq!(created_userdata(&mut vm).len(), 3);
    Collection::close_vm(&mut vm).expect("explicit close");
}

#[test]
fn finalizer_plain_table_gc_luajit_behavior_adapted() {
    let (mut vm, values) = run_adapted_fixture("finalizer/plain_table_gc_luajit_behavior.lua");
    assert_eq!(
        values,
        vec![Value::Float(0.0), Value::Float(0.0), Value::Float(1.0)]
    );
    Collection::close_vm(&mut vm).expect("explicit close");
}

// ---------------------------------------------------------------------------
// Family 5: close_phase (5 adapted cases — Halt != Close, explicit close_vm)
// ---------------------------------------------------------------------------

#[test]
fn close_phase_normal_exit_runs_live_userdata_gc_adapted() {
    let (mut vm, values) = run_adapted_fixture("close_phase/normal_exit_runs_live_userdata_gc.lua");
    assert_eq!(values, vec![Value::Bool(false), Value::Bool(true)]);
    // Halt MUST NOT have run close finalizers yet!
    assert!(
        close_markers(&mut vm).is_empty(),
        "normal VmStatus::Halted must not run close-phase finalizers"
    );
    let (_, ud_token) = created_userdata(&mut vm)[0];
    let ud_handle = ResourceHandle::from_raw(ud_token as u64).expect("valid handle");
    assert!(
        vm.execution_scope()
            .resources()
            .validate_resource_type_key(ud_handle, &heap::LuaUserdataResource::key())
            .is_ok(),
        "userdata token must remain valid at Halt before close_vm"
    );

    let markers = close_markers_handle(&mut vm);
    let errors = Collection::close_vm_with_error_log(&mut vm).expect("explicit close_vm");
    assert_eq!(
        *markers.lock().expect("lock"),
        vec!["live_userdata_gc".to_string()]
    );
    assert!(errors.is_empty());
    // After close_vm (vm.shutdown), Core tokens are invalidated.
    assert!(
        vm.execution_scope()
            .resources()
            .validate_resource_type_key(ud_handle, &heap::LuaUserdataResource::key())
            .is_err(),
        "close_vm must invalidate Core userdata tokens"
    );
}

#[test]
fn close_phase_error_in_close_finalizer_adapted() {
    let (mut vm, values) = run_adapted_fixture("close_phase/error_in_close_finalizer.lua");
    assert_eq!(values, vec![Value::bytes(b"main_done".to_vec())]);
    assert!(close_markers(&mut vm).is_empty());

    let markers = close_markers_handle(&mut vm);
    let records = Collection::close_vm_with_error_log(&mut vm)
        .expect("close_vm must continue past finalizer error");
    assert_eq!(
        *markers.lock().expect("lock"),
        vec!["before_close_error".to_string()]
    );
    assert_eq!(records.len(), 1);
    assert!(
        records[0].reporter_line.starts_with("ERROR in finalizer: ")
            && records[0].reporter_line.contains("close_phase_boom"),
        "unexpected close error reporter: {}",
        records[0].reporter_line
    );
}

#[test]
fn close_phase_multiple_live_finalizers_on_close_adapted() {
    let (mut vm, values) = run_adapted_fixture("close_phase/multiple_live_finalizers_on_close.lua");
    assert_eq!(values, vec![Value::Float(1.0), Value::Float(2.0)]);
    assert!(close_markers(&mut vm).is_empty());

    let markers = close_markers_handle(&mut vm);
    Collection::close_vm(&mut vm).expect("explicit close_vm");
    // LIFO order matches LuaJIT ('u2', 'u1'), and early already-collected userdata does NOT re-run.
    assert_eq!(
        *markers.lock().expect("lock"),
        vec!["u2".to_string(), "u1".to_string()]
    );
}

#[test]
fn close_phase_explicit_close_runs_gc_adapted() {
    // Equivalent of oracle close_phase.os_exit_close_true_runs_gc without adding os.exit.
    let (mut vm, values) = run_adapted_fixture("close_phase/explicit_close_runs_gc.lua");
    assert_eq!(values, Vec::<Value>::new());
    assert!(close_markers(&mut vm).is_empty());

    let markers = close_markers_handle(&mut vm);
    Collection::close_vm(&mut vm).expect("explicit close_vm");
    assert_eq!(
        *markers.lock().expect("lock"),
        vec!["os_exit_close_true".to_string()]
    );
}

#[test]
fn close_phase_halt_without_close_skips_gc_adapted() {
    // Equivalent of oracle close_phase.os_exit_default_skips_gc: halting/dropping
    // without calling close_vm must NOT execute live userdata __gc.
    let (mut vm, values) = run_adapted_fixture("close_phase/halt_without_close_skips_gc.lua");
    assert_eq!(values, Vec::<Value>::new());
    assert!(
        close_markers(&mut vm).is_empty(),
        "halt without explicit close_vm must not run live userdata __gc"
    );
}

// ---------------------------------------------------------------------------
// Internal Core / LuaHeap Measurements & Edge-Case Invariants
// ---------------------------------------------------------------------------

#[test]
fn internal_measurements_scan_work_and_second_vm_isolation() {
    let path = fixture_path("weak_graph/weak_v_self_cycle_and_closure_cycle.lua");
    let mut vm1 = build_bound_vm(&path, Collection::Enabled, None, false);
    let status1 = Collection::run_vm(&mut vm1, None).expect("vm1 run");
    assert_eq!(status1, VmStatus::Halted);
    let (scan1, live1, collections1) = {
        let host = vm1.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap installed");
        let stats = h.stats();
        (
            h.scan_meter().node_slot_visits,
            stats.live_nodes,
            stats.collections,
        )
    };
    assert!(
        scan1 > 0,
        "real GC collection must record non-zero node_slot_visits"
    );
    assert!(live1 > 0, "live globals/anchor must remain");
    assert!(collections1 >= 2, "must record real collections");
    Collection::close_vm(&mut vm1).expect("close vm1");

    // Second VM has completely independent LuaHeap and ExecutionScope.
    let mut vm2 = build_bound_vm(&path, Collection::Enabled, None, false);
    let status2 = Collection::run_vm(&mut vm2, None).expect("vm2 run");
    assert_eq!(status2, VmStatus::Halted);
    let values2 = Collection::product_values(&mut vm2).expect("vm2 values");
    assert_eq!(
        values2,
        vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Float(1.0),
        ]
    );
    Collection::close_vm(&mut vm2).expect("close vm2");
}

#[test]
fn internal_hard_limit_enforced_under_stop_and_disabled() {
    // Under collectgarbage("stop"), allocating past hard node capacity must fail
    // rather than growing unboundedly.
    let path = fixture_path("control_params/count_invariants_and_repeatability.lua");
    let tight = HeapLimits {
        nodes: 48,
        edges: 256,
        roots: 64,
        ..HeapLimits::production()
    };
    let mut vm = build_bound_vm(&path, Collection::Enabled, Some(tight), false);
    let err = Collection::run_vm(&mut vm, None)
        .expect_err("tight node limit must reject unbounded allocation");
    assert!(
        err.to_string().contains("capacity") || err.to_string().contains("limit"),
        "expected capacity/limit error, got: {err}"
    );

    // Collection::Disabled keeps collectgarbage("collect") a no-op and still enforces limits.
    let mut vm_disabled = build_bound_vm(&path, Collection::Disabled, Some(tight), false);
    let err_disabled = Collection::run_vm(&mut vm_disabled, None)
        .expect_err("Collection::Disabled must also enforce hard limits");
    assert!(
        err_disabled.to_string().contains("capacity") || err_disabled.to_string().contains("limit"),
        "expected capacity/limit error under Disabled, got: {err_disabled}"
    );
}

#[test]
fn internal_finalizer_error_preserves_nul_payload_separately_from_reporter() {
    let dir = std::env::var_os("TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("lua-gc-nul-err-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let path = dir.join("nul_finalizer_error.lua");
    std::fs::write(
        &path,
        r#"
do
  local u = __host_new_userdata(true)
  getmetatable(u).__gc = function()
    error("before\0after_nul")
  end
end
local ok, res = pcall(collectgarbage, "collect")
return ok, res
"#,
    )
    .expect("write nul_finalizer_error.lua");
    let mut vm = build_bound_vm(&path, Collection::Enabled, None, true);
    let status = Collection::run_vm(&mut vm, None).expect("run_vm");
    assert_eq!(status, VmStatus::Halted);
    let values = Collection::product_values(&mut vm).expect("values");
    assert_eq!(values, vec![Value::Bool(true), Value::Float(0.0)]);
    let records = call_runtime::finalizer_error_records(&mut vm);
    assert_eq!(records.len(), 1);
    assert!(
        matches!(&records[0].payload, Payload::Bytes(b) if b.as_slice() == b"before\0after_nul"),
        "original finalizer error payload must preserve embedded NUL bytes, got: {:?}",
        records[0].payload
    );
    assert_eq!(
        records[0].reporter_line, "ERROR in finalizer: before",
        "stderr reporter line must truncate at first NUL byte"
    );
    Collection::close_vm(&mut vm).expect("close_vm");
}

// ---------------------------------------------------------------------------
// CHJ-11 Review-Address Invariant Tests (P1, P2, P3, P4, Adapter Rollback)
// ---------------------------------------------------------------------------

fn write_scratch_lua(name: &str, source: &str) -> PathBuf {
    let dir = std::env::var_os("TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("lua-gc-review-addr-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    let path = dir.join(name);
    std::fs::write(&path, source).expect("write scratch lua");
    path
}

fn scan_total(h: &LuaHeap) -> u64 {
    let m = h.scan_meter();
    m.node_slot_visits
        + m.outgoing_edge_checks
        + m.owner_head_checks
        + m.sweep_edge_checks
        + m.root_slot_visits
        + m.token_closes
}

fn settle_construction_cycle_and_drop_keeper(vm: &mut Vm, g: heap::TableRef) {
    // Finish any construction-time active cycle while `_G.__setup_keeper` still
    // holds strong references to every weak target.
    for _ in 0..4000 {
        let active = {
            let host = vm.host_context();
            let h = host.scope_state::<LuaHeap>().expect("heap");
            h.has_saved_mark_for_test() || h.has_close_publish() || h.has_sweep_tail()
        };
        if !active {
            break;
        }
        let mut host = vm.host_context();
        let _ = heap::scheduler_step_production(&mut host, 0).expect("settle setup cycle");
    }
    {
        let mut host = vm.host_context();
        heap::with_heap(&mut host, |h| {
            assert!(
                !h.has_saved_mark_for_test() && !h.has_close_publish() && !h.has_sweep_tail(),
                "setup cycle must reach quiescent state before dropping keeper"
            );
            h.scheduler_stop();
            h.clear_guest(g, &heap::GuestKey::Bytes(b"__setup_keeper".to_vec()))
        })
        .expect("pause scheduler and clear setup keeper");
    }
    {
        let host = vm.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap");
        assert!(
            !h.has_saved_mark_for_test() && !h.has_close_publish() && !h.has_sweep_tail(),
            "tested cycle must start from fresh quiescent state"
        );
    }
}

#[test]
fn p1_step_and_safepoint_respect_per_call_budget_on_large_graph() {
    let path = write_scratch_lua(
        "p1_large_graph.lua",
        r#"
local weak = setmetatable({}, { __mode = "v" })
local keep = {}
local setup_keeper = {}
for i = 1, 90 do
  local t = { id = i }
  weak[i] = t
  setup_keeper[i] = t
  if i <= 10 then
    keep[i] = t
  end
end
_G.weak = weak
_G.keep = keep
_G.__setup_keeper = setup_keeper
collectgarbage("setstepmul", 2)
return _G
"#,
    );
    let mut vm = build_bound_vm(&path, Collection::Enabled, None, false);
    let status = Collection::run_vm(&mut vm, None).expect("run_vm");
    assert_eq!(status, VmStatus::Halted);

    let g = {
        let top = vm.stack()[0].clone();
        match call_runtime::expand_root(&mut vm, &top)
            .expect("expand_root")
            .expect("completion")[0]
        {
            Payload::Table { table, .. } => table,
            ref other => panic!("expected _G table, got {other:?}"),
        }
    };
    settle_construction_cycle_and_drop_keeper(&mut vm, g);
    {
        let host = vm.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap");
        let weak_tbl = match h
            .read_guest(g, &heap::GuestKey::Bytes(b"weak".to_vec()))
            .unwrap()
        {
            heap::StoredField::Table(t) => t,
            other => panic!("expected weak table, got {other:?}"),
        };
        for idx in [1.0_f64, 50.0_f64, 90.0_f64] {
            match h
                .read_guest(weak_tbl, &heap::GuestKey::Number(idx))
                .unwrap()
            {
                heap::StoredField::Table(t) => {
                    assert!(h.alive(t), "weak[{idx}] must be live before tested cycle")
                }
                other => panic!("expected live weak[{idx}] before tested cycle, got {other:?}"),
            }
        }
    }

    // Advance step(0) with small lim = 10 * 2 = 20 until mark is drained, then verify
    // close/publish/tail work is strictly bounded per call and completes over multiple calls.
    let (close_bound, lim) = {
        let host = vm.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap");
        (h.scheduler_close_bound(), h.scheduler_state().lim())
    };
    assert!(
        close_bound > lim * 10,
        "test requires close_bound ({close_bound}) >> lim ({lim})"
    );

    let mut steps = 0usize;
    let mut completed = false;
    let mut max_delta = 0u64;
    let mut saw_close_publish_pause = false;
    let mut mutator_wrote_mid_close = false;
    while steps < 2000 && !completed {
        let before = {
            let host = vm.host_context();
            scan_total(host.scope_state::<LuaHeap>().expect("heap"))
        };
        completed = {
            let mut host = vm.host_context();
            heap::scheduler_step_production(&mut host, 0).expect("step(0)")
        };
        let (after, in_close_publish) = {
            let host = vm.host_context();
            let h = host.scope_state::<LuaHeap>().expect("heap");
            (scan_total(h), h.has_close_publish())
        };
        let delta = after.saturating_sub(before);
        if delta > max_delta {
            max_delta = delta;
        }
        if in_close_publish && !completed {
            saw_close_publish_pause = true;
            if !mutator_wrote_mid_close {
                // Exercise late allocation + barrier/write while ClosePublish is paused.
                let mut host = vm.host_context();
                let (late_tbl, _) = heap::publish_table_production(&mut host)
                    .expect("late table alloc during ClosePublish");
                heap::with_heap(&mut host, |h| {
                    h.write_guest_scalar(
                        late_tbl,
                        &heap::GuestKey::Bytes(b"mid".to_vec()),
                        Value::Int(7),
                    )
                })
                .expect("late write during ClosePublish");
                mutator_wrote_mid_close = true;
            }
        }
        // Each bounded step(0) slice must stay strictly bounded by O(lim), never draining
        // the full close_bound in one call.
        assert!(
            delta <= lim * 4,
            "step(0) #{steps} bypassed per-call budget: delta={delta}, lim={lim}, close_bound={close_bound}"
        );
        steps += 1;
    }
    assert!(
        completed,
        "bounded steps must eventually complete the cycle"
    );
    assert!(
        saw_close_publish_pause,
        "must pause in bounded ClosePublish when close_bound > lim"
    );
    assert!(
        mutator_wrote_mid_close,
        "must exercise mutator write while ClosePublish paused"
    );
    assert!(max_delta > 0, "must perform real metered scan work");
    Collection::close_vm(&mut vm).expect("close_vm");
}

#[test]
fn p2_close_vm_refuses_non_quiescent_states_without_mutation() {
    let path = write_scratch_lua(
        "p2_fuel_suspend.lua",
        r#"
_G.u = __host_new_userdata(true)
getmetatable(_G.u).__gc = function()
  __host_record_close("ran_gc")
end
local sum = 0
for i = 1, 2000 do
  sum = sum + i
end
return sum
"#,
    );
    let mut vm = build_bound_vm(&path, Collection::Enabled, None, true);
    // Run with small fuel so the VM suspends (Yielded) AFTER creating userdata, with active frames.
    vm.set_fuel(20);
    let mut suspended = false;
    for _ in 0..500 {
        let st = Collection::run_vm(&mut vm, None).expect("fuel step");
        if st == VmStatus::Yielded && !created_userdata(&mut vm).is_empty() {
            suspended = true;
            break;
        }
        if st == VmStatus::Halted {
            break;
        }
        vm.set_fuel(20);
    }
    assert!(
        suspended,
        "must suspend with userdata created and active frames"
    );
    assert!(!vm.execution_frames().is_empty(), "must have active frames");
    let (_, ud_token) = created_userdata(&mut vm)[0];
    let ud_handle = ResourceHandle::from_raw(ud_token as u64).expect("valid handle");

    // close_vm MUST refuse while active frames exist, without running/settling or shutting down.
    let refused = Collection::close_vm(&mut vm);
    assert!(
        refused.is_err(),
        "close_vm must refuse non-quiescent fuel-suspended VM, got: {refused:?}"
    );
    assert!(close_markers(&mut vm).is_empty(), "must not run callbacks");
    assert!(
        vm.execution_scope()
            .resources()
            .validate_resource_type_key(ud_handle, &heap::LuaUserdataResource::key())
            .is_ok(),
        "refused close_vm must not shut down VM or invalidate tokens"
    );

    // Refill fuel, halt cleanly, and now close_vm MUST succeed and run __gc exactly once.
    vm.set_fuel(1_000_000);
    let status = Collection::run_vm(&mut vm, None).expect("finish run");
    assert_eq!(status, VmStatus::Halted);
    let markers = close_markers_handle(&mut vm);
    Collection::close_vm(&mut vm).expect("quiescent close_vm must succeed");
    assert_eq!(*markers.lock().expect("lock"), vec!["ran_gc".to_string()]);
}

#[test]
fn p3_finalizer_setup_failure_preserves_pending_and_retries_once() {
    let path = write_scratch_lua(
        "p3_close_setup_retry.lua",
        r#"
_G.u = __host_new_userdata(true)
getmetatable(_G.u).__gc = function()
  __host_record_close("u_ran")
end
return true
"#,
    );
    let mut vm = build_bound_vm(&path, Collection::Enabled, None, true);
    let status = Collection::run_vm(&mut vm, None).expect("run_vm");
    assert_eq!(status, VmStatus::Halted);

    // Constrain edge limit to current occupied edges so build_finalizer_pack's retain_hold
    // genuinely fails with EdgeCapacity!
    let saved_limits = {
        let mut host = vm.host_context();
        heap::with_heap(&mut host, |h| {
            let cur_edges = h.stats().live_edges;
            let tight = HeapLimits {
                edges: cur_edges,
                ..HeapLimits::production()
            };
            h.constrain_capture_limits(tight);
            Ok(HeapLimits::production())
        })
        .expect("constrain edges")
    };

    let markers = close_markers_handle(&mut vm);
    let first = Collection::close_vm(&mut vm);
    assert!(
        first.is_err(),
        "close_vm must fail when edge capacity blocks retain_hold"
    );
    assert!(
        markers.lock().expect("lock").is_empty(),
        "callback must not have run"
    );

    // Restore edge capacity and retry close_vm: the userdata must NOT have been settled!
    {
        let mut host = vm.host_context();
        heap::with_heap(&mut host, |h| {
            h.constrain_capture_limits(saved_limits);
            Ok(())
        })
        .expect("restore limits");
    }
    Collection::close_vm(&mut vm).expect("retry close_vm must succeed");
    assert_eq!(
        *markers.lock().expect("lock"),
        vec!["u_ran".to_string()],
        "userdata must run exactly once on retry after setup failure"
    );
}

#[test]
fn p4_finalizer_error_object_survives_gc_and_log_is_bounded() {
    let path = write_scratch_lua(
        "p4_object_err_and_bound.lua",
        r#"
do
  local u = __host_new_userdata(true)
  getmetatable(u).__gc = function()
    error({ tag = 42 })
  end
end
collectgarbage("collect")
-- Second full collection must NOT collect the table retained by the error log.
collectgarbage("collect")
return true
"#,
    );
    let mut vm = build_bound_vm(&path, Collection::Enabled, None, true);
    let status = Collection::run_vm(&mut vm, None).expect("run_vm");
    assert_eq!(status, VmStatus::Halted);

    let records = call_runtime::finalizer_error_records(&mut vm);
    assert_eq!(records.len(), 1);
    match &records[0].payload {
        Payload::Table { table, token } => {
            let alive = {
                let mut host = vm.host_context();
                heap::with_heap(&mut host, |h| Ok(h.alive(*table))).expect("check alive")
            };
            assert!(
                alive,
                "table error payload retained in finalizer error log must survive subsequent GC"
            );
            let handle = ResourceHandle::from_raw(*token as u64).expect("valid handle");
            assert!(
                vm.execution_scope()
                    .resources()
                    .validate_resource_type_key(handle, &heap::LuaTableResource::key())
                    .is_ok(),
                "retained error table token must remain valid"
            );
        }
        other => panic!("expected Payload::Table, got: {other:?}"),
    }
    Collection::close_vm(&mut vm).expect("close_vm");

    // Repeated finalizer errors must be bounded (never grow unboundedly).
    let path_many = write_scratch_lua(
        "p4_many_errors.lua",
        r#"
for i = 1, 45 do
  do
    local u = __host_new_userdata(true)
    getmetatable(u).__gc = function()
      error("err_" .. tostring(i))
    end
  end
  collectgarbage("collect")
end
return true
"#,
    );
    let mut vm2 = build_bound_vm(&path_many, Collection::Enabled, None, true);
    assert_eq!(
        Collection::run_vm(&mut vm2, None).expect("run_vm2"),
        VmStatus::Halted
    );
    let records2 = call_runtime::finalizer_error_records(&mut vm2);
    assert!(
        records2.len() <= 32,
        "finalizer error log must be bounded, got {} records",
        records2.len()
    );
    Collection::close_vm(&mut vm2).expect("close_vm2");
}

#[test]
fn e_test_new_userdata_rollback_on_tight_node_limit() {
    let path = write_scratch_lua(
        "e_ud_rollback.lua",
        r#"
local u = __host_new_userdata(true)
return u ~= nil
"#,
    );
    let path_base = write_scratch_lua("e_ud_base.lua", "return true");
    let mut base_vm = build_bound_vm(&path_base, Collection::Enabled, None, true);
    assert_eq!(
        Collection::run_vm(&mut base_vm, None).expect("base"),
        VmStatus::Halted
    );
    let base_nodes = {
        let host = base_vm.host_context();
        host.scope_state::<LuaHeap>()
            .expect("heap")
            .stats()
            .live_nodes
    };
    // Find the exact tight node cap where __host_new_userdata(true) allocates the userdata
    // (1 slot) and then fails on metatable allocation (2nd slot). Verify transactional rollback
    // leaves zero leaked userdata/holds/tokens and frees the exact 1 slot for immediate reuse.
    let mut hit_boundary = false;
    for cap in base_nodes..=(base_nodes + 12) {
        let tight = HeapLimits {
            nodes: cap,
            ..HeapLimits::production()
        };
        let mut vm = build_bound_vm(&path, Collection::Enabled, Some(tight), true);
        match Collection::run_vm(&mut vm, None) {
            Err(vm::VmError::HostError(msg)) if msg.contains("capacity") => {
                let live_after = {
                    let host = vm.host_context();
                    host.scope_state::<LuaHeap>()
                        .expect("heap")
                        .stats()
                        .live_nodes
                };
                // If live_after + 1 == cap, we hit the exact 1-slot-left boundary where
                // userdata succeeded and meta failed; rollback must have freed the userdata slot.
                if live_after + 1 == cap {
                    hit_boundary = true;
                    assert!(
                        created_userdata(&mut vm).is_empty(),
                        "failed __host_new_userdata(true) must not record userdata"
                    );
                    // Prove the rolled-back slot is genuinely free and reusable.
                    let mut host = vm.host_context();
                    let (ud, _) = heap::publish_userdata_production(&mut host)
                        .expect("rolled-back slot must be immediately reusable");
                    assert!(
                        host.scope_state::<LuaHeap>()
                            .expect("heap")
                            .bound_userdata_token(ud)
                            .is_ok()
                    );
                    break;
                }
            }
            Ok(VmStatus::Halted) => {
                // Reached cap big enough for both userdata and meta.
                break;
            }
            Err(other) => panic!("unexpected error at cap={cap}: {other:?}"),
            Ok(other) => panic!("unexpected status at cap={cap}: {other:?}"),
        }
    }
    assert!(
        hit_boundary,
        "must reach exact 1-slot-left boundary for __host_new_userdata(true)"
    );
}

fn collect_next_keys(h: &LuaHeap, tbl: heap::TableRef) -> Vec<String> {
    let mut keys = Vec::new();
    let mut cursor: Option<heap::GuestKey> = None;
    while let Some((k, _)) = h
        .next_guest_field(tbl, cursor.as_ref())
        .expect("next_guest_field")
    {
        let label = match &k {
            heap::GuestKey::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
            heap::GuestKey::Number(n) => format!("{n}"),
            heap::GuestKey::Bool(b) => format!("{b}"),
            heap::GuestKey::Object(t) => format!("table:{}:{}", t.slot(), t.generation()),
            heap::GuestKey::Closure(c) => format!("closure:{}:{}", c.slot(), c.generation()),
            heap::GuestKey::Userdata(u) => format!("ud:{}:{}", u.slot(), u.generation()),
        };
        keys.push(label);
        cursor = Some(k);
    }
    keys
}

#[test]
fn conv_p1_paused_close_publish_mode_and_metatable_mutation_keeps_dead_entries_absent() {
    let path = write_scratch_lua(
        "conv_p1_close_publish_mut.lua",
        r#"
local mt_v1 = { __mode = "v" }
local mt_shared = { __mode = "v" }
local strong_mt = {}
local strong_ctrl = { tag = 99 }

local w_replace = setmetatable({}, mt_v1)
local w_shared = setmetatable({}, mt_shared)

-- Populate weak-v tables with table, closure, userdata (no __gc), and strong control.
local dead_tbl = { id = 1 }
local dead_fn = function() return 1 end
local dead_ud = __host_new_userdata(false)
w_replace.tbl = dead_tbl
w_replace.fn = dead_fn
w_replace.ud = dead_ud
w_replace.ctrl = strong_ctrl

local dead_tbl2 = { id = 2 }
local dead_fn2 = function() return 2 end
local dead_ud2 = __host_new_userdata(false)
w_shared.tbl = dead_tbl2
w_shared.fn = dead_fn2
w_shared.ud = dead_ud2
w_shared.ctrl = strong_ctrl

-- Pad heap so close_bound >> lim and step(0) pauses inside ClosePublish.
local pad = setmetatable({}, { __mode = "v" })
for i = 1, 90 do
  pad[i] = { pad_id = i }
end

_G.w_replace = w_replace
_G.w_shared = w_shared
_G.mt_shared = mt_shared
_G.strong_mt = strong_mt
_G.strong_ctrl = strong_ctrl
_G.pad = pad
collectgarbage("setstepmul", 2)
return _G
"#,
    );
    let mut vm = build_bound_vm(&path, Collection::Enabled, None, true);
    assert_eq!(
        Collection::run_vm(&mut vm, None).expect("run_vm"),
        VmStatus::Halted
    );

    let g = {
        let top = vm.stack()[0].clone();
        match call_runtime::expand_root(&mut vm, &top)
            .expect("expand_root")
            .expect("completion")[0]
        {
            Payload::Table { table, .. } => table,
            ref other => panic!("expected _G table, got {other:?}"),
        }
    };
    let (w_replace, w_shared, mt_shared, strong_mt, strong_ctrl, ctrl_token) = {
        let host = vm.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap");
        let get_tbl = |name: &str| match h
            .read_guest(g, &heap::GuestKey::Bytes(name.as_bytes().to_vec()))
            .expect("read global")
        {
            heap::StoredField::Table(t) => t,
            other => panic!("expected table for {name}, got {other:?}"),
        };
        let w_replace = get_tbl("w_replace");
        let w_shared = get_tbl("w_shared");
        let mt_shared = get_tbl("mt_shared");
        let strong_mt = get_tbl("strong_mt");
        let strong_ctrl = get_tbl("strong_ctrl");
        let ctrl_token = h.bound_token(strong_ctrl).expect("ctrl token");
        (
            w_replace,
            w_shared,
            mt_shared,
            strong_mt,
            strong_ctrl,
            ctrl_token,
        )
    };

    // Record dead table/userdata tokens before collection starts.
    let (dead_tbl, dead_tbl_tok, dead_ud, dead_ud_tok, dead_tbl2, dead_ud2) = {
        let host = vm.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap");
        let dt1 = match h
            .read_guest(w_replace, &heap::GuestKey::Bytes(b"tbl".to_vec()))
            .unwrap()
        {
            heap::StoredField::Table(t) => t,
            other => panic!("expected dead_tbl, got {other:?}"),
        };
        let dt1_tok = h.bound_token(dt1).expect("dead_tbl token");
        let du1 = match h
            .read_guest(w_replace, &heap::GuestKey::Bytes(b"ud".to_vec()))
            .unwrap()
        {
            heap::StoredField::Userdata(u) => u,
            other => panic!("expected dead_ud, got {other:?}"),
        };
        let du1_tok = h.bound_userdata_token(du1).expect("dead_ud token");
        let dt2 = match h
            .read_guest(w_shared, &heap::GuestKey::Bytes(b"tbl".to_vec()))
            .unwrap()
        {
            heap::StoredField::Table(t) => t,
            other => panic!("expected dead_tbl2, got {other:?}"),
        };
        let du2 = match h
            .read_guest(w_shared, &heap::GuestKey::Bytes(b"ud".to_vec()))
            .unwrap()
        {
            heap::StoredField::Userdata(u) => u,
            other => panic!("expected dead_ud2, got {other:?}"),
        };
        (dt1, dt1_tok, du1, du1_tok, dt2, du2)
    };

    // Step until ClosePublish is paused.
    let mut paused_in_close = false;
    for _ in 0..2000 {
        let done = {
            let mut host = vm.host_context();
            heap::scheduler_step_production(&mut host, 0).expect("step(0)")
        };
        let in_cp = vm
            .host_context()
            .scope_state::<LuaHeap>()
            .expect("heap")
            .has_close_publish();
        if in_cp && !done {
            paused_in_close = true;
            break;
        }
    }
    assert!(paused_in_close, "must pause inside ClosePublish");

    // 1. Immediately BEFORE mutation: dead weak entries are already logically absent.
    {
        let host = vm.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap");
        for k in ["tbl", "fn", "ud"] {
            assert!(
                h.read_guest(w_replace, &heap::GuestKey::Bytes(k.as_bytes().to_vec()))
                    .unwrap()
                    .is_absent(),
                "pre-mutation w_replace.{k} must be absent"
            );
            assert!(
                h.read_guest(w_shared, &heap::GuestKey::Bytes(k.as_bytes().to_vec()))
                    .unwrap()
                    .is_absent(),
                "pre-mutation w_shared.{k} must be absent"
            );
        }
        assert_eq!(collect_next_keys(h, w_replace), vec!["ctrl".to_string()]);
        assert_eq!(collect_next_keys(h, w_shared), vec!["ctrl".to_string()]);
    }

    // 2. Mutate BOTH paths while paused in ClosePublish:
    //    (a) replace weak table's metatable with strong_mt
    //    (b) overwrite shared metatable's __mode from "v" to ""
    //    (c) strong-edge write, root add/remove, and condemned-handle atomic refusal controls
    let (late_link_tbl, late_link_tok) = {
        let mut host = vm.host_context();
        let (late_tbl, late_tok) = heap::publish_table_production(&mut host).expect("late_tbl");
        heap::with_heap(&mut host, |h| {
            h.set_metatable_production(w_replace, Some(strong_mt))?;
            h.write_guest_scalar(
                mt_shared,
                &heap::GuestKey::Bytes(b"__mode".to_vec()),
                Value::String(String::new().into()),
            )?;
            // Legal strong-edge write while ClosePublish paused.
            h.write_guest_table(
                strong_ctrl,
                &heap::GuestKey::Bytes(b"link".to_vec()),
                late_tbl,
            )?;
            // Condemned handle mutations must be atomically refused with SweepPending.
            assert_eq!(
                h.write_guest_table(
                    strong_ctrl,
                    &heap::GuestKey::Bytes(b"bad".to_vec()),
                    dead_tbl,
                ),
                Err(heap::HeapError::SweepPending)
            );
            assert_eq!(
                h.set_metatable_production(strong_ctrl, Some(dead_tbl)),
                Err(heap::HeapError::SweepPending)
            );
            assert!(
                h.read_guest(strong_ctrl, &heap::GuestKey::Bytes(b"bad".to_vec()))
                    .unwrap()
                    .is_absent()
            );
            Ok(())
        })
        .expect("valid Lua setmetatable and rawset(__mode) must succeed while ClosePublish paused");
        drop(host);
        // Legal root add/remove control while ClosePublish paused.
        super::table_runtime::retain_direct(&mut vm, strong_ctrl).expect("retain strong_ctrl");
        super::table_runtime::release(&mut vm, strong_ctrl).expect("release strong_ctrl");
        (late_tbl, late_tok)
    };

    // 3. Immediately AFTER mutation (still paused): dead entries MUST STAY absent!
    {
        let host = vm.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap");
        for k in ["tbl", "fn", "ud"] {
            let r1 = h
                .read_guest(w_replace, &heap::GuestKey::Bytes(k.as_bytes().to_vec()))
                .unwrap();
            assert!(
                r1.is_absent(),
                "post-mutation w_replace.{k} must stay absent (no dead resurrection), got {r1:?}"
            );
            let r2 = h
                .read_guest(w_shared, &heap::GuestKey::Bytes(k.as_bytes().to_vec()))
                .unwrap();
            assert!(
                r2.is_absent(),
                "post-mutation w_shared.{k} must stay absent, got {r2:?}"
            );
        }
        assert_eq!(collect_next_keys(h, w_replace), vec!["ctrl".to_string()]);
        assert_eq!(collect_next_keys(h, w_shared), vec!["ctrl".to_string()]);
        assert_eq!(
            h.read_guest(w_replace, &heap::GuestKey::Bytes(b"ctrl".to_vec()))
                .unwrap(),
            heap::StoredField::Table(strong_ctrl)
        );
    }

    // 4. Continue collection to completion.
    let mut completed = false;
    for _ in 0..4000 {
        let mut host = vm.host_context();
        if heap::scheduler_step_production(&mut host, 0).expect("continue step") {
            completed = true;
            break;
        }
    }
    assert!(
        completed,
        "cycle must complete after ClosePublish mode mutations"
    );

    // 5. After completion: dead targets collected & tokens retired; strong_ctrl intact.
    {
        let host = vm.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap");
        assert!(!h.alive(dead_tbl), "dead_tbl must be collected");
        assert!(!h.userdata_alive(dead_ud), "dead_ud must be collected");
        assert!(!h.alive(dead_tbl2), "dead_tbl2 must be collected");
        assert!(!h.userdata_alive(dead_ud2), "dead_ud2 must be collected");
        assert!(h.alive(strong_ctrl), "strong_ctrl must stay alive");
        assert_eq!(h.bound_token(strong_ctrl).expect("ctrl token"), ctrl_token);
        assert_eq!(collect_next_keys(h, w_replace), vec!["ctrl".to_string()]);
        assert_eq!(collect_next_keys(h, w_shared), vec!["ctrl".to_string()]);
    }
    assert!(
        vm.execution_scope()
            .resources()
            .validate_resource_type_key(
                ResourceHandle::from_raw(dead_tbl_tok).unwrap(),
                &heap::LuaTableResource::key()
            )
            .is_err(),
        "dead_tbl token must be retired"
    );
    assert!(
        vm.execution_scope()
            .resources()
            .validate_resource_type_key(
                ResourceHandle::from_raw(dead_ud_tok).unwrap(),
                &heap::LuaUserdataResource::key()
            )
            .is_err(),
        "dead_ud token must be retired"
    );
    assert!(
        vm.execution_scope()
            .resources()
            .validate_resource_type_key(
                ResourceHandle::from_raw(ctrl_token).unwrap(),
                &heap::LuaTableResource::key()
            )
            .is_ok(),
        "strong_ctrl token must stay valid"
    );
    assert!(
        vm.execution_scope()
            .resources()
            .validate_resource_type_key(
                ResourceHandle::from_raw(late_link_tok as u64).unwrap(),
                &heap::LuaTableResource::key()
            )
            .is_ok(),
        "strong-edge target written while ClosePublish paused must stay valid"
    );
    // 6. Next cycle: both w_replace and w_shared are now strong tables.
    let (next_strong1, next_strong2) = {
        let mut host = vm.host_context();
        let (t1, _) = heap::publish_table_production(&mut host).expect("next_strong1");
        let (t2, _) = heap::publish_table_production(&mut host).expect("next_strong2");
        heap::with_heap(&mut host, |h| {
            assert!(h.alive(late_link_tbl));
            h.write_guest_table(w_replace, &heap::GuestKey::Bytes(b"kept1".to_vec()), t1)?;
            h.write_guest_table(w_shared, &heap::GuestKey::Bytes(b"kept2".to_vec()), t2)
        })
        .expect("write next-cycle strong entries");
        heap::scheduler_collect_production(&mut host).expect("next-cycle full collect");
        (t1, t2)
    };
    {
        let host = vm.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap");
        assert!(
            h.alive(next_strong1),
            "w_replace must act strong on next cycle"
        );
        assert!(
            h.alive(next_strong2),
            "w_shared must act strong on next cycle"
        );
    }
    Collection::close_vm(&mut vm).expect("close_vm");
}

#[test]
fn conv_p1_userdata_metatable_setter_shades_metatable_during_ordinary_mark() {
    let path = write_scratch_lua(
        "conv_p1_ud_mt_barrier.lua",
        r#"
local u = __host_new_userdata(false)
local mt_late = { tag = 77 }
local pad = {}
for i = 1, 60 do
  pad[i] = { x = i }
end
_G.u = u
_G.mt_late = mt_late
_G.pad = pad
collectgarbage("setstepmul", 1)
return _G
"#,
    );
    let mut vm = build_bound_vm(&path, Collection::Enabled, None, true);
    assert_eq!(
        Collection::run_vm(&mut vm, None).expect("run_vm"),
        VmStatus::Halted
    );

    let g = {
        let top = vm.stack()[0].clone();
        match call_runtime::expand_root(&mut vm, &top)
            .expect("expand_root")
            .expect("completion")[0]
        {
            Payload::Table { table, .. } => table,
            ref other => panic!("expected _G table, got {other:?}"),
        }
    };
    let (g, u, mt_late, mt_tok) = {
        let host = vm.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap");
        let u = match h
            .read_guest(g, &heap::GuestKey::Bytes(b"u".to_vec()))
            .unwrap()
        {
            heap::StoredField::Userdata(u) => u,
            other => panic!("expected userdata, got {other:?}"),
        };
        let mt_late = match h
            .read_guest(g, &heap::GuestKey::Bytes(b"mt_late".to_vec()))
            .unwrap()
        {
            heap::StoredField::Table(t) => t,
            other => panic!("expected mt_late, got {other:?}"),
        };
        let mt_tok = h.bound_token(mt_late).expect("mt_late token");
        (g, u, mt_late, mt_tok)
    };

    // Release _G.mt_late before starting mark, keep mt_late only via a fresh table we allocate?
    // Wait: to test linking mt_late AFTER u is scanned while mt_late is still unmarked,
    // we put mt_late in a weak-v table? No: just hold mt_late in a late-discovered chain,
    // or hold mt_late via a global field we clear right after u is marked and before mt_late is marked!
    // Even simpler: clear _G.mt_late AFTER advancing mark until u is marked, while mt_late is unmarked
    // (by placing mt_late behind a deep chain of tables so u is marked first!).
    let mut host = vm.host_context();
    let (chain_head, mt_fresh, mt_fresh_tok) = {
        let (mt_fresh, tok) = heap::publish_table_production(&mut host).expect("mt_fresh");
        let mut cur = mt_fresh;
        for _ in 0..40 {
            let (prev, _) = heap::publish_table_production(&mut host).expect("chain");
            heap::with_heap(&mut host, |h| {
                h.write_guest_table(prev, &heap::GuestKey::Bytes(b"next".to_vec()), cur)
            })
            .expect("link");
            cur = prev;
        }
        heap::with_heap(&mut host, |h| {
            h.write_guest_table(g, &heap::GuestKey::Bytes(b"chain".to_vec()), cur)
        })
        .expect("root chain");
        (cur, mt_fresh, tok)
    };
    drop(host);
    let _ = (mt_late, mt_tok, chain_head);

    // Advance ordinary mark until u is marked AND scanned (black) while mt_fresh is still unmarked.
    let mut linked = false;
    let mut saw_u_marked_steps = 0u32;
    for _ in 0..500 {
        let mut host = vm.host_context();
        let done = heap::scheduler_step_production(&mut host, 0).expect("step");
        let (in_mark, in_cp, u_marked, mt_marked) = {
            let h = host.scope_state::<LuaHeap>().expect("heap");
            (
                h.has_saved_mark_for_test(),
                h.has_close_publish(),
                h.slot_marked_for_test(u.slot()),
                h.slot_marked_for_test(mt_fresh.slot()),
            )
        };
        if in_mark && !in_cp && u_marked && !mt_marked {
            saw_u_marked_steps += 1;
            if saw_u_marked_steps >= 2 {
                heap::with_heap(&mut host, |h| {
                    h.set_userdata_metatable_production(u, Some(mt_fresh))?;
                    h.clear_guest(g, &heap::GuestKey::Bytes(b"chain".to_vec()))
                })
                .expect("link mt_fresh to scanned u and drop chain anchor");
                linked = true;
                break;
            }
        }
        if done {
            break;
        }
    }
    assert!(
        linked,
        "must hit window where u is marked and mt_fresh is unmarked"
    );

    // Complete the GC cycle.
    let mut completed = false;
    for _ in 0..2000 {
        let mut host = vm.host_context();
        if heap::scheduler_step_production(&mut host, 0).expect("finish") {
            completed = true;
            break;
        }
    }
    assert!(completed, "cycle must complete");
    {
        let host = vm.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap");
        assert!(
            h.alive(mt_fresh),
            "mt_fresh linked to already-marked userdata u must survive GC via shading barrier"
        );
    }
    assert!(
        vm.execution_scope()
            .resources()
            .validate_resource_type_key(
                ResourceHandle::from_raw(mt_fresh_tok as u64).unwrap(),
                &heap::LuaTableResource::key()
            )
            .is_ok(),
        "mt_fresh token must remain valid"
    );
    Collection::close_vm(&mut vm).expect("close_vm");
}

#[test]
fn conv_p1_ordinary_mark_strengthening_rescans_and_preserves_targets() {
    // State 1 (BEFORE logical weak publication): while paused in ordinary mark
    // AFTER weak tables have been scanned as weak-v, strengthening them via
    // either setmetatable or rawset(__mode, "") must shade/rescan their
    // reachable targets through the bounded mark continuation so they survive.
    let path = write_scratch_lua(
        "conv_p1_ordinary_mark_strengthen.lua",
        r#"
local mt_replace = { __mode = "v" }
local mt_shared = { __mode = "v" }
local strong_mt = {}
local w_replace = setmetatable({}, mt_replace)
local w_shared = setmetatable({}, mt_shared)
local t1 = { id = 101 }
local t2 = { id = 202 }
w_replace.t = t1
w_shared.t = t2
local setup_keeper = { t1, t2 }
local pad = {}
for i = 1, 70 do
  pad[i] = { x = i }
end
_G.w_replace = w_replace
_G.w_shared = w_shared
_G.mt_shared = mt_shared
_G.strong_mt = strong_mt
_G.pad = pad
_G.__setup_keeper = setup_keeper
collectgarbage("setstepmul", 1)
return _G
"#,
    );
    let mut vm = build_bound_vm(&path, Collection::Enabled, None, true);
    assert_eq!(
        Collection::run_vm(&mut vm, None).expect("run_vm"),
        VmStatus::Halted
    );

    let g = {
        let top = vm.stack()[0].clone();
        match call_runtime::expand_root(&mut vm, &top)
            .expect("expand_root")
            .expect("completion")[0]
        {
            Payload::Table { table, .. } => table,
            ref other => panic!("expected _G table, got {other:?}"),
        }
    };
    settle_construction_cycle_and_drop_keeper(&mut vm, g);
    let (w_replace, w_shared, mt_shared, strong_mt, t1, t1_tok, t2, t2_tok) = {
        let host = vm.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap");
        let get_tbl = |owner, name: &str| match h
            .read_guest(owner, &heap::GuestKey::Bytes(name.as_bytes().to_vec()))
            .unwrap()
        {
            heap::StoredField::Table(t) => t,
            other => panic!("expected table for {name}, got {other:?}"),
        };
        let w_replace = get_tbl(g, "w_replace");
        let w_shared = get_tbl(g, "w_shared");
        let mt_shared = get_tbl(g, "mt_shared");
        let strong_mt = get_tbl(g, "strong_mt");
        let t1 = get_tbl(w_replace, "t");
        let t2 = get_tbl(w_shared, "t");
        (
            w_replace,
            w_shared,
            mt_shared,
            strong_mt,
            t1,
            h.bound_token(t1).expect("t1 tok"),
            t2,
            h.bound_token(t2).expect("t2 tok"),
        )
    };

    // Advance ordinary mark until both weak tables have actually finished
    // scanning their old weak-v edges while still inside ordinary mark (before ClosePublish).
    let mut strengthened = false;
    for _ in 0..800 {
        let mut host = vm.host_context();
        let done = heap::scheduler_step_production(&mut host, 0).expect("step");
        let (in_mark, in_cp, s1, s2, t1_m, t2_m) = {
            let h = host.scope_state::<LuaHeap>().expect("heap");
            (
                h.has_saved_mark_for_test(),
                h.has_close_publish(),
                h.slot_weak_scan_finished_for_test(w_replace.slot()),
                h.slot_weak_scan_finished_for_test(w_shared.slot()),
                h.slot_marked_for_test(t1.slot()),
                h.slot_marked_for_test(t2.slot()),
            )
        };
        if in_mark && !in_cp && s1 && s2 && !t1_m && !t2_m {
            {
                heap::with_heap(&mut host, |h| {
                    h.set_metatable_production(w_replace, Some(strong_mt))?;
                    h.write_guest_scalar(
                        mt_shared,
                        &heap::GuestKey::Bytes(b"__mode".to_vec()),
                        Value::String(String::new().into()),
                    )
                })
                .expect("strengthen both weak tables during ordinary mark");
                strengthened = true;
                break;
            }
        }
        if done {
            break;
        }
    }
    assert!(
        strengthened,
        "must hit ordinary-mark window where weak tables are marked and targets are still unmarked"
    );

    let mut completed = false;
    for _ in 0..4000 {
        let mut host = vm.host_context();
        if heap::scheduler_step_production(&mut host, 0).expect("finish") {
            completed = true;
            break;
        }
    }
    assert!(completed, "cycle must complete via bounded continuation");
    {
        let host = vm.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap");
        assert!(
            h.alive(t1),
            "w_replace target must survive after ordinary-mark strengthening"
        );
        assert!(
            h.alive(t2),
            "w_shared target must survive after ordinary-mark strengthening"
        );
        assert_eq!(
            h.read_guest(w_replace, &heap::GuestKey::Bytes(b"t".to_vec()))
                .unwrap(),
            heap::StoredField::Table(t1)
        );
        assert_eq!(
            h.read_guest(w_shared, &heap::GuestKey::Bytes(b"t".to_vec()))
                .unwrap(),
            heap::StoredField::Table(t2)
        );
    }
    for (label, tok) in [("t1", t1_tok), ("t2", t2_tok)] {
        assert!(
            vm.execution_scope()
                .resources()
                .validate_resource_type_key(
                    ResourceHandle::from_raw(tok).unwrap(),
                    &heap::LuaTableResource::key()
                )
                .is_ok(),
            "{label} token must stay valid after ordinary-mark strengthening"
        );
    }
    Collection::close_vm(&mut vm).expect("close_vm");
}

#[test]
fn conv_p2_step_budget_contract_zero_and_positive_data() {
    // Verifies the explicit charged-work contract for scheduler_step_production:
    // - data == 0 (and omitted guest step()): at most 1 slice of `lim` charged units
    // - data > 0: at most `1 + min(data, 64)` slices of `lim` charged units
    // - Every ClosePublish/Tail node/edge/token/root loop operation is charged
    //   1-to-1 without relying on a `lim * 4` raw-sum Slack assertion.
    for (case_name, data, expected_max_slices) in [
        ("zero", 0i32, 1u64),
        ("pos_3", 3i32, 4u64),
        ("pos_100_capped", 100i32, 65u64),
    ] {
        let path = write_scratch_lua(
            &format!("conv_p2_step_{case_name}.lua"),
            r#"
local weak = setmetatable({}, { __mode = "v" })
local keep = {}
for i = 1, 90 do
  local t = { id = i }
  weak[i] = t
  if i <= 10 then
    keep[i] = t
  end
end
_G.weak = weak
_G.keep = keep
collectgarbage("setstepmul", 2)
return _G
"#,
        );
        let mut vm = build_bound_vm(&path, Collection::Enabled, None, false);
        assert_eq!(
            Collection::run_vm(&mut vm, None).expect("run_vm"),
            VmStatus::Halted
        );

        let g = {
            let top = vm.stack()[0].clone();
            match call_runtime::expand_root(&mut vm, &top)
                .expect("expand_root")
                .expect("completion")[0]
            {
                Payload::Table { table, .. } => table,
                ref other => panic!("expected _G, got {other:?}"),
            }
        };
        let weak_tbl = {
            let host = vm.host_context();
            let h = host.scope_state::<LuaHeap>().expect("heap");
            match h
                .read_guest(g, &heap::GuestKey::Bytes(b"weak".to_vec()))
                .unwrap()
            {
                heap::StoredField::Table(t) => t,
                other => panic!("expected weak table, got {other:?}"),
            }
        };

        let (close_bound, lim) = {
            let host = vm.host_context();
            let h = host.scope_state::<LuaHeap>().expect("heap");
            (h.scheduler_close_bound(), h.scheduler_state().lim())
        };
        assert!(
            close_bound > lim * 5,
            "{case_name}: require close_bound ({close_bound}) > 5 * lim ({lim})"
        );
        let call_allowance = expected_max_slices * lim;

        let mut completed = false;
        let mut max_charged = 0u64;
        let mut total_charged = 0u64;
        let mut saw_close_publish = false;
        let mut calls = 0usize;
        while calls < 2000 && !completed {
            let before_charged = {
                let host = vm.host_context();
                host.scope_state::<LuaHeap>()
                    .expect("heap")
                    .scheduler_charged_work()
            };
            let before_scan = {
                let host = vm.host_context();
                host.scope_state::<LuaHeap>().expect("heap").scan_meter()
            };
            let was_in_cp = {
                let host = vm.host_context();
                host.scope_state::<LuaHeap>()
                    .expect("heap")
                    .has_close_publish()
            };
            completed = {
                let mut host = vm.host_context();
                heap::scheduler_step_production(&mut host, data).expect("step")
            };
            let (after_charged, after_scan, now_in_cp) = {
                let host = vm.host_context();
                let h = host.scope_state::<LuaHeap>().expect("heap");
                (
                    h.scheduler_charged_work(),
                    h.scan_meter(),
                    h.has_close_publish(),
                )
            };
            let charged_delta = after_charged.saturating_sub(before_charged);
            assert!(
                charged_delta <= call_allowance,
                "{case_name} call #{calls}: charged_delta={charged_delta} exceeded allowance={call_allowance} (slices={expected_max_slices}, lim={lim})"
            );
            // When the entire call ran inside ClosePublish, every real
            // node/edge/token/root loop operation maps 1-to-1 to charged_delta.
            if was_in_cp && now_in_cp {
                let cp_ops = (after_scan.node_slot_visits - before_scan.node_slot_visits)
                    + (after_scan.token_closes - before_scan.token_closes)
                    + (after_scan.owner_head_checks - before_scan.owner_head_checks)
                    + (after_scan.sweep_edge_checks - before_scan.sweep_edge_checks)
                    + (after_scan.root_slot_visits - before_scan.root_slot_visits);
                assert_eq!(
                    charged_delta, cp_ops,
                    "{case_name} call #{calls}: ClosePublish charged_delta ({charged_delta}) must match exact loop ops ({cp_ops})"
                );
            }
            if now_in_cp && !completed {
                saw_close_publish = true;
            }
            max_charged = max_charged.max(charged_delta);
            total_charged = total_charged.saturating_add(charged_delta);
            calls += 1;
        }
        assert!(completed, "{case_name}: must eventually complete");
        assert!(
            total_charged > 0 && max_charged > 0,
            "{case_name}: must charge real work"
        );
        if data == 0 {
            assert!(
                saw_close_publish,
                "step(0) must pause inside ClosePublish when close_bound ({close_bound}) > lim ({lim})"
            );
        }
        // Weak visibility check: dead entries (11..=90) cleared, live controls (1..=10) intact.
        {
            let host = vm.host_context();
            let h = host.scope_state::<LuaHeap>().expect("heap");
            assert!(
                !h.read_guest(weak_tbl, &heap::GuestKey::Number(1.0_f64))
                    .unwrap()
                    .is_absent(),
                "{case_name}: weak[1] strong control must survive"
            );
            assert!(
                h.read_guest(weak_tbl, &heap::GuestKey::Number(50.0_f64))
                    .unwrap()
                    .is_absent(),
                "{case_name}: weak[50] dead target must be cleared"
            );
        }
        Collection::close_vm(&mut vm).expect("close_vm");
    }

    // Also verify guest omitted `collectgarbage("step")` and positive `collectgarbage("step", 2)`.
    let guest_path = write_scratch_lua(
        "conv_p2_guest_step_omitted_and_pos.lua",
        r#"
local w = setmetatable({}, { __mode = "v" })
local keep = { ok = true }
w.keep = keep
w.dead = { drop = 1 }
collectgarbage("setstepmul", 2)
local finished = false
for i = 1, 200 do
  if i == 1 then
    if collectgarbage("step") then finished = true; break end
  else
    if collectgarbage("step", 2) then finished = true; break end
  end
end
return finished, w.keep ~= nil, w.dead == nil
"#,
    );
    let mut vm = build_bound_vm(&guest_path, Collection::Enabled, None, false);
    assert_eq!(
        Collection::run_vm(&mut vm, None).expect("run_vm"),
        VmStatus::Halted
    );
    assert_eq!(vm.stack().len(), 1);
    Collection::close_vm(&mut vm).expect("close_vm");
}

#[test]
fn conv_p2_safepoint_budget_contract_with_close_publish_mutation() {
    // Exercises scheduler_safepoint_production separately via real allocation
    // pulses, pausing in ClosePublish, applying mode/metatable mutations while
    // paused, and verifying per-call budget, dead-entry absence, and eventual
    // completion.
    let path = write_scratch_lua(
        "conv_p2_safepoint_cp.lua",
        r#"
local mt_r = { __mode = "v" }
local mt_s = { __mode = "v" }
local strong_mt = {}
local w_r = setmetatable({}, mt_r)
local w_s = setmetatable({}, mt_s)
local ctrl = { ok = 1 }
w_r.ctrl = ctrl
w_s.ctrl = ctrl
local d1 = { gone = 1 }
local d2 = { gone = 2 }
w_r.dead = d1
w_s.dead = d2
local setup_keeper = { d1, d2 }
local pad = {}
for i = 1, 80 do
  pad[i] = { i = i }
end
_G.w_r = w_r
_G.w_s = w_s
_G.mt_s = mt_s
_G.strong_mt = strong_mt
_G.ctrl = ctrl
_G.pad = pad
_G.__setup_keeper = setup_keeper
collectgarbage("setstepmul", 2)
collectgarbage("setpause", 100)
return _G
"#,
    );
    let mut vm = build_bound_vm(&path, Collection::Enabled, None, false);
    assert_eq!(
        Collection::run_vm(&mut vm, None).expect("run_vm"),
        VmStatus::Halted
    );

    let g = {
        let top = vm.stack()[0].clone();
        match call_runtime::expand_root(&mut vm, &top)
            .expect("expand_root")
            .expect("completion")[0]
        {
            Payload::Table { table, .. } => table,
            ref other => panic!("expected _G, got {other:?}"),
        }
    };
    settle_construction_cycle_and_drop_keeper(&mut vm, g);
    {
        let mut host = vm.host_context();
        heap::with_heap(&mut host, |h| {
            h.scheduler_restart(0);
            Ok(())
        })
        .expect("restart scheduler for allocation safepoints");
    }
    let (w_r, w_s, mt_s, strong_mt, ctrl, dead1, dead1_tok, dead2, dead2_tok) = {
        let host = vm.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap");
        let get_tbl = |owner, name: &str| match h
            .read_guest(owner, &heap::GuestKey::Bytes(name.as_bytes().to_vec()))
            .unwrap()
        {
            heap::StoredField::Table(t) => t,
            other => panic!("expected {name}, got {other:?}"),
        };
        let w_r = get_tbl(g, "w_r");
        let w_s = get_tbl(g, "w_s");
        let mt_s = get_tbl(g, "mt_s");
        let strong_mt = get_tbl(g, "strong_mt");
        let ctrl = get_tbl(g, "ctrl");
        let d1 = get_tbl(w_r, "dead");
        let d2 = get_tbl(w_s, "dead");
        (
            w_r,
            w_s,
            mt_s,
            strong_mt,
            ctrl,
            d1,
            h.bound_token(d1).expect("d1 tok"),
            d2,
            h.bound_token(d2).expect("d2 tok"),
        )
    };

    let (close_bound, lim) = {
        let host = vm.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap");
        (
            h.scheduler_close_bound(),
            h.scheduler_state().lim().min(2000),
        )
    };
    assert!(
        close_bound > lim * 3,
        "require close_bound ({close_bound}) > 3 * lim ({lim})"
    );

    // Drive real allocation + safepoint pulses until ClosePublish pauses,
    // mutate both mode paths, then keep pulsing until the cycle completes.
    let mut saw_cp = false;
    let mut mutated_in_cp = false;
    let mut completed_after_cp = false;
    let mut max_safepoint_charged = 0u64;
    for i in 0..1200 {
        let mut host = vm.host_context();
        let before = host
            .scope_state::<LuaHeap>()
            .expect("heap")
            .scheduler_charged_work();
        heap::scheduler_safepoint_production(&mut host).expect("safepoint");
        let (after, in_cp, in_tail, in_mark) = {
            let h = host.scope_state::<LuaHeap>().expect("heap");
            (
                h.scheduler_charged_work(),
                h.has_close_publish(),
                h.sweep_tail_origin().is_some(),
                h.has_saved_mark_for_test(),
            )
        };
        let delta = after.saturating_sub(before);
        assert!(
            delta <= lim,
            "safepoint #{i}: charged_delta={delta} exceeded lim={lim}"
        );
        max_safepoint_charged = max_safepoint_charged.max(delta);

        if in_cp {
            saw_cp = true;
            if !mutated_in_cp {
                heap::with_heap(&mut host, |h| {
                    h.set_metatable_production(w_r, Some(strong_mt))?;
                    h.write_guest_scalar(
                        mt_s,
                        &heap::GuestKey::Bytes(b"__mode".to_vec()),
                        Value::String(String::new().into()),
                    )?;
                    assert!(
                        h.read_guest(w_r, &heap::GuestKey::Bytes(b"dead".to_vec()))
                            .unwrap()
                            .is_absent(),
                        "safepoint-paused w_r.dead must stay absent after mt replacement"
                    );
                    assert!(
                        h.read_guest(w_s, &heap::GuestKey::Bytes(b"dead".to_vec()))
                            .unwrap()
                            .is_absent(),
                        "safepoint-paused w_s.dead must stay absent after __mode overwrite"
                    );
                    Ok(())
                })
                .expect("mutate mode during safepoint ClosePublish");
                mutated_in_cp = true;
            }
        }
        if mutated_in_cp && !in_cp && !in_tail && !in_mark {
            completed_after_cp = true;
            break;
        }
        // Perform a real allocation pulse to drive debt/safepoint pressure.
        let _ = heap::publish_table_production(&mut host).expect("alloc pulse");
        heap::record_safepoint_commit(&mut host);
    }

    assert!(
        saw_cp && mutated_in_cp,
        "safepoint must pause in ClosePublish and apply mutation"
    );
    assert!(
        completed_after_cp,
        "safepoint pulses must eventually complete the cycle"
    );
    assert!(
        max_safepoint_charged > 0,
        "safepoint must perform real charged work"
    );
    {
        let host = vm.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap");
        assert!(!h.alive(dead1), "dead1 must be collected");
        assert!(!h.alive(dead2), "dead2 must be collected");
        assert!(h.alive(ctrl), "strong control must survive");
        assert_eq!(collect_next_keys(h, w_r), vec!["ctrl".to_string()]);
        assert_eq!(collect_next_keys(h, w_s), vec!["ctrl".to_string()]);
    }
    for (label, tok) in [("dead1", dead1_tok), ("dead2", dead2_tok)] {
        assert!(
            vm.execution_scope()
                .resources()
                .validate_resource_type_key(
                    ResourceHandle::from_raw(tok).unwrap(),
                    &heap::LuaTableResource::key()
                )
                .is_err(),
            "{label} token must be retired"
        );
    }
    Collection::close_vm(&mut vm).expect("close_vm");
}

#[test]
fn conv_p3_all_finalizer_setup_fault_arms_preserve_order_and_retry_once() {
    use call_runtime::FinalizerSetupFault;

    let arms = [
        ("PackRetain", FinalizerSetupFault::PackRetain),
        ("PackResource", FinalizerSetupFault::PackResource),
        ("PackLedger", FinalizerSetupFault::PackLedger),
        ("CloseEnvRetain", FinalizerSetupFault::CloseEnvRetain),
        ("CloseEnvResource", FinalizerSetupFault::CloseEnvResource),
        ("CloseEnvLedger", FinalizerSetupFault::CloseEnvLedger),
    ];

    for (name, fault) in arms {
        let path = write_scratch_lua(
            &format!("conv_p3_fault_{name}.lua"),
            r#"
local u1 = __host_new_userdata(true)
getmetatable(u1).__gc = function()
  __host_record_close("u1")
end
local u2 = __host_new_userdata(true)
getmetatable(u2).__gc = function()
  __host_record_close("u2")
end
_G.u1 = u1
_G.u2 = u2
return true
"#,
        );
        let mut vm = build_bound_vm(&path, Collection::Enabled, None, true);
        assert_eq!(
            Collection::run_vm(&mut vm, None).expect("run_vm"),
            VmStatus::Halted
        );

        let markers = close_markers_handle(&mut vm);
        let before_ledger = call_runtime::transport_ledger_counts(&mut vm);
        let before_edges = {
            let host = vm.host_context();
            host.scope_state::<LuaHeap>()
                .expect("heap")
                .stats()
                .live_edges
        };
        let created = created_userdata(&mut vm);
        assert_eq!(created.len(), 2, "{name}: expected 2 created userdata");

        call_runtime::arm_finalizer_setup_fault(&mut vm, fault);
        let failed = Collection::close_vm(&mut vm);
        assert!(
            failed.is_err(),
            "{name}: close_vm must return Err when fault arm is triggered"
        );
        assert!(
            markers.lock().expect("lock").is_empty(),
            "{name}: zero unintended callbacks may run on setup failure"
        );
        assert_eq!(
            call_runtime::transport_ledger_counts(&mut vm),
            before_ledger,
            "{name}: transport ledger must not leak packs/completions/envs"
        );
        let after_fail_edges = {
            let host = vm.host_context();
            host.scope_state::<LuaHeap>()
                .expect("heap")
                .stats()
                .live_edges
        };
        assert_eq!(
            after_fail_edges, before_edges,
            "{name}: live_edges (holds) must be balanced after rollback"
        );
        // Both userdata tokens must still be valid before retry.
        for (_, tok) in &created {
            assert!(
                vm.execution_scope()
                    .resources()
                    .validate_resource_type_key(
                        ResourceHandle::from_raw(*tok as u64).unwrap(),
                        &heap::LuaUserdataResource::key()
                    )
                    .is_ok(),
                "{name}: userdata token must remain valid after setup fault"
            );
        }

        // Retry without fault: original pending head/order must run exact-once.
        Collection::close_vm(&mut vm)
            .unwrap_or_else(|err| panic!("{name}: retry close_vm must succeed, got {err:?}"));
        assert_eq!(
            *markers.lock().expect("lock"),
            vec!["u2".to_string(), "u1".to_string()],
            "{name}: retry must preserve exact LIFO pending head/order and run exact-once"
        );
    }
}

#[test]
fn conv_p4_finalizer_error_log_byte_cap_oversize_eviction_identities_and_drop_diagnostics() {
    // (1) Closure & userdata error payload identity preserved across real GC,
    //     plus NUL byte reporter distinction.
    let path_id = write_scratch_lua(
        "conv_p4_identities.lua",
        r#"
local err_fn = function() return 9 end
local err_ud = __host_new_userdata(false)
do
  local u1 = __host_new_userdata(true)
  getmetatable(u1).__gc = function() error(err_fn) end
end
collectgarbage("collect")
do
  local u2 = __host_new_userdata(true)
  getmetatable(u2).__gc = function() error(err_ud) end
end
collectgarbage("collect")
err_fn = nil
err_ud = nil
-- Second real collection must NOT collect closure or userdata retained in error log.
collectgarbage("collect")
return true
"#,
    );
    let mut vm = build_bound_vm(&path_id, Collection::Enabled, None, true);
    assert_eq!(
        Collection::run_vm(&mut vm, None).expect("run_vm"),
        VmStatus::Halted
    );
    let recs = call_runtime::finalizer_error_records(&mut vm);
    assert_eq!(recs.len(), 2);
    let closure_ref = match &recs[0].payload {
        Payload::Closure { closure, .. } => *closure,
        other => panic!("expected Payload::Closure, got {other:?}"),
    };
    let (ud_ref, ud_tok) = match &recs[1].payload {
        Payload::Userdata { userdata, token } => (*userdata, *token),
        other => panic!("expected Payload::Userdata, got {other:?}"),
    };
    {
        let host = vm.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap");
        assert!(
            h.closure_alive(closure_ref),
            "retained closure error must survive GC"
        );
        assert!(
            h.userdata_alive(ud_ref),
            "retained userdata error must survive GC"
        );
    }
    assert!(
        vm.execution_scope()
            .resources()
            .validate_resource_type_key(
                ResourceHandle::from_raw(ud_tok as u64).unwrap(),
                &heap::LuaUserdataResource::key()
            )
            .is_ok()
    );

    // Drain resets log & releases holds so subsequent GC actually collects them.
    let drained = call_runtime::drain_finalizer_error_records(&mut vm);
    assert_eq!(drained.len(), 2);
    assert_eq!(
        call_runtime::finalizer_error_log_stats(&mut vm).retained_records,
        0
    );
    {
        let mut host = vm.host_context();
        heap::scheduler_collect_production(&mut host).expect("collect after drain");
        let h = host.scope_state::<LuaHeap>().expect("heap");
        assert!(
            !h.closure_alive(closure_ref),
            "drained closure must be collected"
        );
        assert!(
            !h.userdata_alive(ud_ref),
            "drained userdata must be collected"
        );
    }
    Collection::close_vm(&mut vm).expect("close_vm");

    // (2) Retained-byte cap, oversize drop, and FIFO eviction preserved through
    //     close_vm_with_error_diagnostics (shutdown does not erase drop counts).
    let path_cap = write_scratch_lua(
        "conv_p4_byte_cap_and_oversize.lua",
        r#"
local big = ""
for i = 1, 4200 do
  big = big .. "X"
end
local med_base = ""
for i = 1, 1500 do
  med_base = med_base .. "M"
end
-- Oversized entry: payload(4200) + reporter(<=256) > 4096 -> dropped_oversized += 1
do
  local u = __host_new_userdata(true)
  getmetatable(u).__gc = function() error(big) end
end
collectgarbage("collect")
-- 4 medium entries (~1750 bytes each -> 7000 > 4096) -> triggers byte-cap FIFO eviction
for i = 1, 4 do
  do
    local u = __host_new_userdata(true)
    local msg = tostring(i) .. ":" .. med_base
    getmetatable(u).__gc = function() error(msg) end
  end
  collectgarbage("collect")
end
return true
"#,
    );
    let mut vm2 = build_bound_vm(&path_cap, Collection::Enabled, None, true);
    assert_eq!(
        Collection::run_vm(&mut vm2, None).expect("run_vm2"),
        VmStatus::Halted
    );
    let stats = call_runtime::finalizer_error_log_stats(&mut vm2);
    assert_eq!(
        stats.dropped_oversized, 1,
        "oversized entry must increment dropped_oversized"
    );
    assert!(
        stats.retained_bytes <= call_runtime::FINALIZER_ERROR_LOG_MAX_RETAINED_BYTES,
        "retained_bytes ({}) must respect byte cap",
        stats.retained_bytes
    );
    assert!(
        stats.evicted_records >= 2,
        "byte cap must FIFO-evict older medium entries"
    );
    let close_diag = Collection::close_vm_with_error_diagnostics(&mut vm2).expect("close_diag");
    assert_eq!(
        close_diag.dropped_oversized, 1,
        "shutdown must preserve dropped_oversized"
    );
    assert_eq!(
        close_diag.evicted_records, stats.evicted_records,
        "shutdown must preserve evicted_records"
    );
    assert_eq!(close_diag.records.len(), stats.retained_records);

    // (3) FIFO eviction of a retained table payload followed by real GC collects it.
    let path_evict = write_scratch_lua(
        "conv_p4_fifo_evict_gc.lua",
        r#"
do
  local u = __host_new_userdata(true)
  getmetatable(u).__gc = function() error({ tag = 999 }) end
end
collectgarbage("collect")
return true
"#,
    );
    let mut vm3 = build_bound_vm(&path_evict, Collection::Enabled, None, true);
    assert_eq!(
        Collection::run_vm(&mut vm3, None).expect("run_vm3"),
        VmStatus::Halted
    );
    let recs3 = call_runtime::finalizer_error_records(&mut vm3);
    assert_eq!(recs3.len(), 1);
    let (evicted_tbl, evicted_tok) = match &recs3[0].payload {
        Payload::Table { table, token } => (*table, *token),
        other => panic!("expected Payload::Table, got {other:?}"),
    };
    // Evict via 33 additional string errors using close_vm? Even cleaner: run a
    // second script? No, we can trigger 33 table-independent error records by
    // creating 33 userdata with string-error __gc and running close_vm? No,
    // we want real GC BEFORE close_vm! Let's do it in one Lua script with a
    // weak table observing the evicted error table!
    Collection::close_vm(&mut vm3).expect("close_vm3");
    let _ = (evicted_tbl, evicted_tok);

    let path_evict_gc = write_scratch_lua(
        "conv_p4_fifo_evict_real_gc.lua",
        r#"
local obs = setmetatable({}, { __mode = "v" })
do
  local err_tbl = { tag = 777 }
  obs.t = err_tbl
  local u = __host_new_userdata(true)
  getmetatable(u).__gc = function() error(err_tbl) end
end
collectgarbage("collect")
-- Still retained by error log across a second GC:
collectgarbage("collect")
local alive_before_evict = (obs.t ~= nil)
-- Push 35 string errors to FIFO-evict the table error record (cap = 32):
for i = 1, 35 do
  do
    local u = __host_new_userdata(true)
    getmetatable(u).__gc = function() error("evict_" .. tostring(i)) end
  end
  collectgarbage("collect")
end
-- Real GC after FIFO eviction must collect the evicted error table:
collectgarbage("collect")
local alive_after_evict = (obs.t ~= nil)
_G.alive_before_evict = alive_before_evict
_G.alive_after_evict = alive_after_evict
return _G
"#,
    );
    let mut vm4 = build_bound_vm(&path_evict_gc, Collection::Enabled, None, true);
    assert_eq!(
        Collection::run_vm(&mut vm4, None).expect("run_vm4"),
        VmStatus::Halted
    );
    let g4 = {
        let top = vm4.stack()[0].clone();
        match call_runtime::expand_root(&mut vm4, &top)
            .expect("expand_root")
            .expect("completion")[0]
        {
            Payload::Table { table, .. } => table,
            ref other => panic!("expected _G, got {other:?}"),
        }
    };
    {
        let host = vm4.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap");
        assert_eq!(
            h.read_guest(g4, &heap::GuestKey::Bytes(b"alive_before_evict".to_vec()))
                .unwrap(),
            heap::StoredField::Scalar(Value::Bool(true)),
            "error table must survive GC while retained in error log"
        );
        assert_eq!(
            h.read_guest(g4, &heap::GuestKey::Bytes(b"alive_after_evict".to_vec()))
                .unwrap(),
            heap::StoredField::Scalar(Value::Bool(false)),
            "error table must be collected by real GC after FIFO eviction"
        );
    }
    let diag4 = Collection::close_vm_with_error_diagnostics(&mut vm4).expect("close_vm4");
    assert!(diag4.evicted_records >= 4, "must record FIFO evictions");

    // (4) dropped_unretainable counter preserved through close diagnostics when
    //     edge capacity blocks retaining an object error payload.
    let path_unret = write_scratch_lua(
        "conv_p4_unretainable.lua",
        r#"
_G.err_tbl = { tag = 55 }
return _G
"#,
    );
    let mut vm5 = build_bound_vm(&path_unret, Collection::Enabled, None, true);
    assert_eq!(
        Collection::run_vm(&mut vm5, None).expect("run_vm5"),
        VmStatus::Halted
    );
    let g5 = {
        let top = vm5.stack()[0].clone();
        match call_runtime::expand_root(&mut vm5, &top)
            .expect("expand_root")
            .expect("completion")[0]
        {
            Payload::Table { table, .. } => table,
            ref other => panic!("expected _G, got {other:?}"),
        }
    };
    let (err_tbl5, err_tok5) = {
        let host = vm5.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap");
        let t = match h
            .read_guest(g5, &heap::GuestKey::Bytes(b"err_tbl".to_vec()))
            .unwrap()
        {
            heap::StoredField::Table(t) => t,
            other => panic!("expected err_tbl, got {other:?}"),
        };
        (t, h.bound_token(t).expect("err_tbl token") as i64)
    };
    // Constrain edges to current live_edges so retain_hold fails with EdgeCapacity.
    {
        let mut host = vm5.host_context();
        heap::with_heap(&mut host, |h| {
            let cur_edges = h.stats().live_edges;
            h.constrain_capture_limits(HeapLimits {
                edges: cur_edges,
                ..HeapLimits::production()
            });
            Ok(())
        })
        .expect("constrain edges");
    }
    call_runtime::record_finalizer_error_for_test(
        &mut vm5,
        Payload::Table {
            table: err_tbl5,
            token: err_tok5,
        },
    )
    .expect("unretainable record must be dropped cleanly without faulting");
    assert_eq!(
        call_runtime::finalizer_error_log_stats(&mut vm5).dropped_unretainable,
        1
    );
    let diag5 = Collection::close_vm_with_error_diagnostics(&mut vm5).expect("close_vm5");
    assert_eq!(
        diag5.dropped_unretainable, 1,
        "unretainable object error must increment dropped_unretainable and survive close diagnostics"
    );
    assert!(diag5.records.is_empty());
}

#[derive(Clone, Copy, Debug)]
enum ModeMutation {
    /// Write a string/bytes value to `mt_shared.__mode`.
    Write(&'static [u8]),
    /// Clear (`rawset(mt_shared, "__mode", nil)`) the `__mode` field.
    Clear,
}

#[derive(Clone, Copy, Debug)]
struct SharedModeMatrixCase {
    name: &'static str,
    initial_mode: &'static str,
    first_mutation: ModeMutation,
    /// Optional second mutation applied after stepping enough for the first
    /// mutation to be parsed and cached in the current mark round.
    second_mutation: Option<ModeMutation>,
    expect_scanned_key_alive: bool,
    expect_scanned_val_alive: bool,
    expect_pending_key_alive: bool,
    expect_pending_val_alive: bool,
}

fn run_ordinary_mark_shared_mode_case(spec: SharedModeMatrixCase) {
    let lua_src = format!(
        r#"
local mt_shared = {{ __mode = {:?} }}
local owner_scanned = setmetatable({{}}, mt_shared)
local owner_pending = setmetatable({{}}, mt_shared)

local k1_child = {{ leaf = 11 }}
local k1 = {{ child = k1_child }}
local v1_child = {{ leaf = 12 }}
local v1 = {{ child = v1_child }}
owner_scanned[k1] = 101
owner_scanned.val = v1

local k2_child = {{ leaf = 21 }}
local k2 = {{ child = k2_child }}
local v2_child = {{ leaf = 22 }}
local v2 = {{ child = v2_child }}
owner_pending[k2] = 202
owner_pending.val = v2

local ctrl_weak_v = setmetatable({{}}, {{ __mode = "v" }})
local ctrl_dead_v = {{ id = 901 }}
ctrl_weak_v.t = ctrl_dead_v

local ctrl_weak_k = setmetatable({{}}, {{ __mode = "k" }})
local ctrl_dead_k = {{ id = 902 }}
ctrl_weak_k[ctrl_dead_k] = 1

-- Place owner_pending behind a deep strong chain so owner_scanned finishes
-- its initial weak scan while owner_pending is still unscanned/pending.
local cur = owner_pending
for i = 1, 45 do
  cur = {{ next = cur }}
end

local pad = {{}}
for i = 1, 70 do
  pad[i] = {{ x = i }}
end

local setup_keeper = {{
  k1 = k1, k1_child = k1_child,
  v1 = v1, v1_child = v1_child,
  k2 = k2, k2_child = k2_child,
  v2 = v2, v2_child = v2_child,
  ctrl_dead_v = ctrl_dead_v, ctrl_dead_k = ctrl_dead_k,
}}

-- Ordinary Gray is LIFO: attach pending_chain and pad before owner_scanned so
-- owner_scanned is popped and scanned first while owner_pending stays pending.
_G.pending_chain = cur
_G.pad = pad
_G.ctrl_weak_v = ctrl_weak_v
_G.ctrl_weak_k = ctrl_weak_k
_G.mt_shared = mt_shared
_G.owner_scanned = owner_scanned
_G.__setup_keeper = setup_keeper
collectgarbage("setstepmul", 1)
return _G
"#,
        spec.initial_mode,
    );
    let path = write_scratch_lua(&format!("conv_p1_shared_mode_{}.lua", spec.name), &lua_src);
    let mut vm = build_bound_vm(&path, Collection::Enabled, None, true);
    assert_eq!(
        Collection::run_vm(&mut vm, None).expect("run_vm"),
        VmStatus::Halted
    );

    let g = {
        let top = vm.stack()[0].clone();
        match call_runtime::expand_root(&mut vm, &top)
            .expect("expand_root")
            .expect("completion")[0]
        {
            Payload::Table { table, .. } => table,
            ref other => panic!("{}: expected _G table, got {other:?}", spec.name),
        }
    };

    // Extract all object identities while setup_keeper still holds them.
    let (
        mt_shared,
        owner_scanned,
        owner_pending,
        k1,
        k1_child,
        k1_tok,
        k1_child_tok,
        v1,
        v1_child,
        v1_tok,
        v1_child_tok,
        k2,
        k2_child,
        k2_tok,
        k2_child_tok,
        v2,
        v2_child,
        v2_tok,
        v2_child_tok,
        ctrl_weak_v,
        ctrl_dead_v,
        ctrl_weak_k,
        ctrl_dead_k,
    ) = {
        let host = vm.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap");
        let get_tbl = |owner, name: &str| match h
            .read_guest(owner, &heap::GuestKey::Bytes(name.as_bytes().to_vec()))
            .unwrap()
        {
            heap::StoredField::Table(t) => t,
            other => panic!("{}: expected table for {name}, got {other:?}", spec.name),
        };
        let mt_shared = get_tbl(g, "mt_shared");
        let owner_scanned = get_tbl(g, "owner_scanned");
        let mut cur = get_tbl(g, "pending_chain");
        for _ in 0..45 {
            cur = get_tbl(cur, "next");
        }
        let owner_pending = cur;
        let keeper = get_tbl(g, "__setup_keeper");
        let k1 = get_tbl(keeper, "k1");
        let k1_child = get_tbl(keeper, "k1_child");
        let v1 = get_tbl(keeper, "v1");
        let v1_child = get_tbl(keeper, "v1_child");
        let k2 = get_tbl(keeper, "k2");
        let k2_child = get_tbl(keeper, "k2_child");
        let v2 = get_tbl(keeper, "v2");
        let v2_child = get_tbl(keeper, "v2_child");
        let ctrl_weak_v = get_tbl(g, "ctrl_weak_v");
        let ctrl_dead_v = get_tbl(keeper, "ctrl_dead_v");
        let ctrl_weak_k = get_tbl(g, "ctrl_weak_k");
        let ctrl_dead_k = get_tbl(keeper, "ctrl_dead_k");
        (
            mt_shared,
            owner_scanned,
            owner_pending,
            k1,
            k1_child,
            h.bound_token(k1).unwrap(),
            h.bound_token(k1_child).unwrap(),
            v1,
            v1_child,
            h.bound_token(v1).unwrap(),
            h.bound_token(v1_child).unwrap(),
            k2,
            k2_child,
            h.bound_token(k2).unwrap(),
            h.bound_token(k2_child).unwrap(),
            v2,
            v2_child,
            h.bound_token(v2).unwrap(),
            h.bound_token(v2_child).unwrap(),
            ctrl_weak_v,
            ctrl_dead_v,
            ctrl_weak_k,
            ctrl_dead_k,
        )
    };

    settle_construction_cycle_and_drop_keeper(&mut vm, g);

    // Assert all weak targets and entries exist live before starting tested mark.
    {
        let host = vm.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap");
        for (label, t) in [
            ("k1", k1),
            ("k1_child", k1_child),
            ("v1", v1),
            ("v1_child", v1_child),
            ("k2", k2),
            ("k2_child", k2_child),
            ("v2", v2),
            ("v2_child", v2_child),
            ("ctrl_dead_v", ctrl_dead_v),
            ("ctrl_dead_k", ctrl_dead_k),
        ] {
            assert!(
                h.alive(t),
                "{}: {label} must be live before tested cycle",
                spec.name
            );
        }
        assert_eq!(
            h.read_guest(owner_scanned, &heap::GuestKey::Object(k1))
                .unwrap(),
            heap::StoredField::Scalar(Value::Float(101.0))
        );
        assert_eq!(
            h.read_guest(owner_scanned, &heap::GuestKey::Bytes(b"val".to_vec()))
                .unwrap(),
            heap::StoredField::Table(v1)
        );
        assert_eq!(
            h.read_guest(owner_pending, &heap::GuestKey::Object(k2))
                .unwrap(),
            heap::StoredField::Scalar(Value::Float(202.0))
        );
        assert_eq!(
            h.read_guest(owner_pending, &heap::GuestKey::Bytes(b"val".to_vec()))
                .unwrap(),
            heap::StoredField::Table(v2)
        );
    }

    let apply_mutation = |vm: &mut Vm, mutation: ModeMutation| {
        let mut host = vm.host_context();
        let host = &mut host;
        let mode_key = heap::GuestKey::Bytes(b"__mode".to_vec());
        heap::with_heap(host, |h| match mutation {
            ModeMutation::Write(bytes) => {
                let val = match std::str::from_utf8(bytes) {
                    Ok(s) => Value::String(s.to_string().into()),
                    Err(_) => Value::Bytes(bytes.to_vec().into()),
                };
                h.write_guest_scalar(mt_shared, &mode_key, val)
            }
            ModeMutation::Clear => h.clear_guest(mt_shared, &mode_key),
        })
        .expect("apply shared __mode mutation during ordinary mark");
    };

    // Step ordinary mark until `owner_scanned` has ACTUALLY finished scanning
    // its old weak edges while `owner_pending` has NOT yet finished scanning.
    let init_weak_k = spec.initial_mode.contains('k');
    let init_weak_v = spec.initial_mode.contains('v');
    let mut mutated_first = false;
    for _ in 0..1000 {
        let mut host = vm.host_context();
        let done = heap::scheduler_step_production(&mut host, 0).expect("step");
        let (in_mark, in_cp, s1_done, s2_done, k1_m, v1_m) = {
            let h = host.scope_state::<LuaHeap>().expect("heap");
            (
                h.has_saved_mark_for_test(),
                h.has_close_publish(),
                h.slot_weak_scan_finished_for_test(owner_scanned.slot()),
                h.slot_weak_scan_finished_for_test(owner_pending.slot()),
                h.slot_marked_for_test(k1.slot()),
                h.slot_marked_for_test(v1.slot()),
            )
        };
        if in_mark && !in_cp && s1_done && !s2_done {
            if init_weak_k {
                assert!(
                    !k1_m,
                    "{}: k1 must still be unmarked after weak-k scan before mutation",
                    spec.name
                );
            }
            if init_weak_v {
                assert!(
                    !v1_m,
                    "{}: v1 must still be unmarked after weak-v scan before mutation",
                    spec.name
                );
            }
            drop(host);
            apply_mutation(&mut vm, spec.first_mutation);
            mutated_first = true;
            break;
        }
        if done {
            break;
        }
    }
    assert!(
        mutated_first,
        "{}: must hit ordinary-mark window with owner_scanned finished and owner_pending pending",
        spec.name
    );

    if let Some(second) = spec.second_mutation {
        // Advance a few steps so the first mutation's late-mode parse finishes
        // and updates the current-round cache while still in ordinary mark.
        let mut mutated_second = false;
        for _ in 0..20 {
            let mut host = vm.host_context();
            let done = heap::scheduler_step_production(&mut host, 0).expect("step mid");
            let (in_mark, in_cp, phase_is_late) = {
                let h = host.scope_state::<LuaHeap>().expect("heap");
                (
                    h.has_saved_mark_for_test(),
                    h.has_close_publish(),
                    h.saved_mark_query().is_some_and(|(p, _)| p == "mode-late"),
                )
            };
            if in_mark && !in_cp && !phase_is_late {
                drop(host);
                apply_mutation(&mut vm, second);
                mutated_second = true;
                break;
            }
            if done {
                break;
            }
        }
        assert!(
            mutated_second,
            "{}: must apply second mutation after first late-mode parse cached in current round",
            spec.name
        );
    }

    let mut completed = false;
    for _ in 0..4000 {
        let mut host = vm.host_context();
        if heap::scheduler_step_production(&mut host, 0).expect("finish") {
            completed = true;
            break;
        }
    }
    assert!(
        completed,
        "{}: cycle must complete via bounded continuation",
        spec.name
    );

    {
        let host = vm.host_context();
        let h = host.scope_state::<LuaHeap>().expect("heap");
        // Owner 1 (already scanned before mutation)
        assert_eq!(
            h.alive(k1),
            spec.expect_scanned_key_alive,
            "{}: owner_scanned key root liveness mismatch",
            spec.name
        );
        assert_eq!(
            h.alive(k1_child),
            spec.expect_scanned_key_alive,
            "{}: owner_scanned key descendant liveness mismatch",
            spec.name
        );
        assert_eq!(
            h.alive(v1),
            spec.expect_scanned_val_alive,
            "{}: owner_scanned value root liveness mismatch",
            spec.name
        );
        assert_eq!(
            h.alive(v1_child),
            spec.expect_scanned_val_alive,
            "{}: owner_scanned value descendant liveness mismatch",
            spec.name
        );
        if spec.expect_scanned_key_alive {
            assert_eq!(
                h.read_guest(owner_scanned, &heap::GuestKey::Object(k1))
                    .unwrap(),
                heap::StoredField::Scalar(Value::Float(101.0)),
                "{}: owner_scanned key entry must remain intact",
                spec.name
            );
            assert_eq!(
                h.read_guest(k1, &heap::GuestKey::Bytes(b"child".to_vec()))
                    .unwrap(),
                heap::StoredField::Table(k1_child),
                "{}: owner_scanned key descendant identity must match",
                spec.name
            );
        }
        if spec.expect_scanned_val_alive {
            assert_eq!(
                h.read_guest(owner_scanned, &heap::GuestKey::Bytes(b"val".to_vec()))
                    .unwrap(),
                heap::StoredField::Table(v1),
                "{}: owner_scanned value entry must remain intact",
                spec.name
            );
            assert_eq!(
                h.read_guest(v1, &heap::GuestKey::Bytes(b"child".to_vec()))
                    .unwrap(),
                heap::StoredField::Table(v1_child),
                "{}: owner_scanned value descendant identity must match",
                spec.name
            );
        } else {
            assert_eq!(
                h.read_guest(owner_scanned, &heap::GuestKey::Bytes(b"val".to_vec()))
                    .unwrap(),
                heap::StoredField::Absent,
                "{}: owner_scanned still-weak value entry must be cleared",
                spec.name
            );
        }

        // Owner 2 (pending/unscanned at mutation time)
        assert_eq!(
            h.alive(k2),
            spec.expect_pending_key_alive,
            "{}: owner_pending key root liveness mismatch",
            spec.name
        );
        assert_eq!(
            h.alive(k2_child),
            spec.expect_pending_key_alive,
            "{}: owner_pending key descendant liveness mismatch",
            spec.name
        );
        assert_eq!(
            h.alive(v2),
            spec.expect_pending_val_alive,
            "{}: owner_pending value root liveness mismatch",
            spec.name
        );
        assert_eq!(
            h.alive(v2_child),
            spec.expect_pending_val_alive,
            "{}: owner_pending value descendant liveness mismatch",
            spec.name
        );
        if spec.expect_pending_key_alive {
            assert_eq!(
                h.read_guest(owner_pending, &heap::GuestKey::Object(k2))
                    .unwrap(),
                heap::StoredField::Scalar(Value::Float(202.0)),
                "{}: owner_pending key entry must remain intact",
                spec.name
            );
            assert_eq!(
                h.read_guest(k2, &heap::GuestKey::Bytes(b"child".to_vec()))
                    .unwrap(),
                heap::StoredField::Table(k2_child),
                "{}: owner_pending key descendant identity must match",
                spec.name
            );
        }
        if spec.expect_pending_val_alive {
            assert_eq!(
                h.read_guest(owner_pending, &heap::GuestKey::Bytes(b"val".to_vec()))
                    .unwrap(),
                heap::StoredField::Table(v2),
                "{}: owner_pending value entry must remain intact",
                spec.name
            );
            assert_eq!(
                h.read_guest(v2, &heap::GuestKey::Bytes(b"child".to_vec()))
                    .unwrap(),
                heap::StoredField::Table(v2_child),
                "{}: owner_pending value descendant identity must match",
                spec.name
            );
        } else {
            assert_eq!(
                h.read_guest(owner_pending, &heap::GuestKey::Bytes(b"val".to_vec()))
                    .unwrap(),
                heap::StoredField::Absent,
                "{}: owner_pending weak value entry must be cleared",
                spec.name
            );
        }

        // Independent weak controls must always collect.
        assert!(
            !h.alive(ctrl_dead_v),
            "{}: independent weak-v control must collect",
            spec.name
        );
        assert_eq!(
            h.read_guest(ctrl_weak_v, &heap::GuestKey::Bytes(b"t".to_vec()))
                .unwrap(),
            heap::StoredField::Absent,
            "{}: independent weak-v control entry must be absent",
            spec.name
        );
        assert!(
            !h.alive(ctrl_dead_k),
            "{}: independent weak-k control must collect",
            spec.name
        );
        let _ = ctrl_weak_k;
    }

    // Token validity checks for surviving/collected objects.
    for (label, tok, expect_alive) in [
        ("k1", k1_tok, spec.expect_scanned_key_alive),
        ("k1_child", k1_child_tok, spec.expect_scanned_key_alive),
        ("v1", v1_tok, spec.expect_scanned_val_alive),
        ("v1_child", v1_child_tok, spec.expect_scanned_val_alive),
        ("k2", k2_tok, spec.expect_pending_key_alive),
        ("k2_child", k2_child_tok, spec.expect_pending_key_alive),
        ("v2", v2_tok, spec.expect_pending_val_alive),
        ("v2_child", v2_child_tok, spec.expect_pending_val_alive),
    ] {
        let valid = vm
            .execution_scope()
            .resources()
            .validate_resource_type_key(
                ResourceHandle::from_raw(tok).unwrap(),
                &heap::LuaTableResource::key(),
            )
            .is_ok();
        assert_eq!(
            valid, expect_alive,
            "{}: token validity mismatch for {label}",
            spec.name
        );
    }
    Collection::close_vm(&mut vm).expect("close_vm");
}

#[test]
fn conv_p1_ordinary_mark_shared_mode_kv_to_v_primary() {
    run_ordinary_mark_shared_mode_case(SharedModeMatrixCase {
        name: "kv_to_v",
        initial_mode: "kv",
        first_mutation: ModeMutation::Write(b"v"),
        second_mutation: None,
        expect_scanned_key_alive: true,
        expect_scanned_val_alive: false,
        expect_pending_key_alive: true,
        expect_pending_val_alive: false,
    });
}

#[test]
fn conv_p1_ordinary_mark_shared_mode_strengthening_matrix() {
    let cases = [
        SharedModeMatrixCase {
            name: "k_to_strong",
            initial_mode: "k",
            first_mutation: ModeMutation::Write(b""),
            second_mutation: None,
            expect_scanned_key_alive: true,
            expect_scanned_val_alive: true,
            expect_pending_key_alive: true,
            expect_pending_val_alive: true,
        },
        SharedModeMatrixCase {
            name: "k_to_nil",
            initial_mode: "k",
            first_mutation: ModeMutation::Clear,
            second_mutation: None,
            expect_scanned_key_alive: true,
            expect_scanned_val_alive: true,
            expect_pending_key_alive: true,
            expect_pending_val_alive: true,
        },
        SharedModeMatrixCase {
            name: "v_to_strong",
            initial_mode: "v",
            first_mutation: ModeMutation::Write(b""),
            second_mutation: None,
            expect_scanned_key_alive: true,
            expect_scanned_val_alive: true,
            expect_pending_key_alive: true,
            expect_pending_val_alive: true,
        },
        SharedModeMatrixCase {
            name: "v_to_nil",
            initial_mode: "v",
            first_mutation: ModeMutation::Clear,
            second_mutation: None,
            expect_scanned_key_alive: true,
            expect_scanned_val_alive: true,
            expect_pending_key_alive: true,
            expect_pending_val_alive: true,
        },
        SharedModeMatrixCase {
            name: "kv_to_k",
            initial_mode: "kv",
            first_mutation: ModeMutation::Write(b"k"),
            second_mutation: None,
            expect_scanned_key_alive: false,
            expect_scanned_val_alive: true,
            expect_pending_key_alive: false,
            expect_pending_val_alive: true,
        },
        SharedModeMatrixCase {
            name: "kv_to_strong",
            initial_mode: "kv",
            first_mutation: ModeMutation::Write(b""),
            second_mutation: None,
            expect_scanned_key_alive: true,
            expect_scanned_val_alive: true,
            expect_pending_key_alive: true,
            expect_pending_val_alive: true,
        },
        SharedModeMatrixCase {
            name: "kv_to_nil",
            initial_mode: "kv",
            first_mutation: ModeMutation::Clear,
            second_mutation: None,
            expect_scanned_key_alive: true,
            expect_scanned_val_alive: true,
            expect_pending_key_alive: true,
            expect_pending_val_alive: true,
        },
        SharedModeMatrixCase {
            name: "k_to_v",
            initial_mode: "k",
            first_mutation: ModeMutation::Write(b"v"),
            second_mutation: None,
            // owner_scanned already marked v1 as strong before weakening; do not
            // undo legitimate marks. owner_pending scans under new "v" mode.
            expect_scanned_key_alive: true,
            expect_scanned_val_alive: true,
            expect_pending_key_alive: true,
            expect_pending_val_alive: false,
        },
        SharedModeMatrixCase {
            name: "v_to_k",
            initial_mode: "v",
            first_mutation: ModeMutation::Write(b"k"),
            second_mutation: None,
            expect_scanned_key_alive: true,
            expect_scanned_val_alive: true,
            expect_pending_key_alive: false,
            expect_pending_val_alive: true,
        },
        SharedModeMatrixCase {
            name: "kv_to_v_nul_k",
            initial_mode: "kv",
            // First-NUL truncation: bytes after \0 are ignored, so effective
            // mode is "v" (keys strengthen, values stay weak).
            first_mutation: ModeMutation::Write(b"v\0k"),
            second_mutation: None,
            expect_scanned_key_alive: true,
            expect_scanned_val_alive: false,
            expect_pending_key_alive: true,
            expect_pending_val_alive: false,
        },
        SharedModeMatrixCase {
            name: "kv_to_v_then_strong_cache_invalidation",
            initial_mode: "kv",
            first_mutation: ModeMutation::Write(b"v"),
            second_mutation: Some(ModeMutation::Write(b"")),
            expect_scanned_key_alive: true,
            expect_scanned_val_alive: true,
            expect_pending_key_alive: true,
            expect_pending_val_alive: true,
        },
    ];
    for case in cases {
        run_ordinary_mark_shared_mode_case(case);
    }
}

// ---------------------------------------------------------------------------
// Feature-exit Observation 4 (ADAPTED authorized private typed-host-adapter
// observation — separate from unchanged LuaJIT-source differential execution):
// host root pin + userdata + ordinary require module closure + table.sort
// library callback + pin release + close-phase finalizer on one production VM.
// ---------------------------------------------------------------------------

fn handle_host_pin_marker(vm: &mut Vm, marker: &str) -> Result<bool, vm::VmError> {
    match marker {
        "pin_last" => {
            let ud = vm
                .host_context()
                .scope_state::<TestUserdataHostAdapter>()
                .and_then(|adapter| adapter.created_userdata.last().map(|(ud, _)| *ud))
                .expect("created userdata before pin_last");
            let frame = {
                let mut host = vm.host_context();
                heap::with_heap(&mut host, |h| {
                    let frame = h.enter_roots(1)?;
                    h.write_userdata_root(frame, 0, ud)?;
                    Ok(frame)
                })
                .map_err(|err| super::fault(err.to_string()))?
            };
            vm.host_context()
                .scope_state_mut::<TestUserdataHostAdapter>()
                .expect("userdata adapter installed")
                .pinned_frames
                .push((frame, ud));
            Ok(true)
        }
        "unpin_last" => {
            let (frame, ud) = vm
                .host_context()
                .scope_state_mut::<TestUserdataHostAdapter>()
                .expect("userdata adapter installed")
                .pinned_frames
                .pop()
                .expect("pinned frame before unpin_last");
            let mut host = vm.host_context();
            heap::with_heap(&mut host, |h| {
                assert!(
                    h.userdata_alive(ud),
                    "pinned userdata must still be alive immediately before unpin_last"
                );
                h.clear_root(frame, 0)?;
                h.leave_roots(frame)
            })
            .map_err(|err| super::fault(err.to_string()))?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

#[test]
fn obs4_host_pin_userdata_module_closure_and_stdlib_callback_adapted() {
    let entry = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/feature_exit/host_pin_userdata_combo/main.lua");
    let mut vm = build_bound_vm(&entry, Collection::Enabled, None, true);
    vm.host_context()
        .scope_state_mut::<TestUserdataHostAdapter>()
        .expect("userdata adapter installed")
        .on_marker = Some(handle_host_pin_marker);

    let status = Collection::run_vm(&mut vm, None)
        .unwrap_or_else(|error| panic!("obs4 run_vm failed: {error}"));
    assert_eq!(status, VmStatus::Halted, "obs4 must halt");
    let values = Collection::product_values(&mut vm)
        .unwrap_or_else(|error| panic!("obs4 product_values failed: {error}"));
    assert_eq!(
        values,
        vec![
            Value::Bool(true), // same_mod (cached require instance)
            Value::Bool(true), // phase_a_ok (arg GC + module closure + table.sort callback + sorted)
            Value::Bool(true), // phase_b_ok (dead_b collected, pinned u alive, gc_runs == 0)
            Value::Bool(true), // phase_c_ok (unpin + collect cleared weak.u, gc_runs == 1)
            Value::Float(1.0), // gc_runs after second collect (finalizer ran once)
        ]
    );

    let created = created_userdata(&mut vm);
    assert_eq!(
        created.len(),
        2,
        "must allocate pinned userdata and close-phase userdata"
    );
    let (pinned_ud, pinned_token) = created[0];
    let (live_ud, live_token) = created[1];
    assert_ne!(pinned_token, live_token);

    let (pinned_alive, live_alive) = {
        let mut host = vm.host_context();
        heap::with_heap(&mut host, |h| {
            Ok((h.userdata_alive(pinned_ud), h.userdata_alive(live_ud)))
        })
        .expect("inspect heap")
    };
    assert!(
        !pinned_alive,
        "unpinned userdata must be collected before Halt"
    );
    assert!(live_alive, "close-phase userdata must remain alive at Halt");

    let pinned_handle = ResourceHandle::from_raw(pinned_token as u64).expect("pinned handle");
    let live_handle = ResourceHandle::from_raw(live_token as u64).expect("live handle");
    assert!(
        vm.execution_scope()
            .resources()
            .validate_resource_type_key(pinned_handle, &heap::LuaUserdataResource::key())
            .is_err(),
        "collected userdata Core token must be invalidated"
    );
    assert!(
        vm.execution_scope()
            .resources()
            .validate_resource_type_key(live_handle, &heap::LuaUserdataResource::key())
            .is_ok(),
        "live userdata Core token must stay valid at Halt before close_vm"
    );
    assert_eq!(
        close_markers(&mut vm),
        vec!["pin_target_gc".to_string()],
        "only the released userdata finalizer may have run before close_vm"
    );

    let markers = close_markers_handle(&mut vm);
    let errors = Collection::close_vm_with_error_log(&mut vm).expect("explicit close_vm");
    assert!(errors.is_empty(), "unexpected finalizer errors: {errors:?}");
    assert_eq!(
        *markers.lock().expect("lock"),
        vec!["pin_target_gc".to_string(), "live_pin_close".to_string()],
        "close_vm must run the remaining live userdata finalizer"
    );
    assert!(
        vm.execution_scope()
            .resources()
            .validate_resource_type_key(live_handle, &heap::LuaUserdataResource::key())
            .is_err(),
        "close_vm must invalidate the live userdata Core token"
    );
}

#[test]
fn metered_native_userdata_finalizer_preserves_bracket_and_error_identity() {
    use std::task::{Context, Poll, Waker};
    use vm::{JitTraceTerminal, VmYieldReason};

    // Use lexical userdata bindings to keep the emitted program eligible for
    // native tracing. The scalar work callable finishes before the first
    // collection and has an uncaptured body. Return the live object to root
    // it through Halt and close.
    let source = r#"local function work(n)
  local a = 1.0
  local b = 2.0
  local c = 3.0
  local s = 0.0
  local ticks = 0.0
  local balance = 0.0
  for i = 1, n do
    a = a + 1.5
    ticks = ticks + 1.0
    balance = balance + 0.5
    b = b * 0.5 + 0.25
    c = a - b
    s = s + c
    if s > 1000.0 then
      s = s - 1000.0
    end
  end
  return a + b + c + s + ticks + balance
end
local sum = work(10000)
local callback_sum = 0
local sentinel = {}
local live = __host_new_userdata(true)
getmetatable(live).__gc = function()
  __host_record_close("close")
  error(sentinel)
end
do
  local dead = __host_new_userdata(true)
  getmetatable(dead).__gc = function()
    __host_record_close("collect-entry")
    for i = 1, 10000 do callback_sum = callback_sum + i end
    __host_record_close("collect-exit")
    error(sentinel)
  end
end
local first = collectgarbage("collect")
local second = collectgarbage("collect")
return sum, callback_sum, first, second, live, sentinel
"#;
    let path = write_scratch_lua("a3-metered-native-userdata-finalizer.lua", source);
    let mut vms = [VmYieldReason::Fuel, VmYieldReason::Epoch].map(|reason| {
        (
            reason,
            build_bound_vm(&path, Collection::Enabled, None, true),
        )
    });
    std::fs::remove_file(path).unwrap();
    for (reason, vm) in &mut vms {
        let config = *vm.jit_config();
        assert!(config.enabled);
        let mut old_live = None;
        for pass in 0..2 {
            let markers = close_markers_handle(vm);
            match *reason {
                VmYieldReason::Fuel => {
                    vm.set_fuel_check_interval(1).unwrap();
                    vm.set_fuel(12_000);
                }
                VmYieldReason::Epoch => {
                    vm.set_epoch_check_interval(12_000).unwrap();
                    vm.set_epoch_deadline(0).unwrap();
                }
                _ => unreachable!(),
            }
            let mut yields = 0;
            let mut native_pauses_before_collect = 0;
            let mut bracket_pauses = 0;
            let mut peak = 0;
            let mut native_headers = 0;
            let mut native_trace = None;
            let mut last_execs = vm.jit_native_exec_count();
            loop {
                let status = Collection::run_vm(vm, None).expect("metered collect and finalizer");
                assert_eq!(*vm.jit_config(), config);
                if status == VmStatus::Halted {
                    break;
                }
                assert_eq!(status, VmStatus::Yielded);
                assert_eq!(vm.last_yield_reason(), Some(*reason));
                yields += 1;
                assert!(
                    yields < 256,
                    "metered finalizer did not finish: {reason:?}, pass={pass}"
                );
                let live = vm.execution_scope().resources().len();
                peak = peak.max(live);
                assert!(peak < 192, "too many live resources: {peak}");
                let bracket =
                    heap::with_heap(&mut vm.host_context(), |h| Ok(h.scheduler_finalizer_open()))
                        .unwrap();
                let marks = close_markers(vm);
                if marks.is_empty() && vm.jit_native_exec_count() > last_execs {
                    let snapshot = vm.jit_snapshot();
                    if let Some(trace) = snapshot.traces.iter().find(|t| {
                        t.start_line == Some(8)
                            && t.terminal == JitTraceTerminal::LoopBack
                            && t.frame_key != u64::MAX
                            && t.executions > 0
                    }) {
                        let previous_executions = if let Some((id, executions)) = native_trace {
                            assert_eq!(trace.id, id);
                            executions
                        } else {
                            0
                        };
                        if trace.executions > previous_executions {
                            native_pauses_before_collect += 1;
                            if vm.ip() == trace.root_ip {
                                native_headers += 1;
                            }
                        }
                        native_trace = Some((trace.id, trace.executions));
                    }
                }
                if marks == ["collect-entry"] {
                    assert!(bracket, "fuel/epoch yield unwound the active finalizer");
                    bracket_pauses += 1;
                    if bracket_pauses == 1 {
                        let frames = vm.call_depth();
                        assert!(
                            Collection::close_vm(vm).is_err(),
                            "close admitted an active finalizer"
                        );
                        assert_eq!(vm.call_depth(), frames);
                        assert_eq!(vm.execution_scope().resources().len(), live);
                        assert_eq!(close_markers(vm), ["collect-entry"]);
                    }
                }
                last_execs = vm.jit_native_exec_count();
                if *reason == VmYieldReason::Fuel {
                    vm.recharge_fuel(12_000).unwrap();
                }
            }
            assert!(
                native_pauses_before_collect >= 2 && native_headers > 0,
                "expected metered native execution before collect: {reason:?}, pass={pass}, yields={yields}, native_pauses={native_pauses_before_collect}, native_headers={native_headers}, attempts={:?}",
                vm.jit_snapshot().attempts
            );
            assert!(
                bracket_pauses >= 2,
                "expected multiple pauses inside the finalizer"
            );
            assert_eq!(close_markers(vm), ["collect-entry", "collect-exit"]);
            assert!(
                !heap::with_heap(&mut vm.host_context(), |h| Ok(h.scheduler_finalizer_open()))
                    .unwrap()
            );
            let values = Collection::product_values(vm).unwrap();
            let [
                Value::Float(sum),
                Value::Float(callback_sum),
                Value::Float(first),
                Value::Float(second),
                Value::Int(live_result),
                Value::Int(sentinel_token),
            ] = values.as_slice()
            else {
                panic!("wrong terminal result: {values:?}");
            };
            assert_eq!(
                (*sum, *callback_sum, *first, *second),
                (65_390_500.5, 50_005_000.0, 0.0, 0.0)
            );
            assert_eq!(Collection::product_values(vm).unwrap(), values);
            let records = call_runtime::finalizer_error_records(vm);
            let [record] = records.as_slice() else {
                panic!("unexpected collect errors: {records:?}")
            };
            let Payload::Table { table, token } = &record.payload else {
                panic!("unexpected error payload: {:?}", record.payload)
            };
            assert_eq!(token, sentinel_token);
            let identity = call_runtime::DetachedFinalizerPayload::Table {
                slot: table.slot(),
                generation: table.generation(),
            };
            let created = created_userdata(vm);
            let [(live, live_raw), (dead, dead_raw)] = created.as_slice() else {
                panic!("wrong userdata inventory: {created:?}")
            };
            assert_eq!(live_raw, live_result);
            let dead_token = ResourceHandle::from_raw(*dead_raw as u64).unwrap();
            let live_token = ResourceHandle::from_raw(*live_raw as u64).unwrap();
            let key = heap::LuaUserdataResource::key();
            assert!(
                heap::with_heap(&mut vm.host_context(), |h| Ok(
                    !h.userdata_alive(*dead) && h.userdata_alive(*live)
                ))
                .unwrap()
            );
            let resources = vm.execution_scope().resources();
            assert!(
                resources
                    .validate_resource_type_key(dead_token, &key)
                    .is_err()
            );
            assert!(
                resources
                    .validate_resource_type_key(live_token, &key)
                    .is_ok()
            );
            assert!(
                old_live
                    .is_none_or(|old| { resources.validate_resource_type_key(old, &key).is_err() })
            );
            println!(
                "{reason:?} pass={pass}: yields={yields} native_pauses_before_collect={native_pauses_before_collect} native_headers={native_headers} trace={native_trace:?} bracket_pauses={bracket_pauses} resource_peak={peak} halted_resources={}",
                resources.len()
            );
            if pass == 0 {
                old_live = Some(live_token);
                vm.reset_for_reuse().unwrap();
                assert!(matches!(
                    vm.poll_reset_for_reuse(&mut Context::from_waker(Waker::noop())),
                    Poll::Ready(Ok(()))
                ));
                assert_eq!(vm.execution_scope().resources().len(), 0);
                assert_eq!(*markers.lock().unwrap(), ["collect-entry", "collect-exit"]);
                install(vm, Collection::Enabled).unwrap();
                vm.host_context()
                    .scope_state_or_insert_with(TestUserdataHostAdapter::default)
                    .unwrap();
            } else {
                vm.clear_fuel();
                vm.clear_epoch_deadline();
                let errors = Collection::close_vm_with_error_log(vm).expect("close of a halted VM");
                assert_eq!(errors.len(), 2);
                assert_eq!(errors[0].payload, identity);
                assert_eq!(errors[1], errors[0]);
                assert_eq!(
                    *markers.lock().unwrap(),
                    ["collect-entry", "collect-exit", "close"]
                );
                assert_eq!(vm.execution_scope().resources().len(), 0);
                assert!(
                    vm.execution_scope()
                        .resources()
                        .validate_resource_type_key(live_token, &key)
                        .is_err()
                );
                assert!(Collection::close_vm_with_error_log(vm).unwrap().is_empty());
                println!(
                    "{reason:?} pass={pass}: markers={:?} error_payload={identity:?} close_errors={} closed_resources={}",
                    *markers.lock().unwrap(),
                    errors.len(),
                    vm.execution_scope().resources().len()
                );
                assert_eq!(
                    *markers.lock().unwrap(),
                    ["collect-entry", "collect-exit", "close"]
                );
            }
        }
    }
}
