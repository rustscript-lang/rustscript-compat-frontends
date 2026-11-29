use super::float_producer::decode;
use super::userdata_finalizer_complete::{exact_call, expect_fault, state};
use super::userdata_finalizer_invoke::{
    bind, checked_program, pause, snapshot, without_local_clears,
};
use super::*;
use crate::{heap, host_owner};
use std::sync::Arc;
use vm::resource::ResourceErrorCode;
use vm::{BuiltinFunction, OpCode, ResourceHandle};

fn fixture(writes: bool) -> PathBuf {
    let name = if writes {
        "finalizer-metatable-root.lua"
    } else {
        "finalizer-metatable-root-no-write.lua"
    };
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-userdata")
        .join(name)
}

#[test]
fn cli_halts_with_guest_metatable_root_in_both_arms() {
    for writes in [true, false] {
        let output = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
            .arg(fixture(writes))
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "writes={writes}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stderr.is_empty());
        assert_eq!(output.stdout, b"vm halted\nstack: []\n");
    }
}

fn read_fixture(writes: bool) -> PathBuf {
    fixture(writes).with_file_name(if writes {
        "finalizer-metatable-read.lua"
    } else {
        "finalizer-metatable-read-no-write.lua"
    })
}

#[test]
fn cli_returns_original_userdata_or_nil_after_collection() {
    for writes in [false, true] {
        let output = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
            .arg(read_fixture(writes))
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "writes={writes}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stderr.is_empty());
        let stdout = String::from_utf8(output.stdout).unwrap();
        if writes {
            let raw = stdout
                .strip_prefix("vm halted\nstack: [Int(")
                .unwrap()
                .strip_suffix(")]\n")
                .unwrap()
                .parse()
                .unwrap();
            assert!(ResourceHandle::from_raw(raw).is_ok());
        } else {
            assert_eq!(stdout, "vm halted\nstack: [Null]\n");
        }
    }
}

#[test]
fn read_vmbc_uses_the_same_guest_keeper_and_a_private_typed_import() {
    let canonical = host_owner::catalog().unwrap();
    let private = host_owner::finalizer_read_catalog().unwrap();
    assert_eq!(canonical.functions().len(), 19);
    assert_eq!(canonical.fingerprint().as_u64(), 0x2f89_4b61_23e0_0750);
    assert_ne!(private.fingerprint(), canonical.fingerprint());
    let expected = HostImportSchema::from_function(
        &private,
        private.function(host_owner::FINALIZER_READ).unwrap(),
    );
    for writes in [false, true] {
        let old = emit(&Scratch::new(), &fixture(writes));
        let program = checked_program(&emit(&Scratch::new(), &read_fixture(writes)));
        let read = 12 + usize::from(writes);
        assert_eq!(program.imports.len(), old.imports.len() + 1);
        assert_eq!(&program.imports[..read], old.imports);
        assert_eq!(
            &program.host_import_schemas()[..read],
            old.host_import_schemas()
        );
        assert_eq!(program.imports[read].name, host_owner::FINALIZER_READ);
        assert_eq!(
            program.host_import_schemas()[read].as_ref().unwrap(),
            &expected
        );
        let code = decode(&program);
        let child = program.script_functions[0].entry_ip as usize;
        let root = without_local_clears(&code[..code.partition_point(|i| i.ip < child)], &program);
        let push = root
            .iter()
            .position(|i| i.op == OpCode::Call && i.args == [0xa6, 0xff, 2])
            .unwrap();
        let keep = root[push - 1];
        assert_eq!(keep.op, OpCode::Ldloc);
        let read_call = root
            .iter()
            .position(|i| i.op == OpCode::Call && i.args == [read as u8, 0, 2])
            .unwrap();
        assert!(push < read_call);
        assert_eq!(
            (root[read_call - 2].op, root[read_call - 2].slot()),
            (OpCode::Ldloc, keep.slot())
        );
        assert_eq!(root[read_call - 1].op, OpCode::Ldc);
        assert_eq!(
            program.constants[root[read_call - 1].addr()],
            Value::Float(1.0)
        );
        assert_eq!(root[read_call + 1].op, OpCode::Ret);
    }
}

