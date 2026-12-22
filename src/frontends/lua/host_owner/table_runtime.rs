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
pub(crate) const SET_META: &str = "lua_table::setmeta";
pub(crate) const GET_META: &str = "lua_table::getmeta";
pub(crate) const COLLECT: &str = "lua_table::collect";

const LEASE_BOUND: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq)]
enum LeaseKind {
    Table,
    Closure,
    Upvalue,
    Userdata,
}

#[derive(Clone, Copy)]
struct Lease {
    kind: LeaseKind,
    slot: u32,
    generation: u32,
    count: u32,
}

#[derive(Default)]
struct TableLedger {
    anchor: Option<TableRef>,
    frame: Option<heap::RootFrameId>,
    leases: Vec<Lease>,
    string_table: Option<TableRef>,
}

pub(crate) fn specs() -> Vec<HostFunctionSchema> {
    static SPECS: OnceLock<Vec<HostFunctionSchema>> = OnceLock::new();
    SPECS
        .get_or_init(|| {
            let value = value_carrier::resource_schema();
            let borrowed = |name: &str| {
                HostParamSchema::with_passing(name, value.clone(), HostParamPassing::Borrow)
            };
            vec![
                HostFunctionSchema::with_return(NEW, vec![], value.clone()),
                HostFunctionSchema::with_return(
                    GET,
                    vec![borrowed("table"), borrowed("key")],
                    value.clone(),
                ),
                HostFunctionSchema::with_return(
                    SET,
                    vec![borrowed("table"), borrowed("key"), borrowed("value")],
                    HostTypeSchema::Null,
                ),
                HostFunctionSchema::with_return(
                    SET_META,
                    vec![borrowed("table"), borrowed("meta")],
                    value.clone(),
                ),
                HostFunctionSchema::with_return(GET_META, vec![borrowed("value")], value.clone()),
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
        SET_META => set_meta(call),
        GET_META => get_meta(call),
        COLLECT => collect(call),
        _ => Err(fault(format!("unknown table host {name}"))),
    }
}

pub(crate) fn retain(vm: &mut Vm, table: TableRef) -> Result<(), VmError> {
    let mut host = vm.host_context();
    boot(&mut host)?;
    retain_host(&mut host, table, true)
}

pub(crate) fn retain_direct(vm: &mut Vm, table: TableRef) -> Result<(), VmError> {
    let mut host = vm.host_context();
    boot(&mut host)?;
    retain_host(&mut host, table, false)
}

pub(crate) fn retain_closure(vm: &mut Vm, closure: heap::ClosureRef) -> Result<(), VmError> {
    let mut host = vm.host_context();
    boot(&mut host)?;
    retain_object(
        &mut host,
        LeaseKind::Closure,
        closure.slot(),
        closure.generation(),
        |heap, anchor| heap.hold_closure(anchor, closure),
    )
}

pub(crate) fn release_closure(vm: &mut Vm, closure: heap::ClosureRef) -> Result<(), VmError> {
    let mut host = vm.host_context();
    release_object(
        &mut host,
        LeaseKind::Closure,
        closure.slot(),
        closure.generation(),
        |heap, anchor| heap.release_hold_closure(anchor, closure),
    )
}

pub(crate) fn retain_upvalue(vm: &mut Vm, cell: heap::UpvalueRef) -> Result<(), VmError> {
    let mut host = vm.host_context();
    boot(&mut host)?;
    retain_object(
        &mut host,
        LeaseKind::Upvalue,
        cell.slot(),
        cell.generation(),
        |heap, anchor| heap.hold_upvalue(anchor, cell),
    )
}

pub(crate) fn release_upvalue(vm: &mut Vm, cell: heap::UpvalueRef) -> Result<(), VmError> {
    let mut host = vm.host_context();
    release_object(
        &mut host,
        LeaseKind::Upvalue,
        cell.slot(),
        cell.generation(),
        |heap, anchor| heap.release_hold_upvalue(anchor, cell),
    )
}

pub(crate) fn retain_userdata(vm: &mut Vm, userdata: heap::UserdataRef) -> Result<(), VmError> {
    let mut host = vm.host_context();
    boot(&mut host)?;
    retain_object(
        &mut host,
        LeaseKind::Userdata,
        userdata.slot(),
        userdata.generation(),
        |heap, anchor| heap.hold_userdata(anchor, userdata),
    )
}

pub(crate) fn release_userdata(vm: &mut Vm, userdata: heap::UserdataRef) -> Result<(), VmError> {
    let mut host = vm.host_context();
    release_object(
        &mut host,
        LeaseKind::Userdata,
        userdata.slot(),
        userdata.generation(),
        |heap, anchor| heap.release_hold_userdata(anchor, userdata),
    )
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

pub(crate) fn raw_border_len(vm: &mut Vm, table: TableRef) -> Result<f64, VmError> {
    let mut host = vm.host_context();
    boot(&mut host)?;
    heap::with_heap(&mut host, |heap| heap.raw_border(table)).map_err(fault)
}

pub(crate) fn new_table_untracked(vm: &mut Vm) -> Result<Payload, VmError> {
    let mut host = vm.host_context();
    alloc_with_gc_retry(&mut host, |host| {
        let (table, token) = heap::publish_table_production(host).map_err(fault)?;
        if let Err(error) = retain_host(host, table, false) {
            let _ = heap::abandon_published_table(host, table, token);
            return Err(error);
        }
        Ok(Payload::Table { table, token })
    })
}

/// Atomic production `table.pack` construction on the single `LuaHeap`.
/// Validates payload identities first, services any allowed scheduler pulse
/// before budget planning, preflights complete node/root/edge/lease room,
/// and precisely rolls back every partial mutation of this pack attempt on
/// any later failure without disturbing existing objects or hiding the
/// primary fault.
/// Private ownership transaction for one newly constructed `table.pack` result.
///
/// Carries the checked newly published table, its typed `lua.table` token, and
/// any freshly created anchor/root frame across `stdlib_runtime -> call_runtime`
/// until `CompletionCarrier` publication and ledger noting succeed. Consumed
/// exactly once by either [`Self::commit`] or [`Self::rollback`].
#[derive(Debug)]
pub(crate) struct PackTableTransaction {
    table: TableRef,
    token: i64,
    created_anchor: Option<(TableRef, heap::RootFrameId)>,
    record_safepoint_commit: bool,
}

impl PackTableTransaction {
    pub(crate) fn payload(&self) -> Payload {
        Payload::Table {
            table: self.table,
            token: self.token,
        }
    }

    pub(crate) fn table(&self) -> TableRef {
        self.table
    }

    pub(crate) fn commit(self, vm: &mut Vm) {
        if self.record_safepoint_commit {
            let mut host = vm.host_context();
            heap::record_safepoint_commit(&mut host);
        }
    }

    pub(crate) fn rollback(self, vm: &mut Vm) {
        let mut host = vm.host_context();
        rollback_pack_attempt(
            &mut host,
            self.created_anchor,
            Some((self.table, self.token)),
            true,
        );
    }
}

pub(crate) fn pack_table_atomic(
    vm: &mut Vm,
    args: &[Payload],
) -> Result<PackTableTransaction, VmError> {
    let mut host = vm.host_context();
    boot(&mut host)?;
    let non_nil_count = validate_pack_args(&mut host, args)?;
    let enabled = collection_enabled(&mut host)?;
    let stopped = scheduler_stopped(&mut host)?;
    let has_live_nodes = heap::stats(&mut host).map_err(fault)?.live_nodes > 0;
    if enabled && !stopped && has_live_nodes {
        if under_pressure(&mut host)? {
            relieve_pressure(&mut host)?;
        } else {
            heap::scheduler_safepoint_production(&mut host).map_err(fault)?;
        }
    }
    let (table, token, created_anchor) = match attempt_pack(&mut host, args, non_nil_count) {
        Ok(built) => built,
        Err(error) if enabled && !stopped && is_capacity(&error) => {
            if heap::stats(&mut host).map_err(fault)?.live_nodes > 0 {
                collect_for_retry(&mut host)?;
                attempt_pack(&mut host, args, non_nil_count)?
            } else {
                return Err(error);
            }
        }
        Err(error) => return Err(error),
    };
    Ok(PackTableTransaction {
        table,
        token,
        created_anchor,
        record_safepoint_commit: enabled,
    })
}

fn validate_pack_args(host: &mut HostContext, args: &[Payload]) -> Result<usize, VmError> {
    let mut non_nil = 0usize;
    heap::with_heap(host, |heap| {
        for val in args {
            match val {
                Payload::Nil => {}
                Payload::Bool(_) | Payload::Number(_) | Payload::Bytes(_) => {
                    non_nil += 1;
                }
                Payload::Table { table, .. } => {
                    heap.require_live(*table)?;
                    non_nil += 1;
                }
                Payload::Closure { closure } => {
                    heap.require_closure(*closure)?;
                    non_nil += 1;
                }
                Payload::Userdata { userdata, .. } => {
                    heap.require_userdata(*userdata)?;
                    non_nil += 1;
                }
            }
        }
        Ok(())
    })
    .map_err(fault)?;
    Ok(non_nil)
}

fn ensure_anchor_tracked(
    host: &mut HostContext,
) -> Result<(TableRef, Option<(TableRef, heap::RootFrameId)>), VmError> {
    if let Some(anchor) = host
        .scope_state::<TableLedger>()
        .and_then(|ledger| ledger.anchor)
    {
        return Ok((anchor, None));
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
    let ledger = match host.scope_state_or_insert_with(TableLedger::default) {
        Ok(ledger) => ledger,
        Err(error) => {
            let _ = heap::with_heap(host, |heap| heap.leave_roots(frame));
            let _ = heap::with_heap(host, |heap| heap.rollback_table_production(anchor));
            return Err(fault(error.to_string()));
        }
    };
    ledger.anchor = Some(anchor);
    ledger.frame = Some(frame);
    Ok((anchor, Some((anchor, frame))))
}

fn write_table_host(
    host: &mut HostContext,
    table: TableRef,
    key: &GuestKey,
    value_payload: &Payload,
) -> Result<(), VmError> {
    match value_payload {
        Payload::Nil => {
            heap::with_heap(host, |heap| heap.clear_guest(table, key)).map_err(fault)?;
        }
        Payload::Table { table: stored, .. } => {
            heap::with_heap(host, |heap| heap.write_guest_table(table, key, *stored))
                .map_err(fault)?;
        }
        Payload::Closure { closure } => {
            heap::with_heap(host, |heap| heap.write_guest_closure(table, key, *closure))
                .map_err(fault)?;
        }
        Payload::Userdata { userdata, .. } => {
            heap::with_heap(host, |heap| {
                heap.write_guest_userdata(table, key, *userdata)
            })
            .map_err(fault)?;
        }
        other => {
            let scalar = stored_scalar(other)?;
            heap::with_heap(host, |heap| heap.write_guest_scalar(table, key, scalar))
                .map_err(fault)?;
        }
    }
    Ok(())
}

type CreatedAnchor = (TableRef, heap::RootFrameId);
type PackAttempt = (TableRef, i64, Option<CreatedAnchor>);

fn rollback_pack_attempt(
    host: &mut HostContext,
    created_anchor: Option<CreatedAnchor>,
    published: Option<(TableRef, i64)>,
    retained: bool,
) {
    if let Some((table, token)) = published {
        if retained {
            let release_res = release_host(host, table);
            debug_assert!(
                release_res.is_ok(),
                "pack rollback release_host failed under synchronous unexposed-table invariant: {release_res:?}"
            );
        }
        let abandon_res = heap::abandon_published_table_production(host, table, token);
        debug_assert!(
            abandon_res.is_ok(),
            "pack rollback abandon_published_table_production failed under synchronous unexposed-table invariant: {abandon_res:?}"
        );
    }
    if let Some((anchor, frame)) = created_anchor {
        if let Some(ledger) = host.scope_state_mut::<TableLedger>()
            && ledger.anchor == Some(anchor)
        {
            ledger.anchor = None;
            ledger.frame = None;
        }
        let leave_res = heap::with_heap(host, |heap| heap.leave_roots(frame));
        debug_assert!(
            leave_res.is_ok(),
            "pack rollback leave_roots failed under synchronous fresh-anchor invariant: {leave_res:?}"
        );
        let anchor_res = heap::with_heap(host, |heap| heap.rollback_table_production(anchor));
        debug_assert!(
            anchor_res.is_ok(),
            "pack rollback anchor rollback_table_production failed under synchronous fresh-anchor invariant: {anchor_res:?}"
        );
    }
}

fn attempt_pack(
    host: &mut HostContext,
    args: &[Payload],
    non_nil_count: usize,
) -> Result<PackAttempt, VmError> {
    let has_anchor = host
        .scope_state::<TableLedger>()
        .and_then(|ledger| ledger.anchor)
        .is_some();
    let occupied_leases = host
        .scope_state::<TableLedger>()
        .map(|ledger| ledger.leases.len())
        .unwrap_or(0);
    if occupied_leases >= LEASE_BOUND {
        return Err(fault("table root lease bound exceeded"));
    }
    let extra_nodes = if has_anchor { 1u32 } else { 2u32 };
    let extra_roots = if has_anchor { 0u32 } else { 1u32 };
    let extra_edges = u32::try_from(non_nil_count)
        .ok()
        .and_then(|count| count.checked_add(2))
        .ok_or_else(|| fault(heap::HeapError::EdgeCapacity))?;
    heap::with_heap(host, |heap| {
        heap.preflight_stdlib_pack(extra_nodes, extra_roots, extra_edges)
    })
    .map_err(fault)?;

    let (_anchor, created_anchor) = ensure_anchor_tracked(host)?;
    let (table, token) = match heap::publish_table_production(host).map_err(fault) {
        Ok(pair) => pair,
        Err(error) => {
            rollback_pack_attempt(host, created_anchor, None, false);
            return Err(error);
        }
    };
    if let Err(error) = retain_host(host, table, false) {
        rollback_pack_attempt(host, created_anchor, Some((table, token)), false);
        return Err(error);
    }
    let write_result: Result<(), VmError> = (|| {
        for (idx, val) in args.iter().enumerate() {
            if !matches!(val, Payload::Nil) {
                #[cfg(test)]
                if take_pack_write_inject(host, idx) {
                    return Err(fault("injected pack field write failure"));
                }
                let key = GuestKey::Number((idx + 1) as f64);
                write_table_host(host, table, &key, val)?;
            }
        }
        let n_key = GuestKey::Bytes(b"n".to_vec());
        let n_val = number_payload(args.len() as f64);
        write_table_host(host, table, &n_key, &n_val)?;
        Ok(())
    })();
    if let Err(error) = write_result {
        rollback_pack_attempt(host, created_anchor, Some((table, token)), true);
        return Err(error);
    }
    Ok((table, token, created_anchor))
}

pub(crate) fn raw_get_unretained(
    vm: &mut Vm,
    table: TableRef,
    key_payload: &Payload,
) -> Result<Payload, VmError> {
    let mut host = vm.host_context();
    boot(&mut host)?;
    heap::with_heap(&mut host, |heap| heap.require_live(table)).map_err(fault)?;
    if invalid_read_key(key_payload) {
        return Ok(Payload::Nil);
    }
    let key = guest_key(key_payload)?;
    let stored = heap::with_heap(&mut host, |heap| heap.read_guest(table, &key)).map_err(fault)?;
    stored_to_payload_unretained(&mut host, stored)
}

pub(crate) fn raw_set_checked(
    vm: &mut Vm,
    table: TableRef,
    key_payload: &Payload,
    value_payload: &Payload,
) -> Result<Result<(), &'static str>, VmError> {
    if matches!(key_payload, Payload::Nil) {
        return Ok(Err("table index is nil"));
    }
    if matches!(key_payload, Payload::Number(bits) if f64::from_bits(*bits).is_nan()) {
        return Ok(Err("table index is NaN"));
    }
    write_table(vm, table, key_payload, value_payload)?;
    Ok(Ok(()))
}

pub(crate) fn metatable_field_unretained(
    vm: &mut Vm,
    value: &Payload,
    field: &[u8],
) -> Result<Option<Payload>, VmError> {
    let mut host = vm.host_context();
    boot(&mut host)?;
    let meta = match value {
        Payload::Table { table, .. } => {
            heap::with_heap(&mut host, |heap| heap.metatable(*table)).map_err(fault)?
        }
        Payload::Userdata { userdata, .. } => {
            heap::with_heap(&mut host, |heap| heap.userdata_metatable(*userdata)).map_err(fault)?
        }
        _ => return Ok(None),
    };
    let Some(meta) = meta else {
        return Ok(None);
    };
    let key = GuestKey::Bytes(field.to_vec());
    let stored = heap::with_heap(&mut host, |heap| heap.read_guest(meta, &key)).map_err(fault)?;
    match stored {
        StoredField::Absent => Ok(None),
        other => Ok(Some(stored_to_payload_unretained(&mut host, other)?)),
    }
}

pub(crate) fn next_entry_unretained(
    vm: &mut Vm,
    table: TableRef,
    cursor: &Payload,
) -> Result<Result<Option<(Payload, Payload)>, String>, VmError> {
    let mut host = vm.host_context();
    boot(&mut host)?;
    let key_cursor = match cursor {
        Payload::Nil => None,
        Payload::Number(bits) if f64::from_bits(*bits).is_nan() => {
            return Ok(Err("invalid key to 'next'".to_string()));
        }
        other => Some(guest_key(other)?),
    };
    let result = heap::with_heap(&mut host, |heap| {
        heap.next_guest_field(table, key_cursor.as_ref())
    });
    match result {
        Ok(None) => Ok(Ok(None)),
        Ok(Some((key, field))) => {
            let k_payload = guest_key_to_payload_unretained(&mut host, key)?;
            let v_payload = stored_to_payload_unretained(&mut host, field)?;
            Ok(Ok(Some((k_payload, v_payload))))
        }
        Err(heap::HeapError::NextCursorMissing) => Ok(Err("invalid key to 'next'".to_string())),
        Err(error) => Err(fault(error)),
    }
}

fn stored_to_payload_unretained(
    host: &mut HostContext,
    stored: StoredField,
) -> Result<Payload, VmError> {
    match stored {
        StoredField::Absent => Ok(Payload::Nil),
        StoredField::Scalar(value) => scalar_payload(value),
        StoredField::Table(found) => {
            let raw = heap::with_heap(host, |heap| heap.bound_token(found)).map_err(fault)?;
            let token = i64::try_from(raw)
                .map_err(|_| fault("table token does not fit a product value"))?;
            Ok(Payload::Table {
                table: found,
                token,
            })
        }
        StoredField::Closure(closure) => Ok(Payload::Closure { closure }),
        StoredField::Userdata(userdata) => {
            let raw =
                heap::with_heap(host, |heap| heap.bound_userdata_token(userdata)).map_err(fault)?;
            let token = i64::try_from(raw)
                .map_err(|_| fault("userdata token does not fit a product value"))?;
            Ok(Payload::Userdata { userdata, token })
        }
    }
}

fn guest_key_to_payload_unretained(
    host: &mut HostContext,
    key: GuestKey,
) -> Result<Payload, VmError> {
    match key {
        GuestKey::Bool(value) => Ok(Payload::Bool(value)),
        GuestKey::Number(number) => Ok(Payload::Number(number.to_bits())),
        GuestKey::Bytes(bytes) => Ok(Payload::Bytes(bytes)),
        GuestKey::Object(table) => {
            let raw = heap::with_heap(host, |heap| heap.bound_token(table)).map_err(fault)?;
            let token = i64::try_from(raw)
                .map_err(|_| fault("table token does not fit a product value"))?;
            Ok(Payload::Table { table, token })
        }
        GuestKey::Closure(closure) => Ok(Payload::Closure { closure }),
        GuestKey::Userdata(userdata) => {
            let raw =
                heap::with_heap(host, |heap| heap.bound_userdata_token(userdata)).map_err(fault)?;
            let token = i64::try_from(raw)
                .map_err(|_| fault("userdata token does not fit a product value"))?;
            Ok(Payload::Userdata { userdata, token })
        }
    }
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

fn scheduler_stopped(host: &mut HostContext) -> Result<bool, VmError> {
    heap::with_heap(host, |heap| Ok(heap.scheduler_state().stopped())).map_err(fault)
}

pub(crate) fn alloc_with_gc_retry<T>(
    host: &mut HostContext,
    mut alloc: impl FnMut(&mut HostContext) -> Result<T, VmError>,
) -> Result<T, VmError> {
    let enabled = collection_enabled(host)?;
    ensure_anchor(host)?;
    let stopped = scheduler_stopped(host)?;
    if enabled && !stopped {
        if under_pressure(host)? {
            relieve_pressure(host)?;
        } else {
            heap::scheduler_safepoint_production(host).map_err(fault)?;
        }
    }
    let value = match alloc(host) {
        Ok(value) => value,
        Err(error) if enabled && !stopped && is_capacity(&error) => {
            collect_for_retry(host)?;
            alloc(host)?
        }
        Err(error) => return Err(error),
    };
    if enabled {
        heap::record_safepoint_commit(host);
    }
    Ok(value)
}

fn new_table(vm: &mut Vm) -> Result<Payload, VmError> {
    let mut host = vm.host_context();
    alloc_with_gc_retry(&mut host, publish_retained)
}

fn publish_retained(host: &mut HostContext) -> Result<Payload, VmError> {
    let (table, token) = heap::publish_table_production(host).map_err(fault)?;
    if let Err(error) = retain_host(host, table, true) {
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
    let stored =
        heap::with_heap(&mut host, |heap| heap.read_guest(receiver, &key)).map_err(fault)?;
    match stored {
        StoredField::Absent => Ok(Payload::Nil),
        StoredField::Scalar(value) => scalar_payload(value),
        StoredField::Table(table) => {
            let raw = heap::with_heap(&mut host, |heap| heap.bound_token(table)).map_err(fault)?;
            let token = i64::try_from(raw)
                .map_err(|_| fault("table token does not fit a product value"))?;
            retain_host(&mut host, table, true)?;
            Ok(Payload::Table { table, token })
        }
        StoredField::Closure(closure) => {
            retain_object(
                &mut host,
                LeaseKind::Closure,
                closure.slot(),
                closure.generation(),
                |heap, anchor| heap.hold_closure(anchor, closure),
            )?;
            Ok(Payload::Closure { closure })
        }
        StoredField::Userdata(userdata) => {
            let raw = heap::with_heap(&mut host, |heap| heap.bound_userdata_token(userdata))
                .map_err(fault)?;
            let token = i64::try_from(raw)
                .map_err(|_| fault("userdata token does not fit a product value"))?;
            retain_object(
                &mut host,
                LeaseKind::Userdata,
                userdata.slot(),
                userdata.generation(),
                |heap, anchor| heap.hold_userdata(anchor, userdata),
            )?;
            Ok(Payload::Userdata { userdata, token })
        }
    }
}

fn table_payload(host: &mut HostContext, table: TableRef, note: bool) -> Result<Payload, VmError> {
    let raw = heap::with_heap(host, |heap| heap.bound_token(table)).map_err(fault)?;
    let token =
        i64::try_from(raw).map_err(|_| fault("table token does not fit a product value"))?;
    retain_host(host, table, note)?;
    Ok(Payload::Table { table, token })
}

fn set_meta(call: &mut OwnedHostCall<'_>) -> Result<Payload, VmError> {
    let owner = table_arg(call, 0)?;
    let meta = value_carrier::borrow_payload(call, 1).map_err(fault)?;
    let mut host = call.vm().host_context();
    boot(&mut host)?;
    match &meta {
        Payload::Nil => {
            heap::with_heap(&mut host, |heap| heap.set_metatable_production(owner, None))
                .map_err(fault)?;
        }
        Payload::Table { table, .. } => {
            heap::with_heap(&mut host, |heap| {
                heap.set_metatable_production(owner, Some(*table))
            })
            .map_err(fault)?;
        }
        _ => return Err(guest("setmetatable meta is not a table")),
    }
    table_payload(&mut host, owner, true)
}

fn get_meta(call: &mut OwnedHostCall<'_>) -> Result<Payload, VmError> {
    let owner = table_arg(call, 0)?;
    let mut host = call.vm().host_context();
    boot(&mut host)?;
    match heap::with_heap(&mut host, |heap| heap.metatable(owner)).map_err(fault)? {
        None => Ok(Payload::Nil),
        Some(table) => table_payload(&mut host, table, true),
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
            heap::with_heap(&mut host, |heap| {
                heap.write_guest_table(receiver, &key, table)
            })
            .map_err(fault)?;
        }
        Payload::Closure { closure } => {
            heap::with_heap(&mut host, |heap| {
                heap.write_guest_closure(receiver, &key, closure)
            })
            .map_err(fault)?;
        }
        Payload::Userdata { userdata, .. } => {
            heap::with_heap(&mut host, |heap| {
                heap.write_guest_userdata(receiver, &key, userdata)
            })
            .map_err(fault)?;
        }
        other => {
            let scalar = stored_scalar(&other)?;
            heap::with_heap(&mut host, |heap| {
                heap.write_guest_scalar(receiver, &key, scalar)
            })
            .map_err(fault)?;
        }
    }
    Ok(())
}

fn collect(call: &mut OwnedHostCall<'_>) -> Result<Payload, VmError> {
    let option = match value_carrier::borrow_payload(call, 0).map_err(fault)? {
        Payload::Bytes(bytes) => bytes,
        Payload::Nil => b"collect".to_vec(),
        _ => {
            return Err(guest(
                "attempt to call collectgarbage with a non-string option",
            ));
        }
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
    heap::scheduler_collect(&mut host).map_err(fault)?;
    Ok(number_payload(0.0))
}

fn count_now(vm: &mut Vm) -> Result<Payload, VmError> {
    let mut host = vm.host_context();
    let _ = collection_enabled(&mut host)?;
    let kib = heap::with_heap(&mut host, |heap| Ok(heap.logical_kib())).map_err(fault)?;
    Ok(number_payload(kib))
}

fn ensure_anchor(host: &mut HostContext) -> Result<TableRef, VmError> {
    if let Some(anchor) = host
        .scope_state::<TableLedger>()
        .and_then(|ledger| ledger.anchor)
    {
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

fn retain_host(host: &mut HostContext, table: TableRef, note: bool) -> Result<(), VmError> {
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
            heap.hold_table_production(anchor, table)?;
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
    if let Some(lease) = ledger.leases.iter_mut().find(|lease| {
        lease.kind == LeaseKind::Table
            && lease.slot == table.slot()
            && lease.generation == table.generation()
    }) {
        lease.count = lease.count.saturating_add(1);
    } else {
        ledger.leases.push(Lease {
            kind: LeaseKind::Table,
            slot: table.slot(),
            generation: table.generation(),
            count: 1,
        });
    }
    if note {
        note_alias(host, table);
    }
    Ok(())
}

fn retain_object(
    host: &mut HostContext,
    kind: LeaseKind,
    slot: u32,
    generation: u32,
    write: impl FnOnce(&mut heap::LuaHeap, TableRef) -> Result<(), heap::HeapError>,
) -> Result<(), VmError> {
    let anchor = ensure_anchor(host)?;
    let count = object_count(host, kind, slot, generation);
    if count == 0 {
        let occupied = host
            .scope_state::<TableLedger>()
            .map(|ledger| ledger.leases.len())
            .unwrap_or(0);
        if occupied >= LEASE_BOUND {
            return Err(fault("root lease bound exceeded"));
        }
        heap::with_heap(host, |heap| write(heap, anchor)).map_err(fault)?;
    }
    let ledger = host
        .scope_state_or_insert_with(TableLedger::default)
        .map_err(|error| fault(error.to_string()))?;
    if let Some(lease) = ledger
        .leases
        .iter_mut()
        .find(|lease| lease.kind == kind && lease.slot == slot && lease.generation == generation)
    {
        lease.count = lease.count.saturating_add(1);
    } else {
        ledger.leases.push(Lease {
            kind,
            slot,
            generation,
            count: 1,
        });
    }
    Ok(())
}

fn release_object(
    host: &mut HostContext,
    kind: LeaseKind,
    slot: u32,
    generation: u32,
    clear: impl FnOnce(&mut heap::LuaHeap, TableRef) -> Result<(), heap::HeapError>,
) -> Result<(), VmError> {
    let count = object_count(host, kind, slot, generation);
    if count == 0 {
        return Ok(());
    }
    if count == 1 {
        let anchor = host
            .scope_state::<TableLedger>()
            .and_then(|ledger| ledger.anchor)
            .ok_or_else(|| fault("root anchor is missing"))?;
        heap::with_heap(host, |heap| clear(heap, anchor)).map_err(fault)?;
    }
    if let Some(ledger) = host.scope_state_mut::<TableLedger>() {
        if count == 1 {
            ledger.leases.retain(|lease| {
                lease.kind != kind || lease.slot != slot || lease.generation != generation
            });
        } else if let Some(lease) = ledger.leases.iter_mut().find(|lease| {
            lease.kind == kind && lease.slot == slot && lease.generation == generation
        }) {
            lease.count -= 1;
        }
    }
    Ok(())
}

fn object_count(host: &HostContext, kind: LeaseKind, slot: u32, generation: u32) -> u32 {
    host.scope_state::<TableLedger>()
        .and_then(|ledger| {
            ledger
                .leases
                .iter()
                .find(|lease| {
                    lease.kind == kind && lease.slot == slot && lease.generation == generation
                })
                .map(|lease| lease.count)
        })
        .unwrap_or(0)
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
            heap.release_hold_table_production(anchor, table)?;
            Ok(())
        })
        .map_err(fault)?;
    }
    if let Some(ledger) = host.scope_state_mut::<TableLedger>() {
        if count == 1 {
            ledger.leases.retain(|lease| {
                lease.kind != LeaseKind::Table
                    || lease.slot != table.slot()
                    || lease.generation != table.generation()
            });
        } else if let Some(lease) = ledger.leases.iter_mut().find(|lease| {
            lease.kind == LeaseKind::Table
                && lease.slot == table.slot()
                && lease.generation == table.generation()
        }) {
            lease.count -= 1;
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn lease_total(vm: &mut Vm) -> u32 {
    vm.host_context()
        .scope_state::<TableLedger>()
        .map(|ledger| ledger.leases.iter().map(|lease| lease.count).sum())
        .unwrap_or(0)
}

#[cfg(test)]
pub(crate) fn table_lease_count(vm: &mut Vm, table: TableRef) -> u32 {
    let mut host = vm.host_context();
    lease_count(&mut host, table)
}

#[cfg(test)]
pub(crate) fn anchor_table(vm: &mut Vm) -> Option<TableRef> {
    vm.host_context()
        .scope_state::<TableLedger>()
        .and_then(|ledger| ledger.anchor)
}

#[cfg(test)]
pub(crate) fn leased_tables(vm: &mut Vm) -> Vec<(TableRef, u32)> {
    let mut host = vm.host_context();
    let raw_leases: Vec<(u32, u32, u32)> = host
        .scope_state::<TableLedger>()
        .map(|ledger| {
            ledger
                .leases
                .iter()
                .filter(|lease| lease.kind == LeaseKind::Table)
                .map(|lease| (lease.slot, lease.generation, lease.count))
                .collect()
        })
        .unwrap_or_default();
    let mut out = Vec::with_capacity(raw_leases.len());
    let _ = heap::with_heap(&mut host, |heap| {
        for (slot, generation, count) in raw_leases {
            if let Ok(table) = heap.table_handle_from_parts(slot, generation) {
                out.push((table, count));
            }
        }
        Ok(())
    });
    out
}

fn lease_count(host: &mut HostContext, table: TableRef) -> u32 {
    host.scope_state::<TableLedger>()
        .and_then(|ledger| {
            ledger
                .leases
                .iter()
                .find(|lease| {
                    lease.kind == LeaseKind::Table
                        && lease.slot == table.slot()
                        && lease.generation == table.generation()
                })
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
        Payload::Closure { closure } => Ok(GuestKey::Closure(*closure)),
        Payload::Userdata { userdata, .. } => Ok(GuestKey::Userdata(*userdata)),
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
        Payload::Nil
        | Payload::Table { .. }
        | Payload::Closure { .. }
        | Payload::Userdata { .. } => Err(fault("internal scalar store saw a non-scalar")),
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
/// Room for the still-live table token and value shell, plus the new pair,
/// field shells, and per-iteration transport carriers installed after `new` returns.
const RESOURCE_HEADROOM: usize = 32;
const ALLOCATION_HEADROOM: u32 = 8;

fn under_pressure(host: &mut HostContext) -> Result<bool, VmError> {
    let resources = host.resource_count();
    let stats = heap::stats(host).map_err(fault)?;
    let limits = heap::HeapLimits::production();
    Ok(
        resources.saturating_add(RESOURCE_HEADROOM) >= NATIVE_RESOURCE_LIMIT
            || stats.live_nodes.saturating_add(ALLOCATION_HEADROOM) >= limits.nodes
            || stats.edge_slots.saturating_add(ALLOCATION_HEADROOM) >= limits.edges,
    )
}

fn relieve_pressure(host: &mut HostContext) -> Result<(), VmError> {
    compact_gaps(host)?;
    if under_pressure(host)? {
        heap::scheduler_collect_production(host).map_err(fault)?;
    }
    Ok(())
}

fn collect_for_retry(host: &mut HostContext) -> Result<(), VmError> {
    compact_gaps(host)?;
    heap::scheduler_collect_production(host).map_err(fault)?;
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
pub(crate) fn has_pending_issue(vm: &mut Vm) -> bool {
    vm.host_context()
        .scope_state::<PendingIssue>()
        .is_some_and(|pending| pending.hold.is_some())
}

pub(crate) enum SemanticAccess {
    Value(Payload),
    MetaCall { method: Payload, receiver: Payload },
    Guest(&'static str),
}

pub(crate) fn set_string_lib(vm: &mut Vm, table: TableRef) -> Result<(), VmError> {
    let mut host = vm.host_context();
    boot(&mut host)?;
    let prev = host
        .scope_state::<TableLedger>()
        .and_then(|ledger| ledger.string_table);
    if prev == Some(table) {
        return Ok(());
    }
    retain_host(&mut host, table, false)?;
    if let Some(ledger) = host.scope_state_mut::<TableLedger>() {
        ledger.string_table = Some(table);
    }
    Ok(())
}

pub(crate) fn semantic_set_meta(
    vm: &mut Vm,
    owner: &Payload,
    meta: &Payload,
    has_meta_arg: bool,
) -> Result<SemanticAccess, VmError> {
    let Payload::Table { table: owner, .. } = owner else {
        return Ok(SemanticAccess::Guest(
            "bad argument #1 to 'setmetatable' (table expected)",
        ));
    };
    if !has_meta_arg {
        return Ok(SemanticAccess::Guest(
            "bad argument #2 to 'setmetatable' (nil or table expected)",
        ));
    }
    let mut host = vm.host_context();
    boot(&mut host)?;
    match meta {
        Payload::Nil => {
            heap::with_heap(&mut host, |heap| {
                heap.set_metatable_production(*owner, None)
            })
            .map_err(fault)?;
        }
        Payload::Table { table, .. } => {
            heap::with_heap(&mut host, |heap| {
                heap.set_metatable_production(*owner, Some(*table))
            })
            .map_err(fault)?;
        }
        _ => {
            return Ok(SemanticAccess::Guest(
                "bad argument #2 to 'setmetatable' (nil or table expected)",
            ));
        }
    }
    Ok(SemanticAccess::Value(table_payload(
        &mut host, *owner, false,
    )?))
}

pub(crate) fn semantic_get_meta(vm: &mut Vm, value: &Payload) -> Result<SemanticAccess, VmError> {
    let mut host = vm.host_context();
    boot(&mut host)?;
    let meta = match value {
        Payload::Table { table: owner, .. } => {
            heap::with_heap(&mut host, |heap| heap.metatable(*owner)).map_err(fault)?
        }
        Payload::Userdata { userdata, .. } => {
            heap::with_heap(&mut host, |heap| heap.userdata_metatable(*userdata)).map_err(fault)?
        }
        _ => return Ok(SemanticAccess::Value(Payload::Nil)),
    };
    match meta {
        None => Ok(SemanticAccess::Value(Payload::Nil)),
        Some(table) => Ok(SemanticAccess::Value(table_payload(
            &mut host, table, false,
        )?)),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProdGcOption {
    Stop,
    Restart,
    Collect,
    Count,
    Step,
    SetPause,
    SetStepMul,
    IsRunning,
}

fn parse_prod_gc_option(option: Option<&Payload>) -> Result<ProdGcOption, String> {
    let bytes = match option {
        None | Some(Payload::Nil) => return Ok(ProdGcOption::Collect),
        Some(Payload::Bytes(bytes)) => bytes.as_slice(),
        Some(Payload::Number(bits)) => {
            let text =
                String::from_utf8_lossy(&value_carrier::number_to_bytes(f64::from_bits(*bits)))
                    .into_owned();
            return Err(format!(
                "bad argument #1 to 'collectgarbage' (invalid option '{text}')"
            ));
        }
        Some(other) => {
            return Err(format!(
                "bad argument #1 to 'collectgarbage' (string expected, got {})",
                value_carrier::type_label(other)
            ));
        }
    };
    Ok(match bytes {
        b"stop" => ProdGcOption::Stop,
        b"restart" => ProdGcOption::Restart,
        b"collect" => ProdGcOption::Collect,
        b"count" => ProdGcOption::Count,
        b"step" => ProdGcOption::Step,
        b"setpause" => ProdGcOption::SetPause,
        b"setstepmul" => ProdGcOption::SetStepMul,
        b"isrunning" => ProdGcOption::IsRunning,
        _ => {
            let text = String::from_utf8_lossy(bytes);
            return Err(format!(
                "bad argument #1 to 'collectgarbage' (invalid option '{text}')"
            ));
        }
    })
}

fn parse_prod_gc_data(data: Option<&Payload>) -> Result<i32, String> {
    let value = match data {
        None | Some(Payload::Nil) => return Ok(0),
        Some(value) => value,
    };
    match value {
        Payload::Number(bits) => Ok(super::gc_numeric_string::gc_float_to_i32(f64::from_bits(
            *bits,
        ))),
        Payload::Bytes(bytes) => std::str::from_utf8(bytes)
            .ok()
            .and_then(super::parse_gc_numeric_string)
            .ok_or_else(|| {
                "bad argument #2 to 'collectgarbage' (number expected, got string)".to_string()
            }),
        other => Err(format!(
            "bad argument #2 to 'collectgarbage' (number expected, got {})",
            value_carrier::type_label(other)
        )),
    }
}

pub(crate) fn semantic_collect(
    vm: &mut Vm,
    option: Option<&Payload>,
    data: Option<&Payload>,
) -> Result<Result<Payload, String>, VmError> {
    let opt = match parse_prod_gc_option(option) {
        Ok(opt) => opt,
        Err(msg) => return Ok(Err(msg)),
    };
    let data = match parse_prod_gc_data(data) {
        Ok(data) => data,
        Err(msg) => return Ok(Err(msg)),
    };
    let mut host = vm.host_context();
    let enabled = collection_enabled(&mut host)?;
    let result = match opt {
        ProdGcOption::Stop => {
            heap::with_heap(&mut host, |heap| {
                heap.scheduler_stop();
                Ok(())
            })
            .map_err(fault)?;
            number_payload(0.0)
        }
        ProdGcOption::Restart => {
            heap::with_heap(&mut host, |heap| {
                heap.scheduler_restart(data);
                Ok(())
            })
            .map_err(fault)?;
            number_payload(0.0)
        }
        ProdGcOption::Collect => {
            if enabled {
                heap::scheduler_collect_production(&mut host).map_err(fault)?;
            }
            number_payload(0.0)
        }
        ProdGcOption::Count => {
            let kib = heap::with_heap(&mut host, |heap| Ok(heap.logical_kib())).map_err(fault)?;
            number_payload(kib)
        }
        ProdGcOption::Step => {
            if !enabled {
                Payload::Bool(false)
            } else {
                let done = heap::scheduler_step_production(&mut host, data).map_err(fault)?;
                Payload::Bool(done)
            }
        }
        ProdGcOption::SetPause => {
            let prev = heap::with_heap(&mut host, |heap| Ok(heap.scheduler_set_pause(data as u32)))
                .map_err(fault)?;
            number_payload(f64::from(prev as i32))
        }
        ProdGcOption::SetStepMul => {
            let prev =
                heap::with_heap(
                    &mut host,
                    |heap| Ok(heap.scheduler_set_stepmul(data as u32)),
                )
                .map_err(fault)?;
            number_payload(f64::from(prev as i32))
        }
        ProdGcOption::IsRunning => {
            let running = heap::with_heap(&mut host, |heap| Ok(!heap.scheduler_state().stopped()))
                .map_err(fault)?;
            Payload::Bool(running)
        }
    };
    Ok(Ok(result))
}

pub(crate) fn semantic_get(
    vm: &mut Vm,
    receiver: &Payload,
    key: &Payload,
) -> Result<SemanticAccess, VmError> {
    if matches!(receiver, Payload::Bytes(_)) {
        let string_table = vm
            .host_context()
            .scope_state::<TableLedger>()
            .and_then(|ledger| ledger.string_table);
        if let Some(table) = string_table {
            return read_table(vm, table, key);
        }
        return Ok(SemanticAccess::Guest("attempt to index a non-table value"));
    }
    let Payload::Table { table, .. } = receiver else {
        return Ok(SemanticAccess::Guest("attempt to index a non-table value"));
    };
    let mut cur = *table;
    for _ in 0..100 {
        let present = {
            let mut host = vm.host_context();
            boot(&mut host)?;
            heap::with_heap(&mut host, |heap| heap.require_live(cur)).map_err(fault)?;
            if invalid_read_key(key) {
                StoredField::Absent
            } else {
                let gkey = guest_key(key)?;
                heap::with_heap(&mut host, |heap| heap.read_guest(cur, &gkey)).map_err(fault)?
            }
        };
        if !matches!(present, StoredField::Absent) {
            return read_table(vm, cur, key);
        }
        let cur_payload = {
            let mut host = vm.host_context();
            stored_to_payload_unretained(&mut host, StoredField::Table(cur))?
        };
        match metatable_field_unretained(vm, &cur_payload, b"__index")? {
            None | Some(Payload::Nil) => return Ok(SemanticAccess::Value(Payload::Nil)),
            Some(Payload::Table { table: next, .. }) => {
                cur = next;
            }
            Some(method) => {
                return Ok(SemanticAccess::MetaCall {
                    method,
                    receiver: cur_payload,
                });
            }
        }
    }
    Ok(SemanticAccess::Guest("loop in gettable"))
}

pub(crate) fn semantic_set(
    vm: &mut Vm,
    receiver: &Payload,
    key: &Payload,
    value: &Payload,
) -> Result<SemanticAccess, VmError> {
    let Payload::Table { table, .. } = receiver else {
        return Ok(SemanticAccess::Guest("attempt to index a non-table value"));
    };
    if matches!(key, Payload::Nil) {
        return Ok(SemanticAccess::Guest("table index is nil"));
    }
    if matches!(key, Payload::Number(bits) if f64::from_bits(*bits).is_nan()) {
        return Ok(SemanticAccess::Guest("table index is NaN"));
    }
    let mut cur = *table;
    for _ in 0..100 {
        let present = {
            let mut host = vm.host_context();
            boot(&mut host)?;
            heap::with_heap(&mut host, |heap| heap.require_live(cur)).map_err(fault)?;
            let gkey = guest_key(key)?;
            heap::with_heap(&mut host, |heap| heap.read_guest(cur, &gkey)).map_err(fault)?
        };
        if !matches!(present, StoredField::Absent) {
            write_table(vm, cur, key, value)?;
            return Ok(SemanticAccess::Value(Payload::Nil));
        }
        let cur_payload = {
            let mut host = vm.host_context();
            stored_to_payload_unretained(&mut host, StoredField::Table(cur))?
        };
        match metatable_field_unretained(vm, &cur_payload, b"__newindex")? {
            None | Some(Payload::Nil) => {
                write_table(vm, cur, key, value)?;
                return Ok(SemanticAccess::Value(Payload::Nil));
            }
            Some(Payload::Table { table: next, .. }) => {
                cur = next;
            }
            Some(method) => {
                return Ok(SemanticAccess::MetaCall {
                    method,
                    receiver: cur_payload,
                });
            }
        }
    }
    Ok(SemanticAccess::Guest("loop in settable"))
}

pub(crate) fn spill_list(
    vm: &mut Vm,
    receiver: &Payload,
    values: &[Payload],
    start: i64,
) -> Result<SemanticAccess, VmError> {
    let Payload::Table { table, .. } = receiver else {
        return Ok(SemanticAccess::Guest("attempt to index a non-table value"));
    };
    let mut index = start;
    for value in values {
        if index > 1_000_000 {
            return Err(fault(
                "table constructor expansion exceeded the bounded list",
            ));
        }
        if !matches!(value, Payload::Nil) {
            let key = Payload::Number((index as f64).to_bits());
            write_table(vm, *table, &key, value)?;
        }
        index += 1;
    }
    Ok(SemanticAccess::Value(Payload::Number(
        (index as f64).to_bits(),
    )))
}

fn read_table(
    vm: &mut Vm,
    table: TableRef,
    key_payload: &Payload,
) -> Result<SemanticAccess, VmError> {
    let mut host = vm.host_context();
    boot(&mut host)?;
    heap::with_heap(&mut host, |heap| heap.require_live(table)).map_err(fault)?;
    if invalid_read_key(key_payload) {
        return Ok(SemanticAccess::Value(Payload::Nil));
    }
    let key = guest_key(key_payload)?;
    let stored = heap::with_heap(&mut host, |heap| heap.read_guest(table, &key)).map_err(fault)?;
    let payload = match stored {
        StoredField::Absent => Payload::Nil,
        StoredField::Scalar(value) => scalar_payload(value)?,
        StoredField::Table(found) => table_payload(&mut host, found, false)?,
        StoredField::Closure(closure) => {
            retain_object(
                &mut host,
                LeaseKind::Closure,
                closure.slot(),
                closure.generation(),
                |heap, anchor| heap.hold_closure(anchor, closure),
            )?;
            Payload::Closure { closure }
        }
        StoredField::Userdata(userdata) => {
            let raw = heap::with_heap(&mut host, |heap| heap.bound_userdata_token(userdata))
                .map_err(fault)?;
            let token = i64::try_from(raw)
                .map_err(|_| fault("userdata token does not fit a product value"))?;
            retain_object(
                &mut host,
                LeaseKind::Userdata,
                userdata.slot(),
                userdata.generation(),
                |heap, anchor| heap.hold_userdata(anchor, userdata),
            )?;
            Payload::Userdata { userdata, token }
        }
    };
    Ok(SemanticAccess::Value(payload))
}

fn write_table(
    vm: &mut Vm,
    table: TableRef,
    key_payload: &Payload,
    value_payload: &Payload,
) -> Result<(), VmError> {
    let mut host = vm.host_context();
    boot(&mut host)?;
    heap::with_heap(&mut host, |heap| heap.require_live(table)).map_err(fault)?;
    let key = guest_key(key_payload)?;
    match value_payload {
        Payload::Nil => {
            heap::with_heap(&mut host, |heap| heap.clear_guest(table, &key)).map_err(fault)?;
        }
        Payload::Table { table: stored, .. } => {
            heap::with_heap(&mut host, |heap| {
                heap.write_guest_table(table, &key, *stored)
            })
            .map_err(fault)?;
        }
        Payload::Closure { closure } => {
            heap::with_heap(&mut host, |heap| {
                heap.write_guest_closure(table, &key, *closure)
            })
            .map_err(fault)?;
        }
        Payload::Userdata { userdata, .. } => {
            heap::with_heap(&mut host, |heap| {
                heap.write_guest_userdata(table, &key, *userdata)
            })
            .map_err(fault)?;
        }
        other => {
            let scalar = stored_scalar(other)?;
            heap::with_heap(&mut host, |heap| {
                heap.write_guest_scalar(table, &key, scalar)
            })
            .map_err(fault)?;
        }
    }
    Ok(())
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
#[derive(Default)]
struct PackWriteInject {
    fail_at_index: Option<usize>,
}

#[cfg(test)]
fn take_pack_write_inject(host: &mut HostContext, idx: usize) -> bool {
    let Some(inject) = host.scope_state_mut::<PackWriteInject>() else {
        return false;
    };
    if inject.fail_at_index == Some(idx) {
        inject.fail_at_index = None;
        true
    } else {
        false
    }
}

#[cfg(test)]
pub(crate) fn arm_pack_write_inject(vm: &mut Vm, idx: usize) {
    let mut host = vm.host_context();
    let _ = host.scope_state_or_insert_with(PackWriteInject::default);
    if let Some(inject) = host.scope_state_mut::<PackWriteInject>() {
        inject.fail_at_index = Some(idx);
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

    fn host_program(
        ops: &[(&str, vm::ValueType)],
        emit: impl FnOnce(&mut vm::BytecodeBuilder),
    ) -> vm::Program {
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
        let mut registry = super::super::empty_registry_for_test();
        super::super::register(&mut registry).expect("register production hosts");
        registry
            .bind_vm_cached(&mut vm)
            .expect("bind production hosts");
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
                    .find(|lease| {
                        lease.kind == LeaseKind::Table
                            && lease.slot == table.slot()
                            && lease.generation == table.generation()
                    })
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
        assert_eq!(
            graph(&mut vm),
            before,
            "new failure must undo the published table"
        );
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
            panic!(
                "clone fixture did not save a shell, locals={:?}",
                clone_vm.locals()
            );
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
        assert_eq!(
            graph(&mut clone_vm),
            before,
            "clone failure must not keep a new node"
        );
        assert_eq!(
            hold_count(&mut clone_vm, table),
            holds,
            "clone must undo the new alias hold"
        );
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
        assert_eq!(
            graph(&mut get_vm),
            before,
            "get failure must not keep a new node"
        );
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
        assert!(
            shell_table(&mut vm, shell_raw).is_none(),
            "owned shell must be gone"
        );
        assert!(
            token_open(&mut vm, token),
            "canonical token waits for collect or scope close"
        );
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
        assert!(
            collected.live_open,
            "independent live table token must stay open"
        );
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

    #[test]
    fn pack_table_atomic_rolls_back_mid_write_failure_fresh_anchor() {
        let mut vm = fresh();
        assert!(anchor_table(&mut vm).is_none());
        let before = occupancy(&mut vm);
        let before_leases = lease_total(&mut vm);
        arm_pack_write_inject(&mut vm, 1);
        let args = [
            Payload::Bytes(b"first".to_vec()),
            Payload::Number(7.0_f64.to_bits()),
        ];
        let error = pack_table_atomic(&mut vm, &args)
            .expect_err("injected mid-write failure must fail pack");
        assert!(
            error
                .to_string()
                .contains("injected pack field write failure"),
            "primary error must not be hidden: {error}"
        );
        assert_eq!(occupancy(&mut vm), before);
        assert_eq!(lease_total(&mut vm), before_leases);
        assert!(anchor_table(&mut vm).is_none());
    }

    #[test]
    fn pack_table_atomic_rolls_back_mid_write_failure_preserving_existing_input() {
        let mut vm = fresh();
        let existing_payload = publish_retained(&mut vm.host_context()).expect("existing");
        commit_pending(&mut vm);
        let Payload::Table {
            table: existing,
            token: existing_token,
        } = existing_payload
        else {
            panic!("existing was not a table");
        };
        heap::with_heap(&mut vm.host_context(), |h| {
            h.write_guest_scalar(
                existing,
                &GuestKey::Bytes(b"keep".to_vec()),
                Value::Float(42.0),
            )
        })
        .expect("keep");
        let before = occupancy(&mut vm);
        let before_leases = lease_total(&mut vm);
        let before_existing_holds = hold_count(&mut vm, existing);
        arm_pack_write_inject(&mut vm, 1);
        let args = [existing_payload, Payload::Number(7.0_f64.to_bits())];
        let error = pack_table_atomic(&mut vm, &args)
            .expect_err("injected mid-write failure must fail pack");
        assert!(
            error
                .to_string()
                .contains("injected pack field write failure"),
            "primary error must not be hidden: {error}"
        );
        assert_eq!(occupancy(&mut vm), before);
        assert_eq!(lease_total(&mut vm), before_leases);
        assert_eq!(hold_count(&mut vm, existing), before_existing_holds);
        assert!(token_open(&mut vm, existing_token));
        let kept = heap::with_heap(&mut vm.host_context(), |h| {
            h.read_guest(existing, &GuestKey::Bytes(b"keep".to_vec()))
        })
        .expect("read keep");
        assert_eq!(kept, StoredField::Scalar(Value::Float(42.0)));
    }
}
