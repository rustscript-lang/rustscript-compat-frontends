use super::float_producer::decode;
use super::userdata_finalizer_complete::{exact_call, expect_fault, state};
use super::userdata_finalizer_invoke::{
    Handoff, assert_rooted, bind, checked_program, pause, snapshot, without_local_clears,
};
use super::*;
use crate::{heap, host_owner};
use std::sync::Arc;
use vm::OpCode;

const RETIRE: &str = "lua_internal::retire_rooted_finalizer";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-userdata/finalizer-retire.lua")
}

#[test]
fn cli_halts_after_finalizer_root_retirement() {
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
    assert!(output.stderr.is_empty());
    assert_eq!(output.stdout, b"vm halted\nstack: []\n");
}

#[test]
fn retirement_vmbc_appends_one_exact_call() {
    let prior = emit(
        &Scratch::new(),
        &super::userdata_finalizer_complete::fixture(),
    );
    let program = emit(&Scratch::new(), &fixture());
    assert_eq!(program.imports.len(), 11);
    assert_eq!(&program.imports[..10], &prior.imports);
    assert_eq!(
        &program.host_import_schemas()[..10],
        prior.host_import_schemas()
    );
    let import = &program.imports[10];
    assert_eq!(
        (import.name.as_str(), import.arity, import.return_type),
        (RETIRE, 1, ValueType::Null)
    );
    let catalog = host_owner::catalog().unwrap();
    let schema = program.host_import_schemas()[10].as_ref().unwrap();
    assert_eq!(
        *schema,
        HostImportSchema::from_function(&catalog, catalog.function(RETIRE).unwrap())
    );
    assert_eq!(schema.return_type, HostTypeSchema::Null);
    let [id] = schema.params.as_slice() else {
        panic!("one retirement ID")
    };
    assert_eq!(
        (id.name.as_str(), &id.schema, id.passing),
        ("id", &HostTypeSchema::Float, HostParamPassing::Value)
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
    let (prefix, tail) = root.split_at(root.len() - 4);
    assert_eq!(old_root.last().unwrap().op, OpCode::Ret);
    assert_eq!(prefix.len(), old_root.len() - 1);
    assert_eq!(child_code.len(), old_child_code.len());
    for (actual, old) in prefix
        .iter()
        .zip(&old_root)
        .chain(child_code.iter().zip(&old_child_code))
    {
        assert_eq!(actual.op, old.op);
        if actual.op == OpCode::Ldc {
            assert_eq!(
                program.constants[actual.addr()],
                prior.constants[old.addr()]
            );
        } else {
            assert_eq!(actual.args, old.args);
        }
    }
    let [id, call, discard, ret] = tail else {
        panic!("retirement suffix")
    };
    assert_eq!(
        [id.op, call.op, discard.op, ret.op],
        [OpCode::Ldc, OpCode::Call, OpCode::Stloc, OpCode::Ret]
    );
    assert_eq!(program.constants[id.addr()], Value::Float(0.0));
    assert_eq!(call.args, [10, 0, 1]);
    assert_eq!(discard.slot(), prefix.last().unwrap().slot());
    assert_eq!(code.iter().filter(|i| i.op == OpCode::CallValue).count(), 1);
    exact_call(&code, [10, 0, 1]);
    println!(
        "retirement import 10; canonical fingerprint {:#018x}; Call at {:#x}; empty Ret at {:#x}",
        schema.fingerprint.as_u64(),
        call.ip,
        ret.ip
    );
}

fn pre_retirement(program: Program) -> (Vm, Handoff, usize) {
    let code = decode(&program);
    let issue = code[exact_call(&code, [8, 0, 1])].ip;
    let complete = code[exact_call(&code, [9, 0, 2])].ip;
    let retire = exact_call(&code, [10, 0, 1]);
    let (retire, after_retire) = (code[retire].ip, code[retire + 1].ip);
    let mut vm = bind(program);
    pause(&mut vm, issue, 0);
    let original = snapshot(&mut vm);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, complete, 0);
    assert_eq!(state(&mut vm), Some("CompletionIssued"));
    assert!(
        matches!(vm.stack(), [Value::Float(0.0), Value::Bytes(bytes)] if bytes.as_slice() == [1, 2, 2, 0, 0, 255])
    );
    assert_rooted(&mut vm, &original, 2);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, retire, 0);
    assert_eq!(state(&mut vm), Some("RetirementReady"));
    assert_eq!(vm.stack(), &[Value::Float(0.0)]);
    assert_rooted(&mut vm, &original, 2);
    (vm, original, after_retire)
}

