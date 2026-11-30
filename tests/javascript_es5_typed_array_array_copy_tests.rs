//! ES5 TypedArray real-array-argument copy construction.
//!
//! Pinned MicroQuickJS `6d4d7eb6` opens the copy by reading the source array's
//! length once, then reads the array's own raw slots: it consults no index
//! accessor, but it does run the full ToNumber conversion on every value it
//! reads (`["2"]` stores 2, a hole stores NaN/0). Compat reads the same public
//! length cell once and takes one raw packed/tagged slot per index through the
//! shared array reader (the reader `Array.prototype` iteration uses), then runs
//! the same element conversion. The copy lands in a fresh owned backing; the
//! source is never aliased. A view or array-like first actual stays refused.
//!
//! The 32_768-byte per-backing cap below is Compat's own resource limit (D),
//! not Micro behaviour: Micro copies 40_000 Float32 elements and 200_000
//! elements / 1.6 MB without reporting any quota for this route. Compat keeps
//! its cap fatal and raised before any root frame, backing or view reservation.
//! Trailing actuals are evaluated in order and never converted.

const PROBE_FUEL: u64 = 500_000_000;

use pd_vm_compat_frontends::JAVASCRIPT_ES5_PLUGIN;

fn with_big_stack<T: Send + 'static>(body: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(33_554_432)
        .spawn(body)
        .unwrap()
        .join()
        .unwrap()
}

/// One CLI-catalog run under the production compile/bind services.
///
/// The four failure modes stay distinct: a compile refusal and a non-halted
/// status are test bugs (they panic), while a run error (`VmError`) is returned
/// so the fatal-quota cases can match it exactly. `Ok` is the halted stack
/// value and is never unwrapped here, so a wrong completion value cannot be
/// mistaken for a run failure.
fn run_value(source: &str) -> Result<vm::Value, vm::VmError> {
    let source = source.to_owned();
    with_big_stack(move || {
        let mut machine =
            match pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(&source) {
                Ok(machine) => machine,
                Err(error) => panic!("source={source:?} must compile: {error:?}"),
            };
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
            Ok(other) => panic!("source={source:?} must halt, got {other:?}"),
            Err(error) => Err(error),
        }
    })
}

/// A guest Boolean completion is a boxed map: tag 2 with a `flag` payload.
fn run_bool(source: &str) -> bool {
    let value = run_value(source).unwrap_or_else(|error| {
        panic!("source={source:?} must halt with a Boolean, got {error:?}")
    });
    match value {
        vm::Value::Map(map) => {
            assert_eq!(
                map.get(&vm::Value::string("tag")),
                Some(&vm::Value::Int(2)),
                "source={source:?} must box a Boolean tag"
            );
            match map.get(&vm::Value::string("flag")) {
                Some(vm::Value::Bool(flag)) => *flag,
                other => panic!("source={source:?} non-boolean box {other:?}"),
            }
        }
        other => panic!("source={source:?} must halt with a boxed Boolean, got {other:?}"),
    }
}

/// The copy quota is fatal, not a guest RangeError: the exact `HostError` text
/// must come out even though the construction sits inside a guest `try`.
fn assert_host_quota(source: &str) {
    let error = run_value(source).expect_err("the byte quota must be fatal");
    assert!(
        matches!(
            &error,
            vm::VmError::HostError(message)
                if message == "array buffer length exceeds host quota"
        ),
        "source={source:?} must raise the fatal host quota, got {error:?}"
    );
}

