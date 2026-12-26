# ES5 first-class global object / `globalThis` — minimal frontend slice (rev 2)

Status: **design spike, revision 2.** Read-only with respect to `src/`, `tests/` and `Cargo.*`: the only
file this task touches is this one. Revision 2 answers a five-point review of revision 1 (§15 maps each
blocker to its fix) by *narrowing the slice*, not by adding prose. No new code, no new demand, no new
root.

| Tree | Identity | Cited as |
|---|---|---|
| Frontend | `worktrees/gobj-design-2-20261226` @ **a300501** (`subagent/es5-global-object-design-20261226`) | **FE** |
| Oracle | `mquickjs-reference/pinned-6d4d7eb6` — `mquickjs.c`, `mqjs_stdlib.c` (source present on this host) | **PIN** |
| Parser | `swc_ecma_parser-46.0.0` | **SWC** |

Markers: **[V]** read-verified in the tree at a300501; **[P]** read out of the pinned C source;
**[B]** measured with a probe binary; **[S]** certified by a test run recorded in this file; **[T]**
existing-suite baseline run recorded in §13.2.

**Revision-2 rule.** Every claim below either carries an anchor that was re-read at a300501 after the
review, or is marked as an open measurement. Revision 1 contained four anchors that were wrong or
unfalsifiable (the `delete` pin cite, the "fragment is never reachable" claim, the seeding order claim,
the request-cell claim). They are corrected in place and listed in §15, not silently dropped.

---

## 0. Verdict up front (corrected)

1. **The plan row's premise is stale.** `.hermes/plans/2026-10-16_084508-es5-frontend-only.md:202` and
   `:1253` say *"`globalThis` 实测 `unknown local`"*. At a300501 a demand-gated first-class `globalThis`
   object exists and runs: FE `prelude/intrinsics.rs:1735` (`global_this_root`), `:3392-3421` (a
   `KIND_OBJECT` allocation inside the intrinsic bootstrap, `proto = objects[0] = Object.prototype`,
   plus the self row), FE `reference.rs:3942-3956` (`global_this_object_value`), and two committed
   suites — `tests/javascript_es5_global_this_tests.rs` (9 tests) and
   `tests/javascript_es5_global_object_tests.rs` (25 tests). Measured **[B]** in rev 1 (§13 M1):
   `typeof globalThis === "object"`; a targeted baseline run at a300501 is in §13.2 **[T]**.
2. **Revision 1's `S1a` (a `demand_installed_globals` gate) is withdrawn.** It was not a widening, it
   was a *demand change*, and it breaks committed behaviour three ways:
   * `tests/javascript_es5_global_object_tests.rs:144-158` asserts `typeof globalThis.EvalError ===
     'undefined'` (and the same for `ReferenceError`, `SyntaxError`, `URIError`, `InternalError`) for a
     source that never names them. Demanding all five optional errors makes that false.
   * `:394-424` asserts that a **reassigned** `globalThis` alias installs neither
     `__compat_es5_numeric_call` nor the shared global environment. `numeric_globals |= 0b1111`
     installs `__compat_es5_numeric_call` unconditionally.
   * Demanding `OptionalError::Internal` flips `split_fallback_private_proto_live`
     (FE `intrinsics.rs:1769-1771`, `= string_split_selected && !Internal.is_selected`) for every
     source that also selects string `split`, which moves
     `split_fallback_proto_root`/`constructor_root`/`template_root` (`:1784-1812`), the split request
     cells/nodes (`:1904-1931`) and the permanent-frame tail (`:1834-1843`), and changes the caught
     `InternalError` shape that `tests/javascript_es5_regexp_tests.rs:2995-3043` pins (private
     prototype: no own `name`, own `constructor` on the prototype). **Five frontend suites, not two.**
3. **What revision 2 proposes (`S1n`, §5).** Seed one own row per global name *the program already
   installed* — never a name whose root this realm did not build — plus one row per script binding,
   behind `global_this_used` and behind an explicit fragment exclusion. `S1n` creates **no demand, no
   root, no entry, no admission**; it only publishes, as own properties, values the realm already holds.
4. **`S1n` therefore moves membership, not the pin's surface.** `Object.keys`/`hasOwnProperty`/`in`
   become truthful about *this realm's installed values* (a program that used `Math` now sees `Math`)
   instead of showing only script names. They do **not** reproduce the pin's 44-key surface: the 26
   demand-gated names stay absent unless the source demanded them, the twelve host-catalog names
   (`L2`) stay out, and the four installed URI functions stay out because the pin's object does not
   have them (`L2b`, §10).
5. **The architecture-level part of `API:globalThis` (= D) is unchanged: property identity.** In the
   pin a global `var`/property pair is **one cell**: `JS_DefinePropertyInternal` stores every property
   of `ctx->global_obj` as a `JS_PROP_VARREF` whose `JSVarRef` is born detached
   (PIN `mquickjs.c:3071-3084`, `pr->prop_type = JS_PROP_VARREF` at `:3074`, `pv->is_detached = TRUE`
   at `:3084`); reads and writes go through `pv->u.value` (PIN `:2631-2634`, `:3013-3015`,
   `:3307-3310`); `add_global_var` hands closures that same cell and only throws
   `ReferenceError: global variable '…' must be a reference` when the existing property is not a
   varref (PIN `:3121-3141`); a closure attaches to the cell with `get_var_ref` (PIN `:3744-3767`) and
   on frame return the cell is copied out and detached (PIN `:5661-5663`). Our frontend has slot
   storage **plus** mirrored rows, so a write through an untracked receiver changes one and not the
   other. **No row set fixes that; only one shared cell does.**
