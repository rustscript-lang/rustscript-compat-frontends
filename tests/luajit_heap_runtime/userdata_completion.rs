use super::float_producer::{Insn, decode, replay};
use super::*;
use vm::{BuiltinFunction, CallableKind, CallableTarget, OpCode, TypeSchema, VmYieldReason};

const CASES: [(&str, &[u8], &str); 3] = [
    ("completion-zero.lua", &[0, 1, 0], "[]"),
    (
        "completion-pair.lua",
        &[0, 2, 2, 0, 0, 255],
        "[Bool(false), Bytes([0, 255])]",
    ),
    (
        "completion-result-error.lua",
        &[1, 2, 2, 0, 0, 255],
        "[Bool(false), Bytes([0, 255])]",
    ),
];

fn audit_imports(p: &Program) {
    use HostTypeSchema::{Bool, Float, Null, Unknown};
    let access = &[("table", Unknown), ("key", Float), ("id", Float)][..];
    let inventory = [
        (
            "lua_internal::alloc_userdata_local",
            ValueType::Null,
            Null,
            &[("id", Float)][..],
        ),
        (FIRST_IMPORT, ValueType::Unknown, Unknown, &[][..]),
        (
            "lua_internal::set_number_userdata",
            ValueType::Null,
            Null,
            access,
        ),
        (
            "lua_internal::userdata_rawequal_number",
            ValueType::Bool,
            Bool,
            access,
        ),
    ];
    let first_import = inventory[0].0;
    assert_eq!(p.imports.len(), inventory.len());
    assert_eq!(p.host_import_schemas().len(), inventory.len());
    for ((import, schema), (name, coarse, result, params)) in
        p.imports.iter().zip(p.host_import_schemas()).zip(inventory)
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
        assert_eq!(schema.return_type, result);
        assert_eq!(
            schema.fingerprint,
            crate::host_owner::catalog().unwrap().fingerprint()
        );
        assert_eq!(schema.params.len(), params.len());
        for (param, (label, ty)) in schema.params.iter().zip(params) {
            assert_eq!(
                (param.name.as_str(), &param.schema, param.passing),
                (*label, ty, HostParamPassing::Value)
            );
        }
    }
    assert!(matches!(
        HostFunctionRegistry::new().prepare_shared_plan_with_schemas(&p.imports, p.host_import_schemas()),
        Err(VmError::UnboundImport(name)) if name == first_import
    ));
}

#[derive(Debug)]
struct Seal {
    dispatch: usize,
    entry: usize,
    decoder: usize,
    param: u8,
    hidden: u8,
    lexical: u8,
    staged_literal: usize,
    other_const: usize,
    other_slot: u8,
    other_clear: usize,
    store_operand: usize,
    store_call: usize,
    identity_assert: usize,
    envelope_const: usize,
    decoder_asserts: Vec<usize>,
}

// Consume all bytecode in order rather than matching isolated subsequences:
// an added branch, producer, alternate input, or early projection fails audit.
struct Trace<'a, 'p> {
    program: &'p Program,
    code: &'a [Insn<'p>],
}

impl<'a, 'p> Trace<'a, 'p> {
    fn next(&mut self) -> &'a Insn<'p> {
        let (first, rest) = self.code.split_first().expect("next instruction");
        self.code = rest;
        first
    }

    fn op(&mut self, op: OpCode) -> &'a Insn<'p> {
        let i = self.next();
        assert_eq!(i.op, op, "{i:?}");
        i
    }

    fn literal(&mut self, value: Value) -> &'a Insn<'p> {
        let i = self.op(OpCode::Ldc);
        assert_eq!(self.program.constants[i.addr()], value);
        i
    }

    fn load(&mut self, slot: u8) -> usize {
        let i = self.op(OpCode::Ldloc);
        assert_eq!(i.slot(), Some(slot));
        i.ip
    }

    fn store(&mut self) -> u8 {
        self.op(OpCode::Stloc).slot().unwrap()
    }

    fn clear(&mut self, slot: u8) -> usize {
        let i = self.literal(Value::Null);
        assert_eq!(self.store(), slot);
        i.ip
    }

