use super::*;
use std::collections::BTreeMap;
use std::sync::Arc;
use vm::{BuiltinFunction, CallableKind, JitConfig, OpCode, TypeSchema, VmYieldReason};

#[derive(Debug)]
pub(super) struct Insn<'a> {
    pub(super) ip: usize,
    pub(super) op: OpCode,
    pub(super) args: &'a [u8],
}
impl Insn<'_> {
    fn next(&self) -> usize {
        self.ip + 1 + self.args.len()
    }
    pub(super) fn addr(&self) -> usize {
        u32::from_le_bytes(self.args.try_into().unwrap()) as usize
    }
    fn call(&self) -> Option<u16> {
        (self.op == OpCode::Call).then(|| u16::from_le_bytes(self.args[..2].try_into().unwrap()))
    }
    pub(super) fn slot(&self) -> Option<u8> {
        matches!(self.op, OpCode::Ldloc | OpCode::Stloc).then(|| self.args[0])
    }
}

pub(super) fn decode(program: &Program) -> Vec<Insn<'_>> {
    let mut ip = 0;
    let mut out = Vec::new();
    while ip < program.code.len() {
        let op = OpCode::try_from(program.code[ip]).unwrap();
        let next = ip + 1 + op.operand_len();
        out.push(Insn {
            ip,
            op,
            args: &program.code[ip + 1..next],
        });
        ip = next;
    }
    out
}

#[derive(Debug)]
struct Dispatch {
    hidden: u8,
    lexical: u8,
    args: [u8; 2],
    first_arg_ip: usize,
    second_arg_ip: usize,
    call_ip: usize,
}

fn dispatch(program: &Program, width: usize) -> Dispatch {
    let [binding] = program.root_callable_bindings.as_slice() else {
        panic!("one root binding")
    };
    let [prototype] = program.callable_prototypes.as_slice() else {
        panic!("one prototype")
    };
    let [function] = program.script_functions.as_slice() else {
        panic!("one script function")
    };
    let hidden = u8::try_from(binding.local_slot).unwrap();
    assert_eq!(binding.prototype_id, 0);
    assert_eq!(prototype.target, vm::CallableTarget::ScriptFunction(0));
    assert_eq!(prototype.kind, CallableKind::FunctionItem);
    assert_eq!(prototype.arity, 2);
    assert_eq!(prototype.parameter_slots.len(), 2);
    assert!(
        prototype.capture_source_slots.is_empty()
            && prototype.capture_slots.is_empty()
            && prototype.capture_modes.is_empty()
    );
    assert_eq!(
        prototype.schema,
        Some(TypeSchema::Callable {
            params: vec![TypeSchema::Float; 2],
            result: Box::new(TypeSchema::ArrayTuple(vec![TypeSchema::Float; width])),
        })
    );
    assert_eq!(prototype.self_slot, Some(binding.local_slot));
    assert_eq!(program.local_count, usize::from(hidden) + 1);
    assert_eq!(prototype.frame_local_count, program.local_count);
    let decoded = decode(program);
    let root_end = decoded.partition_point(|i| i.ip < function.entry_ip as usize);
    let (root, child) = decoded.split_at(root_end);
    let [(materialize, load)] = root
        .iter()
        .enumerate()
        .filter(|(_, i)| i.op == OpCode::Ldloc && i.slot() == Some(hidden))
        .collect::<Vec<_>>()[..]
    else {
        panic!("one hidden load")
    };
    let store = &root[materialize + 1];
    let lexical = store.slot().unwrap();
    assert_eq!(store.op, OpCode::Stloc);
    assert!(lexical < hidden);
    assert!(!prototype.parameter_slots.contains(&u16::from(lexical)));
    let [(index, call)] = root
        .iter()
        .enumerate()
        .filter(|(_, i)| i.op == OpCode::CallValue)
        .collect::<Vec<_>>()[..]
    else {
        panic!("one lexical dispatch")
    };
    assert_eq!(call.args, [2]);
    assert!(materialize + 1 < index - 3);
    let prefix = &root[index - 3..index];
    assert!(prefix.iter().all(|i| i.op == OpCode::Ldloc));
    assert_eq!(prefix[0].args, [lexical]);
    let args = [prefix[1].args[0], prefix[2].args[0]];
    assert_ne!(args[0], args[1]);
    for &arg in &args {
        assert!(arg < hidden && arg != lexical);
    }
    let stores = args.map(|arg| {
        root[..index - 3]
            .iter()
            .rposition(|i| i.op == OpCode::Stloc && i.slot() == Some(arg))
            .unwrap()
    });
    assert!(stores[0] < stores[1] && stores[1] < index - 3);
    assert!(decoded.iter().all(
        |i| i.op != OpCode::CallScript && !(i.op == OpCode::Stloc && i.slot() == Some(hidden))
    ));
    assert_eq!(
        root.iter()
            .filter(|i| i.op == OpCode::Ldloc && i.slot() == Some(lexical))
            .count(),
        1
    );
    let mut drops = 0;
    for (pos, i) in root.iter().enumerate().skip(materialize + 2) {
        if i.op == OpCode::Stloc && i.slot() == Some(lexical) {
            drops += 1;
            assert!(
                pos > index
                    && root[pos - 1].op == OpCode::Ldc
                    && matches!(program.constants[root[pos - 1].addr()], Value::Null)
            );
        }
    }
    assert!(drops <= 1, "at most one lexical Null drop");
    assert!(child.iter().all(
        |i| !matches!(i.slot(), Some(s) if s == hidden || s == lexical)
            && i.op != OpCode::CallValue
    ));
    println!(
        "materialize: {load:?}; {store:?}; dispatch: {prefix:?}; {call:?}; frame={}",
        program.local_count
    );
    Dispatch {
        hidden,
        lexical,
        args,
        first_arg_ip: prefix[1].ip,
        second_arg_ip: prefix[2].ip,
        call_ip: call.ip,
    }
}

