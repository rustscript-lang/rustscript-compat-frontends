//! P0 source methods/this with operational MemberReference and Completion.
//! First vertical tracer: method returns its receiver through a real Reference.

use pd_vm_compat_frontends::javascript_es5_flavor;
use pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog as reference_array_effective_catalog;
use vm::{HostFunctionRegistry, Value, Vm, VmStatus};

fn function_catalog() -> std::sync::Arc<vm::HostApiCatalog> {
    reference_array_effective_catalog()
}

fn function_options(catalog: &std::sync::Arc<vm::HostApiCatalog>) -> vm::CompileSourceFileOptions {
    vm::CompileSourceFileOptions::new()
        .with_source_plugin(&pd_vm_compat_frontends::JAVASCRIPT_ES5_PLUGIN)
        .with_host_api_catalog(std::sync::Arc::clone(catalog))
}

fn function_vm(source: &str, native: bool) -> (Vm, std::sync::Arc<vm::HostApiCatalog>) {
    let catalog = function_catalog();
    let compilation = vm::compile_source_with_flavor_and_options_with_capture_certification(
        source,
        javascript_es5_flavor(),
        function_options(&catalog),
    )
    .expect("JS source-function compilation should succeed");
    let mut machine = compilation
        .into_vm()
        .expect("certified compilation should create a source-certified VM");
    if !native {
        machine.set_jit_config(vm::JitConfig {
            enabled: false,
            ..vm::JitConfig::default()
        });
        let budget = machine
            .get_fuel()
            .map_or(10_000_000, |old| old.min(10_000_000));
        machine.set_fuel(budget);
    }
    pd_vm_compat_frontends::runtime::array::initialize_typescript_owned_arrays(
        &mut machine,
        pd_vm_compat_frontends::runtime::array::OwnedArrayLimits::default(),
    )
    .expect("explicit owned-array initialization should succeed");
    let mut registry = HostFunctionRegistry::restricted();
    pd_vm_compat_frontends::runtime::array::typescript_array_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("manual arrays adapters should match the effective catalog");
    pd_vm_compat_frontends::runtime::array::typescript_owned_array_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("owned adapters should match the effective catalog");
    pd_vm_compat_frontends::runtime::array::typescript_array_snapshot_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("snapshot adapter should match the effective catalog");
    pd_vm_compat_frontends::runtime::scalar_math::typescript_scalar_math_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("scalar-math adapter should match the effective catalog");
    pd_vm_compat_frontends::runtime::scalar_error::typescript_error_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("scalar-error adapter should match the effective catalog");
    registry
        .allow_builtin("math::floor")
        .expect("math::floor should be allow-listable");
    registry
        .allow_builtin("math::copysign")
        .expect("math::copysign should be allow-listable");
    // The source-`new` slice reuses the realm bootstrap strings and numeric
    // guards, so this harness allows the same scalar capabilities as the
    // other production frontend harnesses.
    registry
        .allow_builtin("bytes::from_utf8")
        .expect("bootstrap strings");
    registry
        .allow_builtin("math::is_finite")
        .expect("numeric guards");
    registry
        .allow_builtin("math::trunc")
        .expect("numeric guards");
    registry
        .allow_builtin("math::powf")
        .expect("numeric guards");
    registry
        .bind_vm_cached(&mut machine)
        .expect("production adapters should bind to this VM");
    if native {
        machine
            .compile_aot()
            .expect("native compilation should succeed");
    }
    (machine, catalog)
}

fn unboxed_bool(machine: &mut Vm) -> Value {
    assert_eq!(
        machine.run().expect("JS source-function run should finish"),
        VmStatus::Halted,
        "JS source-function program should halt"
    );
    let value = machine
        .stack()
        .last()
        .cloned()
        .expect("program should leave a value");
    let Value::Map(fields) = value else {
        panic!("expected the actual boxed JS value, got {value:?}");
    };
    assert_eq!(
        fields.get(&Value::string("tag")),
        Some(&Value::Int(2)),
        "method-receiver result must carry the Boolean tag"
    );
    fields
        .get(&Value::string("flag"))
        .expect("boolean payload")
        .clone()
}

#[test]
fn p0_source_method_returns_receiver_through_reference() {
    let (mut machine, _) = function_vm(
        "var obj={m:function(){\"use strict\";return this;}};obj.m()===obj;",
        false,
    );
    assert_eq!(unboxed_bool(&mut machine), Value::Bool(true));
}

#[test]
fn p0_source_method_returns_receiver_native_ssa() {
    let (mut machine, _) = function_vm(
        "var obj={m:function(){\"use strict\";return this;}};obj.m()===obj;",
        true,
    );
    assert_eq!(machine.aot_exec_count(), 0);
    assert_eq!(unboxed_bool(&mut machine), Value::Bool(true));
    let count = machine.aot_exec_count();
    let info = machine.dump_aot_info();
    eprintln!("P0_SOURCE_FUNCTION_NATIVE count={count}\n{info}");
    assert!(count > 0, "no actual native execution; info: {info}");
    assert!(
        info.contains("lowering=ssa"),
        "not SSA native; info: {info}"
    );
}

#[test]
fn p0_source_bare_function_returns_undefined_completion() {
    let (mut machine, _) = function_vm(
        "var f=function(){\"use strict\";return;};f()===undefined;",
        false,
    );
    assert_eq!(unboxed_bool(&mut machine), Value::Bool(true));
}

#[test]
fn p0_source_bare_function_native_ssa() {
    let (mut machine, _) = function_vm(
        "var f=function(){\"use strict\";return;};f()===undefined;",
        true,
    );
    assert_eq!(machine.aot_exec_count(), 0);
    assert_eq!(unboxed_bool(&mut machine), Value::Bool(true));
    let count = machine.aot_exec_count();
    let info = machine.dump_aot_info();
    eprintln!("P0_BARE_NATIVE count={count}\n{info}");
    assert!(count > 0, "no actual native execution; info: {info}");
    assert!(
        info.contains("lowering=ssa"),
        "not SSA native; info: {info}"
    );
}

#[test]
fn p0_source_method_returns_field_through_this() {
    let (mut machine, _) = function_vm(
        "var obj={n:7,m:function(){\"use strict\";return this.n;}};obj.m();",
        false,
    );
    assert_eq!(unboxed_number(&mut machine), Value::Float(7.0));
}

#[test]
fn p0_source_shared_method_uses_second_receiver() {
    let (mut machine, _) = function_vm(
        "var a={m:function(){\"use strict\";return this;}};var b={m:a.m};b.m()===b;",
        false,
    );
    assert_eq!(unboxed_bool(&mut machine), Value::Bool(true));
}

#[test]
fn p0_source_bare_strict_alias_is_undefined() {
    let (mut machine, _) = function_vm(
        "var obj={m:function(){\"use strict\";return this;}};var f=obj.m;f()===undefined;",
        false,
    );
    assert_eq!(unboxed_bool(&mut machine), Value::Bool(true));
    assert!(!machine.jit_config().enabled);
    assert_eq!(machine.aot_exec_count(), 0);
    assert_eq!(machine.jit_native_exec_count(), 0);
}

#[test]
fn p0_source_parenthesized_method_keeps_receiver() {
    let (mut machine, _) = function_vm(
        "var obj={m:function(){\"use strict\";return this;}};(obj.m)()===obj;",
        false,
    );
    assert_eq!(unboxed_bool(&mut machine), Value::Bool(true));
}

#[test]
fn p0_source_factory_returns_fresh_objects() {
    let (mut machine, _) = function_vm(
        "var make=function(){\"use strict\";return {};};var a=make();var b=make();a!==b;",
        false,
    );
    assert_eq!(unboxed_bool(&mut machine), Value::Bool(true));
    assert!(!machine.jit_config().enabled);
    assert_eq!(machine.aot_exec_count(), 0);
    assert_eq!(machine.jit_native_exec_count(), 0);
}

#[test]
fn p0_source_factory_freshness_is_native_with_ssa() {
    let (mut machine, _) = function_vm(
        "var make=function(){\"use strict\";return {};};var a=make();var b=make();a!==b;",
        true,
    );
    assert_eq!(machine.aot_exec_count(), 0);
    assert_eq!(unboxed_bool(&mut machine), Value::Bool(true));
    let count = machine.aot_exec_count();
    let info = machine.dump_aot_info();
    eprintln!("P0_FACTORY_NATIVE count={count}\n{info}");
    assert!(count > 0, "no actual native execution; info: {info}");
    assert!(
        info.contains("lowering=ssa"),
        "not SSA native; info: {info}"
    );
}

#[test]
fn p0_source_empty_and_explicit_return_yield_undefined() {
    let (mut empty, _) = function_vm("var f=function(){\"use strict\";};f()===undefined;", false);
    assert_eq!(unboxed_bool(&mut empty), Value::Bool(true));
    let (mut explicit, _) = function_vm(
        "var g=function(){\"use strict\";return;};g()===undefined;",
        false,
    );
    assert_eq!(unboxed_bool(&mut explicit), Value::Bool(true));
}

#[test]
fn p0_source_own_tag_property_is_data_not_projection() {
    let (mut machine, _) = function_vm("var obj={tag:7};obj.tag;", false);
    assert_eq!(unboxed_number(&mut machine), Value::Float(7.0));
}

#[test]
fn p0_source_arbitrary_names_and_helper_like_bindings() {
    let (mut machine, _) = function_vm(
        "var foo={bar:7,baz:function(){\"use strict\";return this.bar;}};foo.baz();",
        false,
    );
    assert_eq!(unboxed_number(&mut machine), Value::Float(7.0));
    assert!(!machine.jit_config().enabled);
    assert_eq!(machine.aot_exec_count(), 0);
    assert_eq!(machine.jit_native_exec_count(), 0);
    let (mut helper_like, _) = function_vm(
        "var __compat_es5_alloc={m:function(){\"use strict\";return this;}};__compat_es5_alloc.m()===__compat_es5_alloc;",
        false,
    );
    assert_eq!(unboxed_bool(&mut helper_like), Value::Bool(true));
    assert!(!helper_like.jit_config().enabled);
    assert_eq!(helper_like.aot_exec_count(), 0);
    assert_eq!(helper_like.jit_native_exec_count(), 0);
}

#[test]
fn p0_source_strings_and_arrays_survive_calls() {
    let (mut strings, _) = function_vm(
        "var s=\"a\";var obj={m:function(){\"use strict\";return this;}};obj.m();s===\"a\";",
        false,
    );
    assert_eq!(unboxed_bool(&mut strings), Value::Bool(true));
    let (mut arrays, _) = function_vm(
        "var a=[1,2];var obj={m:function(){\"use strict\";return this;}};obj.m();a[0]+a[1];",
        false,
    );
    assert_eq!(unboxed_number(&mut arrays), Value::Float(3.0));
}

#[test]
fn p0_source_static_boolean_property_round_trips() {
    let (mut is_true, _) = function_vm("var c={d:true};c.d===true;", false);
    assert_eq!(unboxed_bool(&mut is_true), Value::Bool(true));
    assert!(!is_true.jit_config().enabled);
    assert_eq!(is_true.aot_exec_count(), 0);
    assert_eq!(is_true.jit_native_exec_count(), 0);
    let (mut is_false, _) = function_vm("var c={d:false};c.d===false;", false);
    assert_eq!(unboxed_bool(&mut is_false), Value::Bool(true));
    assert!(!is_false.jit_config().enabled);
    assert_eq!(is_false.aot_exec_count(), 0);
    assert_eq!(is_false.jit_native_exec_count(), 0);
}

#[test]
fn p0_source_member_alias_boolean_property_round_trips() {
    let (mut is_true, _) = function_vm("var a={b:true};var c={d:a.b};c.d===true;", false);
    assert_eq!(unboxed_bool(&mut is_true), Value::Bool(true));
    assert!(!is_true.jit_config().enabled);
    assert_eq!(is_true.aot_exec_count(), 0);
    assert_eq!(is_true.jit_native_exec_count(), 0);
    let (mut is_false, _) = function_vm("var a={b:false};var c={d:a.b};c.d===false;", false);
    assert_eq!(unboxed_bool(&mut is_false), Value::Bool(true));
    assert!(!is_false.jit_config().enabled);
    assert_eq!(is_false.aot_exec_count(), 0);
    assert_eq!(is_false.jit_native_exec_count(), 0);
}

#[test]
fn p0_source_call_result_boolean_property_round_trips() {
    let (mut is_true, _) = function_vm(
        "var f=function(){\"use strict\";return true;};var r={b:f()};r.b===true;",
        false,
    );
    assert_eq!(unboxed_bool(&mut is_true), Value::Bool(true));
    assert!(!is_true.jit_config().enabled);
    assert_eq!(is_true.aot_exec_count(), 0);
    assert_eq!(is_true.jit_native_exec_count(), 0);
    let (mut is_false, _) = function_vm(
        "var f=function(){\"use strict\";return false;};var r={b:f()};r.b===false;",
        false,
    );
    assert_eq!(unboxed_bool(&mut is_false), Value::Bool(true));
    assert!(!is_false.jit_config().enabled);
    assert_eq!(is_false.aot_exec_count(), 0);
    assert_eq!(is_false.jit_native_exec_count(), 0);
}

#[test]
fn p0_source_member_alias_boolean_property_is_native_with_ssa() {
    let (mut machine, _) = function_vm("var a={b:true};var c={d:a.b};c.d===true;", true);
    assert_eq!(machine.aot_exec_count(), 0);
    assert_eq!(unboxed_bool(&mut machine), Value::Bool(true));
    let count = machine.aot_exec_count();
    let info = machine.dump_aot_info();
    eprintln!("P0_BOOL_MEMBER_NATIVE count={count}\n{info}");
    assert!(count > 0, "no actual native execution; info: {info}");
    assert!(
        info.contains("lowering=ssa"),
        "not SSA native; info: {info}"
    );
}

#[test]
fn p0_source_method_field_through_this_is_native_with_ssa() {
    let (mut machine, _) = function_vm(
        "var obj={n:7,m:function(){\"use strict\";return this.n;}};obj.m();",
        true,
    );
    assert_eq!(machine.aot_exec_count(), 0);
    assert_eq!(unboxed_number(&mut machine), Value::Float(7.0));
    let count = machine.aot_exec_count();
    let info = machine.dump_aot_info();
    eprintln!("P0_FIELD_NATIVE count={count}\n{info}");
    assert!(count > 0, "no actual native execution; info: {info}");
    assert!(
        info.contains("lowering=ssa"),
        "not SSA native; info: {info}"
    );
}

// ---- Private Completion record observer (test-only) ----
// A dedicated SourcePlugin delegates the original real JS source to the
// REAL JS plugin (real prelude, carrier, source policy, catalog) and only
// appends genuine calls to the EXISTING generated dispatch helper through
// the ACTUAL carrier discovered structurally. It leaves the actual
// Completion `has_value` Bool on the stack. Normal empty observes false;
// explicit `return;` observes true. Labeled helper-side plumbing; the
// has_value assertions below are the business proofs.

fn helper_completion_descriptor() -> vm::SourceFrontendDescriptor {
    vm::SourceFrontendDescriptor {
        id: vm::FrontendId::new("javascript-es5-completion-observer"),
        extensions: &["js"],
        typing_policy: vm::FrontendTypingPolicy::Strict,
        supports_ownership_checking: true,
    }
}

struct HelperCompletionPlugin;

static HELPER_COMPLETION_PLUGIN: HelperCompletionPlugin = HelperCompletionPlugin;

fn helper_completion_rejection(message: String) -> vm::ParseError {
    vm::ParseError::at_span(vm::compiler::source_map::Span::new(0, 0, 0), message)
}

fn helper_append_completion_observer(ir: &mut vm::FrontendIr) -> Result<(), vm::ParseError> {
    let make = ir
        .functions
        .iter()
        .find(|f| f.name == "__compat_ref_make")
        .map(|f| f.index)
        .ok_or_else(|| {
            helper_completion_rejection("helper observer requires the realm make helper".to_owned())
        })?;
    let mut carriers = Vec::new();
    for stmt in &ir.stmts {
        if let vm::Stmt::Let {
            index,
            declared_schema: None,
            expr: vm::Expr::Call(target, _, args, _, _),
            ..
        } = stmt
            && *target == make
            && args.len() == 1
        {
            carriers.push(*index);
        }
    }
    let [carrier] = carriers.as_slice() else {
        return Err(helper_completion_rejection(format!(
            "helper observer requires exactly one realm carrier, found {}",
            carriers.len()
        )));
    };
    let carrier = *carrier;
    let (_, func_slot) = ir.local_bindings.first().cloned().ok_or_else(|| {
        helper_completion_rejection("helper observer requires a function binding".to_owned())
    })?;
    let dispatch = ir
        .functions
        .iter()
        .find(|f| f.name == "__compat_es5_dispatch")
        .map(|f| f.index)
        .ok_or_else(|| {
            helper_completion_rejection("helper observer requires the dispatch helper".to_owned())
        })?;
    // Fresh slots beyond the current locals.
    let mut next = u16::try_from(ir.locals).map_err(|_| {
        helper_completion_rejection("helper observer slot space exhausted".to_owned())
    })?;
    let mut fresh = || -> Result<u16, vm::ParseError> {
        let slot = next;
        next = next.checked_add(1).ok_or_else(|| {
            helper_completion_rejection("helper observer slot space exhausted".to_owned())
        })?;
        Ok(slot)
    };
    let undef_slot = fresh()?;
    let result_slot = fresh()?;
    let comp_slot = fresh()?;
    let err_slot = fresh()?;
    ir.locals = usize::from(next);
    let js_named = vm::TypeSchema::Named("__CompatEs5Primitive".to_owned(), Vec::new());
    let completion_named = vm::TypeSchema::Named("__CompatEs5Completion".to_owned(), Vec::new());
    // Undefined JsValue record (tag 0, others zero/false).
    let mut undefined = vm::Expr::Call(
        vm::BuiltinFunction::MapNew.call_index(),
        Vec::new(),
        Vec::new(),
        None,
        None,
    );
    for (key, value) in [
        ("tag", vm::Expr::Int(0)),
        ("number", vm::Expr::Float(0.0)),
        ("flag", vm::Expr::Bool(false)),
        ("ref_slot", vm::Expr::Int(0)),
        ("generation", vm::Expr::Int(0)),
    ] {
        undefined = vm::Expr::Call(
            vm::BuiltinFunction::Set.call_index(),
            Vec::new(),
            vec![undefined, vm::Expr::String(key.to_owned()), value],
            None,
            None,
        );
    }
    ir.stmts.push(vm::Stmt::Let {
        index: undef_slot,
        declared_schema: Some(js_named.clone()),
        expr: undefined,
        line: 1,
    });
    let empty_args = vm::Expr::Call(
        vm::BuiltinFunction::ArrayNew.call_index(),
        Vec::new(),
        Vec::new(),
        None,
        None,
    );
    ir.stmts.push(vm::Stmt::Let {
        index: result_slot,
        declared_schema: Some(vm::TypeSchema::Result {
            ok: Box::new(completion_named.clone()),
            err: Box::new(js_named.clone()),
        }),
        expr: vm::Expr::Call(
            dispatch,
            Vec::new(),
            vec![
                vm::Expr::Var(carrier),
                vm::Expr::Var(func_slot),
                vm::Expr::Var(undef_slot),
                empty_args,
            ],
            None,
            None,
        ),
        line: 1,
    });
    ir.stmts.push(vm::Stmt::Expr {
        expr: vm::Expr::ResultMatch {
            value: Box::new(vm::Expr::Var(result_slot)),
            value_slot: result_slot,
            ok_binding: Some(comp_slot),
            ok_expr: Box::new(vm::Expr::Call(
                vm::BuiltinFunction::Get.call_index(),
                Vec::new(),
                vec![
                    vm::Expr::Var(comp_slot),
                    vm::Expr::String("has_value".to_owned()),
                ],
                None,
                None,
            )),
            err_binding: Some(err_slot),
            err_expr: Box::new(vm::Expr::Bool(false)),
            scrutinee_schema: vm::TypeSchema::Result {
                ok: Box::new(completion_named),
                err: Box::new(js_named),
            },
            span: vm::compiler::source_map::Span::new(0, 0, 0),
            semantic_id: None,
        },
        line: 1,
    });
    Ok(())
}

impl vm::SourcePlugin for HelperCompletionPlugin {
    fn descriptor(&self) -> vm::SourceFrontendDescriptor {
        helper_completion_descriptor()
    }

    fn parse_source(
        &self,
        source: &str,
        context: &vm::SourceFrontendContext<'_>,
    ) -> Result<vm::FrontendIr, vm::ParseError> {
        let mut ir = pd_vm_compat_frontends::JAVASCRIPT_ES5_PLUGIN.parse_source(source, context)?;
        helper_append_completion_observer(&mut ir)?;
        Ok(ir)
    }
}

