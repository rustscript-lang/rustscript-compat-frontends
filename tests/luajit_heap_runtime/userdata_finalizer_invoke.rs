use super::float_producer::{Insn, decode};
use super::*;
use crate::{heap, host_owner};
use std::sync::{Arc, Weak};
use vm::{BuiltinFunction, CallableValue, JitConfig, OpCode, TypeSchema, VmYieldReason};

const ISSUE: &str = "lua_internal::issue_rooted_finalizer";
const ERR_BYTES: &[u8] = &[1, 2, 2, 0, 0, 255];

pub(super) fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-userdata/finalizer-invoke.lua")
}

#[test]
fn cli_invokes_one_rooted_finalizer() {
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
    println!(
        "CLI exit=0 stderr={:?} stdout={:?}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
}

fn issue(code: &[Insn<'_>]) -> usize {
    let [index] = code
        .iter()
        .enumerate()
        .filter_map(|(i, insn)| (insn.op == OpCode::Call && insn.args == [8, 0, 1]).then_some(i))
        .collect::<Vec<_>>()[..]
    else {
        panic!("one issuance")
    };
    index
}

#[test]
fn invocation_vmbc_has_one_root_callvalue() {
    let program = emit(&Scratch::new(), &fixture());
    let handoff = emit(
        &Scratch::new(),
        &super::userdata_finalizer_handoff::fixture(),
    );
    assert_eq!(program.imports.len(), 9);
    assert_eq!(&program.imports[..8], handoff.imports.as_slice());
    assert_eq!(
        &program.host_import_schemas()[..8],
        handoff.host_import_schemas()
    );
    let import = &program.imports[8];
    assert_eq!(
        (import.name.as_str(), import.arity, import.return_type),
        (ISSUE, 1, ValueType::Callable)
    );
    let schema = program.host_import_schemas()[8].as_ref().unwrap();
    assert_eq!(schema.name, ISSUE);
    assert_eq!(
        schema.fingerprint,
        host_owner::catalog().unwrap().fingerprint()
    );
    let [id] = schema.params.as_slice() else {
        panic!("one input")
    };
    assert_eq!(
        (id.name.as_str(), &id.schema, id.passing),
        ("id", &HostTypeSchema::Float, HostParamPassing::Value)
    );
    assert_eq!(
        schema.return_type,
        HostTypeSchema::Callable {
            params: vec![HostTypeSchema::Float],
            result: Box::new(HostTypeSchema::Bytes)
        }
    );
    let [binding] = program.root_callable_bindings.as_slice() else {
        panic!("one root binding")
    };
    let [prior_binding] = handoff.root_callable_bindings.as_slice() else {
        panic!("one handoff binding")
    };
    assert_eq!(binding.prototype_id, prior_binding.prototype_id);
    let [prototype] = program.callable_prototypes.as_slice() else {
        panic!("one prototype")
    };
    let prior = &handoff.callable_prototypes[prior_binding.prototype_id as usize];
    assert_eq!(prototype.target, prior.target);
    assert_eq!(prototype.kind, prior.kind);
    assert_eq!(prototype.arity, prior.arity);
    let [param] = prototype.parameter_slots.as_slice() else {
        panic!("one parameter")
    };
    let [prior_param] = prior.parameter_slots.as_slice() else {
        panic!("one handoff parameter")
    };
    let slot_shift = binding
        .local_slot
        .checked_sub(prior_binding.local_slot)
        .unwrap();
    assert_eq!(*param, prior_param + slot_shift);
    assert!(
        prototype.capture_slots.is_empty()
            && prototype.capture_source_slots.is_empty()
            && prototype.capture_modes.is_empty()
    );
    assert_eq!(
        prototype.schema,
        Some(TypeSchema::Callable {
            params: vec![TypeSchema::Float],
            result: Box::new(TypeSchema::Bytes)
        })
    );
    let [child] = program.script_functions.as_slice() else {
        panic!("one child")
    };
    let entry = child.entry_ip as usize;
    let code = decode(&program);
    let (root, child) = code.split_at(code.partition_point(|i| i.ip < entry));
    let old = decode(&handoff);
    let old_entry = handoff.script_functions[0].entry_ip as usize;
    let (old_root, old_child) = old.split_at(old.partition_point(|i| i.ip < old_entry));
    let producer = issue(root);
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
            &[6, 0, 1],
            &[lo, hi, 1],
            &[7, 0, 1],
            &[8, 0, 1]
        ]
    );
    assert_eq!(code.iter().filter(|i| i.op == OpCode::CallValue).count(), 1);
    let [
        issue_id,
        _,
        stage,
        load,
        arg,
        call,
        discard,
        clear @ ..,
        ret,
    ] = &root[producer - 1..]
    else {
        panic!("invoke tail")
    };
    assert_eq!(
        [
            issue_id.op,
            stage.op,
            load.op,
            arg.op,
            call.op,
            discard.op,
            ret.op
        ],
        [
            OpCode::Ldc,
            OpCode::Stloc,
            OpCode::Ldloc,
            OpCode::Ldc,
            OpCode::CallValue,
            OpCode::Stloc,
            OpCode::Ret
        ]
    );
    assert_eq!(stage.slot(), load.slot());
    assert_ne!(
        u16::from(load.slot().unwrap()),
        program.root_callable_bindings[0].local_slot
    );
    assert_eq!(call.args, [1]);
    assert_eq!(program.constants[issue_id.addr()], Value::Float(0.0));
    assert_eq!(program.constants[arg.addr()], Value::Float(0.0));
    assert!(clear.chunks(2).all(|pair| matches!(pair, [ldc, st] if ldc.op == OpCode::Ldc && st.op == OpCode::Stloc && program.constants[ldc.addr()] == Value::Null)));
    // Core can relocate locals/constants and reschedule root local clears
    // around the new call. Compare every effective operand after relocation.
    let prefix = without_local_clears(&root[..producer - 1], &program);
    let old_prefix = without_local_clears(&old_root[..old_root.len() - 1], &handoff);
    for (actual, before) in [
        (prefix, old_prefix),
        (child.iter().collect(), old_child.iter().collect()),
    ] {
        assert_eq!(actual.len(), before.len());
        for (actual, prior) in actual.into_iter().zip(before) {
            assert_eq!(actual.op, prior.op);
            match actual.op {
                OpCode::Ldc => assert_eq!(
                    program.constants[actual.addr()],
                    handoff.constants[prior.addr()]
                ),
                OpCode::Stloc | OpCode::Ldloc => assert_eq!(
                    u16::from(actual.slot().unwrap()),
                    u16::from(prior.slot().unwrap()) + slot_shift
                ),
                _ => assert_eq!(actual.args, prior.args),
            }
        }
    }
    println!(
        "VMBC v13 flags=0 imports=9 issue={:#x} CallValue={:#x} child={entry:#x} fingerprint={:#x}",
        root[producer].ip,
        call.ip,
        schema.fingerprint.as_u64()
    );
}

