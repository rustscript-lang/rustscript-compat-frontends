//! Source, VMBC, and runtime qualification for the detached capture route.
use super::*;
use owner::detached_inner_capture as detached;

fn detached_fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "tests/fixtures/luajit/strict-detached-inner-capture/{name}.lua"
    ))
}

#[test]
fn source_cli_seals_only_detached_named_shape() {
    use super::super::plan::{Phase, PlanErrorKind};
    for name in [
        "bracket-read",
        "bracket-clear",
        "no-detach",
        "wrong-clear-key",
        "wrong-callee",
    ] {
        let path = detached_fixture(name);
        let source = fs::read_to_string(&path).unwrap();
        assert!(
            vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
                .is_err()
        );
        let err =
            super::super::plan::seal_source(&source, &super::super::catalog()).expect_err(name);
        assert_eq!(err.phase, Phase::Plan);
        assert_eq!(
            (err.span.start, err.span.end, err.line, err.column),
            (73, 115, 5, 15)
        );
        assert!(matches!(
            err.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "non-table local initializer"
            }
        ));
    }
    let path = detached_fixture("named");
    let source = fs::read_to_string(&path).unwrap();
    let planned = super::super::plan::seal_source(&source, &super::super::catalog()).unwrap();
    let budget = planned.budget();
    assert_eq!(
        (
            budget.source_bytes,
            budget.blocks,
            budget.bindings,
            budget.call_sites,
            budget.host_calls,
            budget.ast_nodes,
            budget.plan_nodes,
            budget.locals,
            budget.instructions
        ),
        (371, 4, 6, 3, 11, 67, 67, 8, 18)
    );
    let ir = STRICT_LUA_PLUGIN.parse_source(&source).unwrap();
    assert_eq!(ir.locals, 8);
    let program = compile(&path);
    let bytes = vm::vmbc::encode_program(&program).unwrap();
    let work = std::env::temp_dir().join(format!("detached-capture-{}", std::process::id()));
    fs::create_dir(&work).unwrap();
    let cleanup = FixtureDir(work);
    let work = &cleanup.0;
    let output = work.join("named.vmbc");
    let cli = || Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"));
    let emitted = cli()
        .arg("--emit-vmbc")
        .arg(&output)
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        emitted.status.success(),
        "{}",
        String::from_utf8_lossy(&emitted.stderr)
    );
    assert!(emitted.stderr.is_empty());
    assert_eq!(fs::read(&output).unwrap(), bytes);
    let p = vm::vmbc::decode_program(&bytes).unwrap();
    check_imports(&p);
    let proof = detached::certify(&p).expect("full decoded root and child must certify");
    assert_eq!(
        (proof.install, proof.read, proof.held, proof.retired),
        (71, 117, 171, 232)
    );
    assert_eq!(
        (
            proof.owner,
            proof.captured,
            proof.issued,
            proof.orphan,
            proof.staged
        ),
        (0, 1, 2, 4, 6)
    );
    assert_eq!(p.local_count, 8);
    let child = &p.function_regions[1];
    assert_eq!((child.start_ip, child.end_ip), (251, 263));
    let prototype = &p.callable_prototypes[0];
    assert_eq!(prototype.capture_modes, [CaptureBindingMode::Copy]);
    assert_eq!(prototype.capture_source_slots, [1]);
    assert_eq!(prototype.capture_slots, [3]);
    let code = super::super::decode_vmbc(&p.code);
    let calls: Vec<_> = code
        .iter()
        .filter(|(_, op, _)| matches!(op, OpCode::Call | OpCode::CallValue))
        .map(|(ip, op, args)| (*ip, *op, args.as_slice()))
        .collect();
    use OpCode::{Call, CallValue};
    assert_eq!(
        calls,
        [
            (0, Call, &[0, 0, 0][..]),
            (6, Call, &[0, 0, 0]),
            (24, Call, &[1, 0, 3]),
            (35, Call, &[165, 255, 0]),
            (41, Call, &[166, 255, 2]),
            (45, Call, &[148, 255, 2]),
            (67, Call, &[3, 0, 5]),
            (80, Call, &[0, 0, 0]),
            (95, Call, &[1, 0, 3]),
            (113, Call, &[4, 0, 3]),
            (131, Call, &[1, 0, 3]),
            (167, Call, &[5, 0, 1]),
            (175, CallValue, &[0]),
            (228, Call, &[6, 0, 0]),
            (258, Call, &[2, 0, 2]),
        ]
    );
    let constants: Vec<_> = code
        .iter()
        .filter(|(_, op, _)| *op == OpCode::Ldc)
        .map(|(ip, _, operand)| {
            let index = u32::from_le_bytes(operand.as_slice().try_into().unwrap()) as usize;
            (*ip, index, &p.constants[index])
        })
        .collect();
    assert_eq!(
        constants
            .iter()
            .map(|(ip, i, _)| (*ip, *i))
            .collect::<Vec<_>>(),
        [
            (14, 0),
            (19, 1),
            (30, 2),
            (53, 3),
            (60, 4),
            (73, 5),
            (88, 6),
            (103, 3),
            (108, 4),
            (121, 3),
            (126, 7),
            (137, 8),
            (144, 9),
            (151, 10),
            (158, 11),
            (179, 12),
            (186, 13),
            (193, 14),
            (200, 15),
            (207, 16),
            (214, 17),
            (221, 18),
            (234, 19),
            (243, 20),
            (253, 0),
        ]
    );
    let text = |s: &str| Value::String(Arc::new(s.into()));
    let mut pool = vec![
        Value::Float(1.0),
        Value::Float(42.0),
        Value::Int(0),
        text("inner"),
        text("run"),
        Value::Null,
        text("self"),
    ];
    pool.resize(21, Value::Null);
    assert_eq!(p.constants, pool);
    assert_eq!(
        constants
            .iter()
            .map(|(_, i, _)| *i)
            .collect::<std::collections::BTreeSet<_>>(),
        (0..pool.len()).collect()
    );
    println!("budget={budget:?} proof={proof:?} constants={constants:?} code={code:?}");
    let ran = cli().arg(&path).output().unwrap();
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    assert!(ran.stderr.is_empty());
    assert_eq!(ran.stdout, b"vm halted\nstack: [Float(42.0)]\n");
    for name in [
        "bracket-read",
        "bracket-clear",
        "no-detach",
        "wrong-clear-key",
        "wrong-callee",
    ] {
        super::assert_bracket_near_miss(
            &detached_fixture(name),
            &work.join(format!("{name}.vmbc")),
        );
    }
    let old = compile(&super::fixture("named"));
    assert!(owner::certify(&old).is_some());
    assert!(detached::certify(&old).is_none());
    fs::remove_dir_all(work).unwrap();
}

