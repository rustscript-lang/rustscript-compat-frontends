//! Acceptance tests for the refill witness: a weak-value slot cleared by a real
//! collection is re-used by the same numeric key `1`, then read back.
//!
//! Four independent exacts, each with its own observation point:
//!
//! 1. `source_cli_admits_only_the_refill_witness` — source/lexical admission,
//!    budget, plan/validate ledgers, catalogs, IR, decoded bytecode, CLI emit/run
//!    and the draft forgery seams.
//! 2. `real_collection_then_refill_revives_key_one` — the production owner
//!    timeline from `Setup` to `Halt`, the staged strong-table control, and the
//!    disabled-collection lane.
//! 3. `refill_reuses_the_cursor_gap_record` — the gap record index before and
//!    after the commit, plus the sentinel-gap variant that fails whenever the
//!    write misses `find_key`.
//! 4. `refill_read_uses_the_staged_owner_and_numeric_slot` — the two read
//!    arguments and the `2.0`/`1.0` terminal branches.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use crate::heap::{
    self, GuestClass, HeapError, HeapLimits, HeapStats, LuaHeap, LuaTableResource, ScanMeter,
    TableRef,
};
use crate::host_owner::{self, Collection};
use pd_vm_compat_frontends::STRICT_LUA_PLUGIN;
use vm::{
    Expr, HostFunctionRegistry, HostTypeSchema as Host, OpCode, Program, ResourceHandle,
    SourcePlugin, Stmt, Value, Vm, VmStatus, VmYieldReason,
};

use super::*;
use plan::{CompilerOp, ExprPlan, HostOrigin, PlanStmt, TargetPlan};

const REFILL_BYTES: usize = 397;
const REFILL_PATH: &str = "tests/fixtures/luajit/strict-weak-value-refill";
const PENDING_READ_HOST: &str = plan::pending_table_argument::PENDING_READ_HOST;
const SET_EDGE_HOST: &str = "lua_internal::set_edge";

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(REFILL_PATH)
        .join(format!("{name}.lua"))
}

struct FixtureDir(PathBuf);

impl Drop for FixtureDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn compile(path: &Path) -> Program {
    vm::compile_source_file_with_options(path, strict_lua_compile_options().unwrap())
        .unwrap()
        .program
}

fn roundtrip(program: &Program) -> Program {
    vm::vmbc::decode_program(&vm::vmbc::encode_program(program).unwrap()).unwrap()
}

fn same_carrier(a: &Value, b: &Value) {
    assert!(
        matches!((a, b), (Value::Array(a), Value::Array(b)) if Arc::ptr_eq(a, b)),
        "carrier identity mismatch: {a:?} vs {b:?}"
    );
}

fn inspect<R>(vm: &mut Vm, f: impl FnOnce(&LuaHeap) -> R) -> R {
    f(vm.host_context().scope_state::<LuaHeap>().unwrap())
}

fn edit_heap<R>(vm: &mut Vm, f: impl FnOnce(&mut LuaHeap) -> Result<R, HeapError>) -> R {
    heap::with_heap(&mut vm.host_context(), f).unwrap()
}

#[derive(Clone)]
struct Issued {
    value: Value,
    table: TableRef,
    token: ResourceHandle,
}

impl Issued {
    fn read(vm: &mut Vm, value: Value) -> Self {
        let (table, token) = inspect(vm, |heap| {
            let GuestClass::Table(table) = heap.guest_class(&value) else {
                panic!("expected issued table, got {value:?}");
            };
            let token = ResourceHandle::from_raw(heap.published_token(table).unwrap()).unwrap();
            (table, token)
        });
        let issued = Self {
            value,
            table,
            token,
        };
        issued.assert_live(vm);
        issued
    }

    fn assert_live(&self, vm: &mut Vm) {
        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().unwrap();
        assert!(matches!(heap.guest_class(&self.value), GuestClass::Table(t) if t == self.table));
        assert_eq!(
            heap.slot_generation(self.table.slot()),
            Some(self.table.generation())
        );
        assert_eq!(heap.published_token(self.table), Ok(self.token.raw()));
        assert_eq!(
            host.borrow_resource_with_key::<LuaTableResource>(self.token, &LuaTableResource::key())
                .unwrap()
                .get()
                .table(),
            self.table
        );
    }

    fn assert_closed(&self, vm: &mut Vm) {
        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().unwrap();
        assert_eq!(
            heap.published_token(self.table),
            Err(HeapError::StaleHandle)
        );
        assert_ne!(
            heap.slot_generation(self.table.slot()),
            Some(self.table.generation())
        );
        let Err(error) =
            host.borrow_resource_with_key::<LuaTableResource>(self.token, &LuaTableResource::key())
        else {
            panic!("original token remained borrowable");
        };
        assert!(
            matches!(
                error.kind(),
                vm::HostContextErrorKind::Resource(e)
                    if e.code() == vm::resource::ResourceErrorCode::ResourceAlreadyClosed
            ),
            "unexpected borrow error: {error}"
        );
    }
}

fn bind_vm(program: Program, collection: Collection, limits: HeapLimits) -> Vm {
    let mut vm = Vm::new_with_jit_config(
        program,
        vm::JitConfig {
            enabled: false,
            ..Default::default()
        },
    );
    let mut registry = HostFunctionRegistry::empty();
    host_owner::register(&mut registry).unwrap();
    registry.bind_vm_cached(&mut vm).unwrap();
    host_owner::install(&mut vm, collection).unwrap();
    vm.set_fuel_check_interval(1).unwrap();
    edit_heap(&mut vm, |h| {
        h.constrain_capture_limits(limits);
        Ok(())
    });
    vm
}

fn production_vm(program: Program, collection: Collection) -> Vm {
    bind_vm(program, collection, HeapLimits::production())
}

/// Hard cap for every single-step execution loop. A program that does not reach
/// the requested observation point (or `Halted`) inside this many instructions
/// is a broken fixture, not a slow one, so the harness panics instead of
/// spinning or running to completion in one unbounded `run()` call.
const STEP_LIMIT: usize = 4096;

/// Execute exactly one instruction. Only a fuel yield or a clean Halt is
/// accepted; every other status and every host fault is a harness error.
fn step_checked(vm: &mut Vm, label: &str) -> VmStatus {
    vm.set_fuel(1);
    let status = vm
        .run()
        .unwrap_or_else(|error| panic!("{label}: unexpected fault: {error}"));
    match status {
        VmStatus::Yielded => {
            assert_eq!(
                vm.last_yield_reason(),
                Some(VmYieldReason::Fuel),
                "{label}: only Fuel yields are accepted"
            );
        }
        VmStatus::Halted => {}
        other => panic!("{label}: unexpected status {other:?}"),
    }
    status
}

fn run_until_ip(vm: &mut Vm, target_ip: usize, label: &str) {
    for _ in 0..STEP_LIMIT {
        if vm.call_depth() == 0 && vm.ip() == target_ip {
            return;
        }
        match step_checked(vm, label) {
            VmStatus::Yielded => {}
            VmStatus::Halted => panic!(
                "{label}: halted at ip {} before reaching ip {target_ip}",
                vm.ip()
            ),
            other => panic!("{label}: unexpected status {other:?}"),
        }
    }
    panic!("{label}: step limit {STEP_LIMIT} exhausted before ip {target_ip}");
}

fn run_to_halt(vm: &mut Vm, label: &str) {
    for _ in 0..STEP_LIMIT {
        if step_checked(vm, label) == VmStatus::Halted {
            return;
        }
    }
    panic!("{label}: step limit {STEP_LIMIT} exhausted before Halt");
}

/// Run to Halt while asserting that the VM never reaches `forbidden_ip`.
/// Checking the IP before every single step is a dynamic probe for a call site
/// that must be short-circuited away.
fn run_to_halt_without_ip(vm: &mut Vm, forbidden_ip: usize, label: &str) {
    for _ in 0..STEP_LIMIT {
        assert_ne!(
            vm.ip(),
            forbidden_ip,
            "{label}: short-circuit skipped ip {forbidden_ip}"
        );
        if step_checked(vm, label) == VmStatus::Halted {
            return;
        }
    }
    panic!("{label}: step limit {STEP_LIMIT} exhausted before Halt");
}

/// Step until the VM raises its expected host fault; `Halted` or the step cap
/// before that is a harness error.
fn run_to_fault(vm: &mut Vm, label: &str) -> String {
    for _ in 0..STEP_LIMIT {
        vm.set_fuel(1);
        match vm.run() {
            Ok(VmStatus::Yielded) => assert_eq!(
                vm.last_yield_reason(),
                Some(VmYieldReason::Fuel),
                "{label}: only Fuel yields are accepted"
            ),
            Ok(VmStatus::Halted) => panic!("{label}: halted before the expected fault"),
            Ok(other) => panic!("{label}: unexpected status {other:?}"),
            Err(error) => return error.to_string(),
        }
    }
    panic!("{label}: step limit {STEP_LIMIT} exhausted before the expected fault");
}

fn print_ip_trace(program: &Program, ips: &Ips) {
    let ops = decode_vmbc(&program.code);
    let read_ips = [ips.weak_read, ips.strong_read];
    let boundaries = read_ips.map(|read_ip| {
        let pos = ops
            .iter()
            .position(|(ip, op, _)| *ip == read_ip && *op == OpCode::Call)
            .unwrap_or_else(|| panic!("missing decoded read call at {read_ip}"));
        assert_eq!(ops[pos].1, OpCode::Call, "read ip {read_ip} is a Call");
        assert_eq!(
            ops[pos - 1].1,
            OpCode::Ldc,
            "the instruction before read call {read_ip} loads the numeric key"
        );
        assert_eq!(
            ops[pos + 1].1,
            OpCode::Ldc,
            "the instruction after read call {read_ip} loads Null"
        );
        let window = ops
            .iter()
            .filter(|(ip, _, _)| *ip + 12 >= read_ip && *ip <= read_ip + 12)
            .map(|(ip, op, args)| format!("{ip}:{op:?}:{args:?}"))
            .collect::<Vec<_>>();
        println!("decoded read_window around {read_ip}: {window:?}");
        (ops[pos - 1].0, ops[pos + 1].0)
    });
    println!(
        "ip_trace setup={} scope_exited={} collect={} published_released={} refill_write={} refill_scope_exited={} weak_read={} strong_read={} return_scalar={} read_call_ips=[{},{}] preceding_key_ldc_ips=[{},{}] post_call_ldc_null_ips=[{},{}]",
        ips.setup,
        ips.scope_exited,
        ips.collect,
        ips.published_released,
        ips.refill_write,
        ips.refill_scope_exited,
        ips.weak_read,
        ips.strong_read,
        ips.return_scalar,
        read_ips[0],
        read_ips[1],
        boundaries[0].0,
        boundaries[1].0,
        boundaries[0].1,
        boundaries[1].1,
    );
}

