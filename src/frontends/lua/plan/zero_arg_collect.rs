//! Source seal for the first production zero-argument collecting function.
//!
//! The admitted source declares exactly one named lexical local function with
//! no guest parameters, varargs or captures. Its body is exactly an unshadowed
//! `collectgarbage('collect')` statement followed by one finite unsuffixed
//! decimal token return. The chunk's complete terminal return invokes that
//! resolved lexical binding with no arguments.
//!
//! The caller keeps its existing sealed table-building prefix and `do` lifetime
//! boundaries. At the call it packs the exact visible caller table bindings into
//! one internal Core Array and passes that packet to the child as the child's
//! one parameter. The child hands the Array straight to the existing ordinary
//! collection adapter and returns the finite Float. The packet is compiler
//! owned: it is not a guest argument, a global, or an ambient root side channel.

use super::*;
use ast::{Expr, Span, Stmt};
use resolve::BindingKind;

/// The sealed form of one zero-argument collecting function value call.
#[derive(Debug)]
pub(crate) struct ZeroArgCollect {
    /// Resolver binding of the caller's lexical function local.
    pub lexical: BindingId,
    /// Span of the whole `local function` statement.
    pub declaration: Span,
    /// Span of the declared lexical name.
    pub name_span: Span,
    /// Span of the caller's callee name use in the terminal return.
    pub call_span: Span,
    /// Host call site of the child-owned ordinary collection.
    pub collect_site: SiteId,
    pub collect_call: HostCallId,
    /// Span of the whole `collectgarbage('collect')` call expression.
    pub collect_span: Span,
    /// Span of the `collectgarbage` name in the child body.
    pub callee_span: Span,
    /// Span of the literal mode argument in the child body.
    pub arg_span: Span,
    /// Exact visible caller table bindings at the call.
    pub roots: Vec<BindingId>,
    /// The finite decimal value the child returns.
    pub value: f64,
    pub value_span: Span,
    /// Caller's `ReturnScalar` compiler call.
    pub finish: HostCallId,
    pub finish_span: Span,
}

/// Route selector. It is deliberately structural: the resolver identity, the
/// zero parameter count and the terminal return shape are what make this path
/// distinct from the producer and userdata seals.
pub(super) fn has_shape(unit: &Unit<'_>) -> bool {
    let stmts = &unit.chunk().body.stmts;
    let Some(Stmt::LocalFunction { func, .. }) = stmts
        .iter()
        .find(|stmt| matches!(stmt, Stmt::LocalFunction { .. }))
    else {
        return false;
    };
    if stmts
        .iter()
        .filter(|stmt| matches!(stmt, Stmt::LocalFunction { .. }))
        .count()
        != 1
    {
        return false;
    }
    if !func.params.is_empty() || func.vararg || func.self_param {
        return false;
    }
    matches!(stmts.last(), Some(Stmt::Return { values, .. })
        if matches!(values.exprs.as_slice(), [Expr::SuffixChain { base, .. }]
            if matches!(base.as_ref(), Expr::Name { .. })))
}

pub(super) fn seal<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    let (draft, callable) = build(unit, catalog, profile)?;
    validate(unit, catalog, profile, draft, callable)
}

