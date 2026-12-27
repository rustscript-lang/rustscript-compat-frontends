//! Private typed carriers for the two sealed iteration calls.
use super::*;

pub(crate) const INSTALL: &str = "lua_internal::install_table_iteration";
pub(crate) const LOOKUP: &str = "lua_internal::lookup_table_iteration";
pub(crate) const ITERATOR: &str = "lua_internal::iteration_iterator";
pub(crate) const STATE: &str = "lua_internal::iteration_state";
pub(crate) const NUMBER: &str = "lua_internal::iteration_number";
pub(crate) const DONE: &str = "lua_internal::iteration_done";

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) enum Kind {
    Pairs,
    IPairs,
}

impl Kind {
    pub(crate) fn from_field(value: &[u8]) -> Option<Self> {
        match value {
            b"__pairs" => Some(Self::Pairs),
            b"__ipairs" => Some(Self::IPairs),
            _ => None,
        }
    }
    pub(crate) fn field(self) -> &'static str {
        match self {
            Self::Pairs => "__pairs",
            Self::IPairs => "__ipairs",
        }
    }
}

pub(crate) fn array() -> HostTypeSchema {
    HostTypeSchema::Array(Box::new(HostTypeSchema::Unknown))
}
pub(crate) fn iterator() -> HostTypeSchema {
    HostTypeSchema::Callable {
        params: vec![array(), HostTypeSchema::Float],
        result: Box::new(array()),
    }
}
pub(crate) fn hook() -> HostTypeSchema {
    HostTypeSchema::Callable {
        params: vec![array()],
        result: Box::new(array()),
    }
}

type Spec = (
    &'static str,
    Vec<(&'static str, HostTypeSchema)>,
    HostTypeSchema,
);
pub(crate) fn specs() -> [Spec; 6] {
    use HostTypeSchema::{Bool, Float, Int, String};
    [
        (
            INSTALL,
            vec![
                ("receiver", array()),
                ("metatable", array()),
                ("field", String),
                ("hook", hook()),
                ("iterator", iterator()),
            ],
            array(),
        ),
        (
            LOOKUP,
            vec![("receiver", array()), ("field", String)],
            hook(),
        ),
        (
            ITERATOR,
            vec![
                ("setup", array()),
                ("receiver", array()),
                ("field", String),
                ("hook", hook()),
            ],
            iterator(),
        ),
        (STATE, vec![("setup", array())], array()),
        (NUMBER, vec![("results", array()), ("slot", Int)], Float),
        (DONE, vec![("step", array())], Bool),
    ]
}

pub(crate) fn catalog() -> Result<&'static HostApiCatalog, VmError> {
    super::table_iteration_catalog()
}

