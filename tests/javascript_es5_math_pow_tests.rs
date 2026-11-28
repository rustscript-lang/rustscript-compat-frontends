//! Fixed MicroQuickJS `6d4d7eb6b99011d5aab6e88a9b99e8fd4d86c6e9` witnesses for public Math.pow.
//! Set `MATH_POW_PINNED_MQJS` to that build's executable to replay the identical scripts.

use std::fmt::Write;
use std::process::Command;

use pd_vm_compat_frontends::{JAVASCRIPT_ES5_PLUGIN, javascript_es5_flavor, runtime};
use vm::{HostFunctionRegistry, Value, VmStatus};

const FUEL: u64 = 10_000_000;

fn run(source: String) -> Vec<Value> {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(move || {
            let catalog = runtime::cli::reference_array_cli_effective_catalog();
            let options = vm::CompileSourceFileOptions::new()
                .with_host_api_catalog(catalog.clone())
                .with_source_plugin(&JAVASCRIPT_ES5_PLUGIN);
            let compiled = vm::compile_source_with_flavor_and_options_with_capture_certification(
                &source,
                javascript_es5_flavor(),
                options,
            )
            .unwrap_or_else(|error| panic!("compile Math.pow fixture: {error:?}\n{source}"));
            let mut vm = compiled.into_vm().expect("certified VM");
            vm.set_jit_config(vm::JitConfig {
                enabled: false,
                ..vm::JitConfig::default()
            });
            runtime::array::initialize_typescript_owned_arrays(&mut vm, Default::default())
                .expect("owned arrays");
            let mut registry = HostFunctionRegistry::restricted();
            for module in [
                runtime::array::typescript_array_host_module(),
                runtime::array::typescript_owned_array_host_module(),
                runtime::array::typescript_array_snapshot_host_module(),
                runtime::scalar_math::typescript_scalar_math_host_module(),
                runtime::scalar_error::typescript_error_host_module(),
            ] {
                module
                    .install_from_catalog(&mut registry, &catalog)
                    .expect("catalog");
            }
            for name in [
                "abs",
                "acos",
                "asin",
                "atan",
                "atan2",
                "ceil",
                "copysign",
                "cos",
                "exp",
                "exp2",
                "floor",
                "is_finite",
                "is_infinite",
                "is_nan",
                "ln",
                "log10",
                "log2",
                "powf",
                "signum",
                "sin",
                "sqrt",
                "tan",
                "trunc",
            ] {
                registry
                    .allow_builtin(format!("math::{name}"))
                    .expect("Math builtin");
            }
            registry
                .allow_builtin("bytes::from_utf8")
                .expect("UTF-8 builtin");
            registry.bind_vm_cached(&mut vm).expect("bind VM");
            assert!(
                vm.capture_certification_stats()
                    .is_some_and(|stats| stats.valid)
            );
            vm.set_fuel(FUEL);
            assert_eq!(vm.get_fuel(), Some(FUEL));
            let status = vm.run();
            let remaining = vm.get_fuel();
            assert_eq!(
                status.expect("run Math.pow fixture"),
                VmStatus::Halted,
                "fuel left: {remaining:?}\n{source}"
            );
            assert!(matches!(remaining, Some(fuel) if fuel <= FUEL));
            assert!(!vm.jit_config().enabled);
            assert_eq!((vm.aot_exec_count(), vm.jit_native_exec_count()), (0, 0));
            let results = vm.stack().to_vec();
            vm.reset_for_reuse().expect("reset VM");
            assert_eq!(vm.host_context().resource_count(), 0);
            eprintln!(
                "Math.pow VM Halted, fuel left {remaining:?}, stack entries {}",
                results.len()
            );
            results
        })
        .expect("fixture thread")
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

#[derive(Clone, Copy)]
enum Expected {
    Bits(u64),
    NaN,
}

use Expected::{Bits, NaN};

const POS_ZERO: Expected = Bits(0x0000_0000_0000_0000);
const NEG_ZERO: Expected = Bits(0x8000_0000_0000_0000);
const POS_INF: Expected = Bits(0x7ff0_0000_0000_0000);
const NEG_INF: Expected = Bits(0xfff0_0000_0000_0000);
const ONE: Expected = Bits(0x3ff0_0000_0000_0000);
const NEG_ONE: Expected = Bits(0xbff0_0000_0000_0000);
const EIGHT: Expected = Bits(0x4020_0000_0000_0000);
const NINE: Expected = Bits(0x4022_0000_0000_0000);

fn assert_bits(actual: u64, expected: Expected, label: &str) {
    match expected {
        Bits(bits) => assert_eq!(
            actual, bits,
            "{label}: got {actual:#018x}, expected {bits:#018x}"
        ),
        NaN => assert!(
            f64::from_bits(actual).is_nan(),
            "{label}: got {actual:#018x}, expected NaN"
        ),
    }
}

fn boxed_bits(value: &Value, label: &str) -> u64 {
    let Value::Map(fields) = value else {
        panic!("{label}: expected Number box, got {value:?}")
    };
    assert_eq!(
        fields.get(&Value::string("tag")),
        Some(&Value::Int(3)),
        "{label}: Number tag"
    );
    let Some(Value::Float(number)) = fields.get(&Value::string("number")) else {
        panic!("{label}: expected Float payload, got {value:?}");
    };
    number.to_bits()
}

fn compare_micro(source: &str, earlier: usize, expected: &[(&str, Expected)]) {
    let Some(executable) = std::env::var_os("MATH_POW_PINNED_MQJS") else {
        return;
    };
    // Observe outside the shared script. Determine the buffer byte order from 1.0.
    let mut observer = format!(
        "var completion = (1,eval)({});\n",
        serde_json::to_string(source).expect("quote fixture")
    );
    observer.push_str(
        r#"
var floatView = new Float64Array(1);
var byteView = new Uint8Array(floatView.buffer);
floatView[0] = 1;
var littleEndian = byteView[7] === 63 && byteView[6] === 240;
if (!littleEndian && !(byteView[0] === 63 && byteView[1] === 240)) throw 'byte order';
function emit(v) {
    if (typeof v !== 'number') throw 'expected Number';
    if (v !== v) { print('NaN'); return; }
    floatView[0] = v;
    var hex = '';
    for (var i = 0; i < 8; i++) {
        var b = byteView[littleEndian ? 7 - i : i];
        hex += (b < 16 ? '0' : '') + b.toString(16);
    }
    print(hex);
}
"#,
    );
    for index in 0..earlier {
        writeln!(observer, "emit(point{index});").unwrap();
    }
    observer.push_str("emit(completion);");
    let result = Command::new(executable)
        .arg("-e")
        .arg(observer)
        .output()
        .expect("run pinned mqjs");
    assert!(
        result.status.success(),
        "pinned mqjs: {}\n{source}",
        String::from_utf8_lossy(&result.stderr)
    );
    let stdout = String::from_utf8(result.stdout).expect("mqjs UTF-8");
    let actual: Vec<_> = stdout.lines().collect();
    assert_eq!(
        actual.len(),
        expected.len(),
        "pinned mqjs observation count"
    );
    for (text, &(expression, expectation)) in actual.into_iter().zip(expected) {
        let bits = if text == "NaN" {
            f64::NAN.to_bits()
        } else {
            u64::from_str_radix(text, 16).expect("mqjs binary64 hex")
        };
        assert_bits(bits, expectation, &format!("Micro {expression}"));
    }
    eprintln!("Pinned Micro: {} observations", expected.len());
}

fn straight_line(preamble: &str, expected: &[(&str, Expected)]) {
    let mut source = String::from(preamble);
    let last = expected.len() - 1;
    for (index, &(expression, _)) in expected[..last].iter().enumerate() {
        writeln!(source, "var point{index} = {expression}; point{index};").unwrap();
    }
    writeln!(source, "{};", expected[last].0).unwrap();
    compare_micro(&source, last, expected);
    let stack = run(source);
    assert_eq!(stack.len(), expected.len(), "VM observation count");
    for (value, &(expression, expectation)) in stack.iter().zip(expected) {
        assert_bits(boxed_bits(value, expression), expectation, expression);
    }
}

#[test]
fn math_pow_special_values() {
    let mut cases = vec![
        ("Math.pow()", NaN),
        ("Math.pow(2)", NaN),
        ("Math.pow(nan,0)", ONE),
        ("Math.pow(nan,nz)", ONE),
        ("Math.pow(nan,2)", NaN),
        ("Math.pow(2,nan)", NaN),
        ("Math.pow(1,inf)", NaN),
        ("Math.pow(1,-inf)", NaN),
        ("Math.pow(-1,inf)", NaN),
        ("Math.pow(-1,-inf)", NaN),
        ("Math.pow(0.5,inf)", POS_ZERO),
        ("Math.pow(0.5,-inf)", POS_INF),
        ("Math.pow(2,inf)", POS_INF),
        ("Math.pow(2,-inf)", POS_ZERO),
    ];
    // Each row has exponents 3, 2, 0.5, -3, -2, -0.5, in that order.
    cases.extend([
        ("Math.pow(0,3)", POS_ZERO),
        ("Math.pow(0,2)", POS_ZERO),
        ("Math.pow(0,0.5)", POS_ZERO),
        ("Math.pow(0,-3)", POS_INF),
        ("Math.pow(0,-2)", POS_INF),
        ("Math.pow(0,-0.5)", POS_INF),
        ("Math.pow(nz,3)", NEG_ZERO),
        ("Math.pow(nz,2)", POS_ZERO),
        ("Math.pow(nz,0.5)", POS_ZERO),
        ("Math.pow(nz,-3)", NEG_INF),
        ("Math.pow(nz,-2)", POS_INF),
        ("Math.pow(nz,-0.5)", POS_INF),
        ("Math.pow(inf,3)", POS_INF),
        ("Math.pow(inf,2)", POS_INF),
        ("Math.pow(inf,0.5)", POS_INF),
        ("Math.pow(inf,-3)", POS_ZERO),
        ("Math.pow(inf,-2)", POS_ZERO),
        ("Math.pow(inf,-0.5)", POS_ZERO),
        ("Math.pow(-inf,3)", NEG_INF),
        ("Math.pow(-inf,2)", POS_INF),
        ("Math.pow(-inf,0.5)", POS_INF),
        ("Math.pow(-inf,-3)", NEG_ZERO),
        ("Math.pow(-inf,-2)", POS_ZERO),
        ("Math.pow(-inf,-0.5)", POS_ZERO),
    ]);
    assert_eq!(cases.len(), 38);
    straight_line("var inf = 1/0; var nz = 1/(-inf); var nan = 0/0;\n", &cases);
}

#[test]
fn math_pow_exponent_boundaries() {
    // Observe the same operands the calls below use, not a Rust conversion of them.
    let inputs = [
        ("odd", Bits(0x433f_ffff_ffff_ffff)),
        ("even", Bits(0x4340_0000_0000_0000)),
        ("nextEven", Bits(0x4340_0000_0000_0001)),
        ("negOdd", Bits(0xc33f_ffff_ffff_ffff)),
        ("negEven", Bits(0xc340_0000_0000_0000)),
        ("negTwo", Bits(0xc000_0000_0000_0000)),
        ("subOdd", Bits(0xc090_c400_0000_0000)),
        ("subEven", Bits(0xc090_c800_0000_0000)),
        ("underOdd", Bits(0xc090_cc00_0000_0000)),
    ];
    let calls = [
        ("Math.pow(-2,3)", Bits(0xc020_0000_0000_0000)),
        ("Math.pow(-2,2)", Bits(0x4010_0000_0000_0000)),
        ("Math.pow(-2,-3)", Bits(0xbfc0_0000_0000_0000)),
        ("Math.pow(-2,0.5)", NaN),
        ("Math.pow(2,-3)", Bits(0x3fc0_0000_0000_0000)),
        ("Math.pow(4,0.5)", Bits(0x4000_0000_0000_0000)),
        ("Math.pow(9,0.5)", Bits(0x4008_0000_0000_0000)),
        ("Math.pow(3,2)", NINE),
        ("Math.pow(-1,odd)", NEG_ONE),
        ("Math.pow(-1,even)", ONE),
        ("Math.pow(-1,nextEven)", ONE),
        ("Math.pow(-1,negOdd)", NEG_ONE),
        ("Math.pow(-1,negEven)", ONE),
        ("Math.pow(2,1023)", Bits(0x7fe0_0000_0000_0000)),
        ("Math.pow(2,1024)", POS_INF),
        ("Math.pow(-2,1023)", Bits(0xffe0_0000_0000_0000)),
        ("Math.pow(-2,1024)", POS_INF),
        ("Math.pow(-2,1025)", NEG_INF),
        ("Math.pow(2,subEven)", Bits(0x0000_0000_0000_0001)),
        ("Math.pow(2,underOdd)", POS_ZERO),
        ("Math.pow(negTwo,subOdd)", Bits(0x8000_0000_0000_0002)),
        ("Math.pow(negTwo,subEven)", Bits(0x0000_0000_0000_0001)),
        ("Math.pow(negTwo,underOdd)", NEG_ZERO),
    ];
    assert_eq!(calls.len(), 23);
    straight_line(
        "var odd=9007199254740991, even=9007199254740992, nextEven=9007199254740994;\n\
         var negOdd=-odd, negEven=-even, negTwo=-2, subOdd=-1073, subEven=-1074, underOdd=-1075;\n",
        &[inputs.as_slice(), calls.as_slice()].concat(),
    );
}

#[test]
fn math_pow_call_shapes() {
    straight_line(
        "var pow = Math.pow; var borrower = {pow: pow};\n",
        &[
            ("Math.pow(2,3)", EIGHT),
            ("Math.pow(3,2)", NINE),
            ("pow(2,3)", EIGHT),
            ("borrower.pow(2,3)", EIGHT),
            ("Math.pow.length", Bits(0x4000_0000_0000_0000)),
        ],
    );
}

fn completion(source: &str, expected: Expected, label: &str) {
    compare_micro(source, 0, &[(label, expected)]);
    let stack = run(source.to_owned());
    // The exception-capable lowering can include its raw success flag before
    // the guest completion. It is not a second guest observation.
    let value = match stack.as_slice() {
        [value] | [Value::Bool(true), value] => value,
        _ => panic!("{label}: expected one guest completion, got {stack:?}"),
    };
    assert_bits(boxed_bits(value, label), expected, label);
}

#[test]
fn math_pow_argument_order() {
    completion(
        r#"
'use strict';
var trace = {n: 0};
var base = {t: trace, valueOf: function() { this.t.n = this.t.n * 10 + 4; return 2; }};
var exponent = {t: trace, valueOf: function() { this.t.n = this.t.n * 10 + 5; return 3; }};
var tail = {n: 0, valueOf: function() { this.n = 1; return 7; },
                   toString: function() { this.n = 2; return '7'; }};
var borrower = {n: 0, pow: Math.pow, valueOf: function() { this.n = 1; return 9; },
                                    toString: function() { this.n = 2; return '9'; }};
var result = borrower.pow((trace.n=trace.n*10+1,base),
                          (trace.n=trace.n*10+2,exponent),
                          (trace.n=trace.n*10+3,tail));
if (trace.n !== 12345) throw 'Eb Ee E3 Cb Ce';
if (tail.n !== 0) throw 'tail converted';
if (borrower.n !== 0) throw 'receiver converted';
result;
"#,
        EIGHT,
        "borrowed Math.pow evaluation and conversion order",
    );
}

#[test]
fn math_pow_throwing_base_skips_exponent_conversion() {
    completion(
        r#"
'use strict';
var trace = {n: 0}; var marker = {}; var caught = false;
var base = {t: trace, m: marker, valueOf: function() { this.t.n = this.t.n * 10 + 4; throw this.m; }};
var exponent = {t: trace, valueOf: function() { this.t.n = this.t.n * 10 + 5; return 3; }};
try { Math.pow((trace.n=trace.n*10+1,base), (trace.n=trace.n*10+2,exponent), (trace.n=trace.n*10+3,0)); }
catch (error) { caught = error === marker; }
if (!caught) throw 'lost base marker';
if (trace.n !== 1234) throw 'expected Eb Ee E3 Cb only';
8;
"#,
        EIGHT,
        "throwing base conversion",
    );
}

#[test]
fn math_pow_nan_base_still_converts_exponent() {
    completion(
        r#"
'use strict';
var exponent = {n: 0, valueOf: function() { this.n = this.n + 1; return 2; }};
var result = Math.pow(0/0, exponent);
if (exponent.n !== 1) throw 'expected one exponent conversion';
result;
"#,
        NaN,
        "NaN base with finite exponent conversion",
    );
    completion(
        r#"
'use strict';
var marker = {}; var caught = false;
var exponent = {m: marker, valueOf: function() { throw this.m; }};
try { Math.pow(0/0, exponent); } catch (error) { caught = error === marker; }
if (!caught) throw 'lost exponent marker';
8;
"#,
        EIGHT,
        "NaN base with throwing exponent conversion",
    );
}

#[test]
fn math_pow_zero_exponent_still_converts_base() {
    completion(
        r#"
'use strict';
var marker = {}; var caught = false;
var base = {m: marker, valueOf: function() { throw this.m; }};
try { Math.pow(base, 0); } catch (error) { caught = error === marker; }
if (!caught) throw 'zero exponent skipped base conversion';
8;
"#,
        EIGHT,
        "zero exponent with throwing base conversion",
    );
}
