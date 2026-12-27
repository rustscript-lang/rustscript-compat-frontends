//! Pausable sweep after a finished mark. The session holds the heap borrow.
//!
//! A pulse spends one unit before it runs: one selection slot, one snapshot
//! slot when any live node is unmarked, one owner head, one occupied edge
//! (including a gap), or one node release or root slot. A zero budget does
//! not read the graph and does not mutate it. Drop does not sweep.
//!
//! The snapshot is one appended slot record per unit. It is not allocated or
//! zero-filled as a whole vector. `Vec` capacity above that count is not a
//! scan unit and is not a per-pulse wall-clock bound. Weak mode comes from
//! the owner's metatable and the mark snapshot when that owner is opened.
//! That read is part of the head unit. It does not rescan a mode string and
//! does not add `weak_mode_lookups`.
//!
//! Production callers drain this session before they return a report. `pulse`
//! still rewrites one owner unit at a time. The private observation entry does
//! not return that partial graph: before Owners the original edges are
//! readable, and the same Owners walker publishes once when it finishes,
//! still short of Release. That window's heads and edges are the walk it
//! actually did. They are not a `pulse(1)` bound. Guest lookup on the entry
//! rejects a handle already judged dead. A sweep with no dead slot, no
//! retained pending finalizer, and no live finalized userdata never enters
//! Owners and does not invent a publish window. A retained pending finalizer
//! forces the Owners walk so its weak values can be cleared even when every
//! retained slot stays live. The same is true for a settled (finalized without
//! a queue record) generation: a weak value that names it is value-dead, so
//! its weak value is cleared while a weak key keeps the entry. Independently
//! of the value bit, a `k`-only table clears a pending or settled userdata
//! value from its string-keyed and object-keyed hash entries, matching the
//! upstream hash loop. A negative or non-integer numeric key and an integer
//! above the upstream last possible array index are hash keys; other numeric
//! keys keep the previous rule because this representation does not carry
//! the actual array/hash split.

use super::{
    CollectReport, EdgeKey, EdgeValue, GuestClass, HandleKind, HeapError, LuaHeap, MarkSnapshot,
    ScanMeter, SlotState, TableRef, WeakMode,
};
use vm::Value;

/// The largest numeric key that the upstream dense array can still hold.
///
/// LuaJIT caps the array part at `LJ_MAX_ASIZE = (1 << 27) + 1` slots,
/// including the zero slot (`lj_def.h:60-61`), and `inarray` accepts an
/// index only when `index < asize` (`lj_tab.h:79-84`). The largest index
/// that can ever be an array slot is therefore `2^27`, and every larger
/// integer key is necessarily a hash key.
const LAST_POSSIBLE_ARRAY_INDEX: f64 = 134_217_728.0; // (1 << 27)

pub(super) struct SweepSession<'a> {
    heap: &'a mut LuaHeap,
    modes: MarkSnapshot,
    /// The caller's selecting provenance. Only a session that publishes keeps
    /// it: [`Self::into_release_tail`] stores it on the saved tail.
    origin: TailOrigin,
    phase: SweepPhase,
    index: usize,
    dead: Vec<u32>,
    snapshot: Vec<SweepSlot>,
    owner: usize,
    owner_open: bool,
    /// The open owner's parsed value-weak bit. A weak value that is dead is
    /// published as a cursor gap or dropped.
    owner_weak: bool,
    /// The open owner's parsed key-weak bit. It keeps the existing weak-key
    /// mark rule and also arms the upstream finalized-value check on the
    /// hash entries of a `k`-only table.
    owner_weak_keys: bool,
    prev: Option<u32>,
    cursor: Option<u32>,
    marked_nodes: u32,
    live_roots: u32,
    /// At least one live slot is a retained pending finalizer. Such a slot is
    /// not dead, but weak values that name it must still be published, so
    /// Select enters Snapshot and Owners even when the dead list is empty.
    pending_present: bool,
    /// At least one live slot is a settled userdata generation. Settlement
    /// never marks or retains the object, but a marked settled generation is
    /// value-dead for weak publication; Owners must run even when no dead
    /// slot and no pending record exist.
    settled_present: bool,
    report: Option<CollectReport>,
    pulse_spent: SweepUnits,
}

#[derive(Debug)]
struct SweepSlot {
    marked: bool,
    kind: HandleKind,
    generation: u32,
    /// The slot was selected as a pending finalizer when this mark finished.
    /// A weak value in a marked weak table still treats it as value-dead; a
    /// weak key keeps the entry because the slot is retained and marked.
    pending: bool,
    /// The slot generation was settled without a queue record. A weak value
    /// in a marked weak table treats it as value-dead; a weak key keeps the
    /// entry only when the object is actually marked.
    settled: bool,
    /// Generation whose parsed mode this slot held when the mark finished.
    /// A metatable reused after that parse does not inherit the old mode.
    mode_generation: u32,
    /// Mark round that wrote the parse. A reset cache or a late parse from an
    /// earlier round is not a current observation.
    mode_round: u64,
    /// The resolved weak bits for this slot, captured at the snapshot unit.
    /// Sweep reads this record only; it does not query the indexed vector or
    /// any record-keyed store. Both reset-parsed and late-parsed modes arrive
    /// here through the same charged slot visit.
    mode_weak: WeakMode,
}

enum SweepPhase {
    Select,
    Snapshot,
    Owners,
    Release,
    Roots,
    Done,
}

/// Release or root scan saved after publish. No snapshot, modes, or owner cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TailPhase {
    Release,
    Roots,
    Done,
}

/// Which collector selected the sweep that published. It is fixed when the
/// tail is created and travels with every later pulse, so a continuation can
/// tell an ordinary publication from the private pending-finalizer slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TailOrigin {
    /// [`LuaHeap::halt_at_publish`] after an ordinary mark.
    Ordinary,
    /// [`LuaHeap::halt_at_publish`] after the private pending-finalizer
    /// selection; the queue record, not the ordinary roots, retained the graph.
    Finalizer,
}

/// Owned continuation of one published sweep. Release, Roots, and the
/// late-node count recorded after publish.
#[derive(Debug)]
pub(super) struct SweepTail {
    phase: TailPhase,
    /// The selecting provenance recorded at publish. Never inferred from the
    /// queue or the heap, and never rewritten by a pulse.
    origin: TailOrigin,
    index: usize,
    dead: Vec<u32>,
    marked_nodes: u32,
    live_roots: u32,
    late_nodes: u32,
}

pub(super) enum TailStep {
    Paused(SweepTail),
    Completed(CollectReport),
}

impl SweepTail {
    pub(super) fn phase(&self) -> TailPhase {
        self.phase
    }

    /// The selecting provenance recorded when this tail was created.
    pub(super) fn origin(&self) -> TailOrigin {
        self.origin
    }

    pub(super) fn cursor(&self) -> usize {
        self.index
    }

    /// Roots already accounted by a root scan. A Release handoff must not change this.
    #[cfg(test)]
    pub(super) fn accounted_roots(&self) -> u32 {
        self.live_roots
    }

    pub(super) fn dead_len(&self) -> usize {
        self.dead.len()
    }

    /// Dead slots Release has not visited yet, in ascending slot order. The prefix `[0, cursor)` is
    /// already released, so only this suffix still names physical condemned
    /// slots. Empty outside Release: the shared machine zeroes the cursor when
    /// it enters Roots and reuses it for the root scan, so a Roots cursor is
    /// not a dead cursor and must not slice the released list. Empty in Done,
    /// and once the Release cursor reaches `dead_len`.
    pub(super) fn unreleased_dead(&self) -> &[u32] {
        if !matches!(self.phase, TailPhase::Release) {
            return &[];
        }
        let suffix = &self.dead[self.index.min(self.dead.len())..];
        debug_assert!(suffix.windows(2).all(|pair| pair[0] < pair[1]));
        suffix
    }

    #[cfg(test)]
    pub(super) fn marked_nodes(&self) -> u32 {
        self.marked_nodes
    }

