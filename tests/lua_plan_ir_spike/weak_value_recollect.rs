//! Acceptance tests for the recollect witness: a weak-value slot cleared by a
//! real collection is re-used by the same numeric key `1`, read back, then
//! cleared again by a second real collection and read back as nil.
//!
//! Four independent exacts, each with its own observation point:
//!
//! 1. `source_cli_admits_only_the_recollect_witness` — source/lexical admission
//!    for the ten-statement shape, budget, the two collection sites, plan
//!    ledgers, catalogs, IR, decoded bytecode, CLI emit/run, the alternating
//!    spellings and the draft forgery seams.
//! 2. `real_second_collection_reclears_the_refilled_key_one` — the production
//!    owner timeline from `Setup` to `Halt`, including the second `Collect`
//!    root packet, lane A (no second collection) and the disabled-collection
//!    lane.
//! 3. `recollect_rewrites_the_same_cursor_gap_record` — the gap record identity
//!    across both clears, plus a second-key gap variant that must not be
//!    recounted by the second collection.
//! 4. `recollect_read_crosses_the_same_target_in_two_generations` — the two read
//!    generations of the same sealed target, the read arguments and the
//!    `2.0`/`1.0` branch controls.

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

const RECOLLECT_BYTES: usize = 423;
const RECOLLECT_PATH: &str = "tests/fixtures/luajit/strict-weak-value-recollect";
const REFILL_PATH: &str = "tests/fixtures/luajit/strict-weak-value-refill";
const PENDING_READ_HOST: &str = plan::pending_table_argument::PENDING_READ_HOST;
const SET_EDGE_HOST: &str = "lua_internal::set_edge";

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(RECOLLECT_PATH)
        .join(format!("{name}.lua"))
}

fn refill_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(REFILL_PATH)
        .join("refill.lua")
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

/// Hard cap for every single-step execution loop.
const STEP_LIMIT: usize = 4096;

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