fn helper_completion_has_value(source: &str) -> Value {
    let catalog = function_catalog();
    let options = vm::CompileSourceFileOptions::new()
        .with_source_plugin(&HELPER_COMPLETION_PLUGIN)
        .with_host_api_catalog(std::sync::Arc::clone(&catalog));
    let flavor =
        vm::SourceFlavor::Plugin(vm::FrontendId::new("javascript-es5-completion-observer"));
    let compilation = vm::compile_source_with_flavor_and_options_with_capture_certification(
        source, flavor, options,
    )
    .expect("helper observer compilation should succeed");
    let mut machine = compilation
        .into_vm()
        .expect("certified compilation should create a source-certified VM");
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..vm::JitConfig::default()
    });
    machine.set_fuel(10_000_000);
    pd_vm_compat_frontends::runtime::array::initialize_typescript_owned_arrays(
        &mut machine,
        pd_vm_compat_frontends::runtime::array::OwnedArrayLimits::default(),
    )
    .expect("explicit owned-array initialization should succeed");
    let mut registry = HostFunctionRegistry::restricted();
    pd_vm_compat_frontends::runtime::array::typescript_array_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("manual arrays adapters should match the effective catalog");
    pd_vm_compat_frontends::runtime::array::typescript_owned_array_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("owned adapters should match the effective catalog");
    pd_vm_compat_frontends::runtime::array::typescript_array_snapshot_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("snapshot adapter should match the effective catalog");
    pd_vm_compat_frontends::runtime::scalar_math::typescript_scalar_math_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("scalar-math adapter should match the effective catalog");
    pd_vm_compat_frontends::runtime::scalar_error::typescript_error_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("scalar-error adapter should match the effective catalog");
    registry
        .allow_builtin("math::floor")
        .expect("math::floor should be allow-listable");
    registry
        .bind_vm_cached(&mut machine)
        .expect("production adapters should bind to this VM");
    assert_eq!(
        machine.run().expect("helper observer run should finish"),
        VmStatus::Halted,
        "helper observer program should halt"
    );
    assert!(!machine.jit_config().enabled);
    assert_eq!(machine.aot_exec_count(), 0);
    assert_eq!(machine.jit_native_exec_count(), 0);
    machine
        .stack()
        .last()
        .cloned()
        .expect("observer should leave has_value")
}

#[test]
fn p0_source_completion_normal_vs_return_has_value() {
    // Empty body produces Normal (has_value=false); explicit `return;`
    // produces Return with Undefined present (has_value=true). Observed
    // through the real dispatch table and the actual Completion record.
    assert_eq!(
        helper_completion_has_value("var f=function(){\"use strict\";};"),
        Value::Bool(false)
    );
    assert_eq!(
        helper_completion_has_value("var g=function(){\"use strict\";return;};"),
        Value::Bool(true)
    );
}

fn helper_rejection(source: &str) -> String {
    let catalog = function_catalog();
    match vm::compile_source_with_flavor_and_options(
        source,
        javascript_es5_flavor(),
        function_options(&catalog),
    ) {
        Ok(_) => panic!("capability case must reject, but compiled: {source:?}"),
        Err(error) => format!("{error:?}"),
    }
}

#[test]
fn p0_source_new_expression_constructs_and_returns_the_instance() {
    // The removed refusal vector is now a positive construction: `return
    // this` observes the instance the construct helper passed as receiver,
    // and the instance links to the materialized `f.prototype`.
    let (mut machine, _) = function_vm(
        "var f=function(){\"use strict\";return this;};var o=new f();o.constructor===f&&Object.getPrototypeOf(o)===f.prototype;",
        false,
    );
    assert_eq!(unboxed_bool(&mut machine), Value::Bool(true));
}

#[test]
fn p0_source_function_expression_receiver_reads_a_method_base() {
    // CEW-54 sibling of the positive above for the *sloppy* class: a
    // function-valued `return this` body is now admitted and answers the
    // receiver handed by the method call. The shape is Node-agreeing (a real
    // object base), so it carries no identity divergence to compare against.
    let (mut machine, _) = function_vm(
        "var o={k:5};var f=function(){return this.k;};o.m=f;o.m()===5;",
        false,
    );
    assert_eq!(unboxed_bool(&mut machine), Value::Bool(true));
}

#[test]
fn p0_source_unimplemented_shapes_reject_precisely() {
    for source in [
        // CEW-54: `var f=function(){return this;};f();` used to refuse here
        // as "own this"; the body compiles and runs, and the bare-call
        // receiver is witnessed by W4 in tests/javascript_es5_own_this_tests.rs.
        "var f=function named(){\"use strict\";return;};f();",
        "var x=1;var f=function(){\"use strict\";return x;};f();",
        "var obj={m:1};obj.m=2;",
    ] {
        let diagnostic = helper_rejection(source);
        assert!(
            diagnostic.contains("P0")
                || diagnostic.contains("p0")
                || diagnostic.contains("strict")
                || diagnostic.contains("parameter")
                || diagnostic.contains("anonymous")
                || diagnostic.contains("free")
                || diagnostic.contains("unknown")
                || diagnostic.contains("assignment")
                || diagnostic.contains("call")
                || diagnostic.contains("reject"),
            "rejection must be a precise capability diagnostic, got {diagnostic} for {source:?}"
        );
    }
}

fn unboxed_number(machine: &mut Vm) -> Value {
    assert_eq!(
        machine.run().expect("JS source-function run should finish"),
        VmStatus::Halted,
        "JS source-function program should halt"
    );
    let value = machine
        .stack()
        .last()
        .cloned()
        .expect("program should leave a value");
    let Value::Map(fields) = value else {
        panic!("expected the actual boxed JS value, got {value:?}");
    };
    assert_eq!(
        fields.get(&Value::string("tag")),
        Some(&Value::Int(3)),
        "function-result must carry the Number tag"
    );
    let number = fields
        .get(&Value::string("number"))
        .expect("number payload")
        .clone();
    assert!(
        matches!(number, Value::Float(_)),
        "JS number must remain Float, got {number:?}"
    );
    number
}

#[test]
fn p0_source_object_distinct_surrogate_keys_admit_both_values() {
    // U1: lone-surrogate `"\uD800"` and replacement `"�"` are distinct
    // UTF-16 keys; both properties must compile and read back exactly.
    let (mut first, _) = function_vm(
        "var o={\"\\uD800\":1,\"\\uFFFD\":2};o[\"\\uD800\"]===1;",
        false,
    );
    eprintln!(
        "NUMBER_STRING_MODE case=distinct_surrogate_keys instance=first phase=before jit_enabled={} fuel={:?} aot={} jit_native={}",
        first.jit_config().enabled,
        first.get_fuel(),
        first.aot_exec_count(),
        first.jit_native_exec_count()
    );
    assert!(
        !first.jit_config().enabled,
        "interpreter policy: JIT must be disabled before execution"
    );
    assert!(
        matches!(first.get_fuel(), Some(fuel) if fuel <= 10_000_000),
        "interpreter policy: finite fuel at most 10m before execution"
    );
    assert_eq!(unboxed_bool(&mut first), Value::Bool(true));
    assert_eq!(first.aot_exec_count(), 0);
    assert_eq!(first.jit_native_exec_count(), 0);
    eprintln!(
        "NUMBER_STRING_MODE case=distinct_surrogate_keys instance=first phase=after jit_enabled={} fuel={:?} aot={} jit_native={}",
        first.jit_config().enabled,
        first.get_fuel(),
        first.aot_exec_count(),
        first.jit_native_exec_count()
    );
    let (mut second, _) = function_vm(
        "var o={\"\\uD800\":1,\"\\uFFFD\":2};o[\"\\uFFFD\"]===2;",
        false,
    );
    eprintln!(
        "NUMBER_STRING_MODE case=distinct_surrogate_keys instance=second phase=before jit_enabled={} fuel={:?} aot={} jit_native={}",
        second.jit_config().enabled,
        second.get_fuel(),
        second.aot_exec_count(),
        second.jit_native_exec_count()
    );
    assert!(
        !second.jit_config().enabled,
        "interpreter policy: JIT must be disabled before execution"
    );
    assert!(
        matches!(second.get_fuel(), Some(fuel) if fuel <= 10_000_000),
        "interpreter policy: finite fuel at most 10m before execution"
    );
    assert_eq!(unboxed_bool(&mut second), Value::Bool(true));
    assert_eq!(second.aot_exec_count(), 0);
    assert_eq!(second.jit_native_exec_count(), 0);
    eprintln!(
        "NUMBER_STRING_MODE case=distinct_surrogate_keys instance=second phase=after jit_enabled={} fuel={:?} aot={} jit_native={}",
        second.jit_config().enabled,
        second.get_fuel(),
        second.aot_exec_count(),
        second.jit_native_exec_count()
    );
}

#[test]
fn p0_source_object_high_vs_low_surrogate_keys_admit() {
    // U1: high vs low lone surrogates are distinct keys, not duplicates.
    let (mut machine, _) = function_vm(
        "var o={\"\\uD800\":1,\"\\uDC00\":2};o[\"\\uDC00\"]===2;",
        false,
    );
    eprintln!(
        "NUMBER_STRING_MODE case=high_vs_low_surrogate_keys instance=machine phase=before jit_enabled={} fuel={:?} aot={} jit_native={}",
        machine.jit_config().enabled,
        machine.get_fuel(),
        machine.aot_exec_count(),
        machine.jit_native_exec_count()
    );
    assert!(
        !machine.jit_config().enabled,
        "interpreter policy: JIT must be disabled before execution"
    );
    assert!(
        matches!(machine.get_fuel(), Some(fuel) if fuel <= 10_000_000),
        "interpreter policy: finite fuel at most 10m before execution"
    );
    assert_eq!(unboxed_bool(&mut machine), Value::Bool(true));
    assert_eq!(machine.aot_exec_count(), 0);
    assert_eq!(machine.jit_native_exec_count(), 0);
    eprintln!(
        "NUMBER_STRING_MODE case=high_vs_low_surrogate_keys instance=machine phase=after jit_enabled={} fuel={:?} aot={} jit_native={}",
        machine.jit_config().enabled,
        machine.get_fuel(),
        machine.aot_exec_count(),
        machine.jit_native_exec_count()
    );
}

#[test]
fn p0_source_object_true_duplicate_keys_still_reject() {
    // U1 control: genuinely identical keys (surrogate, identifier, and
    // string spellings) must still refuse in explicit ES5 strict variants.
    for source in [
        "var o={\"\\uD800\":1,\"\\uD800\":2};",
        "var o={a:1,a:2};",
        "var o={\"a\":1,\"a\":2};",
    ] {
        let strict_source = format!("\"use strict\";{source}");
        let diagnostic = helper_rejection(&strict_source);
        assert!(
            diagnostic.contains("duplicate"),
            "strict duplicate keys must still refuse, got {diagnostic} for {strict_source:?}"
        );
    }
}

#[test]
fn p0_source_sloppy_duplicate_data_last_wins() {
    // Verbatim sloppy literals plus the exact last-definition observations.
    for (original_source, observation) in [
        (
            "var o={\"\\uD800\":1,\"\\uD800\":2};",
            "o[\"\\uD800\"]===2;",
        ),
        ("var o={a:1,a:2};", "o.a===2;"),
        ("var o={\"a\":1,\"a\":2};", "o[\"a\"]===2;"),
    ] {
        let source = format!("{original_source}{observation}");
        let (mut machine, _) = function_vm(&source, false);
        let before_fuel = machine.get_fuel();
        assert!(!machine.jit_config().enabled);
        assert!(matches!(before_fuel, Some(fuel) if fuel <= 10_000_000));
        assert_eq!(machine.aot_exec_count(), 0);
        assert_eq!(machine.jit_native_exec_count(), 0);
        assert_eq!(unboxed_bool(&mut machine), Value::Bool(true));
        let after_fuel = machine.get_fuel();
        assert!(
            matches!((before_fuel, after_fuel), (Some(before), Some(after)) if after <= before && after <= 10_000_000)
        );
        assert!(!machine.jit_config().enabled);
        assert_eq!(machine.aot_exec_count(), 0);
        assert_eq!(machine.jit_native_exec_count(), 0);
        machine.reset_for_reuse().expect("actual VM reset");
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(matches!(
            machine.poll_reset_for_reuse(&mut cx),
            std::task::Poll::Ready(Ok(()))
        ));
        assert!(!machine.scope_reset_pending());
        assert_eq!(machine.host_context().resource_count(), 0);
        assert!(!machine.jit_config().enabled);
        assert_eq!(machine.aot_exec_count(), 0);
        assert_eq!(machine.jit_native_exec_count(), 0);
        println!(
            "PROFILE67_BOOL source={source:?} halted=true boolean=true before_fuel={before_fuel:?} after_fuel={after_fuel:?} jit=false aot=0 jit_native=0 reset_resources=0"
        );
    }
}

#[test]
fn p0_source_shared_env_postreturn_effect_skipped() {
    // Supplemental observable control: return precedes the shared Object write.
    let source = "var saved=Object;function f(){\"use strict\";return 1;Object=false;var o={};o.x=1;}var result=f();result===1&&Object===saved;";
    let (mut machine, _) = function_vm(source, false);
    let before_fuel = machine.get_fuel();
    assert!(!machine.jit_config().enabled);
    assert!(matches!(before_fuel, Some(fuel) if fuel <= 10_000_000));
    assert_eq!(machine.aot_exec_count(), 0);
    assert_eq!(machine.jit_native_exec_count(), 0);
    assert_eq!(unboxed_bool(&mut machine), Value::Bool(true));
    let after_fuel = machine.get_fuel();
    assert!(
        matches!((before_fuel, after_fuel), (Some(before), Some(after)) if after <= before && after <= 10_000_000)
    );
    assert!(!machine.jit_config().enabled);
    assert_eq!(machine.aot_exec_count(), 0);
    assert_eq!(machine.jit_native_exec_count(), 0);
    machine.reset_for_reuse().expect("actual VM reset");
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(matches!(
        machine.poll_reset_for_reuse(&mut cx),
        std::task::Poll::Ready(Ok(()))
    ));
    assert!(!machine.scope_reset_pending());
    assert_eq!(machine.host_context().resource_count(), 0);
    assert!(!machine.jit_config().enabled);
    assert_eq!(machine.aot_exec_count(), 0);
    assert_eq!(machine.jit_native_exec_count(), 0);
    println!(
        "PROFILE67_BOOL source={source:?} halted=true boolean=true before_fuel={before_fuel:?} after_fuel={after_fuel:?} jit=false aot=0 jit_native=0 reset_resources=0"
    );
}

#[test]
fn function_prototype_call_null_returns_seven() {
    let source = "var f=function(){\"use strict\";return 7;};f.call(null)===7;";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    assert_eq!(machine.jit_native_exec_count(), 0);
    assert_eq!(machine.aot_exec_count(), 0);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(2)));
    assert_eq!(fields.get(&Value::string("flag")), Some(&Value::Bool(true)));
    machine.reset_for_reuse().expect("actual VM reset");
    assert_eq!(machine.host_context().resource_count(), 0);
}

#[test]
fn function_prototype_call_inventory_declaration_returns_seven() {
    let source = "function f(){return 7;} f.call(null);";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
    assert_eq!(fields.get(&Value::string("number")), Some(&Value::Float(7.0)));
}

#[test]
fn function_prototype_apply_inventory_empty_returns_seven() {
    let source = "function f(){return 7;} f.apply(null,[]);";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
    assert_eq!(fields.get(&Value::string("number")), Some(&Value::Float(7.0)));
}

#[test]
fn function_prototype_bind_inventory_null_returns_seven() {
    let source = "function f(){return 7;} f.bind(null)();";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
    assert_eq!(fields.get(&Value::string("number")), Some(&Value::Float(7.0)));
}

#[test]
fn json_stringify_inventory_object_equals_text() {
    let source = "JSON.stringify({a:1})===\"{\\\"a\\\":1}\";";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(2)));
    assert_eq!(fields.get(&Value::string("flag")), Some(&Value::Bool(true)));
}

#[test]
fn json_stringify_regexp_with_one_added_row_equals_text() {
    // RegExp uses the same own-row emitter after deleting its non-enumerable
    // test row and adding an enumerable data row.
    let source = r#"var r=/a/;delete r.test;r.a=1;JSON.stringify(r)==='{"a":1}';"#;
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted, "source={source:?}");
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(2)));
    assert_eq!(
        fields.get(&Value::string("flag")),
        Some(&Value::Bool(true))
    );
}

#[test]
fn json_stringify_regexp_without_own_rows_equals_empty_text() {
    // A RegExp with its last own row removed emits an empty object.
    let source = "var r=/a/;delete r.test;JSON.stringify(r)==='{}';";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted, "source={source:?}");
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(2)));
    assert_eq!(
        fields.get(&Value::string("flag")),
        Some(&Value::Bool(true))
    );
}

#[test]
fn json_stringify_borrowed_receiver_throws() {
    let source = "var o={stringify:JSON.stringify};o.stringify({a:1});";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    let status = machine.run();
    let text = format!("{status:?}");
    assert!(
        text.contains("uncaught JavaScript throw"),
        "{text}"
    );
}

#[test]
fn json_stringify_top_level_scalar_dispatch() {
    // Real guest source through the production frontend. The one call site
    // receives dynamically produced primitives from a function parameter, so
    // no source spelling can be folded into a precomputed result.
    let source = "function f(x){return JSON.stringify(x);}\
        var n=0;\
        if(!(f(null)===\"null\"))n=1;\
        if(n===0&&!(f(true)===\"true\"))n=2;\
        if(n===0&&!(f(false)===\"false\"))n=3;\
        n;";
    let (mut machine, _) = function_vm(source, false);
    assert_eq!(
        unboxed_number(&mut machine),
        Value::Float(0.0),
        "top-level null/Boolean JSON text mismatch; source={source:?}"
    );
}

#[test]
fn json_stringify_top_level_undefined_and_number_dispatch() {
    // Missing arguments, explicit undefined, non-finite Numbers and both zero
    // signs all become the JSON token `null` or `0` through the same runtime
    // tags; the values are produced by guest functions, not literal spellings.
    let source = "function f(x){return JSON.stringify(x);}\
        function undef(){return undefined;}\
        function nan(){return 0/0;}\
        function pinf(){return 1/0;}\
        function ninf(){return -1/0;}\
        function zero(){return 0;}\
        function nzero(){return -0;}\
        var n=0;\
        if(!(f(undef())===\"null\"))n=1;\
        if(n===0&&!(JSON.stringify()===\"null\"))n=2;\
        if(n===0&&!(f(nan())===\"null\"))n=3;\
        if(n===0&&!(f(pinf())===\"null\"))n=4;\
        if(n===0&&!(f(ninf())===\"null\"))n=5;\
        if(n===0&&!(f(zero())===\"0\"))n=6;\
        if(n===0&&!(f(nzero())===\"0\"))n=7;\
        n;";
    let (mut machine, _) = function_vm(source, false);
    assert_eq!(
        unboxed_number(&mut machine),
        Value::Float(0.0),
        "top-level undefined/non-finite/zero JSON text mismatch; source={source:?}"
    );
}

#[test]
fn json_stringify_top_level_i32_dynamic_dispatch() {
    // The signed i32 domain crosses the same runtime Number arm at one call
    // site. Text must be decimal with no `.0` or exponent, and the extracted
    // alias must read its first argument instead of a receiver brand.
    let source = "function f(x){return JSON.stringify(x);}\
        var n=0;\
        if(!(f(7)===\"7\"))n=1;\
        if(n===0&&!(f(-7)===\"-7\"))n=2;\
        if(n===0&&!(f(1000)===\"1000\"))n=3;\
        if(n===0&&!(f(-1000000000)===\"-1000000000\"))n=4;\
        if(n===0&&!(f(2147483647)===\"2147483647\"))n=5;\
        if(n===0&&!(f(-2147483648)===\"-2147483648\"))n=6;\
        if(n===0&&!(JSON.stringify(true?123456789:-1)===\"123456789\"))n=7;\
        var s=JSON.stringify;\
        if(n===0&&!(s(99)===\"99\"))n=8;\
        n;";
    let (mut machine, _) = function_vm(source, false);
    assert_eq!(
        unboxed_number(&mut machine),
        Value::Float(0.0),
        "top-level i32/dynamic JSON text mismatch; source={source:?}"
    );
}

#[test]
fn json_stringify_top_level_scalar_extra_arguments() {
    // Every argument expression is evaluated once, left to right, before the
    // scalar dispatch. The tail value is ignored without invoking valueOf or
    // toString, and a throwing head prevents both the tail and stringify.
    let source = "var box={order:\"\",late:0};\
        function head(b){b.order=b.order+\"a\";return 7;}\
        function tail(b){b.order=b.order+\"b\";return {valueOf:function(){throw 99;},toString:function(){throw 98;}};}\
        var n=0;\
        var r=JSON.stringify(head(box),tail(box));\
        if(!(r===\"7\"))n=1;\
        if(n===0&&!(box.order===\"ab\"))n=2;\
        var q=JSON.stringify(null,{valueOf:function(){throw 96;}});\
        if(n===0&&!(q===\"null\"))n=3;\
        if(n===0&&!(box.order===\"ab\"))n=4;\
        function boom(){throw 77;}\
        function late(b){b.late=1;return 1;}\
        var caught=0;\
        try{JSON.stringify(boom(),late(box));}catch(e){if(e===77)caught=1;}\
        if(n===0&&!(caught===1))n=5;\
        if(n===0&&!(box.late===0))n=6;\
        if(n===0&&!(box.order===\"ab\"))n=7;\
        n;";
    let (mut machine, _) = function_vm(source, false);
    assert_eq!(
        unboxed_number(&mut machine),
        Value::Float(0.0),
        "top-level scalar argument evaluation mismatch; source={source:?}"
    );
}