fn build<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<(PlanDraft<'u>, CallablePlan), PlanError> {
    let chunk = &unit.chunk().body;
    let declaration = chunk
        .stmts
        .iter()
        .position(|stmt| matches!(stmt, Stmt::LocalFunction { .. }))
        .expect("has_shape found the declaration");
    let Stmt::LocalFunction {
        span,
        name,
        const_binding,
        func,
    } = &chunk.stmts[declaration]
    else {
        unreachable!("position matched a local function")
    };
    if *const_binding {
        return Err(unsupported(
            unit,
            Phase::Plan,
            *span,
            "const local function",
        ));
    }
    // The function value call is the complete terminal return. There is no
    // statement between the declaration and that return.
    if chunk.stmts.len() != declaration + 2 {
        return Err(unsupported(
            unit,
            Phase::Plan,
            *span,
            "zero-argument collect function tail",
        ));
    }
    let Stmt::Return {
        span: return_span,
        values,
    } = &chunk.stmts[declaration + 1]
    else {
        return Err(unsupported(
            unit,
            Phase::Plan,
            stmt_span(&chunk.stmts[declaration + 1]),
            "terminal lexical call return",
        ));
    };
    if func.params.len() != 0 || func.vararg || func.self_param {
        return Err(unsupported(
            unit,
            Phase::Plan,
            *span,
            "zero-parameter collect function",
        ));
    }

    let body = &func.body.stmts;
    let [collect_stmt, return_stmt] = body.as_slice() else {
        return Err(unsupported(
            unit,
            Phase::Plan,
            func.body.span,
            "collect then finite decimal return",
        ));
    };
    let (collect_span, callee_span, arg_span) = child_collect_call(unit, profile, collect_stmt)?;
    let (value, value_span) = child_decimal_return(unit, return_stmt)?;

    let [call_expr] = values.exprs.as_slice() else {
        return Err(unsupported(
            unit,
            Phase::Plan,
            return_value_span(return_span, values),
            "one terminal lexical call",
        ));
    };
    let (call_expr_span, call_span, _call_name, call_args) = direct_call_parts(call_expr)
        .ok_or_else(|| unsupported(unit, Phase::Plan, call_expr.span(), "terminal lexical call"))?;
    let callable = producer::declaration_id(unit, name, 0, BindingKind::Function)?;
    let call_use = unit.use_at(call_span).ok_or_else(|| {
        error(
            unit,
            Phase::Plan,
            call_span,
            PlanErrorKind::ForeignBinding { binding: callable },
        )
    })?;
    if call_use.binding != Some(callable) || call_use.function_id != 0 {
        return Err(error(
            unit,
            Phase::Plan,
            call_span,
            PlanErrorKind::UnsupportedCall {
                shape: "terminal call to the declared lexical function",
            },
        ));
    }
    if call_args.len() != 0 {
        return Err(error(
            unit,
            Phase::Plan,
            call_expr_span,
            PlanErrorKind::WrongArity {
                expected: 0,
                actual: call_args.len(),
            },
        ));
    }

    // The terminal call is now proven to be the declared lexical binding's
    // direct zero-argument call. Exempt exactly that callee from the builtin
    // shadow classification; the prefix and the child body stay covered.
    scan_shadowed_builtin_calls_except(unit, profile, Some(call_span))?;

    validate_prefix_shape(unit, &chunk.stmts[..declaration], Phase::Plan)?;

    let mut host = Planner::new(
        unit,
        catalog,
        profile,
        profile.caps.collection_roots.min(S1A_ROOT_SLOTS),
    );
    host.scopes.push(Vec::new());
    let prefix = BlockPlan {
        span: chunk.span,
        stmts: chunk.stmts[..declaration]
            .iter()
            .map(|stmt| host.plan_stmt(stmt, false, false))
            .collect::<Result<_, _>>()?,
    };
    // The straight-line prefix has no conditional owner for the shared ignored
    // slot, but the same declaration proof the general seal runs is applied
    // here so a future widening cannot bypass it.
    validate_ignored_slot_declaration(unit, &prefix, Phase::Plan)?;

    // One lexical function binding plus the exact declaration and body nodes.
    host.budget.add_binding(profile.caps, *span, unit)?;
    for span in [
        *span,
        name.span,
        stmt_span(collect_stmt),
        callee_span,
        arg_span,
        stmt_span(return_stmt),
        value_span,
        *return_span,
        call_span,
    ] {
        host.add_ast(span)?;
        host.add_plan_node(span)?;
    }

    // The caller's roots are exactly the table bindings visible at the call
    // after expired `do` locals have dropped out. Scalar locals are guest
    // values with no heap object; userdata handles would need a live root the
    // ordinary adapter cannot receive.
    let roots = live_table_roots(unit, &host.bindings, call_span.start)?;
    let root_count = u32::try_from(roots.len()).unwrap_or(u32::MAX);
    let root_limit = profile.caps.collection_roots.min(S1A_ROOT_SLOTS);
    if root_count > root_limit {
        return Err(cap_error(
            unit,
            "collection_roots",
            root_count,
            root_limit,
            call_span,
        ));
    }

    // Two generated source call sites: the child's ordinary collection and the
    // caller's lexical function value call.
    host.budget
        .add_call_site(profile.caps, collect_span, unit)?;
    host.budget.add_call_site(profile.caps, call_span, unit)?;

    let collect_site = u32::try_from(host.sites.len()).unwrap_or(u32::MAX);
    let position = diagnostic_position(unit, callee_span);
    let target = resolve_target(
        catalog,
        profile,
        "lua_internal::collect",
        callee_span,
        position,
    )?;
    let collect_call = host.push_call(collect_span, HostOrigin::Source(collect_site), target)?;
    let args = vec![ExprPlan::String {
        span: arg_span,
        value: "collect".to_string(),
    }];
    host.sites.push(SitePlan {
        id: collect_site,
        span: collect_span,
        callee_span,
        line: position.line,
        column: position.column,
        origin: SiteOrigin::CallStatement,
        call: collect_call,
        callee: ExprPlan::GlobalName {
            span: callee_span,
            name: "collectgarbage".to_string(),
        },
        args,
        decision: SiteDecision::Admit(BuiltinOp::CollectGarbageCollect),
        roots: roots.clone(),
    });

    // Child collection statement, caller lexical/roots/result statements and
    // the terminal scalar return are one instruction each. The caller's
    // lexical slot is the function binding local already charged above; the
    // roots, result, child parameter and child discard are four more.
    for span in [collect_span, *span, *span, call_span, *return_span] {
        host.add_instruction(span)?;
    }
    for span in [collect_span, call_span, call_span, collect_span] {
        host.budget.add_local(profile.caps, span, unit)?;
    }
    let finish = host.compiler_call(CompilerOp::ReturnScalar, *return_span)?;

    let plan = ZeroArgCollect {
        lexical: callable,
        declaration: *span,
        name_span: name.span,
        call_span,
        collect_site,
        collect_call,
        collect_span,
        callee_span,
        arg_span,
        roots,
        value,
        value_span,
        finish,
        finish_span: *return_span,
    };
    let draft = host.into_draft(prefix);
    Ok((draft, CallablePlan::ZeroArgCollect(plan)))
}

