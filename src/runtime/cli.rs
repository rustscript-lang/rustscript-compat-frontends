use std::sync::Arc;

use vm::{HostFunctionRegistry, cli::CliHostServices};

use super::array::OwnedArrayLimits;

/// The accepted reference-array descriptor set installed into every fresh CLI
/// registry: the shared array/owned-array/snapshot/scalar-math/Error adapters
/// plus the exact Core numeric builtins the unchanged generator modules use.
fn reference_array_host_registry(
    catalog: &vm::HostApiCatalog,
) -> vm::VmResult<HostFunctionRegistry> {
    let mut registry = HostFunctionRegistry::new();
    crate::runtime::array::typescript_array_host_module()
        .install_from_catalog(&mut registry, catalog)?;
    crate::runtime::array::typescript_owned_array_host_module()
        .install_from_catalog(&mut registry, catalog)?;
    crate::runtime::array::typescript_array_snapshot_host_module()
        .install_from_catalog(&mut registry, catalog)?;
    crate::runtime::scalar_math::typescript_scalar_math_host_module()
        .install_from_catalog(&mut registry, catalog)?;
    crate::runtime::scalar_error::typescript_error_host_module()
        .install_from_catalog(&mut registry, catalog)?;
    // The exact Core numeric builtins the accepted generator tests already
    // prove: reference-array sources keep using Core for `Math.floor`,
    // `Math.sqrt`, `**`, `Math.round` and `isNaN`; only `Math.random` comes
    // from the Compat adapter.
    for builtin in [
        "math::floor",
        "math::sqrt",
        "math::round",
        "math::powf",
        "math::is_nan",
        "math::is_finite",
    ] {
        registry.allow_builtin(builtin)?;
    }
    Ok(registry)
}

/// Exact effective catalog shared by the ordinary default compiler and CLI,
/// and by the explicit reference-array mode: the accepted reference-array
/// catalog (array, owned-array, snapshot and scalar-math descriptors) plus the
/// accepted scalar `typescript::throw_error` adapter the unchanged
/// `factorial.ts` and `fibonacci.ts` modules genuinely contain. The JavaScript
/// ES5 frontend uses this same accepted boundary; no descriptor is added for a
/// separate JavaScript mode. Compiler and registry share this one catalog; it
/// never overwrites a conflicting explicit catalog (Core still refuses those).
pub fn reference_array_cli_effective_catalog() -> Arc<vm::HostApiCatalog> {
    let base = crate::reference_array_effective_catalog();
    let error = crate::runtime::scalar_error::typescript_error_host_module()
        .catalog()
        .expect("scalar error adapter catalog should build");
    let mut builder = vm::HostApiCatalog::builder();
    for resource in base.resources() {
        builder.resource(resource.clone());
    }
    for function in base.functions().iter().chain(error.functions()) {
        builder.function(function.clone());
    }
    Arc::new(
        builder
            .build()
            .expect("selected CLI effective catalog should build"),
    )
}

/// Compile options for the selected CLI route: the same explicit
/// reference-array source plugins with [`reference_array_cli_effective_catalog`].
pub fn reference_array_cli_compile_options() -> vm::CompileSourceFileOptions {
    vm::CompileSourceFileOptions::new()
        .with_source_plugin(&crate::TYPESCRIPT_REFERENCE_ARRAY_PLUGIN)
        .with_source_plugin(&crate::LUA_PLUGIN)
        .with_host_api_catalog(reference_array_cli_effective_catalog())
}

/// Default CLI host services for one VM.
///
/// The ordinary default route and the explicit reference-array mode use the
/// same exact composition: the shared compiler catalog, a fresh registry per
/// VM installing the accepted array/owned-array/snapshot/scalar-math/Error
/// descriptors, source capture certification, and per-VM owned-array
/// initialization. The ordinary default route also registers the existing
/// JavaScript ES5 source frontend, so this is the one service boundary for
/// `.ts`, `.mts`, `.lua`, `.js` and Core-native `.rss`. Owned-array
/// initialization installs the existing backend state and does not allocate a
/// JavaScript realm or host resource for non-JavaScript programs.
pub fn typescript_cli_host_services() -> CliHostServices<'static> {
    typescript_reference_array_cli_host_services()
}

/// Builds the exact production host services for one CLI VM.
///
/// The ordinary default CLI calls the default-limits variant below; the
/// explicit reference-array mode and `typescript_cli_host_services()` share
/// this same composition. It uses the same effective catalog the explicit
/// reference-array compiler uses, a fresh registry per VM installing the
/// accepted production descriptors with Core's exact `math::floor` builtin
/// retained, source capture certification, and the accepted per-VM
/// owned-array initialization under the given quotas.
///
/// Beyond the four array/m randomness descriptors proven by the
/// reference-array tests (manual arrays, B1 owned arrays, typed snapshot
/// boundary, scalar-math randomness), this also installs the accepted
/// scalar `typescript::throw_error` adapter and the exact Core numeric
/// builtins proven by the generator tests (`math::sqrt`, `math::round`,
/// `math::powf`, `math::is_nan`, `math::is_finite`). The four unchanged
/// upstream modules genuinely need them: `factorial.ts` and `fibonacci.ts`
/// contain `throw new Error(...)`, and `fibonacci.ts` calls `Math.sqrt`,
/// `**`, `Math.round` and `isNaN`. Without the identical descriptors the
/// generator tests already accept, those byte-unchanged modules cannot even
/// compile in the selected mode, which would defeat the joint four-module
/// goal. Compiler and registry share this one exact catalog.
///
/// The factory owns no global state; each VM gets its own registry binding
/// and scope-local owner directory. Conflicting explicit compiler catalogs
/// keep Core's existing refusal.
pub fn typescript_reference_array_cli_host_services_with_limits(
    limits: OwnedArrayLimits,
) -> CliHostServices<'static> {
    let catalog = reference_array_cli_effective_catalog();
    let registry_catalog = Arc::clone(&catalog);
    CliHostServices::new(catalog, move || {
        reference_array_host_registry(&registry_catalog)
    })
    .with_capture_certification()
    .with_vm_init(move |machine| {
        crate::runtime::array::initialize_typescript_owned_arrays(machine, limits)
    })
}

/// Same production selected-mode services with the default owned-array
/// quotas. The binary consumes this; tests needing tighter budgets use
/// [`typescript_reference_array_cli_host_services_with_limits`].
pub fn typescript_reference_array_cli_host_services() -> CliHostServices<'static> {
    typescript_reference_array_cli_host_services_with_limits(OwnedArrayLimits::default())
}
