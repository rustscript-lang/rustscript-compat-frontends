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
    assert_eq!(canonical.functions().len(), 21);
    assert_eq!(canonical.fingerprint().as_u64(), 0x4d4e_d1ac_8a4d_eade);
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

#[test]
fn settled_original_and_fresh_share_the_later_selecting_pass() {
    let source = fixture(true).with_file_name("finalizer-settled-fresh-select.lua");
    let output = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(&source)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    assert_eq!(output.stdout, b"vm halted\nstack: []\n");

    let program = checked_program(&emit(&Scratch::new(), &source));
    let bytes = vm::encode_program(&program).unwrap();
    assert_eq!(&bytes[..8], b"VMBC\x0d\x00\x00\x00");
    assert_eq!(program.imports.len(), 16);
    let old = emit(&Scratch::new(), &fixture(true));
    assert_eq!(program.imports[..13], old.imports[..13]);
    assert_eq!(
        program.host_import_schemas()[..13],
        old.host_import_schemas()[..13]
    );
    let private = host_owner::finalizer_fresh_catalog().unwrap();
    for (index, name) in [
        host_owner::FINALIZER_FRESH_ALLOC,
        host_owner::FINALIZER_FRESH_CLEAR,
        host_owner::FINALIZER_FRESH_SELECT,
    ]
    .into_iter()
    .enumerate()
    {
        let import = 13 + index;
        assert_eq!(program.imports[import].name, name);
        assert_eq!(
            program.host_import_schemas()[import].as_ref().unwrap(),
            &HostImportSchema::from_function(&private, private.function(name).unwrap())
        );
    }
    let code = decode(&program);
    let alloc = code[exact_call(&code, [13, 0, 3])].ip;
    let clear = code[exact_call(&code, [14, 0, 2])].ip;
    let select = code[exact_call(&code, [15, 0, 1])].ip;
    let after_select = code[exact_call(&code, [15, 0, 1]) + 1].ip;
    assert!(alloc < clear && clear < select);
    let mut vm = bind(program);
    pause(&mut vm, alloc, 0);
    assert_eq!(state(&mut vm), Some("Retired"));
    let (original, metatable, original_raw) = {
        let mut host = vm.host_context();
        let original = host_owner::userdata_local_tokens(&host)[&1];
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        let metatable = graph.userdata_metatable(original).unwrap().unwrap();
        assert_eq!(
            graph.number_userdata(metatable, 1.0).unwrap(),
            Some(original)
        );
        assert_eq!(graph.finalizer_flags(original).unwrap(), (false, true));
        assert_eq!(
            (
                graph.stats().collections,
                graph.stats().root_slots,
                graph.stats().live_roots
            ),
            (2, 0, 0)
        );
        assert_eq!(graph.current_frame(), None);
        let raw = {
            let graph = host.scope_state::<heap::LuaHeap>().unwrap();
            graph.published_userdata_token(original).unwrap()
        };
        assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
        (original, metatable, raw)
    };
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, clear, 0);
    let (fresh, fresh_raw, before_scan) = {
        let host = vm.host_context();
        let fresh = host_owner::userdata_local_tokens(&host)[&7];
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert_ne!(fresh, original);
        assert_ne!(
            (fresh.slot(), fresh.generation()),
            (original.slot(), original.generation())
        );
        assert_eq!(graph.userdata_metatable(fresh).unwrap(), Some(metatable));
        assert!(graph.named_closure_edge(metatable, "__gc").is_ok());
        assert_eq!(graph.finalizer_flags(fresh).unwrap(), (false, false));
        assert_eq!(
            graph.number_userdata(metatable, 1.0).unwrap(),
            Some(original)
        );
        assert_eq!(graph.stats().live_roots, 0);
        (
            fresh,
            graph.published_userdata_token(fresh).unwrap(),
            graph.scan_meter(),
        )
    };
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, select, 0);
    {
        let host = vm.host_context();
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert_eq!(graph.number_userdata(metatable, 1.0).unwrap(), None);
        assert_eq!(graph.finalizer_flags(original).unwrap(), (false, true));
        assert_eq!(graph.finalizer_flags(fresh).unwrap(), (false, false));
        assert_eq!(
            (
                graph.stats().collections,
                graph.stats().root_slots,
                graph.stats().live_roots
            ),
            (2, 0, 0)
        );
        assert_eq!(graph.current_frame(), None);
    }
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, after_select, 0);
    assert_eq!(state(&mut vm), Some("Retired"));
    assert_eq!(vm.call_depth(), 0);
    {
        let mut host = vm.host_context();
        assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 1);
        assert_eq!(
            heap::pending_finalizer_published_count(&mut host).unwrap(),
            1
        );
        let tail = heap::saved_tail_state(&mut host).unwrap().unwrap();
        assert_eq!(tail.phase, heap::SavedTailPhase::Release);
        assert_eq!(tail.cursor, 0);
        assert!(tail.dead_len >= 1, "the settled original awaits Release");
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        let scan = graph.scan_meter();
        assert!(scan.pending_finalizer_scan_slots > before_scan.pending_finalizer_scan_slots);
        assert_eq!(
            scan.pending_finalizers_selected - before_scan.pending_finalizers_selected,
            1
        );
        assert_eq!(graph.finalizer_flags(fresh).unwrap(), (true, false));
        // Publication parks before Release: the doomed identity still occupies
        // its slot, while its Core resource is already closed below.
        assert!(graph.userdata_alive(original));
        assert_eq!(
            graph.slot_generation(original.slot()),
            Some(original.generation())
        );
        assert_eq!(graph.published_userdata_token(fresh).unwrap(), fresh_raw);
        assert_eq!(graph.stats().collections, 2);
        assert_eq!(
            graph.pending_finalizer_records(),
            [(fresh_raw, fresh.slot(), fresh.generation())]
        );
        let old = ResourceHandle::from_raw(original_raw).unwrap();
        let live = ResourceHandle::from_raw(fresh_raw).unwrap();
        assert_closed(
            host.borrow_resource_with_key::<heap::LuaUserdataResource>(
                old,
                &heap::LuaUserdataResource::key(),
            )
            .err()
            .unwrap(),
        );
        assert_eq!(
            host.borrow_resource_with_key::<heap::LuaUserdataResource>(
                live,
                &heap::LuaUserdataResource::key()
            )
            .unwrap()
            .get()
            .userdata(),
            fresh
        );
    }
    vm.recharge_fuel(128).unwrap();
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert!(vm.stack().is_empty());
}

#[test]
fn settled_fresh_source_seal_refuses_missing_edge_and_false_proxy() {
    let original =
        fs::read_to_string(fixture(true).with_file_name("finalizer-settled-fresh-select.lua"))
            .unwrap();
    let scratch = Scratch::new();
    let path = scratch.0.join("off-seal-fresh.lua");
    for (from, to) in [
        ("newproxy(keep[1])", "newproxy(false)"),
        ("keep[1] = nil", "keep[2] = nil"),
        ("keep[1] = nil", ""),
        (
            "collectgarbage(\"collect\")\nreturn",
            "collectgarbage(\"step\")\nreturn",
        ),
        (
            "local fresh = newproxy(keep[1])",
            "local fresh = newproxy(keep[2])",
        ),
    ] {
        fs::write(&path, original.replacen(from, to, 1)).unwrap();
        let error = compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
            .err()
            .expect("off-seal fresh source accepted");
        assert!(
            error.to_string().contains("Plan refusal"),
            "{from} -> {to}: {error}"
        );
    }
    // The settled-fresh stage alone consumes the getter import prefix, so a
    // callable without the child metatable write must be refused at plan
    // time instead of surviving to the first callback dispatch.
    let removed = "getmetatable(proxy)[1] = proxy\n";
    assert!(
        original.contains(removed),
        "fixture lost the child metatable write"
    );
    let without_write = original.replacen(removed, "", 1);
    assert!(!without_write.contains(removed));
    fs::write(&path, without_write).unwrap();
    let error = compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
        .err()
        .expect("settled fresh source without the child write was accepted");
    assert!(
        error
            .to_string()
            .contains("settled fresh requires the child metatable write"),
        "child write removed: {error}"
    );
}

#[test]
fn altered_fresh_suffix_is_refused_before_the_first_callback() {
    let source = fixture(true).with_file_name("finalizer-settled-fresh-select.lua");
    let original = emit(&Scratch::new(), &source);
    let code = decode(&original);
    let issue = code[exact_call(&code, [8, 0, 1])].ip;
    let clear = exact_call(&code, [14, 0, 2]);
    let select = exact_call(&code, [15, 0, 1]);
    for (ip, replacement) in [
        (code[clear - 1].ip + 1, code[select - 1].args[0]),
        (code[select].ip + 1, 11),
    ] {
        let mut changed = original.clone();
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
        let host = vm.host_context();
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert!(
            graph
                .number_userdata(
                    graph
                        .userdata_metatable(before.action.userdata)
                        .unwrap()
                        .unwrap(),
                    1.0
                )
                .unwrap()
                .is_none()
        );
        assert_eq!(graph.stats().collections, 1);
        assert_eq!(graph.stats().live_roots, 2);
    }
}

#[test]
fn retained_back_edge_negative_keeps_the_settled_original_colored() {
    let source = fixture(true).with_file_name("finalizer-settled-fresh-select.lua");
    let program = checked_program(&emit(&Scratch::new(), &source));
    let code = decode(&program);
    let select = code[exact_call(&code, [15, 0, 1])].ip;
    let mut vm = bind(program);
    pause(&mut vm, select, 0);
    let mut host = vm.host_context();
    let originals = host_owner::userdata_local_tokens(&host);
    let original = originals[&1];
    let fresh = originals[&7];
    let graph = host.scope_state::<heap::LuaHeap>().unwrap();
    let mt = graph.userdata_metatable(original).unwrap().unwrap();
    let original_raw = graph.published_userdata_token(original).unwrap();
    assert_eq!(graph.number_userdata(mt, 1.0).unwrap(), None);
    heap::with_heap(&mut host, |heap| {
        heap.set_number_userdata(mt, 1.0, original)
    })
    .unwrap();
    let before = host.scope_state::<heap::LuaHeap>().unwrap().scan_meter();
    assert!(matches!(
        heap::collect_pending_finalizers(&mut host).unwrap(),
        heap::PublishedBoundary::Published { .. }
    ));
    let graph = host.scope_state::<heap::LuaHeap>().unwrap();
    assert!(graph.scan_meter().pending_finalizer_scan_slots > before.pending_finalizer_scan_slots);
    assert_eq!(graph.finalizer_flags(original).unwrap(), (false, true));
    assert_eq!(graph.finalizer_flags(fresh).unwrap(), (true, false));
    assert_eq!(graph.number_userdata(mt, 1.0).unwrap(), Some(original));
    assert_eq!(graph.pending_finalizer_records().len(), 1);
    assert_eq!(graph.pending_finalizer_records()[0].1, fresh.slot());
    assert_eq!(
        host.borrow_resource_with_key::<heap::LuaUserdataResource>(
            ResourceHandle::from_raw(original_raw).unwrap(),
            &heap::LuaUserdataResource::key()
        )
        .unwrap()
        .get()
        .userdata(),
        original
    );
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

fn second_handoff_fixture() -> PathBuf {
    fixture(true).with_file_name("finalizer-settled-fresh-handoff.lua")
}

fn second_handoff_call(code: &[super::float_producer::Insn<'_>], select: usize) -> usize {
    let [index] = code
        .iter()
        .enumerate()
        .filter_map(|(i, insn)| {
            (i > select && insn.op == OpCode::Call && insn.args == [7, 0, 1]).then_some(i)
        })
        .collect::<Vec<_>>()[..]
    else {
        panic!("one second handoff call after the selecting scan")
    };
    index
}

#[test]
fn second_handoff_roots_only_the_fresh_userdata_without_a_callback() {
    let source = second_handoff_fixture();
    let output = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(&source)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    assert_eq!(output.stdout, b"vm halted\nstack: []\n");

    let program = checked_program(&emit(&Scratch::new(), &source));
    assert_eq!(program.imports.len(), 16, "the handoff import is reused");
    assert_eq!(
        program.imports[7].name,
        "lua_internal::finish_finalizer_handoff"
    );
    let code = decode(&program);
    let select = exact_call(&code, [15, 0, 1]);
    let second = second_handoff_call(&code, select);
    assert_eq!(
        code.iter()
            .filter(|i| { i.op == OpCode::Call && i.args == [7, 0, 1] && i.ip > code[select].ip })
            .count(),
        1,
        "one second handoff call"
    );
    let issue = code[exact_call(&code, [8, 0, 1])].ip;
    let alloc = code[exact_call(&code, [13, 0, 3])].ip;
    let clear = code[exact_call(&code, [14, 0, 2])].ip;
    let select_ip = code[select].ip;
    let handoff = second;
    let handoff_ip = code[handoff].ip;
    let handoff_next_ip = code[handoff + 1].ip;
    assert!(alloc < clear && clear < select_ip && select_ip < handoff_ip);
    let prior = emit(
        &Scratch::new(),
        &fixture(true).with_file_name("finalizer-settled-fresh-select.lua"),
    );
    let prior_code = decode(&prior);
    let prior_select = exact_call(&prior_code, [15, 0, 1]);
    let kept = code[prior_select + 1].ip;
    assert_eq!(kept, prior_code[prior_select + 1].ip);
    assert_eq!(&program.code[..kept], &prior.code[..kept]);
    assert_eq!(
        code.iter().filter(|i| i.op == OpCode::CallValue).count(),
        1,
        "the second publication never dispatches a second callback"
    );
    let arg = &code[handoff - 1];
    assert_eq!(arg.op, OpCode::Ldc);
    assert_eq!(program.constants[arg.addr()], Value::Float(7.0));
    // The exact suffix ends the root: discard the Null result of the handoff
    // call, then Ret. No guest instruction follows the second handoff.
    let discard = &code[handoff + 1];
    assert_eq!((discard.op, discard.args.len()), (OpCode::Stloc, 1));
    // Core may emit synthetic Null local clears between the discarded result
    // and the root Ret. Nothing else is admitted after the second handoff.
    let mut at = handoff + 2;
    while at < code.len() && code[at].op != OpCode::Ret {
        assert_eq!(code[at].op, OpCode::Ldc, "unexpected guest instruction");
        assert_eq!(program.constants[code[at].addr()], Value::Null);
        assert_eq!(code[at + 1].op, OpCode::Stloc);
        at += 2;
    }
    assert_eq!(code[at].op, OpCode::Ret);
    let first_handoff = code
        .iter()
        .position(|i| i.op == OpCode::Call && i.args == [7, 0, 1])
        .expect("the first handoff call");
    let first_ignored = &code[first_handoff + 1];
    assert_eq!(first_ignored.op, OpCode::Stloc);
    assert_eq!(
        discard.slot(),
        first_ignored.slot(),
        "the same discarded-result slot"
    );

    let mut vm = bind(program);
    pause(&mut vm, issue, 0);
    let first = snapshot(&mut vm);
    let original = first.action.userdata;
    let closure = match first.action.action {
        heap::PendingFinalizerAction::Closure(closure) => closure,
        _ => panic!("the first publication is a direct closure"),
    };
    assert_eq!(first.action.roots_written, 2);
    let old_frame = first.frame;

    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, alloc, 0);
    assert_eq!(state(&mut vm), Some("Retired"));
    let (metatable, old_raw) = {
        let mut host = vm.host_context();
        assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        let metatable = graph.userdata_metatable(original).unwrap().unwrap();
        assert_eq!(graph.finalizer_flags(original).unwrap(), (false, true));
        assert!(graph.userdata_alive(original));
        assert_eq!(
            graph.slot_generation(original.slot()),
            Some(original.generation())
        );
        assert_eq!(graph.stats().collections, 2);
        assert_eq!(graph.stats().live_roots, 0);
        assert_eq!(graph.current_frame(), None);
        (metatable, graph.published_userdata_token(original).unwrap())
    };

    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, clear, 0);
    let (fresh, fresh_raw, original_scan) = {
        let mut host = vm.host_context();
        let fresh = host_owner::userdata_local_tokens(&host)[&7];
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert_ne!(fresh, original);
        assert_eq!(graph.userdata_metatable(fresh).unwrap(), Some(metatable));
        assert_eq!(graph.finalizer_flags(fresh).unwrap(), (false, false));
        assert_eq!(
            graph.number_userdata(metatable, 1.0).unwrap(),
            Some(original)
        );
        assert_eq!(graph.stats().collections, 2);
        let raw = graph.published_userdata_token(fresh).unwrap();
        let scan = graph.scan_meter();
        assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
        (fresh, raw, scan)
    };

    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, handoff_ip, 0);
    assert_eq!(state(&mut vm), Some("FreshPublished"));
    assert_eq!(vm.call_depth(), 0);
    {
        let mut host = vm.host_context();
        assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 1);
        assert_eq!(
            heap::pending_finalizer_published_count(&mut host).unwrap(),
            1
        );
        let tail = heap::saved_tail_state(&mut host).unwrap().unwrap();
        assert_eq!(tail.phase, heap::SavedTailPhase::Release);
        assert_eq!(tail.cursor, 0);
        assert!(tail.dead_len >= 1, "the settled original awaits Release");
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        let scan = graph.scan_meter();
        assert_eq!(
            scan.pending_finalizers_selected - original_scan.pending_finalizers_selected,
            1
        );
        assert_eq!(graph.finalizer_flags(fresh).unwrap(), (true, false));
        assert_eq!(graph.finalizer_flags(original).unwrap(), (false, true));
        assert!(graph.userdata_alive(original));
        assert_eq!(
            graph.slot_generation(original.slot()),
            Some(original.generation())
        );
        assert_eq!(graph.stats().collections, 2);
        assert_eq!(graph.stats().live_roots, 0);
        assert_eq!(graph.current_frame(), None);
        assert_eq!(
            graph.pending_finalizer_records(),
            [(fresh_raw, fresh.slot(), fresh.generation())]
        );
        assert_eq!(
            host.borrow_resource_with_key::<heap::LuaUserdataResource>(
                ResourceHandle::from_raw(fresh_raw).unwrap(),
                &heap::LuaUserdataResource::key(),
            )
            .unwrap()
            .get()
            .userdata(),
            fresh
        );
        assert_closed(
            host.borrow_resource_with_key::<heap::LuaUserdataResource>(
                ResourceHandle::from_raw(old_raw).unwrap(),
                &heap::LuaUserdataResource::key(),
            )
            .err()
            .unwrap(),
        );
    }

    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, handoff_next_ip, 0);
    assert_eq!(state(&mut vm), Some("FreshHandedOff"));
    assert_ne!(state(&mut vm), Some("Completed"));
    assert_eq!(vm.call_depth(), 0);
    assert!(
        vm.stack().iter().all(|value| *value == Value::Null),
        "only the discarded handoff result is pending: {:?}",
        vm.stack()
    );
    {
        let mut host = vm.host_context();
        assert!(heap::saved_tail_state(&mut host).unwrap().is_none());
        assert!(heap::saved_mark_query(&host).is_none());
        assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
        assert_eq!(
            heap::pending_finalizer_published_count(&mut host).unwrap(),
            0
        );
        assert!(host_owner::finalizer_handoff(&host).is_none());
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert_eq!(graph.stats().collections, 3);
        assert_eq!(
            graph.scan_meter().pending_finalizers_selected,
            original_scan.pending_finalizers_selected + 1,
            "Release and Roots do not select again"
        );
        assert!(!graph.userdata_alive(original));
        assert_eq!(
            graph.slot_generation(original.slot()),
            Some(original.generation() + 1)
        );
        assert_eq!(graph.finalizer_flags(fresh).unwrap(), (false, true));
        assert_eq!(
            host.borrow_resource_with_key::<heap::LuaUserdataResource>(
                ResourceHandle::from_raw(fresh_raw).unwrap(),
                &heap::LuaUserdataResource::key(),
            )
            .unwrap()
            .get()
            .userdata(),
            fresh
        );
        let frame = graph.current_frame().expect("fresh owner root frame");
        assert_ne!(frame.parts().1, old_frame.parts().1);
        assert_eq!(graph.stats().live_roots, 2);
        assert_eq!(graph.rooted_userdata(frame, 0).unwrap(), Some(fresh));
        assert_eq!(graph.rooted_closure(frame, 1).unwrap(), Some(closure));
        assert_eq!(
            graph.named_closure_edge(metatable, "__gc").unwrap(),
            closure
        );
        assert_eq!(
            graph.closure_callable(closure).unwrap().kind,
            vm::CallableKind::FunctionItem
        );
        assert!(
            first
                .issued
                .ptr_eq(&Arc::downgrade(&graph.closure_callable(closure).unwrap())),
            "the rooted closure is the first callback's issued callable"
        );
    }

    vm.recharge_fuel(128).unwrap();
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(vm.call_depth(), 0);
    assert!(vm.stack().is_empty());
    assert_eq!(state(&mut vm), Some("FreshHandedOff"));
    let mut host = vm.host_context();
    assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
    assert_eq!(
        heap::pending_finalizer_published_count(&mut host).unwrap(),
        0
    );
    let graph = host.scope_state::<heap::LuaHeap>().unwrap();
    assert_eq!(graph.stats().collections, 3);
    assert_eq!(graph.stats().live_roots, 2);
}

