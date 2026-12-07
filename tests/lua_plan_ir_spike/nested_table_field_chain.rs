//! Source, VMBC and interpreter controls for the sealed two-level table chain.
use crate::heap::{self, GuestClass, HeapError, LuaHeap, LuaTableResource, TableRef};
use crate::host_owner::{self, Collection, nested_table_field_chain as owner};
use pd_vm_compat_frontends::{STRICT_LUA_PLUGIN, strict_lua_compile_options};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Weak},
};
use vm::host_api::HostParamPassing;
use vm::vm::VmFrameContinuation;
use vm::{
    BuiltinFunction, CaptureBindingMode, Expr, HostTypeSchema as Host, OpCode, Program,
    SourcePlugin, Stmt, TypeSchema, Value,
};
use vm::{ResourceHandle, Vm, VmError, VmStatus, VmYieldReason};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "tests/fixtures/luajit/strict-nested-table-field-chain/{name}.lua"
    ))
}

fn compile(path: &Path) -> Program {
    vm::compile_source_file_with_options(path, strict_lua_compile_options().unwrap())
        .unwrap_or_else(|err| panic!("{}: {err}", path.display()))
        .program
}

#[test]
fn source_cli_emits_certified_two_hop_call() {
    let artifacts = std::env::temp_dir().join(format!("nested-chain-{}", std::process::id()));
    fs::create_dir(&artifacts).unwrap();
    let name = "named";
    let source = fixture(name);
    let text = fs::read_to_string(&source).unwrap();
    let ir = STRICT_LUA_PLUGIN.parse_source(&text).unwrap();
    assert_eq!(ir.locals, 10);
    let callers: Vec<_> = ir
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
            Some((
                declared_schema,
                expr.host_call_resolution().unwrap().name.as_str(),
            ))
        })
        .collect();
    assert_eq!(
        callers,
        [(
            &Some(TypeSchema::Callable {
                params: vec![],
                result: Box::new(TypeSchema::Float),
            }),
            "lua_internal::read_nested_table_field_chain_callable"
        )]
    );
    let planned = super::plan::seal_source(&text, &super::catalog()).unwrap();
    let b = planned.budget();
    assert_eq!(
        (
            b.blocks,
            b.bindings,
            b.call_sites,
            b.host_calls,
            b.ast_nodes,
            b.plan_nodes,
            b.locals,
            b.instructions
        ),
        (4, 5, 3, 10, 57, 57, 10, 17)
    );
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
    let bytes = vm::vmbc::encode_program(&compile(&source)).unwrap();
    assert_eq!(fs::read(output).unwrap(), bytes, "{name}");
    let decoded = vm::vmbc::decode_program(&bytes).unwrap();
    let proof = owner::certify(&decoded).expect("entire decoded root and child must certify");
    check_imports(&decoded);
    let code = super::decode_vmbc(&decoded.code);
    let i = code.iter().position(|i| i.0 == proof.read).unwrap();
    assert_eq!(
        (code[i - 1].1, code[i - 1].2.as_slice()),
        (OpCode::Call, &[5, 0, 3][..])
    );
    assert_eq!(
        (code[i].1, code[i + 1].1, code[i + 2].1),
        (OpCode::Stloc, OpCode::Ldloc, OpCode::CallValue)
    );
    assert_eq!(code[i].2, [proof.staged as u8]);
    assert_eq!(code[i].2, code[i + 1].2);
    assert_eq!(code[i + 2].2, [0]);
    assert_eq!(
        code.iter().filter(|row| row.1 == OpCode::CallValue).count(),
        1
    );
    let mut constant_uses: Vec<_> = code
        .iter()
        .filter(|(_, op, _)| *op == OpCode::Ldc)
        .map(|(_, _, index)| u32::from_le_bytes(index.as_slice().try_into().unwrap()) as usize)
        .collect();
    constant_uses.sort_unstable();
    constant_uses.dedup();
    assert_eq!(
        constant_uses,
        (0..decoded.constants.len()).collect::<Vec<_>>()
    );
    let [root, child] = decoded.function_regions.as_slice() else {
        panic!("one root and child")
    };
    println!(
        "{name}: bytes={} plan={b:?} proof={proof:?} root_locals={} child_locals={} regions={root:?}/{child:?} call={} return_ip={}",
        bytes.len(),
        decoded.local_count,
        decoded.callable_prototypes[0].frame_local_count,
        code[i + 2].0,
        code[i + 3].0
    );
    println!(
        "constants={:?} prototype={:?} instructions={code:?}",
        decoded.constants, decoded.callable_prototypes[0]
    );
    fs::remove_dir_all(artifacts).unwrap();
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
            "install_nested_table_field_chain",
            vec![
                ("outer", table()),
                ("outer_key", Host::String),
                ("inner", table()),
                ("inner_key", Host::String),
                ("f", callable()),
            ],
            Host::Null,
        ),
        (
            "collect_nested_table_field_chain_held",
            vec![("outer", table())],
            Host::Float,
        ),
        (
            "read_nested_table_field_chain_callable",
            vec![
                ("outer", table()),
                ("outer_key", Host::String),
                ("inner_key", Host::String),
            ],
            callable(),
        ),
        (
            "collect_nested_table_field_chain_retired",
            vec![],
            Host::Float,
        ),
    ];
    assert_eq!(program.imports.len(), expected.len());
    let schemas = program.host_import_schemas();
    assert_eq!(schemas.len(), expected.len());
    const PRIVATE: u64 = 15_041_199_502_491_396_364;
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
fn near_misses_keep_parent_refusal() {
    use super::plan::{Phase, PlanErrorKind};
    let source = fs::read_to_string(fixture("named")).unwrap();
    for (from, to) in [
        ("outer.inner", "outer.wrong"),
        ("inner.run", "inner.work"),
        ("outer.inner.run()", "outer[outer.inner].run()"),
        ("outer.inner.run()", "outer.inner.extra.run()"),
        ("return inner[1]", "return outer[1]"),
        ("    inner.run = f", "    inner[1] = 42\n    inner.run = f"),
        ("local outer = {}", "local collectgarbage = {}"),
    ] {
        let changed = source.replace(from, to);
        assert_ne!(source, changed);
        let err = super::plan::seal_source(&changed, &super::catalog()).expect_err(to);
        assert_eq!(err.phase, Phase::Plan);
        let location = (err.span.start, err.span.end, err.line, err.column);
        if to.starts_with("local collectgarbage") {
            assert_eq!(location, (225, 239, 15, 1));
            assert!(matches!(
                err.kind,
                PlanErrorKind::ShadowedBuiltin { binding: 0, .. }
            ));
        } else {
            assert_eq!(location, (73, 115, 5, 15));
            assert!(matches!(
                err.kind,
                PlanErrorKind::UnsupportedExpression {
                    shape: "non-table local initializer"
                }
            ));
        }
    }

    let artifacts =
        std::env::temp_dir().join(format!("nested-chain-near-miss-{}", std::process::id()));
    fs::create_dir(&artifacts).unwrap();
    let both_source = artifacts.join("bracket-both.lua");
    let write_source = fs::read_to_string(fixture("bracket-write")).unwrap();
    let both = write_source.replace("outer.inner.run()", "outer[\"inner\"][\"run\"]()");
    assert_ne!(both, write_source);
    fs::write(&both_source, both).unwrap();
    for (name, source) in [
        ("bracket-write", fixture("bracket-write")),
        ("bracket-call", fixture("bracket-call")),
        ("bracket-both", both_source),
    ] {
        assert_bracket_near_miss(&source, &artifacts.join(format!("{name}.vmbc")));
        let text = fs::read_to_string(&source).unwrap();
        let err = super::plan::seal_source(&text, &super::catalog()).expect_err(name);
        assert_eq!(err.phase, Phase::Plan, "{name}");
        assert_eq!(
            (err.span.start, err.span.end, err.line, err.column),
            (73, 115, 5, 15),
            "{name}"
        );
        assert!(matches!(
            err.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "non-table local initializer"
            }
        ));
    }
    fs::remove_dir_all(artifacts).unwrap();
}

