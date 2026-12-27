# Table writes during a saved Lua mark

Baseline: `972a734`. Scope: a discovered table whose outgoing chain has already been scanned, with ordinary mark work still parked in Gray or ModeLate. The Roots phase uses the same barriers but a processed table chain is not yet possible there. A published sweep tail is a separate admission boundary; none of its rules change here.

The heap tests install fixed roots in the production owner and pulse to a known sentinel cursor after the receiver. Incoming endpoints have no fixed roots unless the test explicitly exercises root publication. Tests finish the **same** collection and check target generations and, where applicable, their descendants. The weak-gap setup uses real weak publication in a preceding collection. Refusal tests compare existing data or queue state and the parked mark cursor.

Test names below are in `production_host_owner`. Prefix abbreviated `barrier_matrix_` entries with that prefix when selecting them. “Missing” in the baseline column means the write returned success but a required endpoint was reclaimed in that round. “Covered” includes weak-side non-retention; “Refused” is intentional.

| Shape | Heap entry | Current disposition | Test (suffix unless shown in full) | `972a734` result |
| --- | --- | --- | --- | --- |
| Internal field insertion, table value | `set_edge` | Covered: value | `field_insert` | Missing: table reclaimed |
| Internal field live overwrite, table value | `set_edge` | Covered: value | `field_replace` | Pass |
| Internal field delete then insert | `set_field_scalar(nil)` → `set_edge` | Covered: insertion shades value | `field_reinsert` | Missing: table reclaimed |
| Internal `Field(41)` after weak-value publication | `set_edge` | No refillable gap: publication drops the non-guest record; the subsequent insertion shades the value | `field_insert_after_weak_drop` | Missing: table reclaimed after insertion |
| Private cell field ID overwritten with a table through the general setter | `set_edge` | Covered: value | `reserved_cell_field_table_replace` | Missing: table reclaimed |
| Named field insertion, table value | `set_named_edge` | Covered: value | `utf8_insert` | Pass |
| Named field live overwrite | `set_named_edge` | Covered: value | `utf8_replace` | Pass |
| Named field delete then insert | `set_named_scalar(nil)` → `set_named_edge` | Covered: insertion shades value | `utf8_reinsert` | Pass |
| Named weak-value gap refill | `set_named_edge` | Covered: value | `utf8_refill` | Pass |
| Numeric field insertion, table value | `set_number_edge` | Covered: value | `number_insert` | Pass |
| Numeric field live overwrite | `set_number_edge` | Covered: value | `number_replace` | Pass |
| Numeric field delete then insert | `clear_number_edge` → `set_number_edge` | Covered: insertion shades value | `number_reinsert` | Pass |
| Numeric weak-value gap refill | `set_number_edge` | Covered: value | `number_refill` | Pass |
| Table identity key insertion, table value | `set_object_edge` | Covered: key and value | `object_insert` | Pass |
| Table identity key live overwrite | `set_object_edge` | Covered: value; key unchanged | `object_replace` | Pass |
| Table identity key delete then insert, old key already marked | `clear_object_edge` → `set_object_edge` | Covered: new value; the ordinary scan already marked the key | `object_reinsert` | Pass |
| Table identity key delete then insert, old key still white | `clear_object_edge` → `set_metatable(None)` → `set_object_edge` | Covered: key and value are shaded before the owner rescan; the old record was scanned under `k` | `object_reinsert_white_key` | Pass |
| Table identity key insertion, known `k` | `set_object_edge` | Covered: value only; the key stays white and is reclaimed | `known_weak_object_key` | Pass |
| Table identity key weak-value gap refill | `set_object_edge` | Covered: key and value | `object_refill` | Missing: key reclaimed, despite marking the value |
| Table identity key weak-value gap refill, scalar value | `set_object_scalar` | Covered: key only | `object_refill_scalar` | Missing: key reclaimed |
| Table identity key insertion, scalar value | `set_object_scalar` | Covered: key only | `object_scalar` | Pass |
| Closure identity key insertion, table value | `set_closure_key_edge` | Covered: key and value | `closure_key_insert` | Missing: table reclaimed |
| Closure identity key live overwrite | `set_closure_key_edge` | Covered: value; key unchanged | `closure_key_replace` | Missing: table reclaimed |
| Closure identity key delete then insert, old key already marked | `clear_closure_key` → `set_closure_key_edge` | Covered: new value; the ordinary scan already marked the key | `closure_key_reinsert` | Missing: table reclaimed |
| Closure identity key insertion, scalar value | `set_closure_key_scalar` | Covered: key only | `closure_key_scalar` | Missing: closure reclaimed |
| Closure identity key after `kv` publication | `set_closure_key_edge` | Publication removes the record and both old endpoints are reclaimed; a new closure key inserts a fresh record and shades both endpoints under strong mode | `closure_key_insert_after_weak_key_and_value_drop` | See coverage-only follow-up |
| Surviving closure identity key after `v` publication | `set_closure_key_edge` | Publication frees the record even though the key survives; reusing the same key under strong mode inserts rather than refills and shades both endpoints | `closure_key_insert_after_weak_value_drop_with_live_key` | See coverage-only follow-up |
| Closure identity key insertion, unresolved strong mode | `set_closure_key_edge` | Covered: replay key and value | `late_closure_key_strong` | Missing: closure reclaimed |
| Closure identity key insertion, unresolved `v` | `set_closure_key_edge` | Covered: replay key only | `late_closure_key_weak_value` | Missing: closure reclaimed |
| Closure identity key insertion, unresolved `k` | `set_closure_key_edge` | Covered: replay value only | `late_closure_key_weak_key` | Missing: value reclaimed |
| Closure identity key insertion, unresolved `kv` | `set_closure_key_edge` | Covered: neither side shades | `late_closure_key_weak_both` | Pass: both reclaimed |
| `__mode` insertion, table value | `set_named_edge` | Covered: value | `parked_mark_mode_table_insert_keeps_target_alive` (full name) | Pass |
| `__mode` live overwrite, table value | `set_named_edge` | Covered: value | `parked_mark_mode_table_replacement_keeps_target_alive` (full name) | Pass |
| `__mode` unlink and direct field reinsertion | `set_field_scalar(nil)` → `set_edge` | Covered: insertion shades value | `mode_field_reinsert` | Pass |
| `__mode` weak-value gap refill | `set_named_edge` | Covered: value | `mode_field_refill` | Pass |
| Private closure value insertion, strong value side | `set_closure_edge` | Covered when values are strong: shades the closure, then traversal reaches its cell and graph | `private_closure_insert` | Missing: cell reachable through new closure reclaimed |
| Private closure value overwrite, strong value side | `set_closure_edge` | Covered when values are strong: shades the closure, then traversal reaches its cell and graph | `private_closure_replace` | Missing: cell reachable through new closure reclaimed |
| Private closure value insertion, known `v` | `set_closure_edge` | Covered under `v`: no shading; publication drops the record with no cursor gap and the graph is reclaimed | `private_closure_weak_value`, `private_edges_drop_at_weak_value_publication` | Pass for the original test; see coverage-only follow-up |
| Private cell insertion, strong value side | `set_cell_edge` | Covered when values are strong: shades the cell, then traversal reaches its graph | `private_cell_insert` | Missing: cell reclaimed |
| Private cell overwrite, strong value side | `set_cell_edge` | Covered when values are strong: shades the cell, then traversal reaches its graph | `private_cell_replace` | Missing: cell reclaimed |
| Private cell insertion, known `v` | `set_cell_edge` | Covered under `v`: no shading; publication drops the record with no cursor gap and the graph is reclaimed | `private_cell_weak_value`, `private_edges_drop_at_weak_value_publication` | Pass for the original test; see coverage-only follow-up |
| Switch one of two owners from a shared weak metatable to a strong one | `set_metatable` | Covered: strong metatable link and owner rescan; peer stays weak | `shared_metatable_switch_preserves_new_mode_and_edges` | Pass |
| Named closure value | `set_named_closure` | Refused: `MarkDenied` | `named_closure_refuses` | Pass: refused |
| Named userdata value | `set_named_userdata` | Refused: `MarkDenied` | `named_userdata_refuses` | Pass: refused |
| Numeric userdata value | `set_number_userdata` | Refused: `MarkDenied` | `numeric_userdata_refuses` | Pass: refused |
| Userdata identity key, scalar value | `set_userdata_key_scalar` | Refused: `MarkDenied` | `userdata_key_scalar_refuses` | Pass: refused |
| Userdata identity key, nil deletion | `set_userdata_key_scalar` | Refused: `MarkDenied` | `userdata_key_delete_refuses` | Pass: refused |
| Userdata identity key, userdata value | `set_userdata_key_userdata` | Refused: `MarkDenied` | `userdata_key_userdata_refuses` | Pass: refused |
| Userdata metatable link (adjacent non-table owner) | `set_userdata_metatable` | Refused: `MarkDenied` | `userdata_metatable_refuses` | Pass: refused |
| Fixed root store, table | `write_root` | Covered: table root | `table_root_write` | Pass |
| Fixed root store, closure | `write_closure_root` | Covered: closure root | `closure_root_write` | Pass |
| Fixed root store, upvalue | `write_upvalue_root` | Covered: upvalue root | `upvalue_root_write` | Pass |
| Fixed root store, userdata | `write_userdata_root` | Covered: userdata root | `userdata_root_write` | Pass |
| Selecting/publishing a new pending finalizer prefix | `collect_pending_finalizers` | Refused: `MarkActive`; existing pending root survives this cycle | `pending_select_refuses` | Pass: refused |
| Pending userdata handoff into a fixed root | `take_published_pending_finalizer` | Refused: `MarkActive`; queue and root unchanged | `pending_handoff_refuses` | Pass: refused |
| Typed pending action handoff into fixed roots | `take_published_pending_finalizer_action` | Refused: `MarkActive`; queue and root unchanged | `pending_action_handoff_refuses` | Pass: refused |
| Manual retirement of pending entry | `retire_pending_finalizer` | Refused: `MarkDenied`; queue unchanged | `pending_retire_refuses` | Pass: refused |