#[test]
fn settled_fresh_handoff_source_seal_requires_the_empty_marker() {
    let original = fs::read_to_string(second_handoff_fixture()).unwrap();
    let scratch = Scratch::new();
    let path = scratch.0.join("off-seal-second-handoff.lua");
    let marker = "collectgarbage(\"collect\")\ndo end\nreturn";
    assert!(original.contains(marker));
    for (from, to) in [
        (
            "collectgarbage(\"collect\")\ndo end\nreturn",
            "collectgarbage(\"collect\")\ndo local extra = 0 end\nreturn",
        ),
        (
            "collectgarbage(\"collect\")\ndo end\nreturn",
            "collectgarbage(\"collect\")\ndo do end end\nreturn",
        ),
        (
            "collectgarbage(\"collect\")\ndo end\nreturn",
            "collectgarbage(\"collect\")\ndo end\ndo end\nreturn",
        ),
        (
            "collectgarbage(\"collect\")\ndo end\nreturn",
            "collectgarbage(\"collect\")\ndo end\nreturn true",
        ),
        (
            "collectgarbage(\"collect\")\ndo end\nreturn",
            "collectgarbage(\"collect\")\nassert(true)\nreturn",
        ),
        (
            "collectgarbage(\"collect\")\ndo end\nreturn",
            "collectgarbage(\"collect\")\ndo end\nkeep[1] = nil\nreturn",
        ),
    ] {
        let changed = original.replacen(from, to, 1);
        assert_ne!(original, changed);
        fs::write(&path, changed).unwrap();
        let error = compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
            .err()
            .expect("off-seal second handoff source was accepted");
        assert!(
            error.to_string().contains("Plan refusal"),
            "{from:?} -> {to:?}: {error}"
        );
    }
    // Dropping the marker restores the earlier select-only source exactly;
    // that program stays valid under its own stage.
    let select_only =
        fs::read_to_string(fixture(true).with_file_name("finalizer-settled-fresh-select.lua"))
            .unwrap();
    assert_eq!(
        original.replacen("do end\nreturn", "return", 1),
        select_only
    );
}

#[test]
fn fresh_handoff_suffix_refuses_a_synthetic_clear_of_the_issued_callable_slot() {
    let source = second_handoff_fixture();
    let original = emit(&Scratch::new(), &source);
    let code = decode(&original);
    let issue = code[exact_call(&code, [8, 0, 1])].ip;
    let call_value = code
        .iter()
        .position(|insn| insn.op == OpCode::CallValue)
        .unwrap();
    let getter = exact_call(&code, [10, 0, 1]);
    let collect = exact_call(&code, [11, 0, 1]);
    let clear = exact_call(&code, [14, 0, 2]);
    let callable = u8::try_from(original.root_callable_bindings[0].local_slot).unwrap();
    assert_eq!(callable, 6, "the root callable binding slot");
    // The completion artifact, the retirement suffix, the reclaim tail, and
    // the fresh suffix each carry their own synthetic clear. Retarget each
    // one at the root binding that the fresh handoff rechecks after the
    // callback and the selecting scan, instead of the dead local it names.
    for index in [call_value + 3, getter + 3, collect + 3, clear + 3] {
        let (ldc, store) = (&code[index - 1], &code[index]);
        assert_eq!(ldc.op, OpCode::Ldc);
        assert_eq!(original.constants[ldc.addr()], Value::Null);
        assert_eq!(store.op, OpCode::Stloc);
        assert!(store.ip > code[call_value].ip);
        assert!(store.ip < original.script_functions[0].entry_ip as usize);
        assert_ne!(store.args[0], callable);
        let mut changed = original.clone();
        changed.code[store.ip + 1] = callable;
        let mut vm = bind(checked_program(&changed));
        pause(&mut vm, issue, 0);
        let before = snapshot(&mut vm);
        expect_fault(
            &mut vm,
            "dispatch requires the sealed finalizer result consumer",
        );
        assert_ne!(state(&mut vm), Some("FreshPublished"));
        assert_eq!(
            host_owner::finalizer_handoff(&vm.host_context()),
            Some((before.action, before.frame))
        );
        let mut host = vm.host_context();
        assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
        assert_eq!(
            heap::pending_finalizer_published_count(&mut host).unwrap(),
            0
        );
        assert_eq!(host_owner::userdata_local_tokens(&host).len(), 1);
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert_eq!(graph.stats().collections, 1);
        assert_eq!(graph.stats().live_roots, 2);
    }
}

// Every result store the certifier accepts in the fresh suffix must refuse a
// protected destination, not only the selection-count store.
#[test]
fn fresh_handoff_suffix_refuses_every_result_store_of_the_issued_callable_slot() {
    let source = second_handoff_fixture();
    let original = emit(&Scratch::new(), &source);
    let code = decode(&original);
    let issue = code[exact_call(&code, [8, 0, 1])].ip;
    let callable = u8::try_from(original.root_callable_bindings[0].local_slot).unwrap();
    assert_eq!(callable, 6, "the root callable binding slot");
    let complete = exact_call(&code, [9, 0, 2]);
    let retire = exact_call(&code, [10, 0, 1]);
    let select = exact_call(&code, [15, 0, 1]);
    let handoff = second_handoff_call(&code, select);
    let cases = [
        ("allocation result", vec![exact_call(&code, [13, 0, 3]) + 1]),
        ("clear result", vec![exact_call(&code, [14, 0, 2]) + 1]),
        ("selection count", vec![select + 1, select + 2]),
        ("second handoff result", vec![handoff + 1]),
        (
            "retirement discard",
            vec![retirement_discard_store(&code, &original, complete, retire)],
        ),
    ];
    for (label, indices) in &cases {
        for &index in indices {
            assert!(
                matches!(code[index].op, OpCode::Stloc | OpCode::Ldloc),
                "{label}: {index}"
            );
            assert_ne!(code[index].args[0], callable, "{label}: {index}");
        }
    }
    let expected = "dispatch requires the sealed finalizer result consumer";
    let mut seen = Vec::new();
    let mut escaped = Vec::new();
    for (label, indices) in &cases {
        let (fault, state) = suffix_store_outcome(&original, indices, callable, issue);
        if fault.as_deref() != Some(expected) || state == Some("FreshPublished") {
            escaped.push(label);
        }
        seen.push(format!("{label}: fault={fault:?} state={state:?}"));
    }
    assert!(
        escaped.is_empty(),
        "stores accepted through the first dispatch: {escaped:?}\n{seen:#?}"
    );
}

// Retarget each accepted store (or its count read-back) at the issued
// callable, run to the first dispatch, and report the fault the VM actually
// raised plus the outcome state. Certification must refuse the suffix, so the
// dispatch faults before any publication, callback, or selecting pass.
fn suffix_store_outcome(
    original: &vm::Program,
    indices: &[usize],
    callable: u8,
    issue: usize,
) -> (Option<String>, Option<&'static str>) {
    let code = decode(original);
    let mut changed = original.clone();
    for &index in indices {
        changed.code[code[index].ip + 1] = callable;
    }
    let mut vm = bind(checked_program(&changed));
    pause(&mut vm, issue, 0);
    vm.recharge_fuel(256).unwrap();
    let fault = match vm.run() {
        Ok(_) => None,
        Err(VmError::HostError(message)) => Some(message),
        Err(error) => Some(format!("{error:?}")),
    };
    (fault, state(&mut vm))
}

// Walk the retirement prefix for the store that feeds the `Ldc id` operand of
// the retire call, skipping the synthetic Null clears between them.
fn retirement_discard_store(
    code: &[super::float_producer::Insn<'_>],
    program: &vm::Program,
    complete: usize,
    retire: usize,
) -> usize {
    (complete..retire)
        .filter(|&index| code[index].op == OpCode::Stloc)
        .filter(|&index| {
            !(index > 0
                && code[index - 1].op == OpCode::Ldc
                && program.constants[code[index - 1].addr()] == Value::Null)
        })
        .find(|&index| {
            let mut next = index + 1;
            while next + 1 < retire
                && code[next].op == OpCode::Ldc
                && program.constants[code[next].addr()] == Value::Null
                && code[next + 1].op == OpCode::Stloc
            {
                next += 2;
            }
            next == retire - 1 && code[next].op == OpCode::Ldc
        })
        .expect("the retirement discard store precedes the retire id operand")
}

// The selecting scan stores its selection count and immediately reads the
// same slot back for the Ceq count assertion. That slot is not otherwise
// pinned to anything, so a mutated artifact can point it at the issued
// callable binding: the Float count then overwrites the root callable that
// the second handoff rechecks after the first dispatch and the fresh
// publication, stranding FreshPublished at Release cursor 0.
#[test]
fn fresh_handoff_suffix_refuses_overwriting_the_issued_callable_slot_with_the_selection_count() {
    let source = second_handoff_fixture();
    let original = emit(&Scratch::new(), &source);
    let code = decode(&original);
    let issue = code[exact_call(&code, [8, 0, 1])].ip;
    let select = exact_call(&code, [15, 0, 1]);
    let callable = u8::try_from(original.root_callable_bindings[0].local_slot).unwrap();
    assert_eq!(callable, 6, "the root callable binding slot");
    let (store, load) = (&code[select + 1], &code[select + 2]);
    assert_eq!(store.op, OpCode::Stloc);
    assert_eq!(load.op, OpCode::Ldloc);
    assert_eq!(store.args[0], load.args[0], "the count slot is read back");
    assert_ne!(
        store.args[0], callable,
        "the canonical count slot is not the issued callable"
    );
    let mut changed = original.clone();
    changed.code[store.ip + 1] = callable;
    changed.code[load.ip + 1] = callable;
    let mut vm = bind(checked_program(&changed));
    pause(&mut vm, issue, 0);
    let before = snapshot(&mut vm);
    expect_fault(
        &mut vm,
        "dispatch requires the sealed finalizer result consumer",
    );
    assert_ne!(state(&mut vm), Some("FreshPublished"));
    assert_eq!(
        host_owner::finalizer_handoff(&vm.host_context()),
        Some((before.action, before.frame))
    );
    let mut host = vm.host_context();
    assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
    assert_eq!(
        heap::pending_finalizer_published_count(&mut host).unwrap(),
        0
    );
    assert_eq!(host_owner::userdata_local_tokens(&host).len(), 1);
    let graph = host.scope_state::<heap::LuaHeap>().unwrap();
    assert_eq!(graph.stats().collections, 1);
    assert_eq!(graph.stats().live_roots, 2);
}

#[test]
fn altered_second_handoff_suffix_is_refused_before_the_first_callback() {
    let source = second_handoff_fixture();
    let original = emit(&Scratch::new(), &source);
    let code = decode(&original);
    let issue = code[exact_call(&code, [8, 0, 1])].ip;
    let select = exact_call(&code, [15, 0, 1]);
    let handoff = second_handoff_call(&code, select);
    let one = u32::try_from(
        original
            .constants
            .iter()
            .position(|v| *v == Value::Float(1.0))
            .unwrap(),
    )
    .unwrap();
    // Another arity-one import is still not the canonical handoff call.
    {
        let (ip, replacement) = (code[handoff].ip + 1, 8);
        let mut changed = original.clone();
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
        let mut host = vm.host_context();
        assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
        assert_eq!(
            heap::pending_finalizer_published_count(&mut host).unwrap(),
            0
        );
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert_eq!(graph.stats().collections, 1);
        assert_eq!(graph.stats().live_roots, 2);
    }
    // The argument must be the fresh local, never the original slot constant.
    let mut changed = original.clone();
    let arg_ip = code[handoff - 1].ip;
    changed.code[arg_ip + 1..arg_ip + 5].copy_from_slice(&one.to_le_bytes());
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

fn second_dispatch_fixture() -> PathBuf {
    fixture(true).with_file_name("finalizer-settled-fresh-invoke.lua")
}

fn issue_calls(code: &[super::float_producer::Insn<'_>]) -> Vec<usize> {
    code.iter()
        .enumerate()
        .filter_map(|(index, insn)| {
            (insn.op == OpCode::Call && insn.args == [8, 0, 1]).then_some(index)
        })
        .collect()
}

#[test]
fn second_dispatch_issues_and_calls_the_handed_off_fresh_finalizer() {
    let source = second_dispatch_fixture();
    let output = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(&source)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    assert_eq!(output.stdout, b"vm halted\nstack: []\n");

    let program = checked_program(&emit(&Scratch::new(), &source));
    assert_eq!(program.imports.len(), 16, "the issuance import is reused");
    assert_eq!(
        program.imports[8].name,
        "lua_internal::issue_rooted_finalizer"
    );
    assert_eq!(
        (program.imports[8].arity, program.imports[8].return_type),
        (1, ValueType::Callable)
    );
    let code = decode(&program);
    let issues = issue_calls(&code);
    let [first_issue, dispatch] = issues.as_slice() else {
        panic!("one issuance per round: {issues:?}")
    };
    let (first_issue, dispatch) = (*first_issue, *dispatch);
    let alloc = exact_call(&code, [13, 0, 3]);
    let clear = exact_call(&code, [14, 0, 2]);
    let select = exact_call(&code, [15, 0, 1]);
    let handoff = second_handoff_call(&code, select);
    assert!(first_issue < alloc && alloc < clear && clear < select);
    assert!(select < handoff && handoff < dispatch);

    // The new suffix is the certified two-step dispatch: the fresh binding
    // constant, the reused issuance import, the staged callable copy, the
    // callable-local CallValue and its single result store.
    let issue_arg = &code[dispatch - 1];
    assert_eq!(issue_arg.op, OpCode::Ldc);
    assert_eq!(program.constants[issue_arg.addr()], Value::Float(7.0));
    let staged = &code[dispatch + 1];
    let load = &code[dispatch + 2];
    let call_arg = &code[dispatch + 3];
    let call_value = &code[dispatch + 4];
    let result = &code[dispatch + 5];
    assert_eq!((staged.op, staged.args.len()), (OpCode::Stloc, 1));
    assert_eq!((load.op, load.args.len()), (OpCode::Ldloc, 1));
    assert_eq!(load.args[0], staged.args[0], "the copy is loaded back");
    assert_eq!(call_arg.op, OpCode::Ldc);
    assert_eq!(program.constants[call_arg.addr()], Value::Float(7.0));
    assert_eq!(
        (call_value.op, call_value.args),
        (OpCode::CallValue, &[1][..])
    );
    assert_eq!((result.op, result.args.len()), (OpCode::Stloc, 1));
    assert_ne!(result.args[0], staged.args[0]);
    assert_eq!(program.root_callable_bindings.len(), 1);
    let hidden = usize::from(program.root_callable_bindings[0].local_slot as u8);
    assert_ne!(
        usize::from(staged.args[0]),
        hidden,
        "the staged callable is not the hidden root binding"
    );
    assert_eq!(
        code.iter().filter(|i| i.op == OpCode::CallValue).count(),
        2,
        "the first round and this round only"
    );
    let mut at = dispatch + 6;
    while code[at].op != OpCode::Ret {
        assert_eq!(code[at].op, OpCode::Ldc, "unexpected instruction");
        assert_eq!(program.constants[code[at].addr()], Value::Null);
        assert_eq!(code[at + 1].op, OpCode::Stloc);
        at += 2;
    }
    assert_eq!(
        code[at + 1].ip,
        program.script_functions[0].entry_ip as usize
    );

    // The second dispatch follows the accepted handoff store directly: no
    // instruction sits between the discard and the issuance argument.
    assert_eq!(
        code[dispatch - 1].ip,
        code[handoff + 1].ip + 1 + code[handoff + 1].args.len()
    );

    let mut vm = bind(program.clone());
    pause(&mut vm, code[first_issue].ip, 0);
    let first = snapshot(&mut vm);
    let original = first.action.userdata;
    let old_frame = first.frame;
    let closure = match first.action.action {
        heap::PendingFinalizerAction::Closure(closure) => closure,
        _ => panic!("the first publication is a direct closure"),
    };

    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[alloc].ip, 0);
    assert_eq!(state(&mut vm), Some("Retired"));

    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[clear].ip, 0);
    let (fresh, fresh_raw) = {
        let host = vm.host_context();
        let fresh = host_owner::userdata_local_tokens(&host)[&7];
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        (fresh, graph.published_userdata_token(fresh).unwrap())
    };
    assert_ne!(fresh, original);

    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[handoff].ip, 0);
    assert_eq!(state(&mut vm), Some("FreshPublished"));

    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[handoff + 1].ip, 0);
    assert_eq!(state(&mut vm), Some("FreshHandedOff"));

    // Before the second issuance: the certified site, the fresh stack
    // argument, the empty queue, the two-slot owner frame and the open token.
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[dispatch].ip, 0);
    assert_eq!(state(&mut vm), Some("FreshHandedOff"), "no issuance yet");
    assert_eq!(vm.call_depth(), 0);
    assert_eq!(vm.stack().len(), 1);
    assert_eq!(vm.stack()[0], Value::Float(7.0));
    {
        let mut host = vm.host_context();
        assert!(heap::saved_tail_state(&mut host).unwrap().is_none());
        assert!(heap::saved_mark_query(&host).is_none());
        assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
        assert_eq!(
            heap::pending_finalizer_published_count(&mut host).unwrap(),
            0
        );
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert_eq!(graph.stats().collections, 3);
        assert_eq!((graph.stats().root_slots, graph.stats().live_roots), (2, 2));
        assert_eq!(graph.finalizer_flags(fresh).unwrap(), (false, true));
        let frame = graph.current_frame().expect("the handed-off owner frame");
        assert_ne!(frame.parts().1, old_frame.parts().1);
        assert_eq!(graph.rooted_userdata(frame, 0).unwrap(), Some(fresh));
        assert_eq!(graph.rooted_closure(frame, 1).unwrap(), Some(closure));
        assert!(
            host.borrow_resource_with_key::<heap::LuaUserdataResource>(
                ResourceHandle::from_raw(fresh_raw).unwrap(),
                &heap::LuaUserdataResource::key(),
            )
            .is_ok(),
            "the fresh typed token is still open"
        );
    }

    // After issuance and before the call: the staged copy is the hidden root
    // callable and the callable-local call has one Float argument.
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, call_value.ip, 0);
    assert_eq!(state(&mut vm), Some("FreshDispatchIssued"));
    assert_ne!(state(&mut vm), Some("Completed"));
    assert_eq!(vm.call_depth(), 0);
    let staged_slot = usize::from(staged.args[0]);
    let (Value::Callable(issued), Value::Callable(root)) =
        (&vm.locals()[staged_slot], &vm.locals()[hidden])
    else {
        panic!("the staged copy and the hidden binding are callables");
    };
    assert!(
        Arc::ptr_eq(issued, root),
        "the staged callable is the hidden root binding"
    );
    assert_eq!(vm.stack().len(), 2);
    assert!(matches!(&vm.stack()[0], Value::Callable(value) if Arc::ptr_eq(value, root)));
    assert_eq!(vm.stack()[1], Value::Float(7.0));

    // The child runs again from the same prototype and receives the fresh ID.
    let entry = program.script_functions[0].entry_ip as usize;
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, entry, 1);
    assert_eq!(vm.call_depth(), 1);
    let param_slot = usize::from(program.callable_prototypes[0].parameter_slots[0]);
    let frames = vm.execution_frames();
    let child = frames.last().expect("the second child frame");
    assert_eq!(
        child.prototype_id,
        Some(program.root_callable_bindings[0].prototype_id)
    );
    match child.continuation {
        vm::vm::VmFrameContinuation::ResumeBytecode { return_ip } => {
            assert_eq!(return_ip, call_value.ip + 2);
        }
        ref other => panic!("unexpected child continuation {other:?}"),
    }
    assert_eq!(
        vm.locals()[child.local_base + param_slot],
        Value::Float(7.0)
    );

    // The root resumes with exactly the child result, before the discard.
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, result.ip, 0);
    assert_eq!(vm.call_depth(), 0);
    match vm.stack() {
        [Value::Bytes(bytes)] => assert_eq!(bytes.as_slice(), [1, 2, 2, 0, 0, 255]),
        other => panic!("expected the sealed child result, got {other:?}"),
    }

    vm.recharge_fuel(64).unwrap();
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(vm.call_depth(), 0);
    assert!(vm.stack().is_empty());
    assert_eq!(state(&mut vm), Some("FreshDispatchIssued"));
    {
        let mut host = vm.host_context();
        assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
        assert_eq!(
            heap::pending_finalizer_published_count(&mut host).unwrap(),
            0
        );
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert_eq!(graph.stats().collections, 3);
        assert_eq!((graph.stats().root_slots, graph.stats().live_roots), (2, 2));
        assert_eq!(graph.finalizer_flags(fresh).unwrap(), (false, true));
        let frame = graph
            .current_frame()
            .expect("the owner frame is still open");
        assert_eq!(graph.rooted_userdata(frame, 0).unwrap(), Some(fresh));
        assert_eq!(graph.rooted_closure(frame, 1).unwrap(), Some(closure));
        assert!(
            host.borrow_resource_with_key::<heap::LuaUserdataResource>(
                ResourceHandle::from_raw(fresh_raw).unwrap(),
                &heap::LuaUserdataResource::key(),
            )
            .is_ok(),
            "the milestone ends with the fresh token open and no completion"
        );
    }
}

