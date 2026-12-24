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

/// Deferred: a realm-using fragment currently collides with the enclosing
/// program's synthetic `__guest_type_*` named structs at `append_fragment`
/// (`NamedStructConflict`), so the fragment is refused before it can run and
/// the throw channel cannot be exercised end to end.
///
/// The collision is not a frontend artifact: Core names every guest type
/// declaration `__guest_type_m<module>_s<index>` where the index is that
/// declaration's *alphabetical rank inside its compile* (CORE
/// `src/compiler/linker.rs:76-78` plus `local_type_names.sort()` in CORE
/// `src/compiler/source_loader/graph.rs`), and `append_fragment` compares the
/// two programs' declarations by that rank-derived name (CORE
/// `src/bytecode.rs` named-struct merge, `AppendError::NamedStructConflict`).
/// Two compiles that legitimately declare different type sets therefore
/// disagree about what `__guest_type_m0_s88` means. The frontend already
/// emits the same ten JS-side names in both compiles (verified:
/// `__CompatEs5Allocation` … `__Es5RegExpKernelResult`); the remaining
/// declarations come from the fixed TS prelude and from compiler-synthesized
/// nominal shapes, so identical decls cannot be produced frontend-side.
/// Closing this needs a Core append channel that re-keys fragment guest types
/// by declared name (or external root callable bindings), not Core-side
/// merging of unequal declarations.
#[ignore = "realm fragment append hits NamedStructConflict on rank-derived __guest_type_* names; needs a Core guest-type re-keying channel"]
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
/// Deferred at runtime: the fragment now needs the *realm* route (an
/// environment read is a heap helper call), and Core's `append_fragment`
/// refuses every realm fragment whose guest-type declaration set differs from
/// the enclosing program's — the same `NamedStructConflict` as the throw test
/// below, raised over rank-derived `__guest_type_*` names. This test starts
/// passing as soon as that Core channel exists.
#[ignore = "realm fragment append hits NamedStructConflict; lowering is covered by the globals wiring tests"]
#[test]
fn indirect_eval_sees_the_enclosing_realm_globals() {
    assert_guest_bool("var x=41;(1,eval)('x')===41", true);
}

/// A write from eval code to an enclosing global lands in the same
/// environment entry, so the parent observes it (ES5 global-variable
/// semantics for the names the enclosing program published). Same runtime
/// boundary as the read case above.
#[ignore = "realm fragment append hits NamedStructConflict; lowering is covered by the globals wiring tests"]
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