/// All nine classes accept a real array, copy little-endian bytes and report
/// the same length/offset/backing layout.
#[test]
fn array_copy_nine_classes() {
    assert!(run_bool(
        r#"
        var u8 = new Uint8Array([1, 2, 255]);
        if (u8.length !== 3 || u8.byteLength !== 3 || u8.byteOffset !== 0) throw "u8 layout";
        if (u8.buffer.byteLength !== 3) throw "u8 backing";
        var b8 = new Uint8Array(u8.buffer);
        if (b8[0] !== 1 || b8[1] !== 2 || b8[2] !== 255) throw "u8 bytes";

        var i8 = new Int8Array([-1, 127]);
        if (i8.length !== 2 || i8.byteLength !== 2 || i8.byteOffset !== 0) throw "i8 layout";
        if (i8.buffer.byteLength !== 2) throw "i8 backing";
        if (i8[0] !== -1 || i8[1] !== 127) throw "i8 values";
        var bi8 = new Uint8Array(i8.buffer);
        if (bi8[0] !== 255 || bi8[1] !== 127) throw "i8 bytes";

        var uc = new Uint8ClampedArray([1.5, -1, 300]);
        if (uc.length !== 3 || uc.byteLength !== 3 || uc.byteOffset !== 0) throw "clamped layout";
        if (uc.buffer.byteLength !== 3) throw "clamped backing";
        if (uc[0] !== 2 || uc[1] !== 0 || uc[2] !== 255) throw "clamped";
        var buc = new Uint8Array(uc.buffer);
        if (buc[0] !== 2 || buc[1] !== 0 || buc[2] !== 255) throw "clamped bytes";

        var u16 = new Uint16Array([1, 65535]);
        if (u16.length !== 2 || u16.byteLength !== 4 || u16.byteOffset !== 0) throw "u16 layout";
        if (u16.buffer.byteLength !== 4) throw "u16 backing";
        var bu16 = new Uint8Array(u16.buffer);
        if (bu16[0] !== 1 || bu16[1] !== 0) throw "u16 low";
        if (bu16[2] !== 255 || bu16[3] !== 255) throw "u16 high";

        var i16 = new Int16Array([-1]);
        if (i16.length !== 1 || i16.byteLength !== 2 || i16.byteOffset !== 0) throw "i16 layout";
        if (i16.buffer.byteLength !== 2 || i16[0] !== -1) throw "i16";
        var bi16 = new Uint8Array(i16.buffer);
        if (bi16[0] !== 255 || bi16[1] !== 255) throw "i16 bytes";

        var i32 = new Int32Array([-1, 2147483648.9]);
        if (i32.length !== 2 || i32.byteLength !== 8 || i32.byteOffset !== 0) throw "i32 layout";
        if (i32.buffer.byteLength !== 8 || i32[1] !== -2147483648) throw "i32";
        var bi32 = new Uint8Array(i32.buffer);
        if (bi32[0] !== 255 || bi32[1] !== 255 || bi32[2] !== 255 || bi32[3] !== 255) throw "i32 neg";
        if (bi32[4] !== 0 || bi32[5] !== 0 || bi32[6] !== 0 || bi32[7] !== 128) throw "i32 high bit";

        var u32 = new Uint32Array([1, 4294967295]);
        if (u32.length !== 2 || u32.byteLength !== 8 || u32.byteOffset !== 0) throw "u32 layout";
        if (u32.buffer.byteLength !== 8) throw "u32 backing";
        if (u32[0] !== 1 || u32[1] !== 4294967295) throw "u32 values";
        var bu32 = new Uint8Array(u32.buffer);
        if (bu32[0] !== 1 || bu32[1] !== 0 || bu32[2] !== 0 || bu32[3] !== 0) throw "u32 low word";
        if (bu32[4] !== 255 || bu32[5] !== 255 || bu32[6] !== 255 || bu32[7] !== 255) throw "u32 high word";

        var f32 = new Float32Array([1.5, -0]);
        if (f32.length !== 2 || f32.byteLength !== 8 || f32.byteOffset !== 0) throw "f32 layout";
        if (f32.buffer.byteLength !== 8) throw "f32 backing";
        var bf32 = new Uint8Array(f32.buffer);
        if (bf32[2] !== 192 || bf32[3] !== 63) throw "f32 1.5";
        if (bf32[7] !== 128) throw "f32 -0";

        var f64 = new Float64Array([1.5, -0]);
        if (f64.length !== 2 || f64.byteLength !== 16 || f64.byteOffset !== 0) throw "f64 layout";
        if (f64.buffer.byteLength !== 16) throw "f64 backing";
        if (Object.getPrototypeOf(f64) !== Float64Array.prototype) throw "f64 prototype";
        true;
    "#,
    ));
}

/// `new Float32Array([1.5, -0])` writes the exact little-endian float32 bits.
#[test]
fn array_copy_float32_bits() {
    assert!(run_bool(
        r#"
        var v = new Float32Array([1.5, -0]);
        if (v.length !== 2) throw "length";
        if (v.byteLength !== 8) throw "byteLength";
        if (v.byteOffset !== 0) throw "byteOffset";
        if (v.buffer.byteLength !== 8) throw "backing";
        if (Object.getPrototypeOf(v) !== Float32Array.prototype) throw "prototype";
        var b = new Uint8Array(v.buffer);
        if (b.length !== 8) throw "view width";
        if (b[0] !== 0 || b[1] !== 0 || b[2] !== 192 || b[3] !== 63) throw "1.5 bits";
        if (b[4] !== 0 || b[5] !== 0 || b[6] !== 0 || b[7] !== 128) throw "-0 bits";
        v[0] === 1.5 && 1 / v[1] === -Infinity;
    "#,
    ));
}