fn decoded_call_ips(program: &Program, name: &str, expected_argc: u8) -> Vec<usize> {
    let index = import_index(program, name);
    decode_vmbc(&program.code)
        .into_iter()
        .filter_map(|(ip, op, args)| {
            (op == OpCode::Call && call_import(&args) == index && args[2] == expected_argc)
                .then_some(ip)
        })
        .collect()
}

fn host_call_stack_tail<'a>(vm: &'a Vm, name: &str, expected_argc: usize) -> &'a [Value] {
    let ip = vm.ip();
    let width = 1 + OpCode::Call.operand_len();
    let [op, lo, hi, argc] = vm.program().code[ip..ip + width] else {
        panic!("expected Call at {ip}");
    };
    assert_eq!(op, OpCode::Call as u8);
    let index = usize::from(u16::from_le_bytes([lo, hi]));
    let schema = vm.program().host_import_schemas()[index].as_ref().unwrap();
    assert_eq!(
        (schema.name.as_str(), schema.arity(), usize::from(argc)),
        (name, expected_argc, expected_argc)
    );
    let len = vm.stack().len();
    &vm.stack()[len.checked_sub(expected_argc).unwrap()..]
}

fn decoded_read_owner_load(program: &Program, read_ip: usize) -> (usize, u8) {
    let code = decode_vmbc(&program.code);
    let pos = code
        .iter()
        .position(|(ip, op, _)| *ip == read_ip && *op == OpCode::Call)
        .expect("decoded read call");
    assert!(pos >= 2, "need owner load and key load before read call");
    let (owner_ip, owner_op, owner_args) = &code[pos - 2];
    assert_eq!(*owner_op, OpCode::Ldloc, "expected Ldloc for owner");
    (*owner_ip, owner_args[0])
}

fn decoded_const_f64(program: &Program, operands: &[u8]) -> f64 {
    let index = usize::try_from(u32::from_le_bytes([
        operands[0],
        operands[1],
        operands[2],
        operands[3],
    ]))
    .unwrap();
    match program.constants[index] {
        Value::Float(value) => value,
        ref other => panic!("expected a Float constant, got {other:?}"),
    }
}

fn rewrite_read_key_const(program: &Program, read_ip: usize, new_key: f64) -> Program {
    let code = decode_vmbc(&program.code);
    let pos = code
        .iter()
        .position(|(ip, op, _)| *ip == read_ip && *op == OpCode::Call)
        .expect("decoded read call");
    assert!(pos >= 2, "need owner load and key load before read call");
    let (key_ip, key_op, key_args) = &code[pos - 1];
    assert_eq!(*key_op, OpCode::Ldc, "expected Ldc for numeric key");
    assert_eq!(decoded_const_f64(program, key_args), 1.0);

    let mut mutated = roundtrip(program);
    let new_idx = u32::try_from(mutated.constants.len()).unwrap();
    mutated.constants.push(Value::Float(new_key));
    mutated.code[*key_ip + 1..*key_ip + 5].copy_from_slice(&new_idx.to_le_bytes());
    roundtrip(&mutated)
}

/// Instruction addresses of every observation point in the refill program.
struct Ips {
    setup: usize,
    scope_exited: usize,
    collect: usize,
    published_released: usize,
    refill_write: usize,
    refill_scope_exited: usize,
    weak_read: usize,
    strong_read: usize,
    return_scalar: usize,
}

fn observation_ips(program: &Program) -> Ips {
    let set_edge_ips = decoded_call_ips(program, SET_EDGE_HOST, 3);
    let collect_ips = decoded_call_ips(program, "lua_internal::collect", 1);
    let read_ips = decoded_call_ips(program, PENDING_READ_HOST, 2);
    let ret_ips = decoded_call_ips(program, "lua_internal::return_scalar", 1);
    assert_eq!(
        (set_edge_ips.len(), collect_ips.len(), read_ips.len()),
        (7, 1, 2),
        "seven set_edge calls, one collect and two reads"
    );
    assert_eq!(ret_ips.len(), 1);
    let ops = decode_vmbc(&program.code);
    let fifth_edge_pos = ops
        .iter()
        .position(|(ip, op, _)| *ip == set_edge_ips[4] && *op == OpCode::Call)
        .expect("fifth set_edge call");
    assert_eq!(
        ops[fifth_edge_pos + 1].1,
        OpCode::Stloc,
        "discard after strong[1]=held"
    );
    let refill_write_pos = ops
        .iter()
        .position(|(ip, op, _)| *ip == set_edge_ips[6] && *op == OpCode::Call)
        .expect("seventh set_edge call");
    assert_eq!(
        ops[refill_write_pos + 1].1,
        OpCode::Stloc,
        "discard after weak[1]=fresh"
    );
    let collect_pos = ops
        .iter()
        .position(|(ip, op, _)| *ip == collect_ips[0] && *op == OpCode::Call)
        .expect("collect call");
    let ips = Ips {
        setup: ops[fifth_edge_pos + 1].0,
        scope_exited: ops[fifth_edge_pos + 2].0,
        collect: collect_ips[0],
        published_released: ops[collect_pos + 1].0,
        refill_write: set_edge_ips[6],
        refill_scope_exited: ops[refill_write_pos + 1].0,
        weak_read: read_ips[0],
        strong_read: read_ips[1],
        return_scalar: ret_ips[0],
    };
    assert!(
        ips.setup < ips.scope_exited
            && ips.scope_exited < ips.collect
            && ips.collect < ips.published_released
            && ips.published_released < ips.refill_write
            && ips.refill_write < ips.refill_scope_exited
            && ips.refill_scope_exited < ips.weak_read
            && ips.weak_read < ips.strong_read
            && ips.strong_read < ips.return_scalar
    );
    ips
}

/// The five tables the prefix declares, read out of the live heap at `Setup`.
struct Tables {
    weak: Issued,
    mode: Issued,
    strong: Issued,
    orphan: Issued,
    held: Issued,
}

impl Tables {
    fn read_at_setup(vm: &mut Vm, weak_slot: u8, strong_slot: u8) -> Self {
        let weak_val = vm.locals()[usize::from(weak_slot)].clone();
        let strong_val = vm.locals()[usize::from(strong_slot)].clone();
        let weak = Issued::read(vm, weak_val);
        let strong = Issued::read(vm, strong_val);
        let (mode_val, orphan_val, held_val) = inspect(vm, |heap| {
            let mode = heap.metatable(weak.table).unwrap().expect("weak metatable");
            (
                heap.issued_value(mode).unwrap(),
                heap.number_value(weak.table, 1.0).unwrap(),
                heap.number_value(strong.table, 1.0).unwrap(),
            )
        });
        let mode = Issued::read(vm, mode_val);
        let orphan = Issued::read(vm, orphan_val);
        let held = Issued::read(vm, held_val);
        let slots = [
            weak.table.slot(),
            mode.table.slot(),
            strong.table.slot(),
            orphan.table.slot(),
            held.table.slot(),
        ];
        for i in 0..slots.len() {
            for j in (i + 1)..slots.len() {
                assert_ne!(slots[i], slots[j], "five distinct table slots");
            }
        }
        inspect(vm, |heap| {
            assert_eq!(heap.metatable(weak.table), Ok(Some(mode.table)));
            assert_eq!(
                heap.named_value(mode.table, "__mode"),
                Ok(Value::string("v"))
            );
            assert_eq!(
                heap.named_value(orphan.table, "self"),
                Ok(orphan.value.clone())
            );
            assert_eq!(heap.named_value(held.table, "self"), Ok(held.value.clone()));
            let w1 = heap.number_value(weak.table, 1.0).unwrap();
            let s1 = heap.number_value(strong.table, 1.0).unwrap();
            same_carrier(&w1, &orphan.value);
            same_carrier(&s1, &held.value);
        });
        Self {
            weak,
            mode,
            strong,
            orphan,
            held,
        }
    }

