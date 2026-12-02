# Ordinary field writes on tables issued over a parked sweep tail

**Base:** `7a073cb`. This extends the ordinary field writers, not the existing first numeric initializer entry.

## Admission

The production `lua_internal::set_edge` dispatches named and numeric writes to the heap's scalar, table-value, and clear methods. The first numeric initializer path for a Float at key `1.0` over a parked tail is reserved for marked receivers; a late receiver uses the ordinary numeric scalar writer even if its edge chain is already nonempty. For a table key the dispatcher uses the object-key methods, which store the issued identity. The ordinary methods validate live handles and their existing key/value classes. Inserts and replacements join at `write_edge`; deletion by nil joins at `clear_edge`. Both use the same parked-tail admission check before lookup or mutation.

- With no parked tail, the usual writers and marking barriers are unchanged.
- During an ordinary Release tail, the receiver must already have its published table carrier, be unmarked, and be absent from the unreleased dead suffix. That distinguishes a table issued after publication from a still-live slot selected for release. The suffix can be searched by slot index because selection records those indices in order; a new generation at a reused slot belongs to the released prefix, not the suffix.
- The admitted key forms are Lua names, numbers, and issued table identities; their value forms remain those the production dispatcher already supports. An incoming table key or table value may be marked or newly issued, but must not be condemned. A refused write leaves the graph unchanged and reports `lua sweep is still pending`.
- Ordinary field writers still refuse marked receivers, Roots-phase writes, and private finalizer tails. The narrower published operations on marked receivers and the first numeric initializer retain their existing rules.

## Record and collection behavior

- Commits use the ordinary lookup, replacement, link, unlink, and accounting paths. An insertion updates edge count, payload, occupancy, and the peak; replacement and deletion retain the ordinary accounting. At capacity, a parked insertion refuses without reclaiming a cursor gap from the published graph.
- No write advances the tail, publishes weak clears, marks a node, or changes the root frame. The late receiver and its admitted table operands survive the parked cycle. A fresh root packet then controls their liveness through the ordinary edges. An unrooted receiver goes through owner drop, which empties its edge chain before slot release.

## Acceptance

- `late_table_string_key_write_survives_a_parked_tail`: inserts and replaces a string-keyed number, writes and removes a boolean, and writes a string under a numeric key. Checks accounting, tail state, and the fields after finishing the old cycle.
- `late_table_table_value_and_table_key_writes_survive_a_parked_tail`: writes table values under named, numeric, and table keys; the table-key edge survives the old tail and keeps both identities in a fresh collection only when its owner is rooted.
- `late_table_writes_still_refuse_a_condemned_target`: covers the ordinary dispatch arms on a condemned receiver, condemned incoming table keys and values, and a newly issued receiver after Release has transitioned to Roots.
- `late_table_number_scalar_after_an_existing_edge`: inserts `t.x` and then `t[1.0]` on the same late table without moving the tail; both fields survive its completion.
- `late_table_marked_receiver_keeps_the_narrow_path`: a marked survivor accepts the first Float at key `1.0` and refuses a second write to that now nonempty chain.
- `late_table_table_key_delete_succeeds`: clearing a present table key returns occupancy to its prior value without moving the tail.
- `late_table_full_quota_with_gap_admits`: a late receiver can replace an existing entry at capacity, but a new entry is refused without reclaiming the weak cursor gap.
- Frozen regressions: `scheduler_safepoint_table_allocation_survives_a_parked_tail` and `scheduler_collect_finishes_a_parked_tail_then_runs_fresh`.
