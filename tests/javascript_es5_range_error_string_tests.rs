fn run(source: String, expected: f64) {
    std::thread::Builder::new()
        .stack_size(33_554_432)
        .spawn(move || {
            let mut machine =
                pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(&source)
                    .unwrap_or_else(|error| panic!("{error:?}\n{source}"));
            machine.set_jit_config(vm::JitConfig {
                enabled: false,
                ..*machine.jit_config()
            });
            machine.set_fuel(40_000_000);
            let status = machine.run();
            assert!(
                matches!(status, Ok(vm::VmStatus::Halted)),
                "{status:?}\n{source}"
            );
            let Some(vm::Value::Map(value)) = machine.stack().last() else {
                panic!("expected boxed completion: {:?}", machine.stack());
            };
            assert_eq!(
                value.get(&vm::Value::string("tag")),
                Some(&vm::Value::Int(3))
            );
            assert_eq!(
                value.get(&vm::Value::string("number")),
                Some(&vm::Value::Float(expected)),
                "{source}"
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn range_error_string_direct_call() {
    run(
        "var e = RangeError('call'); e.message === 'call' ? 1 : 0;".into(),
        1.0,
    );
}

#[test]
fn range_error_string_direct_new() {
    run(
        "var e = new RangeError('new'); e.message === 'new' ? 1 : 0;".into(),
        1.0,
    );
}

#[test]
fn range_error_string_and_json_two_digit_exponent_share_realm() {
    run(
        r#"
var text = '1e02';
if (JSON.parse(text) !== 100) throw 'exponent';
var called = RangeError('call');
var constructed = new RangeError('');
if (called.message !== 'call') throw 'call message';
if (constructed.message !== '') throw 'construction message';
if (Object.getPrototypeOf(called) !== RangeError.prototype) throw 'call prototype';
if (Object.getPrototypeOf(constructed) !== RangeError.prototype) throw 'construction prototype';
var syntax = false;
try { JSON.parse('1e002x'); } catch (badNumber) {
    syntax = badNumber.name === 'SyntaxError' && badNumber.message === 'unexpected character';
}
if (!syntax) throw 'numeric diagnostic';
var receiver = false;
var other = {parse: JSON.parse};
try { other.parse(text); } catch (wrongReceiver) {
    receiver = wrongReceiver.name === 'TypeError' && wrongReceiver.message === '';
}
if (!receiver) throw 'receiver';
var arity = false;
try { JSON.parse(text, null); } catch (wrongArity) {
    arity = wrongArity.name === 'TypeError' && wrongArity.message === '';
}
if (!arity) throw 'arity';
1;
"#
        .into(),
        1.0,
    );
}

#[test]
fn range_error_string_utf16_and_alias() {
    for prefix in ["", "new "] {
        run(
            format!(
                r#"
var alias = RangeError;
var e = {prefix}(RangeError)('\u96ea\x00\uD83D\uDE00');
if (e.message !== '雪\u0000😀') throw 'message';
if (e.toString() !== 'RangeError: 雪\u0000😀') throw 'formatted';
if (e.hasOwnProperty('name')) throw 'own name';
if (e.hasOwnProperty('message')) throw 'own message';
var hits = 0;
try {{ alias('unchanged'); }} catch (error) {{
    if (error.name === 'RangeError' && error.message === '') hits = 1;
}}
hits;
"#
            ),
            1.0,
        );
    }
}

#[test]
fn range_error_string_actual_order() {
    for prefix in ["", "new "] {
        run(
            format!(
                r#"
var count = 0;
var result = {prefix}RangeError((count = count + 1, 'once'));
if (result.message !== 'once') throw 'message';
var token = {{}};
function abrupt(x) {{ throw x; }}
try {{ result = {prefix}RangeError(abrupt(token)); }} catch (actual) {{
    if (actual !== token) throw 'wrong throw identity';
    count = count + 10;
}}
if (result.message !== 'once') throw 'assignment completed';
count;
"#
            ),
            11.0,
        );
    }
}

#[test]
fn range_error_dynamic_non_string_without_conversion() {
    for prefix in ["", "new "] {
        run(
            format!(
                r#"
function pass(x) {{ return x; }}
var inputs = [undefined, null, 42, {{toString: function () {{ throw 'converted'; }}}}];
var count = 0;
for (var i = 0; i < inputs.length; i = i + 1) {{
    try {{ {prefix}RangeError(pass(inputs[i])); }} catch (e) {{
        if (Object.getPrototypeOf(e) !== RangeError.prototype) throw 'wrong prototype';
        if (e.message !== '') throw 'wrong message';
        count = count + 1;
    }}
}}
count;
"#
            ),
            4.0,
        );
    }
}

const HELPER: &str = "__compat_es5_range_error_one";
use pd_vm_compat_frontends::{
    JAVASCRIPT_ES5_PLUGIN, javascript_es5_flavor,
    runtime::{array, scalar_math},
};
use vm::SourcePlugin;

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

#[test]
fn range_error_string_lexical_selection() {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    let function_shadow = r#"
function local() {
    function RangeError(s) { return {value:s}; }
    if (RangeError('call').value !== 'call') throw 'shadow call';
    return new RangeError('new').value === 'new' ? 1 : 0;
}
local();
"#;
    let catch_shadow = r#"
var count = 0;
try { throw function(s) { return {value:s}; }; } catch (RangeError) {
    if (RangeError('catch').value === 'catch') count = 1;
}
count;
"#;
    for source in [
        function_shadow,
        catch_shadow,
        "var RangeError = function(s){return s;}; RangeError('shadow');",
        "var R = RangeError; R('alias');",
        "new RangeError();",
    ] {
        let ir = parse(source, &catalog).unwrap_or_else(|error| panic!("{error:?}\n{source}"));
        assert!(!ir.functions.iter().any(|f| f.name == HELPER), "{source}");
    }
    run(function_shadow.into(), 1.0);
    run(catch_shadow.into(), 1.0);
    for source in [
        "function f(){return new RangeError('x');} f();",
        "try { throw 0; } catch (x) { RangeError('x'); }",
        "function f(){return 1; RangeError('dead');} f();",
    ] {
        let ir = parse(source, &catalog).unwrap_or_else(|error| panic!("{error:?}\n{source}"));
        // Dead code is capability-checked; pruning may remove the unused helper.
        if !source.contains("'dead'") {
            assert_eq!(
                ir.functions.iter().filter(|f| f.name == HELPER).count(),
                1,
                "{source}"
            );
        }
        assert!(
            !ir.functions
                .iter()
                .any(|f| f.name == "__compat_es5_construct"),
            "{source}"
        );
    }
    for actual in ["42", "null", "undefined", "{}", "'x', 'y'", "...['x']"] {
        for prefix in ["", "new "] {
            let source = format!("{prefix}RangeError({actual});");
            parse(&source, &catalog).expect_err(&source);
        }
    }
    parse("var R = RangeError; new R('alias');", &catalog).expect_err("alias new must not widen");
    parse("function f(){return RangeError(42);} f();", &catalog)
        .expect_err("a body with only a direct call still checks its actual kind");
}

#[test]
fn range_error_string_new_catalog() {
    std::thread::Builder::new()
        .stack_size(33_554_432)
        .spawn(|| {
            let base = pd_vm_compat_frontends::reference_array_effective_catalog();
            assert!(base.functions_named("typescript::throw_error").is_empty());
            let mut registry = vm::HostFunctionRegistry::new();
            for module in [
                array::typescript_array_host_module(),
                array::typescript_owned_array_host_module(),
                array::typescript_array_snapshot_host_module(),
                scalar_math::typescript_scalar_math_host_module(),
            ] {
                module.install_from_catalog(&mut registry, &base).unwrap();
            }
            let source = "var e = new (RangeError)((('x'))); e;";
            let options = vm::CompileSourceFileOptions::new()
                .with_source_plugin(&JAVASCRIPT_ES5_PLUGIN)
                .with_host_api_catalog(base.clone());
            let mut machine =
                vm::compile_source_with_flavor_and_options_with_capture_certification(
                    source,
                    javascript_es5_flavor(),
                    options,
                )
                .unwrap()
                .into_vm()
                .unwrap();
            registry.bind_vm_cached(&mut machine).unwrap();
            array::initialize_typescript_owned_arrays(&mut machine, Default::default()).unwrap();
            machine.set_jit_config(vm::JitConfig {
                enabled: false,
                ..*machine.jit_config()
            });
            machine.set_fuel(40_000_000);
            assert!(matches!(machine.run(), Ok(vm::VmStatus::Halted)));
            let Some(vm::Value::Map(value)) = machine.stack().last() else {
                panic!("expected boxed instance")
            };
            assert_eq!(
                value.get(&vm::Value::string("tag")),
                Some(&vm::Value::Int(5))
            );
            for source in ["var s = 'x'; new RangeError(s);", "RangeError('x');"] {
                let error = parse(source, &base).expect_err(source);
                assert!(
                    error.message.contains("typescript::throw_error"),
                    "{source}: {error:?}"
                );
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