// Insert bytes at one IP and keep the script-function and region metadata
// consistent. `debug` is dropped because it names the old offsets.
pub(super) fn splice_code(program: &Program, at: usize, bytes: &[u8]) -> Program {
    let mut changed = program.clone();
    let delta = u32::try_from(bytes.len()).unwrap();
    changed.code.splice(at..at, bytes.iter().copied());
    changed.debug = None;
    if at <= changed.script_functions[0].entry_ip as usize {
        changed.script_functions[0].entry_ip += delta;
    }
    changed.script_functions[0].end_ip += delta;
    for region in &mut changed.function_regions {
        if region.start_ip as usize >= at {
            region.start_ip += delta;
        }
        if region.end_ip as usize >= at {
            region.end_ip += delta;
        }
    }
    changed
}

fn second_dispatch_site(
    code: &[super::float_producer::Insn<'_>],
    program: &Program,
) -> (usize, usize, usize) {
    let issues = issue_calls(code);
    let [_, dispatch] = issues.as_slice() else {
        panic!("one issuance per round: {issues:?}")
    };
    let alloc = exact_call(code, [13, 0, 3]);
    let select = exact_call(code, [15, 0, 1]);
    let handoff = second_handoff_call(code, select);
    assert!(alloc < select && select < handoff && handoff < *dispatch);
    assert_eq!(
        code[*dispatch - 1].ip,
        code[handoff + 1].ip + 1 + code[handoff + 1].args.len()
    );
    assert_eq!(
        program.constants[code[*dispatch - 1].addr()],
        Value::Float(7.0)
    );
    (*dispatch, handoff, alloc)
}

#[test]
fn settled_fresh_invoke_source_seal_requires_the_second_marker() {
    let original = fs::read_to_string(second_dispatch_fixture()).unwrap();
    let handoff = fs::read_to_string(second_handoff_fixture()).unwrap();
    // Dropping the second marker restores the accepted handoff source exactly.
    assert_eq!(
        original.replacen("do do end end\nreturn", "return", 1),
        handoff
    );
    let scratch = Scratch::new();
    let path = scratch.0.join("off-seal-invoke.lua");
    let marker = "do end\ndo do end end\nreturn";
    for (from, to) in [
        (marker, "do end\ndo do do end end end\nreturn"),
        (marker, "do end\ndo local extra = 0 end\nreturn"),
        (marker, "do end\ndo do end end\nreturn true"),
        (marker, "do end\ndo do end end\ndo end\nreturn"),
        (marker, "do end\ndo do end end\nassert(true)\nreturn"),
        (marker, "do do end end\nreturn"),
        (marker, "do end\ndo end\nreturn"),
    ] {
        let changed = original.replacen(from, to, 1);
        assert_ne!(original, changed);
        fs::write(&path, changed).unwrap();
        let error = compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
            .err()
            .expect("off-seal second dispatch source was accepted");
        assert!(
            error.to_string().contains("Plan refusal"),
            "{from:?} -> {to:?}: {error}"
        );
    }
}

// Everything the second dispatch certifies is refused before the first
// dispatch can publish: no queue, root or token change is possible.
#[test]
fn fresh_dispatch_certification_refuses_altered_suffix_and_injected_calls() {
    let source = second_dispatch_fixture();
    let program = emit(&Scratch::new(), &source);
    let code = decode(&program);
    let (dispatch, handoff, _) = second_dispatch_site(&code, &program);
    let arg = &code[dispatch - 1];
    let staged = &code[dispatch + 1];
    let load = &code[dispatch + 2];
    let call_arg = &code[dispatch + 3];
    let result = &code[dispatch + 5];
    let block = &program.code[arg.ip..result.ip + 1 + result.args.len()];
    let other_id = u32::try_from(
        program
            .constants
            .iter()
            .position(|value| *value == Value::Float(1.0))
            .unwrap(),
    )
    .unwrap();

    const SUFFIX: &str = "dispatch requires the sealed finalizer result consumer";
    const CHILD: &str = "dispatch requires the sealed child metatable write";
    let mut cases: Vec<(&str, Program, &str)> = Vec::new();
    // A second issuance and CallValue in the same suffix.
    cases.push((
        "duplicated issuance",
        splice_code(&program, arg.ip, block),
        SUFFIX,
    ));
    // The certified call site moved by one instruction.
    let nop = [OpCode::Nop as u8];
    cases.push((
        "shifted dispatch site",
        splice_code(&program, staged.ip + 1 + staged.args.len(), &nop),
        SUFFIX,
    ));
    // A different constant for the issuance argument.
    let mut changed = program.clone();
    changed.code[arg.ip + 1..arg.ip + 5].copy_from_slice(&other_id.to_le_bytes());
    cases.push(("changed issuance constant", changed, SUFFIX));
    // An injected completion or retirement call after the handoff.
    for (label, bytes) in [
        (
            "injected completion",
            [
                &program.code[arg.ip..arg.ip + 5],
                &program.code[call_arg.ip..call_arg.ip + 5],
                &[OpCode::Call as u8, 9, 0, 2],
                &[OpCode::Stloc as u8, staged.args[0]],
            ]
            .concat(),
        ),
        (
            "injected retirement",
            [
                &program.code[arg.ip..arg.ip + 5],
                &[OpCode::Call as u8, 10, 0, 1],
                &[OpCode::Stloc as u8, staged.args[0]],
            ]
            .concat(),
        ),
    ] {
        cases.push((label, splice_code(&program, arg.ip, &bytes), SUFFIX));
    }
    // A replayed child metatable getter or store.
    let getter = exact_call(&code, [12, 0, 1]);
    let getter_seq = &program.code[code[getter - 1].ip..code[getter].ip + 4];
    let child = program.script_functions[0].entry_ip as usize;
    cases.push((
        "replayed child getter",
        splice_code(&program, code[getter].ip + 4, getter_seq),
        CHILD,
    ));
    let store = code
        .iter()
        .enumerate()
        .filter(|(_, insn)| insn.ip > child && insn.op == OpCode::Call && insn.args == [3, 0, 3])
        .map(|(index, _)| index)
        .next_back()
        .expect("the child metatable store");
    let store_seq = &program.code[code[store - 2].ip..code[store].ip + 4];
    cases.push((
        "replayed child store",
        splice_code(
            &program,
            code[store + 1].ip + 1 + code[store + 1].args.len(),
            store_seq,
        ),
        CHILD,
    ));

    // The literal second handoff is the last certified call before the
    // dispatch; all these programs still reach the first issuance.
    assert!(code[handoff].ip < arg.ip && load.args[0] == staged.args[0]);
    assert_eq!(program.imports.len(), 16, "no import is added");
    for (label, hacked, expected) in cases {
        let checked = checked_program(&hacked);
        let first_issue = {
            let hacked_code = decode(&checked);
            hacked_code[issue_calls(&hacked_code)[0]].ip
        };
        let mut vm = bind(checked);
        pause(&mut vm, first_issue, 0);
        let before = snapshot(&mut vm);
        expect_fault(&mut vm, expected);
        assert_ne!(state(&mut vm), Some("FreshPublished"), "{label}");
        assert_eq!(
            host_owner::finalizer_handoff(&vm.host_context()),
            Some((before.action, before.frame)),
            "{label}"
        );
        let mut host = vm.host_context();
        assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
        assert_eq!(
            heap::pending_finalizer_published_count(&mut host).unwrap(),
            0
        );
        assert_eq!(host_owner::userdata_local_tokens(&host).len(), 1);
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert_eq!(graph.stats().collections, 1, "{label}");
        assert_eq!(graph.stats().live_roots, 2, "{label}");
    }
}

// A forged owner state at the second issuance is refused before it can stage
// a dispatch or move any root.
#[test]
fn fresh_dispatch_refuses_forged_fresh_owner_state() {
    let source = second_dispatch_fixture();
    let program = checked_program(&emit(&Scratch::new(), &source));
    let code = decode(&program);
    let (dispatch, _, alloc) = second_dispatch_site(&code, &program);
    let select = exact_call(&code, [15, 0, 1]);
    let handoff = second_handoff_call(&code, select);
    let hidden = u8::try_from(program.root_callable_bindings[0].local_slot).unwrap();

    type Observed = (
        usize,
        usize,
        u32,
        u32,
        u32,
        Option<heap::RootFrameId>,
        Option<heap::UserdataRef>,
        Option<heap::ClosureRef>,
        (bool, bool),
        usize,
    );
    fn observe(vm: &mut Vm) -> Observed {
        let mut host = vm.host_context();
        let resources = host.resource_count();
        let pending = heap::pending_finalizer_count(&mut host).unwrap();
        let published = heap::pending_finalizer_published_count(&mut host).unwrap();
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        let frame = graph.current_frame();
        let (fresh, closure, flags) = match frame {
            Some(frame) => (
                graph.rooted_userdata(frame, 0).unwrap(),
                graph.rooted_closure(frame, 1).unwrap(),
                graph
                    .rooted_userdata(frame, 0)
                    .unwrap()
                    .map(|userdata| graph.finalizer_flags(userdata).unwrap())
                    .unwrap_or((false, false)),
            ),
            None => (None, None, (false, false)),
        };
        let stats = graph.stats();
        (
            pending,
            published,
            stats.collections,
            stats.root_slots,
            stats.live_roots,
            frame,
            fresh,
            closure,
            flags,
            resources,
        )
    }

    for case in [
        "token",
        "cleared closure",
        "stale closure",
        "cloned callable",
    ] {
        let artifact = program.clone();
        let mut vm = bind(artifact);
        pause(&mut vm, code[alloc].ip, 0);
        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, code[handoff].ip, 0);
        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, code[handoff + 1].ip, 0);
        assert_eq!(state(&mut vm), Some("FreshHandedOff"));
        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, code[dispatch].ip, 0);
        assert_eq!(state(&mut vm), Some("FreshHandedOff"));
        let expected = match case {
            "token" => {
                let mut host = vm.host_context();
                let fresh = host.scope_state::<heap::LuaHeap>().unwrap();
                let frame = fresh.current_frame().unwrap();
                let userdata = fresh.rooted_userdata(frame, 0).unwrap().unwrap();
                let metatable = fresh.userdata_metatable(userdata).unwrap().unwrap();
                heap::with_heap(&mut host, |heap| {
                    let raw = heap.published_token(metatable)?;
                    heap.unbind_userdata_token(userdata)?;
                    heap.bind_userdata_token(userdata, raw)
                })
                .unwrap();
                heap::HeapError::TokenMismatch.to_string()
            }
            "cleared closure" => {
                let mut host = vm.host_context();
                let frame = host
                    .scope_state::<heap::LuaHeap>()
                    .unwrap()
                    .current_frame()
                    .unwrap();
                heap::with_heap(&mut host, |heap| heap.clear_root(frame, 1)).unwrap();
                heap::HeapError::Scope("dispatch requires the exact finalizer roots".into())
                    .to_string()
            }
            "stale closure" => {
                let mut host = vm.host_context();
                let frame = host
                    .scope_state::<heap::LuaHeap>()
                    .unwrap()
                    .current_frame()
                    .unwrap();
                heap::with_heap(&mut host, |heap| {
                    heap.stale_finalizer_closure_root(frame, 1);
                    Ok(())
                })
                .unwrap();
                heap::HeapError::StaleHandle.to_string()
            }
            "cloned callable" => {
                let Value::Callable(original) = &vm.locals()[usize::from(hidden)] else {
                    panic!("the hidden root binding is a callable");
                };
                let replacement = Arc::new((**original).clone());
                assert_eq!(replacement.prototype_id, original.prototype_id);
                assert!(!Arc::ptr_eq(&replacement, original));
                vm.set_local(hidden, Value::Callable(replacement)).unwrap();
                "userdata finalizer requires the VM-issued zero-capture function".into()
            }
            _ => unreachable!(),
        };
        let before = observe(&mut vm);
        expect_fault(&mut vm, &expected);
        assert_eq!(state(&mut vm), Some("FreshHandedOff"), "{case}");
        assert_eq!(observe(&mut vm), before, "{case}: refusal changed the heap");
        println!("{case}: {expected}; fresh state unchanged");
    }
}

