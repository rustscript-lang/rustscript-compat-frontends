use super::float_producer::decode;
use super::userdata_finalizer_complete::{
    ERR_BYTES, assert_table_token, exact_call, expect_fault, named_call, observe_idle_gc,
    ordinary_child_table, returned_table, state,
};
use super::userdata_finalizer_invoke::{
    assert_rooted, bind, checked_program, pause, snapshot, without_local_clears,
};
use super::*;
use crate::{heap, host_owner};
use vm::resource::ResourceErrorCode;
use vm::{BuiltinFunction, HostContext, OpCode, ResourceHandle};

const COLLECT: &str = "lua_internal::collect";

fn fixture(stage: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "tests/fixtures/luajit/strict-userdata/finalizer-{stage}.lua"
    ))
}

#[test]
fn cli_halts_after_second_ordinary_collection() {
    let output = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(fixture("reclaim"))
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
}

#[test]
fn reclaim_vmbc_extends_only_the_retirement_suffix() {
    let prior = emit(&Scratch::new(), &fixture("retire"));
    let program = emit(&Scratch::new(), &fixture("reclaim"));
    assert_eq!(program.imports.len(), 12);
    assert_eq!(&program.imports[..11], &prior.imports);
    assert_eq!(
        &program.host_import_schemas()[..11],
        prior.host_import_schemas()
    );
    let import = &program.imports[11];
    assert_eq!(
        (import.name.as_str(), import.arity, import.return_type),
        (COLLECT, 1, ValueType::Float)
    );
    let catalog = host_owner::catalog().unwrap();
    let schema = program.host_import_schemas()[11].as_ref().unwrap();
    assert_eq!(
        *schema,
        HostImportSchema::from_function(&catalog, catalog.function(COLLECT).unwrap())
    );
    assert_eq!(schema.fingerprint.as_u64(), 0x4d4e_d1ac_8a4d_eade);
    assert_eq!(schema.return_type, HostTypeSchema::Float);
    let [roots] = schema.params.as_slice() else {
        panic!("one roots argument")
    };
    assert_eq!(
        (roots.name.as_str(), &roots.schema, roots.passing),
        ("roots", &HostTypeSchema::Unknown, HostParamPassing::Value)
    );

    let [child] = program.script_functions.as_slice() else {
        panic!("one child")
    };
    let [old_child] = prior.script_functions.as_slice() else {
        panic!("one prior child")
    };
    assert_eq!(program.local_count, prior.local_count);
    assert_eq!(program.root_callable_bindings, prior.root_callable_bindings);
    assert_eq!(program.callable_prototypes, prior.callable_prototypes);
    let code = decode(&program);
    let old = decode(&prior);
    let (root, child_code) =
        code.split_at(code.partition_point(|i| i.ip < child.entry_ip as usize));
    let (old_root, old_child_code) =
        old.split_at(old.partition_point(|i| i.ip < old_child.entry_ip as usize));
    ordinary_child_table(&program, child_code);
    let root = without_local_clears(root, &program);
    let old_root = without_local_clears(old_root, &prior);
    let child_code = without_local_clears(child_code, &program);
    let old_child_code = without_local_clears(old_child_code, &prior);
    let (prefix, suffix) = root.split_at(root.len() - 4);
    assert_eq!(old_root.last().unwrap().op, OpCode::Ret);
    assert_eq!(prefix.len(), old_root.len() - 1);
    assert_eq!(child_code.len(), old_child_code.len());
    for (actual, previous) in prefix
        .iter()
        .zip(&old_root)
        .chain(child_code.iter().zip(&old_child_code))
    {
        assert_eq!(actual.op, previous.op);
        if actual.op == OpCode::Ldc {
            assert_eq!(
                program.constants[actual.addr()],
                prior.constants[previous.addr()]
            );
        } else {
            assert_eq!(actual.args, previous.args);
        }
    }
    let [array, collect, discard, ret] = suffix else {
        panic!("ordinary collection suffix")
    };
    assert_eq!(
        [array.op, collect.op, discard.op, ret.op],
        [OpCode::Call, OpCode::Call, OpCode::Stloc, OpCode::Ret]
    );
    assert_eq!(BuiltinFunction::ArrayNew.call_index(), 0xffa5);
    assert_eq!(array.args, [0xa5, 0xff, 0]);
    assert_eq!(collect.args, [11, 0, 1]);
    assert_eq!(discard.slot(), prefix.last().unwrap().slot());
    assert_eq!(code.iter().filter(|i| i.op == OpCode::CallValue).count(), 1);
    exact_call(&code, [11, 0, 1]);
}

