//! Cross-module file entry and load-path pins for this slice.
//!
//! The fixed-module runner already owns the require cache. These tests reuse
//! it: the caller reads the module table, and a second require returns that
//! same table instead of running the initializer again. This slice does not
//! add a GC, control-flow, or exponentiation feature, and it does not add an
//! old-syntax rejector.
//!
//! Unpromised here: `coroutine.*`, dynamic `load` / `loadfile` / `loadstring`,
//! `debug`, FFI, and host I/O beyond the reused cache. Ordinary `require`
//! stays a call. A comment or string that spells `require` is not a dependency.

#[allow(dead_code)]
#[path = "../../src/frontends/lua/analysis.rs"]
mod analysis;
#[path = "../../src/frontends/lua/ast.rs"]
mod ast;
#[path = "../../src/frontends/lua/lexer.rs"]
mod lexer;
#[path = "../../src/frontends/lua/parser.rs"]
mod parser;
#[allow(dead_code)]
#[path = "../../src/frontends/lua/resolve.rs"]
mod resolve;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::{STRICT_LUA_PLUGIN, strict_lua_compile_options};
use vm::{ModuleImport, SourcePlugin};

const MODULE_NAME: &str = "cross_module_cache";
const ABSENT: &str = "absent.lua";
const ORDINARY: &[&str] = &["./ordinary.lua", "./also_ordinary.lua"];

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/cross-module")
        .join(name)
}

fn read_fixture(name: &str) -> String {
    fs::read_to_string(fixture(name)).expect("read cross-module fixture")
}

fn module_initializer(source: &str) -> f64 {
    let start = source.find('{').expect("module table");
    let end = start + source[start..].find('}').expect("module table end");
    source[start + 1..end]
        .trim()
        .parse()
        .expect("module initializer")
}

fn assigned_literal(source: &str) -> f64 {
    let marker = "a[1] = ";
    let start = source.find(marker).expect("caller write") + marker.len();
    let rest = &source[start..];
    let end = rest.find('\n').unwrap_or(rest.len());
    rest[..end].trim().parse().expect("caller write literal")
}

fn float_stack(value: f64) -> String {
    if value.fract() == 0.0 && value.is_finite() {
        format!("[Float({value:.1})]")
    } else {
        format!("[Float({value})]")
    }
}

fn run_cli(args: &[&Path]) -> (bool, String, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"));
    command.args(args);
    let output = command.output().expect("launch pd-vm-compat-run");
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 CLI stdout");
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 CLI stderr");
    (output.status.success(), stdout, stderr)
}

fn assert_halted(args: &[&Path], expected_stack: &str) {
    let (ok, stdout, stderr) = run_cli(args);
    assert!(ok, "runner failed: {stderr}");
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    let (before, stack) = stdout
        .trim_end_matches(['\n', '\r'])
        .rsplit_once('\n')
        .expect("halt stack");
    assert_eq!(before.lines().last(), Some("vm halted"), "{stdout}");
    assert_eq!(
        stack.strip_prefix("stack: "),
        Some(expected_stack),
        "{stdout}"
    );
}

fn edges_of(plugin: &dyn SourcePlugin, name: &str) -> Result<Vec<ModuleImport>, String> {
    let path = fixture(name);
    let source = read_fixture(name);
    let context = vm::SourceFrontendContext {
        source_id: 0,
        original_path: Some(&path),
        phase: vm::ParsePhase::Standalone,
        host_api_catalog: None,
        imports: &[],
    };
    plugin
        .parse_module_imports(&source, &path, &context)
        .map_err(|error| error.to_string())
}

fn assert_no_absent_edge(plugin: &dyn SourcePlugin, name: &str) {
    if let Ok(edges) = edges_of(plugin, name) {
        assert!(
            edges.iter().all(|edge| !edge.spec.contains(ABSENT)),
            "{name}: comment or string require became a dependency: {edges:?}"
        );
    }
}

fn candidate_specs(source: &str) -> Vec<String> {
    let unit = analysis::analyze(source).expect("ordinary require still parses");
    unit.candidates()
        .iter()
        .map(|candidate| match &candidate.role {
            analysis::ImportRole::Namespace { spec, .. }
            | analysis::ImportRole::Named { spec, .. }
            | analysis::ImportRole::Host { spec, .. } => spec.text().to_string(),
        })
        .collect()
}

fn require_call_specs(stmts: &[ast::Stmt], out: &mut Vec<String>) {
    for stmt in stmts {
        match stmt {
            ast::Stmt::Local { values, .. } | ast::Stmt::Assign { values, .. } => {
                for expr in &values.exprs {
                    if let Some(spec) = require_spec(expr) {
                        out.push(spec);
                    }
                }
            }
            ast::Stmt::Call { call, .. } => {
                if let Some(spec) = require_spec(call) {
                    out.push(spec);
                }
            }
            ast::Stmt::Return { values, .. } => {
                for expr in &values.exprs {
                    if let Some(spec) = require_spec(expr) {
                        out.push(spec);
                    }
                }
            }
            ast::Stmt::Do { body, .. } => require_call_specs(&body.stmts, out),
            ast::Stmt::LocalFunction { func, .. } => require_call_specs(&func.body.stmts, out),
            ast::Stmt::Function { body, .. } => require_call_specs(&body.body.stmts, out),
            _ => {}
        }
    }
}

