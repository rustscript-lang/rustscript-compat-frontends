//! Structural traversal budget termination.
//!
//! Every charge in the walk is fallible, and the first refused charge ends the
//! whole walk. These regressions drive the bound through wide declaration,
//! parameter, target and suffix loops and through a deeply parenthesized
//! `require` callee. The test-private evidence counts attempts, inspections
//! and the exact charged spans; nothing is inspected after a refusal.

use super::analyzer::{
    AnalysisError, ImportIssueKind, MAX_SOURCE_BYTES, MAX_TRAVERSAL, Phase, TraversalEvidence,
    analyze_with_traversal_evidence,
};

fn start_of(source: &str, needle: &str) -> u32 {
    u32::try_from(source.find(needle).expect("needle")).expect("offset")
}

fn refused_evidence(source: &str) -> (AnalysisError, TraversalEvidence) {
    let (result, evidence) = analyze_with_traversal_evidence(source);
    let error = match result {
        Ok(_) => panic!("analysis succeeded but the traversal cap was expected"),
        Err(error) => error,
    };
    (error, evidence)
}

fn assert_budget_stop(evidence: &TraversalEvidence) {
    let stats = evidence.stats;
    assert_eq!(stats.inspected, MAX_TRAVERSAL);
    assert_eq!(stats.refused, 1);
    assert_eq!(stats.attempts, MAX_TRAVERSAL + 1);
    assert_eq!(
        stats.attempts,
        stats.inspected + stats.refused,
        "the walk must stop at its first refused charge"
    );
    assert_eq!(
        evidence.charged_spans.len(),
        usize::try_from(MAX_TRAVERSAL).expect("cap fits usize")
    );
    for span in &evidence.callee_spans {
        assert!(
            evidence.charged_spans.contains(span),
            "callee span {span:?} was inspected without a paid charge"
        );
    }
}

fn filler(assignments: usize) -> String {
    let mut source = String::new();
    for _ in 0..assignments {
        source.push_str("x = 1\n");
    }
    source
}

#[test]
fn dotted_function_declaration_with_5000_segments_stops_at_first_overflow() {
    let mut source = String::from("function f");
    for _ in 0..5_000 {
        source.push_str(".s");
    }
    source.push_str("(p0, p1) end\n");
    assert!(source.len() < MAX_SOURCE_BYTES);
    let (error, evidence) = refused_evidence(&source);
    assert_eq!(error.phase, Phase::TraversalLimit);
    assert_budget_stop(&evidence);
    let params = start_of(&source, "(p0");
    assert!(
        error.span.end <= params,
        "the refused charge must sit inside the dotted name"
    );
    for param in ["p0", "p1"] {
        let start = start_of(&source, param);
        assert!(
            evidence
                .charged_spans
                .iter()
                .all(|span| span.start != start),
            "parameter '{param}' was charged after the name overflow"
        );
    }
}

#[test]
fn wide_local_declaration_names_stop_at_first_overflow() {
    // Root chunk/block plus 818 five-charge assignments pay 4,092 nodes. The
    // declaration statement pays 4,093, then `a0`, `a1` and `a2` reach the
    // inclusive 4,096 cap; `a3` is the first refused charge.
    let mut source = filler(818);
    source.push_str("local a0, a1, a2, a3, a4, a5, a6, a7 = 1\n");
    let (error, evidence) = refused_evidence(&source);
    assert_eq!(error.phase, Phase::TraversalLimit);
    assert_budget_stop(&evidence);
    let a2 = start_of(&source, "a2,");
    let a3 = start_of(&source, "a3,");
    assert_eq!(error.span.start, a3);
    assert_eq!(error.span.end, a3 + 2);
    let last = evidence.charged_spans.last().expect("charged spans");
    assert_eq!((last.start, last.end), (a2, a2 + 2));
    for name in ["a4", "a5", "a6", "a7"] {
        let start = start_of(&source, name);
        assert!(
            evidence
                .charged_spans
                .iter()
                .all(|span| span.start != start),
            "declaration name '{name}' was charged after the overflow"
        );
    }
}