// The two-round artifact is only certified when the whole child body is the
// exact straight-line plan. A branch that skips the getter/store in the second
// round, a relocated peer allocation, or a changed peer binding ID must all be
// refused at certification, before the first dispatch can publish anything.
#[test]
fn fresh_child_body_certification_refuses_branch_and_peer_mutations() {
    use super::float_producer::Insn;

    const CHILD: &str = "dispatch requires the sealed child metatable write";
    let source = second_dispatch_fixture();
    let program = checked_program(&emit(&Scratch::new(), &source));
    let code = decode(&program);
    let param_slot = u8::try_from(program.callable_prototypes[0].parameter_slots[0]).unwrap();
    let peer = code
        .iter()
        .position(|insn: &Insn<'_>| insn.op == OpCode::Call && insn.args == [2, 0, 1])
        .expect("one peer allocation");
    let peer_ldc = &code[peer - 1];
    assert_eq!(peer_ldc.op, OpCode::Ldc);
    assert_eq!(u32::from(param_slot), 3);
    let getter = code
        .iter()
        .position(|insn: &Insn<'_>| insn.op == OpCode::Call && insn.args == [12, 0, 1])
        .expect("one child metatable getter");
    let store = &code[getter + 3];
    assert_eq!((store.op, store.args), (OpCode::Call, &[3, 0, 3][..]));

    // A conditional branch only the fresh round (ID 7) takes: round one still
    // stores and completes, round two would skip the getter and the store.
    let mut insert = Vec::new();
    insert.push(OpCode::Ldloc as u8);
    insert.push(param_slot);
    insert.push(OpCode::Ldc as u8);
    let seven = u32::try_from(
        program
            .constants
            .iter()
            .position(|value| *value == Value::Float(7.0))
            .expect("fresh binding constant"),
    )
    .unwrap();
    insert.extend_from_slice(&seven.to_le_bytes());
    insert.push(OpCode::Ceq as u8);
    let at = code[getter - 3].ip;
    let len = u32::try_from(insert.len() + 10).unwrap();
    insert.push(OpCode::Brfalse as u8);
    insert.extend_from_slice(&(u32::try_from(at).unwrap() + len).to_le_bytes());
    insert.push(OpCode::Br as u8);
    let skip = u32::try_from(code[getter + 5].ip).unwrap() + len;
    insert.extend_from_slice(&skip.to_le_bytes());
    let branched = splice_code(&program, at, &insert);

    // The peer allocation moved one instruction later.
    let shifted = splice_code(&program, code[peer].ip, &[OpCode::Nop as u8]);

    // The peer allocation names another binding ID.
    let mut rebound = program.clone();
    let one = u32::try_from(
        program
            .constants
            .iter()
            .position(|value| *value == Value::Float(1.0))
            .unwrap(),
    )
    .unwrap();
    rebound.code[peer_ldc.ip + 1..peer_ldc.ip + 5].copy_from_slice(&one.to_le_bytes());

    for (label, artifact) in [
        ("branched child body", branched),
        ("shifted peer allocation", shifted),
        ("rebound peer allocation", rebound),
    ] {
        let checked = checked_program(&artifact);
        let hacked = decode(&checked);
        let first_issue = hacked[issue_calls(&hacked)[0]].ip;
        let mut vm = bind(checked);
        pause(&mut vm, first_issue, 0);
        let before = snapshot(&mut vm);
        expect_fault(&mut vm, CHILD);
        assert!(
            !matches!(
                state(&mut vm),
                Some("FreshPublished" | "FreshHandedOff" | "FreshDispatchIssued")
            ),
            "{label} entered a post-issuance state"
        );
        assert_eq!(
            host_owner::finalizer_handoff(&vm.host_context()),
            Some((before.action, before.frame)),
            "{label}"
        );
        let mut host = vm.host_context();
        assert_eq!(
            heap::pending_finalizer_count(&mut host).unwrap(),
            0,
            "{label}"
        );
        assert_eq!(
            heap::pending_finalizer_published_count(&mut host).unwrap(),
            0,
            "{label}"
        );
        assert_eq!(host_owner::userdata_local_tokens(&host).len(), 1, "{label}");
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert_eq!(graph.stats().collections, 1, "{label}");
        assert_eq!(graph.stats().live_roots, 2, "{label}");
        println!("{label}: refused at certification with {CHILD}");
    }
}

fn bind_with_peer_control(program: Program, control: host_owner::SecondPeerControl) -> Vm {
    let mut vm = Vm::new_with_jit_config(
        program,
        vm::JitConfig {
            enabled: false,
            ..vm::JitConfig::default()
        },
    );
    let mut registry = HostFunctionRegistry::empty();
    host_owner::register_second_peer_control(&mut registry, control).unwrap();
    registry.bind_vm_cached(&mut vm).unwrap();
    vm.set_fuel_check_interval(1).unwrap();
    vm.set_fuel(1);
    vm
}

fn run_until_peer_site(vm: &mut Vm, ip: usize) {
    for _ in 0..4096 {
        assert_eq!(vm.run().unwrap(), VmStatus::Yielded);
        if vm.ip() == ip && vm.call_depth() == 1 && state(vm) == Some("FreshDispatchIssued") {
            return;
        }
        vm.recharge_fuel(1).unwrap();
    }
    panic!("no Fuel yield at the second-round peer site {ip:#x}");
}

#[derive(Clone, Copy)]
struct PeerOwner {
    pending: usize,
    published: usize,
    collections: u32,
    root_slots: u32,
    live_roots: u32,
    frame: Option<heap::RootFrameId>,
    fresh: Option<heap::UserdataRef>,
    closure: Option<heap::ClosureRef>,
    fresh_flags: (bool, bool),
    resources: usize,
    peer: heap::UserdataRef,
}

fn observe_peer_owner(vm: &mut Vm, peer_id: u32) -> PeerOwner {
    let host = vm.host_context();
    let peer = host_owner::userdata_local_tokens(&host)[&peer_id];
    let (pending, published) = {
        let mut host = vm.host_context();
        (
            heap::pending_finalizer_count(&mut host).unwrap(),
            heap::pending_finalizer_published_count(&mut host).unwrap(),
        )
    };
    let host = vm.host_context();
    let resources = host.resource_count();
    let graph = host.scope_state::<heap::LuaHeap>().unwrap();
    let stats = graph.stats();
    let frame = graph.current_frame();
    let (fresh, closure, fresh_flags) = match frame {
        Some(frame) => {
            let fresh = graph.rooted_userdata(frame, 0).unwrap();
            (
                fresh,
                graph.rooted_closure(frame, 1).unwrap(),
                fresh
                    .map(|userdata| graph.finalizer_flags(userdata).unwrap())
                    .unwrap_or((false, false)),
            )
        }
        None => (None, None, (false, false)),
    };
    PeerOwner {
        pending,
        published,
        collections: stats.collections,
        root_slots: stats.root_slots,
        live_roots: stats.live_roots,
        frame,
        fresh,
        closure,
        fresh_flags,
        resources,
        peer,
    }
}

// The second round's peer binding may only be replaced at the certified child
// call site, at the recorded depth, and once. Every refusal keeps the owner
// frame, queue and the mapping it encountered.
#[test]
fn second_peer_reallocation_refuses_forged_site_depth_and_repeat() {
    use host_owner::SecondPeerControl::*;

    let source = second_dispatch_fixture();
    let program = checked_program(&emit(&Scratch::new(), &source));
    let code = decode(&program);
    let peer = code
        .iter()
        .position(|insn| insn.op == OpCode::Call && insn.args == [2, 0, 1])
        .expect("one peer allocation");
    let peer_ip = code[peer].ip;
    let peer_ldc = &code[peer - 1];
    assert_eq!(peer_ldc.op, OpCode::Ldc);
    let peer_id = match program.constants[peer_ldc.addr()] {
        Value::Float(id) => id as u32,
        ref other => panic!("unexpected peer binding {other:?}"),
    };

    for (control, expected) in [
        (
            WrongIp,
            "fresh peer reallocation requires the certified child allocation site",
        ),
        (
            WrongDepth,
            "fresh peer reallocation requires the recorded child stack depth",
        ),
        (Repeat, "fresh peer reallocation is already spent"),
    ] {
        let mut vm = bind_with_peer_control(program.clone(), control);
        run_until_peer_site(&mut vm, peer_ip);
        assert_eq!(state(&mut vm), Some("FreshDispatchIssued"));
        let before = observe_peer_owner(&mut vm, peer_id);
        assert_eq!(
            host_owner::peer_reallocated(&vm.host_context()),
            Some(false)
        );

        vm.recharge_fuel(1).unwrap();
        expect_fault(&mut vm, expected);

        assert_eq!(state(&mut vm), Some("FreshDispatchIssued"));
        let after = observe_peer_owner(&mut vm, peer_id);
        assert_eq!(after.pending, 0);
        assert_eq!(after.published, 0);
        assert_eq!(after.collections, 3);
        assert_eq!((after.root_slots, after.live_roots), (2, 2));
        assert_eq!(after.frame, before.frame);
        assert_eq!(after.fresh, before.fresh);
        assert_eq!(after.closure, before.closure);
        assert_eq!(after.fresh_flags, before.fresh_flags);
        match control {
            Repeat => {
                // The first replacement succeeded; the refused repeat did not
                // allocate a third token or move any root.
                assert_ne!(after.peer, before.peer, "the peer binding was replaced");
                assert_eq!(after.resources, before.resources + 1);
                assert_eq!(host_owner::peer_reallocated(&vm.host_context()), Some(true));
            }
            WrongIp | WrongDepth => {
                assert_eq!(after.peer, before.peer, "the mapping is unchanged");
                assert_eq!(after.resources, before.resources);
                assert_eq!(
                    host_owner::peer_reallocated(&vm.host_context()),
                    Some(false)
                );
            }
        }
        println!("{control:?}: refused with {expected}");
    }
}

const COMPLETE_IMPORT: &str = "lua_internal::complete_rooted_finalizer";
const FRESH_ENVELOPE: &[u8] = &[1, 2, 2, 0, 0, 255];

fn third_completion_fixture() -> PathBuf {
    fixture(true).with_file_name("finalizer-settled-fresh-complete.lua")
}

// The last meaningful instruction strictly before `at`, skipping the synthetic
// `Ldc Null; Stloc` clears Core schedules between uses.
fn previous_meaningful(
    code: &[super::float_producer::Insn<'_>],
    mut at: usize,
    program: &Program,
) -> usize {
    loop {
        let candidate = at - 1;
        if at >= 2
            && code[candidate].op == OpCode::Stloc
            && code[at - 2].op == OpCode::Ldc
            && program.constants[code[at - 2].addr()] == Value::Null
        {
            at -= 2;
        } else {
            return candidate;
        }
    }
}

struct FreshCompletion {
    dispatch: usize,
    staged: u8,
    result: u8,
    result_store: usize,
    ldc: usize,
    load: usize,
    call: usize,
    store: usize,
    destination: u8,
}

// The certified completion tail after the second dispatch result store:
// `Ldc Float(7)`, `Ldloc result`, `Call [9,0,2]`, `Stloc destination`.
fn fresh_completion(
    code: &[super::float_producer::Insn<'_>],
    program: &Program,
) -> FreshCompletion {
    let issues = issue_calls(code);
    let [_, dispatch] = issues.as_slice() else {
        panic!("one issuance per round: {issues:?}")
    };
    let dispatch = *dispatch;
    let completions: Vec<usize> = code
        .iter()
        .enumerate()
        .filter(|(_, insn)| insn.op == OpCode::Call && insn.args == [9, 0, 2])
        .map(|(index, _)| index)
        .collect();
    let [first, call] = completions.as_slice() else {
        panic!("one completion per round: {completions:?}")
    };
    assert!(*first < dispatch && dispatch < *call);
    let call = *call;
    let load = previous_meaningful(code, call, program);
    let ldc = previous_meaningful(code, load, program);
    let store = code
        .iter()
        .position(|insn| insn.ip == code[call].ip + 4)
        .expect("the completion result store");
    let staged = &code[dispatch + 1];
    let result = &code[dispatch + 5];
    assert_eq!((staged.op, staged.args.len()), (OpCode::Stloc, 1));
    assert_eq!((result.op, result.args.len()), (OpCode::Stloc, 1));
    let result_store = dispatch + 5;
    FreshCompletion {
        dispatch,
        staged: staged.args[0],
        result: result.args[0],
        result_store,
        ldc,
        load,
        call,
        store,
        destination: code[store].args[0],
    }
}

// The positive witness for the second, value-level completion: the fresh
// dispatch result is consumed exactly once, the two root slots and the open
// typed token survive, and retirement never runs.
#[test]
fn second_completion_consumes_the_fresh_dispatch_result() {
    let source = third_completion_fixture();
    let output = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(&source)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    assert_eq!(output.stdout, b"vm halted\nstack: []\n");

    let program = checked_program(&emit(&Scratch::new(), &source));
    assert_eq!(program.imports.len(), 16, "no import is added");
    assert_eq!(
        (
            program.imports[9].name.as_str(),
            program.imports[9].arity,
            program.imports[9].return_type
        ),
        (COMPLETE_IMPORT, 2, ValueType::Null)
    );
    let schema = program.host_import_schemas()[9].as_ref().unwrap();
    assert_eq!(schema.name, COMPLETE_IMPORT);
    assert_eq!(schema.return_type, HostTypeSchema::Null);
    let code = decode(&program);
    let site = fresh_completion(&code, &program);
    assert_eq!(
        code.iter()
            .filter(|insn| insn.op == OpCode::Call && insn.args == [9, 0, 2])
            .count(),
        2,
        "one completion per round"
    );
    assert_eq!(
        code.iter()
            .filter(|insn| insn.op == OpCode::CallValue)
            .count(),
        2,
        "the first round and the second dispatch only"
    );
    assert_eq!(program.root_callable_bindings.len(), 1);

    // The tail is exactly the fresh binding constant, the dispatched result
    // local, the canonical completion import and one non-root destination.
    assert_eq!(code[site.ldc].op, OpCode::Ldc);
    assert_eq!(program.constants[code[site.ldc].addr()], Value::Float(7.0));
    assert_eq!(
        (code[site.load].op, code[site.load].args[0]),
        (OpCode::Ldloc, site.result)
    );
    assert_eq!(
        (code[site.call].op, code[site.call].args),
        (OpCode::Call, &[9, 0, 2][..])
    );
    assert_eq!(
        (code[site.store].op, code[site.store].args.len()),
        (OpCode::Stloc, 1)
    );
    assert_ne!(site.destination, site.result);
    assert_ne!(site.destination, site.staged);
    let hidden = usize::from(program.root_callable_bindings[0].local_slot as u8);
    assert_ne!(usize::from(site.destination), hidden);
    // The four completion instructions are contiguous: the operand load is
    // seven bytes past the constant and the recorded return IP is the store.
    assert_eq!(code[site.load].ip, code[site.ldc].ip + 5);
    assert_eq!(code[site.call].ip, code[site.ldc].ip + 7);
    assert_eq!(code[site.store].ip, code[site.call].ip + 4);
    // After the completion only Null clears and the terminal Ret remain.
    let mut at = site.store + 1;
    while code[at].op != OpCode::Ret {
        assert_eq!(code[at].op, OpCode::Ldc, "unexpected instruction");
        assert_eq!(program.constants[code[at].addr()], Value::Null);
        assert_eq!(code[at + 1].op, OpCode::Stloc);
        at += 2;
    }
    assert_eq!(
        code[at + 1].ip,
        program.script_functions[0].entry_ip as usize
    );

    let alloc = exact_call(&code, [13, 0, 3]);
    let clear = exact_call(&code, [14, 0, 2]);
    let select = exact_call(&code, [15, 0, 1]);
    let handoff = second_handoff_call(&code, select);
    let issues = issue_calls(&code);
    let [first_issue, dispatch] = issues.as_slice() else {
        panic!("one issuance per round: {issues:?}")
    };
    let (first_issue, dispatch) = (*first_issue, *dispatch);
    assert!(alloc < clear && clear < select && select < handoff && handoff < dispatch);
    assert!(dispatch < site.call);

    let mut vm = bind(program.clone());
    pause(&mut vm, code[first_issue].ip, 0);
    let first = snapshot(&mut vm);
    let original = first.action.userdata;
    let original_raw = {
        let host = vm.host_context();
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        graph.published_userdata_token(original).unwrap()
    };
    let old_frame = first.frame;
    let closure = match first.action.action {
        heap::PendingFinalizerAction::Closure(closure) => closure,
        _ => panic!("the first publication is a direct closure"),
    };

    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[alloc].ip, 0);
    assert_eq!(state(&mut vm), Some("Retired"));

    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[clear].ip, 0);
    let (fresh, fresh_raw) = {
        let host = vm.host_context();
        let fresh = host_owner::userdata_local_tokens(&host)[&7];
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        (fresh, graph.published_userdata_token(fresh).unwrap())
    };
    assert_ne!(fresh, original);

    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[handoff].ip, 0);
    assert_eq!(state(&mut vm), Some("FreshPublished"));

    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[handoff + 1].ip, 0);
    assert_eq!(state(&mut vm), Some("FreshHandedOff"));

    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[dispatch].ip, 0);
    assert_eq!(state(&mut vm), Some("FreshHandedOff"), "no issuance yet");
    assert_eq!(vm.call_depth(), 0);
    assert_eq!(vm.stack(), [Value::Float(7.0)]);
    let scheduler = |vm: &mut Vm| {
        let host = vm.host_context();
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        (
            graph.scheduler_state().threshold,
            graph.scheduler_finalizer_open(),
        )
    };
    let (outer_threshold, open) = scheduler(&mut vm);
    assert_ne!(outer_threshold, heap::LJ_MAX_MEM);
    assert!(!open, "the first bracket is closed before the fresh issue");
    {
        let mut host = vm.host_context();
        assert!(heap::saved_tail_state(&mut host).unwrap().is_none());
        assert!(heap::saved_mark_query(&host).is_none());
        assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
        assert_eq!(
            heap::pending_finalizer_published_count(&mut host).unwrap(),
            0
        );
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert_eq!(graph.stats().collections, 3);
        assert_eq!((graph.stats().root_slots, graph.stats().live_roots), (2, 2));
        assert_eq!(graph.finalizer_flags(fresh).unwrap(), (false, true));
        let frame = graph.current_frame().expect("the handed-off owner frame");
        assert_ne!(frame.parts().1, old_frame.parts().1);
        assert_eq!(graph.rooted_userdata(frame, 0).unwrap(), Some(fresh));
        assert_eq!(graph.rooted_closure(frame, 1).unwrap(), Some(closure));
        assert!(
            host.borrow_resource_with_key::<heap::LuaUserdataResource>(
                ResourceHandle::from_raw(fresh_raw).unwrap(),
                &heap::LuaUserdataResource::key(),
            )
            .is_ok(),
            "the fresh typed token is still open"
        );
    }

    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[dispatch + 4].ip, 0);
    assert_eq!(state(&mut vm), Some("FreshDispatchIssued"));
    assert_eq!(
        scheduler(&mut vm),
        (heap::LJ_MAX_MEM, true),
        "fresh issue opens its own bracket"
    );
    let staged_slot = usize::from(site.staged);
    let hidden_binding = usize::from(program.root_callable_bindings[0].local_slot as u8);
    let (Value::Callable(issued), Value::Callable(root)) =
        (&vm.locals()[staged_slot], &vm.locals()[hidden_binding])
    else {
        panic!("the staged copy and the hidden binding are callables");
    };
    assert!(Arc::ptr_eq(issued, root));

    let entry = program.script_functions[0].entry_ip as usize;
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, entry, 1);
    assert_eq!(vm.call_depth(), 1);
    let param_slot = usize::from(program.callable_prototypes[0].parameter_slots[0]);
    let frames = vm.execution_frames();
    let child = frames.last().expect("the second child frame");
    assert_eq!(
        child.prototype_id,
        Some(program.root_callable_bindings[0].prototype_id)
    );
    match child.continuation {
        vm::vm::VmFrameContinuation::ResumeBytecode { return_ip } => {
            assert_eq!(return_ip, code[dispatch + 4].ip + 2);
        }
        ref other => panic!("unexpected child continuation {other:?}"),
    }
    assert_eq!(
        vm.locals()[child.local_base + param_slot],
        Value::Float(7.0)
    );

    // The root resumes with exactly the child result, before the discard.
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[site.result_store].ip, 0);
    assert_eq!(vm.call_depth(), 0);
    assert!(matches!(vm.stack(), [Value::Bytes(bytes)] if bytes.as_slice() == FRESH_ENVELOPE));

    // The completion call boundary: both operands are on the stack and the
    // next instruction is the certified return IP the host will observe.
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[site.call].ip, 0);
    assert_eq!(
        state(&mut vm),
        Some("FreshDispatchIssued"),
        "not completed yet"
    );
    assert_eq!(vm.call_depth(), 0);
    match vm.stack() {
        [Value::Float(id), Value::Bytes(bytes)] => {
            assert_eq!(*id, 7.0);
            assert_eq!(bytes.as_slice(), FRESH_ENVELOPE);
        }
        other => panic!("expected the completion operands, got {other:?}"),
    }
    assert_eq!(code[site.store].ip, code[site.call].ip + 4);

    assert_eq!(scheduler(&mut vm), (heap::LJ_MAX_MEM, true));
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[site.store].ip, 0);
    assert_eq!(state(&mut vm), Some("FreshCompleted"));
    assert_eq!(
        scheduler(&mut vm),
        (outer_threshold, false),
        "fresh completion restores the threshold before Halt"
    );
    vm.recharge_fuel(64).unwrap();
    assert_eq!(
        host_owner::Collection::run_vm(&mut vm, None).unwrap(),
        VmStatus::Halted
    );
    assert_eq!(state(&mut vm), Some("FreshCompleted"));
    assert_eq!(vm.call_depth(), 0);
    assert!(vm.stack().is_empty());
    {
        let mut host = vm.host_context();
        assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
        assert_eq!(
            heap::pending_finalizer_published_count(&mut host).unwrap(),
            0
        );
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert_eq!(graph.stats().collections, 3);
        assert_eq!((graph.stats().root_slots, graph.stats().live_roots), (2, 2));
        assert_eq!(graph.finalizer_flags(fresh).unwrap(), (false, true));
        let frame = graph
            .current_frame()
            .expect("the owner frame is still open");
        assert_ne!(frame.parts().1, old_frame.parts().1);
        assert_eq!(graph.rooted_userdata(frame, 0).unwrap(), Some(fresh));
        assert_eq!(graph.rooted_closure(frame, 1).unwrap(), Some(closure));
        let metatable = graph.userdata_metatable(fresh).unwrap().unwrap();
        assert_eq!(graph.number_userdata(metatable, 1.0).unwrap(), Some(fresh));
        assert!(
            host.borrow_resource_with_key::<heap::LuaUserdataResource>(
                ResourceHandle::from_raw(fresh_raw).unwrap(),
                &heap::LuaUserdataResource::key(),
            )
            .is_ok(),
            "completion leaves the fresh typed token open"
        );
        assert!(!graph.userdata_alive(original), "the original stays dead");
        assert!(
            heap::typed_userdata_closed(&host, original_raw).unwrap(),
            "the original token stays closed"
        );
        // Retirement runs in a later stage; the two roots are untouched here.
        assert_eq!(graph.stats().live_roots, 2);
    }
}

