//! TypedArray reference keys follow the MicroQuickJS element/ordinary split.

use std::fmt::Write;

const CASES: [(&str, usize); 9] = [
    ("Uint8Array", 32),
    ("Int8Array", 32),
    ("Uint8ClampedArray", 32),
    ("Uint16Array", 16),
    ("Int16Array", 16),
    ("Uint32Array", 8),
    ("Int32Array", 8),
    ("Float32Array", 8),
    ("Float64Array", 4),
];

const ELEMENT_KEYS: &str = r#"
var check = function (a, tail, size) {
    "use strict";
    var rhs = {calls: 0, valueOf: function () { "use strict"; this.calls++; return 23; }};
    var supported = [0, 1, 2, 3, -0, "0", "1", "2", "3"];
    var i, key, error;
    for (i = 0; i < supported.length; i++) {
        key = supported[i];
        rhs.calls = 0;
        a[key] = rhs;
        if (rhs.calls !== 1 || a[key] !== 23) throw "element write";
    }
    var outOfBounds = [-1, 1073741823, size];
    for (i = 0; i < outOfBounds.length; i++) {
        key = outOfBounds[i];
        if (a[key] !== undefined) throw "out-of-window read";
        rhs.calls = 0;
        error = false;
        try { a[key] = rhs; } catch (e) {
            error = e.name === "TypeError" && e.message === "invalid array subscript";
        }
        if (!error || rhs.calls !== 1) throw "integer failure must convert once";
    }
    var numericNames = [1.5, 0.5, 4294967296, 1073741824, "1073741824",
        -1073741825, "1e+21", "NaN", "Infinity", "-Infinity"];
    for (i = 0; i < numericNames.length; i++) {
        key = numericNames[i];
        if (a[key] !== undefined) throw "non-index numeric read";
        rhs.calls = 0;
        error = false;
        try { a[key] = rhs; } catch (invalidNumeric) {
            error = invalidNumeric.name === "TypeError" && invalidNumeric.message === "invalid array subscript";
        }
        if (!error || rhs.calls !== 0) throw "numeric name failure must not convert";
    }
    tail[0] = 37;
    if (tail[1] !== undefined || a[size - 1] !== 37) throw "window tail";
};
"#;

const ORDINARY_KEYS: &str = r#"
var check = function (a, b, size) {
    "use strict";
    var rhs = {calls: 0, valueOf: function () { "use strict"; this.calls++; return 23; }};
    var keys = ["01", "1.0", " 1", "-0", "1e21", "9007199254740993"];
    a[1] = 7;
    for (var i = 0; i < keys.length; i++) {
        var key = keys[i];
        if (a[key] !== undefined) throw "new named property";
        a[key] = rhs;
        if (a[key] !== rhs || rhs.calls !== 0 || a[1] !== 7) throw "ordinary property identity";
        if (b[key] !== undefined) throw "named properties are per view";
        a[key] = 11;
        if (a[key] !== 11) throw "named property overwrite";
    }
    if (a.length !== size) throw "length read";
    var lengthError = false;
    try { a.length = rhs; } catch (invalidLength) {
        lengthError = invalidLength.name === "TypeError" && invalidLength.message === "not a function";
    }
    if (!lengthError || rhs.calls !== 0 || a.length !== size) throw "length setter";
};
"#;

const ELEMENT_CALL: &str = "check(new CLASS(buffer), new CLASS(buffer, OFFSET, 1), SIZE);";
const ORDINARY_CALL: &str = "check(new CLASS(buffer), new CLASS(buffer), SIZE);";

fn matrix(check: &str, call: &str) -> String {
    let mut source = format!("{check}var buffer = new ArrayBuffer(32);\n");
    for (class, size) in CASES {
        writeln!(
            source,
            "{}",
            call.replace("CLASS", class)
                .replace("OFFSET", &(32 - 32 / size).to_string())
                .replace("SIZE", &size.to_string())
        )
        .unwrap();
    }
    source.push_str("true;\n");
    source
}

