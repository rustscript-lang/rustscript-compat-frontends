//! EvalError / ReferenceError direct single-String message slice.

use pd_vm_compat_frontends::{
    JAVASCRIPT_ES5_PLUGIN, javascript_es5_flavor,
    runtime::{array, scalar_error, scalar_math},
};
use vm::SourcePlugin;

const EVAL_HELPER: &str = "__compat_es5_eval_error_one";
const REFERENCE_HELPER: &str = "__compat_es5_reference_error_one";
const CONSTRUCT_HELPER: &str = "__compat_es5_construct";

fn helper(class: &str) -> &'static str {
    match class {
        "EvalError" => EVAL_HELPER,
        "ReferenceError" => REFERENCE_HELPER,
        _ => panic!("unexpected class {class}"),
    }
}

fn parse(source: &str, catalog: &vm::HostApiCatalog) -> Result<vm::FrontendIr, vm::ParseError> {
    JAVASCRIPT_ES5_PLUGIN.parse_source(
        source,
        &vm::SourceFrontendContext {
            source_id: 0,
            original_path: None,
            phase: vm::ParsePhase::Standalone,
            host_api_catalog: Some(catalog),
            imports: &[],
        },
    )
}

fn install(catalog: &std::sync::Arc<vm::HostApiCatalog>, machine: &mut vm::Vm) {
    let mut registry = vm::HostFunctionRegistry::new();
    let mut modules = vec![
        array::typescript_array_host_module(),
        array::typescript_owned_array_host_module(),
        array::typescript_array_snapshot_host_module(),
        scalar_math::typescript_scalar_math_host_module(),
    ];
    if !catalog
        .functions_named("typescript::throw_error")
        .is_empty()
    {
        modules.push(scalar_error::typescript_error_host_module());
    }
    for module in modules {
        module
            .install_from_catalog(&mut registry, catalog)
            .unwrap();
    }
    registry.bind_vm_cached(machine).unwrap();
    array::initialize_typescript_owned_arrays(machine, Default::default()).unwrap();
}

fn run_with_catalog(source: &str, catalog: &std::sync::Arc<vm::HostApiCatalog>) -> vm::Value {
    let options = vm::CompileSourceFileOptions::new()
        .with_source_plugin(&JAVASCRIPT_ES5_PLUGIN)
        .with_host_api_catalog(catalog.clone());
    let mut machine = vm::compile_source_with_flavor_and_options_with_capture_certification(
        source,
        javascript_es5_flavor(),
        options,
    )
    .unwrap_or_else(|error| panic!("{source}\n{error:?}"))
    .into_vm()
    .unwrap();
    install(catalog, &mut machine);
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(40_000_000);
    let status = machine.run();
    assert!(
        matches!(status, Ok(vm::VmStatus::Halted)),
        "{source}\n{status:?} stack={:?}",
        machine.stack()
    );
    assert_eq!(
        (machine.aot_exec_count(), machine.jit_native_exec_count()),
        (0, 0),
        "{source}"
    );
    machine.stack().last().unwrap().clone()
}

fn run_production(source: &str) -> vm::Value {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    run_with_catalog(source, &catalog)
}

fn guest_flag(source: &str) {
    let value = run_production(source);
    let vm::Value::Map(map) = value else {
        panic!("full box: {value:?}\n{source}");
    };
    assert_eq!(
        map.get(&vm::Value::string("tag")),
        Some(&vm::Value::Int(2)),
        "{source}"
    );
    assert_eq!(
        map.get(&vm::Value::string("flag")),
        Some(&vm::Value::Bool(true)),
        "{source}"
    );
}

fn class_entry(class: &str, entry: &str) -> (String, String) {
    let source = match entry {
        "call" => format!("{class}"),
        "new" => format!("new ({class})"),
        _ => panic!("unexpected entry {entry}"),
    };
    (helper(class).to_owned(), source)
}

fn plain_string_sites_are_admitted(class: &str) {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    for source in [
        format!("{class}('plain');"),
        format!("new ({class})('plain');"),
    ] {
        let ir = parse(&source, &catalog).unwrap_or_else(|error| panic!("{source}\n{error:?}"));
        assert_eq!(
            ir.functions.iter().filter(|f| f.name == helper(class)).count(),
            1,
            "{source}"
        );
    }
}

#[test]
fn eval_error_plain_string_sites_are_admitted() {
    plain_string_sites_are_admitted("EvalError");
}