// The third marker is what makes the new source distinct from the accepted
// invoke artifact. Every other empty-marker shape is refused by the planner,
// before any VM exists.
#[test]
fn settled_fresh_complete_source_seal_requires_the_third_marker() {
    let invoke = fs::read_to_string(second_dispatch_fixture()).unwrap();
    let complete = fs::read_to_string(third_completion_fixture()).unwrap();
    // Without its own marker the new source is the accepted invoke artifact.
    assert_eq!(
        complete.replacen(
            "do do end end\ndo do do end end end\nreturn",
            "do do end end\nreturn",
            1
        ),
        invoke
    );
    let scratch = Scratch::new();
    let path = scratch.0.join("off-seal-complete.lua");
    let marker = "do end\ndo do end end\ndo do do end end end\nreturn";
    for (from, to) in [
        (marker, "do end\ndo do end end\ndo end\nreturn"),
        (marker, "do end\ndo do end end\ndo do end end\nreturn"),
        (
            marker,
            "do end\ndo do end end\ndo do do do end end end end\nreturn",
        ),
        (
            marker,
            "do end\ndo do end end\ndo local extra = 0 end\nreturn",
        ),
        (
            marker,
            "do end\ndo do end end\ndo do do end end end\nreturn true",
        ),
        (
            marker,
            "do end\ndo do end end\ndo do do end end end\ndo end\nreturn",
        ),
        (marker, "do end\ndo do end end\ndo ; end\nreturn"),
    ] {
        let changed = complete.replacen(from, to, 1);
        assert_ne!(complete, changed, "{from:?} -> {to:?}");
        fs::write(&path, changed).unwrap();
        let error = compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
            .err()
            .expect("off-seal completion source was accepted");
        assert!(
            error.to_string().contains("Plan refusal"),
            "{from:?} -> {to:?}: {error}"
        );
    }
}

// Delete `len` bytes at `at` with the same metadata upkeep as `splice_code`.
pub(super) fn remove_code(program: &Program, at: usize, len: usize) -> Program {
    let mut changed = program.clone();
    let delta = u32::try_from(len).unwrap();
    changed.code.drain(at..at + len);
    changed.debug = None;
    if at <= changed.script_functions[0].entry_ip as usize {
        changed.script_functions[0].entry_ip -= delta;
    }
    changed.script_functions[0].end_ip -= delta;
    for region in &mut changed.function_regions {
        if region.start_ip as usize >= at {
            region.start_ip -= delta;
        }
        if region.end_ip as usize >= at {
            region.end_ip -= delta;
        }
    }
    changed
}

// Everything the second completion certifies is refused before the first
// dispatch can publish: no queue, root or token change is possible.
#[test]
fn fresh_completion_certification_refuses_altered_tail() {
    const SUFFIX: &str = "dispatch requires the sealed finalizer result consumer";
    let source = third_completion_fixture();
    let program = checked_program(&emit(&Scratch::new(), &source));
    let code = decode(&program);
    let site = fresh_completion(&code, &program);
    let hidden = u8::try_from(program.root_callable_bindings[0].local_slot).unwrap();
    let issues = issue_calls(&code);
    let first_issue = issues[0];
    let dispatch_copy = code[first_issue + 1].args[0];
    let other_id = u32::try_from(
        program
            .constants
            .iter()
            .position(|value| *value == Value::Float(1.0))
            .unwrap(),
    )
    .unwrap();
    let call_ip = code[site.call].ip;
    let ldc_ip = code[site.ldc].ip;
    let load_ip = code[site.load].ip;
    let store_ip = code[site.store].ip;

    let mut cases: Vec<(&str, Program)> = Vec::new();
    // The completion call itself is gone but its operands remain.
    cases.push(("missing completion", remove_code(&program, call_ip, 4)));
    // One instruction of padding before the certified constant.
    cases.push((
        "shifted completion",
        splice_code(&program, ldc_ip, &[OpCode::Nop as u8]),
    ));
    // A different import, arity or identity constant.
    for (label, at, bytes) in [
        ("import changed", call_ip, [OpCode::Call as u8, 10, 0, 2]),
        ("argc one", call_ip, [OpCode::Call as u8, 9, 0, 1]),
        ("argc three", call_ip, [OpCode::Call as u8, 9, 0, 3]),
    ] {
        let mut changed = program.clone();
        changed.code[at..at + 4].copy_from_slice(&bytes);
        cases.push((label, changed));
    }
    let mut changed = program.clone();
    changed.code[ldc_ip + 1..ldc_ip + 5].copy_from_slice(&other_id.to_le_bytes());
    cases.push(("changed identity constant", changed));
    // The consumed value must be the dispatch result, not the staged copy.
    let mut changed = program.clone();
    changed.code[load_ip + 1] = site.staged;
    cases.push(("result operand is the staged copy", changed));
    // A destination that would overwrite a protected binding.
    for (label, slot) in [
        ("destination is a root binding", hidden),
        ("destination is the dispatch copy", dispatch_copy),
    ] {
        let mut changed = program.clone();
        changed.code[store_ip + 1] = slot;
        cases.push((label, changed));
    }
    // A whole second completion injected before the certified one.
    let duplicate = program.code[ldc_ip..store_ip + 2].to_vec();
    cases.push((
        "injected second completion",
        splice_code(&program, ldc_ip, &duplicate),
    ));

    assert_eq!(program.imports.len(), 16, "no import is added");
    assert_eq!(code[site.load].args[0], site.result);
    for (label, hacked) in cases {
        // Some mutations break the VMBC contract itself (an import arity or a
        // slot that no longer exists), so the artifact never reaches the owner.
        if let Err(error) = validate_program(&hacked, 0) {
            println!("{label}: refused by VMBC validation: {error:?}");
            continue;
        }
        let checked = checked_program(&hacked);
        let first_issue = {
            let hacked_code = decode(&checked);
            hacked_code[issue_calls(&hacked_code)[0]].ip
        };
        let mut vm = bind(checked);
        pause(&mut vm, first_issue, 0);
        let before = snapshot(&mut vm);
        expect_fault(&mut vm, SUFFIX);
        assert_ne!(state(&mut vm), Some("FreshPublished"), "{label}");
        assert_eq!(
            host_owner::finalizer_handoff(&vm.host_context()),
            Some((before.action, before.frame)),
            "{label}"
        );
        let mut host = vm.host_context();
        assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
        assert_eq!(
            heap::pending_finalizer_published_count(&mut host).unwrap(),
            0
        );
        assert_eq!(host_owner::userdata_local_tokens(&host).len(), 1);
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert_eq!(graph.stats().collections, 1, "{label}");
        assert_eq!(graph.stats().live_roots, 2, "{label}");
    }
}

#[derive(Debug, PartialEq, Eq)]
struct FreshCompletionObservation {
    pending: usize,
    published: usize,
    collections: u32,
    root_slots: u32,
    live_roots: u32,
    frame: Option<heap::RootFrameId>,
    fresh: Option<heap::UserdataRef>,
    closure: Option<heap::ClosureRef>,
    flags: (bool, bool),
    resources: usize,
}

fn observe_fresh_completion(vm: &mut Vm) -> FreshCompletionObservation {
    let mut host = vm.host_context();
    let resources = host.resource_count();
    let pending = heap::pending_finalizer_count(&mut host).unwrap();
    let published = heap::pending_finalizer_published_count(&mut host).unwrap();
    let graph = host.scope_state::<heap::LuaHeap>().unwrap();
    let frame = graph.current_frame();
    let (fresh, closure, flags) = match frame {
        Some(frame) => (
            graph.rooted_userdata(frame, 0).unwrap(),
            graph.rooted_closure(frame, 1).unwrap(),
            graph
                .rooted_userdata(frame, 0)
                .unwrap()
                .map(|userdata| graph.finalizer_flags(userdata).unwrap())
                .unwrap_or((false, false)),
        ),
        None => (None, None, (false, false)),
    };
    let stats = graph.stats();
    FreshCompletionObservation {
        pending,
        published,
        collections: stats.collections,
        root_slots: stats.root_slots,
        live_roots: stats.live_roots,
        frame,
        fresh,
        closure,
        flags,
        resources,
    }
}

// The completion entry point is only reachable for a staged fresh dispatch at
// its recorded site. Every other caller is refused before any state write.
#[test]
fn fresh_completion_refuses_out_of_state_calls() {
    let source = third_completion_fixture();
    let program = checked_program(&emit(&Scratch::new(), &source));
    let code = decode(&program);
    let site = fresh_completion(&code, &program);
    let id = Value::Float(7.0);
    let result = Value::bytes(FRESH_ENVELOPE.to_vec());
    let alloc = exact_call(&code, [13, 0, 3]);
    let handoff = second_handoff_call(&code, exact_call(&code, [15, 0, 1]));

    let expect_probe = |vm: &mut Vm, expected: &str| {
        let error = host_owner::probe_finalizer_completion(vm, &id, &result).unwrap_err();
        assert!(
            matches!(&error, VmError::HostError(message) if message == expected),
            "expected {expected:?}, got {error:?}"
        );
        println!("refused: {expected}");
    };

    // A staged handoff has no dispatch to complete.
    let mut vm = bind(program.clone());
    pause(&mut vm, code[alloc].ip, 0);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[handoff].ip, 0);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[handoff + 1].ip, 0);
    assert_eq!(state(&mut vm), Some("FreshHandedOff"));
    let before = observe_fresh_completion(&mut vm);
    expect_probe(&mut vm, "completion requires a finalizer dispatch");
    assert_eq!(state(&mut vm), Some("FreshHandedOff"));
    assert_eq!(observe_fresh_completion(&mut vm), before);

    // A staged dispatch at the wrong IP is refused on the recorded site.
    let mut vm = bind(program.clone());
    pause(&mut vm, code[handoff].ip, 0);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[handoff + 1].ip, 0);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[site.dispatch].ip, 0);
    assert_eq!(state(&mut vm), Some("FreshHandedOff"));
    vm.recharge_fuel(1).unwrap();
    let dispatch_post_ip = code[site.dispatch + 1].ip;
    pause(&mut vm, dispatch_post_ip, 0);
    assert_eq!(state(&mut vm), Some("FreshDispatchIssued"));
    assert_ne!(vm.ip(), code[site.store].ip);
    let before = observe_fresh_completion(&mut vm);
    expect_probe(
        &mut vm,
        "fresh completion requires the recorded root call site",
    );
    assert_eq!(state(&mut vm), Some("FreshDispatchIssued"));
    assert_eq!(observe_fresh_completion(&mut vm), before);

    // A completed round refuses a replay with the dedicated message.
    let mut vm = bind(program.clone());
    vm.recharge_fuel(1024).unwrap();
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(state(&mut vm), Some("FreshCompleted"));
    let before = observe_fresh_completion(&mut vm);
    expect_probe(&mut vm, "fresh finalizer already completed");
    assert_eq!(state(&mut vm), Some("FreshCompleted"));
    assert_eq!(observe_fresh_completion(&mut vm), before);
    assert_eq!(before.live_roots, 2, "retirement never ran");
}

const FRESH_RETIRE_IMPORT: &str = "lua_internal::retire_rooted_finalizer";

fn fourth_marker_fixture() -> PathBuf {
    fixture(true).with_file_name("finalizer-settled-fresh-retire.lua")
}

struct FreshRetirement {
    ldc: usize,
    call: usize,
    store: usize,
    destination: u8,
}

