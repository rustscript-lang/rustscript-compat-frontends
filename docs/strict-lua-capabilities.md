# Strict Lua capabilities

[Back to the README](../README.md)

Strict Lua is a sealed subset: accepting the syntax does not imply that the
planner accepts the chunk, and accepting one call shape does not expose the
whole Lua library. These rows describe the `.lua` file entry of
`pd-vm-compat-run` and the `strict_lua_compile_options()` library entry unless
another route is named. `compile_options()` selects JavaScript only.

## Status and revisions

- **Parse only**: syntax coverage without a general lowering or execution
  claim. **Runs**: the named shape executes on the stated revision.
  **Compared**: the same source also ran on pinned LuaJIT; agreement is limited
  to the stated observation. **Unsupported**: no supported route for the named
  behavior.
- **Accepted** refers to the PR baseline `7525d180345c4cfbb97407af73fc05c05e651a87`.
  **Development** refers to the locally verified commit
  `3443c7bbc7d70049b232893a9a6d9eed3f1f9c35`. Its six local test targets had
  1,926 passes, zero failures, and zero ignored tests, with two existing tests
  excluded by name: `frozen_strings_fixture_matches_recorded_origin` and
  `lua_vmbc_boundary::finalizer_bracket_preserves_frozen_strict_vmbc`.
  Formal source replay, formal integration, and screened whole-workspace
  acceptance have not started for this commit. The PR baseline is unchanged.
- **Combined candidate** refers to the local changes layered on `3443c7b`:
  terminal `rawlen` on string literals, direct default iteration under an
  empty strong metatable, and Compat file-runner refusal of AOT reload.
  The counts above describe the `3443c7b` baseline, not this candidate.
- The earlier 51-file snapshot recorded 36 positive LuaJIT comparisons at
  default and one-unit Strict fuel, 30 byte-identical full VMBC comparisons,
  and four compile-only refusals with no artifacts. Those are historical
  counts, not new results for `3443c7b`. Comparison notes outside the
  matching-hook rows are retained from earlier verification; the four
  matching-hook examples below were replayed on `3443c7b`.
- The comparison oracle is LuaJIT `96f7b297326e9fd454b7186c6858b2773f94a0dc`
  with `LUAJIT_ENABLE_LUA52COMPAT`, run with `-E -joff`.
  The [syntax differential](../tests/compiler/compiler_luajit_oracle_tests.rs)
  compares text-mode `load` acceptance, separate from execution. The oracle
  does not implement lexical `_ENV` as PUC Lua 5.2 does.

## Base language and library

| Capability | Status | Admitted behavior and limit |
| --- | --- | --- |
| Source syntax beyond the executable subset | Parse only | The syntax differential includes examples such as labels and `goto`, varargs, and LuaJIT-specific literals and operators. General lowering of those constructs, cdata execution, and non-UTF-8 file ingress are not established by the parser tests. |
| Local scalar and table operations | Accepted · Runs | Selected scalar returns, arithmetic operators and branches, bounded loops, numeric-list table initializers, and proven field/index reads and writes. `rawget`, `rawequal`, `next(t) == nil`, and metatable attachment admit specific operand, type, and position shapes. See the [planner and VM cases](../tests/lua_plan_ir_spike/tests.rs). |
| Calls, errors, and protected calls | Accepted · Runs | Selected local calls, closures, and completion shapes, including narrowly sealed protected results. These do not expose arbitrary `pcall`/`xpcall`, general Lua error unwinding, or a complete base library. See the [completion tests](../tests/compiler/compiler_lua_completion_tests.rs). |
| `coroutine.*` | Unsupported | No suspension, `yield`/`resume`, or coroutine-frame GC roots. Calls and member access have ordinary syntax. |

## Strings, tables, and math

