//! One sealed return of a negated power of two canonical integers.
//!
//! `return -2^2` is `-(2^2)`, not `(-2)^2`. Unary minus binds looser than
//! `^`. The emitter calls `math::powf` and then negates. It does not fold
//! the power to `-4`. A sum stays refused.

use super::exec_literal::{
    canonical_integer, count_stmt, lone_return, return_span, unary, binary,
};
use super::*;
use ast::{BinOp, Span, UnOp};

/// Return, unary minus, power, base, and exponent.
const RETURN_NODES: u32 = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) line: Span,
    pub(in super::super) base: u64,
    pub(in super::super) exponent: u64,
    pub(super) budget: Budget,
}

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let (stmt, expr) = lone_return(unit)?;
    let inner = unary(expr, UnOp::Neg)?;
    let (left, right) = binary(inner, BinOp::Pow)?;
    let base = canonical_integer(left)?;
    let exponent = canonical_integer(right)?;
    let ast_nodes = count_stmt(stmt);
    if ast_nodes != RETURN_NODES {
        return None;
    }
    Some(Witness {
        line: return_span(stmt),
        base,
        exponent,
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 1,
            bindings: 0,
            call_sites: 0,
            host_calls: 0,
            ast_nodes,
            plan_nodes: ast_nodes,
            instructions: 1,
            locals: 0,
        },
    })
}

fn refusal(unit: &Unit<'_>, phase: Phase) -> PlanError {
    error(
        unit,
        phase,
        unit.chunk().body.span,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "return of a negated power of two integers".into(),
            plan_shape: "different witness".into(),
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
        _next: &mut usize,
    ) -> Result<(), PlanError> {
        let phase = Phase::Validate;
        let expected = derive(unit).ok_or_else(|| refusal(unit, phase))?;
        if self != &expected
            || draft.budget != expected.budget
            || !draft.chunk.stmts.is_empty()
            || !draft.bindings.is_empty()
            || !draft.sites.is_empty()
            || !draft.calls.is_empty()
        {
            return Err(refusal(unit, phase));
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
    let draft = planner.into_draft(BlockPlan {
        span: unit.chunk().body.span,
        stmts: vec![],
    });
    let callable = CallablePlan::ReturnNegatedPower(Box::new(witness));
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