    fn as_named(&self) -> [(&'static str, &Issued); 5] {
        [
            ("weak", &self.weak),
            ("mode", &self.mode),
            ("strong", &self.strong),
            ("orphan", &self.orphan),
            ("held", &self.held),
        ]
    }
}

/// One observation point's expected heap accounting.
#[derive(Clone, Copy)]
struct Point {
    live_nodes: u32,
    live_edges: u32,
    edge_slots: u32,
    packed_roots: usize,
    root_slots: u32,
    live_roots: u32,
    peak_roots: u32,
    collections: u32,
    last_marked: u32,
    weak_values_cleared: u64,
    token_closes: u64,
    weak1_gap: bool,
    live_marked: bool,
    orphan_alive: bool,
}

fn snapshot(vm: &mut Vm) -> (HeapStats, ScanMeter, usize) {
    host_owner::snapshot(vm)
}

fn observe(
    vm: &mut Vm,
    lane: &str,
    point: &str,
    tables: &Tables,
    packed_roots: &[(u32, u32)],
    expected: Point,
) -> (HeapStats, ScanMeter, usize) {
    let (stats, meter, resources) = snapshot(vm);
    assert_eq!(
        stats.live_nodes, expected.live_nodes,
        "{lane}/{point} live_nodes"
    );
    assert_eq!(
        stats.live_edges, expected.live_edges,
        "{lane}/{point} live_edges"
    );
    assert_eq!(
        stats.edge_slots, expected.edge_slots,
        "{lane}/{point} edge_slots"
    );
    assert_eq!(
        packed_roots.len(),
        expected.packed_roots,
        "{lane}/{point} packed_roots"
    );
    assert_eq!(
        stats.root_slots, expected.root_slots,
        "{lane}/{point} root_slots"
    );
    assert_eq!(
        stats.live_roots, expected.live_roots,
        "{lane}/{point} live_roots"
    );
    assert_eq!(
        stats.peak_roots, expected.peak_roots,
        "{lane}/{point} peak_roots"
    );
    assert_eq!(
        stats.collections, expected.collections,
        "{lane}/{point} collections"
    );
    assert_eq!(
        stats.last_marked, expected.last_marked,
        "{lane}/{point} last_marked"
    );
    assert_eq!(
        meter.weak_values_cleared, expected.weak_values_cleared,
        "{lane}/{point} weak_values_cleared"
    );
    assert_eq!(
        meter.token_closes, expected.token_closes,
        "{lane}/{point} token_closes"
    );

    let gap = inspect(vm, |heap| {
        assert!(
            heap.saved_tail_state().is_none(),
            "{lane}/{point}: no parked tail"
        );
        let gap = heap.number_cursor_gap(tables.weak.table, 1.0);
        if expected.weak1_gap {
            assert!(
                matches!(gap, Some((_, generation)) if generation == tables.weak.table.generation()),
                "{lane}/{point}: expected physical weak[1] cursor gap, got {gap:?}"
            );
        } else {
            assert_eq!(gap, None, "{lane}/{point}: expected no weak[1] cursor gap");
        }
        gap
    });

    // Per-table slot identity: only the reclaimed `orphan` may advance its
    // generation, and only it may stop being alive/marked.
    for (name, issued) in tables.as_named() {
        let (stored, alive, marked) = inspect(vm, |heap| {
            (
                heap.slot_generation(issued.table.slot()),
                heap.alive(issued.table),
                heap.table_marked(issued.table),
            )
        });
        if name == "orphan" && !expected.orphan_alive {
            assert_eq!(
                stored,
                Some(issued.table.generation().checked_add(1).unwrap()),
                "{lane}/{point}: orphan generation must advance"
            );
            assert!(
                !alive && !marked,
                "{lane}/{point}: reclaimed orphan stays dead and unmarked"
            );
        } else {
            assert_eq!(
                stored,
                Some(issued.table.generation()),
                "{lane}/{point}: {name} generation"
            );
            assert!(alive, "{lane}/{point}: {name} must be alive");
            let expect_marked = if name == "orphan" {
                false
            } else {
                expected.live_marked
            };
            assert_eq!(marked, expect_marked, "{lane}/{point}: {name} marked bit");
        }
    }

    println!(
        "obs lane={lane} point={point} ip={} nodes={} edges={}/{} roots={}/{}/{} collections={} last_marked={} weak_cleared={} token_closes={} resources={resources} weak1_gap={gap:?}",
        vm.ip(),
        stats.live_nodes,
        stats.live_edges,
        stats.edge_slots,
        stats.live_roots,
        stats.root_slots,
        stats.peak_roots,
        stats.collections,
        stats.last_marked,
        meter.weak_values_cleared,
        meter.token_closes,
    );
    (stats, meter, resources)
}

fn read_packed_roots(vm: &mut Vm, tables: &Tables) -> Vec<(u32, u32)> {
    let packed = {
        let tail = host_call_stack_tail(vm, "lua_internal::collect", 1);
        let Value::Array(arr) = &tail[0] else {
            panic!("expected packed root array, got {:?}", tail[0]);
        };
        arr.as_ref().clone()
    };
    assert_eq!(packed.len(), 3, "exact root packet {{weak, mode, strong}}");
    same_carrier(&packed[0], &tables.weak.value);
    same_carrier(&packed[1], &tables.mode.value);
    same_carrier(&packed[2], &tables.strong.value);
    let mut ids = Vec::with_capacity(3);
    for root in &packed {
        let id = host_owner::table_identity(vm, root).expect("live table root");
        assert_ne!(
            id,
            (
                tables.orphan.table.domain(),
                tables.orphan.table.slot(),
                tables.orphan.table.generation()
            )
        );
        assert_ne!(
            id,
            (
                tables.held.table.domain(),
                tables.held.table.slot(),
                tables.held.table.generation()
            )
        );
        ids.push((id.1, id.2));
    }
    assert_eq!(
        ids,
        vec![
            (tables.weak.table.slot(), tables.weak.table.generation()),
            (tables.mode.table.slot(), tables.mode.table.generation()),
            (tables.strong.table.slot(), tables.strong.table.generation()),
        ]
    );
    ids
}

#[test]
fn source_cli_admits_only_the_refill_witness() {
    let work = std::env::temp_dir().join(format!(
        "weak-value-refill-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    fs::create_dir_all(&work).unwrap();
    let dir = FixtureDir(work);
    let output = dir.0.join("refill.vmbc");
    let cli_emit = |path: &Path| {
        Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
            .arg(path)
            .arg("--emit-vmbc")
            .arg(&output)
            .output()
            .unwrap()
    };

    // 1. Three GC near-misses keep the parent refusal, verbatim, in both phases.
    for (name, bytes, start, end, line) in [
        ("no-refill", 377usize, 314u32, 376u32, 19u32),
        ("refill-key-two", 397, 334, 396, 20),
        ("strong-writeback", 399, 336, 398, 20),
    ] {
        let path = fixture(name);
        let source = fs::read_to_string(&path).unwrap();
        assert_eq!(source.len(), bytes, "{name}");
        let err = plan::seal_source(&source, &catalog()).expect_err(name);
        assert_eq!(err.phase, Phase::Plan, "{name}: {err}");
        assert_eq!(
            (err.span.start, err.span.end, err.line, err.column),
            (start, end, line, 8),
            "{name}"
        );
        assert_eq!(
            err.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "non-call return value",
            },
            "{name}"
        );
        if output.exists() {
            fs::remove_file(&output).unwrap();
        }
        let refused = cli_emit(&path);
        assert_eq!(refused.status.code(), Some(1), "{name}");
        assert!(refused.stdout.is_empty() && !output.exists(), "{name}");
        let stderr = String::from_utf8_lossy(&refused.stderr);
        let expected = format!(
            r#"Plan refusal at bytes {start}..{end} (line {line}, column 8): UnsupportedExpression {{ shape: \"non-call return value\" }}"#
        );
        assert!(stderr.contains(&expected), "{name}: {stderr}");
    }

    // 2. Six alternate operator spellings: `!=`, `&&`, `||` reach the same AST as
    // `~=`, `and`, `or`, so only the raw operator gap can refuse them.
    let refill_path = fixture("refill");
    let refill = fs::read_to_string(&refill_path).unwrap();
    assert_eq!(refill.len(), REFILL_BYTES);
    let alt_variants = [
        (
            "ne-bang",
            refill.replacen(
                ") ~= nil and rawget(strong",
                ") != nil and rawget(strong",
                1,
            ),
        ),
        (
            "ne-bang-second",
            refill.replacen(") ~= nil and 2 or 1", ") != nil and 2 or 1", 1),
        ),
        (
            "and-and-first",
            refill.replacen("nil and rawget(strong", "nil && rawget(strong", 1),
        ),
        (
            "and-and-second",
            refill.replacen("nil and 2", "nil && 2", 1),
        ),
        ("or-or", refill.replacen("2 or 1", "2 || 1", 1)),
        (
            "all-alternate",
            refill
                .replacen(
                    ") ~= nil and rawget(strong",
                    ") != nil and rawget(strong",
                    1,
                )
                .replacen("nil and rawget(strong", "nil && rawget(strong", 1)
                .replacen(") ~= nil and 2 or 1", ") != nil and 2 or 1", 1)
                .replacen("nil and 2", "nil && 2", 1)
                .replacen("2 or 1", "2 || 1", 1),
        ),
    ];
    for (name, source, bytes, start, end) in [
        (
            alt_variants[0].0,
            alt_variants[0].1.as_str(),
            397usize,
            334u32,
            396u32,
        ),
        (alt_variants[1].0, alt_variants[1].1.as_str(), 397, 334, 396),
        (alt_variants[2].0, alt_variants[2].1.as_str(), 396, 334, 395),
        (alt_variants[3].0, alt_variants[3].1.as_str(), 396, 334, 395),
        (alt_variants[4].0, alt_variants[4].1.as_str(), 397, 334, 396),
        (alt_variants[5].0, alt_variants[5].1.as_str(), 395, 334, 394),
    ] {
        assert_eq!(source.len(), bytes, "{name}");
        assert_ne!(
            source.as_bytes(),
            refill.as_bytes(),
            "{name} must not be the witness"
        );
        let err = plan::seal_source(source, &catalog()).expect_err(name);
        assert_eq!(err.phase, Phase::Plan, "{name}: {err}");
        assert_eq!(
            (err.span.start, err.span.end, err.line, err.column),
            (start, end, 20, 8),
            "{name}"
        );
        assert_eq!(
            err.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "non-call return value",
            },
            "{name}"
        );
    }

    // 3. The positive witness seals and reports its real budget.
    let planned = plan::seal_source(&refill, &catalog()).expect("refill.lua must seal");
    let budget = planned.budget();
    assert_eq!(budget.source_bytes, REFILL_BYTES as u32);
    assert_eq!(budget.blocks, 3);
    assert_eq!(budget.bindings, 6);
    assert_eq!(budget.call_sites, 4);
    assert_eq!(budget.host_calls, 18);
    assert_eq!(budget.locals, 7);
    assert_eq!(budget.instructions, 16);
    assert_eq!(budget.ast_nodes, budget.plan_nodes);

    let collect_sites = planned
        .sites()
        .iter()
        .filter(|site| site.decision.op() == BuiltinOp::CollectGarbageCollect)
        .collect::<Vec<_>>();
    assert_eq!(collect_sites.len(), 1);
    assert_eq!(
        collect_sites[0].roots,
        vec![0, 1, 2],
        "roots are {{weak, mode, strong}}"
    );

    // The refill statement is an ordinary `SetEdge` write on `weak[1] = fresh`
    // whose call is distinct from the first `weak[1] = orphan` write.
    let refill_block = match &planned.chunk().stmts[7] {
        plan::PlanStmt::Do { block, .. } => block,
        other => panic!("expected the second `do` block, got {other:?}"),
    };
    assert_eq!(refill_block.stmts.len(), 3);
    let PlanStmt::Assign {
        target:
            TargetPlan::Index {
                span: target_span,
                table,
                key,
                ..
            },
        value,
        edge: refill_edge,
        ..
    } = &refill_block.stmts[2]
    else {
        panic!("expected weak[1] = fresh");
    };
    let (
        ExprPlan::Local { binding: owner, .. },
        ExprPlan::Number {
            value: key_value, ..
        },
    ) = (table.as_ref(), key.as_ref())
    else {
        panic!("expected a local owner and a numeric key");
    };
    assert_eq!(*owner, 0, "owner is `weak`");
    assert_eq!(key_value.to_bits(), 1.0f64.to_bits());
    let ExprPlan::Local {
        binding: refill_value,
        ..
    } = value
    else {
        panic!("expected a local value");
    };
    assert_eq!(*refill_value, 5, "value is the `fresh` binding");
    let first_block = match &planned.chunk().stmts[5] {
        plan::PlanStmt::Do { block, .. } => block,
        other => panic!("expected the first `do` block, got {other:?}"),
    };
    let PlanStmt::Assign {
        edge: first_edge, ..
    } = &first_block.stmts[2]
    else {
        panic!("expected weak[1] = orphan");
    };
    assert_ne!(
        *refill_edge, *first_edge,
        "the refill call must not re-use the first write"
    );
    let refill_call = planned
        .calls()
        .iter()
        .find(|call| call.id == *refill_edge)
        .expect("refill set_edge call");
    assert_eq!(
        refill_call.span, *target_span,
        "the compiler call carries the write target's span"
    );
    assert_eq!(
        refill_call.origin,
        HostOrigin::Compiler(CompilerOp::SetEdge)
    );
    assert_eq!(refill_call.target.name, SET_EDGE_HOST);
    let first_call = planned
        .calls()
        .iter()
        .find(|call| call.id == *first_edge)
        .expect("first weak write call");
    assert_eq!(refill_call.target, first_call.target);

    let read_calls = planned
        .calls()
        .iter()
        .filter(|call| call.target.name == PENDING_READ_HOST)
        .collect::<Vec<_>>();
    assert_eq!(read_calls.len(), 2, "two distinct read_pending_table calls");
    assert_ne!(read_calls[0].id, read_calls[1].id);
    assert_eq!(read_calls[0].target, read_calls[1].target);

    let Some(plan::PlanStmt::Return {
        value: plan::ExprPlan::WeakValueEntryCheck(check),
        ..
    }) = planned.chunk().stmts.last()
    else {
        panic!("expected sealed WeakValueEntryCheck terminal return");
    };
    assert_eq!(check.weak.call, read_calls[0].id);
    assert_eq!(check.strong.call, read_calls[1].id);
    assert_eq!((check.weak.owner, check.weak.expect_nil), (0, false));
    assert_eq!((check.strong.owner, check.strong.expect_nil), (2, false));
    assert_eq!(check.weak.key.to_bits(), 1.0f64.to_bits());
    assert_eq!(check.strong.key.to_bits(), 1.0f64.to_bits());
    assert_eq!(check.true_value.to_bits(), 2.0f64.to_bits());
    assert_eq!(check.false_value.to_bits(), 1.0f64.to_bits());
    let expected_ops = [
        (350u32, 352u32, "~="),
        (357, 360, "and"),
        (379, 381, "~="),
        (386, 389, "and"),
        (392, 394, "or"),
    ];
    for (actual, (start, end, spelling)) in check.operator_spans.iter().zip(expected_ops) {
        assert_eq!((actual.start, actual.end), (start, end));
        assert_eq!(&refill[start as usize..end as usize], spelling);
    }

    // Draft forgery seam: every tampered draft must fail in Validate.
    let unit = analyzed(&refill);
    for forgery in [
        plan::weak_value_entry::Forgery::SwapOwners,
        plan::weak_value_entry::Forgery::ChangeKey,
        plan::weak_value_entry::Forgery::SwapPolarity,
        plan::weak_value_entry::Forgery::TamperOperatorSpan,
        plan::weak_value_entry::Forgery::ReuseCallId,
        plan::weak_value_entry::Forgery::SwapCallOrigin,
        plan::weak_value_entry::Forgery::TamperImportSchema,
        plan::weak_value_entry::Forgery::DropRightSide,
        plan::weak_value_entry::Forgery::ExpandCollectRoots,
        plan::weak_value_entry::Forgery::SwapRefillOwner,
        plan::weak_value_entry::Forgery::ChangeRefillKey,
        plan::weak_value_entry::Forgery::SwapRefillValue,
        plan::weak_value_entry::Forgery::DropRefillWrite,
        plan::weak_value_entry::Forgery::ReuseRefillCall,
        plan::weak_value_entry::Forgery::TamperTerminalValue,
    ] {
        let err = plan::weak_value_entry::seal_with_forgery(&unit, &catalog(), profile(), forgery)
            .expect_err(&format!("forgery {forgery:?} must be rejected"));
        assert_eq!(err.phase, Phase::Validate, "{forgery:?}: {err}");
    }

    // Catalog identities: the refill reuses both existing leaves unchanged.
    let main_catalog = host_owner::catalog().unwrap();
    let pending_catalog = host_owner::pending_table_catalog().unwrap();
    assert_eq!(main_catalog.fingerprint().as_u64(), 5570620328088824542);
    assert_eq!(pending_catalog.fingerprint().as_u64(), 7610163918941730988);
    assert_eq!(pending_catalog.functions().len(), 1);
    for (existing, expected) in [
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
        (
            host_owner::mutable_number_upvalue::catalog()
                .unwrap()
                .fingerprint(),
            7728110387525105302,
        ),
    ] {
        assert_eq!(existing.as_u64(), expected);
    }
    for name in [
        SET_EDGE_HOST,
        "lua_internal::set_metatable",
        "lua_internal::collect",
        "lua_internal::return_scalar",
    ] {
        let expected_schema = vm::HostImportSchema::from_function(
            &main_catalog,
            main_catalog.function(name).expect(name),
        );
        let matching = planned
            .calls()
            .iter()
            .filter(|call| call.target.name == name)
            .collect::<Vec<_>>();
        assert!(!matching.is_empty(), "expected {name} in plan calls");
        for call in matching {
            assert_eq!(call.target.schema, expected_schema, "{name}");
        }
    }
    let pending_schema = vm::HostImportSchema::from_function(
        &pending_catalog,
        pending_catalog
            .function(PENDING_READ_HOST)
            .expect("pending read schema"),
    );
    for call in &read_calls {
        assert_eq!(call.target.params, vec![Host::Unknown, Host::Float]);
        assert_eq!(call.target.return_type, Host::Unknown);
        assert_eq!(call.target.schema, pending_schema);
        assert_eq!(
            call.target.schema.fingerprint,
            pending_catalog.fingerprint()
        );
    }

    // IR: both comparisons are non-nil, so both read checks render as `Not(Eq)`.
    let ir = STRICT_LUA_PLUGIN.parse_source(&refill).unwrap();
    assert_eq!(ir.locals, 7);
    let Some(Stmt::Expr {
        expr: Expr::Call(_, _, args, Some(res), _),
        ..
    }) = ir.stmts.last()
    else {
        panic!("expected terminal ReturnScalar call");
    };
    assert_eq!(res.name, "lua_internal::return_scalar");
    assert_eq!(args.len(), 1);
    let Expr::IfElse {
        condition,
        then_expr,
        else_expr,
    } = &args[0]
    else {
        panic!("expected Expr::IfElse return value, got {:?}", args[0]);
    };
    assert!(matches!(then_expr.as_ref(), Expr::Float(v) if v.to_bits() == 2.0f64.to_bits()));
    assert!(matches!(else_expr.as_ref(), Expr::Float(v) if v.to_bits() == 1.0f64.to_bits()));
    let Expr::And(lhs, rhs) = condition.as_ref() else {
        panic!("expected short-circuit Expr::And, got {condition:?}");
    };
    for side in [lhs, rhs] {
        assert!(
            matches!(
                side.as_ref(),
                Expr::Not(inner) if matches!(inner.as_ref(), Expr::Eq(call, null)
                    if matches!(call.as_ref(), Expr::Call(_, _, _, Some(r), _) if r.name == PENDING_READ_HOST)
                    && matches!(null.as_ref(), Expr::Null))
            ),
            "expected Not(Eq(read, Null)), got {side:?}"
        );
    }

    // CLI emit must produce exactly the in-process bytes, and the CLI run must halt at 2.0.
    let program = compile(&refill_path);
    let encoded = vm::vmbc::encode_program(&program).unwrap();
    if output.exists() {
        fs::remove_file(&output).unwrap();
    }
    let emitted = cli_emit(&refill_path);
    assert!(
        emitted.status.success(),
        "{}",
        String::from_utf8_lossy(&emitted.stderr)
    );
    assert!(emitted.stderr.is_empty());
    assert_eq!(fs::read(&output).unwrap(), encoded);

    let run_out = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(&refill_path)
        .output()
        .unwrap();
    assert!(
        run_out.status.success(),
        "{}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    assert!(run_out.stderr.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&run_out.stdout),
        "vm halted\nstack: [Float(2.0)]\n"
    );

    // Decoded bytecode: 7 set_edge, 2 reads, short-circuit Brfalse, 2.0/1.0 merge.
    let decoded = roundtrip(&program);
    let set_edge_ips = decoded_call_ips(&decoded, SET_EDGE_HOST, 3);
    let read_ips = decoded_call_ips(&decoded, PENDING_READ_HOST, 2);
    let ret_ips = decoded_call_ips(&decoded, "lua_internal::return_scalar", 1);
    assert_eq!(
        (set_edge_ips.len(), read_ips.len(), ret_ips.len()),
        (7, 2, 1)
    );
    let ops = decode_vmbc(&decoded.code);
    let pos_of = |op_ips: usize| {
        ops.iter()
            .position(|(ip, op, _)| *ip == op_ips && *op == OpCode::Call)
            .unwrap_or_else(|| panic!("missing call at {op_ips}"))
    };
    let weak_write_pos = pos_of(set_edge_ips[2]);
    let refill_write_pos = pos_of(set_edge_ips[6]);
    for pos in [weak_write_pos, refill_write_pos] {
        assert_eq!(ops[pos - 3].1, OpCode::Ldloc, "owner load before set_edge");
        assert_eq!(ops[pos - 2].1, OpCode::Ldc, "key load before set_edge");
        assert_eq!(decoded_const_f64(&decoded, &ops[pos - 2].2), 1.0);
        assert_eq!(ops[pos - 1].1, OpCode::Ldloc, "value load before set_edge");
    }
    assert_eq!(
        ops[weak_write_pos - 3].2[0],
        ops[refill_write_pos - 3].2[0],
        "both writes target the same `weak` slot"
    );
    assert_ne!(
        ops[weak_write_pos - 1].2[0],
        ops[refill_write_pos - 1].2[0],
        "orphan and fresh are different slots"
    );
    assert_ne!(set_edge_ips[2], set_edge_ips[6]);

    let first_read_pos = pos_of(read_ips[0]);
    let second_read_pos = pos_of(read_ips[1]);
    let ret_pos = pos_of(ret_ips[0]);
    assert!(first_read_pos < second_read_pos && second_read_pos < ret_pos);
    for pos in [first_read_pos, second_read_pos] {
        assert_eq!(ops[pos - 2].1, OpCode::Ldloc);
        assert_eq!(ops[pos - 1].1, OpCode::Ldc);
        assert_eq!(decoded_const_f64(&decoded, &ops[pos - 1].2), 1.0);
    }
    assert_ne!(ops[first_read_pos - 2].2[0], ops[second_read_pos - 2].2[0]);
    for (index, pos) in [(0usize, first_read_pos), (1usize, second_read_pos)] {
        println!(
            "decoded read_call_ips[{index}]={} (Call instruction) preceding_key_ldc_ip={} post_call_ip={}",
            read_ips[index],
            ops[pos - 1].0,
            ops[pos + 1].0
        );
    }
    println!(
        "decoded key_ips set_edge={set_edge_ips:?} read_calls={read_ips:?} return_scalar={ret_ips:?}"
    );
    let has_null_ldc = |slice: &[(usize, OpCode, Vec<u8>)]| {
        slice.iter().any(|(_, op, args)| {
            *op == OpCode::Ldc && decoded.constants[decoded_const_index(args)] == Value::Null
        })
    };
    let between = &ops[first_read_pos + 1..second_read_pos];
    assert!(has_null_ldc(between), "left comparison must load Null");
    assert!(between.iter().any(|(_, op, _)| *op == OpCode::Ceq));
    let short_circuit = between
        .iter()
        .find(|(_, op, _)| *op == OpCode::Brfalse)
        .expect("short-circuit Brfalse after the left comparison");
    assert!(jump_target(&short_circuit.2) > read_ips[1]);
    let tail = &ops[second_read_pos + 1..ret_pos];
    assert!(has_null_ldc(tail), "right comparison must load Null");
    assert!(tail.iter().any(|(_, op, _)| *op == OpCode::Ceq));
    assert!(tail.iter().any(|(_, op, _)| *op == OpCode::Not));
    let tail_merge = tail
        .iter()
        .rfind(|(_, op, _)| *op == OpCode::Br)
        .expect("then branch jumps to the merge before return_scalar");
    assert_eq!(jump_target(&tail_merge.2), ret_ips[0]);
    let tail_floats = tail
        .iter()
        .filter_map(|(_, op, args)| {
            (*op == OpCode::Ldc)
                .then(|| decoded.constants[decoded_const_index(args)].clone())
                .and_then(|value| match value {
                    Value::Float(number) => Some(number),
                    _ => None,
                })
        })
        .collect::<Vec<_>>();
    assert!(tail_floats.contains(&2.0) && tail_floats.contains(&1.0));
}

#[test]
fn real_collection_then_refill_revives_key_one() {
    let program = roundtrip(&compile(&fixture("refill")));
    let ips = observation_ips(&program);
    print_ip_trace(&program, &ips);
    let (_, weak_slot) = decoded_read_owner_load(&program, ips.weak_read);
    let (_, strong_slot) = decoded_read_owner_load(&program, ips.strong_read);

    let mut vm = production_vm(program.clone(), Collection::Enabled);

    // Point 1: Setup (five tables, five fields, metatable installed).
    run_until_ip(&mut vm, ips.setup, "enabled Setup");
    let tables = Tables::read_at_setup(&mut vm, weak_slot, strong_slot);
    let pre = Point {
        live_nodes: 5,
        live_edges: 5,
        edge_slots: 5,
        packed_roots: 0,
        root_slots: 0,
        live_roots: 0,
        peak_roots: 0,
        collections: 0,
        last_marked: 0,
        weak_values_cleared: 0,
        token_closes: 0,
        weak1_gap: false,
        live_marked: false,
        orphan_alive: true,
    };
    let setup_snap = observe(&mut vm, "enabled", "Setup", &tables, &[], pre);

    // Point 2: ScopeExited (the residual Core locals are not Lua roots).
    run_until_ip(&mut vm, ips.scope_exited, "enabled ScopeExited");
    assert_eq!(
        observe(&mut vm, "enabled", "ScopeExited", &tables, &[], pre),
        setup_snap
    );

    // Point 3: Collect (packed roots are exactly {weak, mode, strong}).
    run_until_ip(&mut vm, ips.collect, "enabled Collect");
    let packed = read_packed_roots(&mut vm, &tables);
    let collect_snap = observe(
        &mut vm,
        "enabled",
        "Collect",
        &tables,
        &packed,
        Point {
            packed_roots: 3,
            ..pre
        },
    );

    // Point 4: Published/Released (the real collection dropped the weak value).
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.published_released);
    let post = Point {
        live_nodes: 4,
        live_edges: 3,
        edge_slots: 4,
        packed_roots: 0,
        peak_roots: 3,
        collections: collect_snap.0.collections + 1,
        last_marked: 4,
        weak_values_cleared: collect_snap.1.weak_values_cleared + 1,
        token_closes: collect_snap.1.token_closes + 1,
        weak1_gap: true,
        live_marked: true,
        orphan_alive: false,
        ..pre
    };
    let after = observe(&mut vm, "enabled", "PublishedReleased", &tables, &[], post);
    assert_eq!(after.2, collect_snap.2 - 1, "one table resource was closed");
    inspect(&mut vm, |heap| {
        assert_eq!(heap.number_value(tables.weak.table, 1.0), Ok(Value::Null));
        let strong1 = heap.number_value(tables.strong.table, 1.0).unwrap();
        same_carrier(&strong1, &tables.held.value);
        assert_eq!(
            heap.named_value(tables.held.table, "self"),
            Ok(tables.held.value.clone())
        );
    });
    tables.weak.assert_live(&mut vm);
    tables.mode.assert_live(&mut vm);
    tables.strong.assert_live(&mut vm);
    tables.held.assert_live(&mut vm);
    tables.orphan.assert_closed(&mut vm);

