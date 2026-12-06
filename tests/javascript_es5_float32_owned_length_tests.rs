//! Owned-length interpreter receipts for the admitted four-byte Float32 class.
//!
//! `new Float32Array(length)` allocates a fresh kind-7 byte backing and a
//! kind-8 view through the typed-array helper; the ArrayBuffer constructor
//! entry is never called. The one-byte and two-byte receipts live in
//! `javascript_es5_uint8_owned_length_tests.rs`, including the shared GC
//! observer this file does not duplicate.

const PROBE_FUEL: u64 = 200_000_000;

use pd_vm_compat_frontends::{
    JAVASCRIPT_ES5_PLUGIN, javascript_es5_flavor, reference_array_effective_catalog,
};

fn with_big_stack<T: Send + 'static>(body: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(33_554_432)
        .spawn(body)
        .unwrap()
        .join()
        .unwrap()
}

/// One CLI-catalog run under the production compile/bind services. `Ok` is the
/// halted stack value, `Err` the exact refusal or run failure text.
fn run_outcome(source: &str) -> Result<vm::Value, String> {
    let source = source.to_owned();
    with_big_stack(move || {
        let mut machine =
            pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(&source)
                .unwrap_or_else(|error| panic!("source={source:?} {error:?}"));
        machine.set_jit_config(vm::JitConfig {
            enabled: false,
            ..*machine.jit_config()
        });
        machine.set_fuel(PROBE_FUEL);
        match machine.run() {
            Ok(vm::VmStatus::Halted) => Ok(machine
                .stack()
                .last()
                .cloned()
                .unwrap_or_else(|| panic!("source={source:?} halted with an empty stack"))),
            Ok(other) => Err(format!("{other:?}")),
            Err(error) => Err(format!("{error:?}")),
        }
    })
}

/// A Number completion must stay tag 3 with a `Value::Float` payload: the
/// finite and signed-zero witnesses below must never pass through an integer
/// representation.
fn run_float(source: &str) -> f64 {
    match run_outcome(source) {
        Ok(vm::Value::Map(map)) => {
            assert_eq!(
                map.get(&vm::Value::string("tag")),
                Some(&vm::Value::Int(3)),
                "source={source:?} must box a Number tag"
            );
            match map.get(&vm::Value::string("number")) {
                Some(vm::Value::Float(number)) => *number,
                other => panic!("source={source:?} non-Float number box {other:?}"),
            }
        }
        Ok(other) => panic!("source={source:?} non-box value {other:?}"),
        Err(error) => panic!("source={source:?} must halt with a Number: {error}"),
    }
}

fn run_bool(source: &str) -> bool {
    match run_outcome(source) {
        Ok(vm::Value::Map(map)) => {
            assert_eq!(map.get(&vm::Value::string("tag")), Some(&vm::Value::Int(2)));
            match map.get(&vm::Value::string("flag")) {
                Some(vm::Value::Bool(flag)) => *flag,
                other => panic!("source={source:?} non-boolean box {other:?}"),
            }
        }
        Ok(other) => panic!("source={source:?} non-box value {other:?}"),
        Err(error) => panic!("source={source:?} must halt with a Boolean: {error}"),
    }
}

/// The catalog this suite must stay independent of: it carries no
/// `typescript::throw_error` adapter.
fn base_catalog() -> std::sync::Arc<vm::HostApiCatalog> {
    reference_array_effective_catalog()
}

fn parse_with_catalog(
    source: &str,
    catalog: &std::sync::Arc<vm::HostApiCatalog>,
) -> Result<(), String> {
    let context = vm::SourceFrontendContext {
        source_id: 0,
        original_path: None,
        phase: vm::ParsePhase::Standalone,
        host_api_catalog: Some(catalog),
        imports: &[],
    };
    vm::SourcePlugin::parse_source(&JAVASCRIPT_ES5_PLUGIN, source, &context)
        .map(|_| ())
        .map_err(|error| format!("{error:?}"))
}

fn parse_without_throw_adapter(source: &str) -> Result<(), String> {
    parse_with_catalog(source, &base_catalog())
}