fn decoded_const_index(operands: &[u8]) -> usize {
    usize::try_from(u32::from_le_bytes([
        operands[0],
        operands[1],
        operands[2],
        operands[3],
    ]))
    .unwrap()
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

/// Instruction addresses of every observation point in the recollect program.
struct Ips {
    setup: usize,
    scope_exited: usize,
    collect1: usize,
    published_released1: usize,
    refill_write: usize,
    refill_scope_exited: usize,
    collect2: usize,
    published_released2: usize,
    weak_read: usize,
    strong_read: usize,
    return_scalar: usize,
}

fn recollect_ips(program: &Program) -> Ips {
    let set_edge_ips = decoded_call_ips(program, SET_EDGE_HOST, 3);
    let collect_ips = decoded_call_ips(program, "lua_internal::collect", 1);
    let read_ips = decoded_call_ips(program, PENDING_READ_HOST, 2);
    let ret_ips = decoded_call_ips(program, "lua_internal::return_scalar", 1);
    assert_eq!(
        (set_edge_ips.len(), collect_ips.len(), read_ips.len()),
        (7, 2, 2),
        "seven set_edge calls, two collects and two reads"
    );
    assert_eq!(ret_ips.len(), 1);
    let ops = decode_vmbc(&program.code);
    let pos_of = |ip: usize| {
        ops.iter()
            .position(|(candidate, op, _)| *candidate == ip && *op == OpCode::Call)
            .unwrap_or_else(|| panic!("missing call at {ip}"))
    };
    let fifth_edge_pos = pos_of(set_edge_ips[4]);
    let refill_write_pos = pos_of(set_edge_ips[6]);
    let first_collect_pos = pos_of(collect_ips[0]);
    let second_collect_pos = pos_of(collect_ips[1]);
    let ips = Ips {
        setup: ops[fifth_edge_pos + 1].0,
        scope_exited: ops[fifth_edge_pos + 2].0,
        collect1: collect_ips[0],
        published_released1: ops[first_collect_pos + 1].0,
        refill_write: set_edge_ips[6],
        refill_scope_exited: ops[refill_write_pos + 1].0,
        collect2: collect_ips[1],
        published_released2: ops[second_collect_pos + 1].0,
        weak_read: read_ips[0],
        strong_read: read_ips[1],
        return_scalar: ret_ips[0],
    };
    assert!(
        ips.setup < ips.scope_exited
            && ips.scope_exited < ips.collect1
            && ips.collect1 < ips.published_released1
            && ips.published_released1 < ips.refill_write
            && ips.refill_write < ips.refill_scope_exited
            && ips.refill_scope_exited < ips.collect2
            && ips.collect2 < ips.published_released2
            && ips.published_released2 < ips.weak_read
            && ips.weak_read < ips.strong_read
            && ips.strong_read < ips.return_scalar
    );
    ips
}

/// Assert and print the decoded addresses of the recollect program: both
/// `collect` call points and root-packet points, both `read_pending_table`
/// call points with their owner/key loads, every `set_edge` point and the
/// single `return_scalar`.
fn assert_recollect_ip_trace(program: &Program, ips: &Ips) {
    let ops = decode_vmbc(&program.code);
    let pos_of = |call_ip: usize| {
        ops.iter()
            .position(|(ip, op, _)| *ip == call_ip && *op == OpCode::Call)
            .unwrap_or_else(|| panic!("missing call at {call_ip}"))
    };
    let set_edge_ips = decoded_call_ips(program, SET_EDGE_HOST, 3);
    let collect_ips = decoded_call_ips(program, "lua_internal::collect", 1);
    let read_ips = decoded_call_ips(program, PENDING_READ_HOST, 2);
    let ret_ips = decoded_call_ips(program, "lua_internal::return_scalar", 1);
    assert_eq!(
        (
            ips.setup,
            ips.scope_exited,
            ips.collect1,
            ips.published_released1,
            ips.refill_write,
            ips.refill_scope_exited,
            ips.collect2,
            ips.published_released2,
            ips.weak_read,
            ips.strong_read,
            ips.return_scalar
        ),
        (158, 160, 196, 200, 246, 250, 288, 292, 315, 338, 379),
        "main lane station addresses"
    );
    assert_eq!(collect_ips, vec![196, 288], "two collect call ips");
    assert_eq!(set_edge_ips, vec![30, 75, 97, 132, 154, 224, 246]);
    assert_eq!(read_ips, vec![315, 338], "two read call ips");
    assert_eq!(ret_ips, vec![379]);
    let mut packet_points = Vec::new();
    for (label, call_ip, array_new, pushes) in [
        ("collect1", collect_ips[0], 174usize, [180usize, 186, 192]),
        ("collect2", collect_ips[1], 266usize, [272usize, 278, 284]),
    ] {
        let p = pos_of(call_ip);
        assert_eq!(
            (ops[p - 7].0, ops[p - 5].0, ops[p - 3].0, ops[p - 1].0),
            (array_new, pushes[0], pushes[1], pushes[2]),
            "{label}: array_new and three array_push calls"
        );
        packet_points.push((label, array_new, pushes, call_ip));
    }
    let mut read_points = Vec::new();
    for (label, call_ip, owner, key, post) in [
        ("read1", read_ips[0], 308usize, 310usize, 319usize),
        ("read2", read_ips[1], 331usize, 333usize, 342usize),
    ] {
        let p = pos_of(call_ip);
        assert_eq!(
            (ops[p - 2].0, ops[p - 1].0, ops[p].0, ops[p + 1].0),
            (owner, key, call_ip, post),
            "{label}: owner Ldloc, key Ldc, read call, post-call Ldc"
        );
        assert_eq!(ops[p - 2].1, OpCode::Ldloc, "{label} owner load");
        assert_eq!(ops[p - 1].1, OpCode::Ldc, "{label} key load");
        assert_eq!(decoded_const_f64(program, &ops[p - 1].2), 1.0);
        read_points.push((label, owner, key, call_ip, post));
    }
    println!(
        "main_lane ip_trace setup={} scope_exited={} collect1={} published_released1={} refill_write={} refill_scope_exited={} collect2={} published_released2={} weak_read={} strong_read={} return_scalar={}",
        ips.setup,
        ips.scope_exited,
        ips.collect1,
        ips.published_released1,
        ips.refill_write,
        ips.refill_scope_exited,
        ips.collect2,
        ips.published_released2,
        ips.weak_read,
        ips.strong_read,
        ips.return_scalar
    );
    println!("main_lane set_edge_call_ips={set_edge_ips:?}");
    for (label, array_new, pushes, collect) in &packet_points {
        println!(
            "main_lane {label} root_packet array_new={array_new} pushes={pushes:?} collect={collect}"
        );
    }
    for (label, owner, key, call, post) in &read_points {
        println!(
            "main_lane {label} owner_ldloc={owner} key_ldc={key} call={call} post_call_ldc={post}"
        );
    }
    println!("main_lane return_scalar_call={}", ret_ips[0]);
}

/// Instruction addresses of the lane A (no second collection) program.
struct RefillIps {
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

fn refill_ips(program: &Program) -> RefillIps {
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
    let pos_of = |ip: usize| {
        ops.iter()
            .position(|(candidate, op, _)| *candidate == ip && *op == OpCode::Call)
            .unwrap_or_else(|| panic!("missing call at {ip}"))
    };
    let fifth_edge_pos = pos_of(set_edge_ips[4]);
    let refill_write_pos = pos_of(set_edge_ips[6]);
    let collect_pos = pos_of(collect_ips[0]);
    let ips = RefillIps {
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

/// Assert and print lane A's decoded addresses: the first generation of the
/// same read target (`refill.lua`).
fn assert_refill_ip_trace(program: &Program, ips: &RefillIps) {
    let ops = decode_vmbc(&program.code);
    let pos_of = |call_ip: usize| {
        ops.iter()
            .position(|(ip, op, _)| *ip == call_ip && *op == OpCode::Call)
            .unwrap_or_else(|| panic!("missing call at {call_ip}"))
    };
    let set_edge_ips = decoded_call_ips(program, SET_EDGE_HOST, 3);
    let collect_ips = decoded_call_ips(program, "lua_internal::collect", 1);
    let read_ips = decoded_call_ips(program, PENDING_READ_HOST, 2);
    let ret_ips = decoded_call_ips(program, "lua_internal::return_scalar", 1);
    assert_eq!(
        (
            ips.setup,
            ips.scope_exited,
            ips.collect,
            ips.published_released,
            ips.refill_write,
            ips.refill_scope_exited,
            ips.weak_read,
            ips.strong_read,
            ips.return_scalar
        ),
        (158, 160, 196, 200, 253, 257, 280, 303, 344),
        "lane A station addresses"
    );
    assert_eq!(collect_ips, vec![196], "lane A collect call ip");
    assert_eq!(read_ips, vec![280, 303], "lane A read call ips");
    assert_eq!(ret_ips, vec![344], "lane A return_scalar ip");
    assert_eq!(
        set_edge_ips,
        vec![30, 75, 97, 132, 154, 231, 253],
        "lane A set_edge call ips"
    );
    let collect_pos = pos_of(collect_ips[0]);
    assert_eq!(
        (
            ops[collect_pos - 7].0,
            ops[collect_pos - 5].0,
            ops[collect_pos - 3].0,
            ops[collect_pos - 1].0,
        ),
        (174, 180, 186, 192),
        "lane A root packet: array_new, three pushes"
    );
    let mut read_points = Vec::new();
    for (label, call_ip, owner, key, post) in [
        ("read1", read_ips[0], 273usize, 275usize, 284usize),
        ("read2", read_ips[1], 296usize, 298usize, 307usize),
    ] {
        let p = pos_of(call_ip);
        assert_eq!(
            (ops[p - 2].0, ops[p - 1].0, ops[p].0, ops[p + 1].0),
            (owner, key, call_ip, post),
            "lane A {label}: owner Ldloc, key Ldc, read call, post-call Ldc"
        );
        assert_eq!(ops[p - 2].1, OpCode::Ldloc, "lane A {label} owner load");
        assert_eq!(ops[p - 1].1, OpCode::Ldc, "lane A {label} key load");
        assert_eq!(
            decoded_const_f64(program, &ops[p - 1].2),
            1.0,
            "lane A {label} key"
        );
        read_points.push((label, owner, key, call_ip, post));
    }
    println!(
        "laneA ip_trace setup={} scope_exited={} collect={} published_released={} refill_write={} refill_scope_exited={} weak_read={} strong_read={} return_scalar={} set_edge={set_edge_ips:?} collect_ips={collect_ips:?} read_calls={read_ips:?} ret={ret_ips:?}",
        ips.setup,
        ips.scope_exited,
        ips.collect,
        ips.published_released,
        ips.refill_write,
        ips.refill_scope_exited,
        ips.weak_read,
        ips.strong_read,
        ips.return_scalar,
    );
    println!(
        "laneA root_packet array_new={} pushes={:?} collect={}",
        ops[collect_pos - 7].0,
        [
            ops[collect_pos - 5].0,
            ops[collect_pos - 3].0,
            ops[collect_pos - 1].0
        ],
        collect_ips[0]
    );
    for (label, owner, key, call, post) in &read_points {
        println!(
            "laneA {label} owner_ldloc={owner} key_ldc={key} call={call} post_call_ldc={post}"
        );
    }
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
            (
                heap.issued_value(mode_of(heap, weak.table)).unwrap(),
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

fn mode_of(heap: &LuaHeap, weak: TableRef) -> TableRef {
    heap.metatable(weak).unwrap().expect("weak metatable")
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
            assert!(
                matches!(stored, Some(generation) if generation > issued.table.generation()),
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
    println!(
        "root_packet len=3 roots=(weak,mode,strong) ids={ids:?} ip={}",
        vm.ip()
    );
    ids
}

#[test]
fn source_cli_admits_only_the_recollect_witness() {
    let work = std::env::temp_dir().join(format!(
        "weak-value-recollect-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    fs::create_dir_all(&work).unwrap();
    let dir = FixtureDir(work);
    let output = dir.0.join("recollect.vmbc");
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
        ("recollect-no-refill", 403usize, 340u32, 402u32, 20u32),
        ("recollect-key-two", 423, 360, 422, 21),
        ("collect-step", 420, 357, 419, 21),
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

    // 2. The ten-statement shape with the V0 polarity pair is refused: the
    // pairing is bidirectional (ten statements belong to `V1` only).
    let recollect_path = fixture("recollect");
    let recollect = fs::read_to_string(&recollect_path).unwrap();
    assert_eq!(recollect.len(), RECOLLECT_BYTES);
    let v0 = recollect
        .replacen(
            ") ~= nil and rawget(strong",
            ") == nil and rawget(strong",
            1,
        )
        .replacen("nil and 2 or 1", "nil and 1 or 0", 1);
    assert_eq!(v0.len(), RECOLLECT_BYTES);
    let err = plan::seal_source(&v0, &catalog()).expect_err("ten statements with V0");
    assert_eq!(err.phase, Phase::Plan, "{err}");
    assert_eq!(
        (err.span.start, err.span.end, err.line, err.column),
        (360, 422, 21, 8)
    );
    assert_eq!(
        err.kind,
        PlanErrorKind::UnsupportedExpression {
            shape: "non-call return value",
        }
    );

    // 3. Six alternate operator spellings: `!=`, `&&`, `||` parse to the same
    // AST as `~=`, `and`, `or`, so only the raw operator gap can refuse them.
    let alt_variants = [
        (
            "ne-bang",
            recollect.replacen(
                ") ~= nil and rawget(strong",
                ") != nil and rawget(strong",
                1,
            ),
        ),
        (
            "ne-bang-second",
            recollect.replacen(") ~= nil and 2 or 1", ") != nil and 2 or 1", 1),
        ),
        (
            "and-and-first",
            recollect.replacen("nil and rawget(strong", "nil && rawget(strong", 1),
        ),
        (
            "and-and-second",
            recollect.replacen("nil and 2", "nil && 2", 1),
        ),
        ("or-or", recollect.replacen("2 or 1", "2 || 1", 1)),
        (
            "all-alternate",
            recollect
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
            RECOLLECT_BYTES,
            360u32,
            422u32,
        ),
        (alt_variants[1].0, alt_variants[1].1.as_str(), 423, 360, 422),
        (alt_variants[2].0, alt_variants[2].1.as_str(), 422, 360, 421),
        (alt_variants[3].0, alt_variants[3].1.as_str(), 422, 360, 421),
        (alt_variants[4].0, alt_variants[4].1.as_str(), 423, 360, 422),
        (alt_variants[5].0, alt_variants[5].1.as_str(), 421, 360, 420),
    ] {
        assert_eq!(source.len(), bytes, "{name}");
        assert_ne!(
            source.as_bytes(),
            recollect.as_bytes(),
            "{name} must not be the witness"
        );
        let err = plan::seal_source(source, &catalog()).expect_err(name);
        assert_eq!(err.phase, Phase::Plan, "{name}: {err}");
        assert_eq!(
            (err.span.start, err.span.end, err.line, err.column),
            (start, end, 21, 8),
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

    // 4. The lexer itself accepts these spellings (that is why the refusal
    // above must come from the seal's exact-spelling re-lex). The tiny fixtures
    // are the pinned one-line probes.
    for (name, bytes, token) in [
        ("spelling-nebang", 14usize, lexer::Tok::NeBang),
        ("spelling-andand", 14, lexer::Tok::AndAnd),
        ("spelling-oror", 16, lexer::Tok::OrOr),
    ] {
        let source = fs::read_to_string(fixture(name)).unwrap();
        assert_eq!(source.len(), bytes, "{name}");
        let tokens = lexer::lex(source.as_bytes()).expect(name).tokens;
        assert!(
            tokens.iter().any(|candidate| candidate.kind == token),
            "{name}: expected a {token:?} token"
        );
    }

    // 5. The positive witness seals and reports its real budget.
    let planned = plan::seal_source(&recollect, &catalog()).expect("recollect.lua must seal");
    let budget = planned.budget();
    assert_eq!(budget.source_bytes, RECOLLECT_BYTES as u32);
    assert_eq!(budget.blocks, 3);
    assert_eq!(budget.bindings, 6);
    assert_eq!(budget.call_sites, 5);
    assert_eq!(budget.host_calls, 19);
    assert_eq!(budget.locals, 7);
    assert_eq!(budget.instructions, 17);
    assert_eq!(budget.ast_nodes, budget.plan_nodes);

    // 6. Two collection sites, each with the exact three-element root packet
    // `{weak, mode, strong}`, but their own site and host call identities.
    let collect_sites = planned
        .sites()
        .iter()
        .filter(|site| site.decision.op() == BuiltinOp::CollectGarbageCollect)
        .collect::<Vec<_>>();
    assert_eq!(collect_sites.len(), 2, "two collection sites");
    for site in &collect_sites {
        assert_eq!(
            site.roots,
            vec![0, 1, 2],
            "roots are {{weak, mode, strong}}"
        );
        assert!(
            matches!(site.args.as_slice(), [ExprPlan::String { value, .. }] if value == "collect"),
            "every collection call carries \"collect\""
        );
    }
    assert_ne!(collect_sites[0].id, collect_sites[1].id, "distinct sites");
    assert_ne!(
        collect_sites[0].call, collect_sites[1].call,
        "distinct calls"
    );
    assert_eq!(collect_sites[0].span.start, 230);
    assert_eq!(collect_sites[0].span.end, 255);
    assert_eq!(collect_sites[1].span.start, 327);
    assert_eq!(collect_sites[1].span.end, 352);

    // 7. The refill statement stays an ordinary `SetEdge` write on `weak[1]`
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
        (376u32, 378u32, "~="),
        (383, 386, "and"),
        (405, 407, "~="),
        (412, 415, "and"),
        (418, 420, "or"),
    ];
    for (actual, (start, end, spelling)) in check.operator_spans.iter().zip(expected_ops) {
        assert_eq!((actual.start, actual.end), (start, end));
        assert_eq!(&recollect[start as usize..end as usize], spelling);
    }

    // 8. Draft forgery seam: every tampered draft must fail in Validate.
    let unit = analyzed(&recollect);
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
        plan::weak_value_entry::Forgery::DropSecondCollect,
        plan::weak_value_entry::Forgery::SwapSecondCollectOp,
        plan::weak_value_entry::Forgery::MoveSecondCollectBeforeRefill,
    ] {
        let err = plan::weak_value_entry::seal_with_forgery(&unit, &catalog(), profile(), forgery)
            .expect_err(&format!("forgery {forgery:?} must be rejected"));
        assert_eq!(err.phase, Phase::Validate, "{forgery:?}: {err}");
    }

    // 9. Catalog identities: the recollect shape reuses both existing leaves
    // unchanged.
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

    // 10. IR: both comparisons are non-nil, so both read checks render as
    // `Not(Eq)` and the terminal keeps the `2.0`/`1.0` polarity pair.
    let ir = STRICT_LUA_PLUGIN.parse_source(&recollect).unwrap();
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

    // 11. CLI emit must produce exactly the in-process bytes, and the CLI run
    // must halt at 1.0.
    let program = compile(&recollect_path);
    let encoded = vm::vmbc::encode_program(&program).unwrap();
    if output.exists() {
        fs::remove_file(&output).unwrap();
    }
    let emitted = cli_emit(&recollect_path);
    assert!(
        emitted.status.success(),
        "{}",
        String::from_utf8_lossy(&emitted.stderr)
    );
    assert!(emitted.stderr.is_empty());
    assert_eq!(fs::read(&output).unwrap(), encoded);

    let run_out = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(&recollect_path)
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
        "vm halted\nstack: [Float(1.0)]\n"
    );

    // 12. Prefix control: the same ten statements with `return 2` still emit
    // and run exactly as on the parent, because it is not the sealed witness.
    let return_two_path = fixture("recollect-return-2");
    let return_two = fs::read_to_string(&return_two_path).unwrap();
    assert_eq!(return_two.len(), 362);
    if output.exists() {
        fs::remove_file(&output).unwrap();
    }
    let emitted = cli_emit(&return_two_path);
    assert!(
        emitted.status.success(),
        "{}",
        String::from_utf8_lossy(&emitted.stderr)
    );
    assert!(emitted.stderr.is_empty());
    let run_out = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(&return_two_path)
        .output()
        .unwrap();
    assert!(run_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run_out.stdout),
        "vm halted\nstack: [Float(2.0)]\n"
    );

    // 13. Decoded bytecode: 7 set_edge, 2 collects with their own packed root
    // packets, 2 reads, one short-circuit Brfalse and the 2.0/1.0 merge.
    let decoded = roundtrip(&program);
    let set_edge_ips = decoded_call_ips(&decoded, SET_EDGE_HOST, 3);
    let collect_ips = decoded_call_ips(&decoded, "lua_internal::collect", 1);
    let read_ips = decoded_call_ips(&decoded, PENDING_READ_HOST, 2);
    let ret_ips = decoded_call_ips(&decoded, "lua_internal::return_scalar", 1);
    assert_eq!(
        (
            set_edge_ips.len(),
            collect_ips.len(),
            read_ips.len(),
            ret_ips.len()
        ),
        (7, 2, 2, 1)
    );
    assert_ne!(collect_ips[0], collect_ips[1], "two distinct collect sites");
    let ops = decode_vmbc(&decoded.code);
    let pos_of = |op_ips: usize| {
        ops.iter()
            .position(|(ip, op, _)| *ip == op_ips && *op == OpCode::Call)
            .unwrap_or_else(|| panic!("missing call at {op_ips}"))
    };
    for collect_ip in &collect_ips {
        let collect_pos = pos_of(*collect_ip);
        // `array_new/0 ; ldloc 0 ; array_push/2 ; ldloc 1 ; array_push/2 ;
        // ldloc 2 ; array_push/2 ; collect/1` is the exact three-element
        // packet; `fresh` never enters it.
        assert!(collect_pos >= 7, "root packet precedes the collect call");
        assert_eq!(ops[collect_pos - 1].1, OpCode::Call);
        assert_eq!(ops[collect_pos - 1].2[2], 2, "array_push argc");
        assert_eq!(ops[collect_pos - 2].1, OpCode::Ldloc);
        assert_eq!(ops[collect_pos - 2].2[0], 2, "third root is `strong`");
        assert_eq!(ops[collect_pos - 3].1, OpCode::Call);
        assert_eq!(ops[collect_pos - 4].1, OpCode::Ldloc);
        assert_eq!(ops[collect_pos - 4].2[0], 1, "second root is `mode`");
        assert_eq!(ops[collect_pos - 5].1, OpCode::Call);
        assert_eq!(ops[collect_pos - 6].1, OpCode::Ldloc);
        assert_eq!(ops[collect_pos - 6].2[0], 0, "first root is `weak`");
        assert_eq!(ops[collect_pos - 7].1, OpCode::Call);
        assert_eq!(ops[collect_pos - 7].2[2], 0, "array_new argc");
    }
    let refill_write_pos = pos_of(set_edge_ips[6]);
    for pos in [pos_of(set_edge_ips[2]), refill_write_pos] {
        assert_eq!(ops[pos - 3].1, OpCode::Ldloc, "owner load before set_edge");
        assert_eq!(ops[pos - 2].1, OpCode::Ldc, "key load before set_edge");
        assert_eq!(decoded_const_f64(&decoded, &ops[pos - 2].2), 1.0);
        assert_eq!(ops[pos - 1].1, OpCode::Ldloc, "value load before set_edge");
    }
    assert_eq!(
        ops[pos_of(set_edge_ips[2]) - 3].2[0],
        ops[refill_write_pos - 3].2[0],
        "both writes target the same `weak` slot"
    );
    assert_ne!(
        ops[pos_of(set_edge_ips[2]) - 1].2[0],
        ops[refill_write_pos - 1].2[0],
        "orphan and fresh are different slots"
    );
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
    assert_eq!(
        set_edge_ips,
        vec![30, 75, 97, 132, 154, 224, 246],
        "all seven set_edge call ips"
    );
    assert_eq!(collect_ips, vec![196, 288], "two collect call ips");
    assert_eq!(read_ips, vec![315, 338], "two read_pending_table call ips");
    assert_eq!(ret_ips, vec![379], "one return_scalar call ip");
    let mut packet_points = Vec::new();
    for (label, call_ip, array_new, pushes) in [
        ("collect1", collect_ips[0], 174usize, [180usize, 186, 192]),
        ("collect2", collect_ips[1], 266usize, [272usize, 278, 284]),
    ] {
        let p = pos_of(call_ip);
        assert_eq!(
            (
                ops[p - 7].0,
                ops[p - 5].0,
                ops[p - 3].0,
                ops[p - 1].0,
                ops[p].0
            ),
            (array_new, pushes[0], pushes[1], pushes[2], call_ip),
            "{label}: array_new, three pushes and collect call"
        );
        packet_points.push((label, array_new, pushes, call_ip));
    }
    let mut read_points = Vec::new();
    for (label, call_ip, owner, key, post) in [
        ("read1", read_ips[0], 308usize, 310usize, 319usize),
        ("read2", read_ips[1], 331usize, 333usize, 342usize),
    ] {
        let p = pos_of(call_ip);
        assert_eq!(
            (ops[p - 2].0, ops[p - 1].0, ops[p].0, ops[p + 1].0),
            (owner, key, call_ip, post),
            "{label}: owner Ldloc, key Ldc, read call and post-call Ldc"
        );
        assert_eq!(ops[p - 2].1, OpCode::Ldloc, "{label} owner load");
        assert_eq!(ops[p - 1].1, OpCode::Ldc, "{label} key load");
        assert_eq!(
            decoded_const_f64(&decoded, &ops[p - 1].2),
            1.0,
            "{label} key"
        );
        read_points.push((label, owner, key, call_ip, post));
    }
    println!(
        "decoded key_ips set_edge={set_edge_ips:?} collect={collect_ips:?} read_calls={read_ips:?} return_scalar={ret_ips:?}"
    );
    for (label, array_new, pushes, collect) in packet_points {
        println!(
            "decoded {label} root_packet array_new={array_new} pushes={pushes:?} collect={collect}"
        );
    }
    for (label, owner, key, call, post) in &read_points {
        println!(
            "decoded {label} owner_ldloc={owner} key_ldc={key} call={call} post_call_ldc={post}"
        );
    }
    println!("decoded return_scalar_call={}", ret_ips[0]);
}

#[test]
fn real_second_collection_reclears_the_refilled_key_one() {
    let program = roundtrip(&compile(&fixture("recollect")));
    let ips = recollect_ips(&program);
    assert_recollect_ip_trace(&program, &ips);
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

    // Point 3: Collect1 (packed roots are exactly {weak, mode, strong}).
    run_until_ip(&mut vm, ips.collect1, "enabled Collect1");
    let packed = read_packed_roots(&mut vm, &tables);
    let collect_snap = observe(
        &mut vm,
        "enabled",
        "Collect1",
        &tables,
        &packed,
        Point {
            packed_roots: 3,
            ..pre
        },
    );

    // Point 4: PublishedReleased1 (the real collection dropped the weak value).
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.published_released1);
    let post1 = Point {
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
    let after1 = observe(
        &mut vm,
        "enabled",
        "PublishedReleased1",
        &tables,
        &[],
        post1,
    );
    assert_eq!(
        after1.2,
        collect_snap.2 - 1,
        "one table resource was closed"
    );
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
            ..post1
        },
    );
    assert_eq!(
        (entry.0.live_edges, entry.0.edge_slots),
        (4, 5),
        "write entry live/occupied must be (4,5)"
    );
    assert_eq!(entry.2, after1.2 + 1, "fresh added one table resource");
    println!(
        "recollect_main entry_tail=(weak,Float(1.0),fresh) entry_gap={:?} live/occupied=({},{}) live_nodes={}",
        gap_at_entry, entry.0.live_edges, entry.0.edge_slots, entry.0.live_nodes
    );

    // Point 5b: the commit re-instates the value of the same keyed record.
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.refill_scope_exited);
    let gap_committed = inspect(&mut vm, |heap| {
        let weak1 = heap.number_value(tables.weak.table, 1.0).unwrap();
        same_carrier(&weak1, &fresh.value);
        let gap = heap.number_cursor_gap(tables.weak.table, 1.0);
        assert_eq!(gap, None);
        assert_eq!(
            heap.named_value(fresh.table, "self"),
            Ok(fresh.value.clone())
        );
        gap
    });
    assert_eq!(gap_committed, None, "the write closes the recorded gap");
    let committed_point = Point {
        live_nodes: 5,
        live_edges: 5,
        edge_slots: 5,
        weak1_gap: false,
        ..post1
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

    // Point 6: Collect2 entry. `fresh` expired with its `do` block, so the
    // second packet is again exactly {weak, mode, strong}; the heap-level value
    // of weak[1] is still the fresh carrier (the 2.0-generation evidence).
    run_until_ip(&mut vm, ips.collect2, "enabled Collect2");
    let packed2 = read_packed_roots(&mut vm, &tables);
    for root in [&tables.weak.value, &tables.mode.value, &tables.strong.value] {
        assert!(!matches!(
            (root, &fresh.value),
            (Value::Array(a), Value::Array(b)) if Arc::ptr_eq(a, b)
        ));
    }
    println!(
        "main_lane Collect2 root_packet len={} roots=(weak,mode,strong) fresh_excluded=true",
        packed2.len()
    );
    assert_eq!(packed2.len(), 3);
    inspect(&mut vm, |heap| {
        let weak1 = heap.number_value(tables.weak.table, 1.0).unwrap();
        same_carrier(&weak1, &fresh.value);
        assert_eq!(heap.number_cursor_gap(tables.weak.table, 1.0), None);
    });
    fresh.assert_live(&mut vm);
    let at_collect2 = observe(
        &mut vm,
        "enabled",
        "Collect2",
        &tables,
        &packed2,
        Point {
            packed_roots: 3,
            ..committed_point
        },
    );
    assert_eq!(
        (at_collect2.0, at_collect2.1),
        (committed.0, committed.1),
        "the second collect entry is the refill commit state plus the packet"
    );

    // Point 7: PublishedReleased2 — the second collection clears weak[1] again
    // at the same record index and generation.
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.published_released2);
    let post2 = Point {
        live_nodes: 4,
        live_edges: 3,
        edge_slots: 4,
        collections: at_collect2.0.collections + 1,
        weak_values_cleared: at_collect2.1.weak_values_cleared + 1,
        token_closes: at_collect2.1.token_closes + 1,
        last_marked: 4,
        weak1_gap: true,
        live_marked: true,
        orphan_alive: false,
        ..committed_point
    };
    let after2 = observe(
        &mut vm,
        "enabled",
        "PublishedReleased2",
        &tables,
        &[],
        post2,
    );
    assert_eq!(
        after2.2,
        committed.2 - 1,
        "one more table resource was closed"
    );
    let gap_second = inspect(&mut vm, |heap| {
        assert_eq!(heap.number_value(tables.weak.table, 1.0), Ok(Value::Null));
        let gap = heap.number_cursor_gap(tables.weak.table, 1.0);
        assert_eq!(
            gap,
            Some((2, tables.weak.table.generation())),
            "the second clear rewrites the same record index and owner generation"
        );
        gap
    });
    assert_eq!(
        gap_second,
        Some((2, tables.weak.table.generation())),
        "the second clear recreates the same gap record"
    );
    fresh.assert_closed(&mut vm);
    tables.weak.assert_live(&mut vm);
    tables.mode.assert_live(&mut vm);
    tables.strong.assert_live(&mut vm);
    tables.held.assert_live(&mut vm);
    println!(
        "recollect_main second_clear gap=Some((2,{})) collections={} weak_cleared={} token_closes={} live/occupied=({},{})",
        tables.weak.table.generation(),
        after2.0.collections,
        after2.1.weak_values_cleared,
        after2.1.token_closes,
        after2.0.live_edges,
        after2.0.edge_slots
    );

    // Point 8: WeakRead returns Null and the strong read is short-circuited.
    run_until_ip(&mut vm, ips.weak_read, "enabled WeakRead");
    let left = host_call_stack_tail(&vm, PENDING_READ_HOST, 2).to_vec();
    same_carrier(&left[0], &tables.weak.value);
    assert_eq!(left[1], Value::Float(1.0));
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.stack().last(), Some(&Value::Null));
    assert_eq!(
        observe(&mut vm, "enabled", "WeakRead", &tables, &[], post2),
        after2
    );

    // Point 9: Halt at [Float(1.0)]; the strong read IP is never executed.
    run_to_halt_without_ip(&mut vm, ips.strong_read, "enabled Halt");
    assert_eq!(vm.stack(), &[Value::Float(1.0)]);
    assert_eq!(
        observe(&mut vm, "enabled", "Halt", &tables, &[], post2),
        after2
    );
    println!(
        "main_lane laneB_read=Null halt={:?} strong_read_executed=false",
        vm.stack()
    );

    // Consolidated timeline: the printed sequences are exactly the values
    // asserted at the individual observation points.
    let collections_seq = [
        collect_snap.0.collections,
        after1.0.collections,
        entry.0.collections,
        at_collect2.0.collections,
        after2.0.collections,
    ];
    assert_eq!(
        collections_seq,
        [0, 1, 1, 1, 2],
        "collections 0->1->1->1->2"
    );
    assert_eq!(committed.0.collections, entry.0.collections);
    let cleared_seq = [
        setup_snap.1.weak_values_cleared,
        after1.1.weak_values_cleared,
        after2.1.weak_values_cleared,
    ];
    assert_eq!(cleared_seq, [0, 1, 2], "weak_values_cleared 0->1->2");
    let occupancy_seq = [
        (
            setup_snap.0.live_edges,
            setup_snap.0.edge_slots,
            setup_snap.0.live_nodes,
        ),
        (
            after1.0.live_edges,
            after1.0.edge_slots,
            after1.0.live_nodes,
        ),
        (entry.0.live_edges, entry.0.edge_slots, entry.0.live_nodes),
        (
            committed.0.live_edges,
            committed.0.edge_slots,
            committed.0.live_nodes,
        ),
        (
            after2.0.live_edges,
            after2.0.edge_slots,
            after2.0.live_nodes,
        ),
    ];
    assert_eq!(
        occupancy_seq,
        [(5, 5, 5), (3, 4, 4), (4, 5, 5), (5, 5, 5), (3, 4, 4)],
        "live/occupied/live_nodes: setup -> first clear -> write entry -> write commit -> second clear"
    );
    assert_eq!(
        (gap_at_entry, gap_committed, gap_second),
        (
            Some((2, tables.weak.table.generation())),
            None,
            Some((2, tables.weak.table.generation())),
        ),
        "gap (2,1) -> None -> (2,1)"
    );
    println!(
        "main_lane timeline collections={collections_seq:?} weak_values_cleared={cleared_seq:?} live/occupied/live_nodes={occupancy_seq:?} gap={gap_at_entry:?}->{gap_committed:?}->{gap_second:?}",
    );

    lane_a_no_second_collect(pre);
    disabled_lane(program, &ips, weak_slot, strong_slot, pre);
}

/// Control one: the same read target in its first generation. `refill.lua` has
/// no second collection, so the read returns the refilled carrier and halts at
/// 2.0; the strong-table staged writeback is exercised on this lane only.
fn lane_a_no_second_collect(pre: Point) {
    let program = roundtrip(&compile(&refill_fixture()));
    let ips = refill_ips(&program);
    let (_, weak_slot) = decoded_read_owner_load(&program, ips.weak_read);
    let (_, strong_slot) = decoded_read_owner_load(&program, ips.strong_read);
    let mut vm = production_vm(program.clone(), Collection::Enabled);
    run_until_ip(&mut vm, ips.setup, "laneA Setup");
    let tables = Tables::read_at_setup(&mut vm, weak_slot, strong_slot);
    assert_refill_ip_trace(&program, &ips);
    observe(&mut vm, "laneA", "Setup", &tables, &[], pre);
    run_until_ip(&mut vm, ips.refill_scope_exited, "laneA refill committed");
    let fresh_val = inspect(&mut vm, |heap| {
        heap.number_value(tables.weak.table, 1.0).unwrap()
    });
    let fresh = Issued::read(&mut vm, fresh_val);
    assert_eq!(vm.ip(), ips.refill_scope_exited);
    run_until_ip(&mut vm, ips.weak_read, "laneA WeakRead");
    let tail = host_call_stack_tail(&vm, PENDING_READ_HOST, 2).to_vec();
    same_carrier(&tail[0], &tables.weak.value);
    assert_eq!(tail[1], Value::Float(1.0));
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    same_carrier(vm.stack().last().unwrap(), &fresh.value);
    run_to_halt(&mut vm, "laneA Halt");
    assert_eq!(vm.stack(), &[Value::Float(2.0)]);

    // Strong-table control: overwrite strong[1] with another live carrier at
    // the strong-read IP; the read must return the new carrier and the edge
    // accounting must not move.
    let mut vm = production_vm(program.clone(), Collection::Enabled);
    run_until_ip(&mut vm, ips.refill_scope_exited, "control refill committed");
    let strong_val = vm.locals()[usize::from(strong_slot)].clone();
    let strong = Issued::read(&mut vm, strong_val);
    let held_val = inspect(&mut vm, |heap| {
        heap.number_value(strong.table, 1.0).unwrap()
    });
    let held = Issued::read(&mut vm, held_val);
    run_until_ip(&mut vm, ips.strong_read, "control StrongRead");
    let before = snapshot(&mut vm);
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
        (5, 5, 5),
        "strong control is a 5-live / 5-occupied overwrite, no gap accounting"
    );
    assert_eq!((staged.1, staged.2), (before.1, before.2));
    inspect(&mut vm, |heap| {
        assert_eq!(heap.number_cursor_gap(strong.table, 1.0), None);
        let stored = heap.number_value(strong.table, 1.0).unwrap();
        same_carrier(&stored, &strong.value);
    });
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
    assert_eq!(snapshot(&mut vm), staged);
    run_to_halt(&mut vm, "control Halt");
    assert_eq!(vm.stack(), &[Value::Float(2.0)]);
    println!(
        "lane_A halt=[Float(2.0)] strong_control live/occupied=({},{}) gap=None",
        staged.0.live_edges, staged.0.edge_slots
    );
}

/// Control two: the same recollect source under a disabled collector. Neither
/// collection runs, `weak[1]` stays the live `orphan` until the refill, and both
/// lanes end at `[Float(2.0)]` because the value was never cleared.
fn disabled_lane(program: Program, ips: &Ips, weak_slot: u8, strong_slot: u8, pre: Point) {
    let mut vm = bind_vm(program, Collection::Disabled, HeapLimits::production());
    run_until_ip(&mut vm, ips.setup, "disabled Setup");
    let tables = Tables::read_at_setup(&mut vm, weak_slot, strong_slot);
    let setup_snap = observe(&mut vm, "disabled", "Setup", &tables, &[], pre);
    run_until_ip(&mut vm, ips.scope_exited, "disabled ScopeExited");
    assert_eq!(
        observe(&mut vm, "disabled", "ScopeExited", &tables, &[], pre),
        setup_snap
    );
    run_until_ip(&mut vm, ips.collect1, "disabled Collect1");
    let packed = read_packed_roots(&mut vm, &tables);
    assert_eq!(
        observe(
            &mut vm,
            "disabled",
            "Collect1",
            &tables,
            &packed,
            Point {
                packed_roots: 3,
                ..pre
            },
        ),
        setup_snap
    );

    // The first collect host call runs with the collector disabled.
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.published_released1);
    assert_eq!(
        observe(&mut vm, "disabled", "PublishedReleased1", &tables, &[], pre),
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
        (committed.0.live_edges, committed.0.edge_slots),
        (6, 6),
        "disabled commit must stay at live/occupied (6,6)"
    );
    assert_eq!((committed.1, committed.2), (entry.1, entry.2));

    // The disabled second collect changes nothing at all.
    run_until_ip(&mut vm, ips.collect2, "disabled Collect2");
    let packed2 = read_packed_roots(&mut vm, &tables);
    assert_eq!(
        observe(
            &mut vm,
            "disabled",
            "Collect2",
            &tables,
            &packed2,
            Point {
                packed_roots: 3,
                ..committed_point
            },
        ),
        committed
    );
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.published_released2);
    assert_eq!(
        observe(
            &mut vm,
            "disabled",
            "PublishedReleased2",
            &tables,
            &[],
            committed_point
        ),
        committed
    );
    inspect(&mut vm, |heap| {
        let weak1 = heap.number_value(tables.weak.table, 1.0).unwrap();
        same_carrier(&weak1, &fresh.value);
        assert_eq!(heap.number_cursor_gap(tables.weak.table, 1.0), None);
    });

    // Both reads see values; the end-to-end scalar is 2.0 on this lane.
    run_until_ip(&mut vm, ips.weak_read, "disabled WeakRead");
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    same_carrier(vm.stack().last().unwrap(), &fresh.value);
    run_until_ip(&mut vm, ips.strong_read, "disabled StrongRead");
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    same_carrier(vm.stack().last().unwrap(), &tables.held.value);
    run_to_halt(&mut vm, "disabled Halt");
    assert_eq!(vm.stack(), &[Value::Float(2.0)]);
    assert_eq!(
        observe(&mut vm, "disabled", "Halt", &tables, &[], committed_point),
        committed
    );
    tables.orphan.assert_live(&mut vm);
    println!("disabled weak1=fresh live_edge_count=6 occupied=6 gap=None halt=[Float(2.0)]");
}