    // Point 5: RefillWrite, before the decoded `weak[1] = fresh` call executes.
    run_until_ip(&mut vm, ips.refill_write, "enabled RefillWrite");
    let tail = host_call_stack_tail(&vm, SET_EDGE_HOST, 3).to_vec();
    same_carrier(&tail[0], &tables.weak.value);
    assert_eq!(tail[1], Value::Float(1.0));
    let fresh = Issued::read(&mut vm, tail[2].clone());
    assert!(!matches!(
        (&fresh.value, &tables.orphan.value),
        (Value::Array(a), Value::Array(b)) if Arc::ptr_eq(a, b)
    ));
    assert!(!matches!(
        (&fresh.value, &tables.held.value),
        (Value::Array(a), Value::Array(b)) if Arc::ptr_eq(a, b)
    ));
    let gap_at_entry = inspect(&mut vm, |heap| {
        assert_eq!(
            heap.named_value(fresh.table, "self"),
            Ok(fresh.value.clone())
        );
        assert_eq!(heap.number_value(tables.weak.table, 1.0), Ok(Value::Null));
        let gap = heap.number_cursor_gap(tables.weak.table, 1.0);
        assert_eq!(
            gap,
            Some((2, tables.weak.table.generation())),
            "weak[1] must still be the same recorded cursor gap (index 2, owner generation) at the write"
        );
        gap
    });
    let entry = observe(
        &mut vm,
        "enabled",
        "RefillWrite",
        &tables,
        &[],
        Point {
            live_nodes: 5,
            live_edges: 4,
            edge_slots: 5,
            ..post
        },
    );
    assert_eq!(
        (entry.0.live_edges, entry.0.edge_slots),
        (4, 5),
        "write entry live/occupied must be (4,5)"
    );
    assert_eq!(entry.0.live_nodes, 5, "write entry live_nodes");
    println!(
        "refill_main entry_tail=(weak,Float(1.0),fresh) entry_gap={:?} live/occupied=({},{}) live_nodes={}",
        gap_at_entry, entry.0.live_edges, entry.0.edge_slots, entry.0.live_nodes
    );