#[test]
fn wide_parameter_lists_stop_at_first_overflow() {
    // 4,092 filler charges, then statement, function name and body reach
    // 4,095; `a0` is charge 4,096 and `a1` is refused.
    let mut source = filler(818);
    source.push_str("local function f(a0, a1, a2, a3, a4, a5) end\n");
    let (error, evidence) = refused_evidence(&source);
    assert_eq!(error.phase, Phase::TraversalLimit);
    assert_budget_stop(&evidence);
    let a0 = start_of(&source, "a0,");
    let a1 = start_of(&source, "a1,");
    assert_eq!(error.span.start, a1);
    assert_eq!(error.span.end, a1 + 2);
    let last = evidence.charged_spans.last().expect("charged spans");
    assert_eq!((last.start, last.end), (a0, a0 + 2));
    for param in ["a2", "a3", "a4", "a5"] {
        let start = start_of(&source, param);
        assert!(
            evidence
                .charged_spans
                .iter()
                .all(|span| span.start != start),
            "parameter '{param}' was charged after the overflow"
        );
    }
}

#[test]
fn wide_assignment_targets_stop_at_first_overflow() {
    // 4,087 filler charges, then the statement, value list and value reach
    // 4,090. Each name target pays its target span and its name span; `a2`
    // ends at 4,096 and `a3` is the first refused target.
    let mut source = filler(817);
    source.push_str("a0, a1, a2, a3, a4, a5 = 1\n");
    let (error, evidence) = refused_evidence(&source);
    assert_eq!(error.phase, Phase::TraversalLimit);
    assert_budget_stop(&evidence);
    let a2 = start_of(&source, "a2,");
    let a3 = start_of(&source, "a3,");
    assert_eq!(error.span.start, a3);
    assert_eq!(error.span.end, a3 + 2);
    let last = evidence.charged_spans.last().expect("charged spans");
    assert_eq!((last.start, last.end), (a2, a2 + 2));
    for target in ["a4", "a5"] {
        let start = start_of(&source, target);
        assert!(
            evidence
                .charged_spans
                .iter()
                .all(|span| span.start != start),
            "assignment target '{target}' was charged after the overflow"
        );
    }
}

#[test]
fn wide_suffix_steps_stop_at_first_overflow() {
    let mut source = String::from("local m = require(\"./m.rss\")\n");
    source.push('t');
    for _ in 0..5_000 {
        source.push_str(".a");
    }
    source.push_str("()\n");
    assert!(source.len() < MAX_SOURCE_BYTES);
    let (error, evidence) = refused_evidence(&source);
    assert_eq!(error.phase, Phase::TraversalLimit);
    assert_budget_stop(&evidence);
    let base = start_of(&source, "\nt") + 1;
    assert_eq!(
        evidence.callee_spans.last().map(|span| span.start),
        Some(base)
    );
    assert!(
        error.span.end > base + 1,
        "the refused charge must be a suffix step after the base name"
    );
}

#[test]
fn parenthesized_require_callee_is_paid_for_one_paren_at_a_time() {
    // 4,092 filler charges pay for the whole prefix. The call statement is
    // charge 4,093, the suffix chain 4,094, and then the paren descent pays
    // 4,095 and 4,096 before the third parenthesis is refused. The terminal
    // `require` name is never charged or classified.
    let mut source = filler(818);
    source.push_str("(((require)))(m)\n");
    let call = start_of(&source, "(((require)))");
    let require = call + 3;
    let (error, evidence) = refused_evidence(&source);
    assert_eq!(error.phase, Phase::TraversalLimit);
    assert_budget_stop(&evidence);
    assert_eq!(error.span.start, call + 2);
    let starts: Vec<u32> = evidence
        .callee_spans
        .iter()
        .map(|span| span.start)
        .collect();
    assert_eq!(
        starts,
        vec![call, call + 1],
        "only the two paid parentheses may be inspected"
    );
    assert!(
        evidence
            .charged_spans
            .iter()
            .all(|span| span.start != require)
    );
    assert!(
        evidence
            .callee_spans
            .iter()
            .all(|span| span.start != require)
    );
}