    fn drop_inactive(&mut self, live: &[u8]) {
        while let [i, store, ..] = self.code {
            if i.op != OpCode::Ldc
                || self.program.constants[i.addr()] != Value::Null
                || store.op != OpCode::Stloc
            {
                break;
            }
            assert!(!live.contains(&store.slot().unwrap()), "clobber: {store:?}");
            self.code = &self.code[2..];
        }
    }

    fn call(&mut self, index: u16, arity: u8) -> usize {
        let i = self.op(OpCode::Call);
        let [lo, hi] = index.to_le_bytes();
        assert_eq!(i.args, [lo, hi, arity]);
        i.ip
    }

    fn builtin(&mut self, builtin: BuiltinFunction, arity: u8) -> usize {
        self.call(builtin.call_index(), arity)
    }

    fn get(&mut self, envelope: u8, index: i64) {
        self.load(envelope);
        self.literal(Value::Int(index));
        self.builtin(BuiltinFunction::Get, 2);
    }

    fn equal(&mut self) -> usize {
        self.op(OpCode::Ceq);
        self.builtin(BuiltinFunction::Assert, 1)
    }

    fn byte_equals(&mut self, envelope: u8, index: i64, value: i64) -> usize {
        self.get(envelope, index);
        self.literal(Value::Int(value));
        self.equal()
    }

    fn ret(mut self) {
        self.op(OpCode::Ret);
        assert!(self.code.is_empty(), "trailing code: {:?}", self.code);
    }
}

fn audit(p: &Program, envelope: &[u8]) -> Result<Seal, &'static str> {
    let [binding] = p.root_callable_bindings.as_slice() else {
        panic!("one root callable")
    };
    let [proto] = p.callable_prototypes.as_slice() else {
        panic!("one prototype")
    };
    let [child] = p.script_functions.as_slice() else {
        panic!("one script function")
    };
    let [param] = proto.parameter_slots.as_slice() else {
        panic!("one parameter")
    };
    let param = u8::try_from(*param).unwrap();
    let hidden = u8::try_from(binding.local_slot).unwrap();
    assert_eq!(binding.prototype_id, 0);
    assert_eq!(proto.kind, CallableKind::FunctionItem);
    assert_eq!(proto.target, CallableTarget::ScriptFunction(0));
    assert_eq!(proto.self_slot, Some(binding.local_slot));
    assert_eq!(proto.arity, 1);
    assert!(
        proto.capture_slots.is_empty()
            && proto.capture_source_slots.is_empty()
            && proto.capture_modes.is_empty()
    );
    assert_eq!(
        proto.schema,
        Some(TypeSchema::Callable {
            params: vec![TypeSchema::Float],
            result: Box::new(TypeSchema::Bytes)
        })
    );
    let entry = child.entry_ip as usize;
    assert_eq!(child.end_ip as usize, p.code.len());
    let code = decode(p);
    let (root, child) = code.split_at(code.partition_point(|i| i.ip < entry));
    let mut root = Trace {
        program: p,
        code: root,
    };
    root.literal(Value::Float(0.0));
    root.call(0, 1);
    root.store();
    root.load(hidden);
    let lexical = root.store();
    assert_ne!(lexical, hidden);
    let staged_literal = root.literal(Value::Float(0.0)).ip;
    let staged = root.store();
    assert!(![lexical, hidden].contains(&staged));
    root.load(lexical);
    root.load(staged);
    let call = root.op(OpCode::CallValue);
    assert_eq!(call.args, [1]);
    let decoder = root.code[0].ip;
    let carrier = root.store();
    root.drop_inactive(&[carrier]);
    root.load(carrier);
    root.builtin(BuiltinFunction::Len, 1);
    let decoder_asserts = if envelope == [0, 1, 0] {
        root.literal(Value::Int(3));
        vec![
            root.equal(),
            root.byte_equals(carrier, 0, 0),
            root.byte_equals(carrier, 1, 1),
            root.byte_equals(carrier, 2, 0),
        ]
    } else {
        let len = root.store();
        assert_ne!(len, carrier);
        root.load(len);
        root.literal(Value::Int(4));
        root.op(OpCode::Clt);
        root.op(OpCode::Not);
        let minimum = root.builtin(BuiltinFunction::Assert, 1);
        let tag = root.byte_equals(carrier, 0, i64::from(envelope[0]));
        let arity = root.byte_equals(carrier, 1, 2);
        root.get(carrier, 2);
        let n = root.store();
        assert!(![carrier, len].contains(&n));
        root.load(n);
        root.load(len);
        root.literal(Value::Int(4));
        root.op(OpCode::Sub);
        let actual_n = root.equal();
        root.drop_inactive(&[carrier, n]);
        root.load(n);
        root.literal(Value::Int(i64::from(envelope[2])));
        let sealed_n = root.equal();
        let marker = root.byte_equals(carrier, 3, 0);
        root.literal(Value::Bool(false));
        root.load(carrier);
        root.literal(Value::Int(4));
        root.load(n);
        root.builtin(BuiltinFunction::Slice, 3);
        vec![minimum, tag, arity, actual_n, sealed_n, marker]
    };
    root.drop_inactive(&[]);
    root.ret();

    let mut child = Trace {
        program: p,
        code: child,
    };
    child.call(1, 0);
    let table = child.store();
    assert_ne!(table, param);
    let other_const = child.literal(Value::Float(4.0)).addr();
    child.call(0, 1);
    let other_slot = child.store();
    assert!(![table, param].contains(&other_slot));
    let other_clear = child.clear(other_slot);
    child.load(table);
    child.literal(Value::Float(1.0));
    let store_operand = child.load(param);
    let store_call = child.call(2, 3);
    let ignored = child.store();
    assert!(![table, param].contains(&ignored));
    child.clear(ignored);
    child.load(table);
    child.literal(Value::Float(1.0));
    child.load(param);
    child.call(3, 3);
    let assertion = child.next();
    let [lo, hi] = BuiltinFunction::Assert.call_index().to_le_bytes();
    if assertion.op != OpCode::Call || assertion.args != [lo, hi, 1] {
        return Err("identity observer must feed Assert before the envelope");
    }
    child.clear(param);
    child.clear(table);
    let envelope_const = child.literal(Value::Bytes(envelope.to_vec().into())).addr();
    child.ret();
    Ok(Seal {
        dispatch: call.ip,
        entry,
        decoder,
        param,
        hidden,
        lexical,
        staged_literal,
        other_const,
        other_slot,
        other_clear,
        store_operand,
        store_call,
        identity_assert: assertion.ip,
        envelope_const,
        decoder_asserts,
    })
}

