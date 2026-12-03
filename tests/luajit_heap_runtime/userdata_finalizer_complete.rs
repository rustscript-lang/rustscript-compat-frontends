use super::float_producer::{Insn, decode};
use super::userdata_finalizer_invoke::{
    assert_rooted, bind, checked_program, pause, snapshot, without_local_clears,
};
use super::*;
use crate::{heap, host_owner};
use std::sync::Arc;
use vm::{BuiltinFunction, HostContext, OpCode, ResourceHandle};

const COMPLETE: &str = "lua_internal::complete_rooted_finalizer";
pub(super) const ERR_BYTES: &[u8] = &[1, 2, 2, 0, 0, 255];

pub(super) fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-userdata/finalizer-complete.lua")
}

pub(super) fn exact_call(code: &[Insn<'_>], operands: [u8; 3]) -> usize {
    let [index] = code
        .iter()
        .enumerate()
        .filter_map(|(i, insn)| (insn.op == OpCode::Call && insn.args == operands).then_some(i))
        .collect::<Vec<_>>()[..]
    else {
        panic!("one Call {operands:?}")
    };
    index
}

pub(super) fn named_call(program: &Program, code: &[Insn<'_>], name: &str, arity: u8) -> usize {
    let index = program
        .imports
        .iter()
        .position(|import| import.name == name)
        .unwrap();
    assert_eq!(program.imports[index].arity, arity);
    let [lo, hi] = u16::try_from(index).unwrap().to_le_bytes();
    exact_call(code, [lo, hi, arity])
}

pub(super) fn ordinary_child_table(program: &Program, child: &[Insn<'_>]) -> usize {
    let allocation = named_call(program, child, FIRST_IMPORT, 0);
    assert!(
        !child
            .iter()
            .filter(|insn| insn.op == OpCode::Call)
            .any(|insn| {
                let index = u16::from_le_bytes(insn.args[..2].try_into().unwrap());
                index == BuiltinFunction::ArrayNew.call_index()
                    || program
                        .imports
                        .get(usize::from(index))
                        .is_some_and(|import| import.name == "lua_internal::new_table_at_safepoint")
            })
    );
    allocation
}

pub(super) fn returned_table(vm: &mut Vm) -> (heap::TableRef, ResourceHandle) {
    let [carrier] = vm.stack() else {
        panic!("only the constructor result")
    };
    let carrier = carrier.clone();
    let host = vm.host_context();
    let graph = host.scope_state::<heap::LuaHeap>().unwrap();
    let heap::GuestClass::Table(table) = graph.guest_class(&carrier) else {
        panic!("child table carrier")
    };
    let token = ResourceHandle::from_raw(graph.published_token(table).unwrap()).unwrap();
    assert_table_token(&host, table, token);
    (table, token)
}

pub(super) fn assert_table_token(
    host: &HostContext<'_>,
    table: heap::TableRef,
    token: ResourceHandle,
) {
    let graph = host.scope_state::<heap::LuaHeap>().unwrap();
    assert_eq!(
        ResourceHandle::from_raw(graph.published_token(table).unwrap()).unwrap(),
        token
    );
    let borrowed = host
        .borrow_resource_with_key::<heap::LuaTableResource>(token, &heap::LuaTableResource::key())
        .unwrap();
    assert_eq!(borrowed.get().table(), table);
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct IdleGc {
    pub stats: heap::HeapStats,
    pub scan: heap::ScanMeter,
    pub scheduler: heap::SchedulerState,
    pub bracket_open: bool,
    pub resources: usize,
}

pub(super) fn observe_idle_gc(vm: &mut Vm) -> IdleGc {
    let mut host = vm.host_context();
    assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 0);
    assert_eq!(
        heap::pending_finalizer_published_count(&mut host).unwrap(),
        0
    );
    assert!(heap::saved_mark_query(&host).is_none());
    assert!(heap::saved_tail_state(&mut host).unwrap().is_none());
    let graph = host.scope_state::<heap::LuaHeap>().unwrap();
    IdleGc {
        stats: graph.stats(),
        scan: graph.scan_meter(),
        scheduler: graph.scheduler_state(),
        bracket_open: graph.scheduler_finalizer_open(),
        resources: host.resource_count(),
    }
}

pub(super) fn state(vm: &mut Vm) -> Option<&'static str> {
    host_owner::finalizer_completion_state(&vm.host_context())
}

#[test]
fn cli_halts_after_sealed_completion() {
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
    println!(
        "CLI exit=0 stderr={:?} stdout={:?}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn completion_vmbc_consumes_the_callvalue_result() {
    let program = emit(&Scratch::new(), &fixture());
    let invoke = emit(
        &Scratch::new(),
        &super::userdata_finalizer_invoke::fixture(),
    );
    assert_eq!(program.imports.len(), 10);
    assert_eq!(&program.imports[..9], invoke.imports.as_slice());
    assert_eq!(
        &program.host_import_schemas()[..9],
        invoke.host_import_schemas()
    );
    let import = &program.imports[9];
    assert_eq!(
        (import.name.as_str(), import.arity, import.return_type),
        (COMPLETE, 2, ValueType::Null)
    );
    let schema = program.host_import_schemas()[9].as_ref().unwrap();
    assert_eq!(schema.name, COMPLETE);
    assert_eq!(
        schema.fingerprint,
        host_owner::catalog().unwrap().fingerprint()
    );
    assert_eq!(schema.return_type, HostTypeSchema::Null);
    assert_eq!(
        schema
            .params
            .iter()
            .map(|p| (p.name.as_str(), &p.schema, p.passing))
            .collect::<Vec<_>>(),
        [
            ("id", &HostTypeSchema::Float, HostParamPassing::Value),
            ("result", &HostTypeSchema::Bytes, HostParamPassing::Value),
        ]
    );
    let [child] = program.script_functions.as_slice() else {
        panic!("one child")
    };
    let code = decode(&program);
    let (root, child_code) =
        code.split_at(code.partition_point(|i| i.ip < child.entry_ip as usize));
    ordinary_child_table(&program, child_code);
    let old = decode(&invoke);
    let (old_root, old_child) =
        old.split_at(old.partition_point(|i| i.ip < invoke.script_functions[0].entry_ip as usize));
    assert_eq!(code.iter().filter(|i| i.op == OpCode::CallValue).count(), 1);
    let root = without_local_clears(root, &program);
    let old_root = without_local_clears(old_root, &invoke);
    let child_code = without_local_clears(child_code, &program);
    let old_child = without_local_clears(old_child, &invoke);
    let exit = root.len() - 5;
    assert_eq!(old_root.last().unwrap().op, OpCode::Ret);
    assert_eq!(exit, old_root.len() - 1);
    // The previous artifact discards the value here; retaining it is the
    // one intentional change to the old prefix's dataflow.
    assert_eq!(old_root[exit - 1].op, OpCode::Stloc);
    let [call_value, result, id, load, consume, discard, ret] = &root[exit - 2..] else {
        panic!("completion tail")
    };
    assert_eq!(
        [
            call_value.op,
            result.op,
            id.op,
            load.op,
            consume.op,
            discard.op,
            ret.op
        ],
        [
            OpCode::CallValue,
            OpCode::Stloc,
            OpCode::Ldc,
            OpCode::Ldloc,
            OpCode::Call,
            OpCode::Stloc,
            OpCode::Ret
        ]
    );
    assert_eq!(call_value.args, [1]);
    assert_eq!(program.constants[id.addr()], Value::Float(0.0));
    assert_eq!(result.slot(), load.slot());
    assert_eq!(consume.args, [9, 0, 2]);

    // Making the result live inserts one physical local ahead of the old
    // shared slots. Check the single relocation against the callable metadata
    // and apply it only to local operands, never to calls or constants.
    let result_slot = u16::from(result.slot().unwrap());
    let relocate = |slot| slot + u16::from(slot >= result_slot);
    let [old_binding] = invoke.root_callable_bindings.as_slice() else {
        panic!("one prior binding")
    };
    let mut binding = old_binding.clone();
    binding.local_slot = relocate(binding.local_slot);
    assert_eq!(program.root_callable_bindings, [binding]);
    let [old_prototype] = invoke.callable_prototypes.as_slice() else {
        panic!("one prior prototype")
    };
    let mut prototype = old_prototype.clone();
    assert!(prototype.capture_source_slots.is_empty() && prototype.capture_slots.is_empty());
    prototype.frame_local_count += 1;
    prototype
        .parameter_slots
        .iter_mut()
        .for_each(|slot| *slot = relocate(*slot));
    prototype.self_slot = prototype.self_slot.map(relocate);
    assert_eq!(program.callable_prototypes, [prototype]);
    assert_eq!(child_code.len(), old_child.len());
    for (actual, prior) in root[..exit - 1]
        .iter()
        .zip(&old_root[..exit - 1])
        .chain(child_code.iter().zip(&old_child))
    {
        assert_eq!(actual.op, prior.op);
        match actual.op {
            OpCode::Ldc => assert_eq!(
                program.constants[actual.addr()],
                invoke.constants[prior.addr()]
            ),
            OpCode::Ldloc | OpCode::Stloc => assert_eq!(
                actual.slot().map(u16::from),
                prior.slot().map(u16::from).map(relocate),
                "local operand at {:#x} (invoke {:#x})",
                actual.ip,
                prior.ip,
            ),
            _ => assert_eq!(actual.args, prior.args),
        }
    }
    println!(
        "VMBC v13 flags=0 imports=10 fingerprint={:#x} CallValue={:#x} result_slot={} completion={:#x} Null store={:#x}",
        schema.fingerprint.as_u64(),
        call_value.ip,
        result.slot().unwrap(),
        consume.ip,
        discard.ip
    );
}

#[test]
fn production_records_one_sealed_completion() {
    let program = emit(&Scratch::new(), &fixture());
    let entry = program.script_functions[0].entry_ip as usize;
    let param = program.callable_prototypes[0].parameter_slots[0] as usize;
    let code = decode(&program);
    let (root, child) = code.split_at(code.partition_point(|i| i.ip < entry));
    let producer = named_call(&program, root, "lua_internal::issue_rooted_finalizer", 1);
    let complete = named_call(&program, root, COMPLETE, 2);
    let table_return = child[ordinary_child_table(&program, child) + 1].ip;
    let child_ret = child.last().unwrap();
    assert_eq!(child_ret.op, OpCode::Ret);
    let child_ret = child_ret.ip;
    let (issue, dispatch, resume, finish, after) = (
        code[producer].ip,
        code[producer + 4].ip,
        code[producer + 5].ip,
        code[complete].ip,
        code[complete + 1].ip,
    );
    assert_eq!(root[producer + 4].op, OpCode::CallValue);
    assert_eq!(root[producer + 5].op, OpCode::Stloc);
    assert_eq!(root[complete - 1].op, OpCode::Ldloc);
    let result_slot = usize::from(root[complete - 1].slot().unwrap());
    assert_eq!(root[producer + 5].slot(), root[complete - 1].slot());
    let after_peer =
        child[named_call(&program, child, "lua_internal::alloc_userdata_local", 1) + 1].ip;
    let staged = code[producer + 1].slot().unwrap() as usize;
    let mut vm = bind(program);
    pause(&mut vm, issue, 0);
    let before = snapshot(&mut vm);
    let root_locals = vm.locals().len();
    assert_eq!(state(&mut vm), None);
    assert_rooted(&mut vm, &before, 1);
    let outer = observe_idle_gc(&mut vm);
    assert!(!outer.bracket_open);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, dispatch, 0);
    assert_eq!(state(&mut vm), Some("CompletionIssued"));
    let [Value::Callable(callee), Value::Float(0.0)] = vm.stack() else {
        panic!("staged dispatch")
    };
    assert!(before.issued.ptr_eq(&Arc::downgrade(callee)));
    assert!(matches!(&vm.locals()[staged], Value::Callable(value) if Arc::ptr_eq(callee, value)));
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, entry, 1);
    assert_eq!(vm.locals()[root_locals + param], Value::Float(0.0));
    assert_rooted(&mut vm, &before, 1);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, table_return, 1);
    let (table, token) = returned_table(&mut vm);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, after_peer, 1);
    assert_rooted(&mut vm, &before, 2);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, child_ret, 1);
    assert!(matches!(vm.stack(), [Value::Bytes(bytes)] if bytes.as_slice() == ERR_BYTES));
    assert_table_token(&vm.host_context(), table, token);
    let before_ret = observe_idle_gc(&mut vm);
    assert!(before_ret.bracket_open && before_ret.scheduler.stopped());
    assert_eq!(before_ret.scan, outer.scan);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, resume, 0);
    assert!(matches!(vm.stack(), [Value::Bytes(bytes)] if bytes.as_slice() == ERR_BYTES));
    assert_eq!(state(&mut vm), Some("CompletionIssued"));
    assert_table_token(&vm.host_context(), table, token);
    assert_eq!(
        observe_idle_gc(&mut vm),
        before_ret,
        "child return did not collect"
    );
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, finish, 0);
    assert!(
        matches!(vm.stack(), [Value::Float(0.0), Value::Bytes(bytes)] if bytes.as_slice() == ERR_BYTES)
    );
    assert_rooted(&mut vm, &before, 2);
    assert_eq!(&vm.locals()[result_slot], &vm.stack()[1]);
    assert_table_token(&vm.host_context(), table, token);
    assert_eq!(observe_idle_gc(&mut vm), before_ret);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, after, 0);
    assert_eq!(state(&mut vm), Some("Completed"));
    assert_eq!(vm.stack(), &[Value::Null]);
    assert_table_token(&vm.host_context(), table, token);
    assert_rooted(&mut vm, &before, 2);
    let completed = observe_idle_gc(&mut vm);
    assert!(!completed.bracket_open);
    assert_eq!(
        completed.scheduler,
        heap::SchedulerState {
            threshold: outer.scheduler.threshold,
            ..before_ret.scheduler
        }
    );
    assert_eq!(
        completed.stats, before_ret.stats,
        "completion did not collect"
    );
    assert_eq!(completed.scan, before_ret.scan);
    assert_eq!(completed.resources, before_ret.resources);
    vm.recharge_fuel(128).unwrap();
    assert_eq!(
        host_owner::Collection::run_vm(&mut vm, None).unwrap(),
        VmStatus::Halted
    );
    assert_eq!(vm.call_depth(), 0);
    assert!(vm.stack().is_empty());
    assert_eq!(state(&mut vm), Some("Completed"));
    assert_rooted(&mut vm, &before, 2);
    assert_table_token(&vm.host_context(), table, token);
    assert_eq!(observe_idle_gc(&mut vm), completed, "Halt did not collect");
    println!(
        "child entry={entry:#x} table={table:?}/{token:?} Ret={child_ret:#x}; root Bytes {ERR_BYTES:?} at {resume:#x}, completion={finish:#x}, collections={} through Halt",
        completed.stats.collections
    );
}

