//! Lexical closure capture tests matching the pinned mquickjs reference matrix.

use std::sync::{Arc, Mutex};

use pd_vm_compat_frontends::compile_javascript_es5_source;
use vm::VmStatus;

const FUEL: u64 = 100_000_000;
const STACK: usize = 33_554_432;

fn printed(source: &'static str) -> String {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || {
            let captured = Arc::new(Mutex::new(String::new()));
            let slot = Arc::clone(&captured);
            let mut machine = compile_javascript_es5_source(source)
                .unwrap_or_else(|error| panic!("compile {source:?}: {error}"));
            machine.set_runtime_print_sink(move |rendered| {
                slot.lock().expect("print sink").push_str(&rendered);
            });
            machine.set_jit_config(vm::JitConfig {
                enabled: false,
                ..*machine.jit_config()
            });
            machine.set_fuel(FUEL);
            let status = machine.run().unwrap_or_else(|error| {
                panic!("run {source:?}: {error:?}; stack={:?}", machine.stack())
            });
            assert_eq!(status, VmStatus::Halted, "{source:?}");
            let out = captured.lock().expect("print sink").clone();
            out
        })
        .unwrap()
        .join()
        .unwrap()
}

fn parse(source: &str) -> vm::FrontendIr {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    vm::SourcePlugin::parse_source(
        &pd_vm_compat_frontends::JAVASCRIPT_ES5_PLUGIN,
        source,
        &vm::SourceFrontendContext {
            source_id: 0,
            original_path: None,
            phase: vm::compiler::ParsePhase::Standalone,
            host_api_catalog: Some(&catalog),
            imports: &[],
        },
    )
    .unwrap_or_else(|error| panic!("parse {source:?}: {error}"))
}

#[test]
fn probe_01_script_var_capture() {
    assert_eq!(
        printed("var a=1; function g(){return a;} print(g());"),
        "1\n"
    );
}

#[test]
fn probe_02_counter_closure_mutates_outer() {
    assert_eq!(
        printed(
            "function f(){var n=0;function inc(){n=n+1;return n;}return inc;} var c=f(); print(c());print(c());"
        ),
        "1\n2\n"
    );
}

#[test]
fn probe_03_loop_var_shared_binding() {
    assert_eq!(
        printed(
            "function f(){var fs=[];for(var i=0;i<3;i++){fs.push(function(){return i;});}return fs;} var fs=f(); print(fs[0]());print(fs[1]());print(fs[2]());"
        ),
        "3\n3\n3\n"
    );
}

#[test]
fn probe_04_loop_let_remains_refused() {
    let result = compile_javascript_es5_source(
        "function f(){var fs=[];for(let i=0;i<3;i++){fs.push(function(){return i;});}return fs;} var fs=f(); print(fs[0]());print(fs[1]());print(fs[2]());",
    );
    assert!(result.is_err(), "for(let ...) must remain refused");
}

#[test]
fn probe_05_transitive_nested_capture() {
    assert_eq!(
        printed(
            "function f(){var a=1;return function(){return function(){return a;};};} print(f()()());"
        ),
        "1\n"
    );
}

#[test]
fn probe_06_sibling_closures_share_script_var() {
    assert_eq!(
        printed(
            "var a=1; function set(v){a=v;} function get(){return a;} set(9); print(get());"
        ),
        "9\n"
    );
}

#[test]
fn probe_07_inner_write_visible_to_outer() {
    assert_eq!(
        printed("function f(){var a=1;function g(){a=2;}g();return a;} print(f());"),
        "2\n"
    );
}

#[test]
fn probe_08_formal_parameter_capture() {
    assert_eq!(
        printed("function f(x){return function(){return x;};} print(f(7)());"),
        "7\n"
    );
}

#[test]
fn probe_09_uninitialized_captured_var_typeof() {
    // `print` still renders a string argument as `0`, so the typeof result is
    // compared in guest and only the boolean is printed.
    assert_eq!(
        printed(
            "function f(){var a;return function(){return typeof a;};} print(f()()==='undefined'); print(f()()===undefined);"
        ),
        "true\nfalse\n"
    );
}

#[test]
fn probe_10_hoisted_function_captures_later_var() {
    assert_eq!(
        printed("function f(){function g(){return h;}var h=5;return g;} print(f()());"),
        "5\n"
    );
}

#[test]
fn multi_level_nested_envs_and_compound_mutation() {
    assert_eq!(
        printed(
            "function f(a){var b=10;return function(c){var d=b;return function(){a+=1;b+=c;return a+b+d;};};} var h=f(1)(2); print(h());print(h());"
        ),
        "24\n27\n"
    );
}

#[test]
fn non_capturing_program_emits_no_closure_env_helpers() {
    let ir = parse("function f(x){var y=x+1;return y;} f(2);");
    assert!(
        !ir.functions
            .iter()
            .any(|function| function.name.starts_with("__compat_es5_closure_env_")),
        "non-capturing program must not emit closure environment helpers"
    );
}
