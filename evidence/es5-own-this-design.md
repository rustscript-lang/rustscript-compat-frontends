# ES5 own-`this` in non-strict source functions (CEW-54)

Status: **design spike, revision 2**. Read-only: no cargo, no build, no test run; the only file written
is this one. Every claim below is a *read* of the checkouts under `worktrees/integration-es5-api`, or a
quotation of a pin probe already recorded in `evidence/es5-function-load-runtime-design.md`.

Revision 2 answers a build-plan review that rejected revision 1 on three blockers (§0.1). The enabling
edit (C1) and the semantic contract are unchanged; **C2 is redesigned** from "make every sloppy primitive
write a no-op" to a **`this`-only Put mode**, **C2's dependency on a foreign-body strict bit is named and
fixed** (C2c), and **§13's test plan is rewritten** so that rows which legitimately stop refusing become
*positive* coverage instead of look-alike refusals.

| Tree | Identity | Cited as |
|---|---|---|
| Core | `rustscript-lang/rustscript` PR #53 head **42338480** (`~/.cargo/git/checkouts/rustscript-ab116a0775a56744/4233848`) | **CORE** |
| Frontend | `worktrees/integration-es5-api` @ **eedd622** (pin 42338480) | **FE** |
| Oracle | pinned mquickjs `pinned-6d4d7eb6/mqjs` — **binary not present on this host**; pin facts are quoted from the recorded probes, never re-run | **PIN** |
| Parser | `swc_ecma_parser-46.0.0` | **SWC** |

Markers: **[V]** read-verified in the tree; **[P]** a pin probe recorded in
`evidence/es5-function-load-runtime-design.md` §2.2; **[E]** measured on this host in Node/V8 26.7
(**an ES5-conformant reference, explicitly not the pin**); **[S]** unproven by reading — needs a build.

---

## 0. Verdict up front

1. **The `this` binding is already delivered end to end; only the gate is missing.** A source function is
   emitted with the physical contract `(Carrier, env: Int, this: JsValue, args: Array<JsValue>, mode: Int)
   -> Completion` and `lower.function_this` is bound to that `this` parameter slot for the whole body
   (FE `src/javascript/lowerer.rs:10662-10667`, `:10680`, `:10716`; consumer FE `:6007-6023`). A
   `Function(…)` body binds the *same* slot from `compat_eval::foreign_receiver` (FE `:8187-8245`).
   Call sites already pass a receiver (bare call → `undefined`, method call → the base, `.call/.apply` →
   the `thisArg`, `new` → the fresh instance). So `this` **lowers today**; what refuses it is one
   string in one pre-pass.
2. **The refusal is a single arm:**
   `ast::Expr::This(this) if self.activation_local => refuse_activation(span, "P0 non-strict functions
   reject own this observations")` at **FE `src/javascript/reference.rs:2112-2115`**, inside
   `SourceScan` (the "admit only activations independent of unimplemented sloppy call context" pre-pass,
   FE `:1744-1783`), reached from `collect_function` at **FE `src/javascript/lowerer.rs:8913-8915`** for
   every **non-strict** source function. `admission.rs` itself *allows* `this`
   (FE `src/javascript/admission.rs:912`).
3. **"Own this observations" = any `swc_ecma_ast::ThisExpr` inside the root activation's own
   statements**, i.e. `ast::Expr::This` anywhere in the body except inside nested functions (the scan
   skips nested activations, FE `:2089-2108`, and each nested one is scanned by its own `collect_function`
   call). It covers all five shapes: bare read (`return this`), member read (`this.k`), simple write
   (`this.k = v`), compound/update (`this.k += v`, `this.k++`), and `this` as a callee base (`this.m()`).
4. **Every member shape converges on the two runtime-dispatched Reference helpers**
   `__compat_es5_ref_get` / `__compat_es5_ref_put`, which branch on the receiver's **runtime tag**, not on
   the compile-time kind: Get has OBJECT/STRING/NUMBER/BOOLEAN arms and a TypeError arm for
   null/undefined (FE `src/javascript/prelude/object.rs:2825-2933`); Put is OBJECT-only and raises a
   TypeError for every other tag (FE `:3738-3743`). That is why deleting the refusal is *safe* rather
   than merely permitted: the static kind `Kind::Object` that `this` carries is a route selector, not a
   dereference claim (the record's base is a raw JsValue; `e.base` is only reached after `tag_is`).
5. **The one real runtime gap is Put on a non-object `this`.** ES5 sloppy *ignores* the write (the
   temporary wrapper is discarded); our helper throws a TypeError in both modes. The fix must be
   **`this`-only**: `__compat_es5_ref_put` gains one trailing `mode: Int` formal; `mode = 1` (emitted
   only by the five member-write shapes whose base is syntactically `this`) selects
   "sloppy + primitive tag → success no-op", while `mode = 0` — passed by *every* other call site —
   keeps today's TypeError byte-for-byte. Revision 1's C2 rewrote the shared arm instead; the pins the
   review cited turn out to be emitter-guarded and never reach the helper (§0.1 B1), so a helper-wide
   change would have shipped a general-Put contract change with **no** test able to certify it. All
   write shapes must carry the mode, not just simple assignment: compound/update share one Put
   (`primitive_assignment.rs:1009-1032`) and `this[x]` writes route through `primitive_key.rs`
   (§6 C2.2).
6. **Semantics decision: identity `this`, no ToObject, no global substitution.** The pin already proves
   identity for primitives: `var f = Function("return this"); f.call(42)` → `42` **[P, §2.2]** — which is
   precisely what the delivered physical contract does for the same source. ES5/V8 boxes the primitive
   and substitutes the global object; the pin does not (the measured V8 column in §5 shows the
   contrast). Adopting identity keeps **pin parity for every probed shape**, costs **zero emitter work**,
   and is the only option that cannot silently answer a wrong *object*.
7. **Zero Core deltas, mandatory or optional.** Nothing in this slice crosses the Core boundary: `this`
   is an ordinary guest JsValue in a local slot, the dispatch switch is guest-side, and the fragment entry
   stays zero-arity (`this` arrives through module state + `foreign_receiver`, as already shipped). The
   `mode` formal is a parameter of a guest prelude function, and the `this`/`this`-write routing is
   frontend lowering.
8. **A strict `Function` body must not inherit the sloppy mode.** `lower_foreign_function_body` never
   publishes the wrapper's own `'use strict'` directive into `lower.enclosing_strict` (FE
   `lowerer.rs:8187-8245`; the field is initialized `false` at FE `:8481` and only source bodies replace
   it, FE `:10725`). Today that is invisible because every primitive Put throws; the moment C2 selects a
   *sloppy* no-op, `Function("'use strict'; this.k=1").call(42)` would silently stop throwing (§6 C2c).
9. **What remains unexpressible after this slice** (honestly): `typeof this === "object"` for a primitive
   receiver (needs ToObject → Number/String/Boolean **wrapper object kinds** that the realm does not have,
   and which the pin does not want); global-object substitution for the no-receiver case (frontend-only,
   but contradicts (6) and is unprobed); `new f()` on a **`Function`-made** function (the recorded R12
   fail-closed `TypeError`, an F4 item, not CEW-54); a primitive-base write whose base is **not**
   syntactically `this` (a `this` value copied into a binding keeps the general TypeError, §6 C2.4);
   ES5's prototype-setter invocation on the discarded temporary wrapper (never modelled here, and the
   general path throws today too). None of those is Core-blocked.

### 0.1 Blocker closure (revision 1 → revision 2)

