//! Owned-length interpreter receipts for the admitted one-, two-, and
//! four-byte classes: Uint8/Int8/Uint8Clamped, Int16/Uint16, and
//! Int32/Float32.
//!
//! The admitted route allocates a fresh kind-7 byte backing and a kind-8 view
//! directly from the typed-array helper: the ArrayBuffer constructor entry is
//! never called. Guest index errors stay catchable `RangeError`s, the
//! per-buffer byte quota stays a fatal host error, and the backing is rooted
//! across the view reservation so a real collection cannot reclaim it.

const PROBE_FUEL: u64 = 200_000_000;

use pd_vm_compat_frontends::{
    JAVASCRIPT_ES5_PLUGIN, javascript_es5_flavor, reference_array_effective_catalog,
};

fn with_big_stack<T: Send + 'static>(body: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(33_554_432)
        .spawn(body)
        .unwrap()
        .join()
        .unwrap()
}

/// One CLI-catalog run under the production compile/bind services. `Ok` is the
/// halted stack value, `Err` the exact refusal or run failure text.
fn run_outcome(source: &str) -> Result<vm::Value, String> {
    let source = source.to_owned();
    with_big_stack(move || {
        let mut machine =
            pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(&source)
                .unwrap_or_else(|error| panic!("source={source:?} {error:?}"));
        machine.set_jit_config(vm::JitConfig {
            enabled: false,
            ..*machine.jit_config()
        });
        machine.set_fuel(PROBE_FUEL);
        match machine.run() {
            Ok(vm::VmStatus::Halted) => Ok(machine
                .stack()
                .last()
                .cloned()
                .unwrap_or_else(|| panic!("source={source:?} halted with an empty stack"))),
            Ok(other) => Err(format!("{other:?}")),
            Err(error) => Err(format!("{error:?}")),
        }
    })
}

fn run_number(source: &str) -> f64 {
    match run_outcome(source) {
        Ok(vm::Value::Map(map)) => match map.get(&vm::Value::string("number")) {
            Some(vm::Value::Float(number)) => *number,
            other => panic!("source={source:?} non-number box {other:?}"),
        },
        Ok(other) => panic!("source={source:?} non-box value {other:?}"),
        Err(error) => panic!("source={source:?} must halt with a Number: {error}"),
    }
}

fn run_bool(source: &str) -> bool {
    match run_outcome(source) {
        Ok(vm::Value::Map(map)) => {
            assert_eq!(map.get(&vm::Value::string("tag")), Some(&vm::Value::Int(2)));
            match map.get(&vm::Value::string("flag")) {
                Some(vm::Value::Bool(flag)) => *flag,
                other => panic!("source={source:?} non-boolean box {other:?}"),
            }
        }
        Ok(other) => panic!("source={source:?} non-box value {other:?}"),
        Err(error) => panic!("source={source:?} must halt with a Boolean: {error}"),
    }
}

/// Strict host boxing for a halted Number: `tag == 3` plus a `Value::Float`
/// payload. Integral guest numbers must still arrive as `Float`; an `Int`
/// payload here would be an unauthorised Int→f64 shortcut on the host bridge.
fn run_number_box(source: &str) -> f64 {
    match run_outcome(source) {
        Ok(vm::Value::Map(map)) => {
            assert_eq!(
                map.get(&vm::Value::string("tag")),
                Some(&vm::Value::Int(3)),
                "source={source:?} Number box tag"
            );
            match map.get(&vm::Value::string("number")) {
                Some(vm::Value::Float(number)) => *number,
                other => {
                    panic!("source={source:?} Number box must carry a strict Float: {other:?}")
                }
            }
        }
        Ok(other) => panic!("source={source:?} non-box value {other:?}"),
        Err(error) => panic!("source={source:?} must halt with a Number: {error}"),
    }
}

/// The catalog this suite must stay independent of: it carries no
/// `typescript::throw_error` adapter.
fn base_catalog() -> std::sync::Arc<vm::HostApiCatalog> {
    reference_array_effective_catalog()
}

fn parse_with_catalog(
    source: &str,
    catalog: &std::sync::Arc<vm::HostApiCatalog>,
) -> Result<(), String> {
    let context = vm::SourceFrontendContext {
        source_id: 0,
        original_path: None,
        phase: vm::ParsePhase::Standalone,
        host_api_catalog: Some(catalog),
        imports: &[],
    };
    vm::SourcePlugin::parse_source(&JAVASCRIPT_ES5_PLUGIN, source, &context)
        .map(|_| ())
        .map_err(|error| format!("{error:?}"))
}

fn parse_without_throw_adapter(source: &str) -> Result<(), String> {
    parse_with_catalog(source, &base_catalog())
}

fn compile_without_throw_adapter(source: &str) -> Result<(), String> {
    let source = source.to_owned();
    with_big_stack(move || {
        vm::compile_source_with_flavor_and_options_with_capture_certification(
            &source,
            javascript_es5_flavor(),
            vm::CompileSourceFileOptions::new()
                .with_source_plugin(&JAVASCRIPT_ES5_PLUGIN)
                .with_host_api_catalog(base_catalog()),
        )
        .map(|_| ())
        .map_err(|error| format!("{error:?}"))
    })
}

#[test]
fn u8_owned_length_basic_interpreter() {
    assert_eq!(run_number("new Uint8Array(4).length;"), 4.0);
    assert!(run_bool(
        r#"
        var a = new Uint8Array(4);
        var zeros = a[0] === 0 && a[1] === 0 && a[2] === 0 && a[3] === 0;
        var buffer = a.buffer;
        var attributes = a.length === 4 && a.byteLength === 4 &&
            a.byteOffset === 0 && buffer.byteLength === 4;
        var identity = a.buffer === buffer;
        var b = new Uint8Array(4);
        var independent = b.buffer !== a.buffer && b.buffer !== buffer;
        var alias = new Uint8Array(buffer);
        a[1] = 255;
        alias[2] = 7;
        var shared = alias.buffer === buffer && alias.length === 4 &&
            alias.byteLength === 4 && alias.byteOffset === 0 &&
            alias[1] === 255 && a[2] === 7;
        var prototype = Object.getPrototypeOf(a) === Uint8Array.prototype &&
            a.constructor === Uint8Array;
        zeros && attributes && identity && independent && shared && prototype;
    "#,
    ));
}

const I32_OWNED_STORAGE: &str = r#"
    var a = new Int32Array(4);
    var b = new Int32Array(4);
    if (a.length !== 4 || a.byteLength !== 16 || a.byteOffset !== 0) throw "view bounds";
    var backing = a.buffer;
    if (backing.byteLength !== 16 || backing === b.buffer || a.buffer !== backing) throw "owned backing";
    if (Object.getPrototypeOf(a) !== Int32Array.prototype || a.constructor !== Int32Array) throw "prototype";
    if (Object.getPrototypeOf(backing) !== ArrayBuffer.prototype) throw "backing prototype";
    a[0] === 0 && a[1] === 0 && a[2] === 0 && a[3] === 0;
"#;

const I32_OWNED_BYTES: &str = r#"
    var a = new Int32Array(4);
    var b = new Int32Array(4);
    var bytes = new Uint8Array(a.buffer);
    a[0] = 0x81020304;
    if (a[0] !== -2130574588 || b[0] !== 0) throw "signed write";
    bytes[0] === 4 && bytes[1] === 3 && bytes[2] === 2 && bytes[3] === 129;
"#;

const I32_OWNED_ALIAS: &str = r#"
    var a = new Int32Array(4);
    var backing = a.buffer;
    var bytes = new Uint8Array(backing);
    a[1] = 2147483648.9;
    a[2] = -2147483649.9;
    if (a[1] !== -2147483648 || a[2] !== 2147483647) throw "wrap and truncate";
    var window = new Int32Array(backing, 4, 2);
    if (window.buffer !== backing || window.byteOffset !== 4 || window.length !== 2) throw "shared window";
    bytes[4] = 17;
    if (window[0] !== -2147483631 || a[1] !== -2147483631) throw "byte alias";
    window[1] = 0x01020304;
    a[2] === 16909060 && bytes[8] === 4 && bytes[11] === 1;
"#;

#[test]
fn i32_owned_length_storage() {
    assert!(run_bool(I32_OWNED_STORAGE));
    assert!(run_bool(I32_OWNED_BYTES));
    assert!(run_bool(I32_OWNED_ALIAS));
}

/// Host-side reads of a signed 32-bit slot must box the exact f64 bits of the
/// stored value: `tag == 3` and a strict `Float` payload, never an `Int`.
#[test]
fn i32_owned_length_host_float_box() {
    // 0x81020304 reinterpreted as int32 is exactly -2130574588.
    let wrapped = "var a = new Int32Array(4); a[0] = 0x81020304; a[0];";
    assert_eq!(
        run_number_box(wrapped).to_bits(),
        (-2130574588.0_f64).to_bits()
    );

    // ToInt32 truncates and then wraps across the 2^31 boundary both ways.
    let above = "var a = new Int32Array(4); a[0] = 2147483648.9; a[0];";
    assert_eq!(
        run_number_box(above).to_bits(),
        (-2147483648.0_f64).to_bits()
    );
    let below = "var a = new Int32Array(4); a[1] = -2147483649.9; a[1];";
    assert_eq!(
        run_number_box(below).to_bits(),
        (2147483647.0_f64).to_bits()
    );

    // A negative fraction truncates to -0 and the int32 slot holds +0, so the
    // read must box positive zero, not the negative-zero IEEE pattern.
    let zero = "var a = new Int32Array(4); a[2] = -0.9; a[2];";
    let zero_bits = run_number_box(zero).to_bits();
    assert_eq!(zero_bits, 0.0_f64.to_bits(), "int32 read must box +0.0");
    assert_ne!(
        zero_bits,
        (-0.0_f64).to_bits(),
        "int32 read must not box -0.0"
    );

    // NaN is not storable: it converts to +0 on write and reads back as a
    // finite Float, while a genuine NaN guest value still boxes as NaN.
    let nan_slot = "var a = new Int32Array(4); a[3] = NaN; a[3];";
    let nan_slot_value = run_number_box(nan_slot);
    assert_eq!(nan_slot_value.to_bits(), 0.0_f64.to_bits());
    assert!(nan_slot_value.is_finite());
    assert!(
        run_number_box("NaN;").is_nan(),
        "NaN must box in the NaN category"
    );
}