fn path_widths(program: &Program) -> Vec<(usize, usize)> {
    let [function] = program.script_functions.as_slice() else {
        panic!("one function")
    };
    let instructions: BTreeMap<_, _> = decode(program)
        .into_iter()
        .filter(|i| (function.entry_ip as usize..function.end_ip as usize).contains(&i.ip))
        .map(|i| (i.ip, i))
        .collect();
    let mut work = vec![(function.entry_ip as usize, 0, 0)];
    let mut widths = Vec::new();
    while let Some((ip, new, push)) = work.pop() {
        let i = &instructions[&ip];
        let new = new + usize::from(i.call() == Some(BuiltinFunction::ArrayNew.call_index()));
        let push = push + usize::from(i.call() == Some(BuiltinFunction::ArrayPush.call_index()));
        let mut edge = |next| {
            assert!(next > ip, "callee contains a cycle");
            work.push((next, new, push));
        };
        match i.op {
            OpCode::Br => edge(i.addr()),
            OpCode::Brfalse => {
                edge(i.addr());
                edge(i.next());
            }
            OpCode::Ret => widths.push((new, push)),
            _ => edge(i.next()),
        }
    }
    widths
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-float-producer")
        .join(name)
}
pub(super) fn replay(program: Program) -> Vm {
    let mut vm = Vm::new_with_jit_config(
        program,
        JitConfig {
            enabled: false,
            ..JitConfig::default()
        },
    );
    let mut owner = HostFunctionRegistry::new();
    pd_vm_compat_frontends::register_lua_hosts(&mut owner).unwrap();
    owner.bind_vm_cached(&mut vm).unwrap();
    vm
}
fn equal_roundtrip(p: &Program, r: &Program) {
    assert_eq!(p.code, r.code);
    assert_eq!(p.root_callable_bindings, r.root_callable_bindings);
    assert_eq!(p.local_count, r.local_count);
    assert_eq!(p.callable_prototypes, r.callable_prototypes);
    assert_eq!(p.script_functions, r.script_functions);
    assert_eq!(p.function_regions, r.function_regions);
    assert_eq!(p.host_import_schemas(), r.host_import_schemas());
}
fn constant_index(instruction: &Insn<'_>) -> usize {
    assert_eq!(instruction.op, OpCode::Ldc);
    instruction.addr()
}
fn assert_projections(program: &Program, seal: &Dispatch, width: usize) {
    let code = decode(program);
    let end = program.script_functions[0].entry_ip as usize;
    let call = code.iter().position(|i| i.ip == seal.call_ip).unwrap();
    let tuple = &code[call + 1];
    assert_eq!(tuple.op, OpCode::Stloc);
    let gets = code
        .iter()
        .enumerate()
        .filter(|(_, i)| i.call() == Some(BuiltinFunction::Get.call_index()))
        .collect::<Vec<_>>();
    assert_eq!(gets.len(), width);
    let (last, _) = gets.last().unwrap();
    assert!(
        code[call + 1..=*last]
            .iter()
            .all(|i| !matches!(i.op, OpCode::Br | OpCode::Brfalse | OpCode::Ret))
    );
    for (projection, (p, get)) in gets.into_iter().enumerate() {
        assert!(p >= call + 4);
        assert!(get.ip < end);
        assert_eq!(get.args[2], 2);
        assert_eq!(code[p - 2].op, OpCode::Ldloc);
        assert_eq!(code[p - 2].args, tuple.args);
        assert_eq!(
            program.constants[constant_index(&code[p - 1])],
            Value::Int(projection as i64)
        );
        assert_eq!(code[p + 1].op, OpCode::Stloc);
    }
}

