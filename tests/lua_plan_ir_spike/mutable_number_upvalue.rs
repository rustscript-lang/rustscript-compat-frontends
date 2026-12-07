use crate::heap::{self, CellValue, ClosureRef, HeapError, LuaHeap, UpvalueRef};
use crate::host_owner::{self, Collection, mutable_number_upvalue as owner};
use pd_vm_compat_frontends::STRICT_LUA_PLUGIN;
use std::{fs, path::Path, process::Command, sync::Weak};
use vm::vm::VmFrameContinuation;
use vm::{CaptureBindingMode, Expr, HostTypeSchema as Host, OpCode, Program, SourcePlugin, Stmt};

fn compile(path: &Path) -> Program {
    vm::compile_source_file_with_options(path, strict_lua_compile_options().unwrap())
        .unwrap()
        .program
}

struct FixtureDir(PathBuf);
impl Drop for FixtureDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
use super::*;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-mutable-number-upvalue")
        .join(format!("{name}.lua"))
}

#[test]
fn source_cli_seals_only_counter_shape() {
    let work = std::env::temp_dir().join(format!("mutable-number-{}", std::process::id()));
    fs::create_dir(&work).unwrap();
    let cleanup = FixtureDir(work);
    let output = cleanup.0.join("counter.vmbc");
    let cli_emit = |path: &Path| {
        Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
            .arg(path)
            .arg("--emit-vmbc")
            .arg(&output)
            .output()
            .unwrap()
    };
    for (name, start, end, line) in [
        ("no-write", 22, 49, 2),
        ("wrong-write", 22, 63, 2),
        ("wrong-read", 22, 63, 2),
        ("wrong-callee", 22, 63, 2),
        ("wrong-collect", 22, 63, 2),
        ("parenthesized-closure", 22, 65, 2),
        ("stale-return", 22, 83, 2),
        ("different-cell", 34, 75, 3),
    ] {
        let path = fixture(name);
        let source = fs::read_to_string(&path).unwrap();
        let err = plan::seal_source(&source, &catalog()).expect_err(name);
        assert_eq!(err.phase, Phase::Plan);
        assert_eq!(
            (err.span.start, err.span.end, err.line, err.column),
            (start, end, line, 11)
        );
        assert!(matches!(
            err.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "non-table local initializer"
            }
        ));
        let refused = cli_emit(&path);
        assert_eq!(refused.status.code(), Some(1));
        assert!(refused.stdout.is_empty() && !output.exists());
        assert!(String::from_utf8_lossy(&refused.stderr).contains(&format!(
            "Plan refusal at bytes {start}..{end} (line {line}, column 11)"
        )));
    }
    let path = fixture("counter");
    let source = fs::read_to_string(&path).unwrap();
    let planned = plan::seal_source(&source, &catalog()).expect("counter must seal");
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
        (165, 2, 4, 4, 5, 38, 38, 8, 11)
    );
    let ir = STRICT_LUA_PLUGIN.parse_source(&source).unwrap();
    assert_eq!(ir.locals, 8);
    let mut ir = ir;
    assert!(sample_expr(&mut ir).is_some_and(
        |e| matches!(e, Expr::BorrowMut(inner) if matches!(inner.as_ref(), Expr::Var(_)))
    ));
    let p = compile(&path);
    let emitted = cli_emit(&path);
    assert!(
        emitted.status.success(),
        "{}",
        String::from_utf8_lossy(&emitted.stderr)
    );
    assert!(emitted.stderr.is_empty());
    assert_eq!(
        fs::read(&output).unwrap(),
        vm::vmbc::encode_program(&p).unwrap()
    );
}

// Exact bytecode emitted by the pinned Core; both regions are covered.
const CODE: [u8; 169] = [
    0x02, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x02, 0x01, 0x00, 0x00, 0x00, 0x11, 0xa5, 0xff, 0x00,
    0x0f, 0x00, 0x11, 0xa6, 0xff, 0x02, 0x11, 0x94, 0xff, 0x02, 0x10, 0x01, 0x0f, 0x01, 0x0f, 0x00,
    0x02, 0x01, 0x00, 0x00, 0x00, 0x11, 0x93, 0xff, 0x01, 0x11, 0x02, 0x00, 0x02, 0x10, 0x04, 0x0f,
    0x01, 0x19, 0x00, 0x10, 0x02, 0x02, 0x02, 0x00, 0x00, 0x00, 0x10, 0x04, 0x0f, 0x01, 0x11, 0x03,
    0x00, 0x01, 0x10, 0x04, 0x0f, 0x01, 0x19, 0x00, 0x10, 0x03, 0x02, 0x03, 0x00, 0x00, 0x00, 0x10,
    0x01, 0x02, 0x04, 0x00, 0x00, 0x00, 0x10, 0x04, 0x02, 0x05, 0x00, 0x00, 0x00, 0x10, 0x06, 0x02,
    0x06, 0x00, 0x00, 0x00, 0x10, 0x07, 0x02, 0x07, 0x00, 0x00, 0x00, 0x10, 0x01, 0x11, 0x04, 0x00,
    0x00, 0x10, 0x04, 0x02, 0x08, 0x00, 0x00, 0x00, 0x10, 0x04, 0x0f, 0x02, 0x0f, 0x03, 0x03, 0x02,
    0x09, 0x00, 0x00, 0x00, 0x10, 0x02, 0x02, 0x0a, 0x00, 0x00, 0x00, 0x10, 0x03, 0x01, 0x0f, 0x05,
    0x10, 0x06, 0x0f, 0x06, 0x0f, 0x06, 0x02, 0x00, 0x00, 0x00, 0x00, 0x03, 0x11, 0x00, 0x00, 0x02,
    0x10, 0x07, 0x0f, 0x05, 0x11, 0x01, 0x00, 0x01, 0x01,
];

