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
  **Candidate (51)** refers to the isolated, rebuilt 51-file combined projection.
  It supersedes the separate 50- and 43-file development snapshots here; their
  results are not added to its totals.
- The 51-file run registered 1,925 tests across six targets: 1,923 passed,
  with no failures or ignored tests. Two existing tests that invoke an external
  digest tool were excluded by name: `frozen_strings_fixture_matches_recorded_origin`
  and `lua_vmbc_boundary::finalizer_bracket_preserves_frozen_strict_vmbc`.
  Separately, 36 positive cases agreed with LuaJIT at default and one-unit Strict
  fuel, 30 full VMBC comparisons were byte-identical, and four expected
  compile-only refusals emitted no artifacts. Formal source replay, integration,
  and screened whole-workspace acceptance have not started for this candidate.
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
| Strings and `rawlen` | Accepted · Runs | Proven string operations such as concatenation and length in admitted positions; string length counts bytes. `rawlen` also reads admitted table lengths without invoking `__len`. No general `string.*`, pattern, or encoding library claim. See [file-entry `rawlen` tests](../tests/compiler/compiler_luajit_gc_tests.rs). |
| `#` on ordinary tables | Accepted · Runs; candidate (51) · Compared for post-collection reads | Accepted forms include terminal, local-init, and assignment reads with a proven sequence border. For the candidate's ordinary post-collection local initializer, the closed, straight-line prefix must attach a fresh metatable without `__len` or a weak mode, then perform exactly one full collection before the read. Both original objects must be rooted at collection, and the sequence border must be unique at the read. An admitted suffix may mutate the table and collect again without changing the saved length. See [the local-length example below](#run-the-file-examples). |
| Table `__len` | Candidate (51) · Compared | The [certified post-collection route](../src/frontends/lua/plan/table_length.rs) uses a two-element receiver and a local two-parameter closure with a restricted numeric body. The terminal `#t` example returns `37`; the paired `rawlen(t)` control returns `2`. This route does not provide general dispatch or permit a custom `__len` in the ordinary local-length initializer above. |
| `table.pack` | Accepted · Runs; candidate (51) · Runs, with a compared weak-table witness | One direct top-level local initializer, unshadowed `table`, and at most 32 finite decimal literals or `nil`. Positional holes are preserved and `n` records arity. Accepted number items are unsigned; in the candidate each numeric item may have one unary `-`, including negative zero. The example compares the weak-table result. See the [pack proof](../src/frontends/lua/plan/pack.rs) and [regressions](../tests/lua_plan_ir_spike/tests.rs). |
| `table.unpack` | Accepted · Runs for 1–3 locals; candidate (51) · Runs for four | Direct top-level local initializer with distinct destinations and unshadowed `table`. The receiver must be a proven same-block table local from an admitted constructor or `table.pack`, with no metatable attachment on any admitted path to the read. The four-local route also refuses a visible lexical `_ENV`. Bounds are omitted, `nil`, or nonnegative decimal `i32` literals. The default end requires a unique sequence border; the range is limited to 32, with selected positions proven numeric or absent. Results are adjusted to declaration width, including `nil` padding; `n` does not set the end. No general tail expansion or alias/global call route. See the [operand proof](../src/frontends/lua/plan/unpack.rs) and [range proof](../src/frontends/lua/plan/number_read.rs). |
| Ordinary `pairs(t)` | Candidate (51) · Compared for the numeric sum | Direct two-variable generic `for` over a fresh private local table with no metatable. Keys are integers in `0..=32`, with at most 32 entries. The only body operation is `acc = acc + value`, with an exact integer initial accumulator and exact integer increments from the live values. The initial accumulator magnitude plus the sum of those increments' magnitudes must be at most `2^53` so any traversal order gives an exact sum. The seal can read proved live slots across holes. |
| Ordinary `ipairs(t)` | Candidate (51) · Compared for traversal to the first hole | Direct two-variable generic `for` over a directly bound local table with no metatable. The proof reconstructs the numeric prefix from the constructor and allowed writes over keys `1..=33`; iteration stops at the first hole and has at most 32 trips. The body cannot reference the receiver binding. |
| Iterator boundaries | Unsupported beyond the sealed routes | Both routes require unshadowed builtin names with no lexical `_ENV` visible at the call. They do not dispatch `__pairs`/`__ipairs` or expose arbitrary generic iterators, first-class iterator triples, or general `pairs` iteration order. See the [iteration cases and controls](../tests/lua_plan_ir_spike/production.rs). |
| `math.*` | Unsupported | Selected arithmetic operators and bounded numeric loops are language features; they do not expose a math library or imply full Lua numeric/coercion parity. |

## Modules and host facilities

