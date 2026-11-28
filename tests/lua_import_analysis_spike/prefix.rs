//! Prefix classification and atomic publication.
//!
//! Ordered namespace/named RSS declarations project ordered clauses. A small
//! explicit catalog proves one host namespace with no file edge. Every normal
//! statement closes the prefix permanently, and any global `require` after a
//! valid prefix refuses the whole unit.

use super::analyzer::{
    AdmittedUnit, AnalysisError, AnalyzedLuaUnit, ImportClauseProjection, ImportIssueKind, Phase,
    SPIKE_PROFILE, StaticSpec, TEST_HOST_CATALOG, UseContext, admit, analyze,
};

fn analyze_ok(source: &str) -> AnalyzedLuaUnit<'_> {
    analyze(source).unwrap_or_else(|error| panic!("analysis failed: {error:?}"))
}

fn refuse_unit(unit: AnalyzedLuaUnit<'_>) -> AnalysisError {
    match admit(unit, SPIKE_PROFILE, TEST_HOST_CATALOG) {
        Ok(_) => panic!("unit was admitted but should have been refused"),
        Err(error) => error,
    }
}

fn admitted(source: &str) -> AdmittedUnit<'_> {
    let unit = analyze_ok(source);
    match admit(unit, SPIKE_PROFILE, TEST_HOST_CATALOG) {
        Ok(admitted) => admitted,
        Err(error) => panic!("admission failed: {error:?}"),
    }
}

fn refused(source: &str) -> AnalysisError {
    refuse_unit(analyze_ok(source))
}

fn byte_position(source: &str, needle: &str) -> u32 {
    u32::try_from(source.find(needle).expect("needle")).expect("offset")
}

#[test]
fn ordered_rss_declarations_project_ordered_clauses() {
    let source = concat!(
        "local a = require(\"./a.rss\")\n",
        "local b = require(\"./b\")\n",
        "local tag = require(\"./c.rss\").tag\n",
    );
    let admitted = admitted(source);
    assert_eq!(admitted.candidates().len(), 3);
    assert_eq!(admitted.statements_to_skip(), [0, 1, 2]);
    let actual: Vec<(ImportClauseProjection, String, bool, u32, u32)> = admitted
        .projected()
        .iter()
        .map(|import| {
            (
                import.clause.clone(),
                import.spec.clone(),
                import.extensionless,
                import.stmt_index,
                import.physical_line,
            )
        })
        .collect();
    let expected = vec![
        (
            ImportClauseProjection::Namespace("a".to_string()),
            "./a.rss".to_string(),
            false,
            0,
            1,
        ),
        (
            ImportClauseProjection::Namespace("b".to_string()),
            "./b".to_string(),
            true,
            1,
            2,
        ),
        (
            ImportClauseProjection::Named {
                imported: "tag".to_string(),
                local: "tag".to_string(),
            },
            "./c.rss".to_string(),
            false,
            2,
            3,
        ),
    ];
    assert_eq!(actual, expected);
}

#[test]
fn catalog_host_namespace_has_no_file_edge() {
    let admitted = admitted("local io = require(\"io\")\n");
    assert_eq!(admitted.candidates().len(), 1);
    assert_eq!(admitted.statements_to_skip(), [0]);
    assert!(admitted.projected().is_empty());
    assert!(matches!(
        admitted.candidates()[0].role,
        super::analyzer::ImportRole::Host { ref alias, ref spec }
            if alias == "io" && spec == &StaticSpec::HostNamespace { text: "io".to_string() }
    ));
}

#[test]
fn unknown_host_namespace_is_unsupported() {
    let error = refused("local foo = require(\"foo\")\n");
    assert_eq!(error.phase, Phase::Admission);
    assert_eq!(error.kind, Some(ImportIssueKind::UnknownHost));
    assert!(error.message.contains("unknown host"));
}