| # | reviewer objection | how revision 2 closes it | where |
|---|---|---|---|
| B1 | C2 rewrote the non-object arm of `__compat_es5_ref_put` for **every** sloppy property write, including shapes that require a TypeError for a non-`this` primitive receiver (string-length `:4147`, `:4706`, `:4722`, `:4730`, `:4738`; `primitive_key_tests:124`; the shared compound/update Put at `primitive_assignment.rs:863-869`, `:1009`) | `__compat_es5_ref_put` keeps its general arm; a trailing **`mode: Int`** formal is added and only the five `this`-member write shapes emit `mode = 1`. `mode = 0` (every other site) reproduces today's TypeError exactly. The emitter derives the mode from the **syntax** of the member's base, never from the runtime tag. *(Reading correction: the cited `.length=` rows are raised by `emit_array_length_store`'s own receiver-tag guard (FE `:4519-4521`) and the `null.x` row by the proven-nullish emitter, so neither reaches the helper; they are regression floors, not discriminators. The shape the mode actually protects is a non-`this` dynamic base such as `f().k = 1`, which does reach the helper — see §6 C2 reason 1 and W11.)* | §6 C2, §6 C2.2, §10.8, §13.4 |
| B2 | C2 also changed strict `Function` bodies: `lower_foreign_function_body` never copies `scope.strict` into `enclosing_strict`, so `Function("'use strict'; this.k=1")` stamps `reference.strict = false` and would take the new sloppy no-op | new **C2c** publishes `lower.function_own_strict(body)` as `enclosing_strict` for the foreign wrapper (save/restore like `append_source_function`), plus witness **W13** (strict foreign body → TypeError) and **W13b** (sloppy foreign body → no-op), and the blast-radius list for the same bit (string-literal codec FE `:5870`) | §3.1, §6 C2c, §9 W13 |
| B3 | test substitutions did not preserve refusal: `pat()` ignores `Pat::Ident` (FE `:2393-2398`) and `identifier()` only fires on identifier *expressions* (FE `:1881-1888`), so `var eval` / `var arguments` declarators never refuse; substituting them for the nested-activation and member-shaped rows silently drops that coverage; and the `reference.rs:10244-10297` unit test keeps `return this` in a nested getter, making "nested skipped" vacuous once C1 lands | §13 retargets rows that legitimately stop refusing into **positive** coverage (nested activation admitted and the member `this` read admitted, both oracle-checked), keeps the nested-activation property proven by a *remaining* refusal row (`arguments` in the nested activation), substitutes only shapes the scanner provably still refuses (`eval[0]` / an `eval` identifier expression), and replaces the unit-test instrument with a **self-controlled** pair of scans so "nested skipped" is non-vacuous. `SLOPPY113_CASES.len() == 10` is preserved | §13.1-§13.3 |

---

## 1. The refusal, exactly

### 1.1 The pass

`admit_closed_sloppy_function` (FE `src/javascript/reference.rs:1744-1783`) is a **syntactic pre-pass**
that runs before code IDs and helper demand are collected. It builds a `SourceScan` with
`activation_local: true` (FE `:1755-1760`), scans the root parameters and the root body directly
(FE `:1776-1778`), and then reports the first recorded refusal as a `ParseError` (FE `:1779-1781`).

Three messages can come out of it, all "sloppy call context" refusals:

| message | site | why it exists |
|---|---|---|
| `P0 non-strict functions reject own this observations` | FE `:2112-2115` | sloppy `this` binding (global substitution / ToObject) is not implemented |
| `P0 non-strict functions reject unqualified arguments/eval observations` | FE `:1881-1888` | sloppy mapped `arguments`, direct `eval` |
| `P4 arguments observations admit only …` / `…writes admit only…` | FE `:2334-2341` | limited `arguments` surface |

The first one is CEW-54's target. The other two stay exactly as they are.

One narrow precedent for *narrowing* rather than deleting a refusal lives right above it:
`is_inventory_function` (FE `:1719-1742`) short-circuits the whole scan for the literal shape
`function f(){return arguments[0];}` (FE `:1750-1754`).

### 1.2 The caller

FE `src/javascript/lowerer.rs:8864-8934` `collect_function`:

```
8911  let own_strict = lower.function_own_strict(body);
8912  let strict = own_strict || enclosing_strict;
8913  if !strict {
8914      reference::admit_closed_sloppy_function(lower, func)?;      // ← the only gate
8915  }
```

So: **strict activations are already admitted** (`'use strict'` body or strict enclosing code), and
`this` inside them lowers and runs today — that is why `function f(){'use strict';return this;}` works
and why the refusal only blocks the *sloppy* case.

**That is not a rhetorical claim: the strict class already carries a large own-`this` regression
corpus, which is the proof that the lowering half of this design is delivered, not proposed** — method
receiver identity (`tests/javascript_es5_function_tests.rs:120`, `:183`, `:204`, `:268`), member reads
(`:174`, `:260`, `:357`), the *detached-function* answer `f()===undefined` (`:192`), a receiver through
`bind` including `this.x` and formal aliasing (`tests/javascript_es5_arguments_tests.rs:841`), writes
through a prototype-installed strict method (`tests/javascript_es5_array_values_tests.rs:876`, `:910`),
`this` in a constructor body (`tests/javascript_es5_construct_route_tests.rs:444-445`), a computed
`this[2] = 9`, and a getter receiver (`tests/javascript_es5_for_of_tests.rs:411`). All of those pass
today. `:192` is worth quoting in the slice review: it pins **`f() === undefined`** for a bare call — the
same answer option (A) gives in the sloppy class (§5.2).

### 1.3 The two other `this` gates (both must be revisited, not just the scan)

| gate | site | today | after CEW-54 |
|---|---|---|---|
| validator kind | FE `src/javascript/reference.rs:8467-8476`: `ScopeKind::Script → Kind::Null`, `Function → Kind::Object`, `Catch → error "P0 \`this\` is admitted only inside closed strict source functions"` | refuses inside a catch scope, wrong message | walk to the nearest non-Catch parent (C1b), same kinds |
| lowering fallback | FE `src/javascript/lowerer.rs:6007-6023`: `try_script_this` else `function_this` else error "P0 \`this\` is admitted only inside closed strict source functions" | message is stale | keep the fallback (it is the real "no receiver slot here" guard), reword |

Script-level `this` is answered `value::null()` / `Kind::Null` (FE `:1493-1506`) and stays untouched —
top-level `this` is not part of CEW-54.

### 1.4 Two scanner blind spots the test retarget must respect (blocker B3)

`SourceScan` does **not** see two spellings a reviewer might reach for when substituting a refusal:

| spelling | why it does not refuse | anchor |
|---|---|---|
| `var eval = 1;` / `var arguments = 7;` declarator | the declarator name is scanned by `pat`, whose `Pat::Ident` arm is empty | FE `reference.rs:2396-2398` (`ast::Pat::Ident(_) \| ast::Pat::Invalid(_) => {}`) |
| a name in any non-identifier position | `identifier()` only fires on `ast::Expr::Ident` (and the shorthand/assign-target callers), so it is the *expression* form that refuses | FE `:1881-1888`, callers `:2117`, `:2386`, `:2160` |

Consequences the plan must obey (§13): (i) `arguments`/`eval` **formals** do refuse, but through
`admit_closed_sloppy_function`'s own name loop (FE `:1761-1773`), not the scan; (ii) any substituted
refusal must be an *expression* the scan walks; (iii) a shape that stops refusing may not be replaced by
a different refusal "for the count" — it must become positive coverage for the new behaviour, and the
property the old row protected must either survive in another row or be re-stated as an acceptance
assertion.

---

## 2. What "own `this` observations" means, shape by shape

| source shape | AST | which gate refuses *today* | lowering that already exists |
|---|---|---|---|
| `return this;` / `typeof this` / `this === o` | `ast::Expr::This` | scan `:2112` | `lower_this` → `Expr::Var(function_this)` |
| `this.k` (ident key) | `Expr::Member{obj: This}` | scan `:2112` (walks the member's `obj`) | `lower_member_read` → `lower_object_member_read` → `ref_get` |
| `this["k"]` | same, string key | scan `:2112` | same |
| `this[x]` (dynamic key) | same, computed key | scan `:2112` | primitive-key route → `lower_primitive_get` → `ref_get` (**also** ref_get, FE `primitive_key.rs:1429-1473`) |
| `this.k = v` | `Expr::Assign{left: Member{obj: This}}` | scan `:2112` | `lower_property_assignment` → `ref_put` with `strict = enclosing_strict`, **mode 1** (§6 C2) |
| `this.k += v`, `this.k++` | `Expr::Assign(op≠Assign)` / `Expr::Update` | scan `:2112` | `primitive_assignment::lower_compound`/`lower_update`: `read_place` (ref_get) → compute → `write_place` (ref_put, **mode 1**), one saved Reference (single receiver/key evaluation) |
| `this[x] = v` | `Expr::Assign{left: Member{obj: This, prop: Computed}}` | scan `:2112` | sealed primitive-key Put (`lower_primitive_number_put`; `put_prepared_slot` when the value is precomputed) → ref_put, **mode 1** (§6 C2.2 S3/S4) |
| `for (this.k of a)` | `Expr::Member{obj: This}` as a `for-of` target | scan `:2112` | `iteration.rs:2142-2174` (`lower_for_of_lhs`) → `put_member_slot` → ref_put, **mode 1** |
| `this.m()` | `Expr::Call{callee: Member{obj: This}}` | scan `:2112` | member-call path, receiver = the `this` slot |
| `delete this.k` | `Expr::Unary{Delete}` | scan `:2112` | `__compat_es5_delete_property`, OBJECT-only (FE `:3110-3132`) — **mode 1** in C2b |

Two hard facts that make the slice small:

1. `SourceScan::expr` has **no** other `this`-specific behaviour: after C1 the arm simply disappears and
   nothing else changes (the scan's feature flags are read only via `activation_refusal`;
   the callers discard `may_guest_throw` etc., FE `:1779-1781`). **[V]**
2. `admit_primitive_member` (FE `primitive_key.rs:615-689`) returns `Ok(false)` unless the key is an
   **open computed** expression (FE `:622-624`). So `this.k`, `this["k"]`, `this[0]` never enter the
   primitive-key proof machinery; only `this[<expr>]` does, and its consumer still ends in
   `ref_get`/`ref_put`. **[V]**

---

## 3. What already works — the binding is complete

**Source functions.** `append_source_function` (FE `src/javascript/lowerer.rs:10668-10860`):

```
10680  let param_this = lower.slot(...)?;                       // physical slot 3
10716  let saved_this = lower.function_this.replace(param_this);  // whole-body binding
10725  let saved_strict = std::mem::replace(&mut lower.enclosing_strict, collected.strict);
10799  reference::lower_function_body(lower, body.stmts, ...)     // this → Expr::Var(param_this)
10820/10830  lower.function_this = saved_this;                    // nested activations restore
10824/10833  lower.enclosing_strict = saved_strict;
```

Note line 10725: a source body publishes its **collected** strictness (own directive or strict enclosing
code) before `lower_function_body`, which is what stamps `reference.strict` on every `this.k = v`.
That is the mechanism C2 relies on — and the mechanism the `Function` path is missing (§3.1).

**`Function(…)` bodies.** `lower_foreign_function_body` (FE `:8187-8245`):

```
8209  install_foreign_body_imports(...)     // compat_eval::foreign_receiver + foreign_args
8210-8216  receiver slot := receiver_host()  // FOREIGN_RECEIVER_FUNCTION, zero args
8224  let saved_this = lower.function_this.replace(receiver);
8234  reference::lower_function_body(...)   // this → the receiver slot
```

`install_foreign_body_imports` (FE `:8150-8185`) gives the import an exact schema **and** overrides the
declaration to `return_schema = value::schema()` / `return_type = vm::ValueType::Map` (FE `:8160-8167`).
`value::schema()` is the single private guest-value struct `__CompatEs5Primitive`
(FE `src/javascript/representation.rs:6`, `:28-30`), so a primitive receiver record is type-correct
there **[V]**; `compat_eval::foreign_receiver` answers `pending_receiver` or the realm `undefined`
record (FE `src/runtime/eval.rs:1243-1256`).

**Validator.** `this` inside a function scope is already `Kind::Object` (FE `:8467-8469`), which is what
makes `this.k` pass `admit_object_receiver` (FE `:9953-9968`) and demand the ordinary realm for a member
**read** (FE `:8257-8259`) and a member **write** (FE `:10116-10127`, reached at validation from
FE `:6925`, `:7406`, `:8126`, `:9865`). No new realm demand is needed. **[V]**

**Emitter dispatch already reads that slot.** The guest call shell binds `func`/`receiver` and calls
`dispatch(carrier, func, receiver, args)` (FE `lowerer.rs:5693-5708`); the realm's source arm calls the
flat function with `(carrier, env, receiver, args, 0)` (**FE `src/javascript/prelude/values.rs:688-713`**,
`var(receiver)` at `:704`). So the receiver reaches `param_this` untouched, in **both** modes.

### 3.1 The missing foreign strict bit (blocker B2, C2c)

`lower_foreign_function_body` binds `this` and `args` (FE `:8224-8225`) and stubs the scope/env
(FE `:8226-8233`) but **never touches `lower.enclosing_strict`**:

* the field is initialized `false` once per lowering (FE `:8481`);
* the only writer in a body path is `append_source_function` (FE `:10725`, restored at `:10824`,
  `:10833`);
* `lower_foreign_function_body` runs after collection, on the wrapper's body, with the *fragment
  script's* strictness (`false`), so a `Function("'use strict'; …")` body is lowered as sloppy.

The wrapper text is built as `function __compat_es5_function_body(formals) {\n<body>\n}`
(FE `src/runtime/eval.rs:1174-1178`), so the body's own `'use strict'` directive **is** the wrapper's
first statement; `Lowerer::function_own_strict` (FE `lowerer.rs:1240-1250`, raw-lexeme check
FE `:1225-1236`) therefore answers the body's real strictness. Collection already agrees: the wrapper
declaration goes through `collect_function`, which computes `strict = own_strict || enclosing_strict`
(FE `:8911-8912`) and skips the sloppy scan for a strict wrapper — the fragment compiles today **[S]**; only
the *emitted reference strictness* is wrong.

The same bit has a second consumer: `decode_string_token` picks `StringStrictness::Strict` from
`enclosing_strict` (FE `lowerer.rs:5864-5874`). Publishing the wrapper's strictness therefore also makes
a strict `Function` body refuse legacy octal escapes at lowering (`Function("'use strict'; return
'\101';")` becomes a lower-time refusal — **correct ES5**, and a *newly* observable behaviour, §12 R9).
Nothing else reads the field: validation does not (grep `enclosing_strict` in
`src/javascript/reference.rs` → **0 hits**), and the remaining sites are Reference records for
get/put/delete plus the one codec.

---

## 4. Receiver plumbing by call form (the whole table)

| call form | receiver handed to `this` | anchor |
|---|---|---|
| `f()` / `f(…)` bare identifier | realm `undefined` | FE `lowerer.rs:5505-5514` (`bind_temp_bare(value::undefined())` at `:5512`) |
| `o.m()` | `o`, bound once | FE `:5518-5591` (`bind_temp(base.expr)` at `:5546`) |
| `this.m()` | the caller's own `this` slot (`this` is just an `Expr` base) | same path, base = `Expr::Var(function_this)` |
| `g.m()` where `g` is a call result / dynamic | base value, `Kind::Dynamic` | FE `:5538-5591` |
| `f.call(t, …)` | `t` exactly, no coercion | FE `prelude/object.rs:11087-11117` (`source` = source ids **and** the foreign range), dispatch at `:11224-11231` |
| `f.apply(t, a)` | `t` exactly | FE `prelude/object.rs:11087-11117`, dispatch at `:11537-11546` |
| `new F()` on a source function | the fresh instance (`OrdinaryCreateFromConstructor`) | FE `prelude/construct.rs:80-121` (`call(dispatch, [carrier, func, instance, args])` at `:113-119`) |
| `f(…)` on a `Function`-made function | `pending_receiver` set by `compat_eval::call_foreign` | FE `runtime/eval.rs:1243-1256`; fragment prologue FE `lowerer.rs:8210-8224`; dispatch arm FE `values.rs:1081-1093` |
| getter / setter invocation | the receiver record | FE `prelude/object.rs:2900-2933` (accessor protocol passes `original`) |

Consequence: in a sloppy activation `this` is one of (a) `undefined` — a bare call; (b) the base value of a
method call (an object/function/array for the ordinary case, or a primitive only when the base itself is
one, which `admit_object_receiver` already routes through the primitive-key consumer); (c) the explicit
`thisArg` of `.call/.apply`, which may be **any** value including `null`; (d) the fresh instance of `new`;
(e) `pending_receiver` of a `Function`-made function. Nothing else can arrive.

---

## 5. The semantics contract: identity `this`

### 5.1 The three columns

| probe | **PIN** [P] | **ES5 / V8** [E] | **this frontend after C1+C2** |
|---|---|---|---|
| `var f=Function("return this"); f.call(42)` | `42` **[P, §2.2]** | `Number` object, `===42` false | `42` (identity) ✓ pin |
| `f.call(null)` | unprobed | global object | `null` (identity) |
| `f()` / `g()` bare | unprobed | global object | `undefined` (identity) |
| `f.call("s")` | unprobed | `String` object | `"s"` (identity) |
| `typeof this` with a primitive receiver | unprobed | `"object"` | `"number"`/`"string"`/`"boolean"` (identity) |
| `(function(){this.k=1;}).call(42)` | unprobed | silent no-op (temp wrapper) | silent no-op **after C2/mode 1**, TypeError before |
| `this.k = 1` in a sloppy source body called with an **object** receiver | unprobed | stores on the object | stores on the object (mode 1, OBJECT arm) ✓ |
| `this.k` read on a primitive | unprobed | `undefined` (wrapper has no own rows) | `undefined` (String/NUMBER/BOOLEAN arm of `ref_get`) ✓ |
| `function F(){this.y=7;} new F().y` | `7` **[P, §2.2]** | `7` | `7` ✓ pin |
| `var o={};o.m=function(){this.k=1;};o.m();o.k` | unprobed | `1` | `1` ✓ |
| `(function(){return delete this.k;}).call(42)` | unprobed | `true` **[E]** | TypeError before; `true` after C2b |
| `function f(){return 'x';} f().length=1` | pinned TypeError **[V]** `:4147` | silent no-op | **TypeError, unchanged** (mode 0) |
| `var s='x'; s.length=1` | refused at lowering (`admit_object_receiver` rejects `Kind::String`) | silent no-op | refusal, unchanged |

**[P] is the decisive row**: the pin's `Function("return this").call(42)` → `42` proves the pin does **not**
apply ES5 10.4.3's ToObject, i.e. the pin's sloppy `this` is the caller's value *verbatim* — which is
exactly what the delivered physical contract already does for source functions, `.call/.apply`, methods
and `new`. So identity is not a compromise; it is pin parity.

The last rows are why C2 is a **mode** and not a helper-wide rewrite (§6 C2, §13.4), but note where
each TypeError is actually raised: the `f().length=1` row never reaches the helper at all
(`emit_array_length_store` refuses a primitive receiver at FE `lowerer.rs:4519-4521`), and so does
`s.length=1` (compile refusal). What a helper-wide change *would* alter is the unpinned `f().k = 1`
shape, which does reach the helper with mode 0 and must keep its TypeError (W11).

### 5.2 The no-receiver decision (asked explicitly)

Two candidates, both frontend-only:

* **(A) identity — ship it.** `f()` hands `undefined` (FE `:5512`); `this` is `undefined`. Cost: **zero
  code**. Divergence: for the *bare* case only, `typeof this` is `"undefined"` where ES5 says `"object"`.
  Property access on such a receiver is a **catchable TypeError** (`ref_get`/`ref_put` nullish arms,
  and C2's nullish/undefined arm deliberately keeps it) — fail-closed, never a silent wrong global write.
* **(B) ES5 global substitution — deferred.** One prologue branch per non-strict activation that observes
  `this`: `this := (tag ∈ {UNDEFINED, NULL}) ? globalThis : receiver`. Sites: `append_source_function`
  before `reference::lower_function_body` (FE `:10693-10799`, prologue `body_stmts`) and
  `lower_foreign_function_body` right after the receiver `Let` (FE `:8211-8224`). The value exists:
  `reference::global_this_object_value` (FE `:3967`, `:4050`) and `NameHit::BuiltinGlobalThis`
  (FE `:530-532`).

**Recommendation: (A) now, (B) behind one 6-line helper (`coerce_sloppy_this`) the day a pin probe
`Function("return this")()` shows a global object.** Rationale: (A) is pin-consistent on every probed
shape, needs no emission, and its failure mode for a receiver-less `this.k = v` is an exception rather
than a silent global mutation. Because (B) and (A) differ in exactly one place, flipping later is a
one-file change, and the witnesses below (W4, W10) are written so that flipping it changes one expected
value.

### 5.3 The Put decision table (C2's whole specification)

`PutValue(base, key, value)` after the receiver is known, as this slice implements it:

| base runtime tag | `reference.strict` | mode | outcome | who can reach it |
|---|---|---|---|---|
| OBJECT | either | 0 or 1 | ordinary store: own row, prototype chain, array length, accessor/setter, nonextensible → today's rules (`append_put` body FE `:3260-3735`) | any object base |
| STRING / NUMBER / BOOLEAN | **false** | **1** | **success, no store** (`result(schema, true, E::Null, span)`) — ES5 8.7.2 sloppy Put on a ToObject temporary | only a syntactically-`this` base |
| STRING / NUMBER / BOOLEAN | **true** | 1 | TypeError (strict Put on a primitive base) | syntactically-`this` base in a strict body |
| STRING / NUMBER / BOOLEAN / NULL / UNDEFINED / anything else | either | **0** | TypeError — **today's behaviour, unchanged** | every non-`this` base: a dynamic base such as `f().k = 1`, a `this`-valued binding, global-this sync (the `f().length = v` shape is refused earlier by the emitter, before the helper) |
| NULL / UNDEFINED | either | 1 | TypeError (no property base in either mode) | a bare-call `this`, a `thisArg` of `null` |

Two rules read off the table, both load-bearing:

* **mode is a syntax decision, not a tag decision.** The emitter looks at `member.obj` only; it never
  predicts the runtime tag. That is why a dynamic base (`f().k = 1`) can never be confused with `this`,
  and why the pinned TypeError rows keep passing.
* **`strict` still gates the mode-1 primitive arm.** A `this.k = 1` in a strict body emits mode 1 too;
  the helper's `reference.strict` (published from `enclosing_strict`, FE `:10725`) turns it into a
  TypeError. This is the exact field that `lower_foreign_function_body` fails to publish (§3.1).

---

## 6. Minimal slice (frontend only)

### C1 — delete the `this` arm of the sloppy scan  *(the enabling edit)*

FE `src/javascript/reference.rs:2110-2116`:

```rust
    fn expr(&mut self, expr: &ast::Expr, deferred: bool) {
        match expr {
            ast::Expr::This(this) if self.activation_local => self.refuse_activation(
                this.span,
                "P0 non-strict functions reject own this observations",
            ),
            ast::Expr::This(_) => {}
```

becomes

```rust
        match expr {
            // Own `this` is a delivered binding, not sloppy call context:
            // every call form hands the callee a receiver (`undefined` for a
            // bare call, the base for a method call, the thisArg for
            // `.call/.apply`, the fresh instance for `new`), and the physical
            // contract carries it in slot 3 (`function_this`). Sloppy-mode
            // ToObject / global substitution is *not* implemented and is not
            // what the pin does (`.call(42)` answers 42), so identity is the
            // contract; see evidence/es5-own-this-design.md §5.
            ast::Expr::This(_) => {}
```

Keep `refuse_activation`, `identifier()` (`arguments`/`eval`), and every other arm untouched — that is
"keeping the other admission invariants".

### C1b — make the validator's kind lookup scope-chain aware

FE `src/javascript/reference.rs:8467-8476`. Emission swaps `active_scope` to the catch scope while
lowering a handler body (FE `:3457-3509`); validation leaves it at the function scope and tracks the
handler through `catch_overlay` (FE `:65-73`). Make the arm robust for both:

```rust
        ast::Expr::This(_) => {
            // `this` belongs to the nearest *function* (or script) activation;
            // a catch scope has no `this` of its own and must not steal one.
            let mut id = lower.active_scope;
            loop {
                let scope = lower.graph.scope(id);            // copy kind/parent, do not hold the borrow
                match scope.kind {
                    super::scope::ScopeKind::Catch => match scope.parent {
                        Some(parent) => id = parent,
                        None => return Err(lower.error(this.span, "P0 `this` has no enclosing activation")),
                    },
                    super::scope::ScopeKind::Script => return Ok(Kind::Null),
                    super::scope::ScopeKind::Function => return Ok(Kind::Object),
                }
            }
        }
```

(The sketch is schematic — `validate_expr` returns a `Kind`, not a `Result<Kind>`, so the real edit folds
it into the surrounding `ast::Expr::This(this) => match …` arm shape, copying `kind`/`parent` out of the
graph on each iteration rather than holding a `&Scope` across the re-borrow.)

(`Scope.parent: Option<ScopeId>` FE `src/javascript/scope.rs:75-76`; catch scopes are created with the
enclosing scope as parent, FE `:179-186`, `:597-609`.) This is defensive: if the arm is unreachable
today the change is a no-op, and if it is reachable (emission-time validation) it removes a wrong
message rather than a wrong answer.

### C1c — reword the lowering fallback

FE `src/javascript/lowerer.rs:6011-6016` stays a refusal (it is the genuine "no receiver slot in this
activation" guard, e.g. `this` lowered while neither a script scope nor a function slot exists), with
the message `"`this` requires a receiver slot in this activation"`. Same for the catch arm's message.

### C2 — a `this`-only sloppy Put mode  *(the one runtime edit; revision 2)*

**Shape: one trailing `mode: Int` formal on `__compat_es5_ref_put`, not a rewritten general arm and not
a second helper.** Reasons, in order of weight:

1. **The general Put contract.** Every non-`this` sloppy primitive write keeps its TypeError because
   `mode = 0` takes the literal today-arm. Revision 1 argued from pins the review cited
   (`tests/javascript_es5_string_length_tests.rs:4147`, `:4706`, `:4722`, `:4730`, `:4738`;
   `tests/javascript_es5_primitive_key_tests.rs:124`). Reading those tests shows something sharper and
   less comfortable: the `.length=` rows are refused by `emit_array_length_store`'s own receiver-tag
   guard (FE `lowerer.rs:4519-4521`, `not_object` = `raise_managed_type_error`) and the `null.x` row by
   `emit_proved_nullish_put_error` (FE `:3682-3694`); **none of them calls the helper**, so they stay
   green under *either* design. The shape a helper-wide C2 actually changes is the unpinned one —
   a `Kind::Dynamic` base that is primitive at run time, e.g. `function f(){return 'x';}f().k = 1` →
   no-op instead of today's TypeError. That is a documented fail-closed divergence (§5.2, §10.4)
   shipping with **no test able to certify it**. Mode 0 keeps it. W11 pins both sides.
2. **One helper, one body.** A second helper (`__compat_es5_ref_put_this`) would duplicate the whole
   `append_put` body (FE `object.rs:3149-3762`) as emitted guest IR in every realm-bearing fragment,
   add a second `OwnedHelper` role and a new prelude-catalog entry, and need the pruner's intra-prelude
   edge walk (FE `private_reachability.rs:592-660`) to keep `ref_put` alive through it. The mode formal
   adds one branch (~8 emitted statements) and no new function.
3. **No silent omission at a new site.** The declaration's `arg_schemas` and each `guest_call` argument
   list must agree, so a site that does not pass the new argument fails the frontend's typed IR
   (`declare`/`guest_call` schemas are checked before the program is accepted), i.e. a loud error rather
   than a different answer. The "did we forget a write route?" audit is therefore mechanical (the grep
   table in §6 C2.2).

#### C2.1 The helper arm

FE `src/javascript/prelude/object.rs:3738-3743` (inside `append_put`, whose success payload is
`result(schema.clone(), true, E::Null, source_span)` — the same literal its `out` temp is
initialized with at FE `:3169-3172`, so the no-op payload is already the function's own success shape):

```rust
    guarded.push(branch(not(var(handled)), ordinary, Vec::new(), l));
    body.push(branch(
        tag_is(var(object), value::OBJECT),
        guarded,
        vec![assign(out, result(schema.clone(), false, call(error, vec![var(carrier)]), source_span), l)],
        l,
    ));
```

becomes

```rust
    // ES5 8.7.2 / 10.4.3: a sloppy Put whose base is a primitive ToObject's it into
    // a temporary wrapper and the store is discarded. `mode == 1` marks exactly the
    // write shapes whose base is syntactically `this`; null/undefined is not a
    // property base in either mode. Every other site passes mode 0 and keeps the
    // historical TypeError (pinned by tests/javascript_es5_string_length_tests.rs).
    let strict_ref = field(var(reference), "strict");
    let type_error = vec![assign(
        out,
        result(schema.clone(), false, call(error, vec![var(carrier)]), source_span),
        l,
    )];
    let sloppy_this_primitive = vec![assign(
        out,
        result(schema.clone(), true, E::Null, source_span),
        l,
    )];
    let non_object = vec![branch(
        and(
            and(eq(var(mode), int(PUT_MODE_SLOPPY_THIS)), not(strict_ref)),
            or(
                tag_is(var(object), value::STRING),
                or(tag_is(var(object), value::NUMBER), tag_is(var(object), value::BOOLEAN)),
            ),
        ),
        sloppy_this_primitive,
        type_error,
        l,
    )];
    body.push(branch(tag_is(var(object), value::OBJECT), guarded, non_object, l));
```

Helpers used here all already exist in this file: `and` (`truth` FE `:3764`), `not` (FE `:3734`),
`eq`/`tag_is`/`int`/`or`/`branch`/`assign`/`result` (the array-index arms FE `:3100-3130`). `mode` is the
new formal; `strict_ref` reuses the field already read at FE `:3360`, `:3379` (do **not** introduce a
second strictness source).

The declaration gains the formal (FE `:3745-3760`):

```rust
    declare(
        ir,
        stmts,
        "__compat_es5_ref_put",
        h.put,
        vec![carrier, reference, rhs, mode],                       // ← was [carrier, reference, rhs]
        vec![
            carrier_schema.clone(),
            value::reference_schema(),
            value::schema(),
            T::Int,                                                // ← new
        ],
        schema,
        body,
        var(out),
        l,
    );
```

(`mode` slot: `let mode = lower.slot(span)?;` next to `carrier`/`reference`/`rhs` at FE `:3158-3160`.
`T::Int` is the scalar schema already used across this file, e.g. FE `:198`, `:694`, `:1152`. The
success payload is the same literal `out` is initialized with at FE `:3169-3172`.)

The two selectors live at the top of the prelude module that emits the helper (FE
`src/javascript/prelude/object.rs`, module scope; the lowerer already reaches this module by path, FE
`lowerer.rs:10512`); the classifier lives in `src/javascript/lowerer.rs` at module scope so every call
site derives the mode through one function:

```rust
// prelude/object.rs
/// `__compat_es5_ref_put` / `__compat_es5_delete_property` arm selectors.
/// 0 = general Reference Put/Delete (historical behaviour).
/// 1 = sloppy `this` write: a primitive base is a discarded temporary wrapper.
pub(crate) const PUT_MODE_GENERAL: i64 = 0;
pub(crate) const PUT_MODE_SLOPPY_THIS: i64 = 1;

// lowerer.rs — Mode for one member reference, decided by the *syntax* of its base only.
pub(super) fn sloppy_this_put_mode(member: &ast::MemberExpr) -> i64 {
    fn is_this(expr: &ast::Expr) -> bool {
        match expr {
            ast::Expr::Paren(paren) => is_this(&paren.expr),
            ast::Expr::This(_) => true,
            _ => false,
        }
    }
    if is_this(&member.obj) {
        super::prelude::object::PUT_MODE_SLOPPY_THIS
    } else {
        super::prelude::object::PUT_MODE_GENERAL
    }
}
```

#### C2.2 Every Put call site (the audit table)

`grep -n '.put' src/javascript --glob '*.rs'` → 8 guest call sites + 1 registration. Each must pass a
mode; the mode expression is always the same function of the member, never a per-site judgement:

| # | site | function | can the base be `this`? | mode |
|---|---|---|---|---|
| S1 | FE `lowerer.rs:3735` | `lower_property_assignment` (ident/string keys, incl. `this.k = v`) | **yes** | `sloppy_this_put_mode(member)` |
| S2 | FE `lowerer.rs:3914` | `put_member_slot` (precomputed value; called from `iteration.rs:2173` `lower_for_of_lhs`, so `for (this.k of [1,2])`) | **yes** | `sloppy_this_put_mode(member)` |
| S3 | FE `primitive_key.rs:1487` | `put_prepared_slot` (a *sealed* open-computed site reached from S2: FE `lowerer.rs:3857`) | **yes** | `sloppy_this_put_mode(member)` |
| S4 | FE `primitive_key.rs:1529` | `lower_primitive_number_put` (a *sealed* open-computed site reached from S1: FE `lowerer.rs:3654`) | **yes** | `sloppy_this_put_mode(member)` |
| S5 | FE `primitive_assignment.rs:1024` | `write_place` (compound/update; `Place::Property { member }` keeps the AST, `primitive_assignment.rs:326-328`) | **yes** | `sloppy_this_put_mode(member)` |
| S6 | FE `lowerer.rs:3232` | `emit_dynamic_numeric_store` | no — the object arm is behind `assert_stmt(tag == OBJECT)` (FE `:3223-3231`) and the route needs `Receiver::Dynamic` (FE `primitive_key.rs:782-789`), which `this` (`Kind::Object`) never is | `PUT_MODE_GENERAL` |
| S7 | FE `lowerer.rs:4227` | `emit_ordinary_length_put` (call receiver `f().length = v`) | no — *this* arm is only reached when the receiver tag is already `OBJECT` (FE `:4542-4578`); a primitive call receiver is refused by `emit_array_length_store`'s own guard (FE `:4519-4521`) before any helper call | `PUT_MODE_GENERAL` |
| S8 | FE `reference.rs:3984` | `globalThis` property sync helper | no — base is the global object | `PUT_MODE_GENERAL` |
| — | FE `lowerer.rs:10519` | `OwnedHelper { index: o.put, role: Role::Put }` registration | n/a | unchanged |

The expression itself is `Expr::Int(mode)`; at S1/S2/S3/S4/S5 the code already holds `member` (S5 holds
`Place::Property { member }`), so the edit is one argument each. `release_consumed_roots`/`consume_result`
shapes are untouched: the helper still returns the same `result_schema(T::Null)`, so the assignment's
visible value stays the RHS and nothing observable changes on the success path.

#### C2.3 One required bookkeeping edit outside the emitter

`Role::Put::arity()` is **3** (FE `src/javascript/private_reachability.rs:25-31`) and `prune` refuses to
treat a declaration as a candidate when `d.arity != o.role.arity()` (FE `:446`). With a 4th formal the
pruner would stop recognising `__compat_es5_ref_put`, i.e. the helper would never be removed from a
realm that does not call it — and `tests/javascript_es5_object_tests.rs:3585`, `:7188` assert exactly
that removal. Change to `4` in the same commit. Nothing else in that file hard-codes the arity:
`fixture()` derives its declarations from `role.arity()` (FE `:785-820`), and the candidate check
re-reads `d.arg_schemas.first()` (`__CompatRefCarrier`, still first — FE `:453-455`).

#### C2.4 The residual this cannot express (documented, fail-closed)

Because the mode is syntactic, a `this` value that leaves its syntactic position takes the general
path: `var t = this; t.k = 1;` (and `var t = this; t = 42; t.k = 1`) still TypeErrors on a primitive
receiver. That is **fail-closed** (an exception, never a silent write to a wrong object) and matches
today's behaviour; ES5 sloppy would no-op. Two ways out, both deliberately not taken in this slice:
propagate a "sloppy-this binding" flag through `bindings`/`binding_kinds` (a new per-binding fact that
must survive every rebind and copy), or make the general arm sloppy-correct (forbidden by the pins, §6
C2 opening). Recorded in §11 and R3a; the pin probes no such shape.

### C2b — the same mode on `delete` (recommended, separable)

`__compat_es5_delete_property` (FE `prelude/object.rs:2950-3145`) has the same OBJECT-only gate at
FE `:3110-3132`; its success payload is `result(schema, true, E::Bool(true))` (FE `:2972-2975`), which is
exactly ES5's `delete` answer. Give it the same trailing `mode: Int`:

* arm: `mode == 1 && !strict && tag ∈ {STRING, NUMBER, BOOLEAN}` → `out = result(schema, true,
  E::Bool(true), span)`; else TypeError (nullish keeps TypeError).
* declaration FE `:3134-3145`: `vec![carrier, reference, mode]`, schemas `+ T::Int`.
* `Role::Delete::arity()` 2 → 3 (FE `private_reachability.rs:25-31`).
* call sites: FE `lowerer.rs:5011` (`lower_delete` — pass `sloppy_this_put_mode(member)`;
  `Self::unwrap_parens` already unwraps the delete *argument*, the mode helper unwraps the base),
  FE `primitive_key.rs:1621` (`lower_primitive_delete` — same), FE `reference.rs:4062` (globalThis
  delete — `PUT_MODE_GENERAL`).

This is three call sites plus one arity constant; it can ship with C2 or be dropped without touching any
of W1-W14. If dropped, `delete this.k` on a primitive receiver stays a TypeError (the §5.1 row).

### C2c — publish the wrapper's strictness for `Function` bodies  *(blocker B2)*

FE `src/javascript/lowerer.rs:8196-8244`, after `let body = function.body.as_ref()…` and before the
receiver `Let`:

```rust
    // A `Function` body's strictness is its own directive only: the fragment has
    // no enclosing JS activation (see the env note below). Collection already
    // used this same answer to skip the sloppy scan (lowerer.rs:8911-8912); the
    // emitter must publish it too, because every `this.k = v` Reference stamps
    // `strict` from `enclosing_strict` and C2's mode-1 arm consults it.
    let own_strict = lower.function_own_strict(body);
    let saved_strict = std::mem::replace(&mut lower.enclosing_strict, own_strict);
```

Publish it before the first fallible statement after the wrapper is in hand (`install_foreign_body_imports`
and the two `lower.slot(…)` calls can `?`), and restore it in the existing restore block, the way
`append_source_function` does (FE `:10824`, `:10833`) — note `lowered?` at FE `:8240` runs *after* those
restores, so the outer error path needs no second restore; if the publish is moved after the two `Let`s,
add an explicit restore on the error path:

```rust
    lower.function_this = saved_this;
    lower.function_args = saved_args;
    lower.enclosing_strict = saved_strict;      // ← new, after lower_function_body returns
    …
    // and in the `lowered?` early-return path: restore before propagating the error
```

Use `function_own_strict` (FE `:1240-1250`), never a re-derived directive test, so collection and
emission cannot disagree. Scope of the change: `enclosing_strict` is read by **only** the Reference
records (get/put/delete, FE `:3021`, `:3318`, `:3740`, `:3919`, `:4235`, `:5016`, `:5088`, `:5559`,
`:7202`) and by `decode_string_token` (FE `:5870`). The Reference case is the intended fix; the codec
case is a *correct* side effect (§12 R9) and must be stated in the commit message.

### C3 — test + evidence updates (not code)

Revision 1's C3 (swap the unit-test instrument to `eval`, substitute look-alike refusals, delete open-list
rows) is **wrong on two counts** and is replaced by §13 in full:

* a substituted `var eval`/`var arguments` declarator never refuses, so substituting it for the
  *nested-activation* row drops the only proof that nested activations are scanned independently
  (`SourceScan::pat` ignores `Pat::Ident`, FE `:2398`);
* leaving `return this` in the unit test's nested getter makes `nested_skipped` vacuous (C1 removes the
  only arm that could have refused there), so the assertion must be paired with a live control.

§13.1-§13.3 are the corrected plan: rows that legitimately become acceptance become **positive**,
oracle-checked assertions of the new behaviour; substitutions are limited to spellings the scanner
provably still refuses; the matrix arithmetic that the shard dispatchers assume is preserved; and the
coverage change is stated per row.

### C4 — witnesses (§9)

New suite `tests/javascript_es5_own_this_tests.rs`, same `execute()`/`assert_guest_bool` harness as
`tests/javascript_es5_function_runtime_tests.rs:40-78`, plus the lifted `#[ignore]`s (W5, W6) and a new
strict-`Function` witness (W13).

---

## 7. Lowering strategy per shape (what the slice does *not* have to invent)

**Read `this`.** `lower_this` (FE `lowerer.rs:6007-6023`) → `Lowered{ expr: Expr::Var(function_this), kind:
Kind::Object, array_length: None, owned_roots: [] }`. No roots, no allocation, no realm demand.

`Kind::Object` is a **route label only**:
* `typeof` does not fold it (`proven_es5_name(Kind::Object) = None`, FE `:4786-4795`), so `typeof this`
  already goes to the runtime tag switch (FE `:719-830`) and answers `"undefined"`/`"number"`/`"string"`
  correctly for a primitive receiver. **[V]**
* every member route ends at `ref_get`/`ref_put`, which gate `e.base` behind `tag_is` (§8). **[V]**

**Read `this.k` / `this["k"]`.** `lower_member_read` → `lower_object_member_read` (FE `:5042-5105`):
base evaluated once into a rooted slot, key published as a UTF-16 node, `value::reference(base,
key.ref_slot, key.generation, strict)` → `consume_value_result(ref_get(...))` → `Kind::Dynamic`.

**Read `this[x]`.** `lower_member_read` → `primitive_key_get_mode` → `lower_primitive_get`
(FE `primitive_key.rs:1429-1473`) → `ref_get` inside `with_prepared_member`. Same helper, same result
kind.

**Write `this.k = v`.** `lower_property_assignment` (FE `:3625-3800`): base once (`:3676`), key once
(`:3695`), RHS after the reference (`:3697`), `value::reference(base, key_slot, key_generation,
enclosing_strict)` (`:3736-3741`), `objects.put` (`:3742-3750`, **+ mode arg**), result = RHS. A
`Kind::Null|Undefined` proven base takes `emit_proved_nullish_put_error` (`:3682-3694`) — a script-level
`this` is exactly that (`Kind::Null`), so top-level `this.k = v` never reaches the helper and keeps its
pinned TypeError (`tests/javascript_es5_global_object_tests.rs:80`).

**Write `this[x] = v`.** `lower_property_assignment` first asks `primitive_key_put_mode(member)`
(FE `:3650-3655`): a sealed open-computed site delegates the whole write to
`lower_primitive_number_put` (any sealed site) or `lower_dynamic_numeric_put` (sealed + proved Number
key), and `put_member_slot`
delegates to `put_prepared_slot` (FE `:3854-3859`). Both pass the reference built in
`append_member_continuation` (FE `primitive_key.rs:1388-1400`) into the Put helper — **mode there too**
(S3/S4).

**Compound `this.k op= v` and update `this.k op`.** `reference.rs:613-619` routes every non-`=` assign to
`primitive_assignment::lower_compound` (FE `primitive_assignment.rs:515-539`), and `Update` to
`lower_update` (`:492-514`). Both need a **sealed mutation proof** (`note_mutation` FE `:205-266`,
`mutation_proof` FE `:267-276`) recorded by the validation pass (FE `reference.rs:8488-8566`), then:
`emit_mutation` (`:540-625`) does `read_place` → `Saved::Property{reference}` (ref_get, FE `:841-890`)
→ `emit_compute` → `write_place` (ref_put, same saved Reference, **mode from `Place::Property{member}`**,
FE `:1009-1032`) — one receiver/key evaluation, exactly ES5's `PutValue` shape. `admit_object_receiver`
is what lets `this` be the place base (FE `:854`); the `Kind::Object` label satisfies it.
Constraint to respect: `note_mutation` refuses `AddAssign` when the *old place value* kind or the RHS
kind is Object/Array/Function (FE `:222-232`). The **receiver**'s kind never enters that test, so
`this.k += 1` over a `Dynamic`/`Number` old value is admitted regardless of what `this` holds.

**Call `this.m()`.** Member-call path, base = `this` slot (FE `:5538-5591`); no `this`-specific work.

**`this` passed / stored / returned.** Ordinary JsValue flow: `bind_temp`, `store_local` (binding kind
`Object`, so a later `t.k = 1` takes the same object route — and, per §6 C2.4, mode 0), completion value.

**No new helper, no new demand, no new value kind.** The only emitter changes in the slice are C2's
`mode` formal + arm, C2b's symmetric one, and C2c's strict publish.

---

## 8. Non-object receivers at runtime (evidence for the claim in §7)

`__compat_es5_ref_get` (FE `prelude/object.rs:2762-2947`):

```
2928  body.push(branch(tag_is(original, OBJECT), loop_body, primitive, l));
2914  primitive = branch(tag_is(STRING), string_arm,
          branch(or(NUMBER, BOOLEAN), number_arm, failure, l), l);
2815  failure = result(err = TypeError)          // NULL / UNDEFINED
2834  string_arm: e.base(original) → assert KIND_STRING, `length` from the live header,
               canonical index → TypeError, otherwise continue on String.prototype
2880/2891  number_entry / boolean_entry: continue on Number.prototype / Boolean.prototype
```

`__compat_es5_ref_put` (FE `:3149-3762`): `object := field(reference,"base")` (`:3210`), then
`branch(tag_is(object, OBJECT), guarded, non_object, l)` (`:3738-3743`) — after C2 the `non_object`
branch is the **mode/strict/tag** decision of §5.3 instead of a bare TypeError. Mode 0 is the bare
TypeError.

`__compat_es5_delete_property` (FE `:2950-3145`): same OBJECT-only gate at `:3110-3132` (C2b applies the
same mode decision).

`e.base` = `checked_base(carrier, ref_slot, generation)` (FE `:218-227`), a row/handle validator
(FE `prelude/heap.rs:1688-1994`) that never asserts the OBJECT tag — but it is only *reached* after
`tag_is`, except the STRING arm, where a String is itself a heap node (its `ref_slot`/`generation` are
live), so the assert `KIND_STRING` holds. **[V]**

---

## 9. Witnesses (assertion text is literal; harness = `tests/javascript_es5_function_runtime_tests.rs:40-78`)

**W1 call receiver read** — `var o={k:9};o.m=function(){return this.k;};o.m()===9` → **true**.
Method call, member read, receiver from `:5546`.

**W2 call receiver write** — `var o={};o.m=function(){this.k=1;};o.m();o.k===1` → **true**.
A source method receives `o` as `this` and stores into it; the pin's equivalent constructions are
`var Function=function(){this.x=5;};new Function().x` → `5` and W3's `new F().y` → `7` (§2.2 **[P]**).
Runs the S1 mode-1 site on an OBJECT base, i.e. proves the mode does not disturb the ordinary store.

**W3 construct receiver write** — `function F(){this.y=7;}new F().y===7` → **true** (pin §2.2 `7 true`;
receiver = instance, FE `construct.rs:113-119`).

**W4 no receiver** — `function f(){return typeof this;}f()==='undefined'` → **true** under (A).
Second half: `function g(){try{this.k=1;return 'ok';}catch(e){return e.name;}}g()==='TypeError'` → **true**
(a receiver-less `this` is `undefined`, which is no property base in either mode — §5.3's nullish row;
ES5 would write the global, so this is the documented fail-closed divergence).
*(Flip both to `'object'` / `'ok'` if the pin forces option (B).)*

**W5 `Function("return this").call(42)===42`** — the currently `#[ignore]`d
`function_constructor_this_receiver_matches_pin` (FE `tests/javascript_es5_function_runtime_tests.rs:255-259`):
remove the `#[ignore]`, keep the assertion. Path: `.call` source classification → `call_foreign` →
`pending_receiver` → `foreign_receiver()` → slot → `this`. **[V] for every hop; [S] for the run.**

**W6 `typeof new Function('this.k=1;')==='function'`** — the currently `#[ignore]`d
`function_constructor_new_form_own_this_body_matches_pin` (FE `:107-111`): remove the `#[ignore]`.
The body *compiles* (that is the point); the construction result is a function. `new f()` on the result
stays the recorded `R12` foreign-construct `TypeError` (`evidence/es5-function-load-runtime-design.md`),
so the `o.k` consequence stays out of reach.

**W7 nested functions** — `function o(){function i(){return this;}return i();}o.call({a:1})===undefined`
→ **true**: the nested activation has its own `param_this`, and it is empty because `i()` was a bare call.
Counter-witness for the same body through a method:
**W7b** `function o(){function i(){return this;}var x={z:1};x.m=i;return x.m();}o().z===1` → **true**.

**W8 compound / update on a receiver** — `var o={k:1};o.m=function(){this.k+=1;this.k++;};o.m();o.k===3`
→ **true** (S5 mode 1 on an OBJECT base); and **W8b** compound on a primitive receiver survives:
`var f=Function("this.k+=1;return 1");f.call(42)===1` → **true** (silent no-op, no TypeError) — **only
after C2 mode 1**.

**W8c computed-key simple write on a primitive receiver** (S4) —
`var g=Function("var x='k';this[x]=1;return 7");g.call(42)===7` → **true** (no-op; Node agrees because
the store lands on the discarded wrapper). One witness for both key modes is enough: the numeric key
(`var x=0;this[x]=1`) takes the same sealed S4 delegate (FE `lowerer.rs:3650-3655`), so it adds no
executed path of its own.

The *fragment* compile was the blocker, not the receiver or the mode (§12): an unresolved computed
key conservatively selects `String.prototype.split` (`computed_member_key_unresolved`, FE
`reference.rs:5903-5912`), and the split reservation (template + private prototype + constructor) is
permanent-frame state that a fragment cannot create. `root_layout` publishes `split_template` as `-1`
when the enclosing realm never selected split, so the fragment's
`append_private_internal_error` refused the compile with `the private InternalError constructor
requires the split reservation`; `function_construct` answered `-1`, the guest mapped that to the
construction-time `SyntaxError`, and the uncaught construction ended the run at
`HostError("uncaught JavaScript throw")` for *any* receiver. `prelude::intrinsics::string_split_selected`
now gates every split consumer on the pin, so a fragment whose realm published `-1` never arms the
split route: the body compiles and W8c answers `true`. The second W8c row pins the other arm (the
enclosing realm *does* select split → real pinned indices → the same body still lowers and no-ops);
the third row is the same fragment site on an OBJECT receiver, where mode 1 must leave the ordinary
store untouched (`o.k === 1`).

Residual, recorded: inside such a fragment the split capacity-refusal arm takes the existing
allocation-based fallback (`append_string_char_code_at`'s `else`), whose fresh `constructor` carries
`INTERNAL_ERROR_CODE`; the fragment publishes no private-InternalError *call* adapter (its
prototype/constructor roots are the same unpinned `-1`), so calling `caught.constructor(...)` there
reaches the terminal dispatch assertion. Reachable only when split capacity pressure fires inside a
`Function` body.

**W8d computed-key `for-of` target on a primitive receiver** (S3, or S1 if the head is not sealed) —
`var h=Function("var x='k';for(this[x] of [1]){}return 7");h.call(42)===7` → **true**. The answer is
route-independent: sealed or not, the base is syntactically `this`, so the write is a no-op either way;
this witness is therefore safe even if the `for-of` head is not recorded as a primitive-key site. It
shares W8c's fragment compile, so it pins the same `string_split_selected` gate from the second
lowering entry point.

**W8e `for-of` target write on a primitive receiver** (S2) —
`var i=Function("for(this.k of [1,2]){}return 7");i.call(42)===7` → **true** (each iteration stores
into a discarded wrapper; Node agrees).

**W9 strict is untouched** — `function f(){'use strict';return this;}f.call(42)===42` → **true** (today's
behaviour, pinned by the existing strict suites) and
`(function(){'use strict';this.k=1;}).call(42)` → catchable TypeError → **true** (mode 1, strict arm).

**W10 receiver-less `this` is not the global object** — `var g=7;function h(){try{return String(this.g);}catch(e){return e.name;}}h()==='TypeError'`
→ **true** under (A): a bare-call `this` is not the global object, so `this.g` cannot find the script's
`g` (under (B) the same body would answer `"7"`, and W4/W10 both flip — see §5.2).

**W11 the general Put is unchanged (the blocker-1 guard)** — two non-`this` primitive receivers keep
their TypeError:
`function f(){return 'x';}var ok=false;try{f().length=1;}catch(e){ok=e.name==='TypeError';}ok` → **true**
— the literal row `tests/javascript_es5_string_length_tests.rs:4147`; note it is produced by
`emit_array_length_store`'s receiver-tag guard (FE `lowerer.rs:4519-4521`) *before* any helper call, so
it is a floor that must stay green, not a discriminator (see §6 C2 reason 1), and
`function g(){return 1;}var ok=false;try{g().k=1;}catch(e){ok=e.name==='TypeError';}ok` → **true**
(**this is the discriminating one**: a `Kind::Dynamic` base reaches `lower_property_assignment` with
mode 0 and must keep the helper's TypeError). Together they prove the no-op arm is `this`-only and
that no non-`this` site regressed.

**W12 the aliased-`this` residual is fail-closed** — `function f(){var t=this;try{t.k=1;return 'ok';}catch(e){return e.name;}}f.call(42)==='TypeError'`
→ **true**: a `this` copied into a binding takes mode 0, so it throws instead of silently no-opping
(§6 C2.4). Marked as a recorded divergence, not a desired answer.

**W13 a strict `Function` body keeps the TypeError (blocker-2 guard)** —
`var f=Function("'use strict';this.k=1;");var ok=false;try{f.call(42);}catch(e){ok=e.name==='TypeError';}ok`
→ **true**. Today this passes for the wrong reason (every primitive Put throws); after C2 it passes
**only if C2c publishes the wrapper's directive**. Contrast witness **W13b** (same body without the
directive): `var g=Function("this.k=1;");var ok=false;try{g.call(42);ok=true;}catch(e){}ok` → **true**.
Optional **W13c**: `var f=Function("'use strict';return '\\101';");var ok=false;try{f();}catch(e){ok=e.name==='SyntaxError';}ok`
→ **true** (the same bit governs the literal codec, §12 R9) — **[S]**, and only if the fragment-compile
refusal is surfaced as a catchable realm SyntaxError, which is the recorded `Function` refusal channel
(`tests/javascript_es5_function_runtime_tests.rs:115-120`).

**W14 duplicate-formal receiver** (replaces the deleted open-list row, §13.4) —
`function f(a,a){var t=this;return t===undefined;}f(1,7)===true` → **true** (bool harness, no Node
comparison; identity divergence documented §5.2). The duplicate-formal *semantics* stay covered by
`tests/javascript_es5_duplicate_formals_tests.rs:276-286` and its strict rows (`:295-319`).

Placement: W1-W4, W7-W14 in the new `tests/javascript_es5_own_this_tests.rs`; W5/W6 by lifting the two
existing `#[ignore]`s (their doc comments must be rewritten to state the identity contract, since they
currently explain the refusal).

---

## 10. Fail-closed rules (what must stay true after the slice)

1. **`arguments` / `eval` refusals stay** (FE `reference.rs:1881-1888`, `:2334-2341`). Own-`this` is the
   only arm removed.
2. **`this` outside a function scope stays what it is**: script scope → `null` (FE `:1493-1506`, proven
   `Kind::Null`, so its member writes take the proven-nullish TypeError and never the helper); no
   activation slot → lowering refusal (FE `lowerer.rs:6011-6016`). Deleting C1 must not make
   `this` at fragment top level silently become something else.
3. **No receiver dereference without a tag test.** Every path that turns `this` into a heap address
   (`ref_get`, `ref_put`, `delete`, `typeof`, `checked_base`) is already gated by `tag_is` (§8). A new
   emitter path must not introduce one that is not.
4. **A receiver-less write must fail loudly**, never write the global object implicitly (W4 second half).
   If option (B) is ever taken this rule is *replaced* by an explicit, single, documented coercion.
5. **Strict semantics unchanged**: `this` in `'use strict'` bodies keeps identity (W9/W13), including the
   TypeError for writing a property of a primitive — C2 must consult `reference.strict`, never the
   activation's own strictness flag read from anywhere else, and C2c must publish that field for foreign
   bodies.
6. **No new realm demand** for a bare `return this` (it must not force the ordinary realm), and no
   lost demand for `this.k` / `this.k = v` (already raised at validation, §3).
7. **Pin parity is the arbiter.** Any shape whose pin answer is unknown stays out of the witness set
   until probed; the option-(A)/(B) switch (§5.2) is the only place a pin probe can change a value.
8. **Mode 0 is today.** `PUT_MODE_GENERAL` must reproduce the pre-slice helper behaviour for every
   tag, including the nullish TypeError and the primitive TypeError (W11). Any edit that changes a
   mode-0 answer is out of scope, whatever ES5 says.
9. **The mode is a syntax decision.** No route may derive it from a runtime tag, a binding kind, or a
   narrowed type; only `sloppy_this_put_mode(member)` on the member's own base AST. (A binding-kind
   derivation would silently convert the alias residual of §6 C2.4 into a no-op without the value
   tracking that would justify it.)

---

## 11. What stays impossible / out of scope after CEW-54

| item | why | owner |
|---|---|---|
| `typeof this === "object"` for a primitive receiver (ES5 ToObject) | needs Number/String/Boolean **wrapper object** kinds the realm does not have, and the pin does **not** box (`.call(42)` → 42) | never, unless the pin's own behaviour is revised |
| global-object substitution for bare calls (`f()`, `f.call(null)`) | choice (A) vs (B), §5.2; frontend-only, one prologue branch | CEW-54 follow-up, pin-probe gated |
| a primitive-base write whose base is a **binding** (`var t=this; t.k=1`) | mode is syntactic (§6 C2.4); would need a per-binding "sloppy-this" fact | CEW-54 follow-up, pin-probe gated (fail-closed today) |
| ES5's prototype **setter** call on the discarded temporary wrapper (`"x".k=1` with a `String.prototype` setter) | not modelled for primitive bases in either path; mode 1 no-ops instead of calling it; the general path throws today | never claimed; unprobed by the pin |
| `(function(){this.k=(n=n+1);}).call(null)` ordering (`null.k = v` evaluates the RHS before the TypeError) | the nullish arm throws after the reference is evaluated, because `this` is not a *proven* nullish base; identical to today's behaviour | never claimed; unprobed |
| `new f()` where `f` is **`Function`-made** | recorded R12: `prelude/construct.rs:162-188` keeps its `0..=255` code domain; widening alone turns a typed TypeError into a host abort. Needs the F4 construct arm (`helper_construct` + `values.rs` dispatch) | F4, not CEW-54 |
| `delete this.k` on a primitive → `true` | C2b, the same mode on `__compat_es5_delete_property` | optional, but specified and cheap |
| `this.k` on a **proven** primitive *statically* (e.g. `this` narrowed) | no such narrowing exists; the runtime tag arms cover it | n/a |
| JS-level recursion depth through `Function`-made functions | each call nests one fragment entry, `DEFAULT_MAX_FRAGMENT_CALL_DEPTH = 8` (CORE `src/vm/mod.rs:296`, `:4826-4830`) | D11, unrelated to `this` |
| Core-side `this` concept | none exists and none is needed: the receiver is an ordinary guest value in a local slot | — |

Also **not** proposed: any change to `arguments`, any change to `eval`/`Function`/`load` routes, any
widening of `construct.rs` gates, any new guest value kind, any new host import.

---

## 12. Risks

| # | Risk | Anchor | Mitigation |
|---|---|---|---|
| R1 | C1 is a *one-string* relaxation of a P0 invariant; reviewers may read it as "we now support sloppy call context" | FE `reference.rs:1744-1783`, `:2112-2115` | state the invariant that replaces it in the comment and in §5: **the receiver is *delivered*, never *invented***; `arguments`/`eval` remain refused so the *call-context* class is still closed |
| R2 | `Kind::Object` on a primitive receiver could reach an unguarded `e.base` in a route I did not read | §8 (four helpers read), `e.base` FE `:218-227` | implementation gate: `rg -n 'e\\.base\\(' src/javascript/prelude` and confirm every site is behind a `tag_is(…, value::OBJECT)` or a STRING-brand assert; the existing KIND_STRING assert in `string_arm` (`:2836`) is the only unguarded-adjacent one and it is a real brand |
| R3 | **C2 must not leak to non-`this` bases** (revision 1's failure) | pinned floors `string_length_tests.rs:4147`, `:4706`, `:4722`, `:4730`, `:4738` (emitter-guarded, FE `lowerer.rs:4519-4521`), `primitive_key_tests.rs:124` (proven-nullish, FE `:3682-3694`); **the actual helper arm** is exercised only by an unpinned dynamic base (`f().k = 1`); shared compound Put `primitive_assignment.rs:863-869`, `:1009` | mode is a required argument at all 8 call sites (§6 C2.2 audit table); only the 5 `this`-capable ones pass 1; W11 asserts the discriminating `f().k=1` shape and keeps the pinned `.length=` floor green |
| R3a | The syntax-only mode leaves `var t=this; t.k=1` on a primitive receiver a TypeError (ES5 would no-op) | §6 C2.4 | fail-closed by construction (exception, never a silent wrong object); W12 pins the residual so it cannot regress silently; §11 records it |
| R4 | The foreign-body fragment's `this` read is a **newly exercised** path (`foreign_receiver` returning a primitive rec) | FE `lowerer.rs:8150-8185`, `runtime/eval.rs:1243-1256` | schema is the single `__CompatEs5Primitive` struct (`representation.rs:6`, `:28`), host return type `Map` — type-correct by construction; W5 is the run witness |
| R5 | The unit test `sloppy107_activation_root_nested_and_computed_key` loses its instrument *and*, if left as is, its nested-skip assertion becomes vacuous | FE `reference.rs:10244-10297` (instrument `:10278-10281`, `return this` at `:10246`) | §13.3: three scans — a **control** (`arguments` in a root body, refusal at its span), a **nested** body (`arguments` in the getter body, no refusal), a **computed key** (`arguments` as the key, refusal at the key span) |
| R6 | catch-scope `this` may be refused at validation with a stale message if C1b is skipped | FE `:8467-8476`, `:3457-3509` | C1b (defensive, 4 lines) |
| R7 | Test retargeting: 2 matrix rows + 1 matrix row + 2 open-list rows + 1 body loop (20 shapes) + 1 unit test + 2 `#[ignore]`s, two of them inside load-bearing row arithmetic | §13 | row arithmetic is preserved by construction: SLOPPY107 keeps 6 rows/prefix, SLOPPY113 keeps `len == 10`; the body loop splits into an admitted list and an unchanged refused list; §13 states each coverage change |
| R8 | Option (A) makes `f.call(null)` return `null`, so `this.k` on it throws where ES5 would write the global | §5.2, W4/W10 | documented divergence, pin-unprobed; flipping to (B) is one helper |
| R9 | C2c changes strict `Function` bodies beyond Put: the same bit selects the strict **string-literal codec**, so `Function("'use strict'; return '\\101';")` becomes a lower-time refusal | FE `lowerer.rs:5864-5874` (`decode_string_token`), `:1225-1250` | correct ES5; W13c witnesses the intended channel; if a *existing* pin is found that admits an octal escape in a strict `Function` body, stop and re-scope C2c to the Reference records only (a `reference_strict` flag separate from `enclosing_strict`) |
| R10 | No build in this spike: every "already works" claim above is a static read | — | the slice's first run is W1-W4; if any fails, the failure is localized to §7/§8 |
| R13 | `Role::Put::arity()` staying 3 while the declaration has 4 params silently disables pruning of the helper (dead helper retained; `object_tests.rs:3585`, `:7188` fail) | FE `private_reachability.rs:25-31`, `:446` | C2.3 changes it in the same commit; the arity is asserted structurally by `prune` itself |
| R14 | The `mode` formal grows the helper's frame by one slot; a realm `init_cells`/frame budget evidence test could trip | FE `lowerer.rs:10528` (`note_realm_budget(lower.init_cells, false)` after the realm is assembled), `:10538` | measure at implementation; a `T::Int` param is one local in one existing helper, not a new declaration; if a budget witness is exact, rebaseline it in the same commit and record why |

---

## 13. Test plan (revision 2) — positive coverage, not look-alike refusals

The grep receipt in revision 1 (`grep -rn 'own this\\|own-this' src tests` → 11 hits) was **incomplete**:
it only finds rows that *spell* the diagnostic. Two more carriers exist and are missed by that grep:

* `tests/javascript_es5_sloppy_tests.rs:224-270` — `sloppy107_refusals_own_activation` walks a 28-body
  list (20 of them `this` shapes, lines 226-245) through `refuse(…)` with the message prefix
  `"P0 non-strict functions reject"`;
* `tests/javascript_es5_function_tests.rs:661` — `"var f=function(){return this;};f();"` inside the
  "precise capability diagnostic" list of `p0_source_unimplemented_shapes_reject_precisely` (that helper
  *panics* when a case compiles: `tests/javascript_es5_function_tests.rs:636-644`).

Total surface after C1: **4 open-list/body-loop carriers** (`:224`, `:661`, `duplicate_formals:312`,
`immediate_call:317`) **+ 3 matrix rows + 1 unit test + 2 doc-comment `#[ignore]`s**. Each is retargeted below with the coverage it loses and the coverage it gains.

### 13.1 `tests/javascript_es5_sloppy_tests.rs`

**(a) `sloppy107_refusals_own_activation` (`:224-270`) — split the list, not the assertion.**
The `bodies` array (`:225-254`) is two lists spliced together: 20 `this` shapes (`:226-245`) and 8
`arguments`/`eval` shapes (`:246-253`). The direct-eval refusal block (`:261-269`) sits *after* the
loop and is a separate assertion, keyed to its own pinned message. Retarget only the loop; leave the
direct-eval block byte-for-byte unchanged and keep its `refuse(…)` calls.

Retarget:

```rust
    let accepted = [ /* the 20 own-`this` bodies, verbatim, lines 226-245 */ ];
    let refused = [ /* the 8 arguments/eval bodies, verbatim, lines 246-253 */ ];
    for prefix in ["", "var k=1.5;var p={'1.5':9};p[k];"] {
        for body in accepted {
            // CEW-54: own `this` is delivered; the activation is admitted and runs.
            execute(&format!("{prefix}function f(){{{body}}}f();"));
        }
        for body in refused {
            let source = format!("{prefix}function f(){{{body}}}f();");
            refuse(&source, "P0 non-strict functions reject");
        }
    }
```

`execute()` (FE `:17-68`, already in this file) asserts `Halted`, zero AOT/JIT, and a clean reset after
every shape — i.e. *admitted and ran*, without asserting a value. **Coverage change:** this test used to
be the only enumeration of own-activation `this` shapes and now proves they are admitted; the exact
answers move to the runtime witnesses (§9). A value comparison is impossible *here*: 11 of the 20 bodies
expose the receiver — either in the completion (`return this`, `try{return this;}catch…`,
`try{throw 1;}catch(e){return this;}`, `return [this]`, `var o={x:this};return o`, `return !this`,
`return this===undefined;`, `return (7,this)`, `var x;x=this;return x;`) or in a receiver-driven branch
(`if(this){return 7;}return 0;`) — and Node answers with the **global object** (or takes the truthy
branch) where this frontend answers `undefined` (§5.1, §5.2). This file's `boxed()` compares against
Node, so an oracle-checked assertion would fail on a documented, pin-backed divergence. The other 9 are
receiver-insensitive completions (`while(this){break;}`, `for(;false;this)`, `var o={};o.x=this;return
7;`, `try{return 7;}finally{this;}`, `switch(1){case this:return 7;}`, …); they are admitted and run,
and the *answer* they share with Node is not an independent claim about `this`, so this test does not
duplicate the runtime witnesses. The receiver answers themselves are witnessed by **W4** (`typeof this
=== 'undefined'` for a bare call), **W10** (`this.g` cannot see the script's `g`), and **W7** (a nested
activation's own slot) in the new suite.

**(b) `SLOPPY107_REFUSALS` (`:273-288`) — rows 3 and 5 become acceptance rows in `SLOPPY107_ROWS`.**
Rows `[2]` (`:279-282`, nested `return this`) and `[4]` (`:287`, `return this.x`) are ordinary
acceptance after C1, so they are promoted, not substituted. Split the const and update the row gate:

```rust
enum Sloppy107Row {
    Refuse(&'static str, &'static str),
    Accept(&'static str, i64, f64, bool),   // source, boxed tag, number, flag — Node-checked
}
const SLOPPY107_ROWS: &[Sloppy107Row] = &[
    Refuse("function f(arguments){return 7;}f();", "arguments/eval formals"),
    Refuse("function f(eval){return 7;}f();",      "arguments/eval formals"),
    Accept("function f(){function g(){return this;}return 7;}f();", 3, 7.0, false),
    Refuse("function f(){function g(){return arguments;}return 7;}f();", "arguments/eval observations"),
    Accept("var o={x:7};o.m=function(){return this.x;};o.m();", 3, 7.0, false),
];
const SLOPPY107_BOXED: &str = "function f(){var k=1;var o={};o[k]=7;return 7;}f();";   // row 5
```

`sloppy107_row` (`:296-305`) becomes a `match` on the row with the boxed slot still last; **row count
stays 6 per prefix**, so `SLOPPY107_SHARDS` (`:291-294`), the `<= 8` shard-size assertion (`:309`), the
12-row `covered` sweep (`:309-316`), and both shard tests (`:327-335`) are untouched.
**Coverage change, stated:** the matrix no longer refuses (i) a nested activation that observes `this`
and (ii) a member read whose base is `this` — those are now **acceptance** rows, oracle-checked against
Node on a shape where identity and ES5 agree (`return 7` from the nested body; `o.x` from a real
receiver). The nested-activation property itself is **not** lost: row `[3]` still refuses
`return arguments;` from the *nested* activation, which proves each nested activation is scanned by its
own `collect_function`; and row `[2]`'s acceptance proves the same scan now admits `this` there.

**(c) `sloppy107_context_nested_strict_and_restore` (`:197-206`)** stays valid verbatim: those shapes are
*strict* nested getters/functions (`'use strict'` inside `g`), already admitted before C1.

**(d) `SLOPPY107_BOXED`** unchanged.

### 13.2 `tests/javascript_es5_sloppy_number_key_tests.rs`

`SLOPPY113_CASES[0]` (`:285`, `("function f(){return this;}f();", "own this")`) is acceptance after C1.
The array in this tree has **9** tuples (`:284-312`), while the dispatcher's `within < 10` (`:367`)
indexes the array and shard `_01` (`:358`, indices 8..16) reaches index 9 — an existing latent OOB,
not something this design may assume away. The slice must therefore make the array *actually* ten
entries: replace `[0]` with a spelling the scanner provably still refuses, and add one more refused
expression so `SLOPPY113_CASES.len() == 10` becomes true. Both are expression-position identifiers
(so `identifier()` FE `:1881-1888` fires), and the first is member-shaped so the matrix keeps the
"member base is scanned" property:

```rust
    ("function f(){return eval[0];}f();", "arguments/eval observations"),
    ("function f(){return (eval);}f();", "arguments/eval observations"),
```

Why this and not a declarator: `SourceScan::pat` ignores `Pat::Ident` (FE `:2393-2398`), so
`var eval=1;` / `var arguments=7;` **never refuse** at all (§1.4). `eval[0]` is an `Expr::Ident` inside a
member base, walked by `member()` → `expr` → `identifier()` (FE `:2359`, `:2117`), i.e. the *same arm*
that already refuses `return eval;` at `CASES[2]` (`:290-293`) — same message, same mechanism, no
`pat()` involvement. **Coverage change:** the receiver-less `return this` shape leaves this matrix
(it no longer refuses) and is asserted as a positive in the new suite (W4 `typeof this === 'undefined'`).
It cannot be promoted inside this file: `boxed()` here compares against Node (`oracle` `:97-140`), which
answers `'object'` for the bare-call receiver — the identity divergence of §5.1. The matrix keeps its
member-shaped refusal coverage (a `this`-shaped row is replaced by a member-shaped row, not by a name
declaration).

### 13.3 `src/javascript/reference.rs:10244-10297` — the unit test (non-vacuous by construction)

Two defects in revision 1's swap: (i) `pat()` never refuses a declarator name, so `eval`/`arguments`
must appear as **expressions**; (ii) leaving `return this` in the nested getter (`:10246`) leaves
`nested_skipped` vacuous after C1 — nothing in that body can refuse, so `assert!(…is_none())` proves
nothing about the skip. The scan order is key first, then the function body
(FE `:2148-2151`: `self.prop_name(&getter.key, deferred); self.function(&getter.function);`), so a
single scan cannot distinguish "key scanned, body skipped" from "both scanned but the key refused first".
Use **three scans in one test** (all with `activation_local: true`, the configuration the real pass
uses — note `admit_closed_sloppy_function` additionally sets `arguments_allowed: true`, which only
changes `member()`'s `arguments`-base special case, never `identifier()`, so the bare-identifier
instrument is unaffected):

```rust
// 1 control: the instrument is live in this configuration.
//   "function f(){return arguments;}" scanned with activation_local=true
//   → refusal whose span is the `arguments` identifier.
// 2 nested: the getter body holds the same instrument.
//   "function f(){var o={get x(){return arguments;}};return 7;}"
//   → no refusal (nested activation belongs to itself).
// 3 computed key: the instrument sits in the evaluated outer key.
//   same AST, key replaced by PropName::Computed(Ident{span, sym:"arguments"})
//   → refusal whose span == key span (prop_name walks computed keys, FE :2367-2370).
```

Keep every existing assertion of the test — `nested_skipped`, `outer_computed_key_scanned`,
`default_unchanged` (`!may_guest_throw && !script_try && !possible_number_member`, `:10291-10293`) — and
the `SLOPPY107_SCANNER … guest_invocations=0` marker (`:10294-10296`). Scan 1 is what makes scan 2
non-vacuous: the same token refuses elsewhere in the same `activation_local` configuration. Scan 3 keeps
the computed-key assertion revision 1 wanted to preserve. Rename the test
(`sloppy107_activation_root_nested_and_computed_key` → `…_nested_and_computed_key_instruments`) and
rewrite its comment: the instrument is now `arguments`, not `this`.

### 13.4 Open lists and `#[ignore]`s

| file:line | today | after | coverage change |
|---|---|---|---|
| `tests/javascript_es5_duplicate_formals_tests.rs:312` | `("function f(a,a){return this;}f(1,7);", "own this")` in the open list `duplicate109_strict_and_closed_refusals` (`:295-319`) | row deleted; the duplicate-formal, `arguments`, `eval` and free-variable rows stay | the duplicate-formal body now compiles and runs; its duplicate-formal semantics are covered by `duplicate109_limit64_supplied` (`:276-286`) and the strict duplicate rows above it. The receiver under a duplicate-formal prologue is witnessed by **W14**: `function f(a,a){var t=this;return t===undefined;}f(1,7)===true` → `true` in the new suite (bool harness, identity divergence documented) |
| `tests/javascript_es5_immediate_call_tests.rs:317` | `("(function(){return this;})();", "own this")` (`immediate111_context_and_shape_refusals`, `:316-345`) | row deleted; every other context/shape refusal stays | the IIFE own-`this` body compiles and runs; **W4** already answers the bare-call `this` for exactly that shape, and the *strict* IIFE rows (`:230-244`) keep the strict semantics |
| `tests/javascript_es5_function_tests.rs:661` | `"var f=function(){return this;};f();"` in `p0_source_unimplemented_shapes_reject_precisely` (`:656-680`) | row deleted; a **positive** sibling added next to `p0_source_new_expression_constructs_and_returns_the_instance` (`:646-654`, the precedent that already promoted a strict `return this`) | the function-valued `return this` now constructs and runs; the positive asserts a Node-agreeing shape: `var o={k:5};var f=function(){return this.k;};o.m=f;o.m()===5` (receiver-carrying, no identity divergence) |
| `tests/javascript_es5_function_runtime_tests.rs:21-24`, `:100-111` | doc comment + `#[ignore]` explaining the refusal | `#[ignore]` removed (W6); comment rewritten to the identity contract | the pin's `new Function('this.k=1;')` construction is now witnessed |
| `tests/javascript_es5_function_runtime_tests.rs:248-259` | same for `Function("return this")` | `#[ignore]` removed (W5) | the pin probe `f.call(42)===42` is now witnessed end to end |
| `tests/javascript_es5_sloppy_tests.rs:224-270` | 28-body refusal loop | split: 20 admitted (`execute`), 8 still refused (§13.1a) | see §13.1a |
| `tests/javascript_es5_sloppy_tests.rs:273-305` | 5 refusals + 1 boxed per prefix | 3 refusals + 2 accepts + 1 boxed, 6 rows/prefix (§13.1b) | see §13.1b |
| `tests/javascript_es5_sloppy_number_key_tests.rs:285` | `return this` refusal; array has 9 tuples but dispatcher assumes 10 | `eval[0]` replacement plus `(eval)` appended; len becomes 10 (§13.2) | see §13.2 |
| `src/javascript/reference.rs:10244-10297` | `This` instrument, vacuous nested skip | `arguments` instrument, three scans (§13.3) | see §13.3 |

Not affected, verified: `tests/javascript_es5_for_of_tests.rs:390-414` is a **strict** own-`this` getter
control (`function f(){"use strict";…get a(){…this.hit…}}`) and stays valid;
`tests/javascript_es5_function_lowering_tests.rs:47` (`assert_compiles("var f = Function('return this'); f(); 1;")`)
asserts the *parent* program lowers — the body is a runtime fragment, so it is unaffected;
`tests/javascript_es5_function_name_tests.rs:165` is about a `bind`-style `thisArg`, unrelated; the whole
strict own-`this` corpus listed in §1.2 keeps passing unchanged; `tests/javascript_es5_global_object_tests.rs:80`
(`this.marker=13` at script scope → TypeError) is the script-level `this`, which is proven `Kind::Null`
and never reaches the helper (§7).

Updated grep receipt: `rg -n 'own this|own-this' src tests` → 11 hits (1 message, 2 `#[ignore]` doc
comments, 5 spelled rows, 3 unrelated). **Plus** the two carriers the string grep cannot see:
`rg -n 'fn sloppy107_refusals_own_activation|fn p0_source_unimplemented_shapes_reject_precisely' tests`
→ `:224`, `:656`; and every `this`-body row is visible with `rg -n 'return this|this\\.' tests` filtered
against `use strict`.

---

## 14. Core deltas

**None. Mandatory: 0. Optional: 0.**

Why nothing has to move:

* `this` is a **guest value in a guest-local slot**; Core never sees a `this` concept — the receiver
  travels inside `Value`/`Map` payloads that the frontend already marshals (CORE has no per-frame `this`;
  the physical contract's 3rd parameter is just a normal parameter of a normal `FunctionDecl`).
* the dispatch that supplies a receiver is a **guest switch** over the function node's code cell
  (FE `prelude/values.rs:688-713`), and Core only does what it always did: call a flat function.
* the fragment entry stays **zero-arity** with `parameter_slots: Vec::new()`
  (CORE `src/bytecode.rs:1280-1301`) and `this` arrives from module state —
  `call_fragment_entry`'s empty-args rule (CORE `src/vm/mod.rs:4780-4786`, `:4867-4870`) is exactly why.
* C2/C2b add one `Int` formal to **guest prelude helpers** (`__compat_es5_ref_put`,
  `__compat_es5_delete_property`) emitted by this frontend; C2c is a frontend lowering field; C2.3 is a
  frontend pruning constant. All three are frontend-only files.

Explicitly *not* claimed: `VmError::Fatal` (D10), entry parameters (D1), external bindings (D2),
`function_index → prototype_id` (D3), `callable_for_prototype` — all stay untouched. The only
Core-adjacent number in the neighbourhood is `DEFAULT_MAX_FRAGMENT_CALL_DEPTH = 8` (CORE
`src/vm/mod.rs:296`, `:4826-4830`), which bounds *JS recursion through `Function`-made functions* (D11)
and has nothing to do with `this`.

---

## 15. Implementation checklist and grep recipe

```
# 1  the enabling edit          reference.rs:2112-2115      (C1)
# 2  scope-chain kind lookup    reference.rs:8467-8476      (C1b)
# 3  fallback message           lowerer.rs:6011-6016        (C1c)
# 4  put mode + arm             prelude/object.rs:3158-3160 (mode slot), :3738-3743 (arm),
#                               :3745-3760 (declare)         (C2.1)
# 5  mode constants            prelude/object.rs (module scope); classifier in lowerer.rs (C2.1)
# 6  mode at the 5 write sites  lowerer.rs:3735, :3914; primitive_key.rs:1487, :1529;
#                               primitive_assignment.rs:1024 (C2.2; mode 0 at :3232, :4227, reference.rs:3984)
# 7  put arity constant         private_reachability.rs:25-31 (C2.3)
# 8  foreign strict publish     lowerer.rs:8196-8244         (C2c)
# 9  optional delete mode       object.rs:2950-3145; lowerer.rs:5011; primitive_key.rs:1621;
#                               reference.rs:4062; private_reachability.rs:25-31  (C2b)
# 10 unit-test instruments      reference.rs:10244-10297     (§13.3)
# 11 matrix rows                tests/…sloppy_tests.rs:224-305; tests/…sloppy_number_key_tests.rs:285 (§13.1-13.2)
# 12 open lists                 tests/…duplicate_formals:312; tests/…immediate_call:317;
#                               tests/…function_tests:661; tests/…function_runtime:107, :255 (§13.4)
# 13 new witnesses              tests/javascript_es5_own_this_tests.rs   (W1-W4, W7-W14)
```

```
rg -n 'own this|own-this' src tests                       # 11 spelled hits (§13)
rg -n 'fn sloppy107_refusals_own_activation|p0_source_unimplemented_shapes_reject_precisely' tests
rg -n 'ast::Expr::This' src/javascript                    # 10 sites: 2 gates + lowering + emitters
rg -n 'function_this' src/javascript                      # 14 sites: binding, save/restore, consumers
rg -n 'e\.base\(' src/javascript/prelude                  # every one must be behind a tag test (R2)
rg -n 'tag_is\(var\(object\), value::OBJECT\)' src/javascript/prelude/object.rs   # get/put/delete gates
rg -n 'field\(var\(reference\), "strict"\)' src/javascript/prelude/object.rs      # strict consumption
rg -n '\.put\b' src/javascript --glob '*.rs'              # 8 call sites + registration (C2.2 table)
rg -n '\.delete\b' src/javascript --glob '*.rs'           # 3 call sites + registration (C2b)
rg -n 'enclosing_strict' src/javascript                   # 3 writers (script, source body, foreign body), readers per §3.1
rg -n 'Role::Put|Role::Delete|fn arity' src/javascript/private_reachability.rs    # arity constants (C2.3)
```

**Stop conditions.** If any of the following appear during implementation, stop and rewrite this document
rather than widen the slice: (a) a route reaches `e.base` on `this` without a tag test (R2); (b) a pin
probe shows the pin *does* substitute the global object for a bare call (→ take option (B), W4/W10 flip);
(c) an existing suite pins the pre-C2 TypeError for a **mode-1** site, i.e. for a syntactically-`this`
primitive write (that would mean the mode leaked and must be re-derived); (d) a strict `Function` body
shows a non-zero `enclosing_strict` *before* C2c, or still shows zero *after* it (R9/W13); (e) a pinned
test admits a legacy octal escape inside a strict `Function` body (→ re-scope C2c to the Reference
records only, R9); (f) a mode-1 write site is found that is not in the §6 C2.2 table (→ re-derive the
table; do not pass mode 1 by guess).