Deletion of an ordinary edge adds no reference: it repairs the saved ordinary/rescan cursor, and unlinks any deferred work before the record can be reused. A scalar under a non-object key adds no reference either; an overwrite still cancels the superseded deferred value. Weak publication drops a cleared entry whose key cannot be a guest cursor: a closure or userdata identity key, or any internal field other than `__mode`. `enter_roots` reserves empty slots; `clear_root` and `leave_roots` only remove roots. None of those operations insert a strong reference.

`set_upvalue_edge` is a test-only graph builder for closure owners, with no mark barrier. It has no production callers and must plant the link before the closure is discovered. The table-owner barrier does not cover a closure-to-cell mutation; table-to-cell links via `set_cell_edge` and writes to an already discovered cell are separate paths.

The repair derives candidates from the key/value records after existing validation and capacity checks. The already-known mode is applied immediately; an unresolved mode keeps a single deferred edge record. Replay recovers the endpoint kind from that same record and checks the queued identity. No mode rule, setter admission, sweep tail path or guest dispatch surface changes.

## Baseline evidence

To reproduce the original matrix, start from an isolated checkout of `972a734a866f853062cb7d71d594000131eb2418`. Overlay **only** the candidate test file using `git show 77f6334cf087d4d29fef0b4ce37b6f1d3cbfd3d2:tests/luajit_heap_runtime/production_host_owner.rs` as the bytes for `tests/luajit_heap_runtime/production_host_owner.rs` (overlay blob `ee9db2e6e9bfca9bc4fb2ebc80bc496bc32c61e3`, original blob `02b014e47c853a1eaf976c1e8e7d8ca1d7823e0f`). Leave the heap and locked Core pin at the baseline.

