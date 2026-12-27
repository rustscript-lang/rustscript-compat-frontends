//! Source recognition and sealed operands for fixed-local unpack.
use super::{
    BindingId, CompilerOp, ExprPlan, HostCallId, NodeKind, Phase, PlanDraft, PlanError,
    PlanErrorKind, PlanStmt, Planner, Unit, ast, error, number_read, pack,
};

pub(super) const POSITION: &str =
    "table.unpack requires a direct top-level local initializer in an ordinary chunk";
const BUILTIN: &str = "table.unpack requires an unshadowed table namespace";
pub(super) const RECEIVER: &str = "table.unpack requires an ordinary table local in the same block";
const ARITY: &str = "table.unpack requires one to three arguments";
const START: &str = "table.unpack start requires nil or a nonnegative decimal i32 integer literal";
const END: &str = "table.unpack end requires nil or a nonnegative decimal i32 integer literal";

pub(super) const TEXT_CONSUMER: &str =
    "the packed-text unpack result only returns directly; other uses need their own proof";

/// The text route needs the implicit environment at the call: a visible
/// lexical `_ENV` means the `table` name may not reach the builtin.
pub(super) fn text_environment_refusal(
    unit: &Unit<'_>,
    phase: Phase,
    span: ast::Span,
) -> PlanError {
    error(
        unit,
        phase,
        span,
        PlanErrorKind::UnsupportedExpression { shape: BUILTIN },
    )
}

