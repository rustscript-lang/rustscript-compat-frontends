use super::float_producer::decode;
use super::userdata_finalizer_complete::{exact_call, expect_fault, state};
use super::userdata_finalizer_invoke::{
    assert_rooted, bind, checked_program, pause, snapshot, without_local_clears,
};
use super::*;
use crate::{heap, host_owner};
use std::sync::Arc;
use vm::OpCode;

const GET: &str = "lua_internal::get_rooted_finalizer_metatable";
const WRITE: &str = "getmetatable(proxy)[1] = proxy";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-userdata/finalizer-child-metatable-write.lua")
}

#[test]
fn cli_halts_after_child_metatable_write() {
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
fn vmbc_appends_only_the_exact_child_getter_import() {
    let program = emit(&Scratch::new(), &fixture());
    let prior = emit(
        &Scratch::new(),
        &super::userdata_finalizer_complete::fixture(),
    );
    assert_eq!(program.imports.len(), 11);
    assert_eq!(&program.imports[..10], prior.imports.as_slice());
    assert_eq!(
        &program.host_import_schemas()[..10],
        prior.host_import_schemas()
    );
    let import = &program.imports[10];
    assert_eq!(
        (import.name.as_str(), import.arity, import.return_type),
        (GET, 1, ValueType::Unknown)
    );
    let schema = program.host_import_schemas()[10].as_ref().unwrap();
    assert_eq!(schema.name, GET);
    assert_eq!(
        schema.fingerprint,
        host_owner::catalog().unwrap().fingerprint()
    );
    assert_eq!(schema.return_type, HostTypeSchema::Unknown);
    let [param] = schema.params.as_slice() else {
        panic!("one getter operand")
    };
    assert_eq!(
        (&*param.name, &param.schema, param.passing),
        ("id", &HostTypeSchema::Float, HostParamPassing::Value)
    );

    let code = decode(&program);
    let prior_code = decode(&prior);
    let entry = program.script_functions[0].entry_ip as usize;
    let prior_entry = prior.script_functions[0].entry_ip as usize;
    let getter = exact_call(&code, [10, 0, 1]);
    let root_complete = exact_call(&code, [9, 0, 2]);
    assert!(code[root_complete].ip < entry && code[getter].ip >= entry);
    assert_eq!(
        code.iter()
            .filter(|i| i.op == OpCode::CallValue && i.args == [1])
            .count(),
        1
    );
    assert_eq!(program.root_callable_bindings, prior.root_callable_bindings);
    assert_eq!(program.callable_prototypes, prior.callable_prototypes);
    assert_eq!(
        code.iter().position(|i| i.ip == entry),
        prior_code.iter().position(|i| i.ip == prior_entry)
    );

    let mut code = without_local_clears(&code, &program);
    let prior_code = without_local_clears(&prior_code, &prior);
    let getter = code
        .iter()
        .position(|i| i.op == OpCode::Call && i.args == [10, 0, 1])
        .unwrap();
    let [arg, get, key, value, store, discard] = &code[getter - 1..=getter + 4] else {
        unreachable!()
    };
    let param_slot = program.callable_prototypes[0].parameter_slots[0];
    assert_eq!(arg.slot().map(u16::from), Some(param_slot));
    assert_eq!(arg.op, OpCode::Ldloc);
    assert_eq!(get.args, [10, 0, 1]);
    assert_eq!(key.op, OpCode::Ldc);
    assert_eq!(program.constants[key.addr()], Value::Float(1.0));
    assert_eq!(value.op, OpCode::Ldloc);
    assert_eq!(value.slot(), arg.slot());
    assert_eq!((store.op, store.args), (OpCode::Call, &[3, 0, 3][..]));
    assert_eq!(discard.op, OpCode::Stloc);
    code.drain(getter - 1..=getter + 4);
    assert_eq!(code.len(), prior_code.len());
    for (new, old) in code.into_iter().zip(prior_code) {
        assert_eq!(new.op, old.op);
        if new.op == OpCode::Ldc {
            assert_eq!(program.constants[new.addr()], prior.constants[old.addr()]);
        } else {
            assert_eq!(new.args, old.args, "at {:#x}", new.ip);
        }
    }
}

#[test]
fn production_write_preserves_original_rooted_graph_through_completion() {
    for writes in [false, true] {
        let path = if writes {
            fixture()
        } else {
            super::userdata_finalizer_complete::fixture()
        };
        let program = emit(&Scratch::new(), &path);
        let code = decode(&program);
        let issue = code[exact_call(&code, [8, 0, 1])].ip;
        let dispatch = code.iter().position(|i| i.op == OpCode::CallValue).unwrap();
        let dispatch_ip = code[dispatch].ip;
        let resume = code[dispatch + 1].ip;
        let complete = exact_call(&code, [9, 0, 2]);
        let finish = code[complete + 1].ip;
        let entry = program.script_functions[0].entry_ip as usize;
        let write = writes.then(|| {
            let getter = exact_call(&code, [10, 0, 1]);
            let store = getter
                + 1
                + code[getter + 1..]
                    .iter()
                    .position(|i| i.op == OpCode::Call && i.args == [3, 0, 3])
                    .unwrap();
            (code[getter].ip, code[store].ip, code[store + 1].ip)
        });
        let mut vm = bind(program);
        pause(&mut vm, issue, 0);
        let before = snapshot(&mut vm);
        let userdata = before.action.userdata;
        let (metatable, closure, issued) = {
            let host = vm.host_context();
            let graph = host.scope_state::<heap::LuaHeap>().unwrap();
            let mt = graph.userdata_metatable(userdata).unwrap().unwrap();
            let closure = graph.named_closure_edge(mt, "__gc").unwrap();
            assert_eq!(
                before.action.action,
                heap::PendingFinalizerAction::Closure(closure)
            );
            (mt, closure, graph.issued_value(mt).unwrap())
        };
        let observe = |vm: &mut Vm, expected| {
            let host = vm.host_context();
            let graph = host.scope_state::<heap::LuaHeap>().unwrap();
            assert_eq!(graph.userdata_metatable(userdata).unwrap(), Some(metatable));
            assert_eq!(
                graph.named_closure_edge(metatable, "__gc").unwrap(),
                closure
            );
            assert_eq!(graph.number_userdata(metatable, 1.0).unwrap(), expected);
        };
        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, dispatch_ip, 0);
        assert!(
            matches!(vm.stack(), [Value::Callable(value), Value::Float(0.0)]
            if before.issued.ptr_eq(&Arc::downgrade(value)))
        );
        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, entry, 1);
        observe(&mut vm, None);
        if let Some((getter, store, after)) = write {
            vm.recharge_fuel(1).unwrap();
            pause(&mut vm, getter, 1);
            assert_eq!(state(&mut vm), Some("CompletionIssued"));
            assert_rooted(&mut vm, &before, 2);
            vm.recharge_fuel(1).unwrap();
            pause(&mut vm, store, 1);
            assert!(matches!((&issued, vm.stack()),
                (Value::Array(original), [Value::Array(staged), Value::Float(1.0), Value::Float(0.0)])
                    if Arc::ptr_eq(original, staged)));
            observe(&mut vm, None);
            let (stats, meter, resources) = host_owner::snapshot(&mut vm);
            vm.recharge_fuel(1).unwrap();
            pause(&mut vm, after, 1);
            assert_eq!(vm.stack(), &[Value::Null]);
            let (after_stats, after_meter, after_resources) = host_owner::snapshot(&mut vm);
            assert_eq!(after_stats.live_edges, stats.live_edges + 1);
            assert_eq!(
                (after_stats.live_nodes, after_meter, after_resources),
                (stats.live_nodes, meter, resources)
            );
            observe(&mut vm, Some(userdata));
        }
        let expected = writes.then_some(userdata);
        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, resume, 0);
        assert!(
            matches!(vm.stack(), [Value::Bytes(bytes)] if bytes.as_slice() == [1, 2, 2, 0, 0, 255])
        );
        assert_eq!(state(&mut vm), Some("CompletionIssued"));
        observe(&mut vm, expected);
        vm.recharge_fuel(1).unwrap();
        pause(&mut vm, finish, 0);
        assert_eq!(state(&mut vm), Some("Completed"));
        assert_eq!(vm.stack(), &[Value::Null]);
        assert_rooted(&mut vm, &before, 2);
        observe(&mut vm, expected);
        vm.recharge_fuel(128).unwrap();
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        assert_eq!(vm.call_depth(), 0);
        assert!(vm.stack().is_empty());
        assert_eq!(state(&mut vm), Some("Completed"));
        assert_rooted(&mut vm, &before, 2);
        observe(&mut vm, expected);
    }
}