pub(super) fn without_local_clears<'a, 'b>(
    mut code: &'a [Insn<'b>],
    program: &Program,
) -> Vec<&'a Insn<'b>> {
    let mut out = Vec::new();
    while let [first, rest @ ..] = code {
        if first.op == OpCode::Ldc
            && program.constants[first.addr()] == Value::Null
            && let [second, tail @ ..] = rest
            && second.op == OpCode::Stloc
        {
            code = tail;
        } else {
            out.push(first);
            code = rest;
        }
    }
    out
}

pub(super) fn bind(program: Program) -> Vm {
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
    vm.set_fuel(1);
    vm
}

pub(super) fn pause(vm: &mut Vm, ip: usize, depth: usize) {
    for _ in 0..256 {
        assert_eq!(
            host_owner::Collection::run_vm(vm, None).unwrap(),
            VmStatus::Yielded,
            "target IP {ip:#x}"
        );
        assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
        if vm.ip() == ip {
            assert_eq!(vm.call_depth(), depth);
            return;
        }
        vm.recharge_fuel(1).unwrap();
    }
    panic!("no Fuel yield at IP {ip:#x}");
}

pub(super) struct Handoff {
    pub(super) action: heap::TakenPendingFinalizer,
    pub(super) frame: heap::RootFrameId,
    raw: u64,
    closure: heap::ClosureRef,
    pub(super) issued: Weak<CallableValue>,
}