fn require_spec(expr: &ast::Expr) -> Option<String> {
    let ast::Expr::SuffixChain { base, steps, .. } = expr else {
        return None;
    };
    let ast::Expr::Name { name, .. } = base.as_ref() else {
        return None;
    };
    if !name.is("require") {
        return None;
    }
    let [ast::Suffix::Call { args, .. }, ..] = steps.as_slice() else {
        return None;
    };
    let ast::Args::List(list) = args else {
        return None;
    };
    let [ast::Expr::String { bytes, .. }] = list.exprs.as_slice() else {
        return None;
    };
    String::from_utf8(bytes.clone()).ok()
}

#[test]
fn file_entry_reads_module_return_and_second_require_hits_cache() {
    let module = fixture("module.lua");
    let initializer = module_initializer(&read_fixture("module.lua"));
    let write_source = read_fixture("cached-write.lua");
    let written = assigned_literal(&write_source);
    assert_ne!(
        written, initializer,
        "the cache proof needs a write distinct from the module initializer"
    );
    // The reused certifier accepts this write-then-second-read shape. A second
    // read with no write is outside that proof, so this slice does not widen it.
    // 19 surviving in place of the initializer 41 means the module body did not run again.
    let write_main = fixture("cached-write.lua");
    assert_halted(
        &[
            Path::new("--strict-module"),
            Path::new(MODULE_NAME),
            module.as_path(),
            write_main.as_path(),
        ],
        &float_stack(written),
    );
    assert_ne!(float_stack(written), float_stack(initializer));
    assert!(
        write_source.contains("return b[1]"),
        "the caller must read the module return"
    );
}

#[test]
fn load_path_ignores_require_in_comments_and_strings() {
    assert!(
        !fixture("comment-require.lua")
            .with_file_name(ABSENT)
            .exists()
    );
    assert_no_absent_edge(&STRICT_LUA_PLUGIN, "comment-require.lua");
    assert_no_absent_edge(&STRICT_LUA_PLUGIN, "string-require.lua");

    let comment = fixture("comment-require.lua");
    vm::compile_source_file_with_options(&comment, strict_lua_compile_options().unwrap())
        .expect("a comment require must not become a module read");
    assert_halted(&[&comment], "[Float(17.0)]");

    let source = read_fixture("static-plus-comment.lua");
    let admitted = analysis::admit_production(&source).expect("the real rss link still admits");
    assert_eq!(
        admitted
            .projected()
            .iter()
            .map(|edge| edge.spec.as_str())
            .collect::<Vec<_>>(),
        vec!["./present.rss"]
    );
    assert!(
        admitted
            .projected()
            .iter()
            .all(|edge| !edge.spec.contains(ABSENT))
    );
}

#[test]
fn ordinary_require_call_is_not_a_static_dependency_or_deleted_statement() {
    let source = read_fixture("ordinary-require.lua");
    let chunk = parser::parse_chunk(source.as_bytes()).expect("ordinary require stays Lua");
    let mut calls = Vec::new();
    require_call_specs(&chunk.body.stmts, &mut calls);
    assert_eq!(
        calls, ORDINARY,
        "the loader must not delete ordinary require calls"
    );

    let specs = candidate_specs(&source);
    for spec in ORDINARY {
        assert!(
            !specs.iter().any(|candidate| candidate == spec),
            "ordinary require was classified as a static link: {specs:?}"
        );
    }
    let ordinary_path = fixture("ordinary-require.lua");
    let ordinary_context = vm::SourceFrontendContext {
        source_id: 0,
        original_path: Some(&ordinary_path),
        phase: vm::ParsePhase::Standalone,
        host_api_catalog: None,
        imports: &[],
    };
    if let Ok(edges) =
        STRICT_LUA_PLUGIN.parse_module_imports(&source, &ordinary_path, &ordinary_context)
    {
        for spec in ORDINARY {
            assert!(
                edges.iter().all(|edge| edge.spec != *spec),
                "ordinary require was published as a dependency: {edges:?}"
            );
        }
    }

    match analysis::admit_production(&source) {
        Ok(admitted) => {
            let skipped = admitted.statements_to_skip();
            for (index, stmt) in chunk.body.stmts.iter().enumerate() {
                let mut specs = Vec::new();
                require_call_specs(std::slice::from_ref(stmt), &mut specs);
                if specs.iter().any(|spec| ORDINARY.contains(&spec.as_str())) {
                    assert!(
                        !skipped.contains(&(index as u32)),
                        "ordinary require statement {index} was statically deleted"
                    );
                }
            }
        }
        Err(error) => {
            let slice = &source[error.span.start as usize..error.span.end as usize];
            assert!(
                slice.contains("require") || slice.contains("ordinary.lua"),
                "refusal dropped the ordinary require call: {slice} ({})",
                error.message
            );
        }
    }
}