const I32_OWNED_CONVERSION: &str = r#"
    function len(x) { return new Int32Array(x).length; }
    if (new Int32Array().byteLength !== 0 || len(undefined) !== 0) throw "missing or undefined";
    if (len(null) !== 0 || len(NaN) !== 0) throw "null or NaN";
    if (len(true) !== 1 || len(false) !== 0) throw "boolean";
    if (len("4") !== 4 || len("junk") !== 0) throw "string";
    len(2.9) === 2 && len(-0.9) === 0;
"#;

const I32_OWNED_TAIL: &str = r#"
    var C = Int32Array;
    var tail = {n: 0, valueOf: function() { "use strict"; this.n++; return 8193; }};
    var order = 0;
    var v = new C((order = order * 10 + 2), (order = order * 10 + 3, tail));
    v.buffer.byteLength === 8 && order === 23 && tail.n === 0;
"#;

const I32_OWNED_INDEX_ERRORS: &str = r#"
    function invalid(x) {
        try { new Int32Array(x); } catch (e) {
            return e.name === "RangeError" && e.message === "invalid array index";
        }
        return false;
    }
    if (!invalid(-1)) throw "negative";
    if (!invalid(Infinity)) throw "infinite";
    invalid(1073741824);
"#;

#[test]
fn i32_owned_length_conversion() {
    assert!(run_bool(I32_OWNED_CONVERSION));
    assert!(run_bool(I32_OWNED_TAIL));
    assert!(run_bool(I32_OWNED_INDEX_ERRORS));
}

const I32_OWNED_CATCH_QUOTA: &str = r#"
    function f() {
        var C = Int32Array;
        try { throw 8193; }
        catch (NaN) {
            try { return new C(NaN, 0).length; } catch (e) { return -1; }
        }
    }
"#;

#[test]
fn i32_owned_length_quota_catalog() {
    for source in [
        "function f(x){ return new Int32Array(8193, x); }",
        "function f(x){ return new Int32Array(x); }",
        "function f(x){ var C = Int32Array; return new C(x); }",
        I32_OWNED_CATCH_QUOTA,
    ] {
        let error = parse_without_throw_adapter(source)
            .expect_err("reachable Int32 owned quota must require the fatal adapter");
        assert!(
            error.contains("typescript::throw_error"),
            "{source}: {error}"
        );
        assert!(
            error.contains("JavaScript Int32Array quota handling"),
            "{source}: {error}"
        );
    }
    // The Float32 class shares this suite, so its unknown-length form is a
    // reachable quota for the Float32 site, not a catalog-free refusal.
    let float32_unknown = "function f(x){ return new Float32Array(x); }";
    let error = parse_without_throw_adapter(float32_unknown)
        .expect_err("reachable Float32 owned quota must require the fatal adapter");
    assert!(
        error.contains("typescript::throw_error"),
        "{float32_unknown}: {error}"
    );
    assert!(
        error.contains("JavaScript Float32Array quota handling"),
        "{float32_unknown}: {error}"
    );
    // The Float64 class shares this suite, so its unknown-length form is a
    // reachable quota for the Float64 site, not a catalog-free refusal.
    let float64_unknown = "function f(x){ return new Float64Array(x); }";
    let error = parse_without_throw_adapter(float64_unknown)
        .expect_err("reachable Float64 owned quota must require the fatal adapter");
    assert!(
        error.contains("typescript::throw_error"),
        "{float64_unknown}: {error}"
    );
    assert!(
        error.contains("JavaScript Float64Array quota handling"),
        "{float64_unknown}: {error}"
    );
    let safe_unknown_tail = "function f(x){ return new Int32Array(8192.9, x).buffer.byteLength; }";
    for source in [
        safe_unknown_tail,
        "function f(){ return new Int32Array(1073741824); }",
        "function f(){ return new Int32Array(-1); }",
        "function f(){ return new Int32Array(Infinity); }",
        "function f(Int32Array, x){ try { new Int32Array(x); } catch (e) { return e.name; } }",
        "function f(){ return new Uint32Array(2); }",
    ] {
        parse_without_throw_adapter(source)
            .unwrap_or_else(|error| panic!("{source} must stay catalog-free: {error}"));
    }
    compile_without_throw_adapter(safe_unknown_tail).unwrap();
    // A safe Uint32Array length stays catalog-free. An unproven actual can
    // reach the fatal quota through either owned-length or real-array copy.
    let uint32_unknown = "function f(x){ return new Uint32Array(x); }";
    let error = parse_without_throw_adapter(uint32_unknown)
        .expect_err("an unproven Uint32Array actual needs the fatal quota adapter");
    assert!(
        error.contains("typescript::throw_error"),
        "{uint32_unknown}: {error}"
    );
    assert!(
        error.contains("JavaScript Uint32Array quota handling"),
        "{uint32_unknown}: {error}"
    );
}

const I32_OWNED_LIMIT: &str = r#"
    var v = new Int32Array(8192.9);
    if (v.length !== 8192 || v.byteLength !== 32768) throw "view limit";
    if (v.buffer.byteLength !== 32768 || v.byteOffset !== 0) throw "backing limit";
    if (v[8191] !== 0) throw "zero fill";
    v[8191] = -1;
    v[0] === 0 && v[8191] === -1;
"#;

#[test]
fn i32_owned_length_quota_runtime() {
    // Pinned MicroQuickJS accepts 8193; Compat caps the backing at 32768 bytes.
    assert_host_quota(&format!("{I32_OWNED_CATCH_QUOTA}\nf();"));
    assert!(run_bool(I32_OWNED_LIMIT));
    owned_quota_observer_probe("new Int32Array(8193);");
}

const I32_OWNED_GC: &str = r#"
    var v = new Int32Array(4);
    Object.setPrototypeOf(v, Object.create(Int32Array.prototype));
    Object.getPrototypeOf(v).inherited = {value: 13};
    v["01"] = {value: 14};
    v[0] = 0x81020304;
    var n = v.length;
    if (v.inherited.value !== 13) throw "view prototype lost after collection";
    if (v["01"].value !== 14) throw "view named value lost after collection";
    v[1] = -1;
    n === 4 && v[0] === -2130574588 && v[1] === -1 &&
        v[2] === 0 && v[3] === 0 && v.buffer.byteLength === 16;
"#;

#[test]
fn i32_owned_length_gc() {
    static OBS: OwnedGcObserver = OwnedGcObserver {
        element: 6,
        width: 4,
    };
    with_big_stack(|| {
        let mut machine = probe_vm_with_observer(I32_OWNED_GC, &OBS, "owned-length-gc");
        assert_eq!(
            machine.run().expect("Int32 GC probe must halt"),
            vm::VmStatus::Halted
        );
        let Some(vm::Value::Map(map)) = machine.stack().last() else {
            panic!("missing Boolean box");
        };
        assert_eq!(map.get(&vm::Value::string("tag")), Some(&vm::Value::Int(2)));
        assert_eq!(
            map.get(&vm::Value::string("flag")),
            Some(&vm::Value::Bool(true))
        );
        owned_broken_root_probe(I32_OWNED_GC);
    });
}

#[test]
fn u32_owned_length_gc() {
    static OBS: OwnedGcObserver = OwnedGcObserver {
        element: 7,
        width: 4,
    };
    let source = r#"
        var v = new Uint32Array(4);
        if (Object.getPrototypeOf(v) !== Uint32Array.prototype) throw "view prototype";
        Object.setPrototypeOf(v, Object.create(Uint32Array.prototype));
        Object.getPrototypeOf(v).inherited = {value: 13};
        v["01"] = {value: 14};
        v[0] = 0x81020304;
        var n = v.length;
        if (v.inherited.value !== 13) throw "view prototype lost after collection";
        if (v["01"].value !== 14) throw "view named value lost after collection";
        v[1] = 4294967295;
        n === 4 && v[0] === 2164392708 && v[1] === 4294967295 &&
            v[2] === 0 && v[3] === 0 && v.buffer.byteLength === 16;
    "#;
    with_big_stack(move || {
        let mut machine = probe_vm_with_observer(source, &OBS, "owned-length-gc");
        assert_eq!(machine.run().unwrap(), vm::VmStatus::Halted);
        let Some(vm::Value::Map(map)) = machine.stack().last() else {
            panic!("missing Boolean box");
        };
        assert_eq!(map.get(&vm::Value::string("tag")), Some(&vm::Value::Int(2)));
        assert_eq!(map.get(&vm::Value::string("flag")), Some(&vm::Value::Bool(true)));
        owned_broken_root_probe(source);
    });
}