#[test]
fn guest_read_returns_the_original_published_token_from_the_same_vm() {
    for writes in [false, true] {
        let program = checked_program(&emit(&Scratch::new(), &read_fixture(writes)));
        let code = decode(&program);
        let issue = code[exact_call(&code, [8, 0, 1])].ip;
        let collect = exact_call(&code, [11, 0, 1]);
        let after_collect = code[collect + 1].ip;
        let read = 12 + u8::from(writes);
        let read_ip = code[exact_call(&code, [read, 0, 2])].ip;
        let mut vm = bind(program);
        pause(&mut vm, issue, 0);
        let before = snapshot(&mut vm);
        let original = before.action.userdata;
        let (metatable, raw) = {
            let host = vm.host_context();
            let graph = host.scope_state::<heap::LuaHeap>().unwrap();
            (
                graph.userdata_metatable(original).unwrap().unwrap(),
                graph.published_userdata_token(original).unwrap(),
            )
        };
        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, after_collect, 0);
        assert_eq!(state(&mut vm), Some("Retired"));
        {
            let host = vm.host_context();
            let graph = host.scope_state::<heap::LuaHeap>().unwrap();
            assert_eq!(
                (
                    graph.stats().collections,
                    graph.stats().root_slots,
                    graph.stats().live_roots
                ),
                (2, 0, 0)
            );
            assert!(matches!(
                graph.rooted_userdata(before.frame, 0),
                Err(heap::HeapError::StaleFrame)
            ));
            assert_eq!(
                graph.number_userdata(metatable, 1.0).unwrap(),
                writes.then_some(original)
            );
        }
        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, read_ip, 0);
        assert_eq!(vm.stack().len(), 2);
        assert_eq!(vm.stack()[1], Value::Float(1.0));
        let read_carrier = vm.stack()[0].clone();
        {
            let host = vm.host_context();
            let graph = host.scope_state::<heap::LuaHeap>().unwrap();
            assert_eq!(
                graph.guest_class(&read_carrier),
                heap::GuestClass::Table(metatable)
            );
        }
        drop(read_carrier);
        vm.recharge_fuel(128).unwrap();
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        assert_eq!(
            vm.stack(),
            &[if writes {
                Value::Int(raw as i64)
            } else {
                Value::Null
            }]
        );
        let host = vm.host_context();
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert_eq!(
            graph.number_userdata(metatable, 1.0).unwrap(),
            writes.then_some(original)
        );
        if writes {
            let token = ResourceHandle::from_raw(raw).unwrap();
            assert_eq!(
                host.borrow_resource_with_key::<heap::LuaUserdataResource>(
                    token,
                    &heap::LuaUserdataResource::key()
                )
                .unwrap()
                .get()
                .userdata(),
                original
            );
        }
    }
}

#[test]
fn source_seal_refuses_a_different_terminal_read() {
    let source = fs::read_to_string(read_fixture(true)).unwrap();
    let scratch = Scratch::new();
    let path = scratch.0.join("wrong-read.lua");
    for replacement in [
        "return keep[2]",
        "return keep[1.0]",
        "return mt[1]",
        "return u[1]",
        "return keep[1], keep[1]",
        "return keep[1]\nreturn keep[1]",
        "return (keep[1])",
    ] {
        fs::write(&path, source.replacen("return keep[1]", replacement, 1)).unwrap();
        let result = compile_source_file_with_options(&path, strict_lua_compile_options().unwrap());
        assert!(result.is_err(), "accepted {replacement}");
    }
}

#[test]
fn issuance_refuses_altered_terminal_guest_read() {
    for writes in [false, true] {
        let program = emit(&Scratch::new(), &read_fixture(writes));
        let code = decode(&program);
        let issue = code[exact_call(&code, [8, 0, 1])].ip;
        let read = 12 + u8::from(writes);
        let call = exact_call(&code, [read, 0, 2]);
        assert_eq!(code[call - 2].op, OpCode::Ldloc);
        assert_eq!(code[call - 1].op, OpCode::Ldc);
        let wrong_key = program
            .constants
            .iter()
            .position(|value| *value == Value::Null)
            .unwrap();
        for (ip, replacement) in [
            (code[call - 2].ip + 1, code[call - 2].args[0] + 1),
            (code[call - 1].ip + 1, wrong_key as u8),
        ] {
            let mut changed = program.clone();
            changed.code[ip] = replacement;
            let mut vm = bind(checked_program(&changed));
            pause(&mut vm, issue, 0);
            let before = snapshot(&mut vm);
            expect_fault(
                &mut vm,
                "dispatch requires the sealed finalizer result consumer",
            );
            assert_eq!(
                host_owner::finalizer_handoff(&vm.host_context()),
                Some((before.action, before.frame))
            );
        }
    }
}