/// `new Float64Array([1.5, -0])` writes the exact little-endian float64 bits.
#[test]
fn array_copy_float64_bits() {
    assert!(run_bool(
        r#"
        var v = new Float64Array([1.5, -0]);
        if (v.length !== 2 || v.byteLength !== 16) throw "length";
        if (v.byteOffset !== 0 || v.buffer.byteLength !== 16) throw "layout";
        if (Object.getPrototypeOf(v) !== Float64Array.prototype) throw "prototype";
        var b = new Uint8Array(v.buffer);
        if (b.length !== 16) throw "view width";
        if (b[0] !== 0 || b[1] !== 0 || b[2] !== 0 || b[3] !== 0 || b[4] !== 0 || b[5] !== 0) throw "1.5 low";
        if (b[6] !== 248 || b[7] !== 63) throw "1.5 high";
        if (b[8] !== 0 || b[9] !== 0 || b[10] !== 0 || b[11] !== 0) throw "-0 low";
        if (b[12] !== 0 || b[13] !== 0 || b[14] !== 0 || b[15] !== 128) throw "-0 sign";
        v[0] === 1.5 && 1 / v[1] === -Infinity;
    "#,
    ));
}

/// The copy route installs the backing realm without an owned-length
/// construction or an explicit ArrayBuffer constructor reference.
#[test]
fn array_copy_uint32_realm() {
    assert!(run_bool(
        r#"
        var v = new Uint32Array([1, 4294967295]);
        if (v.length !== 2) throw "length";
        if (v.byteLength !== 8) throw "byteLength";
        if (v.byteOffset !== 0) throw "byteOffset";
        if (v.buffer.byteLength !== 8) throw "backing realm";
        if (Object.getPrototypeOf(v) !== Uint32Array.prototype) throw "prototype";
        v[0] === 1 && v[1] === 4294967295;
    "#,
    ));
    // The copy route fills the 32_768-byte budget at 8_192 elements and
    // overruns it by one element at 8_193.
    assert!(run_bool(
        r#"
        var v = new Uint32Array(new Array(8192));
        v.length === 8192 && v.byteLength === 32768 &&
            v.buffer.byteLength === 32768 && v[8191] === 0;
    "#,
    ));
    assert_host_quota("try { new Uint32Array(new Array(8193)); } catch (e) { }");
}

/// An empty array copies to a zero-length owned backing, and every copy gets a
/// backing of its own.
#[test]
fn array_copy_empty_and_independence() {
    assert!(run_bool(
        r#"
        var empty8 = new Uint8Array([]);
        var empty64 = new Float64Array([]);
        if (empty8.length !== 0 || empty8.byteLength !== 0) throw "u8 empty";
        if (empty8.byteOffset !== 0 || empty8.buffer.byteLength !== 0) throw "u8 empty backing";
        if (empty64.length !== 0 || empty64.byteLength !== 0) throw "f64 empty";
        if (empty64.buffer.byteLength !== 0) throw "f64 empty backing";
        if (empty8.buffer === empty64.buffer) throw "shared empty backing";

        var src = [1, 2, 3];
        var v = new Uint8Array(src);
        if (v.length !== 3 || v.byteOffset !== 0) throw "copy";
        src[0] = 9;
        if (v[0] !== 1 || v[2] !== 3) throw "aliased source";
        var four = [1, 2, 3, 4];
        var w = new Uint8Array(four);
        if (w === v || w.buffer === v.buffer) throw "shared backing";
        if (w.length !== 4 || w[0] !== 1 || w[3] !== 4) throw "second copy";
        four[1] = 8;
        if (w[1] !== 2) throw "second source aliased";
        v[1] = 7;
        w[1] === 2 && v[1] === 7;
    "#,
    ));
}

