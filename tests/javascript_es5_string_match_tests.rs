//! `String.prototype.match` in the one admitted `/a/` RegExp domain.
//!
//! The frontend admits only the `/a/` literal value, whose private brand is
//! the node kind its allocator writes, so this module pins that limited
//! domain: a real Array whose single element is the matched substring, `null`
//! when the subject does not contain the admitted character, and the managed
//! TypeError for every first argument that is not the admitted RegExp value
//! (including a String, a Number, a missing argument, `undefined`, `null`, an
//! ordinary object, an Array, a TypedArray view and an ArrayBuffer). The
//! admitted `/a/g` literal is the global match domain, not a rejection.
//! Upstream MicroQuickJS ignores extra arguments, and so does this
//! adapter. The brand survives every public own-row mutation: deleting or
//! overwriting `test`, and adding further rows, all still match, while a copy
//! of the `test` row on an ordinary object does not.
//!
//! The upstream MicroQuickJS `6d4d7eb6` differential is recorded in the task
//! receipts (`tmp/es51-abuf176/match-probe*.log`). The result Array carries
//! the enumerable own data rows `index` and `input` after element `0`, both
//! writable and configurable; `micro_string_match_result_publishes_index_and_
//! input` pins that shape. Array `JSON.stringify` remains the documented
//! TypeError difference and is not expanded by the named rows.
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

fn assert_guest_code(source: &str, expected: f64, legend: &str) {
    let mut machine = compile(source);
    let status = machine.run().unwrap_or_else(|error| {
        panic!("guest run failed before a code completion: {error:?} source={source}");
    });
    assert_eq!(
        status,
        VmStatus::Halted,
        "source={source} stack={:?}",
        machine.stack()
    );
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion source={source} value={value:?}");
    };
    let got = match fields.get(&Value::string("number")) {
        Some(Value::Float(number)) => *number,
        other => panic!("expected numeric guest code, got {other:?} value={value:?} source={source}"),
    };
    assert!(
        !matches!(fields.get(&Value::string("tag")), Some(Value::Int(2))),
        "guest code completed as a boolean, not a number: {value:?} source={source}"
    );
    assert_eq!(
        got, expected,
        "guest code {got} want {expected} ({legend}) source={source}"
    );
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

/// `"abc".match(/a/)` is the real Array `["a"]`: length one, element `"a"`,
/// `Array.isArray` true and `typeof` object, which is the upstream shape for
/// the array half of the result. The public length is 1 and the row is a
/// real function.
#[test]
fn micro_string_match_returns_real_array() {
    let source = concat!(
        "var a=\"abc\".match(/a/);",
        "a.length===1&&a[0]===\"a\"&&Array.isArray(a)&&typeof a===\"object\"",
        "&&\"abc\".match.length===1&&typeof \"abc\".match===\"function\";"
    );
    assert_boolean(source, true);
}

/// A subject without the admitted character, and the empty String, are both
/// `null`; a subject with two occurrences reports the first match only.
#[test]
fn micro_string_match_null_and_first_match() {
    let source = concat!(
        "var a=\"xyz\".match(/a/);",
        "var b=\"\".match(/a/);",
        "var c=\"aXa\".match(/a/);",
        "a===null&&b===null&&c.length===1&&c[0]===\"a\";"
    );
    assert_boolean(source, true);
}

/// The admitted literal reached through a variable is the same brand, extra
/// arguments are ignored exactly like upstream `"abc".match(/a/, 7)`, and the
/// result length of an extra-argument call is still one.
#[test]
fn micro_string_match_regexp_variable_and_extra_arguments() {
    let source = concat!(
        "var r=/a/;",
        "var a=\"abc\".match(r);",
        "var b=\"abc\".match(/a/,7);",
        "a[0]===\"a\"&&b.length===1&&b[0]===\"a\";"
    );
    assert_boolean(source, true);
}

/// The matched element is a real managed String produced from the admitted
/// UTF-16 units: it concatenates and compares like any other String, and the
/// astral receiver still locates the admitted ASCII unit.
#[test]
fn micro_string_match_element_is_a_real_string() {
    let source = concat!(
        "var a=\"😀a\".match(/a/);",
        "var b=\"\\uD800a\".match(/a/);",
        "var c=\"aa\".match(/a/);",
        "a[0]===\"a\"&&typeof a[0]===\"string\"&&a[0]+\"!\"===\"a!\"",
        "&&b[0]===\"a\"&&c[0]===\"a\"&&c.length===1",
        "&&\"😀\".match(/a/)===null&&\"😀a😀\".match(/a/)[0]===\"a\";"
    );
    assert_boolean(source, true);
}

