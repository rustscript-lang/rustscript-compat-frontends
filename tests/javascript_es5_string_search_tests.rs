//! `String.prototype.search` in the admitted `/a/` and `/a/g` RegExp domain.
//!
//! The frontend admits the `/a/` and `/a/g` literal values, whose private
//! brand is the node kind their allocators write, so this module pins that
//! domain: the first match offset from UTF-16 index zero for both forms,
//! `-1` when there is no match, and the managed TypeError for every argument
//! that is not an admitted RegExp value (including a String, a Number, a
//! missing argument, an ordinary object, an Array, a TypedArray view, an
//! ArrayBuffer and a null receiver). Search never reads the private
//! lastIndex cell for its start: a global hit preserves the state left by
//! receiver conversion, a global miss resets it to zero after the kernel,
//! and a non-global result never writes it. The brand survives every public
//! own-row mutation: deleting or overwriting `test`/`exec`, and adding
//! further rows, all still match, while a copy of the `test` row on an
//! ordinary object does not. The upstream MicroQuickJS differential for the
//! global forms is witnessed by the `shared` cases in
//! `javascript_es5_regexp_tests` and by the indirect-eval Micro observations
//! recorded for this module's sources.
use vm::{Value, VmStatus};

fn compile(source: &str) -> vm::Vm {
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| panic!("production compilation refused; guest_invocations=0 source={source:?} error={error:?}"));
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    machine
}

fn assert_boolean(source: &str, expected: bool) {
    let mut machine = compile(source);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted, "source={source}");
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion source={source} value={value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(2)), "source={source}");
    assert_eq!(
        fields.get(&Value::string("flag")),
        Some(&Value::Bool(expected)),
        "source={source}"
    );
}

/// `"abc".search(/a/)` is `0`, `"ba".search(/a/)` is `1`, and a subject without
/// the admitted `/a/` character is `-1`. The value is the ES5 number offset,
/// never a Boolean, and the public length is 1.
#[test]
fn micro_string_search_returns_first_match_offsets() {
    let source = concat!(
        "var a=\"abc\".search(/a/);",
        "var b=\"ba\".search(/a/);",
        "var c=\"xyz\".search(/a/);",
        "var d=\"\".search(/a/);",
        "var e=\"aXa\".search(/a/);",
        "var r=/a/;",
        "var f=\"abc\".search(r);",
        "var g=\"abc\".search.length;",
        "var h=typeof \"abc\".search;",
        "a===0&&b===1&&c===-1&&d===-1&&e===0&&f===0&&g===1&&h===\"function\";"
    );
    assert_boolean(source, true);
}

/// The offset is a UTF-16 index: the astral `😀` occupies two units, and a
/// lone surrogate occupies one, exactly like the upstream kernel.
#[test]
fn micro_string_search_offsets_are_utf16_units() {
    let source = concat!(
        "var a=\"😀a\".search(/a/);",
        "var b=\"\\uD800a\".search(/a/);",
        "var c=\"a😀\".search(/a/);",
        "a===2&&b===1&&c===0;"
    );
    assert_boolean(source, true);
}

/// A global `/a/g` hit starts at UTF-16 index zero whatever `lastIndex`
/// holds, returns that first offset, and preserves the private state exactly
/// as it stands after receiver conversion.
#[test]
fn micro_string_search_global_hit_preserves_lastindex() {
    let source = concat!(
        "var r=/a/g;",
        "r.lastIndex=2;",
        "var a=\"aXaXa\".search(r);",
        "var afterA=r.lastIndex;",
        "var q=/a/g;",
        "q.lastIndex=999;",
        "var b=\"ba\".search(q);",
        "var afterB=q.lastIndex;",
        "a===0&&afterA===2&&b===1&&afterB===999;"
    );
    assert_boolean(source, true);
}

/// A global `/a/g` miss returns `-1`, starts from zero, and writes zero into
/// the private lastIndex cell after the kernel, whatever nonzero state the
/// receiver conversion left behind.
#[test]
fn micro_string_search_global_miss_resets_lastindex() {
    let source = concat!(
        "var r=/a/g;",
        "r.lastIndex=5;",
        "var a=\"xb\".search(r);",
        "var afterA=r.lastIndex;",
        "var q=/a/g;",
        "q.lastIndex=999;",
        "var b=\"\".search(q);",
        "var afterB=q.lastIndex;",
        "a===-1&&afterA===0&&b===-1&&afterB===0;"
    );
    assert_boolean(source, true);
}