const U16_OWNED_STORAGE: &str = r#"
    var a = new Uint16Array(4);
    var b = new Uint16Array(4);
    if (a.length !== 4 || a.byteLength !== 8 || a.byteOffset !== 0) throw "view bounds";
    var backing = a.buffer;
    if (backing.byteLength !== 8 || backing === b.buffer || a.buffer !== backing) throw "owned backing";
    if (Object.getPrototypeOf(a) !== Uint16Array.prototype || a.constructor !== Uint16Array) throw "prototype";
    if (Object.getPrototypeOf(backing) !== ArrayBuffer.prototype) throw "backing prototype";
    if (a[0] !== 0 || a[1] !== 0 || a[2] !== 0 || a[3] !== 0) throw "zero fill";
    var bytes = new Uint8Array(backing);
    a[0] = -1;
    a[1] = 65536.9;
    if (a[0] !== 65535 || a[1] !== 0 || b[0] !== 0) throw "unsigned write";
    if (bytes[0] !== 255 || bytes[1] !== 255 || bytes[2] !== 0 || bytes[3] !== 0) throw "byte order";
    var window = new Uint16Array(backing, 2, 2);
    if (window.buffer !== backing || window.byteOffset !== 2 || window.length !== 2) throw "shared window";
    bytes[2] = 52;
    bytes[3] = 128;
    if (window[0] !== 32820 || a[1] !== 32820) throw "byte alias";
    window[1] = 4660;
    a[2] === 4660 && bytes[4] === 52 && bytes[5] === 18;
"#;

#[test]
fn u16_owned_length_storage() {
    assert!(run_bool(U16_OWNED_STORAGE));
}

const U16_OWNED_CONVERSION: &str = r#"
    function len(x) { return new Uint16Array(x).length; }
    if (new Uint16Array().byteLength !== 0 || len(undefined) !== 0) throw "missing or undefined";
    if (len(null) !== 0 || len(NaN) !== 0) throw "null or NaN";
    if (len(true) !== 1 || len(false) !== 0) throw "boolean";
    if (len("4") !== 4 || len("junk") !== 0) throw "string";
    if (len(2.9) !== 2 || len(-0.9) !== 0) throw "truncate";
    var C = Uint16Array;
    var tail = {n: 0, valueOf: function() { "use strict"; this.n++; return 16385; }};
    var order = 0;
    var v = new C((order = order * 10 + 2), (order = order * 10 + 3, tail));
    v.buffer.byteLength === 4 && order === 23 && tail.n === 0;
"#;

const U16_OWNED_INDEX_ERRORS: &str = r#"
    function invalid(x) {
        try { new Uint16Array(x); } catch (e) {
            return e.name === "RangeError" && e.message === "invalid array index";
        }
        return false;
    }
    if (!invalid(-1)) throw "negative";
    if (!invalid(Infinity)) throw "infinite";
    invalid(1073741824);
"#;

#[test]
fn u16_owned_length_conversion() {
    assert!(run_bool(U16_OWNED_CONVERSION));
    assert!(run_bool(U16_OWNED_INDEX_ERRORS));
}

const U16_OWNED_CATCH_QUOTA: &str = r#"
    function f() {
        var C = Uint16Array;
        try { throw 16385; }
        catch (NaN) {
            try { return new C(NaN, 0).length; } catch (e) { return -1; }
        }
    }
"#;

#[test]
fn u16_owned_length_quota_catalog() {
    for source in [
        "function f(x){ return new Uint16Array(16385, x); }",
        "function f(x){ return new Uint16Array(x); }",
        U16_OWNED_CATCH_QUOTA,
    ] {
        let error = parse_without_throw_adapter(source)
            .expect_err("reachable Uint16 owned quota must require the fatal adapter");
        assert!(
            error.contains("typescript::throw_error"),
            "{source}: {error}"
        );
        assert!(
            error.contains("JavaScript Uint16Array quota handling"),
            "{source}: {error}"
        );
    }
    let safe_unknown_tail =
        "function f(x){ return new Uint16Array(16384.9, x).buffer.byteLength; }";
    for source in [
        safe_unknown_tail,
        "function f(){ return new Uint16Array(1073741824); }",
        "function f(){ return new Uint16Array(-1); }",
        "function f(){ return new Uint16Array(Infinity); }",
        "function f(Uint16Array, x){ try { new Uint16Array(x); } catch (e) { return e.name; } }",
        "function f(){ return new Uint32Array(2); }",
    ] {
        parse_without_throw_adapter(source)
            .unwrap_or_else(|error| panic!("{source} must stay catalog-free: {error}"));
    }
    compile_without_throw_adapter(safe_unknown_tail).unwrap();
}

const U16_OWNED_LIMIT: &str = r#"
    var v = new Uint16Array(16384.9);
    if (v.length !== 16384 || v.byteLength !== 32768) throw "view limit";
    if (v.buffer.byteLength !== 32768 || v.byteOffset !== 0) throw "backing limit";
    if (v[16383] !== 0) throw "zero fill";
    v[16383] = -1;
    v[0] === 0 && v[16383] === 65535;
"#;

#[test]
fn u16_owned_length_quota_runtime() {
    // Pinned MicroQuickJS accepts 16385; Compat caps the backing at 32768 bytes.
    assert_host_quota(&format!("{U16_OWNED_CATCH_QUOTA}\nf();"));
    assert!(run_bool(U16_OWNED_LIMIT));
    owned_quota_observer_probe("new Uint16Array(16385);");
}

const U16_OWNED_GC: &str = r#"
    var v = new Uint16Array(4);
    Object.setPrototypeOf(v, Object.create(Uint16Array.prototype));
    Object.getPrototypeOf(v).inherited = {value: 13};
    v["01"] = {value: 14};
    v[0] = 32937;
    var n = v.length;
    if (v.inherited.value !== 13) throw "view prototype lost after collection";
    if (v["01"].value !== 14) throw "view named value lost after collection";
    v[1] = -1;
    n === 4 && v[0] === 32937 && v[1] === 65535 &&
        v[2] === 0 && v[3] === 0 && v.buffer.byteLength === 8;
"#;

#[test]
fn u16_owned_length_gc() {
    static OBS: OwnedGcObserver = OwnedGcObserver {
        element: 5,
        width: 2,
    };
    with_big_stack(|| {
        let mut machine = probe_vm_with_observer(U16_OWNED_GC, &OBS, "owned-length-gc");
        assert_eq!(
            machine.run().expect("Uint16 GC probe must halt"),
            vm::VmStatus::Halted
        );
        let Some(vm::Value::Map(map)) = machine.stack().last() else {
            panic!("missing Boolean box");
        };
        assert_eq!(map.get(&vm::Value::string("tag")), Some(&vm::Value::Int(2)));
        assert_eq!(
            map.get(&vm::Value::string("flag")),
            Some(&vm::Value::Bool(true))
        );
        owned_broken_root_probe(U16_OWNED_GC);
    });
}

const I16_OWNED_STORAGE: &str = r#"
    var a = new Int16Array(4);
    var b = new Int16Array(4);
    if (a.length !== 4 || a.byteLength !== 8 || a.byteOffset !== 0) throw "view bounds";
    var backing = a.buffer;
    if (backing.byteLength !== 8 || backing === b.buffer || a.buffer !== backing) throw "owned backing";
    if (Object.getPrototypeOf(a) !== Int16Array.prototype || a.constructor !== Int16Array) throw "prototype";
    if (Object.getPrototypeOf(backing) !== ArrayBuffer.prototype) throw "backing prototype";
    if (a[0] !== 0 || a[3] !== 0) throw "zero fill";
    var bytes = new Uint8Array(backing);
    a[0] = 32768.9;
    a[1] = -32769.9;
    if (a[0] !== -32768 || a[1] !== 32767 || b[0] !== 0) throw "signed write";
    if (bytes[0] !== 0 || bytes[1] !== 128 || bytes[2] !== 255 || bytes[3] !== 127) throw "byte order";
    var window = new Int16Array(backing, 2, 2);
    if (window[0] !== 32767 || window.byteOffset !== 2 || window.length !== 2) throw "shared window";
    bytes[5] = 255;
    window[1] === -256 && a[2] === -256;
"#;

#[test]
fn i16_owned_length_storage() {
    assert!(run_bool(I16_OWNED_STORAGE));
}

const I16_OWNED_CONVERSION: &str = r#"
    function len(x) { return new Int16Array(x).length; }
    if (new Int16Array().byteLength !== 0 || len(undefined) !== 0) throw "missing or undefined";
    if (len(null) !== 0 || len(NaN) !== 0) throw "null or NaN";
    if (len(true) !== 1 || len(false) !== 0) throw "boolean";
    if (len("4") !== 4 || len("junk") !== 0) throw "string";
    if (len(2.9) !== 2 || len(-0.9) !== 0) throw "truncate";
    var C = Int16Array;
    var tail = {n: 0, valueOf: function() { "use strict"; this.n++; return 16385; }};
    var order = 0;
    var v = new C((order = order * 10 + 2), (order = order * 10 + 3, tail));
    if (v.buffer.byteLength !== 4 || order !== 23 || tail.n !== 0) throw "actual order";
    var hit = 0;
    try { new Int16Array(-1); } catch (negative) {
        if (negative.name === "RangeError" && negative.message === "invalid array index") hit++;
    }
    try { new Int16Array(1073741824); } catch (wide) {
        if (wide.name === "RangeError" && wide.message === "invalid array index") hit++;
    }
    hit === 2;
"#;

#[test]
fn i16_owned_length_conversion() {
    assert!(run_bool(I16_OWNED_CONVERSION));
}

const I16_OWNED_CATCH_QUOTA: &str = r#"
    function f() {
        var C = Int16Array;
        try { throw 16385; }
        catch (NaN) {
            try { return new C(NaN, 0).length; } catch (e) { return -1; }
        }
    }
