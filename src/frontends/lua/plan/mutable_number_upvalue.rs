//! Full positive recognition; no new diagnostics for nonmatching sources.
use super::super::host_owner::mutable_number_upvalue as hosts;
use super::zero_arg_collect::direct_call_parts;
use super::*;
use ast::{AssignTarget, BinOp, BinStep, Expr, NumberKind, Span, Stmt};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) lines: [Span; 10],
    roles: [BindingId; 4],
    budget: Budget,
}

fn local<'a>(unit: &Unit<'_>, stmt: &'a Stmt) -> Option<(BindingId, &'a Expr)> {
    let Stmt::Local { names, values, .. } = stmt else {
        return None;
    };
    let ([name], [value]) = (names.as_slice(), values.exprs.as_slice()) else {
        return None;
    };
    let id = unit.resolution().bindings.iter().position(|b| {
        b.span == name.name.span && b.kind == resolve::BindingKind::Local && !b.const_binding
    })?;
    Some((id, value))
}

fn var(unit: &Unit<'_>, expr: &Expr, id: BindingId) -> bool {
    matches!(expr, Expr::Name { .. }) && bound(unit, expr.span(), id)
}

fn bound(unit: &Unit<'_>, span: Span, id: BindingId) -> bool {
    unit.use_at(span)
        .is_some_and(|site| site.binding == Some(id))
}

fn write(stmt: &Stmt) -> Option<(&AssignTarget, &Expr)> {
    let Stmt::Assign {
        targets, values, ..
    } = stmt
    else {
        return None;
    };
    let ([target], [value]) = (targets.as_slice(), values.exprs.as_slice()) else {
        return None;
    };
    Some((target, value))
}
fn ret(stmt: &Stmt) -> Option<&Expr> {
    let Stmt::Return { values, .. } = stmt else {
        return None;
    };
    let [value] = values.exprs.as_slice() else {
        return None;
    };
    Some(value)
}
fn collect(unit: &Unit<'_>, stmt: &Stmt, root: u32) -> bool {
    let Stmt::Call { call, .. } = stmt else {
        return false;
    };
    matches!(direct_call_parts(call), Some((_, base, name, [Expr::String { bytes, .. }]))
        if name.is("collectgarbage") && bytes == b"collect" && unit.use_at(base)
            .is_some_and(|u| u.binding.is_none() && u.function_id == root))
}

fn addends(expr: &Expr) -> Option<(&Expr, &Expr)> {
    let Expr::BinaryChain { base, steps, .. } = expr else {
        return None;
    };
    let [
        BinStep {
            op: BinOp::Add,
            expr,
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    Some((base, expr))
}

fn one(expr: &Expr) -> bool {
    matches!(expr, Expr::Number { raw, kind: NumberKind::Integer, .. } if raw == "1")
}

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let [n, f, a, g1, b, clear, g2, result] = unit.chunk().body.stmts.as_slice() else {
        return None;
    };
    let (n_id, initial) = local(unit, n)?;
    let (f_id, closure) = local(unit, f)?;
    let (a_id, first) = local(unit, a)?;
    let (b_id, second) = local(unit, b)?;
    let Expr::Function { body, .. } = closure else {
        return None;
    };
    let [update, read] = body.body.stmts.as_slice() else {
        return None;
    };
    let (AssignTarget::Name(target), replacement) = write(update)? else {
        return None;
    };
    let (sample, step) = addends(replacement)?;
    let readback = ret(read)?;
    let (left, right) = addends(ret(result)?)?;
    let roles = [n_id, f_id, a_id, b_id];
    let bindings = &unit.resolution().bindings;
    let root = bindings[n_id].function_id;
    let child = unit.use_at(target.span)?.function_id;
    let in_child = |span| {
        unit.use_at(span)
            .is_some_and(|site| site.function_id == child)
    };
    let invokes_f = |e| {
        matches!(direct_call_parts(e), Some((_, base, _, []))
        if unit.use_at(base).is_some_and(|u| u.binding == Some(f_id) && u.function_id == root))
    };
    if bindings.len() != roles.len()
        || roles
            .iter()
            .enumerate()
            .any(|(i, id)| roles[..i].contains(id) || bindings[*id].function_id != root)
        || !body.params.is_empty()
        || body.vararg
        || body.self_param
        || child == root
        || ![target.span, sample.span(), readback.span()]
            .into_iter()
            .all(in_child)
        || !one(initial)
        || !one(step)
        || !bound(unit, target.span, n_id)
        || !var(unit, sample, n_id)
        || !var(unit, readback, n_id)
        || !invokes_f(first)
        || !invokes_f(second)
        || !collect(unit, g1, root)
        || !collect(unit, g2, root)
        || !matches!(write(clear)?, (AssignTarget::Name(name), Expr::Nil { .. }) if bound(unit, name.span, f_id))
        || !var(unit, left, a_id)
        || !var(unit, right, b_id)
    {
        return None;
    }
    Some(Witness {
        lines: [
            initial.span(),
            closure.span(),
            stmt_span(update),
            readback.span(),
            first.span(),
            stmt_span(g1),
            second.span(),
            stmt_span(clear),
            stmt_span(g2),
            stmt_span(result),
        ],
        roles,
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 2,
            bindings: 4,
            call_sites: 4,
            host_calls: 5,
            ast_nodes: 38,
            plan_nodes: 38,
            locals: 8,
            instructions: 11,
        },
    })
}

