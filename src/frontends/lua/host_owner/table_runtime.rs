//! Production table shells on the one execution-scope LuaHeap.
//!
//! External aliases are a bounded lease count. The hold is an object-key edge
//! on a private anchor that occupies one issued root slot. The anchor is roots
//! metadata in the same graph, not a new object-id space and not a guest value.

use std::sync::OnceLock;

use vm::{
    CallOutcome, CallReturn, HostContext, HostFunctionSchema, HostOwnedFunction, HostParamPassing,
    HostParamSchema, HostTypeSchema, OwnedHostCall, Value, Vm, VmError,
};

use super::super::heap::{self, GuestKey, StoredField, TableRef};
use super::value_carrier::{self, Payload};

pub(crate) const NEW: &str = "lua_table::new";
pub(crate) const GET: &str = "lua_table::get";
pub(crate) const SET: &str = "lua_table::set";
pub(crate) const COLLECT: &str = "lua_table::collect";

const LEASE_BOUND: usize = 4096;

#[derive(Clone, Copy)]
struct Lease {
    slot: u32,
    generation: u32,
    count: u32,
}

#[derive(Default)]
struct TableLedger {
    anchor: Option<TableRef>,
    frame: Option<heap::RootFrameId>,
    leases: Vec<Lease>,
}

pub(crate) fn specs() -> Vec<HostFunctionSchema> {
    static SPECS: OnceLock<Vec<HostFunctionSchema>> = OnceLock::new();
    SPECS.get_or_init(|| {
        let value = value_carrier::resource_schema();
        let borrowed = |name: &str| {
            HostParamSchema::with_passing(name, value.clone(), HostParamPassing::Borrow)
        };
        vec![
            HostFunctionSchema::with_return(NEW, vec![], value.clone()),
            HostFunctionSchema::with_return(GET, vec![borrowed("table"), borrowed("key")], value.clone()),
            HostFunctionSchema::with_return(
                SET,
                vec![borrowed("table"), borrowed("key"), borrowed("value")],
                HostTypeSchema::Null,
            ),
            HostFunctionSchema::with_return(COLLECT, vec![borrowed("option")], value),
        ]
    })
    .clone()
}

pub(crate) fn dispatch(name: &str, call: &mut OwnedHostCall<'_>) -> Result<Payload, VmError> {
    match name {
        NEW => new_table(call.vm()),
        GET => get_field(call),
        SET => {
            set_field(call)?;
            Ok(Payload::Nil)
        }
        COLLECT => collect(call),
        _ => Err(fault(format!("unknown table host {name}"))),
    }
}

pub(crate) fn retain(vm: &mut Vm, table: TableRef) -> Result<(), VmError> {
    let mut host = vm.host_context();
    boot(&mut host)?;
    retain_host(&mut host, table)
}

pub(crate) fn release(vm: &mut Vm, table: TableRef) -> Result<(), VmError> {
    let mut host = vm.host_context();
    boot(&mut host)?;
    release_host(&mut host, table)
}

pub(crate) fn length(vm: &mut Vm, table: TableRef) -> Result<Payload, VmError> {
    let mut host = vm.host_context();
    let border = heap::with_heap(&mut host, |heap| heap.raw_border(table)).map_err(fault)?;
    Ok(Payload::Number(border.to_bits()))
}

/// Drops the anchor frame after every external shell has been closed.
pub(crate) fn release_frame(vm: &mut Vm) {
    let mut host = vm.host_context();
    let frame = host
        .scope_state_mut::<TableLedger>()
        .and_then(|ledger| ledger.frame.take());
    if let Some(ledger) = host.scope_state_mut::<TableLedger>() {
        ledger.anchor = None;
        ledger.leases.clear();
    }
    if let Some(frame) = frame {
        let _ = heap::with_heap(&mut host, |heap| heap.leave_roots(frame));
    }
}

fn boot(host: &mut HostContext) -> Result<(), VmError> {
    super::runtime_collection(host).map(|_| ())
}

fn new_table(vm: &mut Vm) -> Result<Payload, VmError> {
    let mut host = vm.host_context();
    let enabled = collection_enabled(&mut host)?;
    ensure_anchor(&mut host)?;
    if enabled && under_pressure(&mut host)? {
        relieve_pressure(&mut host)?;
    }
    match publish_retained(&mut host) {
        Ok(payload) => Ok(payload),
        Err(error) if enabled && is_capacity(&error) => {
            collect_for_retry(&mut host)?;
            publish_retained(&mut host)
        }
        Err(error) => Err(error),
    }
}

fn publish_retained(host: &mut HostContext) -> Result<Payload, VmError> {
    let (table, token) = heap::publish_table(host).map_err(fault)?;
    if let Err(error) = retain_host(host, table) {
        clear_pending(host);
        let _ = heap::abandon_published_table(host, table, token);
        return Err(error);
    }
    note_published(host, table, token);
    Ok(Payload::Table { table, token })
}

