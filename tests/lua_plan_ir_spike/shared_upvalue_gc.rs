use pd_vm_compat_frontends::{register_lua_hosts, strict_lua_compile_options};
use std::path::Path;
use vm::{
    BuiltinFunction, CallableKind, CallableTarget, CaptureBindingMode, HostImportSchema,
    HostParamPassing, OpCode, Program, TypeSchema, Value,
};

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

#[test]
fn source_compiles_two_typed_closures_sharing_one_detached_slot() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE);
    let path = if let Some(source) = std::env::var_os("SHARED_UPVALUE_QUALIFICATION_SOURCE") {
        let source = std::path::PathBuf::from(source);
        assert_eq!(
            std::fs::read(&source).unwrap(),
            std::fs::read(path).unwrap()
        );
        source
    } else {
        path
    };
    let compiled =
        vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
            .expect("production strict Lua SourcePlugin must compile both typed calls");
    let wire = vm::vmbc::encode_program(&compiled.program).unwrap();
    let program = vm::vmbc::decode_program(&wire).unwrap();
    let [getter, setter] = program.callable_prototypes.as_slice() else {
        panic!("two real closure prototypes");
    };
    let t = TypeSchema::Array(Box::new(TypeSchema::Unknown));
    for (index, (proto, mode, result)) in [
        (getter, CaptureBindingMode::Borrow, t.clone()),
        (setter, CaptureBindingMode::BorrowMut, TypeSchema::Null),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(proto.kind, CallableKind::Closure);
        assert_eq!(proto.target, CallableTarget::ScriptFunction(index as u32));
        assert_eq!(proto.self_slot, None);
        assert_eq!(proto.arity, 1);
        assert_eq!(proto.capture_modes, [mode]);
        assert_eq!(
            proto.schema,
            Some(TypeSchema::Callable {
                params: vec![t.clone()],
                result: Box::new(result),
            })
        );
        assert_eq!(proto.capture_slots.len(), 1);
        assert_eq!(proto.parameter_slots.len(), 1);
        assert_ne!(proto.capture_slots, proto.parameter_slots);
        assert!(
            proto
                .capture_slots
                .iter()
                .chain(&proto.parameter_slots)
                .all(|&s| usize::from(s) < proto.frame_local_count)
        );
    }
    assert!(program.exported_callables.is_empty());
    assert!(program.root_callable_bindings.is_empty());
    let [source] = getter.capture_source_slots.as_slice() else {
        panic!("one capture source");
    };
    assert_eq!(setter.capture_source_slots, [*source]);
    assert!(usize::from(*source) < program.local_count);
    let source = u8::try_from(*source).unwrap();
    let [root, get_region, set_region] = program.function_regions.as_slice() else {
        panic!("root and two children");
    };
    assert_eq!(
        (root.start_ip, root.end_ip, root.prototype_id),
        (0, get_region.start_ip, None)
    );
    assert_eq!(
        (get_region.end_ip, get_region.prototype_id),
        (set_region.start_ip, Some(0))
    );
    assert_eq!(
        (set_region.end_ip as usize, set_region.prototype_id),
        (program.code.len(), Some(1))
    );
    assert_eq!(program.script_functions.len(), 2);
    for (script, region) in program
        .script_functions
        .iter()
        .zip([get_region, set_region])
    {
        assert_eq!(
            (script.entry_ip, script.end_ip),
            (region.start_ip, region.end_ip)
        );
    }

    let names = [
        "new_table",
        "set_edge",
        "collect_shared_active",
        "write_shared_upvalue",
        "issue_shared_upvalue",
        "collect_shared_pair",
        "collect_shared_closed",
        "read_number",
        "collect_shared_retired",
    ];
    let main = crate::host_owner::catalog().unwrap();
    let private = crate::host_owner::shared_upvalue_gc::catalog().unwrap();
    assert_ne!(main.fingerprint(), private.fingerprint());
    assert_eq!(program.imports.len(), names.len());
    for (i, name) in names.into_iter().enumerate() {
        let name = format!("lua_internal::{name}");
        assert_eq!(program.imports[i].name, name);
        let catalog = if [0, 1, 7].contains(&i) {
            main.as_ref()
        } else {
            &private
        };
        let schema = program.host_import_schemas()[i].as_ref().unwrap();
        assert_eq!(
            *schema,
            HostImportSchema::from_function(catalog, catalog.function(&name).unwrap())
        );
        assert!(
            schema
                .params
                .iter()
                .all(|param| param.passing == HostParamPassing::Value)
        );
    }

    let code = decode_vmbc(&program.code);
    let get_entry = code
        .iter()
        .position(|i| i.0 == get_region.start_ip as usize)
        .unwrap();
    let set_entry = code
        .iter()
        .position(|i| i.0 == set_region.start_ip as usize)
        .unwrap();
    let (root, children) = code.split_at(get_entry);
    let (get_child, set_child) = children.split_at(set_entry - get_entry);
    let bind = usize::from(BuiltinFunction::BindCallable.call_index());
    let bind_ips: Vec<_> = root
        .iter()
        .enumerate()
        .filter_map(|(i, insn)| is_call(insn, bind, 2).then_some(i))
        .collect();
    let [get_bind, set_bind] = bind_ips.as_slice() else {
        panic!("two root bindings");
    };
    for (id, &i) in bind_ips.iter().enumerate() {
        assert_eq!(*literal(&program, &root[i - 4]), Value::Int(id as i64));
        assert!(is_call(
            &root[i - 3],
            usize::from(BuiltinFunction::ArrayNew.call_index()),
            0
        ));
        assert_slot(&root[i - 2], OpCode::Ldloc, source);
        assert!(is_call(
            &root[i - 1],
            usize::from(BuiltinFunction::ArrayPush.call_index()),
            2
        ));
        assert_eq!(root[i + 1].1, OpCode::Stloc);
        assert_ne!(root[i + 1].2, [source]);
    }
    assert!(
        root[..get_bind - 4]
            .iter()
            .any(|i| i.1 == OpCode::Stloc && i.2 == [source])
    );
    assert!(
        root[get_bind - 4..]
            .iter()
            .all(|i| i.1 != OpCode::Stloc || i.2 != [source])
    );
    let get_slot = root[get_bind + 1].2[0];
    let set_slot = root[set_bind + 1].2[0];
    assert_ne!(get_slot, set_slot);
    let detach = usize::from(BuiltinFunction::DetachLocal.call_index());
    let sites: Vec<_> = root
        .iter()
        .enumerate()
        .filter_map(|(i, insn)| is_call(insn, detach, 1).then_some(i))
        .collect();
    let [detach] = sites.as_slice() else {
        panic!("one DetachLocal");
    };
    assert!(*detach > *set_bind);
    assert_slot(&root[detach - 4], OpCode::Ldloc, get_slot);
    assert_slot(&root[detach - 3], OpCode::Ldloc, set_slot);
    assert_slot(&root[detach - 2], OpCode::Ldloc, source);
    assert_eq!(
        *literal(&program, &root[detach - 1]),
        Value::Int(i64::from(source))
    );
    let keep = root[detach + 1].2[0];
    assert_slot(&root[detach + 1], OpCode::Ldloc, keep);
    assert!(is_call(
        &root[detach + 2],
        import_index(&program, "lua_internal::issue_shared_upvalue"),
        4
    ));

    let sites: Vec<_> = root
        .iter()
        .enumerate()
        .filter_map(|(i, insn)| (insn.1 == OpCode::CallValue).then_some(i))
        .collect();
    let [set_call, get_call] = sites.as_slice() else {
        panic!("two staged LocalCalls");
    };
    assert_eq!(root[*set_call].2, [1]);
    assert_slot(&root[set_call - 2], OpCode::Ldloc, set_slot);
    assert_eq!(root[set_call - 1].1, OpCode::Ldloc);
    let replacement_slot = root[set_call - 1].2[0];
    assert!(![get_slot, set_slot, source, keep].contains(&replacement_slot));
    assert_eq!(
        root[set_call + 1].1,
        OpCode::Stloc,
        "consume setter Null result"
    );
    for (name, live) in [
        (
            "issue_shared_upvalue",
            &[source, keep, get_slot, set_slot][..],
        ),
        (
            "collect_shared_pair",
            &[source, keep, get_slot, set_slot][..],
        ),
        ("collect_shared_closed", &[source, keep, get_slot][..]),
        ("collect_shared_retired", &[source, keep][..]),
    ] {
        let ix = import_index(&program, &format!("lua_internal::{name}"));
        let pos = root
            .iter()
            .position(|insn| insn.1 == OpCode::Call && call_import(&insn.2) == ix)
            .unwrap();
        assert_eq!(root[pos + 1].1, OpCode::Stloc, "consume {name} result");
        assert!(!live.contains(&root[pos + 1].2[0]));
    }
    assert_eq!(root[*get_call].2, [1]);
    assert_slot(&root[get_call - 4], OpCode::Ldloc, get_slot);
    assert_eq!(*literal(&program, &root[get_call - 3]), Value::Null);
    assert_slot(&root[get_call - 2], OpCode::Stloc, get_slot);
    assert_slot(&root[get_call - 1], OpCode::Ldloc, keep);
    assert_eq!(root[get_call + 1].1, OpCode::Stloc);

    let [get_capture, get_param] =
        [getter.capture_slots[0], getter.parameter_slots[0]].map(|s| u8::try_from(s).unwrap());
    let [get_load, keep_load, collect, discard, ret_load, ret] = &get_child[get_child.len() - 6..]
    else {
        unreachable!()
    };
    assert_slot(get_load, OpCode::Ldloc, get_capture);
    assert_slot(keep_load, OpCode::Ldloc, get_param);
    assert!(is_call(
        collect,
        import_index(&program, "lua_internal::collect_shared_active"),
        2
    ));
    assert_slot(ret_load, OpCode::Ldloc, get_capture);
    assert_eq!(discard.1, OpCode::Stloc);
    assert!(![get_capture, get_param].contains(&discard.2[0]));
    assert_eq!(ret.1, OpCode::Ret);
    let [set_capture, set_param] =
        [setter.capture_slots[0], setter.parameter_slots[0]].map(|s| u8::try_from(s).unwrap());
    let [cap_load, sample_store, sample_load, param_load, write, ret] = set_child else {
        panic!("complete setter body");
    };
    assert_slot(cap_load, OpCode::Ldloc, set_capture);
    assert_eq!(sample_store.1, OpCode::Stloc);
    let sample = sample_store.2[0];
    assert!(![set_capture, set_param].contains(&sample));
    assert_slot(sample_load, OpCode::Ldloc, sample);
    assert_slot(param_load, OpCode::Ldloc, set_param);
    assert!(is_call(
        write,
        import_index(&program, "lua_internal::write_shared_upvalue"),
        2
    ));
    assert_eq!(ret.1, OpCode::Ret);

    println!(
        "locals={} regions={:?} prototypes={:?}\nimports={:?}\ncode={code:?}",
        program.local_count,
        program.function_regions,
        program.callable_prototypes,
        program.host_import_schemas()
    );
    if let Some(path) = std::env::var_os("SHARED_UPVALUE_QUALIFICATION_VMBC") {
        std::fs::write(path, wire).unwrap();
    }
    let mut registry = vm::HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).unwrap();
    let mut vm = vm::Vm::new(program);
    registry.bind_vm_cached(&mut vm).unwrap();
    assert_eq!(
        pd_vm_compat_frontends::LuaCollection::run_vm(&mut vm, None).unwrap(),
        vm::VmStatus::Halted
    );
    assert_eq!(vm.stack(), [Value::Float(42.0)]);
}

