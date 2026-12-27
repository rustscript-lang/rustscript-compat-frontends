//! Private schema and runtime proof for the detached inner capture route.
use super::*;

pub(crate) const INSTALL: &str = "lua_internal::install_detached_inner_capture";
pub(crate) const HELD: &str = "lua_internal::collect_detached_inner_capture_held";
pub(crate) const READ: &str = "lua_internal::read_detached_inner_capture_callable";
pub(crate) const RETIRED: &str = "lua_internal::collect_detached_inner_capture_retired";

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
                ("outer", table()),
                ("outer_key", HostTypeSchema::String),
                ("inner", table()),
                ("inner_key", HostTypeSchema::String),
                ("callable", callable()),
            ],
            HostTypeSchema::Null,
        ),
        (
            READ,
            vec![
                ("outer", table()),
                ("outer_key", HostTypeSchema::String),
                ("inner_key", HostTypeSchema::String),
            ],
            callable(),
        ),
        (HELD, vec![("callable", callable())], HostTypeSchema::Float),
        (RETIRED, vec![], HostTypeSchema::Float),
    ]
}

pub(crate) fn catalog() -> Result<HostApiCatalog, VmError> {
    super::super::build_detached_inner_capture_catalog()
}

#[derive(Clone, Copy)]
pub(in super::super) enum Site {
    Install,
    Held,
    Read,
    Retired,
}

