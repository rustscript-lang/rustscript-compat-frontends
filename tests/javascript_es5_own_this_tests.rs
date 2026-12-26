//! CEW-54 witnesses: own `this` in non-strict source functions.
//!
//! Contract (evidence/es5-own-this-design.md §5): `this` is the receiver the
//! call form delivered, *verbatim* — `undefined` for a bare call, the base of a
//! method call, the `thisArg` of `.call`/`.apply`, the fresh instance of `new`,
//! the `pending_receiver` of a `Function`-made function. No ToObject box and no
//! global substitution: the pin's `Function("return this").call(42)` answers
//! `42`, so identity is pin parity, not a compromise. Consequences that follow
//! from that and are deliberately not asserted as ES5 answers:
//!
//! * `typeof this` with a primitive receiver answers `"number"`/`"string"`, not
//!   `"object"` (ES5 10.4.3 ToObject would box it);
//! * a receiver-less `this.k = v` is a *catchable TypeError*, never an implicit
//!   write to the global object (fail-closed; W4b, W10);
//! * a `this` value copied into a binding takes the general Put contract, so
//!   `var t=this; t.k=1` throws on a primitive receiver (fail-closed; W12);
//! * a sloppy write through a syntactically-`this` base on a primitive receiver
//!   is a silent no-op (ES5 8.7.2's discarded ToObject temporary; W8b-W8e),
//!   while every non-`this` base keeps the historical TypeError (W11).
//!
//! Harness: identical to `tests/javascript_es5_function_runtime_tests.rs`
//! (`execute()` + `assert_guest_bool`), so a case that compiles but answers a
//! non-Boolean or faults fails here rather than silently.

use pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_eval_source;
use vm::{Value, Vm, VmStatus};

fn execute(source: &str) -> Value {
    let source = source.to_owned();
    std::thread::Builder::new()
        .stack_size(33_554_432)
        .spawn(move || {
            let mut machine: Vm = compile_javascript_es5_eval_source(&source)
                .unwrap_or_else(|error| panic!("source must compile: {source}\n{error:?}"));
            machine.set_jit_config(vm::JitConfig {
                enabled: false,
                ..*machine.jit_config()
            });
            machine.set_fuel(80_000_000);
            let status = machine.run().unwrap_or_else(|error| {
                panic!("guest execution: {error:?}; stack={:?}", machine.stack())
            });
            assert_eq!(status, VmStatus::Halted, "{source}");
            machine.stack().last().expect("completion value").clone()
        })
        .unwrap()
        .join()
        .unwrap()
}

fn assert_guest_bool(source: &str, expected: bool) {
    let result = execute(source);
    let Value::Map(ref fields) = result else {
        panic!("boxed Boolean result: {result:?}");
    };
    assert_eq!(
        fields.get(&Value::string("tag")),
        Some(&Value::Int(2)),
        "{source} => {result:?}"
    );
    assert_eq!(
        fields.get(&Value::string("flag")),
        Some(&Value::Bool(expected)),
        "{source}"
    );
}

/// W1: a source method reads the receiver the method call handed it
/// (`lowerer.rs` `bind_temp(base.expr)`), through the member read route.
#[test]
fn w1_method_call_reads_the_receiver() {
    assert_guest_bool("var o={k:9};o.m=function(){return this.k;};o.m()===9", true);
}

/// W2: a source method writes into that receiver. This is the S1 mode-1 site
/// on an OBJECT base, i.e. it proves the mode does not disturb the ordinary
/// store.
#[test]
fn w2_method_call_writes_the_receiver() {
    assert_guest_bool("var o={};o.m=function(){this.k=1;};o.m();o.k===1", true);
}

/// W3: `new` hands the fresh instance as the receiver (pin parity: the pin's
/// `function F(){this.y=7;} new F().y` answers `7`).
#[test]
fn w3_construct_write_lands_on_the_instance() {
    assert_guest_bool("function F(){this.y=7;}new F().y===7", true);
}

/// W4: a bare call hands the realm `undefined`, and identity `this` is *not*
/// the global object — so a receiver-less property write is a catchable
/// TypeError rather than an implicit global write (fail-closed, §5.2 option (A)).
#[test]
fn w4_bare_call_receiver_is_undefined() {
    assert_guest_bool("function f(){return typeof this;}f()==='undefined'", true);
    assert_guest_bool(
        "function g(){try{this.k=1;return 'ok';}catch(e){return e.name;}}g()==='TypeError'",
        true,
    );
}

