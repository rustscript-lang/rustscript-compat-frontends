use std::sync::{Arc, Mutex};

use pd_vm_compat_frontends::compile_javascript_es5_source;
use vm::{Value, VmStatus};

const FUEL: u64 = 100_000_000;
const STACK: usize = 33_554_432;

fn printed(source: &'static str) -> String {
    run(source).0
}

fn run(source: &'static str) -> (String, Value) {
    eprintln!("print-case {source}");
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || {
            let captured = Arc::new(Mutex::new(String::new()));
            let slot = Arc::clone(&captured);
            let mut machine = compile_javascript_es5_source(source)
                .unwrap_or_else(|error| panic!("compile {source:?}: {error}"));
            eprintln!("print-compiled {source}");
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

/// Pinned Micro `6d4d7eb6` prints every argument
/// (`print(1,2,3,4,5,6,7,8,9)` is `1 2 3 4 5 6 7 8 9`). This frontend stops
/// at eight because a guest loop hangs compilation. The ninth argument is
/// not printed.
const PRINT_ARGUMENT_CAP: &str = "print argument cap is 8; pinned Micro prints all nine; \
     this frontend stops because a guest loop hangs compilation";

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
fn print_one_and_two() {
    assert_eq!(printed("print(1); print(1, 2);"), "1\n1 2\n");
}

#[test]
fn print_boolean_null_and_undefined() {
    assert_eq!(
        printed("print(true, false, null, undefined);"),
        "true false null undefined\n"
    );
}

#[test]
fn print_blank_line_returns_undefined() {
    assert_true("var r = print(); r === undefined;", "\n");
}

#[test]
fn print_length_and_name() {
    assert_true("print.length === 1 && print.name === \"print\";", "");
}

#[test]
fn print_local_var_shadows_builtin() {
    assert_true(
        "function f(){ var print = function(x){ return x + 1; }; return print(1); } f() === 2;",
        "",
    );
}

#[test]
fn print_call_apply_ignore_this() {
    assert_true(
        "var o = {n: 9}; print.call(o); print.apply(o, []); \
         var a = print.call(o, 1); var b = print.apply(undefined, [2, 3]); \
         var c = print.call(null, 4); var d = print.apply(o, [5]); \
         a === undefined && b === undefined && c === undefined && d === undefined;",
        "\n\n1\n2 3\n4\n5\n",
    );
}

#[test]
fn print_eight_arguments_joined_by_one_space() {
    assert_eq!(
        printed(
            "print(1, 2, 3, 4, 5, 6, 7, 8); \
             print.call(null, 1, 2, 3, 4, 5, 6, 7, 8); \
             print.apply(null, [1, 2, 3, 4, 5, 6, 7, 8]);"
        ),
        "1 2 3 4 5 6 7 8\n1 2 3 4 5 6 7 8\n1 2 3 4 5 6 7 8\n",
        "{PRINT_ARGUMENT_CAP}"
    );
}

#[test]
fn print_ninth_argument_is_not_printed() {
    assert_eq!(
        printed(
            "print(1, 2, 3, 4, 5, 6, 7, 8, 9); \
             print.call(null, 1, 2, 3, 4, 5, 6, 7, 8, 9); \
             print.apply(null, [1, 2, 3, 4, 5, 6, 7, 8, 9]);"
        ),
        "1 2 3 4 5 6 7 8\n1 2 3 4 5 6 7 8\n1 2 3 4 5 6 7 8\n",
        "{PRINT_ARGUMENT_CAP}"
    );
}

#[test]
fn print_unmentioned_does_not_install_or_import_println() {
    let absent = parse("var n = 1; n;");
    assert!(
        !has_function(&absent, "println"),
        "unmentioned program imported println"
    );
    assert!(
        !has_function(&absent, "__compat_es5_print"),
        "unmentioned program installed print"
    );
    let present = parse("print(1);");
    assert!(has_function(&present, "println"));
    assert!(has_function(&present, "__compat_es5_print"));
}
