//! Source and seal certificate for the single closed table capture shape.
use super::super::host_owner::closure_capture_gc as hosts;
use super::zero_arg_collect::direct_call_parts;
use super::*;
use ast::{AssignTarget, BinOp, Block, Expr, Name, NumberKind, Span, Stmt, Suffix};
use resolve::BindingKind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) lines: [Span; 21],
    roles: [BindingId; 8],
    calls: [Span; 12],
    budget: Budget,
}

fn declare(unit: &Unit<'_>, name: &Name, kind: BindingKind) -> Option<BindingId> {
    unit.resolution().bindings.iter().position(|b| {
        b.span == name.span && b.name == name.bytes && b.kind == kind && !b.const_binding
    })
}
fn var(unit: &Unit<'_>, expr: &Expr, binding: BindingId) -> bool {
    matches!(expr, Expr::Name { .. })
        && unit
            .use_at(expr.span())
            .is_some_and(|u| u.binding == Some(binding))
}
fn num(expr: &Expr, want: u32) -> bool {
    matches!(expr, Expr::Number { raw, kind: NumberKind::Integer, .. } if raw.parse::<u32>() == Ok(want))
}
fn local<'a>(unit: &Unit<'_>, stmt: &'a Stmt) -> Option<(BindingId, &'a [Expr])> {
    let Stmt::Local { names, values, .. } = stmt else {
        return None;
    };
    let [name] = names.as_slice() else {
        return None;
    };
    Some((
        declare(unit, &name.name, BindingKind::Local)?,
        &values.exprs,
    ))
}
fn empty_table(expr: &Expr) -> bool {
    matches!(expr, Expr::Table { fields, .. } if fields.is_empty())
}
fn put(unit: &Unit<'_>, stmt: &Stmt, owner: BindingId, number: u32) -> bool {
    let Stmt::Assign {
        targets, values, ..
    } = stmt
    else {
        return false;
    };
    let [
        AssignTarget::Index {
            table,
            key,
            nav: false,
            ..
        },
    ] = targets.as_slice()
    else {
        return false;
    };
    matches!(values.exprs.as_slice(), [value] if var(unit, table, owner) && num(key, 1) && num(value, number))
}
fn collect(unit: &Unit<'_>, stmt: &Stmt, function: u32) -> bool {
    let Stmt::Call { call, .. } = stmt else {
        return false;
    };
    let Some((_, base, name, args)) = direct_call_parts(call) else {
        return false;
    };
    name.is("collectgarbage")
        && unit
            .use_at(base)
            .is_some_and(|u| u.binding.is_none() && u.function_id == function)
        && matches!(args, [Expr::String { bytes, .. }] if bytes == b"collect")
}
fn index(unit: &Unit<'_>, expr: &Expr, owner: BindingId) -> bool {
    let Expr::SuffixChain { base, steps, .. } = expr else {
        return false;
    };
    matches!(steps.as_slice(), [Suffix::Index { key, nav: false, .. }] if var(unit, base, owner) && num(key, 1))
}
fn one_return(stmt: &Stmt) -> Option<&Expr> {
    let Stmt::Return { values, .. } = stmt else {
        return None;
    };
    let [expr] = values.exprs.as_slice() else {
        return None;
    };
    Some(expr)
}

fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let [
        keep,
        put_keep,
        observed,
        Stmt::Do {
            span: outer,
            body: Block { stmts, .. },
        },
        g3,
        control,
        sum,
    ] = unit.chunk().body.stmts.as_slice()
    else {
        return None;
    };
    let [
        f,
        Stmt::Do {
            span: inner,
            body: Block { stmts: inside, .. },
        },
        g1,
        result,
        read,
    ] = stmts.as_slice()
    else {
        return None;
    };
    let [t, put_t, orphan, self_edge, make] = inside.as_slice() else {
        return None;
    };
    let (keep_id, [keep_init]) = local(unit, keep)? else {
        return None;
    };
    let (observed_id, [zero]) = local(unit, observed)? else {
        return None;
    };
    let (f_id, []) = local(unit, f)? else {
        return None;
    };
    let (t_id, [t_init]) = local(unit, t)? else {
        return None;
    };
    let (orphan_id, [orphan_init]) = local(unit, orphan)? else {
        return None;
    };
    let (result_id, [invoke]) = local(unit, result)? else {
        return None;
    };
    let (control_id, [read_control]) = local(unit, control)? else {
        return None;
    };
    let Stmt::Assign {
        targets, values, ..
    } = self_edge
    else {
        return None;
    };
    let [
        AssignTarget::Field {
            table,
            name,
            nav: false,
            ..
        },
    ] = targets.as_slice()
    else {
        return None;
    };
    let [edge_value] = values.exprs.as_slice() else {
        return None;
    };
    let Stmt::Assign {
        targets, values, ..
    } = make
    else {
        return None;
    };
    let [AssignTarget::Name(dest)] = targets.as_slice() else {
        return None;
    };
    let [Expr::Function { body, .. }] = values.exprs.as_slice() else {
        return None;
    };
    let [parameter] = body.params.as_slice() else {
        return None;
    };
    let k_id = declare(unit, parameter, BindingKind::Param)?;
    let [g2, ret] = body.body.stmts.as_slice() else {
        return None;
    };
    let captured = one_return(ret)?;
    let (_, callee, _, [argument]) = direct_call_parts(invoke)? else {
        return None;
    };
    let Stmt::Assign {
        targets, values, ..
    } = read
    else {
        return None;
    };
    let [AssignTarget::Name(read_dest)] = targets.as_slice() else {
        return None;
    };
    let [read_result] = values.exprs.as_slice() else {
        return None;
    };
    let Expr::BinaryChain { base, steps, .. } = one_return(sum)? else {
        return None;
    };
    let [add] = steps.as_slice() else { return None };
    let bindings = &unit.resolution().bindings;
    let roles = [
        keep_id,
        observed_id,
        f_id,
        t_id,
        orphan_id,
        k_id,
        result_id,
        control_id,
    ];
    if bindings.len() != roles.len()
        || roles
            .iter()
            .enumerate()
            .any(|(i, id)| roles[..i].contains(id))
    {
        return None;
    }
    let root = bindings[keep_id].function_id;
    let child = bindings[k_id].function_id;
    let child_uses: Vec<_> = unit
        .resolution()
        .uses
        .iter()
        .filter(|u| u.function_id == child)
        .collect();
    if !(root != child
        && roles
            .iter()
            .all(|&i| i == k_id || bindings[i].function_id == root)
        && bindings[t_id].scope_id != bindings[f_id].scope_id
        && empty_table(keep_init)
        && empty_table(t_init)
        && empty_table(orphan_init)
        && num(zero, 0)
        && put(unit, put_keep, keep_id, 7)
        && put(unit, put_t, t_id, 42)
        && var(unit, table, orphan_id)
        && name.is("self")
        && var(unit, edge_value, orphan_id)
        && unit
            .use_at(dest.span)
            .is_some_and(|u| u.binding == Some(f_id) && u.function_id == root)
        && !body.vararg
        && !body.self_param
        && child_uses.len() == 2
        && var(unit, captured, t_id)
        && unit.use_at(captured.span())?.function_id == child
        && collect(unit, g1, root)
        && collect(unit, g2, child)
        && collect(unit, g3, root)
        && unit.use_at(callee)?.binding == Some(f_id)
        && var(unit, argument, keep_id)
        && unit.use_at(read_dest.span)?.binding == Some(observed_id)
        && index(unit, read_result, result_id)
        && index(unit, read_control, keep_id)
        && add.op == BinOp::Add
        && var(unit, base, observed_id)
        && var(unit, &add.expr, control_id))
    {
        return None;
    }

    let lines = [
        keep_init.span(),
        stmt_span(put_keep),
        zero.span(),
        t_init.span(),
        stmt_span(put_t),
        orphan_init.span(),
        stmt_span(self_edge),
        stmt_span(make),
        stmt_span(make),
        *inner,
        *inner,
        stmt_span(g1),
        invoke.span(),
        read_result.span(),
        *outer,
        *outer,
        stmt_span(g3),
        read_control.span(),
        stmt_span(sum),
        stmt_span(g2),
        captured.span(),
    ];
    let calls = [
        lines[0], lines[1], lines[3], lines[4], lines[5], lines[6], lines[8], lines[11], lines[19],
        lines[13], lines[16], lines[17],
    ];
    // Match-count for this closed grammar: 19 statements (including the two
    // Do nodes), 32 expressions, and five assignment-target nodes. Block and
    // declaration records, closure boundaries and synthetic instructions are separate.
    let ast_nodes = 56;
    let budget = Budget {
        source_bytes: unit.source_len(),
        blocks: 4,
        bindings: 8,
        call_sites: 4,
        host_calls: calls.len() as u32,
        ast_nodes,
        plan_nodes: ast_nodes,
        instructions: lines.len() as u32,
        locals: 13,
    };
    Some(Witness {
        lines,
        roles,
        calls,
        budget,
    })
}

fn call_specs(profile: &Profile) -> [(HostTargetSpec, bool); 12] {
    let op = |id| {
        (
            profile
                .compiler_op(id)
                .expect("closure qualification needs canonical operation")
                .clone(),
            false,
        )
    };
    let [issue, closed, active] = hosts::specs().map(|(name, params, return_type)| {
        (
            HostTargetSpec {
                name,
                params,
                return_type,
            },
            true,
        )
    });
    [
        op(CompilerOp::NewTable),
        op(CompilerOp::SetEdge),
        op(CompilerOp::NewTable),
        op(CompilerOp::SetEdge),
        op(CompilerOp::NewTable),
        op(CompilerOp::SetEdge),
        issue,
        closed,
        active,
        op(CompilerOp::ReadNumber),
        (ordinary_collection_spec(), false),
        op(CompilerOp::ReadNumber),
    ]
}