fn roundtrip(p: &Program) -> Program {
    let p = decode_program(&vm::encode_program(p).unwrap()).unwrap();
    validate_program(&p, 0).unwrap();
    p
}

fn ldc(p: &mut Program, ip: usize, constant: usize) {
    assert_eq!(p.code[ip], OpCode::Ldc as u8);
    p.code[ip + 1..ip + 5].copy_from_slice(&u32::try_from(constant).unwrap().to_le_bytes());
}

fn assert_fault(vm: &mut Vm, message: &str, depth: usize, assertion_ip: Option<usize>) {
    let error = vm.run().unwrap_err();
    assert!(
        matches!(&error, VmError::HostError(actual) if actual == message),
        "{error:?}"
    );
    assert_eq!(vm.call_depth(), depth);
    if let Some(ip) = assertion_ip {
        assert_eq!(vm.ip(), ip + 1 + OpCode::Call.operand_len());
        // Core leaves the failing Assert's operand on the active stack.
        // Exactly one false here is the consumed predicate's fault residue,
        // not a completion (and nothing else may have been projected).
        assert_eq!(vm.stack(), &[Value::Bool(false)]);
    }
    println!(
        "fault: {error:?}; ip={} depth={} stack={:?}",
        vm.ip(),
        depth,
        vm.stack()
    );
}