#[test]
fn json_stringify_top_level_scalar_shadowing() {
    // `JSON` is an ordinary global object: a parameter with that name, a
    // same-shape member replacement and a rewritten own method must all win
    // over the builtin, while the restored method keeps the scalar dispatch.
    let source = "var Fake={stringify:function(x){return \"fake\";}};\
        function withParam(JSON){return JSON.stringify(7);}\
        function viaMember(o){return o.stringify(7);}\
        var n=0;\
        if(!(withParam(Fake)===\"fake\"))n=1;\
        if(n===0&&!(viaMember(Fake)===\"fake\"))n=2;\
        var original=JSON.stringify;\
        JSON.stringify=function(){return \"swapped\";};\
        if(n===0&&!(JSON.stringify(7)===\"swapped\"))n=3;\
        JSON.stringify=original;\
        if(n===0&&!(JSON.stringify(7)===\"7\"))n=4;\
        n;";
    let (mut machine, _) = function_vm(source, false);
    assert_eq!(
        unboxed_number(&mut machine),
        Value::Float(0.0),
        "JSON shadowing/replacement mismatch; source={source:?}"
    );
}

#[test]
fn json_stringify_top_level_scalar_extracted_call() {
    // An extracted method value and a function-value parameter both read the
    // first scalar argument. The existing shared `.call`/`.apply` lowering
    // still refuses this builtin method value (documented RED dependency);
    // this slice deliberately does not change that shared adapter.
    let source = "function via(h){return h(7);}\
        var s=JSON.stringify;\
        var n=0;\
        if(!(s(7)===\"7\"))n=1;\
        if(n===0&&!(via(JSON.stringify)===\"7\"))n=2;\
        n;";
    let (mut machine, _) = function_vm(source, false);
    assert_eq!(
        unboxed_number(&mut machine),
        Value::Float(0.0),
        "extracted scalar JSON call form mismatch; source={source:?}"
    );
}

#[test]
fn json_stringify_top_level_string_dispatch() {
    let source = r#"
        function encode(x) { return JSON.stringify(x); }
        var plain = encode("hello" + "/'");
        var empty = encode("");
        var saved = JSON.stringify;
        var extracted = saved("alias");
        var n = 0;
        if (typeof plain !== "string" || plain !== '"hello/\'"') n = n + 1;
        if (typeof empty !== "string" || empty !== '""') n = n + 2;
        if (typeof extracted !== "string" || extracted !== '"alias"') n = n + 4;
        n;
    "#;
    let (mut machine, _) = function_vm(source, false);
    assert_eq!(unboxed_number(&mut machine), Value::Float(0.0));
}

fn json_dense_bool(machine: &mut Vm) {
    assert!(!machine.jit_config().enabled);
    let result = machine.run();
    assert_eq!(
        result.unwrap_or_else(|error| panic!(
            "JSON array run: {error:?} ip={} frames={:?} stack={:?}",
            machine.ip(),
            machine.execution_frames(),
            machine.stack()
        )),
        VmStatus::Halted
    );
    let Some(Value::Map(value)) = machine.stack().last() else {
        panic!("expected boxed Boolean completion");
    };
    assert_eq!(value.get(&Value::string("tag")), Some(&Value::Int(2)));
    assert_eq!(value.get(&Value::string("flag")), Some(&Value::Bool(true)));
    assert_eq!(
        (machine.aot_exec_count(), machine.jit_native_exec_count()),
        (0, 0)
    );
}

#[test]
fn json_stringify_dense_array_runtime_utf16_and_shortening() {
    let source = r#"
        function encode(x) { return JSON.stringify(x); }
        var p = [-0, 0, 2147483647, -2147483648, -0];
        var x = 'é\ud83d\ude00"\\\b\t\n\f\r\x00\x1f';
        var t = [false, null, x, '', '\ud800', '\udc00', x];
        var a = encode(p);
        var b = encode(t);
        p[1] = 7;
        p.length = 2;
        t.length = 6;
        var expected = '[false,null,"é\ud83d\ude00\\\"\\\\\\b\\t\\n\\f\\r\\u0000\\u001f","","\\ud800","\\udc00"';
        var after = encode(t);
        var ok = a === '[0,0,2147483647,-2147483648,0]' && encode(p) === '[0,7]'
            && b === expected + ',"é\ud83d\ude00\\\"\\\\\\b\\t\\n\\f\\r\\u0000\\u001f"]'
            && after === expected + ']';
        var i = 0;
        while (i < expected.length) {
            if (after.charCodeAt(i) !== expected.charCodeAt(i)) ok = false;
            i = i + 1;
        }
        ok;
    "#;
    let mut machine = pd_vm_compat_frontends::compile_javascript_es5_source(source)
        .expect("compile dense runtime arrays");
    assert!(
        machine
            .capture_certification_stats()
            .is_some_and(|s| s.valid)
    );
    // The code-unit loop exercises the full guest charCodeAt call path.
    machine.set_fuel(100_000_000);
    json_dense_bool(&mut machine);
}

#[test]
fn json_stringify_dense_array_runtime_null_normalization() {
    let source = r#"
        function encode(x) {
            try { return JSON.stringify(x); } catch (e) { return e.name; }
        }
        function matches(text, expected) {
            if (text !== expected || text.length !== expected.length) return false;
            var i = 0;
            while (i < expected.length) {
                if (text.charCodeAt(i) !== expected.charCodeAt(i)) return false;
                i = i + 1;
            }
            return true;
        }
        function tagged(missing, nonfinite, negative) {
            return [1, missing, true, nonfinite, null, 'é\ud83d\ude00', negative];
        }
        var packed = [NaN, Infinity, -Infinity, 0, -0];
        var mixed = tagged(undefined, NaN, -Infinity);
        var materialized = new Array(undefined);
        var sparse = new Array(1);
        var ok = sparse.length === 1 && encode(sparse) === 'TypeError';
        if (packed.length !== 5 || !matches(encode(packed), '[null,null,null,0,0]')) ok = false;
        if (mixed.length !== 7 || !matches(encode(mixed), '[1,null,true,null,null,"é\ud83d\ude00",null]')) ok = false;
        if (materialized.length !== 1 || !matches(encode(materialized), '[null]')) ok = false;
        var after = encode([false, 7, null]);
        ok && after === '[false,7,null]';
    "#;
    let mut machine = pd_vm_compat_frontends::compile_javascript_es5_source(source)
        .expect("compile dense array null normalization");
    assert!(
        machine
            .capture_certification_stats()
            .is_some_and(|s| s.valid)
    );
    machine.set_fuel(100_000_000);
    json_dense_bool(&mut machine);
}

#[test]
fn json_stringify_dense_array_nested_runtime() {
    let source = r#"
        function f(x) { return JSON.stringify([x]); }
        function pair(x, y) { return [x, y]; }
        var child = [NaN, -Infinity, 1, true, null, undefined, 'a'];
        f(child) === '[[null,null,1,true,null,null,"a"]]'
            && JSON.stringify(7) === '7'
            && f(new Array(undefined)) === '[[null]]'
            && f([NaN]) === '[[null]]'
            && JSON.stringify(pair(child, child)) === '[[null,null,1,true,null,null,"a"],[null,null,1,true,null,null,"a"]]';
    "#;
    let mut machine = pd_vm_compat_frontends::compile_javascript_es5_source(source)
        .expect("compile nested dense arrays");
    assert!(
        machine
            .capture_certification_stats()
            .is_some_and(|s| s.valid)
    );
    machine.set_fuel(100_000_000);
    json_dense_bool(&mut machine);
}

