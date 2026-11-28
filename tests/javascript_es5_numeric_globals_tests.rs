//! Bare ES5 global reads only, independent of global-object properties.

use pd_vm_compat_frontends::compile_javascript_es5_source;
use vm::{Value, VmStatus};

// Named observations let the pinned MicroQuickJS oracle inspect the earlier
// values and the final Script completion without changing either Script.
const BARE_VALUES: &str = r#"var positive = Infinity; positive;
var notNumber = NaN; notNumber;
undefined;"#;

const BARE_TYPES: &str = r#"var infinityType = typeof Infinity === "number"; infinityType;
var nanType = typeof NaN === "number"; nanType;
typeof undefined === "undefined";"#;

const SHADOWING: &str = r#"function pInfinity(Infinity) { "use strict"; return Infinity; }
function pNaN(NaN) { "use strict"; return NaN; }
function pUndefined(undefined) { "use strict"; return undefined; }
function lInfinity() { "use strict"; var Infinity = 21; return Infinity; }
function lNaN() { "use strict"; var NaN = 22; return NaN; }
function lUndefined() { "use strict"; var undefined = 23; return undefined; }
var paramInfinity = pInfinity(11); paramInfinity;
var paramNaN = pNaN(12); paramNaN;
var paramUndefined = pUndefined(13); paramUndefined;
var localInfinity = lInfinity(); localInfinity;
var localNaN = lNaN(); localNaN;
var localUndefined = lUndefined(); localUndefined;
var positive = Infinity; positive;
var notNumber = NaN; notNumber;
undefined;"#;

fn observations(source: &'static str, count: usize) -> Vec<Value> {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(move || {
            let mut machine = compile_javascript_es5_source(source)
                .unwrap_or_else(|error| panic!("compile {source:?}: {error:?}"));
            assert!(!machine.jit_config().enabled);
            machine.set_fuel(10_000_000);
            assert_eq!(
                machine
                    .run()
                    .unwrap_or_else(|error| panic!("run {source:?}: {error:?}")),
                VmStatus::Halted
            );
            assert!(
                machine
                    .capture_certification_stats()
                    .is_some_and(|s| s.valid)
            );
            assert_eq!(machine.aot_exec_count(), 0);
            assert_eq!(machine.jit_native_exec_count(), 0);
            let values = machine.stack().to_vec();
            assert_eq!(values.len(), count, "observations for {source:?}");
            machine.reset_for_reuse().expect("reset");
            assert_eq!(machine.host_context().resource_count(), 0);
            values
        })
        .expect("start certified interpreter thread")
        .join()
        .unwrap_or_else(|failure| std::panic::resume_unwind(failure))
}

fn field<'a>(value: &'a Value, key: &str, label: &str) -> &'a Value {
    let Value::Map(map) = value else {
        panic!("{label}: expected boxed value, got {value:?}");
    };
    map.get(&Value::string(key))
        .unwrap_or_else(|| panic!("{label}: missing boxed field {key}"))
}

fn number(value: &Value, label: &str) -> f64 {
    assert_eq!(
        field(value, "tag", label),
        &Value::Int(3),
        "{label}: Number tag"
    );
    let Value::Float(number) = field(value, "number", label) else {
        panic!("{label}: expected a Float payload, got {value:?}");
    };
    *number
}

fn assert_bare_values(values: &[Value]) {
    assert_eq!(
        number(&values[0], "Infinity").to_bits(),
        0x7ff0_0000_0000_0000,
        "bare Infinity bits"
    );
    assert!(number(&values[1], "NaN").is_nan(), "bare NaN category");
    assert_eq!(
        field(&values[2], "tag", "undefined"),
        &Value::Int(0),
        "bare undefined tag"
    );
}

#[test]
fn bare_global_reads_preserve_values() {
    assert_bare_values(&observations(BARE_VALUES, 3));
}

#[test]
fn bare_global_typeof_reports_number_number_undefined() {
    let values = observations(BARE_TYPES, 3);
    for (value, label) in values.iter().zip(["Infinity", "NaN", "undefined"]) {
        assert_eq!(
            field(value, "tag", label),
            &Value::Int(2),
            "typeof {label} comparison tag"
        );
        assert_eq!(
            field(value, "flag", label),
            &Value::Bool(true),
            "typeof {label} comparison"
        );
    }
}

#[test]
fn function_parameters_and_local_vars_shadow_bare_globals() {
    let values = observations(SHADOWING, 9);
    let sentinels = [
        ("parameter Infinity", 11.0),
        ("parameter NaN", 12.0),
        ("parameter undefined", 13.0),
        ("local Infinity", 21.0),
        ("local NaN", 22.0),
        ("local undefined", 23.0),
    ];
    for (value, (label, expected)) in values.iter().zip(sentinels) {
        assert_eq!(number(value, label), expected, "{label}: shadow sentinel");
    }
    assert_bare_values(&values[sentinels.len()..]);
}
