//! Production source, VMBC and interpreter controls for a field-held closure.
use std::{
    fs,
    path::Path,
    process::Command,
    sync::{Arc, Weak},
};

use crate::heap::{GuestClass, HeapError, LuaHeap, LuaTableResource, TableRef};
use crate::host_owner::{self, Collection, table_field_callable as owner};
use pd_vm_compat_frontends::{STRICT_LUA_PLUGIN, strict_lua_compile_options};
use vm::host_api::HostParamPassing;
use vm::vm::VmFrameContinuation;
use vm::{
    BuiltinFunction, Expr, HostTypeSchema as Host, OpCode, Program, SourcePlugin, Stmt, TypeSchema,
};
use vm::{CallableValue, ResourceHandle, Value, Vm, VmError, VmStatus, VmYieldReason};

const FIXTURES: [&str; 3] = ["named", "bracket-write", "bracket-call"];

#[test]
fn file_and_cli_emit_the_same_decodable_field_call() {
    let artifacts = std::env::temp_dir().join(format!("field-call-{}", std::process::id()));
    fs::create_dir(&artifacts).unwrap();
    for name in FIXTURES {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "tests/fixtures/luajit/strict-table-field-callable/{name}.lua"
        ));
        let ir = STRICT_LUA_PLUGIN
            .parse_source(&fs::read_to_string(&source).unwrap())
            .unwrap();
        let matches = ir
            .stmts
            .windows(2)
            .filter_map(|pair| {
                let [
                    Stmt::Let {
                        index,
                        declared_schema,
                        expr,
                        ..
                    },
                    Stmt::Let {
                        expr: Expr::LocalCall(callee, generics, args, _),
                        ..
                    },
                ] = pair
                else {
                    return None;
                };
                assert_eq!(index, callee);
                assert!(generics.is_empty() && args.is_empty());
                Some((index, declared_schema, expr.host_call_resolution().unwrap()))
            })
            .collect::<Vec<_>>();
        let [(_, staging, call)] = matches.as_slice() else {
            panic!("one typed dynamic call");
        };
        assert_eq!(ir.locals, 10);
        assert_eq!(
            **staging,
            Some(TypeSchema::Callable {
                params: vec![],
                result: Box::new(TypeSchema::Float)
            })
        );
        assert_eq!(call.name, "lua_internal::read_table_field_callable");
        let program =
            vm::compile_source_file_with_options(&source, strict_lua_compile_options().unwrap())
                .unwrap_or_else(|error| panic!("{name}: {error}"))
                .program;
        let bytes = vm::vmbc::encode_program(&program).unwrap();
        let output = artifacts.join(format!("{name}.vmbc"));
        let cli = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
            .arg("--emit-vmbc")
            .arg(&output)
            .arg(&source)
            .output()
            .unwrap();
        assert!(
            cli.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&cli.stderr)
        );
        assert!(cli.stderr.is_empty());
        assert_eq!(fs::read(output).unwrap(), bytes, "{name}");
        let cli = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
            .arg(&source)
            .output()
            .unwrap();
        assert!(cli.status.success(), "{name}: {:?}", cli.stderr);
        assert!(cli.stderr.is_empty());
        assert_eq!(cli.stdout, b"vm halted\nstack: [Float(42.0)]\n");
        let decoded = vm::vmbc::decode_program(&bytes).unwrap();
        check_imports(&decoded);
        let proof =
            owner::certify(&decoded).expect("full decoded root/child and stores must certify");
        let code = super::decode_vmbc(&decoded.code);
        let read = code.iter().position(|i| i.0 == proof.read).unwrap();
        assert_eq!(
            (&code[read - 1].1, code[read - 1].2.as_slice()),
            (&OpCode::Call, &[5, 0, 2][..])
        );
        assert_eq!(
            (code[read].1, code[read + 1].1, code[read + 2].1),
            (OpCode::Stloc, OpCode::Ldloc, OpCode::CallValue)
        );
        assert_eq!(code[read].2, code[read + 1].2);
        assert_eq!(code[read + 2].2, [0]);
        let planned =
            super::plan::seal_source(&fs::read_to_string(&source).unwrap(), &super::catalog())
                .unwrap();
        assert_eq!(
            (
                planned.budget().locals,
                planned.budget().instructions,
                planned.budget().host_calls
            ),
            (10, 17, 10)
        );
        println!(
            "{name}: proof={proof:?} regions={:?} code_len={} plan={:?}",
            decoded.function_regions,
            decoded.code.len(),
            planned.budget()
        );
        println!(
            "{name}: imports={:#?} prototypes={:#?} locals={} code={:#?}",
            decoded.host_import_schemas(),
            decoded.callable_prototypes,
            decoded.local_count,
            super::decode_vmbc(&decoded.code)
        );
        if name == "named" {
            verify_runtime_and_omissions(&decoded);
        }
    }
}