#[test]
fn mutations_fault_or_preserve_raw_payload() {
    for (name, envelope, _) in CASES {
        let p = emit(&Scratch::new(), &fixture(name));
        let seal = audit(&p, envelope).unwrap();
        let mut wrong_identity = p.clone();
        ldc(&mut wrong_identity, seal.other_clear, seal.other_const);
        wrong_identity.code[seal.store_operand + 1] = seal.other_slot;
        println!("store the independently allocated userdata");
        assert_fault(
            &mut replay(roundtrip(&wrong_identity)),
            "assertion failed",
            1,
            Some(seal.identity_assert),
        );

        let mut missing = p.clone();
        let index = missing.constants.len();
        missing.constants.push(Value::Float(7.0));
        ldc(&mut missing, seal.staged_literal, index);
        println!("stage an unallocated ID");
        let mut vm = replay(roundtrip(&missing));
        assert_fault(&mut vm, "missing userdata local", 1, None);
        assert_eq!(vm.ip(), seal.store_call + 1 + OpCode::Call.operand_len());

        let mut wrong_schema = p.clone();
        wrong_schema.constants[seal.envelope_const] = Value::Bool(false);
        let mut vm = replay(roundtrip(&wrong_schema));
        let err = vm.run().unwrap_err();
        assert!(
            matches!(err, VmError::TypeMismatch("callable return schema")),
            "{err:?}"
        );
        assert!(vm.stack().is_empty());
        println!("Ret schema fault: {err:?}; stack={:?}", vm.stack());

        let mut bypass = p.clone();
        let start = seal.identity_assert;
        bypass.code[start..start + 4].copy_from_slice(&[
            OpCode::Pop as u8,
            OpCode::Nop as u8,
            OpCode::Nop as u8,
            OpCode::Nop as u8,
        ]);
        let bypass = roundtrip(&bypass);
        assert_eq!(
            audit(&bypass, envelope).unwrap_err(),
            "identity observer must feed Assert before the envelope"
        );
        let mut vm = replay(bypass);
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        assert_eq!(vm.stack(), expected_stack(envelope));
        println!("static audit rejected identity bypass although it Halted");

        let status = envelope[0];
        let wrong_status = if status == 1 { 0 } else { 1 };
        let failures: &[(&str, &[u8], usize)] = if envelope.len() == 3 {
            &[
                ("length", &[0, 1], 0),
                ("tag", &[1, 1, 0], 1),
                ("arity", &[0, 2, 0], 2),
                ("marker", &[0, 1, 1], 3),
            ]
        } else {
            &[
                ("minimum length", &[status, 2, 0], 0),
                ("status", &[wrong_status, 2, 2, 0, 0, 255], 1),
                ("arity", &[status, 1, 2, 0, 0, 255], 2),
                ("inconsistent N", &[status, 2, 1, 0, 0, 255], 3),
                ("consistent but unsealed N", &[status, 2, 1, 0, 255], 4),
                ("marker", &[status, 2, 2, 1, 0, 255], 5),
            ]
        };
        for (field, bytes, check) in failures {
            println!("{name}: corrupt {field}: {bytes:?}");
            let mut mutant = p.clone();
            mutant.constants[seal.envelope_const] = Value::Bytes(bytes.to_vec().into());
            assert_fault(
                &mut replay(roundtrip(&mutant)),
                "assertion failed",
                0,
                Some(seal.decoder_asserts[*check]),
            );
        }

        if envelope.len() > 3 {
            let changed = [status, 2, 2, 0, 0, 254];
            let mut mutant = p.clone();
            mutant.constants[seal.envelope_const] = Value::Bytes(changed.to_vec().into());
            let mut vm = replay(roundtrip(&mutant));
            assert_eq!(vm.run().unwrap(), VmStatus::Halted);
            assert_eq!(vm.stack(), expected_stack(&changed));
            println!("one payload byte changed: {:?}", vm.stack());
        }
    }
}

