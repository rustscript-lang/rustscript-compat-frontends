use super::float_producer::decode;
use super::*;
use crate::{heap, host_owner};
use std::sync::Arc;
use vm::{BuiltinFunction, CallableKind, CallableTarget, JitConfig, OpCode, TypeSchema};

const ALLOC: &str = "lua_internal::alloc_finalizable_userdata_local";
const SELECT: &str = "lua_internal::collect_pending_finalizers";

pub(super) fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-userdata/finalizer-publish.lua")
}

#[test]
fn cli_halts_after_finalizer_publication() {
    let output = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(fixture())
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    println!(
        "CLI {}; stdout={stdout:?}; stderr={stderr:?}",
        output.status
    );
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(stderr.is_empty());
    assert_eq!(stdout, "vm halted\nstack: []\n");
}

#[test]
fn publication_vmbc_consumes_the_exact_observed_count() {
    use HostTypeSchema::{Bool, Bytes, Callable, Float, Null, Unknown};
    let program = emit(&Scratch::new(), &fixture());
    let inventory: [(_, _, _, &[_]); 7] = [
        (ALLOC, ValueType::Null, Null, &[("id", Float)]),
        (FIRST_IMPORT, ValueType::Unknown, Unknown, &[]),
        (
            "lua_internal::alloc_userdata_local",
            ValueType::Null,
            Null,
            &[("id", Float)],
        ),
        (
            "lua_internal::set_number_userdata",
            ValueType::Null,
            Null,
            &[("table", Unknown), ("key", Float), ("id", Float)],
        ),
        (
            "lua_internal::userdata_rawequal_number",
            ValueType::Bool,
            Bool,
            &[("table", Unknown), ("key", Float), ("id", Float)],
        ),
        (
            "lua_internal::install_userdata_gc",
            ValueType::Null,
            Null,
            &[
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
        (SELECT, ValueType::Float, Float, &[("id", Float)]),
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
                .map(|param| (param.name.as_str(), param.schema.clone(), param.passing))
                .collect::<Vec<_>>(),
            params
                .iter()
                .map(|(name, schema)| (*name, schema.clone(), HostParamPassing::Value))
                .collect::<Vec<_>>()
        );
    }
    assert!(
        matches!(HostFunctionRegistry::empty().prepare_shared_plan_with_schemas(&program.imports, program.host_import_schemas()), Err(VmError::UnboundImport(name)) if name == ALLOC)
    );

    let [binding] = program.root_callable_bindings.as_slice() else {
        panic!("one binding")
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
    assert_eq!(
        prototype.schema,
        Some(TypeSchema::Callable {
            params: vec![TypeSchema::Float],
            result: Box::new(TypeSchema::Bytes)
        })
    );
    assert!(
        prototype.capture_slots.is_empty()
            && prototype.capture_source_slots.is_empty()
            && prototype.capture_modes.is_empty()
    );
    let code = decode(&program);
    let (root, body) = code.split_at(code.partition_point(|i| i.ip < child.entry_ip as usize));
    assert!(root.iter().all(|i| matches!(
        i.op,
        OpCode::Ldloc | OpCode::Stloc | OpCode::Ldc | OpCode::Call | OpCode::Ceq | OpCode::Ret
    )));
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
            &[lo, hi, 1]
        ]
    );
    let [
        ..,
        id,
        collect,
        store,
        load,
        one,
        eq,
        require,
        clear,
        clear_store,
        ret,
    ] = root
    else {
        panic!("root count consumption")
    };
    assert_eq!(
        [
            id.op, collect.op, store.op, load.op, one.op, eq.op, require.op, ret.op
        ],
        [
            OpCode::Ldc,
            OpCode::Call,
            OpCode::Stloc,
            OpCode::Ldloc,
            OpCode::Ldc,
            OpCode::Ceq,
            OpCode::Call,
            OpCode::Ret
        ]
    );
    assert_eq!(program.constants[id.addr()], Value::Float(0.0));
    assert_eq!(store.slot(), load.slot());
    assert_eq!(program.constants[one.addr()], Value::Float(1.0));
    assert_eq!((clear.op, clear_store.op), (OpCode::Ldc, OpCode::Stloc));
    assert_eq!(program.constants[clear.addr()], Value::Null);
    assert_eq!(clear_store.slot(), store.slot());
    assert_eq!(
        body.iter()
            .filter(|i| i.op == OpCode::Call)
            .map(|i| i.args)
            .collect::<Vec<_>>(),
        [
            &[1, 0, 0][..],
            &[2, 0, 1],
            &[3, 0, 3],
            &[4, 0, 3],
            &[lo, hi, 1]
        ]
    );
    assert!(
        !body
            .iter()
            .any(|i| matches!(i.op, OpCode::CallValue | OpCode::CallScript))
    );
    let [.., payload, ret] = body else {
        panic!("child Result return")
    };
    assert_eq!((payload.op, ret.op), (OpCode::Ldc, OpCode::Ret));
    assert_eq!(
        program.constants[payload.addr()],
        Value::Bytes(vec![1, 2, 2, 0, 0, 255].into())
    );
}

