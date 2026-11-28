//! Locations, retention, physical lines and failure precedence.
//!
//! The analyzer keeps exact half-open byte slices for the statement,
//! declaration name, global `require` callee, decoded literal, the call
//! through its real closing `)`, and an optional member. Physical lines count
//! CR, LF, CRLF and LFCR once each, independent of line directives.

use super::analyzer::{
    AnalysisError, AnalyzedLuaUnit, ImportIssueKind, MAX_SOURCE_BYTES, MAX_TRAVERSAL, Phase,
    SPIKE_PROFILE, TEST_HOST_CATALOG, admit, analyze,
};
use super::ast::Stmt;
use super::lexer::Tok;

fn analyze_ok(source: &str) -> AnalyzedLuaUnit<'_> {
    analyze(source).unwrap_or_else(|error| panic!("analysis failed: {error:?}"))
}

fn refused(source: &str) -> AnalysisError {
    let unit = analyze_ok(source);
    match admit(unit, SPIKE_PROFILE, TEST_HOST_CATALOG) {
        Ok(_) => panic!("unit was admitted but should have been refused"),
        Err(error) => error,
    }
}

fn byte_position(source: &str, needle: &str) -> u32 {
    u32::try_from(source.find(needle).expect("needle")).expect("offset")
}

#[test]
fn exact_import_spans_and_decoded_literal() {
    let source = r#"local tag = require("./m\x2erss").tag"#;
    let unit = analyze_ok(source);
    assert_eq!(unit.candidates().len(), 1);
    let decl = &unit.candidates()[0].decl;
    assert_eq!(unit.slice(decl.stmt_span), source);
    assert_eq!(unit.slice(decl.name_span), "tag");
    assert_eq!(unit.slice(decl.require_span), "require");
    assert_eq!(unit.slice(decl.call_span), r#"require("./m\x2erss")"#);
    assert_eq!(unit.slice(decl.spec_span), r#""./m\x2erss""#);
    assert_eq!(decl.spec.text(), "./m.rss");
    assert_eq!(unit.slice(decl.member_span.expect("member")), "tag");
    assert_eq!(
        source.as_bytes()[usize::try_from(decl.call_span.end).unwrap() - 1],
        b')'
    );

    let namespace = r#"local m = require("./m.rss")"#;
    let unit = analyze_ok(namespace);
    let decl = &unit.candidates()[0].decl;
    assert_eq!(unit.slice(decl.stmt_span), namespace);
    assert_eq!(decl.stmt_span.end, decl.call_span.end);
    assert_eq!(unit.slice(decl.call_span), r#"require("./m.rss")"#);
    assert_eq!(
        namespace.as_bytes()[usize::try_from(decl.call_span.end).unwrap() - 1],
        b')'
    );
    assert!(decl.member_span.is_none());
}

#[test]
fn call_endpoint_uses_the_consumed_closing_token_and_args_list_span_stays() {
    let source = r#"local m = require("./m.rss")"#;
    let unit = analyze_ok(source);
    let decl = &unit.candidates()[0].decl;
    let Stmt::Local { values, .. } = &unit.chunk().body.stmts[0] else {
        panic!("expected local");
    };
    let super::ast::Expr::SuffixChain { steps, .. } = &values.exprs[0] else {
        panic!("expected suffix chain");
    };
    let super::ast::Suffix::Call { span, args, .. } = &steps[0] else {
        panic!("expected call");
    };
    let super::ast::Args::List(list) = args else {
        panic!("expected list arguments");
    };
    assert_eq!(list.span.end, decl.spec_span.end);
    assert_eq!(span.end, decl.spec_span.end + 1);
    assert_eq!(span.end, decl.call_span.end);
    assert_eq!(decl.stmt_span.end, decl.call_span.end);
}

#[test]
fn semicolon_same_line_statement_is_an_ast_statement() {
    let source = r#"local a = require("./a.rss"); print(9)"#;
    let unit = analyze_ok(source);
    assert_eq!(unit.chunk().body.stmts.len(), 2);
    assert!(matches!(unit.chunk().body.stmts[1], Stmt::Call { .. }));
    assert_eq!(unit.retained()[0].index, 0);
    assert_eq!(unit.retained()[1].index, 1);
    let decl = &unit.candidates()[0].decl;
    assert_eq!(
        unit.slice(decl.stmt_span),
        r#"local a = require("./a.rss")"#
    );
    assert_eq!(
        source.as_bytes()[usize::try_from(decl.stmt_span.end).unwrap()],
        b';'
    );
    assert_eq!(unit.slice(unit.retained()[1].span), "print(9)");
    assert!(admit(unit, SPIKE_PROFILE, TEST_HOST_CATALOG).is_ok());
}

#[test]
fn line_directive_changes_logical_line_only() {
    let source = "# 40\rprint(9)\n";
    let unit = analyze_ok(source);
    assert_eq!(unit.chunk().body.stmts.len(), 1);
    assert_eq!(unit.retained()[0].physical_line, 2);
    assert_eq!(unit.slice(unit.retained()[0].span), "print(9)");
    let print = unit
        .tokens()
        .iter()
        .find(|token| token.kind == Tok::Name && token.text == b"print")
        .expect("print token");
    assert_eq!(print.line, 40);

    let source = "# 40\nlocal a = require(\"./a.rss\")\nlocal b = require(\"./b.rss\")\n";
    let unit = analyze_ok(source);
    assert_eq!(unit.candidates()[0].decl.physical_line, 2);
    assert_eq!(unit.candidates()[1].decl.physical_line, 3);
}

#[test]
fn physical_map_counts_each_newline_sequence_once() {
    let separators = [
        ("\r\n", 2_u32),
        ("\n\r", 2_u32),
        ("\n", 2_u32),
        ("\r", 2_u32),
    ];
    for (separator, second_line) in separators {
        let source = format!(
            "-- c{separator}local a = require(\"./a.rss\"){separator}local b = require(\"./b.rss\")"
        );
        let unit = analyze_ok(&source);
        assert_eq!(
            unit.candidates()[0].decl.physical_line,
            second_line,
            "separator {:?}",
            separator
        );
        assert_eq!(
            unit.candidates()[1].decl.physical_line,
            second_line + 1,
            "separator {:?}",
            separator
        );
    }

    let source = "local a = require(\"./a.rss\")\r\rlocal b = require(\"./b.rss\")";
    let unit = analyze_ok(source);
    assert_eq!(unit.candidates()[1].decl.physical_line, 3);
}

#[test]
fn bom_and_shebang_keep_original_offsets_and_physical_line() {
    let source = "\u{feff}#!/usr/bin/env lua\r\nlocal m = require(\"./m.rss\")\r\n";
    let unit = analyze_ok(source);
    assert!(unit.has_bom());
    let decl = &unit.candidates()[0].decl;
    assert_eq!(decl.physical_line, 2);
    assert_eq!(decl.stmt_span.start, byte_position(source, "local"));
    assert_eq!(unit.slice(decl.spec_span), r#""./m.rss""#);
    assert!(admit(unit, SPIKE_PROFILE, TEST_HOST_CATALOG).is_ok());
}

#[test]
fn long_comments_are_trivia_and_never_candidates() {
    let source = concat!(
        "--[==[ ignore\r\n",
        "require(\"./fake.rss\")\r\n",
        "]==]\r\n",
        "local m = require(\"./m.rss\")\n",
    );
    let unit = analyze_ok(source);
    assert_eq!(unit.candidates().len(), 1);
    assert_eq!(unit.candidates()[0].decl.physical_line, 4);
    assert!(unit.issues().is_empty());
    assert!(admit(unit, SPIKE_PROFILE, TEST_HOST_CATALOG).is_ok());
}

#[test]
fn utf8_offsets_are_byte_offsets() {
    let source = "-- 猫\nlocal m = require(\"./m.rss\")\n";
    let unit = analyze_ok(source);
    let decl = &unit.candidates()[0].decl;
    assert_eq!(decl.stmt_span.start, byte_position(source, "local"));
    assert_eq!(decl.physical_line, 2);
    assert_eq!(unit.slice(decl.name_span), "m");
    assert_eq!(unit.physical().line_of(byte_position(source, "猫")), 1);
}

#[test]
fn non_ascii_alias_is_refused() {
    let source = "local 猫 = require(\"./m.rss\")\n";
    let error = refused(source);
    assert_eq!(error.phase, Phase::Admission);
    assert_eq!(error.kind, Some(ImportIssueKind::NonAsciiAlias));
}

#[test]
fn syntax_failure_after_a_valid_looking_candidate_is_reported_first() {
    let source = "local a = require(\"./a.rss\")\nlocal = 1\n";
    let error = analyze(source).err().expect("parse failure");
    assert_eq!(error.phase, Phase::Parse);
    assert!(error.span.start > byte_position(source, "require"));
    assert_eq!(error.physical_line, 2);
}

#[test]
fn resolver_failure_after_a_valid_looking_candidate_is_reported_first() {
    let source = "local a = require(\"./a.rss\")\nconst x = 1\nx = 2\n";
    let error = analyze(source).err().expect("resolve failure");
    assert_eq!(error.phase, Phase::Resolve);
    assert_eq!(error.span.start, byte_position(source, "x = 2"));
    assert_eq!(error.physical_line, 3);
}

#[test]
fn resolver_limit_after_a_valid_looking_candidate_is_reported_first() {
    let mut source = String::from("local a = require(\"./a.rss\")\n");
    for index in 0..201 {
        source.push_str(&format!("local v{index} = {index}\n"));
    }
    let error = analyze(&source).err().expect("resolver limit");
    assert_eq!(error.phase, Phase::ResolveLimit);
    assert!(error.span.start > byte_position(&source, "require"));
    assert!(error.physical_line >= 2);
}

#[test]
fn resolver_errors_are_ordered_by_offset_not_vector_order() {
    let source = "goto L\n::M::\n::M::\nlocal x = 1\n::L::\nprint(1)\n";
    let error = analyze(source).err().expect("resolver errors");
    assert_eq!(error.phase, Phase::Resolve);
    assert_eq!(error.span.start, byte_position(source, "goto"));
}

#[test]
fn source_byte_cap_fails_before_lexing() {
    let source = format!("--{}\n", "x".repeat(MAX_SOURCE_BYTES));
    assert!(source.len() > MAX_SOURCE_BYTES);
    let error = analyze(&source).err().expect("source cap");
    assert_eq!(error.phase, Phase::SourceLimit);
}

#[test]
fn source_byte_cap_precedes_lexing_errors_and_keeps_line_one() {
    let source = format!("local s = \"{}\n", "x".repeat(MAX_SOURCE_BYTES));
    assert!(source.len() > MAX_SOURCE_BYTES);
    let error = analyze(&source).err().expect("source cap");
    assert_eq!(error.phase, Phase::SourceLimit);
    assert_eq!(error.physical_line, 1);
    assert_eq!(error.span.start, 0);
    assert_eq!(error.span.end, u32::try_from(source.len()).unwrap());
}

#[test]
fn traversal_cap_bounds_the_single_walk() {
    assert_eq!(MAX_TRAVERSAL, 4096);
    let mut source = String::new();
    for _ in 0..2000 {
        source.push_str("x = x + 1\n");
    }
    assert!(source.len() < MAX_SOURCE_BYTES);
    let error = analyze(&source).err().expect("traversal cap");
    assert_eq!(error.phase, Phase::TraversalLimit);
    assert!(error.span.start < u32::try_from(source.len()).unwrap());
}

#[test]
fn suffix_spine_hits_the_traversal_cap_before_admission() {
    let mut tail = String::from("t");
    for _ in 0..=MAX_TRAVERSAL {
        tail.push_str(".a");
    }
    tail.push_str("()\n");
    let source = format!("local m = require(\"./m.rss\")\n{tail}");
    assert!(source.len() < MAX_SOURCE_BYTES);
    let error = analyze(&source).err().expect("suffix traversal cap");
    assert_eq!(error.phase, Phase::TraversalLimit);
    assert!(error.span.start < u32::try_from(source.len()).unwrap());
}

#[test]
fn traversal_budget_boundary_admits_exactly_4096_and_refuses_4101() {
    // Coarse over-cap companion to the exact 4,096/4,097 work-count proof in
    // `traversal`. The inclusive cap is 4,096; 4,101 must of course refuse.
    // One chunk, its top-level block, one leading empty statement, the import
    // statement (nine charged nodes), one four-node `local z = 1` statement
    // and five charged nodes per `x = 1` assignment.
    // 1 + 1 + 1 + 9 + 4 + 5 * 816 == 4_096, the exact inclusive cap.
    let build = |assignments: usize| {
        let mut source = String::from(";\nlocal m = require(\"./m.rss\")\nlocal z = 1\n");
        for _ in 0..assignments {
            source.push_str("x = 1\n");
        }
        source
    };
    let at_cap = build(816);
    assert!(at_cap.len() < MAX_SOURCE_BYTES);
    assert!(
        analyze(&at_cap).is_ok(),
        "a walk charging exactly 4,096 nodes must stay admitted"
    );
    let over_cap = build(817);
    let error = analyze(&over_cap)
        .err()
        .expect("the next charge must refuse before admission");
    assert_eq!(error.phase, Phase::TraversalLimit);
    assert!(error.span.start < u32::try_from(over_cap.len()).unwrap());
}