6. **Corrected verdict on the label.** `S1n` does **not** move `LANG:global_object` off M.
   Revision 1's §12 recommended M → *limited P*; that recommendation is withdrawn. A "limited P over a
   closed enumerated domain" is a claim about the *language*, and `S1n`'s membership is a claim about
   *this program's demand set*: the same source with `Math` removed from it answers differently. What
   `S1n` justifies is a corrected M note ("the object exists, is identity-correct, and its own-property
   surface is truthful for the realm values this program installed"), and it removes the stale
   "`unknown local`" prose. `API:globalThis` stays **D**, and its note becomes *"the object exists and
   is identity-correct (FE `intrinsics.rs:1735`, `:3392-3421`); what is missing is property↔variable
   identity (pin `JS_PROP_VARREF`), computed-key routing, open-world additions, and pin-complete
   membership (demand-gated installs)"*.
7. **Zero Core deltas, mandatory and optional (0/0), rechecked in §8.** The object, its rows, its
   permanent root, the reserve path, the property helpers and the row seeding are guest-side frontend
   IR (`prelude/intrinsics.rs`, `prelude/object.rs`, `reference.rs`). `S1n` adds statements to a
   function Core already runs and does not touch `RootLayout`, host imports, `Value`/`Map` payloads,
   `VmError`, frames or bytecode.

---

## 1. What exists today, exactly

### 1.1 The object

```
FE prelude/intrinsics.rs:3392-3421   bootstrap allocates (carrier, KIND_OBJECT,
                                     proto = objects[0] /* Object.prototype */,
                                     capacity = global_this_property_capacity(lower), code 0, length 0,
                                     stage frame, root = global_this_root, 0.0), then writes the
                                     self row trusted_data(object, 0, "globalThis", object, (t,t,t))
FE prelude/intrinsics.rs:1735        global_this_root = performance_root + performance_used
FE prelude/intrinsics.rs:1934-1936   global_this_property_capacity = 1 + script.scope.order.len()
FE prelude/intrinsics.rs:1940-1948   global_this_request_cells = RAW(3) + OBJECT_HEADER(5)
                                     + capacity * OBJECT_CELLS_PER_PROPERTY(7) + 6 + len("globalThis")
```

`6 + len` is one **key node** (`STRING_HEADER_CELLS(3) + len` payload plus `RAW_HEADER_CELLS(3)`; the
bootstrap's `string()` helper charges nothing itself, FE `intrinsics.rs:1510-1540`, so this one key is
the only key `global_this_request_cells` has to carry). `capacity*7` is the row array. Both constants:
FE `heap.rs:42` (`ROW_CELLS = 7`), `:64` (`RAW_HEADER_CELLS = 3`), `:135` (`STRING_HEADER_CELLS = 3`),
`:136` (`OBJECT_HEADER_CELLS = 5`), `:156` (`OBJECT_CELLS_PER_PROPERTY = 7`) **[V]**.

Consequences read off those lines:

* `[[Prototype]]` is the realm's `Object.prototype`, i.e. the pin's plain-object global
  (PIN `mquickjs.c:3679` `ctx->global_obj = JS_NewObject(ctx)`) **[V]**.
* `capacity` is a **starting** size, not a limit: `ObjectHelpers.reserve`
  (FE `prelude/object.rs:1909-1940`) grows the node under `assert_stmt(not(lt(256, required)))`
  (`:1938`) **[V]**. `append_put` refuses to grow past the same ceiling:
  `count = header.count + (found ? 0 : 1)` then `assert_stmt(not(lt(256, count)))`
  (FE `object.rs:2376-2382`) **[V]**. A 257th row is a guest assert, not a rebase.
* Rows are `(writable, enumerable, configurable)` triples. The pin has **no attribute bits**
  (PIN `:2970-2985`), which is why the frontend's `(true,true,true)` and mqjs's "`defineProperty`
  ignores `writable:false`" agree.
* Demand gating is exact: no `globalThis` mention ⇒ no object, no self key, no rows
  (`global_this_request_cells` returns 0, and `global_this_used` is both the allocation gate
  (`intrinsics.rs:3223`) and the seeding gate (`reference.rs:2605`)); asserted by
  `global_object_unmentioned_program_pays_nothing` (`tests/javascript_es5_global_object_tests.rs:124-141`).

### 1.2 The eight access paths

| surface | implementation today | anchor |
|---|---|---|
| bare `globalThis` | `NameHit::BuiltinGlobalThis` → `root(carrier, global_this_root)` | FE `reference.rs:534-548` |
| `typeof globalThis` | runtime tag switch; `Kind::Object` does not fold | FE `lowerer.rs:719-830` |
| static read `globalThis.<name>` | *specialized away from the object* to the bare-name expression at script scope when the name is an unmutated builtin; own/unsure names fall through to an ordinary member read | FE `reference.rs:1323-1367` |
| static write `globalThis.<name> = v` | ordinary `__compat_es5_ref_put` **plus** a binding sync when the receiver is provably the global object and the row exists | FE `lowerer.rs:3706-3775`, `reference.rs:4171-4250`, `:4373-4460` |
| `delete globalThis.<name>` | the row is deleted; the shared-environment entry is left alone | FE `reference.rs:4049-4098` |
| bare-name write `parseInt = 7` | environment/original slot store, then `emit_global_property_put(..., only_if_present = true)` | FE `reference.rs:4520-4596`, `:4690-4716` |
| `for (var k in globalThis)` | **compile-time unroll** of `enumeration_keys` = pin prefix filtered to installable names, then script names | FE `:1546-1563`, `:1565-1591` |
| script `var`/`function` ↔ property | one row per script binding at instantiation, updated on store | FE `:2591-2609`, `:4030-4047`, callers `:4562`, `:4590`, `:4705` |
| `Object.keys` / `hasOwnProperty` / `in` | ordinary object helpers over own rows | FE `prelude/object.rs:4854`, `:5122`; `lowerer.rs:3523-3600` |

### 1.3 What the row set actually contains

Three producers, no others **[V]**:

1. `globalThis` itself (`intrinsics.rs:3412-3421`);
2. every script-scope binding, seeded *before* its slot is declared (`instantiate` → `seed_global_property`,
   FE `reference.rs:2605-2609` / `:4030-4047`; `seed_global_property` returns early for a binding named
   `globalThis`, `:4033-4035`);
3. globals the source statically wrote (`globalThis.parseInt = 7`, `parseInt = 7`, `delete g.x`).

Installed-but-never-demanded-for globals have **no own row**, and that is observable:
`hasOwnProperty('parseInt')`, `'parseInt' in globalThis`, `Object.keys(globalThis)` and
`globalThis[k]` all consult the row set, not the compile-time name table **[V]** (`try_global_property_read`
is not consulted by any of those four surfaces: it is a *member-expression* rewrite,
`reference.rs:1323-1367`). This is the structural fact `S1n` narrows rather than closes.

---

## 2. Pin ground truth (what "first-class" means there)

| # | pin fact | anchor | literal answer |
|---|---|---|---|
| P1 | the global object is a **plain JS object** created with `JS_NewObject` | PIN `mquickjs.c:3679` | `globalThis.hasOwnProperty('globalThis') === true`, `globalThis.toString === Object.prototype.toString` |
| P2 | `globalThis` is a data property of it whose value is the object | PIN `mqjs_stdlib.c:375-376`, `mquickjs.c:3562-3567` | `globalThis.globalThis === globalThis` |
| P3 | every stdlib global is installed at bootstrap into the same object | PIN `mquickjs.c:3553-3573` | the 44-key order recorded in `tests/javascript_es5_global_object_tests.rs:114` |
| P4 | **every property of the global object is a `JS_PROP_VARREF` cell**; a data write writes the cell | PIN `:3071-3084` (`pr->prop_type = JS_PROP_VARREF`), `:2631-2634`, `:3013-3015`, `:3307-3310` | `var x=1; globalThis.x===1` and `globalThis.x=2; x===2` are the *same* storage |
| P5 | a global `var` *attaches to the existing cell*; it throws only when the existing property is not a varref | PIN `:3121-3141` (throws at `:3129-3130`), `:3088` (an ordinary write's `prop_type = JS_PROP_NORMAL`) | stdlib globals are all varrefs, so `var parseInt = 1` shares their cell; `globalThis.z = 1` then `var z` is the `ReferenceError` shape |
| P6 | `delete` on a varref property removes the property; the variable keeps its value; closures keep the old cell | PIN `:3084` (the cell is born detached), `:3744-3767` (`get_var_ref` attaches closures to the *property's* cell), `:5661-5663` (frame return copies `*p->u.pvalue` out and detaches), `:6625-6630` (`OP_delete` → `JS_DeleteProperty`) | `delete globalThis.parseInt` → `true`; `typeof globalThis.parseInt === 'undefined'`; `typeof parseInt === 'function'` |
| P7 | runtime-added properties are the same object's properties: enumerable, deletable, visible to `Object.keys`/`in`/`for-in` | P1+P4 | `globalThis.probe=41` ⇒ `'probe' in globalThis === true` |
| P8 | `for-in` enumerates own enumerable keys in insertion order (stdlib batch, then script vars) | P3 + the frontend's recorded prefix | the literal prefix in `tests/javascript_es5_global_object_tests.rs:114` |
| P9 | the global object is not a distinct class | P1 | `Object.prototype.toString.call(globalThis)` is `"[object Object]"` (frontend `Kind::Object`) |

The frontend reproduces P1, P2, P3 *for installed names* (by specialization, not by rows), P6 for
static `globalThis.<writable>` deletes, and P8 statically. It reproduces **neither P4** (one cell) **nor
P7's bare-name half** (a runtime-added property never becomes a resolvable global name: that is a
compile-time `unknown local`, FE `reference.rs:576-608`).

---

## 3. Case matrix: today vs pin

| case | today | pin | verdict |
|---|---|---|---|
| `typeof globalThis` | `"object"` **B** | `"object"` | match |
| `globalThis === saved` (nested) | true (`tests/javascript_es5_global_this_tests.rs:73-78`) | true | match |
| `globalThis.globalThis === globalThis` | true (self row) | true P2 | match |
| `globalThis.Object === Object`, `.Math === Math` | true (specialized) | true | match |
| `this` at script scope | `null` (`Kind::Null`) | `null` in the pin | match (pin-specific) |
| `Object.keys(globalThis)` | `globalThis` + script names (+ statically written globals) **[V]** | the 44-key prefix + script vars P3/P7/P8 | **mismatch** (membership); `S1n` narrows it to "installed ∪ script", §5.6 |
| `globalThis.hasOwnProperty('parseInt')` | `false` **[V]** | `true` P3 | **mismatch**; `S1n`: `true` iff the source demanded `parseInt` |
| `'parseInt' in globalThis` | `false` **[V]** | `true` P3 | **mismatch**; same narrowing |
| `globalThis.hasOwnProperty('Math')` after `Math.abs(-1)` | `false` **[V]** | `true` | **mismatch**; `S1n` fixes this one (Math is installed) |
| `var x=1; globalThis.x === 1` | true (seeded row) | true P4 | match |
| `globalThis.x = 2; x === 2` | true (static sync, `reference.rs:4373`) | true P4 | match |
| `var g=globalThis; g.x = 3; x === 3` | true (alias tracked) | true | match |
| `function set(o){o.x=9;} set(globalThis); x` | `1` **[V]** — row written, binding stale | `9` P4 | **mismatch** (untracked receiver) |
| `var g = c ? globalThis : {}` then `g.x=1` | not an alias ⇒ row only, binding stale | synced P4 | **mismatch** (derived alias) |
| `globalThis[k]` read, `k='parseInt'` | `undefined` (no row) **[V]** | the function P3 | **mismatch**; `S1n`: the value iff demanded |
| `globalThis[k] = 5`, `k='marker'`, `var marker=1` | row 5, `marker` stays 1 **[V]** | `marker === 5` P4 | **mismatch** (computed write) |
| `delete globalThis.parseInt` | `true`; `globalThis.parseInt` undefined; `parseInt` still callable (`tests/javascript_es5_global_object_tests.rs:252-303`) | same P6 | match |
| `delete g.parseInt` through alias | same (alias-tracked sites) | same | match |
| `globalThis.probe = 41; globalThis.probe` | `41` (reserve grows) **[V]** | `41` | match |
| `globalThis.probe = 41; typeof probe` | **compile refusal** `unknown local 'probe'` (`reference.rs:576-608`) | `"number"` P7 | **mismatch** (fail-closed) |
| `globalThis.probe` in `for-in` | absent (static unroll) **[V]** | present P7/P8 | **mismatch** (enumerating additions) |
| `for (var k in globalThis)` order | pin-prefix-filtered + script names, static | insertion order P8 | match for the closed set; **over-approximates the row set** (L13) |
| `'x' in globalThis` after `delete globalThis.x` | `false` (row removed) | `false` P6 | match |
| `var globalThis = 5` in script scope | allowed; `globalThis === 5`, object row still self (`tests/javascript_es5_global_this_tests.rs:105-109`) | the property *is* 5 (P4) | partial (repo contract, not P4) |
| `function f(globalThis){…}` shadowing | allowed, no global object | same | match |
| `typeof globalThis.Date` when `Date` is never demanded | not installed ⇒ `undefined` | the constructor | recorded gap (unchanged) |
| `globalThis.setTimeout` read when timers are demanded | `undefined` in this slice (`reference.rs:1414-1420`) | the C function | recorded gap (unchanged) |
| `typeof globalThis.encodeURI` after `encodeURI(…)` | the function (specialized read) | the pin has no such global | match on value, **no row** (L2b) |
| eval-created `var` (`(1,eval)('var q=1;typeof globalThis.q')`) | `"undefined"` (fragment-local, `evidence/es5-plan-reconcile-20261226.md` R4) | `"number"` | **mismatch** (fragment vars are not globals; §5.2 keeps fragments out) |
| `var undefined` at script scope | compile refusal (`reference.rs:2671-2679`) | legal | **mismatch**, and the message names the missing feature |

---

## 4. The three candidate designs, and what each really covers

### (a) "prelude `KIND_OBJECT` at a fixed root with own data rows for known global names"

**This is 80% delivered and is the design in the tree.** Root `intrinsics.rs:1735`, object `:3392-3421`,
rows `reference.rs:4030-4047` (script bindings) + `:3958-4028` (statically written globals). For
*installed* globals there is **no row at all**, so no route: that is the gap `S1n` addresses, for the
subset this program installed.

Accessors (a "router" row whose get/set calls the binding) would be a variant, but the row helper
writes payloads, not guest callbacks, and the pin has no accessors on the global object (P4 is a varref
data cell). Accessors would invent semantics the pin does not have.

### (b) "compile-time lowering of direct `globalThis.name` to global access"

**Also already the tree's strategy** (`try_global_property_read`, `reference.rs:1323-1367`; writes at
`lowerer.rs:3706`). It is exact for the shapes it admits and is why `globalThis.parseInt('42') === 42`
works without any row. It cannot answer a runtime reflection question — the structural limit of (b).

### (c) "a real object plus dynamic property routing" (the object as storage)

Not delivered; the only design that closes §3. Full form is S3 (§5.7): every global name's canonical
cell **is** the object row, the compile-time specialization disappears for names, and untracked writes
become correct for free. Its cost is the real one: `global_binding::Plan`'s slots/environment, the eval
pinned layout, and `original_value` reconstruction all assume frontend-owned slot storage.

---

## 5. Slice plan: `S1n` — installed-global rows, with no new demand

### 5.1 The constraint that decides the shape, and the `installed_now` table

An intrinsic root index is a **monotone next index** function (e.g. `number_namespace_root =
array_method_table_root + 1`, FE `intrinsics.rs:2018-2020`), not an optional handle: a gate that never
fired has **no node** at that index, and a `root(carrier, index)` read carries a root-kind assert
(FE `intrinsics.rs:9-22`, `:2864-2872`). A row value can therefore only be seeded for a name whose root
this realm actually allocated — **and nothing in `S1n` may create that root**.

So the slice needs an `installed_now` predicate: for each name in the 32-name table, the flag the
bootstrap itself consults when deciding to install it. **`installed_now` is read, never written.**

| name(s) | `installed_now` predicate | where the bootstrap consumes it | where a static read demands it |
|---|---|---|---|
| `globalThis` | always (the object itself) | `intrinsics.rs:3392-3421` | `reference.rs:6390-6392` |
| `Object` | always (ordinary-realm base root 4) | `reference.rs:275-300` (`Expr::Int(4)`, no bootstrap gate) | `:6394` |
| `TypeError` | always (public constructor allocated unconditionally) | `intrinsics.rs:3480-3496` (`type_error_constructor_root`, no gate); def `:703-707` | `:6394` |
| `undefined`, `NaN`, `Infinity` | always (literal values; no root involved) | `reference.rs:560-572` | n/a |
| `Math` | `math_used` | `math.rs:147` (`5 + math_used`) | `:1449-1452` |
| `JSON` | `json_used` | `intrinsics.rs:699-701` | `:1453-1456` |
| `Number` | `number_namespace_used` | `intrinsics.rs:2018-2020` | `:1418-1421` |
| `Boolean` | `boolean_used` **only** (not `primitive_constructor_read`) | `intrinsics.rs:5849-5868`: the `.constructor`-only path publishes the function into `PRIMITIVE_CARRIER_STAGE_SLOT`, while the permanent `boolean_constructor_root` exists only when `boolean_used` | `:1443-1446` |
| `String` | `string_namespace_used` **only** (not `primitive_constructor_read`) | `intrinsics.rs:1609-1613`: the stage-slot String constructor is not the permanent namespace root | `:1422-1425` |
| `Array` | `array_namespace_used` | `intrinsics.rs:1616-1620` | `:1436-1441` |
| `ArrayBuffer` | `array_buffer_used` | `intrinsics.rs:1624-1630` | `:1426-1429` |
| `Uint8ClampedArray` … `Float64Array` (9) | `typed_array_elements & element.bit()` | `intrinsics.rs:1638-1648`; `lowerer.rs:6393-6395` | `:1430-1435` |
| `RangeError` | `range_error_realm_used` | `intrinsics.rs:1585-1587`, `:1596-1604` | `:1447-1450` |
| `EvalError`, `ReferenceError`, `SyntaxError`, `URIError`, `InternalError` | `optional_errors_used & error.bit()` | `OptionalError::selected` `intrinsics.rs:3515-3520`; roots per error | `note_optional_error` `:9601-9613` |
| `parseInt`, `parseFloat`, `isNaN`, `isFinite` | `numeric_globals & (1 << i)` | `math.rs:45-50`; `global_root` `intrinsics.rs:5531` | `:1406-1412` |
| `encodeURI`, `encodeURIComponent`, `decodeURI`, `decodeURIComponent` | **excluded from rows** | `reference.rs:1246-1251` (`URI_GLOBALS_ABSENT_FROM_PIN`) | `:1412` (`note_original(i + 6)`) — value reads work, no row (L2b) |

Six names are unconditional (`globalThis`, `Object`, `TypeError`, `undefined`, `NaN`, `Infinity`);
twenty-six are gated. The gate table is exactly `note_global_property_read` (`reference.rs:1398-1493`)
read backwards: validation calls it for every static `globalThis.<name>` read
(`reference.rs:8222`, `:8355`), and `note_builtin_name`/`note_expr_for_builtins`/`note_optional_error`
(`:6349-6400`, `:7735-7760`, `:9601-9613`) do the same for a bare spell of the name.

**Two invariants this buys, both checkable:**

* **I1 (no new demand).** `S1n` writes no demand flag. The seeded set is a subset of the set the
  source's own validation already selected, so every committed suite that asserts demand-gating
  (`tests/javascript_es5_global_object_tests.rs:124-141`, `:144-158`, `:394-424`;
  `tests/javascript_es5_global_this_tests.rs:38-45`) is untouched.
* **I2 (gates are final before the bootstrap).** `script_needs_ordinary_realm` runs
  `validate_statements` (`reference.rs:6435`) and is called from the route decision
  (`lowerer.rs:8604`), *before* `lower_with_realm` charges and emits the bootstrap
  (`lowerer.rs:9880-9981`), which is itself before any body lowering (`lowerer.rs:8623`,
  `:10463`). Body-time demand writes (`reference.rs:1407-1411`) are therefore already reflected in the
  bootstrap. Corollary: a flag read at seed time is the same flag the bootstrap honoured — the comment
  at `lowerer.rs:10447-10452` states the rule ("later demand gates cannot move the frame the realm
  already built").

**Membership that remains absent after `S1n`** (stated as a first-class deliverable, not a footnote):

* all 26 gated names the source did not demand (`parseInt` in a program that never names it, etc.);
* the twelve `L2` names (`Function`, `Date`, `RegExp`, `Error`, `eval`, `console`, `performance`,
  `print`, `gc`, `load`, `setTimeout`, `clearTimeout`);
* the four installed URI functions (`L2b`);
* every runtime-added own property (`globalThis.probe = 41` is still not a *global name*, L5/L6).

**A consequence worth stating plainly.** A static read `globalThis.<name>` *demands* `<name>`
(`note_global_property_read`, `reference.rs:1398-1493`, called from validation at `:8222`/`:8355`), so a
static read of a gated name can never observe it absent: the read is why it is installed. Observable
absence therefore exists only through the four surfaces that do **not** demand anything —
`hasOwnProperty`, `in`, `Object.keys`/`for-in`, and a computed-key read with a runtime key. That is why
the negative tests in §9.1 are written on those surfaces and never as `typeof globalThis.Number`.

### 5.2 The seeding loop and the fragment exclusion

FE `src/javascript/reference.rs:2591-2610` (`instantiate`) currently reads

```rust
let order = lower.graph.scope(scope).order.clone();
if scope == lower.graph.script && lower.global_this_used.get() {
    for id in &order {
        seed_global_property(lower, *id, out)?;
    }
}
```

`S1n` inserts one guarded call **before** that loop:

```rust
// S1n: the object owns one own row per realm-internal global this program
// installed, so its own-property surface answers this realm's membership
// instead of only the names the source happened to write. No demand is
// created: every name below is gated by `installed_now`, i.e. by the same
// flag the bootstrap already honoured (invariant I2).
// Fragments are excluded: a fragment runs on the enclosing realm's carrier
// and its bootstrap call is suppressed (lowerer.rs:10346-10350), so its
// rows would be write-backs into the parent's object.
if scope == lower.graph.script
    && lower.global_this_used.get()
    && !super::lowerer::fragment_mode()
    && global_this_rows_enabled(lower)
{
    seed_installed_globals(lower, span, out)?;
}
```

with, next to `seed_global_property` (`reference.rs:4030-4047`):

```rust
/// One own row per installed global name, in the pinned prefix order that
/// `enumeration_keys` already uses for `for-in` (reference.rs:1546-1563), so
/// the two surfaces cannot disagree on order. Values are the bare-name
/// lowering, i.e. exactly the expression a static `globalThis.<name>` read
/// produces (try_global_property_read, :1323-1367).
fn seed_installed_globals(
    lower: &mut Lowerer<'_>,
    span: swc_common::Span,          // script's first binding span, or DUMMY_SP
    out: &mut Vec<Stmt>,
) -> Result<(), ParseError> {
    let script = lower.graph.script;
    for name in installed_row_names(lower) {          // PINNED order, gated, excludes "globalThis"
        // script-bound names are seeded by the caller, in declaration order
        if lower.graph.scope(script).by_name.contains_key(name) {
            continue;
        }
        let ident = ast::Ident::new(name.into(), span, swc_common::SyntaxContext::empty());
        let lowered = lower.expr(&ast::Expr::Ident(ident))?;   // same fallible shape as :1356-1361
        let (value, mut setup) = lower.bind_temp(lowered.expr, span)?;
        out.append(&mut setup);
        let mut put = Vec::new();
        emit_global_property_put(lower, name, Expr::Var(value), false, span, &mut put)?;
        out.append(&mut put);
        lower.clear_root(value, span, out)?;          // owns the temp exactly as :4044 does
    }
    Ok(())
}
```

Reuse notes that matter for correctness:

* `emit_global_property_put(..., only_if_present = false, ...)` (`reference.rs:3958-4028`) is the
  existing row-write helper in `PUT_MODE_GENERAL`: it **appends** for a missing key (§5.4) and updates
  in place for a present one. It roots the object, the key node and the rhs, and clears all three
  (`:4022-4028`) — the loop adds no rooting discipline of its own.
* The value expression must be the **bare name**, not `original_value`. `original_value`
  (`reference.rs:6320-6347`) reconstructs a *writable* global's intrinsic through the global-binding
  index and is right for `seed_global_property`; for `Object`/`TypeError`/typed arrays/literals the
  bare-name lowering (`resolve_from` arms, `:231-572`) is exactly what a static read produces. Both
  agree for the names where they overlap, and this is a regression floor (§9.2).
* `span` comes from the script's first declaration span or `swc_common::DUMMY_SP`; the resulting
  `ParseError` spans are diagnostic-only and never offset into source text.
* The loop must not run when `global_this_rows_enabled` is false (the 256 policy, §5.3). The predicate
  is shared by the loop and the capacity function so they cannot disagree.

**Why the fragment exclusion is required, and why it is safe.** Revision 1 claimed the loop "is not
reachable in fragment mode". That was wrong on both halves **[V]**:

* `lower_fragment` sets `FRAGMENT_MODE` for the whole parse (`lowerer.rs:7993`, `:8071-8092`) and then
  routes through the ordinary `lower`; a fragment that needs the realm reaches `lower_with_realm`
  (`lowerer.rs:9020`) and its body is lowered by **`reference::lower_script_statements`**
  (`lowerer.rs:10463` — the non-`Function`-body arm), which calls `validate_statements` and then
  `instantiate` (`reference.rs:870-871`). `instantiate`'s script branch tests
  `scope == lower.graph.script && global_this_used` — and in a fragment `graph.script` **is** the
  fragment's own script scope, so the branch is reachable.
* `global_this_used` is set for a fragment exactly as for a script: any mention of `globalThis`
  resolves to `NameHit::BuiltinGlobalThis`, and every demand walk sets it
  (`reference.rs:6316`, `:6390`, `:6429`, `:7751`). `(1,eval)('typeof globalThis')` is therefore a
  fragment with `global_this_used == true`.
* The write would land on the parent's object: `global_this_object_value` (`reference.rs:3942-3956`)
  reads `intrinsics.root(carrier, global_this_root(lower))`, and in fragment mode the root index and
  the carrier are the enclosing realm's (`pinned_root`/`PINNED_ROOTS`, `lowerer.rs:8010`, `:8082-8085`;
  `lower.intrinsics` is still `Some` because `intrinsics::append` runs for fragments too,
  `lowerer.rs:9981`, and only the *bootstrap call* is suppressed, `:10346-10350`). A row write would be
  a parent-visible side effect of `eval`, with unbounded row growth over repeated evals and the 256
  ceiling reached silently; worse, a fragment-seeded name whose gate the *parent* never fired would
  read a root the parent never allocated (I2 holds only for the realm that bootstrapped).

Excluding is safe because the fragment loses nothing it has today: a fragment's global reads resolve
against the enclosing realm's published values (bare-name specialization, `reference.rs:1323-1367`, and
the pinned environment for script vars), fragment `var`s are fragment-local by contract (L7), and the
existing eval suite pins that observable (`evidence/es5-plan-reconcile-20261226.md` R4:
`(1,eval)('var q=1;typeof globalThis.q')` is `"undefined"`). **The fragment keeps every value answer it
has and gains no membership** — which is the same rule the enclosing realm already follows: only the
program that bootstraps a realm publishes its layout (`lowerer.rs:9773-9778`).

