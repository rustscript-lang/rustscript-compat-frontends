//! Production Lua frontend integration.
//!
//! Both `StrictLuaPlugin::parse_source` and
//! `StrictLuaPlugin::parse_module_imports` route through the production
//! lowering/admission pipeline (`execute`).

#[allow(dead_code)]
mod analysis;
#[allow(dead_code)]
mod ast;
#[allow(dead_code)]
mod lexer;
#[allow(dead_code)]
mod parser;
#[allow(dead_code)]
mod resolve;
// The integration harness compiles the same owner with the legacy heap tests,
// which depend on their test crate's support modules.
#[cfg(not(test))]
mod emit;
#[cfg(not(test))]
mod execute;
#[cfg(not(test))]
pub(super) mod fixed_module;
#[cfg(not(test))]
mod plan;
#[cfg(not(test))]
#[allow(dead_code)] // The shared heap also defines APIs outside the strict profile.
pub(super) mod runtime;
#[cfg(not(test))]
mod scalar;
#[cfg(not(test))]
use runtime::host_owner;

#[cfg(not(test))]
const _: () = {
    assert!(plan::S1A_ROOT_SLOTS == host_owner::ROOT_LIMIT);
    assert!(plan::S1A_CAPS.bindings == host_owner::USERDATA_LOCAL_LIMIT);
};

#[cfg(not(test))]
pub(super) use host_owner::catalog as strict_catalog;

#[cfg(not(test))]
pub(super) fn lower_strict(source: &str) -> Result<vm::FrontendIr, vm::ParseError> {
    execute::lower_production(source)
}

#[cfg(not(test))]
pub(super) fn strict_module_imports_at_path(
    source: &str,
    path: &std::path::Path,
) -> Result<Vec<vm::ModuleImport>, vm::SourcePathError> {
    execute::admit_at_path(source, path)
        .map_err(|error| vm::SourcePathError::Source(vm::SourceError::Parse(error)))?;
    Ok(Vec::new())
}