pub(super) struct Adapter(pub(super) &'static str);
impl HostOwnedFunction for Adapter {
    fn call(&mut self, call: &mut OwnedHostCall<'_>) -> Result<CallOutcome, VmError> {
        let result = match self.0 {
            INSTALL => install(call),
            LOOKUP => lookup(call),
            ITERATOR => read_iterator(call),
            STATE => read_state(call.args()),
            NUMBER => read_number(call.args()),
            DONE => done(call.args()),
            _ => Err(fault("invalid table iteration operation")),
        }?;
        Ok(CallOutcome::Return(CallReturn::one(result)))
    }
}

fn kind(field: &Value) -> Result<Kind, VmError> {
    if let Value::String(s) = field
        && let Some(kind) = Kind::from_field(s.as_bytes())
    {
        return Ok(kind);
    }
    Err(fault("invalid table iteration field"))
}

fn install(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let [
        owner,
        meta,
        field,
        Value::Callable(hook),
        Value::Callable(step),
    ] = call.args()
    else {
        return Err(fault("invalid table iteration install arguments"));
    };
    let kind = kind(field)?;
    certify_install(call.vm_ref(), hook, step)?;
    let (owner, meta, hook, step) = (
        owner.clone(),
        meta.clone(),
        Arc::clone(hook),
        Arc::clone(step),
    );
    let mut host = call.vm().host_context();
    runtime_collection(&mut host)?;
    let h = checked_heap(&host)?;
    let owner = checked_table(h, &owner, "iteration receiver")?;
    let meta_id = checked_table(h, &meta, "iteration metatable")?;
    if owner == meta_id || h.metatable(owner).map_err(heap_fault)?.is_some() {
        return Err(fault("iteration requires a fresh metatable attachment"));
    }
    heap::with_heap(&mut host, |h| {
        h.install_table_iteration(meta_id, kind.field(), hook, step)
    })
    .map_err(heap_fault)?;
    Ok(meta)
}

fn lookup(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let [owner, field] = call.args() else {
        return Err(fault("invalid iteration lookup"));
    };
    let (owner, kind) = (owner.clone(), kind(field)?);
    let host = call.vm().host_context();
    let h = checked_heap(&host)?;
    let hook = current_hook(h, &owner, kind)?;
    h.closure_callable(hook)
        .map(Value::Callable)
        .map_err(heap_fault)
}

fn current_hook(h: &LuaHeap, owner: &Value, kind: Kind) -> Result<heap::ClosureRef, VmError> {
    let owner = checked_table(h, owner, "iteration receiver")?;
    let meta = h
        .metatable(owner)
        .map_err(heap_fault)?
        .ok_or_else(|| fault("iteration metatable missing"))?;
    h.named_closure_edge(meta, kind.field()).map_err(heap_fault)
}

fn read_iterator(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let [Value::Array(packet), owner, field, Value::Callable(callee)] = call.args() else {
        return Err(fault("invalid iteration setup"));
    };
    let kind = kind(field)?;
    let (state, step) = {
        let [
            Value::Callable(step),
            state @ Value::Array(_),
            Value::Float(control),
        ] = packet.as_slice()
        else {
            return Err(fault("iteration setup needs iterator, state and control"));
        };
        if !control.is_finite() {
            return Err(fault("iteration control must be finite"));
        }
        (state.clone(), Arc::clone(step))
    };
    let (owner, callee) = (owner.clone(), Arc::clone(callee));
    let host = call.vm().host_context();
    let h = checked_heap(&host)?;
    let hook = current_hook(h, &owner, kind)?;
    let Some(heap::CellValue::Closure(linked)) = h.read_cell(hook).map_err(heap_fault)? else {
        return Err(fault("iteration closure capture missing"));
    };
    let original = h.closure_callable(linked).map_err(heap_fault)?;
    if checked_table(h, &state, "iteration returned state")?
        != checked_table(h, &owner, "iteration receiver")?
        || !Arc::ptr_eq(&step, &original)
        || !Arc::ptr_eq(&callee, &h.closure_callable(hook).map_err(heap_fault)?)
    {
        return Err(fault("iteration setup changed state or iterator identity"));
    }
    Ok(Value::Callable(step))
}

fn read_state(args: &[Value]) -> Result<Value, VmError> {
    let [Value::Array(packet)] = args else {
        return Err(fault("invalid iteration state"));
    };
    match packet.as_slice() {
        [Value::Callable(_), state @ Value::Array(_), Value::Float(_)] => Ok(state.clone()),
        _ => Err(fault("invalid iteration state packet")),
    }
}

fn read_number(args: &[Value]) -> Result<Value, VmError> {
    let [Value::Array(packet), Value::Int(slot)] = args else {
        return Err(fault("invalid iteration number"));
    };

    match (slot, packet.as_slice()) {
        (2, [Value::Callable(_), Value::Array(_), Value::Float(n)])
        | (0, [Value::Float(n), Value::Float(_)])
        | (1, [Value::Float(_), Value::Float(n)])
            if n.is_finite() =>
        {
            Ok(Value::Float(*n))
        }
        _ => Err(fault("invalid numeric iteration result")),
    }
}

fn done(args: &[Value]) -> Result<Value, VmError> {
    let [Value::Array(packet)] = args else {
        return Err(fault("invalid iteration step"));
    };
    match packet.as_slice() {
        [Value::Null, _] => Ok(Value::Bool(true)),
        [Value::Float(_), Value::Float(_)] => Ok(Value::Bool(false)),
        _ => Err(fault("invalid iteration step results")),
    }
}

fn certify_install(
    vm: &Vm,
    hook: &Arc<CallableValue>,
    step: &Arc<CallableValue>,
) -> Result<(), VmError> {
    let p = vm.program();
    let [first, second] = p.callable_prototypes.as_slice() else {
        return Err(fault("iteration prototype count"));
    };
    if hook.kind != CallableKind::Closure
        || hook.env.is_none()
        || hook.prototype_id != 1
        || step.kind != CallableKind::Closure
        || step.env.is_none()
        || step.prototype_id != 0
        || first.arity != 2
        || second.arity != 1
        || !first.capture_modes.is_empty()
        || second.capture_modes != [vm::CaptureBindingMode::Copy]
        || !matches!(second.capture_source_slots.as_slice(), [slot] if matches!(vm.locals().get(usize::from(*slot)), Some(Value::Callable(f)) if Arc::ptr_eq(f, step)))
        || !vm
            .locals()
            .iter()
            .any(|v| matches!(v, Value::Callable(f) if Arc::ptr_eq(f, hook)))
        || vm.call_depth() != 1
    {
        return Err(fault("invalid issued iteration closures"));
    }
    Ok(())
}