fn inspect<R>(vm: &mut Vm, f: impl FnOnce(&LuaHeap) -> R) -> R {
    f(vm.host_context().scope_state::<LuaHeap>().unwrap())
}

fn edit<R>(vm: &mut Vm, f: impl FnOnce(&mut LuaHeap) -> Result<R, HeapError>) -> R {
    crate::heap::with_heap(&mut vm.host_context(), f).unwrap()
}

fn run(vm: &mut Vm) -> Result<VmStatus, VmError> {
    Collection::run_vm(vm, None)
}

fn at(vm: &mut Vm, ip: usize, depth: usize) {
    for _ in 0..2 * vm.program().code.len() {
        vm.set_fuel(1);
        assert_eq!(run(vm).unwrap(), VmStatus::Yielded, "target {ip}/{depth}");
        assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
        if (vm.ip(), vm.call_depth()) == (ip, depth) {
            return;
        }
    }
    panic!("did not reach {ip}/{depth}");
}

fn epoch(vm: &mut Vm) {
    let before = (
        vm.ip(),
        vm.call_depth(),
        vm.execution_frames(),
        vm.stack().to_vec(),
    );
    vm.clear_fuel();
    vm.set_epoch_check_interval(1).unwrap();
    vm.set_epoch_deadline(0).unwrap();
    assert_eq!(run(vm).unwrap(), VmStatus::Yielded);
    assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Epoch));
    assert_eq!(
        (
            vm.ip(),
            vm.call_depth(),
            vm.execution_frames(),
            vm.stack().to_vec()
        ),
        before
    );
    vm.clear_epoch_deadline();
}

struct Issued {
    table: TableRef,
    token: ResourceHandle,
    carrier: Weak<Vec<Value>>,
}

impl Issued {
    fn read(vm: &mut Vm, value: &Value) -> Self {
        let Value::Array(carrier) = value else {
            panic!("expected issued array")
        };
        inspect(vm, |h| {
            let GuestClass::Table(table) = h.guest_class(value) else {
                panic!("expected issued table")
            };
            Self {
                table,
                token: ResourceHandle::from_raw(h.published_token(table).unwrap()).unwrap(),
                carrier: Arc::downgrade(carrier),
            }
        })
    }

    fn assert_carrier(&self, value: &Value) {
        assert!(matches!(value, Value::Array(a) if self.carrier.ptr_eq(&Arc::downgrade(a))));
    }

    fn live(&self, vm: &mut Vm) {
        let host = vm.host_context();
        assert_eq!(
            host.scope_state::<LuaHeap>()
                .unwrap()
                .published_token(self.table),
            Ok(self.token.raw())
        );
        assert_eq!(
            host.borrow_resource_with_key::<LuaTableResource>(self.token, &LuaTableResource::key())
                .unwrap()
                .get()
                .table(),
            self.table
        );
    }