fn compile_without_throw_adapter(source: &str) -> Result<(), String> {
    let source = source.to_owned();
    with_big_stack(move || {
        vm::compile_source_with_flavor_and_options_with_capture_certification(
            &source,
            javascript_es5_flavor(),
            vm::CompileSourceFileOptions::new()
                .with_source_plugin(&JAVASCRIPT_ES5_PLUGIN)
                .with_host_api_catalog(base_catalog()),
        )
        .map(|_| ())
        .map_err(|error| format!("{error:?}"))
    })
}

const F32_OWNED_STORAGE: &str = r#"
    var a = new Float32Array(4);
    var b = new Float32Array(4);
    if (a.length !== 4 || a.byteLength !== 16 || a.byteOffset !== 0) throw "view bounds";
    var backing = a.buffer;
    if (backing.byteLength !== 16 || backing === b.buffer || a.buffer !== backing) throw "owned backing";
    if (Object.getPrototypeOf(a) !== Float32Array.prototype || a.constructor !== Float32Array) throw "view prototype";
    if (Object.getPrototypeOf(backing) !== ArrayBuffer.prototype) throw "backing prototype";
    if (a[0] !== 0 || a[1] !== 0 || a[2] !== 0 || a[3] !== 0) throw "zero fill";
    if (1 / a[0] !== Infinity || 1 / a[3] !== Infinity) throw "positive zero";
    var bytes = new Uint8Array(backing);
    var word = function(bytes, i) {
        return bytes[4 * i] + 256 * bytes[4 * i + 1] +
            65536 * bytes[4 * i + 2] + 16777216 * bytes[4 * i + 3];
    };
    a[0] = 1;
    if (word(bytes, 0) !== 1065353216 || bytes[0] !== 0 || bytes[1] !== 0 ||
        bytes[2] !== 128 || bytes[3] !== 63) throw "one bits";
    a[0] = -0;
    if (1 / a[0] !== -Infinity || word(bytes, 0) !== 2147483648) throw "negative zero bits";
    a[0] = 0 / 0;
    if (a[0] === a[0] || word(bytes, 0) !== 2143289344) throw "nan bits";
    a[0] = 1 / 0;
    if (word(bytes, 0) !== 2139095040) throw "infinity bits";
    a[0] = 1.5;
    if (word(bytes, 0) !== 1069547520 || bytes[2] !== 192 || bytes[3] !== 63) throw "fraction bits";
    a[0] = 1.401298464324817e-45;
    if (word(bytes, 0) !== 1) throw "min subnormal bits";
    a[0] = 1.0000000596046448;
    if (word(bytes, 0) !== 1065353216) throw "tie to even down";
    a[0] = 1.0000001788139343;
    if (word(bytes, 0) !== 1065353218) throw "tie to even up";
    a[1] = 2;
    if (bytes[4] !== 0 || bytes[5] !== 0 || bytes[6] !== 0 || bytes[7] !== 64) throw "byte store alias";
    bytes[7] = 63;
    if (a[1] !== 0.5) throw "byte load alias";
    var window = new Uint8Array(backing, 8, 4);
    if (window.buffer !== backing || window.byteOffset !== 8 || window.length !== 4) throw "byte window";
    window[0] = 0;
    window[1] = 0;
    window[2] = 224;
    window[3] = 63;
    if (a[2] !== 1.75 || bytes[10] !== 224 || bytes[11] !== 63) throw "window alias";
    a[3] = -2;
    if (bytes[12] !== 0 || bytes[13] !== 0 || bytes[14] !== 0 || bytes[15] !== 192) throw "negative store";
    if (b.buffer.byteLength !== 16 || b[0] !== 0 || b[1] !== 0 || b[2] !== 0 || b[3] !== 0) throw "independent backing";
    if (bytes[12] !== 0 || b.buffer === backing) throw "distinct backing";
    true;
"#;

#[test]
fn f32_owned_length_storage() {
    assert!(run_bool(F32_OWNED_STORAGE));
}

#[test]
fn f32_owned_length_numeric_result() {
    assert_eq!(
        run_float("var a = new Float32Array(4); a[0] = -0; a[0];").to_bits(),
        (-0.0f64).to_bits()
    );
    assert_eq!(
        run_float("var a = new Float32Array(4); a[0] = 1.0000001788139343; a[0];").to_bits(),
        f64::from(f32::from_bits(0x3f80_0002)).to_bits()
    );
}

