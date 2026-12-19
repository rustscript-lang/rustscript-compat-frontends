//! The optional globalThis intrinsic on the certified ES5 Compat VM.
use pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source;
use vm::{Value, Vm, VmStatus};

fn execute(source: &str) -> Value {
    let mut machine: Vm = compile_javascript_es5_source(source)
        .unwrap_or_else(|error| panic!("source must compile: {source}\n{error:?}"));
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..vm::JitConfig::default()
    });
    machine.set_fuel(10_000_000);
    let status = machine
        .run()
        .unwrap_or_else(|error| panic!("guest execution: {error:?}; stack={:?}", machine.stack()));
    assert_eq!(status, VmStatus::Halted);
    machine.stack().last().expect("completion value").clone()
}

fn assert_guest_bool(source: &str, expected: bool) {
    let result = execute(source);
    let Value::Map(fields) = result else {
        panic!("boxed Boolean result: {result:?}");
    };
    assert_eq!(
        fields.get(&Value::string("tag")),
        Some(&Value::Int(2)),
        "{source}"
    );
    assert_eq!(
        fields.get(&Value::string("flag")),
        Some(&Value::Bool(expected)),
        "{source}"
    );
}

#[test]
fn globalthis_bootstrap_is_demand_gated() {
    let machine: Vm = compile_javascript_es5_source("Object;").expect("source must compile");
    assert!(
        !machine
            .program()
            .constants
            .contains(&Value::string("globalThis"))
    );
}

#[test]
fn globalthis_with_numeric_globals_halts_without_host_assertion() {
    assert_guest_bool(
        "var saved=globalThis;var a=parseInt===7;var b=parseFloat===7;var c=isNaN===7;var d=isFinite===7;saved.parseInt=7;a===false&&b===false&&c===false&&d===false&&saved.parseInt===7",
        true,
    );
}

#[test]
fn nested_globalthis_property_write_updates_script_binding() {
    assert_guest_bool(
        "var marker=11;function f(){var saved=globalThis;saved.marker=13;}f();marker===13",
        true,
    );
}

#[test]
fn nested_globalthis_property_write_avoids_same_named_local_binding() {
    assert_guest_bool(
        "var marker=11;function f(){var marker=5;var saved=globalThis;saved.marker=13;return marker;}var r=f();r===5&&marker===13",
        true,
    );
}

#[test]
fn globalthis_binding_is_self_identical_and_available_in_nested_functions() {
    assert_guest_bool(
        "var saved=globalThis; var nested=(function(){return globalThis;})(); typeof globalThis==='object' && typeof this==='object' && this===null && this!==globalThis && globalThis===saved && saved.globalThis===saved && nested===saved",
        true,
    );
}

#[test]
fn globalthis_property_is_enumerable_assignable_and_deletable() {
    assert_guest_bool(
        "var saved=globalThis; var own=saved.hasOwnProperty('globalThis'); var listed=Object.keys(saved).indexOf('globalThis')>=0; var self=saved.globalThis===saved; saved.globalThis=5; var linked=typeof globalThis==='number' && globalThis===5 && saved.globalThis===5; saved.globalThis=saved; var restored=globalThis===saved && saved.globalThis===saved; saved.probe=41; var wrote=saved.probe===41; var removed=delete saved.globalThis; var detached=!saved.hasOwnProperty('globalThis') && Object.keys(saved).indexOf('globalThis')<0 && typeof globalThis==='object' && globalThis===saved; saved.globalThis=5; var decoupled=typeof globalThis==='object' && globalThis===saved && saved.globalThis===5; own && listed && self && linked && restored && wrote && removed && detached && decoupled",
        true,
    );
}

#[test]
fn globalthis_reflects_and_updates_script_var_and_function_properties() {
    assert_guest_bool(
        "var marker=11; function published(){return 29;} var saved=globalThis; var exposed=saved.marker===11 && saved.published===published; saved.marker=13; var var_updated=marker===13; var marker_deleted=delete saved.marker; saved.marker=17; var detached=marker===13 && saved.marker===17; saved.published=31; exposed && var_updated && marker_deleted && detached && published===31",
        true,
    );
}

#[test]
fn globalthis_resolves_in_functions_and_respects_shadowing_and_strictness() {
    assert_guest_bool(
        "function nested(){return typeof globalThis==='object' && globalThis!==null;} function parameter(globalThis){return typeof globalThis==='number';} function local(){var globalThis=17;return globalThis===17;} function strictWrite(){'use strict';var alias=globalThis;alias.strictProbe=23;var propertyWrite=alias.strictProbe===23;globalThis=19;return propertyWrite && globalThis===19;} typeof globalThis==='object' && nested() && parameter(5) && local() && strictWrite()",
        true,
    );
}

#[test]
fn globalthis_var_redeclaration_initializes_from_the_existing_intrinsic() {
    assert_guest_bool(
        "var saved=globalThis; var globalThis=5; typeof globalThis==='number' && globalThis===5 && saved.globalThis===5",
        true,
    );
}