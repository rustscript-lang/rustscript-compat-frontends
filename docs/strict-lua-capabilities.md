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
  **Development** refers to the local lineage documented through
  `7e08cbddda1cc16da449dc4450bd9f9fe3b9d283`; the terminal string-step
  row alone adds coverage for `35b8ba7`. See each row for scope.
  `3443c7bbc7d70049b232893a9a6d9eed3f1f9c35` is the historical development
  checkpoint with 1,926 passes across six local targets. Empty strong
  metatable fallback without collection was added in `bcb2385`.
- `12ccd54dea6e3868e243d6e6a4dc1de717f215e6` fixed terminal string-literal
  `rawlen` ingress and made the Compat file runner refuse AOT reload.
  `b1b04f4` adds default iteration after one explicit full collection under
  the empty strong metatable proof. The archived local verification of the
  projection committed as `b1b04f4` recorded 1,937 passes across seven scoped
  test targets, with zero failures and zero ignored tests. It excluded
  `frozen_strings_fixture_matches_recorded_origin` and
  `lua_vmbc_boundary::finalizer_bracket_preserves_frozen_strict_vmbc` by name.
- `ba3914e` adds default full collection for ordinary source. Its archived
  local verification recorded 1,939 passes across seven scoped test targets,
  with zero failures and zero ignored tests and the same two named exclusions.
  The `b1b04f4` and `ba3914e` results are local; neither is a formal source
  replay, formal integration, or screened whole-workspace acceptance result.
  The accepted PR baseline is unchanged.
- `c0870f8` adds string-literal `rawlen` in a single local initializer. Its
  archived local verification recorded 1,941 passes out of 1,943 registered
  tests across seven scoped targets, with zero failures and zero ignored
  tests. The two existing exclusions were
  `frozen_strings_fixture_matches_recorded_origin` and
  `lua_vmbc_boundary::finalizer_bracket_preserves_frozen_strict_vmbc`.
  No formal source replay, formal integration, or screened whole-workspace
  acceptance was run for this revision.
