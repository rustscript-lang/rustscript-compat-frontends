use pd_vm_compat_frontends::{JAVASCRIPT_ES5_PLUGIN, compile_javascript_es5_source};
use vm::{SourcePlugin, Value, VmStatus};

const FUEL: u64 = 100_000_000;
const STACK: usize = 33_554_432;

fn assert_true(source: &'static str) {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || {
            let mut machine = compile_javascript_es5_source(source)
                .unwrap_or_else(|error| panic!("compile {source:?}: {error:?}"));
            machine.set_jit_config(vm::JitConfig {
                enabled: false,
                ..*machine.jit_config()
            });
            machine.set_fuel(FUEL);
            let status = machine.run().unwrap_or_else(|error| {
                panic!("run {source:?}: {error:?}; stack={:?}", machine.stack())
            });
            assert_eq!(status, VmStatus::Halted);
            assert_eq!(
                (machine.jit_native_exec_count(), machine.aot_exec_count()),
                (0, 0)
            );
            let actual = machine.stack().last().expect("completion");
            let Value::Map(fields) = actual else {
                panic!("expected Boolean box, got {actual:?}");
            };
            assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(2)));
            assert_eq!(fields.get(&Value::string("flag")), Some(&Value::Bool(true)));
        })
        .unwrap()
        .join()
        .unwrap();
}

fn function_names(source: &'static str) -> Vec<String> {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || {
            let catalog =
                pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
            let context = vm::SourceFrontendContext {
                source_id: 0,
                original_path: None,
                phase: vm::ParsePhase::Standalone,
                host_api_catalog: Some(&catalog),
                imports: &[],
            };
            let ir = JAVASCRIPT_ES5_PLUGIN
                .parse_source(source, &context)
                .unwrap_or_else(|error| panic!("parse {source:?}: {error:?}"));
            ir.functions
                .into_iter()
                .map(|function| function.name)
                .collect()
        })
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn gc_global_binding_reads_as_a_function() {
    assert_true("typeof gc==='function';");
}

#[test]
fn gc_call_return_metadata_and_alias_dispatch_match_the_reference() {
    assert_true(
        "var saved=gc;typeof gc==='function'&&gc()===undefined&&gc.length===0&&gc.name==='gc'&&saved.call(null,1,2)===undefined&&saved.apply({},[1,2])===undefined;",
    );
}

#[test]
fn gc_is_installed_only_for_an_unshadowed_read() {
    let plain = function_names("1;");
    let shadowed = function_names("function read(gc){return gc;}read(1);");
    let demanded = function_names("gc();");
    assert!(!plain.iter().any(|name| name == "__compat_es5_gc"));
    assert!(!shadowed.iter().any(|name| name == "__compat_es5_gc"));
    assert!(demanded.iter().any(|name| name == "__compat_es5_gc"));
}

#[test]
fn local_and_parameter_bindings_shadow_the_global_gc() {
    assert_true(
        "function parameter(gc){return gc===17;}function local(){var gc=23;return gc;}parameter(17)&&local()===23;",
    );
}

#[test]
fn global_gc_binding_is_writable_and_bare_var_redeclaration_preserves_it() {
    assert_true("var original=gc;var gc;var preserved=gc===original;gc=7;preserved&&gc===7;");
}

#[test]
fn global_gc_binding_can_be_redeclared_with_a_function() {
    assert_true("function gc(){return 42;}gc()===42&&gc.name==='gc'&&gc.length===0;");
}
