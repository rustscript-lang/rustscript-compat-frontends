use super::super::host_owner::PACK_MAX_WIDTH;
use super::{
    ExprPlan, NodeKind, Phase, PlanDraft, PlanError, PlanErrorKind, PlanStmt, Planner, Unit, ast,
    error, number_read,
};

const POSITION: &str =
    "table.pack requires one direct top-level local initializer in an ordinary chunk";
const WIDTH: &str = "table.pack argument width exceeds 32";
// Retain the existing diagnostic for arguments outside the sealed shape.
const LITERAL: &str = "table.pack requires unsigned finite decimal literals or nil";
const RECEIVER: &str = "table.pack requires an unbound table receiver";

pub(super) type Spans = [ast::Span; 3];
type Literal = (ast::Span, Option<f64>);

fn literal(arg: &ast::Expr) -> Option<Option<f64>> {
    match arg {
        ast::Expr::Nil { .. } => Some(None),
        _ => number_read::decimal_key(arg).map(Some),
    }
}

pub(super) fn literal_shape(arg: &ast::Expr) -> Option<NodeKind> {
    Some(literal(arg)?.map_or(NodeKind::ExprNil, |value| {
        NodeKind::ExprNumber(value.to_bits())
    }))
}

pub(super) fn syntax(expr: &ast::Expr) -> Option<(Spans, &[ast::Expr])> {
    let ast::Expr::SuffixChain { base, steps, span } = expr else {
        return None;
    };
    let ast::Expr::Name { name, span: root } = base.as_ref() else {
        return None;
    };
    let [
        ast::Suffix::Field {
            name: field,
            span: member,
            nav: false,
        },
        ast::Suffix::Call {
            args: ast::Args::List(list),
            span: call,
            nav: false,
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    (name.bytes == b"table" && field.bytes == b"pack" && call == span)
        .then_some(([*root, *member, list.span], list.exprs.as_slice()))
}

fn read(
    unit: &Unit<'_>,
    phase: Phase,
    expr: &ast::Expr,
) -> Result<(Spans, Vec<Literal>), PlanError> {
    let refuse = |span, shape| {
        error(
            unit,
            phase,
            span,
            PlanErrorKind::UnsupportedExpression { shape },
        )
    };
    let (spans, args) = syntax(expr).ok_or_else(|| refuse(expr.span(), POSITION))?;
    if !unit
        .use_at(spans[0])
        .is_some_and(|site| site.binding.is_none() && site.function_id == 0)
    {
        return Err(refuse(spans[0], RECEIVER));
    }
    if args.len() > PACK_MAX_WIDTH {
        return Err(refuse(expr.span(), WIDTH));
    }
    let args = args
        .iter()
        .map(|arg| {
            let span = arg.span();
            literal(arg)
                .map(|value| (span, value))
                .ok_or_else(|| refuse(span, LITERAL))
        })
        .collect::<Result<_, _>>()?;
    Ok((spans, args))
}

pub(super) fn ledger(spans: Spans, out: &mut Vec<(NodeKind, ast::Span)>) {
    let [root, member, args] = spans;
    out.extend([
        (NodeKind::PackReceiver, root),
        (NodeKind::PackMember, member),
        (NodeKind::PackArguments, args),
    ]);
}

pub(super) fn plan(
    p: &mut Planner<'_, '_>,
    expr: &ast::Expr,
    top: bool,
) -> Result<ExprPlan, PlanError> {
    let span = expr.span();
    if !top || p.pack_seen {
        return Err(p.unsupported_expr(span, POSITION));
    }
    let (spans, args) = read(p.unit, Phase::Plan, expr)?;
    for node in [span]
        .into_iter()
        .chain(spans)
        .chain(args.iter().map(|arg| arg.0))
    {
        p.add_ast(node)?;
        p.add_plan_node(node)?;
    }
    p.budget.add_local(p.profile.caps, span, p.unit)?;
    p.budget.add_call_site(p.profile.caps, span, p.unit)?;
    // Array create, one push per position and the host call. The ordinary
    // declaration charges its result store separately.
    for _ in 0..extra_instructions(args.len()) {
        p.add_instruction(span)?;
    }
    let call = p.compiler_call(super::CompilerOp::PackTable, span)?;
    p.pack_seen = true;
    Ok(ExprPlan::PackTable {
        span,
        spans,
        args,
        call,
    })
}

pub(in super::super) fn extra_instructions(width: usize) -> u32 {
    2 + width as u32
}

pub(super) fn validate(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    stmt: &PlanStmt,
    ordinary: bool,
) -> Result<(), PlanError> {
    let PlanStmt::Local {
        span: stmt_span,
        value: ExprPlan::PackTable {
            span, spans, args, ..
        },
        ..
    } = stmt
    else {
        unreachable!()
    };
    let refuse = || {
        error(
            unit,
            Phase::Validate,
            *span,
            PlanErrorKind::UnsupportedExpression { shape: POSITION },
        )
    };
    if !ordinary
        || draft
            .chunk
            .stmts
            .iter()
            .filter(|stmt| {
                matches!(
                    stmt,
                    PlanStmt::Local {
                        value: ExprPlan::PackTable { .. },
                        ..
                    }
                )
            })
            .count()
            != 1
    {
        return Err(refuse());
    }
    let expr = unit
        .chunk()
        .body
        .stmts
        .iter()
        .find_map(|stmt| match stmt {
            ast::Stmt::Local {
                span,
                names,
                values,
            } if span == stmt_span && names.len() == 1 && values.exprs.len() == 1 => {
                values.exprs.first()
            }
            _ => None,
        })
        .ok_or_else(refuse)?;
    let (actual_spans, actual_args) = read(unit, Phase::Validate, expr)?;
    let bits = |(span, value): &Literal| (*span, value.map(f64::to_bits));
    if expr.span() != *span
        || actual_spans != *spans
        || !actual_args.iter().map(bits).eq(args.iter().map(bits))
    {
        return Err(error(
            unit,
            Phase::Validate,
            *span,
            PlanErrorKind::ShapeMismatch {
                ast_shape: format!("pack {:?} {:?}", actual_spans, actual_args),
                plan_shape: format!("pack {:?} {:?}", spans, args),
            },
        ));
    }
    Ok(())
}