struct FixtureDir(PathBuf);

impl Drop for FixtureDir {
    fn drop(&mut self) {
        // Own exactly this directory even if an assertion unwinds.
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn check_imports(program: &Program) {
    const MAIN: u64 = 5_570_620_328_088_824_542;
    let table = || Host::Array(Box::new(Host::Unknown));
    let callable = || Host::Callable {
        params: vec![],
        result: Box::new(Host::Float),
    };
    let expected = [
        ("new_table", vec![], Host::Unknown),
        (
            "set_edge",
            vec![
                ("from", Host::Unknown),
                ("key", Host::Unknown),
                ("to", Host::Unknown),
            ],
            Host::Unknown,
        ),
        (
            "read_number",
            vec![("owner", Host::Unknown), ("key", Host::Float)],
            Host::Float,
        ),
        (
            "install_detached_inner_capture",
            vec![
                ("outer", table()),
                ("outer_key", Host::String),
                ("inner", table()),
                ("inner_key", Host::String),
                ("callable", callable()),
            ],
            Host::Null,
        ),
        (
            "read_detached_inner_capture_callable",
            vec![
                ("outer", table()),
                ("outer_key", Host::String),
                ("inner_key", Host::String),
            ],
            callable(),
        ),
        (
            "collect_detached_inner_capture_held",
            vec![("callable", callable())],
            Host::Float,
        ),
        (
            "collect_detached_inner_capture_retired",
            vec![],
            Host::Float,
        ),
    ];
    assert_eq!(program.imports.len(), expected.len());
    let schemas = program.host_import_schemas();
    assert_eq!(schemas.len(), expected.len());
    const PRIVATE: u64 = 12_244_578_721_446_073_876;
    for (i, (name, params, result)) in expected.into_iter().enumerate() {
        let name = format!("lua_internal::{name}");
        let schema = schemas[i].as_ref().unwrap();
        assert_eq!(program.imports[i].name, name);
        assert_eq!(usize::from(program.imports[i].arity), params.len());
        assert_eq!(schema.name, name);
        assert_eq!(schema.return_type, result);
        assert_eq!(
            schema.fingerprint.as_u64(),
            if i < 3 { MAIN } else { PRIVATE }
        );
        assert_eq!(schema.params.len(), params.len());
        for (param, (name, ty)) in schema.params.iter().zip(params) {
            assert_eq!(
                (param.name.as_str(), &param.schema, param.passing),
                (name, &ty, HostParamPassing::Value)
            );
        }
    }
}

#[test]
fn decoded_certificate_refuses_changed_detach_and_dataflow() {
    let bytes = vm::vmbc::encode_program(&compile(&detached_fixture("named"))).unwrap();
    let fresh = || vm::vmbc::decode_program(&bytes).unwrap();
    assert!(detached::certify(&fresh()).is_some());
    for (reason, offset, operand) in [
        ("reader receiver", 102, 1),
        ("reader key", 104, 4),
        ("reader import", 114, 2),
        ("detach receiver", 120, 1),
        ("detach key", 122, 4),
        ("detach value", 127, 0),
        ("detach returned carrier", 136, 4),
        ("inner not cleared", 150, 0),
        ("held input", 166, 2),
        ("held store clobbers staged callable", 172, 6),
        ("call bypasses staging", 174, 2),
        ("wrong callvalue arity", 176, 1),
        ("run not cleared once", 220, 5),
        ("child capture load", 252, 0),
        ("child lookup key", 254, 1),
    ] {
        let mut p = fresh();
        assert_ne!(p.code[offset], operand, "{reason}");
        p.code[offset] = operand;
        // The duplicate run clear belongs to Core's lifetime pass; mutate
        // both stores to test absence of the required clear as a whole.
        if offset == 220 {
            assert_eq!(p.code[227], 6);
            p.code[227] = 5;
        }
        assert!(detached::certify(&p).is_none(), "{reason}");
        if let Ok(encoded) = vm::vmbc::encode_program(&p)
            && let Ok(decoded) = vm::vmbc::decode_program(&encoded)
        {
            assert!(
                detached::certify(&decoded).is_none(),
                "{reason} after decode"
            );
        }
    }
    let mut p = fresh();
    p.callable_prototypes[0].capture_modes[0] = CaptureBindingMode::Borrow;
    assert!(detached::certify(&p).is_none());
    let mut p = fresh();
    let mut schemas: Vec<_> = p
        .host_import_schemas()
        .iter()
        .cloned()
        .map(Option::unwrap)
        .collect();
    schemas[5].fingerprint = schemas[0].fingerprint;
    p = p.with_host_import_schemas(schemas).unwrap();
    let decoded = vm::vmbc::decode_program(&vm::vmbc::encode_program(&p).unwrap()).unwrap();
    assert!(detached::certify(&decoded).is_none());
}

const CALL_WIDTH: usize = 1 + OpCode::Call.operand_len();

struct RuntimeCase {
    program: Program,
    proof: detached::Proof,
    orphan_write: usize,
    detach: usize,
    invoke: usize,
    child_read: usize,
}

impl RuntimeCase {
    fn new() -> Self {
        let bytes = vm::vmbc::encode_program(&compile(&detached_fixture("named"))).unwrap();
        let program = vm::vmbc::decode_program(&bytes).unwrap();
        let proof = detached::certify(&program).unwrap();
        let code = super::super::decode_vmbc(&program.code);
        let set_edges: Vec<_> = code
            .iter()
            .filter_map(|(ip, op, args)| {
                (*op == OpCode::Call && super::super::call_import(args) == 1).then_some(*ip)
            })
            .collect();
        let [_, orphan_write, detach] = set_edges.try_into().unwrap();
        let invoke = code.iter().find(|row| row.1 == OpCode::CallValue).unwrap();
        assert_eq!(invoke.2, [0]);
        let invoke = invoke.0;
        let child_read = code
            .iter()
            .find(|(_, op, args)| *op == OpCode::Call && super::super::call_import(args) == 2)
            .unwrap()
            .0;
        Self {
            program,
            proof,
            orphan_write,
            detach,
            invoke,
            child_read,
        }
    }

    fn installing(&self, mode: Collection) -> (Vm, Issued, Issued, Weak<vm::CallableValue>) {
        let mut vm = bound(self.program.clone());
        if matches!(mode, Collection::Disabled) {
            host_owner::install(&mut vm, mode).unwrap();
        }
        at(&mut vm, self.proof.install - CALL_WIDTH, 0);
        let [
            outer,
            Value::String(outer_key),
            inner,
            Value::String(inner_key),
            Value::Callable(f),
        ] = host_args(&vm)
        else {
            panic!("expected real installation arguments");
        };
        assert_eq!((outer_key.as_str(), inner_key.as_str()), ("inner", "run"));
        let (outer, inner, f) = (outer.clone(), inner.clone(), Arc::downgrade(f));
        let (outer, inner) = (Issued::read(&mut vm, &outer), Issued::read(&mut vm, &inner));
        outer.live(&mut vm);
        inner.live(&mut vm);
        graph_size(&mut vm, 2, 1);
        (vm, outer, inner, f)
    }

    fn reading(&self, mode: Collection) -> (Vm, Graph) {
        let (mut vm, outer, inner, issued) = self.installing(mode);
        at(&mut vm, self.proof.install, 0);
        assert_eq!(vm.stack(), [Value::Null]);
        graph_size(&mut vm, 4, 5);
        let (closure, cell) = inspect(&mut vm, |h| {
            assert_eq!(
                h.read_nested_chain_inner(outer.table, "inner"),
                Ok(inner.table)
            );
            let (closure, found) = h.read_nested_chain_callable(inner.table, "run").unwrap();
            assert!(issued.ptr_eq(&Arc::downgrade(&found)));
            assert_eq!(h.read_upvalue(closure), Ok(inner.table));
            (closure, h.upvalue_of(closure).unwrap())
        });
        at(&mut vm, self.orphan_write + CALL_WIDTH, 0);
        let carrier = vm.stack().last().unwrap().clone();
        let orphan = Issued::read(&mut vm, &carrier);
        assert_eq!(
            inspect(&mut vm, |h| h.read_nested_chain_inner(orphan.table, "self")),
            Ok(orphan.table)
        );
        at(&mut vm, self.proof.read - CALL_WIDTH, 0);
        let [arg, Value::String(first), Value::String(second)] = host_args(&vm) else {
            panic!("expected real two-hop lookup arguments");
        };
        outer.assert_carrier(arg);
        assert_eq!((first.as_str(), second.as_str()), ("inner", "run"));
        graph_size(&mut vm, 5, 6);
        (
            vm,
            Graph {
                outer,
                inner,
                orphan,
                issued,
                closure,
                cell,
            },
        )
    }

    fn holding(&self, mode: Collection) -> (Vm, Graph) {
        let (mut vm, graph) = self.reading(mode);
        let p = self.proof;
        at(&mut vm, p.read, 0);
        graph.callable(vm.stack().first().unwrap());
        at(&mut vm, self.detach, 0);
        let [arg, Value::String(field), Value::Null] = host_args(&vm) else {
            panic!("expected real detach arguments");
        };
        graph.outer.assert_carrier(arg);
        assert_eq!(field.as_str(), "inner");
        at(&mut vm, self.detach + CALL_WIDTH, 0);
        graph.outer.assert_carrier(vm.stack().first().unwrap());
        graph.outer.live(&mut vm);
        assert_eq!(
            inspect(&mut vm, |h| h.named_value(graph.outer.table, "inner")),
            Ok(Value::Null)
        );
        graph_size(&mut vm, 5, 5);
        at(&mut vm, p.held - CALL_WIDTH, 0);
        root_frame(&vm);
        assert_eq!(vm.execution_frames().len(), 1);
        self.carriers_cleared(&vm);
        let [callable] = host_args(&vm) else {
            panic!("G1 takes only F");
        };
        assert_eq!(vm.stack().len(), 1);
        graph.callable(callable);
        graph.callable(&vm.locals()[p.staged]);
        completion(&mut vm, 0, 5, 0, 0);
        (vm, graph)
    }

    fn carriers_cleared(&self, vm: &Vm) {
        let p = self.proof;
        for slot in [p.owner, p.captured, p.issued, p.orphan] {
            assert_eq!(vm.locals()[slot], Value::Null, "carrier slot {slot}");
        }
    }

    fn collect_held(&self, vm: &mut Vm, graph: &Graph) {
        at(vm, self.proof.held, 0);
        assert_eq!(vm.stack(), [Value::Float(0.0)]);
        completion(vm, 1, 3, 3, 1);
        graph_size(vm, 3, 4);
        graph.outer.closed(vm);
        graph.orphan.closed(vm);
        graph.cycle_live(vm);
        println!(
            "G1: original O and X stale and tokens closed; F, C, I live; 4 edges (3 references)"
        );
    }

    fn enter_child(&self, vm: &mut Vm, graph: &Graph) {
        let entry = self.program.function_regions[1].start_ip as usize;
        let proto = &self.program.callable_prototypes[0];
        assert_eq!((vm.ip(), vm.call_depth()), (self.invoke, 0));
        at(vm, entry, 1);
        root_frame(vm);
        let frames = vm.execution_frames();
        let [root, child] = frames.as_slice() else {
            panic!("expected root and child");
        };
        assert_eq!(child.prototype_id, Some(0));
        assert_eq!(
            (
                child.local_base,
                child.operand_stack_base,
                child.local_count
            ),
            (root.local_count, 0, proto.frame_local_count)
        );
        assert_eq!(
            child.continuation,
            VmFrameContinuation::ResumeBytecode {
                return_ip: self.resume_ip()
            }
        );
        graph
            .inner
            .assert_carrier(&vm.locals()[child.local_base + usize::from(proto.capture_slots[0])]);
        at(vm, self.child_read, 1);
        let [owner, Value::Float(1.0)] = host_args(vm) else {
            panic!("expected ReadNumber(I, 1.0)");
        };
        graph.inner.assert_carrier(owner);
    }

    fn resume_ip(&self) -> usize {
        self.invoke + 1 + OpCode::CallValue.operand_len()
    }
}

fn host_args(vm: &Vm) -> &[Value] {
    let ip = vm.ip();
    assert_eq!(vm.program().code[ip], OpCode::Call as u8);
    let args = &vm.program().code[ip + 1..ip + CALL_WIDTH];
    let import = super::super::call_import(args);
    let argc = usize::from(args[2]);
    assert_eq!(
        vm.program().host_import_schemas()[import]
            .as_ref()
            .unwrap()
            .arity(),
        argc
    );
    let stack = vm.stack();
    &stack[stack.len().checked_sub(argc).unwrap()..]
}

struct Graph {
    outer: Issued,
    inner: Issued,
    orphan: Issued,
    issued: Weak<vm::CallableValue>,
    closure: heap::ClosureRef,
    cell: heap::UpvalueRef,
}

impl Graph {
    fn callable(&self, value: &Value) {
        assert!(matches!(value, Value::Callable(f) if self.issued.ptr_eq(&Arc::downgrade(f))));
    }

    fn cycle_live(&self, vm: &mut Vm) {
        self.inner.live(vm);
        inspect(vm, |h| {
            assert_eq!(h.upvalue_of(self.closure), Ok(self.cell));
            assert_eq!(h.read_upvalue(self.closure), Ok(self.inner.table));
            let (closure, f) = h
                .read_nested_chain_callable(self.inner.table, "run")
                .unwrap();
            assert_eq!(closure, self.closure);
            assert!(self.issued.ptr_eq(&Arc::downgrade(&f)));
        });
    }

    fn capture_stale(&self, vm: &mut Vm) {
        self.inner.closed(vm);
        inspect(vm, |h| {
            assert_ne!(
                h.slot_generation(self.closure.slot()),
                Some(self.closure.generation())
            );
            assert_ne!(
                h.slot_generation(self.cell.slot()),
                Some(self.cell.generation())
            );
            assert_eq!(
                h.closure_callable(self.closure).unwrap_err(),
                HeapError::StaleHandle
            );
            assert!(!h.upvalue_alive(self.cell));
        });
    }
}

fn graph_size(vm: &mut Vm, nodes: u32, edges: u32) {
    let s = inspect(vm, LuaHeap::stats);
    assert_eq!((s.live_nodes, s.live_edges), (nodes, edges));
}

fn host_error(error: VmError, expected: &str) {
    assert!(
        matches!(&error, VmError::HostError(msg) if msg == expected),
        "expected {expected}: {error:?}"
    );
}

#[test]
fn detached_collection_and_call_keep_only_capture_path() {
    let case = RuntimeCase::new();
    for (mode, answer) in [
        (Collection::Enabled, 42.0),
        (Collection::Enabled, 73.0),
        (Collection::Disabled, 42.0),
    ] {
        let disabled = matches!(mode, Collection::Disabled);
        let (mut vm, graph) = case.holding(mode);
        if disabled {
            at(&mut vm, case.proof.held, 0);
            assert_eq!(vm.stack(), [Value::Float(0.0)]);
            completion(&mut vm, 0, 5, 0, 0);
            graph_size(&mut vm, 5, 5);
            graph.outer.live(&mut vm);
            graph.orphan.live(&mut vm);
            graph.cycle_live(&mut vm);
        } else {
            case.collect_held(&mut vm, &graph);
        }
        at(&mut vm, case.invoke, 0);
        let [f] = vm.stack() else {
            panic!("expected sole CallValue operand");
        };
        graph.callable(f);
        graph.callable(&vm.locals()[case.proof.staged]);
        case.enter_child(&mut vm, &graph);
        graph.inner.live(&mut vm);
        if answer == 73.0 {
            edit(&mut vm, |h| {
                h.set_number_scalar(graph.inner.table, 1.0, Value::Float(answer))
            });
        }
        at(&mut vm, case.resume_ip(), 0);
        assert_eq!(vm.execution_frames().len(), 1);
        assert_eq!(vm.stack(), [Value::Float(answer)]);
        at(&mut vm, case.proof.retired - CALL_WIDTH, 0);
        root_frame(&vm);
        assert_eq!(vm.execution_frames().len(), 1);
        assert!(vm.stack().is_empty());
        case.carriers_cleared(&vm);
        assert_eq!(vm.locals()[case.proof.staged], Value::Null);
        assert_eq!(
            vm.locals()
                .iter()
                .filter(|v| **v == Value::Float(answer))
                .count(),
            1
        );
        assert!(
            vm.locals()
                .iter()
                .all(|v| matches!(v, Value::Null | Value::Float(_)))
        );
        completion(
            &mut vm,
            u32::from(!disabled),
            if disabled { 5 } else { 3 },
            if disabled { 0 } else { 3 },
            u32::from(!disabled),
        );
        at(&mut vm, case.proof.retired, 0);
        assert_eq!(vm.stack(), [Value::Float(0.0)]);
        if disabled {
            completion(&mut vm, 0, 5, 0, 0);
            graph_size(&mut vm, 5, 5);
            graph.outer.live(&mut vm);
            graph.orphan.live(&mut vm);
            graph.cycle_live(&mut vm);
            assert_eq!(
                inspect(&mut vm, |h| h.named_value(graph.outer.table, "inner")),
                Ok(Value::Null)
            );
        } else {
            completion(&mut vm, 2, 0, 0, 1);
            graph_size(&mut vm, 0, 0);
            graph.outer.closed(&mut vm);
            graph.orphan.closed(&mut vm);
            graph.capture_stale(&mut vm);
            assert!(graph.issued.upgrade().is_none());
            println!("G2: all original nodes stale, tokens closed and F Weak expired");
        }
        vm.clear_fuel();
        assert_eq!(run(&mut vm).unwrap(), VmStatus::Halted);
        assert_eq!(vm.stack(), [Value::Float(answer)]);
        println!("CallValue -> ReadNumber -> Halt {answer}, disabled={disabled}");
        if disabled {
            vm.reset_for_reuse().unwrap();
            assert!(vm.host_context().scope_state::<LuaHeap>().is_none());
            assert!(graph.issued.upgrade().is_none());
            assert_eq!(run(&mut vm).unwrap(), VmStatus::Halted);
            assert_eq!(vm.stack(), [Value::Float(42.0)]);
            completion(&mut vm, 2, 0, 0, 1);
            for old in [graph.outer.table, graph.inner.table, graph.orphan.table] {
                assert_eq!(
                    inspect(&mut vm, |h| h.published_token(old)),
                    Err(HeapError::WrongDomain)
                );
            }
        }
    }

    let (mut vm, graph) = case.holding(Collection::Enabled);
    edit(&mut vm, |h| {
        h.set_named_edge(graph.outer.table, "inner", graph.inner.table)
    });
    host_error(
        step_error(&mut vm),
        "detached inner capture outer field still present",
    );
    assert_eq!(vm.ip(), case.proof.held);
    completion(&mut vm, 0, 5, 0, 0);
    graph_size(&mut vm, 5, 6);
    graph.outer.live(&mut vm);
    graph.orphan.live(&mut vm);
    graph.cycle_live(&mut vm);
}

#[test]
fn omitted_capture_edges_and_empty_root_stack_reclaim() {
    let case = RuntimeCase::new();
    let p = case.proof;
    for (outer_hop, wrong_kind) in [(true, false), (true, true), (false, false), (false, true)] {
        let (mut vm, g) = case.reading(Collection::Enabled);
        let (table, field) = if outer_hop {
            (g.outer.table, "inner")
        } else {
            (g.inner.table, "run")
        };
        let (value, expected) = if wrong_kind {
            (Value::Float(9.0), HeapError::WrongKind)
        } else {
            (Value::Null, HeapError::StaleHandle)
        };
        edit(&mut vm, |h| h.set_named_scalar(table, field, value));
        host_error(step_error(&mut vm), &expected.to_string());
        assert_eq!((vm.ip(), vm.call_depth()), (p.read, 0));
        completion(&mut vm, 0, 5, 0, 0);
        g.outer.live(&mut vm);
        g.inner.live(&mut vm);
        g.orphan.live(&mut vm);
        assert!(g.issued.upgrade().is_some());
        println!("lookup {field}: {expected:?}, before G1");
    }

    for (cut_capture, survivors, live_edges) in [(true, 1, 0), (false, 2, 1)] {
        let (mut vm, g) = case.holding(Collection::Enabled);
        edit(&mut vm, |h| {
            if cut_capture {
                h.unlink_closed_capture_edge(g.closure)
            } else {
                h.clear_upvalue(g.cell)
            }
        });
        graph_size(&mut vm, 5, 4);
        let failure = step_error(&mut vm);
        assert_eq!((vm.ip(), vm.call_depth()), (p.held, 0));
        completion(&mut vm, 1, survivors, survivors, 1);
        graph_size(&mut vm, survivors, live_edges);
        g.outer.closed(&mut vm);
        g.orphan.closed(&mut vm);
        g.inner.closed(&mut vm);
        // G1 verifies the original Core token before consulting the Lua edge.
        let host = vm.host_context();
        let Err(closed) = host
            .borrow_resource_with_key::<LuaTableResource>(g.inner.token, &LuaTableResource::key())
        else {
            panic!("G1 must close the original inner token");
        };
        host_error(failure, &closed.to_string());
        inspect(&mut vm, |h| {
            assert!(h.closure_alive(g.closure));
            assert_eq!(h.upvalue_alive(g.cell), !cut_capture);
            assert_eq!(
                h.slot_generation(g.cell.slot()) == Some(g.cell.generation()),
                !cut_capture
            );
            assert!(
                g.issued
                    .ptr_eq(&Arc::downgrade(&h.closure_callable(g.closure).unwrap()))
            );
        });
        println!(
            "G1 after cutting {}: completed sweep with {survivors} survivors; then typed refusal",
            if cut_capture { "F->C" } else { "C->I" }
        );
    }

    let (mut vm, outer, inner, f) = case.installing(Collection::Enabled);
    let frames = vm.execution_frames();
    let site = p.install - CALL_WIDTH;
    completion(&mut vm, 0, 2, 0, 0);
    heap::scheduler_collect_with_roots(&mut vm.host_context(), &[]).unwrap();
    completion(&mut vm, 1, 0, 0, 0);
    graph_size(&mut vm, 0, 0);
    assert_eq!(
        (vm.ip(), vm.call_depth(), vm.execution_frames()),
        (site, 0, frames)
    );
    assert_eq!(vm.stack().len(), 5);
    outer.assert_carrier(&host_args(&vm)[0]);
    inner.assert_carrier(&host_args(&vm)[2]);
    assert!(
        matches!(&host_args(&vm)[4], Value::Callable(found) if f.ptr_eq(&Arc::downgrade(found)))
    );
    outer.closed(&mut vm);
    inner.closed(&mut vm);
    println!(
        "before install: empty roots reclaimed both original table generations; unchanged stack Arc identities"
    );

    let (mut vm, g) = case.holding(Collection::Enabled);
    let frames = vm.execution_frames();
    heap::scheduler_collect_with_roots(&mut vm.host_context(), &[]).unwrap();
    completion(&mut vm, 1, 0, 0, 0);
    graph_size(&mut vm, 0, 0);
    assert_eq!(
        (vm.ip(), vm.call_depth(), vm.execution_frames()),
        (p.held - CALL_WIDTH, 0, frames)
    );
    let [f] = vm.stack() else {
        panic!("G1 stack must still hold F");
    };
    g.callable(f);
    g.callable(&vm.locals()[p.staged]);
    g.outer.closed(&mut vm);
    g.orphan.closed(&mut vm);
    g.capture_stale(&mut vm);
    println!(
        "before G1: empty roots reclaimed all Lua nodes, including F/C, with original Core F in stack and K"
    );

    let (mut vm, g) = case.holding(Collection::Enabled);
    case.collect_held(&mut vm, &g);
    at(&mut vm, case.invoke, 0);
    let [Value::Callable(f)] = vm.stack() else {
        panic!("CallValue stack must hold only F");
    };
    g.callable(&vm.stack()[0]);
    g.callable(&vm.locals()[p.staged]);
    let env = f.env.as_ref().unwrap();
    let frames = vm.execution_frames();
    let original = g.inner.carrier.upgrade().unwrap();
    let env = Arc::downgrade(env);
    heap::scheduler_collect_with_roots(&mut vm.host_context(), &[]).unwrap();
    completion(&mut vm, 2, 0, 0, 1);
    graph_size(&mut vm, 0, 0);
    g.capture_stale(&mut vm);
    assert_eq!(
        (vm.ip(), vm.call_depth(), vm.execution_frames()),
        (case.invoke, 0, frames)
    );
    let [Value::Callable(f)] = vm.stack() else {
        panic!("CallValue stack changed during empty-root collection");
    };
    assert!(env.ptr_eq(&Arc::downgrade(f.env.as_ref().unwrap())));
    g.callable(&vm.stack()[0]);
    g.callable(&vm.locals()[p.staged]);
    case.enter_child(&mut vm, &g);
    assert!(matches!(host_args(&vm)[0], Value::Array(ref a) if Arc::ptr_eq(a, &original)));
    host_error(
        step_error(&mut vm),
        "numeric read owner is not a live Lua table",
    );
    assert_eq!(
        (vm.ip(), vm.call_depth()),
        (case.child_read + CALL_WIDTH, 1)
    );
    completion(&mut vm, 2, 0, 0, 1);
    println!(
        "before CallValue: separate empty-root cycle, same Core arcs, actual child ReadNumber refused stale I"
    );
}

#[test]
fn publication_and_collection_refuse_before_writes() {
    let case = RuntimeCase::new();
    publication_limits(&case);
    phase_refusals(&case);
}

fn publication_limits(case: &RuntimeCase) {
    let after_install = case.proof.install;
    for (nodes, edges, max_generation, expected) in [
        (3, 5, 8, Some(HeapError::NodeCapacity)),
        (4, 4, 8, Some(HeapError::EdgeCapacity)),
        (4, 5, 0, Some(HeapError::GenerationExhausted)),
        (4, 5, 8, None),
    ] {
        let (mut vm, outer, inner, f) = case.installing(Collection::Enabled);
        edit(&mut vm, |h| {
            h.constrain_capture_limits(heap::HeapLimits {
                nodes,
                edges,
                max_generation,
                ..h.limits_for_test()
            });
            Ok(())
        });
        let before = heap_snapshot(&mut vm, &outer, &inner);
        assert_eq!((before.stats.live_edges, before.stats.edge_slots), (1, 1));
        if let Some(ref error) = expected {
            host_error(step_error(&mut vm), &error.to_string());
            assert_eq!(vm.ip(), after_install);
            assert_eq!(heap_snapshot(&mut vm, &outer, &inner), before);
        } else {
            at(&mut vm, after_install, 0);
            check_publication(&mut vm, &outer, &inner, &f, &before.stats);
            graph_size(&mut vm, 4, 5);
        }
        outer.live(&mut vm);
        inner.live(&mut vm);
        println!(
            "install limits nodes={nodes} edges={edges} max_generation={max_generation}: {expected:?}"
        );
    }
    for room in [3, 4] {
        let (mut vm, outer, inner, f) = case.installing(Collection::Enabled);
        let (weak, dead) = edit(&mut vm, |h| {
            let weak = h.alloc()?;
            let mt = h.alloc()?;
            let dead = h.alloc()?;
            h.set_metatable(weak, Some(mt))?;
            h.set_mode_scalar(mt, Value::string("v"))?;
            h.set_number_edge(weak, 1.0, dead)?;
            Ok((weak, dead))
        });
        heap::scheduler_collect_with_roots(
            &mut vm.host_context(),
            &[outer.table, inner.table, weak],
        )
        .unwrap();
        let gap = inspect(&mut vm, |h| {
            assert!(!h.alive(dead));
            let stats = h.stats();
            assert_eq!(stats.edge_slots - stats.live_edges, 1);
            h.number_cursor_gap(weak, 1.0).unwrap()
        });
        assert_eq!(gap.1, weak.generation());
        edit(&mut vm, |h| {
            h.constrain_capture_limits(heap::HeapLimits {
                edges: h.stats().edge_slots + room,
                ..h.limits_for_test()
            });
            Ok(())
        });
        let before = heap_snapshot(&mut vm, &outer, &inner);
        if room == 3 {
            host_error(step_error(&mut vm), &HeapError::EdgeCapacity.to_string());
            assert_eq!(vm.ip(), after_install);
            assert_eq!(heap_snapshot(&mut vm, &outer, &inner), before);
        } else {
            at(&mut vm, after_install, 0);
            check_publication(&mut vm, &outer, &inner, &f, &before.stats);
        }
        assert_eq!(
            inspect(&mut vm, |h| h.number_cursor_gap(weak, 1.0)),
            Some(gap)
        );
        outer.live(&mut vm);
        inner.live(&mut vm);
        println!(
            "install with edge_slots+{room}: foreign cursor index={} generation={} unchanged",
            gap.0, gap.1
        );
    }
}

fn check_publication(
    vm: &mut Vm,
    outer: &Issued,
    inner: &Issued,
    f: &Weak<vm::CallableValue>,
    before: &heap::HeapStats,
) {
    inspect(vm, |h| {
        let s = h.stats();
        assert_eq!(
            (
                s.live_nodes - before.live_nodes,
                s.live_edges - before.live_edges,
                s.edge_slots - before.edge_slots
            ),
            (2, 4, 4)
        );
        assert_eq!(s.collections, before.collections);
        assert_eq!(
            h.read_nested_chain_inner(outer.table, "inner"),
            Ok(inner.table)
        );
        let (closure, found) = h.read_nested_chain_callable(inner.table, "run").unwrap();
        assert!(f.ptr_eq(&Arc::downgrade(&found)));
        assert_eq!(h.read_upvalue(closure), Ok(inner.table));
    });
}

#[derive(Debug, PartialEq)]
struct HeapSnapshot {
    stats: heap::HeapStats,
    work: String,
    generations: Vec<Option<u32>>,
    tables: [(Result<u64, HeapError>, Result<Value, HeapError>); 2],
    capture: Result<
        (
            heap::ClosureRef,
            heap::UpvalueRef,
            TableRef,
            *const vm::CallableValue,
        ),
        HeapError,
    >,
}

fn heap_snapshot(vm: &mut Vm, outer: &Issued, inner: &Issued) -> HeapSnapshot {
    let mut host = vm.host_context();
    let tail = heap::saved_tail_state(&mut host).unwrap();
    let h = host.scope_state::<LuaHeap>().unwrap();
    let stats = h.stats();
    HeapSnapshot {
        stats,
        work: format!(
            "{:?}",
            (
                h.scan_meter(),
                h.scheduler_state(),
                h.current_frame(),
                heap::saved_mark_watch(&host),
                tail,
                h.has_mark_cleanup(),
                h.pending_finalizer_records()
            )
        ),
        generations: (0..stats.node_slots.max(4))
            .map(|slot| h.slot_generation(slot))
            .collect(),
        tables: [(outer.table, "inner"), (inner.table, "run")]
            .map(|(table, key)| (h.published_token(table), h.named_value(table, key))),
        capture: h
            .read_nested_chain_callable(inner.table, "run")
            .and_then(|(f, callable)| {
                Ok((
                    f,
                    h.upvalue_of(f)?,
                    h.read_upvalue(f)?,
                    Arc::as_ptr(&callable),
                ))
            }),
    }
}

#[derive(Clone, Copy, Debug)]
enum Busy {
    Frame,
    ParkedMark,
    MarkCleanup,
    Release,
    PendingFinalizer,
}

fn make_busy(vm: &mut Vm, phase: Busy, keep: &[TableRef]) -> HeapError {
    let frame = edit(vm, |h| {
        h.alloc()?; // Forces an observable Release tail.
        let frame = h.enter_roots(keep.len().try_into().unwrap())?;
        for (i, &table) in keep.iter().enumerate() {
            h.write_root(frame, i.try_into().unwrap(), table)?;
        }
        Ok(frame)
    });
    let mut host = vm.host_context();
    match phase {
        Busy::Frame => HeapError::StaleFrame,
        Busy::ParkedMark => {
            heap::open_fixed_step(&mut host).unwrap();
            assert!(heap::saved_mark_watch(&host).is_some());
            HeapError::MarkDenied
        }
        Busy::MarkCleanup => {
            heap::with_heap(&mut host, |h| h.cancel_root_mark_for_test(frame, keep[0])).unwrap();
            let h = host.scope_state::<LuaHeap>().unwrap();
            assert!(h.has_mark_cleanup());
            assert!(heap::saved_mark_watch(&host).is_none());
            assert_eq!(h.current_frame(), None);
            HeapError::MarkDenied
        }
        Busy::Release => {
            heap::open_fixed_step(&mut host).unwrap();
            assert!((0..1024).any(|_| matches!(
                heap::step_fixed_frames(&mut host, 1).unwrap(),
                heap::StepOutcome::Published { .. }
            )));
            assert_eq!(
                heap::saved_tail_state(&mut host).unwrap().unwrap().phase,
                heap::SavedTailPhase::Release
            );
            HeapError::SweepPending
        }
        Busy::PendingFinalizer => {
            let u = heap::publish_userdata(&mut host).unwrap();
            heap::with_heap(&mut host, |h| {
                let mt = h.alloc()?;
                h.set_named_scalar(mt, "__gc", Value::Bool(false))?;
                h.set_userdata_metatable(u, Some(mt))
            })
            .unwrap();
            assert!(matches!(
                heap::collect_pending_finalizers(&mut host).unwrap(),
                heap::PublishedBoundary::Published { .. }
            ));
            assert!(matches!(
                heap::resume_published_sweep(&mut host, 4096).unwrap(),
                heap::PublishedResume::Completed(_)
            ));
            heap::with_heap(&mut host, |h| h.leave_roots(frame)).unwrap();
            let h = host.scope_state::<LuaHeap>().unwrap();
            assert_eq!(h.current_frame(), None);
            assert!(!h.has_sweep_tail() && !h.has_mark_cleanup());
            let records = h.pending_finalizer_records();
            assert_eq!(records.len(), 1);
            assert_eq!((records[0].1, records[0].2), (u.slot(), u.generation()));
            HeapError::SweepDenied
        }
    }
}

fn phase_refusals(case: &RuntimeCase) {
    let p = case.proof;
    for target in [p.install, p.held, p.retired] {
        for phase in [
            Busy::Frame,
            Busy::ParkedMark,
            Busy::MarkCleanup,
            Busy::Release,
            Busy::PendingFinalizer,
        ] {
            let (mut vm, outer, inner) = if target == p.install {
                let (vm, outer, inner, _) = case.installing(Collection::Enabled);
                (vm, outer, inner)
            } else {
                let (mut vm, graph) = case.holding(Collection::Enabled);
                if target == p.retired {
                    case.collect_held(&mut vm, &graph);
                    at(&mut vm, p.retired - CALL_WIDTH, 0);
                    graph.outer.closed(&mut vm);
                }
                (vm, graph.outer, graph.inner)
            };
            let expected = if target == p.retired {
                make_busy(&mut vm, phase, &[inner.table])
            } else {
                make_busy(&mut vm, phase, &[outer.table, inner.table])
            };
            let before = heap_snapshot(&mut vm, &outer, &inner);
            // Observe the direct host refusal before Compat retires its ticket on error.
            vm.clear_fuel();
            host_error(vm.run().unwrap_err(), &expected.to_string());
            assert_eq!(vm.ip(), target);
            assert_eq!(
                heap_snapshot(&mut vm, &outer, &inner),
                before,
                "{target} {phase:?}"
            );
            inner.live(&mut vm);
            if target == p.retired {
                outer.closed(&mut vm);
            } else {
                outer.live(&mut vm);
            }
            println!("phase: return_ip={target} {phase:?} -> {expected:?}; heap unchanged");
        }
    }
    let (mut vm, graph) = case.holding(Collection::Enabled);
    edit(&mut vm, |h| {
        h.constrain_capture_limits(heap::HeapLimits {
            roots: 0,
            ..h.limits_for_test()
        });
        Ok(())
    });
    let before = heap_snapshot(&mut vm, &graph.outer, &graph.inner);
    host_error(step_error(&mut vm), &HeapError::RootCapacity.to_string());
    assert_eq!(vm.ip(), p.held);
    assert_eq!(heap_snapshot(&mut vm, &graph.outer, &graph.inner), before);
    completion(&mut vm, 0, 5, 0, 0);
    graph.outer.live(&mut vm);
    graph.orphan.live(&mut vm);
    graph.cycle_live(&mut vm);
}