const COLLECT: &str = "lua_internal::collect";
const GETTER: &str = "lua_internal::get_rooted_finalizer_metatable";

#[test]
fn vmbc_packs_the_retained_guest_local_after_retirement() {
    let reclaim = emit(
        &Scratch::new(),
        &fixture(false).with_file_name("finalizer-reclaim.lua"),
    );
    for writes in [false, true] {
        let program = emit(&Scratch::new(), &fixture(writes));
        assert_eq!(program.imports.len(), 12 + usize::from(writes));
        assert_eq!(&program.imports[..12], reclaim.imports);
        assert_eq!(
            &program.host_import_schemas()[..12],
            reclaim.host_import_schemas()
        );
        assert_eq!(program.imports[11].name, COLLECT);
        let code = decode(&program);
        let child = program.script_functions[0].entry_ip as usize;
        let (root, body) = code.split_at(code.partition_point(|i| i.ip < child));
        if writes {
            assert_eq!(program.imports[12].name, GETTER);
            let catalog = host_owner::catalog().unwrap();
            assert_eq!(
                program.host_import_schemas()[12].as_ref().unwrap(),
                &HostImportSchema::from_function(&catalog, catalog.function(GETTER).unwrap())
            );
            exact_call(body, [12, 0, 1]);
        }
        let install = exact_call(root, [5, 0, 3]);
        let select = exact_call(root, [6, 0, 1]);
        let retire = exact_call(root, [10, 0, 1]);
        let collect = exact_call(root, [11, 0, 1]);
        assert!(install < select && select < retire && retire < collect);
        assert_eq!(
            root.iter().filter(|op| op.op == OpCode::CallValue).count(),
            1
        );
        let root = without_local_clears(root, &program);
        let install = root
            .iter()
            .position(|i| i.op == OpCode::Call && i.args == [5, 0, 3])
            .unwrap();
        let retire = root
            .iter()
            .position(|i| i.op == OpCode::Call && i.args == [10, 0, 1])
            .unwrap();
        let [discard, array, load, push, collect, collect_discard, ret] = &root[retire + 1..]
        else {
            panic!("one singleton collection suffix after retirement");
        };
        assert_eq!((array.op, array.args), (OpCode::Call, &[0xa5, 0xff, 0][..]));
        assert_eq!(load.op, OpCode::Ldloc);
        assert_eq!((push.op, push.args), (OpCode::Call, &[0xa6, 0xff, 2][..]));
        assert_eq!((collect.op, collect.args), (OpCode::Call, &[11, 0, 1][..]));
        assert_eq!(collect_discard.op, OpCode::Stloc);
        assert_eq!(collect_discard.slot(), discard.slot());
        assert_eq!(ret.op, OpCode::Ret);

        let mt = root[install - 2];
        assert_eq!(mt.op, OpCode::Ldloc);
        let [copy, keep] = &root[install + 2..install + 4] else {
            unreachable!()
        };
        assert_eq!((copy.op, copy.slot()), (OpCode::Ldloc, mt.slot()));
        assert_eq!((keep.op, keep.slot()), (OpCode::Stloc, load.slot()));
        assert_ne!(keep.slot(), mt.slot());
    }
}