#[test]
fn deeply_parenthesized_require_callee_is_classified_by_paid_nodes() {
    const PARENS: usize = 64;
    let mut source = String::from("local m = require(\"./m.rss\");\n");
    for _ in 0..PARENS {
        source.push('(');
    }
    source.push_str("require");
    for _ in 0..PARENS {
        source.push(')');
    }
    source.push_str("(m)\n");
    let call = start_of(&source, ";\n(") + 2;
    let (result, evidence) = analyze_with_traversal_evidence(&source);
    let unit = result.expect("the under-cap unit must be analyzed");
    // Root chunk/block (2), the import statement (9), and the call statement:
    // statement, suffix chain, PARENS parentheses, terminal name, call step,
    // argument list, argument expression list and the argument name (7).
    let expected = 2 + 9 + 7 + PARENS;
    assert_eq!(
        evidence.stats.inspected,
        u32::try_from(expected).expect("count")
    );
    assert_eq!(
        evidence.stats.attempts,
        u32::try_from(expected).expect("count")
    );
    assert_eq!(evidence.stats.refused, 0);
    assert_eq!(evidence.charged_spans.len(), expected);
    assert_eq!(evidence.callee_spans.len(), PARENS + 2);
    let parens = &evidence.callee_spans[1..=PARENS];
    for (offset, span) in parens.iter().enumerate() {
        assert_eq!(span.start, call + u32::try_from(offset).expect("offset"));
        assert!(evidence.charged_spans.contains(span));
    }
    let require = evidence.callee_spans.last().expect("terminal require");
    assert_eq!(require.start, call + u32::try_from(PARENS).expect("offset"));
    assert!(evidence.charged_spans.contains(require));
    let globals: Vec<_> = unit
        .issues()
        .iter()
        .filter(|issue| issue.kind == ImportIssueKind::GlobalRequireCall)
        .collect();
    assert_eq!(globals.len(), 1);
    assert_eq!(globals[0].span.start, call);
    assert_eq!(unit.uses().len(), 1);
}

#[test]
fn traversal_boundary_accepts_4096_and_refuses_4097_with_counts() {
    // One chunk, its top-level block, one leading empty statement, the import
    // statement (nine charged nodes), one four-node `local z = 1` statement
    // and five charged nodes per `x = 1` assignment:
    // 1 + 1 + 1 + 9 + 4 + 5 * 816 == 4,096, the exact inclusive cap.
    let build = |assignments: usize| {
        let mut source = String::from(";\nlocal m = require(\"./m.rss\")\nlocal z = 1\n");
        for _ in 0..assignments {
            source.push_str("x = 1\n");
        }
        source
    };
    let at_cap = build(816);
    assert!(at_cap.len() < MAX_SOURCE_BYTES);
    let (result, evidence) = analyze_with_traversal_evidence(&at_cap);
    assert!(
        result.is_ok(),
        "a walk charging exactly 4,096 nodes must stay admitted"
    );
    assert_eq!(evidence.stats.inspected, MAX_TRAVERSAL);
    assert_eq!(evidence.stats.attempts, MAX_TRAVERSAL);
    assert_eq!(evidence.stats.refused, 0);
    assert_eq!(evidence.charged_spans.len(), 4_096);

    // One fewer plain assignment leaves the walk at 4,091 nodes; the final
    // `x = -1` pays six nodes (statement, value list, unary, number, target,
    // name), so the target name is charge 4,097 and is refused.
    let mut over_cap = build(815);
    over_cap.push_str("x = -1\n");
    let (error, evidence) = refused_evidence(&over_cap);
    assert_eq!(error.phase, Phase::TraversalLimit);
    assert_budget_stop(&evidence);
    let target = u32::try_from(over_cap.rfind("x = -1").expect("final target")).expect("offset");
    assert_eq!(error.span.start, target);
}
