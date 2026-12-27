//! Sealed owner for two real synchronous closures sharing one table cell.
use super::*;
use heap::{ClosureRef, UpvalueRef};
use std::sync::Weak;
use vm::vm::{VmExecutionFrameSnapshot, VmFrameContinuation};
use vm::{BuiltinFunction, CaptureBindingMode, Program};

pub(crate) const ISSUE: &str = "lua_internal::issue_shared_upvalue";
pub(crate) const G1: &str = "lua_internal::collect_shared_pair";
pub(crate) const WRITE: &str = "lua_internal::write_shared_upvalue";
pub(crate) const G2: &str = "lua_internal::collect_shared_closed";
pub(crate) const G3: &str = "lua_internal::collect_shared_active";
pub(crate) const G4: &str = "lua_internal::collect_shared_retired";

type Spec = (
    &'static str,
    Vec<(&'static str, HostTypeSchema)>,
    HostTypeSchema,
);

pub(crate) fn specs() -> [Spec; 6] {
    use HostTypeSchema::{Array, Callable, Float, Null, Unknown};
    let t = Array(Box::new(Unknown));
    let getter = Callable {
        params: vec![t.clone()],
        result: Box::new(t.clone()),
    };
    let setter = Callable {
        params: vec![t.clone()],
        result: Box::new(Null),
    };
    [
        (
            ISSUE,
            vec![
                ("get", getter.clone()),
                ("set", setter.clone()),
                ("old", t.clone()),
                ("keep", t.clone()),
            ],
            Null,
        ),
        (
            G1,
            vec![
                ("keep", t.clone()),
                ("get", getter.clone()),
                ("set", setter),
            ],
            Float,
        ),
        (
            WRITE,
            vec![("old", t.clone()), ("replacement", t.clone())],
            Null,
        ),
        (G2, vec![("keep", t.clone()), ("get", getter)], Float),
        (
            G3,
            vec![("captured", t.clone()), ("keep", t.clone())],
            Float,
        ),
        (G4, vec![("keep", t)], Float),
    ]
}

pub(crate) fn catalog() -> Result<HostApiCatalog, VmError> {
    super::build_shared_capture_catalog()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Site {
    Issue,
    Pair,
    Write,
    Closed,
    Active,
    Retired,
}

pub(super) const OPERATIONS: [(Site, &str); 6] = [
    (Site::Issue, ISSUE),
    (Site::Pair, G1),
    (Site::Write, WRITE),
    (Site::Closed, G2),
    (Site::Active, G3),
    (Site::Retired, G4),
];

#[derive(Clone, Copy)]
struct Child {
    id: u32,
    entry: usize,
    end: usize,
    locals: usize,
    capture: u8,
    param: u8,
    continuation: usize,
}

#[derive(Clone, Copy)]
pub(crate) struct Proof {
    sites: [usize; 6],
    get: Child,
    set: Child,
    source: u8,
    keep: u8,
    getter: u8,
    setter: u8,
    replacement: u8,
    orphan: u8,
    result: u8,
    junk: u8,
    sample: u8,
}

/// Operand reader. Matching each instruction (including every store) also
/// proves the operand stack height at the two synchronous entries.
struct Code<'a> {
    program: &'a Program,
    ip: usize,
    end: usize,
    locals: usize,
}

impl Code<'_> {
    fn take(&mut self, op: OpCode) -> Option<&[u8]> {
        let start = self.ip;
        let end = start.checked_add(1 + op.operand_len())?;
        let bytes = self.program.code.get(start..end)?;
        if end > self.end || OpCode::try_from(bytes[0]).ok()? != op {
            return None;
        }
        self.ip = end;
        Some(&bytes[1..])
    }

    fn literal(&mut self, expected: Value) -> Option<()> {
        let idx = u32::from_le_bytes(self.take(OpCode::Ldc)?.try_into().ok()?) as usize;
        (self.program.constants.get(idx)? == &expected).then_some(())
    }

    fn slot(&mut self, op: OpCode) -> Option<u8> {
        let slot = self.take(op)?[0];
        (usize::from(slot) < self.locals).then_some(slot)
    }

    fn load(&mut self, slot: u8) -> Option<()> {
        (self.slot(OpCode::Ldloc)? == slot).then_some(())
    }

    fn store(&mut self, slot: u8) -> Option<()> {
        (self.slot(OpCode::Stloc)? == slot).then_some(())
    }

    fn store_dead(&mut self, protected: &[u8]) -> Option<u8> {
        let slot = self.slot(OpCode::Stloc)?;
        (!protected.contains(&slot)).then_some(slot)
    }

    fn clear(&mut self, slot: u8) -> Option<()> {
        self.literal(Value::Null)?;
        self.store(slot)
    }

    fn clears(&mut self, protected: &[u8], required: &[u8]) -> Option<()> {
        let mut seen = [false; 256];
        loop {
            let ip = self.ip;
            if self.literal(Value::Null).is_none() {
                self.ip = ip;
                break;
            }
            seen[usize::from(self.store_dead(protected)?)] = true;
        }
        required.iter().all(|&s| seen[usize::from(s)]).then_some(())
    }

    fn call(&mut self, index: u16, argc: u8) -> Option<usize> {
        let [lo, hi] = index.to_le_bytes();
        (self.take(OpCode::Call)? == [lo, hi, argc]).then_some(self.ip)
    }

    fn builtin(&mut self, builtin: BuiltinFunction, argc: u8) -> Option<()> {
        self.call(builtin.call_index(), argc).map(|_| ())
    }

    fn call_value(&mut self) -> Option<usize> {
        (self.take(OpCode::CallValue)? == [1]).then_some(self.ip)
    }

    fn table(&mut self, protected: &[u8], number: Option<f64>, cyclic: bool) -> Option<u8> {
        self.call(0, 0)?;
        let slot = self.store_dead(protected)?;
        if let Some(n) = number {
            self.load(slot)?;
            self.literal(Value::Float(1.0))?;
            self.literal(Value::Float(n))?;
            self.call(1, 3)?;
            self.store(slot)?;
        }
        if cyclic {
            self.load(slot)?;
            self.literal(Value::String(Arc::new("self".into())))?;
            self.load(slot)?;
            self.call(1, 3)?;
            self.store(slot)?;
        }
        Some(slot)
    }

    fn bind(&mut self, child: Child, source: u8, protected: &[u8]) -> Option<u8> {
        self.literal(Value::Int(i64::from(child.id)))?;
        self.builtin(BuiltinFunction::ArrayNew, 0)?;
        self.load(source)?;
        self.builtin(BuiltinFunction::ArrayPush, 2)?;
        self.builtin(BuiltinFunction::BindCallable, 2)?;
        self.store_dead(protected)
    }

    fn read_number(&mut self, table: u8) -> Option<()> {
        self.load(table)?;
        self.literal(Value::Float(1.0))?;
        self.call(7, 2).map(|_| ())
    }

    fn end(&mut self) -> Option<()> {
        self.take(OpCode::Ret)?;
        (self.ip == self.end).then_some(())
    }
}

