//! Exact source certificate for the compile-only shared-upvalue route.
use super::super::host_owner::shared_upvalue_gc as hosts;
use super::zero_arg_collect::direct_call_parts;
use super::*;
use ast::{AssignTarget, BinOp, Block, Expr, FuncBody, Name, Span, Stmt, Suffix};
use resolve::BindingKind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) lines: [Span; 30],
    roles: [BindingId; 12],
    functions: [u32; 3],
    child_scopes: [u32; 2],
    budget: Budget,
}

fn declaration(unit: &Unit<'_>, name: &Name, kind: BindingKind) -> Option<BindingId> {
    unit.resolution().bindings.iter().position(|b| {
        b.span == name.span && b.name == name.bytes && b.kind == kind && !b.const_binding
    })
}

fn local<'a>(unit: &Unit<'_>, stmt: &'a Stmt) -> Option<(BindingId, &'a Expr)> {
    let Stmt::Local { names, values, .. } = stmt else {
        return None;
    };
    let ([name], [value]) = (names.as_slice(), values.exprs.as_slice()) else {
        return None;
    };
    Some((declaration(unit, &name.name, BindingKind::Local)?, value))
}

fn variable(unit: &Unit<'_>, expr: &Expr, id: BindingId) -> bool {
    matches!(expr, Expr::Name { .. })
        && unit
            .use_at(expr.span())
            .is_some_and(|u| u.binding == Some(id))
}

fn number(expr: &Expr, expected: f64) -> bool {
    matches!(expr, Expr::Number { raw, .. } if raw.parse::<f64>().is_ok_and(|n| n.to_bits() == expected.to_bits()))
}

fn table(expr: &Expr) -> bool {
    matches!(expr, Expr::Table { fields, .. } if fields.is_empty())
}

fn assignment(stmt: &Stmt) -> Option<(&AssignTarget, &Expr)> {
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

fn assign_name<'a>(unit: &Unit<'_>, stmt: &'a Stmt, id: BindingId) -> Option<&'a Expr> {
    let (AssignTarget::Name(name), value) = assignment(stmt)? else {
        return None;
    };
    (unit.use_at(name.span)?.binding == Some(id)).then_some(value)
}

fn put(unit: &Unit<'_>, stmt: &Stmt, id: BindingId, n: f64) -> bool {
    matches!(assignment(stmt), Some((AssignTarget::Index { table, key, nav: false, .. }, value))
        if variable(unit, table, id) && number(key, 1.0) && number(value, n))
}

fn self_edge(unit: &Unit<'_>, stmt: &Stmt, id: BindingId) -> bool {
    matches!(assignment(stmt), Some((AssignTarget::Field { table, name, nav: false, .. }, value))
        if name.is("self") && variable(unit, table, id) && variable(unit, value, id))
}

fn read(unit: &Unit<'_>, expr: &Expr, id: BindingId) -> bool {
    matches!(expr, Expr::SuffixChain { base, steps, .. }
        if variable(unit, base, id) && matches!(steps.as_slice(), [Suffix::Index { key, nav: false, .. }] if number(key, 1.0)))
}

fn block(stmt: &Stmt) -> Option<&Block> {
    match stmt {
        Stmt::Do { body, .. } => Some(body),
        _ => None,
    }
}

fn cycle(unit: &Unit<'_>, stmt: &Stmt) -> Option<(BindingId, Span, Span)> {
    let [decl, edge] = block(stmt)?.stmts.as_slice() else {
        return None;
    };
    let (id, init) = local(unit, decl)?;
    (table(init) && self_edge(unit, edge, id)).then_some((id, init.span(), stmt_span(edge)))
}

fn function<'a>(
    unit: &Unit<'_>,
    stmt: &'a Stmt,
    id: BindingId,
) -> Option<(BindingId, &'a FuncBody)> {
    let Expr::Function { body, .. } = assign_name(unit, stmt, id)? else {
        return None;
    };
    let [param] = body.params.as_slice() else {
        return None;
    };
    (!body.vararg && !body.self_param)
        .then_some((declaration(unit, param, BindingKind::Param)?, body))
}

fn stmt_call(stmt: &Stmt) -> Option<&Expr> {
    match stmt {
        Stmt::Call { call, .. } => Some(call),
        _ => None,
    }
}

fn returned(stmt: &Stmt) -> Option<&Expr> {
    let Stmt::Return { values, .. } = stmt else {
        return None;
    };
    let [value] = values.exprs.as_slice() else {
        return None;
    };
    Some(value)
}

fn collect(unit: &Unit<'_>, stmt: &Stmt, function: u32) -> bool {
    let Some((_, base, name, [Expr::String { bytes, .. }])) =
        stmt_call(stmt).and_then(direct_call_parts)
    else {
        return false;
    };
    name.is("collectgarbage")
        && bytes == b"collect"
        && unit
            .use_at(base)
            .is_some_and(|u| u.binding.is_none() && u.function_id == function)
}