`global_this_property_capacity` must take the same exclusion (§5.3): in fragment mode it returns
today's value unchanged, because a fragment never allocates the object and `charge_initial_cells`
(`lowerer.rs:9880-9915`, ceiling `MAX_REALM_INITIAL_CELLS = 65536`, `:956`/`:967`) must not be charged
for rows that are never written.

### 5.3 Capacity: the exact row count, and the 256 fail-closed policy

The row set is exactly

```
rows = |I_now ∪ B|
```

where `I_now` ⊆ `I` is the `installed_now` subset of the 32-name table (always containing `globalThis`)
and `B` = `graph.scope(script).order` (script bindings, declaration order, `|B| = order.len()`).

**Proof.** (i) The bootstrap creates exactly one row, for `globalThis`
(`intrinsics.rs:3412-3421`), and `globalThis ∈ I_now`. (ii) The `S1n` loop emits exactly one put for
every name in `(I_now \ {globalThis}) \ B`: `installed_row_names` yields `PINNED_GLOBAL_KEYS` filtered
by `frontend_installs_global` (`reference.rs:1197-1244`, `:1253-1307`) and `installed_now`, and the loop
skips `name ∈ by_name` (§5.2). (iii) The existing binding loop emits exactly one put for every name in
`B \ {globalThis}`, because `seed_global_property` skips only a binding named `globalThis`
(`reference.rs:4033-4035`). (iv) The three sets are pairwise disjoint (the loop skips `B`, the binding
loop is `B`, and `globalThis` is excluded from the two non-self terms), so their union is `I_now ∪ B` and
each member is written once. (v) Every put with `only_if_present = false` inserts a fresh row:
`own(...).index` is the row index when present and `header.count` when absent
(`object.rs:1193-1199`, appended scan ending at `:1610-1616`), and `append_put` writes at
`position = own.index` and sets `count = header.count + 1` (`object.rs:2243-2247`, `:2376-2395`).
Hence one row per union member and no duplicates. ∎

