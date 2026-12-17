//! Same-Script differential against bellard/mquickjs at
//! `6d4d7eb6b99011d5aab6e88a9b99e8fd4d86c6e9`.
//!
//! Build `mqjs` at that revision and set `MQJS` to its absolute path. Run a
//! case with `cargo test --locked --test javascript_es5_object_micro_tests
//! <test_name> -- --ignored --exact --nocapture`. The tests are opt-in because
//! the default Cargo suite does not build or fetch this external executable.
//!
//! The common domain is the finite set of Scripts below: direct calls on the
//! tested ordinary objects/arrays, null or ordinary prototypes, simple data
//! and callable accessor descriptors, and the tested TypeError classes (not
//! messages). The `getPrototypeOf` cases also check a source function's
//! prototype identity, method arity, and two argument-evaluation paths.
//! `getPrototypeOf` rejects primitives in ES5.1; boxing them is later
//! ECMAScript behavior. The Uint8Array prototype-change read Script checks
//! return identity, direct prototype identity, an inherited read, an indexed
//! read, and the '01' named-key read. Separate Scripts check the borrowed
//! `Object.prototype.toString` label for a fresh Uint8Array and an ordinary
//! object. The JSON array Scripts check exact compact text for empty arrays,
//! mixed scalar and escaped String elements, and normalization of explicit
//! undefined and non-finite Numbers to null, including in arrays nested one
//! level deep. A separate Script checks the label for a Uint8Array after
//! changing its prototype. No other exotic targets, arbitrary
//! descriptor conversion, or full API equivalence is inferred. Micro lacks
//! `getOwnPropertyDescriptor`, `getOwnPropertyNames`, `isExtensible`, and
//! `preventExtensions`; none is used as a shared observation.
//! `Object.create` with a second argument is also outside the common domain:
//! the pinned engine rejects additional properties.

use std::path::PathBuf;
use std::process::Command;

use pd_vm_compat_frontends::compile_javascript_es5_source;
use vm::{Value, VmStatus};

fn micro_bool(source: &str) -> bool {
    micro_bool_with_observer(source, "")
}

fn micro_bool_with_observer(source: &str, after_eval: &str) -> bool {
    let path = PathBuf::from(std::env::var_os("MQJS").expect("set MQJS to the pinned mqjs path"));
    assert!(path.is_absolute(), "MQJS must be an absolute path");
    // The only wrapper is the observer: indirect eval receives the original
    // Script, including its directives, and returns its Script completion.
    let literal = serde_json::to_string(source).expect("encode the exact Script");
    let observer = format!(
        "var observed = (1, eval)({literal}); \
         if (typeof observed !== 'boolean') throw 'expected a Boolean completion'; \
         {after_eval}\nprint(observed);"
    );
    let output = Command::new(&path)
        .args(["-e", &observer])
        .output()
        .unwrap_or_else(|error| panic!("could not run {}: {error}", path.display()));
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "mqjs {}: stdout={:?}, stderr={:?}\n{source}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    match output.stdout.as_slice() {
        b"true\n" => true,
        b"false\n" => false,
        other => panic!("unexpected mqjs stdout: {other:?}\n{source}"),
    }
}

fn frontend_bool(source: &'static str) -> bool {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(move || {
            let mut machine = compile_javascript_es5_source(source)
                .unwrap_or_else(|error| panic!("frontend compile/bind: {error:?}\n{source}"));
            assert!(
                machine
                    .capture_certification_stats()
                    .is_some_and(|s| s.valid)
            );
            assert!(!machine.jit_config().enabled);
            machine.set_fuel(10_000_000);
            let status = machine
                .run()
                .unwrap_or_else(|error| panic!("frontend run: {error:?}\n{source}"));
            assert_eq!(status, VmStatus::Halted, "frontend run\n{source}");
            assert_eq!(
                (machine.aot_exec_count(), machine.jit_native_exec_count()),
                (0, 0)
            );
            let Some(Value::Map(value)) = machine.stack().last() else {
                panic!("expected boxed completion: {:?}\n{source}", machine.stack());
            };
            assert_eq!(
                value.get(&Value::string("tag")),
                Some(&Value::Int(2)),
                "Boolean tag\n{source}"
            );
            let Some(Value::Bool(flag)) = value.get(&Value::string("flag")) else {
                panic!("expected Boolean payload: {value:?}\n{source}");
            };
            *flag
        })
        .expect("spawn certified frontend run")
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