#[test]
fn production_retires_exact_completed_root_frame_once() {
    let (mut vm, original, after_retire) = pre_retirement(emit(&Scratch::new(), &fixture()));
    let userdata = original.action.userdata;
    let heap::PendingFinalizerAction::Closure(closure) = original.action.action else {
        panic!("one exact closure")
    };
    let mut expected = {
        let host = vm.host_context();
        host.scope_state::<heap::LuaHeap>().unwrap().stats()
    };
    let graph_account = |vm: &mut Vm| {
        let mut host = vm.host_context();
        assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
        assert_eq!(
            heap::pending_finalizer_published_count(&mut host).unwrap(),
            0
        );
        assert!(heap::saved_mark_query(&host).is_none());
        assert!(heap::saved_tail_state(&mut host).unwrap().is_none());
        assert_eq!(
            heap::borrow_published_userdata(&host, userdata)
                .expect("retirement leaves original typed token open"),
            userdata
        );
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert!(graph.slot_finalizer_settled(userdata).unwrap());
        assert!(!graph.slot_pending_finalizer(userdata).unwrap());
        assert!(
            original
                .issued
                .ptr_eq(&Arc::downgrade(&graph.closure_callable(closure).unwrap()))
        );
        (
            graph.scan_meter(),
            graph.published_userdata_token(userdata).unwrap(),
            host_owner::userdata_local_tokens(&host).clone(),
            host.resource_count(),
        )
    };
    let account = graph_account(&mut vm);
    expected.root_slots = 0;
    expected.live_roots = 0;
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, after_retire, 0);
    assert_eq!(vm.stack(), &[Value::Null]);
    for halted in [false, true] {
        if halted {
            vm.recharge_fuel(128).unwrap();
            assert_eq!(vm.run().unwrap(), VmStatus::Halted);
            assert_eq!(vm.call_depth(), 0);
            assert!(vm.stack().is_empty());
        }
        assert_eq!(state(&mut vm), Some("Retired"));
        let host = vm.host_context();
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        assert_eq!(
            graph.current_frame(),
            None,
            "retirement pops the entire original frame"
        );
        assert_eq!(
            graph.stats(),
            expected,
            "retirement changes only the live root slots"
        );
        assert!(matches!(
            graph.rooted_userdata(original.frame, 0),
            Err(heap::HeapError::StaleFrame)
        ));
        assert!(matches!(
            graph.rooted_closure(original.frame, 1),
            Err(heap::HeapError::StaleFrame)
        ));
        assert_eq!(graph_account(&mut vm), account);
    }
    println!(
        "retired original {:?}; 2 -> 0 roots, empty Halt, token {:#x} still open, unchanged heap/scan/resource accounting",
        original.frame.parts(),
        account.1
    );
}

