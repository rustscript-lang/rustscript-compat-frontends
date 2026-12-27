//! Exact seal for one table `__index` read of a named number.
//!
//! The chunk is `fallback = { n = 7 }`, two empty tables, `mt.__index =
//! fallback`, `setmetatable`, and `return obj.n`. The read returns the number
//! stored on `fallback`. It does not substitute 7 for a nil field.
use super::super::host_owner::index_meta as hosts;
use super::*;
use ast::{Args, AssignTarget, Expr, Field, Span, Stmt, Suffix};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) lines: [Span; 7],
    pub(in super::super) stored: u64,
    roles: [BindingId; 3],
    budget: Budget,
}

fn binding(unit: &Unit<'_>, span: Span, kind: resolve::BindingKind) -> Option<BindingId> {
    unit.resolution().bindings.iter().position(|item| {
        item.span == span && item.kind == kind && !item.const_binding && item.name != b"_ENV"
    })
}

fn use_binding(unit: &Unit<'_>, expr: &Expr, role: BindingId) -> bool {
    matches!(expr, Expr::Name { .. })
        && unit
            .use_at(expr.span())
            .is_some_and(|site| site.binding == Some(role))
}

fn uses_of(unit: &Unit<'_>, role: BindingId) -> usize {
    unit.resolution()
        .uses
        .iter()
        .filter(|site| site.binding == Some(role))
        .count()
}

fn named(name: &ast::Name, text: &[u8]) -> bool {
    name.bytes == text
}

fn empty_table(unit: &Unit<'_>, stmt: &Stmt, text: &[u8]) -> Option<(BindingId, Span)> {
    let Stmt::Local { names, values, .. } = stmt else {
        return None;
    };
    let ([local_name], [table]) = (names.as_slice(), values.exprs.as_slice()) else {
        return None;
    };
    if local_name.const_binding || !named(&local_name.name, text) {
        return None;
    }
    let Expr::Table { fields, .. } = table else {
        return None;
    };
    if !fields.is_empty() {
        return None;
    }
    let role = binding(unit, local_name.name.span, resolve::BindingKind::Local)?;
    Some((role, table.span()))
}

fn number_table(
    unit: &Unit<'_>,
    stmt: &Stmt,
    local: &[u8],
    field: &[u8],
    literal: &str,
) -> Option<(BindingId, Span, Span, u64)> {
    let Stmt::Local { names, values, .. } = stmt else {
        return None;
    };
    let ([local_name], [table]) = (names.as_slice(), values.exprs.as_slice()) else {
        return None;
    };
    if local_name.const_binding || !named(&local_name.name, local) {
        return None;
    }
    let Expr::Table { fields, .. } = table else {
        return None;
    };
    let [
        Field::Name {
            span: field_span,
            name,
            value,
        },
    ] = fields.as_slice()
    else {
        return None;
    };
    if !named(name, field) {
        return None;
    }
    let Expr::Number { raw, .. } = value else {
        return None;
    };
    if raw != literal {
        return None;
    }
    let parsed = raw.parse::<f64>().ok()?;
    if !parsed.is_finite() {
        return None;
    }
    let role = binding(unit, local_name.name.span, resolve::BindingKind::Local)?;
    Some((role, table.span(), *field_span, parsed.to_bits()))
}

fn field_assign<'a>(
    unit: &Unit<'_>,
    stmt: &'a Stmt,
    table_role: BindingId,
    field: &[u8],
) -> Option<(&'a Expr, Span)> {
    let Stmt::Assign {
        targets,
        values,
        span,
    } = stmt
    else {
        return None;
    };
    let ([target], [value]) = (targets.as_slice(), values.exprs.as_slice()) else {
        return None;
    };
    let AssignTarget::Field {
        table,
        name,
        nav: false,
        ..
    } = target
    else {
        return None;
    };
    if !named(name, field) || !use_binding(unit, table, table_role) {
        return None;
    }
    Some((value, *span))
}

