//! Exact seal for one table call through a raw `__call` function value.
//!
//! The function expression is admitted only as the value of `mt.__call` in
//! this five-statement chunk. The call reads that field from the receiver's
//! own metatable and passes the receiver as the first argument.
use super::super::host_owner::table_call as hosts;
use super::*;
use ast::{Args, BinOp, Expr, Span, Stmt, Suffix};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) lines: [Span; 5],
    pub(in super::super) addend: u64,
    pub(in super::super) argument: u64,
    roles: [BindingId; 4],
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

fn number(expr: &Expr) -> Option<u64> {
    let Expr::Number { raw, .. } = expr else {
        return None;
    };
    let value = raw.parse::<f64>().ok()?;
    value.is_finite().then(|| value.to_bits())
}

fn empty_table(unit: &Unit<'_>, stmt: &Stmt) -> Option<(BindingId, Span)> {
    let Stmt::Local { names, values, .. } = stmt else {
        return None;
    };
    let ([local_name], [table]) = (names.as_slice(), values.exprs.as_slice()) else {
        return None;
    };
    if local_name.const_binding {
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

fn param_plus_literal(unit: &Unit<'_>, expr: &Expr, param: BindingId) -> Option<u64> {
    let (left, right) = match expr {
        Expr::Binary {
            op: BinOp::Add,
            left,
            right,
            ..
        } => (left.as_ref(), right.as_ref()),
        Expr::BinaryChain { base, steps, .. } => {
            let [step] = steps.as_slice() else {
                return None;
            };
            if step.op != BinOp::Add {
                return None;
            }
            (base.as_ref(), &step.expr)
        }
        _ => return None,
    };
    if !use_binding(unit, left, param) {
        return None;
    }
    number(right)
}

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    if !unit.resolution().errors.is_empty() {
        return None;
    }
    let [obj_stmt, mt_stmt, assigned, attach, returned] = unit.chunk().body.stmts.as_slice()
    else {
        return None;
    };
    let (obj, obj_span) = empty_table(unit, obj_stmt)?;
    let (mt, mt_span) = empty_table(unit, mt_stmt)?;
    if obj == mt {
        return None;
    }

    let Stmt::Assign {
        targets,
        values,
        ..
    } = assigned
    else {
        return None;
    };
    let ([target], [function]) = (targets.as_slice(), values.exprs.as_slice()) else {
        return None;
    };
    let ast::AssignTarget::Field {
        table,
        name,
        nav: false,
        ..
    } = target
    else {
        return None;
    };
    if name.bytes != b"__call" || !use_binding(unit, table, mt) {
        return None;
    }
    let Expr::Function { body, span: function_span } = function else {
        return None;
    };
    if body.vararg || body.self_param || body.params.len() != 2 {
        return None;
    }
    let [self_name, param_name] = body.params.as_slice() else {
        return None;
    };
    let [Stmt::Return { values, .. }] = body.body.stmts.as_slice() else {
        return None;
    };
    let [body_expr] = values.exprs.as_slice() else {
        return None;
    };
    let self_role = binding(unit, self_name.span, resolve::BindingKind::Param)?;
    let param_role = binding(unit, param_name.span, resolve::BindingKind::Param)?;
    let addend = param_plus_literal(unit, body_expr, param_role)?;
    if uses_of(unit, obj) != 2
        || uses_of(unit, mt) != 2
        || uses_of(unit, self_role) != 0
        || uses_of(unit, param_role) != 1
        || unit.resolution().uses.len() != 6
    {
        return None;
    }

    let Stmt::Call { call, span: attach_span } = attach else {
        return None;
    };
    let Expr::SuffixChain {
        base,
        steps,
        ..
    } = call
    else {
        return None;
    };
    let [Suffix::Call {
        args: Args::List(list),
        nav: false,
        ..
    }] = steps.as_slice()
    else {
        return None;
    };
    let Expr::Name { name, span: global_span } = base.as_ref() else {
        return None;
    };
    if name.bytes != b"setmetatable" || !super::uses_implicit_root_env(unit, *global_span) {
        return None;
    }
    let [meta_owner, meta_table] = list.exprs.as_slice() else {
        return None;
    };
    if !use_binding(unit, meta_owner, obj) || !use_binding(unit, meta_table, mt) {
        return None;
    }

    let Stmt::Return { values, .. } = returned else {
        return None;
    };
    let [call_expr] = values.exprs.as_slice() else {
        return None;
    };
    let Expr::SuffixChain {
        base,
        steps,
        span: call_span,
    } = call_expr
    else {
        return None;
    };
    let [Suffix::Call {
        args: Args::List(list),
        nav: false,
        ..
    }] = steps.as_slice()
    else {
        return None;
    };
    if !use_binding(unit, base, obj) {
        return None;
    }
    let [argument] = list.exprs.as_slice() else {
        return None;
    };
    let argument = number(argument)?;
    Some(Witness {
        lines: [obj_span, mt_span, *function_span, *attach_span, *call_span],
        addend,
        argument,
        roles: [obj, mt, self_role, param_role],
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 2, // root chunk plus the one emitted closure frame
            bindings: 4, // two table locals and the function's two parameters
            call_sites: 2, // setmetatable and the table call
            host_calls: 5,
            // Cap for this chunk with the function body descended. The shared
            // block walker would charge the function expression as one node.
            ast_nodes: 40,
            plan_nodes: 40,
            locals: 7,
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
            ast_shape: "table __call".into(),
            plan_shape: "different witness or exact call".into(),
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
        resolve_target(
            catalog,
            profile,
            spec.name,
            span,
            diagnostic_position(unit, span),
        )
        .map_err(|mut error| {
            error.phase = phase;
            error
        })
    };
    let setmetatable = profile
        .builtins
        .iter()
        .find(|rule| rule.spelling == "setmetatable" && rule.mode.is_none())
        .ok_or_else(|| {
            error(
                unit,
                phase,
                witness.lines[3],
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
        compiler(CompilerOp::NewTable, witness.lines[1])?,
        private_target(hosts::INSTALL, witness.lines[2])?,
        match_target_spec(
            catalog,
            &setmetatable.target,
            setmetatable.target.name,
            witness.lines[3],
            diagnostic_position(unit, witness.lines[3]),
            phase,
        )?,
        private_target(hosts::READ, witness.lines[4])?,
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
                origin: HostOrigin::TableCall,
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
            mark_call(
                unit,
                draft,
                next,
                call.id,
                HostOrigin::TableCall,
                call.span,
            )?;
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
    let callable = CallablePlan::TableCall(Box::new(witness));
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