    #[cfg(test)]
    pub(super) fn late_nodes(&self) -> u32 {
        self.late_nodes
    }

    #[cfg(test)]
    pub(super) fn undo_late(&mut self) {
        self.late_nodes = self.late_nodes.saturating_sub(1);
    }

    /// Spends `budget` on the shared release/root machine. Zero does not read the heap.
    pub(super) fn drive(self, heap: &mut LuaHeap, budget: u64) -> TailStep {
        let mut phase = self.phase;
        let mut index = self.index;
        let dead = self.dead;
        let marked_nodes = self.marked_nodes;
        let late_nodes = self.late_nodes;
        let mut live_roots = self.live_roots;
        let mut report = None;
        let mut releases = 0u64;
        let mut roots = 0u64;
        let mut left = budget;
        let mut spins = 0u32;
        while left > 0 && !matches!(phase, TailPhase::Done) {
            let mut cursor = TailCursor {
                phase: &mut phase,
                index: &mut index,
                dead: &dead,
                marked_nodes,
                late_nodes,
                live_roots: &mut live_roots,
                report: &mut report,
                releases: &mut releases,
                roots: &mut roots,
            };
            if step_tail(heap, &mut cursor) {
                left -= 1;
                spins = 0;
            } else {
                spins += 1;
                debug_assert!(spins <= 4, "uncharged tail transition did not settle");
            }
        }
        heap.note_scheduler_charged_work(releases.saturating_add(roots));
        if matches!(phase, TailPhase::Done) {
            return TailStep::Completed(report.take().expect("a finished tail records one report"));
        }
        TailStep::Paused(SweepTail {
            phase,
            origin: self.origin,
            index,
            dead,
            marked_nodes,
            live_roots,
            late_nodes,
        })
    }

    pub(super) fn note_late(&mut self) {
        self.late_nodes = self.late_nodes.saturating_add(1);
    }

    /// Adjusts the saved cursor for one retiring top frame.
    ///
    /// Release keeps the dead cursor and the accumulated counts. Roots counts
    /// `Some` tags in the scanned overlap of this frame, including duplicates,
    /// then clamps the cursor downward. A cursor that has not entered the frame
    /// is not sliced and is not moved forward. This does not read nodes or the
    /// scan meter.
    pub(super) fn retire_frame_prefix(
        &mut self,
        roots: &[Option<super::Rooted>],
        start: usize,
        width: usize,
    ) -> super::FrameRetirement {
        debug_assert!(
            matches!(self.phase, TailPhase::Release | TailPhase::Roots),
            "a saved tail is release or roots"
        );
        if matches!(self.phase, TailPhase::Release) {
            return super::FrameRetirement {
                release_phase: true,
                prefix_slots: 0,
                dropped_live: 0,
            };
        }
        let index = self.index;
        if index <= start {
            self.index = index.min(start);
            return super::FrameRetirement {
                release_phase: false,
                prefix_slots: 0,
                dropped_live: 0,
            };
        }
        let frame_end = start.saturating_add(width);
        let slice_end = index.min(frame_end).min(roots.len());
        let overlap = roots.get(start..slice_end).unwrap_or(&[]);
        let dropped_live = overlap.iter().filter(|slot| slot.is_some()).count() as u32;
        self.live_roots = self.live_roots.saturating_sub(dropped_live);
        self.index = index.min(start);
        super::FrameRetirement {
            release_phase: false,
            prefix_slots: overlap.len() as u32,
            dropped_live,
        }
    }
}

/// One release, root, or uncharged transition. Callers share this with [`SweepSession`].
struct TailCursor<'a> {
    phase: &'a mut TailPhase,
    index: &'a mut usize,
    dead: &'a [u32],
    marked_nodes: u32,
    late_nodes: u32,
    live_roots: &'a mut u32,
    report: &'a mut Option<CollectReport>,
    releases: &'a mut u64,
    roots: &'a mut u64,
}

fn step_tail(heap: &mut LuaHeap, cursor: &mut TailCursor<'_>) -> bool {
    match *cursor.phase {
        TailPhase::Release => {
            if *cursor.index >= cursor.dead.len() {
                *cursor.index = 0;
                *cursor.phase = TailPhase::Roots;
                return false;
            }
            let slot = cursor.dead[*cursor.index];
            *cursor.index += 1;
            heap.scan.node_slot_visits += 1;
            heap.release_slot(slot);
            *cursor.releases += 1;
            true
        }
        TailPhase::Roots => {
            if *cursor.index >= heap.roots.len() {
                if cursor.report.is_none() {
                    heap.collections = heap.collections.saturating_add(1);
                    heap.last_marked = cursor.marked_nodes;
                    *cursor.report = Some(CollectReport {
                        live_nodes: cursor.marked_nodes.saturating_add(cursor.late_nodes),
                        marked_nodes: cursor.marked_nodes,
                        live_roots: *cursor.live_roots,
                    });
                }
                *cursor.phase = TailPhase::Done;
                return false;
            }
            let root_index = *cursor.index;
            *cursor.index += 1;
            heap.scan.root_slot_visits += 1;
            *cursor.roots += 1;
            let Some(rooted) = heap.roots[root_index] else {
                return true;
            };
            heap.scan.node_slot_visits += 1;
            if heap.rooted_alive(rooted) {
                *cursor.live_roots += 1;
            } else {
                heap.roots[root_index] = None;
            }
            true
        }
        TailPhase::Done => false,
    }
}

enum SweepAction {
    Keep,
    Gap,
    Drop,
}

pub(super) struct SweepView {
    pub(super) finished: bool,
    pub(super) meter: ScanMeter,
    pub(super) spent: SweepUnits,
}

/// Units charged by one pulse. Each field is one kind of unit. Node-slot
/// visits overlap selection, snapshot, release, and root liveness, so they
/// are not added into [`SweepUnits::total`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct SweepUnits {
    pub(super) selection: u64,
    pub(super) snapshot: u64,
    pub(super) heads: u64,
    pub(super) edges: u64,
    pub(super) releases: u64,
    pub(super) roots: u64,
}

impl SweepUnits {
    pub(super) fn total(self) -> u64 {
        self.selection + self.snapshot + self.heads + self.edges + self.releases + self.roots
    }
}

impl<'a> SweepSession<'a> {
    /// An ordinary session. Every caller that only drains to a report uses
    /// this one; a publication must instead name its provenance explicitly.
    pub(super) fn start(heap: &'a mut LuaHeap, modes: MarkSnapshot) -> Self {
        Self::start_selecting(heap, modes, TailOrigin::Ordinary)
    }

    /// A session that publishes the private pending-finalizer selection's
    /// Release tail. The provenance is fixed here, before any pulse runs.
    pub(super) fn start_selecting_finalizer(heap: &'a mut LuaHeap, modes: MarkSnapshot) -> Self {
        Self::start_selecting(heap, modes, TailOrigin::Finalizer)
    }

    fn start_selecting(heap: &'a mut LuaHeap, modes: MarkSnapshot, origin: TailOrigin) -> Self {
        debug_assert!(
            heap.sweep_tail.is_none(),
            "a saved sweep tail and a new sweep cannot coexist"
        );
        Self {
            heap,
            modes,
            origin,
            phase: SweepPhase::Select,
            index: 0,
            dead: Vec::new(),
            snapshot: Vec::new(),
            owner: 0,
            owner_open: false,
            owner_weak: false,
            owner_weak_keys: false,
            prev: None,
            cursor: None,
            marked_nodes: 0,
            live_roots: 0,
            pending_present: false,
            settled_present: false,
            report: None,
            pulse_spent: SweepUnits::default(),
        }
    }

    pub(super) fn meter(&self) -> ScanMeter {
        self.heap.scan
    }

    pub(super) fn stats(&self) -> super::HeapStats {
        self.heap.stats()
    }