// The certified retirement tail after the completion store:
// `Ldc Float(7)`, `Call [10,0,1]`, `Stloc destination`. The canonical
// retirement import is the one the first round already projected.
fn fresh_retirement(
    code: &[super::float_producer::Insn<'_>],
    program: &Program,
    completion: &FreshCompletion,
) -> FreshRetirement {
    assert_eq!(
        code.iter()
            .filter(|insn| insn.op == OpCode::Call && insn.args == [10, 0, 1])
            .count(),
        2,
        "one retirement per round"
    );
    let call = code
        .iter()
        .enumerate()
        .position(|(index, insn)| {
            index > completion.store && insn.op == OpCode::Call && insn.args == [10, 0, 1]
        })
        .expect("the fresh retirement call");
    let ldc = previous_meaningful(code, call, program);
    let store = code
        .iter()
        .position(|insn| insn.ip == code[call].ip + 4)
        .expect("the retirement result store");
    assert_eq!((code[store].op, code[store].args.len()), (OpCode::Stloc, 1));
    FreshRetirement {
        ldc,
        call,
        store,
        destination: code[store].args[0],
    }
}

// Walks the artifact from the bind to the suspended completion call, the last
// stop before the value-level completion runs.
fn drive_to_completion(
    vm: &mut Vm,
    code: &[super::float_producer::Insn<'_>],
    completion: &FreshCompletion,
) {
    let issues = issue_calls(code);
    let [first_issue, dispatch] = issues.as_slice() else {
        panic!("one issuance per round: {issues:?}")
    };
    let alloc = exact_call(code, [13, 0, 3]);
    let handoff = second_handoff_call(code, exact_call(code, [15, 0, 1]));
    pause(vm, code[*first_issue].ip, 0);
    vm.recharge_fuel(1).unwrap();
    pause(vm, code[alloc].ip, 0);
    vm.recharge_fuel(1).unwrap();
    pause(vm, code[handoff].ip, 0);
    vm.recharge_fuel(1).unwrap();
    pause(vm, code[handoff + 1].ip, 0);
    vm.recharge_fuel(1).unwrap();
    pause(vm, code[*dispatch].ip, 0);
    vm.recharge_fuel(1).unwrap();
    pause(vm, code[*dispatch + 4].ip, 0);
    vm.recharge_fuel(1).unwrap();
    let entry = vm.program().script_functions[0].entry_ip as usize;
    pause(vm, entry, 1);
    vm.recharge_fuel(1).unwrap();
    pause(vm, code[completion.result_store].ip, 0);
    vm.recharge_fuel(1).unwrap();
    pause(vm, code[completion.call].ip, 0);
}

// The retirement observation keeps no frame authority: every field is read
// from an identity the test already holds, so the same struct can be compared
// across the retirement that destroys the root frame.
#[derive(Debug, PartialEq, Eq)]
struct FreshRetirementObservation {
    queue: (usize, usize),
    collections: u32,
    root_slots: u32,
    live_roots: u32,
    frame: Option<heap::RootFrameId>,
    fresh_flags: (bool, bool),
    fresh_raw: u64,
    locals: std::collections::HashMap<u32, heap::UserdataRef>,
    resources: usize,
    scan: heap::ScanMeter,
    tail: bool,
    mark: bool,
}

fn observe_fresh_retirement(vm: &mut Vm) -> FreshRetirementObservation {
    let mut host = vm.host_context();
    let resources = host.resource_count();
    let queue = (
        heap::pending_finalizer_count(&mut host).unwrap(),
        heap::pending_finalizer_published_count(&mut host).unwrap(),
    );
    let tail = heap::saved_tail_state(&mut host).unwrap().is_some();
    let mark = heap::saved_mark_query(&host).is_some();
    let locals = host_owner::userdata_local_tokens(&host).clone();
    let graph = host.scope_state::<heap::LuaHeap>().unwrap();
    let fresh = locals[&7];
    let stats = graph.stats();
    FreshRetirementObservation {
        queue,
        collections: stats.collections,
        root_slots: stats.root_slots,
        live_roots: stats.live_roots,
        frame: graph.current_frame(),
        fresh_flags: graph.finalizer_flags(fresh).unwrap(),
        fresh_raw: graph.published_userdata_token(fresh).unwrap(),
        locals,
        resources,
        scan: graph.scan_meter(),
        tail,
        mark,
    }
}

// The positive witness for the fresh retirement: the sealed completion keeps
// running into one certified retirement of the fresh owner root frame, both
// root slots are released, and the typed token stays open and observable.
#[test]
fn fresh_retirement_leaves_the_typed_token_open() {
    let source = fourth_marker_fixture();
    let output = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(&source)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    assert_eq!(output.stdout, b"vm halted\nstack: []\n");

    let program = checked_program(&emit(&Scratch::new(), &source));
    assert_eq!(program.imports.len(), 16, "the retirement import is reused");
    assert_eq!(
        (
            program.imports[10].name.as_str(),
            program.imports[10].arity,
            program.imports[10].return_type
        ),
        (FRESH_RETIRE_IMPORT, 1, ValueType::Null)
    );
    let schema = program.host_import_schemas()[10].as_ref().unwrap();
    assert_eq!(schema.name, FRESH_RETIRE_IMPORT);
    assert_eq!(schema.return_type, HostTypeSchema::Null);
    let code = decode(&program);
    let completion = fresh_completion(&code, &program);
    let retirement = fresh_retirement(&code, &program, &completion);
    assert_eq!(
        program.constants[code[retirement.ldc].addr()],
        Value::Float(7.0),
        "the retirement operand is the fresh binding constant"
    );
    assert_eq!(
        (code[retirement.call].op, code[retirement.call].args),
        (OpCode::Call, &[10, 0, 1][..])
    );
    assert_eq!(
        code[retirement.store].ip,
        code[retirement.call].ip + 4,
        "the retirement stores immediately after its call"
    );
    assert_eq!(
        retirement.destination, completion.destination,
        "the retirement reuses the shared ignored slot"
    );
    assert!(
        completion.store < retirement.ldc,
        "the retirement follows the completion store"
    );
    assert_eq!(
        code.iter()
            .filter(|insn| insn.op == OpCode::CallValue)
            .count(),
        2,
        "the first round and the second dispatch only"
    );
    assert_eq!(
        code.iter()
            .filter(|insn| insn.op == OpCode::Call && insn.args == [9, 0, 2])
            .count(),
        2,
        "one completion per round"
    );
    // After the retirement store only Null clears and the terminal Ret remain.
    let mut at = retirement.store + 1;
    while code[at].op != OpCode::Ret {
        assert_eq!(code[at].op, OpCode::Ldc, "unexpected instruction");
        assert_eq!(program.constants[code[at].addr()], Value::Null);
        assert_eq!(code[at + 1].op, OpCode::Stloc);
        at += 2;
    }
    assert_eq!(
        code[at + 1].ip,
        program.script_functions[0].entry_ip as usize
    );

    let mut vm = bind(program.clone());
    pause(&mut vm, code[issue_calls(&code)[0]].ip, 0);
    let first = snapshot(&mut vm);
    let original = first.action.userdata;
    let original_raw = {
        let host = vm.host_context();
        host.scope_state::<heap::LuaHeap>()
            .unwrap()
            .published_userdata_token(original)
            .unwrap()
    };
    let closure = match first.action.action {
        heap::PendingFinalizerAction::Closure(closure) => closure,
        _ => panic!("the first publication is a direct closure"),
    };
    drive_to_completion(&mut vm, &code, &completion);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[retirement.ldc].ip, 0);
    assert_eq!(state(&mut vm), Some("FreshCompleted"));

    let mut expected = observe_fresh_retirement(&mut vm);
    assert_eq!((expected.root_slots, expected.live_roots), (2, 2));
    let fresh_frame = current_frame(&mut vm);
    assert_eq!(expected.frame, Some(fresh_frame));
    let fresh = expected.locals[&7];
    assert_eq!(expected.fresh_flags, (false, true));
    {
        let host = vm.host_context();
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        let frame = graph.current_frame().expect("the fresh owner frame");
        assert_eq!(graph.rooted_userdata(frame, 0).unwrap(), Some(fresh));
        assert_eq!(graph.rooted_closure(frame, 1).unwrap(), Some(closure));
    }
    assert_eq!(vm.call_depth(), 0);

    vm.recharge_fuel(64).unwrap();
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(state(&mut vm), Some("FreshRetired"));
    assert_eq!(vm.call_depth(), 0);
    assert!(vm.stack().is_empty());

    expected.root_slots = 0;
    expected.live_roots = 0;
    expected.frame = None;
    let after = observe_fresh_retirement(&mut vm);
    assert_eq!(
        after, expected,
        "the retirement releases only the root frame and its two slots"
    );
    assert_eq!(after.collections, 3, "no collection runs here");
    assert_eq!(after.queue, (0, 0), "no pending finalizer is left");
    assert!(!after.tail && !after.mark, "no saved tail or mark");
    assert_eq!(
        after.locals[&7], fresh,
        "the fresh local token is unchanged"
    );

    let host = vm.host_context();
    let graph = host.scope_state::<heap::LuaHeap>().unwrap();
    assert_eq!(
        graph.current_frame(),
        None,
        "the fresh owner frame is retired"
    );
    assert!(matches!(
        graph.rooted_userdata(fresh_frame, 0),
        Err(heap::HeapError::StaleFrame)
    ));
    assert!(matches!(
        graph.rooted_closure(fresh_frame, 1),
        Err(heap::HeapError::StaleFrame)
    ));
    // The fresh token is deliberately still open and observable.
    assert!(
        !heap::typed_userdata_closed(&host, after.fresh_raw).unwrap(),
        "the fresh typed token stays open"
    );
    assert!(graph.userdata_alive(fresh));
    assert_eq!(graph.finalizer_flags(fresh).unwrap(), (false, true));
    let metatable = graph.userdata_metatable(fresh).unwrap().unwrap();
    assert_eq!(graph.number_userdata(metatable, 1.0).unwrap(), Some(fresh));
    assert!(
        host.borrow_resource_with_key::<heap::LuaUserdataResource>(
            ResourceHandle::from_raw(after.fresh_raw).unwrap(),
            &heap::LuaUserdataResource::key(),
        )
        .is_ok(),
        "the fresh typed resource is still borrowable"
    );
    // The original stays dead with its own token closed.
    assert!(!graph.userdata_alive(original));
    assert!(heap::typed_userdata_closed(&host, original_raw).unwrap());
    // The retirement state retains the completion identity and no frame
    // authority: the frame it names is already stale.
    let (local, publication, action, retired) =
        host_owner::finalizer_fresh_retirement(&host).expect("the fresh retirement identity");
    assert_eq!(local, 7);
    assert_eq!(publication.userdata(), fresh);
    assert_eq!(action.userdata, fresh, "the fresh action, not the original");
    assert_eq!(action.roots_written, 2);
    assert_eq!(retired, fresh_frame);
    println!(
        "retired fresh {:?}; 2 -> 0 roots, token {:#x} still open, state FreshRetired",
        fresh_frame.parts(),
        after.fresh_raw
    );
}

// The completion fixture still has no retirement call, so the probe must not
// see one: the accepted-but-missing artifact stays byte-identical.
#[test]
fn third_completion_keeps_no_fresh_retirement_site() {
    let source = third_completion_fixture();
    let program = checked_program(&emit(&Scratch::new(), &source));
    let code = decode(&program);
    assert_eq!(
        code.iter()
            .filter(|insn| insn.op == OpCode::Call && insn.args == [10, 0, 1])
            .count(),
        1,
        "the first round's retirement only"
    );
    let mut vm = bind(program.clone());
    vm.recharge_fuel(1024).unwrap();
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(state(&mut vm), Some("FreshCompleted"));
    let host = vm.host_context();
    let graph = host.scope_state::<heap::LuaHeap>().unwrap();
    assert_eq!((graph.stats().root_slots, graph.stats().live_roots), (2, 2));
    assert!(graph.current_frame().is_some());
}

fn current_frame(vm: &mut Vm) -> heap::RootFrameId {
    let host = vm.host_context();
    host.scope_state::<heap::LuaHeap>()
        .unwrap()
        .current_frame()
        .expect("the fresh owner frame")
}

// Everything the fresh retirement certifies is refused before the first
// dispatch can publish: no queue, root or token change is possible.
#[test]
fn fresh_retirement_certification_refuses_altered_tail() {
    const SUFFIX: &str = "dispatch requires the sealed finalizer result consumer";
    let source = fourth_marker_fixture();
    let program = checked_program(&emit(&Scratch::new(), &source));
    let code = decode(&program);
    let completion = fresh_completion(&code, &program);
    let retirement = fresh_retirement(&code, &program, &completion);
    let hidden = u8::try_from(program.root_callable_bindings[0].local_slot).unwrap();
    let issues = issue_calls(&code);
    let first_issue = issues[0];
    let dispatch_copy = code[first_issue + 1].args[0];
    let other_id = u32::try_from(
        program
            .constants
            .iter()
            .position(|value| *value == Value::Float(1.0))
            .unwrap(),
    )
    .unwrap();
    let call_ip = code[retirement.call].ip;
    let ldc_ip = code[retirement.ldc].ip;
    let store_ip = code[retirement.store].ip;

    let mut cases: Vec<(&str, Program)> = Vec::new();
    // The retirement call itself is gone but its operands remain.
    cases.push(("missing retirement", remove_code(&program, call_ip, 4)));
    // One instruction of padding before the certified constant.
    cases.push((
        "shifted retirement",
        splice_code(&program, ldc_ip, &[OpCode::Nop as u8]),
    ));
    // A different import or arity on the canonical retirement call.
    for (label, bytes) in [
        ("import nine", [OpCode::Call as u8, 9, 0, 1]),
        ("import eleven", [OpCode::Call as u8, 11, 0, 1]),
        ("import twelve", [OpCode::Call as u8, 12, 0, 1]),
        ("argc two", [OpCode::Call as u8, 10, 0, 2]),
        ("argc zero", [OpCode::Call as u8, 10, 0, 0]),
    ] {
        let mut changed = program.clone();
        changed.code[call_ip..call_ip + 4].copy_from_slice(&bytes);
        cases.push((label, changed));
    }
    // A different identity constant on the retirement operand.
    let mut changed = program.clone();
    changed.code[ldc_ip + 1..ldc_ip + 5].copy_from_slice(&other_id.to_le_bytes());
    cases.push(("changed identity constant", changed));
    // A destination that would overwrite a protected binding, the dispatch
    // copy, or the dispatched result local.
    for (label, slot) in [
        ("destination is a root binding", hidden),
        ("destination is the dispatch copy", dispatch_copy),
        ("destination is the result local", completion.result),
    ] {
        let mut changed = program.clone();
        changed.code[store_ip + 1] = slot;
        cases.push((label, changed));
    }
    // The whole retirement injected twice before the certified one.
    let duplicate = program.code[ldc_ip..store_ip + 2].to_vec();
    cases.push((
        "injected second retirement",
        splice_code(&program, ldc_ip, &duplicate),
    ));

    assert_eq!(program.imports.len(), 16, "no import is added");
    assert_eq!(retirement.destination, completion.destination);
    for (label, hacked) in cases {
        if let Err(error) = validate_program(&hacked, 0) {
            println!("{label}: refused by VMBC validation: {error:?}");
            continue;
        }
        let checked = checked_program(&hacked);
        let first = {
            let hacked_code = decode(&checked);
            hacked_code[issue_calls(&hacked_code)[0]].ip
        };
        let mut vm = bind(checked);
        pause(&mut vm, first, 0);
        let before = snapshot(&mut vm);
        expect_fault(&mut vm, SUFFIX);
        assert_ne!(state(&mut vm), Some("FreshPublished"), "{label}");
        assert_eq!(
            host_owner::finalizer_handoff(&vm.host_context()),
            Some((before.action, before.frame)),
            "{label}"
        );
        let mut host = vm.host_context();
        assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
        assert_eq!(
            heap::pending_finalizer_published_count(&mut host).unwrap(),
            0
        );
        assert_eq!(host_owner::userdata_local_tokens(&host).len(), 1);
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert_eq!(graph.stats().collections, 1, "{label}");
        assert_eq!(graph.stats().live_roots, 2, "{label}");
    }
}

// The retirement entry point is only reachable for a completed fresh round at
// its recorded site. Every other caller is refused before any state or heap
// write.
#[test]
fn fresh_retirement_refuses_out_of_state_calls() {
    let source = fourth_marker_fixture();
    let program = checked_program(&emit(&Scratch::new(), &source));
    let code = decode(&program);
    let completion = fresh_completion(&code, &program);
    let retirement = fresh_retirement(&code, &program, &completion);
    let id = Value::Float(7.0);
    let handoff = second_handoff_call(&code, exact_call(&code, [15, 0, 1]));
    let dispatch = issue_calls(&code)[1];

    let expect_probe = |vm: &mut Vm, expected: &str| {
        let error = host_owner::probe_finalizer_retirement(vm, &id).unwrap_err();
        assert!(
            matches!(&error, VmError::HostError(message) if message == expected),
            "expected {expected:?}, got {error:?}"
        );
        println!("refused: {expected}");
    };

    // A staged handoff has no completion to retire.
    let mut vm = bind(program.clone());
    pause(&mut vm, code[handoff].ip, 0);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[handoff + 1].ip, 0);
    assert_eq!(state(&mut vm), Some("FreshHandedOff"));
    let before = observe_fresh_retirement(&mut vm);
    expect_probe(&mut vm, "retirement requires sealed finalizer completion");
    assert_eq!(state(&mut vm), Some("FreshHandedOff"));
    assert_eq!(observe_fresh_retirement(&mut vm), before);
    assert_eq!(before.live_roots, 2);

    // A staged dispatch is still before the completion.
    let mut vm = bind(program.clone());
    pause(&mut vm, code[handoff].ip, 0);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[handoff + 1].ip, 0);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[dispatch].ip, 0);
    vm.recharge_fuel(1).unwrap();
    let dispatch_post_ip = code[dispatch + 1].ip;
    pause(&mut vm, dispatch_post_ip, 0);
    assert_eq!(state(&mut vm), Some("FreshDispatchIssued"));
    let before = observe_fresh_retirement(&mut vm);
    expect_probe(&mut vm, "retirement requires sealed finalizer completion");
    assert_eq!(state(&mut vm), Some("FreshDispatchIssued"));
    assert_eq!(observe_fresh_retirement(&mut vm), before);
    assert_eq!(before.live_roots, 2);

    // A completed round suspended at the retirement `Call` has the right
    // state but not the post-operand IP.
    let mut vm = bind(program.clone());
    drive_to_completion(&mut vm, &code, &completion);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[retirement.call].ip, 0);
    assert_eq!(state(&mut vm), Some("FreshCompleted"));
    assert_ne!(vm.ip(), code[retirement.store].ip);
    let before = observe_fresh_retirement(&mut vm);
    expect_probe(
        &mut vm,
        "fresh retirement requires the recorded root call site",
    );
    assert_eq!(state(&mut vm), Some("FreshCompleted"));
    assert_eq!(observe_fresh_retirement(&mut vm), before);
    assert_eq!(before.live_roots, 2);

    // A retired round refuses a replay with its own message.
    let mut vm = bind(program.clone());
    drive_to_completion(&mut vm, &code, &completion);
    vm.recharge_fuel(64).unwrap();
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(state(&mut vm), Some("FreshRetired"));
    let before = observe_fresh_retirement(&mut vm);
    expect_probe(&mut vm, "fresh finalizer roots already retired");
    assert_eq!(state(&mut vm), Some("FreshRetired"));
    assert_eq!(observe_fresh_retirement(&mut vm), before);
    assert_eq!(before.live_roots, 0);

    // The root check still gates a nested frame, a same-index replacement
    // generation and a closed typed token. Each is injected at the suspended
    // retirement `Call`, so the state and the IP are already certified.
    for case in ["nested", "replacement", "closed token"] {
        let mut vm = bind(program.clone());
        drive_to_completion(&mut vm, &code, &completion);
        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, code[retirement.call].ip, 0);
        assert_eq!(state(&mut vm), Some("FreshCompleted"));
        let (frame, fresh, closure) = {
            let host = vm.host_context();
            let graph = host.scope_state::<heap::LuaHeap>().unwrap();
            let frame = graph.current_frame().unwrap();
            (
                frame,
                host_owner::userdata_local_tokens(&host)[&7],
                graph
                    .rooted_closure(frame, 1)
                    .unwrap()
                    .expect("the fresh closure root"),
            )
        };
        let expected = match case {
            "nested" => {
                heap::with_heap(&mut vm.host_context(), |graph| graph.enter_roots(1)).unwrap();
                heap::HeapError::Scope("dispatch requires the exact finalizer roots".into())
                    .to_string()
            }
            "replacement" => {
                heap::with_heap(&mut vm.host_context(), |graph| {
                    graph.leave_roots(frame)?;
                    let replacement = graph.enter_roots(2)?;
                    assert_eq!(replacement.parts().0, frame.parts().0);
                    assert_ne!(replacement.parts().1, frame.parts().1);
                    graph.write_userdata_root(replacement, 0, fresh)?;
                    graph.write_closure_root(replacement, 1, closure)?;
                    Ok(())
                })
                .unwrap();
                heap::HeapError::Scope("dispatch requires the exact finalizer roots".into())
                    .to_string()
            }
            "closed token" => {
                let raw = {
                    let host = vm.host_context();
                    host.scope_state::<heap::LuaHeap>()
                        .unwrap()
                        .published_userdata_token(fresh)
                        .unwrap()
                };
                let mut host = vm.host_context();
                assert_eq!(
                    host.close_resource::<heap::LuaUserdataResource>(
                        ResourceHandle::from_raw(raw).unwrap(),
                        vm::ResourceCloseReason::Requested
                    )
                    .unwrap(),
                    vm::resource::CloseProgress::Ready
                );
                "fresh retirement requires the open typed token".to_string()
            }
            _ => unreachable!(),
        };
        let before = observe_fresh_retirement(&mut vm);
        assert_eq!(before.live_roots, 2, "{case}");
        expect_fault(&mut vm, &expected);
        assert_eq!(state(&mut vm), Some("FreshCompleted"), "{case}");
        assert_eq!(
            observe_fresh_retirement(&mut vm),
            before,
            "{case}: refusal changed the owner heap"
        );
        println!("fresh retirement refusal preserved the heap for {case}");
    }
}