fn get_field(call: &mut OwnedHostCall<'_>) -> Result<Payload, VmError> {
    let receiver = table_arg(call, 0)?;
    let key_payload = value_carrier::borrow_payload(call, 1).map_err(fault)?;
    let mut host = call.vm().host_context();
    boot(&mut host)?;
    heap::with_heap(&mut host, |heap| heap.require_live(receiver)).map_err(fault)?;
    if invalid_read_key(&key_payload) {
        return Ok(Payload::Nil);
    }
    let key = guest_key(&key_payload)?;
    let stored = heap::with_heap(&mut host, |heap| heap.read_guest(receiver, &key)).map_err(fault)?;
    match stored {
        StoredField::Absent => Ok(Payload::Nil),
        StoredField::Scalar(value) => scalar_payload(value),
        StoredField::Table(table) => {
            let raw = heap::with_heap(&mut host, |heap| heap.bound_token(table)).map_err(fault)?;
            let token = i64::try_from(raw).map_err(|_| fault("table token does not fit a product value"))?;
            retain_host(&mut host, table)?;
            Ok(Payload::Table { table, token })
        }
    }
}

fn set_field(call: &mut OwnedHostCall<'_>) -> Result<(), VmError> {
    let receiver = table_arg(call, 0)?;
    let key_payload = value_carrier::borrow_payload(call, 1).map_err(fault)?;
    let value_payload = value_carrier::borrow_payload(call, 2).map_err(fault)?;
    let mut host = call.vm().host_context();
    boot(&mut host)?;
    heap::with_heap(&mut host, |heap| heap.require_live(receiver)).map_err(fault)?;
    let key = guest_key(&key_payload)?;
    match value_payload {
        Payload::Nil => {
            heap::with_heap(&mut host, |heap| heap.clear_guest(receiver, &key)).map_err(fault)?;
        }
        Payload::Table { table, .. } => {
            heap::with_heap(&mut host, |heap| heap.write_guest_table(receiver, &key, table))
                .map_err(fault)?;
        }
        other => {
            let scalar = stored_scalar(&other)?;
            heap::with_heap(&mut host, |heap| heap.write_guest_scalar(receiver, &key, scalar))
                .map_err(fault)?;
        }
    }
    Ok(())
}

fn collect(call: &mut OwnedHostCall<'_>) -> Result<Payload, VmError> {
    let option = match value_carrier::borrow_payload(call, 0).map_err(fault)? {
        Payload::Bytes(bytes) => bytes,
        Payload::Nil => b"collect".to_vec(),
        _ => return Err(guest("attempt to call collectgarbage with a non-string option")),
    };
    match option.as_slice() {
        b"collect" => collect_now(call.vm()),
        b"count" => count_now(call.vm()),
        _ => Err(guest(
            "attempt to call collectgarbage with an unsupported option",
        )),
    }
}

fn collect_now(vm: &mut Vm) -> Result<Payload, VmError> {
    let mut host = vm.host_context();
    if !collection_enabled(&mut host)? {
        return Ok(number_payload(0.0));
    }
    heap::collect(&mut host).map_err(fault)?;
    Ok(number_payload(0.0))
}

fn count_now(vm: &mut Vm) -> Result<Payload, VmError> {
    let mut host = vm.host_context();
    let _ = collection_enabled(&mut host)?;
    let kib = heap::with_heap(&mut host, |heap| Ok(heap.logical_kib())).map_err(fault)?;
    Ok(number_payload(kib))
}

fn ensure_anchor(host: &mut HostContext) -> Result<TableRef, VmError> {
    if let Some(anchor) = host.scope_state::<TableLedger>().and_then(|ledger| ledger.anchor) {
        return Ok(anchor);
    }
    let (anchor, frame) = heap::with_heap(host, |heap| {
        let anchor = heap.alloc()?;
        let frame = match heap.enter_roots(1) {
            Ok(frame) => frame,
            Err(error) => {
                let _ = heap.rollback(anchor);
                return Err(error);
            }
        };
        if let Err(error) = heap.write_root(frame, 0, anchor) {
            let _ = heap.leave_roots(frame);
            let _ = heap.rollback(anchor);
            return Err(error);
        }
        Ok((anchor, frame))
    })
    .map_err(fault)?;
    let ledger = host
        .scope_state_or_insert_with(TableLedger::default)
        .map_err(|error| fault(error.to_string()))?;
    ledger.anchor = Some(anchor);
    ledger.frame = Some(frame);
    Ok(anchor)
}

