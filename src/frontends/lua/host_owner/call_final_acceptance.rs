//! Declared-call GC handoff and producer issuance rollback.
//!
//! These run inside the library owner, so the program, heap, and resource
//! TypeIds are the library's production ones.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::call_runtime::{self, GUEST_COLLECT as COLLECT, PACK_GET, PUBLISH};
use super::value_carrier::{self, TableIdentity};
use super::{Collection, install, register};
use crate::heap::{self, GuestKey, LuaTableResource, StoredField, TableRef};
use vm::resource::HostResource;
use vm::{
    JitConfig, OpCode, ResourceHandle, Value, Vm, VmError, VmStatus,
    compile_source_file_with_options,
};

fn exclusive_dir(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let root = std::env::var_os("TMPDIR")
        .map(PathBuf::from)
        .expect("TMPDIR is required");
    let dir = root.join(format!(
        "{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&dir).unwrap_or_else(|error| panic!("claim {label}: {error}"));
    dir
}

fn production_vm(name: &str, source: &str) -> Vm {
    let path = exclusive_dir("call-final").join(name);
    std::fs::write(&path, source).expect("write lua");
    let compiled = compile_source_file_with_options(
        &path,
        pd_vm_compat_frontends::strict_lua_compile_options().expect("strict options"),
    )
    .unwrap_or_else(|error| panic!("{name} compile: {error}"));
    let mut vm = Vm::new_with_jit_config(
        compiled.program.with_local_count(compiled.locals),
        JitConfig {
            enabled: false,
            ..Default::default()
        },
    );
    let mut registry = super::empty_registry_for_test();
    register(&mut registry).expect("owner register");
    registry
        .bind_vm_cached(&mut vm)
        .unwrap_or_else(|error| panic!("{name} bind: {error}"));
    install(&mut vm, Collection::Enabled).expect("owner install");
    vm
}

fn at_call(vm: &Vm, name: &str) -> bool {
    let code = &vm.program().code;
    let ip = vm.ip();
    if OpCode::try_from(code[ip]).ok() != Some(OpCode::Call) {
        return false;
    }
    let next = ip + 1 + OpCode::Call.operand_len();
    let operand = &code[ip + 1..next];
    if operand.len() < 2 {
        return false;
    }
    let import = u16::from_le_bytes([operand[0], operand[1]]);
    vm.program()
        .imports
        .get(usize::from(import))
        .is_some_and(|item| item.name == name)
}

fn step_before(vm: &mut Vm, name: &str) {
    for _ in 0..200_000 {
        if at_call(vm, name) {
            return;
        }
        vm.set_fuel(1);
        match vm.run() {
            Ok(VmStatus::Yielded) => continue,
            Ok(VmStatus::Halted) => panic!("halted before {name} at ip {}", vm.ip()),
            other => panic!("step toward {name} ended {other:?} at ip {}", vm.ip()),
        }
    }
    panic!("did not reach {name}");
}

fn closure_holding(vm: &mut Vm, table: TableRef) -> Option<heap::ClosureRef> {
    for raw in ints_of(vm) {
        let Some(closure) = value_carrier::closure_of(vm, raw) else {
            continue;
        };
        let holds = heap::with_heap(&mut vm.host_context(), |heap| {
            if heap.read_upvalue(closure).ok() == Some(table) {
                return Ok(true);
            }
            let env = heap.closure_env(closure)?;
            for index in 0..8 {
                let Ok(cell) = heap.env_cell(env, index) else {
                    continue;
                };
                if heap.current_table(cell).ok().flatten() == Some(table) {
                    return Ok(true);
                }
            }
            Ok(false)
        });
        if holds.unwrap_or(false) {
            return Some(closure);
        }
    }
    None
}

fn captured_table(vm: &mut Vm, closure: heap::ClosureRef) -> Option<TableRef> {
    heap::with_heap(&mut vm.host_context(), |heap| {
        if let Ok(table) = heap.read_upvalue(closure) {
            return Ok(Some(table));
        }
        let env = heap.closure_env(closure)?;
        for index in 0..8 {
            let Ok(cell) = heap.env_cell(env, index) else {
                continue;
            };
            if let Some(table) = heap.current_table(cell)? {
                return Ok(Some(table));
            }
        }
        Ok(None)
    })
    .ok()
    .flatten()
}

fn table_alive(vm: &mut Vm, table: TableRef) -> bool {
    heap::with_heap(&mut vm.host_context(), |heap| Ok(heap.alive(table))).unwrap_or(false)
}

fn step_call(vm: &mut Vm) {
    vm.set_fuel(1);
    match vm.run() {
        Ok(VmStatus::Yielded) | Err(VmError::OutOfFuel { .. }) => {}
        other => panic!("stepping one call ended {other:?}"),
    }
}

fn ints_of(vm: &Vm) -> Vec<i64> {
    vm.stack()
        .iter()
        .chain(vm.locals().iter())
        .filter_map(|value| match value {
            Value::Int(raw) if *raw > 0 => Some(*raw),
            _ => None,
        })
        .collect()
}

fn visible_tables(vm: &mut Vm) -> Vec<TableIdentity> {
    let mut found = Vec::new();
    for raw in ints_of(vm) {
        if let Some(table) = value_carrier::table_identity(vm, raw) {
            found.push(table);
        }
        if let Some(tables) = call_runtime::pack_tables(vm, raw) {
            found.extend(tables);
        }
    }
    found
}

fn collections(vm: &mut Vm) -> u32 {
    super::snapshot(vm).0.collections
}

fn graph(vm: &mut Vm) -> (u32, u32, u32) {
    let (stats, _, _) = super::snapshot(vm);
    (stats.live_nodes, stats.live_edges, stats.live_roots)
}

fn tag_of(vm: &mut Vm, table: TableRef) -> Result<f64, String> {
    numeric_field_of(vm, table, b"tag")
}

fn numeric_field_of(vm: &mut Vm, table: TableRef, name: &[u8]) -> Result<f64, String> {
    let field = heap::with_heap(&mut vm.host_context(), |heap| {
        heap.read_guest(table, &GuestKey::Bytes(name.to_vec()))
    })
    .map_err(|error| error.to_string())?;
    match field {
        StoredField::Scalar(Value::Float(number)) => Ok(number),
        StoredField::Scalar(Value::Int(number)) => Ok(number as f64),
        other => Err(format!(
            "{} field is {other:?}",
            String::from_utf8_lossy(name)
        )),
    }
}

fn child_table_identity(vm: &mut Vm, parent: TableRef) -> Option<TableIdentity> {
    heap::with_heap(&mut vm.host_context(), |heap| {
        let StoredField::Table(table) =
            heap.read_guest(parent, &GuestKey::Bytes(b"child".to_vec()))?
        else {
            return Ok(None);
        };
        let raw = heap.bound_token(table)?;
        let token = i64::try_from(raw).expect("child table token fits i64");
        Ok(Some(TableIdentity {
            table,
            token,
            generation: table.generation(),
        }))
    })
    .ok()
    .flatten()
}

fn token_open(vm: &mut Vm, token: i64) -> bool {
    let Ok(handle) = ResourceHandle::from_raw(token as u64) else {
        return false;
    };
    let key = LuaTableResource::resource_type_key().expect("table key");
    vm.execution_scope()
        .resources()
        .validate_resource_type_key(handle, &key)
        .is_ok()
}

struct Filler;

impl HostResource for Filler {
    fn resource_type_key() -> Option<vm::ResourceTypeKey> {
        Some(vm::ResourceTypeKey::new("lua.call.acceptance.filler").expect("filler key"))
    }
}

fn fill_until_full(vm: &mut Vm) -> Vec<u64> {
    let mut raws = Vec::new();
    loop {
        match vm.execution_scope().push_resource(Filler) {
            Ok(created) => raws.push(created.handle().raw()),
            Err(_) => break,
        }
    }
    assert!(!raws.is_empty(), "resource table was already full");
    raws
}

fn filler_open(vm: &mut Vm, raw: u64) -> bool {
    let Ok(handle) = ResourceHandle::from_raw(raw) else {
        return false;
    };
    let key = Filler::resource_type_key().expect("filler key");
    vm.execution_scope()
        .resources()
        .validate_resource_type_key(handle, &key)
        .is_ok()
}

fn refuse_producer(name: &str, source: &str, host: &str) {
    let mut vm = production_vm(name, source);
    step_before(&mut vm, host);
    heap::scheduler_collect_production(&mut vm.host_context()).expect("settle before refusal");
    let before = graph(&mut vm);
    let leases = super::table_runtime::lease_total(&mut vm);
    let fillers = fill_until_full(&mut vm);
    vm.set_fuel(8);
    let mut refusal = None;
    for _ in 0..16 {
        match vm.run() {
            Err(error) => {
                refusal = Some(error);
                break;
            }
            Ok(VmStatus::Yielded) => vm.set_fuel(8),
            Ok(VmStatus::Halted) => panic!("{name} halted instead of refusing issuance"),
            other => panic!("{name} producer step ended {other:?}"),
        }
    }
    let error = refusal.expect("a full native table must refuse the producer");
    let text = error.to_string();
    assert!(
        text.contains("resource_limit_exceeded"),
        "{name} refusal was not native issuance failure: {error:?}"
    );
    assert_eq!(graph(&mut vm), before, "{name} left a node, edge, or root");
    assert_eq!(
        super::table_runtime::lease_total(&mut vm),
        leases,
        "{name} left a hold"
    );
    assert!(
        fillers.iter().all(|raw| filler_open(&mut vm, *raw)),
        "{name} disturbed unrelated fillers"
    );
    assert!(
        !super::table_runtime::has_pending_issue(&mut vm),
        "{name} left a stale PendingIssue behind"
    );
}

#[test]
fn anonymous_arg_survives_collect_with_only_pack_ownership() {
    let mut vm = production_vm(
        "later-arg.lua",
        "local function later(...)\n  collectgarbage(\"collect\")\n  return ...\nend\nreturn later({ tag = 11 })\n",
    );
    step_before(&mut vm, COLLECT);
    let before = collections(&mut vm);
    let tables = visible_tables(&mut vm);
    let original = tables
        .iter()
        .find(|table| tag_of(&mut vm, table.table).ok() == Some(11.0))
        .copied()
        .unwrap_or_else(|| panic!("anonymous table was not visible in the pack, saw {tables:?}"));
    let in_pack = ints_of(&vm).iter().any(|raw| {
        call_runtime::pack_tables(&mut vm, *raw)
            .is_some_and(|tables| tables.iter().any(|table| table.token == original.token))
    });
    assert!(in_pack, "the earlier arg must be owned by the pack");
    step_call(&mut vm);
    assert!(
        collections(&mut vm) > before,
        "collect did not increment the private collection counter"
    );
    assert_eq!(original.generation, original.table.generation());
    assert_eq!(tag_of(&mut vm, original.table).expect("content"), 11.0);
    assert!(token_open(&mut vm, original.token), "original token closed");
    vm.set_fuel(u64::MAX);
    assert_eq!(vm.run().expect("finish"), VmStatus::Halted);
    let product = Collection::product_values(&mut vm).expect("product");
    assert_eq!(product, vec![Value::Int(original.token)]);
}

#[test]
fn returned_closure_keeps_captured_table_after_source_owner_is_cleared() {
    let mut vm = production_vm(
        "captured.lua",
        "local src = { tag = 19 }\nlocal function seal()\n  local captured = src\n  return function()\n    return captured.tag\n  end\nend\nlocal f = seal()\nsrc = nil\ncollectgarbage(\"collect\")\nreturn f()\n",
    );
    let mut table = None;
    for _ in 0..200_000 {
        if table.is_none() {
            table = visible_tables(&mut vm)
                .into_iter()
                .find(|item| tag_of(&mut vm, item.table).ok() == Some(19.0));
        }
        if at_call(&vm, COLLECT) {
            break;
        }
        vm.set_fuel(1);
        match vm.run() {
            Ok(VmStatus::Yielded) => continue,
            other => panic!("step toward capture ended {other:?}"),
        }
    }
    let table = table.expect("source table was never visible");
    let closure = closure_holding(&mut vm, table.table)
        .expect("returned closure never exposed the captured table");
    assert!(
        !visible_tables(&mut vm)
            .iter()
            .any(|item| item.token == table.token),
        "the cleared source local still exposes the table shell"
    );
    let held = captured_table(&mut vm, closure).expect("capture unreadable at collect");
    assert_eq!(held, table.table);
    let before = collections(&mut vm);
    let generation = table.generation;
    step_call(&mut vm);
    assert!(
        collections(&mut vm) > before,
        "collect counter did not move"
    );
    assert_eq!(table.table.generation(), generation);
    assert_eq!(
        captured_table(&mut vm, closure).expect("capture lost by collect"),
        table.table
    );
    assert_eq!(
        tag_of(&mut vm, table.table).expect("captured content"),
        19.0
    );
    vm.set_fuel(u64::MAX);
    assert_eq!(vm.run().expect("finish"), VmStatus::Halted);
    let product = Collection::product_values(&mut vm).expect("product");
    assert_eq!(product, vec![Value::Float(19.0)]);
}

#[test]
fn xpcall_table_error_keeps_identity_across_handler_collect() {
    let mut vm = production_vm(
        "error-table.lua",
        "local err = { tag = 7 }\nlocal function handler(e)\n  collectgarbage(\"collect\")\n  return e\nend\nreturn xpcall(function()\n  error(err)\nend, handler)\n",
    );
    step_before(&mut vm, COLLECT);
    let before = collections(&mut vm);
    let original = visible_tables(&mut vm)
        .into_iter()
        .find(|table| tag_of(&mut vm, table.table).ok() == Some(7.0))
        .expect("handler did not receive the original table");
    step_call(&mut vm);
    assert!(
        collections(&mut vm) > before,
        "collect counter did not move"
    );
    assert_eq!(original.table.generation(), original.generation);
    assert_eq!(tag_of(&mut vm, original.table).expect("error content"), 7.0);
    assert!(token_open(&mut vm, original.token));
    vm.set_fuel(u64::MAX);
    assert_eq!(vm.run().expect("finish"), VmStatus::Halted);
    let product = Collection::product_values(&mut vm).expect("product");
    assert_eq!(
        product,
        vec![Value::Bool(false), Value::Int(original.token)],
        "xpcall result is not the original error object"
    );
}

#[test]
fn unreferenced_table_is_collected_and_live_control_is_not() {
    let mut vm = production_vm(
        "omit.lua",
        "local live = { tag = 5 }\nlocal function drop()\n  local doomed = { tag = 3 }\n  doomed = nil\n  collectgarbage(\"collect\")\n  return live.tag\nend\nreturn drop()\n",
    );
    let mut live = None;
    let mut doomed = None;
    for _ in 0..200_000 {
        for table in visible_tables(&mut vm) {
            match tag_of(&mut vm, table.table).ok() {
                Some(5.0) if live.is_none() => live = Some(table),
                Some(3.0) if doomed.is_none() => doomed = Some(table),
                _ => {}
            }
        }
        if at_call(&vm, COLLECT) {
            break;
        }
        vm.set_fuel(1);
        match vm.run() {
            Ok(VmStatus::Yielded) => continue,
            other => panic!("step toward omit collect ended {other:?}"),
        }
    }
    let live = live.expect("live control was never visible");
    let doomed = doomed.expect("omit control was never visible");
    assert!(
        !visible_tables(&mut vm)
            .iter()
            .any(|table| table.token == doomed.token),
        "the niled local still exposes the omit control"
    );
    let before = collections(&mut vm);
    step_call(&mut vm);
    assert!(
        collections(&mut vm) > before,
        "halt alone is not a collection"
    );
    assert!(
        !table_alive(&mut vm, doomed.table),
        "unreferenced table survived collection"
    );
    assert!(
        table_alive(&mut vm, live.table),
        "live control was collected"
    );
    assert_eq!(tag_of(&mut vm, live.table).expect("live content"), 5.0);
    assert_eq!(live.table.generation(), live.generation);
    vm.set_fuel(u64::MAX);
    assert_eq!(vm.run().expect("finish"), VmStatus::Halted);
    assert_eq!(
        Collection::product_values(&mut vm).expect("product"),
        vec![Value::Float(5.0)]
    );
}

#[test]
fn env_publish_completion_and_copy_roll_back_failed_native_issuance() {
    refuse_producer(
        "env.lua",
        "return function() return 1 end\n",
        call_runtime::ENV_NEW,
    );
    refuse_producer("publish.lua", "return function() return 1 end\n", PUBLISH);
    refuse_producer("ok-pack.lua", "return { tag = 1 }\n", call_runtime::OK_PACK);
    refuse_producer(
        "fail-one.lua",
        "error({ tag = 1 })\n",
        call_runtime::FAIL_ONE,
    );
    refuse_producer(
        "pack-get.lua",
        "local function f(a) return a end\nreturn f({ tag = 1 })\n",
        PACK_GET,
    );
}

#[test]
fn guest_get_and_resolve_guest_roll_back_and_isolate_pending_issue() {
    // guest_get returning a table rolls back its direct retain on native resource exhaustion
    refuse_producer(
        "guest-get-table.lua",
        "local t = { inner = { tag = 7 } }\nreturn t.inner\n",
        call_runtime::GUEST_GET,
    );
    // resolve_guest resolving a callable table/closure rolls back its closure retain on exhaustion
    refuse_producer(
        "resolve-guest.lua",
        "local function f() return 1 end\nreturn f()\n",
        call_runtime::RESOLVE_GUEST,
    );
    // PendingIssue isolation: a successful guest_get returning a table must NOT leave PendingIssue
    // so a subsequent unrelated value_carrier shell failure cannot undo the table hold.
    let mut vm = production_vm(
        "guest-get-pending-isolation.lua",
        "local t = { inner = { tag = 9 } }\nlocal x = t.inner\nlocal y = 123\nreturn x, y\n",
    );
    step_before(&mut vm, call_runtime::GUEST_GET);
    step_call(&mut vm);
    assert!(
        !super::table_runtime::has_pending_issue(&mut vm),
        "guest_get left PendingIssue::Alias after returning a table"
    );
    step_before(&mut vm, value_carrier::NUMBER);
    let before = graph(&mut vm);
    let leases = super::table_runtime::lease_total(&mut vm);
    let fillers = fill_until_full(&mut vm);
    vm.set_fuel(8);
    let mut refusal = None;
    for _ in 0..16 {
        match vm.run() {
            Err(error) => {
                refusal = Some(error);
                break;
            }
            Ok(VmStatus::Yielded) => vm.set_fuel(8),
            other => panic!("unrelated number step ended {other:?}"),
        }
    }
    let error = refusal.expect("full native table must refuse unrelated number shell");
    assert!(error.to_string().contains("resource_limit_exceeded"));
    assert_eq!(
        graph(&mut vm),
        before,
        "unrelated shell failure mutated heap graph"
    );
    assert_eq!(
        super::table_runtime::lease_total(&mut vm),
        leases,
        "unrelated shell failure released guest_get table lease via stale PendingIssue"
    );
    assert!(fillers.iter().all(|raw| filler_open(&mut vm, *raw)));
}

#[test]
fn repeated_caught_nested_errors_keep_vm_resources_bounded() {
    let mut vm = production_vm(
        "caught-nested-bounded.lua",
        "local function ok() return 1 end\nlocal function boom(tag) error(tag) end\nlocal function take(a, b) return a, b end\nlocal caught = 0\nfor i = 1, 200 do\n  local ok1, e1 = pcall(function() return take(boom('first'), ok()) end)\n  assert(not ok1 and e1 == 'first')\n  local ok2, e2 = pcall(function() return take(ok(), boom('second')) end)\n  assert(not ok2 and e2 == 'second')\n  local ok3, e3 = pcall(function() return { 1, boom('table') } end)\n  assert(not ok3 and e3 == 'table')\n  local ok4, e4 = pcall(function() local a, b = ok(), boom('local') return a, b end)\n  assert(not ok4 and e4 == 'local')\n  caught = caught + 4\nend\nreturn caught\n",
    );
    let mut max_resources = 0usize;
    loop {
        vm.set_fuel(2000);
        match vm.run().expect("loop step") {
            VmStatus::Yielded => {
                let count = vm.execution_scope().resources().len();
                if count > max_resources {
                    max_resources = count;
                }
                assert!(
                    count < 256,
                    "caught nested errors leaked live resources while VM continued: {count}"
                );
            }
            VmStatus::Halted => break,
            other => panic!("unexpected status {other:?}"),
        }
    }
    assert!(max_resources > 0);
    let product = Collection::product_values(&mut vm).expect("product");
    assert_eq!(product, vec![Value::Float(800.0)]);
}

fn step_to_collect_tracking(vm: &mut Vm, targets: &[f64], found: &mut Vec<Option<TableIdentity>>) {
    for _ in 0..400_000 {
        for table in visible_tables(vm) {
            if let Ok(tag) = tag_of(vm, table.table) {
                for (slot, want) in targets.iter().enumerate() {
                    if found[slot].is_none() && tag == *want {
                        found[slot] = Some(table);
                    }
                }
            }
        }
        if at_call(vm, COLLECT) {
            return;
        }
        vm.set_fuel(1);
        match vm.run() {
            Ok(VmStatus::Yielded) => continue,
            other => panic!("step toward collect ended {other:?}"),
        }
    }
    panic!("did not reach collect");
}

#[test]
fn weak_later_arg_collect_preserves_pack_arg_and_clears_orphan_and_control() {
    let source = concat!(
        "local weak = setmetatable({}, { __mode = \"v\" })\n",
        "local function positive()\n",
        "  local obj = { tag = 11, child = { n = 3 } }\n",
        "  weak.held = obj\n",
        "  weak.child = obj.child\n",
        "  local orphan = { tag = 99 }\n",
        "  weak.orphan = orphan\n",
        "  orphan = nil\n",
        "  local survived = false\n",
        "  local orphan_gone = false\n",
        "  local function callee(first, mark)\n",
        "    local same = first == weak.held and first.tag == 11 and first.child.n == 3 and first.child == weak.child\n",
        "    return same, survived, orphan_gone, mark\n",
        "  end\n",
        "  local function later()\n",
        "    obj = nil\n",
        "    collectgarbage(\"collect\")\n",
        "    collectgarbage(\"collect\")\n",
        "    survived = weak.held ~= nil and weak.child ~= nil\n",
        "    orphan_gone = weak.orphan == nil\n",
        "    return 5\n",
        "  end\n",
        "  return callee(obj, later())\n",
        "end\n",
        "local same, survived, orphan_gone, mark = positive()\n",
        "assert(same == true and survived == true and orphan_gone == true and mark == 5)\n",
        "local function control()\n",
        "  local obj = { tag = 12, child = { n = 3 } }\n",
        "  weak.ctrl = obj\n",
        "  weak.ctrl_child = obj.child\n",
        "  local orphan = { tag = 98 }\n",
        "  weak.ctrl_orphan = orphan\n",
        "  orphan = nil\n",
        "  obj = nil\n",
        "  collectgarbage(\"collect\")\n",
        "  collectgarbage(\"collect\")\n",
        "  return weak.ctrl == nil, weak.ctrl_child == nil, weak.ctrl_orphan == nil\n",
        "end\n",
        "local ctrl_gone, ctrl_child_gone, ctrl_orphan_gone = control()\n",
        "assert(ctrl_gone == true and ctrl_child_gone == true and ctrl_orphan_gone == true)\n",
        "assert(weak.held == nil and weak.child == nil)\n",
        "return same, survived, orphan_gone, mark, ctrl_gone, ctrl_child_gone, ctrl_orphan_gone\n",
    );
    let mut vm = production_vm("weak-later-arg.lua", source);
    let mut found = vec![None; 4];
    step_to_collect_tracking(&mut vm, &[11.0, 99.0, 12.0, 98.0], &mut found);
    let obj = found[0].expect("obj table visible");
    let orphan = found[1].expect("orphan table visible");
    let child = child_table_identity(&mut vm, obj.table).expect("obj child table visible");
    assert_eq!(
        numeric_field_of(&mut vm, child.table, b"n").expect("child.n before hold collect"),
        3.0
    );
    let before_stats = super::snapshot(&mut vm);
    let orphan_leases_before = super::table_runtime::table_lease_count(&mut vm, orphan.table);
    step_call(&mut vm);
    let after_stats = super::snapshot(&mut vm);
    assert!(
        after_stats.0.collections > before_stats.0.collections,
        "collect did not run: before={} after={}",
        before_stats.0.collections,
        after_stats.0.collections
    );
    assert_eq!(
        orphan_leases_before, 0,
        "orphan still had host lease before collect"
    );
    assert!(
        after_stats.1.weak_mode_bytes > before_stats.1.weak_mode_bytes,
        "__mode was not parsed as weak mode: weak_mode_bytes={} weak_values_cleared={} orphan_alive={} orphan_leases={}",
        after_stats.1.weak_mode_bytes,
        after_stats.1.weak_values_cleared,
        table_alive(&mut vm, orphan.table),
        super::table_runtime::table_lease_count(&mut vm, orphan.table)
    );
    assert!(
        after_stats.1.weak_values_cleared > before_stats.1.weak_values_cleared,
        "weak value entry was not cleared"
    );
    assert!(
        !table_alive(&mut vm, orphan.table),
        "orphan survived collect"
    );
    assert!(
        !token_open(&mut vm, orphan.token),
        "orphan token stayed open"
    );
    assert!(
        table_alive(&mut vm, obj.table),
        "pending arg obj was collected"
    );
    assert!(token_open(&mut vm, obj.token), "pending arg token closed");
    assert_eq!(obj.table.generation(), obj.generation);
    assert_eq!(
        tag_of(&mut vm, obj.table).expect("obj.tag after hold collect"),
        11.0
    );
    assert!(
        table_alive(&mut vm, child.table),
        "pending arg child was collected"
    );
    assert!(
        token_open(&mut vm, child.token),
        "pending arg child token closed"
    );
    assert_eq!(child.table.generation(), child.generation);
    assert_eq!(
        numeric_field_of(&mut vm, child.table, b"n").expect("child.n after hold collect"),
        3.0
    );

    // Step past second collect in positive(), then to first collect in control()
    step_before(&mut vm, COLLECT);
    step_call(&mut vm);
    step_to_collect_tracking(&mut vm, &[11.0, 99.0, 12.0, 98.0], &mut found);
    let ctrl = found[2].expect("control obj visible");
    let ctrl_orphan = found[3].expect("control orphan visible");
    assert_eq!(
        super::table_runtime::table_lease_count(&mut vm, obj.table),
        0,
        "released arg obj still had host lease before control collect"
    );
    assert_eq!(
        super::table_runtime::table_lease_count(&mut vm, child.table),
        0,
        "released arg child still had host lease before control collect"
    );
    assert_eq!(
        super::table_runtime::table_lease_count(&mut vm, ctrl.table),
        0
    );
    assert_eq!(
        super::table_runtime::table_lease_count(&mut vm, ctrl_orphan.table),
        0
    );
    let ctrl_before = super::snapshot(&mut vm);
    step_call(&mut vm);
    let ctrl_after = super::snapshot(&mut vm);
    assert!(ctrl_after.0.collections > ctrl_before.0.collections);
    assert!(
        ctrl_after.1.weak_values_cleared > ctrl_before.1.weak_values_cleared,
        "weak value entries were not cleared during release/control collect"
    );
    assert!(
        !table_alive(&mut vm, obj.table),
        "released arg obj survived collect after call returned"
    );
    assert!(
        !token_open(&mut vm, obj.token),
        "released arg obj token stayed open after collect"
    );
    assert!(
        !table_alive(&mut vm, child.table),
        "released arg child survived collect after call returned"
    );
    assert!(
        !token_open(&mut vm, child.token),
        "released arg child token stayed open after collect"
    );
    assert!(
        !table_alive(&mut vm, ctrl.table),
        "control obj survived collect"
    );
    assert!(
        !token_open(&mut vm, ctrl.token),
        "control token stayed open"
    );
    assert!(
        !table_alive(&mut vm, ctrl_orphan.table),
        "control orphan survived collect"
    );
    assert!(
        !token_open(&mut vm, ctrl_orphan.token),
        "control orphan token stayed open"
    );

    vm.set_fuel(u64::MAX);
    assert_eq!(vm.run().expect("finish"), VmStatus::Halted);
    assert_eq!(
        Collection::product_values(&mut vm).expect("product"),
        vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Float(5.0),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
        ]
    );
}

#[test]
fn weak_call_receiver_collect_preserves_receiver_and_clears_orphan_and_control() {
    let source = concat!(
        "local weak = setmetatable({}, { __mode = \"v\" })\n",
        "local function positive()\n",
        "  local obj = { tag = 7, child = { n = 1 } }\n",
        "  weak.recv = obj\n",
        "  weak.child = obj.child\n",
        "  local orphan = { tag = 3 }\n",
        "  weak.orphan = orphan\n",
        "  orphan = nil\n",
        "  local survived = false\n",
        "  local orphan_gone = false\n",
        "  setmetatable(obj, {\n",
        "    __call = function(self, mark)\n",
        "      local same = self == weak.recv and self.tag == 7 and self.child == weak.child and self.child.n == 1\n",
        "      return same, survived, orphan_gone, mark\n",
        "    end,\n",
        "  })\n",
        "  local function later()\n",
        "    obj = nil\n",
        "    collectgarbage(\"collect\")\n",
        "    collectgarbage(\"collect\")\n",
        "    survived = weak.recv ~= nil and weak.child ~= nil\n",
        "    orphan_gone = weak.orphan == nil\n",
        "    return 4\n",
        "  end\n",
        "  return obj(later())\n",
        "end\n",
        "local same, survived, orphan_gone, mark = positive()\n",
        "assert(same == true and survived == true and orphan_gone == true and mark == 4)\n",
        "local function control()\n",
        "  local obj = { tag = 8, child = { n = 1 } }\n",
        "  weak.ctrl = obj\n",
        "  weak.ctrl_child = obj.child\n",
        "  local orphan = { tag = 5 }\n",
        "  weak.ctrl_orphan = orphan\n",
        "  orphan = nil\n",
        "  obj = nil\n",
        "  collectgarbage(\"collect\")\n",
        "  collectgarbage(\"collect\")\n",
        "  return weak.ctrl == nil, weak.ctrl_child == nil, weak.ctrl_orphan == nil\n",
        "end\n",
        "local ctrl_gone, ctrl_child_gone, ctrl_orphan_gone = control()\n",
        "assert(ctrl_gone == true and ctrl_child_gone == true and ctrl_orphan_gone == true)\n",
        "assert(weak.recv == nil and weak.child == nil)\n",
        "return same, survived, orphan_gone, mark, ctrl_gone, ctrl_child_gone, ctrl_orphan_gone\n",
    );
    let mut vm = production_vm("weak-receiver.lua", source);
    let mut found = vec![None; 4];
    step_to_collect_tracking(&mut vm, &[7.0, 3.0, 8.0, 5.0], &mut found);
    let recv = found[0].expect("receiver obj visible");
    let orphan = found[1].expect("orphan visible");
    let child = child_table_identity(&mut vm, recv.table).expect("receiver child table visible");
    assert_eq!(
        numeric_field_of(&mut vm, child.table, b"n").expect("receiver child.n before hold collect"),
        1.0
    );
    assert_eq!(
        super::table_runtime::table_lease_count(&mut vm, orphan.table),
        0
    );
    let before = super::snapshot(&mut vm);
    step_call(&mut vm);
    let after = super::snapshot(&mut vm);
    assert!(after.0.collections > before.0.collections);
    assert!(after.1.weak_mode_bytes > before.1.weak_mode_bytes);
    assert!(after.1.weak_values_cleared > before.1.weak_values_cleared);
    assert!(!table_alive(&mut vm, orphan.table));
    assert!(!token_open(&mut vm, orphan.token));
    assert!(table_alive(&mut vm, recv.table));
    assert!(token_open(&mut vm, recv.token));
    assert_eq!(recv.table.generation(), recv.generation);
    assert_eq!(
        tag_of(&mut vm, recv.table).expect("recv.tag after hold collect"),
        7.0
    );
    assert!(
        table_alive(&mut vm, child.table),
        "pending receiver child was collected"
    );
    assert!(
        token_open(&mut vm, child.token),
        "pending receiver child token closed"
    );
    assert_eq!(child.table.generation(), child.generation);
    assert_eq!(
        numeric_field_of(&mut vm, child.table, b"n").expect("receiver child.n after hold collect"),
        1.0
    );

    step_before(&mut vm, COLLECT);
    step_call(&mut vm);
    step_to_collect_tracking(&mut vm, &[7.0, 3.0, 8.0, 5.0], &mut found);
    let ctrl = found[2].expect("ctrl visible");
    let ctrl_orphan = found[3].expect("ctrl orphan visible");
    assert_eq!(
        super::table_runtime::table_lease_count(&mut vm, recv.table),
        0,
        "released receiver still had host lease before control collect"
    );
    assert_eq!(
        super::table_runtime::table_lease_count(&mut vm, child.table),
        0,
        "released receiver child still had host lease before control collect"
    );
    assert_eq!(
        super::table_runtime::table_lease_count(&mut vm, ctrl.table),
        0
    );
    assert_eq!(
        super::table_runtime::table_lease_count(&mut vm, ctrl_orphan.table),
        0
    );
    let ctrl_before = super::snapshot(&mut vm);
    step_call(&mut vm);
    let ctrl_after = super::snapshot(&mut vm);
    assert!(ctrl_after.0.collections > ctrl_before.0.collections);
    assert!(
        ctrl_after.1.weak_values_cleared > ctrl_before.1.weak_values_cleared,
        "weak value entries were not cleared during release/control collect"
    );
    assert!(
        !table_alive(&mut vm, recv.table),
        "released receiver survived collect after call returned"
    );
    assert!(
        !token_open(&mut vm, recv.token),
        "released receiver token stayed open after collect"
    );
    assert!(
        !table_alive(&mut vm, child.table),
        "released receiver child survived collect after call returned"
    );
    assert!(
        !token_open(&mut vm, child.token),
        "released receiver child token stayed open after collect"
    );
    assert!(
        !table_alive(&mut vm, ctrl.table),
        "control obj survived collect"
    );
    assert!(
        !token_open(&mut vm, ctrl.token),
        "control token stayed open"
    );
    assert!(
        !table_alive(&mut vm, ctrl_orphan.table),
        "control orphan survived collect"
    );
    assert!(
        !token_open(&mut vm, ctrl_orphan.token),
        "control orphan token stayed open"
    );

    vm.set_fuel(u64::MAX);
    assert_eq!(vm.run().expect("finish"), VmStatus::Halted);
    assert_eq!(
        Collection::product_values(&mut vm).expect("product"),
        vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Float(4.0),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
        ]
    );
}

