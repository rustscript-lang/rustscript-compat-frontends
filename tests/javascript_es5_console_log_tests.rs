use std::sync::{Arc, Mutex};

use pd_vm_compat_frontends::compile_javascript_es5_source;
use vm::{Value, VmStatus};

const FUEL: u64 = 100_000_000;
const STACK: usize = 33_554_432;

fn printed(source: &'static str) -> String {
    run(source).0
}

fn run(source: &'static str) -> (String, Value) {
    eprintln!("console-log-case {source}");
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || {
            let captured = Arc::new(Mutex::new(String::new()));
            let slot = Arc::clone(&captured);
            let mut machine = compile_javascript_es5_source(source)
                .unwrap_or_else(|error| panic!("compile {source:?}: {error}"));
            eprintln!("console-log-compiled {source}");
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
            let completion = machine
                .stack()
                .last()
                .cloned()
                .unwrap_or_else(|| panic!("empty stack {source:?}"));
            (captured.lock().expect("print sink").clone(), completion)
        })
        .unwrap()
        .join()
        .unwrap()
}

fn assert_true(source: &'static str, expected: &str) {
    let (got, completion) = run(source);
    assert_eq!(got, expected, "{source:?}");
    let Value::Map(value) = completion else {
        panic!("expected boxed completion {source:?}: {completion:?}");
    };
    assert_eq!(
        value.get(&Value::string("tag")),
        Some(&Value::Int(2)),
        "{source:?} {value:?}"
    );
    assert_eq!(
        value.get(&Value::string("flag")),
        Some(&Value::Bool(true)),
        "{source:?} {value:?}"
    );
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

fn has_function(ir: &vm::FrontendIr, name: &str) -> bool {
    ir.functions.iter().any(|function| function.name == name)
}

#[test]
fn console_log_one_and_two_ends_with_newline() {
    assert_eq!(printed("console.log(1, 2);"), "1 2\n");
}

#[test]
fn console_log_zero_args_is_a_blank_line() {
    assert_true("var r = console.log(); r === undefined;", "\n");
}

#[test]
fn console_log_length_and_name() {
    assert_true(
        "typeof console === \"object\" && typeof console.log === \"function\" && console.log.length === 1 && console.log.name === \"log\";",
        "",
    );
}

#[test]
fn console_log_local_var_shadows_builtin() {
    assert_true(
        "function f(){ var console = {log: function(x){ return x + 1; }}; return console.log(1); } f() === 2;",
        "",
    );
}

#[test]
fn console_log_call_apply_ignore_this() {
    assert_true(
        "var o = {n: 9}; console.log.call(o); console.log.apply(o, []); \
         var a = console.log.call(o, 1, 2); var b = console.log.apply(undefined, [3, 4]); \
         var c = console.log.call(null); var d = console.log.apply(o, []); \
         a === undefined && b === undefined && c === undefined && d === undefined;",
        "\n\n1 2\n3 4\n\n\n",
    );
}

#[test]
fn console_unmentioned_does_not_install_formatter() {
    let absent = parse("var n = 1; n;");
    assert!(
        !has_function(&absent, "println"),
        "unmentioned program imported println"
    );
    assert!(
        !has_function(&absent, "__compat_es5_print"),
        "unmentioned program installed the print formatter"
    );
    let present = parse("console.log(1);");
    assert!(has_function(&present, "println"));
    assert!(has_function(&present, "__compat_es5_print"));
}
