# ES5 `Function(…)` and `load(path)` on the delivered eval-fragment seam

Status: design spike, **revision 2** (read-only for the code: no cargo, no build, no test run; only
this file was written). The revision re-probed the pinned oracle binary with `-e` and re-read every
anchor it adds or changes; pin probes are marked **[P]**, frontend/Core reads **[V]**, path-derived
**[T]**, unprovable-by-reading **[S]**.
Residual scope of **CEW-53**, continuing `evidence/es5-compat-eval-fragment-integration.md` (§n cited as *doc §n*).

| Tree | Identity | Cited as |
|---|---|---|
| Core | `rustscript-lang/rustscript` PR #53 head **42338480** (read-only cargo checkout `~/.cargo/git/checkouts/rustscript-ab116a0775a56744/4233848`, same tree as `Cargo.lock`'s pin) | **CORE** |
| Frontend | `worktrees/integration-es5-api` @ **4b6ac1b** (pin 42338480) | **FE** |
| Oracle | pinned mquickjs `pinned-6d4d7eb6/mqjs` (probed read-only in this revision) | **PIN** |
| Parser | `swc_ecma_parser-46.0.0` (lapin registry checkout, the version `FE Cargo.toml:22` locks) | **SWC** |

Anchors are `file:line`; the durable part is the function/const name in the text.

---

## 0. Verdict up front

1. **The delivered seam still carries the runtime half of both items.** `load` and the `Function`
   call/construct shape need **no new Core API**: compile-with-fragment-flavor →
   `append_source_fragment` → `install_appended_program` → `call_fragment_entry(entry, &[])` →
   completion record, plus per-VM module state for the values a fragment cannot address — exactly
   `eval_indirect`'s path (FE `src/runtime/eval.rs:378-422`) **[V]**.
2. **`load` first** — and more clearly than in revision 1: the load slice now owns the *only* new
   guest conversion the whole plan needs (§3.2), so `Function`'s params/body ToString (§4.6)
   inherits it instead of inventing a second one on top of a new value representation.
3. **`Function` has two entry forms, not one.** The call form `Function(…)` and the construct form
   `new Function(…)` must both reach the same guest adapter, and **the construct form needs a new
   `ConstructRoute` arm**: today it never reaches construction at all — it dies as a guest
   `TypeError` inside the pre-`Get` source gate (§4.4, `FE src/javascript/prelude/construct.rs:169-184`,
   `:225-283`). Widening that gate is *wrong* (it converts a `TypeError` into a host abort, §4.4),
   so the fix is classification, and the gate keeps its exact `0..=255` domain.
4. **`Function`'s hard part is still the realm's dispatch domain**, not Core: the realm's call
   switch is a guest-side table over `0..=255` source ids (FE `src/javascript/prelude/values.rs:688-714`),
   so a function made by a fragment needs a frontend-owned *foreign* code range plus a trampoline
   branch. **No Core value crosses that boundary** — a fragment-produced `Value::Callable` cannot be
   called by the realm's guest dispatch, and Core offers no public re-entrant arbitrary-callable
   invoke (CORE `src/vm/mod.rs:4306-4373`, `:4375-4395`, `:4688-4710`) **[V]**.
5. **No Core delta is required, including for byte-exact stderr.** Fatal text is closed
   frontend-side by a typed fatal and a private OS-message projection (§3.4); `D10` is left as an
   optional Core tidy-up and is explicitly *not* on the path. `D11` (deeper re-entrant bound) stays
   optional (§7).
6. Nothing here is measured (no build): no byte costs, no timings. Two items stay **[S]**.

---

## 1. The seam as delivered (facts both items build on)

**Fragment compile + append + install + run.** `Vm::append_source_fragment(source, flavor, options, label)`
CORE `src/vm/mod.rs:4547-4558` compiles through the public source-text entry and hands the compiled
program to `append_compiled_fragment` (`:4579-…`), which calls `Program::append_fragment(fragment,
fragment_locals, label, budget)` CORE `src/bytecode.rs:1086-1094` and then `install_appended_program`
CORE `src/vm/mod.rs:4629-4636` **[V]**. Append numbers everything after the parent's ids (doc §1), so
every live `ip`/slot/prototype id keeps its meaning; install is legal mid-dispatch and only refuses
shutdown / stream-completion / waiting / native depth CORE `src/vm/mod.rs:4645-4662` **[V]**.

**Entry run.** `Vm::call_fragment_entry(prototype_id, args)` CORE `src/vm/mod.rs:4748-4758` →
admission `:4762-4833` → `run_admitted_fragment_entry` `:4836-4916`. Args must be empty (`:4780-4786`);
the nested run pushes **only** the callable and enters with `argc = 0` (`:4867-4870`), then returns
`host_return.take().unwrap_or(Value::Null)` (`:4893`) **[V]**. Fuel/epoch stay exact errors
(`:4908-4914`) **[V]**. The synthetic entry prototype is appended **zero-arity** with
`parameter_slots: Vec::new()` CORE `src/bytecode.rs:1280-1301` **[V]**.

**The dispatch class that matters.** The adapter must be a hand-written `HostBindingKind::Static` +
`HostAdapterDescriptor::Static` (FE `src/runtime/eval.rs:172-184`), because a `&mut Vm` handler written
with `#[pd_host_function]` lands in `StaticStack`, which `call_fragment_entry` refuses while
`host_borrow_depth > 0` CORE `src/vm/mod.rs:4768-4772` (doc §1/I1) **[V]**.

**Completion channel already in place.** FE `src/runtime/eval.rs:348-376` builds/passes through the
realm's private Completion record (`kind`, `value`, `has_value`, `target`), and a fragment's tail value
is that record in fragment mode (FE `src/javascript/reference.rs:916-930`) **[V]**. The guest side
turns it into `Result<Completion, JsValue>` (FE `src/javascript/prelude/intrinsics.rs:7064-7196`) **[V]**.

**Carrier + globals plumbing a fragment reuses.** In fragment mode the carrier is a host call, not a
bootstrap: `compat_eval::realm_carrier()` lowered into a slot, with the declaration's `return_schema`
overwritten to the realm record schema (FE `src/javascript/lowerer.rs:8707-8730`) **[V]** — the
established trick for giving a host import an exact typed result under
`FrontendTypingPolicy::Strict` (FE `src/javascript/mod.rs:90-97`) **[V]**. Enclosing globals: the
parent publishes the env handle + name layout once (FE `src/runtime/eval.rs:475-504`,
`src/javascript/lowerer.rs:9040-9062`), the fragment pins it through the catalog
(FE `src/runtime/eval.rs:287-332`, `src/javascript/lowerer.rs:7803-7818`) **[V]**.

**Root callable bindings stay fragment-local.** `root_callable_bindings_for` returns the fragment's own
relocated table for ids inside `[entry.prototypes, entry.prototype_id]` CORE `src/vm/mod.rs:1408-1418` /
CORE `src/bytecode.rs:638-656` **[V]**; there is still **no** external-binding channel (doc D2, CORE
`src/bytecode.rs:1380-1396`) — a fragment may not call the enclosing program's guest helpers by
binding. It does what it needs by *re-emitting* the prelude slice its source reaches
(`private_reachability::prune`, FE `src/javascript/lowerer.rs:7827-7835`) **[V]**.

**The metadata nodes already exist for all three globals.** `eval` (code 379), `load` (code 380) and
`Function` (code 378) already have demand-gated `KIND_FUNCTION` nodes allocated into the permanent
root frame — FE `src/javascript/prelude/intrinsics.rs:5862-5872` (eval), `:5883-5896` (load),
`:5905-5916` (Function) — and `load` already answers its pinned `name` (`:6818-6845`), reports `length`
through the inherited accessor (`:1911-1921`), and already sets `lower.load_used`
(FE `src/javascript/reference.rs:206-212`) **[V]**. So the remaining `load` guest work is exactly one
dispatch arm + one adapter; nothing about the value's identity is missing.

**A name resolved inside a fragment reads the same realm node.** A fragment never bootstraps the
permanent root frame — the bootstrap call is filtered out in fragment mode (FE
`src/javascript/lowerer.rs:9558`), the intrinsic readers skip the root-capacity ownership equality
(FE `src/javascript/prelude/intrinsics.rs:2640-2646`) and so does the collector
(FE `src/javascript/prelude/heap.rs:5424-5432`) — so a fragment that spells `load`/`Function`/`eval`
reads the enclosing realm's **own** node (FE `src/javascript/reference.rs:352-392`, the
`NameHit::Builtin*` arms read the `load_root`/`function_global_root` entries,
FE `src/javascript/prelude/intrinsics.rs:1638-1660`) **[V]**. That is why a nested `load` (§3.6, L6)
and a `Function(…)` written inside a loaded file need no new plumbing: the callee is the parent's node
(dispatch code 380/378), and the dispatch arm a fragment re-emits through
`private_reachability::prune` (FE `src/javascript/lowerer.rs:7827-7835`) carries the same case.

**The two `new`-site gates that decide blocker 1.** One `new` site resolves through
`construct_route` (FE `src/javascript/reference.rs:9143-9267`), and the `ConstructRoute::Source`
arm of `lower_new_expr` (FE `src/javascript/lowerer.rs:6394`) calls `lower_source_construct`
(`:6835`), which emits the pre-`Get` gate `append_check` (`:6878-6885`). `append_check` accepts only
`KIND_FUNCTION` with code `< 256` (or the internal-error code) — FE
`src/javascript/prelude/construct.rs:225-283`, `int(256)` at `:263` — and the construct helper repeats
that gate at `:169-184`, `int(256)` at `:171` **[V]**.

---

## 2. Pinned oracle facts (probed, not recalled)

All rows are byte-exact `mqjs -e` output from this revision, run in a scratch cwd with the fixtures
written there. (Rows the revision did not re-probe are marked *(r1)* and were probed by the previous
revision.)

### 2.1 `load`

