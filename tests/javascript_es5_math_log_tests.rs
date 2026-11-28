//! Fixed Math.log witnesses from MicroQuickJS 6d4d7eb6b99011d5aab6e88a9b99e8fd4d86c6e9.
//! Set `ES5_LOG_MQJS` to that executable for a same-source differential run.
//! This qualifies only the listed points and ordinary call paths, not other
//! finite inputs or other invocation mechanisms.

use std::{fmt::Write as _, process::Command};

use pd_vm_compat_frontends::{JAVASCRIPT_ES5_PLUGIN, javascript_es5_flavor, runtime};
use vm::{HostFunctionRegistry, Value, VmStatus};

const FUEL: u64 = 20_000_000;
const LN_2: u64 = 0x3fe6_2e42_fefa_39ef;
const NEG_INFINITY: u64 = 0xfff0_0000_0000_0000;

type Observation<'a> = (&'a str, Option<u64>); // None means NaN by category.

const SPECIAL: &str = r#"
var point0 = Math.log(); point0;
var point1 = Math.log(0 / 0); point1;
var point2 = Math.log(-1); point2;
var point3 = Math.log(-1 / 0); point3;
var point4 = Math.log(1 / 0); point4;
var point5 = Math.log(0); point5;
var point6 = Math.log(1 / (-1 / 0)); point6;
Math.log(1);
"#;

// Keep the actual binary64 inputs observable, particularly the two sides of
// the normal boundary: their log results are equal even though the inputs differ.
// Tuple fields: label, source expression, optional input bits, output bits.
const FINITE: &[(&str, &str, Option<u64>, u64)] = &[
    ("2", "2", None, LN_2),
    ("0.5", "0.5", None, 0xbfe6_2e42_fefa_39ef),
    ("3", "3", None, 0x3ff1_93ea_7aad_030b),
    ("10", "10", None, 0x4002_6bb1_bbb5_5516),
    (
        "min subnormal",
        "5e-324",
        Some(0x0000_0000_0000_0001),
        0xc087_4385_446d_71c3,
    ),
    (
        "max subnormal",
        "2.225073858507201e-308",
        Some(0x000f_ffff_ffff_ffff),
        0xc086_232b_dd7a_bcd2,
    ),
    (
        "min normal",
        "2.2250738585072014e-308",
        Some(0x0010_0000_0000_0000),
        0xc086_232b_dd7a_bcd2,
    ),
    (
        "predecessor of 1",
        "0.9999999999999999",
        Some(0x3fef_ffff_ffff_ffff),
        0xbca0_0000_0000_0000,
    ),
    (
        "successor of 1",
        "1.0000000000000002",
        Some(0x3ff0_0000_0000_0001),
        0x3caf_ffff_ffff_ffff,
    ),
    (
        "max finite",
        "1.7976931348623157e+308",
        Some(0x7fef_ffff_ffff_ffff),
        0x4086_2e42_fefa_39ef,
    ),
];

const CALL_SHAPES: &str = r#"
'use strict';
var extracted = Math.log;
var holder = {
    method: extracted, receiverHooks: 0,
    get valueOf() { this.receiverHooks = this.receiverHooks + 1; throw 'receiver getter'; },
    toString: function () { this.receiverHooks = this.receiverHooks + 1; throw 'receiver toString'; }
};
if (extracted.length !== 1) throw 'length';
var direct = Math.log(2);
var detached = extracted(2);
var borrowed = holder.method(2);
if (direct !== 0.6931471805599453) throw 'direct result';
if (detached !== direct) throw 'extracted result';
if (borrowed !== direct) throw 'borrowed result';
if (holder.receiverHooks !== 0) throw 'receiver conversion';
borrowed;
"#;