fn compare(source: &'static str, expected: (bool, bool)) {
    let micro = micro_bool(source);
    assert_eq!(micro, expected.0, "pinned mqjs expectation\n{source}");
    let frontend = frontend_bool(source);
    eprintln!("mqjs={micro} frontend={frontend}");
    assert_eq!((micro, frontend), expected, "(mqjs, frontend)\n{source}");
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn json_stringify_dense_array_empty() {
    compare(r#"var result;
try { result = JSON.stringify([]); }
catch (error) { result = error.name; }
result === '[]';
"#, (true, true));
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn json_stringify_dense_array_mixed() {
    compare(r#"var result;
try { result = JSON.stringify([1, true, null, 'x']); }
catch (error) { result = error.name; }
result === '[1,true,null,"x"]';
"#, (true, true));
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn json_stringify_dense_array_escaped() {
    compare(r#"var result;
try { result = JSON.stringify(['"\\\n\x00', -2147483648]); }
catch (error) { result = error.name; }
result === '["\\\"\\\\\\n\\u0000",-2147483648]';
"#, (true, true));
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn json_stringify_dense_array_undefined_as_null() {
    compare(
        r#"var result;
try { result = JSON.stringify([undefined]); }
catch (error) { result = error.name; }
result === '[null]';
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn json_stringify_dense_array_nonfinite_as_null() {
    compare(
        r#"var result;
try { result = JSON.stringify([NaN, Infinity, -Infinity]); }
catch (error) { result = error.name; }
result === '[null,null,null]';
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn json_stringify_dense_array_mixed_null_normalization() {
    compare(
        r#"var result;
try { result = JSON.stringify([1, undefined, true, NaN, null, Infinity, 'x', -Infinity]); }
catch (error) { result = error.name; }
result === '[1,null,true,null,null,null,"x",null]';
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn json_stringify_dense_array_nested_packed() {
    compare(
        r#"function pair(x, y) { return [x, y]; }
var a = pair([1, 2], [3]);
var result;
try { result = JSON.stringify(a); } catch (error) { result = error.name; }
result === "[[1,2],[3]]";
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn json_stringify_dense_array_nested_null_normalization() {
    compare(
        r#"function triple(x, y, z) { return [x, y, z]; }
var a = triple([], [undefined, NaN], [true, 'a']);
var result;
try { result = JSON.stringify(a); } catch (error) { result = error.name; }
result === "[[],[null,null],[true,\"a\"]]";
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn json_stringify_flat_object_micro_keys_and_values() {
    compare(
        r#"function stringify(x) { return JSON.stringify(x); }
var obj = {skip: undefined, z: 1, '10': 2, '2': 3, middle: undefined, '': false};
obj['2'] = -2147483648;
delete obj['10'];
obj['10'] = Infinity;
obj['\ud800'] = '\n';
obj['\ud83d\ude00'] = null;
obj.end = undefined;
var result;
try { result = stringify(obj); } catch (e) { result = e.name; }
result === '{"z":1,"2":-2147483648,"":false,"10":null,"\\ud800":"\\n","\ud83d\ude00":null}';
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn json_stringify_flat_object_micro_dense_containers() {
    compare(
        r#"function make(x, y) { return {a: x, b: y}; }
function pair(x, y) { return [x, y]; }
var input = pair(make([1, 2], []), {s: 'x', skip: undefined, n: NaN});
var result;
try { result = JSON.stringify(input); } catch (e) { result = e.name; }
result === '[{"a":[1,2],"b":[]},{"s":"x","n":null}]';
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn integrated_date_typed_array_json_regexp_and_object() {
    const SCRIPT: &str = r#"var d=new Date(0);var a=new Uint8Array(2);a['01']=7;var s=JSON.stringify('\ud800');var p=JSON.parse('true');var r=/a/;var ok=d.valueOf()===0&&a.length===2&&a['01']===7&&s==='"\\ud800"'&&p===true&&r.test('a')===true&&Object.create({x:1}).x===1;ok;"#;
    let (_, input) = SCRIPT.split_once("JSON.stringify('").unwrap();
    let (input, _) = input.split_once('\'').unwrap();
    assert_eq!(input.as_bytes(), b"\x5cud800");
    let (_, expected) = SCRIPT.split_once("s==='").unwrap();
    assert_eq!(
        expected.split_once('\'').unwrap().0.as_bytes(),
        b"\x22\x5c\x5cud800\x22"
    );

    // Observe the argument and the original Script's resulting global `s`.
    // This runs outside indirect eval; the Script itself is unchanged.
    let input = serde_json::to_string(&format!("'{input}'")).unwrap();
    let observer = format!(
        "var input = (1, eval)({input}); \
         if (input.length !== 1 || input.charCodeAt(0) !== 55296) throw 'input UTF-16'; \
         var units = [34, 92, 117, 100, 56, 48, 48, 34]; \
         if (s.length !== units.length) throw 'output UTF-16 length'; \
         for (var i = 0; i < units.length; i++) {{ \
             if (s.charCodeAt(i) !== units[i]) throw 'output UTF-16 unit ' + i; \
         }}"
    );
    assert!(micro_bool_with_observer(SCRIPT, &observer));
    eprintln!("mqjs=true; input UTF-16=[55296], output UTF-16=[34,92,117,100,56,48,48,34]");
    assert!(frontend_bool(SCRIPT));
    eprintln!("frontend=boxed Boolean true (Halted, AOT=0, JIT=0)");
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn object_call_identity_left_to_right() {
    compare(
        r#"var left = {};
var right = {};
var firstCalls = 0;
var tailCalls = 0;
var tailSaw = -1;

var result = Object(
    (firstCalls += 1, left),
    (tailCalls += 1, tailSaw = firstCalls, right)
);

left !== right && result === left && firstCalls === 1 && tailCalls === 1 && tailSaw === 1;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn object_call_first_throw_skips_tail() {
    compare(
        r#"var marker = {};
var caught;
var firstCalls = 0;
var tailCalls = 0;

function fail(value) {
    throw value;
}

try {
    Object((firstCalls += 1, fail(marker)), (tailCalls += 1, 0));
} catch (error) {
    caught = error;
}

caught === marker && firstCalls === 1 && tailCalls === 0;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn new_object_preserves_adjacent_local_identity() {
    compare(
        r#"function checkIdentity() {
    var o = { marker: 5 };
    var r = new Object(o);
    return r === o && r.marker === 5;
}
checkIdentity();
"#,
        (true, true),
    );
}

#[test]
fn new_object_local_identity_refuses_unproved_sources() {
    let catalog = pd_vm_compat_frontends::reference_array_effective_catalog();
    let context = vm::SourceFrontendContext {
        source_id: 0,
        original_path: None,
        phase: vm::ParsePhase::Standalone,
        host_api_catalog: Some(&catalog),
        imports: &[],
    };
    for (case, source, construct) in [
        ("for-of write", "function f() { var o = {}; for (o of [1]) {} var r = new Object(o); } f();", "new Object(o)"),
        ("skipped initializer", "function f() { if (false) { var o = {}; } var r = new Object(o); } f();", "new Object(o)"),
        ("caught initializer throw", "function f() { function fail() { throw 1; } try { var o = { x: fail() }; } catch (e) {} var r = new Object(o); } f();", "new Object(o)"),
        ("nested list", "function f() { { var o = {}; var r = new Object(o); } } f();", "new Object(o)"),
        ("Script", "var o = {}; var r = new Object(o);", "new Object(o)"),
        (
            "mutable global Object",
            "Object = 1; function f() { Object; var o = {}; var r = new Object(o); } f();",
            "new Object(o)",
        ),
        ("alias", "function f() { var O = Object; var o = {}; var r = new O(o); } f();", "new O(o)"),
        ("dead pair", "function f() { return 0; var o = {}; var r = new Object(o); } f();", "new Object(o)"),
        ("formal", "function f(o) { var o = {}; var r = new Object(o); } f();", "new Object(o)"),
        ("same binding", "function f() { var o = {}; var o = new Object(o); } f();", "new Object(o)"),
        ("parenthesized argument", "function f() { var o = {}; var r = new Object((o)); } f();", "new Object((o))"),
    ] {
        let Err(error) = vm::SourcePlugin::parse_source(
            &pd_vm_compat_frontends::JAVASCRIPT_ES5_PLUGIN,
            source,
            &context,
        ) else {
            panic!("{case}: admitted {source}");
        };
        let start = source.find(construct).unwrap();
        assert_eq!(error.span, Some(vm::Span::new(0, start, start + construct.len())), "{case}: {error:?}");
        assert_eq!(error.message, "unsupported JavaScript ES5 P0 primitive expression", "{case}: {source}");
    }
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn create_single_argument_prototypes() {
    compare(
        r#"var bare = Object.create(null);
var proto = {inherited: 7};
var child = Object.create(proto);
if (Object.getPrototypeOf(bare) !== null || "toString" in bare) throw "null prototype";
if (child === proto || Object.getPrototypeOf(child) !== proto) throw "prototype identity";
if (child.inherited !== 7 || !("inherited" in child)) throw "inherited lookup";
Object.keys(child).length === 0 && !child.hasOwnProperty("inherited");
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn create_arity() {
    compare(r#"Object.create.length === 2;"#, (true, true));
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn create_array_prototype() {
    compare(
        r#"var proto = [];
var child = Object.create(proto);
child !== proto && typeof child === "object" && Object.getPrototypeOf(child) === proto;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn create_function_prototype() {
    compare(
        r#"function proto() { return 7; }
var child = Object.create(proto);
child !== proto && typeof child === "object" && Object.getPrototypeOf(child) === proto;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn create_boolean_and_undefined_throw_type_error() {
    compare(
        r#"var booleanRejected = false;
try { Object.create(true); } catch (booleanError) { booleanRejected = booleanError.name === "TypeError"; }
if (!booleanRejected) throw "boolean prototype";
var undefinedRejected = false;
try { Object.create(undefined); } catch (undefinedError) { undefinedRejected = undefinedError.name === "TypeError"; }
undefinedRejected;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn create_throwing_first_argument_skips_second() {
    compare(
        r#"var proto = { get value() { throw 9; } };
var n = 0;
var caught = false;
try { Object.create(proto.value, (n = 7)); } catch (err) { caught = err === 9; }
caught && n === 0;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn get_prototype_of_object_and_array() {
    compare(
        r#"var o = {};
var a = [1];
if (Object.getPrototypeOf(o) !== Object.prototype) throw "Object.prototype";
Object.getPrototypeOf(a) === Array.prototype && Object.getPrototypeOf(Object.prototype) === null;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn get_prototype_of_source_function_identity() {
    compare(
        r#"function f() { return 1; }
var p = Object.getPrototypeOf(f);
p !== undefined && p !== null && p !== f && p !== Object && p === Object.getPrototypeOf(Object);
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn get_prototype_of_null_throws_type_error() {
    compare(
        r#"var rejected = false;
try { Object.getPrototypeOf(null); } catch (err) { rejected = err.name === "TypeError"; }
rejected;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn get_prototype_of_boolean_throws_type_error() {
    compare(
        r#"var rejected = false;
try { Object.getPrototypeOf(true); } catch (err) { rejected = err.name === "TypeError"; }
rejected;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn get_prototype_of_undefined_throws_type_error() {
    compare(
        r#"var rejected = false;
try { Object.getPrototypeOf(undefined); } catch (err) { rejected = err.name === "TypeError"; }
rejected;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn get_prototype_of_missing_argument_throws_type_error() {
    compare(
        r#"var rejected = false;
try { Object.getPrototypeOf(); } catch (err) { rejected = err.name === "TypeError"; }
rejected;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn get_prototype_of_arity_and_extra_argument_evaluation() {
    compare(
        r#"if (Object.getPrototypeOf.length !== 1) throw "getPrototypeOf arity";
var n = 0;
var o = {};
var p = Object.getPrototypeOf(o, (n = 7));
if (p !== Object.prototype) throw "prototype with extra argument";
n === 7;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn get_prototype_of_throwing_first_argument_skips_second() {
    compare(
        r#"var o = {get boom() { "use strict"; throw 9; }};
var n = 0;
var caught = false;
try { Object.getPrototypeOf(o.boom, (n = 7)); } catch (err) { caught = err === 9; }
if (!caught) throw "first argument payload";
n === 0;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn set_prototype_of_rejects_two_object_cycle_without_mutation() {
    compare(
        r#"var o = {};
var p = {tag: 1};
var original = Object.getPrototypeOf(o);
Object.setPrototypeOf(p, o);
var kind = '';
try { Object.setPrototypeOf(o, p); } catch (failure) { kind = failure.name; }
kind === 'TypeError' && Object.getPrototypeOf(o) === original && Object.getPrototypeOf(p) === o && p.tag === 1;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn set_prototype_of_rejects_three_object_cycle_without_mutation() {
    compare(
        r#"var o = {};
var p = {tag: 1};
var q = {};
var original = Object.getPrototypeOf(o);
Object.setPrototypeOf(p, o);
Object.setPrototypeOf(q, p);
var kind = false;
try {
    Object.setPrototypeOf(o, q);
} catch (failure) {
    kind = failure.name === 'TypeError' && Object.getPrototypeOf(failure) === TypeError.prototype;
}
kind && Object.getPrototypeOf(o) === original && Object.getPrototypeOf(p) === o && Object.getPrototypeOf(q) === p && p.tag === 1;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn set_prototype_of_accepts_three_link_acyclic_chain() {
    compare(
        r#"var o = {};
var p = {tag: 1};
var q = {};
var tail = {};
Object.setPrototypeOf(p, tail);
Object.setPrototypeOf(q, p);
var rejected = false;
var result;
try {
    result = Object.setPrototypeOf(o, q);
} catch (failure) {
    rejected = true;
}
!rejected && result === o && Object.getPrototypeOf(o) === q && Object.getPrototypeOf(q) === p && Object.getPrototypeOf(p) === tail && p.tag === 1;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn set_prototype_of_array_retains_indexed_elements() {
    compare(
        r#"var a = [7, 8];
var p = { z: 3 };
var result = Object.setPrototypeOf(a, p);
result === a && Object.getPrototypeOf(a) === p && a[0] === 7 && a[1] === 8;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn set_prototype_of_uint8array_retains_indexed_and_named_reads() {
    compare(
        r#"var buffer = new ArrayBuffer(4);
var view = new Uint8Array(buffer);
var p = {inherited: 9};
view[0] = 7;
view['01'] = 5;
var result = Object.setPrototypeOf(view, p);
result === view && Object.getPrototypeOf(view) === p && view.inherited === 9 && view[0] === 7 && view['01'] === 5;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn borrowed_object_to_string_function_array_regexp_labels() {
    compare(
        r#"var t=Object.prototype.toString;
var fn=function(){};
var arr=[1];
var re=/a/;
t.call(fn)==="[object Function]"&&t.call(arr)==="[object Array]"&&t.call(re)==="[object Object]";
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn borrowed_object_to_string_primitive_labels() {
    compare(
        r#"var t=Object.prototype.toString;
t.call(undefined)==="[object Undefined]"&&t.call(null)==="[object Null]"&&t.call(true)==="[object Boolean]"&&t.call(7)==="[object Number]"&&t.call("ab")==="[object String]";
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn borrowed_object_to_string_uint8array_and_object_labels() {
    compare(
        r#"var toString = Object.prototype.toString;
var view = new Uint8Array(1);
var viewBrand = toString.call(view);
var objectBrand = toString.call({});
var viewScore = viewBrand === "[object Uint8Array]" ? 1 : (viewBrand === "[object Object]" ? 2 : 3);
var objectScore = objectBrand === "[object Uint8Array]" ? 1 : (objectBrand === "[object Object]" ? 2 : 3);
viewScore * 10 + objectScore === 22;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn borrowed_object_to_string_uint8array_label_after_set_prototype_of() {
    compare(
        r#"var objectToString = Object.prototype.toString;
var view = new Uint8Array(1);
var original = Object.getPrototypeOf(view);
var replacement = {};
var updated = Object.setPrototypeOf(view, replacement);
var distinct = original !== replacement;
var sameView = updated === view;
var changed = Object.getPrototypeOf(view) === replacement;
var afterBrand = objectToString.call(view);
var brandScore = afterBrand === "[object Object]" ? 1 : (afterBrand === "[object Uint8Array]" ? 2 : 3);
var distinctScore = distinct ? 1000 : 0;
var sameViewScore = sameView ? 100 : 0;
var changedScore = changed ? 10 : 0;
distinctScore + sameViewScore + changedScore + brandScore === 1111;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn set_prototype_of_source_function_remains_callable() {
    compare(
        r#"function g() { "use strict"; return 8; }
var p = { x: 1 };
var result = Object.setPrototypeOf(g, p);
result === g && Object.getPrototypeOf(g) === p && g.x === 1 && g() === 8;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn set_prototype_of_rejects_numeric_prototype_without_mutation() {
    compare(
        r#"var p = {n: 3};
var o = {kept: 7};
Object.setPrototypeOf(o, p);
var kind = false;
try {
    Object.setPrototypeOf(o, 1);
} catch (err) {
    kind = err.name === "TypeError" && Object.getPrototypeOf(err) === TypeError.prototype;
}
kind && Object.getPrototypeOf(o) === p && o.kept === 7 && o.n === 3;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn set_prototype_of_rejects_missing_prototype_without_mutation() {
    compare(
        r#"var p = {n: 3};
var o = {kept: 7};
Object.setPrototypeOf(o, p);
var kind = false;
try {
    Object.setPrototypeOf(o);
} catch (err) {
    kind = err.name === "TypeError" && Object.getPrototypeOf(err) === TypeError.prototype;
}
kind && Object.getPrototypeOf(o) === p && o.kept === 7 && o.n === 3;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn set_prototype_of_throwing_target_skips_prototype_argument() {
    compare(
        r#"var n = 0;
var seen = {n: 0};
var bad = { get boom() { "use strict"; throw 9; } };
try {
    Object.setPrototypeOf(bad.boom, (seen.n = 1));
    n = 1;
} catch (err) {
    if (!(err === 9 && seen.n === 0)) n = 2;
}
n === 0;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn set_prototype_of_evaluates_extra_argument_without_using_it_as_prototype() {
    compare(
        r#"var n = 0;
var child = {};
var poison = {
    valueOf: function () { "use strict"; throw 71; },
    toString: function () { "use strict"; throw 72; }
};
var linked = Object.setPrototypeOf(poison, child);
var next = {mark: 1};
var ran = {n: 0};
if (!(linked === poison && Object.getPrototypeOf(poison) === child)) n = 1;
if (n === 0) {
    try {
        var result = Object.setPrototypeOf(child, next, (ran.n = 1, poison));
        if (result !== child) n = 2;
        else if (ran.n !== 1) n = 3;
        else if (Object.getPrototypeOf(child) !== next) n = 5;
        else if (child.mark !== 1) n = 6;
    } catch (err) {
        if (err === 71) n = 71;
        else if (err === 72) n = 72;
        else if (ran.n !== 1) n = 7;
        else n = 9;
    }
}
n === 0;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn set_prototype_of_evaluates_both_arguments_before_rejecting_primitive_target() {
    compare(
        r#"var left = {n: 0}; var right = {n: 0}; var box = {valueOf: function () { "use strict"; throw 71; }, toString: function () { "use strict"; throw 72; }};
var after = false;
var typeError = false;
var marker71 = false;
var marker72 = false;
try {
    Object.setPrototypeOf((left.n = 1, 1), (right.n = 1, box));
    after = true;
} catch (err) {
    if (err === 71) {
        marker71 = true;
    } else if (err === 72) {
        marker72 = true;
    } else if (err !== null && err !== undefined && err.name === "TypeError") {
        typeError = true;
    }
}
var score = 0;
if (left.n === 1) score = score + 1;
if (right.n === 1) score = score + 2;
if (after) score = score + 4;
if (typeError) score = score + 8;
if (marker71) score = score + 16;
if (marker72) score = score + 32;
score === 11;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn set_prototype_of_saved_reference_survives_public_replacement() {
    compare(
        r#"var saved = Object.setPrototypeOf;
var o = {};
var p = {x: 3};
Object.setPrototypeOf = function () { "use strict"; return 19; };
var changed = Object.setPrototypeOf() === 19 && Object.setPrototypeOf !== saved;
var result = saved(o, p);
changed && result === o && Object.getPrototypeOf(o) === p && o.x === 3;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn set_prototype_of_saved_reference_survives_public_deletion() {
    compare(
        r#"var saved = Object.setPrototypeOf;
var o = {};
var p = {x: 3};
var removed = delete Object.setPrototypeOf;
var changed = removed === true && Object.setPrototypeOf === undefined;
var result = saved(o, p);
changed && result === o && Object.getPrototypeOf(o) === p && o.x === 3;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn set_prototype_of_restores_clears_and_reattaches_prototype() {
    compare(
        r#"var old={n:1};var neu={n:2};var o={};var n=0;if(!(Object.setPrototypeOf(o,old)===o&&o.n===1&&("n" in o)))n=1;else if(!(Object.setPrototypeOf(o,neu)===o&&o.n===2&&Object.getPrototypeOf(o)===neu&&Object.getPrototypeOf(o)!==old))n=2;else if(!(Object.setPrototypeOf(o,old)===o&&o.n===1&&Object.getPrototypeOf(o)===old))n=3;else if(!(Object.setPrototypeOf(o,null)===o&&Object.getPrototypeOf(o)===null&&o.n===undefined&&!("n" in o)))n=4;else if(!(Object.setPrototypeOf(o,neu)===o&&o.n===2&&Object.setPrototypeOf(o,neu)===o))n=5;n === 0;"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn set_prototype_of_rejects_direct_self_cycle_without_mutation() {
    compare(
        r#"var o = {kept: 7};
var original = Object.getPrototypeOf(o);
var kind = false;
try {
    Object.setPrototypeOf(o, o);
} catch (e) {
    kind = e.name === "TypeError" && Object.getPrototypeOf(e) === TypeError.prototype;
}
var intact = Object.getPrototypeOf(o) === original;
var kept = o.kept === 7;
(kind ? 1 : 0) + (intact ? 2 : 0) + (kept ? 4 : 0) === 7;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn object_prototype_to_string_tags_ordinary_object_and_source_function() {
    compare(
        r#"'use strict';

var ordinary = {};
var sourceFunction = function () {};
sourceFunction.objectTag = Object.prototype.toString;

var ordinaryTagMatches = ordinary.toString() === '[object Object]';
var functionTagMatches = sourceFunction.objectTag() === '[object Function]';
ordinaryTagMatches && functionTagMatches;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn object_prototype_to_string_extracted_bare_call_tags_undefined() {
    compare(
        r#"var objectTag = Object.prototype.toString;
objectTag() === '[object Undefined]';
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn has_own_property_distinguishes_undefined_and_empty_names() {
    compare(
        r#"var named = {"undefined": 1};
var empty = {"": 1};
var omitted = named.hasOwnProperty();
var explicit = named.hasOwnProperty(undefined);
var literal = named.hasOwnProperty("undefined");
var missingEmpty = empty.hasOwnProperty();
var presentEmpty = empty.hasOwnProperty("");
omitted === true && explicit === true && literal === true && missingEmpty === false && presentEmpty === true;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn has_own_property_excludes_inherited_row_until_assignment() {
    compare(
        r#"var parent = {"undefined": 1};
var child = Object.create(parent);
var before = child.hasOwnProperty("undefined");
var inherited = child.undefined;
child.undefined = 2;
before === false && inherited === 1 && child.hasOwnProperty("undefined") === true && child.undefined === 2 && parent.undefined === 1;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn define_property_writable_data() {
    compare(
        r#"var o = {};
var result = Object.defineProperty(o, "x", {
    value: 7, writable: true, enumerable: true, configurable: true
});
if (result !== o || o.x !== 7 || !o.hasOwnProperty("x")) throw "definition";
o.x = 8;
if (o.x !== 8 || Object.keys(o).length !== 1) throw "write or enumeration";
var removed = delete o.x;
removed && !("x" in o);
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn object_keys_first_key_reinsert_preserves_old_snapshot() {
    compare(
        r#"var o = {z: 1, a: 2, m: 3};
var before = Object.keys(o);
if (!delete o.z) throw "delete first key";
o.z = 4;
var after = Object.keys(o);
if (before.length !== 3 || before[0] !== "z" || before[1] !== "a" || before[2] !== "m") throw "old key snapshot";
if (after.length !== 3 || after[0] !== "a" || after[1] !== "m" || after[2] !== "z") throw "reinserted key order";
true;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn object_keys_empty_string_reinsert_preserves_old_snapshot() {
    compare(
        r#"var o = {};
o[""] = 7;
o.tail = 9;
var before = Object.keys(o);
if (before.length !== 2 || before[0] !== "" || before[1] !== "tail") throw "initial key order";
if (o[""] !== 7) throw "initial empty-key value";
if (delete o[""] !== true) throw "delete empty key";
var without = Object.keys(o);
if (without.length !== 1 || without[0] !== "tail") throw "keys after delete";
o[""] = 11;
var after = Object.keys(o);
if (after.length !== 2 || after[0] !== "tail" || after[1] !== "") throw "reinserted key order";
if (before.length !== 2 || before[0] !== "" || before[1] !== "tail") throw "old key snapshot";
o[""] === 11;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn object_keys_source_function_delete_preserves_snapshot() {
    compare(
        r#"function f() { return 11; }
var initial = Object.keys(f);
if (initial.length !== 0) throw "initial function keys";
f.x = 7;
var saved = Object.keys(f);
if (saved.length !== 1 || saved[0] !== "x") throw "own function key";
if (!delete f.x) throw "delete function key";
var after = Object.keys(f);
if (after.length !== 0) throw "keys after delete";
saved.length === 1 && saved[0] === "x";
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn object_keys_missing_and_null_throw_type_error() {
    compare(
        r#"var result = 0;
try {
    Object.keys();
} catch (missingError) {
    if (missingError.name === "TypeError") result = result + 1;
}
try {
    Object.keys(null);
} catch (nullError) {
    if (nullError.name === "TypeError") result = result + 2;
}
result === 3;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn object_keys_undefined_and_boolean_throw_type_error() {
    compare(
        r#"var result = 0;
try {
    Object.keys(undefined);
} catch (undefinedError) {
    if (undefinedError.name === "TypeError") result = result + 1;
}
try {
    Object.keys(true);
} catch (booleanError) {
    if (booleanError.name === "TypeError") result = result + 2;
}
result === 3;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn object_keys_string_number_and_throwing_argument() {
    compare(
        r#"var result = 0;
function boom() {
    throw 7;
}
try {
    Object.keys('ab');
} catch (stringError) {
    if (stringError.name === "TypeError") result = result + 1;
}
try {
    Object.keys(5);
} catch (numberError) {
    if (numberError.name === "TypeError") result = result + 2;
}
try {
    Object.keys(boom());
} catch (argumentError) {
    if (argumentError === 7) result = result + 4;
}
result === 7;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn object_keys_arity_and_extra_argument_order() {
    compare(
        r#"if (Object.keys.length !== 1) throw "Object.keys arity";
var trace = 0;
var keys = Object.keys({a: 1}, (trace = trace * 10 + 1), (trace = trace * 10 + 2));
if (keys.length !== 1) throw "Object.keys result length";
if (keys[0] !== "a") throw "Object.keys first key";
trace === 12;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn object_keys_evaluates_extra_argument_before_rejecting_null() {
    compare(
        r#"var trace = 0;
var rejected = false;
try {
    Object.keys(null, (trace = 7));
} catch (targetError) {
    rejected = targetError.name === "TypeError";
}
if (!rejected) throw "Object.keys null target error class";
if (trace !== 7) throw "Object.keys extra argument before target rejection";
function boom() {
    throw 7;
}
var caught = false;
try {
    Object.keys(null, boom());
} catch (extraError) {
    caught = extraError === 7;
}
caught;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn object_keys_throwing_first_argument_skips_extra_argument() {
    compare(
        r#"var o = {get boom() { "use strict"; throw 9; }};
var trace = 0;
var caught = false;
try {
    Object.keys(o.boom, (trace = 7));
} catch (firstError) {
    caught = firstError === 9;
}
if (!caught) throw "Object.keys first argument payload";
trace === 0;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn define_property_accessor_functions() {
    compare(
        r#""use strict";
function read() { return this.value; }
function write(v) { this.value = v; }
var o = {value: 7};
var result = Object.defineProperty(o, "readonly", {get: read});
if (result !== o || o.readonly !== 7) throw "getter receiver";
var rejected = false;
try { o.readonly = 8; } catch (err) { rejected = err.name === "TypeError"; }
if (!rejected || o.readonly !== 7) throw "strict getter-only write";
Object.defineProperty(o, "pair", {get: read, set: write});
o.pair = 9;
o.value === 9 && o.pair === 9;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn object_methods_reject_missing_and_invalid_targets() {
    compare(
        r#"var rejected = false;
try { Object.create(); } catch (missingProto) { rejected = missingProto.name === "TypeError"; }
if (!rejected) throw "missing prototype";
rejected = false;
try { Object.create(5); } catch (badProto) { rejected = badProto.name === "TypeError"; }
if (!rejected) throw "primitive prototype";
rejected = false;
try { Object.getPrototypeOf(5); } catch (numberTarget) { rejected = numberTarget.name === "TypeError"; }
if (!rejected) throw "number target";
rejected = false;
try { Object.getPrototypeOf("ab"); } catch (stringTarget) { rejected = stringTarget.name === "TypeError"; }
if (!rejected) throw "string target";
rejected = false;
try { Object.defineProperty(); } catch (missingTarget) { rejected = missingTarget.name === "TypeError"; }
if (!rejected) throw "missing defineProperty target";
rejected = false;
try { Object.defineProperty(5, "x", {value: 7}); } catch (badTarget) { rejected = badTarget.name === "TypeError"; }
rejected;
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn define_property_false_flags_diverge_from_es5() {
    // D points: Micro ignores the three data flags; the product honors them.
    // Check each independently before returning the Boolean classification.
    compare(
        r#""use strict";
var o = {};
Object.defineProperty(o, "x", {value: 7, writable: false, enumerable: true, configurable: true});
var writeThrew = false;
try { o.x = 8; } catch (writeError) {
    if (writeError.name !== "TypeError") throw writeError;
    writeThrew = true;
}
if (o.x !== (writeThrew ? 7 : 8)) throw "writable value";

var hidden = {};
Object.defineProperty(hidden, "x", {value: 7, writable: true, enumerable: false, configurable: true});
if (hidden.x !== 7 || !hidden.hasOwnProperty("x")) throw "hidden own value";
var keys = Object.keys(hidden);
if (writeThrew) {
    if (keys.length !== 0) throw "ES5 enumerable flag";
} else {
    if (keys.length !== 1 || keys[0] !== "x") throw "Micro enumerable flag";
}

var locked = {};
Object.defineProperty(locked, "x", {value: 7, writable: false, enumerable: true, configurable: false});
var redefineThrew = false;
try { Object.defineProperty(locked, "x", {value: 2, configurable: true}); }
catch (redefineError) {
    if (redefineError.name !== "TypeError") throw redefineError;
    redefineThrew = true;
}
if (redefineThrew !== writeThrew) throw "configurable flag";
if (locked.x !== (redefineThrew ? 7 : 2)) throw "redefinition value";
writeThrew;
"#,
        (false, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn define_property_true_key_is_stringified() {
    compare(
        r#"var o = {};
var r = Object.defineProperty(o, true, {value: 19});
r === o && o.hasOwnProperty('true') && o['true'] === 19 && !o.hasOwnProperty('1');
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn define_property_false_key_is_stringified() {
    compare(
        r#"var o = {};
var r = Object.defineProperty(o, false, {value: 23});
r === o && o.hasOwnProperty('false') && o['false'] === 23 && !o.hasOwnProperty('0');
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn define_property_null_key_is_stringified() {
    compare(
        r#"var o = {};
var r = Object.defineProperty(o, null, {value: 29});
r === o && o.hasOwnProperty('null') && o['null'] === 29 && !o.hasOwnProperty('undefined');
"#,
        (true, true),
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS)"]
fn define_property_string_and_undefined_keys_keep_existing_behavior() {
    compare(
        r#"var o = {};
Object.defineProperty(o, 'x', {value: 7});
Object.defineProperty(o, undefined, {value: 11});
o.hasOwnProperty('x') && o['x'] === 7 &&
    o.hasOwnProperty('undefined') && o['undefined'] === 11 && !o.hasOwnProperty('');
"#,
        (true, true),
    );
}
