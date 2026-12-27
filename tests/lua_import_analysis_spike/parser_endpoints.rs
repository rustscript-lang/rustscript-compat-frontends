//! Parser endpoint proofs for call suffixes and argument lists.
//!
//! These tests pin the grammar spans the declarative-import analyzer relies
//! on. They prove that every call suffix ends at its own consumed closing
//! token, method calls include their closing `)`, `ExprList.span` stays
//! child-expression based, comments stay trivia, string/table call sugar is
//! unchanged, and a semicolon is outside the statement span.

use super::ast::{Args, Expr, Stmt, Suffix};
use super::parser;

fn parse(source: &str) -> super::ast::Chunk {
    parser::parse_chunk(source.as_bytes()).expect("parse")
}

fn local_values(chunk: &super::ast::Chunk) -> &super::ast::ExprList {
    let Stmt::Local { values, .. } = &chunk.body.stmts[0] else {
        panic!("expected local statement");
    };
    values
}

fn chain(expr: &Expr) -> (&[Suffix], &Expr) {
    let Expr::SuffixChain { base, steps, .. } = expr else {
        panic!("expected suffix chain");
    };
    (steps, base)
}

fn call_args(step: &Suffix) -> (&super::ast::Span, &Args) {
    let Suffix::Call { span, args, .. } = step else {
        panic!("expected call suffix");
    };
    (span, args)
}

#[test]
fn nested_calls_end_at_their_own_closing_paren_tokens() {
    let source = "local x = f(g(1), h(2))";
    let chunk = parse(source);
    let values = local_values(&chunk);
    let (outer_steps, _) = chain(&values.exprs[0]);
    let (outer_span, outer_args) = call_args(&outer_steps[0]);
    let Args::List(outer_list) = outer_args else {
        panic!("expected outer list arguments");
    };
    assert_eq!(
        &source[outer_span.start as usize..outer_span.end as usize],
        "f(g(1), h(2))"
    );
    assert_eq!(outer_span.end as usize, source.len());
    assert_eq!(source.as_bytes()[outer_span.end as usize - 1], b')');

    let (g_steps, _) = chain(&outer_list.exprs[0]);
    let (g_span, g_args) = call_args(&g_steps[0]);
    let (h_steps, _) = chain(&outer_list.exprs[1]);
    let (h_span, h_args) = call_args(&h_steps[0]);
    assert_eq!(&source[g_span.start as usize..g_span.end as usize], "g(1)");
    assert_eq!(&source[h_span.start as usize..h_span.end as usize], "h(2)");
    assert_eq!(source.as_bytes()[g_span.end as usize - 1], b')');
    assert_eq!(source.as_bytes()[h_span.end as usize - 1], b')');
    assert!(g_span.end < h_span.end);
    assert!(h_span.end < outer_span.end);
    assert!(matches!(g_args, Args::List(list) if list.exprs.len() == 1));
    assert!(matches!(h_args, Args::List(list) if list.exprs.len() == 1));

    assert_eq!(
        &source[outer_list.span.start as usize..outer_list.span.end as usize],
        "g(1), h(2)"
    );
    assert_eq!(outer_list.span.end, h_span.end);
    assert_eq!(outer_span.end, outer_list.span.end + 1);
}

#[test]
fn chained_call_suffixes_keep_their_own_endpoints() {
    let source = "local x = f()().g()";
    let chunk = parse(source);
    let values = local_values(&chunk);
    let (steps, _) = chain(&values.exprs[0]);
    assert_eq!(steps.len(), 4);
    let first = &steps[0];
    let second_call = &steps[1];
    let field = &steps[2];
    let last = &steps[3];
    assert_eq!(
        &source[first.span().start as usize..first.span().end as usize],
        "f()"
    );
    assert_eq!(
        &source[second_call.span().start as usize..second_call.span().end as usize],
        "f()()"
    );
    assert_eq!(
        &source[field.span().start as usize..field.span().end as usize],
        "f()().g"
    );
    assert_eq!(
        &source[last.span().start as usize..last.span().end as usize],
        "f()().g()"
    );
    assert_eq!(source.as_bytes()[first.span().end as usize - 1], b')');
    assert_eq!(source.as_bytes()[second_call.span().end as usize - 1], b')');
    assert_eq!(source.as_bytes()[last.span().end as usize - 1], b')');
    assert!(first.span().end < second_call.span().end);
    assert!(second_call.span().end < last.span().end);
    assert_eq!(last.span().end as usize, source.len());
}

