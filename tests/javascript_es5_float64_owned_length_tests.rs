//! Owned-length interpreter receipts for `Float64Array(length)`.
//!
//! The admitted route reuses the width-aware owned kind-7 backing and kind-8
//! view. Binary64 cells are encoded and decoded by the existing little-endian
//! IEEE-754 codec, the guest index domain is checked before the fatal byte
//! quota, and the backing stays rooted across the view reservation. The same
//! byte quota is 32768 bytes, so the last admitted count is 4096.
//!
//! The numeric store witnesses live in one straight-line Script
//! (`f64_owned_length_number_bits`); the storage fixture writes the same IEEE
//! bytes through a `Uint8Array` alias and reads them back through the view, so
//! its cost stays bounded instead of expanding one full encoder per store.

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
            Err(error) => Err(format!("{error:?} stack={:?}", machine.stack())),
        }
    })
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

const F64_OWNED_STORAGE: &str = r#"
    var a = new Float64Array(4);
    var b = new Float64Array(4);
    if (a.length !== 4 || a.byteLength !== 32 || a.byteOffset !== 0) throw "view bounds";
    if (Float64Array.BYTES_PER_ELEMENT !== 8) throw "element width";
    var backing = a.buffer;
    if (backing.byteLength !== 32 || backing === b.buffer || a.buffer !== backing) throw "owned backing";
    if (Object.getPrototypeOf(a) !== Float64Array.prototype || a.constructor !== Float64Array) throw "prototype";
    if (Object.getPrototypeOf(backing) !== ArrayBuffer.prototype) throw "backing prototype";
    if (a[0] !== 0 || a[1] !== 0 || a[2] !== 0 || a[3] !== 0) throw "zero fill";
    if (1 / a[0] !== Infinity) throw "positive zero fill";
    var bytes = new Uint8Array(backing);
    bytes[6] = 248;
    bytes[7] = 63;
    if (a[0] !== 1.5) throw "1.5 decode";
    bytes[15] = 128;
    if (1 / a[1] !== -Infinity) throw "negative zero decode";
    var window = new Float64Array(backing, 8, 2);
    if (window.buffer !== backing || window.byteOffset !== 8 || window.length !== 2) throw "shared window";
    if (window[0] !== -0) throw "shared window value";
    bytes[22] = 248;
    bytes[23] = 63;
    if (window[1] !== 1.5) throw "byte alias read";
    if (b[0] !== 0 || b[1] !== 0) throw "independent backing";
    a[0] === 1.5 && 1 / a[1] === -Infinity && window[1] === 1.5 && bytes.length === 32;
"#;

#[test]
fn f64_owned_length_storage() {
    assert!(run_bool(F64_OWNED_STORAGE));
}

const F64_OWNED_CONVERSION: &str = r#"
    function len(x) { return new Float64Array(x).length; }
    var hits = 0;
    if (new Float64Array().byteLength === 0 && len(undefined) === 0) hits = hits + 1;
    if (len(null) === 0 && len(NaN) === 0) hits = hits + 2;
    if (len(true) === 1 && len(false) === 0) hits = hits + 4;
    if (len("4") === 4 && len("junk") === 0 && len(" 4 ") === 4) hits = hits + 8;
    if (len(2.9) === 2 && len(-0.9) === 0) hits = hits + 16;
    var n = 0;
    var tail = new Float64Array(4, n++);
    if (tail.length === 4 && tail.byteLength === 32 && n === 1) hits = hits + 32;
    var C = Float64Array;
    var hooks = {n: 0, valueOf: function() { "use strict"; this.n = this.n + 1; return 9; }};
    var order = 0;
    var v = new C((order = order * 10 + 2), (order = order * 10 + 3, hooks));
    if (v.length === 2 && v.byteLength === 16 && order === 23 && hooks.n === 0) hits = hits + 64;
    try { new Float64Array(-1); } catch (negative) {
        if (negative.name === "RangeError" && negative.message === "invalid array index") hits = hits + 128;
    }
    try { new Float64Array(Infinity); } catch (infinite) {
        if (infinite.name === "RangeError" && infinite.message === "invalid array index") hits = hits + 256;
    }
    try { new Float64Array(1073741824); } catch (wide) {
        if (wide.name === "RangeError" && wide.message === "invalid array index") hits = hits + 512;
    }
    hits;
"#;