    pub(super) fn pulse(&mut self, budget: u64) -> SweepView {
        if budget == 0 || matches!(self.phase, SweepPhase::Done) {
            return self.view(SweepUnits::default());
        }
        self.pulse_spent = SweepUnits::default();
        let mut left = budget;
        let mut spins = 0u32;
        while left > 0 && !matches!(self.phase, SweepPhase::Done) {
            if self.step() {
                left -= 1;
                spins = 0;
            } else {
                spins += 1;
                debug_assert!(spins <= 4, "sweep phase did not advance");
            }
        }
        self.view(self.pulse_spent)
    }

    pub(super) fn drain(&mut self) {
        while !matches!(self.phase, SweepPhase::Done) {
            self.pulse(64);
        }
    }

    /// The report built when the sweep finished. A second call has nothing
    /// left: completion is recorded once.
    pub(super) fn report(&mut self) -> CollectReport {
        self.report.take().expect("sweep report is issued once")
    }

    /// Walk Select and Snapshot by their real units, then stop before the
    /// first owner unit. An empty dead set with no retained pending finalizer
    /// is already Roots. This does not call `pulse`.
    pub(super) fn reach_before_owners(&mut self) -> bool {
        loop {
            match self.phase {
                SweepPhase::Select | SweepPhase::Snapshot => {
                    let _ = self.step();
                }
                SweepPhase::Owners => {
                    debug_assert!(self.at_owner_start());
                    return true;
                }
                SweepPhase::Roots => return false,
                SweepPhase::Release | SweepPhase::Done => {
                    debug_assert!(false, "release started before the owner boundary");
                    return false;
                }
            }
        }
    }

    /// Publish every owner in this same session, lend one read-only view, and
    /// return before Release. No dead slot and no retained pending finalizer
    /// means no view and no callback.
    pub(super) fn observe_before_release<R>(
        &mut self,
        observe: impl for<'b> FnOnce(&'b PublishedRead<'b>) -> R,
    ) -> Option<R> {
        if !self.reach_before_owners() {
            return None;
        }
        let seen = {
            let window = self
                .publish_owners()
                .expect("the owner boundary is the first owner unit");
            let read = window.published();
            observe(&read)
        };
        Some(seen)
    }

    fn view(&self, spent: SweepUnits) -> SweepView {
        SweepView {
            finished: matches!(self.phase, SweepPhase::Done),
            meter: self.heap.scan,
            spent,
        }
    }

    fn step(&mut self) -> bool {
        match self.phase {
            SweepPhase::Select => self.step_select(),
            SweepPhase::Snapshot => self.step_snapshot(),
            SweepPhase::Owners => self.step_owners(),
            SweepPhase::Release | SweepPhase::Roots | SweepPhase::Done => self.step_saved_tail(),
        }
    }

    fn step_saved_tail(&mut self) -> bool {
        let mut phase = match self.phase {
            SweepPhase::Release => TailPhase::Release,
            SweepPhase::Roots => TailPhase::Roots,
            SweepPhase::Done => TailPhase::Done,
            SweepPhase::Select | SweepPhase::Snapshot | SweepPhase::Owners => {
                unreachable!("saved tail phases only")
            }
        };
        let mut cursor = TailCursor {
            phase: &mut phase,
            index: &mut self.index,
            dead: &self.dead,
            marked_nodes: self.marked_nodes,
            late_nodes: 0,
            live_roots: &mut self.live_roots,
            report: &mut self.report,
            releases: &mut self.pulse_spent.releases,
            roots: &mut self.pulse_spent.roots,
        };
        let charged = step_tail(self.heap, &mut cursor);
        self.phase = match phase {
            TailPhase::Release => SweepPhase::Release,
            TailPhase::Roots => SweepPhase::Roots,
            TailPhase::Done => SweepPhase::Done,
        };
        charged
    }

    fn step_select(&mut self) -> bool {
        if self.index >= self.heap.slots.len() {
            self.index = 0;
            self.phase = if self.dead.is_empty() && !self.pending_present && !self.settled_present {
                SweepPhase::Roots
            } else {
                SweepPhase::Snapshot
            };
            return false;
        }
        let index = self.index;
        self.index += 1;
        self.heap.scan.node_slot_visits += 1;
        self.pulse_spent.selection += 1;
        #[cfg(test)]
        self.heap
            .selection_slot_trace
            .borrow_mut()
            .push(index as u32);
        // One selection unit reads one slot. The registered reservation is a
        // host-retained node: compare the record's slot number with the slot
        // just read, and only an exact match checks this same borrowed slot
        // for a registered raw, generation, kind, liveness, and an unbound
        // token. A non-matching record is one record read, not a second slot
        // index, so the unit never re-reads the reservation slot through the
        // vector.
        let slot = &self.heap.slots[index];
        match slot.state {
            SlotState::Live { marked: false } => {
                assert!(
                    !slot.pending_finalizer,
                    "lua heap sweep selected pending-finalizer slot {index} as dead; the mark must retain every live pending record"
                );
                assert!(
                    slot.token.is_none(),
                    "lua heap sweep reached dead slot {index} with a bound host token; the host collector must close it and clear the binding before sweep"
                );
                assert!(
                    !self.heap.pending_userdata.is_some_and(|pending| {
                        pending.slot as usize == index
                            && pending.raw.is_some()
                            && slot.generation == pending.generation
                            && slot.kind == HandleKind::Userdata
                            && slot.token.is_none()
                            && matches!(slot.state, SlotState::Live { .. })
                    }),
                    "lua heap sweep reached the registered userdata reservation at slot {index}; the mark must retain it"
                );
                // A pending finalizer must have been marked by its record
                // offer. If it was not, the record is stale and the slot is
                // now genuinely dead, so the ordinary dead path applies.
                self.dead.push(index as u32);
                self.heap.scan.scratch.dead_slots_pushed += 1;
            }
            SlotState::Live { marked: true } => {
                self.marked_nodes += 1;
                if slot.pending_finalizer {
                    self.pending_present = true;
                }
                if slot.finalizer_settled {
                    self.settled_present = true;
                }
            }
            SlotState::Free | SlotState::Retired => {}
        }
        true
    }

    fn step_snapshot(&mut self) -> bool {
        if self.index >= self.heap.slots.len() {
            self.index = 0;
            self.owner = 0;
            self.phase = SweepPhase::Owners;
            return false;
        }
        let index = self.index;
        self.index += 1;
        let slot = &self.heap.slots[index];
        // The snapshot unit is where the mode is resolved. The indexed vector
        // covers the reset-sized prefix; a late parse outside it lives in the
        // slot's own weak bits. Both are accepted only with the snapshot's
        // round and the slot's generation, so a reused or stale parse reads
        // as strong here. Sweep itself only reads this array.
        let mode_weak =
            if slot.mode_generation == slot.generation && slot.mode_round == self.modes.round {
                match self.modes.modes.as_ref().and_then(|modes| modes.get(index)) {
                    Some(mode) => *mode,
                    None => slot.mode_weak,
                }
            } else {
                WeakMode::default()
            };
        self.snapshot.push(SweepSlot {
            marked: matches!(slot.state, SlotState::Live { marked: true }),
            kind: slot.kind,
            generation: slot.generation,
            pending: slot.pending_finalizer,
            settled: slot.finalizer_settled,
            mode_generation: slot.mode_generation,
            mode_round: slot.mode_round,
            mode_weak,
        });
        self.heap.scan.node_slot_visits += 1;
        self.heap.scan.scratch.sweep_bitmap_inited += 1;
        self.pulse_spent.snapshot += 1;
        true
    }

    fn step_owners(&mut self) -> bool {
        if self.cursor.is_some() {
            return self.step_edge();
        }
        if self.owner_open {
            self.owner_open = false;
            self.owner += 1;
            return false;
        }
        if self.owner >= self.heap.slots.len() {
            self.index = 0;
            self.phase = SweepPhase::Release;
            return false;
        }
        self.open_owner()
    }

    fn open_owner(&mut self) -> bool {
        let owner = self.owner;
        self.heap.scan.owner_head_checks += 1;
        let mode = self.owner_mode(owner);
        self.owner_weak = mode.values;
        self.owner_weak_keys = mode.keys;
        self.prev = None;
        self.cursor = self.heap.slots[owner].edge_head;
        self.owner_open = true;
        self.pulse_spent.heads += 1;
        true
    }

