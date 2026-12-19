//! Static-link integration coverage and a historical fixture adapter.
//!
//! The production plugin admits the whole declarative prefix before returning
//! edges. The parity adapter below only serves fixture profiles that exercise
//! early Core linking or the test-only control lowerer.

#[allow(dead_code)]
#[path = "../common/mod.rs"]
mod common;
use common::*;

#[allow(dead_code)]
#[path = "../../src/frontends/lua/analysis.rs"]
mod analysis;
#[path = "../../src/frontends/lua/ast.rs"]
pub(super) mod ast;
#[allow(dead_code)]
#[path = "../../src/frontends/lua/resolve.rs"]
pub(super) mod resolve;

// Historical fixture profile, also shared with the test-only control lowerer.
pub(super) mod parity_links {
    //! Historical control/static-link fixture profile; never used by LuaPlugin.

    use super::analysis::PhysicalMap;
    use super::ast::{Args, AssignTarget, Expr, Span, Stmt, Suffix};
    use super::lexer;
    use super::parser;
    use vm::{ImportClause, ModuleImport, NamedImport, ParseError, SourceError, SourcePathError};

    pub(crate) struct ClassifiedLink {
        // The control lowerer matches this declaration span to a resolver binding.
        // A second include of this file only scans imports and does not read it.
        #[allow(dead_code)]
        pub decl_span: Span,
        pub alias: String,
        pub spec: String,
        pub member: Option<String>,
        name_start: u32,
    }

    pub(crate) fn top_level_links(chunk: &super::ast::Chunk) -> Vec<ClassifiedLink> {
        let mut links = Vec::new();
        let mut require_shadowed = false;
        for stmt in &chunk.body.stmts {
            if !require_shadowed && let Some(link) = classify_local(stmt) {
                links.push(link);
            }
            if binds_require(stmt) {
                require_shadowed = true;
            }
        }
        links
    }

    pub(crate) fn static_module_imports(
        source: &str,
    ) -> Result<Vec<ModuleImport>, SourcePathError> {
        let chunk = parser::parse_chunk(source.as_bytes()).map_err(syntax_to_path_error)?;
        let lines = PhysicalMap::new(source.as_bytes());
        Ok(top_level_links(&chunk)
            .into_iter()
            .map(|link| module_import(&lines, link))
            .collect())
    }

    fn syntax_to_path_error(err: lexer::SyntaxError) -> SourcePathError {
        SourcePathError::Source(SourceError::Parse(ParseError::at_line(
            usize::try_from(err.line).unwrap_or(usize::MAX),
            err.message,
        )))
    }

    fn classify_local(stmt: &Stmt) -> Option<ClassifiedLink> {
        let Stmt::Local { names, values, .. } = stmt else {
            return None;
        };
        let [local_name] = names.as_slice() else {
            return None;
        };
        // One value only. `local alias = require(...).tag, side_effect()` is not
        // a link, so the extra call is not removed from the statement.
        let [value] = values.exprs.as_slice() else {
            return None;
        };
        let link = require_link(value)?;
        Some(ClassifiedLink {
            decl_span: local_name.name.span,
            alias: utf8_bytes(&local_name.name.bytes)?,
            spec: link.spec,
            member: link.member,
            name_start: link.name_start,
        })
    }

    fn module_import(lines: &PhysicalMap, link: ClassifiedLink) -> ModuleImport {
        let clause = match link.member {
            None => ImportClause::Namespace(link.alias),
            Some(member) => ImportClause::Named(vec![NamedImport {
                // Core binds this local name. The export stays in `imported`,
                // matching the line scanner's declared-name split.
                imported: member,
                local: link.alias,
            }]),
        };
        ModuleImport {
            spec: link.spec,
            line: lines.line_of(link.name_start) as usize,
            clause,
        }
    }

    struct RequireLink {
        name_start: u32,
        spec: String,
        member: Option<String>,
    }

    fn require_link(expr: &Expr) -> Option<RequireLink> {
        let Expr::SuffixChain { base, steps, .. } = expr else {
            return None;
        };
        let Expr::Name { name, span, .. } = base.as_ref() else {
            return None;
        };
        if !name.is("require") {
            return None;
        }
        match steps.as_slice() {
            [
                Suffix::Call {
                    args, nav: false, ..
                },
            ] => Some(RequireLink {
                name_start: span.start,
                spec: rss_spec(args)?,
                member: None,
            }),
            [
                Suffix::Call {
                    args, nav: false, ..
                },
                Suffix::Field {
                    name, nav: false, ..
                },
            ] => Some(RequireLink {
                name_start: span.start,
                spec: rss_spec(args)?,
                member: Some(utf8_bytes(&name.bytes)?),
            }),
            _ => None,
        }
    }