"#;

#[test]
fn i16_owned_length_quota_catalog() {
    for source in [
        "function f(x){ return new Int16Array(16385, x); }",
        "function f(x){ return new Int16Array(x); }",
        I16_OWNED_CATCH_QUOTA,
    ] {
        let error = parse_without_throw_adapter(source)
            .expect_err("reachable Int16 owned quota must require the fatal adapter");
        assert!(
            error.contains("typescript::throw_error"),
            "{source}: {error}"
        );
        assert!(
            error.contains("JavaScript Int16Array quota handling"),
            "{source}: {error}"
        );
    }
    let safe_unknown_tail = "function f(x){ return new Int16Array(16384.9, x).buffer.byteLength; }";
    for source in [
        safe_unknown_tail,
        "function f(){ return new Int16Array(1073741824); }",
        "function f(){ return new Int16Array(-1); }",
        "function f(Int16Array, x){ try { new Int16Array(x); } catch (e) { return e.name; } }",
        "function f(){ return new Uint32Array(2); }",
    ] {
        parse_without_throw_adapter(source)
            .unwrap_or_else(|error| panic!("{source} must stay catalog-free: {error}"));
    }
    compile_without_throw_adapter(safe_unknown_tail).unwrap();
}

const I16_OWNED_LIMIT: &str = r#"
    var v = new Int16Array(16384.9);
    if (v.length !== 16384 || v.byteLength !== 32768) throw "view limit";
    if (v.buffer.byteLength !== 32768 || v.byteOffset !== 0) throw "backing limit";
    if (v[16383] !== 0) throw "zero fill";
    v[16383] = 65535;
    v[0] === 0 && v[16383] === -1;
"#;

#[test]
fn i16_owned_length_quota_runtime() {
    // Compat's fatal byte cap is intentional; pinned MicroQuickJS accepts 16385.
    assert_host_quota(&format!("{I16_OWNED_CATCH_QUOTA}\nf();"));
    assert!(run_bool(I16_OWNED_LIMIT));
    owned_quota_observer_probe("new Int16Array(16385);");
}

const I16_OWNED_GC: &str = r#"
    var v = new Int16Array(4);
    Object.setPrototypeOf(v, Object.create(Int16Array.prototype));
    Object.getPrototypeOf(v).inherited = {value: 13};
    v["01"] = {value: 14};
    v[0] = -32599;
    var n = v.length;
    if (v.inherited.value !== 13) throw "view prototype lost after collection";
    if (v["01"].value !== 14) throw "view named value lost after collection";
    v[1] = 65535;
    n === 4 && v[0] === -32599 && v[1] === -1 &&
        v[2] === 0 && v[3] === 0 && v.buffer.byteLength === 8;
"#;

#[test]
fn i16_owned_length_gc() {
    static OBS: OwnedGcObserver = OwnedGcObserver {
        element: 4,
        width: 2,
    };
    with_big_stack(|| {
        let mut machine = probe_vm_with_observer(I16_OWNED_GC, &OBS, "owned-length-gc");
        assert_eq!(
            machine.run().expect("Int16 GC probe must halt"),
            vm::VmStatus::Halted
        );
        let Some(vm::Value::Map(map)) = machine.stack().last() else {
            panic!("missing Boolean box");
        };
        assert_eq!(
            map.get(&vm::Value::string("flag")),
            Some(&vm::Value::Bool(true))
        );
        owned_broken_root_probe(I16_OWNED_GC);
    });
}

const F32_OWNED_GC: &str = r#"
    var v = new Float32Array(4);
    Object.setPrototypeOf(v, Object.create(Float32Array.prototype));
    Object.getPrototypeOf(v).inherited = {value: 13};
    v["01"] = {value: 14};
    v[0] = 1;
    var n = v.length;
    if (v.inherited.value !== 13) throw "view prototype lost after collection";
    if (v["01"].value !== 14) throw "view named value lost after collection";
    v[1] = -0;
    n === 4 && v[0] === 1 && 1 / v[1] === -Infinity &&
        v[2] === 0 && 1 / v[2] === Infinity && v[3] === 0 &&
        v.buffer.byteLength === 16;
"#;

#[test]
fn f32_owned_length_gc() {
    static OBS: OwnedGcObserver = OwnedGcObserver {
        element: 8,
        width: 4,
    };
    with_big_stack(|| {
        let mut machine = probe_vm_with_observer(F32_OWNED_GC, &OBS, "owned-length-gc");
        assert_eq!(
            machine.run().expect("Float32 GC probe must halt"),
            vm::VmStatus::Halted
        );
        let Some(vm::Value::Map(map)) = machine.stack().last() else {
            panic!("missing Boolean box");
        };
        assert_eq!(
            map.get(&vm::Value::string("tag")),
            Some(&vm::Value::Int(2))
        );
        assert_eq!(
            map.get(&vm::Value::string("flag")),
            Some(&vm::Value::Bool(true))
        );
        owned_broken_root_probe(F32_OWNED_GC);
    });
}

#[test]
fn u8clamped_owned_length_storage() {
    assert_eq!(run_number("new Uint8ClampedArray(4).length;"), 4.0);
    assert!(run_bool(
        r#"
        var a = new Uint8ClampedArray(4);
        var b = new Uint8ClampedArray(4);
        var backing = a.buffer;
        if (a.length !== 4 || a.byteLength !== 4 || a.byteOffset !== 0) throw "view bounds";
        if (backing.byteLength !== 4 || a.buffer !== backing || b.buffer === backing) throw "owned backing";
        if (Object.getPrototypeOf(a) !== Uint8ClampedArray.prototype) throw "prototype";
        if (a.constructor !== Uint8ClampedArray) throw "constructor";
        if (a[0] !== 0 || a[1] !== 0 || a[2] !== 0 || a[3] !== 0) throw "zero fill";
        a[0] = 128.5;
        a[1] = 127.5;
        a[2] = -1;
        a[3] = 256;
        if (a[0] !== 128 || a[1] !== 128 || a[2] !== 0 || a[3] !== 255) throw "clamped write";
        var bytes = new Uint8Array(backing);
        if (bytes[0] !== 128 || bytes[3] !== 255 || b[3] !== 0) throw "shared versus owned bytes";
        var window = new Uint8ClampedArray(backing, 1, 2);
        if (window[0] !== 128 || window.byteOffset !== 1 || window.length !== 2) throw "shared window";
        bytes[2] = 73;
        window[1] === 73 && a[2] === 73;
    "#,
    ));
}

#[test]
fn u8clamped_owned_length_conversion() {
    assert!(run_bool(
        r#"
        function len(x) { return new Uint8ClampedArray(x).length; }
        if (new Uint8ClampedArray().length !== 0 || len(undefined) !== 0) throw "missing or undefined";
        if (len(null) !== 0 || len(NaN) !== 0) throw "null or NaN";
        if (len(true) !== 1 || len(false) !== 0) throw "boolean";
        if (len(" 4 ") !== 4 || len("junk") !== 0) throw "string";
        if (len(2.9) !== 2 || len(-0.9) !== 0) throw "truncate";
        var C = Uint8ClampedArray;
        var tail = {n: 0, valueOf: function() { "use strict"; this.n = this.n + 1; return 32769; }};
        var order = 0;
        var v = new C((order = order * 10 + 2), (order = order * 10 + 3, tail));
        if (v.buffer.byteLength !== 2 || order !== 23 || tail.n !== 0) throw "actual order";
        var hit = 0;
        try { new C(1073741824); } catch (wide) {
            if (wide.name === "RangeError" && wide.message === "invalid array index") hit = hit + 1;
        }
        try { new C(tail); } catch (object) {
            if (object.name === "TypeError" && object.message === "unsupported object class") hit = hit + 2;
        }
        var callable = function(){};
        try { new C(callable); } catch (error) {
            if (error.name === "TypeError" && error.message === "unsupported object class") hit = hit + 4;
        }
        hit === 7 && tail.n === 0;
    "#,
    ));
}

const U8CLAMPED_CATCH_QUOTA: &str = r#"
    function f() {
        var C = Uint8ClampedArray;
        try { throw 32769; }
        catch (NaN) {
            try { return new C(NaN, 0).length; } catch (e) { return -1; }
        }
    }
"#;

#[test]
fn u8clamped_owned_length_quota_catalog() {
    for source in [
        U8CLAMPED_CATCH_QUOTA,
        "function f(x){ return new Uint8ClampedArray(32769, x); }",
        "function f(x){ return new Uint8ClampedArray(x); }",
    ] {
        let error = compile_without_throw_adapter(source)
            .expect_err("reachable Uint8ClampedArray owned quota must require the fatal adapter");
        assert!(
            error.contains("typescript::throw_error"),
            "{source}: {error}"
        );
        assert!(
            error.contains("JavaScript Uint8ClampedArray quota handling"),
            "{source}: {error}"
        );
    }
    let safe_unknown_tail =
        "function f(x){ return new Uint8ClampedArray(4, x).buffer.byteLength; }";
    for source in [
        safe_unknown_tail,
        "function f(x){ return new Uint8ClampedArray(32768.9, x).length; }",
        "function f(){ return new Uint8ClampedArray(1073741824).length; }",
        "function f(Uint8ClampedArray, x){ try { new Uint8ClampedArray(x); } catch (e) { return e.name; } }",
    ] {
        parse_without_throw_adapter(source)
            .unwrap_or_else(|error| panic!("{source} must stay catalog-free: {error}"));
    }
    compile_without_throw_adapter(safe_unknown_tail).unwrap();
}

