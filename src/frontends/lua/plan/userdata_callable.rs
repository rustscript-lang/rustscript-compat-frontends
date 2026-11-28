//! Positive seal for a one-shot userdata identity callable. Keeping this
//! grammar separate prevents a registry ID from becoming a general Float value.
use super::*;
use ast::{Args, Expr, Name, Span, Stmt, Suffix};
use resolve::BindingKind;

#[derive(Debug, Clone, Copy)]
pub(crate) enum UserdataOperand {
    UserdataLocal(BindingId),
    UserdataParam(BindingId),
}

#[derive(Debug)]
pub(crate) struct UserdataBool {
    pub binding: BindingId,
    pub param: BindingId,
    pub caller: BindingId,
    pub declaration: Span,
    pub child_setup: BlockPlan,
    pub table: BindingId,
    pub key: f64,
    pub stored: UserdataOperand,
    pub store: HostCallId,
    pub store_span: Span,
    pub compare: HostCallId,
    pub compare_span: Span,
    pub finish: HostCallId,
    pub finish_span: Span,
}

impl UserdataBool {
    pub(super) fn validate_calls(
        &self,
        unit: &Unit<'_>,
        draft: &PlanDraft<'_>,
        next: &mut usize,
    ) -> Result<(), PlanError> {
        mark_block_calls(unit, draft, &self.child_setup, next)?;
        for (id, origin, span) in [
            (
                self.store,
                HostOrigin::Compiler(CompilerOp::SetNumberUserdata),
                self.store_span,
            ),
            (
                self.compare,
                HostOrigin::UserdataCallableObserver,
                self.compare_span,
            ),
            (
                self.finish,
                HostOrigin::Compiler(CompilerOp::ReturnScalar),
                self.finish_span,
            ),
        ] {
            mark_call(unit, draft, next, id, origin, span)?;
        }
        Ok(())
    }
}

pub(super) fn observer_target(
    unit: &Unit<'_>,
    profile: &Profile,
    span: Span,
) -> Result<&'static str, PlanError> {
    let op = BuiltinOp::UserdataRawEqualNumber;
    profile.builtin_target_name(op).ok_or_else(|| {
        error(
            unit,
            Phase::Validate,
            span,
            PlanErrorKind::MissingCatalogEntry {
                name: op.name().into(),
            },
        )
    })
}

