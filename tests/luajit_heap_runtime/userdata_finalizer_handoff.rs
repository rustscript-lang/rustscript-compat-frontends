use super::float_producer::decode;
use super::*;
use crate::{heap, host_owner};
use std::sync::Arc;
use vm::{BuiltinFunction, CallableValue, JitConfig, OpCode, VmYieldReason};

const FINISH: &str = "lua_internal::finish_finalizer_handoff";

pub(super) fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-userdata/finalizer-handoff.lua")
}

#[test]
fn cli_halts_after_finalizer_handoff() {
    let output = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(fixture())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stderr, b"");
    assert_eq!(output.stdout, b"vm halted\nstack: []\n");
}

fn finish_ip(program: &Program) -> usize {
    let code = decode(program);
    let [call] = code
        .iter()
        .filter(|i| i.op == OpCode::Call && i.args == [7, 0, 1])
        .collect::<Vec<_>>()[..]
    else {
        panic!("exactly one handoff call")
    };
    call.ip
}

#[test]
fn handoff_vmbc_appends_one_exact_call_after_publication_assertion() {
    let program = emit(&Scratch::new(), &fixture());
    let published = emit(
        &Scratch::new(),
        &super::userdata_finalizer_publish::fixture(),
    );
    assert_eq!(program.imports.len(), 8);
    assert_eq!(&program.imports[..7], published.imports.as_slice());
    assert_eq!(
        &program.host_import_schemas()[..7],
        published.host_import_schemas()
    );
    let import = &program.imports[7];
    assert_eq!(
        (import.name.as_str(), import.arity, import.return_type),
        (FINISH, 1, ValueType::Null)
    );
    let schema = program.host_import_schemas()[7].as_ref().unwrap();
    assert_eq!(schema.name, FINISH);
    assert_eq!(
        schema.fingerprint,
        crate::host_owner::catalog().unwrap().fingerprint()
    );
    assert_eq!(schema.return_type, HostTypeSchema::Null);
    let [id] = schema.params.as_slice() else {
        panic!("one id")
    };
    assert_eq!(
        (id.name.as_str(), &id.schema, id.passing),
        ("id", &HostTypeSchema::Float, HostParamPassing::Value)
    );

    assert_eq!(
        program.root_callable_bindings,
        published.root_callable_bindings
    );
    assert_eq!(program.callable_prototypes, published.callable_prototypes);
    let [child] = program.script_functions.as_slice() else {
        panic!("one child")
    };
    let entry = child.entry_ip as usize;
    let old_entry = published.script_functions[0].entry_ip as usize;
    let code = decode(&program);
    let root = &code[..code.partition_point(|i| i.ip < entry)];
    let old_code = decode(&published);
    let old_root = &old_code[..old_code.partition_point(|i| i.ip < old_entry)];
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
            &[7, 0, 1]
        ]
    );
    let [prefix @ .., arg, finish, ignored, clear, clear_slot, ret] = root else {
        panic!("handoff tail")
    };
    assert_eq!(finish.ip, finish_ip(&program));
    assert_eq!(
        [
            arg.op,
            finish.op,
            ignored.op,
            clear.op,
            clear_slot.op,
            ret.op
        ],
        [
            OpCode::Ldc,
            OpCode::Call,
            OpCode::Stloc,
            OpCode::Ldc,
            OpCode::Stloc,
            OpCode::Ret
        ]
    );
    assert_eq!(program.constants[arg.addr()], Value::Float(0.0));
    // The count assertion and its local retirement are byte-for-byte the
    // publication root up to Ret. The marker only inserts the new call.
    assert_eq!(old_root.len(), prefix.len() + 1);
    assert_eq!(
        &program.code[..arg.ip],
        &published.code[..old_root.last().unwrap().ip]
    );
    let install = root
        .iter()
        .position(|i| i.op == OpCode::Call && i.args == [5, 0, 3])
        .unwrap();
    assert_eq!(ignored.slot(), root[install + 1].slot());
    assert_eq!(clear_slot.slot(), ignored.slot());
    assert_eq!(program.constants[clear.addr()], Value::Null);
    let body = &code[root.len()..];
    let old_body = &old_code[old_root.len()..];
    assert_eq!(body.len(), old_body.len());
    for (actual, before) in body.iter().zip(old_body) {
        assert_eq!(actual.op, before.op);
        if actual.op == OpCode::Ldc {
            assert_eq!(
                program.constants[actual.addr()],
                published.constants[before.addr()]
            );
        } else {
            assert_eq!(actual.args, before.args);
        }
    }
}