/// Holes inside the captured length read as `undefined`: integer classes store
/// zero, float classes store NaN. The captured length decides the copy size,
/// not the number of present elements. An elided array literal (`[1, , 3]`) is
/// refused by the frontend's existing P0 dense-array rule, so the hole rows use
/// `new Array(n)` only.
#[test]
fn array_copy_holes() {
    assert!(run_bool(
        r#"
        var hole = new Array(3);
        var i = new Int32Array(hole);
        if (i.length !== 3 || i[0] !== 0 || i[2] !== 0) throw "hole integer";
        var f = new Float64Array(new Array(3));
        if (f.length !== 3) throw "hole float length";
        if (f[0] === f[0] || f[2] === f[2]) throw "hole float NaN";
        var wide = new Uint8Array(new Array(8));
        wide.length === 8 && wide[7] === 0;
    "#,
    ));
}

/// Trailing actuals are evaluated by the call path but never converted, and
/// they never bound the copy: a `valueOf` that throws proves the conversion
/// does not run.
#[test]
fn array_copy_trailing_actuals() {
    assert!(run_bool(
        r#"
        var hook = {valueOf: function(){ throw "converted"; }};
        var v = new Uint8Array([7, 8, 9], hook, hook);
        if (v.length !== 3 || v[0] !== 7 || v[2] !== 9) throw "trailing actual truncated the copy";
        var w = new Float64Array([1.5], hook);
        w.length === 1 && w[0] === 1.5;
    "#,
    ));
}

/// A throw while an actual is evaluated is an ordinary guest throw; the
/// construction never starts, and a trailing actual is still evaluated.
#[test]
fn array_copy_abrupt_argument_evaluation() {
    assert!(run_bool(
        r#"
        function boom(){ throw "boom"; }
        var hit = 0;
        try { new Float32Array(boom()); } catch (e) { if (e === "boom") hit = 1; }
        if (hit !== 1) throw "constructor argument throw not propagated";

        function later(){ throw "second"; }
        var caught = 0;
        try { new Uint8Array([1, 2], later()); } catch (e) { if (e === "second") caught = 1; }
        caught === 1;
    "#,
    ));
}

/// Every element goes through the full ToNumber conversion, exactly as Micro
/// does: strings parse, booleans and `null` are 1/0, holes and unparseable
/// objects are NaN (0 in the integer classes), and `[5]` reaches 5 through
/// `toString`.
#[test]
fn array_copy_element_conversion() {
    assert!(run_bool(
        r#"
        var f = new Float32Array(["2", true, null, undefined, {}]);
        if (f.length !== 5) throw "length";
        if (f[0] !== 2 || f[1] !== 1 || f[2] !== 0) throw "primitive conversions";
        if (f[3] === f[3] || f[4] === f[4]) throw "NaN conversions";

        var five = [5];
        var blank = [];
        var i = new Int32Array(["2", true, null, {}, ""]);
        if (i.length !== 5) throw "integer length";
        if (i[0] !== 2 || i[1] !== 1 || i[2] !== 0) throw "integer primitives";
        if (i[3] !== 0 || i[4] !== 0) throw "integer objects";
        // `[5]`/`[]` elements are refused by the frontend's existing P0
        // dense-array rule, so this file cannot spell the array-element rows.
        if (five.length !== 1 || blank.length !== 0) throw "nested array controls";
        true;
    "#,
    ));
}

/// The byte quota is measured from the array's initial length at the class
/// width: the exact limit copies, one past it is Compat's fatal host error.
/// The cap itself is a Compat resource limit (D); Micro has none here.
#[test]
fn array_copy_quota_boundaries() {
    // width 1
    assert!(run_bool(
        r#"
        var v = new Uint8Array(new Array(32768));
        v.length === 32768 && v.byteLength === 32768 && v.buffer.byteLength === 32768 &&
            v[0] === 0 && v[32767] === 0;
    "#,
    ));
    assert_host_quota("try { new Uint8Array(new Array(32769)); } catch (e) { }");
    // width 2
    assert!(run_bool(
        r#"
        var v = new Uint16Array(new Array(16384));
        v.length === 16384 && v.byteLength === 32768 && v.buffer.byteLength === 32768;
    "#,
    ));
    assert_host_quota("try { new Uint16Array(new Array(16385)); } catch (e) { }");
    // width 4
    assert!(run_bool(
        r#"
        var v = new Int32Array(new Array(8192));
        v.length === 8192 && v.byteLength === 32768 && v.buffer.byteLength === 32768;
    "#,
    ));
    assert_host_quota("try { new Int32Array(new Array(8193)); } catch (e) { }");
    // width 8
    assert!(run_bool(
        r#"
        var v = new Float64Array(new Array(4096));
        v.length === 4096 && v.byteLength === 32768 && v.buffer.byteLength === 32768;
    "#,
    ));
    assert_host_quota("try { new Float64Array(new Array(4097)); } catch (e) { }");
}