Revision 1's formula `1 + installed_global_key_count + order.len()` was wrong twice **[V]**:
`enumeration_keys` (`reference.rs:1546-1563`) already contains `globalThis` (it is in
`PINNED_GLOBAL_KEYS` and `frontend_installs_global` accepts it), so the leading `1` double-counted the
self key; and a script binding that shadows an installed name was counted twice (once in the installed
count, once in `order.len()`), while the union form subtracts it once. The correct exact formula is

```rust
/// Rows the bootstrap object must hold: the self row, one per installed global
/// this program demanded, one per script binding. See §5.3 for the derivation.
/// `installed_row_names` yields `PINNED_GLOBAL_KEYS` names that pass
/// `frontend_installs_global` and `installed_now`, in pinned order, and
/// **excludes `globalThis`**, whose row is the bootstrap self row
/// (intrinsics.rs:3412-3421).
fn global_this_row_count_raw(lower: &Lowerer<'_>) -> i64 {
    let installed = 1 + installed_row_names(lower).count() as i64;  // + self row
    let bindings = lower.graph.scope(lower.graph.script).order.len() as i64;
    let overlap = (installed_row_names(lower) ∪ {"globalThis"}) ∩ B;        // names in both
    installed + bindings - overlap
}
```

and `global_this_property_capacity` (`intrinsics.rs:1934-1936`) becomes the *policy* reading of it:

**256 policy (fail-closed, not fail-open).** `append_put` and `reserve` both refuse a 257th row
(`object.rs:2382`, `:1938`). Since `S1n` *adds* rows to a capacity the tree already sized, it must not
be able to cross that ceiling. The rule:

```rust
const GLOBAL_THIS_ROW_CEILING: i64 = 256;

/// The ceiling is a *disable*, never a truncation: the seed loop and the
/// capacity read the same predicate, so they cannot disagree.
fn global_this_rows_enabled(lower: &Lowerer<'_>) -> bool {
    !super::super::lowerer::fragment_mode()
        && global_this_row_count_raw(lower) <= GLOBAL_THIS_ROW_CEILING
}

fn global_this_row_count(lower: &Lowerer<'_>) -> i64 {
    if global_this_rows_enabled(lower) {
        global_this_row_count_raw(lower)
    } else {
        1 + lower.graph.scope(lower.graph.script).order.len() as i64   // today's value
    }
}
```

`global_this_property_capacity` calls `global_this_row_count`, and §5.2's gate calls
`global_this_rows_enabled`; a fragment therefore reads today's capacity unchanged and seeds nothing.

When the union would exceed 256, `S1n` seeds **nothing** and the capacity reverts to today's
`1 + |B|` — a program that compiles and runs today compiles and runs identically after `S1n`; it simply
keeps the smaller row set. The boundary is exact: with `I_now = I` (every installed name demanded),
`|I_now ∪ B| = 32 + |B| - |B ∩ I|`, so the first failing case is **225 non-shadowing script bindings**
(`32 + 225 = 257`) and 224 bindings is the largest seeding configuration (`32 + 224 = 256`, which is
legal because the ceiling is `> 256`, not `>= 256`). With a smaller `I_now` the boundary moves by exactly
`32 - |I_now|` (a `Math`-only program reaches the ceiling at 249 bindings). A source can legitimately
demand all 32 by spelling them — that is the source's own demand, not a gate this slice adds.
`tests/javascript_es5_global_object_rows_tests.rs` pins both sides of that boundary (§9.4).

### 5.4 Order and duplicates, stated honestly

Revision 1 claimed the self key is overwritten in place by a shadowing `var Object = 5` and that the
order is "self row, installed set, script names". Half of that is false **[V]**:

* the `S1n` loop **skips** script-bound names (§5.2), so a shadowed installed name has **no prior row**
  to update: `seed_global_property` for that name appends a new row in the *binding* loop, with the
  binding's declaration position. There is no in-place overwrite and no duplicate (assertion (iv) of
  §5.3's proof is what prevents the duplicate).
