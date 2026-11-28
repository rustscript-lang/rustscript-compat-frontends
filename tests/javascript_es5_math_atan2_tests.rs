//! Fixed `Math.atan2(y, x)` points with MicroQuickJS 6d4d7eb6b99011d5aab6e88a9b99e8fd4d86c6e9.
//! This is a pointwise witness set, not a claim about libm accuracy or the rest
//! of the finite domain. NaN is compared by category only.

use pd_vm_compat_frontends::{JAVASCRIPT_ES5_PLUGIN, javascript_es5_flavor, runtime};
use vm::{HostFunctionRegistry, Value, VmStatus};

const FUEL: u64 = 20_000_000;
const TWO_THREE: u64 = 0x3fe2_d0ea_d606_6395;

const SPECIAL_GRID: &str = r#"
var point0 = Math.atan2(0, 0); point0;
var point1 = Math.atan2(0, -0); point1;
var point2 = Math.atan2(0, 1); point2;
var point3 = Math.atan2(0, -1); point3;
var point4 = Math.atan2(0, 1 / 0); point4;
var point5 = Math.atan2(0, -1 / 0); point5;
var point6 = Math.atan2(0, 0 / 0); point6;
var point7 = Math.atan2(-0, 0); point7;
var point8 = Math.atan2(-0, -0); point8;
var point9 = Math.atan2(-0, 1); point9;
var point10 = Math.atan2(-0, -1); point10;
var point11 = Math.atan2(-0, 1 / 0); point11;
var point12 = Math.atan2(-0, -1 / 0); point12;
var point13 = Math.atan2(-0, 0 / 0); point13;
var point14 = Math.atan2(1, 0); point14;
var point15 = Math.atan2(1, -0); point15;
var point16 = Math.atan2(1, 1); point16;
var point17 = Math.atan2(1, -1); point17;
var point18 = Math.atan2(1, 1 / 0); point18;
var point19 = Math.atan2(1, -1 / 0); point19;
var point20 = Math.atan2(1, 0 / 0); point20;
var point21 = Math.atan2(-1, 0); point21;
var point22 = Math.atan2(-1, -0); point22;
var point23 = Math.atan2(-1, 1); point23;
var point24 = Math.atan2(-1, -1); point24;
var point25 = Math.atan2(-1, 1 / 0); point25;
var point26 = Math.atan2(-1, -1 / 0); point26;
var point27 = Math.atan2(-1, 0 / 0); point27;
var point28 = Math.atan2(1 / 0, 0); point28;
var point29 = Math.atan2(1 / 0, -0); point29;
var point30 = Math.atan2(1 / 0, 1); point30;
var point31 = Math.atan2(1 / 0, -1); point31;
var point32 = Math.atan2(1 / 0, 1 / 0); point32;
var point33 = Math.atan2(1 / 0, -1 / 0); point33;
var point34 = Math.atan2(1 / 0, 0 / 0); point34;
var point35 = Math.atan2(-1 / 0, 0); point35;
var point36 = Math.atan2(-1 / 0, -0); point36;
var point37 = Math.atan2(-1 / 0, 1); point37;
var point38 = Math.atan2(-1 / 0, -1); point38;
var point39 = Math.atan2(-1 / 0, 1 / 0); point39;
var point40 = Math.atan2(-1 / 0, -1 / 0); point40;
var point41 = Math.atan2(-1 / 0, 0 / 0); point41;
var point42 = Math.atan2(0 / 0, 0); point42;
var point43 = Math.atan2(0 / 0, -0); point43;
var point44 = Math.atan2(0 / 0, 1); point44;
var point45 = Math.atan2(0 / 0, -1); point45;
var point46 = Math.atan2(0 / 0, 1 / 0); point46;
var point47 = Math.atan2(0 / 0, -1 / 0); point47;
Math.atan2(0 / 0, 0 / 0);
"#;
const SPECIAL_GRID_BITS: &[(&str, Option<u64>)] = &[
    ("atan2(0, 0)", Some(0x0000_0000_0000_0000)),
    ("atan2(0, -0)", Some(0x4009_21fb_5444_2d18)),
    ("atan2(0, 1)", Some(0x0000_0000_0000_0000)),
    ("atan2(0, -1)", Some(0x4009_21fb_5444_2d18)),
    ("atan2(0, 1 / 0)", Some(0x0000_0000_0000_0000)),
    ("atan2(0, -1 / 0)", Some(0x4009_21fb_5444_2d18)),
    ("atan2(0, 0 / 0)", None),
    ("atan2(-0, 0)", Some(0x8000_0000_0000_0000)),
    ("atan2(-0, -0)", Some(0xc009_21fb_5444_2d18)),
    ("atan2(-0, 1)", Some(0x8000_0000_0000_0000)),
    ("atan2(-0, -1)", Some(0xc009_21fb_5444_2d18)),
    ("atan2(-0, 1 / 0)", Some(0x8000_0000_0000_0000)),
    ("atan2(-0, -1 / 0)", Some(0xc009_21fb_5444_2d18)),
    ("atan2(-0, 0 / 0)", None),
    ("atan2(1, 0)", Some(0x3ff9_21fb_5444_2d18)),
    ("atan2(1, -0)", Some(0x3ff9_21fb_5444_2d18)),
    ("atan2(1, 1)", Some(0x3fe9_21fb_5444_2d18)),
    ("atan2(1, -1)", Some(0x4002_d97c_7f33_21d2)),
    ("atan2(1, 1 / 0)", Some(0x0000_0000_0000_0000)),
    ("atan2(1, -1 / 0)", Some(0x4009_21fb_5444_2d18)),
    ("atan2(1, 0 / 0)", None),
    ("atan2(-1, 0)", Some(0xbff9_21fb_5444_2d18)),
    ("atan2(-1, -0)", Some(0xbff9_21fb_5444_2d18)),
    ("atan2(-1, 1)", Some(0xbfe9_21fb_5444_2d18)),
    ("atan2(-1, -1)", Some(0xc002_d97c_7f33_21d2)),
    ("atan2(-1, 1 / 0)", Some(0x8000_0000_0000_0000)),
    ("atan2(-1, -1 / 0)", Some(0xc009_21fb_5444_2d18)),
    ("atan2(-1, 0 / 0)", None),
    ("atan2(1 / 0, 0)", Some(0x3ff9_21fb_5444_2d18)),
    ("atan2(1 / 0, -0)", Some(0x3ff9_21fb_5444_2d18)),
    ("atan2(1 / 0, 1)", Some(0x3ff9_21fb_5444_2d18)),
    ("atan2(1 / 0, -1)", Some(0x3ff9_21fb_5444_2d18)),
    ("atan2(1 / 0, 1 / 0)", Some(0x3fe9_21fb_5444_2d18)),
    ("atan2(1 / 0, -1 / 0)", Some(0x4002_d97c_7f33_21d2)),
    ("atan2(1 / 0, 0 / 0)", None),
    ("atan2(-1 / 0, 0)", Some(0xbff9_21fb_5444_2d18)),
    ("atan2(-1 / 0, -0)", Some(0xbff9_21fb_5444_2d18)),
    ("atan2(-1 / 0, 1)", Some(0xbff9_21fb_5444_2d18)),
    ("atan2(-1 / 0, -1)", Some(0xbff9_21fb_5444_2d18)),
    ("atan2(-1 / 0, 1 / 0)", Some(0xbfe9_21fb_5444_2d18)),
    ("atan2(-1 / 0, -1 / 0)", Some(0xc002_d97c_7f33_21d2)),
    ("atan2(-1 / 0, 0 / 0)", None),
    ("atan2(0 / 0, 0)", None),
    ("atan2(0 / 0, -0)", None),
    ("atan2(0 / 0, 1)", None),
    ("atan2(0 / 0, -1)", None),
    ("atan2(0 / 0, 1 / 0)", None),
    ("atan2(0 / 0, -1 / 0)", None),
    ("atan2(0 / 0, 0 / 0)", None),
];

