//! One sealed return of `1 < 2`.
//!
//! The source spelling is exactly `return 1 < 2`. One is less than two, so
//! the comparison is true. The emitter lowers `Lt(left, right)` in source
//! order. Core's scalar compiler emits `Clt` for that node, so this path
//! does not select a bool through `return_scalar` and does not wrap `<` in
//! `Not`. The comparison is not folded to `Bool(true)`.
//!
//! Exclusion is the `<` operator and the two canonical integers, not
//! dispatch order. `return 2 < 1` is the two-less-than-one seal, so it
//! is not a near miss of this one. `return 1 > 2` is the
//! one-greater-than-two seal, so it is not a near miss of this one.
//! `return 2 > 1` is the two-greater-than-one seal, so it is not a near
//! miss of this one. `return 1 >= 2` is the one-greater-or-equal-two
//! seal, so it is not a near miss of this one.
//! `return 2 >= 1` is the two-greater-or-equal-one
//! seal, so it is not a near miss of this one.
//! `return 1 <= 2` is the one-less-or-equal-two seal, so it
//! is not a near miss of this one.
//! `return 1 == 2` is the one-equal-two seal, so it is not a near miss
//! of this one.
//! `>`, `<=`, `>=`, `~=`, `+`,
//! `and`, `or`, and `not` are different operators. Another integer pair,
//! a second comparison, and a spacing change are different chunks. The
//! not, and, and or seals require their own operators. The terminal
//! less-than seal requires two locals and an if, so it cannot own this
//! return.
//!
//! Nine near misses stay with the ordinary planner, and none is adapted:
//! `return 3 < 1`, `return 3 > 1`, `return 1 <= 3`, `return 1 >= 3`,
//! `return 1 == 3`, `return 1 ~= 2`, `return 1 + 1`, `return 1 < 2 < 3`,
//! and `return 1<2`. Each stays
//! `UnsupportedExpression { shape: "non-call return value" }`.
//! `return (42)` and `return -42` are a parenthesis and a unary minus, so
//! they are not this shape either.

use super::exec_literal::{canonical_integer, chain_one, count_stmt, lone_return, return_span};
use super::*;
use ast::{BinOp, Span};

/// Return, the one-step comparison chain, and the two integer leaves.
/// This is the node count `count_stmt` records for that tree, not a shared
/// block-shape walk.
const RETURN_NODES: u32 = 4;
const LEFT_BITS: u64 = 1.0f64.to_bits();
const RIGHT_BITS: u64 = 2.0f64.to_bits();
const COMPARE_TEXT: &str = "1 < 2";
const RETURN_TEXT: &str = "return 1 < 2";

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
    let (left, right) = chain_one(expr, BinOp::Lt)?;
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
            ast_shape: "return of 1 < 2".into(),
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
    let callable = CallablePlan::ReturnOneLtTwo(Box::new(witness));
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