/// Global state machine around `search`, split into short fixtures: a
/// fresh instance starts at zero, and a preset positive state reads
/// 2→0→0 across hit→miss→hit.
#[test]
fn micro_string_search_global_default_and_sequence() {
    let source = concat!(
        "var fresh=/a/g;",
        "var freshHit=\"ba\".search(fresh);",
        "var freshAfterHit=fresh.lastIndex;",
        "var freshMiss=\"xb\".search(fresh);",
        "var freshAfterMiss=fresh.lastIndex;",
        "var r=/a/g;",
        "r.lastIndex=2;",
        "var hit1=\"aXa\".search(r);",
        "var afterHit1=r.lastIndex;",
        "var miss=\"xb\".search(r);",
        "var afterMiss=r.lastIndex;",
        "var hit2=\"ba\".search(r);",
        "var afterHit2=r.lastIndex;",
        "freshHit===1&&freshAfterHit===0&&freshMiss===-1&&freshAfterMiss===0",
        "&&hit1===0&&afterHit1===2&&miss===-1&&afterMiss===0&&hit2===1&&afterHit2===0;"
    );
    assert_boolean(source, true);
}

/// A preset negative state survives a global hit untouched and is reset by
/// a global miss, exactly like a positive preset.
#[test]
fn micro_string_search_global_negative_state() {
    let source = concat!(
        "var neg=/a/g;",
        "neg.lastIndex=-5;",
        "var negHit=\"ba\".search(neg);",
        "var afterNegHit=neg.lastIndex;",
        "var negMiss=\"xb\".search(neg);",
        "var afterNegMiss=neg.lastIndex;",
        "negHit===1&&afterNegHit===-5&&negMiss===-1&&afterNegMiss===0;"
    );
    assert_boolean(source, true);
}

/// Two global instances keep independent private cells: resetting one by a
/// miss leaves the other's preset untouched.
#[test]
fn micro_string_search_global_two_instances_independent() {
    let source = concat!(
        "var one=/a/g;",
        "one.lastIndex=2;",
        "var two=/a/g;",
        "two.lastIndex=5;",
        "var oneMiss=\"xb\".search(one);",
        "var afterOneMiss=one.lastIndex;",
        "var twoState=two.lastIndex;",
        "oneMiss===-1&&afterOneMiss===0&&twoState===5;"
    );
    assert_boolean(source, true);
}

/// Global offsets are UTF-16 units, exactly like the non-global kernel: an
/// astral character occupies two units and each lone surrogate one, for a
/// hit that preserves a preset state and for a miss that resets it.
#[test]
fn micro_string_search_global_utf16_offsets() {
    let source = concat!(
        "var a=/a/g;",
        "a.lastIndex=3;",
        "var atAstral=\"😀a\".search(a);",
        "var afterAstral=a.lastIndex;",
        "var b=/a/g;",
        "b.lastIndex=2;",
        "var atHigh=\"\\uD800a\".search(b);",
        "var afterHigh=b.lastIndex;",
        "var c=/a/g;",
        "c.lastIndex=2;",
        "var atLow=\"\\uDC00a\".search(c);",
        "var afterLow=c.lastIndex;",
        "var d=/a/g;",
        "d.lastIndex=4;",
        "var missAstral=\"😀b\".search(d);",
        "var afterMissAstral=d.lastIndex;",
        "atAstral===2&&afterAstral===3&&atHigh===1&&afterHigh===2",
        "&&atLow===1&&afterLow===2&&missAstral===-1&&afterMissAstral===0;"
    );
    assert_boolean(source, true);
}

/// Public `exec`/`test` own rows are never invoked by `search`: replacing
/// both with throwing functions whose `this`-counter would rise on any call
/// still yields the real kernel offsets and state effects, and the counter
/// read back on the instance stays at zero on hit and on miss.
#[test]
fn micro_string_search_global_ignores_public_test_exec_overrides() {
    let source = concat!(
        "var r=/a/g;",
        "r.lastIndex=2;",
        "r.calls=0;",
        "r.exec=function(s){\"use strict\";this.calls=this.calls+1;throw 9;};",
        "r.test=function(s){\"use strict\";this.calls=this.calls+1;throw 9;};",
        "var hit=\"baXa\".search(r);",
        "var afterHit=r.lastIndex;",
        "var miss=\"xb\".search(r);",
        "var afterMiss=r.lastIndex;",
        "var calls=r.calls;",
        "hit===1&&afterHit===2&&miss===-1&&afterMiss===0&&calls===0;"
    );
    assert_boolean(source, true);
}