fn retain_host(host: &mut HostContext, table: TableRef) -> Result<(), VmError> {
    let anchor = ensure_anchor(host)?;
    let count = lease_count(host, table);
    if count == 0 {
        let occupied = host
            .scope_state::<TableLedger>()
            .map(|ledger| ledger.leases.len())
            .unwrap_or(0);
        if occupied >= LEASE_BOUND {
            return Err(fault("table root lease bound exceeded"));
        }
        #[cfg(test)]
        if take_retain_inject(host, RetainPoint::BeforeEdge) {
            return Err(fault("injected table root lease failure"));
        }
        heap::with_heap(host, |heap| {
            heap.set_object_edge(anchor, table, table)?;
            Ok(())
        })
        .map_err(fault)?;
        #[cfg(test)]
        if take_retain_inject(host, RetainPoint::AfterEdge) {
            return Err(fault("injected table edge ledger failure"));
        }
    }
    let ledger = host
        .scope_state_or_insert_with(TableLedger::default)
        .map_err(|error| fault(error.to_string()))?;
    if let Some(lease) = ledger
        .leases
        .iter_mut()
        .find(|lease| lease.slot == table.slot() && lease.generation == table.generation())
    {
        lease.count = lease.count.saturating_add(1);
    } else {
        ledger.leases.push(Lease {
            slot: table.slot(),
            generation: table.generation(),
            count: 1,
        });
    }
    note_alias(host, table);
    Ok(())
}

fn release_host(host: &mut HostContext, table: TableRef) -> Result<(), VmError> {
    let count = lease_count(host, table);
    if count == 0 {
        return Ok(());
    }
    if count == 1 {
        let anchor = host
            .scope_state::<TableLedger>()
            .and_then(|ledger| ledger.anchor)
            .ok_or_else(|| fault("table root anchor is missing"))?;
        heap::with_heap(host, |heap| {
            heap.clear_object_edge(anchor, table)?;
            Ok(())
        })
        .map_err(fault)?;
    }
    if let Some(ledger) = host.scope_state_mut::<TableLedger>() {
        if count == 1 {
            ledger
                .leases
                .retain(|lease| lease.slot != table.slot() || lease.generation != table.generation());
        } else if let Some(lease) = ledger
            .leases
            .iter_mut()
            .find(|lease| lease.slot == table.slot() && lease.generation == table.generation())
        {
            lease.count -= 1;
        }
    }
    Ok(())
}

fn lease_count(host: &mut HostContext, table: TableRef) -> u32 {
    host.scope_state::<TableLedger>()
        .and_then(|ledger| {
            ledger
                .leases
                .iter()
                .find(|lease| lease.slot == table.slot() && lease.generation == table.generation())
                .map(|lease| lease.count)
        })
        .unwrap_or(0)
}

fn table_arg(call: &mut OwnedHostCall<'_>, index: usize) -> Result<TableRef, VmError> {
    match value_carrier::borrow_payload(call, index).map_err(fault)? {
        Payload::Table { table, .. } => Ok(table),
        _ => Err(guest("attempt to index a non-table value")),
    }
}

fn guest_key(payload: &Payload) -> Result<GuestKey, VmError> {
    match payload {
        Payload::Nil => Err(guest("table index is nil")),
        Payload::Bool(value) => Ok(GuestKey::Bool(*value)),
        Payload::Number(bits) => {
            let number = f64::from_bits(*bits);
            if number.is_nan() {
                return Err(guest("table index is NaN"));
            }
            Ok(GuestKey::Number(number))
        }
        Payload::Bytes(bytes) => Ok(GuestKey::Bytes(bytes.clone())),
        Payload::Table { table, .. } => Ok(GuestKey::Object(*table)),
    }
}

fn scalar_payload(value: Value) -> Result<Payload, VmError> {
    match value {
        Value::Null => Ok(Payload::Nil),
        Value::Bool(value) => Ok(Payload::Bool(value)),
        Value::Float(value) => Ok(Payload::Number(value.to_bits())),
        Value::Int(raw) => Ok(Payload::Number((raw as f64).to_bits())),
        Value::String(text) => Ok(Payload::Bytes(text.as_bytes().to_vec())),
        Value::Bytes(bytes) => Ok(Payload::Bytes(bytes.to_vec())),
        _ => Err(fault("stored table field is not a guest scalar")),
    }
}

fn stored_scalar(payload: &Payload) -> Result<Value, VmError> {
    match payload {
        Payload::Bool(value) => Ok(Value::Bool(*value)),
        Payload::Number(bits) => Ok(Value::Float(f64::from_bits(*bits))),
        Payload::Bytes(bytes) => Ok(Value::bytes(bytes.clone())),
        Payload::Nil | Payload::Table { .. } => Err(fault("internal scalar store saw a non-scalar")),
    }
}

pub(crate) fn owned_adapter(name: &str) -> Box<dyn HostOwnedFunction> {
    Box::new(TableAdapter {
        name: name.to_string(),
    })
}