#[test]
fn method_call_suffix_includes_its_closing_paren() {
    let source = "local x = obj:m(1)";
    let chunk = parse(source);
    let values = local_values(&chunk);
    let (steps, _) = chain(&values.exprs[0]);
    let Suffix::Method {
        span,
        method,
        args: Args::List(list),
        ..
    } = &steps[0]
    else {
        panic!("expected method suffix");
    };
    assert_eq!(&source[span.start as usize..span.end as usize], "obj:m(1)");
    assert_eq!(span.end as usize, source.len());
    assert_eq!(source.as_bytes()[span.end as usize - 1], b')');
    assert_eq!(
        &source[method.span.start as usize..method.span.end as usize],
        "m"
    );
    assert_eq!(
        &source[list.span.start as usize..list.span.end as usize],
        "1"
    );
    assert_eq!(span.end, list.span.end + 1);
}

#[test]
fn comments_stay_outside_expression_list_and_call_endpoints() {
    let source = "local x = f(a --[[mid]] ) --[[tail]]";
    let chunk = parse(source);
    let values = local_values(&chunk);
    let (steps, _) = chain(&values.exprs[0]);
    let (span, args) = call_args(&steps[0]);
    let Args::List(list) = args else {
        panic!("expected list arguments");
    };
    assert_eq!(
        &source[list.span.start as usize..list.span.end as usize],
        "a"
    );
    assert_eq!(
        list.span.end as usize,
        source.find("(a").expect("argument") + 2
    );
    assert_eq!(
        &source[span.start as usize..span.end as usize],
        "f(a --[[mid]] )"
    );
    assert_eq!(source.as_bytes()[span.end as usize - 1], b')');
    assert_eq!(&source[span.end as usize..], " --[[tail]]");
    assert!(list.span.end < span.end);
}

#[test]
fn empty_args_list_span_is_the_consumed_closing_paren() {
    let source = "local x = f()";
    let chunk = parse(source);
    let values = local_values(&chunk);
    let (steps, _) = chain(&values.exprs[0]);
    let (span, args) = call_args(&steps[0]);
    let Args::List(list) = args else {
        panic!("expected list arguments");
    };
    assert!(list.exprs.is_empty());
    assert_eq!(
        &source[list.span.start as usize..list.span.end as usize],
        ")"
    );
    assert_eq!(span.end, list.span.end);
    assert_eq!(source.as_bytes()[span.end as usize - 1], b')');
}

#[test]
fn string_and_table_call_sugar_spans_are_unchanged() {
    let source = "local x = f \"x\"";
    let chunk = parse(source);
    let values = local_values(&chunk);
    let (steps, _) = chain(&values.exprs[0]);
    assert_eq!(steps.len(), 1);
    let (span, args) = call_args(&steps[0]);
    let Args::String {
        span: string_span, ..
    } = args
    else {
        panic!("expected string call sugar");
    };
    assert_eq!(
        &source[string_span.start as usize..string_span.end as usize],
        "\"x\""
    );
    assert_eq!(&source[span.start as usize..span.end as usize], "f \"x\"");
    assert_eq!(span.end, string_span.end);

    let source = "local x = g { a = 1 }";
    let chunk = parse(source);
    let values = local_values(&chunk);
    let (steps, _) = chain(&values.exprs[0]);
    assert_eq!(steps.len(), 1);
    let (span, args) = call_args(&steps[0]);
    let Args::Table {
        span: table_span,
        fields,
    } = args
    else {
        panic!("expected table call sugar");
    };
    assert_eq!(
        &source[table_span.start as usize..table_span.end as usize],
        "{ a = 1 }"
    );
    assert_eq!(
        &source[span.start as usize..span.end as usize],
        "g { a = 1 }"
    );
    assert_eq!(span.end, table_span.end);
    assert_eq!(fields.len(), 1);
}

#[test]
fn semicolon_stays_outside_statement_spans() {
    let source = "f(); g()";
    let chunk = parse(source);
    assert_eq!(chunk.body.stmts.len(), 2);
    let Stmt::Call { span: first, .. } = &chunk.body.stmts[0] else {
        panic!("expected first call statement");
    };
    let Stmt::Call { span: second, .. } = &chunk.body.stmts[1] else {
        panic!("expected second call statement");
    };
    assert_eq!(&source[first.start as usize..first.end as usize], "f()");
    assert_eq!(source.as_bytes()[first.end as usize], b';');
    assert_eq!(&source[second.start as usize..second.end as usize], "g()");
    assert!(first.end < second.start);

    let source = "local x = f();";
    let chunk = parse(source);
    let Stmt::Local { span, .. } = &chunk.body.stmts[0] else {
        panic!("expected local statement");
    };
    assert_eq!(
        &source[span.start as usize..span.end as usize],
        "local x = f()"
    );
    assert_eq!(source.as_bytes()[span.end as usize], b';');
}