    // Point 5b: the commit re-instates the value of the same keyed record.
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.refill_scope_exited);
    inspect(&mut vm, |heap| {
        let weak1 = heap.number_value(tables.weak.table, 1.0).unwrap();
        same_carrier(&weak1, &fresh.value);
        assert_eq!(heap.number_cursor_gap(tables.weak.table, 1.0), None);
        assert_eq!(
            heap.named_value(fresh.table, "self"),
            Ok(fresh.value.clone())
        );
    });
    let committed_point = Point {
        live_nodes: 5,
        live_edges: 5,
        edge_slots: 5,
        weak1_gap: false,
        ..post
    };
    let committed = observe(
        &mut vm,
        "enabled",
        "RefillScopeExited",
        &tables,
        &[],
        committed_point,
    );
    assert_eq!(
        (committed.0.live_edges, committed.0.edge_slots),
        (5, 5),
        "commit live/occupied must be (5,5)"
    );
    assert_eq!(committed.0.live_nodes, 5, "commit live_nodes");
    assert_eq!(
        (committed.1, committed.2),
        (entry.1, entry.2),
        "commit does not move the scan meter or the resource count"
    );
    assert_eq!(
        (committed.1.weak_values_cleared, committed.1.token_closes),
        (post.weak_values_cleared, post.token_closes),
        "the refill is not a weak clearing"
    );
    println!(
        "refill_main commit gap=None live/occupied=({},{}) live_nodes={} meter=unchanged resources=unchanged",
        committed.0.live_edges, committed.0.edge_slots, committed.0.live_nodes
    );

    // Point 6: WeakRead returns the fresh carrier that the refill staged.
    run_until_ip(&mut vm, ips.weak_read, "enabled WeakRead");
    let left = host_call_stack_tail(&vm, PENDING_READ_HOST, 2).to_vec();
    same_carrier(&left[0], &tables.weak.value);
    assert_eq!(left[1], Value::Float(1.0));
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    same_carrier(vm.stack().last().unwrap(), &fresh.value);
    assert_eq!(
        observe(
            &mut vm,
            "enabled",
            "WeakRead",
            &tables,
            &[],
            committed_point
        ),
        committed
    );

    // Point 7: StrongRead still returns the original `held` carrier on the main lane.
    run_until_ip(&mut vm, ips.strong_read, "enabled StrongRead");
    let right = host_call_stack_tail(&vm, PENDING_READ_HOST, 2).to_vec();
    same_carrier(&right[0], &tables.strong.value);
    assert_eq!(right[1], Value::Float(1.0));
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    same_carrier(vm.stack().last().unwrap(), &tables.held.value);
    assert_eq!(
        observe(
            &mut vm,
            "enabled",
            "StrongRead",
            &tables,
            &[],
            committed_point
        ),
        committed
    );

    // Point 8: Halt at [Float(2.0)].
    run_to_halt(&mut vm, "Halt");
    assert_eq!(vm.stack(), &[Value::Float(2.0)]);
    assert_eq!(
        observe(&mut vm, "enabled", "Halt", &tables, &[], committed_point),
        committed
    );

    strong_table_control(&program, &ips);
    disabled_lane(&program, &ips, weak_slot, strong_slot, pre);
}