#[test]
fn u8clamped_owned_length_quota_runtime() {
    // The pinned MicroQuickJS accepts 32769; Compat's byte cap is intentional.
    assert_host_quota(&format!("{U8CLAMPED_CATCH_QUOTA}\nf();"));
    assert!(run_bool(
        r#"
        var v = new Uint8ClampedArray(32768);
        if (v.length !== 32768 || v.byteLength !== 32768) throw "view limit";
        if (v.buffer.byteLength !== 32768 || v.byteOffset !== 0) throw "backing limit";
        v[0] === 0 && v[32767] === 0;
    "#,
    ));
    owned_quota_observer_probe("new Uint8ClampedArray(32769);");
}

#[test]
fn u8clamped_owned_length_gc() {
    static OBS: OwnedGcObserver = OwnedGcObserver {
        element: 3,
        width: 1,
    };
    let source = r#"
        var v = new Uint8ClampedArray(4);
        Object.setPrototypeOf(v, Object.create(Uint8ClampedArray.prototype));
        Object.getPrototypeOf(v).inherited = {value: 13};
        v["01"] = {value: 14};
        v[0] = 168.9;
        var n = v.length;
        if (v.inherited.value !== 13) throw "view prototype lost after collection";
        if (v["01"].value !== 14) throw "view named value lost after collection";
        v[1] = 256;
        n === 4 && v[0] === 169 && v[1] === 255 &&
            v[2] === 0 && v[3] === 0 && v.buffer.byteLength === 4;
    "#;
    with_big_stack(|| {
        let mut machine = probe_vm_with_observer(source, &OBS, "owned-length-gc");
        assert_eq!(
            machine.run().expect("Uint8ClampedArray GC probe must halt"),
            vm::VmStatus::Halted
        );
        let Some(vm::Value::Map(map)) = machine.stack().last() else {
            panic!("missing Boolean box");
        };
        assert_eq!(
            map.get(&vm::Value::string("flag")),
            Some(&vm::Value::Bool(true))
        );
        owned_broken_root_probe(source);
    });
}

const I8_OWNED_STORAGE: &str = r#"
    var a = new Int8Array(4);
    var b = new Int8Array(4);
    if (a.length !== 4 || a.byteLength !== 4 || a.byteOffset !== 0) throw "view bounds";
    var backing = a.buffer;
    if (backing.byteLength !== 4 || backing === b.buffer) throw "owned backing";
    if (a.buffer !== backing) throw "backing identity";
    if (Object.getPrototypeOf(a) !== Int8Array.prototype) throw "prototype";
    if (a.constructor !== Int8Array) throw "constructor";
    if (a[0] !== 0 || a[3] !== 0) throw "zero fill";
    var bytes = new Uint8Array(backing);
    a[0] = 128.9;
    if (a[0] !== -128 || bytes[0] !== 128 || b[0] !== 0) throw "signed write";
    bytes[1] = 255;
    var window = new Int8Array(backing, 1, 2);
    if (window[0] !== -1 || window.byteOffset !== 1 || window.length !== 2) throw "shared window";
    window[1] = -129;
    a[2] === 127 && bytes[2] === 127;
"#;

#[test]
fn i8_owned_length_signed_storage() {
    assert!(run_bool(I8_OWNED_STORAGE));
}

const I8_OWNED_CONVERSION: &str = r#"
    function len(x) { return new Int8Array(x).length; }
    if (new Int8Array().length !== 0 || len(undefined) !== 0) throw "missing or undefined";
    if (len(null) !== 0 || len(NaN) !== 0) throw "null or NaN";
    if (len(true) !== 1 || len(false) !== 0) throw "boolean";
    if (len("4") !== 4 || len("junk") !== 0) throw "string";
    if (len(2.9) !== 2 || len(-0.9) !== 0) throw "truncate";
    var C = Int8Array;
    var tail = {n: 0, valueOf: function() { "use strict"; this.n = this.n + 1; return 32769; }};
    var order = 0;
    var v = new C((order = order * 10 + 2), (order = order * 10 + 3, tail));
    if (v.buffer.byteLength !== 2 || order !== 23 || tail.n !== 0) throw "actual order";
    var hit = 0;
    try { new Int8Array(-1); } catch (negative) {
        if (negative.name === "RangeError" && negative.message === "invalid array index") hit = hit + 1;
    }
    try { new Int8Array(1073741824); } catch (wide) {
        if (wide.name === "RangeError" && wide.message === "invalid array index") hit = hit + 2;
    }
    try { new Int8Array(tail); } catch (object) {
        if (object.name === "TypeError" && object.message === "unsupported object class") hit = hit + 4;
    }
    hit === 7 && tail.n === 0;
"#;

#[test]
fn i8_owned_length_primitive_conversion() {
    assert!(run_bool(I8_OWNED_CONVERSION));
}

const I8_OWNED_LIMIT: &str = r#"
    var v = new Int8Array(32768);
    if (v.length !== 32768 || v.byteLength !== 32768) throw "view limit";
    if (v.buffer.byteLength !== 32768 || v.byteOffset !== 0) throw "backing limit";
    v[32767] = 255;
    v[0] === 0 && v[32767] === -1;
"#;

const I8_OWNED_CATCH_QUOTA: &str = r#"
    function f() {
        var C = Int8Array;
        try { throw 32769; }
        catch (NaN) {
            try { return new C(NaN, 0).length; } catch (e) { return -1; }
        }
    }
"#;

#[test]
fn i8_owned_length_quota_catalog() {
    for source in [
        I8_OWNED_CATCH_QUOTA,
        "function f(x){ return new Int8Array(32769, x); }",
        "function f(x){ return new Int8Array(x); }",
    ] {
        let error = compile_without_throw_adapter(source)
            .expect_err("reachable Int8 owned quota must require the fatal adapter");
        assert!(
            error.contains("typescript::throw_error"),
            "{source}: {error}"
        );
        assert!(
            error.contains("JavaScript Int8Array quota handling"),
            "{source}: {error}"
        );
    }
    let safe_unknown_tail = "function f(x){ return new Int8Array(4, x).buffer.byteLength; }";
    for source in [
        safe_unknown_tail,
        "function f(x){ return new Int8Array(32768.9, x).length; }",
        "function f(){ return new Int8Array(1073741824).length; }",
        "function f(Int8Array, x){ try { new Int8Array(x); } catch (e) { return e.name; } }",
    ] {
        parse_without_throw_adapter(source)
            .unwrap_or_else(|error| panic!("{source} must stay catalog-free: {error}"));
    }
    compile_without_throw_adapter(safe_unknown_tail).unwrap();
}

#[test]
fn i8_owned_length_quota_runtime() {
    // Compat's fatal cap is a deliberate divergence: the pinned MicroQuickJS
    // accepts 32769 here, while both accept the 32768-byte witness below.
    assert_host_quota(&format!("{I8_OWNED_CATCH_QUOTA}\nf();"));
    assert!(run_bool(I8_OWNED_LIMIT));
    owned_quota_observer_probe("new Int8Array(32769);");
}

const I8_OWNED_GC: &str = r#"
    var v = new Int8Array(4);
    Object.setPrototypeOf(v, Object.create(Int8Array.prototype));
    Object.getPrototypeOf(v).inherited = {value: 13};
    v["01"] = {value: 14};
    v[0] = -87;
    var n = v.length;
    if (v.inherited.value !== 13) throw "view prototype lost after collection";
    if (v["01"].value !== 14) throw "view named value lost after collection";
    v[1] = 255;
    n === 4 && v[0] === -87 && v[1] === -1 &&
        v[2] === 0 && v[3] === 0 && v.buffer.byteLength === 4;
"#;

#[test]
fn i8_owned_length_gc() {
    static OBS: OwnedGcObserver = OwnedGcObserver {
        element: 2,
        width: 1,
    };
    with_big_stack(|| {
        let mut machine = probe_vm_with_observer(I8_OWNED_GC, &OBS, "owned-length-gc");
        assert_eq!(
            machine.run().expect("Int8 GC probe must halt"),
            vm::VmStatus::Halted
        );
        let Some(vm::Value::Map(map)) = machine.stack().last() else {
            panic!("missing Boolean box");
        };
        assert_eq!(
            map.get(&vm::Value::string("flag")),
            Some(&vm::Value::Bool(true))
        );
        owned_broken_root_probe(I8_OWNED_GC);
    });
}

