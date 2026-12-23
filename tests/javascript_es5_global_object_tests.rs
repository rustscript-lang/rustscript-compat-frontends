//! First slice of a first-class globalThis: reads, enumeration, binding writes.
use pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source;
use vm::{Value, Vm, VmStatus};

fn parse(source: &str) -> Result<vm::FrontendIr, vm::ParseError> {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    let context = vm::SourceFrontendContext {
        source_id: 0,
        original_path: None,
        phase: vm::compiler::ParsePhase::Standalone,
        host_api_catalog: Some(&catalog),
        imports: &[],
    };
    vm::SourcePlugin::parse_source(
        &pd_vm_compat_frontends::JAVASCRIPT_ES5_PLUGIN,
        source,
        &context,
    )
}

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
    assert_eq!(status, VmStatus::Halted, "{source}");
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
        "{source} => {fields:?}"
    );
    assert_eq!(
        fields.get(&Value::string("flag")),
        Some(&Value::Bool(expected)),
        "{source}"
    );
}

#[test]
fn global_object_bare_and_property_identity() {
    assert_guest_bool(
        "globalThis.Object===Object && globalThis.Math===Math && globalThis.globalThis===globalThis",
        true,
    );
}

#[test]
fn global_object_script_this_is_null() {
    assert_guest_bool(
        "typeof globalThis==='object' && typeof this==='object' && this===null && this!==globalThis && typeof global==='undefined'",
        true,
    );
}

#[test]
fn unattached_function_this_is_undefined() {
    assert_guest_bool(
        "function f(){'use strict'; return this===undefined && this!==null && this!==globalThis;} this===null && f()",
        true,
    );
}

#[test]
fn script_this_property_read_and_write_throw_type_error() {
    assert_guest_bool(
        "var marker=11; var readThrew=false; var writeThrew=false; try { this.Object; } catch (e) { readThrew = e.name==='TypeError'; } try { this.marker=13; } catch (e) { writeThrew = e.name==='TypeError'; } readThrew && writeThrew && marker===11 && globalThis.Object===Object",
        true,
    );
}

#[test]
fn global_object_unknown_property_is_undefined() {
    assert_guest_bool(
        "typeof globalThis.notInstalled==='undefined' && globalThis.notInstalled===undefined",
        true,
    );
}

#[test]
fn global_object_write_routes_to_script_binding() {
    assert_guest_bool(
        "var marker=11; globalThis.marker=13; marker===13",
        true,
    );
}

#[test]
fn global_object_write_routes_to_writable_global() {
    assert_guest_bool("globalThis.parseInt=7; parseInt===7", true);
}

#[test]
fn global_object_for_in_order_prefix() {
    // Prefix is the pinned order filtered to names this frontend inserts.
    // Function, Date, RegExp, Error, eval, console, performance, print, gc,
    // load, setTimeout and clearTimeout have first-class demand-gated values
    // but are not inserted into the for-in prefix. The four URI functions are
    // installed but absent from the pinned prefix, so they are not inserted.
    // Script vars `names` and `k` follow the prefix.
    let prefix = "Object,Number,Boolean,String,Array,Math,JSON,EvalError,RangeError,ReferenceError,SyntaxError,TypeError,URIError,InternalError,ArrayBuffer,Uint8ClampedArray,Int8Array,Uint8Array,Int16Array,Uint16Array,Int32Array,Uint32Array,Float32Array,Float64Array,parseInt,parseFloat,isNaN,isFinite,Infinity,NaN,undefined,globalThis,names,k,";
    assert_guest_bool(
        &format!(
            "var names=''; for(var k in globalThis) names=names+k+','; names==='{prefix}'"
        ),
        true,
    );
}

#[test]
fn global_object_unmentioned_program_pays_nothing() {
    let quiet = compile_javascript_es5_source("1;").expect("1; compiles");
    let mentioned = compile_javascript_es5_source("globalThis;").expect("globalThis compiles");
    assert!(
        !quiet
            .program()
            .constants
            .contains(&Value::string("globalThis")),
        "a program that never mentions globalThis must not pay a globalThis constant"
    );
    let quiet_ops = quiet.program().code.len();
    let mentioned_ops = mentioned.program().code.len();
    assert!(
        mentioned_ops > quiet_ops + 20,
        "mentioning globalThis must allocate the object; quiet={quiet_ops} mentioned={mentioned_ops}"
    );
    assert_guest_bool("1===1", true);
}