| Capability | Status | Admitted behavior and limit |
| --- | --- | --- |
| Fixed two-file `require` | Accepted · Runs; candidate (51) · Compared for the signed write example | `--strict-module NAME MODULE.lua MAIN.lua` supplies one module and one caller. Sealed requests for the supplied literal name return the same cached numeric table in one VM, including across collection. In this route the candidate admits writes of finite decimal values with a single unary minus, including negative zero, at integer keys `1..=16`. See the [fixed runner](../src/frontends/lua/fixed_module.rs), [bundle proof](../src/frontends/lua/plan/fixed_module.rs), and [file-boundary tests](../tests/frozen_core_consumer.rs). |
| Ordinary `require`, runtime loaders, and environment | Unsupported as a general module system | The ordinary Strict `.lua` path publishes no source-module edges and refuses the fixed module's `require`; it does not search the filesystem or `package.path`. The two-file route does not expose dynamic module names, arbitrary module results, `package.*`, or a general lexical `_ENV` environment. See the [ordinary-path controls](../tests/compiler/compiler_lua_fixed_module_tests.rs). |
| Dynamic compilation and host libraries | Unsupported as general Lua facilities | No `load`/`loadfile`/`loadstring`/`dofile` execution API, `debug` library, general Lua `io`/`os`, LuaJIT `ffi`/cdata, or Lua C ABI. Typed Compat host operations do not expose a Lua host library. |
| Artifacts and native execution | Accepted · Runs for source; limited VMBC tooling | `--emit-vmbc` emits supported ordinary source as v13; `--disasm-vmbc` decodes the artifact. The file runner does not replay `.vmbc` as guest source. These options do not expose LuaJIT bytecode or JIT controls or qualify JIT/AOT semantics or performance in general. |

## Lua 5.2-style GC operations and extensions

| Capability | Status | Admitted behavior and limit |
| --- | --- | --- |
| Full collection and weak tables | Accepted · Compared for the weak-cycle witness; candidate (51) · Compared for the saved weak-empty test | The [weak-cycle fixture](../tests/fixtures/luajit/file-entry-weak-self-cycle.lua) retains a rooted self-cycle and drops an unrooted one. Selected `v`, `k`, and `kv` shapes have narrower regression coverage; a non-string `__mode` is inert. The candidate also admits a bounded local `next(t) == nil` observation. These cases do not establish general weak-table or finalization parity. |
| GC scheduling | Accepted · Runs; candidate (51) · Compared for named source outcomes | Selected `collectgarbage` modes and argument/position shapes operate on the VM-local heap. `count` reports logical heap usage; `stop` leaves the host quota in force. The candidate compares a terminal large `step` completing and a signed `restart` followed by a table observation. A separate same-VM observation at 400 B of logical usage and `pause = 300` measured thresholds of 1,200 B for `restart` with `-1` or `'-1'`, and 400 B with the second argument omitted. None advanced collection at the call itself. This does not establish common step budgets, cycle timing, or allocator size. |
| Allocation safepoints | Accepted · Runs for sealed allocation; candidate (51) · Compared for the source result | An eligible allocation publishes a bounded, proven root packet and can service a due GC pulse. The [safepoint tests](../tests/lua_plan_ir_spike/production.rs) check the pulse and roots separately from the scalar result. No implicit collection guarantee for arbitrary allocations. |
| Ordinary `newproxy(false)` | Accepted · Runs | A Lua 5.1/LuaJIT extension admitted as a literal `false` local initializer. Selected collection and typed identity cases run through the [file entry](../tests/frozen_core_consumer.rs); there is no general `newproxy` or arbitrary userdata API. |
| Sealed file finalizer stages | Accepted · Runs for exact source shapes | Separate lifecycle seals admit specific `newproxy(true)` fixtures, including [sealed completion through the real CLI](../tests/luajit_heap_runtime/userdata_finalizer_complete.rs). This does not expose general `newproxy(true)` or `__gc` dispatch, including general finalization on VM close. |
| Private finalizer and close probes | Test harness only | The [close-permit transaction](../src/frontends/lua/close_permit.rs) and the [typed active-parent probe](../tests/compiler/compiler_lua_completion_tests/active_finalizer.rs) use private test entry points. They do not add a public file, library, or close API. |

In a separate combination control, inserting `collectgarbage('restart', -1)`
after saving `#t` and writing the new entry, but before the second full
collection, still returned `42` on both engines. Moving `restart` before the
first collection caused Strict to refuse the local `#t` at compile time;
LuaJIT still returned `42`. The supported suffix does not relax the prefix.

## Run the file examples

From the repository root, use `pd-vm-compat-run` built from the 51-file
candidate. The first fixture also exists on the accepted baseline. Run
`pd-vm-compat-run <fixture>` or `pd-vm-compat-run --fuel 1 <fixture>` for the
single-file rows. All ten single-file cases and the fixed pair below were
checked at both fuel settings (22 Strict executions) and against the pinned
LuaJIT (11 executions). Strict exited 0 with empty stderr and printed
`vm halted` followed by the listed `stack:` line; low-fuel runs may print
resume notices first.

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
