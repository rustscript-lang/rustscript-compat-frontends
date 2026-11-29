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
