//! `Function(…)` construction and call on the delivered eval-fragment seam.
//!
//! Both entry forms share one guest adapter: `Function(p…)` reaches a dispatch
//! arm for the private code 378, `new Function(p…)` reaches
//! `ConstructRoute::FunctionGlobal`, and both end in
//! `compat_eval::function_construct`. Every actual is ToString'd with the realm's
//! managed conversion, the host splits/trims the joined parameter text, and
//! the body is compiled as an appended fragment whose entry *is* the function
//! body. A JS-level call of the result re-enters that fragment through
//! `compat_eval::call_foreign`, so the receiver and the packed actuals arrive
//! through module state and `this`/formal seeding keep their existing
//! lowering.
//!
//! Recorded gaps this suite deliberately does not assert:
//!
//! * `new f()` on a `Function`-made function is the documented guest `TypeError`
//!   (fail-closed until a foreign construct arm exists), so the pin's
//!   constructed instance and any later `f.prototype` assignment fed into it
//!   stay unobservable through the construct path;
//! * `arguments` inside a body keeps the frontend's existing limited reads;
//! * own `this` inside a body is a *delivered* binding (CEW-54): the receiver
//!   arrives through `compat_eval::foreign_receiver` and the body's own
//!   `'use strict'` directive is published to `enclosing_strict`, so identity
//!   `this` is the contract in both modes — a sloppy primitive receiver is
//!   answered verbatim (`.call(42)` → `42`, pin §2.2) and a strict one keeps
//!   the TypeError for a primitive property write;
//! * the inherited `Function.prototype.prototype` accessor never sees a
//!   `Function`-made receiver any more: the own row answers every read and is
//!   non-configurable, so no `delete` can reach the accessor's foreign-node
//!   `undefined` answer, and that answer stays unasserted.
//!
//! The own `prototype` row, its `constructor` back-link, the per-construction
//! identity and the ES5 `writable/non-enumerable/non-configurable` attribute
//! trio are all real row cells here — see the F2 witnesses below, which read
//! them through `hasOwnProperty`, `Object.keys`,
//! `Object.getOwnPropertyDescriptor`, `delete` and `getPrototypeOf` rather
//! than through any lazily materialized accessor.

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

/// F1: the call form answers the body's value with the actual bound to its
/// formal.
#[test]
fn function_constructor_call_returns_the_body_value() {
    assert_guest_bool("(Function('a','return a')(7))===7", true);
}

/// F1b: the construct form reaches construction. The construction result is
/// the function itself (an object is returned as-is, never an instance).
#[test]
fn function_constructor_new_form_constructs() {
    assert_guest_bool("(new Function('return 2')())===2", true);
    // CEW-54: an own-`this` body in the construct form compiles now, so the
    // construction answers a function instead of a catchable refusal. That
    // exact pin shape is `function_constructor_new_form_own_this_body_matches_pin`.
    assert_guest_bool("typeof new Function('this.k=1;')==='function'", true);
    // A body that is genuinely invalid stays a catchable realm error through
    // the construct form's adapter.
    assert_guest_bool(
        "var e=false;try{new Function('return )');}catch(x){e=true;}e",
        true,
    );
}

/// F1b (own-`this` split): the pin's `new Function('this.k=1;')` answers a
/// function because its body assigns `this`. CEW-54 delivers that: the receiver
/// arrives through `compat_eval::foreign_receiver` and the body's identity
/// `this` write targets the wrapper's own receiver slot, so the construction
/// succeeds and answers a function. No instance is observed here — `new f()` on
/// the *result* stays the recorded foreign-construct `TypeError` (R12).
#[test]
fn function_constructor_new_form_own_this_body_matches_pin() {
    assert_guest_bool("typeof new Function('this.k=1;')==='function'", true);
}

