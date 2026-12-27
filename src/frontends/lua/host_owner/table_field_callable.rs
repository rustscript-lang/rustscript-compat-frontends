//! Private schema for the exact ordinary-field callable route.
use super::*;
use heap::{ClosureRef, UpvalueRef};
use std::sync::Weak;
use vm::vm::VmFrameContinuation;
use vm::{BuiltinFunction, CaptureBindingMode, Program};

pub(crate) const INSTALL: &str = "lua_internal::install_table_field_callable";
pub(crate) const HELD: &str = "lua_internal::collect_table_field_held";
pub(crate) const READ: &str = "lua_internal::read_table_field_callable";
pub(crate) const RETIRED: &str = "lua_internal::collect_table_field_retired";

type Spec = (
    &'static str,
    Vec<(&'static str, HostTypeSchema)>,
    HostTypeSchema,
);

pub(crate) fn specs() -> [Spec; 4] {
    let table = || HostTypeSchema::Array(Box::new(HostTypeSchema::Unknown));
    let callable = || HostTypeSchema::Callable {
        params: vec![],
        result: Box::new(HostTypeSchema::Float),
    };
    [
        (
            INSTALL,
            vec![
                ("box", table()),
                ("key", HostTypeSchema::String),
                ("f", callable()),
                ("v", table()),
            ],
            HostTypeSchema::Null,
        ),
        (HELD, vec![("box", table())], HostTypeSchema::Float),
        (
            READ,
            vec![("box", table()), ("key", HostTypeSchema::String)],
            callable(),
        ),
        (RETIRED, vec![], HostTypeSchema::Float),
    ]
}

pub(crate) fn catalog() -> Result<HostApiCatalog, VmError> {
    super::build_table_field_catalog()
}

#[derive(Clone, Copy)]
pub(super) enum Site {
    Install,
    Held,
    Read,
    Retired,
}

pub(super) const OPERATIONS: [(Site, &str); 4] = [
    (Site::Install, INSTALL),
    (Site::Held, HELD),
    (Site::Read, READ),
    (Site::Retired, RETIRED),
];

#[derive(Clone, Copy, Debug)]
pub(crate) struct Proof {
    pub(crate) install: usize,
    pub(crate) held: usize,
    pub(crate) read: usize,
    pub(crate) retired: usize,
    pub(crate) owner: usize,
    pub(crate) captured: usize,
    pub(crate) issued: usize,
    pub(crate) orphan: usize,
    pub(crate) staged: usize,
}

pub(super) struct Code<'a> {
    pub(super) p: &'a Program,
    pub(super) ip: usize,
    pub(super) end: usize,
    pub(super) locals: usize,
}
impl Code<'_> {
    pub(super) fn next(&mut self, op: OpCode) -> Option<&[u8]> {
        let start = self.ip;
        let next = start + 1 + op.operand_len();
        if next > self.end || *self.p.code.get(start)? != op as u8 {
            return None;
        }
        self.ip = next;
        self.p.code.get(start + 1..next)
    }
    pub(super) fn slot(&mut self, op: OpCode) -> Option<usize> {
        let slot = usize::from(self.next(op)?[0]);
        (slot < self.locals).then_some(slot)
    }
    pub(super) fn load(&mut self, slot: usize) -> Option<()> {
        (self.slot(OpCode::Ldloc)? == slot).then_some(())
    }
    pub(super) fn store(&mut self, slot: usize) -> Option<()> {
        (self.slot(OpCode::Stloc)? == slot).then_some(())
    }
    pub(super) fn store_except(&mut self, live: &[usize]) -> Option<usize> {
        let slot = self.slot(OpCode::Stloc)?;
        (!live.contains(&slot)).then_some(slot)
    }
    pub(super) fn literal(&mut self, value: Value) -> Option<()> {
        let i = u32::from_le_bytes(self.next(OpCode::Ldc)?.try_into().ok()?) as usize;
        (self.p.constants.get(i)? == &value).then_some(())
    }
    pub(super) fn call(&mut self, index: u16, argc: u8) -> Option<usize> {
        let [lo, hi] = index.to_le_bytes();
        (self.next(OpCode::Call)? == [lo, hi, argc]).then_some(self.ip)
    }
    pub(super) fn builtin(&mut self, builtin: BuiltinFunction, argc: u8) -> Option<usize> {
        self.call(builtin.call_index(), argc)
    }
    pub(super) fn clears(&mut self, live: &[usize], required: &[usize]) -> Option<()> {
        let mut seen = 0u128;
        loop {
            let start = self.ip;
            if self.literal(Value::Null).is_none() {
                self.ip = start;
                break;
            }
            seen |= 1u128 << self.store_except(live)?;
        }
        required
            .iter()
            .all(|slot| seen & (1u128 << slot) != 0)
            .then_some(())
    }
}