const FINITE_AND_MISSING: &str = r#"
var point0 = Math.atan2(0.5, 2); point0;
var point1 = Math.atan2(0.5, -2); point1;
var point2 = Math.atan2(-0.5, 2); point2;
var point3 = Math.atan2(-0.5, -2); point3;
var point4 = Math.atan2(2, 3); point4;
var point5 = Math.atan2(3, 2); point5;
var point6 = Math.atan2(); point6;
Math.atan2(1);
"#;
const FINITE_AND_MISSING_BITS: &[(&str, Option<u64>)] = &[
    ("atan2(0.5, 2)", Some(0x3fcf_5b75_f92c_80dd)),
    ("atan2(0.5, -2)", Some(0x4007_2c43_f4b1_650a)),
    ("atan2(-0.5, 2)", Some(0xbfcf_5b75_f92c_80dd)),
    ("atan2(-0.5, -2)", Some(0xc007_2c43_f4b1_650a)),
    ("atan2(2, 3)", Some(0x3fe2_d0ea_d606_6395)),
    ("atan2(3, 2)", Some(0x3fef_730b_d281_f69b)),
    ("atan2()", None),
    ("atan2(1)", None),
];

const CALL_SHAPES: &str = r#"
'use strict';
var atan2 = Math.atan2;
var holder = {
    atan2: atan2, hits: 0,
    valueOf: function () { this.hits = this.hits + 1; throw 11; },
    toString: function () { this.hits = this.hits + 1; throw 12; }
};
if (atan2.length !== 2) throw 'arity';
var direct = Math.atan2(2, 3);
var extracted = atan2(2, 3);
var borrowed = holder.atan2(2, 3);
if (direct !== 0.5880026035475675) throw 'direct';
if (extracted !== direct) throw 'extracted';
if (borrowed !== direct) throw 'borrowed';
if (holder.hits !== 0) throw 'receiver conversion';
borrowed;
"#;

