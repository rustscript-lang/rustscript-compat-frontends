//! Frozen-core pin proof and exact JS/Lua example corpus.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use vm::{
    CompileSourceFileOptions, SourceFlavor, SourcePathError, Value, Vm, VmStatus, compile_source,
    compile_source_file_with_options, compile_source_with_flavor_and_options, encode_program,
};

const CORE_REV: &str = "5119713296ac3aba18c4a0864680544e4fb4a3ac";
const FROZEN_STRINGS_ORIGIN_REV: &str = "b1d6cffede77f49410bf63525f30b9a46b02dc01";
const RUSTSCRIPT_GIT: &str = "https://github.com/rustscript-lang/rustscript";
const FROZEN_STRINGS_RSS: &str = include_str!("fixtures/frozen_stdlib/strings.rss");
const FROZEN_STRINGS_SHA256: &str =
    "bdee0958fc55940398bc22b46afb431c4ca34ab0a72621691c12b3fb12e0114c";
const FROZEN_STRINGS_BYTES: usize = 3522;
const EXPECTED_JS_LUA_EXAMPLES: usize = 4;

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn scratch_root() -> PathBuf {
    let root = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    root.join("compat-frontends-corpus")
}

fn exclusive_subroot(owner: &str) -> PathBuf {
    exclusive_subroot_at(&scratch_root().join(owner))
}

fn exclusive_subroot_at(parent: &Path) -> PathBuf {
    fs::create_dir_all(parent).expect("owned scratch parent");
    let mut index = 0u32;
    loop {
        let root = parent.join(index.to_string());
        match fs::create_dir(&root) {
            Ok(()) => return root,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                index = index.checked_add(1).expect("owned scratch index");
            }
            Err(error) => panic!("create owned scratch {}: {error}", root.display()),
        }
    }
}

fn diagnostic_scratch() -> PathBuf {
    exclusive_subroot("diagnostics")
}

fn rustscript_lock_source() -> String {
    format!("git+{RUSTSCRIPT_GIT}?rev={CORE_REV}#{CORE_REV}")
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|error| panic!("read {}: {error}", dir.display()))
    {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            if matches!(name, ".git" | "target") {
                continue;
            }
            collect_files(&path, out);
            continue;
        }
        out.push(path);
    }
}

fn example_corpus() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    collect_files(&manifest_dir().join("examples"), &mut paths);
    paths.retain(|path| {
        matches!(
            path.extension().and_then(|ext| ext.to_str()),
            Some("js" | "mjs" | "lua")
        )
    });
    paths.sort();
    paths
}

fn lock_package_blocks(lockfile: &str) -> Vec<&str> {
    lockfile.split("\n[[package]]").collect()
}

fn lock_package_name(block: &str) -> Option<&str> {
    block.lines().find_map(|line| {
        line.strip_prefix("name = \"")
            .and_then(|rest| rest.strip_suffix('"'))
    })
}

fn lock_package_source(block: &str) -> Option<&str> {
    block
        .lines()
        .find_map(|line| line.strip_prefix("source = "))
}

fn prepare_runnable_corpus() -> PathBuf {
    // New child only. Do not remove the shared parent: diagnostic probes live beside it.
    let root = exclusive_subroot("corpus");
    let examples_dir = root.join("compat").join("examples");
    fs::create_dir_all(&examples_dir).expect("corpus examples directory");
    let stdlib = root
        .join("rustscript")
        .join("stdlib")
        .join("rss")
        .join("strings.rss");
    fs::create_dir_all(stdlib.parent().expect("stdlib parent")).expect("stdlib directory");
    fs::write(&stdlib, FROZEN_STRINGS_RSS).expect("frozen strings.rss");

    for source in example_corpus() {
        let name = source
            .file_name()
            .expect("example file name")
            .to_str()
            .expect("utf-8 example name");
        fs::copy(&source, examples_dir.join(name))
            .unwrap_or_else(|error| panic!("copy {}: {error}", source.display()));
    }
    examples_dir
}

fn legacy_lua_compile_options() -> CompileSourceFileOptions {
    static LEGACY_LUA_PLUGIN: pd_vm_compat_frontends::LuaPlugin = pd_vm_compat_frontends::LuaPlugin;
    CompileSourceFileOptions::new()
        .with_source_plugin(&pd_vm_compat_frontends::JAVASCRIPT_PLUGIN)
        .with_source_plugin(&LEGACY_LUA_PLUGIN)
}

/// Options for one corpus example, chosen by its extension: `.js` examples run
/// through the public `compile_options()` so the corpus keeps covering plugin
/// registration, `.lua` examples through the stage-one harness.
fn compile_example(path: &Path) -> vm::CompiledProgram {
    let options = match path.extension().and_then(|ext| ext.to_str()) {
        Some("lua") => legacy_lua_compile_options(),
        _ => pd_vm_compat_frontends::compile_options(),
    };
    compile_source_file_with_options(path, options)
        .unwrap_or_else(|error| panic!("{} failed to compile: {error}", path.display()))
}

fn expect_err<T, E: std::fmt::Display>(result: Result<T, E>, context: &str) -> E {
    match result {
        Ok(_) => panic!("{context}"),
        Err(error) => error,
    }
}

fn runner_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
}

struct CliResult {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

fn run_cli(configure: impl FnOnce(&mut Command)) -> CliResult {
    let mut command = Command::new(runner_bin());
    configure(&mut command);
    let output = command.output().expect("launch pd-vm-compat-run");
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 CLI stdout");
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 CLI stderr");
    println!(
        "CLI {command:?}: {}; stdout={stdout:?}; stderr={stderr:?}",
        output.status
    );
    CliResult {
        status: output.status,
        stdout,
        stderr,
    }
}

fn halted_stack(stdout: &str) -> Option<&str> {
    let (before_stack, stack) = stdout.trim_end_matches(['\n', '\r']).rsplit_once('\n')?;
    let mut halt_markers = before_stack.lines().filter(|line| *line == "vm halted");
    if before_stack.lines().last() != Some("vm halted")
        || halt_markers.next().is_none()
        || halt_markers.next().is_some()
    {
        return None;
    }
    stack.strip_prefix("stack: ")
}

fn assert_halted(result: &CliResult, expected_stack: &str) {
    assert!(
        result.status.success(),
        "runner failed: {}: {}",
        result.status,
        result.stderr,
    );
    assert!(
        result.stderr.is_empty(),
        "unexpected stderr: {}",
        result.stderr
    );
    assert_eq!(halted_stack(&result.stdout), Some(expected_stack));
}

fn expected_corpus_output(name: &str) -> &'static str {
    match name {
        "example.js" => "6",
        "example_complex.js" => "12",
        other => panic!("unexpected corpus example {other}"),
    }
}

mod lua_cli {
    use super::*;

    #[test]
    fn strict_table_length_dispatches_after_collection_but_rawlen_does_not() {
        let prefix = "local function length(first, second)\n    return first[1] + second[2] + 19\nend\nlocal t = {7, 11}\nlocal m = {}\nm.__len = length\nsetmetatable(t, m)\ncollectgarbage('collect')\n";
        for (name, observation, expected) in [
            ("length", "#t", "[Float(37.0)]"),
            ("raw-length", "rawlen(t)", "[Float(2.0)]"),
        ] {
            let source = format!("{prefix}return {observation}\n");
            let path = control_file(&format!("strict-collect-{name}.lua"), source.as_bytes());
            let result = run_cli(|cmd| {
                cmd.arg(&path);
            });
            assert_halted(&result, expected);
        }
    }

    #[test]
    fn strict_file_runner_gc_numeric_string_data_matches_oracle() {
        // These chunks are kept byte-for-byte as given to the locked LuaJIT.
        let cases = include_str!("fixtures/luajit/gc-data-numeric-strings.lua");
        let mut counts = (0, 0);
        for case in cases.split("--- ").skip(1) {
            let (header, source) = case.split_once('\n').unwrap();
            let (name, outcome) = header.split_once(' ').unwrap();
            let path = control_file(&format!("gc-data-{name}.lua"), source.as_bytes());
            let result = run_cli(|cmd| {
                cmd.arg(&path);
            });
            match outcome {
                "accept" => {
                    assert_halted(&result, "[]");
                    counts.0 += 1;
                }
                "refuse" => {
                    let start = source.find('"').expect("the quoted second argument");
                    let end = source.rfind('"').unwrap() + 1;
                    assert_eq!(result.status.code(), Some(1), "{name}: {}", result.stderr);
                    assert!(result.stdout.is_empty(), "{name}: {}", result.stdout);
                    assert!(
                        result
                            .stderr
                            .contains(&format!("Plan refusal at bytes {start}..{end} "))
                            && result.stderr.contains("UnsupportedCall")
                            && result
                                .stderr
                                .contains("collectgarbage data requires a numeric string"),
                        "{name}: {}",
                        result.stderr
                    );
                    counts.1 += 1;
                }
                _ => panic!("unexpected oracle outcome: {header}"),
            }
        }
        assert_eq!(counts, (16, 4));
    }

    #[test]
    fn strict_file_runner_distinguishes_source_encoding_from_literal_bytes() {
        fn literal_file(name: &str, literal: &[u8]) -> PathBuf {
            let prefix = b"local owner = {}\nlocal key = {}\nowner[key] = ";
            let suffix = b"\nreturn rawget(owner, key)\n";
            control_file(name, &[prefix.as_slice(), literal, suffix].concat())
        }

        let raw = literal_file("raw-non-utf8.lua", b"'\xff'");
        let options = pd_vm_compat_frontends::strict_lua_compile_options().expect("strict options");
        match compile_source_file_with_options(&raw, options) {
            Err(SourcePathError::Io(error)) => {
                assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
            }
            Err(other) => panic!("raw source must fail at the file read: {other:?}"),
            Ok(_) => panic!("raw non-UTF-8 source compiled"),
        }
        let result = run_cli(|command| {
            command.arg(&raw);
        });
        assert_eq!(result.status.code(), Some(1), "{}", result.stderr);
        assert!(result.stdout.is_empty(), "{}", result.stdout);
        assert!(result.stderr.contains("valid UTF-8"), "{}", result.stderr);
        assert!(!result.stderr.contains("Plan refusal"), "{}", result.stderr);

        // ASCII source passes the file read; only the decoded literal is invalid UTF-8.
        let escaped = literal_file("escaped-non-utf8.lua", br"'\xFF'");
        let result = run_cli(|command| {
            command.arg(&escaped);
        });
        assert_eq!(result.status.code(), Some(1), "{}", result.stderr);
        assert!(result.stdout.is_empty(), "{}", result.stdout);
        assert!(
            result.stderr.contains(
                "Plan refusal at bytes 45..51 (line 3, column 14): UnsupportedExpression"
            ) && result.stderr.contains("non-UTF-8 string literal"),
            "{}",
            result.stderr
        );

        let valid = literal_file("escaped-utf8.lua", br"'\xC3\xA9'");
        assert_halted(
            &run_cli(|command| {
                command.arg(&valid);
            }),
            r#"[String("é")]"#,
        );
    }

    #[test]
    fn strict_float_producer_halts_at_all_widths() {
        let fixtures = manifest_dir().join("tests/fixtures/luajit/strict-float-producer");
        for (file, expected) in [
            ("w1.lua", "[String(\"producer-float:w1\")]"),
            ("w2.lua", "[String(\"producer-float:w2\")]"),
            ("w3.lua", "[String(\"producer-float:w3\")]"),
        ] {
            assert_halted(
                &run_cli(|cmd| {
                    cmd.arg(fixtures.join(file));
                }),
                expected,
            );
        }
    }

