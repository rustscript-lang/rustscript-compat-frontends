//! Exact owned hosts for the sealed, capture-free table length callback.
use super::table_field_callable::{Code, array_slot, at};
use super::*;
use heap::ClosureRef;
use std::sync::Weak;
use vm::{BuiltinFunction, Program};

pub(crate) const INSTALL: &str = "lua_internal::install_table_length";
pub(crate) const READ: &str = "lua_internal::read_table_length";
type Spec = (
    &'static str,
    Vec<(&'static str, HostTypeSchema)>,
    HostTypeSchema,
);

fn table() -> HostTypeSchema {
    HostTypeSchema::Array(Box::new(HostTypeSchema::Unknown))
}

fn callable() -> HostTypeSchema {
    HostTypeSchema::Callable {
        params: vec![table(), table()],
        result: Box::new(HostTypeSchema::Float),
    }
}

pub(crate) fn specs() -> [Spec; 2] {
    [
        (
            INSTALL,
            vec![
                ("receiver", table()),
                ("metatable", table()),
                ("callback", callable()),
            ],
            HostTypeSchema::Null,
        ),
        (READ, vec![("receiver", table())], callable()),
    ]
}

pub(crate) fn catalog() -> Result<&'static HostApiCatalog, VmError> {
    super::table_length_catalog()
}

#[derive(Clone, Copy)]
pub(super) enum Site {
    Install,
    Read,
}
pub(super) const OPERATIONS: [(Site, &str); 2] = [(Site::Install, INSTALL), (Site::Read, READ)];

#[derive(Clone, Copy)]
struct Proof {
    install: usize,
    read: Option<usize>,
    owner: usize,
    meta: usize,
    issued: usize,
}

fn finite_float(code: &mut Code<'_>) -> Option<()> {
    let i = u32::from_le_bytes(code.next(OpCode::Ldc)?.try_into().ok()?) as usize;
    matches!(code.p.constants.get(i)?, Value::Float(n) if n.is_finite()).then_some(())
}

fn index(code: &mut Code<'_>) -> Option<()> {
    let i = u32::from_le_bytes(code.next(OpCode::Ldc)?.try_into().ok()?) as usize;
    matches!(code.p.constants.get(i)?, Value::Float(1.0 | 2.0)).then_some(())
}

fn certify(p: &Program) -> Option<Proof> {
    let [root, child] = p.function_regions.as_slice() else {
        return None;
    };
    let [function] = p.script_functions.as_slice() else {
        return None;
    };
    let [proto] = p.callable_prototypes.as_slice() else {
        return None;
    };
    let [first, second] = proto.parameter_slots.as_slice() else {
        return None;
    };
    let (first, second) = (usize::from(*first), usize::from(*second));
    if p.code.len() > 512
        || p.constants.len() > 64
        || p.local_count > 16
        || proto.frame_local_count > 16
        || first == second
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
        || proto.arity != 2
        || proto.self_slot.is_some()
        || !proto.capture_modes.is_empty()
        || !proto.capture_slots.is_empty()
        || !proto.capture_source_slots.is_empty()
        || proto.schema
            != Some(TypeSchema::Callable {
                params: vec![TypeSchema::Array(Box::new(TypeSchema::Unknown)); 2],
                result: Box::new(TypeSchema::Float),
            })
    {
        return None;
    }
    let main = super::catalog().ok()?;
    let private = catalog().ok()?;
    let raw = p.imports.iter().any(|i| i.name == Op::RawLen.name());
    let names = [
        Op::ReadNumber.name(),
        Op::NewTable.name(),
        Op::SetEdge.name(),
        INSTALL,
        Op::SetMetatable.name(),
        Op::Collect.name(),
        if raw { Op::RawLen.name() } else { READ },
    ];
    let schemas = p.host_import_schemas();
    if p.imports.len() != names.len() || schemas.len() != names.len() {
        return None;
    }
    for ((import, actual), name) in p.imports.iter().zip(schemas).zip(names) {
        let cat = if matches!(name, INSTALL | READ) {
            private
        } else {
            main.as_ref()
        };
        let expected = HostImportSchema::from_function(cat, cat.function(name)?);
        if import.name != name
            || usize::from(import.arity) != expected.arity()
            || actual.as_ref() != Some(&expected)
        {
            return None;
        }
    }
    let mut r = Code {
        p,
        ip: 0,
        end: root.end_ip as usize,
        locals: p.local_count,
    };
    r.literal(Value::Int(0))?;
    r.builtin(BuiltinFunction::ArrayNew, 0)?;
    r.builtin(BuiltinFunction::BindCallable, 2)?;
    let issued = r.slot(OpCode::Stloc)?;
    r.clears(&[issued], &[])?;
    r.call(1, 0)?;
    let owner = r.store_except(&[issued])?;
    for key in [1.0, 2.0] {
        r.load(owner)?;
        r.literal(Value::Float(key))?;
        finite_float(&mut r)?;
        r.call(2, 3)?;
        r.store(owner)?;
    }
    r.call(1, 0)?;
    let meta = r.store_except(&[issued, owner])?;
    r.load(owner)?;
    r.load(meta)?;
    r.load(issued)?;
    let install = r.call(3, 3)?;
    r.store_except(&[issued, owner, meta])?;
    r.clears(&[owner, meta], &[])?;
    r.load(owner)?;
    r.load(meta)?;
    r.call(4, 2)?;
    r.store(owner)?;
    r.clears(&[owner], &[issued, meta])?;
    r.builtin(BuiltinFunction::ArrayNew, 0)?;
    r.load(owner)?;
    r.builtin(BuiltinFunction::ArrayPush, 2)?;
    r.call(5, 1)?;
    r.store_except(&[owner])?;
    r.clears(&[owner], &[])?;
    r.load(owner)?;
    let observation = r.call(6, 1)?;
    if !raw {
        let callee = r.store_except(&[owner])?;
        r.load(callee)?;
        r.load(owner)?;
        r.load(owner)?;
        if r.next(OpCode::CallValue)? != [2] {
            return None;
        }
    }
    r.clears(&[], &[])?;
    r.next(OpCode::Ret)?;
    if r.ip != r.end {
        return None;
    }

    let mut c = Code {
        p,
        ip: child.start_ip as usize,
        end: child.end_ip as usize,
        locals: proto.frame_local_count,
    };
    for param in [first, second] {
        c.load(param)?;
        index(&mut c)?;
        c.call(0, 2)?;
    }
    c.next(OpCode::Add)?;
    if p.code.get(c.ip) == Some(&(OpCode::Ldc as u8)) {
        finite_float(&mut c)?;
        c.next(OpCode::Add)?;
    }
    c.next(OpCode::Ret)?;
    (c.ip == c.end).then_some(Proof {
        install,
        read: (!raw).then_some(observation),
        owner,
        meta,
        issued,
    })
}

