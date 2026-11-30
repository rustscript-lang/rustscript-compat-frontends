//! Certified interpreter receipts for Uint32Array's own backing.

use pd_vm_compat_frontends::{
    JAVASCRIPT_ES5_PLUGIN, javascript_es5_flavor, reference_array_effective_catalog,
};

fn with_big_stack<T: Send + 'static>(run: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(run)
        .unwrap()
        .join()
        .unwrap()
}

fn run_value(source: &str) -> Result<vm::Value, vm::VmError> {
    let source = source.to_owned();
    with_big_stack(move || {
        let mut machine =
            pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(&source)
                .unwrap_or_else(|error| panic!("compile {source}: {error:?}"));
        machine.set_jit_config(vm::JitConfig {
            enabled: false,
            ..*machine.jit_config()
        });
        machine.set_fuel(200_000_000);
        assert_eq!(machine.run()?, vm::VmStatus::Halted, "{source}");
        Ok(machine.stack().last().expect("completion value").clone())
    })
}

fn assert_box(source: &str, tag: i64, field: &str, expected: vm::Value) {
    let value = run_value(source).unwrap_or_else(|error| panic!("{source}: {error:?}"));
    let vm::Value::Map(map) = value else {
        panic!("expected a boxed completion, got {value:?}");
    };
    assert_eq!(
        map.get(&vm::Value::string("tag")),
        Some(&vm::Value::Int(tag))
    );
    assert_eq!(map.get(&vm::Value::string(field)), Some(&expected));
}

fn assert_guest(source: &str) {
    assert_box(source, 2, "flag", vm::Value::Bool(true));
}

#[test]
fn u32_owned_length_conversion() {
    assert_box(
        "new Uint32Array(2).buffer.byteLength;",
        3,
        "number",
        vm::Value::Float(8.0),
    );
    assert_guest(
        r#"
        function len(x) { return new Uint32Array(x).length; }
        if (new Uint32Array().buffer.byteLength !== 0) throw "omitted";
        if (len(0) !== 0 || len(1) !== 1 || len(3) !== 3) throw "integer";
        if (len(2.9) !== 2 || len("2.9") !== 2 || len("3") !== 3) throw "fraction or string";
        if (len("12") !== 12 || len("x") !== 0) throw "string parsing";
        if (len(true) !== 1 || len(false) !== 0) throw "Boolean";
        if (len(null) !== 0 || len(undefined) !== 0) throw "nullish";
        if (len(-0) !== 0 || len(-0.9) !== 0 || len(NaN) !== 0) throw "zero";
        true;
    "#,
    );
}

#[test]
fn u32_owned_length_invalid_index() {
    assert_guest(
        r#"
        function rejects(x) {
            try { new Uint32Array(x); } catch (e) {
                return e.name === "RangeError" && e.message === "invalid array index";
            }
            return false;
        }
        if (!rejects(-1) || !rejects(-1.5)) throw "negative index";
        if (!rejects(Infinity) || !rejects(-Infinity)) throw "infinite index";
        if (!rejects(1073741824) || !rejects(4294967297)) throw "wide index";
        true;
    "#,
    );
    let error = run_value("new Uint32Array(-1);").unwrap_err();
    assert!(
        matches!(&error, vm::VmError::HostError(message) if message == "uncaught JavaScript throw"),
        "{error:?}"
    );
}

#[test]
fn u32_owned_length_storage_and_little_endian() {
    assert_guest(
        r#"
        var a = new Uint32Array(1);
        var b = new Uint32Array(1);
        var backing = a.buffer;
        if (a.length !== 1 || a.byteLength !== 4 || a.byteOffset !== 0) throw "view layout";
        if (backing.byteLength !== 4 || a.buffer !== backing || b.buffer === backing) throw "backing identity";
        if (new Uint32Array().buffer === new Uint32Array(0).buffer) throw "shared empty backing";
        if (Object.getPrototypeOf(a) !== Uint32Array.prototype) throw "view prototype";
        if (Object.getPrototypeOf(backing) !== ArrayBuffer.prototype) throw "backing prototype";
        var bytes = new Uint8Array(backing);
        if (bytes[0] !== 0 || bytes[1] !== 0 || bytes[2] !== 0 || bytes[3] !== 0) throw "zero fill";
        a[0] = 4294967295;
        if (a[0] !== 4294967295) throw "unsigned readback";
        if (bytes[0] !== 255 || bytes[1] !== 255 || bytes[2] !== 255 || bytes[3] !== 255) throw "uint32 max bytes";
        a[0] = 0x81020304;
        if (a[0] !== 2164392708 || b[0] !== 0) throw "readback or alias";
        if (bytes[0] !== 4 || bytes[1] !== 3 || bytes[2] !== 2 || bytes[3] !== 129) throw "little endian";
        bytes[0] = 5;
        a[0] === 2164392709;
    "#,
    );
}