#[test]
fn production_callback_stop_and_restart_restore_outer_threshold() {
    let source = fs::read_to_string(fixture()).unwrap();
    let baseline = vm::compile_source_file_with_options(
        &fixture(),
        pd_vm_compat_frontends::strict_lua_compile_options().unwrap(),
    )
    .unwrap()
    .program;
    for option in ["stop", "restart"] {
        let scratch = Scratch::new();
        let path = scratch.0.join("finalizer.lua");
        let terminal = r#"error("\000\255", 0)"#;
        let variant = source.replacen(
            terminal,
            &format!("collectgarbage('{option}')\n        {terminal}"),
            1,
        );
        assert_ne!(variant, source);
        fs::write(&path, variant).unwrap();
        let program = vm::compile_source_file_with_options(
            &path,
            pd_vm_compat_frontends::strict_lua_compile_options().unwrap(),
        )
        .unwrap()
        .program;
        validate_program(&program, 0).unwrap();
        let entry = program.script_functions[0].entry_ip as usize;
        let param = program.callable_prototypes[0].parameter_slots[0] as usize;
        let code = decode(&program);
        let (root, child) = code.split_at(code.partition_point(|i| i.ip < entry));
        let issue = root[named_call(&program, root, "lua_internal::issue_rooted_finalizer", 1)].ip;
        let complete = named_call(&program, root, COMPLETE, 2);
        let (before_complete, after_complete) = (root[complete].ip, root[complete + 1].ip);
        let resume = root[root.iter().position(|i| i.op == OpCode::CallValue).unwrap() + 1].ip;
        let control = named_call(
            &program,
            child,
            "lua_internal::collectgarbage_option_absent",
            1,
        );
        let import = program
            .imports
            .iter()
            .position(|i| i.name == "lua_internal::collectgarbage_option_absent")
            .unwrap();
        let [lo, hi] = u16::try_from(import).unwrap().to_le_bytes();
        assert_eq!(exact_call(&code, [lo, hi, 1]), root.len() + control);
        let assert_call = exact_call(child, {
            let [lo, hi] = BuiltinFunction::Assert.call_index().to_le_bytes();
            [lo, hi, 1]
        });
        assert!(assert_call < control);
        assert_eq!(child[control - 1].op, OpCode::Ldc);
        assert_eq!(
            program.constants[child[control - 1].addr()],
            Value::string(option)
        );
        assert_eq!(child[control + 1].op, OpCode::Stloc);
        let baseline_code = decode(&baseline);
        let baseline_entry = baseline.script_functions[0].entry_ip as usize;
        let baseline_entry = baseline_code.partition_point(|i| i.ip < baseline_entry);
        // Ldc option, Call, Stloc discard; Core also schedules local clears
        // and compacts the logical discard into the existing physical slots.
        assert_eq!(
            without_local_clears(child, &program).len(),
            without_local_clears(&baseline_code[baseline_entry..], &baseline).len() + 3
        );
        assert_eq!(code.len(), baseline_code.len() + 7);
        assert_eq!(program.local_count, baseline.local_count);
        println!(
            "decoded child option at {:#x}; baseline/candidate local counts {}/{} and decoded sizes {}/{}",
            child[control].ip,
            baseline.local_count,
            program.local_count,
            decode(&baseline).len(),
            code.len()
        );
        let (before_option, after_option) = (child[control].ip, child[control + 1].ip);
        let ret = child.last().unwrap();
        assert_eq!(ret.op, OpCode::Ret);
        let ret = ret.ip;
        let table_return = child[ordinary_child_table(&program, child) + 1].ip;

        for stopped in [false, true] {
            let mut vm = bind(program.clone());
            pause(&mut vm, issue, 0);
            let root_locals = vm.locals().len();
            let handoff = snapshot(&mut vm);
            heap::with_heap(&mut vm.host_context(), |graph| {
                graph.scheduler_set_pause(155);
                graph.scheduler_set_stepmul(33);
                if stopped {
                    graph.scheduler_stop();
                }
                Ok(())
            })
            .unwrap();
            let outer = observe_idle_gc(&mut vm);
            assert_eq!(outer.scheduler.stopped(), stopped);
            assert!(!outer.bracket_open);
            assert_eq!(state(&mut vm), None);

            let advance = |vm: &mut Vm, ip, depth| {
                vm.recharge_fuel(1).unwrap();
                pause(vm, ip, depth);
            };
            advance(&mut vm, entry, 1);
            assert_rooted(&mut vm, &handoff, 1);
            assert_eq!(vm.locals()[root_locals + param], Value::Float(0.0));
            let entered = observe_idle_gc(&mut vm);
            assert!(entered.bracket_open);
            assert_eq!(entered.scheduler.threshold, heap::LJ_MAX_MEM);
            assert_eq!(state(&mut vm), Some("CompletionIssued"));

            advance(&mut vm, table_return, 1);
            let (table, token) = returned_table(&mut vm);
            advance(&mut vm, before_option, 1);
            assert!(matches!(vm.stack(), [Value::String(value)] if value.as_str() == option));
            let before = observe_idle_gc(&mut vm);
            let current_total =
                heap::with_heap(&mut vm.host_context(), |graph| Ok(graph.logical_bytes())).unwrap();
            assert_eq!(before.scheduler.threshold, heap::LJ_MAX_MEM);
            assert_rooted(&mut vm, &handoff, 2);

            advance(&mut vm, after_option, 1);
            assert_eq!(vm.stack(), &[Value::Float(0.0)]);
            let callback = observe_idle_gc(&mut vm);
            assert!(callback.bracket_open);
            let (threshold, logical_total) = if option == "stop" {
                (heap::LJ_MAX_MEM, before.scheduler.logical_total)
            } else {
                assert!((1..heap::LJ_MAX_MEM).contains(&current_total));
                (current_total, current_total)
            };
            assert_eq!(callback.scheduler.threshold, threshold);
            assert_eq!(
                callback.scheduler,
                heap::SchedulerState {
                    threshold,
                    logical_total,
                    ..before.scheduler
                }
            );
            assert_eq!(callback.stats, before.stats);
            assert_eq!(callback.scan, before.scan);
            assert_eq!(callback.resources, before.resources);
            assert_rooted(&mut vm, &handoff, 2);
            assert_table_token(&vm.host_context(), table, token);
            assert!(
                heap::with_heap(&mut vm.host_context(), |graph| {
                    assert_eq!(graph.scheduler_at_or_over_threshold(), option == "restart");
                    Ok(!graph.scheduler_due())
                })
                .unwrap()
            );
            assert_eq!(
                host_owner::collectgarbage_option(
                    &mut vm.host_context(),
                    Some(&Value::string("step")),
                    Some(&Value::Float(1.0)),
                )
                .unwrap(),
                Value::Bool(false)
            );
            assert_eq!(observe_idle_gc(&mut vm), callback);

            advance(&mut vm, ret, 1);
            assert!(matches!(vm.stack(), [Value::Bytes(bytes)] if bytes.as_slice() == ERR_BYTES));
            advance(&mut vm, resume, 0);
            assert!(matches!(vm.stack(), [Value::Bytes(bytes)] if bytes.as_slice() == ERR_BYTES));
            advance(&mut vm, before_complete, 0);
            assert!(
                matches!(vm.stack(), [Value::Float(0.0), Value::Bytes(bytes)] if bytes.as_slice() == ERR_BYTES)
            );
            assert_eq!(state(&mut vm), Some("CompletionIssued"));
            assert_eq!(observe_idle_gc(&mut vm), callback);

            advance(&mut vm, after_complete, 0);
            assert_eq!(state(&mut vm), Some("Completed"));
            assert_eq!(vm.stack(), &[Value::Null]);
            let completed = observe_idle_gc(&mut vm);
            assert_eq!(
                completed,
                IdleGc {
                    scheduler: heap::SchedulerState {
                        threshold: outer.scheduler.threshold,
                        ..callback.scheduler
                    },
                    bracket_open: false,
                    ..callback
                }
            );
            assert_eq!(
                (completed.scheduler.pause, completed.scheduler.stepmul),
                (155, 33)
            );
            assert_rooted(&mut vm, &handoff, 2);
            assert_table_token(&vm.host_context(), table, token);
            vm.recharge_fuel(128).unwrap();
            assert_eq!(
                host_owner::Collection::run_vm(&mut vm, None).unwrap(),
                VmStatus::Halted
            );
            assert!(vm.stack().is_empty());
            assert_eq!(observe_idle_gc(&mut vm), completed);
            println!(
                "{option}, outer stopped={stopped}: threshold {} -> {} -> {}; child guest error {:?}",
                outer.scheduler.threshold, threshold, completed.scheduler.threshold, ERR_BYTES
            );
        }
    }
}

