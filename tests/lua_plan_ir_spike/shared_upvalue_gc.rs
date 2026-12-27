use std::path::Path;
use vm::{OpCode, Program, Value};

use super::{Decoded, call_import, decode_vmbc, import_index};

const FIXTURE: &str = "tests/fixtures/luajit/strict-shared-upvalue-gc/shared-table.lua";

fn is_call(insn: &Decoded, index: usize, argc: u8) -> bool {
    insn.1 == OpCode::Call && call_import(&insn.2) == index && insn.2[2] == argc
}

fn assert_slot(insn: &Decoded, op: OpCode, slot: u8) {
    assert_eq!((insn.1, insn.2.as_slice()), (op, &[slot][..]));
}

fn literal<'a>(program: &'a Program, insn: &Decoded) -> &'a Value {
    assert_eq!(insn.1, OpCode::Ldc);
    let index = u32::from_le_bytes(insn.2.as_slice().try_into().unwrap());
    &program.constants[index as usize]
}

mod runtime {
    use super::*;
    use crate::heap::{self, GuestClass, HeapError, LuaHeap, LuaTableResource, TableRef};
    use crate::host_owner::{self, Collection, shared_upvalue_gc as owner};
    use owner::Site;
    use std::sync::Arc;
    use vm::{ResourceHandle, Vm, VmError, VmStatus, VmYieldReason, vm::VmFrameContinuation};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Omission {
        PairRoots(u8),
        PairEdges(u8),
        OldRoot,
        CurrentEdge,
        Core,
        ActiveRoot,
        RetiringRoot,
        Barrier,
    }

    fn omit(vm: &mut Vm, omission: Omission) {
        host_owner::install(vm, Collection::Enabled).unwrap();
        let mut control = owner::Omission::default();
        let site = match omission {
            Omission::PairRoots(m) => {
                control.root_mask = m;
                Site::Pair
            }
            Omission::PairEdges(m) => {
                control.edge_mask = m;
                Site::Pair
            }
            Omission::OldRoot => {
                control.old_root = true;
                Site::Closed
            }
            Omission::CurrentEdge => {
                control.drop_current = true;
                Site::Closed
            }
            Omission::Core => {
                control.skip_core = true;
                Site::Write
            }
            Omission::ActiveRoot => {
                control.root_mask = 1;
                Site::Active
            }
            Omission::RetiringRoot => {
                control.replay_get = true;
                Site::Retired
            }
            Omission::Barrier => {
                control.skip_barrier = true;
                Site::Write
            }
        };
        let mut host = vm.host_context();
        let state = owner::state(&mut host).unwrap();
        assert!(state.ticket.is_none() && state.omission.replace((site, control)).is_none());
    }

    fn graph(vm: &mut Vm) -> Option<([heap::ClosureRef; 2], heap::UpvalueRef)> {
        let mut host = vm.host_context();
        let t = owner::state(&mut host).ok()?.ticket.as_ref()?;
        Some((t.closures, t.cell))
    }

    fn report(vm: &mut Vm) -> Option<heap::CollectReport> {
        owner::state(&mut vm.host_context()).ok()?.report
    }

    fn fresh_for_test(
        vm: &mut Vm,
        tables: &[TableRef],
        closures: &[heap::ClosureRef],
    ) -> heap::CollectReport {
        heap::collect_shared_capture(&mut vm.host_context(), tables, closures).unwrap()
    }

    fn program() -> Program {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/luajit/strict-shared-upvalue-gc/shared-table.lua");
        let compiled =
            vm::compile_source_file_with_options(path, super::super::sealed_plan_compile_options())
                .unwrap();
        vm::vmbc::decode_program(&vm::vmbc::encode_program(&compiled.program).unwrap()).unwrap()
    }