/// The result is a fresh Array per call and never aliases the receiver or the
/// literal: two calls produce distinct objects with independent elements.
#[test]
fn micro_string_match_result_is_fresh_per_call() {
    let source = concat!(
        "var r=/a/;",
        "var a=\"abc\".match(r);",
        "var b=\"abc\".match(r);",
        "a!==b&&a[0]===b[0]&&a.length===b.length;"
    );
    assert_boolean(source, true);
}

/// The admitted match result is the real Array plus the enumerable own data
/// rows `index` and `input`, in that insertion order after element `0`.
#[test]
fn micro_string_match_result_publishes_index_and_input() {
    let source = concat!(
        "var m=\"ba\".match(/a/);",
        "m!==null&&m.length===1&&m[0]===\"a\"&&m.index===1&&typeof m.index===\"number\"",
        "&&m.input===\"ba\"&&typeof m.input===\"string\"",
        "&&Object.keys(m).join(\",\")===\"0,index,input\"",
        "&&m.hasOwnProperty(\"0\")&&m.hasOwnProperty(\"index\")&&m.hasOwnProperty(\"input\");"
    );
    assert_boolean(source, true);
}

/// UTF-16 positions: prefix hit reports 0, mid-string hit reports its unit
/// offset, an astral pair counts as two units, and a miss stays `null`.
#[test]
fn micro_string_match_index_positions_utf16() {
    let source = concat!(
        "var a=\"abc\".match(/a/);var b=\"ba\".match(/a/);var c=\"😀a\".match(/a/);",
        "a.index===0&&a.input===\"abc\"&&b.index===1&&c.index===2",
        "&&c.input.length===3&&c.input===\"😀a\"&&\"zzz\".match(/a/)===null;"
    );
    assert_boolean(source, true);
}

/// Lone surrogates count as ordinary units: a lone high surrogate before the
/// hit reports index 1 and a lone low surrogate after it reports index 0.
#[test]
fn micro_string_match_index_lone_surrogates() {
    let source = concat!(
        "var a=\"\\uD800a\".match(/a/);var b=\"a\\uDC00\".match(/a/);",
        "a.index===1&&a.input.length===2&&b.index===0&&b.input.length===2;"
    );
    assert_boolean(source, true);
}

/// Both named rows are ordinary writable, configurable data rows: assignment
/// sticks, deletion removes them, and the key list falls back to `0` only.
#[test]
fn micro_string_match_index_input_writable_and_configurable() {
    let source = concat!(
        "var m=\"ba\".match(/a/);m.index=9;m.input=\"x\";",
        "var w=m.index===9&&m.input===\"x\";",
        "var d=(delete m.index)===true&&(delete m.input)===true;",
        "w&&d&&m.index===undefined&&m.input===undefined&&Object.keys(m).join(\",\")===\"0\";"
    );
    assert_boolean(source, true);
}

/// Two calls return distinct result objects whose named rows mutate
/// independently.
#[test]
fn micro_string_match_results_are_distinct_objects() {
    let source = concat!(
        "var r=/a/;var a=\"ba\".match(r);var b=\"ba\".match(r);a.index=9;a.input=\"x\";",
        "a!==b&&b.index===1&&b.input===\"ba\"&&a[0]===b[0];"
    );
    assert_boolean(source, true);
}

/// `String.match` never dispatches through the guest-visible `exec`/`test`
/// rows: replacing both with throwing functions changes nothing.
#[test]
fn micro_string_match_ignores_exec_and_test_overrides() {
    let source = concat!(
        "var r=/a/;r.exec=function(x){throw \"bad\";};r.test=function(x){throw \"bad\";};",
        "var m=\"ba\".match(r);",
        "m!==null&&m[0]===\"a\"&&m.index===1&&m.input===\"ba\";"
    );
    assert_boolean(source, true);
}

/// Non-global state is neither read nor written: a seeded `lastIndex` cell
/// stays put and every match still starts at zero.
#[test]
fn micro_string_match_nong_lastindex_ignored_and_unchanged() {
    let source = concat!(
        "var r=/a/;r.lastIndex=1;var m=\"aa\".match(r);var n=\"ba\".match(r);",
        "m.index===0&&n.index===1&&r.lastIndex===1;"
    );
    assert_boolean(source, true);
}