| Capability | Status | Admitted behavior and limit |
| --- | --- | --- |
| Strings and `rawlen` | Accepted · Runs; Combined candidate · Compared for terminal string literals | Proven string operations such as concatenation and length in admitted positions; string length counts bytes. The candidate admits a top-level terminal `return rawlen(<string literal>)` with unshadowed `rawlen` and no visible lexical `_ENV`. It counts the bytes of the decoded, valid UTF-8 string. `rawlen` also reads admitted table lengths without invoking `__len`. No general `string.*`, pattern, or encoding library claim. See the [file-entry regressions](../tests/frozen_core_consumer.rs). |
| `#` on ordinary tables | Accepted · Runs; Development · Compared for post-collection reads | Accepted forms include terminal, local-init, and assignment reads with a proven sequence border. For the candidate's ordinary post-collection local initializer, the closed, straight-line prefix must attach a fresh metatable without `__len` or a weak mode, then perform exactly one full collection before the read. Both original objects must be rooted at collection, and the sequence border must be unique at the read. An admitted suffix may mutate the table and collect again without changing the saved length. See [the local-length example below](#run-the-file-examples). |
| Table `__len` | Development · Compared | The [certified post-collection route](../src/frontends/lua/plan/table_length.rs) uses a two-element receiver and a local two-parameter closure with a restricted numeric body. The terminal `#t` example returns `37`; the paired `rawlen(t)` control returns `2`. This route does not provide general dispatch or permit a custom `__len` in the ordinary local-length initializer above. |
| `table.pack` | Accepted · Runs; Development · Runs, with a compared weak-table witness | One direct top-level local initializer, unshadowed `table`, and at most 32 finite decimal literals or `nil`. Positional holes are preserved and `n` records arity. Accepted number items are unsigned; in the candidate each numeric item may have one unary `-`, including negative zero. The example compares the weak-table result. See the [pack proof](../src/frontends/lua/plan/pack.rs) and [regressions](../tests/lua_plan_ir_spike/tests.rs). |
| `table.unpack` | Accepted · Runs for 1–3 locals; Development · Runs for four | Direct top-level local initializer with distinct destinations and unshadowed `table`. The receiver must be a proven same-block table local from an admitted constructor or `table.pack`, with no metatable attachment on any admitted path to the read. The four-local route also refuses a visible lexical `_ENV`. Bounds are omitted, `nil`, or nonnegative decimal `i32` literals. The default end requires a unique sequence border; the range is limited to 32, with selected positions proven numeric or absent. Results are adjusted to declaration width, including `nil` padding; `n` does not set the end. No general tail expansion or alias/global call route. See the [operand proof](../src/frontends/lua/plan/unpack.rs) and [range proof](../src/frontends/lua/plan/number_read.rs). |
| Ordinary `pairs(t)` | Development · Compared for the numeric sum; Combined candidate · Compared under the empty metatable below | Direct two-variable generic `for` over a fresh private local table. Keys are integers in `0..=32`, with at most 32 entries. The only body operation is `acc = acc + value`, with an exact integer initial accumulator and exact integer increments from the live values. The initial accumulator magnitude plus the sum of those increments' magnitudes must be at most `2^53` so any traversal order gives an exact sum. The seal can read proved live slots across holes. |
| Ordinary `ipairs(t)` | Development · Compared for traversal to the first hole; Combined candidate · Compared under the empty metatable below | Direct two-variable generic `for` over a directly bound local table. The proof reconstructs the numeric prefix from the constructor and allowed writes over keys `1..=33`; iteration stops at the first hole and has at most 32 trips. The body cannot reference the receiver binding. |
| Matching `__pairs` via `pairs(t)` | Development · Compared | The [sealed route](../src/frontends/lua/plan/table_iteration.rs) invokes the matching hook once for a direct two-variable loop over a fresh strong local table with a fresh metatable. It admits the same restricted iterator protocol described below, with or without one full collection after attachment and before the loop. |
| Matching `__ipairs` via `ipairs(t)` | Development · Compared | The same sealed protocol applies when `ipairs(t)` matches `__ipairs`. The iterator can yield a proven slot beyond a hole; termination depends on the iterator's first result, not the receiver's numeric prefix. |
| Iterator boundaries | Unsupported beyond the sealed routes | Calls use unshadowed builtin names with no visible lexical `_ENV`. The ordinary routes require no metatable, or, in the combined candidate, one direct `setmetatable(t, mt)` with a distinct fresh empty strong table local `mt` that has no other use through the loop. Weak or nonempty metatables are outside this fallback. Opposite-hook fallbacks, factory-produced receivers, and independent iterator states remain outside the sealed routes. There is no general `pairs` iteration order, arbitrary generic iterator, or first-class iterator triple. See the [ordinary iteration cases and controls](../tests/lua_plan_ir_spike/production.rs). |
| `math.*` | Unsupported | Selected arithmetic operators and bounded numeric loops are language features; they do not expose a math library or imply full Lua numeric/coercion parity. |

The matching-hook routes allow at most eight constructor items and explicit
writes combined. Constructor items are finite decimal numerals; explicit
writes use integer keys `1..=32` and finite decimal numerals or `nil`. The
local hook captures only the original local iterator and returns it, the
original receiver as state, and a finite decimal initial control value. The
iterator has no captures and at most four numeric control cases whose
transitions must be acyclic. Each successful step returns a numeric next
control and a numeric value (a literal or a proven slot of the original table);
the sole loop-body statement adds the returned key or value to a local
accumulator.
Strict reads the hook from the current metatable, calls it once, and calls the
returned iterator with its returned state and successive control values.
A `nil` first result exits before the body; the terminal numeric second
result is ignored.
The [file-entry tests](../tests/frozen_core_consumer.rs) check the sums; the
[same-VM test](../tests/luajit_heap_runtime/production_host_owner.rs) separately
checks that a full collection occurred and preserved the original table, hook,
iterator, and captured cell through the subsequent calls.