    fn owner_mode(&self, owner: usize) -> WeakMode {
        let found = &self.snapshot[owner];
        if !found.marked || found.kind != HandleKind::Table {
            return WeakMode::default();
        }
        let Some((mt_slot, mt_generation)) = self.heap.slots[owner].metatable else {
            return WeakMode::default();
        };
        let Some(mt) = self.snapshot.get(mt_slot as usize) else {
            return WeakMode::default();
        };
        if !mt.marked || mt.kind != HandleKind::Table || mt.generation != mt_generation {
            return WeakMode::default();
        }
        if mt.mode_generation != mt_generation || mt.mode_round != self.modes.round {
            return WeakMode::default();
        }
        mt.mode_weak
    }

    fn step_edge(&mut self) -> bool {
        let index = self.cursor.expect("edge step has a cursor");
        let owner = self.owner as u32;
        let next = self.heap.edge_slots[index as usize].next;
        let action = self.decide(owner, index);
        match action {
            SweepAction::Keep => self.prev = Some(index),
            SweepAction::Gap => {
                self.heap.rewrite_gap(index);
                self.prev = Some(index);
            }
            SweepAction::Drop => self.heap.unlink_at(owner, self.prev, index),
        }
        self.cursor = next;
        self.heap.scan.sweep_edge_checks += 1;
        self.pulse_spent.edges += 1;
        true
    }

    fn decide(&self, owner: u32, index: u32) -> SweepAction {
        let edge = self.heap.edge_slots[index as usize]
            .edge
            .as_ref()
            .expect("owner chain holds an occupied record");
        let owner_marked = self.is_marked(owner);
        let weak_values = self.owner_weak;
        let weak_keys = self.owner_weak_keys;
        let value_dead = match &edge.value {
            EdgeValue::Scalar(_) => false,
            EdgeValue::Table { slot, .. } => !self.is_marked(*slot),
            EdgeValue::Closure { slot, generation } => {
                !self.typed(*slot, *generation, HandleKind::Closure)
            }
            EdgeValue::Upvalue { slot, generation } => {
                !self.typed(*slot, *generation, HandleKind::Upvalue)
            }
            EdgeValue::Userdata { slot, generation } => {
                !self.typed(*slot, *generation, HandleKind::Userdata)
                    || self.pending(*slot, *generation)
                    || self.settled(*slot, *generation)
            }
        };
        // Upstream `gc_clearweak` checks every hash node of a marked weak
        // table and clears a value when `gc_mayclear(value, 1)` reports a
        // white value or a finalized userdata (`lj_gc.c:456-470,488-497`).
        // That hash loop is not gated by `LJ_GC_WEAKVAL`, so a `k`-only table
        // also drops a finalized userdata value. `isfinalized` covers both a
        // separated queued finalizer (this heap's pending record) and a
        // finalized userdata with no queue record (settled).
        //
        // This heap has one owner chain and does not model LuaJIT's dense
        // array part. A guest string key (an ordinary name or the reserved
        // `__mode` field, which `EdgeKey::named` stores as field id 0) and an
        // object key are always hash keys, so those branches are claimed. A
        // numeric key may name a dense array slot in LuaJIT: a negative
        // number or a non-integer is never an integer array index, and an
        // integer above `LAST_POSSIBLE_ARRAY_INDEX` cannot be one either, so
        // those are hash keys. Zero, negative zero, and integers up to that
        // bound can be array slots or hash nodes depending on the real array
        // part, which this slice does not carry, so they keep the previous
        // strong-value rule. Boolean keys have no representation here. The
        // LuaJIT layout of an integer within the possible array range is
        // therefore not claimed.
        let hash_key = match &edge.key {
            EdgeKey::Utf8(_) | EdgeKey::Bytes(_) | EdgeKey::Bool(_) | EdgeKey::Object { .. } => {
                true
            }
            EdgeKey::Field(field) => *field == LuaHeap::MODE_FIELD,
            EdgeKey::Number(bits) => {
                let number = f64::from_bits(*bits);
                number < 0.0 || number.fract() != 0.0 || number > LAST_POSSIBLE_ARRAY_INDEX
            }
        };
        let finalized_value = match &edge.value {
            EdgeValue::Userdata { slot, generation } => {
                self.pending(*slot, *generation) || self.settled(*slot, *generation)
            }
            EdgeValue::Table { .. }
            | EdgeValue::Closure { .. }
            | EdgeValue::Upvalue { .. }
            | EdgeValue::Scalar(_) => false,
        };
        let k_hash_finalized =
            owner_marked && weak_keys && !weak_values && hash_key && finalized_value;
        let clear_value = (weak_values && value_dead) || k_hash_finalized;
        let make_gap = owner_marked && clear_value && self.guest_cursor(&edge.key);
        let value_ok = make_gap
            || match &edge.value {
                EdgeValue::Table { slot, .. } => self.is_marked(*slot),
                EdgeValue::Scalar(_) => true,
                EdgeValue::Closure { slot, generation } => {
                    self.typed(*slot, *generation, HandleKind::Closure)
                }
                EdgeValue::Upvalue { slot, generation } => {
                    self.typed(*slot, *generation, HandleKind::Upvalue)
                }
                EdgeValue::Userdata { slot, generation } => {
                    // A pending or settled userdata is value-dead for a weak
                    // value and for the hash value of a `k`-only table, even
                    // though it stays marked and retained. A guest-cursor key
                    // can publish that as a gap; a bare userdata key cannot,
                    // so the whole record is dropped instead of keeping the
                    // retained object as a strong value.
                    self.typed(*slot, *generation, HandleKind::Userdata)
                        && !(weak_values
                            && (self.pending(*slot, *generation)
                                || self.settled(*slot, *generation)))
                        && !k_hash_finalized
                }
            };
        let key_ok = match &edge.key {
            EdgeKey::Field(_)
            | EdgeKey::Utf8(_)
            | EdgeKey::Bytes(_)
            | EdgeKey::Bool(_)
            | EdgeKey::Number(_) => true,
            EdgeKey::Object {
                slot,
                generation,
                kind,
            } if make_gap || edge.value.is_cursor_gap() => self.typed(*slot, *generation, *kind),
            EdgeKey::Object { slot, .. } => self.is_marked(*slot),
        };
        let keep = owner_marked && value_ok && key_ok;
        if !keep {
            SweepAction::Drop
        } else if make_gap && !edge.value.is_cursor_gap() {
            SweepAction::Gap
        } else {
            SweepAction::Keep
        }
    }

    fn is_marked(&self, slot: u32) -> bool {
        self.snapshot
            .get(slot as usize)
            .is_some_and(|found| found.marked)
    }

    fn typed(&self, slot: u32, generation: u32, kind: HandleKind) -> bool {
        self.snapshot.get(slot as usize).is_some_and(|found| {
            found.marked && found.kind == kind && found.generation == generation
        })
    }

    /// One pending userdata generation in this sweep's snapshot.
    ///
    /// The slot is retained and marked, so it counts as alive for object
    /// keys, but a weak value that names it is still published as a gap. A
    /// stale edge to a reused generation is not pending.
    fn pending(&self, slot: u32, generation: u32) -> bool {
        self.snapshot.get(slot as usize).is_some_and(|found| {
            found.pending && found.kind == HandleKind::Userdata && found.generation == generation
        })
    }

    /// One settled (finalized without a queue record) userdata generation in
    /// this sweep's snapshot.
    ///
    /// Settlement is not retention. The weak-value rule still applies when
    /// the object is marked through another edge or a later root, matching
    /// the upstream finalized flag. A weak key is decided by the real mark
    /// bit elsewhere, not by this flag. A stale edge to a reused generation is
    /// not settled.
    fn settled(&self, slot: u32, generation: u32) -> bool {
        self.snapshot.get(slot as usize).is_some_and(|found| {
            found.settled && found.kind == HandleKind::Userdata && found.generation == generation
        })
    }

