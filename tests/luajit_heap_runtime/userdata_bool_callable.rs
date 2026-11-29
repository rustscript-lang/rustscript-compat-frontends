use super::float_producer::{Insn, decode, replay};
use super::*;
use std::sync::Arc;
use vm::{CallableKind, CallableTarget, OpCode, TypeSchema, VmYieldReason};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-userdata")
        .join(name)
}

#[test]
fn cli_returns_userdata_identity_from_one_lexical_call() {
    let outputs = ["callable-same.lua", "callable-distinct.lua"].map(|name| {
        let output = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
            .arg(fixture(name))
            .output()
            .unwrap();
        println!(
            "{name}: {}; stdout={:?}; stderr={:?}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        output
    });
    for (output, answer) in outputs.into_iter().zip([true, false]) {
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(stdout, format!("vm halted\nstack: [Bool({answer})]\n"));
    }
}

#[test]
fn vmbc_userdata_dispatch_replays_and_resumes() {
    for (name, result) in CASES {
        let program = emit(&Scratch::new(), &fixture(name));
        let seal = audit(&program, result);
        let mut vm = replay(program.clone());
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        assert_eq!(vm.stack(), &[Value::Bool(result)]);
        let mut paused = (1..=128)
            .find_map(|fuel| {
                let mut vm = replay(program.clone());
                vm.set_fuel_check_interval(1).unwrap();
                vm.set_fuel(fuel);
                (vm.run().unwrap() == VmStatus::Yielded && vm.ip() == seal.dispatch).then_some(vm)
            })
            .expect("predecode fuel suspension at lexical dispatch");
        assert_fuel(&paused, seal.dispatch, 0);
        let [Value::Callable(operand), Value::Float(0.0)] = paused.stack() else {
            panic!(
                "callable and caller ID were not staged: {:?}",
                paused.stack()
            );
        };
        for slot in [seal.hidden, seal.lexical] {
            assert!(
                matches!(&paused.locals()[slot], Value::Callable(local) if Arc::ptr_eq(local, operand))
            );
        }
        assert_eq!(paused.locals()[seal.caller], Value::Null);
        println!(
            "root fuel yield: ip={}, depth={}, stack={:?}",
            paused.ip(),
            paused.call_depth(),
            paused.stack()
        );
        // Core charges before decoding, then again for dispatch. With two
        // credits the next predecode suspension is at the child entry.
        paused.recharge_fuel(2).unwrap();
        assert_eq!(paused.run().unwrap(), VmStatus::Yielded);
        assert_fuel(&paused, seal.entry, 1);
        println!(
            "child entry fuel yield: ip={}, depth={}",
            paused.ip(),
            paused.call_depth()
        );
        paused.recharge_fuel(128).unwrap();
        assert_eq!(paused.run().unwrap(), VmStatus::Halted);
        assert_eq!(paused.stack(), vm.stack());
        println!("same VM halted: {:?}", paused.stack());
    }
}

const CASES: [(&str, bool); 2] = [
    ("callable-same.lua", true),
    ("callable-distinct.lua", false),
];

fn assert_fuel(vm: &Vm, ip: usize, depth: usize) {
    assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
    assert_eq!(vm.ip(), ip);
    assert_eq!(vm.call_depth(), depth);
}

struct Seal {
    dispatch: usize,
    entry: usize,
    hidden: usize,
    lexical: usize,
    caller: usize,
    staged_literal_ip: usize,
    other_slot: u8,
    other_constant: usize,
    other_retire_ip: usize,
    compare_operand_ip: usize,
}

fn audit(p: &Program, stores_param: bool) -> Seal {
    use HostTypeSchema::{Bool, Float, Null, Unknown};
    use OpCode::{Call, CallScript, CallValue, Ldloc, Ret, Stloc};
    let access = &[("table", Unknown), ("key", Float), ("id", Float)][..];
    let expected = [
        (
            "lua_internal::alloc_userdata_local",
            &[("id", Float)][..],
            ValueType::Null,
            Null,
        ),
        (FIRST_IMPORT, &[][..], ValueType::Unknown, Unknown),
        (
            "lua_internal::set_number_userdata",
            access,
            ValueType::Null,
            Null,
        ),
        (
            "lua_internal::userdata_rawequal_number",
            access,
            ValueType::Bool,
            Bool,
        ),
        (
            "lua_internal::return_scalar",
            &[("value", Unknown)][..],
            ValueType::Unknown,
            Unknown,
        ),
    ];
    assert_eq!(p.imports.len(), expected.len());
    assert_eq!(p.host_import_schemas().len(), expected.len());
    for ((import, schema), (name, params, coarse, result)) in
        p.imports.iter().zip(p.host_import_schemas()).zip(expected)
    {
        assert_eq!(
            (
                import.name.as_str(),
                usize::from(import.arity),
                import.return_type
            ),
            (name, params.len(), coarse)
        );
        let schema = schema.as_ref().unwrap();
        assert_eq!(schema.name, name);
        assert_eq!(schema.return_type, result);
        assert_eq!(
            schema.fingerprint,
            crate::host_owner::catalog().unwrap().fingerprint()
        );
        assert_eq!(schema.params.len(), params.len());
        for (param, (name, ty)) in schema.params.iter().zip(params) {
            assert_eq!(
                (param.name.as_str(), &param.schema, param.passing),
                (*name, ty, HostParamPassing::Value)
            );
        }
    }
    let ordinary = HostFunctionRegistry::new();
    assert!(
        matches!(ordinary.prepare_shared_plan_with_schemas(&p.imports, p.host_import_schemas()),
        Err(VmError::UnboundImport(name)) if name == p.imports[0].name)
    );

    let [binding] = p.root_callable_bindings.as_slice() else {
        panic!("one root callable")
    };
    let [proto] = p.callable_prototypes.as_slice() else {
        panic!("one prototype")
    };
    let [func] = p.script_functions.as_slice() else {
        panic!("one script function")
    };
    let [param] = proto.parameter_slots.as_slice() else {
        panic!("one parameter slot")
    };
    let param = u8::try_from(*param).unwrap();
    let hidden = u8::try_from(binding.local_slot).unwrap();
    assert_eq!(binding.prototype_id, 0);
    assert_eq!(proto.kind, CallableKind::FunctionItem);
    assert_eq!(proto.target, CallableTarget::ScriptFunction(0));
    assert_eq!(proto.arity, 1);
    assert_eq!(proto.self_slot, Some(binding.local_slot));
    assert!(
        proto.capture_source_slots.is_empty()
            && proto.capture_slots.is_empty()
            && proto.capture_modes.is_empty()
    );
    assert_eq!(
        proto.schema,
        Some(TypeSchema::Callable {
            params: vec![TypeSchema::Float],
            result: Box::new(TypeSchema::Bool)
        })
    );
    // Five source binding slots, staged ID, discarded store result and
    // Core's hidden root binding. No completion/tuple/projection storage.
    assert_eq!(p.local_count, 8);
    assert_eq!(usize::from(hidden) + 1, p.local_count);
    assert_eq!(proto.frame_local_count, p.local_count);
    let code = decode(p);
    let entry = func.entry_ip as usize;
    let (root, child) = code.split_at(code.partition_point(|i| i.ip < entry));
    assert_eq!(func.end_ip as usize, p.code.len());
    assert!(code.iter().all(|i| i.op != CallScript));
    assert_eq!(root.iter().filter(|i| i.op == CallValue).count(), 1);
    assert_eq!(
        root.iter()
            .filter(|i| i.op == Ldloc && i.slot() == Some(hidden))
            .count(),
        1
    );
    let [
        id,
        alloc,
        caller_slot,
        load,
        materialize,
        staged_id,
        stage,
        callee,
        arg,
        call,
        finish,
        ..,
    ] = root
    else {
        panic!("root transport")
    };
    assert_eq!(alloc.args, [0, 0, 1]);
    assert_eq!(alloc.op, Call);
    assert_eq!(constant(p, id), &Value::Float(0.0));
    assert_eq!(caller_slot.op, Stloc);
    assert_eq!(load.op, Ldloc);
    assert_eq!(load.slot(), Some(hidden));
    assert_eq!(materialize.op, Stloc);
    let lexical = materialize.slot().unwrap();
    assert_ne!(lexical, hidden);
    assert_eq!((callee.op, callee.slot()), (Ldloc, Some(lexical)));
    assert_eq!(constant(p, staged_id), constant(p, id));
    assert_eq!(stage.op, Stloc);
    assert_eq!((arg.op, arg.slot()), (Ldloc, stage.slot()));
    assert_eq!((call.op, call.args), (CallValue, &[1][..]));
    assert_eq!((finish.op, finish.args), (Call, &[4, 0, 1][..]));
    assert!(
        child.iter().all(
            |i| !matches!(i.slot(), Some(s) if s == hidden || s == lexical) && i.op != CallValue
        )
    );
    let calls = child
        .iter()
        .enumerate()
        .filter(|(_, i)| i.op == Call)
        .collect::<Vec<_>>();
    let [
        (0, new_table),
        (alloc_at, alloc),
        (store_at, store),
        (compare_at, compare),
    ] = calls[..]
    else {
        panic!("exact child host operations: {calls:?}")
    };
    assert_eq!(
        [new_table.args, alloc.args, store.args, compare.args],
        [&[1, 0, 0][..], &[0, 0, 1], &[2, 0, 3], &[3, 0, 3]]
    );
    let table = child[1].slot();
    assert_eq!(child[1].op, Stloc);
    let other_id = &child[alloc_at - 1];
    assert_eq!(constant(p, other_id), &Value::Float(4.0));
    let other_slot = child[alloc_at + 1].slot().unwrap();
    let other_retire = &child[alloc_at + 2];
    assert_eq!(constant(p, other_retire), &Value::Null);
    assert_eq!(
        (child[alloc_at + 3].op, child[alloc_at + 3].slot()),
        (Stloc, Some(other_slot))
    );
    for at in [store_at, compare_at] {
        assert_eq!((child[at - 3].op, child[at - 3].slot()), (Ldloc, table));
        assert_eq!(constant(p, &child[at - 2]), &Value::Float(1.0));
    }
    let stored = &child[store_at - 1];
    if stores_param {
        assert_eq!((stored.op, stored.slot()), (Ldloc, Some(param)));
    } else {
        assert_eq!(constant(p, stored), constant(p, other_id));
    }
    let observed = &child[compare_at - 1];
    assert_eq!((observed.op, observed.slot()), (Ldloc, Some(param)));
    let actual_uses = child
        .iter()
        .filter(|i| i.slot() == Some(param))
        .map(|i| i.ip)
        .collect::<Vec<_>>();
    assert_eq!(
        actual_uses,
        if stores_param {
            vec![stored.ip, observed.ip]
        } else {
            vec![observed.ip]
        }
    );
    assert_eq!(child.len(), compare_at + 2);
    assert_eq!(child[compare_at + 1].op, Ret);
    println!(
        "VMBC root: {load:?}; {materialize:?}; {callee:?}; {arg:?}; {call:?}; entry={entry}; {proto:?}; store and observer operands: {stored:?}; {observed:?}"
    );
    Seal {
        dispatch: call.ip,
        entry,
        hidden: hidden.into(),
        lexical: lexical.into(),
        caller: caller_slot.slot().unwrap().into(),
        staged_literal_ip: staged_id.ip,
        other_slot,
        other_constant: other_id.addr(),
        other_retire_ip: other_retire.ip,
        compare_operand_ip: observed.ip,
    }
}

fn constant<'a>(p: &'a Program, i: &Insn<'_>) -> &'a Value {
    assert_eq!(i.op, OpCode::Ldc);
    &p.constants[i.addr()]
}

fn set_ldc(p: &mut Program, ip: usize, constant: usize) {
    assert_eq!(p.code[ip], OpCode::Ldc as u8);
    p.code[ip + 1..ip + 5].copy_from_slice(&u32::try_from(constant).unwrap().to_le_bytes());
}

fn replay_mutation(p: &Program) -> Vm {
    let decoded = decode_program(&vm::encode_program(p).unwrap()).unwrap();
    validate_program(&decoded, 0).unwrap();
    replay(decoded)
}

#[test]
fn identity_mutations_reach_the_owner() {
    let scratch = Scratch::new();
    let source = fs::read_to_string(fixture("callable-same.lua")).unwrap();
    let changed = source.replace("t[1] = proxy", "t[1] = other");
    assert_ne!(source, changed);
    let file = scratch.0.join("store-other.lua");
    fs::write(&file, changed).unwrap();
    let mut vm = replay(emit(&scratch, &file));
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Bool(false)]);
    println!("store substitution halted: {:?}", vm.stack());

    let mut false_program = emit(&Scratch::new(), &fixture("callable-distinct.lua"));
    let seal = audit(&false_program, false);
    // Reuse the existing dead child slot for the independently allocated
    // second ID. No source widening or instruction relocation is needed.
    set_ldc(
        &mut false_program,
        seal.other_retire_ip,
        seal.other_constant,
    );
    false_program.code[seal.compare_operand_ip + 1] = seal.other_slot;
    let mut vm = replay_mutation(&false_program);
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Bool(true)]);
    println!("observer substitution halted: {:?}", vm.stack());

    let mut true_program = emit(&Scratch::new(), &fixture("callable-same.lua"));
    let seal = audit(&true_program, true);
    let missing = true_program.constants.len();
    true_program.constants.push(Value::Float(7.0));
    set_ldc(&mut true_program, seal.staged_literal_ip, missing);
    let mut vm = replay_mutation(&true_program);
    let err = vm.run().unwrap_err();
    assert!(
        matches!(&err, VmError::HostError(message) if message == "missing userdata local"),
        "{err:?}"
    );
    assert_eq!(vm.call_depth(), 1);
    println!("unallocated staged ID faulted inside the child: {err:?}");
}