#[test]
fn production_callback_pacing_survives_completion() {
    let source = fs::read_to_string(fixture()).unwrap();
    let terminal = r#"error("\000\255", 0)"#;
    for (change, expected) in [
        (None, (155, 200)),
        (Some(("setpause", 173, 155)), (173, 200)),
        (Some(("setstepmul", 33, 200)), (155, 33)),
    ] {
        let scratch = Scratch::new();
        let path = scratch.0.join("finalizer.lua");
        let variant = change.map_or_else(
            || source.clone(),
            |(option, data, _)| {
                assert!(source.contains(terminal));
                source.replacen(
                    terminal,
                    &format!("collectgarbage('{option}', {data})\n        {terminal}"),
                    1,
                )
            },
        );
        fs::write(&path, variant).unwrap();
        let program =
            compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
                .unwrap_or_else(|err| panic!("{change:?} must compile: {err}"))
                .program;
        validate_program(&program, 0).unwrap();
        let entry = program.script_functions[0].entry_ip as usize;
        let param = program.callable_prototypes[0].parameter_slots[0] as usize;
        let code = decode(&program);
        let (root, child) = code.split_at(code.partition_point(|i| i.ip < entry));
        let issue = root[named_call(&program, root, "lua_internal::issue_rooted_finalizer", 1)].ip;
        let dispatch = root.iter().position(|i| i.op == OpCode::CallValue).unwrap();
        let resume = root[dispatch + 1].ip;
        let complete = named_call(&program, root, COMPLETE, 2);
        let table_return = child[ordinary_child_table(&program, child) + 1].ip;
        let ret = child.last().unwrap();
        assert_eq!(ret.op, OpCode::Ret);
        let target = "lua_internal::collectgarbage_option";
        let option_call = change.map(|_| named_call(&program, child, target, 2));
        if option_call.is_none() {
            assert!(program.imports.iter().all(|import| import.name != target));
        }
        for stopped in [false, true] {
            let mut vm = bind(program.clone());
            pause(&mut vm, issue, 0);
            let root_locals = vm.locals().len();
            let handoff = snapshot(&mut vm);
            heap::with_heap(&mut vm.host_context(), |graph| {
                graph.scheduler_set_pause(155);
                graph.scheduler_set_stepmul(200);
                if stopped {
                    graph.scheduler_stop();
                }
                Ok(())
            })
            .unwrap();
            let outer = observe_idle_gc(&mut vm);
            assert_eq!(outer.scheduler.stopped(), stopped);
            assert!(!outer.bracket_open);
            assert_eq!(state(&mut vm), None);
            assert_rooted(&mut vm, &handoff, 1);

            let advance = |vm: &mut Vm, ip, depth| {
                vm.recharge_fuel(1).unwrap();
                pause(vm, ip, depth);
            };
            advance(&mut vm, root[dispatch].ip, 0);
            let [Value::Callable(callee), Value::Float(0.0)] = vm.stack() else {
                panic!("expected the issued callback and its argument");
            };
            assert!(handoff.issued.ptr_eq(&Arc::downgrade(callee)));
            advance(&mut vm, entry, 1);
            assert_eq!(vm.locals()[root_locals + param], Value::Float(0.0));
            assert_eq!(state(&mut vm), Some("CompletionIssued"));
            assert_rooted(&mut vm, &handoff, 1);
            let entered = observe_idle_gc(&mut vm);
            assert_eq!(
                entered,
                IdleGc {
                    scheduler: heap::SchedulerState {
                        threshold: heap::LJ_MAX_MEM,
                        ..outer.scheduler
                    },
                    bracket_open: true,
                    ..outer
                }
            );

            advance(&mut vm, table_return, 1);
            let (table, token) = returned_table(&mut vm);
            advance(
                &mut vm,
                option_call.map_or(child[child.len() - 2].ip, |pc| child[pc].ip),
                1,
            );
            let before = observe_idle_gc(&mut vm);
            assert_eq!(before.scan, entered.scan);
            assert_eq!(before.stats.collections, entered.stats.collections);
            assert_eq!(before.scheduler.threshold, heap::LJ_MAX_MEM);
            assert_eq!(
                (before.scheduler.pause, before.scheduler.stepmul),
                (155, 200)
            );
            assert_rooted(&mut vm, &handoff, 2);
            assert_table_token(&vm.host_context(), table, token);
            if let (Some(pc), Some((option, data, previous))) = (option_call, change) {
                assert_eq!(
                    vm.stack(),
                    &[Value::string(option), Value::Float(f64::from(data))]
                );
                advance(&mut vm, child[pc + 1].ip, 1);
                assert_eq!(vm.stack(), &[Value::Float(f64::from(previous))]);
                assert_eq!(state(&mut vm), Some("CompletionIssued"));
            }
            let callback = observe_idle_gc(&mut vm);
            assert_eq!(
                callback,
                IdleGc {
                    scheduler: heap::SchedulerState {
                        pause: expected.0,
                        stepmul: expected.1,
                        ..before.scheduler
                    },
                    ..before
                }
            );
            assert_rooted(&mut vm, &handoff, 2);
            assert_table_token(&vm.host_context(), table, token);
            assert!(
                heap::with_heap(&mut vm.host_context(), |graph| Ok(!graph.scheduler_due()))
                    .unwrap()
            );
            assert_eq!(
                host_owner::collectgarbage_option(
                    &mut vm.host_context(),
                    Some(&Value::string("step")),
                    Some(&Value::Float(1.0)),
                )
                .unwrap(),
                Value::Bool(false)
            );
            assert_eq!(observe_idle_gc(&mut vm), callback);

            advance(&mut vm, ret.ip, 1);
            assert!(matches!(vm.stack(), [Value::Bytes(bytes)] if bytes.as_slice() == ERR_BYTES));
            advance(&mut vm, resume, 0);
            assert!(matches!(vm.stack(), [Value::Bytes(bytes)] if bytes.as_slice() == ERR_BYTES));
            advance(&mut vm, root[complete].ip, 0);
            assert!(
                matches!(vm.stack(), [Value::Float(0.0), Value::Bytes(bytes)] if bytes.as_slice() == ERR_BYTES)
            );
            assert_eq!(state(&mut vm), Some("CompletionIssued"));
            assert_eq!(observe_idle_gc(&mut vm), callback);
            advance(&mut vm, root[complete + 1].ip, 0);
            assert_eq!(state(&mut vm), Some("Completed"));
            assert_eq!(vm.stack(), &[Value::Null]);
            let completed = observe_idle_gc(&mut vm);
            assert_eq!(
                completed,
                IdleGc {
                    scheduler: heap::SchedulerState {
                        threshold: outer.scheduler.threshold,
                        ..callback.scheduler
                    },
                    bracket_open: false,
                    ..callback
                }
            );
            assert_rooted(&mut vm, &handoff, 2);
            assert_table_token(&vm.host_context(), table, token);
            vm.recharge_fuel(128).unwrap();
            assert_eq!(
                host_owner::Collection::run_vm(&mut vm, None).unwrap(),
                VmStatus::Halted
            );
            assert!(vm.stack().is_empty());
            assert_eq!(observe_idle_gc(&mut vm), completed);
            println!(
                "{change:?}, outer stopped={stopped}: (155, 200) -> {expected:?}; threshold {} -> {} -> {}; guest error {ERR_BYTES:?}",
                outer.scheduler.threshold,
                callback.scheduler.threshold,
                completed.scheduler.threshold
            );
        }
    }
}

