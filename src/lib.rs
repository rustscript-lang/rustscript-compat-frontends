//! JavaScript and strict Lua frontends for `pd-vm`.
//!
//! To execute or resume a bound strict Lua VM, use
//! [`LuaCollection::run_vm`](crate::LuaCollection::run_vm), with or without a
//! debugger. Sealed finalizer dispatch saves the scheduler threshold. This
//! boundary restores it on a VM error or an invoke-only halt; fuel yields and
//! host waits leave the bracket open for resumption. Calling Core's
//! `Vm::run` or `Vm::run_with_debugger` directly bypasses that terminal cleanup.

mod javascript;
mod js_namespace;
#[path = "frontends/lua/mod.rs"]
mod lua;
mod source_loader;

#[cfg(not(test))]
pub use lua::runtime::host_owner::{
    Collection as LuaCollection, install as install_lua_runtime, register_lua_hosts,
};

#[cfg(not(test))]
const _: () = {
    // Compare the actual library items before pointer coercion: even a
    // wrapper with the same signature has a distinct function-item type.
    const fn same_item<T: Copy>(_: T, _: T) {}
    same_item(register_lua_hosts, lua::runtime::host_owner::register);
};

use std::path::Path;

use vm::{
    FrontendId, FrontendIr, FrontendTypingPolicy, ModuleImport, ParseError, ParserDialect,
    SourceFlavor, SourceFrontendContext, SourceFrontendDescriptor, SourcePathError, SourcePlugin,
};

pub const LUA_FRONTEND_ID: FrontendId = FrontendId::new("lua");
pub const LUA_FLAVOR: SourceFlavor = SourceFlavor::Plugin(LUA_FRONTEND_ID);

pub struct JavaScriptPlugin;

pub static JAVASCRIPT_PLUGIN: JavaScriptPlugin = JavaScriptPlugin;

/// The default plugin set: JavaScript only.
///
/// No Lua plugin is included in the default set, so a `.lua` path compiled
/// through `compile_options()` is rejected by the loader with
/// `UnsupportedExtension("lua")` before any frontend runs.
pub fn plugins() -> [&'static dyn SourcePlugin; 1] {
    [&JAVASCRIPT_PLUGIN]
}

impl SourcePlugin for JavaScriptPlugin {
    fn descriptor(&self) -> SourceFrontendDescriptor {
        SourceFrontendDescriptor {
            id: FrontendId::new("javascript"),
            extensions: &["js", "mjs"],
            typing_policy: FrontendTypingPolicy::Dynamic,
            supports_ownership_checking: false,
        }
    }

    fn parse_source(
        &self,
        source: &str,
        _context: &SourceFrontendContext<'_>,
    ) -> Result<FrontendIr, ParseError> {
        javascript::lower_to_ir(source)
    }

    fn parser_dialect(&self) -> Option<&'static dyn ParserDialect> {
        Some(javascript::parser_dialect())
    }

    fn parse_module_imports(
        &self,
        source: &str,
        _path: &Path,
        _context: &SourceFrontendContext<'_>,
    ) -> Result<Vec<ModuleImport>, SourcePathError> {
        Ok(source_loader::parse_js_imports(source))
    }
}

/// JavaScript-only compile options.
///
/// This entry selects no Lua plugin, so a `.lua` path is rejected by the loader
/// with `UnsupportedExtension("lua")` before any frontend runs. The default
/// entry therefore serves JavaScript alone; Lua reaches this crate through
/// `strict_lua_compile_options()` and `StrictLuaPlugin`.
pub fn compile_options() -> vm::CompileSourceFileOptions {
    plugins()
        .into_iter()
        .fold(vm::CompileSourceFileOptions::new(), |options, plugin| {
            options.with_source_plugin(plugin)
        })
}

/// Production Lua `SourcePlugin` backed by the general strict Lua lowering
/// pipeline. Selected explicitly through `strict_lua_compile_options()`; the
/// default `compile_options()` entry serves JavaScript only.
#[cfg(not(test))]
pub struct StrictLuaPlugin;