#[test]
fn weak_returned_closure_hold_then_release_clears_captured_table() {
    let source = concat!(
        "local weak = setmetatable({}, { __mode = \"v\" })\n",
        "local function make()\n",
        "  local t = { tag = 4, child = { n = 8 } }\n",
        "  weak.cap = t\n",
        "  weak.child = t.child\n",
        "  return function()\n",
        "    return t.tag, t.child.n, t == weak.cap, t.child == weak.child\n",
        "  end\n",
        "end\n",
        "local get = make()\n",
        "collectgarbage(\"collect\")\n",
        "collectgarbage(\"collect\")\n",
        "local tag, n, same, child_same = get()\n",
        "local alive = weak.cap ~= nil and weak.child ~= nil\n",
        "get = nil\n",
        "collectgarbage(\"collect\")\n",
        "collectgarbage(\"collect\")\n",
        "local gone = weak.cap == nil and weak.child == nil\n",
        "assert(tag == 4 and n == 8 and same == true and child_same == true)\n",
        "assert(alive == true and gone == true)\n",
        "return tag, n, same, child_same, alive, gone\n",
    );
    let mut vm = production_vm("weak-returned-closure.lua", source);
    let mut found = vec![None; 1];
    step_to_collect_tracking(&mut vm, &[4.0], &mut found);
    let cap = found[0].expect("captured table visible");
    // Hold phase: closure keeps cap alive across collect
    let hold_before = super::snapshot(&mut vm);
    step_call(&mut vm);
    let hold_after = super::snapshot(&mut vm);
    assert!(hold_after.0.collections > hold_before.0.collections);
    assert!(hold_after.1.weak_mode_bytes > hold_before.1.weak_mode_bytes);
    assert!(table_alive(&mut vm, cap.table));
    assert!(token_open(&mut vm, cap.token));
    assert_eq!(cap.table.generation(), cap.generation);

    // Skip second collect in hold phase, step to first collect in release phase (after get = nil)
    step_before(&mut vm, COLLECT);
    step_call(&mut vm);
    step_before(&mut vm, COLLECT);
    assert_eq!(
        super::table_runtime::table_lease_count(&mut vm, cap.table),
        0,
        "captured table still has host lease after get = nil"
    );
    let rel_before = super::snapshot(&mut vm);
    step_call(&mut vm);
    let rel_after = super::snapshot(&mut vm);
    assert!(rel_after.0.collections > rel_before.0.collections);
    assert!(rel_after.1.weak_values_cleared > rel_before.1.weak_values_cleared);
    assert!(
        !table_alive(&mut vm, cap.table),
        "captured table survived after get = nil"
    );
    assert!(
        !token_open(&mut vm, cap.token),
        "captured table token stayed open"
    );

    vm.set_fuel(u64::MAX);
    assert_eq!(vm.run().expect("finish"), VmStatus::Halted);
    assert_eq!(
        Collection::product_values(&mut vm).expect("product"),
        vec![
            Value::Float(4.0),
            Value::Float(8.0),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
        ]
    );
}

