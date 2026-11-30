const FUEL: u64 = 40_000_000;

fn with_big_stack<T: Send + 'static>(body: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(33_554_432)
        .spawn(body)
        .unwrap()
        .join()
        .unwrap()
}

fn run(source: String, expected: f64) {
    with_big_stack(move || {
        let mut machine =
            pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(&source)
                .unwrap_or_else(|err| panic!("{err:?}\n{source}"));
        machine.set_jit_config(vm::JitConfig {
            enabled: false,
            ..*machine.jit_config()
        });
        machine.set_fuel(FUEL);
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
            Some(&vm::Value::Float(expected))
        );
    });
}

fn shape(prefix: &str, message: &str) {
    // Split independent observations so capture certification does not need
    // to enumerate all combinations of eleven successive conditionals.
    for checks in [
        &[
            "e.message === MESSAGE",
            "e.name === 'TypeError'",
            "Object.getPrototypeOf(e) === TypeError.prototype",
            "Object.getPrototypeOf(TypeError.prototype) === Object.getPrototypeOf(new Error('boom'))",
        ][..],
        &[
            "e.toString() === 'TypeError: TEXT'",
            "e.hasOwnProperty('message') === false",
            "e.hasOwnProperty('name') === false",
            "Object.keys(e).length === 0",
        ],
        &[
            "e !== CONSTRUCT",
            "delete e.message === true",
            "e.message === MESSAGE",
        ],
    ] {
        let construct = format!("{prefix}TypeError('{message}')");
        let mut source = format!("var hits = 0; var e = {construct};\n");
        for (bit, check) in checks.iter().enumerate() {
            let check = check
                .replace("MESSAGE", &format!("'{message}'"))
                .replace("TEXT", message)
                .replace("CONSTRUCT", &construct);
            source.push_str(&format!("if ({check}) hits = hits + {};\n", 1 << bit));
        }
        source.push_str("hits;");
        run(source, ((1 << checks.len()) - 1) as f64);
    }
}

#[test]
fn type_error_string_call_shape() {
    shape("", "boom");
}

#[test]
fn type_error_string_new_shape() {
    shape("new ", "different");
}

#[test]
fn type_error_string_empty_and_utf16() {
    for prefix in ["", "new "] {
        run(
            format!(
                r#"
var empty = {prefix}TypeError("");
var zero = {prefix}TypeError();
var hits = 0;
if (empty.message === "") hits = hits + 1;
if (empty.toString() === "TypeError: ") hits = hits + 2;
if (zero.toString() === "TypeError: ") hits = hits + 4;
hits;
"#
            ),
            7.0,
        );
        run(
            format!(
                r#"
var e = {prefix}TypeError("\u96ea\x00\uD83D\uDE00");
var hits = 0;
if (e.message === "雪\u0000😀") hits = hits + 1;
if (e.toString() === "TypeError: 雪\u0000😀") hits = hits + 2;
hits;
"#
            ),
            3.0,
        );
    }
}

#[test]
fn type_error_string_actual_once_and_abrupt() {
    for prefix in ["", "new "] {
        run(
            format!(
                r#"
var count = 0;
var e = {prefix}TypeError((count = count + 1, 'runtime'));
var hits = count;
if (e.message === 'runtime') hits = hits + 2;
hits;
"#
            ),
            3.0,
        );
        run(
            format!(
                r#"
function abrupt() {{ throw 'actual'; }}
var result = 17;
var hits = 0;
try {{ result = {prefix}TypeError(abrupt()); }} catch (e) {{
    if (e === 'actual') hits = hits + 1;
}}
if (result === 17) hits = hits + 2;
hits;
"#
            ),
            3.0,
        );
    }
}

#[test]
fn type_error_string_shadowed_constructor() {
    run(
        r#"
function local() {
    function TypeError(s) { return {local:s}; }
    var hits = 0;
    var called = TypeError('shadow call');
    if (called.local === 'shadow call') hits = hits + 1;
    var e = new TypeError('shadow new');
    if (e.local === 'shadow new') hits = hits + 2;
    return hits;
}
local();
"#
        .to_owned(),
        3.0,
    );
}

fn write_message(directive: &str) {
    run(
        format!(
            r#"{directive}
var e = new TypeError('original');
var rhs = 0;
var hits = 0;
var result = 17;
try {{ result = (e.message = (rhs = rhs + 1, 'other')); }} catch (error) {{
    if (error.name === 'TypeError') hits = hits + 1;
    if (error.message === 'not a function') hits = hits + 2;
}}
if (rhs === 1) hits = hits + 4;
if (result === 17) hits = hits + 8;
if (e.message === 'original') hits = hits + 16;
if (Object.keys(e).length === 0) hits = hits + 32;
hits;
"#
        ),
        63.0,
    );
}

#[test]
fn type_error_string_sloppy_write() {
    write_message("");
}

#[test]
fn type_error_string_strict_write() {
    write_message("'use strict';");
}