#[test]
fn json_stringify_dense_array_nested_scope() {
    const PRELUDE: &str = r#"
        function wrap(x) { return [x]; }
        function rejected(x) {
            var typeError = false;
            try { JSON.stringify(x); } catch (e) { typeError = e.name === 'TypeError'; }
            return typeError && JSON.stringify(7) === '7';
        }
    "#;
    let cases = [
        ("cycles", r#"
        var self = wrap(1);
        self[0] = self;
        var a = wrap(null);
        var b = wrap(a);
        a[0] = b;
        var ok = self[0] === self && a[0] === b && b[0] === a;
        if (!rejected(self)) ok = false;
        if (!rejected(a)) ok = false;
        ok;
    "#),
        ("depth and density", r#"
        var ok = rejected(wrap(wrap([1])));
        if (!rejected(wrap(new Array(1)))) ok = false;
        ok;
    "#),
        ("inner element kinds", r#"
        var invalid = [{a: 1}, function() { return 7; }, /a/, new Uint8Array(1)];
        var ok = true;
        var i = 0;
        while (i < invalid.length) {
            if (!rejected(wrap(wrap(invalid[i])))) ok = false;
            i = i + 1;
        }
        ok;
    "#),
    ];
    // Keep the closed-subset compilation cost of each fixture independent.
    for (label, body) in cases {
        let start = std::time::Instant::now();
        let source = format!("{PRELUDE}{body}");
        let mut machine = pd_vm_compat_frontends::compile_javascript_es5_source(&source)
            .unwrap_or_else(|error| panic!("compile nested array scope ({label}): {error}"));
        assert!(
            machine
                .capture_certification_stats()
                .is_some_and(|s| s.valid)
        );
        machine.set_fuel(100_000_000);
        let run = std::time::Instant::now();
        json_dense_bool(&mut machine);
        eprintln!(
            "JSON_NESTED_SCOPE {label}: compile/bind={:?} execution={:?}",
            run - start,
            run.elapsed(),
        );
    }
}

#[test]
fn json_stringify_dense_array_scope_and_argument_evaluation() {
    let source = r#"
        function rejected(x) {
            try { JSON.stringify(x); } catch (error) { return error.name === 'TypeError'; }
            return false;
        }
        function wrap(x) { return [1, x]; }
        var sparse = [1];
        sparse.length = 2;
        var borrowed = {s: JSON.stringify};
        var extracted = JSON.stringify;
        var count = 0;
        var invalid = [function() { return 0; }, 2.5, 2147483648, -2147483649];
        var ok = rejected(sparse) && JSON.stringify(wrap([2])) === '[1,[2]]'
            && JSON.stringify(wrap({})) === '[1,{}]'
            && JSON.stringify({length: 1, '0': 1}) === '{"length":1,"0":1}'
            && rejected(new Uint8Array(1));
        var i = 0;
        while (i < invalid.length) {
            if (!rejected(wrap(invalid[i]))) ok = false;
            i = i + 1;
        }
        try { borrowed.s([1]); } catch (error) { if (error.name === 'TypeError') count = count + 1; }
        try { extracted([1]); } catch (error) { if (error.name === 'TypeError') count = count + 2; }
        var side = 0;
        try { JSON.stringify([1], (side = side + 1, undefined), (side = side + 2, undefined)); }
        catch (error) { if (error.name === 'TypeError') count = count + 4; }
        Object.prototype.toJSON = function() { throw 'unexpected callback'; };
        ok && count === 7 && side === 3 && JSON.stringify([1]) === '[1]' && JSON.stringify(7) === '7';
    "#;
    let mut machine = pd_vm_compat_frontends::compile_javascript_es5_source(source)
        .expect("compile array scope checks");
    assert!(
        machine
            .capture_certification_stats()
            .is_some_and(|s| s.valid)
    );
    machine.set_fuel(100_000_000);
    json_dense_bool(&mut machine);
}

#[test]
fn json_stringify_top_level_scalar_scope_boundary() {
    let source = r#"
        function bad(x) { return JSON.stringify([x]); }
        var n = 0;
        if (bad({a: 1}) !== '[{"a":1}]') throw 'array object result';
        try { JSON.stringify(1.5); } catch (e) { if (e.name === 'TypeError') n = n + 4; }
        try { JSON.stringify(2147483648); } catch (e) { if (e.name === 'TypeError') n = n + 8; }
        try { JSON.stringify(-2147483649); } catch (e) { if (e.name === 'TypeError') n = n + 16; }
        if (JSON.stringify({b: 2}) !== '{"b":2}') throw 'flat object result';
        n;
    "#;
    let (mut machine, _) = function_vm(source, false);
    assert_eq!(unboxed_number(&mut machine), Value::Float(28.0));
}

fn assert_flat_json(source: &str) {
    let mut machine = pd_vm_compat_frontends::compile_javascript_es5_source(source)
        .expect("compile flat object JSON checks");
    assert!(
        machine
            .capture_certification_stats()
            .is_some_and(|s| s.valid)
    );
    machine.set_fuel(100_000_000);
    json_dense_bool(&mut machine);
}

#[test]
fn json_stringify_flat_object_runtime() {
    assert_flat_json(r#"
        function stringify(x) { return JSON.stringify(x); }
        function arrays(x, y) { return {a: x, b: y}; }
        function pair(x, y) { return [x, y]; }
        var mixed = {a: 1, b: 'x', c: true, d: null, e: undefined};
        stringify(mixed) === '{"a":1,"b":"x","c":true,"d":null}'
            && stringify(arrays([1, 2], [])) === '{"a":[1,2],"b":[]}'
            && stringify(pair({a: 1}, {b: 'x'})) === '[{"a":1},{"b":"x"}]'
            && stringify(pair(arrays([undefined, Infinity], []), [7])) === '[{"a":[null,null],"b":[]},[7]]';
    "#);
}

#[test]
fn json_stringify_flat_object_own_rows() {
    assert_flat_json(r#"
        function stringify(x) { return JSON.stringify(x); }
        Object.prototype.toJSON = function() { throw 'unexpected toJSON'; };
        var obj = Object.create({inherited: 1});
        obj.skip = undefined;
        obj.z = 1;
        obj['10'] = 2;
        obj.middle = undefined;
        obj['2'] = 3;
        Object.defineProperty(obj, 'hidden', {value: 7, enumerable: false});
        obj['2'] = 4;
        delete obj['10'];
        obj['10'] = 5;
        var r = /a/;
        var d = new Date(0);
        var emptyDate = stringify(d);
        d.a = 1;
        stringify(obj) === '{"z":1,"2":4,"10":5}'
            && typeof r.test === 'function' && stringify(r) === '{}'
            && emptyDate === '{}' && stringify(d) === '{"a":1}';
    "#);
}

#[test]
fn json_stringify_flat_object_scope_and_recovery() {
    assert_flat_json(r#"
        function stringify(x) { return JSON.stringify(x); }
        function wrap(x) { return [x]; }
        function row(x) { return {a: x}; }
        function rejected(x) {
            try { JSON.stringify(x); } catch (e) { return e.name === 'TypeError'; }
            return false;
        }
        var accessor = {};
        Object.defineProperty(accessor, 'value', {
            get: function() { throw 'unexpected getter'; }, enumerable: true
        });
        var ok = rejected(accessor)
            && rejected(row({b: 1})) && rejected(wrap(wrap({a: 1})))
            && rejected(row(wrap({a: 1}))) && rejected(row(wrap([1])))
            && rejected(row(new Array(1))) && rejected(row(2.5))
            && rejected(row(function() { return 1; }));
        ok && stringify({b: 2}) === '{"b":2}';
    "#);
}

// ---- JSON scalar real-collection observer (test-only) ----
// The plugin delegates the real source to the real JS plugin and only appends
// one call to the existing heap observer after the source has run. Selector 5
// reads the carrier's collection counter, so two otherwise identical programs
// differ only by the guest allocations between the scalar result and its
// readback.

struct JsonScalarGcPlugin;

static JSON_SCALAR_GC_PLUGIN: JsonScalarGcPlugin = JsonScalarGcPlugin;

impl vm::SourcePlugin for JsonScalarGcPlugin {
    fn descriptor(&self) -> vm::SourceFrontendDescriptor {
        vm::SourceFrontendDescriptor {
            id: vm::FrontendId::new("javascript-es5-json-scalar-gc-observer"),
            extensions: &["js"],
            typing_policy: vm::FrontendTypingPolicy::Strict,
            supports_ownership_checking: true,
        }
    }

    fn parse_source(
        &self,
        source: &str,
        context: &vm::SourceFrontendContext<'_>,
    ) -> Result<vm::FrontendIr, vm::ParseError> {
        let mut ir = pd_vm_compat_frontends::JAVASCRIPT_ES5_PLUGIN.parse_source(source, context)?;
        let make = ir
            .functions
            .iter()
            .find(|f| f.name == "__compat_ref_make")
            .map(|f| f.index)
            .ok_or_else(|| {
                helper_completion_rejection("JSON GC observer requires the realm make helper".into())
            })?;
        let mut carriers = Vec::new();
        for stmt in &ir.stmts {
            if let vm::Stmt::Let {
                index,
                declared_schema: None,
                expr: vm::Expr::Call(target, _, args, _, _),
                ..
            } = stmt
                && *target == make
                && args.len() == 1
            {
                carriers.push(*index);
            }
        }
        let [carrier] = carriers.as_slice() else {
            return Err(helper_completion_rejection(format!(
                "JSON GC observer requires exactly one realm carrier, found {}",
                carriers.len()
            )));
        };
        let observe = ir
            .functions
            .iter()
            .find(|f| f.name == "__compat_es5_heap_observe")
            .map(|f| f.index)
            .ok_or_else(|| {
                helper_completion_rejection(
                    "JSON GC observer requires the heap observer helper".into(),
                )
            })?;
        let slot = u16::try_from(ir.locals)
            .map_err(|_| helper_completion_rejection("JSON GC slot space exhausted".into()))?;
        ir.locals += 1;
        ir.stmts.push(vm::Stmt::Let {
            index: slot,
            declared_schema: Some(vm::TypeSchema::Int),
            expr: vm::Expr::Call(
                observe,
                Vec::new(),
                vec![
                    vm::Expr::Var(*carrier),
                    vm::Expr::Int(5),
                    vm::Expr::Int(0),
                ],
                None,
                None,
            ),
            line: 1,
        });
        ir.stmts.push(vm::Stmt::Expr {
            expr: vm::Expr::Var(slot),
            line: 1,
        });
        Ok(ir)
    }
}

fn json_scalar_gc_run(source: &str) -> (bool, i64) {
    json_gc_run(source, 10_000_000)
}

fn json_gc_run(source: &str, fuel: u64) -> (bool, i64) {
    let mut machine = json_observer_vm(
        source,
        fuel,
        &JSON_SCALAR_GC_PLUGIN,
        "javascript-es5-json-scalar-gc-observer",
    );
    assert_eq!(
        machine.run().expect("JSON GC observer run should finish"),
        VmStatus::Halted,
        "JSON GC observer program should halt"
    );
    let stack = machine.stack().to_vec();
    assert!(stack.len() >= 2, "completion plus collection counter");
    let collections = match &stack[stack.len() - 1] {
        Value::Int(n) => *n,
        other => panic!("heap observer must return Int, got {other:?}"),
    };
    let Value::Map(fields) = &stack[stack.len() - 2] else {
        panic!(
            "expected boxed boolean completion, got {:?}",
            stack[stack.len() - 2]
        );
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(2)));
    let flag = match fields.get(&Value::string("flag")) {
        Some(Value::Bool(flag)) => *flag,
        other => panic!("boolean completion must carry a Bool flag, got {other:?}"),
    };
    (flag, collections)
}

fn json_observer_vm(
    source: &str,
    fuel: u64,
    plugin: &'static dyn vm::SourcePlugin,
    id: &'static str,
) -> Vm {
    let catalog = function_catalog();
    let options = vm::CompileSourceFileOptions::new()
        .with_source_plugin(plugin)
        .with_host_api_catalog(std::sync::Arc::clone(&catalog));
    let flavor = vm::SourceFlavor::Plugin(vm::FrontendId::new(id));
    let compilation = vm::compile_source_with_flavor_and_options_with_capture_certification(
        source, flavor, options,
    )
    .expect("JSON GC observer compilation should succeed");
    let mut machine = compilation
        .into_vm()
        .expect("certified compilation should create a source-certified VM");
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..vm::JitConfig::default()
    });
    machine.set_fuel(fuel);
    pd_vm_compat_frontends::runtime::array::initialize_typescript_owned_arrays(
        &mut machine,
        pd_vm_compat_frontends::runtime::array::OwnedArrayLimits::default(),
    )
    .expect("explicit owned-array initialization should succeed");
    let mut registry = HostFunctionRegistry::restricted();
    pd_vm_compat_frontends::runtime::array::typescript_array_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("manual arrays adapters should match the effective catalog");
    pd_vm_compat_frontends::runtime::array::typescript_owned_array_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("owned adapters should match the effective catalog");
    pd_vm_compat_frontends::runtime::array::typescript_array_snapshot_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("snapshot adapter should match the effective catalog");
    pd_vm_compat_frontends::runtime::scalar_math::typescript_scalar_math_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("scalar-math adapter should match the effective catalog");
    pd_vm_compat_frontends::runtime::scalar_error::typescript_error_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("scalar-error adapter should match the effective catalog");
    registry
        .allow_builtin("math::floor")
        .expect("math::floor should be allow-listable");
    registry
        .allow_builtin("math::copysign")
        .expect("math::copysign should be allow-listable");
    registry
        .allow_builtin("bytes::from_utf8")
        .expect("bootstrap strings");
    registry
        .allow_builtin("math::is_finite")
        .expect("numeric guards");
    registry
        .allow_builtin("math::trunc")
        .expect("numeric guards");
    registry
        .allow_builtin("math::powf")
        .expect("numeric guards");
    registry
        .bind_vm_cached(&mut machine)
        .expect("production adapters should bind to this VM");
    machine
}

#[test]
fn json_stringify_top_level_scalar_survives_real_collection() {
    // The churn program allocates 64 objects after the scalar String has been
    // returned and before its text is read again. That crosses the allocation
    // interval, so the collector must trace the String through the live frame
    // and the older object `o`; both readbacks then validate checked handles.
    let baseline = "var s=JSON.stringify(123456789);s===\"123456789\"&&s.length===9;";
    let churn = "var s=JSON.stringify(123456789);var o={a:1};\
        function churn(){var i=0;while(i<64){var t={v:i};i=i+1;}return 0;}\
        churn();\
        s===\"123456789\"&&s.length===9&&JSON.stringify(o)===\"{\\\"a\\\":1}\";";
    let (base_ok, base_collections) = json_scalar_gc_run(baseline);
    let (churn_ok, churn_collections) = json_scalar_gc_run(churn);
    assert!(base_ok, "baseline scalar String must read back; source={baseline:?}");
    assert!(churn_ok, "scalar String/object must survive real collection; source={churn:?}");
    eprintln!(
        "JSON_SCALAR_GC base_collections={base_collections} churn_collections={churn_collections}"
    );
    assert!(
        churn_collections > base_collections,
        "guest object churn must cross a real collection: base={base_collections} churn={churn_collections}"
    );
}

#[test]
fn json_stringify_top_level_string_survives_real_collection() {
    let baseline = r#"var s=JSON.stringify('x\n\x00'); s === '"x\\n\\u0000"' && s.length === 11;"#;
    let churn = r#"
        var s=JSON.stringify('x\n\x00');
        function churn(){var i=0;while(i<64){var t={v:i};i=i+1;}return 0;}
        churn();
        s === '"x\\n\\u0000"' && s.length === 11;
    "#;
    let (base_ok, base_collections) = json_scalar_gc_run(baseline);
    let (churn_ok, churn_collections) = json_scalar_gc_run(churn);
    assert!(
        base_ok && churn_ok,
        "the quoted String must read back exactly"
    );
    eprintln!("JSON_STRING_GC base={base_collections} churn={churn_collections}");
    assert!(churn_collections > base_collections, "churn must collect");
}

#[test]
fn json_stringify_top_level_utf16_survives_real_collection() {
    let baseline = r#"var s=JSON.stringify('\ud800é\ud83d\ude00\udc00');
        s === '"\\ud800é\ud83d\ude00\\udc00"' && s.length === 17;"#;
    let churn = r#"
        var s=JSON.stringify('\ud800é\ud83d\ude00\udc00');
        function churn(){var i=0;while(i<64){var t={v:i};i=i+1;}return 0;}
        churn();
        s === '"\\ud800é\ud83d\ude00\\udc00"' && s.length === 17;
    "#;
    let (base_ok, base_collections) = json_scalar_gc_run(baseline);
    let (churn_ok, churn_collections) = json_scalar_gc_run(churn);
    assert!(
        base_ok && churn_ok,
        "the quoted UTF-16 String must read back exactly"
    );
    eprintln!("JSON_UTF16_GC base={base_collections} churn={churn_collections}");
    assert!(churn_collections > base_collections, "churn must collect");
}

// Build the input at runtime, keeping this separate from the static literal
// size/budget gate. Repeated high surrogates are all unpaired.
const JSON_REPEAT_HIGH_SURROGATE: &str = r#"
    function repeatHigh(n) {
        var s = '', chunk = '\ud800';
        while (n > 0) {
            var bit = n % 2;
            if (bit === 1) s = s + chunk;
            n = (n - bit) / 2;
            if (n > 0) chunk = chunk + chunk;
        }
        return s;
    }
"#;

#[test]
fn json_parse_array_flat_object_survives_real_collection() {
    // Nine results each owning over 8K code units require collection.
    let source = format!(
        r#"{JSON_REPEAT_HIGH_SURROGATE}
        var text = '[{{"first":"live"}},{{"a":["z' + repeatHigh(8191) + '","end"],"last":"done"}},"tail"]';
        var i = 0, saved;
        function check(a) {{
            if (a.length !== 3 || a[0].first !== 'live' || a[1].last !== 'done' || a[2] !== 'tail') throw 'outer array';
            var b = a[1].a;
            if (b.length !== 2 || b[1] !== 'end' || b[0].length !== 8192 ||
                b[0].charCodeAt(0) !== 122 || b[0].charCodeAt(8191) !== 55296) throw 'inner array';
        }}
        while (i < 9) {{
            var a = JSON.parse(text);
            if (i === 0) saved = a;
            check(a);
            i = i + 1;
        }}
        check(saved);
        true;
        "#
    );
    let (ok, collections) = json_gc_run(&source, 200_000_000);
    assert!(ok, "backfilled array elements must survive collection");
    eprintln!("JSON_PARSE_ARRAY_OBJECT_GC collections={collections}");
    assert!(collections > 0, "backfill churn must collect");
}

#[test]
fn json_stringify_top_level_utf16_expansion_near_heap_limit() {
    // The 39,008-cell raw output fits alongside the rooted input and realm.
    // The 8,192-unit input can be built, but its 49,160-cell output fits
    // neither the free extents nor the available growth in Compat's heap.
    let source = format!(
        r#"{JSON_REPEAT_HIGH_SURROGATE}
        var x = repeatHigh(6500);
        if (x.length !== 6500) throw 'input length';
        var s = JSON.stringify(x);
        if (s.length !== 39002) throw 'output length';
        if (s.charCodeAt(0) !== 34) throw 'opening quote';
        if (s.charCodeAt(1) !== 92) throw 'first escape';
        if (s.charCodeAt(38995) !== 92) throw 'last escape';
        s.charCodeAt(39001) === 34;
        "#
    );
    let (ok, collections) = json_gc_run(&source, 100_000_000);
    assert!(ok, "large quoted UTF-16 String width and edges must match");
    eprintln!("JSON_UTF16_NEAR_LIMIT collections={collections}");
}

#[test]
fn json_stringify_top_level_utf16_expansion_quota_is_fatal() {
    // 10,921 escapes + four ASCII units + two quotes need 65,532 units.
    // The String data fits with its own header; the raw header pushes it over.
    let source = format!(
        r#"{JSON_REPEAT_HIGH_SURROGATE}
        var x = repeatHigh(10921) + 'abcd';
        if (x.length !== 10925) throw 'bad input';
        try {{ JSON.stringify(x); }} catch (caught) {{ 1; }}
        "#
    );
    let (mut machine, _) = function_vm(&source, false);
    machine.set_fuel(100_000_000);
    let outcome = machine.run();
    eprintln!("JSON_UTF16_OVER_LIMIT outcome={outcome:?}");
    assert!(
        matches!(outcome, Err(vm::VmError::HostError(message)) if message == "assertion failed")
    );
}

// Test-only instrumentation inserted in completed frontend IR, before Core
// certification. The actual allocator, collector, scanner, and writer run.
struct JsonArrayHeapProbe;
static JSON_ARRAY_HEAP_PROBE: JsonArrayHeapProbe = JsonArrayHeapProbe;
const JSON_ARRAY_HEAP_ID: &str = "javascript-es5-json-array-heap-observer";
const JSON_ARRAY_MEASURED: &str = "JSON array measured before its output preflight";
const JSON_ARRAY_BEGIN: &str = "JSON array reached the output reservation";
const JSON_ARRAY_BEGUN: &str = "JSON array opened a pending String";

impl vm::SourcePlugin for JsonArrayHeapProbe {
    fn descriptor(&self) -> vm::SourceFrontendDescriptor {
        let mut descriptor =
            vm::SourcePlugin::descriptor(&pd_vm_compat_frontends::JAVASCRIPT_ES5_PLUGIN);
        descriptor.id = vm::FrontendId::new(JSON_ARRAY_HEAP_ID);
        descriptor
    }

    fn parse_source(
        &self,
        source: &str,
        context: &vm::SourceFrontendContext<'_>,
    ) -> Result<vm::FrontendIr, vm::ParseError> {
        use vm::{BuiltinFunction as B, Expr as E, Stmt as S, TypeSchema as T};
        fn call(id: u16, args: Vec<E>) -> E {
            E::Call(id, vec![], args, None, None)
        }
        fn expr(expr: E) -> S {
            S::Expr { expr, line: 1 }
        }
        fn assert(cond: E) -> S {
            expr(call(B::Assert.call_index(), vec![cond]))
        }
        fn eq(a: E, b: E) -> E {
            E::Eq(Box::new(a), Box::new(b))
        }
        fn add(a: E, b: i64) -> E {
            E::Add(Box::new(a), Box::new(E::Int(b)))
        }
        fn field(value: E, name: &str) -> E {
            call(
                B::Get.call_index(),
                vec![E::Borrow(Box::new(value)), E::String(name.into())],
            )
        }
        fn set(index: u16, expr: E) -> S {
            S::Assign {
                kind: vm::AssignmentKind::Set,
                index,
                expr,
                line: 1,
            }
        }
        fn assigned(s: &S, target: u16) -> Option<(u16, &[E])> {
            match s {
                S::Assign {
                    index,
                    expr: E::Call(id, _, args, _, _),
                    ..
                } if *id == target => Some((*index, args)),
                _ => None,
            }
        }
        fn element_read(body: &[S], get: u16) -> Option<&[E]> {
            body.iter().find_map(|s| {
                assigned(s, get).map(|(_, args)| args).or_else(|| match s {
                    S::While { body, .. } => element_read(body, get),
                    _ => None,
                })
            })
        }
        fn render_arm(body: &mut Vec<S>, begin: u16, get: u16) -> Option<&mut Vec<S>> {
            if body.iter().any(|s| assigned(s, begin).is_some())
                && element_read(body, get).is_some()
            {
                return Some(body);
            }
            for s in body {
                if let S::IfElse {
                    then_branch,
                    else_branch,
                    ..
                } = s
                {
                    if let Some(block) = render_arm(then_branch, begin, get) {
                        return Some(block);
                    }
                    if let Some(block) = render_arm(else_branch, begin, get) {
                        return Some(block);
                    }
                }
            }
            None
        }
        fn reject_checks(body: &mut Vec<S>, type_error: u16, checks: &[S]) {
            let mut i = 0;
            while i < body.len() {
                if assigned(&body[i], type_error).is_some() {
                    body.splice(i..i, checks.iter().cloned());
                    i += checks.len();
                }
                if let S::IfElse {
                    then_branch,
                    else_branch,
                    ..
                } = &mut body[i]
                {
                    reject_checks(then_branch, type_error, checks);
                    reject_checks(else_branch, type_error, checks);
                }
                i += 1;
            }
        }

        let mut ir = pd_vm_compat_frontends::JAVASCRIPT_ES5_PLUGIN.parse_source(source, context)?;
        let helper = |name: &str| {
            ir.functions
                .iter()
                .find(|f| f.name == name)
                .unwrap_or_else(|| panic!("missing {name}"))
                .index
        };
        let stringify = helper("__compat_es5_json_stringify");
        let begin = helper("__compat_es5_node_begin");
        let publish = helper("__compat_es5_node_publish");
        let observe = helper("__compat_es5_heap_observe");
        let enter = helper("__compat_es5_root_enter");
        let leave = helper("__compat_es5_root_leave");
        let get = helper("__compat_es5_array_get");
        let read = helper("__compat_ref_read");
        let write = helper("__compat_ref_write");
        let checked_base = helper("__compat_es5_checked_base");
        let decode = helper("__compat_es5_decode_int");
        let decode_u32 = helper("__compat_es5_decode_u32");
        let type_error = helper("__compat_es5_new_type_error");
        let imp = ir
            .function_impls
            .get_mut(&stringify)
            .expect("JSON helper body");
        let c = E::Var(imp.param_slots[0]);
        let body = &mut imp.body_stmts;
        let stat = |which| call(observe, vec![c.clone(), E::Int(which), E::Int(0)]);
        let cell = |addr| {
            E::Div(
                Box::new(call(read, vec![c.clone(), addr])),
                Box::new(E::Float(1.0)),
            )
        };
        let slot_int = |value| call(decode, vec![value]);
        let gen_int = |value| call(decode_u32, vec![value]);
        let check = |which, want| assert(eq(stat(which), want));
        let mut declare = |declared_schema, expr| {
            let index = u16::try_from(ir.locals).unwrap();
            ir.locals += 1;
            (
                index,
                S::Let {
                    index,
                    declared_schema: Some(declared_schema),
                    expr,
                    line: 1,
                },
            )
        };

        let at = body
            .iter()
            .position(|s| assigned(s, enter).is_some())
            .expect("one JSON frame");
        let (frame, args) = assigned(&body[at], enter).unwrap();
        assert!(matches!(args, [_, E::Int(4)]));
        let (roots, root_count) = declare(T::Int, stat(4));
        let (debt, debt_at_entry) = declare(T::Int, stat(6));
        let (gc, collections_at_entry) = declare(T::Int, stat(5));
        let root_entry = |i: i64| add(E::Var(frame), 4 + 3 * i);
        body.splice(at..at, [root_count, debt_at_entry, collections_at_entry]);
        body.insert(at + 4, check(4, add(E::Var(roots), 4)));
        let at = body
            .iter()
            .rposition(|s| assigned(s, leave).is_some())
            .expect("common exit");
        body.splice(
            at + 1..at + 1,
            [check(4, E::Var(roots)), check(8, E::Int(0))],
        );
        reject_checks(
            body,
            type_error,
            &[
                check(6, E::Var(debt)),
                check(5, E::Var(gc)),
                check(8, E::Int(0)),
                assert(eq(cell(root_entry(2)), E::Float(0.0))),
            ],
        );

        let render = render_arm(body, begin, get).expect("array render arm owns one output begin");
        let pos = render
            .iter()
            .position(|s| assigned(s, begin).is_some())
            .unwrap();
        let (allocation, args) = assigned(&render[pos], begin).unwrap();
        assert!(matches!(args, [_, _, E::Int(2)]));
        let data_cells = args[1].clone();
        let [_, E::Var(array_base), _] = element_read(render, get).unwrap() else {
            panic!("array read signature")
        };
        let array_base = *array_base;
        let var_type = |v| cell(add(E::Var(array_base), v));
        // Length 3 designates the forced case in this fixture; both arms run
        // the real begin with identical observation checks. The only injected
        // write raises the allocator's actual collection-debt header cell.
        let (force, forced) = declare(T::Bool, E::Bool(false));
        let (after_begin_debt, begun) = declare(T::Int, E::Int(0));
        let (string_slot, slot_local) = declare(T::Number, E::Float(0.0));
        let (string_gen, gen_local) = declare(T::Number, E::Float(0.0));
        let (live, live_local) = declare(T::Int, E::Int(0));
        let mut before = vec![
            check(4, add(E::Var(roots), 4)),
            check(8, E::Int(0)),
            check(6, E::Var(debt)),
            check(5, E::Var(gc)),
            assert(eq(cell(root_entry(0)), E::Float(5.0))),
            assert(eq(cell(root_entry(1)), E::Float(5.0))),
            assert(eq(cell(root_entry(2)), E::Float(0.0))),
            assert(eq(cell(root_entry(3)), E::Float(0.0))),
            set(force, eq(var_type(2), E::Float(3.0))),
            expr(E::String(JSON_ARRAY_MEASURED.into())),
            expr(add(data_cells, 3)),
        ];
        let resolve_array = call(
            checked_base,
            vec![
                c.clone(),
                slot_int(cell(add(root_entry(1), 1))),
                gen_int(cell(add(root_entry(1), 2))),
            ],
        );
        let tagged_string = |slot, generation| {
            call(
                checked_base,
                vec![c.clone(), slot_int(slot), gen_int(generation)],
            )
        };
        before.push(S::IfElse {
            condition: E::Var(force),
            then_branch: vec![
                assert(eq(var_type(0), E::Float(6.0))),
                assert(eq(var_type(6), E::Float(4.0))),
                set(string_slot, var_type(9)),
                set(string_gen, var_type(10)),
                assert(eq(
                    cell(tagged_string(E::Var(string_slot), E::Var(string_gen))),
                    E::Float(2.0),
                )),
                expr(call(write, vec![c.clone(), E::Float(10.0), E::Float(32.0)])),
            ],
            else_branch: vec![],
            line: 1,
        });
        assert!(
            matches!(render[pos - 1], S::Expr { expr: E::Call(id, ..), .. } if id == B::Assert.call_index())
        );
        render.splice(pos - 1..pos - 1, before);
        let at = render
            .iter()
            .position(|s| assigned(s, begin).is_some())
            .unwrap();
        render.insert(at, expr(E::String(JSON_ARRAY_BEGIN.into())));
        let resolve_twice = |off| cell(add(resolve_array.clone(), off));
        let conditional = |yes, no| E::IfElse {
            condition: Box::new(E::Var(force)),
            then_expr: Box::new(yes),
            else_expr: Box::new(no),
        };
        render.splice(
            at + 2..at + 2,
            [
                expr(E::String(JSON_ARRAY_BEGUN.into())),
                check(8, E::Int(1)),
                set(after_begin_debt, stat(6)),
                set(live, stat(0)),
                // Only the small fixture uses this forced callback; other calls
                // can collect naturally when the true shared capacity is tight.
                S::IfElse {
                    condition: E::Lt(Box::new(resolve_twice(2)), Box::new(E::Float(4.0))),
                    then_branch: vec![check(5, conditional(add(E::Var(gc), 1), E::Var(gc)))],
                    else_branch: vec![],
                    line: 1,
                },
                S::IfElse {
                    condition: E::Var(force),
                    then_branch: vec![
                        assert(eq(resolve_twice(9), E::Var(string_slot))),
                        assert(eq(resolve_twice(10), E::Var(string_gen))),
                        assert(eq(
                            cell(tagged_string(E::Var(string_slot), E::Var(string_gen))),
                            E::Float(2.0),
                        )),
                    ],
                    else_branch: vec![],
                    line: 1,
                },
            ],
        );
        let at = render
            .iter()
            .position(|s| assigned(s, publish).is_some())
            .expect("one publish");
        let (_, args) = assigned(&render[at], publish).unwrap();
        assert!(matches!(args, [_, _, _, _, E::Var(f), E::Int(2)] if *f == frame));
        render.splice(
            at + 1..at + 1,
            [
                check(8, E::Int(0)),
                check(6, add(E::Var(after_begin_debt), 1)),
                check(0, add(E::Var(live), 1)),
                check(4, add(E::Var(roots), 4)),
                assert(eq(cell(root_entry(2)), E::Float(4.0))),
                assert(eq(
                    slot_int(cell(add(root_entry(2), 1))),
                    field(E::Var(allocation), "slot"),
                )),
                assert(eq(
                    gen_int(cell(add(root_entry(2), 2))),
                    field(E::Var(allocation), "generation"),
                )),
            ],
        );
        render.splice(
            at..at,
            [
                check(8, E::Int(1)),
                check(6, E::Var(after_begin_debt)),
                check(0, E::Var(live)),
            ],
        );
        body.splice(0..0, [forced, begun, slot_local, gen_local, live_local]);
        Ok(ir)
    }
}

// Locate the object reservation by its post-begin reload of the boxed
// argument, followed immediately by the checked base lookup. The array
// probe above remains pointed at the original array reservation.
struct JsonObjectHeapProbe {
    expect_collection: bool,
}
static JSON_OBJECT_GC_PROBE: JsonObjectHeapProbe = JsonObjectHeapProbe {
    expect_collection: true,
};
static JSON_OBJECT_REJECTION_PROBE: JsonObjectHeapProbe = JsonObjectHeapProbe {
    expect_collection: false,
};
const JSON_OBJECT_HEAP_ID: &str = "javascript-es5-json-object-heap-observer";

impl vm::SourcePlugin for JsonObjectHeapProbe {
    fn descriptor(&self) -> vm::SourceFrontendDescriptor {
        let mut descriptor = JSON_ARRAY_HEAP_PROBE.descriptor();
        descriptor.id = vm::FrontendId::new(JSON_OBJECT_HEAP_ID);
        descriptor
    }

    fn parse_source(
        &self,
        source: &str,
        context: &vm::SourceFrontendContext<'_>,
    ) -> Result<vm::FrontendIr, vm::ParseError> {
        use vm::{BuiltinFunction as B, Expr as E, Stmt as S, TypeSchema as T};
        fn reservation(body: &mut Vec<S>, begin: u16, base: u16) -> Option<(&mut Vec<S>, usize)> {
            if let Some(i) = body.windows(6).position(|stmts| {
                matches!(&stmts[0], S::Assign { expr: E::Call(id, _, args, _, _), .. }
                    if *id == begin && matches!(args.as_slice(), [_, _, E::Int(2)]))
                    && matches!(&stmts[4], S::Assign { expr: E::Var(_), .. })
                    && matches!(&stmts[5], S::Assign { expr: E::Call(id, ..), .. } if *id == base)
            }) {
                return Some((body, i));
            }
            for s in body {
                if let S::IfElse { then_branch, else_branch, .. } = s {
                    if let Some(found) = reservation(then_branch, begin, base) {
                        return Some(found);
                    }
                    if let Some(found) = reservation(else_branch, begin, base) {
                        return Some(found);
                    }
                }
            }
            None
        }
        let mut ir = JSON_ARRAY_HEAP_PROBE.parse_source(source, context)?;
        let helper = |name: &str| ir.functions.iter().find(|f| f.name == name).unwrap().index;
        let stringify = helper("__compat_es5_json_stringify");
        let begin = helper("__compat_es5_node_begin");
        let base = helper("__compat_es5_checked_base");
        let observe = helper("__compat_es5_heap_observe");
        let write = helper("__compat_ref_write");
        let gc = u16::try_from(ir.locals).unwrap();
        let saw_collection = gc + 1;
        ir.locals += 2;
        let imp = ir.function_impls.get_mut(&stringify).unwrap();
        let c = E::Var(imp.param_slots[0]);
        let call = |id, args| E::Call(id, vec![], args, None, None);
        let expr = |expr| S::Expr { expr, line: 1 };
        let assert_eq = |actual, expected| {
            expr(call(
                B::Assert.call_index(),
                vec![E::Eq(Box::new(actual), Box::new(expected))],
            ))
        };
        let stat = |selector| call(observe, vec![c.clone(), E::Int(selector), E::Int(0)]);
        let check = |selector, expected| assert_eq(stat(selector), expected);
        let body = &mut imp.body_stmts;
        let (render, at) = reservation(body, begin, base).expect("object output begin");
        assert!(matches!(render[at - 1], S::Expr { expr: E::Call(id, ..), .. }
            if id == B::Assert.call_index()));
        render.splice(
            at + 1..at + 1,
            [
                check(5, E::Add(Box::new(E::Var(gc)), Box::new(E::Int(1)))),
                check(8, E::Int(1)),
                S::Assign {
                    kind: vm::AssignmentKind::Set,
                    index: saw_collection,
                    expr: E::Bool(true),
                    line: 1,
                },
            ],
        );
        render.splice(
            at - 1..at - 1,
            [
                check(8, E::Int(0)),
                S::Let {
                    index: gc,
                    declared_schema: Some(T::Int),
                    expr: stat(5),
                    line: 1,
                },
                expr(call(write, vec![c, E::Float(10.0), E::Float(32.0)])),
            ],
        );
        // Check the witness at the helper exit; intermediate operand-stack
        // values need not survive the successful return to its caller.
        body.insert(0, S::Let {
            index: saw_collection,
            declared_schema: Some(T::Bool),
            expr: E::Bool(false),
            line: 1,
        });
        body.push(assert_eq(E::Var(saw_collection), E::Bool(self.expect_collection)));
        Ok(ir)
    }
}

fn json_object_heap_vm(source: &str, probe: &'static JsonObjectHeapProbe) -> Vm {
    json_observer_vm(source, 100_000_000, probe, JSON_OBJECT_HEAP_ID)
}

#[test]
fn json_stringify_flat_object_collection_at_output_begin() {
    // The temporary object's dynamic key and child String have no source
    // binding of their own across the stringify call.
    let source = r#"
        function child(x) { return [x + 'tail', 17]; }
        function make(x, value) {
            var obj = {omit: undefined};
            obj[x + '\n'] = value;
            return obj;
        }
        var result = JSON.stringify(make('pre', child('pre')));
        result === '{"pre\\n":["pretail",17]}';
    "#;
    let mut machine = json_object_heap_vm(source, &JSON_OBJECT_GC_PROBE);
    json_dense_bool(&mut machine);
}

#[test]
fn json_stringify_flat_object_late_rejection() {
    let source = format!(
        r#"{JSON_REPEAT_HIGH_SURROGATE}
        function make(prefix, bad) {{ return {{first: prefix, last: bad}}; }}
        function stringify(x) {{ return JSON.stringify(x); }}
        var x = repeatHigh(2731);
        var rejected = false;
        try {{ stringify(make([x, x, x, x], 2.5)); }}
        catch (e) {{ rejected = e.name === 'TypeError'; }}
        rejected && stringify(7) === '7';
    "#
    );
    let mut machine = json_object_heap_vm(&source, &JSON_OBJECT_REJECTION_PROBE);
    json_dense_bool(&mut machine);
}

fn json_array_heap_vm(source: &str) -> Vm {
    let machine = json_observer_vm(
        source,
        100_000_000,
        &JSON_ARRAY_HEAP_PROBE,
        JSON_ARRAY_HEAP_ID,
    );
    assert!(
        machine
            .capture_certification_stats()
            .is_some_and(|s| s.valid)
    );
    machine
}

#[test]
fn json_stringify_dense_array_collection_at_output_begin() {
    let source = r#"
        function make(x, force) {
            if (force) return [x + 'tail', 17, true];
            return [x + 'tail', 17];
        }
        var normal = JSON.stringify(make('pre', false));
        var forced = JSON.stringify(make('pre', true));
        function nested(x, child) { return [x + 'tail', child, true]; }
        var nestedForced = JSON.stringify(nested('pre', make('inner', false)));
        function churn() { var i = 0; while (i < 64) { var o = {a: i}; i = i + 1; } }
        churn();
        normal === '["pretail",17]' && forced === '["pretail",17,true]'
            && nestedForced === '["pretail",["innertail",17],true]';
    "#;
    let mut machine = json_array_heap_vm(source);
    json_dense_bool(&mut machine);
}

#[test]
fn json_stringify_dense_array_capacity_and_late_rejection() {
    let source = format!(
        r#"{JSON_REPEAT_HIGH_SURROGATE}
        var x = repeatHigh(1500);
        var y = JSON.stringify([x, x, x, x]);
        var ok = y.length === 36013 && y.charCodeAt(0) === 91 && y.charCodeAt(36012) === 93;
        var i = 0;
        while (i < 4) {{
            var start = 1 + i * 9003;
            if (y.charCodeAt(start) !== 34 || y.charCodeAt(start + 1) !== 92 || y.charCodeAt(start + 9001) !== 34) ok = false;
            if (i < 3 && y.charCodeAt(start + 9002) !== 44) ok = false;
            i = i + 1;
        }}
        y = null;
        x = repeatHigh(2731);
        var rejected = false;
        try {{ JSON.stringify([x, x, x, x, 2.5]); }} catch (e) {{ rejected = e.name === 'TypeError'; }}
        ok && rejected && JSON.stringify(7) === '7';
    "#
    );
    let mut machine = json_array_heap_vm(&source);
    json_dense_bool(&mut machine);
}

#[test]
fn json_stringify_dense_array_nested_late_rejection() {
    let source = format!(
        r#"{JSON_REPEAT_HIGH_SURROGATE}
        function rejected(a) {{
            var typeError = false;
            try {{ JSON.stringify(a); }} catch (e) {{ typeError = e.name === 'TypeError'; }}
            return typeError && JSON.stringify(7) === '7';
        }}
        function pair(x, y) {{ return [x, y]; }}
        function tail(x, y) {{ return [x, x, x, x, y]; }}
        function wrap(x) {{ return [x]; }}
        var x = repeatHigh(2731);
        var prefix = [x, x, x, x];
        rejected(wrap(tail(x, 2.5))) && rejected(pair(prefix, new Array(1)))
            && rejected(wrap(tail(x, function() {{ return 0; }})))
            && rejected(wrap(tail(x, [1])));
    "#
    );
    let mut machine = json_array_heap_vm(&source);
    json_dense_bool(&mut machine);
    assert!(
        !machine
            .stack()
            .contains(&Value::string(JSON_ARRAY_MEASURED))
    );
    assert!(!machine.stack().contains(&Value::string(JSON_ARRAY_BEGIN)));
}

fn assert_json_array_output_fatal(input_len: i64, payload: &str, raw: i64, opens_reservation: bool) {
    let source = format!(
        r#"{JSON_REPEAT_HIGH_SURROGATE}
        var x = repeatHigh({input_len});
        if (x.length !== {input_len}) throw 'bad input';
        function wrap(a) {{ return [a]; }}
        var caught = false;
        try {{ JSON.stringify({payload}); }} catch (e) {{ caught = true; }}
        caught;
    "#
    );
    let mut machine = json_array_heap_vm(&source);
    let result = machine.run();
    let stack = machine.stack();
    let frames = machine.execution_frames();
    eprintln!(
        "JSON_ARRAY_FATAL input={input_len} outcome={result:?} ip={} frames={frames:?} stack={stack:?}",
        machine.ip()
    );
    assert!(
        matches!(&result, Err(vm::VmError::HostError(s)) if s == "assertion failed"),
        "{result:?}"
    );
    let measured = stack
        .iter()
        .position(|v| *v == Value::string(JSON_ARRAY_MEASURED))
        .expect("constructed and measured the array");
    assert_eq!(stack.get(measured + 1), Some(&Value::Int(raw)));
    assert_eq!(
        stack.contains(&Value::string(JSON_ARRAY_BEGIN)),
        opens_reservation
    );
    assert!(!stack.contains(&Value::string(JSON_ARRAY_BEGUN)));
    if opens_reservation {
        assert!(frames.len() > 2, "refusal must occur inside the allocator");
    }
    assert_eq!(
        (machine.aot_exec_count(), machine.jit_native_exec_count()),
        (0, 0)
    );
}

#[test]
fn json_stringify_dense_array_physical_quota_is_fatal() {
    // The production size accumulator saturates at the first impossible size.
    assert_json_array_output_fatal(2731, "[x, x, x, x]", 65537, false);
}

#[test]
fn json_stringify_dense_array_nested_physical_quota_is_fatal() {
    assert_json_array_output_fatal(2731, "wrap([x, x, x, x])", 65537, false);
}

#[test]
fn json_stringify_dense_array_shared_allocator_refusal_is_fatal() {
    // 65,515 requested cells are below the hard physical cap, but leave only
    // 21 cells, less than even the realm's 80-cell physical prefix.
    assert_json_array_output_fatal(2729, "[x, x, x, x]", 65515, true);
}

#[test]
fn json_parse_inventory_object_field_returns_seven() {
    let source = "JSON.parse(\"{\\\"a\\\":7}\").a;";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
    assert_eq!(fields.get(&Value::string("number")), Some(&Value::Float(7.0)));
}

fn assert_json_parse_box(source: &str, tag: i64, flag: Option<bool>, fuel: u64) {
    let mut machine = pd_vm_compat_frontends::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| panic!("compile {source:?}: {error:?}"));
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(fuel);
    assert_eq!(
        machine
            .run()
            .unwrap_or_else(|error| panic!("run {source:?}: {error:?}")),
        VmStatus::Halted
    );
    assert_eq!(machine.jit_native_exec_count(), 0);
    assert_eq!(machine.aot_exec_count(), 0);
    let actual = machine.stack().last().expect("boxed completion");
    let Value::Map(fields) = actual else {
        panic!("expected boxed guest value from {source:?}, got {actual:?}");
    };
    assert_eq!(
        fields.get(&Value::string("tag")),
        Some(&Value::Int(tag)),
        "{source:?}"
    );
    if let Some(flag) = flag {
        assert_eq!(
            fields.get(&Value::string("flag")),
            Some(&Value::Bool(flag)),
            "{source:?}"
        );
    }
}

#[test]
fn json_parse_top_level_keywords() {
    for (source, tag, flag) in [
        (
            r#"JSON.parse('\v\fnull\f\v')===null?JSON.parse('null'):undefined;"#,
            1,
            None,
        ),
        (
            r#"JSON.parse(' \t\r\ntrue\v\f')===true?JSON.parse('true'):undefined;"#,
            2,
            Some(true),
        ),
        (
            r#"var s='fa'+'lse';JSON.parse('\f\v'+s+'\n\r\t ')===false?JSON.parse('false'):undefined;"#,
            2,
            Some(false),
        ),
    ] {
        assert_json_parse_box(source, tag, flag, 10_000_000);
    }
}

const JSON_PARSE_CANONICAL_NUMBERS: &str = r#"
var p0 = JSON.parse('-0'); p0;
var p1 = JSON.parse('0'); p1;
var p2 = JSON.parse(' \t\r\n\v\f-1.5\f\v\n\r\t '); p2;
var p3 = JSON.parse('1' + '.5'); p3;
var p4 = JSON.parse('-2147483648.000'); p4;
var p5 = JSON.parse('2147483647'); p5;
var p6 = JSON.parse('2147483646.9999999'); p6;
var p7 = JSON.parse('-0.0'); p7;
var p8 = JSON.parse('-1'); p8;
var p9 = JSON.parse('1'); p9;
JSON.parse('0.1');
"#;

const JSON_PARSE_NUMBER_BITS: [u64; 11] = [
    0x8000_0000_0000_0000,
    0x0000_0000_0000_0000,
    0xbff8_0000_0000_0000,
    0x3ff8_0000_0000_0000,
    0xc1e0_0000_0000_0000,
    0x41df_ffff_ffc0_0000,
    0x41df_ffff_ffc0_0000,
    0x8000_0000_0000_0000,
    0xbff0_0000_0000_0000,
    0x3ff0_0000_0000_0000,
    0x3fb9_9999_9999_999a,
];

fn assert_json_parse_number_bits(source: &str, expected: &[u64]) {
    let mut machine = pd_vm_compat_frontends::compile_javascript_es5_source(source)
        .expect("compile JSON numbers");
    assert!(!machine.jit_config().enabled);
    machine.set_fuel(10_000_000);
    assert_eq!(
        machine.run().expect("run canonical JSON numbers"),
        VmStatus::Halted
    );
    assert_eq!(
        (machine.aot_exec_count(), machine.jit_native_exec_count()),
        (0, 0)
    );
    assert_eq!(machine.stack().len(), expected.len());
    for (i, (value, &bits)) in machine.stack().iter().zip(expected).enumerate() {
        let Value::Map(fields) = value else {
            panic!("point {i}: expected a boxed Number, got {value:?}");
        };
        assert_eq!(
            fields.get(&Value::string("tag")),
            Some(&Value::Int(3)),
            "point {i}"
        );
        let Some(Value::Float(actual)) = fields.get(&Value::string("number")) else {
            panic!("point {i}: expected a Float payload, got {value:?}");
        };
        assert_eq!(actual.to_bits(), bits, "point {i}");
    }
}

#[test]
fn json_parse_top_level_canonical_numbers() {
    assert_json_parse_number_bits(JSON_PARSE_CANONICAL_NUMBERS, &JSON_PARSE_NUMBER_BITS);
}

fn assert_json_parse_micro_bits(source: &str, globals: &str, expected: &[u64]) {
    let mqjs = std::path::PathBuf::from(std::env::var_os("MQJS").expect("set MQJS"));
    assert!(mqjs.is_absolute());
    let script = serde_json::to_string(source).expect("encode exact Script");
    let observer = format!(
        r#"
var last = (1, eval)({script});
var values = [{globals}last];
var floats = new Float64Array(1);
var bytes = new Uint8Array(floats.buffer);
floats[0] = 1;
if (bytes[6] !== 240 || bytes[7] !== 63) throw 'unexpected byte order';
var hex = '0123456789abcdef';
for(var i = 0; i < values.length; i++) {{
    if (typeof values[i] !== 'number') throw 'expected Number at ' + i;
    floats[0] = values[i];
    var bits = '';
    for(var j = 7; j >= 0; j--) {{
        var b = bytes[j];
        bits += hex[b >> 4] + hex[b & 15];
    }}
    print(bits);
}}
"#
    );
    let output = std::process::Command::new(mqjs)
        .args(["-e", &observer])
        .output()
        .expect("run pinned mqjs");
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "mqjs {:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let observed = String::from_utf8(output.stdout).expect("mqjs hex output");
    let expected: String = expected
        .iter()
        .map(|bits| format!("{bits:016x}\n"))
        .collect();
    assert_eq!(observed, expected);
    eprintln!("pinned mqjs binary64 bits:\n{observed}");
}

#[test]
#[ignore = "requires bellard/mquickjs at 6d4d7eb6 (MQJS)"]
fn json_parse_top_level_canonical_numbers_match_pinned_micro() {
    assert_json_parse_micro_bits(
        JSON_PARSE_CANONICAL_NUMBERS,
        "p0,p1,p2,p3,p4,p5,p6,p7,p8,p9,",
        &JSON_PARSE_NUMBER_BITS,
    );
    json_parse_top_level_canonical_numbers();
}

const JSON_PARSE_BOUNDED_EXPONENTS: &str = r#"
var p0 = JSON.parse('1e2'); p0;
var p1 = JSON.parse('1e-2'); p1;
var p2 = JSON.parse('\t\v-1E' + '+3\f\r'); p2;
var p3 = JSON.parse('-0e+3'); p3;
var p4 = JSON.parse('2.147483647e9'); p4;
var p5 = JSON.parse('-2.147483648e9'); p5;
var p6 = JSON.parse('9999999999e-9'); p6;
var p7 = JSON.parse('0.123456789e1'); p7;
var p8 = JSON.parse('0e+9'); p8;
JSON.parse('10.0e0');
"#;

const JSON_PARSE_EXPONENT_BITS: [u64; 10] = [
    0x4059_0000_0000_0000,
    0x3f84_7ae1_47ae_147b,
    0xc08f_4000_0000_0000,
    0x8000_0000_0000_0000,
    0x41df_ffff_ffc0_0000,
    0xc1e0_0000_0000_0000,
    0x4023_ffff_fff7_68fa,
    0x3ff3_c0ca_4283_de1b,
    0x0000_0000_0000_0000,
    0x4024_0000_0000_0000,
];

#[test]
fn json_parse_top_level_bounded_exponents() {
    assert_json_parse_number_bits(JSON_PARSE_BOUNDED_EXPONENTS, &JSON_PARSE_EXPONENT_BITS);
}

#[test]
#[ignore = "requires bellard/mquickjs at 6d4d7eb6 (MQJS)"]
fn json_parse_top_level_bounded_exponents_match_pinned_micro() {
    assert_json_parse_micro_bits(
        JSON_PARSE_BOUNDED_EXPONENTS,
        "p0,p1,p2,p3,p4,p5,p6,p7,p8,",
        &JSON_PARSE_EXPONENT_BITS,
    );
    json_parse_top_level_bounded_exponents();
}

const JSON_PARSE_TWO_DIGIT_EXPONENTS: &str = r#"
var p0 = JSON.parse('1e02'); p0;
var p1 = JSON.parse('\t1E' + '-07\r'); p1;
var p2 = JSON.parse('1e00'); p2;
var p3 = JSON.parse('1e-10'); p3;
var p4 = JSON.parse('1.23e-20'); p4;
var p5 = JSON.parse('1.23e-21'); p5;
var p6 = JSON.parse('1e-99'); p6;
var p7 = JSON.parse('-0e+00'); p7;
var p8 = JSON.parse('-0e+99'); p8;
var p9 = JSON.parse('-0e-99'); p9;
var p10 = JSON.parse('2147483647e00'); p10;
var p11 = JSON.parse('214748364.7E+01'); p11;
JSON.parse('-2147483648e00');
"#;

const JSON_PARSE_TWO_DIGIT_EXPONENT_BITS: [u64; 13] = [
    0x4059_0000_0000_0000,
    0x3e7a_d7f2_9abc_af48,
    0x3ff0_0000_0000_0000,
    0x3ddb_7cdf_d9d7_bdbb,
    0x3bcd_0ae4_cf76_7531,
    0x3b97_3bea_3f91_f75a,
    0x2b61_7f7d_4ed8_c33e,
    0x8000_0000_0000_0000,
    0x8000_0000_0000_0000,
    0x8000_0000_0000_0000,
    0x41df_ffff_ffc0_0000,
    0x41df_ffff_ffc0_0000,
    0xc1e0_0000_0000_0000,
];

#[test]
fn json_parse_top_level_two_digit_exponents() {
    assert_json_parse_number_bits(
        JSON_PARSE_TWO_DIGIT_EXPONENTS,
        &JSON_PARSE_TWO_DIGIT_EXPONENT_BITS,
    );
}

#[test]
#[ignore = "requires bellard/mquickjs at 6d4d7eb6 (MQJS)"]
fn json_parse_top_level_two_digit_exponents_match_pinned_micro() {
    assert_json_parse_micro_bits(
        JSON_PARSE_TWO_DIGIT_EXPONENTS,
        "p0,p1,p2,p3,p4,p5,p6,p7,p8,p9,p10,p11,",
        &JSON_PARSE_TWO_DIGIT_EXPONENT_BITS,
    );
    json_parse_top_level_two_digit_exponents();
}

#[test]
fn json_parse_top_level_two_digit_exponent_diagnostics() {
    let source = r#"
var inputs=['1e+','1e+ 02','1e02x','1e002x','1e02\u0000','1e002\u0000'];
for(var i=0;i<inputs.length;i=i+1){
    var rejected=false;
    try{JSON.parse(inputs[i]);}
    catch(e){
        var message=i<2?'invalid number literal':'unexpected character';
        rejected=e.name==='SyntaxError'&&e.message===message;
    }
    if(!rejected)throw inputs[i];
}
true;
"#;
    assert_json_parse_box(source, 2, Some(true), 10_000_000);
}

#[test]
fn json_parse_top_level_two_digit_exponent_limits() {
    let source = r#"
var inputs=['1e002','1e-010','1e999','1e000000000000000000000002',
    '1.e02','01e02','01e02x','00.5',
    '2147483648e00','-2147483649e00','214748364.8e01','-214748364.9e01',
    '0.2147483647e10','-0.2147483648e10'];
for(var i=0;i<inputs.length;i=i+1){
    var rejected=false;
    try{JSON.parse(inputs[i]);}
    catch(e){rejected=e.name==='TypeError'&&e.message==='';}
    if(!rejected)throw inputs[i];
}
true;
"#;
    assert_json_parse_box(source, 2, Some(true), 30_000_000);
}

const JSON_PARSE_INT16_OWNED_LENGTH: &str = r#"
var a = new Int16Array(JSON.parse('01'));
a[0] = JSON.parse('2147483647.');
a.length === 1 && a.byteLength === 2 && a[0] === -1 && JSON.parse('1.') === 1;
"#;

#[test]
fn json_parse_micro_lexemes_feed_owned_int16_array() {
    assert_json_parse_box(JSON_PARSE_INT16_OWNED_LENGTH, 2, Some(true), 10_000_000);
}

const JSON_PARSE_LEADING_ZERO_INTEGERS: &str = r#"
var p0 = JSON.parse('01'); p0;
var p1 = JSON.parse('00'); p1;
var p2 = JSON.parse('\t\v00' + '01\f\r'); p2;
var p3 = JSON.parse('010'); p3;
JSON.parse('0002147483647');
"#;

const JSON_PARSE_LEADING_ZERO_BITS: [u64; 5] = [
    0x3ff0_0000_0000_0000,
    0x0000_0000_0000_0000,
    0x3ff0_0000_0000_0000,
    0x4024_0000_0000_0000,
    0x41df_ffff_ffc0_0000,
];

#[test]
fn json_parse_top_level_bounded_leading_zero_integers() {
    assert_json_parse_number_bits(
        JSON_PARSE_LEADING_ZERO_INTEGERS,
        &JSON_PARSE_LEADING_ZERO_BITS,
    );
}

const JSON_PARSE_TRAILING_DOT_INTEGERS: &str = r#"
var p0 = JSON.parse('1.'); p0;
var p1 = JSON.parse('-1.'); p1;
var p2 = JSON.parse(' \t\r\n\v\f-0' + '.\f\v\n\r\t '); p2;
var p3 = JSON.parse('0.'); p3;
var p4 = JSON.parse('2147483647.'); p4;
JSON.parse('-2147483648.');
"#;

const JSON_PARSE_TRAILING_DOT_BITS: [u64; 6] = [
    0x3ff0_0000_0000_0000,
    0xbff0_0000_0000_0000,
    0x8000_0000_0000_0000,
    0x0000_0000_0000_0000,
    0x41df_ffff_ffc0_0000,
    0xc1e0_0000_0000_0000,
];

#[test]
fn json_parse_top_level_bounded_trailing_dot_integers() {
    assert_json_parse_number_bits(
        JSON_PARSE_TRAILING_DOT_INTEGERS,
        &JSON_PARSE_TRAILING_DOT_BITS,
    );
}

#[test]
#[ignore = "requires bellard/mquickjs at 6d4d7eb6 (MQJS)"]
fn json_parse_top_level_bounded_micro_lexemes_match_pinned_micro() {
    assert_json_parse_micro_bits(
        JSON_PARSE_LEADING_ZERO_INTEGERS,
        "p0,p1,p2,p3,",
        &JSON_PARSE_LEADING_ZERO_BITS,
    );
    assert_json_parse_micro_bits(
        JSON_PARSE_TRAILING_DOT_INTEGERS,
        "p0,p1,p2,p3,p4,",
        &JSON_PARSE_TRAILING_DOT_BITS,
    );
    json_parse_top_level_bounded_leading_zero_integers();
    json_parse_top_level_bounded_trailing_dot_integers();
}

#[test]
fn json_parse_top_level_bounded_micro_lexeme_collection() {
    let baseline = r#"
        var leading = '0' + '10';
        var trailing = '-0' + '.';
        JSON.parse(leading) === 10 && 1 / JSON.parse(trailing) === -Infinity;
    "#;
    let churn = r#"
        var leading = '0' + '10';
        var trailing = '-0' + '.';
        function churn() {
            var i = 0;
            while (i < 64) { var t = {v:i}; i = i + 1; }
            return 0;
        }
        churn();
        JSON.parse(leading) === 10 && 1 / JSON.parse(trailing) === -Infinity;
    "#;
    let (base_ok, base_collections) = json_scalar_gc_run(baseline);
    let (churn_ok, churn_collections) = json_scalar_gc_run(churn);
    assert!(
        base_ok && churn_ok,
        "both dynamic inputs must retain their values"
    );
    eprintln!("JSON_MICRO_LEXEME_GC base={base_collections} churn={churn_collections}");
    assert!(churn_collections > base_collections, "churn must collect");
}

#[test]
fn json_parse_top_level_bounded_micro_lexeme_limits() {
    let source = r#"
var inputs=['-01','-00','00.','00.5','01e2','1.e2',
    '0002147483648','2147483648.','-2147483649.'];
for(var i=0;i<inputs.length;i=i+1){
    var rejected=false;
    try{JSON.parse(inputs[i]);}
    catch(e){rejected=e.name==='TypeError';}
    if(!rejected) throw inputs[i];
}
true;
"#;
    // These valid Micro numbers are outside the frontend's bounded slice.
    assert_json_parse_box(source, 2, Some(true), 10_000_000);
}

#[test]
fn json_parse_top_level_exponent_collection() {
    let baseline = "var s='-0'+'e+3';1 / JSON.parse(s) === -Infinity;";
    let churn = r#"
        var s = '-0' + 'e+3';
        function churn() {
            var i = 0;
            while (i < 64) { var t = {v:i}; i = i + 1; }
            return 0;
        }
        churn();
        1 / JSON.parse(s) === -Infinity;
    "#;
    let (base_ok, base_collections) = json_scalar_gc_run(baseline);
    let (churn_ok, churn_collections) = json_scalar_gc_run(churn);
    assert!(
        base_ok && churn_ok,
        "dynamic exponent String must parse to -0"
    );
    eprintln!("JSON_EXPONENT_GC base={base_collections} churn={churn_collections}");
    assert!(churn_collections > base_collections, "churn must collect");
}

#[test]
fn json_parse_malformed_keywords_throw_syntax_error() {
    let source = r#"
var inputs=['',' \t\v\f\r\n','nul','truex','false false',' TRUE ','tr ue','\u00a0null','false\u0000'];
var hits=0;var i=0;
while(i<inputs.length){
    try{JSON.parse(inputs[i]);}
    catch(e){if(e.name==='SyntaxError'&&e.message==='unexpected character'){hits=hits+1;}}
    i=i+1;
}
hits===9;
"#;
    assert_json_parse_box(source, 2, Some(true), 10_000_000);
}

const JSON_PARSE_MALFORMED_NUMBERS: &str = r#"
var inputs=[' - ', '1e', '1e+', '1x', '1e2x', '1e2\u0000', '1e+ 2', '.5', '+1', '0x1'];
var hits=0;var i=0;
while(i<inputs.length){
    try{JSON.parse(inputs[i]);}
    catch(e){
        var malformed=i<3||i===6;
        var message=malformed?'invalid number literal':'unexpected character';
        if(e.name==='SyntaxError'&&e.message===message){hits=hits+1;}
    }
    i=i+1;
}
hits===inputs.length;
"#;

#[test]
fn json_parse_malformed_numeric_prefix_throws_syntax_error() {
    assert_json_parse_box(JSON_PARSE_MALFORMED_NUMBERS, 2, Some(true), 10_000_000);
}

#[test]
fn json_parse_preserves_exact_object_and_call_boundaries() {
    let source = r#"
var s='{"a":'+7+'}';var a=JSON.parse(s);var b=JSON.parse(s);
if(JSON.parse(' {"a":7}').a!==7)throw 'padded object';
var text='"true"';var parsed=JSON.parse(text);
if(parsed!=='true')throw 'top-level JSON string';
if(typeof parsed!=='string')throw 'top-level JSON string type';
if(parsed.length!==4)throw 'top-level JSON string length';
if(parsed.charCodeAt(0)!==0x0074)throw 'top-level JSON string unit 0';
if(parsed.charCodeAt(1)!==0x0072)throw 'top-level JSON string unit 1';
if(parsed.charCodeAt(2)!==0x0075)throw 'top-level JSON string unit 2';
if(parsed.charCodeAt(3)!==0x0065)throw 'top-level JSON string unit 3';
if(JSON.parse('1e00')!==1)throw 'zero exponent';
if(JSON.parse('1e-10')!==0.0000000001)throw 'negative exponent';
var one = JSON.parse('[1]');
if (!Array.isArray(one) || one.length !== 1 || one[0] !== 1) throw 'singleton array';
var inputs=['-.5','-.5e2','1e309',
    '2.147483648e9','-2.147483649e9','21474836470e-1','0.1234567890e1',
    '2147483648','-2147483649','2147483647.000000000000000001','-2147483648.000000000000000001'];
var hits=0;var i=0;
while(i<inputs.length){
    try{JSON.parse(inputs[i]);}
    catch(e){if(e.name==='TypeError'&&e.message===''){hits=hits+1;}}
    i=i+1;
}
var other={parse:JSON.parse};
try{JSON.parse(text,null);}catch(extra){if(extra.name==='TypeError'&&extra.message===''){hits=hits+1;}}
try{JSON.parse(true);}catch(type){if(type.name==='TypeError'&&type.message===''){hits=hits+1;}}
try{JSON.parse();}catch(missing){if(missing.name==='TypeError'&&missing.message===''){hits=hits+1;}}
try{other.parse(text);}catch(receiver){if(receiver.name==='TypeError'&&receiver.message===''){hits=hits+1;}}
a!==b&&a.a===7&&b.a===7&&hits===inputs.length+4;
"#;
    // This fixture constructs and catches a managed error for each refusal.
    assert_json_parse_box(source, 2, Some(true), 30_000_000);
}

#[test]
fn json_parse_repeated_errors_preserve_caught_values() {
    let source = r#"
var first;var ok=true;var i=0;
while(i<100){
    try{JSON.parse('falsex');ok=false;}
    catch(e){
        if(i===0){first=e;}
        else if(e===first){ok=false;}
    }
    i=i+1;
}
ok&&first.name==='SyntaxError'&&first.message==='unexpected character';
"#;
    assert_json_parse_box(source, 2, Some(true), 100_000_000);
}

#[test]
fn object_get_own_property_descriptor_inventory_value_returns_one() {
    let source = "Object.getOwnPropertyDescriptor({a:1},\"a\").value;";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
    assert_eq!(fields.get(&Value::string("number")), Some(&Value::Float(1.0)));
}

#[test]
fn date_constructor_inventory_epoch_time_returns_zero() {
    // D: Compat preserves this extension. Fixed Micro has no getTime and
    // throws TypeError for the identical source; this is not a shared case.
    let source = "new Date(0).getTime();";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
    assert_eq!(fields.get(&Value::string("number")), Some(&Value::Float(0.0)));
}

#[test]
fn date_number_value_of_receiver_and_shadow() {
    assert_eq!(date_number_completion(r#"
        var a = new Date(1.9), b = new Date(-2.5);
        var proto = Object.getPrototypeOf(a), method = proto.valueOf;
        if (method.length !== 0) throw "wrong length";
        if (typeof method.call(a) !== "number") throw "wrong result type";
        if (method.call(a, 7, 8) !== 1.9) throw "wrong first receiver";
        if (method.call(b) !== -2.5) throw "wrong second receiver";
        if (typeof a.getTime !== "undefined") throw "legacy method on numeric Date";
        if (a.hasOwnProperty("\u0000")) throw "named time slot";
        var error = new Error("boom");
        if (error.message !== "boom") throw "message before call";
        var caught = false;
        try { method.call(error); } catch (err) { caught = err.name === "TypeError"; }
        if (!caught) throw "Error receiver accepted";
        if (error.message !== "boom") throw "message after call";
        caught = false;
        try { method.call({}); } catch (err) { caught = err.name === "TypeError"; }
        if (!caught) throw "ordinary receiver accepted";
        caught = false;
        try { method.call(Object.create(proto)); } catch (err) { caught = err.name === "TypeError"; }
        if (!caught) throw "inherited Date brand";
        a.valueOf = function () { return 7; };
        if (a.valueOf() !== 7) throw "own property did not shadow method";
        method.call(a);
    "#).to_bits(), 1.9_f64.to_bits());
}

#[test]
fn date_number_actual_once_and_abrupt() {
    assert_eq!(date_number_completion(r#"
        var count = 0, value = 3.5;
        var d = new Date((count += 1, value + count));
        if (count !== 1) throw "actual evaluated more than once";
        if (d.valueOf() !== 4.5) throw "actual value not used";
        var original = {}, seen = false, result = d;
        function fail(value) { throw value; }
        try { result = new Date((fail(original), 3.5)); } catch (err) { seen = err === original; }
        if (!seen) throw "lost original abrupt value";
        if (result !== d) throw "committed abrupt result";
        result.valueOf();
    "#).to_bits(), 4.5_f64.to_bits());
}

#[test]
fn date_value_of_epoch_returns_positive_zero() {
    assert_date_value_of_zero("new Date(0).valueOf();");
}

#[test]
fn date_number_plain_call_receiver_and_shadow() {
    assert_eq!(date_number_completion(r#"
        var a = Date(1.9), b = Date(-2.5);
        var proto = Object.getPrototypeOf(a), method = proto.valueOf;
        if (method.length !== 0) throw "wrong length";
        if (typeof method.call(a) !== "number") throw "wrong result type";
        if (method.call(a, 7, 8) !== 1.9) throw "wrong first receiver";
        if (method.call(b) !== -2.5) throw "wrong second receiver";
        if (typeof a.getTime !== "undefined") throw "legacy method on numeric Date";
        if (a.hasOwnProperty("\u0000")) throw "named time slot";
        var error = new Error("boom");
        if (error.message !== "boom") throw "message before call";
        var caught = false;
        try { method.call(error); } catch (err) { caught = err.name === "TypeError"; }
        if (!caught) throw "Error receiver accepted";
        if (error.message !== "boom") throw "message after call";
        caught = false;
        try { method.call({}); } catch (err) { caught = err.name === "TypeError"; }
        if (!caught) throw "ordinary receiver accepted";
        caught = false;
        try { method.call(Object.create(proto)); } catch (err) { caught = err.name === "TypeError"; }
        if (!caught) throw "inherited Date brand";
        a.valueOf = function () { return 7; };
        if (a.valueOf() !== 7) throw "own property did not shadow method";
        method.call(a);
    "#).to_bits(), 1.9_f64.to_bits());
    eprintln!("DATE_PLAIN_CALL_RECEIVER bits=3ffe666666666666");
}

#[test]
fn date_number_plain_call_actual_once_and_abrupt() {
    assert_eq!(
        date_number_completion(
            r#"
        var count = 0, value = 3.5;
        var d = Date((count += 1, value + count));
        if (count !== 1) throw "actual evaluated more than once";
        if (d.valueOf() !== 4.5) throw "actual value not used";
        var original = {}, seen = false, result = d;
        function fail(value) { throw value; }
        try { result = Date((fail(original), 3.5)); } catch (err) { seen = err === original; }
        if (!seen) throw "lost original abrupt value";
        if (result !== d) throw "committed abrupt result";
        result.valueOf();
    "#
        )
        .to_bits(),
        4.5_f64.to_bits()
    );
    eprintln!("DATE_PLAIN_CALL_ABRUPT bits=4012000000000000");
}

#[test]
fn date_value_of_is_inherited_and_checks_the_actual_receiver() {
    assert_date_value_of_zero(
        r#"
        var date = new Date(0);
        var proto = Object.getPrototypeOf(date);
        var method = proto.valueOf;
        if (!proto.hasOwnProperty("valueOf")) throw "prototype row missing";
        if (date.hasOwnProperty("valueOf")) throw "unexpected own row";
        if (typeof method !== "function") throw "not a method";
        if (method.length !== 0) throw "wrong length";
        var fake = Object.create(proto);
        var caught = false;
        try { method.call(fake); } catch (err) { caught = err.name === "TypeError"; }
        if (!caught) throw "prototype inheritance conferred Date brand";
        date.valueOf = function () { return 7; };
        if (date.valueOf() !== 7) throw "own property did not shadow method";
        method.call(date, 42);
    "#,
    );
}

#[test]
fn date_prevent_extensions_preserves_brand() {
    assert_date_value_of_zero(
        r#"
        var date = new Date(0);
        var method = Object.getPrototypeOf(date).valueOf;
        Object.preventExtensions(date);
        if (Object.isExtensible(date) !== false) throw "Date is still extensible";
        var caught = false;
        try { method.call(Object.create(Object.getPrototypeOf(date))); }
        catch (err) { caught = err.name === "TypeError"; }
        if (!caught) throw "prototype inheritance conferred Date brand";
        method.call(date);
    "#,
    );
}

fn assert_date_value_of_zero(source: &str) {
    assert_eq!(date_number_completion(source).to_bits(), 0.0_f64.to_bits());
}

fn date_number_completion(source: &str) -> f64 {
    let mut machine =
        pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
            .unwrap_or_else(|error| panic!("Date source {source:?} refused: {error:?}"));
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(
        machine.run().expect("run the Date valueOf script"),
        VmStatus::Halted
    );
    let Some(Value::Map(fields)) = machine.stack().last() else {
        panic!(
            "expected boxed Number completion, got {:?}",
            machine.stack()
        );
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
    let Some(Value::Float(number)) = fields.get(&Value::string("number")) else {
        panic!("expected Float payload, got {fields:?}");
    };
    *number
}

#[test]
fn function_extra_argument_inventory_returns_seven() {
    let source = "function f(){return 7;}f(1);";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
    assert_eq!(fields.get(&Value::string("number")), Some(&Value::Float(7.0)));
}

#[test]
fn function_hoist_inventory_call_before_declaration_returns_seven() {
    let source = "f();function f(){return 7;}";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
    assert_eq!(fields.get(&Value::string("number")), Some(&Value::Float(7.0)));
}

#[test]
fn unicode_surrogate_inventory_not_equal_replacement() {
    let source = "\"\\uD800\"===\"\\uFFFD\";";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(2)));
    assert_eq!(fields.get(&Value::string("flag")), Some(&Value::Bool(false)));
}

#[test]
fn arguments_index_inventory_returns_seven() {
    let source = "function f(){return arguments[0];} f(7);";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
    assert_eq!(fields.get(&Value::string("number")), Some(&Value::Float(7.0)));
}

#[test]
fn string_numeric_subtraction_inventory_returns_one() {
    let source = "\"2\"-1;";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
    assert_eq!(fields.get(&Value::string("number")), Some(&Value::Float(1.0)));
}

#[test]
fn number_wrapping_bitshift_inventory_returns_one() {
    let source = "1>>>0;";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
    assert_eq!(fields.get(&Value::string("number")), Some(&Value::Float(1.0)));
}

#[test]
fn regexp_literal_inventory_global_compiles() {
    let source = "/a/g;";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert!(
        fields.get(&Value::string("ref_slot")).is_some(),
        "regexp inventory value={value:?}"
    );
    assert_ne!(fields.get(&Value::string("tag")), Some(&Value::Int(2)));
    assert_ne!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
}

#[test]
fn ordinary_object_identity_inventory_is_false() {
    let source = "({a:1})===({a:1});";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(2)));
    assert_eq!(fields.get(&Value::string("flag")), Some(&Value::Bool(false)));
}

#[test]
fn object_prototype_tostring_inventory_is_function() {
    let source = "({}).toString;";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert!(
        fields.get(&Value::string("ref_slot")).is_some(),
        "toString inventory value={value:?}"
    );
    assert_ne!(fields.get(&Value::string("tag")), Some(&Value::Int(2)));
    assert_ne!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
}

#[test]
fn for_in_inventory_returns_seven() {
    let source = "for(var k in {a:1}){} 7;";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
    assert_eq!(fields.get(&Value::string("number")), Some(&Value::Float(7.0)));
}

#[test]
fn switch_inventory_returns_seven() {
    let source = "switch(1){case 1: 7; break; default: 8;}";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
    assert_eq!(fields.get(&Value::string("number")), Some(&Value::Float(7.0)));
}

#[test]
fn try_catch_inventory_returns_seven() {
    let source = "try{throw 1;}catch(e){7;}";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
    assert_eq!(fields.get(&Value::string("number")), Some(&Value::Float(7.0)));
}

#[test]
fn new_object_inventory_compiles() {
    let source = "new Object();";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!(
                "production compilation refused; guest_invocations=0 source={source:?} error={error:?}"
            )
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert!(
        fields.get(&Value::string("ref_slot")).is_some(),
        "new Object inventory value={value:?}"
    );
    assert_ne!(fields.get(&Value::string("tag")), Some(&Value::Int(2)));
    assert_ne!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
}

#[test]
fn new_error_inventory_compiles() {
    let source = "new Error(\"boom\");";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!("production compilation refused; guest_invocations=0 source={source:?} error={error:?}")
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert!(fields.get(&Value::string("ref_slot")).is_some(), "new Error inventory value={value:?}");
    assert_ne!(fields.get(&Value::string("tag")), Some(&Value::Int(2)));
    assert_ne!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
}

#[test]
fn new_error_message_and_inherited_name_are_preserved() {
    for source in [
        "(new Error(\"boom\")).message===\"boom\";",
        "(new Error(\"boom\")).name===\"Error\";",
    ] {
        let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
            .unwrap_or_else(|error| panic!("production compilation refused; guest_invocations=0 source={source:?} error={error:?}"));
        machine.set_jit_config(vm::JitConfig { enabled: false, ..*machine.jit_config() });
        machine.set_fuel(10_000_000);
        assert_eq!(machine.run().expect("guest run"), VmStatus::Halted, "source={source}");
        let value = machine.stack().last().expect("completion").clone();
        let Value::Map(fields) = &value else {
            panic!("expected boxed completion, source={source} value={value:?}");
        };
        assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(2)), "source={source}");
        assert_eq!(fields.get(&Value::string("flag")), Some(&Value::Bool(true)), "source={source}");
    }
}

#[test]
fn new_error_unsupported_constructor_inputs_stay_refused() {
    for source in [
        "new Error();",
        "new Error(1);",
        "var Error=1;new Error(\"boom\");",
    ] {
        match pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source) {
            Ok(_) => panic!("unsupported constructor was admitted, source={source}"),
            Err(error) => assert!(
                format!("{error:?}").contains("unsupported JavaScript ES5 P0 primitive expression"),
                "unexpected refusal source={source} error={error:?}"
            ),
        }
    }
}

#[test]
fn throw_new_error_inventory_reports_uncaught_throw() {
    let source = "throw new Error(\"boom\");";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| panic!("production compilation refused; guest_invocations=0 source={source:?} error={error:?}"));
    machine.set_jit_config(vm::JitConfig { enabled: false, ..*machine.jit_config() });
    machine.set_fuel(10_000_000);
    let error = machine.run().expect_err("uncaught throw must not halt normally");
    let vm::VmError::HostError(message) = error else {
        panic!("expected uncaught guest throw host boundary, got {error:?}");
    };
    assert_eq!(message, "uncaught JavaScript throw");
}

#[test]
fn regexp_test_supported_inputs_have_runtime_results() {
    for (source, expected) in [
        ("/a/.test(\"b\");", false),
        ("/a/.test(\"ba\");", true),
        ("var r=/a/;r.test(\"a\");", true),
    ] {
        let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
            .unwrap_or_else(|error| panic!("production compilation refused; guest_invocations=0 source={source:?} error={error:?}"));
        machine.set_jit_config(vm::JitConfig { enabled: false, ..*machine.jit_config() });
        machine.set_fuel(10_000_000);
        assert_eq!(machine.run().expect("guest run"), VmStatus::Halted, "source={source}");
        let value = machine.stack().last().expect("completion").clone();
        let Value::Map(fields) = &value else {
            panic!("expected boxed completion source={source} value={value:?}");
        };
        assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(2)), "source={source}");
        assert_eq!(fields.get(&Value::string("flag")), Some(&Value::Bool(expected)), "source={source}");
    }
}

