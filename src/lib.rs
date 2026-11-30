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
/// Withdrawn from the documented API in stage one of the compatibility-lowering
/// retirement. No public entry point selects this plugin; it stays reachable
/// only so the integration-test harness can keep covering the legacy dialect.
/// It is deleted together with that harness at switchover.
#[doc(hidden)]
pub struct LuaPlugin;

pub static JAVASCRIPT_PLUGIN: JavaScriptPlugin = JavaScriptPlugin;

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
/// This entry no longer selects any Lua plugin, so a `.lua` path is rejected
/// by the loader before any frontend runs. Lua is served exclusively by
/// `strict_lua_compile_options()`.
pub fn compile_options() -> vm::CompileSourceFileOptions {
    plugins()
        .into_iter()
        .fold(vm::CompileSourceFileOptions::new(), |options, plugin| {
            options.with_source_plugin(plugin)
        })
}

/// Explicit opt-in to the sealed S1a weak-table profile. The existing Lua
/// plugin and `compile_options()` keep their compatibility semantics.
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
        _path: &Path,
    ) -> Result<Vec<ModuleImport>, SourcePathError> {
        lua::strict_module_imports(source)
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
