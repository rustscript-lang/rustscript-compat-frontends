# Table allocation at a sealed safepoint over a parked tail

**Base:** `55a160a`. Integrated contract with [automatic tail continuation](production-auto-tail-continuation.md).

At the base, ordinary allocation already admitted a table over a parked sweep tail. The sealed `new_table_at_safepoint` entry went through `publish_table`, which first opened the sweep barrier and refused the same state. The integrated safepoint now shares the ordinary late-allocation transaction.

## Behaviour

- After validating the caller packet and reserving result room, the safepoint admits a table over an ordinary parked tail independently of whether a pulse is due: slot, carrier, token, then accounting.
- Admission alone opens no root frame, accepts no roots, does no marking, and leaves the tail cursor and scheduler record unchanged. Only a due pulse may advance the old tail, under one `10*stepmul` allowance (unlimited for `stepmul == 0`). Partial progress keeps the trigger armed; completion settles that cycle once and ends the pulse.
- Release calls `release_slot` by dead index without checking generation. Dead indices were live at publication. Among those indices, only the released prefix can appear on the free list; the unreleased suffix is disjoint from it, and newly grown slots are absent from the dead list. The validated packet is not handed to that tail and no result root is persisted. A fresh collection sees the table only under its own root rules.
- During ordinary Release, the first `1.0` → Float write on an issued, empty, metatable-free table is allowed only if the table is outside the unreleased dead suffix. This admits the unmarked late result without a new mark or root; an already-condemned table still refuses the write.
- A private finalizer tail keeps its refusal, as on the ordinary path.
- When the tail finishes, the next cycle treats the table by ordinary root rules.

## Acceptance

- `scheduler_safepoint_table_allocation_survives_a_parked_tail` — the issued result survives the parked cycle, and survives the next fresh collection only when that collection's packet includes it. Weak clears run once for the parked cycle.
- `scheduler_safepoint_tail_admission_does_not_mark_or_root` — sealed allocations increase the logical total from below a fixed threshold. The tail remains parked until a constructor crosses that threshold, then the due pulse completes the old cycle without marking, accepting roots, or opening a frame.
- `strict_source_first_write_over_a_parked_tail` — a source step parks Release, the sealed constructor issues an unmarked late table, and its first numeric write survives the parked cycle.
- `scheduler_safepoint_table_allocation_refuses_a_private_finalizer_tail` — the private handoff tail still refuses the allocation, with state unchanged and the handoff still usable.
- Regressions: ordinary late allocation, the parked-tail collect, and the committed-batch skip stay green.