fn assert_userdata_token(host: &HostContext<'_>, id: heap::UserdataRef, token: ResourceHandle) {
    let graph = host.scope_state::<heap::LuaHeap>().unwrap();
    assert_eq!(
        ResourceHandle::from_raw(graph.published_userdata_token(id).unwrap()).unwrap(),
        token
    );
    let borrowed = host
        .borrow_resource_with_key::<heap::LuaUserdataResource>(
            token,
            &heap::LuaUserdataResource::key(),
        )
        .unwrap();
    assert_eq!(borrowed.get().userdata(), id);
}

fn assert_closed(error: vm::HostContextError) {
    assert!(
        matches!(error.kind(), vm::HostContextErrorKind::Resource(resource)
        if resource.code() == ResourceErrorCode::ResourceAlreadyClosed),
        "{error:?}"
    );
}

#[test]
fn production_second_collection_reclaims_four_typed_resources() {
    for second in [false, true] {
        let stage = if second { "reclaim" } else { "retire" };
        let program = emit(&Scratch::new(), &fixture(stage));
        let code = decode(&program);
        let child_entry = program.script_functions[0].entry_ip as usize;
        let (root, child) = code.split_at(code.partition_point(|i| i.ip < child_entry));
        let issue = named_call(&program, root, "lua_internal::issue_rooted_finalizer", 1);
        let complete = named_call(&program, root, "lua_internal::complete_rooted_finalizer", 2);
        let retire = named_call(&program, root, "lua_internal::retire_rooted_finalizer", 1);
        let [dispatch] = root
            .iter()
            .enumerate()
            .filter_map(|(i, insn)| (insn.op == OpCode::CallValue).then_some(i))
            .collect::<Vec<_>>()[..]
        else {
            panic!("one CallValue")
        };
        assert!(issue < dispatch && dispatch < complete && complete < retire);
        assert_eq!(root[dispatch].args, [1]);
        assert_eq!(root[dispatch + 1].op, OpCode::Stloc);
        assert_eq!(root[complete - 1].op, OpCode::Ldloc);
        let result_slot = root[dispatch + 1].slot().unwrap();
        assert_eq!(root[complete - 1].slot(), Some(result_slot));
        let table_alloc = ordinary_child_table(&program, child);
        let peer_alloc = named_call(&program, child, "lua_internal::alloc_userdata_local", 1);
        assert_eq!(child[peer_alloc - 1].op, OpCode::Ldc);
        assert_eq!(
            program.constants[child[peer_alloc - 1].addr()],
            Value::Float(4.0)
        );
        let write = named_call(&program, child, "lua_internal::set_number_userdata", 3);
        assert!(table_alloc < peer_alloc && peer_alloc < write);
        let child_ret = child.last().unwrap();
        assert_eq!(child_ret.op, OpCode::Ret);
        let boundary = if second {
            let collect = named_call(&program, root, COLLECT, 1);
            assert_eq!(root[collect - 1].op, OpCode::Call);
            let [lo, hi] = BuiltinFunction::ArrayNew.call_index().to_le_bytes();
            assert_eq!(root[collect - 1].args, [lo, hi, 0]);
            collect
        } else {
            retire + 1
        };
        let (issue_ip, resume_ip, complete_ip, completed_ip) = (
            root[issue].ip,
            root[dispatch + 1].ip,
            root[complete].ip,
            root[complete + 1].ip,
        );
        let (table_return, peer_return, first_write, child_ret) = (
            child[table_alloc + 1].ip,
            child[peer_alloc + 1].ip,
            child[write + 1].ip,
            child_ret.ip,
        );
        let (before_ip, after_ip) = (code[boundary].ip, code[boundary + 1].ip);
        let mut vm = bind(program);
        pause(&mut vm, issue_ip, 0);
        let original = snapshot(&mut vm);
        assert_rooted(&mut vm, &original, 1);
        assert_eq!(state(&mut vm), None);
        let outer = observe_idle_gc(&mut vm);
        assert!(!outer.bracket_open);
        let userdata = original.action.userdata;
        let raw_original = vm
            .host_context()
            .scope_state::<heap::LuaHeap>()
            .unwrap()
            .published_userdata_token(userdata)
            .unwrap();
        let heap::PendingFinalizerAction::Closure(closure) = original.action.action else {
            panic!("one closure")
        };
        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, child_entry, 1);
        assert_eq!(state(&mut vm), Some("CompletionIssued"));
        assert_rooted(&mut vm, &original, 1);
        let entered = observe_idle_gc(&mut vm);
        assert!(
            entered.bracket_open && entered.scheduler.stopped(),
            "R0: callback bracket"
        );
        assert_eq!(entered.scan, outer.scan, "R0: issue did not collect");

        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, table_return, 1);
        let (table, table_token) = returned_table(&mut vm);
        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, peer_return, 1);
        assert_eq!(vm.stack(), &[Value::Null]);
        let (peer, peer_token) = {
            let host = vm.host_context();
            let peer = host_owner::userdata_local_tokens(&host)[&4];
            let graph = host.scope_state::<heap::LuaHeap>().unwrap();
            assert_ne!(peer, userdata);
            assert_eq!(peer.domain(), table.domain());
            assert!(graph.userdata_alive(peer));
            assert!(!graph.slot_pending_finalizer(peer).unwrap());
            assert_eq!(graph.number_userdata(table, 1.0), Ok(None));
            let token = graph.published_userdata_token(peer);
            let token = if second {
                let token = ResourceHandle::from_raw(token.unwrap()).unwrap();
                assert_userdata_token(&host, peer, token);
                Some(token)
            } else {
                assert_eq!(token, Err(heap::HeapError::StaleHandle));
                None
            };
            (peer, token)
        };
        // Copy only the checked identities out of each observation. No
        // carrier or borrow survives a stop, and no root is added by the test.
        let assert_callback_allocations = |vm: &mut Vm, point: &str| {
            let host = vm.host_context();
            let graph = host.scope_state::<heap::LuaHeap>().unwrap();
            assert_eq!(
                graph.number_userdata(table, 1.0),
                Ok(Some(userdata)),
                "{point}: first write"
            );
            assert_eq!(
                host_owner::userdata_local_tokens(&host)[&4],
                peer,
                "{point}: peer identity"
            );
            assert_eq!(
                graph.slot_generation(table.slot()),
                Some(table.generation()),
                "{point}: table generation"
            );
            assert_eq!(
                graph.slot_generation(peer.slot()),
                Some(peer.generation()),
                "{point}: peer generation"
            );
            assert!(graph.userdata_alive(peer), "{point}: peer liveness");
            assert_table_token(&host, table, table_token);
            if let Some(token) = peer_token {
                assert_userdata_token(&host, peer, token);
            }
        };
        let assert_owner_frame = |vm: &mut Vm| {
            let host = vm.host_context();
            let graph = host.scope_state::<heap::LuaHeap>().unwrap();
            assert_eq!(graph.current_frame(), Some(original.frame));
            assert_eq!(graph.rooted_userdata(original.frame, 0), Ok(Some(userdata)));
            assert_eq!(graph.rooted_closure(original.frame, 1), Ok(Some(closure)));
            assert_userdata_token(
                &host,
                userdata,
                ResourceHandle::from_raw(raw_original).unwrap(),
            );
        };
        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, first_write, 1);
        assert_callback_allocations(&mut vm, "R1");
        println!("stage={stage} R1 table={table:?}/{table_token:?} peer={peer:?}/{peer_token:?}");
        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, child_ret, 1);
        assert!(matches!(vm.stack(), [Value::Bytes(bytes)] if bytes.as_slice() == ERR_BYTES));
        assert_callback_allocations(&mut vm, "R1 before Ret");
        let before_ret = observe_idle_gc(&mut vm);
        assert!(before_ret.bracket_open && before_ret.scheduler.stopped());
        assert_eq!(before_ret.stats.collections, 1);
        assert_eq!(
            before_ret.scan, entered.scan,
            "R1: allocations and writes did not collect"
        );
        assert_eq!(before_ret.resources, if second { 4 } else { 3 });

        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, resume_ip, 0);
        assert!(matches!(vm.stack(), [Value::Bytes(bytes)] if bytes.as_slice() == ERR_BYTES));
        assert_eq!(state(&mut vm), Some("CompletionIssued"));
        assert_callback_allocations(&mut vm, "R2 after Ret");
        assert_owner_frame(&mut vm);
        assert_eq!(
            observe_idle_gc(&mut vm),
            before_ret,
            "R2: child return did not collect or exit the bracket"
        );
        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, complete_ip, 0);
        assert!(
            matches!(vm.stack(), [Value::Float(0.0), Value::Bytes(bytes)] if bytes.as_slice() == ERR_BYTES)
        );
        assert_eq!(&vm.locals()[usize::from(result_slot)], &vm.stack()[1]);
        assert_eq!(
            observe_idle_gc(&mut vm),
            before_ret,
            "R2: completion arguments did not collect"
        );
        println!(
            "stage={stage} R2 frame={:?} ip={complete_ip:#x} before_ret={before_ret:?}",
            original.frame
        );

        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, completed_ip, 0);
        assert_eq!(state(&mut vm), Some("RetirementReady"));
        assert_eq!(vm.stack(), &[Value::Null]);
        assert_callback_allocations(&mut vm, "R3 after completion");
        assert_owner_frame(&mut vm);
        let completed = observe_idle_gc(&mut vm);
        assert!(!completed.bracket_open, "R3: completion closed the bracket");
        assert_eq!(
            completed.scheduler,
            heap::SchedulerState {
                threshold: outer.scheduler.threshold,
                ..before_ret.scheduler
            }
        );
        assert_eq!(
            completed.stats, before_ret.stats,
            "R3: no collection or root retirement"
        );
        assert_eq!(completed.scan, before_ret.scan, "R3: no collection scan");
        assert_eq!(completed.resources, before_ret.resources);
        println!(
            "stage={stage} R3 frame={:?} ip={completed_ip:#x} completed={completed:?}",
            original.frame
        );

        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, before_ip, 0);
        assert_callback_allocations(&mut vm, "R4 after retirement");
        assert_eq!(state(&mut vm), Some("Retired"));
        if second {
            assert!(matches!(vm.stack(), [Value::Array(roots)] if roots.is_empty()));
        } else {
            assert_eq!(vm.stack(), &[Value::Null]);
        }
        let retired = observe_idle_gc(&mut vm);
        assert!(!retired.bracket_open);
        assert_eq!(
            retired.scan, completed.scan,
            "R4: retirement did not collect"
        );
        assert_eq!(retired.resources, if second { 4 } else { 3 });
        assert_eq!(
            (
                retired.stats.collections,
                retired.stats.root_slots,
                retired.stats.live_roots,
                retired.stats.live_nodes
            ),
            (1, 0, 0, 5),
        );
        let original_token = ResourceHandle::from_raw(raw_original).unwrap();
        let (mt, mt_token) = {
            let host = vm.host_context();
            let graph = host.scope_state::<heap::LuaHeap>().unwrap();
            assert_eq!(graph.current_frame(), None);
            assert_eq!(
                graph.rooted_userdata(original.frame, 0),
                Err(heap::HeapError::StaleFrame)
            );
            assert_eq!(
                graph.rooted_closure(original.frame, 1),
                Err(heap::HeapError::StaleFrame)
            );
            assert!(graph.slot_finalizer_settled(userdata).unwrap());
            assert!(graph.closure_alive(closure));
            assert_userdata_token(&host, userdata, original_token);
            let mt = graph.userdata_metatable(userdata).unwrap().unwrap();
            let token = ResourceHandle::from_raw(graph.published_token(mt).unwrap()).unwrap();
            assert_table_token(&host, mt, token);
            (mt, token)
        };
        let scan = retired.scan.pending_finalizer_scan_slots;
        assert_eq!(scan, 1, "the first pass selects the pending finalizer");
        println!(
            "stage={stage} R4 ip={before_ip:#x} stale frame={:?} collections={} nodes={} resources={}",
            original.frame, retired.stats.collections, retired.stats.live_nodes, retired.resources
        );

        if second {
            vm.recharge_fuel(1).unwrap();
            pause(&mut vm, after_ip, 0);
            assert_eq!(vm.stack(), &[Value::Float(0.0)]);
        }
        let after_boundary = observe_idle_gc(&mut vm);
        for halted in [false, true] {
            if halted {
                vm.recharge_fuel(128).unwrap();
                assert_eq!(
                    host_owner::Collection::run_vm(&mut vm, None).unwrap(),
                    VmStatus::Halted
                );
                assert_eq!(vm.call_depth(), 0);
                assert!(vm.stack().is_empty());
                assert_eq!(
                    observe_idle_gc(&mut vm),
                    after_boundary,
                    "Halt did not advance GC"
                );
            }
            assert_eq!(state(&mut vm), Some("Retired"));
            assert!(!after_boundary.bracket_open);
            let host = vm.host_context();
            let graph = host.scope_state::<heap::LuaHeap>().unwrap();
            assert_eq!(graph.current_frame(), None);
            assert_eq!(
                graph.stats().collections,
                retired.stats.collections + u32::from(second)
            );
            assert_eq!(
                graph.scan_meter().pending_finalizer_scan_slots,
                scan,
                "the ordinary pass must not select finalizers"
            );
            assert_eq!(host.resource_count(), if second { 0 } else { 3 });
            assert_eq!(graph.stats().live_nodes, if second { 0 } else { 5 });
            assert_eq!(graph.closure_alive(closure), !second);
            for (slot, generation) in [
                (userdata.slot(), userdata.generation()),
                (peer.slot(), peer.generation()),
                (table.slot(), table.generation()),
                (mt.slot(), mt.generation()),
                (closure.slot(), closure.generation()),
            ] {
                assert_eq!(
                    graph.slot_generation(slot),
                    Some(generation + u32::from(second))
                );
            }
            assert_eq!(graph.userdata_alive(userdata), !second);
            assert_eq!(graph.userdata_alive(peer), !second);
            for (id, token) in [(userdata, Some(original_token)), (peer, peer_token)] {
                let Some(token) = token else { continue };
                let borrow = host.borrow_resource_with_key::<heap::LuaUserdataResource>(
                    token,
                    &heap::LuaUserdataResource::key(),
                );
                if second {
                    assert_eq!(
                        graph.published_userdata_token(id),
                        Err(heap::HeapError::StaleHandle)
                    );
                    assert_closed(borrow.err().unwrap());
                } else {
                    assert_eq!(borrow.unwrap().get().userdata(), id);
                }
            }
            for (id, token) in [(table, table_token), (mt, mt_token)] {
                assert_eq!(graph.alive(id), !second);
                let borrow = host.borrow_resource_with_key::<heap::LuaTableResource>(
                    token,
                    &heap::LuaTableResource::key(),
                );
                if second {
                    assert_eq!(graph.published_token(id), Err(heap::HeapError::StaleHandle));
                    assert_closed(borrow.err().unwrap());
                } else {
                    assert_eq!(borrow.unwrap().get().table(), id);
                }
            }
            println!(
                "stage={stage} post-boundary ip={after_ip:#x} halted={halted} collections={} selecting_slots={} live_nodes={} typed_resources={}",
                graph.stats().collections,
                graph.scan_meter().pending_finalizer_scan_slots,
                graph.stats().live_nodes,
                host.resource_count(),
            );
        }
    }
}

