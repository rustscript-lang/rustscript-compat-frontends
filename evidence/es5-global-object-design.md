# ES5 first-class global object / `globalThis` — minimal frontend slice

Status: **design spike, revision 1.** Read-only with respect to `src/`, `tests/` and `Cargo.*`: the only
file this task adds is this one. One CLI probe was executed against a build of this exact tree (§13);
no test suite was run.

| Tree | Identity | Cited as |
|---|---|---|
| Frontend | `worktrees/integration-es5-api` @ **077b3d2** (`integration/es5-api-20261219`) | **FE** |
| Oracle | `mquickjs-reference/pinned-6d4d7eb6` — `mqjs_stdlib.c`, `mquickjs.c`, `mquickjs_priv.h` (source present on this host) | **PIN** |
| Probe | `debug/pd-vm-compat-run` built from FE @ 077b3d2 into `targets/gobj-design-20261226` | **B** |
| Parser | `swc_ecma_parser-46.0.0` | **SWC** |

Markers: **[V]** read-verified in the tree; **[P]** read out of the pinned C sources; **[B]** measured with
the probe binary described in §13; **[S]** needs a build/test run to certify.

---

## 0. Verdict up front

1. **The plan row's premise is stale, and one half of it is simply wrong at this HEAD.**
   `.hermes/plans/2026-10-16_084508-es5-frontend-only.md:202` says *"无一等 global object，`globalThis`
   实测 `unknown local`"*, and `:1253` repeats *"本仓没有一等 global object … `globalThis` 实测报
   `unknown local`"*. At 077b3d2 a **demand-gated first-class `globalThis` object exists and runs**:
   FE `src/javascript/prelude/intrinsics.rs:1735` (`global_this_root`), `:3223-3245` (a `KIND_OBJECT`
   allocation inside the intrinsic bootstrap, `proto = Object.prototype`), `:3392-3425` (its
   self-reference row, attributes `(true,true,true)`), FE `src/javascript/reference.rs:3942`
   (`global_this_object_value`), and two committed suites — `tests/javascript_es5_global_this_tests.rs`
   (9 tests) and `tests/javascript_es5_global_object_tests.rs` (25 tests). Measured **[B]**:
   `typeof globalThis === "object"` (§13 M1). The claim that a promotion could rest on this probe is
   explicitly *not* made: §13 records what was and was not measured.
2. **What the plan row is *still* right about.** Global names are compile-time resolved: a bare name is
   either a script binding slot, a shared-environment entry, or a `NameHit::Builtin*` branch
   (FE `reference.rs:95-608`). The `globalThis` object is a **facade**, not the storage:
   * its own rows exist only for `globalThis` itself, for script-scope `var`/`function` names
     (FE `reference.rs:4030` `seed_global_property`, emitted from `instantiate`, FE `:2605-2609`), and
     for globals the source *statically wrote* (FE `:3958` `emit_global_property_put`);
   * a static `globalThis.<name>` read is lowered **away from the object** to the bare-name expression
     (FE `:1325-1365`), a static write is routed into the binding and *then* mirrored into a row
     (FE `:4171`, `:4373`), and `for (var k in globalThis)` is a **compile-time unroll** of
     `PINNED_GLOBAL_KEYS`+script names (FE `:1546-1600`).
   So the object is *reachable and identity-correct*, but it is not the record in which global
   variables live.
3. **The architecture-level part of `API:globalThis` (= D) is property identity, not the object's
   existence.** In the pin a global `var`/property pair is **one cell**: `JS_DefinePropertyInternal`
   gives every property of `ctx->global_obj` the `JS_PROP_VARREF` type (PIN `mquickjs.c:3123-3140`),
   `add_global_var` (PIN `:3121-3141`) hands closures that same cell, `OP_get_var_ref`/`OP_put_var_ref`
   read/write it (PIN `:5799-5840`), and `delete` detaches it (PIN `:5661-5663`, `:5808`, `:5834`) so
   the property disappears while the variable keeps its value. Our frontend has slot storage **plus**
   mirrored rows, so writes through *untracked* receivers (a parameter, a derived value) change one
   and not the other. No object row set fixes that; only one shared cell does.
4. **Therefore the defensible minimum is not "build a global object" but "make the object's
   own-property surface match the globals the frontend actually installs".** That is slice **S1**
   (§5): seed one own row per installed global name at script prologue, from the *same* expression the
   bare name yields, and raise the bootstrap row capacity. It changes observable answers
   (`Object.keys(globalThis)`, `hasOwnProperty`, `'x' in globalThis`, `Object.keys(alias)`), costs
   **three frontend edits** (one demand gate, one seeding loop, one capacity formula) and needs
   **zero Core deltas**. Its price is explicit: a program that mentions `globalThis` now installs the
   32-name realm-internal intrinsic set, because a row can only hold a value whose root the realm
   actually built (§5.1); the pin pays that price for *every* program.
5. **`S1` moves `LANG:global_object` (M) to a *limited P* over a closed enumerated domain and leaves
   `API:globalThis` at D.** The distinction is stated in §10 and is the whole point of this document:
   after S1 the object answers *membership and identity* like the pin, while *storage identity*
   (dynamic-key writes, untracked receivers, eval-created vars, demand-gated globals) stays open.
   S2/S3 in §5.3-§5.4 are the shapes that would close it, and S3 is the one that is genuinely
   architecture-level.
6. **Zero Core deltas, mandatory and optional (0/0).** The object, its rows, its permanent root, the
   reserve/grow path, the property helpers and the row seeding are all *guest-side* frontend IR
   (FE `prelude/intrinsics.rs`, `prelude/object.rs`, `reference.rs`). Core already executes this
   bootstrap today; S1 adds statements to a function Core already runs. No new host import, no new
   `Value`/`Map` payload, no new root entry in `RootLayout`, no change to `VmError`, frames, or bytecode.

---

## 1. What exists today, exactly

### 1.1 The object

```
FE prelude/intrinsics.rs:3191-3245   bootstrap allocates: allocate(carrier, KIND_OBJECT,
                                     proto = objects[0] /* Object.prototype */,
                                     capacity = global_this_property_capacity(lower), code 0, length 0,
                                     stage frame, root = global_this_root, entry)
FE prelude/intrinsics.rs:3392-3425   trusted_data(object, 0, "globalThis", object, (true,true,true))
FE prelude/intrinsics.rs:1735        global_this_root = performance_root + performance_used
FE prelude/intrinsics.rs:1934        global_this_property_capacity = 1 + script.scope.order.len()
FE prelude/intrinsics.rs:1940-1950   global_this_request_cells = RAW_HEADER + OBJECT_HEADER +
                                     capacity * OBJECT_CELLS_PER_PROPERTY + 6 + len("globalThis")
```

