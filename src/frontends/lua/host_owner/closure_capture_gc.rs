//! Exact authority for one synchronous, read-only table capture.
use super::*;
use heap::{ClosureRef, UpvalueRef};
use std::sync::Weak;
use vm::vm::VmFrameContinuation;
use vm::{BuiltinFunction, CaptureBindingMode, Program};

pub(crate) const ISSUE: &str = "lua_internal::issue_closed_capture";
pub(crate) const CLOSED: &str = "lua_internal::collect_closed_capture";
pub(crate) const ACTIVE: &str = "lua_internal::collect_active_capture";
type Spec = (
    &'static str,
    Vec<(&'static str, HostTypeSchema)>,
    HostTypeSchema,
);

pub(crate) fn specs() -> [Spec; 3] {
    let t = HostTypeSchema::Array(Box::new(HostTypeSchema::Unknown));
    let f = HostTypeSchema::Callable {
        params: vec![t.clone()],
        result: Box::new(t.clone()),
    };
    [
        (
            ISSUE,
            vec![("f", f.clone()), ("captured", t.clone())],
            HostTypeSchema::Null,
        ),
        (
            CLOSED,
            vec![("f", f), ("keep", t.clone())],
            HostTypeSchema::Float,
        ),
        (
            ACTIVE,
            vec![("captured", t.clone()), ("keep", t)],
            HostTypeSchema::Float,
        ),
    ]
}

pub(crate) fn catalog() -> Result<HostApiCatalog, VmError> {
    super::build_capture_catalog()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Operation {
    Issue,
    Closed,
    Active,
}

#[derive(Clone, Copy)]
struct Sites {
    issue: usize,
    closed: usize,
    active: usize,
    continuation: usize,
    f: usize,
    source: usize,
    orphan: usize,
    keep: usize,
    capture: usize,
    param: usize,
}

/// Match the whole straight-line region at instruction boundaries.
struct Code<'a> {
    program: &'a Program,
    ip: usize,
    end: usize,
    locals: usize,
}

impl Code<'_> {
    fn take(&mut self, op: OpCode) -> Option<&[u8]> {
        let start = self.ip;
        let end = start + 1 + op.operand_len();
        if end > self.end || OpCode::try_from(*self.program.code.get(start)?).ok()? != op {
            return None;
        }
        self.ip = end;
        self.program.code.get(start + 1..end)
    }

    fn slot(&mut self, op: OpCode) -> Option<usize> {
        let slot = usize::from(self.take(op)?[0]);
        (slot < self.locals).then_some(slot)
    }

    fn load(&mut self, slot: usize) -> Option<()> {
        (self.slot(OpCode::Ldloc)? == slot).then_some(())
    }

    fn store(&mut self, slot: usize) -> Option<()> {
        (self.slot(OpCode::Stloc)? == slot).then_some(())
    }

    fn store_except(&mut self, live: &[usize]) -> Option<usize> {
        let slot = self.slot(OpCode::Stloc)?;
        (!live.contains(&slot)).then_some(slot)
    }

    fn literal(&mut self, value: Value) -> Option<()> {
        let index = u32::from_le_bytes(self.take(OpCode::Ldc)?.try_into().ok()?) as usize;
        (self.program.constants.get(index)? == &value).then_some(())
    }

    fn call(&mut self, index: u16, argc: u8) -> Option<usize> {
        let [lo, hi] = index.to_le_bytes();
        (self.take(OpCode::Call)? == [lo, hi, argc]).then_some(self.ip)
    }

    fn builtin(&mut self, builtin: BuiltinFunction, argc: u8) -> Option<usize> {
        self.call(builtin.call_index(), argc)
    }

    /// Permit redundant compiler clears, but only into dead slots. The
    /// explicit lexical retirements must occur before the next collection.
    fn clears(&mut self, live: &[usize], required: &[usize]) -> Option<()> {
        let mut cleared = 0u128;
        loop {
            let start = self.ip;
            if self.literal(Value::Null).is_none() {
                self.ip = start;
                break;
            }
            cleared |= 1u128 << self.store_except(live)?;
        }
        required
            .iter()
            .all(|slot| cleared & (1u128 << slot) != 0)
            .then_some(())
    }

    fn numbered_table(&mut self, value: f64, live: &[usize]) -> Option<usize> {
        self.call(0, 0)?;
        let table = self.store_except(live)?;
        self.load(table)?;
        self.literal(Value::Float(1.0))?;
        self.literal(Value::Float(value))?;
        self.call(1, 3)?;
        self.store(table)?;
        Some(table)
    }
}

