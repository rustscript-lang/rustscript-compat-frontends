//! Section 4 library pins. Each positive file runs through `pd-vm-compat-run`.
//!
//! `LUAJIT_ORACLE`, when set, must be LuaJIT `96f7b297` built with
//! `LUAJIT_ENABLE_LUA52COMPAT`. The comparison uses `-E -joff`. Ordinary Cargo
//! still asserts the Strict halt. Set `LUAJIT_ORACLE_REQUIRED=1` to fail when
//! the oracle is absent. This module does not implement `coroutine.*`, GC,
//! control flow, or `pcall`.

use std::path::{Path, PathBuf};
use std::process::Command;

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn fixture(relative: &str) -> PathBuf {
    manifest_dir().join(relative)
}

fn cli() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"));
    command.env_remove("LUAJIT_ORACLE");
    command.env_remove("LUAJIT_ORACLE_REQUIRED");
    command
}

fn output_text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).expect("runner output is UTF-8")
}

fn assert_halt(label: &str, path: &Path, stack: &str) {
    let output = cli().arg(path).output().expect("launch pd-vm-compat-run");
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(
        output.status.success(),
        "{label}: runner failed: {stderr}{stdout}"
    );
    assert!(stderr.is_empty(), "{label}: unexpected stderr: {stderr}");
    assert!(
        stdout.contains(stack),
        "{label}: expected {stack} in {stdout}"
    );
    assert_eq!(
        stdout.matches("stack:").count(),
        1,
        "{label}: one halt stack"
    );
}

fn assert_refused(label: &str, path: &Path, marker: &str) {
    let output = cli().arg(path).output().expect("launch pd-vm-compat-run");
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    let combined = format!("{stderr}{stdout}");
    assert!(
        !output.status.success(),
        "{label}: unsupported source halted: {combined}"
    );
    assert!(
        combined.contains(marker),
        "{label}: missing {marker} in {combined}"
    );
    assert!(
        !combined.contains("invalid Lua syntax"),
        "{label}: refusal must not be a syntax ban: {combined}"
    );
}

fn configured_oracle() -> Option<String> {
    match std::env::var("LUAJIT_ORACLE") {
        Ok(path) if !path.is_empty() => Some(path),
        Ok(_) => panic!("LUAJIT_ORACLE is empty"),
        Err(std::env::VarError::NotPresent) => {
            assert!(
                !matches!(std::env::var("LUAJIT_ORACLE_REQUIRED").as_deref(), Ok("1")),
                "LUAJIT_ORACLE is unset and LUAJIT_ORACLE_REQUIRED=1"
            );
            None
        }
        Err(std::env::VarError::NotUnicode(_)) => panic!("LUAJIT_ORACLE is not UTF-8"),
    }
}

fn oracle_command(oracle: &str) -> Command {
    let mut command = Command::new(oracle);
    for (key, _) in std::env::vars() {
        if key.starts_with("LUA") {
            command.env_remove(key);
        }
    }
    command.arg("-E").arg("-joff");
    command
}

fn oracle_return(path: &Path) -> Option<String> {
    let oracle = configured_oracle()?;
    let source = path.to_str().expect("fixture path is UTF-8");
    let driver = format!(
        "local f = assert(loadfile({source:?}))\n\
         local value = f()\n\
         if type(value) == \"number\" then\n\
             io.write(string.format(\"%.17g\", value), \"\\n\")\n\
         elseif type(value) == \"string\" then\n\
             io.write(string.format(\"%q\", value), \"\\n\")\n\
         elseif value == nil then\n\
             io.write(\"nil\\n\")\n\
         else\n\
             io.write(type(value), \"\\n\")\n\
         end\n"
    );
    let output = oracle_command(&oracle)
        .arg("-e")
        .arg(driver)
        .output()
        .expect("launch LuaJIT oracle");
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(
        output.status.success(),
        "oracle failed for {}: {stderr}{stdout}",
        path.display()
    );
    Some(stdout)
}

fn assert_oracle_return(path: &Path, expected: &str) {
    let Some(actual) = oracle_return(path) else {
        return;
    };
    assert_eq!(actual.trim(), expected, "{}", path.display());
}

#[test]
fn rawlen_string_and_table_match_the_library() {
    let string = fixture("tests/fixtures/luajit/lua52-stdlib/rawlen-string.lua");
    let table = fixture("tests/fixtures/luajit/lua52-stdlib/rawlen-table.lua");
    assert_halt("rawlen string", &string, "stack: [Float(2.0)]");
    assert_halt("rawlen table", &table, "stack: [Float(3.0)]");
    assert_oracle_return(&string, "2");
    assert_oracle_return(&table, "3");
}

