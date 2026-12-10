//! Compare automatic collection and a stopped scheduler at the same decoded source allocation.
use std::{path::Path, sync::Arc};

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{JitConfig, OpCode, Program, ResourceHandle, Value, Vm, VmStatus, VmYieldReason};

use crate::heap::{self, GuestClass, LuaHeap, LuaTableResource, SavedTailPhase, TableRef};
use crate::host_owner::{self, Collection, NEW_TABLE_AT_SAFEPOINT};

fn bound(bytes: &[u8]) -> Vm {
    let mut vm = Vm::new_with_jit_config(
        vm::vmbc::decode_program(bytes).unwrap(),
        JitConfig {
            enabled: false,
            ..JitConfig::default()
        },
    );
    let mut registry = vm::HostFunctionRegistry::empty();
    host_owner::register(&mut registry).unwrap();
    registry.bind_vm_cached(&mut vm).unwrap();
    vm.set_fuel_check_interval(1).unwrap();
    vm
}

fn pause(vm: &mut Vm, ip: usize) {
    for _ in 0..2 * vm.program().code.len() {
        vm.set_fuel(1);
        assert_eq!(Collection::run_vm(vm, None).unwrap(), VmStatus::Yielded);
        assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
        if vm.ip() == ip {
            assert_eq!(vm.call_depth(), 0);
            return;
        }
    }
    panic!("did not reach decoded instruction {ip}");
}

fn sites(program: &Program) -> (usize, usize, usize) {
    let op = super::import_index(program, NEW_TABLE_AT_SAFEPOINT);
    let set_edge = super::import_index(program, "lua_internal::set_edge");
    let schema = program.host_import_schemas()[op].as_ref().unwrap();
    assert_eq!(schema.name, NEW_TABLE_AT_SAFEPOINT);
    assert_eq!(schema.arity(), 1);
    let code = super::decode_vmbc(&program.code);
    let [alloc]: [usize; 1] = code
        .iter()
        .enumerate()
        .filter_map(|(i, (_, opcode, args))| {
            (*opcode == OpCode::Call && super::call_import(args) == op).then_some(i)
        })
        .collect::<Vec<_>>()
        .try_into()
        .expect("one production allocation safepoint");
    assert_eq!(code[alloc].2[2], 1);
    assert_eq!(code[alloc + 1].1, OpCode::Stloc);
    let [(write, _, args)] = code[alloc + 1..]
        .iter()
        .filter(|(_, opcode, args)| *opcode == OpCode::Call && super::call_import(args) == set_edge)
        .collect::<Vec<_>>()[..]
    else {
        panic!("exactly one initializer write after the allocation");
    };
    assert_eq!(args[2], 3);
    (code[alloc].0, code[alloc + 1].0, *write)
}

fn checked(owner: &LuaHeap, value: &Value) -> TableRef {
    match owner.guest_class(value) {
        GuestClass::Table(table) => table,
        other => panic!("expected a live issued table, got {other:?}"),
    }
}