fn certify_imports(program: &Program) -> Option<()> {
    let main = super::catalog().ok()?;
    let private = catalog().ok()?;
    let ordered = [
        Op::NewTable.name(),
        Op::SetEdge.name(),
        G3,
        WRITE,
        ISSUE,
        G1,
        G2,
        Op::ReadNumber.name(),
        G4,
    ];
    let schemas = program.host_import_schemas();
    if program.imports.len() != ordered.len() || schemas.len() != ordered.len() {
        return None;
    }
    for ((import, schema), name) in program.imports.iter().zip(schemas).zip(ordered) {
        let cat = if OPERATIONS.iter().any(|&(_, n)| n == name) {
            &private
        } else {
            &main
        };
        let expected = HostImportSchema::from_function(cat, cat.function(name)?);
        if import.name != name
            || usize::from(import.arity) != expected.arity()
            || schema.as_ref() != Some(&expected)
        {
            return None;
        }
    }
    Some(())
}

fn certify_prototypes(program: &Program) -> Option<(Child, Child, u8)> {
    use vm::CallablePrototype;
    let [root, getter, setter] = program.function_regions.as_slice() else {
        return None;
    };
    let [get_fn, set_fn] = program.script_functions.as_slice() else {
        return None;
    };
    let [get_proto, set_proto] = program.callable_prototypes.as_slice() else {
        return None;
    };
    let [source] = get_proto.capture_source_slots.as_slice() else {
        return None;
    };
    let source = u8::try_from(*source).ok()?;
    if root.start_ip != 0
        || root.prototype_id.is_some()
        || root.end_ip != getter.start_ip
        || getter.end_ip != setter.start_ip
        || setter.end_ip as usize != program.code.len()
        || (get_fn.entry_ip, get_fn.end_ip) != (getter.start_ip, getter.end_ip)
        || (set_fn.entry_ip, set_fn.end_ip) != (setter.start_ip, setter.end_ip)
        || usize::from(source) >= program.local_count
    {
        return None;
    }

    let t = TypeSchema::Array(Box::new(TypeSchema::Unknown));
    let child = |p: &CallablePrototype, id, entry, end, mode, result| {
        let [capture] = p.capture_slots.as_slice() else {
            return None;
        };
        let [param] = p.parameter_slots.as_slice() else {
            return None;
        };
        if p.kind != CallableKind::Closure
            || p.target != CallableTarget::ScriptFunction(id)
            || p.arity != 1
            || p.capture_modes != [mode]
            || p.capture_source_slots != [u16::from(source)]
            || p.self_slot.is_some()
            || capture == param
            || p.frame_local_count > 80
            || usize::from(*capture) >= p.frame_local_count
            || usize::from(*param) >= p.frame_local_count
            || p.schema
                != Some(TypeSchema::Callable {
                    params: vec![t.clone()],
                    result: Box::new(result),
                })
        {
            return None;
        }
        Some(Child {
            id,
            entry,
            end,
            locals: p.frame_local_count,
            capture: u8::try_from(*capture).ok()?,
            param: u8::try_from(*param).ok()?,
            continuation: 0,
        })
    };
    // Region IDs tie each bind operand to its own full, contiguous child.
    let (get_id, set_id) = (getter.prototype_id?, setter.prototype_id?);
    if get_id != 0 || set_id != 1 {
        return None;
    }
    Some((
        child(
            get_proto,
            get_id,
            getter.start_ip as usize,
            getter.end_ip as usize,
            CaptureBindingMode::Borrow,
            t.clone(),
        )?,
        child(
            set_proto,
            set_id,
            setter.start_ip as usize,
            setter.end_ip as usize,
            CaptureBindingMode::BorrowMut,
            TypeSchema::Null,
        )?,
        source,
    ))
}