#[test]
fn reference_error_plain_string_sites_are_admitted() {
    plain_string_sites_are_admitted("ReferenceError");
}

#[test]
fn eval_and_reference_string_entries_preserve_messages() {
    for class in ["EvalError", "ReferenceError"] {
        let source = format!(
            r#"
var e1 = {class}('alpha');
var e2 = new ({class})('beta');
var e3 = {class}('x');
var e4 = new ({class})('x');
var e5 = {class}('');
var e6 = new ({class})('');
var text = '\u96EA\u0000\uD800';
var e7 = {class}(text);
var e8 = new ({class})(text);
var e9 = {class}();
var e10 = new {class}();
var ok = true;
ok = ok && e1.message === 'alpha';
ok = ok && e2.message === 'beta';
ok = ok && e3.message === 'x';
ok = ok && e4.message === 'x';
ok = ok && e5.message === '';
ok = ok && e6.message === '';
ok = ok && e7.message === text;
ok = ok && e8.message === text;
ok = ok && e9.message === '';
ok = ok && e10.message === '';
ok = ok && text.length === 3;
ok = ok && e7.message.length === 3;
ok = ok && e7.message !== '\u96EA\u0000\uD801';
ok;
"#,
            class = class
        );
        guest_flag(&source);
    }
}

#[test]
fn eval_and_reference_public_prototypes_are_distinct() {
    guest_flag(
        r#"
var evalInstance = new (EvalError)('eval-msg');
var referenceInstance = new (ReferenceError)('ref-msg');
var evalProto = Object.getPrototypeOf(evalInstance);
var referenceProto = Object.getPrototypeOf(referenceInstance);
var errorProto = Object.getPrototypeOf(new Error('boom'));
var ok = true;
ok = ok && evalInstance.message === 'eval-msg';
ok = ok && referenceInstance.message === 'ref-msg';
ok = ok && evalProto === EvalError.prototype;
ok = ok && referenceProto === ReferenceError.prototype;
ok = ok && evalProto !== referenceProto;
ok = ok && Object.getPrototypeOf(evalProto) === errorProto;
ok = ok && Object.getPrototypeOf(referenceProto) === errorProto;
ok = ok && !evalInstance.hasOwnProperty('message');
ok = ok && !referenceInstance.hasOwnProperty('message');
ok = ok && !evalInstance.hasOwnProperty('name');
ok = ok && !referenceInstance.hasOwnProperty('name');
ok;
"#,
    );
}

#[test]
fn eval_reference_string_live_function_and_catch_sites() {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    for class in ["EvalError", "ReferenceError"] {
        let target = helper(class);
        let sites = [
            (
                format!(
                    "function make(s){{ return {class}(s); }} var e = make('fn-call'); e.message === 'fn-call';"
                ),
                "fn-call",
            ),
            (
                format!(
                    "function make(s){{ return new ({class})(s); }} var e = make('fn-new'); e.message === 'fn-new';"
                ),
                "fn-new",
            ),
            (
                format!(
                    "var e; try {{ throw 1; }} catch (x) {{ e = {class}('script-catch'); }} e.message === 'script-catch';"
                ),
                "script-catch",
            ),
            (
                format!(
                    "function make(){{ try {{ throw 1; }} catch (x) {{ return new ({class})('fn-catch'); }} }} var e = make(); e.message === 'fn-catch';"
                ),
                "fn-catch",
            ),
        ];
        for (source, _expected) in sites {
            let ir = parse(&source, &catalog).unwrap_or_else(|error| panic!("{source}\n{error:?}"));
            assert_eq!(
                ir.functions.iter().filter(|f| f.name == target).count(),
                1,
                "{source}"
            );
            assert!(
                !ir.functions.iter().any(|f| f.name == CONSTRUCT_HELPER),
                "{source}"
            );
            guest_flag(&source);
        }
    }
}

#[test]
fn eval_reference_string_lexical_controls_keep_old_routes() {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    for class in ["EvalError", "ReferenceError"] {
        let target = helper(class);
        for source in [
            format!("var {class} = function(s){{return s;}}; {class}('shadow');"),
            format!("function f({class}){{return {class}('shadow');}} f(function(s){{return s;}});"),
            format!("try {{ throw function(s){{return s;}}; }} catch ({class}) {{ {class}('shadow'); }}"),
            format!(
                "function f(){{function {class}(s){{return {{value:s}};}} return new {class}('shadow');}} f();"
            ),
            format!("function f(){{return 1; {class}('dead'); new {class}('dead');}} f();"),
            format!("var E = {class}; E('x');"),
            format!("{class}.call(null);"),
        ] {
            let ir = parse(&source, &catalog).unwrap_or_else(|error| panic!("{source}\n{error:?}"));
            assert!(
                !ir.functions.iter().any(|f| f.name == target),
                "{source}"
            );
        }
    }
}

