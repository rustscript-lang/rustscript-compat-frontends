//! Binding and use admission by resolver identity.
//!
//! A named import permits only `alias(...)`. A namespace import permits only
//! `alias.member(...)`. Every other use is refused before any builtin fallback.
//! Declaration IDs never fall back by spelling: shadowing locals, local
//! functions and parameters have distinct resolver bindings.

use super::analyzer::{
    AdmittedUnit, AnalysisError, AnalyzedLuaUnit, ImportIssueKind, Phase, SPIKE_PROFILE,
    TEST_HOST_CATALOG, UseContext, admit, analyze,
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

fn python_style_find(source: &str, needle: &str) -> u32 {
    u32::try_from(source.find(needle).expect("needle")).expect("offset")
}

#[test]
fn named_import_permits_only_direct_alias_call() {
    let source = concat!(
        "local match = require(\"./re.rss\").match\n",
        "match(\"x\")\n",
    );
    let unit = analyze_ok(source);
    assert_eq!(unit.uses().len(), 1);
    assert_eq!(unit.uses()[0].stmt_index, 1);
    assert_eq!(unit.uses()[0].context, UseContext::DirectCall);
    let admitted = match admit(unit, SPIKE_PROFILE, TEST_HOST_CATALOG) {
        Ok(admitted) => admitted,
        Err(error) => panic!("admission failed: {error:?}"),
    };
    assert_eq!(admitted.projected().len(), 1);
    assert_eq!(
        &admitted.projected()[0].clause,
        &super::analyzer::ImportClauseProjection::Named {
            imported: "match".to_string(),
            local: "match".to_string(),
        }
    );
}

#[test]
fn namespace_import_permits_member_call() {
    let source = concat!("local m = require(\"./m.rss\")\n", "m.run(\"x\")\n");
    let admitted = admitted(source);
    assert_eq!(admitted.projected().len(), 1);
}

#[test]
fn named_alias_member_call_is_refused() {
    let source = concat!("local re = require(\"./re.rss\").re\n", "re.match(\"x\")\n",);
    let error = refused(source);
    assert_eq!(error.phase, Phase::Admission);
    assert_eq!(
        error.kind,
        Some(ImportIssueKind::ImportUse(UseContext::MemberCall))
    );
    assert_eq!(error.span.start, python_style_find(source, "re.match"));
}

#[test]
fn namespace_alias_direct_call_is_refused() {
    let source = concat!("local m = require(\"./m.rss\")\n", "m(\"x\")\n");
    let error = refused(source);
    assert_eq!(error.phase, Phase::Admission);
    assert_eq!(
        error.kind,
        Some(ImportIssueKind::ImportUse(UseContext::DirectCall))
    );
    assert_eq!(error.span.start, source.rfind('m').unwrap() as u32);
}

#[test]
fn alias_value_uses_are_refused() {
    let uses = [
        "return m\n",
        "local x = m\n",
        "print(m)\n",
        "local t = { m }\n",
    ];
    for tail in uses {
        let source = format!("local m = require(\"./m.rss\")\n{tail}");
        let error = refused(&source);
        assert_eq!(
            error.kind,
            Some(ImportIssueKind::ImportUse(UseContext::Value)),
            "use '{tail}'"
        );
        assert_eq!(
            error.span.start,
            source.rfind('m').unwrap() as u32,
            "use '{tail}'"
        );
    }
}

#[test]
fn alias_assignment_targets_are_refused() {
    let cases = [
        ("m = other\n", UseContext::AssignTarget),
        ("m += 1\n", UseContext::AssignTarget),
        ("m.x = 1\n", UseContext::Receiver),
        ("m[1] = 2\n", UseContext::Receiver),
        ("m.x += 1\n", UseContext::Receiver),
    ];
    for (tail, context) in cases {
        let source = format!("local m = require(\"./m.rss\")\n{tail}");
        let error = refused(&source);
        assert_eq!(
            error.kind,
            Some(ImportIssueKind::ImportUse(context)),
            "target '{tail}'"
        );
        assert_eq!(
            error.span.start,
            python_style_find(&source, "\nm") + 1,
            "target '{tail}'"
        );
    }
}

#[test]
fn alias_index_method_and_receiver_uses_are_refused() {
    let cases = [
        ("local x = m.f\n", UseContext::IndexUse, "= m.f", 2),
        ("local x = m[1]\n", UseContext::IndexUse, "= m[1]", 2),
        ("m:run()\n", UseContext::MethodCall, "\nm:run", 1),
    ];
    for (tail, context, needle, offset) in cases {
        let source = format!("local m = require(\"./m.rss\")\n{tail}");
        let error = refused(&source);
        assert_eq!(
            error.kind,
            Some(ImportIssueKind::ImportUse(context)),
            "use '{tail}'"
        );
        assert_eq!(
            error.span.start,
            python_style_find(&source, needle) + offset,
            "use '{tail}'"
        );
    }
}

#[test]
fn captures_and_function_targets_are_refused() {
    let cases = [
        (
            "local function f()\n    return m\nend\n",
            ImportIssueKind::Capture,
            "return m",
            7,
        ),
        (
            "local f = function() return m end\n",
            ImportIssueKind::Capture,
            "return m",
            7,
        ),
        (
            "function m.f() end\n",
            ImportIssueKind::ImportUse(UseContext::FunctionTarget),
            "m.f",
            0,
        ),
        (
            "function m:f() end\n",
            ImportIssueKind::ImportUse(UseContext::FunctionTarget),
            "m:f",
            0,
        ),
    ];
    for (tail, kind, needle, offset) in cases {
        let source = format!("local m = require(\"./m.rss\")\n{tail}");
        let error = refused(&source);
        assert_eq!(error.kind, Some(kind), "tail '{tail}'");
        assert_eq!(
            error.span.start,
            python_style_find(&source, needle) + offset,
            "tail '{tail}'"
        );
    }
}

#[test]
fn later_shadowing_does_not_fall_back_by_spelling() {
    let source = concat!("local m = require(\"./m.rss\")\n", "local m = 2\n", "m()\n",);
    let unit = analyze_ok(source);
    let declaration = &unit.candidates()[0];
    let declared_binding = declaration.decl.binding;
    let super::ast::Stmt::Local { names, .. } = &unit.chunk().body.stmts[1] else {
        panic!("expected shadowing local");
    };
    let shadow_span = names[0].name.span;
    let shadow_binding = unit
        .resolution()
        .bindings
        .iter()
        .position(|binding| binding.span == shadow_span)
        .expect("shadow binding");
    assert_ne!(shadow_binding, declared_binding);
    assert!(unit.import_role(shadow_binding).is_none());
    let call_use = unit
        .resolution()
        .uses
        .iter()
        .find(|use_site| use_site.span.start == python_style_find(source, "\nm()") + 1)
        .expect("call use");
    assert_eq!(call_use.binding, Some(shadow_binding));
    assert!(
        unit.uses()
            .iter()
            .all(|use_site| use_site.span != call_use.span)
    );
    assert!(admit(unit, SPIKE_PROFILE, TEST_HOST_CATALOG).is_ok());
}

#[test]
fn parameter_and_nested_block_shadows_keep_ordinary_slots() {
    let parameter = concat!(
        "local m = require(\"./m.rss\")\n",
        "local function f(m)\n",
        "    return m(\"x\")\n",
        "end\n",
    );
    assert!(admit(analyze_ok(parameter), SPIKE_PROFILE, TEST_HOST_CATALOG).is_ok());

    let nested = concat!(
        "local m = require(\"./m.rss\")\n",
        "do\n",
        "    local m = 1\n",
        "    m()\n",
        "end\n",
    );
    let unit = analyze_ok(nested);
    let declaration = &unit.candidates()[0];
    let inner_span = {
        let super::ast::Stmt::Do { body, .. } = &unit.chunk().body.stmts[1] else {
            panic!("expected do block");
        };
        let super::ast::Stmt::Local { names, .. } = &body.stmts[0] else {
            panic!("expected inner local");
        };
        names[0].name.span
    };
    let inner_binding = unit
        .resolution()
        .bindings
        .iter()
        .position(|binding| binding.span == inner_span)
        .expect("inner binding");
    assert_ne!(inner_binding, declaration.decl.binding);
    assert!(admit(unit, SPIKE_PROFILE, TEST_HOST_CATALOG).is_ok());
}

#[test]
fn local_function_shadow_keeps_ordinary_slot() {
    let source = concat!(
        "local m = require(\"./m.rss\")\n",
        "local function m() end\n",
        "m()\n",
    );
    let unit = analyze_ok(source);
    let declared_binding = unit.candidates()[0].decl.binding;
    let super::ast::Stmt::LocalFunction { name, .. } = &unit.chunk().body.stmts[1] else {
        panic!("expected local function");
    };
    let function_binding = unit
        .resolution()
        .bindings
        .iter()
        .position(|binding| binding.span == name.span)
        .expect("function binding");
    assert_ne!(function_binding, declared_binding);
    assert!(unit.import_role(function_binding).is_none());
    assert!(admit(unit, SPIKE_PROFILE, TEST_HOST_CATALOG).is_ok());
}

#[test]
fn structural_walk_covers_nested_parenthesized_and_suffix_requires() {
    let cases: &[(&str, &str, u32)] = &[
        ("print(require(m))\n", "require(m)", "require(".len() as u32),
        (
            "print((require)(m))\n",
            "(require)(m)",
            "(require)(".len() as u32,
        ),
        (
            "print(require(m).field())\n",
            "require(m)",
            "require(".len() as u32,
        ),
        (
            "print(require(m):run())\n",
            "require(m)",
            "require(".len() as u32,
        ),
    ];
    for (tail, call_needle, argument_offset) in cases {
        let source = format!("local m = require(\"./m.rss\")\n{tail}");
        let unit = analyze_ok(&source);
        let call_start = python_style_find(&source, call_needle);
        assert_eq!(unit.uses().len(), 1, "use inside '{tail}' must be recorded");
        assert_eq!(unit.uses()[0].context, UseContext::Value);
        assert_eq!(unit.uses()[0].span.start, call_start + argument_offset);
        let globals: Vec<_> = unit
            .issues()
            .iter()
            .filter(|issue| issue.kind == ImportIssueKind::GlobalRequireCall)
            .collect();
        assert_eq!(globals.len(), 1, "one global require in '{tail}'");
        assert_eq!(globals[0].span.start, call_start);
        let error = refuse_unit(unit);
        assert_eq!(
            error.kind,
            Some(ImportIssueKind::GlobalRequireCall),
            "tail '{tail}'"
        );
        assert_eq!(error.span.start, call_start, "tail '{tail}'");
    }
}

#[test]
fn classified_argument_walks_import_suffix_and_member_chains() {
    let cases = [
        ("local b = require(m.run())\n", UseContext::MemberCall),
        ("local b = require(m.field)\n", UseContext::IndexUse),
    ];
    for (tail, context) in cases {
        let source = format!("local m = require(\"./m.rss\")\n{tail}");
        let unit = analyze_ok(&source);
        assert_eq!(unit.uses().len(), 1, "chain in '{tail}'");
        assert_eq!(unit.uses()[0].context, context, "chain in '{tail}'");
        assert_eq!(
            unit.uses()[0].span.start,
            python_style_find(&source, "require(m.") + "require(".len() as u32,
            "chain in '{tail}'"
        );
        assert!(
            unit.issues()
                .iter()
                .all(|issue| issue.kind != ImportIssueKind::GlobalRequireCall)
        );
        let error = refuse_unit(unit);
        assert_eq!(error.phase, Phase::Admission);
        assert_eq!(
            error.kind,
            Some(ImportIssueKind::UnsupportedShape),
            "chain in '{tail}'"
        );
    }
}