#[test]
fn fuel_and_epoch_suspend_without_completion() {
    for (name, envelope, _) in CASES {
        let p = emit(&Scratch::new(), &fixture(name));
        let seal = audit(&p, envelope).unwrap();
        let mut fuel = (1..=128)
            .find_map(|credits| {
                let mut vm = replay(p.clone());
                vm.set_fuel_check_interval(1).unwrap();
                vm.set_fuel(credits);
                (vm.run().unwrap() == VmStatus::Yielded && vm.ip() == seal.dispatch).then_some(vm)
            })
            .expect("root CallValue predecode Fuel yield");
        assert_eq!(fuel.last_yield_reason(), Some(VmYieldReason::Fuel));
        assert_eq!(fuel.call_depth(), 0);
        let [Value::Callable(callee), Value::Float(0.0)] = fuel.stack() else {
            panic!("staged operands: {:?}", fuel.stack())
        };
        for slot in [seal.hidden, seal.lexical] {
            assert!(
                matches!(&fuel.locals()[usize::from(slot)], Value::Callable(local) if std::sync::Arc::ptr_eq(callee, local))
            );
        }
        println!(
            "root predecode: ip={} depth={} stack={:?}",
            fuel.ip(),
            fuel.call_depth(),
            fuel.stack()
        );

        // One credit for root predecode, one for interpreter dispatch; the
        // enter_script_frame charge then suspends at the installed child IP.
        fuel.recharge_fuel(2).unwrap();
        assert_eq!(fuel.run().unwrap(), VmStatus::Yielded);
        assert_eq!(fuel.last_yield_reason(), Some(VmYieldReason::Fuel));
        assert_eq!((fuel.ip(), fuel.call_depth()), (seal.entry, 1));
        assert_eq!(
            fuel.locals()[fuel.program().local_count + usize::from(seal.param)],
            Value::Float(0.0)
        );
        assert!(fuel.stack().is_empty());
        println!(
            "child entry charge: ip={} depth={}",
            fuel.ip(),
            fuel.call_depth()
        );

        for _ in 0..128 {
            if fuel.ip() == seal.decoder {
                break;
            }
            fuel.recharge_fuel(1).unwrap();
            assert_eq!(fuel.run().unwrap(), VmStatus::Yielded);
            assert_eq!(fuel.last_yield_reason(), Some(VmYieldReason::Fuel));
        }
        assert_eq!((fuel.ip(), fuel.call_depth()), (seal.decoder, 0));
        assert_eq!(fuel.stack(), &[Value::Bytes(envelope.to_vec().into())]);
        println!(
            "post-Ret predecode: ip={} depth={} stack={:?}",
            fuel.ip(),
            fuel.call_depth(),
            fuel.stack()
        );
        fuel.recharge_fuel(128).unwrap();
        assert_eq!(fuel.run().unwrap(), VmStatus::Halted);
        assert_eq!(fuel.stack(), expected_stack(envelope));
        println!("same VM after recharge: {:?}", fuel.stack());

        let mut epoch = replay(p);
        epoch.set_epoch_check_interval(1).unwrap();
        epoch.set_epoch_deadline(1).unwrap();
        epoch.increment_epoch();
        assert_eq!(epoch.run().unwrap(), VmStatus::Yielded);
        assert_eq!(epoch.last_yield_reason(), Some(VmYieldReason::Epoch));
        assert!(epoch.stack().is_empty());
        println!(
            "independent Epoch yield: ip={}, reason={:?}",
            epoch.ip(),
            epoch.last_yield_reason()
        );
    }
}