#[test]
fn global_object_standalone_optional_error_read_is_undefined() {
    for name in [
        "EvalError",
        "ReferenceError",
        "SyntaxError",
        "URIError",
        "InternalError",
    ] {
        assert_guest_bool(
            &format!("typeof globalThis.{name}==='undefined' && globalThis.{name}===undefined"),
            true,
        );
    }
}

#[test]
fn global_object_installed_optional_error_and_type_error_identity() {
    for name in [
        "EvalError",
        "ReferenceError",
        "SyntaxError",
        "URIError",
        "InternalError",
    ] {
        assert_guest_bool(
            &format!("typeof {name}==='function' && globalThis.{name}==={name}"),
            true,
        );
    }
    assert_guest_bool("globalThis.TypeError===TypeError", true);
}

#[test]
fn global_object_callee_parse_int() {
    assert_guest_bool("globalThis.parseInt('42') === 42", true);
    assert_guest_bool("globalThis.parseInt('  7x', 10) === 7", true);
    assert_guest_bool("globalThis.parseInt === parseInt", true);
    assert_guest_bool("var f = globalThis.parseInt; f('42') === 42", true);
    assert_guest_bool("typeof globalThis.parseInt === 'function'", true);
}

#[test]
fn global_object_callee_parse_float() {
    assert_guest_bool("globalThis.parseFloat('3.5x') === 3.5", true);
    assert_guest_bool("globalThis.parseFloat === parseFloat", true);
    assert_guest_bool("var f = globalThis.parseFloat; f('3.5x') === 3.5", true);
    assert_guest_bool("typeof globalThis.parseFloat === 'function'", true);
}

#[test]
fn global_object_callee_is_nan() {
    assert_guest_bool(
        "globalThis.isNaN(NaN) === true && globalThis.isNaN('x') === true && globalThis.isNaN(1) === false",
        true,
    );
    assert_guest_bool("globalThis.isNaN === isNaN", true);
    assert_guest_bool("var f = globalThis.isNaN; f(NaN) === true", true);
    assert_guest_bool("typeof globalThis.isNaN === 'function'", true);
}

#[test]
fn global_object_callee_is_finite() {
    assert_guest_bool(
        "globalThis.isFinite(42) === true && globalThis.isFinite(Infinity) === false",
        true,
    );
    assert_guest_bool("globalThis.isFinite === isFinite", true);
    assert_guest_bool("var f = globalThis.isFinite; f(42) === true", true);
    assert_guest_bool("typeof globalThis.isFinite === 'function'", true);
}

#[test]
fn global_object_callee_math_abs() {
    assert_guest_bool("globalThis.Math.abs(-1) === 1", true);
}

#[test]
fn global_object_callee_json_stringify() {
    assert_guest_bool("globalThis.JSON.stringify({}) === '{}'", true);
}

#[test]
fn global_object_callee_uri_function() {
    assert_guest_bool("globalThis.encodeURIComponent('a b') === 'a%20b'", true);
}

#[test]
fn global_object_for_in_does_not_demand_realm() {
    let ir = parse("var names=''; for(var k in globalThis) names=names+k+','; names;")
        .expect("static globalThis for-in compiles");
    assert!(
        !ir.functions.iter().any(|f| {
            f.name == "__compat_es5_intrinsic_bootstrap" || f.name == "__compat_es5_intrinsic_root"
        }),
        "static for-in over globalThis must not demand the ordinary realm or globalThis object"
    );
    let mentioned = parse("globalThis;").expect("globalThis compiles");
    assert!(
        mentioned
            .functions
            .iter()
            .any(|f| f.name == "__compat_es5_intrinsic_bootstrap"),
        "control: direct globalThis mention must install the ordinary realm"
    );
}