// The terminal return's finish call is the fifth instruction above.

fn validate(
    unit: &Unit<'_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    mut draft: PlanDraft<'_>,
    callable: CallablePlan,
) -> Result<PlannedUnit, PlanError> {
    let CallablePlan::ZeroArgCollect(plan) = &callable else {
        unreachable!("this seal only builds one callable kind")
    };
    validate_bindings(unit, &draft, BindingCoverage::Prefix)?;
    let declaration_index = unit
        .chunk()
        .body
        .stmts
        .iter()
        .position(
            |stmt| matches!(stmt, Stmt::LocalFunction { span, .. } if *span == plan.declaration),
        )
        .ok_or_else(|| {
            error(
                unit,
                Phase::Validate,
                plan.declaration,
                PlanErrorKind::UnsupportedStatement {
                    shape: "zero-argument collect function declaration",
                },
            )
        })?;
    validate_prefix_shape(
        unit,
        &unit.chunk().body.stmts[..declaration_index],
        Phase::Validate,
    )?;
    validate_ignored_slot_declaration(unit, &draft.chunk, Phase::Validate)?;
    let resolved = &unit.resolution().bindings;
    let expected_bindings = u32::try_from(resolved.len()).unwrap_or(u32::MAX);
    if draft.budget.bindings != expected_bindings {
        return Err(error(
            unit,
            Phase::Validate,
            draft.chunk.span,
            PlanErrorKind::BudgetMismatch {
                counter: "bindings",
                planned: draft.budget.bindings,
                actual: expected_bindings,
            },
        ));
    }
    if !matches!(
        resolved.get(plan.lexical),
        Some(binding)
            if binding.span == plan.name_span
                && binding.function_id == 0
                && binding.kind == BindingKind::Function
                && !binding.const_binding
    ) {
        return Err(error(
            unit,
            Phase::Validate,
            plan.declaration,
            PlanErrorKind::ForeignBinding {
                binding: plan.lexical,
            },
        ));
    }

    let child = ExprPlan::Call {
        span: plan.collect_span,
        site: plan.collect_site,
    };
    validate_site_references(unit, &draft, std::slice::from_ref(&child))?;
    validate_sites_and_calls(unit, catalog, profile, &draft, Some(&callable))?;
    validate_imports(unit, catalog, profile, &draft)?;

    let mut ast_shape = Vec::new();
    for stmt in &unit.chunk().body.stmts[..unit.chunk().body.stmts.len() - 2] {
        ast_block_shape(
            &ast::Block {
                span: unit.chunk().body.span,
                stmts: vec![stmt.clone()],
            },
            &mut ast_shape,
        );
    }
    let mut plan_shape = Vec::new();
    plan_block_shape(&draft.chunk, &draft, &mut plan_shape)?;
    validate_shape(unit, &ast_shape, &plan_shape)?;

    // Core materializes one hidden callable slot for the function value binding.
    // Charge it against the complete frame cap, then drop it before emission,
    // whose local count is the frontend-owned slot total.
    draft.budget.locals = draft.budget.locals.saturating_add(1);
    check_caps(unit, &draft)?;
    draft.budget.locals = draft.budget.locals.saturating_sub(1);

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

impl ZeroArgCollect {
    /// Re-derive the call binding, child body, operations and caller root set,
    /// then mark the two host calls in plan order.
    pub(super) fn validate_calls(
        &self,
        unit: &Unit<'_>,
        draft: &PlanDraft<'_>,
        next: &mut usize,
        profile: &Profile,
    ) -> Result<(), PlanError> {
        let uses = &unit.resolution().uses;
        let matching: Vec<_> = uses
            .iter()
            .filter(|site| site.binding == Some(self.lexical))
            .collect();
        if !matches!(matching.as_slice(), [site] if site.span == self.call_span && site.function_id == 0)
        {
            return Err(error(
                unit,
                Phase::Validate,
                self.declaration,
                PlanErrorKind::UnsupportedCall {
                    shape: "one terminal call to the declared lexical function",
                },
            ));
        }

        let Stmt::LocalFunction {
            span,
            func,
            const_binding,
            ..
        } = unit
            .chunk()
            .body
            .stmts
            .iter()
            .find(|stmt| matches!(stmt, Stmt::LocalFunction { span, .. } if *span == self.declaration))
            .ok_or_else(|| {
                error(
                    unit,
                    Phase::Validate,
                    self.declaration,
                    PlanErrorKind::UnsupportedStatement {
                        shape: "zero-argument collect function declaration",
                    },
                )
            })?
        else {
            unreachable!("matched a local function")
        };
        if *const_binding || func.params.len() != 0 || func.vararg || func.self_param {
            return Err(error(
                unit,
                Phase::Validate,
                *span,
                PlanErrorKind::UnsupportedStatement {
                    shape: "zero-parameter collect function",
                },
            ));
        }
        let [collect_stmt, return_stmt] = func.body.stmts.as_slice() else {
            return Err(error(
                unit,
                Phase::Validate,
                func.body.span,
                PlanErrorKind::UnsupportedStatement {
                    shape: "collect then finite decimal return",
                },
            ));
        };
        let (collect_span, callee_span, arg_span) = child_collect_call(unit, profile, collect_stmt)
            .map_err(|mut error| {
                error.phase = Phase::Validate;
                error
            })?;
        let (value, value_span) =
            child_decimal_return(unit, return_stmt).map_err(|mut error| {
                error.phase = Phase::Validate;
                error
            })?;
        if collect_span != self.collect_span
            || callee_span != self.callee_span
            || arg_span != self.arg_span
            || value_span != self.value_span
        {
            return Err(error(
                unit,
                Phase::Validate,
                collect_span,
                PlanErrorKind::ShapeMismatch {
                    ast_shape: "the sealed collect call and decimal return".into(),
                    plan_shape: format!(
                        "collect {:?} value bits {:#x}",
                        collect_span,
                        value.to_bits()
                    ),
                },
            ));
        }
        if value.to_bits() != self.value.to_bits() {
            return Err(error(
                unit,
                Phase::Validate,
                value_span,
                PlanErrorKind::ShapeMismatch {
                    ast_shape: "finite decimal number literal return value".into(),
                    plan_shape: format!("planned payload {value:?} bits {:#x}", value.to_bits()),
                },
            ));
        }

        let live = live_table_roots(unit, &draft.bindings, self.call_span.start).map_err(
            |mut error| {
                error.phase = Phase::Validate;
                error
            },
        )?;
        if live != self.roots {
            let kind = self.roots.iter().find(|root| !live.contains(root)).map_or(
                PlanErrorKind::WrongRoots {
                    site: self.collect_site,
                },
                |binding| PlanErrorKind::RootNotLive {
                    site: self.collect_site,
                    binding: *binding,
                },
            );
            return Err(error(unit, Phase::Validate, self.call_span, kind));
        }
        let limit = draft.caps.collection_roots.min(S1A_ROOT_SLOTS);
        let count = u32::try_from(self.roots.len()).unwrap_or(u32::MAX);
        if count > limit {
            return Err(cap_error(
                unit,
                "collection_roots",
                count,
                limit,
                self.call_span,
            ));
        }

        // Bind the sealed operation to the checked site record before marking.
        // Emission consumes only this site's call, so the AST re-read above is
        // the one semantic proof from source to emission: the site must carry
        // exactly the re-read operation, callee, single literal argument,
        // roots and paired host call. Each comparison runs here, in plan
        // order, so a forged draft is refused by the nearest check.
        let site = draft
            .sites
            .get(self.collect_site as usize)
            .filter(|site| site.id == self.collect_site)
            .ok_or_else(|| {
                error(
                    unit,
                    Phase::Validate,
                    self.collect_span,
                    PlanErrorKind::OutOfRangeReference {
                        what: "site",
                        value: u64::from(self.collect_site),
                        len: draft.sites.len() as u32,
                    },
                )
            })?;
        if site.decision != SiteDecision::Admit(BuiltinOp::CollectGarbageCollect) {
            return Err(error(
                unit,
                Phase::Validate,
                collect_span,
                PlanErrorKind::ShapeMismatch {
                    ast_shape: "collectgarbage('collect') operation".into(),
                    plan_shape: format!("{:?}", site.decision),
                },
            ));
        }
        if site.origin != SiteOrigin::CallStatement {
            return Err(error(
                unit,
                Phase::Validate,
                collect_span,
                PlanErrorKind::ShapeMismatch {
                    ast_shape: "collectgarbage('collect') call statement".into(),
                    plan_shape: format!("{:?}", site.origin),
                },
            ));
        }
        if site.span != collect_span {
            return Err(error(
                unit,
                Phase::Validate,
                collect_span,
                PlanErrorKind::ShapeMismatch {
                    ast_shape: format!("collect call {collect_span:?}"),
                    plan_shape: format!("site call {:?}", site.span),
                },
            ));
        }
        if site.callee_span != callee_span {
            return Err(error(
                unit,
                Phase::Validate,
                collect_span,
                PlanErrorKind::ShapeMismatch {
                    ast_shape: format!("collect callee name {callee_span:?}"),
                    plan_shape: format!("site callee name {:?}", site.callee_span),
                },
            ));
        }
        let expected_callee = ExprPlan::GlobalName {
            span: callee_span,
            name: "collectgarbage".to_string(),
        };
        if site.callee != expected_callee {
            return Err(error(
                unit,
                Phase::Validate,
                collect_span,
                PlanErrorKind::ShapeMismatch {
                    ast_shape: "collectgarbage('collect') callee".into(),
                    plan_shape: format!("{:?}", site.callee),
                },
            ));
        }
        let expected_args = [ExprPlan::String {
            span: arg_span,
            value: "collect".to_string(),
        }];
        if site.args.as_slice() != expected_args {
            return Err(error(
                unit,
                Phase::Validate,
                collect_span,
                PlanErrorKind::ShapeMismatch {
                    ast_shape: "collectgarbage('collect') argument".into(),
                    plan_shape: format!("{:?}", site.args),
                },
            ));
        }
        if site.roots != self.roots {
            let kind = site.roots.iter().find(|root| !live.contains(root)).map_or(
                PlanErrorKind::WrongRoots {
                    site: self.collect_site,
                },
                |binding| PlanErrorKind::RootNotLive {
                    site: self.collect_site,
                    binding: *binding,
                },
            );
            return Err(error(unit, Phase::Validate, self.call_span, kind));
        }
        if site.call != self.collect_call {
            return Err(error(
                unit,
                Phase::Validate,
                self.collect_span,
                PlanErrorKind::CallOwnerMismatch {
                    call: self.collect_call,
                },
            ));
        }

        mark_source_call(
            unit,
            draft,
            next,
            self.collect_site,
            self.collect_span,
            SiteOrigin::CallStatement,
        )?;
        mark_call(
            unit,
            draft,
            next,
            self.finish,
            HostOrigin::Compiler(CompilerOp::ReturnScalar),
            self.finish_span,
        )
    }
}

pub(super) fn child_collect_call(
    unit: &Unit<'_>,
    profile: &Profile,
    stmt: &Stmt,
) -> Result<(Span, Span, Span), PlanError> {
    let Stmt::Call { call, .. } = stmt else {
        return Err(unsupported(
            unit,
            Phase::Plan,
            stmt_span(stmt),
            "collect call statement",
        ));
    };
    let (call_span, callee_span, name, args) = direct_call_parts(call)
        .ok_or_else(|| unsupported(unit, Phase::Plan, call.span(), "collect call expression"))?;
    if std::str::from_utf8(&name.bytes) != Ok("collectgarbage") {
        return Err(unsupported(
            unit,
            Phase::Plan,
            callee_span,
            "unshadowed collectgarbage('collect')",
        ));
    }
    let Some(use_site) = unit.use_at(callee_span) else {
        return Err(error(
            unit,
            Phase::Plan,
            callee_span,
            PlanErrorKind::ForeignBinding {
                binding: usize::MAX,
            },
        ));
    };
    if use_site.binding.is_some() {
        return Err(error(
            unit,
            Phase::Plan,
            callee_span,
            PlanErrorKind::ShadowedBuiltin {
                spelling: "collectgarbage".to_string(),
                binding: use_site.binding.unwrap_or(usize::MAX),
            },
        ));
    }
    if profile
        .builtin_with_mode("collectgarbage", Some("collect"))
        .is_none()
    {
        return Err(unsupported(
            unit,
            Phase::Plan,
            callee_span,
            "collectgarbage('collect') profile rule",
        ));
    }
    let [
        Expr::String {
            span: arg_span,
            bytes,
        },
    ] = args
    else {
        return Err(unsupported(
            unit,
            Phase::Plan,
            call_span,
            "collectgarbage('collect') literal mode",
        ));
    };
    if bytes.as_slice() != b"collect" {
        return Err(unsupported(
            unit,
            Phase::Plan,
            *arg_span,
            "collectgarbage mode",
        ));
    }
    Ok((call_span, callee_span, *arg_span))
}

pub(super) fn child_decimal_return(unit: &Unit<'_>, stmt: &Stmt) -> Result<(f64, Span), PlanError> {
    let Stmt::Return { span, values } = stmt else {
        return Err(unsupported(
            unit,
            Phase::Plan,
            stmt_span(stmt),
            "finite decimal return statement",
        ));
    };
    let [
        Expr::Number {
            span: value_span,
            raw,
            kind,
        },
    ] = values.exprs.as_slice()
    else {
        return Err(unsupported(
            unit,
            Phase::Plan,
            *span,
            "one finite decimal return token",
        ));
    };
    if !matches!(kind, ast::NumberKind::Integer | ast::NumberKind::Float) {
        return Err(unsupported(
            unit,
            Phase::Plan,
            *value_span,
            "non-decimal number literal",
        ));
    }
    let value = raw
        .parse::<f64>()
        .map_err(|_| unsupported(unit, Phase::Plan, *value_span, "unparseable number literal"))?;
    if !value.is_finite() {
        return Err(unsupported(
            unit,
            Phase::Plan,
            *value_span,
            "non-finite number literal",
        ));
    }
    Ok((value, *value_span))
}

pub(super) fn direct_call_parts<'a>(
    expr: &'a Expr,
) -> Option<(Span, Span, &'a ast::Name, &'a [Expr])> {
    let Expr::SuffixChain { span, base, steps } = expr else {
        return None;
    };
    let Expr::Name {
        span: callee_span,
        name,
    } = base.as_ref()
    else {
        return None;
    };
    let [
        ast::Suffix::Call {
            args: ast::Args::List(list),
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    Some((*span, *callee_span, name, &list.exprs))
}

/// The zero-argument path keeps a straight-line table-building prefix with
/// `do` lifetime boundaries. Unlike the producer's one-armed prefix it does
/// not admit a conditional: an `if` body owns its own emit buffer, so a
/// discarded value on the fall-through path would assign a slot that path
/// never declared. `while` and every `for` are refused for the same
/// straight-line reason. The walk descends through `do` so a nested branch
/// is refused at its own span.
pub(super) fn validate_prefix_shape(
    unit: &Unit<'_>,
    stmts: &[Stmt],
    phase: Phase,
) -> Result<(), PlanError> {
    for stmt in stmts {
        match stmt {
            Stmt::Do { body, .. } => validate_prefix_shape(unit, &body.stmts, phase)?,
            Stmt::If { span, .. } => {
                return Err(unsupported(
                    unit,
                    phase,
                    *span,
                    "if in zero-argument collect prefix",
                ));
            }
            Stmt::While { span, .. } => {
                return Err(unsupported(
                    unit,
                    phase,
                    *span,
                    "while in zero-argument collect prefix",
                ));
            }
            Stmt::Repeat { span, .. } => {
                return Err(unsupported(
                    unit,
                    phase,
                    *span,
                    "repeat in zero-argument collect prefix",
                ));
            }
            Stmt::NumericFor { span, .. } => {
                return Err(unsupported(
                    unit,
                    phase,
                    *span,
                    "numeric for in zero-argument collect prefix",
                ));
            }
            Stmt::GenericFor { span, .. } => {
                return Err(unsupported(
                    unit,
                    phase,
                    *span,
                    "generic for in zero-argument collect prefix",
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

pub(super) fn live_table_roots(
    unit: &Unit<'_>,
    bindings: &[BindingPlan],
    at: u32,
) -> Result<Vec<BindingId>, PlanError> {
    let visible = visible_binding_ids(unit, bindings, at)?;
    if let Some(&handle) = visible
        .iter()
        .find(|&&id| bindings[id].kind == BindingKindPlan::UserdataLocal)
    {
        return Err(error(
            unit,
            Phase::Plan,
            bindings[handle].decl_span,
            PlanErrorKind::UnsupportedCall {
                shape: "collection requires userdata locals to be out of scope",
            },
        ));
    }
    Ok(visible
        .into_iter()
        .filter(|&id| bindings[id].kind.is_table())
        .collect())
}

pub(super) fn unsupported(
    unit: &Unit<'_>,
    phase: Phase,
    span: Span,
    shape: &'static str,
) -> PlanError {
    error(
        unit,
        phase,
        span,
        PlanErrorKind::UnsupportedStatement { shape },
    )
}

fn return_value_span(span: &Span, values: &ast::ExprList) -> Span {
    values
        .exprs
        .first()
        .map(|expr| expr.span())
        .unwrap_or(*span)
}

/// Test-only draft mutation: keep the root count and every shape/ledger gate,
/// but replace one needed live caller root with the expiry-dropped `do` local.
/// The seal must re-derive the live set at the call and refuse at Validate.
#[cfg(test)]
pub(crate) fn seal_with_stale_root<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    let (mut draft, mut callable) = build(unit, catalog, profile)?;
    let CallablePlan::ZeroArgCollect(plan) = &callable else {
        unreachable!("this seal only builds one callable kind")
    };
    let site = plan.collect_site as usize;
    let needed = draft.sites[site]
        .roots
        .len()
        .checked_sub(1)
        .expect("the fixture has at least one caller root");
    let stale = draft
        .bindings
        .len()
        .checked_sub(1)
        .expect("the fixture has one expired do local");
    assert_ne!(
        draft.sites[site].roots[needed], stale,
        "the stale binding must replace a live root"
    );
    draft.sites[site].roots[needed] = stale;
    if let CallablePlan::ZeroArgCollect(plan) = &mut callable {
        plan.roots = draft.sites[site].roots.clone();
    }
    validate(unit, catalog, profile, draft, callable)
}

/// Test-only draft mutation: keep every shape, root and ledger gate, but
/// relabel the checked site's decision as the count mode while the child
/// statement still spells `collectgarbage('collect')`. The seal's own AST
/// re-read must refuse the operation mismatch before the shared site pass.
#[cfg(test)]
pub(crate) fn seal_with_forged_site_operation<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    let (mut draft, callable) = build(unit, catalog, profile)?;
    let collect_site = match &callable {
        CallablePlan::ZeroArgCollect(plan) => plan.collect_site,
        _ => unreachable!("this seal only builds one callable kind"),
    };
    draft.sites[collect_site as usize].decision =
        SiteDecision::Admit(BuiltinOp::CollectGarbageCount);
    validate(unit, catalog, profile, draft, callable)
}

/// Test-only draft mutation: keep the decision, spans and ledger intact but
/// change the checked site's callee name. The AST re-read still proves the
/// `collectgarbage` use, so the seal must refuse the forged callee itself.
#[cfg(test)]
pub(crate) fn seal_with_forged_site_callee<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    let (mut draft, callable) = build(unit, catalog, profile)?;
    let collect_site = match &callable {
        CallablePlan::ZeroArgCollect(plan) => plan.collect_site,
        _ => unreachable!("this seal only builds one callable kind"),
    };
    let site = &mut draft.sites[collect_site as usize];
    site.callee = ExprPlan::GlobalName {
        span: site.callee_span,
        name: "rawlen".to_string(),
    };
    validate(unit, catalog, profile, draft, callable)
}

/// Test-only draft mutation: keep the callee, spans and ledger intact but
/// change the checked site's single literal argument to the count mode. The
/// seal must compare the argument against its own re-read AST literal.
#[cfg(test)]
pub(crate) fn seal_with_forged_site_argument<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    let (mut draft, callable) = build(unit, catalog, profile)?;
    let collect_site = match &callable {
        CallablePlan::ZeroArgCollect(plan) => plan.collect_site,
        _ => unreachable!("this seal only builds one callable kind"),
    };
    let site = &mut draft.sites[collect_site as usize];
    let arg_span = site.args[0].span();
    site.args[0] = ExprPlan::String {
        span: arg_span,
        value: "count".to_string(),
    };
    validate(unit, catalog, profile, draft, callable)
}

/// Test-only draft mutation: keep every shape, root and ledger gate, but point
/// the sealed collect operation at the caller's finish call while the checked
/// site record still names the child collection. The seal must bind both
/// identifiers and refuse at Validate instead of letting emission disagree.
#[cfg(test)]
pub(crate) fn seal_with_swapped_collect_call<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    let (draft, mut callable) = build(unit, catalog, profile)?;
    if let CallablePlan::ZeroArgCollect(plan) = &mut callable {
        plan.collect_call = plan.finish;
    } else {
        unreachable!("this seal only builds one callable kind")
    }
    validate(unit, catalog, profile, draft, callable)
}
