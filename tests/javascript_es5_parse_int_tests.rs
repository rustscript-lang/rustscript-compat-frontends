//! Fixed-point differential for the bare global `parseInt` (code 530).
//!
//! The expected values were observed by running the same Scripts in
//! MicroQuickJS 6d4d7eb6b99011d5aab6e88a9b99e8fd4d86c6e9 via indirect eval.
//! Excluded scanner divergences (Micro / Compat): leading NBSP before `12`
//! gives NaN / 12; `('9', 2)` gives 9 / NaN; `('z', 36)` and `('Z', 36)`
//! give NaN / 35. Borrowing onto a foreign object is outside the shared domain:
//! Micro converts both arguments; Compat raises TypeError before either conversion.
use pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source;
use pd_vm_compat_frontends::runtime::array::owned_array_runtime_stats;
use std::task::{Context, Poll, Waker};
use vm::{Value, Vm, VmStatus};

#[derive(Debug, PartialEq, Eq)]
enum Expected {
    Nan,
    Bits(u64),
}
use Expected::{Bits, Nan};

const POINTS: &[(&str, Expected)] = &[
    ("parseInt()", Nan),
    ("parseInt(void 0)", Nan),
    ("parseInt(null)", Nan),
    ("parseInt(false)", Nan),
    ("parseInt(-0)", Bits(0x0000_0000_0000_0000)),
    ("parseInt(1/0)", Nan),
    ("parseInt(-1/0)", Nan),
    ("parseInt(1e21)", Bits(0x3ff0_0000_0000_0000)),
    ("parseInt(0.0000001)", Bits(0x3ff0_0000_0000_0000)),
    ("parseInt(-12.75)", Bits(0xc028_0000_0000_0000)),
    ("parseInt('010')", Bits(0x4024_0000_0000_0000)),
    ("parseInt('0x10')", Bits(0x4030_0000_0000_0000)),
    ("parseInt('-0x10')", Bits(0xc030_0000_0000_0000)),
    ("parseInt('0b10')", Bits(0x0000_0000_0000_0000)),
    ("parseInt('0o10')", Bits(0x0000_0000_0000_0000)),
    ("parseInt('0x')", Nan),
    ("parseInt('-0')", Bits(0x8000_0000_0000_0000)),
    ("parseInt('  +42tail')", Bits(0x4045_0000_0000_0000)),
    ("parseInt('12.5')", Bits(0x4028_0000_0000_0000)),
    (r"parseInt('\t12')", Bits(0x4028_0000_0000_0000)),
    ("parseInt('')", Nan),
    ("parseInt('0x10', 0)", Bits(0x4030_0000_0000_0000)),
    ("parseInt('0x10', 10)", Bits(0x0000_0000_0000_0000)),
    ("parseInt('0x10', 16)", Bits(0x4030_0000_0000_0000)),
    ("parseInt('-0x10', 10)", Bits(0x8000_0000_0000_0000)),
    ("parseInt('11', 2)", Bits(0x4008_0000_0000_0000)),
    ("parseInt('10', 1)", Nan),
    ("parseInt('10', 37)", Nan),
    ("parseInt('11', 2.9)", Bits(0x4008_0000_0000_0000)),
    ("parseInt('11', '2')", Bits(0x4008_0000_0000_0000)),
    ("parseInt('11', 4294967298)", Bits(0x4008_0000_0000_0000)),
    ("parseInt('11', -4294967294)", Bits(0x4008_0000_0000_0000)),
    ("parseInt('10', 0/0)", Bits(0x4024_0000_0000_0000)),
    ("parseInt('10', 1/0)", Bits(0x4024_0000_0000_0000)),
    (
        "parseInt('9007199254740993', 10)",
        Bits(0x4340_0000_0000_0000),
    ),
    (
        "parseInt('9007199254740995', 10)",
        Bits(0x4340_0000_0000_0002),
    ),
    (
        "parseInt('-9007199254740993', 10)",
        Bits(0xc340_0000_0000_0000),
    ),
    (
        "parseInt('20000000000001', 16)",
        Bits(0x4340_0000_0000_0000),
    ),
    ("parseInt('9 ', 2)", Nan),
    ("parseInt(' z', 36)", Bits(0x4041_8000_0000_0000)),
    ("parseInt('1Z', 36)", Bits(0x4051_c000_0000_0000)),
];

const EXTRACTED: &str = r#"
var parse = parseInt;
if (parse.length !== 2) throw 'length';
parse('  +1ftail', 16);
"#;

const COERCION: &str = r#"
var state = { trace: 0 };
var first = {
    state: state,
    toString: function () {
        'use strict';
        if (this.state.trace !== 123) throw 'argument expressions before conversion';
        this.state.trace = 1234;
        return {};
    },
    valueOf: function () {
        'use strict';
        if (this.state.trace !== 1234) throw 'first argument String hint';
        this.state.trace = 12345;
        return '101tail';
    }
};
var radix = {
    state: state,
    valueOf: function () {
        'use strict';
        if (this.state.trace !== 12345) throw 'first argument converts before radix';
        this.state.trace = 123456;
        return {};
    },
    toString: function () {
        'use strict';
        if (this.state.trace !== 123456) throw 'radix Number hint';
        this.state.trace = 1234567;
        return '2';
    }
};
var tail = {
    conversions: 0,
    valueOf: function () { 'use strict'; this.conversions = this.conversions + 1; return 10; },
    toString: function () { 'use strict'; this.conversions = this.conversions + 1; return '10'; }
};
var parsed = parseInt((state.trace = 1, first),
                      (state.trace = state.trace * 10 + 2, radix),
                      (state.trace = state.trace * 10 + 3, tail));