#[test]
fn near_miss_keeps_the_parent_plan_refusal() {
    let source = include_str!("../fixtures/luajit/strict-shared-upvalue-gc/shared-table.lua");
    let catalog = crate::host_owner::catalog().unwrap();
    for (from, to) in [
        ("return held", "return junk"),
        ("held = replacement", "held[1] = replacement"),
        ("held = replacement", "replacement = held"),
        ("function(replacement)", "function(replacement, ...)"),
        ("return held", "return held, held"),
        ("set = nil", "set = get"),
        ("local get, set", "local get, collectgarbage"),
        ("set(next_table)", "set(next_table, keep)"),
        (
            "  collectgarbage(\"collect\")  -- G2",
            "  collectgarbage(\"step\")  -- G2",
        ),
    ] {
        let near = source.replace(from, to);
        assert_ne!(near, source);
        let err = super::plan::seal_source(&near, &catalog)
            .expect_err("near miss must not use the new seal");
        assert_eq!(err.phase, super::plan::Phase::Plan);
        let site = (err.span.start, err.span.end, err.line, err.column);
        // The fdf CLI reports shadowing before the declaration-width error.
        if to == "local get, collectgarbage" {
            assert_eq!(site, (237, 251, 15, 7));
            assert!(
                matches!(err.kind, super::plan::PlanErrorKind::ShadowedBuiltin { spelling, binding: 3 } if spelling == "collectgarbage")
            );
        } else {
            assert_eq!(site, (52, 66, 5, 3));
            assert!(matches!(
                err.kind,
                super::plan::PlanErrorKind::UnsupportedStatement {
                    shape: "local declaration width"
                }
            ));
        }
    }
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
            vm::compile_source_file_with_options(path, strict_lua_compile_options().unwrap())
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

    #[test]
    fn shared_upvalue_production_four_rounds_and_omissions() {
        for omission in [
            None,
            Some(Omission::PairRoots(1)),
            Some(Omission::PairRoots(2)),
            Some(Omission::PairRoots(3)),
            Some(Omission::PairEdges(1)),
            Some(Omission::PairEdges(2)),
            Some(Omission::PairEdges(3)),
            Some(Omission::OldRoot),
            Some(Omission::CurrentEdge),
            Some(Omission::Core),
            Some(Omission::ActiveRoot),
            Some(Omission::RetiringRoot),
        ] {
            observe(omission, false);
        }
        observe(None, true);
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
    fn shared_upvalue_static_proof_rejects_partial_regions() {
        let p = program();
        let s = Sites::read(&p);
        assert!(owner::certify(&p).is_some());
        for (ip, operand) in [
            (s.invoke[0] + 1, 2),
            (s.invoke[1] + 1, 0),
            (s.write + 3, 1),
            (s.entry[0] + 1, 0),
        ] {
            let mut invalid = p.clone();
            invalid.code[ip] = operand;
            assert!(owner::certify(&invalid).is_none(), "forged operand {ip}");
        }
        for different_source in [false, true] {
            let mut invalid = p.clone();
            if different_source {
                invalid.callable_prototypes[1].capture_source_slots[0] += 1;
            } else {
                invalid.callable_prototypes[0].capture_modes[0] = CaptureBindingMode::Copy;
            }
            assert!(owner::certify(&invalid).is_none());
        }
    }

    #[test]
    fn shared_upvalue_real_setter_barrier_preserves_another_gray_cursor() {
        for (suppress, white_cell, marked_replacement) in [
            (false, false, false),
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            let p = program();
            let s = Sites::read(&p);
            let mut vm = bound(p);
            if suppress {
                omit(&mut vm, Omission::Barrier);
            }
            at(&mut vm, s.issue, 0);
            let (old, keep) = (vm.stack()[2].clone(), vm.stack()[3].clone());
            let old = Issued::read(&mut vm, old);
            let keep = Issued::read(&mut vm, keep);
            at(&mut vm, s.write, 1);
            let new_value = vm.stack()[1].clone();
            let new = Issued::read(&mut vm, new_value);
            let (closures, cell) = graph(&mut vm).unwrap();
            let (frame, monitor) = heap::with_heap(&mut vm.host_context(), |h| {
                let monitor = h.alloc()?;
                for n in 0..8 {
                    h.set_named_scalar(monitor, &format!("pending-{n}"), Value::Float(1.0))?;
                }
                let frame = h.enter_roots(if marked_replacement { 5 } else { 4 })?;
                h.write_root(frame, 0, monitor)?;
                h.write_root(frame, 1, keep.table)?;
                h.write_closure_root(frame, 2, closures[0])?;
                h.write_closure_root(frame, 3, closures[1])?;
                if marked_replacement {
                    h.write_root(frame, 4, new.table)?;
                }
                Ok((frame, monitor))
            })
            .unwrap();
            heap::open_fixed_step(&mut vm.host_context()).unwrap();
            let before = (0..2048)
                .find_map(|_| {
                    heap::step_fixed_frames(&mut vm.host_context(), 1).unwrap();
                    let w = heap::saved_mark_watch(&vm.host_context())?;
                    if white_cell {
                        return (w.phase == "roots").then_some(w);
                    }
                    (w.phase == "gray"
                        && w.cursor_owner == Some(monitor.slot())
                        && w.cursor_index.is_some()
                        && heap::table_marked(&vm.host_context(), old.table))
                    .then_some(w)
                })
                .expect("real Roots or the other owner's Gray scan after scanning the shared cell");
            assert_eq!(
                heap::table_marked(&vm.host_context(), old.table),
                !white_cell
            );
            assert_eq!(
                heap::table_marked(&vm.host_context(), new.table),
                marked_replacement
            );
            let shades = !suppress && !white_cell && !marked_replacement;
            let meter = inspect(&mut vm, |h| h.scan_meter());
            at(&mut vm, s.write + 4, 1);
            let after = heap::saved_mark_watch(&vm.host_context()).unwrap();
            assert_eq!(
                (after.phase, after.cursor_owner, after.cursor_index),
                (before.phase, before.cursor_owner, before.cursor_index)
            );
            let delta = inspect(&mut vm, |h| h.scan_meter().parked_barrier_marks)
                - meter.parked_barrier_marks;
            assert_eq!(delta, u64::from(shades));
            assert_eq!(
                heap::table_marked(&vm.host_context(), new.table),
                shades || marked_replacement
            );
            assert_eq!(after.gray_len, before.gray_len + u32::from(shades));
            assert_eq!(
                inspect(&mut vm, |h| h.read_upvalue(closures[0])),
                Ok(new.table)
            );
            let base = child(&vm, s.invoke[0], 1);
            same(&new.value, &vm.locals()[base + s.capture[0]]);
            println!(
                "barrier suppressed={suppress}, white_cell={white_cell}, marked_replacement={marked_replacement}, shared cell={cell:?}, before={before:?}, after={after:?}, marks={delta}"
            );
            for _ in 0..2048 {
                if heap::fixed_step_idle(&mut vm.host_context()).unwrap() {
                    break;
                }
                heap::step_fixed_frames(&mut vm.host_context(), 32).unwrap();
            }
            assert!(heap::fixed_step_idle(&mut vm.host_context()).unwrap());
            heap::with_heap(&mut vm.host_context(), |h| h.leave_roots(frame)).unwrap();
            assert_eq!(inspect(&mut vm, |h| h.stats().collections), 2);
            if white_cell {
                old.closed(&mut vm);
            } else {
                old.live(&mut vm);
            }
            keep.control(&mut vm);
            if suppress {
                new.closed(&mut vm);
            } else {
                new.live(&mut vm);
                round(&mut vm, s.rounds[1], 0, 3, (4, 4, 2));
                if !white_cell {
                    old.closed(&mut vm);
                }
                new.live(&mut vm);
                keep.control(&mut vm);
                vm.clear_fuel();
                assert_eq!(run(&mut vm).unwrap(), VmStatus::Halted);
                assert_eq!(vm.stack(), [Value::Float(42.0)]);
            }
        }
    }

    #[test]
    fn shared_upvalue_disabled_preserves_execution_and_reset_isolates_authority() {
        let p = program();
        let s = Sites::read(&p);
        let mut vm = bound(p.clone());
        at(&mut vm, s.issue, 0);
        host_owner::set_collection_for_test(&mut vm.host_context(), Collection::Disabled);
        let old_value = vm.stack()[2].clone();
        let old = Issued::read(&mut vm, old_value);
        at(&mut vm, s.invoke[0], 0);
        let new_value = vm.stack()[1].clone();
        let new = Issued::read(&mut vm, new_value);
        assert!(graph(&mut vm).is_some());
        vm.clear_fuel();
        assert_eq!(run(&mut vm).unwrap(), VmStatus::Halted);
        assert_eq!(vm.stack(), [Value::Float(42.0)]);
        assert!(report(&mut vm).is_none());
        assert!(graph(&mut vm).is_none());
        inspect(&mut vm, |h| {
            let stats = h.stats();
            assert_eq!(
                (stats.collections, stats.peak_roots, stats.live_nodes),
                (0, 0, 8)
            );
        });
        old.live(&mut vm);
        new.live(&mut vm);
        let mut other = bound(p);
        at(&mut other, s.issue, 0);
        assert_eq!(
            inspect(&mut other, |h| h.published_token(old.table)),
            Err(HeapError::WrongDomain)
        );
        assert!(graph(&mut other).is_none());
        vm.reset_for_reuse().unwrap();
        assert!(graph(&mut vm).is_none());
        at(&mut vm, s.issue, 0);
        assert_eq!(
            inspect(&mut vm, |h| h.published_token(new.table)),
            Err(HeapError::WrongDomain)
        );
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
    fn shared_upvalue_refuses_non_writing_mark_and_release_windows() {
        for published in [false, true] {
            let p = program();
            let s = Sites::read(&p);
            let mut vm = bound(p);
            at(&mut vm, s.issue, 0);
            let (old, keep) = (vm.stack()[2].clone(), vm.stack()[3].clone());
            let old = Issued::read(&mut vm, old);
            let keep = Issued::read(&mut vm, keep);
            at(&mut vm, s.write, 1);
            let new_value = vm.stack()[1].clone();
            let new = Issued::read(&mut vm, new_value);
            let (closures, _) = graph(&mut vm).unwrap();
            let frame = heap::with_heap(&mut vm.host_context(), |h| {
                let frame = h.enter_roots(3)?;
                h.write_root(frame, 0, keep.table)?;
                h.write_closure_root(frame, 1, closures[0])?;
                h.write_closure_root(frame, 2, closures[1])?;
                Ok(frame)
            })
            .unwrap();
            heap::open_fixed_step(&mut vm.host_context()).unwrap();
            if published {
                assert!((0..1024).any(|_| matches!(
                    heap::step_fixed_frames(&mut vm.host_context(), 1).unwrap(),
                    heap::StepOutcome::Published { .. }
                )));
                assert!(!heap::table_marked(&vm.host_context(), new.table));
            }
            let snapshot = |vm: &mut Vm| {
                let mut host = vm.host_context();
                (
                    heap::saved_mark_watch(&host),
                    heap::saved_tail_state(&mut host).unwrap(),
                )
            };
            let before = snapshot(&mut vm);
            let expected = if published {
                assert_eq!(before.1.unwrap().phase, heap::SavedTailPhase::Release);
                HeapError::SweepPending
            } else {
                assert_eq!(before.0.unwrap().phase, "start");
                HeapError::MarkDenied
            };
            let base = child(&vm, s.invoke[0], 1);
            let before_token = inspect(&mut vm, |h| h.published_token(new.table));
            vm.clear_fuel();
            // Inspect the handler's refusal before the public terminal boundary
            // retires the ticket. No guest program or staged operands changed.
            let failure = vm.run();
            assert!(
                matches!(&failure, Err(VmError::HostError(m)) if *m == expected.to_string()),
                "{failure:?}"
            );
            assert_eq!(snapshot(&mut vm), before);
            assert_eq!(
                inspect(&mut vm, |h| (
                    h.read_upvalue(closures[0]),
                    h.current_frame()
                )),
                (Ok(old.table), Some(frame))
            );
            same(&old.value, &vm.locals()[base + s.capture[0]]);
            assert!(graph(&mut vm).is_some());
            old.live(&mut vm);
            assert_eq!(
                inspect(&mut vm, |h| h.published_token(new.table)),
                before_token
            );
            if !published {
                new.live(&mut vm);
            }
            keep.control(&mut vm);
        }
    }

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

    #[test]
    fn shared_upvalue_failed_fresh_close_retires_only_its_root_frame() {
        let p = program();
        let s = Sites::read(&p);
        let mut vm = bound(p);
        at(&mut vm, s.issue, 0);
        let (old, keep) = (vm.stack()[2].clone(), vm.stack()[3].clone());
        let old = Issued::read(&mut vm, old);
        let keep = Issued::read(&mut vm, keep);
        at(&mut vm, s.rounds[1], 0);
        let mut host = vm.host_context();
        let broken = heap::publish_guest(&mut host).unwrap();
        let wrong = host.push_resource(WrongCloseKind).unwrap().handle();
        let broken = Issued::read(&mut vm, broken);
        assert!(old.table.slot() < broken.table.slot());
        heap::with_heap(&mut vm.host_context(), |h| {
            h.unbind_token(broken.table)?;
            h.bind_token(broken.table, wrong.raw())
        })
        .unwrap();
        vm.clear_fuel();
        let failure = run(&mut vm).unwrap_err();
        assert!(
            matches!(&failure, VmError::HostError(message)
                if message.starts_with("lua heap scope error: host::scope: execution scope resource error: resource error [resource_type_mismatch] in resource::table:")
                && message.ends_with(&format!("(value: {})", wrong.raw()))),
            "{failure:?}"
        );
        println!("fresh collection close error: {failure:?}");
        let host = vm.host_context();
        let h = host.scope_state::<LuaHeap>().unwrap();
        assert_eq!(
            (
                h.current_frame(),
                h.stats().root_slots,
                h.stats().collections
            ),
            (None, 0, 1)
        );
        assert_eq!(h.published_token(old.table), Err(HeapError::StaleHandle));
        assert_eq!(h.published_token(broken.table), Ok(wrong.raw()));
        let error = host
            .borrow_resource_with_key::<LuaTableResource>(old.token, &LuaTableResource::key())
            .err()
            .unwrap();
        assert!(
            matches!(error.kind(), vm::HostContextErrorKind::Resource(e) if e.code() == vm::resource::ResourceErrorCode::ResourceAlreadyClosed)
        );
        assert!(graph(&mut vm).is_none());
        keep.control(&mut vm);
    }
}