#[test]
fn u32_owned_length_actuals_and_no_new() {
    assert_guest(
        r#"
        var trace = "";
        var hook = {length: 2, hits: 0,
            valueOf: function() { "use strict"; this.hits++; return 2; },
            toString: function() { "use strict"; this.hits++; return "2"; }};
        function failTail() { throw "tail"; }
        var C = Uint32Array;
        var v = new C((trace = "1", 2), (trace = trace + "2", hook),
            (trace = trace + "3", hook), (trace = trace + "4", hook));
        if (v.length !== 2 || v.buffer.byteLength !== 8) throw "tail length";
        if (trace !== "1234" || hook.hits !== 0) throw "tail handling";
        trace = "";
        var abrupt = false;
        try { new C((trace = "1", -1), (trace = trace + "T", failTail()), (trace = trace + "3", hook)); }
        catch (e) { abrupt = e === "tail"; }
        if (!abrupt || trace !== "1T" || hook.hits !== 0) throw "abrupt order";
        var objectError = false;
        try { new Uint32Array(hook); } catch (e) {
            objectError = e.name === "TypeError" && e.message === "unsupported object class";
        }
        if (!objectError || hook.hits !== 0) throw "object coercion";
        function noNew(e) { return e.name === "TypeError" && e.message === "must be called with new"; }
        var count = 0;
        trace = "";
        try { Uint32Array(); } catch (e) { if (noNew(e)) count++; }
        try { Uint32Array(-1); } catch (e) { if (noNew(e)) count++; }
        try { C((trace = "1", 8193), (trace = trace + "2", hook)); } catch (e) { if (noNew(e)) count++; }
        count === 3 && trace === "12" && hook.hits === 0;
    "#,
    );
}

#[test]
fn u32_owned_length_window_arity() {
    assert_guest(
        r#"
        var backing = new ArrayBuffer(8);
        var window = new Uint32Array(backing, 0, 2);
        if (window.buffer !== backing || window.length !== 2) throw "window control";
        var refused = false;
        try { new Uint32Array(backing, 0, 2, 0); } catch (e) {
            refused = e.name === "TypeError" && e.message === "unsupported object class";
        }
        refused;
    "#,
    );
}

#[test]
fn u32_owned_length_quota_catalog() {
    with_big_stack(|| {
        let catalog = reference_array_effective_catalog();
        assert!(
            catalog
                .functions_named("typescript::throw_error")
                .is_empty()
        );
        let context = vm::SourceFrontendContext {
            source_id: 0,
            original_path: None,
            phase: vm::ParsePhase::Standalone,
            host_api_catalog: Some(&catalog),
            imports: &[],
        };
        let parse =
            |source| vm::SourcePlugin::parse_source(&JAVASCRIPT_ES5_PLUGIN, source, &context);
        let compile = |source| {
            vm::compile_source_with_flavor_and_options_with_capture_certification(
                source,
                javascript_es5_flavor(),
                vm::CompileSourceFileOptions::new()
                    .with_source_plugin(&JAVASCRIPT_ES5_PLUGIN)
                    .with_host_api_catalog(catalog.clone()),
            )
        };
        let safe = [
            "function omitted(){ return new Uint32Array().buffer.byteLength; }",
            "function boundary(){ return new Uint32Array(8192).buffer.byteLength; }",
            "function tail(x){ return new Uint32Array(8192.9, x); }",
            "function negative(){ return new Uint32Array(-1); }",
            "function infinite(){ return new Uint32Array(Infinity); }",
            "function invalid(){ return new Uint32Array(1073741824); }",
            "function shadowed(Uint32Array, x){ return new Uint32Array(x); }",
        ];
        for source in safe {
            parse(source).unwrap_or_else(|error| panic!("parse {source}: {error:?}"));
        }
        // Certify the shared realm once; each constructor site was also
        // checked in isolation above so its own catalog demand is observable.
        compile(&safe.join("\n")).unwrap();
        for source in [
            "function f(){ return new Uint32Array(8193); }",
            "function f(){ return new Uint32Array(\"8193\"); }",
            "function f(x){ return new Uint32Array(x); }",
            "function f(x){ var C = Uint32Array; return new C(x); }",
            "function f(){ return new Uint32Array([1]); }",
            "function f(){ try { throw 8193; } catch (NaN) { return new Uint32Array(NaN); } }",
        ] {
            let Err(error) = parse(source) else {
                panic!("missing quota demand: {source}");
            };
            let error = format!("{error:?}");
            assert!(
                error.contains("typescript::throw_error"),
                "{source}: {error}"
            );
            assert!(
                error.contains("JavaScript Uint32Array quota handling"),
                "{source}: {error}"
            );
        }
    });
}

#[test]
fn u32_owned_length_quota_runtime() {
    assert_guest(
        r#"
        function atLimit(n) {
            var v = new Uint32Array(n);
            if (v.length !== 8192 || v.byteLength !== 32768 || v.byteOffset !== 0) return false;
            if (v.buffer.byteLength !== 32768 || v[0] !== 0 || v[8191] !== 0) return false;
            v[8191] = 4294967295;
            return v[0] === 0 && v[8191] === 4294967295;
        }
        if (!atLimit(8192)) throw "exact limit";
        atLimit(8192.9);
    "#,
    );
    for source in [
        "try { new Uint32Array(8193); } catch (e) { throw 'caught quota'; }",
        "try { new Uint32Array('8193'); } catch (e) { throw 'caught quota'; }",
        "try { new Uint32Array(65536); } catch (e) { throw 'caught quota'; }",
        "try { new Uint32Array(65537); } catch (e) { throw 'caught quota'; }",
        "function f(){ var C = Uint32Array; try { throw 1073741823; } catch (NaN) { try { return new C(NaN); } catch (e) { throw 'caught quota'; } } } f();",
    ] {
        let error = run_value(source).expect_err("owned quota must be fatal");
        assert!(
            matches!(&error, vm::VmError::HostError(message) if message == "array buffer length exceeds host quota"),
            "{source}: {error:?}"
        );
    }
}