pub(super) fn snapshot(vm: &mut Vm) -> Handoff {
    let slot = vm.program().root_callable_bindings[0].local_slot as usize;
    let Value::Callable(value) = &vm.locals()[slot] else {
        panic!("VM-issued callable")
    };
    let issued = Arc::downgrade(value);
    let host = vm.host_context();
    let (action, frame) = host_owner::finalizer_handoff(&host).unwrap();
    let heap::PendingFinalizerAction::Closure(closure) = action.action else {
        panic!("direct closure")
    };
    let heap = host.scope_state::<heap::LuaHeap>().unwrap();
    let raw = heap.published_userdata_token(action.userdata).unwrap();
    Handoff {
        action,
        frame,
        raw,
        closure,
        issued,
    }
}

pub(super) fn assert_rooted(vm: &mut Vm, before: &Handoff, locals: usize) {
    let mut host = vm.host_context();
    let userdata = before.action.userdata;
    assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
    assert_eq!(
        heap::pending_finalizer_published_count(&mut host).unwrap(),
        0
    );
    assert!(heap::saved_tail_state(&mut host).unwrap().is_none());
    assert!(heap::saved_mark_query(&host).is_none());
    assert_eq!(
        heap::rooted_userdata(&mut host, before.frame, 0).unwrap(),
        Some(userdata)
    );
    assert_eq!(
        heap::rooted_closure(&mut host, before.frame, 1).unwrap(),
        Some(before.closure)
    );
    assert_eq!(
        heap::borrow_published_userdata(&host, userdata).unwrap(),
        userdata
    );
    let heap = host.scope_state::<heap::LuaHeap>().unwrap();
    let stats = heap.stats();
    assert_eq!(heap.current_frame(), Some(before.frame));
    assert_eq!(
        (stats.root_slots, stats.live_roots, stats.collections),
        (2, 2, 1)
    );
    assert_eq!(heap.scan_meter().pending_finalizer_scan_slots, 1);
    assert_eq!(heap.published_userdata_token(userdata).unwrap(), before.raw);
    assert!(heap.slot_finalizer_settled(userdata).unwrap());
    assert!(!heap.slot_pending_finalizer(userdata).unwrap());
    assert!(before.issued.ptr_eq(&Arc::downgrade(
        &heap.closure_callable(before.closure).unwrap()
    )));
    let ids = host_owner::userdata_local_tokens(&host);
    assert_eq!(ids.len(), locals);
    assert_eq!(ids[&0], userdata);
    assert_eq!(host.resource_count(), if locals == 1 { 2 } else { 3 });
    if locals == 2 {
        assert_ne!(ids[&4], userdata);
        assert!(heap.userdata_alive(ids[&4]));
    }
    println!(
        "frame={:?} roots=({userdata:?}, {:?}) token={:#x} settled queue=0/0 collections=1 userdata_locals={locals}",
        before.frame, before.closure, before.raw
    );
}