/// Certify the entire root/child body, including all stores and the actual
/// reader-to-CallValue dataflow. This does not consult the source witness.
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
    let [source] = proto.capture_source_slots.as_slice() else {
        return None;
    };
    let [capture] = proto.capture_slots.as_slice() else {
        return None;
    };
    let (source, capture) = (usize::from(*source), usize::from(*capture));
    if p.code.len() > 1024
        || p.constants.len() > 128
        || p.local_count > 80
        || proto.frame_local_count > 80
        || !p.exported_callables.is_empty()
        || !p.root_callable_bindings.is_empty()
        || root.start_ip != 0
        || root.prototype_id.is_some()
        || root.end_ip != child.start_ip
        || child.prototype_id != Some(0)
        || child.end_ip as usize != p.code.len()
        || (function.entry_ip, function.end_ip) != (child.start_ip, child.end_ip)
        || proto.kind != CallableKind::Closure
        || proto.target != CallableTarget::ScriptFunction(0)
        || proto.arity != 0
        || !proto.parameter_slots.is_empty()
        || proto.self_slot.is_some()
        || proto.capture_modes != [CaptureBindingMode::Copy]
        || proto.schema
            != Some(TypeSchema::Callable {
                params: vec![],
                result: Box::new(TypeSchema::Float),
            })
    {
        return None;
    }
    let main = super::catalog().ok()?;
    let private = catalog().ok()?;
    let names = [
        Op::NewTable.name(),
        Op::SetEdge.name(),
        Op::ReadNumber.name(),
        INSTALL,
        HELD,
        READ,
        RETIRED,
    ];
    let schemas = p.host_import_schemas();
    if p.imports.len() != names.len() || schemas.len() != names.len() {
        return None;
    }
    for (i, name) in names.into_iter().enumerate() {
        let cat = if i < 3 { main.as_ref() } else { &private };
        let want = HostImportSchema::from_function(cat, cat.function(name)?);
        if p.imports[i].name != name
            || usize::from(p.imports[i].arity) != want.arity()
            || schemas[i].as_ref() != Some(&want)
        {
            return None;
        }
    }
    let string = |s: &str| Value::String(Arc::new(s.into()));
    let mut r = Code {
        p,
        ip: 0,
        end: root.end_ip as usize,
        locals: p.local_count,
    };
    r.call(0, 0)?;
    let owner = r.slot(OpCode::Stloc)?;
    r.call(0, 0)?;
    if r.store_except(&[owner])? != source {
        return None;
    }
    r.load(source)?;
    r.literal(Value::Float(1.0))?;
    r.literal(Value::Float(42.0))?;
    r.call(1, 3)?;
    r.store(source)?;
    r.literal(Value::Int(0))?;
    r.builtin(BuiltinFunction::ArrayNew, 0)?;
    r.load(source)?;
    r.builtin(BuiltinFunction::ArrayPush, 2)?;
    r.builtin(BuiltinFunction::BindCallable, 2)?;
    let issued = r.store_except(&[owner, source])?;
    r.load(owner)?;
    r.literal(string("run"))?;
    r.load(issued)?;
    r.load(source)?;
    let install = r.call(3, 4)?;
    r.store_except(&[owner, issued])?;
    r.call(0, 0)?;
    let orphan = r.store_except(&[owner, issued])?;
    r.load(orphan)?;
    r.literal(string("self"))?;
    r.load(orphan)?;
    r.call(1, 3)?;
    r.store(orphan)?;
    r.clears(&[owner], &[source, issued, orphan])?;
    r.load(owner)?;
    let held = r.call(4, 1)?;
    r.store_except(&[owner, issued])?;
    r.load(owner)?;
    r.literal(string("run"))?;
    let read = r.call(5, 2)?;
    let staged = r.store_except(&[owner])?;
    r.load(staged)?;
    if r.next(OpCode::CallValue)? != [0] {
        return None;
    }
    let answer = r.store_except(&[owner, staged])?;
    r.clears(&[answer], &[owner, staged])?;
    let retired = r.call(6, 0)?;
    r.store_except(&[answer])?;
    r.clears(&[answer], &[])?;
    r.load(answer)?;
    r.clears(&[], &[])?;
    r.next(OpCode::Ret)?; // Root Ret follows the VM's Halt continuation.
    if r.ip != r.end {
        return None;
    }
    let mut c = Code {
        p,
        ip: child.start_ip as usize,
        end: child.end_ip as usize,
        locals: proto.frame_local_count,
    };
    c.load(capture)?;
    c.literal(Value::Float(1.0))?;
    c.call(2, 2)?;
    c.next(OpCode::Ret)?;
    (c.ip == c.end).then_some(Proof {
        install,
        held,
        read,
        retired,
        owner,
        captured: source,
        issued,
        orphan,
        staged,
    })
}