fn effect_calls(p: &Program) -> Vec<(&str, usize)> {
    decode(p)
        .iter()
        .filter_map(|i| {
            let import = p.imports.get(usize::from(i.call()?))?;
            matches!(
                import.name.as_str(),
                "lua_internal::raw_len" | "lua_internal::collect"
            )
            .then_some((import.name.as_str(), i.ip))
        })
        .collect()
}

#[test]
fn emitted_tuple_paths_and_ordered_host_calls_bind_and_replay() {
    for (name, width, paths, suffix) in [
        ("w1.lua", 1, 2, "w1"),
        ("w2.lua", 2, 2, "w2"),
        ("w3.lua", 3, 2, "w3"),
        ("order.lua", 1, 1, "order"),
    ] {
        let p = emit(&Scratch::new(), &fixture(name));
        let source =
            compile_source_file_with_options(fixture(name), strict_lua_compile_options().unwrap())
                .unwrap()
                .program;
        equal_roundtrip(&source, &p);
        let roundtrip = decode_program(&vm::encode_program(&p).unwrap()).unwrap();
        validate_program(&roundtrip, 0).unwrap();
        equal_roundtrip(&p, &roundtrip);
        let seal = dispatch(&p, width);
        let widths = path_widths(&p);
        assert_eq!(
            widths,
            vec![(1, width); paths],
            "{name} callee return paths"
        );
        assert_projections(&p, &seal, width);
        let catalog = crate::host_owner::catalog().unwrap();
        for (import, schema) in p.imports.iter().zip(p.host_import_schemas()) {
            let expected =
                HostImportSchema::from_function(&catalog, catalog.function(&import.name).unwrap());
            assert_eq!(schema.as_ref(), Some(&expected));
        }
        let registry = HostFunctionRegistry::new();
        assert!(
            matches!(registry.prepare_shared_plan_with_schemas(&p.imports, p.host_import_schemas()), Err(VmError::UnboundImport(name)) if name == p.imports[0].name)
        );
        let mut unbound = Vm::new(p.clone());
        let entry = unbound.ip();
        assert!(matches!(unbound.run(), Err(VmError::InvalidCall(0))));
        assert_eq!(unbound.ip(), entry);
        assert!(unbound.stack().is_empty());
        let code = decode(&p);
        let effects = effect_calls(&p);
        if suffix == "order" {
            let [
                ("lua_internal::raw_len", first),
                ("lua_internal::collect", second),
                ("lua_internal::raw_len", after),
            ] = effects.as_slice()
            else {
                panic!("wrong effect counts/order: {effects:?}")
            };
            let stores = seal.args.map(|arg| {
                code.iter()
                    .rev()
                    .find(|i| {
                        i.ip < seal.first_arg_ip && i.op == OpCode::Stloc && i.slot() == Some(arg)
                    })
                    .unwrap()
                    .ip
            });
            assert!(*first < stores[0] && stores[0] < *second && *second < stores[1]);
            assert!(stores[1] < seal.first_arg_ip && seal.call_ip < *after);
        } else {
            assert!(effects.is_empty());
        }
        let mut vm = replay(roundtrip);
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        assert_eq!(
            vm.stack(),
            &[Value::String(format!("producer-float:{suffix}").into())]
        );
        println!(
            "{name}: paths={widths:?}; effects={effects:?}; Halt {:?}",
            vm.stack()
        );
    }
}