fn sample_expr(ir: &mut vm::FrontendIr) -> Option<&mut Expr> {
    let Stmt::Let {
        expr: Expr::Closure(closure),
        ..
    } = ir.stmts.get_mut(1)?
    else {
        return None;
    };
    let Expr::Block { stmts, .. } = closure.body.as_mut() else {
        return None;
    };
    let Stmt::Let { expr, .. } = stmts.first_mut()? else {
        return None;
    };
    Some(expr)
}

struct CopySample;
impl SourcePlugin for CopySample {
    fn flavor(&self) -> SourceFlavor {
        STRICT_LUA_PLUGIN.flavor()
    }
    fn extensions(&self) -> &'static [&'static str] {
        STRICT_LUA_PLUGIN.extensions()
    }
    fn import_syntax(&self) -> vm::FrontendImportSyntax {
        STRICT_LUA_PLUGIN.import_syntax()
    }
    fn parse_source(&self, source: &str) -> Result<vm::FrontendIr, vm::ParseError> {
        let mut ir = STRICT_LUA_PLUGIN.parse_source(source)?;
        let sample = sample_expr(&mut ir).unwrap();
        let Expr::BorrowMut(operand) = std::mem::replace(sample, Expr::Null) else {
            panic!("expected BorrowMut sample")
        };
        *sample = *operand;
        Ok(ir)
    }
}

fn roundtrip(p: &Program) -> Program {
    vm::vmbc::decode_program(&vm::vmbc::encode_program(p).unwrap()).unwrap()
}

#[test]
fn certificate_covers_both_frames_and_write_read_flow() {
    let p = roundtrip(&compile(&fixture("counter")));
    assert_eq!(p.code.as_slice(), CODE);
    assert_eq!(
        (
            p.function_regions[0].start_ip,
            p.function_regions[0].end_ip,
            p.function_regions[1].end_ip
        ),
        (0, 142, 169)
    );
    assert_eq!(&p.constants[..2], &[Value::Float(1.0), Value::Int(0)]);
    assert_eq!(p.constants[2..], vec![Value::Null; 9]);
    let proof = owner::certify(&p).expect("exact decoded program");
    assert_eq!(
        (
            proof.source,
            proof.callable,
            proof.a,
            proof.b,
            proof.capture,
            proof.sample
        ),
        (0, 1, 2, 3, 5, 6)
    );
    assert_eq!(
        (
            proof.issue,
            proof.held,
            proof.retired,
            proof.write,
            proof.read,
            proof.returns
        ),
        (45, 66, 113, 160, 168, [51, 72])
    );
    assert_eq!(
        p.callable_prototypes[0].capture_modes,
        [CaptureBindingMode::BorrowMut]
    );
    let callable = || Host::Callable {
        params: vec![],
        result: Box::new(Host::Float),
    };
    let expected = [
        (
            "write_mutable_number_upvalue",
            vec![("sample", Host::Float), ("replacement", Host::Float)],
            Host::Null,
        ),
        (
            "read_mutable_number_upvalue",
            vec![("capture", Host::Float)],
            Host::Float,
        ),
        (
            "issue_mutable_number_upvalue",
            vec![("callable", callable()), ("initial", Host::Float)],
            Host::Null,
        ),
        (
            "collect_mutable_number_upvalue_held",
            vec![("callable", callable())],
            Host::Float,
        ),
        (
            "collect_mutable_number_upvalue_retired",
            vec![],
            Host::Float,
        ),
    ];
    let schemas = p.host_import_schemas();
    assert_eq!(schemas.len(), expected.len());
    for (i, (name, params, result)) in expected.into_iter().enumerate() {
        let schema = schemas[i].as_ref().unwrap();
        assert_eq!(schema.name, format!("lua_internal::{name}"));
        assert_eq!(schema.return_type, result);
        assert_eq!(schema.params.len(), params.len());
        for (param, (name, ty)) in schema.params.iter().zip(params) {
            assert_eq!(
                (param.name.as_str(), &param.schema, param.passing),
                (name, &ty, vm::host_api::HostParamPassing::Value)
            );
        }
        assert_eq!(schema.fingerprint.as_u64(), 7728110387525105302);
    }
    for (catalog, expected) in [
        (
            host_owner::catalog().unwrap().fingerprint(),
            5570620328088824542,
        ),
        (
            host_owner::table_field_callable::catalog()
                .unwrap()
                .fingerprint(),
            18339148018919435846,
        ),
        (
            host_owner::nested_table_field_chain::catalog()
                .unwrap()
                .fingerprint(),
            15041199502491396364,
        ),
        (
            host_owner::nested_table_field_chain::detached_inner_capture::catalog()
                .unwrap()
                .fingerprint(),
            12244578721446073876,
        ),
    ] {
        assert_eq!(catalog.as_u64(), expected);
    }

    let source = fs::read_to_string(fixture("counter")).unwrap();
    let options = vm::CompileSourceFileOptions::default().with_source_plugin(&CopySample);
    let copy =
        vm::compile_source_with_flavor_and_options(&source, SourceFlavor::Lua, options).unwrap();
    let copy = roundtrip(&copy.program);
    assert_eq!(
        copy.callable_prototypes[0].capture_modes,
        [CaptureBindingMode::Copy]
    );
    // Core also clears the copied source in the root suffix. The child
    // is identical, so isolate the mode gate with a metadata-only control.
    assert_eq!(&copy.code[149..], &p.code[142..]);
    assert_eq!(&copy.code[..74], &p.code[..74]);
    assert_eq!(&copy.code[74..81], &[2, 3, 0, 0, 0, 16, 0]);
    assert!(owner::certify(&copy).is_none());
    let mut copy_mode_only = roundtrip(&p);
    copy_mode_only.callable_prototypes[0].capture_modes[0] = CaptureBindingMode::Copy;
    let copy_mode_only = roundtrip(&copy_mode_only);
    assert_eq!(copy_mode_only.code, p.code);
    assert!(owner::certify(&copy_mode_only).is_none());

    for (offset, value) in [
        (1, 1),
        (33, 0),
        (48, 0),
        (50, 1),
        (67, 2),
        (69, 0),
        (71, 1),
        (80, 4),
        (108, 4),
        (114, 3),
        (126, OpCode::Sub as u8),
        (143, 6),
        (151, 1),
        (155, OpCode::Sub as u8),
        (157, 1),
        (159, 1),
        (161, 5),
        (163, 6),
        (165, 0),
    ] {
        let mut mutated = roundtrip(&p);
        assert_ne!(mutated.code[offset], value);
        mutated.code[offset] = value;
        assert!(
            owner::certify(&roundtrip(&mutated)).is_none(),
            "operand at {offset}"
        );
    }
    let mut wrong_slot = roundtrip(&p);
    wrong_slot.callable_prototypes[0].capture_slots[0] = 6;
    assert!(owner::certify(&roundtrip(&wrong_slot)).is_none());
}