#[test]
fn production_second_collection_distinguishes_the_metatable_back_edge() {
    for writes in [false, true] {
        let program = emit(&Scratch::new(), &fixture(writes));
        let code = decode(&program);
        let select = code[exact_call(&code, [6, 0, 1])].ip;
        let issue = code[exact_call(&code, [8, 0, 1])].ip;
        let child =
            &code[code.partition_point(|i| i.ip < program.script_functions[0].entry_ip as usize)..];
        let table_return = child[exact_call(child, [1, 0, 0]) + 1].ip;
        let collect = exact_call(&code, [11, 0, 1]);
        let (before_ip, after_ip) = (code[collect].ip, code[collect + 1].ip);
        let mut vm = bind(program);
        pause(&mut vm, select, 0);
        assert_eq!(vm.stack(), &[Value::Float(1.0)]);
        let (before_selection, scan, _) = host_owner::snapshot(&mut vm);
        assert_eq!(
            (before_selection.collections, before_selection.root_slots),
            (0, 0)
        );
        assert_eq!(scan.pending_finalizer_scan_slots, 0);
        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, issue, 0);
        let original = snapshot(&mut vm);
        let userdata = original.action.userdata;
        let (metatable, closure, issued, userdata_token, metatable_token) = {
            let host = vm.host_context();
            let graph = host.scope_state::<heap::LuaHeap>().unwrap();
            let mt = graph.userdata_metatable(userdata).unwrap().unwrap();
            let closure = graph.named_closure_edge(mt, "__gc").unwrap();
            assert_eq!(
                original.action.action,
                heap::PendingFinalizerAction::Closure(closure)
            );
            assert_eq!(graph.stats().collections, 1);
            assert_eq!(graph.scan_meter().pending_finalizer_scan_slots, 1);
            assert_eq!(graph.number_userdata(mt, 1.0).unwrap(), None);
            (
                mt,
                closure,
                graph.issued_value(mt).unwrap(),
                ResourceHandle::from_raw(graph.published_userdata_token(userdata).unwrap())
                    .unwrap(),
                ResourceHandle::from_raw(graph.published_token(mt).unwrap()).unwrap(),
            )
        };
        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, table_return, 1);
        let table = {
            let carrier = vm.stack().last().unwrap().clone();
            let host = vm.host_context();
            let graph = host.scope_state::<heap::LuaHeap>().unwrap();
            let heap::GuestClass::Table(table) = graph.guest_class(&carrier) else {
                panic!("production child table carrier");
            };
            table
        };
        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, before_ip, 0);
        assert_eq!(state(&mut vm), Some("Retired"));
        assert!(
            matches!((&issued, vm.stack()), (Value::Array(original), [Value::Array(roots)])
            if matches!(roots.as_slice(), [Value::Array(root)] if Arc::ptr_eq(root, original)))
        );
        let (peer, peer_token, table_token, before_scan) = {
            let host = vm.host_context();
            let graph = host.scope_state::<heap::LuaHeap>().unwrap();
            assert_eq!(graph.current_frame(), None);
            assert!(matches!(
                graph.rooted_userdata(original.frame, 0),
                Err(heap::HeapError::StaleFrame)
            ));
            assert_eq!(
                graph.number_userdata(metatable, 1.0).unwrap(),
                writes.then_some(userdata)
            );
            assert!(graph.slot_finalizer_settled(userdata).unwrap());
            assert_eq!(graph.stats().live_nodes, 5);
            assert_eq!(host.resource_count(), 4);
            assert_eq!(
                host.borrow_resource_with_key::<heap::LuaUserdataResource>(
                    userdata_token,
                    &heap::LuaUserdataResource::key()
                )
                .unwrap()
                .get()
                .userdata(),
                userdata
            );
            let peer = host_owner::userdata_local_tokens(&host)[&5];
            assert!(graph.userdata_alive(peer) && graph.alive(table));
            (
                peer,
                ResourceHandle::from_raw(graph.published_userdata_token(peer).unwrap()).unwrap(),
                ResourceHandle::from_raw(graph.published_token(table).unwrap()).unwrap(),
                graph.scan_meter(),
            )
        };

        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, after_ip, 0);
        assert_eq!(vm.stack(), &[Value::Float(0.0)]);
        for halted in [false, true] {
            if halted {
                vm.recharge_fuel(128).unwrap();
                assert_eq!(vm.run().unwrap(), VmStatus::Halted);
                assert_eq!(vm.call_depth(), 0);
                assert!(vm.stack().is_empty());
            }
            assert_eq!(state(&mut vm), Some("Retired"));
            let mut host = vm.host_context();
            assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
            assert_eq!(
                heap::pending_finalizer_published_count(&mut host).unwrap(),
                0
            );
            assert!(heap::saved_mark_query(&host).is_none());
            assert!(heap::saved_tail_state(&mut host).unwrap().is_none());
            let graph = host.scope_state::<heap::LuaHeap>().unwrap();
            let stats = graph.stats();
            assert_eq!(
                (stats.collections, stats.root_slots, stats.live_roots),
                (2, 0, 0)
            );
            assert_eq!(graph.current_frame(), None);
            assert_eq!(
                graph.scan_meter().root_slot_visits,
                before_scan.root_slot_visits + 2
            );
            assert_eq!(
                graph.scan_meter().pending_finalizer_scan_slots,
                before_scan.pending_finalizer_scan_slots
            );
            assert_eq!(stats.live_nodes, if writes { 3 } else { 2 });
            assert_eq!(host.resource_count(), if writes { 2 } else { 1 });
            assert_eq!(
                graph.named_closure_edge(metatable, "__gc").unwrap(),
                closure
            );
            assert_eq!(
                graph.number_userdata(metatable, 1.0).unwrap(),
                writes.then_some(userdata)
            );
            assert_eq!(graph.userdata_alive(userdata), writes);
            assert_eq!(
                graph.slot_generation(userdata.slot()),
                Some(userdata.generation() + u32::from(!writes))
            );
            assert!(graph.closure_alive(closure));
            assert!(!graph.userdata_alive(peer));
            assert!(!graph.alive(table));
            assert_eq!(
                graph.slot_generation(peer.slot()),
                Some(peer.generation() + 1)
            );
            assert_eq!(
                graph.slot_generation(table.slot()),
                Some(table.generation() + 1)
            );
            assert_eq!(
                host.borrow_resource_with_key::<heap::LuaTableResource>(
                    metatable_token,
                    &heap::LuaTableResource::key()
                )
                .unwrap()
                .get()
                .table(),
                metatable
            );
            let original = host.borrow_resource_with_key::<heap::LuaUserdataResource>(
                userdata_token,
                &heap::LuaUserdataResource::key(),
            );
            if writes {
                assert_eq!(original.unwrap().get().userdata(), userdata);
            } else {
                assert_closed(original.err().unwrap());
            }
            assert_closed(
                host.borrow_resource_with_key::<heap::LuaUserdataResource>(
                    peer_token,
                    &heap::LuaUserdataResource::key(),
                )
                .err()
                .unwrap(),
            );
            assert_closed(
                host.borrow_resource_with_key::<heap::LuaTableResource>(
                    table_token,
                    &heap::LuaTableResource::key(),
                )
                .err()
                .unwrap(),
            );
        }
    }
}

