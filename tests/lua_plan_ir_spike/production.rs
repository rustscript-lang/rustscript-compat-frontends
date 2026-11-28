use std::path::{Path, PathBuf};

use pd_vm_compat_frontends::{
    LUA_PLUGIN, LuaCollection, STRICT_LUA_PLUGIN, strict_lua_compile_options,
};
use vm::SourcePlugin;

#[test]
fn strict_file_executes_exact_weak_table_one_or_two() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/file-entry-weak-self-cycle.lua");
    let program =
        vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
            .expect("strict weak-table file must compile")
            .program;
    super::run_program(program.clone(), LuaCollection::Enabled, 1);
    super::run_program(program, LuaCollection::Disabled, 2);

    let source = std::fs::read_to_string(path).unwrap();
    assert!(
        LUA_PLUGIN.parse_source(&source).is_err(),
        "compatibility must not route to strict planning"
    );
}

#[test]
fn strict_hooks_refuse_compatibility_source_at_same_span() {
    let source = "-- first\r\nlocal result = 1 + 2\r\n";
    let strict = STRICT_LUA_PLUGIN
        .parse_source(source)
        .expect_err("strict admission");
    let discovery = STRICT_LUA_PLUGIN
        .parse_module_imports(source, Path::new("strict.lua"))
        .expect_err("strict discovery must plan the entire file");
    assert_eq!(strict.line, 2);
    assert!(
        matches!(discovery, vm::SourcePathError::Source(vm::SourceError::Parse(err)) if err.span == strict.span && err.message == strict.message)
    );
    assert!(LUA_PLUGIN.parse_source(source).is_ok());
    let span = strict.span.unwrap();
    assert_eq!(&source[span.lo..span.hi], "1 + 2");

    for spec in ["'./missing.rss'", "'lua_internal'"] {
        let source = format!("local m = require({spec})\nlocal t = {{}}\n");
        let path = Path::new("strict.lua");
        let lower = STRICT_LUA_PLUGIN.parse_source(&source).unwrap_err();
        let Err(vm::SourcePathError::Source(vm::SourceError::Parse(scan))) =
            STRICT_LUA_PLUGIN.parse_module_imports(&source, path)
        else {
            panic!("strict discovery must refuse the complete unit before any edge");
        };
        assert_eq!(lower.message, scan.message);
        assert_eq!(lower.span, scan.span);
        let span = scan.span.unwrap();
        assert_eq!(&source[span.lo..span.hi], spec);
    }
}