    fn rss_spec(args: &Args) -> Option<String> {
        let Args::List(list) = args else {
            return None;
        };
        let [Expr::String { bytes, .. }] = list.exprs.as_slice() else {
            return None;
        };
        let spec = utf8_bytes(bytes)?;
        is_static_rss_spec(&spec).then_some(spec)
    }

    fn is_static_rss_spec(spec: &str) -> bool {
        if spec.ends_with(".rss") {
            return true;
        }
        // Pinned Core appends `.rss` when a relative specifier has no extension.
        // Keep the source text. Explicit `.lua`, host names, and other short
        // forms stay ordinary calls.
        let relative = spec.starts_with("./") || spec.starts_with("../");
        if !relative {
            return false;
        }
        let file = spec.rsplit('/').next().unwrap_or(spec);
        !file.is_empty() && !file.contains('.')
    }

    fn binds_require(stmt: &Stmt) -> bool {
        match stmt {
            Stmt::Local { names, .. } => names.iter().any(|local| local.name.is("require")),
            Stmt::LocalFunction { name, .. } => name.is("require"),
            Stmt::Function { name, .. } => {
                name.method.is_none() && name.segments.len() == 1 && name.segments[0].is("require")
            }
            Stmt::Assign { targets, .. } => targets.iter().any(assign_target_is_require),
            _ => false,
        }
    }

    fn assign_target_is_require(target: &AssignTarget) -> bool {
        matches!(target, AssignTarget::Name(name) if name.is("require"))
    }

    fn utf8_bytes(bytes: &[u8]) -> Option<String> {
        String::from_utf8(bytes.to_vec()).ok()
    }
}
use parity_links as imports;
#[path = "../../src/frontends/lua/lexer.rs"]
pub(super) mod lexer;
#[path = "../../src/frontends/lua/parser.rs"]
pub(super) mod parser;

use std::fs;
use std::path::{Path, PathBuf};

use vm::{ImportClause, ModuleImport, SourceError, SourcePathError, SourcePlugin};

fn owned_root(label: &str) -> PathBuf {
    namespace_case_root(&format!("lua_static_import_{label}"))
}

fn write_present(root: &Path) {
    fs::write(root.join("present.rss"), "pub fn tag() { 41 }\n").expect("present module");
}

fn write_source(root: &Path, name: &str, source: &str) -> PathBuf {
    let path = root.join(name);
    fs::write(&path, source).expect("source");
    path
}

fn static_imports(source: &str) -> Vec<ModuleImport> {
    imports::static_module_imports(source).expect("static import scan")
}

fn assert_namespace(import: &ModuleImport, spec: &str, alias: &str, line: usize) {
    assert_eq!(import.spec, spec, "spec text is not a resolved path");
    assert_eq!(import.line, line);
    match &import.clause {
        ImportClause::Namespace(name) => assert_eq!(name, alias),
        other => panic!("expected namespace clause, got {other:?}"),
    }
}

fn assert_named(import: &ModuleImport, spec: &str, imported: &str, local: &str, line: usize) {
    assert_eq!(import.spec, spec, "spec text is not a resolved path");
    assert_eq!(import.line, line);
    match &import.clause {
        ImportClause::Named(named) => {
            assert_eq!(named.len(), 1);
            assert_eq!(named[0].imported, imported);
            assert_eq!(named[0].local, local);
        }
        other => panic!("expected named clause, got {other:?}"),
    }
}

fn specs(imports: &[ModuleImport]) -> Vec<&str> {
    imports.iter().map(|import| import.spec.as_str()).collect()
}