#[derive(Clone, Copy)]
struct TableIdentity {
    table: TableRef,
    raw: u64,
}
impl TableIdentity {
    fn issued(host: &HostContext<'_>, value: &Value) -> Result<Self, VmError> {
        let h = checked_heap(host)?;
        let table = checked_table(h, value, "field callable table argument")?;
        let id = Self {
            table,
            raw: h.published_token(table).map_err(heap_fault)?,
        };
        id.live(host)?;
        Ok(id)
    }
    fn live(self, host: &HostContext<'_>) -> Result<(), VmError> {
        let h = checked_heap(host)?;
        let handle = ResourceHandle::from_raw(self.raw).map_err(|e| fault(e.to_string()))?;
        let token = host
            .borrow_resource_with_key::<heap::LuaTableResource>(
                handle,
                &heap::LuaTableResource::key(),
            )
            .map_err(|e| fault(e.to_string()))?;
        need(
            h.published_token(self.table).map_err(heap_fault)? == self.raw
                && token.get().table() == self.table,
            "field callable issued table token changed",
        )
    }
}

#[derive(Clone)]
struct Ticket {
    proof: Proof,
    receiver: TableIdentity,
    captured: TableIdentity,
    closure: ClosureRef,
    cell: UpvalueRef,
    issued: Weak<CallableValue>,
}

#[derive(Default)]
pub(super) struct State(Phase);

#[derive(Default)]
enum Phase {
    #[default]
    Unissued,
    Installed(Ticket),
    Collected(Ticket),
    Read(Ticket),
    Retired,
}
impl State {
    pub(super) fn retire(&mut self) {
        if !matches!(self.0, Phase::Unissued | Phase::Retired) {
            self.0 = Phase::Retired;
        }
    }
}

fn state<'a>(host: &'a mut HostContext<'_>) -> Result<&'a mut Phase, VmError> {
    host.scope_state_mut::<RuntimeState>()
        .map(|s| &mut s.table_field.0)
        .ok_or_else(|| fault("field callable owner missing"))
}
fn need(ok: bool, message: &'static str) -> Result<(), VmError> {
    ok.then_some(()).ok_or_else(|| fault(message))
}
fn key(value: &Value) -> bool {
    matches!(value, Value::String(s) if s.as_str() == "run")
}
pub(super) fn array_slot(vm: &Vm, slot: usize, value: &Value) -> bool {
    matches!((vm.locals().get(slot), value), (Some(Value::Array(a)), Value::Array(b)) if Arc::ptr_eq(a, b))
}
fn cleared(vm: &Vm, slot: usize) -> bool {
    matches!(vm.locals().get(slot), Some(Value::Null))
}
pub(super) fn at(vm: &Vm, ip: usize) -> bool {
    matches!(vm.execution_frames().as_slice(), [root] if root.continuation == VmFrameContinuation::Halt
        && root.prototype_id.is_none() && root.local_base == 0 && root.operand_stack_base == 0
        && root.local_count == vm.program().local_count)
        && vm.ip() == ip
        && vm.call_depth() == 1
}

pub(super) struct Adapter(pub(super) Site);
impl HostOwnedFunction for Adapter {
    fn call(&mut self, call: &mut OwnedHostCall<'_>) -> Result<CallOutcome, VmError> {
        let value = match self.0 {
            Site::Install => install(call),
            site => advance(call, site),
        }?;
        Ok(CallOutcome::Return(CallReturn::one(value)))
    }
}