#[test]
fn allocation_pulse_preserves_source_graph_and_clears_only_the_weak_orphan() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/allocation-safepoint-source-roots.lua");
    let program =
        vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
            .expect("production strict file must compile")
            .program;
    let (allocation, result, write) = sites(&program);
    let bytes = vm::vmbc::encode_program(&program).unwrap();

    for stopped in [false, true] {
        let mut vm = bound(&bytes);
        pause(&mut vm, allocation);
        let [Value::Array(packet)] = vm.stack() else {
            panic!("the actual allocation stages one root packet");
        };
        let packet = Arc::clone(packet);
        let (root, weak, mode, child, orphan, token, before, meter) = {
            let host = vm.host_context();
            let heap = host.scope_state::<LuaHeap>().unwrap();
            let [root, weak, mode] = packet.as_slice() else {
                panic!("three source roots: root, weak and mode");
            };
            let (root, weak, mode) = (
                checked(heap, root),
                checked(heap, weak),
                checked(heap, mode),
            );
            let child = checked(heap, &heap.named_value(root, "child").unwrap());
            let orphan = checked(heap, &heap.number_value(weak, 1.0).unwrap());
            assert!(![root, weak, mode].contains(&child));
            assert!(![root, weak, mode, child].contains(&orphan));
            assert_eq!(heap.metatable(weak).unwrap(), Some(mode));
            assert_eq!(heap.number_value(child, 1.0).unwrap(), Value::Float(41.0));
            assert_eq!(
                checked(heap, &heap.named_value(orphan, "self").unwrap()),
                orphan
            );
            assert!(heap.scheduler_due(), "the unmodified scheduler is due");
            let token = ResourceHandle::from_raw(heap.published_token(orphan).unwrap()).unwrap();
            let payload = host
                .borrow_resource_with_key::<LuaTableResource>(token, &LuaTableResource::key())
                .unwrap();
            assert_eq!(payload.get().table(), orphan);
            (
                root,
                weak,
                mode,
                child,
                orphan,
                token,
                heap.stats(),
                heap.scan_meter(),
            )
        };
        assert_eq!(
            (before.live_nodes, before.collections, before.live_roots),
            (5, 0, 0)
        );
        assert!(heap::saved_mark_query(&vm.host_context()).is_none());
        assert!(
            heap::saved_tail_state(&mut vm.host_context())
                .unwrap()
                .is_none()
        );
        if stopped {
            // Change only this VM's scheduler through the owner API used by
            // collectgarbage('stop'). The bound adapter and VMBC stay untouched.
            heap::with_heap(&mut vm.host_context(), |heap| {
                heap.scheduler_stop();
                assert!(!heap.scheduler_due());
                Ok(())
            })
            .unwrap();
        }

        pause(&mut vm, result);
        let [carrier @ Value::Array(_)] = vm.stack() else {
            panic!("one issued allocation result on the operand stack");
        };
        let carrier = carrier.clone();
        let mut host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().unwrap();
        let fresh = checked(heap, &carrier);
        assert!(![root, weak, mode, child, orphan].contains(&fresh));
        assert_eq!(heap.number_value(fresh, 1.0).unwrap(), Value::Null);
        assert_eq!(heap.stats().node_slots, before.node_slots + 1);
        assert_eq!(
            heap.stats().collections,
            before.collections,
            "publication is not completion"
        );
        let after = heap.scan_meter();
        let weak_value = heap.number_value(weak, 1.0).unwrap();
        if stopped {
            assert_eq!(after, meter, "stopped allocation must not scan");
            assert_eq!(checked(heap, &weak_value), orphan);
        } else {
            assert_eq!(
                after.mark_passes,
                meter.mark_passes + 1,
                "due allocation must run a real mark"
            );
            assert_eq!(after.weak_values_cleared, meter.weak_values_cleared + 1);
            assert_eq!(weak_value, Value::Null);
            assert!(heap::table_marked(&host, fresh));
        }
        assert!(heap::saved_mark_query(&host).is_none());
        let tail = heap::saved_tail_state(&mut host).unwrap();
        assert_eq!(
            tail.as_ref().map(|tail| tail.phase),
            (!stopped).then_some(SavedTailPhase::Release)
        );

        pause(&mut vm, write);
        let [Value::Array(receiver), Value::Float(1.0), Value::Float(7.0)] = vm.stack() else {
            panic!("the source initializer stages its receiver, index and payload");
        };
        let Value::Array(issued) = &carrier else {
            unreachable!()
        };
        assert!(
            Arc::ptr_eq(receiver, issued),
            "initializer uses the actual allocation result"
        );
        vm.clear_fuel();
        assert_eq!(Collection::run_vm(&mut vm, None).unwrap(), VmStatus::Halted);
        assert_eq!(vm.stack(), &[Value::Float(9.0)]);
        assert_eq!(
            heap::saved_tail_state(&mut vm.host_context()).unwrap(),
            tail
        );

        // This legacy host publishes weak clearing before returning; only
        // finish its existing Release tail, without supplying any new roots.
        if !stopped {
            let mut host = vm.host_context();
            for _ in 0..16 {
                if let heap::StepOutcome::Completed(_) =
                    heap::step_fixed_frames(&mut host, 4).unwrap()
                {
                    break;
                }
            }
            assert!(heap::saved_tail_state(&mut host).unwrap().is_none());
        }
        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().unwrap();
        assert_eq!(
            heap.stats().collections,
            before.collections + u32::from(!stopped)
        );
        assert_eq!(heap.stats().live_roots, 0);
        assert_eq!(
            checked(heap, &heap.named_value(root, "child").unwrap()),
            child
        );
        assert_eq!(heap.number_value(child, 1.0).unwrap(), Value::Float(41.0));
        assert_eq!(heap.metatable(weak).unwrap(), Some(mode));
        assert_eq!(checked(heap, &carrier), fresh);
        assert_eq!(heap.number_value(fresh, 1.0).unwrap(), Value::Float(7.0));
        assert_eq!(heap.alive(orphan), stopped);
        let payload =
            host.borrow_resource_with_key::<LuaTableResource>(token, &LuaTableResource::key());
        if stopped {
            assert_eq!(payload.unwrap().get().table(), orphan);
        } else {
            assert!(matches!(
                payload.expect_err("the orphan's original token is closed").kind(),
                vm::HostContextErrorKind::Resource(error)
                    if error.code() == vm::resource::ResourceErrorCode::ResourceAlreadyClosed
            ));
        }
        println!(
            "stopped={stopped} alloc={allocation}->{result} write={write} mark_delta={} weak_clear_delta={} completed={} child[1]=41 fresh[1]=7 weak_orphan_live={}",
            after.mark_passes - meter.mark_passes,
            after.weak_values_cleared - meter.weak_values_cleared,
            heap.stats().collections,
            heap.alive(orphan)
        );
    }
}