#[test]
fn production_invokes_the_exact_rooted_finalizer_once() {
    let program = emit(&Scratch::new(), &fixture());
    let entry = program.script_functions[0].entry_ip as usize;
    let param = program.callable_prototypes[0].parameter_slots[0] as usize;
    let code = decode(&program);
    let producer = issue(&code);
    let call = producer + 4;
    assert_eq!(code[call].op, OpCode::CallValue);
    let (issue_ip, arg_ip, call_ip, resume_ip) = (
        code[producer].ip,
        code[call - 1].ip,
        code[call].ip,
        code[call + 1].ip,
    );
    let stage = code[producer + 1].slot().unwrap() as usize;
    let peer = code
        .iter()
        .position(|i| i.ip >= entry && i.op == OpCode::Call && i.args == [2, 0, 1])
        .unwrap();
    let after_peer = code[peer + 1].ip;
    let mut vm = bind(program);

    pause(&mut vm, issue_ip, 0);
    assert_eq!(vm.stack(), &[Value::Float(0.0)]);
    let root_locals = vm.locals().len();
    let before = snapshot(&mut vm);
    assert_rooted(&mut vm, &before, 1);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, arg_ip, 0);
    assert!(
        matches!(&vm.locals()[stage], Value::Callable(value) if before.issued.ptr_eq(&Arc::downgrade(value)))
    );
    assert!(
        matches!(vm.stack(), [Value::Callable(value)] if before.issued.ptr_eq(&Arc::downgrade(value)))
    );
    assert!(
        host_owner::finalizer_handoff(&vm.host_context()).is_none(),
        "handoff consumed by issuance"
    );
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, call_ip, 0);
    assert!(
        matches!(vm.stack(), [Value::Callable(value), Value::Float(id)] if *id == 0.0 && before.issued.ptr_eq(&Arc::downgrade(value)))
    );
    println!(
        "depth 0, producer {issue_ip:#x} staged exact Arc in local {stage}; CallValue {call_ip:#x} with Float(0)"
    );
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, entry, 1);
    assert_eq!(vm.locals()[root_locals + param], Value::Float(0.0));
    println!("depth 1 at child {entry:#x} with Float(0)");
    assert_rooted(&mut vm, &before, 1);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, after_peer, 1);
    assert_rooted(&mut vm, &before, 2);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, resume_ip, 0);
    assert!(matches!(vm.stack(), [Value::Bytes(bytes)] if bytes.as_slice() == ERR_BYTES));
    println!("depth 0 at root resume {resume_ip:#x} before Stloc: Bytes {ERR_BYTES:?}");
    assert_rooted(&mut vm, &before, 2);
    vm.recharge_fuel(128).unwrap();
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(vm.call_depth(), 0);
    assert!(vm.stack().is_empty());
    assert_rooted(&mut vm, &before, 2);
}

#[test]
fn invocation_seal_refuses_adjacent_source() {
    let source = fs::read_to_string(fixture()).unwrap();
    let scratch = Scratch::new();
    let path = scratch.0.join("refused.lua");
    for (from, to) in [
        ("do do end end", "do end"),
        ("do do end end", "do do do end end end"),
        ("do do end end", "do do end do end end"),
        ("do do end end", "do do local extra = 0 end end"),
        ("do end\ndo do end end", "do do end end\ndo end"),
        ("do do end end\nreturn", "do do end end\nreturn true"),
        ("mt.__gc = check", "mt.__call = check"),
        (
            "mt.__gc = check",
            "mt.__gc = check\n    setmetatable(u, mt)",
        ),
        ("mt.__gc = check", "mt.__gc = check\n    check(u)"),
        ("\nreturn", "\ncheck(u)\nreturn"),
        ("    local mt =", "    local alias = check\n    local mt ="),
        ("t[1] = proxy", "t[1] = u"),
        (
            "do\n    local u = newproxy(true)",
            "local u = newproxy(true)\ndo",
        ),
        (
            "collectgarbage(\"collect\")",
            "collectgarbage(\"collect\")\ncollectgarbage(\"collect\")",
        ),
        ("collectgarbage(\"collect\")", "collectgarbage(mode)"),
        (
            "\ncollectgarbage(",
            "\nlocal collectgarbage = check\ncollectgarbage(",
        ),
    ] {
        let changed = source.replace(from, to);
        assert_ne!(source, changed);
        fs::write(&path, changed).unwrap();
        let result = compile_source_file_with_options(&path, strict_lua_compile_options().unwrap());
        let error = result.err().expect(to);
        assert!(error.to_string().contains("Plan refusal"), "{to}: {error}");
    }
}