// Core's liveness pass clears a local once its last use has passed, so the
// second round's dispatched result is cleared by the scope exit that ends the
// completion marker. The retirement tail accepts exactly that one clear: the
// completion consumer already read the slot by name, and the certified tail is
// a run of null stores followed by the fresh binding constant, so the retired
// result cannot be read again. Every other protected slot — the staged callable
// copy, the dispatch copy it shares, and the root callable binding — is still
// live at the retirement call, and the same result clear placed before the
// consumer read is refused rather than accepted.
#[test]
fn fresh_retirement_tail_refuses_a_clear_of_a_still_live_protected_slot() {
    const SUFFIX: &str = "dispatch requires the sealed finalizer result consumer";
    let source = fourth_marker_fixture();
    let program = checked_program(&emit(&Scratch::new(), &source));
    let code = decode(&program);
    let completion = fresh_completion(&code, &program);
    let retirement = fresh_retirement(&code, &program, &completion);
    let hidden = u8::try_from(program.root_callable_bindings[0].local_slot).unwrap();
    let null = u32::try_from(
        program
            .constants
            .iter()
            .position(|value| *value == Value::Null)
            .unwrap(),
    )
    .unwrap();
    let clear = |slot: u8| {
        let mut bytes = vec![OpCode::Ldc as u8];
        bytes.extend_from_slice(&null.to_le_bytes());
        bytes.push(OpCode::Stloc as u8);
        bytes.push(slot);
        bytes
    };

    // The shipped artifact keeps exactly two protected-adjacent clears: the
    // shared ignored slot that receives the completion result, and the
    // dispatched result the completion already consumed. Pin both so a later
    // relaxation cannot silently widen the allowance.
    let mut cleared = Vec::new();
    let mut at = completion.store + 1;
    while at < retirement.ldc {
        assert_eq!(code[at].op, OpCode::Ldc);
        assert_eq!(program.constants[code[at].addr()], Value::Null);
        assert_eq!(code[at + 1].op, OpCode::Stloc);
        cleared.push(code[at + 1].slot().unwrap());
        at += 2;
    }
    assert_eq!(
        cleared,
        vec![completion.destination, completion.result],
        "the retirement tail clears the completion destination and the \
         already-consumed dispatch result only"
    );
    assert_ne!(completion.staged, completion.result);

    let mut cases: Vec<(&str, Program)> = Vec::new();
    // The same result clear moved before the consumer read: still live.
    cases.push((
        "result clear before the consumer read",
        splice_code(
            &program,
            code[completion.load].ip,
            &clear(completion.result),
        ),
    ));
    // A clear of the staged callable copy in the retirement tail.
    cases.push((
        "staged copy clear in the retirement tail",
        splice_code(
            &program,
            code[completion.store + 1].ip,
            &clear(completion.staged),
        ),
    ));
    // A clear of the root callable binding in the retirement tail.
    cases.push((
        "root binding clear in the retirement tail",
        splice_code(&program, code[completion.store + 1].ip, &clear(hidden)),
    ));
    // A clear between the fresh binding constant and the retirement call.
    cases.push((
        "root binding clear after the fresh binding constant",
        splice_code(&program, code[retirement.call].ip, &clear(hidden)),
    ));

    for (label, hacked) in cases {
        validate_program(&hacked, 0).unwrap_or_else(|error| panic!("{label}: {error:?}"));
        let checked = checked_program(&hacked);
        let first = {
            let hacked_code = decode(&checked);
            hacked_code[issue_calls(&hacked_code)[0]].ip
        };
        let mut vm = bind(checked);
        pause(&mut vm, first, 0);
        let before = snapshot(&mut vm);
        expect_fault(&mut vm, SUFFIX);
        assert_ne!(state(&mut vm), Some("FreshPublished"), "{label}");
        assert_eq!(
            host_owner::finalizer_handoff(&vm.host_context()),
            Some((before.action, before.frame)),
            "{label}: the accepted handoff watermark moved"
        );
        let mut host = vm.host_context();
        assert_eq!(
            heap::pending_finalizer_count(&mut host).unwrap(),
            0,
            "{label}"
        );
        assert_eq!(
            heap::pending_finalizer_published_count(&mut host).unwrap(),
            0,
            "{label}"
        );
        assert_eq!(
            host_owner::userdata_local_tokens(&host).len(),
            1,
            "{label}: one userdata local token"
        );
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert_eq!(graph.stats().collections, 1, "{label}");
        assert_eq!(graph.stats().live_roots, 2, "{label}");
    }
}

// A retired fresh round is still a completed round, so replaying the completion
// after the retirement keeps the completed-round refusal instead of falling
// through to the dispatch-less generic message. The refusal writes nothing.
#[test]
fn fresh_completion_replay_after_retirement_keeps_its_dedicated_refusal() {
    let source = fourth_marker_fixture();
    let program = checked_program(&emit(&Scratch::new(), &source));
    let code = decode(&program);
    let completion = fresh_completion(&code, &program);
    let id = Value::Float(7.0);
    let result = Value::bytes(FRESH_ENVELOPE.to_vec());

    let mut vm = bind(program.clone());
    drive_to_completion(&mut vm, &code, &completion);
    vm.recharge_fuel(64).unwrap();
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(state(&mut vm), Some("FreshRetired"));
    let before = observe_fresh_completion(&mut vm);
    assert_eq!(before.live_roots, 0, "the retirement released the roots");

    let error = host_owner::probe_finalizer_completion(&mut vm, &id, &result).unwrap_err();
    assert!(
        matches!(&error, VmError::HostError(message) if message == "fresh finalizer already completed"),
        "expected the completed-round refusal, got {error:?}"
    );
    assert_eq!(state(&mut vm), Some("FreshRetired"));
    assert_eq!(
        observe_fresh_completion(&mut vm),
        before,
        "the replay changed the owner observation"
    );
}

const FRESH_RECLAIM_IMPORT: usize = 11;

fn fifth_group_fixture() -> PathBuf {
    fixture(true).with_file_name("finalizer-settled-fresh-reclaim.lua")
}

struct FreshReclaimCode {
    clear: usize,
    collect: usize,
}

// The certified reclamation tail after the fresh retirement store:
// `Ldloc keep; Ldc Float(1.0); Call [14,0,2]`, then
// `ArrayNew; Ldloc keep; ArrayPush; Call [11,0,1]`. Both calls store into the
// shared ignored slot the retirement already used.
fn fresh_reclaim_call(
    code: &[super::float_producer::Insn<'_>],
    program: &Program,
) -> FreshReclaimCode {
    let clears: Vec<usize> = code
        .iter()
        .enumerate()
        .filter(|(_, insn)| insn.op == OpCode::Call && insn.args == [14, 0, 2])
        .map(|(index, _)| index)
        .collect();
    assert_eq!(clears.len(), 2, "one edge clear per round");
    let clear = clears[1];
    let collect = code
        .iter()
        .enumerate()
        .find(|(index, insn)| *index > clear && insn.op == OpCode::Call && insn.args == [11, 0, 1])
        .map(|(index, _)| index)
        .expect("the reclaim collection");
    assert_eq!(
        program.imports[FRESH_RECLAIM_IMPORT].name,
        "lua_internal::collect"
    );
    FreshReclaimCode { clear, collect }
}

// The positive witness for the ordinary reclamation: once the fresh owner
// root frame is retired and the second round's back edge is cleared, one
// ordinary collection sweeps the settled object, closes its typed resource,
// releases its slot, and leaves the original settled object untouched.
#[test]
fn fresh_reclaim_closes_the_settled_fresh_resource() {
    let source = fifth_group_fixture();
    let output = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(&source)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    assert_eq!(output.stdout, b"vm halted\nstack: []\n");

    let program = checked_program(&emit(&Scratch::new(), &source));
    assert_eq!(
        program.imports.len(),
        16,
        "both imports are already projected"
    );
    let code = decode(&program);
    let completion = fresh_completion(&code, &program);
    let retirement = fresh_retirement(&code, &program, &completion);
    let reclaim = fresh_reclaim_call(&code, &program);
    assert!(
        retirement.store < reclaim.clear,
        "the reclamation follows the fresh retirement"
    );
    assert_eq!(
        code[reclaim.clear].args,
        [14, 0, 2],
        "the second clear reuses the retained-edge import"
    );
    assert_eq!(
        program.constants[code[reclaim.clear - 1].addr()],
        Value::Float(1.0),
        "the second clear targets slot 1 like the first"
    );
    assert_eq!(
        code[reclaim.collect].args,
        [FRESH_RECLAIM_IMPORT as u8, 0, 1],
        "the ordinary collection takes the packed metatable root"
    );
    assert_eq!(
        code.iter()
            .filter(|insn| insn.op == OpCode::Call && insn.args == [10, 0, 1])
            .count(),
        2,
        "one retirement per round"
    );
    assert_eq!(
        code.iter()
            .filter(|insn| insn.op == OpCode::Call && insn.args == [11, 0, 1])
            .count(),
        2,
        "the first-round reclaim and the fresh reclamation only"
    );
    assert_eq!(
        code.iter()
            .filter(|insn| insn.op == OpCode::CallValue)
            .count(),
        2,
        "one dispatch per round"
    );

    let mut vm = bind(program.clone());
    pause(&mut vm, code[issue_calls(&code)[0]].ip, 0);
    let first = snapshot(&mut vm);
    let original = first.action.userdata;
    let (original_raw, original_frame) = {
        let host = vm.host_context();
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        (
            graph.published_userdata_token(original).unwrap(),
            first.frame,
        )
    };
    pause(&mut vm, code[reclaim.clear - 1].ip, 0);
    assert_eq!(state(&mut vm), Some("FreshRetired"));
    let (fresh, fresh_raw, metatable, owner_frame) = {
        let host = vm.host_context();
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        let fresh = host_owner::userdata_local_tokens(&host)[&7];
        let metatable = graph.userdata_metatable(fresh).unwrap().unwrap();
        let (_, _, _, owner_frame) =
            host_owner::finalizer_fresh_retirement(&host).expect("the fresh retirement identity");
        assert_eq!(
            graph.number_userdata(metatable, 1.0).unwrap(),
            Some(fresh),
            "the second child's back edge is still installed here"
        );
        assert_eq!(graph.stats().collections, 3);
        assert_eq!((graph.stats().root_slots, graph.stats().live_roots), (0, 0));
        assert!(graph.current_frame().is_none());
        let raw = graph.published_userdata_token(fresh).unwrap();
        assert!(!heap::typed_userdata_closed(&host, raw).unwrap());
        (fresh, raw, metatable, owner_frame)
    };
    {
        let host = vm.host_context();
        assert!(heap::typed_userdata_closed(&host, original_raw).unwrap());
        assert!(matches!(
            host.scope_state::<heap::LuaHeap>()
                .unwrap()
                .rooted_userdata(original_frame, 0),
            Err(heap::HeapError::StaleFrame)
        ));
    }

    vm.recharge_fuel(256).unwrap();
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(state(&mut vm), Some("FreshReclaimed"));
    assert_eq!(vm.call_depth(), 0);
    assert!(vm.stack().is_empty());

    let mut host = vm.host_context();
    assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
    assert_eq!(
        heap::pending_finalizer_published_count(&mut host).unwrap(),
        0,
        "no second __gc selection is left behind"
    );
    assert_eq!(
        host_owner::userdata_local_tokens(&host).get(&7),
        Some(&fresh),
        "the identity token survives the release; it never retained liveness"
    );
    let graph = host.scope_state::<heap::LuaHeap>().unwrap();
    assert_eq!(graph.stats().collections, 4, "one ordinary collection ran");
    assert_eq!((graph.stats().root_slots, graph.stats().live_roots), (0, 0));
    assert_eq!(graph.current_frame(), None);
    assert!(matches!(
        graph.rooted_userdata(owner_frame, 0),
        Err(heap::HeapError::StaleFrame)
    ));
    assert!(matches!(
        graph.rooted_closure(owner_frame, 1),
        Err(heap::HeapError::StaleFrame)
    ));
    assert!(!graph.userdata_alive(fresh), "the fresh slot was released");
    assert_eq!(
        graph.slot_generation(fresh.slot()),
        Some(fresh.generation() + 1),
        "the released slot advanced its generation"
    );
    assert!(
        heap::typed_userdata_closed(&host, fresh_raw).unwrap(),
        "the collector closed the fresh resource"
    );
    assert!(
        host.borrow_resource_with_key::<heap::LuaUserdataResource>(
            ResourceHandle::from_raw(fresh_raw).unwrap(),
            &heap::LuaUserdataResource::key(),
        )
        .is_err(),
        "the closed fresh resource is no longer borrowable"
    );
    // The second child's back edge stays gone. The ordinary collection never
    // selects new finalizer candidates, so the settled object cannot run a
    // second `__gc` and reinstall the edge; the slot is simply released.
    assert_eq!(
        graph.number_userdata(metatable, 1.0).unwrap(),
        None,
        "the fresh back edge is cleared and never reinstalled"
    );
    assert_eq!(
        graph.finalizer_flags(fresh).unwrap_err(),
        heap::HeapError::StaleHandle
    );
    assert!(!graph.userdata_alive(original));
    assert!(heap::typed_userdata_closed(&host, original_raw).unwrap());
    let (local, publication, action, frame) =
        host_owner::finalizer_fresh_reclamation(&host).expect("the reclamation identity");
    assert_eq!(local, 7);
    assert_eq!(publication.userdata(), fresh);
    assert_eq!(publication.raw(), fresh_raw);
    assert_eq!(action.userdata, fresh, "the fresh action, not the original");
    assert_eq!(action.roots_written, 2);
    assert_eq!(
        frame, owner_frame,
        "the retired frame stays the same identity"
    );
}

/// The gate that must refuse a malformed artifact. Every mutation below pins
/// this, so a future change cannot move a case to a different layer without
/// the test noticing.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RefusalLayer {
    /// VMBC validation rejects the artifact before any host code sees it.
    VmbcValidation,
    /// The artifact is valid VMBC; host certification refuses the suffix.
    HostCertification,
}