fn bound(disabled: bool) -> (Vm, owner::Proof) {
    let p = roundtrip(&compile(&fixture("counter")));
    let proof = owner::certify(&p).unwrap();
    let mut vm = Vm::new_with_jit_config(
        p,
        vm::JitConfig {
            enabled: false,
            ..Default::default()
        },
    );
    let mut registry = HostFunctionRegistry::empty();
    host_owner::register(&mut registry).unwrap();
    registry.bind_vm_cached(&mut vm).unwrap();
    vm.set_fuel_check_interval(1).unwrap();
    if disabled {
        host_owner::install(&mut vm, Collection::Disabled).unwrap();
    }
    (vm, proof)
}

fn at(vm: &mut Vm, ip: usize, depth: usize) {
    for _ in 0..2 * vm.program().code.len() {
        vm.set_fuel(1);
        assert_eq!(
            Collection::run_vm(vm, None).unwrap(),
            VmStatus::Yielded,
            "target {ip}/{depth}"
        );
        assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
        if (vm.ip(), vm.call_depth()) == (ip, depth) {
            return;
        }
    }
    panic!("did not reach {ip}/{depth}");
}

fn inspect<R>(vm: &mut Vm, f: impl FnOnce(&LuaHeap) -> R) -> R {
    f(vm.host_context().scope_state::<LuaHeap>().unwrap())
}
fn edit_heap<R>(vm: &mut Vm, f: impl FnOnce(&mut LuaHeap) -> Result<R, HeapError>) -> R {
    heap::with_heap(&mut vm.host_context(), f).unwrap()
}
const CALL_WIDTH: usize = 1 + OpCode::Call.operand_len();

fn host_args<'a>(vm: &'a Vm, name: &str) -> &'a [Value] {
    let ip = vm.ip();
    let [op, lo, hi, argc] = vm.program().code[ip..ip + CALL_WIDTH] else {
        panic!("expected owned Call at {ip}");
    };
    assert_eq!(op, OpCode::Call as u8);
    let index = usize::from(u16::from_le_bytes([lo, hi]));
    let schema = vm.program().host_import_schemas()[index].as_ref().unwrap();
    assert_eq!(
        (schema.name.as_str(), schema.arity()),
        (name, usize::from(argc))
    );
    &vm.stack()[vm.stack().len().checked_sub(schema.arity()).unwrap()..]
}

fn root_frame(vm: &Vm) {
    let frames = vm.execution_frames();
    let root = &frames[0];
    assert_eq!(root.continuation, VmFrameContinuation::Halt);
    assert_eq!(root.prototype_id, None);
    assert_eq!(
        (root.local_base, root.local_count, root.operand_stack_base),
        (0, 8, 0)
    );
    assert_eq!(frames.len(), 1 + vm.call_depth());
}

fn child_capture(vm: &Vm, return_ip: usize) -> usize {
    root_frame(vm);
    let frames = vm.execution_frames();
    let [root, child] = frames.as_slice() else {
        panic!("expected root and child")
    };
    let prototype = &vm.program().callable_prototypes[child.prototype_id.unwrap() as usize];
    assert_eq!(child.prototype_id, Some(0));
    assert_eq!(
        child.continuation,
        VmFrameContinuation::ResumeBytecode { return_ip }
    );
    assert_eq!(
        (
            child.local_base,
            child.local_count,
            child.operand_stack_base
        ),
        (root.local_count, prototype.frame_local_count, 0)
    );
    assert_eq!(vm.locals().len(), child.local_base + child.local_count);
    child.local_base + usize::from(prototype.capture_slots[0])
}

fn callable_is(value: &Value, issued: &Weak<vm::CallableValue>) {
    assert!(matches!(value, Value::Callable(f) if Weak::ptr_eq(issued, &Arc::downgrade(f))));
}

fn at_call(vm: &mut Vm, p: owner::Proof, i: usize, issued: &Weak<vm::CallableValue>) {
    let ip = p.returns[i] - 1 - OpCode::CallValue.operand_len();
    at(vm, ip, 0);
    call_at(vm, p, i, issued);
}

fn call_at(vm: &Vm, p: owner::Proof, i: usize, issued: &Weak<vm::CallableValue>) {
    let ip = p.returns[i] - 1 - OpCode::CallValue.operand_len();
    assert_eq!((vm.ip(), vm.call_depth()), (ip, 0));
    root_frame(vm);
    assert_eq!(
        vm.program().code[ip..p.returns[i]],
        [OpCode::CallValue as u8, 0]
    );
    let [callable] = vm.stack() else {
        panic!("CallValue(0) operands")
    };
    callable_is(callable, issued);
    callable_is(&vm.locals()[p.callable], issued);
    assert_eq!(vm.locals()[p.source], Value::Null);
}

