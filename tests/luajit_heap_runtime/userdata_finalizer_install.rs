use super::float_producer::{decode, replay};
use super::*;
use vm::{CallableKind, CallableTarget, OpCode, TypeSchema};

const INSTALL: &str = "lua_internal::install_userdata_gc";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-userdata/finalizer-install.lua")
}

#[test]
fn cli_halts_after_finalizer_installation() {
    let output = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(fixture())
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    println!(
        "CLI {}; stdout={stdout:?}; stderr={stderr:?}",
        output.status
    );
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(stderr.is_empty());
    assert_eq!(stdout, "vm halted\nstack: []\n");
}

#[test]
fn finalizer_vmbc_has_only_an_installation_root() {
    use HostTypeSchema::{Bool, Bytes, Callable, Float, Null, Unknown};
    let program = emit(&Scratch::new(), &fixture());
    let inventory = [
        (
            "lua_internal::alloc_userdata_local",
            ValueType::Null,
            Null,
            vec![("id", Float)],
        ),
        (FIRST_IMPORT, ValueType::Unknown, Unknown, vec![]),
        (
            "lua_internal::set_number_userdata",
            ValueType::Null,
            Null,
            vec![("table", Unknown), ("key", Float), ("id", Float)],
        ),
        (
            "lua_internal::userdata_rawequal_number",
            ValueType::Bool,
            Bool,
            vec![("table", Unknown), ("key", Float), ("id", Float)],
        ),
        (
            INSTALL,
            ValueType::Null,
            Null,
            vec![
                ("id", Float),
                ("metatable", Unknown),
                (
                    "finalizer",
                    Callable {
                        params: vec![Float],
                        result: Box::new(Bytes),
                    },
                ),
            ],
        ),
    ];
    assert_eq!(program.imports.len(), inventory.len());
    assert_eq!(program.host_import_schemas().len(), inventory.len());
    for ((import, schema), (name, coarse, result, params)) in program
        .imports
        .iter()
        .zip(program.host_import_schemas())
        .zip(inventory)
    {
        assert_eq!(
            (
                import.name.as_str(),
                import.return_type,
                usize::from(import.arity)
            ),
            (name, coarse, params.len())
        );
        let schema = schema.as_ref().unwrap();
        assert_eq!(schema.name, name);
        assert_eq!(
            schema.fingerprint,
            crate::host_owner::catalog().unwrap().fingerprint()
        );
        assert_eq!(schema.return_type, result);
        assert_eq!(
            schema
                .params
                .iter()
                .map(|p| (p.name.as_str(), p.schema.clone(), p.passing))
                .collect::<Vec<_>>(),
            params
                .into_iter()
                .map(|(name, ty)| (name, ty, HostParamPassing::Value))
                .collect::<Vec<_>>()
        );
    }
    assert!(matches!(
        HostFunctionRegistry::empty().prepare_shared_plan_with_schemas(&program.imports, program.host_import_schemas()),
        Err(VmError::UnboundImport(name)) if name == "lua_internal::alloc_userdata_local"
    ));
    let [binding] = program.root_callable_bindings.as_slice() else {
        panic!("one root binding")
    };
    let [prototype] = program.callable_prototypes.as_slice() else {
        panic!("one prototype")
    };
    let [child] = program.script_functions.as_slice() else {
        panic!("one script function")
    };
    assert_eq!(binding.prototype_id, 0);
    assert_eq!(prototype.kind, CallableKind::FunctionItem);
    assert_eq!(prototype.target, CallableTarget::ScriptFunction(0));
    assert_eq!(prototype.arity, 1);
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
    let code = decode(&program);
    let (root, body) = code.split_at(code.partition_point(|i| i.ip < child.entry_ip as usize));
    assert!(root.iter().all(|i| matches!(
        i.op,
        OpCode::Ldloc | OpCode::Stloc | OpCode::Ldc | OpCode::Call | OpCode::Ret
    )));
    assert_eq!(
        root.iter()
            .filter(|i| i.op == OpCode::Call)
            .map(|i| i.args)
            .collect::<Vec<_>>(),
        [&[0, 0, 1][..], &[1, 0, 0], &[4, 0, 3]]
    );
    let install = root
        .iter()
        .position(|i| i.op == OpCode::Call && i.args == [4, 0, 3])
        .unwrap();
    assert_eq!(root[install - 3].op, OpCode::Ldc);
    assert_eq!(
        program.constants[root[install - 3].addr()],
        Value::Float(0.0)
    );
    let lexical = root[install - 1].slot().unwrap();
    assert_eq!(root[install - 1].op, OpCode::Ldloc);
    assert!(
        root[..install - 3]
            .windows(2)
            .any(|pair| pair[0].op == OpCode::Ldloc
                && pair[0].slot() == Some(u8::try_from(binding.local_slot).unwrap())
                && pair[1].op == OpCode::Stloc
                && pair[1].slot() == Some(lexical))
    );
    let [.., payload, ret] = body else {
        panic!("child Result return")
    };
    assert_eq!((payload.op, ret.op), (OpCode::Ldc, OpCode::Ret));
    assert_eq!(
        program.constants[payload.addr()],
        Value::Bytes(vec![1, 2, 2, 0, 0, 255].into())
    );
    let mut vm = replay(program);
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert!(vm.stack().is_empty());
}