fn certify(program: &Program) -> Option<Sites> {
    if program.code.len() > 1024
        || program.local_count > 80
        || program.constants.len() > 128
        || !program.exported_callables.is_empty()
        || !program.root_callable_bindings.is_empty()
    {
        return None;
    }
    let [root, child] = program.function_regions.as_slice() else {
        return None;
    };
    let [func] = program.script_functions.as_slice() else {
        return None;
    };
    let [proto] = program.callable_prototypes.as_slice() else {
        return None;
    };
    let [source] = proto.capture_source_slots.as_slice() else {
        return None;
    };
    let [capture] = proto.capture_slots.as_slice() else {
        return None;
    };
    let [param] = proto.parameter_slots.as_slice() else {
        return None;
    };
    let (source, capture, param) = (
        usize::from(*source),
        usize::from(*capture),
        usize::from(*param),
    );
    let t = TypeSchema::Array(Box::new(TypeSchema::Unknown));
    if root.start_ip != 0
        || root.end_ip != child.start_ip
        || root.prototype_id.is_some()
        || child.prototype_id != Some(0)
        || child.end_ip as usize != program.code.len()
        || (func.entry_ip, func.end_ip) != (child.start_ip, child.end_ip)
        || proto.kind != CallableKind::Closure
        || proto.target != CallableTarget::ScriptFunction(0)
        || proto.arity != 1
        || proto.capture_modes != [CaptureBindingMode::Copy]
        || proto.self_slot.is_some()
        || capture == param
        || proto.frame_local_count > 80
        || proto.schema
            != Some(TypeSchema::Callable {
                params: vec![t.clone()],
                result: Box::new(t),
            })
    {
        return None;
    }
    let main = super::catalog().ok()?;
    let private = catalog().ok()?;
    let imports = [
        Op::NewTable.name(),
        Op::SetEdge.name(),
        ISSUE,
        CLOSED,
        ACTIVE,
        Op::ReadNumber.name(),
        Op::Collect.name(),
    ];
    let schemas = program.host_import_schemas();
    if program.imports.len() != imports.len() || schemas.len() != imports.len() {
        return None;
    }
    for (i, name) in imports.into_iter().enumerate() {
        let cat = if (2..=4).contains(&i) {
            &private
        } else {
            &main
        };
        let expected = HostImportSchema::from_function(cat, cat.function(name)?);
        if program.imports[i].name != name
            || usize::from(program.imports[i].arity) != expected.arity()
            || schemas[i].as_ref() != Some(&expected)
        {
            return None;
        }
    }

    let mut r = Code {
        program,
        ip: 0,
        end: root.end_ip as usize,
        locals: program.local_count,
    };
    let keep = r.numbered_table(7.0, &[])?;
    r.literal(Value::Float(0.0))?;
    r.store_except(&[keep])?;
    if r.numbered_table(42.0, &[keep])? != source {
        return None;
    }
    r.call(0, 0)?;
    let orphan = r.store_except(&[keep, source])?;
    r.load(orphan)?;
    r.literal(Value::String(Arc::new("self".into())))?;
    r.load(orphan)?;
    r.call(1, 3)?;
    r.store(orphan)?;
    r.literal(Value::Int(0))?;
    r.builtin(BuiltinFunction::ArrayNew, 0)?;
    r.load(source)?;
    r.builtin(BuiltinFunction::ArrayPush, 2)?;
    r.builtin(BuiltinFunction::BindCallable, 2)?;
    let f = r.store_except(&[keep, source, orphan])?;
    r.load(f)?;
    r.load(source)?;
    let issue = r.call(2, 2)?;
    r.store_except(&[keep, source, orphan, f])?;
    r.clears(&[f, keep], &[source, orphan])?;
    r.load(f)?;
    r.load(keep)?;
    let closed = r.call(3, 2)?;
    r.store_except(&[f, keep])?;
    r.load(f)?;
    r.load(keep)?;
    if r.take(OpCode::CallValue)? != [1] {
        return None;
    }
    let continuation = r.ip;
    let result = r.store_except(&[keep, f])?;
    r.clears(&[keep, result], &[])?;
    r.load(result)?;
    r.literal(Value::Float(1.0))?;
    r.call(5, 2)?;
    let observed = r.store_except(&[keep, f, result])?;
    r.clears(&[keep, observed], &[f, result])?;
    r.builtin(BuiltinFunction::ArrayNew, 0)?;
    r.load(keep)?;
    r.builtin(BuiltinFunction::ArrayPush, 2)?;
    r.call(6, 1)?;
    r.store_except(&[keep, observed])?;
    r.clears(&[keep, observed], &[])?;
    r.load(keep)?;
    r.literal(Value::Float(1.0))?;
    r.call(5, 2)?;
    let control = r.store_except(&[observed])?;
    r.clears(&[observed, control], &[])?;
    r.load(observed)?;
    r.load(control)?;
    r.take(OpCode::Add)?;
    r.clears(&[], &[])?;
    r.take(OpCode::Ret)?;
    if r.ip != r.end {
        return None;
    }

    let mut c = Code {
        program,
        ip: child.start_ip as usize,
        end: child.end_ip as usize,
        locals: proto.frame_local_count,
    };
    c.load(capture)?;
    c.load(param)?;
    let active = c.call(4, 2)?;
    c.store_except(&[capture, param])?;
    c.clears(&[capture, param], &[])?;
    c.load(capture)?;
    c.take(OpCode::Ret)?;
    (c.ip == c.end).then_some(Sites {
        issue,
        closed,
        active,
        continuation,
        f,
        source,
        orphan,
        keep,
        capture,
        param,
    })
}

