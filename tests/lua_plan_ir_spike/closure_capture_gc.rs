//! Real file compilation and production execution of the sealed Copy closure.
use crate::host_owner;
use pd_vm_compat_frontends::strict_lua_compile_options;
use std::path::{Path, PathBuf};
use vm::{
    BuiltinFunction, CallableKind, CallableTarget, CaptureBindingMode, HostImportSchema,
    HostParamPassing, HostTypeSchema, OpCode, TypeSchema, Value,
};

const SOURCE: &str = include_str!("../fixtures/luajit/strict-closure-capture-gc/escaped-table.lua");
fn is_call(insn: &super::Decoded, index: u16, argc: u8) -> bool {
    insn.1 == OpCode::Call && insn.2 == [index as u8, (index >> 8) as u8, argc]
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-closure-capture-gc/escaped-table.lua")
}

fn file_program() -> vm::Program {
    let compiled =
        vm::compile_source_file_with_options(fixture(), strict_lua_compile_options().unwrap())
            .expect("Core file compiler");
    let wire = vm::vmbc::encode_program(&compiled.program).expect("encode production program");
    vm::vmbc::decode_program(&wire).expect("decode production program")
}

#[test]
fn closure_capture_crosses_real_collections_and_retires() {
    let mut vm = super::bind_cold_program(file_program());
    assert_eq!(
        pd_vm_compat_frontends::LuaCollection::run_vm(&mut vm, None).unwrap(),
        vm::VmStatus::Halted
    );
    assert_eq!(vm.stack(), [Value::Float(49.0)]);
    for omission in [
        None,
        Some(Omission::ClosedRoot),
        Some(Omission::ClosureEdge),
        Some(Omission::CellEdge),
        Some(Omission::ActiveRoot),
    ] {
        observe_execution(omission, false);
    }
    observe_execution(None, true);
}

use crate::heap::{GuestClass, HeapError, LuaHeap, LuaTableResource, TableRef};
use host_owner::closure_capture_gc::{self as owner, Omission};
use std::sync::Arc;
use vm::{ResourceHandle, Vm, VmError, VmStatus, VmYieldReason};

fn bound(program: vm::Program) -> Vm {
    let mut vm = Vm::new_with_jit_config(
        program,
        vm::JitConfig {
            enabled: false,
            ..vm::JitConfig::default()
        },
    );
    let mut registry = vm::HostFunctionRegistry::empty();
    host_owner::register(&mut registry).unwrap();
    registry.bind_vm_cached(&mut vm).unwrap();
    vm
}

