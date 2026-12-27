//! One sealed return of the two canonical integers `2^3`.
//!
//! The source spelling is exactly `return 2^3`, with no spaces around `^`.
//! The emitter calls `math::powf` once and returns that scalar. It does not
//! fold the power to `8`.
//!
//! A nested power is a binary on the right, and a unary minus wraps the
//! power. Neither is two integer leaves, so this shape does not depend on
//! dispatch order. Six near misses stay with the ordinary planner, and none
//! is adapted: the spaced spelling, another two-literal spelling, a
//! parenthesized power, a local operand, a four-segment chain, and
//! `return 1 + 1`.

use super::exec_literal::{binary, canonical_integer, count_stmt, lone_return, return_span};
use super::*;
use ast::{BinOp, Span};

/// Return, the power, the base, and the exponent. This is the node count
/// `count_stmt` records for that tree, not a shared block-shape walk.
const RETURN_NODES: u32 = 4;
const POWER_TEXT: &str = "2^3";
const RETURN_TEXT: &str = "return 2^3";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) line: Span,
    pub(in super::super) base: u64,
    pub(in super::super) exponent: u64,
    pub(super) budget: Budget,
}

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let (stmt, expr) = lone_return(unit)?;
    let (left, right) = binary(expr, BinOp::Pow)?;
    let base = canonical_integer(left)?;
    let exponent = canonical_integer(right)?;
    let ast_nodes = count_stmt(stmt);
    if ast_nodes != RETURN_NODES {
        return None;
    }
    if unit.text(expr.span()) != POWER_TEXT || unit.text(return_span(stmt)) != RETURN_TEXT {
        return None;
    }
    Some(Witness {
        line: return_span(stmt),
        base,
        exponent,
        budget: Budget {
            source_bytes: unit.source_len(),
            // The root chunk. This shape emits no closure.
            blocks: 1,
            bindings: 0,
            // `math::powf` is a frontend builtin, not a Lua call site.
            call_sites: 0,
            host_calls: 0,
            ast_nodes,
            plan_nodes: ast_nodes,
            // One expression statement. The builtin call is nested in it.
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
            ast_shape: "return of 2^3".into(),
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
    let callable = CallablePlan::ReturnTwoLiteralPower(Box::new(witness));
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