fn invoke(unit: &Unit<'_>, call: &Expr, func: BindingId, arg: BindingId) -> bool {
    matches!(direct_call_parts(call), Some((_, base, _, [value])) if unit.use_at(base).is_some_and(|u| u.binding == Some(func)) && variable(unit, value, arg))
}

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let [keep, put_keep, observed, outer, g4, control, sum] = unit.chunk().body.stmts.as_slice()
    else {
        return None;
    };
    let [
        decls,
        closed,
        orphan,
        g1,
        replacement,
        retire_set,
        g2,
        result,
        read_result,
    ] = block(outer)?.stmts.as_slice()
    else {
        return None;
    };
    let [held, put_held, held_edge, make_get, make_set] = block(closed)?.stmts.as_slice() else {
        return None;
    };
    let [next, put_next, next_edge, call_set] = block(replacement)?.stmts.as_slice() else {
        return None;
    };
    let Stmt::Local { names, values, .. } = decls else {
        return None;
    };
    let ([get, set], []) = (names.as_slice(), values.exprs.as_slice()) else {
        return None;
    };
    let get = declaration(unit, &get.name, BindingKind::Local)?;
    let set = declaration(unit, &set.name, BindingKind::Local)?;
    let (keep, keep_init) = local(unit, keep)?;
    let (observed, zero) = local(unit, observed)?;
    let (held, held_init) = local(unit, held)?;
    let (next, next_init) = local(unit, next)?;
    let (result, call_get) = local(unit, result)?;
    let (control, read_control) = local(unit, control)?;
    let (k, getter) = function(unit, make_get, get)?;
    let (incoming, setter) = function(unit, make_set, set)?;
    let [junk, g3, return_held] = getter.body.stmts.as_slice() else {
        return None;
    };
    let [write] = setter.body.stmts.as_slice() else {
        return None;
    };
    let (orphan_id, orphan_init, orphan_edge) = cycle(unit, orphan)?;
    let (junk_id, junk_init, junk_edge) = cycle(unit, junk)?;
    let captured = returned(return_held)?;
    let read_result = assign_name(unit, read_result, observed)?;
    let Expr::BinaryChain { base, steps, .. } = returned(sum)? else {
        return None;
    };
    let [add] = steps.as_slice() else {
        return None;
    };

    let roles = [
        keep, observed, get, set, held, next, result, control, k, incoming, orphan_id, junk_id,
    ];
    let bindings = &unit.resolution().bindings;
    let [root, get_fn, set_fn] = [keep, k, incoming].map(|id| bindings[id].function_id);
    // Resolver function IDs identify depth here, not sibling identity.
    let child_scopes = [k, incoming].map(|id| bindings[id].scope_id);
    if bindings.len() != roles.len()
        || roles
            .iter()
            .enumerate()
            .any(|(i, id)| roles[..i].contains(id))
        || root == get_fn
        || root == set_fn
        || child_scopes[0] == child_scopes[1]
        || roles.iter().any(|id| {
            bindings[*id].function_id
                != match *id {
                    id if id == k || id == junk_id => get_fn,
                    id if id == incoming => set_fn,
                    _ => root,
                }
        })
        || ![keep_init, held_init, next_init].into_iter().all(table)
        || !number(zero, 0.0)
        || !put(unit, put_keep, keep, 7.0)
        || !put(unit, put_held, held, 11.0)
        || !put(unit, put_next, next, 35.0)
        || !self_edge(unit, held_edge, held)
        || !self_edge(unit, next_edge, next)
        || !variable(unit, captured, held)
        || !variable(unit, assign_name(unit, write, held)?, incoming)
        || !invoke(unit, stmt_call(call_set)?, set, next)
        || !matches!(assign_name(unit, retire_set, set)?, Expr::Nil { .. })
        || !invoke(unit, call_get, get, keep)
        || !read(unit, read_result, result)
        || !read(unit, read_control, keep)
        || ![g1, g2, g4].into_iter().all(|g| collect(unit, g, root))
        || !collect(unit, g3, get_fn)
        || add.op != BinOp::Add
        || !variable(unit, base, observed)
        || !variable(unit, &add.expr, control)
    {
        return None;
    }
    let lines = [
        keep_init.span(),
        stmt_span(put_keep),
        zero.span(),
        held_init.span(),
        stmt_span(put_held),
        stmt_span(held_edge),
        stmt_span(make_get),
        stmt_span(make_set),
        stmt_span(closed),
        orphan_init,
        orphan_edge,
        stmt_span(orphan),
        stmt_span(g1),
        next_init.span(),
        stmt_span(put_next),
        stmt_span(next_edge),
        stmt_span(call_set),
        stmt_span(replacement),
        stmt_span(retire_set),
        stmt_span(g2),
        call_get.span(),
        read_result.span(),
        stmt_span(outer),
        stmt_span(g4),
        read_control.span(),
        stmt_span(sum),
        junk_init,
        junk_edge,
        stmt_span(g3),
        stmt_span(write),
    ];
    // 33 statements, 55 expression nodes (including nested expressions), and
    // 12 assignment targets in the matched shape. Declarations/blocks have
    // separate counters, as in the existing closed-capture seal.
    let ast_nodes = 100;
    let budget = Budget {
        source_bytes: unit.source_len(),
        blocks: 8,
        bindings: 12,
        call_sites: 6,
        host_calls: 20,
        ast_nodes,
        plan_nodes: ast_nodes,
        instructions: 32,
        locals: 21,
    };
    Some(Witness {
        lines,
        roles,
        functions: [root, get_fn, set_fn],
        child_scopes,
        budget,
    })
}