#[test]
fn recollect_rewrites_the_same_cursor_gap_record() {
    let program = roundtrip(&compile(&fixture("recollect")));
    let ips = recollect_ips(&program);
    let (_, weak_slot) = decoded_read_owner_load(&program, ips.weak_read);
    let (_, strong_slot) = decoded_read_owner_load(&program, ips.strong_read);

    // Main lane: the recorded gap index survives the refill and the second
    // clear as the same (index, owner generation).
    let mut vm = production_vm(program.clone(), Collection::Enabled);
    run_until_ip(&mut vm, ips.setup, "reuse Setup");
    let tables = Tables::read_at_setup(&mut vm, weak_slot, strong_slot);
    run_until_ip(&mut vm, ips.collect1, "reuse Collect1");
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.published_released1);
    let gap_first = inspect(&mut vm, |heap| {
        heap.number_cursor_gap(tables.weak.table, 1.0)
            .expect("weak[1] gap after the first clear")
    });
    assert_eq!(
        gap_first,
        (2, tables.weak.table.generation()),
        "the first clear records edge record 2 in the owner's generation"
    );
    assert_eq!(
        inspect(&mut vm, |heap| heap.number_value(tables.weak.table, 1.0)),
        Ok(Value::Null)
    );

    run_until_ip(&mut vm, ips.refill_write, "reuse RefillWrite");
    let tail = host_call_stack_tail(&vm, SET_EDGE_HOST, 3).to_vec();
    same_carrier(&tail[0], &tables.weak.value);
    assert_eq!(tail[1], Value::Float(1.0));
    let fresh = Issued::read(&mut vm, tail[2].clone());
    assert_eq!(
        inspect(&mut vm, |heap| heap
            .number_cursor_gap(tables.weak.table, 1.0)),
        Some(gap_first),
        "the write still sees the same gap record"
    );
    assert_eq!(
        inspect(&mut vm, |heap| {
            (
                heap.stats().live_edges,
                heap.stats().edge_slots,
                heap.number_value(tables.weak.table, 1.0).unwrap(),
            )
        }),
        (4, 5, Value::Null),
        "entry is 4 live / 5 occupied with a nil key"
    );
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.refill_scope_exited);
    let reuse = inspect(&mut vm, |heap| {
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
        (weak1, gap, entries, live, occupied)
    });
    let (weak1, gap_committed, entries, live_after, occupied_after) = reuse;
    same_carrier(&weak1, &fresh.value);
    assert_eq!(gap_committed, None, "the recorded gap record became live");
    assert_eq!(
        entries,
        vec![(Value::Float(1.0), fresh.value.clone())],
        "the weak chain holds exactly the one key-1.0 record and it now carries fresh"
    );
    assert_eq!(occupied_after, 5, "occupied is unchanged");
    assert_eq!(live_after, 5, "the gap became a live edge");

    // Second clear rewrites the same record; the index and the owner
    // generation are both unchanged.
    run_until_ip(&mut vm, ips.collect2, "reuse Collect2");
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.published_released2);
    let gap_second = inspect(&mut vm, |heap| {
        (
            heap.number_cursor_gap(tables.weak.table, 1.0)
                .expect("weak[1] gap after the second clear"),
            heap.number_value(tables.weak.table, 1.0),
            heap.next_guest(tables.weak.table, &Value::Null),
        )
    });
    assert_eq!(
        gap_second.0, gap_first,
        "the second clear rewrites the same (index, owner generation) record"
    );
    assert_eq!(gap_second.1, Ok(Value::Null));
    assert_eq!(gap_second.2, Ok(None), "the record is a gap again");
    println!(
        "reuse_main gap_record=({},{}) first->second unchanged live 4->5->3 occupied 5->5->4",
        gap_first.0, gap_first.1
    );

    second_gap_variant(&program, &ips, weak_slot, strong_slot, gap_first);
}