// Compare the same handles at every boundary. Keep the captured capabilities as
// typed handles and a Weak: the observer must not root either the heap or Core.
fn cell(vm: &mut Vm, handles: (ClosureRef, UpvalueRef), value: f64) {
    inspect(vm, |h| {
        assert_eq!(h.upvalue_of(handles.0), Ok(handles.1));
        assert_eq!(
            h.read_cell(handles.0),
            Ok(Some(CellValue::Scalar(Value::Float(value))))
        );
        assert_eq!(
            (
                h.stats().live_nodes,
                h.stats().live_edges,
                h.stats().edge_slots
            ),
            (2, 2, 2)
        );
        assert_eq!(h.stats().live_roots, 0);
    });
}
fn error(vm: &mut Vm, text: &str) {
    vm.clear_fuel();
    let err = Collection::run_vm(vm, None).unwrap_err();
    assert!(err.to_string().contains(text), "{err}");
    assert_eq!(owner::observe(vm).0, owner::Phase::Retired);
}

// This read-only checkpoint also supplies the debugger with the heap and the
// exact original handles; private mark bits and edge records need no new API.
#[inline(never)]
fn phase_graph(
    h: &LuaHeap,
    phase: owner::Phase,
    handles: (ClosureRef, UpvalueRef),
) -> heap::HeapStats {
    let s = h.stats();
    let (f, c) = handles;
    println!(
        "phase={phase:?} graph={s:?} F={f:?} C={c:?} C.slot_generation={:?} parked={:?}",
        h.slot_generation(c.slot()),
        h.saved_mark_watch()
    );
    s
}

fn checkpoint(vm: &mut Vm, phase: owner::Phase, handles: (ClosureRef, UpvalueRef), disabled: bool) {
    use owner::Phase::*;
    assert_eq!(
        owner::observe(vm),
        (phase, (phase != Retired).then_some(handles))
    );
    let cycles = if disabled {
        0
    } else {
        match phase {
            Held | SecondWritten | SecondRead => 1,
            Completed | Retired => 2,
            _ => 0,
        }
    };
    let live = cycles != 2;
    inspect(vm, |h| {
        let s = phase_graph(h, phase, handles);
        assert_eq!(
            (s.live_nodes, s.live_edges, s.edge_slots),
            if live { (2, 2, 2) } else { (0, 0, 0) }
        );
        assert_eq!(
            (s.collections, s.last_marked, s.peak_roots),
            (
                cycles,
                if cycles == 1 { 2 } else { 0 },
                u32::from(cycles > 0)
            )
        );
        assert_eq!(
            (
                s.root_slots,
                s.live_roots,
                h.current_frame(),
                h.saved_mark_watch()
            ),
            (0, 0, None, None)
        );
        let (f, c) = handles;
        assert_eq!((h.closure_alive(f), h.upvalue_alive(c)), (live, live));
        for (slot, generation) in [(f.slot(), f.generation()), (c.slot(), c.generation())] {
            if live {
                assert_eq!(h.slot_generation(slot), Some(generation));
            } else {
                assert!(h.slot_generation(slot).unwrap() > generation);
            }
        }
    });
}