/// An object receiver inside the existing conversion domain is converted
/// exactly once, and `input` is that converted string.
#[test]
fn micro_string_match_receiver_tostring_once_input_is_converted() {
    let source = concat!(
        "var o={calls:0,toString:function(){\"use strict\";this.calls=this.calls+1;return \"ba\";}};",
        "o.m=\"abc\".match;var m=o.m(/a/);",
        "o.calls===1&&m!==null&&m.input===\"ba\"&&m.index===1;"
    );
    assert_boolean(source, true);
}

/// Every first argument that is not an admitted RegExp value raises the
/// managed TypeError: a String, a Number, a missing argument, `undefined`,
/// `null` and an ordinary object. `/a/g` is no longer in this rejected set.
/// The borrowed function called with a null receiver also raises, and an
/// out-of-range call under `call` keeps the same TypeError.
#[test]
fn micro_string_match_non_regexp_arguments_raise_type_errors() {
    let source = concat!(
        "var t=0;",
        "try{\"abc\".match(\"b\");}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "try{\"abc\".match(1);}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "try{\"abc\".match();}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "try{\"abc\".match(undefined);}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "try{\"abc\".match(null);}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "try{\"abc\".match({});}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "var f=\"abc\".match;",
        "try{f.call(null);}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "try{f.call(null,\"a\");}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "t===8;"
    );
    assert_boolean(source, true);
}

/// Arrays, TypedArray views and ArrayBuffer backings are OBJECT-tagged but not
/// the admitted literal. They must reach the managed TypeError through the
/// brand rejection instead of an internal kind assertion.
#[test]
fn micro_string_match_array_like_arguments_raise_type_errors() {
    let source = concat!(
        "var t=0;",
        "var view1=new Uint8Array(1);",
        "try{\"abc\".match([]);}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "try{\"abc\".match([\"a\"]);}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "try{\"abc\".match(view1);}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "try{\"abc\".match(new ArrayBuffer(1));}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "t===4;"
    );
    assert_boolean(source, true);
}

/// The brand is the private node kind the admitted literal's allocator
/// writes, not the copyable public `test` row. Deleting `test`, overwriting
/// it and adding further rows all keep the identity; a plain object that
/// copies `test` still raises the managed TypeError.
#[test]
fn micro_string_match_regexp_brand_survives_public_row_mutation() {
    let source = concat!(
        "var t=0;",
        "var r=/a/;",
        "delete r.test;",
        "if(\"abc\".match(r)[0]===\"a\")t=t+1;",
        "var q=/a/;",
        "q.test=5;",
        "if(\"ba\".match(q)[0]===\"a\")t=t+1;",
        "var s=/a/;",
        "s.extra=1;",
        "if(\"xyz\".match(s)===null)t=t+1;",
        "var o={test:s.test};",
        "try{\"abc\".match(o);}catch(x){if(x.name===\"TypeError\")t=t+1;}",
        "t===4;"
    );
    assert_boolean(source, true);
}

/// A source that only spells `match` inside function bodies still installs the
/// gated prototype row and returns the real result.
#[test]
fn micro_string_match_function_body_gate_installs_row() {
    let source = concat!(
        "function f(s){return s.match(/a/);}",
        "var g=function(s){return s.match(/a/);};",
        "f(\"abc\")[0]===\"a\"&&f(\"ba\")[0]===\"a\"&&f(\"xyz\")===null&&g(\"aXa\")[0]===\"a\";"
    );
    assert_boolean(source, true);
}

/// A source whose only spelling of `match` is a `new` construction argument
/// still installs the gated prototype row: the construction argument is an
/// ordinary expression, and the admitted `ArrayBuffer` byte length is the real
/// matched element length.
#[test]
fn micro_string_match_new_argument_gate_installs_row() {
    let source = "new ArrayBuffer(\"ba\".match(/a/)[0].length).byteLength===1;";
    assert_boolean(source, true);
}

/// A source whose only spelling of `match` is the computed key of an
/// assignment target still installs the gated prototype row, so the public
/// method returns the real result after the store. Any runtime observation of
/// the installed row has to spell the name again, so the row-installation half
/// of this position is pinned exactly by the paired budget witness in
/// `string_match_row_budget_and_gating`; the result is pinned here.
#[test]
fn micro_string_match_assignment_computed_key_gate_installs_row() {
    let source = concat!(
        "var o={};",
        "o[\"match\"]=0;",
        "o[\"match\"]===0&&\"ba\".match(/a/)[0]===\"a\";"
    );
    assert_boolean(source, true);
}

/// A source whose only spelling of `match` is a function-body `Update` still
/// installs the gated prototype row; the update keeps its real numeric result
/// and the public method returns the real array.
#[test]
fn micro_string_match_function_body_update_gate_installs_row() {
    let source = concat!(
        "function bump(o){o.match++;}",
        "var o={match:0};",
        "bump(o);",
        "o.match===1&&\"ba\".match(/a/)[0]===\"a\";"
    );
    assert_boolean(source, true);
}

/// Patterns outside the admitted single-character literal domain stay refused
/// at the existing admission boundary: `/ab/` is not a literal this frontend
/// publishes at all, so it is refused before the realm is built. This is the
/// same refusal every multi-character regexp takes, not a `match`-specific
/// branch.
#[test]
fn micro_string_match_other_patterns_stay_outside_the_domain() {
    let source = "\"abc\".match(/ab/);";
    match pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source) {
        Ok(_) => panic!("only admitted single-character literals may reach String.prototype.match"),
        Err(error) => assert!(
            format!("{error:?}")
                .contains("unsupported JavaScript ES5 P0 primitive expression"),
            "expected the existing literal refusal, got {error:?}"
        ),
    }
}

/// Stage 1 exact. Guest code `1` is the three-element hit with `lastIndex`
/// back at 0. `2` means the call returned a wrong shape or end state. `3`
/// means the call is still the managed TypeError. `4` is any other throw.
#[test]
fn micro_string_match_global_shape_and_endstate() {
    let source = concat!(
        "var r=/a/g;r.lastIndex=2;var code=0;",
        "try{var m=\"aXaXa\".match(r);var s=r.lastIndex;",
        "code=m.length===3&&m[0]===\"a\"&&m[1]===\"a\"&&m[2]===\"a\"",
        "&&m.hasOwnProperty(\"index\")===false&&m.hasOwnProperty(\"input\")===false",
        "&&s===0?1:2;}",
        "catch(x){code=x.name===\"TypeError\"?3:4;}",
        "code;",
    );
    assert_guest_code(
        source,
        1.0,
        "1=three elements, no own index/input, lastIndex 0; 2=wrong shape; 3=TypeError; 4=other throw",
    );
}

/// Stage 2 exact. Receiver conversion writes `lastIndex` 2 after the prefix
/// clear, and the search starts at that converted index. `1` is length 2 and
/// a final `lastIndex` of 0. `2` is a completed call with the wrong length or
/// end state. `3` is a throw.
#[test]
fn micro_string_match_global_stage2_converted_start() {
    let source = concat!(
        "var o={toString:function(){\"use strict\";this.r.lastIndex=2;return \"aXaXa\";}};",
        "var r=/a/g;r.lastIndex=9;var code=0;o.r=r;o.m=\"\".match;",
        "try{var m=o.m(r);code=m.length===2&&r.lastIndex===0?1:2;}",
        "catch(x){code=3;}",
        "code;",
    );
    assert_guest_code(
        source,
        1.0,
        "1=converted start 2 yields length 2 then lastIndex 0; 2=wrong length or end state; 3=throw",
    );
}

/// Stage 2 exact. A throwing conversion leaves the prefix clear in place:
/// `lastIndex` was 5 and becomes 0, and the guest cause is TypeError.
#[test]
fn micro_string_match_global_stage2_reset_before_throw() {
    let source = concat!(
        "var r=/a/g;r.lastIndex=5;var code=0;",
        "var o={toString:function(){throw new TypeError(\"x\");}};",
        "o.m=\"\".match;",
        "try{o.m(r);code=2;}",
        "catch(x){code=x.name===\"TypeError\"&&r.lastIndex===0?1:3;}",
        "code;",
    );
    assert_guest_code(
        source,
        1.0,
        "1=TypeError and lastIndex 0; 2=call returned; 3=wrong cause or lastIndex left nonzero",
    );
}

/// Negative cell written by conversion clamps to zero, so the search starts
/// at the first character and still clears lastIndex after the hit.
#[test]
fn micro_string_match_global_fast_negative() {
    let source = concat!(
        "var o={toString:function(){\"use strict\";this.r.lastIndex=-3;return \"aXaXa\";}};",
        "var r=/a/g;r.lastIndex=9;o.r=r;o.m=\"\".match;var m=o.m(r);",
        "m.length===3&&m[0]===\"a\"&&r.lastIndex===0;",
    );
    assert_boolean(source, true);
}

/// A 2.7 cell written by conversion is ToInteger 2. The search starts there.
#[test]
fn micro_string_match_global_fast_fraction() {
    let source = concat!(
        "var o={toString:function(){\"use strict\";this.r.lastIndex=2.7;return \"aXaXa\";}};",
        "var r=/a/g;r.lastIndex=9;o.r=r;o.m=\"\".match;var m=o.m(r);",
        "m.length===2&&r.lastIndex===0;",
    );
    assert_boolean(source, true);
}

/// A converted start past the end is a null miss, and lastIndex is still 0.
#[test]
fn micro_string_match_global_fast_overlength() {
    let source = concat!(
        "var o={toString:function(){\"use strict\";this.r.lastIndex=9;return \"aXa\";}};",
        "var r=/a/g;r.lastIndex=1;o.r=r;o.m=\"\".match;var m=o.m(r);",
        "m===null&&r.lastIndex===0;",
    );
    assert_boolean(source, true);
}

/// A global miss on a string that does not contain the character is null,
/// and the seeded lastIndex is cleared.
#[test]
fn micro_string_match_global_fast_miss() {
    let source = concat!(
        "var r=/a/g;r.lastIndex=4;var m=\"xb\".match(r);",
        "m===null&&r.lastIndex===0;",
    );
    assert_boolean(source, true);
}

/// UTF-16 start 3 in a + astral + a is the final a. The astral pair is two
/// units, so the search does not stop on a surrogate.
#[test]
fn micro_string_match_global_fast_astral() {
    let source = concat!(
        "var o={toString:function(){\"use strict\";this.r.lastIndex=3;return \"a\\uD800\\uDC00a\";}};",
        "var r=/a/g;r.lastIndex=9;o.r=r;o.m=\"\".match;var m=o.m(r);",
        "m.length===1&&m[0]===\"a\"&&r.lastIndex===0;",
    );
    assert_boolean(source, true);
}

/// Conversion writes 4 and then throws the same object. No second reset.
#[test]
fn micro_string_match_global_fast_identity() {
    let source = concat!(
        "var o={toString:function(){\"use strict\";this.r.lastIndex=4;throw this.err;},err:new TypeError(\"keep\")};",
        "var r=/a/g;r.lastIndex=5;var kept=false;o.r=r;o.m=\"\".match;",
        "try{o.m(r);}catch(x){kept=x===o.err&&r.lastIndex===4;}",
        "kept;",
    );
    assert_boolean(source, true);
}

/// Receiver conversion runs once. A second ToString would bump the counter.
#[test]
fn micro_string_match_global_fast_once() {
    let source = concat!(
        "var o={n:0,toString:function(){\"use strict\";this.n=this.n+1;return \"aXa\";}};",
        "o.m=\"\".match;var m=o.m(/a/g);",
        "o.n===1&&m.length===2;",
    );
    assert_boolean(source, true);
}

/// Public exec and test overrides are ignored. The private matcher still
/// fills the array and clears lastIndex.
#[test]
fn micro_string_match_global_fast_override() {
    let source = concat!(
        "var r=/a/g;r.exec=function(){return null;};r.test=function(){return false;};",
        "var m=\"aXa\".match(r);",
        "m.length===2&&m[0]===\"a\"&&m[1]===\"a\"&&r.lastIndex===0;",
    );
    assert_boolean(source, true);
}

/// A hit clears lastIndex, so the next global match starts at zero again.
#[test]
fn micro_string_match_global_fast_repeated() {
    let source = concat!(
        "var r=/a/g;var m1=\"aXa\".match(r);var m2=\"Xa\".match(r);",
        "m1.length===2&&m2.length===1&&r.lastIndex===0;",
    );
    assert_boolean(source, true);
}

/// Search and match do not share the match prefix clear. Search leaves the
/// seeded lastIndex alone; the following match clears it and finds both.
#[test]
fn micro_string_match_global_fast_search_isolation() {
    let source = concat!(
        "var r=/a/g;r.lastIndex=5;var searched=\"xa\".search(r);var after=r.lastIndex;",
        "var m=\"aXa\".match(r);",
        "searched===1&&after===5&&m.length===2&&r.lastIndex===0;",
    );
    assert_boolean(source, true);
}