fn overrides(private: &HostApiCatalog) -> [(&'static str, &HostApiCatalog, HostTargetSpec); 5] {
    hosts::specs().map(|(name, params, return_type)| {
        (
            name,
            private,
            HostTargetSpec {
                name,
                params,
                return_type,
            },
        )
    })
}

fn calls(
    unit: &Unit<'_>,
    witness: &Witness,
    private: &HostApiCatalog,
    phase: Phase,
) -> Result<Vec<HostCallPlan>, PlanError> {
    overrides(private)
        .into_iter()
        .zip([2, 3, 1, 5, 8])
        .enumerate()
        .map(|(id, ((name, cat, spec), i))| {
            let span = witness.lines[i];
            let pos = diagnostic_position(unit, span);
            Ok(HostCallPlan {
                id: id as HostCallId,
                span,
                line: pos.line,
                column: pos.column,
                origin: HostOrigin::MutableNumberUpvalue,
                target: match_target_spec(cat, &spec, name, span, pos, phase)?,
            })
        })
        .collect()
}

fn refusal(unit: &Unit<'_>, phase: Phase) -> PlanError {
    error(
        unit,
        phase,
        unit.chunk().body.span,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "mutable number upvalue".into(),
            plan_shape: "different witness or exact call".into(),
        },
    )
}

impl Witness {
    pub(super) fn validate(
        &self,
        unit: &Unit<'_>,
        catalog: &HostApiCatalog,
        profile: &Profile,
        draft: &PlanDraft<'_>,
        next: &mut usize,
    ) -> Result<(), PlanError> {
        let phase = Phase::Validate;
        let private = hosts::catalog().map_err(|_| refusal(unit, phase))?;
        let expected = derive(unit).ok_or_else(|| refusal(unit, phase))?;
        let expected_calls = calls(unit, &expected, &private, phase)?;
        if *self != expected
            || draft.calls != expected_calls
            || draft.budget != expected.budget
            || !draft.chunk.stmts.is_empty()
            || !draft.bindings.is_empty()
            || !draft.sites.is_empty()
        {
            return Err(refusal(unit, phase));
        }
        for c in expected_calls {
            mark_call(
                unit,
                draft,
                next,
                c.id,
                HostOrigin::MutableNumberUpvalue,
                c.span,
            )?;
        }
        validate_imports_with(unit, catalog, profile, draft, &overrides(&private))
    }
}

pub(super) fn seal(
    unit: &Unit<'_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    w: Witness,
) -> Result<PlannedUnit, PlanError> {
    let limit = profile.caps.collection_roots.min(S1A_ROOT_SLOTS);
    if limit == 0 {
        return Err(cap_error(unit, "collection_roots", 1, limit, w.lines[5]));
    }
    let phase = Phase::Plan;
    let private = hosts::catalog().map_err(|_| refusal(unit, phase))?;
    let mut planner = Planner::new(unit, catalog, profile, limit);
    planner.budget = w.budget;
    planner.calls = calls(unit, &w, &private, phase)?;
    let draft = planner.into_draft(BlockPlan {
        span: unit.chunk().body.span,
        stmts: vec![],
    });
    let callable = CallablePlan::MutableNumberUpvalue(Box::new(w));
    check_caps(unit, &draft)?;
    validate_sites_and_calls(unit, catalog, profile, &draft, Some(&callable))?;
    Ok(PlannedUnit {
        #[cfg(test)]
        profile_id: draft.profile_id,
        #[cfg(test)]
        caps: draft.caps,
        #[cfg(test)]
        bindings: draft.bindings,
        chunk: draft.chunk,
        sites: draft.sites,
        calls: draft.calls,
        positions: draft.positions,
        budget: draft.budget,
        callable: Some(callable),
        _seal: Seal,
    })
}