struct TableAdapter {
    name: String,
}

impl HostOwnedFunction for TableAdapter {
    fn call(&mut self, call: &mut OwnedHostCall<'_>) -> Result<CallOutcome, VmError> {
        let payload = dispatch(self.name.as_str(), call)?;
        if self.name == SET {
            return Ok(CallOutcome::Return(CallReturn::one(Value::Null)));
        }
        let raw = value_carrier::issue_owned(call, payload)?;
        Ok(CallOutcome::Return(CallReturn::one(Value::Int(raw))))
    }
}

fn fault(message: impl std::fmt::Display) -> VmError {
    VmError::HostError(message.to_string())
}

fn number_payload(value: f64) -> Payload {
    Payload::Number(value.to_bits())
}

fn invalid_read_key(payload: &Payload) -> bool {
    match payload {
        Payload::Nil => true,
        Payload::Number(bits) => f64::from_bits(*bits).is_nan(),
        _ => false,
    }
}

fn collection_enabled(host: &mut HostContext) -> Result<bool, VmError> {
    Ok(matches!(
        super::runtime_collection(host)?,
        super::Collection::Enabled
    ))
}

/// Core's default resource-table cap. Automatic collection must stay inside it.
const NATIVE_RESOURCE_LIMIT: usize = 1024;
/// Room for the still-live table token and value shell, plus the new pair and
/// the field shells a constructor installs after `new` returns.
const ALLOCATION_HEADROOM: u32 = 8;

fn under_pressure(host: &mut HostContext) -> Result<bool, VmError> {
    let resources = host.resource_count();
    let stats = heap::stats(host).map_err(fault)?;
    let limits = heap::HeapLimits::production();
    Ok(resources.saturating_add(ALLOCATION_HEADROOM as usize) >= NATIVE_RESOURCE_LIMIT
        || stats.live_nodes.saturating_add(ALLOCATION_HEADROOM) >= limits.nodes
        || stats.edge_slots.saturating_add(ALLOCATION_HEADROOM) >= limits.edges)
}

fn relieve_pressure(host: &mut HostContext) -> Result<(), VmError> {
    compact_gaps(host)?;
    if under_pressure(host)? {
        heap::collect(host).map_err(fault)?;
    }
    Ok(())
}

fn collect_for_retry(host: &mut HostContext) -> Result<(), VmError> {
    compact_gaps(host)?;
    heap::collect(host).map_err(fault)?;
    Ok(())
}

fn compact_gaps(host: &mut HostContext) -> Result<(), VmError> {
    heap::with_heap(host, |heap| {
        heap.compact_cursor_gaps();
        Ok(())
    })
    .map_err(fault)
}

fn is_capacity(error: &VmError) -> bool {
    let text = error.to_string();
    text.contains("resource_limit_exceeded")
        || text.contains("lua heap node capacity")
        || text.contains("lua heap edge capacity")
}

fn guest(message: &str) -> VmError {
    VmError::HostError(format!("lua guest: {message}"))
}

#[derive(Clone, Copy)]
enum IssueHold {
    Alias(TableRef),
    Published { table: TableRef, token: i64 },
}

#[derive(Default)]
struct PendingIssue {
    hold: Option<IssueHold>,
}

fn note_alias(host: &mut HostContext, table: TableRef) {
    let _ = host.scope_state_or_insert_with(PendingIssue::default);
    if let Some(pending) = host.scope_state_mut::<PendingIssue>() {
        pending.hold = Some(IssueHold::Alias(table));
    }
}

fn note_published(host: &mut HostContext, table: TableRef, token: i64) {
    let _ = host.scope_state_or_insert_with(PendingIssue::default);
    if let Some(pending) = host.scope_state_mut::<PendingIssue>() {
        pending.hold = Some(IssueHold::Published { table, token });
    }
}

fn clear_pending(host: &mut HostContext) {
    if let Some(pending) = host.scope_state_mut::<PendingIssue>() {
        pending.hold = None;
    }
}

fn take_pending(vm: &mut Vm) -> Option<IssueHold> {
    vm.host_context()
        .scope_state_mut::<PendingIssue>()
        .and_then(|pending| pending.hold.take())
}

pub(crate) fn commit_pending(vm: &mut Vm) {
    let _ = take_pending(vm);
}