* `emit_global_property_put(..., false, ...)` on a *present* key would update in place
  (`own.index` path, `object.rs:2245`), but the only keys present at that point are rows the earlier
  iterations wrote, and the loop never repeats a name. So the append path is what runs.

Honest resulting order:

```
Object.keys(globalThis) =
    [ globalThis ]                                   // row 0, allocated at bootstrap
  ++ [ installed-now, not script-bound, in PINNED_GLOBAL_KEYS order ]   // S1n rows
  ++ [ script bindings, in declaration order, except a binding named globalThis ]
```

and a shadowed installed name appears at its **declaration position**, not at its pinned position. Pin
positions therefore agree for the unshadowed installed prefix only. That is the corrected L12 (§10), and
it also corrects the "one table, two surfaces agree by construction" claim of revision 1: `for-in` is a
*static* unroll of the full installable table (`enumeration_keys`), while the rows are the *demanded*
subset, so `for-in` over-approximates the row set whenever a name is installable but not demanded (L13).
`S1n` does not create that gap — it exists today — but it must be recorded, not glossed.

### 5.5 What `S1n` changes, observably (literal)

| assertion | before `S1n` | after `S1n` |
|---|---|---|
| `var x=1;Object.keys(globalThis).join()` | `"globalThis,x"` **[V]** | `"globalThis,Object,TypeError,Infinity,NaN,undefined,x"` |
| `var n=parseInt('3');var k=Math.abs(-1);Object.keys(globalThis).join()` (plus its bindings) | `"globalThis,n,k"` | `"globalThis,Object,Math,TypeError,parseInt,Infinity,NaN,undefined,n,k"` |
| `Math.abs(-1);globalThis.hasOwnProperty('Math')` | `false` | `true` |
| `parseInt('3');'parseInt' in globalThis` | `false` | `true` |
| `globalThis.hasOwnProperty('Number')` with no `Number` in the source | `false` | `false` (membership absent, §5.1) |
| `delete globalThis.Math;'Math' in globalThis` | `false` (nothing to delete) | `false` (row deleted; `delete` still answers `true`) |
| `var a=globalThis;Object.keys(a).indexOf('Object')` | `-1` | `1` (index 1) |
| `var j='Math';Math.abs(-1);globalThis[j]===globalThis.Math` | `undefined === function` ⇒ `false` | `true` (a row now exists for the computed read) |
| `Math.abs(-1);var a=Object.keys(globalThis).length;(1,eval)('1');Object.keys(globalThis).length===a` | `true` | `true` (fragment adds no rows, §5.2) |
| capacity of a `globalThis`+`Math` program | `1 + \|B\|` | `\|I_now ∪ B\|` = `7 + \|B\|` (`globalThis`, `Object`, `Math`, `TypeError`, `Infinity`, `NaN`, `undefined`) |
| code size | self row + \|B\| puts | + one key node and one put per installed row |
| realm size | the intrinsics the source demanded | **unchanged** — `S1n` demands nothing (I1) |
| unmentioned program | nothing | nothing (gate unchanged, `:2605`, `:1941`) |

The three rows that stay `false` are the ones to read twice: after `S1n`, **`Object.keys(globalThis)` is
not the pin's 44-key surface** — it is this realm's installed set — and no test may be written that
expects the pin's surface.

### 5.6 Rejected: `S1v1` (rev 1's `demand_installed_globals`) and `S1w` (demand the 32 + update tests)

`S1v1` would set `needs_ordinary_realm`, `math_used`, `json_used`, `number/string/array_namespace_used`,
`array_constructor_used`, `boolean_used`, `array_buffer_used`, every typed-array bit, `range_error_used`,
`numeric_globals |= 0b1111` and every `OptionalError` bit whenever `global_this_used`. It is rejected
because it changes demand, and demand is a committed contract:

* `tests/javascript_es5_global_object_tests.rs:144-158` — the five optional errors must read
  `undefined` when unnamed; the gate makes them constructors.
* `:394-424` — a reassigned alias must not install `__compat_es5_numeric_call` or
  `__compat_es5_global_env_get/set`; `0b1111` installs the numeric dispatcher and its `expect` path
  regardless of aliasing.
* `tests/javascript_es5_regexp_tests.rs:2995-3043` — the split refusal's caught value must have the
  *private* InternalError prototype (`hasOwnProperty("name") === false`,
  `getPrototypeOf(e) !== getPrototypeOf(TypeError.prototype)`, `proto.name === "InternalError"`,
  `proto.constructor.prototype === proto`). Selecting `OptionalError::Internal` flips
  `split_fallback_private_proto_live` (`intrinsics.rs:1769-1771`) for any source that also selects
  `split` and replaces that shape with the public `InternalError.prototype`
  (`tests/javascript_es5_regexp_tests.rs:2528-2553` records the public variant;
  `intrinsics.rs:2528-2531` is cell accounting, not that test):
  public variant as a *different* case).
* It also pays the realm cost the pin pays for every program (`P3`), for a slice that is not claiming
  P3's membership — so it buys nothing the corrected verdict (§0.6) can use.

`S1w` (demand the 32 and update the three expectations above) is rejected for the same reason from the
other side: it would convert three committed regression contracts into "expected failure" for a
promotion that the label section (§0.6) no longer claims. If a future cycle wants pin-complete
membership, the honest route is S3 (§5.7) or an explicit product decision on unconditional realm
installation — not a silent widening inside an evidence task.

### 5.7 S2 / S3 (unchanged, still not in this slice)

* **S2, dynamic-key routing.** `globalThis[k]` read: a dispatch over the installed set (String
  comparisons on the materialized key, each arm the bare-name expression, default `undefined`) — the
  same closed-world trick `for-in` uses, at run time. `globalThis[k] = v` and `delete globalThis[k]`
  need a *symbolic* binding selection, which today's emitter cannot express
  (`sync_global_this_property_binding` takes a `BindingId`, `reference.rs:4373`).
* **S3, the object as storage.** Every global name's canonical cell becomes the object row; bare reads
  and writes compile to a row access, so untracked receivers, computed keys, aliasing and closures
  agree for free; `PinnedGlobals` becomes name → row index; the object must then exist whenever *any*
  global can be observed. **Core delta: still zero** (row storage, detach-on-delete and the closure
  cell are guest-heap constructs; the absent piece is frontend value representation).

---

## 6. Ownership: capacity, roots, GC

| concern | today | after `S1n` |
|---|---|---|
| permanent root | one entry `global_this` (`intrinsics.rs:98`, `:1735`) | unchanged (no new entry) |
| bootstrap allocation | `capacity = 1 + \|B\|` (`:1934-1936`) | `\|I_now ∪ B\|` (§5.3), or `1 + \|B\|` when disabled |
| cell accounting | `global_this_request_cells` (`:1940-1948`) | recomputed from the same function; only the row term moves (§6.1) |
| growth | `reserve` reallocates and refreshes addresses; ≤256 rows (`object.rs:1909-1940`) | unchanged; installed rows are seeded at bootstrap, so the common path never reserves |
| GC ownership | key Strings are rooted while the put runs and cleared after (`reference.rs:4022-4028`) | unchanged: the loop clears only its temp value; the helper clears object/key/rhs |
| frames | rows are written in the intrinsic stage frame (`intrinsics.rs:3392-3421`) and the prologue's script frame | prologue rows are written in the *script* frame, exactly like `seed_global_property` today |
| init-cell budget | 65536 (`lowerer.rs:956`, `:967`) | + `Σ(6 + len(name))` for the seeded key nodes (≤ 31 × ~15 ≈ 465 cells) and + `7 × (rows - today)` pre-reserved through capacity; both are inside the budget |
| init-node budget | `2 * global_this_used` for object + self key (`lowerer.rs:9960`) | + 1 per seeded key, charged automatically by `begin_node` (`charge_node_request` increments `init_nodes`, `lowerer.rs:981-1006`) |

### 6.1 Request-cell accounting: what must move and what must not

`global_this_request_cells` (`intrinsics.rs:1940-1948`) has exactly two terms that `S1n` touches:

1. **capacity** — must become `global_this_row_count(lower)`. This is the row array
   (`capacity * OBJECT_CELLS_PER_PROPERTY`).
2. **the key-node term** — **must not change.** Revision 1 said the function "already models both per
   row", which is wrong in both directions **[V]**. It carries exactly one key node,
   `6 + len("globalThis")`, because the *bootstrap's own* self key is emitted by `string()`
   (`intrinsics.rs:1510-1540`, raw `node_begin`, nothing charged). The `S1n` keys, in contrast, go
   through `emit_utf16_node` (`lowerer.rs:5992-6011`, `count = STRING_HEADER_CELLS + len`) →
   `begin_node` → `charge_node_request`, which adds `RAW_HEADER_CELLS` and calls `charge_initial_cells`
   *and* increments `init_nodes` (`lowerer.rs:981-1006`). Charging them again in
   `global_this_request_cells` would double-count `Σ(6 + len)` against the 65536 budget.

So the corrected function is

```rust
pub(crate) fn global_this_request_cells(lower: &Lowerer<'_>) -> u64 {
    if !lower.global_this_used.get() {
        return 0;
    }
    (layout::RAW_HEADER_CELLS as u64
        + layout::OBJECT_HEADER_CELLS as u64
        + global_this_property_capacity(lower) as u64 * layout::OBJECT_CELLS_PER_PROPERTY as u64)
        + 6
        + "globalThis".encode_utf16().count() as u64
}
```

i.e. **the body is unchanged**; only `global_this_property_capacity`'s return value moves. That is the
whole request-cell delta, and it is one line.

---

## 7. Admission and error channel

* `S1n` adds **no** admitted syntax and **no** diagnostic. Every row is emitted from constructs the
  frontend already admits (`ast::Expr::Ident` at script scope, the object helpers).