#[test]
fn production_reanalysis_keeps_order_and_binding_identities() {
    let source = concat!(
        "\u{feff}local a = require('./first.rss')\r\n",
        "local host = require('re')\r\n",
        "local b = require(\r\n './second')\r\n",
        "do local a = 2; local ordinary = a end\r\n",
        "a.tag(); b.tag(); host.match('a', 'a')\r\n",
    );
    let first = analysis::admit_production(source).unwrap();
    let second = analysis::admit_production(source).unwrap();
    assert_eq!(first.projected(), second.projected());
    assert_eq!(first.statements_to_skip(), &[0, 1, 2]);
    assert_eq!(first.statements_to_skip(), second.statements_to_skip());
    assert_eq!(first.candidates(), second.candidates());
    assert_eq!(first.unit().uses(), second.unit().uses());
    assert_eq!(first.unit().resolution(), second.unit().resolution());
    let uses = first.unit().uses();
    assert_eq!(uses.len(), 3, "the scoped shadow is not an import use");
    for (site, candidate) in uses.iter().zip([0, 2, 1].map(|i| &first.candidates()[i])) {
        assert_eq!(site.binding, candidate.decl.binding);
    }

    let plugin = &pd_vm_compat_frontends::LuaPlugin;
    for _ in 0..2 {
        let edges = plugin
            .parse_module_imports(source, Path::new("main.lua"))
            .unwrap();
        assert_eq!(edges.len(), 2);
        assert_namespace(&edges[0], "./first.rss", "a", 1);
        assert_namespace(&edges[1], "./second", "b", 3);
    }
    plugin.parse_source(source).expect("retained suffix lowers");
}

#[test]
fn production_refusals_precede_file_io_for_a_valid_prefix() {
    let root = owned_root("refusal_matrix");
    let prefix = "local a = require('./absent.rss')\n";
    let over_budget = "do end\n".repeat(4097);
    for (label, suffix, expected) in [
        ("malformed", "local value = (\n", "expected expression"),
        (
            "unknown",
            "local b = require('unknown')\n",
            "unknown host namespace",
        ),
        (
            "duplicate",
            "local a = require('io')\n",
            "duplicate import alias",
        ),
        ("write", "a = 1\n", "unsupported import use"),
        (
            "overflow",
            over_budget.as_str(),
            "structural traversal cap exceeded",
        ),
    ] {
        let source = format!("{prefix}{suffix}");
        let path = write_source(&root, &format!("{label}.lua"), &source);
        let plugin = &pd_vm_compat_frontends::LuaPlugin;
        let first = analysis::admit_production(&source).err().expect(label);
        let second = analysis::admit_production(&source).err().expect(label);
        assert_eq!(first, second);
        let raw = plugin.parse_source(&source).unwrap_err();
        let Err(SourcePathError::Source(SourceError::Parse(discovery))) =
            plugin.parse_module_imports(&source, &path)
        else {
            panic!("{label} must refuse the entire unit");
        };
        assert_eq!(
            (raw.line, raw.span, &raw.message),
            (discovery.line, discovery.span, &discovery.message)
        );
        assert!(raw.message.contains(expected), "{label}: {}", raw.message);
        let file_error = expect_load_error(compile_production(&path), label);
        assert_eq!(parse_message(&file_error), raw.message, "{label}");
    }
}

fn compile_control_link_fixture(path: &Path) -> Result<vm::CompiledProgram, SourcePathError> {
    let options = CompileSourceFileOptions::new()
        .with_source_plugin(&super::compiler_lua_control_tests::CONTROL_LUA_PLUGIN);
    compile_source_file_with_options(path, options)
}

fn compile_production(path: &Path) -> Result<vm::CompiledProgram, SourcePathError> {
    compile_source_file_with_options(path, legacy_lua_compile_options())
}

fn expect_load_error(
    result: Result<vm::CompiledProgram, SourcePathError>,
    what: &str,
) -> SourcePathError {
    match result {
        Ok(_) => panic!("{what}: expected failure, compile succeeded"),
        Err(err) => err,
    }
}

fn parse_message(err: &SourcePathError) -> &str {
    match err {
        SourcePathError::Source(SourceError::Parse(parse)) => parse.message.as_str(),
        SourcePathError::SourceWithMap {
            error: SourceError::Parse(parse),
            ..
        } => parse.message.as_str(),
        other => panic!("expected a parse error, got {other:?}"),
    }
}

fn assert_not_found(err: &SourcePathError, what: &str) {
    match err {
        SourcePathError::Io(io) => {
            assert_eq!(
                io.kind(),
                std::io::ErrorKind::NotFound,
                "{what}: path mapping belongs to Core; the failure is the module read, got {io}"
            );
        }
        other => panic!("{what}: expected Io(NotFound), got {other:?}"),
    }
}

