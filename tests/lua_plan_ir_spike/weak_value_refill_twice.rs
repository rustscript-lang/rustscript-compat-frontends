//! Acceptance tests for the refill-twice witness: a weak-value key cleared by a
//! real collection is re-filled, cleared again by a second real collection, and
//! re-filled by a second write that re-uses the same cursor-gap record before
//! the terminal read.
//!
//! Four independent exacts, each with its own observation point:
//!
//! 1. `source_cli_admits_only_the_refill_twice_witness` — source/lexical
//!    admission for the eleven-statement shape, the `3 or 1` terminal pairing,
//!    budget, the two collection sites, three distinct `weak[1]` writes, plan
//!    ledgers, catalogs, IR, decoded bytecode, CLI emit/run, the alternate
//!    spellings, the nine/ten-statement `3 or 1` refusals and the draft
//!    forgery seams.
//! 2. `second_collect_clears_the_first_refill_and_the_second_write_reads_back_b`
//!    — the production owner timeline from `Setup` to `Halt`, the second
//!    `Collect` root packet, lane A (no second collection), lane R (no second
//!    write) and the disabled-collection lane.
//! 3. `refill_twice_rewrites_the_same_cursor_gap_record_twice` — the gap record
//!    identity across the three segments, plus a second-key gap variant that
//!    must not be recounted by the second collection.
//! 4. `refill_twice_reads_the_same_sealed_target_in_three_states` — the
//!    `2.0`/`1.0`/`3.0` generations of the same sealed read target, both reads
//!    executing on lane B, and the branch controls.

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

#[test]
fn weak_next_local_preserves_the_read_time_across_collection() {
    for (name, expected, collect_before_read, collections) in [
        ("local-after-collect", true, true, 1),
        ("local-before-collect", false, false, 1),
        ("local-without-collect", false, false, 0),
        ("local-strong-after-collect", false, true, 1),
    ] {
        let path = lane_fixture("tests/fixtures/luajit/strict-weak-next-local", name);
        let out = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            out.stdout,
            format!("vm halted\nstack: [Bool({expected})]\n").as_bytes()
        );
        assert!(out.stderr.is_empty());

        let program = roundtrip(&compile(&path));
        let reads = decoded_call_ips(&program, "lua_internal::next_is_empty", 1);
        let collects = if program
            .host_import_schemas()
            .iter()
            .flatten()
            .any(|schema| schema.name == "lua_internal::collect")
        {
            decoded_call_ips(&program, "lua_internal::collect", 1)
        } else {
            Vec::new()
        };
        let returns = decoded_call_ips(&program, "lua_internal::return_scalar", 1);
        assert_eq!(reads.len(), 1);
        assert_eq!(returns.len(), 1);
        assert_eq!(collects.len(), collections as usize);
        assert!(reads[0] < returns[0]);
        if let [collect] = collects.as_slice() {
            assert_eq!(*collect < reads[0], collect_before_read);
            assert!(*collect < returns[0]);
        }

        let ops = decode_vmbc(&program.code);
        let read = ops.iter().position(|(ip, _, _)| *ip == reads[0]).unwrap();
        let ret = ops.iter().position(|(ip, _, _)| *ip == returns[0]).unwrap();
        let (_, store, saved_slot) = &ops[read + 1];
        let (_, load, returned_slot) = &ops[ret - 1];
        assert_eq!((*store, *load), (OpCode::Stloc, OpCode::Ldloc));
        assert_eq!(saved_slot, returned_slot, "{name}: return the stored Bool");
        assert!(
            !ops[read + 2..ret - 1]
                .iter()
                .any(|(_, op, args)| *op == OpCode::Stloc && args == saved_slot)
        );

        let mut vm = production_vm(program, Collection::Enabled);
        step_to_ip(&mut vm, reads[0], name);
        assert_eq!(
            inspect(&mut vm, |heap| heap.stats().collections),
            u32::from(collect_before_read)
        );
        assert_eq!(
            inspect(&mut vm, |heap| heap.scan_meter().weak_values_cleared),
            u64::from(collect_before_read)
        );
        step_to_ip(&mut vm, returns[0], name);
        assert_eq!(
            vm.stack().last(),
            Some(&Value::Bool(expected)),
            "{name}: saved result"
        );
        assert_eq!(
            inspect(&mut vm, |heap| heap.stats().collections),
            collections
        );
        assert_eq!(
            inspect(&mut vm, |heap| heap.scan_meter().weak_values_cleared),
            u64::from(collections)
        );
        run_single_steps_to_halt(&mut vm, name);
        assert_eq!(vm.stack(), &[Value::Bool(expected)]);
    }
}

const REFILL_TWICE_BYTES: usize = 498;
const REFILL_TWICE_PATH: &str = "tests/fixtures/luajit/strict-weak-value-refill-twice";
const RECOLLECT_PATH: &str = "tests/fixtures/luajit/strict-weak-value-recollect";
const REFILL_PATH: &str = "tests/fixtures/luajit/strict-weak-value-refill";
const PENDING_READ_HOST: &str = plan::pending_table_argument::PENDING_READ_HOST;
const SET_EDGE_HOST: &str = "lua_internal::set_edge";
const NEW_TABLE_HOST: &str = "lua_internal::new_table";

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(REFILL_TWICE_PATH)
        .join(format!("{name}.lua"))
}

fn lane_fixture(dir: &str, name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(dir)
        .join(format!("{name}.lua"))
}

fn refill_fixture() -> PathBuf {
    lane_fixture(REFILL_PATH, "refill")
}

