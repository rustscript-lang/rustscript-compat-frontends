use super::float_producer::decode;
use super::*;
use crate::{heap, host_owner};
use std::sync::Arc;
use vm::resource::ResourceErrorCode;
use vm::{BuiltinFunction, JitConfig, OpCode, ResourceHandle, VmYieldReason};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-userdata/finalizer-table-shared-metatable.lua")
}

#[test]
fn cli_halts_without_invoking_shared_gc() {
    let output = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(fixture())
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stderr, b"");
    assert_eq!(output.stdout, b"vm halted\nstack: []\n");
}

#[test]
fn shared_table_vmbc_preserves_handoff_imports() {
    let program = emit(&Scratch::new(), &fixture());
    let handoff = emit(
        &Scratch::new(),
        &super::userdata_finalizer_handoff::fixture(),
    );
    assert_eq!(handoff.imports.len(), 8);
    assert_eq!(program.imports.len(), 9);
    assert_eq!(&program.imports[..8], handoff.imports.as_slice());
    assert_eq!(
        &program.host_import_schemas()[..8],
        handoff.host_import_schemas()
    );
    let import = &program.imports[8];
    assert_eq!(
        (import.name.as_str(), import.arity, import.return_type),
        ("lua_internal::set_metatable", 2, ValueType::Unknown)
    );
    let schema = program.host_import_schemas()[8].as_ref().unwrap();
    assert_eq!(schema.name, import.name);
    assert_eq!(schema.return_type, HostTypeSchema::Unknown);
    assert_eq!(schema.fingerprint.as_u64(), 0x4d4e_d1ac_8a4d_eade);
    assert_eq!(
        schema
            .params
            .iter()
            .map(|p| (p.name.as_str(), &p.schema, p.passing))
            .collect::<Vec<_>>(),
        [
            ("owner", &HostTypeSchema::Unknown, HostParamPassing::Value),
            (
                "metatable",
                &HostTypeSchema::Unknown,
                HostParamPassing::Value
            ),
        ]
    );
    let [child] = program.script_functions.as_slice() else {
        panic!("one sealed child")
    };
    let code = decode(&program);
    let (root, child_code) =
        code.split_at(code.partition_point(|i| i.ip < child.entry_ip as usize));
    let old_code = decode(&handoff);
    let old_child_code = &old_code
        [old_code.partition_point(|i| i.ip < handoff.script_functions[0].entry_ip as usize)..];
    assert_eq!(child_code.len(), old_child_code.len());
    for (actual, before) in child_code.iter().zip(old_child_code) {
        assert_eq!(actual.op, before.op);
        if actual.op == OpCode::Ldc {
            assert_eq!(
                program.constants[actual.addr()],
                handoff.constants[before.addr()]
            );
        } else {
            assert_eq!(actual.args, before.args);
        }
    }
    let [lo, hi] = BuiltinFunction::Assert.call_index().to_le_bytes();
    assert_eq!(
        root.iter()
            .filter(|i| i.op == OpCode::Call)
            .map(|i| i.args)
            .collect::<Vec<_>>(),
        [
            &[0, 0, 1][..],
            &[1, 0, 0],
            &[5, 0, 3],
            &[1, 0, 0],
            &[8, 0, 2],
            &[6, 0, 1],
            &[lo, hi, 1],
            &[7, 0, 1],
        ]
    );
    assert!(
        !code
            .iter()
            .any(|i| matches!(i.op, OpCode::CallValue | OpCode::CallScript))
    );
}

#[test]
fn shared_table_seal_refuses_adjacent_source() {
    let source = fs::read_to_string(fixture()).unwrap();
    let scratch = Scratch::new();
    let path = scratch.0.join("refused.lua");
    for (from, to) in [
        ("    setmetatable(t, mt)\n", ""),
        (
            "    local t = {}\n    setmetatable",
            "    local t = { __gc = check }\n    setmetatable",
        ),
        ("setmetatable(t, mt)", "setmetatable(t, t)"),
        ("setmetatable(t, mt)", "setmetatable(u, mt)"),
        ("setmetatable(t, mt)", "setmetatable(mt, t)"),
        ("setmetatable(t, mt)", "local escaped = setmetatable(t, mt)"),
        (
            "    local t = {}\n    setmetatable",
            "    local setmetatable = {}\n    setmetatable",
        ),
        (
            "    setmetatable(t, mt)\nend",
            "    setmetatable(t, mt)\n    t.__gc = check\nend",
        ),
        ("do end\nreturn", "return"),
        ("do end\nreturn", "do end\ndo do end end\nreturn"),
        (
            "do end\nreturn",
            "do end\ncollectgarbage(\"collect\")\nreturn",
        ),
    ] {
        let changed = source.replacen(from, to, 1);
        assert_ne!(changed, source);
        fs::write(&path, changed).unwrap();
        let error = compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
            .err()
            .unwrap_or_else(|| panic!("admitted mutation {from:?} -> {to:?}"));
        assert!(
            error.to_string().contains("Plan refusal"),
            "{from:?} -> {to:?}: {error}"
        );
    }
}