#[test]
fn global_object_numeric_delete_read_and_call() {
    // Pinned mquickjs 6d4d7eb6: deleting the globalThis property removes the member
    // while bare identifier lookup continues to resolve the builtin function.
    assert_guest_bool(
        "var d = delete globalThis.parseInt; d === true && typeof globalThis.parseInt === 'undefined' && globalThis.parseInt === undefined",
        true,
    );
    assert_guest_bool(
        "var d = delete globalThis.parseInt; d === true && typeof globalThis.parseInt === 'undefined' && typeof parseInt === 'function'",
        true,
    );
    assert_guest_bool(
        "var before = parseInt('3'); var d = delete globalThis.parseInt; before === 3 && d === true && typeof globalThis.parseInt === 'undefined' && typeof parseInt === 'function' && parseInt('3') === 3",
        true,
    );
    assert_guest_bool(
        "delete globalThis.parseInt; var name = ''; try { globalThis.parseInt('3'); } catch (e) { name = e.name; } name === 'TypeError'",
        true,
    );
    assert_guest_bool(
        "var d = delete globalThis.parseFloat; var name = ''; try { globalThis.parseFloat('3.5'); } catch (e) { name = e.name; } d === true && typeof globalThis.parseFloat === 'undefined' && typeof parseFloat === 'function' && name === 'TypeError'",
        true,
    );
    assert_guest_bool(
        "var d = delete globalThis.isNaN; var name = ''; try { globalThis.isNaN(NaN); } catch (e) { name = e.name; } d === true && typeof globalThis.isNaN === 'undefined' && typeof isNaN === 'function' && name === 'TypeError'",
        true,
    );
    assert_guest_bool(
        "var d = delete globalThis.isFinite; var name = ''; try { globalThis.isFinite(1); } catch (e) { name = e.name; } d === true && typeof globalThis.isFinite === 'undefined' && typeof isFinite === 'function' && name === 'TypeError'",
        true,
    );
    assert_guest_bool(
        "var d = delete globalThis['parseInt']; d === true && typeof globalThis.parseInt === 'undefined'",
        true,
    );
    assert_guest_bool(
        "var g = globalThis; var d = delete g.parseInt; d === true && typeof globalThis.parseInt === 'undefined'",
        true,
    );
    // Function declaration scanned before later `var g = globalThis` alias.
    assert_guest_bool(
        "function drop(){ delete g.parseInt; } var g = globalThis; drop(); var name = ''; try { globalThis.parseInt('3'); } catch (e) { name = e.name; } typeof globalThis.parseInt === 'undefined' && name === 'TypeError' && typeof parseInt === 'function' && parseInt('3') === 3",
        true,
    );
    assert_guest_bool(
        "function drop(){ delete g['parseInt']; } var g = globalThis; drop(); var name = ''; try { globalThis.parseInt('3'); } catch (e) { name = e.name; } typeof globalThis.parseInt === 'undefined' && name === 'TypeError' && parseInt('3') === 3",
        true,
    );
    assert_guest_bool(
        "function f(){ var parseInt = function(x){ return x + 10; }; delete g.parseInt; return parseInt(5); } var g = globalThis; f() === 15 && typeof globalThis.parseInt === 'undefined' && parseInt('3') === 3",
        true,
    );
}

#[test]
fn global_object_numeric_replacement_and_order() {
    assert_guest_bool(
        "function replacement(n) { return n + 1; } globalThis.parseInt = replacement; globalThis.parseInt(41) === 42 && parseInt(41) === 42 && parseInt('41') === '411'",
        true,
    );
    // Pinned mquickjs 6d4d7eb6: delete then overwrite updates the member without re-binding bare parseInt.
    assert_guest_bool(
        "function replacement(n) { return n + 1; } delete globalThis.parseInt; globalThis.parseInt = replacement; globalThis.parseInt(41) === 42 && parseInt('41') === 41",
        true,
    );
    // Pinned mquickjs 6d4d7eb6: overwrite then delete leaves the member undefined and bare parseInt bound to replacement.
    assert_guest_bool(
        "function replacement(n) { return n + 1; } globalThis.parseInt = replacement; delete globalThis.parseInt; typeof globalThis.parseInt === 'undefined' && typeof parseInt === 'function' && parseInt(41) === 42",
        true,
    );
    assert_guest_bool(
        "globalThis.parseInt = 7; var name = ''; try { globalThis.parseInt('3'); } catch (e) { name = e.name; } globalThis.parseInt === 7 && name === 'TypeError'",
        true,
    );
}

#[test]
fn global_object_numeric_replacement_variants() {
    assert_guest_bool(
        "function setIt(fn) { g.parseInt = fn; } var g = globalThis; setIt(function(n) { return n + 1; }); globalThis.parseInt(41) === 42 && parseInt(41) === 42",
        true,
    );
    assert_guest_bool(
        "function replacement(n) { return n + 1; } globalThis['parseFloat'] = replacement; globalThis.parseFloat(41) === 42 && parseFloat(41) === 42",
        true,
    );
    assert_guest_bool(
        "function replacement(n) { return n + 1; } if (false) { globalThis.parseInt = replacement; } globalThis.parseInt('41') === 41 && parseInt('41') === 41",
        true,
    );
    assert_guest_bool(
        "function replacement(n) { return n + 1; } if (true) { globalThis.parseInt = replacement; } globalThis.parseInt(41) === 42 && parseInt(41) === 42",
        true,
    );
}