#[test]
fn eval_reference_dynamic_string_is_evaluated_once() {
    for class in ["EvalError", "ReferenceError"] {
        for entry in ["call", "new"] {
            let (_, finalized) = class_entry(class, entry);
            let source = format!(
                r#"
var count = 0;
var e = {entry}((count = count + 1, 'dynamic'));
e.message === 'dynamic' && count === 1;
"#,
                entry = finalized
            );
            guest_flag(&source);
        }
    }
}

#[test]
fn eval_reference_abrupt_actual_keeps_identity() {
    for class in ["EvalError", "ReferenceError"] {
        for entry in ["call", "new"] {
            let (_, finalized) = class_entry(class, entry);
            let source = format!(
                r#"
var seen = 0;
function arg() {{ throw 37; }}
try {{ {entry}(arg()); seen = -1; }} catch (actual) {{ seen = actual; }}
seen === 37;
"#,
                entry = finalized
            );
            guest_flag(&source);
        }
    }
}

#[test]
fn eval_reference_dynamic_non_string_is_guest_type_error() {
    for class in ["EvalError", "ReferenceError"] {
        for entry in ["call", "new"] {
            let (_, finalized) = class_entry(class, entry);
            let source = format!(
                r#"
function pass(x) {{ return x; }}
var input = {{calls: 0, toString: function () {{ "use strict"; this.calls = this.calls + 1; return 'text'; }}, valueOf: function () {{ "use strict"; this.calls = this.calls + 1; return 'value'; }}}};
var caught = false;
try {{ {entry}(pass(input)); }} catch (e2) {{
    if (Object.getPrototypeOf(e2) !== TypeError.prototype) throw 'prototype';
    if (e2.message !== '') throw 'message';
    caught = true;
}}
caught && input.calls === 0;
"#,
                entry = finalized
            );
            guest_flag(&source);
        }
    }
}

#[test]
fn eval_reference_static_non_string_stays_refused() {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    for class in ["EvalError", "ReferenceError"] {
        for source in [
            format!("{class}(42);"),
            format!("new ({class})(null);"),
            format!("{class}({{}});"),
            format!("new ({class})('x', 'y');"),
            format!("{class}(...['x']);"),
            format!("new {class}<string>('x');"),
            format!("function f(){{return {class}(42);}} f();"),
        ] {
            parse(&source, &catalog).expect_err(&source);
        }
    }
}

#[test]
fn eval_reference_literal_new_needs_no_throw_adapter() {
    let catalog = pd_vm_compat_frontends::reference_array_effective_catalog();
    assert!(
        catalog
            .functions_named("typescript::throw_error")
            .is_empty()
    );
    for class in ["EvalError", "ReferenceError"] {
        let target = helper(class);
        let source = format!("var e = new ({class})((('literal'))); e;");
        let ir = parse(&source, &catalog).unwrap_or_else(|error| panic!("{source}\n{error:?}"));
        assert_eq!(
            ir.functions.iter().filter(|f| f.name == target).count(),
            1,
            "{source}"
        );
        let value = run_with_catalog(&source, &catalog);
        let vm::Value::Map(map) = value else {
            panic!("expected boxed instance: {value:?}");
        };
        assert_eq!(
            map.get(&vm::Value::string("tag")),
            Some(&vm::Value::Int(5)),
            "{source}"
        );
    }
}

#[test]
fn eval_reference_plain_call_and_dynamic_new_need_throw_adapter() {
    let catalog = pd_vm_compat_frontends::reference_array_effective_catalog();
    assert!(
        catalog
            .functions_named("typescript::throw_error")
            .is_empty()
    );
    for class in ["EvalError", "ReferenceError"] {
        for source in [
            format!("var s = 'literal'; new ({class})(s);"),
            format!("{class}('literal');"),
        ] {
            let error = parse(&source, &catalog).expect_err(&source);
            assert!(
                error.message.contains("typescript::throw_error"),
                "{source}: {error:?}"
            );
        }
    }
}