fn assert_closed(error: vm::HostContextError) {
    assert!(
        matches!(error.kind(), vm::HostContextErrorKind::Resource(resource)
        if resource.code() == ResourceErrorCode::ResourceAlreadyClosed),
        "{error:?}"
    );
}

#[test]
fn source_seal_refuses_missing_or_wrong_outer_alias() {
    let source = fs::read_to_string(fixture(true)).unwrap();
    let scratch = Scratch::new();
    let path = scratch.0.join("refused.lua");
    for (from, to) in [
        ("local keep\n", ""),
        ("local keep\n", "local keep = {}\n"),
        ("keep = mt", ""),
        ("keep = mt", "keep = u"),
        ("keep = mt", "mt = mt"),
        ("keep = mt", "local keep = mt"),
        (
            "do do do do end end end end\ncollectgarbage(\"collect\")",
            "do do do do end end end end",
        ),
    ] {
        assert!(source.contains(from));
        fs::write(&path, source.replacen(from, to, 1)).unwrap();
        let error = compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
            .err()
            .expect("off-seal source was accepted");
        assert!(
            error.to_string().contains("Plan refusal"),
            "{from:?} -> {to:?}: {error}"
        );
    }
}

#[test]
fn issuance_refuses_altered_guest_root_suffix() {
    for writes in [false, true] {
        let program = emit(&Scratch::new(), &fixture(writes));
        let code = decode(&program);
        let issue = code[exact_call(&code, [8, 0, 1])].ip;
        let collect = code[exact_call(&code, [11, 0, 1])].ip;
        let [lo, hi] = BuiltinFunction::ArrayPush.call_index().to_le_bytes();
        let push = exact_call(&code, [lo, hi, 2]);
        let prefix = without_local_clears(&code[..push], &program);
        let load = prefix.last().unwrap();
        assert_eq!(load.op, OpCode::Ldloc);
        let install = prefix
            .iter()
            .position(|i| i.op == OpCode::Call && i.args == [5, 0, 3])
            .unwrap();
        let alias = prefix[install + 2];
        assert_eq!(alias.op, OpCode::Ldloc);
        let lexical = u8::try_from(program.root_callable_bindings[0].local_slot).unwrap();
        for (ip, replacement) in [
            (alias.ip + 1, lexical),
            (load.ip + 1, lexical),
            (collect + 1, 6),
        ] {
            let mut changed = program.clone();
            changed.code[ip] = replacement;
            let mut vm = bind(checked_program(&changed));
            pause(&mut vm, issue, 0);
            let before = snapshot(&mut vm);
            expect_fault(
                &mut vm,
                "dispatch requires the sealed finalizer result consumer",
            );
            assert_eq!(
                host_owner::finalizer_handoff(&vm.host_context()),
                Some((before.action, before.frame))
            );
        }
    }
}