const CONVERSION_ORDER: &str = r#"
'use strict';
var trace = { order: '', tail: 0 };
function mark(state, step, value) {
    state.order = state.order + step;
    return value;
}
var y = {
    trace: trace,
    valueOf: function () { this.trace.order = this.trace.order + 'Cy'; return 2; },
    toString: function () { throw 21; }
};
var x = {
    trace: trace,
    valueOf: function () { this.trace.order = this.trace.order + 'Cx'; return 3; },
    toString: function () { throw 22; }
};
var tail = {
    trace: trace,
    valueOf: function () { this.trace.tail = this.trace.tail + 1; throw 23; },
    toString: function () { this.trace.tail = this.trace.tail + 1; throw 24; }
};
var result = Math.atan2(mark(trace, 'Ey', y), mark(trace, 'Ex', x), mark(trace, 'E3', tail));
if (trace.order !== 'EyExE3CyCx') throw 'expression and conversion order';
if (trace.tail !== 0) throw 'third argument converted';
result;
"#;

const ABRUPT_Y: &str = r#"
'use strict';
var trace = { order: '' };
function mark(state, step, value) {
    state.order = state.order + step;
    return value;
}
var y = {
    trace: trace,
    valueOf: function () { this.trace.order = this.trace.order + 'Cy'; throw 31; }
};
var x = {
    trace: trace,
    valueOf: function () { this.trace.order = this.trace.order + 'Cx'; throw 32; }
};
var caught = 0;
try {
    Math.atan2(mark(trace, 'Ey', y), mark(trace, 'Ex', x), mark(trace, 'E3', 17));
} catch (yError) { caught = yError; }
if (caught !== 31) throw 'lost y exception';
if (trace.order !== 'EyExE3Cy') throw 'conversion continued after y threw';
Math.atan2(2, 3);
"#;

const NAN_Y: &str = r#"
'use strict';
var trace = { order: '' };
var y = {
    trace: trace,
    valueOf: function () { this.trace.order = this.trace.order + 'Cy'; return 0 / 0; }
};
var finiteX = {
    trace: trace,
    valueOf: function () { this.trace.order = this.trace.order + 'Cx'; return 3; }
};
var throwingX = {
    trace: trace,
    valueOf: function () { this.trace.order = this.trace.order + 'Cx'; throw 41; }
};
var result = Math.atan2(y, finiteX);
if (trace.order !== 'CyCx') throw 'skipped finite x after NaN';
if (result === result) throw 'expected NaN with finite x';
trace.order = '';
var caught = 0;
try { Math.atan2(y, throwingX); } catch (xError) { caught = xError; }
if (caught !== 41) throw 'lost x exception after NaN';
if (trace.order !== 'CyCx') throw 'skipped throwing x after NaN';
result;
"#;

fn execute(label: &'static str, source: &'static str) -> Vec<Value> {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(move || {
            let catalog = runtime::cli::reference_array_cli_effective_catalog();
            let options = vm::CompileSourceFileOptions::new()
                .with_host_api_catalog(catalog.clone())
                .with_source_plugin(&JAVASCRIPT_ES5_PLUGIN);
            let compiled = vm::compile_source_with_flavor_and_options_with_capture_certification(
                source,
                javascript_es5_flavor(),
                options,
            )
            .expect("certified ES5 compilation");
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
                module
                    .install_from_catalog(&mut registry, &catalog)
                    .expect("exact catalog");
            }
            for name in [
                "abs", "acos", "asin", "atan", "atan2", "ceil", "copysign", "cos", "exp", "exp2",
                "floor", "is_finite", "is_infinite", "is_nan", "ln", "log10", "log2", "powf",
                "signum", "sin", "sqrt", "tan", "trunc",
            ] {
                registry
                    .allow_builtin(format!("math::{name}"))
                    .unwrap_or_else(|error| panic!("math::{name}: {error:?}"));
            }
            registry.allow_builtin("bytes::from_utf8").expect("UTF-8");
            registry.bind_vm_cached(&mut machine).expect("bind catalog");

            machine.set_fuel(FUEL);
            let before = machine.get_fuel();
            let status = machine.run();
            let after = machine.get_fuel();
            let jit = machine.jit_config().enabled;
            let aot = machine.aot_exec_count();
            let native = machine.jit_native_exec_count();
            let resources = machine.host_context().resource_count();
            eprintln!(
                "ATAN2_VM {label}: status={status:?} jit={jit} aot={aot} native={native} fuel={before:?}->{after:?} resources={resources}"
            );
            assert_eq!(status.expect("guest Script must complete"), VmStatus::Halted);
            assert_eq!((jit, aot, native), (false, 0, 0));
            assert_eq!(before, Some(FUEL));
            assert!(matches!(after, Some(left) if left < FUEL));
            assert!(machine.capture_certification_stats().is_some_and(|stats| stats.valid));
            assert!(resources <= 1, "more than one host resource: {resources}");
            let stack = machine.stack().to_vec();
            machine.reset_for_reuse().expect("reset");
            let reset_resources = machine.host_context().resource_count();
            eprintln!("ATAN2_RESET {label}: resources={reset_resources}");
            assert_eq!(reset_resources, 0);
            stack
        })
        .expect("interpreter thread")
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