## Modules and host facilities

| Capability | Status | Admitted behavior and limit |
| --- | --- | --- |
| Fixed two-file `require` | Accepted · Runs; Development · Compared for the signed write example | `--strict-module NAME MODULE.lua MAIN.lua` supplies one module and one caller. Sealed requests for the supplied literal name return the same cached numeric table in one VM, including across collection. In this route the candidate admits writes of finite decimal values with a single unary minus, including negative zero, at integer keys `1..=16`. See the [fixed runner](../src/frontends/lua/fixed_module.rs), [bundle proof](../src/frontends/lua/plan/fixed_module.rs), and [file-boundary tests](../tests/frozen_core_consumer.rs). |
| Ordinary `require`, runtime loaders, and environment | Unsupported as a general module system | The ordinary Strict `.lua` path publishes no source-module edges and refuses the fixed module's `require`; it does not search the filesystem or `package.path`. The two-file route does not expose dynamic module names, arbitrary module results, `package.*`, or a general lexical `_ENV` environment. See the [ordinary-path controls](../tests/compiler/compiler_lua_fixed_module_tests.rs). |
| Dynamic compilation and host libraries | Unsupported as general Lua facilities | No `load`/`loadfile`/`loadstring`/`dofile` execution API, `debug` library, general Lua `io`/`os`, LuaJIT `ffi`/cdata, or Lua C ABI. Typed Compat host operations do not expose a Lua host library. |
| Artifacts and native execution | Accepted · Runs for source; limited VMBC tooling | `--emit-vmbc` emits supported ordinary source as v13; `--disasm-vmbc` decodes the artifact. The file runner does not replay `.vmbc` as guest source. In the combined candidate the Compat file runner rejects `--aot-load` for standalone and source invocations; running directly from source with `--aot` remains available, as does `--aot-save`. These options do not expose LuaJIT bytecode or JIT controls or qualify JIT/AOT semantics or performance in general. |

## Lua 5.2-style GC operations and extensions

| Capability | Status | Admitted behavior and limit |
| --- | --- | --- |
| Full collection and weak tables | Accepted · Compared for the weak-cycle witness; Development · Compared for the saved weak-empty test | The [weak-cycle fixture](../tests/fixtures/luajit/file-entry-weak-self-cycle.lua) retains a rooted self-cycle and drops an unrooted one. Selected `v`, `k`, and `kv` shapes have narrower regression coverage; a non-string `__mode` is inert. The candidate also admits a bounded local `next(t) == nil` observation. These cases do not establish general weak-table or finalization parity. |
| GC scheduling | Accepted · Runs; Development · Compared for named source outcomes | Selected `collectgarbage` modes and argument/position shapes operate on the VM-local heap. `count` reports logical heap usage; `stop` leaves the host quota in force. The candidate compares a terminal large `step` completing and a signed `restart` followed by a table observation. A separate same-VM observation at 400 B of logical usage and `pause = 300` measured thresholds of 1,200 B for `restart` with `-1` or `'-1'`, and 400 B with the second argument omitted. None advanced collection at the call itself. This does not establish common step budgets, cycle timing, or allocator size. |
| Allocation safepoints | Accepted · Runs for sealed allocation; Development · Compared for the source result | An eligible allocation publishes a bounded, proven root packet and can service a due GC pulse. The [safepoint tests](../tests/lua_plan_ir_spike/production.rs) check the pulse and roots separately from the scalar result. No implicit collection guarantee for arbitrary allocations. |
| Ordinary `newproxy(false)` | Accepted · Runs | A Lua 5.1/LuaJIT extension admitted as a literal `false` local initializer. Selected collection and typed identity cases run through the [file entry](../tests/frozen_core_consumer.rs); there is no general `newproxy` or arbitrary userdata API. |
| Sealed file finalizer stages | Accepted · Runs for exact source shapes | Separate lifecycle seals admit specific `newproxy(true)` fixtures, including [sealed completion through the real CLI](../tests/luajit_heap_runtime/userdata_finalizer_complete.rs). This does not expose general `newproxy(true)` or `__gc` dispatch, including general finalization on VM close. |
| Private finalizer and close probes | Test harness only | The [close-permit transaction](../src/frontends/lua/close_permit.rs) and the [typed active-parent probe](../tests/compiler/compiler_lua_completion_tests/active_finalizer.rs) use private test entry points. They do not add a public file, library, or close API. |

