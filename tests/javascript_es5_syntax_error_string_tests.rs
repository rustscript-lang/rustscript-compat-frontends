use pd_vm_compat_frontends::{
    JAVASCRIPT_ES5_PLUGIN, javascript_es5_flavor,
    runtime::{array, scalar_math},
};
use vm::SourcePlugin;

const HELPER: &str = "__compat_es5_syntax_error_one";
const GENERAL_CONSTRUCT: &str = "__compat_es5_construct";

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
fn syntax_error_one_selects_helper_only_for_live_lexical_sites() {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    for source in [
        "SyntaxError('script');",
        "new SyntaxError('script');",
        "function f(s){ return SyntaxError(s); } f('function');",
        "function f(s){ return new SyntaxError(s); } f('function');",
        "function f(){ try { throw 1; } catch (x) { return SyntaxError('catch'); } } f();",
        "try { throw 1; } catch (x) { new SyntaxError('catch'); }",
    ] {
        let ir = parse(source, &catalog).unwrap_or_else(|error| panic!("{source}: {error:?}"));
        assert_eq!(
            ir.functions.iter().filter(|f| f.name == HELPER).count(),
            1,
            "{source}"
        );
        assert!(
            !ir.functions.iter().any(|f| f.name == GENERAL_CONSTRUCT),
            "{source}"
        );
    }
    for (source, public) in [
        ("SyntaxError(); new SyntaxError();", true),
        (
            "var E = SyntaxError; E('x'); new E('x'); SyntaxError.call(null, 'x');",
            true,
        ),
        (
            "var SyntaxError = function(s){return s;}; SyntaxError('shadow');",
            false,
        ),
        (
            "function f(SyntaxError){return SyntaxError('shadow');} f(function(s){return s;});",
            false,
        ),
        (
            "try { throw function(s){return s;}; } catch (SyntaxError) { SyntaxError('shadow'); }",
            false,
        ),
        (
            "function f(){function SyntaxError(s){return {value:s};} return new SyntaxError('shadow');} f();",
            false,
        ),
        (
            "function f(){return 1; SyntaxError('dead'); new SyntaxError('dead');} f();",
            false,
        ),
        (
            "function f(s){return 1; SyntaxError(s); new SyntaxError(s);} f('dead');",
            false,
        ),
    ] {
        let ir = parse(source, &catalog).unwrap_or_else(|error| panic!("{source}: {error:?}"));
        assert!(!ir.functions.iter().any(|f| f.name == HELPER), "{source}");
        assert_eq!(
            ir.functions
                .iter()
                .any(|f| f.name == "__compat_es5_new_syntax_error"),
            public,
            "{source}"
        );
    }
}

#[test]
fn syntax_error_one_preserves_admission_boundaries() {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    for source in [
        "SyntaxError(42);",
        "new SyntaxError(null);",
        "SyntaxError({});",
        "new SyntaxError('x', 'y');",
        "SyntaxError('x', 'y');",
        "SyntaxError(...['x']);",
        "new SyntaxError<string>('x');",
        "EvalError('other');",
        "new URIError('other');",
        "function f(){return SyntaxError(42);} f();",
        "function f(){return 1; new SyntaxError(42);} f();",
    ] {
        assert!(parse(source, &catalog).is_err(), "admitted {source}");
    }
}

#[test]
fn syntax_error_one_literal_new_halts_without_guest_throw_adapter() {
    std::thread::Builder::new()
        .stack_size(33_554_432)
        .spawn(|| {
            let catalog = pd_vm_compat_frontends::reference_array_effective_catalog();
            assert!(
                catalog
                    .functions_named("typescript::throw_error")
                    .is_empty()
            );
            for source in ["var s = 'x'; new SyntaxError(s);", "SyntaxError('x');"] {
                let error = parse(source, &catalog).expect_err(source);
                assert!(
                    error.message.contains("typescript::throw_error"),
                    "{source}: {error:?}"
                );
            }
            let options = vm::CompileSourceFileOptions::new()
                .with_source_plugin(&JAVASCRIPT_ES5_PLUGIN)
                .with_host_api_catalog(catalog.clone());
            let mut machine =
                vm::compile_source_with_flavor_and_options_with_capture_certification(
                    "var e = new (SyntaxError)((('literal'))); e;",
                    javascript_es5_flavor(),
                    options,
                )
                .unwrap()
                .into_vm()
                .unwrap();
            let mut registry = vm::HostFunctionRegistry::new();
            for module in [
                array::typescript_array_host_module(),
                array::typescript_owned_array_host_module(),
                array::typescript_array_snapshot_host_module(),
                scalar_math::typescript_scalar_math_host_module(),
            ] {
                module
                    .install_from_catalog(&mut registry, &catalog)
                    .unwrap();
            }
            registry.bind_vm_cached(&mut machine).unwrap();
            array::initialize_typescript_owned_arrays(&mut machine, Default::default()).unwrap();
            machine.set_jit_config(vm::JitConfig {
                enabled: false,
                ..*machine.jit_config()
            });
            machine.set_fuel(40_000_000);
            assert_eq!(machine.run().unwrap(), vm::VmStatus::Halted);
            let Some(vm::Value::Map(value)) = machine.stack().last() else {
                panic!("expected boxed instance: {:?}", machine.stack());
            };
            assert_eq!(
                value.get(&vm::Value::string("tag")),
                Some(&vm::Value::Int(5))
            );
        })
        .unwrap()
        .join()
        .unwrap();
}