/// Control one: the same production leaf overwrites `strong[1]` with a different
/// live carrier at the strong-read IP. The read must return the new carrier and
/// the edge accounting must not move, so a skipped write is caught by the read
/// returning `held` instead.
fn strong_table_control(program: &Program, ips: &Ips) {
    let mut vm = production_vm(program.clone(), Collection::Enabled);
    run_until_ip(&mut vm, ips.refill_scope_exited, "control refill committed");
    let (_, strong_slot) = decoded_read_owner_load(program, ips.strong_read);
    let strong_val = vm.locals()[usize::from(strong_slot)].clone();
    let strong = Issued::read(&mut vm, strong_val);
    let held_val = inspect(&mut vm, |heap| {
        heap.number_value(strong.table, 1.0).unwrap()
    });
    let held = Issued::read(&mut vm, held_val);
    run_until_ip(&mut vm, ips.strong_read, "control StrongRead");
    let before = snapshot(&mut vm);
    assert!(matches!(
        inspect(&mut vm, |heap| heap.number_value(strong.table, 1.0)),
        Ok(Value::Array(_))
    ));
    edit_heap(&mut vm, |heap| {
        heap.set_number_edge(strong.table, 1.0, strong.table)
    });
    let staged = snapshot(&mut vm);
    assert_eq!(
        (
            staged.0.live_edges,
            staged.0.edge_slots,
            staged.0.live_nodes
        ),
        (
            before.0.live_edges,
            before.0.edge_slots,
            before.0.live_nodes
        ),
        "a live overwrite keeps the edge accounting"
    );
    assert_eq!(
        (staged.0.live_edges, staged.0.edge_slots),
        (5, 5),
        "strong control is a 5-live / 5-occupied overwrite, no gap accounting"
    );
    assert_eq!((staged.1, staged.2), (before.1, before.2));
    inspect(&mut vm, |heap| {
        assert_eq!(heap.number_cursor_gap(strong.table, 1.0), None);
        let stored = heap.number_value(strong.table, 1.0).unwrap();
        same_carrier(&stored, &strong.value);
    });
    // The staged value must be a different carrier from `held` before the read.
    assert!(!matches!(
        (&strong.value, &held.value),
        (Value::Array(a), Value::Array(b)) if Arc::ptr_eq(a, b)
    ));

    let tail = host_call_stack_tail(&vm, PENDING_READ_HOST, 2).to_vec();
    same_carrier(&tail[0], &strong.value);
    assert_eq!(tail[1], Value::Float(1.0));
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    let read_back = vm.stack().last().unwrap().clone();
    same_carrier(&read_back, &strong.value);
    assert!(!matches!(
        (&read_back, &held.value),
        (Value::Array(a), Value::Array(b)) if Arc::ptr_eq(a, b)
    ));
    assert_eq!(snapshot(&mut vm), staged);
    inspect(&mut vm, |heap| {
        assert_eq!(
            heap.number_cursor_gap(strong.table, 1.0),
            None,
            "the strong overwrite never creates a cursor gap"
        );
    });
    run_to_halt(&mut vm, "Halt");
    assert_eq!(vm.stack(), &[Value::Float(2.0)]);
    println!(
        "control_one strong_readback==strong(Arc::ptr_eq), !=held(Arc::ptr_eq), gap=None, live/occupied=({},{}), meter=unchanged resources=unchanged",
        staged.0.live_edges, staged.0.edge_slots
    );
}

/// Control two: the same source under a disabled collector. There is no gap at
/// the write, so the write is a live overwrite: `live_edge_count` and the
/// occupied accounting stay unchanged before and after the commit.
fn disabled_lane(program: &Program, ips: &Ips, weak_slot: u8, strong_slot: u8, pre: Point) {
    let mut vm = bind_vm(
        program.clone(),
        Collection::Disabled,
        HeapLimits::production(),
    );
    run_until_ip(&mut vm, ips.setup, "disabled Setup");
    let tables = Tables::read_at_setup(&mut vm, weak_slot, strong_slot);
    let setup_snap = observe(&mut vm, "disabled", "Setup", &tables, &[], pre);
    run_until_ip(&mut vm, ips.scope_exited, "disabled ScopeExited");
    assert_eq!(
        observe(&mut vm, "disabled", "ScopeExited", &tables, &[], pre),
        setup_snap
    );
    run_until_ip(&mut vm, ips.collect, "disabled Collect");
    let packed = read_packed_roots(&mut vm, &tables);
    assert_eq!(
        observe(
            &mut vm,
            "disabled",
            "Collect",
            &tables,
            &packed,
            Point {
                packed_roots: 3,
                ..pre
            },
        ),
        setup_snap
    );

    // The collect host call runs with the collector disabled: nothing is collected.
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.published_released);
    assert_eq!(
        observe(&mut vm, "disabled", "PublishedReleased", &tables, &[], pre),
        setup_snap
    );

    // RefillWrite entry: no collection, no gap, `weak[1]` is still the live orphan.
    run_until_ip(&mut vm, ips.refill_write, "disabled RefillWrite");
    let tail = host_call_stack_tail(&vm, SET_EDGE_HOST, 3).to_vec();
    same_carrier(&tail[0], &tables.weak.value);
    assert_eq!(tail[1], Value::Float(1.0));
    let fresh = Issued::read(&mut vm, tail[2].clone());
    inspect(&mut vm, |heap| {
        let weak1 = heap.number_value(tables.weak.table, 1.0).unwrap();
        same_carrier(&weak1, &tables.orphan.value);
        assert_eq!(heap.number_cursor_gap(tables.weak.table, 1.0), None);
    });
    let entry = observe(
        &mut vm,
        "disabled",
        "RefillWrite",
        &tables,
        &[],
        Point {
            live_nodes: 6,
            live_edges: 6,
            edge_slots: 6,
            ..pre
        },
    );
    assert_eq!(
        (entry.0.live_edges, entry.0.edge_slots),
        (6, 6),
        "disabled write entry live/occupied must be (6,6)"
    );
    println!(
        "disabled_lane entry gap=None weak1=orphan live/occupied=({},{}) live_nodes={}",
        entry.0.live_edges, entry.0.edge_slots, entry.0.live_nodes
    );

    // The commit is a live overwrite: `(false,false)`, no `(true,false)` transfer.
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.refill_scope_exited);
    inspect(&mut vm, |heap| {
        let weak1 = heap.number_value(tables.weak.table, 1.0).unwrap();
        same_carrier(&weak1, &fresh.value);
        assert_eq!(heap.number_cursor_gap(tables.weak.table, 1.0), None);
    });
    let committed_point = Point {
        live_nodes: 6,
        live_edges: 6,
        edge_slots: 6,
        ..pre
    };
    let committed = observe(
        &mut vm,
        "disabled",
        "RefillScopeExited",
        &tables,
        &[],
        committed_point,
    );
    assert_eq!(
        committed.0.live_edges, entry.0.live_edges,
        "live_edge_count stays 6"
    );
    assert_eq!(
        committed.0.edge_slots, entry.0.edge_slots,
        "occupied stays 6"
    );
    assert_eq!(
        (committed.0.live_edges, committed.0.edge_slots),
        (6, 6),
        "disabled commit must stay at live/occupied (6,6)"
    );
    assert_eq!((committed.1, committed.2), (entry.1, entry.2));

    // Same read sites, same end-to-end scalar: both lanes halt at 2.0.
    run_until_ip(&mut vm, ips.weak_read, "disabled WeakRead");
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    same_carrier(vm.stack().last().unwrap(), &fresh.value);
    run_until_ip(&mut vm, ips.strong_read, "disabled StrongRead");
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    same_carrier(vm.stack().last().unwrap(), &tables.held.value);
    run_to_halt(&mut vm, "Halt");
    assert_eq!(vm.stack(), &[Value::Float(2.0)]);
    assert_eq!(
        observe(&mut vm, "disabled", "Halt", &tables, &[], committed_point),
        committed
    );
    tables.orphan.assert_live(&mut vm);
    println!(
        "control_two disabled weak1=fresh live_edge_count={} occupied={} gap=None (no gap, no (true->false) transfer)",
        committed.0.live_edges, committed.0.edge_slots
    );
}