// The callback itself has to observe 123; two independent final counters
// would not distinguish interleaved argument evaluation and conversion.
const ARGUMENT_ORDER: &str = r#"
'use strict';
var extracted = Math.log;
var holder = { method: extracted };
var trace = { order: 0, firstHooks: 0, tailHooks: 0 };
var first = {
    trace: trace,
    valueOf: function () {
        if (this.trace.order !== 123) throw 'first before all expressions';
        this.trace.firstHooks = this.trace.firstHooks + 1;
        return 2;
    },
    toString: function () { throw 'fallback after primitive'; }
};
var tail = {
    trace: trace,
    get valueOf() { this.trace.tailHooks = this.trace.tailHooks + 1; throw 'tail getter'; },
    toString: function () { this.trace.tailHooks = this.trace.tailHooks + 1; throw 'tail toString'; }
};
function mark(state, digit, value) {
    state.order = state.order * 10 + digit;
    return value;
}
var direct = Math.log(mark(trace, 1, first), mark(trace, 2, tail), mark(trace, 3, tail));
if (trace.order !== 123 || trace.firstHooks !== 1) throw 'direct order';
trace.order = 0;
var detached = extracted(mark(trace, 1, first), mark(trace, 2, tail), mark(trace, 3, tail));
if (trace.order !== 123 || trace.firstHooks !== 2) throw 'extracted order';
trace.order = 0;
var borrowed = holder.method(mark(trace, 1, first), mark(trace, 2, tail), mark(trace, 3, tail));
if (trace.order !== 123 || trace.firstHooks !== 3) throw 'borrowed order';
if (trace.tailHooks !== 0) throw 'tail conversion';
if (direct !== 0.6931471805599453) throw 'valueOf result';
if (detached !== direct || borrowed !== direct) throw 'forwarding';
borrowed;
"#;

const CONVERSION: &str = r#"
'use strict';
var fallback = {
    phase: 0,
    valueOf: function () { this.phase = this.phase * 10 + 1; return this; },
    toString: function () { this.phase = this.phase * 10 + 2; return '2'; }
};
var converted = Math.log(fallback);
if (fallback.phase !== 12) throw 'fallback order';
if (converted !== 0.6931471805599453) throw 'narrow string result';
var bad = {
    phase: 0,
    valueOf: function () { this.phase = this.phase * 10 + 1; return this; },
    toString: function () { this.phase = this.phase * 10 + 2; return this; }
};
var name = '';
try { Math.log(bad); } catch (conversionError) { name = conversionError.name; }
if (bad.phase !== 12) throw 'non-primitive hook order';
if (name !== 'TypeError') throw 'two non-primitive results';
converted;
"#;

const ABRUPT_ORDER: &str = r#"
'use strict';
var extracted = Math.log;
var holder = { method: extracted };
var trace = { order: 0, tailHooks: 0, fallbackHooks: 0 };
var token = {};
var tail = {
    trace: trace,
    get valueOf() { this.trace.tailHooks = this.trace.tailHooks + 1; throw 'tail getter'; },
    toString: function () { this.trace.tailHooks = this.trace.tailHooks + 1; throw 'tail toString'; }
};
function tailExpr(state, value) { state.order = state.order * 10 + 2; return value; }
function throwExpr(state, marker) { state.order = 1; throw marker; }
var caught = null;
try { Math.log(throwExpr(trace, token), tailExpr(trace, tail)); }
catch (expressionError) { caught = expressionError; }
if (caught !== token || trace.order !== 1) throw 'argument expression throw';

var getter = {
    trace: trace, token: token,
    get valueOf() { this.trace.order = this.trace.order * 10 + 3; throw this.token; },
    toString: function () { this.trace.fallbackHooks = this.trace.fallbackHooks + 1; return '2'; }
};
trace.order = 0;
caught = null;
try { extracted((trace.order = 1, getter), tailExpr(trace, tail)); }
catch (getterError) { caught = getterError; }
if (caught !== token || trace.order !== 123) throw 'valueOf getter throw';

var method = {
    trace: trace, token: token,
    valueOf: function () { this.trace.order = this.trace.order * 10 + 3; throw this.token; },
    toString: function () { this.trace.fallbackHooks = this.trace.fallbackHooks + 1; return '2'; }
};
trace.order = 0;
caught = null;
try { holder.method((trace.order = 1, method), tailExpr(trace, tail)); }
catch (methodError) { caught = methodError; }
if (caught !== token || trace.order !== 123) throw 'valueOf method throw';
if (trace.fallbackHooks !== 0) throw 'fallback after abrupt conversion';
if (trace.tailHooks !== 0) throw 'tail conversion';
Math.log(2);
"#;

