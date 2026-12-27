//! Exact bytecode proof and synchronous owned hosts for one numeric cell.
use super::*;
use heap::{CellValue, ClosureRef, UpvalueRef};
use std::sync::Weak;
use vm::vm::{VmExecutionFrameSnapshot, VmFrameContinuation};
use vm::{CaptureBindingMode, Program};

pub(crate) const WRITE: &str = "lua_internal::write_mutable_number_upvalue";
pub(crate) const READ: &str = "lua_internal::read_mutable_number_upvalue";
pub(crate) const ISSUE: &str = "lua_internal::issue_mutable_number_upvalue";
pub(crate) const HELD: &str = "lua_internal::collect_mutable_number_upvalue_held";
pub(crate) const RETIRED: &str = "lua_internal::collect_mutable_number_upvalue_retired";

type Spec = (
    &'static str,
    Vec<(&'static str, HostTypeSchema)>,
    HostTypeSchema,
);

pub(crate) fn specs() -> [Spec; 5] {
    use HostTypeSchema::{Callable, Float, Null};
    let callable = || Callable {
        params: vec![],
        result: Box::new(Float),
    };
    [
        (WRITE, vec![("sample", Float), ("replacement", Float)], Null),
        (READ, vec![("capture", Float)], Float),
        (
            ISSUE,
            vec![("callable", callable()), ("initial", Float)],
            Null,
        ),
        (HELD, vec![("callable", callable())], Float),
        (RETIRED, vec![], Float),
    ]
}

pub(crate) fn catalog() -> Result<HostApiCatalog, VmError> {
    super::build_mutable_number_upvalue_catalog()
}

#[derive(Clone, Copy)]
pub(super) enum Site {
    Write,
    Read,
    Issue,
    Held,
    Retired,
}
pub(super) const OPERATIONS: [(Site, &str); 5] = [
    (Site::Write, WRITE),
    (Site::Read, READ),
    (Site::Issue, ISSUE),
    (Site::Held, HELD),
    (Site::Retired, RETIRED),
];

#[derive(Clone, Copy, Debug)]
pub(crate) struct Proof {
    pub(crate) source: usize,
    pub(crate) callable: usize,
    pub(crate) a: usize,
    pub(crate) b: usize,
    pub(crate) capture: u8,
    pub(crate) sample: usize,
    pub(crate) write: usize,
    pub(crate) read: usize,
    pub(crate) issue: usize,
    pub(crate) held: usize,
    pub(crate) retired: usize,
    pub(crate) returns: [usize; 2],
    pub(crate) child_locals: usize,
}

// Pinned Core lowering of the only admitted program. Each row is one
// complete instruction; Null indices and slot stores are part of the proof.
#[rustfmt::skip]
const ROOT: &[u8] = &[
    2, 0, 0, 0, 0, // Ldc Float(1)
    16, 0,          // Stloc source
    2, 1, 0, 0, 0, // Ldc Int(0): prototype id
    17, 165, 255, 0, // ArrayNew
    15, 0,          // Ldloc source
    17, 166, 255, 2, // ArrayPush
    17, 148, 255, 2, // BindCallable
    16, 1,          // Stloc callable
    15, 1, 15, 0,   // Stage callable and initial value
    2, 1, 0, 0, 0, // Ldc Int(0): source slot
    17, 147, 255, 1, // DetachLocal
    17, 2, 0, 2,    // Issue
    16, 4,          // Stloc discard
    15, 1, 25, 0,   // Ldloc callable; CallValue 0
    16, 2,          // Stloc a
    2, 2, 0, 0, 0, 16, 4, // Clear discard
    15, 1, 17, 3, 0, 1,   // Ldloc callable; G1
    16, 4,          // Stloc discard
    15, 1, 25, 0,   // Ldloc callable; CallValue 0
    16, 3,          // Stloc b
    2, 3, 0, 0, 0, 16, 1, // Clear callable
    2, 4, 0, 0, 0, 16, 4, // Clear discard
    2, 5, 0, 0, 0, 16, 6, // Clear root copy of sample
    2, 6, 0, 0, 0, 16, 7, // Clear root copy of child discard
    2, 7, 0, 0, 0, 16, 1, // Clear callable
    17, 4, 0, 0, 16, 4,   // G2; Stloc discard
    2, 8, 0, 0, 0, 16, 4, // Clear discard
    15, 2, 15, 3, 3,      // Ldloc a; Ldloc b; Add
    2, 9, 0, 0, 0, 16, 2, // Clear a
    2, 10, 0, 0, 0, 16, 3, // Clear b
    1,                    // Ret
];
#[rustfmt::skip]
const CHILD: &[u8] = &[
    15, 5, 16, 6,          // Sample the capture
    15, 6, 15, 6,          // Stage sample and addition operand
    2, 0, 0, 0, 0, 3,     // Ldc Float(1); Add
    17, 0, 0, 2, 16, 7,   // Write; Stloc child discard
    15, 5, 17, 1, 0, 1, 1, // Reload capture; Read; Ret
];

/// Certify both complete regions and their independent binding metadata.
pub(crate) fn certify(p: &Program) -> Option<Proof> {
    let [root, child] = p.function_regions.as_slice() else {
        return None;
    };
    let [function] = p.script_functions.as_slice() else {
        return None;
    };
    let [proto] = p.callable_prototypes.as_slice() else {
        return None;
    };
    let split = ROOT.len();
    if p.code.get(..split) != Some(ROOT)
        || p.code.get(split..) != Some(CHILD)
        || p.constants.as_slice()
            != [
                Value::Float(1.0),
                Value::Int(0),
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
            ]
        || p.local_count != 8
        || proto.frame_local_count != 8
        || !p.exported_callables.is_empty()
        || !p.root_callable_bindings.is_empty()
        || (root.start_ip, root.end_ip, root.prototype_id) != (0, split as u32, None)
        || (child.start_ip, child.end_ip, child.prototype_id)
            != (split as u32, p.code.len() as u32, Some(0))
        || (function.entry_ip, function.end_ip) != (child.start_ip, child.end_ip)
        || proto.kind != CallableKind::Closure
        || proto.target != CallableTarget::ScriptFunction(0)
        || proto.arity != 0
        || !proto.parameter_slots.is_empty()
        || proto.self_slot.is_some()
        || proto.capture_source_slots != [0]
        || proto.capture_slots != [5]
        || proto.capture_modes != [CaptureBindingMode::BorrowMut]
        || proto.schema
            != Some(TypeSchema::Callable {
                params: vec![],
                result: Box::new(TypeSchema::Float),
            })
    {
        return None;
    }
    let private = catalog().ok()?;
    let schemas = p.host_import_schemas();
    if p.imports.len() != OPERATIONS.len() || schemas.len() != OPERATIONS.len() {
        return None;
    }
    for (i, (_, name)) in OPERATIONS.into_iter().enumerate() {
        let want = HostImportSchema::from_function(&private, private.function(name)?);
        if p.imports[i].name != name
            || usize::from(p.imports[i].arity) != want.arity()
            || schemas[i].as_ref() != Some(&want)
        {
            return None;
        }
    }
    Some(Proof {
        source: 0,
        callable: 1,
        a: 2,
        b: 3,
        capture: 5,
        sample: 6,
        write: split + 18,
        read: split + 26,
        issue: 45,
        held: 66,
        retired: 113,
        returns: [51, 72],
        child_locals: proto.frame_local_count,
    })
}

#[derive(Clone)]
struct Ticket {
    proof: Proof,
    closure: ClosureRef,
    cell: UpvalueRef,
    callable: Weak<CallableValue>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Phase {
    #[default]
    Unissued,
    Issued,
    FirstWritten,
    FirstRead,
    Held,
    SecondWritten,
    SecondRead,
    Completed,
    Retired,
}

#[derive(Default)]
pub(super) struct State {
    phase: Phase,
    ticket: Option<Ticket>,
}
impl State {
    pub(super) fn retire(&mut self) {
        if self.phase != Phase::Unissued {
            self.phase = Phase::Retired;
            self.ticket = None;
        }
    }
}

fn state<'a>(host: &'a HostContext<'_>) -> Result<&'a State, VmError> {
    host.scope_state::<RuntimeState>()
        .map(|s| &s.mutable_number_upvalue)
        .ok_or_else(|| fault("mutable number upvalue owner missing"))
}

fn owned_state<'a>(host: &'a mut HostContext<'_>) -> &'a mut State {
    &mut host
        .scope_state_mut::<RuntimeState>()
        .expect("checked mutable upvalue owner")
        .mutable_number_upvalue
}

#[cfg(test)]
#[allow(dead_code)] // This module is also included by the heap-only test target.
pub(crate) fn observe(vm: &mut Vm) -> (Phase, Option<(ClosureRef, UpvalueRef)>) {
    let host = vm.host_context();
    state(&host).map_or((Phase::Unissued, None), |s| {
        (s.phase, s.ticket.as_ref().map(|t| (t.closure, t.cell)))
    })
}

#[cfg(test)]
#[allow(dead_code)] // This module is also included by the heap-only test target.
pub(crate) fn wrong_phase_for_test(vm: &mut Vm) {
    owned_state(&mut vm.host_context()).phase = Phase::SecondWritten;
}

fn ticket(call: &mut OwnedHostCall<'_>) -> Result<(Ticket, Phase), VmError> {
    let host = call.vm().host_context();
    let state = state(&host)?;
    Ok((
        state
            .ticket
            .clone()
            .ok_or_else(|| fault("mutable number upvalue not issued"))?,
        state.phase,
    ))
}

fn root_frame(vm: &Vm, frames: &[VmExecutionFrameSnapshot], ip: usize) -> bool {
    vm.ip() == ip
        && vm.stack().is_empty()
        && matches!(frames.first(), Some(root)
        if root.continuation == VmFrameContinuation::Halt && root.prototype_id.is_none()
            && root.local_base == 0 && root.local_count == vm.program().local_count && root.operand_stack_base == 0)
}

fn at_root(vm: &Vm, ip: usize) -> bool {
    let frames = vm.execution_frames();
    root_frame(vm, &frames, ip)
        && frames.len() == 1
        && vm.call_depth() == 1
        && vm.locals().len() == vm.program().local_count
}

fn child_at(vm: &Vm, p: Proof, ip: usize) -> Result<(usize, usize), VmError> {
    let frames = vm.execution_frames();
    let [root, child] = frames.as_slice() else {
        return Err(fault("mutable number upvalue child frame missing"));
    };
    let VmFrameContinuation::ResumeBytecode { return_ip } = child.continuation else {
        return Err(fault("mutable number upvalue child continuation missing"));
    };
    need(
        root_frame(vm, &frames, ip)
            && vm.call_depth() == 2
            && child.prototype_id == Some(0)
            && child.local_base == root.local_count
            && child.local_count == p.child_locals
            && child.operand_stack_base == 0
            && vm.locals().len() == child.local_base + child.local_count,
        "mutable number upvalue child frame mismatch",
    )?;
    let ordinal = p
        .returns
        .iter()
        .position(|&ip| ip == return_ip)
        .ok_or_else(|| fault("mutable number upvalue child continuation mismatch"))?;
    Ok((ordinal, child.local_base))
}

fn cleared(vm: &Vm, slot: usize) -> bool {
    matches!(vm.locals().get(slot), Some(Value::Null))
}
fn float_at(vm: &Vm, slot: usize, expected: f64) -> bool {
    matches!(vm.locals().get(slot), Some(Value::Float(found)) if found.to_bits() == expected.to_bits())
}
fn local_callable(vm: &Vm, t: &Ticket) -> bool {
    matches!(vm.locals().get(t.proof.callable), Some(Value::Callable(f)) if Weak::ptr_eq(&Arc::downgrade(f), &t.callable))
}
fn need(ok: bool, message: &str) -> Result<(), VmError> {
    ok.then_some(()).ok_or_else(|| fault(message))
}

fn phase(actual: Phase, expected: Phase, operation: &str) -> Result<(), VmError> {
    if actual == expected {
        Ok(())
    } else {
        Err(fault(format!(
            "mutable number upvalue WrongPhase {operation}: expected {expected:?}, actual {actual:?}"
        )))
    }
}
fn mirror_identity(h: &LuaHeap, t: &Ticket) -> Result<(), VmError> {
    let callable = h.closure_callable(t.closure).map_err(heap_fault)?;
    need(
        Weak::ptr_eq(&Arc::downgrade(&callable), &t.callable)
            && h.upvalue_of(t.closure).map_err(heap_fault)? == t.cell,
        "mutable number upvalue graph identity mismatch",
    )
}
fn read_number(h: &LuaHeap, t: &Ticket, expected: f64) -> Result<f64, VmError> {
    mirror_identity(h, t)?;
    let value = match h.read_cell(t.closure).map_err(heap_fault)? {
        Some(CellValue::Scalar(Value::Float(value))) => value,
        Some(_) => return Err(heap_fault(HeapError::WrongKind)),
        None => return Err(heap_fault(HeapError::StaleHandle)),
    };
    need(
        value.to_bits() == expected.to_bits(),
        "mutable number upvalue mirror value mismatch",
    )?;
    Ok(value)
}

pub(super) struct Adapter(pub(super) Site);
impl HostOwnedFunction for Adapter {
    fn call(&mut self, call: &mut OwnedHostCall<'_>) -> Result<CallOutcome, VmError> {
        let value = match self.0 {
            Site::Issue => issue(call),
            Site::Write => write(call),
            Site::Read => read(call),
            Site::Held => collect(call, true),
            Site::Retired => collect(call, false),
        }?;
        Ok(CallOutcome::Return(CallReturn::one(value)))
    }
}

fn issue(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let vm = call.vm_ref();
    let p =
        certify(vm.program()).ok_or_else(|| fault("uncertified mutable number upvalue program"))?;
    let [Value::Callable(f), Value::Float(init)] = call.args() else {
        return Err(fault("mutable number upvalue issue arguments"));
    };
    need(
        at_root(vm, p.issue)
            && cleared(vm, p.source)
            && init.to_bits() == 1.0f64.to_bits()
            && f.kind == CallableKind::Closure
            && f.prototype_id == 0
            && f.env.is_some()
            && matches!(vm.locals().get(p.callable), Some(Value::Callable(local)) if Arc::ptr_eq(local, f)),
        "mutable number upvalue issue site or identity",
    )?;
    let f = Arc::clone(f);
    let weak = Arc::downgrade(&f);
    let init = *init;
    let mut host = call.vm().host_context();
    runtime_collection(&mut host)?;
    phase(state(&host)?.phase, Phase::Unissued, "Issue")?;
    let (closure, cell) = heap::with_heap(&mut host, |h| h.alloc_closed_number_capture(f, init))
        .map_err(heap_fault)?;
    *owned_state(&mut host) = State {
        phase: Phase::Issued,
        ticket: Some(Ticket {
            proof: p,
            closure,
            cell,
            callable: weak,
        }),
    };
    Ok(Value::Null)
}

fn write(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let (t, actual) = ticket(call)?;
    let p = t.proof;
    let vm = call.vm_ref();
    let (ordinal, base) = child_at(vm, p, p.write)?;
    let (expected, next, name) = if ordinal == 0 {
        (Phase::Issued, Phase::FirstWritten, "Write1")
    } else {
        (Phase::Held, Phase::SecondWritten, "Write2")
    };
    phase(actual, expected, name)?;
    let [Value::Float(sample), Value::Float(replacement)] = call.args() else {
        return Err(fault("mutable number upvalue write arguments"));
    };
    let replacement = *replacement;
    need(
        cleared(vm, p.source)
            && local_callable(vm, &t)
            && float_at(vm, base + usize::from(p.capture), *sample)
            && float_at(vm, base + p.sample, *sample)
            && replacement.to_bits() == (sample + 1.0).to_bits(),
        "mutable number upvalue write operands",
    )?;
    let sample = *sample;
    let prepared = {
        let host = call.vm().host_context();
        let h = checked_heap(&host)?;
        mirror_identity(h, &t)?;
        h.prepare_number_capture_write(t.closure, t.cell, sample)
            .map_err(heap_fault)?
    };
    call.vm().set_local(p.capture, Value::Float(replacement))?;
    let mut host = call.vm().host_context();
    host.scope_state_mut::<LuaHeap>()
        .expect("prepared Lua heap")
        .apply_number_capture_write(prepared, replacement);
    owned_state(&mut host).phase = next;
    Ok(Value::Null)
}

fn read(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let (t, actual) = ticket(call)?;
    let p = t.proof;
    let vm = call.vm_ref();
    let (ordinal, base) = child_at(vm, p, p.read)?;
    let (expected, next) = if ordinal == 0 {
        (Phase::FirstWritten, Phase::FirstRead)
    } else {
        (Phase::SecondWritten, Phase::SecondRead)
    };
    phase(actual, expected, "Read")?;
    let [Value::Float(value)] = call.args() else {
        return Err(fault("mutable number upvalue read arguments"));
    };
    let value = *value;
    need(
        cleared(vm, p.source)
            && local_callable(vm, &t)
            && float_at(vm, base + usize::from(p.capture), value),
        "mutable number upvalue read operands",
    )?;
    let mut host = call.vm().host_context();
    let result = read_number(checked_heap(&host)?, &t, value)?;
    owned_state(&mut host).phase = next;
    Ok(Value::Float(result))
}

fn collect(call: &mut OwnedHostCall<'_>, held: bool) -> Result<Value, VmError> {
    let (t, actual) = ticket(call)?;
    let p = t.proof;
    let vm = call.vm_ref();
    let (ip, expected, next) = if held {
        (p.held, Phase::FirstRead, Phase::Held)
    } else {
        (p.retired, Phase::SecondRead, Phase::Completed)
    };
    phase(actual, expected, if held { "G1" } else { "G2" })?;
    let valid = match (held, call.args()) {
        (true, [Value::Callable(f)]) => {
            local_callable(vm, &t)
                && Weak::ptr_eq(&Arc::downgrade(f), &t.callable)
                && cleared(vm, p.b)
        }
        (false, []) => cleared(vm, p.callable) && float_at(vm, p.b, 3.0),
        _ => false,
    };
    need(
        valid && at_root(vm, ip) && cleared(vm, p.source) && float_at(vm, p.a, 2.0),
        "mutable number upvalue collection site or operands",
    )?;
    let mut host = call.vm().host_context();
    checked_heap(&host)?
        .check_table_field_idle()
        .map_err(heap_fault)?;
    if matches!(runtime_collection(&mut host)?, Collection::Enabled) {
        if held {
            heap::collect_shared_capture(&mut host, &[], &[t.closure]).map_err(heap_fault)?;
            read_number(checked_heap(&host)?, &t, 2.0)?;
        } else {
            heap::scheduler_collect_with_roots(&mut host, &[]).map_err(heap_fault)?;
            let h = checked_heap(&host)?;
            need(
                !h.closure_alive(t.closure)
                    && !h.upvalue_alive(t.cell)
                    && t.callable.strong_count() == 0,
                "mutable number upvalue retired graph still live",
            )?;
        }
    }
    owned_state(&mut host).phase = next;
    Ok(Value::Float(0.0))
}