fn setmetatable(
    unit: &Unit<'_>,
    stmt: &Stmt,
    owner: BindingId,
    metatable: BindingId,
) -> Option<Span> {
    let Stmt::Call { call, span } = stmt else {
        return None;
    };
    let Expr::SuffixChain { base, steps, .. } = call else {
        return None;
    };
    let [
        Suffix::Call {
            args: Args::List(list),
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    let Expr::Name {
        name,
        span: global_span,
    } = base.as_ref()
    else {
        return None;
    };
    if !named(name, b"setmetatable") || !super::uses_implicit_root_env(unit, *global_span) {
        return None;
    }
    let [meta_owner, meta_table] = list.exprs.as_slice() else {
        return None;
    };
    if !use_binding(unit, meta_owner, owner) || !use_binding(unit, meta_table, metatable) {
        return None;
    }
    Some(*span)
}

fn field_read(unit: &Unit<'_>, stmt: &Stmt, owner: BindingId, field: &[u8]) -> Option<Span> {
    let Stmt::Return { values, .. } = stmt else {
        return None;
    };
    let [expr] = values.exprs.as_slice() else {
        return None;
    };
    let Expr::SuffixChain { base, steps, span } = expr else {
        return None;
    };
    let [
        Suffix::Field {
            name, nav: false, ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    if !named(name, field) || !use_binding(unit, base, owner) {
        return None;
    }
    Some(*span)
}

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    if !unit.resolution().errors.is_empty() {
        return None;
    }
    let [fallback_stmt, obj_stmt, mt_stmt, assigned, attach, returned] =
        unit.chunk().body.stmts.as_slice()
    else {
        return None;
    };
    let (fallback, fallback_span, field_span, stored) =
        number_table(unit, fallback_stmt, b"fallback", b"n", "7")?;
    let (obj, obj_span) = empty_table(unit, obj_stmt, b"obj")?;
    let (mt, mt_span) = empty_table(unit, mt_stmt, b"mt")?;
    if fallback == obj || fallback == mt || obj == mt {
        return None;
    }
    let (assigned_value, assign_span) = field_assign(unit, assigned, mt, b"__index")?;
    if !use_binding(unit, assigned_value, fallback) {
        return None;
    }
    let attach_span = setmetatable(unit, attach, obj, mt)?;
    let read_span = field_read(unit, returned, obj, b"n")?;
    if uses_of(unit, fallback) != 1
        || uses_of(unit, obj) != 2
        || uses_of(unit, mt) != 2
        || unit.resolution().uses.len() != 6
    {
        return None;
    }
    Some(Witness {
        lines: [
            fallback_span,
            field_span,
            obj_span,
            mt_span,
            assign_span,
            attach_span,
            read_span,
        ],
        stored,
        roles: [fallback, obj, mt],
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 1,
            bindings: 3,
            call_sites: 1,
            host_calls: 7,
            ast_nodes: 48,
            plan_nodes: 48,
            locals: 5,
            instructions: 8,
        },
    })
}

fn refusal(unit: &Unit<'_>, phase: Phase) -> PlanError {
    error(
        unit,
        phase,
        unit.chunk().body.span,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "table __index".into(),
            plan_shape: "different witness or exact read".into(),
        },
    )
}

fn calls(
    unit: &Unit<'_>,
    witness: &Witness,
    catalog: &HostApiCatalog,
    profile: &Profile,
    private: &HostApiCatalog,
    phase: Phase,
) -> Result<Vec<HostCallPlan>, PlanError> {
    let compiler = |op: CompilerOp, span: ast::Span| {
        let spec = profile.compiler_op(op).ok_or_else(|| {
            error(
                unit,
                phase,
                span,
                PlanErrorKind::MissingCatalogEntry {
                    name: op.name().into(),
                },
            )
        })?;
        match_target_spec(
            catalog,
            &spec,
            spec.name,
            span,
            diagnostic_position(unit, span),
            phase,
        )
    };
    let setmetatable = profile
        .builtins
        .iter()
        .find(|rule| rule.spelling == "setmetatable" && rule.mode.is_none())
        .ok_or_else(|| {
            error(
                unit,
                phase,
                witness.lines[5],
                PlanErrorKind::MissingCatalogEntry {
                    name: "setmetatable".into(),
                },
            )
        })?;
    let private_spec = |name: &str| {
        hosts::specs()
            .into_iter()
            .find(|(spec_name, ..)| *spec_name == name)
            .map(|(name, params, return_type)| HostTargetSpec {
                name,
                params,
                return_type,
            })
    };
    let private_target = |name: &str, span: ast::Span| {
        let spec = private_spec(name).ok_or_else(|| {
            error(
                unit,
                phase,
                span,
                PlanErrorKind::MissingCatalogEntry {
                    name: name.to_string(),
                },
            )
        })?;
        match_target_spec(
            private,
            &spec,
            spec.name,
            span,
            diagnostic_position(unit, span),
            phase,
        )
    };
    let planned = [
        compiler(CompilerOp::NewTable, witness.lines[0])?,
        compiler(CompilerOp::SetEdge, witness.lines[1])?,
        compiler(CompilerOp::NewTable, witness.lines[2])?,
        compiler(CompilerOp::NewTable, witness.lines[3])?,
        compiler(CompilerOp::SetEdge, witness.lines[4])?,
        match_target_spec(
            catalog,
            &setmetatable.target,
            setmetatable.target.name,
            witness.lines[5],
            diagnostic_position(unit, witness.lines[5]),
            phase,
        )?,
        private_target(hosts::INDEX, witness.lines[6])?,
    ];
    Ok(planned
        .into_iter()
        .enumerate()
        .map(|(id, target)| {
            let span = witness.lines[id];
            let position = diagnostic_position(unit, span);
            HostCallPlan {
                id: id as HostCallId,
                span,
                line: position.line,
                column: position.column,
                origin: HostOrigin::IndexMeta,
                target,
            }
        })
        .collect())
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
            mark_call(unit, draft, next, call.id, HostOrigin::IndexMeta, call.span)?;
        }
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
    witness: Witness,
) -> Result<PlannedUnit, PlanError> {
    let limit = profile.caps.collection_roots.min(S1A_ROOT_SLOTS);
    let phase = Phase::Plan;
    let private = hosts::catalog().map_err(|_| refusal(unit, phase))?;
    let mut planner = Planner::new(unit, catalog, profile, limit);
    planner.budget = witness.budget;
    planner.calls = calls(unit, &witness, catalog, profile, &private, phase)?;
    let draft = planner.into_draft(BlockPlan {
        span: unit.chunk().body.span,
        stmts: vec![],
    });
    let callable = CallablePlan::IndexFallback(Box::new(witness));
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