#[test]
fn every_normal_statement_closes_the_prefix_identically() {
    let tails = [
        "print(1)",
        "local function f() end",
        "function f() end",
        "f = 1",
        "table.sort(t)",
        "x.b()",
        "x.b.c.d()",
    ];
    for tail in tails {
        let source =
            format!("local a = require(\"./a.rss\")\n{tail}\nlocal b = require(\"./b.rss\")\n");
        let unit = analyze_ok(&source);
        assert_eq!(
            unit.candidates().len(),
            1,
            "the prefix must stop before '{tail}': {:?}",
            unit.candidates()
        );
        assert!(unit.issues().iter().any(|issue| {
            issue.kind == ImportIssueKind::OutsidePrefix && issue.stmt_index == 2
        }));
        let error = refuse_unit(unit);
        assert_eq!(error.phase, Phase::Admission, "tail '{tail}'");
        assert_eq!(
            error.kind,
            Some(ImportIssueKind::OutsidePrefix),
            "tail '{tail}'"
        );
        let second = source
            .find("require(\"./b.rss\")")
            .expect("second require position") as u32;
        assert_eq!(error.span.start, second, "tail '{tail}'");
    }
}

#[test]
fn nested_global_require_after_a_valid_prefix_refuses_atomically() {
    let source = concat!(
        "local a = require(\"./a.rss\")\n",
        "function f()\n",
        "    return require(\"./b.rss\")\n",
        "end\n",
    );
    let unit = analyze_ok(source);
    assert_eq!(unit.candidates().len(), 1);
    let error = refuse_unit(unit);
    assert_eq!(error.phase, Phase::Admission);
    assert_eq!(error.kind, Some(ImportIssueKind::GlobalRequireCall));
    assert_eq!(
        error.span.start,
        source.find("require(\"./b.rss\")").unwrap() as u32
    );
}

#[test]
fn ordinary_global_require_after_a_valid_prefix_refuses_atomically() {
    let source = concat!("local a = require(\"./a.rss\")\n", "require(\"./b.rss\")\n",);
    let unit = analyze_ok(source);
    assert_eq!(unit.candidates().len(), 1);
    let error = refuse_unit(unit);
    assert_eq!(error.phase, Phase::Admission);
    assert_eq!(error.kind, Some(ImportIssueKind::GlobalRequireCall));
    assert_eq!(
        error.span.start,
        source.find("require(\"./b.rss\")").unwrap() as u32
    );
}

#[test]
fn declaration_refusal_matrix_is_atomic() {
    let cases: &[(&str, ImportIssueKind)] = &[
        (
            "local m = require(\"./m.lua\")\n",
            ImportIssueKind::UnsupportedSpec,
        ),
        (
            "local m = require(\"./m.txt\")\n",
            ImportIssueKind::UnsupportedSpec,
        ),
        (
            "local m = require(\"/m\")\n",
            ImportIssueKind::UnsupportedSpec,
        ),
        (
            "local m = require(spec)\n",
            ImportIssueKind::UnsupportedShape,
        ),
        (
            "local m = require \"./m.rss\"\n",
            ImportIssueKind::UnsupportedShape,
        ),
        (
            "local m = require(\"./m.rss\", 1)\n",
            ImportIssueKind::UnsupportedShape,
        ),
        (
            "local m = require(\"./m.rss\").tag()\n",
            ImportIssueKind::UnsupportedShape,
        ),
        (
            "local m = require(\"io\").write\n",
            ImportIssueKind::NamedHost,
        ),
        (
            "local m = require(\"lua_internal\")\n",
            ImportIssueKind::ReservedSpec,
        ),
        (
            "local _G = require(\"./m.rss\")\n",
            ImportIssueKind::ReservedAlias,
        ),
        (
            "local 猫 = require(\"./m.rss\")\n",
            ImportIssueKind::NonAsciiAlias,
        ),
        (
            "local m = require(\"./m.rss\").猫\n",
            ImportIssueKind::NonAsciiMember,
        ),
        (
            "local m = require(\"./m.rss\")\nlocal m = require(\"./n.rss\")\n",
            ImportIssueKind::DuplicateAlias,
        ),
        ("require(\"./m.rss\")\n", ImportIssueKind::GlobalRequireCall),
        (
            "do local m = require(\"./m.rss\") end\n",
            ImportIssueKind::GlobalRequireCall,
        ),
    ];
    for (source, kind) in cases {
        let error = refused(source);
        assert_eq!(error.phase, Phase::Admission, "source {source:?}");
        assert_eq!(error.kind, Some(kind.clone()), "source {source:?}");
    }
}

#[test]
fn lexically_bound_require_is_a_negative_control() {
    let source = concat!(
        "local m = require(\"io\")\n",
        "local require = function(path) return path end\n",
        "require(\"./x.rss\")\n",
    );
    let admitted = admitted(source);
    assert_eq!(admitted.candidates().len(), 1);
    assert_eq!(admitted.statements_to_skip(), [0]);
    assert!(admitted.projected().is_empty());
}