fn run(source: String) {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(move || {
            let mut vm =
                pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(&source)
                    .unwrap();
            vm.set_jit_config(vm::JitConfig {
                enabled: false,
                ..*vm.jit_config()
            });
            vm.set_fuel(1_000_000_000);
            let status = vm.run().unwrap();
            assert_eq!(status, vm::VmStatus::Halted, "{:?}", vm.last_yield_reason());
            let Some(vm::Value::Map(result)) = vm.stack().last() else {
                panic!("expected a guest Boolean, got {:?}", vm.stack());
            };
            assert_eq!(
                result.get(&vm::Value::string("tag")),
                Some(&vm::Value::Int(2))
            );
            assert_eq!(
                result.get(&vm::Value::string("flag")),
                Some(&vm::Value::Bool(true))
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn typed_array_element_keys_preserve_conversion_order() {
    run(matrix(ELEMENT_KEYS, ELEMENT_CALL));
}

#[test]
fn typed_array_ordinary_keys_preserve_object_identity() {
    run(matrix(ORDINARY_KEYS, ORDINARY_CALL));
}

#[test]
fn typed_array_owned_length_and_subarray_publish_independent_named_rows() {
    run(r#"
"use strict";
var a = new Uint8Array(4);
var rhs = {calls: 0, valueOf: function () { this.calls++; return 31; }};
a[1] = 7;
a["01"] = rhs;
if (a["01"] !== rhs || rhs.calls !== 0 || a[1] !== 7) throw "owned named write";
if (Object.keys(a).join("|") !== "0|1|2|3|01") throw "owned key order";

var sub = a.subarray(1, 3);
if (sub.buffer !== a.buffer || sub[0] !== 7) throw "subarray backing";
if (sub["01"] !== undefined) throw "subarray inherited source rows";
sub["01"] = 29;
sub[0] = 12;
if (sub["01"] !== 29 || a["01"] !== rhs || a[1] !== 12) throw "subarray rows and bytes";
if (Object.keys(sub).join("|") !== "0|1|01") throw "subarray key order";

var p = {inherited: 13};
if (Object.setPrototypeOf(a, p) !== a) throw "owned prototype identity";
if (Object.getPrototypeOf(a) !== p || a.inherited !== 13) throw "owned prototype change";
if (a["01"] !== rhs || rhs.calls !== 0) throw "owned rows after prototype change";
if (Object.getPrototypeOf(sub) !== Uint8Array.prototype || sub["01"] !== 29) throw "subarray independence";
true;
"#.into());
}

#[test]
fn typed_array_object_keys_lists_indices_then_enumerable_own_names() {
    run(r#"
var a = new Uint8Array(new ArrayBuffer(4));
var empty = new Uint8Array(new ArrayBuffer(0));
a[1] = 9;
a["01"] = 5;
a.zz = 6;
var keys = Object.keys(a);
if (keys.length !== 6) throw "view keys length";
if (keys.join("|") !== "0|1|2|3|01|zz") throw "view keys order";
if (Object.keys(empty).length !== 0) throw "empty view keys";
empty.zz = 8;
if (Object.keys(empty).join("|") !== "zz") throw "named keys on empty view";
if (0 in a) throw "view index in";
if (!a.hasOwnProperty(0)) throw "view index hasOwnProperty";
if (!("01" in a)) throw "named view property in";
if (!delete a["01"]) throw "delete named view property";
if ("01" in a) throw "deleted named view property in";
if (a.hasOwnProperty("01")) throw "deleted named view property still present";
if (!delete a.length || a.length !== 4) throw "delete inherited view length";
if (Object.keys(a).join("|") !== "0|1|2|3|zz") throw "view keys after delete";
true;
"#
    .into());
}

#[test]
fn typed_array_prevent_extensions_controls_named_property_creation() {
    run(r#"
"use strict";
var buffer = new ArrayBuffer(4);
var a = new Uint8Array(buffer);
var b = new Uint8Array(buffer);
if (!Object.isExtensible(a) || !Object.isExtensible(b)) throw "fresh view extensibility";
a["01"] = 5;
if (Object.preventExtensions(a) !== a) throw "preventExtensions view identity";
Object.preventExtensions(b);
if (Object.isExtensible(a) || Object.isExtensible(b)) throw "preventExtensions view state";
a["01"] = 7;
a[0] = 9;
if (a["01"] !== 7 || b[0] !== 9) throw "existing named and indexed writes";
var rejected = false;
try { a.zz = 1; } catch (e) { rejected = e.name === "TypeError"; }
if (!rejected || a.zz !== undefined) throw "new name with existing rows";
rejected = false;
try { b.zz = 1; } catch (e) { rejected = e.name === "TypeError"; }
if (!rejected || b.zz !== undefined) throw "new name without existing rows";
true;
"#
    .into());
}

#[test]
fn typed_array_set_prototype_of_preserves_named_properties() {
    run(r#"
var buffer = new ArrayBuffer(4);
var a = new Uint8Array(buffer);
var b = new Uint8Array(buffer);
var p = {inherited: 9};
if (Object.getPrototypeOf(a) !== Uint8Array.prototype) throw "initial view prototype";
a["01"] = 5;
try {
    if (Object.setPrototypeOf(a, p) !== a) throw "setPrototypeOf view identity";
} catch (e) { throw "setPrototypeOf extensible view"; }
if (Object.getPrototypeOf(a) !== p || a.inherited !== 9) throw "new view prototype";
if (Object.keys(a).join("|") !== "0|1|2|3|01") throw "exclude inherited keys";
if (Object.getPrototypeOf(b) !== Uint8Array.prototype) throw "sibling view prototype";
if (a["01"] !== 5) throw "named property after replacing prototype";
var rejected = false;
try { Object.setPrototypeOf(p, a); } catch (e) { rejected = e.name === "TypeError"; }
if (!rejected) throw "view prototype cycle";
Object.setPrototypeOf(a, null);
if (Object.getPrototypeOf(a) !== null || a.inherited !== undefined) throw "null view prototype";
if (a["01"] !== 5) throw "named property after clearing prototype";
Object.setPrototypeOf(b, p);
b["01"] = 6;
if (Object.getPrototypeOf(b) !== p || b.inherited !== 9) throw "attach rows after changing prototype";
if (a["01"] !== 5 || b["01"] !== 6) throw "per-view rows after prototype changes";
Object.preventExtensions(b);
if (Object.setPrototypeOf(b, p) !== b) throw "same prototype on non-extensible view";
rejected = false;
try { Object.setPrototypeOf(b, null); } catch (e) { rejected = e.name === "TypeError"; }
if (!rejected || Object.getPrototypeOf(b) !== p) throw "change prototype on non-extensible view";
Object.setPrototypeOf(a, {retained: 12});
a.saved = {value: 13};
// The view is the only long-lived owner of the new prototype and named rows.
for (var i = 0; i < 40; i++) { ({temporary: i}); }
if (a.retained !== 12 || a.saved.value !== 13) throw "view edges after collection";
true;
"#.into());
}