/// Marks the helper entry and every fatal-quota site with live-node and
/// active-root-capacity observations. The copy quota is a Compat resource
/// limit (D), and it must still be decided before any node or root frame is
/// reserved, so the pair at the quota call is bit-identical to the pair at the
/// helper entry.
struct CopyQuotaObserver;

fn inject_quota_probe(statements: &mut Vec<vm::Stmt>, observe: u16, carrier: u16) -> bool {
    use vm::{Expr as E, Stmt as S};
    let mut found = false;
    let mut index = 0;
    while index < statements.len() {
        match &mut statements[index] {
            S::IfElse {
                then_branch,
                else_branch,
                ..
            } => {
                found |= inject_quota_probe(then_branch, observe, carrier);
                found |= inject_quota_probe(else_branch, observe, carrier);
            }
            S::While { body, .. } => found |= inject_quota_probe(body, observe, carrier),
            _ => {}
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
                        expr: E::String("COPY_QUOTA_LIVE".into()),
                        line: 1,
                    },
                    S::Expr {
                        expr: call(observe, vec![E::Var(carrier), E::Int(0), E::Int(0)]),
                        line: 1,
                    },
                    S::Expr {
                        expr: E::String("COPY_QUOTA_ROOTS".into()),
                        line: 1,
                    },
                    S::Expr {
                        expr: call(observe, vec![E::Var(carrier), E::Int(4), E::Int(0)]),
                        line: 1,
                    },
                ],
            );
            found = true;
            // Skip the inserted quartet and the quota assignment itself.
            index += 5;
            continue;
        }
        index += 1;
    }
    found
}