#[test]
fn f64_owned_length_conversion() {
    let observed = run_guest_number(F64_OWNED_CONVERSION);
    assert_eq!(
        observed, 1023.0,
        "conversion bitmask must cover every converted primitive, the evaluated \
         but unconverted tails, and the three guest index errors"
    );
}

/// Strict Number box from a halted Script: tagged `3` plus a `Value::Float`
/// payload, never an `Int` fallback.
fn run_guest_number(source: &str) -> f64 {
    let value = match run_outcome(source) {
        Ok(value) => value,
        Err(error) => panic!("source={source:?} must halt with a Number: {error}"),
    };
    let vm::Value::Map(map) = value else {
        panic!("source={source:?} non-box value {value:?}");
    };
    assert_eq!(map.get(&vm::Value::string("tag")), Some(&vm::Value::Int(3)));
    match map.get(&vm::Value::string("number")) {
        Some(vm::Value::Float(number)) => *number,
        other => panic!("source={source:?} non-Float Number payload {other:?}"),
    }
}

const F64_OWNED_CATCH_QUOTA: &str = r#"
    function f() {
        var C = Float64Array;
        try { throw 4097; }
        catch (NaN) {
            try { return new C(NaN, 0).length; } catch (e) { return -1; }
        }
    }
"#;

#[test]
fn f64_owned_length_quota_catalog() {
    for source in [
        "function f(x){ return new Float64Array(4097, x); }",
        "function f(x){ return new Float64Array(x); }",
        "function f(x){ var C = Float64Array; return new C(x); }",
        F64_OWNED_CATCH_QUOTA,
    ] {
        let error = parse_without_throw_adapter(source)
            .expect_err("reachable Float64 owned quota must require the fatal adapter");
        assert!(
            error.contains("typescript::throw_error"),
            "{source}: {error}"
        );
        assert!(
            error.contains("JavaScript Float64Array quota handling"),
            "{source}: {error}"
        );
    }
    // The Float32 class is admitted on this line too, so its unknown-length
    // form is a reachable quota for the Float32 site, not a catalog-free
    // refusal. Uint32Array stays unadmitted and is the counterexample below.
    let float32_unknown = "function f(x){ return new Float32Array(x); }";
    let error = parse_without_throw_adapter(float32_unknown)
        .expect_err("reachable Float32 owned quota must require the fatal adapter");
    assert!(
        error.contains("typescript::throw_error"),
        "{float32_unknown}: {error}"
    );
    assert!(
        error.contains("JavaScript Float32Array quota handling"),
        "{float32_unknown}: {error}"
    );
    let safe_unknown_tail =
        "function f(x){ return new Float64Array(4096.9, x).buffer.byteLength; }";
    for source in [
        safe_unknown_tail,
        "function f(){ return new Float64Array(4096); }",
        "function f(){ return new Float64Array(4096.9); }",
        "function f(x){ return new Float64Array(4.9, x).length; }",
        "function f(){ return new Float64Array(1073741824); }",
        "function f(){ return new Float64Array(-1); }",
        "function f(){ return new Float64Array(Infinity); }",
        "function f(Float64Array, x){ try { new Float64Array(x); } catch (e) { return e.name; } }",
        "function f(){ return new Uint32Array(2); }",
    ] {
        parse_without_throw_adapter(source)
            .unwrap_or_else(|error| panic!("{source} must stay catalog-free: {error}"));
    }
    compile_without_throw_adapter(safe_unknown_tail).unwrap();
    compile_without_throw_adapter("function f(){ return new Float64Array(4096); }").unwrap();
    // Uint32Array has no owned-length route, so only an unproven first actual
    // needs the copy route's fatal quota adapter.
    let uint32_unknown = "function f(x){ return new Uint32Array(x); }";
    let error = parse_without_throw_adapter(uint32_unknown)
        .expect_err("an unproven Uint32Array actual needs the fatal quota adapter");
    assert!(
        error.contains("JavaScript Uint32Array quota handling"),
        "{uint32_unknown}: {error}"
    );
}

const F64_OWNED_LIMIT: &str = r#"
    var v = new Float64Array(4096.9);
    if (v.length !== 4096 || v.byteLength !== 32768) throw "view limit";
    if (v.buffer.byteLength !== 32768 || v.byteOffset !== 0) throw "backing limit";
    if (v[0] !== 0 || v[4095] !== 0) throw "zero fill";
    v[4095] = -1.5;
    v[0] === 0 && v[4095] === -1.5;