pub(crate) fn certify(program: &Program) -> Option<Proof> {
    if program.code.len() > 1024
        || program.constants.len() > 128
        || program.local_count > 80
        || !program.exported_callables.is_empty()
        || !program.root_callable_bindings.is_empty()
    {
        return None;
    }
    certify_imports(program)?;
    let (mut get, mut set, source) = certify_prototypes(program)?;
    let mut r = Code {
        program,
        ip: 0,
        end: get.entry,
        locals: program.local_count,
    };
    let keep = r.table(&[source], Some(7.0), false)?;
    r.literal(Value::Float(0.0))?;
    let observed = r.store_dead(&[source, keep])?;
    if r.table(&[keep, observed], Some(11.0), true)? != source {
        return None;
    }
    let getter = r.bind(get, source, &[source, keep, observed])?;
    let setter = r.bind(set, source, &[source, keep, observed, getter])?;
    r.load(getter)?;
    r.load(setter)?;
    r.load(source)?;
    r.literal(Value::Int(i64::from(source)))?;
    r.builtin(BuiltinFunction::DetachLocal, 1)?;
    let pair_live = [source, keep, getter, setter];
    r.load(keep)?;
    let issue = r.call(4, 4)?;
    r.store_dead(&pair_live)?;
    let orphan = r.table(&pair_live, None, true)?;
    r.clears(&pair_live, &[orphan])?;
    r.load(keep)?;
    r.load(getter)?;
    r.load(setter)?;
    let pair = r.call(5, 3)?;
    r.store_dead(&pair_live)?;

    let replacement = r.table(&pair_live, Some(35.0), true)?;
    r.load(setter)?;
    r.load(replacement)?;
    set.continuation = r.call_value()?;
    r.store_dead(&[source, keep, getter, setter, replacement])?;
    r.clears(&[source, keep, getter], &[setter, replacement])?;
    r.load(keep)?;
    r.load(getter)?;
    let closed = r.call(6, 2)?;
    r.store_dead(&[source, keep, getter])?;
    r.load(getter)?;
    r.clear(getter)?;
    r.load(keep)?;
    get.continuation = r.call_value()?;
    let result = r.store_dead(&[source, keep])?;
    r.clears(&[source, keep, result], &[])?;
    r.read_number(result)?;
    r.store(observed)?;
    r.clears(&[source, keep, observed], &[result])?;
    r.load(keep)?;
    let retired = r.call(8, 1)?;
    r.store_dead(&[source, keep, observed])?;
    r.clears(&[source, keep, observed], &[])?;
    r.read_number(keep)?;
    let control = r.store_dead(&[source, observed, keep])?;
    r.clears(&[source, observed, control], &[])?;
    r.load(observed)?;
    r.load(control)?;
    r.take(OpCode::Add)?;
    r.clears(&[source], &[])?;
    r.end()?;

    let mut c = Code {
        program,
        ip: get.entry,
        end: get.end,
        locals: get.locals,
    };
    let g_live = [get.capture, get.param];
    let junk = c.table(&g_live, None, true)?;
    c.clears(&g_live, &[junk])?;
    c.load(get.capture)?;
    c.load(get.param)?;
    let active = c.call(2, 2)?;
    c.store_dead(&g_live)?;
    c.load(get.capture)?;
    c.end()?;

    let mut c = Code {
        program,
        ip: set.entry,
        end: set.end,
        locals: set.locals,
    };
    c.load(set.capture)?;
    let sample = c.store_dead(&[set.capture, set.param])?;
    c.load(sample)?;
    c.load(set.param)?;
    let write = c.call(3, 2)?;
    c.end()?;
    Some(Proof {
        sites: [issue, pair, write, closed, active, retired],
        get,
        set,
        source,
        keep,
        getter,
        setter,
        replacement,
        orphan,
        result,
        junk,
        sample,
    })
}