fn bind(program: Program) -> Vm {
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
    vm
}

fn pause_at(vm: &mut Vm, ip: usize) {
    vm.set_fuel_check_interval(1).unwrap();
    vm.set_fuel(1);
    for _ in 0..128 {
        assert_eq!(vm.run().unwrap(), VmStatus::Yielded);
        assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
        assert_eq!(vm.call_depth(), 0, "child entered");
        if vm.ip() == ip {
            return;
        }
        vm.recharge_fuel(1).unwrap();
    }
    panic!("no fuel yield at IP {ip}");
}

struct Published {
    userdata: heap::UserdataRef,
    raw: u64,
    metatable: heap::TableRef,
    closure: heap::ClosureRef,
    issued: std::sync::Weak<CallableValue>,
}

fn assert_parked(vm: &mut Vm) -> Published {
    let hidden = vm.program().root_callable_bindings[0].local_slot as usize;
    let Value::Callable(issued) = &vm.locals()[hidden] else {
        panic!("VM-issued callable")
    };
    let issued = Arc::downgrade(issued);
    let mut host = vm.host_context();
    let tail = heap::saved_tail_state(&mut host)
        .unwrap()
        .expect("parked tail");
    assert_eq!(
        (tail.phase, tail.cursor, tail.live_roots),
        (heap::SavedTailPhase::Release, 0, 0)
    );
    assert!(host_owner::finalizer_handoff(&host).is_none());
    assert_eq!(host.resource_count(), 2);
    let ids = host_owner::userdata_local_tokens(&host);
    assert_eq!(ids.len(), 1, "child did not allocate peer");
    let userdata = ids[&0];
    let heap = host.scope_state::<heap::LuaHeap>().unwrap();
    assert_eq!(heap.stats().collections, 0);
    assert!(heap.current_frame().is_none());
    assert!(heap.slot_pending_finalizer(userdata).unwrap());
    assert!(!heap.slot_finalizer_settled(userdata).unwrap());
    let raw = heap.published_userdata_token(userdata).unwrap();
    assert_eq!(
        heap.pending_finalizer_records(),
        [(raw, userdata.slot(), userdata.generation())]
    );
    let metatable = heap.userdata_metatable(userdata).unwrap().unwrap();
    let closure = heap.named_closure_edge(metatable, "__gc").unwrap();
    assert!(issued.ptr_eq(&Arc::downgrade(&heap.closure_callable(closure).unwrap())));
    assert_eq!(
        heap::borrow_published_userdata(&host, userdata).unwrap(),
        userdata
    );
    assert_eq!(
        heap::pending_finalizer_published_count(&mut host).unwrap(),
        1
    );
    println!(
        "before: {tail:?}, queue=1/1, collections=0, no frame, userdata={userdata:?}, token={raw:#x}, closure={closure:?}"
    );
    Published {
        userdata,
        raw,
        metatable,
        closure,
        issued,
    }
}

fn assert_handed_off(vm: &mut Vm, before: Published) {
    assert_eq!(vm.call_depth(), 0);
    assert!(vm.stack().is_empty());
    let mut host = vm.host_context();
    assert!(
        heap::saved_tail_state(&mut host).unwrap().is_none(),
        "saved sweep completed"
    );
    assert!(heap::saved_mark_query(&host).is_none());
    assert_eq!(
        heap::pending_finalizer_count(&mut host).unwrap(),
        0,
        "published action was taken"
    );
    assert_eq!(
        heap::pending_finalizer_published_count(&mut host).unwrap(),
        0
    );
    let ids = host_owner::userdata_local_tokens(&host);
    assert_eq!(ids.len(), 1, "child did not allocate peer");
    assert_eq!(ids[&0], before.userdata);
    assert_eq!(host.resource_count(), 2);
    let heap = host.scope_state::<heap::LuaHeap>().unwrap();
    assert_eq!(heap.stats().collections, 1);
    assert_eq!(
        heap.scan_meter().pending_finalizer_scan_slots,
        1,
        "no second selection"
    );
    assert!(!heap.slot_pending_finalizer(before.userdata).unwrap());
    assert!(heap.slot_finalizer_settled(before.userdata).unwrap());
    assert_eq!(
        heap.published_userdata_token(before.userdata).unwrap(),
        before.raw
    );
    assert_eq!(
        heap::borrow_published_userdata(&host, before.userdata).unwrap(),
        before.userdata
    );
    assert_eq!(
        heap.userdata_metatable(before.userdata).unwrap(),
        Some(before.metatable)
    );
    assert!(heap.alive(before.metatable));
    assert_eq!(
        heap.named_closure_edge(before.metatable, "__gc").unwrap(),
        before.closure
    );
    assert!(before.issued.ptr_eq(&Arc::downgrade(
        &heap.closure_callable(before.closure).unwrap()
    )));
    let frame = heap.current_frame().expect("owner root frame");
    assert_eq!(
        heap::rooted_userdata(&mut host, frame, 0).unwrap(),
        Some(before.userdata)
    );
    assert_eq!(
        heap::rooted_closure(&mut host, frame, 1).unwrap(),
        Some(before.closure)
    );
    let stats = host.scope_state::<heap::LuaHeap>().unwrap().stats();
    assert_eq!((stats.root_slots, stats.live_roots), (2, 2));
    assert_eq!(
        host_owner::finalizer_handoff(&host),
        Some((
            heap::TakenPendingFinalizer {
                userdata: before.userdata,
                action: heap::PendingFinalizerAction::Closure(before.closure),
                roots_written: 2,
            },
            frame
        ))
    );
    println!(
        "after: queue=0/0, collections=1, no tail, settled userdata and exact closure rooted in {frame:?}, depth=0, no child allocation"
    );
}