const F32_OWNED_CONVERSION: &str = r#"
    function len(x) { return new Float32Array(x).length; }
    if (new Float32Array().byteLength !== 0 || len(undefined) !== 0) throw "missing or undefined";
    if (len(null) !== 0 || len(NaN) !== 0) throw "null or NaN";
    if (len(true) !== 1 || len(false) !== 0) throw "boolean";
    if (len("4") !== 4 || len("junk") !== 0) throw "string";
    if (len(2.9) !== 2 || len(-0.9) !== 0) throw "truncate";
    var C = Float32Array;
    var tail = {n: 0, valueOf: function() { "use strict"; this.n = this.n + 1; return 8193; }};
    var order = 0;
    var v = new C((order = order * 10 + 2), (order = order * 10 + 3, tail));
    if (v.buffer.byteLength !== 8 || order !== 23 || tail.n !== 0) throw "actual order";
    var hit = 0;
    try { new Float32Array(-1); } catch (negative) {
        if (negative.name === "RangeError" && negative.message === "invalid array index") hit = hit + 1;
    }
    try { new Float32Array(Infinity); } catch (infinite) {
        if (infinite.name === "RangeError" && infinite.message === "invalid array index") hit = hit + 2;
    }
    try { new Float32Array(1073741824); } catch (wide) {
        if (wide.name === "RangeError" && wide.message === "invalid array index") hit = hit + 4;
    }
    hit === 7;
"#;

#[test]
fn f32_owned_length_conversion() {
    assert!(run_bool(F32_OWNED_CONVERSION));
}

const F32_OWNED_CATCH_QUOTA: &str = r#"
    function f() {
        var C = Float32Array;
        try { throw 8193; }
        catch (NaN) {
            try { return new C(NaN, 0).length; } catch (e) { return -1; }
        }
    }
"#;

#[test]
fn f32_owned_length_quota_catalog() {
    for source in [
        "function f(x){ return new Float32Array(8193, x); }",
        "function f(x){ return new Float32Array(x); }",
        "function f(x){ var C = Float32Array; return new C(x); }",
        "function f(x){ try { return new Float32Array(x); } catch (e) { return e.name; } }",
        F32_OWNED_CATCH_QUOTA,
    ] {
        let error = parse_without_throw_adapter(source)
            .expect_err("reachable Float32 owned quota must require the fatal adapter");
        assert!(
            error.contains("typescript::throw_error"),
            "{source}: {error}"
        );
        assert!(
            error.contains("JavaScript Float32Array quota handling"),
            "{source}: {error}"
        );
    }
    // The Int32 class shares this suite, so its unknown-length form is a
    // reachable quota for the Int32 site, not a catalog-free refusal.
    let int32_unknown = "function f(x){ return new Int32Array(x); }";
    let error = parse_without_throw_adapter(int32_unknown)
        .expect_err("reachable Int32 owned quota must require the fatal adapter");
    assert!(
        error.contains("typescript::throw_error"),
        "{int32_unknown}: {error}"
    );
    assert!(
        error.contains("JavaScript Int32Array quota handling"),
        "{int32_unknown}: {error}"
    );
    // The Float64 class shares this suite, so its unknown-length form is a
    // reachable quota for the Float64 site, not a catalog-free refusal.
    let float64_unknown = "function f(x){ return new Float64Array(x); }";
    let error = parse_without_throw_adapter(float64_unknown)
        .expect_err("reachable Float64 owned quota must require the fatal adapter");
    assert!(
        error.contains("typescript::throw_error"),
        "{float64_unknown}: {error}"
    );
    assert!(
        error.contains("JavaScript Float64Array quota handling"),
        "{float64_unknown}: {error}"
    );
    let safe_unknown_tail =
        "function f(x){ return new Float32Array(8192.9, x).buffer.byteLength; }";
    for source in [
        safe_unknown_tail,
        "function f(){ return new Float32Array(1073741824); }",
        "function f(){ return new Float32Array(-1); }",
        "function f(){ return new Float32Array(Infinity); }",
        "function f(Float32Array, x){ try { new Float32Array(x); } catch (e) { return e.name; } }",
    ] {
        parse_without_throw_adapter(source)
            .unwrap_or_else(|error| panic!("{source} must stay catalog-free: {error}"));
    }
    compile_without_throw_adapter(safe_unknown_tail).unwrap();
}