fn root_insert(program: &mut Program, at: usize, bytes: &[u8]) {
    let entry = program.script_functions[0].entry_ip;
    let delta = bytes.len() as u32;
    program.code.splice(at..at, bytes.iter().copied());
    program.debug = None;
    program.script_functions[0].entry_ip += delta;
    program.script_functions[0].end_ip += delta;
    for region in &mut program.function_regions {
        if region.start_ip >= entry {
            region.start_ip += delta;
        }
        if region.end_ip >= entry {
            region.end_ip += delta;
        }
    }
}

pub(super) fn expect_fault(vm: &mut Vm, expected: &str) {
    vm.recharge_fuel(256).unwrap();
    let error = vm.run().unwrap_err();
    assert!(
        matches!(&error, VmError::HostError(message) if message == expected),
        "expected {expected:?}, got {error:?}"
    );
    println!("refused: {expected}");
}

#[test]
fn completion_refuses_forged_or_replayed_result() {
    let source = fs::read_to_string(fixture()).unwrap();
    let scratch = Scratch::new();
    let path = scratch.0.join("refused.lua");
    for (from, to) in [
        ("do do do end end end", "do do do do end end end end"),
        ("do do do end end end", "do do local extra = 0 end end"),
        ("do do do end end end", "check(u)"),
        ("do do do end end end", "do end"),
        ("mt.__gc = check", "mt.__call = check"),
        ("mt.__gc = check", ""),
        (
            "mt.__gc = check",
            "mt.__gc = check\n    setmetatable(u, mt)",
        ),
        (
            "mt.__gc = check",
            "local alias = check\n    mt.__gc = alias",
        ),
        ("t[1] = proxy", "t[1] = u"),
        ("rawequal(t[1], proxy)", "rawequal(t[1], u)"),
        (
            "local u = newproxy(true)",
            "local u = newproxy(true)\n    local keep = {u}",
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
        ("\nreturn", "\nreturn true"),
    ] {
        let changed = source.replace(from, to);
        assert_ne!(changed, source);
        fs::write(&path, changed).unwrap();
        let error = compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
            .err()
            .expect(to);
        assert!(error.to_string().contains("Plan refusal"), "{to}: {error}");
    }

    let program = emit(&scratch, &fixture());
    let code = decode(&program);
    let producer = exact_call(&code, [8, 0, 1]);
    let complete = exact_call(&code, [9, 0, 2]);
    let issue = code[producer].ip;
    let dispatch = code[producer + 4].ip;
    let result_load = code[complete - 1].ip;
    let result_slot = code[complete - 1].slot().unwrap();
    let child = program.script_functions[0].entry_ip as usize;
    let envelope = code[code.len() - 2].addr() as u32;
    let id = code[complete - 2].addr() as u32;
    let other = program
        .constants
        .iter()
        .position(|v| *v == Value::Float(1.0))
        .unwrap() as u32;
    let ldc = |index: u32| [vec![OpCode::Ldc as u8], index.to_le_bytes().to_vec()].concat();
    let forged = [ldc(id), ldc(envelope), vec![OpCode::Call as u8, 9, 0, 2]].concat();

    // Typed bytecode mutations still pass Core validation. Each must reach
    // its specific dispatch/consumer check, with no completion transition.
    for (case, expected) in [
        ("bypass", "dispatch requires the staged rooted CallValue"),
        ("lexical", "dispatch requires the staged rooted CallValue"),
        (
            "wrong id",
            "dispatch requires the sealed finalizer result consumer",
        ),
        (
            "wrong slot",
            "dispatch requires the sealed finalizer result consumer",
        ),
        ("missing", "completion requires a finalizer dispatch"),
        (
            "wrong site",
            "completion requires the recorded root call site",
        ),
    ] {
        let mut mutant = program.clone();
        match case {
            "bypass" => mutant.code[dispatch..dispatch + 2].fill(OpCode::Nop as u8),
            "lexical" => {
                mutant.code[code[producer + 2].ip + 1] =
                    program.root_callable_bindings[0].local_slot as u8
            }
            "wrong id" => {
                mutant.code[result_load - 4..result_load].copy_from_slice(&other.to_le_bytes())
            }
            "wrong slot" => mutant.code[result_load + 1] = code[producer + 1].slot().unwrap(),
            "missing" => {
                // Replace issuance and CallValue with a forged identical result.
                let start = code[producer - 1].ip;
                mutant.code[start..dispatch + 2].fill(OpCode::Nop as u8);
                mutant.code[start..start + 5].copy_from_slice(&ldc(envelope));
            }
            "wrong site" => {
                // Enter a genuine child but present the same bytes before its normal return.
                let at = code[code.len() - 2].ip;
                mutant.code.splice(
                    at..at,
                    forged.iter().copied().chain([OpCode::Stloc as u8, 0]),
                );
                mutant.debug = None;
                mutant.script_functions[0].end_ip += (forged.len() + 2) as u32;
                for region in &mut mutant.function_regions {
                    if region.end_ip as usize > at {
                        region.end_ip += (forged.len() + 2) as u32;
                    }
                }
            }
            _ => unreachable!(),
        }
        let mut vm = bind(checked_program(&mutant));
        pause(
            &mut vm,
            if case == "missing" {
                code[producer - 1].ip
            } else {
                issue
            },
            0,
        );
        let before = snapshot(&mut vm);
        if case == "wrong site" {
            vm.recharge_fuel(1).unwrap();
            pause(&mut vm, code[code.len() - 2].ip + 10, 1);
            assert!(
                matches!(vm.stack(), [Value::Float(0.0), Value::Bytes(bytes)] if bytes.as_slice() == ERR_BYTES)
            );
        }
        expect_fault(&mut vm, expected);
        assert_eq!(
            state(&mut vm),
            (case == "wrong site").then_some("CompletionIssued")
        );
        assert_rooted(&mut vm, &before, if case == "wrong site" { 2 } else { 1 });
        if case != "wrong site" {
            assert_eq!(
                host_owner::finalizer_handoff(&vm.host_context()),
                Some((before.action, before.frame))
            );
        }
    }

    // Fault in a real child and confirm the result consumer never executes.
    let mut faulted = program.clone();
    let [lo, hi] = BuiltinFunction::Assert.call_index().to_le_bytes();
    let child_assert = code
        .iter()
        .find(|i| i.ip >= child && i.op == OpCode::Call && i.args == [lo, hi, 1])
        .unwrap();
    faulted.code[child_assert.ip + 1..child_assert.ip + 4].copy_from_slice(&[6, 0, 1]);
    let mut vm = bind(checked_program(&faulted));
    pause(&mut vm, issue, 0);
    let before = snapshot(&mut vm);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, child_assert.ip, 1);
    vm.recharge_fuel(128).unwrap();
    let error = vm.run().unwrap_err();
    assert!(
        matches!(&error, VmError::HostError(message) if message == "invalid userdata local ID"),
        "{error:?}"
    );
    assert_eq!(state(&mut vm), Some("CompletionIssued"));
    assert_rooted(&mut vm, &before, 2);

    let mut repeated = program.clone();
    let ret = child - 1;
    assert_eq!(program.code[ret], OpCode::Ret as u8);
    root_insert(
        &mut repeated,
        ret,
        &[forged, vec![OpCode::Stloc as u8, 0]].concat(),
    );
    let mut vm = bind(checked_program(&repeated));
    pause(&mut vm, issue, 0);
    let before = snapshot(&mut vm);
    vm.recharge_fuel(1).unwrap();
    pause(&mut vm, ret + 10, 0);
    assert_eq!(state(&mut vm), Some("Completed"));
    assert_rooted(&mut vm, &before, 2);
    expect_fault(&mut vm, "finalizer already completed");
    assert_eq!(state(&mut vm), Some("Completed"));
    assert_rooted(&mut vm, &before, 2);

    for case in [
        "bytes",
        "frame",
        "root",
        "generation",
        "token",
        "closed borrow",
    ] {
        let mut vm = bind(checked_program(&program));
        pause(&mut vm, issue, 0);
        let before = snapshot(&mut vm);
        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, result_load, 0);
        assert_rooted(&mut vm, &before, 2);
        let expected = match case {
            "bytes" => {
                let mut malformed = ERR_BYTES.to_vec();
                malformed[5] = 254;
                vm.set_local(result_slot, Value::bytes(malformed)).unwrap();
                "completion requires the sealed finalizer envelope".into()
            }
            "frame" => {
                heap::with_heap(&mut vm.host_context(), |heap| heap.enter_roots(1)).unwrap();
                heap::HeapError::Scope("dispatch requires the exact finalizer roots".into())
                    .to_string()
            }
            "root" => {
                heap::with_heap(&mut vm.host_context(), |heap| {
                    heap.clear_root(before.frame, 1)
                })
                .unwrap();
                heap::HeapError::Scope("dispatch requires the exact finalizer roots".into())
                    .to_string()
            }
            "generation" => {
                heap::with_heap(&mut vm.host_context(), |heap| {
                    heap.stale_finalizer_closure_root(before.frame, 1);
                    Ok(())
                })
                .unwrap();
                heap::HeapError::StaleHandle.to_string()
            }
            "token" => {
                heap::with_heap(&mut vm.host_context(), |heap| {
                    let userdata = before.action.userdata;
                    let raw = heap.published_token(heap.userdata_metatable(userdata)?.unwrap())?;
                    heap.unbind_userdata_token(userdata)?;
                    heap.bind_userdata_token(userdata, raw)
                })
                .unwrap();
                heap::HeapError::TokenMismatch.to_string()
            }
            "closed borrow" => {
                let mut host = vm.host_context();
                let userdata = before.action.userdata;
                let graph = host.scope_state::<heap::LuaHeap>().unwrap();
                let raw = graph.published_userdata_token(userdata).unwrap();
                assert_eq!(
                    host.close_resource::<heap::LuaUserdataResource>(
                        vm::ResourceHandle::from_raw(raw).unwrap(),
                        vm::ResourceCloseReason::Requested,
                    )
                    .unwrap(),
                    vm::resource::CloseProgress::Ready
                );
                let error = heap::borrow_published_userdata(&host, userdata).unwrap_err();
                assert!(matches!(error, heap::HeapError::Scope(_)));
                error.to_string()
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
            assert!(heap::saved_mark_query(&host).is_none());
            let graph = host.scope_state::<heap::LuaHeap>().unwrap();
            let userdata = before.action.userdata;
            assert!(graph.slot_finalizer_settled(userdata).unwrap());
            assert!(!graph.slot_pending_finalizer(userdata).unwrap());
            (
                graph.stats(),
                graph.current_frame(),
                graph.published_userdata_token(userdata).unwrap(),
                graph.rooted_userdata(before.frame, 0),
                graph.rooted_closure(before.frame, 1),
                host.resource_count(),
            )
        };
        let corrupted = observe(&mut vm);
        expect_fault(&mut vm, &expected);
        assert_eq!(state(&mut vm), Some("CompletionIssued"));
        assert_eq!(
            observe(&mut vm),
            corrupted,
            "{case}: refusal changed owner heap"
        );
    }
}