/// A staged second numeric-key value on the same weak table: `weak[2]` is
/// collected into a gap by the first collection, the refill write touches only
/// key `1.0`, and the second collection must not recount the already-gap key-2
/// record (the delta is exactly the refilled key-1 record).
fn second_gap_variant(
    program: &Program,
    ips: &Ips,
    weak_slot: u8,
    strong_slot: u8,
    weak1_gap_first: (u32, u32),
) {
    let mut vm = production_vm(program.clone(), Collection::Enabled);
    run_until_ip(&mut vm, ips.setup, "variant Setup");
    let tables = Tables::read_at_setup(&mut vm, weak_slot, strong_slot);
    run_until_ip(&mut vm, ips.scope_exited, "variant ScopeExited");
    let seed = edit_heap(&mut vm, |heap| heap.alloc());
    edit_heap(&mut vm, |heap| {
        heap.set_number_edge(tables.weak.table, 2.0, seed)
    });
    assert_eq!(
        inspect(&mut vm, |heap| heap.stats().edge_slots),
        6,
        "the staged key-2 record fills the sixth edge slot"
    );

    run_until_ip(&mut vm, ips.collect1, "variant Collect1");
    read_packed_roots(&mut vm, &tables);
    let cleared_before = snapshot(&mut vm).1.weak_values_cleared;
    assert_eq!(cleared_before, 0);
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.published_released1);
    let cleared_first = snapshot(&mut vm).1.weak_values_cleared;
    assert_eq!(
        cleared_first, 2,
        "the first collection clears weak[1] and weak[2]"
    );
    let (weak2_gap_first, weak1_gap_restated) = inspect(&mut vm, |heap| {
        (
            heap.number_cursor_gap(tables.weak.table, 2.0)
                .expect("weak[2] gap after the first clear"),
            heap.number_cursor_gap(tables.weak.table, 1.0)
                .expect("weak[1] gap after the first clear"),
        )
    });
    assert_eq!(weak1_gap_restated, weak1_gap_first);
    assert_eq!(
        inspect(&mut vm, |heap| heap.number_value(tables.weak.table, 2.0)),
        Ok(Value::Null)
    );
    assert!(
        inspect(&mut vm, |heap| heap
            .next_guest(tables.weak.table, &Value::Null))
            == Ok(None),
        "the weak chain holds only gaps after the first clear"
    );

    run_until_ip(&mut vm, ips.refill_write, "variant RefillWrite");
    let tail = host_call_stack_tail(&vm, SET_EDGE_HOST, 3).to_vec();
    assert_eq!(tail[1], Value::Float(1.0));
    let fresh = Issued::read(&mut vm, tail[2].clone());
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    let after_commit = snapshot(&mut vm).1.weak_values_cleared;
    assert_eq!(after_commit, cleared_first, "the refill is not a clearing");
    inspect(&mut vm, |heap| {
        let weak1 = heap.number_value(tables.weak.table, 1.0).unwrap();
        same_carrier(&weak1, &fresh.value);
    });
    assert_eq!(
        inspect(&mut vm, |heap| heap
            .number_cursor_gap(tables.weak.table, 2.0)),
        Some(weak2_gap_first),
        "the key-2 gap is untouched by the refill"
    );
    assert_eq!(
        inspect(&mut vm, |heap| heap
            .number_cursor_gap(tables.weak.table, 1.0)),
        None
    );

    run_until_ip(&mut vm, ips.collect2, "variant Collect2");
    let packed2 = read_packed_roots(&mut vm, &tables);
    assert_eq!(packed2.len(), 3);
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.published_released2);
    let cleared_second = snapshot(&mut vm).1.weak_values_cleared;
    assert_eq!(
        cleared_second,
        cleared_first + 1,
        "the second collection adds exactly the refilled key-1 record, not a key-2 recount"
    );
    assert_ne!(cleared_second, cleared_first + 2, "no double count");
    let (weak2_gap_second, weak1_gap_second) = inspect(&mut vm, |heap| {
        (
            heap.number_cursor_gap(tables.weak.table, 2.0).unwrap(),
            heap.number_cursor_gap(tables.weak.table, 1.0).unwrap(),
        )
    });
    assert_eq!(
        weak2_gap_second, weak2_gap_first,
        "the already-gap key-2 record keeps its index and generation"
    );
    assert_eq!(
        weak1_gap_second, weak1_gap_first,
        "key 1 returns to the same record index and generation"
    );
    assert_eq!(
        inspect(&mut vm, |heap| heap.number_value(tables.weak.table, 2.0)),
        Ok(Value::Null)
    );
    assert_eq!(
        inspect(&mut vm, |heap| heap.number_value(tables.weak.table, 1.0)),
        Ok(Value::Null)
    );
    println!(
        "reuse_variant weak2_gap=({},{}) unchanged weak1_gap=({},{}) unchanged cleared {}->{}",
        weak2_gap_first.0,
        weak2_gap_first.1,
        weak1_gap_first.0,
        weak1_gap_first.1,
        cleared_first,
        cleared_second
    );
}