Consequences read off those lines:
* `[[Prototype]]` is the realm's `Object.prototype`, i.e. the pin's plain-object global
  (PIN `mquickjs.c:3679` `ctx->global_obj = JS_NewObject(ctx)`), so `hasOwnProperty`, `toString` and
  `in`-through-prototype work the way the pin's do **[V]**.
* `capacity` is a **starting** size, not a limit: `ObjectHelpers.reserve`
  (FE `prelude/object.rs:1909-2010`) grows the node, with `assert_stmt(not(lt(256, required)))`
  i.e. a 256-property ceiling (`:1926`, `:3169`). Adding a property therefore works at run time.
* Rows are `(writable, enumerable, configurable)` triples. The pin has **no attribute bits at all**
  (PIN `mquickjs.c:2970-2985` defines only `LOOKUP/RET_VAL/HAS_VALUE/HAS_GET/HAS_SET`), which is why
  the frontend's `(true,true,true)` and mqjs's "`defineProperty` ignores `writable:false`" (already
  recorded in the plan) agree.
* Demand gating is exact: no `globalThis` mention ⇒ no object, no self-key String, no rows
  (`global_this_request_cells` returns 0; asserted by `global_object_unmentioned_program_pays_nothing`
  at `tests/javascript_es5_global_object_tests.rs:123-141`).

### 1.2 The eight access paths (read-verified; §13 has the one run that was made)

| surface | implementation today | anchor |
|---|---|---|
| bare `globalThis` | `NameHit::BuiltinGlobalThis` → `root(carrier, global_this_root)` | FE `reference.rs:528-540` |
| `typeof globalThis` | runtime tag switch over the value; `Kind::Object` does not fold | FE `lowerer.rs:719-830` |
| static read `globalThis.<name>` | *specialized away from the object*: unmutated builtin → bare-name expression at script scope; own/unsure name → ordinary member read on the object | FE `reference.rs:1325-1365`, caller `lowerer.rs:1638`, `:5557` |
| static write `globalThis.<name> = v` | ordinary `__compat_es5_ref_put` **plus** a binding sync when the receiver is provably the global object and the row exists | FE `lowerer.rs:3706-3775`, `reference.rs:4171-4250`, `:4373-4460` |
| `delete globalThis.<name>` | the row is deleted; for writable globals the shared-environment entry is left alone (pin's detach) | FE `reference.rs:2739-2745`, `:4049-4100` |
| bare-name write `parseInt = 7` | shared-environment/`original` slot store, then `emit_global_property_put(..., only_if_present = true)` | FE `reference.rs:4520-4596`, `:4690-4716` |
| `for (var k in globalThis)` | compile-time unroll of `enumeration_keys` = pin prefix filtered to installed names, then script names | FE `:1508-1600`, `:1546-1563` |
| script `var`/`function` ↔ property | one row seeded per binding at instantiation, updated on every store | FE `:2605-2609`, `:4030-4046`, callers `:4562`, `:4590`, `:4705` |
| `Object.keys` / `hasOwnProperty` / `in` | ordinary object helpers over own rows (`__compat_es5_object_keys` code 266, `HAS_OWN_PROPERTY_CODE` 267, `h.has` for `in`) | FE `prelude/object.rs:4854`, `:5122`, `lowerer.rs:3523-3600` |

### 1.3 What the row set actually contains

Three producers, no others:

1. `globalThis` itself (`intrinsics.rs:3412-3421`);
2. every script-scope binding, seeded *before* its slot is declared (`instantiate` →
   `seed_global_property`, FE `reference.rs:2605-2609` / `:4030`);
3. globals the source statically wrote (`globalThis.parseInt = 7`, `parseInt = 7`, `delete g.x`).

Installed-but-never-touched globals (`Object`, `Math`, `parseInt`, the 9 typed arrays, `NaN`,
`Infinity`, `undefined`, …) have **no own row**, and that is observable: `hasOwnProperty('parseInt')`,
`'parseInt' in globalThis`, `Object.keys(globalThis)` and `globalThis[k]` all consult the row set, not
the compile-time name table (§2 P3, §13 M2). This is the single structural fact S1 changes.

---

## 2. Pin ground truth (what "first-class" means there)

| # | pin fact | anchor | literal answer |
|---|---|---|---|
| P1 | the global object is a **plain JS object** created with `JS_NewObject`, i.e. `[[Prototype]] = Object.prototype` | PIN `mquickjs.c:3679` | `globalThis.hasOwnProperty('globalThis') === true`, `globalThis.toString === Object.prototype.toString` |
| P2 | `globalThis` is a data property of it, value = the object, declared `JS_PROP_NULL_DEF("globalThis", 0)` where `JS_NULL` expands to `ctx->global_obj` | PIN `mqjs_stdlib.c:375-376`, `mquickjs.c:3562-3567` | `globalThis.globalThis === globalThis` |
| P3 | every stdlib global is installed at bootstrap into the same object | PIN `mquickjs.c:3553-3573` (`stdlib_init`) | 44-key enumeration order recorded by the frontend test `:114` |
| P4 | **every property of the global object is a `JS_PROP_VARREF` cell**; a data write to it writes the cell, not the property | PIN `mquickjs.c:3071-3140` | `var x=1; globalThis.x===1` and `globalThis.x=2; x===2` are the *same* storage |
| P5 | a global `var` declaration is *attached to the existing cell*: `add_global_var` reuses the property's `JSVarRef` and only throws `ReferenceError: global variable '…' must be a reference` when the existing property is **not** a varref — which is exactly what an ordinary property write creates (`JS_SetPropertyInternal` inserts `JS_PROP_NORMAL`, PIN `:3470`) | PIN `:3121-3141`, `:3470`, `:3071-3074` | stdlib globals are all varrefs (they are created by `stdlib_init` through the same define path), so `var parseInt = 1` *shares* their cell; a `globalThis.z = 1` followed by `var z` is the `ReferenceError` shape. Our frontend mirrors instead: `var parseInt` shadows as a script binding |
| P6 | `delete` on a varref property **detaches** it: the property disappears, the variable keeps its value, closures keep the old cell | PIN `:5661-5663`, `:3123-3134`, `get_var_ref` `:3744-3767` | `delete globalThis.parseInt` → `true`; `typeof globalThis.parseInt === 'undefined'`; `typeof parseInt === 'function'` |
| P7 | runtime-added properties are the same object's properties, so they enumerate, are deletable, and are visible to `Object.keys`/`in`/`for-in` | PIN P1+P4 | `globalThis.probe=41` ⇒ `'probe' in globalThis === true`, `Object.keys(globalThis).indexOf('probe')>=0` |
| P8 | `for-in` enumerates the object's own enumerable keys in insertion order (stdlib batch first, then script vars) | PIN P3 + frontend's recorded prefix | the literal prefix in `tests/javascript_es5_global_object_tests.rs:114` |
| P9 | the global object is not a distinct class: `Object.prototype.toString.call(globalThis) === "[object Object]"` | PIN P1 | n/a in the frontend: `Kind::Object`, plain object |

The frontend already reproduces P1, P2, P3 (for installed names, via specialization not rows), P6 (for
static `globalThis.<writable>` deletes), P8 (statically). It reproduces **neither P4** (one cell) **nor
P7's bare-name half** (a runtime-added property never becomes a resolvable global name — that is a
compile-time `unknown local`).