fn positive_lane(disabled: bool) {
    use owner::Phase::*;
    let (mut vm, p) = bound(disabled);
    at(&mut vm, p.issue - CALL_WIDTH, 0);
    root_frame(&vm);
    assert_eq!(owner::observe(&mut vm), (Unissued, None));
    assert_eq!(vm.locals()[p.source], Value::Null);
    let [Value::Callable(f), Value::Float(1.0)] = host_args(&vm, owner::ISSUE) else {
        panic!("issue operands")
    };
    let issued = Arc::downgrade(f);
    callable_is(&vm.locals()[p.callable], &issued);
    at(&mut vm, p.issue, 0);
    let handles = owner::observe(&mut vm).1.unwrap();
    checkpoint(&mut vm, Issued, handles, disabled);
    cell(&mut vm, handles, 1.0);

    for (i, before, written, read, value) in [
        (0, Issued, FirstWritten, FirstRead, 1.0),
        (1, Held, SecondWritten, SecondRead, 2.0),
    ] {
        at_call(&mut vm, p, i, &issued);
        let entry = vm.program().function_regions[1].start_ip as usize;
        at(&mut vm, entry, 1);
        assert!(vm.stack().is_empty());
        let capture = child_capture(&vm, p.returns[i]);
        assert_eq!(vm.locals()[capture], Value::Float(value));
        at(&mut vm, p.write - CALL_WIDTH, 1);
        assert_eq!(owner::observe(&mut vm), (before, Some(handles)));
        assert_eq!(child_capture(&vm, p.returns[i]), capture);
        assert_eq!(
            host_args(&vm, owner::WRITE),
            [Value::Float(value), Value::Float(value + 1.0)]
        );
        let before_graph = inspect(&mut vm, |h| phase_graph(h, before, handles));
        cell(&mut vm, handles, value);
        at(&mut vm, p.write, 1);
        checkpoint(&mut vm, written, handles, disabled);
        assert_eq!(inspect(&mut vm, LuaHeap::stats), before_graph);
        cell(&mut vm, handles, value + 1.0);
        assert_eq!(vm.locals()[capture], Value::Float(value + 1.0));
        at(&mut vm, p.read - CALL_WIDTH, 1);
        assert_eq!(owner::observe(&mut vm), (written, Some(handles)));
        assert_eq!(child_capture(&vm, p.returns[i]), capture);
        assert_eq!(host_args(&vm, owner::READ), [Value::Float(value + 1.0)]);
        at(&mut vm, p.read, 1);
        checkpoint(&mut vm, read, handles, disabled);
        assert_eq!(vm.stack(), [Value::Float(value + 1.0)]);
        at(&mut vm, p.returns[i], 0);
        root_frame(&vm);
        assert_eq!(vm.stack(), [Value::Float(value + 1.0)]);
        let (collect, after) = if i == 0 {
            (p.held, Held)
        } else {
            (p.retired, Completed)
        };
        at(&mut vm, collect - CALL_WIDTH, 0);
        assert_eq!(owner::observe(&mut vm), (read, Some(handles)));
        assert_eq!(vm.locals()[p.source], Value::Null);
        assert_eq!(vm.locals()[p.a], Value::Float(2.0));
        if i == 0 {
            let [arg] = host_args(&vm, owner::HELD) else {
                panic!("G1 operands")
            };
            callable_is(arg, &issued);
            callable_is(&vm.locals()[p.callable], &issued);
            assert_eq!(vm.locals()[p.b], Value::Null);
        } else {
            assert!(host_args(&vm, owner::RETIRED).is_empty());
            assert_eq!(
                (vm.locals()[p.callable].clone(), vm.locals()[p.b].clone()),
                (Value::Null, Value::Float(3.0))
            );
        }
        at(&mut vm, collect, 0);
        checkpoint(&mut vm, after, handles, disabled);
        assert_eq!(vm.stack(), [Value::Float(0.0)]);
        if i == 0 {
            cell(&mut vm, handles, 2.0);
        }
    }
    assert_eq!(issued.strong_count() > 0, disabled);
    vm.clear_fuel();
    assert_eq!(Collection::run_vm(&mut vm, None).unwrap(), VmStatus::Halted);
    assert_eq!(vm.stack(), [Value::Float(5.0)]);
    checkpoint(&mut vm, Retired, handles, disabled);
    if disabled {
        cell(&mut vm, handles, 3.0);
        vm.reset_for_reuse().unwrap();
        assert!(vm.host_context().scope_state::<LuaHeap>().is_none());
        assert!(issued.upgrade().is_none());
        assert_eq!(Collection::run_vm(&mut vm, None).unwrap(), VmStatus::Halted);
        assert_eq!(vm.stack(), [Value::Float(5.0)]);
        inspect(&mut vm, |h| {
            let s = h.stats();
            assert_eq!(
                (s.collections, s.peak_roots, s.live_nodes, s.live_edges),
                (2, 1, 0, 0)
            );
            assert_eq!(h.read_cell(handles.0), Err(HeapError::WrongDomain));
        });
        println!(
            "Disabled: Halt 5 with zero collections; reset and default Enabled: Halt 5 with two collections"
        );
    } else {
        let reused = edit_heap(&mut vm, |h| Ok([h.alloc()?, h.alloc()?]));
        for (slot, generation) in [
            (handles.0.slot(), handles.0.generation()),
            (handles.1.slot(), handles.1.generation()),
        ] {
            let successor = reused.iter().find(|table| table.slot() == slot).unwrap();
            assert!(successor.generation() > generation);
        }
        inspect(&mut vm, |h| {
            assert!(!h.closure_alive(handles.0) && !h.upvalue_alive(handles.1))
        });
        println!("G2: both slots reused at newer generations; original F/C still stale");
    }
}

#[test]
fn two_real_calls_update_and_read_one_numeric_cell() {
    positive_lane(false);
    positive_lane(true);

    // Revert BOTH physical copies after Write2, before the actual capture load.
    // Reverting only the mirror is the separate rejection control below.
    let (mut vm, p) = bound(false);
    at(&mut vm, p.returns[1] - 2, 0);
    at(&mut vm, p.write, 1);
    let handles = owner::observe(&mut vm).1.unwrap();
    assert_eq!(owner::observe(&mut vm).0, owner::Phase::SecondWritten);
    let capture = child_capture(&vm, p.returns[1]);
    cell(&mut vm, handles, 3.0);
    assert_eq!(vm.locals()[capture], Value::Float(3.0));
    vm.set_local(p.capture, Value::Float(2.0)).unwrap();
    edit_heap(&mut vm, |h| {
        h.write_scalar_upvalue(handles.1, Value::Float(2.0))
    });
    cell(&mut vm, handles, 2.0);
    at(&mut vm, p.read - CALL_WIDTH, 1);
    assert_eq!(host_args(&vm, owner::READ), [Value::Float(2.0)]);
    at(&mut vm, p.read, 1);
    assert_eq!(
        owner::observe(&mut vm),
        (owner::Phase::SecondRead, Some(handles))
    );
    at(&mut vm, p.returns[1], 0);
    assert_eq!(vm.stack(), [Value::Float(2.0)]);
    println!(
        "Write2 then restore the same Core/Lua cell to 2.0: real Read2 and child return both produce 2.0"
    );
    for (replacement, expected) in [
        (Value::Float(73.0), "mirror value mismatch".to_owned()),
        (Value::Bool(true), HeapError::WrongKind.to_string()),
        (Value::Null, HeapError::StaleHandle.to_string()),
    ] {
        let (mut vm, p) = bound(false);
        at(&mut vm, p.returns[1] - 2, 0);
        at(&mut vm, p.read - 4, 1);
        let (_, handles) = owner::observe(&mut vm);
        let (_, cell) = handles.unwrap();
        edit_heap(&mut vm, |h| {
            if replacement == Value::Null {
                h.clear_upvalue(cell)
            } else {
                h.write_scalar_upvalue(cell, replacement)
            }
        });
        assert_eq!(vm.stack(), [Value::Float(3.0)]);
        error(&mut vm, &expected);
    }
}