#[test]
fn u8_owned_length_conversion_and_order_interpreter() {
    assert!(run_bool(
        r#"
        function len(x) { return new Uint8Array(x).length; }
        function stop() { "use strict"; throw "early"; }
        function shadow(Uint8Array) {
            try { new Uint8Array(4); } catch (e) { return e.name; }
            return "none";
        }
        var hits = 0;
        if (len() === 0) hits = hits + 1;
        if (len(undefined) === 0) hits = hits + 1;
        if (len(null) === 0) hits = hits + 1;
        if (len(false) === 0) hits = hits + 1;
        if (len(true) === 1) hits = hits + 1;
        if (len(NaN) === 0) hits = hits + 1;
        if (len("abc") === 0) hits = hits + 1;
        if (len("4.9") === 4) hits = hits + 1;
        if (len(-0.9) === 0) hits = hits + 1;
        if (len(4.9) === 4) hits = hits + 1;
        if (len(32768.9) === 32768) hits = hits + 1;
        var conversions = hits === 11;

        var tail = { n: 0, valueOf: function(){ "use strict"; this.n = this.n + 1; return 9; } };
        var ignored = new Uint8Array(4, tail, tail, tail);
        var trailing = ignored.length === 4 && ignored.byteLength === 4 &&
            tail.n === 0;

        var tracker = { n: 0, mark: function(x){ "use strict"; this.n = this.n * 10 + x; return x; } };
        var ordered = new Uint8Array(tracker.mark(1), tracker.mark(2), tracker.mark(3));
        var evaluation = ordered.length === 1 && tracker.n === 123;

        var early = 0;
        var abrupt = "";
        try { new Uint8Array(stop(), (early = 1)); } catch (e) { abrupt = e; }
        var stopped = abrupt === "early" && early === 0;
        var later = "";
        try { new Uint8Array(2, stop()); } catch (e) { later = e; }
        var later_stopped = later === "early";

        var object = {
            n: 0,
            valueOf: function(){ "use strict"; this.n = this.n + 1; return 4; },
            toString: function(){ "use strict"; this.n = this.n + 1; return "4"; }
        };
        var object_error = 0;
        try { new Uint8Array(object); } catch (e) {
            if (e.name === "TypeError" && e.message === "unsupported object class") object_error = 1;
        }
        var fn = function(){};
        var function_error = 0;
        try { new Uint8Array(fn); } catch (e) {
            if (e.name === "TypeError" && e.message === "unsupported object class") function_error = 1;
        }
        var no_hooks = object.n === 0 && object_error === 1 && function_error === 1;

        var array = new Uint8Array([1]);
        var array_copied = array.length === 1 && array[0] === 1;
        var view = new Uint8Array(2);
        var copy_error = 0;
        try { new Uint8Array(view); } catch (e) {
            if (e.name === "TypeError" && e.message === "unsupported object class") copy_error = 1;
        }
        var copy_refused = array_copied && copy_error === 1;

        var C = Uint8Array;
        var aliased = new C(2);
        var alias_ok = aliased.length === 2 && aliased.byteLength === 2;
        var no_new = 0;
        try { C(2); } catch (e) {
            if (e.name === "TypeError" && e.message === "must be called with new") no_new = 1;
        }
        var plain_refused = no_new === 1;

        var shadowed = shadow({}) === "TypeError";

        conversions && trailing && evaluation && stopped && later_stopped &&
            no_hooks && copy_refused && alias_ok && plain_refused && shadowed;
    "#,
    ));
}

fn assert_host_quota(source: &str) {
    let error = run_outcome(source).expect_err("the owned byte quota must be fatal");
    assert!(
        error.contains("HostError(\"array buffer length exceeds host quota\")"),
        "source={source:?} must raise the fatal host quota, got {error}"
    );
}

fn helper(ir: &vm::FrontendIr, name: &str) -> u16 {
    ir.functions
        .iter()
        .find(|function| function.name == name)
        .unwrap_or_else(|| panic!("missing {name}"))
        .index
}

fn call(index: u16, args: Vec<vm::Expr>) -> vm::Expr {
    vm::Expr::Call(index, vec![], args, None, None)
}

fn get(slot: u16, name: &str) -> vm::Expr {
    call(
        vm::BuiltinFunction::Get.call_index(),
        vec![
            vm::Expr::Borrow(Box::new(vm::Expr::Var(slot))),
            vm::Expr::String(name.into()),
        ],
    )
}

fn num(e: vm::Expr) -> vm::Expr {
    vm::Expr::Div(Box::new(e), Box::new(vm::Expr::Float(1.0)))
}

fn plus(a: vm::Expr, b: vm::Expr) -> vm::Expr {
    vm::Expr::Add(Box::new(a), Box::new(b))
}

fn eq(a: vm::Expr, b: vm::Expr) -> vm::Expr {
    vm::Expr::Eq(Box::new(num(a)), Box::new(num(b)))
}

fn check(e: vm::Expr) -> vm::Stmt {
    vm::Stmt::Expr {
        expr: call(vm::BuiltinFunction::Assert.call_index(), vec![e]),
        line: 1,
    }
}

fn probe_vm_with_observer(
    source: &str,
    observer: &'static dyn vm::SourcePlugin,
    id: &'static str,
) -> vm::Vm {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    let issued = vm::compile_source_with_flavor_and_options_with_capture_certification(
        source,
        vm::SourceFlavor::Plugin(vm::FrontendId::new(id)),
        vm::CompileSourceFileOptions::new()
            .with_host_api_catalog(catalog.clone())
            .with_source_plugin(observer),
    )
    .unwrap();
    let mut machine = issued.into_vm().unwrap();
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    pd_vm_compat_frontends::runtime::array::initialize_typescript_owned_arrays(
        &mut machine,
        Default::default(),
    )
    .unwrap();
    let mut registry = vm::HostFunctionRegistry::restricted();
    for module in [
        pd_vm_compat_frontends::runtime::array::typescript_array_host_module(),
        pd_vm_compat_frontends::runtime::array::typescript_owned_array_host_module(),
        pd_vm_compat_frontends::runtime::array::typescript_array_snapshot_host_module(),
        pd_vm_compat_frontends::runtime::scalar_math::typescript_scalar_math_host_module(),
        pd_vm_compat_frontends::runtime::scalar_error::typescript_error_host_module(),
    ] {
        module
            .install_from_catalog(&mut registry, &catalog)
            .unwrap();
    }
    for name in [
        "math::floor",
        "math::trunc",
        "math::copysign",
        "math::sqrt",
        "math::round",
        "math::powf",
        "math::is_nan",
        "math::is_finite",
        "bytes::from_utf8",
    ] {
        registry.allow_builtin(name).unwrap();
    }
    registry.bind_vm_cached(&mut machine).unwrap();
    machine.set_fuel(PROBE_FUEL);
    machine
}

fn reset_machine(machine: &mut vm::Vm) {
    assert!(machine.capture_certification_stats().unwrap().valid);
    machine.reset_for_reuse().unwrap();
    if machine.scope_reset_pending() {
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(matches!(
            machine.poll_reset_for_reuse(&mut cx),
            std::task::Poll::Ready(Ok(()))
        ));
    }
    assert!(!machine.scope_reset_pending());
    assert_eq!(machine.host_context().resource_count(), 0);
    assert!(!machine.capture_certification_stats().unwrap().valid);
}

/// Injects a real collection exactly when the kind-8 view node is reserved,
/// i.e. after the kind-7 backing was published and rooted but before the view
/// allocation exists. A lost backing root fails here, not in a later read.
struct OwnedGcObserver {
    element: i64,
    width: i64,
}

impl vm::SourcePlugin for OwnedGcObserver {
    fn descriptor(&self) -> vm::SourceFrontendDescriptor {
        let mut descriptor = vm::SourcePlugin::descriptor(&JAVASCRIPT_ES5_PLUGIN);
        descriptor.id = vm::FrontendId::new("owned-length-gc");
        descriptor
    }

    fn parse_source(
        &self,
        source: &str,
        context: &vm::SourceFrontendContext<'_>,
    ) -> Result<vm::FrontendIr, vm::ParseError> {
        use vm::{Expr as E, Stmt as S, TypeSchema as T};
        let mut ir = vm::SourcePlugin::parse_source(&JAVASCRIPT_ES5_PLUGIN, source, context)?;
        let node_begin = helper(&ir, "__compat_es5_node_begin");
        let collect = helper(&ir, "__compat_es5_heap_collect");
        let observe = helper(&ir, "__compat_es5_heap_observe");
        let reservation_count = u16::try_from(ir.locals).unwrap();
        ir.locals += 1;
        {
            let implementation = ir.function_impls.get_mut(&node_begin).unwrap();
            let carrier = implementation.param_slots[0];
            let kind = implementation.param_slots[2];
            let count = || call(observe, vec![E::Var(carrier), E::Int(5), E::Int(0)]);
            implementation.body_stmts.insert(
                0,
                S::IfElse {
                    condition: eq(E::Var(kind), E::Int(8)),
                    then_branch: vec![
                        S::Let {
                            index: reservation_count,
                            declared_schema: Some(T::Int),
                            expr: count(),
                            line: 1,
                        },
                        S::Expr {
                            expr: call(collect, vec![E::Var(carrier)]),
                            line: 1,
                        },
                        check(eq(count(), plus(E::Var(reservation_count), E::Int(1)))),
                    ],
                    else_branch: Vec::new(),
                    line: 1,
                },
            );
        }

        let view_helper = helper(&ir, "__compat_es5_typed_array");
        let checked = helper(&ir, "__compat_es5_checked_base");
        let read = helper(&ir, "__compat_ref_read");
        let decode = helper(&ir, "__compat_es5_decode_int");
        let decode_u32 = helper(&ir, "__compat_es5_decode_u32");
        let before = u16::try_from(ir.locals).unwrap();
        ir.locals += 3;
        let (view, backing) = (before + 1, before + 2);
        let implementation = ir.function_impls.get_mut(&view_helper).unwrap();
        let [carrier, mode, receiver] = implementation.param_slots[..3] else {
            unreachable!()
        };
        let count = || call(observe, vec![E::Var(carrier), E::Int(5), E::Int(0)]);
        let handle = |slot, generation| call(checked, vec![E::Var(carrier), slot, generation]);
        let view_base = || handle(get(receiver, "ref_slot"), get(receiver, "generation"));
        let read_cell = |base, offset| {
            call(
                read,
                vec![E::Var(carrier), num(plus(E::Var(base), E::Int(offset)))],
            )
        };
        let backing_base = || {
            handle(
                call(decode, vec![read_cell(view, 5)]),
                call(decode_u32, vec![read_cell(view, 6)]),
            )
        };
        let let_int = |index, expr| S::Let {
            index,
            declared_schema: Some(T::Int),
            expr,
            line: 1,
        };
        let mut assertions = vec![
            let_int(before, count()),
            let_int(view, view_base()),
            let_int(backing, backing_base()),
            S::Expr {
                expr: call(collect, vec![E::Var(carrier)]),
                line: 1,
            },
            check(eq(count(), plus(E::Var(before), E::Int(1)))),
            check(eq(view_base(), E::Var(view))),
            check(eq(backing_base(), E::Var(backing))),
            check(vm::Expr::Gt(
                Box::new(num(call(decode_u32, vec![read_cell(view, 1)]))),
                Box::new(E::Int(0)),
            )),
            check(eq(read_cell(view, 7), E::Int(0))),
            check(eq(read_cell(view, 8), E::Int(4))),
            check(eq(read_cell(view, 9), E::Int(self.element))),
            check(eq(read_cell(view, 10), E::Int(self.width))),
            check(eq(read_cell(backing, 5), E::Int(4 * self.width))),
        ];
        // Signed -32599 and unsigned 32937 both encode 0x80a9, so the
        // one-byte and two-byte fixtures share a 0xa9 low byte and the
        // two-byte fixture adds 0x80. The four-byte fixtures differ per
        // class: Int32 and Uint32 store 0x81020304 and Float32 stores
        // 1.0 (0x3f800000), so each pins its raw little-endian bytes.
        let first_element: &[i64] = match (self.element, self.width) {
            (_, 1) => &[169],
            (_, 2) => &[169, 128],
            (6 | 7, 4) => &[4, 3, 2, 129],
            (8, 4) => &[0, 0, 128, 63],
            _ => unreachable!("no owned GC fixture for this element and width"),
        };
        for (index, &byte) in first_element.iter().enumerate() {
            assertions.push(check(eq(
                read_cell(backing, 6 + index as i64),
                E::Int(byte),
            )));
        }
        for offset in 6 + self.width..6 + 4 * self.width {
            assertions.push(check(eq(read_cell(backing, offset), E::Float(0.0))));
        }
        implementation.body_stmts.insert(
            0,
            S::IfElse {
                condition: eq(E::Var(mode), E::Int(330)),
                then_branch: assertions,
                else_branch: Vec::new(),
                line: 1,
            },
        );
        Ok(ir)
    }
}