#[test]
fn regexp_test_borrowed_method_rejects_plain_receiver() {
    let source = "var r=/a/;var o={test:r.test};var caught=0;try{o.test(\"a\");}catch(e){caught=1;}caught===1;";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| panic!("production compilation refused; guest_invocations=0 source={source:?} error={error:?}"));
    machine.set_jit_config(vm::JitConfig { enabled: false, ..*machine.jit_config() });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(2)));
    assert_eq!(fields.get(&Value::string("flag")), Some(&Value::Bool(true)));
}

#[test]
fn regexp_test_argument_mutation_preserves_callee() {
    let source = "var r=/a/;var caught=0;try{caught=r.test(r.extra=\"a\")===true?0:1;}catch(e){caught=2;}caught===0;";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| panic!("production compilation refused; guest_invocations=0 source={source:?} error={error:?}"));
    machine.set_jit_config(vm::JitConfig { enabled: false, ..*machine.jit_config() });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(2)));
    assert_eq!(fields.get(&Value::string("flag")), Some(&Value::Bool(true)));
}

#[test]
fn regexp_test_short_key_plain_receiver_throws() {
    let source = "var r=/a/;var o={t:r.test};var caught=0;try{o.t(\"a\");}catch(e){caught=1;}caught===1;";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| panic!("production compilation refused; guest_invocations=0 source={source:?} error={error:?}"));
    machine.set_jit_config(vm::JitConfig { enabled: false, ..*machine.jit_config() });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(2)));
    assert_eq!(fields.get(&Value::string("flag")), Some(&Value::Bool(true)));
}