if (state.trace !== 1234567) throw 'full conversion trace';
if (tail.conversions !== 0) throw 'third argument converted';
parsed;
"#;

const ABRUPT: &str = r#"
var marker = {};
var state = { trace: 0, marker: marker };
var first = {
    state: state,
    toString: function () {
        'use strict';
        this.state.trace = this.state.trace * 10 + 3;
        throw this.state.marker;
    },
    valueOf: function () { 'use strict'; this.state.trace = this.state.trace * 10 + 4; return 9; }
};
var radix = {
    state: state,
    valueOf: function () {
        'use strict';
        this.state.trace = this.state.trace * 10 + 5;
        throw this.state.marker;
    },
    toString: function () { 'use strict'; this.state.trace = this.state.trace * 10 + 6; return '2'; }
};
var observedFirst = false;
try { parseInt((state.trace = 1, first), (state.trace = state.trace * 10 + 2, radix)); }
catch (firstError) { observedFirst = firstError === marker; }
if (!observedFirst) throw 'first conversion exception identity';
if (state.trace !== 123) throw 'first conversion exception trace';
var readable = {
    state: state,
    toString: function () { 'use strict'; this.state.trace = this.state.trace * 10 + 3; return 'bad'; }
};
var observedRadix = false;
try { parseInt((state.trace = 1, readable), (state.trace = state.trace * 10 + 2, radix)); }
catch (radixError) { observedRadix = radixError === marker; }
if (!observedRadix) throw 'radix conversion exception identity';
if (state.trace !== 1235) throw 'radix conversion exception trace';
function failArgument(s) { s.trace = 7; throw s.marker; }
var observedArgument = false;
try { parseInt(failArgument(state), (state.trace = state.trace * 10 + 2, radix)); }
catch (argumentError) { observedArgument = argumentError === marker; }
if (!observedArgument) throw 'argument expression exception identity';
if (state.trace !== 7) throw 'argument expression exception trace';
parseInt('10', 2);
"#;

fn run(source: &str) -> Vm {
    let mut machine = compile_javascript_es5_source(source).unwrap_or_else(|error| {
        panic!("certified ES5 compilation failed for {source:?}: {error:?}")
    });
    assert!(machine.capture_certification_stats().unwrap().valid);
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(50_000_000);
    let status = machine.run();
    eprintln!(
        "status={status:?} fuel={:?} jit={} native={} aot={}",
        machine.get_fuel(),
        machine.jit_config().enabled,
        machine.jit_native_exec_count(),
        machine.aot_exec_count()
    );
    assert_eq!(status.unwrap(), VmStatus::Halted, "source={source}");
    assert!(!machine.jit_config().enabled);
    assert_eq!(machine.aot_exec_count(), 0);
    assert_eq!(machine.jit_native_exec_count(), 0);
    machine
}

fn reset(mut machine: Vm) {
    assert!(owned_array_runtime_stats(&mut machine).is_some());
    machine.reset_for_reuse().unwrap();
    if machine.scope_reset_pending() {
        let mut context = Context::from_waker(Waker::noop());
        assert!(matches!(
            machine.poll_reset_for_reuse(&mut context),
            Poll::Ready(Ok(()))
        ));
    }
    assert!(!machine.scope_reset_pending());
    assert_eq!(machine.host_context().resource_count(), 0);
    assert!(!machine.capture_certification_stats().unwrap().valid);
    assert!(owned_array_runtime_stats(&mut machine).is_none());
    eprintln!("reset resources=0 owned_array_runtime=absent capture_certification=invalidated");
}

fn number(value: &Value, label: &str) -> Expected {
    let Value::Map(fields) = value else {
        panic!("{label}: expected boxed Number, got {value:?}");
    };
    assert_eq!(
        fields.get(&Value::string("tag")),
        Some(&Value::Int(3)),
        "{label}: Number tag"
    );
    let Some(Value::Float(number)) = fields.get(&Value::string("number")) else {
        panic!("{label}: expected Float payload in {value:?}");
    };
    if number.is_nan() {
        Nan
    } else {
        Bits(number.to_bits())
    }
}

fn check_completion(source: &str, expected: Expected) {
    let machine = run(source);
    let value = match machine.stack() {
        [value] | [Value::Bool(true), value] => value,
        stack => panic!("expected one guest completion, got {stack:?}"),
    };
    let actual = number(value, source);
    eprintln!("completion: actual={actual:#018x?} micro={expected:#018x?}");
    assert_eq!(actual, expected, "guest completion: {source}");
    reset(machine);
}

#[test]
fn micro_parse_int_direct_fixed_points() {
    use std::fmt::Write;
    let mut source = String::new();
    for (i, (expression, _)) in POINTS.iter().enumerate() {
        if i + 1 == POINTS.len() {
            writeln!(source, "{expression};").unwrap();
        } else {
            writeln!(source, "var point{i} = {expression}; point{i};").unwrap();
        }
    }
    let machine = run(&source);
    assert_eq!(machine.stack().len(), POINTS.len(), "one result per point");
    for (value, (expression, expected)) in machine.stack().iter().zip(POINTS) {
        let actual = number(value, expression);
        eprintln!("{expression}: actual={actual:#018x?} micro={expected:#018x?}");
        assert_eq!(&actual, expected, "{expression}: fixed MicroQuickJS result");
    }
    reset(machine);
}

#[test]
fn micro_parse_int_extracted_length_and_call() {
    check_completion(EXTRACTED, Bits(0x403f_0000_0000_0000));
}

#[test]
fn micro_parse_int_argument_and_conversion_order() {
    check_completion(COERCION, Bits(0x4014_0000_0000_0000));
}

#[test]
fn micro_parse_int_abrupt_completion() {
    check_completion(ABRUPT, Bits(0x4000_0000_0000_0000));
}