fn halted_stack(compiled: vm::CompiledProgram, what: &str) -> Vec<Value> {
    let mut vm = Vm::new(compiled.program);
    let status = vm
        .run()
        .unwrap_or_else(|err| panic!("{what}: vm run failed: {err}"));
    assert_eq!(status, VmStatus::Halted, "{what}");
    vm.stack().to_vec()
}

fn run_production(path: &Path, what: &str) -> Vec<Value> {
    let compiled = compile_production(path).unwrap_or_else(|err| panic!("{what}: {err:?}"));
    halted_stack(compiled, what)
}

fn parsed(source: &str) -> ast::Chunk {
    parser::parse_chunk(source.as_bytes()).expect("fixture parses")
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

fn collect_require_specs(stmts: &[ast::Stmt], out: &mut Vec<String>) {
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
            ast::Stmt::LocalFunction { func, .. } => {
                collect_require_specs(&func.body.stmts, out);
            }
            ast::Stmt::Function { body, .. } => collect_require_specs(&body.body.stmts, out),
            ast::Stmt::Do { body, .. } => collect_require_specs(&body.stmts, out),
            _ => {}
        }
    }
}

fn require_specs(source: &str) -> Vec<String> {
    let chunk = parsed(source);
    let mut specs = Vec::new();
    collect_require_specs(&chunk.body.stmts, &mut specs);
    specs
}

#[test]
fn production_runs_present_rss_and_ignores_string_require() {
    let root = owned_root("present_string_pair");
    write_present(&root);
    let source = "local m = require(\"./present.rss\")\nlocal quoted = \"require('./absent.rss')\"\nm.tag()\n";
    let main_path = write_source(&root, "main.lua", source);

    let imports = pd_vm_compat_frontends::LuaPlugin
        .parse_module_imports(source, &main_path)
        .unwrap();
    assert_eq!(specs(&imports), vec!["./present.rss"]);
    assert_namespace(&imports[0], "./present.rss", "m", 1);
    assert_eq!(
        require_specs(source),
        vec!["./present.rss"],
        "the quoted require is a string, not a call"
    );
    assert_eq!(
        run_production(&main_path, "namespace link"),
        vec![Value::Int(41)]
    );
}

#[test]
fn candidate_missing_rss_link_is_core_io_failure() {
    let root = owned_root("missing_rss");
    let source = "local m = require(\"./absent.rss\")\nm.tag()\n";
    let main_path = write_source(&root, "main.lua", source);

    let imports = static_imports(source);
    assert_eq!(specs(&imports), vec!["./absent.rss"]);
    assert_namespace(&imports[0], "./absent.rss", "m", 1);
    let err = expect_load_error(compile_production(&main_path), "missing static link");
    assert_not_found(&err, "missing static link");
}

#[test]
fn long_comment_stays_out_of_the_production_graph() {
    let source = "--[=[\nrequire(\"./absent.rss\")\n]=]\nlocal n = 41\n";
    assert!(static_imports(source).is_empty());
    assert!(
        require_specs(source).is_empty(),
        "the new parser consumes the long comment"
    );

    let root = owned_root("long_comment");
    let main_path = write_source(&root, "main.lua", &format!("{source}n\n"));
    assert_eq!(
        run_production(&main_path, "long comment"),
        vec![Value::Int(41)]
    );
}

#[test]
fn uncalled_function_require_stays_in_the_ast() {
    let source = "local function unused()\n  return require(\"./absent.rss\")\nend\nlocal m = require(\"./present.rss\")\nm.tag()\n";
    let imports = static_imports(source);
    assert_eq!(specs(&imports), vec!["./present.rss"]);
    assert_eq!(
        require_specs(source),
        vec!["./absent.rss", "./present.rss"],
        "the inner require remains an ordinary call"
    );

    let root = owned_root("uncalled");
    write_present(&root);
    let main_path = write_source(&root, "main.lua", source);
    let err = expect_load_error(compile_production(&main_path), "uncalled require");
    assert_eq!(parse_message(&err), "global require call is not an import");
}