#[test]
fn regexp_literal_static_requests_enforce_cell_budget() {
    // Compile-only: every literal requests key, method, object and private ENV.
    // This must be refused by the existing static cell precheck, not deferred
    // to a guest resource failure. No VM is run and no limit is changed.
    let source = "/a/;".repeat(1024);
    match pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(&source) {
        Ok(_) => panic!("RegExp allocation requests must exceed the static cell budget"),
        Err(error) => assert!(
            error.to_string().contains("realm initialization exceeds the 65536 cell budget"),
            "expected the precise static cell-budget refusal, got {error:?}"
        ),
    }
}

#[test]
fn regexp_non_global_literal_static_requests_enforce_cell_budget() {
    // Compile-only boundary measured through this exact entry point. The
    // admitted `/a/` helper allocates fourteen nodes per literal (six Strings,
    // five functions, the four-row prototype, the seven-cell instance and the
    // three-entry environment = 160 cells) and the realm adds its one shared
    // setter index; the static precheck also charges three raw header cells per
    // node and the directory pages. N = 198 bare repetitions is the largest
    // count this realm accepts; N + 1 must be refused by the same precise
    // 65536-cell text. No limit is raised and no VM runs.
    const N: usize = 198;
    let accepted = "/a/;".repeat(N);
    assert_eq!(accepted.matches("/a/").count(), N);
    match pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(&accepted) {
        Ok(_) => {}
        Err(error) => panic!("{N} non-global literals must fit the cell budget: {error:?}"),
    }
    match pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(&"/a/;".repeat(N + 1)) {
        Ok(_) => panic!("non-global RegExp allocation requests must exceed the static cell budget"),
        Err(error) => assert!(
            error
                .to_string()
                .contains("realm initialization exceeds the 65536 cell budget"),
            "expected the precise static cell-budget refusal at N + 1, got {error:?}"
        ),
    }
}