#[derive(Clone, Copy)]
struct TableIdentity {
    table: TableRef,
    raw: u64,
}

impl TableIdentity {
    fn read(host: &HostContext<'_>, value: &Value) -> Result<Self, VmError> {
        let heap = checked_heap(host)?;
        let table = checked_table(heap, value, "invalid issued closure capture table")?;
        let id = Self {
            table,
            raw: heap.published_token(table).map_err(heap_fault)?,
        };
        id.check(host, Some(value))?;
        Ok(id)
    }

    fn check(self, host: &HostContext<'_>, value: Option<&Value>) -> Result<(), VmError> {
        let heap = checked_heap(host)?;
        // A Copy capture retains the same Arc even after Lua sweeps its table.
        let raw = heap.published_token(self.table).map_err(heap_fault)?;
        let handle = ResourceHandle::from_raw(self.raw).map_err(|e| fault(e.to_string()))?;
        let token = host
            .borrow_resource_with_key::<heap::LuaTableResource>(
                handle,
                &heap::LuaTableResource::key(),
            )
            .map_err(|e| fault(e.to_string()))?;
        require(raw == self.raw && token.get().table() == self.table
            && value.is_none_or(|v| matches!(heap.guest_class(v), GuestClass::Table(actual) if actual == self.table)),
            "closed capture table identity mismatch")
    }
}

struct Ticket {
    sites: Sites,
    callable: Weak<CallableValue>,
    closure: ClosureRef,
    cell: UpvalueRef,
    captured: TableIdentity,
    keep: TableIdentity,
}

#[derive(Default)]
pub(super) struct State {
    phase: Phase,
    #[cfg(test)]
    omission: Option<Omission>,
    #[cfg(test)]
    hits: usize,
    #[cfg(test)]
    active_frame: Option<(usize, vm::vm::VmExecutionFrameSnapshot)>,
    #[cfg(test)]
    issue_override: Option<([Value; 2], usize)>,
}

#[derive(Default)]
enum Phase {
    #[default]
    Unissued,
    Closed(Ticket),
    Active(Ticket),
    Retired,
}

impl State {
    pub(super) fn retire(&mut self) {
        if matches!(self.phase, Phase::Closed(_) | Phase::Active(_)) {
            self.phase = Phase::Retired;
        }
    }
}

fn same_array(a: Option<&Value>, b: &Value) -> bool {
    matches!((a,b), (Some(Value::Array(a)), Value::Array(b)) if Arc::ptr_eq(a,b))
}

fn same_callable(a: Option<&Value>, b: &Arc<CallableValue>) -> bool {
    matches!(a, Some(Value::Callable(a)) if Arc::ptr_eq(a,b))
}

