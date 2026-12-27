//! Positive recognition and independent validation of the whole source shape.
use super::super::host_owner::nested_table_field_chain as hosts;
use super::zero_arg_collect::direct_call_parts;
use super::*;
use ast::{Args, AssignTarget, Expr, Span, Stmt, Suffix};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) lines: [Span; 16],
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
fn field_write<'a>(target: &'a AssignTarget, spelling: &str) -> Option<&'a Expr> {
    match target {
        AssignTarget::Field {
            table,
            name,
            nav: false,
            ..
        } if name.is(spelling) => Some(table),
        _ => None,
    }
}

fn field_read(suffix: &Suffix, spelling: &str) -> bool {
    matches!(suffix, Suffix::Field { name, nav: false, .. } if name.is(spelling))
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
    let [outer_decl, held, dead, g1, answer_decl, retire, g2, result] =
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
    let [inner_decl, put, f_decl, attach, publish] = held_body.stmts.as_slice() else {
        return None;
    };
    let [orphan_decl, cycle] = dead_body.stmts.as_slice() else {
        return None;
    };
    let (outer, outer_init) = local(unit, outer_decl)?;
    let (inner, inner_init) = local(unit, inner_decl)?;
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
        outer_field,
        inner_field,
        Suffix::Call {
            args: Args::List(args),
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    let (attach_target, attached) = write(attach)?;
    let (publish_target, published) = write(publish)?;
    let outer_owner = field_write(attach_target, "inner")?;
    let inner_owner = field_write(publish_target, "run")?;
    let roles = [outer, inner, f, orphan, answer];
    let bindings = &unit.resolution().bindings;
    let root = bindings[outer].function_id;
    if bindings.len() != roles.len()
        || roles
            .iter()
            .enumerate()
            .any(|(i, id)| roles[..i].contains(id) || bindings[*id].function_id != root)
        || ![outer_init, inner_init, orphan_init].into_iter().all(table)
        || !body.params.is_empty()
        || body.vararg
        || body.self_param
        || !matches!(write(put)?, (AssignTarget::Index { table, key, nav: false, .. }, value)
            if var(unit, table, inner) && number(key, 1.0) && number(value, 42.0))
        || !matches!(read_number, Expr::SuffixChain { base, steps, .. }
            if var(unit, base, inner) && unit.use_at(base.span()).is_some_and(|u| u.function_id != root)
                && matches!(steps.as_slice(), [Suffix::Index { key, nav: false, .. }] if number(key, 1.0)))
        || !field_read(outer_field, "inner")
        || !field_read(inner_field, "run")
        || !var(unit, outer_owner, outer)
        || !var(unit, attached, inner)
        || !var(unit, inner_owner, inner)
        || !var(unit, published, f)
        || !matches!(write(cycle)?, (AssignTarget::Field { table, name, nav: false, .. }, value)
            if name.is("self") && var(unit, table, orphan) && var(unit, value, orphan))
        || !collect(unit, g1, root)
        || !collect(unit, g2, root)
        || !var(unit, receiver, outer)
        || !args.exprs.is_empty()
        || !matches!(write(retire)?, (AssignTarget::Name(name), Expr::Nil { .. }) if bound(unit, name.span, outer))
        || !var(unit, ret(result)?, answer)
    {
        return None;
    }
    Some(Witness {
        lines: [
            outer_init.span(),
            inner_init.span(),
            stmt_span(put),
            closure.span(),
            read_number.span(),
            stmt_span(attach),
            stmt_span(publish),
            stmt_span(held),
            orphan_init.span(),
            stmt_span(cycle),
            stmt_span(dead),
            stmt_span(g1),
            invocation.span(),
            stmt_span(retire),
            stmt_span(g2),
            stmt_span(result),
        ],
        roles,
        // Four blocks, sixteen statements, five targets, twenty-six expressions
        // and six suffixes.
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 4,
            bindings: 5,
            call_sites: 3,
            host_calls: 10,
            ast_nodes: 57,
            plan_nodes: 57,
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
                .expect("canonical nested chain op")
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
    .zip([0, 1, 2, 4, 6, 8, 9, 11, 12, 14])
    .enumerate()
    .map(|(id, ((cat, spec), i))| {
        let span = w.lines[i];
        let pos = diagnostic_position(unit, span);
        Ok(HostCallPlan {
            id: id as HostCallId,
            span,
            line: pos.line,
            column: pos.column,
            origin: HostOrigin::NestedTableFieldChain,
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
            ast_shape: "nested table field chain".into(),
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
                HostOrigin::NestedTableFieldChain,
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
        return Err(cap_error(unit, "collection_roots", 1, limit, w.lines[11]));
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
    let callable = CallablePlan::NestedTableFieldChain(Box::new(w));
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

#[path = "detached_inner_capture.rs"]
pub(in super::super) mod detached_inner_capture;