    /// Reads the graph only outside the Owners walk.
    ///
    /// Select and Snapshot still hold the original edges. The first Release
    /// index, after Owners, is the published graph. Any other phase, including
    /// a unit inside Owners, returns nothing.
    fn weak_view(&self) -> Option<WeakView<'_>> {
        let publish = match self.phase {
            SweepPhase::Select | SweepPhase::Snapshot => WeakPublish::Original,
            SweepPhase::Release if self.index == 0 && !self.dead.is_empty() => {
                WeakPublish::Published
            }
            _ => return None,
        };
        Some(self.boundary(publish))
    }

    /// Runs the current Owners walker to its end and returns that one boundary.
    ///
    /// The caller must still be before any owner unit. A walk that has already
    /// rewritten an edge is not restarted and is not published. The transition
    /// into Owners is not charged. Release does not start.
    fn publish_owners(&mut self) -> Option<PublishWindow<'_>> {
        if matches!(self.phase, SweepPhase::Snapshot) && self.index >= self.heap.slots.len() {
            let charged = self.step();
            debug_assert!(!charged);
        }
        if !matches!(self.phase, SweepPhase::Owners) || !self.at_owner_start() {
            return None;
        }
        let mut spent = SweepUnits::default();
        let mut spins = 0u32;
        while matches!(self.phase, SweepPhase::Owners) {
            self.pulse_spent = SweepUnits::default();
            if self.step() {
                spent.heads += self.pulse_spent.heads;
                spent.edges += self.pulse_spent.edges;
                spent.selection += self.pulse_spent.selection;
                spent.snapshot += self.pulse_spent.snapshot;
                spent.releases += self.pulse_spent.releases;
                spent.roots += self.pulse_spent.roots;
                spins = 0;
            } else {
                spins += 1;
                debug_assert!(spins <= 4, "owner transition did not reach Release");
            }
        }
        debug_assert!(matches!(self.phase, SweepPhase::Release));
        debug_assert_eq!(self.index, 0);
        debug_assert!(!self.owner_open);
        debug_assert!(self.cursor.is_none());
        Some(PublishWindow {
            spent,
            view: self.boundary(WeakPublish::Published),
        })
    }

    /// Same owner walk as [`Self::publish_owners`], returning only the charged
    /// head and edge counts. The window borrow ends before this returns.
    pub(super) fn publish_counts(&mut self) -> Option<(u64, u64)> {
        let window = self.publish_owners()?;
        Some((window.spent.heads, window.spent.edges))
    }

    /// Drops the snapshot, modes, and owner cursor. The caller stores this tail.
    pub(super) fn into_release_tail(self) -> SweepTail {
        debug_assert!(matches!(self.phase, SweepPhase::Release));
        debug_assert_eq!(self.index, 0);
        debug_assert!(self.report.is_none());
        SweepTail {
            phase: TailPhase::Release,
            origin: self.origin,
            index: 0,
            dead: self.dead,
            marked_nodes: self.marked_nodes,
            live_roots: self.live_roots,
            late_nodes: 0,
        }
    }

    fn at_owner_start(&self) -> bool {
        self.owner == 0 && !self.owner_open && self.cursor.is_none()
    }

    fn boundary(&self, publish: WeakPublish) -> WeakView<'_> {
        WeakView {
            publish,
            finished: false,
            release_started: false,
            heap: self.heap,
            dead: &self.dead,
            snapshot: &self.snapshot,
        }
    }

    /// Occupancy of one slot. This is not a guest lookup and does not accept
    /// a table handle.
    fn slot_physical(&self, slot: u32) -> Option<(bool, u32)> {
        let stored = self.heap.slots.get(slot as usize)?;
        let live = matches!(stored.state, SlotState::Live { .. });
        Some((live, stored.generation))
    }

    /// Whether a cleared value under this key can stay as a cursor gap.
    ///
    /// The reserved `__mode` field is the one internal field id that is a
    /// guest-visible string key: `guest_key` renders it as "__mode" and a
    /// stored `__mode` name matches that field, so a real `next` cursor can
    /// continue past it. Every other internal field id is not a guest key.
    fn guest_cursor(&self, key: &EdgeKey) -> bool {
        match key {
            EdgeKey::Utf8(_) | EdgeKey::Bytes(_) | EdgeKey::Bool(_) | EdgeKey::Number(_) => true,
            EdgeKey::Field(field) => *field == LuaHeap::MODE_FIELD,
            EdgeKey::Object {
                slot,
                generation,
                kind: HandleKind::Table,
            } => self.typed(*slot, *generation, HandleKind::Table),
            EdgeKey::Object { .. } => false,
        }
    }
}

/// Which exclusive boundary the observation entry is returning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WeakPublish {
    /// Select or Snapshot. No owner edge has been rewritten.
    Original,
    /// Owners has finished. Release has not taken a slot.
    Published,
}

/// Actual heads and edges of one exclusive Owners walk, plus the graph it left.
struct PublishWindow<'a> {
    spent: SweepUnits,
    view: WeakView<'a>,
}

impl PublishWindow<'_> {
    fn published(&self) -> PublishedRead<'_> {
        PublishedRead {
            view: WeakView {
                publish: self.view.publish,
                finished: self.view.finished,
                release_started: self.view.release_started,
                heap: self.view.heap,
                dead: self.view.dead,
                snapshot: self.view.snapshot,
            },
            heads: self.spent.heads,
            edges: self.spent.edges,
        }
    }
}

/// Read-only graph at one boundary. A judged-dead handle is not a target.
struct WeakView<'a> {
    publish: WeakPublish,
    finished: bool,
    release_started: bool,
    heap: &'a LuaHeap,
    dead: &'a [u32],
    snapshot: &'a [SweepSlot],
}

#[derive(Debug, PartialEq, Eq)]
enum ObserveError {
    JudgedDead,
    Heap(HeapError),
}

impl WeakView<'_> {
    fn publish(&self) -> WeakPublish {
        self.publish
    }

    fn finished(&self) -> bool {
        self.finished
    }

    fn release_started(&self) -> bool {
        self.release_started
    }

    fn occupying_dead(&self) -> u32 {
        self.dead.len() as u32
    }

    fn dead_still_physical(&self) -> u32 {
        self.dead
            .iter()
            .filter(|&&slot| self.still_physical(slot))
            .count() as u32
    }

    fn named(&self, table: TableRef, name: &str) -> Result<Option<TableRef>, ObserveError> {
        self.reject(table)?;
        match self.heap.named_edge(table, name) {
            Ok(found) => Ok(found),
            Err(error) => Err(ObserveError::Heap(error)),
        }
    }

    fn number(&self, table: TableRef, key: f64) -> Result<Value, ObserveError> {
        self.reject(table)?;
        match self.heap.number_value(table, key) {
            Ok(found) => Ok(found),
            Err(error) => Err(ObserveError::Heap(error)),
        }
    }

    fn object(&self, table: TableRef, key: TableRef) -> Result<Option<TableRef>, ObserveError> {
        self.reject(table)?;
        self.reject(key)?;
        match self.heap.object_edge(table, key) {
            Ok(found) => Ok(found),
            Err(error) => Err(ObserveError::Heap(error)),
        }
    }

    fn raw_sequence_len(&self, table: TableRef) -> Result<f64, ObserveError> {
        self.reject(table)?;
        match self.heap.raw_sequence_len(table) {
            Ok(len) => Ok(len),
            Err(error) => Err(ObserveError::Heap(error)),
        }
    }

    fn next(
        &self,
        table: TableRef,
        cursor: &Value,
    ) -> Result<Option<(Value, Value)>, ObserveError> {
        self.reject(table)?;
        if let GuestClass::Table(key) = self.heap.guest_class(cursor) {
            self.reject(key)?;
        }
        match self.heap.next_guest(table, cursor) {
            Ok(found) => Ok(found),
            Err(error) => Err(ObserveError::Heap(error)),
        }
    }

    fn alive(&self, table: TableRef) -> Result<bool, ObserveError> {
        self.reject(table)?;
        Ok(self.heap.alive(table))
    }

    fn reject(&self, table: TableRef) -> Result<(), ObserveError> {
        if self.dead.iter().any(|&slot| slot == table.slot()) {
            return Err(ObserveError::JudgedDead);
        }
        Ok(())
    }

    fn still_physical(&self, slot: u32) -> bool {
        let Some(stored) = self.heap.slots.get(slot as usize) else {
            return false;
        };
        let Some(snap) = self.snapshot.get(slot as usize) else {
            return false;
        };
        matches!(stored.state, SlotState::Live { .. }) && stored.generation == snap.generation
    }
}