#[test]
fn regexp_global_literal_static_requests_enforce_cell_budget() {
    // The admitted `/a/g` helper allocates fourteen nodes per literal
    // (six Strings, five functions, the four-row prototype, the seven-cell
    // instance and the four-entry environment). The same 65536-cell precheck
    // must refuse 1024 of them at compile time; no limit is raised and no VM
    // runs.
    let source = "/a/g;".repeat(1024);
    match pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(&source) {
        Ok(_) => panic!("global RegExp allocation requests must exceed the static cell budget"),
        Err(error) => assert!(
            error.to_string().contains("realm initialization exceeds the 65536 cell budget"),
            "expected the precise static cell-budget refusal, got {error:?}"
        ),
    }
}

#[test]
fn has_own_property_inventory_returns_true() {
    let source = "({a:1}).hasOwnProperty(\"a\");";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| panic!("production compilation refused; guest_invocations=0 source={source:?} error={error:?}"));
    machine.set_jit_config(vm::JitConfig { enabled: false, ..*machine.jit_config() });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(2)));
    assert_eq!(fields.get(&Value::string("flag")), Some(&Value::Bool(true)));
}

#[test]
fn regexp_test_inventory_returns_true() {
    let source = "/a/.test(\"a\");";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| panic!("production compilation refused; guest_invocations=0 source={source:?} error={error:?}"));
    machine.set_jit_config(vm::JitConfig { enabled: false, ..*machine.jit_config() });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(2)));
    assert_eq!(fields.get(&Value::string("flag")), Some(&Value::Bool(true)));
}

#[test]
fn sparse_array_inventory_length_returns_three() {
    let source = "[1,,3].length;";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| panic!("production compilation refused; guest_invocations=0 source={source:?} error={error:?}"));
    machine.set_jit_config(vm::JitConfig { enabled: false, ..*machine.jit_config() });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
    assert_eq!(fields.get(&Value::string("number")), Some(&Value::Float(3.0)));
}

#[test]
fn duplicate_object_key_inventory_returns_seven() {
    let source = "({a:1,a:7}).a;";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| panic!("production compilation refused; guest_invocations=0 source={source:?} error={error:?}"));
    machine.set_jit_config(vm::JitConfig { enabled: false, ..*machine.jit_config() });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
    assert_eq!(fields.get(&Value::string("number")), Some(&Value::Float(7.0)));
}

#[test]
fn numeric_object_key_inventory_compiles() {
    let source = "({1:7});";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| panic!("production compilation refused; guest_invocations=0 source={source:?} error={error:?}"));
    machine.set_jit_config(vm::JitConfig { enabled: false, ..*machine.jit_config() });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert!(fields.get(&Value::string("ref_slot")).is_some(), "numeric key inventory value={value:?}");
    assert_ne!(fields.get(&Value::string("tag")), Some(&Value::Int(2)));
    assert_ne!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
}

#[test]
fn setter_literal_inventory_compiles() {
    let source = "({set a(v){}});";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| panic!("production compilation refused; guest_invocations=0 source={source:?} error={error:?}"));
    machine.set_jit_config(vm::JitConfig { enabled: false, ..*machine.jit_config() });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert!(fields.get(&Value::string("ref_slot")).is_some(), "setter inventory value={value:?}");
    assert_ne!(fields.get(&Value::string("tag")), Some(&Value::Int(2)));
    assert_ne!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
}

#[test]
fn getter_literal_inventory_returns_seven() {
    let source = "({get a(){return 7;}}).a;";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| panic!("production compilation refused; guest_invocations=0 source={source:?} error={error:?}"));
    machine.set_jit_config(vm::JitConfig { enabled: false, ..*machine.jit_config() });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(3)));
    assert_eq!(fields.get(&Value::string("number")), Some(&Value::Float(7.0)));
}

#[test]
fn throw_new_error_catch_preserves_message_and_name() {
    let source = "try{throw new Error(\"boom\");}catch(e){e.message===\"boom\"&&e.name===\"Error\";}";
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| panic!("production compilation refused; guest_invocations=0 source={source:?} error={error:?}"));
    machine.set_jit_config(vm::JitConfig { enabled: false, ..*machine.jit_config() });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(2)));
    assert_eq!(fields.get(&Value::string("flag")), Some(&Value::Bool(true)));
}


/// Compiles and runs a boolean-cookie source through the same production
/// compiler the inventory tests use, and returns the guest Boolean payload.
fn guarded_bool(source: &str) -> bool {
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!("production compilation refused; source={source:?} error={error:?}")
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
    assert_eq!(machine.run().expect("guest run"), VmStatus::Halted);
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    assert_eq!(
        fields.get(&Value::string("tag")),
        Some(&Value::Int(2)),
        "cookie must be a guest Boolean: {source:?}"
    );
    match fields.get(&Value::string("flag")) {
        Some(Value::Bool(flag)) => *flag,
        other => panic!("expected Boolean flag, got {other:?}: {source:?}"),
    }
}

/// `f.call(receiver, a1, a2, ...)` binds `this` to the receiver and forwards
/// every argument after it into the target's activation vector.
#[test]
fn es5_call_apply_call_forwards_full_argument_vector() {
    let source = r#"
function j(a,b){"use strict";return [this.x,a,b].join(":");}
function n(){"use strict";return arguments.length;}
var o={x:5};
var full=j.call(o,2,3)==="5:2:3";
var one=j.call(o,2)==="5:2:";
var none=j.call(o)==="5::";
var three=n.call(o,1,2,3)===3;
var zero=n.call(o)===0;
full&&one&&none&&three&&zero;
"#;
    assert!(guarded_bool(source), "call must forward its full argument vector");
}

/// `f.apply(receiver, denseArray)` expands the array in order; elements past
/// the array's length do not exist, and `null`/`undefined` thisArg are kept
/// verbatim (never replaced by a global object).
#[test]
fn es5_call_apply_apply_expands_dense_array_in_order() {
    let source = r#"
function j(a,b){"use strict";return [this===null?"N":(this===undefined?"U":this.x),a,b].join(":");}
var o={x:5};
var two=j.apply(o,[2,3])==="5:2:3";
var one=j.apply(o,[2])==="5:2:";
var zero=j.apply(o,[])==="5::";
var extra=j.apply(o,[2,3],9)==="5:2:3";
var null_this=j.apply(null,[2,3])==="N:2:3";
var undef_this=j.apply(undefined,[2,3])==="U:2:3";
two&&one&&zero&&extra&&null_this&&undef_this;
"#;
    assert!(guarded_bool(source), "apply must expand the dense array");
}

/// `this` travels unchanged for source-function targets: no boxing of
/// primitives, `undefined` stays undefined, and objects keep identity.
#[test]
fn es5_call_apply_call_this_binding_is_verbatim() {
    let source = r#"
function t(){"use strict";return this;}
var o={};
var num=t.call(1)===1;
var str=t.call("x")==="x";
var bool=t.call(true)===true;
var undef=t.call()===undefined;
var nul=t.call(null)===null;
var object=t.call(o)===o;
num&&str&&bool&&undef&&nul&&object;
"#;
    assert!(guarded_bool(source), "this must reach the callee verbatim");
}

/// `arguments` really is the forwarded vector: the extra arguments are
/// observable in order, not just ignored.
#[test]
fn es5_call_apply_call_forwarded_arguments_are_observable() {
    let source = r#"
function sum(){"use strict";var s=0;for(var i=0;i<arguments.length;i++){s=s+arguments[i];}return s;}
var direct=sum.call(null,1,2,3,4)===10;
var applied=sum.apply(null,[1,2,3,4])===10;
var mixed=sum.call(null,1,2)===3;
direct&&applied&&mixed;
"#;
    assert!(guarded_bool(source), "forwarded arguments must be readable in order");
}

/// A missing or non-array `argArray` keeps the pinned refusal instead of
/// quietly invoking the target with no arguments.
#[test]
fn es5_call_apply_apply_without_array_still_throws_type_error() {
    let source = r#"
function j(a){"use strict";return a;}
var hit=0;
try{j.apply({x:5});}catch(e){if(e.name==="TypeError"){hit=hit+1;}}
try{j.apply({x:5},null);}catch(e){if(e.name==="TypeError"){hit=hit+1;}}
try{j.apply({x:5},undefined);}catch(e){if(e.name==="TypeError"){hit=hit+1;}}
try{j.apply({x:5},"ab");}catch(e){if(e.name==="TypeError"){hit=hit+1;}}
hit===4;
"#;
    assert!(guarded_bool(source), "apply without a dense array must throw");
}

/// The shared `.call` gate keeps its intrinsic carve-outs: `Function.prototype
/// .toString` (353) still admits extra arguments and a non-function receiver
/// still throws, while a bound product (270) now forwards its whole vector
/// after the bound arguments instead of refusing it.
#[test]
fn es5_call_apply_call_intrinsic_carve_outs_and_bound_refusal_unchanged() {
    let source = r#"
function f(){return 7;}
var t=Object.getPrototypeOf(f).toString;
var native_text=t.call(f,1,2)==="function f() {\n    [native code]\n}";
var b=f.bind(null);
var forward=b.call(null,1)===7;
var receiver=0;try{t.call({});}catch(e){if(e.name==="TypeError"){receiver=1;}}
var zero=b.call(null)===7;
native_text&&forward&&receiver===1&&zero;
"#;
    assert!(
        guarded_bool(source),
        "intrinsic carve-outs must stay while bound products forward arguments"
    );
}

/// Pinned `.call`/`.apply` witness: a closed source function binds `this`
/// verbatim. Identity assertions, never `typeof`: `null` and `undefined` keep
/// their own identities (no global-object substitution), primitives are never
/// boxed, objects keep identity, and every argument after thisArg is
/// forwarded in order.
#[test]
fn es5_call_apply_pinned_call_forwards_this_verbatim() {
    let forwarding = r#"
function f(a,b){"use strict";return [this.x,a,b].join("|");}
function t(){"use strict";return this;}
var o={};
var full=f.call({x:1},2,3)==="1|2|3";
var short=f.call({x:1},2)==="1|2|";
var nul=t.call(null)===null;
var undef=t.call(undefined)===undefined;
var missing=t.call()===undefined;
var num=t.call(1)===1;
var str=t.call("x")==="x";
var bool=t.call(true)===true;
var object=t.call(o)===o;
var an=t.apply(null,[])===null;
var au=t.apply(undefined,[])===undefined;
full&&short&&nul&&undef&&missing&&num&&str&&bool&&object&&an&&au;
"#;
    assert!(
        guarded_bool(forwarding),
        "call/apply must bind this verbatim and forward the full argument vector"
    );
}

/// Pinned `.apply` witness: only a real dense Array is accepted. An
/// array-like object, `null`, a missing second argument and a String all keep
/// the guest `TypeError` (`not an array`) instead of a zero-argument call.
#[test]
fn es5_call_apply_pinned_apply_accepts_only_dense_array() {
    let array_only = r#"
function g(a,b){"use strict";return [this.x,a,b].join(":");}
var like={length:2};like[0]=2;like[1]=3;
var hit=0;
try{g.apply({x:5},like);}catch(e){if(e.name==="TypeError"){hit=hit+1;}}
try{g.apply({x:5},null);}catch(e){if(e.name==="TypeError"){hit=hit+1;}}
try{g.apply({x:5});}catch(e){if(e.name==="TypeError"){hit=hit+1;}}
try{g.apply({x:5},"ab");}catch(e){if(e.name==="TypeError"){hit=hit+1;}}
hit===4;
"#;
    assert!(
        guarded_bool(array_only),
        "apply must accept only a real dense array and keep the guest TypeError"
    );
}

/// Pinned bound-product `.call` witness: a bound product (code 270) accepts
/// `.call` with a thisArg, returns the bound target's value and ignores
/// `this` because bind fixed it. Later arguments now append to the bound
/// vector (the pinned `bind` shape), so `.call(null, 9, 10)` is exactly the
/// `b(9, 10)` invocation.
#[test]
fn es5_call_apply_pinned_bound_product_call_ignores_this() {
    let bound_call = r#"
function b1(){"use strict";return 1;}
var b=b1.bind(null);
var object_this=b.call({x:9})===1;
var null_this=b.call(null)===1;
object_this&&null_this;
"#;
    assert!(
        guarded_bool(bound_call),
        "a bound product must accept call and ignore this"
    );
}

/// Pinned full `bind` shape: `f.bind(receiver, a1, a2, ...)` fixes `this` and
/// prepends the bound arguments to every later vector. A missing thisArg is
/// `undefined`, a primitive thisArg stays verbatim, and a bound product is a
/// legal receiver (re-binding appends while the first thisArg stays fixed).
#[test]
fn es5_bind_pinned_bound_arguments_and_fixed_this() {
    let source = r#"
function f(a,b,c){"use strict";return [this===null,this===undefined,a,b,c].join("|");}
function g(){"use strict";return arguments.length;}
var bound=f.bind({x:1},2)(3,4)==="false|false|2|3|4";
var nul=f.bind(null)(7)==="true|false|7||";
var undef=f.bind(undefined)(8)==="false|true|8||";
var missing=f.bind()(1,2,3)==="false|true|1|2|3";
var primitive=(function(){"use strict";return [this===5,this].join("|");}).bind(5)()==="true|5";
var counted=g.bind(null,1,2)(3)===3;
var zero=f.bind(null)()==="true|false|||";
bound&&nul&&undef&&missing&&primitive&&counted&&zero;
"#;
    assert!(
        guarded_bool(source),
        "bind must fix this and prepend the bound argument vector"
    );
}

/// Pinned `length` witness: every bound product reports `0`, never
/// `target.length - boundArgs`, in both the zero-row and the name-gated row
/// shape, before and after a re-bind. The zero is inherited from
/// `Function.prototype.length`, so the product has no own `length` row:
/// `hasOwnProperty("length")` is false, `Object.keys` stays empty and
/// `delete` succeeds.
#[test]
fn es5_bind_bound_length_is_always_zero() {
    let source = r#"
function f(a,b,c){return 0;}
function z(){}
var target_length=f.length===3;
var plain=f.bind(null).length===0;
var four=f.bind({},1,2,3,4).length===0;
var empty_target=z.bind(null,1).length===0;
var rebound=f.bind({x:1},2).bind({y:2},5).length===0;
var missing=f.bind().length===0;
var q=f.bind(null);
var not_own=q.hasOwnProperty("length")===false;
var no_keys=Object.keys(q).length===0;
var dropped=delete q.length;
var inherited=q.length===0;
target_length&&plain&&four&&empty_target&&rebound&&missing&&not_own&&no_keys&&dropped&&inherited;
"#;
    assert!(
        guarded_bool(source),
        "a bound product length must be inherited zero, not an own row"
    );
}