In a separate combination control, inserting `collectgarbage('restart', -1)`
after saving `#t` and writing the new entry, but before the second full
collection, still returned `42` on both engines. Moving `restart` before the
first collection caused Strict to refuse the local `#t` at compile time;
LuaJIT still returned `42`. The supported suffix does not relax the prefix.

## Run the file examples

From the repository root, use `pd-vm-compat-run` built from `3443c7b`. Run
`pd-vm-compat-run <fixture>` or `pd-vm-compat-run --fuel 1 <fixture>` for the
single-file rows. The ten examples in the first table and the fixed pair
below retain their results from the 51-file snapshot (22 Strict executions at
both fuel settings combined, and 11 LuaJIT executions). The first fixture
also exists on the accepted baseline. Strict exits 0 with empty stderr and
prints `vm halted` followed by the listed `stack:` line; low-fuel runs may
print resume notices first.

| Fixture (relative to the repository root) | Strict stack | LuaJIT result |
| --- | --- | --- |
| [tests/fixtures/luajit/file-entry-weak-self-cycle.lua](../tests/fixtures/luajit/file-entry-weak-self-cycle.lua) | `[Float(1.0)]` | `1` |
| [tests/fixtures/luajit/strict-weak-next-local/local-after-collect.lua](../tests/fixtures/luajit/strict-weak-next-local/local-after-collect.lua) | `[Bool(true)]` | `true` |
| [tests/fixtures/luajit/strict-pairs-hole-sum.lua](../tests/fixtures/luajit/strict-pairs-hole-sum.lua) | `[Float(32.0)]` | `32` |
| [tests/fixtures/luajit/table-length-after-collect.lua](../tests/fixtures/luajit/table-length-after-collect.lua) | `[Float(2.0)]` | `2` |
| [tests/fixtures/luajit/local-length-later-collect.lua](../tests/fixtures/luajit/local-length-later-collect.lua) | `[Float(42.0)]` | `42` |
| [tests/fixtures/luajit/strict-table-length/after-collect.lua](../tests/fixtures/luajit/strict-table-length/after-collect.lua) | `[Float(37.0)]` | `37` |
| [tests/fixtures/luajit/strict-weak-value-entry/signed-pack.lua](../tests/fixtures/luajit/strict-weak-value-entry/signed-pack.lua) | `[Float(0.0)]` | `0` |
| [tests/fixtures/luajit/strict-terminal-large-step.lua](../tests/fixtures/luajit/strict-terminal-large-step.lua) | `[Bool(true)]` | `true` |
| [tests/fixtures/luajit/strict-restart-minus-one.lua](../tests/fixtures/luajit/strict-restart-minus-one.lua) | `[Float(1.0)]` | `1` |
| [tests/fixtures/luajit/allocation-safepoint-source-roots.lua](../tests/fixtures/luajit/allocation-safepoint-source-roots.lua) | `[Float(9.0)]` | `9` |

For the four matching-hook fixtures, fresh `3443c7b` replays used the existing
CLI build at default fuel and `--fuel 1` (eight Strict executions) and pinned
LuaJIT on the same file paths (four executions). All exited 0 with empty
stderr. The post-collection versions run one full collection after attachment.

| Fixture (relative to the repository root) | Strict stack | LuaJIT result |
| --- | --- | --- |
| [tests/fixtures/luajit/pairs-custom.lua](../tests/fixtures/luajit/pairs-custom.lua) | `[Float(13.0)]` | `13` |
| [tests/fixtures/luajit/pairs-custom-post-collect.lua](../tests/fixtures/luajit/pairs-custom-post-collect.lua) | `[Float(13.0)]` | `13` |
| [tests/fixtures/luajit/ipairs-custom.lua](../tests/fixtures/luajit/ipairs-custom.lua) | `[Float(13.0)]` | `13` |
| [tests/fixtures/luajit/ipairs-custom-post-collect.lua](../tests/fixtures/luajit/ipairs-custom-post-collect.lua) | `[Float(13.0)]` | `13` |

`local-length-later-collect.lua` saves the length `2`, writes `t[3]`, performs
another full collection, and returns the saved length plus `40`.

For the fixed two-file example, pass both the
[module](../tests/fixtures/luajit/strict-fixed-module/module.lua) and the
[caller](../tests/fixtures/luajit/strict-fixed-module/after-negative-write-and-collect.lua):

```bash
pd-vm-compat-run --strict-module pd_fixed_bundle_fixture \
  tests/fixtures/luajit/strict-fixed-module/module.lua \
  tests/fixtures/luajit/strict-fixed-module/after-negative-write-and-collect.lua
```

The exact stack is `[Float(-73.5)]`, also with `--fuel 1` appended. The
LuaJIT comparison explicitly registered the supplied module under that
literal name and observed `-73.5`, two requests, one load, and the same table
returned on both requests. The ordinary Strict entry does not expose this
registration or general `require`.