#[test]
fn dispatch_faults_and_predispatch_fuel_resume_on_the_same_vm() {
    let p = emit(&Scratch::new(), &fixture("w1.lua"));
    let seal = dispatch(&p, 1);
    let mut arity = p.clone();
    arity.code[seal.second_arg_ip..seal.second_arg_ip + 2].fill(OpCode::Nop as u8);
    arity.code[seal.call_ip + 1] = 1;
    validate_program(&arity, 0).unwrap();
    let mut vm = replay(decode_program(&vm::encode_program(&arity).unwrap()).unwrap());
    let error = vm.run().unwrap_err();
    assert!(
        matches!(
            error,
            VmError::CallableArityMismatch {
                prototype_id: 0,
                expected: 2,
                got: 1
            }
        ),
        "{error:?}"
    );
    assert_eq!(vm.call_depth(), 0);
    println!("paired arity mutation: {error:?}");
    let mut wrong_type = p.clone();
    let code = decode(&p);
    let store = code
        .iter()
        .position(|i| i.op == OpCode::Stloc && i.slot() == Some(seal.args[0]))
        .unwrap();
    let arg = constant_index(&code[store - 1]);
    assert_eq!(p.constants[arg], Value::Float(10.0));
    wrong_type.constants[arg] = Value::Bool(false);
    validate_program(&wrong_type, 0).unwrap();
    let mut vm = replay(decode_program(&vm::encode_program(&wrong_type).unwrap()).unwrap());
    let error = vm.run().unwrap_err();
    assert!(
        matches!(error, VmError::TypeMismatch("callable argument schema")),
        "{error:?}"
    );
    assert_eq!(vm.call_depth(), 0);
    println!("Float schema mutation: {error:?}");
    let mut unlimited = replay(p.clone());
    assert_eq!(unlimited.run().unwrap(), VmStatus::Halted);
    let mut paused = (1..=128)
        .find_map(|budget| {
            let mut vm = replay(p.clone());
            vm.set_fuel_check_interval(1).unwrap();
            vm.set_fuel(budget);
            if vm.run().unwrap() != VmStatus::Yielded || vm.ip() != seal.call_ip {
                return None;
            }
            assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
            assert_eq!(vm.call_depth(), 0);
            println!(
                "fuel={budget}; predecode ip={}; stack={:?}",
                vm.ip(),
                vm.stack()
            );
            Some(vm)
        })
        .expect("bounded predecode CallValue fuel yield");
    let h = usize::from(seal.hidden);
    let l = usize::from(seal.lexical);
    let (
        Value::Callable(hidden),
        Value::Callable(lexical),
        [
            Value::Callable(operand),
            Value::Float(10.0),
            Value::Float(1.0),
        ],
    ) = (&paused.locals()[h], &paused.locals()[l], paused.stack())
    else {
        panic!("uninstalled child with both staged arguments")
    };
    assert!(Arc::ptr_eq(hidden, lexical) && Arc::ptr_eq(hidden, operand));
    let original = hidden.clone();
    paused.recharge_fuel(512).unwrap();
    assert_eq!(paused.run().unwrap(), VmStatus::Halted);
    let Value::Callable(after) = &paused.locals()[h] else {
        panic!("hidden root retired")
    };
    assert!(Arc::ptr_eq(&original, after));
    assert!(match &paused.locals()[l] {
        Value::Null => true,
        Value::Callable(a) => Arc::ptr_eq(&original, a),
        _ => false,
    });
    assert_eq!(paused.stack(), unlimited.stack());
    assert!(matches!(paused.stack(), [Value::String(s)] if s.as_ref() == "producer-float:w1"));
    println!("same-VM resumed Halt {:?}", paused.stack());
}

