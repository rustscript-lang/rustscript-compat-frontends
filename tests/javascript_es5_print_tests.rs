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

const PINNED_SEVENTEEN_OUTPUT: &str = "\
1e+21\n\
1e+22\n\
-1e+21\n\
1e-7\n\
1e-8\n\
1.5e+21\n\
123456789012345680000\n\
1.7976931348623157e+308\n\
5e-324\n\
0.1\n\
0.3333333333333333\n\
-0\n\
0\n\
100000000000000000000\n\
1e+21\n\
0.000001\n\
0.00001\n";

#[test]
fn print_number_formatting_matches_pinned_mqjs() {
    let source = "\
print(1e21);
print(1e22);
print(-1e21);
print(1e-7);
print(1e-8);
print(1.5e21);
print(123456789012345678901);
print(1.7976931348623157e308);
print(5e-324);
print(0.1);
print(1/3);
print(-0);
print(0);
print(1e20);
print(999999999999999999999);
print(1e-6);
print(1e-5);";
    assert_eq!(printed(source), PINNED_SEVENTEEN_OUTPUT);
}

#[test]
fn console_log_number_formatting_matches_pinned_mqjs() {
    let source = "\
console.log(1e21);
console.log(1e22);
console.log(-1e21);
console.log(1e-7);
console.log(1e-8);
console.log(1.5e21);
console.log(123456789012345678901);
console.log(1.7976931348623157e308);
console.log(5e-324);
console.log(0.1);
console.log(1/3);
console.log(-0);
console.log(0);
console.log(1e20);
console.log(999999999999999999999);
console.log(1e-6);
console.log(1e-5);";
    assert_eq!(printed(source), PINNED_SEVENTEEN_OUTPUT);
}

const STRING_NUMBER_MISMATCH_BITS: [(u32, &str); 17] = [
    (1, "1e21"),
    (2, "1e22"),
    (4, "-1e21"),
    (8, "1e-7"),
    (16, "1e-8"),
    (32, "1.5e21"),
    (64, "123456789012345678901"),
    (128, "1.7976931348623157e308"),
    (256, "5e-324"),
    (512, "0.1"),
    (1024, "1/3"),
    (2048, "-0"),
    (4096, "0"),
    (8192, "1e20"),
    (16384, "999999999999999999999"),
    (32768, "1e-6"),
    (65536, "1e-5"),
];

const STRING_NUMBER_SOURCE: &str = "\
var mask = 0;
if (String(1e21) !== \"1e+21\") mask = mask + 1;
if (String(1e22) !== \"1e+22\") mask = mask + 2;
if (String(-1e21) !== \"-1e+21\") mask = mask + 4;
if (String(1e-7) !== \"1e-7\") mask = mask + 8;
if (String(1e-8) !== \"1e-8\") mask = mask + 16;
if (String(1.5e21) !== \"1.5e+21\") mask = mask + 32;
if (String(123456789012345678901) !== \"123456789012345680000\") mask = mask + 64;
if (String(1.7976931348623157e308) !== \"1.7976931348623157e+308\") mask = mask + 128;
if (String(5e-324) !== \"5e-324\") mask = mask + 256;
if (String(0.1) !== \"0.1\") mask = mask + 512;
if (String(1/3) !== \"0.3333333333333333\") mask = mask + 1024;
if (String(-0) !== \"0\") mask = mask + 2048;
if (String(0) !== \"0\") mask = mask + 4096;
if (String(1e20) !== \"100000000000000000000\") mask = mask + 8192;
if (String(999999999999999999999) !== \"1e+21\") mask = mask + 16384;
if (String(1e-6) !== \"0.000001\") mask = mask + 32768;
if (String(1e-5) !== \"0.00001\") mask = mask + 65536;
mask;";

fn read_number(source: &'static str, completion: Value) -> f64 {
    let Value::Map(value) = completion else {
        panic!("expected boxed completion {source:?}: {completion:?}");
    };
    assert_eq!(
        value.get(&Value::string("tag")),
        Some(&Value::Int(3)),
        "{source:?} {value:?}"
    );
    let Some(Value::Float(number)) = value.get(&Value::string("number")) else {
        panic!("expected boxed number payload {source:?}: {value:?}");
    };
    *number
}

#[test]
fn string_call_number_formatting_matches_pinned_mqjs() {
    let ir = parse(STRING_NUMBER_SOURCE);
    assert!(
        !has_function(&ir, "println"),
        "String(number) regression must not import println"
    );
    assert!(
        !has_function(&ir, "__compat_es5_print"),
        "String(number) regression must not install print"
    );
    let (got, completion) = run(STRING_NUMBER_SOURCE);
    assert_eq!(got, "", "{STRING_NUMBER_SOURCE:?}");
    let number = read_number(STRING_NUMBER_SOURCE, completion);
    assert!(
        number.is_finite()
            && !number.is_sign_negative()
            && number.fract() == 0.0
            && number < 131_072.0,
        "expected integral mismatch mask in [0, 131072), got {number}"
    );
    let mask = number as u32;
    let failed: Vec<&str> = STRING_NUMBER_MISMATCH_BITS
        .iter()
        .filter(|(bit, _)| (mask & bit) != 0)
        .map(|(_, label)| *label)
        .collect();
    assert_eq!(
        mask, 0,
        "String(number) mismatches (mask={mask:#x}): {failed:?}"
    );
}

#[test]
fn print_number_specials_and_negative_small_values() {
    assert_eq!(
        printed(
            "print(NaN, Infinity, -Infinity); \
             print(-1e-7, -5e-324, -1.7976931348623157e308);"
        ),
        "NaN Infinity -Infinity\n-1e-7 -5e-324 -1.7976931348623157e+308\n"
    );
}

/// Pinned MicroQuickJS `6d4d7eb6` oracle, captured with the pinned binary:
/// `mqjs tmp/cew44-print-string-20261222/oracle_cases.js` stdout bytes are
/// `68 69 0a` (hi),
/// `61 20 31 20 62 0a` (a 1 b),
/// `f0 9f 98 80 0a` (one emoji),
/// `0a` (blank line for the empty string),
/// `68 69 0a` (console.log hi),
/// `61 20 31 20 62 0a` (console.log a 1 b),
/// `78 20 74 72 75 65 20 6e 75 6c 6c 20 75 6e 64 65 66 69 6e 65 64 20 79 0a`
/// (mixed primitives and strings),
/// `74 61 62 09 6e 65 77 0a 6c 69 6e 65 0a` (embedded tab and newline),
/// `c3 a9 0a` (é), and
/// `f0 9f 98 80 0a` (`\uD83D\uDE00` surrogate pair).
const PINNED_STRING_PRINT_OUTPUT: &str = "hi\na 1 b\n\u{1F600}\n\nhi\na 1 b\n\
     x true null undefined y\ntab\tnew\nline\n\u{e9}\n\u{1F600}\n";

#[test]
fn print_string_matches_pinned_mqjs() {
    // One combined program: every string/console/mixed case shares one guest
    // compilation, which is deliberately slow with the UTF-16 bridge.
    let source = "\
print('hi');
print('a', 1, 'b');
print('\\u{1F600}');
print('');
console.log('hi');
console.log('a', 1, 'b');
print('x', true, null, undefined, 'y');
print(\"tab\\tnew\\nline\");
print('\\u00e9');
print('\\uD83D\\uDE00');";
    assert_eq!(printed(source), PINNED_STRING_PRINT_OUTPUT);
}