| Probe | Exit | stdout | stderr |
|---|---|---|---|
| `load("missing.js");` *(r1)* | 1 | *(empty)* | `missing.js: No such file or directory` |
| `load()` | 1 | — | `undefined: No such file or directory` |
| `load(null)` | 1 | — | `null: No such file or directory` |
| `load(true)` | 1 | — | `true: No such file or directory` |
| `load(3)` | 1 | — | `3: No such file or directory` |
| `load({})` | 1 | — | `[object Object]: No such file or directory` |
| `load(new Date(0))` | 1 | — | `[object Object]: No such file or directory` |
| `load(["a"])` | 1 | — | `a: No such file or directory` |
| `load(function(){})` | 1 | — | `function () {\n    [native code]\n}: No such file or directory` |
| `load("")` | 1 | — | `No such file or directory` (**no path prefix at all**) |
| `load("ok.js")` (`print("loaded-ok"); 1+1;`) *(r1)* | 0 | `loaded-ok`, `undefined` | — |
| `load("BOM.js")`, U+FEFF first byte | 1 | — | `SyntaxError: unexpected character` + `at BOM.js:1:1` + `at load (native)` |
| `load("bommid.js")`, U+FEFF at byte 11 of line 1 | 1 | — | `SyntaxError: unexpected character` + `at bommid.js:1:12` + `at load (native)` |
| `load("ret.js")` (`return 9;`) *(r1)* | 1 | — | `SyntaxError: return not in a function` + frames |
| `load("boom.js")` (`throw {code:7}`) *(r1)* | 1 | `{ code: 7 }` | — |
| `try { load("boom.js"); } catch(e) { print("caught", e.code); }` *(r1)* | 0 | `caught 7` | — |
| `load("glob1.js")` (`var filevar = 41;`), then `print(typeof filevar, filevar)` | 0 | `number 41` | — |
| `load("glob2.js")` (`filevar2 = 42;`, undeclared) | 1 | — | `ReferenceError: variable 'filevar2' is not defined` + frames |
| `var x=1; load("shadowvar.js")` (`var x = 99;`), then `print(x)` | 0 | `99` | — |
| `var x=1; load("assignx.js")` (`x = 99;`), then `print(x)` | 0 | `99` | — |
| `var x=7; load("readx.js")` (`print("inner", x);`) | 0 | `inner 7` | — |
| `load("outer.js")` where the file loads `rel.js` *(r1)* | 0 | `rel-ok` | — |
| `load("/etc")` (directory) *(r1)* | 134 | — | `*** buffer overflow detected ***` (mqjs bug) |

Derived pin **[P]**:
- The path argument is ToString'd (`3`, `{}`, `null`, `true`, missing → `undefined`), and for **every**
  object kind the pin answers `[object Object]` except Arrays (join) and Functions (source text).
  An **empty** path text prints the bare OS message with **no** `": "` separator.
- A non-openable path is a **process-fatal** error: nothing further runs, exit 1, one stderr record
  `<path>: <os message>` with **no stack frames**.
- **U+FEFF is rejected anywhere in the file**, at the exact position of the character (1:1, 1:12) —
  it is *not* whitespace to the pin's lexer. Message class `SyntaxError: unexpected character`.
- **Compile failure of the file is also fatal** (unlike `eval`/`Function`) and carries stack frames
  (`at <path>:<line>:<col>`, `at load (native)`).
- A **throw inside the file is an ordinary catchable exception** with exact payload identity.
- `load` **always returns `undefined`**; the file's completion value is discarded.
- The file executes at **global scope**: `var x` (declared, new **or** already-global) becomes/overwrites
  a global of the enclosing program; `x = …` to an already-global name writes it; `y = …` to a name
  that is not a global raises a catchable `ReferenceError`.
- Relative paths resolve against the **process cwd**.

### 2.2 `Function`

| Probe | Result |
|---|---|
| `Function("a","return a")(7)` *(r1)* | `7` |
| `print(new Function("return 2")())` | `2` |
| `var f = new Function("this.k=1;"); typeof f` | `function` (a construct-form result is the function itself when the body returns a non-object) |
| `Function("a","b","return a+b")(1,2,3)` *(r1)* | `3` (extra args ignored) |
| `Function("a","return a")()` *(r1)* | `undefined` (missing arg is `undefined`) |
| `Function("a,b","return a+b").length` *(r1)* | `2` — params counted after comma-splitting |
| `Function("").length` / `.name` *(r1)* | `0` / `anonymous` |
| `var f=Function("a","return a")`: `hasOwnProperty("prototype")`, `typeof f.prototype`, `f.prototype.constructor===f` *(r1)* | `true`, `object`, `true` |
| `Object.keys(Function("a","return a"))` *(r1)* | `[ ]` (no own **enumerable** rows) |
| `Function("return 1") === Function("return 1")` *(r1)* | `false` (fresh identity per construction) |
| `var f=Function("return this"); f.call(42)` *(r1)* | `42` |
| `var g=9; Function("return g")()` *(r1)* | `9` (body sees enclosing **globals**) |
| `function h(){var loc=5; return Function("return typeof loc");} h()()` *(r1)* | `undefined` (no enclosing function locals) |
| `try { Function("throw 5")(); } catch(e){}` *(r1)* | caught `5` |
| `try { var f = Function("return )"); } catch(e){}` *(r1)* | caught `SyntaxError: expecting '}'` |
| `try { Function("1","return 1"); } catch(e) { print("caught", e.name); }` | `caught SyntaxError` (an invalid formal parameter name is a **construction-time, catchable** SyntaxError) |
| `Function(3)` then `f()` | `undefined` — a body of `3` is an expression statement, so the call returns `undefined` (JS-correct, *not* a ToString failure) |
| `Function(3,"return 7")` | uncaught `SyntaxError: missing formal parameter` — the number is ToString'd to `3`, then refused as a formal |
| `Function("a","return a").toString()` *(r1)* | `function anonymous() {\n    [native code]\n}` |
| `Function.prototype.call.call(f, null, 4)` *(r1)* | `4` |
| `var f=Function("this.x=1;"); var o=new f(); print(o.x)` | `1` — **`new` on a Function-made function works in the pin** (see §4.4 scope note) |
| `var Function=function(){this.x=5;}; print(new Function().x)` | `5` — a **shadowed binding wins** over the intrinsic |
| `function F(){this.y=7;} print(new F().y, new F instanceof F)` | `7 true` |
| `function f(){this.z=3;} var g=function(){this.w=4;}; print(new f().z, new g().w)` | `3 4` — lowercase/`F` spellings are ordinary source constructions |

---

## 3. `load(path)` — design

### 3.1 Surface

Three new pieces, all frontend: the host handler, one guest adapter, and the shared value→text
helper (§3.2).

```rust
// FE src/runtime/eval.rs (same catalog/module as eval: one demand-gated surface)
pub const LOAD_FILE_FUNCTION: &str = "compat_eval::load_file";
pub const LOAD_FATAL_MARK: &str = "\u{1}load-fatal\u{1}";   // see §3.4

// Static, no carrier operand: the fragment obtains its own carrier from
// `compat_eval::realm_carrier` (FE lowerer.rs:8707-8730), exactly as eval's fragment does.
fn load_file(vm: &mut Vm, args: &[Value]) -> VmResult<CallOutcome>;
//   args[0]: String — the already-ToString'd path, produced by the guest adapter (§3.2)
//   Ok(Return(one(completion_record)))            on success: kind RETURN, value = realm undefined
//   Ok(Return(one(record(COMPLETION_THROW, …)))) when the file threw
//   Err(VmError::HostError(LOAD_FATAL_MARK + "<path>: <os message>"))       on open/read failure
//   Err(VmError::HostError(LOAD_FATAL_MARK + "<path>: SyntaxError: … at <path>:<l>:<c>")) on compile refusal
//   Err(error) unchanged for FragmentError::Frame / fuel / epoch
```

Guest side mirrors the eval adapter's *shape* (FE `src/javascript/prelude/intrinsics.rs:7064-7196`)
but **not its conversion** (§3.2):