const F32_OWNED_LIMIT: &str = r#"
    var v = new Float32Array(8192.9);
    if (v.length !== 8192 || v.byteLength !== 32768) throw "view limit";
    if (v.buffer.byteLength !== 32768 || v.byteOffset !== 0) throw "backing limit";
    if (v[8191] !== 0 || 1 / v[8191] !== Infinity) throw "zero fill";
    v[8191] = -1;
    v[0] === 0 && v[8191] === -1;
"#;

#[test]
fn f32_owned_length_quota_runtime() {
    // The pinned MicroQuickJS accepts 8193 elements; Compat caps the backing at
    // 32768 bytes (8192 elements), which is the same source's resource divergence.
    assert_host_quota(&format!("{F32_OWNED_CATCH_QUOTA}\nf();"));
    assert!(run_bool(F32_OWNED_LIMIT));
    owned_quota_observer_probe("new Float32Array(8193);");
}

#[test]
fn u32_owned_length_quota_precedes_reservations() {
    owned_quota_observer_probe("new Uint32Array(8193);");
}

fn assert_host_quota(source: &str) {
    let error = run_outcome(source).expect_err("the owned byte quota must be fatal");
    assert!(
        error.contains("HostError(\"array buffer length exceeds host quota\")"),
        "source={source:?} must raise the fatal host quota, got {error}"
    );
}

fn helper(ir: &vm::FrontendIr, name: &str) -> u16 {
    ir.functions
        .iter()
        .find(|function| function.name == name)
        .unwrap_or_else(|| panic!("missing {name}"))
        .index
}

fn call(index: u16, args: Vec<vm::Expr>) -> vm::Expr {
    vm::Expr::Call(index, vec![], args, None, None)
}

fn probe_vm_with_observer(
    source: &str,
    observer: &'static dyn vm::SourcePlugin,
    id: &'static str,
) -> vm::Vm {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    let issued = vm::compile_source_with_flavor_and_options_with_capture_certification(
        source,
        vm::SourceFlavor::Plugin(vm::FrontendId::new(id)),
        vm::CompileSourceFileOptions::new()
            .with_host_api_catalog(catalog.clone())
            .with_source_plugin(observer),
    )
    .unwrap();
    let mut machine = issued.into_vm().unwrap();
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    pd_vm_compat_frontends::runtime::array::initialize_typescript_owned_arrays(
        &mut machine,
        Default::default(),
    )
    .unwrap();
    let mut registry = vm::HostFunctionRegistry::restricted();
    for module in [
        pd_vm_compat_frontends::runtime::array::typescript_array_host_module(),
        pd_vm_compat_frontends::runtime::array::typescript_owned_array_host_module(),
        pd_vm_compat_frontends::runtime::array::typescript_array_snapshot_host_module(),
        pd_vm_compat_frontends::runtime::scalar_math::typescript_scalar_math_host_module(),
        pd_vm_compat_frontends::runtime::scalar_error::typescript_error_host_module(),
    ] {
        module
            .install_from_catalog(&mut registry, &catalog)
            .unwrap();
    }
    for name in [
        "math::floor",
        "math::trunc",
        "math::copysign",
        "math::sqrt",
        "math::round",
        "math::powf",
        "math::is_nan",
        "math::is_finite",
        "bytes::from_utf8",
    ] {
        registry.allow_builtin(name).unwrap();
    }
    registry.bind_vm_cached(&mut machine).unwrap();
    machine.set_fuel(PROBE_FUEL);
    machine
}

fn reset_machine(machine: &mut vm::Vm) {
    assert!(machine.capture_certification_stats().unwrap().valid);
    machine.reset_for_reuse().unwrap();
    if machine.scope_reset_pending() {
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(matches!(
            machine.poll_reset_for_reuse(&mut cx),
            std::task::Poll::Ready(Ok(()))
        ));
    }
    assert!(!machine.scope_reset_pending());
    assert_eq!(machine.host_context().resource_count(), 0);
    assert!(!machine.capture_certification_stats().unwrap().valid);
}

/// Marks the typed-array helper entry and the quota branch with live-node and
/// active-root-capacity observations. The fatal quota must raise before any
/// node or root frame is reserved, so both pairs stay bit-identical.
struct OwnedQuotaObserver;