#[test]
fn omission_reclaims_the_original_cell_and_empty_roots_reclaim_both() {
    let (mut vm, p) = bound(false);
    at(&mut vm, p.held - 4, 0);
    let (_, handles) = owner::observe(&mut vm);
    let (f, c) = handles.unwrap();
    edit_heap(&mut vm, |h| h.unlink_closed_capture_edge(f));
    assert!(inspect(&mut vm, |h| h.upvalue_alive(c)));
    adapter_error(&mut vm, p.held, &HeapError::StaleHandle.to_string());
    assert_eq!(
        owner::observe(&mut vm),
        (owner::Phase::FirstRead, Some((f, c)))
    );
    inspect(&mut vm, |h| {
        assert!(h.closure_alive(f) && !h.upvalue_alive(c));
        let s = h.stats();
        assert_eq!(
            (s.collections, s.last_marked, s.live_nodes, s.live_edges),
            (1, 1, 1, 0)
        );
        assert_eq!((s.root_slots, s.peak_roots), (0, 1));
    });
    println!("omitted F→C: G1 swept original C, kept F, then returned StaleHandle");

    let (mut vm, p) = bound(false);
    at(&mut vm, p.held - CALL_WIDTH, 0);
    let handles = owner::observe(&mut vm).1.unwrap();
    let (f, c) = handles;
    edit_heap(&mut vm, |h| h.unlink_closed_capture_edge(f));
    assert_eq!(
        inspect(&mut vm, |h| h.upvalue_of(f)),
        Err(HeapError::StaleHandle)
    );
    edit_heap(&mut vm, |h| h.set_upvalue_edge(f, c));
    at(&mut vm, p.held, 0);
    checkpoint(&mut vm, owner::Phase::Held, handles, false);
    cell(&mut vm, handles, 2.0);
    println!("restored F→C before G1: original F and original C live after collection");

    let (mut vm, p) = bound(false);
    at(&mut vm, p.returns[1] - 2, 0);
    let (_, handles) = owner::observe(&mut vm);
    let (f, c) = handles.unwrap();
    let [Value::Callable(on_stack)] = vm.stack() else {
        panic!("original call operand")
    };
    let issued = Arc::downgrade(on_stack);
    call_at(&vm, p, 1, &issued);
    let frames = vm.execution_frames();
    heap::scheduler_collect_with_roots(&mut vm.host_context(), &[]).unwrap();
    call_at(&vm, p, 1, &issued);
    assert_eq!(vm.execution_frames(), frames);
    inspect(&mut vm, |h| {
        assert!(!h.closure_alive(f) && !h.upvalue_alive(c));
        let s = h.stats();
        assert_eq!(
            (s.collections, s.last_marked, s.live_nodes, s.live_edges),
            (2, 0, 0, 0)
        );
    });
    error(&mut vm, &HeapError::StaleHandle.to_string());
    assert_eq!(vm.ip(), p.write);
}

fn adapter_error(vm: &mut Vm, ip: usize, text: &str) {
    vm.clear_fuel();
    let err = vm.run().unwrap_err();
    assert!(err.to_string().contains(text), "{err}");
    assert_eq!(vm.ip(), ip);
}

#[derive(Debug, PartialEq)]
struct RefusalSnapshot {
    graph: heap::HeapStats,
    generations: Vec<Option<u32>>,
    free_slots: usize,
    work: String,
    ticket: (owner::Phase, Option<(ClosureRef, UpvalueRef)>),
    mirror: Option<Result<Option<CellValue>, HeapError>>,
    slots: Vec<Value>,
}

fn refusal_snapshot(vm: &mut Vm) -> RefusalSnapshot {
    let ticket = owner::observe(vm);
    let mut host = vm.host_context();
    let tail = heap::saved_tail_state(&mut host).unwrap();
    let h = host.scope_state::<LuaHeap>().unwrap();
    let graph = h.stats();
    RefusalSnapshot {
        graph,
        generations: (0..graph.node_slots)
            .map(|slot| h.slot_generation(slot))
            .collect(),
        free_slots: h.free_slot_count(),
        work: format!(
            "{:?}",
            (
                h.limits_for_test(),
                h.scan_meter(),
                h.scheduler_state(),
                h.current_frame(),
                h.saved_mark_watch(),
                tail,
                h.has_mark_cleanup(),
                h.pending_finalizer_records()
            )
        ),
        ticket,
        mirror: ticket.1.map(|(f, _)| h.read_cell(f)),
        slots: vm.locals().to_vec(),
    }
}

#[derive(Clone, Copy, Debug)]
enum Busy {
    Frame,
    ParkedMark,
    Cleanup,
    Release,
    Pending,
}

fn park_at_cell(vm: &mut Vm, c: UpvalueRef) {
    let mut host = vm.host_context();
    heap::open_fixed_step(&mut host).unwrap();
    let mut seen = false;
    for _ in 0..1024 {
        let h = host.scope_state::<LuaHeap>().unwrap();
        if h.saved_mark_gray_snapshot()
            .unwrap()
            .contains(&(c.slot(), c.generation()))
        {
            seen = true;
            break;
        }
        assert!(matches!(
            heap::step_fixed_frames(&mut host, 1).unwrap(),
            heap::StepOutcome::Paused { tail: false }
        ));
    }
    assert!(
        seen,
        "original C must be discovered and marked in the parked round"
    );
}

