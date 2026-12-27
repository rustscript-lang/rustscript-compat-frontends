//! One sealed return of three canonical integers raised right-associatively.
//!
//! `return 2^3^2` is `2^(3^2)`, not `(2^3)^2`. The parser already nests the
//! right power. The emitter emits that nesting as two `math::powf` calls. It
//! does not fold the power to `512`, and it does not swap the association.

use super::exec_literal::{binary, canonical_integer, count_stmt, lone_return, return_span};
use super::*;
use ast::{BinOp, Span};

/// Return, outer power, base, inner power, and the two inner integers.
const RETURN_NODES: u32 = 6;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) line: Span,
    pub(in super::super) base: u64,
    pub(in super::super) exponent_base: u64,
    pub(in super::super) exponent_exp: u64,
    pub(super) budget: Budget,
}

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let (stmt, expr) = lone_return(unit)?;
    let (left, right) = binary(expr, BinOp::Pow)?;
    let base = canonical_integer(left)?;
    let (exp_base, exp_exp) = binary(right, BinOp::Pow)?;
    let exponent_base = canonical_integer(exp_base)?;
    let exponent_exp = canonical_integer(exp_exp)?;
    let ast_nodes = count_stmt(stmt);
    if ast_nodes != RETURN_NODES {
        return None;
    }
    Some(Witness {
        line: return_span(stmt),
        base,
        exponent_base,
        exponent_exp,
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
            ast_shape: "return of a right-associative power of three integers".into(),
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
    let callable = CallablePlan::ReturnRightPower(Box::new(witness));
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