/// W7: a nested activation has its *own* receiver slot, seeded by its own call
/// form — here a bare call, so it is empty even though the outer body was
/// called with an object.
#[test]
fn w7_nested_activation_has_its_own_receiver() {
    assert_guest_bool(
        "function o(){function i(){return this;}return i();}o.call({a:1})===undefined",
        true,
    );
    // Counter-witness through a real method base: the same nested body answers
    // the object when the call form supplies one.
    assert_guest_bool(
        "function o(){function i(){return this;}var x={z:1};x.m=i;return x.m();}o().z===1",
        true,
    );
}

/// W8: compound/update share one Put (S5) with the same mode, on an object
/// receiver (`this.k += 1` reads once, computes, writes once, then `this.k++`).
#[test]
fn w8_compound_and_update_on_an_object_receiver() {
    assert_guest_bool("var o={k:1};o.m=function(){this.k+=1;this.k++;};o.m();o.k===3", true);
}

/// W8b: the same S5 site on a *primitive* receiver is a silent no-op (ES5
/// 8.7.2's discarded temporary wrapper), only reachable after the mode-1 arm.
#[test]
fn w8b_compound_on_a_primitive_receiver_is_a_no_op() {
    assert_guest_bool("var f=Function(\"this.k+=1;return 1\");f.call(42)===1", true);
}

/// W8c: the sealed open-computed store (S4) on a `Function`-constructed
/// function whose receiver is a primitive. The store lands on the discarded
/// wrapper, so the body's own completion is unaffected.
///
/// This case also pins the *fragment-side* split reservation. An unresolved
/// computed key conservatively selects `String.prototype.split` (`("abc")[k]`
/// with `k === "split"` is a real read), and a fragment cannot reserve that
/// triple itself: it addresses only the permanent-frame entries the enclosing
/// realm published, and `root_layout` publishes `split_template` as `-1` for a
/// realm that never selected split. Measured before the gate
/// (`prelude::intrinsics::string_split_selected`) the body fragment compile
/// refused with `the private InternalError constructor requires the split
/// reservation`; `function_construct` answered `-1`, the guest turned that into
/// the construction-time `SyntaxError`, and because the construction sits
/// outside the `try` the run ended at the script's uncaught throw — the
/// recorded `HostError("uncaught JavaScript throw")` of this witness, for *any*
/// receiver, which is why the failure was never about the receiver at all.
///
/// The second row is the other arm of that gate: when the enclosing realm does
/// select split, its layout publishes real indices and the fragment body must
/// still lower the same store (the gate must not over-skip). The third row is
/// the same fragment site on an OBJECT receiver: mode 1 must leave the
/// ordinary store untouched.
#[test]
fn w8c_computed_key_write_on_a_primitive_receiver_is_a_no_op() {
    assert_guest_bool("var f=Function(\"var x='k';this[x]=1;return 7\");f.call(42)===7", true);
    assert_guest_bool(
        "'a,b'.split(',').length===2&&Function(\"var x='k';this[x]=1;return 7\").call(42)===7",
        true,
    );
    assert_guest_bool(
        "var g=Function(\"var x='k';this[x]=1;return 7\");var o={};g.call(o);o.k===1",
        true,
    );
}

/// W8d: a computed-key `for-of` head (S3/S1) on a `Function`-constructed
/// body with a primitive receiver. Same fragment compile as W8c (the `for-of`
/// target is the same open-computed key), so this pins the same gate from the
/// second lowering entry point.
#[test]
fn w8d_computed_for_of_head_on_a_primitive_receiver_is_a_no_op() {
    assert_guest_bool(
        "var h=Function(\"var x='k';for(this[x] of [1]){}return 7\");h.call(42)===7",
        true,
    );
}

/// W8e: a named `for-of` target write (S2, `put_member_slot`) on a primitive
/// receiver; each iteration stores into a discarded wrapper.
#[test]
fn w8e_for_of_target_on_a_primitive_receiver_is_a_no_op() {
    assert_guest_bool("var i=Function(\"for(this.k of [1,2]){}return 7\");i.call(42)===7", true);
}