// The pinned public snapshot includes the root Halt frame, even though
// script_frame_depth excludes it. Certify it before selecting the child.
fn guest_frames<'a>(
    vm: &Vm,
    frames: &'a [vm::vm::VmExecutionFrameSnapshot],
) -> Option<&'a [vm::vm::VmExecutionFrameSnapshot]> {
    let (root, children) = frames.split_first()?;
    (root.continuation == VmFrameContinuation::Halt
        && root.prototype_id.is_none()
        && root.local_base == 0
        && root.operand_stack_base == 0
        && root.local_count == vm.program().local_count)
        .then_some(children)
}

fn require(condition: bool, message: &'static str) -> Result<(), VmError> {
    condition.then_some(()).ok_or_else(|| fault(message))
}

fn state<'a>(host: &'a mut HostContext<'_>) -> Result<&'a mut State, VmError> {
    host.scope_state_mut::<RuntimeState>()
        .map(|s| &mut s.capture)
        .ok_or_else(|| fault("closed capture owner missing"))
}

pub(super) struct Adapter(pub(super) Operation);

impl HostOwnedFunction for Adapter {
    fn call(&mut self, call: &mut OwnedHostCall<'_>) -> Result<CallOutcome, VmError> {
        let value = match self.0 {
            Operation::Issue => issue(call),
            op => collect(call, op),
        }?;
        Ok(CallOutcome::Return(CallReturn::one(value)))
    }
}

fn issue(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    #[cfg(test)]
    let control = state(&mut call.vm().host_context())?.issue_override.take();
    let vm = call.vm_ref();
    let sites = certify(vm.program()).ok_or_else(|| fault("uncertified closed capture program"))?;
    let (args, ip) = (call.args(), vm.ip());
    #[cfg(test)]
    let (args, ip) = control
        .as_ref()
        .map_or((args, ip), |(args, ip)| (&args[..], *ip));
    require(
        vm.call_depth() == 1
            && matches!(guest_frames(vm, &vm.execution_frames()), Some([]))
            && ip == sites.issue,
        "closed capture issue site",
    )?;
    let [Value::Callable(f), capture] = args else {
        return Err(fault("closed capture issue arguments"));
    };
    require(
        f.kind == CallableKind::Closure
            && f.prototype_id == 0
            && f.env.is_some()
            && same_callable(vm.locals().get(sites.f), f)
            && same_array(vm.locals().get(sites.source), capture),
        "closed capture issue identity",
    )?;
    let callable = Arc::downgrade(f);
    let captured = capture.clone();
    let keep = vm.locals()[sites.keep].clone();
    let mut host = call.vm().host_context();
    runtime_collection(&mut host)?;
    require(
        matches!(state(&mut host)?.phase, Phase::Unissued),
        "closed capture already issued",
    )?;
    let captured = TableIdentity::read(&host, &captured)?;
    let keep = TableIdentity::read(&host, &keep)?;
    require(
        captured.table != keep.table,
        "closed capture aliases control root",
    )?;
    let (closure, cell) = heap::with_heap(&mut host, |heap| {
        heap.alloc_closed_table_capture(captured.table)
    })
    .map_err(heap_fault)?;
    state(&mut host)?.phase = Phase::Closed(Ticket {
        sites,
        callable,
        closure,
        cell,
        captured,
        keep,
    });
    Ok(Value::Null)
}