"#;

#[test]
fn f64_owned_length_quota_runtime() {
    // Pinned MicroQuickJS (6d4d7eb6) accepts 4097 and allocates 32776 bytes;
    // Compat keeps the shared 32768-byte backing cap as the documented D.
    assert_host_quota(&format!("{F64_OWNED_CATCH_QUOTA}\nf();"));
    assert!(run_bool(F64_OWNED_LIMIT));
    owned_quota_observer_probe("new Float64Array(4097);");
}

/// The exact IEEE-754 payloads that must survive the round trip. NaN is
/// classified separately; every other value keeps its exact binary64 bits.
/// All witnesses share one straight-line Script so capture certification is
/// paid once; each expression statement leaves its own Number box on the
/// halted stack.
#[test]
fn f64_owned_length_number_bits() {
    let source = r#"
        var v = new Float64Array(1);
        v[0] = 1.5; v[0];
        v[0] = -0; v[0];
        v[0] = Infinity; v[0];
        v[0] = 0.1; v[0];
        v[0] = 5e-324; v[0];
        v[0] = NaN; v[0];
        v[0] = -0; 1 / v[0];
    "#;
    let boxes = run_stack_numbers(source);
    assert_eq!(boxes.len(), 7, "each witness leaves one Number box");
    let exact = [
        (0x3ff8_0000_0000_0000u64, "1.5"),
        (0x8000_0000_0000_0000u64, "negative zero"),
        (0x7ff0_0000_0000_0000u64, "positive infinity"),
        (0x3fb9_9999_9999_999au64, "decimal 0.1"),
        (0x0000_0000_0000_0001u64, "minimum subnormal"),
    ];
    for (number, (bits, label)) in boxes.iter().zip(exact) {
        assert_eq!(number.to_bits(), bits, "{label}");
    }
    assert!(boxes[5].is_nan(), "numeric NaN store");
    assert_eq!(boxes[6], f64::NEG_INFINITY, "negative-zero reciprocal");
}

fn run_stack_numbers(source: &str) -> Vec<f64> {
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
        assert_eq!(
            machine.run().expect("bit witness Script must halt"),
            vm::VmStatus::Halted
        );
        machine
            .stack()
            .iter()
            .map(|value| {
                let vm::Value::Map(map) = value else {
                    panic!("non-box stack value {value:?}");
                };
                assert_eq!(map.get(&vm::Value::string("tag")), Some(&vm::Value::Int(3)));
                match map.get(&vm::Value::string("number")) {
                    Some(vm::Value::Float(number)) => *number,
                    other => panic!("non-Float Number payload {other:?}"),
                }
            })
            .collect()
    })
}

const F64_OWNED_GC: &str = r#"
    var v = new Float64Array(4);
    Object.setPrototypeOf(v, Object.create(Float64Array.prototype));
    Object.getPrototypeOf(v).inherited = {value: 13};
    v["01"] = {value: 14};
    v[0] = 1.5;
    v[1] = -0;
    var n = v.length;
    if (v.inherited.value !== 13) throw "view prototype lost after collection";
    if (v["01"].value !== 14) throw "view named value lost after collection";
    v[2] = Infinity;
    v[3] = NaN;
    n === 4 && v[0] === 1.5 && 1 / v[1] === -Infinity &&
        v[2] === Infinity && v[3] !== v[3] &&
        v.buffer.byteLength === 32;
"#;