#[test]
fn seal_refuses_adjacent_child_metatable_source() {
    let source = fs::read_to_string(fixture()).unwrap();
    let scratch = Scratch::new();
    let path = scratch.0.join("refused.lua");
    for (from, to) in [
        (WRITE, "getmetatable(other)[1] = proxy"),
        (WRITE, "getmetatable(proxy)[1] = other"),
        (WRITE, "getmetatable(u)[1] = proxy"),
        (WRITE, "getmetatable(proxy)[2] = proxy"),
        (WRITE, "getmetatable(proxy)[1.0] = proxy"),
        (WRITE, "getmetatable(proxy)[1], t[1] = proxy, proxy"),
        (
            WRITE,
            "local mt = getmetatable(proxy)\n        mt[1] = proxy",
        ),
        (
            WRITE,
            "local getmetatable = check\n        getmetatable(proxy)[1] = proxy",
        ),
        (
            WRITE,
            "getmetatable(proxy)[1] = proxy\n        getmetatable(proxy)[1] = proxy",
        ),
        ("do do do end end end", "do do do do end end end end"),
        ("\nreturn", "\ndo do do do end end end end\nreturn"),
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
fn owner_refuses_wrong_site_id_key_carrier_and_replay() {
    use host_owner::ChildMetatableControl::*;
    let program = emit(&Scratch::new(), &fixture());
    let code = decode(&program);
    let issue = code[exact_call(&code, [8, 0, 1])].ip;
    for (control, error) in [
        (
            EarlyGetter,
            "metatable getter requires the recorded child site and userdata ID",
        ),
        (
            WrongGetterId,
            "metatable getter requires the recorded child site and userdata ID",
        ),
        (
            WrongStoreId,
            "metatable store requires the one-use child site, key, ID and carrier",
        ),
        (
            WrongKey,
            "metatable store requires the one-use child site, key, ID and carrier",
        ),
        (
            WrongCarrier,
            "metatable store requires the one-use child site, key, ID and carrier",
        ),
        (
            Replay,
            "metatable store requires the one-use child site, key, ID and carrier",
        ),
    ] {
        let mut vm = Vm::new_with_jit_config(
            checked_program(&program),
            vm::JitConfig {
                enabled: false,
                ..Default::default()
            },
        );
        let mut registry = HostFunctionRegistry::empty();
        host_owner::register_child_metatable_control(&mut registry, control).unwrap();
        registry.bind_vm_cached(&mut vm).unwrap();
        vm.set_fuel_check_interval(1).unwrap();
        vm.set_fuel(1);
        pause(&mut vm, issue, 0);
        let before = snapshot(&mut vm);
        expect_fault(&mut vm, error);
        assert_eq!(state(&mut vm), Some("CompletionIssued"));
        assert_rooted(&mut vm, &before, 2);
        let host = vm.host_context();
        let graph = host.scope_state::<heap::LuaHeap>().unwrap();
        let original = before.action.userdata;
        let mt = graph.userdata_metatable(original).unwrap().unwrap();
        assert_eq!(
            graph.number_userdata(mt, 1.0).unwrap(),
            matches!(control, Replay).then_some(original)
        );
        assert_eq!(graph.number_userdata(mt, 2.0).unwrap(), None);
        let expected_edges = match control {
            EarlyGetter => 1,
            Replay => 3,
            _ => 2,
        };
        assert_eq!(graph.stats().live_edges, expected_edges);
    }
}