    fn closed(&self, vm: &mut Vm) {
        let host = vm.host_context();
        let h = host.scope_state::<LuaHeap>().unwrap();
        assert_eq!(h.published_token(self.table), Err(HeapError::StaleHandle));
        assert_ne!(
            h.slot_generation(self.table.slot()),
            Some(self.table.generation())
        );
        let Err(err) =
            host.borrow_resource_with_key::<LuaTableResource>(self.token, &LuaTableResource::key())
        else {
            panic!("original token must be closed before reset");
        };
        assert!(
            matches!(err.kind(), vm::HostContextErrorKind::Resource(e) if e.code() == vm::resource::ResourceErrorCode::ResourceAlreadyClosed),
            "{err}"
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lane {
    Ordinary,
    ReceiverRoot,
    FieldBeforeCollection,
    ClosureCell,
    CellTable,
    FieldBeforeRead,
    WrongFieldKind,
    ChildError,
    Disabled,
}

fn bound(program: Program) -> Vm {
    let mut vm = Vm::new_with_jit_config(
        program,
        vm::JitConfig {
            enabled: false,
            ..Default::default()
        },
    );
    let mut registry = vm::HostFunctionRegistry::empty();
    host_owner::register(&mut registry).unwrap();
    registry.bind_vm_cached(&mut vm).unwrap();
    vm.set_fuel_check_interval(1).unwrap();
    vm
}

fn step_error(vm: &mut Vm) -> VmError {
    vm.clear_fuel();
    run(vm).expect_err("the real typed consumer must refuse")
}

fn completion(vm: &mut Vm, cycles: u32, live: u32, marked: u32, peak_roots: u32) {
    inspect(vm, |h| {
        let s = h.stats();
        assert_eq!(
            (s.collections, s.live_nodes, s.last_marked),
            (cycles, live, marked)
        );
        assert_eq!(
            (s.root_slots, s.live_roots, s.peak_roots),
            (0, 0, peak_roots)
        );
        assert_eq!(h.current_frame(), None);
        assert!(!h.has_sweep_tail());
        println!(
            "completed={cycles} live={live} marked={marked} roots_peak={peak_roots} scheduler={:?}",
            h.scheduler_state()
        );
    });
}

fn root_frame(vm: &Vm) {
    let frames = vm.execution_frames();
    let [root, ..] = frames.as_slice() else {
        panic!("root frame missing")
    };
    assert_eq!(root.continuation, VmFrameContinuation::Halt);
    assert_eq!(root.prototype_id, None);
    assert_eq!(
        (root.local_base, root.operand_stack_base, root.local_count),
        (0, 0, vm.program().local_count)
    );
}

fn verify_runtime_and_omissions(program: &Program) {
    let proof = owner::certify(program).unwrap();
    let call_width = 1 + OpCode::Call.operand_len();
    let code = super::decode_vmbc(&program.code);
    let (_, _, read_args) = code
        .iter()
        .find(|(ip, _, _)| *ip + call_width == proof.read)
        .unwrap();
    let argc = usize::from(read_args[2]);
    let import = super::call_import(read_args);
    assert_eq!(
        program.host_import_schemas()[import]
            .as_ref()
            .unwrap()
            .arity(),
        argc
    );
    let mut invokes = code.iter().filter(|(_, op, _)| *op == OpCode::CallValue);
    let (invoke, _, operands) = invokes.next().unwrap();
    assert_eq!(operands, &[0]);
    assert!(invokes.next().is_none());
    let resume = invoke + 1 + OpCode::CallValue.operand_len();
    let entry = program.function_regions[1].start_ip as usize;
    let proto = &program.callable_prototypes[0];
    for lane in [
        Lane::Ordinary,
        Lane::ReceiverRoot,
        Lane::FieldBeforeCollection,
        Lane::ClosureCell,
        Lane::CellTable,
        Lane::FieldBeforeRead,
        Lane::WrongFieldKind,
        Lane::ChildError,
        Lane::Disabled,
    ] {
        println!("field callable lane {lane:?}");
        let mut vm = bound(program.clone());
        if lane == Lane::Disabled {
            host_owner::install(&mut vm, Collection::Disabled).unwrap();
        }
        at(&mut vm, proof.install - call_width, 0);
        let [box_value, field, Value::Callable(f), v_value] = vm.stack() else {
            panic!("typed install arguments")
        };
        assert!(matches!(field, Value::String(s) if s.as_str() == "run"));
        let (box_value, v_value, f) = (box_value.clone(), v_value.clone(), Arc::downgrade(f));
        let receiver = Issued::read(&mut vm, &box_value);
        let captured = Issued::read(&mut vm, &v_value);
        drop((box_value, v_value));
        receiver.live(&mut vm);
        captured.live(&mut vm);
        let before = inspect(&mut vm, LuaHeap::stats);
        assert_eq!((before.live_nodes, before.live_edges), (2, 1));
        assert_eq!(
            inspect(&mut vm, |h| h
                .read_table_field_callable(receiver.table, "run"))
            .unwrap_err(),
            HeapError::StaleHandle
        );
        at(&mut vm, proof.install, 0);
        assert_eq!(vm.stack(), [Value::Null]);
        let (closure, cell) = inspect(&mut vm, |h| {
            let (closure, stored) = h.read_table_field_callable(receiver.table, "run").unwrap();
            assert!(f.ptr_eq(&Arc::downgrade(&stored)));
            let cell = h.upvalue_of(closure).unwrap();
            assert_eq!(h.read_upvalue(closure), Ok(captured.table));
            let after = h.stats();
            assert_eq!(
                (after.live_nodes, after.live_edges, after.collections),
                (4, 4, 0)
            );
            (closure, cell)
        });
        let orphan_set_return = code
            .iter()
            .rev()
            .find(|(ip, op, arg)| {
                *ip < proof.held - call_width && *op == OpCode::Call && super::call_import(arg) == 1
            })
            .unwrap()
            .0
            + call_width;
        at(&mut vm, orphan_set_return, 0);
        let orphan_value = vm.stack().last().unwrap().clone();
        let orphan = Issued::read(&mut vm, &orphan_value);
        drop(orphan_value);
        orphan.live(&mut vm);
        at(&mut vm, proof.held - call_width, 0);
        root_frame(&vm);
        assert_eq!(vm.execution_frames().len(), 1);
        for slot in [proof.issued, proof.captured, proof.orphan] {
            assert_eq!(vm.locals()[slot], Value::Null);
        }
        assert_eq!(vm.stack().len(), 1);
        receiver.assert_carrier(&vm.stack()[0]);
        completion(&mut vm, 0, 5, 0, 0);
        if lane == Lane::Ordinary {
            epoch(&mut vm);
        }
        match lane {
            Lane::ReceiverRoot => {
                // The positive path submits box through the real adapter. For this
                // independent empty-submission control invoke the same scheduler,
                // leaving all certified VM locals and the original field intact.
                let report =
                    crate::heap::scheduler_collect_with_roots(&mut vm.host_context(), &[]).unwrap();
                assert_eq!(
                    (report.live_nodes, report.marked_nodes, report.live_roots),
                    (0, 0, 0)
                );
                completion(&mut vm, 1, 0, 0, 0);
                receiver.closed(&mut vm);
                captured.closed(&mut vm);
                orphan.closed(&mut vm);
                assert!(f.upgrade().is_none());
                assert!(matches!(step_error(&mut vm), VmError::HostError(_)));
                completion(&mut vm, 1, 0, 0, 0);
                continue;
            }
            Lane::FieldBeforeCollection => edit(&mut vm, |h| {
                h.set_named_scalar(receiver.table, "run", Value::Null)
            }),
            Lane::ClosureCell => edit(&mut vm, |h| h.unlink_closed_capture_edge(closure)),
            Lane::CellTable => edit(&mut vm, |h| h.clear_upvalue(cell)),
            _ => (),
        }
        if matches!(
            lane,
            Lane::FieldBeforeCollection | Lane::ClosureCell | Lane::CellTable
        ) {
            assert!(matches!(step_error(&mut vm), VmError::HostError(_)));
            let closure_live = lane != Lane::FieldBeforeCollection;
            let cell_live = lane == Lane::CellTable;
            let live = 1 + u32::from(closure_live) + u32::from(cell_live);
            completion(&mut vm, 1, live, live, 1);
            receiver.live(&mut vm);
            captured.closed(&mut vm);
            orphan.closed(&mut vm);
            inspect(&mut vm, |h| {
                assert_eq!(h.closure_alive(closure), closure_live);
                assert_eq!(h.upvalue_alive(cell), cell_live);
            });
            assert_eq!(f.upgrade().is_some(), closure_live);
            // The genuine Core Copy environment still holds the v carrier
            // when only the Lua path to v was cut. It cannot keep v's token open.
            assert_eq!(captured.carrier.upgrade().is_some(), closure_live);
            continue;
        }
        at(&mut vm, proof.held, 0);
        assert_eq!(vm.stack(), [Value::Float(0.0)]);
        let disabled = lane == Lane::Disabled;
        if disabled {
            completion(&mut vm, 0, 5, 0, 0);
            orphan.live(&mut vm);
        } else {
            completion(&mut vm, 1, 4, 4, 1);
            orphan.closed(&mut vm);
        }
        receiver.live(&mut vm);
        captured.live(&mut vm);
        let field_arc = inspect(&mut vm, |h| {
            assert_eq!(h.upvalue_of(closure), Ok(cell));
            assert_eq!(h.read_upvalue(closure), Ok(captured.table));
            let (from_field, arc) = h.read_table_field_callable(receiver.table, "run").unwrap();
            assert_eq!(from_field, closure);
            Arc::downgrade(&arc)
        });
        assert!(f.ptr_eq(&field_arc));
        at(&mut vm, proof.read - call_width, 0);
        let [table, field] = &vm.stack()[vm.stack().len().checked_sub(argc).unwrap()..] else {
            panic!("reader argument tail")
        };
        receiver.assert_carrier(table);
        assert!(matches!(field, Value::String(s) if s.as_str() == "run"));
        if matches!(lane, Lane::FieldBeforeRead | Lane::WrongFieldKind) {
            let (replacement, expected) = if lane == Lane::FieldBeforeRead {
                (Value::Null, HeapError::StaleHandle)
            } else {
                (Value::Float(9.0), HeapError::WrongKind)
            };
            edit(&mut vm, |h| {
                h.set_named_scalar(receiver.table, "run", replacement)
            });
            assert!(
                f.upgrade().is_some(),
                "the original callable still exists in the live closure slot"
            );
            let failure = step_error(&mut vm);
            assert!(
                matches!(&failure, VmError::HostError(msg) if *msg == expected.to_string()),
                "{failure:?}"
            );
            assert_eq!(vm.ip(), proof.read);
            assert!(
                vm.execution_frames()
                    .iter()
                    .all(|frame| frame.prototype_id.is_none())
            );
            completion(&mut vm, 1, 4, 4, 1);
            receiver.live(&mut vm);
            captured.live(&mut vm);
            continue;
        }
        at(&mut vm, proof.read, 0);
        assert!(
            matches!(vm.stack(), [Value::Callable(returned)] if field_arc.ptr_eq(&Arc::downgrade(returned)))
        );
        at(&mut vm, *invoke, 0);
        assert!(
            matches!(vm.stack(), [Value::Callable(callee)] if field_arc.ptr_eq(&Arc::downgrade(callee)))
        );
        if lane == Lane::Ordinary {
            epoch(&mut vm);
        }
        at(&mut vm, entry, 1);
        root_frame(&vm);
        let frames = vm.execution_frames();
        let [root, child] = frames.as_slice() else {
            panic!("expected root plus real child")
        };
        assert_eq!(child.prototype_id, Some(0));
        assert_eq!(child.local_base, root.local_count);
        assert_eq!(child.operand_stack_base, 0);
        assert_eq!(child.local_count, proto.frame_local_count);
        assert_eq!(
            child.continuation,
            VmFrameContinuation::ResumeBytecode { return_ip: resume }
        );
        captured
            .assert_carrier(&vm.locals()[child.local_base + usize::from(proto.capture_slots[0])]);
        if lane == Lane::ChildError {
            edit(&mut vm, |h| h.clear_number_edge(captured.table, 1.0));
            assert!(matches!(step_error(&mut vm), VmError::HostError(_)));
            completion(&mut vm, 1, 4, 4, 1);
            receiver.live(&mut vm);
            captured.live(&mut vm);
            continue;
        }
        at(&mut vm, resume, 0);
        assert_eq!(vm.execution_frames().len(), 1);
        assert_eq!(vm.stack(), [Value::Float(42.0)]);
        at(&mut vm, proof.retired - call_width, 0);
        for slot in [proof.owner, proof.staged] {
            assert_eq!(vm.locals()[slot], Value::Null);
        }
        assert!(vm.stack().is_empty());
        receiver.live(&mut vm);
        captured.live(&mut vm);
        assert!(
            inspect(&mut vm, |h| h
                .read_table_field_callable(receiver.table, "run"))
            .is_ok()
        );
        at(&mut vm, proof.retired, 0);
        assert_eq!(vm.stack(), [Value::Float(0.0)]);
        if disabled {
            completion(&mut vm, 0, 5, 0, 0);
            receiver.live(&mut vm);
            captured.live(&mut vm);
        } else {
            completion(&mut vm, 2, 0, 0, 1);
            receiver.closed(&mut vm);
            captured.closed(&mut vm);
            inspect(&mut vm, |h| {
                assert!(!h.closure_alive(closure));
                assert!(!h.upvalue_alive(cell));
                assert_eq!(
                    h.closure_callable(closure).unwrap_err(),
                    HeapError::StaleHandle
                );
            });
            assert!(f.upgrade().is_none());
        }
        vm.clear_fuel();
        assert_eq!(run(&mut vm).unwrap(), VmStatus::Halted);
        assert_eq!(vm.stack(), [Value::Float(42.0)]);
        if disabled {
            vm.reset_for_reuse().unwrap();
            assert!(vm.host_context().scope_state::<LuaHeap>().is_none());
            assert!(f.upgrade().is_none());
            assert_eq!(run(&mut vm).unwrap(), VmStatus::Halted);
            assert_eq!(vm.stack(), [Value::Float(42.0)]);
            completion(&mut vm, 2, 0, 0, 1);
            assert_eq!(
                inspect(&mut vm, |h| h.published_token(receiver.table)),
                Err(HeapError::WrongDomain)
            );
        }
    }
}

fn check_imports(program: &Program) {
    const MAIN: u64 = 5_570_620_328_088_824_542;
    const FIELD: u64 = 18_339_148_018_919_435_846;
    let table = || Host::Array(Box::new(Host::Unknown));
    let callable = || Host::Callable {
        params: vec![],
        result: Box::new(Host::Float),
    };
    let expected = [
        ("new_table", vec![], Host::Unknown, MAIN),
        (
            "set_edge",
            vec![
                ("from", Host::Unknown),
                ("key", Host::Unknown),
                ("to", Host::Unknown),
            ],
            Host::Unknown,
            MAIN,
        ),
        (
            "read_number",
            vec![("owner", Host::Unknown), ("key", Host::Float)],
            Host::Float,
            MAIN,
        ),
        (
            "install_table_field_callable",
            vec![
                ("box", table()),
                ("key", Host::String),
                ("f", callable()),
                ("v", table()),
            ],
            Host::Null,
            FIELD,
        ),
        (
            "collect_table_field_held",
            vec![("box", table())],
            Host::Float,
            FIELD,
        ),
        (
            "read_table_field_callable",
            vec![("box", table()), ("key", Host::String)],
            callable(),
            FIELD,
        ),
        ("collect_table_field_retired", vec![], Host::Float, FIELD),
    ];
    assert_eq!(program.imports.len(), expected.len());
    assert_eq!(program.host_import_schemas().len(), expected.len());
    for (i, (name, params, result, fingerprint)) in expected.into_iter().enumerate() {
        let name = format!("lua_internal::{name}");
        let schema = program.host_import_schemas()[i].as_ref().unwrap();
        assert_eq!(program.imports[i].name, name);
        assert_eq!(usize::from(program.imports[i].arity), params.len());
        assert_eq!(schema.name, name);
        assert_eq!(schema.return_type, result);
        assert_eq!(schema.fingerprint.as_u64(), fingerprint);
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
fn near_misses_keep_the_ordinary_planner_refusal() {
    const S: &str = include_str!("../fixtures/luajit/strict-table-field-callable/named.lua");
    for (from, to) in [
        ("box.run()", "box.run(1)"),
        ("box.run = f", "box.other = f"),
        ("return v[1]", "return v[1] + 1"),
        ("box = nil", "box.run = nil"),
        ("collectgarbage(\"collect\")", "collectgarbage(\"stop\")"),
    ] {
        let source = S.replace(from, to);
        assert_ne!(source, S);
        let err = super::plan::seal_source(&source, &super::catalog()).expect_err(to);
        assert_eq!(err.phase, super::plan::Phase::Plan);
        assert_eq!(
            (err.span.start, err.span.end, err.line, err.column),
            if from == "return v[1]" {
                (63, 105, 5, 15)
            } else {
                (63, 101, 5, 15)
            },
            "{to}"
        );
        assert!(
            matches!(
                err.kind,
                super::plan::PlanErrorKind::UnsupportedExpression {
                    shape: "non-table local initializer"
                }
            ),
            "{err:?}"
        );
    }
}

#[test]
fn full_certificate_rejects_bypassing_reader_or_mutating_child() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-table-field-callable/named.lua");
    let program =
        vm::compile_source_file_with_options(&source, strict_lua_compile_options().unwrap())
            .unwrap()
            .program;
    let proof = owner::certify(&program).unwrap();
    let mut bypass = program.clone();
    let load = proof.read + 1 + OpCode::Stloc.operand_len();
    bypass.code[load + 1] = proof.issued.try_into().unwrap();
    assert!(
        owner::certify(&bypass).is_none(),
        "reader result bypass must fail"
    );
    let mut clobber = program.clone();
    clobber.code[proof.held + 1] = proof.owner.try_into().unwrap();
    assert!(
        owner::certify(&clobber).is_none(),
        "collection result cannot clobber live box"
    );
    let mut child = program.clone();
    let first = child.function_regions[1].start_ip as usize;
    let capture = child.callable_prototypes[0].capture_slots[0];
    child.code[first + 1] = u8::try_from(capture + 1).unwrap();
    assert!(
        owner::certify(&child).is_none(),
        "wrong child capture load must fail"
    );
    let bind = super::decode_vmbc(&program.code)
        .into_iter()
        .find(|(_, op, operands)| {
            *op == OpCode::Call
                && super::call_import(operands)
                    == usize::from(BuiltinFunction::BindCallable.call_index())
        })
        .unwrap();
    let mut wrong_source = program;
    let capture_load =
        bind.0 - (1 + OpCode::Call.operand_len()) - (1 + OpCode::Ldloc.operand_len());
    wrong_source.code[capture_load + 1] = proof.owner.try_into().unwrap();
    assert!(
        owner::certify(&wrong_source).is_none(),
        "wrong bind input must fail"
    );
    verify_publication_preflight(wrong_source_path(&source));
}

fn wrong_source_path(path: &Path) -> Program {
    let p = vm::compile_source_file_with_options(path, strict_lua_compile_options().unwrap())
        .unwrap()
        .program;
    vm::vmbc::decode_program(&vm::vmbc::encode_program(&p).unwrap()).unwrap()
}

fn verify_publication_preflight(program: Program) {
    use crate::heap::{self, HeapLimits};
    let start = owner::certify(&program).unwrap().install - 1 - OpCode::Call.operand_len();
    let mut vm = bound(program.clone());
    at(&mut vm, start, 0);
    let Value::Callable(f) = &vm.stack()[2] else {
        panic!("expected VM-issued closure")
    };
    let f: Arc<CallableValue> = Arc::clone(f);
    for (nodes, edges, expected) in [
        (3, 3, Err(HeapError::NodeCapacity)),
        (4, 2, Err(HeapError::EdgeCapacity)),
        (4, 3, Ok(())),
    ] {
        let mut h = LuaHeap::new(HeapLimits {
            nodes,
            edges,
            ..HeapLimits::production()
        });
        let receiver = h.alloc().unwrap();
        let captured = h.alloc().unwrap();
        let snapshot = |h: &LuaHeap| {
            (
                h.stats(),
                h.scheduler_state(),
                h.slot_generation(0),
                h.slot_generation(1),
                h.scan_meter(),
            )
        };
        let before = snapshot(&h);
        let installed = h.install_table_field_callable(receiver, captured, Arc::clone(&f));
        assert_eq!(
            installed.as_ref().map(|_| ()).map_err(Clone::clone),
            expected
        );
        if let Ok((closure, cell)) = installed {
            assert_eq!(h.upvalue_of(closure), Ok(cell));
            assert_eq!(h.read_upvalue(closure), Ok(captured));
            let (_, stored) = h.read_table_field_callable(receiver, "run").unwrap();
            assert!(Arc::ptr_eq(&stored, &f));
            let published = snapshot(&h);
            assert_eq!(
                h.install_table_field_callable(receiver, captured, Arc::clone(&f)),
                Err(HeapError::WrongKind)
            );
            assert_eq!(snapshot(&h), published);
        } else {
            assert_eq!(snapshot(&h), before);
            assert_eq!(
                h.read_table_field_callable(receiver, "run").unwrap_err(),
                HeapError::StaleHandle
            );
        }
        println!("publication limits nodes={nodes} edges={edges}: {expected:?}");
    }
    drop(f);

    // Exercise the actual owned adapter, not just the storage primitive.
    for phase in ["open-frame", "parked-mark", "release"] {
        let mut vm = bound(program.clone());
        at(&mut vm, start, 0);
        let receiver_value = vm.stack()[0].clone();
        let captured_value = vm.stack()[3].clone();
        let receiver = Issued::read(&mut vm, &receiver_value);
        let captured = Issued::read(&mut vm, &captured_value);
        let frame = edit(&mut vm, |h| {
            h.alloc()?; // An unreachable slot forces a real Release window.
            let frame = h.enter_roots(2)?;
            h.write_root(frame, 0, receiver.table)?;
            h.write_root(frame, 1, captured.table)?;
            Ok(frame)
        });
        let expected = match phase {
            "open-frame" => HeapError::StaleFrame,
            "parked-mark" => {
                heap::open_fixed_step(&mut vm.host_context()).unwrap();
                assert!(heap::saved_mark_watch(&vm.host_context()).is_some());
                HeapError::MarkDenied
            }
            "release" => {
                heap::open_fixed_step(&mut vm.host_context()).unwrap();
                assert!((0..1024).any(|_| matches!(
                    heap::step_fixed_frames(&mut vm.host_context(), 1).unwrap(),
                    heap::StepOutcome::Published { .. }
                )));
                assert_eq!(
                    heap::saved_tail_state(&mut vm.host_context())
                        .unwrap()
                        .unwrap()
                        .phase,
                    heap::SavedTailPhase::Release
                );
                HeapError::SweepPending
            }
            _ => unreachable!(),
        };
        let snapshot = |vm: &mut Vm| {
            let heap = inspect(vm, |h| {
                (
                    h.stats(),
                    h.scan_meter(),
                    h.scheduler_state(),
                    h.current_frame(),
                )
            });
            let mut host = vm.host_context();
            (
                heap,
                heap::saved_mark_watch(&host),
                heap::saved_tail_state(&mut host).unwrap(),
                heap::table_marked(&host, receiver.table),
                heap::table_marked(&host, captured.table),
            )
        };
        let before = snapshot(&mut vm);
        let failure = step_error(&mut vm);
        assert!(
            matches!(&failure, VmError::HostError(m) if *m == expected.to_string()),
            "{phase}: {failure:?}"
        );
        assert_eq!(snapshot(&mut vm), before);
        assert_eq!(inspect(&mut vm, LuaHeap::current_frame), Some(frame));
        assert_eq!(
            inspect(&mut vm, |h| h
                .read_table_field_callable(receiver.table, "run"))
            .unwrap_err(),
            HeapError::StaleHandle
        );
        receiver.live(&mut vm);
        captured.live(&mut vm);
        println!("publication refusal {phase}: {failure:?}");
    }
}