fn float_payload(label: &str, value: &Value) -> f64 {
    let Value::Map(boxed) = value else {
        panic!("{label}: expected a boxed Number, got {value:?}");
    };
    assert_eq!(
        boxed.get(&Value::string("tag")),
        Some(&Value::Int(3)),
        "{label}"
    );
    let payload = boxed.get(&Value::string("number"));
    let Some(Value::Float(number)) = payload else {
        panic!("{label}: expected a Float Number payload, got {payload:?}");
    };
    *number
}

fn expect_number(label: &str, observed: f64, bits: Option<u64>) {
    match bits {
        Some(bits) => assert_eq!(
            observed.to_bits(),
            bits,
            "{label}: binary64 bits (observed={:#018x}, Micro={bits:#018x})",
            observed.to_bits()
        ),
        None => assert!(observed.is_nan(), "{label}: expected NaN, got {observed:?}"),
    }
}

fn expect_points(label: &'static str, source: &'static str, points: &[(&str, Option<u64>)]) {
    let stack = execute(label, source);
    assert_eq!(
        stack.len(),
        points.len(),
        "{label}: one observation per original call"
    );
    let mut observations = Vec::with_capacity(points.len());
    for (i, (value, &(point, bits))) in stack.iter().zip(points).enumerate() {
        let name = if i + 1 == points.len() {
            "completion".to_owned()
        } else {
            format!("point{i}")
        };
        let observed = float_payload(point, value);
        let actual = if observed.is_nan() {
            "NaN".to_owned()
        } else {
            format!("{:016x}", observed.to_bits())
        };
        eprintln!("ATAN2_POINT {label} {name} {point}: {actual}");
        observations.push((point, observed, bits));
    }
    for (point, observed, bits) in observations {
        expect_number(point, observed, bits);
    }
}

fn expect_completion(label: &'static str, source: &'static str, bits: Option<u64>) {
    let stack = execute(label, source);
    // The exception-capable Script route may leave a raw success marker.
    let completion = match stack.as_slice() {
        [value] | [Value::Bool(true), value] => value,
        _ => panic!("{label}: unexpected completion stack: {stack:?}"),
    };
    let observed = float_payload(label, completion);
    let actual = if observed.is_nan() {
        "NaN".to_owned()
    } else {
        format!("{:016x}", observed.to_bits())
    };
    eprintln!("ATAN2_COMPLETION {label}: {actual}");
    expect_number(label, observed, bits);
}

#[test]
fn p8_math_atan2_special_grid() {
    expect_points("special grid", SPECIAL_GRID, SPECIAL_GRID_BITS);
}

#[test]
fn p8_math_atan2_finite_and_missing() {
    expect_points(
        "finite and missing",
        FINITE_AND_MISSING,
        FINITE_AND_MISSING_BITS,
    );
}

#[test]
fn p8_math_atan2_call_shapes() {
    expect_completion(
        "direct, extracted and borrowed",
        CALL_SHAPES,
        Some(TWO_THREE),
    );
}

#[test]
fn p8_math_atan2_conversion_order() {
    expect_completion("conversion order", CONVERSION_ORDER, Some(TWO_THREE));
}

#[test]
fn p8_math_atan2_y_conversion_throws() {
    expect_completion("y conversion throws", ABRUPT_Y, Some(TWO_THREE));
}

#[test]
fn p8_math_atan2_nan_y_still_converts_x() {
    expect_completion("NaN y still converts x", NAN_Y, None);
}
