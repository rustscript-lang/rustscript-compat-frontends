//! Same-VM fragment `eval` runtime slice.
//!
//! Indirect `(1,eval)(source)` compiles the text as a fragment of the running
//! VM program, appends it through the Core append seam, and executes it on the
//! same realm. Direct `eval(...)` stays a parse-time refusal; `Function` and
//! `load` stay seams.

use pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_eval_source;
use vm::{Value, Vm, VmStatus};

fn execute(source: &str) -> Value {
    let source = source.to_owned();
    std::thread::Builder::new()
        .stack_size(33_554_432)
        .spawn(move || {
            let mut machine: Vm = compile_javascript_es5_eval_source(&source)
                .unwrap_or_else(|error| panic!("source must compile: {source}\n{error:?}"));
            machine.set_jit_config(vm::JitConfig {
                enabled: false,
                ..*machine.jit_config()
            });
            machine.set_fuel(80_000_000);
            let status = machine
                .run()
                .unwrap_or_else(|error| panic!("guest execution: {error:?}; stack={:?}", machine.stack()));
            assert_eq!(status, VmStatus::Halted, "{source}");
            machine.stack().last().expect("completion value").clone()
        })
        .unwrap()
        .join()
        .unwrap()
}

fn assert_guest_bool(source: &str, expected: bool) {
    let result = execute(source);
    let Value::Map(ref fields) = result else {
        panic!("boxed Boolean result: {result:?}");
    };
    assert_eq!(
        fields.get(&Value::string("tag")),
        Some(&Value::Int(2)),
        "{source} => {result:?}"
    );
    assert_eq!(
        fields.get(&Value::string("flag")),
        Some(&Value::Bool(expected)),
        "{source}"
    );
}

#[test]
fn indirect_eval_adds_primitives_on_the_same_realm() {
    assert_guest_bool("(1,eval)('1+1')===2", true);
}

#[test]
fn indirect_eval_does_not_break_non_string_passthrough() {
    assert_guest_bool(
        "var a=(1,eval)(3),b=(1,eval)(),o={x:1},c=(1,eval)(o);a===3&&b===undefined&&c===o",
        true,
    );
}

/// Compile failure stays a realm error, never a host/VM abort. Until the
/// forced SyntaxError manifest is admitted by the bootstrap bound, the realm
/// TypeError allocator is the exact error the guest catches.
#[test]
fn indirect_eval_reports_compile_failure_as_realm_error() {
    assert_guest_bool(
        "var e=false;try{(1,eval)('var =');}catch(x){e=x.name==='TypeError';}e",
        true,
    );
}

/// An uncaught throw inside indirect-eval code reaches the enclosing `catch`
/// as the exact thrown value: the same object identity, not a copy and not a
/// string form.
///
/// Two fragment-mode seams had to agree with the enclosing realm, both keyed
/// on the enclosing program being the *owner* of the realm:
///
/// * The throw seam. Core PR #53 head `42338480` adopts a fragment import on
///   structural identity (`HostImportSchema::structurally_eq` — name, arity,
///   parameter value type/passing mode and return type; the catalog
///   fingerprint and parameter names are ignored), with candidates keyed on
///   `(name, arity, return_type)` before `adoptable_import` runs
///   (`plan_fragment_imports`). The throw seam is the one import a fragment
///   declares without calling: fragment lowering publishes an uncaught throw
///   as the realm's private Completion record instead of converting it to
///   `typescript::throw_error`, so no call site resolves that import.
///   Declared as arity 1 -> `Unknown` with no schema it never matched the
///   enclosing program's arity 1 -> `Null` slot with the catalog schema, was
///   appended as a schema-less 17th slot, and
///   `resolve_import_registry_slot` refused it
///   (`HostError("host import 'typescript::throw_error' has 1 catalog
///   overloads; full schema and fingerprint are required")`). Fragment
///   lowering now declares that seam with the catalog identity it validated
///   (`message`: `String` by value -> `Null`), so it adopts the parent slot
///   and the registry keeps that slot's catalog schema and fingerprint.
/// * The intrinsic root frame. The `throw {a:7}` value is a plain object
///   literal, so the fragment reads the realm's `Object.prototype` through
///   `__compat_es5_intrinsic_root`. That accessor asserted
///   `frame + 3 == selected capacity`, which is the *compiling unit's*
///   demand-derived capacity (`selected_root_capacity`). Fragment lowering
///   suppresses the intrinsic bootstrap (the enclosing realm already built
///   the bottom frame), so a fragment could never satisfy that equality and
///   every intrinsic read aborted with `HostError("assertion failed")`.
///   The capacity cell belongs to the program that bootstrapped the frame;
///   fragment mode no longer compares it against its own capacity and reads
///   the enclosing realm's entries instead.
#[test]
fn indirect_eval_guest_throw_carries_the_thrown_value() {
    assert_guest_bool(
        "var got=false;try{(1,eval)(\"throw {a:7}\");}catch(x){got=x.a===7;}got",
        true,
    );
}