---

## 3. Case matrix: today vs pin

[V] = read-verified in the tree (these are all of §3's rows); one row only carrying **[B]** is the
§13 M1 measurement (`typeof globalThis`). Every row names the surface that decides it.

| case | today | pin | verdict |
|---|---|---|---|
| `typeof globalThis` | `"object"` **B** | `"object"` | match |
| `globalThis === saved` (nested) | true (`tests/javascript_es5_global_this_tests.rs:73-78`) | true | match |
| `globalThis.globalThis === globalThis` | true (self row) | true P2 | match |
| `globalThis.Object === Object`, `.Math === Math` | true (specialized) | true | match |
| `this` at script scope | `null` (`Kind::Null`) | `globalThis` (ES5/V8) or null — pin probe recorded as `this===null` in `tests/javascript_es5_global_object_tests.rs:62-67` | match (pin-specific) |
| `Object.keys(globalThis)` | rows only: `globalThis` + script names (+ statically written globals) **[V]** | the 44-key prefix + script vars P3/P7/P8 | **mismatch** (membership) |
| `globalThis.hasOwnProperty('parseInt')` | `false` **[V]** | `true` P3 | **mismatch** |
| `'parseInt' in globalThis` | `false` **[V]** | `true` P3 | **mismatch** |
| `var x=1; globalThis.x === 1` | true (seeded row) | true P4 | match |
| `globalThis.x = 2; x === 2` | true (static sync, `:4373`) | true P4 | match |
| `var g=globalThis; g.x = 3; x === 3` | true (alias tracked, `global_this_aliases`) | true | match |
| `function set(o){o.x=9;} set(globalThis); x` | `1` **[V]** — row written, binding not synced | `9` P4 | **mismatch** (untracked receiver) |
| `function f(){var s=globalThis; s.x=7;} f(); x` | `7` (nested alias tracked) | `7` | match |
| `var g = c ? globalThis : {}` then `g.x=1` | not an alias ⇒ row only, binding stale | synced P4 | **mismatch** (derived alias) |
| `globalThis[k]` read, `k='parseInt'` | `undefined` (no row) **[V]** | the function P3 | **mismatch** (computed read) |
| `globalThis[k] = 5`, `k='marker'`, `var marker=1` | row 5, `marker` stays 1 (**[V]**) | `marker === 5` P4 | **mismatch** (computed write) |
| `delete globalThis.parseInt` | `true`; `globalThis.parseInt` undefined; `parseInt` still callable (`tests/javascript_es5_global_object_tests.rs:251-303`) | same P6 | match |
| `delete g.parseInt` through alias | same (alias-tracked sites) | same | match |
| `delete globalThis[k]` (computed) | generic delete on the object (row only) | detach P6 | partial: property semantics match; binding unaffected either way |
| `globalThis.probe = 41; globalThis.probe` | `41` (reserve grows) **[V]** | `41` | match |
| `globalThis.probe = 41; typeof probe` | **compile refusal** `unknown local 'probe'` (FE `reference.rs:576-608`) | `"number"` P7 | **mismatch** (fail-closed) |
| `globalThis.probe` in `for-in` | absent (static unroll) **[V]** | present P7/P8 | **mismatch** (enumerating additions) |
| `for (var k in globalThis)` order | pin-prefix-filtered + script names, static | insertion order P8 | match for the closed set |
| `'x' in globalThis` after `delete globalThis.x` | `false` (row removed) | `false` P6 | match |
| `var globalThis = 5` in script scope | allowed; `globalThis === 5`, object row still self (`tests/javascript_es5_global_this_tests.rs:105-109`) | pin: var/property one cell ⇒ `globalThis` property *is* 5 | partial (matches the repo's recorded contract, not P4) |
| `function f(globalThis){…}` shadowing | allowed, no global object | same | match |
| `'use strict'; g.x = 1` where `x` is a script `var` | row + binding sync, no throw | row + binding, no throw (all attributes writable) | match |
| `globalThis.setTimeout` read when timers are demanded | timer value (`undefined` in this slice) — FE `reference.rs:1414-1420` | the C function | recorded gap, unchanged by S1 |
| `typeof globalThis.Date` when `Date` is never demanded | not installed ⇒ `undefined` | the constructor | recorded gap |
| eval-created `var` (`(1,eval)('var q=1;typeof globalThis.q')`) | `"undefined"` (fragment-local, `evidence/es5-plan-reconcile-20261226.md` R4) | `"number"` | **mismatch** (fragment vars are not globals) |
| `var undefined` at script scope | compile refusal: *"global name 'undefined' remains outside supported var redeclaration until global-object descriptors exist"* (FE `reference.rs:2671-2679`) | `var undefined` is a legal var decl (value `undefined`) | **mismatch**, and the message itself names the missing feature |

Rows marked *mismatch* are exactly the set §5 must either close (S1/S2/S3) or record (§10).

---

## 4. The three candidate designs, and what each really covers

### (a) "prelude `KIND_OBJECT` at a fixed root with own accessor/data rows for known global names whose get/set route to existing global slots"

**This is 80% delivered and is the design in the tree.** Root: `intrinsics.rs:1735`. Object:
`:3223-3245`. Rows: `reference.rs:4030` (script bindings) + `:3958` (statically written globals).
"Get/set route to the slots": for *script bindings* the route exists in both directions
(`sync_global_this_property_binding` reads/writes the slot or the shared environment; bare writes
mirror back). For *installed globals* there is **no row at all**, so no route.

| it covers | it fails |
|---|---|
| identity, `typeof`, nested resolution, shadowing | every own-property *query* over the installed set: `Object.keys`, `hasOwnProperty`, `in`, `Object.keys(alias)` |
| static reads/writes/deletes of script bindings and statically written globals | computed-key read/write on the object |
| the pin's delete-detach shape for writable globals | property ↔ variable identity for any write path the alias tracker does not see (parameter, derived alias, `eval`) |
| | runtime-added names never become bare-resolvable globals |

Data rows with **accessors** (a "router" row whose get/set calls the binding) would be a variant, but
the row helper writes payloads, not guest callbacks, and the pin has no accessors on the global
object at all (P3 is a varref data cell). Accessors would be inventing semantics the pin does not have.

### (b) "compile-time lowering of direct `globalThis.name` to global access, materializing `globalThis` only for identity/`typeof`"

**This is also already the tree's strategy** (`try_global_property_read`, FE `:1325-1365`; the write
path at `lowerer.rs:3706`). It is cheap, it is exact for the shapes it admits, and it is why
`globalThis.parseInt('42') === 42` works without any row.

| it covers | it fails |
|---|---|
| all *syntactically static* member shapes: read, write, delete, compound/update, call, `for-of` target | `globalThis[k]` (computed key, any value) |
| `var g=globalThis; g.x` when `g` is a *tracked* alias | `o.x` where `o` is any untracked receiver that happens to hold the global object |
| `for-in` prefix order | `Object.keys` / `hasOwnProperty` / `in` (they are not member expressions at all) |
| zero runtime cost when unmentioned | runtime-added properties; `eval`-created vars |

A compile-time design cannot be the answer to a *runtime* reflection question — that is the structural
limit of (b), and it is why the plan's "architecture-level" label was put on `API:globalThis`.

### (c) "a real object plus dynamic property routing" (the object as storage)

Not delivered, and it is the only design that can close the mismatches of §3. Its full form is S3
(§5.4): every global name's canonical cell **is** the object row, the compile-time specialization
disappears for names, and untracked writes become correct for free. Its cost is the real one:
`global_binding::Plan`'s slots/environment, the eval pinned layout, and the "original value"
reconstruction all currently assume frontend-owned slot storage.

---

## 5. Slice plan

### 5.1 S1 — installed-global rows (the slice this document recommends)

**Goal:** the object's own-property surface equals the set of global names the frontend installs *with a
realm-internal value*, and every row's value is the expression the bare name already yields. No new
helper, no new admission, no new root, no new host import.

**The constraint that decides the shape of this slice.** An intrinsic root index is a *monotone next
index* function (e.g. `number_namespace_root` = `array_method_table_root + 1`, FE
`intrinsics.rs:2018-2020`), not an optional handle: a gate that never fired has **no node** at that
index, and a `root(carrier, index)` read carries a root-kind assert (`pinned_root`'s own doc, FE
`intrinsics.rs:9-22`). So a row value can only be seeded for a name whose root the realm actually
allocated. That is exactly what `frontend_installs_global` (FE `reference.rs:1287-1310`) enumerates —
the **32** names whose values are realm-internal: `Object`, `Math`, `Number`, `Boolean`, `String`,
`Array`, `JSON`, the five optional error constructors, `TypeError`, `RangeError`, `ArrayBuffer`, the
nine typed arrays, `parseInt`, `parseFloat`, `isNaN`, `isFinite`, `Infinity`, `NaN`, `undefined`,
`globalThis`. It excludes the twelve names that are either not first-class values in this realm
(`Error`, `RegExp`, `Date` without its clock) or need a host catalog entry the CLI adds per source
(`eval`, `load`, `Function`, `console`, `print`, `gc`, `setTimeout`, `clearTimeout`).

**S1a. Demand the 32-name realm when `globalThis` is used.** A member query (`Object.keys(globalThis)`,
`'x' in globalThis`, `globalThis.hasOwnProperty(...)`, `globalThis[k]`) demands nothing today: only a
*static read* of a name runs `note_global_property_read` (FE `:1398-1490`) and selects its intrinsic.
So seeding values for the 32 names requires selecting their intrinsics first, with the same gate
writes that function performs:

```rust
/// S1: a program that observes the global object observes the globals it owns.
/// Select every realm-internal global the object will publish, exactly as a
/// static `globalThis.<name>` read would (reference.rs:1398-1490), so the rows
/// seeded by seed_installed_globals address roots this realm actually built.
/// Host-catalog names (eval/load/Function/console/print/gc/timers) stay out:
/// they are not installable on every route, and the frontend does not own them
/// as first-class values in this slice.
fn demand_installed_globals(lower: &mut Lowerer<'_>) {
    if !lower.global_this_used.get() {
        return;
    }
    lower.needs_ordinary_realm.set(true);
    lower.math_used.set(true);
    lower.json_used.set(true);
    lower.number_namespace_used.set(true);
    lower.string_namespace_used.set(true);
    lower.array_namespace_used.set(true);
    lower.array_constructor_used.set(true);
    lower.boolean_used.set(true);
    lower.array_buffer_used.set(true);
    for element in super::prelude::typed_array::Element::ALL {
        lower.typed_array_elements.set(lower.typed_array_elements.get() | element.bit());
    }
    lower.range_error_used.set(true);
    // numeric globals: parseInt, parseFloat, isNaN, isFinite
    lower.numeric_globals.set(lower.numeric_globals.get() | 0b1111);
    // optional error constructors: Eval, Reference, Syntax, URI, Internal
    for error in super::prelude::intrinsics::OptionalError::ALL {
        lower.optional_errors_used.set(lower.optional_errors_used.get() | error.bit());
    }
}
```

Call it once at the end of `script_needs_ordinary_realm` (FE `reference.rs:6405-6445`), after
`validate_statements` (`:6429`) — the point where validation has set `global_this_used` (`:7751`, and
the demand walk's `:6315`) and where the route decision that gates the whole bootstrap is made. The
bootstrap's own sizing reads the same gates afterwards (`lowerer.rs:9940-9975`, then
`intrinsics::append` at `:9981`), so a demand made here is visible to both the root layout and the
budget. The cost is stated in §5.2.

**S1b. One seeding loop in `instantiate`'s script branch.**
FE `src/javascript/reference.rs:2605-2609` currently reads

```rust
if scope == lower.graph.script && lower.global_this_used.get() {
    for id in &order {
        seed_global_property(lower, *id, out)?;
    }
}
```

(note: `order` is `graph.scope(script).order`, i.e. the script's own declarations, so this loop seeds
*only* source-declared names)

Insert **before** that loop, so insertion order is *the bootstrap self row, then the installed set,
then script names* (the pin's prefix order, with the self key already first — L12 records that one
difference):

```rust
// S1: the object owns one row per installed global name, so its own-property
// surface (`Object.keys`, `hasOwnProperty`, `in`, computed reads) answers the
// pin's membership instead of only the names this source happened to touch.
// Values come from the very expression the bare name yields, so a row cannot
// disagree with a static read; global_binding mirroring keeps them current
// (reference.rs:4520/4590/4705).
if scope == lower.graph.script && lower.global_this_used.get() {
    seed_installed_globals(lower, span, out)?;
}
```

with, next to `seed_global_property` (FE `:4030`):

```rust
/// Seed one own row per installed global name, in `enumeration_keys` order.
/// The value expression is the bare name lowered at script scope, i.e. exactly
/// what `globalThis.<name>` already returns through try_global_property_read,
/// so a row is a snapshot that matches every static read at bootstrap.
fn seed_installed_globals(
    lower: &mut Lowerer<'_>,
    span: swc_common::Span,          // script's first binding span, or DUMMY_SP
    out: &mut Vec<Stmt>,
) -> Result<(), ParseError> {
    let script = lower.graph.script;
    for name in enumeration_keys(lower) {
        // script-bound names are seeded by the caller in declaration order
        if lower.graph.scope(script).by_name.contains_key(&name) || name == "globalThis" {
            continue;
        }
        let ident = ast::Ident::new(name.as_str().into(), span, swc_common::SyntaxContext::empty());
        let saved = lower.active_scope;
        lower.active_scope = script;
        let lowered = lower.expr(&ast::Expr::Ident(ident));
        lower.active_scope = saved;
        let lowered = lowered?;                      // same fallible shape as :1356-1361
        let (value, mut setup) = lower.bind_temp(lowered.expr, span)?;
        out.append(&mut setup);
        let mut put = Vec::new();
        emit_global_property_put(lower, &name, Expr::Var(value), false, span, &mut put)?;
        out.append(&mut put);
        lower.clear_root(value, span, out)?;         // owns the temp exactly as :4044 does
    }
    Ok(())
}
```

Reuse notes that matter for correctness:
* `enumeration_keys` (FE `:1546-1563`) is **already** the one place that decides "which names are
  installed", and it is what `for-in` unrolls — reusing it makes `Object.keys(globalThis)` and
  `for (var k in globalThis)` agree on the **set** by construction (they differ only in the position of
  the self key, L12), which is the cheapest possible consistency proof.
* `emit_global_property_put(..., only_if_present = false, ...)` (FE `:3958-4028`) is the existing
  row-write helper with the existing `PUT_MODE_GENERAL` mode, key node, root clearing and
  strictness argument; nothing new is emitted.
* The value expression must be the *bare name* lowering, not `original_value`. `original_value`
  reconstructs a writable global's original (pre-mutation) intrinsic and is right for
  `seed_global_property`; for `Object`/`Math`/typed arrays/`NaN`/`Infinity`/`undefined` the bare-name
  lowering (`resolve_from`'s arms, FE `:231-560`) is the same expression a static read produces,
  which is the invariant S1 needs.
* `span` for `ast::Ident::new` comes from the script's first declaration span, or
  `swc_common::DUMMY_SP` when the script declares nothing; the resulting `ParseError` spans are
  diagnostic-only and never offset into source text.
* A *static* read still auto-demands its own intrinsic (`note_global_property_read`), so S1a adds no
  new capability to those shapes; it only makes the *member-query* surfaces see the same set.

**S1c. Capacity.**
FE `prelude/intrinsics.rs:1934`

```rust
fn global_this_property_capacity(lower: &Lowerer<'_>) -> i64 {
    1 + lower.graph.scope(lower.graph.script).order.len() as i64
}
```

becomes

```rust
/// One self row, one row per installed global name (enumeration_keys order),
/// and one per script binding. `ObjectHelpers.reserve` grows the node for
/// runtime additions, so this is only the bootstrap size.
fn global_this_property_capacity(lower: &Lowerer<'_>) -> i64 {
    1 + super::super::reference::installed_global_key_count(lower)
        + lower.graph.scope(lower.graph.script).order.len() as i64
}
```

where `installed_global_key_count` is `enumeration_keys(lower).len() - script_binding_overlap`
(one exposed constant instead of a second copy of the table). `global_this_request_cells`
(FE `:1940-1950`) recomputes from this function and needs no edit; the realm budget assertion in
`prelude/intrinsics.rs:2248` therefore stays exact. `RootLayout` (FE `:98`) is untouched: S1 adds
**no** permanent root, no entry, no pinned index — the object keeps the single `global_this` entry.

**S1d. Ordering and duplicates.** The seed loop runs before the binding loop and skips any name that
is also a script binding, so:
* `Object.keys(globalThis)` order = the self row (row 0), then the installed set in
  `enumeration_keys` order (`globalThis` skipped because the key already exists), then script names —
  i.e. P8's order with the self key moved to the front (L12);
* a script `var Object = 5` therefore overwrites the `Object` row value in place (row 0 key reused by
  `own` lookup) instead of appending a duplicate — same behaviour the existing
  `seed_global_property` already relies on.

**S1e. Nothing else changes.** Reads stay specialized (`:1325`), writes stay routed + mirrored
(`:4171`/`:4373`/`:4520`), delete stays as-is (`:4049`), `for-in` stays a static unroll. S1 is not
allowed to touch any of those; §9 pins them as regression floors.

### 5.2 What S1 changes, observably (literal)

| assertion | before S1 | after S1 |
|---|---|---|
| `Object.keys(globalThis).join()` | `"globalThis,x,…"` (self row + script names only) **[V]** | `globalThis` (the bootstrap self row, always first) then the pin prefix filtered to installed names, then script names |
| `globalThis.hasOwnProperty('parseInt')` | `false` **[V]** | `true` |
| `'parseInt' in globalThis` | `false` **[V]** | `true` |
| `'parseInt' in globalThis` after `delete globalThis.parseInt` | `false` | `false` (row deleted; still the pin's P6 answer) |
| `var a=globalThis; Object.keys(a).indexOf('Math')>=0` | `false` | `true` |
| `globalThis[j]` where `j='isNaN'` | `undefined` | the `isNaN` value, equal to `globalThis.isNaN` **S** (computed read now has a row to find) |
| `globalThis.notInstalled` | `undefined` | `undefined` (missing name, no row — unchanged) |
| code size of a `globalThis`-using program | rows = 1 + script names | + 32 rows, one key String node and one ~7-statement put each |
| realm size of a `globalThis`-using program | only the intrinsics the source itself demanded | **all 32 realm-internal intrinsics** (S1a) — the pin always installs them (P3); an *unmentioned* program still pays nothing (`global_object_unmentioned_program_pays_nothing`, tests `:123-141`) |

The last row of the table is the *cost*: a `globalThis`-using program pays one own row (7 heap cells,
`OBJECT_CELLS_PER_PROPERTY`) plus one UTF-16 key node per installed name. `global_this_request_cells`
already models both per row; S1 only changes the count. Nothing is paid by a program that never
mentions `globalThis` — the gate at `:2605` and `:1940` is unchanged.

### 5.3 S2 — dynamic-key routing (the follow-up that lifts the refusals; **not** in S1)

Only if the reviewer wants computed keys to be pin-correct rather than merely present:

* `globalThis[k]` read: emit a dispatch over the installed set — a chain of String comparisons on the
  materialized key, each arm returning the *bare-name* expression, default `undefined` (this is the
  same "closed world" trick `for-in` already uses, applied at run time). Blast radius: one lowering
  helper used by `lower_member_read`'s non-static-key arm; no new guest helper.
* `globalThis[k] = v` write, and `delete globalThis[k]`: must go through the same sync the static
  path uses, which in turn needs a *symbolic* binding selection from a runtime key — that is not
  expressible with today's emitter (`sync_global_this_property_binding` takes a `BindingId`, FE
  `:4373`). This half of S2 requires either an emitted if-chain per script binding (unbounded) or
  S3. Record it; do not half-do it.

### 5.4 S3 — the object as storage (architecture-level; **not** in this slice)

The real `API:globalThis` (D) closure. Sketch, deliberately not specified in detail here because it
cannot be done without reworking slot storage:

* every global name's canonical cell becomes the object row (`JS_PROP_VARREF` analogue): bare reads
  and writes compile to a row access, so untracked receivers, computed keys, aliasing and closures all
  agree for free;
* `global_binding::Plan`'s `mutated`/`initial` bitmask and `original_value` reconstruction survive only
  as *bootstrap* facts, not as the storage model;
* the eval pinned layout (`PinnedGlobals`) becomes a mapping name → row index instead of
  name → environment entry, and `__compat_es5_global_env_get/set` become aliases of the object
  get/put;
* the object must then exist whenever *any* global can be observed, which changes demand gating from
  "mentions `globalThis`" to "has a global" — a per-program cost this slice must not pay.

**Precise Core-delta answer for S3 too: still zero.** Row storage, varref semantics, detach-on-delete
and the closure cell are all guest-heap constructs; Core only ever sees guest `Map`/`Value` payloads.
The absent piece is *frontend value representation*, not a Core primer.

---

## 6. Ownership: capacity, roots, GC

| concern | today | after S1 |
|---|---|---|
| permanent root | one entry `global_this` (`intrinsics.rs:98`, `:1735`) | unchanged (no new entry) |
| bootstrap allocation | `capacity = 1 + script order` (`:1934`) | `1 + installed + script order` |
| cell accounting | `global_this_request_cells` (`:1940`) | recomputed from the same formula; realm budget assert at `:2248` stays exact |
| growth | `reserve` reallocates the node and refreshes addresses; ≤256 properties (`object.rs:1909-1930`, `:3169`) | unchanged; installed rows are seeded at bootstrap, so no reserve on the common path |
| GC ownership | the object is reachable from the permanent root frame (`root_enter`); key Strings are rooted while the put runs and cleared afterwards (`reference.rs:4044-4046` clears key/rhs/object) | unchanged: the loop must clear the key node per iteration (`emit → put` does it; the loop then clears only its temp value) |
| frames | rows are written in the intrinsic frame's stage (`stage` frame, `intrinsics.rs:3223`) and the prologue's script frame | the prologue seeds rows in the *script* frame, exactly like `seed_global_property` does today (`:4030-4046` uses `lower.bind_temp`+`clear_root`) |

One budget caveat to measure at implementation, not to guess: a realm that selects every intrinsic
and then mentions `globalThis` grows the bottom frame by `installed_count * OBJECT_CELLS_PER_PROPERTY`
(≈ 32 × 7 = 224 cells with the current `frontend_installs_global` set). `selected_root_capacity`
(FE `:1819-1830`) is a *frame* capacity, not a cell budget, so this grows `init_cells` only; if a
capacity witness is exact, rebaseline it in the same commit and record why (mirrors the R14 pattern in
`evidence/es5-own-this-design.md`).

---

## 7. Admission and error channel

* S1 adds **no** admitted syntax and **no** new diagnostic. Every row is emitted from constructs the
  frontend already admits (`ast::Expr::Ident` at script scope, the object helpers).
* Refusals stay where they are: unresolved bare names (`unknown local '{}'`, FE `reference.rs:576-608`;
  fragment flavour: "`{}` is not a global of the enclosing realm"), `var undefined`
  (`:2671-2679`), and the `for-in` shape gates (`:1519-1531`). S1 does not move any of them.
* Runtime errors stay guest `TypeError`s raised by the realm (`__compat_es5_ref_put`,
  `__compat_es5_delete_property`, `in` on a non-object). A row seed cannot raise: it is a
  `trusted_data`-shaped put with a bootstrap-capacity node.
* If the seed loop is ever reachable in *fragment* mode (it is not: it is inside `instantiate`'s
  `scope == script` branch, and a fragment's script scope is its own fragment), it must not seed:
  fragments address the enclosing realm's object through `pinned_root("global_this")` (FE
  `lowerer.rs:8010`) and must not write rows the parent owns. S1 keeps that property by construction;
  a test asserts it (§9.5).

---

## 8. Zero-Core-delta claim

**Mandatory: 0. Optional: 0.**

* the object is a guest `Map`-shaped heap node; its rows are guest cells; the root frame is guest
  state (`prelude/heap.rs` `root_enter`); Core executes IR, and S1 only adds `Let`/`Call`/`Assign`
  statements to functions Core already runs today;
* no new root entry ⇒ no new `RootLayout` key ⇒ no new catalog description ⇒ the fragment catalog
  contract (`runtime/eval.rs:112`, `:726-742`) is untouched;
* no new host import; no `Value`/`Map` payload change; no `VmError` variant; no frame-count change;
* the eval pinned layout (`PinnedGlobals`, `runtime/eval.rs:179-190`) is not touched by S1.

Explicitly *not* claimed: `VmError::Fatal`, entry parameters, external bindings, `function_index →
prototype_id`, `callable_for_prototype`. None moves.

---

## 9. Test plan

New suite `tests/javascript_es5_global_object_rows_tests.rs`, same `execute()`/`assert_guest_bool`
harness as `tests/javascript_es5_global_object_tests.rs:21-51`. Rows below are literal; every one is an
assertion this repository can check without a Node oracle (the shapes are pin-only, and the existing
global-object suite already avoids Node for them).

**9.1 Membership (the S1 movement)**

| id | source | expected |
|---|---|---|
| T1 | `var k='';for(var i in globalThis)k=k+i+',';globalThis.hasOwnProperty('parseInt')&&k.indexOf('parseInt,')>=0` | `true` |
| T2 | `var x=1;var k=0;Object.keys(globalThis).join()` compared with the literal string `"globalThis,Object,Number,Boolean,String,Array,Math,JSON,EvalError,RangeError,ReferenceError,SyntaxError,TypeError,URIError,InternalError,ArrayBuffer,Uint8ClampedArray,Int8Array,Uint8Array,Int16Array,Uint16Array,Int32Array,Uint32Array,Float32Array,Float64Array,parseInt,parseFloat,isNaN,isFinite,Infinity,NaN,undefined,x,k"` | `true` |
| T3 | `globalThis.hasOwnProperty('Math') && globalThis.hasOwnProperty('globalThis') && !globalThis.hasOwnProperty('nope')` | `true` |
| T4 | `('parseInt' in globalThis) && ('globalThis' in globalThis) && !('nope' in globalThis)` | `true` |
| T5 | `var a=globalThis; Object.keys(a).indexOf('ArrayBuffer')>=0 && Object.keys(a).indexOf('globalThis')>=0` | `true` |

T2's literal is the for-in test's prefix (`tests/javascript_es5_global_object_tests.rs:114`) minus the
twelve names this frontend does not install (`Function, Date, RegExp, Error, eval, console,
performance, print, gc, load, setTimeout, clearTimeout`), re-ordered with the self key first (L12), and
followed by the two script names the source declares. **T1 and T2 must agree on the set** — that is the
"one table, two surfaces" check S1 buys; the only permitted difference between them is the position of
`globalThis`.

**9.2 Value agreement (rows must not contradict static reads)**
`globalThis.hasOwnProperty('parseInt') && globalThis.parseInt === parseInt` → `true`;
`var j='isNaN'; typeof globalThis[j]==='function' && globalThis[j]===globalThis.isNaN` → `true`
(this is the computed-read *presence* case S1 does fix; it does not claim post-mutation freshness,
§10 L3).

**9.3 Identity and prototype (floors)**
`globalThis.globalThis===globalThis && globalThis.Object===Object && globalThis.toString===Object.prototype.toString`
→ `true`. `globalThis.hasOwnProperty('toString')===false` → `true` (row set is own-only).

**9.4 Script binding ↔ row, still two-way for static paths (floors)**
`var x=1;globalThis.x===1 && (globalThis.x=2, x===2)` → `true`;
`var g=globalThis; g.x=3; x===3` → `true`; `function f(){var s=globalThis;s.x=7;}f(); x===7` → `true`;
`delete globalThis.parseInt; typeof globalThis.parseInt==='undefined' && typeof parseInt==='function'`
→ `true`; `globalThis.probe=41; globalThis.probe===41 && ('probe' in globalThis)` → `true`.

**9.5 Boundaries S1 must not cross**
* fragment: `var ir = parse("(1,eval)('typeof globalThis')")` style test — the fragment compiles and
  the parent publishes the layout; assert the fragment's IR contains **no** row-seeding function
  (`seed_installed_globals` is not emitted in fragment mode; anchor: `instantiate` is parent-only,
  but the test makes the property explicit). Reuse the harness in
  `tests/javascript_es5_eval_globals_wiring_tests.rs:37-67`.
* demand: `compile_javascript_es5_source("1;")` still has no `globalThis` constant and no
  `__compat_es5_intrinsic_bootstrap` (the existing assertions `:123-141`, `:394-410`, copied).
* unknown property: `typeof globalThis.notInstalled==='undefined'` unchanged (`:86-91`).

**9.6 Regression floors (must stay green unchanged)**
`tests/javascript_es5_global_this_tests.rs` (9), `tests/javascript_es5_global_object_tests.rs` (25),
`tests/javascript_es5_global_binding_tests.rs` (19), and the demand/alias assertions in
`tests/javascript_es5_eval_globals_wiring_tests.rs` (11). The S1 commit's receipt must be
`cargo test --test javascript_es5_global_object_rows_tests --offline --locked -- --test-threads=4`
plus those four files, per-target, with the pass/ignore counts recorded exactly as the plan's
reconciliation does (`evidence/es5-plan-reconcile-20261226.md:73-79` style).

---

## 10. Limitations, recorded before the slice (no overclaiming)

| id | limitation | pin answer | why S1 cannot fix it |
|---|---|---|---|
| L1 | **storage identity**: `var x` and `globalThis.x` are a slot plus a mirrored row; a write through an untracked receiver (`set(globalThis)` param, derived alias, computed key) updates one and not the other | one `JS_PROP_VARREF` cell (P4) | needs S3 |
| L2 | **twelve globals stay out of the rows**: `Function, Date, RegExp, Error, eval, console, performance, print, gc, load, setTimeout, clearTimeout` — they are either not first-class values in this realm (`Error`, `RegExp`, and `Date` without its clock) or need a host-catalog entry the CLI adds per source name (`eval`, `load`, `Function`, `console`, `print`, `gc`, both timers), so they cannot be demanded for every `globalThis` program; `Object.keys`/`hasOwnProperty`/`in` miss them even after S1 | all 44 are installed (P3) | demanding host-catalog names on every route is not a frontend-local decision (the catalog is chosen per source by the CLI, `src/bin/pd-vm-compat-run.rs:20-40`); the remaining four need first-class values that do not exist yet |
| L3 | **computed read freshness**: `globalThis[k]` returns the row, which is a bootstrap snapshot; after a write that did not mirror (L1) it can be stale | live cell | needs S2/S3 |
| L4 | **computed write sync**: `globalThis[k]=v` writes the row only | writes the cell (P4) | needs S2's symbolic dispatch or S3 |
| L5 | **additions are not bindings**: `globalThis.probe=41; probe` is a compile refusal `unknown local 'probe'` | `probe` becomes a global (P7) | needs the compile-time name table to accept open-world names — a *frontend admission* change, not an object change |
| L6 | **`for-in` is a compile-time unroll**: runtime-added properties never enumerate | runtime enumeration (P7/P8) | needs a real enumerator over rows (possible later: `Object.keys` already enumerates rows at run time) |
| L7 | **eval/Function vars are fragment-local** (`evidence/es5-plan-reconcile-20261226.md` R4) | a global `var` (P4) | fragment storage model, not the object |
| L8 | **`var undefined`** stays refused with the message that says why (FE `:2671-2679`) | legal | needs descriptors + a non-writable-ish `undefined` cell |
| L9 | **no property attributes** are modelled beyond the `(w,e,c)` triple; `Object.defineProperty(globalThis, …)` semantics are the pin's loose ones (mqjs has no attribute bits, PIN `:2970-2985`) | same looseness | match, but must be *stated*: the pin is not ES5 here |
| L10 | **no global-object class brand**: `Object.prototype.toString.call(globalThis)` is `"[object Object]"` | same (P1/P9) | match |
| L11 | `this` at script scope is `null`, not the global object | the pin's own answer is `null` (recorded `:62-67`) | match, pin-specific |
| L12 | **key order differs in one position**: `Object.keys(globalThis)` starts with the self key (it is row 0, created before any seeded row), while `for-in` (static pin list) and the pin put `globalThis` after `undefined` | pin order = stdlib table order (P8) | the self row is created at bootstrap, before the seed loop; moving it would need a second allocation pass, and no consumer is known to depend on the position |

None of these is Core-blocked. L1/L4/L5/L6 are the four that keep `API:globalThis` at D.

---

## 11. Risks and stop conditions

| # | risk | anchor | mitigation |
|---|---|---|---|
| R1 | the seed loop's value expression diverges from the static-read expression for one name (two answers for one property) | `reference.rs:231-560` vs `:1325-1365` | seed with the *same* lowering (`lower.expr(Ident)` at script scope) and assert T2/T9.2 equality for `parseInt`, `Math`, `ArrayBuffer`, `undefined` |
| R2 | duplicate rows when a script binding shadows an installed name (`var Object=5`) | `own` lookup in `emit_global_property_put` | explicit skip of script-bound names in the seed loop (§5.1 S1c) + test |
| R3 | capacity/frame budget regression | `intrinsics.rs:1819-1830`, `:1934`, `:2248` | one formula, both consumers; measure `init_cells` delta at implementation and rebaseline any exact witness in-commit |
| R4 | row seeding in fragment mode writes the parent's object | `lowerer.rs:7993`, `:8010` | S1 stays inside `instantiate`'s `scope == script` branch; §9.5 asserts the fragment IR has no seeding |
| R5 | `Object.keys` order drift vs the pinned prefix | `:1546-1563`, test `:114` | single table (`enumeration_keys`); T2 pins the literal string |
| R6 | overclaiming the row on the strength of S1 | plan `:202`, `:1253` | §10 is part of the deliverable; the recommendation in §12 is explicit about which label moves and which does not |

**Stop conditions.** Stop and rewrite this document rather than widen the slice if: (a) a seeded name
turns out to be *not* installed by the frontend in some demand state (the table must shrink, not grow);
(b) the seed loop cannot run before the binding loop without changing for-in/`Object.keys` order;
(c) `global_this_used` turns out not to be set by validation before `intrinsics::append` (it is set in
`script_needs_ordinary_realm`/`validate_statements`, FE `:6429`/`:7751`, so this is a read-check);
(d) any existing suite pins `hasOwnProperty('parseInt') ===
false` or an `Object.keys(globalThis)` string — that would mean the tree already encodes the facade
as intended behaviour and S1 must be re-argued, not pushed.

---

## 12. Recommendation

**Smallest slice that moves `LANG:global_object` without overclaiming: S1 (S1a + S1b + S1c), plus the
test suite in §9.**

* it is **three edits in two frontend files** (`reference.rs`: the demand gate at the end of
  `script_needs_ordinary_realm` + the seed loop/helper; `intrinsics.rs`: the capacity formula) and
  **zero Core deltas**;
* its cost is stated, not hidden: a `globalThis`-mentioning program installs the 32 realm-internal
  intrinsics (§5.2), which the pin installs unconditionally for every program and this frontend
  installs only under this demand;
* it changes four observable answers (`Object.keys`, `hasOwnProperty`, `in`, computed-read presence)
  from "script names only" to "the installed set", which is precisely the part of the row's wording
  — *"globalThis、全局属性与var绑定关系"* — that the object can honestly own today;
* it is provable by a literal string comparison (T2) and by agreement with the existing for-in
  unroll, so no reviewer has to trust a mechanism;
* **it does not claim `API:globalThis`.** Storage identity (L1/L4), additions (L5), dynamic
  enumeration (L6) and eval-created globals (L7) stay open and are listed as such.

**Suggested label changes after an S1 receipt:** `LANG:global_object` M → *limited P* with the
closed-world domain spelled as "identity, `typeof`, shadowing, strict writes, static read/write/delete
of script bindings and installed globals, own-property membership for the installed set, pinned
`for-in` prefix". `API:globalThis` stays **D** and its note is corrected to: *"the object exists and
is identity-correct (FE `intrinsics.rs:1735`, `:3223-3425`); what is missing is property↔variable
identity (pin `JS_PROP_VARREF`), computed-key routing and open-world additions"*. The stale sentence
"`globalThis` 实测 `unknown local`" must be deleted from both plan lines in the same commit that
carries this evidence (§13 is the receipt).

**If a code delta is rejected for this cycle**, the honest fallback is S0: *no code at all* — keep
`LANG:global_object` at M, replace the plan row's stale prose with the §3 matrix and this document's
reference, and do not promote either row. S1 is what makes a promotion defensible; nothing about the
current tree warrants one on its own.

---

## 13. Measured witness (probe)

Binary: `cargo build --bin pd-vm-compat-run --offline --locked` from FE @ 077b3d2 into
`targets/gobj-design-20261226` (debug, unoptimized frontend), invoked as
`pd-vm-compat-run <file>.js < /dev/null`. One compile of the prelude per process: **≈ 5m21s** measured
on the first probe, which is why this section is deliberately small. This is a *probe*, not a test
receipt; §9's suite is the receipt a promotion needs.

| # | source handed to the CLI | result | what it settles |
|---|---|---|---|
| M1 | `print(typeof globalThis);` | `object`, then `vm halted` (5m21.2 s wall on an idle host) | **the plan row's premise is false**: at 077b3d2 `globalThis` compiles and evaluates to the object, so "`globalThis` 实测 `unknown local`" is a stale observation (it described the pre-`d7e33ab` tree). Everything in §1.1 is confirmed by this one line |
| M2 | `print(Object.keys(globalThis).length); print(globalThis.hasOwnProperty('parseInt')); print('parseInt' in globalThis);` | **not obtained.** The unoptimized CLI needs ≈5.3 min per frontend compile for a one-statement program and did not finish a three-statement program inside the 15-minute per-run cap; a 24-statement script also timed out. | the membership claims in §1.3 and §3 are **[V]** anchor-derived, not measured. The row set has exactly three producers (`intrinsics.rs:3412`, `reference.rs:2605`, `:3958`), and none of them mentions `parseInt`, so `hasOwnProperty('parseInt')===false` follows without a run. No promotion may cite this document as a run receipt |

Honesty note, because it decides how this document may be used: `M1` is a *probe*, not a test
receipt, and it is the only measured row. §3's `[V]` markers are read-verified derivations from the
anchors named beside them, and the §9 suite is what a plan promotion has to run — at the test profile
(`opt-level = 2`, `Cargo.toml` `[profile.test]`, documented as ≈7.7× faster than the debug route),
with `--offline --locked` and per-target pass/ignore counts, exactly in the shape of
`evidence/es5-plan-reconcile-20261226.md:73-79`.

---

## 14. Implementation checklist

```
# 1  demand gate          reference.rs  demand_installed_globals at the end of
#                         script_needs_ordinary_realm (:6405-6445), after validate_statements (:6429)
# 2  helper + loop        reference.rs  seed_installed_globals next to seed_global_property (:4030)
#                         call it from instantiate's script branch, before the binding loop (:2605)
# 3  capacity formula     intrinsics.rs:1934  (+ installed count), request cells :1940 recomputes
# 4  new suite            tests/javascript_es5_global_object_rows_tests.rs  (§9)
# 5  receipts             rows suite + 4 regression files, per-target counts recorded
# 6  plan lines           .hermes/plans/…:202, :1253  (delete the stale "unknown local" claim,
#                         label changes per §12, cite this document)
```

```text
rg -n 'fn seed_global_property|fn emit_global_property_put|fn enumeration_keys' src/javascript/reference.rs
rg -n 'fn global_this_property_capacity|fn global_this_request_cells|fn global_this_root' src/javascript/prelude/intrinsics.rs
rg -n 'fn append_put|fn append_reserve|fn append_keys' src/javascript/prelude/object.rs
rg -n 'global_this_used' src/javascript                    # every demand gate S1 must respect
rg -n 'globalThis' tests                                   # existing floors before adding rows
```

Recorded but **not** proposed by this slice: any change to `for-in` lowering, to
`sync_global_this_property_binding`, to the eval `PinnedGlobals` layout, to `global_binding::Plan`,
to `construct.rs` gates, or to any Core crate.