fn execute(label: &str, source: &str) -> Vec<Value> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(32 * 1024 * 1024)
            .spawn_scoped(scope, || {
                let catalog = runtime::cli::reference_array_cli_effective_catalog();
                let options = vm::CompileSourceFileOptions::new()
                    .with_source_plugin(&JAVASCRIPT_ES5_PLUGIN)
                    .with_host_api_catalog(catalog.clone());
                let compiled = vm::compile_source_with_flavor_and_options_with_capture_certification(
                    source,
                    javascript_es5_flavor(),
                    options,
                )
                .unwrap_or_else(|err| panic!("{label}: certified ES5 compilation: {err:?}"));
                let mut machine = compiled.into_vm().expect("certified VM");
                machine.set_jit_config(vm::JitConfig {
                    enabled: false,
                    ..vm::JitConfig::default()
                });
                runtime::array::initialize_typescript_owned_arrays(
                    &mut machine,
                    runtime::array::OwnedArrayLimits::default(),
                )
                .expect("owned arrays");
                let mut registry = HostFunctionRegistry::restricted();
                for module in [
                    runtime::array::typescript_array_host_module(),
                    runtime::array::typescript_owned_array_host_module(),
                    runtime::array::typescript_array_snapshot_host_module(),
                    runtime::scalar_math::typescript_scalar_math_host_module(),
                    runtime::scalar_error::typescript_error_host_module(),
                ] {
                    module.install_from_catalog(&mut registry, &catalog).expect("exact catalog");
                }
                // Selecting log retains the shared Math realm dispatcher.
                for name in [
                    "abs", "acos", "asin", "atan", "atan2", "ceil", "copysign", "cos", "exp", "exp2",
                    "floor", "is_finite", "is_infinite", "is_nan", "ln", "log10", "log2", "powf",
                    "signum", "sin", "sqrt", "tan", "trunc",
                ] {
                    registry.allow_builtin(format!("math::{name}")).expect("retained Math builtin");
                }
                registry.allow_builtin("bytes::from_utf8").expect("UTF-8");
                registry.bind_vm_cached(&mut machine).expect("bind catalog");

                machine.set_fuel(FUEL);
                let before = machine.get_fuel();
                let status = machine.run();
                let after = machine.get_fuel();
                let execution = (
                    machine.jit_config().enabled,
                    machine.aot_exec_count(),
                    machine.jit_native_exec_count(),
                );
                let resources = machine.host_context().resource_count();
                eprintln!("Compat {label}: {status:?}; (jit,aot,native)={execution:?}; fuel={before:?}->{after:?}; resources={resources}");
                assert_eq!(status.expect("guest Script must complete"), VmStatus::Halted, "{label}");
                assert_eq!(execution, (false, 0, 0), "{label}");
                assert_eq!(before, Some(FUEL), "{label}");
                assert!(matches!(after, Some(left) if left < FUEL), "{label}");
                assert!(machine.capture_certification_stats().is_some_and(|stats| stats.valid), "{label}");
                assert!(resources <= 1, "{label}: host resource count");
                let stack = machine.stack().to_vec();
                machine.reset_for_reuse().expect("reset");
                let after_reset = machine.host_context().resource_count();
                assert_eq!(after_reset, 0, "{label}: resources after reset");
                eprintln!("Compat {label}: resources after reset={after_reset}");
                stack
            })
            .expect("interpreter thread")
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

fn float_payload(label: &str, value: &Value) -> f64 {
    let Value::Map(boxed) = value else {
        panic!("{label}: expected a boxed Number, got {value:?}");
    };
    assert_eq!(
        boxed.get(&Value::string("tag")),
        Some(&Value::Int(3)),
        "{label}: Number tag"
    );
    let payload = boxed.get(&Value::string("number"));
    let Some(Value::Float(number)) = payload else {
        panic!("{label}: expected a Float Number payload, got {payload:?}");
    };
    *number
}

fn check_bits(
    engine: &str,
    fixture: &str,
    (point, expected): (&str, Option<u64>),
    actual: Option<u64>,
) {
    eprintln!("{engine} {fixture}: {point}: {actual:#018x?}");
    assert_eq!(
        actual, expected,
        "{engine} {fixture}: {point}: binary64 (None = NaN)"
    );
}

