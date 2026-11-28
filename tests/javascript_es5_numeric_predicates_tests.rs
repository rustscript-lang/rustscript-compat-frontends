//! Fixed MicroQuickJS classification and conversion witnesses for the ES5 globals.
use std::fmt::Write;

use pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source;
use vm::{Value, VmStatus};

const FUEL: u64 = 10_000_000;

#[derive(Clone, Copy)]
enum Predicate {
    IsNaN,
    IsFinite,
}

impl Predicate {
    fn name(self) -> &'static str {
        match self {
            Self::IsNaN => "isNaN",
            Self::IsFinite => "isFinite",
        }
    }

    fn expected(self, is_nan: bool, is_finite: bool) -> bool {
        match self {
            Self::IsNaN => is_nan,
            Self::IsFinite => is_finite,
        }
    }
}

// Literal pairs from MicroQuickJS 6d4d7eb6, not exact ToNumber values.
// Probed separately and excluded: Micro classifies '0b10', '0o10', '+0x10'
// and '-0x10' as finite, while Compat classifies them as NaN. For an input
// padded with NBSP ("\u00a0 2 \u00a0"), Micro reports NaN and Compat finite.
const CLASSIFICATIONS: &[(&str, bool, bool)] = &[
    ("", true, false), // Missing actual.
    ("undefined", true, false),
    ("null", false, true),
    ("false", false, true),
    ("true", false, true),
    ("0", false, true),
    ("-0", false, true),
    ("42", false, true),
    ("5e-324", false, true),
    ("1.7976931348623157e308", false, true),
    ("NaN", true, false),
    ("Infinity", false, false),
    ("-Infinity", false, false),
    ("''", false, true),
    (r"' \t\n\r '", false, true),
    ("'12'", false, true),
    ("'1e309'", false, false),
    ("'Infinity'", false, false),
    ("'-Infinity'", false, false),
    ("'NaN'", true, false),
    ("'12x'", true, false),
    ("'0x10'", false, true),
];