#[test]
fn reclaim_refuses_malformed_source() {
    let source = fs::read_to_string(fixture("reclaim")).unwrap();
    let scratch = Scratch::new();
    let path = scratch.0.join("refused.lua");
    let tail = "collectgarbage(\"collect\")\nreturn";
    for (from, to) in [
        (tail, "collectgarbage(mode)\nreturn"),
        (tail, "collectgarbage(\"count\")\nreturn"),
        (tail, "collectgarbage(\"collect\", 0)\nreturn"),
        (tail, "another(\"collect\")\nreturn"),
        (
            tail,
            "collectgarbage(\"collect\")\ncollectgarbage(\"collect\")\nreturn",
        ),
        (tail, "collectgarbage(\"collect\")\nreturn true"),
        (
            "do do do do end end end end\ncollectgarbage(\"collect\")",
            "collectgarbage(\"collect\")\ndo do do do end end end end",
        ),
        (
            "end\ncollectgarbage(\"collect\")\ndo end",
            "local collectgarbage = check\nend\ncollectgarbage(\"collect\")\ndo end",
        ),
        (
            "local mt = getmetatable(u)",
            "local keep = {u}\n    local mt = getmetatable(u)",
        ),
    ] {
        let changed = source.replace(from, to);
        assert_ne!(changed, source);
        fs::write(&path, changed).unwrap();
        let error = compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
            .err()
            .expect(to);
        assert!(error.to_string().contains("Plan refusal"), "{to}: {error}");
    }
}

#[test]
fn issuance_refuses_unsealed_collection_suffix() {
    let program = emit(&Scratch::new(), &fixture("reclaim"));
    let code = decode(&program);
    let issue = code[exact_call(&code, [8, 0, 1])].ip;
    let array = code[exact_call(&code, [0xa5, 0xff, 0])].ip;
    let collect = code[exact_call(&code, [11, 0, 1])].ip;
    for (site, replacement) in [(array, 1u16), (collect, 6)] {
        let mut changed = program.clone();
        changed.code[site + 1..site + 3].copy_from_slice(&replacement.to_le_bytes());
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
        assert_rooted(&mut vm, &before, 1);
    }
}