fn run(vm: &mut Vm) -> Result<VmStatus, VmError> {
    host_owner::Collection::run_vm(vm, None)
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

fn sample(vm: &mut Vm) -> (u32, u64) {
    inspect(vm, |heap| {
        let stats = heap.stats();
        assert_eq!((stats.root_slots, stats.live_roots), (0, 0));
        (stats.collections, heap.scan_meter().mark_passes)
    })
}

fn collected(vm: &mut Vm, previous: (u32, u64)) -> (u32, u64) {
    let now = sample(vm);
    assert_eq!(now, (previous.0 + 1, previous.1 + 1));
    now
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
        let (table, token) = inspect(vm, |heap| {
            let GuestClass::Table(table) = heap.guest_class(&value) else {
                panic!("original table")
            };
            (
                table,
                ResourceHandle::from_raw(heap.published_token(table).unwrap()).unwrap(),
            )
        });
        let issued = Self {
            value,
            table,
            token,
        };
        issued.live(vm);
        issued
    }

    fn live(&self, vm: &mut Vm) {
        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().unwrap();
        assert!(matches!(heap.guest_class(&self.value), GuestClass::Table(t) if t == self.table));
        assert_eq!(heap.published_token(self.table), Ok(self.token.raw()));
        assert_eq!(
            host.borrow_resource_with_key::<LuaTableResource>(self.token, &LuaTableResource::key())
                .unwrap()
                .get()
                .table(),
            self.table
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
        let Err(error) =
            host.borrow_resource_with_key::<LuaTableResource>(self.token, &LuaTableResource::key())
        else {
            panic!("original token remains open")
        };
        assert!(
            matches!(error.kind(), vm::HostContextErrorKind::Resource(e) if e.code() == vm::resource::ResourceErrorCode::ResourceAlreadyClosed),
            "{error}"
        );
    }
}

fn observe_execution(omission: Option<Omission>, epoch: bool) {
    let program = file_program();
    let code = super::decode_vmbc(&program.code);
    let calls = |index: u16, argc| code.iter().filter(move |i| is_call(i, index, argc));
    let issue = calls(2, 2).next().unwrap().0;
    let g1 = calls(3, 2).next().unwrap().0;
    let g2 = calls(4, 2).next().unwrap().0;
    let g3 = calls(6, 1).next().unwrap().0;
    let read = calls(5, 2).next().unwrap().0;
    let invoke_index = code.iter().position(|i| i.1 == OpCode::CallValue).unwrap();
    let invoke = code[invoke_index].0;
    let continuation = code[invoke_index + 1].0;
    let f_slot = usize::from(code[invoke_index - 2].2[0]);
    let keep_slot = usize::from(code[invoke_index - 1].2[0]);
    let result_slot = usize::from(code[invoke_index + 1].2[0]);
    let orphan_alloc = calls(0, 0).nth(2).unwrap().0;
    let orphan_slot = usize::from(code.iter().find(|i| i.0 == orphan_alloc + 4).unwrap().2[0]);
    let active = program.function_regions[1].start_ip as usize;
    let proto = &program.callable_prototypes[0];
    let (source, capture, param) = (
        usize::from(proto.capture_source_slots[0]),
        usize::from(proto.capture_slots[0]),
        usize::from(proto.parameter_slots[0]),
    );
    let mut vm = bound(program);
    if let Some(omission) = omission {
        owner::omit(&mut vm, omission);
    }
    vm.set_fuel_check_interval(1).unwrap();
    at(&mut vm, issue, 0);
    let [Value::Callable(f), t] = vm.stack() else {
        panic!("staged issue arguments")
    };
    let f = f.clone();
    let (t, keep, orphan) = (
        t.clone(),
        vm.locals()[keep_slot].clone(),
        vm.locals()[orphan_slot].clone(),
    );
    let t = Issued::read(&mut vm, t);
    let keep = Issued::read(&mut vm, keep);
    let orphan = Issued::read(&mut vm, orphan);
    let before = sample(&mut vm);
    assert_eq!(before, (0, 0));
    at(&mut vm, g1, 0);
    assert_eq!(vm.locals()[source], Value::Null);
    assert_eq!(vm.locals()[orphan_slot], Value::Null);
    let (Some((closure, cell)), 0) = owner::observe(&mut vm) else {
        panic!("one issued graph")
    };
    inspect(&mut vm, |heap| {
        assert_eq!(heap.upvalue_of(closure), Ok(cell));
        assert_eq!(heap.read_upvalue(closure), Ok(t.table));
        assert_eq!((heap.stats().live_nodes, heap.stats().live_edges), (5, 5));
    });
    at(&mut vm, invoke, 0);
    let g1_sample = collected(&mut vm, before);
    orphan.closed(&mut vm);
    keep.live(&mut vm);
    let [Value::Callable(callee), argument] = vm.stack() else {
        panic!("staged CallValue")
    };
    assert!(Arc::ptr_eq(&f, callee));
    same(&keep.value, argument);
    let early = matches!(
        omission,
        Some(Omission::ClosedRoot | Omission::ClosureEdge | Omission::CellEdge)
    );
    if early {
        t.closed(&mut vm);
    } else {
        t.live(&mut vm);
    }
    assert_eq!(owner::observe(&mut vm).1, usize::from(early));
    if epoch {
        let frames = vm.execution_frames();
        vm.clear_fuel();
        vm.set_epoch_check_interval(1).unwrap();
        vm.set_epoch_deadline(0).unwrap();
        assert_eq!(run(&mut vm).unwrap(), VmStatus::Yielded);
        assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Epoch));
        assert_eq!(
            (vm.ip(), vm.call_depth(), vm.execution_frames()),
            (invoke, 0, frames)
        );
        assert_eq!(sample(&mut vm), g1_sample);
        vm.clear_epoch_deadline();
    }
    at(&mut vm, active, 1);
    let frames = vm.execution_frames();
    let [root, child] = frames.as_slice() else {
        panic!("root Halt and one child: {frames:?}")
    };
    assert_eq!(root.continuation, vm::vm::VmFrameContinuation::Halt);
    assert_eq!(
        child.continuation,
        vm::vm::VmFrameContinuation::ResumeBytecode {
            return_ip: continuation
        }
    );
    assert_eq!(child.prototype_id, Some(0));
    same(&t.value, &vm.locals()[child.local_base + capture]);
    same(&keep.value, &vm.locals()[child.local_base + param]);
    assert_eq!(sample(&mut vm), g1_sample);
    at(&mut vm, g2, 1);
    let [captured, parameter] = vm.stack() else {
        panic!("staged child host args")
    };
    same(&t.value, captured);
    same(&keep.value, parameter);
    if early {
        vm.clear_fuel();
        assert!(
            matches!(run(&mut vm), Err(VmError::HostError(message)) if message == HeapError::StaleHandle.to_string())
        );
        assert_eq!(vm.ip(), g2 + 4);
        assert_eq!(sample(&mut vm), g1_sample);
        t.closed(&mut vm);
        keep.live(&mut vm);
        assert_eq!(owner::observe(&mut vm), (None, 1));
        println!(
            "{omission:?}: G1 {g1_sample:?}, {:?} token {} closed, {:?} live; G2 rejected original generation",
            t.table,
            t.token.raw(),
            keep.table
        );
        return;
    }
    at(&mut vm, continuation, 0);
    let g2_sample = collected(&mut vm, g1_sample);
    assert_eq!(
        owner::observed_active_frame(&mut vm),
        Some((2, child.clone()))
    );
    assert_eq!(vm.stack().len(), 1);
    same(&t.value, &vm.stack()[0]);
    keep.live(&mut vm);
    if omission.is_some() {
        assert_eq!(owner::observe(&mut vm), (None, 1));
        t.closed(&mut vm);
        at(&mut vm, read, 0);
        vm.clear_fuel();
        assert!(
            matches!(run(&mut vm), Err(VmError::HostError(message)) if message == "numeric read owner is not a live Lua table")
        );
        assert_eq!(vm.ip(), read + 4);
        assert_eq!(sample(&mut vm), g2_sample);
        println!(
            "{omission:?}: G2 {g2_sample:?}, {:?} token {} closed, {:?} live; caller numeric read rejected",
            t.table,
            t.token.raw(),
            keep.table
        );
        return;
    }
    t.live(&mut vm);
    inspect(&mut vm, |heap| {
        assert!(heap.closure_alive(closure) && heap.upvalue_alive(cell));
        assert_eq!(heap.read_upvalue(closure), Ok(t.table));
    });
    at(&mut vm, read + 4, 0);
    assert_eq!(vm.stack(), [Value::Float(42.0)]);
    at(&mut vm, g3, 0);
    assert_eq!(vm.locals()[f_slot], Value::Null);
    assert_eq!(vm.locals()[result_slot], Value::Null);
    let [Value::Array(packet)] = vm.stack() else {
        panic!("G3 root packet")
    };
    assert_eq!(packet.len(), 1);
    same(&keep.value, &packet[0]);
    at(&mut vm, g3 + 4, 0);
    let g3_sample = collected(&mut vm, g2_sample);
    assert_eq!(owner::observe(&mut vm), (None, 0));
    t.closed(&mut vm);
    keep.live(&mut vm);
    inspect(&mut vm, |heap| {
        assert!(!heap.closure_alive(closure) && !heap.upvalue_alive(cell));
        assert_eq!(heap.number_value(keep.table, 1.0), Ok(Value::Float(7.0)));
        assert_eq!(heap.stats().peak_roots, 2);
    });
    vm.clear_fuel();
    assert_eq!(run(&mut vm).unwrap(), VmStatus::Halted);
    assert_eq!(vm.stack(), [Value::Float(49.0)]);
    println!(
        "positive epoch={epoch} G1={g1_sample:?} G2={g2_sample:?} G3={g3_sample:?} retired {:?} token {} and {closure:?}/{cell:?}, keep {:?}",
        t.table,
        t.token.raw(),
        keep.table
    );
}