#[test]
fn shadowed_require_is_not_a_static_link() {
    let source = "local function require(name)\n  return name\nend\nlocal value = require(\"./absent.rss\")\nlocal n = 41\n";
    assert!(specs(&static_imports(source)).is_empty());
    assert_eq!(require_specs(source), vec!["./absent.rss"]);
    match &parsed(source).body.stmts[0] {
        ast::Stmt::LocalFunction { name, .. } => assert!(name.is("require")),
        other => panic!("shadow must be a local function, got {other:?}"),
    }

    let root = owned_root("shadow");
    let main_path = write_source(&root, "main.lua", &format!("{source}value\nn\n"));
    assert_eq!(
        run_production(&main_path, "lexically bound require"),
        vec![Value::string("./absent.rss"), Value::Int(41)],
    );
}

#[test]
fn require_name_alias_is_not_a_static_link() {
    let source = "local r = require\nlocal value = r(\"./absent.rss\")\nlocal n = 41\n";
    assert!(static_imports(source).is_empty());
    assert!(
        require_specs(source).is_empty(),
        "r(...) is not a require call in the AST"
    );

    let root = owned_root("require_alias");
    let main_path = write_source(&root, "main.lua", source);
    let err = expect_load_error(compile_production(&main_path), "require alias");
    assert_eq!(parse_message(&err), "unknown local 'require'");
}

#[test]
fn assignment_require_is_not_a_static_link() {
    let source = "m.tag = require(\"./absent.rss\")\n";
    assert!(static_imports(source).is_empty());
    match &parsed(source).body.stmts[0] {
        ast::Stmt::Assign {
            targets, values, ..
        } => {
            assert!(!targets[0].has_nav());
            assert!(targets[0].span().end > targets[0].span().start);
            assert!(values.tail_multi());
            assert!(values.exprs[0].is_multi());
            assert_eq!(
                require_spec(&values.exprs[0]).as_deref(),
                Some("./absent.rss")
            );
        }
        other => panic!("ordinary assignment must stay in the AST, got {other:?}"),
    }
}

#[test]
fn bare_require_stays_a_call_and_is_not_a_static_link() {
    let source = "require(\"./absent.rss\")\nlocal m = require(\"./present.rss\")\nm.tag()\n";
    let imports = static_imports(source);
    assert_eq!(specs(&imports), vec!["./present.rss"]);
    assert_eq!(require_specs(source), vec!["./absent.rss", "./present.rss"]);
    match &parsed(source).body.stmts[0] {
        ast::Stmt::Call { call, .. } => {
            assert_eq!(require_spec(call).as_deref(), Some("./absent.rss"));
        }
        other => panic!("bare require must remain a call statement, got {other:?}"),
    }

    let root = owned_root("bare");
    write_present(&root);
    let main_path = write_source(&root, "main.lua", source);
    let err = expect_load_error(compile_production(&main_path), "bare require");
    assert_eq!(parse_message(&err), "global require call is not an import");
}

#[test]
fn static_link_keeps_multiline_require_line() {
    let source = "\nlocal m = require(\n    \"./present.rss\")\n";
    let imports = static_imports(source);
    assert_eq!(imports.len(), 1);
    assert_namespace(&imports[0], "./present.rss", "m", 2);
}

#[test]
fn static_link_reports_physical_require_lines() {
    for (eol, expected) in [
        ("\n", 2),
        ("\r", 2),
        ("\r\n", 2),
        ("\n\r", 2),
        ("\r\r", 3),
        ("\n\n", 3),
    ] {
        let source = format!("-- header{eol}local imported = require(\"./missing.rss\")");
        let imports = static_imports(&source);
        assert_eq!(imports.len(), 1, "EOL {eol:?}");
        assert_eq!(imports[0].line, expected, "EOL {eol:?}");
        assert_namespace(&imports[0], "./missing.rss", "imported", expected);
    }

    let source = "-- header\r\n# 90 \"virtual.lua\"\n\rlocal first =\rrequire(\"./one.rss\")\r\rlocal second = require(\"./two.rss\").tag";
    let imports = static_imports(source);
    assert_eq!(imports.len(), 2);
    assert_namespace(&imports[0], "./one.rss", "first", 4);
    assert_named(&imports[1], "./two.rss", "tag", "second", 6);
}

#[test]
fn static_link_keeps_named_member_clause() {
    let source = "local tag = require(\"./left.rss\").tag\n";
    let imports = static_imports(source);
    assert_eq!(imports.len(), 1);
    assert_named(&imports[0], "./left.rss", "tag", "tag", 1);
}

#[test]
fn static_link_names_the_declared_alias_not_the_export() {
    let source = "local different = require(\"./present.rss\").tag\n";
    let imports = static_imports(source);
    assert_eq!(imports.len(), 1);
    assert_named(&imports[0], "./present.rss", "tag", "different", 1);
}