/// F2: a construction-time syntax error is a *catchable* realm error, never a
/// fatal run — the mirror of `load`, whose compile refusal stays fatal.
#[test]
fn function_constructor_syntax_error_is_catchable() {
    assert_guest_bool("var e=false;try{Function('return )');}catch(x){e=true;}e", true);
    // An invalid formal name is refused by the same compile path: the number
    // is ToString'd to `3` and then refused as a formal.
    assert_guest_bool("var e=false;try{Function(3,'return 7');}catch(x){e=true;}e", true);
}

/// A body that reads an enclosing *function local* is refused at construction:
/// the fragment runs on the realm and never sees the local, which is exactly
/// the pin's answer for `typeof`, and a catchable refusal for a plain read
/// (the failing name is not a global of the enclosing realm).
#[test]
fn function_body_sees_globals_not_enclosing_locals() {
    assert_guest_bool("var g=9;(Function('return g')())===9", true);
    assert_guest_bool(
        "function h(){var loc=5; return Function('return typeof loc');} (h()())==='undefined'",
        true,
    );
    assert_guest_bool(
        "var refused=false;function h(){var loc=5; return Function('return loc');}\
         try{h();}catch(x){refused=true;}refused",
        true,
    );
}

/// F2: the function owns a `prototype` data row from construction (no accessor
/// read first), its value is a fresh ordinary object with
/// `[[Prototype]] = Object.prototype`, and that object's `constructor` row
/// points back at the function itself.
#[test]
fn function_constructor_owns_a_prototype_row() {
    assert_guest_bool(
        "var f=Function('a','return a');\
         (f.hasOwnProperty('prototype'))&&('prototype' in f)&&(typeof f.prototype==='object')",
        true,
    );
    // The back-link is the function node itself, and its `name` row is the
    // pinned `anonymous`.
    assert_guest_bool(
        "var f=Function('return 1');\
         (f.prototype.constructor===f)&&(f.prototype.constructor.name==='anonymous')",
        true,
    );
    assert_guest_bool(
        "var f=Function('');\
         (Object.getPrototypeOf(f.prototype)===Object.prototype)&&\
         (f.prototype!==Function.prototype)",
        true,
    );
    // An empty-body construction owns the same shape.
    assert_guest_bool("var f=Function('');f.hasOwnProperty('prototype')", true);
}

/// F2: identity is per construction — two `Function(…)` calls never share a
/// prototype object — while one construction answers the same object for its
/// whole lifetime, including across calls of the function.
#[test]
fn function_constructor_prototype_identity_is_per_construction() {
    assert_guest_bool(
        "var a=Function('a','return a'),b=Function('a','return a');\
         (a!==b)&&(a.prototype!==b.prototype)",
        true,
    );
    assert_guest_bool("Function('').prototype!==Function('').prototype", true);
    assert_guest_bool(
        "var f=Function('a','return a');f.prototype!==Function('').prototype",
        true,
    );
    assert_guest_bool(
        "var f=Function('a','return a'),p=f.prototype;f(1);f(2);\
         (f.prototype===p)&&(f.prototype===f.prototype)",
        true,
    );
}

/// F2: the row carries the ES5 data attributes — writable, non-enumerable,
/// non-configurable — so `Object.keys` stays empty, `delete` is refused, and
/// the row survives. The `constructor` row is writable/configurable but
/// non-enumerable, so `Object.keys` of the prototype object is empty too.
#[test]
fn function_constructor_prototype_row_has_the_es5_attributes() {
    assert_guest_bool(
        "var f=Function('a','return a'),d=Object.getOwnPropertyDescriptor(f,'prototype');\
         (d.writable===true)&&(d.enumerable===false)&&(d.configurable===false)",
        true,
    );
    assert_guest_bool(
        "var f=Function('a','return a');Object.keys(f).length===0",
        true,
    );
    assert_guest_bool(
        "var f=Function('a','return a'),d=Object.getOwnPropertyDescriptor(f.prototype,'constructor');\
         (d.writable===true)&&(d.enumerable===false)&&(d.configurable===true)&&\
         (Object.keys(f.prototype).length===0)",
        true,
    );
    assert_guest_bool(
        "var f=Function('a','return a');(delete f.prototype)===false&&f.hasOwnProperty('prototype')",
        true,
    );
}