fn calls(
    unit: &Unit<'_>,
    witness: &Witness,
    main: &HostApiCatalog,
    profile: &Profile,
    phase: Phase,
) -> Result<Vec<HostCallPlan>, PlanError> {
    let private = hosts::catalog().map_err(|_| {
        error(
            unit,
            phase,
            witness.lines[8],
            PlanErrorKind::MissingCatalogEntry {
                name: hosts::ISSUE.into(),
            },
        )
    })?;
    call_specs(profile)
        .into_iter()
        .zip(witness.calls)
        .enumerate()
        .map(|(i, ((spec, is_private), span))| {
            let position = diagnostic_position(unit, span);
            let target = match_target_spec(
                if is_private { &private } else { main },
                &spec,
                spec.name,
                span,
                position,
                phase,
            )?;
            Ok(HostCallPlan {
                id: i as HostCallId,
                span,
                line: position.line,
                column: position.column,
                origin: HostOrigin::ClosureQualification,
                target,
            })
        })
        .collect()
}

pub(super) fn has_shape(unit: &Unit<'_>) -> bool {
    derive(unit).is_some()
}

fn reject(unit: &Unit<'_>, phase: Phase) -> PlanError {
    error(
        unit,
        phase,
        unit.chunk().body.span,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "closed table capture qualification".into(),
            plan_shape: "different role, shape or exact call".into(),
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
        let expected = derive(unit).ok_or_else(|| reject(unit, Phase::Validate))?;
        let expected_calls = calls(unit, &expected, catalog, profile, Phase::Validate)?;
        if *self != expected
            || draft.calls != expected_calls
            || draft.budget != expected.budget
            || !draft.chunk.stmts.is_empty()
            || !draft.bindings.is_empty()
            || !draft.sites.is_empty()
        {
            return Err(reject(unit, Phase::Validate));
        }
        for call in expected_calls {
            mark_call(
                unit,
                draft,
                next,
                call.id,
                HostOrigin::ClosureQualification,
                call.span,
            )?;
        }
        let private = hosts::catalog().map_err(|_| reject(unit, Phase::Validate))?;
        let overrides = hosts::specs().map(|(name, params, return_type)| {
            (
                name,
                &private,
                HostTargetSpec {
                    name,
                    params,
                    return_type,
                },
            )
        });
        validate_imports_with(unit, catalog, profile, draft, &overrides)
    }
}

pub(super) fn seal(
    unit: &Unit<'_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    let span = unit.chunk().body.span;
    let witness = derive(unit).ok_or_else(|| reject(unit, Phase::Plan))?;
    let planned_calls = calls(unit, &witness, catalog, profile, Phase::Plan)?;
    let limit = profile.caps.collection_roots.min(S1A_ROOT_SLOTS);
    if limit < 2 {
        return Err(cap_error(
            unit,
            "collection_roots",
            2,
            limit,
            witness.lines[11],
        ));
    }
    let mut planner = Planner::new(unit, catalog, profile, limit);
    planner.budget = witness.budget;
    planner.calls = planned_calls;
    let draft = planner.into_draft(BlockPlan {
        span,
        stmts: vec![],
    });
    let callable = CallablePlan::ClosureQualification(Box::new(witness));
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

#[cfg(test)]
#[test]
fn closure_seal_checks_roles_sites_imports_and_exact_caps() {
    let source = include_str!(
        "../../../../tests/fixtures/luajit/strict-closure-capture-gc/escaped-table.lua"
    );
    let unit = analyze(source).unwrap();
    let catalog = super::super::host_owner::catalog().unwrap();
    let profile = s1a_profile();
    let mut caps = profile.caps;
    caps.locals = 13;
    caps.collection_roots = 2;
    let accepted = profile.with_caps(caps);
    seal(&unit, &catalog, &accepted).unwrap();
    for small in [
        Caps { locals: 12, ..caps },
        Caps {
            collection_roots: 1,
            ..caps
        },
    ] {
        assert!(seal(&unit, &catalog, &profile.with_caps(small)).is_err());
    }
    let witness = derive(&unit).unwrap();
    for mutation in 0..6 {
        let mut planner = Planner::new(&unit, &catalog, profile, 2);
        planner.budget = witness.budget;
        planner.calls = calls(&unit, &witness, &catalog, profile, Phase::Plan).unwrap();
        let mut draft = planner.into_draft(BlockPlan {
            span: unit.chunk().body.span,
            stmts: vec![],
        });
        let mut changed = witness.clone();
        match mutation {
            0 => changed.roles.swap(0, 3),
            1 => changed.lines.swap(11, 19),
            2 => changed.lines.swap(19, 20),
            3 => draft.calls[7].span = witness.lines[19],
            4 => draft.calls.swap(7, 8),
            _ => draft.budget.locals -= 1,
        }
        let error = changed
            .validate(&unit, &catalog, profile, &draft, &mut 0)
            .unwrap_err();
        assert_eq!(error.phase, Phase::Validate);
        assert_eq!(error.span, unit.chunk().body.span);
        assert!(matches!(error.kind, PlanErrorKind::ShapeMismatch { .. }));
    }
}
