//! Interpreter acceptance for TypedArray construction from a checked view.

fn run(source: &str) -> Result<vm::Value, vm::VmError> {
    let source = source.to_owned();
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(move || {
            let mut machine =
                pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(&source)
                    .unwrap_or_else(|error| panic!("compile: {error:?}"));
            machine.set_jit_config(vm::JitConfig {
                enabled: false,
                ..*machine.jit_config()
            });
            machine.set_fuel(500_000_000);
            assert_eq!(machine.run()?, vm::VmStatus::Halted);
            Ok(machine.stack().last().expect("completion value").clone())
        })
        .unwrap()
        .join()
        .unwrap()
}

fn guest_true(source: &str) {
    let result = run(source).unwrap_or_else(|e| panic!("expected boxed true, got {e:?}"));
    let vm::Value::Map(map) = result else {
        panic!("expected boxed Boolean, got {result:?}");
    };
    assert_eq!(
        map.get(&vm::Value::string("tag")),
        Some(&vm::Value::Int(2)),
        "expected Boolean completion, got {map:?}"
    );
    assert_eq!(
        map.get(&vm::Value::string("flag")),
        Some(&vm::Value::Bool(true))
    );
}

#[test]
fn view_copy_same_class_fresh_backing() {
    guest_true(
        r#"
        var s = new Uint8Array([1, 2, 3]);
        var d = new Uint8Array(s);
        if (s === d || s.buffer === d.buffer) throw "alias";
        if (d.length !== 3 || d.byteLength !== 3 || d.byteOffset !== 0) throw "layout";
        var bytes = new Uint8Array(d.buffer);
        if (bytes[0] !== 1 || bytes[1] !== 2 || bytes[2] !== 3) throw "bytes";
        s[0] = 9;
        d[1] = 8;
        d[0] === 1 && s[1] === 2;
    "#,
    );
}

#[test]
fn view_copy_cross_class_numeric_storage() {
    guest_true(
        r#"
        var narrow = new Uint8Array(new Uint32Array([257, 65538, 4294967295]));
        if (narrow[0] !== 1 || narrow[1] !== 2 || narrow[2] !== 255) throw "narrow";
        var wide = new Uint32Array(narrow);
        if (wide.length !== 3 || wide.byteLength !== 12 || wide.buffer === narrow.buffer) throw "wide layout";
        var w = new Uint8Array(wide.buffer);
        if (wide[2] !== 255 || w[4] !== 2 || w[5] !== 0 || w[8] !== 255 || w[11] !== 0) throw "wide bytes";
        var f = new Float64Array(new Int32Array([1, -2]));
        var fb = new Uint8Array(f.buffer);
        if (f[0] !== 1 || f[1] !== -2 || fb[6] !== 240 || fb[7] !== 63 || fb[15] !== 192) throw "float";
        var t = new Int32Array(new Float64Array([1.9, -1.9]));
        var b = new Uint8Array(t.buffer);
        if (t[0] !== 1 || t[1] !== -1 || b[0] !== 1 || b[3] !== 0 || b[4] !== 255 || b[7] !== 255) throw "truncate";
        var i8 = new Int8Array(new Uint8Array([255]));
        var i16 = new Int16Array(i8);
        var u16 = new Uint16Array(i16);
        i8[0] === -1 && i16[0] === -1 && u16[0] === 65535;
    "#,
    );
}

#[test]
fn view_copy_offset_and_subarray() {
    guest_true(
        r#"
        var bytes = new Uint8Array([90, 91, 11, 22, 33, 44, 92, 93]);
        var window = new Uint8Array(bytes.buffer, 2, 4);
        var copy = new Uint32Array(window);
        if (copy.length !== 4 || copy.byteLength !== 16 || copy.byteOffset !== 0) throw "layout";
        if (copy[0] !== 11 || copy[1] !== 22 || copy[2] !== 33 || copy[3] !== 44) throw "window";
        var words = new Uint32Array([99, 257, 65538, 88]);
        var copy8 = new Uint8Array(words.subarray(1, 3));
        if (copy8.length !== 2 || copy8.byteOffset !== 0 || copy8.buffer === words.buffer) throw "subarray layout";
        if (copy8[0] !== 1 || copy8[1] !== 2) throw "subarray values";
        copy[0] = 10;
        bytes[5] = 17;
        bytes[1] === 91 && bytes[2] === 11 && copy[3] === 44 && bytes[6] === 92;
    "#,
    );
}

#[test]
fn view_copy_clamp_ties_and_saturation() {
    guest_true(
        r#"
        var d = new Uint8ClampedArray(new Float64Array([2.5, 3.5, -1, 300, NaN, -Infinity, Infinity]));
        if (d[0] !== 2 || d[1] !== 4 || d[2] !== 0 || d[3] !== 255) throw "clamp and ties";
        if (d[4] !== 0 || d[5] !== 0 || d[6] !== 255) throw "nonfinite clamp";
        var signed = new Int16Array([-1]);
        var ordinary = new Uint8Array(signed);
        var clamped = new Uint8ClampedArray(signed);
        ordinary[0] === 255 && clamped[0] === 0;
    "#,
    );
}