/// F3: identity, `length` from the comma-split formals, `name` `anonymous`.
#[test]
fn function_constructor_identity_and_metadata() {
    assert_guest_bool(
        "var f=Function('a','return a'),g=f;\
         (f===g)&&(f!==Function('a','return a'))&&(f.length===1)&&(f.name==='anonymous')",
        true,
    );
    assert_guest_bool("Function('a,b','return a+b').length===2", true);
    assert_guest_bool("Function('').length===0", true);
    assert_guest_bool("Function('').name==='anonymous'", true);
}

/// F4: variadic actuals, `this` from the receiver, and `.call`/`.apply`
/// forwarding every argument to a constructed function.
#[test]
fn function_constructor_this_and_call_apply() {
    assert_guest_bool("var f=Function('a','return a');(f.call(null,4))===4", true);
    assert_guest_bool("var f=Function('a','return a');(f.apply(null,[4]))===4", true);
    assert_guest_bool("var f=Function('a,b','return a+b');(f(1,2,3))===3", true);
    // A missing actual is `undefined`, not a refusal; extra ones are ignored.
    assert_guest_bool("var f=Function('a','return a');(f())===undefined", true);
    // CEW-54: a `this` read inside the body is delivered, so the pin's
    // identity receiver row is expressible; the dedicated witness is
    // `function_constructor_this_receiver_matches_pin` below.
    assert_guest_bool("var g=Function('return this');(g.call(42))===42", true);
}

/// F4 (own-`this` split): the pin's `Function('return this')` body reads the
/// receiver, and `.call(42)` answers `42` — the pin's own probe, and the
/// identity contract (no ToObject box, no global substitution). The receiver
/// reaches the body's `this` slot through `pending_receiver` /
/// `compat_eval::foreign_receiver`.
#[test]
fn function_constructor_this_receiver_matches_pin() {
    assert_guest_bool("var f=Function('return this');(f.call(42))===42", true);
}

/// F7: precedence is binding *and* spelling — a shadowed `Function` is an
/// ordinary source function, so calling it answers `undefined` instead of
/// producing a constructed function, and `new F()`/`new f()`/`new g()` stay
/// source constructions (no guest `TypeError`).
#[test]
fn function_construct_precedence_is_binding_and_spelling() {
    assert_guest_bool(
        "var Function=function(){};(Function('a','return a'))===undefined",
        true,
    );
    assert_guest_bool(
        "function F(){var q=1;}var o=new F();(typeof o)==='object'",
        true,
    );
    assert_guest_bool(
        "function f(){var z=3;}var g=function(){var w=4;};\
         (typeof new f())==='object'&&(typeof new g())==='object'",
        true,
    );
}

/// F10 (F4 stage): `new` on a `Function`-made function is the documented
/// fail-closed guest `TypeError`, not a host abort. The construction gate
/// keeps its exact `0..=255` domain until a foreign construct arm exists.
///
/// The callee here must be a formal parameter: a `new` site over any other
/// non-source value is already a *parse-time* refusal in this frontend, so the
/// runtime gate is only reachable through the dynamic-formal slice.
#[test]
fn new_on_a_constructed_function_is_the_documented_type_error() {
    assert_guest_bool(
        "function ctor(f){var t=false;try{new f();}catch(x){t=true;}return t;}\
         ctor(Function('return 1'))",
        true,
    );
}

/// F4/F2: a throw inside the body is catchable with the exact payload identity,
/// and the same constructed function can be called repeatedly.
#[test]
fn function_constructor_body_throw_is_catchable_and_exact() {
    assert_guest_bool(
        "var o={code:7},f=Function('throw o'),t=false;try{f();}catch(x){t=(x===o);}t",
        true,
    );
    assert_guest_bool(
        "var f=Function('a','return a'),n=0;n=n+f(1);n=n+f(2);n===3",
        true,
    );
}
