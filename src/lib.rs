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
    FrontendImportSyntax, FrontendIr, ModuleImport, ParseError, ParserDialect, SourceFlavor,
    SourcePathError, SourcePlugin,
};

pub struct JavaScriptPlugin;

/// Legacy permissive Lua dialect: Lua extended with `?.`, `??`, `?:`, `pub fn`,
/// and bare expression statements.
///
/// Hidden compatibility entry kept for the retiring dialect in stage one of the
/// compatibility-lowering retirement. Neither `plugins()` nor
/// `compile_options()` selects it, but it is not test-only: any downstream crate
/// can still construct `LuaPlugin` and pass it to
/// `CompileSourceFileOptions::with_source_plugin`. It is deleted at switchover
/// together with the legacy dialect.
#[doc(hidden)]
pub struct LuaPlugin;

pub static JAVASCRIPT_PLUGIN: JavaScriptPlugin = JavaScriptPlugin;

/// The default plugin set: JavaScript only.
///
/// `LuaPlugin` is deliberately absent, so a `.lua` path compiled through
/// `compile_options()` is rejected by the loader with
/// `MissingFrontendPlugin(Lua)` before any frontend runs.
pub fn plugins() -> [&'static dyn SourcePlugin; 1] {
    [&JAVASCRIPT_PLUGIN]
}

impl SourcePlugin for JavaScriptPlugin {
    fn flavor(&self) -> SourceFlavor {
        SourceFlavor::JavaScript
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["js", "mjs"]
    }

    fn import_syntax(&self) -> FrontendImportSyntax {
        FrontendImportSyntax::JavaScript
    }

    fn parse_source(&self, source: &str) -> Result<FrontendIr, ParseError> {
        javascript::lower_to_ir(source)
    }

    fn parser_dialect(&self) -> Option<&'static dyn ParserDialect> {
        Some(javascript::parser_dialect())
    }

    fn parse_module_imports(
        &self,
        source: &str,
        _path: &Path,
    ) -> Result<Vec<ModuleImport>, SourcePathError> {
        Ok(source_loader::parse_js_imports(source))
    }
}

/// Serves the legacy dialect to callers that construct `LuaPlugin` themselves.
impl SourcePlugin for LuaPlugin {
    fn flavor(&self) -> SourceFlavor {
        SourceFlavor::Lua
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["lua"]
    }

    fn import_syntax(&self) -> FrontendImportSyntax {
        FrontendImportSyntax::Lua
    }

    fn parse_source(&self, source: &str) -> Result<FrontendIr, ParseError> {
        lua::lower_to_ir(source)
    }

    fn parse_module_imports(
        &self,
        source: &str,
        _path: &Path,
    ) -> Result<Vec<ModuleImport>, SourcePathError> {
        lua::module_imports(source)
    }
}

/// JavaScript-only compile options.
///
/// This entry selects no Lua plugin, so a `.lua` path is rejected by the loader
/// with `MissingFrontendPlugin(Lua)` before any frontend runs. The default
/// entry therefore serves JavaScript alone: Lua reaches this crate either
/// through `strict_lua_compile_options()` or through the hidden `LuaPlugin`
/// compatibility entry, which downstream code can still construct for the
/// retiring dialect.
pub fn compile_options() -> vm::CompileSourceFileOptions {
    plugins()
        .into_iter()
        .fold(vm::CompileSourceFileOptions::new(), |options, plugin| {
            options.with_source_plugin(plugin)
        })
}

/// Explicit opt-in to the sealed S1a weak-table profile. It selects JavaScript
/// and the sealed strict Lua plugin; the default `compile_options()` entry
/// serves JavaScript only, and the legacy permissive dialect is reachable only
/// through the hidden `LuaPlugin` compatibility entry.
#[cfg(not(test))]
pub struct StrictLuaPlugin;

#[cfg(not(test))]
pub static STRICT_LUA_PLUGIN: StrictLuaPlugin = StrictLuaPlugin;

#[cfg(not(test))]
impl SourcePlugin for StrictLuaPlugin {
    fn flavor(&self) -> SourceFlavor {
        SourceFlavor::Lua
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["lua"]
    }

    fn import_syntax(&self) -> FrontendImportSyntax {
        FrontendImportSyntax::Lua
    }

    fn parse_source(&self, source: &str) -> Result<FrontendIr, ParseError> {
        lua::lower_strict(source)
    }

    fn parse_module_imports(
        &self,
        source: &str,
        path: &Path,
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