#[test]
fn classified_statement_still_walks_import_argument_uses() {
    let source = concat!("local a = require(\"./m.rss\")\n", "local b = require(a)\n",);
    let unit = analyze_ok(source);
    assert_eq!(unit.candidates().len(), 1);
    assert_eq!(
        unit.uses().len(),
        1,
        "the classified statement must not hide its argument use"
    );
    assert_eq!(unit.uses()[0].stmt_index, 1);
    assert_eq!(unit.uses()[0].context, UseContext::Value);
    assert_eq!(
        unit.uses()[0].span.start,
        byte_position(source, "require(a)") + "require(".len() as u32
    );
    assert!(
        unit.issues()
            .iter()
            .all(|issue| issue.kind != ImportIssueKind::GlobalRequireCall),
        "the classified call must suppress only its own duplicate diagnostic"
    );
    let error = refuse_unit(unit);
    assert_eq!(error.phase, Phase::Admission);
    assert_eq!(error.kind, Some(ImportIssueKind::UnsupportedShape));
    assert_eq!(error.span.start, byte_position(source, "require(a)"));
}

#[test]
fn nested_global_require_inside_a_classified_statement_is_not_suppressed() {
    let source = concat!(
        "local a = require(\"./m.rss\")\n",
        "local b = require(require(a))\n",
    );
    let unit = analyze_ok(source);
    let global: Vec<_> = unit
        .issues()
        .iter()
        .filter(|issue| issue.kind == ImportIssueKind::GlobalRequireCall)
        .collect();
    assert_eq!(
        global.len(),
        1,
        "the nested call is a distinct ordinary global require"
    );
    let inner = byte_position(source, "require(a)");
    assert_eq!(global[0].span.start, inner);
    assert_eq!(unit.uses().len(), 1);
    assert_eq!(unit.uses()[0].span.start, inner + "require(".len() as u32);
    assert_eq!(unit.uses()[0].context, UseContext::Value);
    assert!(unit.issues().iter().any(|issue| {
        issue.kind == ImportIssueKind::UnsupportedShape
            && issue.span.start == byte_position(source, "require(require")
    }));
    let error = refuse_unit(unit);
    assert_eq!(error.phase, Phase::Admission);
    assert_eq!(error.kind, Some(ImportIssueKind::UnsupportedShape));
    assert_eq!(error.span.start, byte_position(source, "require(require"));
}

#[test]
fn failed_admission_produces_no_projection_api_value() {
    let source = concat!(
        "local a = require(\"./a.rss\")\n",
        "require(\"./b.rss\")\n",
        "local b = require(\"./c.rss\")\n",
    );
    let unit = analyze_ok(source);
    assert_eq!(unit.candidates().len(), 1);
    assert_eq!(unit.issues().len(), 2);
    assert!(
        unit.issues()
            .iter()
            .any(|issue| issue.kind == ImportIssueKind::GlobalRequireCall)
    );
    assert!(
        unit.issues()
            .iter()
            .any(|issue| issue.kind == ImportIssueKind::OutsidePrefix)
    );
    assert_eq!(unit.uses().len(), 0);
    let result = admit(unit, SPIKE_PROFILE, TEST_HOST_CATALOG);
    assert!(
        result.is_err(),
        "the refused unit must not become an AdmittedUnit"
    );
    let error = result.err().expect("admission refusal");
    assert_eq!(error.phase, Phase::Admission);
    assert_eq!(error.kind, Some(ImportIssueKind::GlobalRequireCall));
}

#[test]
fn ordinary_nested_and_unsupported_requires_expose_no_projection() {
    let sources = [
        concat!("local a = require(\"./a.rss\")\n", "require(\"./b.rss\")\n",),
        concat!(
            "local a = require(\"./a.rss\")\n",
            "function f() return require(\"./b.rss\") end\n",
        ),
        concat!("local a = require(\"./a.rss\")\n", "local b = require(a)\n",),
    ];
    for source in sources {
        let unit = analyze_ok(source);
        assert_eq!(unit.candidates().len(), 1, "source {source:?}");
        let result = admit(unit, SPIKE_PROFILE, TEST_HOST_CATALOG);
        assert!(result.is_err(), "source {source:?}");
        assert_eq!(
            result.err().expect("refusal").phase,
            Phase::Admission,
            "source {source:?}"
        );
    }
}