pub(super) fn text_consumer_refusal(unit: &Unit<'_>, phase: Phase, span: ast::Span) -> PlanError {
    error(
        unit,
        phase,
        span,
        PlanErrorKind::UnsupportedExpression {
            shape: TEXT_CONSUMER,
        },
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Operands {
    syntax: Spans,
    pub(in super::super) receiver: (ast::Span, BindingId),
    /// The source origin of the receiver, re-derived from the declaration in
    /// both phases. Only a pack receiver can carry the text route.
    origin: ReceiverOrigin,
    bounds: [Option<Bound>; 2],
}

type Bound = (ast::Span, Option<i32>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReceiverOrigin {
    Constructor,
    Pack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum Fixed<T> {
    Pair([T; 2]),
    Triple([T; 3]),
    Quad([T; 4]),
}

impl<T> Fixed<T> {
    pub(in super::super) fn as_slice(&self) -> &[T] {
        match self {
            Self::Pair(items) => items,
            Self::Triple(items) => items,
            Self::Quad(items) => items,
        }
    }

    pub(super) fn map<U>(self, f: impl FnMut(T) -> U) -> Fixed<U> {
        match self {
            Self::Pair(items) => Fixed::Pair(items.map(f)),
            Self::Triple(items) => Fixed::Triple(items.map(f)),
            Self::Quad(items) => Fixed::Quad(items.map(f)),
        }
    }
}

fn distinct(names: &[ast::LocalName]) -> bool {
    names.iter().enumerate().all(|(i, name)| {
        names[..i]
            .iter()
            .all(|prev| prev.name.bytes != name.name.bytes)
    })
}

pub(super) fn destinations(names: &[ast::LocalName]) -> Option<Fixed<&ast::LocalName>> {
    let fixed = match names {
        [a, b] => Fixed::Pair([a, b]),
        [a, b, c] => Fixed::Triple([a, b, c]),
        [a, b, c, d] => Fixed::Quad([a, b, c, d]),
        _ => return None,
    };
    distinct(names).then_some(fixed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum Slot {
    Number(i32),
    Text(i32),
    Absent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum ResultPlan {
    Number {
        key: i32,
        call: HostCallId,
    },
    /// The one selected slot of a packed table that still holds the UTF-8
    /// string literal `table.pack` wrote there. The call reads that slot from
    /// the original table through the existing object-key host import.
    Text {
        key: i32,
        call: HostCallId,
    },
    Nil,
}

impl ResultPlan {
    pub(super) fn binding_kind(self) -> super::BindingKindPlan {
        match self {
            Self::Number { .. } => super::BindingKindPlan::ScalarLocal(super::ScalarClass::Number),
            Self::Text { .. } => super::BindingKindPlan::ProvenStringLocal,
            Self::Nil => super::BindingKindPlan::ScalarLocal(super::ScalarClass::Nil),
        }
    }

    pub(super) fn slot(self) -> Slot {
        match self {
            Self::Number { key, .. } => Slot::Number(key),
            Self::Text { key, .. } => Slot::Text(key),
            Self::Nil => Slot::Absent,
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

// Source identity is independent of the table class in the draft. In
// particular, the new declaration may shadow the receiver after its use.
fn source_receiver(
    unit: &Unit<'_>,
    declaration: ast::Span,
    receiver: &ast::Expr,
) -> Option<(BindingId, ReceiverOrigin)> {
    let ast::Expr::Name { span, .. } = receiver else {
        return None;
    };
    let site = unit.use_at(*span).filter(|site| site.function_id == 0)?;
    let id = site.binding?;
    let binding = unit.resolution().bindings.get(id)?;
    let origin = unit
        .chunk()
        .body
        .stmts
        .iter()
        .take_while(|stmt| super::stmt_span(stmt).start < declaration.start)
        .find_map(|stmt| match stmt {
            ast::Stmt::Local { names, values, .. }
                if matches!(names.as_slice(), [name] if name.name.span == binding.span) =>
            {
                match values.exprs.as_slice() {
                    [ast::Expr::Table { .. }] => Some(ReceiverOrigin::Constructor),
                    [expr] if pack::syntax(expr).is_some_and(|(spans, _)| {
                        unit.use_at(spans[0])
                            .is_some_and(|site| site.binding.is_none() && site.function_id == 0)
                    }) => Some(ReceiverOrigin::Pack),
                    _ => None,
                }
            }
            _ => None,
        })?;
    Some((id, origin))
}

fn source_initializer<'a>(
    unit: &'a Unit<'_>,
    statement: ast::Span,
) -> Option<(&'a [ast::LocalName], &'a ast::Expr)> {
    unit.chunk().body.stmts.iter().find_map(|stmt| match stmt {
        ast::Stmt::Local {
            span,
            names,
            values,
        } if *span == statement => match values.exprs.as_slice() {
            [expr] => Some((names.as_slice(), expr)),
            _ => None,
        },
        _ => None,
    })
}

pub(super) fn reprove_origin(
    unit: &Unit<'_>,
    phase: Phase,
    statement: ast::Span,
    operands: &Operands,
) -> Result<ReceiverOrigin, PlanError> {
    let refuse = || refuse(unit, phase, operands.receiver.0, RECEIVER);
    let (_, expr) = source_initializer(unit, statement).ok_or_else(refuse)?;
    let (_, args) = syntax(expr).ok_or_else(refuse)?;
    let receiver = args.first().ok_or_else(refuse)?;
    let (id, origin) = source_receiver(unit, statement, receiver).ok_or_else(refuse)?;
    if (receiver.span(), id) != operands.receiver {
        return Err(refuse());
    }
    Ok(origin)
}

fn explicit_integer(arg: &ast::Expr) -> Option<i32> {
    match arg {
        ast::Expr::Number {
            raw,
            kind: ast::NumberKind::Integer,
            ..
        } if raw.bytes().all(|byte| byte.is_ascii_digit()) => raw.parse().ok(),
        _ => None,
    }
}

/// Source witness for the narrow four-number exception. Both planning and
/// sealing also check the actual plan prefix and its collection roots.
pub(super) struct EmptyMetatableCollection {
    pub meta: BindingId,
    pub attach: ast::Span,
    pub collect: ast::Span,
    pub bounds: EmptyMetatableBounds,
}

pub(super) enum EmptyMetatableBounds {
    Explicit(std::ops::RangeInclusive<i32>),
    DefaultEnd,
}

pub(super) fn empty_metatable_collection(
    unit: &Unit<'_>,
    statement: ast::Span,
    receiver: BindingId,
) -> Option<EmptyMetatableCollection> {
    let (names, expr) = source_initializer(unit, statement)?;
    if names.len() != 4 {
        return None;
    }
    let (_, args) = syntax(expr)?;
    let bounds = match args {
        [_] => EmptyMetatableBounds::DefaultEnd,
        [_, start] | [_, start, ast::Expr::Nil { .. }]
            if matches!(start, ast::Expr::Nil { .. }) || explicit_integer(start) == Some(1) =>
        {
            EmptyMetatableBounds::DefaultEnd
        }
        [_, start, end] => {
            let end = explicit_integer(end)?;
            let start = match start {
                ast::Expr::Nil { .. } if end == 4 => 1,
                _ => explicit_integer(start)?,
            };
            if end - start != 3 {
                return None;
            }
            EmptyMetatableBounds::Explicit(start..=end)
        }
        _ => return None,
    };
    let statements = &unit.chunk().body.stmts;
    let index = statements
        .iter()
        .position(|stmt| super::stmt_span(stmt) == statement)?;
    let prefix = &statements[..index];
    let (attach_index, meta) = super::empty_iteration_metatable(unit, prefix, statement, receiver)?;
    // This shared proof accepts only a direct full collection: the explicit
    // mode, no arguments, or one bare nil.
    let collect_index =
        super::empty_iteration_collection(unit, prefix, receiver, Some((attach_index, meta)))?;
    let (ast::Stmt::Call { call: attach, .. }, ast::Stmt::Call { call: collect, .. }) =
        (&prefix[attach_index], &prefix[collect_index])
    else {
        return None;
    };
    Some(EmptyMetatableCollection {
        meta,
        attach: attach.span(),
        collect: collect.span(),
        bounds,
    })
}

fn read<T>(
    unit: &Unit<'_>,
    phase: Phase,
    expr: &ast::Expr,
    declaration: ast::Span,
    four_locals: bool,
    check_receiver: impl FnOnce((ast::Span, BindingId), ReceiverOrigin) -> Result<T, PlanError>,
) -> Result<(Operands, T), PlanError> {
    let fail = |span, shape| refuse(unit, phase, span, shape);
    let (syntax, args) = syntax(expr).ok_or_else(|| fail(expr.span(), POSITION))?;
    if !unit
        .use_at(syntax.namespace)
        .is_some_and(|site| site.binding.is_none() && site.function_id == 0)
    {
        return Err(fail(syntax.namespace, BUILTIN));
    }
    // An unresolved name does not establish the builtin in the presence of
    // an explicit lexical environment. Keep this guard on the new route;
    // the resolver does not model a local _ENV as a use of the namespace.
    if four_locals
        && unit.resolution().bindings.iter().any(|binding| {
            binding.name == b"_ENV"
                && binding.function_id == 0
                && binding.visible_from <= syntax.namespace.start
                && syntax.namespace.start < binding.visible_to
        })
    {
        return Err(fail(syntax.namespace, BUILTIN));
    }
    let [receiver, rest @ ..] = args else {
        return Err(fail(syntax.arguments, ARITY));
    };
    let receiver_span = receiver.span();
    let (binding, origin) = source_receiver(unit, declaration, receiver)
        .ok_or_else(|| fail(receiver_span, RECEIVER))?;
    let receiver = (receiver_span, binding);
    let (bounds, witness) = match origin {
        ReceiverOrigin::Pack => {
            if rest.len() > 2 {
                return Err(fail(receiver_span, RECEIVER));
            }
            let mut bounds = [None, None];
            for (bound, arg) in bounds.iter_mut().zip(rest) {
                let value = if matches!(arg, ast::Expr::Nil { .. }) {
                    None
                } else {
                    Some(explicit_integer(arg).ok_or_else(|| fail(receiver_span, RECEIVER))?)
                };
                *bound = Some((arg.span(), value));
            }
            (bounds, check_receiver(receiver, origin)?)
        }
        ReceiverOrigin::Constructor => {
            let witness = check_receiver(receiver, origin)?;
            if rest.len() > 2 {
                return Err(fail(syntax.arguments, ARITY));
            }
            let mut bounds = [None, None];
            for ((bound, shape), arg) in bounds.iter_mut().zip([START, END]).zip(rest) {
                let value = if matches!(arg, ast::Expr::Nil { .. }) {
                    None
                } else {
                    Some(explicit_integer(arg).ok_or_else(|| fail(arg.span(), shape))?)
                };
                *bound = Some((arg.span(), value));
            }
            (bounds, witness)
        }
    };
    Ok((
        Operands {
            syntax,
            receiver,
            origin,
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

    /// The one shape whose single selected slot the text route proves: a pack
    /// receiver and two explicit, non-nil, equal, positive bounds. `k,k` reads
    /// exactly one value, so one destination cannot be padded or truncated.
    pub(super) fn text_key(&self) -> Option<i32> {
        let [Some((_, Some(start))), Some((_, Some(end)))] = self.bounds else {
            return None;
        };
        (self.origin == ReceiverOrigin::Pack && start >= 1 && start == end).then_some(start)
    }

    pub(super) fn namespace_span(&self) -> ast::Span {
        self.syntax.namespace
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

pub(super) fn plan_multi(
    planner: &mut Planner<'_, '_>,
    expr: &ast::Expr,
    statement: ast::Span,
    top: bool,
    prefix: &[PlanStmt],
    names: Fixed<&ast::LocalName>,
) -> Result<PlanStmt, PlanError> {
    fn positions<const N: usize>(
        planner: &mut Planner<'_, '_>,
        expr: &ast::Expr,
        statement: ast::Span,
        top: bool,
        prefix: &[PlanStmt],
        names: [&ast::LocalName; N],
    ) -> Result<(Operands, [(BindingId, ResultPlan); N]), PlanError> {
        let (operands, results) = plan_results::<N>(planner, expr, statement, top, prefix)?;
        planner.add_plan_node(statement)?;
        let mut positions = [(0, ResultPlan::Nil); N];
        for ((position, name), result) in positions.iter_mut().zip(names).zip(results) {
            let binding = planner.declare_binding(
                &name.name,
                result.binding_kind(),
                super::resolve::BindingKind::Local,
            )?;
            *position = (binding, result);
        }
        // Each destination has one scratch local; each slot gets one IR Let.
        for _ in 0..N {
            planner
                .budget
                .add_local(planner.profile.caps, statement, planner.unit)?;
        }
        for _ in 0..2 * N {
            planner.add_instruction(statement)?;
        }
        Ok((operands, positions))
    }

    for name in names.as_slice() {
        if name.const_binding {
            return Err(planner.unsupported_stmt(name.name.span, "const local"));
        }
    }
    let (operands, positions) = match names {
        Fixed::Pair(names) => {
            let (operands, positions) = positions(planner, expr, statement, top, prefix, names)?;
            (operands, Fixed::Pair(positions))
        }
        Fixed::Triple(names) => {
            let (operands, positions) = positions(planner, expr, statement, top, prefix, names)?;
            (operands, Fixed::Triple(positions))
        }
        Fixed::Quad(names) => {
            let (operands, positions) = positions(planner, expr, statement, top, prefix, names)?;
            (operands, Fixed::Quad(positions))
        }
    };
    Ok(PlanStmt::UnpackLocals {
        span: statement,
        expr_span: expr.span(),
        operands,
        positions,
    })
}

fn plan_results<const N: usize>(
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
    let (operands, facts) = read(
        planner.unit,
        Phase::Plan,
        expr,
        statement,
        N == 4,
        |receiver, origin| {
            number_read::unpack_receiver(
                planner,
                prefix,
                receiver,
                origin,
                (N == 4).then_some(statement),
            )
        },
    )?;
    let text = N == 1 && operands.text_key().is_some();
    let slots: [Slot; N] = facts.slots(planner.unit, Phase::Plan, span, &operands, text)?;
    let mut shape = vec![(NodeKind::ExprUnpack, span)];
    operands.ledger(&mut shape);
    for (_, span) in shape {
        planner.add_ast(span)?;
        planner.add_plan_node(span)?;
    }
    let mut results = [ResultPlan::Nil; N];
    for (result, slot) in results.iter_mut().zip(slots) {
        match slot {
            Slot::Absent => {}
            Slot::Number(key) => {
                planner
                    .budget
                    .add_call_site(planner.profile.caps, span, planner.unit)?;
                let call = planner.compiler_call(CompilerOp::ReadNumber, span)?;
                *result = ResultPlan::Number { key, call };
            }
            Slot::Text(key) => {
                planner
                    .budget
                    .add_call_site(planner.profile.caps, span, planner.unit)?;
                let call = planner.compiler_call(CompilerOp::ReadPackedText, span)?;
                *result = ResultPlan::Text { key, call };
            }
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
    destinations: Option<Fixed<BindingId>>,
    ordinary_top: bool,
) -> Result<(), PlanError> {
    let position = || refuse(unit, Phase::Validate, span, POSITION);
    if !ordinary_top {
        return Err(position());
    }
    let (names, expr) = source_initializer(unit, statement).ok_or_else(position)?;
    match (names, destinations) {
        ([name], None) if !name.const_binding => {}
        (names, Some(destinations))
            if names.len() == destinations.as_slice().len() && distinct(names) =>
        {
            for (name, &binding) in names.iter().zip(destinations.as_slice()) {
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
    let (actual, ()) = read(
        unit,
        Phase::Validate,
        expr,
        statement,
        matches!(destinations, Some(Fixed::Quad(_))),
        |(span, id), _| {
            if draft
                .bindings
                .get(id)
                .is_some_and(|binding| binding.kind.is_table())
            {
                Ok(())
            } else {
                Err(refuse(unit, Phase::Validate, span, RECEIVER))
            }
        },
    )?;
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
