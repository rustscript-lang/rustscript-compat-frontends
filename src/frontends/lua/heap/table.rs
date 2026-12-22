//! Non-moving mark/sweep storage for tables, closures, shared cells, and bare
//! userdata.
//!
//! Closure, cell, and userdata nodes use the same slots, edges, roots, and
//! sweep as tables. A private field id is not a Lua number. Internal links
//! are strong. Only a table entry follows that table's weak mode. An object
//! key stores the slot, generation, and kind. A closure or userdata key is
//! that record with its own kind. It is not a private field id and not a
//! second edge table.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(test)]
use super::new_test_heap;
#[cfg(test)]
use vm::{CallOutcome, CallReturn, CallableTarget, Vm, VmError, VmResult};
use vm::{CallableKind, CallableValue, HostContextError, Value};

use super::handle::{ClosureRef, HandleKind, TableRef, UpvalueRef, UserdataRef};
use super::{
    PendingFinalizerAction, PendingFinalizerNotCallable, TakenPendingFinalizer,
    pending_finalizer_scalar_reject,
};

#[path = "table/mark.rs"]
mod mark;
pub(super) use mark::RootSubmission;
#[path = "table/pending_close.rs"]
mod pending_close;
#[path = "table/sweep.rs"]
mod sweep;
use mark::MarkSession;
#[cfg(test)]
use mark::{ParkedMark, PausedOp, PendingScan};
use pending_close::{PendingCloseSession, PendingCloseView};
use sweep::SweepSession;
pub(crate) use sweep::TailOrigin;
pub use sweep::{ObserveFault, PublishedRead};

static NEXT_DOMAIN: AtomicU64 = AtomicU64::new(1);

/// Closure-to-cell field. It is keyed only on a closure node. Field id 0 on a
/// table remains `__mode`. This id is not a Lua number.
const UPVALUE_EDGE: u32 = 0;
/// Cell current-value field. It is keyed only on an upvalue node. A missing
/// edge is nil. This id is not a Lua number.
const CURRENT_EDGE: u32 = 0;
/// Table-to-cell field. Not `__mode`, and not the per-closure field that
/// points at that closure's own node. This id is not a Lua number.
const CELL_EDGE: u32 = 2;
/// First private field of an environment table. Each captured binding is a
/// later field, so several cells stay distinct edges the collector already
/// walks. Field 0 is `__mode` and field 2 is the single-cell helper.
const ENV_CELL_BASE: u32 = 8;
/// Closure-to-environment field. Not the single test upvalue edge.
const CLOSURE_ENV_EDGE: u32 = 1;

/// Hard caps. Edges and root slots are counted separately so fields cannot
/// grow past the edge cap by avoiding the node cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeapLimits {
    /// Slot-vector length, including free and retired slots.
    pub nodes: u32,
    /// Simultaneous explicit root slots.
    pub roots: u32,
    /// Live table-entry records, including one scalar field value.
    pub edges: u32,
    /// Highest generation a slot may hold. The next release retires it.
    pub max_generation: u32,
}

impl HeapLimits {
    /// Defaults for an unwired production heap. Tests pass tighter limits.
    pub const fn production() -> Self {
        Self {
            nodes: 4096,
            roots: 256,
            edges: 8192,
            max_generation: u32::MAX,
        }
    }
}

/// Why a heap operation was refused. Refusal does not mutate live occupancy
/// except `rollback`, which releases a node the caller already reserved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeapError {
    /// Node slot storage is at its cap.
    NodeCapacity,
    /// Root slot storage is at its cap.
    RootCapacity,
    /// Edge storage is at its cap.
    EdgeCapacity,
    /// The slot cannot be reused without wrapping generation through zero.
    GenerationExhausted,
    /// The handle's slot or generation is not a live node in this heap.
    StaleHandle,
    /// The handle was allocated by a different heap domain.
    WrongDomain,
    /// The handle kind is not a table.
    WrongKind,
    /// The bound token has the right type and key, but its payload names a
    /// different object of that type.
    TokenMismatch,
    /// `write_root` ran with no open frame.
    NoRootFrame,
    /// The frame id is not the current top frame, or its index is out of range.
    StaleFrame,
    /// The resource handle does not fit in a positive VM integer.
    CarrierOutOfRange,
    /// A NaN is not a table key. LuaJIT reports this on write; a read is nil.
    NanIndex,
    /// `next` was given a key that is not stored. This is not the end.
    NextCursorMissing,
    /// A cursor or stored entry has no guest key. This is not the end.
    NextUnsupported,
    /// This scope already has a heap.
    AlreadyInstalled,
    /// Execution-scope or resource-table failure. `publish` rolls the reserved
    /// node back before returning this error.
    Scope(String),
    /// A parked mark does not allow this edit. The heap is unchanged.
    MarkDenied,
    /// A mark is already active, so a second start or private collect cannot run.
    MarkActive,
    /// The saved sweep tail does not admit this operation. Ordinary table
    /// allocation can proceed over an ordinary tail, but not a finalizer tail.
    SweepPending,
    /// No heap is installed, or no published sweep tail can accept this resume.
    SweepDenied,
    /// This heap cannot account for another Release return publication.
    ReleaseReturnCountOverflow,
    /// The closure-slot callable carrier does not admit an environment with
    /// captures. Core's empty Lua environment container is not a capture.
    CallableHasEnvironment,
    /// This live closure generation already holds one carrier. Rebinding,
    /// including with a different Arc, is refused and the stored Arc stays.
    CarrierAlreadyBound,
    /// This live closure generation holds no callable carrier.
    CarrierNotBound,
    /// A committed allocation safepoint's automatic collection pulse failed
    /// after the table slot, token and carrier were published. The allocation
    /// itself, and any weak edges that pulse already published, are not rolled
    /// back. This is not an allocation refusal.
    SafepointPulseFailed(String),
}

impl HeapError {
    pub(super) fn from_scope(error: HostContextError) -> Self {
        Self::Scope(error.to_string())
    }
}

#[cfg(test)]
fn guest_import_fault(error: HeapError) -> VmError {
    VmError::HostError(format!("lua heap: {error:?}"))
}

/// The raw Lua name of the one-layer call field on a metatable.
///
/// It is stored as ordinary UTF-8, not a numeric field id. The one-argument
/// admission callback and the two-argument raw-field handoff share this name.
#[cfg(test)]
const RAW_CALL_FIELD: &str = "__call";

/// Checks the exact compiled shape a controlled guest callable must have and
/// returns its real capture count from this VM's program.
///
/// Both private guest imports use this. The count is read from the prototype
/// the invoking VM compiled, never from a caller-supplied number. A prototype
/// that is not one compiled Lua closure script function is a host error, so a
/// non-closure value cannot reach either heap admission.
#[cfg(test)]
fn script_callable_capture_slots(vm: &Vm, callable: &Arc<CallableValue>) -> VmResult<usize> {
    let prototype = vm
        .program()
        .callable_prototypes
        .get(callable.prototype_id as usize)
        .ok_or_else(|| {
            VmError::HostError(format!(
                "the guest callable names prototype {} outside this VM program",
                callable.prototype_id
            ))
        })?;
    if prototype.kind != CallableKind::Closure
        || !matches!(prototype.target, CallableTarget::ScriptFunction(_))
    {
        return Err(VmError::HostError(
            "the guest callable prototype is not a compiled Lua script function".to_string(),
        ));
    }
    Ok(prototype.capture_slots.len())
}

/// The only function that admits a guest callable.
///
/// It is private and reachable only through the import registered by
/// [`LuaHeap::register_guest_callable_import`]. The VM dispatch supplies the
/// guest argument, so the callable is one value this VM's own execution
/// produced or received; there is no separate `(Arc, VM)` or `(Value, VM)`
/// entry to call.
///
/// The capture count comes from this VM's compiled prototype for
/// `callable.prototype_id`, not from a caller-supplied number. The container
/// bit is not used: Core attaches an empty `CallableEnvironment` to every Lua
/// closure, including a chunk-level function with no captures. A prototype
/// with a real capture returns `false` and leaves the heap unchanged. A
/// zero-capture callable is allocated a fresh closure generation and stored
/// there; `true` reports that admission.
#[cfg(test)]
pub(super) fn admit_guest_callable(vm: &mut Vm, args: &[Value]) -> VmResult<CallOutcome> {
    let [value] = args else {
        return Err(VmError::HostError(
            "the guest callable import expects exactly one argument".to_string(),
        ));
    };
    let Value::Callable(callable) = value else {
        return Err(VmError::HostError(
            "the guest callable import expects a callable value".to_string(),
        ));
    };
    if callable.kind != CallableKind::Closure {
        return Err(VmError::HostError(
            "the guest callable import only admits a Lua closure".to_string(),
        ));
    }
    let capture_slots = script_callable_capture_slots(vm, callable)?;
    let callable = Arc::clone(callable);
    if capture_slots != 0 {
        return Ok(CallOutcome::Return(CallReturn::one(Value::Bool(false))));
    }
    let mut host = vm.host_context();
    let closure =
        super::with_heap(&mut host, LuaHeap::alloc_closure).map_err(guest_import_fault)?;
    super::with_heap(&mut host, |heap| {
        heap.store_guest_callable(closure, callable, capture_slots)
    })
    .map_err(guest_import_fault)?;
    Ok(CallOutcome::Return(CallReturn::one(Value::Bool(true))))
}

/// The only function that hands one guest callable into an existing raw
/// `__call` record.
///
/// It is private and reachable only through the import registered by
/// [`LuaHeap::register_guest_callable_field_import`]. The two arguments are the
/// receiver's issued table carrier and the exact guest callable. The owner is
/// checked by [`LuaHeap::guest_class`], so a same-shaped ordinary array is not
/// the table. The callable is checked against this VM's compiled prototype and
/// must have zero captures.
///
/// The result is `true` only when the existing record was replaced by a fresh
/// closure generation that owns the exact callable Arc and the record names
/// that generation. A missing record, an unsupported raw value, a captured
/// callable, a non-issued owner, a saved mark, a published Release tail, or a
/// full node vector returns `false`; a false result does not change the record,
/// the node vector, or any generation. A host scope failure is a host error.
///
/// This is a direct Lua producer, not an arbitrary host injection check. The
/// guest argument is the issuance evidence; Core's `Vm::owns_callable` is not
/// visible here, so this entry does not claim that a callable returned by some
/// host belongs to this VM.
#[cfg(test)]
pub(super) fn admit_guest_callable_to_raw_call(
    vm: &mut Vm,
    args: &[Value],
) -> VmResult<CallOutcome> {
    let [owner, target] = args else {
        return Err(VmError::HostError(
            "the raw call field import expects exactly two arguments".to_string(),
        ));
    };
    let Value::Callable(target) = target else {
        return Ok(CallOutcome::Return(CallReturn::one(Value::Bool(false))));
    };
    if target.kind != CallableKind::Closure {
        return Ok(CallOutcome::Return(CallReturn::one(Value::Bool(false))));
    }
    let capture_slots = match script_callable_capture_slots(vm, target) {
        Ok(capture_slots) => capture_slots,
        Err(_) => return Ok(CallOutcome::Return(CallReturn::one(Value::Bool(false)))),
    };
    if capture_slots != 0 {
        return Ok(CallOutcome::Return(CallReturn::one(Value::Bool(false))));
    }
    let callable = Arc::clone(target);
    let mut host = vm.host_context();
    match super::with_heap(&mut host, |heap| {
        heap.handoff_guest_callable_to_raw_call(owner, callable, capture_slots)
    }) {
        Ok(_) => Ok(CallOutcome::Return(CallReturn::one(Value::Bool(true)))),
        Err(HeapError::Scope(message)) => Err(guest_import_fault(HeapError::Scope(message))),
        Err(_) => Ok(CallOutcome::Return(CallReturn::one(Value::Bool(false)))),
    }
}

impl fmt::Display for HeapError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NodeCapacity => write!(formatter, "lua heap node capacity"),
            Self::RootCapacity => write!(formatter, "lua heap root capacity"),
            Self::EdgeCapacity => write!(formatter, "lua heap edge capacity"),
            Self::GenerationExhausted => write!(formatter, "lua heap generation exhausted"),
            Self::StaleHandle => write!(formatter, "stale lua table handle"),
            Self::WrongDomain => write!(formatter, "lua table handle is from another heap"),
            Self::WrongKind => write!(formatter, "lua handle is not a table"),
            Self::TokenMismatch => write!(formatter, "typed token names another object"),
            Self::NoRootFrame => write!(formatter, "no lua root frame"),
            Self::StaleFrame => write!(formatter, "stale lua root frame"),
            Self::CarrierOutOfRange => write!(formatter, "lua resource carrier out of range"),
            Self::NanIndex => write!(formatter, "table index is NaN"),
            Self::NextCursorMissing => write!(formatter, "invalid key to next"),
            Self::NextUnsupported => write!(formatter, "next key is not a guest key"),
            Self::AlreadyInstalled => write!(formatter, "lua heap already installed"),
            Self::Scope(message) => write!(formatter, "lua heap scope error: {message}"),
            Self::MarkDenied => write!(formatter, "lua mark denied this edit"),
            Self::MarkActive => write!(formatter, "lua mark is already active"),
            Self::SweepPending => write!(formatter, "lua sweep is still pending"),
            Self::SweepDenied => write!(formatter, "lua sweep denied this resume"),
            Self::CallableHasEnvironment => {
                write!(formatter, "lua closure carrier callable has an environment")
            }
            Self::CarrierAlreadyBound => {
                write!(formatter, "lua closure carrier already bound")
            }
            Self::CarrierNotBound => write!(formatter, "lua closure carrier is not bound"),
            Self::ReleaseReturnCountOverflow => {
                write!(formatter, "lua Release return count overflow")
            }
            Self::SafepointPulseFailed(message) => {
                write!(
                    formatter,
                    "lua allocation safepoint pulse failed after commit: {message}"
                )
            }
        }
    }
}

/// Small upper bounds for the work one allocation-safepoint pulse may
/// attempt. The mark budget meters Root, Gray and ModeLate units only. Slot
/// visits in the token-close enumeration and the Owners walk, and the edge
/// records that walk reads, are not covered by that budget, so the pulse
/// refuses graphs above these counts before it starts rather than claiming
/// the mark budget bounds the whole call.
pub const SAFEPOINT_GRAPH_SLOT_BOUND: u32 = 32;
pub const SAFEPOINT_GRAPH_EDGE_BOUND: u32 = 32;

/// GC64 `LJ_MAX_MEM` sentinel: a stopped scheduler stores this threshold.
pub const LJ_MAX_MEM: u64 = 1 << 47;

/// Upstream `GCSTEPSIZE`: the debt floor used by the post-loop threshold rule.
pub const GCSTEPSIZE: u64 = 1024;

/// Production scheduler record, one per VM scope.
///
/// `threshold == LJ_MAX_MEM` is the stopped state that `isrunning` observes;
/// guest `stop` writes it and guest `restart` replaces it. `pause`, `stepmul`,
/// `threshold`, `debt` and `estimate` follow the pinned GC64 arithmetic. The
/// cached `logical_total` is the heap's fractional KiB meter, sampled at each
/// scheduler decision so pause-scaling uses a stable reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SchedulerState {
    pub pause: u32,
    pub stepmul: u32,
    pub threshold: u64,
    pub debt: u64,
    pub estimate: u64,
    pub logical_total: u64,
}

impl SchedulerState {
    /// Documented upstream defaults. The initial threshold is `4*total`; a
    /// freshly created scope has an empty heap, so that total is zero.
    pub const fn fresh() -> Self {
        Self {
            pause: 200,
            stepmul: 200,
            // `4*total` at scope creation; the heap is empty, so total is 0.
            threshold: 0,
            debt: 0,
            estimate: 0,
            logical_total: 0,
        }
    }

    /// True when the guest (or a finalizer callback) stopped this scheduler.
    pub fn stopped(&self) -> bool {
        self.threshold == LJ_MAX_MEM
    }

    /// `lim = 10*stepmul`, a `u32` product; a product that wraps to zero takes
    /// the unlimited branch.
    pub fn lim(&self) -> u64 {
        let lim = self.stepmul.wrapping_mul(10);
        if lim == 0 { LJ_MAX_MEM } else { u64::from(lim) }
    }
}

/// Auditable work bound for one allocation-safepoint pulse.
///
/// Every field is an O(1) counter read, not a graph walk. The physical slot
/// vector includes free and retired records, so it upper-bounds every live
/// count without scanning. The edge bound is `occupied_edges`, which includes
/// weak-cleared cursor gaps because the Owners walk still reads those records.
///
/// - `slot_records`: physical slot records after this call's allocation. A
///   non-empty free list reuses a record; an empty one projects a growth slot.
/// - `edge_records`: occupied edge records, including cursor gaps.
/// - `slot_passes`: fixed passes that visit every slot record: the mark
///   snapshot, the pending-close enumeration, the sweep snapshot and the
///   Owners head walk.
/// - `token_closes`: at most one typed token close per live unmarked slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SafepointWorkBound {
    pub slot_records: u32,
    pub edge_records: u32,
    pub slot_passes: u32,
    pub token_closes: u32,
}

/// Occupancy and high-water storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeapStats {
    /// Nodes reachable as live slots.
    pub live_nodes: u32,
    /// Root slots currently holding a handle.
    pub live_roots: u32,
    /// Table-entry records that still hold a value. A weak-cleared cursor is
    /// stored, but it is not a live entry.
    pub live_edges: u32,
    /// Slot vector length. Free and retired slots still occupy it.
    pub node_slots: u32,
    /// Root vector length.
    pub root_slots: u32,
    /// Edge vector length, including weak-cleared cursors that no longer hold a
    /// value. Quota uses this storage, not `live_edges`.
    pub edge_slots: u32,
    /// Completed collections.
    pub collections: u32,
    /// Nodes marked by the latest collection.
    pub last_marked: u32,
    /// High-water slot storage.
    pub peak_nodes: u32,
    /// High-water root storage.
    pub peak_roots: u32,
    /// High-water edge storage.
    pub peak_edges: u32,
}

/// Phase of a saved published tail. Callers use this instead of `Debug` text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SavedTailPhase {
    /// Dead slots are still being released.
    Release,
    /// Occupied root slots are being counted.
    Roots,
    /// The tail recorded its report and is finished.
    Done,
}

/// Cursor and accounted roots of one saved tail. Reading this does not scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedTailState {
    pub phase: SavedTailPhase,
    pub cursor: usize,
    pub live_roots: u32,
    pub dead_len: usize,
}

/// Result of one collection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CollectReport {
    /// Live nodes after the sweep.
    pub live_nodes: u32,
    /// Nodes marked from explicit roots, including nodes reached by edges.
    pub marked_nodes: u32,
    /// Root slots still holding a live handle.
    pub live_roots: u32,
}

pub(crate) struct PreparedNumberCaptureWrite {
    index: u32,
    cell: UpvalueRef,
}

pub(crate) struct SharedReplacement {
    index: u32,
    cell: UpvalueRef,
    new: TableRef,
}

/// Accounting for one top frame removed during a saved published tail.
///
/// Each field is this retirement only. None of them is a scan unit, and none
/// of them replaces the cycle report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FrameRetirement {
    /// The tail was still releasing dead slots, so the dead cursor stayed put.
    pub(super) release_phase: bool,
    /// Scanned slots of this frame. Zero in Release, and zero when the root
    /// cursor has not entered the frame.
    pub(super) prefix_slots: u32,
    /// `Some` tags in that prefix. A repeated handle counts once per slot.
    pub(super) dropped_live: u32,
}

/// Identity of one explicit root frame. Frames are a stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RootFrameId {
    index: u32,
    generation: u32,
    /// Heap that issued this value. Zero is the IR reconstruction from
    /// [`Self::parts`] and is resolved only against the heap that uses it.
    /// A non-zero domain is not a guest integer and is not part of `parts`.
    domain: u64,
}

impl RootFrameId {
    /// Parts a private IR argument can carry without the witness owning the frame.
    pub fn parts(self) -> (u32, u32) {
        (self.index, self.generation)
    }

    /// Rebuilds a frame id from those IR parts. A stale pair fails at use.
    ///
    /// The pair names a frame on the heap that receives it. It is not a
    /// capability copied from another heap: an issued id carries that heap's
    /// domain and is refused elsewhere even when the index and generation match.
    pub fn from_parts(index: u32, generation: u32) -> Self {
        Self {
            index,
            generation,
            domain: 0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum SlotState {
    Free,
    Live { marked: bool },
    Retired,
}

/// One issued value bound to a slot for its current generation.
///
/// A table slot holds the VM array issued by [`LuaHeap::issue_carrier`]; a
/// closure slot holds the exact no-capture Core `Value::Callable` Arc that the
/// controlled `.lua` guest registration import admitted. The import derives
/// the capture count from the same VM's compiled prototype, so no caller can
/// pass a bare count. Neither variant is a mark edge, a root, or a Core
/// resource. [`LuaHeap::release_slot`] clears the field for the retired
/// generation, and a reused slot starts empty.
///
/// Reusing the existing carrier field keeps the one-carrier-per-generation
/// invariant and prevents a table and a callable from coexisting. The enum is
/// one tag plus the same one-word pointer, so the per-slot record grows by one
/// word, the same as an extra `Option<Arc<...>>` field would, without a second
/// field to reset on release and reuse.
enum SlotCarrier {
    Table(Arc<Vec<Value>>),
    Callable(Arc<CallableValue>),
}

struct Slot {
    generation: u32,
    kind: HandleKind,
    state: SlotState,
    /// Raw resource handle for this node. Ownership metadata only: the mark
    /// phase does not read it, so the token is not a GC root.
    token: Option<u64>,
    /// One carrier for this live generation. A table slot owns the VM array
    /// so a field can read it back while the node is live. A closure slot owns
    /// the exact Core script callable the private test entry registered. The
    /// field is identity only, not an object edge, and does not participate in
    /// marking. Release clears it before reuse.
    carrier: Option<SlotCarrier>,
    /// Optional metatable. Not a field key and not an edge record.
    metatable: Option<(u32, u32)>,
    /// This live userdata was selected by the private pending-finalizer scan.
    /// The Core token stays bound and the slot stays live until an explicit
    /// retirement control removes the record. A later ordinary mark retains
    /// the object and its metatable graph instead of releasing them. Weak
    /// values that name this userdata are still cleared because the object is
    /// unreachable from guest roots; weak keys keep the entry because the
    /// selected object is retained for the eventual finalizer consumer.
    pending_finalizer: bool,
    /// Successor of this slot's pending-finalizer record, with the exact
    /// successor generation. `None` at the queue tail and for a slot that is
    /// not queued. The queue reader follows this link and does not read the
    /// successor record.
    pending_next: Option<(u32, u32)>,
    /// Raw Core handle captured when this slot's pending record was enqueued.
    /// The queue never rebuilds this value from the current token, so a later
    /// rebind leaves the stored record unchanged. `None` when not queued.
    pending_raw: Option<u64>,
    /// Slot generation captured when this slot's pending record was enqueued.
    /// Zero when not queued.
    pending_generation: u32,
    /// This generation was finalized without a queue record: either the
    /// explicit test retirement control consumed its pending record, or the
    /// selecting white-userdata pass found no raw `__gc` on its metatable.
    /// Selection must not pick the object again, and a later raw `__gc` on
    /// the same generation does not queue it. The flag never marks the object
    /// and never keeps it alive; it only makes a live marked generation
    /// value-dead for weak-value publication and for a hash value of a
    /// `k`-only weak table. Release and slot reuse clear the flag.
    finalizer_settled: bool,
    /// Previous node in this heap's live-userdata chain, with its exact
    /// generation. `None` at the head and for a slot that is not linked.
    live_userdata_prev: Option<(u32, u32)>,
    /// Next node in this heap's live-userdata chain, with its exact
    /// generation. `None` at the tail and for a slot that is not linked.
    live_userdata_next: Option<(u32, u32)>,
    /// This slot is linked in the live-userdata chain at its current
    /// generation. A new userdata links at the head; a release unlinks in
    /// constant work before the generation advances. Every other kind is
    /// false.
    live_userdata_linked: bool,
    /// Next slot in the current selecting pass's settlement journal, if this
    /// slot is a journal node. The links live on the slots, so one settlement
    /// is a constant number of slot writes and never grows or copies a vector.
    /// A link left by an earlier pass is unreachable: the head is reset to
    /// `None` when that pass starts or publishes, and a new append overwrites
    /// this field before the slot can join the current chain. Release does not
    /// read the journal; slot reuse clears both fields with the slot record.
    settlement_next: Option<u32>,
    /// Exact generation journalled by this node. Together with the slot index
    /// this is the identity the rollback re-checks before clearing
    /// `finalizer_settled`; zero means no current journal identity.
    settlement_generation: u32,
    /// Cached raw `__gc` lookup result when this table slot is a candidate
    /// metatable. Valid only with `pending_gc_generation` and
    /// `pending_gc_round`; a cache hit reads no edge record. A reused slot or
    /// a later mark round does not inherit it.
    pending_gc_generation: u32,
    pending_gc_round: u64,
    pending_gc_non_nil: bool,
    /// Head of this owner's edge chain. `None` means no edges. A reused owner
    /// starts with no chain.
    edge_head: Option<u32>,
    /// Tail of this owner's edge chain. New keys append here.
    edge_tail: Option<u32>,
    /// Direct `__mode` edge of a table, if that field is stored. Not a parsed
    /// mode, and not set for field 0 on a closure or cell.
    mode_edge: Option<u32>,
    /// Write version of the direct `__mode` record. Every store, in-place
    /// replacement, and unlink bumps it, so a late byte read cannot combine
    /// bytes from two writes.
    mode_epoch: u32,
    /// Generation whose parsed mode is stored for this slot. Zero means no
    /// parse for the current generation. A reused slot cannot inherit the
    /// mode of an older generation.
    mode_generation: u32,
    /// Mark round that wrote the parsed mode. The reset-sized mode vector is
    /// rebuilt each round, but the slot generation survives; a stamp from an
    /// earlier round is not a current observation of the direct field.
    mode_round: u64,
    /// Parsed weak bits for a slot outside the reset-sized `modes` vector.
    /// Written together with `mode_generation` and `mode_round`; that triple
    /// is the parse identity. The reset parse of an indexed slot stays in the
    /// vector; this slot field replaces the old record-keyed map, so a late
    /// parse neither inserts into a tree nor queries one.
    mode_weak: WeakMode,
    /// Current direct `__mode` record version inspected by this round, either
    /// by the reset walk or by a finished late read, including a read whose
    /// bytes name no weak side. This is not a weak-mode cache: `mode_generation`
    /// and `mode_round` above stay unset for a strong read. The triple only
    /// lets a first attachment skip a second read of the same field version. A
    /// later write bumps `mode_epoch` and is still registered and read late.
    mode_checked_generation: u32,
    mode_checked_round: u64,
    mode_checked_epoch: u32,
    /// Cycle-committed metatable saved on the first `set_metatable_production`
    /// while `ClosePublish` is parked for `close_publish_mt_round`.
    close_publish_mt_round: u64,
    close_publish_mt: Option<(u32, u32)>,
    /// This table is linked in the saved mark's late-mode parse queue. The
    /// links live on the slot, so a setter append and a release unlink are
    /// constant work and allocate nothing.
    late_mode_epoch: u64,
    late_mode_prev: Option<u32>,
    late_mode_next: Option<u32>,
    /// One coalesced deferred metatable-transition check for this owner.
    /// `old` is the first tuple and `new` is the latest tuple.
    late_owner_epoch: u64,
    late_owner_old: Option<(u32, u32)>,
    /// Old weak observation captured when the check was queued. The old
    /// metatable can be released before the queued check runs; this keeps the
    /// value/key bits that were actually observed then.
    late_owner_old_mode: Option<WeakMode>,
    late_owner_new: Option<(u32, u32)>,
    late_owner_prev: Option<u32>,
    late_owner_next: Option<u32>,
    /// Deleted-mode discovery stamp for a slot past the reset-sized sidecar.
    /// `discover_batch == 0` is unarmed. `discover_round` rejects a stamp from
    /// an earlier mark: batch numbers restart at one, and a same-generation
    /// metatable can outlive the mark that armed the stamp.
    discover_generation: u32,
    discover_batch: u32,
    discover_round: u64,
    discover_old_mode: WeakMode,
    /// Mark epoch in which this owner's ordinary scan opened a weak side.
    /// Zero means no current-cycle weak start; an older epoch is inert. Set on
    /// the target slot only, so a grown slot needs no vector entry.
    rescan_epoch: u64,
    /// This owner is linked in the current mark's rescan queue.
    rescan_queued: bool,
    /// Previous rescan-queue node. `None` at the head or when not queued.
    rescan_prev: Option<u32>,
    /// Next rescan-queue node. `None` at the tail or when not queued.
    rescan_next: Option<u32>,
    /// This marked target is linked in the current mark's deferred-replay
    /// queue. The links live on the slot, so a replay append is constant work
    /// and never touches the ordinary Gray chain. A tag from an older mark is
    /// inert; release unlinks the slot before reuse.
    late_target_epoch: u64,
    late_target_prev: Option<u32>,
    late_target_next: Option<u32>,
    /// This marked slot is linked in the current mark's ordinary Gray LIFO.
    /// The head and its exact slot generation live in `MarkState`; the two
    /// neighbour links and this round's tag live here, beside but separate
    /// from the late, rescan, and pending links. Push and pop are constant
    /// work and never allocate, copy, or relocate a work vector. `epoch` is
    /// the mark round that linked the node, so a link left by an abandoned
    /// mark is inert; `generation` is the exact slot generation that was
    /// linked. Release unlinks this node before the slot generation advances,
    /// which is what keeps a middle item from cutting its successors off.
    gray_epoch: u64,
    gray_generation: u32,
    gray_prev: Option<u32>,
    gray_next: Option<u32>,
}

/// Empty slot reserved for one late table. It is not a handle and cannot be
/// cloned. The caller must commit the real token or release the slot.
pub(super) struct LateReservation {
    domain: u64,
    index: u32,
    generation: u32,
    spent: bool,
}

impl LateReservation {
    pub(super) fn table(&self) -> TableRef {
        TableRef::table(self.domain, self.index, self.generation)
    }
}

impl Drop for LateReservation {
    fn drop(&mut self) {
        debug_assert!(
            self.spent,
            "late reservation dropped without commit or release"
        );
    }
}

/// Bytes of a string or byte payload stored in a heap record. Capacity is not
/// part of the logical extent: only the stored length is. `usize` fits in
/// `u64` on every Rust target, so the conversion is exact.
fn stored_len(len: usize) -> u64 {
    len as u64
}

/// A checked heap-edge identity, including the kind needed by deferred replay.
type EdgeTarget = (u32, u32, HandleKind);

fn key_payload(key: &EdgeKey) -> u64 {
    match key {
        EdgeKey::Utf8(text) => stored_len(text.len()),
        EdgeKey::Bytes(bytes) => stored_len(bytes.len()),
        EdgeKey::Bool(_) | EdgeKey::Field(_) | EdgeKey::Object { .. } | EdgeKey::Number(_) => 0,
    }
}

fn value_payload(value: &EdgeValue) -> u64 {
    match value {
        EdgeValue::Scalar(Value::String(text)) => stored_len(text.len()),
        EdgeValue::Scalar(Value::Bytes(bytes)) => stored_len(bytes.len()),
        EdgeValue::Scalar(_)
        | EdgeValue::Table { .. }
        | EdgeValue::Closure { .. }
        | EdgeValue::Upvalue { .. }
        | EdgeValue::Userdata { .. } => 0,
    }
}

fn edge_payload(edge: &Edge) -> u64 {
    key_payload(&edge.key) + value_payload(&edge.value)
}

struct Edge {
    /// Field ids, object identities, string text, and binary64 numbers share
    /// this record. An object key is the live slot, generation, and kind. A
    /// string key is the complete UTF-8 text. A number key is canonical binary64
    /// bits, not a field id and not a collectable node. The owner is the chain
    /// that holds this record, not a field of the record.
    key: EdgeKey,
    value: EdgeValue,
}

/// One address-stable edge record. `next` is the owner-chain link while
/// occupied and the free-list link while free. Deleting a record does not
/// move any other record.
struct EdgeSlot {
    next: Option<u32>,
    edge: Option<Edge>,
    /// The saved mark has one deferred late-mode check for this record.
    /// A new write updates this record in place; an unlink removes it.
    late_epoch: u64,
    late_owner: u32,
    /// Latest object value written through this edge while the mode is
    /// pending. Only this target is offered after the parse.
    late_value: Option<(u32, u32)>,
    /// Object key of an insertion or gap refill while the mode is pending.
    late_key: Option<(u32, u32)>,
    late_prev: Option<u32>,
    late_next: Option<u32>,
}

enum EdgeValue {
    Table {
        slot: u32,
        generation: u32,
    },
    /// A closure target in the same edge record. Not a guest table value.
    Closure {
        slot: u32,
        generation: u32,
    },
    /// A cell target in the same edge record. Not a guest table value.
    Upvalue {
        slot: u32,
        generation: u32,
    },
    /// A bare userdata target. Not a guest table and not a Core number.
    Userdata {
        slot: u32,
        generation: u32,
    },
    /// One guest scalar in the same record as a table target. Field 0 on a
    /// table is the only key whose string is read as `__mode`. A cell current
    /// edge may hold a boolean, binary64, string, or bytes; that value is not
    /// a key.
    Scalar(Value),
}

impl EdgeValue {
    fn target(&self) -> Option<EdgeTarget> {
        match *self {
            Self::Table { slot, generation } => Some((slot, generation, HandleKind::Table)),
            Self::Closure { slot, generation } => Some((slot, generation, HandleKind::Closure)),
            Self::Upvalue { slot, generation } => Some((slot, generation, HandleKind::Upvalue)),
            Self::Userdata { slot, generation } => Some((slot, generation, HandleKind::Userdata)),
            Self::Scalar(_) => None,
        }
    }

    fn object_slot(&self) -> Option<u32> {
        match self {
            Self::Table { slot, .. }
            | Self::Closure { slot, .. }
            | Self::Upvalue { slot, .. }
            | Self::Userdata { slot, .. } => Some(*slot),
            Self::Scalar(_) => None,
        }
    }

    /// A weak-cleared entry left in place so `next` can continue from that key.
    /// Nil is not otherwise stored: an explicit removal deletes the record.
    fn is_cursor_gap(&self) -> bool {
        matches!(self, Self::Scalar(Value::Null))
    }
}

/// Value stored in a shared cell's current edge.
///
/// A missing edge is nil and is not a variant. `None` from [`LuaHeap::read_cell`]
/// is that nil. An error is an invalid handle, not nil. A cell is not issued
/// as a table value. A scalar carries the stored [`Value`]. [`Value`] is not
/// `Copy` or `Eq`, so this enum is not either.
#[derive(Clone, Debug, PartialEq)]
pub enum CellValue {
    /// The cell currently holds a table.
    Table(TableRef),
    /// The cell currently holds a closure.
    Closure(ClosureRef),
    /// The cell currently holds a managed userdata.
    Userdata(UserdataRef),
    /// The cell currently holds a boolean, binary64, string, or bytes. Not a
    /// table key.
    Scalar(Value),
}

/// One explicit root. Table, closure, upvalue, and bare userdata roots share
/// the root vector.
///
/// Visible to the private host continuation. Not a public heap schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rooted {
    Table(TableRef),
    Closure(ClosureRef),
    Upvalue(UpvalueRef),
    Userdata(UserdataRef),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum EdgeKey {
    Field(u32),
    Object {
        slot: u32,
        generation: u32,
        kind: HandleKind,
    },
    /// Complete UTF-8 text, including interior NUL. Not a collectable table.
    Utf8(String),
    /// Guest bytes that are not valid UTF-8. Valid UTF-8 stays `Utf8`.
    Bytes(Vec<u8>),
    /// Guest boolean key. It is not a number and not a string.
    Bool(bool),
    /// Canonical binary64 bits. Positive and negative zero share the zero
    /// bits. A NaN is never stored. This is not a field id and not a node.
    Number(u64),
}

impl EdgeKey {
    fn target(&self) -> Option<EdgeTarget> {
        match *self {
            Self::Object {
                slot,
                generation,
                kind,
            } => Some((slot, generation, kind)),
            Self::Field(_) | Self::Utf8(_) | Self::Bytes(_) | Self::Bool(_) | Self::Number(_) => {
                None
            }
        }
    }

    fn object(key: TableRef) -> Self {
        Self::identity(key.slot(), key.generation(), key.kind())
    }

    fn closure_key(key: ClosureRef) -> Self {
        Self::identity(key.slot(), key.generation(), key.kind())
    }

    fn upvalue_key(key: UpvalueRef) -> Self {
        Self::identity(key.slot(), key.generation(), key.kind())
    }

    fn userdata_key(key: UserdataRef) -> Self {
        Self::identity(key.slot(), key.generation(), key.kind())
    }

    /// One object-key record. Table, closure, and userdata keys differ by `kind`.
    fn identity(slot: u32, generation: u32, kind: HandleKind) -> Self {
        Self::Object {
            slot,
            generation,
            kind,
        }
    }

    /// One constructor for a stored Lua name. `__mode` is the reserved field
    /// id. Every other name keeps its full text. A lookup does not call this.
    fn named(name: &str) -> Self {
        if Self::is_mode_name(name) {
            Self::Field(LuaHeap::MODE_FIELD)
        } else {
            Self::Utf8(name.to_owned())
        }
    }

    /// The reserved mode name. Field id 0 is that key; a longer text is not.
    fn is_mode_name(name: &str) -> bool {
        name == "__mode"
    }

    /// One constructor for a numeric key. `+0` and `-0` share the zero bits.
    /// The caller refuses NaN before this runs.
    fn number(number: f64) -> Self {
        debug_assert!(!number.is_nan());
        let bits = if number == 0.0 { 0 } else { number.to_bits() };
        Self::Number(bits)
    }

    /// Compares a borrowed lookup name with this stored key.
    ///
    /// `__mode` matches the reserved field. Every other name matches stored
    /// UTF-8 of the same length, including an interior NUL. An object key
    /// does not match a name. This does not construct a key.
    fn matches_name(&self, name: &str) -> bool {
        if Self::is_mode_name(name) {
            matches!(self, Self::Field(field) if *field == LuaHeap::MODE_FIELD)
        } else {
            matches!(self, Self::Utf8(stored) if stored == name)
        }
    }

    /// True when `next` can report this key as a guest key.
    ///
    /// This is the shape test behind [`LuaHeap::next_guest_empty`]: the mode
    /// field, one UTF-8 name, one binary64 number, or one live table identity.
    /// A reserved field, a closure or a userdata object key is not a guest
    /// key. Nothing is decoded and no handle is read, so a stale key slot
    /// answers from the recorded identity instead of erroring.
    fn is_guest_key(&self) -> bool {
        match self {
            Self::Field(field) => *field == LuaHeap::MODE_FIELD,
            Self::Utf8(_) | Self::Bytes(_) | Self::Bool(_) | Self::Number(_) => true,
            Self::Object {
                kind: HandleKind::Table,
                ..
            } => true,
            Self::Object { .. } => false,
        }
    }
}

/// Cursor for [`LuaHeap::next_guest`]. `None` at the call site means start.
enum NextCursor<'a> {
    Name(&'a str),
    Number(u64),
    Object {
        slot: u32,
        generation: u32,
        kind: HandleKind,
    },
}

impl NextCursor<'_> {
    fn matches(&self, key: &EdgeKey) -> bool {
        match self {
            Self::Name(name) => key.matches_name(name),
            Self::Number(bits) => matches!(key, EdgeKey::Number(stored) if stored == bits),
            Self::Object {
                slot,
                generation,
                kind,
            } => matches!(
                key,
                EdgeKey::Object {
                    slot: stored_slot,
                    generation: stored_generation,
                    kind: stored_kind,
                } if stored_slot == slot
                    && stored_generation == generation
                    && stored_kind == kind
            ),
        }
    }
}

struct Frame {
    index: u32,
    generation: u32,
    start: u32,
    width: u32,
}

/// Checked frame bounds and live table identities for one synchronous collect.
pub(super) struct CollectRoots<'a> {
    frame: Frame,
    tables: &'a [TableRef],
}

/// Counts the loops one collect actually ran.
///
/// Production keeps these counters. Each add sits on an edge, node slot, or
/// root slot the collector already visits. They are not a second graph.
/// `stats` and `take_scan_meter` do not collect, and they do not add to these
/// counts. A test query after the take is not part of the collection that was
/// taken.
///
/// Edge work stays in its own fields. Mark walks each marked owner's chain:
/// `outgoing_edge_checks` counts non-gap records on that chain, and
/// `outgoing_gap_checks` counts gaps actually visited there. Neither walk
/// builds an index. `owner_head_checks` counts owner-chain head reads during
/// mark and, when sweep runs, during the owner walk. `sweep_edge_checks` is
/// one visit of each occupied record when any live node is unmarked. It is
/// zero when every live node is marked. Sweep reads modes parsed during the
/// clear-mark slot walk and does not scan edges again to find `__mode`.
/// Adding those fields is not a total GC cost.
///
/// A metatable is not in an owner chain. `metatable_edge_checks` counts
/// stored metatable refs followed from marked table or userdata nodes. A
/// collect with none stored does not read those slots, so the field-edge
/// counters stay the same as a heap that never had a metatable.
///
/// `weak_mode_slot_checks` counts `mode_edge` pointer reads during the
/// clear-mark slot walk. `weak_mode_edge_checks` counts the edge records
/// those pointers actually open. A non-table field 0 has no mode pointer.
/// Heap node walks are `node_slot_visits`. Root-vector walks are
/// `root_slot_visits`. Token identity checks stay in `token_slot_checks`.
///
/// `scratch` records element counts the collector asked Rust to initialize,
/// copy, reserve, or push. Those are measured requests. They are not allocator
/// capacity, process RSS, or a byte size. A `Vec` may reserve more than the
/// request; this meter does not observe that. The ordinary meter also does
/// not include Core's close implementation, the process allocator, or wall
/// clock time.
///
/// Host collection still closes tokens before sweep. There is no public sweep
/// that skips that close.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanMeter {
    pub mark_passes: u64,
    pub outgoing_edge_checks: u64,
    /// Gaps visited while walking a marked owner's chain. Not included in
    /// `outgoing_edge_checks`.
    pub outgoing_gap_checks: u64,
    /// Owner-chain head reads. Mark reads one per marked node. Sweep, when it
    /// runs, reads one per node slot.
    pub owner_head_checks: u64,
    pub sweep_edge_checks: u64,
    /// Stored metatable references followed from a marked node.
    ///
    /// A metatable is an optional per-slot reference, not a field-edge record
    /// and not an integer key. It is not included in `outgoing_edge_checks`
    /// or `sweep_edge_checks`. A heap with no stored metatable reference does
    /// not read this path, so those collects add zero and leave the field-edge
    /// counts unchanged.
    pub metatable_edge_checks: u64,
    /// A live value replaced by a cursor gap only when the record can keep a
    /// cursor. One per published weak value, never a per-slot or per-edge
    /// count, so a repeat publication of an already-cleared record adds zero.
    pub weak_values_cleared: u64,
    /// Bytes examined while parsing direct string modes (including a NUL terminator if present).
    pub weak_mode_bytes: u64,
    /// `mode_edge` pointer reads during the clear-mark slot walk.
    pub weak_mode_slot_checks: u64,
    /// Mode-edge records opened through those pointers. A missing pointer is
    /// not an edge read. A non-table field 0 is not a mode pointer.
    pub weak_mode_edge_checks: u64,
    /// Mode lookups by live metatable slot when a weak mode was indexed.
    pub weak_mode_lookups: u64,
    pub token_slot_checks: u64,
    pub token_closes: u64,
    /// Node-slot reads and writes during mark reset, root liveness, outgoing
    /// target checks, mark updates, pending-close enumeration, sweep
    /// selection, the marked bitmap, slot release, and dead-root liveness.
    pub node_slot_visits: u64,
    /// Root-slot reads during root enumeration and the dead-root sweep.
    pub root_slot_visits: u64,
    /// Ordinary field writes accepted while a mark is parked. Not a pulse unit,
    /// and not folded into the scan budget. A full collect leaves this at zero.
    pub parked_edge_writes: u64,
    /// Parked gray cursors advanced inside `unlink_at` after it has read the
    /// old successor. Not a pulse unit. A full collect leaves this at zero.
    pub parked_cursor_repairs: u64,
    /// Parked rescan cursors advanced inside `unlink_at` after it has read the
    /// old successor. Independent of `parked_cursor_repairs`. Not a pulse unit.
    /// A full collect leaves this at zero.
    pub parked_rescan_cursor_repairs: u64,
    /// Fixed root slots updated through `store_root` while a mark is parked.
    /// Not a pulse unit. A full collect leaves this at zero.
    pub parked_root_writes: u64,
    /// Newly marked targets pushed to the parked gray queue by a write barrier
    /// or a safepoint root batch. An already-marked target does not increment
    /// this. Not a pulse unit. A full collect leaves this at zero.
    pub parked_barrier_marks: u64,
    /// Entries accepted by a safepoint root batch, including duplicates.
    /// A refused batch does not increment this. Precheck slot reads are not
    /// counted here or in `node_slot_visits`. Not a pulse unit. A full collect
    /// leaves this at zero.
    pub parked_root_batch_accepts: u64,
    /// Scheduler packets submitted, including exact empty packets.
    pub ordinary_root_submissions: u64,
    /// First discoveries from scheduler packets, excluding other barriers.
    pub ordinary_root_discoveries: u64,
    /// Chain-head reads of an owner whose weak-value scan already started and
    /// whose metatable later became strong. Not an ordinary first coloring,
    /// and not the setter that only recorded the request.
    pub owner_rescan_heads: u64,
    /// Setter requests that recorded one such owner. A repeat does not
    /// increment this. Not an outgoing edge visit and not a pulse unit.
    pub owner_rescan_schedules: u64,
    /// One capacity-slot read while looking for an owner of a metatable whose
    /// direct value-weak `__mode` was deleted. Free and retired slots count.
    /// This is not a live-node walk. The setter does not increment this.
    /// One probe is one pulse unit.
    pub mode_owner_probes: u64,
    /// Comparisons with an indexed deleted-mode stamp: at most one per
    /// capacity-slot probe. The setter does not compare stamps. Not a pulse
    /// unit in addition to the probe.
    pub mode_discover_compares: u64,
    /// Deleted-mode identity records written outside mode-cache init.
    /// Scalar cursor and batch changes do not write a record. Not a pulse unit.
    pub mode_discover_writes: u64,
    /// Matching direct `__mode` deletes that replaced this cycle's value-weak,
    /// key-strong cache with the missing-field mode. One per real unlink, not
    /// a slot walk and not a pulse unit.
    pub mode_cache_updates: u64,
    /// Direct `__mode` strings written on tables allocated after the indexed
    /// cache was sized. One per metatable slot linked into the late parse
    /// queue; a repeat write on the same slot reuses the queued marker and is
    /// `mode_late_cancels`. This is the setter-side append only: bytes and
    /// parsed stores are `weak_mode_bytes` and `mode_late_parsed`.
    pub mode_late_registrations: u64,
    /// O(1) slot/edge identity reads that route a setter or barrier through
    /// the late window. Not a pulse unit.
    pub mode_late_lookups: u64,
    /// A write replaced or unlinked a direct `__mode` record whose slot was
    /// already queued; the queued parse restarts from the new bytes. Not a
    /// pulse unit and not a second registration.
    pub mode_late_cancels: u64,
    /// Parsed late modes stored for one metatable slot generation. One per
    /// completed read, not one per indexed vector slot. No suffix is grown and
    /// no indexed prefix is copied; the record-keyed store moves no vector.
    pub mode_late_parsed: u64,
    /// New deferred owner checks or edge writes. Bounded by owner slots and
    /// edge records, never by mutation count.
    pub mode_late_events: u64,
    /// A repeat write updated an existing deferred owner check or edge write
    /// in place. This is the coalescing path that keeps the backlog bounded.
    pub mode_late_event_reuses: u64,
    /// Deferred owner checks and edge writes consumed after every parse.
    pub mode_late_deferred: u64,
    /// Edge records cleared from a deferred-edge queue when its mark is
    /// abandoned. One per queued record; a record that was already popped or
    /// released is not counted. The drain follows the intrusive queue once,
    /// allocates nothing, and does not sweep the edge table.
    pub mode_late_abandoned_edges: u64,
    #[cfg(test)]
    pub scheduler_cleanup_edges: u64,
    /// Live slot records read by the private pending-finalizer selection scan.
    /// One per live-userdata chain node in the separate selection phase; a
    /// node that cannot be selected still counts, while a table, closure,
    /// cell, free slot, and retired slot is never read by this walk. Not
    /// charged by an ordinary collection.
    pub pending_finalizer_scan_slots: u64,
    /// Userdata slots newly retained by the private pending-finalizer
    /// selection. One per record appended; an already pending userdata or a
    /// non-qualifying slot does not increment this. Not a callback count.
    pub pending_finalizers_selected: u64,
    /// Pending-finalizer records offered as host-retained edges by a mark.
    /// One per record read in the root phase, including a record whose exact
    /// slot is no longer valid. Not a pulse unit and not a selection.
    pub pending_finalizer_offers: u64,
    /// Edge records read while resolving the raw `__gc` field of a candidate
    /// metatable for the private pending-finalizer selection. One per record
    /// in the owner chain; a cache hit from the same mark round and exact
    /// metatable generation reads none. This is not a whole-owner scan.
    pub pending_finalizer_gc_edge_checks: u64,
    /// Raw `__gc` lookups started for the private pending-finalizer selection.
    /// One per uncached candidate metatable. A cache hit does not increment
    /// this and does not re-walk the chain.
    pub pending_finalizer_gc_lookups: u64,
    /// Test-only: settlement journal node appends performed by the selecting
    /// scan. One per settled identity and at most one per `pulse(1)` unit.
    /// No vector growth or prefix copy participates.
    #[cfg(test)]
    pub settlement_journal_appends: u64,
    /// Test-only: settlement journal nodes actually visited by a failed-pass
    /// rollback. One per node this pass appended; a successful publication
    /// and Release visit no node and leave this at zero.
    #[cfg(test)]
    pub settlement_journal_visits: u64,
    /// Test-only: pending-queue records visited by Release after a dead-slot
    /// release. The bounded per-slot invariant must keep this at zero; the
    /// ordinary release path reads only the released slot's own fields.
    #[cfg(test)]
    pub pending_release_queue_reads: u64,
    /// Test-only: stored pending-queue records transferred out by a queue
    /// extraction, including the extracted record itself. One front pop
    /// charges one record and reads no successor; an exact removal charges its
    /// removed record; a rolled-back suffix charges its records. This is
    /// separate from the record-read count and does not count a tail append,
    /// a publication, or a checkpoint header restore.
    #[cfg(test)]
    pub pending_queue_storage_moves: u64,
    /// Test-only: slot records whose pending link fields the queue boundary
    /// wrote. A tail append charges the new slot and, when non-empty, the old
    /// tail; a front pop charges the old head; a publication charges none.
    /// This is a real per-slot write count, not a logical pulse count.
    #[cfg(test)]
    pub pending_queue_slot_writes: u64,
    /// Test-only: header metadata boundaries written by the queue. One append,
    /// one front pop, one publication, one exact removal, or one checkpoint
    /// rollback is one header write regardless of the number of fields.
    #[cfg(test)]
    pub pending_queue_header_writes: u64,
    pub scratch: ScanScratch,
}

/// Measured scratch requests for the collects since the previous take.
///
/// Initialization is a zeroed buffer. A copy duplicates an existing buffer.
/// A reserve is the capacity passed to `Vec::with_capacity`, not the
/// allocator's allocation. A push count is elements appended, not a capacity
/// upper bound above that count. Length fields are the sizes observed after
/// the request. This is not an observation of RSS or global allocation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanScratch {
    /// Slot-indexed modes zero-initialized on the first weak mode during mark.
    pub weak_modes_inited: u64,
    /// Work-stack pushes. One per newly marked node. Not a reserve.
    pub work_pushed: u64,
    /// Pending-close elements appended. Host mark only; pure collect is 0.
    pub pending_close_pushed: u64,
    /// Dead-slot indices appended during sweep selection, one per dead slot.
    /// 0 if sweep did not run. The push rides with that slot's selection unit.
    pub dead_slots_pushed: u64,
    /// Snapshot slot records appended when the edge filter runs, one per slot.
    /// Not a collective zero-fill. 0 when every live node is marked and the
    /// filter is skipped.
    pub sweep_bitmap_inited: u64,
    /// Slot state entries initialized for this mark's rescan bookkeeping: one
    /// per weak owner's first start, tagged on that target slot. A repeat or a
    /// setter reuses the tag and does not count another. Bounded by the node
    /// limit. 0 when this cycle never started a weak owner scan.
    /// Not the deleted-mode sidecar: that one is `mode_discover_inited`.
    pub owner_rescan_inited: u64,
    /// Deleted-mode sidecar slots pushed during mode-cache init. One per
    /// `step_mode_init` unit, and the same capacity as that wave's
    /// `weak_modes_inited`. A setter and a gray probe do not push. This is
    /// not `owner_rescan_inited`, which is a separate all-at-once zero of
    /// rescan bits.
    pub mode_discover_inited: u64,
    /// Owners linked into the rescan queue. One per owner per mark. A repeat
    /// setter does not link again and does not increment this.
    pub owner_rescan_pushed: u64,
}

/// A stored token identified while marking. Close checks this slot,
/// generation, and kind directly; it does not search the slot vector. The
/// kind selects the concrete typed resource that owns the raw handle.
#[derive(Clone, Copy, Debug)]
pub(super) struct DoomedToken {
    pub(super) raw: u64,
    pub(super) slot: u32,
    pub(super) generation: u32,
    pub(super) kind: HandleKind,
}

/// Parsed weak modes for one collect. Built during the clear-mark slot walk
/// from each table's direct `__mode` pointer, and resolved into one value per
/// snapshot record for sweep. A close error before sweep drops it with the
/// mark result, so the next collect parses again. It is not stored on the
/// heap.
#[derive(Debug)]
pub(super) struct MarkSnapshot {
    modes: Option<Vec<WeakMode>>,
    /// Mark round that owns the parsed modes. A slot record carries the round
    /// that wrote its parse, so a reused generation or an earlier round
    /// cannot contribute a stale weak bit to this snapshot.
    round: u64,
}

/// Doomed host tokens, plus the modes sweep needs after those tokens close.
pub(super) struct DoomedMark {
    pub(super) tokens: Vec<DoomedToken>,
    pub(super) modes: MarkSnapshot,
}

#[derive(Clone, Copy, Debug, Default)]
struct WeakMode {
    keys: bool,
    values: bool,
}

/// Category of one guest value on this heap.
///
/// `Table` is only the array issued for a live slot. A structurally equal
/// array, a raw resource token, and a value issued by another heap are
/// `Unissued`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuestClass {
    /// Lua number.
    Number,
    /// Lua boolean.
    Boolean,
    /// Lua string.
    String,
    /// Issued table on this heap.
    Table(TableRef),
    /// Not an issued Lua value on this heap.
    Unissued,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CachePhase {
    Empty,
    Loading,
    Ready(TableRef),
}

struct ModuleCache {
    program: Arc<vm::Program>,
    scope: u64,
    domain: u64,
    frame: RootFrameId,
    sites: [[usize; 3]; 2],
    phase: CachePhase,
    hot_ticket: bool,
    finished: bool,
}

/// One scope's table nodes, edges, roots, and scan state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingFinalizerSource {
    PublishedQueue(PendingFinalizer),
    LiveChain,
}

/// Reversible reservation ticket for a pending/close finalizer candidate.
/// Holds the exact userdata identity and queue provenance until callback setup
/// commits one-shot invocation ownership.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PendingFinalizerTicket {
    userdata: UserdataRef,
    source: PendingFinalizerSource,
}

impl PendingFinalizerTicket {
    pub(crate) fn userdata(self) -> UserdataRef {
        self.userdata
    }
}

pub struct LuaHeap {
    #[cfg(not(test))]
    _authorization: super::construction::Authorization,
    domain: u64,
    limits: HeapLimits,
    slots: Vec<Slot>,
    /// Ascending slot indices whose `token` is currently `Some`.
    ///
    /// This is private lifecycle bookkeeping, not a GC root, edge, or guest
    /// value. It exists so the production close window can enumerate real
    /// host-token bindings instead of every capacity slot. Every `Some`/`None`
    /// transition on a live generation goes through [`Self::store_slot_token`]
    /// or [`Self::clear_slot_token`]; slot reuse and release also clear it at
    /// their existing lifetime boundary. Storage is one entry per bound slot,
    /// bounded by `limits.nodes`, and each update is `O(log bound)`.
    bound_slots: BTreeSet<u32>,
    free_list: Vec<u32>,
    edge_slots: Vec<EdgeSlot>,
    /// Free-list head of unoccupied edge records. Reused before the backing grows.
    edge_free_head: Option<u32>,
    /// Occupied edge records, including cursor gaps and excluding free slots.
    occupied_edges: u32,
    /// Occupied records whose value is not a cursor gap.
    live_edge_count: u32,
    /// Stored metatable refs. Zero means mark does not read metatable slots.
    metatable_edges: u32,
    roots: Vec<Option<Rooted>>,
    frames: Vec<Frame>,
    module_cache: Option<ModuleCache>,
    next_frame_generation: u32,
    collections: u32,
    last_marked: u32,
    peak_nodes: u32,
    peak_roots: u32,
    peak_edges: u32,
    scan: ScanMeter,
    /// Successful Release return handoffs, not collector scan work.
    release_return_count: u64,
    /// Committed automatic allocation-safepoint allocations since the last
    /// pulse this owner actually advanced. Incremented only after the slot,
    /// the typed token and the guest carrier are all published. A refused or
    /// rolled-back allocation never moves it, and a pulse that had to be
    /// skipped leaves it set so the next eligible allocation retries.
    safepoint_committed: u64,
    /// Mark progress saved between pulses. Absent unless a session or the
    /// parked driver is active. Done is not stored for the parked caller.
    mark: Option<mark::MarkState>,
    mark_cleanup: Option<mark::MarkCleanup>,
    /// Source of the per-mark rescan epoch stored on slot records. It never
    /// returns to zero, so an old tag cannot match a new mark after reuse.
    rescan_epoch: u64,
    /// Bounded incremental close/publish continuation between a drained
    /// ordinary mark and `sweep_tail`. Used by production `step` and allocation
    /// safepoints when `scheduler_close_bound()` exceeds the per-call budget.
    close_publish: Option<sweep::ClosePublish>,
    /// Release/root continuation after a published sweep. Absent unless publish
    /// stopped with a dead slot. Done is not stored.
    sweep_tail: Option<sweep::SweepTail>,
    /// Production scheduler record for this scope. See [`SchedulerState`].
    scheduler: SchedulerState,
    /// Outer threshold of the single certified finalizer dispatch, if open.
    scheduler_finalizer_saved: Option<u64>,
    /// Bytes this scheduler cycle has freed through edge release. Completion
    /// reduces `estimate` by this amount instead of overwriting it with the
    /// current total, which would hide allocations made after the atomic phase.
    scheduler_released_bytes: u64,
    /// True from the cycle's atomic phase until completion. Outside a cycle,
    /// ordinary rollbacks release bytes that no completion rule may consume.
    scheduler_cycle_open: bool,
    /// Cumulative scheduler work units actually charged across incremental slices.
    scheduler_charged_work: u64,
    /// String and byte lengths stored in edge records. Not Vec capacity, not
    /// Core locals, and not a second scan of `edges`.
    payload_bytes: u64,
    /// The single userdata slot the typed issuer has reserved, before its
    /// Core token is published. The raw field appears only after the real
    /// Core registration succeeded. Ordinary borrows and the pending-close
    /// enumeration do not read this record, so a staged token is never a
    /// guest value. A completed mark retains a registered (`raw` is `Some`)
    /// reservation as a host edge, and the next normal issuance closes and
    /// releases it before reserving again.
    pending_userdata: Option<PendingUserdata>,
    /// Userdata slots retained by the private pending-finalizer selection.
    ///
    /// Each record names one exact live userdata generation and the Core raw
    /// handle that its slot still binds. Selection appends at most one record
    /// per userdata; an ordinary mark offers every record as a host-retained
    /// edge so no live token is closed or orphaned while it waits for a
    /// consumer. The explicit retirement test control removes the record and
    /// clears the slot flag; a later collection may then close the token and
    /// release the slot. A valid record's slot is retained and cannot reach
    /// Release, so there is no release-time queue repair.
    ///
    /// The storage is private: every record read goes through
    /// [`PendingQueue`]'s counted boundary, including the test-only release
    /// meter. No call site counts by hand.
    pending_finalizers: PendingQueue,
    /// Head and tail of the intrusive live-userdata chain, with the exact
    /// generation of each endpoint. A new userdata links at the head and a
    /// release unlinks its own node in constant work. The chain is the
    /// private pending selection order: allocation-reverse inside one cohort
    /// and no batch sort or vector rebuild. Release reads only the released
    /// slot's own links; it does not walk this chain.
    live_userdata_head: Option<(u32, u32)>,
    live_userdata_tail: Option<(u32, u32)>,
    /// Head and length of the current selecting pass's settlement journal.
    ///
    /// Each node is a live userdata slot whose `settlement_next` links the
    /// previous head and whose `settlement_generation` names the exact
    /// identity. An append is one flag write, one link write, one generation
    /// write, and one head write: a constant upper bound per `pulse(1)`
    /// settlement unit, with no vector growth or prefix copy. A successful
    /// publication drops the journal by resetting these fields; it does not
    /// visit the links, and Release does not read them. A failed pass walks
    /// exactly its own chain, clears those flags, and stops. That rollback
    /// work is charged to the failure path, never to the next mark's first
    /// pulse and never to Release.
    settlement_head: Option<u32>,
    #[cfg(test)]
    settlement_journal_len: u32,
    /// Owner chains opened by the legacy table rollback edge walk.
    /// Test-only observation: an empty userdata reservation rollback must
    /// leave this unchanged, so its work stays independent of the graph size.
    #[cfg(test)]
    rollback_owner_visits: u64,
    /// Slot indices actually indexed by sweep selection and by the
    /// registered-reservation identity guard. Test-only: the pushes record
    /// the real indexing points and never read another slot. Tests clear the
    /// trace after Mark, so a shared Select pulse trace starts at the cursor.
    /// Interior mutability keeps the identity guard's `&self` read-only.
    #[cfg(test)]
    selection_slot_trace: std::cell::RefCell<Vec<u32>>,
    /// Test-only: edge-record indices read while resolving a candidate
    /// metatable's raw `__gc`. Each push is one real record read; a cache hit
    /// adds none. The pairs are `(metatable_slot, edge_record_index)`.
    #[cfg(test)]
    pending_gc_edge_trace: std::cell::RefCell<Vec<(u32, u32)>>,
    /// Test-only: live-userdata chain nodes read by the private selection, in
    /// visit order. Each entry is one real slot-record read and the exact
    /// generation the chain cursor named, so a test can distinguish a real
    /// chain walk from a counter that merely reports the number of candidates.
    /// The shared handle lets the test-only selecting driver take a per-pulse
    /// delta while its mark session still borrows the heap.
    #[cfg(test)]
    pending_live_trace: LiveTrace,
    /// Test-only: exact pending-record identities read by the Roots offer, in
    /// visit order. One entry is one real queue record read of that cursor,
    /// including a record whose raw binding no longer matches. A test can take
    /// a per-pulse delta while the selecting mark session still borrows the
    /// heap, so the offer cursor is observed without a head search.
    #[cfg(test)]
    pending_offer_trace: LiveTrace,
    /// Test-only: pending-finalizer records whose exact typed owner borrow and
    /// slot/generation check passed in the pre-publication verifier, in record
    /// order. A refused pass leaves the successes that happened before the
    /// first mismatch, so a test can prove "C verified, then A failed" without
    /// substituting an offer, selection, or materialized-record count.
    #[cfg(test)]
    owner_verification_trace: std::cell::RefCell<Vec<(u32, u32)>>,
    /// Test-only: identities actually visited by a failed settlement
    /// journal rollback, in visit order. A successful pass and Release leave
    /// it empty, so the trace distinguishes precise cleanup from a drain
    /// deferred to the next pulse or to Release.
    #[cfg(test)]
    settlement_journal_trace: std::cell::RefCell<Vec<(u32, u32)>>,
    /// Test-only anti-control for the secondary propagation. When armed, a
    /// selected pending userdata is still marked and protected, but its
    /// metatable edge is not followed while its owner head is scanned. This
    /// proves the graph-retention assertion depends on that real propagation.
    /// It is not a callback path and never fabricates a close or a status.
    #[cfg(test)]
    skip_pending_finalizer_metatable: bool,
    /// Test-only anti-control for the bounded Release invariant. When armed,
    /// the next publish clears this exact pending slot's mark bit. Shared
    /// Select must then refuse the slot before Snapshot or Owners, so no weak
    /// edge is published and no release starts.
    #[cfg(test)]
    reclaim_pending_slot: Option<u32>,
    /// Test-only observation: closure handles admitted by the controlled guest
    /// import, in admission order. Written only after a successful store. The
    /// vector does not admit, retain, or expose a callable; slot refusal
    /// tests read it and the file-entry witness uses it to find the exact
    /// generations. No non-test code can reach the field.
    #[cfg(test)]
    admitted_guest_callables: Vec<ClosureRef>,
}

/// Test-only shared handle for the live-userdata chain-read trace.
///
/// The heap must stay `Send`, so this uses an `Arc<Mutex<_>>` rather than an
/// `Rc`. The `borrow`/`borrow_mut` names keep the existing internal write site
/// and accessors unchanged; the selecting driver takes a clone of the handle
/// before it borrows the heap for a mark session, then reads each pulse delta
/// without touching the heap.
#[cfg(test)]
#[derive(Clone)]
struct LiveTrace(std::sync::Arc<std::sync::Mutex<Vec<(u32, u32)>>>);

#[cfg(test)]
impl LiveTrace {
    fn new() -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(Vec::new())))
    }

    fn share(&self) -> Self {
        self.clone()
    }

    fn borrow(&self) -> std::sync::MutexGuard<'_, Vec<(u32, u32)>> {
        self.0.lock().expect("live trace lock")
    }

    fn borrow_mut(&self) -> std::sync::MutexGuard<'_, Vec<(u32, u32)>> {
        self.0.lock().expect("live trace lock")
    }
}

/// One typed userdata retained after the ordinary mark converged.
///
/// `raw` is the exact Core handle still bound in `slot`; the selection and the
/// host pre-publication check both read that same binding, so a record cannot
/// name a different object. The record is not a root vector entry, is not a
/// guest value, and is visible only to this table module and its heap parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PendingFinalizer {
    pub(super) slot: u32,
    pub(super) generation: u32,
    pub(super) raw: u64,
}

/// The one-layer raw `__call` result on one receiver's own current instance
/// metatable. A table-valued `__call` is `NotClosure`; this slice never
/// dispatches it again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CurrentRawCall {
    WithoutCall,
    NotClosure,
    Closure(ClosureRef),
}

mod pending_queue {
    //! Private storage for retained pending-finalizer records.
    //!
    //! The queue is a per-slot singly linked FIFO, not a `VecDeque`. Every record
    //! lives on the exact userdata slot it names; the queue header stores only
    //! `head`, `tail`, `len`, and the published-prefix length. A tail append writes
    //! the new slot, at most the old tail slot, and the header, so it cannot
    //! relocate or copy an old record. A front pop reads the old head record (which
    //! carries the successor identity) and never reads the successor record. A
    //! successful private publication only raises the published length.
    //!
    //! Each slot keeps the record's exact generation and raw-handle snapshot plus
    //! the successor's `(slot, generation)` identity. The queue never rebuilds a
    //! record from the slot's current token, so a later rebind cannot change an
    //! already stored record. The links use their own fields and never borrow the
    //! live-userdata chain or the settlement journal.
    //!
    //! Every stored-record read goes through one of the accessors below, which is
    //! the single place where the test-only read meter observes a real queue read.
    //! The write boundary is separate: `slot_writes` counts slot records whose
    //! pending link fields the queue wrote, `header_writes` counts header
    //! boundaries, and `transfers` counts records extracted from the queue
    //! (including a front pop, an exact removal, and a rolled-back suffix).
    //! `write_trace` records the actual slot indices written, in order, so a test
    //! can prove a tail append touches only the new slot and at most the old tail.
    //! No caller outside this module can index a stored record: no positional
    //! accessor or raw iterator is exported.
    //!
    //! A failed selecting pass rolls back from the round-start checkpoint: the
    //! queue tail identity and length observed before the pass appended anything.
    //! It detaches the new tail, walks only that new segment, and restores the
    //! header to the checkpoint. It never walks or moves the older segment and
    //! never substitutes the published length for the checkpoint. Middle removal
    //! (the test retirement control) may search linearly for the predecessor so no
    //! production reverse link is needed.

    use std::cell::Cell;

    use super::super::HandleKind;
    use super::{PendingFinalizer, Slot, SlotState};

    /// Exact queued-record identity: the slot index and its generation.
    pub(crate) type PendingCursor = (u32, u32);

    /// The queue boundary captured before a selecting pass appended anything.
    ///
    /// `tail` is the exact identity of the last record and `len` is the queue
    /// length at that moment. The pair, not the published length, is the only
    /// rollback base for that pass.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct PendingCheckpoint {
        pub(super) tail: Option<PendingCursor>,
        pub(super) len: usize,
    }

    /// Header and link accessors for the slot-linked FIFO.
    #[derive(Default)]
    pub(super) struct PendingQueue {
        head: Option<PendingCursor>,
        tail: Option<PendingCursor>,
        len: usize,
        /// Number of leading records a successful private publication made
        /// consumable. Always at most `len`.
        published: usize,
        /// Test-only count of records read through this boundary.
        #[cfg(test)]
        reads: Cell<u64>,
        /// Test-only count of slot records whose pending link fields this queue
        /// wrote. One tail append charges the new slot and, when non-empty, the
        /// old tail; a front pop charges the old head.
        #[cfg(test)]
        slot_writes: Cell<u64>,
        /// Test-only count of header metadata writes. One append, one pop, one
        /// publication, one exact removal, or one checkpoint rollback is one
        /// header boundary, regardless of how many header fields change.
        #[cfg(test)]
        header_writes: Cell<u64>,
        /// Test-only count of records extracted from the queue. A front pop, an
        /// exact removal, and a rolled-back suffix record each count once.
        #[cfg(test)]
        transfers: Cell<u64>,
        /// Test-only actual slot indices written by this queue, in write order.
        #[cfg(test)]
        write_trace: std::cell::RefCell<Vec<u32>>,
    }

    impl PendingQueue {
        pub(super) fn len(&self) -> usize {
            self.len
        }

        /// The consumable prefix length. This is a header read only.
        pub(super) fn published_len(&self) -> usize {
            self.published
        }

        /// First queued record identity, if any. Header read only.
        pub(super) fn head(&self) -> Option<PendingCursor> {
            self.head
        }

        /// Round-start tail identity and length. Header reads only.
        pub(super) fn checkpoint(&self) -> PendingCheckpoint {
            PendingCheckpoint {
                tail: self.tail,
                len: self.len,
            }
        }

        /// Appends one record at the tail.
        ///
        /// The new slot stores the exact generation/raw snapshot and a `None`
        /// successor. A non-empty queue also writes the old tail's successor
        /// identity. No other slot and no old record is read or moved.
        pub(super) fn push(&mut self, slots: &mut [Slot], record: PendingFinalizer) {
            let identity = (record.slot, record.generation);
            {
                let slot = &mut slots[record.slot as usize];
                debug_assert!(!slot.pending_finalizer, "a record slot is appended twice");
                slot.pending_finalizer = true;
                slot.pending_generation = record.generation;
                slot.pending_raw = Some(record.raw);
                slot.pending_next = None;
            }
            self.slot_write(record.slot);
            if let Some((tail_slot, tail_generation)) = self.tail {
                let tail = &mut slots[tail_slot as usize];
                debug_assert_eq!(tail.generation, tail_generation);
                debug_assert_eq!(tail.pending_generation, tail_generation);
                debug_assert!(tail.pending_finalizer);
                debug_assert!(tail.pending_next.is_none());
                tail.pending_next = Some(identity);
                self.slot_write(tail_slot);
            } else {
                self.head = Some(identity);
            }
            self.tail = Some(identity);
            self.len += 1;
            self.header_write();
        }

        /// The published head record, if the ready prefix is non-empty.
        ///
        /// This reads exactly the head slot record; it does not read a successor.
        pub(super) fn published_front(&self, slots: &[Slot]) -> Option<PendingFinalizer> {
            if self.published == 0 {
                return None;
            }
            let (slot_index, generation) = self.head?;
            let slot = slots.get(slot_index as usize)?;
            self.read();
            if slot.generation != generation
                || !slot.pending_finalizer
                || slot.pending_generation != generation
            {
                return None;
            }
            let raw = slot.pending_raw?;
            Some(PendingFinalizer {
                slot: slot_index,
                generation,
                raw,
            })
        }

        /// Pops the expected published front.
        ///
        /// One record read returns the snapshotted record and its successor
        /// identity. The successor record itself is not read: the pop moves the
        /// head cursor to the identity the old head stored. The expected value is
        /// the record the caller just read from `published_front`; the identity
        /// assertion is debug-only because those two calls are adjacent and no
        /// mutation can intervene.
        pub(super) fn pop_published_front(
            &mut self,
            slots: &mut [Slot],
            expected: PendingFinalizer,
        ) -> Option<PendingFinalizer> {
            if self.published == 0 {
                return None;
            }
            let (slot_index, generation) = self.head?;
            let slot = slots.get_mut(slot_index as usize)?;
            self.read();
            if slot.generation != generation
                || !slot.pending_finalizer
                || slot.pending_generation != generation
            {
                return None;
            }
            let raw = slot.pending_raw?;
            let record = PendingFinalizer {
                slot: slot_index,
                generation,
                raw,
            };
            let next = slot.pending_next;
            debug_assert_eq!(record, expected);
            slot.pending_finalizer = false;
            slot.pending_generation = 0;
            slot.pending_raw = None;
            slot.pending_next = None;
            self.slot_write(slot_index);
            self.header_write();
            self.transfer();
            self.published -= 1;
            self.len -= 1;
            self.head = next;
            if self.len == 0 {
                debug_assert!(next.is_none());
                self.tail = None;
            } else {
                debug_assert!(next.is_some());
            }
            Some(record)
        }

        /// Iterates stored records in queue order. Each yielded record is one read;
        /// the successor identity comes from the record just read.
        pub(super) fn iter<'a>(&'a self, slots: &'a [Slot]) -> PendingQueueIter<'a> {
            PendingQueueIter {
                queue: self,
                slots,
                next: self.head,
            }
        }

        /// One queued record read for the host-retained edge offer in Roots.
        ///
        /// The cursor's exact slot record is read once. `retained` is the exact
        /// live userdata identity if that record still names its own pending
        /// generation and its snapshotted raw handle still matches the slot's
        /// current token; `next` is the successor identity stored on the same
        /// record. A record whose generation no longer matches, or whose pending
        /// flag is gone, ends the offer cursor; a record whose raw handle is
        /// rebound stays in the queue and is skipped without ending it, which
        /// preserves the ordinary/parked mark's existing mis-binding behavior.
        pub(super) fn offer(
            &self,
            slots: &[Slot],
            cursor: PendingCursor,
        ) -> (Option<(u32, u32)>, Option<PendingCursor>) {
            let (slot_index, generation) = cursor;
            let Some(slot) = slots.get(slot_index as usize) else {
                return (None, None);
            };
            self.read();
            if slot.generation != generation
                || !slot.pending_finalizer
                || slot.pending_generation != generation
            {
                return (None, None);
            }
            let next = slot.pending_next;
            let exact = slot.kind == HandleKind::Userdata
                && !slot.finalizer_settled
                && slot.pending_raw.is_some_and(|raw| slot.token == Some(raw))
                && matches!(slot.state, SlotState::Live { .. });
            (exact.then_some((slot_index, generation)), next)
        }

        /// Makes every currently stored record consumable. This is one header
        /// write. Records appended afterwards stay unpublished until the next
        /// successful private publication.
        pub(super) fn publish_all(&mut self) {
            self.published = self.len;
            self.header_write();
        }

        /// Removes one exact record by identity (slot, generation, snapshotted
        /// raw). This is the test-only retirement path: it may walk stored
        /// records to find the predecessor, so it needs no production reverse
        /// link. A head removal reads the old head's successor identity and does
        /// not read the successor record. One record is read for every visited
        /// position; the removed record is one transfer.
        #[cfg(test)]
        pub(super) fn remove_exact(
            &mut self,
            slots: &mut [Slot],
            slot_index: u32,
            generation: u32,
            raw: u64,
        ) -> Option<PendingFinalizer> {
            let mut previous: Option<PendingCursor> = None;
            let mut cursor = self.head;
            let mut position = 0usize;
            while let Some((cursor_slot, cursor_generation)) = cursor {
                let record_slot = slots.get(cursor_slot as usize)?;
                self.read();
                if record_slot.generation != cursor_generation
                    || !record_slot.pending_finalizer
                    || record_slot.pending_generation != cursor_generation
                {
                    return None;
                }
                let record_raw = record_slot.pending_raw?;
                if cursor_slot == slot_index && cursor_generation == generation && record_raw == raw
                {
                    let next = record_slot.pending_next;
                    match previous {
                        Some((previous_slot, previous_generation)) => {
                            let predecessor = &mut slots[previous_slot as usize];
                            debug_assert_eq!(predecessor.generation, previous_generation);
                            debug_assert!(predecessor.pending_finalizer);
                            debug_assert_eq!(
                                predecessor.pending_next,
                                Some((cursor_slot, cursor_generation))
                            );
                            predecessor.pending_next = next;
                            self.slot_write(previous_slot);
                        }
                        None => {
                            self.head = next;
                        }
                    }
                    if self.tail == Some((cursor_slot, cursor_generation)) {
                        self.tail = previous;
                    }
                    if position < self.published {
                        self.published -= 1;
                    }
                    self.len -= 1;
                    let removed = &mut slots[cursor_slot as usize];
                    removed.pending_finalizer = false;
                    removed.pending_generation = 0;
                    removed.pending_raw = None;
                    removed.pending_next = None;
                    self.slot_write(cursor_slot);
                    self.header_write();
                    self.transfer();
                    return Some(PendingFinalizer {
                        slot: cursor_slot,
                        generation: cursor_generation,
                        raw,
                    });
                }
                previous = Some((cursor_slot, cursor_generation));
                cursor = record_slot.pending_next;
                position += 1;
            }
            None
        }

        /// Removes and returns every record appended after `base`.
        ///
        /// The old tail's successor names the first new record, so the walk starts
        /// at the new segment and never traverses the older segment. The old tail
        /// is the only boundary record read (through its own successor field).
        /// The header is restored to `base`, and the published prefix is clamped
        /// to it. A checkpoint at or beyond the current length is a no-op.
        pub(super) fn discard_from_checkpoint(
            &mut self,
            slots: &mut [Slot],
            base: PendingCheckpoint,
        ) -> Vec<PendingFinalizer> {
            let mut discarded = Vec::new();
            if base.len >= self.len {
                return discarded;
            }
            let first = match base.tail {
                Some((tail_slot, tail_generation)) => {
                    let tail = slots
                        .get_mut(tail_slot as usize)
                        .expect("checkpoint tail slot");
                    debug_assert_eq!(tail.generation, tail_generation);
                    debug_assert_eq!(tail.pending_generation, tail_generation);
                    debug_assert!(tail.pending_finalizer);
                    let first = tail.pending_next;
                    if first.is_none() {
                        debug_assert!(false, "a non-empty new segment has a first record");
                        return discarded;
                    }
                    tail.pending_next = None;
                    self.slot_write(tail_slot);
                    first
                }
                None => {
                    debug_assert_eq!(base.len, 0);
                    self.head
                }
            };
            let Some(mut cursor) = first else {
                debug_assert!(false, "a non-empty new segment has a first record");
                return discarded;
            };
            loop {
                let (slot_index, generation) = cursor;
                let Some(record_slot) = slots.get_mut(slot_index as usize) else {
                    break;
                };
                self.read();
                if record_slot.generation != generation
                    || !record_slot.pending_finalizer
                    || record_slot.pending_generation != generation
                {
                    break;
                }
                let Some(raw) = record_slot.pending_raw else {
                    break;
                };
                let next = record_slot.pending_next;
                if record_slot.token == Some(raw) {
                    record_slot.pending_finalizer = false;
                }
                record_slot.pending_generation = 0;
                record_slot.pending_raw = None;
                record_slot.pending_next = None;
                self.slot_write(slot_index);
                discarded.push(PendingFinalizer {
                    slot: slot_index,
                    generation,
                    raw,
                });
                self.transfer();
                match next {
                    Some(next) => cursor = next,
                    None => break,
                }
            }
            self.len = base.len;
            self.tail = base.tail;
            self.published = self.published.min(base.len);
            if base.len == 0 {
                self.head = None;
            }
            self.header_write();
            discarded
        }

        /// Test-only counts of reads, slot writes, header writes, and transfers
        /// since construction. This does not clear them and reads no record.
        #[cfg(test)]
        pub(super) fn counts(&self) -> (u64, u64, u64, u64) {
            (
                self.reads.get(),
                self.slot_writes.get(),
                self.header_writes.get(),
                self.transfers.get(),
            )
        }

        /// Returns the reads since the previous take and clears the count.
        #[cfg(test)]
        pub(super) fn take_reads(&mut self) -> u64 {
            self.reads.replace(0)
        }

        /// Returns the slot writes since the previous take and clears the count.
        #[cfg(test)]
        pub(super) fn take_slot_writes(&mut self) -> u64 {
            self.slot_writes.replace(0)
        }

        /// Returns the header writes since the previous take and clears the count.
        #[cfg(test)]
        pub(super) fn take_header_writes(&mut self) -> u64 {
            self.header_writes.replace(0)
        }

        /// Returns the transferred records since the previous take and clears it.
        #[cfg(test)]
        pub(super) fn take_transfers(&mut self) -> u64 {
            self.transfers.replace(0)
        }

        /// Returns the actual slot indices written since the previous take.
        #[cfg(test)]
        pub(super) fn take_write_trace(&mut self) -> Vec<u32> {
            std::mem::take(&mut *self.write_trace.borrow_mut())
        }

        #[cfg(test)]
        fn read(&self) {
            self.reads.set(self.reads.get() + 1);
        }

        #[cfg(test)]
        fn slot_write(&self, slot: u32) {
            self.slot_writes.set(self.slot_writes.get() + 1);
            self.write_trace.borrow_mut().push(slot);
        }

        #[cfg(test)]
        fn header_write(&self) {
            self.header_writes.set(self.header_writes.get() + 1);
        }

        #[cfg(test)]
        fn transfer(&self) {
            self.transfers.set(self.transfers.get() + 1);
        }

        #[cfg(not(test))]
        fn read(&self) {}

        #[cfg(not(test))]
        fn slot_write(&self, _slot: u32) {}

        #[cfg(not(test))]
        fn header_write(&self) {}

        #[cfg(not(test))]
        fn transfer(&self) {}
    }

    /// Counted iterator over the slot-linked queue. It yields owned records, so
    /// the caller never reaches the slot link fields directly.
    pub(super) struct PendingQueueIter<'a> {
        queue: &'a PendingQueue,
        slots: &'a [Slot],
        next: Option<PendingCursor>,
    }

    impl Iterator for PendingQueueIter<'_> {
        type Item = PendingFinalizer;

        fn next(&mut self) -> Option<Self::Item> {
            let (slot_index, generation) = self.next?;
            let slot = self.slots.get(slot_index as usize)?;
            self.queue.read();
            if slot.generation != generation
                || !slot.pending_finalizer
                || slot.pending_generation != generation
            {
                self.next = None;
                return None;
            }
            let raw = slot.pending_raw?;
            self.next = slot.pending_next;
            Some(PendingFinalizer {
                slot: slot_index,
                generation,
                raw,
            })
        }
    }
}
use pending_queue::{PendingCheckpoint, PendingCursor, PendingQueue};

/// One userdata that passed the slot-local selection checks and whose
/// metatable's raw `__gc` field still has to be resolved by a metered walk.
/// It carries no value and grants no write by itself.
#[derive(Clone, Copy, Debug)]
pub(super) struct PendingCandidate {
    pub(super) slot: u32,
    pub(super) generation: u32,
    pub(super) metatable_slot: u32,
    pub(super) metatable_generation: u32,
}

/// One typed-issuer userdata reservation, keyed by its exact slot and
/// generation. `raw` is the registered Core handle that a published binding
/// does not yet own.
#[derive(Clone, Copy, Debug)]
struct PendingUserdata {
    slot: u32,
    generation: u32,
    raw: Option<u64>,
}

/// Positive finite integer key that can sit in a 1-based prefix.
///
/// `cap` is the edge quota. A contiguous prefix cannot outgrow the owner's
/// degree, and that degree cannot exceed the quota, so a larger key cannot
/// change the border. The caller therefore does not size marks by the key.
fn sequence_index(key: &EdgeKey, cap: u32) -> Option<u32> {
    let EdgeKey::Number(bits) = key else {
        return None;
    };
    let number = f64::from_bits(*bits);
    if !number.is_finite() || number < 1.0 || number.trunc() != number {
        return None;
    }
    if number > f64::from(cap) {
        return None;
    }
    Some(number as u32)
}

/// Where a publish-only sweep stopped. A completion means neither a dead slot
/// nor a retained pending finalizer was published. `Published` has rewritten
/// weak edges and has not released.
pub(super) enum PublishHalt {
    Completed(CollectReport),
    Published { heads: u64, edges: u64 },
}

/// Host-facing result of spending budget on a saved sweep tail.
pub(super) enum TailResume {
    Denied,
    Paused,
    Completed(CollectReport),
}

/// Classification of one located named record. Not a heap error.
enum PublishedName {
    Gap,
    Internal,
    Scalar,
    Table(u32, u32),
}

impl LuaHeap {
    /// Reserved direct field id for `__mode`; ordinary field ids start at 1.
    pub const MODE_FIELD: u32 = 0;

    /// Creates an empty heap. Slot zero is ordinary storage; handles start at
    /// generation 1 so generation 0 never denotes a live node.
    pub fn new(
        limits: HeapLimits,
        #[cfg(not(test))] authorization: super::construction::Authorization,
    ) -> Self {
        Self {
            #[cfg(not(test))]
            _authorization: authorization,
            domain: NEXT_DOMAIN.fetch_add(1, Ordering::Relaxed),
            limits,
            slots: Vec::new(),
            bound_slots: BTreeSet::new(),
            free_list: Vec::new(),
            edge_slots: Vec::new(),
            edge_free_head: None,
            occupied_edges: 0,
            live_edge_count: 0,
            metatable_edges: 0,
            roots: Vec::new(),
            frames: Vec::new(),
            next_frame_generation: 1,
            collections: 0,
            last_marked: 0,
            peak_nodes: 0,
            peak_roots: 0,
            peak_edges: 0,
            scan: ScanMeter::default(),
            release_return_count: 0,
            safepoint_committed: 0,
            mark: None,
            mark_cleanup: None,
            module_cache: None,
            rescan_epoch: 0,
            close_publish: None,
            sweep_tail: None,
            scheduler: SchedulerState::fresh(),
            scheduler_finalizer_saved: None,
            scheduler_released_bytes: 0,
            scheduler_cycle_open: false,
            scheduler_charged_work: 0,
            payload_bytes: 0,
            pending_userdata: None,
            pending_finalizers: PendingQueue::default(),
            live_userdata_head: None,
            live_userdata_tail: None,
            settlement_head: None,
            #[cfg(test)]
            settlement_journal_len: 0,
            #[cfg(test)]
            rollback_owner_visits: 0,
            #[cfg(test)]
            selection_slot_trace: std::cell::RefCell::new(Vec::new()),
            #[cfg(test)]
            pending_gc_edge_trace: std::cell::RefCell::new(Vec::new()),
            #[cfg(test)]
            pending_live_trace: LiveTrace::new(),
            #[cfg(test)]
            pending_offer_trace: LiveTrace::new(),
            #[cfg(test)]
            owner_verification_trace: std::cell::RefCell::new(Vec::new()),
            #[cfg(test)]
            settlement_journal_trace: std::cell::RefCell::new(Vec::new()),
            #[cfg(test)]
            skip_pending_finalizer_metatable: false,
            #[cfg(test)]
            reclaim_pending_slot: None,
            #[cfg(test)]
            admitted_guest_callables: Vec::new(),
        }
    }

    /// Returns the counts since the previous take and clears them.
    /// Does not collect, and does not record this read as collection work.
    ///
    /// The pending-queue read count is folded in from the queue's own access
    /// boundary. There is no separate call-site accounting: a scan that reads
    /// stored records is visible here even when it was added later.
    pub fn take_scan_meter(&mut self) -> ScanMeter {
        let meter = self.scan;
        #[cfg(test)]
        let meter = {
            let mut meter = meter;
            meter.pending_release_queue_reads += self.pending_finalizers.take_reads();
            meter.pending_queue_storage_moves += self.pending_finalizers.take_transfers();
            meter.pending_queue_slot_writes += self.pending_finalizers.take_slot_writes();
            meter.pending_queue_header_writes += self.pending_finalizers.take_header_writes();
            meter
        };
        self.scan = ScanMeter::default();
        meter
    }

    /// Reserves a live, unrooted table. Failure leaves occupancy unchanged.
    pub fn alloc(&mut self) -> Result<TableRef, HeapError> {
        let (index, generation) = self.alloc_slot(HandleKind::Table)?;
        Ok(TableRef::table(self.domain, index, generation))
    }

    pub(crate) fn alloc_table_production(&mut self) -> Result<TableRef, HeapError> {
        let (index, generation) = self.alloc_slot_production(HandleKind::Table)?;
        Ok(TableRef::table(self.domain, index, generation))
    }

    /// Reserves a live, unrooted closure. It uses the same node cap as a table.
    /// It has no guest carrier and no resource token.
    pub fn alloc_closure(&mut self) -> Result<ClosureRef, HeapError> {
        let (index, generation) = self.alloc_slot(HandleKind::Closure)?;
        Ok(ClosureRef::closure(self.domain, index, generation))
    }

    /// Reserves a live, unrooted closure, also admitting late unmarked
    /// allocation over an ordinary parked sweep tail.
    pub(crate) fn alloc_closure_production(&mut self) -> Result<ClosureRef, HeapError> {
        let (index, generation) = self.alloc_slot_production(HandleKind::Closure)?;
        Ok(ClosureRef::closure(self.domain, index, generation))
    }

    /// Reserves a live, unrooted cell. It uses the same node cap as a table.
    /// It has no guest carrier and no resource token.
    pub fn alloc_upvalue(&mut self) -> Result<UpvalueRef, HeapError> {
        let (index, generation) = self.alloc_slot(HandleKind::Upvalue)?;
        Ok(UpvalueRef::upvalue(self.domain, index, generation))
    }

    /// Reserves a live, unrooted cell, also admitting late unmarked
    /// allocation over an ordinary parked sweep tail.
    pub(crate) fn alloc_upvalue_production(&mut self) -> Result<UpvalueRef, HeapError> {
        let (index, generation) = self.alloc_slot_production(HandleKind::Upvalue)?;
        Ok(UpvalueRef::upvalue(self.domain, index, generation))
    }

    fn alloc_slot_production(&mut self, kind: HandleKind) -> Result<(u32, u32), HeapError> {
        if self.close_publish.is_some() {
            let placed = if !self.free_list.is_empty() {
                self.take_free_slot(kind)?
            } else {
                if self.slots.len() >= self.limits.nodes as usize {
                    return Err(HeapError::NodeCapacity);
                }
                if self.limits.max_generation == 0 {
                    return Err(HeapError::GenerationExhausted);
                }
                self.grow_slot(kind)?
            };
            self.slots[placed.0 as usize].state = SlotState::Live { marked: true };
            if let Some(cp) = self.close_publish.as_mut() {
                cp.note_late_alloc(placed.0, kind, placed.1);
            }
            return Ok(placed);
        }
        if self.sweep_tail_origin() == Some(TailOrigin::Ordinary) {
            let placed = if !self.free_list.is_empty() {
                self.ensure_published_tail()?;
                self.take_free_slot(kind)?
            } else {
                if self.slots.len() >= self.limits.nodes as usize {
                    return Err(HeapError::NodeCapacity);
                }
                if self.limits.max_generation == 0 {
                    return Err(HeapError::GenerationExhausted);
                }
                self.ensure_published_tail()?;
                self.grow_slot(kind)?
            };
            self.sweep_tail
                .as_mut()
                .expect("published tail accepted late slot")
                .note_late();
            return Ok(placed);
        }
        self.alloc_slot(kind)
    }

    /// Rebuilds a cell handle for this heap. A stale generation is not a cell.
    pub fn open_upvalue(&self, slot: u32, generation: u32) -> Result<UpvalueRef, HeapError> {
        let cell = UpvalueRef::upvalue(self.domain, slot, generation);
        self.require_upvalue(cell)?;
        Ok(cell)
    }

    pub(crate) fn check_capture_idle(&self) -> Result<(), HeapError> {
        self.deny_unbarriered()?;
        if self.has_mark_cleanup() {
            return Err(HeapError::MarkDenied);
        }
        if self.current_frame().is_some() {
            return Err(HeapError::StaleFrame);
        }
        Ok(())
    }

    pub(crate) fn check_table_field_idle(&self) -> Result<(), HeapError> {
        self.check_capture_idle()?;
        if self.pending_finalizer_count() != 0 {
            return Err(HeapError::SweepDenied);
        }
        Ok(())
    }

    pub(crate) fn alloc_closed_number_capture(
        &mut self,
        callable: Arc<CallableValue>,
        initial: f64,
    ) -> Result<(ClosureRef, UpvalueRef), HeapError> {
        self.check_table_field_idle()?;
        let grow = 2usize.saturating_sub(self.free_list.len());
        if self
            .slots
            .len()
            .checked_add(grow)
            .is_none_or(|n| n > self.limits.nodes as usize)
        {
            return Err(HeapError::NodeCapacity);
        }
        if grow != 0 && self.limits.max_generation == 0 {
            return Err(HeapError::GenerationExhausted);
        }
        let mut free = self.free_list.iter().rev();
        let first = free.next();
        let second = free.next();
        if (first.is_some() && first == second)
            || first.into_iter().chain(second).any(|&index| {
                !self.slots.get(index as usize).is_some_and(|slot| {
                    matches!(slot.state, SlotState::Free)
                        && slot.generation != 0
                        && slot.generation <= self.limits.max_generation
                })
            })
        {
            return Err(HeapError::StaleHandle);
        }
        // Occupied includes cursor gaps; publication must not reclaim them.
        if self
            .occupied_edges
            .checked_add(2)
            .is_none_or(|n| n > self.limits.edges)
        {
            return Err(HeapError::EdgeCapacity);
        }
        let closure = self.alloc_closure().expect("preflight closure slot");
        let cell = self.alloc_upvalue().expect("preflight upvalue slot");
        self.slots[closure.slot() as usize].carrier = Some(SlotCarrier::Callable(callable));
        self.insert_edge_with_room(
            closure.slot(),
            EdgeKey::Field(UPVALUE_EDGE),
            EdgeValue::Upvalue {
                slot: cell.slot(),
                generation: cell.generation(),
            },
        );
        self.insert_edge_with_room(
            cell.slot(),
            EdgeKey::Field(CURRENT_EDGE),
            EdgeValue::Scalar(Value::Float(initial)),
        );
        Ok((closure, cell))
    }

    pub(crate) fn prepare_number_capture_write(
        &self,
        closure: ClosureRef,
        cell: UpvalueRef,
        expected: f64,
    ) -> Result<PreparedNumberCaptureWrite, HeapError> {
        if self.upvalue_of(closure)? != cell {
            return Err(HeapError::StaleHandle);
        }
        self.check_table_field_idle()?;
        let slot = &self.slots[cell.slot() as usize];
        let index = slot
            .edge_head
            .filter(|i| Some(*i) == slot.edge_tail)
            .ok_or(HeapError::StaleHandle)?;
        let edge = self.edge_slots[index as usize]
            .edge
            .as_ref()
            .ok_or(HeapError::StaleHandle)?;
        if edge.key != EdgeKey::Field(CURRENT_EDGE) {
            return Err(HeapError::StaleHandle);
        }
        let EdgeValue::Scalar(Value::Float(old)) = edge.value else {
            return Err(HeapError::WrongKind);
        };
        if old.to_bits() != expected.to_bits() {
            return Err(HeapError::StaleHandle);
        }
        Ok(PreparedNumberCaptureWrite { index, cell })
    }

    pub(crate) fn apply_number_capture_write(
        &mut self,
        prepared: PreparedNumberCaptureWrite,
        value: f64,
    ) {
        self.replace_edge_value(
            prepared.cell.slot(),
            prepared.index,
            EdgeValue::Scalar(Value::Float(value)),
        );
    }

    pub(crate) fn install_table_field_callable(
        &mut self,
        owner: TableRef,
        captured: TableRef,
        callable: Arc<CallableValue>,
    ) -> Result<(ClosureRef, UpvalueRef), HeapError> {
        self.check_table_field_idle()?;
        self.require_live(owner)?;
        self.require_live(captured)?;
        if owner == captured
            || self.metatable(owner)?.is_some()
            || self.slots[owner.slot() as usize].edge_head.is_some()
        {
            return Err(HeapError::WrongKind);
        }
        let grow = 2usize.saturating_sub(self.free_list.len());
        if self
            .slots
            .len()
            .checked_add(grow)
            .is_none_or(|n| n > self.limits.nodes as usize)
        {
            return Err(HeapError::NodeCapacity);
        }
        if grow != 0 && self.limits.max_generation == 0 {
            return Err(HeapError::GenerationExhausted);
        }
        if self.free_list.iter().rev().take(2).any(|&i| {
            !matches!(
                self.slots.get(i as usize).map(|s| &s.state),
                Some(SlotState::Free)
            )
        }) {
            return Err(HeapError::StaleHandle);
        }
        if self
            .occupied_edges
            .checked_add(3)
            .is_none_or(|n| n > self.limits.edges)
        {
            return Err(HeapError::EdgeCapacity);
        }
        let key = EdgeKey::named("run");
        // From here the preflight guarantees both nodes and all three vacant
        // edges. No mark is active: no barrier runs at publication. During
        // marking, table values obey weak-value mode; cell edges remain strong.
        let closure = self.alloc_closure().expect("preflight closure slot");
        let cell = self.alloc_upvalue().expect("preflight upvalue slot");
        self.slots[closure.slot() as usize].carrier = Some(SlotCarrier::Callable(callable));
        self.insert_edge_with_room(
            closure.slot(),
            EdgeKey::Field(UPVALUE_EDGE),
            EdgeValue::Upvalue {
                slot: cell.slot(),
                generation: cell.generation(),
            },
        );
        self.insert_edge_with_room(
            cell.slot(),
            EdgeKey::Field(CURRENT_EDGE),
            EdgeValue::Table {
                slot: captured.slot(),
                generation: captured.generation(),
            },
        );
        self.insert_edge_with_room(
            owner.slot(),
            key,
            EdgeValue::Closure {
                slot: closure.slot(),
                generation: closure.generation(),
            },
        );
        Ok((closure, cell))
    }

    pub(crate) fn install_nested_table_field_chain(
        &mut self,
        owner: TableRef,
        captured: TableRef,
        callable: Arc<CallableValue>,
    ) -> Result<(ClosureRef, UpvalueRef), HeapError> {
        self.check_table_field_idle()?;
        self.require_live(owner)?;
        self.require_live(captured)?;
        let outer_key = EdgeKey::named("inner");
        let inner_key = EdgeKey::named("run");
        let inner_slot = &self.slots[captured.slot() as usize];
        if owner == captured
            || self.metatable(owner)?.is_some()
            || self.metatable(captured)?.is_some()
            || self.slots[owner.slot() as usize].edge_head.is_some()
            || self.stored_from(owner.slot(), &outer_key).is_some()
            || self.stored_from(captured.slot(), &inner_key).is_some()
            || inner_slot.edge_head != inner_slot.edge_tail
            || !matches!(self.stored_from(captured.slot(), &EdgeKey::number(1.0)),
                         Some(EdgeValue::Scalar(Value::Float(value))) if *value == 42.0)
        {
            return Err(HeapError::WrongKind);
        }
        let grow = 2usize.saturating_sub(self.free_list.len());
        if self
            .slots
            .len()
            .checked_add(grow)
            .is_none_or(|n| n > self.limits.nodes as usize)
        {
            return Err(HeapError::NodeCapacity);
        }
        if grow != 0 && self.limits.max_generation == 0 {
            return Err(HeapError::GenerationExhausted);
        }
        if self.free_list.iter().rev().take(2).any(|&i| {
            !matches!(
                self.slots.get(i as usize).map(|s| &s.state),
                Some(SlotState::Free)
            )
        }) {
            return Err(HeapError::StaleHandle);
        }
        if self
            .occupied_edges
            .checked_add(4)
            .is_none_or(|n| n > self.limits.edges)
        {
            return Err(HeapError::EdgeCapacity);
        }
        // Commit exclusively through vacant-edge inserts. Occupied slots
        // include cursor gaps belonging to other owners; none is reclaimed.
        let closure = self.alloc_closure().expect("preflight closure slot");
        let cell = self.alloc_upvalue().expect("preflight upvalue slot");
        self.slots[closure.slot() as usize].carrier = Some(SlotCarrier::Callable(callable));
        self.insert_edge_with_room(
            closure.slot(),
            EdgeKey::Field(UPVALUE_EDGE),
            EdgeValue::Upvalue {
                slot: cell.slot(),
                generation: cell.generation(),
            },
        );
        self.insert_edge_with_room(
            cell.slot(),
            EdgeKey::Field(CURRENT_EDGE),
            EdgeValue::Table {
                slot: captured.slot(),
                generation: captured.generation(),
            },
        );
        self.insert_edge_with_room(
            captured.slot(),
            inner_key,
            EdgeValue::Closure {
                slot: closure.slot(),
                generation: closure.generation(),
            },
        );
        self.insert_edge_with_room(
            owner.slot(),
            outer_key,
            EdgeValue::Table {
                slot: captured.slot(),
                generation: captured.generation(),
            },
        );
        Ok((closure, cell))
    }

    pub(crate) fn read_nested_chain_inner(
        &self,
        outer: TableRef,
        key: &str,
    ) -> Result<TableRef, HeapError> {
        let Some(value) = self.read_edge(outer, |stored| stored.matches_name(key))? else {
            return Err(HeapError::StaleHandle);
        };
        let EdgeValue::Table { slot, generation } = value else {
            return Err(HeapError::WrongKind);
        };
        let inner = TableRef::table(self.domain, *slot, *generation);
        self.require_live(inner)?;
        Ok(inner)
    }

    pub(crate) fn read_nested_chain_callable(
        &self,
        inner: TableRef,
        key: &str,
    ) -> Result<(ClosureRef, Arc<CallableValue>), HeapError> {
        self.require_live(inner)?;
        let Some(value) = self.stored_from(inner.slot(), &EdgeKey::named(key)) else {
            return Err(HeapError::StaleHandle);
        };
        let EdgeValue::Closure { slot, generation } = value else {
            return Err(HeapError::WrongKind);
        };
        let closure = ClosureRef::closure(self.domain, *slot, *generation);
        Ok((closure, self.closure_callable(closure)?))
    }

    pub(crate) fn read_table_field_callable(
        &self,
        owner: TableRef,
        key: &str,
    ) -> Result<(ClosureRef, Arc<CallableValue>), HeapError> {
        self.require_live(owner)?;
        let Some(value) = self.stored_from(owner.slot(), &EdgeKey::named(key)) else {
            return Err(HeapError::StaleHandle);
        };
        let EdgeValue::Closure { slot, generation } = value else {
            return Err(HeapError::WrongKind);
        };
        let closure = ClosureRef::closure(self.domain, *slot, *generation);
        Ok((closure, self.closure_callable(closure)?))
    }

    /// All recoverable checks precede allocation. Each of the three fresh
    /// owners has an empty edge chain and no access to another owner's gap.
    pub(crate) fn alloc_shared_table_capture(
        &mut self,
        table: TableRef,
    ) -> Result<([ClosureRef; 2], UpvalueRef), HeapError> {
        self.check_capture_idle()?;
        self.require_live(table)?;
        self.check_root_frame(3)?;
        let grow = 3usize.saturating_sub(self.free_list.len());
        if self
            .slots
            .len()
            .checked_add(grow)
            .is_none_or(|n| n > self.limits.nodes as usize)
        {
            return Err(HeapError::NodeCapacity);
        }
        if grow != 0 && self.limits.max_generation == 0 {
            return Err(HeapError::GenerationExhausted);
        }
        if self.free_list.iter().rev().take(3).any(|&i| {
            !matches!(
                self.slots.get(i as usize).map(|s| &s.state),
                Some(SlotState::Free)
            )
        }) {
            return Err(HeapError::StaleHandle);
        }
        if self
            .occupied_edges
            .checked_add(3)
            .is_none_or(|n| n > self.limits.edges)
        {
            return Err(HeapError::EdgeCapacity);
        }
        let closures =
            std::array::from_fn(|_| self.alloc_closure().expect("preflight closure slot"));
        let cell = self.alloc_upvalue().expect("preflight upvalue slot");
        for closure in closures {
            self.write_from_open(
                closure.slot(),
                EdgeKey::Field(UPVALUE_EDGE),
                EdgeValue::Upvalue {
                    slot: cell.slot(),
                    generation: cell.generation(),
                },
            )
            .expect("preflight closure edge");
        }
        self.write_from_open(
            cell.slot(),
            EdgeKey::Field(CURRENT_EDGE),
            EdgeValue::Table {
                slot: table.slot(),
                generation: table.generation(),
            },
        )
        .expect("preflight current edge");
        Ok((closures, cell))
    }

    pub(crate) fn check_shared_write_window(&self) -> Result<(), HeapError> {
        self.ensure_sweep_open()?;
        if self.has_mark_cleanup()
            || self
                .mark
                .as_ref()
                .is_some_and(|mark| !mark.write_barriers_open())
        {
            return Err(HeapError::MarkDenied);
        }
        Ok(())
    }

    pub(crate) fn prepare_shared_replacement(
        &self,
        cell: UpvalueRef,
        old: TableRef,
        new: TableRef,
    ) -> Result<SharedReplacement, HeapError> {
        self.check_shared_write_window()?;
        self.require_upvalue(cell)?;
        self.require_live(old)?;
        self.require_live(new)?;
        let slot = &self.slots[cell.slot() as usize];
        let index = slot
            .edge_head
            .filter(|i| Some(*i) == slot.edge_tail)
            .ok_or(HeapError::StaleHandle)?;
        let edge = self.edge_slots[index as usize]
            .edge
            .as_ref()
            .ok_or(HeapError::StaleHandle)?;
        if edge.key != EdgeKey::Field(CURRENT_EDGE)
            || !matches!(edge.value, EdgeValue::Table { slot, generation }
                if (slot, generation) == (old.slot(), old.generation()))
        {
            return Err(HeapError::StaleHandle);
        }
        Ok(SharedReplacement { index, cell, new })
    }

    /// Core's synchronous local store cannot change the prepared edge. Both
    /// values are strong table references with identical edge accounting.
    pub(crate) fn apply_shared_replacement(&mut self, prepared: SharedReplacement, barrier: bool) {
        let SharedReplacement { index, cell, new } = prepared;
        self.edge_slots[index as usize]
            .edge
            .as_mut()
            .expect("prepared current edge")
            .value = EdgeValue::Table {
            slot: new.slot(),
            generation: new.generation(),
        };
        if barrier {
            self.barrier_strong_closed_cell(
                cell.slot(),
                cell.generation(),
                new.slot(),
                new.generation(),
                mark::ClosedCellTarget::Table,
            );
        }
    }

    pub(super) fn enter_shared_roots(
        &mut self,
        tables: &[TableRef],
        closures: &[ClosureRef],
    ) -> Result<RootFrameId, HeapError> {
        self.check_capture_idle()?;
        for &table in tables {
            self.require_live(table)?;
        }
        for &closure in closures {
            self.require_closure(closure)?;
        }
        let width = u32::try_from(tables.len().saturating_add(closures.len()))
            .map_err(|_| HeapError::RootCapacity)?;
        let frame = self.enter_roots(width)?;
        let write = (|| {
            for (i, &table) in tables.iter().enumerate() {
                self.write_root(frame, i as u32, table)?;
            }
            for (i, &closure) in closures.iter().enumerate() {
                self.write_closure_root(frame, (tables.len() + i) as u32, closure)?;
            }
            Ok(())
        })();
        if let Err(err) = write {
            self.leave_roots(frame)?;
            return Err(err);
        }
        Ok(frame)
    }

    /// Publish neither node until both strong edges can be installed without
    /// borrowing space from another owner's cursor gap.
    pub(crate) fn alloc_closed_table_capture(
        &mut self,
        table: TableRef,
    ) -> Result<(ClosureRef, UpvalueRef), HeapError> {
        self.check_capture_idle()?;
        self.require_live(table)?;
        self.check_root_frame(2)?;
        let grow = 2usize.saturating_sub(self.free_list.len());
        if self.slots.len() + grow > self.limits.nodes as usize {
            return Err(HeapError::NodeCapacity);
        }
        if grow != 0 && self.limits.max_generation == 0 {
            return Err(HeapError::GenerationExhausted);
        }
        if self
            .occupied_edges
            .checked_add(2)
            .is_none_or(|n| n > self.limits.edges)
        {
            return Err(HeapError::EdgeCapacity);
        }
        let closure = self.alloc_closure()?;
        let cell = match self.alloc_upvalue() {
            Ok(cell) => cell,
            Err(err) => {
                self.release_slot(closure.slot());
                return Err(err);
            }
        };
        let closed = EdgeKey::Field(UPVALUE_EDGE);
        let write = self
            .write_from(
                closure.slot(),
                closed.clone(),
                EdgeValue::Upvalue {
                    slot: cell.slot(),
                    generation: cell.generation(),
                },
            )
            .and_then(|()| self.write_upvalue(cell, table));
        if let Err(err) = write {
            self.clear_upvalue(cell)?;
            self.unlink_key(closure.slot(), &closed)?;
            self.release_slot(cell.slot());
            self.release_slot(closure.slot());
            return Err(err);
        }
        Ok((closure, cell))
    }

    pub(super) fn enter_capture_roots(
        &mut self,
        closure: ClosureRef,
        keep: TableRef,
        include_closure: bool,
    ) -> Result<RootFrameId, HeapError> {
        self.check_capture_idle()?;
        self.require_closure(closure)?;
        self.require_live(keep)?;
        let frame = self.enter_roots(2)?;
        let write = (|| {
            if include_closure {
                self.write_closure_root(frame, 0, closure)?;
            }
            self.write_root(frame, 1, keep)
        })();
        if let Err(err) = write {
            self.leave_roots(frame)?;
            return Err(err);
        }
        Ok(frame)
    }

    #[cfg(test)]
    pub(crate) fn unlink_closed_capture_edge(
        &mut self,
        closure: ClosureRef,
    ) -> Result<(), HeapError> {
        self.require_closure(closure)?;
        self.unlink_key(closure.slot(), &EdgeKey::Field(UPVALUE_EDGE))
    }

    /// Reserves a live, unrooted bare userdata. It uses the same node cap as a
    /// table. It has no guest carrier, finalizer, or resource token.
    ///
    /// A paused mark and a published tail are refused before a free slot is
    /// taken or a new slot is grown. `alloc_slot` alone does not see a paused
    /// gray mark. A full node vector still reports capacity and does not write.
    pub fn alloc_userdata(&mut self) -> Result<UserdataRef, HeapError> {
        if !self.free_list.is_empty() {
            self.deny_unbarriered()?;
        } else if self.slots.len() >= self.limits.nodes as usize {
            return Err(HeapError::NodeCapacity);
        } else if self.limits.max_generation == 0 {
            return Err(HeapError::GenerationExhausted);
        } else {
            self.deny_unbarriered()?;
        }
        let (index, generation) = self.alloc_slot(HandleKind::Userdata)?;
        self.link_live_userdata_head(index, generation);
        Ok(UserdataRef::userdata(self.domain, index, generation))
    }

    pub(crate) fn alloc_userdata_production(&mut self) -> Result<UserdataRef, HeapError> {
        let (index, generation) = self.alloc_slot_production(HandleKind::Userdata)?;
        self.link_live_userdata_head(index, generation);
        Ok(UserdataRef::userdata(self.domain, index, generation))
    }

    fn alloc_slot(&mut self, kind: HandleKind) -> Result<(u32, u32), HeapError> {
        if !self.free_list.is_empty() {
            self.ensure_sweep_open()?;
            return self.take_free_slot(kind);
        }
        if self.slots.len() >= self.limits.nodes as usize {
            return Err(HeapError::NodeCapacity);
        }
        if self.limits.max_generation == 0 {
            return Err(HeapError::GenerationExhausted);
        }
        self.ensure_sweep_open()?;
        self.grow_slot(kind)
    }

    fn take_free_slot(&mut self, kind: HandleKind) -> Result<(u32, u32), HeapError> {
        let index = self.free_list.pop().expect("free list was not empty");
        let slot = &mut self.slots[index as usize];
        if !matches!(slot.state, SlotState::Free) {
            return Err(HeapError::StaleHandle);
        }
        slot.kind = kind;
        slot.state = SlotState::Live { marked: false };
        slot.carrier = None;
        slot.metatable = None;
        slot.pending_finalizer = false;
        slot.pending_next = None;
        slot.pending_raw = None;
        slot.pending_generation = 0;
        slot.finalizer_settled = false;
        slot.live_userdata_prev = None;
        slot.live_userdata_next = None;
        slot.live_userdata_linked = false;
        slot.settlement_next = None;
        slot.settlement_generation = 0;
        slot.pending_gc_generation = 0;
        slot.pending_gc_round = 0;
        slot.pending_gc_non_nil = false;
        slot.edge_head = None;
        slot.edge_tail = None;
        slot.mode_edge = None;
        slot.mode_epoch = 0;
        slot.mode_generation = 0;
        slot.mode_round = 0;
        slot.mode_weak = WeakMode::default();
        slot.mode_checked_generation = 0;
        slot.mode_checked_round = 0;
        slot.mode_checked_epoch = 0;
        slot.close_publish_mt_round = 0;
        slot.close_publish_mt = None;
        slot.late_mode_epoch = 0;
        slot.late_mode_prev = None;
        slot.late_mode_next = None;
        slot.late_owner_epoch = 0;
        slot.late_owner_old = None;
        slot.late_owner_old_mode = None;
        slot.late_owner_new = None;
        slot.late_owner_prev = None;
        slot.late_owner_next = None;
        slot.discover_generation = 0;
        slot.discover_batch = 0;
        slot.discover_round = 0;
        slot.discover_old_mode = WeakMode::default();
        slot.rescan_epoch = 0;
        slot.rescan_queued = false;
        slot.rescan_prev = None;
        slot.rescan_next = None;
        slot.late_target_epoch = 0;
        slot.late_target_prev = None;
        slot.late_target_next = None;
        slot.gray_epoch = 0;
        slot.gray_generation = 0;
        slot.gray_prev = None;
        slot.gray_next = None;
        let generation = slot.generation;
        // The release boundary already dropped this index; clearing through
        // the single entry point keeps a reused free slot from ever looking
        // bound even if a future reset adds a token field write.
        self.clear_slot_token(index);
        Ok((index, generation))
    }

    fn grow_slot(&mut self, kind: HandleKind) -> Result<(u32, u32), HeapError> {
        let index = u32::try_from(self.slots.len()).map_err(|_| HeapError::NodeCapacity)?;
        self.slots.push(Slot {
            generation: 1,
            kind,
            state: SlotState::Live { marked: false },
            token: None,
            carrier: None,
            metatable: None,
            pending_finalizer: false,
            pending_next: None,
            pending_raw: None,
            pending_generation: 0,
            finalizer_settled: false,
            live_userdata_prev: None,
            live_userdata_next: None,
            live_userdata_linked: false,
            settlement_next: None,
            settlement_generation: 0,
            pending_gc_generation: 0,
            pending_gc_round: 0,
            pending_gc_non_nil: false,
            edge_head: None,
            edge_tail: None,
            mode_edge: None,
            mode_epoch: 0,
            mode_generation: 0,
            mode_round: 0,
            mode_weak: WeakMode::default(),
            mode_checked_generation: 0,
            mode_checked_round: 0,
            mode_checked_epoch: 0,
            close_publish_mt_round: 0,
            close_publish_mt: None,
            late_mode_epoch: 0,
            late_mode_prev: None,
            late_mode_next: None,
            late_owner_epoch: 0,
            late_owner_old: None,
            late_owner_old_mode: None,
            late_owner_new: None,
            late_owner_prev: None,
            late_owner_next: None,
            discover_generation: 0,
            discover_batch: 0,
            discover_round: 0,
            discover_old_mode: WeakMode::default(),
            rescan_epoch: 0,
            rescan_queued: false,
            rescan_prev: None,
            rescan_next: None,
            late_target_epoch: 0,
            late_target_prev: None,
            late_target_next: None,
            gray_epoch: 0,
            gray_generation: 0,
            gray_prev: None,
            gray_next: None,
        });
        self.note_node_peak();
        Ok((index, 1))
    }

    /// Reserves one unmarked table after checking for a saved published tail.
    /// The tail gate runs before slot reuse or the growth capacity check.
    /// The reservation is not a handle until committed.
    pub(super) fn reserve_late_table(&mut self) -> Result<LateReservation, HeapError> {
        self.ensure_published_tail()?;
        let (index, generation) = self.place_published_table()?;
        Ok(LateReservation {
            domain: self.domain,
            index,
            generation,
            spent: false,
        })
    }

    fn place_published_table(&mut self) -> Result<(u32, u32), HeapError> {
        if !self.free_list.is_empty() {
            self.ensure_published_tail()?;
            return self.take_free_slot(HandleKind::Table);
        }
        if self.slots.len() >= self.limits.nodes as usize {
            return Err(HeapError::NodeCapacity);
        }
        if self.limits.max_generation == 0 {
            return Err(HeapError::GenerationExhausted);
        }
        self.ensure_published_tail()?;
        self.grow_slot(HandleKind::Table)
    }

    pub(super) fn commit_late(&mut self, mut reservation: LateReservation, raw: u64) {
        debug_assert!(self.sweep_tail.is_some());
        let index = reservation.index as usize;
        debug_assert!(self.slots[index].token.is_none());
        debug_assert!(matches!(
            self.slots[index].state,
            SlotState::Live { marked: false }
        ));
        self.store_slot_token(reservation.index, raw);
        self.sweep_tail
            .as_mut()
            .expect("published tail accepted the reservation")
            .note_late();
        reservation.spent = true;
    }

    pub(super) fn abandon_late(&mut self, mut reservation: LateReservation) {
        let index = reservation.index;
        debug_assert!(self.slots[index as usize].token.is_none());
        debug_assert!(self.slots[index as usize].edge_head.is_none());
        self.release_slot(index);
        reservation.spent = true;
    }

    /// Releases a reserved node. A stale or foreign handle is refused and the
    /// heap is left unchanged. The slot stays in the vector so its generation
    /// cannot be reissued as 1.
    pub fn rollback(&mut self, handle: TableRef) -> Result<(), HeapError> {
        self.require_live(handle)?;
        self.ensure_sweep_open()?;
        self.clear_rooted_to(Rooted::Table(handle));
        self.remove_edges_touching(handle.slot());
        self.release_slot(handle.slot());
        Ok(())
    }

    /// Drops one unrooted closure that never became a guest hold.
    ///
    /// Used when publish fails before the shell is issued. A rooted or edged
    /// closure is not a candidate; callers release the hold first.
    pub(crate) fn rollback_table_production(&mut self, handle: TableRef) -> Result<(), HeapError> {
        self.require_live(handle)?;
        self.ensure_production_sweep_open()?;
        self.clear_rooted_to(Rooted::Table(handle));
        self.remove_edges_touching(handle.slot());
        self.release_slot(handle.slot());
        Ok(())
    }

    pub(crate) fn rollback_closure(&mut self, closure: ClosureRef) -> Result<(), HeapError> {
        self.require_closure(closure)?;
        self.ensure_production_sweep_open()?;
        self.remove_edges_touching(closure.slot());
        self.slots[closure.slot() as usize].carrier = None;
        self.release_slot(closure.slot());
        Ok(())
    }

    /// Issues the guest array for a live table.
    ///
    /// The slot keeps one array until release. A second issue for that live
    /// generation is refused, so assignment and field reads keep one identity.
    pub fn issue_carrier(&mut self, table: TableRef) -> Result<Value, HeapError> {
        self.require_live(table)?;
        let index = table.slot() as usize;
        if self.slots[index].carrier.is_some() {
            return Err(HeapError::StaleHandle);
        }
        self.ensure_sweep_open()?;
        let value = Value::array(vec![
            Value::Int(i64::from(table.slot())),
            Value::Int(i64::from(table.generation())),
        ]);
        let carrier = match &value {
            Value::Array(issued) => Arc::clone(issued),
            _ => unreachable!("Value::array returns an array"),
        };
        self.slots[index].carrier = Some(SlotCarrier::Table(carrier));
        Ok(value)
    }

    /// Issues the carrier for one unmarked reservation while a sweep tail is saved.
    ///
    /// Ordinary [`Self::issue_carrier`] stays closed: it still calls
    /// `ensure_sweep_open` and refuses a second issue. This path requires the
    /// exact live unmarked reservation and does not resume the tail.
    pub(super) fn issue_reserved_carrier(&mut self, table: TableRef) -> Result<Value, HeapError> {
        self.ensure_published_tail()?;
        self.require_live(table)?;
        let index = table.slot() as usize;
        if Self::slot_marked(&self.slots[index].state) {
            return Err(HeapError::Scope(
                "release handoff carrier slot was marked".to_string(),
            ));
        }
        if self.slots[index].carrier.is_some() || self.slots[index].token.is_some() {
            return Err(HeapError::StaleHandle);
        }
        let value = Value::array(vec![
            Value::Int(i64::from(table.slot())),
            Value::Int(i64::from(table.generation())),
        ]);
        let carrier = match &value {
            Value::Array(issued) => Arc::clone(issued),
            _ => unreachable!("Value::array returns an array"),
        };
        self.slots[index].carrier = Some(SlotCarrier::Table(carrier));
        Ok(value)
    }

    /// Replaces one existing raw `__call` record with a fresh closure
    /// generation that owns the exact guest callable Arc.
    ///
    /// The accepted raw states are exactly two: the fixture's `false` sentinel
    /// and one live closure generation whose slot still holds a callable
    /// carrier from this admission. Every validation happens before the first
    /// write: the issued owner and its exact array Arc, the owner's current
    /// metatable, the exact `__call` record, the live installed closure when
    /// one is present, a saved mark, a published Release tail, the zero-capture
    /// target shape passed by the caller, and node capacity. The remaining
    /// transaction is one slot allocation, one carrier store on that fresh
    /// generation, and one in-place replacement of the existing edge value.
    /// None of those three steps can fail, and none inserts a new edge, root,
    /// scan rule, or metatable.
    #[cfg(test)]
    fn handoff_guest_callable_to_raw_call(
        &mut self,
        owner_value: &Value,
        callable: Arc<CallableValue>,
        capture_slots: usize,
    ) -> Result<ClosureRef, HeapError> {
        if capture_slots != 0 || callable.kind != CallableKind::Closure {
            return Err(HeapError::CallableHasEnvironment);
        }
        let GuestClass::Table(owner) = self.guest_class(owner_value) else {
            return Err(HeapError::WrongKind);
        };
        let Some((metatable_slot, metatable_generation)) =
            self.slots[owner.slot() as usize].metatable
        else {
            return Err(HeapError::StaleHandle);
        };
        if !self.slot_matches(metatable_slot, metatable_generation, HandleKind::Table) {
            return Err(HeapError::StaleHandle);
        }
        let key = EdgeKey::Utf8(RAW_CALL_FIELD.to_owned());
        let Some(index) = self.find_key(metatable_slot, &key) else {
            return Err(HeapError::StaleHandle);
        };
        let accepted = {
            let edge = self.edge_slots[index as usize]
                .edge
                .as_ref()
                .expect("owner chain holds an occupied record");
            match &edge.value {
                EdgeValue::Scalar(Value::Bool(false)) => true,
                EdgeValue::Closure { slot, generation } => {
                    self.slot_matches(*slot, *generation, HandleKind::Closure)
                        && matches!(
                            self.slots[*slot as usize].carrier,
                            Some(SlotCarrier::Callable(_))
                        )
                }
                _ => false,
            }
        };
        if !accepted {
            return Err(HeapError::WrongKind);
        }
        if self.mark.is_some() {
            return Err(HeapError::MarkDenied);
        }
        if self.sweep_tail.is_some() {
            return Err(HeapError::SweepPending);
        }
        if !self.closure_slot_capacity_open() {
            return Err(HeapError::NodeCapacity);
        }
        let closure = self.alloc_closure()?;
        let closure_slot = closure.slot() as usize;
        debug_assert!(
            self.slots[closure_slot].carrier.is_none(),
            "a fresh closure generation starts unbound"
        );
        // The remaining transaction cannot fail: allocation produced an
        // unbound live closure, and replacing the located edge value does not
        // allocate, insert, or run a barrier (no mark or tail is open here).
        self.slots[closure_slot].carrier = Some(SlotCarrier::Callable(callable));
        #[cfg(test)]
        self.admitted_guest_callables.push(closure);
        self.replace_edge_value(
            metatable_slot,
            index,
            EdgeValue::Closure {
                slot: closure.slot(),
                generation: closure.generation(),
            },
        );
        Ok(closure)
    }

    /// Whether a fresh closure generation can be placed without a write.
    ///
    /// This mirrors the two `alloc_slot` paths: a free-list slot is reusable
    /// without a capacity or generation check, and a new slot needs room under
    /// both the node cap and the generation cap. Callers that must reject at
    /// full capacity before the first write use this instead of guessing after
    /// `alloc_closure`.
    fn closure_slot_capacity_open(&self) -> bool {
        !self.free_list.is_empty()
            || (self.slots.len() < self.limits.nodes as usize && self.limits.max_generation != 0)
    }

    /// Binds one ordinary named method on a live table that may already hold
    /// scalar fields. The name is not a metamethod. The stored Arc is the
    /// callable later returned by [`Self::read_table_field_callable`].
    pub(crate) fn install_named_method(
        &mut self,
        owner: TableRef,
        name: &str,
        callable: Arc<CallableValue>,
    ) -> Result<(), HeapError> {
        self.require_live(owner)?;
        self.deny_unbarriered()?;
        if name.is_empty() || name.starts_with("__") || callable.kind != CallableKind::Closure {
            return Err(HeapError::WrongKind);
        }
        if self
            .stored_from(owner.slot(), &EdgeKey::named(name))
            .is_some()
        {
            return Err(HeapError::WrongKind);
        }
        let closure = self.alloc_closure()?;
        let index = closure.slot() as usize;
        if self.slots[index].carrier.is_some() {
            return Err(HeapError::CarrierAlreadyBound);
        }
        self.slots[index].carrier = Some(SlotCarrier::Callable(callable));
        self.set_named_closure(owner, name, closure)
    }

    /// Binds one closure as the raw `__call` field of a live table.
    ///
    /// The name is fixed. This is not [`Self::install_named_method`]: that
    /// writer rejects every `__` name, and a metamethod must not widen it.
    /// The stored Arc is the callable later returned by
    /// [`Self::read_metatable_raw_call`]. An existing record is refused
    /// before any slot is allocated.
    pub(crate) fn install_raw_call(
        &mut self,
        owner: TableRef,
        callable: Arc<CallableValue>,
    ) -> Result<(), HeapError> {
        self.require_live(owner)?;
        self.deny_unbarriered()?;
        if callable.kind != CallableKind::Closure {
            return Err(HeapError::WrongKind);
        }
        if self
            .stored_from(owner.slot(), &EdgeKey::named("__call"))
            .is_some()
        {
            return Err(HeapError::WrongKind);
        }
        let closure = self.alloc_closure()?;
        let index = closure.slot() as usize;
        if self.slots[index].carrier.is_some() {
            return Err(HeapError::CarrierAlreadyBound);
        }
        self.slots[index].carrier = Some(SlotCarrier::Callable(callable));
        self.set_named_closure(owner, "__call", closure)
    }

    /// The callable stored as raw `__call` on this receiver's own metatable.
    ///
    /// One layer only: the receiver's current metatable, then its raw
    /// `__call` record. `__index` and the metatable's own metatable are not
    /// followed. A missing field, a non-closure, or a closure with no bound
    /// carrier is [`HeapError::WrongKind`].
    pub(crate) fn read_metatable_raw_call(
        &self,
        receiver: TableRef,
    ) -> Result<Arc<CallableValue>, HeapError> {
        self.require_live(receiver)?;
        let CurrentRawCall::Closure(call) = self.current_metatable_raw_call(receiver.slot()) else {
            return Err(HeapError::WrongKind);
        };
        self.closure_callable(call).map_err(|error| match error {
            HeapError::CarrierNotBound => HeapError::WrongKind,
            other => other,
        })
    }

    /// Stores one admitted callable on one live closure generation.
    ///
    /// Private to this module. The only non-test caller is
    /// [`admit_guest_callable`], which derives `capture_slots` from the
    /// invoking VM's compiled prototype. A live generation holds at most one
    /// carrier, so a second store, including one with a different Arc, is
    /// refused and the stored Arc stays. A failed store stores no Arc.
    ///
    /// The callable is one identity carrier like the issued table array: mark
    /// does not read it, it is not a root or an edge, and it does not add scan
    /// work. Release clears it with the slot, and a reused generation starts
    /// empty.
    #[cfg(test)]
    fn store_guest_callable(
        &mut self,
        closure: ClosureRef,
        callable: Arc<CallableValue>,
        capture_slots: usize,
    ) -> Result<(), HeapError> {
        self.require_closure(closure)?;
        if capture_slots != 0 {
            return Err(HeapError::CallableHasEnvironment);
        }
        let index = closure.slot() as usize;
        if self.slots[index].carrier.is_some() {
            return Err(HeapError::CarrierAlreadyBound);
        }
        self.ensure_sweep_open()?;
        self.slots[index].carrier = Some(SlotCarrier::Callable(callable));
        #[cfg(test)]
        self.admitted_guest_callables.push(closure);
        Ok(())
    }

    /// Test-only: closure generations the controlled guest import admitted, in
    /// admission order. Observation only; the stored Arcs stay private to the
    /// slot carrier and no test can put a value back into this vector.
    #[cfg(test)]
    pub(crate) fn guest_callable_admissions(&self) -> &[ClosureRef] {
        &self.admitted_guest_callables
    }

    /// Returns the exact Arc bound to one live closure generation.
    ///
    /// The handle's domain, kind, slot, and generation are checked first. An
    /// unbound generation is [`HeapError::CarrierNotBound`]. There is no
    /// prototype or schema lookup: the stored Arc is the only identity.
    pub(crate) fn closure_callable(
        &self,
        closure: ClosureRef,
    ) -> Result<Arc<CallableValue>, HeapError> {
        self.require_closure(closure)?;
        match self.slots[closure.slot() as usize].carrier.as_ref() {
            Some(SlotCarrier::Callable(callable)) => Ok(Arc::clone(callable)),
            Some(SlotCarrier::Table(_)) | None => Err(HeapError::CarrierNotBound),
        }
    }

    /// Binds the exact Core callable to one fresh closure generation.
    ///
    /// Production closures may carry a Core environment. That environment is
    /// not a Lua upvalue. The stored Arc is the identity later returned by
    /// [`Self::closure_callable`].
    pub(crate) fn bind_closure_callable(
        &mut self,
        closure: ClosureRef,
        callable: Arc<CallableValue>,
    ) -> Result<(), HeapError> {
        self.require_closure(closure)?;
        self.ensure_production_sweep_open()?;
        if !self.slot_not_condemned_for_production(closure.slot()) {
            return Err(HeapError::SweepPending);
        }
        if callable.kind != CallableKind::FunctionItem {
            return Err(HeapError::WrongKind);
        }
        let index = closure.slot() as usize;
        if self.slots[index].carrier.is_some() {
            return Err(HeapError::CarrierAlreadyBound);
        }
        self.slots[index].carrier = Some(SlotCarrier::Callable(callable));
        Ok(())
    }

    /// Test-only: a closure handle naming this live table's slot and
    /// generation. The kind check must refuse it before any carrier access.
    /// This is not a handle constructor for guests or production code.
    #[cfg(test)]
    pub(crate) fn closure_handle_for_table(&self, table: TableRef) -> ClosureRef {
        ClosureRef::closure(self.domain, table.slot(), table.generation())
    }

    /// Classifies a guest value against this heap.
    ///
    /// A table result requires the live slot, the issued generation, and the
    /// same VM array. Field equality is not enough. An integer resource token
    /// is not consulted. The slot lookup, generation check, and pointer
    /// comparison do not add a root or increment scan counts.
    pub fn guest_class(&self, value: &Value) -> GuestClass {
        match value {
            Value::Float(_) => GuestClass::Number,
            Value::Bool(_) => GuestClass::Boolean,
            Value::String(_) => GuestClass::String,
            Value::Array(issued) => self
                .issued_table(issued)
                .map(GuestClass::Table)
                .unwrap_or(GuestClass::Unissued),
            _ => GuestClass::Unissued,
        }
    }

    fn issued_table(&self, issued: &Arc<Vec<Value>>) -> Option<TableRef> {
        let [Value::Int(slot), Value::Int(generation)] = issued.as_slice() else {
            return None;
        };
        let slot = u32::try_from(*slot).ok()?;
        let generation = u32::try_from(*generation).ok()?;
        let stored = self.slots.get(slot as usize)?;
        if stored.generation != generation {
            return None;
        }
        if !matches!(stored.state, SlotState::Live { .. }) {
            return None;
        }
        let current = match stored.carrier.as_ref()? {
            SlotCarrier::Table(current) => current,
            SlotCarrier::Callable(_) => return None,
        };
        if !Arc::ptr_eq(current, issued) {
            return None;
        }
        Some(TableRef::table(self.domain, slot, generation))
    }

    /// Writes a reference edge. An existing key is overwritten and does not
    /// consume another edge slot. A new key at the cap fails without insert.
    pub fn set_edge(&mut self, from: TableRef, key: u32, to: TableRef) -> Result<(), HeapError> {
        self.write_table_edge(from, EdgeKey::Field(key), to)
    }

    /// Points a table field at a closure. The field id is not a Lua number.
    pub fn set_closure_edge(
        &mut self,
        from: TableRef,
        key: u32,
        closure: ClosureRef,
    ) -> Result<(), HeapError> {
        self.require_live(from)?;
        self.require_closure(closure)?;
        self.write_from(
            from.slot(),
            EdgeKey::Field(key),
            EdgeValue::Closure {
                slot: closure.slot(),
                generation: closure.generation(),
            },
        )
    }

    /// Test-only graph builder: points a closure at one shared cell, not an
    /// open-capture list. This write has no mark barrier; plant the link
    /// before the closure is discovered. The table barrier does not trace
    /// writes from closure owners, and no production caller uses this helper.
    #[cfg(test)]
    pub(crate) fn set_upvalue_edge(
        &mut self,
        closure: ClosureRef,
        cell: UpvalueRef,
    ) -> Result<(), HeapError> {
        self.require_closure(closure)?;
        self.require_upvalue(cell)?;
        self.write_from(
            closure.slot(),
            EdgeKey::Field(UPVALUE_EDGE),
            EdgeValue::Upvalue {
                slot: cell.slot(),
                generation: cell.generation(),
            },
        )
    }

    /// Replaces the table currently stored in a shared cell.
    ///
    /// An existing current edge is overwritten. This does not insert a second
    /// record. A closure target uses [`Self::write_closure_upvalue`]. A
    /// boolean, binary64, string, or bytes value uses
    /// [`Self::write_scalar_upvalue`]. After the write commits, an already
    /// discovered cell shades only that direct table. The published tail is
    /// still refused inside the write, before any barrier.
    pub fn write_upvalue(&mut self, cell: UpvalueRef, table: TableRef) -> Result<(), HeapError> {
        self.require_upvalue(cell)?;
        self.require_live(table)?;
        self.write_from(
            cell.slot(),
            EdgeKey::Field(CURRENT_EDGE),
            EdgeValue::Table {
                slot: table.slot(),
                generation: table.generation(),
            },
        )?;
        self.barrier_strong_closed_cell(
            cell.slot(),
            cell.generation(),
            table.slot(),
            table.generation(),
            mark::ClosedCellTarget::Table,
        );
        Ok(())
    }

    /// Replaces the current edge with a closure. Same record as a table write.
    ///
    /// After the write commits, an already discovered cell shades only that
    /// direct closure. The capture and its table wait for the continued scan.
    /// The published tail is still refused inside the write, before any barrier.
    pub fn write_closure_upvalue(
        &mut self,
        cell: UpvalueRef,
        closure: ClosureRef,
    ) -> Result<(), HeapError> {
        self.require_upvalue(cell)?;
        self.require_closure(closure)?;
        self.write_from(
            cell.slot(),
            EdgeKey::Field(CURRENT_EDGE),
            EdgeValue::Closure {
                slot: closure.slot(),
                generation: closure.generation(),
            },
        )?;
        self.barrier_strong_closed_cell(
            cell.slot(),
            cell.generation(),
            closure.slot(),
            closure.generation(),
            mark::ClosedCellTarget::Closure,
        );
        Ok(())
    }

    pub fn write_userdata_upvalue(
        &mut self,
        cell: UpvalueRef,
        userdata: UserdataRef,
    ) -> Result<(), HeapError> {
        self.require_upvalue(cell)?;
        self.require_userdata(userdata)?;
        self.write_from(
            cell.slot(),
            EdgeKey::Field(CURRENT_EDGE),
            EdgeValue::Userdata {
                slot: userdata.slot(),
                generation: userdata.generation(),
            },
        )?;
        self.barrier_strong_closed_cell(
            cell.slot(),
            cell.generation(),
            userdata.slot(),
            userdata.generation(),
            mark::ClosedCellTarget::Userdata,
        );
        Ok(())
    }

    /// Replaces the current edge with a boolean, binary64, string, or bytes scalar.
    ///
    /// Same record as [`Self::write_upvalue`]. An existing edge is overwritten.
    /// Nil is not stored here; [`Self::clear_upvalue`] deletes that record.
    /// Any other guest value is refused at entry and leaves the stored edge
    /// unchanged. The number is stored as given: signed zero is not
    /// canonicalized, and NaN is not treated as a table key. A string or bytes
    /// value is stored as given. The two carriers are not converted or compared.
    pub fn write_scalar_upvalue(
        &mut self,
        cell: UpvalueRef,
        value: Value,
    ) -> Result<(), HeapError> {
        if !matches!(
            value,
            Value::Bool(_) | Value::Float(_) | Value::String(_) | Value::Bytes(_)
        ) {
            return Err(HeapError::WrongKind);
        }
        self.require_upvalue(cell)?;
        self.write_from(
            cell.slot(),
            EdgeKey::Field(CURRENT_EDGE),
            EdgeValue::Scalar(value),
        )
    }

    /// Removes the current edge. Nil is the missing edge, not a stored record.
    pub fn clear_upvalue(&mut self, cell: UpvalueRef) -> Result<(), HeapError> {
        self.require_upvalue(cell)?;
        let key = EdgeKey::Field(CURRENT_EDGE);
        self.unlink_key(cell.slot(), &key)
    }

    /// Reads the current edge through a closure.
    ///
    /// `Ok(None)` is nil. `Err` means the closure, its cell, or the stored
    /// target is an invalid handle. A missing edge is not an invalid handle.
    /// This does not call the closure. The edge itself is decoded by
    /// [`Self::current_edge`].
    pub fn read_cell(&self, closure: ClosureRef) -> Result<Option<CellValue>, HeapError> {
        let cell = self.upvalue_of(closure)?;
        self.current_edge(cell)
    }

    /// Reads the table currently stored through a closure's cell.
    ///
    /// A closure or scalar target is `WrongKind`. A missing edge has no table,
    /// so this table adapter returns `StaleHandle`. [`Self::read_cell`] returns
    /// `None` for that nil.
    pub fn read_upvalue(&self, closure: ClosureRef) -> Result<TableRef, HeapError> {
        let cell = self.upvalue_of(closure)?;
        match self.current_table(cell)? {
            Some(table) => Ok(table),
            None => Err(HeapError::StaleHandle),
        }
    }

    /// The cell a closure points at. Two closures can return the same cell.
    pub fn upvalue_of(&self, closure: ClosureRef) -> Result<UpvalueRef, HeapError> {
        self.require_closure(closure)?;
        let Some(value) = self.stored_from(closure.slot(), &EdgeKey::Field(UPVALUE_EDGE)) else {
            return Err(HeapError::StaleHandle);
        };
        let EdgeValue::Upvalue { slot, generation } = value else {
            return Err(HeapError::WrongKind);
        };
        let cell = UpvalueRef::upvalue(self.domain, *slot, *generation);
        self.require_upvalue(cell)?;
        Ok(cell)
    }

    /// Reads a table field that points at a closure.
    ///
    /// A missing field is `StaleHandle`. A table or scalar at that field is
    /// `WrongKind`. The field id is not read as a Lua number.
    pub fn closure_edge(&self, from: TableRef, key: u32) -> Result<ClosureRef, HeapError> {
        self.require_live(from)?;
        let Some(value) = self.stored_from(from.slot(), &EdgeKey::Field(key)) else {
            return Err(HeapError::StaleHandle);
        };
        let EdgeValue::Closure { slot, generation } = value else {
            return Err(HeapError::WrongKind);
        };
        let closure = ClosureRef::closure(self.domain, *slot, *generation);
        self.require_closure(closure)?;
        Ok(closure)
    }

    /// Read a raw named closure edge and verify its live generation.
    pub(crate) fn named_closure_edge(
        &self,
        from: TableRef,
        name: &str,
    ) -> Result<ClosureRef, HeapError> {
        self.require_live(from)?;
        let Some(value) = self.stored_from(from.slot(), &EdgeKey::named(name)) else {
            return Err(HeapError::StaleHandle);
        };
        let EdgeValue::Closure { slot, generation } = value else {
            return Err(HeapError::WrongKind);
        };
        let closure = ClosureRef::closure(self.domain, *slot, *generation);
        self.require_closure(closure)?;
        Ok(closure)
    }

    /// Test-only: reads one raw named scalar record.
    ///
    /// `None` is an absent record. A stored nil gap, boolean, string, or bytes
    /// value is returned as its exact `Value`. A table, closure, upvalue, or
    /// userdata target is `WrongKind`, not a scalar. This observes the existing
    /// record and does not create one, follow `__index`, or cache a result.
    #[cfg(test)]
    pub(crate) fn named_raw_scalar(
        &self,
        from: TableRef,
        name: &str,
    ) -> Result<Option<Value>, HeapError> {
        self.require_live(from)?;
        let Some(value) = self.stored_from(from.slot(), &EdgeKey::named(name)) else {
            return Ok(None);
        };
        match value {
            EdgeValue::Scalar(value) => Ok(Some(value.clone())),
            _ => Err(HeapError::WrongKind),
        }
    }

    /// Points a table at the one cell that binding uses.
    ///
    /// The field is private. It is not a Lua key, so next/raw enumeration does
    /// not see it. A non-weak table follows the edge strongly through the
    /// existing mark; this does not add a scan rule.
    pub fn set_cell_edge(&mut self, from: TableRef, cell: UpvalueRef) -> Result<(), HeapError> {
        self.require_live(from)?;
        self.require_upvalue(cell)?;
        self.write_from(
            from.slot(),
            EdgeKey::Field(CELL_EDGE),
            EdgeValue::Upvalue {
                slot: cell.slot(),
                generation: cell.generation(),
            },
        )
    }

    /// The cell a table publishes. A missing edge is `StaleHandle`.
    pub fn cell_edge(&self, from: TableRef) -> Result<UpvalueRef, HeapError> {
        self.require_live(from)?;
        let Some(value) = self.stored_from(from.slot(), &EdgeKey::Field(CELL_EDGE)) else {
            return Err(HeapError::StaleHandle);
        };
        let EdgeValue::Upvalue { slot, generation } = value else {
            return Err(HeapError::WrongKind);
        };
        let cell = UpvalueRef::upvalue(self.domain, *slot, *generation);
        self.require_upvalue(cell)?;
        Ok(cell)
    }

    fn env_cell_field(index: u32) -> Result<u32, HeapError> {
        // LuaJIT's distinct-upvalue cap. A larger index is not a field id.
        if index >= 60 {
            return Err(HeapError::WrongKind);
        }
        Ok(ENV_CELL_BASE + index)
    }

    /// Points one private environment field at one live cell.
    ///
    /// The field id is not a Lua key. Repeating the same index overwrites that
    /// one edge and does not allocate another. The collector follows every
    /// upvalue value on a table, so this is the multi-cell graph. It does not
    /// use the single closure upvalue edge.
    pub(crate) fn link_env_cell(
        &mut self,
        env: TableRef,
        index: u32,
        cell: UpvalueRef,
    ) -> Result<(), HeapError> {
        self.require_live(env)?;
        self.require_upvalue(cell)?;
        let field = Self::env_cell_field(index)?;
        self.write_slot_edge_production(
            env.slot(),
            EdgeKey::Field(field),
            EdgeValue::Upvalue {
                slot: cell.slot(),
                generation: cell.generation(),
            },
        )
    }

    pub(crate) fn unlink_env_cell(&mut self, env: TableRef, index: u32) -> Result<(), HeapError> {
        self.require_live(env)?;
        let field = Self::env_cell_field(index)?;
        self.clear_slot_edge_production(env.slot(), &EdgeKey::Field(field))
    }

    /// The cell stored at one environment field. The handle is rebuilt from
    /// that edge and checked against this heap's live generation.
    pub(crate) fn env_cell(&self, env: TableRef, index: u32) -> Result<UpvalueRef, HeapError> {
        self.require_live(env)?;
        let field = Self::env_cell_field(index)?;
        let Some(value) = self.stored_from(env.slot(), &EdgeKey::Field(field)) else {
            return Err(HeapError::StaleHandle);
        };
        let EdgeValue::Upvalue { slot, generation } = value else {
            return Err(HeapError::WrongKind);
        };
        let cell = UpvalueRef::upvalue(self.domain, *slot, *generation);
        self.require_upvalue(cell)?;
        Ok(cell)
    }

    /// Points a closure at the private environment table that owns its cells.
    ///
    /// One edge. The table, not this edge, names every cell. A mark that
    /// reaches the closure follows the table and then each cell.
    pub(crate) fn link_closure_env(
        &mut self,
        closure: ClosureRef,
        env: TableRef,
    ) -> Result<(), HeapError> {
        self.require_closure(closure)?;
        self.require_live(env)?;
        self.write_slot_edge_production(
            closure.slot(),
            EdgeKey::Field(CLOSURE_ENV_EDGE),
            EdgeValue::Table {
                slot: env.slot(),
                generation: env.generation(),
            },
        )
    }

    /// The environment table a closure publishes. A missing edge is not an
    /// empty capture list; production closures always carry one.
    pub(crate) fn closure_env(&self, closure: ClosureRef) -> Result<TableRef, HeapError> {
        self.require_closure(closure)?;
        let Some(value) = self.stored_from(closure.slot(), &EdgeKey::Field(CLOSURE_ENV_EDGE))
        else {
            return Err(HeapError::StaleHandle);
        };
        let EdgeValue::Table { slot, generation } = value else {
            return Err(HeapError::WrongKind);
        };
        let env = TableRef::table(self.domain, *slot, *generation);
        self.require_live(env)?;
        Ok(env)
    }

    /// Drops one unrooted cell that never received an environment edge.
    pub(crate) fn rollback_upvalue(&mut self, cell: UpvalueRef) -> Result<(), HeapError> {
        self.require_upvalue(cell)?;
        self.ensure_production_sweep_open()?;
        self.remove_edges_touching(cell.slot());
        self.release_slot(cell.slot());
        Ok(())
    }

    /// The table currently stored in a cell.
    ///
    /// `Ok(None)` is a missing current edge, which is nil. This does not go
    /// through a closure. A scalar or closure edge is `WrongKind`, not a table
    /// and not nil. The edge bytes are decoded only by [`Self::current_edge`].
    pub fn current_table(&self, cell: UpvalueRef) -> Result<Option<TableRef>, HeapError> {
        match self.current_edge(cell)? {
            Some(CellValue::Table(table)) => Ok(Some(table)),
            None => Ok(None),
            Some(_) => Err(HeapError::WrongKind),
        }
    }

    /// Decodes the one current edge of an upvalue.
    ///
    /// The caller passes an upvalue, and this checks that handle before
    /// reading. A missing edge is nil. Table, boolean, binary64, string,
    /// bytes, and closure stay distinct carriers. An integer or any other
    /// scalar is `WrongKind` and is not turned into a number or a table.
    /// This reads the existing edge record. It does not allocate a value slot
    /// or a root.
    pub fn current_edge(&self, cell: UpvalueRef) -> Result<Option<CellValue>, HeapError> {
        self.require_upvalue(cell)?;
        let Some(value) = self.stored_from(cell.slot(), &EdgeKey::Field(CURRENT_EDGE)) else {
            return Ok(None);
        };
        match value {
            EdgeValue::Table { slot, generation } => {
                let table = TableRef::table(self.domain, *slot, *generation);
                self.require_live(table)?;
                Ok(Some(CellValue::Table(table)))
            }
            EdgeValue::Closure { slot, generation } => {
                let found = ClosureRef::closure(self.domain, *slot, *generation);
                self.require_closure(found)?;
                Ok(Some(CellValue::Closure(found)))
            }
            EdgeValue::Userdata { slot, generation } => {
                let found = UserdataRef::userdata(self.domain, *slot, *generation);
                self.require_userdata(found)?;
                Ok(Some(CellValue::Userdata(found)))
            }
            EdgeValue::Scalar(
                value @ (Value::Bool(_) | Value::Float(_) | Value::String(_) | Value::Bytes(_)),
            ) => Ok(Some(CellValue::Scalar(value.clone()))),
            EdgeValue::Upvalue { .. } | EdgeValue::Scalar(_) => Err(HeapError::WrongKind),
        }
    }

    /// Writes a scalar into the same record and quota as a table edge.
    ///
    /// Nil deletes that record. Any direct field accepts the same scalar
    /// classes as [`Self::set_named_scalar`]: nil, boolean, string or number.
    /// The key is an internal field id, so the value class is not part of the
    /// field; the reserved `__mode` meaning of field 0 belongs to the mode
    /// reader, not to this writer.
    pub fn set_field_scalar(
        &mut self,
        from: TableRef,
        key: u32,
        value: Value,
    ) -> Result<(), HeapError> {
        debug_assert!(matches!(
            value,
            Value::Null | Value::String(_) | Value::Bool(_) | Value::Float(_)
        ));
        self.require_live(from)?;
        let key = EdgeKey::Field(key);
        if matches!(value, Value::Null) {
            self.clear_edge(from, &key)?;
            Ok(())
        } else {
            self.write_edge(from, key, EdgeValue::Scalar(value))
        }
    }

    /// Writes a table under a Lua string key.
    ///
    /// `__mode` is the reserved field. Any other text is compared in full,
    /// including interior NUL. The same text overwrites one record.
    pub fn set_named_edge(
        &mut self,
        from: TableRef,
        name: &str,
        to: TableRef,
    ) -> Result<(), HeapError> {
        self.write_table_edge(from, EdgeKey::named(name), to)
    }

    /// Writes one bare userdata under a Lua string key.
    ///
    /// This is the typed strong-edge form used by the private linked-finalizer
    /// fixture: a metatable field can name the exact live userdata generation.
    /// The write uses the same record, quota, and mutation gates as a table
    /// field. It does not issue a guest value.
    pub fn set_named_userdata(
        &mut self,
        from: TableRef,
        name: &str,
        value: UserdataRef,
    ) -> Result<(), HeapError> {
        self.require_live(from)?;
        self.require_userdata(value)?;
        self.deny_unbarriered()?;
        self.write_edge(
            from,
            EdgeKey::named(name),
            EdgeValue::Userdata {
                slot: value.slot(),
                generation: value.generation(),
            },
        )
    }

    /// Writes one closure under a Lua string key.
    ///
    /// This is the private strong-edge form used by the pending-finalizer raw
    /// `__gc` and `__call` fixtures: a metatable field can name the exact live
    /// closure generation. The write uses the same record, quota, and mutation
    /// gates as a table field. It does not issue a guest value and does not
    /// make that closure a callable.
    pub fn set_named_closure(
        &mut self,
        from: TableRef,
        name: &str,
        value: ClosureRef,
    ) -> Result<(), HeapError> {
        self.require_live(from)?;
        self.require_closure(value)?;
        self.deny_unbarriered()?;
        self.write_edge(
            from,
            EdgeKey::named(name),
            EdgeValue::Closure {
                slot: value.slot(),
                generation: value.generation(),
            },
        )
    }

    /// Writes a scalar under a Lua string key, or deletes that record on nil.
    ///
    /// A nil, a boolean, a string or a number may occupy any raw named field.
    /// The record is `EdgeValue::Scalar` and the readers return it unchanged,
    /// so the value class is not part of the key. A number under the reserved
    /// mode field is stored like any other scalar and is *not* a weak mode: the
    /// mode reader parses a string only, so a non-string mode is ignored as it
    /// is in Lua. The planner admits that write for the same reason.
    pub fn set_named_scalar(
        &mut self,
        from: TableRef,
        name: &str,
        value: Value,
    ) -> Result<(), HeapError> {
        debug_assert!(matches!(
            value,
            Value::Null | Value::String(_) | Value::Bool(_) | Value::Float(_)
        ));
        self.require_live(from)?;
        if matches!(value, Value::Null) {
            self.clear_edge(from, &EdgeKey::named(name))?;
            Ok(())
        } else {
            self.write_edge(from, EdgeKey::named(name), EdgeValue::Scalar(value))
        }
    }

    /// Test-only: writes a stored nil under a named field without deleting the
    /// record. This is the same scalar-null representation weak publication
    /// leaves as a cursor gap; the private raw `__gc` lookup must treat it as
    /// absent rather than as a value.
    #[cfg(test)]
    pub(crate) fn set_named_gap_test_control(
        &mut self,
        from: TableRef,
        name: &str,
    ) -> Result<(), HeapError> {
        self.require_live(from)?;
        self.write_edge(from, EdgeKey::named(name), EdgeValue::Scalar(Value::Null))
    }

    /// Removes one ordinary UTF-8 field while a sweep tail is saved.
    ///
    /// [`Self::require_live`] runs before the tail check, so a stale or
    /// wrong-kind receiver is not reported as a missing tail. An unmarked live
    /// owner, a `__mode` name, a cursor gap, an internal closure or upvalue
    /// value, and an unmarked live table target are [`HeapError::SweepPending`].
    /// A table target is checked with the same generation, kind, and mark rule
    /// as the owner. Nothing is unlinked on those errors. One owner-chain walk
    /// borrows `name`; it does not construct a key. [`Self::unlink_key`] is not
    /// used, so its write gate stays on the ordinary delete path. A missing
    /// ordinary field is `Ok(false)`. One removed record is `Ok(true)`. This
    /// does not mark, resume the tail, or add a sweep count.
    pub(super) fn delete_published_named(
        &mut self,
        from: TableRef,
        name: &str,
    ) -> Result<bool, HeapError> {
        self.require_live(from)?;
        if self.sweep_tail.is_none() {
            return Err(HeapError::SweepDenied);
        }
        if !Self::slot_marked(&self.slots[from.slot() as usize].state) {
            return Err(HeapError::SweepPending);
        }
        if EdgeKey::is_mode_name(name) {
            return Err(HeapError::SweepPending);
        }
        let Some((prev, index)) = self.locate_named(from.slot(), name) else {
            return Ok(false);
        };
        if !self.published_name_unlinks(index)? {
            return Err(HeapError::SweepPending);
        }
        self.unlink_at(from.slot(), prev, index);
        Ok(true)
    }

    /// Replaces one ordinary UTF-8 gap while a sweep tail is saved.
    ///
    /// The owner checks match [`Self::delete_published_named`]: live, then a
    /// saved tail, then this round's mark, then the reserved mode name, then
    /// one borrowed [`Self::locate_named`]. A missing name is `Ok(false)` and
    /// does not reclaim storage or inspect `to`. A located record that is not
    /// ordinary UTF-8, or not a gap, is [`HeapError::SweepPending`]. Only a
    /// real hit checks `to`: domain, kind, generation, and physical live,
    /// then this round's mark, then the carrier [`Self::issued_value`] would
    /// refuse as [`HeapError::StaleHandle`]. One [`Self::replace_edge_value`]
    /// commits that table and returns `Ok(true)`. This does not mark, resume
    /// the tail, add a key, or call the ordinary writer.
    pub(super) fn refill_published_gap(
        &mut self,
        from: TableRef,
        name: &str,
        to: TableRef,
    ) -> Result<bool, HeapError> {
        self.require_live(from)?;
        if self.sweep_tail.is_none() {
            return Err(HeapError::SweepDenied);
        }
        if !Self::slot_marked(&self.slots[from.slot() as usize].state) {
            return Err(HeapError::SweepPending);
        }
        if EdgeKey::is_mode_name(name) {
            return Err(HeapError::SweepPending);
        }
        let Some((_, index)) = self.locate_named(from.slot(), name) else {
            return Ok(false);
        };
        if !self.published_utf8_gap(index) {
            return Err(HeapError::SweepPending);
        }
        self.require_live(to)?;
        if !Self::slot_marked(&self.slots[to.slot() as usize].state) {
            return Err(HeapError::SweepPending);
        }
        self.issued_value(to)?;
        self.replace_edge_value(
            from.slot(),
            index,
            EdgeValue::Table {
                slot: to.slot(),
                generation: to.generation(),
            },
        );
        Ok(true)
    }

    /// The located record is an ordinary UTF-8 cursor gap.
    fn published_utf8_gap(&self, index: u32) -> bool {
        let edge = self.edge_slots[index as usize]
            .edge
            .as_ref()
            .expect("owner chain holds an occupied record");
        matches!(edge.key, EdgeKey::Utf8(_)) && edge.value.is_cursor_gap()
    }

    fn slot_marked(state: &SlotState) -> bool {
        matches!(state, SlotState::Live { marked: true })
    }

    /// One borrowed-name walk. The predecessor is the argument `unlink_at` needs.
    fn locate_named(&self, owner: u32, name: &str) -> Option<(Option<u32>, u32)> {
        let mut prev = None;
        let mut cursor = self.slots.get(owner as usize)?.edge_head;
        while let Some(index) = cursor {
            let record = &self.edge_slots[index as usize];
            if record
                .edge
                .as_ref()
                .is_some_and(|edge| edge.key.matches_name(name))
            {
                return Some((prev, index));
            }
            prev = Some(index);
            cursor = record.next;
        }
        None
    }

    /// Whether the located record may be unlinked. A table target uses the
    /// existing handle check before the mark bit. Other refusals are `Ok(false)`.
    fn published_name_unlinks(&self, index: u32) -> Result<bool, HeapError> {
        let (utf8, value) = {
            let edge = self.edge_slots[index as usize]
                .edge
                .as_ref()
                .expect("owner chain holds an occupied record");
            let utf8 = matches!(edge.key, EdgeKey::Utf8(_));
            let value = match &edge.value {
                EdgeValue::Scalar(Value::Null) => PublishedName::Gap,
                EdgeValue::Closure { .. }
                | EdgeValue::Upvalue { .. }
                | EdgeValue::Userdata { .. } => PublishedName::Internal,
                EdgeValue::Table { slot, generation } => PublishedName::Table(*slot, *generation),
                EdgeValue::Scalar(_) => PublishedName::Scalar,
            };
            (utf8, value)
        };
        if !utf8 {
            return Ok(false);
        }
        match value {
            PublishedName::Gap | PublishedName::Internal => Ok(false),
            PublishedName::Scalar => Ok(true),
            PublishedName::Table(slot, generation) => {
                self.require_kind(self.domain, slot, generation, HandleKind::Table)?;
                Ok(Self::slot_marked(&self.slots[slot as usize].state))
            }
        }
    }

    /// True when the name constructor selects the reserved mode field.
    pub fn names_mode_field(name: &str) -> bool {
        matches!(EdgeKey::named(name), EdgeKey::Field(Self::MODE_FIELD))
    }

    /// Writes the non-reference forms of the direct `__mode` field.
    /// Nil deletes the record; other scalar values occupy the same edge quota.
    pub fn set_mode_scalar(&mut self, from: TableRef, value: Value) -> Result<(), HeapError> {
        debug_assert!(matches!(
            value,
            Value::Null | Value::String(_) | Value::Float(_) | Value::Bool(_)
        ));
        self.set_field_scalar(from, Self::MODE_FIELD, value)
    }

    /// Writes one object-key edge in the same record and quota as a field edge.
    ///
    /// The key is the live slot and generation. A structurally equal carrier is
    /// not a key: the caller classifies the issued array before this call.
    pub fn set_object_edge(
        &mut self,
        from: TableRef,
        key: TableRef,
        to: TableRef,
    ) -> Result<(), HeapError> {
        self.require_live(key)?;
        self.write_table_edge(from, EdgeKey::object(key), to)
    }

    /// Roots one closure from the private anchor. The key is the closure
    /// identity, not a guest field and not a second object id.
    pub(crate) fn hold_table_production(
        &mut self,
        anchor: TableRef,
        table: TableRef,
    ) -> Result<(), HeapError> {
        self.require_live(anchor)?;
        self.require_live(table)?;
        self.write_edge_production(
            anchor,
            EdgeKey::object(table),
            EdgeValue::Table {
                slot: table.slot(),
                generation: table.generation(),
            },
        )
    }

    pub(crate) fn release_hold_table_production(
        &mut self,
        anchor: TableRef,
        table: TableRef,
    ) -> Result<(), HeapError> {
        self.require_live(anchor)?;
        self.clear_edge_production(anchor, &EdgeKey::object(table))
    }

    pub(crate) fn hold_closure(
        &mut self,
        anchor: TableRef,
        closure: ClosureRef,
    ) -> Result<(), HeapError> {
        self.require_live(anchor)?;
        self.require_closure(closure)?;
        self.write_edge_production(
            anchor,
            EdgeKey::closure_key(closure),
            EdgeValue::Closure {
                slot: closure.slot(),
                generation: closure.generation(),
            },
        )
    }

    /// Drops the anchor hold for one closure generation. A missing edge is
    /// still success: the lease count is the authority for whether it was held.
    pub(crate) fn release_hold_closure(
        &mut self,
        anchor: TableRef,
        closure: ClosureRef,
    ) -> Result<(), HeapError> {
        self.require_live(anchor)?;
        self.clear_edge_production(anchor, &EdgeKey::closure_key(closure))
    }

    pub(crate) fn hold_upvalue(
        &mut self,
        anchor: TableRef,
        cell: UpvalueRef,
    ) -> Result<(), HeapError> {
        self.require_live(anchor)?;
        self.require_upvalue(cell)?;
        self.write_edge_production(
            anchor,
            EdgeKey::upvalue_key(cell),
            EdgeValue::Upvalue {
                slot: cell.slot(),
                generation: cell.generation(),
            },
        )
    }

    pub(crate) fn release_hold_upvalue(
        &mut self,
        anchor: TableRef,
        cell: UpvalueRef,
    ) -> Result<(), HeapError> {
        self.require_live(anchor)?;
        self.clear_edge_production(anchor, &EdgeKey::upvalue_key(cell))
    }

    pub(crate) fn hold_userdata(
        &mut self,
        anchor: TableRef,
        userdata: UserdataRef,
    ) -> Result<(), HeapError> {
        self.require_live(anchor)?;
        self.require_userdata(userdata)?;
        self.write_edge_production(
            anchor,
            EdgeKey::userdata_key(userdata),
            EdgeValue::Userdata {
                slot: userdata.slot(),
                generation: userdata.generation(),
            },
        )
    }

    pub(crate) fn release_hold_userdata(
        &mut self,
        anchor: TableRef,
        userdata: UserdataRef,
    ) -> Result<(), HeapError> {
        self.require_live(anchor)?;
        self.clear_edge_production(anchor, &EdgeKey::userdata_key(userdata))
    }

    /// Writes one string under an object key, in the same record and quota.
    ///
    /// Nil removal stays on [`Self::clear_object_edge`]. The string is not
    /// issued as a table token and is not a second edge table.
    pub fn set_object_scalar(
        &mut self,
        from: TableRef,
        key: TableRef,
        value: Value,
    ) -> Result<(), HeapError> {
        debug_assert!(matches!(value, Value::String(_)));
        self.require_live(from)?;
        self.require_live(key)?;
        self.write_edge(from, EdgeKey::object(key), EdgeValue::Scalar(value))
    }

    /// Removes one object-key record. Another key, including a later generation
    /// of the same slot, is a different identity and stays.
    pub fn clear_object_edge(&mut self, from: TableRef, key: TableRef) -> Result<(), HeapError> {
        self.require_live(from)?;
        self.require_live(key)?;
        let key = EdgeKey::object(key);
        self.clear_edge(from, &key)
    }

    /// Writes one table under a closure identity key.
    ///
    /// Same record and quota as a table object key. The key is the closure
    /// slot, generation, and kind. A private field id is not this key. Handle
    /// checks run before any stored entry is replaced.
    pub fn set_closure_key_edge(
        &mut self,
        from: TableRef,
        key: ClosureRef,
        to: TableRef,
    ) -> Result<(), HeapError> {
        self.require_closure(key)?;
        self.write_table_edge(from, EdgeKey::closure_key(key), to)
    }

    /// Writes one string under a closure identity key, in the same record.
    ///
    /// Nil removal stays on [`Self::clear_closure_key`]. A refused handle does
    /// not replace an existing entry.
    pub fn set_closure_key_scalar(
        &mut self,
        from: TableRef,
        key: ClosureRef,
        value: Value,
    ) -> Result<(), HeapError> {
        debug_assert!(matches!(value, Value::String(_)));
        self.require_live(from)?;
        self.require_closure(key)?;
        self.write_edge(from, EdgeKey::closure_key(key), EdgeValue::Scalar(value))
    }

    /// Writes one boolean, binary64, string, or bytes value under a bare userdata key.
    ///
    /// Nil removes that record through [`Self::clear_edge`]. It does not store
    /// a cursor gap, and a missing key allocates nothing. An integer, array,
    /// map, callable, or any other carrier is [`HeapError::WrongKind`] and
    /// leaves the table unchanged.
    ///
    /// The key is an object record with userdata kind. It is not a table key
    /// and not a numeric key. Handle checks run before the gray and published
    /// tail gates, and those gates run before value classification. A bad
    /// handle does not write and does not depend on phase. Nil uses the same
    /// gates. This write has no edge barrier, so a paused mark or saved tail
    /// is refused before the record changes.
    pub fn set_userdata_key_scalar(
        &mut self,
        from: TableRef,
        key: UserdataRef,
        value: Value,
    ) -> Result<(), HeapError> {
        self.require_live(from)?;
        self.require_userdata(key)?;
        self.deny_unbarriered()?;
        let stored = EdgeKey::userdata_key(key);
        match value {
            Value::Null => self.clear_edge(from, &stored),
            Value::Bool(_) | Value::Float(_) | Value::String(_) | Value::Bytes(_) => {
                self.write_edge(from, stored, EdgeValue::Scalar(value))
            }
            _ => Err(HeapError::WrongKind),
        }
    }

    /// Reads the scalar stored under a bare userdata key.
    ///
    /// A dead or reused key is `StaleHandle`. A stored userdata or other
    /// internal target is `WrongKind`, not a Core number or table.
    pub fn userdata_key_value(&self, from: TableRef, key: UserdataRef) -> Result<Value, HeapError> {
        self.require_userdata(key)?;
        let key = EdgeKey::userdata_key(key);
        self.stored_value(from, |stored| stored == &key)
    }

    /// Writes one bare userdata under a bare userdata key.
    ///
    /// This is the same-object `t[u] = u` form for the weak `kv` evidence.
    /// Key and value keep their own roles: the key is not a guest cursor, and
    /// a value that is value-dead cannot be published as a gap under it.
    pub fn set_userdata_key_userdata(
        &mut self,
        from: TableRef,
        key: UserdataRef,
        value: UserdataRef,
    ) -> Result<(), HeapError> {
        self.require_live(from)?;
        self.require_userdata(key)?;
        self.require_userdata(value)?;
        self.deny_unbarriered()?;
        self.write_edge(
            from,
            EdgeKey::userdata_key(key),
            EdgeValue::Userdata {
                slot: value.slot(),
                generation: value.generation(),
            },
        )
    }

    /// Removes one closure-key record. Another closure, including one that
    /// shares this key's cell, is a different identity and stays.
    pub fn clear_closure_key(&mut self, from: TableRef, key: ClosureRef) -> Result<(), HeapError> {
        self.require_live(from)?;
        self.require_closure(key)?;
        let key = EdgeKey::closure_key(key);
        self.clear_edge(from, &key)
    }

    /// Reads a closure-key edge. The key domain, kind, and generation must
    /// still name that live closure.
    pub fn closure_key_edge(
        &self,
        from: TableRef,
        key: ClosureRef,
    ) -> Result<Option<TableRef>, HeapError> {
        self.require_closure(key)?;
        let key = EdgeKey::closure_key(key);
        self.read_table_edge(from, |stored| stored == &key)
    }

    /// Reads a closure-key edge as the guest value.
    ///
    /// A stored string is that string. A stored table is its issued carrier.
    pub fn closure_key_value(&self, from: TableRef, key: ClosureRef) -> Result<Value, HeapError> {
        self.require_closure(key)?;
        let key = EdgeKey::closure_key(key);
        self.stored_value(from, |stored| stored == &key)
    }

    /// Writes one table under a binary64 key, in the same record as a field.
    ///
    /// NaN is refused before any lookup or insert. An integer resource carrier
    /// is not a number key; callers pass `f64` only for `Value::Float`.
    pub fn set_number_edge(
        &mut self,
        from: TableRef,
        key: f64,
        to: TableRef,
    ) -> Result<(), HeapError> {
        let key = Self::number_key(key)?;
        self.write_table_edge(from, key, to)
    }

    /// Writes one bare userdata under a binary64 key.
    ///
    /// NaN is refused before any lookup. `+0` and `-0` select the same record.
    /// The value stays a userdata identity; readers must not return it as a
    /// table or a Core number. Handle checks run before the gray and published
    /// tail gates. This write has no edge barrier, so those gates refuse it
    /// before the record changes.
    pub fn set_number_userdata(
        &mut self,
        from: TableRef,
        key: f64,
        value: UserdataRef,
    ) -> Result<(), HeapError> {
        let key = Self::number_key(key)?;
        self.require_live(from)?;
        self.require_userdata(value)?;
        self.deny_unbarriered()?;
        self.write_edge(
            from,
            key,
            EdgeValue::Userdata {
                slot: value.slot(),
                generation: value.generation(),
            },
        )
    }

    /// Reads the userdata stored under a binary64 key.
    ///
    /// NaN reads as missing after the table is confirmed live. A stored table,
    /// closure, or cell is `WrongKind`. A scalar, including a weak-cleared
    /// cursor, is missing. This does not claim a guest `rawget`.
    pub fn number_userdata(
        &self,
        from: TableRef,
        key: f64,
    ) -> Result<Option<UserdataRef>, HeapError> {
        self.require_live(from)?;
        if key.is_nan() {
            return Ok(None);
        }
        let key = EdgeKey::number(key);
        match self.read_edge(from, |stored| stored == &key)? {
            Some(EdgeValue::Userdata { slot, generation }) => {
                Ok(Some(UserdataRef::userdata(self.domain, *slot, *generation)))
            }
            Some(EdgeValue::Scalar(_)) | None => Ok(None),
            Some(
                EdgeValue::Table { .. } | EdgeValue::Closure { .. } | EdgeValue::Upvalue { .. },
            ) => Err(HeapError::WrongKind),
        }
    }

    /// Writes one string or number under a binary64 key. Nil removal stays on
    /// [`Self::clear_number_edge`].
    ///
    /// The record is `EdgeValue::Scalar`, so the value class is not part of
    /// the key: the sequence border and the readers see the key and the stored
    /// value, never the class that produced it.
    pub fn set_number_scalar(
        &mut self,
        from: TableRef,
        key: f64,
        value: Value,
    ) -> Result<(), HeapError> {
        debug_assert!(matches!(value, Value::String(_) | Value::Float(_)));
        let key = Self::number_key(key)?;
        self.require_live(from)?;
        self.write_edge(from, key, EdgeValue::Scalar(value))
    }

    /// Appends the first numeric-scalar record while a Release tail is saved.
    ///
    /// The production dispatcher uses this narrow continuation for the first
    /// list-initializer key `1.0` on a marked receiver. [`Self::require_live`]
    /// runs first, so a stale or wrong-kind receiver is not reported as a
    /// missing tail. A missing tail is
    /// [`HeapError::SweepDenied`]. A tail outside Release, a tail whose
    /// selecting provenance is the private pending-finalizer slice, an
    /// owner in the unreleased dead suffix, a metatable, a nonempty owner chain,
    /// a key other than `1.0`, and a non-Float value are all
    /// [`HeapError::SweepPending`]. The
    /// origin is read from the saved tail before any mutation, so a
    /// finalizer-published Release never admits this continuation even when
    /// the target itself is eligible. A late table is unmarked but is not in
    /// the dead suffix. A full record quota is [`HeapError::EdgeCapacity`].
    ///
    /// The append uses the ordinary slot, link, and payload primitives. It
    /// does not call [`Self::ensure_sweep_open`], does not walk or reclaim a
    /// cursor gap, and does not move the tail cursor or phase, the mark
    /// count, the accounted roots, or the completed count. A scalar value
    /// needs no insertion barrier.
    pub(crate) fn set_first_published_number_scalar(
        &mut self,
        from: TableRef,
        key: f64,
        value: Value,
    ) -> Result<(), HeapError> {
        self.require_live(from)?;
        if key.is_nan() {
            return Err(HeapError::NanIndex);
        }
        let (phase, origin) = match self.sweep_tail.as_ref() {
            Some(tail) => (tail.phase(), tail.origin()),
            None => return Err(HeapError::SweepDenied),
        };
        if phase != sweep::TailPhase::Release || origin != TailOrigin::Ordinary {
            return Err(HeapError::SweepPending);
        }
        // In Release, an unmarked table can be either condemned or allocated
        // after publication. Only the unreleased dead suffix distinguishes them.
        if self.saved_tail_releases(from) {
            return Err(HeapError::SweepPending);
        }
        let slot = &self.slots[from.slot() as usize];
        if slot.metatable.is_some() {
            return Err(HeapError::SweepPending);
        }
        if slot.edge_head.is_some() || slot.edge_tail.is_some() {
            return Err(HeapError::SweepPending);
        }
        if !matches!(slot.carrier, Some(SlotCarrier::Table(_))) {
            return Err(HeapError::StaleHandle);
        }
        if key != 1.0 {
            return Err(HeapError::SweepPending);
        }
        if !matches!(value, Value::Float(_)) {
            return Err(HeapError::SweepPending);
        }
        if self.occupied_edges >= self.limits.edges {
            return Err(HeapError::EdgeCapacity);
        }
        let key = EdgeKey::number(key);
        let stored = EdgeValue::Scalar(value);
        let added = key_payload(&key) + value_payload(&stored);
        let index = self.take_edge_slot();
        self.edge_slots[index as usize].edge = Some(Edge { key, value: stored });
        self.append_tail(from.slot(), index);
        self.payload_bytes += added;
        self.occupied_edges += 1;
        self.live_edge_count += 1;
        self.note_mode_pointer(from.slot(), index);
        self.note_edge_peak();
        Ok(())
    }

    /// Removes one binary64 record. A NaN write is an error and does not delete.
    pub fn clear_number_edge(&mut self, from: TableRef, key: f64) -> Result<(), HeapError> {
        let key = Self::number_key(key)?;
        self.require_live(from)?;
        self.clear_edge(from, &key)
    }

    /// Reads a binary64 key. NaN reads nil after the table is confirmed live.
    /// `+0` and `-0` select the same record.
    pub fn number_value(&self, from: TableRef, key: f64) -> Result<Value, HeapError> {
        self.require_live(from)?;
        if key.is_nan() {
            return Ok(Value::Null);
        }
        let key = EdgeKey::number(key);
        self.stored_value(from, |stored| stored == &key)
    }

    /// First raw sequence border of this issued table.
    ///
    /// One walk of the owner's chain copies positive finite integer keys into
    /// a buffer. That buffer is at most the owner's degree, and the degree
    /// cannot exceed the edge quota, so a huge key does not size it. Strings,
    /// object keys, private fields, and cursor gaps are ignored. The walk does
    /// not read a metatable, use ordinary lookup, collect, or modify the chain.
    /// The length is not cached.
    ///
    /// A contiguous prefix returns that length. Several legal borders resolve
    /// to the first border of the prefix that starts at 1. No key 1 means 0.
    /// This is not a border that depends on table capacity or insert history.
    pub fn raw_sequence_len(&self, table: TableRef) -> Result<f64, HeapError> {
        self.require_live(table)?;
        Ok(f64::from(self.raw_sequence_border(table.slot())))
    }

    fn raw_sequence_border(&self, owner: u32) -> u32 {
        let cap = self.limits.edges;
        let mut keys = Vec::new();
        let mut cursor = self
            .slots
            .get(owner as usize)
            .and_then(|slot| slot.edge_head);
        while let Some(index) = cursor {
            let record = &self.edge_slots[index as usize];
            let edge = record
                .edge
                .as_ref()
                .expect("owner chain holds an occupied record");
            cursor = record.next;
            if edge.value.is_cursor_gap() {
                continue;
            }
            let Some(key) = sequence_index(&edge.key, cap) else {
                continue;
            };
            keys.push(key);
        }
        keys.sort_unstable();
        let mut expect = 1u32;
        for key in keys {
            if key == expect {
                if expect == cap {
                    return expect;
                }
                expect += 1;
            } else if key > expect {
                break;
            }
        }
        expect - 1
    }

    fn number_key(key: f64) -> Result<EdgeKey, HeapError> {
        if key.is_nan() {
            return Err(HeapError::NanIndex);
        }
        Ok(EdgeKey::number(key))
    }

    fn clear_edge(&mut self, from: TableRef, key: &EdgeKey) -> Result<(), HeapError> {
        debug_assert!(self.require_live(from).is_ok());
        self.ensure_field_write_open(from, key, None)?;
        self.unlink_key_open(from.slot(), key);
        Ok(())
    }

    fn write_table_edge(
        &mut self,
        from: TableRef,
        key: EdgeKey,
        to: TableRef,
    ) -> Result<(), HeapError> {
        self.require_live(from)?;
        self.require_live(to)?;
        self.write_edge(
            from,
            key,
            EdgeValue::Table {
                slot: to.slot(),
                generation: to.generation(),
            },
        )
    }

    fn write_edge(
        &mut self,
        from: TableRef,
        key: EdgeKey,
        value: EdgeValue,
    ) -> Result<(), HeapError> {
        debug_assert!(self.require_live(from).is_ok());
        self.ensure_field_write_open(from, &key, Some(&value))?;
        self.write_from_open(from.slot(), key, value)
    }

    fn write_from(
        &mut self,
        from_slot: u32,
        key: EdgeKey,
        value: EdgeValue,
    ) -> Result<(), HeapError> {
        self.ensure_sweep_open()?;
        self.write_from_open(from_slot, key, value)
    }

    fn write_from_open(
        &mut self,
        from_slot: u32,
        key: EdgeKey,
        value: EdgeValue,
    ) -> Result<(), HeapError> {
        if let Some(index) = self.find_key(from_slot, &key) {
            self.replace_edge_value(from_slot, index, value);
            return Ok(());
        }
        // A tail owns the published graph. A late insertion may reuse an
        // empty record but may not reclaim a cursor gap from another owner.
        if self.occupied_edges >= self.limits.edges
            && (self.has_sweep_tail() || self.close_publish.is_some() || !self.reclaim_cursor_gap())
        {
            return Err(HeapError::EdgeCapacity);
        }
        self.insert_edge_with_room(from_slot, key, value);
        Ok(())
    }

    // The caller has proved absence and room. This primitive does not reclaim
    // cursor gaps or run recoverable admission checks midway through a commit.
    fn insert_edge_with_room(&mut self, from_slot: u32, key: EdgeKey, value: EdgeValue) {
        debug_assert!(self.occupied_edges < self.limits.edges);
        // A new live entry can add both a key and a value to the traced graph.
        let (key_target, value_target) = if self.mark.is_some() && !value.is_cursor_gap() {
            (key.target(), value.target())
        } else {
            (None, None)
        };
        let added = key_payload(&key) + value_payload(&value);
        let index = self.take_edge_slot();
        self.edge_slots[index as usize].edge = Some(Edge { key, value });
        self.append_tail(from_slot, index);
        self.payload_bytes += added;
        self.occupied_edges += 1;
        self.live_edge_count += 1;
        self.note_mode_pointer(from_slot, index);
        self.note_edge_peak();
        if key_target.is_some() || value_target.is_some() {
            self.barrier_table_write(from_slot, index, key_target, value_target);
        }
    }

    /// Drops one valueless cursor so a real edge can use that storage.
    /// Lua does not keep an old cursor valid across this structural change.
    /// The search is one owner-chain walk and stops at the first gap. The
    /// removal uses the same unlink as an explicit delete.
    fn reclaim_cursor_gap(&mut self) -> bool {
        for owner in 0..self.slots.len() {
            let mut prev = None;
            let mut cursor = self.slots[owner].edge_head;
            while let Some(index) = cursor {
                let next = self.edge_slots[index as usize].next;
                let gap = self.edge_slots[index as usize]
                    .edge
                    .as_ref()
                    .is_some_and(|edge| edge.value.is_cursor_gap());
                if gap {
                    self.unlink_at(owner as u32, prev, index);
                    return true;
                }
                prev = Some(index);
                cursor = next;
            }
        }
        false
    }

    /// Drops every valueless cursor the existing one-gap reclaim can see.
    /// A saved mark or a published sweep tail owns the graph, so this refuses
    /// rather than unlinking under that owner. It does not allocate a node and
    /// does not close a token.
    pub(crate) fn compact_cursor_gaps(&mut self) -> u32 {
        if self.has_sweep_tail() || self.mark.is_some() {
            return 0;
        }
        let mut freed = 0u32;
        while self.reclaim_cursor_gap() {
            freed = freed.saturating_add(1);
        }
        freed
    }

    /// Reads the table target of a direct field through either alias of `from`.
    pub fn edge(&self, from: TableRef, key: u32) -> Result<Option<TableRef>, HeapError> {
        let key = EdgeKey::Field(key);
        self.read_table_edge(from, |stored| stored == &key)
    }

    /// Reads a Lua string key as a table target. `__mode` is the reserved field.
    ///
    /// The name is borrowed for the comparison. This does not construct a key.
    pub fn named_edge(&self, from: TableRef, name: &str) -> Result<Option<TableRef>, HeapError> {
        self.read_table_edge(from, |stored| stored.matches_name(name))
    }

    /// Reads a Lua string key as the stored guest value, or nil when absent.
    ///
    /// The name is borrowed for the comparison. This does not construct a key.
    /// A cloned string in the returned value is the stored scalar, not the lookup.
    pub fn named_value(&self, from: TableRef, name: &str) -> Result<Value, HeapError> {
        self.stored_value(from, |stored| stored.matches_name(name))
    }

    /// Next raw entry of `table` after `cursor`, in owner-chain order.
    ///
    /// `Value::Null` starts at the first valued edge. `None` is the end: one
    /// nil, not an empty pair. A weak-cleared entry keeps its key in that order
    /// with no value, so `rawget` is nil, a fresh `next` skips it, and `next`
    /// with that key continues at the next valued entry or one nil at the end.
    /// A missing key and a non-guest key are errors, not the end and not a
    /// restart. An explicit removal drops the key. A later write of the same
    /// key reuses that record in place. A new key, including a key that was
    /// deleted, appends at the tail even when the record reuses a low slot.
    /// Inserting a different key may drop an old cursor when edge storage is
    /// full; Lua does not keep cursors across that change. This walks the
    /// owner's chain. It does not allocate another table and does not read a
    /// metamethod.
    pub fn next_guest(
        &self,
        table: TableRef,
        cursor: &Value,
    ) -> Result<Option<(Value, Value)>, HeapError> {
        self.require_live(table)?;
        let slot = table.slot();
        match cursor {
            Value::Null => self.next_after(slot, None),
            Value::Bool(_) => Err(HeapError::NextUnsupported),
            Value::String(name) => self.next_after(slot, Some(NextCursor::Name(name.as_str()))),
            Value::Float(number) => {
                if number.is_nan() {
                    return Err(HeapError::NanIndex);
                }
                let bits = if *number == 0.0 { 0 } else { number.to_bits() };
                self.next_after(slot, Some(NextCursor::Number(bits)))
            }
            other => match self.guest_class(other) {
                GuestClass::Table(key) => {
                    self.require_live(key)?;
                    self.next_after(
                        slot,
                        Some(NextCursor::Object {
                            slot: key.slot(),
                            generation: key.generation(),
                            kind: key.kind(),
                        }),
                    )
                }
                _ => Err(HeapError::NextUnsupported),
            },
        }
    }

    fn next_after(
        &self,
        slot: u32,
        cursor: Option<NextCursor<'_>>,
    ) -> Result<Option<(Value, Value)>, HeapError> {
        let Some(index) = self.scan_after(slot, cursor, |edge| !edge.value.is_cursor_gap())? else {
            return Ok(None);
        };
        let edge = self.edge_slots[index as usize]
            .edge
            .as_ref()
            .expect("owner chain holds an occupied record");
        Ok(Some((
            self.guest_key(&edge.key)?,
            self.guest_edge_value(&edge.value)?,
        )))
    }

    /// True when no entry `next` would report exists on this table.
    ///
    /// This is the emptiness half of [`Self::next_guest`], and it answers the
    /// one question `next(t) == nil` asks: is there a guest key at all. It
    /// reuses the same owner-chain walk and stops at the first record whose key
    /// is a guest key and whose value is not a weak-cleared cursor gap. Neither
    /// the key nor the value is decoded, so a userdata, table, closure or cell
    /// value cannot decide the answer and cannot make it an error.
    ///
    /// A reserved field, a closure key, or a userdata key is not a guest key,
    /// so a table that carries only those is empty: a guest program cannot
    /// name them and Lua would not report them. The handle and its generation
    /// are checked first, so a stale table is [`HeapError::StaleHandle`] rather
    /// than empty.
    pub fn next_guest_empty(&self, table: TableRef) -> Result<bool, HeapError> {
        self.require_live(table)?;
        Ok(self
            .scan_after(table.slot(), None, |edge| {
                edge.key.is_guest_key() && !edge.value.is_cursor_gap()
            })?
            .is_none())
    }

    /// The first record on `slot`'s owner chain, in chain order, that survives
    /// the cursor and satisfies `keep`.
    ///
    /// One owner-chain walk. `cursor` names the record whose successors are
    /// considered: `None` starts at the head, and a cursor that never matches
    /// is [`HeapError::NextCursorMissing`]. `keep` sees the record and is the
    /// only part of the query that differs between `next` and emptiness; no key
    /// or value is decoded here.
    fn scan_after(
        &self,
        slot: u32,
        cursor: Option<NextCursor<'_>>,
        keep: impl Fn(&Edge) -> bool,
    ) -> Result<Option<u32>, HeapError> {
        let mut passed = cursor.is_none();
        let mut index = self
            .slots
            .get(slot as usize)
            .and_then(|owner| owner.edge_head);
        while let Some(current) = index {
            let record = &self.edge_slots[current as usize];
            let edge = record
                .edge
                .as_ref()
                .expect("owner chain holds an occupied record");
            index = record.next;
            if !passed {
                if cursor
                    .as_ref()
                    .is_some_and(|cursor| cursor.matches(&edge.key))
                {
                    passed = true;
                }
                continue;
            }
            if keep(edge) {
                return Ok(Some(current));
            }
        }
        if !passed {
            return Err(HeapError::NextCursorMissing);
        }
        Ok(None)
    }

    fn guest_key(&self, key: &EdgeKey) -> Result<Value, HeapError> {
        match key {
            EdgeKey::Field(field) if *field == Self::MODE_FIELD => Ok(Value::string("__mode")),
            EdgeKey::Field(_) => Err(HeapError::NextUnsupported),
            EdgeKey::Utf8(text) => Ok(Value::string(text)),
            EdgeKey::Bytes(bytes) => Ok(Value::bytes(bytes.clone())),
            EdgeKey::Bool(value) => Ok(Value::Bool(*value)),
            EdgeKey::Number(bits) => Ok(Value::Float(f64::from_bits(*bits))),
            EdgeKey::Object {
                slot,
                generation,
                kind: HandleKind::Table,
            } => self.issued_value(TableRef::table(self.domain, *slot, *generation)),
            EdgeKey::Object { .. } => Err(HeapError::NextUnsupported),
        }
    }

    fn guest_edge_value(&self, value: &EdgeValue) -> Result<Value, HeapError> {
        match value {
            EdgeValue::Scalar(value) => Ok(value.clone()),
            EdgeValue::Table { slot, generation } => {
                self.issued_value(TableRef::table(self.domain, *slot, *generation))
            }
            EdgeValue::Closure { .. } | EdgeValue::Upvalue { .. } | EdgeValue::Userdata { .. } => {
                Err(HeapError::NextUnsupported)
            }
        }
    }

    /// Reads an object-key edge. The key generation must still be that live slot.
    pub fn object_edge(
        &self,
        from: TableRef,
        key: TableRef,
    ) -> Result<Option<TableRef>, HeapError> {
        self.require_live(key)?;
        let key = EdgeKey::object(key);
        self.read_table_edge(from, |stored| stored == &key)
    }

    /// Reads an object-key edge as the guest value.
    ///
    /// A stored string is that string. It is not decoded as a table token.
    pub fn object_value(&self, from: TableRef, key: TableRef) -> Result<Value, HeapError> {
        self.require_live(key)?;
        let key = EdgeKey::object(key);
        self.stored_value(from, |stored| stored == &key)
    }

    fn stored_value(
        &self,
        from: TableRef,
        matches_key: impl Fn(&EdgeKey) -> bool,
    ) -> Result<Value, HeapError> {
        match self.read_edge(from, matches_key)? {
            Some(EdgeValue::Table { slot, generation }) => {
                self.issued_value(TableRef::table(self.domain, *slot, *generation))
            }
            Some(EdgeValue::Scalar(value)) => Ok(value.clone()),
            Some(
                EdgeValue::Closure { .. } | EdgeValue::Upvalue { .. } | EdgeValue::Userdata { .. },
            ) => Err(HeapError::WrongKind),
            None => Ok(Value::Null),
        }
    }

    fn read_table_edge(
        &self,
        from: TableRef,
        matches_key: impl Fn(&EdgeKey) -> bool,
    ) -> Result<Option<TableRef>, HeapError> {
        match self.read_edge(from, matches_key)? {
            Some(EdgeValue::Table { slot, generation }) => {
                Ok(Some(TableRef::table(self.domain, *slot, *generation)))
            }
            Some(EdgeValue::Scalar(_)) | None => Ok(None),
            Some(
                EdgeValue::Closure { .. } | EdgeValue::Upvalue { .. } | EdgeValue::Userdata { .. },
            ) => Err(HeapError::WrongKind),
        }
    }

    fn stored_from(&self, from_slot: u32, key: &EdgeKey) -> Option<&EdgeValue> {
        let index = self.find_key(from_slot, key)?;
        self.edge_slots[index as usize]
            .edge
            .as_ref()
            .map(|edge| &edge.value)
    }

    /// One raw stored value under a Lua string key through the owner's chain.
    ///
    /// A missing key returns `None`; a stored `Value::Null` gap still returns a
    /// value record, so the caller can tell an absent field from a true
    /// stored-nil gap. This does not consult `__index`, a metatable, or the
    /// selection cache, and it does not construct a key. The owner-chain walk
    /// is linear in that owner's stored edge count.
    fn raw_named_value(&self, owner: u32, name: &str) -> Option<&EdgeValue> {
        let index = self.find_matching(owner, |key| key.matches_name(name))?;
        self.edge_slots
            .get(index as usize)?
            .edge
            .as_ref()
            .map(|edge| &edge.value)
    }

    /// One walk of the owner's chain. The predicate selects the stored key.
    /// This does not build another table.
    fn read_edge(
        &self,
        from: TableRef,
        matches_key: impl Fn(&EdgeKey) -> bool,
    ) -> Result<Option<&EdgeValue>, HeapError> {
        self.require_live(from)?;
        let Some(index) = self.find_matching(from.slot(), matches_key) else {
            return Ok(None);
        };
        Ok(self.edge_slots[index as usize]
            .edge
            .as_ref()
            .map(|edge| &edge.value))
    }

    /// Sets or clears the metatable ref. A table target is not encoded as a
    /// field key. Replacing one ref does not allocate another record. This
    /// does not reject a cycle.
    pub fn set_metatable(
        &mut self,
        owner: TableRef,
        mt: Option<TableRef>,
    ) -> Result<(), HeapError> {
        self.require_live(owner)?;
        if let Some(target) = mt {
            self.require_live(target)?;
        }
        self.ensure_sweep_open()?;
        let old_tuple = self.slots[owner.slot() as usize].metatable;
        let new_tuple = mt.map(|target| (target.slot(), target.generation()));
        // A metatable first attached while mutation is open can have a direct
        // `__mode` that the reset walk never read: with no metatable attached
        // at Reset, the walk parses nothing. Register that read before the
        // owner can be opened, and let the transition check below see the
        // queued parse as unknown rather than as a strong default.
        if let Some(target) = mt {
            self.note_attached_mode(target.slot(), target.generation());
        }
        let rescan = self.needs_owner_rescan(owner.slot(), old_tuple, new_tuple);
        let had = old_tuple.is_some();
        if had != new_tuple.is_some() {
            if new_tuple.is_some() {
                self.metatable_edges = self.metatable_edges.saturating_add(1);
            } else {
                self.metatable_edges = self.metatable_edges.saturating_sub(1);
            }
        }
        self.slots[owner.slot() as usize].metatable = new_tuple;
        if rescan {
            self.schedule_owner_rescan(owner.slot());
        }
        if let Some(target) = mt {
            self.barrier_strong_metatable(owner.slot(), target.slot(), target.generation());
        }
        Ok(())
    }

    /// Reads the stored metatable ref. The caller loads the canonical carrier.
    pub fn metatable(&self, owner: TableRef) -> Result<Option<TableRef>, HeapError> {
        self.require_live(owner)?;
        Ok(self.slots[owner.slot() as usize]
            .metatable
            .map(|(slot, generation)| TableRef::table(self.domain, slot, generation)))
    }

    /// Installs the already checked callable on a bare userdata and fresh table.
    /// No collection phase or finalizer queue is entered here.
    pub(crate) fn install_userdata_gc(
        &mut self,
        userdata: UserdataRef,
        metatable: TableRef,
        callable: Arc<CallableValue>,
    ) -> Result<(), HeapError> {
        self.require_userdata(userdata)?;
        self.require_live(metatable)?;
        self.deny_unbarriered()?;
        if self.userdata_metatable(userdata)?.is_some()
            || self.slots[metatable.slot() as usize].metatable.is_some()
            || self.slots[metatable.slot() as usize].edge_head.is_some()
        {
            return Err(HeapError::AlreadyInstalled);
        }
        // Ensure the new edge can be written without reclaiming an unrelated
        // cursor gap. The checked handles and phase stay valid for both writes.
        if self.occupied_edges >= self.limits.edges {
            return Err(HeapError::EdgeCapacity);
        }
        let closure = self.alloc_closure()?;
        self.slots[closure.slot() as usize].carrier = Some(SlotCarrier::Callable(callable));
        self.set_named_closure(metatable, "__gc", closure)?;
        self.set_userdata_metatable(userdata, Some(metatable))
    }

    /// Publish the exact Core closures and their single lexical capture as
    /// Lua GC edges. The Core environment itself is not a Lua heap root.
    pub(crate) fn install_table_iteration(
        &mut self,
        meta: TableRef,
        field: &'static str,
        hook: Arc<CallableValue>,
        step: Arc<CallableValue>,
    ) -> Result<(), HeapError> {
        self.check_table_field_idle()?;
        self.require_live(meta)?;
        let slot = &self.slots[meta.slot() as usize];
        if slot.metatable.is_some() || slot.edge_head.is_some() {
            return Err(HeapError::AlreadyInstalled);
        }
        let grow = 3usize.saturating_sub(self.free_list.len());
        if self.slots.len().saturating_add(grow) > self.limits.nodes as usize {
            return Err(HeapError::NodeCapacity);
        }
        if grow != 0 && self.limits.max_generation == 0 {
            return Err(HeapError::GenerationExhausted);
        }
        if self.occupied_edges.saturating_add(3) > self.limits.edges {
            return Err(HeapError::EdgeCapacity);
        }
        let hook_id = self.alloc_closure()?;
        let step_id = self.alloc_closure()?;
        let cell = self.alloc_upvalue()?;
        self.slots[hook_id.slot() as usize].carrier = Some(SlotCarrier::Callable(hook));
        self.slots[step_id.slot() as usize].carrier = Some(SlotCarrier::Callable(step));
        self.insert_edge_with_room(
            hook_id.slot(),
            EdgeKey::Field(UPVALUE_EDGE),
            EdgeValue::Upvalue {
                slot: cell.slot(),
                generation: cell.generation(),
            },
        );
        self.insert_edge_with_room(
            cell.slot(),
            EdgeKey::Field(CURRENT_EDGE),
            EdgeValue::Closure {
                slot: step_id.slot(),
                generation: step_id.generation(),
            },
        );
        self.set_named_closure(meta, field, hook_id)
    }

    /// Store a certified, capture-free length callback on a fresh ordinary
    /// metatable. No parked collector phase or cursor gap may be changed.
    pub(crate) fn install_table_length(
        &mut self,
        meta: TableRef,
        callable: Arc<CallableValue>,
    ) -> Result<ClosureRef, HeapError> {
        self.require_live(meta)?;
        self.deny_unbarriered()?;
        self.ensure_sweep_open()?;
        let slot = &self.slots[meta.slot() as usize];
        if slot.metatable.is_some() || slot.edge_head.is_some() {
            return Err(HeapError::AlreadyInstalled);
        }
        if self.occupied_edges >= self.limits.edges {
            return Err(HeapError::EdgeCapacity);
        }
        let closure = self.alloc_closure()?;
        self.slots[closure.slot() as usize].carrier = Some(SlotCarrier::Callable(callable));
        self.set_named_closure(meta, "__len", closure)?;
        Ok(closure)
    }

    /// Attaches or clears one metatable reference on a typed userdata.
    ///
    /// This is the minimal fixture wiring for the private pending-finalizer
    /// slice, not a guest metamethod path. A userdata has no owner chain, so
    /// the reference is stored only in the one `metatable` tuple. The target
    /// must be a live table in this heap. A new attachment counts in
    /// `metatable_edges`, the same flag that lets reset parse direct
    /// `__mode` fields; a replacement that keeps the reference present does
    /// not change the count. A parked mark or a saved published tail is
    /// refused before the slot changes, matching the unbarriered
    /// `alloc_userdata` contract. The edge is strong: `open_owner` follows it
    /// when the userdata is marked, and the pending selection marks the
    /// selected userdata after the ordinary mark converges.
    pub(crate) fn set_userdata_metatable(
        &mut self,
        userdata: UserdataRef,
        mt: Option<TableRef>,
    ) -> Result<(), HeapError> {
        self.require_userdata(userdata)?;
        if let Some(target) = mt {
            self.require_live(target)?;
        }
        self.deny_unbarriered()?;
        let index = userdata.slot() as usize;
        let old = self.slots[index].metatable;
        let new = mt.map(|target| (target.slot(), target.generation()));
        if old.is_some() != new.is_some() {
            if new.is_some() {
                self.metatable_edges = self.metatable_edges.saturating_add(1);
            } else {
                self.metatable_edges = self.metatable_edges.saturating_sub(1);
            }
        }
        self.slots[index].metatable = new;
        Ok(())
    }

    pub(crate) fn set_metatable_production(
        &mut self,
        owner: TableRef,
        mt: Option<TableRef>,
    ) -> Result<(), HeapError> {
        self.require_live(owner)?;
        if let Some(target) = mt {
            self.require_live(target)?;
        }
        self.ensure_production_sweep_open()?;
        if !self.slot_not_condemned_for_production(owner.slot())
            || mt.is_some_and(|target| !self.slot_not_condemned_for_production(target.slot()))
        {
            return Err(HeapError::SweepPending);
        }
        let old_tuple = self.slots[owner.slot() as usize].metatable;
        let new_tuple = mt.map(|target| (target.slot(), target.generation()));
        if let Some(cp) = self.close_publish.as_ref() {
            let round = cp.mode_round();
            let rec = &mut self.slots[owner.slot() as usize];
            if rec.close_publish_mt_round != round {
                rec.close_publish_mt_round = round;
                rec.close_publish_mt = old_tuple;
            }
        }
        if let Some(target) = mt {
            self.note_attached_mode(target.slot(), target.generation());
        }
        let rescan = self.needs_owner_rescan(owner.slot(), old_tuple, new_tuple);
        let had = old_tuple.is_some();
        if had != new_tuple.is_some() {
            if new_tuple.is_some() {
                self.metatable_edges = self.metatable_edges.saturating_add(1);
            } else {
                self.metatable_edges = self.metatable_edges.saturating_sub(1);
            }
        }
        self.slots[owner.slot() as usize].metatable = new_tuple;
        if rescan {
            self.schedule_owner_rescan(owner.slot());
        }
        if let Some(target) = mt {
            self.barrier_strong_metatable(owner.slot(), target.slot(), target.generation());
        }
        Ok(())
    }

    pub(crate) fn set_userdata_metatable_production(
        &mut self,
        userdata: UserdataRef,
        mt: Option<TableRef>,
    ) -> Result<(), HeapError> {
        self.require_userdata(userdata)?;
        if let Some(target) = mt {
            self.require_live(target)?;
        }
        self.ensure_production_sweep_open()?;
        if !self.slot_not_condemned_for_production(userdata.slot())
            || mt.is_some_and(|target| !self.slot_not_condemned_for_production(target.slot()))
        {
            return Err(HeapError::SweepPending);
        }
        let index = userdata.slot() as usize;
        let old = self.slots[index].metatable;
        let new = mt.map(|target| (target.slot(), target.generation()));
        if old.is_some() != new.is_some() {
            if new.is_some() {
                self.metatable_edges = self.metatable_edges.saturating_add(1);
            } else {
                self.metatable_edges = self.metatable_edges.saturating_sub(1);
            }
        }
        self.slots[index].metatable = new;
        if let Some(target) = mt {
            self.barrier_strong_userdata_metatable(
                userdata.slot(),
                userdata.generation(),
                target.slot(),
                target.generation(),
            );
        }
        Ok(())
    }

    /// The metatable reference stored on one typed userdata.
    ///
    /// This is a raw slot read, not a guest `getmetatable`. A missing
    /// reference is `Ok(None)`.
    pub(crate) fn userdata_metatable(
        &self,
        userdata: UserdataRef,
    ) -> Result<Option<TableRef>, HeapError> {
        self.require_userdata(userdata)?;
        Ok(self.slots[userdata.slot() as usize]
            .metatable
            .map(|(slot, generation)| TableRef::table(self.domain, slot, generation)))
    }

    /// Reads the exact live graph installed by the production userdata seal.
    pub(super) fn installed_userdata_gc(
        &self,
        userdata: UserdataRef,
    ) -> Result<(TableRef, ClosureRef), HeapError> {
        let metatable = self
            .userdata_metatable(userdata)?
            .ok_or(HeapError::StaleHandle)?;
        self.require_live(metatable)?;
        let Some(EdgeValue::Closure { slot, generation }) =
            self.raw_named_value(metatable.slot(), "__gc")
        else {
            return Err(HeapError::WrongKind);
        };
        let closure = ClosureRef::closure(self.domain, *slot, *generation);
        self.require_closure(closure)?;
        Ok((metatable, closure))
    }

    pub(crate) fn finalizer_flags(&self, userdata: UserdataRef) -> Result<(bool, bool), HeapError> {
        self.require_userdata(userdata)?;
        let slot = &self.slots[userdata.slot() as usize];
        Ok((slot.pending_finalizer, slot.finalizer_settled))
    }

    pub(super) fn require_unstarted_release(&self) -> Result<(), HeapError> {
        let tail = self.sweep_tail.as_ref().ok_or(HeapError::SweepDenied)?;
        if tail.phase() != sweep::TailPhase::Release || tail.cursor() != 0 {
            return Err(HeapError::SweepPending);
        }
        Ok(())
    }

    /// A physical slot may still be awaiting release. Check mark retention
    /// separately, after the exact typed generations have been checked.
    pub(super) fn require_retained_finalizer_graph(
        &self,
        userdata: UserdataRef,
        metatable: TableRef,
        closure: ClosureRef,
    ) -> Result<(), HeapError> {
        if [userdata.slot(), metatable.slot(), closure.slot()]
            .into_iter()
            .all(|slot| Self::slot_marked(&self.slots[slot as usize].state))
        {
            Ok(())
        } else {
            Err(HeapError::StaleHandle)
        }
    }

    /// Clones the slot's issued carrier for a field read. This does not add a root.
    pub fn issued_value(&self, table: TableRef) -> Result<Value, HeapError> {
        self.require_live(table)?;
        let carrier = match self.slots[table.slot() as usize]
            .carrier
            .as_ref()
            .ok_or(HeapError::StaleHandle)?
        {
            SlotCarrier::Table(carrier) => carrier,
            SlotCarrier::Callable(_) => return Err(HeapError::StaleHandle),
        };
        Ok(Value::Array(Arc::clone(carrier)))
    }

    /// Test seam for a generation the production counter cannot reach in a
    /// unit. Entry still goes through `check_root_frame`.
    #[cfg(test)]
    pub(super) fn plant_next_frame_generation(&mut self, generation: u32) {
        self.next_frame_generation = generation;
    }

    /// Opens a root frame of `width` slots. Failure does not grow root storage.
    pub fn enter_roots(&mut self, width: u32) -> Result<RootFrameId, HeapError> {
        let frame = self.check_root_frame(width)?;
        self.ensure_sweep_open()?;
        let frame = self.install_root_frame(frame, &[]);
        self.root_frame_changed();
        Ok(frame)
    }

    fn check_root_frame(&self, width: u32) -> Result<Frame, HeapError> {
        if width == 0 {
            return Err(HeapError::StaleFrame);
        }
        let generation = self.next_frame_generation;
        // `saturating_add` would reissue `u32::MAX` at the same index. Refuse
        // before any root, frame, meter, or cursor write. A zero successor is
        // the same exhausted sentinel.
        if generation == 0 || generation.checked_add(1).is_none() {
            return Err(HeapError::GenerationExhausted);
        }
        let start = u32::try_from(self.roots.len()).map_err(|_| HeapError::RootCapacity)?;
        let end = start.checked_add(width).ok_or(HeapError::RootCapacity)?;
        if end > self.limits.roots {
            return Err(HeapError::RootCapacity);
        }
        let index = u32::try_from(self.frames.len()).map_err(|_| HeapError::RootCapacity)?;
        Ok(Frame {
            index,
            generation: self.next_frame_generation,
            start,
            width,
        })
    }

    fn install_root_frame(&mut self, frame: Frame, tables: &[TableRef]) -> RootFrameId {
        let Frame {
            index,
            generation,
            start,
            width,
        } = frame;
        debug_assert_eq!(self.roots.len(), start as usize);
        debug_assert_eq!(self.frames.len(), index as usize);
        debug_assert_eq!(self.next_frame_generation, generation);
        debug_assert!(tables.is_empty() || tables.len() == width as usize);
        self.roots.resize((start + width) as usize, None);
        for (slot, &table) in self.roots[start as usize..].iter_mut().zip(tables) {
            *slot = Some(Rooted::Table(table));
        }
        self.next_frame_generation = generation
            .checked_add(1)
            .expect("check_root_frame reserved a successor");
        self.frames.push(frame);
        self.note_root_peak();
        self.issued_frame(index, generation)
    }

    /// Read-only preflight. A condemned identity outranks frame capacity,
    /// even if finishing the ordinary tail would free that slot for reuse.
    pub(super) fn prepare_collect_roots<'a>(
        &self,
        tables: &'a [TableRef],
    ) -> Result<Option<CollectRoots<'a>>, HeapError> {
        if tables.is_empty() {
            return Ok(None);
        }
        for &table in tables {
            self.require_live(table)?;
            if self.saved_tail_releases(table) {
                return Err(HeapError::StaleHandle);
            }
        }
        let width = u32::try_from(tables.len()).map_err(|_| HeapError::RootCapacity)?;
        let frame = self.check_root_frame(width)?;
        Ok(Some(CollectRoots { frame, tables }))
    }

    /// After any admitted tail has completed, discard the parked mark before
    /// installing the temporary frame. The tail does not alter frame bounds
    /// or release any admitted table; there is no guest reentry in between.
    pub(super) fn install_collect_roots(
        &mut self,
        roots: Option<CollectRoots<'_>>,
    ) -> Option<RootFrameId> {
        debug_assert!(!self.has_sweep_tail());
        self.abandon_mark();
        if self.has_mark_cleanup() {
            self.clean_cancelled_mark(u64::MAX);
        }
        roots.map(|roots| self.install_root_frame(roots.frame, roots.tables))
    }

    /// The open top frame, if any.
    pub fn current_frame(&self) -> Option<RootFrameId> {
        self.frames
            .last()
            .map(|frame| self.issued_frame(frame.index, frame.generation))
    }

    /// Stores `handle` in an open frame. A closure uses [`Self::write_closure_root`].
    /// An upvalue uses [`Self::write_upvalue_root`]. The frame does not have to
    /// be the top frame; a stale id is refused.
    pub fn write_root(
        &mut self,
        frame: RootFrameId,
        slot: u32,
        handle: TableRef,
    ) -> Result<(), HeapError> {
        self.check_domain(frame)?;
        self.require_live(handle)?;
        self.store_root(frame, slot, Rooted::Table(handle))
    }

    /// Stores a closure in an open frame. Same vector and quota as a table root.
    ///
    /// A stale, foreign, or wrong-kind handle is refused before the slot changes.
    pub fn write_closure_root(
        &mut self,
        frame: RootFrameId,
        slot: u32,
        handle: ClosureRef,
    ) -> Result<(), HeapError> {
        self.check_domain(frame)?;
        self.require_closure(handle)?;
        self.store_root(frame, slot, Rooted::Closure(handle))
    }

    /// Stores an upvalue in an open frame. Same vector, quota, and collector
    /// as a table or closure root.
    ///
    /// The slot roots the cell. It does not copy or clear the current edge.
    /// A stale, foreign, or wrong-kind handle is refused before the slot changes.
    pub fn write_upvalue_root(
        &mut self,
        frame: RootFrameId,
        slot: u32,
        handle: UpvalueRef,
    ) -> Result<(), HeapError> {
        self.check_domain(frame)?;
        self.require_upvalue(handle)?;
        self.store_root(frame, slot, Rooted::Upvalue(handle))
    }

    /// Stores a bare userdata in an open frame. Same vector and quota as a
    /// table root.
    ///
    /// A stale, foreign, or wrong-kind handle is refused before the slot
    /// changes. The existing root barrier marks the node while mutation is
    /// open. This does not write an edge.
    pub fn write_userdata_root(
        &mut self,
        frame: RootFrameId,
        slot: u32,
        handle: UserdataRef,
    ) -> Result<(), HeapError> {
        self.check_domain(frame)?;
        self.require_userdata(handle)?;
        self.store_root(frame, slot, Rooted::Userdata(handle))
    }

    fn store_root(
        &mut self,
        frame: RootFrameId,
        slot: u32,
        rooted: Rooted,
    ) -> Result<(), HeapError> {
        let found = self.frame(frame)?;
        if slot >= found.width {
            return Err(HeapError::StaleFrame);
        }
        self.ensure_sweep_open()?;
        let index = found.start as usize + slot as usize;
        self.roots[index] = Some(rooted);
        self.note_parked_root_store(rooted);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn release_return_count_for_test(&mut self) -> &mut u64 {
        &mut self.release_return_count
    }

    pub(super) fn next_release_return_count(&self) -> Result<u64, HeapError> {
        self.release_return_count
            .checked_add(1)
            .ok_or(HeapError::ReleaseReturnCountOverflow)
    }

    /// Checks the saved Release phase and the direct caller's empty destination.
    pub(super) fn release_return_destination(
        &self,
        caller: RootFrameId,
        slot: u32,
    ) -> Result<usize, HeapError> {
        self.check_domain(caller)?;
        let tail = self.sweep_tail.as_ref().ok_or(HeapError::SweepDenied)?;
        if tail.phase() != sweep::TailPhase::Release {
            return Err(HeapError::SweepPending);
        }
        let Some(direct) = self.frames.len().checked_sub(2) else {
            return Err(HeapError::StaleFrame);
        };
        let found = &self.frames[direct];
        if found.index != caller.index || found.generation != caller.generation {
            return Err(HeapError::StaleFrame);
        }
        if slot >= found.width {
            return Err(HeapError::StaleFrame);
        }
        let index = found.start as usize + slot as usize;
        if self
            .roots
            .get(index)
            .ok_or(HeapError::StaleFrame)?
            .is_some()
        {
            return Err(HeapError::SweepPending);
        }
        Ok(index)
    }

    pub(super) fn require_active_release_suffix(&self) -> Result<(), HeapError> {
        let tail = self.sweep_tail.as_ref().ok_or(HeapError::SweepDenied)?;
        let cursor = tail.cursor();
        if tail.phase() != sweep::TailPhase::Release || cursor == 0 || cursor >= tail.dead_len() {
            return Err(HeapError::SweepPending);
        }
        Ok(())
    }

    /// The mark and heap binding do not establish that Core's token is open.
    pub(super) fn marked_release_token(&self, table: TableRef) -> Result<u64, HeapError> {
        let raw = self.published_token(table)?;
        if !Self::slot_marked(&self.slots[table.slot() as usize].state) {
            return Err(HeapError::SweepPending);
        }
        Ok(raw)
    }

    /// Commits the root, then the preflighted publication count. The ordinary
    /// writer would deny a saved tail; this handoff does not move the tail or
    /// charge any scan work.
    pub(super) fn store_release_caller_root(
        &mut self,
        caller: RootFrameId,
        slot: u32,
        table: TableRef,
        next_count: u64,
    ) -> Result<(), HeapError> {
        let index = self.release_return_destination(caller, slot)?;
        self.require_active_release_suffix()?;
        self.marked_release_token(table)?;
        self.roots[index] = Some(Rooted::Table(table));
        self.release_return_count = next_count;
        Ok(())
    }

    /// Committed automatic allocation-safepoint count. This is allocation
    /// progress, not collection work.
    pub(crate) fn safepoint_committed(&self) -> u64 {
        self.safepoint_committed
    }

    /// Every live issued table in this heap, in slot order. Test-only
    /// observation used to sample a graph without relying on which source
    /// register the compiler still holds. Reads no edge and performs no work.
    #[cfg(test)]
    pub(crate) fn live_table_refs(&self) -> Vec<TableRef> {
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| {
                matches!(slot.state, SlotState::Live { .. })
                    && matches!(slot.carrier, Some(SlotCarrier::Table(_)))
            })
            .map(|(index, slot)| TableRef::table(self.domain, index as u32, slot.generation))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn live_production_table_refs(&self) -> Vec<TableRef> {
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| {
                matches!(slot.state, SlotState::Live { .. })
                    && slot.kind == HandleKind::Table
                    && slot.token.is_some()
            })
            .map(|(index, slot)| TableRef::table(self.domain, index as u32, slot.generation))
            .collect()
    }

    /// Accrues one committed allocation before any pulse decision.
    pub(crate) fn note_safepoint_commit(&mut self) {
        self.safepoint_committed = self.safepoint_committed.saturating_add(1);
    }

    /// Clears the pending trigger after mark publication or cycle completion.
    /// A mark or tail that only advanced and paused keeps it armed.
    pub(crate) fn note_safepoint_served(&mut self) {
        self.safepoint_committed = 0;
    }

    /// Direct slot and edge storage room for the first numeric record on a
    /// freshly allocated table during a published Release tail. Reads only the
    /// quota counters; it does not allocate, open a write, or resume the tail.
    pub(crate) fn safepoint_direct_edge_room(&self) -> bool {
        self.occupied_edges < self.limits.edges
    }

    pub(crate) fn preflight_pack(&self, values: &[Option<&Value>]) -> Result<(), HeapError> {
        if self.sweep_tail.as_ref().is_some_and(|tail| {
            tail.phase() != sweep::TailPhase::Release || tail.origin() != TailOrigin::Ordinary
        }) {
            return Err(HeapError::SweepPending);
        }
        let required = values.iter().flatten().count() + 1;
        if required > (self.limits.edges - self.occupied_edges) as usize {
            return Err(HeapError::EdgeCapacity);
        }
        Ok(())
    }

    /// Preflight room for an atomic production `table.pack` transaction.
    /// Checks sweep availability, node slots (accounting for free list),
    /// root frame slots, and edge capacity without underflow when
    /// `occupied_edges > limits.edges`.
    pub(crate) fn preflight_stdlib_pack(
        &self,
        extra_nodes: u32,
        extra_roots: u32,
        extra_edges: u32,
    ) -> Result<(), HeapError> {
        self.ensure_production_sweep_open()?;
        if self.occupied_edges > self.limits.edges
            || self
                .occupied_edges
                .checked_add(extra_edges)
                .is_none_or(|total| total > self.limits.edges)
        {
            return Err(HeapError::EdgeCapacity);
        }
        let need_grow = (extra_nodes as usize).saturating_sub(self.free_list.len());
        if need_grow > 0
            && (self.slots.len() > self.limits.nodes as usize
                || self
                    .slots
                    .len()
                    .checked_add(need_grow)
                    .is_none_or(|total| total > self.limits.nodes as usize))
        {
            return Err(HeapError::NodeCapacity);
        }
        if extra_roots > 0 {
            self.root_batch_fits(extra_roots as usize)?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn table_handle_from_parts(
        &self,
        slot: u32,
        generation: u32,
    ) -> Result<TableRef, HeapError> {
        let handle = TableRef::table(self.domain, slot, generation);
        self.require_live(handle)?;
        Ok(handle)
    }

    /// Complete a preflighted pack immediately after publishing its empty table.
    /// The new issued handle is live. A late table is unmarked and outside the
    /// unreleased dead suffix; preflight admitted only ordinary Release. The
    /// distinct, finite one-based numeric keys and ordinary `n` take the scalar
    /// write path. Direct quota covers every insert, so no gap reclamation or
    /// capacity failure is possible; scalar keys/values require no mark barrier.
    pub(crate) fn fill_pack(&mut self, table: TableRef, values: &[Option<&Value>]) {
        for (index, value) in values.iter().enumerate() {
            if let Some(value) = value {
                self.set_number_scalar(table, (index + 1) as f64, (*value).clone())
                    .expect("preflighted fresh pack numeric entry");
            }
        }
        self.set_named_scalar(table, "n", Value::Float(values.len() as f64))
            .expect("preflighted fresh pack count");
    }

    /// Validates the exact issued root packet plus reserved result room before
    /// any allocation or GC effect.
    ///
    /// The result table is one more entry in the same root batch, so the frame
    /// width, the packet and the result are charged together. An empty frame
    /// therefore admits 15 packet roots plus the result and refuses 16 plus
    /// the result. Each packet entry must name a live issued table and no
    /// duplicate identity is admitted. Read-only: no handle is written, no
    /// mark opened, no scan work charged.
    pub(crate) fn safepoint_roots_fit(&self, roots: &[TableRef]) -> Result<(), HeapError> {
        let packet = roots.len().checked_add(1).ok_or(HeapError::RootCapacity)?;
        self.root_batch_fits(packet)?;
        let mut seen = Vec::with_capacity(roots.len());
        for root in roots {
            self.require_live(*root)?;
            if seen
                .iter()
                .any(|(slot, generation)| *slot == root.slot() && *generation == root.generation())
            {
                return Err(HeapError::RootCapacity);
            }
            seen.push((root.slot(), root.generation()));
        }
        Ok(())
    }

    /// The O(1) physical work bound for one pulse on this exact heap state.
    ///
    /// The caller runs this after the allocation committed, so the physical
    /// slot count already includes the slot that just landed: a graph growing
    /// from 31 to 32 slots with an empty free list reports 32 and is admitted,
    /// and only a thirty-third slot is refused. Retired and free records still
    /// count because the close and Owners passes index the physical vector.
    /// This scans nothing and allocates nothing.
    pub(crate) fn safepoint_work_bound(&self) -> SafepointWorkBound {
        let physical = u32::try_from(self.slots.len()).unwrap_or(u32::MAX);
        SafepointWorkBound {
            slot_records: physical,
            edge_records: self.occupied_edges,
            slot_passes: 4,
            token_closes: physical,
        }
    }

    /// One ordinary private pulse may be attempted only when every work
    /// component of [`Self::safepoint_work_bound`] is within the small bound
    /// and a Release write path exists. A pre-existing tail, a graph above the
    /// slot/edge work bound, or no direct edge record for the following first
    /// write refuses the attempt before any scan, close, publication or mark.
    pub(crate) fn safepoint_pulse_preflight(&self) -> Result<SafepointWorkBound, HeapError> {
        if self.sweep_tail.is_some() {
            return Err(HeapError::SweepPending);
        }
        // A saved mark is never stored in Done; the done phase exists only
        // inside a pulse that immediately returns its snapshot. So any saved
        // mark, or no mark at all (the owner then opens a fresh one), is a
        // phase this pulse can advance.
        let bound = self.safepoint_work_bound();
        // The direct-edge room gate is checked first so its refusal is
        // distinguishable from the slot/edge count bound: the following first
        // numeric write needs one occupied record of room.
        if !self.safepoint_direct_edge_room() {
            return Err(HeapError::EdgeCapacity);
        }
        if bound.slot_records > SAFEPOINT_GRAPH_SLOT_BOUND
            || bound.edge_records > SAFEPOINT_GRAPH_EDGE_BOUND
        {
            return Err(HeapError::MarkDenied);
        }
        Ok(bound)
    }

    /// Physical free-slot records. Test-only O(1) read used to prove that a
    /// graph grows an empty free list rather than reusing a released record.
    #[cfg(test)]
    pub(crate) fn free_slot_count(&self) -> usize {
        self.free_list.len()
    }

    /// Physical reservation state, the next free slot, and committed late count.
    #[cfg(test)]
    pub(crate) fn late_rollback_state(
        &self,
        index: u32,
    ) -> ((bool, u32, bool, bool), Option<u32>, u32) {
        let slot = &self.slots[index as usize];
        (
            (
                matches!(slot.state, SlotState::Free),
                slot.generation,
                slot.carrier.is_some(),
                slot.token.is_some(),
            ),
            self.free_list.last().copied(),
            self.sweep_tail.as_ref().expect("saved tail").late_nodes(),
        )
    }

    /// The current scheduler record. A copy; reads no graph.
    pub(crate) fn scheduler_state(&self) -> SchedulerState {
        self.scheduler
    }

    /// Stores `pause` and returns the previous value.
    pub(crate) fn scheduler_set_pause(&mut self, pause: u32) -> u32 {
        let previous = self.scheduler.pause;
        self.scheduler.pause = pause;
        previous
    }

    /// Stores `stepmul` and returns the previous value.
    pub(crate) fn scheduler_set_stepmul(&mut self, stepmul: u32) -> u32 {
        let previous = self.scheduler.stepmul;
        self.scheduler.stepmul = stepmul;
        previous
    }

    /// Guest `stop`: the threshold sentinel, no other field changes.
    pub(crate) fn scheduler_stop(&mut self) {
        self.scheduler.threshold = LJ_MAX_MEM;
    }

    /// Guest `restart(data)`: a pause-scaled threshold only for `-1`,
    /// otherwise the current total. Advances nothing.
    pub(crate) fn scheduler_restart(&mut self, data: i32) {
        let total = self.logical_bytes();
        self.scheduler.threshold = if data == -1 {
            (total / 100).saturating_mul(u64::from(self.scheduler.pause))
        } else {
            total
        };
        self.scheduler.logical_total = total;
    }

    /// Guest `step(data)`: the converted `int32` is sign-extended and shifted
    /// left 10, then the threshold is `total - a` (or zero when `a > total`).
    pub(crate) fn scheduler_step_threshold(&mut self, data: i32) {
        let allowance = ((i64::from(data)) << 10) as u64;
        let total = self.logical_bytes();
        self.scheduler.threshold = total.saturating_sub(allowance);
        self.scheduler.logical_total = total;
    }

    /// Automatic due test: the finalizer bracket must be closed, then the
    /// `lj_gc.h` expiry applies (not stopped and `total >= threshold`).
    pub(crate) fn scheduler_due(&self) -> bool {
        !self.scheduler_finalizer_open()
            && !self.scheduler.stopped()
            && self.logical_bytes() >= self.scheduler.threshold
    }

    /// Guest `step` re-entry test: not stopped and `total >= threshold`.
    pub(crate) fn scheduler_at_or_over_threshold(&self) -> bool {
        !self.scheduler.stopped() && self.logical_bytes() >= self.scheduler.threshold
    }

    /// The debt the upstream pre-loop rule would produce for this state.
    pub(crate) fn scheduler_next_debt(&self) -> u64 {
        let total = self.logical_bytes();
        if total > self.scheduler.threshold {
            self.scheduler
                .debt
                .saturating_add(total - self.scheduler.threshold)
        } else {
            self.scheduler.debt
        }
    }

    /// Commits the pre-loop debt only once a slice actually ran.
    pub(crate) fn scheduler_commit_debt(&mut self, debt: u64) {
        self.scheduler.debt = debt;
        self.scheduler.logical_total = self.logical_bytes();
    }

    /// Upper bound of the indivisible close-plus-Owners interval.
    ///
    /// The reservation still charges every capacity slot four times — the
    /// bound-only pending-close enumeration, the all-slot select, the
    /// snapshot and the Owners pass — even though the production enumeration
    /// now reads only slots that store a host token. The remaining three walks
    /// are still all-slot, so the arithmetic is unchanged. Each occupied edge
    /// record, including a cursor gap, costs one; each typed close costs ten;
    /// and each root slot the interval drains costs one. The closed-token
    /// count is bounded by the slot count, not `slots - 1`: an explicit step
    /// or a resumed pulse has no guaranteed spare result slot. At the
    /// small-graph ceiling of 32 slots, 32 edges, 32 closes and 16 root slots
    /// that is `4*32 + 32 + 10*32 + 16 = 496`, and the interval is admitted as
    /// one unit against that bound.
    pub(crate) fn scheduler_close_bound(&self) -> u64 {
        let slots = self.slots.len() as u64;
        let edges = u64::from(self.occupied_edges);
        let roots = self.roots.len() as u64;
        slots
            .saturating_mul(4)
            .saturating_add(edges)
            .saturating_add(slots.saturating_mul(10))
            .saturating_add(roots)
    }

    /// Called only after the full close/Owners allowance is reserved. The
    /// snapshot and token list are owned by this synchronous invocation.
    ///
    /// Migration is confined to this production window: the enumeration walks
    /// the private ascending bound-slot index, so a capacity slot with no host
    /// token is not a candidate and is not read. The same call still closes
    /// every returned token and publishes the sweep tail before it returns.
    pub(super) fn scheduler_take_close(&mut self) -> DoomedMark {
        let modes = self.take_drained_ordinary_mark();
        self.scheduler_freeze_cycle();
        self.drain_pending_close_bound(modes)
    }

    fn scheduler_freeze_cycle(&mut self) {
        self.scheduler.estimate = self.logical_bytes();
        self.scheduler_released_bytes = 0;
        self.scheduler_cycle_open = true;
        self.scheduler.logical_total = self.logical_bytes();
    }

    #[cfg(test)]
    pub(crate) fn scheduler_release_accounting(&self) -> (u64, bool) {
        (self.scheduler_released_bytes, self.scheduler_cycle_open)
    }

    /// Upstream completion rule: `threshold = (estimate/100)*pause`, debt 0.
    ///
    /// `estimate` was fixed at the atomic phase and only reduced by the bytes
    /// this cycle actually freed; it is never overwritten with the current
    /// total, because a later allocation must not inflate the next threshold.
    pub(crate) fn scheduler_complete_cycle(&mut self) {
        let total = self.logical_bytes();
        self.scheduler.estimate = self
            .scheduler
            .estimate
            .saturating_sub(self.scheduler_released_bytes);
        self.scheduler.threshold =
            (self.scheduler.estimate / 100).saturating_mul(u64::from(self.scheduler.pause));
        self.scheduler.debt = 0;
        self.scheduler.logical_total = total;
        self.scheduler_released_bytes = 0;
        self.scheduler_cycle_open = false;
    }

    pub(super) fn scheduler_checkpoint(&self) -> (SchedulerState, u64, bool) {
        (
            self.scheduler,
            self.scheduler_released_bytes,
            self.scheduler_cycle_open,
        )
    }

    pub(super) fn scheduler_restore_record(&mut self, record: (SchedulerState, u64, bool)) {
        (
            self.scheduler,
            self.scheduler_released_bytes,
            self.scheduler_cycle_open,
        ) = record;
    }

    /// Upstream post-loop rule. A zero-progress hard stop changes nothing.
    pub(crate) fn scheduler_settle_pause(&mut self, progressed: bool) {
        if !progressed {
            return;
        }
        let total = self.logical_bytes();
        if self.scheduler.debt < GCSTEPSIZE {
            self.scheduler.threshold = total.saturating_add(GCSTEPSIZE);
        } else {
            self.scheduler.debt -= GCSTEPSIZE;
            self.scheduler.threshold = total;
        }
        self.scheduler.logical_total = total;
    }

    pub(crate) fn scheduler_finalizer_open(&self) -> bool {
        self.scheduler_finalizer_saved.is_some()
    }

    /// A finalizer callback saves the outer threshold and stops the scheduler.
    pub(crate) fn scheduler_enter_finalizer(&mut self) -> Result<(), HeapError> {
        if self.scheduler_finalizer_open() {
            return Err(HeapError::Scope(
                "finalizer callback scope is already open".into(),
            ));
        }
        self.scheduler_finalizer_saved = Some(self.scheduler.threshold);
        self.scheduler.threshold = LJ_MAX_MEM;
        Ok(())
    }

    /// Restores only the saved outer threshold. Explicit scheduler writes
    /// inside the callback keep their ordinary effects on the other fields.
    pub(crate) fn scheduler_restore_finalizer(&mut self) -> bool {
        let Some(saved) = self.scheduler_finalizer_saved.take() else {
            return false;
        };
        self.scheduler.threshold = saved;
        true
    }

    /// True while this top-frame slot can receive one automatic empty table.
    ///
    /// Release must already have visited a dead slot and left a suffix. The
    /// slot must be the current top frame's empty fixed root. A Roots pause,
    /// a cursor that has not released, or a finished suffix is `Ok(false)`
    /// and does not allocate. An occupied or missing slot is an error and
    /// does not allocate either.
    #[cfg(test)]
    pub(super) fn automatic_release_slot_admitted(&self, slot: u32) -> Result<bool, HeapError> {
        let Some(tail) = self.sweep_tail.as_ref() else {
            return Ok(false);
        };
        if tail.phase() != sweep::TailPhase::Release {
            return Ok(false);
        }
        let cursor = tail.cursor();
        if cursor == 0 || cursor >= tail.dead_len() {
            return Ok(false);
        }
        self.release_top_slot_empty(slot)?;
        Ok(true)
    }

    /// Stores one unmarked reservation in the current top frame's empty slot.
    ///
    /// This is not [`Self::store_release_caller_root`]: that path still requires
    /// a marked table in the direct caller. This write does not call
    /// `ensure_sweep_open`, does not park a mark, and does not move the Release
    /// cursor, the mark count, or the accounted root count.
    #[cfg(test)]
    pub(super) fn store_release_top_root(
        &mut self,
        slot: u32,
        table: TableRef,
    ) -> Result<(), HeapError> {
        if !self.automatic_release_slot_admitted(slot)? {
            return Err(HeapError::Scope(
                "release handoff root was not empty at store".to_string(),
            ));
        }
        self.require_live(table)?;
        let index = table.slot() as usize;
        if Self::slot_marked(&self.slots[index].state) {
            return Err(HeapError::Scope(
                "release handoff root table was marked".to_string(),
            ));
        }
        let frame = self.frames.last().expect("admission found the top frame");
        let root_index = frame.start as usize + slot as usize;
        self.roots[root_index] = Some(Rooted::Table(table));
        Ok(())
    }

    #[cfg(test)]
    fn release_top_slot_empty(&self, slot: u32) -> Result<(), HeapError> {
        let Some(frame) = self.frames.last() else {
            return Err(HeapError::NoRootFrame);
        };
        if slot >= frame.width {
            return Err(HeapError::StaleFrame);
        }
        let index = frame.start as usize + slot as usize;
        if self.roots.get(index).is_none() {
            return Err(HeapError::StaleFrame);
        }
        if self.roots[index].is_some() {
            return Err(HeapError::Scope(format!(
                "release handoff slot {slot} is occupied"
            )));
        }
        Ok(())
    }

    /// Drops one late node that was committed and then refused. The Core token
    /// must already be closed. Does not move the Release cursor or mark count.
    #[cfg(test)]
    pub(super) fn undo_committed_late(&mut self, table: TableRef) -> Result<(), HeapError> {
        self.ensure_published_tail()?;
        self.require_live(table)?;
        let index = table.slot() as usize;
        if Self::slot_marked(&self.slots[index].state) {
            return Err(HeapError::SweepPending);
        }
        self.sweep_tail
            .as_mut()
            .expect("published tail accepted the undo")
            .undo_late();
        self.slots[index].carrier = None;
        self.clear_slot_token(index as u32);
        self.release_slot(table.slot());
        Ok(())
    }

    #[cfg(test)]
    pub fn saved_tail_accounting(&self) -> Option<(u32, u32)> {
        let tail = self.sweep_tail.as_ref()?;
        Some((tail.marked_nodes(), tail.late_nodes()))
    }

    #[cfg(test)]
    pub fn top_frame_tables(&self) -> Vec<Option<TableRef>> {
        let Some(frame) = self.frames.last() else {
            return Vec::new();
        };
        let start = frame.start as usize;
        (0..frame.width)
            .map(|slot| {
                let index = start + slot as usize;
                match self.roots.get(index) {
                    Some(Some(Rooted::Table(table))) => Some(*table),
                    _ => None,
                }
            })
            .collect()
    }

    /// Clears one slot of an open frame. The frame does not have to be the
    /// top frame. Other slots, including another slot holding the same table,
    /// stay. A stale id or an out-of-range slot is refused. An empty slot
    /// stays empty.
    pub fn clear_root(&mut self, frame: RootFrameId, slot: u32) -> Result<(), HeapError> {
        let found = self.frame(frame)?;
        if slot >= found.width {
            return Err(HeapError::StaleFrame);
        }
        self.ensure_sweep_open()?;
        let index = found.start as usize + slot as usize;
        self.roots[index] = None;
        Ok(())
    }

    /// Drops the top frame. A frame that is not top is refused.
    pub fn leave_roots(&mut self, frame: RootFrameId) -> Result<(), HeapError> {
        self.check_domain(frame)?;
        let top = self.frames.last().ok_or(HeapError::NoRootFrame)?;
        if top.index != frame.index || top.generation != frame.generation {
            return Err(HeapError::StaleFrame);
        }
        self.ensure_sweep_open()?;
        let start = top.start as usize;
        self.roots.truncate(start);
        self.frames.pop();
        self.root_frame_changed();
        Ok(())
    }

    /// Drops the top frame while a published tail is saved.
    ///
    /// A nonzero foreign domain is [`HeapError::WrongDomain`] before the empty
    /// heap, the top-frame check, and the tail. No frame is
    /// [`HeapError::NoRootFrame`]. A frame that is not top, or an old
    /// generation, is [`HeapError::StaleFrame`]. A valid top frame with no tail
    /// is [`HeapError::SweepDenied`]. Refusal does not change the cursor,
    /// counts, root vector, or frame stack.
    ///
    /// On success the tail adjusts its own prefix, then this truncates the root
    /// vector to the frame start and pops the frame. It does not resume the sweep.
    pub(super) fn retire_published_root_frame(
        &mut self,
        frame: RootFrameId,
    ) -> Result<FrameRetirement, HeapError> {
        self.check_domain(frame)?;
        let (start, width) = {
            let top = self.frames.last().ok_or(HeapError::NoRootFrame)?;
            if top.index != frame.index || top.generation != frame.generation {
                return Err(HeapError::StaleFrame);
            }
            if self.sweep_tail.is_none() {
                return Err(HeapError::SweepDenied);
            }
            (top.start as usize, top.width as usize)
        };
        debug_assert!(!self.has_mark_cleanup());
        let mut tail = self.sweep_tail.take().expect("published tail");
        let retirement = tail.retire_frame_prefix(&self.roots, start, width);
        self.sweep_tail = Some(tail);
        self.roots.truncate(start);
        self.frames.pop();
        Ok(retirement)
    }

    /// Single entry point for a live slot's `Some(raw)` token binding.
    ///
    /// The private ascending bound-slot index is updated on the same
    /// transition, so the production close window can enumerate only real
    /// host-token bindings. A slot that already stores a token is a duplicate
    /// binding and is refused by the callers before this point; the debug
    /// assertion keeps that invariant visible.
    fn store_slot_token(&mut self, index: u32, raw: u64) {
        let slot = &mut self.slots[index as usize];
        debug_assert!(slot.token.is_none());
        slot.token = Some(raw);
        self.bound_slots.insert(index);
    }

    /// Single entry point for clearing a slot's token binding.
    ///
    /// The bound-slot index drops the same slot, so an unbound slot cannot
    /// remain a production close candidate. A caller that needs to keep a
    /// reused successor or a mismatched raw handle leaves the binding alone
    /// by not calling this.
    fn clear_slot_token(&mut self, index: u32) {
        self.slots[index as usize].token = None;
        self.bound_slots.remove(&index);
    }

    /// Records the typed token that owns `table`. The handle is not installed
    /// as a root.
    pub fn bind_token(&mut self, table: TableRef, raw: u64) -> Result<(), HeapError> {
        self.require_live(table)?;
        if self.slots[table.slot() as usize].token.is_some() {
            return Err(HeapError::StaleHandle);
        }
        self.ensure_sweep_open()?;
        self.store_slot_token(table.slot(), raw);
        Ok(())
    }

    pub(crate) fn published_token(&self, table: TableRef) -> Result<u64, HeapError> {
        self.require_live(table)?;
        self.slots[table.slot() as usize]
            .token
            .ok_or(HeapError::StaleHandle)
    }

    /// Records the typed token that owns `userdata`. The handle is not
    /// installed as a root.
    ///
    /// The caller must already have confirmed that the raw handle names this
    /// exact userdata through its typed resource payload. The issuer does that
    /// check before binding; this raw write cannot repeat it without a
    /// `HostContext`.
    pub(crate) fn bind_userdata_token(
        &mut self,
        userdata: UserdataRef,
        raw: u64,
    ) -> Result<(), HeapError> {
        self.require_userdata(userdata)?;
        let index = userdata.slot() as usize;
        if self.slots[index].token.is_some() {
            return Err(HeapError::StaleHandle);
        }
        self.ensure_sweep_open()?;
        if let Some(pending) = self.pending_userdata
            && pending.slot == userdata.slot()
        {
            if pending.generation != userdata.generation() {
                return Err(HeapError::StaleHandle);
            }
            if pending.raw.is_some_and(|staged| staged != raw) {
                return Err(HeapError::TokenMismatch);
            }
            self.pending_userdata = None;
        }
        self.store_slot_token(userdata.slot(), raw);
        Ok(())
    }

    /// The raw token stored for one live typed userdata.
    ///
    /// A missing binding is [`HeapError::StaleHandle`]. A handle from another
    /// domain, of another kind, or at an old generation is rejected first.
    pub(crate) fn published_userdata_token(&self, userdata: UserdataRef) -> Result<u64, HeapError> {
        self.require_userdata(userdata)?;
        self.slots[userdata.slot() as usize]
            .token
            .ok_or(HeapError::StaleHandle)
    }

    /// The exact live userdata that one mark-time token record still names.
    ///
    /// The collector reads this before it closes a userdata resource: the slot
    /// must be live at the captured generation and kind and must still store
    /// the captured raw handle. This is one slot identity read, counted in
    /// `token_slot_checks`; it does not search the slot vector.
    pub(super) fn bound_userdata_for_token(
        &mut self,
        token: &DoomedToken,
    ) -> Result<UserdataRef, HeapError> {
        self.scan.token_slot_checks += 1;
        let matches = self.slots.get(token.slot as usize).is_some_and(|slot| {
            slot.generation == token.generation
                && slot.kind == HandleKind::Userdata
                && slot.token == Some(token.raw)
                && matches!(slot.state, SlotState::Live { .. })
        });
        if !matches {
            return Err(HeapError::StaleHandle);
        }
        Ok(UserdataRef::userdata(
            self.domain,
            token.slot,
            token.generation,
        ))
    }

    /// Clears the token stored on `userdata` without searching other slots.
    /// Does not close a host resource and does not sweep. The host collector
    /// uses [`Self::clear_exact_token`] instead.
    pub(crate) fn unbind_userdata_token(&mut self, userdata: UserdataRef) -> Result<(), HeapError> {
        self.require_userdata(userdata)?;
        self.ensure_sweep_open()?;
        self.clear_slot_token(userdata.slot());
        Ok(())
    }

    /// Reserves one userdata slot for the typed issuer and records the exact
    /// reservation. The record is not a published binding: an ordinary borrow,
    /// the pending-close enumeration, and the sweep do not read it.
    ///
    /// A later failure can roll this slot back with
    /// [`Self::rollback_empty_userdata`], which validates the record and the
    /// empty slot in O(1) and does not scan the roots or the owner chains.
    pub(super) fn reserve_userdata(&mut self) -> Result<UserdataRef, HeapError> {
        if self.pending_userdata.is_some() {
            return Err(HeapError::Scope(
                "a userdata reservation is already in flight".to_string(),
            ));
        }
        let userdata = self.alloc_userdata()?;
        self.pending_userdata = Some(PendingUserdata {
            slot: userdata.slot(),
            generation: userdata.generation(),
            raw: None,
        });
        Ok(userdata)
    }

    /// Attaches the registered Core raw handle to the exact reservation,
    /// before the slot binding is published.
    pub(super) fn stage_userdata_token(
        &mut self,
        userdata: UserdataRef,
        raw: u64,
    ) -> Result<(), HeapError> {
        self.require_userdata(userdata)?;
        let Some(pending) = self.pending_userdata.as_mut() else {
            return Err(HeapError::StaleHandle);
        };
        if pending.slot != userdata.slot() || pending.generation != userdata.generation() {
            return Err(HeapError::StaleHandle);
        }
        pending.raw = Some(raw);
        Ok(())
    }

    /// The exact reservation this heap is holding, if any.
    ///
    /// Returns the private handle and the staged Core raw (`None` before a
    /// successful registration). The record is only returned when it names a
    /// live, empty userdata at its recorded generation, of kind userdata,
    /// with no published token, edge, metatable, mode pointer, or carrier.
    /// Recovery validates the exact owner before it closes the staged token,
    /// and must not close a token for a record whose slot it cannot release.
    /// A saved mark or a saved release tail owns the graph, so both refuse
    /// recovery before any close: the caller keeps the record unchanged.
    /// This is one record check, not a heap scan.
    pub(super) fn pending_userdata_reservation(
        &self,
    ) -> Result<Option<(UserdataRef, Option<u64>)>, HeapError> {
        let Some(pending) = self.pending_userdata else {
            return Ok(None);
        };
        self.ensure_sweep_open()?;
        if self.mark.is_some() {
            return Err(HeapError::MarkDenied);
        }
        let Some(slot) = self.slots.get(pending.slot as usize) else {
            return Err(HeapError::StaleHandle);
        };
        if slot.generation != pending.generation
            || slot.kind != HandleKind::Userdata
            || slot.token.is_some()
            || slot.edge_head.is_some()
            || slot.edge_tail.is_some()
            || slot.metatable.is_some()
            || slot.mode_edge.is_some()
            || slot.carrier.is_some()
            || !matches!(slot.state, SlotState::Live { .. })
        {
            return Err(HeapError::StaleHandle);
        }
        Ok(Some((
            UserdataRef::userdata(self.domain, pending.slot, pending.generation),
            pending.raw,
        )))
    }

    /// The slot of a registered reservation that the current mark must
    /// retain, if the record still names the exact live userdata.
    ///
    /// A registered reservation (`raw` is `Some`) is a host-retained node: it
    /// is not published and not guest-visible, but a normal collection must
    /// not release its slot or strand its Core token without the record that
    /// can close it. An unregistered empty reservation (`raw` is `None`) is
    /// not retained: it owns no Core resource, and a collection may reclaim
    /// it. Domain is the heap's own, so checking the record plus this slot is
    /// the whole identity check. This does not search other slots.
    fn registered_pending_userdata_slot(&self) -> Option<u32> {
        let pending = self.pending_userdata?;
        pending.raw?;
        let slot = self.slots.get(pending.slot as usize)?;
        #[cfg(test)]
        self.selection_slot_trace.borrow_mut().push(pending.slot);
        if slot.generation == pending.generation
            && slot.kind == HandleKind::Userdata
            && slot.token.is_none()
            && matches!(slot.state, SlotState::Live { .. })
        {
            Some(pending.slot)
        } else {
            None
        }
    }

    /// Examines one live-userdata chain node for the private pending-finalizer
    /// selection, without reading the metatable edge chain.
    ///
    /// A candidate is a live, unmarked userdata that already published a
    /// typed Core token, is not pending or settled yet, and stores a live
    /// table metatable at its exact generation. The raw `__gc` lookup is a
    /// separate metered walk; this function reads one slot record only. A
    /// missing token, a table owner, an absent metatable, or a dead metatable
    /// is not a candidate. A missing or nil raw `__gc` is still a candidate:
    /// it is the settlement arm, not a non-candidate.
    pub(super) fn pending_finalizer_candidate(&self, index: usize) -> Option<PendingCandidate> {
        let slot = self.slots.get(index)?;
        if !matches!(slot.state, SlotState::Live { marked: false }) {
            return None;
        }
        if slot.kind != HandleKind::Userdata || slot.pending_finalizer || slot.finalizer_settled {
            return None;
        }
        slot.token?;
        let (metatable_slot, metatable_generation) = slot.metatable?;
        if !self.slot_matches(metatable_slot, metatable_generation, HandleKind::Table) {
            return None;
        }
        Some(PendingCandidate {
            slot: index as u32,
            generation: slot.generation,
            metatable_slot,
            metatable_generation,
        })
    }

    /// The metatable's cached raw `__gc` result for this mark round and exact
    /// generation, if a previous candidate already paid for the walk.
    /// Reads one slot record and no edge record.
    pub(super) fn cached_pending_gc(
        &self,
        candidate: &PendingCandidate,
        round: u64,
    ) -> Option<bool> {
        let metatable = self.slots.get(candidate.metatable_slot as usize)?;
        if metatable.generation == candidate.metatable_generation
            && metatable.pending_gc_generation == candidate.metatable_generation
            && metatable.pending_gc_round == round
        {
            Some(metatable.pending_gc_non_nil)
        } else {
            None
        }
    }

    /// Stores one completed raw `__gc` result on the exact metatable
    /// generation for this mark round. It does not grow a side table.
    pub(super) fn cache_pending_gc(
        &mut self,
        metatable_slot: u32,
        metatable_generation: u32,
        round: u64,
        non_nil: bool,
    ) {
        let Some(metatable) = self.slots.get_mut(metatable_slot as usize) else {
            return;
        };
        if metatable.generation != metatable_generation {
            return;
        }
        metatable.pending_gc_generation = metatable_generation;
        metatable.pending_gc_round = round;
        metatable.pending_gc_non_nil = non_nil;
    }

    /// The next cursor and raw `__gc` result of one edge record read.
    ///
    /// Missing records, a stored nil (`EdgeValue::Scalar(Value::Null)`), and a
    /// weak-cleared cursor gap are not values. `false`, strings, numbers, and
    /// every object carrier are values. This reads the raw record only; it
    /// does not consult `__index`.
    pub(super) fn pending_gc_record(&self, index: u32) -> (Option<u32>, bool, bool) {
        let record = &self.edge_slots[index as usize];
        let edge = record
            .edge
            .as_ref()
            .expect("owner chain holds an occupied record");
        let matched = edge.key.matches_name("__gc");
        let non_nil = matched && !matches!(edge.value, EdgeValue::Scalar(Value::Null));
        (record.next, matched, non_nil)
    }

    /// Commits one metered raw-`__gc`-positive candidate into the pending
    /// record list. Re-checks the exact slot identity before any write, so a
    /// candidate that changed during the walk is not recorded.
    ///
    /// The append writes the exact generation and current raw-handle snapshot
    /// onto that slot and links it after the old tail. It touches no other
    /// slot record and never relocates an old record.
    pub(super) fn commit_pending_finalizer(&mut self, candidate: &PendingCandidate) -> bool {
        let index = candidate.slot as usize;
        let Some(slot) = self.slots.get(index) else {
            return false;
        };
        if slot.generation != candidate.generation
            || !matches!(slot.state, SlotState::Live { marked: false })
            || slot.kind != HandleKind::Userdata
            || slot.pending_finalizer
            || slot.finalizer_settled
        {
            return false;
        }
        let Some(raw) = slot.token else {
            return false;
        };
        let generation = slot.generation;
        let record = PendingFinalizer {
            slot: candidate.slot,
            generation,
            raw,
        };
        self.pending_finalizers.push(&mut self.slots, record);
        true
    }

    /// Settles one metered raw-`__gc`-negative candidate.
    ///
    /// Upstream `lj_gc_separateudata` marks such a white userdata finalized
    /// without queueing it. This writes the same per-identity state on the
    /// exact slot generation: no queue record, no mark, and no retention.
    /// The same call links the identity into this pass's intrusive settlement
    /// journal, one slot node and one head update, so the rollback record is
    /// constant work per pulse unit and never grows or copies a vector. The
    /// live-token, unmarked, userdata, and generation checks mirror
    /// [`Self::commit_pending_finalizer`]; a candidate that changed during
    /// the walk is not settled.
    pub(super) fn settle_pending_finalizer(&mut self, candidate: &PendingCandidate) -> bool {
        let index = candidate.slot as usize;
        let Some(slot) = self.slots.get(index) else {
            return false;
        };
        if slot.generation != candidate.generation
            || !matches!(slot.state, SlotState::Live { marked: false })
            || slot.kind != HandleKind::Userdata
            || slot.pending_finalizer
            || slot.finalizer_settled
            || slot.token.is_none()
        {
            return false;
        }
        let generation = candidate.generation;
        let head = self.settlement_head;
        let slot = &mut self.slots[index];
        slot.finalizer_settled = true;
        slot.settlement_generation = generation;
        slot.settlement_next = head;
        self.settlement_head = Some(candidate.slot);
        #[cfg(test)]
        {
            self.settlement_journal_len += 1;
            self.scan.settlement_journal_appends += 1;
        }
        true
    }

    /// Drops the current journal before a new selecting scan starts, or after
    /// a successful publication.
    ///
    /// This drops the head only. The links and generation stamps stay on the
    /// slots, but they are unreachable: a later append overwrites the next
    /// link before the slot can join the new chain, and slot reuse clears both
    /// fields. A successful pass therefore performs no per-node work here and
    /// no node visit is charged to Release or to the next mark's first pulse.
    pub(super) fn clear_selecting_settlements(&mut self) {
        self.settlement_head = None;
        #[cfg(test)]
        {
            self.settlement_journal_len = 0;
        }
    }

    /// Clears exactly the settlement flags named by the current failed pass
    /// and drops the journal.
    ///
    /// The walk follows this pass's intrusive chain, one slot node at a time,
    /// and touches no other node. Each entry is re-checked against the live
    /// slot generation and the userdata kind. A slot that changed, was already
    /// pending, or was settled by an earlier pass is not cleared, so valid
    /// previous-cycle state and a pending record's flag survive the rollback.
    /// The journal head and length are dropped before the walk, so a refused
    /// or interrupted pass cannot leave a partially reachable chain.
    pub(super) fn discard_settlements(&mut self) {
        let mut cursor = self.settlement_head.take();
        #[cfg(test)]
        {
            self.settlement_journal_len = 0;
        }
        while let Some(index) = cursor {
            let Some(slot) = self.slots.get_mut(index as usize) else {
                break;
            };
            let next = slot.settlement_next.take();
            let generation = std::mem::take(&mut slot.settlement_generation);
            #[cfg(test)]
            {
                self.scan.settlement_journal_visits += 1;
                self.settlement_journal_trace
                    .borrow_mut()
                    .push((index, generation));
            }
            if slot.generation == generation
                && slot.kind == HandleKind::Userdata
                && slot.finalizer_settled
                && !slot.pending_finalizer
            {
                slot.finalizer_settled = false;
            }
            cursor = next;
        }
    }

    /// Number of pending-finalizer records. Does not read the graph or a
    /// stored record; it reads only the queue length.
    pub(super) fn pending_finalizer_count(&self) -> usize {
        self.pending_finalizers.len()
    }

    /// Number of leading records that a successful private publication made
    /// consumable. A header read only; no stored record is read.
    pub(super) fn pending_finalizer_published_count(&self) -> usize {
        self.pending_finalizers.published_len()
    }

    /// The published head record, if the ready prefix is non-empty.
    ///
    /// This is one queue record read and no write. A queue that has records
    /// but no published prefix is not consumable: selection may have retained
    /// them for a later mark, but no successful weak publication has released
    /// them to a consumer yet.
    pub(super) fn pending_finalizer_published_front(&self) -> Result<PendingFinalizer, HeapError> {
        self.pending_finalizers
            .published_front(&self.slots)
            .ok_or_else(|| {
                HeapError::Scope("lua pending finalizer head is not published".to_string())
            })
    }

    /// Checks one specified root slot can receive the published head.
    ///
    /// Any open frame generation is accepted; an unknown or old frame, an
    /// out-of-range slot, a missing root entry, and an occupied slot are all
    /// refused before a queue or root write. A valid empty slot is `Ok(())`.
    pub(super) fn pending_finalizer_root_slot(
        &self,
        frame: RootFrameId,
        slot: u32,
    ) -> Result<(), HeapError> {
        self.pending_finalizer_root_index(frame, slot).map(|_| ())
    }

    fn pending_finalizer_root_index(
        &self,
        frame: RootFrameId,
        slot: u32,
    ) -> Result<usize, HeapError> {
        // `frame` walks the open-frame stack, so this lookup is linear in the
        // number of open frames and reads no queue record.
        let found = self.frame(frame)?;
        if slot >= found.width {
            return Err(HeapError::StaleFrame);
        }
        let index = found.start as usize + slot as usize;
        if self.roots.get(index).is_none() {
            return Err(HeapError::StaleFrame);
        }
        if self.roots[index].is_some() {
            return Err(HeapError::Scope(
                "lua pending finalizer root slot is occupied".to_string(),
            ));
        }
        Ok(index)
    }

    /// Resolves the concrete root positions for one dequeue plan.
    ///
    /// `slots[0]` receives the userdata. A direct closure adds `slots[1]`; a
    /// table call or an independent userdata receiver adds the closure at
    /// `slots[1]` and the original receiver at `slots[2]`. A self-receiver
    /// userdata call needs only the first two positions. Only the first
    /// `needed` positions are read. They must be distinct, inside one open
    /// frame, present, and empty. A short plan or a duplicate is refused before
    /// any queue, root, or slot write. Each position locates its frame by
    /// walking the open-frame stack, so this plan is linear in the number of
    /// open frames and the number of required positions; it does not read the
    /// queue, any edge chain, or the root vector beyond the checked entries.
    fn pending_finalizer_root_indices(
        &self,
        frame: RootFrameId,
        slots: &[u32],
        needed: usize,
    ) -> Result<[usize; 3], HeapError> {
        if needed > 3 || slots.len() < needed {
            return Err(HeapError::Scope(
                "lua pending finalizer needs more root slots".to_string(),
            ));
        }
        let mut indices = [0usize; 3];
        for (offset, slot) in slots[..needed].iter().copied().enumerate() {
            if slots[..offset].contains(&slot) {
                return Err(HeapError::Scope(
                    "lua pending finalizer root slots overlap".to_string(),
                ));
            }
            indices[offset] = self.pending_finalizer_root_index(frame, slot)?;
        }
        Ok(indices)
    }

    /// The exact live userdata a published head record still names.
    ///
    /// The record's slot must still bind the same generation, kind, pending
    /// flag, raw handle, and live state. A successor generation in the same
    /// slot is refused. This is the shared identity preflight of both dequeue
    /// entries; it reads one record and writes nothing.
    fn pending_finalizer_head_identity(
        &self,
        head: PendingFinalizer,
    ) -> Result<UserdataRef, HeapError> {
        let Some(slot_record) = self.slots.get(head.slot as usize) else {
            return Err(HeapError::StaleHandle);
        };
        if slot_record.generation != head.generation
            || slot_record.kind != HandleKind::Userdata
            || !slot_record.pending_finalizer
            || slot_record.finalizer_settled
            || slot_record.token != Some(head.raw)
            || !matches!(slot_record.state, SlotState::Live { .. })
        {
            return Err(HeapError::StaleHandle);
        }
        Ok(UserdataRef::userdata(
            self.domain,
            head.slot,
            head.generation,
        ))
    }

    /// The current raw finalizer action for one live pending userdata.
    ///
    /// This is the dequeue-time re-read: the userdata's current metatable is
    /// read again, then its raw `__gc` field. A boolean, number, or string
    /// keeps only its Lua type tag; a stored nil stays `Skip`. A live table or
    /// a live userdata adds exactly one raw `__call` lookup on that receiver's
    /// own current instance metatable through [`Self::current_metatable_raw_call`].
    /// It does not reuse the selection cache, does not follow `__index`, does
    /// not walk an inherited metatable, and does not dispatch a table-valued
    /// `__call` a second time. Each raw field lookup walks one owner chain, so
    /// the cost is linear in the receiver metatable's stored edge count. Nothing
    /// is written.
    pub(super) fn pending_finalizer_action(&self, userdata: UserdataRef) -> PendingFinalizerAction {
        let Some(slot) = self.slots.get(userdata.slot() as usize) else {
            return PendingFinalizerAction::Skip;
        };
        let Some((metatable_slot, metatable_generation)) = slot.metatable else {
            return PendingFinalizerAction::Skip;
        };
        if !self.slot_matches(metatable_slot, metatable_generation, HandleKind::Table) {
            return PendingFinalizerAction::Skip;
        }
        let Some(value) = self.raw_named_value(metatable_slot, "__gc") else {
            return PendingFinalizerAction::Skip;
        };
        match value {
            EdgeValue::Scalar(value) => match pending_finalizer_scalar_reject(value) {
                Some(reject) => PendingFinalizerAction::NonCallable(reject),
                None => PendingFinalizerAction::Skip,
            },
            EdgeValue::Userdata { slot, generation } => {
                if !self.slot_matches(*slot, *generation, HandleKind::Userdata) {
                    return PendingFinalizerAction::NonCallable(
                        PendingFinalizerNotCallable::Detached,
                    );
                }
                let receiver = UserdataRef::userdata(self.domain, *slot, *generation);
                match self.current_metatable_raw_call(*slot) {
                    CurrentRawCall::WithoutCall => PendingFinalizerAction::NonCallable(
                        PendingFinalizerNotCallable::UserdataWithoutCall(receiver),
                    ),
                    CurrentRawCall::NotClosure => PendingFinalizerAction::NonCallable(
                        PendingFinalizerNotCallable::UserdataCallNotClosure(receiver),
                    ),
                    CurrentRawCall::Closure(call) => {
                        PendingFinalizerAction::UserdataCall { receiver, call }
                    }
                }
            }
            EdgeValue::Upvalue { .. } => {
                PendingFinalizerAction::NonCallable(PendingFinalizerNotCallable::Upvalue)
            }
            EdgeValue::Closure { slot, generation } => {
                if self.slot_matches(*slot, *generation, HandleKind::Closure) {
                    PendingFinalizerAction::Closure(ClosureRef::closure(
                        self.domain,
                        *slot,
                        *generation,
                    ))
                } else {
                    PendingFinalizerAction::NonCallable(PendingFinalizerNotCallable::Detached)
                }
            }
            EdgeValue::Table { slot, generation } => {
                if !self.slot_matches(*slot, *generation, HandleKind::Table) {
                    return PendingFinalizerAction::NonCallable(
                        PendingFinalizerNotCallable::Detached,
                    );
                }
                let receiver = TableRef::table(self.domain, *slot, *generation);
                match self.current_metatable_raw_call(*slot) {
                    CurrentRawCall::WithoutCall => PendingFinalizerAction::NonCallable(
                        PendingFinalizerNotCallable::TableWithoutCall(receiver),
                    ),
                    CurrentRawCall::NotClosure => PendingFinalizerAction::NonCallable(
                        PendingFinalizerNotCallable::TableCallNotClosure(receiver),
                    ),
                    CurrentRawCall::Closure(call) => {
                        PendingFinalizerAction::TableCall { receiver, call }
                    }
                }
            }
        }
    }

    /// One raw `__call` lookup on a receiver's own current instance metatable.
    ///
    /// This is exactly one layer: the receiver slot's current metatable is
    /// read, then its raw `__call` record. `__index` and the metatable's own
    /// metatable are never followed, and a table-valued `__call` is not
    /// dispatched again. The owner-chain lookup is linear in that metatable's
    /// stored edge count and reads no selection cache. Nothing is written.
    fn current_metatable_raw_call(&self, receiver_slot: u32) -> CurrentRawCall {
        let Some((metatable_slot, metatable_generation)) =
            self.slots[receiver_slot as usize].metatable
        else {
            return CurrentRawCall::WithoutCall;
        };
        if !self.slot_matches(metatable_slot, metatable_generation, HandleKind::Table) {
            return CurrentRawCall::WithoutCall;
        }
        let Some(call) = self.raw_named_value(metatable_slot, "__call") else {
            return CurrentRawCall::WithoutCall;
        };
        match call {
            EdgeValue::Scalar(Value::Null) => CurrentRawCall::WithoutCall,
            EdgeValue::Closure { slot, generation }
                if self.slot_matches(*slot, *generation, HandleKind::Closure) =>
            {
                CurrentRawCall::Closure(ClosureRef::closure(self.domain, *slot, *generation))
            }
            _ => CurrentRawCall::NotClosure,
        }
    }

    /// Pops exactly `head`, writes the already validated roots, and settles
    /// that generation once.
    ///
    /// This is the shared commit behind both dequeue entries. Every fallible
    /// check, including the current raw-field resolution and the whole root
    /// plan, has already finished in this same exclusive borrow. The published
    /// front pop reads one record and its successor identity, clears the queued
    /// slot fields, and moves one record out; it never reads the successor
    /// record. The pop happens before the first root or slot write, and a
    /// refusal leaves the queue and every root unchanged. No guest code is
    /// called.
    fn commit_published_finalizer(
        &mut self,
        head: PendingFinalizer,
        userdata: UserdataRef,
        roots: &[(usize, Rooted)],
    ) -> Result<UserdataRef, HeapError> {
        let Some(popped) = self
            .pending_finalizers
            .pop_published_front(&mut self.slots, head)
        else {
            return Err(HeapError::Scope(
                "lua pending finalizer head is not published".to_string(),
            ));
        };
        debug_assert_eq!(popped, head);
        for (index, rooted) in roots {
            self.roots[*index] = Some(*rooted);
        }
        let slot_record = &mut self.slots[head.slot as usize];
        slot_record.finalizer_settled = true;
        Ok(userdata)
    }

    /// Pops the exact published head, roots its typed userdata in the
    /// specified empty slot, and settles that generation in one commit.
    ///
    /// Every refusal is checked before the first queue, root, or slot write:
    /// a saved mark or tail, an unpublished head, a bad frame or slot, an
    /// occupied root, and a record whose live slot no longer binds the exact
    /// generation, kind, pending flag, and raw handle. The front record is
    /// then popped with one published-front pop, the exact userdata is
    /// written into the root slot, and the slot's pending flag is replaced by
    /// its settled flag. It does not call a guest callback and does not read a
    /// raw `__gc` field: this is the retained single-root test path.
    pub(super) fn take_published_finalizer_into_root(
        &mut self,
        frame: RootFrameId,
        slot: u32,
        head: PendingFinalizer,
    ) -> Result<UserdataRef, HeapError> {
        self.deny_unbarriered()?;
        if self.has_mark_cleanup() {
            return Err(HeapError::MarkActive);
        }
        let indices = self.pending_finalizer_root_indices(frame, &[slot], 1)?;
        let userdata = self.pending_finalizer_head_identity(head)?;
        self.commit_published_finalizer(head, userdata, &[(indices[0], Rooted::Userdata(userdata))])
    }

    /// Pops one published head with a fresh raw-finalizer decision and roots
    /// every identity that decision needs.
    ///
    /// The queue record is not trusted for callability: after the shared
    /// identity preflight, the userdata's current metatable and its raw
    /// `__gc` are read again in this same exclusive borrow, before any write.
    /// `prepared` is the fixed-size action whose independent userdata receiver
    /// already passed the typed owner check in the caller; this method
    /// re-resolves the action and refuses any identity change
    /// ([`HeapError::StaleHandle`]) before the pop. A table or userdata value
    /// adds one raw `__call` read on that receiver's own current instance
    /// metatable. An inherited or table-valued `__call` is a typed reject, not
    /// a second dispatch, and the reject keeps the exact original receiver.
    /// `slots[0]` always receives the userdata; a direct closure adds
    /// `slots[1]`; a table call or an independent userdata receiver adds the
    /// closure at `slots[1]` and the original receiver at `slots[2]`. A
    /// userdata call whose receiver is the pending object itself adds only
    /// `slots[1]`, because `slots[0]` already roots that receiver. Only that
    /// required prefix is validated and written, and its positions must be
    /// distinct. A skip or a reject retires exactly once with only the
    /// userdata root. No guest code is called and no Core handle is copied.
    pub(super) fn take_published_finalizer_action_into_roots(
        &mut self,
        frame: RootFrameId,
        slots: &[u32],
        head: PendingFinalizer,
        prepared: PendingFinalizerAction,
    ) -> Result<TakenPendingFinalizer, HeapError> {
        self.deny_unbarriered()?;
        if self.has_mark_cleanup() {
            return Err(HeapError::MarkActive);
        }
        let userdata = self.pending_finalizer_head_identity(head)?;
        let action = self.pending_finalizer_action(userdata);
        if action != prepared {
            return Err(HeapError::StaleHandle);
        }
        let needed = match &action {
            PendingFinalizerAction::Skip | PendingFinalizerAction::NonCallable(_) => 1,
            PendingFinalizerAction::Closure(_) => 2,
            PendingFinalizerAction::TableCall { .. } => 3,
            PendingFinalizerAction::UserdataCall { receiver, .. } if *receiver == userdata => 2,
            PendingFinalizerAction::UserdataCall { .. } => 3,
        };
        let indices = self.pending_finalizer_root_indices(frame, slots, needed)?;
        match action {
            PendingFinalizerAction::Skip | PendingFinalizerAction::NonCallable(_) => {
                self.commit_published_finalizer(
                    head,
                    userdata,
                    &[(indices[0], Rooted::Userdata(userdata))],
                )?;
            }
            PendingFinalizerAction::Closure(closure) => {
                self.commit_published_finalizer(
                    head,
                    userdata,
                    &[
                        (indices[0], Rooted::Userdata(userdata)),
                        (indices[1], Rooted::Closure(closure)),
                    ],
                )?;
            }
            PendingFinalizerAction::TableCall { receiver, call } => {
                self.commit_published_finalizer(
                    head,
                    userdata,
                    &[
                        (indices[0], Rooted::Userdata(userdata)),
                        (indices[1], Rooted::Closure(call)),
                        (indices[2], Rooted::Table(receiver)),
                    ],
                )?;
            }
            PendingFinalizerAction::UserdataCall { receiver, call } => {
                if receiver == userdata {
                    self.commit_published_finalizer(
                        head,
                        userdata,
                        &[
                            (indices[0], Rooted::Userdata(userdata)),
                            (indices[1], Rooted::Closure(call)),
                        ],
                    )?;
                } else {
                    self.commit_published_finalizer(
                        head,
                        userdata,
                        &[
                            (indices[0], Rooted::Userdata(userdata)),
                            (indices[1], Rooted::Closure(call)),
                            (indices[2], Rooted::Userdata(receiver)),
                        ],
                    )?;
                }
            }
        }
        Ok(TakenPendingFinalizer {
            userdata,
            action,
            roots_written: needed as u32,
        })
    }

    /// Makes every currently stored pending record consumable after a
    /// successful private publication. One header write; no record is read,
    /// moved, or sorted.
    pub(super) fn publish_pending_finalizer_prefix(&mut self) {
        self.pending_finalizers.publish_all();
    }

    /// Removes only the records appended after `base` and clears their exact
    /// slot flags. This is the pre-verification rollback of one selecting
    /// batch: earlier valid records, their slots, tokens, and generations are
    /// not read for mutation. The mark bits left by the failed pass are not
    /// pending state; the next mark resets them.
    ///
    /// `base` is the round-start tail identity and length, never the published
    /// length. The queue detaches that old tail's link and walks only the new
    /// segment, so an unpublished older segment and the published prefix stay
    /// queued and keep their order.
    pub(crate) fn discard_pending_finalizers_from(&mut self, base: PendingCheckpoint) {
        let _discarded = self
            .pending_finalizers
            .discard_from_checkpoint(&mut self.slots, base);
    }

    /// One pending record read for the ordinary/parked Roots offer.
    ///
    /// `cursor` is the exact slot generation of the record offered now. The
    /// method reads that one slot record, returns the live identity only if the
    /// record still names the exact live generation whose snapshotted raw
    /// handle matches the slot's current token, and returns the successor
    /// identity stored on the same record. It never searches from the head and
    /// never reads the successor record.
    pub(super) fn pending_finalizer_offer(
        &self,
        cursor: PendingCursor,
    ) -> (Option<(u32, u32)>, Option<PendingCursor>) {
        let offer = self.pending_finalizers.offer(&self.slots, cursor);
        #[cfg(test)]
        self.pending_offer_trace.borrow_mut().push(cursor);
        offer
    }

    /// Copies the exact pending records as `(raw, slot, generation)`.
    ///
    /// The host entry borrows each token with that raw and its concrete
    /// `lua.userdata` key before it closes any doomed token or publishes weak
    /// edges. Order is the live-userdata chain order: newest allocation first
    /// inside one cohort, with each later cohort stored after the earlier
    /// records that are still queued.
    pub(crate) fn pending_finalizer_records(&self) -> Vec<(u64, u32, u32)> {
        self.pending_finalizers
            .iter(&self.slots)
            .map(|pending| (pending.raw, pending.slot, pending.generation))
            .collect()
    }

    /// Round-start queue tail identity and length. Header reads only; no
    /// record is read. This is the rollback base one selecting pass captures
    /// before its selection can append anything.
    pub(super) fn pending_finalizer_checkpoint(&self) -> PendingCheckpoint {
        self.pending_finalizers.checkpoint()
    }

    /// First queued record identity. A header read only, used to seed the mark
    /// offer cursor once at mark start; it is not a positional search.
    pub(super) fn pending_finalizer_head(&self) -> Option<PendingCursor> {
        self.pending_finalizers.head()
    }

    /// Test-only explicit retirement control for the eventual finalizer
    /// consumer.
    ///
    /// It removes one exact record, clears the slot flag, and leaves the Core
    /// token bound and the object live. It does not call a callback, close a
    /// token, run guest code, or mark anything. A later collection may then
    /// judge the object dead and close its token. Missing record, mismatch, a
    /// parked mark, or a saved tail is refused before any change.
    #[cfg(test)]
    pub(crate) fn retire_pending_finalizer(
        &mut self,
        userdata: UserdataRef,
    ) -> Result<(), HeapError> {
        self.require_userdata(userdata)?;
        self.deny_unbarriered()?;
        let index = userdata.slot();
        let raw = self.slots[index as usize]
            .token
            .ok_or(HeapError::StaleHandle)?;
        let Some(removed) = self.pending_finalizers.remove_exact(
            &mut self.slots,
            index,
            userdata.generation(),
            raw,
        ) else {
            return Err(HeapError::StaleHandle);
        };
        debug_assert_eq!(
            (removed.slot, removed.generation, removed.raw),
            (index, userdata.generation(), raw)
        );
        self.slots[index as usize].finalizer_settled = true;
        Ok(())
    }

    /// Test-only: exact identities read by the Roots pending-record offer, in
    /// visit order. The vector grows only under `cfg(test)` and is not read by
    /// production. One entry is one real queue record read.
    #[cfg(test)]
    pub(crate) fn pending_offer_trace(&self) -> Vec<(u32, u32)> {
        self.pending_offer_trace.borrow().clone()
    }

    /// Test-only: the queue's real boundary counters since construction:
    /// `(reads, slot_writes, header_writes, transfers)`. It does not clear them
    /// and reads no record, so a session can take per-pulse deltas.
    #[cfg(test)]
    pub(crate) fn pending_queue_counts(&self) -> (u64, u64, u64, u64) {
        self.pending_finalizers.counts()
    }

    /// Test-only: actual slot indices written by the queue since the previous
    /// take, in write order. This is the real per-slot write trace.
    #[cfg(test)]
    pub(crate) fn take_pending_queue_write_trace(&mut self) -> Vec<u32> {
        self.pending_finalizers.take_write_trace()
    }

    /// Test-only read of the per-slot pending flag.
    #[cfg(test)]
    pub(crate) fn slot_pending_finalizer(&self, userdata: UserdataRef) -> Result<bool, HeapError> {
        self.require_userdata(userdata)?;
        Ok(self.slots[userdata.slot() as usize].pending_finalizer)
    }

    /// Test-only read of the per-slot settled flag.
    #[cfg(test)]
    pub(crate) fn slot_finalizer_settled(&self, userdata: UserdataRef) -> Result<bool, HeapError> {
        self.require_userdata(userdata)?;
        Ok(self.slots[userdata.slot() as usize].finalizer_settled)
    }

    /// Test-only anti-control arm for the secondary metatable propagation.
    ///
    /// With the flag armed, `open_owner` does not follow the metatable edge of
    /// a selected pending userdata. The userdata itself is still marked and
    /// retained; its graph then dies. This proves the graph-retention
    /// assertion depends on the real propagation. It changes no record and
    /// runs no callback.
    #[cfg(test)]
    pub(crate) fn arm_pending_finalizer_metatable_skip(&mut self, armed: bool) {
        self.skip_pending_finalizer_metatable = armed;
    }

    /// Test-only anti-control for the Release invariant: the next publish
    /// clears this exact pending slot's mark bit, so the bounded Select check
    /// must reject it before any weak publication or release. It does not
    /// change a record, token, or generation.
    #[cfg(test)]
    pub(crate) fn arm_pending_finalizer_reclaim_control(
        &mut self,
        userdata: UserdataRef,
    ) -> Result<(), HeapError> {
        self.require_userdata(userdata)?;
        if !self.slots[userdata.slot() as usize].pending_finalizer {
            return Err(HeapError::StaleHandle);
        }
        self.reclaim_pending_slot = Some(userdata.slot());
        Ok(())
    }

    /// The staged Core raw handle for one exact reservation, before publish.
    ///
    /// Test-only: the private retry entry reads it to close the same token
    /// after a refused rollback. An ordinary borrow never accepts it.
    #[cfg(test)]
    pub(super) fn pending_userdata_token(&self, userdata: UserdataRef) -> Result<u64, HeapError> {
        self.require_userdata(userdata)?;
        let Some(pending) = self.pending_userdata else {
            return Err(HeapError::StaleHandle);
        };
        if pending.slot != userdata.slot() || pending.generation != userdata.generation() {
            return Err(HeapError::StaleHandle);
        }
        pending.raw.ok_or(HeapError::StaleHandle)
    }

    /// Releases one empty userdata reservation made by
    /// [`Self::reserve_userdata`] and returns the slot generation after
    /// release.
    ///
    /// The exact pending record must still name this slot and generation, and
    /// the slot itself must carry no binding, edge, metatable, mode pointer,
    /// or carrier. Those checks are O(1): this call does not walk the roots or
    /// the owner chains, and it is not a rollback for an arbitrary published
    /// userdata. The next issuance takes the next generation (or the slot
    /// retires at the generation cap).
    pub(super) fn rollback_empty_userdata(
        &mut self,
        handle: UserdataRef,
    ) -> Result<u32, HeapError> {
        self.require_userdata(handle)?;
        self.ensure_sweep_open()?;
        let index = handle.slot() as usize;
        let Some(pending) = self.pending_userdata else {
            return Err(HeapError::StaleHandle);
        };
        if pending.slot != handle.slot() || pending.generation != handle.generation() {
            return Err(HeapError::StaleHandle);
        }
        let slot = &self.slots[index];
        if slot.token.is_some()
            || slot.edge_head.is_some()
            || slot.edge_tail.is_some()
            || slot.metatable.is_some()
            || slot.mode_edge.is_some()
            || slot.carrier.is_some()
        {
            return Err(HeapError::Scope(
                "userdata rollback is only valid for an empty reservation".to_string(),
            ));
        }
        self.pending_userdata = None;
        self.release_slot(handle.slot());
        Ok(self.slots[index].generation)
    }

    /// Clears the token stored on `table` without searching other slots.
    /// Does not close a host resource and does not sweep. Collection uses
    /// [`Self::clear_exact_token`] instead.
    pub fn unbind_token(&mut self, table: TableRef) -> Result<(), HeapError> {
        self.require_live(table)?;
        self.ensure_sweep_open()?;
        self.clear_slot_token(table.slot());
        Ok(())
    }

    /// Production variant of [`Self::unbind_token`] that also works during an
    /// ordinary parked sweep tail so late-published table rollback cannot fail
    /// with `SweepPending` after closing its typed resource token.
    pub(crate) fn unbind_token_production(&mut self, table: TableRef) -> Result<(), HeapError> {
        self.require_live(table)?;
        self.ensure_production_sweep_open()?;
        self.clear_slot_token(table.slot());
        Ok(())
    }

    /// Records one close attempt. The attempt is counted even when close
    /// returns an error, so a later retry can be metered on its own.
    pub(super) fn note_token_close(&mut self) {
        self.scan.token_closes += 1;
    }

    /// Clears `token` only when that exact slot, generation, kind, and raw
    /// handle still store it. A reused slot, including a successor, is left
    /// alone.
    pub(super) fn clear_exact_token(&mut self, token: DoomedToken) -> bool {
        self.scan.token_slot_checks += 1;
        let matches = self.slots.get(token.slot as usize).is_some_and(|slot| {
            slot.generation == token.generation
                && slot.kind == token.kind
                && slot.token == Some(token.raw)
        });
        if !matches {
            return false;
        }
        self.scan.token_slot_checks += 1;
        self.clear_slot_token(token.slot);
        true
    }

    /// True when a mark is already stored. Does not read slots, edges, or a batch.
    pub(super) fn has_saved_mark(&self) -> bool {
        self.mark.is_some()
    }

    /// True when a published sweep tail is stored. Does not read slots or edges.
    pub(crate) fn has_sweep_tail(&self) -> bool {
        self.sweep_tail.is_some()
    }

    /// True when the saved tail will release this exact issued table.
    ///
    /// Release calls `release_slot` by dead index without checking generation.
    /// Every dead index was live at publication. A dead index on the free list
    /// belongs to the released prefix, never the unreleased suffix; slots
    /// already free at publication and newly grown indices are absent from
    /// the dead list. This is only a Release admission predicate: Roots
    /// restarts its cursor and `unreleased_dead` returns an empty slice there.
    /// A false result alone does not authorize a write during Roots.
    /// [`Self::slot_matches`] validates the queried handle's live identity; it
    /// does not protect a replacement slot from the release walk. This searches
    /// the existing suffix and checks at most one slot record.
    pub(crate) fn saved_tail_releases(&self, table: TableRef) -> bool {
        let Some(tail) = self.sweep_tail.as_ref() else {
            return false;
        };
        tail.unreleased_dead().contains(&table.slot())
            && self.slot_matches(table.slot(), table.generation(), HandleKind::Table)
    }

    /// Provenance of the parked tail, if one is saved.
    pub(crate) fn sweep_tail_origin(&self) -> Option<sweep::TailOrigin> {
        self.sweep_tail.as_ref().map(sweep::SweepTail::origin)
    }

    /// Phase, cursor, and accounted roots. Does not scan or resume the tail.
    #[cfg(test)]
    pub fn saved_tail_state(&self) -> Option<SavedTailState> {
        let tail = self.sweep_tail.as_ref()?;
        let phase = match tail.phase() {
            sweep::TailPhase::Release => SavedTailPhase::Release,
            sweep::TailPhase::Roots => SavedTailPhase::Roots,
            sweep::TailPhase::Done => SavedTailPhase::Done,
        };
        Some(SavedTailState {
            phase,
            cursor: tail.cursor(),
            live_roots: tail.accounted_roots(),
            dead_len: tail.dead_len(),
        })
    }

    /// Copies the scan meter. Does not clear it and does not visit a slot.
    #[cfg(test)]
    pub fn scan_meter(&self) -> ScanMeter {
        self.scan
    }
    /// The table in one frame slot, if that slot holds a table. Does not scan.
    pub fn rooted_table(
        &self,
        frame: RootFrameId,
        slot: u32,
    ) -> Result<Option<TableRef>, HeapError> {
        let (start, width) = {
            let found = self.frame(frame)?;
            (found.start, found.width)
        };
        if slot >= width {
            return Err(HeapError::StaleFrame);
        }
        let index = start as usize + slot as usize;
        match self.roots.get(index).copied().flatten() {
            None => Ok(None),
            Some(Rooted::Table(table)) => Ok(Some(table)),
            Some(_) => Err(HeapError::StaleHandle),
        }
    }

    pub(super) fn root_slot_count(&self) -> usize {
        self.roots.len()
    }

    /// Reads one typed owner root slot without scanning.
    pub(crate) fn rooted_userdata(
        &self,
        frame: RootFrameId,
        slot: u32,
    ) -> Result<Option<UserdataRef>, HeapError> {
        let (start, width) = {
            let found = self.frame(frame)?;
            (found.start, found.width)
        };
        if slot >= width {
            return Err(HeapError::StaleFrame);
        }
        let index = start as usize + slot as usize;
        match self.roots.get(index).copied().flatten() {
            None => Ok(None),
            Some(Rooted::Userdata(userdata)) => Ok(Some(userdata)),
            Some(_) => Err(HeapError::StaleHandle),
        }
    }

    /// Reads one typed owner root slot without scanning.
    pub(crate) fn rooted_closure(
        &self,
        frame: RootFrameId,
        slot: u32,
    ) -> Result<Option<ClosureRef>, HeapError> {
        let (start, width) = {
            let found = self.frame(frame)?;
            (found.start, found.width)
        };
        if slot >= width {
            return Err(HeapError::StaleFrame);
        }
        let index = start as usize + slot as usize;
        match self.roots.get(index).copied().flatten() {
            None => Ok(None),
            Some(Rooted::Closure(closure)) => Ok(Some(closure)),
            Some(_) => Err(HeapError::StaleHandle),
        }
    }

    #[cfg(test)]
    pub(crate) fn stale_finalizer_closure_root(&mut self, frame: RootFrameId, slot: u32) {
        let closure = self.rooted_closure(frame, slot).unwrap().unwrap();
        let index = (self.frame(frame).unwrap().start + slot) as usize;
        self.roots[index] = Some(Rooted::Closure(ClosureRef::closure(
            self.domain,
            closure.slot(),
            closure.generation().checked_add(1).unwrap(),
        )));
    }

    /// Domain that issued handles for this heap. Does not read slots.
    pub(super) fn domain(&self) -> u64 {
        self.domain
    }

    /// Next nonzero epoch for slot weak-start and rescan-queue tags. Wrapping
    /// skips zero, so a new mark never accepts a stale tag.
    fn advance_rescan_epoch(&mut self) -> u64 {
        loop {
            self.rescan_epoch = self.rescan_epoch.wrapping_add(1);
            if self.rescan_epoch != 0 {
                return self.rescan_epoch;
            }
        }
    }

    /// A saved tail owns the graph. Checked after handle and capacity validation,
    /// and before the first write or chain walk of a commit.
    fn ensure_sweep_open(&self) -> Result<(), HeapError> {
        if self.sweep_tail.is_some() {
            Err(HeapError::SweepPending)
        } else {
            Ok(())
        }
    }

    /// Admit ordinary fields on a table issued after publication. Marked
    /// owners keep their existing, narrower operations over a published tail.
    /// Callers have checked handle identities; during Release a physically
    /// live owner, table key, or table value can still be condemned.
    fn ensure_field_write_open(
        &self,
        owner: TableRef,
        key: &EdgeKey,
        value: Option<&EdgeValue>,
    ) -> Result<(), HeapError> {
        let Some(tail) = self.sweep_tail.as_ref() else {
            return Ok(());
        };
        // Selection records the dead indices in ascending slot order.
        let will_release = |slot| tail.unreleased_dead().binary_search(&slot).is_ok();
        let slot = &self.slots[owner.slot() as usize];
        if tail.phase() != sweep::TailPhase::Release
            || tail.origin() != TailOrigin::Ordinary
            || Self::slot_marked(&slot.state)
            || !matches!(slot.carrier, Some(SlotCarrier::Table(_)))
            || will_release(owner.slot())
        {
            return Err(HeapError::SweepPending);
        }
        match key {
            EdgeKey::Utf8(_)
            | EdgeKey::Bytes(_)
            | EdgeKey::Bool(_)
            | EdgeKey::Number(_)
            | EdgeKey::Field(Self::MODE_FIELD) => {}
            EdgeKey::Object {
                slot,
                kind: HandleKind::Table,
                ..
            } if !will_release(*slot) => {}
            _ => return Err(HeapError::SweepPending),
        }
        match value {
            None | Some(EdgeValue::Scalar(_)) => Ok(()),
            Some(EdgeValue::Table { slot, .. }) if !will_release(*slot) => Ok(()),
            _ => Err(HeapError::SweepPending),
        }
    }

    /// Refuses a userdata allocation or edge write that has no full barrier.
    ///
    /// A saved tail is reported first. A parked mark, including paused gray, is
    /// `MarkDenied`. `alloc_slot` only checks the tail, so callers that cannot
    /// barrier the new node must use this before taking or growing a slot.
    fn deny_unbarriered(&self) -> Result<(), HeapError> {
        self.ensure_sweep_open()?;
        if self.mark.is_some() {
            return Err(HeapError::MarkDenied);
        }
        Ok(())
    }

    fn ensure_published_tail(&self) -> Result<(), HeapError> {
        if self.sweep_tail.is_some() {
            Ok(())
        } else {
            Err(HeapError::SweepDenied)
        }
    }

    /// Spends `budget` on the saved tail. Zero restores it without a scan.
    pub(super) fn resume_sweep_tail(&mut self, budget: u64) -> TailResume {
        let Some(tail) = self.sweep_tail.take() else {
            return TailResume::Denied;
        };
        match tail.drive(self, budget) {
            sweep::TailStep::Paused(tail) => {
                self.sweep_tail = Some(tail);
                TailResume::Paused
            }
            sweep::TailStep::Completed(report) => TailResume::Completed(report),
        }
    }

    /// Finishes a saved tail before a fresh pure-heap cycle. No tail is a no-op.
    fn drain_sweep_tail(&mut self) {
        let Some(tail) = self.sweep_tail.take() else {
            return;
        };
        match tail.drive(self, u64::MAX) {
            sweep::TailStep::Completed(_) => {}
            sweep::TailStep::Paused(tail) => {
                self.sweep_tail = Some(tail);
                debug_assert!(false, "a full budget must finish a saved sweep tail");
            }
        }
    }

    pub(super) fn open_scheduler_mark(&mut self) -> Result<(), HeapError> {
        mark::ParkedMark::open_ordinary(self)
    }

    pub(super) fn open_scheduler_mark_production(&mut self) -> Result<(), HeapError> {
        mark::ParkedMark::open_ordinary_production(self)
    }

    /// Saves one mark for a private step cycle. Does not scan.
    pub(super) fn open_private_step(&mut self) -> Result<(), HeapError> {
        mark::ParkedMark::open_saved(self)
    }

    /// Marks once, then drains the pending-close enumerator. Each slot check
    /// is one scan unit. The drain finishes before this returns, so host close
    /// still sees every doomed token and the original mark snapshot. A partial
    /// pulse is not returned from here and is not given to sweep.
    pub(super) fn mark_and_doomed_tokens(&mut self) -> DoomedMark {
        let modes = self.mark_reachable();
        self.drain_pending_close(modes)
    }

    /// The private single-shot entry's mark: the same ordinary mark, then one
    /// selection scan for finalizer-eligible userdata after the gray, rescan,
    /// and late work has emptied, then the usual pending-close enumeration.
    ///
    /// Selection marks each raw-`__gc`-positive userdata through the ordinary
    /// target follow, so `open_owner` follows its metatable edge and the
    /// metatable's own strong entries are scanned by the ordinary gray loop.
    /// A raw-`__gc`-negative candidate is settled instead: it is not marked,
    /// not queued, and not retained, but a live marked generation is
    /// value-dead for weak publication. The phase does not run in
    /// [`Self::mark_and_doomed_tokens`], so an ordinary host collection
    /// neither selects new objects nor charges the selection units. A second
    /// selecting pass skips a slot that is already pending or settled.
    pub(super) fn mark_and_pending_tokens(&mut self) -> DoomedMark {
        let modes = self.mark_reachable_selecting_pending();
        self.drain_pending_close(modes)
    }

    /// Advances a saved mark with the borrowed batch. `None` means the same
    /// state was written back and tokens were not enumerated. `Some` is the
    /// owned close list of a finished mark; the saved state is already gone.
    pub(super) fn take_finished_saved_mark(
        &mut self,
        budget: u64,
        batch: &[Rooted],
    ) -> Result<Option<DoomedMark>, HeapError> {
        if !self.has_private_mark() {
            return Err(HeapError::MarkDenied);
        }
        let (_view, snapshot) = self.advance_saved_mark_with_root_batch(budget, batch)?;
        Ok(snapshot.map(|modes| self.drain_pending_close(modes)))
    }

    fn drain_pending_close(&mut self, modes: MarkSnapshot) -> DoomedMark {
        let mut session = PendingCloseSession::start(self, modes);
        session.drain();
        session.finish()
    }

    /// The production close window's enumeration. Only slots that actually
    /// store a host token are candidates, so a tokenless capacity slot is
    /// never read. The walk is still ascending by slot index and still checks
    /// each visited slot's live/unmarked/token state; a visited real slot is
    /// one `node_slot_visits` unit. It runs to completion synchronously, so
    /// the same caller still closes every token and publishes the tail.
    fn drain_pending_close_bound(&mut self, modes: MarkSnapshot) -> DoomedMark {
        let mut session = PendingCloseSession::start(self, modes);
        session.drain_bound();
        session.finish()
    }

    /// Non-moving mark from explicit roots, then one sweep of unmarked nodes.
    /// Freed slots are reused with a bumped generation. A slot whose next
    /// generation would pass `max_generation` is retired instead.
    ///
    /// A saved published tail is drained first, then this starts a fresh cycle.
    /// This is the pure-heap collector. A host heap must use `heap::collect`,
    /// which closes tokens before [`Self::sweep_marked`]. A dead slot that
    /// still stores a bound host token is refused by the shared sweep
    /// selection, before weak publication or release, so this path cannot
    /// skip a typed resource.
    ///
    /// # Panics
    ///
    /// Panics when the shared selection step reaches an unmarked live slot
    /// that still carries a bound host token. This method has no
    /// `HostContext`, so it cannot close that resource. The host collector
    /// closes every doomed token first and clears the binding.
    pub fn collect(&mut self) -> CollectReport {
        self.drain_sweep_tail();
        self.install_collect_roots(None);
        let modes = self.mark_reachable();
        self.sweep_marked(modes)
    }

    /// Releases nodes the current mark did not reach. Does not mark again.
    ///
    /// [`SweepSession`] drains the same sweep used by [`Self::collect`] and
    /// by [`MarkSession::sweep`]. `heap::collect` reaches it through this
    /// function after tokens close. The report is built once, after the drain.
    /// This function does not return a partial sweep. The shared selection
    /// step refuses (panics on) a dead slot that still stores a host token:
    /// a host caller must close and clear every doomed binding first.
    pub(super) fn sweep_marked(&mut self, modes: MarkSnapshot) -> CollectReport {
        // The atomic phase of a full cycle: the mark is done, so fix the
        // estimate at the heap total now. Release only reduces it by the bytes
        // it actually frees; completion never rebuilds it from the total.
        self.scheduler_freeze_cycle();
        let mut session = SweepSession::start(self, modes);
        session.drain();
        session.report()
    }

    /// Refuses a parked mark without clearing it. Otherwise the same fresh
    /// mark and pending-close enumeration as [`Self::mark_and_doomed_tokens`].
    pub(super) fn begin_private_cycle(&mut self) -> Result<DoomedMark, HeapError> {
        if self.mark.is_some() || self.has_mark_cleanup() {
            return Err(HeapError::MarkActive);
        }
        if self.sweep_tail.is_some() {
            return Err(HeapError::SweepPending);
        }
        Ok(self.mark_and_doomed_tokens())
    }

    /// Same sweep session from selection through release. The callback runs
    /// once, after Owners and before Release, and only when that sweep
    /// publishes: a dead slot exists, or a retained pending finalizer needs
    /// its weak values cleared.
    pub(super) fn sweep_observing<R>(
        &mut self,
        modes: MarkSnapshot,
        observe: impl for<'a> FnOnce(&'a PublishedRead<'a>) -> R,
    ) -> (CollectReport, Option<R>) {
        let mut session = SweepSession::start(self, modes);
        let seen = session.observe_before_release(observe);
        session.drain();
        (session.report(), seen)
    }

    /// Publishes weak edges and stores the release tail. No dead slot and no
    /// retained pending finalizer finishes the sweep and records the one
    /// report.
    ///
    /// This entry is the ordinary publication: the saved tail records
    /// [`TailOrigin::Ordinary`]. The private pending-finalizer selection
    /// publishes through [`Self::halt_at_publish_finalizer`] instead, so the
    /// provenance is bound when the tail is created and never depends on the
    /// queue contents or on state left by an earlier call.
    pub(super) fn halt_at_publish(&mut self, modes: MarkSnapshot) -> PublishHalt {
        self.halt_at_publish_selecting(modes, TailOrigin::Ordinary)
    }

    /// The same weak publication after the private pending-finalizer
    /// selection. The saved tail records [`TailOrigin::Finalizer`], which no
    /// later continuation can mistake for an ordinary publication.
    pub(super) fn halt_at_publish_finalizer(&mut self, modes: MarkSnapshot) -> PublishHalt {
        self.halt_at_publish_selecting(modes, TailOrigin::Finalizer)
    }

    /// Shared publish body. `origin` is the selecting provenance of the
    /// caller's own mark and is stored on the tail in the same step.
    fn halt_at_publish_selecting(
        &mut self,
        modes: MarkSnapshot,
        origin: TailOrigin,
    ) -> PublishHalt {
        debug_assert!(self.sweep_tail.is_none(), "publish must not stack a tail");
        #[cfg(test)]
        if let Some(slot) = self.reclaim_pending_slot.take()
            && let Some(stored) = self.slots.get_mut(slot as usize)
            && stored.pending_finalizer
            && matches!(stored.state, SlotState::Live { marked: true })
        {
            stored.state = SlotState::Live { marked: false };
        }
        let mut session = match origin {
            TailOrigin::Ordinary => SweepSession::start(self, modes),
            TailOrigin::Finalizer => SweepSession::start_selecting_finalizer(self, modes),
        };
        if !session.reach_before_owners() {
            session.drain();
            return PublishHalt::Completed(session.report());
        }
        let (heads, edges) = session
            .publish_counts()
            .expect("the owner boundary publishes once");
        let tail = session.into_release_tail();
        self.sweep_tail = Some(tail);
        PublishHalt::Published { heads, edges }
    }

    /// Reports whether `handle` names a live table in this heap.
    pub fn alive(&self, handle: TableRef) -> bool {
        self.require_live(handle).is_ok()
    }

    /// Reports whether `handle` names a live closure in this heap.
    pub fn closure_alive(&self, handle: ClosureRef) -> bool {
        self.require_closure(handle).is_ok()
    }

    /// Reports whether `handle` names a live upvalue in this heap.
    pub fn upvalue_alive(&self, handle: UpvalueRef) -> bool {
        self.require_upvalue(handle).is_ok()
    }

    /// Reports whether `handle` names a live bare userdata in this heap.
    pub fn userdata_alive(&self, handle: UserdataRef) -> bool {
        self.require_userdata(handle).is_ok()
    }

    /// Generation stored in one slot, if that slot exists. Test-only: the
    /// generation check for a live handle is its own typed accessor.
    #[cfg(test)]
    pub(crate) fn slot_generation(&self, slot: u32) -> Option<u32> {
        self.slots
            .get(slot as usize)
            .map(|stored| stored.generation)
    }

    #[cfg(test)]
    pub(crate) fn cancel_root_mark_for_test(
        &mut self,
        frame: RootFrameId,
        rooted: TableRef,
    ) -> Result<(), HeapError> {
        self.open_scheduler_mark()?;
        let mut submission = RootSubmission::NotSubmitted;
        for _ in 0..1024 {
            if self
                .saved_mark_query()
                .is_some_and(|(phase, _)| phase == "roots")
                && self.table_marked(rooted)
            {
                return self.leave_roots(frame);
            }
            self.advance_ordinary_mark(1, &[], &mut submission);
        }
        Err(HeapError::MarkDenied)
    }

    /// Physical cursor gap in this exact table generation, before and after publication.
    #[cfg(test)]
    pub(crate) fn number_cursor_gap(&self, owner: TableRef, number: f64) -> Option<(u32, u32)> {
        self.require_live(owner).ok()?;
        let key = EdgeKey::number(number);
        let index = self.find_matching(owner.slot(), |stored| stored == &key)?;
        let edge = self.edge_slots[index as usize].edge.as_ref()?;
        edge.value
            .is_cursor_gap()
            .then_some((index, self.slots[owner.slot() as usize].generation))
    }

    /// Whether one slot is physically live. Test-only.
    #[cfg(test)]
    pub(crate) fn slot_is_live(&self, slot: u32) -> bool {
        self.slots
            .get(slot as usize)
            .is_some_and(|stored| matches!(stored.state, SlotState::Live { .. }))
    }

    /// Ascending slot indices whose token is `Some`. Test-only read of the
    /// private bound-slot index; it does not scan the slot vector.
    #[cfg(test)]
    pub(crate) fn bound_slots_witness(&self) -> Vec<u32> {
        self.bound_slots.iter().copied().collect()
    }

    /// Owner chains the legacy rollback edge walk opened since the heap was
    /// created. Test-only observation for the empty-reservation rollback.
    #[cfg(test)]
    pub(crate) fn rollback_owner_visits(&self) -> u64 {
        self.rollback_owner_visits
    }

    /// Clears the recorded selection slot indices. Test-only.
    #[cfg(test)]
    pub(super) fn clear_selection_slot_trace(&mut self) {
        self.selection_slot_trace.borrow_mut().clear();
    }

    /// Slot indices actually indexed since the last clear. Test-only.
    #[cfg(test)]
    pub(super) fn selection_slot_trace(&self) -> Vec<u32> {
        self.selection_slot_trace.borrow().clone()
    }

    /// Edge records read by the raw `__gc` selection lookup since the last
    /// clear, as `(metatable_slot, edge_record_index)`. Test-only.
    #[cfg(test)]
    pub(crate) fn pending_gc_edge_trace(&self) -> Vec<(u32, u32)> {
        self.pending_gc_edge_trace.borrow().clone()
    }

    /// Clears the raw `__gc` edge-read trace. Test-only.
    #[cfg(test)]
    pub(crate) fn clear_pending_gc_edge_trace(&mut self) {
        self.pending_gc_edge_trace.borrow_mut().clear();
    }

    /// Live-userdata chain nodes read by the private selection since the last
    /// clear, as `(slot, generation)` in visit order. Test-only: each entry is
    /// one real slot-record read, not a selected-record count.
    #[cfg(test)]
    pub(crate) fn pending_live_trace(&self) -> Vec<(u32, u32)> {
        self.pending_live_trace.borrow().clone()
    }

    /// Clears the live-userdata chain-read trace. Test-only.
    #[cfg(test)]
    pub(crate) fn clear_pending_live_trace(&mut self) {
        self.pending_live_trace.borrow_mut().clear();
    }

    /// Records one pending-finalizer record whose typed owner borrow and
    /// exact slot/generation check passed. Test-only; the push is the real
    /// success boundary in the pre-publication verifier.
    #[cfg(test)]
    pub(crate) fn record_owner_verification_success(&self, slot: u32, generation: u32) {
        self.owner_verification_trace
            .borrow_mut()
            .push((slot, generation));
    }

    /// Identities that passed the real pending-finalizer owner check since
    /// the last clear, in record order. Test-only.
    #[cfg(test)]
    pub(crate) fn owner_verification_trace(&self) -> Vec<(u32, u32)> {
        self.owner_verification_trace.borrow().clone()
    }

    /// Number of real pending-finalizer owner-check successes since the last
    /// clear. Test-only; a prefix of a refused pass stays visible.
    #[cfg(test)]
    pub(crate) fn owner_verification_successes(&self) -> usize {
        self.owner_verification_trace.borrow().len()
    }

    /// Clears the real owner-verification success trace. Test-only.
    #[cfg(test)]
    pub(crate) fn clear_owner_verification_trace(&mut self) {
        self.owner_verification_trace.borrow_mut().clear();
    }

    /// Walks the live-userdata chain head to tail and asserts each link is
    /// internally consistent at its exact generation. Test-only observation
    /// for release, rollback, neighbour, and same-slot successor checks.
    #[cfg(test)]
    pub(crate) fn live_userdata_chain(&self) -> Vec<(u32, u32)> {
        let mut chain = Vec::new();
        let mut previous = None;
        let mut cursor = self.live_userdata_head;
        while let Some((index, generation)) = cursor {
            let slot = self
                .slots
                .get(index as usize)
                .expect("a live-userdata chain node names a slot");
            assert_eq!(slot.generation, generation, "chain generation");
            assert_eq!(slot.kind, HandleKind::Userdata, "chain node kind");
            assert!(slot.live_userdata_linked, "chain node is linked");
            assert_eq!(slot.live_userdata_prev, previous, "chain back link");
            chain.push((index, generation));
            previous = Some((index, generation));
            cursor = slot.live_userdata_next;
            assert!(chain.len() <= self.slots.len(), "chain must not cycle");
        }
        assert_eq!(previous, self.live_userdata_tail, "chain tail");
        chain
    }

    /// Identities currently linked in the settlement journal, from the head.
    /// Test-only: the walk observes membership and does not count as a
    /// rollback visit or as a successful-pass drain.
    #[cfg(test)]
    pub(crate) fn settlement_journal_members(&self) -> Vec<(u32, u32)> {
        let mut members = Vec::new();
        let mut cursor = self.settlement_head;
        while let Some(index) = cursor {
            let Some(slot) = self.slots.get(index as usize) else {
                break;
            };
            members.push((index, slot.settlement_generation));
            cursor = slot.settlement_next;
        }
        members
    }

    /// Number of identities currently linked in the settlement journal.
    /// Test-only.
    #[cfg(test)]
    pub(crate) fn settlement_journal_len(&self) -> u32 {
        self.settlement_journal_len
    }

    /// Takes the identities actually visited by a failed-pass journal
    /// rollback, in visit order. Test-only; a successful pass and Release
    /// leave the trace empty.
    #[cfg(test)]
    pub(crate) fn take_settlement_journal_trace(&mut self) -> Vec<(u32, u32)> {
        std::mem::take(&mut *self.settlement_journal_trace.borrow_mut())
    }

    #[cfg(test)]
    pub(crate) fn limits_for_test(&self) -> HeapLimits {
        self.limits
    }

    #[cfg(test)]
    pub(crate) fn constrain_capture_limits(&mut self, limits: HeapLimits) {
        self.limits = limits;
    }

    /// Current occupancy. Peaks count storage, not only live objects.
    /// Does not collect and does not add scan counts.
    pub fn stats(&self) -> HeapStats {
        HeapStats {
            live_nodes: self.live_nodes(),
            live_roots: self.live_roots(),
            live_edges: self.live_edge_count,
            node_slots: self.slots.len() as u32,
            root_slots: self.roots.len() as u32,
            edge_slots: self.occupied_edges,
            collections: self.collections,
            last_marked: self.last_marked,
            peak_nodes: self.peak_nodes,
            peak_roots: self.peak_roots,
            peak_edges: self.peak_edges,
        }
    }

    /// Logical bytes of this private heap, as KiB. Same meter as
    /// [`Self::logical_bytes`]. Does not collect and does not touch the scan meter.
    pub fn logical_kib(&self) -> f64 {
        self.logical_bytes() as f64 / 1024.0
    }

    /// Logical allocated bytes of this private heap.
    ///
    /// Charged:
    /// - each slot record (`slots.len()`, including a free or retired record
    ///   that still occupies the vector)
    /// - each edge record (`occupied_edges`, including a weak-cleared cursor
    ///   gap and excluding a free slot and backing capacity)
    /// - the stored length of a string or byte payload in those edge records
    ///
    /// Not charged:
    /// - `Vec` capacity above `len`, and string or byte capacity above `len`
    /// - root frames and the free-list (a frame leave truncates roots before
    ///   collection, so charging them would drop the reading first)
    /// - the issued carrier array (Core identity, not a string payload)
    /// - Core locals, temporaries, and strings that are not stored in an edge
    /// - the borrowed `next` cursor (not a heap record)
    ///
    /// A weak clear keeps the cursor key charged and releases only the value
    /// payload. The read is the two lengths plus one counter: no scan, no
    /// mark, and no change to `collections` or the scan meter. This is not a
    /// LuaJIT allocator, not whole-VM bytes, and not string interning.
    ///
    /// The record product fits in `u64`: each vector length is capped by a
    /// `u32` limit, and a record stride is far below `2^32`. Each edge counts
    /// its own reference payload. The same Core `Arc` referenced by more than
    /// one edge is charged once per edge.
    pub fn logical_bytes(&self) -> u64 {
        let nodes = (self.slots.len() as u64) * (std::mem::size_of::<Slot>() as u64);
        let edges = (u64::from(self.occupied_edges)) * (std::mem::size_of::<Edge>() as u64);
        nodes + edges + self.payload_bytes
    }

    pub(crate) fn require_live(&self, handle: TableRef) -> Result<(), HeapError> {
        self.require_kind(
            handle.domain(),
            handle.slot(),
            handle.generation(),
            HandleKind::Table,
        )
    }

    pub(crate) fn require_closure(&self, handle: ClosureRef) -> Result<(), HeapError> {
        self.require_kind(
            handle.domain(),
            handle.slot(),
            handle.generation(),
            HandleKind::Closure,
        )
    }

    fn require_upvalue(&self, handle: UpvalueRef) -> Result<(), HeapError> {
        self.require_kind(
            handle.domain(),
            handle.slot(),
            handle.generation(),
            HandleKind::Upvalue,
        )
    }

    pub(crate) fn require_userdata(&self, handle: UserdataRef) -> Result<(), HeapError> {
        self.require_kind(
            handle.domain(),
            handle.slot(),
            handle.generation(),
            HandleKind::Userdata,
        )
    }

    fn require_kind(
        &self,
        domain: u64,
        slot: u32,
        generation: u32,
        kind: HandleKind,
    ) -> Result<(), HeapError> {
        if domain != self.domain {
            return Err(HeapError::WrongDomain);
        }
        if self.slot_matches(slot, generation, kind) {
            return Ok(());
        }
        let live_other_kind = self.slots.get(slot as usize).is_some_and(|stored| {
            stored.generation == generation
                && stored.kind != kind
                && matches!(stored.state, SlotState::Live { .. })
        });
        if live_other_kind {
            Err(HeapError::WrongKind)
        } else {
            Err(HeapError::StaleHandle)
        }
    }

    fn slot_matches(&self, index: u32, generation: u32, kind: HandleKind) -> bool {
        self.slots.get(index as usize).is_some_and(|slot| {
            slot.generation == generation
                && slot.kind == kind
                && matches!(slot.state, SlotState::Live { .. })
        })
    }

    /// Drops any parked mark, then marks from the current roots.
    /// A later close failure does not put that mark back.
    fn mark_reachable(&mut self) -> MarkSnapshot {
        self.abandon_mark();
        self.drain_mark()
    }

    /// Drops any parked mark, then runs one mark whose selection phase scans
    /// for finalizer-eligible userdata after the ordinary work empties.
    /// Selection records and marks each chosen userdata; its metatable graph
    /// is then scanned by the same gray loop. A close failure after this mark
    /// does not put the mark back, but the records and marked bits remain
    /// until the next reset, so a retry marks the same records again.
    fn mark_reachable_selecting_pending(&mut self) -> MarkSnapshot {
        self.abandon_mark();
        let mut session = MarkSession::start_selecting_pending(self);
        session.drain();
        session.into_snapshot()
    }

    /// Links one freshly allocated userdata at the live-chain head.
    ///
    /// The caller has already committed the live slot at `generation`. The
    /// append is four link writes and the two head/tail fields; it grows
    /// nothing and moves no other node. A slot that is already linked is a
    /// caller bug.
    fn link_live_userdata_head(&mut self, index: u32, generation: u32) {
        debug_assert_eq!(self.slots[index as usize].generation, generation);
        debug_assert_eq!(self.slots[index as usize].kind, HandleKind::Userdata);
        debug_assert!(matches!(
            self.slots[index as usize].state,
            SlotState::Live { .. }
        ));
        debug_assert!(!self.slots[index as usize].live_userdata_linked);
        let head = self.live_userdata_head;
        {
            let slot = &mut self.slots[index as usize];
            slot.live_userdata_prev = None;
            slot.live_userdata_next = head;
            slot.live_userdata_linked = true;
        }
        if let Some((head_index, head_generation)) = head {
            let head_slot = &mut self.slots[head_index as usize];
            debug_assert_eq!(head_slot.generation, head_generation);
            debug_assert!(head_slot.live_userdata_linked);
            debug_assert!(head_slot.live_userdata_prev.is_none());
            head_slot.live_userdata_prev = Some((index, generation));
        }
        self.live_userdata_head = Some((index, generation));
        if self.live_userdata_tail.is_none() {
            self.live_userdata_tail = Some((index, generation));
        }
    }

    /// Unlinks one live userdata from the chain in constant work.
    ///
    /// The links carry the exact generation of each neighbour, so a successor
    /// generation cannot be reached through an old link. A slot that is not
    /// linked is left alone: release of a table, closure, or cell does not
    /// touch this chain. The head and tail updates are the same bounded
    /// neighbour writes; no node is scanned, moved, or sorted.
    fn unlink_live_userdata(&mut self, index: u32) {
        if !self.slots[index as usize].live_userdata_linked {
            return;
        }
        debug_assert_eq!(self.slots[index as usize].kind, HandleKind::Userdata);
        let identity = (index, self.slots[index as usize].generation);
        let prev = self.slots[index as usize].live_userdata_prev.take();
        let next = self.slots[index as usize].live_userdata_next.take();
        self.slots[index as usize].live_userdata_linked = false;
        match prev {
            Some((prev_index, prev_generation)) => {
                let prev_slot = &mut self.slots[prev_index as usize];
                debug_assert_eq!(prev_slot.generation, prev_generation);
                debug_assert!(prev_slot.live_userdata_linked);
                debug_assert_eq!(prev_slot.live_userdata_next, Some(identity));
                prev_slot.live_userdata_next = next;
            }
            None => {
                debug_assert_eq!(self.live_userdata_head, Some(identity));
                self.live_userdata_head = next;
            }
        }
        match next {
            Some((next_index, next_generation)) => {
                let next_slot = &mut self.slots[next_index as usize];
                debug_assert_eq!(next_slot.generation, next_generation);
                debug_assert!(next_slot.live_userdata_linked);
                debug_assert_eq!(next_slot.live_userdata_prev, Some(identity));
                next_slot.live_userdata_prev = prev;
            }
            None => {
                debug_assert_eq!(self.live_userdata_tail, Some(identity));
                self.live_userdata_tail = prev;
            }
        }
    }

    fn release_slot(&mut self, index: u32) {
        // A live userdata leaves the selection chain before the generation
        // advances, the state becomes Free/Retired, or any field is cleared.
        // The unlink is the released slot's own two neighbours and two links,
        // never a walk of the chain and never a pending-queue read.
        if self.slots[index as usize].kind == HandleKind::Userdata {
            self.unlink_live_userdata(index);
        } else {
            debug_assert!(
                !self.slots[index as usize].live_userdata_linked,
                "a non-userdata slot cannot join the live-userdata chain"
            );
        }
        debug_assert!(
            self.slots[index as usize].edge_head.is_none()
                && self.slots[index as usize].edge_tail.is_none(),
            "owner chain must already be unlinked; release does not scan edges"
        );
        if self.pending_userdata.is_some_and(|pending| {
            pending.slot == index && pending.generation == self.slots[index as usize].generation
        }) {
            debug_assert!(
                self.pending_userdata
                    .is_some_and(|pending| pending.raw.is_none()),
                "a registered userdata reservation reached release without its mark retention"
            );
            self.pending_userdata = None;
        }
        // A pending record is a host-retained edge; a selected slot must not
        // reach release. The per-slot flag is the bounded invariant: release
        // reads only this slot, never the pending queue.
        debug_assert!(
            !self.slots[index as usize].pending_finalizer,
            "a pending finalizer reached release without its retirement"
        );
        self.slots[index as usize].pending_finalizer = false;
        self.slots[index as usize].pending_next = None;
        self.slots[index as usize].pending_raw = None;
        self.slots[index as usize].pending_generation = 0;
        self.slots[index as usize].finalizer_settled = false;
        self.slots[index as usize].pending_gc_generation = 0;
        self.slots[index as usize].pending_gc_round = 0;
        self.slots[index as usize].pending_gc_non_nil = false;
        let mark = self.mark.as_mut();
        mark::release_ordinary_gray(mark, &mut self.slots, index);
        let mark = self.mark.as_mut();
        mark::release_rescan_slot(mark, &mut self.slots, index);
        let mark = self.mark.as_mut();
        mark::release_late_slot(mark, &mut self.slots, index);
        if self.slots[index as usize].metatable.take().is_some() {
            self.metatable_edges = self.metatable_edges.saturating_sub(1);
        }
        self.clear_slot_token(index);
        let slot = &mut self.slots[index as usize];
        slot.carrier = None;
        slot.edge_head = None;
        slot.edge_tail = None;
        slot.mode_edge = None;
        slot.mode_epoch = 0;
        slot.mode_generation = 0;
        slot.mode_round = 0;
        slot.mode_weak = WeakMode::default();
        slot.mode_checked_generation = 0;
        slot.mode_checked_round = 0;
        slot.mode_checked_epoch = 0;
        slot.close_publish_mt_round = 0;
        slot.close_publish_mt = None;
        slot.discover_generation = 0;
        slot.discover_batch = 0;
        slot.discover_round = 0;
        slot.discover_old_mode = WeakMode::default();
        if slot.generation >= self.limits.max_generation {
            slot.state = SlotState::Retired;
            return;
        }
        slot.generation = slot.generation.saturating_add(1);
        slot.state = SlotState::Free;
        self.free_list.push(index);
    }

    fn remove_edges_touching(&mut self, slot: u32) {
        for owner in 0..self.slots.len() {
            #[cfg(test)]
            {
                self.rollback_owner_visits += 1;
            }
            let mut prev = None;
            let mut cursor = self.slots[owner].edge_head;
            while let Some(index) = cursor {
                let next = self.edge_slots[index as usize].next;
                let incident = {
                    let edge = self.edge_slots[index as usize]
                        .edge
                        .as_ref()
                        .expect("owner chain holds an occupied record");
                    owner as u32 == slot
                        || edge.value.object_slot() == Some(slot)
                        || edge_key_is_slot(&edge.key, slot)
                };
                if incident {
                    self.unlink_at(owner as u32, prev, index);
                } else {
                    prev = Some(index);
                }
                cursor = next;
            }
        }
        debug_assert!(self.slots[slot as usize].edge_head.is_none());
        debug_assert!(self.slots[slot as usize].edge_tail.is_none());
    }

    fn clear_rooted_to(&mut self, rooted: Rooted) {
        for root in &mut self.roots {
            if *root == Some(rooted) {
                *root = None;
            }
        }
    }

    fn rooted_alive(&self, rooted: Rooted) -> bool {
        match rooted {
            Rooted::Table(handle) => self.alive(handle),
            Rooted::Closure(handle) => self.closure_alive(handle),
            Rooted::Upvalue(handle) => self.upvalue_alive(handle),
            Rooted::Userdata(handle) => self.userdata_alive(handle),
        }
    }

    fn issued_frame(&self, index: u32, generation: u32) -> RootFrameId {
        RootFrameId {
            index,
            generation,
            domain: self.domain,
        }
    }

    /// A nonzero domain from another heap is refused before any frame scan.
    /// Domain zero is the IR name from [`RootFrameId::from_parts`].
    fn check_domain(&self, id: RootFrameId) -> Result<(), HeapError> {
        if id.domain != 0 && id.domain != self.domain {
            return Err(HeapError::WrongDomain);
        }
        Ok(())
    }

    /// Compares two frame names on this heap.
    ///
    /// A nonzero domain from another heap is [`HeapError::WrongDomain`] before
    /// the names are compared. Domain zero is the IR name from
    /// [`RootFrameId::from_parts`] and is resolved only as a name on this heap.
    /// A match is an observation. It does not prove the frame is open, top, or
    /// writable, and it does not authorize a later write or retirement.
    pub fn root_frames_match(
        &self,
        left: RootFrameId,
        right: RootFrameId,
    ) -> Result<bool, HeapError> {
        self.check_domain(left)?;
        self.check_domain(right)?;
        Ok(left.index == right.index && left.generation == right.generation)
    }

    fn frame(&self, id: RootFrameId) -> Result<&Frame, HeapError> {
        self.check_domain(id)?;
        self.frames
            .iter()
            .find(|frame| frame.index == id.index && frame.generation == id.generation)
            .ok_or(HeapError::StaleFrame)
    }

    fn live_nodes(&self) -> u32 {
        self.slots
            .iter()
            .filter(|slot| matches!(slot.state, SlotState::Live { .. }))
            .count() as u32
    }

    fn live_roots(&self) -> u32 {
        self.roots.iter().filter(|root| root.is_some()).count() as u32
    }

    fn note_node_peak(&mut self) {
        self.peak_nodes = self.peak_nodes.max(self.slots.len() as u32);
    }

    fn note_root_peak(&mut self) {
        self.peak_roots = self.peak_roots.max(self.roots.len() as u32);
    }

    fn note_edge_peak(&mut self) {
        self.peak_edges = self.peak_edges.max(self.occupied_edges);
    }

    fn find_key(&self, owner: u32, key: &EdgeKey) -> Option<u32> {
        self.find_matching(owner, |stored| stored == key)
    }

    fn find_matching(&self, owner: u32, matches_key: impl Fn(&EdgeKey) -> bool) -> Option<u32> {
        let mut cursor = self.slots.get(owner as usize)?.edge_head;
        while let Some(index) = cursor {
            let record = &self.edge_slots[index as usize];
            if record
                .edge
                .as_ref()
                .is_some_and(|edge| matches_key(&edge.key))
            {
                return Some(index);
            }
            cursor = record.next;
        }
        None
    }

    fn take_edge_slot(&mut self) -> u32 {
        if let Some(index) = self.edge_free_head {
            let next = self.edge_slots[index as usize].next;
            self.edge_free_head = next;
            self.edge_slots[index as usize].next = None;
            debug_assert!(self.edge_slots[index as usize].edge.is_none());
            return index;
        }
        let index = u32::try_from(self.edge_slots.len()).expect("edge index fits in u32");
        self.edge_slots.push(EdgeSlot {
            next: None,
            edge: None,
            late_epoch: 0,
            late_owner: 0,
            late_value: None,
            late_key: None,
            late_prev: None,
            late_next: None,
        });
        index
    }

    fn append_tail(&mut self, owner: u32, index: u32) {
        self.edge_slots[index as usize].next = None;
        let tail = self.slots[owner as usize].edge_tail;
        match tail {
            Some(tail) => self.edge_slots[tail as usize].next = Some(index),
            None => self.slots[owner as usize].edge_head = Some(index),
        }
        self.slots[owner as usize].edge_tail = Some(index);
    }

    fn unlink_key(&mut self, owner: u32, key: &EdgeKey) -> Result<(), HeapError> {
        self.ensure_sweep_open()?;
        self.unlink_key_open(owner, key);
        Ok(())
    }

    fn unlink_key_open(&mut self, owner: u32, key: &EdgeKey) {
        let mut prev = None;
        let mut cursor = self
            .slots
            .get(owner as usize)
            .and_then(|slot| slot.edge_head);
        while let Some(index) = cursor {
            let next = self.edge_slots[index as usize].next;
            let matched = self.edge_slots[index as usize]
                .edge
                .as_ref()
                .is_some_and(|edge| edge.key == *key);
            if matched {
                self.unlink_at(owner, prev, index);
                return;
            }
            prev = Some(index);
            cursor = next;
        }
    }

    fn unlink_at(&mut self, owner: u32, prev: Option<u32>, index: u32) {
        let next = self.edge_slots[index as usize].next;
        let cleared_mode = self.slots[owner as usize].mode_edge == Some(index);
        self.repair_parked_cursor(owner, index, next);
        if let Some(cp) = self.close_publish.as_mut() {
            cp.repair_cursor(owner, prev, index, next);
        }
        match prev {
            Some(prev) => self.edge_slots[prev as usize].next = next,
            None => self.slots[owner as usize].edge_head = next,
        }
        if self.slots[owner as usize].edge_tail == Some(index) {
            self.slots[owner as usize].edge_tail = prev;
        }
        if cleared_mode {
            self.slots[owner as usize].mode_edge = None;
            self.slots[owner as usize].mode_epoch =
                self.slots[owner as usize].mode_epoch.wrapping_add(1);
        }
        self.free_edge_record(index);
        if cleared_mode {
            self.note_direct_mode_deleted(owner);
        }
    }

    fn free_edge_record(&mut self, index: u32) {
        let owner = match (self.mark.as_mut(), self.mark_cleanup.as_mut()) {
            (None, None) => mark::DeferredEdgeOwner::None,
            (Some(mark), None) => mark::DeferredEdgeOwner::Live(mark),
            (None, Some(cleanup)) => mark::DeferredEdgeOwner::Cleanup(cleanup),
            (Some(_), Some(_)) => unreachable!("deferred edge chain has two owners"),
        };
        mark::release_late_edge(owner, &mut self.edge_slots, index);
        let edge = self.edge_slots[index as usize]
            .edge
            .take()
            .expect("occupied edge record");
        let gap = edge.value.is_cursor_gap();
        let freed = std::mem::size_of::<Edge>() as u64 + edge_payload(&edge);
        self.payload_bytes -= edge_payload(&edge);
        self.occupied_edges -= 1;
        if self.scheduler_cycle_open {
            // The current scheduler cycle's atomic estimate is reduced by the
            // bytes this cycle actually frees, never rebuilt from the total.
            self.scheduler_released_bytes = self.scheduler_released_bytes.saturating_add(freed);
        }
        if !gap {
            self.live_edge_count -= 1;
        }
        self.edge_slots[index as usize].next = self.edge_free_head;
        self.edge_free_head = Some(index);
    }

    fn replace_edge_value(&mut self, owner: u32, index: u32, value: EdgeValue) {
        let (old_gap, key_target) = {
            let edge = self.edge_slots[index as usize]
                .edge
                .as_ref()
                .expect("occupied edge record");
            let old_gap = edge.value.is_cursor_gap();
            // The marker skips gaps entirely, so refilling one reinstates its
            // key as well as its value. A live overwrite keeps the same key.
            let key_target = if self.mark.is_some() && old_gap && !value.is_cursor_gap() {
                // Setters already checked the key identity. Don't revisit a
                // key independently marked through another edge or root.
                edge.key
                    .target()
                    .filter(|&(slot, _, _)| !Self::slot_marked(&self.slots[slot as usize].state))
            } else {
                None
            };
            (old_gap, key_target)
        };
        let value_target = self.mark.is_some().then(|| value.target()).flatten();
        let edge = self.edge_slots[index as usize]
            .edge
            .as_mut()
            .expect("occupied edge record");
        self.payload_bytes -= value_payload(&edge.value);
        edge.value = value;
        let new_gap = edge.value.is_cursor_gap();
        self.payload_bytes += value_payload(&edge.value);
        match (old_gap, new_gap) {
            (true, false) => self.live_edge_count += 1,
            (false, true) => self.live_edge_count -= 1,
            _ => {}
        }
        self.note_mode_pointer(owner, index);
        if self.mark.is_some() {
            self.barrier_table_write(owner, index, key_target, value_target);
        }
    }

    fn rewrite_gap(&mut self, index: u32) {
        let edge = self.edge_slots[index as usize]
            .edge
            .as_mut()
            .expect("occupied edge record");
        if edge.value.is_cursor_gap() {
            return;
        }
        self.payload_bytes -= value_payload(&edge.value);
        edge.value = EdgeValue::Scalar(Value::Null);
        self.live_edge_count -= 1;
        self.scan.weak_values_cleared += 1;
    }

    fn note_mode_pointer(&mut self, owner: u32, index: u32) {
        let is_table = self.slots[owner as usize].kind == HandleKind::Table;
        let is_mode = matches!(
            self.edge_slots[index as usize]
                .edge
                .as_ref()
                .map(|edge| &edge.key),
            Some(EdgeKey::Field(field)) if *field == Self::MODE_FIELD
        );
        if is_table && is_mode {
            self.slots[owner as usize].mode_edge = Some(index);
            self.slots[owner as usize].mode_epoch =
                self.slots[owner as usize].mode_epoch.wrapping_add(1);
            self.note_late_mode_write(owner);
        }
    }
}

fn edge_key_is_slot(key: &EdgeKey, slot: u32) -> bool {
    matches!(key, EdgeKey::Object { slot: key_slot, .. } if *key_slot == slot)
}

/// Test-only queue boundary counts: `(reads, slot_writes, header_writes,
/// transfers)`. The alias keeps the pulse boundary signature readable and is
/// not part of the production API.
#[cfg(test)]
pub(crate) type PendingQueueCounts = (u64, u64, u64, u64);

/// Test-only facade over the private selecting mark.
///
/// The pulse witness drives the real mark one charged unit at a time, so it
/// can read the real pending-`__gc` edge meter before and after every call.
/// It also snapshots the real live-userdata chain-read trace after every
/// pulse, so a caller can assert the exact per-pulse chain cursor delta
/// without treating a scan-slot counter or a selected-record count as the
/// walk. It does not publish weak edges, close a token, or run a callback.
#[cfg(test)]
pub(crate) struct SelectingPendingMark<'a> {
    session: MarkSession<'a>,
    live_trace: LiveTrace,
    live_seen: usize,
    /// Number of Roots offer-trace entries already returned by a queue-meter
    /// pulse. The trace vector lives on the heap and grows monotonically.
    offer_seen: usize,
}

#[cfg(test)]
impl<'a> SelectingPendingMark<'a> {
    pub(crate) fn start(heap: &'a mut LuaHeap) -> Self {
        let live_trace = heap.pending_live_trace.share();
        let live_seen = live_trace.borrow().len();
        let offer_seen = heap.pending_offer_trace().len();
        Self {
            session: MarkSession::start_selecting_pending(heap),
            live_trace,
            live_seen,
            offer_seen,
        }
    }

    /// Copies the cumulative meter without changing mark state.
    pub(crate) fn meter(&self) -> ScanMeter {
        self.session.meter()
    }

    /// Test-only: queue boundary counters after the last pulse. The alias is
    /// `(reads, slot_writes, header_writes, transfers)` and is read from the
    /// queue's real access boundary, not from a logical pulse count.
    #[cfg(test)]
    pub(crate) fn pending_queue_counts(&self) -> PendingQueueCounts {
        self.session.pending_queue_counts()
    }

    /// Test-only: drains the queue's actual slot-write trace for this session.
    #[cfg(test)]
    pub(crate) fn take_pending_queue_write_trace(&mut self) -> Vec<u32> {
        self.session.take_pending_queue_write_trace()
    }

    /// Runs one unit and returns `(finished, cumulative meter, queue counts,
    /// offer-record deltas)`. Each offer delta element is one real queue record
    /// read by this call through the Roots cursor.
    #[cfg(test)]
    pub(crate) fn pulse_with_queue_meter(
        &mut self,
        budget: u64,
    ) -> (bool, ScanMeter, PendingQueueCounts, Vec<(u32, u32)>) {
        let view = self.session.pulse(budget);
        let trace = self.session.pending_offer_trace();
        let start = self.offer_seen.min(trace.len());
        let offers = trace[start..].to_vec();
        self.offer_seen = trace.len();
        (
            view.finished,
            view.meter,
            self.session.pending_queue_counts(),
            offers,
        )
    }

    /// Runs one unit and returns `(finished, cumulative meter, chain reads)`.
    /// Each `chain reads` element is one real live-userdata chain node read by
    /// this call, in visit order; the delta never includes an earlier pulse.
    pub(crate) fn pulse_with_live_trace(
        &mut self,
        budget: u64,
    ) -> (bool, ScanMeter, Vec<(u32, u32)>) {
        let view = self.session.pulse(budget);
        let trace = self.live_trace.borrow();
        let start = self.live_seen.min(trace.len());
        let live_reads = trace[start..].to_vec();
        self.live_seen = trace.len();
        (view.finished, view.meter, live_reads)
    }

    /// Runs one unit and returns `(finished, cumulative meter)`.
    pub(crate) fn pulse(&mut self, budget: u64) -> (bool, ScanMeter) {
        let (finished, meter, _live_reads) = self.pulse_with_live_trace(budget);
        (finished, meter)
    }
}

/// Test-only typed published-head transaction surface.
///
/// This relative path resolves to the real module in the compiler harness
/// (`tests/compiler/heap_file_entry/tests/luajit_heap_runtime/`) and to the
/// empty stand-in in the heap harness (`tests/luajit_heap_runtime/`), so only
/// the compiler harness compiles and consumes these heap-owner entries. The
/// module is a child of this table module, so it can use the private head,
/// root, and settle primitives without widening any of them.
#[cfg(test)]
#[path = "../../../../tests/luajit_heap_runtime/typed_published_api.rs"]
mod typed_published_api;

/// Slot-level callable-carrier units. The business path (a real `.lua` guest
/// import) is exercised by the file-entry witness; these units use fabricated
/// `CallableValue` Arcs only to reach the private store and the generation
/// mechanics that a guest cannot name directly. That is the narrow test-only
/// scope for pure slot refusal; no production or dequeue path can call the
/// store with a bare count.
#[cfg(test)]
mod callable_carrier_units {
    use super::*;

    fn callable(prototype_id: u32) -> Arc<CallableValue> {
        Arc::new(CallableValue {
            prototype_id,
            kind: CallableKind::Closure,
            env: None,
        })
    }

    #[test]
    fn slot_units_cover_rebind_capture_foreign_wrong_kind_and_table_carrier() {
        let mut heap = new_test_heap(HeapLimits::production());
        let closure = heap.alloc_closure().expect("closure");
        let first = callable(1);
        let second = callable(2);
        assert!(
            !Arc::ptr_eq(&first, &second),
            "the two Arcs are distinct instances"
        );

        heap.store_guest_callable(closure, Arc::clone(&first), 0)
            .expect("store first");
        assert_eq!(
            heap.guest_callable_admissions(),
            &[closure],
            "a successful store is the only thing that records an admission"
        );
        assert_eq!(
            heap.store_guest_callable(closure, Arc::clone(&second), 0),
            Err(HeapError::CarrierAlreadyBound),
            "a same-generation rebind is refused"
        );
        {
            let stored = heap.closure_callable(closure).expect("stored first");
            assert!(
                Arc::ptr_eq(&stored, &first),
                "the refused rebind left the original Arc"
            );
            assert!(!Arc::ptr_eq(&stored, &second));
        }
        assert_eq!(Arc::strong_count(&first), 2, "local and slot");
        assert_eq!(
            Arc::strong_count(&second),
            1,
            "the refused Arc is not retained"
        );

        let fresh = heap.alloc_closure().expect("fresh closure");
        let captured = callable(3);
        let captured_before = Arc::strong_count(&captured);
        assert_eq!(
            heap.store_guest_callable(fresh, Arc::clone(&captured), 1),
            Err(HeapError::CallableHasEnvironment),
            "a capture count is refused before the slot changes"
        );
        assert_eq!(
            Arc::strong_count(&captured),
            captured_before,
            "the refused store retains no Arc"
        );
        assert!(
            matches!(
                heap.closure_callable(fresh),
                Err(HeapError::CarrierNotBound)
            ),
            "the refused generation stays unbound"
        );

        let unbound = heap.alloc_closure().expect("unbound closure");
        assert!(matches!(
            heap.closure_callable(unbound),
            Err(HeapError::CarrierNotBound)
        ));

        let table = heap.alloc().expect("table");
        let wrong_kind = heap.closure_handle_for_table(table);
        assert!(matches!(
            heap.closure_callable(wrong_kind),
            Err(HeapError::WrongKind)
        ));
        assert_eq!(
            heap.store_guest_callable(wrong_kind, Arc::clone(&second), 0),
            Err(HeapError::WrongKind)
        );

        let mut foreign_heap = new_test_heap(HeapLimits::production());
        let foreign = foreign_heap.alloc_closure().expect("foreign closure");
        assert!(matches!(
            heap.closure_callable(foreign),
            Err(HeapError::WrongDomain)
        ));
        assert_eq!(
            heap.store_guest_callable(foreign, Arc::clone(&second), 0),
            Err(HeapError::WrongDomain)
        );

        // The existing table carrier path stays one carrier per generation
        // and is not a callable carrier.
        let issued = heap.issue_carrier(table).expect("table carrier");
        assert!(
            matches!(issued, Value::Array(_)),
            "the table carrier stays the issued VM array"
        );
        assert!(
            matches!(heap.issue_carrier(table), Err(HeapError::StaleHandle)),
            "a second issue for the live generation is refused"
        );
        assert!(matches!(
            heap.closure_callable(wrong_kind),
            Err(HeapError::WrongKind)
        ));
    }

    #[test]
    fn release_drops_one_arc_and_a_reused_generation_starts_unbound() {
        let mut heap = new_test_heap(HeapLimits::production());
        let first_slot = heap.alloc_closure().expect("first closure");
        let first = callable(10);
        heap.store_guest_callable(first_slot, Arc::clone(&first), 0)
            .expect("store first");
        assert_eq!(Arc::strong_count(&first), 2, "local and slot");

        let report = heap.collect();
        assert_eq!(
            report.live_nodes, 0,
            "the unrooted closure must be collected"
        );
        assert!(!heap.closure_alive(first_slot));
        assert!(matches!(
            heap.closure_callable(first_slot),
            Err(HeapError::StaleHandle)
        ));
        assert_eq!(
            Arc::strong_count(&first),
            1,
            "release dropped exactly the slot's one Arc"
        );
        assert_eq!(
            heap.slot_generation(first_slot.slot()),
            Some(first_slot.generation() + 1),
            "release advanced the slot generation"
        );

        let reused = heap.alloc_closure().expect("reuse the released slot");
        assert_eq!(reused.slot(), first_slot.slot());
        assert_eq!(reused.generation(), first_slot.generation() + 1);
        assert!(
            matches!(
                heap.closure_callable(reused),
                Err(HeapError::CarrierNotBound)
            ),
            "a reused generation starts unbound"
        );

        let second = callable(11);
        heap.store_guest_callable(reused, Arc::clone(&second), 0)
            .expect("store on the reused generation");
        assert_eq!(
            heap.guest_callable_admissions(),
            &[first_slot, reused],
            "each admitted generation is recorded once, in order"
        );
        {
            let stored = heap.closure_callable(reused).expect("stored second");
            assert!(
                Arc::ptr_eq(&stored, &second),
                "the reused generation returns the new Arc"
            );
            assert!(
                !Arc::ptr_eq(&stored, &first),
                "the reused generation cannot return the old Arc"
            );
        }
        assert!(
            matches!(
                heap.closure_callable(first_slot),
                Err(HeapError::StaleHandle)
            ),
            "the old generation stays stale after reuse"
        );
    }
}

/// Storage-level units for the raw `__call` field handoff. The business path
/// is one real `.lua` guest import; these units use fabricated `CallableValue`
/// Arcs only to reach the state machine a guest cannot name: saved mark,
/// published Release tail, full node/edge caps, and the unsupported raw values.
#[cfg(test)]
mod raw_call_field_units {
    use super::*;

    fn callable(prototype_id: u32) -> Arc<CallableValue> {
        Arc::new(CallableValue {
            prototype_id,
            kind: CallableKind::Closure,
            env: None,
        })
    }

    fn picture(
        heap: &LuaHeap,
        owner: TableRef,
        metatable: TableRef,
    ) -> (HeapStats, Option<u32>, Option<u32>) {
        (
            heap.stats(),
            heap.slot_generation(owner.slot()),
            heap.slot_generation(metatable.slot()),
        )
    }

    fn owner_with_metatable(
        heap: &mut LuaHeap,
        edge: Option<Value>,
    ) -> (TableRef, TableRef, Value) {
        let owner = heap.alloc().expect("owner");
        let metatable = heap.alloc().expect("metatable");
        heap.set_metatable(owner, Some(metatable))
            .expect("attach metatable");
        if let Some(value) = edge {
            heap.set_named_scalar(metatable, RAW_CALL_FIELD, value)
                .expect("sentinel");
        }
        let owner_value = heap.issue_carrier(owner).expect("owner carrier");
        (owner, metatable, owner_value)
    }

    #[test]
    fn full_edge_cap_replaces_the_sentinel_then_the_installed_closure() {
        let mut heap = new_test_heap(HeapLimits {
            nodes: 8,
            roots: 2,
            edges: 1,
            max_generation: 8,
        });
        let (owner, metatable, owner_value) =
            owner_with_metatable(&mut heap, Some(Value::Bool(false)));
        let before = picture(&heap, owner, metatable);
        assert_eq!(
            heap.stats().edge_slots,
            1,
            "the false sentinel occupies the one allowed edge record"
        );

        let first = callable(1);
        let first_closure = heap
            .handoff_guest_callable_to_raw_call(&owner_value, Arc::clone(&first), 0)
            .expect("first replacement");
        assert_eq!(
            heap.named_closure_edge(metatable, RAW_CALL_FIELD)
                .expect("raw edge is a closure"),
            first_closure,
            "the raw edge must name the fresh first generation"
        );
        assert!(
            Arc::ptr_eq(
                &heap.closure_callable(first_closure).expect("first carrier"),
                &first
            ),
            "the first generation must own the exact guest Arc"
        );
        let after_first = picture(&heap, owner, metatable);
        assert_eq!(after_first.0.live_nodes, before.0.live_nodes + 1);
        assert_eq!(
            after_first.0.edge_slots, before.0.edge_slots,
            "replacing an existing record must not allocate a second edge"
        );
        assert_eq!(after_first.0.live_edges, before.0.live_edges);
        assert_eq!(after_first.1, before.1, "the owner generation is unchanged");
        assert_eq!(
            after_first.2, before.2,
            "the metatable generation is unchanged"
        );
        assert_eq!(Arc::strong_count(&first), 2, "local plus the new slot");

        let second = callable(2);
        let second_closure = heap
            .handoff_guest_callable_to_raw_call(&owner_value, Arc::clone(&second), 0)
            .expect("second replacement over the existing closure");
        assert_ne!(first_closure.slot(), second_closure.slot());
        assert_eq!(
            heap.named_closure_edge(metatable, RAW_CALL_FIELD)
                .expect("raw edge is a closure"),
            second_closure,
            "the raw edge must name the fresh second generation"
        );
        assert!(
            Arc::ptr_eq(
                &heap
                    .closure_callable(second_closure)
                    .expect("second carrier"),
                &second
            ),
            "the second generation must own the exact guest Arc"
        );
        assert!(
            heap.closure_alive(first_closure),
            "the replaced generation stays live until a real collection"
        );
        assert!(
            Arc::ptr_eq(
                &heap
                    .closure_callable(first_closure)
                    .expect("first carrier survives replacement"),
                &first
            ),
            "the old generation still owns its own Arc"
        );
        let after_second = picture(&heap, owner, metatable);
        assert_eq!(after_second.0.live_nodes, after_first.0.live_nodes + 1);
        assert_eq!(after_second.0.edge_slots, after_first.0.edge_slots);
        assert_eq!(after_second.1, before.1);
        assert_eq!(after_second.2, before.2);
        assert_eq!(Arc::strong_count(&second), 2, "local plus the new slot");
    }

    #[test]
    fn missing_and_unsupported_raw_states_refuse_without_a_change() {
        let mut heap = new_test_heap(HeapLimits {
            nodes: 10,
            roots: 2,
            edges: 4,
            max_generation: 8,
        });
        let (owner, metatable, owner_value) = owner_with_metatable(&mut heap, None);
        let callable = callable(7);

        let missing_before = picture(&heap, owner, metatable);
        assert_eq!(
            heap.handoff_guest_callable_to_raw_call(&owner_value, Arc::clone(&callable), 0),
            Err(HeapError::StaleHandle)
        );
        assert_eq!(picture(&heap, owner, metatable), missing_before);
        assert_eq!(heap.named_raw_scalar(metatable, RAW_CALL_FIELD), Ok(None));
        assert_eq!(Arc::strong_count(&callable), 1);

        heap.set_named_scalar(metatable, RAW_CALL_FIELD, Value::Bool(true))
            .expect("true sentinel");
        let true_before = picture(&heap, owner, metatable);
        assert_eq!(
            heap.handoff_guest_callable_to_raw_call(&owner_value, Arc::clone(&callable), 0),
            Err(HeapError::WrongKind)
        );
        assert_eq!(picture(&heap, owner, metatable), true_before);
        assert_eq!(
            heap.named_raw_scalar(metatable, RAW_CALL_FIELD),
            Ok(Some(Value::Bool(true)))
        );
        assert_eq!(Arc::strong_count(&callable), 1);

        heap.set_named_gap_test_control(metatable, RAW_CALL_FIELD)
            .expect("stored nil gap");
        let gap_before = picture(&heap, owner, metatable);
        assert_eq!(
            heap.handoff_guest_callable_to_raw_call(&owner_value, Arc::clone(&callable), 0),
            Err(HeapError::WrongKind)
        );
        assert_eq!(picture(&heap, owner, metatable), gap_before);
        assert_eq!(
            heap.named_raw_scalar(metatable, RAW_CALL_FIELD),
            Ok(Some(Value::Null))
        );
        assert_eq!(Arc::strong_count(&callable), 1);

        let other = heap.alloc().expect("table target");
        heap.set_named_edge(metatable, RAW_CALL_FIELD, other)
            .expect("table-valued raw call");
        let table_before = picture(&heap, owner, metatable);
        assert_eq!(
            heap.handoff_guest_callable_to_raw_call(&owner_value, Arc::clone(&callable), 0),
            Err(HeapError::WrongKind)
        );
        assert_eq!(picture(&heap, owner, metatable), table_before);
        assert_eq!(heap.named_edge(metatable, RAW_CALL_FIELD), Ok(Some(other)));
        assert_eq!(Arc::strong_count(&callable), 1);

        let userdata = heap.alloc_userdata().expect("userdata target");
        heap.set_named_userdata(metatable, RAW_CALL_FIELD, userdata)
            .expect("userdata-valued raw call");
        let userdata_before = picture(&heap, owner, metatable);
        assert_eq!(
            heap.handoff_guest_callable_to_raw_call(&owner_value, Arc::clone(&callable), 0),
            Err(HeapError::WrongKind)
        );
        assert_eq!(picture(&heap, owner, metatable), userdata_before);
        assert_eq!(Arc::strong_count(&callable), 1);

        let bare_closure = heap.alloc_closure().expect("closure without a carrier");
        heap.set_named_closure(metatable, RAW_CALL_FIELD, bare_closure)
            .expect("closure-valued raw call");
        let bare_before = picture(&heap, owner, metatable);
        assert_eq!(
            heap.handoff_guest_callable_to_raw_call(&owner_value, Arc::clone(&callable), 0),
            Err(HeapError::WrongKind)
        );
        assert_eq!(picture(&heap, owner, metatable), bare_before);
        assert_eq!(Arc::strong_count(&callable), 1);

        let captured_before = picture(&heap, owner, metatable);
        assert_eq!(
            heap.handoff_guest_callable_to_raw_call(&owner_value, Arc::clone(&callable), 1),
            Err(HeapError::CallableHasEnvironment)
        );
        assert_eq!(picture(&heap, owner, metatable), captured_before);
        assert_eq!(Arc::strong_count(&callable), 1);

        let lookalike = Value::array(vec![
            Value::Int(i64::from(owner.slot())),
            Value::Int(i64::from(owner.generation())),
        ]);
        let unissued_before = picture(&heap, owner, metatable);
        assert_eq!(
            heap.handoff_guest_callable_to_raw_call(&lookalike, Arc::clone(&callable), 0),
            Err(HeapError::WrongKind)
        );
        assert_eq!(picture(&heap, owner, metatable), unissued_before);
        assert_eq!(Arc::strong_count(&callable), 1);
    }

    #[test]
    fn saved_mark_and_published_release_tail_refuse_before_any_write() {
        let mut heap = new_test_heap(HeapLimits {
            nodes: 10,
            roots: 2,
            edges: 2,
            max_generation: 8,
        });
        let (owner, metatable, owner_value) =
            owner_with_metatable(&mut heap, Some(Value::Bool(false)));
        let callable = callable(9);

        ParkedMark::open_saved(&mut heap).expect("saved mark");
        assert!(heap.has_saved_mark());
        let mark_before = picture(&heap, owner, metatable);
        assert_eq!(
            heap.handoff_guest_callable_to_raw_call(&owner_value, Arc::clone(&callable), 0),
            Err(HeapError::MarkDenied)
        );
        assert_eq!(picture(&heap, owner, metatable), mark_before);
        assert_eq!(
            heap.named_raw_scalar(metatable, RAW_CALL_FIELD),
            Ok(Some(Value::Bool(false)))
        );
        assert_eq!(Arc::strong_count(&callable), 1);
        drop(ParkedMark::resume(&mut heap).expect("saved mark is still open"));
        assert!(!heap.has_saved_mark());

        let dead = heap.alloc().expect("dead table");
        let frame = heap.enter_roots(1).expect("root frame");
        heap.write_root(frame, 0, owner).expect("root owner");
        let modes = heap.mark_reachable();
        match heap.halt_at_publish(modes) {
            PublishHalt::Published { .. } => {}
            _ => panic!("expected a published Release tail"),
        }
        assert!(heap.has_sweep_tail());
        assert_eq!(
            heap.saved_tail_state().expect("saved tail state").phase,
            SavedTailPhase::Release
        );
        let tail_before = picture(&heap, owner, metatable);
        assert_eq!(
            heap.handoff_guest_callable_to_raw_call(&owner_value, Arc::clone(&callable), 0),
            Err(HeapError::SweepPending)
        );
        assert_eq!(picture(&heap, owner, metatable), tail_before);
        assert_eq!(
            heap.named_raw_scalar(metatable, RAW_CALL_FIELD),
            Ok(Some(Value::Bool(false)))
        );
        assert_eq!(Arc::strong_count(&callable), 1);
        assert!(matches!(
            heap.resume_sweep_tail(u64::MAX),
            TailResume::Completed(_)
        ));
        assert!(!heap.alive(dead));
        heap.clear_root(frame, 0).expect("clear the owner root");
        heap.leave_roots(frame).expect("leave the owner root frame");
    }

    #[test]
    fn closed_capture_quota_counts_another_owners_published_cursor_gap() {
        let mut heap = new_test_heap(HeapLimits {
            nodes: 8,
            roots: 2,
            edges: 8,
            max_generation: 8,
        });
        let captured = heap.alloc().unwrap();
        let weak = heap.alloc().unwrap();
        let meta = heap.alloc().unwrap();
        let dead = heap.alloc().unwrap();
        heap.set_metatable(weak, Some(meta)).unwrap();
        heap.set_mode_scalar(meta, Value::string("v")).unwrap();
        heap.set_number_edge(weak, 1.0, dead).unwrap();
        let frame = heap.enter_roots(2).unwrap();
        heap.write_root(frame, 0, weak).unwrap();
        heap.write_root(frame, 1, captured).unwrap();
        heap.collect();
        heap.leave_roots(frame).unwrap();
        assert!(!heap.alive(dead));
        let (cursor, generation) = heap.number_cursor_gap(weak, 1.0).unwrap();
        assert_eq!(generation, weak.generation());
        assert!(
            heap.edge_slots[cursor as usize]
                .edge
                .as_ref()
                .unwrap()
                .value
                .is_cursor_gap()
        );
        let before = (heap.stats(), heap.scan_meter(), heap.scheduler_state());
        assert_eq!(before.0.edge_slots - before.0.live_edges, 1);
        heap.limits.edges = before.0.edge_slots + 1;
        assert_eq!(
            heap.alloc_closed_table_capture(captured),
            Err(HeapError::EdgeCapacity)
        );
        assert_eq!(
            (heap.stats(), heap.scan_meter(), heap.scheduler_state()),
            before
        );
        assert_eq!(heap.slots[weak.slot() as usize].edge_head, Some(cursor));
        assert!(
            heap.edge_slots[cursor as usize]
                .edge
                .as_ref()
                .unwrap()
                .value
                .is_cursor_gap()
        );
        heap.limits.edges += 1;
        let (closure, cell) = heap.alloc_closed_table_capture(captured).unwrap();
        assert_eq!(heap.upvalue_of(closure), Ok(cell));
        assert_eq!(heap.read_upvalue(closure), Ok(captured));
        assert!(
            heap.edge_slots[cursor as usize]
                .edge
                .as_ref()
                .unwrap()
                .value
                .is_cursor_gap()
        );
    }

    #[test]
    fn closed_capture_refuses_cancelled_mark_cleanup_and_finalizer_tail() {
        let mut heap = new_test_heap(HeapLimits {
            nodes: 8,
            roots: 2,
            edges: 8,
            max_generation: 8,
        });
        let captured = heap.alloc().unwrap();
        let frame = heap.enter_roots(1).unwrap();
        heap.write_root(frame, 0, captured).unwrap();
        heap.cancel_root_mark_for_test(frame, captured).unwrap();
        assert!(heap.table_marked(captured));
        assert!(!heap.has_saved_mark() && heap.has_mark_cleanup());
        let before = (heap.stats(), heap.scan_meter(), heap.scheduler_state());
        assert_eq!(
            heap.alloc_closed_table_capture(captured),
            Err(HeapError::MarkDenied)
        );
        assert_eq!(
            (heap.stats(), heap.scan_meter(), heap.scheduler_state()),
            before
        );
        assert!(heap.has_mark_cleanup());
        heap.clean_cancelled_mark(u64::MAX);
        let frame = heap.enter_roots(1).unwrap();
        heap.write_root(frame, 0, captured).unwrap();
        heap.alloc().unwrap();
        let modes = heap.mark_reachable();
        assert!(matches!(
            heap.halt_at_publish_finalizer(modes),
            PublishHalt::Published { .. }
        ));
        let before = (
            heap.stats(),
            heap.scan_meter(),
            heap.scheduler_state(),
            heap.saved_tail_state(),
        );
        assert_eq!(
            heap.alloc_closed_table_capture(captured),
            Err(HeapError::SweepPending)
        );
        assert_eq!(
            (
                heap.stats(),
                heap.scan_meter(),
                heap.scheduler_state(),
                heap.saved_tail_state()
            ),
            before
        );
    }

    #[test]
    fn full_node_capacity_refuses_without_changing_the_field() {
        let mut heap = new_test_heap(HeapLimits {
            nodes: 2,
            roots: 2,
            edges: 1,
            max_generation: 8,
        });
        let (owner, metatable, owner_value) =
            owner_with_metatable(&mut heap, Some(Value::Bool(false)));
        assert_eq!(heap.stats().node_slots, 2);
        let callable = callable(11);
        let before = picture(&heap, owner, metatable);
        assert_eq!(
            heap.handoff_guest_callable_to_raw_call(&owner_value, Arc::clone(&callable), 0),
            Err(HeapError::NodeCapacity)
        );
        assert_eq!(picture(&heap, owner, metatable), before);
        assert_eq!(
            heap.named_raw_scalar(metatable, RAW_CALL_FIELD),
            Ok(Some(Value::Bool(false)))
        );
        assert_eq!(Arc::strong_count(&callable), 1);
    }
}

#[cfg(test)]
#[path = "../../../../tests/luajit_heap_runtime/budgeted_mark.rs"]
mod budgeted_mark;
#[cfg(test)]
#[path = "../../../../tests/luajit_heap_runtime/budgeted_sweep.rs"]
mod budgeted_sweep;
#[cfg(test)]
#[path = "../../../../tests/luajit_heap_runtime/budgeted_token_scan.rs"]
mod budgeted_token_scan;

#[cfg(test)]
#[path = "../../../../tests/luajit_heap_runtime/first_roots_handoff.rs"]
mod first_roots_handoff;

#[cfg(test)]
#[path = "../../../../tests/luajit_heap_runtime/parked_lifecycle.rs"]
mod parked_lifecycle;
#[cfg(test)]
#[path = "../../../../tests/luajit_heap_runtime/parked_mark.rs"]
mod parked_mark;
#[cfg(test)]
#[path = "../../../../tests/luajit_heap_runtime/private_cycle.rs"]
mod private_cycle;
#[cfg(test)]
#[path = "../../../../tests/luajit_heap_runtime/published_delete.rs"]
mod published_delete;
#[cfg(test)]
#[path = "../../../../tests/luajit_heap_runtime/published_late_allocation.rs"]
mod published_late_allocation;
#[cfg(test)]
#[path = "../../../../tests/luajit_heap_runtime/published_refill.rs"]
mod published_refill;
#[cfg(test)]
#[path = "../../../../tests/luajit_heap_runtime/published_root_frame_retirement.rs"]
mod published_root_frame_retirement;
#[cfg(test)]
#[path = "../../../../tests/luajit_heap_runtime/published_sweep.rs"]
mod published_sweep;
#[cfg(test)]
#[path = "../../../../tests/luajit_heap_runtime/resume_cycle.rs"]
mod resume_cycle;
#[cfg(test)]
#[path = "../../../../tests/luajit_heap_runtime/root_frame_identity.rs"]
mod root_frame_identity;
#[cfg(test)]
#[path = "../../../../tests/luajit_heap_runtime/safepoint_roots.rs"]
mod safepoint_roots;
#[cfg(test)]
#[path = "../../../../tests/luajit_heap_runtime/step_cycle.rs"]
mod step_cycle;
#[cfg(test)]
#[path = "../../../../tests/luajit_heap_runtime/userdata_identity.rs"]
mod userdata_identity;

impl LuaHeap {
    pub(crate) fn install_module_cache(
        &mut self,
        program: Arc<vm::Program>,
        scope: u64,
        sites: [[usize; 3]; 2],
    ) -> Result<(), HeapError> {
        if self.module_cache.is_some() || !self.frames.is_empty() {
            return Err(HeapError::AlreadyInstalled);
        }
        let frame = self.enter_roots(1)?;
        self.module_cache = Some(ModuleCache {
            program,
            scope,
            domain: self.domain,
            frame,
            sites,
            phase: CachePhase::Empty,
            hot_ticket: false,
            finished: false,
        });
        Ok(())
    }

    pub(crate) fn module_cache_dispatch(
        &mut self,
        program: *const vm::Program,
        scope: u64,
        depth: usize,
        ip: usize,
        operation: usize,
        value: Option<&Value>,
    ) -> Result<Value, HeapError> {
        let unauthorized = || HeapError::Scope("unauthorized fixed-module cache operation".into());
        let cache = self.module_cache.as_ref().ok_or_else(unauthorized)?;
        if Arc::as_ptr(&cache.program) != program
            || cache.scope != scope
            || cache.domain != self.domain
            || depth != 0
            || cache.finished
        {
            return Err(unauthorized());
        }
        let phase = cache.phase;
        let frame = cache.frame;
        let which = usize::from(matches!(phase, CachePhase::Ready(_)));
        if cache.sites[which][operation] != ip {
            return Err(unauthorized());
        }
        let root = self.rooted_table(frame, 0)?;
        match (operation, phase, value) {
            (0, CachePhase::Empty, None) if root.is_none() => {
                self.module_cache.as_mut().unwrap().phase = CachePhase::Loading;
                Ok(Value::Bool(true))
            }
            (0, CachePhase::Ready(table), None) if root == Some(table) && !cache.hot_ticket => {
                self.require_live(table)?;
                self.module_cache.as_mut().unwrap().hot_ticket = true;
                Ok(Value::Bool(false))
            }
            (1, CachePhase::Loading, Some(value)) if root.is_none() => {
                if self.has_saved_mark() || self.has_mark_cleanup() {
                    return Err(HeapError::MarkActive);
                }
                if self.sweep_tail.is_some() {
                    return Err(HeapError::SweepPending);
                }
                let GuestClass::Table(table) = self.guest_class(value) else {
                    return Err(HeapError::StaleHandle);
                };
                let issued = self.issued_value(table)?;
                // guest_class and issued_value check current domain, generation and original Arc.
                self.write_root(frame, 0, table)?;
                self.module_cache.as_mut().unwrap().phase = CachePhase::Ready(table);
                Ok(issued)
            }
            (2, CachePhase::Ready(table), None) if root == Some(table) && cache.hot_ticket => {
                let issued = self.issued_value(table)?;
                let cache = self.module_cache.as_mut().unwrap();
                cache.hot_ticket = false;
                cache.finished = true;
                Ok(issued)
            }
            _ => Err(unauthorized()),
        }
    }

    pub(crate) fn abandon_module_cache(&mut self) {
        if let Some(cache) = &mut self.module_cache {
            if cache.phase == CachePhase::Loading {
                cache.phase = CachePhase::Empty;
            }
            cache.hot_ticket = false;
        }
    }

    pub(crate) fn module_cache_finished(&self) -> bool {
        self.module_cache
            .as_ref()
            .is_some_and(|cache| match cache.phase {
                CachePhase::Ready(table) => {
                    cache.finished && self.rooted_table(cache.frame, 0) == Ok(Some(table))
                }
                _ => false,
            })
    }
}

/// Guest key for one production table read or write.
///
/// Nil is not a key. NaN is rejected by [`GuestKey::edge`]. Valid UTF-8 bytes
/// use the same key as a named field, including the reserved `__mode` id.
#[derive(Clone, Debug, PartialEq)]
pub enum GuestKey {
    Bool(bool),
    Number(f64),
    Bytes(Vec<u8>),
    Object(TableRef),
    Closure(ClosureRef),
    Userdata(UserdataRef),
}

/// One stored field. Absence is nil, not a stored null shell.
#[derive(Clone, Debug, PartialEq)]
pub enum StoredField {
    Absent,
    Scalar(Value),
    Table(TableRef),
    Closure(ClosureRef),
    Userdata(UserdataRef),
}

impl GuestKey {
    fn edge(&self) -> Result<EdgeKey, HeapError> {
        match self {
            Self::Bool(value) => Ok(EdgeKey::Bool(*value)),
            Self::Number(value) => {
                if value.is_nan() {
                    return Err(HeapError::NanIndex);
                }
                Ok(EdgeKey::number(*value))
            }
            Self::Bytes(bytes) => match std::str::from_utf8(bytes) {
                Ok(text) => Ok(EdgeKey::named(text)),
                Err(_) => Ok(EdgeKey::Bytes(bytes.clone())),
            },
            Self::Object(table) => Ok(EdgeKey::object(*table)),
            Self::Closure(closure) => Ok(EdgeKey::closure_key(*closure)),
            Self::Userdata(userdata) => Ok(EdgeKey::userdata_key(*userdata)),
        }
    }
}

impl StoredField {
    pub fn is_absent(&self) -> bool {
        matches!(self, Self::Absent)
    }
}

impl LuaHeap {
    fn slot_not_condemned_for_production(&self, slot: u32) -> bool {
        if self.close_publish.is_some() {
            return self
                .slots
                .get(slot as usize)
                .is_some_and(|s| matches!(s.state, SlotState::Live { marked: true }));
        }
        if let Some(tail) = self.sweep_tail.as_ref() {
            if tail.origin() != TailOrigin::Ordinary {
                return false;
            }
            return tail.unreleased_dead().binary_search(&slot).is_err();
        }
        true
    }

    fn ensure_production_sweep_open(&self) -> Result<(), HeapError> {
        if self.sweep_tail_origin() == Some(TailOrigin::Finalizer) {
            Err(HeapError::SweepPending)
        } else {
            Ok(())
        }
    }

    fn write_slot_edge_production(
        &mut self,
        from_slot: u32,
        key: EdgeKey,
        value: EdgeValue,
    ) -> Result<(), HeapError> {
        if self.close_publish.is_some() || self.sweep_tail_origin() == Some(TailOrigin::Ordinary) {
            if !self.slot_not_condemned_for_production(from_slot) {
                return Err(HeapError::SweepPending);
            }
            if let EdgeKey::Object { slot, .. } = &key {
                if !self.slot_not_condemned_for_production(*slot) {
                    return Err(HeapError::SweepPending);
                }
            }
            match &value {
                EdgeValue::Table { slot, .. }
                | EdgeValue::Closure { slot, .. }
                | EdgeValue::Upvalue { slot, .. }
                | EdgeValue::Userdata { slot, .. } => {
                    if !self.slot_not_condemned_for_production(*slot) {
                        return Err(HeapError::SweepPending);
                    }
                }
                EdgeValue::Scalar(_) => {}
            }
            return self.write_from_open(from_slot, key, value);
        }
        self.write_from(from_slot, key, value)?;
        Ok(())
    }

    fn clear_slot_edge_production(
        &mut self,
        from_slot: u32,
        key: &EdgeKey,
    ) -> Result<(), HeapError> {
        if self.close_publish.is_some() || self.sweep_tail_origin() == Some(TailOrigin::Ordinary) {
            if !self.slot_not_condemned_for_production(from_slot) {
                return Err(HeapError::SweepPending);
            }
            let mut prev = None;
            let mut cursor = self.slots[from_slot as usize].edge_head;
            while let Some(index) = cursor {
                let next = self.edge_slots[index as usize].next;
                if self.edge_slots[index as usize]
                    .edge
                    .as_ref()
                    .is_some_and(|e| &e.key == key)
                {
                    self.unlink_at(from_slot, prev, index);
                    return Ok(());
                }
                prev = Some(index);
                cursor = next;
            }
            return Ok(());
        }
        self.unlink_key(from_slot, key)
    }

    fn write_edge_production(
        &mut self,
        from: TableRef,
        key: EdgeKey,
        value: EdgeValue,
    ) -> Result<(), HeapError> {
        self.write_slot_edge_production(from.slot(), key, value)
    }

    fn clear_edge_production(&mut self, from: TableRef, key: &EdgeKey) -> Result<(), HeapError> {
        self.clear_slot_edge_production(from.slot(), key)
    }

    pub(crate) fn write_upvalue_production(
        &mut self,
        cell: UpvalueRef,
        table: TableRef,
    ) -> Result<(), HeapError> {
        self.require_upvalue(cell)?;
        self.require_live(table)?;
        self.write_slot_edge_production(
            cell.slot(),
            EdgeKey::Field(CURRENT_EDGE),
            EdgeValue::Table {
                slot: table.slot(),
                generation: table.generation(),
            },
        )?;
        self.barrier_strong_closed_cell(
            cell.slot(),
            cell.generation(),
            table.slot(),
            table.generation(),
            mark::ClosedCellTarget::Table,
        );
        Ok(())
    }

    pub(crate) fn write_closure_upvalue_production(
        &mut self,
        cell: UpvalueRef,
        closure: ClosureRef,
    ) -> Result<(), HeapError> {
        self.require_upvalue(cell)?;
        self.require_closure(closure)?;
        self.write_slot_edge_production(
            cell.slot(),
            EdgeKey::Field(CURRENT_EDGE),
            EdgeValue::Closure {
                slot: closure.slot(),
                generation: closure.generation(),
            },
        )?;
        self.barrier_strong_closed_cell(
            cell.slot(),
            cell.generation(),
            closure.slot(),
            closure.generation(),
            mark::ClosedCellTarget::Closure,
        );
        Ok(())
    }

    pub(crate) fn write_userdata_upvalue_production(
        &mut self,
        cell: UpvalueRef,
        userdata: UserdataRef,
    ) -> Result<(), HeapError> {
        self.require_upvalue(cell)?;
        self.require_userdata(userdata)?;
        self.write_slot_edge_production(
            cell.slot(),
            EdgeKey::Field(CURRENT_EDGE),
            EdgeValue::Userdata {
                slot: userdata.slot(),
                generation: userdata.generation(),
            },
        )?;
        self.barrier_strong_closed_cell(
            cell.slot(),
            cell.generation(),
            userdata.slot(),
            userdata.generation(),
            mark::ClosedCellTarget::Userdata,
        );
        Ok(())
    }

    pub(crate) fn write_scalar_upvalue_production(
        &mut self,
        cell: UpvalueRef,
        value: Value,
    ) -> Result<(), HeapError> {
        if !matches!(
            value,
            Value::Bool(_) | Value::Float(_) | Value::String(_) | Value::Bytes(_)
        ) {
            return Err(HeapError::WrongKind);
        }
        self.require_upvalue(cell)?;
        self.write_slot_edge_production(
            cell.slot(),
            EdgeKey::Field(CURRENT_EDGE),
            EdgeValue::Scalar(value),
        )
    }

    pub(crate) fn clear_upvalue_production(&mut self, cell: UpvalueRef) -> Result<(), HeapError> {
        self.require_upvalue(cell)?;
        let key = EdgeKey::Field(CURRENT_EDGE);
        self.clear_slot_edge_production(cell.slot(), &key)
    }

    /// Writes a scalar, or clears the field when `value` is null.
    pub fn write_guest_scalar(
        &mut self,
        from: TableRef,
        key: &GuestKey,
        value: Value,
    ) -> Result<(), HeapError> {
        self.require_live(from)?;
        let edge = key.edge()?;
        if matches!(value, Value::Null) {
            return self.clear_edge_production(from, &edge);
        }
        self.write_edge_production(from, edge, EdgeValue::Scalar(value))
    }

    /// Stores a table edge. The key and the value are the same heap object
    /// only when the caller passes the same [`TableRef`].
    pub fn write_guest_table(
        &mut self,
        from: TableRef,
        key: &GuestKey,
        to: TableRef,
    ) -> Result<(), HeapError> {
        self.require_live(from)?;
        self.require_live(to)?;
        self.write_edge_production(
            from,
            key.edge()?,
            EdgeValue::Table {
                slot: to.slot(),
                generation: to.generation(),
            },
        )
    }

    /// Stores the original closure generation under a guest key.
    ///
    /// The edge is the same graph record as a table field. It does not allocate
    /// another closure or copy the callable Arc.
    pub fn write_guest_closure(
        &mut self,
        from: TableRef,
        key: &GuestKey,
        to: ClosureRef,
    ) -> Result<(), HeapError> {
        self.require_live(from)?;
        self.require_closure(to)?;
        self.write_edge_production(
            from,
            key.edge()?,
            EdgeValue::Closure {
                slot: to.slot(),
                generation: to.generation(),
            },
        )
    }

    pub fn write_guest_userdata(
        &mut self,
        from: TableRef,
        key: &GuestKey,
        to: UserdataRef,
    ) -> Result<(), HeapError> {
        self.require_live(from)?;
        self.require_userdata(to)?;
        self.write_edge_production(
            from,
            key.edge()?,
            EdgeValue::Userdata {
                slot: to.slot(),
                generation: to.generation(),
            },
        )
    }

    pub fn clear_guest(&mut self, from: TableRef, key: &GuestKey) -> Result<(), HeapError> {
        self.require_live(from)?;
        self.clear_edge_production(from, &key.edge()?)
    }

    pub fn read_guest(&self, from: TableRef, key: &GuestKey) -> Result<StoredField, HeapError> {
        self.require_live(from)?;
        let edge = key.edge()?;
        let stored = self.stored_from(from.slot(), &edge);
        if let (Some(cp), Some(val)) = (self.close_publish.as_ref(), stored) {
            if cp.hides_dead_weak_entry(self, from, &edge, val) {
                return Ok(StoredField::Absent);
            }
        }
        Ok(match stored {
            None | Some(EdgeValue::Scalar(Value::Null)) => StoredField::Absent,
            Some(EdgeValue::Scalar(value)) => StoredField::Scalar(value.clone()),
            Some(EdgeValue::Table { slot, generation }) => {
                StoredField::Table(TableRef::table(self.domain, *slot, *generation))
            }
            Some(EdgeValue::Closure { slot, generation }) => {
                StoredField::Closure(ClosureRef::closure(self.domain, *slot, *generation))
            }
            Some(EdgeValue::Userdata { slot, generation }) => {
                StoredField::Userdata(UserdataRef::userdata(self.domain, *slot, *generation))
            }
            Some(_) => return Err(HeapError::WrongKind),
        })
    }

    /// Original `lua.table` token bound at publication. Not a new object id.
    pub fn bound_token(&self, table: TableRef) -> Result<u64, HeapError> {
        self.require_live(table)?;
        self.slots[table.slot() as usize]
            .token
            .ok_or_else(|| HeapError::Scope("table has no issued token".to_string()))
    }

    /// Original `lua.userdata` token bound at publication.
    pub fn bound_userdata_token(&self, userdata: UserdataRef) -> Result<u64, HeapError> {
        self.require_userdata(userdata)?;
        self.slots[userdata.slot() as usize]
            .token
            .ok_or_else(|| HeapError::Scope("userdata has no issued token".to_string()))
    }

    pub(crate) fn bind_userdata_token_production(
        &mut self,
        userdata: UserdataRef,
        raw: u64,
    ) -> Result<(), HeapError> {
        self.require_userdata(userdata)?;
        if self.slots[userdata.slot() as usize].token.is_some() {
            return Err(HeapError::CarrierAlreadyBound);
        }
        self.store_slot_token(userdata.slot(), raw);
        Ok(())
    }

    pub(crate) fn has_close_publish(&self) -> bool {
        self.close_publish.is_some()
    }

    pub(crate) fn scheduler_charged_work(&self) -> u64 {
        self.scheduler_charged_work
    }

    pub(super) fn note_scheduler_charged_work(&mut self, units: u64) {
        self.scheduler_charged_work = self.scheduler_charged_work.saturating_add(units);
    }

    #[cfg(test)]
    pub(crate) fn has_saved_mark_for_test(&self) -> bool {
        self.mark.is_some()
    }

    #[cfg(test)]
    pub(crate) fn slot_marked_for_test(&self, slot: u32) -> bool {
        self.slots
            .get(slot as usize)
            .is_some_and(|s| matches!(s.state, SlotState::Live { marked: true }))
    }

    #[cfg(test)]
    pub(crate) fn close_publish_phase_name(&self) -> &'static str {
        match self.close_publish.as_ref().map(|cp| cp.phase()) {
            None => "None",
            Some(sweep::ClosePublishPhase::EnumerateTokens) => "EnumerateTokens",
            Some(sweep::ClosePublishPhase::RetireTokens) => "RetireTokens",
            Some(sweep::ClosePublishPhase::Select) => "Select",
            Some(sweep::ClosePublishPhase::Snapshot) => "Snapshot",
            Some(sweep::ClosePublishPhase::Owners) => "Owners",
        }
    }

    pub(super) fn open_close_publish(&mut self) {
        debug_assert!(self.close_publish.is_none());
        debug_assert!(self.sweep_tail.is_none());
        let modes = self.take_drained_ordinary_mark();
        self.scheduler_freeze_cycle();
        self.close_publish = Some(sweep::ClosePublish::start(modes));
    }

    pub(super) fn step_close_publish_enumerate(&mut self, budget: &mut u64) -> u64 {
        let Some(mut cp) = self.close_publish.take() else {
            return 0;
        };
        let spent = cp.step_enumerate(self, budget);
        self.close_publish = Some(cp);
        self.note_scheduler_charged_work(spent);
        spent
    }

    pub(super) fn peek_close_publish_doomed(&mut self) -> Option<DoomedToken> {
        self.close_publish.as_mut()?.peek_doomed()
    }

    pub(super) fn advance_close_publish_doomed(&mut self) {
        if let Some(cp) = self.close_publish.as_mut() {
            cp.advance_doomed();
            self.note_scheduler_charged_work(1);
        }
    }

    pub(super) fn step_close_publish_sweep(&mut self, budget: &mut u64) -> (u64, bool) {
        let Some(mut cp) = self.close_publish.take() else {
            return (0, false);
        };
        let (spent, finished_tail) = cp.step_sweep(self, budget);
        self.note_scheduler_charged_work(spent);
        if let Some(tail) = finished_tail {
            debug_assert!(self.sweep_tail.is_none());
            self.sweep_tail = Some(tail);
            (spent, true)
        } else {
            self.close_publish = Some(cp);
            (spent, false)
        }
    }

    pub(super) fn alloc_table_for_close_publish(&mut self) -> Result<TableRef, HeapError> {
        debug_assert!(self.close_publish.is_some());
        let (index, generation) = self.alloc_slot_production(HandleKind::Table)?;
        Ok(TableRef::table(self.domain, index, generation))
    }

    pub(crate) fn rollback_userdata_production(
        &mut self,
        handle: UserdataRef,
    ) -> Result<(), HeapError> {
        self.require_userdata(handle)?;
        let index = handle.slot() as usize;
        if self.slots[index].token.is_some() {
            return Err(HeapError::Scope(
                "cannot rollback userdata with bound host token".to_string(),
            ));
        }
        if self.slots[index].metatable.take().is_some() {
            self.metatable_edges = self.metatable_edges.saturating_sub(1);
        }
        self.clear_rooted_to(Rooted::Userdata(handle));
        self.release_slot(handle.slot());
        Ok(())
    }

    /// Peeks the next published pending finalizer WITHOUT popping or settling it.
    /// Callers must prepare all fallible callback resources before calling
    /// [`Self::commit_finalizer_ticket_production`].
    pub(crate) fn peek_published_pending_finalizer_production(
        &self,
    ) -> Result<Option<(PendingFinalizerTicket, PendingFinalizerAction)>, HeapError> {
        if self.sweep_tail_origin() == Some(TailOrigin::Finalizer) {
            return Err(HeapError::SweepPending);
        }
        if self.close_publish.is_some() || self.sweep_tail_origin() == Some(TailOrigin::Ordinary) {
            return Ok(None);
        }
        let Some(head) = self.pending_finalizers.published_front(&self.slots) else {
            return Ok(None);
        };
        let userdata = UserdataRef::userdata(self.domain, head.slot, head.generation);
        let action = self.pending_finalizer_action(userdata);
        Ok(Some((
            PendingFinalizerTicket {
                userdata,
                source: PendingFinalizerSource::PublishedQueue(head),
            },
            action,
        )))
    }

    /// Peeks the next live unfinalized userdata for explicit VM close in LIFO
    /// order WITHOUT popping or settling it. Callers commit ownership only
    /// after all callback setup succeeds.
    pub(crate) fn peek_close_finalizer_production(
        &self,
    ) -> Result<Option<(PendingFinalizerTicket, PendingFinalizerAction)>, HeapError> {
        self.ensure_sweep_open()?;
        if let Some(head) = self.pending_finalizers.published_front(&self.slots) {
            let userdata = UserdataRef::userdata(self.domain, head.slot, head.generation);
            let action = self.pending_finalizer_action(userdata);
            return Ok(Some((
                PendingFinalizerTicket {
                    userdata,
                    source: PendingFinalizerSource::PublishedQueue(head),
                },
                action,
            )));
        }
        let mut cursor = self.live_userdata_head;
        while let Some((index, generation)) = cursor {
            let Some(slot) = self.slots.get(index as usize) else {
                break;
            };
            let next = slot.live_userdata_next;
            cursor = next;
            if slot.generation != generation
                || !slot.live_userdata_linked
                || slot.kind != HandleKind::Userdata
                || !matches!(slot.state, SlotState::Live { .. })
                || slot.finalizer_settled
                || slot.pending_finalizer
            {
                continue;
            }
            let userdata = UserdataRef::userdata(self.domain, index, generation);
            let action = self.pending_finalizer_action(userdata);
            return Ok(Some((
                PendingFinalizerTicket {
                    userdata,
                    source: PendingFinalizerSource::LiveChain,
                },
                action,
            )));
        }
        Ok(None)
    }

    /// Commits one-shot invocation ownership for a previously peeked finalizer
    /// ticket, popping it from the published queue (if queued) and setting
    /// `finalizer_settled = true`.
    pub(crate) fn commit_finalizer_ticket_production(
        &mut self,
        ticket: PendingFinalizerTicket,
    ) -> Result<(), HeapError> {
        self.ensure_sweep_open()?;
        match ticket.source {
            PendingFinalizerSource::PublishedQueue(head) => {
                let Some(popped) = self
                    .pending_finalizers
                    .pop_published_front(&mut self.slots, head)
                else {
                    return Err(HeapError::Scope(
                        "lua pending finalizer head is not published".to_string(),
                    ));
                };
                debug_assert_eq!(popped, head);
                self.slots[head.slot as usize].finalizer_settled = true;
            }
            PendingFinalizerSource::LiveChain => {
                self.require_userdata(ticket.userdata)?;
                self.slots[ticket.userdata.slot() as usize].finalizer_settled = true;
            }
        }
        Ok(())
    }

    /// Production `next(table, cursor)` over all guest keys (including booleans,
    /// raw byte strings, tables, and closures) without allocating another table.
    pub fn next_guest_field(
        &self,
        from: TableRef,
        cursor: Option<&GuestKey>,
    ) -> Result<Option<(GuestKey, StoredField)>, HeapError> {
        self.require_live(from)?;
        let cursor_edge = match cursor {
            Some(key) => Some(key.edge()?),
            None => None,
        };
        let mut passed = cursor_edge.is_none();
        let mut index = self
            .slots
            .get(from.slot() as usize)
            .and_then(|owner| owner.edge_head);
        while let Some(current) = index {
            let record = &self.edge_slots[current as usize];
            let edge = record
                .edge
                .as_ref()
                .expect("owner chain holds an occupied record");
            index = record.next;
            if !passed {
                if cursor_edge.as_ref().is_some_and(|want| *want == edge.key) {
                    passed = true;
                }
                continue;
            }
            if edge.value.is_cursor_gap() {
                continue;
            }
            if let Some(cp) = self.close_publish.as_ref() {
                if cp.hides_dead_weak_entry(self, from, &edge.key, &edge.value) {
                    continue;
                }
            }
            let key = match &edge.key {
                EdgeKey::Field(field) if *field == Self::MODE_FIELD => {
                    GuestKey::Bytes(b"__mode".to_vec())
                }
                EdgeKey::Field(_) => continue,
                EdgeKey::Utf8(text) => GuestKey::Bytes(text.as_bytes().to_vec()),
                EdgeKey::Bytes(bytes) => GuestKey::Bytes(bytes.clone()),
                EdgeKey::Bool(value) => GuestKey::Bool(*value),
                EdgeKey::Number(bits) => GuestKey::Number(f64::from_bits(*bits)),
                EdgeKey::Object {
                    slot,
                    generation,
                    kind: HandleKind::Table,
                } => GuestKey::Object(TableRef::table(self.domain, *slot, *generation)),
                EdgeKey::Object {
                    slot,
                    generation,
                    kind: HandleKind::Closure,
                } => GuestKey::Closure(ClosureRef::closure(self.domain, *slot, *generation)),
                EdgeKey::Object {
                    slot,
                    generation,
                    kind: HandleKind::Userdata,
                } => GuestKey::Userdata(UserdataRef::userdata(self.domain, *slot, *generation)),
                EdgeKey::Object { .. } => continue,
            };
            let value = match &edge.value {
                EdgeValue::Scalar(Value::Null) => continue,
                EdgeValue::Scalar(value) => StoredField::Scalar(value.clone()),
                EdgeValue::Table { slot, generation } => {
                    StoredField::Table(TableRef::table(self.domain, *slot, *generation))
                }
                EdgeValue::Closure { slot, generation } => {
                    StoredField::Closure(ClosureRef::closure(self.domain, *slot, *generation))
                }
                EdgeValue::Userdata { slot, generation } => {
                    StoredField::Userdata(UserdataRef::userdata(self.domain, *slot, *generation))
                }
                _ => continue,
            };
            return Ok(Some((key, value)));
        }
        if !passed {
            return Err(HeapError::NextCursorMissing);
        }
        Ok(None)
    }

    /// Raw sequence border. The first missing integer key at or after 1.
    ///
    /// This is not a metamethod. A table whose sequence exceeds the edge
    /// budget stops at that budget instead of scanning forever.
    pub fn raw_border(&self, from: TableRef) -> Result<f64, HeapError> {
        self.require_live(from)?;
        let mut index = 1.0f64;
        let cap = self.limits.edges.max(1);
        for _ in 0..cap {
            if self.read_guest(from, &GuestKey::Number(index))?.is_absent() {
                return Ok(index - 1.0);
            }
            index += 1.0;
        }
        Ok(index - 1.0)
    }
}
