//! Fixed-point differential for the bare global `parseFloat` (code 531).
//!
//! Expected results come from MicroQuickJS 6d4d7eb6b99011d5aab6e88a9b99e8fd4d86c6e9.
//! Excluded divergences: incomplete exponents (`1e`, `1e+`) and leading NBSP
//! (`\u00a012.5`) give NaN in Micro, but 1, 1 and 12.5 respectively in Compat.
//! Borrowing onto an ordinary object is also outside the shared call domain.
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
    ("parseFloat()", Nan),
    ("parseFloat(void 0)", Nan),
    ("parseFloat(null)", Nan),
    ("parseFloat(false)", Nan),
    ("parseFloat(-0)", Bits(0x0000_0000_0000_0000)),
    ("parseFloat(5e-324)", Bits(0x0000_0000_0000_0001)),
    ("parseFloat(1/0)", Bits(0x7ff0_0000_0000_0000)),
    ("parseFloat(-1/0)", Bits(0xfff0_0000_0000_0000)),
    ("parseFloat(0/0)", Nan),
    ("parseFloat('')", Nan),
    (r"parseFloat(' \t\r\n\v\f')", Nan),
    ("parseFloat('12.5tail')", Bits(0x4029_0000_0000_0000)),
    ("parseFloat(' -.5x')", Bits(0xbfe0_0000_0000_0000)),
    ("parseFloat('+.5')", Bits(0x3fe0_0000_0000_0000)),
    ("parseFloat('.')", Nan),
    ("parseFloat('1e-2kg')", Bits(0x3f84_7ae1_47ae_147b)),
    ("parseFloat('0x10')", Bits(0x0000_0000_0000_0000)),
    ("parseFloat('-0x10')", Bits(0x8000_0000_0000_0000)),
    ("parseFloat('0b10')", Bits(0x0000_0000_0000_0000)),
    ("parseFloat('+Infinitytail')", Bits(0x7ff0_0000_0000_0000)),
    ("parseFloat('-Infinitytail')", Bits(0xfff0_0000_0000_0000)),
    ("parseFloat('infinity')", Nan),
    ("parseFloat('-0')", Bits(0x8000_0000_0000_0000)),
    ("parseFloat('-1e-999')", Bits(0x8000_0000_0000_0000)),
    ("parseFloat('1e309')", Bits(0x7ff0_0000_0000_0000)),
    ("parseFloat('5e-324')", Bits(0x0000_0000_0000_0001)),
    (
        "parseFloat('2.2250738585072014e-308')",
        Bits(0x0010_0000_0000_0000),
    ),
    (
        "parseFloat('9007199254740993')",
        Bits(0x4340_0000_0000_0000),
    ),
    ("parseFloat('12_34')", Bits(0x4028_0000_0000_0000)),
];

const EXTRACTED: &str = r#"
var parse = parseFloat;
if (parse.length !== 1) throw 'length';
parse(' -.5x');
"#;

const COERCION: &str = r#"
var tail = {
    conversions: 0,
    toString: function () { 'use strict'; this.conversions = this.conversions + 1; return '99'; },
    valueOf: function () { 'use strict'; this.conversions = this.conversions + 1; return 99; }
};
var first = {
    trace: 0,
    toString: function () {
        'use strict';
        if (this.trace !== 12) throw 'arguments before toString';
        this.trace = 123;
        return {};
    },
    valueOf: function () {
        'use strict';
        if (this.trace !== 123) throw 'toString before valueOf';
        this.trace = 1234;
        return '-2.5tail';
    }
};
var parsed = parseFloat((first.trace = 1, first), (first.trace = first.trace * 10 + 2, tail));
if (first.trace !== 1234) throw 'conversion trace';
if (tail.conversions !== 0) throw 'extra argument converted';
var preferred = {
    conversions: 0,
    toString: function () { return '6.5tail'; },
    valueOf: function () { 'use strict'; this.conversions = this.conversions + 1; return 99; }
};
if (parseFloat(preferred) !== 6.5) throw 'toString result';
if (preferred.conversions !== 0) throw 'unnecessary fallback';
parsed;
"#;

const ABRUPT: &str = r#"
var marker = {};
var bad = { trace: 0, marker: marker,
            toString: function () { 'use strict'; this.trace = this.trace * 10 + 3; throw this.marker; },
            valueOf: function () { 'use strict'; this.trace = this.trace * 10 + 4; return 10; } };
var observedConversion = false;
try { parseFloat((bad.trace = 1, bad), (bad.trace = bad.trace * 10 + 2, 0)); }
catch (conversionError) { observedConversion = conversionError === marker; }
if (!observedConversion) throw 'conversion exception identity';
if (bad.trace !== 123) throw 'conversion exception trace';
bad.trace = 0;
function failArgument(arg) { arg.trace = 4; throw arg.marker; }
var observedArgument = false;
try { parseFloat(failArgument(bad), (bad.trace = bad.trace * 10 + 2, bad)); }
catch (argumentError) { observedArgument = argumentError === marker; }
if (!observedArgument) throw 'argument exception identity';
if (bad.trace !== 4) throw 'argument exception trace';
var observedType = false;
try { parseFloat({ toString: function () { return {}; }, valueOf: function () { return {}; } }); }
catch (typeError) { observedType = typeError.name === 'TypeError'; }
if (!observedType) throw 'non-primitive conversion';
parseFloat('3.25');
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
fn micro_parse_float_direct_fixed_points() {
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
fn micro_parse_float_extracted_length_and_call() {
    check_completion(EXTRACTED, Bits(0xbfe0_0000_0000_0000));
}

#[test]
fn micro_parse_float_string_hint_and_extra_argument() {
    check_completion(COERCION, Bits(0xc004_0000_0000_0000));
}

#[test]
fn micro_parse_float_abrupt_completion() {
    check_completion(ABRUPT, Bits(0x400a_0000_0000_0000));
}