#[test]
fn candidate_named_missing_member_is_core_io_failure() {
    let root = owned_root("named_missing");
    let source = "local tag = require(\"./absent.rss\").tag\n";
    let main_path = write_source(&root, "main.lua", source);
    let err = expect_load_error(
        compile_control_link_fixture(&main_path),
        "named static link",
    );
    assert_not_found(&err, "named missing module");
}

#[test]
fn named_missing_export_is_invalid_import_syntax() {
    let root = owned_root("missing_export");
    write_present(&root);
    let source = "local missing = require(\"./present.rss\").gone\n";
    let imports = static_imports(source);
    assert_named(&imports[0], "./present.rss", "gone", "missing", 1);
    let main_path = write_source(&root, "main.lua", source);
    let err = expect_load_error(compile_control_link_fixture(&main_path), "missing export");
    match err {
        SourcePathError::InvalidImportSyntax {
            line,
            message,
            path,
        } => {
            assert_eq!(line, 1);
            assert_eq!(
                message,
                "module './present.rss' has no public function 'gone'"
            );
            assert_eq!(
                path.file_name().and_then(|name| name.to_str()),
                Some("main.lua")
            );
        }
        other => panic!("expected InvalidImportSyntax from Core's export check, got {other:?}"),
    }
}

#[test]
fn named_missing_export_reports_physical_require_line() {
    let root = owned_root("missing_export_physical_line");
    write_present(&root);
    let source = "-- header\r\n\rlocal missing = require(\"./present.rss\").gone\n\r";
    let main_path = write_source(&root, "main.lua", source);
    let err = expect_load_error(compile_control_link_fixture(&main_path), "missing export");
    match err {
        SourcePathError::InvalidImportSyntax {
            line,
            message,
            path,
        } => {
            assert_eq!(line, 3);
            assert_eq!(path, main_path.canonicalize().expect("real Lua path"));
            assert_eq!(
                message,
                "module './present.rss' has no public function 'gone'"
            );
        }
        other => panic!("expected InvalidImportSyntax from Core's export check, got {other:?}"),
    }

    let imports = static_imports(source);
    assert_eq!(imports.len(), 1);
    assert_named(&imports[0], "./present.rss", "gone", "missing", 3);
}

#[test]
fn named_import_refuses_before_missing_module_read() {
    let source = "local different = require(\"./present.rss\").tag\ndifferent()\n";
    assert_named(
        &static_imports(source)[0],
        "./present.rss",
        "tag",
        "different",
        1,
    );

    let root = owned_root("alias_call");
    let main_path = write_source(&root, "main.lua", source);
    let err = expect_load_error(compile_production(&main_path), "named import profile");
    assert_eq!(
        parse_message(&err),
        "import kind is disabled by the profile"
    );
}

/// Equivalent Core consumer for `local different = require("./present.rss").tag`.
///
/// Not a Lua execution. Pinned Core `b1d6cffede77f49410bf63525f30b9a46b02dc01`
/// parses the alias in `src/compiler/parser/statements.rs:393-414` and binds
/// `NamedImport.local` in `src/compiler/source_loader/graph.rs:444-446`.
/// This test writes `alias_consumer.rss` next to `present.rss`.
#[test]
fn core_named_alias_consumer_runs_different_as_tag() {
    let root = owned_root("alias_consumer");
    write_present(&root);
    let source = "use self::present::{ tag as different };\ndifferent();\n";
    let consumer = write_source(&root, "alias_consumer.rss", source);
    assert_eq!(
        run_production(
            &consumer,
            "Core RSS consumer src/compiler/source_loader/graph.rs local binding"
        ),
        vec![Value::Int(41)]
    );
}

#[test]
fn ordinary_host_require_is_not_a_static_rss_link() {
    let source = "local runtime = require(\"runtime\")\nlocal json = require(\"json\")\n";
    assert!(
        static_imports(source).is_empty(),
        "host require stays off the file static graph"
    );
}

#[test]
fn extensionless_relative_spec_stays_written_and_runs() {
    let source = "local m = require(\"./present\")\nm.tag()\n";
    let imports = static_imports(source);
    assert_eq!(imports.len(), 1);
    assert_namespace(&imports[0], "./present", "m", 1);

    let root = owned_root("extensionless");
    write_present(&root);
    let main_path = write_source(&root, "main.lua", source);
    assert_eq!(
        run_production(&main_path, "production extensionless mapping"),
        vec![Value::Int(41)]
    );
}