#[test]
fn structural_audit_detects_surplus_push_and_discarded_collection() {
    let p = emit(&Scratch::new(), &fixture("order.lua"));
    let code = decode(&p);
    let entry = p.script_functions[0].entry_ip as usize;
    let [push] = code
        .iter()
        .filter(|i| i.ip >= entry && i.call() == Some(BuiltinFunction::ArrayPush.call_index()))
        .collect::<Vec<_>>()[..]
    else {
        panic!("one original push")
    };
    assert!(
        code.iter()
            .filter(|i| matches!(i.op, OpCode::Br | OpCode::Brfalse))
            .all(|i| i.addr() < push.next())
    );
    // Append the already evaluated surplus Float (99) after the prefix push.
    let surplus = code
        .iter()
        .find(|i| {
            i.ip >= entry && i.op == OpCode::Ldc && p.constants[i.addr()] == Value::Float(99.0)
        })
        .unwrap();
    let store = code.iter().find(|i| i.ip == surplus.next()).unwrap();
    assert_eq!(store.op, OpCode::Stloc);
    let mut mutated = p.clone();
    let mut extra = vec![OpCode::Ldloc as u8, store.args[0], OpCode::Call as u8];
    extra.extend_from_slice(push.args);
    mutated
        .code
        .splice(push.next()..push.next(), extra.iter().copied());
    mutated.script_functions[0].end_ip += extra.len() as u32;
    mutated
        .function_regions
        .iter_mut()
        .filter(|r| r.start_ip as usize == entry)
        .for_each(|r| r.end_ip += extra.len() as u32);
    // Debug/type hints refer to original instruction positions; do not use them
    // as runtime evidence for this deliberate structural control.
    mutated.debug = None;
    mutated.type_map = None;
    let mutated = decode_program(&vm::encode_program(&mutated).unwrap()).unwrap();
    validate_program(&mutated, 0).unwrap();
    assert_eq!(path_widths(&p), vec![(1, 1)]);
    assert_eq!(path_widths(&mutated), vec![(1, 2)]);
    let mut vm = replay(mutated);
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert!(matches!(vm.stack(), [Value::String(s)] if s.as_ref() == "producer-float:order"));
    println!(
        "extra push: width audit rejects (1, 2); unchanged Halt {:?}",
        vm.stack()
    );

    let scratch = Scratch::new();
    let source = include_str!("../fixtures/luajit/strict-float-producer/order.lua").replace(
        "local after = rawlen(weak)",
        "local ignored = collectgarbage('collect')\nlocal after = rawlen(weak)",
    );
    let source_path = scratch.0.join("discarded-collection.lua");
    fs::write(&source_path, source).unwrap();
    let duplicate = emit(&scratch, &source_path);
    let names = effect_calls(&duplicate)
        .into_iter()
        .map(|(name, _)| name)
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "lua_internal::raw_len",
            "lua_internal::collect",
            "lua_internal::collect",
            "lua_internal::raw_len"
        ]
    );
    let mut vm = replay(duplicate.clone());
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert!(matches!(vm.stack(), [Value::String(s)] if s.as_ref() == "producer-float:order"));
    println!(
        "discarded collection: count audit rejects {names:?}; unchanged Halt {:?}",
        vm.stack()
    );
}