#[test]
fn production_excludes_shared_metatable_table_from_first_selection() {
    let program = emit(&Scratch::new(), &fixture());
    let code = decode(&program);
    let call_ip = |index, arity| {
        let calls: Vec<_> = code
            .iter()
            .filter(|i| i.op == OpCode::Call && i.args == [index, 0, arity])
            .collect();
        let [call] = calls.as_slice() else {
            panic!("expected one call to import {index}")
        };
        call.ip
    };
    let (attach, collect, handoff) = (call_ip(8, 2), call_ip(6, 1), call_ip(7, 1));
    let attach_index = code.iter().position(|i| i.ip == attach).unwrap();
    let [owner, metatable] = &code[attach_index - 2..attach_index] else {
        unreachable!()
    };
    assert_eq!([owner.op, metatable.op], [OpCode::Ldloc, OpCode::Ldloc]);
    let (owner_slot, mt_slot) = (
        usize::from(owner.slot().unwrap()),
        usize::from(metatable.slot().unwrap()),
    );
    let hidden = program.root_callable_bindings[0].local_slot as usize;
    let mut vm = Vm::new_with_jit_config(
        program,
        JitConfig {
            enabled: false,
            ..JitConfig::default()
        },
    );
    let mut registry = HostFunctionRegistry::empty();
    host_owner::register(&mut registry).unwrap();
    registry.bind_vm_cached(&mut vm).unwrap();
    vm.set_fuel_check_interval(1).unwrap();
    vm.set_fuel(0);
    pause_at(&mut vm, attach);
    let (plain, mt, userdata, closure, issued, plain_token, userdata_token) = {
        let [Value::Array(staged_owner), Value::Array(staged_metatable)] = vm.stack() else {
            panic!("staged setmetatable operands")
        };
        let (Value::Array(owner), Value::Array(metatable)) =
            (&vm.locals()[owner_slot], &vm.locals()[mt_slot])
        else {
            panic!("setmetatable locals")
        };
        assert!(Arc::ptr_eq(owner, staged_owner));
        assert!(Arc::ptr_eq(metatable, staged_metatable));
        let (owner, metatable) = (Arc::downgrade(owner), Arc::downgrade(metatable));
        let Value::Callable(issued) = &vm.locals()[hidden] else {
            panic!("VM-issued callable")
        };
        let issued = Arc::downgrade(issued);
        // Upgrade only for classification under the host borrow. No carrier
        // is retained across an instruction boundary.
        let host = vm.host_context();
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        let (heap::GuestClass::Table(plain), heap::GuestClass::Table(mt)) = (
            graph.guest_class(&Value::Array(owner.upgrade().unwrap())),
            graph.guest_class(&Value::Array(metatable.upgrade().unwrap())),
        ) else {
            panic!("two live tables")
        };
        assert_ne!(plain, mt);
        assert_eq!(graph.metatable(plain).unwrap(), None);
        let userdata = host_owner::userdata_local_tokens(&host)[&0];
        assert_eq!(graph.userdata_metatable(userdata).unwrap(), Some(mt));
        let closure = graph.named_closure_edge(mt, "__gc").unwrap();
        assert!(issued.ptr_eq(&Arc::downgrade(&graph.closure_callable(closure).unwrap())));
        (
            plain,
            mt,
            userdata,
            closure,
            issued,
            graph.published_token(plain).unwrap(),
            graph.published_userdata_token(userdata).unwrap(),
        )
    };
    let plain_handle = ResourceHandle::from_raw(plain_token).unwrap();
    pause_at(&mut vm, collect);
    assert_eq!(vm.stack(), &[Value::Float(0.0)]);
    {
        let host = vm.host_context();
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert_eq!(graph.metatable(plain).unwrap(), Some(mt));
        assert_eq!(graph.userdata_metatable(userdata).unwrap(), Some(mt));
        assert_eq!(graph.named_closure_edge(mt, "__gc").unwrap(), closure);
        assert!(issued.ptr_eq(&Arc::downgrade(&graph.closure_callable(closure).unwrap())));
        assert_eq!(graph.published_token(plain).unwrap(), plain_token);
        let borrowed = host
            .borrow_resource_with_key::<heap::LuaTableResource>(
                plain_handle,
                &heap::LuaTableResource::key(),
            )
            .unwrap();
        assert_eq!(borrowed.get().table(), plain);
    }
    pause_at(&mut vm, handoff);
    assert_eq!(vm.stack(), &[Value::Float(0.0)]);
    {
        let mut host = vm.host_context();
        let tail = heap::saved_tail_state(&mut host).unwrap().unwrap();
        assert_eq!(
            (tail.phase, tail.cursor, tail.live_roots, tail.dead_len),
            (heap::SavedTailPhase::Release, 0, 0, 1)
        );
        assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 1);
        assert_eq!(
            heap::pending_finalizer_published_count(&mut host).unwrap(),
            1
        );
        assert!(host_owner::finalizer_handoff(&host).is_none());
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert_eq!(graph.stats().collections, 0);
        assert!(graph.current_frame().is_none());
        assert!(graph.slot_is_live(plain.slot()));
        assert_eq!(
            graph.slot_generation(plain.slot()),
            Some(plain.generation())
        );
        assert_eq!(
            graph.published_token(plain),
            Err(heap::HeapError::StaleHandle)
        );
        assert_eq!(
            graph.pending_finalizer_records(),
            [(userdata_token, userdata.slot(), userdata.generation())]
        );
        assert_eq!(
            graph.pending_live_trace(),
            [(userdata.slot(), userdata.generation())]
        );
        assert!(graph.slot_pending_finalizer(userdata).unwrap());
        assert!(!graph.slot_finalizer_settled(userdata).unwrap());
        assert_eq!(graph.userdata_metatable(userdata).unwrap(), Some(mt));
        assert_eq!(graph.named_closure_edge(mt, "__gc").unwrap(), closure);
        assert_eq!(
            heap::borrow_published_userdata(&host, userdata).unwrap(),
            userdata
        );
        let Err(error) = host.borrow_resource_with_key::<heap::LuaTableResource>(
            plain_handle,
            &heap::LuaTableResource::key(),
        ) else {
            panic!("plain table token still open")
        };
        assert!(
            matches!(error.kind(), vm::HostContextErrorKind::Resource(resource) if resource.code() == ResourceErrorCode::ResourceAlreadyClosed),
            "{error:?}"
        );
    }
    let mut halted = false;
    for _ in 0..32 {
        vm.recharge_fuel(1).unwrap();
        let status = vm.run().unwrap();
        assert_eq!(vm.call_depth(), 0);
        if status == VmStatus::Halted {
            halted = true;
            break;
        }
        assert_eq!(status, VmStatus::Yielded);
        assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
    }
    assert!(halted);
    assert!(vm.stack().is_empty());
    let mut host = vm.host_context();
    assert!(heap::saved_tail_state(&mut host).unwrap().is_none());
    assert!(heap::saved_mark_query(&host).is_none());
    assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
    assert_eq!(
        heap::pending_finalizer_published_count(&mut host).unwrap(),
        0
    );
    let graph = host.scope_state::<heap::LuaHeap>().unwrap();
    assert_eq!(
        graph.slot_generation(plain.slot()),
        Some(plain.generation() + 1)
    );
    assert_eq!(graph.metatable(plain), Err(heap::HeapError::StaleHandle));
    assert_eq!(graph.stats().collections, 1);
    assert_eq!(
        (
            graph.stats().root_slots,
            graph.stats().live_roots,
            graph.stats().live_nodes
        ),
        (2, 2, 3)
    );
    let meter = graph.scan_meter();
    assert_eq!(
        (
            meter.pending_finalizer_scan_slots,
            meter.pending_finalizers_selected,
            meter.token_closes
        ),
        (1, 1, 1)
    );
    assert_eq!(graph.userdata_metatable(userdata).unwrap(), Some(mt));
    assert_eq!(graph.named_closure_edge(mt, "__gc").unwrap(), closure);
    assert!(issued.ptr_eq(&Arc::downgrade(&graph.closure_callable(closure).unwrap())));
    assert!(!graph.slot_pending_finalizer(userdata).unwrap());
    assert!(graph.slot_finalizer_settled(userdata).unwrap());
    assert_eq!(
        graph.published_userdata_token(userdata).unwrap(),
        userdata_token
    );
    assert_eq!(
        heap::borrow_published_userdata(&host, userdata).unwrap(),
        userdata
    );
    assert_eq!(host.resource_count(), 2);
    assert_eq!(host_owner::userdata_local_tokens(&host).len(), 1);
    let frame = graph.current_frame().unwrap();
    assert_eq!(
        heap::rooted_userdata(&mut host, frame, 0).unwrap(),
        Some(userdata)
    );
    assert_eq!(
        heap::rooted_closure(&mut host, frame, 1).unwrap(),
        Some(closure)
    );
    assert_eq!(
        host_owner::finalizer_handoff(&host),
        Some((
            heap::TakenPendingFinalizer {
                userdata,
                action: heap::PendingFinalizerAction::Closure(closure),
                roots_written: 2,
            },
            frame
        ))
    );
}

fn pause_at(vm: &mut Vm, ip: usize) {
    for _ in 0..128 {
        vm.recharge_fuel(1).unwrap();
        assert_eq!(vm.run().unwrap(), VmStatus::Yielded);
        assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
        assert_eq!(vm.call_depth(), 0);
        if vm.ip() == ip {
            return;
        }
    }
    panic!("no fuel yield at IP {ip}");
}