Run `cargo test --locked --offline --test luajit_heap_runtime_tests <filter>` with `production_host_owner::barrier_matrix_` (32 passed, 16 failed) and `production_host_owner::parked_mark_mode_table_` (2 passed). The four representative runs below substitute `production_host_owner::barrier_matrix_<suffix>` for `<filter>` and append `-- --exact`. Each ran one test.

| Exact suffix | Exit | First assertion/result |
| --- | --- | --- |
| `private_closure_insert` | 101 | `written cell was reclaimed`, at `production_host_owner.rs:2073:9` |
| `private_cell_insert` | 101 | `written cell was reclaimed`, at `production_host_owner.rs:2073:9` |
| `late_closure_key_strong` | 101 | `late replay must respect the key side` (`false` vs. `true`), at `production_host_owner.rs:2134:9` |
| `shared_metatable_switch_preserves_new_mode_and_edges` | 0 | Passed: one test, zero failures |

The existing workspace receipt at `evidence/lua52-production/receipts/red-barrier-matrix-972a734/receipt.json` (relative to the workspace root, outside this checkout) records the exact argv, toolchain, overlay identity, exit codes, assertions, and SHA-256 digests of the raw stdout/stderr files in that directory.

## Follow-up verification

Repeat the two baseline filters with the follow-up test file (overlay blob `c9cb2949da6a5d7bf9716fd9db91ffe67eadcb73`). The matrix filter ran 53 tests (36 passed, 17 failed; exit 101); the two mode controls passed (exit 0). The extra baseline failure is `field_insert_after_weak_drop`, at `reinserted field target was reclaimed`, after the weak publication and write both succeeded. The other four new cases passed on the baseline.