fn imports(private: &HostApiCatalog) -> [(&HostApiCatalog, HostTargetSpec); 6] {
    hosts::specs().map(|(name, params, return_type)| {
        (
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
                .expect("canonical shared-upvalue operation")
                .clone(),
        )
    };
    let new = || op(CompilerOp::NewTable);
    let edge = || op(CompilerOp::SetEdge);
    let read = || op(CompilerOp::ReadNumber);
    let [issue, g1, write, g2, g3, g4] = imports(private);
    let specs = [
        new(),
        edge(),
        new(),
        edge(),
        edge(),
        new(),
        edge(),
        g3,
        write,
        issue,
        new(),
        edge(),
        g1,
        new(),
        edge(),
        edge(),
        g2,
        read(),
        g4,
        read(),
    ];
    let positions = [
        0, 1, 3, 4, 5, 26, 27, 28, 29, 8, 9, 10, 12, 13, 14, 15, 19, 21, 23, 24,
    ];
    specs
        .into_iter()
        .zip(positions)
        .enumerate()
        .map(|(id, ((catalog, spec), position))| {
            let span = witness.lines[position];
            let position = diagnostic_position(unit, span);
            let target = match_target_spec(catalog, &spec, spec.name, span, position, phase)?;
            Ok(HostCallPlan {
                id: id as HostCallId,
                span,
                line: position.line,
                column: position.column,
                origin: HostOrigin::SharedUpvalueQualification,
                target,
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
            ast_shape: "shared table upvalue".into(),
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
        for call in expected_calls {
            mark_call(
                unit,
                draft,
                next,
                call.id,
                HostOrigin::SharedUpvalueQualification,
                call.span,
            )?;
        }
        let overrides = imports(&private).map(|(catalog, spec)| (spec.name, catalog, spec));
        validate_imports_with(unit, catalog, profile, draft, &overrides)
    }
}

pub(super) fn seal(
    unit: &Unit<'_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    witness: Witness,
) -> Result<PlannedUnit, PlanError> {
    let limit = profile.caps.collection_roots.min(S1A_ROOT_SLOTS);
    if limit < 3 {
        return Err(cap_error(
            unit,
            "collection_roots",
            3,
            limit,
            witness.lines[12],
        ));
    }
    let phase = Phase::Plan;
    let private = hosts::catalog().map_err(|_| refusal(unit, phase))?;
    let mut planner = Planner::new(unit, catalog, profile, limit);
    planner.budget = witness.budget;
    planner.calls = calls(unit, &witness, catalog, profile, &private, phase)?;
    let draft = planner.into_draft(BlockPlan {
        span: unit.chunk().body.span,
        stmts: vec![],
    });
    let callable = CallablePlan::SharedUpvalueQualification(Box::new(witness));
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
fn shared_upvalue_validation_rederives_capture_and_exact_call_projection() {
    let source =
        include_str!("../../../../tests/fixtures/luajit/strict-shared-upvalue-gc/shared-table.lua");
    let unit = analyze(source).unwrap();
    let catalog = super::super::host_owner::catalog().unwrap();
    let private = hosts::catalog().unwrap();
    let profile = s1a_profile();
    let expected = derive(&unit).unwrap();
    for mutation in 0..5 {
        let mut planner = Planner::new(&unit, &catalog, profile, 3);
        planner.budget = expected.budget;
        planner.calls = calls(&unit, &expected, &catalog, profile, &private, Phase::Plan).unwrap();
        let mut draft = planner.into_draft(BlockPlan {
            span: unit.chunk().body.span,
            stmts: vec![],
        });
        let mut witness = expected.clone();
        match mutation {
            0 => witness.roles.swap(0, 4),
            1 => witness.child_scopes.swap(0, 1),
            2 => draft.calls.swap(8, 9),
            3 => draft.budget.locals -= 1,
            _ => draft.calls[8].origin = HostOrigin::ClosureQualification,
        }
        let err = witness
            .validate(&unit, &catalog, profile, &draft, &mut 0)
            .unwrap_err();
        assert_eq!(err.phase, Phase::Validate);
        assert!(matches!(err.kind, PlanErrorKind::ShapeMismatch { .. }));
    }
}
