//! Strict file compilation and production hosts on the same observed VM.

use super::heap::{GuestClass, HeapStats, LuaHeap, LuaTableResource, ScanMeter, TableRef};
use super::host_owner::{self, Collection};
use pd_vm_compat_frontends::strict_lua_compile_options;
use std::path::Path;
use vm::{
    HostContextErrorKind, HostFunctionRegistry, JitConfig, OpCode, Program, ResourceHandle, Value,
    Vm, VmError, VmStatus, VmYieldReason, resource::ResourceErrorCode,
};

fn compile(file: &str) -> Program {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-stop-node-quota")
        .join(file);
    let compiled =
        vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
            .expect("production Strict Lua file compilation");
    compiled.program.with_local_count(compiled.locals)
}

fn call_site(program: &Program, name: &str) -> (usize, usize) {
    let mut ip = 0;
    let mut site = None;
    while ip < program.code.len() {
        let op = OpCode::try_from(program.code[ip]).unwrap();
        let end = ip + 1 + op.operand_len();
        if op == OpCode::Call {
            let import = u16::from_le_bytes(program.code[ip + 1..ip + 3].try_into().unwrap());
            if let Some(entry) = program.imports.get(usize::from(import))
                && entry.name == name
            {
                assert_eq!(program.code[ip + 3], entry.arity);
                assert!(site.replace((ip, end)).is_none(), "duplicate {name}");
            }
        }
        ip = end;
    }
    site.unwrap_or_else(|| panic!("missing {name}"))
}

fn bind(program: Program, nodes: u32) -> Vm {
    let mut vm = Vm::new_with_jit_config(
        program,
        JitConfig {
            enabled: false,
            ..JitConfig::default()
        },
    );
    // The included owner has a distinct scope-state type from the linked
    // compiler library. Bind its real handlers, then set only its node quota.
    let mut registry = HostFunctionRegistry::empty();
    host_owner::register(&mut registry).unwrap();
    registry.bind_vm_cached(&mut vm).unwrap();
    host_owner::install(&mut vm, Collection::Enabled).unwrap();
    let mut host = vm.host_context();
    let heap = host.scope_state_mut::<LuaHeap>().unwrap();
    let mut limits = heap.limits_for_test();
    limits.nodes = nodes;
    heap.constrain_capture_limits(limits);
    vm.set_fuel_check_interval(1).unwrap();
    vm
}

fn pause(vm: &mut Vm, ip: usize) {
    for _ in 0..512 {
        vm.set_fuel(1);
        assert_eq!(Collection::run_vm(vm, None).unwrap(), VmStatus::Yielded);
        assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
        if (vm.ip(), vm.call_depth()) == (ip, 0) {
            return;
        }
    }
    panic!("did not reach decoded root instruction at {ip}");
}

#[derive(Debug, PartialEq, Eq)]
struct State {
    stats: HeapStats,
    scan: ScanMeter,
    free: usize,
    resources: usize,
    bytes: u64,
    scheduler: super::heap::SchedulerState,
    due: bool,
    tables: Vec<(TableRef, u64)>,
    weak_value: Option<TableRef>,
}

fn observe(vm: &mut Vm) -> State {
    let host = vm.host_context();
    let heap = host.scope_state::<LuaHeap>().unwrap();
    assert!(heap.saved_mark_query().is_none());
    assert!(!heap.has_mark_cleanup());
    assert!(heap.sweep_tail_origin().is_none());
    let tables = heap.live_table_refs();
    let [root, child, weak, _, ..] = tables[..] else {
        panic!("missing independently live tables: {tables:?}");
    };
    assert!(matches!(
        heap.guest_class(&heap.named_value(root, "child").unwrap()),
        GuestClass::Table(target) if target == child
    ));
    let weak_value = match heap.number_value(weak, 1.0).unwrap() {
        Value::Null => None,
        value => match heap.guest_class(&value) {
            GuestClass::Table(table) => Some(table),
            other => panic!("expected a live weak table value, got {other:?}"),
        },
    };
    State {
        stats: heap.stats(),
        scan: heap.scan_meter(),
        free: heap.free_slot_count(),
        resources: host.resource_count(),
        bytes: heap.logical_bytes(),
        scheduler: heap.scheduler_state(),
        due: heap.scheduler_due(),
        tables: tables
            .into_iter()
            .map(|table| (table, heap.published_token(table).unwrap()))
            .collect(),
        weak_value,
    }
}

impl State {
    fn occupancy(&self) -> (u32, u32, usize, usize) {
        (
            self.stats.live_nodes,
            self.stats.node_slots,
            self.free,
            self.resources,
        )
    }

    fn assert_stopped_without_collection(&self) {
        assert!(self.scheduler.stopped() && !self.due);
        assert_eq!(self.stats.collections, 0);
        assert_eq!((self.scan.mark_passes, self.scan.node_slot_visits), (0, 0));
    }
}

fn enter_stop(vm: &mut Vm, (stop, after_stop): (usize, usize)) -> State {
    pause(vm, stop);
    let before = observe(vm);
    assert!(!before.scheduler.stopped() && before.due);
    pause(vm, after_stop);
    let after = observe(vm);
    after.assert_stopped_without_collection();
    assert_eq!(after.occupancy(), (4, 4, 0, 4));
    assert_eq!(after.tables, before.tables);
    assert_eq!(after.weak_value, None);
    after
}

