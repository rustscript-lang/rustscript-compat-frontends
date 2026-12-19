//! Demand-gated `performance.now`, matched to pinned MicroQuickJS 6d4d7eb6.
use pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_performance_now_source;
use pd_vm_compat_frontends::javascript::performance_clock::extend_catalog;
use pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog;
use pd_vm_compat_frontends::{javascript_es5_cli_compile_options, javascript_es5_flavor};
use vm::{Value, VmStatus, compile_source_with_flavor_and_options};

fn field(value: &Value, name: &str) -> Value {
    let Value::Map(map) = value else {
        panic!("boxed value: {value:?}")
    };
    map.get(&Value::string(name))
        .unwrap_or_else(|| panic!("missing {name} in {value:?}"))
        .clone()
}

fn run(source: &str) -> Value {
    let mut machine = compile_javascript_es5_performance_now_source(source)
        .unwrap_or_else(|error| panic!("compile {source:?}: {error}"));
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().unwrap(), VmStatus::Halted);
    machine.stack().last().cloned().expect("result")
}

fn boolean(source: &str) -> bool {
    let value = run(source);
    assert_eq!(field(&value, "tag"), Value::Int(2), "{source} => {value:?}");
    match field(&value, "flag") {
        Value::Bool(flag) => flag,
        other => panic!("boolean flag: {other:?}"),
    }
}

#[test]
fn performance_now_matches_pinned_shape_and_stays_monotonic() {
    assert!(boolean(
        "var a = performance.now(); var b = performance.now(); typeof performance === 'object' && typeof performance.now === 'function' && performance.now.length === 0 && performance.now.name === 'now' && typeof a === 'number' && a >= 0 && !(b < a);"
    ));
}

#[test]
fn performance_now_ignores_extra_arguments() {
    assert!(boolean(
        "var a = performance.now(1, 2, {}); typeof a === 'number' && a >= 0 && a === a;"
    ));
}

#[test]
fn performance_now_call_and_apply_ignore_receiver_and_arguments() {
    assert!(boolean(
        "var a = performance.now.call(null); var b = performance.now.call(1, 2); var c = performance.now.apply({}, [1, 2]); typeof a === 'number' && a >= 0 && !(b < a) && !(c < a);"
    ));
}

#[test]
fn shadowed_performance_does_not_select_the_clock() {
    assert!(boolean(
        "function f() { var performance = { now: function () { return -1; } }; return performance.now(); } f() === -1;"
    ));
}

#[test]
fn unused_performance_pays_nothing_and_the_clock_is_demand_gated() {
    let unused = "var x = 1; x === 1;";
    compile_source_with_flavor_and_options(
        unused,
        javascript_es5_flavor(),
        javascript_es5_cli_compile_options(),
    )
    .expect("a program that never mentions performance compiles without the clock host");
    let shadowed = "function f() { var performance = 1; return performance; } f() === 1;";
    compile_source_with_flavor_and_options(
        shadowed,
        javascript_es5_flavor(),
        javascript_es5_cli_compile_options(),
    )
    .expect("a shadowed performance binding must not demand the clock host");
    let refused = compile_source_with_flavor_and_options(
        "performance.now();",
        javascript_es5_flavor(),
        javascript_es5_cli_compile_options(),
    );
    let Err(error) = refused else {
        panic!("performance.now without the clock host must be refused");
    };
    let text = format!("{error:?}");
    assert!(
        text.contains("compat_performance::now_ms") || text.contains("performance.now requires"),
        "{text}"
    );

    let base = reference_array_cli_effective_catalog();
    assert!(base.functions_named("compat_performance::now_ms").is_empty());
    let extended = extend_catalog(&base);
    assert_eq!(
        extended.functions_named("compat_performance::now_ms").len(),
        1
    );
    assert_eq!(extended.functions().len(), base.functions().len() + 1);
}
