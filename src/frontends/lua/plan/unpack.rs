//! Source recognition and sealed operands for fixed-local unpack.
use super::{
    BindingId, CompilerOp, ExprPlan, HostCallId, NodeKind, Phase, PlanDraft, PlanError,
    PlanErrorKind, PlanStmt, Planner, Unit, ast, error, number_read,
};

pub(super) const POSITION: &str =
    "table.unpack requires a direct top-level local initializer in an ordinary chunk";
const BUILTIN: &str = "table.unpack requires an unshadowed table namespace";
pub(super) const RECEIVER: &str = "table.unpack requires an ordinary table local in the same block";
const ARITY: &str = "table.unpack requires one to three arguments";
const START: &str = "table.unpack start requires nil or a nonnegative decimal i32 integer literal";
const END: &str = "table.unpack end requires nil or a nonnegative decimal i32 integer literal";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Operands {
    syntax: Spans,
    pub(in super::super) receiver: (ast::Span, BindingId),
    bounds: [Option<Bound>; 2],
}

type Bound = (ast::Span, Option<i32>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum ResultPlan {
    Number { key: i32, call: HostCallId },
    Nil,
}

impl ResultPlan {
    pub(super) fn binding_kind(self) -> super::BindingKindPlan {
        super::BindingKindPlan::ScalarLocal(match self {
            Self::Number { .. } => super::ScalarClass::Number,
            Self::Nil => super::ScalarClass::Nil,
        })
    }

    pub(super) fn key(self) -> Option<i32> {
        match self {
            Self::Number { key, .. } => Some(key),
            Self::Nil => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Spans {
    namespace: ast::Span,
    member: ast::Span,
    name: ast::Span,
    arguments: ast::Span,
}

pub(super) fn syntax(expr: &ast::Expr) -> Option<(Spans, &[ast::Expr])> {
    let ast::Expr::SuffixChain { base, steps, span } = expr else {
        return None;
    };
    let ast::Expr::Name {
        name,
        span: namespace,
    } = base.as_ref()
    else {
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
    (name.bytes == b"table" && field.bytes == b"unpack" && call == span).then_some((
        Spans {
            namespace: *namespace,
            member: *member,
            name: field.span,
            arguments: list.span,
        },
        &list.exprs,
    ))
}

pub(super) fn refuse(
    unit: &Unit<'_>,
    phase: Phase,
    span: ast::Span,
    shape: &'static str,
) -> PlanError {
    error(
        unit,
        phase,
        span,
        PlanErrorKind::UnsupportedExpression { shape },
    )
}

fn read<T>(
    unit: &Unit<'_>,
    phase: Phase,
    expr: &ast::Expr,
    declaration: ast::Span,
    check_receiver: impl FnOnce((ast::Span, BindingId)) -> Result<T, PlanError>,
) -> Result<(Operands, T), PlanError> {
    let fail = |span, shape| refuse(unit, phase, span, shape);
    let (syntax, args) = syntax(expr).ok_or_else(|| fail(expr.span(), POSITION))?;
    if !unit
        .use_at(syntax.namespace)
        .is_some_and(|site| site.binding.is_none() && site.function_id == 0)
    {
        return Err(fail(syntax.namespace, BUILTIN));
    }
    let [receiver, rest @ ..] = args else {
        return Err(fail(syntax.arguments, ARITY));
    };
    // Check the resolved source declaration rather than accepting any handle
    // that happens to have a table type in the draft.
    let receiver_span = receiver.span();
    let binding = unit
        .use_at(receiver_span)
        .filter(|site| matches!(receiver, ast::Expr::Name { .. }) && site.function_id == 0)
        .and_then(|site| site.binding)
        .filter(|&id| {
            let Some(binding) = unit.resolution().bindings.get(id) else {
                return false;
            };
            unit.chunk()
                .body
                .stmts
                .iter()
                .take_while(|stmt| super::stmt_span(stmt).start < declaration.start)
                .any(|stmt| {
                    matches!(stmt, ast::Stmt::Local { names, values, .. }
                    if matches!(names.as_slice(), [name] if name.name.span == binding.span)
                        && matches!(values.exprs.as_slice(), [ast::Expr::Table { .. }]))
                })
        })
        .ok_or_else(|| fail(receiver_span, RECEIVER))?;
    let witness = check_receiver((receiver_span, binding))?;
    if rest.len() > 2 {
        return Err(fail(syntax.arguments, ARITY));
    }
    let mut bounds = [None, None];
    for ((bound, shape), arg) in bounds.iter_mut().zip([START, END]).zip(rest) {
        let value = match arg {
            ast::Expr::Nil { .. } => None,
            ast::Expr::Number {
                raw,
                kind: ast::NumberKind::Integer,
                ..
            } if raw.bytes().all(|byte| byte.is_ascii_digit()) => {
                Some(raw.parse().map_err(|_| fail(arg.span(), shape))?)
            }
            _ => return Err(fail(arg.span(), shape)),
        };
        *bound = Some((arg.span(), value));
    }
    Ok((
        Operands {
            syntax,
            receiver: (receiver_span, binding),
            bounds,
        },
        witness,
    ))
}

impl Operands {
    pub(super) fn start(&self) -> i32 {
        self.bounds[0].and_then(|(_, value)| value).unwrap_or(1)
    }

    pub(super) fn end(&self) -> Option<i32> {
        self.bounds[1].and_then(|(_, value)| value)
    }

    pub(super) fn start_span(&self) -> ast::Span {
        self.bounds[0].map_or(self.receiver.0, |(span, _)| span)
    }

    pub(super) fn end_span(&self) -> ast::Span {
        self.bounds[1].map_or(self.receiver.0, |(span, _)| span)
    }

    pub(super) fn ledger(&self, out: &mut Vec<(NodeKind, ast::Span)>) {
        ledger(self.syntax, out);
        out.push((NodeKind::ExprName, self.receiver.0));
        for (span, value) in self.bounds.into_iter().flatten() {
            out.push((
                value.map_or(NodeKind::ExprNil, |n| {
                    NodeKind::ExprNumber(f64::from(n).to_bits())
                }),
                span,
            ));
        }
    }
}

pub(super) fn ledger(spans: Spans, out: &mut Vec<(NodeKind, ast::Span)>) {
    out.extend([
        (NodeKind::UnpackNamespace, spans.namespace),
        (NodeKind::UnpackMember, spans.member),
        (NodeKind::UnpackName, spans.name),
        (NodeKind::UnpackArguments, spans.arguments),
    ]);
}

pub(super) fn plan(
    planner: &mut Planner<'_, '_>,
    expr: &ast::Expr,
    statement: ast::Span,
    top: bool,
    prefix: &[PlanStmt],
) -> Result<ExprPlan, PlanError> {
    let (operands, [result]) = plan_results(planner, expr, statement, top, prefix)?;
    Ok(ExprPlan::Unpack {
        span: expr.span(),
        operands,
        result,
    })
}

pub(super) fn plan_results<const N: usize>(
    planner: &mut Planner<'_, '_>,
    expr: &ast::Expr,
    statement: ast::Span,
    top: bool,
    prefix: &[PlanStmt],
) -> Result<(Operands, [ResultPlan; N]), PlanError> {
    let span = expr.span();
    if !top || !planner.ordinary_chunk {
        return Err(planner.unsupported_expr(span, POSITION));
    }
    let (operands, facts) = read(planner.unit, Phase::Plan, expr, statement, |receiver| {
        number_read::unpack_receiver(planner, prefix, receiver)
    })?;
    let keys: [_; N] = facts.keys(planner.unit, Phase::Plan, span, &operands)?;
    let mut shape = vec![(NodeKind::ExprUnpack, span)];
    operands.ledger(&mut shape);
    for (_, span) in shape {
        planner.add_ast(span)?;
        planner.add_plan_node(span)?;
    }
    let mut results = [ResultPlan::Nil; N];
    for (result, key) in results.iter_mut().zip(keys) {
        if let Some(key) = key {
            planner
                .budget
                .add_call_site(planner.profile.caps, span, planner.unit)?;
            let call = planner.compiler_call(CompilerOp::ReadNumber, span)?;
            *result = ResultPlan::Number { key, call };
        }
    }
    Ok((operands, results))
}

pub(super) fn validate(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    statement: ast::Span,
    span: ast::Span,
    operands: &Operands,
    destinations: Option<[BindingId; 2]>,
    ordinary_top: bool,
) -> Result<(), PlanError> {
    let position = || refuse(unit, Phase::Validate, span, POSITION);
    if !ordinary_top {
        return Err(position());
    }
    let (names, expr) = unit
        .chunk()
        .body
        .stmts
        .iter()
        .find_map(|stmt| match stmt {
            ast::Stmt::Local {
                span,
                names,
                values,
            } if *span == statement => {
                match values.exprs.as_slice() {
                    [expr] => Some((names.as_slice(), expr)),
                    _ => None,
                }
            }
            _ => None,
        })
        .ok_or_else(position)?;
    match (names, destinations) {
        ([name], None) if !name.const_binding => {}
        ([first, second], Some(destinations)) if first.name.bytes != second.name.bytes => {
            for (name, binding) in [first, second].into_iter().zip(destinations) {
                if name.const_binding
                    || !unit.resolution().bindings.get(binding).is_some_and(|site| {
                        site.span == name.name.span
                            && site.name == name.name.bytes
                            && site.function_id == 0
                            && site.kind == super::resolve::BindingKind::Local
                            && !site.const_binding
                    })
                {
                    return Err(error(
                        unit,
                        Phase::Validate,
                        name.name.span,
                        PlanErrorKind::LocalDeclarationMismatch { binding },
                    ));
                }
            }
        }
        _ => return Err(position()),
    }
    let (actual, ()) = read(unit, Phase::Validate, expr, statement, |(span, id)| {
        if draft
            .bindings
            .get(id)
            .is_some_and(|binding| binding.kind.is_table())
        {
            Ok(())
        } else {
            Err(refuse(unit, Phase::Validate, span, RECEIVER))
        }
    })?;
    if expr.span() != span || actual != *operands {
        return Err(error(
            unit,
            Phase::Validate,
            span,
            PlanErrorKind::ShapeMismatch {
                ast_shape: format!("unpack {actual:?}"),
                plan_shape: format!("unpack {operands:?}"),
            },
        ));
    }
    Ok(())
}

#[cfg(test)]
impl Operands {
    pub(super) fn swap_bounds_for_test(&mut self) {
        self.bounds.swap(0, 1);
    }
}