fn collect(call: &mut OwnedHostCall<'_>, op: Operation) -> Result<Value, VmError> {
    let ticket = {
        let mut host = call.vm().host_context();
        match std::mem::replace(&mut state(&mut host)?.phase, Phase::Retired) {
            Phase::Closed(ticket) if op == Operation::Closed => ticket,
            Phase::Active(ticket) if op == Operation::Active => ticket,
            _ => return Err(fault("unexpected closed capture collection phase")),
        }
    };
    let vm = call.vm_ref();
    let s = ticket.sites;
    let [first, keep] = call.args() else {
        return Err(fault("closed capture collection arguments"));
    };
    let snapshots = vm.execution_frames();
    let frames = guest_frames(vm, &snapshots).ok_or_else(|| fault("closed capture root frame"))?;
    #[cfg(test)]
    let depth = vm.call_depth();
    let captured = if op == Operation::Closed {
        let Value::Callable(f) = first else {
            return Err(fault("closed capture callable argument"));
        };
        require(
            vm.ip() == s.closed
                && vm.call_depth() == 1
                && frames.is_empty()
                && same_callable(vm.locals().get(s.f), f)
                && ticket
                    .callable
                    .upgrade()
                    .is_some_and(|issued| Arc::ptr_eq(&issued, f))
                && same_array(vm.locals().get(s.keep), keep)
                && matches!(vm.locals().get(s.source), Some(Value::Null))
                && matches!(vm.locals().get(s.orphan), Some(Value::Null)),
            "closed capture caller identity",
        )?;
        None
    } else {
        let [child] = frames else {
            return Err(fault("closed capture child frame"));
        };
        require(
            vm.ip() == s.active
                && vm.call_depth() == 2
                && child.prototype_id == Some(0)
                && child.continuation
                    == (VmFrameContinuation::ResumeBytecode {
                        return_ip: s.continuation,
                    })
                && child.local_base == vm.program().local_count
                && child.local_count == vm.program().callable_prototypes[0].frame_local_count
                && same_array(vm.locals().get(child.local_base + s.capture), first)
                && same_array(vm.locals().get(child.local_base + s.param), keep),
            "closed capture child identity",
        )?;
        Some(first.clone())
    };
    let keep = keep.clone();
    let mut host = call.vm().host_context();
    #[cfg(test)]
    if let [child] = frames {
        state(&mut host)?.active_frame = Some((depth, child.clone()));
    }
    let mode = runtime_collection(&mut host)?;
    ticket.captured.check(&host, captured.as_ref())?;
    ticket.keep.check(&host, Some(&keep))?;
    let heap = checked_heap(&host)?;
    require(
        heap.upvalue_of(ticket.closure).map_err(heap_fault)? == ticket.cell
            && heap.read_upvalue(ticket.closure).map_err(heap_fault)? == ticket.captured.table,
        "closed capture mirror identity",
    )?;

    let count = match mode {
        Collection::Enabled => {
            #[cfg(test)]
            let include = apply_omission(&mut host, op, &ticket)?;
            #[cfg(not(test))]
            let include = true;
            f64::from(
                heap::collect_closed_capture(&mut host, ticket.closure, ticket.keep.table, include)
                    .map_err(heap_fault)?
                    .live_nodes,
            )
        }
        Collection::Disabled => 0.0,
    };
    if op == Operation::Closed {
        state(&mut host)?.phase = Phase::Active(ticket);
    }
    Ok(Value::Float(count))
}

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) enum Omission {
    ClosedRoot,
    ClosureEdge,
    CellEdge,
    ActiveRoot,
}

#[cfg(test)]
fn apply_omission(
    host: &mut HostContext<'_>,
    op: Operation,
    ticket: &Ticket,
) -> Result<bool, VmError> {
    let state = state(host)?;
    let Some(omission) = state
        .omission
        .filter(|o| matches!(o, Omission::ActiveRoot) == (op == Operation::Active))
    else {
        return Ok(true);
    };
    state.omission = None;
    state.hits += 1;
    match omission {
        Omission::ClosedRoot | Omission::ActiveRoot => Ok(false),
        Omission::ClosureEdge => {
            heap::with_heap(host, |heap| heap.unlink_closed_capture_edge(ticket.closure))
                .map_err(heap_fault)?;
            Ok(true)
        }
        Omission::CellEdge => {
            heap::with_heap(host, |heap| heap.clear_upvalue(ticket.cell)).map_err(heap_fault)?;
            Ok(true)
        }
    }
}

#[cfg(test)]
pub(crate) fn omit(vm: &mut Vm, omission: Omission) {
    let mut host = vm.host_context();
    runtime_collection(&mut host).unwrap();
    let state = state(&mut host).unwrap();
    assert!(matches!(state.phase, Phase::Unissued) && state.omission.is_none());
    state.omission = Some(omission);
}

#[cfg(test)]
pub(crate) fn observe(vm: &mut Vm) -> (Option<(ClosureRef, UpvalueRef)>, usize) {
    let mut host = vm.host_context();
    let state = state(&mut host).unwrap();
    let graph = match &state.phase {
        Phase::Closed(t) | Phase::Active(t) => Some((t.closure, t.cell)),
        _ => None,
    };
    (graph, state.hits)
}

#[cfg(test)]
pub(crate) fn observed_active_frame(
    vm: &mut Vm,
) -> Option<(usize, vm::vm::VmExecutionFrameSnapshot)> {
    state(&mut vm.host_context()).unwrap().active_frame.clone()
}