#[derive(Clone, Copy, Debug)]
struct TableIdentity {
    table: TableRef,
    raw: u64,
}

impl TableIdentity {
    fn read(host: &HostContext<'_>, value: &Value) -> Result<Self, VmError> {
        let heap = checked_heap(host)?;
        let table = checked_table(heap, value, "shared upvalue expects an issued table")?;
        let id = Self {
            table,
            raw: heap.published_token(table).map_err(heap_fault)?,
        };
        id.check(host, Some(value))?;
        Ok(id)
    }

    fn check(self, host: &HostContext<'_>, value: Option<&Value>) -> Result<(), VmError> {
        let heap = checked_heap(host)?;
        let raw = heap.published_token(self.table).map_err(heap_fault)?;
        let handle = ResourceHandle::from_raw(self.raw).map_err(|err| fault(err.to_string()))?;
        let token = host
            .borrow_resource_with_key::<heap::LuaTableResource>(
                handle,
                &heap::LuaTableResource::key(),
            )
            .map_err(|err| fault(err.to_string()))?;
        require(
            raw == self.raw
                && token.get().table() == self.table
                && value.is_none_or(
                    |v| matches!(heap.guest_class(v), GuestClass::Table(t) if t == self.table),
                ),
            "shared upvalue table identity",
        )
    }
}

#[derive(Clone)]
pub(crate) struct Ticket {
    proof: Proof,
    callables: [Weak<CallableValue>; 2],
    pub(crate) closures: [ClosureRef; 2],
    pub(crate) cell: UpvalueRef,
    old: TableIdentity,
    keep: TableIdentity,
    current: TableIdentity,
    next: Site,
}

#[derive(Default)]
pub(crate) struct State {
    pub(crate) ticket: Option<Ticket>,
    retired: bool,
    #[cfg(test)]
    pub(crate) report: Option<heap::CollectReport>,
    #[cfg(test)]
    pub(crate) omission: Option<(Site, Omission)>,
}

impl State {
    pub(super) fn retire(&mut self) {
        self.retired |= self.ticket.take().is_some();
    }
}

pub(crate) fn state<'a>(host: &'a mut HostContext<'_>) -> Result<&'a mut State, VmError> {
    host.scope_state_mut::<RuntimeState>()
        .map(|s| &mut s.shared_capture)
        .ok_or_else(|| fault("shared upvalue owner missing"))
}

fn require(condition: bool, why: &'static str) -> Result<(), VmError> {
    condition.then_some(()).ok_or_else(|| fault(why))
}

fn same_array(value: Option<&Value>, arg: &Value) -> bool {
    matches!((value, arg), (Some(Value::Array(a)), Value::Array(b)) if Arc::ptr_eq(a, b))
}