pub(super) fn seal<'a>(
    unit: &'a Unit<'a>,
    catalog: &'a HostApiCatalog,
    profile: &'a Profile,
) -> Result<PlannedUnit, PlanError> {
    let root = &unit.chunk().body;
    let mut host = Planner::new(unit, catalog, profile, 0);
    scan_shadowed_builtin_calls(unit, profile)?;
    let [
        init,
        Stmt::LocalFunction {
            span,
            name,
            const_binding: false,
            func,
        },
        finish,
    ] = root.stmts.as_slice()
    else {
        return Err(host.unsupported_stmt(
            root.span,
            "one userdata initializer, callable and terminal invocation",
        ));
    };
    let [param] = func.params.as_slice() else {
        return Err(host.unsupported_stmt(*span, "one userdata parameter"));
    };
    if func.vararg || func.self_param {
        return Err(host.unsupported_stmt(*span, "one fixed userdata parameter"));
    }
    let child = &func.body;
    let [new_table, new_other, store, compare] = child.stmts.as_slice() else {
        return Err(host.unsupported_stmt(child.span, "userdata callable body"));
    };
    let mut uses = Uses {
        unit,
        spans: Vec::new(),
    };
    let (caller, init) = local(&mut host, &mut uses, init, 0, true)?;
    let binding = declare(&mut host, name, 0, BindingKind::Function)?;
    let param = declare(&mut host, param, 1, BindingKind::Param)?;
    host.budget.add_block(profile.caps, child.span, unit)?;
    let (table, new_table) = local(&mut host, &mut uses, new_table, 1, false)?;
    let (other, new_other) = local(&mut host, &mut uses, new_other, 1, true)?;
    // Only these five declarations, in resolver order. Positive syntax below
    // accounts for every name use and allows exactly one dynamic invocation.
    if unit.resolution().bindings.len() != host.budget.bindings as usize {
        return Err(host.unsupported_stmt(*span, "userdata callable binding inventory"));
    }
    let Stmt::Assign {
        targets, values, ..
    } = store
    else {
        return Err(host.unsupported_stmt(stmt_span(store), "userdata numeric store"));
    };
    let ([target], [value]) = (targets.as_slice(), values.exprs.as_slice()) else {
        return Err(host.unsupported_stmt(stmt_span(store), "one userdata store operand"));
    };
    let ast::AssignTarget::Index {
        span: target_span,
        table: base,
        key,
        nav: false,
    } = target
    else {
        return Err(host.unsupported_target(target.span(), "userdata numeric store"));
    };
    let key = index_operands(&mut host, &mut uses, *target_span, base, key, table)?;
    let stored = if uses.is_binding(value, 1, param) {
        uses.binding(&host, value, 1, param)?;
        UserdataOperand::UserdataParam(param)
    } else {
        uses.binding(&host, value, 1, other)?;
        UserdataOperand::UserdataLocal(other)
    };
    let store_span = target.span();
    let store = host.compiler_call(CompilerOp::SetNumberUserdata, store_span)?;

    let (observer, [observed, operand], compare_span) = terminal_call(&host, compare)?;
    uses.global(&host, observer, 1, b"rawequal")?;
    if key != index(&mut host, &mut uses, observed, table)? {
        return Err(
            host.unsupported_expr(observed.span(), "store and observer must use the same key")
        );
    }
    uses.binding(&host, operand, 1, param)?;
    host.budget
        .add_call_site(profile.caps, compare_span, unit)?;
    let target = observer_target(unit, profile, compare_span)?;
    let target = resolve_target(
        catalog,
        profile,
        target,
        compare_span,
        diagnostic_position(unit, observer.span()),
    )?;
    let compare = host.push_call(compare_span, HostOrigin::UserdataCallableObserver, target)?;

    let (callee, [arg], invoke_span) = terminal_call(&host, finish)?;
    uses.binding(&host, callee, 0, binding)?;
    uses.binding(&host, arg, 0, caller)?;
    if uses.spans.len() != unit.resolution().uses.len() {
        return Err(host.unsupported_stmt(root.span, "userdata callable use inventory"));
    }
    let finish_span = stmt_span(finish);
    let finish = host.compiler_call(CompilerOp::ReturnScalar, finish_span)?;

    // Four root statements (including the staged ID) and four child
    // statements/result. The three allocation statements were charged by local().
    for at in [*span, finish_span, finish_span, store_span, compare_span] {
        host.add_instruction(at)?;
    }
    // Exact remaining syntax: declaration and parameter, store and operand,
    // two returns, two calls, their callees, and the root argument.
    for at in [
        *span,
        unit.resolution().bindings[param].span,
        stmt_span(&child.stmts[2]),
        value.span(),
        stmt_span(&child.stmts[3]),
        compare_span,
        observer.span(),
        operand.span(),
        finish_span,
        invoke_span,
        callee.span(),
        arg.span(),
    ] {
        node(&mut host, at)?;
    }
    for at in [store_span, finish_span, *span] {
        // Discarded store result, staged ID, and Core's hidden callable slot.
        host.budget.add_local(profile.caps, at, unit)?;
    }
    let callable = CallablePlan::UserdataBool(UserdataBool {
        binding,
        param,
        caller,
        declaration: *span,
        child_setup: BlockPlan {
            span: child.span,
            stmts: vec![new_table, new_other],
        },
        table,
        key,
        stored,
        store,
        store_span,
        compare,
        compare_span,
        finish,
        finish_span,
    });
    let mut draft = host.into_draft(BlockPlan {
        span: root.span,
        stmts: vec![init],
    });
    check_caps(unit, &draft)?;
    draft.budget.locals -= 1; // Hidden slot belongs to Core, not the frontend builder.
    validate_site_references(unit, &draft, &[])?;
    validate_sites_and_calls(unit, catalog, profile, &draft, Some(&callable))?;
    validate_imports(unit, catalog, profile, &draft)?;
    Ok(PlannedUnit {
        #[cfg(test)]
        profile_id: draft.profile_id,
        #[cfg(test)]
        caps: draft.caps,
        chunk: draft.chunk,
        #[cfg(test)]
        bindings: draft.bindings,
        sites: draft.sites,
        calls: draft.calls,
        budget: draft.budget,
        positions: draft.positions,
        callable: Some(callable),
        _seal: Seal,
    })
}

fn node(host: &mut Planner<'_, '_>, span: Span) -> Result<(), PlanError> {
    host.add_ast(span)?;
    host.add_plan_node(span)
}

fn declare(
    host: &mut Planner<'_, '_>,
    name: &Name,
    owner: u32,
    kind: BindingKind,
) -> Result<BindingId, PlanError> {
    let id = producer::declaration_id(host.unit, name, owner, kind)?;
    if id != host.budget.bindings as usize {
        return Err(host.err(
            name.span,
            PlanErrorKind::LocalDeclarationMismatch { binding: id },
        ));
    }
    host.budget
        .add_binding(host.profile.caps, name.span, host.unit)?;
    Ok(id)
}