#[test]
fn f64_owned_length_gc() {
    static OBS: F64GcObserver = F64GcObserver::new();
    with_big_stack(|| {
        let mut machine = probe_vm_with_observer(F64_OWNED_GC, &OBS, "f64-owned-length-gc");
        let outcome = machine.run();
        assert_eq!(
            outcome
                .as_ref()
                .map_err(|error| format!("{error:?} stack={:?}", machine.stack())),
            Ok(&vm::VmStatus::Halted),
            "Float64 GC probe must halt"
        );
        let Some(vm::Value::Map(map)) = machine.stack().last() else {
            panic!("missing Boolean box");
        };
        assert_eq!(map.get(&vm::Value::string("tag")), Some(&vm::Value::Int(2)));
        assert_eq!(
            map.get(&vm::Value::string("flag")),
            Some(&vm::Value::Bool(true))
        );
        f64_broken_root_probe(F64_OWNED_GC);
    });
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

fn get(slot: u16, name: &str) -> vm::Expr {
    call(
        vm::BuiltinFunction::Get.call_index(),
        vec![
            vm::Expr::Borrow(Box::new(vm::Expr::Var(slot))),
            vm::Expr::String(name.into()),
        ],
    )
}

fn num(e: vm::Expr) -> vm::Expr {
    vm::Expr::Div(Box::new(e), Box::new(vm::Expr::Float(1.0)))
}

fn plus(a: vm::Expr, b: vm::Expr) -> vm::Expr {
    vm::Expr::Add(Box::new(a), Box::new(b))
}

fn eq(a: vm::Expr, b: vm::Expr) -> vm::Expr {
    vm::Expr::Eq(Box::new(num(a)), Box::new(num(b)))
}

fn check(e: vm::Expr) -> vm::Stmt {
    vm::Stmt::Expr {
        expr: call(vm::BuiltinFunction::Assert.call_index(), vec![e]),
        line: 1,
    }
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

/// Injects a real collection exactly when the kind-8 view node is reserved,
/// i.e. after the kind-7 backing was published and rooted in root slot 0 but
/// before the view allocation exists, and a second measured collection after
/// the view is published (root slot 1). The width-eight branch reads the raw
/// eight-byte oracle, so a wrong encoding cannot hide behind a decoded value.
struct F64GcObserver {
    oracle: [i64; 16],
}

impl F64GcObserver {
    const fn new() -> Self {
        // v[0] = 1.5 (3ff8000000000000) and v[1] = -0 (8000000000000000)
        // in little-endian byte order.
        Self {
            oracle: [0, 0, 0, 0, 0, 0, 248, 63, 0, 0, 0, 0, 0, 0, 0, 128],
        }
    }
}

impl vm::SourcePlugin for F64GcObserver {
    fn descriptor(&self) -> vm::SourceFrontendDescriptor {
        let mut descriptor = vm::SourcePlugin::descriptor(&JAVASCRIPT_ES5_PLUGIN);
        descriptor.id = vm::FrontendId::new("f64-owned-length-gc");
        descriptor
    }

    fn parse_source(
        &self,
        source: &str,
        context: &vm::SourceFrontendContext<'_>,
    ) -> Result<vm::FrontendIr, vm::ParseError> {
        use vm::{Expr as E, Stmt as S, TypeSchema as T};
        let mut ir = vm::SourcePlugin::parse_source(&JAVASCRIPT_ES5_PLUGIN, source, context)?;
        let node_begin = helper(&ir, "__compat_es5_node_begin");
        let collect = helper(&ir, "__compat_es5_heap_collect");
        let observe = helper(&ir, "__compat_es5_heap_observe");
        let reservation_count = u16::try_from(ir.locals).unwrap();
        ir.locals += 1;
        {
            let implementation = ir.function_impls.get_mut(&node_begin).unwrap();
            let carrier = implementation.param_slots[0];
            let kind = implementation.param_slots[2];
            let count = || call(observe, vec![E::Var(carrier), E::Int(5), E::Int(0)]);
            implementation.body_stmts.insert(
                0,
                S::IfElse {
                    condition: eq(E::Var(kind), E::Int(8)),
                    then_branch: vec![
                        S::Expr {
                            expr: E::String("GC_NODE_PRE".into()),
                            line: 1,
                        },
                        S::Let {
                            index: reservation_count,
                            declared_schema: Some(T::Int),
                            expr: count(),
                            line: 1,
                        },
                        S::Expr {
                            expr: call(collect, vec![E::Var(carrier)]),
                            line: 1,
                        },
                        S::Expr {
                            expr: E::String("GC_NODE_AFTER".into()),
                            line: 1,
                        },
                        check(eq(count(), plus(E::Var(reservation_count), E::Int(1)))),
                    ],
                    else_branch: Vec::new(),
                    line: 1,
                },
            );
        }

        let view_helper = helper(&ir, "__compat_es5_typed_array");
        let checked = helper(&ir, "__compat_es5_checked_base");
        let read = helper(&ir, "__compat_ref_read");
        let decode = helper(&ir, "__compat_es5_decode_int");
        let decode_u32 = helper(&ir, "__compat_es5_decode_u32");
        let before = u16::try_from(ir.locals).unwrap();
        ir.locals += 3;
        let (view, backing) = (before + 1, before + 2);
        let implementation = ir.function_impls.get_mut(&view_helper).unwrap();
        let carrier = implementation.param_slots[0];
        let mode = implementation.param_slots[1];
        let receiver = implementation.param_slots[2];
        let count = || call(observe, vec![E::Var(carrier), E::Int(5), E::Int(0)]);
        let handle = |slot, generation| call(checked, vec![E::Var(carrier), slot, generation]);
        let view_base = || handle(get(receiver, "ref_slot"), get(receiver, "generation"));
        let read_cell = |base, offset| {
            call(
                read,
                vec![E::Var(carrier), num(plus(E::Var(base), E::Int(offset)))],
            )
        };
        let backing_base = || {
            handle(
                call(decode, vec![read_cell(view, 5)]),
                call(decode_u32, vec![read_cell(view, 6)]),
            )
        };
        let let_int = |index, expr| S::Let {
            index,
            declared_schema: Some(T::Int),
            expr,
            line: 1,
        };
        let mut assertions = vec![
            let_int(before, count()),
            let_int(view, view_base()),
            let_int(backing, backing_base()),
            S::Expr {
                expr: call(collect, vec![E::Var(carrier)]),
                line: 1,
            },
            check(eq(count(), plus(E::Var(before), E::Int(1)))),
            // Root slot 1 still resolves the published 13-cell view; root
            // slot 0 still resolves its backing after the second collection.
            check(eq(view_base(), E::Var(view))),
            check(eq(backing_base(), E::Var(backing))),
            check(eq(read_cell(view, 0), E::Int(8))),
            check(vm::Expr::Gt(
                Box::new(num(call(decode_u32, vec![read_cell(view, 1)]))),
                Box::new(E::Int(0)),
            )),
            check(eq(read_cell(view, 7), E::Int(0))),
            check(eq(read_cell(view, 8), E::Int(4))),
            check(eq(read_cell(view, 9), E::Int(9))),
            check(eq(read_cell(view, 10), E::Int(8))),
            check(vm::Expr::Not(Box::new(vm::Expr::Lt(
                Box::new(call(decode_u32, vec![read_cell(view, 11)])),
                Box::new(num(E::Int(0))),
            )))),
            check(vm::Expr::Not(Box::new(vm::Expr::Lt(
                Box::new(call(decode_u32, vec![read_cell(view, 12)])),
                Box::new(num(E::Int(0))),
            )))),
            check(eq(read_cell(backing, 5), E::Int(32))),
        ];
        for (index, byte) in self.oracle.iter().enumerate() {
            assertions.push(check(eq(
                read_cell(backing, 6 + index as i64),
                E::Int(*byte),
            )));
        }
        // The remaining two elements were never written at the observation
        // point; their bytes stay zero.
        for offset in 22..6 + 32 {
            assertions.push(check(eq(read_cell(backing, offset), E::Int(0))));
        }
        let mut labelled = Vec::with_capacity(assertions.len() * 2);
        for (index, statement) in assertions.into_iter().enumerate() {
            labelled.push(S::Expr {
                expr: E::String(format!("GC_A{index}")),
                line: 1,
            });
            labelled.push(statement);
        }
        let assertions = labelled;
        implementation.body_stmts.insert(
            0,
            S::IfElse {
                condition: eq(E::Var(mode), E::Int(330)),
                then_branch: assertions,
                else_branch: Vec::new(),
                line: 1,
            },
        );
        Ok(ir)
    }
}

/// Negative control for the rooting boundary: at the same pre-view point the
/// positive observer collects, this variant first clears the top root frame's
/// entry 0. The backing becomes unreachable and the construction must fail with
/// a stale checked handle rather than silently publishing a view.
struct F64BrokenRootObserver;

impl vm::SourcePlugin for F64BrokenRootObserver {
    fn descriptor(&self) -> vm::SourceFrontendDescriptor {
        let mut descriptor = vm::SourcePlugin::descriptor(&JAVASCRIPT_ES5_PLUGIN);
        descriptor.id = vm::FrontendId::new("f64-owned-length-broken-root");
        descriptor
    }

    fn parse_source(
        &self,
        source: &str,
        context: &vm::SourceFrontendContext<'_>,
    ) -> Result<vm::FrontendIr, vm::ParseError> {
        use vm::{Expr as E, Stmt as S, TypeSchema as T};
        let mut ir = vm::SourcePlugin::parse_source(&JAVASCRIPT_ES5_PLUGIN, source, context)?;
        let node_begin = helper(&ir, "__compat_es5_node_begin");
        let collect = helper(&ir, "__compat_es5_heap_collect");
        let read = helper(&ir, "__compat_ref_read");
        let write = helper(&ir, "__compat_ref_write");
        let decode = helper(&ir, "__compat_es5_decode_int");
        let flag = u16::try_from(ir.locals).unwrap();
        ir.locals += 2;
        let top = flag + 1;
        // Raw realm header `HDR_ROOT_TOP` and the root-frame entry stride.
        const ROOT_TOP: i64 = 3;
        const FRAME_FIXED_CELLS: i64 = 4;
        let implementation = ir.function_impls.get_mut(&node_begin).unwrap();
        let carrier = implementation.param_slots[0];
        let kind = implementation.param_slots[2];
        implementation.body_stmts.splice(
            0..0,
            [
                S::Let {
                    index: flag,
                    declared_schema: Some(T::Int),
                    expr: E::Int(0),
                    line: 1,
                },
                S::IfElse {
                    condition: vm::Expr::And(
                        Box::new(eq(E::Var(kind), E::Int(8))),
                        Box::new(eq(E::Var(flag), E::Int(0))),
                    ),
                    then_branch: vec![
                        S::Assign {
                            kind: vm::AssignmentKind::Set,
                            index: flag,
                            expr: E::Int(1),
                            line: 1,
                        },
                        S::Let {
                            index: top,
                            declared_schema: Some(T::Int),
                            expr: call(
                                decode,
                                vec![call(read, vec![E::Var(carrier), E::Int(ROOT_TOP)])],
                            ),
                            line: 1,
                        },
                        S::Expr {
                            expr: call(
                                write,
                                vec![
                                    E::Var(carrier),
                                    num(plus(E::Var(top), E::Int(FRAME_FIXED_CELLS))),
                                    E::Float(0.0),
                                ],
                            ),
                            line: 1,
                        },
                        S::Expr {
                            expr: call(
                                write,
                                vec![
                                    E::Var(carrier),
                                    num(plus(E::Var(top), E::Int(FRAME_FIXED_CELLS + 1))),
                                    E::Float(0.0),
                                ],
                            ),
                            line: 1,
                        },
                        S::Expr {
                            expr: call(
                                write,
                                vec![
                                    E::Var(carrier),
                                    num(plus(E::Var(top), E::Int(FRAME_FIXED_CELLS + 2))),
                                    E::Float(0.0),
                                ],
                            ),
                            line: 1,
                        },
                        S::Expr {
                            expr: call(collect, vec![E::Var(carrier)]),
                            line: 1,
                        },
                    ],
                    else_branch: Vec::new(),
                    line: 1,
                },
            ],
        );
        Ok(ir)
    }
}

/// Marks the typed-array helper entry and the quota branch with live-node and
/// active-root-capacity observations. The fatal quota must raise before any
/// node or root frame is reserved, so both pairs stay bit-identical.
struct F64QuotaObserver;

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

impl vm::SourcePlugin for F64QuotaObserver {
    fn descriptor(&self) -> vm::SourceFrontendDescriptor {
        let mut descriptor = vm::SourcePlugin::descriptor(&JAVASCRIPT_ES5_PLUGIN);
        descriptor.id = vm::FrontendId::new("f64-owned-length-quota");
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
    static QUOTA: F64QuotaObserver = F64QuotaObserver;
    with_big_stack(move || {
        let mut machine = probe_vm_with_observer(source, &QUOTA, "f64-owned-length-quota");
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

fn f64_broken_root_probe(source: &str) {
    // Deleting the publication root at the same point must break the
    // construction: the forced collection frees the backing and the view
    // publication cannot resolve the stale backing handle.
    static BROKEN: F64BrokenRootObserver = F64BrokenRootObserver;
    let mut broken = probe_vm_with_observer(source, &BROKEN, "f64-owned-length-broken-root");
    let error = broken
        .run()
        .expect_err("a lost backing root must fail the construction");
    let text = format!("{error:?}");
    assert!(
        !text.contains("Fuel"),
        "the negative control must fail on the lost root, got {text}"
    );
    assert!(
        text.contains("stale") || text.contains("assertion failed"),
        "the lost backing must fail the checked handle, got {text}"
    );
}