fn root_call(program: &vm::Program, import: u16) -> usize {
    super::decode_vmbc(&program.code)
        .iter()
        .find(|i| is_call(i, import, 2))
        .unwrap()
        .0
}

#[test]
fn issue_preflight_refusals_leave_original_heap_and_tokens_intact() {
    for error in [
        HeapError::NodeCapacity,
        HeapError::EdgeCapacity,
        HeapError::GenerationExhausted,
        HeapError::RootCapacity,
        HeapError::MarkDenied,
        HeapError::SweepPending,
    ] {
        let program = file_program();
        let issue = root_call(&program, 2);
        let mut vm = bound(program);
        vm.set_fuel_check_interval(1).unwrap();
        at(&mut vm, issue, 0);
        let value = vm.stack()[1].clone();
        let table = Issued::read(&mut vm, value);
        let keep_slot = super::decode_vmbc(&vm.program().code)[1].2[0] as usize;
        let value = vm.locals()[keep_slot].clone();
        let keep = Issued::read(&mut vm, value);
        let mut host = vm.host_context();
        let heap = host.scope_state_mut::<LuaHeap>().unwrap();
        let mut limits = heap.limits_for_test();
        match error {
            HeapError::NodeCapacity => limits.nodes = 4,
            HeapError::EdgeCapacity => limits.edges = 4,
            HeapError::GenerationExhausted => limits.max_generation = 0,
            HeapError::RootCapacity => limits.roots = 1,
            HeapError::MarkDenied => crate::heap::open_saved_mark_for_test(&mut host).unwrap(),
            HeapError::SweepPending => {
                let frame = heap.enter_roots(2).unwrap();
                heap.write_root(frame, 0, table.table).unwrap();
                heap.write_root(frame, 1, keep.table).unwrap();
                assert!(matches!(
                    crate::heap::collect_until_published(&mut host).unwrap(),
                    crate::heap::PublishedBoundary::Published { .. }
                ));
            }
            _ => unreachable!(),
        }
        let heap = host.scope_state_mut::<LuaHeap>().unwrap();
        heap.constrain_capture_limits(limits);
        let before = (heap.stats(), heap.scan_meter(), heap.scheduler_state());
        let resources = host.resource_count();
        vm.clear_fuel();
        assert!(
            matches!(run(&mut vm), Err(VmError::HostError(message)) if message == error.to_string()),
            "{error}"
        );
        assert_eq!(vm.ip(), issue + 4);
        assert_eq!(owner::observe(&mut vm), (None, 0));
        inspect(&mut vm, |heap| {
            assert_eq!(
                (heap.stats(), heap.scan_meter(), heap.scheduler_state()),
                before
            )
        });
        assert_eq!(vm.host_context().resource_count(), resources);
        table.live(&mut vm);
        keep.live(&mut vm);
    }
}