/// The thrown value must cross the fragment seam as the *same* object, not a
/// structural copy: `x.a===7` alone would also pass for a clone. Comparing the
/// caught value with the parent's object by reference identity is the witness.
#[test]
fn indirect_eval_guest_throw_preserves_reference_identity() {
    assert_guest_bool(
        "var o={};var same=false;try{(1,eval)('throw o');}catch(e){same=e===o;}same",
        true,
    );
}

/// A fragment that allocates past the GC interval triggers the collector
/// inside the fragment, where the bottom root frame's capacity cell belongs
/// to the enclosing realm (a larger demand than the fragment's). The realm
/// keeps the exact capacity assert; the fragment must not compare the realm's
/// cell with its own. This also witnesses the thrown object's identity after
/// a collection.
#[test]
fn indirect_eval_fragment_collects_with_the_enclosing_realm_capacity() {
    assert_guest_bool(
        "var o={};var i=0;var t={};var same=false;try{(1,eval)('for(i=0;i<64;i=i+1){t={a:i};}throw o');}catch(e){same=e===o;}same",
        true,
    );
}


/// The fragment's throw seam is declared with the catalog identity the
/// enclosing program's slot carries. It is the one import a fragment declares
/// without calling, so no call site would ever attach the schema; adopting it
/// is what keeps the append from adding a schema-less slot. Realm lowering
/// keeps the schema-less `Unknown` declaration and resolves it at its throw
/// call site instead, so the identity is fragment-only.
#[test]
fn fragment_throw_seam_declares_the_enclosing_catalog_identity() {
    use pd_vm_compat_frontends::javascript::{JAVASCRIPT_ES5_FRAGMENT_PLUGIN, JAVASCRIPT_ES5_PLUGIN};
    use pd_vm_compat_frontends::runtime::eval::{extend_catalog, fragment_compile_options};
    use pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog;

    let catalog = extend_catalog(&reference_array_cli_effective_catalog());
    let realm_context = vm::SourceFrontendContext {
        source_id: 0,
        original_path: None,
        phase: vm::compiler::ParsePhase::Standalone,
        host_api_catalog: Some(&catalog),
        imports: &[],
    };
    let options = fragment_compile_options(None).expect("fragment catalog");
    let fragment_catalog = options.host_api_catalog().expect("fragment catalog");
    let fragment_context = vm::SourceFrontendContext {
        source_id: 0,
        original_path: None,
        phase: vm::compiler::ParsePhase::Standalone,
        host_api_catalog: Some(fragment_catalog),
        imports: &[],
    };
    let seam = |ir: &vm::FrontendIr| {
        ir.functions
            .iter()
            .find(|function| function.name == "typescript::throw_error")
            .expect("the throw seam declaration")
            .clone()
    };

    let fragment = vm::SourcePlugin::parse_source(&JAVASCRIPT_ES5_FRAGMENT_PLUGIN, "throw 1;", &fragment_context)
        .expect("a fragment throw is lowerable");
    let fragment_seam = seam(&fragment);
    assert_eq!(fragment_seam.arity, 1);
    assert_eq!(fragment_seam.return_type, vm::ValueType::Null);
    assert_eq!(fragment_seam.arg_schemas, vec![Some(vm::TypeSchema::String)]);
    assert_eq!(fragment_seam.return_schema, Some(vm::TypeSchema::Null));

    let realm = vm::SourcePlugin::parse_source(&JAVASCRIPT_ES5_PLUGIN, "throw 1;", &realm_context)
        .expect("realm throw is lowerable");
    let realm_seam = seam(&realm);
    assert_eq!(realm_seam.arity, 1);
    assert_eq!(
        realm_seam.return_type,
        vm::ValueType::Unknown,
        "realm lowering resolves the seam at its throw call site"
    );
    assert_eq!(realm_seam.return_schema, None);
}