pub(crate) fn undo_pending(vm: &mut Vm) {
    let Some(hold) = take_pending(vm) else {
        return;
    };
    match hold {
        IssueHold::Alias(table) => {
            let _ = release(vm, table);
        }
        IssueHold::Published { table, token } => {
            let _ = release(vm, table);
            let _ = heap::abandon_published_table(&mut vm.host_context(), table, token);
        }
    }
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum RetainPoint {
    BeforeEdge,
    AfterEdge,
}

#[cfg(test)]
#[derive(Default)]
struct RetainInject {
    before_edge: bool,
    after_edge: bool,
}

#[cfg(test)]
fn take_retain_inject(host: &mut HostContext, point: RetainPoint) -> bool {
    let Some(inject) = host.scope_state_mut::<RetainInject>() else {
        return false;
    };
    match point {
        RetainPoint::BeforeEdge => {
            let armed = inject.before_edge;
            inject.before_edge = false;
            armed
        }
        RetainPoint::AfterEdge => {
            let armed = inject.after_edge;
            inject.after_edge = false;
            armed
        }
    }
}

#[cfg(test)]
fn arm_retain_inject(vm: &mut Vm, point: RetainPoint) {
    let mut host = vm.host_context();
    let _ = host.scope_state_or_insert_with(RetainInject::default);
    if let Some(inject) = host.scope_state_mut::<RetainInject>() {
        match point {
            RetainPoint::BeforeEdge => inject.before_edge = true,
            RetainPoint::AfterEdge => inject.after_edge = true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vm::resource::HostResource;
    use vm::{Value, VmStatus};

    fn fresh() -> Vm {
        let mut vm = Vm::new(vm::Program::with_imports_and_debug(
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
        ));
        super::super::install(&mut vm, super::super::Collection::Enabled).expect("install");
        vm
    }

    fn occupancy(vm: &mut Vm) -> (u32, u32, u32, usize) {
        let (stats, _, resources) = super::super::snapshot(vm);
        (
            stats.live_nodes,
            stats.edge_slots,
            stats.live_roots,
            resources,
        )
    }

    #[test]
    fn published_issue_failure_restores_nodes_edges_roots_and_resources() {
        let mut vm = fresh();
        ensure_anchor(&mut vm.host_context()).expect("anchor");
        let before = occupancy(&mut vm);
        publish_retained(&mut vm.host_context()).expect("publish");
        let held = occupancy(&mut vm);
        assert!(held.0 > before.0, "publish must add a node");
        assert!(held.3 > before.3, "publish must add the table token");
        undo_pending(&mut vm);
        assert_eq!(occupancy(&mut vm), before);
    }

    #[test]
    fn alias_issue_failure_releases_only_the_new_hold() {
        let mut vm = fresh();
        let payload = publish_retained(&mut vm.host_context()).expect("original");
        commit_pending(&mut vm);
        let Payload::Table { table, token } = payload else {
            panic!("original was not a table");
        };
        let rooted = occupancy(&mut vm);
        retain(&mut vm, table).expect("alias");
        let aliased = occupancy(&mut vm);
        assert_eq!(aliased.0, rooted.0, "an alias must not allocate a node");
        undo_pending(&mut vm);
        assert_eq!(occupancy(&mut vm), rooted);
        let still = heap::with_heap(&mut vm.host_context(), |heap| heap.bound_token(table))
            .expect("original token stays bound");
        assert_eq!(still, u64::try_from(token).expect("token"));
    }

    #[test]
    fn retain_failure_after_the_edge_does_not_keep_the_node() {
        let mut vm = fresh();
        ensure_anchor(&mut vm.host_context()).expect("anchor");
        let before = occupancy(&mut vm);
        arm_retain_inject(&mut vm, RetainPoint::AfterEdge);
        let error = publish_retained(&mut vm.host_context()).expect_err("injected edge failure");
        assert!(
            error.to_string().contains("edge ledger"),
            "unexpected error {error}"
        );
        assert_eq!(occupancy(&mut vm), before);
    }

    #[test]
    fn retain_failure_before_the_edge_does_not_keep_the_node() {
        let mut vm = fresh();
        ensure_anchor(&mut vm.host_context()).expect("anchor");
        let before = occupancy(&mut vm);
        arm_retain_inject(&mut vm, RetainPoint::BeforeEdge);
        let error = publish_retained(&mut vm.host_context()).expect_err("injected lease failure");
        assert!(
            error.to_string().contains("lease"),
            "unexpected error {error}"
        );
        assert_eq!(occupancy(&mut vm), before);
    }

    #[test]
    fn repeated_anchor_release_does_not_accumulate_edges() {
        let mut vm = fresh();
        ensure_anchor(&mut vm.host_context()).expect("anchor");
        let before = occupancy(&mut vm);
        for _ in 0..64 {
            let payload = publish_retained(&mut vm.host_context()).expect("publish");
            commit_pending(&mut vm);
            let Payload::Table { table, .. } = payload else {
                panic!("not a table");
            };
            release(&mut vm, table).expect("release hold");
        }
        let after = occupancy(&mut vm);
        assert!(
            after.1 <= before.1.saturating_add(2),
            "anchor clear left edge gaps: before={} after={}",
            before.1,
            after.1
        );
    }

    struct Filler;

    impl vm::resource::HostResource for Filler {
        fn resource_type_key() -> Option<vm::ResourceTypeKey> {
            Some(vm::ResourceTypeKey::new("test.filler").expect("filler key"))
        }
    }

    fn host_program(ops: &[(&str, vm::ValueType)], emit: impl FnOnce(&mut vm::BytecodeBuilder)) -> vm::Program {
        let mut code = vm::BytecodeBuilder::new();
        emit(&mut code);
        let imports = ops
            .iter()
            .map(|(name, return_type)| {
                let function = host_function(name);
                vm::HostImport {
                    name: (*name).into(),
                    arity: u8::try_from(function.params.len()).expect("arity"),
                    return_type: *return_type,
                }
            })
            .collect();
        let schemas = ops
            .iter()
            .map(|(name, _)| {
                let (catalog, function_name) = host_catalog(name);
                let function = catalog.function(function_name).expect(function_name);
                vm::HostImportSchema::from_function(&catalog, function)
            })
            .collect();
        vm::Program::with_imports_and_debug(Vec::new(), code.finish(), imports, None)
            .with_host_import_schemas(schemas)
            .expect("host schemas")
    }

    fn host_catalog(name: &str) -> (std::sync::Arc<vm::HostApiCatalog>, &str) {
        if name.starts_with("lua_table::") {
            (super::super::table_catalog().expect("table catalog"), name)
        } else {
            (super::super::value_catalog().expect("value catalog"), name)
        }
    }

    fn host_function(name: &str) -> vm::HostFunctionSchema {
        let (catalog, name) = host_catalog(name);
        catalog.function(name).expect(name).clone()
    }

    fn bound(program: vm::Program) -> Vm {
        let mut vm = Vm::new(program);
        super::super::install(&mut vm, super::super::Collection::Enabled).expect("install");
        let mut registry = vm::HostFunctionRegistry::empty();
        super::super::register(&mut registry).expect("register production hosts");
        registry.bind_vm_cached(&mut vm).expect("bind production hosts");
        vm
    }

    fn fill_leaving(vm: &mut Vm, leave: usize) -> Vec<u64> {
        let mut raws = Vec::new();
        while vm.execution_scope().resources().len() + leave < super::NATIVE_RESOURCE_LIMIT {
            let created = vm
                .execution_scope()
                .push_resource(Filler)
                .expect("filler slot");
            raws.push(created.handle().raw());
        }
        assert_eq!(
            vm.execution_scope().resources().len() + leave,
            super::NATIVE_RESOURCE_LIMIT
        );
        raws
    }

    fn filler_open(vm: &mut Vm, raw: u64) -> bool {
        let Ok(handle) = vm::ResourceHandle::from_raw(raw) else {
            return false;
        };
        let key = Filler::resource_type_key().expect("key");
        vm.execution_scope()
            .resources()
            .validate_resource_type_key(handle, &key)
            .is_ok()
    }

    fn shell_table(vm: &mut Vm, raw: i64) -> Option<(TableRef, i64)> {
        let handle = vm::ResourceHandle::from_raw(raw as u64).ok()?;
        let key = super::super::value_carrier::LuaValueCarrier::key();
        let host = vm.host_context();
        let borrowed = host
            .borrow_resource_with_key::<super::super::value_carrier::LuaValueCarrier>(handle, &key)
            .ok()?;
        match borrowed.get().payload() {
            super::super::value_carrier::Payload::Table { table, token } => Some((*table, *token)),
            _ => None,
        }
    }

    fn hold_count(vm: &mut Vm, table: TableRef) -> u32 {
        vm.host_context()
            .scope_state::<super::TableLedger>()
            .and_then(|ledger| {
                ledger
                    .leases
                    .iter()
                    .find(|lease| lease.slot == table.slot() && lease.generation == table.generation())
                    .map(|lease| lease.count)
            })
            .unwrap_or(0)
    }

    fn graph(vm: &mut Vm) -> (u32, u32, usize) {
        let (stats, _, resources) = super::super::snapshot(vm);
        (stats.live_nodes, stats.live_edges, resources)
    }

    fn token_open(vm: &mut Vm, token: i64) -> bool {
        let Ok(handle) = vm::ResourceHandle::from_raw(token as u64) else {
            return false;
        };
        let key = heap::LuaTableResource::resource_type_key().expect("table key");
        vm.execution_scope()
            .resources()
            .validate_resource_type_key(handle, &key)
            .is_ok()
    }

    /// The failing call is a real VM dispatch into the production adapter.
    /// Deleting `undo_pending` from `issue_owned` leaves the published node,
    /// token, or extra hold visible here.
    #[test]
    fn table_final_production_new_issue_failure_rolls_back() {
        let program = host_program(&[("lua_table::new", vm::ValueType::Int)], |code| {
            code.call(0, 0);
            code.ret();
        });
        let mut vm = bound(program);
        let baseline = publish_retained(&mut vm.host_context()).expect("baseline table");
        commit_pending(&mut vm);
        let Payload::Table { table, token } = baseline else {
            panic!("baseline was not a table");
        };
        let holds = hold_count(&mut vm, table);
        let fillers = fill_leaving(&mut vm, 1);
        let before = graph(&mut vm);
        let error = vm.run().expect_err("new must fail when one slot remains");
        let text = error.to_string();
        assert!(
            text.contains("resource_limit_exceeded"),
            "production issue must fail at the shell push, got {text}"
        );
        assert_eq!(graph(&mut vm), before, "new failure must undo the published table");
        assert_eq!(hold_count(&mut vm, table), holds, "existing hold must stay");
        assert!(token_open(&mut vm, token), "baseline token must stay open");
        assert!(fillers.iter().all(|raw| filler_open(&mut vm, *raw)));
        assert_eq!(
            heap::with_heap(&mut vm.host_context(), |heap| heap.bound_token(table)).expect("bound"),
            u64::try_from(token).expect("token")
        );
    }

    #[test]
    fn table_final_production_get_and_clone_issue_failure_keeps_holds() {
        let clone_program = host_program(
            &[
                ("lua_table::new", vm::ValueType::Int),
                ("lua_value::clone", vm::ValueType::Int),
            ],
            |code| {
                code.call(0, 0);
                code.stloc(0);
                code.ldloc(0);
                code.call(1, 1);
                code.ret();
            },
        );
        let mut clone_vm = bound(clone_program);
        clone_vm.set_fuel(2);
        assert_eq!(clone_vm.run().expect("pause after new"), VmStatus::Yielded);
        let Value::Int(shell_raw) = clone_vm.locals()[0] else {
            panic!("clone fixture did not save a shell, locals={:?}", clone_vm.locals());
        };
        let (table, token) = shell_table(&mut clone_vm, shell_raw).expect("table shell");
        let holds = hold_count(&mut clone_vm, table);
        let fillers = fill_leaving(&mut clone_vm, 0);
        let before = graph(&mut clone_vm);
        clone_vm.set_fuel(64);
        let error = clone_vm.run().expect_err("clone issue must fail when full");
        assert!(
            error.to_string().contains("resource_limit_exceeded"),
            "clone issue error: {error}"
        );
        assert_eq!(graph(&mut clone_vm), before, "clone failure must not keep a new node");
        assert_eq!(hold_count(&mut clone_vm, table), holds, "clone must undo the new alias hold");
        assert!(token_open(&mut clone_vm, token));
        assert!(filler_open(&mut clone_vm, fillers[0]));

        let get_program = host_program(
            &[
                ("lua_table::new", vm::ValueType::Int),
                ("lua_table::set", vm::ValueType::Null),
                ("lua_table::get", vm::ValueType::Int),
            ],
            |code| {
                code.call(0, 0);
                code.stloc(0);
                code.call(0, 0);
                code.stloc(1);
                code.ldloc(0);
                code.ldloc(0);
                code.ldloc(1);
                code.call(1, 3);
                code.ldloc(0);
                code.ldloc(0);
                code.call(2, 2);
                code.ret();
            },
        );
        let mut get_vm = bound(get_program);
        get_vm.set_fuel(8);
        assert_eq!(get_vm.run().expect("pause after set"), VmStatus::Yielded);
        let Value::Int(receiver_raw) = get_vm.locals()[0] else {
            panic!("get receiver missing: {:?}", get_vm.locals());
        };
        let Value::Int(child_raw) = get_vm.locals()[1] else {
            panic!("get child missing: {:?}", get_vm.locals());
        };
        let (receiver, receiver_token) = shell_table(&mut get_vm, receiver_raw).expect("receiver");
        let (child, child_token) = shell_table(&mut get_vm, child_raw).expect("child");
        let receiver_holds = hold_count(&mut get_vm, receiver);
        let child_holds = hold_count(&mut get_vm, child);
        let fillers = fill_leaving(&mut get_vm, 0);
        let before = graph(&mut get_vm);
        get_vm.set_fuel(64);
        let error = get_vm.run().expect_err("get issue must fail when full");
        assert!(
            error.to_string().contains("resource_limit_exceeded"),
            "get issue error: {error}"
        );
        assert_eq!(graph(&mut get_vm), before, "get failure must not keep a new node");
        assert_eq!(hold_count(&mut get_vm, receiver), receiver_holds);
        assert_eq!(
            hold_count(&mut get_vm, child),
            child_holds,
            "get must undo only the new alias hold"
        );
        assert!(token_open(&mut get_vm, receiver_token));
        assert!(token_open(&mut get_vm, child_token));
        assert!(filler_open(&mut get_vm, fillers[0]));
    }

    #[test]
    fn table_final_guest_fault_drops_shells_and_keeps_token() {
        let program = host_program(
            &[
                ("lua_table::new", vm::ValueType::Int),
                ("lua_value::unm", vm::ValueType::Int),
            ],
            |code| {
                code.call(0, 0);
                code.stloc(0);
                code.ldloc(0);
                code.call(1, 1);
                code.ret();
            },
        );
        let mut vm = bound(program);
        vm.set_fuel(2);
        assert_eq!(vm.run().expect("pause"), VmStatus::Yielded);
        let Value::Int(shell_raw) = vm.locals()[0] else {
            panic!("guest fixture shell missing");
        };
        let (table, token) = shell_table(&mut vm, shell_raw).expect("table");
        assert!(token_open(&mut vm, token));
        vm.set_fuel(64);
        let error = super::super::Collection::run_vm(&mut vm, None).expect_err("guest fault");
        let text = error.to_string();
        assert!(
            text.contains("lua guest:") && text.contains("attempt to"),
            "original guest error must survive close, got {text}"
        );
        assert!(shell_table(&mut vm, shell_raw).is_none(), "owned shell must be gone");
        assert!(token_open(&mut vm, token), "canonical token waits for collect or scope close");
        let host = vm.host_context();
        let roots = host.scope_state::<super::TableLedger>();
        assert!(
            roots.map(|ledger| ledger.frame.is_none()).unwrap_or(true),
            "guest close must drop the root frame"
        );
        assert!(
            roots.map(|ledger| ledger.leases.is_empty()).unwrap_or(true),
            "guest close must drop leases"
        );
        let _ = table;
    }

    #[test]
    fn table_final_collect_closes_unrooted_cycle_and_keeps_live_table() {
        let collected = cycle_after_collect(true);
        assert!(collected.live_open, "independent live table token must stay open");
        assert!(!collected.cycle_open, "unrooted cycle token must close");
        assert!(
            collected.collections_after > collected.collections_before,
            "collect must change the collection count"
        );
        assert!(
            collected.nodes_after < collected.nodes_before,
            "collect must drop the unrooted cycle node: before={} after={}",
            collected.nodes_before,
            collected.nodes_after
        );

        let omitted = cycle_after_collect(false);
        assert!(omitted.live_open, "omit-collect live token stays open");
        assert!(omitted.cycle_open, "omit-collect cycle token stays open");
        assert_eq!(omitted.collections_after, omitted.collections_before);
    }

    struct CycleObs {
        live_open: bool,
        cycle_open: bool,
        nodes_before: u32,
        nodes_after: u32,
        collections_before: u32,
        collections_after: u32,
    }

    fn cycle_after_collect(collect: bool) -> CycleObs {
        let mut ops = vec![
            ("lua_table::new", vm::ValueType::Int),
            ("lua_table::set", vm::ValueType::Null),
            ("lua_value::close", vm::ValueType::Null),
        ];
        if collect {
            ops.push(("lua_value::nil", vm::ValueType::Int));
            ops.push(("lua_table::collect", vm::ValueType::Int));
        }
        let program = host_program(&ops, |code| {
            code.call(0, 0);
            code.stloc(0);
            code.call(0, 0);
            code.stloc(1);
            code.ldloc(1);
            code.ldloc(1);
            code.ldloc(1);
            code.call(1, 3);
            code.ldloc(1);
            code.call(2, 1);
            if collect {
                code.call(3, 0);
                code.call(4, 1);
                code.pop();
            }
            code.ldloc(0);
            code.ret();
        });
        let mut vm = bound(program);
        vm.set_fuel(4);
        assert_eq!(vm.run().expect("both tables exist"), VmStatus::Yielded);
        let Value::Int(live_shell) = vm.locals()[0] else {
            panic!("live shell missing");
        };
        let Value::Int(cycle_shell) = vm.locals()[1] else {
            panic!("cycle shell missing");
        };
        let (_, live_token) = shell_table(&mut vm, live_shell).expect("live table");
        let (_, cycle_token) = shell_table(&mut vm, cycle_shell).expect("cycle table");
        let (stats, _, _) = super::super::snapshot(&mut vm);
        let nodes_before = stats.live_nodes;
        let collections_before = stats.collections;
        vm.set_fuel(64);
        assert_eq!(vm.run().expect("finish cycle"), VmStatus::Halted);
        let (stats, _, _) = super::super::snapshot(&mut vm);
        CycleObs {
            live_open: token_open(&mut vm, live_token),
            cycle_open: token_open(&mut vm, cycle_token),
            nodes_before,
            nodes_after: stats.live_nodes,
            collections_before,
            collections_after: stats.collections,
        }
    }
}