fn local(
    host: &mut Planner<'_, '_>,
    uses: &mut Uses<'_>,
    stmt: &Stmt,
    owner: u32,
    userdata: bool,
) -> Result<(BindingId, PlanStmt), PlanError> {
    let Stmt::Local {
        span,
        names,
        values,
    } = stmt
    else {
        return Err(host.unsupported_stmt(stmt_span(stmt), "userdata callable local declaration"));
    };
    let ([name], [value]) = (names.as_slice(), values.exprs.as_slice()) else {
        return Err(host.unsupported_stmt(*span, "one userdata callable local initializer"));
    };
    let value = if userdata {
        host.plan_local_initializer(value)?
    } else {
        host.plan_table_literal(value)?
    };
    if userdata {
        match &value {
            ExprPlan::AllocUserdataLocal { callee_span, .. }
                if host
                    .unit
                    .use_at(*callee_span)
                    .is_some_and(|site| site.binding.is_none() && site.function_id == owner) =>
            {
                uses.record(host, *callee_span)?;
            }
            _ => return Err(host.unsupported_stmt(*span, "bare userdata local initializer")),
        }
    }
    node(host, *span)?;
    host.add_instruction(*span)?;
    let binding = declare(host, &name.name, owner, BindingKind::Local)?;
    Ok((
        binding,
        PlanStmt::Local {
            span: *span,
            binding,
            value,
        },
    ))
}

fn terminal_call<'a, const N: usize>(
    host: &Planner<'_, '_>,
    stmt: &'a Stmt,
) -> Result<(&'a Expr, &'a [Expr; N], Span), PlanError> {
    let refuse = || host.unsupported_stmt(stmt_span(stmt), "one terminal direct call");
    let Stmt::Return { values, .. } = stmt else {
        return Err(refuse());
    };
    let [Expr::SuffixChain { span, base, steps }] = values.exprs.as_slice() else {
        return Err(refuse());
    };
    let [
        Suffix::Call {
            args: Args::List(args),
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return Err(refuse());
    };
    let args = args.exprs.as_slice().try_into().map_err(|_| refuse())?;
    Ok((base, args, *span))
}

fn index(
    host: &mut Planner<'_, '_>,
    uses: &mut Uses<'_>,
    expr: &Expr,
    table: BindingId,
) -> Result<f64, PlanError> {
    let refuse = || {
        host.unsupported_expr(
            expr.span(),
            "numeric literal index of the fresh child table",
        )
    };
    let Expr::SuffixChain { span, base, steps } = expr else {
        return Err(refuse());
    };
    let [
        Suffix::Index {
            key: key @ Expr::Number { .. },
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return Err(refuse());
    };
    index_operands(host, uses, *span, base, key, table)
}

fn index_operands(
    host: &mut Planner<'_, '_>,
    uses: &mut Uses<'_>,
    span: Span,
    base: &Expr,
    key: &Expr,
    table: BindingId,
) -> Result<f64, PlanError> {
    if !matches!(key, Expr::Number { .. }) {
        return Err(host.unsupported_expr(key.span(), "numeric literal userdata key"));
    }
    uses.binding(host, base, 1, table)?;
    node(host, span)?;
    node(host, base.span())?;
    match host.plan_value(key)? {
        ExprPlan::Number { value, .. } if value.is_finite() => Ok(value),
        _ => Err(host.unsupported_expr(key.span(), "finite numeric literal key")),
    }
}

struct Uses<'a> {
    unit: &'a Unit<'a>,
    spans: Vec<Span>,
}

impl Uses<'_> {
    fn is_binding(&self, expr: &Expr, owner: u32, id: BindingId) -> bool {
        matches!(expr, Expr::Name { span, .. }
            if self.unit.use_at(*span).is_some_and(|site| site.binding == Some(id) && site.function_id == owner)
                && self.unit.resolution().bindings[id].function_id == owner
                && binding_visible_at(self.unit, id, span.start) == Ok(true))
    }

    fn binding(
        &mut self,
        host: &Planner<'_, '_>,
        expr: &Expr,
        owner: u32,
        id: BindingId,
    ) -> Result<(), PlanError> {
        if !self.is_binding(expr, owner, id) {
            return Err(
                host.unsupported_expr(expr.span(), "expected a visible callable-local operand")
            );
        }
        self.record(host, expr.span())
    }

    fn global(
        &mut self,
        host: &Planner<'_, '_>,
        expr: &Expr,
        owner: u32,
        spelling: &[u8],
    ) -> Result<(), PlanError> {
        if !matches!(expr, Expr::Name { span, name } if name.bytes == spelling
            && self.unit.use_at(*span).is_some_and(|site| site.binding.is_none() && site.function_id == owner))
        {
            return Err(
                host.unsupported_expr(expr.span(), "expected the unshadowed userdata observer")
            );
        }
        self.record(host, expr.span())
    }

    fn record(&mut self, host: &Planner<'_, '_>, span: Span) -> Result<(), PlanError> {
        if self.spans.contains(&span) {
            return Err(host.unsupported_expr(span, "duplicate callable operand"));
        }
        self.spans.push(span);
        Ok(())
    }
}