fn check_micro(fixture: &str, source: &str, observations: &[Observation<'_>]) {
    let Some(mqjs) = std::env::var_os("ES5_LOG_MQJS") else {
        return;
    };
    let guest = serde_json::to_string(source).expect("encode unchanged guest source");
    // The observer stays outside the shared guest script. Calibrate the word
    // order on 1 and classify NaN without inspecting its payload.
    let probe = format!(
        r#"
var completion = (1, eval)({guest});
var floats = new Float64Array(1);
var words = new Uint32Array(floats.buffer);
floats[0] = 1;
if (words[0] !== 0 || words[1] !== 0x3ff00000) throw 'observer word order';
function observe(value) {{
    if (typeof value !== 'number') throw 'expected a Number';
    if (value !== value) {{ print('NaN'); return; }}
    floats[0] = value;
    print(words[1].toString(16), words[0].toString(16));
}}
for (var i = 0; i < {}; i++) observe(globalThis['point' + i]);
observe(completion);
"#,
        observations.len() - 1
    );
    let output = Command::new(mqjs)
        .args(["-e", &probe])
        .output()
        .expect("pinned mqjs");
    assert!(
        output.status.success(),
        "Micro {fixture}: {:?}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("Micro UTF-8");
    let mut lines = stdout.lines();
    for &observation in observations {
        let line = lines.next().expect("Micro observation");
        let actual = if line == "NaN" {
            None
        } else {
            let (hi, lo) = line.split_once(' ').expect("two Micro hex words");
            let word = |s| u64::from(u32::from_str_radix(s, 16).expect("Micro hex word"));
            Some((word(hi) << 32) | word(lo))
        };
        check_bits("Micro", fixture, observation, actual);
    }
    assert_eq!(lines.next(), None, "Micro {fixture}: extra observations");
}

fn expect_points(fixture: &str, source: &str, observations: &[Observation<'_>]) {
    check_micro(fixture, source, observations);
    let stack = execute(fixture, source);
    assert_eq!(
        stack.len(),
        observations.len(),
        "{fixture}: one box per original observation"
    );
    for (&observation, value) in observations.iter().zip(&stack) {
        let number = float_payload(observation.0, value);
        check_bits(
            "Compat",
            fixture,
            observation,
            (!number.is_nan()).then(|| number.to_bits()),
        );
    }
}

fn expect_completion(fixture: &str, source: &str) {
    let expected = ("completion", Some(LN_2));
    check_micro(fixture, source, &[expected]);
    let stack = execute(fixture, source);
    // Exception-capable Script completion may retain a raw success marker.
    let completion = match stack.as_slice() {
        [value] | [Value::Bool(true), value] => value,
        _ => panic!("{fixture}: unexpected completion stack: {stack:?}"),
    };
    let number = float_payload(fixture, completion);
    check_bits("Compat", fixture, expected, Some(number.to_bits()));
}

#[test]
fn p8_math_log_special_domain() {
    expect_points(
        "special domain",
        SPECIAL,
        &[
            ("missing", None),
            ("NaN", None),
            ("-1", None),
            ("-Infinity", None),
            ("+Infinity", Some(0x7ff0_0000_0000_0000)),
            ("+0", Some(NEG_INFINITY)),
            ("-0", Some(NEG_INFINITY)),
            ("1 -> +0", Some(0)),
        ],
    );
}

#[test]
fn p8_math_log_finite_and_boundary_points() {
    let mut source = String::new();
    let mut observations = Vec::new();

    for (index, &(label, input, input_bits, output_bits)) in FINITE.iter().enumerate() {
        let argument = if let Some(bits) = input_bits {
            let name = format!("point{}", observations.len());
            writeln!(source, "var {name} = {input}; {name};").unwrap();
            observations.push((format!("input {label}"), Some(bits)));
            name
        } else {
            input.to_owned()
        };
        if index + 1 == FINITE.len() {
            writeln!(source, "Math.log({argument});").unwrap();
        } else {
            let name = format!("point{}", observations.len());
            writeln!(source, "var {name} = Math.log({argument}); {name};").unwrap();
        }
        observations.push((format!("log({label})"), Some(output_bits)));
    }
    let observations: Vec<_> = observations
        .iter()
        .map(|(label, bits)| (label.as_str(), *bits))
        .collect();
    expect_points("finite and boundary points", &source, &observations);
}

#[test]
fn p8_math_log_call_shapes() {
    expect_completion("direct, extracted, borrowed", CALL_SHAPES);
}

#[test]
fn p8_math_log_conversion_and_order() {
    expect_completion(
        "argument expressions before first conversion",
        ARGUMENT_ORDER,
    );
    expect_completion("fallback and non-primitive conversion", CONVERSION);
    expect_completion("abrupt evaluation and conversion", ABRUPT_ORDER);
}
