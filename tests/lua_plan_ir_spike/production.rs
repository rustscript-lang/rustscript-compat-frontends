use std::path::{Path, PathBuf};

use pd_vm_compat_frontends::{
    LUA_PLUGIN, LuaCollection, STRICT_LUA_PLUGIN, install_lua_runtime, strict_lua_compile_options,
};
use vm::{SourcePlugin, VmError, VmStatus};

#[test]
fn strict_weak_object_key_presence_plan_and_halt() {
    use super::{BuiltinOp, PlanErrorKind, plan};

    let source = include_str!("../fixtures/luajit/strict-weak-object-key/backref-kv-collect.lua");
    let planned = super::planned(source);
    let collect = planned
        .sites()
        .iter()
        .find(|site| site.decision.op() == BuiltinOp::CollectGarbageCollect)
        .unwrap();
    assert_eq!(collect.roots, [0, 1]); // owner and mode; key and value expired

    let plain = include_str!("../fixtures/luajit/strict-weak-object-key/plain-k-collect.lua");
    assert!(matches!(
        super::corruption_error(plain, plan::DraftCorruption::ExpiredRoot).kind,
        PlanErrorKind::RootNotLive { binding: 2, .. }
    ));

    for (file, expected) in [
        ("backref-k-collect.lua", false),
        ("backref-kv-collect.lua", true),
    ] {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/luajit/strict-weak-object-key")
            .join(file);
        let program =
            vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
                .unwrap()
                .program;
        let mut vm = super::bind_program(program, LuaCollection::Enabled);
        assert_eq!(vm.run().unwrap(), VmStatus::Halted, "{file}");
        assert_eq!(vm.stack(), &[vm::Value::Bool(expected)], "{file}");
    }

    let shadowed =
        super::plan_error("local owner = {}\nlocal next = {}\nreturn next(owner) == nil");
    assert!(
        matches!(shadowed.kind, PlanErrorKind::ShadowedBuiltin { spelling, .. } if spelling == "next")
    );
    let prefix = "local owner = {}\nlocal key = {}\n";
    for (tail, expected) in [
        ("return next() == nil", 0),
        ("return next(owner, nil) == nil", 2),
    ] {
        let error = super::plan_error(&format!("{prefix}{tail}"));
        assert!(
            matches!(error.kind, PlanErrorKind::WrongArity { expected: 1, actual } if actual == expected)
        );
    }
    for tail in [
        "return next(global) == nil",
        "return next({}) == nil",
        "return next(owner.key) == nil",
        "return next(owner)",
        "next(owner)",
        "return nil == next(owner)",
        "return next(owner) ~= nil",
        "return next(owner) == false",
        "return (next(owner) == nil)",
        "return rawlen(owner) == nil",
        "return next(owner) == nil, nil",
        "do return next(owner) == nil end",
        "return lua_internal.next_is_empty(owner)",
        "return next_is_empty(owner)",
        "owner[key] = {}",
        "owner[key] = global",
        "owner[key] = owner.value",
        "owner[key] = (owner)",
        "owner[key] = rawlen(owner)",
        "owner[key] = true",
        "local alias = owner\nowner[key] = alias",
    ] {
        assert!(
            STRICT_LUA_PLUGIN
                .parse_source(&format!("{prefix}{tail}"))
                .is_err(),
            "{tail}"
        );
    }
}

#[test]
fn strict_file_executes_exact_weak_table_one_or_two() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/file-entry-weak-self-cycle.lua");
    let program =
        vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
            .expect("strict weak-table file must compile")
            .program;
    for (mode, expected) in [(LuaCollection::Enabled, 1), (LuaCollection::Disabled, 2)] {
        let mut vm = super::bind_program(program.clone(), mode);
        for second_mode in [LuaCollection::Enabled, LuaCollection::Disabled] {
            assert!(matches!(
                install_lua_runtime(&mut vm, second_mode),
                Err(VmError::HostError(message)) if message.contains("already installed")
            ));
        }
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        let [result] = vm.stack() else {
            panic!("unexpected stack: {:?}", vm.stack());
        };
        super::assert_exact_int(result, expected);
    }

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