On the follow-up, the five new cases each pass with `--exact`. The 123-test `production_host_owner::` run includes all 55 matrix cases, and all 236 `parked_mark::` tests pass. `cargo test --locked --offline --test luajit_heap_runtime_tests -- --test-threads=1` passes all 1,046 tests. The filtered runs overlap with that full target and are not added to its total.

## Coverage-only weak publication follow-up

The three new cases each ran once with `cargo test --locked --offline --test luajit_heap_runtime_tests production_host_owner::barrier_matrix_<suffix> -- --exact` against `702a9ab719122a97dc41a6526ce84081269f42d2` plus the test-only overlay (blob `509dd720a02473888e8ff56b7feefa9d54ac39e1`). Production source and the locked Core dependency are unchanged. These are checks of existing behavior; the three cases were not part of the historical `972a734` run.

| Exact suffix | Baseline exit | Observation |
| --- | --- | --- |
| `closure_key_insert_after_weak_key_and_value_drop` | 0 | `kv` publication frees the record before release, then reclaims the old key and value. The subsequent strong insertion keeps the new key, value, and child alive. |
| `closure_key_insert_after_weak_value_drop_with_live_key` | 0 | `v` publication frees the record even though the key survives. An unrelated write reuses the freed slot; a write under the same closure identity allocates a new record and shades both endpoints. A nil read on its own would not distinguish these paths. |
| `private_edges_drop_at_weak_value_publication` | 0 | Neither write shades an endpoint under `v`. Both checked reads report missing records before release, while the closure and cell slots still exist; release then reclaims both and their descendants. |

With the pinned LuaJIT oracle (`96f7b297326e9fd454b7186c6858b2773f94a0dc`) required, the `production_host_owner::` run passed all 126 tests with `--test-threads=1`. The initial serial full-target run hit the runner timeout without a final summary. The full-target rerun with `--test-threads=4` exited 0: 1,049 passed, 0 failed, 0 ignored. The exact and owner runs are subsets of that total.