fn make_busy(vm: &mut Vm, busy: Busy, handles: Option<(ClosureRef, UpvalueRef)>) -> HeapError {
    let (frame, keep) = edit_heap(vm, |h| {
        let keep = h.alloc()?;
        let frame = h.enter_roots(1 + u32::from(handles.is_some()))?;
        h.write_root(frame, 0, keep)?;
        if let Some((f, _)) = handles {
            h.write_closure_root(frame, 1, f)?;
        }
        if matches!(busy, Busy::Release) {
            h.alloc()?;
        }
        Ok((frame, keep))
    });
    let mut host = vm.host_context();
    match busy {
        Busy::Frame => {
            let h = host.scope_state::<LuaHeap>().unwrap();
            assert_eq!(h.current_frame(), Some(frame));
            assert!(h.saved_mark_watch().is_none() && !h.has_sweep_tail());
            HeapError::StaleFrame
        }
        Busy::ParkedMark => {
            if let Some((_, c)) = handles {
                park_at_cell(vm, c);
            } else {
                heap::open_fixed_step(&mut host).unwrap();
            }
            assert!(heap::saved_mark_watch(&vm.host_context()).is_some());
            HeapError::MarkDenied
        }
        Busy::Cleanup => {
            heap::with_heap(&mut host, |h| h.cancel_root_mark_for_test(frame, keep)).unwrap();
            let h = host.scope_state::<LuaHeap>().unwrap();
            assert!(h.has_mark_cleanup() && h.saved_mark_watch().is_none());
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
        Busy::Pending => {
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
            assert!(h.saved_mark_watch().is_none() && !h.has_sweep_tail() && !h.has_mark_cleanup());
            let pending = h.pending_finalizer_records();
            assert_eq!(pending.len(), 1);
            assert_eq!((pending[0].1, pending[0].2), (u.slot(), u.generation()));
            HeapError::SweepDenied
        }
    }
}

#[test]
fn preflight_refuses_without_touching_nodes_edges_or_capture() {
    for (nodes, edges, generation, failure) in [
        (1, 2, 8, Some(HeapError::NodeCapacity)),
        (2, 1, 8, Some(HeapError::EdgeCapacity)),
        (2, 2, 0, Some(HeapError::GenerationExhausted)),
        (2, 2, 8, None),
    ] {
        let (mut vm, p) = bound(false);
        host_owner::install(&mut vm, Collection::Enabled).unwrap();
        at(&mut vm, p.issue - 4, 0);
        edit_heap(&mut vm, |h| {
            h.constrain_capture_limits(heap::HeapLimits {
                nodes,
                edges,
                max_generation: generation,
                ..h.limits_for_test()
            });
            Ok(())
        });
        if let Some(ref failure) = failure {
            let before = refusal_snapshot(&mut vm);
            adapter_error(&mut vm, p.issue, &failure.to_string());
            assert_eq!(before.ticket, (owner::Phase::Unissued, None));
            assert_eq!((before.graph.node_slots, before.graph.edge_slots), (0, 0));
            assert_eq!(refusal_snapshot(&mut vm), before);
        } else {
            at(&mut vm, p.held - CALL_WIDTH, 0);
            let handles = owner::observe(&mut vm).1.unwrap();
            cell(&mut vm, handles, 2.0);
            at(&mut vm, p.retired - CALL_WIDTH, 0);
            cell(&mut vm, handles, 3.0);
        }
        println!(
            "Issue limits nodes={nodes} edges={edges} max_generation={generation}: {failure:?}"
        );
    }
    issue_reuses_free_slots();
    issue_preserves_foreign_gap();
    busy_refusals();

    let (mut vm, p) = bound(false);
    at(&mut vm, p.write - CALL_WIDTH, 1);
    let handles = owner::observe(&mut vm).1.unwrap();
    let capture = child_capture(&vm, p.returns[0]);
    edit_heap(&mut vm, |h| h.clear_upvalue(handles.1));
    let before = refusal_snapshot(&mut vm);
    assert_eq!(before.slots[capture], Value::Float(1.0));
    assert_eq!(before.mirror, Some(Ok(None)));
    adapter_error(&mut vm, p.write, &HeapError::StaleHandle.to_string());
    assert_eq!(refusal_snapshot(&mut vm), before);
}

fn issue_vm() -> (Vm, owner::Proof) {
    let (mut vm, p) = bound(false);
    host_owner::install(&mut vm, Collection::Enabled).unwrap();
    at(&mut vm, p.issue - CALL_WIDTH, 0);
    (vm, p)
}

fn issue_reuses_free_slots() {
    for (free, cap, max_generation, failure) in [
        (1, 1, 8, Some(HeapError::NodeCapacity)),
        (1, 2, 0, Some(HeapError::GenerationExhausted)),
        (1, 2, 2, None),
        (2, 2, 2, None),
    ] {
        let (mut vm, p) = issue_vm();
        let original = edit_heap(&mut vm, |h| {
            (0..free).map(|_| h.alloc()).collect::<Result<Vec<_>, _>>()
        });
        heap::scheduler_collect_with_roots(&mut vm.host_context(), &[]).unwrap();
        assert_eq!(inspect(&mut vm, LuaHeap::free_slot_count), free);
        edit_heap(&mut vm, |h| {
            h.constrain_capture_limits(heap::HeapLimits {
                nodes: cap,
                max_generation,
                ..h.limits_for_test()
            });
            Ok(())
        });
        let before = refusal_snapshot(&mut vm);
        if let Some(ref failure) = failure {
            adapter_error(&mut vm, p.issue, &failure.to_string());
            assert_eq!(refusal_snapshot(&mut vm), before);
        } else {
            at(&mut vm, p.issue, 0);
            let handles = owner::observe(&mut vm).1.unwrap();
            cell(&mut vm, handles, 1.0);
            let issued = [
                (handles.0.slot(), handles.0.generation()),
                (handles.1.slot(), handles.1.generation()),
            ];
            for table in original {
                assert!(issued.contains(&(table.slot(), table.generation() + 1)));
            }
            assert_eq!(inspect(&mut vm, LuaHeap::free_slot_count), 0);
        }
        println!(
            "Issue recycled={free} node_cap={cap} max_generation={max_generation}: {failure:?}"
        );
    }
}

fn issue_preserves_foreign_gap() {
    for room in [1, 2] {
        let (mut vm, p) = issue_vm();
        let (weak, dead) = edit_heap(&mut vm, |h| {
            let weak = h.alloc()?;
            let mt = h.alloc()?;
            let dead = h.alloc()?;
            h.set_metatable(weak, Some(mt))?;
            h.set_mode_scalar(mt, Value::string("v"))?;
            h.set_number_edge(weak, 1.0, dead)?;
            Ok((weak, dead))
        });
        heap::scheduler_collect_with_roots(&mut vm.host_context(), &[weak]).unwrap();
        let gap = inspect(&mut vm, |h| {
            assert!(!h.alive(dead));
            assert!(h.alive(weak));
            assert_eq!(h.stats().edge_slots - h.stats().live_edges, 1);
            h.number_cursor_gap(weak, 1.0).unwrap()
        });
        assert_eq!(gap.1, weak.generation());
        edit_heap(&mut vm, |h| {
            h.constrain_capture_limits(heap::HeapLimits {
                edges: h.stats().edge_slots + room,
                ..h.limits_for_test()
            });
            Ok(())
        });
        let before = refusal_snapshot(&mut vm);
        if room == 1 {
            adapter_error(&mut vm, p.issue, &HeapError::EdgeCapacity.to_string());
            assert_eq!(refusal_snapshot(&mut vm), before);
        } else {
            at(&mut vm, p.issue, 0);
            let (f, c) = owner::observe(&mut vm).1.unwrap();
            inspect(&mut vm, |h| {
                assert_eq!(h.upvalue_of(f), Ok(c));
                assert_eq!(
                    h.read_cell(f),
                    Ok(Some(CellValue::Scalar(Value::Float(1.0))))
                );
                let after = h.stats();
                assert_eq!(
                    (after.edge_slots, after.live_edges),
                    (before.graph.edge_slots + 2, before.graph.live_edges + 2)
                );
            });
        }
        assert_eq!(
            inspect(&mut vm, |h| h.number_cursor_gap(weak, 1.0)),
            Some(gap)
        );
        println!(
            "Issue occupied_edges+{room}: unchanged gap owner={weak:?}, index={}, generation={}",
            gap.0, gap.1
        );
    }
}

fn busy_refusals() {
    use owner::Phase::*;
    for (site, phase) in [
        (owner::ISSUE, Unissued),
        (owner::WRITE, Held),
        (owner::HELD, FirstRead),
        (owner::RETIRED, SecondRead),
    ] {
        for busy in [
            Busy::Frame,
            Busy::ParkedMark,
            Busy::Cleanup,
            Busy::Release,
            Busy::Pending,
        ] {
            let (mut vm, p) = issue_vm();
            let (ip, depth) = match phase {
                Unissued => (p.issue, 0),
                Held => {
                    at(&mut vm, p.returns[1] - 2, 0);
                    (p.write, 1)
                }
                FirstRead => (p.held, 0),
                SecondRead => (p.retired, 0),
                _ => unreachable!(),
            };
            if phase != Unissued {
                at(&mut vm, ip - CALL_WIDTH, depth);
            }
            let _ = host_args(&vm, site);
            let (actual, handles) = owner::observe(&mut vm);
            assert_eq!(actual, phase);
            let expected = make_busy(&mut vm, busy, handles);
            let before = refusal_snapshot(&mut vm);
            if phase == Held {
                let capture = child_capture(&vm, p.returns[1]);
                assert_eq!(before.slots[capture], Value::Float(2.0));
                assert_eq!(
                    before.mirror,
                    Some(Ok(Some(CellValue::Scalar(Value::Float(2.0)))))
                );
                if matches!(busy, Busy::ParkedMark) {
                    inspect(&mut vm, |h| phase_graph(h, phase, handles.unwrap()));
                }
            }
            adapter_error(&mut vm, ip, &expected.to_string());
            assert_eq!(refusal_snapshot(&mut vm), before, "{site}, {busy:?}");
            println!(
                "{site} return_ip={ip} {busy:?} -> {expected:?}; unchanged heap, owner and locals"
            );
        }
    }
    let (mut vm, p) = bound(false);
    at(&mut vm, p.held - CALL_WIDTH, 0);
    edit_heap(&mut vm, |h| {
        h.constrain_capture_limits(heap::HeapLimits {
            roots: 0,
            ..h.limits_for_test()
        });
        Ok(())
    });
    let before = refusal_snapshot(&mut vm);
    adapter_error(&mut vm, p.held, &HeapError::RootCapacity.to_string());
    assert_eq!(refusal_snapshot(&mut vm), before);
    assert_eq!(before.graph.collections, 0);
}

#[test]
fn write_refuses_wrong_phase_without_mutating_capture() {
    let second_write = || {
        let (mut vm, p) = bound(false);
        at(&mut vm, p.returns[1] - 2, 0);
        at(&mut vm, p.write - 4, 1);
        let capture = child_capture(&vm, p.returns[1]);
        assert_eq!(
            host_args(&vm, owner::WRITE),
            [Value::Float(2.0), Value::Float(3.0)]
        );
        assert_eq!(vm.locals()[capture], Value::Float(2.0));
        assert_eq!(
            vm.locals()[capture - usize::from(p.capture) + p.sample],
            Value::Float(2.0)
        );
        assert_eq!(owner::observe(&mut vm).0, owner::Phase::Held);
        let handles = owner::observe(&mut vm).1.unwrap();
        cell(&mut vm, handles, 2.0);
        inspect(&mut vm, |h| {
            assert!(h.saved_mark_watch().is_none() && h.current_frame().is_none())
        });
        owner::wrong_phase_for_test(&mut vm);
        (vm, p, handles)
    };
    let expected = "WrongPhase Write2: expected Held, actual SecondWritten";
    let (mut vm, p, handles) = second_write();
    let before = refusal_snapshot(&mut vm);
    adapter_error(&mut vm, p.write, expected);
    assert_eq!(before.ticket, (owner::Phase::SecondWritten, Some(handles)));
    assert_eq!(refusal_snapshot(&mut vm), before);
    let (mut vm, _, _) = second_write();
    error(&mut vm, expected);
    assert_eq!(owner::observe(&mut vm), (owner::Phase::Retired, None));
    println!(
        "Write2 WrongPhase: unchanged capture and heap at adapter refusal; Compat returned the error and retired the ticket"
    );
}