#[test]
fn normal_completion_seal_refuses_other_shapes() {
    let source = fs::read_to_string(fixture("completion-pair.lua")).unwrap();
    let scratch = Scratch::new();
    let path = scratch.0.join("refused.lua");
    for (from, to) in [
        ("t[1] = proxy", "t[1] = other"),
        ("t[1] = proxy", "t[1] = original"),
        ("t[1] = proxy", "t[2] = proxy"),
        ("t[1]", "t[2]"),
        (
            "assert(rawequal(t[1], proxy))",
            "assert(rawequal(t[2], proxy))",
        ),
        (
            "assert(rawequal(t[1], proxy))",
            "assert(rawequal(t[1], other))",
        ),
        ("assert(rawequal(t[1], proxy))", "assert(true)"),
        (
            "assert(rawequal(t[1], proxy))",
            "assert(rawequal(t[1], proxy), 'message')",
        ),
        ("assert(rawequal(t[1], proxy))", "rawequal(t[1], proxy)"),
        (
            "assert(rawequal(t[1], proxy))",
            "local assert = proxy\n    assert(rawequal(t[1], proxy))",
        ),
        (r#"return false, "\000\255""#, "return true, 'abc'"),
        (r#"return false, "\000\255""#, "return false, proxy"),
        (r#"return false, "\000\255""#, "return false, 'a', 'b'"),
        (r#"return false, "\000\255""#, "error('guest error')"),
        ("return check(original)", "return pcall(check, original)"),
        (
            "return check(original)",
            "check(original)\nreturn check(original)",
        ),
        (
            "return check(original)",
            "local alias = check\nreturn alias(original)",
        ),
    ] {
        let changed = source.replace(from, to);
        assert_ne!(changed, source);
        fs::write(&path, changed).unwrap();
        assert!(
            compile_source_file_with_options(&path, strict_lua_compile_options().unwrap()).is_err(),
            "admitted: {to}"
        );
    }
}

#[test]
fn payload_length_boundaries() {
    let source = fs::read_to_string(fixture("completion-pair.lua")).unwrap();
    let scratch = Scratch::new();
    for n in [0, 255, 256] {
        let path = scratch.0.join(format!("payload-{n}.lua"));
        let edited = source.replace(r"\000\255", &"x".repeat(n));
        assert_ne!(edited, source);
        fs::write(&path, edited).unwrap();
        if n == 256 {
            assert!(
                compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
                    .is_err()
            );
        } else {
            let p = emit(&Scratch::new(), &path);
            let payload = vec![b'x'; n];
            let mut envelope = vec![0, 2, u8::try_from(n).unwrap(), 0];
            envelope.extend_from_slice(&payload);
            audit(&p, &envelope).unwrap();
            let mut vm = replay(p);
            assert_eq!(vm.run().unwrap(), VmStatus::Halted);
            assert_eq!(
                vm.stack(),
                &[Value::Bool(false), Value::Bytes(payload.into())]
            );
        }
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-userdata")
        .join(name)
}

fn expected_stack(envelope: &[u8]) -> Vec<Value> {
    match envelope {
        [0, 1, 0] => vec![],
        [0 | 1, 2, _, 0, payload @ ..] => {
            vec![Value::Bool(false), Value::Bytes(payload.to_vec().into())]
        }
        _ => panic!("unexpected test envelope: {envelope:?}"),
    }
}

#[test]
fn vmbc_provenance_and_replay() {
    for (name, envelope, _) in CASES {
        let p = emit(&Scratch::new(), &fixture(name));
        audit_imports(&p);
        let seal = audit(&p, envelope).unwrap();
        println!("decoded completion provenance: {seal:?}");
        let mut vm = replay(p);
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        assert_eq!(vm.stack(), expected_stack(envelope));
    }
}

#[test]
fn sealed_result_error_halts_with_raw_payload() {
    let output = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(fixture("completion-result-error.lua"))
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    println!(
        "CLI exit={:?}; stdout={stdout:?}; stderr={stderr:?}",
        output.status.code()
    );
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(stderr.is_empty(), "{stderr}");
    assert_eq!(stdout, "vm halted\nstack: [Bool(false), Bytes([0, 255])]\n");
}

#[test]
fn result_seal_refuses_other_shapes() {
    let source = fs::read_to_string(fixture("completion-result-error.lua")).unwrap();
    let scratch = Scratch::new();
    let path = scratch.0.join("refused-result.lua");
    let error = r#"error("\000\255", 0)"#;
    let finish = "return pcall(check, original)";
    let oversize = format!("error('{}', 0)", "x".repeat(256));
    let cases = [
        ("original", "pcall"), // The root's userdata shadows pcall.
        ("local other =", "local error ="),
        (finish, "return pcall(original, original)"),
        (finish, "return pcall(check, check)"),
        (finish, "return pcall(check)"),
        (finish, "return pcall(check, original, original)"),
        (finish, "return xpcall(check, original)"),
        (finish, "return check(original)"),
        (
            finish,
            "pcall(check, original)\nreturn pcall(check, original)",
        ),
        (error, r#"error("\000\255")"#),
        (error, r#"error("\000\255", 1)"#),
        (error, r#"error("\000\255", 0 + 0)"#),
        (error, r#"error("\000\255", 0, 0)"#),
        (error, "error(proxy, 0)"),
        (error, "error(123, 0)"),
        (error, "error('a' .. 'b', 0)"),
        (error, &oversize),
        (error, "return false, 'normal'"),
        (error, "error('first', 0)\n    error('second', 0)"),
    ];
    for (from, to) in cases {
        let changed = source.replace(from, to);
        assert_ne!(changed, source);
        fs::write(&path, changed).unwrap();
        assert!(
            compile_source_file_with_options(&path, strict_lua_compile_options().unwrap()).is_err(),
            "admitted: {to}"
        );
    }
}

#[test]
fn cli_halts_with_exact_completion_width() {
    let outputs = CASES.map(|(name, _, _)| {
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
    for (output, (_, _, expected)) in outputs.into_iter().zip(CASES) {
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("vm halted\nstack: {expected}\n")
        );
    }
}