#[test]
fn close_failure_retires_roots_and_keeps_the_original_close_prefix() {
    let program = file_program();
    let g1 = root_call(&program, 3);
    let issue = root_call(&program, 2);
    let code = super::decode_vmbc(&program.code);
    let orphan_write = code.iter().rposition(|i| is_call(i, 1, 3)).unwrap();
    let orphan_slot = usize::from(code[orphan_write + 1].2[0]);
    let mut vm = bound(program);
    vm.set_fuel_check_interval(1).unwrap();
    at(&mut vm, issue, 0);
    let orphan_value = vm.locals()[orphan_slot].clone();
    let orphan = Issued::read(&mut vm, orphan_value);
    let t_value = vm.stack()[1].clone();
    let t = Issued::read(&mut vm, t_value);
    at(&mut vm, g1, 0);
    let value = crate::heap::publish_guest(&mut vm.host_context()).unwrap();
    let fault = Issued::read(&mut vm, value);
    let value = crate::heap::publish_guest(&mut vm.host_context()).unwrap();
    let suffix = Issued::read(&mut vm, value);
    let (foreign, expected) = {
        struct Foreign;
        impl vm::resource::HostResource for Foreign {}
        let mut host = vm.host_context();
        let foreign = host.push_resource(Foreign).unwrap().handle();
        let original = host
            .close_resource::<LuaTableResource>(foreign, vm::ResourceCloseReason::Requested)
            .unwrap_err();
        let heap = host.scope_state_mut::<LuaHeap>().unwrap();
        heap.unbind_token(fault.table).unwrap();
        heap.bind_token(fault.table, foreign.raw()).unwrap();
        (foreign, HeapError::Scope(original.to_string()).to_string())
    };
    let before = inspect(&mut vm, |heap| {
        (heap.scheduler_state(), heap.stats().collections)
    });
    vm.clear_fuel();
    let result = run(&mut vm);
    assert!(
        matches!(&result, Err(VmError::HostError(message)) if message == &expected),
        "{result:?}"
    );
    assert_eq!(vm.ip(), g1 + 4);
    assert_eq!(owner::observe(&mut vm), (None, 0));
    inspect(&mut vm, |heap| {
        assert_eq!((heap.scheduler_state(), heap.stats().collections), before);
        assert_eq!((heap.stats().root_slots, heap.stats().live_roots), (0, 0));
        assert!(!heap.has_sweep_tail());
        assert_eq!(
            heap.slot_generation(orphan.table.slot()),
            Some(orphan.table.generation())
        );
        assert_eq!(
            heap.published_token(orphan.table),
            Err(HeapError::StaleHandle)
        );
        assert_eq!(heap.published_token(fault.table), Ok(foreign.raw()));
    });
    let mut host = vm.host_context();
    let Err(error) =
        host.borrow_resource_with_key::<LuaTableResource>(orphan.token, &LuaTableResource::key())
    else {
        panic!("close prefix never executed");
    };
    assert!(
        matches!(error.kind(), vm::HostContextErrorKind::Resource(e) if e.code() == vm::resource::ResourceErrorCode::ResourceAlreadyClosed)
    );
    assert_eq!(
        host.borrow_resource_with_key::<LuaTableResource>(fault.token, &LuaTableResource::key())
            .unwrap()
            .get()
            .table(),
        fault.table
    );
    let heap = host.scope_state_mut::<LuaHeap>().unwrap();
    heap.unbind_token(fault.table).unwrap();
    heap.bind_token(fault.table, fault.token.raw()).unwrap();
    suffix.live(&mut vm);
    t.live(&mut vm);
}