#[test]
fn retirement_refuses_adjacent_source() {
    let source = fs::read_to_string(fixture()).unwrap();
    let scratch = Scratch::new();
    let path = scratch.0.join("refused.lua");
    for (from, to) in [
        ("do do do do end end end end", "do do do end end end"),
        (
            "do do do do end end end end",
            "do do do do local x = 0 end end end end",
        ),
        (
            "do do do end end end\ndo do do do end end end end",
            "do do do do end end end end\ndo do do end end end",
        ),
        ("do do do end end end\n", ""),
        ("do do do do end end end end", "check(u)"),
        ("\nreturn", "\ndo end\nreturn"),
        ("\nreturn", "\nreturn true"),
        ("mt.__gc = check", "mt.__call = check"),
        ("mt.__gc = check", ""),
        (
            "mt.__gc = check",
            "local alias = check\n    mt.__gc = alias",
        ),
        (
            "mt.__gc = check",
            "mt.__gc = check\n    setmetatable(u, mt)",
        ),
        ("t[1] = proxy", "t[1] = u"),
        ("rawequal(t[1], proxy)", "rawequal(t[1], u)"),
        (
            "local u = newproxy(true)",
            "local u = newproxy(true)\n    local keep = {u}",
        ),
        (
            "end\ncollectgarbage",
            "end\nlocal keep = {u}\ncollectgarbage",
        ),
        ("collectgarbage(\"collect\")", "collectgarbage(mode)"),
        (
            "collectgarbage(\"collect\")",
            "collectgarbage(\"collect\")\ncollectgarbage(\"collect\")",
        ),
        (
            "\ncollectgarbage(",
            "\nlocal collectgarbage = check\ncollectgarbage(",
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
fn retirement_refuses_wrong_or_replayed_authority() {
    let program = emit(&Scratch::new(), &fixture());
    let code = decode(&program);
    let issue = code[exact_call(&code, [8, 0, 1])].ip;
    let retire = exact_call(&code, [10, 0, 1]);
    let id = &code[retire - 1];
    assert_eq!(id.op, OpCode::Ldc);
    let other_id = program
        .constants
        .iter()
        .position(|value| *value == Value::Float(1.0))
        .unwrap() as u32;
    let mut wrong_id = program.clone();
    wrong_id.code[id.ip + 1..id.ip + 5].copy_from_slice(&other_id.to_le_bytes());
    let mut vm = bind(checked_program(&wrong_id));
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

    // At a real child host call the exact registry adapter must still refuse:
    // dispatch is live, but no genuine result has reached completion.
    let mut premature = program.clone();
    let peer = code[exact_call(&code, [2, 0, 1])].ip;
    premature.code[peer + 1..peer + 3].copy_from_slice(&10u16.to_le_bytes());
    let mut vm = bind(checked_program(&premature));
    pause(&mut vm, issue, 0);
    let before = snapshot(&mut vm);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, peer, 1);
    // The child has allocated its table, but has not called its peer allocator.
    let before_attempt = |vm: &mut Vm| {
        let host = vm.host_context();
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        (
            graph.stats(),
            graph.current_frame(),
            graph.rooted_userdata(before.frame, 0).unwrap(),
            graph.rooted_closure(before.frame, 1).unwrap(),
            host.resource_count(),
        )
    };
    let attempt = before_attempt(&mut vm);
    expect_fault(&mut vm, "retirement requires sealed finalizer completion");
    assert_eq!(state(&mut vm), Some("CompletionIssued"));
    assert_eq!(before_attempt(&mut vm), attempt);

    let probe = |vm: &mut Vm, expected: &str| {
        let error = host_owner::probe_finalizer_retirement(vm, &Value::Float(0.0)).unwrap_err();
        assert!(
            matches!(&error, VmError::HostError(message) if message == expected),
            "{error:?}"
        );
        println!("refused: {expected}");
    };
    let prior = emit(
        &Scratch::new(),
        &super::userdata_finalizer_complete::fixture(),
    );
    let prior_code = decode(&prior);
    let prior_issue = prior_code[exact_call(&prior_code, [8, 0, 1])].ip;
    let mut vm = bind(prior);
    pause(&mut vm, prior_issue, 0);
    let before = snapshot(&mut vm);
    vm.recharge_fuel(128).unwrap();
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    probe(&mut vm, "retirement requires sealed finalizer completion");
    assert_eq!(state(&mut vm), Some("Completed"));
    assert_rooted(&mut vm, &before, 2);

    let (mut vm, before, after_retire) = pre_retirement(checked_program(&program));
    // A direct host-side probe at the suspended Call lacks the owned frame
    // and the post-operand IP; neither is granted by RetirementReady itself.
    probe(&mut vm, "retirement requires the recorded root call site");
    assert_eq!(state(&mut vm), Some("RetirementReady"));
    assert_rooted(&mut vm, &before, 2);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, after_retire, 0);
    let unrelated = heap::with_heap(&mut vm.host_context(), |graph| graph.enter_roots(1)).unwrap();
    probe(&mut vm, "finalizer roots already retired");
    assert_eq!(state(&mut vm), Some("Retired"));
    let host = vm.host_context();
    let graph = host.scope_state::<heap::LuaHeap>().unwrap();
    assert_eq!(graph.current_frame(), Some(unrelated));
    assert_eq!(graph.stats().root_slots, 1);
    assert_eq!(
        heap::borrow_published_userdata(&host, before.action.userdata).unwrap(),
        before.action.userdata
    );

    for case in [
        "nested",
        "replacement",
        "root",
        "closure generation",
        "token",
        "closed token",
        "mark",
        "tail",
    ] {
        let (mut vm, before, _) = pre_retirement(checked_program(&program));
        let userdata = before.action.userdata;
        let frame = before.frame;
        let heap::PendingFinalizerAction::Closure(closure) = before.action.action else {
            panic!("one exact closure")
        };
        let wrong_roots =
            || heap::HeapError::Scope("dispatch requires the exact finalizer roots".into());
        let expected = {
            let mut host = vm.host_context();
            match case {
                "nested" => {
                    heap::with_heap(&mut host, |graph| graph.enter_roots(1)).unwrap();
                    wrong_roots()
                }
                "replacement" => {
                    heap::with_heap(&mut host, |graph| {
                        graph.leave_roots(frame)?;
                        let replacement = graph.enter_roots(2)?;
                        assert_eq!(replacement.parts().0, frame.parts().0);
                        assert_ne!(replacement.parts().1, frame.parts().1);
                        graph.write_userdata_root(replacement, 0, userdata)?;
                        graph.write_closure_root(replacement, 1, closure)?;
                        Ok(())
                    })
                    .unwrap();
                    wrong_roots()
                }
                "root" => {
                    heap::with_heap(&mut host, |graph| graph.clear_root(frame, 1)).unwrap();
                    wrong_roots()
                }
                "closure generation" => {
                    heap::with_heap(&mut host, |graph| {
                        graph.stale_finalizer_closure_root(frame, 1);
                        Ok(())
                    })
                    .unwrap();
                    heap::HeapError::StaleHandle
                }
                "token" => {
                    heap::with_heap(&mut host, |graph| {
                        let other =
                            graph.published_token(graph.userdata_metatable(userdata)?.unwrap())?;
                        graph.unbind_userdata_token(userdata)?;
                        graph.bind_userdata_token(userdata, other)
                    })
                    .unwrap();
                    heap::HeapError::TokenMismatch
                }
                "closed token" => {
                    let raw = host
                        .scope_state::<heap::LuaHeap>()
                        .unwrap()
                        .published_userdata_token(userdata)
                        .unwrap();
                    assert_eq!(
                        host.close_resource::<heap::LuaUserdataResource>(
                            vm::ResourceHandle::from_raw(raw).unwrap(),
                            vm::ResourceCloseReason::Requested
                        )
                        .unwrap(),
                        vm::resource::CloseProgress::Ready
                    );
                    heap::borrow_published_userdata(&host, userdata).unwrap_err()
                }
                "mark" => {
                    heap::open_saved_mark_for_test(&mut host).unwrap();
                    assert!(heap::saved_mark_query(&host).is_some());
                    heap::HeapError::MarkActive
                }
                "tail" => {
                    assert!(matches!(
                        heap::collect_pending_finalizers(&mut host).unwrap(),
                        heap::PublishedBoundary::Published { .. }
                    ));
                    assert!(heap::saved_tail_state(&mut host).unwrap().is_some());
                    heap::HeapError::SweepPending
                }
                _ => unreachable!(),
            }
        };
        let observe = |vm: &mut Vm| {
            let mut host = vm.host_context();
            let tail = heap::saved_tail_state(&mut host).unwrap();
            let mark = heap::saved_mark_query(&host);
            let queue = (
                heap::pending_finalizer_count(&mut host).unwrap(),
                heap::pending_finalizer_published_count(&mut host).unwrap(),
            );
            let graph = host.scope_state::<heap::LuaHeap>().unwrap();
            let top = graph.current_frame().unwrap();
            (
                graph.stats(),
                graph.scan_meter(),
                top,
                graph.rooted_userdata(top, 0),
                graph.rooted_closure(top, 1),
                graph.rooted_userdata(frame, 0),
                graph.rooted_closure(frame, 1),
                graph.published_userdata_token(userdata),
                heap::borrow_published_userdata(&host, userdata),
                host.resource_count(),
                (tail, mark, queue),
            )
        };
        let corrupted = observe(&mut vm);
        expect_fault(&mut vm, &expected.to_string());
        assert_eq!(state(&mut vm), Some("RetirementReady"));
        assert_eq!(
            observe(&mut vm),
            corrupted,
            "{case}: refusal changed owner heap"
        );
        println!("retirement refusal preserved heap for {case}");
    }
}
