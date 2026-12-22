//! One sealed return of a parenthesized two-integer list indexed at 1.
//!
//! `return ({7,42})[1]` is not a folded 7. The emitter allocates the list,
//! writes both integers, then reads key 1. A local list belongs to the
//! numeric-list seal. A length read belongs to the length seal. This chunk
//! has no local and no length operator, so neither of those owns it.

use super::exec_literal::{canonical_integer, return_span};
use super::*;
use ast::{Expr, Field, Span, Stmt, Suffix};

const HOST_CALLS: u32 = 5;
const INSTRUCTIONS: u32 = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) line: Span,
    pub(in super::super) first: u64,
    pub(in super::super) second: u64,
    table: Span,
    first_span: Span,
    second_span: Span,
    index: Span,
    pub(super) budget: Budget,
}

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let stmts = unit.chunk().body.stmts.as_slice();
    let [stmt] = stmts else {
        return None;
    };
    let Stmt::Return { values, .. } = stmt else {
        return None;
    };
    let [expr] = values.exprs.as_slice() else {
        return None;
    };
    let Expr::SuffixChain { base, steps, .. } = expr else {
        return None;
    };
    let [
        Suffix::Index {
            key,
            nav: false,
            span: index,
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    let Expr::Paren { inner, .. } = base.as_ref() else {
        return None;
    };
    let Expr::Table {
        span: table,
        fields,
    } = inner.as_ref()
    else {
        return None;
    };
    let [
        Field::Item {
            span: first_span,
            value: first_expr,
        },
        Field::Item {
            span: second_span,
            value: second_expr,
        },
    ] = fields.as_slice()
    else {
        return None;
    };
    let first = canonical_integer(first_expr)?;
    let second = canonical_integer(second_expr)?;
    let key_bits = canonical_integer(key)?;
    if key_bits != 1.0f64.to_bits() {
        return None;
    }
    let resolution = unit.resolution();
    if !resolution.bindings.is_empty() || !resolution.uses.is_empty() {
        return None;
    }
    let ast_nodes = 9;
    Some(Witness {
        line: return_span(stmt),
        first,
        second,
        table: *table,
        first_span: *first_span,
        second_span: *second_span,
        index: *index,
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 1,
            bindings: 0,
            call_sites: 0,
            host_calls: HOST_CALLS,
            ast_nodes,
            plan_nodes: ast_nodes,
            instructions: INSTRUCTIONS,
            locals: 1,
        },
    })
}

fn refusal(unit: &Unit<'_>, phase: Phase) -> PlanError {
    error(
        unit,
        phase,
        unit.chunk().body.span,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "return of a parenthesized two-integer list indexed at 1".into(),
            plan_shape: "different witness".into(),
        },
    )
}

fn host_call(
    unit: &Unit<'_>,
    span: Span,
    id: HostCallId,
    op: CompilerOp,
    catalog: &HostApiCatalog,
    profile: &Profile,
    phase: Phase,
) -> Result<HostCallPlan, PlanError> {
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
    let position = diagnostic_position(unit, span);
    let target = resolve_target(catalog, profile, spec.name, span, position)?;
    Ok(HostCallPlan {
        id,
        span,
        line: position.line,
        column: position.column,
        origin: HostOrigin::Compiler(op),
        target,
    })
}

fn calls(
    unit: &Unit<'_>,
    witness: &Witness,
    catalog: &HostApiCatalog,
    profile: &Profile,
    phase: Phase,
) -> Result<Vec<HostCallPlan>, PlanError> {
    Ok(vec![
        host_call(
            unit,
            witness.table,
            0,
            CompilerOp::NewTable,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.first_span,
            1,
            CompilerOp::SetEdge,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.second_span,
            2,
            CompilerOp::SetEdge,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.index,
            3,
            CompilerOp::ReadNumber,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.line,
            4,
            CompilerOp::ReturnScalar,
            catalog,
            profile,
            phase,
        )?,
    ])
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
        let expected = derive(unit).ok_or_else(|| refusal(unit, phase))?;
        if self != &expected
            || draft.budget != expected.budget
            || !draft.chunk.stmts.is_empty()
            || !draft.bindings.is_empty()
            || !draft.sites.is_empty()
        {
            return Err(refusal(unit, phase));
        }
        let expected_calls = calls(unit, &expected, catalog, profile, phase)?;
        if draft.calls != expected_calls {
            return Err(refusal(unit, phase));
        }
        for call in &expected_calls {
            mark_call(unit, draft, next, call.id, call.origin, call.span)?;
        }
        validate_imports(unit, catalog, profile, draft)
    }
}

pub(super) fn seal(
    unit: &Unit<'_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    witness: Witness,
) -> Result<PlannedUnit, PlanError> {
    let limit = profile.caps.collection_roots.min(S1A_ROOT_SLOTS);
    let mut planner = Planner::new(unit, catalog, profile, limit);
    planner.budget = witness.budget;
    planner.calls = calls(unit, &witness, catalog, profile, Phase::Plan)?;
    let draft = planner.into_draft(BlockPlan {
        span: unit.chunk().body.span,
        stmts: vec![],
    });
    let callable = CallablePlan::ReturnListIndex(Box::new(witness));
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