#[test]
fn disabled_owner_and_reused_scope_do_not_confuse_old_identities() {
    let program = file_program();
    let issue = root_call(&program, 2);
    let mut vm = bound(program);
    host_owner::install(&mut vm, host_owner::Collection::Disabled).unwrap();
    vm.set_fuel_check_interval(1).unwrap();
    at(&mut vm, issue, 0);
    let value = vm.stack()[1].clone();
    let old = Issued::read(&mut vm, value);
    vm.clear_fuel();
    assert_eq!(run(&mut vm).unwrap(), VmStatus::Halted);
    assert_eq!(vm.stack(), [Value::Float(49.0)]);
    assert_eq!(sample(&mut vm), (0, 0));
    old.live(&mut vm);
    assert_eq!(owner::observe(&mut vm), (None, 0));
    let verify_other = |other: &mut Vm| {
        other.set_fuel_check_interval(1).unwrap();
        at(other, issue, 0);
        let value = other.stack()[1].clone();
        let new = Issued::read(other, value);
        assert_ne!(new.table.domain(), old.table.domain());
        inspect(other, |heap| {
            assert!(!matches!(
                heap.guest_class(&old.value),
                GuestClass::Table(_)
            ));
            assert_eq!(heap.published_token(old.table), Err(HeapError::WrongDomain));
        });
        assert!(
            other
                .host_context()
                .borrow_resource_with_key::<LuaTableResource>(old.token, &LuaTableResource::key())
                .is_err()
        );
        assert_eq!(owner::observe(other), (None, 0));
        other.clear_fuel();
        assert_eq!(run(other).unwrap(), VmStatus::Halted);
        assert_eq!(other.stack(), [Value::Float(49.0)]);
        assert_eq!(sample(other), (3, 3));
        new.closed(other);
    };
    verify_other(&mut bound(file_program()));
    vm.reset_for_reuse().unwrap();
    verify_other(&mut vm);
}