impl vm::SourcePlugin for CopyQuotaObserver {
    fn descriptor(&self) -> vm::SourceFrontendDescriptor {
        let mut descriptor = vm::SourcePlugin::descriptor(&JAVASCRIPT_ES5_PLUGIN);
        descriptor.id = vm::FrontendId::new("array-copy-quota");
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
                    expr: E::String("COPY_ENTRY_LIVE".into()),
                    line: 1,
                },
                S::Expr {
                    expr: call(observe, vec![E::Var(carrier), E::Int(0), E::Int(0)]),
                    line: 1,
                },
                S::Expr {
                    expr: E::String("COPY_ENTRY_ROOTS".into()),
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

fn array_copy_quota_observer_probe(source: &'static str) {
    static QUOTA: CopyQuotaObserver = CopyQuotaObserver;
    with_big_stack(move || {
        let mut machine = probe_vm_with_observer(source, &QUOTA, "array-copy-quota");
        let error = machine.run().expect_err("the copy byte quota is fatal");
        assert!(
            matches!(&error, vm::VmError::HostError(message)
                if message == "array buffer length exceeds host quota"),
            "{error:?}"
        );
        let stack = machine.stack();
        let observation = |marker: &str| -> i64 {
            let at = stack
                .iter()
                .rposition(|value| *value == vm::Value::string(marker))
                .unwrap_or_else(|| panic!("missing {marker} observation"));
            match stack.get(at + 1) {
                Some(vm::Value::Int(value)) => *value,
                other => panic!(
                    "{marker} must be followed by an Int observation, got {other:?} \
                     in {:?}",
                    &stack[at..stack.len().min(at + 4)]
                ),
            }
        };
        assert_eq!(
            observation("COPY_QUOTA_LIVE"),
            observation("COPY_ENTRY_LIVE"),
            "the fatal copy quota allocated a node"
        );
        assert_eq!(
            observation("COPY_QUOTA_ROOTS"),
            observation("COPY_ENTRY_ROOTS"),
            "the fatal copy quota grew active root capacity"
        );
    });
}

/// The fatal copy quota precedes the root frame, the backing reservation and
/// the view reservation.
#[test]
fn array_copy_quota_precedes_reservations() {
    array_copy_quota_observer_probe("new Uint8Array(new Array(32769));");
    array_copy_quota_observer_probe("new Float64Array(new Array(4097));");
    array_copy_quota_observer_probe("new Uint32Array(new Array(8193));");
}

/// Compat regression, not Micro evidence: only the two checked array brands
/// take the copy route. A view copy, a plain array-like object, an empty object
/// and a String first actual keep their existing refusal, and the String form
/// still reaches the owned-length route.
#[test]
fn array_copy_non_array_objects_refused() {
    assert!(run_bool(
        r#"
        var view = new Uint8Array(2);
        var errors = 0;
        try { new Uint8Array(view); } catch (e) {
            if (e.name === "TypeError" && e.message === "unsupported object class") errors = errors + 1;
        }
        try { new Float32Array(view); } catch (e) {
            if (e.name === "TypeError" && e.message === "unsupported object class") errors = errors + 1;
        }
        try { new Uint8Array({length: 2, 0: 1, 1: 2}); } catch (e) {
            if (e.name === "TypeError" && e.message === "unsupported object class") errors = errors + 1;
        }
        try { new Float64Array({}); } catch (e) {
            if (e.name === "TypeError" && e.message === "unsupported object class") errors = errors + 1;
        }
        try { new Uint32Array({length: 1}); } catch (e) {
            if (e.name === "TypeError" && e.message === "unsupported object class") errors = errors + 1;
        }
        if (errors !== 5) throw "object refusals";
        var text = new Uint8Array("12");
        text.length === 12 && text.byteLength === 12 && text[0] === 0;
    "#,
    ));
}

/// The copy route is selected by the first actual's checked brand alone. The
/// three-actual bound belongs to the ArrayBuffer window route, which is the
/// only one that reads offset and length; a fourth (or eighth) actual is
/// evaluated by the call path, never converted, and never truncates the copy.
#[test]
fn array_copy_trailing_actuals_any_count() {
    assert!(run_bool(
        r#"
        var hook = {valueOf: function(){ throw "converted"; }};
        var v = new Uint8Array([7], hook, hook, hook);
        if (v.length !== 1 || v.byteLength !== 1) throw "four actuals bounded the copy";
        if (v[0] !== 7 || v.buffer.byteLength !== 1) throw "four actuals truncated the copy";

        var w = new Int16Array([1, 2], 0, 0, 0, 0, 0, 0, 0);
        if (w.length !== 2 || w.byteLength !== 4 || w[1] !== 2) throw "eight actuals";

        var u = new Float64Array([1.5, -0], hook, hook);
        u.length === 2 && u[0] === 1.5 && 1 / u[1] === -Infinity;
    "#,
    ));
}

/// The captured length decodes through the full UInt32 domain, so a legal but
/// holey length above the 17-bit slot window reaches the exact checks instead
/// of an internal assertion: the guest index domain first, then the fatal byte
/// quota. A length at the legal index upper bound is still a quota failure.
#[test]
fn array_copy_large_length_quota() {
    // 65_536 and 65_537 are legal, holey array lengths past the slot decoder.
    assert_host_quota("try { new Uint8Array(new Array(65536)); } catch (e) { }");
    assert_host_quota("try { new Uint32Array(new Array(65537)); } catch (e) { }");
    // The largest legal array length (2^30-1) stays inside the guest index
    // domain, so the quota — not a RangeError — must be the answer.
    assert_host_quota("try { new Float64Array(new Array(1073741823)); } catch (e) { }");
    // The budget boundary itself still copies exactly.
    assert!(run_bool(
        r#"
        var v = new Uint8Array(new Array(32768));
        if (v.length !== 32768 || v.byteLength !== 32768) throw "boundary length";
        v.buffer.byteLength === 32768 && v[0] === 0 && v[32767] === 0;
    "#,
    ));
}

/// A `valueOf` that aliases the source and pushes to it reallocates the
/// source's backing. The copy keeps the first-round length snapshot and reads
/// every later slot through an address re-resolved from the caller-rooted
/// source handle, so it sees the moved directory row.
#[test]
fn array_copy_source_reallocation() {
    assert!(run_bool(
        r#"
        var box = {moved: 0, valueOf: function () {
            "use strict";
            if (this.moved === 0) {
                this.moved = 1;
                for (var k = 0; k < 40; k = k + 1) { this.src.push(100 + k); }
                this.src[1] = 42;
            }
            return 5;
        }};
        box.src = new Array(3);
        box.src[0] = box;
        box.src[1] = 2;
        box.src[2] = 3;
        var v = new Uint8Array(box.src);
        if (box.src.length !== 43) throw "source did not grow";
        if (v.length !== 3 || v.byteLength !== 3) throw "copy length not the snapshot";
        if (v[0] !== 5) throw "converted element";
        if (v[1] !== 42) throw "stale source address";
        v[2] === 3;
    "#,
    ));
}