pub(in super::super) const OPERATIONS: [(Site, &str); 4] = [
    (Site::Install, INSTALL),
    (Site::Read, READ),
    (Site::Held, HELD),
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
    let main = super::super::catalog().ok()?;
    let private = catalog().ok()?;
    let names = [
        Op::NewTable.name(),
        Op::SetEdge.name(),
        Op::ReadNumber.name(),
        INSTALL,
        READ,
        HELD,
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
    r.literal(string("inner"))?;
    r.load(source)?;
    r.literal(string("run"))?;
    r.load(issued)?;
    let install = r.call(3, 5)?;
    r.store_except(&[owner, source, issued])?;
    r.clears(&[owner, source, issued], &[])?;
    r.call(0, 0)?;
    let orphan = r.store_except(&[owner, source, issued])?;
    r.load(orphan)?;
    r.literal(string("self"))?;
    r.load(orphan)?;
    r.call(1, 3)?;
    r.store(orphan)?;
    r.load(owner)?;
    r.literal(string("inner"))?;
    r.literal(string("run"))?;
    let read = r.call(4, 3)?;
    let carriers = [owner, source, issued, orphan];
    let staged = r.store_except(&carriers)?;
    r.load(owner)?;
    r.literal(string("inner"))?;
    r.literal(Value::Null)?;
    r.call(1, 3)?;
    r.store(owner)?;
    r.clears(&[staged], &carriers)?;
    let protected = [owner, source, issued, orphan, staged];
    r.load(staged)?;
    let held = r.call(5, 1)?;
    r.store_except(&protected)?;
    r.load(staged)?;
    if r.next(OpCode::CallValue)? != [0] {
        return None;
    }
    let answer = r.store_except(&protected)?;
    r.clears(&[answer], &[staged])?;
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
    if c.ip != c.end || !uses_entire_constant_pool(p) {
        return None;
    }
    Some(Proof {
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

// Called only after both straight-line regions have been certified. Core
// emits a fresh Null constant for each synthetic clear, while it reuses
// ordinary literal indices. Neither unused pool entries nor aliases for an
// ordinary literal are part of this route.
fn uses_entire_constant_pool(p: &Program) -> bool {
    let mut seen = 0u128;
    let mut ip = 0;
    while ip < p.code.len() {
        let Ok(op) = OpCode::try_from(p.code[ip]) else {
            return false;
        };
        let end = ip + 1 + op.operand_len();
        if op == OpCode::Ldc {
            let Ok(operand) = p.code[ip + 1..end].try_into() else {
                return false;
            };
            let index = u32::from_le_bytes(operand) as usize;
            if index >= p.constants.len() {
                return false;
            }
            let bit = 1u128 << index;
            if seen & bit == 0
                && p.constants[index] != Value::Null
                && p.constants[..index].contains(&p.constants[index])
            {
                return false;
            }
            seen |= bit;
        }
        ip = end;
    }
    seen.count_ones() as usize == p.constants.len()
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
pub(in super::super) struct State(Phase);

#[derive(Default)]
enum Phase {
    #[default]
    Unissued,
    Installed(Ticket),
    Read(Ticket),
    Collected(Ticket),
    Completed,
    Retired,
}
impl State {
    pub(in super::super) fn retire(&mut self) {
        if !matches!(self.0, Phase::Unissued | Phase::Retired) {
            self.0 = Phase::Retired;
        }
    }
}

fn state<'a>(host: &'a mut HostContext<'_>) -> Result<&'a mut Phase, VmError> {
    host.scope_state_mut::<RuntimeState>()
        .map(|s| &mut s.detached_inner_capture.0)
        .ok_or_else(|| fault("detached inner capture owner missing"))
}
pub(in super::super) struct Adapter(pub(in super::super) Site);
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
        certify(vm.program()).ok_or_else(|| fault("uncertified detached inner capture program"))?;
    let [owner, outer_key, captured, inner_key, Value::Callable(f)] = call.args() else {
        return Err(fault("detached inner capture install arguments"));
    };
    need(
        at(vm, proof.install)
            && key(outer_key, "inner")
            && key(inner_key, "run")
            && array_slot(vm, proof.owner, owner)
            && array_slot(vm, proof.captured, captured)
            && f.kind == CallableKind::Closure
            && f.prototype_id == 0
            && f.env.is_some()
            && matches!(vm.locals().get(proof.issued), Some(Value::Callable(local)) if Arc::ptr_eq(local, f)),
        "detached inner capture install site or identity",
    )?;
    let (owner, f, captured) = (owner.clone(), Arc::clone(f), captured.clone());
    let mut host = call.vm().host_context();
    runtime_collection(&mut host)?;
    need(
        matches!(state(&mut host)?, Phase::Unissued),
        "detached inner capture already issued",
    )?;
    let receiver = TableIdentity::issued(&host, &owner)?;
    let captured = TableIdentity::issued(&host, &captured)?;
    need(
        receiver.table != captured.table && receiver.raw != captured.raw,
        "detached inner capture requires distinct issued tables",
    )?;
    let issued = Arc::downgrade(&f);
    let (closure, cell) = heap::with_heap(&mut host, |h| {
        h.install_nested_table_field_chain(receiver.table, captured.table, f)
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
            (Phase::Installed(t), Site::Read)
            | (Phase::Read(t), Site::Held)
            | (Phase::Collected(t), Site::Retired) => t.clone(),
            _ => return Err(fault("unexpected detached inner capture phase")),
        }
    };
    let p = ticket.proof;
    let vm = call.vm_ref();
    let carriers_clear = || {
        [p.owner, p.captured, p.issued, p.orphan]
            .into_iter()
            .all(|slot| cleared(vm, slot))
    };
    match (site, call.args()) {
        (Site::Read, [owner, outer_key, inner_key])
            if at(vm, p.read)
                && key(outer_key, "inner")
                && key(inner_key, "run")
                && array_slot(vm, p.owner, owner) =>
        {
            let owner = owner.clone();
            let mut host = call.vm().host_context();
            let actual = TableIdentity::issued(&host, &owner)?;
            need(
                actual.table == ticket.receiver.table && actual.raw == ticket.receiver.raw,
                "detached inner capture receiver changed",
            )?;
            let f = verify_lookup(&host, &ticket, actual.table, "inner", "run")?;
            *state(&mut host)? = Phase::Read(ticket);
            Ok(Value::Callable(f))
        }
        (Site::Held, [Value::Callable(f)])
            if at(vm, p.held)
                && carriers_clear()
                && Weak::ptr_eq(&Arc::downgrade(f), &ticket.issued)
                && matches!(vm.locals().get(p.staged), Some(Value::Callable(local)) if Arc::ptr_eq(local, f)) =>
        {
            let mut host = call.vm().host_context();
            let h = checked_heap(&host)?;
            h.check_table_field_idle().map_err(heap_fault)?;
            ticket.receiver.live(&host)?;
            need(
                h.named_value(ticket.receiver.table, "inner")
                    .map_err(heap_fault)?
                    == Value::Null,
                "detached inner capture outer field still present",
            )?;
            if matches!(runtime_collection(&mut host)?, Collection::Enabled) {
                heap::collect_shared_capture(&mut host, &[], &[ticket.closure])
                    .map_err(heap_fault)?;
                let h = checked_heap(&host)?;
                need(
                    !h.alive(ticket.receiver.table),
                    "detached inner capture outer still live",
                )?;
                ticket.receiver.closed(&host)?;
                ticket.captured.live(&host)?;
                need(
                    h.upvalue_of(ticket.closure).map_err(heap_fault)? == ticket.cell
                        && h.read_upvalue(ticket.closure).map_err(heap_fault)?
                            == ticket.captured.table,
                    "detached inner capture graph changed",
                )?;
                let (closure, found) = h
                    .read_nested_chain_callable(ticket.captured.table, "run")
                    .map_err(heap_fault)?;
                need(
                    closure == ticket.closure
                        && Weak::ptr_eq(&Arc::downgrade(&found), &ticket.issued),
                    "detached inner capture closure identity changed",
                )?;
            }
            *state(&mut host)? = Phase::Collected(ticket);
            Ok(Value::Float(0.0))
        }
        (Site::Retired, []) if at(vm, p.retired) && carriers_clear() && cleared(vm, p.staged) => {
            let mut host = call.vm().host_context();
            checked_heap(&host)?
                .check_table_field_idle()
                .map_err(heap_fault)?;
            if matches!(runtime_collection(&mut host)?, Collection::Enabled) {
                heap::scheduler_collect_with_roots(&mut host, &[]).map_err(heap_fault)?;
                let h = checked_heap(&host)?;
                need(
                    !h.alive(ticket.captured.table)
                        && !h.closure_alive(ticket.closure)
                        && !h.upvalue_alive(ticket.cell),
                    "detached inner capture kept a retired node",
                )?;
                ticket.captured.closed(&host)?;
                need(
                    ticket.issued.strong_count() == 0,
                    "detached inner capture callable still held",
                )?;
            }
            *state(&mut host)? = Phase::Completed;
            Ok(Value::Float(0.0))
        }
        _ => Err(fault("detached inner capture site or arguments")),
    }
}

fn verify_lookup(
    host: &HostContext<'_>,
    ticket: &Ticket,
    outer: TableRef,
    outer_key: &str,
    inner_key: &str,
) -> Result<Arc<CallableValue>, VmError> {
    let h = checked_heap(host)?;
    let inner = h
        .read_nested_chain_inner(outer, outer_key)
        .map_err(heap_fault)?;
    need(
        inner == ticket.captured.table,
        "detached inner capture inner identity changed",
    )?;
    ticket.captured.live(host)?;
    let (closure, found) = h
        .read_nested_chain_callable(inner, inner_key)
        .map_err(heap_fault)?;
    need(
        closure == ticket.closure && Weak::ptr_eq(&Arc::downgrade(&found), &ticket.issued),
        "detached inner capture closure identity changed",
    )?;
    Ok(found)
}