#[test]
fn finalizer_seal_refuses_adjacent_source() {
    let source = fs::read_to_string(fixture()).unwrap();
    let scratch = Scratch::new();
    let path = scratch.0.join("refused.lua");
    for (from, to) in [
        ("newproxy(true)", "newproxy(false)"),
        ("newproxy(true)", "newproxy((true))"),
        ("newproxy(true)", "getmetatable(true)"),
        ("newproxy(false)", "newproxy(true)"),
        ("getmetatable(u)", "getmetatable(check)"),
        ("getmetatable(u)", "getmetatable(u, u)"),
        ("local mt =", "local alias = u\nlocal mt ="),
        ("local mt =", "local getmetatable = check\nlocal mt ="),
        ("mt.__gc = check", "local alias = check\nmt.__gc = alias"),
        ("mt.__gc = check", "mt.__gc = u"),
        ("mt.__gc = check", "u.__gc = check"),
        ("mt.__gc = check", "mt.__gc = check\nmt.__gc = check"),
        ("mt.__gc", "mt['__gc']"),
        ("mt.__gc", "mt[u]"),
        ("mt.__gc", "mt.__call"),
        ("t[1] = proxy", "t[1] = u"),
        ("t[1] = proxy", "t[1] = other"),
        (r#"error("\000\255", 0)"#, "error('different', 0)"),
        (r#"error("\000\255", 0)"#, "return false, 'normal'"),
        ("\nreturn", "\ncollectgarbage()\nreturn"),
        ("\nreturn", "\nsetmetatable(u, mt)\nreturn"),
        ("\nreturn", "\ncheck(u)\nreturn"),
        ("\nreturn", "\nreturn u"),
        ("\nreturn", ""),
    ] {
        let changed = source.replace(from, to);
        assert_ne!(changed, source, "replacement {from:?}");
        fs::write(&path, changed).unwrap();
        let error = compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
            .err()
            .expect(to);
        assert!(error.to_string().contains("Plan refusal"), "{to}: {error}");
    }
}

use crate::{heap, host_owner};
use std::sync::Arc;
use vm::{CallableValue, JitConfig, VmYieldReason};

fn installed_callable(vm: &mut Vm, expected_mt: heap::TableRef) -> Option<Arc<CallableValue>> {
    let host = vm.host_context();
    let ids = host_owner::userdata_local_tokens(&host);
    assert_eq!(ids.len(), 1, "child never allocated its peer");
    let userdata = ids[&0];
    let heap = host.scope_state::<heap::LuaHeap>().unwrap();
    assert_eq!(
        heap.live_userdata_chain(),
        [(userdata.slot(), userdata.generation())]
    );
    heap.require_userdata(userdata).unwrap();
    assert!(heap.published_userdata_token(userdata).is_err());
    // The existing new_table operation publishes one table resource; the
    // install adds no resource for the bare userdata or the callable.
    assert_eq!(host.resource_count(), 1);
    assert_eq!(heap.stats().collections, 0);
    assert!(!heap.slot_pending_finalizer(userdata).unwrap());
    assert!(!heap.slot_finalizer_settled(userdata).unwrap());
    let metatable = heap.userdata_metatable(userdata).unwrap()?;
    assert_eq!(metatable, expected_mt);
    assert!(heap.alive(metatable));
    let closure = heap.named_closure_edge(metatable, "__gc").ok()?;
    Some(heap.closure_callable(closure).unwrap())
}

#[test]
fn userdata_finalizer_install_graph_retains_lexical_arc() {
    let program = emit(&Scratch::new(), &fixture());
    let binding = &program.root_callable_bindings[0];
    let prototype = &program.callable_prototypes[binding.prototype_id as usize];
    assert!(
        prototype.capture_slots.is_empty()
            && prototype.capture_source_slots.is_empty()
            && prototype.capture_modes.is_empty()
    );
    let hidden_slot = binding.local_slot as usize;
    let mut ip = 0;
    let mut root = Vec::new();
    while ip < program.script_functions[0].entry_ip as usize {
        let op = OpCode::try_from(program.code[ip]).unwrap();
        root.push((ip, op));
        ip += 1 + op.operand_len();
    }
    let install_idx = root
        .iter()
        .position(|&(at, op)| op == OpCode::Call && program.code[at + 1..at + 4] == [4, 0, 3])
        .unwrap();
    let (install_ip, _) = root[install_idx];
    let (unused_result_ip, OpCode::Stloc) = root[install_idx + 1] else {
        panic!("discard install result")
    };
    let (operand_ip, OpCode::Ldloc) = root[install_idx - 1] else {
        panic!("load lexical operand")
    };
    let lexical_slot = usize::from(program.code[operand_ip + 1]);
    assert_ne!(lexical_slot, hidden_slot);

    // Keep the candidate call intact. In the control replace exactly its
    // call/result store with three pops and padding, preserving all slots,
    // setup, instruction offsets, and the empty terminal stack.
    let mut omitted = program.clone();
    let call_end = unused_result_ip + 1 + OpCode::Stloc.operand_len();
    omitted.code[install_ip..call_end].fill(OpCode::Nop as u8);
    omitted.code[install_ip..install_ip + 3].fill(OpCode::Pop as u8);

    for (program, installs) in [(program, true), (omitted, false)] {
        let program = vm::decode_program(&vm::encode_program(&program).unwrap()).unwrap();
        vm::validate_program(&program, 0).unwrap();
        let (mut vm, origin) = if installs {
            let (mut vm, origin) = host_owner::CloseRootOrigin::bind(Arc::new(program)).unwrap();
            origin.check(&mut vm).unwrap();
            (vm, Some(origin))
        } else {
            let mut registry = HostFunctionRegistry::empty();
            host_owner::register(&mut registry).unwrap();
            let mut vm = Vm::new_with_jit_config(
                program,
                JitConfig {
                    enabled: false,
                    ..JitConfig::default()
                },
            );
            registry.bind_vm_cached(&mut vm).unwrap();
            (vm, None)
        };
        vm.set_fuel_check_interval(1).unwrap();
        vm.set_fuel(1);
        for _ in 0..128 {
            assert_eq!(vm.run().unwrap(), VmStatus::Yielded);
            assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
            assert_eq!(vm.call_depth(), 0);
            if vm.ip() == install_ip {
                break;
            }
            vm.recharge_fuel(1).unwrap();
        }
        assert_eq!(vm.ip(), install_ip);
        let [Value::Float(0.0), carrier, Value::Callable(operand)] = vm.stack() else {
            panic!("staged installation operands")
        };
        let lexical = Arc::clone(operand);
        for slot in [lexical_slot, hidden_slot] {
            assert!(
                matches!(&vm.locals()[slot], Value::Callable(local) if Arc::ptr_eq(local, &lexical))
            );
        }
        let carrier = carrier.clone();
        let metatable = {
            let host = vm.host_context();
            let heap::GuestClass::Table(metatable) = host
                .scope_state::<heap::LuaHeap>()
                .unwrap()
                .guest_class(&carrier)
            else {
                panic!("issued metatable")
            };
            metatable
        };
        assert!(installed_callable(&mut vm, metatable).is_none());
        // Stop after the store but before Core retires execution state.
        for _ in 0..32 {
            vm.recharge_fuel(1).unwrap();
            assert_eq!(vm.run().unwrap(), VmStatus::Yielded);
            assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
            assert_eq!(vm.call_depth(), 0);
            if vm.ip() == call_end {
                break;
            }
        }
        assert_eq!(vm.ip(), call_end);
        let identity = installed_callable(&mut vm, metatable)
            .is_some_and(|stored| Arc::ptr_eq(&stored, &lexical));
        assert_eq!(
            identity, installs,
            "the executed omission must fail the graph identity proof"
        );
        vm.recharge_fuel(32).unwrap();
        assert_eq!(
            host_owner::Collection::run_vm(&mut vm, None).unwrap(),
            VmStatus::Halted
        );
        assert!(vm.stack().is_empty());
        if let Some(origin) = origin {
            let bits = 0.0_f64.to_bits();
            let original = origin.observe(&mut vm, bits).unwrap();
            let duplicate = origin.observe(&mut vm, bits).unwrap();
            assert_eq!(original, duplicate);
            let (observed, id) = duplicate.into_observation();
            assert!(Arc::ptr_eq(&observed, &lexical));
            assert_eq!(id, Value::Float(0.0));

            // Independently challenge the Halt-side checker on the real heap.
            // Neither control can issue a permit or run any guest operation.
            let mut host = vm.host_context();
            let raw = heap::with_heap(&mut host, |heap| heap.published_token(metatable)).unwrap();
            let (different_table, wrong_raw) = heap::publish_table(&mut host).unwrap();
            assert_ne!(metatable, different_table);
            heap::with_heap(&mut host, |heap| {
                heap.unbind_token(metatable)?;
                heap.bind_token(metatable, wrong_raw as u64)
            })
            .unwrap();
            assert!(
                origin
                    .observe(&mut vm, bits)
                    .unwrap_err()
                    .to_string()
                    .contains("token payload")
            );
            let mut host = vm.host_context();
            heap::with_heap(&mut host, |heap| {
                heap.unbind_token(metatable)?;
                heap.bind_token(metatable, raw)
            })
            .unwrap();
            assert_eq!(origin.observe(&mut vm, bits).unwrap(), original);

            let mut host = vm.host_context();
            heap::with_heap(&mut host, |heap| {
                let userdata = heap.alloc_userdata()?;
                heap.install_userdata_gc(userdata, different_table, Arc::clone(&lexical))?;
                let replacement = heap.named_closure_edge(different_table, "__gc")?;
                heap.set_named_closure(metatable, "__gc", replacement)
            })
            .unwrap();
            assert_ne!(
                origin.observe(&mut vm, bits).unwrap(),
                original,
                "a replacement closure carrying the same Arc is not the original edge"
            );
            assert!(
                origin
                    .observe(&mut vm, 79.0_f64.to_bits())
                    .unwrap_err()
                    .to_string()
                    .contains("missing userdata local")
            );

            vm.host_context()
                .close_resource::<heap::LuaTableResource>(
                    vm::ResourceHandle::from_raw(raw).unwrap(),
                    vm::ResourceCloseReason::Requested,
                )
                .unwrap();
            assert!(
                origin
                    .observe(&mut vm, bits)
                    .unwrap_err()
                    .to_string()
                    .contains("metatable token")
            );
        }
        println!(
            "installs={installs}; graph identity={identity}; depth=0; Halt stack=[]; metatable={metatable:?}"
        );
    }
}