    fn bound(p: Program) -> Vm {
        let mut vm = Vm::new_with_jit_config(
            p,
            vm::JitConfig {
                enabled: false,
                ..Default::default()
            },
        );
        let mut registry = vm::HostFunctionRegistry::empty();
        host_owner::register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut vm).unwrap();
        vm.set_fuel_check_interval(1).unwrap();
        vm
    }

    fn run(vm: &mut Vm) -> Result<VmStatus, VmError> {
        Collection::run_vm(vm, None)
    }

    fn at(vm: &mut Vm, ip: usize, depth: usize) {
        for _ in 0..2 * vm.program().code.len() {
            vm.set_fuel(1);
            assert_eq!(
                run(vm).unwrap(),
                VmStatus::Yielded,
                "target {ip} depth {depth}"
            );
            assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
            if (vm.ip(), vm.call_depth()) == (ip, depth) {
                return;
            }
        }
        panic!("did not reach {ip} at depth {depth}");
    }

    fn inspect<R>(vm: &mut Vm, f: impl FnOnce(&LuaHeap) -> R) -> R {
        f(vm.host_context().scope_state::<LuaHeap>().unwrap())
    }

    fn same(a: &Value, b: &Value) {
        assert!(
            matches!((a,b), (Value::Array(a), Value::Array(b)) if Arc::ptr_eq(a,b)),
            "carrier identity"
        );
    }

    struct Issued {
        value: Value,
        table: TableRef,
        token: ResourceHandle,
    }

    impl Issued {
        fn read(vm: &mut Vm, value: Value) -> Self {
            let (table, raw) = inspect(vm, |h| {
                let GuestClass::Table(t) = h.guest_class(&value) else {
                    panic!("issued table")
                };
                (t, h.published_token(t).unwrap())
            });
            let id = Self {
                value,
                table,
                token: ResourceHandle::from_raw(raw).unwrap(),
            };
            id.live(vm);
            id
        }

        fn live(&self, vm: &mut Vm) {
            let host = vm.host_context();
            let heap = host.scope_state::<LuaHeap>().unwrap();
            assert!(
                matches!(heap.guest_class(&self.value), GuestClass::Table(t) if t == self.table)
            );
            assert_eq!(heap.published_token(self.table), Ok(self.token.raw()));
            assert_eq!(
                host.borrow_resource_with_key::<LuaTableResource>(
                    self.token,
                    &LuaTableResource::key()
                )
                .unwrap()
                .get()
                .table(),
                self.table
            );
        }

        fn control(&self, vm: &mut Vm) {
            self.live(vm);
            assert_eq!(
                inspect(vm, |h| h.number_value(self.table, 1.0)),
                Ok(Value::Float(7.0))
            );
        }

        fn closed(&self, vm: &mut Vm) {
            let host = vm.host_context();
            let heap = host.scope_state::<LuaHeap>().unwrap();
            assert_eq!(
                heap.published_token(self.table),
                Err(HeapError::StaleHandle)
            );
            assert_ne!(
                heap.slot_generation(self.table.slot()),
                Some(self.table.generation())
            );
            let Err(e) = host
                .borrow_resource_with_key::<LuaTableResource>(self.token, &LuaTableResource::key())
            else {
                panic!("original token still open")
            };
            assert!(
                matches!(e.kind(), vm::HostContextErrorKind::Resource(e) if e.code() == vm::resource::ResourceErrorCode::ResourceAlreadyClosed),
                "{e}"
            );
        }
    }

    struct Sites {
        issue: usize,
        write: usize,
        rounds: [usize; 4],
        invoke: [usize; 2],
        entry: [usize; 2],
        alloc_stores: [usize; 5],
        clear_get: usize,
        source: usize,
        capture: [usize; 2],
        param: [usize; 2],
    }

    impl Sites {
        fn read(p: &Program) -> Self {
            let code = decode_vmbc(&p.code);
            let call = |name, argc| {
                let i = import_index(p, name);
                code.iter().find(|x| is_call(x, i, argc)).unwrap().0
            };
            let mut calls = code
                .iter()
                .enumerate()
                .filter(|(_, x)| x.1 == OpCode::CallValue);
            let set = calls.next().unwrap().0;
            let get = calls.next().unwrap().0;
            assert!(calls.next().is_none());
            let proto = &p.callable_prototypes;
            Self {
                issue: call(owner::ISSUE, 4),
                write: call(owner::WRITE, 2),
                rounds: [
                    call(owner::G1, 3),
                    call(owner::G2, 2),
                    call(owner::G3, 2),
                    call(owner::G4, 1),
                ],
                invoke: [code[set].0, code[get].0],
                entry: [
                    p.function_regions[2].start_ip as usize,
                    p.function_regions[1].start_ip as usize,
                ],
                alloc_stores: code
                    .iter()
                    .filter(|x| is_call(x, import_index(p, "lua_internal::new_table"), 0))
                    .map(|x| x.0 + 4)
                    .collect::<Vec<_>>()
                    .try_into()
                    .unwrap(),
                clear_get: usize::from(code[get - 2].2[0]),
                source: usize::from(proto[0].capture_source_slots[0]),
                capture: [
                    usize::from(proto[1].capture_slots[0]),
                    usize::from(proto[0].capture_slots[0]),
                ],
                param: [
                    usize::from(proto[1].parameter_slots[0]),
                    usize::from(proto[0].parameter_slots[0]),
                ],
            }
        }
    }

    fn child(vm: &Vm, invoke: usize, proto: u32) -> usize {
        let frames = vm.execution_frames();
        let [root, child] = frames.as_slice() else {
            panic!("root and one child: {frames:?}")
        };
        assert_eq!(root.continuation, VmFrameContinuation::Halt);
        assert_eq!(
            (root.local_base, root.operand_stack_base, root.local_count),
            (0, 0, vm.program().local_count)
        );
        assert_eq!(child.prototype_id, Some(proto));
        assert_eq!(
            child.continuation,
            VmFrameContinuation::ResumeBytecode {
                return_ip: invoke + 2
            }
        );
        assert_eq!(child.local_base, root.local_count);
        assert_eq!(
            child.local_count,
            vm.program().callable_prototypes[proto as usize].frame_local_count
        );
        assert_eq!(child.operand_stack_base, 0);
        child.local_base
    }

    fn round(vm: &mut Vm, site: usize, depth: usize, n: u32, expected: (u32, u32, u32)) {
        at(vm, site + 4, depth);
        let report = report(vm).unwrap();
        assert_eq!(
            (report.live_nodes, report.marked_nodes, report.live_roots),
            expected
        );
        assert_eq!(vm.stack(), [Value::Float(f64::from(report.live_nodes))]);
        inspect(vm, |h| {
            let s = h.stats();
            assert_eq!((s.collections, s.root_slots, s.live_roots), (n, 0, 0));
        });
        println!("completion {n}: {report:?}");
    }

    fn epoch(vm: &mut Vm) {
        let before = (
            vm.ip(),
            vm.call_depth(),
            vm.execution_frames(),
            vm.stack().to_vec(),
        );
        vm.clear_fuel();
        vm.set_epoch_check_interval(1).unwrap();
        vm.set_epoch_deadline(0).unwrap();
        assert_eq!(run(vm).unwrap(), VmStatus::Yielded);
        assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Epoch));
        assert_eq!(
            (
                vm.ip(),
                vm.call_depth(),
                vm.execution_frames(),
                vm.stack().to_vec()
            ),
            before
        );
        assert_eq!(inspect(vm, |h| h.stats().root_slots), 0);
        vm.clear_epoch_deadline();
    }

    fn observe(omission: Option<Omission>, epoch_lane: bool) {
        println!("lane {omission:?}, epoch={epoch_lane}");
        let p = program();
        let s = Sites::read(&p);
        let mut vm = bound(p);
        if let Some(o) = omission {
            omit(&mut vm, o);
        }
        at(&mut vm, s.issue, 0);
        assert_eq!(vm.locals()[s.source], Value::Null);
        let [Value::Callable(get), Value::Callable(set), old, keep] = vm.stack() else {
            panic!("issue arguments")
        };
        let (get, set, old, keep) = (
            Arc::downgrade(get),
            Arc::downgrade(set),
            old.clone(),
            keep.clone(),
        );
        let old = Issued::read(&mut vm, old);
        let keep = Issued::read(&mut vm, keep);
        at(&mut vm, s.alloc_stores[2], 0);
        let orphan_value = vm.stack()[0].clone();
        let orphan = Issued::read(&mut vm, orphan_value);
        let (closures, cell) = graph(&mut vm).unwrap();
        for f in closures {
            assert_eq!(
                inspect(&mut vm, |h| (h.upvalue_of(f), h.read_upvalue(f))),
                (Ok(cell), Ok(old.table))
            );
        }
        let g1 = match omission {
            Some(Omission::PairRoots(1 | 2)) => (4, 4, 2),
            Some(Omission::PairRoots(3)) => (1, 1, 1),
            Some(Omission::PairEdges(3)) => (3, 3, 3),
            _ => (5, 5, 3),
        };
        round(&mut vm, s.rounds[0], 0, 1, g1);
        orphan.closed(&mut vm);
        keep.control(&mut vm);
        if let Some(Omission::PairRoots(mask)) = omission {
            for (i, f) in closures.into_iter().enumerate() {
                assert_eq!(
                    inspect(&mut vm, |h| h.closure_alive(f)),
                    mask & (1 << i) == 0
                );
            }
            if mask == 3 {
                old.closed(&mut vm);
            } else {
                old.live(&mut vm);
            }
            return;
        }
        if let Some(Omission::PairEdges(mask)) = omission {
            for (i, f) in closures.into_iter().enumerate() {
                assert!(inspect(&mut vm, |h| h.closure_alive(f)));
                assert_eq!(
                    inspect(&mut vm, |h| h.upvalue_of(f)).ok(),
                    (mask & (1 << i) == 0).then_some(cell)
                );
            }
            if mask == 3 {
                old.closed(&mut vm);
            } else {
                old.live(&mut vm);
            }
            return;
        }
        old.live(&mut vm);
        at(&mut vm, s.invoke[0], 0);
        let [Value::Callable(f), new] = vm.stack() else {
            panic!("staged setter")
        };
        assert!(set.ptr_eq(&Arc::downgrade(f)));
        let new = new.clone();
        let new = Issued::read(&mut vm, new);
        if epoch_lane {
            epoch(&mut vm);
        }
        at(&mut vm, s.entry[0], 1);
        let base = child(&vm, s.invoke[0], 1);
        same(&old.value, &vm.locals()[base + s.capture[0]]);
        same(&new.value, &vm.locals()[base + s.param[0]]);
        at(&mut vm, s.write, 1);
        assert_eq!(vm.stack().len(), 2);
        same(&old.value, &vm.stack()[0]);
        same(&new.value, &vm.stack()[1]);
        if epoch_lane {
            epoch(&mut vm);
        }
        let edges = inspect(&mut vm, |h| h.stats().live_edges);
        at(&mut vm, s.write + 4, 1);
        let core = if omission == Some(Omission::Core) {
            &old
        } else {
            &new
        };
        same(&core.value, &vm.locals()[base + s.capture[0]]);
        assert_eq!(
            inspect(&mut vm, |h| (
                h.stats().live_edges,
                h.read_upvalue(closures[0])
            )),
            (edges, Ok(new.table))
        );
        assert_eq!(vm.locals()[s.source], Value::Null);
        at(&mut vm, s.invoke[0] + 2, 0);
        assert_eq!(
            (vm.stack(), vm.execution_frames().len()),
            (&[Value::Null][..], 1)
        );
        let g2 = match omission {
            Some(Omission::OldRoot) => (5, 5, 3),
            Some(Omission::CurrentEdge) => (3, 3, 2),
            _ => (4, 4, 2),
        };
        round(&mut vm, s.rounds[1], 0, 2, g2);
        keep.control(&mut vm);
        assert!(set.upgrade().is_none());
        assert!(!inspect(&mut vm, |h| h.closure_alive(closures[1])));
        if omission == Some(Omission::OldRoot) {
            old.live(&mut vm);
            assert_eq!(
                fresh_for_test(&mut vm, &[keep.table], &closures[..1]).live_nodes,
                4
            );
            old.closed(&mut vm);
            keep.control(&mut vm);
            return;
        }
        old.closed(&mut vm);
        if omission == Some(Omission::CurrentEdge) {
            new.closed(&mut vm);
            assert!(inspect(&mut vm, |h| h.closure_alive(closures[0])
                && h.upvalue_alive(cell)));
            return;
        }
        new.live(&mut vm);
        at(&mut vm, s.invoke[1], 0);
        let [Value::Callable(f), k] = vm.stack() else {
            panic!("staged getter")
        };
        assert!(get.ptr_eq(&Arc::downgrade(f)));
        same(&keep.value, k);
        assert_eq!(vm.locals()[s.clear_get], Value::Null);
        if epoch_lane {
            epoch(&mut vm);
        }
        at(&mut vm, s.entry[1], 1);
        let base = child(&vm, s.invoke[1], 0);
        assert!(get.upgrade().is_none());
        same(&core.value, &vm.locals()[base + s.capture[1]]);
        same(&keep.value, &vm.locals()[base + s.param[1]]);
        at(&mut vm, s.alloc_stores[4], 1);
        let junk_value = vm.stack()[0].clone();
        let junk = Issued::read(&mut vm, junk_value);
        at(&mut vm, s.rounds[2], 1);
        same(&core.value, &vm.stack()[0]);
        same(&keep.value, &vm.stack()[1]);
        if omission == Some(Omission::Core) {
            vm.clear_fuel();
            assert!(
                matches!(run(&mut vm), Err(VmError::HostError(m)) if m == "shared upvalue table identity")
            );
            assert!(graph(&mut vm).is_none());
            assert_eq!(inspect(&mut vm, |h| h.stats().collections), 2);
            return;
        }
        if epoch_lane {
            epoch(&mut vm);
        }
        let active_omission = omission == Some(Omission::ActiveRoot);
        round(
            &mut vm,
            s.rounds[2],
            1,
            3,
            if active_omission {
                (1, 1, 1)
            } else {
                (4, 4, 2)
            },
        );
        junk.closed(&mut vm);
        keep.control(&mut vm);
        if active_omission {
            new.closed(&mut vm);
            vm.clear_fuel();
            assert!(run(&mut vm).is_err());
            assert!(graph(&mut vm).is_none());
            return;
        }
        new.live(&mut vm);
        at(&mut vm, s.invoke[1] + 2, 0);
        assert_eq!(vm.execution_frames().len(), 1);
        assert_eq!(vm.stack().len(), 1);
        same(&new.value, &vm.stack()[0]);
        let replay = omission == Some(Omission::RetiringRoot);
        round(
            &mut vm,
            s.rounds[3],
            0,
            4,
            if replay { (4, 4, 2) } else { (1, 1, 1) },
        );
        if replay {
            new.live(&mut vm);
            assert_eq!(fresh_for_test(&mut vm, &[keep.table], &[]).live_nodes, 1);
        }
        new.closed(&mut vm);
        keep.control(&mut vm);
        assert!(!inspect(&mut vm, |h| h.closure_alive(closures[0])
            || h.upvalue_alive(cell)));
        assert!(graph(&mut vm).is_none());
        vm.clear_fuel();
        assert_eq!(run(&mut vm).unwrap(), VmStatus::Halted);
        assert_eq!(vm.stack(), [Value::Float(42.0)]);
    }

    #[test]
    fn shared_upvalue_issue_preflight_leaves_heap_unchanged() {
        use heap::HeapLimits;
        let normal = HeapLimits::production();
        for (limits, expected) in [
            (HeapLimits { nodes: 3, ..normal }, HeapError::NodeCapacity),
            (HeapLimits { roots: 2, ..normal }, HeapError::RootCapacity),
            (HeapLimits { edges: 3, ..normal }, HeapError::EdgeCapacity),
        ] {
            let mut h = LuaHeap::new(limits);
            let old = h.alloc().unwrap();
            h.set_named_scalar(old, "occupied", Value::Float(1.0))
                .unwrap();
            assert_eq!(h.alloc_shared_table_capture(old), Err(expected));
            assert_eq!(
                (
                    h.stats().live_nodes,
                    h.stats().live_edges,
                    h.current_frame()
                ),
                (1, 1, None)
            );
        }
        let mut h = LuaHeap::new(normal);
        let old = h.alloc().unwrap();
        let foreign = LuaHeap::new(normal).alloc().unwrap();
        assert_eq!(
            h.alloc_shared_table_capture(foreign),
            Err(HeapError::WrongDomain)
        );
        let frame = h.enter_roots(1).unwrap();
        h.write_root(frame, 0, old).unwrap();
        assert_eq!(
            h.alloc_shared_table_capture(old),
            Err(HeapError::StaleFrame)
        );
        assert_eq!(h.current_frame(), Some(frame));
        h.leave_roots(frame).unwrap();
        let (closures, u) = h.alloc_shared_table_capture(old).unwrap();
        assert_eq!((h.stats().live_nodes, h.stats().live_edges), (4, 3));
        for c in closures {
            assert_eq!(h.upvalue_of(c), Ok(u));
            assert_eq!(h.read_upvalue(c), Ok(old));
        }
    }

    struct WrongCloseKind;
    impl vm::resource::HostResource for WrongCloseKind {}

    #[test]
    fn shared_upvalue_issue_does_not_reclaim_another_owners_gap() {
        let mut h = LuaHeap::new(heap::HeapLimits {
            edges: 4,
            ..heap::HeapLimits::production()
        });
        let old = h.alloc().unwrap();
        let weak = h.alloc().unwrap();
        let meta = h.alloc().unwrap();
        let dead = h.alloc().unwrap();
        h.set_mode_scalar(meta, Value::string("v")).unwrap();
        h.set_metatable(weak, Some(meta)).unwrap();
        h.set_named_edge(weak, "gone", dead).unwrap();
        let frame = h.enter_roots(2).unwrap();
        h.write_root(frame, 0, old).unwrap();
        h.write_root(frame, 1, weak).unwrap();
        assert_eq!(h.collect().live_nodes, 3);
        h.leave_roots(frame).unwrap();
        let before = h.stats();
        assert_eq!((before.live_edges, before.edge_slots), (1, 2));
        assert_eq!(
            h.alloc_shared_table_capture(old),
            Err(HeapError::EdgeCapacity)
        );
        let after = h.stats();
        assert_eq!(
            (after.live_nodes, after.edge_slots, after.live_edges),
            (before.live_nodes, before.edge_slots, before.live_edges)
        );
    }
}
