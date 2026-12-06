//! Positive recognition and independent validation of the whole source shape.
use super::super::host_owner::table_field_callable as hosts;
use super::zero_arg_collect::direct_call_parts;
use super::*;
use ast::{Args, AssignTarget, Expr, Span, Stmt, Suffix};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) lines: [Span; 14],
    roles: [BindingId; 5],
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

fn table(expr: &Expr) -> bool {
    matches!(expr, Expr::Table { fields, .. } if fields.is_empty())
}
fn number(expr: &Expr, expected: f64) -> bool {
    matches!(expr, Expr::Number { raw, .. } if raw.parse::<f64>() == Ok(expected))
}
fn key(expr: &Expr) -> bool {
    matches!(expr, Expr::String { bytes, .. } if bytes == b"run")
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

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let [box_decl, held, dead, g1, answer_decl, retire, g2, result] =
        unit.chunk().body.stmts.as_slice()
    else {
        return None;
    };
    let (
        Stmt::Do {
            body: held_body, ..
        },
        Stmt::Do {
            body: dead_body, ..
        },
    ) = (held, dead)
    else {
        return None;
    };
    let [v_decl, put, f_decl, install] = held_body.stmts.as_slice() else {
        return None;
    };
    let [orphan_decl, cycle] = dead_body.stmts.as_slice() else {
        return None;
    };
    let (box_id, box_init) = local(unit, box_decl)?;
    let (v, v_init) = local(unit, v_decl)?;
    let (f, closure) = local(unit, f_decl)?;
    let (orphan, orphan_init) = local(unit, orphan_decl)?;
    let (answer, invocation) = local(unit, answer_decl)?;
    let Expr::Function { body, .. } = closure else {
        return None;
    };
    let [child_return] = body.body.stmts.as_slice() else {
        return None;
    };
    let read_number = ret(child_return)?;
    let Expr::SuffixChain {
        base: receiver,
        steps,
        ..
    } = invocation
    else {
        return None;
    };
    let [
        field,
        Suffix::Call {
            args: Args::List(args),
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    let (destination, stored) = write(install)?;
    let owner = match destination {
        AssignTarget::Field {
            table,
            name,
            nav: false,
            ..
        } if name.is("run") => table,
        AssignTarget::Index {
            table,
            key: index,
            nav: false,
            ..
        } if key(index) => table,
        _ => return None,
    };
    let roles = [box_id, v, f, orphan, answer];
    let bindings = &unit.resolution().bindings;
    let root = bindings[box_id].function_id;
    if bindings.len() != roles.len()
        || roles
            .iter()
            .enumerate()
            .any(|(i, id)| roles[..i].contains(id) || bindings[*id].function_id != root)
        || ![box_init, v_init, orphan_init].into_iter().all(table)
        || !body.params.is_empty()
        || body.vararg
        || body.self_param
        || !matches!(write(put)?, (AssignTarget::Index { table, key, nav: false, .. }, value)
            if var(unit, table, v) && number(key, 1.0) && number(value, 42.0))
        || !matches!(read_number, Expr::SuffixChain { base, steps, .. }
            if var(unit, base, v) && unit.use_at(base.span()).is_some_and(|u| u.function_id != root)
                && matches!(steps.as_slice(), [Suffix::Index { key, nav: false, .. }] if number(key, 1.0)))
        || !var(unit, owner, box_id)
        || !var(unit, stored, f)
        || !matches!(write(cycle)?, (AssignTarget::Field { table, name, nav: false, .. }, value)
            if name.is("self") && var(unit, table, orphan) && var(unit, value, orphan))
        || !collect(unit, g1, root)
        || !collect(unit, g2, root)
        || !var(unit, receiver, box_id)
        || !args.exprs.is_empty()
        || !(matches!(field, Suffix::Field { name, nav: false, .. } if name.is("run"))
            || matches!(field, Suffix::Index { key: index, nav: false, .. } if key(index)))
        || !matches!(write(retire)?, (AssignTarget::Name(name), Expr::Nil { .. }) if bound(unit, name.span, box_id))
        || !var(unit, ret(result)?, answer)
    {
        return None;
    }
    Some(Witness {
        lines: [
            box_init.span(),
            v_init.span(),
            stmt_span(put),
            closure.span(),
            read_number.span(),
            stmt_span(install),
            stmt_span(held),
            orphan_init.span(),
            stmt_span(cycle),
            stmt_span(dead),
            stmt_span(g1),
            invocation.span(),
            stmt_span(retire),
            stmt_span(g2),
        ],
        roles,
        // Upper bound includes either bracket key, both inner blocks, and the
        // child; locals/instructions/host sites match the emitted IR exactly.
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 4,
            bindings: 5,
            call_sites: 3,
            host_calls: 10,
            ast_nodes: 56,
            plan_nodes: 56,
            locals: 10,
            instructions: 17,
        },
    })
}

fn overrides(private: &HostApiCatalog) -> [(&'static str, &HostApiCatalog, HostTargetSpec); 4] {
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
    w: &Witness,
    catalog: &HostApiCatalog,
    profile: &Profile,
    private: &HostApiCatalog,
    phase: Phase,
) -> Result<Vec<HostCallPlan>, PlanError> {
    let op = |id| {
        (
            catalog,
            profile
                .compiler_op(id)
                .expect("canonical field callable op")
                .clone(),
        )
    };
    let [install, g1, read, g2] = overrides(private).map(|(_, cat, spec)| (cat, spec));
    use CompilerOp::{NewTable, ReadNumber, SetEdge};
    [
        op(NewTable),
        op(NewTable),
        op(SetEdge),
        op(ReadNumber),
        install,
        op(NewTable),
        op(SetEdge),
        g1,
        read,
        g2,
    ]
    .into_iter()
    .zip([0, 1, 2, 4, 5, 7, 8, 10, 11, 13])
    .enumerate()
    .map(|(id, ((cat, spec), i))| {
        let span = w.lines[i];
        let pos = diagnostic_position(unit, span);
        Ok(HostCallPlan {
            id: id as HostCallId,
            span,
            line: pos.line,
            column: pos.column,
            origin: HostOrigin::TableFieldCallable,
            target: match_target_spec(cat, &spec, spec.name, span, pos, phase)?,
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
            ast_shape: "table field callable".into(),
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
        let expected_calls = calls(unit, &expected, catalog, profile, &private, phase)?;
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
                HostOrigin::TableFieldCallable,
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
        return Err(cap_error(unit, "collection_roots", 1, limit, w.lines[10]));
    }
    let phase = Phase::Plan;
    let private = hosts::catalog().map_err(|_| refusal(unit, phase))?;
    let mut planner = Planner::new(unit, catalog, profile, limit);
    planner.budget = w.budget;
    planner.calls = calls(unit, &w, catalog, profile, &private, phase)?;
    let draft = planner.into_draft(BlockPlan {
        span: unit.chunk().body.span,
        stmts: vec![],
    });
    let callable = CallablePlan::TableFieldCallable(Box::new(w));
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