/// Negative control for the rooting boundary: at the same pre-view point the
/// positive observer collects, this variant first clears the top root frame's
/// entry 0. The backing becomes unreachable and the construction must fail, so
/// the positive probe cannot pass without the publication root.
struct BrokenRootObserver;

impl vm::SourcePlugin for BrokenRootObserver {
    fn descriptor(&self) -> vm::SourceFrontendDescriptor {
        let mut descriptor = vm::SourcePlugin::descriptor(&JAVASCRIPT_ES5_PLUGIN);
        descriptor.id = vm::FrontendId::new("u8-owned-length-broken-root");
        descriptor
    }

    fn parse_source(
        &self,
        source: &str,
        context: &vm::SourceFrontendContext<'_>,
    ) -> Result<vm::FrontendIr, vm::ParseError> {
        use vm::{Expr as E, Stmt as S, TypeSchema as T};
        let mut ir = vm::SourcePlugin::parse_source(&JAVASCRIPT_ES5_PLUGIN, source, context)?;
        let node_begin = helper(&ir, "__compat_es5_node_begin");
        let collect = helper(&ir, "__compat_es5_heap_collect");
        let read = helper(&ir, "__compat_ref_read");
        let write = helper(&ir, "__compat_ref_write");
        let decode = helper(&ir, "__compat_es5_decode_int");
        let decode_u32 = helper(&ir, "__compat_es5_decode_u32");
        let checked = helper(&ir, "__compat_es5_checked_base");
        let observe = helper(&ir, "__compat_es5_heap_observe");
        let flag = u16::try_from(ir.locals).unwrap();
        ir.locals += 4;
        let top = flag + 1;
        let slot = flag + 2;
        let generation = flag + 3;
        // Raw realm header `HDR_ROOT_TOP` and the root-frame entry stride.
        const ROOT_TOP: i64 = 3;
        const FRAME_FIXED_CELLS: i64 = 4;
        let implementation = ir.function_impls.get_mut(&node_begin).unwrap();
        let carrier = implementation.param_slots[0];
        let kind = implementation.param_slots[2];
        let root_cell = |offset| {
            call(
                read,
                vec![
                    E::Var(carrier),
                    num(plus(E::Var(top), E::Int(FRAME_FIXED_CELLS + offset))),
                ],
            )
        };
        let sample = |selector, slot| S::Expr {
            expr: call(observe, vec![E::Var(carrier), E::Int(selector), slot]),
            line: 1,
        };
        implementation.body_stmts.splice(
            0..0,
            [
                S::Let {
                    index: flag,
                    declared_schema: Some(T::Int),
                    expr: E::Int(0),
                    line: 1,
                },
                S::IfElse {
                    condition: vm::Expr::And(
                        Box::new(eq(E::Var(kind), E::Int(8))),
                        Box::new(eq(E::Var(flag), E::Int(0))),
                    ),
                    then_branch: vec![
                        S::Assign {
                            kind: vm::AssignmentKind::Set,
                            index: flag,
                            expr: E::Int(1),
                            line: 1,
                        },
                        S::Let {
                            index: top,
                            declared_schema: Some(T::Int),
                            expr: call(
                                decode,
                                vec![call(read, vec![E::Var(carrier), E::Int(ROOT_TOP)])],
                            ),
                            line: 1,
                        },
                        S::Let {
                            index: slot,
                            declared_schema: Some(T::Int),
                            expr: call(decode, vec![root_cell(1)]),
                            line: 1,
                        },
                        S::Let {
                            index: generation,
                            declared_schema: Some(T::Int),
                            expr: call(decode_u32, vec![root_cell(2)]),
                            line: 1,
                        },
                        S::Expr {
                            expr: E::String("OWNED_ROOT_BEFORE".into()),
                            line: 1,
                        },
                        sample(5, E::Int(0)),
                        sample(13, E::Var(slot)),
                        sample(14, E::Var(slot)),
                        S::Expr {
                            expr: call(
                                write,
                                vec![
                                    E::Var(carrier),
                                    num(plus(E::Var(top), E::Int(FRAME_FIXED_CELLS))),
                                    E::Float(0.0),
                                ],
                            ),
                            line: 1,
                        },
                        S::Expr {
                            expr: call(
                                write,
                                vec![
                                    E::Var(carrier),
                                    num(plus(E::Var(top), E::Int(FRAME_FIXED_CELLS + 1))),
                                    E::Float(0.0),
                                ],
                            ),
                            line: 1,
                        },
                        S::Expr {
                            expr: call(
                                write,
                                vec![
                                    E::Var(carrier),
                                    num(plus(E::Var(top), E::Int(FRAME_FIXED_CELLS + 2))),
                                    E::Float(0.0),
                                ],
                            ),
                            line: 1,
                        },
                        S::Expr {
                            expr: call(collect, vec![E::Var(carrier)]),
                            line: 1,
                        },
                        S::Expr {
                            expr: E::String("OWNED_ROOT_AFTER".into()),
                            line: 1,
                        },
                        sample(5, E::Int(0)),
                        sample(13, E::Var(slot)),
                        sample(14, E::Var(slot)),
                        S::Expr {
                            expr: call(
                                checked,
                                vec![E::Var(carrier), E::Var(slot), E::Var(generation)],
                            ),
                            line: 1,
                        },
                    ],
                    else_branch: Vec::new(),
                    line: 1,
                },
            ],
        );
        Ok(ir)
    }
}

#[test]
fn u8_owned_length_gc_and_budget() {
    static OBS: OwnedGcObserver = OwnedGcObserver {
        element: 1,
        width: 1,
    };
    // The original prototype stays in the chain so the length getter triggers
    // the second measured collection. Only the view retains the new prototype,
    // its named-row storage and its backing. Do not keep guest aliases to them.
    let source = r#"
        var v = new Uint8Array(4);
        Object.setPrototypeOf(v, Object.create(Uint8Array.prototype));
        Object.getPrototypeOf(v).inherited = {value: 13};
        v["01"] = {value: 14};
        v[0] = 169;
        var n = v.length;
        if (v.inherited.value !== 13) throw "view prototype lost after collection";
        if (v["01"].value !== 14) throw "view named value lost after collection";
        v[1] = 84;
        n === 4 && v[0] === 169 && v[1] === 84 &&
            v[2] === 0 && v[3] === 0 && v.buffer.byteLength === 4;
    "#;
    with_big_stack(|| {
        let mut machine = probe_vm_with_observer(source, &OBS, "owned-length-gc");
        assert_eq!(
            machine.run().expect("GC probe must halt"),
            vm::VmStatus::Halted
        );
        let Some(vm::Value::Map(map)) = machine.stack().last() else {
            panic!("missing Boolean box");
        };
        assert_eq!(
            map.get(&vm::Value::string("flag")),
            Some(&vm::Value::Bool(true))
        );
        let remaining = machine.get_fuel().expect("probe fuel was configured");
        let used = PROBE_FUEL - remaining;
        assert!(used > 0, "a run must consume fuel");
        // A reset revokes source certification, and owned allocation requires
        // it, so each boundary run gets a freshly certified VM. The program is
        // deterministic with JIT disabled, so N is exactly the first run's use.
        let mut exact = probe_vm_with_observer(source, &OBS, "owned-length-gc");
        exact.set_fuel(used);
        assert_eq!(
            exact.run().expect("the exact N fuel budget must halt"),
            vm::VmStatus::Halted
        );
        let mut short = probe_vm_with_observer(source, &OBS, "owned-length-gc");
        short.set_fuel(used - 1);
        assert_eq!(
            short.run().expect("N-1 fuel must yield, not fault"),
            vm::VmStatus::Yielded,
            "N-1 must be the exact fuel boundary"
        );

        owned_broken_root_probe(source);
    });
}