* Refusals stay where they are: unresolved bare names (`unknown local '{}'`, `reference.rs:576-608`;
  fragment flavour `` `{}` is not a global of the enclosing realm ``, `:603-608`), `var undefined`
  (`:2671-2679`), and the `for-in` shape gates (`:1519-1534`).
* Runtime errors stay guest `TypeError`s raised by the realm. A row seed cannot raise: it is a
  `trusted_data`-shaped put into a node the bootstrap pre-sized.
* A name whose `installed_now` is false is **skipped silently** — no error, no fallback row. That is
  the fail-closed direction for both the gate (§5.1) and the 256 ceiling (§5.3).

---

## 8. Zero-Core-delta recheck

**Mandatory: 0. Optional: 0.** Re-read against the `S1n` shape (not rev 1's):

* the object is a guest `Map`-shaped heap node; its rows are guest cells; the root frame is guest state
  (`prelude/heap.rs` `root_enter`); `S1n` adds `Let`/`Call`/`Assign` statements to a function Core
  already executes (`__compat_es5_intrinsic_bootstrap`) and to the script prologue;
* **no new root entry** ⇒ no new `RootLayout` key (`intrinsics.rs:98-110` unchanged) ⇒ no new catalog
  description ⇒ the fragment catalog contract (`runtime/eval.rs:112`, `:726-742`) is untouched;
* no new host import; no `Value`/`Map` payload change; no `VmError` variant; no frame-count change;
* the eval pinned layout (`PinnedGlobals`, `runtime/eval.rs:179-190`) is untouched;
* the only *cell* movement is inside the realm initialization budget (`MAX_REALM_INITIAL_CELLS`,
  `lowerer.rs:956`), which is frontend-side accounting, not a Core contract.

Explicitly *not* claimed and *not* moved: `VmError::Fatal`, entry parameters, external bindings,
`function_index → prototype_id`, `callable_for_prototype`.

---

## 9. Test plan

New suite `tests/javascript_es5_global_object_rows_tests.rs`, same `execute()`/`assert_guest_bool`
harness as `tests/javascript_es5_global_object_tests.rs:21-51`. Expected values below are literal and
were derived from the §5.3 proof + the §5.1 table, not from a run. Every row is written in the suite as
`var actual = <expr>; actual === <expected>` (or `&&`-joined booleans), because `assert_guest_bool`
compares one boxed Boolean.

### 9.1 Membership (the `S1n` movement) — `[S]` to certify

| id | source | expected |
|---|---|---|
| T1 | `var x=1;Object.keys(globalThis).join()` | `"globalThis,Object,TypeError,Infinity,NaN,undefined,x"` |
| T2 | `var n=parseInt('3');var k=Math.abs(-1);Object.keys(globalThis).join()` | `"globalThis,Object,Math,TypeError,parseInt,Infinity,NaN,undefined,n,k"` |
| T3 | `Math.abs(-1);globalThis.hasOwnProperty('Math') && ('Math' in globalThis) && !globalThis.hasOwnProperty('Number') && !('Number' in globalThis)` | `true` |
| T4 | `parseInt('3');globalThis.hasOwnProperty('parseInt') && globalThis.parseInt===parseInt` | `true` |
| T5 | `var a=globalThis;Object.keys(a).indexOf('Object')===1 && Object.keys(a).indexOf('globalThis')===0` | `true` |
| T6 | `var j='Math';var k=Math.abs(-1);globalThis[j]===globalThis.Math && typeof globalThis[j]==='function'` | `true` |
| T7 (negative) | `var j='Number';var k=Object.keys(globalThis).join();!globalThis.hasOwnProperty('Number') && !('Number' in globalThis) && globalThis[j]===undefined && k.indexOf('Number')<0` | `true` |
| T8 (negative, `L2`) | `var k=Object.keys(globalThis).join();!globalThis.hasOwnProperty('Function') && !globalThis.hasOwnProperty('Date') && k.indexOf('Function')<0` | `true` |
| T9 (`L2b`) | `encodeURI('a b');globalThis.encodeURI===encodeURI && !globalThis.hasOwnProperty('encodeURI')` | `true` |

T7–T9 are the ones a reviewer should insist on: they pin the *narrowing* as behaviour, so a later code
change cannot silently widen `S1n` into `S1v1`.

### 9.2 Value agreement (rows must not contradict static reads)

`Math.abs(-1);globalThis.Math===Math` → `true`; `parseInt('3');globalThis.parseInt===parseInt` →
`true`; `globalThis.undefined===undefined && globalThis.NaN!==globalThis.NaN &&
globalThis.Infinity===1/0` → `true`; `globalThis.TypeError===TypeError` → `true`.
These four are the R1 floor (seed expression == static-read expression) for the four value families
(`Object`, a namespace, a numeric global, the literals) plus `TypeError`.

### 9.3 Order, shadowing and duplicates

| id | source | expected |
|---|---|---|
| T10 | `var Math=5;Object.keys(globalThis).join()` | `"globalThis,Object,TypeError,Infinity,NaN,undefined,Math"` — one row, at the binding's declaration position, no duplicate |
| T11 | `var Math=5;Math===5 && globalThis.Math===5` | `true` (binding ↔ row two-way, static path) |
| T12 | `var saved=globalThis;var globalThis=5;Object.keys(saved).join()==='globalThis,Object,TypeError,Infinity,NaN,undefined,saved' && typeof globalThis==='number' && globalThis===5 && saved.globalThis===5` | `true` — the `globalThis` binding adds no second self row |
| T13 | `var x=1;delete globalThis.x;var k=Object.keys(globalThis).join();k.indexOf('x')<0 && globalThis.x===undefined && x===1` | `true` |

### 9.4 Capacity, ceiling and the fragment exclusion

| id | source | expected |
|---|---|---|
| T14 | the all-demanded prelude (`Math;JSON;Number;Boolean;String;Array;ArrayBuffer;Uint8ClampedArray;Int8Array;Uint8Array;Int16Array;Uint16Array;Int32Array;Uint32Array;Float32Array;Float64Array;parseInt;parseFloat;isNaN;isFinite;EvalError;ReferenceError;SyntaxError;URIError;InternalError;RangeError;TypeError;Object;`) + 224 script bindings `v0…v223` + `Object.keys(globalThis).length` | `256` (`32 + 224`, exactly at the ceiling) |
| T15 | the same prelude + 225 script bindings + `Object.keys(globalThis).length` | `226` (`1 + 225`: seeding disabled, no assert, no halt) |
| T16 | `var a=Object.keys(globalThis).length;Math.abs(-1);(1,eval)('1');Object.keys(globalThis).length===a` | `true` (fragment added no rows) |
| T17 | `globalThis.hasOwnProperty('parseInt')===false && Object.keys(globalThis).join()==='globalThis,Object,TypeError,Infinity,NaN,undefined'`, and compile-only `parse("globalThis;")` has no function named `__compat_es5_numeric_call` / `__compat_es5_global_env_get` | `true` (I1: no numeric/env demand from `S1n`) |
| T18 | `parse("1;")` still has no `globalThis` constant and no `__compat_es5_intrinsic_bootstrap` (copied from `tests/javascript_es5_global_object_tests.rs:124-141`, `:231-248`) | `true` |

T16 is the fragment guarantee expressed as behaviour; a structural variant (asserting the fragment IR
contains no `__compat_es5_get_own_property` call keyed on the parent's `global_this_root`) may be added
using `tests/javascript_es5_eval_globals_wiring_tests.rs:37-67`, but the behavioural form is the one
that cannot be gamed.

### 9.5 The existing suites: what stays green and, precisely, why

The 9-test and 25-test suites were read in full at a300501 **[V]**; the decisive assertions that could
complete a targeted run are green at this HEAD **[T]** (§13.2), the rest are **[S]** pending.
`S1n` touches none of their expectations. The three assertions that a *demand* slice would have broken,
and that a *no-demand* slice leaves alone:

| existing assertion | file:line | why `S1n` leaves it green |
|---|---|---|
| five optional errors read `undefined` when unnamed | `javascript_es5_global_object_tests.rs:144-158` | `optional_errors_used` is untouched; no row ⇒ no member ⇒ same `undefined` |
| reassigned alias installs neither numeric nor env helpers | `:394-424` | `numeric_globals` untouched; `S1n` never writes a demand flag |
| split refusal keeps the private InternalError prototype | `javascript_es5_regexp_tests.rs:2995-3043` | `OptionalError::Internal` selection untouched ⇒ `split_fallback_private_proto_live` unchanged |
| `for-in` prefix is the static table | `javascript_es5_global_object_tests.rs:107-121` | `for-in` is a compile-time unroll; `S1n` does not touch `enumeration_keys`'s consumers |
| `hasOwnProperty('globalThis')`/`indexOf` before and after delete | `javascript_es5_global_this_tests.rs:83` | the self row and its delete are unchanged; no added key contains `globalThis` |

Regression floors (must stay green unchanged): `tests/javascript_es5_global_this_tests.rs` (9),
`tests/javascript_es5_global_object_tests.rs` (25), `tests/javascript_es5_global_binding_tests.rs` (19),
`tests/javascript_es5_eval_globals_wiring_tests.rs` (11). The `S1n` commit's receipt must be per-target
pass/ignore counts in the shape of `evidence/es5-plan-reconcile-20261226.md:73-79`.

---

## 10. Limitations, recorded before the slice (no overclaiming)

| id | limitation | pin answer | why `S1n` cannot fix it |
|---|---|---|---|
| L1 | **storage identity**: `var x` and `globalThis.x` are a slot plus a mirrored row; a write through an untracked receiver (parameter, derived alias, computed key) updates one and not the other | one `JS_PROP_VARREF` cell (P4) | needs S3 |
| L2 | **twelve globals stay out of the rows**: `Function`, `Date`, `RegExp`, `Error`, `eval`, `console`, `performance`, `print`, `gc`, `load`, `setTimeout`, `clearTimeout` — not first-class values in this realm (`Error`, `RegExp`, `Date` without its clock) or host-catalog names the CLI adds per source (`eval`, `load`, `Function`, `console`, `print`, `gc`, both timers) | all 44 installed (P3) | demanding host-catalog names on every route is not a frontend-local decision (`src/bin/pd-vm-compat-run.rs:20-40`); the rest need first-class values that do not exist |
| L2b | **four installed globals stay out of the rows**: `encodeURI`, `encodeURIComponent`, `decodeURI`, `decodeURIComponent` are realm-internal functions this frontend installs (`global_binding.rs:14-17`, demand at `reference.rs:1412`, value lowering `prelude/uri.rs`), yet they are absent from `PINNED_GLOBAL_KEYS` (`reference.rs:1197-1244`), so `for-in` already excludes them (`URI_GLOBALS_ABSENT_FROM_PIN`, `:1246-1251`, `:1556`). A row would make `Object.keys(globalThis)` enumerate a key the pin's object does not have, i.e. it would *create* a mismatch instead of fixing one | the pin has no URI globals at all | the choice is already made by the pinned prefix; recorded here because revision 1's "32 realm-internal values" wording implied a complete list and did not |
| L3 | **computed read freshness**: `globalThis[k]` returns the row, a bootstrap snapshot; after a write that did not mirror (L1) it can be stale | live cell | needs S2/S3 |
| L4 | **computed write sync**: `globalThis[k]=v` writes the row only | writes the cell (P4) | needs S2's symbolic dispatch or S3 |
| L5 | **additions are not bindings**: `globalThis.probe=41; probe` is a compile refusal `unknown local 'probe'` | `probe` becomes a global (P7) | needs an admission change on the name table, not an object change |
| L6 | **`for-in` is a compile-time unroll**: runtime-added properties never enumerate | runtime enumeration (P7/P8) | needs a real enumerator over rows (`Object.keys` already enumerates at run time) |
| L7 | **eval/Function vars are fragment-local** (`evidence/es5-plan-reconcile-20261226.md` R4) | a global `var` (P4) | fragment storage model, not the object; §5.2 keeps fragments from writing the parent's rows |
| L8 | **`var undefined`** stays refused with the message that says why (`reference.rs:2671-2679`) | legal | needs descriptors + a non-writable-ish `undefined` cell |
| L9 | **no property attributes** beyond `(w,e,c)`; `Object.defineProperty(globalThis, …)` is the pin's loose form (mqjs has no attribute bits, PIN `:2970-2985`) | same looseness | match, but stated: the pin is not ES5 here |
| L10 | **no global-object class brand**: `Object.prototype.toString.call(globalThis)` is `"[object Object]"` | same (P1/P9) | match |
| L11 | `this` at script scope is `null` | the pin's own answer is `null` (`tests/javascript_es5_global_object_tests.rs:62-67`) | match, pin-specific |
| L12 | **key order differs**: `Object.keys(globalThis)` starts with the self key (row 0, created before any seeded row) while `for-in` puts `globalThis` after `undefined`; and a script binding that shadows an installed name appears at its **declaration position**, not at the name's pinned position | pin order = stdlib table order (P8) | the self row is created at bootstrap before the seed loop; moving it needs a second allocation pass, and no consumer is known to depend on the position. Corrected from rev 1, which claimed a shadowing `var Object=5` is rewritten in place |
| L13 | **`for-in` over-approximates the row set**: `enumeration_keys` unrolls the full installable table (`reference.rs:1546-1563`), so a program that never demanded `Math` still hears `Math` from `for-in` while `hasOwnProperty('Math')` is `false`. `Object.keys` is the truthful one | one surface | a demand-aware `for-in` unroll would be a *lowering* change on the same static table; recorded as follow-up, not done here |
| L14 | **membership is program-relative**: the same language-level question (`'Math' in globalThis`) answers differently depending on whether the source used `Math` | one answer | that is the whole point of demand-gated installation; it is why §0.6 refuses the limited-P promotion |
| L15 | **no rows in fragments**: eval/`Function` code adds no own properties, so `(1,eval)('Math.abs(-1);1')` leaves the parent's `Object.keys` unchanged, while the pin's `eval` would install real globals | globals | fragment ownership rule (§5.2); L7's object-side counterpart |

`L1`, `L3`, `L4`, `L5`, `L6`, `L14` are the six that keep `API:globalThis` at D and `LANG:global_object`
at M.

---

## 11. Risks and stop conditions

| # | risk | anchor | mitigation |
|---|---|---|---|
| R1 | the seed expression diverges from the static-read expression (two answers for one property) | `reference.rs:231-572` vs `:1323-1367` | seed with the same lowering (`lower.expr(Ident)` at script scope); T4/§9.2 assert equality for the four value families |
| R2 | a duplicate row when a script binding shadows an installed name | `seed_global_property` early return + loop skip | §5.3 proof (iv) + T10/T12 |
| R3 | capacity/frame budget regression | `intrinsics.rs:1934-1948`, `lowerer.rs:956` | one formula, both consumers; the request-cell body does not move (§6.1); T14/T15 pin the boundary |
| R4 | a row write in fragment mode reaches the parent's object | `lowerer.rs:8071-8092`, `:10346-10350`, `:10463` | explicit `!fragment_mode()` on the gate **and** on the capacity (§5.2); T16 |
| R5 | `Object.keys` order drift vs the pinned prefix | `reference.rs:1197-1244`, `:1546-1563` | single table (`installed_row_names` reuses `PINNED_GLOBAL_KEYS` + `frontend_installs_global`); T1/T2 literals; L12/L13 record the two honest differences |
| R6 | overclaiming the row as the pin's object | plan `:202`, `:1253` | §0.6 (no promotion), §5.1 (absent-membership list), T7-T9 (negative pins) |
| R7 | a 257th row trips a guest assert | `object.rs:2382`, `:1938` | the fail-closed ceiling (§5.3); T14/T15 |

**Stop conditions.** Rewrite rather than widen if: (a) a seeded name turns out not to be installed in
some demand state (the table must shrink, not grow); (b) the seed loop cannot run before the binding
loop without changing `for-in`/`Object.keys` order (it can: the two loops touch disjoint name sets);
(c) `global_this_used` turns out not to be set by validation before `intrinsics::append` (it is: `:6435`
inside `script_needs_ordinary_realm`, called at `lowerer.rs:8604` before `:9981`); (d) any existing
suite pins `hasOwnProperty('parseInt') === false` *for a source that demanded `parseInt`* or an
`Object.keys(globalThis)` string — no suite does **[V]** (§9.5).

---

## 12. Recommendation

**Ship `S1n` (§5) as a behaviour-truthfulness slice, and promote nothing.**

* It is **three edits in two frontend files** — `reference.rs`: the guarded call in `instantiate`
  (`:2605`) plus `installed_row_names`/`seed_installed_globals`/`global_this_rows_enabled` next to
  `seed_global_property` (`:4030`); `intrinsics.rs`: `global_this_property_capacity` (`:1934`) — and
  **zero Core deltas** (§8).
* It changes two observable *classes* of answer — own-property membership (`hasOwnProperty`, `in`,
  `Object.keys`, and computed-read presence) for the realm values this program installed, from "script
  names only" to "installed ∪ script" — and nothing else: values, identity, `typeof`, shadowing, strict
  writes, static read/write/delete of script bindings and demanded globals all keep today's answers
  (§5.5, §9.5).
* Its cost is stated: one key node and one put per installed row, inside the init-cell budget; no realm
  growth at all, because it demands nothing (that is the difference from rev 1, and the reason five
  suites do not move).
* It is provable by literal strings (T1/T2) and by negative pins (T7-T9), so no reviewer has to trust a
  mechanism.
* **Label changes it justifies:** `LANG:global_object` stays **M**, and its note is corrected to
  *"the object exists and is identity-correct (FE `intrinsics.rs:1735`, `:3392-3421`); its own-property
  surface publishes the realm-internal values this program installed plus its script bindings; storage
  identity, computed-key routing, open-world additions and pin-complete membership are open"*.
  `API:globalThis` stays **D** with the §0.6 note. The stale "`globalThis` 实测 `unknown local`" sentence
  must be deleted from both plan lines in the commit that carries this evidence.
* **If no code delta is accepted this cycle**, the honest fallback is S0: no code, no promotion, keep
  both plan rows, and cite §3 + this document. `S1n` is what makes the *note* honest; it does not make a
  promotion defensible, and revision 1's limited-P recommendation was one claim too far.

---

## 13. Evidence

### 13.1 Measured witness (rev 1 probe, not re-run)

Binary: `pd-vm-compat-run` built from FE @ 077b3d2 into `targets/gobj-design-20261226`, invoked as
`pd-vm-compat-run <file>.js < /dev/null`; one prelude compile per process ≈ **5m21s** (unoptimized).

| # | source | result | what it settles |
|---|---|---|---|
| M1 | `print(typeof globalThis);` | `object`, then `vm halted` (5m21.2 s) | the plan row's premise is false: `globalThis` compiles and evaluates to the object at this HEAD |
| M2 | `print(Object.keys(globalThis).length); print(globalThis.hasOwnProperty('parseInt')); print('parseInt' in globalThis);` | **not obtained** (three statements exceeded the 15-minute per-run cap) | §1.3's row-set claims are anchor-derived, not measured. The set has exactly three producers (`intrinsics.rs:3412`, `reference.rs:2605`, `:3958`), none mentioning `parseInt`, so `hasOwnProperty('parseInt')===false` follows without a run |

No probe was re-run for rev 2; the compile cost above is why. Rev 2 adds no measured claim.

### 13.2 Existing-suite baseline at a300501 **[T]** — targeted, and partial by necessity

Two runs at this HEAD, `--offline --locked`, test profile:

```
cargo test --offline --locked --test javascript_es5_global_object_tests \
      -- --test-threads=4 global_object_standalone_optional_error_read_is_undefined \
         global_object_numeric_demand_preserved global_object_for_in_order_prefix \
         global_object_unknown_property_is_undefined
cargo test --offline --locked --test javascript_es5_global_this_tests -- --test-threads=1 \
      globalthis_property_is_enumerable_assignable_and_deletable
```

**Green, 0 failures, at a300501:**

| test | why it matters here |
|---|---|
| `global_object_numeric_demand_preserved` | the exact assertion `S1v1` breaks (§0.2): a reassigned alias installs no `__compat_es5_numeric_call` and no global environment |
| `global_object_for_in_order_prefix` | the static `for-in` prefix is the pinned table at this HEAD (§9.5, L13) |
| `global_object_unknown_property_is_undefined` | a name with no row still reads `undefined` (§9.1 T7/T8's mechanism) |
| `global_object_bare_and_property_identity`, `global_object_callee_json_stringify`, `global_object_callee_math_abs` | identity and demanded-namespace surfaces, from a full-suite attempt |

**Not obtained, and why:** the guest-execution tests
`global_object_standalone_optional_error_read_is_undefined` (five prelude compiles) and
`globalthis_property_is_enumerable_assignable_and_deletable` were started and abandoned because a single
in-process prelude compile at test profile exceeded **10 minutes** while the host was contended
(load average 7–12 on 8 cores; the same compile took ≈1 minute when the host was quieter). A full
`9+25` run was also started and abandoned after ≈50 minutes with six tests green and none failing.
Those two tests' *sources* are quoted in §9.5 and read in full **[V]**; their execution is **[S]
pending**, and the `S1n` commit's receipt must run them per-target.

### 13.3 Honesty note

`M1` is a probe, not a test receipt. §3's `[V]` markers are read-verified derivations from the anchors
named beside them; §13.2 is the only executed evidence in this file. A promotion of either plan row
still requires the §9 suite at the test profile with per-target counts.

---

## 14. Implementation checklist

```
# 1  installed table      reference.rs  installed_row_names + installed_now (reuse PINNED_GLOBAL_KEYS
#                         :1197-1244 + frontend_installs_global :1253-1307; no new table)
# 2  seeding helper/loop   reference.rs  seed_installed_globals next to seed_global_property (:4030)
#                         call it from instantiate's script branch, before the binding loop (:2605),
#                         guarded by global_this_used && !fragment_mode() && global_this_rows_enabled
# 3  capacity              intrinsics.rs:1934  = |I_now ∪ B| (fragment: unchanged; >256: 1+|B|)
#                         global_this_request_cells :1940 body unchanged (rows ride on capacity)
# 4  new suite             tests/javascript_es5_global_object_rows_tests.rs  (§9 T1-T18)
# 5  receipts              rows suite + 4 regression files, per-target counts
# 6  plan lines            .hermes/plans/…:202, :1253  (delete the stale "unknown local" claim,
#                         corrected M/D notes per §0.6, cite this document)
```

```text
rg -n 'fn seed_global_property|fn emit_global_property_put|fn enumeration_keys|fn frontend_installs_global' src/javascript/reference.rs
rg -n 'fn global_this_property_capacity|fn global_this_request_cells|fn global_this_root|fn append_put|fn append_reserve' src/javascript
rg -n 'assert_stmt.*256|fn append_put|fn append_reserve' src/javascript/prelude/object.rs
rg -n 'global_this_used|fragment_mode' src/javascript                      # every gate S1n must respect
rg -n 'globalThis' tests                                                  # existing floors before adding rows
```

Recorded but **not** proposed by this slice: any change to `for-in` lowering, to
`sync_global_this_property_binding`, to the eval `PinnedGlobals` layout, to `global_binding::Plan`, to
`construct.rs` gates, to any demand flag, or to any Core crate.

---

## 15. Revision log — review blocker → fix

| # | blocker (rev 1 defect) | fix in rev 2 | where |
|---|---|---|---|
| 1 | `S1a`'s `demand_installed_globals` forces all five optional errors and `numeric_globals |= 0b1111` whenever `global_this_used`, breaking `tests/javascript_es5_global_object_tests.rs:144-155` (`typeof` missing optional errors must be `undefined`) and `:411-422` (a reassigned alias must not install `__compat_es5_numeric_call`) | `S1a` is **deleted**. `S1n` writes no demand flag; rows exist only for values the program already installed, through an explicit `installed_now` table whose every entry is a *read* of a flag the bootstrap already consumed. The two tests are cited as the reason, and T17 pins "no numeric/env demand from `S1n`" as behaviour | §0.2, §5.1 (table + I1), §5.6, §9.5 |
| 2 | fragment seeding was not excluded: `scope == graph.script && global_this_used` is also true in a non-foreign fragment; `lower_script_statements → instantiate` at `reference.rs:863-871`; `emit_global_property_put` would write the parent's pinned `global_this` root | explicit `!fragment_mode()` on **both** the seed gate and the capacity formula, with the reachability anchors (`lowerer.rs:8071-8092`, `:9020`, `:10463`, `:10346-10350`) and the "why it is safe for eval/load fragments" argument (fragments keep every value answer and gain no membership; their bootstrap call is suppressed, so a fragment-seeded name could read a root the parent never built). T16 + L15 pin it | §5.2, §11 R4, §9.4 T16 |
| 3 | the order claims were false: the loop skips script-bound names, then `seed_global_property(only_if_present = false)` **appends**; no prior `Object` row exists to overwrite | order section rewritten: proof (v) that the put path is append-at-`header.count` (`object.rs:2243-2247`, `:2376-2395`, `own.index` semantics `:1193-1199`), the honest `Object.keys` order including shadowed names at their declaration position, corrected L12, and the new L13 (`for-in` over-approximates the row set) | §5.4, §10 L12/L13, §9.3 T10/T12 |
| 4 | capacity formula overcounted the `globalThis` key already inside `enumeration_keys` and could exceed `append_put`'s `count <= 256` (`object.rs:2382`) around 225 bindings; `request_cells` charges one 6+len key node, not per row | exact `rows = |I_now ∪ B|` (= `32 + |B| - |B ∩ I|` in the static case) with a five-step proof; the leading `1` removed; a fail-closed 256 policy and the 224/225 boundary; and the request-cell correction that the **body does not change** because the seeded key nodes are charged by `begin_node` (`lowerer.rs:5992-6011`, `:981-1006`) while `6 + len` covers only the bootstrap's uncharged self key | §5.3, §6.1, §11 R3/R7, §9.4 T14/T15 |
| 5 | non-claims missing: the four URI functions are installed realm-internal values absent from both the 32 and `L2`; `global_object_for_in_order_prefix` already records it; `OptionalError::Internal` selection changes `split_fallback_private_proto_live` and thus the caught `InternalError` shape; and the pin cite for `delete` was `:5661-5663` instead of the define path | new `L2b` for the URI four (with `URI_GLOBALS_ABSENT_FROM_PIN`, `reference.rs:1246-1251`, and T9); the InternalError/prototype consequence recorded as a first-class reason `S1v1` fails, citing `intrinsics.rs:1769-1771`, `:1784-1843`, `:1904-1931` and `tests/javascript_es5_regexp_tests.rs:2995-3043`; `delete` re-cited to `mquickjs.c:3084` (varref born detached) with `:3744-3767` and `:5661-5663` kept only for the closure-cell copy-out | §5.6, §10 L2b, §2 P6, §0.5 |

Also corrected in place, without a blocker: rev 1 had no executed evidence at all — §13.2 now records
the targeted baseline that was run at a300501 (and the two assertions that could not be completed, with
the reason); the "one table, two surfaces agree by construction" claim is withdrawn (§5.4, L13); and rev
1's §12 label recommendation is withdrawn (§0.6, §12).

---

## 16. Rev 3 — fixes after the second Grok review

Rev 3 keeps S1n, the verdict (`LANG:global_object` M, `API:globalThis` D) and the zero-Core
claim unchanged. It corrects the three issues the second review found before any code lands.

| # | second-review blocker | fix in rev 3 | where |
|---|---|---|---|
| B1 | `Boolean`'s `installed_now` was `boolean_used \|\| primitive_constructor_read`, but `Ident("Boolean")` always reads `boolean_constructor_root`, which exists only when `boolean_used`; a `.constructor`-only read publishes into `PRIMITIVE_CARRIER_STAGE_SLOT`, so `globalThis; (1).constructor;` would seed a missing root and assert | predicate narrowed to `boolean_used` **only**; the unsafe OR is deleted, the stage-slot distinction is stated at `intrinsics.rs:5849-5868`, and T19 adds the `.constructor`-only program as a negative witness (no Boolean row, no assert). `String` stays `string_namespace_used` only for the same reason; `Object` stays unconditional but drops the wrong `:3220-3233` cite and cites only the no-gate root at `reference.rs:275-300` | §5.1 table, §9 T19 |
| B2 | two blocker-5 anchors were still wrong: URI demand cited `reference.rs:1414-1416` (setTimeout comment) and `prelude/uri.rs:437` (mode comment); InternalError shape cited `intrinsics.rs:2528-2560` (cell accounting) | URI demand corrected to `reference.rs:1412` (`note_original(i + 6)`); `uri.rs` citation reduced to value lowering without a line claim; InternalError public-variant cite corrected to `tests/javascript_es5_regexp_tests.rs:2528-2553`, with the cell-accounting block named and excluded | §5.1 table, §5.6, §10 L2b |
| B3 (non-blocking) | case table said `indexOf('Object')` becomes `0` while T5 correctly expects `=== 1` | table corrected to `1` | §5.5 |

No source, test, Cargo, Core or skill file is touched by this revision; it is still a design-only
document. The new T19 is a test-plan entry, not a run receipt. The two guest-heavy baseline
assertions remain `[S]` exactly as §13 records them.