/// W9: strict semantics are untouched — identity `this` in a strict body, and a
/// strict primitive write keeps the TypeError (the mode-1 arm consults
/// `reference.strict`, published from `enclosing_strict`).
#[test]
fn w9_strict_bodies_keep_identity_and_throw_on_primitive_writes() {
    assert_guest_bool("function f(){'use strict';return this;}f.call(42)===42", true);
    assert_guest_bool(
        "var ok=false;try{(function(){'use strict';this.k=1;}).call(42);}catch(e){ok=e.name==='TypeError';}ok",
        true,
    );
}

/// W10: a receiver-less `this` cannot see the script's bindings, so it is not
/// the global object (§5.2 option (A); under option (B) this answers `"7"`).
#[test]
fn w10_receiver_less_this_is_not_the_global_object() {
    assert_guest_bool(
        "var g=7;function h(){try{return String(this.g);}catch(e){return e.name;}}h()==='TypeError'",
        true,
    );
}

/// W11: the general Put is unchanged (the blocker-B1 guard).
///
/// The first row is the pinned `.length=` floor: it is raised by
/// `emit_array_length_store`'s own receiver-tag guard *before* any helper call,
/// so it stays green under either design and is a floor, not a discriminator.
///
/// The second row is the mode-0 discriminator. Design revision 2 proposed a
/// `Kind::Dynamic` base (`g().k = 1`) for it; measured, that shape never
/// reaches the helper at all — `lower_property_assignment` asserts
/// `tag(base) == OBJECT` after the store for every `Kind::Dynamic` base
/// (`lowerer.rs`, the `left.kind == Kind::Dynamic` arm), so a primitive-at-
/// runtime dynamic base aborts the guest with `assertion failed` (pre-existing,
/// unchanged by this slice). The reachable non-`this` primitive-base write is
/// therefore a `this` value copied into a binding, whose static kind stays
/// Object and which passes mode 0 (`reference.strict` false, mode 0 → today's
/// TypeError). It is the same shape as W12; it is repeated here so the mode-0
/// contract is asserted where the mode itself is specified.
#[test]
fn w11_non_this_bases_keep_the_general_put_type_error() {
    assert_guest_bool(
        "function f(){return 'x';}var ok=false;try{f().length=1;}catch(e){ok=e.name==='TypeError';}ok",
        true,
    );
    assert_guest_bool(
        "function f(){var t=this;try{t.k=1;return 'ok';}catch(e){return e.name;}}f.call(42)==='TypeError'",
        true,
    );
}

/// W12: the aliased-`this` residual is fail-closed, not a desired answer. The
/// mode is a *syntax* decision (§6 C2.4), so a `this` copied into a binding
/// takes mode 0 and throws instead of silently no-opping. Recorded as a
/// divergence in §11, pinned here so it cannot regress silently.
#[test]
fn w12_aliased_this_stays_fail_closed() {
    assert_guest_bool(
        "function f(){var t=this;try{t.k=1;return 'ok';}catch(e){return e.name;}}f.call(42)==='TypeError'",
        true,
    );
}

/// W13: a strict `Function` body keeps the TypeError (the blocker-B2 guard).
/// Before C2c this passed for the wrong reason (every primitive Put threw); it
/// now passes only because `lower_foreign_function_body` publishes the wrapper's
/// own `'use strict'` directive into `enclosing_strict`.
#[test]
fn w13_strict_foreign_body_keeps_the_type_error() {
    assert_guest_bool(
        "var f=Function(\"'use strict';this.k=1;\");var ok=false;try{f.call(42);}catch(e){ok=e.name==='TypeError';}ok",
        true,
    );
    // Contrast: the same body without the directive is the mode-1 no-op, so the
    // pair discriminates the published bit rather than the helper's old shape.
    assert_guest_bool(
        "var g=Function(\"this.k=1;\");var ok=false;try{g.call(42);ok=true;}catch(e){}ok",
        true,
    );
}

/// W14: the receiver under a duplicate-formal prologue (replaces the deleted
/// open-list row; duplicate-formal *semantics* stay covered by
/// `tests/javascript_es5_duplicate_formals_tests.rs`). Bool harness only — the
/// `undefined` receiver is the documented identity divergence.
#[test]
fn w14_duplicate_formal_receiver_is_the_bare_call_receiver() {
    assert_guest_bool("function f(a,a){var t=this;return t===undefined;}f(1,7)===true", true);
}