#[test]
fn other_relative_extensionless_specs_keep_source_text() {
    let parent = static_imports("local m = require(\"../present\")\n");
    assert_namespace(&parent[0], "../present", "m", 1);
    let nested = static_imports("local m = require(\"./dir/present\")\n");
    assert_namespace(&nested[0], "./dir/present", "m", 1);
}

#[test]
fn short_forms_outside_the_relative_rss_rule_are_not_static_edges() {
    for source in [
        "local m = require(\"./present.lua\")\n",
        "local m = require(\"present\")\n",
        "local m = require(\"/present\")\n",
        "local m = require(\"./.present\")\n",
        "local m = require(\"./present.\")\n",
        "local m = require(\"./present.rss.lua\")\n",
    ] {
        assert!(
            static_imports(source).is_empty(),
            "not a static RSS link: {source:?}"
        );
    }
}

#[test]
fn explicit_lua_spec_is_not_a_candidate_static_edge() {
    let source = "local m = require(\"./present.lua\")\nm.tag()\n";
    assert!(static_imports(source).is_empty());

    let root = owned_root("explicit_lua");
    fs::write(root.join("present.lua"), "return 7\n").expect("lua sibling");
    let main_path = write_source(&root, "main.lua", source);
    let err = expect_load_error(compile_production(&main_path), "explicit .lua spec");
    assert_eq!(parse_message(&err), "unsupported static import spec");
}

#[test]
fn incomplete_require_is_a_parser_error_not_a_module_read() {
    let source = "local m = require(\"./absent.rss\"\n";
    match imports::static_module_imports(source) {
        Err(SourcePathError::Source(SourceError::Parse(parse))) => {
            assert!(
                !parse.message.is_empty(),
                "parser should name the syntax error"
            );
        }
        other => panic!("expected a parser error, not a module read, got {other:?}"),
    }

    let root = owned_root("incomplete");
    let main_path = write_source(&root, "main.lua", source);
    let err = expect_load_error(compile_production(&main_path), "incomplete call");
    assert_eq!(
        parse_message(&err),
        "expected ')'",
        "the unclosed call is rejected before module reads"
    );
}

#[test]
fn nested_called_require_does_not_become_a_static_link() {
    let source = "local function use_tag()\n  local m = require(\"./present.rss\")\n  return m.tag()\nend\nuse_tag()\n";
    assert!(static_imports(source).is_empty());
    assert_eq!(require_specs(source), vec!["./present.rss"]);

    let root = owned_root("nested_called");
    write_present(&root);
    let main_path = write_source(&root, "main.lua", source);
    let err = expect_load_error(compile_production(&main_path), "called nested require");
    assert_eq!(parse_message(&err), "global require call is not an import");
}

#[test]
fn nested_uncalled_require_refuses_before_missing_module_read() {
    let source =
        "local function unused()\n  local m = require(\"./absent.rss\")\n  return m.tag()\nend\n";
    assert!(static_imports(source).is_empty());
    assert_eq!(require_specs(source), vec!["./absent.rss"]);

    let root = owned_root("nested_absent");
    let main_path = write_source(&root, "main.lua", source);
    let err = expect_load_error(compile_production(&main_path), "uncalled nested require");
    assert_eq!(parse_message(&err), "global require call is not an import");
}

#[test]
fn directive_chunk_name_getter_keeps_space_and_bom_names_distinct() {
    let named = analysis::analyze("# 7 \"foo.lua\"\nreturn 1\n").expect("named directive");
    let spaced = analysis::analyze("# 1 \" foo\"\nreturn 1\n").expect("space name");
    let bom_name = analysis::analyze("# 1 \"\u{feff}foo\"\nreturn 1\n").expect("bom name");
    assert_eq!(named.chunk_name(), Some(&b"@foo.lua"[..]));
    assert_eq!(spaced.chunk_name(), Some(&b" foo"[..]));
    assert_eq!(bom_name.chunk_name(), Some(b"@\xef\xbb\xbffoo".as_slice()));
    assert_ne!(named.chunk_name(), spaced.chunk_name());
    assert_ne!(spaced.chunk_name(), bom_name.chunk_name());
}