// The pin is supplied only for differential runs. Normal Cargo tests use the
// fixed expectations, without requiring an installed reference executable.
fn check_pinned_micro(source: &str, expected: &[bool], labels: &[String]) {
    let Some(binary) = std::env::var_os("ES5_NUMERIC_PREDICATES_MQJS") else {
        return;
    };
    let mut observer = format!(
        "var completion = (1,eval)({});\n",
        serde_json::to_string(source).unwrap()
    );
    for index in 0..expected.len() - 1 {
        writeln!(observer, "print(typeof point{index}, point{index});").unwrap();
    }
    observer.push_str("print(typeof completion, completion);");
    let output = std::process::Command::new("timeout")
        .args(["15"])
        .arg(binary)
        .args(["-e", &observer])
        .output()
        .expect("run pinned MicroQuickJS");
    let stdout = String::from_utf8(output.stdout).expect("MicroQuickJS UTF-8 output");
    eprintln!(
        "MICRO rc={:?} source={source:?} stdout={stdout:?} stderr={:?}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success() && output.stderr.is_empty());
    let rows: Vec<_> = stdout.lines().collect();
    assert_eq!(rows.len(), expected.len());
    for ((row, &flag), label) in rows.iter().zip(expected).zip(labels) {
        assert_eq!(*row, format!("boolean {flag}"), "MicroQuickJS {label}");
    }
}

fn observe(source: String, labels: Vec<String>, expected: Vec<bool>) {
    assert_eq!(labels.len(), expected.len());
    check_pinned_micro(&source, &expected, &labels);
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(move || {
            let mut machine = compile_javascript_es5_source(&source)
                .unwrap_or_else(|error| panic!("compile failed: {error:?}\n{source}"));
            assert!(!machine.jit_config().enabled);
            machine.set_fuel(FUEL);
            let status = machine.run();
            eprintln!(
                "COMPAT status={status:?} fuel={:?} aot={} native={} stack={:?}",
                machine.get_fuel(),
                machine.aot_exec_count(),
                machine.jit_native_exec_count(),
                machine.stack()
            );
            assert_eq!(status.unwrap(), VmStatus::Halted, "{source}");
            assert!(machine.get_fuel().is_some_and(|left| left <= FUEL));
            assert_eq!(
                (machine.aot_exec_count(), machine.jit_native_exec_count()),
                (0, 0)
            );
            assert!(
                machine
                    .capture_certification_stats()
                    .is_some_and(|stats| stats.valid)
            );
            // Pending-channel scripts can emit a raw success marker before
            // their one completion. It is not the guest Boolean under test.
            let values = match (expected.len(), machine.stack()) {
                (1, [Value::Bool(true), completion]) => std::slice::from_ref(completion),
                (_, values) => values,
            };
            assert_eq!(values.len(), expected.len(), "{source}");
            let actual: Vec<_> = values
                .iter()
                .zip(&labels)
                .map(|(value, label)| {
                    let Value::Map(boxed) = value else {
                        panic!("{label}: expected boxed Boolean, got {value:?}")
                    };
                    assert_eq!(
                        boxed.get(&Value::string("tag")),
                        Some(&Value::Int(2)),
                        "{label}: Boolean tag"
                    );
                    let Some(Value::Bool(flag)) = boxed.get(&Value::string("flag")) else {
                        panic!("{label}: expected Boolean flag, got {boxed:?}")
                    };
                    *flag
                })
                .collect();
            machine.reset_for_reuse().expect("reset VM");
            if machine.scope_reset_pending() {
                let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
                assert!(matches!(
                    machine.poll_reset_for_reuse(&mut cx),
                    std::task::Poll::Ready(Ok(()))
                ));
            }
            assert!(!machine.scope_reset_pending());
            assert_eq!(machine.host_context().resource_count(), 0);
            eprintln!("COMPAT reset resources=0");
            for ((flag, want), label) in actual.into_iter().zip(expected).zip(labels) {
                assert_eq!(flag, want, "{label}: boxed Boolean flag");
            }
        })
        .expect("test thread")
        .join()
        .expect("interpreter witness");
}

fn classifications(predicate: Predicate, points: &[(&str, bool, bool)]) {
    let name = predicate.name();
    let mut source = String::new();
    let mut labels = Vec::new();
    let mut expected = Vec::new();
    for (index, &(input, nan, finite)) in points.iter().enumerate() {
        let call = format!("{name}({input})");
        if index + 1 == points.len() {
            writeln!(source, "{call};").unwrap();
        } else {
            writeln!(source, "var point{index} = {call}; point{index};").unwrap();
        }
        labels.push(call);
        expected.push(predicate.expected(nan, finite));
    }
    observe(source, labels, expected);
}

#[test]
fn is_nan_classifies_first_actual() {
    classifications(Predicate::IsNaN, CLASSIFICATIONS);
}

#[test]
fn is_finite_classifies_first_actual() {
    classifications(Predicate::IsFinite, CLASSIFICATIONS);
}

fn call_contract(predicate: Predicate) {
    let name = predicate.name();
    let finite = predicate.expected(false, true);
    let fallback = match predicate {
        Predicate::IsNaN => "'12x'",
        Predicate::IsFinite => "'1e309'",
    };
    let result = predicate.expected(true, false);
    let source = format!(
        r#"
'use strict';
var f = {name};
if (f.length !== 1) throw 'length';
if (f('12') !== {finite}) throw 'extracted call';
function forbidden() {{ this.calls += 1; return 42; }}
var receiver = {{ test: f, calls: 0, valueOf: forbidden, toString: forbidden }};
var tail = {{ calls: 0, valueOf: forbidden, toString: forbidden }};
var trace = {{ n: 0 }};
var first = {{
    trace: trace,
    valueOf: function() {{ this.trace.n = this.trace.n * 10 + 3; return {{}}; }},
    toString: function() {{ this.trace.n = this.trace.n * 10 + 4; return {fallback}; }}
}};
var result = receiver.test((trace.n = trace.n * 10 + 1, first), (trace.n = trace.n * 10 + 2, tail));
if (trace.n !== 1234) throw 'expression or conversion order';
if (receiver.calls !== 0) throw 'receiver conversion';
if (tail.calls !== 0) throw 'tail conversion';
result;
"#
    );
    observe(
        source,
        vec![format!("{name} borrowed fallback")],
        vec![result],
    );
}

#[test]
fn is_nan_extracted_and_borrowed_conversion() {
    call_contract(Predicate::IsNaN);
}

#[test]
fn is_finite_extracted_and_borrowed_conversion() {
    call_contract(Predicate::IsFinite);
}

fn abrupt_contract(predicate: Predicate) {
    let name = predicate.name();
    let result = predicate.expected(false, true);
    let source = format!(
        r#"
'use strict';
var marker = {{}};
var trace = {{ n: 0 }};
function throwActual(t, marker) {{ t.n = t.n * 10 + 1; throw marker; }}
var expressionCaught = false;
try {{ {name}(throwActual(trace, marker), trace.n = trace.n * 10 + 2); }}
catch (expressionError) {{ expressionCaught = expressionError === marker; }}
if (expressionCaught !== true) throw 'actual expression exception identity';
if (trace.n !== 1) throw 'tail expression after actual expression throw';

trace.n = 0;
var first = {{
    trace: trace, marker: marker,
    valueOf: function() {{ this.trace.n = this.trace.n * 10 + 3; throw this.marker; }},
    toString: function() {{ this.trace.n = this.trace.n * 10 + 4; return '12'; }}
}};
var tail = {{ trace: trace, valueOf: function() {{ this.trace.n = this.trace.n * 10 + 5; return 0; }} }};
var conversionCaught = false;
try {{ {name}((trace.n = trace.n * 10 + 1, first), (trace.n = trace.n * 10 + 2, tail)); }}
catch (conversionError) {{ conversionCaught = conversionError === marker; }}
if (conversionCaught !== true) throw 'conversion exception identity';
if (trace.n !== 123) throw 'conversion throw order';

trace.n = 0;
var neither = {{
    trace: trace,
    valueOf: function() {{ this.trace.n = this.trace.n * 10 + 1; return {{}}; }},
    toString: function() {{ this.trace.n = this.trace.n * 10 + 2; return {{}}; }}
}};
var typeErrorCaught = false;
try {{ {name}(neither); }}
catch (typeError) {{ typeErrorCaught = typeError.name === 'TypeError'; }}
if (typeErrorCaught !== true) throw 'two non-primitive results must throw TypeError';
if (trace.n !== 12) throw 'two non-primitive results must try both hooks';

trace.n = 0;
var primitive = {{
    trace: trace, marker: marker,
    valueOf: function() {{ this.trace.n = this.trace.n * 10 + 1; return '12'; }},
    toString: function() {{ this.trace.n = this.trace.n * 10 + 2; throw this.marker; }}
}};
var result = {name}(primitive);
if (trace.n !== 1) throw 'primitive valueOf must skip toString';
result;
"#
    );
    observe(
        source,
        vec![format!("{name} primitive valueOf")],
        vec![result],
    );
}

#[test]
fn is_nan_propagates_conversion_and_expression_errors() {
    abrupt_contract(Predicate::IsNaN);
}

#[test]
fn is_finite_propagates_conversion_and_expression_errors() {
    abrupt_contract(Predicate::IsFinite);
}