fn recollect_fixture() -> PathBuf {
    lane_fixture(RECOLLECT_PATH, "recollect")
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

fn distinct_carrier(a: &Value, b: &Value) {
    assert!(
        !matches!((a, b), (Value::Array(a), Value::Array(b)) if Arc::ptr_eq(a, b)),
        "expected distinct carriers, got the same table: {a:?}"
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

/// Execute exactly one fuel unit. Only a `Fuel` yield or a `Halt` is accepted;
/// every other status, and any fault, fails the exact.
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

/// Strict single-step runner: one fuel unit per iteration, `Fuel`-yield or
/// `Halt` only, at most `STEP_LIMIT` iterations. Returns the executed step
/// count so the caller can assert the bound.
fn step_to_ip(vm: &mut Vm, target_ip: usize, label: &str) -> usize {
    for steps in 0..STEP_LIMIT {
        if vm.call_depth() == 0 && vm.ip() == target_ip {
            return steps;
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

/// Strict single-step runner to `Halt`; same acceptance rules as
/// [`step_to_ip`]. Returns the executed step count (bounded by `STEP_LIMIT`).
fn run_single_steps_to_halt(vm: &mut Vm, label: &str) -> usize {
    for steps in 0..STEP_LIMIT {
        if step_checked(vm, label) == VmStatus::Halted {
            return steps + 1;
        }
    }
    panic!("{label}: step limit {STEP_LIMIT} exhausted before Halt");
}

fn run_single_steps_without_ip(vm: &mut Vm, forbidden_ip: usize, label: &str) -> usize {
    for steps in 0..STEP_LIMIT {
        assert_ne!(
            vm.ip(),
            forbidden_ip,
            "{label}: short-circuit skipped ip {forbidden_ip}"
        );
        if step_checked(vm, label) == VmStatus::Halted {
            return steps + 1;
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

/// Independent drive count for the unmodified refill-twice program. This oracle
/// counts every `step_checked` call and does not consult the shared budget.
fn count_unmodified_drives_to_halt(program: Program) -> usize {
    let mut vm = production_vm(program, Collection::Enabled);
    for steps in 0..STEP_LIMIT {
        if step_checked(&mut vm, "independent drive count") == VmStatus::Halted {
            return steps + 1;
        }
    }
    panic!("independent drive count exceeded {STEP_LIMIT} before Halt");
}

/// One budget for one VM run. Direct steps and arrival/Halt loops both charge
/// here, before `set_fuel(1)` / `run()`.
struct StepBudget {
    remaining: usize,
}

enum BudgetedStep {
    Stepped(VmStatus),
    Refused,
}

/// Deduct one step, then drive. A zero balance refuses before the next VM drive.
fn step_budgeted(vm: &mut Vm, budget: &mut StepBudget, label: &str) -> BudgetedStep {
    if budget.remaining == 0 {
        return BudgetedStep::Refused;
    }
    budget.remaining -= 1;
    BudgetedStep::Stepped(step_checked(vm, label))
}

fn must_step(vm: &mut Vm, budget: &mut StepBudget, label: &str) -> VmStatus {
    match step_budgeted(vm, budget, label) {
        BudgetedStep::Stepped(status) => status,
        BudgetedStep::Refused => {
            panic!("{label}: shared step budget exhausted; refusing before the next VM drive")
        }
    }
}

fn step_to_ip_budgeted(vm: &mut Vm, budget: &mut StepBudget, target_ip: usize, label: &str) {
    loop {
        if vm.call_depth() == 0 && vm.ip() == target_ip {
            return;
        }
        match must_step(vm, budget, label) {
            VmStatus::Yielded => {}
            VmStatus::Halted => panic!(
                "{label}: halted at ip {} before reaching ip {target_ip}",
                vm.ip()
            ),
            other => panic!("{label}: unexpected status {other:?}"),
        }
    }
}

fn run_to_halt_budgeted(vm: &mut Vm, budget: &mut StepBudget, label: &str) {
    loop {
        match must_step(vm, budget, label) {
            VmStatus::Halted => return,
            VmStatus::Yielded => {}
            other => panic!("{label}: unexpected status {other:?}"),
        }
    }
}

/// Same unmodified program, one step short of the independent drive count.
/// The shared entry must refuse before that drive, so Halt is not reached.
fn shared_budget_refuses_before_halt(program: &Program, required: usize) {
    assert!(
        required > 0,
        "the unmodified program takes at least one step"
    );
    assert!(
        required <= STEP_LIMIT,
        "independent drive count {required} exceeds the shared cap {STEP_LIMIT}"
    );
    let mut vm = production_vm(program.clone(), Collection::Enabled);
    let mut budget = StepBudget {
        remaining: required - 1,
    };
    let mut drove = 0usize;
    loop {
        let ip_before = vm.ip();
        let depth_before = vm.call_depth();
        let stack_len_before = vm.stack().len();
        let top_before = vm.stack().last().cloned();
        match step_budgeted(&mut vm, &mut budget, "boundary") {
            BudgetedStep::Refused => {
                assert_eq!(vm.ip(), ip_before, "refused before the next VM drive");
                assert_eq!(
                    vm.call_depth(),
                    depth_before,
                    "refused before the next VM drive"
                );
                assert_eq!(
                    vm.stack().len(),
                    stack_len_before,
                    "the refused step was not executed"
                );
                assert_eq!(
                    vm.stack().last().cloned(),
                    top_before,
                    "the refused step was not executed"
                );
                // The terminal value can already be staged before the drive that
                // returns Halt. Halt is the missing status, not the stack spelling.
                assert_eq!(
                    drove,
                    required - 1,
                    "refusal is the next drive after required-1"
                );
                assert_eq!(
                    budget.remaining, 0,
                    "the short budget is exhausted, not reset"
                );
                println!(
                    "shared_budget boundary required={required} short={} refused_before_drive=true next_step_executed=false halt_status=not_returned ip={ip_before}",
                    required - 1
                );
                return;
            }
            BudgetedStep::Stepped(VmStatus::Halted) => {
                panic!("boundary reached Halt after {drove} drives; shared budget was not enforced")
            }
            BudgetedStep::Stepped(VmStatus::Yielded) => drove += 1,
            BudgetedStep::Stepped(other) => panic!("boundary: unexpected status {other:?}"),
        }
    }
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

/// Replace the `Float` constant loaded by the `Ldc` at `ldc_ip`, after checking
/// that the decoded program loads `old` there.
fn rewrite_const_at(program: &Program, ldc_ip: usize, old: f64, new_key: f64) -> Program {
    let code = decode_vmbc(&program.code);
    let (ip, op, args) = code
        .iter()
        .find(|(ip, _, _)| *ip == ldc_ip)
        .unwrap_or_else(|| panic!("missing instruction at {ldc_ip}"));
    assert_eq!(*op, OpCode::Ldc, "expected Ldc at {ldc_ip}");
    assert_eq!(decoded_const_f64(program, args), old);
    assert_eq!(*ip, ldc_ip);

    let mut mutated = roundtrip(program);
    let new_idx = u32::try_from(mutated.constants.len()).unwrap();
    mutated.constants.push(Value::Float(new_key));
    mutated.code[ldc_ip + 1..ldc_ip + 5].copy_from_slice(&new_idx.to_le_bytes());
    roundtrip(&mutated)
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
    rewrite_const_at(program, *key_ip, 1.0, new_key)
}

/// Instruction addresses of every observation point in the refill-twice
/// program.
struct Ips {
    setup: usize,
    scope_exited: usize,
    collect1: usize,
    published_released1: usize,
    refill_a_write: usize,
    refill_a_scope_exited: usize,
    collect2: usize,
    published_released2: usize,
    refill_b_write: usize,
    refill_b_scope_exited: usize,
    weak_read: usize,
    strong_read: usize,
    return_scalar: usize,
}

fn refill_twice_ips(program: &Program) -> Ips {
    let set_edge_ips = decoded_call_ips(program, SET_EDGE_HOST, 3);
    let collect_ips = decoded_call_ips(program, "lua_internal::collect", 1);
    let read_ips = decoded_call_ips(program, PENDING_READ_HOST, 2);
    let ret_ips = decoded_call_ips(program, "lua_internal::return_scalar", 1);
    assert_eq!(
        (set_edge_ips.len(), collect_ips.len(), read_ips.len()),
        (9, 2, 2),
        "nine set_edge calls, two collects and two reads"
    );
    assert_eq!(ret_ips.len(), 1);
    let ops = decode_vmbc(&program.code);
    let pos_of = |ip: usize| {
        ops.iter()
            .position(|(candidate, op, _)| *candidate == ip && *op == OpCode::Call)
            .unwrap_or_else(|| panic!("missing call at {ip}"))
    };
    let fifth_edge_pos = pos_of(set_edge_ips[4]);
    let refill_a_pos = pos_of(set_edge_ips[6]);
    let first_collect_pos = pos_of(collect_ips[0]);
    let second_collect_pos = pos_of(collect_ips[1]);
    let refill_b_pos = pos_of(set_edge_ips[8]);
    let ips = Ips {
        setup: ops[fifth_edge_pos + 1].0,
        scope_exited: ops[fifth_edge_pos + 2].0,
        collect1: collect_ips[0],
        published_released1: ops[first_collect_pos + 1].0,
        refill_a_write: set_edge_ips[6],
        refill_a_scope_exited: ops[refill_a_pos + 1].0,
        collect2: collect_ips[1],
        published_released2: ops[second_collect_pos + 1].0,
        refill_b_write: set_edge_ips[8],
        refill_b_scope_exited: ops[refill_b_pos + 1].0,
        weak_read: read_ips[0],
        strong_read: read_ips[1],
        return_scalar: ret_ips[0],
    };
    assert!(
        ips.setup < ips.scope_exited
            && ips.scope_exited < ips.collect1
            && ips.collect1 < ips.published_released1
            && ips.published_released1 < ips.refill_a_write
            && ips.refill_a_write < ips.refill_a_scope_exited
            && ips.refill_a_scope_exited < ips.collect2
            && ips.collect2 < ips.published_released2
            && ips.published_released2 < ips.refill_b_write
            && ips.refill_b_write < ips.refill_b_scope_exited
            && ips.refill_b_scope_exited < ips.weak_read
            && ips.weak_read < ips.strong_read
            && ips.strong_read < ips.return_scalar
    );
    ips
}

/// Assert and print the decoded addresses of the refill-twice program: both
/// `collect` call points and their root packets, both `read_pending_table` call
/// points with their owner/key loads, all nine `set_edge` points and the single
/// `return_scalar`.
fn assert_refill_twice_ip_trace(program: &Program, ips: &Ips) {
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
            ips.refill_a_write,
            ips.refill_a_scope_exited,
            ips.collect2,
            ips.published_released2,
            ips.refill_b_write,
            ips.refill_b_scope_exited,
        ),
        (158, 160, 196, 200, 246, 250, 288, 292, 345, 349),
        "main lane station addresses up to the second refill commit"
    );
    assert_eq!(
        (ips.weak_read, ips.strong_read, ips.return_scalar),
        (372, 395, 436),
        "main lane read and halt station addresses"
    );
    assert_eq!(collect_ips, vec![196, 288], "two collect call ips");
    assert_eq!(
        set_edge_ips,
        vec![30, 75, 97, 132, 154, 224, 246, 323, 345],
        "nine set_edge call ips"
    );
    assert_eq!(read_ips, vec![372, 395], "two read call ips");
    assert_eq!(ret_ips, vec![436]);
    // The three `weak[1]` write-back call points: the setup orphan write, the
    // first refill and the second refill. They are set_edge slots 2, 6 and 8,
    // share owner slot 0 and key constant 6 (Float 1.0), and load three
    // distinct value slots: orphan 4, first 6, second 7.
    let three_weak_writes = [
        (2usize, 97usize, (0usize, 6usize, 4usize)),
        (6usize, 246usize, (0usize, 6usize, 6usize)),
        (8usize, 345usize, (0usize, 6usize, 7usize)),
    ];
    let mut write_points = Vec::new();
    for (set_edge_slot, expected_ip, expected_operands) in three_weak_writes {
        let call_ip = set_edge_ips[set_edge_slot];
        assert_eq!(call_ip, expected_ip, "weak[1] write-back call ip");
        let p = pos_of(call_ip);
        assert_eq!(ops[p - 3].1, OpCode::Ldloc, "write owner load");
        assert_eq!(ops[p - 2].1, OpCode::Ldc, "write key load");
        assert_eq!(ops[p - 1].1, OpCode::Ldloc, "write value load");
        assert_eq!(
            decoded_const_f64(program, &ops[p - 2].2),
            1.0,
            "write key constant is Float(1.0)"
        );
        let operands = (
            usize::from(ops[p - 3].2[0]),
            decoded_const_index(&ops[p - 2].2),
            usize::from(ops[p - 1].2[0]),
        );
        assert_eq!(
            operands, expected_operands,
            "write-back operands (owner slot, key constant, value slot)"
        );
        write_points.push((call_ip, operands));
    }
    assert_eq!(
        write_points,
        vec![(97, (0, 6, 4)), (246, (0, 6, 6)), (345, (0, 6, 7))],
        "three weak[1] write-backs are set_edge 97/246/345"
    );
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
        ("read1", read_ips[0], 365usize, 367usize, 376usize),
        ("read2", read_ips[1], 388usize, 390usize, 399usize),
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
        "main_lane ip_trace setup={} scope_exited={} collect1={} published_released1={} refill_a={} refill_a_scope_exited={} collect2={} published_released2={} refill_b={} refill_b_scope_exited={} weak_read={} strong_read={} return_scalar={}",
        ips.setup,
        ips.scope_exited,
        ips.collect1,
        ips.published_released1,
        ips.refill_a_write,
        ips.refill_a_scope_exited,
        ips.collect2,
        ips.published_released2,
        ips.refill_b_write,
        ips.refill_b_scope_exited,
        ips.weak_read,
        ips.strong_read,
        ips.return_scalar
    );
    println!("main_lane set_edge_call_ips={set_edge_ips:?}");
    println!(
        "main_lane weak1_write_backs set_edge_slots=2,6,8 ips={:?} operands(owner,key_const,value)={:?}",
        [write_points[0].0, write_points[1].0, write_points[2].0],
        [write_points[0].1, write_points[1].1, write_points[2].1]
    );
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
}

/// Observation points of lane R (`recollect.lua`): one write, then a second
/// collection and no second write.
struct LaneRIps {
    setup: usize,
    collect2: usize,
    published_released2: usize,
    weak_read: usize,
    strong_read: usize,
    return_scalar: usize,
}

fn lane_r_ips(program: &Program) -> LaneRIps {
    let collect_ips = decoded_call_ips(program, "lua_internal::collect", 1);
    let read_ips = decoded_call_ips(program, PENDING_READ_HOST, 2);
    let ret_ips = decoded_call_ips(program, "lua_internal::return_scalar", 1);
    let set_edge_ips = decoded_call_ips(program, SET_EDGE_HOST, 3);
    assert_eq!(
        (set_edge_ips.len(), collect_ips.len(), read_ips.len()),
        (7, 2, 2)
    );
    assert_eq!(ret_ips.len(), 1);
    let ops = decode_vmbc(&program.code);
    let pos_of = |ip: usize| {
        ops.iter()
            .position(|(candidate, op, _)| *candidate == ip && *op == OpCode::Call)
            .unwrap()
    };
    assert_eq!(
        set_edge_ips,
        vec![30, 75, 97, 132, 154, 224, 246],
        "lane R set_edge call ips"
    );
    assert_eq!(collect_ips, vec![196, 288]);
    assert_eq!(read_ips, vec![315, 338]);
    assert_eq!(ret_ips, vec![379]);
    LaneRIps {
        setup: ops[pos_of(set_edge_ips[4]) + 1].0,
        collect2: collect_ips[1],
        published_released2: ops[pos_of(collect_ips[1]) + 1].0,
        weak_read: read_ips[0],
        strong_read: read_ips[1],
        return_scalar: ret_ips[0],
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

/// Read one live local table out of the VM's local slots.
fn local_table(vm: &mut Vm, slot: u8) -> Issued {
    let value = vm.locals()[usize::from(slot)].clone();
    Issued::read(vm, value)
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
) -> (HeapStats, ScanMeter, usize, Option<(u32, u32)>) {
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
    (stats, meter, resources, gap)
}

/// One timeline point: assert the observation instruction address first, then
/// the per-point heap accounting, then print the compact timeline row. This is
/// the only printer used for the five-point lane-B timeline.
fn observe_at(
    vm: &mut Vm,
    lane: &str,
    point: &str,
    expected_ip: usize,
    tables: &Tables,
    packed_roots: &[(u32, u32)],
    expected: Point,
) -> (HeapStats, ScanMeter, usize, Option<(u32, u32)>) {
    assert_eq!(vm.ip(), expected_ip, "{lane}/{point}: observation ip");
    let (stats, meter, resources, gap) = observe(vm, lane, point, tables, packed_roots, expected);
    println!(
        "timeline lane={lane} point={point} ip={expected_ip} live_nodes={} live_edges={} edge_slots={} collections={} weak_values_cleared={} gap={gap:?}",
        stats.live_nodes,
        stats.live_edges,
        stats.edge_slots,
        stats.collections,
        meter.weak_values_cleared
    );
    (stats, meter, resources, gap)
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
fn source_cli_admits_only_the_refill_twice_witness() {
    let work = std::env::temp_dir().join(format!(
        "weak-value-refill-twice-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    fs::create_dir_all(&work).unwrap();
    let dir = FixtureDir(work);
    let output = dir.0.join("refill-twice.vmbc");
    let cli_emit = |path: &Path| {
        Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
            .arg(path)
            .arg("--emit-vmbc")
            .arg(&output)
            .output()
            .unwrap()
    };

    // 1. Three mechanism near-misses, the two terminal-variant near-misses and
    // three alternate-spelling near-misses keep the parent refusal, verbatim,
    // in both phases and through the CLI.
    for (name, bytes, start, end, line) in [
        ("refill-twice-key-two", 498usize, 435u32, 497u32, 26u32),
        ("refill-twice-step", 495, 432, 494, 26),
        ("refill-twice-no-second-collect", 472, 409, 471, 25),
        ("refill-twice-ne-bang", 498, 435, 497, 26),
        ("refill-twice-and-and", 497, 435, 496, 26),
        ("refill-twice-or-or", 498, 435, 497, 26),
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

    // 2. The two in-memory terminal-variant near-misses: eleven statements with
    // `2 or 1` and with `== nil` plus `1 or 0` must both stay refused at the
    // same terminal span the parent reports.
    let positive_path = fixture("refill-twice");
    let positive = fs::read_to_string(&positive_path).unwrap();
    assert_eq!(positive.len(), REFILL_TWICE_BYTES);
    let v1 = positive.replacen("and 3 or 1", "and 2 or 1", 1);
    let v0 = positive
        .replacen(
            ") ~= nil and rawget(strong",
            ") == nil and rawget(strong",
            1,
        )
        .replacen("nil and 3 or 1", "nil and 1 or 0", 1);
    assert_eq!(
        (v1.len(), v0.len()),
        (REFILL_TWICE_BYTES, REFILL_TWICE_BYTES)
    );
    for (name, source) in [
        ("v1: 3/1 -> 2/1", v1.as_str()),
        ("v0: Ne/Ne 3/1 -> Eq/Ne 1/0", v0.as_str()),
    ] {
        assert_ne!(source.as_bytes(), positive.as_bytes(), "{name}");
        let err = plan::seal_source(source, &catalog()).expect_err(name);
        assert_eq!(err.phase, Phase::Plan, "{name}: {err}");
        assert_eq!(
            (err.span.start, err.span.end, err.line, err.column),
            (435, 497, 26, 8),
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

    // 3. The widened `Ne/Ne` arm must not swallow `V2` for the nine- and
    // ten-statement shapes: both refuse at their own terminal span.
    let recollect = fs::read_to_string(recollect_fixture()).unwrap();
    let recollect_v2 = recollect.replacen("and 2 or 1", "and 3 or 1", 1);
    assert_eq!(recollect_v2.len(), 423);
    let err = plan::seal_source(&recollect_v2, &catalog()).expect_err("ten statements with 3/1");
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
    let refill = fs::read_to_string(refill_fixture()).unwrap();
    let refill_v2 = refill.replacen("and 2 or 1", "and 3 or 1", 1);
    assert_eq!(refill_v2.len(), 397);
    let err = plan::seal_source(&refill_v2, &catalog()).expect_err("nine statements with 3/1");
    assert_eq!(err.phase, Phase::Plan, "{err}");
    assert_eq!(
        (err.span.start, err.span.end, err.line, err.column),
        (334, 396, 20, 8)
    );
    assert_eq!(
        err.kind,
        PlanErrorKind::UnsupportedExpression {
            shape: "non-call return value",
        }
    );

    // 4. The lexer itself accepts the alternate spellings: the refusal above
    // must come from the seal's exact-spelling re-lex, not from the lexer.
    for (name, token, spelling) in [
        ("refill-twice-ne-bang", lexer::Tok::NeBang, "!="),
        ("refill-twice-and-and", lexer::Tok::AndAnd, "&&"),
        ("refill-twice-or-or", lexer::Tok::OrOr, "||"),
    ] {
        let source = fs::read_to_string(fixture(name)).unwrap();
        let tokens = lexer::lex(source.as_bytes()).expect(name).tokens;
        assert!(
            tokens.iter().any(|candidate| candidate.kind == token
                && &source[candidate.span.start as usize..candidate.span.end as usize] == spelling),
            "{name}: expected a {token:?} token spelled {spelling}"
        );
    }

    // 5. The positive witness seals and reports its real budget.
    let planned = plan::seal_source(&positive, &catalog()).expect("refill-twice.lua must seal");
    let budget = planned.budget();
    assert_eq!(budget.source_bytes, REFILL_TWICE_BYTES as u32);
    assert_eq!(budget.blocks, 4);
    assert_eq!(budget.bindings, 7);
    assert_eq!(budget.call_sites, 5);
    assert_eq!(budget.host_calls, 22);
    assert_eq!(budget.locals, 8);
    assert_eq!(budget.instructions, 20);
    assert_eq!(budget.ast_nodes, budget.plan_nodes);
    println!(
        "budget source={} blocks={} bindings={} call_sites={} host_calls={} locals={} instructions={} ast==plan={}",
        budget.source_bytes,
        budget.blocks,
        budget.bindings,
        budget.call_sites,
        budget.host_calls,
        budget.locals,
        budget.instructions,
        budget.ast_nodes
    );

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
    assert_eq!(collect_sites[0].span.start, 230);
    assert_eq!(collect_sites[0].span.end, 255);
    assert_eq!(collect_sites[1].span.start, 327);
    assert_eq!(collect_sites[1].span.end, 352);
    assert_ne!(collect_sites[0].id, collect_sites[1].id, "distinct sites");
    assert_ne!(
        collect_sites[0].call, collect_sites[1].call,
        "distinct calls"
    );

    // 7. Three `weak[1]` writes: the orphan write, the first refill and the
    // second refill. All stay ordinary `SetEdge` writes on `weak[1]`, the three
    // calls are pairwise distinct and import the same target.
    let write_of = |stmt: &plan::PlanStmt| match stmt {
        plan::PlanStmt::Do { block, .. } => match &block.stmts[2] {
            PlanStmt::Assign {
                edge,
                target:
                    TargetPlan::Index {
                        span, table, key, ..
                    },
                value,
                ..
            } => {
                let (
                    ExprPlan::Local { binding: owner, .. },
                    ExprPlan::Number {
                        value: key_value, ..
                    },
                ) = (table.as_ref(), key.as_ref())
                else {
                    panic!("expected a local owner and a numeric key");
                };
                let ExprPlan::Local {
                    binding: value_binding,
                    ..
                } = value
                else {
                    panic!("expected a local carrier value");
                };
                (*edge, *span, *owner, key_value.to_bits(), *value_binding)
            }
            other => panic!("expected the block write, got {other:?}"),
        },
        other => panic!("expected a `do` block, got {other:?}"),
    };
    let orphan_write = write_of(&planned.chunk().stmts[5]);
    let refill_write = write_of(&planned.chunk().stmts[7]);
    let second_write = write_of(&planned.chunk().stmts[9]);
    assert_eq!(
        (orphan_write.2, refill_write.2, second_write.2),
        (0, 0, 0),
        "all three writes target `weak`"
    );
    assert_eq!(
        (orphan_write.3, refill_write.3, second_write.3),
        (1.0f64.to_bits(), 1.0f64.to_bits(), 1.0f64.to_bits()),
        "all three writes use key `1`"
    );
    assert_eq!(
        (orphan_write.4, refill_write.4, second_write.4),
        (3, 5, 6),
        "orphan, first and second are three distinct value bindings"
    );
    assert_ne!(orphan_write.0, refill_write.0);
    assert_ne!(orphan_write.0, second_write.0);
    assert_ne!(
        refill_write.0, second_write.0,
        "the two refills keep their own calls"
    );
    let calls = planned.calls();
    let call_of = |edge| {
        calls
            .iter()
            .find(|call| call.id == edge)
            .unwrap_or_else(|| panic!("missing edge call {edge:?}"))
    };
    let orphan_call = call_of(orphan_write.0);
    for (label, write) in [
        ("orphan", orphan_write),
        ("first", refill_write),
        ("second", second_write),
    ] {
        let call = call_of(write.0);
        assert_eq!(
            call.span, write.1,
            "{label}: the compiler call carries the write target's span"
        );
        assert_eq!(
            call.origin,
            HostOrigin::Compiler(CompilerOp::SetEdge),
            "{label}: ordinary SetEdge leaf"
        );
        assert_eq!(call.target.name, SET_EDGE_HOST, "{label}: host name");
        assert_eq!(
            call.target, orphan_call.target,
            "{label}: same set_edge import as the first weak write"
        );
    }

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
    assert_eq!(check.weak.owner, 0, "weak read owner");
    assert_eq!(check.strong.owner, 2, "strong read owner");
    assert!(!check.weak.expect_nil && !check.strong.expect_nil);
    assert_eq!(check.weak.key.to_bits(), 1.0f64.to_bits());
    assert_eq!(check.strong.key.to_bits(), 1.0f64.to_bits());
    assert_eq!(check.true_value.to_bits(), 3.0f64.to_bits());
    assert_eq!(check.false_value.to_bits(), 1.0f64.to_bits());
    let expected_ops = [
        (451u32, 453u32, "~="),
        (458, 461, "and"),
        (480, 482, "~="),
        (487, 490, "and"),
        (493, 495, "or"),
    ];
    for (actual, (start, end, spelling)) in check.operator_spans.iter().zip(expected_ops) {
        assert_eq!((actual.start, actual.end), (start, end));
        assert_eq!(&positive[start as usize..end as usize], spelling);
    }
    assert_eq!(&positive[448..449], "1", "weak read key");
    assert_eq!(&positive[477..478], "1", "strong read key");
    assert_eq!(&positive[491..492], "3", "true literal");
    assert_eq!(&positive[496..497], "1", "false literal");

    // 8. Draft forgery seam: every tampered draft must fail in Validate.
    let unit = analyzed(&positive);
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
        plan::weak_value_entry::Forgery::SwapSecondRefillOwner,
        plan::weak_value_entry::Forgery::ChangeSecondRefillKey,
        plan::weak_value_entry::Forgery::SwapSecondRefillValue,
        plan::weak_value_entry::Forgery::DropSecondRefillWrite,
        plan::weak_value_entry::Forgery::ReuseSecondRefillCall,
        plan::weak_value_entry::Forgery::MoveSecondRefillBeforeSecondCollect,
    ] {
        let err = plan::weak_value_entry::seal_with_forgery(&unit, &catalog(), profile(), forgery)
            .expect_err(&format!("forgery {forgery:?} must be rejected"));
        assert_eq!(err.phase, Phase::Validate, "{forgery:?}: {err}");
    }

    // 9. Catalog identities: the refill-twice shape reuses every existing leaf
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
        NEW_TABLE_HOST,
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
    // `Not(Eq)` and the terminal keeps the `3.0`/`1.0` polarity pair.
    let ir = STRICT_LUA_PLUGIN.parse_source(&positive).unwrap();
    assert_eq!(ir.locals, 8);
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
    assert!(matches!(then_expr.as_ref(), Expr::Float(v) if v.to_bits() == 3.0f64.to_bits()));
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
    // must halt at 3.0.
    let program = compile(&positive_path);
    let encoded = vm::vmbc::encode_program(&program).unwrap();
    if output.exists() {
        fs::remove_file(&output).unwrap();
    }
    let emitted = cli_emit(&positive_path);
    assert!(
        emitted.status.success(),
        "{}",
        String::from_utf8_lossy(&emitted.stderr)
    );
    assert!(emitted.stderr.is_empty());
    assert_eq!(fs::read(&output).unwrap(), encoded);

    let run_out = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(&positive_path)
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
        "vm halted\nstack: [Float(3.0)]\n"
    );

    // 12. Prefix control: the same eleven statements with `return 3` still emit
    // and run exactly as on the parent, and it seals through the ordinary
    // planner, not as a `WeakValueEntryCheck`.
    let return_three_path = fixture("refill-twice-return-3");
    let return_three = fs::read_to_string(&return_three_path).unwrap();
    assert_eq!(return_three.len(), 437);
    let control = plan::seal_source(&return_three, &catalog()).expect("prefix control seals");
    let control_budget = control.budget();
    assert_eq!(control_budget.blocks, 3);
    assert_eq!(control_budget.bindings, 7);
    assert_eq!(control_budget.host_calls, 20);
    assert_eq!(control_budget.instructions, 20);
    match control.chunk().stmts.last() {
        Some(plan::PlanStmt::Return {
            value: ExprPlan::Number { value, .. },
            ..
        }) => assert_eq!(value.to_bits(), 3.0f64.to_bits()),
        other => panic!("prefix control must end in a plain number return, got {other:?}"),
    }
    let control_program = compile(&return_three_path);
    let control_encoded = vm::vmbc::encode_program(&control_program).unwrap();
    if output.exists() {
        fs::remove_file(&output).unwrap();
    }
    let emitted = cli_emit(&return_three_path);
    assert!(
        emitted.status.success(),
        "{}",
        String::from_utf8_lossy(&emitted.stderr)
    );
    assert!(emitted.stderr.is_empty());
    assert_eq!(fs::read(&output).unwrap(), control_encoded);
    if output.exists() {
        fs::remove_file(&output).unwrap();
    }
    let run_out = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(&return_three_path)
        .output()
        .unwrap();
    assert!(run_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run_out.stdout),
        "vm halted\nstack: [Float(3.0)]\n"
    );

    // 13. Decoded bytecode: nine set_edge, two collects with their own packed
    // root packets, two reads, the write-back operands and the 3.0/1.0 merge.
    let decoded = roundtrip(&program);
    let set_edge_ips = decoded_call_ips(&decoded, SET_EDGE_HOST, 3);
    let collect_ips = decoded_call_ips(&decoded, "lua_internal::collect", 1);
    let read_ips = decoded_call_ips(&decoded, PENDING_READ_HOST, 2);
    let ret_ips = decoded_call_ips(&decoded, "lua_internal::return_scalar", 1);
    let new_table_ips = decoded_call_ips(&decoded, NEW_TABLE_HOST, 0);
    assert_eq!(
        (
            set_edge_ips.len(),
            collect_ips.len(),
            read_ips.len(),
            ret_ips.len(),
            new_table_ips.len()
        ),
        (9, 2, 2, 1, 7)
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
        // packet; neither refill carrier ever enters it.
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
    // Three `weak[1]` writes: same owner slot, same key constant, three
    // different value slots (4, 6, 7).
    let mut write_operands = Vec::new();
    for edge_ip in [set_edge_ips[2], set_edge_ips[6], set_edge_ips[8]] {
        let pos = pos_of(edge_ip);
        assert_eq!(ops[pos - 3].1, OpCode::Ldloc, "owner load before set_edge");
        assert_eq!(ops[pos - 2].1, OpCode::Ldc, "key load before set_edge");
        assert_eq!(decoded_const_f64(&decoded, &ops[pos - 2].2), 1.0);
        assert_eq!(ops[pos - 1].1, OpCode::Ldloc, "value load before set_edge");
        write_operands.push((
            ops[pos - 3].2[0],
            decoded_const_index(&ops[pos - 2].2),
            ops[pos - 1].2[0],
        ));
    }
    println!("main_lane write_operands(owner,key_const,value)={write_operands:?}");
    assert_eq!(write_operands[0].0, write_operands[1].0);
    assert_eq!(write_operands[1].0, write_operands[2].0, "same `weak` slot");
    assert_eq!(
        (
            write_operands[0].1,
            write_operands[1].1,
            write_operands[2].1
        ),
        (
            write_operands[0].1,
            write_operands[0].1,
            write_operands[0].1
        ),
        "same Float(1.0) key constant"
    );
    assert_ne!(write_operands[0].2, write_operands[1].2, "orphan vs first");
    assert_ne!(write_operands[1].2, write_operands[2].2, "first vs second");
    assert_eq!(
        write_operands,
        vec![(0, 6, 4), (0, 6, 6), (0, 6, 7)],
        "the three weak[1] write-back operands are frozen"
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
    assert!(
        jump_target(&short_circuit.2) > read_ips[1],
        "the short-circuit target lies beyond the second read"
    );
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
    assert!(tail_floats.contains(&3.0) && tail_floats.contains(&1.0));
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
        ("read1", read_ips[0], 365usize, 367usize, 376usize),
        ("read2", read_ips[1], 388usize, 390usize, 399usize),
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
        "decoded key_ips set_edge={set_edge_ips:?} collect={collect_ips:?} read_calls={read_ips:?} return_scalar={ret_ips:?} new_table={new_table_ips:?}"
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
fn second_collect_clears_the_first_refill_and_the_second_write_reads_back_b() {
    let program = roundtrip(&compile(&fixture("refill-twice")));
    let ips = refill_twice_ips(&program);
    assert_refill_twice_ip_trace(&program, &ips);
    let (_, weak_slot) = decoded_read_owner_load(&program, ips.weak_read);
    let (_, strong_slot) = decoded_read_owner_load(&program, ips.strong_read);

    let required = count_unmodified_drives_to_halt(program.clone());
    shared_budget_refuses_before_halt(&program, required);

    let mut vm = production_vm(program.clone(), Collection::Enabled);

    // One shared 4096-step budget for this VM run. Direct single-steps and the
    // arrival/Halt loops charge through `step_budgeted` before every
    // `set_fuel(1)` / `run()`. Exhaustion refuses before the next drive.
    // Segments do not receive a fresh cap.
    let mut budget = StepBudget {
        remaining: STEP_LIMIT,
    };

    // Point 1: Setup (five tables, five fields, metatable installed).
    step_to_ip_budgeted(&mut vm, &mut budget, ips.setup, "enabled Setup");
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
    let setup_snap = observe_at(&mut vm, "enabled", "Setup", ips.setup, &tables, &[], pre);

    // Point 2: ScopeExited (the residual Core locals are not Lua roots).
    step_to_ip_budgeted(
        &mut vm,
        &mut budget,
        ips.scope_exited,
        "enabled ScopeExited",
    );
    assert_eq!(
        observe(&mut vm, "enabled", "ScopeExited", &tables, &[], pre),
        setup_snap
    );

    // Point 3: Collect1 (packed roots are exactly {weak, mode, strong}).
    step_to_ip_budgeted(&mut vm, &mut budget, ips.collect1, "enabled Collect1");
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
    assert_eq!(must_step(&mut vm, &mut budget, "step"), VmStatus::Yielded);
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
    let after1 = observe_at(
        &mut vm,
        "enabled",
        "PublishedReleased1",
        ips.published_released1,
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
    });
    tables.weak.assert_live(&mut vm);
    tables.mode.assert_live(&mut vm);
    tables.strong.assert_live(&mut vm);
    tables.held.assert_live(&mut vm);
    tables.orphan.assert_closed(&mut vm);

    // Point 5: RefillA entry, before the decoded `weak[1] = first` call.
    step_to_ip_budgeted(
        &mut vm,
        &mut budget,
        ips.refill_a_write,
        "enabled RefillAEntry",
    );
    let tail = host_call_stack_tail(&vm, SET_EDGE_HOST, 3).to_vec();
    same_carrier(&tail[0], &tables.weak.value);
    assert_eq!(tail[1], Value::Float(1.0));
    let first = Issued::read(&mut vm, tail[2].clone());
    distinct_carrier(&first.value, &tables.orphan.value);
    distinct_carrier(&first.value, &tables.held.value);
    let gap_at_a_entry = inspect(&mut vm, |heap| {
        assert_eq!(
            heap.named_value(first.table, "self"),
            Ok(first.value.clone())
        );
        assert_eq!(heap.number_value(tables.weak.table, 1.0), Ok(Value::Null));
        let gap = heap.number_cursor_gap(tables.weak.table, 1.0);
        assert_eq!(
            gap,
            Some((2, tables.weak.table.generation())),
            "weak[1] must still be the recorded cursor gap at the first write"
        );
        gap
    });
    let a_entry = observe(
        &mut vm,
        "enabled",
        "RefillAEntry",
        &tables,
        &[],
        Point {
            live_nodes: 5,
            live_edges: 4,
            edge_slots: 5,
            ..post1
        },
    );
    assert_eq!((a_entry.0.live_edges, a_entry.0.edge_slots), (4, 5));
    assert_eq!(a_entry.2, after1.2 + 1, "first added one table resource");
    println!(
        "refill_twice_main A_entry tail=(weak,Float(1.0),first) gap={gap_at_a_entry:?} live/occupied=({},{})",
        a_entry.0.live_edges, a_entry.0.edge_slots
    );

    // Point 5b: the first commit re-instates the value of the same keyed record.
    assert_eq!(must_step(&mut vm, &mut budget, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.refill_a_scope_exited);
    let gap_after_a = inspect(&mut vm, |heap| {
        let weak1 = heap.number_value(tables.weak.table, 1.0).unwrap();
        same_carrier(&weak1, &first.value);
        let gap = heap.number_cursor_gap(tables.weak.table, 1.0);
        assert_eq!(gap, None);
        gap
    });
    assert_eq!(gap_after_a, None, "the first write closes the recorded gap");
    let a_committed_point = Point {
        live_nodes: 5,
        live_edges: 5,
        edge_slots: 5,
        weak1_gap: false,
        ..post1
    };
    let a_committed = observe_at(
        &mut vm,
        "enabled",
        "RefillACommit",
        ips.refill_a_scope_exited,
        &tables,
        &[],
        a_committed_point,
    );
    assert_eq!((a_committed.0.live_edges, a_committed.0.edge_slots), (5, 5));
    assert_eq!(
        (a_committed.1, a_committed.2),
        (a_entry.1, a_entry.2),
        "the first commit does not move the scan meter or the resource count"
    );
    assert_eq!(
        (a_entry.0.live_edges, a_committed.0.live_edges),
        (4, 5),
        "first write-back gate: live_edges 4 -> 5"
    );
    assert_eq!(
        (a_entry.3, a_committed.3),
        (Some((2, tables.weak.table.generation())), None),
        "first write-back gate: recorded gap (2,gen) -> None"
    );
    println!(
        "gate first_write_back (true,false) live_edges 4->5 gap={:?}->None occupied={}",
        a_entry.3, a_committed.0.edge_slots
    );

    // Point 6: Collect2 entry. `first` expired with its `do` block, so the
    // packet is again exactly {weak, mode, strong}, and the heap-level value of
    // weak[1] is still the first carrier (the read-before-second-clear fact).
    step_to_ip_budgeted(&mut vm, &mut budget, ips.collect2, "enabled Collect2");
    let packed2 = read_packed_roots(&mut vm, &tables);
    for root in [&tables.weak.value, &tables.mode.value, &tables.strong.value] {
        distinct_carrier(root, &first.value);
    }
    assert_eq!(packed2.len(), 3);
    println!(
        "main_lane Collect2 root_packet len={} roots=(weak,mode,strong) first_excluded=true",
        packed2.len()
    );
    inspect(&mut vm, |heap| {
        let weak1 = heap.number_value(tables.weak.table, 1.0).unwrap();
        same_carrier(&weak1, &first.value);
        assert_eq!(heap.number_cursor_gap(tables.weak.table, 1.0), None);
    });
    first.assert_live(&mut vm);
    let at_collect2 = observe_at(
        &mut vm,
        "enabled",
        "Collect2",
        ips.collect2,
        &tables,
        &packed2,
        Point {
            packed_roots: 3,
            ..a_committed_point
        },
    );
    assert_eq!(
        (at_collect2.0, at_collect2.1),
        (a_committed.0, a_committed.1),
        "the second collect entry is the first commit state plus the packet"
    );

    // Point 7: PublishedReleased2 — the second collection clears the first
    // refill at the same record index and owner generation.
    assert_eq!(must_step(&mut vm, &mut budget, "step"), VmStatus::Yielded);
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
        ..a_committed_point
    };
    let after2 = observe_at(
        &mut vm,
        "enabled",
        "PublishedReleased2",
        ips.published_released2,
        &tables,
        &[],
        post2,
    );
    assert_eq!(
        after2.2,
        a_committed.2 - 1,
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
    assert_eq!(
        gap_second, gap_at_a_entry,
        "the second collection re-clears the first refill into the same (2,gen) gap record"
    );
    first.assert_closed(&mut vm);
    tables.weak.assert_live(&mut vm);
    tables.mode.assert_live(&mut vm);
    tables.strong.assert_live(&mut vm);
    tables.held.assert_live(&mut vm);
    println!(
        "refill_twice_main second_clear gap=Some((2,{})) collections={} weak_cleared={} token_closes={} live/occupied=({},{})",
        tables.weak.table.generation(),
        after2.0.collections,
        after2.1.weak_values_cleared,
        after2.1.token_closes,
        after2.0.live_edges,
        after2.0.edge_slots
    );

    // Point 8: RefillB entry, before the decoded `weak[1] = second` call.
    step_to_ip_budgeted(
        &mut vm,
        &mut budget,
        ips.refill_b_write,
        "enabled RefillBEntry",
    );
    let tail = host_call_stack_tail(&vm, SET_EDGE_HOST, 3).to_vec();
    same_carrier(&tail[0], &tables.weak.value);
    assert_eq!(tail[1], Value::Float(1.0));
    let second = Issued::read(&mut vm, tail[2].clone());
    distinct_carrier(&second.value, &first.value);
    distinct_carrier(&second.value, &tables.orphan.value);
    distinct_carrier(&second.value, &tables.held.value);
    let gap_at_b_entry = inspect(&mut vm, |heap| {
        assert_eq!(
            heap.named_value(second.table, "self"),
            Ok(second.value.clone())
        );
        assert_eq!(heap.number_value(tables.weak.table, 1.0), Ok(Value::Null));
        let gap = heap.number_cursor_gap(tables.weak.table, 1.0);
        assert_eq!(
            gap,
            Some((2, tables.weak.table.generation())),
            "weak[1] must still be the recorded cursor gap at the second write"
        );
        gap
    });
    let b_entry = observe(
        &mut vm,
        "enabled",
        "RefillBEntry",
        &tables,
        &[],
        Point {
            live_nodes: 5,
            live_edges: 4,
            edge_slots: 5,
            ..post2
        },
    );
    assert_eq!((b_entry.0.live_edges, b_entry.0.edge_slots), (4, 5));
    assert_eq!(b_entry.2, after2.2 + 1, "second added one table resource");
    println!(
        "refill_twice_main B_entry tail=(weak,Float(1.0),second) gap={gap_at_b_entry:?} live/occupied=({},{})",
        b_entry.0.live_edges, b_entry.0.edge_slots
    );

    // Point 8b: the second commit re-instates the same keyed record as B.
    assert_eq!(must_step(&mut vm, &mut budget, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.refill_b_scope_exited);
    let gap_after_b = inspect(&mut vm, |heap| {
        let weak1 = heap.number_value(tables.weak.table, 1.0).unwrap();
        same_carrier(&weak1, &second.value);
        let gap = heap.number_cursor_gap(tables.weak.table, 1.0);
        assert_eq!(gap, None);
        gap
    });
    assert_eq!(
        gap_after_b, None,
        "the second write closes the recorded gap"
    );
    let b_committed_point = Point {
        live_nodes: 5,
        live_edges: 5,
        edge_slots: 5,
        weak1_gap: false,
        ..post2
    };
    let b_committed = observe_at(
        &mut vm,
        "enabled",
        "RefillBCommit",
        ips.refill_b_scope_exited,
        &tables,
        &[],
        b_committed_point,
    );
    assert_eq!((b_committed.0.live_edges, b_committed.0.edge_slots), (5, 5));
    assert_eq!(
        (b_committed.1, b_committed.2),
        (b_entry.1, b_entry.2),
        "the second commit does not move the scan meter or the resource count"
    );
    assert_eq!(
        (b_entry.0.live_edges, b_committed.0.live_edges),
        (4, 5),
        "second write-back gate: live_edges 4 -> 5"
    );
    assert_eq!(
        (b_entry.3, b_committed.3),
        (Some((2, tables.weak.table.generation())), None),
        "second write-back gate: recorded gap (2,gen) -> None"
    );
    println!(
        "gate second_write_back (true,false) live_edges 4->5 gap={:?}->None occupied={} reuses_first_record={}",
        b_entry.3,
        b_committed.0.edge_slots,
        b_entry.3 == gap_at_a_entry
    );
    second.assert_live(&mut vm);

    // Point 9: WeakRead returns the B carrier; the strong read also executes.
    step_to_ip_budgeted(&mut vm, &mut budget, ips.weak_read, "enabled WeakRead");
    let left = host_call_stack_tail(&vm, PENDING_READ_HOST, 2).to_vec();
    same_carrier(&left[0], &tables.weak.value);
    assert_eq!(left[1], Value::Float(1.0));
    assert_eq!(must_step(&mut vm, &mut budget, "step"), VmStatus::Yielded);
    same_carrier(vm.stack().last().unwrap(), &second.value);
    assert_eq!(ips.weak_read, 372, "weak read call ip");
    println!("timeline lane=enabled point=ReadTarget read_call_ip=372 observe_ip=376");
    assert_eq!(
        observe_at(
            &mut vm,
            "enabled",
            "ReadTarget",
            376,
            &tables,
            &[],
            b_committed_point
        ),
        b_committed
    );

    // Point 10: StrongRead returns `held`; unlike lane R, the second read is
    // not short-circuited.
    step_to_ip_budgeted(&mut vm, &mut budget, ips.strong_read, "enabled StrongRead");
    let right = host_call_stack_tail(&vm, PENDING_READ_HOST, 2).to_vec();
    same_carrier(&right[0], &tables.strong.value);
    assert_eq!(right[1], Value::Float(1.0));
    assert_eq!(must_step(&mut vm, &mut budget, "step"), VmStatus::Yielded);
    same_carrier(vm.stack().last().unwrap(), &tables.held.value);
    assert_eq!(
        observe(
            &mut vm,
            "enabled",
            "StrongRead",
            &tables,
            &[],
            b_committed_point
        ),
        b_committed
    );

    // Point 11: Halt at [Float(3.0)].
    run_to_halt_budgeted(&mut vm, &mut budget, "enabled Halt");
    let lane_b_steps = STEP_LIMIT - budget.remaining;
    assert!(
        lane_b_steps <= STEP_LIMIT,
        "lane B executed {lane_b_steps} single steps, above the {STEP_LIMIT} cap"
    );
    assert_eq!(vm.stack(), &[Value::Float(3.0)]);
    assert_eq!(
        lane_b_steps, required,
        "shared budget must charge every independently measured drive and must not reset between segments"
    );
    assert_eq!(
        observe(&mut vm, "enabled", "Halt", &tables, &[], b_committed_point),
        b_committed
    );
    println!(
        "main_lane laneB_read=second strong_read_executed=true halt={:?}",
        vm.stack()
    );

    // Consolidated timeline.
    let collections_seq = [
        collect_snap.0.collections,
        after1.0.collections,
        a_entry.0.collections,
        a_committed.0.collections,
        at_collect2.0.collections,
        after2.0.collections,
        b_entry.0.collections,
        b_committed.0.collections,
    ];
    assert_eq!(
        collections_seq,
        [0, 1, 1, 1, 1, 2, 2, 2],
        "collections 0,1,2"
    );
    let cleared_seq = [
        setup_snap.1.weak_values_cleared,
        after1.1.weak_values_cleared,
        a_entry.1.weak_values_cleared,
        a_committed.1.weak_values_cleared,
        after2.1.weak_values_cleared,
        b_entry.1.weak_values_cleared,
    ];
    assert_eq!(
        cleared_seq,
        [0, 1, 1, 1, 2, 2],
        "weak_values_cleared only moves on the two real collections"
    );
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
        (
            a_entry.0.live_edges,
            a_entry.0.edge_slots,
            a_entry.0.live_nodes,
        ),
        (
            a_committed.0.live_edges,
            a_committed.0.edge_slots,
            a_committed.0.live_nodes,
        ),
        (
            after2.0.live_edges,
            after2.0.edge_slots,
            after2.0.live_nodes,
        ),
        (
            b_entry.0.live_edges,
            b_entry.0.edge_slots,
            b_entry.0.live_nodes,
        ),
        (
            b_committed.0.live_edges,
            b_committed.0.edge_slots,
            b_committed.0.live_nodes,
        ),
    ];
    assert_eq!(
        occupancy_seq,
        [
            (5, 5, 5),
            (3, 4, 4),
            (4, 5, 5),
            (5, 5, 5),
            (3, 4, 4),
            (4, 5, 5),
            (5, 5, 5)
        ],
        "live/occupied/live_nodes: setup -> first clear -> A entry -> A commit -> second clear -> B entry -> B commit"
    );
    assert_eq!(
        (gap_at_a_entry, gap_after_a, gap_at_b_entry, gap_after_b),
        (
            Some((2, tables.weak.table.generation())),
            None,
            Some((2, tables.weak.table.generation())),
            None,
        ),
        "gap (2,gen) -> None -> (2,gen) -> None"
    );
    assert_eq!(
        gap_second, gap_at_a_entry,
        "the two clears record the same (index, owner generation)"
    );
    println!(
        "main_lane timeline collections={collections_seq:?} weak_values_cleared={cleared_seq:?} live/occupied/live_nodes={occupancy_seq:?}"
    );
    assert_eq!(
        (a_entry.3, after2.3, b_entry.3),
        (
            Some((2, tables.weak.table.generation())),
            Some((2, tables.weak.table.generation())),
            Some((2, tables.weak.table.generation())),
        ),
        "the first clear, the second clear and the second refill entry all see the same (2,gen) gap record"
    );
    println!(
        "main_lane same_gap_record first_clear={:?} second_clear={:?} second_refill_entry={:?}",
        a_entry.3, after2.3, b_entry.3
    );
    println!(
        "main_lane write_back_gates (true,false) first=({}->{}, {:?}->None) second=({}->{}, {:?}->None)",
        a_entry.0.live_edges,
        a_committed.0.live_edges,
        a_entry.3,
        b_entry.0.live_edges,
        b_committed.0.live_edges,
        b_entry.3
    );
    println!(
        "main_lane single_step_execution set_fuel=1 steps={lane_b_steps} cap={STEP_LIMIT} accepted=Fuel/Halt"
    );

    lane_a_no_second_collect(pre);
    lane_r_no_second_refill();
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
    step_to_ip(&mut vm, ips.setup, "laneA Setup");
    let tables = Tables::read_at_setup(&mut vm, weak_slot, strong_slot);
    assert_refill_ip_trace(&program, &ips);
    observe(&mut vm, "laneA", "Setup", &tables, &[], pre);
    step_to_ip(&mut vm, ips.refill_scope_exited, "laneA refill committed");
    let fresh_val = inspect(&mut vm, |heap| {
        heap.number_value(tables.weak.table, 1.0).unwrap()
    });
    let fresh = Issued::read(&mut vm, fresh_val);
    assert_eq!(vm.ip(), ips.refill_scope_exited);
    step_to_ip(&mut vm, ips.weak_read, "laneA WeakRead");
    let tail = host_call_stack_tail(&vm, PENDING_READ_HOST, 2).to_vec();
    same_carrier(&tail[0], &tables.weak.value);
    assert_eq!(tail[1], Value::Float(1.0));
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    same_carrier(vm.stack().last().unwrap(), &fresh.value);
    run_single_steps_to_halt(&mut vm, "laneA Halt");
    assert_eq!(vm.stack(), &[Value::Float(2.0)]);

    // Strong-table control: overwrite strong[1] with another live carrier at
    // the strong-read IP; the read must return the new carrier and the edge
    // accounting must not move.
    let mut vm = production_vm(program.clone(), Collection::Enabled);
    step_to_ip(&mut vm, ips.refill_scope_exited, "control refill committed");
    let strong_val = vm.locals()[usize::from(strong_slot)].clone();
    let strong = Issued::read(&mut vm, strong_val);
    let held_val = inspect(&mut vm, |heap| {
        heap.number_value(strong.table, 1.0).unwrap()
    });
    let held = Issued::read(&mut vm, held_val);
    step_to_ip(&mut vm, ips.strong_read, "control StrongRead");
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
    distinct_carrier(&strong.value, &held.value);
    // Three Arc::ptr_eq anchors on the strong-table lane: the staged write,
    // the owner pushed for the read, and the read result.
    let mut strong_ptr_eq = 0usize;
    strong_ptr_eq += 1; // the staged `strong[1] = strong` write keeps the carrier
    let tail = host_call_stack_tail(&vm, PENDING_READ_HOST, 2).to_vec();
    same_carrier(&tail[0], &strong.value);
    strong_ptr_eq += 1; // the read owner is the same Arc
    assert_eq!(tail[1], Value::Float(1.0));
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    let read_back = vm.stack().last().unwrap().clone();
    same_carrier(&read_back, &strong.value);
    strong_ptr_eq += 1; // the read result is the same Arc
    assert_eq!(strong_ptr_eq, 3, "three strong-table Arc::ptr_eq anchors");
    assert_eq!(snapshot(&mut vm), staged);
    run_single_steps_to_halt(&mut vm, "control Halt");
    assert_eq!(vm.stack(), &[Value::Float(2.0)]);
    println!("lane_A halt=[Float(2.0)] second_collect=false writes=1 strong_table_arc_ptr_eq=3");
}

/// Control two: `recollect.lua` clears the refilled key a second time and never
/// writes it back, so the read returns nil and the terminal is 1.0.
fn lane_r_no_second_refill() {
    let program = roundtrip(&compile(&recollect_fixture()));
    let ips = lane_r_ips(&program);
    let (_, weak_slot) = decoded_read_owner_load(&program, ips.weak_read);
    let mut vm = production_vm(program.clone(), Collection::Enabled);
    step_to_ip(&mut vm, ips.setup, "laneR Setup");
    let weak = {
        let value = vm.locals()[usize::from(weak_slot)].clone();
        Issued::read(&mut vm, value)
    };
    step_to_ip(&mut vm, ips.collect2, "laneR Collect2");
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.published_released2);
    let gap = inspect(&mut vm, |heap| {
        assert_eq!(heap.number_value(weak.table, 1.0), Ok(Value::Null));
        heap.number_cursor_gap(weak.table, 1.0)
    });
    assert_eq!(
        gap,
        Some((2, weak.table.generation())),
        "lane R leaves the second clear as an unfilled gap"
    );
    step_to_ip(&mut vm, ips.weak_read, "laneR WeakRead");
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.stack().last(), Some(&Value::Null));
    run_single_steps_without_ip(&mut vm, ips.strong_read, "laneR Halt");
    assert_eq!(vm.stack(), &[Value::Float(1.0)]);
    inspect(&mut vm, |heap| {
        assert_eq!(heap.number_cursor_gap(weak.table, 1.0), gap);
        assert_eq!(heap.number_value(weak.table, 1.0), Ok(Value::Null));
    });
    println!(
        "lane_R halt=[Float(1.0)] second_collect=true second_write=false weak[1]=gap(Float(1.0) untouched)"
    );
}

/// Control three: the same refill-twice source under a disabled collector.
/// Neither collection runs, `weak[1]` keeps the live `orphan` until the first
/// refill, and both lanes end at `[Float(3.0)]` because nothing was cleared:
/// the end-to-end scalar cannot tell lane B and lane D apart.
fn disabled_lane(program: Program, ips: &Ips, weak_slot: u8, strong_slot: u8, pre: Point) {
    let mut vm = bind_vm(program, Collection::Disabled, HeapLimits::production());
    step_to_ip(&mut vm, ips.setup, "disabled Setup");
    let tables = Tables::read_at_setup(&mut vm, weak_slot, strong_slot);
    let setup_snap = observe(&mut vm, "disabled", "Setup", &tables, &[], pre);
    step_to_ip(&mut vm, ips.scope_exited, "disabled ScopeExited");
    assert_eq!(
        observe(&mut vm, "disabled", "ScopeExited", &tables, &[], pre),
        setup_snap
    );
    step_to_ip(&mut vm, ips.collect1, "disabled Collect1");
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

    // RefillA entry: no collection, no gap, `weak[1]` is still the live orphan.
    step_to_ip(&mut vm, ips.refill_a_write, "disabled RefillAEntry");
    let tail = host_call_stack_tail(&vm, SET_EDGE_HOST, 3).to_vec();
    same_carrier(&tail[0], &tables.weak.value);
    assert_eq!(tail[1], Value::Float(1.0));
    let first = Issued::read(&mut vm, tail[2].clone());
    inspect(&mut vm, |heap| {
        let weak1 = heap.number_value(tables.weak.table, 1.0).unwrap();
        same_carrier(&weak1, &tables.orphan.value);
        assert_eq!(heap.number_cursor_gap(tables.weak.table, 1.0), None);
    });
    let a_entry = observe(
        &mut vm,
        "disabled",
        "RefillAEntry",
        &tables,
        &[],
        Point {
            live_nodes: 6,
            live_edges: 6,
            edge_slots: 6,
            ..pre
        },
    );
    assert_eq!((a_entry.0.live_edges, a_entry.0.edge_slots), (6, 6));

    // The first commit is a live overwrite: `(false,false)`, no gap transfer.
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.refill_a_scope_exited);
    inspect(&mut vm, |heap| {
        let weak1 = heap.number_value(tables.weak.table, 1.0).unwrap();
        same_carrier(&weak1, &first.value);
        assert_eq!(heap.number_cursor_gap(tables.weak.table, 1.0), None);
    });
    let a_committed_point = Point {
        live_nodes: 6,
        live_edges: 6,
        edge_slots: 6,
        ..pre
    };
    let a_committed = observe(
        &mut vm,
        "disabled",
        "RefillACommit",
        &tables,
        &[],
        a_committed_point,
    );
    assert_eq!((a_committed.0.live_edges, a_committed.0.edge_slots), (6, 6));
    assert_eq!((a_committed.1, a_committed.2), (a_entry.1, a_entry.2));

    // The disabled second collect changes nothing at all.
    step_to_ip(&mut vm, ips.collect2, "disabled Collect2");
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
                ..a_committed_point
            },
        ),
        a_committed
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
            a_committed_point
        ),
        a_committed
    );
    inspect(&mut vm, |heap| {
        let weak1 = heap.number_value(tables.weak.table, 1.0).unwrap();
        same_carrier(&weak1, &first.value);
        assert_eq!(heap.number_cursor_gap(tables.weak.table, 1.0), None);
    });

    // RefillB entry: `second` is allocated on top of the still-live first
    // carrier, so the graph grows to 7 live nodes / 7 occupied slots.
    step_to_ip(&mut vm, ips.refill_b_write, "disabled RefillBEntry");
    let tail = host_call_stack_tail(&vm, SET_EDGE_HOST, 3).to_vec();
    same_carrier(&tail[0], &tables.weak.value);
    assert_eq!(tail[1], Value::Float(1.0));
    let second = Issued::read(&mut vm, tail[2].clone());
    distinct_carrier(&second.value, &first.value);
    inspect(&mut vm, |heap| {
        let weak1 = heap.number_value(tables.weak.table, 1.0).unwrap();
        same_carrier(&weak1, &first.value);
        assert_eq!(heap.number_cursor_gap(tables.weak.table, 1.0), None);
    });
    let b_entry = observe(
        &mut vm,
        "disabled",
        "RefillBEntry",
        &tables,
        &[],
        Point {
            live_nodes: 7,
            live_edges: 7,
            edge_slots: 7,
            ..pre
        },
    );
    assert_eq!((b_entry.0.live_edges, b_entry.0.edge_slots), (7, 7));
    assert_eq!(
        b_entry.2,
        a_committed.2 + 1,
        "second added one table resource"
    );

    // The second commit is another live overwrite.
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.refill_b_scope_exited);
    inspect(&mut vm, |heap| {
        let weak1 = heap.number_value(tables.weak.table, 1.0).unwrap();
        same_carrier(&weak1, &second.value);
        assert_eq!(heap.number_cursor_gap(tables.weak.table, 1.0), None);
    });
    let b_committed_point = Point {
        live_nodes: 7,
        live_edges: 7,
        edge_slots: 7,
        ..pre
    };
    let b_committed = observe(
        &mut vm,
        "disabled",
        "RefillBCommit",
        &tables,
        &[],
        b_committed_point,
    );
    assert_eq!((b_committed.0.live_edges, b_committed.0.edge_slots), (7, 7));
    assert_eq!((b_committed.1, b_committed.2), (b_entry.1, b_entry.2));

    // Both reads see values; the end-to-end scalar is 3.0 on this lane too.
    step_to_ip(&mut vm, ips.weak_read, "disabled WeakRead");
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    same_carrier(vm.stack().last().unwrap(), &second.value);
    step_to_ip(&mut vm, ips.strong_read, "disabled StrongRead");
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    same_carrier(vm.stack().last().unwrap(), &tables.held.value);
    run_single_steps_to_halt(&mut vm, "disabled Halt");
    assert_eq!(vm.stack(), &[Value::Float(3.0)]);
    assert_eq!(
        observe(&mut vm, "disabled", "Halt", &tables, &[], b_committed_point),
        b_committed
    );
    tables.orphan.assert_live(&mut vm);
    assert_eq!(b_committed.3, None, "lane D never records a weak[1] gap");
    inspect(&mut vm, |heap| {
        assert_eq!(heap.number_cursor_gap(tables.weak.table, 1.0), None);
        let weak1 = heap.number_value(tables.weak.table, 1.0).unwrap();
        same_carrier(&weak1, &second.value);
    });
    println!(
        "lane_D disabled_collection collections=0 cleared=0 closes=0 gap=None strong_read=held live/occupied 5->6->7 halt=[Float(3.0)]"
    );
}

#[test]
fn refill_twice_rewrites_the_same_cursor_gap_record_twice() {
    let program = roundtrip(&compile(&fixture("refill-twice")));
    let ips = refill_twice_ips(&program);
    let (_, weak_slot) = decoded_read_owner_load(&program, ips.weak_read);
    let (_, strong_slot) = decoded_read_owner_load(&program, ips.strong_read);

    // Main lane: the recorded gap index survives the first refill, the second
    // clear and the second refill as the same (index, owner generation).
    let mut vm = production_vm(program.clone(), Collection::Enabled);
    step_to_ip(&mut vm, ips.setup, "reuse Setup");
    let tables = Tables::read_at_setup(&mut vm, weak_slot, strong_slot);
    step_to_ip(&mut vm, ips.collect1, "reuse Collect1");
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

    for (index, write_ip, commit_ip) in [
        (0usize, ips.refill_a_write, ips.refill_a_scope_exited),
        (1, ips.refill_b_write, ips.refill_b_scope_exited),
    ] {
        step_to_ip(&mut vm, write_ip, "reuse refill write");
        let tail = host_call_stack_tail(&vm, SET_EDGE_HOST, 3).to_vec();
        same_carrier(&tail[0], &tables.weak.value);
        assert_eq!(tail[1], Value::Float(1.0));
        let carrier = Issued::read(&mut vm, tail[2].clone());
        assert_eq!(
            inspect(&mut vm, |heap| heap
                .number_cursor_gap(tables.weak.table, 1.0)),
            Some(gap_first),
            "refill {index}: the write still sees the same gap record"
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
            "refill {index}: entry is 4 live / 5 occupied with a nil key"
        );
        assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
        assert_eq!(vm.ip(), commit_ip);
        let reuse = inspect(&mut vm, |heap| {
            let weak1 = heap.number_value(tables.weak.table, 1.0).unwrap();
            let gap = heap.number_cursor_gap(tables.weak.table, 1.0);
            let entries: Vec<(Value, Value)> = {
                let mut out = Vec::new();
                let mut cursor = Value::Null;
                while let Some((key, value)) = heap.next_guest(tables.weak.table, &cursor).unwrap()
                {
                    out.push((key.clone(), value.clone()));
                    cursor = key;
                }
                out
            };
            let (live, occupied) = (heap.stats().live_edges, heap.stats().edge_slots);
            (weak1, gap, entries, live, occupied)
        });
        let (weak1, gap_committed, entries, live_after, occupied_after) = reuse;
        same_carrier(&weak1, &carrier.value);
        assert_eq!(
            gap_committed, None,
            "refill {index}: the recorded gap record became live"
        );
        assert_eq!(
            entries,
            vec![(Value::Float(1.0), carrier.value.clone())],
            "refill {index}: the weak chain holds exactly the one key-1.0 record"
        );
        assert_eq!(occupied_after, 5, "refill {index}: occupied is unchanged");
        assert_eq!(live_after, 5, "refill {index}: the gap became a live edge");
        if index == 0 {
            step_to_ip(&mut vm, ips.collect2, "reuse Collect2");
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
            carrier.assert_closed(&mut vm);
            continue;
        }
    }
    println!(
        "reuse_main gap_record=({},{}) first->second->third unchanged live 4->5->3->4->5 occupied 5->5->4->5->5",
        gap_first.0, gap_first.1
    );

    second_gap_variant(&program, &ips, weak_slot, strong_slot, gap_first);
}

/// A staged second numeric-key value on the same weak table: `weak[2]` is
/// collected into a gap by the first collection, both refill writes touch only
/// key `1.0`, and the second collection must not recount the already-gap key-2
/// record (the delta is exactly the re-cleared key-1 record).
fn second_gap_variant(
    program: &Program,
    ips: &Ips,
    weak_slot: u8,
    strong_slot: u8,
    weak1_gap_first: (u32, u32),
) {
    let mut vm = production_vm(program.clone(), Collection::Enabled);
    step_to_ip(&mut vm, ips.setup, "variant Setup");
    let tables = Tables::read_at_setup(&mut vm, weak_slot, strong_slot);
    step_to_ip(&mut vm, ips.scope_exited, "variant ScopeExited");
    let seed = edit_heap(&mut vm, |heap| heap.alloc());
    edit_heap(&mut vm, |heap| {
        heap.set_number_edge(tables.weak.table, 2.0, seed)
    });
    assert_eq!(
        inspect(&mut vm, |heap| heap.stats().edge_slots),
        6,
        "the staged key-2 record fills the sixth edge slot"
    );

    step_to_ip(&mut vm, ips.collect1, "variant Collect1");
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

    step_to_ip(&mut vm, ips.refill_a_write, "variant RefillAWrite");
    let tail = host_call_stack_tail(&vm, SET_EDGE_HOST, 3).to_vec();
    assert_eq!(tail[1], Value::Float(1.0));
    let first = Issued::read(&mut vm, tail[2].clone());
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.refill_a_scope_exited);
    let after_a_commit = snapshot(&mut vm).1.weak_values_cleared;
    assert_eq!(
        after_a_commit, cleared_first,
        "the refill is not a clearing"
    );
    inspect(&mut vm, |heap| {
        let weak1 = heap.number_value(tables.weak.table, 1.0).unwrap();
        same_carrier(&weak1, &first.value);
    });
    assert_eq!(
        inspect(&mut vm, |heap| heap
            .number_cursor_gap(tables.weak.table, 2.0)),
        Some(weak2_gap_first),
        "the key-2 gap is untouched by the first refill"
    );

    step_to_ip(&mut vm, ips.collect2, "variant Collect2");
    let packed2 = read_packed_roots(&mut vm, &tables);
    assert_eq!(packed2.len(), 3);
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.published_released2);
    let cleared_second = snapshot(&mut vm).1.weak_values_cleared;
    assert_eq!(
        cleared_second,
        cleared_first + 1,
        "the second collection adds exactly the re-cleared key-1 record, not a key-2 recount"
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

    // The second refill touches only key 1.0 and does not move the key-2 gap.
    step_to_ip(&mut vm, ips.refill_b_write, "variant RefillBWrite");
    let tail = host_call_stack_tail(&vm, SET_EDGE_HOST, 3).to_vec();
    assert_eq!(tail[1], Value::Float(1.0));
    let second = Issued::read(&mut vm, tail[2].clone());
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert_eq!(vm.ip(), ips.refill_b_scope_exited);
    let cleared_after_b = snapshot(&mut vm).1.weak_values_cleared;
    assert_eq!(
        cleared_after_b, cleared_second,
        "the second refill is not a clearing"
    );
    assert_eq!(
        (cleared_first, cleared_second, cleared_after_b),
        (2, 3, 3),
        "variant weak_values_cleared is exactly 2 -> 3 -> 3"
    );
    inspect(&mut vm, |heap| {
        let weak1 = heap.number_value(tables.weak.table, 1.0).unwrap();
        same_carrier(&weak1, &second.value);
        assert_eq!(
            heap.number_cursor_gap(tables.weak.table, 2.0),
            Some(weak2_gap_first)
        );
    });
    println!(
        "reuse_variant weak2_gap=({},{}) unchanged weak1_gap=({},{}) unchanged cleared {}->{}->{}",
        weak2_gap_first.0,
        weak2_gap_first.1,
        weak1_gap_first.0,
        weak1_gap_first.1,
        cleared_first,
        cleared_second,
        cleared_after_b
    );
}

#[test]
fn refill_twice_reads_the_same_sealed_target_in_three_states() {
    let refill_twice = fs::read_to_string(fixture("refill-twice")).unwrap();
    let recollect = fs::read_to_string(recollect_fixture()).unwrap();
    let refill = fs::read_to_string(refill_fixture()).unwrap();
    let lane_b_plan = plan::seal_source(&refill_twice, &catalog()).expect("refill-twice seals");
    let lane_r_plan = plan::seal_source(&recollect, &catalog()).expect("recollect seals");
    let lane_a_plan = plan::seal_source(&refill, &catalog()).expect("refill seals");
    let read_calls = |planned: &plan::PlannedUnit| {
        planned
            .calls()
            .iter()
            .filter(|call| call.target.name == PENDING_READ_HOST)
            .cloned()
            .collect::<Vec<_>>()
    };
    let lane_b_reads = read_calls(&lane_b_plan);
    let lane_r_reads = read_calls(&lane_r_plan);
    let lane_a_reads = read_calls(&lane_a_plan);
    assert_eq!(
        (lane_b_reads.len(), lane_r_reads.len(), lane_a_reads.len()),
        (2, 2, 2)
    );
    for (state, lane) in [
        ("3.0", &lane_b_reads),
        ("1.0", &lane_r_reads),
        ("2.0", &lane_a_reads),
    ] {
        for (expected, actual) in lane_b_reads.iter().zip(lane.iter()) {
            assert_eq!(
                expected.target, actual.target,
                "{state}: same sealed read target"
            );
            assert_eq!(
                expected.target.schema.fingerprint, actual.target.schema.fingerprint,
                "{state}: same schema fingerprint"
            );
            assert_eq!(expected.target.params, vec![Host::Unknown, Host::Float]);
            assert_eq!(expected.target.return_type, Host::Unknown);
        }
    }
    println!("three_states read_target=identical states=3.0,1.0,2.0");

    // Lane B: the read returns the B carrier and both reads execute.
    let program = roundtrip(&compile(&fixture("refill-twice")));
    let ips = refill_twice_ips(&program);
    let (_, weak_slot) = decoded_read_owner_load(&program, ips.weak_read);
    let (_, strong_slot) = decoded_read_owner_load(&program, ips.strong_read);
    let mut vm = production_vm(program.clone(), Collection::Enabled);
    step_to_ip(&mut vm, ips.weak_read, "lane B weak read");
    let tail = host_call_stack_tail(&vm, PENDING_READ_HOST, 2).to_vec();
    let weak = Issued::read(&mut vm, tail[0].clone());
    same_carrier(&tail[0], &weak.value);
    assert_eq!(tail[1], Value::Float(1.0));
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    assert!(matches!(vm.stack().last(), Some(Value::Array(_))));
    let b_carrier = vm.stack().last().unwrap().clone();
    let b = Issued::read(&mut vm, b_carrier);
    inspect(&mut vm, |heap| {
        let weak1 = heap.number_value(weak.table, 1.0).unwrap();
        same_carrier(&weak1, &b.value);
    });
    assert!(matches!(
        inspect(&mut vm, |heap| heap.stats().collections),
        2
    ));
    step_to_ip(&mut vm, ips.strong_read, "lane B strong read");
    let tail = host_call_stack_tail(&vm, PENDING_READ_HOST, 2).to_vec();
    let strong = local_table(&mut vm, strong_slot);
    same_carrier(&tail[0], &strong.value);
    assert_eq!(tail[1], Value::Float(1.0));
    assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
    run_single_steps_to_halt(&mut vm, "lane B Halt");
    assert_eq!(vm.stack(), &[Value::Float(3.0)]);
    println!(
        "two_generations laneB weak_read=B halt={:?} strong_read_executed=true",
        vm.stack()
    );

    // Branch control A: overwrite `weak[1]` with `held` at the weak-read IP.
    {
        let (mut vm, weak, held, _second) = staged_b(&program, &ips, strong_slot);
        step_to_ip(&mut vm, ips.weak_read, "case A weak read");
        edit_heap(&mut vm, |heap| {
            heap.set_number_edge(weak.table, 1.0, held.table)
        });
        assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
        same_carrier(vm.stack().last().unwrap(), &held.value);
        step_to_ip(&mut vm, ips.strong_read, "case A strong read");
        assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
        run_single_steps_to_halt(&mut vm, "case A Halt");
        assert_eq!(vm.stack(), &[Value::Float(3.0)]);
        println!("case_A weak_read=held halt=[Float(3.0)]");
    }

    // Branch control B: clear `weak[1]` at the weak-read IP.
    {
        let (mut vm, weak, _held, _second) = staged_b(&program, &ips, strong_slot);
        step_to_ip(&mut vm, ips.weak_read, "case B weak read");
        edit_heap(&mut vm, |heap| heap.clear_number_edge(weak.table, 1.0));
        assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
        assert_eq!(vm.stack().last(), Some(&Value::Null));
        run_single_steps_without_ip(&mut vm, ips.strong_read, "case B short circuit");
        assert_eq!(vm.stack(), &[Value::Float(1.0)]);
        println!("case_B weak_read=Null halt=[Float(1.0)]");
    }

    // Branch control C: the second refill key is rewritten to 2.0 in the
    // decoded bytecode, so the second carrier lands on `weak[2]`; key 1 stays
    // nil.
    {
        let staged = rewrite_const_at(&program, 338, 1.0, 2.0);
        assert_ne!(
            vm::vmbc::encode_program(&staged).unwrap(),
            vm::vmbc::encode_program(&program).unwrap()
        );
        let mut vm = production_vm(staged, Collection::Enabled);
        step_to_ip(&mut vm, ips.refill_b_write, "case C second write");
        let weak = local_table(&mut vm, weak_slot);
        let tail = host_call_stack_tail(&vm, SET_EDGE_HOST, 3).to_vec();
        same_carrier(&tail[0], &weak.value);
        assert_eq!(
            tail[1],
            Value::Float(2.0),
            "rewritten key comes from the operand"
        );
        let second = Issued::read(&mut vm, tail[2].clone());
        assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
        inspect(&mut vm, |heap| {
            let weak2 = heap.number_value(weak.table, 2.0).unwrap();
            same_carrier(&weak2, &second.value);
            assert_eq!(heap.number_value(weak.table, 1.0), Ok(Value::Null));
        });
        step_to_ip(&mut vm, ips.weak_read, "case C weak read");
        assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
        assert_eq!(vm.stack().last(), Some(&Value::Null));
        run_single_steps_without_ip(&mut vm, ips.strong_read, "case C short circuit");
        assert_eq!(vm.stack(), &[Value::Float(1.0)]);
        println!("case_C second_write_key=2.0 weak_read=Null halt=[Float(1.0)]");
    }

    // Branch control D: only the decoded weak-read key constant is rewritten to
    // 2.0; nothing is stored at `weak[2]`, so the read is nil.
    {
        let staged = rewrite_read_key_const(&program, ips.weak_read, 2.0);
        assert_ne!(
            vm::vmbc::encode_program(&staged).unwrap(),
            vm::vmbc::encode_program(&program).unwrap()
        );
        let mut vm = production_vm(staged, Collection::Enabled);
        step_to_ip(&mut vm, ips.weak_read, "case D weak read");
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
        assert_eq!(vm.stack().last(), Some(&Value::Null));
        run_single_steps_without_ip(&mut vm, ips.strong_read, "case D short circuit");
        assert_eq!(vm.stack(), &[Value::Float(1.0)]);
        println!("case_D weak_read_key=Float(2.0) weak_read=Null halt=[Float(1.0)]");
    }

    // Branch control E1: a reclaimed owner carrier faults the read.
    {
        let mut vm = production_vm(program.clone(), Collection::Enabled);
        step_to_ip(&mut vm, ips.setup, "case E1 setup");
        let tables = Tables::read_at_setup(&mut vm, weak_slot, strong_slot);
        step_to_ip(&mut vm, ips.collect1, "case E1 collect");
        let before_cols = snapshot(&mut vm).0.collections;
        assert_eq!(step_checked(&mut vm, "step"), VmStatus::Yielded);
        assert_eq!(vm.ip(), ips.published_released1);
        assert_eq!(snapshot(&mut vm).0.collections, before_cols + 1);
        tables.orphan.assert_closed(&mut vm);
        let (owner_load_ip, _) = decoded_read_owner_load(&program, ips.weak_read);
        step_to_ip(&mut vm, owner_load_ip, "case E1 owner load");
        vm.set_local(weak_slot, tables.orphan.value.clone())
            .unwrap();
        step_to_ip(&mut vm, ips.weak_read, "case E1 weak read");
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

    // Branch control E2: a non-finite numeric key faults the read.
    for bad_key in [f64::NAN, f64::INFINITY] {
        let bad = rewrite_read_key_const(&program, ips.weak_read, bad_key);
        let mut vm = production_vm(bad, Collection::Enabled);
        step_to_ip(&mut vm, ips.weak_read, "case E2 weak read");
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

/// Run to the second refill write, capture the weak/held/second carriers,
/// commit the write and leave the VM at the instruction just after it.
fn staged_b(program: &Program, ips: &Ips, strong_slot: u8) -> (Vm, Issued, Issued, Issued) {
    let mut vm = production_vm(program.clone(), Collection::Enabled);
    step_to_ip(&mut vm, ips.refill_b_write, "stage B write");
    let tail = host_call_stack_tail(&vm, SET_EDGE_HOST, 3).to_vec();
    let weak = Issued::read(&mut vm, tail[0].clone());
    let second = Issued::read(&mut vm, tail[2].clone());
    let strong = local_table(&mut vm, strong_slot);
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
        same_carrier(&weak1, &second.value);
    });
    (vm, weak, held, second)
}
