//! One sealed return of `1 <= 2`.
//!
//! The source spelling is exactly `return 1 <= 2`. One is less than or
//! equal to two, so the comparison is true. IR has no `Le`. The emitter
//! lowers `Not(Gt(left, right))` in source order, the same mapping
//! `compare_expr` records for `<=`. Core's scalar compiler emits `Cgt` for
//! the inner `Gt` and then `Not`. This path does not select a bool through
//! `return_scalar`, does not fold the comparison to `Bool(true)`, and does
//! not allocate comparison temps or emit `Or` / `Eq`.
//!
//! Exclusion is the `<=` operator and the two canonical integers, not
//! dispatch order. `return 1 < 2` and `return 2 < 1` are `<`, so the seals
//! above own them. `return 1 > 2` and `return 2 > 1` are `>`, so the seals
//! above own them. `return 1 >= 2` and `return 2 >= 1` are `>=`, so the
//! the seals above own them. `return 2 <= 1` has those operands reversed, so
//! the seal below owns it. `return 1 == 2` is the one-equal-two seal, so
//! it is not a near miss of this one. `return 1 <= 3` and `return 4 <= 1`
//! are other integers. `~=`, `+`, `and`, `or`, and `not` are different
//! operators. A second comparison and a spacing change are different
//! chunks. An if condition is not a lone return, so this seal does not own
//! the ordinary planner's `<=` condition refusal. The terminal less-than
//! seal requires two locals and an if, so it cannot own this return.
//!
//! Four near misses stay with the ordinary planner, and none is adapted:
//! `return 1 <= 3`, `return 4 <= 1`, `return 1 == 3`, and `return 1 + 1`.
//! Each stays `UnsupportedExpression { shape: "non-call return value" }`.
//! `return (42)` and `return -42` are a parenthesis and a unary minus, so
//! they are not this shape either.
//!
//! `plan::plan` still refuses this spelling. This witness is only reached
//! from `seal_source`.

use super::exec_literal::{canonical_integer, chain_one, count_stmt, lone_return, return_span};
use super::*;
use ast::{BinOp, Span};

/// Return, the one-step `<=` chain, and the two integer leaves.
/// `count_stmt` charges 1 for the return, 1 for the chain, and 1 for each
/// number, so this shape is 4. It is not a shared block-shape walk.
const RETURN_NODES: u32 = 4;
const LEFT_BITS: u64 = 1.0f64.to_bits();
const RIGHT_BITS: u64 = 2.0f64.to_bits();
const COMPARE_TEXT: &str = "1 <= 2";
const RETURN_TEXT: &str = "return 1 <= 2";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) line: Span,
    pub(in super::super) left: u64,
    pub(in super::super) right: u64,
    pub(super) budget: Budget,
}

fn exact_chunk(unit: &Unit<'_>) -> bool {
    let source = unit.text(Span::new(0, unit.source_len() as usize));
    let body = source.strip_suffix('\n').unwrap_or(source);
    body == RETURN_TEXT
}

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let (stmt, expr) = lone_return(unit)?;
    let (left, right) = chain_one(expr, BinOp::Le)?;
    let left_bits = canonical_integer(left)?;
    let right_bits = canonical_integer(right)?;
    if left_bits != LEFT_BITS || right_bits != RIGHT_BITS {
        return None;
    }
    let ast_nodes = count_stmt(stmt);
    if ast_nodes != RETURN_NODES {
        return None;
    }
    if !exact_chunk(unit)
        || unit.text(expr.span()) != COMPARE_TEXT
        || unit.text(return_span(stmt)) != RETURN_TEXT
    {
        return None;
    }
    Some(Witness {
        line: return_span(stmt),
        left: left_bits,
        right: right_bits,
        budget: Budget {
            source_bytes: unit.source_len(),
            // The root chunk. This shape emits no closure.
            blocks: 1,
            bindings: 0,
            call_sites: 0,
            host_calls: 0,
            ast_nodes,
            plan_nodes: ast_nodes,
            // One expression statement. The comparison is that statement.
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
            ast_shape: "return of 1 <= 2".into(),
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
    let callable = CallablePlan::ReturnOneLeTwo(Box::new(witness));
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