#[cfg(test)]
#[test]
fn capture_owner_refuses_foreign_operands_wrong_site_and_spent_phase() {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-closure-capture-gc/escaped-table.lua");
    let source = vm::compile_source_file_with_options(
        fixture,
        pd_vm_compat_frontends::strict_lua_compile_options().unwrap(),
    )
    .unwrap();
    let bind = || {
        let mut vm = Vm::new_with_jit_config(
            source.program.clone(),
            vm::JitConfig {
                enabled: false,
                ..vm::JitConfig::default()
            },
        );
        super::bind_capture_test(&mut vm).unwrap();
        vm.set_fuel_check_interval(1).unwrap();
        vm
    };
    let sites = certify(&source.program).unwrap();
    let site = sites.issue;
    let pause = |vm: &mut Vm, post_ip, depth| {
        for _ in 0..2 * vm.program().code.len() {
            vm.set_fuel(1);
            assert_eq!(vm.run().unwrap(), VmStatus::Yielded);
            if vm.ip() + 1 + OpCode::Call.operand_len() == post_ip && vm.call_depth() == depth {
                assert_eq!(vm.last_yield_reason(), Some(vm::VmYieldReason::Fuel));
                return;
            }
        }
        panic!("missing call returning to {post_ip}");
    };
    let mut foreign = bind();
    pause(&mut foreign, site, 0);
    let foreign = foreign.stack().to_vec();
    for (index, omission) in [
        Omission::ClosedRoot,
        Omission::ClosureEdge,
        Omission::CellEdge,
        Omission::ActiveRoot,
    ]
    .into_iter()
    .enumerate()
    {
        let mut vm = bind();
        omit(&mut vm, omission);
        pause(&mut vm, site, 0);
        let mut args: [Value; 2] = vm.stack().to_vec().try_into().unwrap();
        let mut ip = site;
        let mut host = vm.host_context();
        let capture = state(&mut host).unwrap();
        let message = match index {
            0 | 1 => {
                args[index] = foreign[index].clone();
                "closed capture issue identity"
            }
            2 => {
                ip += 1;
                "closed capture issue site"
            }
            _ => {
                capture.phase = Phase::Retired;
                "closed capture already issued"
            }
        };
        capture.issue_override = Some((args, ip));
        let heap = host.scope_state_mut::<LuaHeap>().unwrap();
        let mut limits = heap.limits_for_test();
        // The authority error must take precedence over even this real cap.
        limits.nodes = 3;
        heap.constrain_capture_limits(limits);
        let before = (
            heap.stats(),
            heap.scan_meter(),
            heap.scheduler_state(),
            host.resource_count(),
        );
        vm.clear_fuel();
        assert!(matches!(vm.run(), Err(VmError::HostError(actual)) if actual == message));
        assert_eq!(vm.ip(), site);
        assert_eq!(observe(&mut vm), (None, 0));
        assert_eq!(observed_active_frame(&mut vm), None);
        let host = vm.host_context();
        let heap = checked_heap(&host).unwrap();
        assert_eq!(
            (
                heap.stats(),
                heap.scan_meter(),
                heap.scheduler_state(),
                host.resource_count()
            ),
            before
        );
    }
    for (post_ip, depth, wrong_continuation) in [
        (sites.closed, 0, false),
        (sites.active, 1, false),
        (sites.active, 1, true),
    ] {
        let mut vm = bind();
        pause(&mut vm, post_ip, depth);
        let mut host = vm.host_context();
        let capture = state(&mut host).unwrap();
        let expected = if wrong_continuation {
            let Phase::Active(ticket) = &mut capture.phase else {
                panic!("G1 did not complete")
            };
            ticket.sites.continuation = sites.active;
            "closed capture child identity"
        } else {
            capture.phase = Phase::Retired;
            "unexpected closed capture collection phase"
        };
        let heap = checked_heap(&host).unwrap();
        let before = (heap.stats(), heap.scan_meter(), heap.scheduler_state());
        assert_eq!(before.0.collections, depth as u32);
        vm.clear_fuel();
        assert!(matches!(vm.run(), Err(VmError::HostError(actual)) if actual == expected));
        assert_eq!(vm.ip(), post_ip);
        assert_eq!(observe(&mut vm), (None, 0));
        let host = vm.host_context();
        let heap = checked_heap(&host).unwrap();
        assert_eq!(
            (heap.stats(), heap.scan_meter(), heap.scheduler_state()),
            before
        );
    }
}