#[test]
fn refill_reuses_the_cursor_gap_record() {
    let program = roundtrip(&compile(&fixture("refill")));
    let ips = observation_ips(&program);
    print_ip_trace(&program, &ips);
    let (_, weak_slot) = decoded_read_owner_load(&program, ips.weak_read);
    let (_, strong_slot) = decoded_read_owner_load(&program, ips.strong_read);

    // Main lane: the recorded gap index survives the commit as a live value.
    let mut vm = production_vm(program.clone(), Collection::Enabled);
    run_until_ip(&mut vm, ips.setup, "reuse Setup");
    let tables = Tables::read_at_setup(&mut vm, weak_slot, strong_slot);
    run_until_ip(&mut vm, ips.refill_write, "reuse RefillWrite");
    let tail = host_call_stack_tail(&vm, SET_EDGE_HOST, 3).to_vec();
    same_carrier(&tail[0], &tables.weak.value);
    assert_eq!(tail[1], Value::Float(1.0));
    let fresh = Issued::read(&mut vm, tail[2].clone());
    let (record, generation) = inspect(&mut vm, |heap| {
        let (live, occupied) = (heap.stats().live_edges, heap.stats().edge_slots);
        let gap = heap
            .number_cursor_gap(tables.weak.table, 1.0)
            .expect("weak[1] gap");
        ((gap, live, occupied), tables.weak.table.generation())
    });
    let ((gap_index, gap_generation), live_before, occupied_before) = record;
    assert_eq!(
        (gap_index, gap_generation),
        (2, 1),
        "the recorded weak[1] gap is edge record 2 in owner generation 1"
    );
    assert_eq!(
        gap_generation, generation,
        "the gap's generation is the owner's"
    );
    // Below the limit a miss must insert a new record, and `insert_edge_with_room`
    // always raises `occupied_edges` by one, so an unchanged `occupied` with a
    // higher `live_edge_count` can only come from `replace_edge_value` on the
    // record that already held key `1.0` — the one just recorded.
    assert_eq!(
        (live_before, occupied_before),
        (4, 5),
        "entry 4 live / 5 occupied"
    );
    assert_eq!(
        inspect(&mut vm, |heap| heap.number_value(tables.weak.table, 1.0)),
        Ok(Value::Null)
    );
    assert_eq!(
        inspect(&mut vm, |heap| heap
            .next_guest(tables.weak.table, &Value::Null)),
        Ok(None),
        "the only weak record is a gap, so no valued entry is reachable yet"
    );

    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    let after = inspect(&mut vm, |heap| {
        let weak1 = heap.number_value(tables.weak.table, 1.0).unwrap();
        let gap = heap.number_cursor_gap(tables.weak.table, 1.0);
        let entries: Vec<(Value, Value)> = {
            let mut out = Vec::new();
            let mut cursor = Value::Null;
            while let Some((key, value)) = heap.next_guest(tables.weak.table, &cursor).unwrap() {
                out.push((key.clone(), value.clone()));
                cursor = key;
            }
            out
        };
        let (live, occupied) = (heap.stats().live_edges, heap.stats().edge_slots);
        let generation_now = heap.slot_generation(tables.weak.table.slot()).unwrap();
        (weak1, gap, entries, live, occupied, generation_now)
    });
    let (weak1, gap, entries, live_after, occupied_after, owner_generation) = after;
    same_carrier(&weak1, &fresh.value);
    assert_eq!(gap, None, "the recorded gap record is no longer a gap");
    assert_eq!(
        entries,
        vec![(Value::Float(1.0), fresh.value.clone())],
        "the weak chain holds exactly the one key-1.0 record and it now carries fresh"
    );
    assert_eq!(occupied_after, occupied_before, "occupied is unchanged");
    assert_eq!(live_after, live_before + 1, "the gap became a live edge");
    assert_eq!(
        owner_generation, generation,
        "the owner's generation did not change"
    );

    println!(
        "reuse_main gap_record=({gap_index},{gap_generation}) live {live_before}->{live_after} occupied {occupied_before}->{occupied_after}"
    );

    sentinel_gap_variant(&program, &ips, weak_slot, strong_slot);
}

/// The sentinel variant: a second cursor gap on a smaller owner slot, with
/// `occupied == limit` at the write, so a miss must first consume the sentinel
/// gap in `reclaim_cursor_gap`'s owner-0 forward scan. Only a `find_key` hit
/// leaves both gap identities in place.
fn sentinel_gap_variant(program: &Program, ips: &Ips, weak_slot: u8, strong_slot: u8) {
    let limits = HeapLimits {
        nodes: 7,
        edges: 7,
        ..HeapLimits::production()
    };
    let mut vm = bind_vm(program.clone(), Collection::Enabled, limits);
    // Allocated before the chunk runs, so the sentinel's owner slot is smaller
    // than `weak`'s and `reclaim_cursor_gap` reaches it first.
    let (sentinel, seed) = edit_heap(&mut vm, |heap| {
        let sentinel = heap.alloc()?;
        let seed = heap.alloc()?;
        Ok((sentinel, seed))
    });

    run_until_ip(&mut vm, ips.setup, "sentinel Setup");
    let tables = Tables::read_at_setup(&mut vm, weak_slot, strong_slot);
    assert!(
        sentinel.slot() < tables.weak.table.slot(),
        "the sentinel must sit on a smaller owner slot than weak"
    );

    // Attach the sentinel to the marked root `strong` and give it its own weak
    // value edge; `seed` has no other in-edge.
    run_until_ip(&mut vm, ips.scope_exited, "sentinel ScopeExited");
    edit_heap(&mut vm, |heap| {
        heap.set_metatable(sentinel, Some(tables.mode.table))?;
        heap.set_number_edge(tables.strong.table, 2.0, sentinel)?;
        heap.set_number_edge(sentinel, 1.0, seed)
    });
    assert_eq!(
        inspect(&mut vm, |heap| heap.stats().edge_slots),
        limits.edges,
        "the staged graph fills the edge quota before the collection"
    );

    run_until_ip(&mut vm, ips.collect, "sentinel Collect");
    let packed = read_packed_roots(&mut vm, &tables);
    let collect_snap = observe(
        &mut vm,
        "sentinel",
        "Collect",
        &tables,
        &packed,
        Point {
            live_nodes: 7,
            live_edges: 7,
            edge_slots: 7,
            packed_roots: 3,
            root_slots: 0,
            live_roots: 0,
            peak_roots: 0,
            collections: 0,
            last_marked: 0,
            weak_values_cleared: 0,
            token_closes: 0,
            weak1_gap: false,
            live_marked: false,
            orphan_alive: true,
        },
    );

    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.published_released);
    let post = Point {
        live_nodes: 5,
        live_edges: 4,
        edge_slots: 6,
        packed_roots: 0,
        root_slots: 0,
        live_roots: 0,
        peak_roots: 3,
        collections: collect_snap.0.collections + 1,
        last_marked: 5,
        weak_values_cleared: collect_snap.1.weak_values_cleared + 2,
        token_closes: collect_snap.1.token_closes + 1,
        weak1_gap: true,
        live_marked: true,
        orphan_alive: false,
    };
    observe(&mut vm, "sentinel", "PublishedReleased", &tables, &[], post);
    let (sentinel_gap, weak_gap) = inspect(&mut vm, |heap| {
        (
            heap.number_cursor_gap(sentinel, 1.0).expect("sentinel gap"),
            heap.number_cursor_gap(tables.weak.table, 1.0)
                .expect("weak gap"),
        )
    });
    assert_eq!(
        sentinel_gap,
        (6, 1),
        "the sentinel's own key-1 gap is edge record 6 in its generation"
    );
    assert_eq!(
        weak_gap,
        (2, 1),
        "the weak[1] gap keeps its main-lane record identity"
    );
    assert_ne!(
        sentinel_gap.0, weak_gap.0,
        "the two gaps are distinct records"
    );
    assert!(
        inspect(&mut vm, |heap| heap.next_guest(sentinel, &Value::Null)) == Ok(None),
        "sentinel holds only its gap"
    );

    run_until_ip(&mut vm, ips.refill_write, "sentinel RefillWrite");
    let tail = host_call_stack_tail(&vm, SET_EDGE_HOST, 3).to_vec();
    same_carrier(&tail[0], &tables.weak.value);
    assert_eq!(tail[1], Value::Float(1.0));
    let fresh = Issued::read(&mut vm, tail[2].clone());
    let entry = observe(
        &mut vm,
        "sentinel",
        "RefillWrite",
        &tables,
        &[],
        Point {
            live_nodes: 6,
            live_edges: 5,
            edge_slots: 7,
            ..post
        },
    );
    assert_eq!(
        (entry.0.live_edges, entry.0.edge_slots),
        (5, 7),
        "sentinel write entry live/occupied"
    );
    assert_eq!(
        entry.0.edge_slots, limits.edges,
        "occupied == limit at the write"
    );
    assert_eq!(
        (limits.nodes, limits.edges, entry.0.edge_slots),
        (7, 7, 7),
        "entry occupied == limit == 7"
    );
    assert_eq!(
        inspect(&mut vm, |heap| heap.number_cursor_gap(sentinel, 1.0)),
        Some(sentinel_gap),
        "the sentinel gap is untouched before the write"
    );

    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    // Discriminating assertion 1: a find_key miss would have consumed the
    // sentinel gap first through `reclaim_cursor_gap`'s owner-0 forward scan.
    assert_eq!(
        inspect(&mut vm, |heap| heap.number_cursor_gap(sentinel, 1.0)),
        Some((6, 1)),
        "a miss would have consumed the sentinel gap through reclaim_cursor_gap"
    );
    assert!(
        inspect(&mut vm, |heap| heap.next_guest(sentinel, &Value::Null)) == Ok(None),
        "the sentinel chain did not change"
    );
    // Discriminating assertion 2: a miss would have left the weak[1] gap in
    // place; the hit turns that exact record into a live value.
    let weak_after = inspect(&mut vm, |heap| {
        let gap = heap.number_cursor_gap(tables.weak.table, 1.0);
        let value = heap.number_value(tables.weak.table, 1.0).unwrap();
        (gap, value)
    });
    assert_eq!(weak_after.0, None, "weak[1]'s old gap record became live");
    same_carrier(&weak_after.1, &fresh.value);
    // Invariant 1 and invariant 2: both a hit and "reclaim then insert" satisfy
    // these, so they are not part of the discriminating pair above.
    let committed = observe(
        &mut vm,
        "sentinel",
        "RefillScopeExited",
        &tables,
        &[],
        Point {
            live_nodes: 6,
            live_edges: 6,
            edge_slots: 7,
            weak1_gap: false,
            ..post
        },
    );
    assert_eq!(
        committed.0.edge_slots, 7,
        "invariant 1: occupied stays 7 == limit"
    );
    assert_eq!(
        committed.0.live_edges, 6,
        "invariant 2: the gap became a live edge, live 5 -> 6"
    );
    println!(
        "reuse_sentinel sentinel_gap=({},{})->unchanged weak_gap=({},{})->None weak1=fresh occupied=7 live=5->6",
        sentinel_gap.0, sentinel_gap.1, weak_gap.0, weak_gap.1
    );
}

