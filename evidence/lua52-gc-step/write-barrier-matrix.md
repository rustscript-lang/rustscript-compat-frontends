# Table writes during a saved Lua mark

Baseline: `972a734`. Scope: a discovered table whose outgoing chain has already been scanned, with ordinary mark work still parked in Gray or ModeLate. The Roots phase uses the same barriers but a processed table chain is not yet possible there. A published sweep tail is a separate admission boundary; none of its rules change here.

The heap tests install fixed roots in the production owner and pulse to a known sentinel cursor after the receiver. Incoming endpoints have no fixed roots unless the test explicitly exercises root publication. Tests finish the **same** collection and check target generations and, where applicable, their descendants. The weak-gap setup uses real weak publication in a preceding collection. Refusal tests compare existing data or queue state and the parked mark cursor.

Test names below are in `production_host_owner`. Prefix abbreviated `barrier_matrix_` entries with that prefix when selecting them. “Missing” in the baseline column means the write returned success but a required endpoint was reclaimed in that round. “Covered” includes weak-side non-retention; “Refused” is intentional.

| Shape | Heap entry | Current disposition | Test (suffix unless shown in full) | `972a734` result |
| --- | --- | --- | --- | --- |
| Internal field insertion, table value | `set_edge` | Covered: value | `field_insert` | Missing: table reclaimed |
| Internal field live overwrite, table value | `set_edge` | Covered: value | `field_replace` | Pass |
| Internal field delete then insert | `set_field_scalar(nil)` → `set_edge` | Covered: insertion shades value | `field_reinsert` | Missing: table reclaimed |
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
| Table identity key delete then insert | `clear_object_edge` → `set_object_edge` | Covered: key and value | `object_reinsert` | Pass |
| Table identity key weak-value gap refill | `set_object_edge` | Covered: key and value | `object_refill` | Missing: key reclaimed, despite marking the value |
| Table identity key weak-value gap refill, scalar value | `set_object_scalar` | Covered: key only | `object_refill_scalar` | Missing: key reclaimed |
| Table identity key insertion, scalar value | `set_object_scalar` | Covered: key only | `object_scalar` | Pass |
| Closure identity key insertion, table value | `set_closure_key_edge` | Covered: key and value | `closure_key_insert` | Missing: table reclaimed |
| Closure identity key live overwrite | `set_closure_key_edge` | Covered: value; key unchanged | `closure_key_replace` | Missing: table reclaimed |
| Closure identity key delete then insert | `clear_closure_key` → `set_closure_key_edge` | Covered: key and value | `closure_key_reinsert` | Missing: table reclaimed |
| Closure identity key insertion, scalar value | `set_closure_key_scalar` | Covered: key only | `closure_key_scalar` | Missing: closure reclaimed |
| Closure identity key insertion, unresolved strong mode | `set_closure_key_edge` | Covered: replay key and value | `late_closure_key_strong` | Missing: closure reclaimed |
| Closure identity key insertion, unresolved `v` | `set_closure_key_edge` | Covered: replay key only | `late_closure_key_weak_value` | Missing: closure reclaimed |
| Closure identity key insertion, unresolved `k` | `set_closure_key_edge` | Covered: replay value only | `late_closure_key_weak_key` | Missing: value reclaimed |
| Closure identity key insertion, unresolved `kv` | `set_closure_key_edge` | Covered: neither side shades | `late_closure_key_weak_both` | Pass: both reclaimed |
| `__mode` insertion, table value | `set_named_edge` | Covered: value | `parked_mark_mode_table_insert_keeps_target_alive` (full name) | Pass |
| `__mode` live overwrite, table value | `set_named_edge` | Covered: value | `parked_mark_mode_table_replacement_keeps_target_alive` (full name) | Pass |
| `__mode` unlink and direct field reinsertion | `set_field_scalar(nil)` → `set_edge` | Covered: insertion shades value | `mode_field_reinsert` | Pass |
| `__mode` weak-value gap refill | `set_named_edge` | Covered: value | `mode_field_refill` | Pass |
| Private closure value insertion | `set_closure_edge` | Covered: closure, traversal reaches its cell and graph | `private_closure_insert` | Missing: cell reachable through new closure reclaimed |
| Private closure value overwrite | `set_closure_edge` | Covered: closure, traversal reaches its cell and graph | `private_closure_replace` | Missing: cell reachable through new closure reclaimed |
| Private cell insertion | `set_cell_edge` | Covered: cell, traversal reaches its graph | `private_cell_insert` | Missing: cell reclaimed |
| Private cell overwrite | `set_cell_edge` | Covered: cell, traversal reaches its graph | `private_cell_replace` | Missing: cell reclaimed |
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

Deletion of an ordinary edge adds no reference: it repairs the saved ordinary/rescan cursor, and unlinks any deferred work before the record can be reused. A scalar under a non-object key adds no reference either; an overwrite still cancels the superseded deferred value. A closure or userdata identity key is not a guest cursor, so weak publication drops those entries rather than producing refillable gaps. `enter_roots` reserves empty slots; `clear_root` and `leave_roots` only remove roots. None of those operations insert a strong reference.

The repair derives candidates from the key/value records after existing validation and capacity checks. The already-known mode is applied immediately; an unresolved mode keeps a single deferred edge record. Replay recovers the endpoint kind from that same record and checks the queued identity. No mode rule, setter admission, sweep tail path or guest dispatch surface changes.

Baseline regression run: the 48 `production_host_owner::barrier_matrix_` tests ran against the original heap with 32 passing and 16 failing at the liveness assertions above. The two existing `parked_mark_mode_table_` controls also passed on the original heap. With the repair, all 50 matrix cases pass individually with `--exact`, and the complete `production_host_owner::` group passes (118 tests). The three existing `gray_object_gap_` tests pass as well, including the controls that require a refill not to follow a separately marked key.