#[test]
fn source_compiles_to_typed_copy_closure() {
    assert_eq!(std::fs::read(fixture()).unwrap(), SOURCE.as_bytes());
    let main = host_owner::catalog().unwrap();
    let plan = super::plan::seal_source(SOURCE, &main).expect("production resolver seal");
    let b = plan.budget();
    println!("source budget={b:?}");
    assert_eq!(
        (
            b.source_bytes,
            b.blocks,
            b.bindings,
            b.call_sites,
            b.host_calls,
            b.instructions,
            b.locals
        ),
        (380, 4, 8, 4, 12, 21, 13)
    );
    let program = file_program();
    let code = super::decode_vmbc(&program.code);
    println!(
        "physical root local_count={}; regions={:?}; prototypes={:?}",
        program.local_count, program.function_regions, program.callable_prototypes
    );
    println!("decoded imports={:?}", program.host_import_schemas());
    assert!(program.exported_callables.is_empty());
    let [proto] = program.callable_prototypes.as_slice() else {
        panic!("one real closure prototype")
    };
    assert_eq!(proto.kind, CallableKind::Closure);
    assert_eq!(proto.target, CallableTarget::ScriptFunction(0));
    assert_eq!(proto.arity, 1);
    assert_eq!(proto.capture_modes, [CaptureBindingMode::Copy]);
    assert_eq!(proto.self_slot, None);
    let t = TypeSchema::Array(Box::new(TypeSchema::Unknown));
    assert_eq!(
        proto.schema,
        Some(TypeSchema::Callable {
            params: vec![t.clone()],
            result: Box::new(t)
        })
    );
    let ([capture_source], [capture], [parameter]) = (
        proto.capture_source_slots.as_slice(),
        proto.capture_slots.as_slice(),
        proto.parameter_slots.as_slice(),
    ) else {
        panic!("one source, capture and parameter")
    };
    assert_ne!(capture, parameter);
    assert!(usize::from(*capture_source) < program.local_count);
    assert!(
        [capture, parameter]
            .into_iter()
            .all(|&s| usize::from(s) < proto.frame_local_count)
    );
    let [root, child] = program.function_regions.as_slice() else {
        panic!("root and real child only")
    };
    assert_eq!(
        (root.start_ip, root.end_ip, root.prototype_id),
        (0, child.start_ip, None)
    );
    assert_eq!(child.prototype_id, Some(0));
    assert_eq!(child.end_ip as usize, program.code.len());
    let [script] = program.script_functions.as_slice() else {
        panic!("one script child")
    };
    assert_eq!(
        (script.entry_ip, script.end_ip),
        (child.start_ip, child.end_ip)
    );
    let private = host_owner::closure_capture_gc::catalog().unwrap();
    let expected_names = [
        "lua_internal::new_table",
        "lua_internal::set_edge",
        "lua_internal::issue_closed_capture",
        "lua_internal::collect_closed_capture",
        "lua_internal::collect_active_capture",
        "lua_internal::read_number",
        "lua_internal::collect",
    ];
    assert_eq!(
        program
            .imports
            .iter()
            .map(|import| import.name.as_str())
            .collect::<Vec<_>>(),
        expected_names
    );
    assert_ne!(private.fingerprint(), main.fingerprint());
    let ht = HostTypeSchema::Array(Box::new(HostTypeSchema::Unknown));
    let hf = HostTypeSchema::Callable {
        params: vec![ht.clone()],
        result: Box::new(ht.clone()),
    };
    let private_schemas = [
        (
            2,
            [("f", hf.clone()), ("captured", ht.clone())],
            HostTypeSchema::Null,
        ),
        (3, [("f", hf), ("keep", ht.clone())], HostTypeSchema::Float),
        (
            4,
            [("captured", ht.clone()), ("keep", ht)],
            HostTypeSchema::Float,
        ),
    ];
    for (i, args, ret) in private_schemas {
        let name = expected_names[i];
        assert!(main.function(name).is_none());
        let schema = program.host_import_schemas()[i].as_ref().unwrap();
        assert_eq!(schema.fingerprint, private.fingerprint());
        assert_eq!(schema.params.len(), args.len());
        for (actual, (n, ty)) in schema.params.iter().zip(args) {
            assert_eq!(
                (&*actual.name, &actual.schema, actual.passing),
                (n, &ty, HostParamPassing::Value)
            );
        }
        assert_eq!(schema.return_type, ret);
    }
    for i in [0, 1, 5, 6] {
        let function = main.function(expected_names[i]).unwrap();
        assert_eq!(
            program.host_import_schemas()[i],
            Some(HostImportSchema::from_function(&main, function))
        );
    }
    let bind = code
        .iter()
        .enumerate()
        .filter(|(_, i)| is_call(i, BuiltinFunction::BindCallable.call_index(), 2))
        .map(|(i, _)| i)
        .collect::<Vec<_>>();
    let [bind] = bind.as_slice() else {
        panic!("one BindCallable")
    };
    let bind = *bind;
    let prefix = &code[bind - 4..=bind + 1];
    assert_eq!(prefix[0].1, OpCode::Ldc);
    let literal = u32::from_le_bytes(prefix[0].2.as_slice().try_into().unwrap()) as usize;
    assert_eq!(program.constants[literal], Value::Int(0));
    assert!(is_call(
        &prefix[1],
        BuiltinFunction::ArrayNew.call_index(),
        0
    ));
    assert_eq!(
        (prefix[2].1, &prefix[2].2[..]),
        (OpCode::Ldloc, &[*capture_source as u8][..])
    );
    assert!(is_call(
        &prefix[3],
        BuiltinFunction::ArrayPush.call_index(),
        2
    ));
    assert_eq!(prefix[5].1, OpCode::Stloc);
    let f = prefix[5].2[0];
    assert_eq!(code[bind + 2].2, [f]);
    assert_eq!(code[bind + 3].2, [*capture_source as u8]);
    assert!(is_call(&code[bind + 4], 2, 2));
    let calls = code
        .iter()
        .enumerate()
        .filter(|(_, i)| i.1 == OpCode::CallValue)
        .collect::<Vec<_>>();
    let [(position, invoke)] = calls.as_slice() else {
        panic!("one CallValue")
    };
    assert_eq!(invoke.2, [1]);
    assert_eq!(code[position - 2].1, OpCode::Ldloc);
    assert_eq!(code[position - 2].2, [f]);
    assert_eq!(code[position - 1].1, OpCode::Ldloc);
    let keep = code[position - 1].2[0];
    assert_ne!(keep, *capture_source as u8);
    assert_eq!(code[position + 1].1, OpCode::Stloc);
    let continuation = invoke.0 + 1 + OpCode::CallValue.operand_len();
    assert_eq!(continuation, code[position + 1].0);
    assert!(continuation < child.start_ip as usize);
    let child_code = code
        .iter()
        .filter(|i| i.0 >= child.start_ip as usize)
        .collect::<Vec<_>>();
    let [cap_load, param_load, g2, discard, ret_load, ret] = child_code.as_slice() else {
        panic!("complete straight-line child continuation: {child_code:?}")
    };
    assert_eq!(
        (cap_load.1, &cap_load.2[..]),
        (OpCode::Ldloc, &[*capture as u8][..])
    );
    assert_eq!(
        (param_load.1, &param_load.2[..]),
        (OpCode::Ldloc, &[*parameter as u8][..])
    );
    assert!(is_call(g2, 4, 2));
    assert_eq!(discard.1, OpCode::Stloc);
    assert!(![capture, parameter].contains(&&u16::from(discard.2[0])));
    assert_eq!(
        (ret_load.1, &ret_load.2[..]),
        (OpCode::Ldloc, &[*capture as u8][..])
    );
    assert_eq!(ret.1, OpCode::Ret);
    let (g1_pos, g1) = code
        .iter()
        .enumerate()
        .find(|(_, i)| is_call(i, 3, 2))
        .unwrap();
    assert_eq!(
        (code[g1_pos - 2].1, &code[g1_pos - 2].2[..]),
        (OpCode::Ldloc, &[f][..])
    );
    assert_eq!(
        (code[g1_pos - 1].1, &code[g1_pos - 1].2[..]),
        (OpCode::Ldloc, &[keep][..])
    );
    let prior_store = code[..g1_pos]
        .iter()
        .rposition(|i| i.1 == OpCode::Stloc && i.2 == [*capture_source as u8])
        .unwrap();
    let (previous, store) = (&code[prior_store - 1], &code[prior_store]);
    assert_eq!(previous.1, OpCode::Ldc);
    let literal = u32::from_le_bytes(previous.2.as_slice().try_into().unwrap()) as usize;
    assert_eq!(program.constants[literal], Value::Null);
    assert!(store.0 > code[bind + 4].0);
    println!(
        "BindCallable ip={}, CallValue ip={} continuation={}, child entry={}, G2 call={} host-next={}, Ret ip={}, G1 call={}, t clear store ip={}",
        code[bind].0, invoke.0, continuation, child.start_ip, g2.0, discard.0, ret.0, g1.0, store.0
    );
}