#[test]
fn callable_seal_refuses_out_of_grammar_sources() {
    let source = fs::read_to_string(fixture("callable-same.lua")).unwrap();
    let scratch = Scratch::new();
    let file = scratch.0.join("refused.lua");
    for (from, to) in [
        (
            "return check(original)",
            "check(original)\nreturn check(original)",
        ),
        (
            "return check(original)",
            "return check(original), check(original)",
        ),
        (
            "return check(original)",
            "while true do return check(original) end",
        ),
        (
            "return check(original)",
            "local alias = check\nreturn alias(original)",
        ),
        (
            "return check(original)",
            "check = original\nreturn check(original)",
        ),
        ("return check(original)", "return check"),
        ("return check(original)", "return check(1)"),
        ("function check(proxy)", "function check(proxy, ...)"),
        ("function check(proxy)", "function check(proxy, table_arg)"),
        ("t[1] = proxy", "t[1] = original"),
        ("t[1] = proxy", "proxy = other"),
        ("t[1] = proxy", "t[1] = proxy + 1"),
        ("t[1] = proxy", "t[proxy] = proxy"),
        ("t[1] = proxy", "t[1] = check(proxy)"),
        ("t[1] = proxy", "while true do t[1] = proxy end"),
        ("t[1] = proxy", "for k, v in pairs(t) do t[1] = proxy end"),
        (
            "t[1] = proxy",
            "collectgarbage('collect')\n    t[1] = proxy",
        ),
        ("rawequal(t[1], proxy)", "rawequal(t[2], proxy)"),
        ("rawequal(t[1], proxy)", "rawequal(t[1], other)"),
        ("rawequal(t[1], proxy)", "proxy"),
        ("rawequal(t[1], proxy)", "check(proxy)"),
    ] {
        let changed = source.replace(from, to);
        assert_ne!(source, changed);
        fs::write(&file, changed).unwrap();
        let result = compile_source_file_with_options(&file, strict_lua_compile_options().unwrap());
        assert!(result.is_err(), "unexpectedly admitted: {to}");
    }
}