fn install(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let vm = call.vm_ref();
    let proof =
        certify(vm.program()).ok_or_else(|| fault("uncertified table field callable program"))?;
    let [owner, field, Value::Callable(f), captured] = call.args() else {
        return Err(fault("field callable install arguments"));
    };
    need(
        at(vm, proof.install)
            && key(field)
            && array_slot(vm, proof.owner, owner)
            && array_slot(vm, proof.captured, captured)
            && f.kind == CallableKind::Closure
            && f.prototype_id == 0
            && f.env.is_some()
            && matches!(vm.locals().get(proof.issued), Some(Value::Callable(local)) if Arc::ptr_eq(local, f)),
        "field callable install site or identity",
    )?;
    let (owner, f, captured) = (owner.clone(), Arc::clone(f), captured.clone());
    let mut host = call.vm().host_context();
    runtime_collection(&mut host)?;
    need(
        matches!(state(&mut host)?, Phase::Unissued),
        "field callable already issued",
    )?;
    let receiver = TableIdentity::issued(&host, &owner)?;
    let captured = TableIdentity::issued(&host, &captured)?;
    let issued = Arc::downgrade(&f);
    let (closure, cell) = heap::with_heap(&mut host, |h| {
        h.install_table_field_callable(receiver.table, captured.table, f)
    })
    .map_err(heap_fault)?;
    *state(&mut host)? = Phase::Installed(Ticket {
        proof,
        receiver,
        captured,
        closure,
        cell,
        issued,
    });
    Ok(Value::Null)
}

fn advance(call: &mut OwnedHostCall<'_>, site: Site) -> Result<Value, VmError> {
    let ticket = {
        let mut host = call.vm().host_context();
        match (state(&mut host)?, site) {
            (Phase::Installed(t), Site::Held)
            | (Phase::Collected(t), Site::Read)
            | (Phase::Read(t), Site::Retired) => t.clone(),
            _ => return Err(fault("unexpected field callable phase")),
        }
    };
    let p = ticket.proof;
    let vm = call.vm_ref();
    let owner = match (site, call.args()) {
        (Site::Held, [owner])
            if at(vm, p.held)
                && array_slot(vm, p.owner, owner)
                && [p.issued, p.captured, p.orphan]
                    .into_iter()
                    .all(|slot| cleared(vm, slot)) =>
        {
            Some(owner.clone())
        }
        (Site::Read, [owner, field])
            if at(vm, p.read) && key(field) && array_slot(vm, p.owner, owner) =>
        {
            Some(owner.clone())
        }
        (Site::Retired, [])
            if at(vm, p.retired) && cleared(vm, p.owner) && cleared(vm, p.staged) =>
        {
            None
        }
        _ => return Err(fault("field callable site or arguments")),
    };
    let mut host = call.vm().host_context();
    let mode = runtime_collection(&mut host)?;
    if let Some(owner) = owner.as_ref() {
        let checked = TableIdentity::issued(&host, owner)?;
        need(
            checked.table == ticket.receiver.table && checked.raw == ticket.receiver.raw,
            "field callable receiver changed",
        )?;
    }
    match site {
        Site::Held => {
            checked_heap(&host)?
                .check_table_field_idle()
                .map_err(heap_fault)?;
            if matches!(mode, Collection::Enabled) {
                heap::scheduler_collect_with_roots(&mut host, &[ticket.receiver.table])
                    .map_err(heap_fault)?;
            }
            ticket.captured.live(&host)?;
            let heap = checked_heap(&host)?;
            need(
                heap.upvalue_of(ticket.closure).map_err(heap_fault)? == ticket.cell
                    && heap.read_upvalue(ticket.closure).map_err(heap_fault)?
                        == ticket.captured.table,
                "field callable captured graph changed",
            )?;
            verify_lookup(heap, &ticket)?;
            *state(&mut host)? = Phase::Collected(ticket);
            Ok(Value::Float(0.0))
        }
        Site::Read => {
            let f = verify_lookup(checked_heap(&host)?, &ticket)?;
            *state(&mut host)? = Phase::Read(ticket);
            Ok(Value::Callable(f))
        }
        Site::Retired => {
            checked_heap(&host)?
                .check_table_field_idle()
                .map_err(heap_fault)?;
            if matches!(mode, Collection::Enabled) {
                heap::scheduler_collect_with_roots(&mut host, &[]).map_err(heap_fault)?;
            }
            *state(&mut host)? = Phase::Retired;
            Ok(Value::Float(0.0))
        }
        Site::Install => unreachable!("install has its own entry"),
    }
}

fn verify_lookup(heap: &LuaHeap, ticket: &Ticket) -> Result<Arc<CallableValue>, VmError> {
    let (closure, found) = heap
        .read_table_field_callable(ticket.receiver.table, "run")
        .map_err(heap_fault)?;
    need(
        closure == ticket.closure && Weak::ptr_eq(&Arc::downgrade(&found), &ticket.issued),
        "field callable lookup identity changed",
    )?;
    Ok(found)
}