/// Why a published-boundary read was refused. A judged-dead handle is not a
/// lookup target. This error does not carry a slot index.
#[derive(Debug)]
pub enum ObserveFault {
    JudgedDead,
    Heap(HeapError),
}

/// Values at the published boundary. The dead-slot list, snapshot, and heap
/// stay behind this view.
pub struct PublishedRead<'a> {
    view: WeakView<'a>,
    heads: u64,
    edges: u64,
}

impl PublishedRead<'_> {
    pub fn named(&self, table: TableRef, name: &str) -> Result<Option<TableRef>, ObserveFault> {
        self.view.named(table, name).map_err(Self::fault)
    }

    pub fn number(&self, table: TableRef, key: f64) -> Result<Value, ObserveFault> {
        self.view.number(table, key).map_err(Self::fault)
    }

    pub fn object(&self, table: TableRef, key: TableRef) -> Result<Option<TableRef>, ObserveFault> {
        self.view.object(table, key).map_err(Self::fault)
    }

    pub fn raw_sequence_len(&self, table: TableRef) -> Result<f64, ObserveFault> {
        self.view.raw_sequence_len(table).map_err(Self::fault)
    }

    pub fn next(
        &self,
        table: TableRef,
        cursor: &Value,
    ) -> Result<Option<(Value, Value)>, ObserveFault> {
        self.view.next(table, cursor).map_err(Self::fault)
    }

    pub fn alive(&self, table: TableRef) -> Result<bool, ObserveFault> {
        self.view.alive(table).map_err(Self::fault)
    }

    pub fn still_physical(&self, table: TableRef) -> bool {
        let slot = table.slot();
        self.view.still_physical(slot)
            && self
                .view
                .snapshot
                .get(slot as usize)
                .is_some_and(|snap| snap.generation == table.generation())
    }

    pub fn dead_still_physical(&self) -> u32 {
        self.view.dead_still_physical()
    }

    pub fn occupying_dead(&self) -> u32 {
        self.view.occupying_dead()
    }

    pub fn finished(&self) -> bool {
        self.view.finished()
    }

    pub fn release_started(&self) -> bool {
        self.view.release_started()
    }

    pub fn window_heads(&self) -> u64 {
        self.heads
    }

    pub fn window_edges(&self) -> u64 {
        self.edges
    }

    fn fault(error: ObserveError) -> ObserveFault {
        match error {
            ObserveError::JudgedDead => ObserveFault::JudgedDead,
            ObserveError::Heap(error) => ObserveFault::Heap(error),
        }
    }
}

/// Bounded incremental continuation between a drained ordinary mark and
/// `SweepTail` (`Release`/`Roots`). Every unit of bound-slot enumeration,
/// token retirement, Select, Snapshot, and Owners is charged against the
/// caller's per-call budget so `step` and allocation safepoints never bypass
/// their allowance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ClosePublishPhase {
    EnumerateTokens,
    RetireTokens,
    Select,
    Snapshot,
    Owners,
}

#[derive(Debug)]
pub(super) struct ClosePublish {
    phase: ClosePublishPhase,
    modes: MarkSnapshot,
    bound_cursor: u32,
    doomed: Vec<super::DoomedToken>,
    retire_index: usize,
    index: usize,
    dead: Vec<u32>,
    snapshot: Vec<SweepSlot>,
    owner: usize,
    owner_open: bool,
    owner_weak: bool,
    owner_weak_keys: bool,
    prev: Option<u32>,
    cursor: Option<u32>,
    marked_nodes: u32,
    pending_present: bool,
    settled_present: bool,
    late_nodes: u32,
}

impl ClosePublish {
    pub(super) fn start(modes: MarkSnapshot) -> Self {
        Self {
            phase: ClosePublishPhase::EnumerateTokens,
            modes,
            bound_cursor: 0,
            doomed: Vec::new(),
            retire_index: 0,
            index: 0,
            dead: Vec::new(),
            snapshot: Vec::new(),
            owner: 0,
            owner_open: false,
            owner_weak: false,
            owner_weak_keys: false,
            prev: None,
            cursor: None,
            marked_nodes: 0,
            pending_present: false,
            settled_present: false,
            late_nodes: 0,
        }
    }

    pub(super) fn phase(&self) -> ClosePublishPhase {
        self.phase
    }

    pub(super) fn mode_round(&self) -> u64 {
        self.modes.round
    }

    fn cycle_metatable(&self, heap: &LuaHeap, owner: usize) -> Option<(u32, u32)> {
        let slot = &heap.slots[owner];
        if slot.close_publish_mt_round == self.modes.round {
            slot.close_publish_mt
        } else {
            slot.metatable
        }
    }

    /// Records a slot allocated by the mutator while `ClosePublish` is parked.
    /// The slot is born marked (`Live { marked: true }`), so it is never
    /// condemned. If Select has already passed this index, it is counted in
    /// `late_nodes`; if Snapshot already built an entry for this index (e.g.
    /// free-list reuse), the snapshot entry is refreshed.
    pub(super) fn note_late_alloc(&mut self, slot: u32, kind: HandleKind, generation: u32) {
        let idx = slot as usize;
        let select_passed = match self.phase {
            ClosePublishPhase::EnumerateTokens | ClosePublishPhase::RetireTokens => false,
            ClosePublishPhase::Select => idx < self.index,
            ClosePublishPhase::Snapshot | ClosePublishPhase::Owners => true,
        };
        if select_passed {
            self.late_nodes = self.late_nodes.saturating_add(1);
        }
        if let Some(entry) = self.snapshot.get_mut(idx) {
            *entry = SweepSlot {
                marked: true,
                kind,
                generation,
                pending: false,
                settled: false,
                mode_generation: 0,
                mode_round: 0,
                mode_weak: WeakMode::default(),
            };
        }
    }

    /// Repairs the parked Owners edge cursor when the mutator unlinks an edge.
    pub(super) fn repair_cursor(
        &mut self,
        owner: u32,
        prev: Option<u32>,
        index: u32,
        next: Option<u32>,
    ) {
        if self.phase != ClosePublishPhase::Owners
            || !self.owner_open
            || self.owner != owner as usize
        {
            return;
        }
        if self.cursor == Some(index) {
            self.cursor = next;
        }
        if self.prev == Some(index) {
            self.prev = prev;
        }
    }