fn same_callable(value: Option<&Value>, arg: &Arc<CallableValue>) -> bool {
    matches!(value, Some(Value::Callable(a)) if Arc::ptr_eq(a, arg))
}

fn at_local(vm: &Vm, slot: u8) -> Option<&Value> {
    vm.locals().get(usize::from(slot))
}

fn cleared(vm: &Vm, slots: &[u8]) -> bool {
    slots
        .iter()
        .all(|&s| matches!(at_local(vm, s), Some(Value::Null)))
}

fn frames(
    vm: &Vm,
    ip: usize,
    child: Option<Child>,
) -> Result<Option<VmExecutionFrameSnapshot>, VmError> {
    let frames = vm.execution_frames();
    let count = vm.program().local_count;
    let (root, children) = frames
        .split_first()
        .ok_or_else(|| fault("shared upvalue root frame missing"))?;
    require(
        vm.ip() == ip
            && vm.stack().is_empty()
            && root.continuation == VmFrameContinuation::Halt
            && root.prototype_id.is_none()
            && root.local_base == 0
            && root.local_count == count
            && root.operand_stack_base == 0,
        "shared upvalue root/site mismatch",
    )?;
    match (children, child) {
        ([], None) if vm.call_depth() == 1 && vm.locals().len() == count => Ok(None),
        ([frame], Some(c))
            if vm.call_depth() == 2
                && frame.prototype_id == Some(c.id)
                && frame.continuation
                    == (VmFrameContinuation::ResumeBytecode {
                        return_ip: c.continuation,
                    })
                && frame.local_base == count
                && frame.local_count == c.locals
                && frame.operand_stack_base == 0
                && vm.locals().len() == count + c.locals =>
        {
            Ok(Some(frame.clone()))
        }
        _ => Err(fault("shared upvalue call frame mismatch")),
    }
}

pub(super) struct Adapter(pub(super) Site);

impl HostOwnedFunction for Adapter {
    fn call(&mut self, call: &mut OwnedHostCall<'_>) -> Result<CallOutcome, VmError> {
        let value = match self.0 {
            Site::Issue => issue(call),
            Site::Write => write(call),
            site => collect(call, site),
        }?;
        Ok(CallOutcome::Return(CallReturn::one(value)))
    }
}

fn issue(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let vm = call.vm_ref();
    let proof = certify(vm.program()).ok_or_else(|| fault("uncertified shared upvalue program"))?;
    frames(vm, proof.sites[Site::Issue as usize], None)?;
    let [Value::Callable(get), Value::Callable(set), old, keep] = call.args() else {
        return Err(fault("shared upvalue issue arguments"));
    };
    require(
        cleared(vm, &[proof.source]) && same_array(at_local(vm, proof.keep), keep),
        "shared upvalue issue locals",
    )?;
    for (f, child, slot) in [
        (get, proof.get, proof.getter),
        (set, proof.set, proof.setter),
    ] {
        require(
            f.kind == CallableKind::Closure
                && f.prototype_id == child.id
                && f.env.is_some()
                && same_callable(at_local(vm, slot), f),
            "shared upvalue issued closure identity",
        )?;
    }
    let callables = [Arc::downgrade(get), Arc::downgrade(set)];
    let (old, keep) = (old.clone(), keep.clone());
    let mut host = call.vm().host_context();
    runtime_collection(&mut host)?;
    let s = state(&mut host)?;
    require(
        !s.retired && s.ticket.is_none(),
        "shared upvalue already issued",
    )?;
    let old = TableIdentity::read(&host, &old)?;
    let keep = TableIdentity::read(&host, &keep)?;
    require(old.table != keep.table, "shared upvalue aliases keep")?;
    let (closures, cell) = heap::with_heap(&mut host, |h| h.alloc_shared_table_capture(old.table))
        .map_err(heap_fault)?;
    state(&mut host)?.ticket = Some(Ticket {
        proof,
        callables,
        closures,
        cell,
        old,
        keep,
        current: old,
        next: Site::Pair,
    });
    Ok(Value::Null)
}

fn ticket(call: &mut OwnedHostCall<'_>, site: Site) -> Result<Ticket, VmError> {
    state(&mut call.vm().host_context())?
        .ticket
        .as_ref()
        .filter(|t| t.next == site)
        .cloned()
        .ok_or_else(|| fault("unexpected shared upvalue phase"))
}