#[test]
fn production_hands_off_one_finalizer_without_callback() {
    let program = emit(&Scratch::new(), &fixture());
    let ip = finish_ip(&program);
    let mut vm = bind(program);
    pause_at(&mut vm, ip);
    assert_eq!(vm.stack(), &[Value::Float(0.0)]);
    let before = assert_parked(&mut vm);
    // Also check each resumed instruction boundary for a child frame.
    for _ in 0..32 {
        vm.recharge_fuel(1).unwrap();
        let status = vm.run().unwrap_or_else(|error| {
            let mut host = vm.host_context();
            let tail = heap::saved_tail_state(&mut host).unwrap();
            let pending = heap::pending_finalizer_count(&mut host).unwrap();
            let published = heap::pending_finalizer_published_count(&mut host).unwrap();
            let heap = host.scope_state::<heap::LuaHeap>().unwrap();
            panic!("handoff fault: {error:?}, tail={tail:?}, queue={pending}/{published}, collections={}, frame={:?}, roots={}, stored={:?}", heap.stats().collections, heap.current_frame(), heap.stats().live_roots, host_owner::finalizer_handoff(&host));
        });
        assert_eq!(vm.call_depth(), 0, "child entered");
        if status == VmStatus::Halted {
            assert_handed_off(&mut vm, before);
            return;
        }
        assert_eq!(status, VmStatus::Yielded);
        assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
    }
    panic!("no Halt after handoff");
}

fn roundtrip(program: &Program) -> Program {
    let program = decode_program(&vm::encode_program(program).unwrap()).unwrap();
    validate_program(&program, 0).unwrap();
    program
}

#[test]
fn forged_count_and_wrong_id_do_not_consume_a_publication() {
    let program = emit(&Scratch::new(), &fixture());
    let ip = finish_ip(&program);
    let code = decode(&program);
    let collect = code
        .iter()
        .position(|i| i.op == OpCode::Call && i.args == [6, 0, 1])
        .unwrap();
    let start = code[collect - 1].ip;
    let end = code[collect + 1].ip;
    let one = u32::try_from(
        program
            .constants
            .iter()
            .position(|v| *v == Value::Float(1.0))
            .unwrap(),
    )
    .unwrap();
    let mut forged = program.clone();
    forged.code[start + 1..start + 5].copy_from_slice(&one.to_le_bytes());
    forged.code[start + 5..end].fill(OpCode::Nop as u8);
    let mut wrong_id = program;
    wrong_id.code[ip - 4..ip].copy_from_slice(&one.to_le_bytes());
    for (program, parked) in [(forged, false), (wrong_id, true)] {
        let mut vm = bind(roundtrip(&program));
        pause_at(&mut vm, ip);
        assert_eq!(vm.stack(), &[Value::Float(if parked { 1.0 } else { 0.0 })]);
        assert!(
            heap::saved_tail_state(&mut vm.host_context())
                .unwrap()
                .is_some()
                == parked
        );
        vm.recharge_fuel(32).unwrap();
        assert!(
            matches!(vm.run(), Err(VmError::HostError(message)) if message == "handoff requires a matching publication")
        );
        if parked {
            assert_parked(&mut vm);
        } else {
            let mut host = vm.host_context();
            assert!(heap::saved_tail_state(&mut host).unwrap().is_none());
            assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
            let heap = host.scope_state::<heap::LuaHeap>().unwrap();
            assert!(heap.current_frame().is_none());
            assert_eq!(heap.stats().collections, 0);
            assert!(host_owner::finalizer_handoff(&host).is_none());
        }
    }
}