fn inject_quota_probe(statements: &mut Vec<vm::Stmt>, observe: u16, carrier: u16) -> bool {
    use vm::{Expr as E, Stmt as S};
    for index in 0..statements.len() {
        let found = match &mut statements[index] {
            S::IfElse {
                then_branch,
                else_branch,
                ..
            } => {
                inject_quota_probe(then_branch, observe, carrier)
                    || inject_quota_probe(else_branch, observe, carrier)
            }
            S::While { body, .. } => inject_quota_probe(body, observe, carrier),
            _ => false,
        };
        if found {
            return true;
        }
        let is_quota_call = matches!(
            &statements[index],
            S::Assign { expr: E::Call(_, _, args, _, _), .. }
                if args.iter().any(|arg| matches!(
                    arg,
                    E::String(message) if message == "array buffer length exceeds host quota"
                ))
        );
        if is_quota_call {
            statements.splice(
                index..index,
                [
                    S::Expr {
                        expr: E::String("OWNED_QUOTA".into()),
                        line: 1,
                    },
                    S::Expr {
                        expr: call(observe, vec![E::Var(carrier), E::Int(0), E::Int(0)]),
                        line: 1,
                    },
                    S::Expr {
                        expr: call(observe, vec![E::Var(carrier), E::Int(4), E::Int(0)]),
                        line: 1,
                    },
                ],
            );
            return true;
        }
    }
    false
}

impl vm::SourcePlugin for OwnedQuotaObserver {
    fn descriptor(&self) -> vm::SourceFrontendDescriptor {
        let mut descriptor = vm::SourcePlugin::descriptor(&JAVASCRIPT_ES5_PLUGIN);
        descriptor.id = vm::FrontendId::new("owned-length-quota");
        descriptor
    }

    fn parse_source(
        &self,
        source: &str,
        context: &vm::SourceFrontendContext<'_>,
    ) -> Result<vm::FrontendIr, vm::ParseError> {
        use vm::{Expr as E, Stmt as S};
        let mut ir = vm::SourcePlugin::parse_source(&JAVASCRIPT_ES5_PLUGIN, source, context)?;
        let view_helper = helper(&ir, "__compat_es5_typed_array");
        let observe = helper(&ir, "__compat_es5_heap_observe");
        let implementation = ir.function_impls.get_mut(&view_helper).unwrap();
        let carrier = implementation.param_slots[0];
        implementation.body_stmts.splice(
            0..0,
            [
                S::Expr {
                    expr: E::String("OWNED_ENTRY".into()),
                    line: 1,
                },
                S::Expr {
                    expr: call(observe, vec![E::Var(carrier), E::Int(0), E::Int(0)]),
                    line: 1,
                },
                S::Expr {
                    expr: call(observe, vec![E::Var(carrier), E::Int(4), E::Int(0)]),
                    line: 1,
                },
            ],
        );
        assert!(
            inject_quota_probe(&mut implementation.body_stmts, observe, carrier),
            "the quota adapter call must be present"
        );
        Ok(ir)
    }
}

fn owned_quota_observer_probe(source: &'static str) {
    static QUOTA: OwnedQuotaObserver = OwnedQuotaObserver;
    with_big_stack(move || {
        let mut machine = probe_vm_with_observer(source, &QUOTA, "owned-length-quota");
        let error = machine.run().expect_err("the owned byte quota is fatal");
        assert!(
            matches!(&error, vm::VmError::HostError(message)
            if message == "array buffer length exceeds host quota"),
            "{error:?}"
        );
        let stack = machine.stack();
        let entry = stack
            .iter()
            .rposition(|value| *value == vm::Value::string("OWNED_ENTRY"))
            .expect("typed-array helper entry observation");
        let quota = stack
            .iter()
            .rposition(|value| *value == vm::Value::string("OWNED_QUOTA"))
            .expect("quota branch observation");
        let observed = |at: usize| -> (i64, i64) {
            let vm::Value::Int(live) = stack[at + 1] else {
                panic!("missing live-node observation");
            };
            let vm::Value::Int(roots) = stack[at + 2] else {
                panic!("missing active-root-capacity observation");
            };
            (live, roots)
        };
        let before = observed(entry);
        let at_quota = observed(quota);
        assert_eq!(
            at_quota, before,
            "the fatal quota allocated a node or grew active root capacity"
        );
        reset_machine(&mut machine);
    });
}