fn mirror(h: &LuaHeap, t: &Ticket, index: usize) -> Result<(), VmError> {
    require(
        h.upvalue_of(t.closures[index]).map_err(heap_fault)? == t.cell
            && h.read_upvalue(t.closures[index]).map_err(heap_fault)? == t.current.table,
        "shared upvalue mirror identity",
    )
}

fn write(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let mut t = ticket(call, Site::Write)?;
    let p = t.proof;
    let vm = call.vm_ref();
    let frame =
        frames(vm, p.sites[Site::Write as usize], Some(p.set))?.expect("certified setter frame");
    let [old, new] = call.args() else {
        return Err(fault("shared upvalue setter arguments"));
    };
    let local = |s| vm.locals().get(frame.local_base + usize::from(s));
    require(
        cleared(vm, &[p.source])
            && same_array(local(p.set.capture), old)
            && same_array(local(p.sample), old)
            && same_array(local(p.set.param), new)
            && same_array(at_local(vm, p.replacement), new)
            && matches!(at_local(vm, p.setter), Some(Value::Callable(f)) if Weak::ptr_eq(&Arc::downgrade(f), &t.callables[1])),
        "shared upvalue setter operands",
    )?;
    let (old, new) = (old.clone(), new.clone());
    let (replacement, permission) = {
        let host = call.vm().host_context();
        let h = checked_heap(&host)?;
        h.check_shared_write_window().map_err(heap_fault)?;
        t.old.check(&host, Some(&old))?;
        t.keep.check(&host, None)?;
        let replacement = TableIdentity::read(&host, &new)?;
        require(
            replacement.table != t.old.table && replacement.table != t.keep.table,
            "shared upvalue replacement aliases live role",
        )?;
        mirror(h, &t, 0)?;
        mirror(h, &t, 1)?;
        let permission = h
            .prepare_shared_replacement(t.cell, t.old.table, replacement.table)
            .map_err(heap_fault)?;
        (replacement, permission)
    };
    #[cfg(test)]
    let omission = take_omission(&mut call.vm().host_context(), Site::Write);
    #[cfg(test)]
    let (write_core, barrier) = (!omission.skip_core, !omission.skip_barrier);
    #[cfg(not(test))]
    let (write_core, barrier) = (true, true);
    if write_core {
        call.vm().set_local(p.set.capture, new)?;
    }
    // set_local does not invoke guest code or alter scope state. There is
    // no fallible operation after the Core write, nor a second edge search.
    let mut host = call.vm().host_context();
    host.scope_state_mut::<LuaHeap>()
        .expect("prepared Lua heap")
        .apply_shared_replacement(permission, barrier);
    t.current = replacement;
    t.next = Site::Closed;
    host.scope_state_mut::<RuntimeState>()
        .expect("prepared shared owner")
        .shared_capture
        .ticket = Some(t);
    Ok(Value::Null)
}