#[test]
fn view_copy_empty_windows() {
    guest_true(
        r#"
        var a = new Uint8Array(0);
        var b = new Uint8Array(new ArrayBuffer(8), 8, 0);
        var ca = new Uint8Array(a);
        var cb = new Uint32Array(b);
        if (ca.length !== 0 || ca.byteLength !== 0 || ca.byteOffset !== 0) throw "owned empty";
        if (cb.length !== 0 || cb.byteLength !== 0 || cb.byteOffset !== 0) throw "empty window";
        if (ca.buffer === a.buffer || cb.buffer === b.buffer || ca.buffer === cb.buffer) throw "empty alias";
        ca.buffer.byteLength === 0 && cb.buffer.byteLength === 0;
    "#,
    );
}

#[test]
fn view_copy_nan_infinity_and_float_bits() {
    guest_true(
        r#"
        function probe() {
            var nan = new Uint8Array(new Float32Array([NaN]));
            var zeros = new Int32Array(new Float64Array([NaN, Infinity, -Infinity]));
            if (nan[0] !== 0) return 1;
            if (zeros[0] !== 0 || zeros[1] !== 0 || zeros[2] !== 0) return 2;
            // Immediately below 2, 2^-23 is one full Float32 ULP.
            // Check that predecessor as well as the true half-ULP midpoint.
            var lower = 1.000000059604644775390625;
            var predecessor = 1.99999988079071044921875;
            var upper = 1.999999940395355224609375;
            var s = new Float64Array([lower, predecessor, upper, -0, Infinity, NaN]);
            var d = new Float32Array(s);
            if (d[0] !== 1) return 3;
            if (d[1] !== predecessor) return 4;
            if (d[2] !== 2) return 5;
            if (1/d[3] !== -Infinity) return 6;
            if (d[4] !== Infinity) return 7;
            if (d[5] === d[5]) return 8;
            var b = new Uint8Array(d.buffer);
            var expected = [0,0,128,63, 255,255,255,63, 0,0,0,64, 0,0,0,128, 0,0,128,127];
            for (var i=0; i<20; i++) if (b[i] !== expected[i]) return 100+i;
            return true;
        }
        probe();
    "#,
    );
}

#[test]
fn view_copy_array_like_and_false_brand_refused() {
    guest_true(
        r#"
        function hook() { throw "conversion hook"; }
        var fake = {0: 7, length: 1, valueOf: hook, toString: hook};
        var forged = Object.create(Uint8Array.prototype);
        function refused(x) {
            try { new Uint32Array(x); }
            catch (e) { return e.name === "TypeError" && e.message === "unsupported object class"; }
            return false;
        }
        if (!refused(fake) || !refused(forged) || !refused(Uint8Array.prototype)) throw "brand refusals";
        var s = new Uint8Array([17, 34]);
        Object.setPrototypeOf(s, { length: 1, valueOf: hook, toString: hook });
        if (s.length !== 1) throw "source public length";
        var d = new Uint32Array(s);
        if (d.length !== 2 || d[0] !== 17 || d[1] !== 34) throw "internal window";
        Object.getPrototypeOf(d) === Uint32Array.prototype;
    "#,
    );
}

#[test]
fn view_copy_trailing_actuals_and_abrupt_order() {
    guest_true(
        r#"
        var s = new Uint8Array([7, 8, 9]);
        var T = Uint32Array;
        var alias = new T(s);
        if (alias.length !== 3 || alias[2] !== 9) throw "alias route";
        var errors = 0;
        try { new Uint32Array(s, 2); }
        catch (e) { if (e.name === "TypeError" && e.message === "unsupported object class") errors++; }
        var state = {trace: ""};
        var hook = {valueOf: function(){ throw "converted"; }};
        function mark(o, letter, result) { o.trace += letter; return result; }
        try { new Uint32Array(mark(state,"S",s), mark(state,"A",hook), mark(state,"B",hook), mark(state,"C",hook)); }
        catch (e) { if (e.name === "TypeError" && e.message === "unsupported object class") errors++; }
        if (errors !== 2 || state.trace !== "SABC") throw "arity and order";
        function stop(o) { o.trace += "X"; throw "tail"; }
        state.trace = "";
        var abrupt = false;
        try { new Uint32Array(mark(state,"S",s), stop(state), mark(state,"A",hook)); }
        catch (e) { abrupt = e === "tail"; }
        abrupt && state.trace === "SX";
    "#,
    );
}

#[test]
fn view_copy_destination_quota() {
    guest_true(
        r#"
        var s = new Uint8Array(4096);
        s[0] = 7;
        s[4095] = 9;
        var d = new Float64Array(s);
        if (d.length !== 4096 || d.byteLength !== 32768 || d.byteOffset !== 0) throw "quota layout";
        d[0] === 7 && d[1] === 0 && d[4095] === 9;
    "#,
    );
    let error = run(r#"
        var s = new Uint8Array(4097);
        try { new Float64Array(s); } catch (e) { throw "caught quota"; }
        false;
    "#)
    .expect_err("destination byte quota must be fatal");
    assert!(
        matches!(error, vm::VmError::HostError(ref message)
        if message == "array buffer length exceeds host quota"),
        "{error:?}"
    );
}
