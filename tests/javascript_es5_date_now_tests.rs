//! Demand-gated `Date.now`, matched to pinned MicroQuickJS.
use pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_date_now_source;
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
    let mut machine = compile_javascript_es5_date_now_source(source)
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
fn date_now_one_call_compiles() {
    assert!(boolean("typeof Date.now === 'function';"));
}

#[test]
fn date_now_matches_pinned_static_shape() {
    assert!(boolean(
        "var a = Date.now(); var b = Date.now(1, 2, 3); var e = Date['now'](); typeof Date === 'function' && typeof Date.now === 'function' && Date.now.length === 0 && Date.now.name === 'now' && a > 1000000000000 && !(b < a) && !(e < a) && typeof Date(0) === 'object';"
    ));
}

#[test]
fn date_now_call_and_apply_ignore_extra_arguments() {
    assert!(boolean(
        "var a = Date.now.call(null); var b = Date.now.call(1, 2); var c = Date.now.apply({}, [1, 2]); !(b < a) && !(c < a);"
    ));
}

#[test]
fn shadowed_date_does_not_select_the_clock() {
    assert!(boolean(
        "var Date = function () { return 7; }; var f = function (Date) { return typeof Date.now; }; typeof Date.now === 'undefined' && f(function () { return 1; }) === 'undefined';"
    ));
}

#[test]
fn unused_date_now_is_not_required() {
    let unused = "var x = 1; x === 1;";
    compile_source_with_flavor_and_options(
        unused,
        javascript_es5_flavor(),
        javascript_es5_cli_compile_options(),
    )
    .expect("a program that never mentions Date.now compiles without the clock host");
    let refused = compile_source_with_flavor_and_options(
        "Date.now();",
        javascript_es5_flavor(),
        javascript_es5_cli_compile_options(),
    );
    let Err(error) = refused else {
        panic!("Date.now without the clock host must be refused");
    };
    let text = format!("{error:?}");
    assert!(
        text.contains("compat_date::now_ms") || text.contains("Date.now requires"),
        "{text}"
    );
}