#[test]
fn recollect_read_crosses_the_same_target_in_two_generations() {
    let recollect = fs::read_to_string(fixture("recollect")).unwrap();
    let refill = fs::read_to_string(refill_fixture()).unwrap();
    let recollect_plan = plan::seal_source(&recollect, &catalog()).expect("recollect seals");
    let refill_plan = plan::seal_source(&refill, &catalog()).expect("refill seals");
    let read_calls = |planned: &plan::PlannedUnit| {
        planned
            .calls()
            .iter()
            .filter(|call| call.target.name == PENDING_READ_HOST)
            .cloned()
            .collect::<Vec<_>>()
    };
    let recollect_reads = read_calls(&recollect_plan);
    let refill_reads = read_calls(&refill_plan);
    assert_eq!((recollect_reads.len(), refill_reads.len()), (2, 2));
    for (lane_b, lane_a) in recollect_reads.iter().zip(refill_reads.iter()) {
        assert_eq!(lane_a.target, lane_b.target, "same sealed read target");
        assert_eq!(
            lane_a.target.schema.fingerprint,
            lane_b.target.schema.fingerprint
        );
        assert_eq!(lane_a.target.params, vec![Host::Unknown, Host::Float]);
        assert_eq!(lane_a.target.return_type, Host::Unknown);
    }

    // Lane B: the sealed target returns Null after the second collection and
    // the terminal scalar is 1.0.
    let program = roundtrip(&compile(&fixture("recollect")));
    let ips = recollect_ips(&program);
    let mut vm = production_vm(program, Collection::Enabled);
    run_until_ip(&mut vm, ips.weak_read, "lane B weak read");
    let tail = host_call_stack_tail(&vm, PENDING_READ_HOST, 2).to_vec();
    let weak = Issued::read(&mut vm, tail[0].clone());
    same_carrier(&tail[0], &weak.value);
    assert_eq!(tail[1], Value::Float(1.0));
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.stack().last(), Some(&Value::Null));
    run_to_halt_without_ip(&mut vm, ips.strong_read, "lane B short circuit");
    assert_eq!(vm.stack(), &[Value::Float(1.0)]);
    println!(
        "two_generations laneB weak_read=Null halt={:?} strong_read_executed=false",
        vm.stack()
    );

    // Lane A: the same sealed target returns the refilled carrier and the
    // terminal scalar is 2.0.
    let program = roundtrip(&compile(&refill_fixture()));
    let ips_a = refill_ips(&program);
    let (_, weak_slot_a) = decoded_read_owner_load(&program, ips_a.weak_read);
    let (_, strong_slot_a) = decoded_read_owner_load(&program, ips_a.strong_read);
    let mut vm = production_vm(program.clone(), Collection::Enabled);
    run_until_ip(&mut vm, ips_a.weak_read, "lane A weak read");
    let tail = host_call_stack_tail(&vm, PENDING_READ_HOST, 2).to_vec();
    let weak = Issued::read(&mut vm, tail[0].clone());
    same_carrier(&tail[0], &weak.value);
    assert_eq!(tail[1], Value::Float(1.0));
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert!(matches!(vm.stack().last(), Some(Value::Array(_))));
    run_until_ip(&mut vm, ips_a.strong_read, "lane A strong read");
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    run_to_halt(&mut vm, "lane A Halt");
    assert_eq!(vm.stack(), &[Value::Float(2.0)]);
    println!(
        "two_generations laneA halt={:?} laneB halt=[Float(1.0)] same_read_target=true",
        vm.stack()
    );

    // Case A: lane A `weak[1]` overwritten with `held` at the read point -> the
    // read returns `held`, not the staged `fresh`, and still halts at 2.0.
    {
        let (mut vm, weak, _strong, held, fresh) = refilled(&program, &ips_a, strong_slot_a);
        assert_ne!(held.table, fresh.table);
        run_until_ip(&mut vm, ips_a.weak_read, "case A weak read");
        let tail = host_call_stack_tail(&vm, PENDING_READ_HOST, 2).to_vec();
        same_carrier(&tail[0], &weak.value);
        assert_eq!(tail[1], Value::Float(1.0));
        edit_heap(&mut vm, |heap| {
            heap.set_number_edge(weak.table, 1.0, held.table)
        });
        assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
        same_carrier(vm.stack().last().unwrap(), &held.value);
        run_until_ip(&mut vm, ips_a.strong_read, "case A strong read");
        assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
        same_carrier(vm.stack().last().unwrap(), &held.value);
        run_to_halt(&mut vm, "case A Halt");
        assert_eq!(vm.stack(), &[Value::Float(2.0)]);
        println!("case_A weak_read=held halt=[Float(2.0)]");
    }

    // Case B: lane A `weak[1]` cleared at the read point -> Null -> Halt 1.0.
    {
        let (mut vm, weak, _strong, _held, _fresh) = refilled(&program, &ips_a, strong_slot_a);
        run_until_ip(&mut vm, ips_a.weak_read, "case B weak read");
        edit_heap(&mut vm, |heap| heap.clear_number_edge(weak.table, 1.0));
        assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
        assert_eq!(vm.stack().last(), Some(&Value::Null));
        run_to_halt_without_ip(&mut vm, ips_a.strong_read, "case B short circuit");
        assert_eq!(vm.stack(), &[Value::Float(1.0)]);
        println!("case_B weak_read=Null halt=[Float(1.0)]");
    }

    // Case C: `fresh` moved to `weak[2]` and `weak[1]` cleared -> key 1 nil.
    {
        let (mut vm, weak, _strong, _held, fresh) = refilled(&program, &ips_a, strong_slot_a);
        run_until_ip(&mut vm, ips_a.weak_read, "case C weak read");
        edit_heap(&mut vm, |heap| {
            heap.clear_number_edge(weak.table, 1.0)?;
            heap.set_number_edge(weak.table, 2.0, fresh.table)
        });
        assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
        assert_eq!(vm.stack().last(), Some(&Value::Null));
        run_to_halt(&mut vm, "case C Halt");
        assert_eq!(vm.stack(), &[Value::Float(1.0)]);
        println!("case_C weak_read=Null halt=[Float(1.0)]");
    }

    // Case D: only the decoded read key constant is rewritten to 2.0, and
    // `fresh` is installed at `weak[2]`; the read returns `fresh` -> 2.0.
    {
        let key2 = rewrite_read_key_const(&program, ips_a.weak_read, 2.0);
        assert_ne!(
            vm::vmbc::encode_program(&key2).unwrap(),
            vm::vmbc::encode_program(&program).unwrap()
        );
        let (mut vm, weak, _strong, _held, fresh) = refilled(&key2, &ips_a, strong_slot_a);
        run_until_ip(&mut vm, ips_a.weak_read, "case D weak read");
        let tail = host_call_stack_tail(&vm, PENDING_READ_HOST, 2).to_vec();
        same_carrier(&tail[0], &weak.value);
        assert_eq!(
            tail[1],
            Value::Float(2.0),
            "key comes from the decoded operand"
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
        println!("case_D weak_read=fresh key=Float(2.0) halt=[Float(2.0)]");
    }

    // Case E1: a reclaimed owner carrier faults the read, graph unchanged.
    {
        let mut vm = production_vm(program.clone(), Collection::Enabled);
        run_until_ip(&mut vm, ips_a.setup, "case E1 setup");
        let tables = Tables::read_at_setup(&mut vm, weak_slot_a, strong_slot_a);
        run_until_ip(&mut vm, ips_a.collect, "case E1 collect");
        let before_cols = snapshot(&mut vm).0.collections;
        assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
        assert_eq!(vm.ip(), ips_a.published_released);
        assert_eq!(snapshot(&mut vm).0.collections, before_cols + 1);
        tables.orphan.assert_closed(&mut vm);
        let (owner_load_ip, _) = decoded_read_owner_load(&program, ips_a.weak_read);
        run_until_ip(&mut vm, owner_load_ip, "case E1 owner load");
        vm.set_local(weak_slot_a, tables.orphan.value.clone())
            .unwrap();
        run_until_ip(&mut vm, ips_a.weak_read, "case E1 weak read");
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

    // Case E2: a non-finite numeric key faults the read, graph unchanged.
    for bad_key in [f64::NAN, f64::INFINITY] {
        let bad = rewrite_read_key_const(&program, ips_a.weak_read, bad_key);
        let mut vm = production_vm(bad, Collection::Enabled);
        run_until_ip(&mut vm, ips_a.weak_read, "case E2 weak read");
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

/// Run to the refill write, capture the carriers, commit the write and leave
/// the VM at the instruction just after it (lane A only).
fn refilled(
    program: &Program,
    ips: &RefillIps,
    strong_slot: u8,
) -> (Vm, Issued, Issued, Issued, Issued) {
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