#[cfg(not(test))]
pub static STRICT_LUA_PLUGIN: StrictLuaPlugin = StrictLuaPlugin;

#[cfg(not(test))]
pub(crate) fn attach_lua_host_catalog_metadata(
    mut ir: FrontendIr,
    context: &SourceFrontendContext<'_>,
) -> Result<FrontendIr, ParseError> {
    let Some(catalog) = context.host_api_catalog else {
        return Ok(ir);
    };
    if let Some(metadata) = ir.host_api_metadata.as_ref()
        && metadata.fingerprint() != catalog.fingerprint()
    {
        return Err(ParseError::new(
            "frontend IR host metadata belongs to a different caller catalog",
        ));
    }
    let mut indices: Vec<u16> = ir
        .functions
        .iter()
        .filter(|function| {
            !ir.function_impls.contains_key(&function.index)
                && !catalog.functions_named(&function.name).is_empty()
                && ir
                    .host_api_metadata
                    .as_ref()
                    .is_none_or(|metadata| metadata.candidates(function.index).is_none())
        })
        .map(|function| function.index)
        .collect();
    indices.sort_unstable();
    for index in indices {
        let Some(pos) = ir.functions.iter().position(|f| f.index == index) else {
            continue;
        };
        let original = ir.functions.remove(pos);
        let installed = context.install_host_function(&mut ir, &original.name, original.arity)?;
        if installed != original.index {
            return Err(ParseError::new(format!(
                "host catalog metadata binding moved function '{}' from index {} to {installed}",
                original.name, original.index
            )));
        }
        if let Some(synth_pos) = ir.functions.iter().position(|f| f.index == installed) {
            ir.functions.remove(synth_pos);
        }
        ir.functions.insert(pos, original);
    }
    Ok(ir)
}

#[cfg(not(test))]
impl SourcePlugin for StrictLuaPlugin {
    fn descriptor(&self) -> SourceFrontendDescriptor {
        SourceFrontendDescriptor {
            id: LUA_FRONTEND_ID,
            extensions: &["lua"],
            typing_policy: FrontendTypingPolicy::Dynamic,
            supports_ownership_checking: false,
        }
    }

    fn parse_source(
        &self,
        source: &str,
        context: &SourceFrontendContext<'_>,
    ) -> Result<FrontendIr, ParseError> {
        let ir = lua::lower_strict(source)?;
        attach_lua_host_catalog_metadata(ir, context)
    }

    fn parse_module_imports(
        &self,
        source: &str,
        path: &Path,
        _context: &SourceFrontendContext<'_>,
    ) -> Result<Vec<ModuleImport>, SourcePathError> {
        lua::strict_module_imports_at_path(source, path)
    }
}

/// Select strict Lua before reading source and validate its canonical catalog.
/// The strict Lua plugin uses that catalog locally to emit exact host calls;
/// it is not a compile-wide catalog for JavaScript or RustScript modules.
/// Registry registration and per-VM runtime installation are separate.
#[cfg(not(test))]
pub fn strict_lua_compile_options() -> Result<vm::CompileSourceFileOptions, vm::VmError> {
    lua::strict_catalog()?;
    Ok(vm::CompileSourceFileOptions::new()
        .with_source_plugin(&JAVASCRIPT_PLUGIN)
        .with_source_plugin(&STRICT_LUA_PLUGIN))
}

/// Internal bridge for the Compat file runner's opt-in mode.
#[cfg(not(test))]
#[doc(hidden)]
pub fn run_strict_module_files(
    main: &Path,
    name: &str,
    module: &Path,
    fuel: Option<std::num::NonZeroU64>,
) -> Result<Vec<vm::Value>, Box<dyn std::error::Error>> {
    lua::fixed_module::run_files(main, name, module, fuel)
}
