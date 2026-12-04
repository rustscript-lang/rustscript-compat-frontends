use std::{fs, path::Path};

use pd_vm_compat_frontends::STRICT_LUA_PLUGIN;
use vm::{ParseError, SourceError, SourcePathError, SourcePlugin};

fn assert_plain_strict_refusal(
    file: &str,
    phase: &str,
    reason: &str,
    line: usize,
    offending: &str,
) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-fixed-module")
        .join(file);
    let source = fs::read_to_string(&path).expect("read real Lua fixture");
    let Err(SourcePathError::Source(SourceError::Parse(discovery))) =
        STRICT_LUA_PLUGIN.parse_module_imports(&source, &path)
    else {
        panic!("{}: ordinary Strict discovery must refuse", path.display());
    };
    let Err(lowering) = STRICT_LUA_PLUGIN.parse_source(&source) else {
        panic!("{}: ordinary Strict lowering must refuse", path.display());
    };
    for (hook, error) in [("discovery", discovery), ("lowering", lowering)] {
        let ParseError {
            line: actual_line,
            message,
            span,
            ..
        } = error;
        let span = span.expect("frontend must report a byte span");
        assert_eq!(actual_line, line, "{file} {hook}: {message}");
        assert_eq!(
            source.get(span.lo..span.hi),
            Some(offending),
            "{file} {hook}: {message}"
        );
        assert!(
            message.starts_with(phase) && message.contains(reason),
            "{file} {hook}: {message}"
        );
        println!("{} {hook}: {message}", path.display());
    }
}

#[test]
fn plain_strict_require_refuses_in_analyze() {
    for (file, line) in [
        ("write-first-read-second.lua", 1),
        ("write-second-read-first.lua", 1),
        ("after-last-local-and-collect.lua", 2),
    ] {
        assert_plain_strict_refusal(
            file,
            "Analyze refusal",
            "ImportRefused",
            line,
            "'pd_fixed_bundle_fixture'",
        );
    }
}

#[test]
fn plain_strict_standalone_module_refuses_in_plan() {
    assert_plain_strict_refusal(
        "module.lua",
        "Plan refusal",
        "non-call return value",
        3,
        "t",
    );
}