1. dispatch branch for `LOAD_CODE` (380) added next to the eval branch (FE
   `src/javascript/prelude/values.rs:1029-1042`; code const FE `src/javascript/prelude/intrinsics.rs:146-152`)
   **[V]** — today a function-kind node with an unhandled code falls into the callable arm's terminal
   `assert false` (FE `src/javascript/prelude/values.rs:687), which lowers to
   `BuiltinFunction::Assert` ⇒ `HostError("assertion failed")` (CORE `src/builtins/runtime/core.rs:58`,
   `:958`, recognised at `:1319`), i.e. `load("x")` **aborts the run today**, it is not a realm
   TypeError. Adding the branch replaces an abort with the pinned behaviour — a strict improvement in
   fail-closed terms;
2. a gated `load_api` wrapper (guest, lowered like the eval adapter; `lower.load_used`
   FE `src/javascript/reference.rs:206-212`, Cell FE `src/javascript/lowerer.rs:258`) that
   (a) reads `args[0]`, or `undefined` when absent; (b) converts it with the **managed ToString**
   helper of §3.2 (`__compat_es5_managed_to_string`, *not* the units bridge); (c) calls
   `compat_eval::bind_realm(carrier)` once (the `bound` line in eval's adapter,
   FE `:7108-7112`); (d) calls `compat_eval::realm_carrier()` once so the appended fragment's import
   resolves (FE `:7110-7113`); (e) calls `load_file(path_text)`; (f) maps `RETURN` →
   `result_ok(completion_return(undefined))` (**always `undefined`**), `THROW` →
   `result_err(record.value)`, fatal → nothing (the VM stops).

### 3.2 ToString of the path — a real conversion, not the units bridge

Revision 1 said "reuse the existing ToString path — `units_helper` + `CompatUnitsToText`
(intrinsics.rs:7091-7100)". That is **not a ToString**, and this is the blocker-4 fix **[V]**:

- `units_helper` is `ensure_print_managed_to_units` (FE `src/javascript/lowerer.rs:596-606`) and
  `units_to_text` is Core `BuiltinFunction::CompatUnitsToText` (FE `src/javascript/prelude/intrinsics.rs:7093`):
  a **String → UTF-16 units** bridge, i.e. a *format* step, not a conversion.
- The adapter applies it only inside `branch(tag_is(var(value), value::STRING), normal, passthrough)`
  (FE `src/javascript/prelude/intrinsics.rs:7182`), and `passthrough` is
  `result_ok(completion_return(var(value)))` (`:7074-7077`) — **a non-String actual is returned
  unchanged**. That is correct for `eval(3)` and useless for `load(3)`.
- The realm's own `String(value)` helper cannot cover this either: its stated domain is String, Number,
  Boolean, Null, Undefined and *direct TypeError instances*; "other Object arguments remain outside
  this domain" (FE `src/javascript/prelude/string_call.rs:1-16`), and a plain object takes the
  `failure` arm (`:68-76`, `:152-190`) — a guest `TypeError`, not `[object Object]`.

So `load` needs a conversion the realm does not have. Fix: **one new private guest helper**, shared
with `Function`'s params/body (§4.6):

```
__compat_es5_managed_to_string(carrier, value, frame) -> String      [no guest failure]
  STRING                          → value unchanged
  NUMBER                          → lower.number_string_managed()      (ES5 9.8.1 producer)
  BOOLEAN | NULL | UNDEFINED       → lower.fixed_scalar_string()
  OBJECT (KIND_OBJECT, …)         → the 15-unit ASCII literal "[object Object]"
                                    published through the UTF-16 bridge (units_to_managed)
```

Every arm reuses an existing producer, and all three prerequisites are installed *unconditionally*
for any realm that installs the ordinary object runtime — FE `src/javascript/lowerer.rs:9257-9272`
(`ensure_number_string_prerequisites`, `append_fixed_scalar_string_helper`) with the producers at
`src/javascript/lowerer.rs:1573-1578` (`number_string_managed`), `:1590-1594` (`fixed_scalar_string`),
`src/javascript/lowerer/number_key.rs:58-76`, `src/javascript/lowerer/fixed_scalar_string.rs:25-60`
(and its out-of-profile `assert` at `:55-63` — hence the exact tag dispatch, not a
"try the scalar producer"). `[V]`

The object text is a *literal*, not a brand walk: `units_to_managed` on 15 ASCII units, the same
mechanism `fixed_scalar_string.rs:13-33` (`append_ascii`) already uses. Pin parity: plain objects and
`Date` answer `[object Object]` (§2.1) ✓; **Arrays (`join`) and Functions (`toString` source text)
diverge** — recorded as R9, because `Array.prototype.toString` (code 325,
FE `src/javascript/prelude/intrinsics.rs:360`) and `Function.prototype.toString` (code 353,
`:80-81`) are separate dispatch features and a host adapter cannot call into their arms.

Witnesses: L3 (`load()`, `load(3)`, `load({})`, `load(null)`, `load(true)`) and F2
(`Function(3,"return 7")` → catchable `SyntaxError`).

### 3.3 Host handler

```rust
fn load_file(vm: &mut Vm, args: &[Value]) -> VmResult<CallOutcome> {
    let path = /* args[0] as String, else HostError */;
    let text = std::fs::read_to_string(&path)                        // cwd-relative, same as PIN
        .map_err(|error| fatal(&path, &os_message(&error)))?;        // §3.4: bare OS text
    reject_bom(&path, &text)?;                                       // §3.5: SWC would accept it
    let pinned = /* module_state::<EvalRealmBinding>().globals().cloned() — identical to eval */;
    let options = fragment_compile_options(pinned.as_ref())          // identical to eval (FE eval.rs:287-321)
        .map_err(|_| fatal(&path, &"global layout exceeds the catalog description cap"))?;
    let entry = vm.append_source_fragment(&text, javascript_es5_fragment_flavor(), &options, Some(&path))
        .map_err(|error| match error {                               // EVERY arm is fatal for load
            FragmentError::Compile(error) => fatal(&path, &compile_message(&text, &error)),
            FragmentError::Append(_) => fatal(&path, &"fragment budget or append contract refused the file"),
            FragmentError::Frame(error) => error,                    // fuel/epoch/shutdown stay exact
        })?;
    let value = vm.call_fragment_entry(entry.prototype_id, &[])?;
    Ok(CallOutcome::Return(CallReturn::one(completion_of(value))))
}
```

Differences from `eval_indirect` (FE `src/runtime/eval.rs:378-422`) **[V]**: (a) the source is a file's
text read at the **process cwd** rather than a guest String; (b) compile/append refusal is a
**fatal error** here and a `COMPLETION_COMPILE_FAILURE` record (FE `eval.rs:66`, `:396-411`) there;
(c) a leading/embedded U+FEFF is rejected before compiling (§3.5). Everything else — the pinned
catalog, the label, the entry call, the completion passthrough — is byte-for-byte the same.

### 3.4 Fatal text and exit status (the blocker-3 fix)

**What happens today, exactly.** `Err(VmError::HostError(msg))` leaves `machine.run()` (FE
`src/javascript/cli.rs:452-456`), which renders with Core `render_vm_error`
(CORE `src/vm/diagnostics.rs:3-22`). That renderer adds `runtime error: `, then the `VmError`'s own
`Display` — and `HostError`'s `Display` is `"host error: {message}"` (CORE `src/vm/mod.rs:259`)
— then `\nat ip …` plus, when the program carries debug source, a `\n{line} | {text}\n  | ^` caret
block (`diagnostics.rs:7-19`). Revision 1 showed only the first prefix, so today's text is:

```
pin : missing.js: No such file or directory
ours: runtime error: host error: missing.js: No such file or directory
      at ip 1234 (line 1)
        1 | print(load("definitely-missing.js"));
          | ^
```

Three prefixes/tails to drop, so "D10 alone" (a `VmError::Fatal` rendered verbatim) is a Core
change that today's path does not need. Fix, frontend-only:

1. **`os_message`** — `io::Error`'s `Display` for an OS error is `"{strerror} (os error {n})"`; the pin
   carries the strerror text alone. Project it without a locale or `libc` dependency (FE
   `Cargo.toml:20-22` has no `libc`): take `error.to_string()`, and if it ends with
   `format!(" (os error {})", error.raw_os_error().unwrap())`, strip exactly that suffix.
   A non-OS error (`raw_os_error()` = `None`, e.g. `read_to_string`'s
   `InvalidData` → `stream did not contain valid UTF-8`) has no suffix and passes through unchanged.
   → `missing.js: No such file or directory`, `eacces.js: Permission denied`, `dir.js: Is a directory`.
2. **`fatal_text(path, message)`** — `path.is_empty() ? message : format!("{path}: {message}")` (the
   pin prints the bare message for an empty path, §2.1). The path text is used **verbatim**, newlines
   and all (the pin does the same for `load(function(){})`), so the fatal record is one *record*,
   not necessarily one *line*.
3. **`fatal(path, message) -> vm::VmError`** — `VmError::HostError(LOAD_FATAL_MARK.to_owned() + &fatal_text(path, message))`,
   so every `map_err(…)?` in §3.3 both annotates and marks one fatal. The §3.3 payload kinds (OS
   message, compile message, layout-cap message) are the only producers; nothing else in the frontend
   mints the mark.
4. **Typed fatal instead of a rendered `VmError`** — the mark `LOAD_FATAL_MARK` is a private sentinel
   prefix on the `HostError` payload; `run_es5_source_to_halt` matches it *before* rendering:

```rust
// FE src/javascript/cli.rs:450-456
Err(error) => match error {
    vm::VmError::HostError(message) if message.starts_with(LOAD_FATAL_MARK) => {
        return Err(Box::new(LoadFatal(message[LOAD_FATAL_MARK.len()..].to_owned())));   // Display = payload
    }
    error => return Err(vm::render_vm_error(machine, &error).into()),
},
```

`LoadFatal`'s `Display` is the payload; the eval route's `eprintln!("{error}")` +
`std::process::exit(1)` (FE `src/bin/pd-vm-compat-run.rs:242-248`) then prints **exactly one stderr
record, unadorned, and exits 1** — no `runtime error:`, no `host error:`, no `at ip`, no caret. The
sentinel is the only shared token between the host module and the route, it is a `pub const` in the
same module as `load_file`, and it can never collide with a pin message (§3.3's payloads never contain
U+0001). Costs one const, one `struct`, one `match` arm. **[V]** for every anchor, **[S]** for the
exact `exit 1` (the witness L1b asserts it).

`D10` is therefore **not needed** for this slice. If ever adopted it must be a *new*
`VmError::Fatal(String)` whose `Display` is the message verbatim **and** whose `render_vm_error` arm
returns it without the ip/caret tail — re-rendering `HostError` cannot work, because its `Display`
already injects `host error: ` (CORE `src/vm/mod.rs:259`). Keep it in §7 as optional.

### 3.5 U+FEFF (BOM) and text admission (the blocker-2 fix)

Revision 1 assumed "the parser rejects U+FEFF, PIN agrees". It does not, and the pin does:
**[V] [P]**

- `SWC src/lexer/whitespace.rs:10-32` lists `U+FEFF` (`ZWNBSP`) in `is_irregular_whitespace`
  ("Considered a whitespace character in JS"), and the `UNI` byte handler at `:129-145` bumps past it
  as whitespace. So a fragment whose file starts (or continues) with U+FEFF **compiles fine** —
  the file would silently run and `load` would return `undefined` where the pin exits 1.
- The frontend adds no rejection either: `parse_script` (FE `src/javascript/parser.rs:28-75`) feeds the
  text straight to `Lexer::new` / `parse_script`, and `admit_script` (`:71`) only walks the AST — a
  whitespace character and a skipped statement leave no AST trace. The only U+FEFF mentions in the
  frontend are unrelated String member lists (`src/javascript/prelude/stdlib_number.rs:10`,
  `src/javascript/prelude/object.rs:7020`). **[V]**
- The pin rejects U+FEFF **anywhere**, at the character's own position: `1:1` and `1:12` (§2.1).

Fix: `reject_bom` (FE `src/runtime/eval.rs`, called by `load_file` **before** compiling):

```
let byte = text.find('\u{feff}')  →  fatal(&path,
      &format!("SyntaxError: unexpected character at {path}:{line}:{col}"))
line = 1 + count of '\n' in text[..byte]
col  = 1 + count of chars in the text of that line before `byte`
```

- Message class is the pin's (`SyntaxError: unexpected character`); the position matches the pin's
  `1:1` / `1:12` probes for ASCII prefixes (an astral character before the BOM would shift a UTF-16
  column, recorded as R10; nothing else can move it).
- The check lives in the **host**, not in the parser or the guest: it must not change the main
  route's parse (`pd-vm-compat-run <file>` keeps today's whitespace tolerance, §8 R10), and it must
  run before `append_source_fragment` so a BOM'd file **never** becomes a fragment.
- Non-UTF-8 is not a SyntaxError in the pin's data (mqjs never reads it that way); we choose
  `read_to_string`'s own message, `<path>: stream did not contain valid UTF-8` (§3.3/§3.4), recorded
  in the semantics table.
- Witnesses: L4a (leading), L4b (mid-file at 1:12), L4c (invalid UTF-8).

### 3.6 Semantics table (load)

| Case | Behaviour | Witness |
|---|---|---|
| open/read fails (missing, EACCES, EISDIR) | **fatal**, exit 1, stderr `<path>: <os message>` (suffix stripped, §3.4), nothing after runs | L1b |
| path text is empty | **fatal** with the bare OS message (no `": "`) | L7 |
| non-UTF-8 file | **fatal** `<path>: stream did not contain valid UTF-8` | L4c |
| U+FEFF anywhere in the file | **fatal** `<path>: SyntaxError: unexpected character at <path>:<l>:<c>` (§3.5) | L4a/L4b |
| file compiles, runs, no throw | `load` returns realm `undefined`; the file's prints/effects are visible | L1 |
| file throws | catchable exception with the **exact** thrown payload record | L2 |
| fragment compile/append refusal | **fatal** (`SyntaxError: …` / budget message) — do *not* reuse eval's kind-9 record | L5 |
| fuel / epoch exhausted inside the file | fatal, original `OutOfFuel`/`EpochDeadlineReached` preserved (CORE `src/vm/mod.rs:4908-4914`) | doc §8 |
| `load()` / `load(nonString)` | §3.2 ToString first, then the file rules (`undefined`, `3`, `[object Object]`, `null`, `true`) | L3 |
| **the file assigns** `x = …` where `x` is an enclosing script global | **writes that realm env entry** (pinned-name store path, FE `src/javascript/reference.rs:4459-4470`, gated on `resolve == Missing` + `pinned_entry`) — parent observes it ✓ pin | L5b |
| **the file declares** `var x = …` where `x` is already an enclosing global | stays **fragment-local** and *shadows* the global for the rest of the file; the parent keeps its old value — **pinned divergence** (pin: overwrites the global), §8 R4 | recorded |
| **the file declares** `var y = …` where `y` is new | stays **fragment-local**, invisible to the caller afterwards — **pinned divergence**, §8 R4 | recorded |
| **the file assigns** `y = …` where `y` is declared nowhere and is not in the layout | lowering refusal (`y` is not a global of the enclosing realm) ⇒ **fatal compile refusal**; pin: catchable `ReferenceError` — divergence, §8 R4b | recorded |
| nested `load` inside a loaded file | allowed; bounded by `max_fragment_call_depth` (default **8**, CORE `src/vm/mod.rs:296`, `:4826-4830`) | L6 |

Revision 1's row "file's top-level `var x` where `x` is **already** an enclosing script global → writes
that realm env entry (FE `reference.rs:580-605`)" was **false**: `reference.rs:582-600` is the pinned
**read** (a `Missing` name resolves to `globals.pinned_entry` → `helpers.get`), and a `var` the
fragment declares resolves to its own binding — `Scan::access` pins only names the fragment does **not**
declare (FE `src/javascript/global_binding.rs:345-358`), and `store_local` writes the pinned entry only
when `resolve` is `Missing` (FE `src/javascript/reference.rs:4452-4470`, comment at `:4459-4464`).
The write path is the *assignment* row above, which L5b witnesses.

### 3.7 Path/security policy

- Capability is **opt-in per route**, exactly as eval is: the `compat_eval` module (which now carries
  `load_file`) is installed only by the eval-family route (FE `src/javascript/cli.rs:286-320`,
  `src/bin/pd-vm-compat-run.rs:231-250`) **[V]**. An embedding that does not install it gets a
  compile-time `install_host_function` absence → lowering error (not a runtime surprise).
- The route scan must widen: `EVAL_NAMES: [&str; 1] = ["eval"]` (FE `src/bin/pd-vm-compat-run.rs:19`)
  becomes `EVAL_FAMILY_NAMES = ["eval", "Function", "load"]`, because `load`/`Function` need the same
  catalog on the parent to lower at all. Keep the one-catalog rule: a source naming both a timer
  global and any family member stays refused (FE `:205-211`).
- No sandbox: `load` reads whatever the process can read, from the process cwd. mqjs parity, and the
  mitigation is that only a route that selected the family has it. State that in the route's doc
  comment and in the refusal message for a source that names `load` but reaches a VM without the module.
- **Never** read a path from a value we did not convert ourselves: the only guest-supplied input is
  the path text produced by `__compat_es5_managed_to_string` (§3.2), and it is opaque text.
- `load("/etc")` is an mqjs crash (§2.1); we ship the clean `Is a directory` fatal instead — a
  deliberate, documented non-reproduction.

---

## 4. `Function(…)` — design

### 4.1 Why the Core `Value::Callable` route does not work from the realm

Four facts, together decisive **[V]**:

1. Guest call sites do not emit Core calls to realm functions. The realm's
   `dispatch(carrier, func, receiver, args)` is a guest **switch over the function node's private code
   cell** mapping to a flat function index of *that* program (FE `src/javascript/prelude/values.rs:688-714`;
   call shell FE `src/javascript/lowerer.rs:5665-5690`) **[V]**. A fragment's function ids are a
   different program's `0..N`, so the parent switch cannot address them — doc D8, restated precisely.
2. `Vm::fragment_callable(prototype_id)` CORE `src/vm/mod.rs:4688-4710` only builds a callable for a
   **fragment entry** (`program.fragment_entry(prototype_id)` first) **[V]**; there is no
   `callable_for_prototype`.
3. `start_callable` / `invoke_callable` CORE `src/vm/mod.rs:4306-4318`, `:4375-4395` refuse unless
   `execution_frames.is_empty()` (`:4319-4323`) **[V]** — they cannot be used from inside a guest call,
   which is exactly where a `Function`-made function gets called.
4. `call_fragment_entry` rejects non-empty `args` and enters with `argc = 0` CORE
   `src/vm/mod.rs:4780-4786`, `:4867-4870` **[V]**. `enter_script_frame` requires **exact** arity —
   `prototype.arity != operands.len()` is `CallableArityMismatch` CORE `src/vm/mod.rs:2239-2245`, and
   `parameter_slots.len()` must equal the operand count `:2286-2292` **[V]** — while a JS function is
   variadic (§2.2).

⇒ a JS-level call of a `Function`-made function must arrive as a **re-entry of a zero-arg fragment
entry whose interior reads the receiver and the packed args array from the host**, not as a Core
callable call. This keeps arity exactness out of the picture entirely (§4.3).

### 4.2 Representation in the realm: a foreign function node

The realm's function node is a heap object (`KIND_FUNCTION = 4`, FE `src/javascript/heap.rs:87`) whose
header cells are `[2]=packed header, [5]=code, [6]=env, [7]=0, [8]=strict, [9]=FUNCTION_LENGTH(params)`
(FE `src/javascript/lowerer.rs:7616-7640`; `FUNCTION_LENGTH = 9` FE `src/javascript/heap.rs:151`) **[V]**.
`Function(…)` produces one of these with

- `code = FOREIGN_CODE_BASE + id` where `FOREIGN_CODE_BASE = 1024` (outside both the source domain
  `0..=255` and every intrinsic `>= 257`, FE `src/javascript/prelude/intrinsics.rs:16-214`) and `id`
  indexes a host-side per-VM table **[S]** — verify that `Emit::decoded` accepts a value ≥1024 in the
  code cell (FE `src/javascript/prelude/object.rs:210-214`); the node creation itself writes an `i64`
  unchanged (`lowerer.rs:7616-7640` writes `(5i64, code_id)`);
- `FUNCTION_LENGTH = params.len()` (after comma-splitting) → the existing inherited
  `Function.prototype.length` accessor already reports it (FE `src/javascript/prelude/intrinsics.rs:1911-1921`)
  **[V]**;
- an own `name` row `"anonymous"` (PIN) — the accessor resolves "the stored `name` row (empty for
  anonymous/bootstrap functions)" (FE `src/javascript/prelude/intrinsics.rs:6724-6740`) **[V]**;
- an own `prototype` object row plus the `constructor` back-link (PIN `hasOwnProperty('prototype')`,
  `f.prototype.constructor === f`) — **does not exist today**: a realm source-function node allocates
  `own_rows = length [+ name]` and no `prototype` row (FE `src/javascript/lowerer.rs:7607-7640`) **[V]**.
  Same class of missing-row work the metadata slice started for `Function` itself
  (FE `src/javascript/prelude/intrinsics.rs:1931-1938`).

Identity: `f === f` and `Function("…") !== Function("…")` fall out of heap reference identity — **no
guest identity work** and no Core identity either.

### 4.3 Call path (no Core delta), end to end

```
guest dispatch (realm)                  host (same VM, Static dispatch)
  branch code >= FOREIGN_CODE_BASE  →    compat_eval::call_foreign(id, receiver, args)   [1 call]
                                            store receiver/args in module state
                                            call_fragment_entry(entry_pid, &[])   (depth +1)
                                              fragment root: body of the function
                                                reads receiver/args through
                                                compat_eval::foreign_receiver() / foreign_args()
                                            completion record → out (ok/thrown)
```

Module-state layout (per-VM, exactly the `EvalRealmBinding` precedent — it already stores a `Value`
`carrier`, FE `src/runtime/eval.rs:154-170`):

```rust
struct ForeignFunction { prototype_id: u32, carrier: Value, arity: u8 }
struct EvalRealmBinding { /* …existing… */ foreign: BTreeMap<i64, ForeignFunction>,
                          pending_receiver: Option<Value>, pending_args: Option<Value>, next_id: i64 }
```

Body lowering: the fragment root **is** the function body. It needs the three scoped slots the
lowerer already exposes for function bodies — `function_this: Option<u16>` and
`function_args: Option<u16>` (FE `src/javascript/lowerer.rs:385-387`, consumed at `:1690-1700`,
`:2082-2100`, `:5388`) plus `carrier_override: Option<u16>` (`:388-390`) — bound to slots whose
initialisers are the host imports (`receiver` → `function_this`, `args` → `function_args`, and the
carrier as fragment mode already does). This is a **new lowering entry** `lower_fragment_function(...)`
next to `lower_fragment` (FE `src/javascript/lowerer.rs:7803-7818`) holding the fragment-mode
completion tail (FE `src/javascript/reference.rs:916-930`) **[S]**: a spike must confirm that an
undeclared, host-import-seeded slot is accepted and that the `this`/`arguments` paths lower on it.

**Alternative shape (rejected for slice F1, recorded for the future):** entry parameters via Core
**D1** — `append_fragment` carrying `arity` + `parameter_slots` into the synthetic entry (CORE
`src/bytecode.rs:1288-1301` pushes a zero-arity/`parameter_slots: Vec::new()` prototype today),
`call_fragment_entry` forwarding `args` into `execute_call_value(argc, …)` (`:4870`), and seeding at
`enter_script_frame`'s parameter loop (CORE `src/vm/mod.rs:2352-2360`). It removes the two `pending_*`
module-state values and makes the seed part of the frame. It does **not** remove the arity problem
(§4.1 fact 4). Recommendation: module state now (zero Core work), D1 when someone has to add a second
seed anyway.

### 4.4 The construct form: `new Function(…)` (the blocker-1 fix)

**Today's path, step by step [V].** `new Function("return 2")` never reaches construction:

1. `construct_route_in_scope` (FE `src/javascript/reference.rs:9155-9267`) tries, in order,
   `syntax_error_one`/`range_error_one`, then `Array`/`ArrayBuffer`/`TypedArray` by alias or spelling,
   `Object`, `Error`, `TypeError`/`RangeError`, optional errors, `Number`/`String`/`Boolean`, and
   `Date`. `Function` matches **none** of them (its name resolves `NameHit::BuiltinFunction`,
   FE `:199-210`), so the function falls through to `ConstructRoute::Source` — `:9266`.
2. `lower_new_expr` (FE `src/javascript/lowerer.rs:6339-6394`) takes the `Source` arm at `:6394` →
   `lower_source_construct` at `:6835`.
3. `lower_source_construct` emits the pre-`Get` callee gate `append_check` (FE `:6878-6885`).
4. `append_check` accepts a `KIND_FUNCTION` node only when its code is `< 256` (or the internal-error
   code): FE `src/javascript/prelude/construct.rs:225-283`, `int(256)` at `:263`. `Function`'s node
   carries `FUNCTION_GLOBAL_CODE = 378` (FE `src/javascript/prelude/intrinsics.rs:137`,
   asserted `:148`), so the gate answers a **guest `TypeError`** and nothing is constructed.

**Widening that gate is the wrong fix.** Suppose `int(256)` at `construct.rs:263` and `:171` accepted
378: the gate would pass and `lower_source_construct` would call the construct helper
(`construct.rs:28-212`), which then calls the realm's `dispatch(carrier, func, instance, args)`
(`:113-119`). The realm's switch has arms for `0..=255` (`values.rs:688-714`), poison codes and
`API_CODE`s — **no 378 arm** — so 378 falls into the terminal `assert false` (`values.rs:687`) and the
run aborts with `HostError("assertion failed")` (CORE `src/builtins/runtime/core.rs:58`, `:958`).
That converts a typed, catchable guest refusal into a host abort: strictly worse. **So
`construct.rs:169-184` and `:225-283` keep their exact `0..=255` domain, and the fix is a route.**

**The route.**

- New variant `ConstructRoute::FunctionGlobal` in the enum (FE `src/javascript/reference.rs:8701-8730`),
  documented as "`new Function(…)`: the realm's Function global is a constructor, not a source function".
- Produced in `construct_route_in_scope` **immediately before the `ConstructRoute::Source` tail**
  (`:9266`) — after the `Date` test, so no earlier arm can capture it and it cannot capture theirs —
  and **only** when both hold:
  (a) `unwrap_parens(&construct.callee)` is `ast::Expr::Ident` with `ident.sym == "Function"` — the
  **exact** spelling, case-sensitive; and
  (b) `resolve_at(lower, "Function", scope)` is `NameHit::BuiltinFunction`.
  (b) is the precedence rule: a `var Function = …`, a parameter, a catch binding or any other binding
  resolving `Local`/`Outer`/`Global` is **not** the intrinsic and keeps the ordinary `Source` route —
  pin-exact (§2.2: shadowed → `5`). Case: only `Function` ever matches, so `new F()`, `new f()`,
  `new g()` stay source constructions — pin-exact (`7 true`, `3 4`).
- `ConstructRoute::may_return_guest_err` gains it (FE `:8741-8760`): a construction-time parse error is
  a guest `Err` (§2.2). `actuals_are_proven_safe` answers `false` for it (`:8747-8812`) — the refusal
  depends on the ToString'd text, so no literal proof can close the channel.
- `validate_new_expr` gains an arm (FE `:9366-9425`): validate the actuals with `validate_expr`,
  set `needs_ordinary_realm` and return `ProfileFact::scalar(Kind::Function)`
  (`function_global_used`/`function_name_used`/`function_to_string_used` were already set by the
  `NameHit::BuiltinFunction` resolution, FE `:199-210`).
- `lower_new_expr` gains an arm (`src/javascript/lowerer.rs:6394`) → new
  `lower_function_construct(construct)`:
  - evaluate each actual left→right into one guest Array (spreads are already refused by admission);
  - **do not evaluate the callee** — the callee is the exact intrinsic `Ident`, whose read is
    side-effect-free and would only re-produce the same permanent-root node;
  - `consume_value_result(guest_call(function_construct_api, [carrier, args_vector]))` — the *same*
    guest adapter the call form uses (below), so the two forms cannot drift;
  - no `Get(F, "prototype")`, **no** `append_check`, **no** construct helper: the new-form result is
    the adapter's `Result` (the realm function node on success, a catchable `SyntaxError` on failure).
- The **guest adapter** `__compat_es5_function_construct_api(carrier, args)`:
  1. `argc = args.length`; each actual is converted with `__compat_es5_managed_to_string` (§3.2),
     left→right, in pinned order;
  2. `argc == 0` → `("", "")`; `argc >= 1` → `params_text = join(ToString(args[0..argc-1]), ",")`,
     `body_text = ToString(args[argc-1])`;
  3. calls `compat_eval::function_construct(params_text, body_text)`; the host
     (a) splits `params_text` on `,`, trims each part and drops empties → the formal list + `arity`;
     (b) compiles `body_text` through `append_source_fragment` with the fragment flavor, a catalog
     marker naming the formals, and the same pinned-layout manifest eval uses (§3.3's `pinned`);
     (c) appends/installs it, stores `(entry.prototype_id, carrier, arity)` at a fresh foreign id,
     and returns that id as `Int`;
  4. guest builds the node of §4.2 (`code = FOREIGN_CODE_BASE + id`, `FUNCTION_LENGTH = arity`),
     returning `result_ok(node)`; the host's refusal returns `result_err(realm error)`:
     a compile refusal maps to the realm's `SyntaxError` when the parent already demanded it, else the
     pinned `TypeError` allocator (the same fallback as eval's kind-9 mapping,
     FE `src/javascript/prelude/intrinsics.rs:7098-7110`), and a fragment-budget refusal maps to the
     same class as eval's.

**How the compile knows the root is a function body.** A `&'static` source plugin's only per-compile
input is the host catalog, so the formals ride in a **catalog marker**, exactly the mechanism the
pinned globals already use: `compat_eval::eval_globals_manifest` (FE `src/runtime/eval.rs:54-58`)
carries `PinnedGlobals::encode()` in a host-function *description*, decoded by
`pinned_globals_from_catalog` (FE `:326-332`). `function_construct` adds one sibling marker
`compat_eval::function_body_manifest` whose description encodes `arity|param|param|…`, and
`fragment_mode` lowering decodes it into `lower_fragment_function(params)` (§4.3) with the pinned
layout decoded the same way **[V]** for the mechanism, **[S]** for the new marker. Consequences worth
stating:

- the entry prototype stays **zero-arity with `parameter_slots: Vec::new()`** (CORE
  `src/bytecode.rs:1288-1301`) — unchanged, because args arrive from the host, not the frame (D1
  stays unnecessary, §7);
- each formal is an ordinary **fragment-root local**, declared by `lower_fragment_function` and
  seeded in the prologue from `foreign_args()` by index (missing index → `undefined`, extra actuals
  ignored), so duplicate-name and `arguments`-shadowing rules keep using the existing activation
  machinery;
- the marker is a fresh description per compile, so two `Function(…)` constructions in one process
  never share formals accidentally;
- `arity` is computed where the params are known (the host, on the split) and passed back with the
  id, so `FUNCTION_LENGTH` never needs a second split in the guest;
- `Function(…)` **call form**: the same adapter, reached through a new dispatch arm for
  `FUNCTION_GLOBAL_CODE` (378) next to the eval arm (FE `src/javascript/prelude/values.rs:1029-1042`).
  Today that code hits the terminal `assert false` (`values.rs:687`) ⇒ host abort, so the arm replaces
  an abort with the pinned behaviour. `new Function(…)` and `Function(…)` therefore share one
  conversion, one compile path and one failure mapping.

**Fail-closed for every other non-source callee [V].** Nothing else changes:

| Callee of `new` | Route | Answer |
|---|---|---|
| `Function` (exact, unshadowed) | `FunctionGlobal` | construction (new-form) |
| `F`/`f`/`g` holding a **source** function node (`0..=255`) | `Source` | construction (today's path) |
| `eval`, `load`, `print`, `gc` (CVM/API codes ≥ 380) | `Source` | `append_check` → guest `TypeError` (JS-correct: not constructors) |
| `Function.prototype.call`/`bind` results, bound/alias intrinsics | `Source` | guest `TypeError` |
| any plain object, `undefined`, a number | `Source` | guest `TypeError` |
| a **foreign** function node (`code ≥ 1024`, i.e. made by `Function(…)`) | `Source` | guest `TypeError` — **out of scope in F1/F2**, recorded (R12); pin constructs it (§2.2), so this is a *typed, fail-closed divergence* lifted by the deferred slice that also gives the foreign node a `prototype` row **and** a construct arm in `helper_construct` + `dispatch`. Widening `append_check` before that dispatch arm exists would restore the host abort above. |

### 4.5 Choke points that must learn the foreign range / the new route (frontend, exhaustive by grep)

| Site | Today | Needed |
|---|---|---|
| `ConstructRoute` enum FE `src/javascript/reference.rs:8701-8730` | no `Function` variant | add `FunctionGlobal` (+ `may_return_guest_err` `:8741-8760`, `actuals_are_proven_safe` `:8747-8812`) |
| `construct_route_in_scope` FE `:9155-9267` | `Function` → `Source` (`:9266`) | new arm before the `Source` tail, keyed on exact spelling **and** `NameHit::BuiltinFunction` |
| `validate_new_expr` FE `:9366-9425` | match without the new arm | new arm → `validate_expr(actuals)`, `needs_ordinary_realm`, `ProfileFact::scalar(Kind::Function)` |
| `lower_new_expr` FE `src/javascript/lowerer.rs:6339-6394` | `Source` arm only | new arm → `lower_function_construct` |
| `Scan::note_construct` FE `reference.rs:1899-1931` | consumes `needs_guest_throw` | unchanged once `actuals_are_proven_safe` answers `false` |
| `construct.rs` gates FE `src/javascript/prelude/construct.rs:169-184`, `:225-283` | `0..=255` | **unchanged, deliberately** (§4.4) — no widening until a foreign construct arm exists |
| `values.rs` dispatch switch FE `:688-714` (source arm, poison codes) | codes `0..=255` call a flat function; everything else → poisons/`assert false` (`:687`) | `FOREIGN_CODE_BASE <= code < FOREIGN_CODE_LIMIT` → `compat_eval::call_foreign(id, receiver, args)`; plus arms for `FUNCTION_GLOBAL_CODE` (378) and `LOAD_CODE` (380) mirroring `:1029-1042` |
| `Function.prototype.call`/`apply` argument-forward classification FE `src/javascript/prelude/object.rs:11086-11105`, `:11832-11845` | `source = target < SOURCE_FUNCTION_CODE_LIMIT (256)` | `source = target < 256 \| is_foreign(target)` so a `Function`-made function forwards *all* args (§2.2 `call`/`apply`) |
| name/`name`/`toString` accessor FE `src/javascript/prelude/intrinsics.rs:6724-6740`, `:6818-6860` | answers builtin names by exact code, else own `name` row | foreign codes answer the own `name` row (`anonymous`); `toString` renders `function anonymous() {\n    [native code]\n}` |
| `typeof` / `kind` classification | `KIND_FUNCTION` | unchanged (already answers `function`) |
| code-domain asserts FE `src/javascript/prelude/intrinsics.rs:16-214` | 256 is the exclusive boundary; `LOAD_CODE < 512` (`:151`) | add `const _: () = assert!(FOREIGN_CODE_BASE > LOAD_CODE …)` in the same style; keep `LOAD_CODE`/`FUNCTION_GLOBAL_CODE` inside `0..512` |
| route scan FE `src/bin/pd-vm-compat-run.rs:19` | `["eval"]` | `["eval","Function","load"]` |
| globals publication trigger FE `src/javascript/global_binding.rs:264-274` (consumed at `lowerer.rs:9040-9062`) | fires only for `name == "eval"` | must also fire for `Function` **and** `load` (pin: `var g=9; Function("return g")()` → `9`; our `var` is a script-frame local, §3.6/R4) |
| demand gating FE `src/javascript/reference.rs:196-212` | `function_global_used`, `eval_used`, `load_used` | `function_global_used` must additionally force the dispatch arm 378, `function_name_used` and the optional SyntaxError allocator; `load_used` forces arm 380 |

Grep recipe (each must return the sites above and nothing new):

```
rg -n 'ConstructRoute::(Source|may_return_guest_err|actuals_are_proven_safe)' src/javascript
rg -n 'FUNCTION_GLOBAL_CODE|LOAD_CODE|EVAL_CODE' src/javascript
rg -n 'SOURCE_FUNCTION_CODE_LIMIT|FOREIGN_CODE_BASE' src/javascript
rg -n 'not "eval"|== \*"eval"' src/javascript/global_binding.rs
```

### 4.6 Construction semantics table (Function)

All rows are pin-exact for the list in §2.2; the `ToString` column is §3.2's helper.

| Case | Behaviour (PIN-matching) |
|---|---|
| `Function(p1,…,pn, body)` | each actual **ToString'd** left→right (§3.2), params joined with `,` and split on `,` (trimmed); `length` = resulting count |
| `new Function(p1,…,pn, body)` | identical: route `FunctionGlobal` → the same adapter (§4.4); the construction **result is the function**, and since it is an object it is returned instead of an instance |
| no arguments | body = `""`, length 0, valid empty function |
| one argument | that argument is the **body** (`Function(3)` → body `"3"` → the call returns `undefined`, §2.2) |
| body has a syntax error | **catchable** realm `SyntaxError` (PIN: `try/catch` sees it) — kind-9 → SyntaxError mapping (FE `:7098-7110`) |
| invalid formal (`Function(3,"return 7")`, `Function("1","return 1")`) | **catchable** `SyntaxError` from the same mapping (§2.2) |
| append/budget refusal | catchable realm error (never fatal): a *usage* condition, unlike a broken source file |
| body throws at call time | catchable, exact payload identity (completion record passthrough) |
| body reads an enclosing script global | works when the parent published the layout (globals trigger in §4.5) |
| body reads an enclosing **function local** | `undefined` — the fragment lowering refuses unknown names as "`x` is not a global of the enclosing realm" (FE `src/javascript/reference.rs:603-607`) ✓ PIN |
| `this` | the receiver the call arrived with (dispatch passes `receiver`; `.call/.apply` forward) |
| `arguments` | the packed args array handed to the trampoline; existing limited `arguments` reads/writes apply |
| recursion depth | nested fragment re-entries, bounded by `DEFAULT_MAX_FRAGMENT_CALL_DEPTH = 8` (CORE `src/vm/mod.rs:296`, `:4826-4830`) — **see R2** |
| `f.length` / `f.name` / `f.prototype` / identity | §4.2 |
| shadowing / spelling precedence | §4.4: exact `Function` **and** `BuiltinFunction`; `F`/`f`/`g` and a shadowed `Function` stay source constructions |

---

## 5. Minimal first slice, and ordering

**`load` first**, unchanged from revision 1 and now for one more reason: it owns §3.2's managed
ToString helper, which `Function`'s params/body ToString also needs. It adds no guest value kinds,
no code range, no heap rows; it reuses eval's compile, append, run, pinned-globals and completion
machinery verbatim, and its only new decision (fatal vs completion) is the one Core already surfaces.
It is the cheapest way to prove the *fatal* channel, the *BOM* rejection and the widened route scan in
the seam that already runs eval.

- **L1 (ship):** `__compat_es5_managed_to_string` + `compat_eval::load_file` + `os_message`/`fatal_text`
  + `reject_bom` + dispatch branch 380 + `load_api` wrapper + `LoadFatal` rendering in
  `run_es5_source_to_halt` + route scan widening. Witnesses L1, L1b, L3, L4a, L5.
- **L2:** nested-load bound, mid-file BOM, non-UTF-8, the pinned-write witness (L2, L4b, L4c, L5b, L6, L7).

- **F1 (Function, construction + call, no `prototype` row):** foreign table + `function_construct` +
  `function_body_manifest` + `call_foreign` + `ConstructRoute::FunctionGlobal` + `lower_function_construct`
  + dispatch arms 378 + `call/.apply` classification + globals trigger. Witnesses F1, F1b, F2, F4, F5, F7.
- **F2:** own `prototype` row + `constructor` back-link + `name` row + `toString` shape (F3, F6).
- **F3 (only if needed):** recursion depth story (R2) and budget refusal (F8, F9).
- **F4 (deferred, recorded):** a construct arm for foreign callees (widens `append_check` +
  `helper_construct` + `dispatch` together) and object-kind ToString parity (R9, R12).

Rationale for not doing Function first: every F1 step touches the realm's *value representation*
(heap rows, code-cell ranges, dispatch domains) and the frontend's own source-function invariants
(`MAX_SOURCE_FUNCTIONS = 256`, FE `src/javascript/lowerer.rs:88`, `:8461`; code domain FE
`src/javascript/prelude/intrinsics.rs:16-34`), which is exactly the sort of change that must not be
entangled with the still-unproven fatal channel of `load`.

---

## 6. Test witnesses (names and exact assertions)

Frontend tests, mirroring the existing route-test style (real binary,
`Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))`, FE `tests/javascript_es5_eval_file_route_tests.rs:12-38`)
and the in-process eval runtime test style (`javascript_es5_eval_runtime_tests`). Construct-route
classification witnesses belong in `tests/javascript_es5_construct_route_tests.rs` (pure lowering).

**load**

- **L1 `load_file_route_prints_and_returns_undefined`** — fixture `print("loaded-ok"); 1+1;`; script
  `print(load("<abs path>"));`. Assert: exit 0, stdout contains `loaded-ok` and `undefined`, stderr
  empty, stdout keeps `vm halted`.
- **L1b `load_missing_file_is_fatal_with_exit_one`** — script
  `print(load("definitely-missing.js")); print("after");`. Assert: **exit code 1**, stderr **trimmed is
  exactly** `definitely-missing.js: No such file or directory`, and stderr contains **none** of
  `runtime error:`, `host error:`, `at ip`, ` (os error `; stdout contains neither `after` nor
  `vm halted`.
- **L2 `load_throw_is_catchable_with_exact_payload`** — file `throw {code:7};`, script
  `try { load("boom.js"); } catch(e) { print("caught", e.code); }`. Assert exit 0 and stdout `caught 7`.
- **L2b `load_file_observes_the_enclosing_global`** — parent `var x=41;`, file `print("inner", x);` →
  `inner 41`.
- **L3 `load_argument_is_to_stringed`** — five scripts, each asserting exit 1 and the exact stderr:
  `load()` → `undefined: No such file or directory`; `load(3)` → `3: …`; `load({})` →
  `[object Object]: …`; `load(null)` → `null: …`; `load(true)` → `true: …`. (This is the §3.2 witness:
  revision 1's units bridge would have produced a non-String path and a host error instead.)
- **L4a `load_bom_is_a_syntax_error`** — fixture whose first byte is U+FEFF. Assert exit 1,
  stderr trimmed **starts** `<path>: SyntaxError: unexpected character at <path>:1:1`, and no
  `runtime error:`/`host error:`. (Fails today: SWC lexes U+FEFF as whitespace, the file runs, exit 0.)
- **L4b `load_bom_after_code_reports_its_position`** — fixture `print("a");␠U+FEFF␠print("b")` with the
  BOM at line 1 column 12. Assert `… at <path>:1:12`, exit 1, and the file did **not** run (stdout
  lacks `a`).
- **L4c `load_non_utf8_is_fatal`** — a file with an invalid UTF-8 byte → `<path>: stream did not
  contain valid UTF-8`, exit 1.
- **L5 `load_compile_failure_is_fatal_not_a_guest_error`** — file `return 9;`; assert exit 1, stderr
  contains `SyntaxError`, contains no `host error:`, and a surrounding `try/catch` does **not** catch
  it (contrast F2).
- **L5b `load_assignment_writes_the_enclosing_global`** — parent `var x=1; load("assignx.js"); print(x);`,
  file `x = 99;` → stdout `99`. This is the one globals direction that survives (§3.6); it fails fast
  if the pinned-store path regresses.
- **L6 `nested_load_is_bounded`** — a 3-deep chain succeeds; a self-loading file fails closed with a
  *typed* error (fragment-depth or budget), exit 1, no abort.
- **L7 `load_empty_path_message_has_no_prefix`** — `load("")` → stderr trimmed is exactly
  `No such file or directory`.

**Function**

- **F1 `function_constructor_call_returns_the_body_value`** — `print(Function("a","return a")(7));` → `7`.
- **F1b `function_constructor_new_form_constructs`** — `print(new Function("return 2")());` → `2`;
  `var f = new Function("this.k=1;"); print(typeof f);` → `function`; `var o = new f(); print(o.k);`
  → deferred to F4 (R12) — assert the **documented** current `TypeError` here instead, so the
  divergence is witnessed rather than assumed.
- **F2 `function_constructor_syntax_error_is_catchable`** — `try { var f = Function("return )"); }
  catch(e) { print("caught"); }` → exit 0, `caught`; and
  `try { Function(3,"return 7"); } catch(e) { print(e.name); }` → `SyntaxError`. Mirror: `try { load("ret.js"); } catch(e)` stays **fatal** (L5).
- **F3 `function_constructor_identity_and_metadata`** — `var f=Function("a","return a"); var g=f;
  print(f===g, f!==Function("a","return a"), f.length, f.name);` → `true true 1 anonymous`;
  plus `hasOwnProperty('prototype')`, `typeof f.prototype`, `f.prototype.constructor===f` (F2 stage).
- **F4 `function_constructor_this_and_call_apply`** — `var f=Function("return this");
  print(f.call(42));` → `42`; `Function.prototype.call.call(f,null,4)` → `4`; extra args ignored
  (`Function("a","return a")(1,2,3)` → `1`, `Function("a","return a")()` → `undefined`).
- **F5 `function_constructor_sees_globals_not_locals`** — `var g=9; print(Function("return g")());` → `9`;
  `function h(){var loc=5; return Function("return typeof loc");} print(h()());` → `undefined`.
- **F6 `function_constructor_name_and_to_string`** — `print(Function("a","return a").name)` → `anonymous`;
  `toString()` contains `[native code]`. (`Object.keys(f) == []` **cannot** be asserted: R6.)
- **F7 `function_construct_precedence_is_binding_and_spelling`** — the §4.4 precedence witness, one
  script: `var Function=function(){this.x=5;}; print(new Function().x);` → `5`;
  `function F(){this.y=7;} print(new F().y);` → `7`;
  `function f(){this.z=3;} var g=function(){this.w=4;}; print(new f().z, new g().w);` → `3 4`;
  and a pure-lowering assert in `javascript_es5_construct_route_tests.rs` that
  `new Function("")` ∈ `FunctionGlobal` while `new F()`/`new f()` ∈ `Source`.
- **F8 `deep_function_recursion_fails_closed_typed`** — a self-recursive `Function` at depth ≫8 produces
  a typed `CallStackOverflow`, never a panic/abort, and the VM resets (`reset_for_reuse`, CORE
  `src/vm/mod.rs:1570`).
- **F9 `function_constructor_budget_refusal_is_catchable`** — construct in a loop past
  `FragmentBudget { max_entries: 256, … }` (CORE `src/bytecode.rs:676-685`); assert a catchable realm
  error with the same message class as eval's, and that the VM stays usable.
- **F10 (F4 stage) `new_on_a_function_made_function_constructs`** — `var f=Function("this.x=1;");
  var o=new f(); print(o.x);` → `1` (pin §2.2). Until F4 this asserts the recorded `TypeError`.

---

## 7. Core deltas — exact, honestly minimal

| # | Delta | Needed? | Shape | Why / blocker |
|---|---|---|---|---|
| **D10** | Fatal error rendered verbatim | **Not needed** (frontend owns it, §3.4) | if ever adopted: `VmError::Fatal(String)`; `Display` = the message verbatim; `render_vm_error` (CORE `src/vm/diagnostics.rs:3-22`) returns it without the prefix and without `at ip`/caret | re-rendering `VmError::HostError` cannot work: its `Display` is `host error: {message}` (CORE `src/vm/mod.rs:259`) |
| **D11** | Deeper re-entrant call bound | **Optional** | raise `DEFAULT_MAX_FRAGMENT_CALL_DEPTH` (CORE `src/vm/mod.rs:296`) or make the nested driver iterative (`run_fragment_nested` CORE `src/vm/mod.rs:4480-…`) | each JS-level call of a `Function`-made function nests one fragment entry, so JS recursion depth ≤ 8 today (R2) |
| — | entry parameters (doc D1) | **Not required** | CORE `src/bytecode.rs:1288-1301`, `src/vm/mod.rs:4780-4786`, `:2352-2360` | module state carries the same values; D1 is tidier, not enabling (§4.3) |
| — | arbitrary-callable re-entrant invocation | **Not required** | `Vm::invoke_reentrant(callable, args)` with the same admission/baseline/nested-driver as `call_fragment_entry` (CORE `src/vm/mod.rs:4762-4916`), plus a `callable_for_prototype` relaxation (`:4688-4710`) | only needed if a fragment-produced `Value::Callable` must be callable *from Core*; the realm never holds one (§4.1) |
| — | external root callable bindings (doc D2) | **Not required** | CORE `src/bytecode.rs:1380-1396` | fragments re-emit the prelude slice they reach (`private_reachability::prune`) |
| — | `function_index → prototype_id` (doc D3) | **Not required** | — | `FragmentEntry.prototypes` + the trampoline table replace it (§4.3) |
| — | BOM/`ToString` support in Core | **Not required** | — | both are frontend decisions (§3.2, §3.5); Core must keep accepting U+FEFF in its own lexer, that is the *main* route's contract |

So: **zero mandatory Core deltas for `load` and for the recommended `Function` shape; one optional
one (D11 depth).** No new `Value` variant, no bytecode change, no second program, no resumable
continuation, no Core-side JS semantics.

---

## 8. Risk table

| # | Risk | Anchor | Mitigation |
|---|---|---|---|
| R1 | `Function` body must be lowered as a *function body*, and the fragment entry today is lowered as a script statement list with host-import carrier seeding only | FE `src/javascript/lowerer.rs:7803-7818`, `:385-390`; doc §4.5.0 note **[S]** | `lower_fragment_function` reuses `function_this`/`function_args`/`carrier_override`; probe first (F1) |
| R2 | each JS call of a `Function`-made function nests a VM-level fragment entry; default bound is **8** | CORE `src/vm/mod.rs:296`, `:4826-4830`; Rust stack grows per nested `run_fragment_nested` | slice F1 ships with `set_max_fragment_call_depth(N)` called by the eval route (frontend-only, CORE `:4537`), N chosen by measurement **[S]**; if measurement says nested Rust stack is unsafe, D11 |
| R3 | every `Function(…)`/`load` **construction** consumes one of 256 fragment entries and shares the 1 MiB code budget with all other appends | CORE `src/bytecode.rs:676-685`, `:1096-1115` | catchable budget error for `Function` (F9), fatal for `load` (L5); document the ceiling in the route docs |
| R4 | `load`'s top-level `var x` — new **or** already an enclosing global — stays a fragment-local (the fragment declares it, so the pinned-store path is not taken) | FE `src/javascript/global_binding.rs:345-358` (`Scan::access` pins only undeclared names); `src/javascript/reference.rs:4452-4470` (`store_local` writes the pinned entry only on `Missing`) | pinned divergence: only a bare **assignment** to an already-global name writes the realm env (L5b); both `var` directions stay file-local, recorded in the route doc |
| R4b | `load`'s `y = …` for a name that is neither declared nor in the layout is a **lowering refusal** (fatal compile), where the pin raises a catchable `ReferenceError` | FE `src/javascript/reference.rs:603-607`, `:4460`; PIN §2.1 | recorded divergence; the fail-closed answer never writes a wrong entry. Revisit only with a dynamic-global-object feature |
| R5 | foreign code range must survive the code-cell decode and must not collide with any intrinsic code assertion | FE `src/javascript/prelude/intrinsics.rs:16-214`; `src/javascript/prelude/object.rs:210-214` **[S]** | `FOREIGN_CODE_BASE = 1024`, `FOREIGN_CODE_LIMIT = 1024 + 256`, with `const _:` asserts in the existing style; verify decode in the F1 spike |
| R6 | the realm has **no enumerability attribute**, so `Object.keys(Function("…"))` cannot be `[]` | PIN §2.2; FE `src/javascript/lowerer.rs:7607-7640` | divergence recorded, same class as the open `Function.prototype` key-order gap (`evidence/es5-eval-metadata-20261223/SUMMARY.md:61-66`); assert `hasOwnProperty`/`prototype`/`constructor` instead |
| R7 | a fatal handler that returns `Err` mid-host-call must leave the VM resettable, and the fatal record must not be wrapped by the renderer | CORE `src/vm/mod.rs:4836-4916` (baseline restore), `:1570` reset; FE `src/javascript/cli.rs:450-456`; CORE `src/vm/mod.rs:259` | L1b asserts exit 1 + exact stderr (no `runtime error:`/`host error:`); an in-process test asserts `is_reusable` after a fatal |
| R8 | `load` is a filesystem capability | §3.7 | route-opt-in only; naming `load` without the family module fails at lowering, not at run time |
| R9 | ToString of an **Array**/**Function**/**RegExp** object answers `[object Object]` where the pin joins / renders source text | §3.2; PIN §2.1; FE `src/javascript/prelude/string_call.rs:1-16`, `:152-190`; codes FE `intrinsics.rs:360` (325), `:80-81` (353) | recorded divergence; F4 stage. Plain objects and `Date` are pin-exact |
| R10 | U+FEFF rejection is **host-only for `load`**: the main route and `Function` bodies still lex U+FEFF as whitespace | §3.5; SWC `src/lexer/whitespace.rs:10-32`, `:129-145`; FE `src/javascript/parser.rs:28-75` | documented; L4a/L4b witness the load path. If `new Function("␠U+FEFF␠return 2")` must also refuse, the same `reject_bom` runs on the ToString'd body in `function_construct` (one call, no new machinery) |
| R11 | compile-failure stderr wording can never be pin-exact (SWC's diagnostic text vs microjs', and we emit no `at <path>` / `at load (native)` frame pair) | CORE `src/compiler/mod.rs:339-350` (`ParseError` `Display`); PIN §2.1 | witness asserts the *shape* (`<path>: SyntaxError: … at <path>:<l>:<c>`, exit 1, one record); wording recorded |
| R12 | `new f()` where `f` is a `Function`-made function is a guest `TypeError` (fail-closed) while the pin constructs it | §4.4; PIN §2.2; FE `src/javascript/prelude/construct.rs:169-184`, `:263` | F1/F2 keep the `0..=255` gate on purpose (widening alone yields a host abort); F4 lifts it together with a construct arm and the `prototype` row. F10 asserts the current answer so the divergence is witnessed |

---

## 9. Fail-closed rules (both items)

1. **No fragment compile without the pinned parent manifest.** A source (eval string, loaded file, or
   `Function` body) that demands a manifest the parent did not install is refused as a realm error
   (`FragmentError::Compile`), never executed against shifted root indices (doc §3.2/I4).
2. **No un-typed host result.** Every new import (`load_file`, `managed_to_string`,
   `function_construct`, `call_foreign`, `foreign_receiver`, `foreign_args`) gets an explicit
   declaration overwritten on the `FunctionDecl` after `install_host_function` (FE
   `src/javascript/lowerer.rs:8712-8730`, `:8972-8990`) — `Unknown` is not an escape under strict
   typing (doc §1/I7).
3. **No name outside the pinned layout.** Reads of a name not in the published layout stay lowering
   errors (FE `src/javascript/reference.rs:603-607`); for `Function` this is *correct* JS (§4.6).
4. **No fatal collapse into a catchable error, and no catchable failure made fatal.** `load`: open/read,
   **U+FEFF**, compile/append ⇒ fatal; throw ⇒ exception. `Function`: construction syntax (including an
   invalid formal), budget ⇒ exception. Witness pair L5/F2 asserts both directions.
5. **Every size/depth bound fails as a typed error, never as a panic**: fragment budget
   (CORE `src/bytecode.rs:1096-1115`), `max_fragment_call_depth` (`:4826-4830`),
   `max_script_call_depth` (`:4821-4825`), `MAX_FRAME_LOCAL_COUNT` (`:2226-2231`).
6. **No path, encoding, or globals decision taken from the guest** other than the path text produced by
   our own managed ToString (§3.2). In particular the guest may not hand us a BOM (we reject it
   ourselves), a non-String, or an unchecked entry index.
7. **A new `new` route may not reach a code the realm's dispatch switch cannot address.** Any future
   widening of `construct.rs`'s `0..=255` gates must land together with the matching `dispatch` arm,
   or it turns a `TypeError` into a host abort (§4.4).

---

## 10. What is *not* proposed

- No resumable Stage D, no host continuation, no `CallOutcome` "call request" variant, no second `Value`
  variant, no bytecode version bump.
- No second realm, no Core-side global object or `Function.prototype` concept: the node, the rows, the
  foreign table and the code range all stay Compat-side.
- No `eval`/`Function`/`load` inside a timer-route source: the one-demand-catalog-per-route refusal stays
  (FE `src/bin/pd-vm-compat-run.rs:205-211`).
- No BOM tolerance change on the main route, no `libc` dependency, no Core-side error-rendering
  change (§3.4/§7/§8 R10).

---

## 11. Revision log (revision 2) — how each reported blocker is closed

| Blocker | Closed in | Anchors that decide it | Evidence / witness |
|---|---|---|---|
| **1** `new Function` never reaches construction | §0.3, §4.4 (new route), §4.5 (choke table incl. construct sites), §4.6, §6 F1b/F7, §8 R12 | FE `reference.rs:9155-9267` (`Function` → `Source` at `:9266`, resolution `:199-210`), `lowerer.rs:6394`/`:6835`/`:6878-6885`, `construct.rs:225-283` (`int(256)` `:263`), `construct.rs:169-184` (`int(256)` `:171`), `intrinsics.rs:137` (378), `values.rs:688-714` + `:687` (why widening is wrong) | §4.4 step chain; F1b (`new Function("return 2")()` → `2`); F7 precedence (`5`, `7`, `3 4` with the shadow/`F`/`f`/`g` probes in §2.2); route-classification assert in `javascript_es5_construct_route_tests.rs` |
| **2** BOM: SWC 46 skips U+FEFF, the design assumed a rejection | §3.5 (host rejection + message + position), §3.6 row, §6 L4a/L4b, §8 R10 | SWC `src/lexer/whitespace.rs:10-32`, `:129-145`; FE `src/javascript/parser.rs:28-75` (no BOM handling anywhere in the frontend); PIN probes `1:1` and `1:12` | L4a (leading) and L4b (mid-file `1:12`, file must not run); today both exit 0 |
| **3** fatal text uses `io::Error` `Display`; pin wants the bare OS message | §3.4 (three prefixes documented, `os_message`, `fatal_text`, typed `LoadFatal`), §6 L1b/L4c/L5/L7, §7 D10 restated, §8 R7 | CORE `src/vm/mod.rs:259` (`host error: {message}`), `diagnostics.rs:3-22` (`runtime error: ` + `at ip` + caret); FE `cli.rs:450-456`, `bin/pd-vm-compat-run.rs:242-248`; FE `Cargo.toml:20-22` (no `libc`) | L1b asserts the **exact** trimmed line `definitely-missing.js: No such file or directory` and the absence of `runtime error:`/`host error:`/`at ip`/` (os error `; L7 the empty-path case; L4c the non-OS (`InvalidData`) case |
| **4** ToString: the cited adapter returns non-Strings unchanged | §3.1 step (b), §3.2 (new `__compat_es5_managed_to_string`, exact tag domain), §4.4 step (params/body reuse), §4.6, §6 L3/F2, §8 R9 | FE `intrinsics.rs:7182` + `:7074-7077` (pass-through), `:7093` (`CompatUnitsToText`), `lowerer.rs:596-606` (units bridge); `string_call.rs:1-16`, `:68-76`, `:152-190` (String() excludes objects); producers `lowerer.rs:1573-1578`, `:1590-1594`, `:9257-9272`, `fixed_scalar_string.rs:25-60`, `units_to_managed` `:45` | L3 (`load()` → `undefined`, `load(3)` → `3`, `load({})` → `[object Object]`, plus `null`/`true`); F2 (`Function(3,"return 7")` → catchable `SyntaxError`) |
| **residual** §3.4 "`var x` where `x` is already global writes the env" | §3.6 (three globals rows rewritten), §8 R4/R4b, §6 L5b | FE `reference.rs:582-600` (that cite is a **read**), `global_binding.rs:345-358` (`Scan::access`), `reference.rs:4452-4470` (`store_local`, comment `:4459-4464`) | L5b witnesses the surviving direction (bare assignment → `99`); both `var` directions recorded as divergences, with the pin's `99`/`99` probes stated |
| **residual** `new f()` on foreign code unmarked | §4.4 fail-closed table, §5 F4, §8 R12, §6 F10 | FE `construct.rs:169-184`; PIN `new f()` on a Function-made `f` → `1` | F10 asserts the current `TypeError` (documented divergence), flipped by F4 |