#[test]
fn rawlen_ignores_len_while_hash_uses_it() {
    let raw = fixture("tests/fixtures/luajit/lua52-stdlib/rawlen-ignores-len.lua");
    let hash = fixture("tests/fixtures/luajit/strict-table-length/after-collect.lua");
    assert_halt("rawlen ignores __len", &raw, "stack: [Float(2.0)]");
    assert_halt("__len", &hash, "stack: [Float(37.0)]");
    assert_oracle_return(&raw, "2");
    assert_oracle_return(&hash, "37");
}

#[test]
fn pairs_and_ipairs_hooks_match_the_library() {
    let cases = [
        (
            "tests/fixtures/luajit/pairs-custom.lua",
            "stack: [Float(13.0)]",
            "13",
        ),
        (
            "tests/fixtures/luajit/ipairs-custom.lua",
            "stack: [Float(13.0)]",
            "13",
        ),
        (
            "tests/fixtures/luajit/pairs-empty-meta.lua",
            "stack: [Float(32.0)]",
            "32",
        ),
        (
            "tests/fixtures/luajit/ipairs-empty-meta.lua",
            "stack: [Float(2.0)]",
            "2",
        ),
    ];
    for (relative, stack, oracle) in cases {
        let path = fixture(relative);
        assert_halt(relative, &path, stack);
        assert_oracle_return(&path, oracle);
    }
}

#[test]
fn table_pack_and_unpack_match_the_library() {
    let pack = fixture("tests/fixtures/luajit/lua52-stdlib/pack-n.lua");
    let unpack = fixture("tests/fixtures/luajit/lua52-stdlib/unpack-bounds.lua");
    let packed_text = fixture("tests/fixtures/luajit/strict-pack-text.lua");
    let unpacked_text = fixture("tests/fixtures/luajit/strict-unpack-text.lua");
    assert_halt("table.pack n", &pack, "stack: [Float(3.0)]");
    assert_halt("table.unpack bounds", &unpack, "stack: [Float(20.0)]");
    assert_halt("packed text n", &packed_text, "stack: [Float(6.0)]");
    assert_halt(
        "unpacked text",
        &unpacked_text,
        "stack: [Bytes([97, 0, 98])]",
    );
    assert_oracle_return(&pack, "3");
    assert_oracle_return(&unpack, "20");
    assert_oracle_return(&packed_text, "6");
    assert_oracle_return(&unpacked_text, "\"a\\0b\"");
}

#[test]
fn require_cache_returns_the_module_table() {
    let module = fixture("tests/fixtures/luajit/strict-fixed-module/module.lua");
    let caller = fixture("tests/fixtures/luajit/strict-fixed-module/write-first-read-second.lua");
    let output = cli()
        .arg("--strict-module")
        .arg("pd_fixed_bundle_fixture")
        .arg(&module)
        .arg(&caller)
        .output()
        .expect("launch strict module runner");
    let stdout = output_text(&output.stdout);
    let stderr = output_text(&output.stderr);
    assert!(
        output.status.success(),
        "require cache failed: {stderr}{stdout}"
    );
    assert!(stderr.is_empty(), "require cache stderr: {stderr}");
    assert!(
        stdout.contains("stack: [Float(73.0)]"),
        "cached module return was not observed: {stdout}"
    );

    let Some(oracle) = configured_oracle() else {
        return;
    };
    let dir = std::env::temp_dir().join(format!(
        "lua52-stdlib-require-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("oracle module dir");
    let cleanup = dir.clone();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        std::fs::copy(&module, dir.join("pd_fixed_bundle_fixture.lua")).expect("copy module");
        let directory = dir.to_str().expect("temp dir is UTF-8");
        let driver = format!(
            "package.path = {directory:?} .. \"/?.lua\"\n\
             local first = require(\"pd_fixed_bundle_fixture\")\n\
             first[1] = 73\n\
             local second = require(\"pd_fixed_bundle_fixture\")\n\
             io.write(tostring(second[1]), \"\\n\")\n\
             io.write(first == second and \"same\\n\" or \"different\\n\")\n"
        );
        let output = oracle_command(&oracle)
            .arg("-e")
            .arg(driver)
            .output()
            .expect("launch require oracle");
        let stdout = output_text(&output.stdout);
        let stderr = output_text(&output.stderr);
        assert!(
            output.status.success(),
            "require oracle failed: {stderr}{stdout}"
        );
        assert_eq!(stdout, "73\nsame\n");
    }));
    let _ = std::fs::remove_dir_all(cleanup);
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[test]
fn coroutine_stays_unsupported_at_runtime() {
    // Ordinary multi-file `require` is now supported in production and covered
    // by `tests/lua_require_production.rs`. `coroutine.*` remains unimplemented
    // and fails at runtime as a nil global lookup.
    assert_refused(
        "coroutine.yield",
        &fixture("tests/fixtures/luajit/lua52-stdlib/coroutine-yield.lua"),
        "lua error: attempt to index a non-table value",
    );
}