// Everything the reclamation tail certifies is refused before the first
// dispatch can publish: no queue, root or token change is possible.
#[test]
fn fresh_reclamation_certification_refuses_altered_tail() {
    const SUFFIX: &str = "dispatch requires the sealed finalizer result consumer";
    let source = fifth_group_fixture();
    let program = checked_program(&emit(&Scratch::new(), &source));
    let code = decode(&program);
    let reclaim = fresh_reclaim_call(&code, &program);
    let hidden = u8::try_from(program.root_callable_bindings[0].local_slot).unwrap();
    let clear_ip = code[reclaim.clear].ip;
    let collect_ip = code[reclaim.collect].ip;
    let keep_load_ip = code[reclaim.clear - 2].ip;
    let array_ip = code[reclaim.collect - 3].ip;
    let collect_store_ip = code[reclaim.collect + 1].ip;
    assert_eq!(code[reclaim.clear - 2].op, OpCode::Ldloc);
    assert_eq!(code[reclaim.collect - 3].op, OpCode::Call);

    let mut cases: Vec<(&str, RefusalLayer, Program)> = Vec::new();
    cases.push((
        "missing collection",
        RefusalLayer::HostCertification,
        remove_code(&program, collect_ip, 4),
    ));
    cases.push((
        "shifted reclamation",
        RefusalLayer::HostCertification,
        splice_code(&program, keep_load_ip, &[OpCode::Nop as u8]),
    ));
    for (label, layer, at, bytes) in [
        (
            "clear import changed",
            RefusalLayer::HostCertification,
            clear_ip,
            [OpCode::Call as u8, 13, 0, 3],
        ),
        (
            "clear argc one",
            RefusalLayer::VmbcValidation,
            clear_ip,
            [OpCode::Call as u8, 14, 0, 1],
        ),
        (
            "collect import changed",
            RefusalLayer::HostCertification,
            collect_ip,
            [OpCode::Call as u8, 12, 0, 1],
        ),
        (
            "collect argc two",
            RefusalLayer::VmbcValidation,
            collect_ip,
            [OpCode::Call as u8, 11, 0, 2],
        ),
        (
            "collect argc zero",
            RefusalLayer::VmbcValidation,
            collect_ip,
            [OpCode::Call as u8, 11, 0, 0],
        ),
    ] {
        let mut changed = program.clone();
        changed.code[at..at + 4].copy_from_slice(&bytes);
        cases.push((label, layer, changed));
    }
    // A destination that would overwrite the issued callable binding.
    for (label, at) in [
        (
            "clear stores into a root binding",
            code[reclaim.clear + 1].ip + 1,
        ),
        ("collect stores into a root binding", collect_store_ip + 1),
    ] {
        let mut changed = program.clone();
        changed.code[at] = hidden;
        cases.push((label, RefusalLayer::HostCertification, changed));
    }
    // The whole clear-and-collect injected twice before the certified one.
    let duplicate = program.code[keep_load_ip..collect_store_ip + 2].to_vec();
    cases.push((
        "injected second collection",
        RefusalLayer::HostCertification,
        splice_code(&program, keep_load_ip, &duplicate),
    ));
    // Swapping the array constructor for the push builtin is caught by the
    // argument-count rule, so this case pins the VMBC layer and proves nothing
    // about the packing shape.
    let mut changed = program.clone();
    let other_builtin = u32::from(vm::BuiltinFunction::ArrayPush.call_index()).to_le_bytes();
    changed.code[array_ip + 1..array_ip + 4].copy_from_slice(&other_builtin[..3]);
    cases.push((
        "array constructor swapped for the push builtin",
        RefusalLayer::VmbcValidation,
        changed,
    ));
    // The same packing error with valid VMBC: the root load names another
    // local instead of the retained metatable. Nothing but host certification
    // can refuse this shape.
    let packing_load = code[reclaim.collect - 2].slot().expect("the packing Ldloc");
    let mut changed = program.clone();
    changed.code[code[reclaim.collect - 2].ip + 1] = packing_load + 1;
    cases.push((
        "collection packs a different local",
        RefusalLayer::HostCertification,
        changed,
    ));

    assert_eq!(program.imports.len(), 16, "no import is added");
    assert!(collect_store_ip > collect_ip);
    for (label, layer, hacked) in cases {
        let validated = validate_program(&hacked, 0);
        match layer {
            RefusalLayer::VmbcValidation => {
                assert!(
                    validated.is_err(),
                    "{label}: expected VMBC validation to refuse this artifact"
                );
                println!(
                    "{label}: refused by VMBC validation: {:?}",
                    validated.unwrap_err()
                );
                continue;
            }
            RefusalLayer::HostCertification => {
                validated.unwrap_or_else(|error| {
                    panic!(
                        "{label}: expected valid VMBC so host certification refuses, got {error:?}"
                    )
                });
            }
        }
        let checked = checked_program(&hacked);
        let first = {
            let hacked_code = decode(&checked);
            hacked_code[issue_calls(&hacked_code)[0]].ip
        };
        let mut vm = bind(checked);
        pause(&mut vm, first, 0);
        let before = snapshot(&mut vm);
        expect_fault(&mut vm, SUFFIX);
        println!("{label}: refused at certification");
        assert_ne!(state(&mut vm), Some("FreshPublished"), "{label}");
        assert_eq!(
            host_owner::finalizer_handoff(&vm.host_context()),
            Some((before.action, before.frame)),
            "{label}: the accepted handoff watermark moved"
        );
        let mut host = vm.host_context();
        assert_eq!(
            heap::pending_finalizer_count(&mut host).unwrap(),
            0,
            "{label}"
        );
        assert_eq!(
            heap::pending_finalizer_published_count(&mut host).unwrap(),
            0,
            "{label}"
        );
        assert_eq!(
            host_owner::userdata_local_tokens(&host).len(),
            1,
            "{label}: one userdata local token"
        );
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert_eq!(graph.stats().collections, 1, "{label}");
        assert_eq!(graph.stats().live_roots, 2, "{label}");
    }
}

#[derive(Debug, PartialEq, Eq)]
struct FreshReclaimObservation {
    queue: (usize, usize),
    collections: u32,
    root_slots: u32,
    live_roots: u32,
    frame: Option<heap::RootFrameId>,
    locals: std::collections::HashMap<u32, heap::UserdataRef>,
    resources: usize,
    scan: heap::ScanMeter,
    tail: bool,
    mark: bool,
}

fn observe_fresh_reclaim(vm: &mut Vm) -> FreshReclaimObservation {
    let mut host = vm.host_context();
    let resources = host.resource_count();
    let queue = (
        heap::pending_finalizer_count(&mut host).unwrap(),
        heap::pending_finalizer_published_count(&mut host).unwrap(),
    );
    let tail = heap::saved_tail_state(&mut host).unwrap().is_some();
    let mark = heap::saved_mark_query(&host).is_some();
    let locals = host_owner::userdata_local_tokens(&host).clone();
    let graph = host.scope_state::<heap::LuaHeap>().unwrap();
    let stats = graph.stats();
    FreshReclaimObservation {
        queue,
        collections: stats.collections,
        root_slots: stats.root_slots,
        live_roots: stats.live_roots,
        frame: graph.current_frame(),
        locals,
        resources,
        scan: graph.scan_meter(),
        tail,
        mark,
    }
}

fn reclamation_roots() -> Value {
    Value::array(Vec::new())
}

// The reclamation entry point is only reachable for a retired fresh round at
// its recorded site. Every other caller is refused before any state or heap
// write.
#[test]
fn fresh_reclamation_refuses_out_of_state_calls() {
    let source = fifth_group_fixture();
    let program = checked_program(&emit(&Scratch::new(), &source));
    let code = decode(&program);
    let completion = fresh_completion(&code, &program);
    let retirement = fresh_retirement(&code, &program, &completion);
    let reclaim = fresh_reclaim_call(&code, &program);
    let roots = reclamation_roots();

    let expect_probe = |vm: &mut Vm, expected: &str| {
        let error = host_owner::probe_fresh_reclamation(vm, &roots).unwrap_err();
        assert!(
            matches!(&error, VmError::HostError(message) if message == expected),
            "expected {expected:?}, got {error:?}"
        );
        println!("refused: {expected}");
    };

    // A completed round has not retired yet.
    let mut vm = bind(program.clone());
    drive_to_completion(&mut vm, &code, &completion);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[retirement.ldc].ip, 0);
    assert_eq!(state(&mut vm), Some("FreshCompleted"));
    let before = observe_fresh_reclaim(&mut vm);
    assert_eq!(before.live_roots, 2);
    expect_probe(&mut vm, "fresh reclamation requires retired fresh roots");
    assert_eq!(state(&mut vm), Some("FreshCompleted"));
    assert_eq!(observe_fresh_reclaim(&mut vm), before);

    // A retired round suspended at the retirement store has the right state
    // but not the collection's post-operand IP.
    let mut vm = bind(program.clone());
    drive_to_completion(&mut vm, &code, &completion);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, code[retirement.store].ip, 0);
    assert_eq!(state(&mut vm), Some("FreshRetired"));
    assert_ne!(vm.ip(), code[reclaim.collect].ip + 4);
    let before = observe_fresh_reclaim(&mut vm);
    assert_eq!((before.collections, before.live_roots), (3, 0));
    expect_probe(
        &mut vm,
        "fresh reclamation requires the recorded root call site",
    );
    assert_eq!(state(&mut vm), Some("FreshRetired"));
    assert_eq!(observe_fresh_reclaim(&mut vm), before);

    // A retired round refuses a replay with its own message.
    let mut vm = bind(program.clone());
    drive_to_completion(&mut vm, &code, &completion);
    vm.recharge_fuel(1024).unwrap();
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(state(&mut vm), Some("FreshReclaimed"));
    let before = observe_fresh_reclaim(&mut vm);
    assert_eq!(before.collections, 4);
    expect_probe(&mut vm, "fresh finalizer already reclaimed");
    assert_eq!(state(&mut vm), Some("FreshReclaimed"));
    assert_eq!(observe_fresh_reclaim(&mut vm), before);

    // The retirement artifact keeps no reclamation site, so the same entry
    // point refuses it before any collection can run.
    let retire_program = checked_program(&emit(&Scratch::new(), &fourth_marker_fixture()));
    let mut vm = bind(retire_program);
    vm.recharge_fuel(1024).unwrap();
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(state(&mut vm), Some("FreshRetired"));
    let before = observe_fresh_reclaim(&mut vm);
    assert_eq!((before.collections, before.live_roots), (3, 0));
    expect_probe(
        &mut vm,
        "fresh reclamation requires the certified reclaim site",
    );
    assert_eq!(state(&mut vm), Some("FreshRetired"));
    assert_eq!(observe_fresh_reclaim(&mut vm), before);

    // A collection that cannot close the fresh resource refuses after it ran:
    // the object is still reachable through another edge of the retained
    // metatable, so the ordinary mark keeps it alive.
    let mut vm = bind(program.clone());
    pause(&mut vm, code[reclaim.collect - 3].ip, 0);
    assert_eq!(state(&mut vm), Some("FreshRetired"));
    let (fresh, metatable) = {
        let host = vm.host_context();
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        let fresh = host_owner::userdata_local_tokens(&host)[&7];
        (fresh, graph.userdata_metatable(fresh).unwrap().unwrap())
    };
    heap::with_heap(&mut vm.host_context(), |graph| {
        graph.set_number_userdata(metatable, 2.0, fresh)
    })
    .unwrap();
    let before = observe_fresh_reclaim(&mut vm);
    assert_eq!(before.collections, 3);
    vm.recharge_fuel(256).unwrap();
    let error = vm.run().unwrap_err();
    assert!(
        matches!(&error, VmError::HostError(message)
            if message == "fresh reclamation requires the closed fresh resource"),
        "expected the closed-resource refusal, got {error:?}"
    );
    assert_eq!(
        state(&mut vm),
        Some("FreshRetired"),
        "the state write is last"
    );
    let after = observe_fresh_reclaim(&mut vm);
    assert_eq!(after.collections, 4, "the ordinary collection really ran");
    assert_eq!(after.frame, None);
    let host = vm.host_context();
    let graph = host.scope_state::<heap::LuaHeap>().unwrap();
    assert!(graph.userdata_alive(fresh));
    assert!(
        !heap::typed_userdata_closed(&host, graph.published_userdata_token(fresh).unwrap())
            .unwrap()
    );
}

// The retained metatable is live up to the packing `Ldloc keep` that feeds the
// second collection's root array, so no accepted store may name that local
// anywhere in between. Before the alias rule reached that load, three shapes
// certified and then ran: the second edge clear's own result store — the
// instruction immediately after the old bound — the second handoff's result
// store, and the whole shared completion/retirement destination retargeted at
// the metatable. Each one overwrites the retained metatable and faults at the
// second edge clear after the fresh finalizer has already completed and its
// root frame has already been retired, with the fresh token still open. All
// three are now refused at the first dispatch, before any queue, root or token
// change.
//
// The bound stops at the packing load rather than at `Ret`: the shipped
// artifact clears `keep` itself after the collection, and that exit clear stays
// accepted. So the accepted control below and the mutants bracket the region
// from both sides.
#[test]
fn fresh_reclamation_refuses_a_tail_store_that_aliases_the_retained_metatable() {
    const SUFFIX: &str = "dispatch requires the sealed finalizer result consumer";
    let source = fifth_group_fixture();
    let program = checked_program(&emit(&Scratch::new(), &source));
    let code = decode(&program);
    let completion = fresh_completion(&code, &program);
    let retirement = fresh_retirement(&code, &program, &completion);
    let reclaim = fresh_reclaim_call(&code, &program);
    let keep = code[reclaim.collect - 2]
        .slot()
        .expect("the packing Ldloc keep");
    let packing_ip = code[reclaim.collect - 2].ip;
    let hidden = u8::try_from(program.root_callable_bindings[0].local_slot).unwrap();
    let clears: Vec<usize> = code
        .iter()
        .enumerate()
        .filter(|(_, insn)| insn.op == OpCode::Call && insn.args == [14, 0, 2])
        .map(|(index, _)| index)
        .collect();
    assert_eq!(clears.len(), 2, "one edge clear per round");
    assert_eq!(code[clears[1]].ip, code[reclaim.clear].ip);
    let first_clear_store = clears[0] + 1;
    let handoff_store = second_handoff_call(&code, exact_call(&code, [15, 0, 1])) + 1;
    for at in [first_clear_store, handoff_store] {
        assert_eq!(code[at].op, OpCode::Stloc, "a result destination");
    }
    assert_eq!(
        code[reclaim.clear - 2].slot(),
        Some(keep),
        "the second edge clear loads the same retained metatable"
    );
    assert_ne!(keep, hidden, "the metatable local is not a root binding");
    assert_ne!(
        keep, completion.destination,
        "the shared ignored destination of the shipped artifact"
    );
    assert_ne!(keep, completion.result);

    // The accepted artifact passes the first dispatch and reaches the
    // reclamation tail with this pre-state: the second round is retired, both
    // root frames are gone, and exactly three collections have run. None of the
    // mutants below may get here.
    let mut accepted = bind(program.clone());
    pause(&mut accepted, code[issue_calls(&code)[0]].ip, 0);
    accepted.recharge_fuel(128).unwrap();
    pause(&mut accepted, packing_ip, 0);
    assert_eq!(state(&mut accepted), Some("FreshRetired"));
    {
        let mut host = accepted.host_context();
        assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
        assert_eq!(
            heap::pending_finalizer_published_count(&mut host).unwrap(),
            0
        );
        assert!(
            host_owner::userdata_local_tokens(&host).contains_key(&7),
            "the fresh local token is still open"
        );
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert_eq!(
            (graph.stats().collections, graph.stats().live_roots),
            (3, 0),
            "the reclamation tail runs after the third collection with no roots"
        );
    }

    // The first edge clear's own result store sits exactly at the old bound.
    let mut clear_result = program.clone();
    clear_result.code[code[first_clear_store].ip + 1] = keep;
    // The second handoff's result store, deeper in the same certified region.
    let mut handoff_result = program.clone();
    handoff_result.code[code[handoff_store].ip + 1] = keep;
    // Every store of the shared completion/retirement destination — including
    // the retirement store and the null clear between it and the second edge
    // clear — moves to the metatable local, so the certified shape still parses
    // and only the alias rule can refuse it.
    let mut shared_destination = program.clone();
    for insn in code.iter().skip(completion.store) {
        if insn.op == OpCode::Stloc && insn.slot() == Some(completion.destination) {
            shared_destination.code[insn.ip + 1] = keep;
        }
    }
    assert_eq!(code[retirement.store].slot(), Some(completion.destination));

    for (label, hacked) in [
        ("edge clear result store aliases keep", clear_result),
        ("second handoff result store aliases keep", handoff_result),
        (
            "completion and retirement destination alias keep",
            shared_destination,
        ),
    ] {
        assert!(
            validate_program(&hacked, 0).is_ok(),
            "{label}: expected valid VMBC so only host certification can refuse it"
        );
        let checked = checked_program(&hacked);
        let first = {
            let hacked_code = decode(&checked);
            hacked_code[issue_calls(&hacked_code)[0]].ip
        };
        let mut vm = bind(checked);
        pause(&mut vm, first, 0);
        let before = snapshot(&mut vm);
        expect_fault(&mut vm, SUFFIX);
        println!("{label}: refused at the first dispatch");
        assert_ne!(state(&mut vm), Some("FreshPublished"), "{label}");
        assert_eq!(
            host_owner::finalizer_handoff(&vm.host_context()),
            Some((before.action, before.frame)),
            "{label}: the accepted handoff watermark moved"
        );
        let mut host = vm.host_context();
        assert_eq!(
            heap::pending_finalizer_count(&mut host).unwrap(),
            0,
            "{label}"
        );
        assert_eq!(
            heap::pending_finalizer_published_count(&mut host).unwrap(),
            0,
            "{label}"
        );
        assert_eq!(
            host_owner::userdata_local_tokens(&host).len(),
            1,
            "{label}: one userdata local token"
        );
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert_eq!(
            (graph.stats().collections, graph.stats().live_roots),
            (1, 2),
            "{label}"
        );
    }
}