pub(super) fn checked_program(program: &Program) -> Program {
    let program = decode_program(&vm::encode_program(program).unwrap()).unwrap();
    validate_program(&program, 0).unwrap();
    program
}

#[test]
fn dispatch_refuses_wrong_id_token_generation_root_and_arc() {
    let program = emit(&Scratch::new(), &fixture());
    let code = decode(&program);
    let index = issue(&code);
    let issue_ip = code[index].ip;
    let other_id = u32::try_from(
        program
            .constants
            .iter()
            .position(|v| *v == Value::Float(1.0))
            .unwrap(),
    )
    .unwrap();
    let mut wrong_id = program.clone();
    wrong_id.code[issue_ip - 4..issue_ip].copy_from_slice(&other_id.to_le_bytes());
    for case in ["id", "token", "generation", "root", "arc"] {
        let artifact = if case == "id" {
            checked_program(&wrong_id)
        } else {
            checked_program(&program)
        };
        let mut vm = bind(artifact);
        pause(&mut vm, issue_ip, 0);
        let before = snapshot(&mut vm);
        let userdata = before.action.userdata;
        let expected = match case {
            "id" => "dispatch requires the handed-off userdata ID".into(),
            "token" => {
                // Keep the original resource open but substitute a different raw binding.
                let mut host = vm.host_context();
                heap::with_heap(&mut host, |heap| {
                    let mt = heap.userdata_metatable(userdata)?.unwrap();
                    let raw = heap.published_token(mt)?;
                    heap.unbind_userdata_token(userdata)?;
                    heap.bind_userdata_token(userdata, raw)
                })
                .unwrap();
                heap::HeapError::TokenMismatch.to_string()
            }
            "generation" => {
                heap::with_heap(&mut vm.host_context(), |heap| {
                    heap.stale_finalizer_closure_root(before.frame, 1);
                    Ok(())
                })
                .unwrap();
                heap::HeapError::StaleHandle.to_string()
            }
            "root" => {
                heap::with_heap(&mut vm.host_context(), |heap| {
                    heap.clear_root(before.frame, 1)
                })
                .unwrap();
                heap::HeapError::Scope("dispatch requires the exact finalizer roots".into())
                    .to_string()
            }
            "arc" => {
                let slot = vm.program().root_callable_bindings[0].local_slot as u8;
                let Value::Callable(original) = &vm.locals()[usize::from(slot)] else {
                    panic!("issued")
                };
                let replacement = Arc::new((**original).clone());
                assert_eq!(replacement.prototype_id, original.prototype_id);
                assert!(!Arc::ptr_eq(&replacement, original));
                vm.set_local(slot, Value::Callable(replacement)).unwrap();
                "userdata finalizer requires the VM-issued zero-capture function".into()
            }
            _ => unreachable!(),
        };
        let observe = |vm: &mut Vm| {
            let mut host = vm.host_context();
            assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
            assert_eq!(
                heap::pending_finalizer_published_count(&mut host).unwrap(),
                0
            );
            assert!(heap::saved_tail_state(&mut host).unwrap().is_none());
            assert_eq!(
                host_owner::finalizer_handoff(&host),
                Some((before.action, before.frame))
            );
            assert_eq!(host_owner::userdata_local_tokens(&host).len(), 1);
            let graph = host.scope_state::<heap::LuaHeap>().unwrap();
            assert!(graph.slot_finalizer_settled(userdata).unwrap());
            assert!(before.issued.ptr_eq(&Arc::downgrade(
                &graph.closure_callable(before.closure).unwrap()
            )));
            let stats = graph.stats();
            let raw = graph.published_userdata_token(userdata).unwrap();
            let first = heap::rooted_userdata(&mut host, before.frame, 0).unwrap();
            let second = heap::rooted_closure(&mut host, before.frame, 1).unwrap();
            (stats, raw, first, second, host.resource_count())
        };
        let corrupted = observe(&mut vm);
        vm.recharge_fuel(64).unwrap();
        assert!(
            matches!(vm.run(), Err(VmError::HostError(actual)) if actual == expected),
            "{case}: expected {expected}"
        );
        assert_eq!(vm.call_depth(), 0);
        assert_eq!(
            observe(&mut vm),
            corrupted,
            "{case}: refusal changed owner state"
        );
        println!("{case}: {expected}; handoff unchanged");
    }
}