    #[test]
    fn strict_float_producer_stages_ordered_effects_once() {
        let source = include_str!("fixtures/luajit/strict-float-producer/order.lua");
        let path = manifest_dir().join("tests/fixtures/luajit/strict-float-producer/order.lua");
        assert_halted(
            &run_cli(|cmd| {
                cmd.arg(path);
            }),
            "[String(\"producer-float:order\")]",
        );
        for (case, args) in [
            ("reversed", r#"collectgarbage("collect"), rawlen(weak)"#),
            ("late", r#"collectgarbage("collect") + rawlen(weak), 0"#),
            (
                "duplicated",
                r#"rawlen(weak) + rawlen(weak), collectgarbage("collect")"#,
            ),
            ("suppressed", "rawlen(weak), 0"),
        ] {
            let changed = source.replace(r#"rawlen(weak), collectgarbage("collect")"#, args);
            assert_ne!(changed, source);
            let path = control_file(&format!("producer-{case}.lua"), changed.as_bytes());
            assert_halted(
                &run_cli(|cmd| {
                    cmd.arg(path);
                }),
                "[String(\"producer-float:failed\")]",
            );
        }
    }

    #[test]
    fn strict_float_producer_width_controls_halt_with_failure() {
        let source = include_str!("fixtures/luajit/strict-float-producer/w3.lua");
        for (case, before, after) in [
            (
                "first-result",
                "return state - phase,",
                "return state - phase + 1,",
            ),
            ("argument-order", "produce(10, phase)", "produce(phase, 10)"),
            ("missing-break", "        break", "        ;"),
        ] {
            let changed = source.replace(before, after);
            assert_ne!(changed, source);
            let path = control_file(&format!("producer-{case}.lua"), changed.as_bytes());
            assert_halted(
                &run_cli(|cmd| {
                    cmd.arg(path);
                }),
                "[String(\"producer-float:failed\")]",
            );
        }
    }

    #[test]
    fn strict_float_producer_refuses_unsealed_shapes() {
        let base = "local function p(x, y) return x, y end\n";
        for (case, source) in [
            ("capture", "local t = {}\nlocal function p(x,y) return x, t end\nlocal a,b = p(1,2)\nreturn 'unexpected'".to_string()),
            ("null", "local function p(x,y) if x < y then return x else return nil end end\nlocal a = p(1,2)\nreturn 'unexpected'".to_string()),
            ("float-bool", "local function p(x,y) return x, false end\nlocal a = p(1,2)\nreturn 'unexpected'".to_string()),
            ("fallthrough", "local function p(x,y) if x < y then return x end end\nlocal a = p(1,2)\nreturn 'unexpected'".to_string()),
            ("generic-for", format!("{base}for a in p,1,2 do break end\nlocal b = p(1,2)\nreturn 'unexpected'")),
            ("missing", format!("{base}local a,b,c = p(1,2)\nreturn 'unexpected'")),
            ("alias", format!("{base}local q = p\nlocal a = q(1,2)\nreturn 'unexpected'")),
            ("assign", format!("{base}p = 1\nlocal a = p(1,2)\nreturn 'unexpected'")),
            ("escape", format!("{base}local a = p(1,2)\nreturn p")),
            ("second-call", format!("{base}local a = p(1,2)\nlocal b = p(2,1)\nreturn 'unexpected'")),
            ("second-function", format!("{base}local function q(x,y) return x end\nlocal a = p(1,2)\nreturn 'unexpected'")),
            ("hidden-by-branch", format!("{base}if false then local a = p(1,2) end\nreturn 'unexpected'")),
            ("non-progress", format!("{base}local i = 0\nwhile i < 4 do\n i = i + 0\n local a = p(1,2)\nend\nreturn 'unexpected'")),
        ] {
            let path = control_file(&format!("producer-refuse-{case}.lua"), source.as_bytes());
            let result = run_cli(|cmd| { cmd.arg(path); });
            assert_eq!(result.status.code(), Some(1), "{case}: {}", result.stderr);
            assert!(result.stdout.is_empty() && result.stderr.contains("Plan refusal"), "{case}: {}", result.stderr);
        }
    }

    #[test]
    fn strict_file_runner_refuses_unsealed_userdata_shapes() {
        for (name, source, reason) in [
            ("true", "local p = newproxy(true)", "literal false"),
            (
                "proxy",
                "local p = newproxy(false); local q = newproxy(p)",
                "literal false",
            ),
            ("zero", "local p = newproxy()", "WrongArity"),
            ("two", "local p = newproxy(false, false)", "WrongArity"),
            (
                "statement",
                "newproxy(false)",
                "requires a local initializer",
            ),
            (
                "return-new",
                "return newproxy(false)",
                "requires a local initializer",
            ),
            (
                "shadow",
                "local newproxy = {}; local p = newproxy(false)",
                "ShadowedBuiltin",
            ),
            (
                "shadow-equal",
                "local rawequal = {}; return rawequal(false, false)",
                "ShadowedBuiltin",
            ),
            (
                "read",
                "local t = {}; local p = newproxy(false); t[2] = t[1]",
                "numeric table reads are only admitted",
            ),
            (
                "statement-read",
                "local t = {}; local p = newproxy(false); rawequal(t[1], p)",
                "requires a terminal return",
            ),
            (
                "store-key",
                "local t = {}; local p = newproxy(false); t['x'] = p",
                "numeric literal key",
            ),
            (
                "read-key",
                "local t = {}; local p = newproxy(false); return rawequal(t[t], p)",
                "numeric literal key",
            ),
            (
                "return-proxy",
                "local p = newproxy(false); return p",
                "non-call return value",
            ),
            (
                "scope",
                "local t = {}; do local p = newproxy(false) end; t[1] = p",
                "global name value",
            ),
        ] {
            let path = control_file(&format!("userdata-{name}.lua"), source.as_bytes());
            let result = run_cli(|command| {
                command.arg(path);
            });
            assert!(!result.status.success(), "accepted {name}");
            assert!(result.stderr.contains(reason), "{name}: {}", result.stderr);
            assert!(result.stdout.is_empty(), "{name}: {}", result.stdout);
        }
    }

    #[test]
    fn strict_file_runner_halts_with_terminal_string_length() {
        for (name, source, stack) in [
            ("literal", "return #'abc'", "[Float(3.0)]"),
            (
                "shadow",
                r#"local rawlen = 99; local s = "é\0"; return #s"#,
                "[Float(3.0)]",
            ),
            ("empty", "return #''", "[Float(0.0)]"),
        ] {
            let path = control_file(&format!("length-{name}.lua"), source.as_bytes());
            assert_halted(
                &run_cli(|command| {
                    command.arg(path);
                }),
                stack,
            );
        }
    }

    #[test]
    fn strict_file_runner_rawlen_counts_decoded_utf8_literal_bytes() {
        for (name, source, stack) in [
            ("utf8", r#"return rawlen("é")"#, "[Float(2.0)]"),
            ("ascii", r#"return rawlen("abc")"#, "[Float(3.0)]"),
            ("long-crlf", "return rawlen([[a\r\nb]])", "[Float(3.0)]"),
            ("empty", r#"return rawlen("")"#, "[Float(0.0)]"),
            ("escaped", r#"return rawlen("\xC3\xA9\0")"#, "[Float(3.0)]"),
            (
                "expired-env",
                r#"do local _ENV = {} end; return rawlen("é")"#,
                "[Float(2.0)]",
            ),
        ] {
            let path = control_file(&format!("rawlen-literal-{name}.lua"), source.as_bytes());
            assert_halted(
                &run_cli(|command| {
                    command.arg(path);
                }),
                stack,
            );
        }
    }

    #[test]
    fn strict_file_runner_rawlen_literal_initializes_one_number_local() {
        for (name, source, stack) in [
            (
                "utf8-nul",
                r#"local n = rawlen("é\0"); return n"#,
                "[Float(3.0)]",
            ),
            ("empty", r#"local n = rawlen(""); return n"#, "[Float(0.0)]"),
            (
                "long-crlf",
                "local n = rawlen([[\r\na\r\nb]]); return n",
                "[Float(3.0)]",
            ),
            (
                "expired-env-and-delayed-use",
                r#"do local _ENV = {} end; local n = rawlen("\xC3\xA9\0"); local m = 2; n = n + m; return n"#,
                "[Float(5.0)]",
            ),
            (
                "binding-starts-after-initializer",
                r#"local rawlen = rawlen("abcd"); return rawlen"#,
                "[Float(4.0)]",
            ),
        ] {
            let path = control_file(&format!("rawlen-local-{name}.lua"), source.as_bytes());
            assert_halted(
                &run_cli(|command| {
                    command.arg(path);
                }),
                stack,
            );
        }
    }

    #[test]
    fn strict_file_runner_rawlen_literal_initializer_preserves_scope_and_shape() {
        for (name, source, reason) in [
            (
                "visible-env",
                r#"local _ENV = {}; local n = rawlen("abc"); return n"#,
                "non-table local initializer",
            ),
            (
                "shadowed",
                r#"local rawlen = 1; local n = rawlen("abc"); return n"#,
                "ShadowedBuiltin",
            ),
            (
                "nested-block",
                r#"do local n = rawlen("abc") end; return 7"#,
                "non-table local initializer",
            ),
            (
                "string-local",
                r#"local s = "abc"; local n = rawlen(s); return n"#,
                "non-table local initializer",
            ),
            (
                "table-local",
                r#"local t = {}; local n = rawlen(t); return n"#,
                "non-table local initializer",
            ),
            (
                "no-argument",
                "local n = rawlen(); return n",
                "non-table local initializer",
            ),
            (
                "extra-argument",
                r#"local n = rawlen("abc", nil); return n"#,
                "non-table local initializer",
            ),
            (
                "parenthesized-callee",
                r#"local n = (rawlen)("abc"); return n"#,
                "non-table local initializer",
            ),
            (
                "parenthesized-argument",
                r#"local n = rawlen(("abc")); return n"#,
                "non-table local initializer",
            ),
            (
                "multiple-destinations",
                r#"local n, m = rawlen("abc"); return n"#,
                "local declaration width",
            ),
        ] {
            let path = control_file(
                &format!("rawlen-local-boundary-{name}.lua"),
                source.as_bytes(),
            );
            let result = run_cli(|command| {
                command.arg(path);
            });
            assert_eq!(result.status.code(), Some(1), "{name}");
            assert!(result.stdout.is_empty(), "{name}: {}", result.stdout);
            assert!(
                result.stderr.contains("Plan refusal") && result.stderr.contains(reason),
                "{name}: {}",
                result.stderr
            );
        }
    }

    #[test]
    fn strict_file_runner_rawlen_literal_preserves_terminal_builtin_boundary() {
        for (name, source, reason) in [
            (
                "shadowed",
                r#"local rawlen = 1; return rawlen("abc")"#,
                "ShadowedBuiltin",
            ),
            (
                "lexical-env",
                r#"local _ENV = {}; return rawlen("abc")"#,
                "rawlen argument shape",
            ),
            (
                "statement",
                r#"rawlen("abc"); return 7"#,
                "rawlen argument shape",
            ),
            (
                "for-limit",
                r#"local n = 0; for i = 1, rawlen("abc") do n = n + 1 end; return n"#,
                "numeric for rawlen bound requires an exact length of a fresh table local",
            ),
        ] {
            let path = control_file(&format!("rawlen-boundary-{name}.lua"), source.as_bytes());
            let result = run_cli(|command| {
                command.arg(path);
            });
            assert_eq!(result.status.code(), Some(1), "{name}");
            assert!(result.stdout.is_empty(), "{name}: {}", result.stdout);
            assert!(
                result.stderr.contains("Plan refusal") && result.stderr.contains(reason),
                "{name}: {}",
                result.stderr
            );
        }
    }

    fn assert_custom_iteration(name: &str) {
        for suffix in ["custom", "custom-post-collect"] {
            let path = manifest_dir().join(format!("tests/fixtures/luajit/{name}-{suffix}.lua"));
            assert_halted(
                &run_cli(|command| {
                    command.arg(&path);
                }),
                "[Float(13.0)]",
            );
            if suffix == "custom" {
                let original = std::fs::read_to_string(path).unwrap();
                for (label, changed, stack) in [
                    (
                        "initial",
                        original.replace("return step, self, 3", "return step, self, 4"),
                        "[Float(11.0)]",
                    ),
                    (
                        "yielded",
                        original.replace("return 4, state[1]", "return 4, 7"),
                        "[Float(18.0)]",
                    ),
                    (
                        "keys",
                        original.replace("sum = sum + v", "sum = sum + k"),
                        "[Float(9.0)]",
                    ),
                ] {
                    assert_ne!(original, changed);
                    let path =
                        control_file(&format!("{name}-changed-{label}.lua"), changed.as_bytes());
                    assert_halted(
                        &run_cli(|command| {
                            command.arg(path);
                        }),
                        stack,
                    );
                }
            }
        }
    }

    #[test]
    fn strict_file_runner_dispatches_pairs_metamethod() {
        assert_custom_iteration("pairs");
    }

    #[test]
    fn strict_file_runner_dispatches_ipairs_metamethod() {
        assert_custom_iteration("ipairs");
    }

    #[test]
    fn strict_file_runner_halts_with_terminal_table_length() {
        for (name, source, stack) in [
            (
                "dense",
                "local rawlen = 99; local t = {1, 2}; return #t",
                "[Float(2.0)]",
            ),
            ("empty", "local t = {}; return #t", "[Float(0.0)]"),
            (
                "suffix",
                "local t = {1, 2, 3}; t[3] = nil; return #t",
                "[Float(2.0)]",
            ),
        ] {
            let path = control_file(&format!("table-length-{name}.lua"), source.as_bytes());
            assert_halted(
                &run_cli(|command| {
                    command.arg(path);
                }),
                stack,
            );
        }

        // A real file whose border is not unique never reaches the runtime.
        for (name, source) in [
            ("hole", "local t = {1, 2, 3, 4}; t[2] = nil; return #t"),
            (
                "metatable",
                "local t = {1, 2}; local m = {}; setmetatable(t, m); m.__len = false; return #t",
            ),
        ] {
            let path = control_file(
                &format!("table-length-refuse-{name}.lua"),
                source.as_bytes(),
            );
            let result = run_cli(|command| {
                command.arg(path);
            });
            assert_eq!(result.status.code(), Some(1), "{name}: {}", result.stderr);
            assert!(
                result.stdout.is_empty() && result.stderr.contains("Plan refusal"),
                "{name}: {}",
                result.stderr
            );
        }
    }

    #[test]
    fn strict_file_runner_halts_with_absent_length_metamethod() {
        for (name, prefix) in [
            ("empty", ""),
            ("cleared", r#"m.__len = false; m["__l\x65n"] = nil;"#),
        ] {
            let source = format!(
                "local t = {{1, 2}}; local m = {{}}; setmetatable(t, m); {prefix} return #t"
            );
            let path = control_file(
                &format!("absent-length-metamethod-{name}.lua"),
                source.as_bytes(),
            );
            assert_halted(
                &run_cli(|command| {
                    command.arg(path);
                }),
                "[Float(2.0)]",
            );
        }
    }

    #[test]
    fn strict_file_runner_reads_table_length_after_collect() {
        let path = manifest_dir().join("tests/fixtures/luajit/table-length-after-collect.lua");
        assert_halted(
            &run_cli(|command| {
                command.arg(&path);
            }),
            "[Float(2.0)]",
        );

        let artifact = exclusive_subroot("table-length-after-collect").join("length.vmbc");
        let emitted = run_cli(|command| {
            command.arg("--emit-vmbc").arg(&artifact).arg(&path);
        });
        assert!(
            emitted.status.success() && emitted.stderr.is_empty(),
            "{}",
            emitted.stderr
        );
        let compiled = compile_source_file_with_options(
            &path,
            pd_vm_compat_frontends::strict_lua_compile_options().unwrap(),
        )
        .unwrap();
        assert_eq!(
            fs::read(artifact).unwrap(),
            encode_program(&compiled.program).unwrap()
        );
    }

    #[test]
    fn strict_file_runner_uses_local_length_after_collect_in_arithmetic() {
        let path = manifest_dir().join("tests/fixtures/luajit/local-length-after-collect.lua");
        assert_halted(
            &run_cli(|command| {
                command.arg(&path);
            }),
            "[Float(42.0)]",
        );
    }

    #[test]
    fn strict_file_runner_halts_with_detached_length_metamethod() {
        for (case, prefix, stack) in [
            (
                "numeric",
                "local t={10,20}\nlocal m={}\nm.__len=41\nsetmetatable(t,m)\nsetmetatable(t,nil)\n",
                "[Float(2.0)]",
            ),
            (
                "false",
                "local t={10,20}\nlocal m={}\nm.__len=false\nsetmetatable(t,m)\nsetmetatable(t,nil)\n",
                "[Float(2.0)]",
            ),
            (
                "append",
                "local t={10,20}\nlocal m={}\nsetmetatable(t,m)\nsetmetatable(t,nil)\nt[3]=30\n",
                "[Float(3.0)]",
            ),
        ] {
            for (reader, expression) in [("raw", "rawlen(t)"), ("operator", "#t")] {
                let source = format!("{prefix}return {expression}\n");
                let path = control_file(
                    &format!("detached-length-{case}-{reader}.lua"),
                    source.as_bytes(),
                );
                assert_halted(
                    &run_cli(|command| {
                        command.arg(path);
                    }),
                    stack,
                );
            }
        }
    }

    #[test]
    fn strict_file_runner_halts_with_local_table_length() {
        for (name, source, stack) in [
            (
                "arithmetic",
                "local t = {10,20}; local n = #t; n = n + 1; return n",
                "[Float(3.0)]",
            ),
            (
                "shadow",
                "local rawlen = 99; local t = {1, 2}; local n = #t; return n",
                "[Float(2.0)]",
            ),
            (
                "empty",
                "local t = {}; local n = #t; return n",
                "[Float(0.0)]",
            ),
        ] {
            let path = control_file(&format!("local-table-length-{name}.lua"), source.as_bytes());
            assert_halted(
                &run_cli(|command| {
                    command.arg(path);
                }),
                stack,
            );
        }
    }

    #[test]
    fn strict_file_runner_unpacks_sparse_packed_local_with_nil_start() {
        let path = control_file(
            "unpack-sparse-packed-local-nil-start.lua",
            b"local t = table.pack(11, nil, 33)\nlocal a, b, c = table.unpack(t, nil, 3)\nreturn c\n",
        );
        assert_halted(
            &run_cli(|command| {
                command.arg(path);
            }),
            "[Float(33.0)]",
        );
    }

    #[test]
    fn strict_file_runner_unpacks_sparse_packed_local() {
        let path = control_file(
            "unpack-sparse-packed-local.lua",
            b"local t = table.pack(11, nil, 33)\nlocal a = table.unpack(t, 3, 3)\nreturn a\n",
        );
        assert_halted(
            &run_cli(|command| {
                command.arg(path);
            }),
            "[Float(33.0)]",
        );
    }

    #[test]
    fn strict_file_runner_unpacks_a_single_packed_text_slot() {
        let path = control_file(
            "unpack-single-packed-text.lua",
            b"local t = table.pack(nil, 'a\\0b', nil)\ncollectgarbage('collect')\nlocal text = table.unpack(t, 2, 2)\nreturn text\n",
        );
        assert_halted(
            &run_cli(|command| {
                command.arg(path);
            }),
            r#"[String("a\0b")]"#,
        );
    }

    #[test]
    fn strict_file_runner_unpacks_three_locals() {
        let source = b"\
            local t = {1, 2, 30, 400, 5}\n\
            local t, b, c = table.unpack(t, 2, 4)\n\
            local n = t + t\n\
            n = n + t\n\
            n = n + b\n\
            n = n + b\n\
            n = n + c\n\
            return n\n";
        let path = control_file("unpack-three-locals.lua", source);
        assert_halted(
            &run_cli(|command| {
                command.arg(path);
            }),
            "[Float(466.0)]",
        );
    }

    #[test]
    fn strict_file_runner_unpacks_two_locals() {
        let prefix = "collectgarbage('stop')\nlocal t = {10, 20}\nlocal weak = {}\nlocal mt = {}\nmt.__mode = 'v'\nsetmetatable(weak, mt)\ndo\n  local orphan = {}\n  weak[1] = orphan\nend\n";
        for (action, collect, stack) in [
            ("omit", "", "[Float(-10.0)]"),
            ("collect", "collectgarbage('collect')\n", "[Float(9990.0)]"),
        ] {
            for (reader, declaration) in [
                ("direct", "local a = t[1]\nlocal b = t[2]"),
                ("default", "local a, b = table.unpack(t)"),
                ("explicit", "local a, b = table.unpack(t, nil, 4)"),
            ] {
                let source = format!(
                    "{prefix}{collect}{declaration}\nlocal n = a - b\nif next(weak) == nil then\n  n = n + 10000\nend\nreturn n\n"
                );
                let path = control_file(
                    &format!("unpack-two-locals-{action}-{reader}.lua"),
                    source.as_bytes(),
                );
                assert_halted(
                    &run_cli(|command| {
                        command.arg(path);
                    }),
                    stack,
                );
            }
        }
    }

    #[test]
    fn strict_file_runner_unpacks_a_local_before_and_after_collection() {
        let prefix = "collectgarbage('stop')\nlocal t = {10, 20}\nlocal weak = {}\nlocal mt = {}\nmt.__mode = 'v'\nsetmetatable(weak, mt)\ndo\n  local orphan = {}\n  weak[1] = orphan\nend\n";
        for (action, collect, stack) in [
            ("omit", "", "[Float(10.0)]"),
            ("collect", "collectgarbage('collect')\n", "[Float(110.0)]"),
        ] {
            for (reader, value) in [
                ("direct", "t[1]"),
                ("default", "table.unpack(t)"),
                ("explicit", "table.unpack(t, nil, 4)"),
            ] {
                let source = format!(
                    "{prefix}{collect}local n = {value}\nif next(weak) == nil then\n  n = n + 100\nend\nreturn n\n"
                );
                let path = control_file(
                    &format!("unpack-local-{action}-{reader}.lua"),
                    source.as_bytes(),
                );
                assert_halted(
                    &run_cli(|command| {
                        command.arg(path);
                    }),
                    stack,
                );
            }
        }
    }

    #[test]
    fn strict_file_runner_packs_a_local_with_named_and_number_reads() {
        let path = control_file("pack-local.lua", b"local t = table.pack(10, nil, 20, nil)\nlocal n = t.n\nlocal v = t[3]\nlocal result = n + v\nreturn result\n");
        assert_halted(
            &run_cli(|command| {
                command.arg(path);
            }),
            "[Float(24.0)]",
        );
    }

    #[test]
    fn strict_file_runner_packs_text_and_keeps_the_full_count() {
        let path = manifest_dir().join("tests/fixtures/luajit/strict-pack-text.lua");
        assert_halted(
            &run_cli(|command| {
                command.arg(path);
            }),
            "[Float(6.0)]",
        );
    }

    #[test]
    fn strict_file_runner_halts_after_reading_named_number_field() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/luajit/strict-named-read/live.lua");
        assert_halted(
            &run_cli(|command| {
                command.arg(path);
            }),
            "[Float(42.0)]",
        );
    }

    #[test]
    fn strict_file_runner_halts_after_assigning_table_length() {
        for (name, source, want) in [
            (
                "live-dense",
                "local t = {10, 20}\nlocal n = 90\nt[3] = 30\nn = #t\nn = n + 1\nreturn n\n",
                "[Float(4.0)]",
            ),
            (
                "branch",
                "local t = {10, 20}\nlocal n = 90\nif n < 100 then\n  n = #t\nend\nreturn n\n",
                "[Float(2.0)]",
            ),
            (
                "empty-shadow",
                "local rawlen = 99\nlocal t = {}\nlocal n = 90\nlocal n = 80\nn = #t\nreturn n\n",
                "[Float(0.0)]",
            ),
            (
                "match-initializer",
                "local t = {10, 20}\nlocal n = #t\nreturn n\n",
                "[Float(2.0)]",
            ),
        ] {
            let path = control_file(
                &format!("assigned-table-length-{name}.lua"),
                source.as_bytes(),
            );
            assert_halted(
                &run_cli(|command| {
                    command.arg(path);
                }),
                want,
            );
        }

        for (name, source, anchor, offset, width, reason) in [
            (
                "hole",
                "local t = {10, 20, 30, 40}\nt[2] = nil\nlocal n = 90\nn = #t\nreturn n\n",
                "#t",
                1,
                1,
                "a key above the border is present",
            ),
            (
                "boolean-target",
                "local t = {10, 20}\nlocal n = false\nn = #t\nreturn n\n",
                "n = #",
                0,
                1,
                "boolean local is not a number assignment target",
            ),
        ] {
            let path = control_file(
                &format!("assigned-table-length-refuse-{name}.lua"),
                source.as_bytes(),
            );
            let result = run_cli(|command| {
                command.arg(path);
            });
            assert_eq!(result.status.code(), Some(1), "{name}: {}", result.stderr);
            assert!(result.stdout.is_empty(), "{name}: {}", result.stdout);
            let start = source.find(anchor).unwrap() + offset;
            let end = start + width;
            let span = format!("Plan refusal at bytes {start}..{end}");
            assert!(
                result.stderr.contains(&span),
                "{name}: expected {span}: {}",
                result.stderr
            );
            assert!(
                result.stderr.contains(reason),
                "{name}: expected {reason}: {}",
                result.stderr
            );
        }
    }

    #[test]
    fn strict_file_runner_halts_after_saving_gc_count() {
        // The weak controls match the locked LuaJIT baseline byte for byte.
        // The delta cases use a local because strict returns do not admit arithmetic.
        let weak_prefix = "collectgarbage('stop')\nlocal weak = {}\nlocal mode = {}\nmode.__mode = 'v'\nsetmetatable(weak, mode)\ndo\n  local item = {}\n  weak[1] = item\nend\n";
        let sampled =
            format!("{weak_prefix}local n = collectgarbage('count')\nreturn rawlen(weak)\n");
        let unsampled = format!("{weak_prefix}return rawlen(weak)\n");
        let collected = format!("{weak_prefix}collectgarbage('collect')\nreturn rawlen(weak)\n");
        for (name, source, expected) in [
            (
                "two-samples-idle",
                "collectgarbage('stop')\nlocal before = collectgarbage('count')\nlocal after = collectgarbage('count')\nlocal delta = after - before\nreturn delta\n",
                Some("[Float(0.0)]"),
            ),
            (
                "two-samples-allocated",
                "collectgarbage('stop')\nlocal before = collectgarbage('count')\nlocal holder = {}\nholder.payload = 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx'\nlocal after = collectgarbage('count')\nlocal delta = after - before\nreturn delta\n",
                None,
            ),
            ("weak-no-collection", sampled.as_str(), Some("[Float(1.0)]")),
            (
                "weak-no-sample-control",
                unsampled.as_str(),
                Some("[Float(1.0)]"),
            ),
            (
                "weak-collect-control",
                collected.as_str(),
                Some("[Float(0.0)]"),
            ),
        ] {
            let path = control_file(&format!("{name}.lua"), source.as_bytes());
            let result = run_cli(|cmd| {
                cmd.arg(&path);
            });
            if let Some(stack) = expected {
                assert_halted(&result, stack);
            } else {
                assert!(result.status.success(), "{name}: {}", result.stderr);
                assert!(result.stderr.is_empty(), "{name}: {}", result.stderr);
                let delta = halted_stack(&result.stdout)
                    .and_then(|s| s.strip_prefix("[Float("))
                    .and_then(|s| s.strip_suffix(")]"))
                    .and_then(|s| s.parse::<f64>().ok())
                    .expect("one Float on the Halt stack");
                assert!(delta.is_finite() && delta > 0.0, "{name}: {delta}");
            }
        }

        let source = "collectgarbage('stop')\nlocal n = collectgarbage('count', 0)\nreturn n\n";
        let path = control_file("second-count-argument.lua", source.as_bytes());
        let result = run_cli(|cmd| {
            cmd.arg(path);
        });
        assert_eq!(result.status.code(), Some(1));
        assert!(result.stdout.is_empty());
        assert!(
            result.stderr.contains("Plan refusal at bytes 33..59 "),
            "{}",
            result.stderr
        );
        assert!(
            result.stderr.contains("non-table local initializer"),
            "{}",
            result.stderr
        );
    }

    #[test]
    fn strict_file_runner_halts_with_terminal_decimal_literal() {
        // A bare unsuffixed decimal token is the only numeric literal shape a
        // terminal return admits. Integer, fraction, exponent and leading-dot
        // spellings all reach the same binary64 conversion.
        for (name, source, stack) in [
            ("integer", "return 42", "[Float(42.0)]"),
            ("fraction", "return 42.5", "[Float(42.5)]"),
            ("exponent", "return 4.2e1", "[Float(42.0)]"),
            ("leading-dot", "return .5", "[Float(0.5)]"),
        ] {
            let path = control_file(&format!("decimal-return-{name}.lua"), source.as_bytes());
            assert_halted(
                &run_cli(|command| {
                    command.arg(path);
                }),
                stack,
            );
        }

        // Every neighbouring shape stays outside the new position: arithmetic,
        // parentheses, unary spelling, non-decimal or cdata suffix kinds, a
        // binary64 overflow, a second value and a non-terminal placement.
        for (name, source, needle, reason) in [
            (
                "expression",
                "return 1 + 1",
                "1 + 1",
                "non-call return value",
            ),
            (
                "parenthesized",
                "return (42)",
                "(42)",
                "non-chain call expression",
            ),
            ("unary", "return -42", "-42", "non-chain call expression"),
            ("cdata", "return 1LL", "1LL", "non-chain call expression"),
            ("binary", "return 0b11", "0b11", "non-chain call expression"),
            (
                "hexfloat",
                "return 0x1p1",
                "0x1p1",
                "non-chain call expression",
            ),
            (
                "imaginary",
                "return 1.5i",
                "1.5i",
                "non-chain call expression",
            ),
            (
                "overflow",
                "return 1e999",
                "1e999",
                "non-finite number literal",
            ),
            ("width", "return 1, 2", "return 1, 2", "return width"),
            (
                "placement",
                "do return 42 end",
                "return 42",
                "return inside do",
            ),
        ] {
            let path = control_file(
                &format!("decimal-return-refuse-{name}.lua"),
                source.as_bytes(),
            );
            let result = run_cli(|command| {
                command.arg(path);
            });
            assert_eq!(result.status.code(), Some(1), "{name}: {}", result.stderr);
            assert!(result.stdout.is_empty(), "{name}: {}", result.stdout);
            let start = source
                .find(needle)
                .unwrap_or_else(|| panic!("{name}: missing {needle}"));
            let end = start + needle.len();
            let span = format!(
                "Plan refusal at bytes {start}..{end} (line 1, column {})",
                start + 1
            );
            assert!(
                result.stderr.contains(&span),
                "{name}: expected {span}: {}",
                result.stderr
            );
            assert!(
                result.stderr.contains(reason),
                "{name}: expected {reason}: {}",
                result.stderr
            );
        }
    }

    #[test]
    fn strict_file_runner_halts_with_ordinary_userdata_collection() {
        let fixtures = manifest_dir().join("tests/fixtures/luajit/strict-userdata");
        for (file, expected) in [
            ("collect-strong.lua", "[Float(1.0)]"),
            ("collect-weak-only.lua", "[Float(0.0)]"),
        ] {
            let result = run_cli(|command| {
                command.arg(fixtures.join(file));
            });
            assert_eq!(result.status.code(), Some(0), "{file}: {}", result.stderr);
            assert!(result.stderr.is_empty(), "{file}: {}", result.stderr);
            assert_eq!(
                halted_stack(&result.stdout),
                Some(expected),
                "ordinary userdata liveness: {file}"
            );
        }
    }

    #[test]
    fn strict_collection_requires_userdata_local_to_be_out_of_scope() {
        let source = "local p = newproxy(false); collectgarbage('collect')";
        let path = control_file("userdata-live-at-collection.lua", source.as_bytes());
        let result = run_cli(|command| {
            command.arg(path);
        });
        assert!(
            result
                .stderr
                .contains("collection requires userdata locals to be out of scope"),
            "{}",
            result.stderr
        );
        assert_eq!(result.status.code(), Some(1));
        assert!(result.stdout.is_empty());
    }

    #[test]
    fn strict_file_runner_halts_with_typed_userdata_identity() {
        let fixtures = manifest_dir().join("tests/fixtures/luajit/strict-userdata");
        for (file, expected) in [
            ("identity-same.lua", "[Bool(true)]"),
            ("identity-distinct.lua", "[Bool(false)]"),
        ] {
            let result = run_cli(|command| {
                command.arg(fixtures.join(file));
            });
            assert_eq!(
                result.status.code(),
                Some(0),
                "typed userdata identity must Halt: {file}: {}",
                result.stderr
            );
            assert!(result.stderr.is_empty(), "{file}: {}", result.stderr);
            assert_eq!(
                halted_stack(&result.stdout),
                Some(expected),
                "typed userdata identity: {file}"
            );
        }
    }

    /// The public strict CLI file runner observes the six saved
    /// `strict-weak-next-local` fixtures exactly once each, in default mode,
    /// with no new harness and no sub-tests. Only `local-after-collect.lua`
    /// carries the true `next(weak)` cleanup snapshot; the other five keep the
    /// saved snapshot false. This entry claims only the saved Boolean snapshot
    /// semantics of these files: it does not claim general `next`, arbitrary
    /// weak-table reads, dynamic weak modes, or new syntax.
    #[test]
    fn strict_file_runner_halts_with_weak_next_cleanup_matrix() {
        let fixtures = manifest_dir().join("tests/fixtures/luajit/strict-weak-next-local");
        let cases = [
            ("local-after-collect.lua", "[Bool(true)]"),
            ("local-before-collect.lua", "[Bool(false)]"),
            ("local-before-default-collect.lua", "[Bool(false)]"),
            ("local-before-nil-collect.lua", "[Bool(false)]"),
            ("local-without-collect.lua", "[Bool(false)]"),
            ("local-strong-after-collect.lua", "[Bool(false)]"),
        ];
        // One string table: the sole true cleanup observation is the first file.
        assert_eq!(
            cases
                .iter()
                .filter(|(_, expected)| *expected == "[Bool(true)]")
                .count(),
            1,
            "local-after-collect.lua is the only true next-cleanup snapshot"
        );
        for (file, expected) in cases {
            let result = run_cli(|command| {
                command.arg(fixtures.join(file));
            });
            assert_eq!(result.status.code(), Some(0), "{file}: {}", result.stderr);
            assert!(result.stderr.is_empty(), "{file}: {}", result.stderr);
            assert_eq!(
                result.stdout,
                format!("vm halted\nstack: {expected}\n"),
                "{file}: exactly two lines"
            );
            assert_eq!(halted_stack(&result.stdout), Some(expected), "{file}");
        }
    }

    /// Saved scalar snapshots only: `collect.lua` clears its v-mode orphan while
    /// keeping the strong edge, and `signed-pack.lua` keeps the packed table intact.
    /// This does not claim general `rawget`, arbitrary weak modes, dynamic `_ENV`,
    /// or new syntax; the three design-time refusal fixtures stay covered by
    /// `tests/lua_plan_ir_spike/weak_value_entry.rs`.
    #[test]
    fn strict_file_runner_halts_with_weak_value_entry_matrix() {
        let fixtures = manifest_dir().join("tests/fixtures/luajit/strict-weak-value-entry");
        let cases = [
            ("collect.lua", "[Float(1.0)]"),
            ("signed-pack.lua", "[Float(0.0)]"),
        ];
        // Exactly one lane observes the cleared v-mode orphan with the retained strong edge.
        assert_eq!(
            cases
                .iter()
                .filter(|(_, expected)| *expected == "[Float(1.0)]")
                .count(),
            1,
            "collect.lua is the only cleared-orphan snapshot"
        );
        for (file, expected) in cases {
            let result = run_cli(|command| {
                command.arg(fixtures.join(file));
            });
            assert_halted(&result, expected);
            assert_eq!(result.status.code(), Some(0), "{file}: {}", result.stderr);
            assert_eq!(
                result.stdout,
                format!("vm halted\nstack: {expected}\n"),
                "{file}: exactly two lines"
            );
        }
    }

    #[test]
    fn strict_file_runner_halts_with_weak_object_key_presence_matrix() {
        let fixtures = manifest_dir().join("tests/fixtures/luajit/strict-weak-object-key");
        for (file, empty) in [
            ("plain-k-collect.lua", true),
            ("plain-k-omitted.lua", false),
            ("plain-strong-collect.lua", false),
            ("backref-k-collect.lua", false),
            ("backref-kv-collect.lua", true),
            ("backref-kv-omitted.lua", false),
        ] {
            let result = run_cli(|command| {
                command.arg(fixtures.join(file));
            });
            assert_eq!(result.status.code(), Some(0), "{file}: {}", result.stderr);
            assert!(result.stderr.is_empty(), "{file}: {}", result.stderr);
            assert_eq!(
                result.stdout,
                format!("vm halted\nstack: [Bool({empty})]\n"),
                "{file}"
            );
        }

        let source = fs::read_to_string(fixtures.join("backref-k-collect.lua")).unwrap();
        let edge = "  value.key = key\n";
        assert_eq!(source.matches(edge).count(), 1);
        let control = control_file(
            "backref-k-without-backref.lua",
            source.replacen(edge, "", 1).as_bytes(),
        );
        let result = run_cli(|command| {
            command.arg(control);
        });
        assert_halted(&result, "[Bool(true)]");
    }

    /// The k/kv fixtures differ by one inserted byte and keep the same strong
    /// value back-reference to the weak key. The default presence matrix stays
    /// in the test above; this entry adds the two backends that are otherwise
    /// unobserved for the same two files: a real `--fuel 1` recovery, and
    /// source AOT on the evidenced Linux x86_64 native platform.
    #[test]
    fn strict_file_runner_preserves_weak_key_back_reference_across_backends() {
        let fixtures = manifest_dir().join("tests/fixtures/luajit/strict-weak-object-key");
        let k_bytes = fs::read(fixtures.join("backref-k-collect.lua")).unwrap();
        let kv_bytes = fs::read(fixtures.join("backref-kv-collect.lua")).unwrap();
        assert_eq!(kv_bytes.len(), k_bytes.len() + 1, "kv fixture width");
        let at = k_bytes
            .iter()
            .zip(&kv_bytes)
            .position(|(plain, weak)| plain != weak)
            .expect("kv fixture must add one byte to the k fixture");
        assert!(at > 0, "the added byte must follow the mode byte");
        assert_eq!(
            (k_bytes[at - 1], kv_bytes[at]),
            (b'k', b'v'),
            "the only difference is the single mode byte"
        );
        assert_eq!(
            &kv_bytes[at + 1..],
            &k_bytes[at..],
            "identical bytes after the added byte"
        );

        let refill = "vm yielded, recharged 1 fuel, resuming...";
        for (file, empty) in [
            ("backref-k-collect.lua", false),
            ("backref-kv-collect.lua", true),
        ] {
            let result = run_cli(|command| {
                command.arg(fixtures.join(file)).args(["--fuel", "1"]);
            });
            assert_eq!(result.status.code(), Some(0), "{file}: {}", result.stderr);
            assert!(result.stderr.is_empty(), "{file}: {}", result.stderr);
            assert_eq!(
                halted_stack(&result.stdout),
                Some(if empty {
                    "[Bool(true)]"
                } else {
                    "[Bool(false)]"
                }),
                "low-fuel halt: {file}: {}",
                result.stdout
            );
            assert!(
                result.stdout.lines().filter(|line| *line == refill).count() >= 1,
                "{file}: no fuel recovery: {}",
                result.stdout
            );
            assert_eq!(
                result
                    .stdout
                    .lines()
                    .filter(|line| line.starts_with("stack: "))
                    .count(),
                1,
                "{file}: {}",
                result.stdout
            );
            for line in result.stdout.lines() {
                assert!(
                    line == refill || line == "vm halted" || line.starts_with("stack: "),
                    "{file}: unexpected stdout line {line:?}"
                );
            }
        }

        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        for (file, empty) in [
            ("backref-k-collect.lua", false),
            ("backref-kv-collect.lua", true),
        ] {
            let result = run_cli(|command| {
                command
                    .arg(fixtures.join(file))
                    .args(["--aot", "--aot-dump"]);
            });
            assert_eq!(result.status.code(), Some(0), "{file}: {}", result.stderr);
            assert!(result.stderr.is_empty(), "{file}: {}", result.stderr);
            let halted = format!("vm halted\nstack: [Bool({empty})]\n");
            assert!(
                result.stdout.starts_with(&halted),
                "{file}: {}",
                result.stdout
            );
            assert!(
                result
                    .stdout
                    .contains("whole-program aot: enabled\n  native codegen backend: native\n"),
                "{file}: {}",
                result.stdout
            );
            let executions = result
                .stdout
                .lines()
                .find_map(|line| line.strip_prefix("  aot executions: "))
                .expect("AOT dump must report executions");
            let executions: u64 = executions.parse().expect("AOT execution count");
            assert!(
                executions > 0,
                "{file}: source AOT ran no native instructions: {}",
                result.stdout
            );
        }
    }

    /// The two long-term fixture files keep the exact bytes replayed from the
    /// LuaJIT baseline: `weak-kv.lua` differs from `weak-v.lua` by the single
    /// `k` added to `__mode`. Both feed the public strict Lua file runner and
    /// are observed in exactly three modes: default, `--fuel 1` recovery, and
    /// source AOT on the evidenced Linux x86_64 native platform. The readback
    /// value is the weak-table string only; the out-of-scope orphan self-cycle
    /// is not observed here, so this entry makes no claim about cycle sweeping.
    #[test]
    fn strict_file_runner_halts_with_weak_string_file_matrix() {
        let fixtures = manifest_dir().join("tests/fixtures/luajit/strict-weak-string");
        let v_bytes = fs::read(fixtures.join("weak-v.lua")).unwrap();
        let kv_bytes = fs::read(fixtures.join("weak-kv.lua")).unwrap();
        assert_eq!(v_bytes.len(), 268, "weak-v.lua width");
        assert_eq!(kv_bytes.len(), 269, "weak-kv.lua width");
        assert_eq!(kv_bytes.len(), v_bytes.len() + 1, "kv fixture width");
        let at = v_bytes
            .iter()
            .zip(&kv_bytes)
            .position(|(narrow, wide)| narrow != wide)
            .expect("weak-kv.lua must add one byte to weak-v.lua");
        assert!(at > 0, "the added byte must follow the mode byte");
        assert_eq!(
            (v_bytes[at], kv_bytes[at], kv_bytes[at + 1]),
            (b'v', b'k', b'v'),
            "the only difference is the inserted k of __mode"
        );
        assert_eq!(
            &kv_bytes[at + 2..],
            &v_bytes[at + 1..],
            "identical bytes after the added byte"
        );

        let stack = r#"[String("a\0b")]"#;
        let refill = "vm yielded, recharged 1 fuel, resuming...";

        for file in ["weak-v.lua", "weak-kv.lua"] {
            let result = run_cli(|command| {
                command.arg(fixtures.join(file));
            });
            assert_halted(&result, stack);
            assert_eq!(
                result.stdout,
                format!("vm halted\nstack: {stack}\n"),
                "{file}: exactly one halted stack"
            );
        }

        for file in ["weak-v.lua", "weak-kv.lua"] {
            let result = run_cli(|command| {
                command.arg(fixtures.join(file)).args(["--fuel", "1"]);
            });
            assert_eq!(result.status.code(), Some(0), "{file}: {}", result.stderr);
            assert!(result.stderr.is_empty(), "{file}: {}", result.stderr);
            assert_eq!(
                halted_stack(&result.stdout),
                Some(stack),
                "{file}: {}",
                result.stdout
            );
            assert!(
                result.stdout.lines().filter(|line| *line == refill).count() >= 1,
                "{file}: no fuel recovery: {}",
                result.stdout
            );
            assert_eq!(
                result
                    .stdout
                    .lines()
                    .filter(|line| line.starts_with("stack: "))
                    .count(),
                1,
                "{file}: {}",
                result.stdout
            );
            for line in result.stdout.lines() {
                assert!(
                    line == refill || line == "vm halted" || line.starts_with("stack: "),
                    "{file}: unexpected stdout line {line:?}"
                );
            }
        }

        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        for file in ["weak-v.lua", "weak-kv.lua"] {
            let result = run_cli(|command| {
                command
                    .arg(fixtures.join(file))
                    .args(["--aot", "--aot-dump"]);
            });
            assert_eq!(result.status.code(), Some(0), "{file}: {}", result.stderr);
            assert!(result.stderr.is_empty(), "{file}: {}", result.stderr);
            assert!(
                result
                    .stdout
                    .starts_with(&format!("vm halted\nstack: {stack}\n")),
                "{file}: {}",
                result.stdout
            );
            assert_eq!(
                result
                    .stdout
                    .lines()
                    .filter(|line| line.starts_with("stack: "))
                    .count(),
                1,
                "{file}: {}",
                result.stdout
            );
            let native = "  native codegen backend: native";
            let ssa = "  lowering=ssa";
            assert_eq!(
                result.stdout.lines().filter(|line| *line == native).count(),
                1,
                "{file}: {}",
                result.stdout
            );
            assert_eq!(
                result.stdout.lines().filter(|line| *line == ssa).count(),
                1,
                "{file}: {}",
                result.stdout
            );
            assert_eq!(
                result
                    .stdout
                    .lines()
                    .filter(|line| line.starts_with("  aot executions: "))
                    .count(),
                1,
                "{file}: {}",
                result.stdout
            );
            let executions = result
                .stdout
                .lines()
                .find_map(|line| line.strip_prefix("  aot executions: "))
                .expect("AOT dump must report executions");
            let executions: u64 = executions.parse().expect("AOT execution count");
            assert!(
                executions > 0,
                "{file}: source AOT ran no native instructions: {}",
                result.stdout
            );
        }
    }

    #[test]
    fn strict_file_runner_collects_mixed_weak_object_key_chains() {
        let source = include_str!("fixtures/luajit/strict-weak-object-key/mixed-chains.lua");
        let collect = "collectgarbage('collect')\n";
        let (seed, tail) = source.split_once(collect).expect("collection boundary");
        assert_eq!(tail, "return next(discarded) == nil\n");
        let check = |case: &str, seed: &str, cycles: usize, tail: &str, stack: &str| {
            let source = format!("{seed}{}{tail}", collect.repeat(cycles));
            let path = control_file(&format!("mixed-weak-keys-{case}.lua"), source.as_bytes());
            let result = run_cli(|command| {
                command.arg(path);
            });
            assert_eq!(result.status.code(), Some(0), "{case}: {}", result.stderr);
            assert!(result.stderr.is_empty(), "{case}: {}", result.stderr);
            assert_eq!(
                result.stdout,
                format!("vm halted\nstack: {stack}\n"),
                "{case}"
            );
        };

        let kv = seed.replacen("mode.__mode = 'k'", "mode.__mode = 'kv'", 1);
        let strong = seed.replacen("mode.__mode = 'k'", "mode.__mode = ''", 1);
        let cut = seed.replacen("  link.key = key\n", "", 1);
        let forward = "  owner[key] = value\n  owner[other] = payload\n";
        let reversed = seed.replacen(
            forward,
            "  owner[other] = payload\n  owner[key] = value\n",
            1,
        );
        // LuaJIT marks values through k entries even when the key will die in
        // that cycle. Once that entry is gone, its payload dies next cycle.
        // Each column is a separate process so reading an observer never roots it.
        for (case, seed, cycles, empty) in [
            ("no-collect", seed, 0, [false, false, false, false]),
            ("k-first", seed, 1, [false, true, false, false]),
            ("k-second", seed, 2, [false, true, true, false]),
            (
                "k-reversed",
                reversed.as_str(),
                2,
                [false, true, true, false],
            ),
            ("kv-first", kv.as_str(), 1, [true, true, true, true]),
            (
                "strong-second",
                strong.as_str(),
                2,
                [false, false, false, false],
            ),
            ("k-cut-link", cut.as_str(), 1, [true, true, false, true]),
        ] {
            for ((name, tail), empty) in [
                ("chain", "return next(chain) == nil\n"),
                ("discarded", "return next(discarded) == nil\n"),
                ("delayed", "return next(delayed) == nil\n"),
                (
                    "unrooted-entries",
                    "owner[held] = nil\nreturn next(owner) == nil\n",
                ),
            ]
            .into_iter()
            .zip(empty)
            {
                check(
                    &format!("{case}-{name}"),
                    seed,
                    cycles,
                    tail,
                    &format!("[Bool({empty})]"),
                );
            }
        }

        // Read the independently rooted entry by its exact key, not next's order.
        for (case, seed) in [("k-held", seed), ("kv-held", kv.as_str())] {
            check(
                case,
                seed,
                2,
                "return rawget(owner, held)\n",
                r#"[String("held")]"#,
            );
        }
    }

    #[test]
    fn strict_file_runner_halts_with_object_key_rawget_matrix() {
        let fixtures = manifest_dir().join("tests/fixtures/luajit/strict-object-key");
        for (file, stack) in [
            ("original.lua", r#"[String("original-value")]"#),
            ("other.lua", r#"[String("other-value")]"#),
            ("absent.lua", "[Null]"),
            ("deleted-original.lua", "[Null]"),
            ("deleted-other.lua", r#"[String("other-value")]"#),
        ] {
            let result = run_cli(|command| {
                command.arg(fixtures.join(file));
            });
            assert_eq!(result.status.code(), Some(0), "{file}: {}", result.stderr);
            assert!(result.stderr.is_empty(), "{file}: {}", result.stderr);
            assert_eq!(
                result.stdout,
                format!("vm halted\nstack: {stack}\n"),
                "{file}"
            );
        }
    }

    fn weak_cycle_file() -> PathBuf {
        manifest_dir().join("tests/fixtures/luajit/file-entry-weak-self-cycle.lua")
    }

    fn control_file(name: &str, bytes: &[u8]) -> PathBuf {
        let path = exclusive_subroot_at(&std::env::temp_dir().join("g5-lua-cli")).join(name);
        fs::write(&path, bytes).expect("write CLI control file");
        path
    }

    #[test]
    fn strict_file_runner_halts_with_collection_and_omission() {
        let collected = weak_cycle_file();
        let program = compile_source_file_with_options(
            &collected,
            pd_vm_compat_frontends::strict_lua_compile_options().expect("strict options"),
        )
        .expect("strict weak-cycle program")
        .program;
        assert_eq!(
            program
                .imports
                .iter()
                .map(|import| (import.name.as_str(), import.arity))
                .collect::<Vec<_>>(),
            [
                ("lua_internal::new_table", 0),
                ("lua_internal::set_edge", 3),
                ("lua_internal::set_metatable", 2),
                ("lua_internal::collect", 1),
                ("lua_internal::raw_len", 1),
                ("lua_internal::return_scalar", 1),
            ],
        );
        let schemas = program.host_import_schemas();
        assert_eq!(schemas.len(), program.imports.len());
        for (import, schema) in program.imports.iter().zip(schemas) {
            let schema = schema.as_ref().expect("each Lua import must bind exactly");
            assert_eq!(schema.name, import.name);
            println!("strict Lua exact schema: {schema:?}");
        }
        let source = fs::read(&collected).expect("checked-in weak-cycle fixture");
        let lines: Vec<_> = source.split_inclusive(|byte| *byte == b'\n').collect();
        let removed = b"collectgarbage('collect')\n";
        let positions: Vec<_> = lines
            .iter()
            .enumerate()
            .filter_map(|(index, line)| (*line == removed).then_some(index))
            .collect();
        assert_eq!(positions, [12], "delete only the collection statement");
        let [before, after] = [&lines[..12], &lines[13..]].map(|part| part.concat());
        let omitted = control_file(
            "weak-self-cycle-omitted.lua",
            &[&before[..], &after].concat(),
        );
        let control = fs::read(&omitted).expect("read raw control bytes");
        assert_eq!(
            [&control[..before.len()], removed, &control[before.len()..]].concat(),
            source
        );

        for (path, stack) in [(&collected, "[Float(1.0)]"), (&omitted, "[Float(2.0)]")] {
            let result = run_cli(|command| {
                command.arg(path);
            });
            assert_halted(&result, stack);
        }
    }

    const FIXED_MODULE_NAME: &str = "pd_fixed_bundle_fixture";

    fn fixed_module_fixtures() -> PathBuf {
        manifest_dir().join("tests/fixtures/luajit/strict-fixed-module")
    }

    #[test]
    fn strict_fixed_module_plain_emit_refuses_without_artifact() {
        let output = exclusive_subroot_at(&std::env::temp_dir().join("g5-lua-fixed-module"));
        for (file, phase, reason) in [
            ("write-first-read-second.lua", "Analyze", "ImportRefused"),
            ("write-second-read-first.lua", "Analyze", "ImportRefused"),
            (
                "after-last-local-and-collect.lua",
                "Analyze",
                "ImportRefused",
            ),
            ("module.lua", "Plan", "non-call return value"),
        ] {
            let source = fixed_module_fixtures().join(file);
            let artifact = output.join(file).with_extension("vmbc");
            let result = run_cli(|command| {
                command.arg("--emit-vmbc").arg(&artifact).arg(&source);
            });
            assert_eq!(result.status.code(), Some(1), "{file}: {}", result.stderr);
            assert!(result.stdout.is_empty(), "{file}: {}", result.stdout);
            assert!(!artifact.exists(), "{file}: refused source emitted VMBC");
            assert!(
                result.stderr.contains(&format!("{phase} refusal"))
                    && result.stderr.contains(reason)
                    && result
                        .stderr
                        .contains(source.to_str().expect("UTF-8 fixture path")),
                "{file}: {}",
                result.stderr
            );
        }
    }

    #[test]
    fn strict_fixed_module_plain_runner_halts_without_require() {
        let path = fixed_module_fixtures().join("unused-registration.lua");
        let artifact = exclusive_subroot_at(&std::env::temp_dir().join("g5-lua-fixed-module"))
            .join("unused-registration.vmbc");
        let emission = run_cli(|command| {
            command.arg("--emit-vmbc").arg(&artifact).arg(&path);
        });
        assert_eq!(emission.status.code(), Some(0), "{}", emission.stderr);
        assert!(emission.stderr.is_empty(), "{}", emission.stderr);
        assert!(artifact.is_file(), "default Strict emit produced no VMBC");
        let result = run_cli(|command| {
            command.arg(&path);
        });
        assert_halted(&result, "[Float(17.0)]");
    }

    fn run_fixed_module_fixture(main: &str) -> CliResult {
        let fixtures = fixed_module_fixtures();
        run_cli(|command| {
            command
                .arg("--strict-module")
                .arg(FIXED_MODULE_NAME)
                .arg(fixtures.join("module.lua"))
                .arg(fixtures.join(main));
        })
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn strict_fixed_module_file_boundary_rejects_bad_input_without_artifact() {
        let fixtures = fixed_module_fixtures();
        let temp = exclusive_subroot_at(&std::env::temp_dir().join("g5-module-boundary"));
        let main = fixtures.join("write-first-read-second.lua");
        let module = fixtures.join("module.lua");
        let artifact = temp.join("unwanted.vmbc");
        let result = run_cli(|c| {
            c.arg("--emit-vmbc")
                .arg(&artifact)
                .args(["--strict-module", "pd_fixed_bundle_fixture"])
                .arg(&module)
                .arg(&main);
        });
        assert!(!result.status.success() && !artifact.exists());
        let result = run_cli(|c| {
            c.args(["--strict-module", "pd_fixed_bundle_fixture"])
                .arg(&module)
                .arg(&main)
                .args(["--fuel", "0"]);
        });
        assert!(!result.status.success());
        let result = run_cli(|c| {
            c.args(["--strict-module", "pd_fixed_bundle_fixture"])
                .arg(&module)
                .arg(&main)
                .args(["--fuel", "1"])
                .current_dir(&temp);
        });
        assert_halted(&result, "[Float(73.0)]");

        let bad_main = temp.join("main.lua");
        let missing = temp.join("missing.lua");
        std::fs::write(&bad_main, "local a = require('pd_fixed_bundle_fixture')\nlocal b = require('wrong')\nreturn b[1]\n").unwrap();
        let result = run_cli(|c| {
            c.args(["--strict-module", "pd_fixed_bundle_fixture"])
                .arg(&missing)
                .arg(&bad_main);
        });
        let error = result.stderr;
        assert!(
            !result.status.success()
                && error.contains("request name is not registered")
                && error.contains("(line 2)")
                && !error.contains("missing.lua"),
            "{error}"
        );

        let alias = temp.join("alias.lua");
        std::fs::hard_link(&main, &alias)
            .or_else(|_| std::os::unix::fs::symlink(&main, &alias))
            .unwrap();
        let result = run_cli(|c| {
            c.args(["--strict-module", "pd_fixed_bundle_fixture"])
                .arg(&alias)
                .arg(&main);
        });
        assert!(!result.status.success() && result.stderr.contains("distinct files"));
        let bad_module = temp.join("badmodule.lua");
        std::fs::write(
            &bad_module,
            "local t = {41}\ncollectgarbage('collect')\nreturn 41\n",
        )
        .unwrap();
        let result = run_cli(|c| {
            c.args(["--strict-module", "pd_fixed_bundle_fixture"])
                .arg(&bad_module)
                .arg(&main);
        });
        let error = result.stderr;
        assert!(
            !result.status.success()
                && error.contains("badmodule.lua: Plan refusal at bytes 48..50 (line 3)"),
            "{error}"
        );
        std::fs::write(&bad_module, vec![b'x'; 16 * 1024 + 1]).unwrap();
        let result = run_cli(|c| {
            c.args(["--strict-module", "pd_fixed_bundle_fixture"])
                .arg(&bad_module)
                .arg(&main);
        });
        assert!(!result.status.success() && result.stderr.contains("source exceeds 16384 bytes"));
    }

    #[test]
    fn strict_fixed_module_second_request_observes_first_write() {
        let result = run_fixed_module_fixture("write-first-read-second.lua");
        assert_halted(&result, "[Float(73.0)]");
    }

    #[test]
    fn strict_fixed_module_first_alias_observes_second_write() {
        let result = run_fixed_module_fixture("write-second-read-first.lua");
        assert_halted(&result, "[Float(74.0)]");
    }

    #[test]
    fn strict_fixed_module_cache_survives_collection_after_alias_scope() {
        let result = run_fixed_module_fixture("after-last-local-and-collect.lua");
        assert_halted(&result, "[Float(73.0)]");
    }

    #[test]
    fn strict_fixed_module_cache_retains_negative_write_after_collection() {
        let result = run_fixed_module_fixture("after-negative-write-and-collect.lua");
        assert_halted(&result, "[Float(-73.5)]");
    }

    const LEXICAL_TABLE_RESULT: &str = "\
local function make()
  local t = {41}
  collectgarbage('collect')
  return t
end
local result = make()
collectgarbage('collect')
return result[1]
";

    #[test]
    fn strict_file_runner_halts_after_lexical_table_result_collection() {
        let path = control_file(
            "child-returns-table-across-collection.lua",
            LEXICAL_TABLE_RESULT.as_bytes(),
        );
        let artifact = path.with_extension("vmbc");
        let emission = run_cli(|command| {
            command.arg("--emit-vmbc").arg(&artifact).arg(&path);
        });
        if !emission.status.success() {
            assert!(!artifact.exists(), "refused source emitted an artifact");
            panic!("source failed to compile: {}", emission.stderr);
        }
        assert!(emission.stderr.is_empty(), "{}", emission.stderr);
        assert!(artifact.is_file());
        let result = run_cli(|command| {
            command.arg(&path);
        });
        assert_halted(&result, "[Float(41.0)]");
    }

    #[test]
    fn strict_file_runner_refuses_unproved_lexical_table_results_without_artifacts() {
        let source = LEXICAL_TABLE_RESULT;
        let tail = "zero-argument collect function tail";
        for (case, mutant, start, shape) in [
            (
                "capture",
                format!(
                    "local outside = {{}}\n{}",
                    source.replace("return t", "return outside")
                ),
                19,
                tail,
            ),
            (
                "alternate-result",
                source.replace("return t", "return make"),
                0,
                tail,
            ),
            (
                "parenthesized-call",
                source.replace("= make()", "= (make())"),
                0,
                tail,
            ),
            (
                "missing-child-collection",
                source.replacen("  collectgarbage('collect')\n", "", 1),
                0,
                tail,
            ),
            (
                "missing-caller-collection",
                source.replace("\ncollectgarbage('collect')\n", "\n"),
                0,
                tail,
            ),
            (
                "ordinary-chunk-return",
                "local t = {41}\nreturn t\n".into(),
                22,
                "non-call return value",
            ),
        ] {
            let end = if case == "ordinary-chunk-return" {
                start + 1
            } else {
                mutant.find("\nend\n").unwrap() + 4
            };
            let path = control_file(
                &format!("lexical-table-result-{case}.lua"),
                mutant.as_bytes(),
            );
            let artifact = path.with_extension("vmbc");
            let result = run_cli(|command| {
                command.arg("--emit-vmbc").arg(&artifact).arg(&path);
            });
            assert_eq!(result.status.code(), Some(1), "{case}: {}", result.stderr);
            assert!(
                result.stdout.is_empty() && !artifact.exists(),
                "{case}: {}",
                result.stdout
            );
            assert!(
                result
                    .stderr
                    .contains(&format!("Plan refusal at bytes {start}..{end} "))
                    && result.stderr.contains(shape),
                "{case}: {}",
                result.stderr
            );
        }
    }

    #[test]
    fn strict_file_runner_halts_after_zero_arg_collect_value_call() {
        // A lexical zero-parameter local function collects once through the
        // ordinary adapter and returns a finite decimal value. Its caller
        // passes the currently visible caller tables as one internal roots
        // packet, so the strong child edge survives while the independent
        // weak-only orphan is swept. The terminal `return sweep()` is the
        // complete guest result.
        let source = "\
local root = {}
local child = {}
root.child = child
local weak = {}
local mode = {}
mode.__mode = 'v'
setmetatable(weak, mode)
do
  local orphan = {}
  weak[1] = orphan
end
local function sweep()
  collectgarbage('collect')
  return 41
end
return sweep()
";
        let path = control_file("zero-arg-collect-value.lua", source.as_bytes());
        assert_halted(
            &run_cli(|command| {
                command.arg(path);
            }),
            "[Float(41.0)]",
        );

        // The same admitted shape with exactly the frozen sixteen caller
        // tables also runs through the real strict `.lua` file entry, so the
        // full packet width is exercised by production execution, not only by
        // the planner-width assertion.
        let mut sixteen = String::new();
        for index in 0..16 {
            sixteen.push_str(&format!("local t{index} = {{}}\n"));
        }
        sixteen.push_str(
            "local function sweep()\n  collectgarbage('collect')\n  return 41\nend\nreturn sweep()\n",
        );
        let sixteen_path = control_file("zero-arg-collect-value-sixteen.lua", sixteen.as_bytes());
        assert_halted(
            &run_cli(|command| {
                command.arg(sixteen_path);
            }),
            "[Float(41.0)]",
        );

        // A nominated lexical function may carry a builtin spelling: the
        // terminal direct zero-argument call is the proof, so `rawlen` here is
        // a nominal name and not a shadowed builtin use.
        let nominal = source
            .replace("local function sweep", "local function rawlen")
            .replace("return sweep()", "return rawlen()");
        let nominal_path = control_file("zero-arg-collect-value-nominal.lua", nominal.as_bytes());
        assert_halted(
            &run_cli(|command| {
                command.arg(nominal_path);
            }),
            "[Float(41.0)]",
        );

        // A real call to a table local named `rawlen` in the prefix is still a
        // shadowed builtin and must refuse before emission.
        let shadowed = source.replacen(
            "local weak = {}",
            "local rawlen = {}\nrawlen(root)\nlocal weak = {}",
            1,
        );
        let shadowed_path =
            control_file("zero-arg-collect-value-shadowed.lua", shadowed.as_bytes());
        let refused = run_cli(|command| {
            command.arg(shadowed_path);
        });
        assert!(!refused.status.success(), "shadowed rawlen was accepted");
        assert!(
            refused.stdout.is_empty(),
            "unexpected stdout: {}",
            refused.stdout
        );
        assert!(
            refused.stderr.contains("Plan refusal") && refused.stderr.contains("ShadowedBuiltin"),
            "unexpected refusal: {}",
            refused.stderr
        );
    }

    #[test]
    fn strict_file_runner_halts_after_single_entry_allocation_safepoint() {
        // One penultimate single-element numeric constructor followed by the
        // terminal finite decimal return is the sealed allocation safepoint.
        // In the shipped default mode automatic work stays off, so the real
        // `.lua` entry still allocates, writes index 1.0 and returns 9.0
        // without any private GC control.
        let source = "\
local root = {}
local child = {}
root.child = child
local weak = {}
local mode = {}
mode.__mode = 'v'
setmetatable(weak, mode)
do
  local orphan = {}
  weak[1] = orphan
end
local t = {7.0}
return 9.0
";
        let path = control_file("allocation-safepoint-single-entry.lua", source.as_bytes());
        let program = compile_source_file_with_options(
            &path,
            pd_vm_compat_frontends::strict_lua_compile_options().unwrap(),
        )
        .expect("strict allocation safepoint file must compile")
        .program;
        assert_eq!(
            program
                .imports
                .iter()
                .filter(|import| import.name == "lua_internal::new_table_at_safepoint")
                .count(),
            1,
            "the shipped compiler projects the one private constructor"
        );
        let alloc = program
            .imports
            .iter()
            .position(|import| import.name == "lua_internal::new_table_at_safepoint")
            .expect("private constructor import");
        assert_eq!(program.imports[alloc].arity, 1);
        assert!(
            program
                .imports
                .iter()
                .any(|import| import.name == "lua_internal::new_table"),
            "the prefix constructors keep the unchanged zero-argument import"
        );

        assert_halted(
            &run_cli(|command| {
                command.arg(path);
            }),
            "[Float(9.0)]",
        );

        // The ordinary neighbouring entry is unchanged: the weak-cycle file
        // still projects no private constructor and halts at its own value.
        let neighbor = compile_source_file_with_options(
            weak_cycle_file(),
            pd_vm_compat_frontends::strict_lua_compile_options().unwrap(),
        )
        .expect("strict weak-cycle file must compile")
        .program;
        assert!(
            neighbor
                .imports
                .iter()
                .all(|import| import.name != "lua_internal::new_table_at_safepoint"),
            "an ordinary neighbour keeps the original plan"
        );
        assert_halted(
            &run_cli(|command| {
                command.arg(weak_cycle_file());
            }),
            "[Float(1.0)]",
        );

        // A non-straight prefix is not selected: the real file still compiles
        // and runs through the unchanged strict plan and imports. The compiled
        // shape is exactly what the original planner emits, including the one
        // zero-argument `new_table` for the penultimate constructor.
        let branch = "\
local root = {}
local child = {}
root.child = child
if 1.0 < 2.0 then
  local ok = {}
end
local t = {7.0}
return 9.0
";
        let branch_path = control_file("allocation-safepoint-branch.lua", branch.as_bytes());
        let branch_program = compile_source_file_with_options(
            &branch_path,
            pd_vm_compat_frontends::strict_lua_compile_options().unwrap(),
        )
        .expect("an admitted branch prefix keeps the original strict plan")
        .program;
        assert!(
            branch_program
                .imports
                .iter()
                .all(|import| import.name != "lua_internal::new_table_at_safepoint"),
            "the original plan projects no private constructor"
        );
        let plain = branch_program
            .imports
            .iter()
            .position(|import| import.name == "lua_internal::new_table")
            .expect("ordinary constructor import");
        assert_eq!(branch_program.imports[plain].arity, 0);
        assert_halted(
            &run_cli(|command| {
                command.arg(branch_path);
            }),
            "[Float(9.0)]",
        );

        // Sixteen visible caller tables leave no result room in the root
        // batch, so the executable source keeps the original path.
        let mut sixteen = String::new();
        for index in 0..16 {
            sixteen.push_str(&format!("local t{index} = {{}}\n"));
        }
        sixteen.push_str("local t = {7.0}\nreturn 9.0\n");
        let sixteen_path = control_file("allocation-safepoint-16-roots.lua", sixteen.as_bytes());
        let sixteen_program = compile_source_file_with_options(
            &sixteen_path,
            pd_vm_compat_frontends::strict_lua_compile_options().unwrap(),
        )
        .expect("sixteen caller roots keep the original strict plan")
        .program;
        assert!(
            sixteen_program
                .imports
                .iter()
                .all(|import| import.name != "lua_internal::new_table_at_safepoint"),
            "sixteen caller roots project no private constructor"
        );
        let plain = sixteen_program
            .imports
            .iter()
            .position(|import| import.name == "lua_internal::new_table")
            .expect("ordinary constructor import");
        assert_eq!(sixteen_program.imports[plain].arity, 0);
        assert_halted(
            &run_cli(|command| {
                command.arg(sixteen_path);
            }),
            "[Float(9.0)]",
        );

        // Seventeen visible tables exceed the charged packet even further and
        // still fall back to the whole original path.
        let mut seventeen = String::new();
        for index in 0..17 {
            seventeen.push_str(&format!("local t{index} = {{}}\n"));
        }
        seventeen.push_str("local t = {7.0}\nreturn 9.0\n");
        let seventeen_path =
            control_file("allocation-safepoint-17-tables.lua", seventeen.as_bytes());
        let seventeen_program = compile_source_file_with_options(
            &seventeen_path,
            pd_vm_compat_frontends::strict_lua_compile_options().unwrap(),
        )
        .expect("seventeen visible tables keep the original strict plan")
        .program;
        assert!(
            seventeen_program
                .imports
                .iter()
                .all(|import| import.name != "lua_internal::new_table_at_safepoint"),
            "seventeen visible tables project no private constructor"
        );
        let plain = seventeen_program
            .imports
            .iter()
            .position(|import| import.name == "lua_internal::new_table")
            .expect("ordinary constructor import");
        assert_eq!(seventeen_program.imports[plain].arity, 0);
        assert_halted(
            &run_cli(|command| {
                command.arg(seventeen_path);
            }),
            "[Float(9.0)]",
        );
    }

    #[test]
    fn strict_file_runner_halts_after_pending_table_argument_collection() {
        // The earlier-evaluated `rawget(weak, 1)` is staged before the real
        // child call and appended to the child's one internal root packet, so
        // the first collection keeps the issued target and its strong child
        // while the independent weak-only orphan is swept. The consumer then
        // receives the retained table, the second independent source collection
        // runs with lexical roots only, and the guest observes Float(41).
        let prefix = "\
local weak = {}
local mode = {}
mode.__mode = 'v'
setmetatable(weak, mode)
do
  local target = {}
  local child = {}
  local orphan = {}
  target.child = child
  weak[1] = target
  weak[2] = child
  weak[3] = orphan
end
";
        let suffix = |argument: &str| {
            format!(
                "local function sweep()\n  collectgarbage('collect')\n  return nil\nend\nsetmetatable(rawget(weak, 1), {argument})\ncollectgarbage('collect')\nreturn 41\n"
            )
        };

        // Both admitted spellings execute the real child call exactly once.
        for (name, argument) in [
            ("pending-table-bare.lua", "sweep()"),
            ("pending-table-paren.lua", "(sweep())"),
        ] {
            let source = format!("{prefix}{}", suffix(argument));
            let path = control_file(name, source.as_bytes());
            assert_halted(
                &run_cli(|command| {
                    command.arg(path);
                }),
                "[Float(41.0)]",
            );
        }

        // Fifteen lexical roots plus the staged table are exactly the frozen
        // width and execute; sixteen plus the staged table refuse before
        // emission.
        for (extra, accepted) in [(13usize, true), (14usize, false)] {
            let mut source = String::new();
            for index in 0..extra {
                source.push_str(&format!("local fill{index} = {{}}\n"));
            }
            source.push_str(prefix);
            source.push_str(&suffix("sweep()"));
            let path = control_file(
                &format!("pending-table-width-{extra}.lua"),
                source.as_bytes(),
            );
            let result = run_cli(|command| {
                command.arg(path);
            });
            if accepted {
                assert_halted(&result, "[Float(41.0)]");
            } else {
                assert!(
                    !result.status.success(),
                    "16 + 1 was accepted: {}",
                    result.stdout
                );
                assert!(result.stdout.is_empty(), "{}", result.stdout);
                assert!(
                    result.stderr.contains("Plan refusal")
                        && result.stderr.contains("CapExceeded")
                        && result.stderr.contains("collection_roots"),
                    "{}",
                    result.stderr
                );
            }
        }

        // The ordered prefix proof also refuses a computed weak key and a mode
        // write that the install cannot observe. Both reach the ordinary Plan
        // refusal through the real file entry with no stdout.
        for (name, prefix) in [
            (
                "pending-table-indirect-key.lua",
                "local weak = {}\nlocal mode = {}\nmode.__mode = 'v'\nsetmetatable(weak, mode)\ndo\n  local target = {}\n  weak[1] = target\n  local key = 1\n  weak[key] = {}\nend\n",
            ),
            (
                "pending-table-mode-after-install.lua",
                "local weak = {}\nlocal mode = {}\nsetmetatable(weak, mode)\nmode.__mode = 'v'\ndo\n  local target = {}\n  weak[1] = target\nend\n",
            ),
        ] {
            let source = format!("{prefix}{}", suffix("sweep()"));
            let path = control_file(name, source.as_bytes());
            let refused = run_cli(|command| {
                command.arg(path);
            });
            assert!(!refused.status.success(), "{name} was accepted");
            assert!(refused.stdout.is_empty(), "{name}: {}", refused.stdout);
            assert!(
                refused.stderr.contains("Plan refusal")
                    && refused.stderr.contains("UnsupportedStatement"),
                "{name}: {}",
                refused.stderr
            );
        }

        // The old, unextended zero-argument path still runs its full sixteen
        // lexical roots through the same production file entry.
        let mut sixteen = String::new();
        for index in 0..16 {
            sixteen.push_str(&format!("local t{index} = {{}}\n"));
        }
        sixteen.push_str(
            "local function sweep()\n  collectgarbage('collect')\n  return 41\nend\nreturn sweep()\n",
        );
        let path = control_file("zero-arg-collect-value-sixteen-old.lua", sixteen.as_bytes());
        assert_halted(
            &run_cli(|command| {
                command.arg(path);
            }),
            "[Float(41.0)]",
        );
    }

    #[test]
    fn strict_file_runner_halts_after_scheduler_auto_pulse() {
        // The shipped default scheduler is 200/200 and its initial `4*total`
        // threshold of a fresh scope is zero, so the sealed safepoint is due
        // and runs one bounded pulse before the mutator continues. The real
        // file still halts with its terminal value.
        let source = "\
local root = {}
local child = {}
root.child = child
local weak = {}
local mode = {}
mode.__mode = 'v'
setmetatable(weak, mode)
do
  local orphan = {}
  weak[1] = orphan
end
local t = {7.0}
return 9.0
";
        let path = control_file("scheduler-auto-pulse.lua", source.as_bytes());
        let program = compile_source_file_with_options(
            &path,
            pd_vm_compat_frontends::strict_lua_compile_options().unwrap(),
        )
        .expect("strict scheduler auto-pulse file must compile")
        .program;
        assert_eq!(
            program
                .imports
                .iter()
                .filter(|import| import.name == "lua_internal::new_table_at_safepoint")
                .count(),
            1,
            "the shipped compiler still projects the one private constructor"
        );
        assert_halted(
            &run_cli(|command| {
                command.arg(&path);
            }),
            "[Float(9.0)]",
        );

        // A real source `collect` statement in the modified scheduler file
        // still projects the sealed allocation constructor and halts. Threshold
        // settlement/the weak clear itself is observed through the checked-in
        // weak-cycle file below, whose stack value depends on the collect.
        let collecting = source.replace(
            "end\nlocal t = {7.0}",
            "end\ncollectgarbage('collect')\nlocal t = {7.0}",
        );
        assert_ne!(collecting, source);
        let collected_path = control_file("scheduler-collect.lua", collecting.as_bytes());
        let collected_program = compile_source_file_with_options(
            &collected_path,
            pd_vm_compat_frontends::strict_lua_compile_options().unwrap(),
        )
        .expect("strict collected-scheduler file must compile")
        .program;
        assert!(
            collected_program
                .imports
                .iter()
                .any(|import| import.name == "lua_internal::collect"),
            "the collected file spells the source collect statement"
        );
        assert_eq!(
            collected_program
                .imports
                .iter()
                .filter(|import| import.name == "lua_internal::new_table_at_safepoint")
                .count(),
            1,
            "the modified program still projects the sealed safepoint import"
        );
        assert_halted(
            &run_cli(|command| {
                command.arg(&collected_path);
            }),
            "[Float(9.0)]",
        );

        // The weak-cycle file returns rawlen(weak): 1.0 means the source
        // `collect` cleared the orphan, 2.0 means it never reached the engine.
        assert_halted(
            &run_cli(|command| {
                command.arg(weak_cycle_file());
            }),
            "[Float(1.0)]",
        );

        // A stopped scheduler keeps the same terminal value; the source
        // option statement is still the reachable engine, and the import is
        // the one-argument absent form.
        let stopped = source.replace(
            "end\nlocal t = {7.0}",
            "end\ndo\n  collectgarbage('stop')\nend\nlocal t = {7.0}",
        );
        assert_ne!(stopped, source);
        let stopped_path = control_file("scheduler-stopped.lua", stopped.as_bytes());
        let stopped_program = compile_source_file_with_options(
            &stopped_path,
            pd_vm_compat_frontends::strict_lua_compile_options().unwrap(),
        )
        .expect("strict stopped-scheduler file must compile")
        .program;
        assert!(
            stopped_program
                .imports
                .iter()
                .any(|import| import.name == "lua_internal::collectgarbage_option_absent"),
            "the stopped file spells the source option statement"
        );
        assert_halted(
            &run_cli(|command| {
                command.arg(&stopped_path);
            }),
            "[Float(9.0)]",
        );

        // The unchanged neighbour never projects the safepoint import and
        // halts at its own value.
        let neighbor = compile_source_file_with_options(
            weak_cycle_file(),
            pd_vm_compat_frontends::strict_lua_compile_options().unwrap(),
        )
        .expect("strict weak-cycle neighbour must compile")
        .program;
        assert!(
            neighbor
                .imports
                .iter()
                .all(|import| import.name != "lua_internal::new_table_at_safepoint"),
            "an ordinary neighbour keeps the original plan"
        );
        assert_halted(
            &run_cli(|command| {
                command.arg(weak_cycle_file());
            }),
            "[Float(1.0)]",
        );
    }

    #[test]
    fn epoch_yield_does_not_qualify_as_a_halt() {
        let result = run_cli(|command| {
            command
                .args(["--epoch-deadline", "0", "--epoch-check-interval", "1"])
                .arg(weak_cycle_file());
        });
        assert!(
            result.status.success(),
            "{}: {}",
            result.status,
            result.stderr
        );
        assert!(
            result.stderr.is_empty(),
            "unexpected stderr: {}",
            result.stderr
        );
        assert!(
            result
                .stdout
                .lines()
                .any(|line| line.starts_with("vm yielded at epoch deadline ("))
        );
        assert!(
            !result
                .stdout
                .lines()
                .any(|line| line == "vm halted" || line.starts_with("stack: "))
        );
        assert_eq!(halted_stack(&result.stdout), None);
    }

    #[test]
    fn file_runner_requires_a_source_and_declines_repl() {
        for args in [&[][..], &["--repl"], &["--epoch-deadline", "0"]] {
            let result = run_cli(|command| {
                command.args(args);
            });
            assert_eq!(
                result.status.code(),
                Some(1),
                "unexpected result for {args:?}"
            );
            assert!(
                result.stdout.is_empty(),
                "unexpected stdout: {}",
                result.stdout
            );
            assert!(result.stderr.contains("file runner mode requires"));
            assert!(result.stderr.contains("source path"));
            if args.len() < 2 {
                assert!(result.stderr.contains("REPL mode is not available"));
            }
        }
    }

    #[test]
    fn rss_file_runner_preserves_core_cli_hosts() {
        let path = control_file(
            "core-cli-hosts.rss",
            b"fn add_one(x);\nfn echo(x);\necho(add_one(41));\n",
        );
        let result = run_cli(|command| {
            command.arg(path);
        });
        assert_halted(&result, "[Int(42)]");
    }

    #[test]
    fn example_corpus_compiles_emits_vmbc_and_runs_through_the_runner() {
        assert_example_corpus_boundaries();
    }

    #[test]
    fn rustscript_crates_are_pinned_to_the_frozen_full_sha() {
        assert_rustscript_pin();
    }

    #[test]
    fn strict_file_runner_halts_with_table_field_callable_matrix() {
        // Scope: only the single-value result of a closure held in a table
        // field. This lane does not claim table-receiver `__call` metamethods,
        // variadic arguments, multiple returns, or new syntax.
        let fixtures = manifest_dir().join("tests/fixtures/luajit/strict-table-field-callable");
        let cases = [
            ("named.lua", "[Float(42.0)]"),
            ("bracket-write.lua", "[Float(42.0)]"),
            ("bracket-call.lua", "[Float(42.0)]"),
        ];
        assert_eq!(cases.map(|(_, expected)| expected), ["[Float(42.0)]"; 3]);
        for (file, expected) in cases {
            let result = run_cli(|command| {
                command.arg(fixtures.join(file));
            });
            assert_halted(&result, expected);
            assert_eq!(result.status.code(), Some(0), "{file}: {}", result.stderr);
            assert!(result.stderr.is_empty(), "{file}: {}", result.stderr);
            assert_eq!(
                result.stdout,
                format!("vm halted\nstack: {expected}\n"),
                "{file}: {:?}",
                result.stdout
            );
            let lines: Vec<&str> = result.stdout.lines().collect();
            assert_eq!(lines.len(), 2, "{file}: {:?}", result.stdout);
            assert_eq!(lines[1], format!("stack: {expected}"), "{file}");
        }
    }

    /// Scope: only a local receiver that a rooted weak lookup produced, plus
    /// the `rawlen` snapshot taken after its delete. This lane does not claim
    /// a general `rawget` receiver, arbitrary weak modes, or new syntax; the
    /// four near-miss refusals stay covered by
    /// `tests/lua_plan_ir_spike/weak_lookup_rooted_delete.rs` and are not
    /// repeated here.
    #[test]
    fn strict_file_runner_halts_with_rooted_lookup_delete_matrix() {
        let fixtures =
            manifest_dir().join("tests/fixtures/luajit/strict-weak-lookup-rooted-delete");
        let cases = [
            ("child-direct-delete.lua", "[Float(0.0)]"),
            ("child-keep.lua", "[Float(1.0)]"),
            ("child-direct-delete-no-second-collect.lua", "[Float(1.0)]"),
            ("child-lookup-delete.lua", "[Float(0.0)]"),
        ];
        // Two files halt at zero: the rooted lookup delete and the direct delete.
        assert_eq!(
            cases
                .iter()
                .filter(|(_, expected)| *expected == "[Float(0.0)]")
                .count(),
            2,
            "the matrix keeps two zero shells and two one shells"
        );
        for (file, expected) in cases {
            let result = run_cli(|command| {
                command.arg(fixtures.join(file));
            });
            assert_eq!(result.status.code(), Some(0), "{file}: {}", result.stderr);
            assert_halted(&result, expected);
            assert!(result.stderr.is_empty(), "{file}: {}", result.stderr);
            assert_eq!(
                result.stdout,
                format!("vm halted\nstack: {expected}\n"),
                "{file}: {:?}",
                result.stdout
            );
            let lines: Vec<&str> = result.stdout.lines().collect();
            assert_eq!(lines.len(), 2, "{file}: {:?}", result.stdout);
            assert_eq!(lines[1], format!("stack: {expected}"), "{file}");
        }
    }

    #[test]
    fn strict_file_runner_halts_with_isrunning_matrix() {
        // Scope: only the no-data `collectgarbage('isrunning')` terminal return,
        // observed once with GC running and once directly after
        // `collectgarbage('stop')`. This lane does not claim `restart` recovery
        // values, `step` counting, automatic GC timing, or new syntax.
        let fixtures = manifest_dir().join("tests/fixtures/luajit/strict-isrunning");
        let cases = [
            ("isrunning-default.lua", "[Bool(true)]"),
            ("isrunning-stopped.lua", "[Bool(false)]"),
        ];
        // The matrix only means something while the two expectations differ and
        // exactly one of them is the stopped-state shell.
        assert_ne!(
            cases[0].1, cases[1].1,
            "the two expectations must stay distinct"
        );
        assert_eq!(
            cases
                .iter()
                .filter(|(_, expected)| *expected == "[Bool(false)]")
                .count(),
            1,
            "exactly one fixture observes the stopped state"
        );
        for (file, expected) in cases {
            let result = run_cli(|command| {
                command.arg(fixtures.join(file));
            });
            assert_eq!(result.status.code(), Some(0), "{file}: {}", result.stderr);
            assert_halted(&result, expected);
            assert!(result.stderr.is_empty(), "{file}: {}", result.stderr);
            assert_eq!(
                result.stdout,
                format!("vm halted\nstack: {expected}\n"),
                "{file}: {:?}",
                result.stdout
            );
            let lines: Vec<&str> = result.stdout.lines().collect();
            assert_eq!(lines.len(), 2, "{file}: {:?}", result.stdout);
            assert_eq!(lines[0], "vm halted", "{file}");
            assert_eq!(lines[1], format!("stack: {expected}"), "{file}");
        }
    }
}

fn assert_rustscript_pin() {
    let cargo_toml = fs::read_to_string(manifest_dir().join("Cargo.toml")).expect("Cargo.toml");
    let cargo_lock = fs::read_to_string(manifest_dir().join("Cargo.lock")).expect("Cargo.lock");

    assert!(
        cargo_toml.contains(&format!("rev = \"{CORE_REV}\"")),
        "Cargo.toml must pin the frozen full SHA"
    );
    assert!(
        cargo_toml.contains(&format!("git = \"{RUSTSCRIPT_GIT}\"")),
        "Cargo.toml must use the canonical HTTPS Git remote"
    );
    assert!(
        !cargo_toml.contains("path = \"../") && !cargo_toml.contains("path = '/"),
        "production RustScript crates must not use path pins"
    );
    assert!(
        !cargo_toml.contains("/home/"),
        "production RustScript crates must not use machine-specific paths"
    );

    let expected_source = rustscript_lock_source();
    let mut proven = Vec::new();
    for block in lock_package_blocks(&cargo_lock) {
        let Some(name) = lock_package_name(block) else {
            continue;
        };
        let Some(source) = lock_package_source(block) else {
            continue;
        };
        if !source.contains("github.com/rustscript-lang/rustscript") {
            continue;
        }
        assert_eq!(
            source.trim(),
            format!("\"{expected_source}\""),
            "Cargo.lock {name} must use the canonical HTTPS source at the pinned full rev"
        );
        proven.push(name.to_string());
    }
    assert!(
        proven.iter().any(|name| name == "pd-vm"),
        "Cargo.lock must prove pd-vm source: {proven:?}"
    );
    assert!(
        proven.iter().any(|name| name == "pd-host-function"),
        "Cargo.lock must prove pd-host-function source: {proven:?}"
    );
    assert!(
        proven.iter().any(|name| name == "pd-host-schema"),
        "Cargo.lock must prove pd-host-schema source: {proven:?}"
    );
}

#[test]
fn example_corpus_has_the_exact_checked_in_count() {
    let corpus = example_corpus();
    assert_eq!(
        corpus.len(),
        EXPECTED_JS_LUA_EXAMPLES,
        "JS/Lua example corpus count drifted: {corpus:?}"
    );
}

fn assert_example_corpus_boundaries() {
    let corpus = example_corpus();
    assert_eq!(corpus.len(), EXPECTED_JS_LUA_EXAMPLES);
    let runnable = prepare_runnable_corpus();

    for source in corpus {
        let name = source
            .file_name()
            .expect("example file name")
            .to_str()
            .expect("utf-8 example name");
        let runnable_path = runnable.join(name);
        let compiled = compile_example(&runnable_path);
        let vmbc = encode_program(&compiled.program)
            .unwrap_or_else(|error| panic!("{} VMBC encode failed: {error}", source.display()));
        assert!(!vmbc.is_empty(), "{} produced empty VMBC", source.display());

        if name.contains("complex") {
            let imports: Vec<&str> = compiled
                .program
                .imports
                .iter()
                .map(|import| import.name.as_str())
                .collect();
            assert!(
                imports
                    .iter()
                    .any(|import| import.contains("runtime::sleep")),
                "{} missing host import runtime::sleep: {imports:?}",
                source.display()
            );
            assert!(
                compiled.functions.iter().any(|func| func.name == "print")
                    || imports.contains(&"print"),
                "{} should keep callable print provenance: functions={:?} imports={imports:?}",
                source.display(),
                compiled
                    .functions
                    .iter()
                    .map(|func| func.name.as_str())
                    .collect::<Vec<_>>(),
            );
        }

        let result = run_cli(|command| {
            command.arg(&runnable_path);
        });
        match name {
            "example.lua" | "example_complex.lua" => {
                assert_eq!(
                    result.status.code(),
                    Some(1),
                    "strict CLI must refuse {name}"
                );
                assert!(
                    result.stdout.is_empty(),
                    "unexpected stdout for {name}: {}",
                    result.stdout
                );
                assert!(
                    result.stderr.contains(name),
                    "missing file diagnostic: {}",
                    result.stderr
                );
                continue;
            }
            _ => assert!(result.status.success(), "{name}: {}", result.stderr),
        }
        let CliResult { stdout, stderr, .. } = result;

        assert!(
            stderr.trim().is_empty(),
            "{} produced unexpected stderr:\n{stderr}",
            source.display()
        );
        // Core's CLI print sink does not append a newline to guest output.
        let printed = expected_corpus_output(name);
        assert!(
            stdout
                .strip_prefix(printed)
                .and_then(halted_stack)
                .is_some(),
            "{name} must print {printed:?} and halt: {stdout:?}"
        );
        if name == "example_complex.js" {
            let strict = compile_source_file_with_options(
                &runnable_path,
                pd_vm_compat_frontends::strict_lua_compile_options().expect("strict options"),
            )
            .expect("strict-runner options must also accept JS importing RSS");
            assert_eq!(strict.program.imports, compiled.program.imports);
            assert_eq!(
                strict.program.host_import_schemas(),
                compiled.program.host_import_schemas(),
            );
        }
    }
}

#[test]
fn javascript_map_array_and_callable_semantics_survive_the_frozen_core() {
    let compiled = compile_source_with_flavor_and_options(
        r#"
            function add(lhs, rhs) {
                return lhs + rhs;
            }
            const obj = { score: 7 };
            const arr = [1, 2, 3];
            add(obj.score, arr[1]);
        "#,
        SourceFlavor::JavaScript,
        pd_vm_compat_frontends::compile_options(),
    )
    .expect("map/array/callable fixture should compile");
    assert!(
        !compiled.program.callable_prototypes.is_empty()
            || !compiled.program.script_functions.is_empty()
            || !compiled.functions.is_empty(),
        "callable provenance should be recorded for a JS function"
    );
    let vmbc = encode_program(&compiled.program).expect("fixture VMBC");
    assert!(!vmbc.is_empty());

    let mut vm = Vm::new(compiled.program);
    let status = vm.run().expect("fixture should run");
    assert_eq!(status, VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Int(9)]);
}

#[test]
fn lua_map_array_and_callable_semantics_survive_the_frozen_core() {
    let compiled = compile_source_with_flavor_and_options(
        r#"
            local function add(lhs, rhs)
                return lhs + rhs
            end
            local obj = { score = 7 }
            local arr = {1, 2, 3}
            add(obj.score, arr[2])
        "#,
        SourceFlavor::Lua,
        legacy_lua_compile_options(),
    )
    .expect("lua map/array/callable fixture should compile");
    assert!(
        !compiled.program.callable_prototypes.is_empty()
            || !compiled.program.script_functions.is_empty()
            || !compiled.functions.is_empty(),
        "callable provenance should be recorded for a Lua function"
    );
    let mut vm = Vm::new(compiled.program);
    let status = vm.run().expect("fixture should run");
    assert_eq!(status, VmStatus::Halted);
    // Compatibility Lua arrays are 0-indexed, matching JS: arr[2] is 3.
    assert_eq!(vm.stack(), &[Value::Int(10)]);
}

#[test]
fn second_diagnostic_probe_does_not_overwrite_the_first() {
    let first_marker = "print(1)\n";
    let second_marker = "print(2)\n";
    assert_ne!(first_marker, second_marker);

    let first = diagnostic_scratch();
    let first_probe = first.join("probe.py");
    fs::write(&first_probe, first_marker).expect("write first diagnostic probe");
    assert_eq!(
        fs::read_to_string(&first_probe).expect("read first diagnostic probe"),
        first_marker,
        "first staging must write the complete probe before the second write"
    );

    let second = diagnostic_scratch();
    let second_probe = second.join("probe.py");
    fs::write(&second_probe, second_marker).expect("write second diagnostic probe");

    assert_eq!(
        fs::read_to_string(&first_probe).expect("read first diagnostic probe after second write"),
        first_marker,
        "second same-name write overwrote {}; second path is {}",
        first_probe.display(),
        second_probe.display()
    );
    assert_ne!(
        first_probe, second_probe,
        "second diagnostic staging reused the first probe path"
    );
    assert_eq!(
        fs::read_to_string(&second_probe).expect("read second diagnostic probe"),
        second_marker,
        "second diagnostic probe must keep its own marker"
    );
    let diagnostics_parent = scratch_root().join("diagnostics");
    assert!(
        first.starts_with(&diagnostics_parent),
        "first diagnostic root must stay under scratch_root()/diagnostics: {}",
        first.display()
    );
    assert!(
        second.starts_with(&diagnostics_parent),
        "second diagnostic root must stay under scratch_root()/diagnostics: {}",
        second.display()
    );
}

#[test]
fn corpus_staging_preserves_diagnostic_probe_files() {
    let diagnostics = diagnostic_scratch();
    let kept = diagnostics.join("kept.txt");
    fs::write(&kept, "diagnostic-owner\n").expect("write diagnostic marker");

    let examples = prepare_runnable_corpus();

    let python = diagnostics.join("probe.py");
    fs::write(&python, "print(1)\n").expect("write unsupported source");
    assert_eq!(
        fs::read_to_string(&kept).expect("diagnostic marker survives corpus staging"),
        "diagnostic-owner\n",
        "corpus staging must keep the diagnostic owner directory"
    );
    assert_eq!(
        fs::read_to_string(&python).expect("diagnostic probe survives corpus staging"),
        "print(1)\n"
    );
    assert!(
        examples.join("example.lua").is_file(),
        "staged corpus must survive the diagnostic probe write"
    );
    assert!(
        !examples.starts_with(&diagnostics),
        "corpus staging must not live inside the diagnostic owner"
    );
    assert!(
        !diagnostics.starts_with(&examples),
        "diagnostic probes must not live inside the staged corpus"
    );
}

#[test]
fn unsupported_language_and_invalid_sources_produce_portable_diagnostics() {
    let tmp = diagnostic_scratch();
    let python = tmp.join("probe.py");
    fs::write(&python, "print(1)\n").expect("write unsupported source");
    let error = expect_err(
        compile_source_file_with_options(
            python.as_path(),
            pd_vm_compat_frontends::compile_options(),
        ),
        "Python is not a compatibility frontend",
    );
    let message = error.to_string();
    assert!(
        matches!(error, SourcePathError::UnsupportedExtension(ref ext) if ext == "py"),
        "unsupported-language diagnostic should be UnsupportedExtension(py): {error:?}"
    );
    assert!(
        message.to_ascii_lowercase().contains("unsupported") && message.contains(".py"),
        "unsupported-language diagnostic should mention the extension: {message}"
    );
    assert!(
        !message.contains("/home/wow"),
        "diagnostics must not mention a machine-specific path: {message}"
    );

    let js_error = expect_err(
        compile_source_with_flavor_and_options(
            "function (",
            SourceFlavor::JavaScript,
            pd_vm_compat_frontends::compile_options(),
        ),
        "invalid JS should fail",
    );
    let js_message = js_error.to_string();
    assert!(!js_message.is_empty(), "JS diagnostics must not be empty");
    assert!(
        !js_message.contains("/home/wow"),
        "JS diagnostics must not mention a machine-specific path: {js_message}"
    );

    let lua_error = expect_err(
        compile_source_with_flavor_and_options(
            "function (",
            SourceFlavor::Lua,
            legacy_lua_compile_options(),
        ),
        "invalid Lua should fail",
    );
    let lua_message = lua_error.to_string();
    assert!(!lua_message.is_empty(), "Lua diagnostics must not be empty");
    assert!(
        !lua_message.contains("/home/wow"),
        "Lua diagnostics must not mention a machine-specific path: {lua_message}"
    );

    let rss_error = expect_err(compile_source("fn broken("), "invalid RSS should fail");
    let rss_message = rss_error.to_string();
    assert!(!rss_message.is_empty());
}

#[test]
fn public_entry_rejects_a_lua_path_with_missing_lua_frontend() {
    let tmp = diagnostic_scratch();
    let lua = tmp.join("withdrawn.lua");
    let source = "local value = 41\nvalue + 1\n";
    fs::write(&lua, source).expect("write lua source");

    // The file itself is well formed: the stage-one harness still lowers it.
    compile_source_file_with_options(&lua, legacy_lua_compile_options())
        .expect("the legacy harness must still lower this source");

    // The public entry serves JavaScript only, so the frozen Core recognises
    // `.lua`, reads the file, and rejects it before any frontend runs.
    let error = expect_err(
        compile_source_file_with_options(&lua, pd_vm_compat_frontends::compile_options()),
        "the public entry must not serve Lua",
    );
    assert!(
        matches!(
            error,
            SourcePathError::MissingFrontendPlugin(SourceFlavor::Lua)
        ),
        "a .lua path through compile_options() must fail with MissingFrontendPlugin(Lua): {error:?}"
    );
}

#[test]
fn frozen_strings_fixture_matches_recorded_origin() {
    let bytes = include_bytes!("fixtures/frozen_stdlib/strings.rss");
    assert_eq!(bytes.len(), FROZEN_STRINGS_BYTES);
    let origin = fs::read_to_string(manifest_dir().join("tests/fixtures/frozen_stdlib/ORIGIN"))
        .expect("frozen strings ORIGIN");
    assert!(
        origin.contains(FROZEN_STRINGS_ORIGIN_REV),
        "ORIGIN must record the original strings.rss source revision"
    );
    assert!(
        origin.contains(FROZEN_STRINGS_SHA256),
        "ORIGIN must record the frozen strings.rss sha256"
    );
    let digest = Command::new("sha256sum")
        .arg(manifest_dir().join("tests/fixtures/frozen_stdlib/strings.rss"))
        .output()
        .expect("sha256sum");
    assert!(digest.status.success(), "sha256sum should run");
    let stdout = String::from_utf8_lossy(&digest.stdout);
    assert!(
        stdout.starts_with(FROZEN_STRINGS_SHA256),
        "vendored strings.rss hash drifted: {stdout}"
    );
    assert!(FROZEN_STRINGS_RSS.contains("pub fn non_empty(value: string) -> bool"));
}

#[test]
fn publish_workflow_rewrites_git_deps_to_frozen_crates_io_versions() {
    let workflow = fs::read_to_string(manifest_dir().join(".github/workflows/publish-crates.yml"))
        .expect("publish workflow");
    assert!(
        !workflow.contains("0.22.2"),
        "publish workflow must not pin the old 0.22.2 crates.io version"
    );
    assert!(
        workflow.contains("PD_VM_VERSION: ${{ inputs.pd_vm_version || '0.1.0' }}"),
        "publish workflow must default pd-vm to frozen 0.1.0"
    );
    assert!(
        workflow.contains("'pd-vm': os.environ.get('PD_VM_VERSION') or '0.1.0'"),
        "publish rewrite must map pd-vm git/path deps to crates.io 0.1.0"
    );
    assert!(
        workflow.contains("'pd-host-function': os.environ.get('PD_VM_VERSION') or '0.1.0'"),
        "publish rewrite must map pd-host-function git/path deps to crates.io 0.1.0"
    );

    let readme = fs::read_to_string(manifest_dir().join("README.md")).expect("README");
    assert!(
        !readme.contains("0.22.2"),
        "README must not advertise the old 0.22.2 crates.io version"
    );
    assert!(
        readme.contains("pd-vm = \"0.1.0\""),
        "README dependency example must use frozen pd-vm 0.1.0"
    );
    assert!(
        readme.contains("pd-vm-compat-frontends = \"0.1.0\""),
        "README dependency example must use frozen pd-vm-compat-frontends 0.1.0"
    );
}
