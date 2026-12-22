//! Exact seal for one colon method: define it on a table local, then call it.
//!
//! `self` is the method receiver, not an extra parameter written in the source.
//! The call evaluates that receiver once and passes the same value as `self`.
use super::super::host_owner::method_call as hosts;
use super::*;
use ast::{Args, BinOp, Expr, Field, Span, Stmt, Suffix};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) lines: [Span; 5],
    pub(in super::super) field: String,
    pub(in super::super) method: String,
    pub(in super::super) init: u64,
    pub(in super::super) argument: u64,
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

fn utf8(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    (!text.is_empty() && !text.starts_with("__")).then(|| text.to_string())
}

fn number(expr: &Expr) -> Option<u64> {
    let Expr::Number { raw, .. } = expr else {
        return None;
    };
    let value = raw.parse::<f64>().ok()?;
    value.is_finite().then(|| value.to_bits())
}

fn self_field(unit: &Unit<'_>, expr: &Expr, self_role: BindingId) -> Option<String> {
    let Expr::SuffixChain { base, steps, .. } = expr else {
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
    if !use_binding(unit, base, self_role) {
        return None;
    }
    utf8(&name.bytes)
}

fn field_plus_param(
    unit: &Unit<'_>,
    expr: &Expr,
    self_role: BindingId,
    param_role: BindingId,
) -> Option<String> {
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
    let field = self_field(unit, left, self_role)?;
    use_binding(unit, right, param_role).then_some(field)
}

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let [local, function, returned] = unit.chunk().body.stmts.as_slice() else {
        return None;
    };
    let Stmt::Local { names, values, .. } = local else {
        return None;
    };
    let ([local_name], [table]) = (names.as_slice(), values.exprs.as_slice()) else {
        return None;
    };
    if local_name.const_binding {
        return None;
    }
    let Expr::Table {
        fields,
        span: table_span,
        ..
    } = table
    else {
        return None;
    };
    let [
        Field::Name {
            name: field_name,
            value: field_value,
            span: field_span,
            ..
        },
    ] = fields.as_slice()
    else {
        return None;
    };
    let field = utf8(&field_name.bytes)?;
    let init = number(field_value)?;
    let owner = binding(unit, local_name.name.span, resolve::BindingKind::Local)?;

    let Stmt::Function {
        name,
        body,
        span: function_span,
    } = function
    else {
        return None;
    };
    if name.external {
        return None;
    }
    let [base] = name.segments.as_slice() else {
        return None;
    };
    let method_name = name.method.as_ref()?;
    let method = utf8(&method_name.bytes)?;
    if method == field
        || !unit
            .use_at(base.span)
            .is_some_and(|site| site.binding == Some(owner))
    {
        return None;
    }
    if body.vararg || !body.self_param || body.params.len() != 1 {
        return None;
    }
    let [param] = body.params.as_slice() else {
        return None;
    };
    let [Stmt::Return { values, .. }] = body.body.stmts.as_slice() else {
        return None;
    };
    let [body_expr] = values.exprs.as_slice() else {
        return None;
    };
    let self_role = binding(unit, body.span, resolve::BindingKind::SelfParam)?;
    let param_role = binding(unit, param.span, resolve::BindingKind::Param)?;
    let body_field = field_plus_param(unit, body_expr, self_role, param_role)?;
    if body_field != field {
        return None;
    }
    let field_read = match body_expr {
        Expr::Binary { left, .. } => left.span(),
        Expr::BinaryChain { base, .. } => base.span(),
        _ => return None,
    };

    let Stmt::Return {
        values,
        span: return_span,
    } = returned
    else {
        return None;
    };
    let [call] = values.exprs.as_slice() else {
        return None;
    };
    let Expr::SuffixChain {
        base,
        steps,
        span: call_span,
    } = call
    else {
        return None;
    };
    let [
        Suffix::Method {
            method: called,
            args,
            receiver_nav: false,
            method_nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    if !called.is(&method) || !use_binding(unit, base, owner) {
        return None;
    }
    let Args::List(list) = args else {
        return None;
    };
    let [argument] = list.exprs.as_slice() else {
        return None;
    };
    let argument = number(argument)?;
    let _ = (table_span, return_span);
    Some(Witness {
        lines: [
            table.span(),
            *field_span,
            *function_span,
            field_read,
            *call_span,
        ],
        field,
        method,
        init,
        argument,
        roles: [owner, self_role, param_role],
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 2,
            bindings: 3,
            call_sites: 0,
            host_calls: 5,
            ast_nodes: 32,
            plan_nodes: 32,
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
            ast_shape: "method call".into(),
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
        private_target(hosts::INSTALL, witness.lines[2])?,
        compiler(CompilerOp::ReadNamedNumber, witness.lines[3])?,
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
                origin: HostOrigin::MethodCall,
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
        let _ = self.roles;
        for call in expected_calls {
            mark_call(
                unit,
                draft,
                next,
                call.id,
                HostOrigin::MethodCall,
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
    let callable = CallablePlan::MethodCall(Box::new(witness));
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