#[test]
fn direct_eval_stays_a_parse_time_refusal() {
    for source in ["eval('1+2');", "eval(1);", "(eval)(1);"] {
        let error = match compile_javascript_es5_eval_source(source) {
            Ok(_) => panic!("direct eval must be refused: {source}"),
            Err(error) => error,
        };
        assert!(
            error
                .to_string()
                .contains("direct eval is not supported. Use (1,eval) instead for indirect"),
            "{source}: {error}"
        );
    }
}

/// A source that never mentions `eval` keeps its exact program bytes even
/// when it is compiled against the eval-extended catalog.
#[test]
fn eval_catalog_leaves_quiet_sources_byte_identical() {
    use pd_vm_compat_frontends::javascript::cli::javascript_es5_cli_compile_options;

    let flavor = pd_vm_compat_frontends::javascript::javascript_es5_flavor();
    let plain = vm::compile_source_with_flavor_and_options(
        "1+1;",
        flavor,
        javascript_es5_cli_compile_options(),
    )
    .expect("plain catalog compile");
    let catalog = pd_vm_compat_frontends::runtime::eval::extend_catalog(
        &pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog(),
    );
    let options = pd_vm_compat_frontends::javascript::javascript_es5_compile_options()
        .with_host_api_catalog(catalog);
    let widened = vm::compile_source_with_flavor_and_options("1+1;", flavor, options)
        .expect("eval catalog compile");
    assert_eq!(plain.program.code, widened.program.code);
    assert_eq!(plain.program.constants, widened.program.constants);
    assert_eq!(plain.program.imports, widened.program.imports);
}


/// Indirect eval code resolves names it does not declare against the
/// enclosing realm's shared global environment. The lowering contract is
/// verified end to end by
/// `javascript_es5_eval_globals_wiring_tests.rs` (the parent publishes its
/// entry layout, the fragment reads and writes the published entries).
///
/// Enforced at runtime on Core `42338480`: append-time import adoption compares
/// structural identity only, so the fragment's unchanged imports (compiled
/// against the pinned eval catalog, hence a different catalog fingerprint)
/// reuse the enclosing program's slots instead of appending duplicates. This
/// read-only slice adopts all of them and runs on the enclosing realm.
#[test]
fn indirect_eval_sees_the_enclosing_realm_globals() {
    assert_guest_bool("var x=41;(1,eval)('x')===41", true);
}

/// A write from eval code to an enclosing global lands in the same
/// environment entry, so the parent observes it (ES5 global-variable
/// semantics for the names the enclosing program published). Structurally
/// adopted imports (Core `42338480`) keep the fragment on the enclosing
/// realm's environment node, so the write is visible to the parent.
#[test]
fn indirect_eval_assignment_is_visible_to_the_parent() {
    assert_guest_bool("var x=1;(1,eval)('x=5');x===5", true)
}

/// Names the enclosing realm never declared are not globals of the realm:
/// the fragment refuses them at lowering, which reaches the guest as the
/// realm's error rather than a silently undefined value.
#[test]
fn indirect_eval_refuses_a_name_the_enclosing_realm_never_declared() {
    assert_guest_bool(
        "var e=false;try{(1,eval)('nope===1');}catch(x){e=x.name==='TypeError';}e",
        true,
    );
}

/// A parent with script bindings publishes its layout through
/// `compat_eval::bind_globals` even when the fragment itself is the primitive
/// `1+1` route: the publish path must stay silent and side-effect free (no
/// host debug output on every bind).
#[test]
fn indirect_eval_with_script_bindings_runs_a_primitive_fragment() {
    assert_guest_bool("var x=1;(1,eval)('1+1')===2", true);
}

/// A realm whose published layout outgrows the catalog description cap
/// (4096 bytes) must surface as the realm's compile-failure error, never as a
/// host panic or VM abort.
#[test]
fn indirect_eval_reports_an_oversized_pinned_layout_as_a_realm_error() {
    let mut source = String::new();
    for i in 0..120 {
        source.push_str(&format!("var g{i:0>38}=0;"));
    }
    source.push_str("var e=false;try{(1,eval)('1+1');}catch(x){e=x.name==='TypeError';}e");
    assert_guest_bool(&source, true);
}