# Automatic pulse continues a parked tail

**Execution base:** `55a160a` (integration head). The design was drafted at `e92d5b8`; the execution base also contains the parked-tail allocation and collection regressions, and the finalizer threshold bracket. Preserve the existing `scheduler_due` gate, including automatic suppression while a finalizer callback bracket is open. Ordinary and private finalizer tails remain distinct.

**Integrated contract:** See [safepoint table admission](production-safepoint-table-over-tail.md) for the common allocation and first-write rules. The two slices share the nine exact selectors in `argv-merge.json`. No Core, Cargo, catalog, planner, or emitter change.

The scheduler's automatic check runs only at the sealed allocation point. At the base it refused whenever a published tail existed, so a low-`stepmul` step could park a tail until an explicit `step` or `collect`. The integrated pulse can continue an ordinary tail within its own budget, as it can advance a mark when no tail exists.

## Why this is safe where batch resumption was not

A parked tail needs no roots. The cycle has already marked, already published its weak decisions and already fixed the set of slots it will release. Continuing it only advances a cursor: it opens no root frame, marks nothing and takes no new roots. A marking batch needs roots from the call that resumes it, which is the problem that kept the hand-off design open; a tail does not.

Release walks fixed dead indices and calls `release_slot` without checking generation. Every dead index was live at publication. A free-list index that also appears in the dead list is in the released prefix; the free list and the unreleased suffix are disjoint. Newly grown slots are outside the list altogether. The safepoint accounts for the result before making a pulse decision.

## Behaviour

- **Safepoint with a parked tail.** Admit the result over an ordinary tail whether due or not; refuse private finalizer tails before allocation. A due pulse continues only that ordinary tail with one `10*stepmul` visit allowance (unlimited for `stepmul == 0`). It opens no frame, takes no root packet and marks nothing. If the allowance runs out mid-walk, the cursor is stored back, the scheduler record is unchanged and the trigger stays armed; a later allocation continues only if due.
- **Pulse that finishes the tail.** The tail completes, the counter gains one, the record settles from that cycle's `estimate`, and no new cycle starts inside the pulse.
- **No tail, no batch.** Unchanged: the pulse advances a marking cycle, and when marking finishes without room for the close interval it decides and discards, as today.
- **A committed marking batch.** Still skipped, as today: a batch needs a root packet this pulse does not have.
- **Source `step` and `collect`.** Unchanged: a step over a tail continues it, and a collect finishes it and then runs its own.

## Acceptance

- `scheduler_auto_pulse_continues_a_parked_tail` — a tail is parked by a low-budget step; at a raised budget a sealed allocation's pulse advances it, and repeated pulses finish it: the counter rises by one, the record settles, the tail is gone, and the pulse that finished it started no new cycle.
- `scheduler_auto_pulse_keeps_its_result_table_over_a_parked_tail` — the table the pulse's own safepoint allocated is still live and its handle valid after the pulse; the weak orphan fixed in the parked cycle's publication is released exactly once.
- `scheduler_auto_pulse_budget_stops_mid_tail` — with an allowance too small for the whole walk, the tail stays parked with its cursor advanced, the counter and record are unchanged, and the following allocation's pulse continues from there.
- `scheduler_safepoint_tail_admission_does_not_mark_or_root` — below-threshold allocations leave the cursor unchanged. Allocation growth crosses a fixed threshold and resumes the tail without any new mark, frame, or accepted roots.
- Regressions: the automatic-pulse skip over a committed batch, the parked-tail collect, the late allocation over a parked tail and the source-step tail continuation stay green.
