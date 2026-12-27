//! Pausable pending-close enumeration after a finished mark.
//!
//! `start` keeps the original all-slot walk for private and full calls: a
//! pulse spends one scan unit before it checks one slot. The production close
//! window instead calls `drain_bound`, which makes one ascending pass over the
//! heap's private bound-slot index, so a capacity slot with no host token is
//! not read and costs no scan unit. Both walks still append only a live,
//! unmarked slot with a token, in ascending slot index order.
//!
//! Budget 0 checks nothing and appends nothing. Each candidate keeps the slot
//! kind so the host collector closes the concrete typed resource that owns the
//! raw handle. `Vec` growth above that append is not a scan unit and is not a
//! wall-clock bound.
//!
//! `finish` is the only handoff. It returns the tokens and the original mark
//! snapshot, and it refuses an unfinished scan. Drop does not sweep and does
//! not close. This session does not mark again and is not a guest pause.

use super::{DoomedMark, DoomedToken, LuaHeap, MarkSnapshot, ScanMeter, Slot, SlotState};

pub(super) struct PendingCloseSession<'a> {
    heap: &'a mut LuaHeap,
    modes: MarkSnapshot,
    tokens: Vec<DoomedToken>,
    index: usize,
    cursor: u32,
    done: bool,
    pulse_pushed: u64,
}

pub(super) struct PendingCloseView {
    pub(super) finished: bool,
    pub(super) meter: ScanMeter,
    pub(super) spent: u64,
    pub(super) pushed: u64,
    pub(super) cursor: u32,
}

impl<'a> PendingCloseSession<'a> {
    /// Starts a session over an already built snapshot mark. This does not
    /// walk slots and does not mark again: `pulse`/`drain` run the all-slot
    /// walk and `drain_bound` runs the production bound-slot pass.
    pub(super) fn start(heap: &'a mut LuaHeap, modes: MarkSnapshot) -> Self {
        Self {
            heap,
            modes,
            tokens: Vec::new(),
            index: 0,
            cursor: 0,
            done: false,
            pulse_pushed: 0,
        }
    }

    /// The production close window: one synchronous ascending pass over the
    /// heap's private `bound_slots` index.
    ///
    /// The shared heap is split into an immutable `slots`/`bound_slots`
    /// borrow and a mutable `scan` borrow, so a single
    /// `for &index in bound_slots.iter()` walks the set in order once instead
    /// of seeking one successor per slot. No index snapshot and no
    /// per-bound-slot copy is built; only the appended `DoomedToken`s reach
    /// `finish`. The set cannot change during this synchronous drain because
    /// no token is bound or cleared until the caller closes the returned
    /// list.
    pub(super) fn drain_bound(&mut self) {
        if self.done {
            return;
        }
        let heap = &mut *self.heap;
        let tokens = &mut self.tokens;
        let LuaHeap {
            slots,
            bound_slots,
            scan,
            ..
        } = heap;
        for &index in bound_slots.iter() {
            self.cursor = index.saturating_add(1);
            scan.node_slot_visits += 1;
            if let Some(token) = candidate_token(&slots[index as usize], index as usize) {
                tokens.push(token);
                scan.scratch.pending_close_pushed += 1;
                self.pulse_pushed += 1;
            }
        }
        self.done = true;
    }

    pub(super) fn meter(&self) -> ScanMeter {
        self.heap.scan
    }

    pub(super) fn pulse(&mut self, budget: u64) -> PendingCloseView {
        if budget == 0 || self.done {
            return self.view(0, 0);
        }
        self.pulse_pushed = 0;
        let mut left = budget;
        let mut spent = 0u64;
        while left > 0 && !self.done {
            if self.step_all() {
                left -= 1;
                spent += 1;
            }
        }
        self.view(spent, self.pulse_pushed)
    }

    pub(super) fn drain(&mut self) {
        while !self.done {
            self.pulse(64);
        }
    }

    /// Tokens and the original snapshot. An unfinished scan does not return.
    pub(super) fn finish(self) -> DoomedMark {
        assert!(self.done, "pending close is not finished");
        DoomedMark {
            tokens: self.tokens,
            modes: self.modes,
        }
    }

    fn step_all(&mut self) -> bool {
        if self.index >= self.heap.slots.len() {
            self.done = true;
            return false;
        }
        let index = self.index;
        self.index += 1;
        self.cursor = index as u32 + 1;
        self.heap.scan.node_slot_visits += 1;
        self.push_candidate(index);
        if self.index >= self.heap.slots.len() {
            self.done = true;
        }
        true
    }

    fn push_candidate(&mut self, index: usize) {
        let slot = &self.heap.slots[index];
        if let Some(token) = candidate_token(slot, index) {
            self.tokens.push(token);
            self.heap.scan.scratch.pending_close_pushed += 1;
            self.pulse_pushed += 1;
        }
    }

    fn view(&self, spent: u64, pushed: u64) -> PendingCloseView {
        PendingCloseView {
            finished: self.done,
            meter: self.heap.scan,
            spent,
            pushed,
            cursor: self.cursor,
        }
    }
}

/// The shared candidate rule for both walks: a live, unmarked slot that still
/// stores a host token. The slot keeps its kind and generation so the host
/// collector closes the concrete typed resource.
fn candidate_token(slot: &Slot, index: usize) -> Option<DoomedToken> {
    if let SlotState::Live { marked: false } = slot.state
        && let Some(raw) = slot.token
    {
        Some(DoomedToken {
            raw,
            slot: index as u32,
            generation: slot.generation,
            kind: slot.kind,
        })
    } else {
        None
    }
}