    /// Returns true when a weak table entry references an unmarked/finalized
    /// object that this already-committed ClosePublish cycle is clearing.
    /// Used by production reads so a mutator paused inside ClosePublish never
    /// resurrects a doomed weak entry or observes a closed token.
    pub(super) fn hides_dead_weak_entry(
        &self,
        heap: &LuaHeap,
        owner: TableRef,
        key: &EdgeKey,
        value: &EdgeValue,
    ) -> bool {
        let owner_slot = &heap.slots[owner.slot() as usize];
        if !matches!(owner_slot.state, SlotState::Live { marked: true }) {
            return true;
        }
        let mode = self.resolve_owner_mode_live(heap, owner.slot() as usize);
        if !mode.keys && !mode.values {
            return false;
        }
        if mode.keys {
            if let EdgeKey::Object {
                slot,
                generation,
                kind,
            } = key
            {
                let key_live = heap.slots.get(*slot as usize).is_some_and(|s| {
                    matches!(s.state, SlotState::Live { marked: true })
                        && s.kind == *kind
                        && s.generation == *generation
                });
                if !key_live {
                    return true;
                }
            }
        }
        let finalized_value = match value {
            EdgeValue::Userdata { slot, generation } => {
                heap.slots.get(*slot as usize).is_some_and(|s| {
                    s.kind == HandleKind::Userdata
                        && s.generation == *generation
                        && (s.pending_finalizer || s.finalizer_settled)
                })
            }
            _ => false,
        };
        if mode.keys && !mode.values && finalized_value {
            let hash_key = match key {
                EdgeKey::Utf8(_)
                | EdgeKey::Bytes(_)
                | EdgeKey::Bool(_)
                | EdgeKey::Object { .. } => true,
                EdgeKey::Field(field) => *field == LuaHeap::MODE_FIELD,
                EdgeKey::Number(bits) => {
                    let number = f64::from_bits(*bits);
                    number < 0.0 || number.fract() != 0.0 || number > LAST_POSSIBLE_ARRAY_INDEX
                }
            };
            if hash_key {
                return true;
            }
        }
        if mode.values {
            let val_dead = match value {
                EdgeValue::Scalar(_) => false,
                EdgeValue::Table { slot, generation } => {
                    !heap.slots.get(*slot as usize).is_some_and(|s| {
                        matches!(s.state, SlotState::Live { marked: true })
                            && s.kind == HandleKind::Table
                            && s.generation == *generation
                    })
                }
                EdgeValue::Closure { slot, generation } => {
                    !heap.slots.get(*slot as usize).is_some_and(|s| {
                        matches!(s.state, SlotState::Live { marked: true })
                            && s.kind == HandleKind::Closure
                            && s.generation == *generation
                    })
                }
                EdgeValue::Upvalue { slot, generation } => {
                    !heap.slots.get(*slot as usize).is_some_and(|s| {
                        matches!(s.state, SlotState::Live { marked: true })
                            && s.kind == HandleKind::Upvalue
                            && s.generation == *generation
                    })
                }
                EdgeValue::Userdata { slot, generation } => {
                    heap.slots.get(*slot as usize).is_none_or(|s| {
                        !matches!(s.state, SlotState::Live { marked: true })
                            || s.kind != HandleKind::Userdata
                            || s.generation != *generation
                            || s.pending_finalizer
                            || s.finalizer_settled
                    })
                }
            };
            if val_dead {
                return true;
            }
        }
        false
    }

    fn resolve_owner_mode_live(&self, heap: &LuaHeap, owner: usize) -> WeakMode {
        let Some((mt_slot, mt_gen)) = self.cycle_metatable(heap, owner) else {
            return WeakMode::default();
        };
        let Some(mt) = heap.slots.get(mt_slot as usize) else {
            return WeakMode::default();
        };
        if !matches!(mt.state, SlotState::Live { marked: true })
            || mt.kind != HandleKind::Table
            || mt.generation != mt_gen
        {
            return WeakMode::default();
        }
        if mt.mode_generation != mt_gen || mt.mode_round != self.modes.round {
            return WeakMode::default();
        }
        match self
            .modes
            .modes
            .as_ref()
            .and_then(|m| m.get(mt_slot as usize))
        {
            Some(mode) => *mode,
            None => mt.mode_weak,
        }
    }

    /// Advances bounded bound-slot enumeration by at most `*budget` units.
    pub(super) fn step_enumerate(&mut self, heap: &mut LuaHeap, budget: &mut u64) -> u64 {
        if self.phase != ClosePublishPhase::EnumerateTokens || *budget == 0 {
            return 0;
        }
        let mut spent = 0u64;
        let mut exhausted = true;
        let start = self.bound_cursor;
        for &index in heap.bound_slots.range(start..) {
            if *budget == 0 {
                exhausted = false;
                break;
            }
            self.bound_cursor = index.saturating_add(1);
            heap.scan.node_slot_visits += 1;
            *budget -= 1;
            spent += 1;
            let slot = &heap.slots[index as usize];
            if let SlotState::Live { marked: false } = slot.state
                && let Some(raw) = slot.token
            {
                self.doomed.push(super::DoomedToken {
                    raw,
                    slot: index,
                    generation: slot.generation,
                    kind: slot.kind,
                });
                heap.scan.scratch.pending_close_pushed += 1;
            }
        }
        if exhausted {
            self.phase = if self.doomed.is_empty() {
                ClosePublishPhase::Select
            } else {
                ClosePublishPhase::RetireTokens
            };
        }
        spent
    }

    /// Peeks the next doomed token to retire during `RetireTokens`.
    pub(super) fn peek_doomed(&mut self) -> Option<super::DoomedToken> {
        if self.phase != ClosePublishPhase::RetireTokens {
            return None;
        }
        if let Some(&token) = self.doomed.get(self.retire_index) {
            Some(token)
        } else {
            self.doomed.clear();
            self.retire_index = 0;
            self.phase = ClosePublishPhase::Select;
            None
        }
    }

    /// Advances past the just-retired doomed token.
    pub(super) fn advance_doomed(&mut self) {
        if self.phase == ClosePublishPhase::RetireTokens && self.retire_index < self.doomed.len() {
            self.retire_index += 1;
            if self.retire_index >= self.doomed.len() {
                self.doomed.clear();
                self.retire_index = 0;
                self.phase = ClosePublishPhase::Select;
            }
        }
    }

    /// Advances Select / Snapshot / Owners by at most `*budget` units.
    /// Returns `Some(SweepTail)` once weak publication completes.
    pub(super) fn step_sweep(
        &mut self,
        heap: &mut LuaHeap,
        budget: &mut u64,
    ) -> (u64, Option<SweepTail>) {
        let mut spent = 0u64;
        while *budget > 0 {
            match self.phase {
                ClosePublishPhase::EnumerateTokens | ClosePublishPhase::RetireTokens => break,
                ClosePublishPhase::Select => {
                    if self.index >= heap.slots.len() {
                        self.index = 0;
                        if self.dead.is_empty() && !self.pending_present && !self.settled_present {
                            let tail = SweepTail {
                                phase: TailPhase::Roots,
                                origin: TailOrigin::Ordinary,
                                index: 0,
                                dead: Vec::new(),
                                marked_nodes: self.marked_nodes,
                                live_roots: 0,
                                late_nodes: self.late_nodes,
                            };
                            return (spent, Some(tail));
                        }
                        self.phase = ClosePublishPhase::Snapshot;
                        continue;
                    }
                    let idx = self.index;
                    self.index += 1;
                    heap.scan.node_slot_visits += 1;
                    *budget -= 1;
                    spent += 1;
                    let slot = &heap.slots[idx];
                    match slot.state {
                        SlotState::Live { marked: false } => {
                            debug_assert!(slot.token.is_none());
                            self.dead.push(idx as u32);
                            heap.scan.scratch.dead_slots_pushed += 1;
                        }
                        SlotState::Live { marked: true } => {
                            self.marked_nodes += 1;
                            if slot.pending_finalizer {
                                self.pending_present = true;
                            }
                            if slot.finalizer_settled {
                                self.settled_present = true;
                            }
                        }
                        SlotState::Free | SlotState::Retired => {}
                    }
                }
                ClosePublishPhase::Snapshot => {
                    if self.index >= heap.slots.len() {
                        self.index = 0;
                        self.owner = 0;
                        self.owner_open = false;
                        self.cursor = None;
                        self.phase = ClosePublishPhase::Owners;
                        continue;
                    }
                    let idx = self.index;
                    self.index += 1;
                    let slot = &heap.slots[idx];
                    let mode_weak = if slot.mode_generation == slot.generation
                        && slot.mode_round == self.modes.round
                    {
                        match self.modes.modes.as_ref().and_then(|m| m.get(idx)) {
                            Some(mode) => *mode,
                            None => slot.mode_weak,
                        }
                    } else {
                        WeakMode::default()
                    };
                    self.snapshot.push(SweepSlot {
                        marked: matches!(slot.state, SlotState::Live { marked: true }),
                        kind: slot.kind,
                        generation: slot.generation,
                        pending: slot.pending_finalizer,
                        settled: slot.finalizer_settled,
                        mode_generation: slot.mode_generation,
                        mode_round: slot.mode_round,
                        mode_weak,
                    });
                    heap.scan.node_slot_visits += 1;
                    heap.scan.scratch.sweep_bitmap_inited += 1;
                    *budget -= 1;
                    spent += 1;
                }
                ClosePublishPhase::Owners => {
                    if let Some(edge_index) = self.cursor {
                        let owner = self.owner as u32;
                        let next = heap.edge_slots[edge_index as usize].next;
                        let action = self.decide_edge(heap, owner, edge_index);
                        match action {
                            SweepAction::Keep => self.prev = Some(edge_index),
                            SweepAction::Gap => {
                                heap.rewrite_gap(edge_index);
                                self.prev = Some(edge_index);
                            }
                            SweepAction::Drop => heap.unlink_at(owner, self.prev, edge_index),
                        }
                        self.cursor = next;
                        heap.scan.sweep_edge_checks += 1;
                        *budget -= 1;
                        spent += 1;
                    } else if self.owner_open {
                        self.owner_open = false;
                        self.owner += 1;
                    } else if self.owner >= heap.slots.len() {
                        let tail = SweepTail {
                            phase: TailPhase::Release,
                            origin: TailOrigin::Ordinary,
                            index: 0,
                            dead: std::mem::take(&mut self.dead),
                            marked_nodes: self.marked_nodes,
                            live_roots: 0,
                            late_nodes: self.late_nodes,
                        };
                        return (spent, Some(tail));
                    } else {
                        let owner = self.owner;
                        heap.scan.owner_head_checks += 1;
                        let mode = self.owner_mode(heap, owner);
                        self.owner_weak = mode.values;
                        self.owner_weak_keys = mode.keys;
                        self.prev = None;
                        self.cursor = heap.slots[owner].edge_head;
                        self.owner_open = true;
                        *budget -= 1;
                        spent += 1;
                    }
                }
            }
        }
        (spent, None)
    }