fn finish_initializer(vm: &mut Vm, alloc: (usize, usize), before: &State, nodes: u32) -> TableRef {
    pause(vm, alloc.1);
    let carrier = vm.stack().last().expect("allocation result").clone();
    let fresh = {
        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().unwrap();
        let GuestClass::Table(table) = heap.guest_class(&carrier) else {
            panic!("safepoint did not issue a table");
        };
        assert_eq!(heap.number_value(table, 1.0).unwrap(), Value::Null);
        table
    };
    drop(carrier);
    let issued = observe(vm);
    assert_eq!(issued.occupancy(), (nodes, nodes, 0, nodes as usize));
    let (last, survivors) = issued.tables.split_last().unwrap();
    assert_eq!(last.0, fresh);
    assert_eq!(survivors, before.tables);
    assert_eq!(issued.scan, before.scan);
    assert_eq!(issued.stats.collections, before.stats.collections);
    assert_eq!(issued.weak_value, before.weak_value);

    vm.clear_fuel();
    assert_eq!(Collection::run_vm(vm, None).unwrap(), VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Float(9.0)]);
    let halted = observe(vm);
    assert_eq!(halted.occupancy(), issued.occupancy());
    assert_eq!(halted.tables, issued.tables);
    assert_eq!(halted.weak_value, issued.weak_value);
    assert_eq!(halted.scan, issued.scan);
    assert_eq!(halted.stats.collections, issued.stats.collections);
    let host = vm.host_context();
    let heap = host.scope_state::<LuaHeap>().unwrap();
    assert_eq!(heap.number_value(fresh, 1.0).unwrap(), Value::Float(7.0));
    fresh
}

#[test]
fn stopped_strict_source_enforces_node_quota_and_reuses_collected_slot() {
    const STOP: &str = "lua_internal::collectgarbage_option_absent";
    const ALLOC: &str = "lua_internal::new_table_at_safepoint";
    let stopped = compile("stopped.lua");
    let stop = call_site(&stopped, STOP);
    let alloc = call_site(&stopped, ALLOC);
    assert!(stop.1 < alloc.0);

    // The same source and bytecode must succeed at six nodes and fail at five.
    for nodes in [6, 5] {
        let mut vm = bind(stopped.clone(), nodes);
        let after_stop = enter_stop(&mut vm, stop);
        pause(&mut vm, alloc.0);
        let before = observe(&mut vm);
        before.assert_stopped_without_collection();
        assert_eq!(before.occupancy(), (5, 5, 0, 5));
        assert_eq!(before.tables[..4], after_stop.tables);
        assert_eq!(before.weak_value, Some(before.tables[4].0));
        if nodes == 6 {
            finish_initializer(&mut vm, alloc, &before, nodes);
            observe(&mut vm).assert_stopped_without_collection();
        } else {
            vm.clear_fuel();
            let result = Collection::run_vm(&mut vm, None);
            assert!(
                matches!(&result, Err(VmError::HostError(message)) if message == "lua heap node capacity"),
                "the decoded source allocation at {} must refuse the sixth node: {result:?}",
                alloc.0
            );
            assert_eq!(
                vm.ip(),
                alloc.1,
                "the allocation call must be the fault site"
            );
            assert_eq!(
                observe(&mut vm),
                before,
                "capacity refusal must leave the heap unchanged"
            );
        }
    }

    // Inserting only an explicit collect makes the very same quota sufficient.
    let collected = compile("collected.lua");
    let stop = call_site(&collected, STOP);
    let collect = call_site(&collected, "lua_internal::collect");
    let alloc = call_site(&collected, ALLOC);
    assert!(stop.1 < collect.0 && collect.1 < alloc.0);
    let mut vm = bind(collected, 5);
    let after_stop = enter_stop(&mut vm, stop);
    pause(&mut vm, collect.0);
    let before = observe(&mut vm);
    before.assert_stopped_without_collection();
    assert_eq!(before.occupancy(), (5, 5, 0, 5));
    assert_eq!(before.tables[..4], after_stop.tables);
    let (old, token) = before.tables[4];
    assert_eq!(before.weak_value, Some(old));
    let token = ResourceHandle::from_raw(token).unwrap();
    vm.host_context()
        .borrow_resource_with_key::<LuaTableResource>(token, &LuaTableResource::key())
        .expect("original weak value has a live typed token");

    pause(&mut vm, collect.1);
    let after = observe(&mut vm);
    assert_eq!(after.stats.collections, 1);
    assert_eq!(after.scan.mark_passes, 1);
    assert!(after.scan.node_slot_visits > before.scan.node_slot_visits);
    assert_eq!(after.occupancy(), (4, 5, 1, 4));
    assert_eq!(after.tables, before.tables[..4]);
    assert_eq!(after.weak_value, None);
    {
        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().unwrap();
        assert!(!heap.alive(old));
        let Err(error) =
            host.borrow_resource_with_key::<LuaTableResource>(token, &LuaTableResource::key())
        else {
            panic!("original weak value's token remained borrowable after collection");
        };
        assert!(
            matches!(error.kind(), HostContextErrorKind::Resource(e)
                if e.code() == ResourceErrorCode::ResourceAlreadyClosed),
            "unexpected original token error: {error}"
        );
    }

    pause(&mut vm, alloc.0);
    assert_eq!(observe(&mut vm), after);
    let fresh = finish_initializer(&mut vm, alloc, &after, 5);
    assert_eq!((fresh.domain(), fresh.slot()), (old.domain(), old.slot()));
    assert_eq!(fresh.generation(), old.generation() + 1);
    assert!(
        !vm.host_context()
            .scope_state::<LuaHeap>()
            .unwrap()
            .alive(old)
    );
}