/// Marks the typed-array helper entry and the quota branch with live-node and
/// active-root-capacity observations. The fatal quota must raise before any
/// node or root frame is reserved, so both pairs stay bit-identical.
struct OwnedQuotaObserver;

fn inject_quota_probe(statements: &mut Vec<vm::Stmt>, observe: u16, carrier: u16) -> bool {
    use vm::{Expr as E, Stmt as S};
    for index in 0..statements.len() {
        let found = match &mut statements[index] {
            S::IfElse {
                then_branch,
                else_branch,
                ..
            } => {
                inject_quota_probe(then_branch, observe, carrier)
                    || inject_quota_probe(else_branch, observe, carrier)
            }
            S::While { body, .. } => inject_quota_probe(body, observe, carrier),
            _ => false,
        };
        if found {
            return true;
        }
        let is_quota_call = matches!(
            &statements[index],
            S::Assign { expr: E::Call(_, _, args, _, _), .. }
                if args.iter().any(|arg| matches!(
                    arg,
                    E::String(message) if message == "array buffer length exceeds host quota"
                ))
        );
        if is_quota_call {
            statements.splice(
                index..index,
                [
                    S::Expr {
                        expr: E::String("OWNED_QUOTA".into()),
                        line: 1,
                    },
                    S::Expr {
                        expr: call(observe, vec![E::Var(carrier), E::Int(0), E::Int(0)]),
                        line: 1,
                    },
                    S::Expr {
                        expr: call(observe, vec![E::Var(carrier), E::Int(4), E::Int(0)]),
                        line: 1,
                    },
                ],
            );
            return true;
        }
    }
    false
}

impl vm::SourcePlugin for OwnedQuotaObserver {
    fn descriptor(&self) -> vm::SourceFrontendDescriptor {
        let mut descriptor = vm::SourcePlugin::descriptor(&JAVASCRIPT_ES5_PLUGIN);
        descriptor.id = vm::FrontendId::new("owned-length-quota");
        descriptor
    }

    fn parse_source(
        &self,
        source: &str,
        context: &vm::SourceFrontendContext<'_>,
    ) -> Result<vm::FrontendIr, vm::ParseError> {
        use vm::{Expr as E, Stmt as S};
        let mut ir = vm::SourcePlugin::parse_source(&JAVASCRIPT_ES5_PLUGIN, source, context)?;
        let view_helper = helper(&ir, "__compat_es5_typed_array");
        let observe = helper(&ir, "__compat_es5_heap_observe");
        let implementation = ir.function_impls.get_mut(&view_helper).unwrap();
        let carrier = implementation.param_slots[0];
        implementation.body_stmts.splice(
            0..0,
            [
                S::Expr {
                    expr: E::String("OWNED_ENTRY".into()),
                    line: 1,
                },
                S::Expr {
                    expr: call(observe, vec![E::Var(carrier), E::Int(0), E::Int(0)]),
                    line: 1,
                },
                S::Expr {
                    expr: call(observe, vec![E::Var(carrier), E::Int(4), E::Int(0)]),
                    line: 1,
                },
            ],
        );
        assert!(
            inject_quota_probe(&mut implementation.body_stmts, observe, carrier),
            "the quota adapter call must be present"
        );
        Ok(ir)
    }
}
#[test]
fn u8_owned_length_quota_and_route_interpreter() {
    assert!(run_bool(
        r#"
        var v = new Uint8Array(32768);
        v.length === 32768 && v.byteLength === 32768 &&
            v.buffer.byteLength === 32768 && v.byteOffset === 0 &&
            v[0] === 0 && v[32767] === 0;
    "#,
    ));
    // A catchable guest index error must win before the local byte quota:
    // 2^30 is outside JS_ToIndex, so the host never gets to allocate.
    assert!(run_bool(
        r#"
        var hit = 0;
        try { new Uint8Array(1073741824); } catch (e) {
            if (e.name === "RangeError" && e.message === "invalid array index") hit = 1;
        }
        hit === 1;
    "#,
    ));
    // The Script-level site and a function-local admitted alias both reach
    // the fatal quota; no guest catch may see the host error.
    assert_host_quota("try { new Uint8Array(32769); } catch (e) { var seen = 1; } seen;");
    // A function-local admitted alias inside nested guest catches: neither
    // inner nor outer catch may observe the fatal host error.
    assert_host_quota(
        "function f(){ var C = Uint8Array; try { try { new C(32769); } catch (e) { return 2; } } catch (e) { return 3; } return 1; } f();",
    );
    // The baseline catalog has no scalar adapter: the reachable fatal quota
    // must reject at compile time, while proven sizes and shadowed spellings
    // stay catalog-free.
    assert!(
        base_catalog()
            .functions_named("typescript::throw_error")
            .is_empty(),
        "the comparison catalog must not carry the adapter"
    );
    for source in [
        "function f(){ return new Uint8Array(4).buffer.byteLength; }",
        "function f(){ return new Uint8Array(4, 9, 9).length; }",
        "function f(Uint8Array, x){ try { new Uint8Array(x); } catch (e) { return e.name; } return \"none\"; }",
    ] {
        parse_without_throw_adapter(source)
            .unwrap_or_else(|error| panic!("{source} must stay catalog-free: {error}"));
        compile_without_throw_adapter(source)
            .unwrap_or_else(|error| panic!("{source} must stay catalog-free: {error}"));
    }
    let unproven = "function f(x){ return new Uint8Array(x).length; }";
    let error = parse_without_throw_adapter(unproven)
        .expect_err("an unproven owned length needs the fatal quota adapter");
    assert!(
        error.contains("typescript::throw_error"),
        "{unproven} must name the adapter: {error}"
    );
    let error = compile_without_throw_adapter(unproven)
        .expect_err("the full compile must refuse without the fatal quota adapter");
    assert!(
        error.contains("typescript::throw_error"),
        "{unproven} must name the adapter: {error}"
    );

    owned_quota_observer_probe("new Uint8Array(32769);");
}

#[test]
fn u8_owned_length_unknown_tail_keeps_the_owned_realm() {
    // The safe first actual still installs the ArrayBuffer realm for the
    // owned backing; the unknown tail is evaluated by the call argument
    // path but never converted by the owned-length branch.
    assert_eq!(
        run_number("function f(x){ return new Uint8Array(4, x).buffer.byteLength; } f(9);"),
        4.0
    );
    // With the adapter present, an unknown tail cannot hide the fatal quota
    // of a 32769 first actual from the guest catch: the owned branch never
    // reads the tail.
    assert_host_quota(
        "function f(x){ try { new Uint8Array(32769, x); } catch (e) { return 1; } return 0; } f(9);",
    );
}

fn owned_quota_observer_probe(source: &'static str) {
    static QUOTA: OwnedQuotaObserver = OwnedQuotaObserver;
    with_big_stack(move || {
        let mut machine = probe_vm_with_observer(source, &QUOTA, "owned-length-quota");
        let error = machine.run().expect_err("the owned byte quota is fatal");
        assert!(
            matches!(&error, vm::VmError::HostError(message)
            if message == "array buffer length exceeds host quota"),
            "{error:?}"
        );
        let stack = machine.stack();
        let entry = stack
            .iter()
            .rposition(|value| *value == vm::Value::string("OWNED_ENTRY"))
            .expect("typed-array helper entry observation");
        let quota = stack
            .iter()
            .rposition(|value| *value == vm::Value::string("OWNED_QUOTA"))
            .expect("quota branch observation");
        let observed = |at: usize| -> (i64, i64) {
            let vm::Value::Int(live) = stack[at + 1] else {
                panic!("missing live-node observation");
            };
            let vm::Value::Int(roots) = stack[at + 2] else {
                panic!("missing active-root-capacity observation");
            };
            (live, roots)
        };
        let before = observed(entry);
        let at_quota = observed(quota);
        assert_eq!(
            at_quota, before,
            "the fatal quota allocated a node or grew active root capacity"
        );
        reset_machine(&mut machine);
    });
}

fn owned_broken_root_probe(source: &str) {
    // Deleting the publication root at the same point must break the
    // construction: the forced collection frees the backing and the view
    // publication cannot resolve it.
    static BROKEN: BrokenRootObserver = BrokenRootObserver;
    let mut broken = probe_vm_with_observer(source, &BROKEN, "u8-owned-length-broken-root");
    let error = broken
        .run()
        .expect_err("a lost backing root must fail the construction");
    assert!(
        matches!(&error, vm::VmError::HostError(message) if message == "assertion failed"),
        "the checked backing handle must fail, got {error:?}"
    );
    let stack = broken.stack();
    let observation = |marker: &str| {
        let start = stack
            .iter()
            .rposition(|value| *value == vm::Value::string(marker))
            .unwrap();
        let [
            vm::Value::Int(collections),
            vm::Value::Int(state),
            vm::Value::Int(generation),
        ] = &stack[start + 1..start + 4]
        else {
            panic!("missing observation after {marker}");
        };
        (*collections, *state, *generation)
    };
    let (collections, state, generation) = observation("OWNED_ROOT_BEFORE");
    assert_eq!(state, 2, "the backing row starts active");
    assert!(generation > 0);
    assert_eq!(
        observation("OWNED_ROOT_AFTER"),
        (collections + 1, 3, generation),
        "one collection must free the backing without changing its generation"
    );
}