#[test]
fn callback_control_enters_the_child_and_allocates_its_peer() {
    let mut program = emit(&Scratch::new(), &fixture());
    let ip = finish_ip(&program);
    let hidden = u8::try_from(program.root_callable_bindings[0].local_slot).unwrap();
    let entry = program.script_functions[0].entry_ip as usize;
    let ret = entry - 1;
    assert_eq!(program.code[ret], OpCode::Ret as u8);
    let mut callback = vec![OpCode::Ldloc as u8, hidden];
    callback.extend_from_slice(&program.code[ip - 5..ip]);
    callback.extend([OpCode::CallValue as u8, 1, OpCode::Pop as u8]);
    let delta = u32::try_from(callback.len()).unwrap();
    // Mutate only the root terminal path after the real handoff. Relocate
    // the unchanged child and strip positional debug metadata.
    program.code.splice(ret..ret, callback);
    program.debug = None;
    program.script_functions[0].entry_ip += delta;
    program.script_functions[0].end_ip += delta;
    for region in &mut program.function_regions {
        if region.start_ip as usize >= entry {
            region.start_ip += delta;
        }
        if region.end_ip as usize >= entry {
            region.end_ip += delta;
        }
    }
    let entry = program.script_functions[0].entry_ip as usize;
    let code = decode(&program);
    let peer_alloc = code
        .iter()
        .find(|i| i.ip >= entry && i.op == OpCode::Call && i.args == [2, 0, 1])
        .unwrap();
    let after_alloc = peer_alloc.ip + 1 + peer_alloc.args.len();
    let mut vm = bind(roundtrip(&program));
    pause_at(&mut vm, ip);
    assert_parked(&mut vm);
    let mut saw_entry = false;
    for _ in 0..64 {
        vm.recharge_fuel(1).unwrap();
        assert_eq!(vm.run().unwrap(), VmStatus::Yielded);
        assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
        if vm.ip() == entry {
            assert_eq!(vm.call_depth(), 1);
            saw_entry = true;
        }
        if vm.ip() == after_alloc {
            assert!(saw_entry);
            assert_eq!(vm.call_depth(), 1);
            assert_eq!(
                host_owner::userdata_local_tokens(&vm.host_context()).len(),
                2
            );
            println!("callback control: real child entry at depth 1 and peer allocation");
            return;
        }
    }
    panic!("callback control did not reach the peer allocation");
}

#[test]
fn handoff_seal_refuses_adjacent_source() {
    let source = fs::read_to_string(fixture()).unwrap();
    let scratch = Scratch::new();
    let path = scratch.0.join("refused.lua");
    for (from, to) in [
        ("do end\nreturn", "do local extra = 0 end\nreturn"),
        ("do end\nreturn", "do end\ndo end\nreturn"),
        ("do end\nreturn", "assert(true)\nreturn"),
        ("do end\nreturn", "do end\nreturn true"),
        (
            "collectgarbage(\"collect\")\ndo end",
            "do end\ncollectgarbage(\"collect\")",
        ),
        (
            "collectgarbage(\"collect\")",
            "collectgarbage(\"collect\")\ncollectgarbage(\"collect\")",
        ),
        ("collectgarbage(\"collect\")", "collectgarbage(u)"),
        (
            "\ncollectgarbage(",
            "\nlocal collectgarbage = check\ncollectgarbage(",
        ),
        ("    local mt =", "    local alias = u\n    local mt ="),
        ("    mt.__gc = check", "    mt.__gc = check\n    check(u)"),
        (
            "    mt.__gc = check",
            "    mt.__gc = check\n    setmetatable(u, mt)",
        ),
        ("    mt.__gc = check\n", ""),
        ("mt.__gc", "mt.__call"),
        ("t[1] = proxy", "t[1] = u"),
        (
            "do\n    local u = newproxy(true)",
            "local u = newproxy(true)\ndo",
        ),
    ] {
        let changed = source.replace(from, to);
        assert_ne!(source, changed);
        fs::write(&path, changed).unwrap();
        let error = compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
            .err()
            .expect(to);
        assert!(error.to_string().contains("Plan refusal"), "{to}: {error}");
    }
}
