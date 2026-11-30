use super::float_producer::decode;
use super::userdata_finalizer_complete::{exact_call, expect_fault, state};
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

fn assert_idle_collection(host: &mut HostContext<'_>) {
    assert_eq!(heap::pending_finalizer_count(host).unwrap(), 0);
    assert_eq!(heap::pending_finalizer_published_count(host).unwrap(), 0);
    assert!(heap::saved_mark_query(host).is_none());
    assert!(heap::saved_tail_state(host).unwrap().is_none());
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
        let issue = code[exact_call(&code, [8, 0, 1])].ip;
        assert_eq!(program.imports[1].name, FIRST_IMPORT);
        let child_entry = program.script_functions[0].entry_ip as usize;
        let child = &code[code.partition_point(|i| i.ip < child_entry)..];
        let table_return = child[exact_call(child, [1, 0, 0]) + 1].ip;
        let retire = exact_call(&code, [10, 0, 1]);
        let boundary = if second {
            exact_call(&code, [11, 0, 1])
        } else {
            retire + 1
        };
        let (before_ip, after_ip) = (code[boundary].ip, code[boundary + 1].ip);
        let mut vm = bind(program);
        pause(&mut vm, issue, 0);
        let original = snapshot(&mut vm);
        assert_rooted(&mut vm, &original, 1);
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
        pause(&mut vm, table_return, 1);
        let table = {
            let carrier = vm.stack().last().unwrap().clone();
            let host = vm.host_context();
            let graph = host.scope_state::<heap::LuaHeap>().unwrap();
            let heap::GuestClass::Table(table) = graph.guest_class(&carrier) else {
                panic!("child table carrier")
            };
            table
        };

        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, before_ip, 0);
        assert_eq!(state(&mut vm), Some("Retired"));
        if second {
            assert!(matches!(vm.stack(), [Value::Array(roots)] if roots.is_empty()));
        } else {
            assert_eq!(vm.stack(), &[Value::Null]);
        }
        let (peer, mt, userdata_tokens, table_tokens, stats, scan) = {
            let mut host = vm.host_context();
            assert_idle_collection(&mut host);
            let graph = host.scope_state::<heap::LuaHeap>().unwrap();
            let stats = graph.stats();
            assert_eq!(
                (
                    stats.collections,
                    stats.root_slots,
                    stats.live_roots,
                    stats.live_nodes
                ),
                (1, 0, 0, 5)
            );
            assert_eq!(graph.current_frame(), None);
            assert!(matches!(
                graph.rooted_userdata(original.frame, 0),
                Err(heap::HeapError::StaleFrame)
            ));
            assert!(graph.slot_finalizer_settled(userdata).unwrap());
            assert!(graph.closure_alive(closure));
            let peer = host_owner::userdata_local_tokens(&host)[&4];
            let mt = graph.userdata_metatable(userdata).unwrap().unwrap();
            assert_eq!(
                graph.published_userdata_token(userdata).unwrap(),
                raw_original
            );
            let peer_token = graph.published_userdata_token(peer);
            assert!(graph.userdata_alive(peer));
            assert!(!graph.slot_pending_finalizer(peer).unwrap());
            let mut userdata_tokens =
                vec![(userdata, ResourceHandle::from_raw(raw_original).unwrap())];
            if second {
                userdata_tokens
                    .push((peer, ResourceHandle::from_raw(peer_token.unwrap()).unwrap()));
            } else {
                assert_eq!(peer_token, Err(heap::HeapError::StaleHandle));
            }
            let table_tokens = [table, mt]
                .map(|id| ResourceHandle::from_raw(graph.published_token(id).unwrap()).unwrap());
            assert_eq!(host.resource_count(), if second { 4 } else { 3 });
            for &(id, token) in &userdata_tokens {
                let borrowed = host
                    .borrow_resource_with_key::<heap::LuaUserdataResource>(
                        token,
                        &heap::LuaUserdataResource::key(),
                    )
                    .unwrap();
                assert_eq!(borrowed.get().userdata(), id);
            }
            for (id, token) in [table, mt].into_iter().zip(table_tokens) {
                let borrowed = host
                    .borrow_resource_with_key::<heap::LuaTableResource>(
                        token,
                        &heap::LuaTableResource::key(),
                    )
                    .unwrap();
                assert_eq!(borrowed.get().table(), id);
            }
            (
                peer,
                mt,
                userdata_tokens,
                table_tokens,
                stats,
                graph.scan_meter().pending_finalizer_scan_slots,
            )
        };
        assert_eq!(scan, 1, "the first pass selects the pending finalizer");

        if second {
            vm.recharge_fuel(1).unwrap();
            pause(&mut vm, after_ip, 0);
            assert_eq!(vm.stack(), &[Value::Float(0.0)]);
        }
        for halted in [false, true] {
            if halted {
                vm.recharge_fuel(128).unwrap();
                assert_eq!(vm.run().unwrap(), VmStatus::Halted);
                assert_eq!(vm.call_depth(), 0);
                assert!(vm.stack().is_empty());
            }
            assert_eq!(state(&mut vm), Some("Retired"));
            let mut host = vm.host_context();
            assert_idle_collection(&mut host);
            let graph = host.scope_state::<heap::LuaHeap>().unwrap();
            assert_eq!(graph.current_frame(), None);
            assert_eq!(
                graph.stats().collections,
                stats.collections + u32::from(second)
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
            for &(id, token) in &userdata_tokens {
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
            for (id, token) in [table, mt].into_iter().zip(table_tokens) {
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
                "stage={stage} halted={halted} collections={} selecting_slots={} live_nodes={} typed_resources={}",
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