#[test]
fn global_object_numeric_replacement_admission_fast() {
    for source in [
        "function replacement(n) { return n + 1; } globalThis.parseInt = replacement;",
        "function replacement(n) { return n + 1; } globalThis.parseInt = replacement; globalThis.parseInt(41);",
        "function replacement(n) { return n + 1; } globalThis.parseInt = replacement; globalThis.parseInt(41) === 42 && parseInt(41) === 42",
        "function replacement(n) { return n + 1; } delete globalThis.parseInt; globalThis.parseInt = replacement; globalThis.parseInt(41) === 42 && parseInt('41') === 41",
        "function replacement(n) { return n + 1; } globalThis.parseInt = replacement; delete globalThis.parseInt; typeof globalThis.parseInt === 'undefined' && typeof parseInt === 'function' && parseInt(41) === 42",
        "function setIt(fn) { g.parseInt = fn; } var g = globalThis; setIt(function(n) { return n + 1; }); globalThis.parseInt(41) === 42 && parseInt(41) === 42",
        "function replacement(n) { return n + 1; } globalThis['parseFloat'] = replacement; globalThis.parseFloat(41) === 42 && parseFloat(41) === 42",
        "function replacement(n) { return n + 1; } if (false) { globalThis.parseInt = replacement; } globalThis.parseInt('41') === 41 && parseInt('41') === 41",
        "function replacement(n) { return n + 1; } if (true) { globalThis.parseInt = replacement; } globalThis.parseInt(41) === 42 && parseInt(41) === 42",
    ] {
        parse(source).unwrap_or_else(|error| panic!("must admit and lower: {source}\n{error:?}"));
    }
}

#[test]
fn global_object_numeric_temporal_paths() {
    assert_guest_bool(
        "var before = globalThis.parseInt('3'); var d = delete globalThis.parseInt; var name = ''; try { globalThis.parseInt('3'); } catch (e) { name = e.name; } before === 3 && d === true && typeof globalThis.parseInt === 'undefined' && name === 'TypeError'",
        true,
    );
    assert_guest_bool(
        "if (false) delete globalThis.parseInt; globalThis.parseInt('3') === 3",
        true,
    );
    assert_guest_bool(
        "if (false) delete globalThis.parseFloat; globalThis.parseFloat('3.5') === 3.5",
        true,
    );
    assert_guest_bool(
        "var f = globalThis.parseInt; var d = delete globalThis.parseInt; d === true && typeof globalThis.parseInt === 'undefined' && f('3') === 3",
        true,
    );
    assert_guest_bool(
        "function replacement(n) { return n + 1; } var f = globalThis.parseInt; globalThis.parseInt = replacement; f('3') === 3 && globalThis.parseInt(41) === 42",
        true,
    );
    // Existing Compat contract: borrowed foreign object receiver still throws TypeError.
    assert_guest_bool(
        "globalThis; var o = { f: parseInt }; var name = ''; try { o.f('3'); } catch (e) { name = e.name; } name === 'TypeError'",
        true,
    );
}

#[test]
fn global_object_numeric_demand_preserved() {
    let quiet = parse("1;").expect("1; compiles");
    assert!(
        !quiet
            .functions
            .iter()
            .any(|f| f.name == "__compat_es5_intrinsic_bootstrap"),
        "plain script must not install the ordinary realm"
    );
    let deleted = parse("delete globalThis.parseInt;").expect("delete compiles");
    assert!(
        deleted
            .functions
            .iter()
            .any(|f| f.name == "__compat_es5_intrinsic_bootstrap"),
        "delete globalThis.parseInt must install the ordinary realm"
    );
    let reassigned_alias = parse(
        "function drop(){ delete g.parseInt; } var g = globalThis; g = {}; drop();",
    )
    .expect("reassigned alias compiles");
    assert!(
        !reassigned_alias.functions.iter().any(|f| matches!(
            f.name.as_str(),
            "__compat_es5_global_env_get"
                | "__compat_es5_global_env_set"
                | "__compat_es5_numeric_call"
        )),
        "reassigned globalThis alias must not trigger shared global env or numeric builtin demand"
    );
    let active_alias = parse(
        "function drop(){ delete g.parseInt; } var g = globalThis; drop(); g = {};",
    )
    .expect("active alias compiles");
    assert!(
        active_alias
            .functions
            .iter()
            .any(|f| f.name == "__compat_es5_global_env_get"),
        "active globalThis alias delete inside called function must install shared global env"
    );
}