#[test]
fn dispatch_refuses_missing_repeated_and_bypassed_issuance() {
    let program = emit(&Scratch::new(), &fixture());
    let code = decode(&program);
    let producer = issue(&code);
    let issue_ip = code[producer].ip;
    let call_ip = code[producer + 4].ip;
    let entry = program.script_functions[0].entry_ip as usize;
    let ret = entry - 1;
    assert_eq!(program.code[ret], OpCode::Ret as u8);

    // Omit the producer, leaving its numeric operand for the staged callee.
    let mut missing = program.clone();
    missing.code[issue_ip..code[producer + 1].ip].fill(OpCode::Nop as u8);
    let mut vm = bind(checked_program(&missing));
    pause(&mut vm, issue_ip, 0);
    let before = snapshot(&mut vm);
    vm.recharge_fuel(64).unwrap();
    assert!(matches!(vm.run(), Err(VmError::InvalidCallable)));
    assert_eq!(vm.call_depth(), 0);
    assert_eq!(
        host_owner::finalizer_handoff(&vm.host_context()),
        Some((before.action, before.frame))
    );
    assert_rooted(&mut vm, &before, 1);
    println!("missing issuance: Core InvalidCallable, no child effects");

    // Both jumping over CallValue and substituting the lexical root instead
    // of the staged value must fail closed at issuance.
    for lexical in [false, true] {
        let mut bypassed = program.clone();
        if lexical {
            bypassed.code[code[producer + 2].ip + 1] =
                program.root_callable_bindings[0].local_slot as u8;
        } else {
            bypassed.code[call_ip..call_ip + 2].fill(OpCode::Nop as u8);
        }
        let mut vm = bind(checked_program(&bypassed));
        pause(&mut vm, issue_ip, 0);
        let before = snapshot(&mut vm);
        vm.recharge_fuel(64).unwrap();
        assert!(
            matches!(vm.run(), Err(VmError::HostError(message)) if message == "dispatch requires the staged rooted CallValue")
        );
        assert_eq!(vm.call_depth(), 0);
        assert_eq!(
            host_owner::finalizer_handoff(&vm.host_context()),
            Some((before.action, before.frame))
        );
        assert_rooted(&mut vm, &before, 1);
        println!("bypassed dispatch (lexical={lexical}): staged CallValue check, no child effects");
    }

    // The first producer and child run normally. A second producer at the
    // root exit must fault without dispatching or modifying the handoff roots.
    let mut repeated = program.clone();
    let extra = &program.code[code[producer - 1].ip..code[producer + 1].ip];
    let delta = extra.len() as u32;
    repeated.code.splice(ret..ret, extra.iter().copied());
    repeated.debug = None;
    repeated.script_functions[0].entry_ip += delta;
    repeated.script_functions[0].end_ip += delta;
    for region in &mut repeated.function_regions {
        if region.start_ip as usize >= entry {
            region.start_ip += delta;
        }
        if region.end_ip as usize >= entry {
            region.end_ip += delta;
        }
    }
    let mut vm = bind(checked_program(&repeated));
    pause(&mut vm, issue_ip, 0);
    let before = snapshot(&mut vm);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, ret + (issue_ip - code[producer - 1].ip), 0);
    assert_rooted(&mut vm, &before, 2);
    vm.recharge_fuel(64).unwrap();
    assert!(
        matches!(vm.run(), Err(VmError::HostError(message)) if message == "finalizer dispatch already issued")
    );
    assert_eq!(vm.call_depth(), 0);
    assert_rooted(&mut vm, &before, 2);
    println!("repeated issuance: DispatchIssued refusal after exactly one real child");
}