fn bind_publication(program: Program) -> Vm {
    let mut registry = HostFunctionRegistry::empty();
    // Link the actual owner with read-only heap accessors for the witness.
    host_owner::register(&mut registry).unwrap();
    let mut vm = Vm::new_with_jit_config(
        program,
        JitConfig {
            enabled: false,
            ..JitConfig::default()
        },
    );
    registry.bind_vm_cached(&mut vm).unwrap();
    vm
}

#[test]
fn production_collection_parks_one_published_finalizer() {
    let program = emit(&Scratch::new(), &fixture());
    let hidden = program.root_callable_bindings[0].local_slot as usize;
    let mut vm = bind_publication(program);
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(vm.call_depth(), 0);
    assert!(vm.stack().is_empty());
    let Value::Callable(issued) = &vm.locals()[hidden] else {
        panic!("issued function item")
    };
    let issued = Arc::clone(issued);
    assert_eq!(issued.kind, CallableKind::FunctionItem);
    assert!(issued.env.is_none());
    let mut host = vm.host_context();
    assert_eq!(heap::pending_finalizer_count(&mut host).unwrap(), 1);
    assert_eq!(
        heap::pending_finalizer_published_count(&mut host).unwrap(),
        1
    );
    let tail = heap::saved_tail_state(&mut host)
        .unwrap()
        .expect("parked release tail");
    assert_eq!(
        (tail.phase, tail.cursor, tail.live_roots),
        (heap::SavedTailPhase::Release, 0, 0)
    );
    let ids = host_owner::userdata_local_tokens(&host);
    assert_eq!(ids.len(), 1, "callback never allocated its peer");
    let userdata = ids[&0];
    let heap = host.scope_state::<heap::LuaHeap>().unwrap();
    assert_eq!(
        heap.live_userdata_chain(),
        [(userdata.slot(), userdata.generation())]
    );
    assert_eq!(heap.scan_meter().pending_finalizer_scan_slots, 1);
    assert_eq!(heap.stats().collections, 0, "Release/Roots did not finish");
    assert!(heap.current_frame().is_none());
    assert_eq!(host.resource_count(), 2);
    let raw = heap.published_userdata_token(userdata).unwrap();
    assert_eq!(
        heap.pending_finalizer_records(),
        [(raw, userdata.slot(), userdata.generation())]
    );
    assert!(heap.slot_pending_finalizer(userdata).unwrap());
    assert!(!heap.slot_finalizer_settled(userdata).unwrap());
    assert_eq!(
        heap::borrow_published_userdata(&host, userdata).unwrap(),
        userdata
    );
    let metatable = heap.userdata_metatable(userdata).unwrap().unwrap();
    assert!(heap.alive(metatable));
    let closure = heap.named_closure_edge(metatable, "__gc").unwrap();
    assert!(heap.closure_alive(closure));
    assert!(Arc::ptr_eq(
        &heap.closure_callable(closure).unwrap(),
        &issued
    ));
    println!(
        "Published: queue=1/1, {tail:?}, token={raw:#x}, userdata={userdata:?}, metatable={metatable:?}, closure={closure:?}, depth=0, callback not entered"
    );
}

#[test]
fn publication_seal_refuses_adjacent_source() {
    let source = fs::read_to_string(fixture()).unwrap();
    let scratch = Scratch::new();
    let path = scratch.0.join("refused.lua");
    for (from, to) in [
        (
            "do\n    local u = newproxy(true)",
            "local u = newproxy(true)\ndo",
        ),
        ("    mt.__gc = check\n", ""),
        ("mt.__gc", "mt.__call"),
        ("mt.__gc", "mt[u]"),
        ("mt.__gc", "mt['__gc']"),
        ("    local mt =", "    local alias = u\n    local mt ="),
        ("    mt.__gc = check", "    mt.__gc = check\n    check(u)"),
        ("    mt.__gc = check", "    setmetatable(u, mt)"),
        ("t[1] = proxy", "t[1] = u"),
        (
            "\nend\ncollectgarbage(\"collect\")",
            "\ncollectgarbage(\"collect\")\nend",
        ),
        (
            "\ncollectgarbage",
            "\nlocal collectgarbage = check\ncollectgarbage",
        ),
        ("collectgarbage(\"collect\")", "collectgarbage(u)"),
        ("collectgarbage(\"collect\")", "collectgarbage(\"stop\")"),
        (
            "collectgarbage(\"collect\")",
            "collectgarbage(\"collect\")\ncollectgarbage(\"collect\")",
        ),
        ("\nreturn", "\nreturn u"),
        ("\ncollectgarbage", "\ndo end\ncollectgarbage"),
        ("\nreturn", "\ndo local extra = 0 end\nreturn"),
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
