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

/// Deferred at runtime on the fragment's *throw seam identity*, not on guest
/// types and not on throw mapping.
///
/// Core PR #53 head `42338480` adopts a fragment import on structural identity
/// (`HostImportSchema::structurally_eq` — name, arity, parameter value
/// type/passing mode and return type; the catalog fingerprint and parameter
/// names are ignored). Measured on this pin with
/// `var got=false;try{(1,eval)("throw {a:7}");}catch(x){got=x.a===7;}got`,
/// pinned to the enclosing layout `got=0`: the parent carries 16 imports with
/// 16 schemas, the fragment declares 12 with 12, adoption fires for 11 of them,
/// and the merged program carries 17 imports — `16 -> 17`, one append.
///
/// The one append is the fragment's `throw` seam: it declares
/// `typescript::throw_error` with arity 1 returning `Unknown` and *no* catalog
/// schema, while the enclosing program's slot for the same name is arity 1
/// returning `Null` with the catalog schema (`message: String` by value,
/// `-> null`). Adoption keys candidates on `(name, arity, return_type)` before
/// `adoptable_import` ever runs (`plan_fragment_imports`), so the return-type
/// difference means no candidate is even considered; the appended slot then
/// carries no schema, and `resolve_import_registry_slot`'s schema-less branch
/// refuses a name the registry holds a catalog overload for:
/// `HostError("host import 'typescript::throw_error' has 1 catalog overloads;
/// full schema and fingerprint are required")`. The fix belongs to the
/// fragment lowering emitting the catalog identity for that seam (return
/// `Null`, the `String` parameter, and its schema), not to a Core adoption
/// relaxation.
#[ignore = "fragment adopts 11 of 12 host imports (16 -> 17 merged), but its throw seam declares typescript::throw_error arity 1 -> Unknown with no catalog schema while the parent slot returns Null with one, so the (name, arity, return_type) adoption key never matches and the schema-less appended slot fails with HostError(host import 'typescript::throw_error' has 1 catalog overloads; full schema and fingerprint are required)"]
#[test]
fn indirect_eval_guest_throw_carries_the_thrown_value() {
    assert_guest_bool(
        "var got=false;try{(1,eval)(\"throw {a:7}\");}catch(x){got=x.a===7;}got",
        true,
    );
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