/// `search` shares the one private cell with global `test`/`exec`:
/// `test` advances it and a following search hit preserves the advanced
/// value, an `exec` miss clears it and a following search starts from zero,
/// and a search hit leaves a preset the following `test` resumes from.
#[test]
fn micro_string_search_global_mixed_test_exec_interleaving() {
    let source = concat!(
        "var r=/a/g;",
        "r.lastIndex=2;",
        "var t=r.test(\"aXaXa\");",
        "var afterT=r.lastIndex;",
        "var hit=\"aXaXa\".search(r);",
        "var afterHit=r.lastIndex;",
        "var m=r.exec(\"bbb\");",
        "var afterM=r.lastIndex;",
        "var afterReset=\"ba\".search(r);",
        "var afterResetState=r.lastIndex;",
        "var t2=r.test(\"aXa\");",
        "var afterT2=r.lastIndex;",
        "var q=/a/g;",
        "q.lastIndex=2;",
        "var qHit=\"aXaXa\".search(q);",
        "var afterQHit=q.lastIndex;",
        "var qTest=q.test(\"aXaXa\");",
        "var afterQTest=q.lastIndex;",
        "t===true&&afterT===3&&hit===0&&afterHit===3&&m===null&&afterM===0",
        "&&afterReset===1&&afterResetState===0&&t2===true&&afterT2===1",
        "&&qHit===0&&afterQHit===2&&qTest===true&&afterQTest===3;"
    );
    assert_boolean(source, true);
}

/// Receiver conversion runs exactly once, in method-call form, before any
/// state effect: a conversion that rewrites `lastIndex` is preserved on a
/// hit and cleared on a miss, and a conversion that throws propagates the
/// original thrown value with the preset state untouched.
#[test]
fn micro_string_search_global_receiver_conversion() {
    let source = concat!(
        "var r=/a/g;",
        "r.lastIndex=2;",
        "var counter={n:0,toString:function(){\"use strict\";this.n=this.n+1;return \"baa\";}};",
        "counter.search=String.prototype.search;",
        "var counted=counter.search(r);",
        "var afterCounted=r.lastIndex;",
        "var counterCalls=counter.n;",
        "var mutHit=/a/g;",
        "mutHit.lastIndex=2;",
        "var hitter={toString:function(){\"use strict\";this.target.lastIndex=7;return \"baa\";}};",
        "hitter.target=mutHit;",
        "hitter.search=String.prototype.search;",
        "var hit=\"\";",
        "hit=hitter.search(mutHit);",
        "var afterHit=mutHit.lastIndex;",
        "var mutMiss=/a/g;",
        "mutMiss.lastIndex=2;",
        "var misser={toString:function(){\"use strict\";this.target.lastIndex=7;return \"bbb\";}};",
        "misser.target=mutMiss;",
        "misser.search=String.prototype.search;",
        "var miss=misser.search(mutMiss);",
        "var afterMiss=mutMiss.lastIndex;",
        "var abrupt=/a/g;",
        "abrupt.lastIndex=3;",
        "var marker={tag:1};",
        "var same=false;",
        "var thrower={toString:function(){\"use strict\";throw this.payload;}};",
        "thrower.payload=marker;",
        "thrower.search=String.prototype.search;",
        "try{thrower.search(abrupt);}catch(conversionError){same=conversionError===marker;}",
        "counted===1&&afterCounted===2&&counterCalls===1",
        "&&hit===1&&afterHit===7&&miss===-1&&afterMiss===0",
        "&&same===true&&abrupt.lastIndex===3;"
    );
    assert_boolean(source, true);
}