- The [two default-collection extensions](#default-collection-in-two-specialized-routes)
  were added in `de9e51a` (empty strong metatable iteration) and `7e08cbd`
  (saved weak-table emptiness). The six examples below were replayed with one
  Strict build bound to `7e08cbddda1cc16da449dc4450bd9f9fe3b9d283`. The archived combined
  local verification bound to that commit registered 1,944 tests across seven
  scoped targets: 1,942 passed, none failed, and the same two named tests were
  excluded. It also recorded 14 byte-identical full VMBC pairs. These are local
  results; they do not constitute formal source replay, formal integration, or
  screened whole-workspace acceptance. The accepted PR baseline is unchanged.
- The earlier 51-file snapshot recorded 36 positive LuaJIT comparisons at
  default and one-unit Strict fuel, 30 byte-identical full VMBC comparisons,
  and four compile-only refusals with no artifacts. Those are historical
  counts. The examples below distinguish retained comparisons from the
  focused `b1b04f4`, `c0870f8`, `ba3914e`, and `7e08cbd` documentation replays.
- The comparison oracle is LuaJIT `96f7b297326e9fd454b7186c6858b2773f94a0dc`
  with `LUAJIT_ENABLE_LUA52COMPAT`, run with `-E -joff`.
  The [syntax differential](../tests/compiler/compiler_luajit_oracle_tests.rs)
  compares text-mode `load` acceptance, separate from execution. The oracle
  does not implement lexical `_ENV` as PUC Lua 5.2 does.

## Base language and library

| Capability | Status | Admitted behavior and limit |
| --- | --- | --- |
| Source syntax beyond the executable subset | Parse only | The syntax differential includes examples such as labels and `goto`, varargs, and LuaJIT-specific literals and operators. General lowering of those constructs, cdata execution, and non-UTF-8 file ingress are not established by the parser tests. |
| Local scalar and table operations | Accepted · Runs | Selected scalar returns, arithmetic operators and branches, bounded loops, numeric-list table initializers, and proven field/index reads and writes. `rawget`, `rawequal`, `next(t) == nil`, and metatable attachment admit specific operand, type, and position shapes. The admitted string-valued `rawget` read additionally requires the implicit root environment, with no visible lexical `_ENV`. See the [planner and VM cases](../tests/lua_plan_ir_spike/tests.rs). |
| Scalar control flow in numeric for | Development · Runs on `8fc61d1`; Compared for two files | An already admitted bounded numeric `for` loop, still limited to one loop per chunk and to the existing header and `if` quotas, now admits this scalar body subset whether or not the body contains `break`: number-local assignments from numeric literals, numeric locals, `+` and `-`; one `if` with a numeric `<` condition and an optional `else`; `do`; `break`; and empty statements. A `break`, where present, still exits the loop early and skips the `For` post increment. The body has no object or index reads or writes, declarations, allocation, calls, closures or captures, and this route does not extend to nested `if` statements, nested numeric loops, `while`, generic `for`, `return`, `continue` or other conditions. An ordinary bounded numeric `for` whose body is an unbroken table-assignment sequence keeps its existing scope rather than this route. The [break fixture](../tests/fixtures/luajit/numeric-for-break.lua) returns `16` at default fuel, at `--fuel 1` and under the locked LuaJIT; the separate [scalar-control fixture](../tests/fixtures/luajit/numeric-for-scalar-control.lua) returns `43` in those same three modes. The change was locally committed and independently reviewed, and nineteen distinct exact `compiler_tests` selectors cover both fixtures and the surrounding loop regressions, including two LuaJIT comparisons. It is not on the Accepted baseline and is not a formal source replay, a whole-workspace run or PR integration; see the [planner and VM cases](../tests/lua_plan_ir_spike/tests.rs) and the [oracle tests](../tests/compiler/compiler_luajit_oracle_tests.rs). |
| Numeric for step beyond one | Development · Runs on `e19de2b` | A bounded numeric `for` whose step is any canonical decimal integer spelling of a non-zero step with magnitude at most 32, instead of only the spellings `1` and `-1`. Bounds remain finite literals in `-32..=32`, the trip count remains capped at 32, and the exact-length path is unchanged. A negative step selects the downward comparison, so the `1` and `-1` emission keeps its operands. `for i = 1, 5, 2` sums to `9`, `for i = 5, 1, -2` sums to `9`, and `for i = 1, 32, 32` is one trip summing to `1`. Step `0`, a float spelling, a hexadecimal spelling, a step variable, a step expression and a magnitude above 32 are refused at plan phase on the step span. The refusal text still quotes the original two spellings because the frozen spike tests pin that string. |
| Terminal scalar branch | Development · Runs on `f36ecc5` | A two-statement chunk declares one non-const numeric local from a canonical decimal integer literal and then branches on that local being at most zero, returning the literal `0` from the then arm and the local from the else arm, with no statement after the if. The emitter uses one comparison, one branch and two scalar returns, and the local slot is dropped before the return. The chunk halts at `3`. A one-statement chunk, a const local, a float initialiser, a non-zero then value, an else value that is neither the local nor a canonical integer, a then body with two statements, an `elseif`, a statement after the if and a following return outside the if all stay refused by the ordinary planner, so the general refusal of a return inside an if arm is unchanged; a less-than condition whose arms fit the mixed-arm seal below, and a canonical-integer else arm that fits the less-or-equal literal seal, belong to those seals instead. |
| Numeric for bound from a chunk local | Development · Runs on `92708f2` | A start or limit bound may be a chunk-level non-const numeric local whose single initialiser is a canonical decimal integer spelling in `0..=32` and whose every use in the chunk is a numeric for bound. The negative half of the header range stays unreachable from a local bound while the bound proof admits only zero to thirty-two. `local n = 5` with `for i = 1, n` sums to `15`, `local first = 1` with `for i = first, 5` sums to `15`, and both as bounds with step `2` sums to `9`. A reassigned local, a shadowed name, another read of the same binding, a float or hexadecimal initialiser, a value of `40` and an expression `n + 1` keep the ordinary bound refusal on the bound span, and the literal and step paths are unchanged. |
| Two-name numeric local | Development · Runs on `777f410` | A three-statement chunk declares two non-const numeric locals from two canonical decimal integer literals, sums them into a third local and returns that local; the halted value is `3`. The emitter uses two literal lets, one add, one sum let and one scalar return, with three locals. A three-name declaration, a float or hexadecimal initialiser, a non-literal initialiser, a sum in the other order, a terminal return of one of the declared names, a reassignment, a const declaration and an extra statement keep the ordinary width refusal, while a one-name declaration reaches the ordinary planner's global-name refusal on the second operand. |
| Two-target local swap | Development · Runs on `e3c0085` | A four-statement chunk declares two numeric locals from canonical decimal integer literals, assigns them to each other in swapped order, then returns the first declared name; the halted value is `2`, and the other declaration and target order halts at `1`. Both values are copied into two held local slots before either write-back, so the stores cannot read a value already overwritten; the write-backs read those held slots, and the held slots are ordinary locals rather than an extra runtime temporary. A one-target or three-target assignment, targets that are not the two declared locals, values in the unswapped order, a literal value, a third name, a const declaration, a reassignment elsewhere, an extra statement and a terminal return of the other name stay refused. |
| Negated decimal initialiser | Development · Runs on `3c9538a` | A local initialiser that is a single unary minus over a canonical decimal integer with magnitude in `1..=2^53` plans as the negative number, so `local n = -5` with `return n` halts at `-5` and the constant pool differs from the positive form only by sign. The existing bound and step proofs read the planned negative value without being widened: a negative start with a negative step descends (`-3`, `-4`, `-5` summing to `-12`) and a negative start with a positive step ascends (`-5`, `-3`, `-1` summing to `-9`). A double negation, a negated float, a negated hexadecimal literal, a negated variable, a negated parenthesised expression and a negated arithmetic expression stay refused on the unary span. |
| Numeric product of locals | Development · Runs on `c49ebf2` | A local initialiser may be a product of two or three factors that share one operator, with at least one factor a non-const numeric chunk local and every other factor either such a local or a canonical decimal integer literal. `local x = 2` `local y = 3` with `local z = x * y` halts at `6`, `local x = 7` `local y = 2` with `local z = x / y` halts at `3.5`, and `local z = 2 * x * y` halts at `12`. Each factor is read from its slot and a literal factor is never folded into the product. A modulo, an exponentiation, a chain that mixes multiplication and division, a chain of four factors, and a string, boolean, table, global name or const local operand stay refused on the offending span. |
| Terminal return of a local plus a literal | Development · Runs on `dc29f57` | A chunk whose last statement returns a non-const numeric chunk local added to a canonical decimal integer literal, in either operand order, with earlier statements limited to that local's declaration and at most one other numeric local declared from a literal. `local x = 5` with `return x + 1` or `return 1 + x` halts at `6`, `local x = -5` with `return x + 2` halts at `-3`, and a bare `return x` keeps its existing path and halts at `5`. The emitter reads the local slot, adds the literal and returns the sum, so the addition is never folded. Subtraction, multiplication, two names, a literal plus a call, a global name, a const local and a table field stay refused; a const declaration refuses at the declaration span rather than the return span. |
| Terminal branch on equality | Development · Runs on `c9055ef` | A two-statement chunk declares one non-const numeric local from a canonical decimal integer, then branches on that local equalling a canonical decimal integer literal, returning a literal from the then arm and either a literal or the same local from the else arm, with no statement after the if. The emitter uses one equality comparison in source order, one branch and two scalar returns, with one local slot. `local x = 1` halts at `7`, `local x = 2` halts at `8`, and `if 1 == x` halts at `7` as well. A less-than predicate, a comparison against another name, a non-literal then value other than the local itself (the same-local then arm belongs to the equality named-arm seal below, which carries that halt), a float initialiser, a statement after the if and a trailing return keep the ordinary `return in if/else arm` refusal; a not-equal predicate against a canonical integer with literal arms belongs to the not-equal literal seal below, which carries that halt; a two-statement then arm instead reports the local-declaration refusal, an `elseif` reports `if with elseif`, and a const declaration reports `const local`. The at-most-zero seal keeps its own pins. |
| Terminal return of a difference | Development · Runs on `56eb70c` | A chunk that declares two numeric locals from canonical decimal literals and then returns their difference, with no other statement. `local a = 5` `local b = 2` with `return a - b` halts at `3`, `local a = 2` `local b = 5` halts at `-3`, and `return b - a` halts at `-3` as well. The emitter reads both slots, subtracts in source order and stores the difference in a return slot distinct from the operands, so nothing is folded. Eight near misses keep the pre-existing non-call return refusal on the return span, while a const declaration reports `const local` at the declared name. |
| Terminal branch on a local comparison | Development · Runs on `d754841` | A three-statement chunk declares two numeric locals from canonical decimal literals and then branches on the first being less than the second, returning a canonical decimal integer literal from each arm, with no statement after the if. `local a = 1` `local b = 2` halts at `1`, and `local a = 2` `local b = 1` halts at `0`. The emitter uses one less-than comparison in source order, one branch and two scalar returns, with five instructions and two locals, and it re-checks those figures against the plan budget. A less-or-equal predicate, two literals, a comparison against a literal, a two-statement arm, an `elseif`, a const local, a float initialiser, a statement after the if and a trailing return keep the ordinary return-in-arm refusal, except that an arm returning one of the two bindings belongs to the two-name less-than mixed-arms seal below and carries its own halt, a two-name less-or-equal with canonical integer arms belongs to the two-name less-or-equal literal seal below and carries its own halt, while an equality predicate between the two names belongs to the two-name equality seal below, and the at-most-zero and equality seals keep their own pins. |
| Bounded while step | Development · Runs on `017da36` | The bounded while seal takes any canonical non-zero integer step in one to thirty-two whose sign moves the counter toward the bound, so a step of two plans like a step of one. `local n = 0` with `while n < 7 do n = n + 2 end` halts at `8`, `local n = 1` with `while n < 6 do n = n + 2 end` halts at `7`, and the step-of-one case still halts at `3`. A zero, float, hexadecimal, variable or expression step, a step whose sign walks away from the bound, and an increment that is not `n = n + step` stay refused on the offending span, and the forged zero increment is still refused in Validate with its existing message and span. |
| Terminal branch on inequality | Development · Runs on `27f7ab2` | A three-statement chunk declares two numeric locals from canonical decimal literals and branches on them differing, returning a canonical decimal integer literal from each arm. `local a = 1` `local b = 2` halts at `1`, two equal values halt at `0`, and `if b ~= a` with `a` 1 and `b` 2 also halts at `1` because the operands keep their source order. The emitter uses one not-equal comparison, one branch and two scalar returns, with five instructions and two locals. Eleven near misses are pinned by span; a two-name inequality with named arms belongs to the two-name inequality seal below, the one mixing a named arm with a literal arm to the two-name not-equal mixed-arms seal below, a table compared with nil keeps its own `if condition does not support the ~= operator` message, and the at-most-zero, equality and less-than seals keep their pins. |
| Descending bounded while | Development · Runs on `ad62ac5` | A loop whose condition is `counter > limit` and whose body steps the counter down by a proven canonical non-zero integer in one to thirty-two now plans in the ordinary planner and emits the existing Core greater-than and subtract. `local n = 6` with `while n > 0 do n = n - 2 end` halts at `0`, `local n = 5` halts at `-1` because the last check still sees `1`, and `local n = 0` plans no trips and halts at `0`. The number-read simulation follows the descending direction and the declared start, so a key written only by the larger step stays refused. A zero, float, hexadecimal, variable or expression decrement, a decrement whose sign walks away, `n = n + 2` inside a `>` loop and `while n >= 0` stay refused on their spans; the ascending less-than path and the `while n <= 3` refusal keep their pins. |
| Two-parameter sum function | Development · Runs on `d472b13` | A chunk that declares a local function of exactly two parameters whose body returns the first parameter plus the second, and then returns a call of that binding with two canonical decimal integer literals. `add(2, 3)` halts at `5`, `add(40, 2)` at `42`, and `add(-4, -6)` at `-10`. The call reuses the existing closure and local-call emission, so no new heap, host or opcode surface is involved. Seventeen tests cover this shape: twelve refusal sources that keep the existing `local function` refusal at the statement span, including a pair whose sum rounds onto two to the fifty-third, four runtime cases, and one import and prototype check; the one-parameter form still refuses at bytes 0..40. |
| Terminal return of a product or quotient | Development · Runs on `bbeeafa` | A chunk that declares two numeric locals from canonical decimal literals and then returns their product or quotient, with no other statement. `local a = 5` `local b = 2` with `return a * b` halts at `10`, `return a / b` at `2.5`, and `return b * a` at `10` because the operands keep their source order. The emitter reads both slots, applies the one operator and stores the result in a return slot distinct from the operands, so nothing is folded. An addition, a same-local product, a mixed chain, a literal operand, three operands, a global name, a const local, a non-numeric local and a bare name return stay refused on the offending span, while a distinct-local difference keeps its own subtraction seal at `3`. |
| Terminal branch with local arms | Development · Runs on `b8cbb21` | A three-statement chunk declares two numeric locals from canonical decimal literals, branches on one being less than the other with either operand on the left, and returns one of those two bindings from each arm, with no statement after the if. `local a = 1` `local b = 2` halts at `1`; `local a = 2` `local b = 1` also halts at `1` because the else arm returns `b`; `local a = 3` `local b = 7` halts at `3`, and `if b < a` keeps the source order. The emitter uses one less-than comparison, one branch and two named-slot returns, with the budget counted from the built statements and re-checked. An equality predicate, a non-canonical literal arm, an arm returning an undeclared name, a two-statement arm, an `elseif`, a const local, a float initialiser and a statement after the if stay refused: the arm-shape cases report at the arm statement, while the predicate, non-canonical-literal, float-initialiser and trailing-statement cases report at the then return because the arm check runs before the condition is planned. An arm returning a literal, or an arm returning a binding while the other returns a canonical integer, belongs to the two-name less-than mixed-arms seal below. A named-arm inequality belongs to the two-name inequality seal, and canonical integer arms compared with `<` against a single local belong to the local-literal seal below. |
| Terminal branch on a local against a literal | Development · Runs on `ce7c1d6` | A two-statement chunk declares one numeric local from a canonical decimal literal and branches on that name against a canonical integer with less-than, each arm returning a canonical integer and nothing after the if. `local x = 1` with `x < 5` halts at `1` and `local x = 7` at `0`; the reversed order `5 < x` halts at `0` for `x = 1` and at `1` for `x = 7`, and a bound equal to the initial value halts on the else arm at `8`. The emitter uses one comparison in source order, one branch and two literal returns, with the budget counted from the built statements and re-checked. A non-canonical equality predicate, two literals on either side, two names, a two-statement arm, an `elseif`, a const local, a float initialiser and a statement after the if stay refused; a not-equal predicate against a canonical integer with literal arms belongs to the not-equal literal seal below and keeps no refusal here; most report on the span the arm check produces, while `elseif` reports at the if and a const local at its declared name. A canonical `name == integer` with a literal then arm belongs to the equality seal, its same-local then form to the equality named-arm seal, and a branch mixing one named arm with one literal arm belongs to the mixed-arm seal below, which carries that halt. |
| Terminal branch mixing a named arm and a literal arm | Development · Runs on `3d7feb7` | A two-statement chunk declares one numeric local from a canonical decimal literal and branches on that name against a canonical integer with less-than, returning the local from one arm and a canonical integer from the other. `local x = 3` with `x < 5` halts at `3` and `local x = 9` at `0`; placing the literal in the then arm and the name in the else arm (`if x < 5 then return 0 else return x end`) halts at `0` for `x = 1` and at `7` for `x = 7`, and the compared literal may also sit on the left (`if 5 < x then return x else return 0 end` halts at `7` for `x = 7` and at `0` for `x = 1`). `n < 0` with the literal in the then arm halts on the else name, which is not the at-most-zero seal. The emitter uses one comparison in source order, one branch, one named-slot return and one literal return, with the budget counted from the built statements and re-checked. Three statements, a two-statement arm, an `elseif`, a const local, a float initialiser, a statement after the if and both arms naming a local stay refused; most report on the span the arm check produces, while `elseif` reports at the if and a const local at its declared name. An equality with a named then arm belongs to the equality named-arm seal below, and a not-equal with a named then arm to the not-equal name-then seal below. |
| Terminal branch testing two locals for equality | Development · Runs on `a6ea95c` | A three-statement chunk declares two numeric locals from canonical decimal literals and branches on them being equal, returning a canonical integer from each arm with nothing after the if. `local a = 1` `local b = 1` halts at `1`, `local b = 2` at `0`, and `if b == a` with equal values still halts at `1` with the loads in source order. The emitter uses one equality, one branch and two literal returns, with the budget counted from the built statements and re-checked. A literal operand, two tables, a literal arm value, a two-statement arm, an `elseif`, a const local, a float initialiser and a statement after the if stay refused; the less-than seal keeps its literal-arm half, a two-local not-equal mixing one named arm with one literal arm belongs to the two-name not-equal mixed-arms seal below, and a two-local less-than mixing one named arm with one literal arm belongs to the two-name less-than mixed-arms seal below. |
| Terminal branch on two names differing | Development · Runs on `4b38170` | A three-statement chunk declares two numeric locals from canonical decimal literals and branches on them differing, returning one of those bindings from each arm with nothing after the if. `local a = 1` `local b = 2` halts at `1`, an equal pair also halts at `1` because the else arm returns `b`, `if b ~= a` with `a` 1 and `b` 2 halts at `2` with the loads in source order, and crossed arms return the other binding. The emitter uses one inequality, emitted as a negation of equality, one branch and two named-slot returns, with the budget counted from the built statements and re-checked. An equality predicate, a literal on either side, a two-statement arm, an `elseif`, a const local, a float initialiser and a statement after the if stay refused. The less-than counterpart with named arms belongs to the local-arm seal, the one mixing a named arm with a literal arm to the two-name less-than mixed-arms seal, the not-equal counterpart mixing a named arm with a literal arm to the two-name not-equal mixed-arms seal, and the canonical-integer equality counterpart to the two-name equality seal. |
| Terminal branch on a local at most a literal | Development · Runs on `2b03c3b` | A two-statement chunk declares one numeric local from a canonical decimal literal and branches on that name against a canonical integer with less-or-equal, each arm returning a canonical integer with nothing after the if. `local x = 3` with `x <= 5` halts at `1`, `local x = 7` at `0`, `local x = 5` at `1` because the bound is inclusive, and `if 5 <= x` halts at `1` for `x = 5` and at `0` for `x = 3`. The emitter emits one greater-than in source order and negates it, since the IR has no less-or-equal node, then branches, with the budget counted from the built statements and re-checked. The ordinary planner still refuses `local n = 2` / `if n <= 3 then end` / `return n` with `if condition does not support the <= operator`, while a canonical integer in each arm under `n <= 0` belongs to this seal rather than the at-most-zero one. Ten refusal sources decline here: most keep the ordinary `return in if/else arm` refusal, while a two-statement arm reports `local declaration in if/else arm`, an `elseif` reports `if with elseif`, and a const declaration reports `const local` at its name. The refused shapes are a less-than predicate, an equality predicate, two literals, two names, a literal arm value, a two-statement arm, an `elseif`, a const local, a float initialiser and a statement after the if. |
| Terminal branch on a local equalling a literal with a named then arm | Development · Runs on `82b8d85` | A two-statement chunk declares one numeric local from a canonical decimal literal and branches on that name against a canonical integer with equality, returning the local from the then arm and a canonical integer from the else arm with nothing after the if. `local x = 5` with `x == 5` halts at `5`, `local x = 4` at `0`, and `if 5 == x` with `x = 5` at `5` as well. The emitter uses one equality in source order, one branch, one named-slot return and one literal return, with the budget counted from the built statements and re-checked. The ordinary planner still refuses `local n = 2` / `if n == 3 then end` / `return n` with `if condition compares against a non-nil value`. Eight refusal sources decline here: most keep the ordinary `return in if/else arm` refusal, while a two-statement arm reports `local declaration in if/else arm`, an `elseif` reports `if with elseif`, and a const declaration reports `const local` at its name. The refused shapes are two literals, two names, a float then value, a two-statement arm, an `elseif`, a const local, a float initialiser and a statement after the if; the less-or-equal counterpart with a named then arm belongs to the less-or-equal name-then seal below, and the not-equal counterpart to the not-equal name-then seal below. |
| Terminal branch on two names at most each other | Development · Runs on `777736c` | A three-statement chunk declares two numeric locals from canonical decimal literals and branches on one being less or equal to the other, returning one of those bindings from each arm with nothing after the if. `local a = 1` `local b = 2` halts at `1`; an equal pair halts at `2` because the inclusive comparison takes the then arm; `if b <= a` keeps its source order and halts at `1` for `a` 1 and `b` 2 with the else arm returning `a`; crossed arms halt at `7` for `a` 3 and `b` 7. The emitter emits one greater-than in source order and negates it, then one branch and two named-slot returns, with the budgets counted from the built statements and re-checked. The ordinary planner still refuses `local n = 2` / `if n <= 3 then end` / `return n` with `if condition does not support the <= operator`. Nine refusal sources decline here: most keep the ordinary `return in if/else arm` refusal, while a two-statement arm reports `local declaration in if/else arm`, an `elseif` reports `if with elseif`, and a const declaration reports `const local` at its name. The refused shapes are a less-than predicate, an equality predicate, a not-equal predicate, a literal on either side, a two-statement arm, an `elseif`, a const local, a float initialiser and a statement after the if; the mixed-arm form with one named arm and one literal arm belongs to the two-name less-or-equal mixed-arms seal below. |
| Terminal branch on a local differing from a literal | Development · Runs on `8b5da13` | A two-statement chunk declares one numeric local from a canonical decimal literal and branches on that name against a canonical integer with not-equal, each arm returning a canonical integer and nothing after the if. `local x = 3` with `x ~= 5` halts at `1`, `local x = 5` at `0`, and `if 5 ~= x` halts at `0` for `x = 5` and at `1` for `x = 4`. The emitter emits one equality in source order and negates it, since the IR has no not-equal node, then branches, with the budget counted from the built statements and re-checked. The ordinary planner still refuses `local n = 2` / `if n == 3 then end` / `return n` with `if condition compares against a non-nil value`. Twelve refusal sources decline here: most keep the ordinary `return in if/else arm` refusal, while a two-statement arm reports `local declaration in if/else arm`, an `elseif` reports `if with elseif`, and a const declaration reports `const local` at its name. The refused shapes are a less-than predicate, a less-or-equal predicate, an equality predicate, two literals, two names, a literal instead of the local, a non-canonical arm value, a two-statement arm, an `elseif`, a const local, a float initialiser and a statement after the if. |
| Terminal branch on two names at most each other with literal arms | Development · Runs on `43bb835` | A three-statement chunk declares two numeric locals from canonical decimal literals and branches on one being less or equal to the other, each arm returning a canonical integer and nothing after the if. `local a = 1` `local b = 2` halts at `1`; an equal pair halts at `1` because the inclusive comparison takes the then arm; `if b <= a` with `a` 1 and `b` 2 halts at `0` with the operands in source order. The emitter emits one greater-than in source order and negates it, then one branch and two literal returns, with the budget counted from the built statements and re-checked. The ordinary planner still refuses `local n = 2` / `if n <= 3 then end` / `return n` with `if condition does not support the <= operator`. Six refusal sources decline here: most keep the ordinary `return in if/else arm` refusal, while a two-statement arm reports `local declaration in if/else arm`, an `elseif` reports `if with elseif`, and a const declaration reports `const local` at its name. The refused shapes are two literals, a two-statement arm, an `elseif`, a const local, a float initialiser and a statement after the if; the one mixing a named arm with a literal arm belongs to the two-name less-or-equal mixed-arms seal below, and the empty-then less-or-equal chunk is the separate frozen pin described above. |
| Terminal branch on two names less than each other with mixed arms | Development · Runs on `5938251` | A three-statement chunk declares two numeric locals from canonical decimal literals and branches on one being less than the other, returning one of those bindings from one arm and a canonical integer from the other, with nothing after the if. `local a = 1` `local b = 2` halts at `1`; `local a = 3` `local b = 7` halts at `3`; a literal then arm halts at `0` for `a = 1` `b = 2` and at `7` for `a = 7` `b = 2`; `if b < a` keeps its source order and halts on the else arm. The emitter uses one less-than in source order, one branch, one named-slot return and one literal return, with the budget counted from the built statements and re-checked. The ordinary planner still refuses `local n = 2` / `if n <= 3 then end` / `return n` with `if condition does not support the <= operator`. Seven refusal sources decline here: most keep the ordinary `return in if/else arm` refusal, while a two-statement arm reports `local declaration in if/else arm`, an `elseif` reports `if with elseif`, and a const declaration reports `const local` at its name. The refused shapes are two literals, two literal arms, a two-statement arm, an `elseif`, a const local, a float initialiser and a statement after the if; the less-or-equal counterpart mixing a named arm with a literal arm belongs to the two-name less-or-equal mixed-arms seal below. |
| Terminal branch on two names differing with mixed arms | Development · Runs on `cd8a083` | A three-statement chunk declares two numeric locals from canonical decimal literals and branches on them differing, returning one of those bindings from one arm and a canonical integer from the other, with nothing after the if. `local a = 1` `local b = 2` halts at `1`; equal locals halt at `0`; a literal then arm halts at `0` for `a = 1` `b = 2` and at `2` for equal twos; `if b ~= a` keeps its source order and returns the named binding. The emitter emits one equality in source order and negates it, since the IR has no not-equal node, then one branch, one named-slot return and one literal return, with the budget counted from the built statements and re-checked. The ordinary planner still refuses `local n = 2` / `if n == 3 then end` / `return n` with `if condition compares against a non-nil value`. Eight refusal sources decline here: most keep the ordinary `return in if/else arm` refusal, while a two-statement arm reports `local declaration in if/else arm`, an `elseif` reports `if with elseif`, and a const declaration reports `const local` at its name. The refused shapes are a less-than predicate, two literals, two literal arms, a two-statement arm, an `elseif`, a const local, a float initialiser and a statement after the if; the less-or-equal counterpart mixing a named arm with a literal arm belongs to the two-name less-or-equal mixed-arms seal below. |
| Terminal branch on two names equalling each other with mixed arms | Development · Runs on `6f29778` | A three-statement chunk declares two numeric locals from canonical decimal literals and branches on them being equal, returning one of those bindings from one arm and a canonical integer from the other, with nothing after the if. `local a = 1` `local b = 1` halts at `1`; `local a = 1` `local b = 2` halts at `0`; a literal then arm halts at `0` when equal, at `1` for `a = 1` `b = 2`, and returns a literal `3` for equal locals when that arm returns `3`; `if b == a` keeps its source order and returns the named binding. The emitter uses one equality in source order, one branch, one named-slot return and one literal return, with the budget counted from the built statements and re-checked. The ordinary planner still refuses `local n = 2` / `if n == 3 then end` / `return n` with `if condition compares against a non-nil value`. Nine refusal sources decline here: most keep the ordinary `return in if/else arm` refusal, while a two-statement arm reports `local declaration in if/else arm`, an `elseif` reports `if with elseif`, and a const declaration reports `const local` at its name. The refused shapes are a less-than predicate, a not-equal predicate, two literals, two literal arms, a two-statement arm, an `elseif`, a const local, a float initialiser and a statement after the if; the less-or-equal counterpart mixing a named arm with a literal arm belongs to the two-name less-or-equal mixed-arms seal below. |
| Terminal branch on two names at most each other with mixed arms | Development · Runs on `ba2320e` | A three-statement chunk declares two numeric locals from canonical decimal literals and branches on one being less or equal to the other, returning one of those bindings from one arm and a canonical integer from the other, with nothing after the if. `local a = 1` `local b = 2` halts at `1`; an equal pair takes the then arm and halts at `2`; a literal then arm halts at `0` for `a = 1` `b = 2` and at `2` for `a = 2` `b = 1`; a moved literal-then case returns `1` from the then arm for `a = 1` `b = 2` and `3` from the else arm for `a = 4` `b = 3`; `if b <= a` keeps its source order and returns the named binding. The emitter emits one greater-than in source order and negates it, since the IR has no less-or-equal node, then one branch, one named-slot return and one literal return, with the budget counted from the built statements and re-checked. The ordinary planner still refuses `local n = 2` / `if n <= 3 then end` / `return n` with `if condition does not support the <= operator`. Ten refusal sources decline here: most keep the ordinary `return in if/else arm` refusal, while a two-statement arm reports `local declaration in if/else arm`, an `elseif` reports `if with elseif`, and a const declaration reports `const local` at its name. The refused shapes are a less-than predicate, an equality predicate, a not-equal predicate, two literals, two literal arms, a two-statement arm, an `elseif`, a const local, a float initialiser and a statement after the if. |
| Terminal branch on a local at most a literal with a named then arm | Development · Runs on `6271ed4` | A two-statement chunk declares one numeric local from a canonical decimal literal and branches on that name against a canonical integer with less-or-equal, returning the local from the then arm and a canonical integer from the else arm with nothing after the if. `local x = 5` halts at `5`; `local x = 4` at `4` because `4 <= 5` is true; `local x = 7` at `0`; `if 5 <= x` halts at `5` for `x = 5`, at `6` for `x = 6` and at `0` for `x = 4`. The emitter emits one greater-than in source order and negates it, since the IR has no less-or-equal node, then one branch, one named-slot return and one literal return, with the budget counted from the built statements and re-checked. The ordinary planner still refuses `local n = 2` / `if n <= 3 then end` / `return n` with `if condition does not support the <= operator`. Nine refusal categories decline here: most keep the ordinary `return in if/else arm` refusal, while a two-statement arm reports `local declaration in if/else arm`, an `elseif` reports `if with elseif`, and a const declaration reports `const local` at its name. The refused shapes are a less-than, an equality, a literal then value, two literals, a two-statement arm, an `elseif`, a const local, a float initialiser and a statement after the if; the less-than, equality and literal-then pins use float comparisons or a float then value so they stay near misses that no sibling seal owns, and the not-equal counterpart belongs to the not-equal name-then seal below. |
| Terminal branch on a local differing from a literal with a named then arm | Development · Runs on `50b60d6` | A two-statement chunk declares one numeric local from a canonical decimal literal and branches on that name against a canonical integer with not-equal, returning the local from the then arm and a canonical integer from the else arm with nothing after the if. `local x = 3` halts at `3`; `local x = 5` at `0`; `if 5 ~= x` halts at `0` for `x = 5` and returns `4` for `x = 4`. The emitter emits one equality in source order and negates it, since the IR has no not-equal node, then one branch, one named-slot return and one literal return, with the budget counted from the built statements and re-checked. The ordinary planner still refuses `local n = 2` / `if n == 3 then end` / `return n` with `if condition compares against a non-nil value`. Ten refusal categories decline here: most keep the ordinary `return in if/else arm` refusal, while a two-statement arm reports `local declaration in if/else arm`, an `elseif` reports `if with elseif`, and a const declaration reports `const local` at its name. The refused shapes are a less-than, a less-or-equal, an equality, a literal then value, two literals, a two-statement arm, an `elseif`, a const local, a float initialiser and a statement after the if; the less-than, less-or-equal and equality pins compare against `5.0`, and the literal-then pin returns `1.0`, so each stays a near miss that no sibling seal owns. |
| Terminal branch on a local below a literal with a single literal return | Development · Runs on `4a543fb` | A two-statement chunk declares one numeric local from a canonical decimal literal and, with no else and nothing after the if, returns a canonical integer from its sole arm when the local compares less than a canonical integer in either source order. `local x = 3` halts at `1`; `local x = 7` falls off the chunk end and halts with an empty stack; `if 5 < x` halts at `1` for `x = 7` and with an empty stack for `x = 1`. The emitter uses one less-than in source order, one branch to the chunk end and one literal return, with the budget counted from the built statements and re-checked. The ordinary planner still refuses both empty-arm chunks: `local n = 2` / `if n == 3 then end` / `return n` keeps `if condition compares against a non-nil value`, and `if n <= 3 then end` keeps `if condition does not support the <= operator`. Ten refusal categories decline here: an `else` arm, an `elseif`, a less-or-equal, an equality, a not-equal, two literals, a float then return, a literal instead of the local, a const local and a statement after the if; the else-arm pin returns `0.0` so the local-literal seal does not own it. |
| Terminal return of a sum of two locals | Development · Runs on `8963aee` | A three-statement chunk declares two distinct numeric locals from canonical decimal integer literals and returns their sum. `local a = 1` `local b = 2` halts at `3`; `local a = 5` `local b = 7` halts at `12`; `return b + a` halts at `12` with the loads in source order, and equal initialisers still load both slots. The emitter reads both slots, applies one addition and stores the result in a return slot distinct from the operands, so nothing is folded. Ten refusal categories decline here with byte-derived spans: a same-local sum, a same-local difference, a same-local product, a sum with a literal operand (following a third local), a mixed three-operand chain, a const local, a float initialiser, a non-numeric local, a bare non-numeric name return and the frozen empty-then chunk with a trailing return. |
| Terminal return of a local minus a literal | Development · Runs on `18cbd2c` | A two-statement chunk declares one numeric local from a canonical decimal integer and returns the difference of that local and a canonical integer, with either operand on the left. `local x = 5` halts at `4` for `return x - 1` and at `-4` for `return 1 - x`; `local x = 0` halts at `0.0` for `return 0 - x`, the positive zero produced by subtraction, distinct from unary negation of zero. The emitter loads both operands in source order, subtracts into a return slot distinct from both, and returns it without folding; the budget is counted from the built statements and re-checked. Ten refusal categories decline here: a same-local difference, a sum with a literal after two further locals, a product with a literal, two literals, a float literal operand, a three-operand chain, a const local, a float initialiser, a non-numeric local and a non-numeric bare name return; the sum and bare-name pins are adapted so the return-add seal and the numeric bare-name path keep their own sources. |
| Terminal multiply assignment of a local | Development · Runs on `022f0f6` | A three-statement chunk declares one numeric local from a canonical decimal integer, assigns that binding the product of itself and a canonical integer in either source order, then returns the binding. `local x = 5` halts at `10` for `x = x * 2` and for `x = 2 * x`, at `0` for a zero initialiser, and keeps `5` for `x = x * 1`. The emitter loads the slot and the literal in source order, multiplies into the same declaration slot, and reads that slot at the return, without folding; the budget is counted from the built statements and re-checked. Ten refusal categories decline here: division, modulo, a global name, a const local, a float literal, a float initialiser, two locals, a trailing statement after the return (nested in a `do` block), a longer addition chain and a longer subtraction chain; plain add, subtract and literal assignments stay on the ordinary path and halt, and the frozen empty-then chunks keep their ordinary conditional refusals. |
| Terminal return of a local times a literal | Development · Runs on `b8848ef` | A two-statement chunk declares one numeric local from a canonical decimal integer and returns the product of that local and a canonical integer in either source order. `local x = 5` halts at `10` for `return 2 * x` and for `return x * 2`, at `0` for a zero initialiser, and keeps `5` for `return 1 * x` and `return x * 1`; `local a = 5` `local b = 7` keeps halting at `35` through the return-product seal. The emitter loads the local slot and the literal in source order, multiplies into a return slot distinct from the local slot, and returns it without folding; the budget is counted from the built statements and re-checked. Ten refusal categories decline here: a two-local product after a third local, a sum and a difference after two further locals each, a local divided by a literal after a second local, two literal factors, a float literal operand, a three-operand chain, a const local, a float initialiser and a non-numeric local; the return-add and local-minus-literal refusals that named this admitted source now refuse the same product after a second local. |
| Terminal return of a local divided by a literal | Development · Runs on `daa19d0` | A two-statement chunk declares one numeric local from a canonical decimal integer and returns the quotient of that local and a canonical integer in either source order. `local x = 5` halts at `2.5` for `return x / 2` and at `0.4` for `return 2 / x`; `local x = 10` halts at `5`; `local x = 0` halts at `NaN` for `return 0 / x`, matching the existing divide for two zero locals; `local y = 1` keeps `1` for `return 1 / y`; `local a = 6` `local b = 3` keeps halting at `2` through the return-product seal. `local x = 2` halts at `inf` for `return x / 0` through float division, while `return 2 / 0` without a local stays an ordinary refusal; the VM does not trap. The emitter loads the local slot and the literal in source order, divides into a return slot distinct from the local slot, and returns it without folding; the budget is counted from the built statements and re-checked. Ten refusal categories decline here: a two-local quotient after a third local, a sum and a difference after two further locals each, a product after a second local, two literals, a float operand, a three-operand chain, a const local, a float initialiser and a non-numeric local; the local-times-literal refusal that named this admitted source now refuses the quotient after a second local. |
| Terminal return of a local modulo a literal | Development · Runs on `5cf1724` | A two-statement chunk declares one numeric local from a canonical decimal integer and returns the remainder of that local and a canonical integer in either source order. `local x = 5` halts at `1` for `return x % 2`, `local x = 7` at `1` for `return x % 3`, `local x = 5` at `2` for `return 2 % x`, `return 6 % x` at `1` and `return 0 % x` at `0`; `local x = 0` and `local x = 5` with `return x % 0` both halt at `NaN`, since Core float modulo does not trap and this seal owns the canonical zero divisor. A two-local modulo `return a % b` stays an ordinary `non-call return value` refusal. The emitter loads the local slot and the literal in source order, applies modulo into a return slot distinct from the local slot, and returns it without folding; the budget is counted from the built statements and re-checked. Ten refusal categories decline here: a sum and a difference after two further locals each, a product and a quotient after a second local each, two literals, a float operand, a three-operand chain, a const local, a float initialiser and a non-numeric local. |
| Calls, errors, and protected calls | Accepted · Runs | Selected local calls, closures, and completion shapes, including narrowly sealed protected results. These do not expose arbitrary `pcall`/`xpcall`, general Lua error unwinding, or a complete base library. See the [completion tests](../tests/compiler/compiler_lua_completion_tests.rs). |
| Extra-argument dynamic call | Development · Runs on `a9b7a39` | A five-statement chunk with a table local, a one-parameter function returning its parameter, a zero-parameter side-effect function writing one captured table field and returning a literal, a call passing a literal plus that side effect as an extra argument, and a terminal read of the kept value or of its sum with the written field; the extra argument is evaluated as its own statement because the pinned frame entry takes exactly the prototype's parameter count, which is exact here because the callee body reads only its parameter. |
| Missing-argument dynamic call | Development · Runs on `f21858a` | A four-statement chunk with a table local, a two-parameter function whose body returns its second parameter, a one-argument call of that function, and a terminal read of the kept value; the missing parameter binds to nil because the emitter passes the IR nil as the missing operand and keeps the runtime argument count equal to the prototype's parameter count. |
| Parenthesized single-value call | Development · Runs on `8d63863` | A four-statement chunk with a table local, a zero-parameter function returning two literals, a two-name local initialized from a parenthesized call of that function, and a terminal read of the first name; the second name binds to nil because the parentheses force one value even though the callee returns a packed two-element array. |
| Tail multi-value call | Development · Runs on `6ffe297` | A five-statement chunk with a table local, a zero-parameter function returning two literals, a second zero-parameter function whose body returns a call of the first, a two-name local initialized from the second call, and a terminal sum of both names; both values cross the second frame in the packed array and the sum proves both destinations. |
| `next` generic-for sum | Development · Runs on `c4af26a` | A five-statement chunk with an empty table local, one literal numeric write, a numeric accumulator, a two-variable generic for over `next` and the table, and a terminal return of the accumulator; the single live literal entry makes the loop one read plus an add, while a table with a metatable supplying `__pairs` is outside this shape and `pairs(t)` iteration is served by the separate pairs-sum route. |
| Self-recursive sum | Development · Runs on `e88a6fb` | A two-statement chunk declares one local function with a single parameter and a body that returns `0` when the parameter is at most zero and otherwise the parameter plus a call to itself with the parameter minus one, then returns `f(3)`; the result is `6`. The closure captures the binding it is assigned into, which codegen turns into the prototype self slot, so the recursive name is used only as that one call, both calls pass exactly one argument, and the chunk imports no host operation. Eight near misses stay refused at plan phase: two parameters, a missing `if`, a `n < 0` base case, a second body statement, a decrement of two, a two-argument terminal call, a terminal that reads the function value, and a shadowed recursive name. Recursion depth is bounded only by the runtime call-depth limit; this shape carries no general recursion, mutual recursion, or arity adaptation. |
| `coroutine.*` | Unsupported | No suspension, `yield`/`resume`, or coroutine-frame GC roots. Calls and member access have ordinary syntax. |

## Strings, tables, and math

| Capability | Status | Admitted behavior and limit |
| --- | --- | --- |
| Strings and `rawlen` | Accepted · Runs; Development · Compared for terminal and single-local UTF-8 literal examples | Proven string operations such as concatenation and length in admitted positions. Since `12ccd54`, Strict admits a top-level terminal `return rawlen(<string literal>)`. Since `c0870f8`, an ordinary single-file chunk also admits a top-level local declaration with one destination and one initializer: a direct parenthesized call to `rawlen` with exactly one bare string literal argument. Both literal forms require an unshadowed `rawlen`, no visible lexical `_ENV` at the call, and valid UTF-8 after literal decoding. They return the decoded byte count as a number. The new initializer does not extend to the fixed two-file route, nested declarations, or other argument or initializer shapes. `rawlen` also reads admitted table lengths without invoking `__len`; those table forms are not part of the new initializer route. See the [local-initializer example](#string-literal-rawlen-in-a-local-initializer) and [file-entry regressions](../tests/frozen_core_consumer.rs). No general `string.*`, pattern, or encoding library claim. |
| `#` on ordinary tables | Accepted · Runs; Development · Compared for post-collection reads | Accepted forms include terminal, local-init, and assignment reads with a proven sequence border. For the development route's ordinary post-collection local initializer, the closed, straight-line prefix must attach a fresh metatable without `__len` or a weak mode, then perform exactly one full collection before the read. Both original objects must be rooted at collection, and the sequence border must be unique at the read. An admitted suffix may mutate the table and collect again without changing the saved length. See [the local-length example below](#run-the-file-examples). |
| Table `__len` | Development · Compared | The [certified post-collection route](../src/frontends/lua/plan/table_length.rs) uses a two-element receiver and a local two-parameter closure with a restricted numeric body. The terminal `#t` example returns `37`; the paired `rawlen(t)` control returns `2`. This route does not provide general dispatch or permit a custom `__len` in the ordinary local-length initializer above. |
| `table.pack` | Accepted · Runs; Development · Runs, with a compared weak-table witness | One direct top-level local initializer, unshadowed `table`, and at most 32 finite decimal literals or `nil`. Positional holes are preserved and `n` records arity. Accepted number items are unsigned; in the development route each numeric item may have one unary `-`, including negative zero. The development route also accepts decoded UTF-8 string literals (including the empty string and embedded NUL) when no lexical `_ENV` is visible; strings occupy slots, so a numeric read still requires a stored number and a typed `table.unpack` still requires numeric or absent slots, except for the one packed-text slot described in the next row. The example compares the weak-table result. See the [pack proof](../src/frontends/lua/plan/pack.rs) and [regressions](../tests/lua_plan_ir_spike/tests.rs). |
| `table.unpack` | Accepted · Runs for 1–3 locals; Development · Runs for four | Direct top-level local initializer with distinct destinations and unshadowed `table`. The receiver must be a proven same-block table local from an admitted constructor or `table.pack`, normally with no metatable attachment on any admitted path to the read. An ordinary single-file four-local declaration also admits a constructor receiver with a distinct, fresh empty strong metatable: one direct unshadowed attachment, then one direct full collection with `collectgarbage("collect")`, `collectgarbage()`, or `collectgarbage(nil)`, with both original locals rooted, immediately before the declaration apart from empty statements. This exception requires exactly four proven numeric entries selected by two explicit integer bounds, or by a bare `nil` start with explicit integer end `4` (selecting keys `1..=4`). With a default end (omitted or bare `nil`), this exception selects keys `1..=4` only if the start is omitted, bare `nil`, or a bare decimal integer literal equal to `1`, and the table contents at the read prove a unique sequence border of exactly `4`. Other starts with a default end are outside this exception. This exception does not cover `table.pack` or a mutated or escaped metatable. The four-local route also refuses a visible lexical `_ENV`. Bounds are omitted, `nil`, or nonnegative decimal `i32` literals. The default end requires a unique sequence border; the range is limited to 32, with selected positions proven numeric or absent. One ordinary single-file declaration with exactly one destination and a `table.pack` receiver additionally admits one packed-text slot: both bounds must be the same bare positive decimal integer literal `k,k`, the slot at `k` must still hold the exact decoded UTF-8 string the pack wrote, and no lexical `_ENV` may be visible at the call. A write of any type to that key, an unknown numeric-key write, or a branch that rewrites it cancels the proof; definite writes to other keys do not. The emitted read uses the existing object-key host import on the original table, so a full collection before the call reads the same bytes. The local may only be returned directly by the terminal `return s`; `#s`, concatenation, a write value, or any other use is refused. This route does not cover default bounds, other ranges, multiple destinations, a rewritten selected key, or any other consumer. Results are adjusted to declaration width, including `nil` padding; `n` does not set the end. No general tail expansion or alias/global call route. See the [operand proof](../src/frontends/lua/plan/unpack.rs) and [range proof](../src/frontends/lua/plan/number_read.rs). |
| Ordinary `pairs(t)` | Development · Compared for the numeric sum, including the empty strong metatable examples below | Direct two-variable generic `for` over a fresh private local table. Keys are integers in `0..=32`, with at most 32 entries. The only body operation is `acc = acc + value`, with an exact integer initial accumulator and exact integer increments from the live values. The initial accumulator magnitude plus the sum of those increments' magnitudes must be at most `2^53` so any traversal order gives an exact sum. The seal can read proved live slots across holes. |
| Ordinary `ipairs(t)` | Development · Compared for traversal to the first hole, including the empty strong metatable examples below | Direct two-variable generic `for` over a directly bound local table. The proof reconstructs the numeric prefix from the constructor and allowed writes over keys `1..=33`; iteration stops at the first hole and has at most 32 trips. The body cannot reference the receiver binding. |
| Default iteration after full collection | Development · Compared on `b1b04f4` (explicit); Compared on `7e08cbd` for the `de9e51a` default-collection extension | The empty strong metatable fallback admits one direct `collectgarbage("collect")` statement after attachment and all proven writes, immediately before the loop apart from empty statements. Since `de9e51a`, that fallback also admits `collectgarbage()` or `collectgarbage(nil)` in that position, with no argument or exactly one bare `nil`. The builtin must be unshadowed with no visible lexical `_ENV`; the original receiver and metatable locals are still in scope and rooted at collection. This ordinary single-file extension does not cover matching hooks, custom iterators, weak or nonempty metatables, or the fixed two-file seal. See the [explicit](#run-the-file-examples) and [default](#default-collection-in-two-specialized-routes) examples. |
| Matching `__pairs` via `pairs(t)` | Development · Compared | The [sealed route](../src/frontends/lua/plan/table_iteration.rs) invokes the matching hook once for a direct two-variable loop over a fresh strong local table with a fresh metatable. It admits the same restricted iterator protocol described below, with or without one full collection after attachment and before the loop. |
| Matching `__ipairs` via `ipairs(t)` | Development · Compared | The same sealed protocol applies when `ipairs(t)` matches `__ipairs`. The iterator can yield a proven slot beyond a hole; termination depends on the iterator's first result, not the receiver's numeric prefix. |
| Iterator boundaries | Unsupported beyond the sealed routes | Calls use unshadowed builtin names with no visible lexical `_ENV`. The ordinary routes require no metatable, or one direct `setmetatable(t, mt)` with a distinct fresh empty strong table local `mt` that has no other source use through the loop. Weak or nonempty metatables are outside this fallback. Opposite-hook fallbacks, factory-produced receivers, and independent iterator states remain outside the sealed routes. There is no general `pairs` iteration order, arbitrary generic iterator, or first-class iterator triple. See the [ordinary iteration cases and controls](../tests/lua_plan_ir_spike/production.rs). |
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
| Fixed two-file `require` | Accepted · Runs; Development · Compared for the signed write example; Development · Runs on `7592196` for the two default-collection pairs, with separate same-VM identity regressions | `--strict-module NAME MODULE.lua MAIN.lua` supplies one module and one caller. Sealed requests for the supplied literal name return the same cached numeric table in one VM, including across collection. The development route admits writes of finite decimal values with a single unary minus, including negative zero, at integer keys `1..=16`. Since `5f0ed8f`, the module's required collection before returning its table and the caller's optional collection after the first request alias leaves scope also accept a direct unshadowed `collectgarbage()` with no argument or `collectgarbage(nil)` with exactly one bare `nil` literal, provided no lexical `_ENV` is visible at the call; `collectgarbage('collect')` stays admitted at both. Only those two positions are described, and no other position or spelling combination is claimed. Both measured pairs keep the single literal request name `pd_fixed_bundle_fixture`: [module.lua](../tests/fixtures/luajit/strict-fixed-module/module.lua) with [after-negative-write-and-default-collect.lua](../tests/fixtures/luajit/strict-fixed-module/after-negative-write-and-default-collect.lua), where the module calls the explicit form and the caller defaults, and [module-collect-nil.lua](../tests/fixtures/luajit/strict-fixed-module/module-collect-nil.lua) with [after-negative-write-and-collect.lua](../tests/fixtures/luajit/strict-fixed-module/after-negative-write-and-collect.lua), where the module uses bare `nil` and the caller calls the explicit form. Two public CLI runs at `7592196` return `[Float(-73.5)]`, one per pair; the named same-VM Rust tests in [production.rs](../tests/lua_plan_ir_spike/production.rs), `strict_fixed_module_omitted_collect_keeps_original_cache_object` and `strict_fixed_module_nil_collect_keeps_original_cache_object`, separately show each file collecting once and the repeated request keeping the original carrier, table reference, and host token. The CLI scalars and the Rust identity checks are separate evidence. Only that same literal name is covered; different-name isolation, multiple modules, dynamic `require`, and a native fixed module are not claimed. See the [fixed runner](../src/frontends/lua/fixed_module.rs), [bundle proof](../src/frontends/lua/plan/fixed_module.rs), and [file-boundary tests](../tests/frozen_core_consumer.rs). |
| Ordinary `require`, runtime loaders, and environment | Unsupported as a general module system | The ordinary Strict `.lua` path publishes no source-module edges and refuses the fixed module's `require`; it does not search the filesystem or `package.path`. The two-file route does not expose dynamic module names, arbitrary module results, `package.*`, or a general lexical `_ENV` environment. See the [ordinary-path controls](../tests/compiler/compiler_lua_fixed_module_tests.rs). |
| Dynamic compilation and host libraries | Unsupported as general Lua facilities | No `load`/`loadfile`/`loadstring`/`dofile` execution API, `debug` library, general Lua `io`/`os`, LuaJIT `ffi`/cdata, or Lua C ABI. Typed Compat host operations do not expose a Lua host library. |
| Artifacts and native execution | Accepted · Runs for source; limited VMBC tooling; Development · AOT reload refused | `--emit-vmbc` emits supported ordinary source as v13; `--disasm-vmbc` decodes the artifact. The file runner does not replay `.vmbc` as guest source. Since `12ccd54` the Compat file runner rejects `--aot-load` for standalone and source invocations; running directly from source with `--aot` remains available, as does `--aot-save`. These options do not expose LuaJIT bytecode or JIT controls or qualify JIT/AOT semantics or performance in general. |

## Lua 5.2-style GC operations and extensions

| Capability | Status | Admitted behavior and limit |
| --- | --- | --- |
| Full collection and weak tables | Accepted · Compared for the weak-cycle witness; Development · Compared on `7e08cbd` for the saved weak-empty test; Development · Compared for the k/kv back-reference pair | The [weak-cycle fixture](../tests/fixtures/luajit/file-entry-weak-self-cycle.lua) retains a rooted self-cycle and drops an unrooted one. Selected `v`, `k`, and `kv` shapes have narrower regression coverage; a non-string `__mode` is inert. The two [object-key back-reference files](../tests/fixtures/luajit/strict-weak-object-key/backref-k-collect.lua) differ by one byte, `k` versus `kv`, and share a strong back-reference from the value to its weak key. The default six-file presence matrix keeps the existing results (`false` for `k`, `true` for `kv`), and the matrix loop's no-back-reference control still reports `true`. The same two files add two execution modes: under `--fuel 1` at least one real refill notice precedes an identical single-Boolean Halt, and on the tested Linux x86_64 native platform source `--aot --aot-dump` reaches the same Halt and reports the `native` backend with a positive AOT execution count. These are the same two Strict files in two additional execution modes, not new source admission or wider weak-table support. Separately, the [same-VM regression](../tests/luajit_heap_runtime/production_host_owner.rs) at `b33112d` collects one weak-key table twice in the production Rust host and deletes the value's back-reference between the rounds; that check shows the second collection selecting the transient key and does not promise arbitrary source-level weak reads or writes, finalization, or full LuaJIT compatibility. Since `7e08cbd`, the bounded top-level `local empty = next(weak) == nil` shape in ordinary single-file source also admits one direct unshadowed `collectgarbage()` or `collectgarbage(nil)` statement with no visible lexical `_ENV`, followed by a direct terminal `return empty` of the same local. The saved Boolean is not recomputed after collection. This does not widen general `next` admission or establish general weak-table or finalization parity. See the [snapshot examples](#default-collection-in-two-specialized-routes). Two new real fixtures through the public CLI, [weak-v.lua](../tests/fixtures/luajit/strict-weak-string/weak-v.lua) and [weak-kv.lua](../tests/fixtures/luajit/strict-weak-string/weak-kv.lua), differ by exactly one `k` byte of `__mode` and each return exactly one `[String("a\0b")]` under the default, `--fuel 1`, and Linux x86_64 source `--aot --aot-dump` invocations; the permanent regression is `lua_cli::strict_file_runner_halts_with_weak_string_file_matrix` in [frozen_core_consumer.rs](../tests/frozen_core_consumer.rs) (local commit `4ad56bd`). This observes string retention inside a weak table only: it does not observe clearing an isolated self-cycle and does not raise this entry to `Compared` or widen weak-table semantics. |
| Default full collection | Development · Compared on `ba3914e` (ordinary source) and on `7e08cbd` (both sealed extensions) | In an otherwise admitted ordinary single-file chunk, direct top-level call statements `collectgarbage()` and `collectgarbage(nil)` discard the result and perform the same full collection as `collectgarbage("collect")`. This includes the specifically described empty strong metatable iteration and saved weak-empty snapshot routes described above. The builtin must be unshadowed and no lexical `_ENV` may be visible at the call. The argument must be omitted or exactly one bare `nil` literal. This does not admit indirect calls or nested default collection statements. This scope remains ordinary single-file only; matching-hook iteration and the specialized weak-value-entry witness keep their own explicit-collection requirements and are not widened. Fixed two-file source is governed by the separate fixed-module seal in its own entry above. See the [ordinary weak-value table example](#default-full-collection). |
| Terminal full collection | Development · Compared | An otherwise admitted ordinary single-file chunk may end with exactly one direct call to the unshadowed `collectgarbage` builtin with no visible lexical `_ENV`. It accepts no argument, one bare `nil`, or one string literal decoding to `collect`. A bare tail call, such as `return collectgarbage('collect')`, still requires an empty local table root packet ([closed-scope example](../tests/fixtures/luajit/strict-terminal-collect-explicit.lua)). Exactly one pair of parentheses around the entire call suppresses tail position: `return (collectgarbage('collect'))` keeps the visible locals in the collection root packet ([live-root example](../tests/fixtures/luajit/strict-parenthesized-collect-explicit.lua)). Both forms perform a full collection and return one number, `0`. This does not admit other parenthesized return expressions, general tail calls, or new initializer, nested, multi-result, or fixed-module forms. |
| GC scheduling | Accepted · Runs; Development · Compared for named source outcomes | Selected `collectgarbage` modes and argument/position shapes operate on the VM-local heap. `count` reports logical heap usage; `stop` leaves the host quota in force. The development comparisons cover the terminal step below and a signed `restart` followed by a table observation. A separate same-VM observation at 400 B of logical usage and `pause = 300` measured thresholds of 1,200 B for `restart` with `-1` or `'-1'`, and 400 B with the second argument omitted. None advanced collection at the call itself. This does not establish common step budgets, cycle timing, or allocator size. |
| Terminal `collectgarbage('isrunning')` | Development · Compared on `eebd378` | A terminal `return` of a direct call to the unshadowed builtin, with no visible lexical `_ENV`, one string literal decoding to `isrunning` and no data argument, returns the collector's running flag as a Boolean. The two real source files return `true` by default and `false` after one earlier `collectgarbage('stop')`. This reports the collector's scheduler flag, not whether the VM halted. The claim is limited to those two files and does not extend to `restart` recovery values, `step` counts, automatic GC timing or other source shapes. See the [default](../tests/fixtures/luajit/strict-isrunning/isrunning-default.lua) and [stopped](../tests/fixtures/luajit/strict-isrunning/isrunning-stopped.lua) fixtures and the `strict_file_runner_halts_with_isrunning_matrix` test in [frozen_core_consumer.rs](../tests/frozen_core_consumer.rs). |
| Terminal `collectgarbage("step", amount)` | Development · Compared; string literal since `35b8ba7`; widened amount since `a12a868` | In ordinary single-file source, the chunk must consist of one top-level `return` of a direct call to the unshadowed builtin with exactly two arguments. The first is a string literal decoding to `step`; the second is a canonical bare decimal integer in `1..=2147483647`, or a bare string literal whose decoded bytes are that canonical spelling, regardless of quote spelling. Until `a12a868` only `1024` was admitted; any amount in that range is now, while zero, a sign, a leading zero, a float, a hexadecimal spelling and an amount above the range are refused. The step host receives the original amount and an empty root packet once, converts the string on the host side, and returns the cycle-completion Boolean. Both [file examples](#terminal-large-step-with-a-decimal-integer-or-string) return `true`. This does not admit non-canonical strings, an amount outside the range, or other call positions in this route, or extend the fixed two-file seal. |
| Allocation safepoints | Accepted · Runs for sealed allocation; Development · Compared for the source result | An eligible allocation publishes a bounded, proven root packet and can service a due GC pulse. The [safepoint tests](../tests/lua_plan_ir_spike/production.rs) check the pulse and roots separately from the scalar result. No implicit collection guarantee for arbitrary allocations. |
| Ordinary `newproxy(false)` | Accepted · Runs | A Lua 5.1/LuaJIT extension admitted as a literal `false` local initializer. Selected collection and typed identity cases run through the [file entry](../tests/frozen_core_consumer.rs); there is no general `newproxy` or arbitrary userdata API. |
| Sealed file finalizer stages | Accepted · Runs for exact source shapes | Separate lifecycle seals admit specific `newproxy(true)` fixtures, including [sealed completion through the real CLI](../tests/luajit_heap_runtime/userdata_finalizer_complete.rs). This does not expose general `newproxy(true)` or `__gc` dispatch, including general finalization on VM close. |
| Private finalizer and close probes | Test harness only | The [close-permit transaction](../src/frontends/lua/close_permit.rs) and the [typed active-parent probe](../tests/compiler/compiler_lua_completion_tests/active_finalizer.rs) use private test entry points. They do not add a public file, library, or close API. |

Host-side close evidence at `7592196` does not widen source admission. A Rust
production-owner test in [production_host_owner.rs](../tests/luajit_heap_runtime/production_host_owner.rs)
(`production_step_closes_only_unreachable_typed_userdata`) closes one unreachable
non-finalizable typed `userdata` that carries a real typed Core resource during
one production GC step, while a strong numeric edge from the rooted table keeps
its counterpart open and the survivor is read back through that edge. The
`c4ffb26` close window enumerates only slots with bound tokens
(`production_close_enumeration_visits_only_bound_slots`), but the complete-close
budget still charges every capacity slot: the bound enumeration plus the three
all-slot Select, Snapshot, and Owners walks keep a four-pass slot factor, and
the same-VM check counts `2N + bound + 1` slot visits, so `c4ffb26` does not
lower the per-step budget. Once marking has drained, a step with positive
remaining budget that covers the entire close closes the candidates and
publishes in the same call; with insufficient budget it pauses before closing
any candidate. Two late-allocation production tests,
`production_host_owner::scheduler_late_allocation_survives_a_parked_tail` and
`production_host_owner::scheduler_late_allocation_rolls_back_a_full_resource_table`,
add only that an ordinary table allocated while an Ordinary sweep tail is
parked is published by the new allocation path, and that path binds it to a
host resource only after registration succeeds; the parked tail is background
only and is not the publisher. If the resource table is full, registration
fails, the late reservation is abandoned before any binding is committed, and
no resource is issued by the tail itself. These
are Rust host observations: they are not new Strict Lua syntax, not an automatic
close on an ordinary Halt, not a guest `__gc` finalizer, and not the native
userdata path.

In a separate combination control, inserting `collectgarbage('restart', -1)`
after saving `#t` and writing the new entry, but before the second full
collection, still returned `42` on both engines. Moving `restart` before the
first collection caused Strict to refuse the local `#t` at compile time;
LuaJIT still returned `42`. The supported suffix does not relax the prefix.

## Run the file examples

From the repository root, run `pd-vm-compat-run <fixture>` or
`pd-vm-compat-run --fuel 16 <fixture>` for the five focused examples. The
replay below used the archived local CLI for the source projection committed
as `b1b04f4`. On these two settings Strict exits 0 with empty stderr and
prints `vm halted` followed by the listed `stack:` line. If the run exhausts
its fuel, it prints resume notices first.

Save this UTF-8 chunk as `rawlen-utf8.lua` and run it the same way:

```lua
return rawlen("é")
```

Strict returned `[Float(2.0)]` at default fuel and `--fuel 16`; pinned LuaJIT
returned `2`. This checks the byte count of the literal, not a character count.

The following fixtures each make one explicit full collection call after
setting an empty strong metatable and before default iteration. The refill
cases delete and restore a numeric entry before collection; `pairs` counts
the live value beyond a hole in the sum, while `ipairs` stops at the first
hole. The post-collection seal does not admit extra collections, `step` in
place of `collect`, or writes between the collection and the loop.

| Fixture (relative to the repository root) | Strict stack | LuaJIT result |
| --- | --- | --- |
| [tests/fixtures/luajit/pairs-empty-meta-after-collect.lua](../tests/fixtures/luajit/pairs-empty-meta-after-collect.lua) | `[Float(32.0)]` | `32` |
| [tests/fixtures/luajit/ipairs-empty-meta-after-collect.lua](../tests/fixtures/luajit/ipairs-empty-meta-after-collect.lua) | `[Float(2.0)]` | `2` |
| [tests/fixtures/luajit/pairs-empty-meta-refill-after-collect.lua](../tests/fixtures/luajit/pairs-empty-meta-refill-after-collect.lua) | `[Float(44.0)]` | `44` |
| [tests/fixtures/luajit/ipairs-empty-meta-refill-after-collect.lua](../tests/fixtures/luajit/ipairs-empty-meta-refill-after-collect.lua) | `[Float(21.0)]` | `21` |

The UTF-8 chunk and these four fixtures were replayed on the same source
paths across both Strict fuel settings and pinned LuaJIT (`-E -joff`): ten
Strict runs and five LuaJIT runs, all exiting 0 with empty stderr. These
comparisons check results, not iteration order or GC phase timing. A separate
archived backend run observed source AOT execution for all four iteration
fixtures and native JIT trace execution for the two `ipairs` fixtures only;
those observations are specific to these inputs and flags.

The `ipairs` refill example did not halt in a separate bounded `--fuel 1`
attempt; it repeatedly yielded until the timeout. The focused results above
use `--fuel 16` for the low-fuel lane.

### String-literal `rawlen` in a local initializer

Save this UTF-8 chunk as `rawlen-local.lua`. The decoded literal has three
bytes: two for `é` and one for the escaped NUL. The later arithmetic reads
the saved numeric local and adds two.

```lua
local n = rawlen("é\0")
local offset = 2
n = n + offset
return n
```

With the `c0870f8` Strict runner and the pinned LuaJIT on `PATH`, run:

```bash
pd-vm-compat-run rawlen-local.lua
pd-vm-compat-run --fuel 4 rawlen-local.lua
luajit -E -joff -e "print(assert(loadfile('rawlen-local.lua'))())"
```

Both Strict runs exited 0 with empty stderr and halted with
`stack: [Float(5.0)]`; `--fuel 4` printed recharge notices first. LuaJIT
exited 0 with empty stderr and printed `5`.

For a separate boundary control, save this ASCII chunk as
`rawlen-local-non-utf8.lua`:

```lua
local n = rawlen("\255")
return n
```

Run the first and third commands above with this filename. LuaJIT accepts
the decoded single byte `0xFF` and prints `1`. Strict refuses the literal at
compile time with `non-UTF-8 string literal`, before the `rawlen` call can run.

### Default full collection

Save this chunk as `default-collect.lua`. Make the other three files in the
table by changing only the `collectgarbage()` line as indicated. The write to
`held.self` after that line keeps `held` live at collection; `orphan` has gone
out of scope and is otherwise reachable only through its cycle and the weak
value at index 2.

```lua
local weak = {}
local mode = {}
local held = {}
mode.__mode = 'v'
setmetatable(weak, mode)
held.self = held
weak[1] = held
do
  local orphan = {}
  orphan.self = orphan
  weak[2] = orphan
end
collectgarbage()
held.self = held
return rawlen(weak)
```

| File | Collection line | Strict stack | LuaJIT result |
| --- | --- | --- | --- |
| `default-collect.lua` | `collectgarbage()` | `[Float(1.0)]` | `1` |
| `nil-collect.lua` | `collectgarbage(nil)` | `[Float(1.0)]` | `1` |
| `explicit-collect.lua` | `collectgarbage('collect')` | `[Float(1.0)]` | `1` |
| `no-collect.lua` | Delete the line | `[Float(2.0)]` | `2` |

With the `ba3914e` Strict runner and the pinned LuaJIT on `PATH`, run from the
directory containing the four saved files:

```bash
for fixture in default-collect.lua nil-collect.lua explicit-collect.lua no-collect.lua; do
  pd-vm-compat-run "$fixture"
  pd-vm-compat-run --fuel 16 "$fixture"
  luajit -E -joff -e "print(assert(loadfile('$fixture'))())"
done
```

All eight Strict executions and four LuaJIT executions exited 0 with empty
stderr in the focused replay. Strict prints `vm halted` followed by `stack:`
and the listed stack; `--fuel 16` prints recharge notices before those lines.
The control retains index 2 without collection. This compares the resulting
weak-table length for this graph, not collector timing or general weak-table
parity. The [same-VM regression](../tests/lua_plan_ir_spike/production.rs)
separately checks that the three call forms complete one collection with the
live root packet and leave no pending sweep tail.

A separate archived local backend run observed actual source AOT execution for
all four variants. Its JIT-enabled runs executed no native traces. Neither
backend was part of the focused documentation replay above.

### Default collection in two specialized routes

Run all six examples from the root of the same `7e08cbd` source tree, with
the `pd-vm-compat-run` built from that tree and the pinned LuaJIT
`96f7b297326e9fd454b7186c6858b2773f94a0dc` on `PATH`. The first four
fixtures cover empty strong metatable iteration after one default full
collection. The last two disable automatic collection with
`collectgarbage("stop")` so the weak table is still nonempty at the
observation. They save `false`, request one default full collection, then
return the saved Boolean without reading the table again. The `stop` call
is an observation condition of these fixtures, not a syntax requirement.

| Fixture (relative to the repository root) | Collection line | Strict stack | LuaJIT result |
| --- | --- | --- | --- |
| [tests/fixtures/luajit/pairs-empty-meta-after-collect-default.lua](../tests/fixtures/luajit/pairs-empty-meta-after-collect-default.lua) | `collectgarbage()` | `[Float(32.0)]` | `32` |
| [tests/fixtures/luajit/ipairs-empty-meta-after-collect-default.lua](../tests/fixtures/luajit/ipairs-empty-meta-after-collect-default.lua) | `collectgarbage()` | `[Float(2.0)]` | `2` |
| [tests/fixtures/luajit/pairs-empty-meta-refill-after-collect-nil.lua](../tests/fixtures/luajit/pairs-empty-meta-refill-after-collect-nil.lua) | `collectgarbage(nil)` | `[Float(44.0)]` | `44` |
| [tests/fixtures/luajit/ipairs-empty-meta-refill-after-collect-nil.lua](../tests/fixtures/luajit/ipairs-empty-meta-refill-after-collect-nil.lua) | `collectgarbage(nil)` | `[Float(21.0)]` | `21` |
| [tests/fixtures/luajit/strict-weak-next-local/local-before-default-collect.lua](../tests/fixtures/luajit/strict-weak-next-local/local-before-default-collect.lua) | `collectgarbage()` | `[Bool(false)]` | `false` |
| [tests/fixtures/luajit/strict-weak-next-local/local-before-nil-collect.lua](../tests/fixtures/luajit/strict-weak-next-local/local-before-nil-collect.lua) | `collectgarbage(nil)` | `[Bool(false)]` | `false` |

For each row, set `fixture` to the linked path and run:

```bash
pd-vm-compat-run "$fixture"
luajit -E -joff -e 'print(assert(loadfile(arg[1], "t"))())' - "$fixture" </dev/null
```

All six Strict runs used default fuel and the same `7e08cbd` build. All
six Strict and six pinned LuaJIT executions exited 0 with empty stderr.
These CLI comparisons check the listed results. The archived same-VM
regressions separately checked collection completion before iteration and
weak-entry clearing without changing the saved Boolean.

### Terminal large step with a decimal integer or string

Run the two fixtures from the repository root with the `35b8ba7`-bound
Strict CLI and pinned LuaJIT on `PATH`:

```bash
for fixture in \
  "$PWD/tests/fixtures/luajit/strict-terminal-large-step.lua" \
  "$PWD/tests/fixtures/luajit/strict-terminal-large-step-string.lua"; do
  pd-vm-compat-run "$fixture"
  pd-vm-compat-run --fuel 1 "$fixture"
  luajit -E -joff -e 'print(assert(loadfile(arg[1], "t"))())' - "$fixture" </dev/null
done
```

| Fixture | Sole statement | Strict stack (default and `--fuel 1`) | Pinned LuaJIT |
| --- | --- | --- | --- |
| [Decimal integer](../tests/fixtures/luajit/strict-terminal-large-step.lua) | `return collectgarbage('step', 1024)` | `[Bool(true)]` | `true` |
| [Decimal string](../tests/fixtures/luajit/strict-terminal-large-step-string.lua) | `return collectgarbage('step', '1024')` | `[Bool(true)]` | `true` |

All six source invocations exited 0 with empty stderr. Each `--fuel 1` run
printed four fuel-recharge notices before Halt. The [same-VM regressions](../tests/compiler/compiler_luajit_gc_tests.rs)
separately check one step call, its numeric or string argument, the empty
root packet, and the Boolean at the host return and at Halt. The archived
compile-only controls preserve refusals for other strings, including
`'0x400'`, `'+1024'` and `' 1024 '`, and for adding a statement before the
return. Those controls were not run for this documentation update. Agreement
here is about the completion result of the first step in these fresh chunks,
not about arbitrary step budgets, collector timing, or general numeric-string
coercion.

### Retained comparisons

The ten examples in the next table and the fixed pair below retain their
results from the 51-file snapshot (22 Strict executions across default fuel
and `--fuel 1`, and 11 LuaJIT executions). The weak-cycle fixture also exists
on the accepted baseline.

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

In the fixed two-file runner, the module's required collection before returning
its table and the caller's optional collection after the first request alias
leaves scope accept direct `collectgarbage()` and `collectgarbage(nil)` in
addition to `collectgarbage('collect')`. The default spellings require the
unshadowed builtin in the implicit environment. All three spellings use the
same full collector and preserve the original cached table. No new collection
positions or other option forms are admitted by this change.
