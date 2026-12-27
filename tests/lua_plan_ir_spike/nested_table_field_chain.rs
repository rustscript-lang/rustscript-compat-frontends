//! Source, VMBC and interpreter controls for the sealed two-level table chain.
use crate::heap::{self, GuestClass, HeapError, LuaHeap, LuaTableResource, TableRef};
use crate::host_owner::{self, Collection, nested_table_field_chain as owner};

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Weak},
};
use vm::host_api::HostParamPassing;
use vm::vm::VmFrameContinuation;
use vm::{HostTypeSchema as Host, OpCode, Program, Value};
use vm::{ResourceHandle, Vm, VmError, VmStatus, VmYieldReason};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "tests/fixtures/luajit/strict-nested-table-field-chain/{name}.lua"
    ))
}

fn compile(path: &Path) -> Program {
    vm::compile_source_file_with_options(path, super::sealed_plan_compile_options())
        .unwrap_or_else(|err| panic!("{}: {err}", path.display()))
        .program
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

fn before_install(program: &Program, ip: usize) -> (Vm, Issued, Issued) {
    let mut vm = bound(program.clone());
    at(&mut vm, ip, 0);
    let outer = vm.stack()[0].clone();
    let inner = vm.stack()[2].clone();
    let outer = Issued::read(&mut vm, &outer);
    let inner = Issued::read(&mut vm, &inner);
    (vm, outer, inner)
}

#[path = "detached_inner_capture.rs"]
mod detached_inner_capture;