/// Pinned re-bind witness: the second `bind` ignores its thisArg, keeps the
/// first one, and appends its own arguments after the already bound ones.
#[test]
fn es5_bind_rebind_keeps_first_this_and_appends_arguments() {
    let source = r#"
function f(a,b,c){"use strict";return [this===null,this===undefined,a,b,c].join("|");}
function h(){"use strict";return arguments.length+":"+(this===null)+":"+(this===undefined);}
var chained=f.bind({x:1},2).bind({y:2},5)(6)==="false|false|2|5|6";
var no_args=f.bind({x:1},2).bind()(7)==="false|false|2|7|";
var null_second=f.bind({x:1},2).bind(null,9)(10,11)==="false|false|2|9|10";
var counted=h.bind(null,1).bind({z:1},2,3)(4,5)==="5:true:false";
chained&&no_args&&null_second&&counted;
"#;
    assert!(
        guarded_bool(source),
        "re-binding must accumulate arguments without changing the first this"
    );
}

/// Pinned `.call`/`.apply` combination: both ignore the thisArg of the bound
/// product and append their own vector after the bound arguments, while a
/// missing or non-dense `apply` array keeps the guest TypeError. The bind
/// method itself is a legal target (`f.bind.bind(f, null)()()` reaches the
/// original function), while an ordinary zero-row object receiver is refused
/// with the guest TypeError instead of a header read past its extent.
#[test]
fn es5_bind_bound_call_and_apply_append_arguments() {
    let source = r#"
function f(a,b,c){"use strict";return [this===null,this===undefined,a,b,c].join("|");}
function seven(){return 7;}
var b=f.bind({x:1},2);
var called=b.call(null,9,10)==="false|false|2|9|10";
var applied=b.apply(null,[9,10])==="false|false|2|9|10";
var empty_call=b.call()==="false|false|2||";
var empty_apply=b.apply(null,[])==="false|false|2||";
var plain=f.bind({x:1}).call(null,2,3)==="false|false|2|3|";
var hit=0;try{b.apply(null);}catch(q1){if(q1.name==="TypeError")hit=hit+1;}
var hit2=0;try{b.apply(null,{length:1});}catch(q2){if(q2.name==="TypeError")hit2=hit2+1;}
var chain=seven.bind.bind(seven,null)()()===7;
var chained=seven.bind.bind(seven,1)()()===7;
var ordinary={};
var refused=0;
try{seven.bind.call(ordinary);}catch(q3){if(q3.name==="TypeError")refused=refused+1;}
called&&applied&&empty_call&&empty_apply&&plain&&hit===1&&hit2===1&&chain&&chained&&refused===1;
"#;
    assert!(
        guarded_bool(source),
        "bound products must append call/apply vectors and accept bind itself as a target"
    );
}

/// The bound payload is not an own row: deleting `length`, adding rows or
/// rewriting `name` cannot drop a bound argument, and the product keeps its
/// fixed `this`. The private environment pair and the tagged Array behind it
/// are the only carriers. The prototype pair names the realm
/// `Function.prototype`, never the target, so a guest `setPrototypeOf` can
/// only change the inherited row chain and never retarget the call.
#[test]
fn es5_bind_bound_arguments_survive_row_mutation() {
    let source = r#"
function f(a,b,c){"use strict";return [this===null,this===undefined,a,b,c].join("|");}
var b=f.bind({x:1},2);
var before=b(3,4)==="false|false|2|3|4";
var fp=Object.getPrototypeOf(function(){});
var proto_ok=Object.getPrototypeOf(b)===fp;
delete b.length;
b.name="shadow";
b.extra=1;
var after=b(3,4)==="false|false|2|3|4";
var applied=b.apply(null,[9])==="false|false|2|9|";
var other=function(){return 9;};
Object.setPrototypeOf(b,other);
var retarget=b(3,4)==="false|false|2|3|4";
before&&proto_ok&&after&&applied&&retarget;
"#;
    assert!(
        guarded_bool(source),
        "bound arguments and the call target must live outside the guest-writable row set"
    );
}

/// `Function.prototype` is a function node whose private code is 256, but it
/// is not callable. `.call` and `.apply` on it must raise the guest TypeError
/// for both the one-argument and extra-argument shapes, and must never forward
/// arguments into the non-callable target.
#[test]
fn es5_call_apply_function_prototype_call_is_refused() {
    let source = r#"
function f(){return 7;}
var proto=Object.getPrototypeOf(f);
var hit=0;
try{proto.call(null,1);}catch(e){if(e.name==="TypeError"){hit=hit+1;}}
try{proto.call(null);}catch(e){if(e.name==="TypeError"){hit=hit+1;}}
var applied=0;
try{proto.apply(null,[]);}catch(e){if(e.name==="TypeError"){applied=1;}}
hit===2&&applied===1;
"#;
    assert!(
        guarded_bool(source),
        "Function.prototype must refuse .call and .apply with the guest TypeError"
    );
}

/// A non-array second argument must keep the pinned refusal. An ordinary
/// object, an array-like with a zero length and a zero-length typed array all
/// leave the decoded `arg_length` at zero; none of them may invoke the target
/// with an empty argument vector.
#[test]
fn es5_call_apply_apply_rejects_non_array_likes() {
    let source = r#"
function j(a){"use strict";return a;}
var hit=0;
try{j.apply(null,{});}catch(e){if(e.name==="TypeError"){hit=hit+1;}}
try{j.apply(null,{length:0});}catch(e){if(e.name==="TypeError"){hit=hit+1;}}
var typed0=new Uint8Array(0);
try{j.apply(null,typed0);}catch(e){if(e.name==="TypeError"){hit=hit+1;}}
try{j.apply(null);}catch(e){if(e.name==="TypeError"){hit=hit+1;}}
try{j.apply(null,"ab");}catch(e){if(e.name==="TypeError"){hit=hit+1;}}
try{j.apply(null,null);}catch(e){if(e.name==="TypeError"){hit=hit+1;}}
hit===6;
"#;
    assert!(
        guarded_bool(source),
        "apply must refuse every non-dense argument container"
    );
}

/// Pinned `apply` argument-vector bound: 65535 entries expand and answer
/// `arguments.length === 65535`; 65536 refuses with the guest TypeError at the
/// gate, before the expansion loop. Sparse `new Array(n)` carries the public
/// length without 65k payload cells, so the boundary is cheap to construct.
#[test]
fn es5_call_apply_apply_argument_length_limit() {
    let source = r#"
function h(){"use strict";return arguments.length;}
var r=0;
if(h.apply(null,new Array(3))===3){r=r+1;}
if(h.apply(null,new Array(65535))===65535){r=r+2;}
var over=0;
try{h.apply(null,new Array(65536));}catch(e){if(e.name==="TypeError"){over=1;}}
if(over===1){r=r+4;}
r;
"#;
    let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| {
            panic!("production compilation refused; source={source:?} error={error:?}")
        });
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    // The accepted 65535-entry expansion is the one long path in this file;
    // the budget must cover it plus the refused 65536 gate. The resume loop
    // drains epoch/fuel slice yields between runs.
    machine.set_fuel(120_000_000);
    let mut status = machine.run().expect("guest run");
    let mut rounds = 0;
    while matches!(status, VmStatus::Yielded) && rounds < 64 {
        status = machine.run().expect("guest run resume");
        rounds += 1;
    }
    assert_eq!(
        status,
        VmStatus::Halted,
        "the guest must halt after apply; rounds={rounds} reason={:?} fuel={:?}",
        machine.last_yield_reason(),
        machine.get_fuel()
    );
    let value = machine.stack().last().expect("completion").clone();
    let Value::Map(fields) = &value else {
        panic!("expected boxed completion, got {value:?}");
    };
    let bits = match (
        fields.get(&Value::string("tag")),
        fields.get(&Value::string("number")),
    ) {
        (Some(Value::Int(3)), Some(Value::Float(number))) => *number,
        other => panic!("expected a guest Number bitmask, got {other:?}: {source:?}"),
    };
    assert_eq!(
        bits, 7.0,
        "bit0=small, bit1=65535 accepted, bit2=65536 TypeError; source={source:?}"
    );
}

/// Borrowed `Object.prototype.hasOwnProperty` forwards a dense `apply` vector
/// through the same expansion as a source function: a present key answers
/// true, an empty array passes no key and answers false, and a missing
/// argument array stays the guest TypeError.
#[test]
fn es5_call_apply_has_own_property_apply_forwards_dense_key() {
    let source = r#"
var o={x:1};
var f=Object.prototype.hasOwnProperty;
var present=f.apply(o,["x"])===true;
var absent=f.apply(o,[])===false;
var hit=0;
try{f.apply(o);}catch(e){if(e.name==="TypeError"){hit=hit+1;}}
present&&absent&&hit===1;
"#;
    assert!(
        guarded_bool(source),
        "hasOwnProperty.apply must forward a dense key, pass none for [], and throw without an array"
    );
}

#[test]
fn es5_call_apply_has_own_property_apply_nullish_receiver_rejects_before_key() {
    let source = r#"
var f=Object.prototype.hasOwnProperty;
var key={toString:function(){throw 7;}};
var hit=false;
try{f.apply(null,[key]);}catch(e){hit=e.name==="TypeError";}
hit;
"#;
    assert!(
        guarded_bool(source),
        "hasOwnProperty.apply(null, [key]) must reject before converting the key"
    );
}

#[test]
fn es5_call_apply_has_own_property_apply_primitive_receivers() {
    let source = r#"
var f=Object.prototype.hasOwnProperty;
f.apply(1,[])===false&&f.apply(true,[])===false&&f.apply("ab",[])===false&&f.apply(1,["0"])===false;
"#;
    assert!(
        guarded_bool(source),
        "hasOwnProperty.apply must admit primitive receivers and return false"
    );
}

#[test]
fn es5_call_apply_has_own_property_call_primitive_receivers() {
    let source = r#"
var f=Object.prototype.hasOwnProperty;
var key={toString:function(){throw 7;}};
var n=f.call(1,"0")===false;
var b=f.call(true,"0")===false;
var s=f.call("ab","0")===false;
var a=f.apply("ab",["0"])===false;
var ae=f.apply("ab",[])===false;
var kn=f.call(1,key)===false;
var kb=f.call(true,key)===false;
var an=f.apply(1,[key])===false;
var hit=false;
try{f.call(null,"0");}catch(e){hit=e.name==="TypeError";}
var missing=false;
try{f.apply("ab");}catch(e){missing=e.name==="TypeError";}
var plain=false;
try{f.apply("ab",{});}catch(e){plain=e.name==="TypeError";}
n&&b&&s&&a&&ae&&kn&&kb&&an&&hit&&missing&&plain;
"#;
    assert!(
        guarded_bool(source),
        "hasOwnProperty call/apply must handle primitive receivers and apply limits"
    );
}

#[test]
fn es5_call_apply_has_own_property_apply_argument_limit() {
    let source = r#"
var f=Object.prototype.hasOwnProperty;
var a=f.apply("ab",new Array(65535))===false;
var over=false;
try{f.apply("ab",new Array(65536));}catch(e){over=e.name==="TypeError";}
a&&over;
"#;
    assert!(
        guarded_bool(source),
        "hasOwnProperty.apply must keep the 65535 ceiling for primitive String"
    );
}

#[test]
fn es5_call_apply_has_own_property_primitive_string_edges() {
    let source = r#"
var f=Object.prototype.hasOwnProperty;
var key={toString:function(){throw 7;}};
f.call("ab")===false&&f.apply("ab",[key])===false&&f.apply("ab",["0"])===false;
"#;
    assert!(
        guarded_bool(source),
        "hasOwnProperty primitive String call/apply edges"
    );
}

#[test]
fn json_stringify_array_object_quote_units() {
    let source = r#"
        function row(x) { return {'\ud800':'s\n',a:x}; }
        function wrap(x) { return [x]; }
        var actual = JSON.stringify(wrap(row(['\ud83d\ude00','\ud800','\udc00'])));
        var expected = '[{"\\ud800":"s\\n","a":["\ud83d\ude00","\\ud800","\\udc00"]}]';
        actual.length === expected.length && actual === expected;
    "#;
    let (mut machine, _) = function_vm(source, false);
    json_dense_bool(&mut machine);
}

#[test]
fn json_parse_decimal_route_bits() {
    let source = r#"
var p0=JSON.parse('\t-0e+3 \r'); p0;
var a=JSON.parse('[-0e+3,1.25e-2]'); var p1=a[0]; p1; var p2=a[1]; p2;
var o=JSON.parse('{"n":-0.0,"b":[-2147483648,1.25e-2]}');
var p3=o.n; p3; var p4=o.b[0]; p4; var p5=o.b[1]; p5;
var r=JSON.parse('[1,{"n":-0e+3,"b":[1.25e-2]}]');
var p6=r[0]; p6; var p7=r[1].n; p7; r[1].b[0];
"#;
    assert_json_parse_number_bits(
        source,
        &[
            0x8000_0000_0000_0000,
            0x8000_0000_0000_0000,
            0x3f89_9999_9999_999a,
            0x8000_0000_0000_0000,
            0xc1e0_0000_0000_0000,
            0x3f89_9999_9999_999a,
            0x3ff0_0000_0000_0000,
            0x8000_0000_0000_0000,
            0x3f89_9999_9999_999a,
        ],
    );
}

const JSON_DECIMAL_RECOVERY_CASES: [(&str, &str, &str); 11] = [
    ("1e+", "SyntaxError", "invalid number literal"),
    ("{\"n\":[1e+]}", "SyntaxError", "invalid number literal"),
    ("[{\"b\":[1e+]}]", "SyntaxError", "invalid number literal"),
    ("1e002x", "SyntaxError", "unexpected character"),
    ("[2147483648 x]", "SyntaxError", "unexpected character"),
    ("{\"n\":2147483648 x}", "SyntaxError", "unexpected character"),
    ("[{\"b\":[2147483648 x]}]", "SyntaxError", "unexpected character"),
    ("1e002", "TypeError", ""),
    ("[2147483648]", "TypeError", ""),
    ("{\"b\":[2147483647.000000000000000001]}", "TypeError", ""),
    ("[{\"b\":[2147483648]}]", "TypeError", ""),
];

fn json_decimal_recovery_scenario(index: usize, (input, name, message): (&str, &str, &str)) {
    let role = r#"[1,{"n":-0e+3,"b":[1.25e-2]}]"#;
    let mut source = format!(r#"
var input = '{input}';
var name = '{name}';
var message = '{message}';
var role = '{role}';
"#);
    source.push_str(r#"var phase = 0;
while (phase < 3) {
    var out, caught = false, matching = false;
    try { out = JSON.parse(phase === 1 ? input : role); }
    catch (e) {
        caught = true;
        matching = e.name === name && e.message === message;
    }
    if (phase === 1) {
        if (!matching) throw 'wrong error: ' + input;
    } else {
        if (caught || out[0] !== 1) throw 'role direct number: ' + input;
        var obj = out[1];
        if (1 / obj.n !== -Infinity) throw 'role negative zero: ' + input;
        var inner = obj.b;
        if (inner[0] !== 0.0125) throw 'role array number: ' + input;
    }
    phase = phase + 1;
}
true;
"#);
    println!("decimal-recovery {index:02} start fuel=10000000");
    assert_json_parse_box(&source, 2, Some(true), 10_000_000);
    println!("decimal-recovery {index:02} Halted fuel=10000000 boxed_boolean=true");
}

#[test]
fn json_parse_decimal_state_precedence_recovers() {
    for (index, case) in JSON_DECIMAL_RECOVERY_CASES.into_iter().enumerate() {
        json_decimal_recovery_scenario(index, case);
    }
}

#[path = "javascript_es5/arity_observer.rs"]
mod quote_render_observer;

fn assert_quote_render_units(case: &str, source: &str, expected: &[u16], fuel: u64) {
    eprintln!("render-parent case={case} start fuel={fuel}");
    let probe = Box::leak(Box::new(quote_render_observer::Observer {
        string: Some(("actual".into(), expected.len())),
        ..Default::default()
    }));
    let mut machine = json_observer_vm(source, fuel, probe, "javascript-es5-arity-observe");
    assert!(!machine.jit_config().enabled, "{case}");
    let status = machine
        .run()
        .unwrap_or_else(|error| panic!("{case}: stringify run failed: {error:?}"));
    assert_eq!(status, VmStatus::Halted, "{case}");
    assert_eq!(
        (machine.aot_exec_count(), machine.jit_native_exec_count()),
        (0, 0),
        "{case}"
    );

    let stack = machine.stack();
    assert!(stack.len() > expected.len() + 1, "{case}: missing readback");
    let (completion, observed) = stack.split_at(stack.len() - expected.len() - 1);
    let Some(Value::Map(fields)) = completion.last() else {
        panic!("{case}: missing boxed String completion");
    };
    assert_eq!(
        fields.get(&Value::string("tag")),
        Some(&Value::Int(4)),
        "{case}"
    );
    assert_eq!(
        observed[0],
        Value::Float(expected.len() as f64),
        "{case}: length"
    );
    for (index, (&unit, actual)) in expected.iter().zip(&observed[1..]).enumerate() {
        assert_eq!(
            actual,
            &Value::Float(f64::from(unit)),
            "{case}: UTF-16 unit {index}"
        );
    }
    eprintln!(
        "render-parent case={case} ok length={} Halted native=0/0",
        expected.len()
    );
}

#[test]
fn json_stringify_quote_render_top_units() {
    assert_quote_render_units(
        "top_units",
        r#"var actual = JSON.stringify('"\\\b\t\n\f\r\x00\x1f\u2028\u2029\ud83d\ude00\ud800Z\udc00');
actual;
"#,
        &[
            0x0022, 0x005c, 0x0022, 0x005c, 0x005c, 0x005c, 0x0062, 0x005c, 0x0074, 0x005c, 0x006e,
            0x005c, 0x0066, 0x005c, 0x0072, 0x005c, 0x0075, 0x0030, 0x0030, 0x0030, 0x0030, 0x005c,
            0x0075, 0x0030, 0x0030, 0x0031, 0x0066, 0x2028, 0x2029, 0xd83d, 0xde00, 0x005c, 0x0075,
            0x0064, 0x0038, 0x0030, 0x0030, 0x005a, 0x005c, 0x0075, 0x0064, 0x0063, 0x0030, 0x0030,
            0x0022,
        ],
        10_000_000,
    );
}

#[test]
fn json_stringify_quote_render_container_units() {
    assert_quote_render_units(
        "array_object_dynamic",
        r#"function row(x, k, v) {
    var obj = {omit: undefined};
    obj[k + '\n'] = v + '"';
    obj.a = x;
    return obj;
}
function wrap(x) { return [x]; }
var actual = JSON.stringify(wrap(row(['A', '\u00e9', '', 7], 'dyn', 'value')));
actual;
"#,
        &[
            0x005b, 0x007b, 0x0022, 0x0064, 0x0079, 0x006e, 0x005c, 0x006e, 0x0022, 0x003a, 0x0022,
            0x0076, 0x0061, 0x006c, 0x0075, 0x0065, 0x005c, 0x0022, 0x0022, 0x002c, 0x0022, 0x0061,
            0x0022, 0x003a, 0x005b, 0x0022, 0x0041, 0x0022, 0x002c, 0x0022, 0x00e9, 0x0022, 0x002c,
            0x0022, 0x0022, 0x002c, 0x0037, 0x005d, 0x007d, 0x005d,
        ],
        10_000_000,
    );
    assert_quote_render_units(
        "array_ascii_bmp",
        r#"var x = ['a', '\u00e9', '', 7];
var actual = JSON.stringify(x);
actual;
"#,
        &[
            0x005b, 0x0022, 0x0061, 0x0022, 0x002c, 0x0022, 0x00e9, 0x0022, 0x002c, 0x0022, 0x0022,
            0x002c, 0x0037, 0x005d,
        ],
        100_000_000,
    );
    assert_quote_render_units(
        "flat_object",
        r#"function row(x) { return {s: 'flat', a: x}; }
var actual = JSON.stringify(row(['only', '\u6c34']));
actual;
"#,
        &[
            0x007b, 0x0022, 0x0073, 0x0022, 0x003a, 0x0022, 0x0066, 0x006c, 0x0061, 0x0074, 0x0022,
            0x002c, 0x0022, 0x0061, 0x0022, 0x003a, 0x005b, 0x0022, 0x006f, 0x006e, 0x006c, 0x0079,
            0x0022, 0x002c, 0x0022, 0x6c34, 0x0022, 0x005d, 0x007d,
        ],
        100_000_000,
    );
    assert_quote_render_units(
        "nested_array",
        r#"function pair(x, y) { return [x, y]; }
var actual = JSON.stringify(pair('outer', ['inner', '']));
actual;
"#,
        &[
            0x005b, 0x0022, 0x006f, 0x0075, 0x0074, 0x0065, 0x0072, 0x0022, 0x002c, 0x005b, 0x0022,
            0x0069, 0x006e, 0x006e, 0x0065, 0x0072, 0x0022, 0x002c, 0x0022, 0x0022, 0x005d, 0x005d,
        ],
        100_000_000,
    );
}
