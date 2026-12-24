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

/// Deferred on a Core *host-import slot* boundary, not on guest types.
///
/// With declared-name unification (CORE `append_fragment`'s
/// `plan_guest_type_renames`, PR #53 head `1a88a5f`) the fragment's guest type
/// declarations now append cleanly: `append_fragment` returns `Ok` and the
/// merged program carries both the parent's and the fragment's imports. Measured
/// on this pin with `var x=41;(1,eval)('x')===41`: the parent program has 16
/// imports, the merged program has 28.
///
/// Execution then stops at the fragment's *first* host call. CORE
/// `src/bytecode.rs` appends the fragment's imports after the parent's and
/// relocates every host-call operand by `delta_import` (the parent's import
/// count), but a VM bound through `HostFunctionRegistry::bind_vm_cached` gets
/// its slots positionally (`Vm::register_function`), leaving
/// `host_function_symbols` empty. `Vm::ensure_call_bindings` therefore takes its
/// legacy positional path and refuses every appended slot with
/// `InvalidCall(<parent import count>)` — here `InvalidCall(16)`, the first
/// appended slot.
///
/// The frontend imports only names the enclosing realm already declares
/// (`arrays::*`, `__compat_array_owner::*`, `typescript::throw_error`,
/// `compat_eval::realm_globals`), so adopting a parent slot for the same
/// name+arity would bind every appended slot. Closing this needs that Core
/// channel (append-time import adoption or a binding hook for appended slots);
/// no frontend-side binding change reaches it, because the registry bind path is
/// positional and a re-bind requires an unbound VM.
#[ignore = "Core append appends fragment host imports but a positionally-bound VM has no slots for them (InvalidCall at the first appended slot); needs append-time import adoption by name"]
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
/// Deferred at runtime on the same Core host-import slot boundary as the throw
/// test below: the guest-type half is fixed on this pin (`append_fragment`
/// adopts declared type names, so the realm fragment merges and installs —
/// 16 parent imports become 28), but the first appended host call is refused
/// with `InvalidCall(16)` because the VM binds hosts positionally and has no
/// slots past its own import count.
#[ignore = "realm fragment merges now, but its first appended host import has no VM slot (InvalidCall(16)); needs Core append-time import adoption by name"]
#[test]
fn indirect_eval_sees_the_enclosing_realm_globals() {
    assert_guest_bool("var x=41;(1,eval)('x')===41", true);
}

/// A write from eval code to an enclosing global lands in the same
/// environment entry, so the parent observes it (ES5 global-variable
/// semantics for the names the enclosing program published). Same Core
/// host-import slot boundary as the read case above.
#[ignore = "realm fragment merges now, but its first appended host import has no VM slot (InvalidCall(16)); needs Core append-time import adoption by name"]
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