#[derive(Clone)]
pub(super) struct Ticket {
    proof: Proof,
    owner: TableRef,
    meta: TableRef,
    closure: ClosureRef,
    // Observe identity without independently keeping the callback alive.
    issued: Weak<CallableValue>,
}

pub(super) struct Adapter(pub(super) Site);
impl HostOwnedFunction for Adapter {
    fn call(&mut self, call: &mut OwnedHostCall<'_>) -> Result<CallOutcome, VmError> {
        let result = match self.0 {
            Site::Install => install(call),
            Site::Read => read(call),
        }?;
        Ok(CallOutcome::Return(CallReturn::one(result)))
    }
}

fn install(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let vm = call.vm_ref();
    let proof = certify(vm.program()).ok_or_else(|| fault("uncertified table length program"))?;
    let [owner, meta, Value::Callable(callback)] = call.args() else {
        return Err(fault("invalid table length install arguments"));
    };
    // BindCallable gives even a capture-free Closure an empty Core environment.
    if !at(vm, proof.install)
        || !array_slot(vm, proof.owner, owner)
        || !array_slot(vm, proof.meta, meta)
        || callback.kind != CallableKind::Closure
        || callback.prototype_id != 0
        || callback.env.is_none()
        || !matches!(vm.locals().get(proof.issued), Some(Value::Callable(issued)) if Arc::ptr_eq(issued, callback))
    {
        return Err(fault("table length install site or identity"));
    }
    let (owner, meta, callback) = (owner.clone(), meta.clone(), Arc::clone(callback));
    let mut host = call.vm().host_context();
    runtime_collection(&mut host)?;
    let state = host
        .scope_state::<RuntimeState>()
        .ok_or_else(|| fault("table length owner missing"))?;
    if state.table_length.is_some() {
        return Err(fault("table length already installed"));
    }
    let h = checked_heap(&host)?;
    let owner = checked_table(h, &owner, "table length receiver")?;
    let meta = checked_table(h, &meta, "table length metatable")?;
    if owner == meta || h.metatable(owner).map_err(heap_fault)?.is_some() {
        return Err(fault("table length requires a fresh attachment"));
    }
    let issued = Arc::downgrade(&callback);
    let closure = heap::with_heap(&mut host, |h| h.install_table_length(meta, callback))
        .map_err(heap_fault)?;
    host.scope_state_mut::<RuntimeState>()
        .ok_or_else(|| fault("table length owner missing"))?
        .table_length = Some(Ticket {
        proof,
        owner,
        meta,
        closure,
        issued,
    });
    Ok(Value::Null)
}

fn read(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let [owner] = call.args() else {
        return Err(fault("invalid table length read arguments"));
    };
    let owner = owner.clone();
    let ticket = call
        .vm()
        .host_context()
        .scope_state::<RuntimeState>()
        .and_then(|s| s.table_length.clone())
        .ok_or_else(|| fault("table length not installed"))?;
    let vm = call.vm_ref();
    let p = ticket.proof;
    if !p.read.is_some_and(|ip| at(vm, ip))
        || !array_slot(vm, p.owner, &owner)
        || ![p.meta, p.issued]
            .into_iter()
            .all(|slot| matches!(vm.locals().get(slot), Some(Value::Null)))
    {
        return Err(fault("table length read site or identity"));
    }
    let host = call.vm().host_context();
    let h = checked_heap(&host)?;
    let owner = checked_table(h, &owner, "table length receiver")?;
    let meta = h.metatable(owner).map_err(heap_fault)?;
    if owner != ticket.owner || meta != Some(ticket.meta) {
        return Err(fault("table length attachment changed"));
    }
    let closure = h
        .named_closure_edge(ticket.meta, "__len")
        .map_err(heap_fault)?;
    let callback = h.closure_callable(closure).map_err(heap_fault)?;
    if closure != ticket.closure || !Weak::ptr_eq(&ticket.issued, &Arc::downgrade(&callback)) {
        return Err(fault("table length callback changed"));
    }
    Ok(Value::Callable(callback))
}