#[test]
fn weak_protected_error_table_hold_then_release_clears_error_and_orphan() {
    let source = concat!(
        "local weak = setmetatable({}, { __mode = \"v\" })\n",
        "local err = { tag = 6, child = { n = 2 } }\n",
        "weak.err = err\n",
        "weak.child = err.child\n",
        "local orphan = { tag = 1 }\n",
        "weak.orphan = orphan\n",
        "orphan = nil\n",
        "local ok, got = pcall(function()\n",
        "  local payload = err\n",
        "  err = nil\n",
        "  error(payload)\n",
        "end)\n",
        "local same = ok == false and got == weak.err and got.tag == 6 and got.child == weak.child and got.child.n == 2\n",
        "local ty = type(got)\n",
        "collectgarbage(\"collect\")\n",
        "collectgarbage(\"collect\")\n",
        "local orphan_gone = weak.orphan == nil\n",
        "local held = weak.err ~= nil and weak.child ~= nil and got.child.n == 2\n",
        "got = nil\n",
        "collectgarbage(\"collect\")\n",
        "collectgarbage(\"collect\")\n",
        "local released = weak.err == nil and weak.child == nil\n",
        "assert(same == true and ty == \"table\" and orphan_gone == true and held == true and released == true)\n",
        "return same, ty, orphan_gone, held, released\n",
    );
    let mut vm = production_vm("weak-protected-error.lua", source);
    let mut found = vec![None; 2];
    step_to_collect_tracking(&mut vm, &[6.0, 1.0], &mut found);
    let err = found[0].expect("err table visible");
    let orphan = found[1].expect("orphan table visible");
    // Hold phase: got holds err; orphan has no strong owner
    assert_eq!(
        super::table_runtime::table_lease_count(&mut vm, orphan.table),
        0
    );
    let hold_before = super::snapshot(&mut vm);
    step_call(&mut vm);
    let hold_after = super::snapshot(&mut vm);
    assert!(hold_after.0.collections > hold_before.0.collections);
    assert!(hold_after.1.weak_mode_bytes > hold_before.1.weak_mode_bytes);
    assert!(hold_after.1.weak_values_cleared > hold_before.1.weak_values_cleared);
    assert!(
        !table_alive(&mut vm, orphan.table),
        "orphan survived hold collect"
    );
    assert!(
        !token_open(&mut vm, orphan.token),
        "orphan token stayed open"
    );
    assert!(
        table_alive(&mut vm, err.table),
        "error table lost while held by got"
    );
    assert!(
        token_open(&mut vm, err.token),
        "error table token closed while held"
    );
    assert_eq!(err.table.generation(), err.generation);

    // Release phase: after got = nil, err and child must clear in same VM before reset
    step_before(&mut vm, COLLECT);
    step_call(&mut vm);
    step_before(&mut vm, COLLECT);
    assert_eq!(
        super::table_runtime::table_lease_count(&mut vm, err.table),
        0,
        "error table still has host lease after got = nil"
    );
    let rel_before = super::snapshot(&mut vm);
    step_call(&mut vm);
    let rel_after = super::snapshot(&mut vm);
    assert!(rel_after.0.collections > rel_before.0.collections);
    assert!(rel_after.1.weak_values_cleared > rel_before.1.weak_values_cleared);
    assert!(
        !table_alive(&mut vm, err.table),
        "error table survived after got = nil"
    );
    assert!(
        !token_open(&mut vm, err.token),
        "error table token stayed open"
    );

    vm.set_fuel(u64::MAX);
    assert_eq!(vm.run().expect("finish"), VmStatus::Halted);
    assert_eq!(
        Collection::product_values(&mut vm).expect("product"),
        vec![
            Value::Bool(true),
            Value::bytes(b"table".to_vec()),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
        ]
    );
}