    fn is_marked(&self, heap: &LuaHeap, slot: u32) -> bool {
        if let Some(found) = self.snapshot.get(slot as usize) {
            found.marked
        } else {
            heap.slots
                .get(slot as usize)
                .is_some_and(|s| matches!(s.state, SlotState::Live { marked: true }))
        }
    }

    fn typed(&self, heap: &LuaHeap, slot: u32, generation: u32, kind: HandleKind) -> bool {
        if let Some(found) = self.snapshot.get(slot as usize) {
            found.marked && found.kind == kind && found.generation == generation
        } else {
            heap.slots.get(slot as usize).is_some_and(|s| {
                matches!(s.state, SlotState::Live { marked: true })
                    && s.kind == kind
                    && s.generation == generation
            })
        }
    }

    fn pending(&self, slot: u32, generation: u32) -> bool {
        self.snapshot.get(slot as usize).is_some_and(|found| {
            found.pending && found.kind == HandleKind::Userdata && found.generation == generation
        })
    }

    fn settled(&self, slot: u32, generation: u32) -> bool {
        self.snapshot.get(slot as usize).is_some_and(|found| {
            found.settled && found.kind == HandleKind::Userdata && found.generation == generation
        })
    }

    fn owner_mode(&self, heap: &LuaHeap, owner: usize) -> WeakMode {
        let Some(found) = self.snapshot.get(owner) else {
            return WeakMode::default();
        };
        if !found.marked || found.kind != HandleKind::Table {
            return WeakMode::default();
        }
        let Some((mt_slot, mt_gen)) = self.cycle_metatable(heap, owner) else {
            return WeakMode::default();
        };
        let Some(mt) = self.snapshot.get(mt_slot as usize) else {
            return WeakMode::default();
        };
        if !mt.marked || mt.kind != HandleKind::Table || mt.generation != mt_gen {
            return WeakMode::default();
        }
        if mt.mode_generation != mt_gen || mt.mode_round != self.modes.round {
            return WeakMode::default();
        }
        mt.mode_weak
    }

    fn decide_edge(&self, heap: &LuaHeap, owner: u32, index: u32) -> SweepAction {
        let edge = heap.edge_slots[index as usize]
            .edge
            .as_ref()
            .expect("owner chain holds an occupied record");
        let owner_marked = self.is_marked(heap, owner);
        let weak_values = self.owner_weak;
        let weak_keys = self.owner_weak_keys;
        let value_dead = match &edge.value {
            EdgeValue::Scalar(_) => false,
            EdgeValue::Table { slot, .. } => !self.is_marked(heap, *slot),
            EdgeValue::Closure { slot, generation } => {
                !self.typed(heap, *slot, *generation, HandleKind::Closure)
            }
            EdgeValue::Upvalue { slot, generation } => {
                !self.typed(heap, *slot, *generation, HandleKind::Upvalue)
            }
            EdgeValue::Userdata { slot, generation } => {
                !self.typed(heap, *slot, *generation, HandleKind::Userdata)
                    || self.pending(*slot, *generation)
                    || self.settled(*slot, *generation)
            }
        };
        let hash_key = match &edge.key {
            EdgeKey::Utf8(_) | EdgeKey::Bytes(_) | EdgeKey::Bool(_) | EdgeKey::Object { .. } => {
                true
            }
            EdgeKey::Field(field) => *field == LuaHeap::MODE_FIELD,
            EdgeKey::Number(bits) => {
                let number = f64::from_bits(*bits);
                number < 0.0 || number.fract() != 0.0 || number > LAST_POSSIBLE_ARRAY_INDEX
            }
        };
        let finalized_value = match &edge.value {
            EdgeValue::Userdata { slot, generation } => {
                self.pending(*slot, *generation) || self.settled(*slot, *generation)
            }
            EdgeValue::Table { .. }
            | EdgeValue::Closure { .. }
            | EdgeValue::Upvalue { .. }
            | EdgeValue::Scalar(_) => false,
        };
        let k_hash_finalized =
            owner_marked && weak_keys && !weak_values && hash_key && finalized_value;
        let clear_value = (weak_values && value_dead) || k_hash_finalized;
        let guest_cursor = !matches!(
            edge.key,
            EdgeKey::Object {
                kind: HandleKind::Userdata,
                ..
            }
        );
        let make_gap = owner_marked && clear_value && guest_cursor;
        let value_ok = make_gap
            || match &edge.value {
                EdgeValue::Table { slot, .. } => self.is_marked(heap, *slot),
                EdgeValue::Scalar(_) => true,
                EdgeValue::Closure { slot, generation } => {
                    self.typed(heap, *slot, *generation, HandleKind::Closure)
                }
                EdgeValue::Upvalue { slot, generation } => {
                    self.typed(heap, *slot, *generation, HandleKind::Upvalue)
                }
                EdgeValue::Userdata { slot, generation } => {
                    self.typed(heap, *slot, *generation, HandleKind::Userdata)
                        && !(weak_values
                            && (self.pending(*slot, *generation)
                                || self.settled(*slot, *generation)))
                        && !k_hash_finalized
                }
            };
        let key_ok = match &edge.key {
            EdgeKey::Field(_)
            | EdgeKey::Utf8(_)
            | EdgeKey::Bytes(_)
            | EdgeKey::Bool(_)
            | EdgeKey::Number(_) => true,
            EdgeKey::Object {
                slot,
                generation,
                kind,
            } if make_gap || edge.value.is_cursor_gap() => {
                self.typed(heap, *slot, *generation, *kind)
            }
            EdgeKey::Object { slot, .. } => self.is_marked(heap, *slot),
        };
        let keep = owner_marked && value_ok && key_ok;
        if !keep {
            SweepAction::Drop
        } else if make_gap && !edge.value.is_cursor_gap() {
            SweepAction::Gap
        } else {
            SweepAction::Keep
        }
    }
}

#[cfg(test)]
#[path = "../../../../../tests/luajit_heap_runtime/weak_publish.rs"]
mod weak_publish;