fn collect(call: &mut OwnedHostCall<'_>, site: Site) -> Result<Value, VmError> {
    let mut t = ticket(call, site)?;
    let p = t.proof;
    let vm = call.vm_ref();
    let frame = frames(
        vm,
        p.sites[site as usize],
        (site == Site::Active).then_some(p.get),
    )?;
    let (keep, captured, closures): (&Value, Option<Value>, &[ClosureRef]) =
        match (site, call.args()) {
            (Site::Pair, [keep, Value::Callable(get), Value::Callable(set)]) => {
                require(
                    cleared(vm, &[p.orphan])
                        && same_callable(at_local(vm, p.getter), get)
                        && same_callable(at_local(vm, p.setter), set)
                        && Weak::ptr_eq(&Arc::downgrade(get), &t.callables[0])
                        && Weak::ptr_eq(&Arc::downgrade(set), &t.callables[1]),
                    "shared upvalue pair roots",
                )?;
                (keep, None, &t.closures)
            }
            (Site::Closed, [keep, Value::Callable(get)]) => {
                require(
                    cleared(vm, &[p.setter, p.replacement])
                        && same_callable(at_local(vm, p.getter), get)
                        && Weak::ptr_eq(&Arc::downgrade(get), &t.callables[0]),
                    "shared upvalue closed root",
                )?;
                (keep, None, &t.closures[..1])
            }
            (Site::Active, [capture, keep]) => {
                let f = frame.expect("certified getter frame");
                let local = |s| vm.locals().get(f.local_base + usize::from(s));
                require(
                    cleared(vm, &[p.getter, p.setter, p.replacement])
                        && matches!(local(p.junk), Some(Value::Null))
                        && same_array(local(p.get.capture), capture)
                        && same_array(local(p.get.param), keep),
                    "shared upvalue active getter operands",
                )?;
                (keep, Some(capture.clone()), &t.closures[..1])
            }
            (Site::Retired, [keep]) => {
                require(
                    cleared(vm, &[p.getter, p.setter, p.replacement, p.result]),
                    "shared upvalue carriers not retired",
                )?;
                (keep, None, &[])
            }
            _ => return Err(fault("shared upvalue collection arguments")),
        };
    require(
        cleared(vm, &[p.source]) && same_array(at_local(vm, p.keep), keep),
        "shared upvalue keep root",
    )?;
    let keep = keep.clone();
    let mut host = call.vm().host_context();
    let mode = runtime_collection(&mut host)?;
    t.keep.check(&host, Some(&keep))?;
    t.current.check(&host, captured.as_ref())?;
    let h = checked_heap(&host)?;
    h.check_capture_idle().map_err(heap_fault)?;
    mirror(h, &t, 0)?;
    if site == Site::Pair {
        mirror(h, &t, 1)?;
    }
    let count = match mode {
        Collection::Enabled => {
            #[cfg(test)]
            let (tables, test_closures) = collection_control(&mut host, &t, site, closures)?;
            #[cfg(test)]
            let (tables, closures) = (tables.as_slice(), test_closures.as_slice());
            #[cfg(not(test))]
            let tables = &[t.keep.table];
            let report =
                heap::collect_shared_capture(&mut host, tables, closures).map_err(heap_fault)?;
            #[cfg(test)]
            {
                state(&mut host)?.report = Some(report);
            }
            report.live_nodes
        }
        Collection::Disabled => 0,
    };
    let s = state(&mut host)?;
    t.next = match site {
        Site::Pair => Site::Write,
        Site::Closed => Site::Active,
        Site::Active => Site::Retired,
        Site::Retired => {
            s.retire();
            return Ok(Value::Float(f64::from(count)));
        }
        _ => unreachable!("collection sites checked above"),
    };
    s.ticket = Some(t);
    Ok(Value::Float(f64::from(count)))
}

#[cfg(test)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Omission {
    pub(crate) root_mask: u8,
    pub(crate) edge_mask: u8,
    pub(crate) old_root: bool,
    pub(crate) drop_current: bool,
    pub(crate) skip_core: bool,
    pub(crate) replay_get: bool,
    pub(crate) skip_barrier: bool,
}

#[cfg(test)]
fn take_omission(host: &mut HostContext<'_>, site: Site) -> Omission {
    let s = state(host).expect("certified shared owner");
    if s.omission.is_some_and(|(expected, _)| site == expected) {
        return s.omission.take().expect("matching control").1;
    }
    Omission::default()
}

#[cfg(test)]
fn collection_control(
    host: &mut HostContext<'_>,
    t: &Ticket,
    site: Site,
    closures: &[ClosureRef],
) -> Result<(Vec<TableRef>, Vec<ClosureRef>), VmError> {
    let mut tables = vec![t.keep.table];
    let control = take_omission(host, site);
    let mut closures: Vec<_> = closures
        .iter()
        .copied()
        .enumerate()
        .filter_map(|(i, r)| (control.root_mask & (1 << i) == 0).then_some(r))
        .collect();
    if site == Site::Pair && control.edge_mask != 0 {
        heap::with_heap(host, |h| {
            for (i, r) in t.closures.into_iter().enumerate() {
                if control.edge_mask & (1 << i) != 0 {
                    h.unlink_closed_capture_edge(r)?;
                }
            }
            Ok(())
        })
        .map_err(heap_fault)?;
    }
    if site == Site::Closed && control.old_root {
        tables.push(t.old.table);
    }
    if site == Site::Closed && control.drop_current {
        heap::with_heap(host, |h| h.clear_upvalue(t.cell)).map_err(heap_fault)?;
    }
    if site == Site::Retired && control.replay_get {
        closures.push(t.closures[0]);
    }
    Ok((tables, closures))
}