/// Every argument that is not an admitted RegExp value raises the managed
/// TypeError: a String, a Number, a missing argument, `undefined`, and an
/// ordinary object. The borrowed function called with a null receiver also
/// raises: `Function.prototype.call`'s existing one-argument gate forwards
/// no argument, and the adapter's own nullish receiver check is the same
/// TypeError MicroQuickJS raises there.
#[test]
fn micro_string_search_non_regexp_arguments_raise_type_errors() {
    let source = concat!(
        "var t=0;",
        "try{\"abc\".search(\"b\");}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "try{\"abc\".search(1);}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "try{\"abc\".search();}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "try{\"abc\".search(undefined);}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "try{\"abc\".search({});}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "var f=\"abc\".search;",
        "try{f.call(null);}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "try{f.call(null,\"a\");}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "t===7;"
    );
    assert_boolean(source, true);
}

/// Arrays, TypedArray views and ArrayBuffer backings are OBJECT-tagged but not
/// the admitted literal. They must reach the managed TypeError through the
/// brand rejection instead of an internal kind assertion.
#[test]
fn micro_string_search_array_like_arguments_raise_type_errors() {
    let source = concat!(
        "var t=0;",
        "var view1=new Uint8Array(1);",
        "try{\"abc\".search([]);}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "try{\"abc\".search([\"a\"]);}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "try{\"abc\".search(view1);}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "try{\"abc\".search(new ArrayBuffer(1));}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "t===4;"
    );
    assert_boolean(source, true);
}

/// The brand is the private node kind the admitted literal's allocator
/// writes, not the copyable public `test` row. Deleting `test`, overwriting
/// it and adding further rows all keep the identity; a plain object that
/// copies `test` still raises the managed TypeError.
#[test]
fn micro_string_search_regexp_brand_survives_public_row_mutation() {
    let source = concat!(
        "var t=0;",
        "var r=/a/;",
        "delete r.test;",
        "if(\"abc\".search(r)===0)t=t+1;",
        "var q=/a/;",
        "q.test=5;",
        "if(\"ba\".search(q)===1)t=t+1;",
        "var s=/a/;",
        "s.extra=1;",
        "if(\"xyz\".search(s)===-1)t=t+1;",
        "var o={test:s.test};",
        "try{\"abc\".search(o);}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "t===4;"
    );
    assert_boolean(source, true);
}

/// A source that only spells `search` inside function bodies still installs
/// the gated prototype row and returns the real offsets.
#[test]
fn micro_string_search_function_body_gate_installs_row() {
    let source = concat!(
        "function f(s){return s.search(/a/);}",
        "var g=function(s){return s.search(/a/);};",
        "f(\"abc\")===0&&f(\"ba\")===1&&f(\"xyz\")===-1&&g(\"aXa\")===0;"
    );
    assert_boolean(source, true);
}

/// A source whose only spelling of `search` is a `new` construction argument
/// still installs the gated prototype row: the construction argument is an
/// ordinary expression, and the admitted `ArrayBuffer` byte length is the real
/// offset 1. Without the `new`-argument scan the call would reach an
/// uninstalled row and throw instead of producing the length.
#[test]
fn micro_string_search_new_argument_gate_installs_row() {
    let source = "new ArrayBuffer(\"ba\".search(/a/)).byteLength===1;";
    assert_boolean(source, true);
}

/// A source whose only spelling of `search` is the computed key of an
/// assignment target still installs the gated prototype row, so the public
/// method returns the real offset after the store. Any runtime observation of
/// the installed row has to spell the name again, so the row-installation half
/// of this position is pinned exactly by the paired budget witness in
/// `string_search_row_budget_and_gating`; the offset is pinned here.
#[test]
fn micro_string_search_assignment_computed_key_gate_installs_row() {
    let source = concat!(
        "var o={};",
        "o[\"search\"]=0;",
        "o[\"search\"]===0&&\"ba\".search(/a/)===1;"
    );
    assert_boolean(source, true);
}

/// A source whose only spelling of `search` is a function-body `Update` still
/// installs the gated prototype row; the update keeps its real numeric result
/// and the public method returns the real offset.
#[test]
fn micro_string_search_function_body_update_gate_installs_row() {
    let source = concat!(
        "function bump(o){o.search++;}",
        "var o={search:0};",
        "bump(o);",
        "o.search===1&&\"ba\".search(/a/)===1;"
    );
    assert_boolean(source, true);
}

/// Patterns outside the admitted single-character literal domain stay refused
/// at the existing admission boundary: `/ab/` is not a literal this frontend
/// publishes at all, so it is refused before the realm is built. This is the
/// same refusal every multi-character regexp takes, not a `search`-specific
/// branch.
#[test]
fn micro_string_search_other_patterns_stay_outside_the_domain() {
    let source = "\"abc\".search(/ab/);";
    match pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source) {
        Ok(_) => panic!("only admitted single-character literals may reach String.prototype.search"),
        Err(error) => assert!(
            format!("{error:?}")
                .contains("unsupported JavaScript ES5 P0 primitive expression"),
            "expected the existing literal refusal, got {error:?}"
        ),
    }
}