#[test]
fn type_error_string_own_shadow() {
    run(r#"
var e = TypeError('original');
Object.defineProperty(e, 'message', {value:'own', enumerable:true, writable:true, configurable:true});
e.message = 'changed';
var hits = 0;
if (e.message === 'changed') hits = hits + 1;
if (e.toString() === 'TypeError: original') hits = hits + 2;
if (Object.keys(e)[0] === 'message') hits = hits + 4;
if (delete e.message === true) hits = hits + 8;
if (e.message === 'original') hits = hits + 16;
if (Object.keys(e).length === 0) hits = hits + 32;
hits;
"#.to_owned(), 63.0);
}

fn parse(source: &str, catalog: &vm::HostApiCatalog) -> Result<vm::FrontendIr, vm::ParseError> {
    vm::SourcePlugin::parse_source(
        &pd_vm_compat_frontends::JAVASCRIPT_ES5_PLUGIN,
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
fn type_error_string_limit_and_instanceof() {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    parse("var e = new TypeError('x'); e;", &catalog).unwrap();
    for source in [
        "TypeError('x', 'y');",
        "new TypeError('x', 'y');",
        "TypeError(...['x']);",
        "new TypeError(...['x']);",
        "var T = TypeError; new T('x');",
        "new TypeError;",
        "RangeError('x');",
        "var e = new TypeError('x'); e instanceof TypeError;",
    ] {
        let err = parse(source, &catalog).expect_err(source);
        if source.contains("instanceof") {
            let span = err.span.expect("operator refusal span");
            assert_eq!(
                &source[span.lo as usize..span.hi as usize],
                "e instanceof TypeError"
            );
        }
    }
}

#[test]
fn type_error_string_dispatch_arity() {
    // An ordinary alias reaches dispatch even though direct multi-argument
    // calls are outside this slice. Evaluate the actuals before dispatch.
    run(
        r#"
var T = TypeError;
var hits = 0;
var result = 17;
var trace = 0;
try { result = T((trace = trace + 1, 'first'), (trace = trace * 2, 'tail')); } catch (e) {
    if (e.name === 'TypeError') hits = hits + 1;
}
if (result === 17) hits = hits + 2;
if (trace === 2) hits = hits + 4;
function abrupt() { throw 'tail expression'; }
try { result = T('first', abrupt()); } catch (e) {
    if (e === 'tail expression') hits = hits + 8;
}
if (result === 17) hits = hits + 16;
hits;
"#
        .to_owned(),
        31.0,
    );
}

#[test]
fn type_error_string_non_string_actuals() {
    run(
        r#"
var hits = 0;
var object = {conversions:0, toString:function () {
    'use strict';
    this.conversions = 1;
    return 'converted';
}};
var inputs = [undefined, null, 123, object];
for (var i = 0; i < inputs.length; i = i + 1) {
    try { new TypeError(inputs[i]); } catch (e) {
        if (Object.getPrototypeOf(e) === TypeError.prototype) hits = hits + 1;
    }
}
if (object.conversions === 0) hits = hits + 4;
hits;
"#
        .to_owned(),
        8.0,
    );
}

#[test]
fn type_error_string_new_catalog() {
    use pd_vm_compat_frontends::runtime::array;
    use pd_vm_compat_frontends::{JAVASCRIPT_ES5_PLUGIN, javascript_es5_flavor};
    with_big_stack(|| {
        let base = pd_vm_compat_frontends::reference_array_effective_catalog();
        assert!(base.functions_named("typescript::throw_error").is_empty());
        let mut registry = vm::HostFunctionRegistry::new();
        for module in [
            array::typescript_array_host_module(),
            array::typescript_owned_array_host_module(),
            array::typescript_array_snapshot_host_module(),
            pd_vm_compat_frontends::runtime::scalar_math::typescript_scalar_math_host_module(),
        ] {
            module.install_from_catalog(&mut registry, &base).unwrap();
        }
        for source in ["new TypeError('x');", "new TypeError((('x')));"] {
            let options = vm::CompileSourceFileOptions::new()
                .with_source_plugin(&JAVASCRIPT_ES5_PLUGIN)
                .with_host_api_catalog(base.clone());
            let issued = vm::compile_source_with_flavor_and_options_with_capture_certification(
                source,
                javascript_es5_flavor(),
                options,
            )
            .unwrap();
            let mut machine = issued.into_vm().unwrap();
            registry.bind_vm_cached(&mut machine).unwrap();
            array::initialize_typescript_owned_arrays(&mut machine, Default::default()).unwrap();
            machine.set_jit_config(vm::JitConfig {
                enabled: false,
                ..*machine.jit_config()
            });
            machine.set_fuel(FUEL);
            assert!(
                matches!(machine.run(), Ok(vm::VmStatus::Halted)),
                "{source}"
            );
            let Some(vm::Value::Map(value)) = machine.stack().last() else {
                panic!("catalog-free new did not return a boxed instance");
            };
            assert_eq!(
                value.get(&vm::Value::string("tag")),
                Some(&vm::Value::Int(5))
            );
        }
        for source in [
            "var s = 'x'; new TypeError(s);",
            "new TypeError(1);",
            "TypeError('x');",
        ] {
            let err = parse(source, &base).expect_err(source);
            assert!(
                err.message.contains("typescript::throw_error"),
                "{source}: {err:?}"
            );
        }
        let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(
            "new TypeError(1);",
        )
        .unwrap();
        machine.set_fuel(FUEL);
        assert!(
            matches!(machine.run(), Err(vm::VmError::HostError(message)) if message == "uncaught JavaScript throw")
        );
    });
    run(
        r#"
var result = 17;
var hits = 0;
try { result = new TypeError(1); } catch (e) {
    if (e.name === 'TypeError') hits = hits + 1;
}
if (result === 17) hits = hits + 2;
hits;
"#
        .to_owned(),
        3.0,
    );
}

#[test]
fn type_error_string_conversion() {
    for construct in ["TypeError('boom')", "new TypeError('boom')"] {
        run(
            format!(
                "var e={construct}; var hits=0; if(String(e)==='TypeError: boom') hits=1; hits;"
            ),
            1.0,
        );
    }
}