#[test]
fn refill_read_uses_the_staged_owner_and_numeric_slot() {
    let program = roundtrip(&compile(&fixture("refill")));
    let ips = observation_ips(&program);
    let (_, weak_slot) = decoded_read_owner_load(&program, ips.weak_read);
    let (owner_load_ip, _) = decoded_read_owner_load(&program, ips.weak_read);
    let (_, strong_slot) = decoded_read_owner_load(&program, ips.strong_read);

    // Case A: `weak[1]` overwritten with `held` at the read point -> the read
    // returns `held`, not the staged `fresh`, and the chain still halts at 2.0.
    {
        let (mut vm, weak, _strong, held, fresh) = refilled(&program, &ips, strong_slot);
        assert_ne!(held.table, fresh.table);
        run_until_ip(&mut vm, ips.weak_read, "case A weak read");
        let tail = host_call_stack_tail(&vm, PENDING_READ_HOST, 2).to_vec();
        same_carrier(&tail[0], &weak.value);
        assert_eq!(tail[1], Value::Float(1.0));
        edit_heap(&mut vm, |heap| {
            heap.set_number_edge(weak.table, 1.0, held.table)
        });
        assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
        same_carrier(vm.stack().last().unwrap(), &held.value);
        // Both reads are `~= nil`, so a non-nil left read continues to the strong
        // read; the terminal scalar is the `2.0` branch.
        run_until_ip(&mut vm, ips.strong_read, "case A strong read");
        assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
        same_carrier(vm.stack().last().unwrap(), &held.value);
        run_to_halt(&mut vm, "case A Halt");
        assert_eq!(vm.stack(), &[Value::Float(2.0)]);
        println!("case_A weak_read_stack=held strong_read_stack=held halt=[Float(2.0)]");
    }

    // Case B: `weak[1]` cleared at the read point -> `Value::Null` -> Halt 1.0.
    {
        let (mut vm, weak, _strong, _held, _fresh) = refilled(&program, &ips, strong_slot);
        run_until_ip(&mut vm, ips.weak_read, "case B weak read");
        edit_heap(&mut vm, |heap| heap.clear_number_edge(weak.table, 1.0));
        assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
        assert_eq!(vm.stack().last(), Some(&Value::Null));
        run_to_halt_without_ip(&mut vm, ips.strong_read, "case B short circuit");
        assert_eq!(vm.stack(), &[Value::Float(1.0)]);
        println!(
            "case_B weak_read_stack=Null short_circuit=yes(strong_read_ip_not_executed) halt=[Float(1.0)]"
        );
    }

    // Case C: `fresh` moved to `weak[2]` and `weak[1]` cleared -> key 1 still nil.
    {
        let (mut vm, weak, _strong, _held, fresh) = refilled(&program, &ips, strong_slot);
        run_until_ip(&mut vm, ips.weak_read, "case C weak read");
        edit_heap(&mut vm, |heap| {
            heap.clear_number_edge(weak.table, 1.0)?;
            heap.set_number_edge(weak.table, 2.0, fresh.table)
        });
        assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
        assert_eq!(vm.stack().last(), Some(&Value::Null));
        run_to_halt(&mut vm, "case C Halt");
        assert_eq!(vm.stack(), &[Value::Float(1.0)]);
        println!("case_C weak_read_stack=Null key1_only=no halt=[Float(1.0)]");
    }

    // Case D: only the decoded read key constant is rewritten to 2.0, and `fresh`
    // is installed at `weak[2]`; the read then returns `fresh` and halts at 2.0.
    {
        let key2 = rewrite_read_key_const(&program, ips.weak_read, 2.0);
        assert_ne!(
            vm::vmbc::encode_program(&key2).unwrap(),
            vm::vmbc::encode_program(&program).unwrap()
        );
        let (mut vm, weak, _strong, _held, fresh) = refilled(&key2, &ips, strong_slot);
        run_until_ip(&mut vm, ips.weak_read, "case D weak read");
        let tail = host_call_stack_tail(&vm, PENDING_READ_HOST, 2).to_vec();
        same_carrier(&tail[0], &weak.value);
        assert_eq!(
            tail[1],
            Value::Float(2.0),
            "the key comes from the decoded operand"
        );
        edit_heap(&mut vm, |heap| {
            heap.clear_number_edge(weak.table, 1.0)?;
            heap.set_number_edge(weak.table, 2.0, fresh.table)
        });
        let schema = vm.program().host_import_schemas();
        let pending_fingerprint = schema
            .iter()
            .flatten()
            .find(|schema| schema.name.as_str() == PENDING_READ_HOST)
            .expect("pending read import")
            .fingerprint;
        assert_eq!(
            pending_fingerprint,
            host_owner::pending_table_catalog().unwrap().fingerprint(),
            "rewriting the key constant does not change the import fingerprint"
        );
        assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
        same_carrier(vm.stack().last().unwrap(), &fresh.value);
        run_to_halt(&mut vm, "case D Halt");
        assert_eq!(vm.stack(), &[Value::Float(2.0)]);
        println!("case_D weak_read_stack=fresh key_operand=Float(2.0) halt=[Float(2.0)]");
    }

    // Case E1: a reclaimed owner carrier faults the read and leaves the graph alone.
    {
        let mut vm = production_vm(program.clone(), Collection::Enabled);
        run_until_ip(&mut vm, ips.setup, "case E1 setup");
        let tables = Tables::read_at_setup(&mut vm, weak_slot, strong_slot);
        run_until_ip(&mut vm, ips.collect, "case E1 collect");
        let before_cols = snapshot(&mut vm).0.collections;
        assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
        assert_eq!(vm.ip(), ips.published_released);
        assert_eq!(snapshot(&mut vm).0.collections, before_cols + 1);
        // Before the second `do` block runs, the reclaimed slot is still free.
        tables.orphan.assert_closed(&mut vm);
        run_until_ip(&mut vm, owner_load_ip, "case E1 owner load");
        // `fresh` has taken the reclaimed slot, so only the generation moved.
        assert_ne!(
            inspect(&mut vm, |heap| heap
                .slot_generation(tables.orphan.table.slot())),
            Some(tables.orphan.table.generation())
        );
        vm.set_local(weak_slot, tables.orphan.value.clone())
            .unwrap();
        run_until_ip(&mut vm, ips.weak_read, "case E1 weak read");
        {
            let tail = host_call_stack_tail(&vm, PENDING_READ_HOST, 2);
            same_carrier(&tail[0], &tables.orphan.value);
            assert_eq!(tail[1], Value::Float(1.0));
        }
        let snap = snapshot(&mut vm);
        let err = run_to_fault(&mut vm, "case E1 weak read");
        assert!(
            err.contains("pending read owner is not a live Lua table"),
            "{err}"
        );
        assert_eq!(snapshot(&mut vm), snap);
        println!("case_E1 fault=stale_owner snapshot_unchanged=yes");
    }

    // Case E2: a non-finite numeric key faults the read and leaves the graph alone.
    for bad_key in [f64::NAN, f64::INFINITY] {
        let bad = rewrite_read_key_const(&program, ips.weak_read, bad_key);
        let mut vm = production_vm(bad, Collection::Enabled);
        run_until_ip(&mut vm, ips.weak_read, "case E2 weak read");
        let snap = snapshot(&mut vm);
        let err = run_to_fault(&mut vm, "case E2 weak read");
        assert!(
            err.contains("pending read requires a finite numeric key"),
            "{err}"
        );
        assert_eq!(snapshot(&mut vm), snap);
        println!("case_E2 fault=non_finite_key key={bad_key:?} snapshot_unchanged=yes");
    }
}

/// Run to the refill write, capture the five carriers, commit the write, and
/// leave the VM at the instruction just after it.
fn refilled(program: &Program, ips: &Ips, strong_slot: u8) -> (Vm, Issued, Issued, Issued, Issued) {
    let mut vm = production_vm(program.clone(), Collection::Enabled);
    run_until_ip(&mut vm, ips.refill_write, "stage refill");
    let tail = host_call_stack_tail(&vm, SET_EDGE_HOST, 3).to_vec();
    let weak = Issued::read(&mut vm, tail[0].clone());
    let fresh = Issued::read(&mut vm, tail[2].clone());
    let strong_val = vm.locals()[usize::from(strong_slot)].clone();
    let strong = Issued::read(&mut vm, strong_val);
    let held_val = inspect(&mut vm, |heap| {
        heap.number_value(strong.table, 1.0).unwrap()
    });
    let held = Issued::read(&mut vm, held_val);
    assert!(matches!(
        inspect(&mut vm, |heap| heap.number_value(weak.table, 1.0)),
        Ok(Value::Null)
    ));
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    inspect(&mut vm, |heap| {
        let weak1 = heap.number_value(weak.table, 1.0).unwrap();
        same_carrier(&weak1, &fresh.value);
    });
    (vm, weak, strong, held, fresh)
}

fn decoded_const_index(operands: &[u8]) -> usize {
    usize::try_from(u32::from_le_bytes([
        operands[0],
        operands[1],
        operands[2],
        operands[3],
    ]))
    .unwrap()
}