#[test]
fn binary_mode_byte_matrix_and_mode_transitions_collect_with_real_heap_state() {
    // Verified against fixed LuaJIT -joff: __mode scans raw bytes and stops at first NUL.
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
                "local held = {{ tag = 31 }}\n",
                "wv.held = held\n",
                "do\n",
                "  local tv = {{ tag = 11 }}\n",
                "  wv[1] = tv\n",
                "  local tk = {{ tag = 21 }}\n",
                "  wk[tk] = 1\n",
                "  key_probe[1] = tk\n",
                "end\n",
                "local pre_v = wv[1] ~= nil\n",
                "local pre_k = key_probe[1] ~= nil\n",
                "collectgarbage('collect')\n",
                "collectgarbage('collect')\n",
                "local v_cleared = wv[1] == nil\n",
                "local k_cleared = key_probe[1] == nil\n",
                "local held_ok = wv.held == held and held.tag == 31\n",
                "local rt_ok = mt.__mode == mode and type(mt.__mode) == 'string' and #mt.__mode == {mode_len}\n",
                "return pre_v, pre_k, v_cleared, k_cleared, held_ok, rt_ok\n",
            ),
            mode_lit = mode_lit,
            mode_len = mode_len,
        );
        let mut vm = production_vm(&format!("binary-mode-{label}.lua"), &source);
        let mut found = vec![None; 3];
        step_to_collect_tracking(&mut vm, &[11.0, 21.0, 31.0], &mut found);
        let tv = found[0].expect("tv visible");
        let tk = found[1].expect("tk visible");
        let held = found[2].expect("held visible");
        assert!(
            table_alive(&mut vm, tv.table),
            "{label}: tv dead before collect"
        );
        assert!(
            table_alive(&mut vm, tk.table),
            "{label}: tk dead before collect"
        );
        assert!(
            table_alive(&mut vm, held.table),
            "{label}: held dead before collect"
        );
        assert_eq!(
            super::table_runtime::table_lease_count(&mut vm, tv.table),
            0
        );
        assert_eq!(
            super::table_runtime::table_lease_count(&mut vm, tk.table),
            0
        );

        let before = super::snapshot(&mut vm);
        step_call(&mut vm);
        let after = super::snapshot(&mut vm);
        assert!(
            after.0.collections > before.0.collections,
            "{label}: no real collection"
        );
        if mode_len > 0 {
            assert!(
                after.1.weak_mode_bytes > before.1.weak_mode_bytes,
                "{label}: collector did not inspect __mode bytes"
            );
        }
        if expect_v_cleared {
            assert!(
                !table_alive(&mut vm, tv.table),
                "{label}: tv survived weak-value collect"
            );
            assert!(
                !token_open(&mut vm, tv.token),
                "{label}: tv token stayed open"
            );
            assert!(
                after.1.weak_values_cleared > before.1.weak_values_cleared,
                "{label}: weak_values_cleared did not advance"
            );
        } else {
            assert!(
                table_alive(&mut vm, tv.table),
                "{label}: strong tv was cleared"
            );
            assert!(
                token_open(&mut vm, tv.token),
                "{label}: strong tv token closed"
            );
            assert_eq!(tv.table.generation(), tv.generation);
        }
        if expect_k_cleared {
            assert!(
                !table_alive(&mut vm, tk.table),
                "{label}: tk survived weak-key collect"
            );
            assert!(
                !token_open(&mut vm, tk.token),
                "{label}: tk token stayed open"
            );
        } else {
            assert!(
                table_alive(&mut vm, tk.table),
                "{label}: strong tk was cleared"
            );
            assert!(
                token_open(&mut vm, tk.token),
                "{label}: strong tk token closed"
            );
            assert_eq!(tk.table.generation(), tk.generation);
        }
        assert!(
            table_alive(&mut vm, held.table),
            "{label}: held control died"
        );
        assert!(
            token_open(&mut vm, held.token),
            "{label}: held control token closed"
        );
        assert_eq!(held.table.generation(), held.generation);

        vm.set_fuel(u64::MAX);
        assert_eq!(vm.run().expect("finish"), VmStatus::Halted);
        assert_eq!(
            Collection::product_values(&mut vm).expect("product"),
            vec![
                Value::Bool(true),
                Value::Bool(true),
                Value::Bool(expect_v_cleared),
                Value::Bool(expect_k_cleared),
                Value::Bool(true),
                Value::Bool(true),
            ],
            "{label}: unexpected product values"
        );
    }

    // Mode transitions on the same metatable: strong (\255) -> weak-v (\255v) -> strong (\255\0v) -> nil.
    let transition_source = concat!(
        "local mt = { __mode = '\\255' }\n",
        "local w = setmetatable({}, mt)\n",
        "do\n",
        "  local a = { tag = 41 }\n",
        "  w[1] = a\n",
        "end\n",
        "collectgarbage('collect')\n",
        "local s1 = w[1] ~= nil\n",
        "mt.__mode = '\\255v'\n",
        "collectgarbage('collect')\n",
        "local s2 = w[1] == nil\n",
        "mt.__mode = '\\255\\0v'\n",
        "do\n",
        "  local b = { tag = 42 }\n",
        "  w[2] = b\n",
        "end\n",
        "collectgarbage('collect')\n",
        "local s3 = w[2] ~= nil\n",
        "mt.__mode = nil\n",
        "collectgarbage('collect')\n",
        "local s4 = w[2] ~= nil\n",
        "return s1, s2, s3, s4\n",
    );
    let mut vm = production_vm("binary-mode-transitions.lua", transition_source);
    let mut found = vec![None; 2];
    step_to_collect_tracking(&mut vm, &[41.0, 42.0], &mut found);
    let a = found[0].expect("a visible");
    // Collect 1: __mode = \255 (strong) -> a stays alive with original generation.
    let c1_before = super::snapshot(&mut vm);
    step_call(&mut vm);
    let c1_after = super::snapshot(&mut vm);
    assert!(c1_after.0.collections > c1_before.0.collections);
    assert!(table_alive(&mut vm, a.table));
    assert_eq!(a.table.generation(), a.generation);

    // Collect 2: __mode = \255v (weak-v) -> a is cleared.
    step_before(&mut vm, COLLECT);
    let c2_before = super::snapshot(&mut vm);
    step_call(&mut vm);
    let c2_after = super::snapshot(&mut vm);
    assert!(c2_after.0.collections > c2_before.0.collections);
    assert!(!table_alive(&mut vm, a.table));
    assert!(!token_open(&mut vm, a.token));

    // Collect 3: __mode = \255\0v (strong because NUL stops scan) -> b stays alive.
    step_to_collect_tracking(&mut vm, &[41.0, 42.0], &mut found);
    let b = found[1].expect("b visible");
    let c3_before = super::snapshot(&mut vm);
    step_call(&mut vm);
    let c3_after = super::snapshot(&mut vm);
    assert!(c3_after.0.collections > c3_before.0.collections);
    assert!(table_alive(&mut vm, b.table));
    assert_eq!(b.table.generation(), b.generation);

    // Collect 4: __mode = nil (strong) -> b still stays alive.
    step_before(&mut vm, COLLECT);
    let c4_before = super::snapshot(&mut vm);
    step_call(&mut vm);
    let c4_after = super::snapshot(&mut vm);
    assert!(c4_after.0.collections > c4_before.0.collections);
    assert!(table_alive(&mut vm, b.table));
    assert_eq!(b.table.generation(), b.generation);

    vm.set_fuel(u64::MAX);
    assert_eq!(vm.run().expect("finish"), VmStatus::Halted);
    assert_eq!(
        Collection::product_values(&mut vm).expect("product"),
        vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
        ]
    );
}