fn assert_bracket_near_miss(source: &Path, output: &Path) {
    let cli = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg("--emit-vmbc")
        .arg(output)
        .arg(source)
        .output()
        .unwrap();
    let expected_stderr = format!(
        r#"Error: Custom {{ kind: Other, error: "error: Plan refusal at bytes 73..115 (line 5, column 15): UnsupportedExpression {{ shape: \"non-table local initializer\" }}\n --> {}:5:1\n  |\n  5 |     local f = function()\n  | ^^^^^^^^^^^^^^^^^^^^^^^^" }}"#,
        source.display(),
    );
    assert_eq!(
        cli.status.code(),
        Some(1),
        "{}: stdout={:?}, stderr={:?}",
        source.display(),
        String::from_utf8_lossy(&cli.stdout),
        String::from_utf8_lossy(&cli.stderr),
    );
    assert!(cli.stdout.is_empty());
    assert_eq!(cli.stderr, (expected_stderr + "\n").as_bytes());
    assert!(!output.exists());
}

#[test]
fn certificate_refuses_changes_to_chain_dataflow() {
    let bytes = vm::vmbc::encode_program(&compile(&fixture("named"))).unwrap();
    let fresh = || vm::vmbc::decode_program(&bytes).unwrap();
    let original = fresh();
    let proof = owner::certify(&original).unwrap();
    let code = super::decode_vmbc(&original.code);
    let bind = code
        .iter()
        .position(|(_, op, operands)| {
            *op == OpCode::Call
                && super::call_import(operands)
                    == usize::from(BuiltinFunction::BindCallable.call_index())
        })
        .unwrap();
    let capture_load = code[bind - 2].0;
    let reader_store = code.iter().position(|i| i.0 == proof.read).unwrap();
    let child = original.function_regions[1].start_ip as usize;
    let call_width = 1 + OpCode::Call.operand_len();
    for (label, address, replacement) in [
        (
            "wrong closure capture input",
            capture_load + 1,
            proof.owner as u8,
        ),
        (
            "wrong held argument",
            proof.held - call_width - 1,
            proof.captured as u8,
        ),
        ("wrong held arity", proof.held - 1, 2),
        ("wrong reader import", proof.read - call_width + 1, 2),
        ("clobber outer", proof.held + 1, proof.owner as u8),
        (
            "bypass staging",
            code[reader_store + 1].0 + 1,
            proof.owner as u8,
        ),
        ("child reads wrong slot", child + 1, 1),
        ("extra child exit", child, OpCode::Ret as u8),
    ] {
        let mut mutant = fresh();
        assert_ne!(mutant.code[address], replacement, "{label}");
        mutant.code[address] = replacement;
        assert!(owner::certify(&mutant).is_none(), "{label}");
    }
    let mut wrong_key = fresh();
    let key = wrong_key
        .constants
        .iter_mut()
        .find(|v| matches!(v, Value::String(s) if s.as_str() == "inner"))
        .unwrap();
    *key = Value::String(std::sync::Arc::new("run".into()));
    assert!(owner::certify(&wrong_key).is_none(), "outer key changed");
    let mut wrong_mode = fresh();
    wrong_mode.callable_prototypes[0].capture_modes = vec![CaptureBindingMode::Borrow];
    assert!(owner::certify(&wrong_mode).is_none(), "non-Copy capture");
    let mut wrong_clear = fresh();
    let held = code
        .iter()
        .position(|i| i.0 == proof.held - call_width)
        .unwrap();
    let mut removed = 0;
    for [(_, load, index), (ip, store, slot)] in code[..held].array_windows() {
        if *load == OpCode::Ldc
            && *store == OpCode::Stloc
            && slot == &[proof.captured as u8]
            && original.constants[u32::from_le_bytes(index.as_slice().try_into().unwrap()) as usize]
                == Value::Null
        {
            wrong_clear.code[ip + 1] = 0;
            removed += 1;
        }
    }
    assert!(removed > 0);
    assert!(
        owner::certify(&wrong_clear).is_none(),
        "inner slot no longer cleared"
    );
    let mut schema_variant = fresh();
    let mut schemas: Vec<_> = schema_variant
        .host_import_schemas()
        .iter()
        .cloned()
        .map(Option::unwrap)
        .collect();
    schemas[3].fingerprint = schemas[0].fingerprint;
    schema_variant = schema_variant.with_host_import_schemas(schemas).unwrap();
    let bytes = vm::vmbc::encode_program(&schema_variant).unwrap();
    let schema_variant = vm::vmbc::decode_program(&bytes).unwrap();
    assert!(
        owner::certify(&schema_variant).is_none(),
        "wrong private fingerprint"
    );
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lane {
    Ordinary,
    UnrootedBeforeInstall,
    UnrootedBeforeHeld,
    OuterEdge,
    RunEdge,
    UpvalueEdge,
    CurrentEdge,
    MissingOuterRead,
    WrongOuterRead,
    MissingRunRead,
    WrongRunRead,
    ChildRead,
    Disabled,
}

#[test]
fn runtime_collects_twice_and_calls_through_both_edges() {
    let program = compile(&fixture("named"));
    let program = vm::vmbc::decode_program(&vm::vmbc::encode_program(&program).unwrap()).unwrap();
    let proof = owner::certify(&program).unwrap();
    let width = 1 + OpCode::Call.operand_len();
    let code = super::decode_vmbc(&program.code);
    let read = code.iter().find(|row| row.0 == proof.read - width).unwrap();
    let argc = usize::from(read.2[2]);
    assert_eq!(
        program.host_import_schemas()[super::call_import(&read.2)]
            .as_ref()
            .unwrap()
            .arity(),
        argc
    );
    let invoke = code.iter().find(|row| row.1 == OpCode::CallValue).unwrap();
    assert_eq!(invoke.2, [0]);
    let resume = invoke.0 + 1 + OpCode::CallValue.operand_len();
    let entry = program.function_regions[1].start_ip as usize;
    let proto = &program.callable_prototypes[0];
    let orphan_write = code
        .iter()
        .rev()
        .find(|(ip, op, args)| {
            *ip < proof.held - width && *op == OpCode::Call && super::call_import(args) == 1
        })
        .unwrap()
        .0;
    for lane in [
        Lane::Ordinary,
        Lane::UnrootedBeforeInstall,
        Lane::UnrootedBeforeHeld,
        Lane::OuterEdge,
        Lane::RunEdge,
        Lane::UpvalueEdge,
        Lane::CurrentEdge,
        Lane::MissingOuterRead,
        Lane::WrongOuterRead,
        Lane::MissingRunRead,
        Lane::WrongRunRead,
        Lane::ChildRead,
        Lane::Disabled,
    ] {
        println!("nested chain {lane:?}");
        let mut vm = bound(program.clone());
        let disabled = lane == Lane::Disabled;
        if disabled {
            host_owner::install(&mut vm, Collection::Disabled).unwrap();
        }
        at(&mut vm, proof.install - width, 0);
        let [
            outer,
            Value::String(outer_key),
            inner,
            Value::String(inner_key),
            Value::Callable(f),
        ] = vm.stack()
        else {
            panic!("typed installation arguments");
        };
        assert_eq!((outer_key.as_str(), inner_key.as_str()), ("inner", "run"));
        let (outer, inner, issued) = (outer.clone(), inner.clone(), Arc::downgrade(f));
        let (outer, inner) = (Issued::read(&mut vm, &outer), Issued::read(&mut vm, &inner));
        outer.live(&mut vm);
        inner.live(&mut vm);
        let before = inspect(&mut vm, LuaHeap::stats);
        assert_eq!((before.live_nodes, before.live_edges), (2, 1));
        if lane == Lane::UnrootedBeforeInstall {
            // The arguments are already staged, but the four chain edges
            // have not been published and no Lua root packet was provided.
            completion(&mut vm, 0, 2, 0, 0);
            heap::scheduler_collect_with_roots(&mut vm.host_context(), &[]).unwrap();
            completion(&mut vm, 1, 0, 0, 0);
            assert_eq!((vm.ip(), vm.call_depth()), (proof.install - width, 0));
            assert_eq!(vm.stack().len(), 5);
            outer.assert_carrier(&vm.stack()[0]);
            inner.assert_carrier(&vm.stack()[2]);
            assert!(
                matches!(&vm.stack()[4], Value::Callable(f) if issued.ptr_eq(&Arc::downgrade(f)))
            );
            outer.closed(&mut vm);
            inner.closed(&mut vm);
            println!(
                "before installation: both stack carriers unchanged, both original tokens ResourceAlreadyClosed"
            );
            continue;
        }
        at(&mut vm, proof.install, 0);
        assert_eq!(vm.stack(), [Value::Null]);
        let (closure, cell) = inspect(&mut vm, |h| {
            assert_eq!(
                h.read_nested_chain_inner(outer.table, "inner"),
                Ok(inner.table)
            );
            let (closure, stored) = h.read_nested_chain_callable(inner.table, "run").unwrap();
            assert!(issued.ptr_eq(&Arc::downgrade(&stored)));
            let cell = h.upvalue_of(closure).unwrap();
            assert_eq!(h.read_upvalue(closure), Ok(inner.table));
            let s = h.stats();
            assert_eq!((s.live_nodes, s.live_edges, s.collections), (4, 5, 0));
            (closure, cell)
        });
        at(&mut vm, orphan_write + width, 0);
        let value = vm.stack().last().unwrap().clone();
        let orphan = Issued::read(&mut vm, &value);
        drop(value);
        orphan.live(&mut vm);
        at(&mut vm, proof.held - width, 0);
        root_frame(&vm);
        assert_eq!(vm.execution_frames().len(), 1);
        for slot in [proof.issued, proof.captured, proof.orphan] {
            assert_eq!(vm.locals()[slot], Value::Null);
        }
        assert_eq!(vm.stack().len(), 1);
        outer.assert_carrier(&vm.stack()[0]);
        completion(&mut vm, 0, 5, 0, 0);
        if lane == Lane::UnrootedBeforeHeld {
            // At G1's Call IP, bypass the held adapter that normally supplies
            // [outer]. Neither the argument nor its local slot is a Lua root.
            outer.assert_carrier(&vm.locals()[proof.owner]);
            heap::scheduler_collect_with_roots(&mut vm.host_context(), &[]).unwrap();
            completion(&mut vm, 1, 0, 0, 0);
            assert_eq!((vm.ip(), vm.call_depth()), (proof.held - width, 0));
            assert_eq!(vm.stack().len(), 1);
            outer.assert_carrier(&vm.stack()[0]);
            outer.assert_carrier(&vm.locals()[proof.owner]);
            outer.closed(&mut vm);
            inner.closed(&mut vm);
            orphan.closed(&mut vm);
            inspect(&mut vm, |h| {
                assert!(!h.closure_alive(closure));
                assert!(!h.upvalue_alive(cell));
            });
            assert!(issued.upgrade().is_none());
            println!(
                "before G1: outer stack/local carriers unchanged, all three original tokens ResourceAlreadyClosed"
            );
            continue;
        }
        if lane == Lane::Ordinary {
            epoch(&mut vm);
            completion(&mut vm, 0, 5, 0, 0);
        }
        // The table is threaded through two independent paths in the cycle.
        // In particular, losing CURRENT leaves it live through outer.inner.
        let omission = match lane {
            Lane::OuterEdge => {
                edit(&mut vm, |h| {
                    h.set_named_scalar(outer.table, "inner", Value::Null)
                });
                Some((false, false, false, 1))
            }
            Lane::RunEdge => {
                edit(&mut vm, |h| {
                    h.set_named_scalar(inner.table, "run", Value::Null)
                });
                Some((true, false, false, 2))
            }
            Lane::UpvalueEdge => {
                edit(&mut vm, |h| h.unlink_closed_capture_edge(closure));
                Some((true, true, false, 3))
            }
            Lane::CurrentEdge => {
                edit(&mut vm, |h| h.clear_upvalue(cell));
                Some((true, true, true, 4))
            }
            _ => None,
        };
        if let Some((inner_live, closure_live, cell_live, live)) = omission {
            let failure = step_error(&mut vm);
            assert_eq!(vm.ip(), proof.held);
            assert!(matches!(failure, VmError::HostError(_)), "{failure:?}");
            completion(&mut vm, 1, live, live, 1);
            outer.live(&mut vm);
            orphan.closed(&mut vm);
            if inner_live {
                inner.live(&mut vm);
            } else {
                inner.closed(&mut vm);
            }
            inspect(&mut vm, |h| {
                assert_eq!(h.closure_alive(closure), closure_live);
                assert_eq!(h.upvalue_alive(cell), cell_live);
            });
            assert_eq!(issued.upgrade().is_some(), closure_live);
            continue;
        }
        at(&mut vm, proof.held, 0);
        assert_eq!(vm.stack(), [Value::Float(0.0)]);
        if disabled {
            completion(&mut vm, 0, 5, 0, 0);
            orphan.live(&mut vm);
        } else {
            completion(&mut vm, 1, 4, 4, 1);
            orphan.closed(&mut vm);
        }
        outer.live(&mut vm);
        inner.live(&mut vm);
        at(&mut vm, proof.read - width, 0);
        let [
            outer_arg,
            Value::String(outer_key),
            Value::String(inner_key),
        ] = &vm.stack()[vm.stack().len().checked_sub(argc).unwrap()..]
        else {
            panic!("reader argument tail");
        };
        outer.assert_carrier(outer_arg);
        assert_eq!((outer_key.as_str(), inner_key.as_str()), ("inner", "run"));
        if let Some((table, key, wrong_kind)) = match lane {
            Lane::MissingOuterRead => Some((outer.table, "inner", false)),
            Lane::WrongOuterRead => Some((outer.table, "inner", true)),
            Lane::MissingRunRead => Some((inner.table, "run", false)),
            Lane::WrongRunRead => Some((inner.table, "run", true)),
            _ => None,
        } {
            let (replacement, expected) = if wrong_kind {
                (Value::Float(9.0), HeapError::WrongKind)
            } else {
                (Value::Null, HeapError::StaleHandle)
            };
            edit(&mut vm, |h| h.set_named_scalar(table, key, replacement));
            // The ticket and the other hop still refer to the same identities.
            // Returning a cached function instead of reading this edge fails here.
            assert!(issued.upgrade().is_some());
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
            outer.live(&mut vm);
            inner.live(&mut vm);
            continue;
        }
        at(&mut vm, proof.read, 0);
        assert!(matches!(vm.stack(), [Value::Callable(f)] if issued.ptr_eq(&Arc::downgrade(f))));
        at(&mut vm, invoke.0, 0);
        assert!(matches!(vm.stack(), [Value::Callable(f)] if issued.ptr_eq(&Arc::downgrade(f))));
        if lane == Lane::Ordinary {
            epoch(&mut vm);
        }
        at(&mut vm, entry, 1);
        root_frame(&vm);
        let frames = vm.execution_frames();
        let [root, child] = frames.as_slice() else {
            panic!("expected root and child");
        };
        assert_eq!(child.prototype_id, Some(0));
        assert_eq!(child.local_base, root.local_count);
        assert_eq!(child.operand_stack_base, 0);
        assert_eq!(child.local_count, proto.frame_local_count);
        assert_eq!(
            child.continuation,
            VmFrameContinuation::ResumeBytecode { return_ip: resume }
        );
        inner.assert_carrier(&vm.locals()[child.local_base + usize::from(proto.capture_slots[0])]);
        inner.live(&mut vm);
        let answer = if lane == Lane::ChildRead {
            edit(&mut vm, |h| {
                h.set_number_scalar(inner.table, 1.0, Value::Float(73.0))
            });
            73.0
        } else {
            42.0
        };
        at(&mut vm, resume, 0);
        assert_eq!(vm.execution_frames().len(), 1);
        assert_eq!(vm.stack(), [Value::Float(answer)]);
        at(&mut vm, proof.retired - width, 0);
        assert!(vm.stack().is_empty());
        for slot in [proof.owner, proof.staged] {
            assert_eq!(vm.locals()[slot], Value::Null);
        }
        outer.live(&mut vm);
        inner.live(&mut vm);
        assert_eq!(
            inspect(&mut vm, |h| h.read_upvalue(closure)),
            Ok(inner.table)
        );
        // Hold the original Core Array outside the VM across G2. A Core Arc is
        // not authority to keep a Lua generation or its typed token alive.
        let core = outer
            .carrier
            .upgrade()
            .expect("original outer carrier before G2");
        at(&mut vm, proof.retired, 0);
        assert_eq!(vm.stack(), [Value::Float(0.0)]);
        if disabled {
            completion(&mut vm, 0, 5, 0, 0);
            outer.live(&mut vm);
            inner.live(&mut vm);
        } else {
            completion(&mut vm, 2, 0, 0, 1);
            outer.assert_carrier(&Value::Array(core));
            outer.closed(&mut vm);
            inner.closed(&mut vm);
            inspect(&mut vm, |h| {
                assert!(!h.closure_alive(closure));
                assert!(!h.upvalue_alive(cell));
                assert_eq!(
                    h.closure_callable(closure).unwrap_err(),
                    HeapError::StaleHandle
                );
            });
            assert!(issued.upgrade().is_none());
        }
        vm.clear_fuel();
        assert_eq!(run(&mut vm).unwrap(), VmStatus::Halted);
        assert_eq!(vm.stack(), [Value::Float(answer)]);
        if disabled {
            vm.reset_for_reuse().unwrap();
            assert!(vm.host_context().scope_state::<LuaHeap>().is_none());
            assert!(issued.upgrade().is_none());
            assert_eq!(run(&mut vm).unwrap(), VmStatus::Halted);
            assert_eq!(vm.stack(), [Value::Float(42.0)]);
            completion(&mut vm, 2, 0, 0, 1);
            assert_eq!(
                inspect(&mut vm, |h| h.published_token(outer.table)),
                Err(HeapError::WrongDomain)
            );
            assert_eq!(
                inspect(&mut vm, |h| h.published_token(inner.table)),
                Err(HeapError::WrongDomain)
            );
        }
    }
}
fn before_install(program: &Program, ip: usize) -> (Vm, Issued, Issued) {
    let mut vm = bound(program.clone());
    at(&mut vm, ip, 0);
    let outer = vm.stack()[0].clone();
    let inner = vm.stack()[2].clone();
    let outer = Issued::read(&mut vm, &outer);
    let inner = Issued::read(&mut vm, &inner);
    (vm, outer, inner)
}

#[test]
fn publication_applies_four_edges_only_after_quota_preflight() {
    let program = compile(&fixture("named"));
    let proof = owner::certify(&program).unwrap();
    let ip = proof.install - 1 - OpCode::Call.operand_len();
    for (nodes, edges, max_generation, expected) in [
        (3, 5, 8, Some(HeapError::NodeCapacity)),
        (4, 4, 8, Some(HeapError::EdgeCapacity)),
        (4, 5, 0, Some(HeapError::GenerationExhausted)),
        (4, 5, 8, None),
    ] {
        let (mut vm, outer, inner) = before_install(&program, ip);
        let Value::Callable(f) = &vm.stack()[4] else {
            panic!("VM-issued callable");
        };
        let weak = Arc::downgrade(f);
        edit(&mut vm, |h| {
            h.constrain_capture_limits(heap::HeapLimits {
                nodes,
                edges,
                max_generation,
                ..h.limits_for_test()
            });
            Ok(())
        });
        let snapshot = |vm: &mut Vm| {
            inspect(vm, |h| {
                (
                    h.stats(),
                    h.scheduler_state(),
                    h.scan_meter(),
                    (0..4)
                        .map(|slot| h.slot_generation(slot))
                        .collect::<Vec<_>>(),
                )
            })
        };
        let before = snapshot(&mut vm);
        assert_eq!((before.0.live_edges, before.0.edge_slots), (1, 1));
        if let Some(ref expected) = expected {
            let error = step_error(&mut vm);
            assert!(
                matches!(&error, VmError::HostError(msg) if *msg == expected.to_string()),
                "{error:?}"
            );
            assert_eq!(vm.ip(), proof.install);
            assert_eq!(snapshot(&mut vm), before);
            inspect(&mut vm, |h| {
                assert_eq!(
                    h.read_nested_chain_inner(outer.table, "inner"),
                    Err(HeapError::StaleHandle)
                );
                assert_eq!(
                    h.read_nested_chain_callable(inner.table, "run")
                        .unwrap_err(),
                    HeapError::StaleHandle
                );
            });
        } else {
            at(&mut vm, proof.install, 0);
            inspect(&mut vm, |h| {
                let s = h.stats();
                assert_eq!(
                    (
                        s.live_edges - before.0.live_edges,
                        s.edge_slots - before.0.edge_slots
                    ),
                    (4, 4)
                );
                assert_eq!((s.live_nodes, s.collections), (4, 0));
                assert_eq!(
                    h.read_nested_chain_inner(outer.table, "inner"),
                    Ok(inner.table)
                );
                let (closure, stored) = h.read_nested_chain_callable(inner.table, "run").unwrap();
                assert!(weak.ptr_eq(&Arc::downgrade(&stored)));
                let cell = h.upvalue_of(closure).unwrap();
                assert!(h.upvalue_alive(cell));
                assert_eq!(h.read_upvalue(closure), Ok(inner.table));
            });
        }
        outer.live(&mut vm);
        inner.live(&mut vm);
        println!(
            "publication nodes={nodes} edges={edges} generation={max_generation}: {expected:?}"
        );
    }
}

#[test]
fn publication_never_reclaims_another_owners_cursor_gap() {
    let program = compile(&fixture("named"));
    let proof = owner::certify(&program).unwrap();
    let ip = proof.install - 1 - OpCode::Call.operand_len();
    for room in [3, 4] {
        let (mut vm, outer, inner) = before_install(&program, ip);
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
        assert!(!inspect(&mut vm, |h| h.alive(dead)));
        let before = inspect(&mut vm, LuaHeap::stats);
        assert_eq!(before.edge_slots - before.live_edges, 1);
        let gap = inspect(&mut vm, |h| h.number_cursor_gap(weak, 1.0)).unwrap();
        assert_eq!(gap.1, weak.generation());
        edit(&mut vm, |h| {
            h.constrain_capture_limits(heap::HeapLimits {
                edges: before.edge_slots + room,
                ..h.limits_for_test()
            });
            Ok(())
        });
        if room == 3 {
            let err = step_error(&mut vm);
            assert!(
                matches!(&err, VmError::HostError(msg) if *msg == HeapError::EdgeCapacity.to_string()),
                "{err:?}"
            );
            assert_eq!(vm.ip(), proof.install);
            assert_eq!(inspect(&mut vm, LuaHeap::stats), before);
        } else {
            at(&mut vm, proof.install, 0);
            inspect(&mut vm, |h| {
                assert_eq!(h.stats().edge_slots - before.edge_slots, 4);
                assert_eq!(h.stats().live_edges - before.live_edges, 4);
                assert_eq!(
                    h.read_nested_chain_inner(outer.table, "inner"),
                    Ok(inner.table)
                );
                let (closure, _) = h.read_nested_chain_callable(inner.table, "run").unwrap();
                assert_eq!(h.read_upvalue(closure), Ok(inner.table));
            });
        }
        assert_eq!(
            inspect(&mut vm, |h| h.number_cursor_gap(weak, 1.0)),
            Some(gap)
        );
        outer.live(&mut vm);
        inner.live(&mut vm);
        println!(
            "cursor gap preserved at index {} generation {} with room {room}",
            gap.0, gap.1
        );
    }
}

#[test]
fn install_and_both_collections_refuse_non_idle_phases() {
    let program = compile(&fixture("named"));
    let p = owner::certify(&program).unwrap();
    let width = 1 + OpCode::Call.operand_len();
    for target in [p.install, p.held, p.retired] {
        for phase in [
            "frame",
            "parked mark",
            "mark cleanup",
            "release",
            "pending finalizer",
        ] {
            let (mut vm, outer, inner) = before_install(&program, p.install - width);
            if target != p.install {
                at(&mut vm, target - width, 0);
            }
            let frame = edit(&mut vm, |h| {
                h.alloc()?; // Unissued unreachable slot makes Release observable.
                let frame = h.enter_roots(2)?;
                h.write_root(frame, 0, outer.table)?;
                h.write_root(frame, 1, inner.table)?;
                Ok(frame)
            });
            let mut host = vm.host_context();
            let expected = match phase {
                "frame" => HeapError::StaleFrame,
                "parked mark" => {
                    heap::open_fixed_step(&mut host).unwrap();
                    assert!(heap::saved_mark_watch(&host).is_some());
                    HeapError::MarkDenied
                }
                "mark cleanup" => {
                    heap::with_heap(&mut host, |h| {
                        h.cancel_root_mark_for_test(frame, outer.table)
                    })
                    .unwrap();
                    let h = host.scope_state::<LuaHeap>().unwrap();
                    assert!(h.has_mark_cleanup());
                    assert!(heap::saved_mark_watch(&host).is_none());
                    assert_eq!(h.current_frame(), None);
                    HeapError::MarkDenied
                }
                "release" => {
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
                "pending finalizer" => {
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
                _ => unreachable!(),
            };
            let snapshot = |vm: &mut Vm| {
                let mut host = vm.host_context();
                let tail = heap::saved_tail_state(&mut host).unwrap();
                let h = host.scope_state::<LuaHeap>().unwrap();
                (
                    h.stats(),
                    h.scan_meter(),
                    h.scheduler_state(),
                    h.current_frame(),
                    heap::saved_mark_watch(&host),
                    tail,
                    h.has_mark_cleanup(),
                    h.pending_finalizer_records(),
                    h.read_nested_chain_inner(outer.table, "inner"),
                    h.read_nested_chain_callable(inner.table, "run")
                        .map(|(c, f)| (c, Arc::as_ptr(&f))),
                )
            };
            let before = snapshot(&mut vm);
            let err = step_error(&mut vm);
            assert!(
                matches!(&err, VmError::HostError(msg) if *msg == expected.to_string()),
                "{target} {phase}: {err:?}"
            );
            assert_eq!(vm.ip(), target);
            assert_eq!(snapshot(&mut vm), before, "{target} {phase}");
            outer.live(&mut vm);
            inner.live(&mut vm);
            println!("phase refusal return_ip={target} {phase}: {err:?}");
        }
    }
}

#[path = "detached_inner_capture.rs"]
mod detached_inner_capture;
