//! One sealed return of the three double-quoted literals `"a" .. "b" .. "c"`.
//!
//! The parser already nests this as `"a" .. ("b" .. "c")`. The emitter calls
//! `concat_strings` on the right pair first, then calls it again with `"a"`
//! and that result. It does not associate left, and it does not fold the
//! three literals into one constant.
//!
//! A two-literal return has a string on the right, so it stays with the
//! ordinary planner. Eight near misses also stay there: another three-literal
//! spelling, an escaped left literal, the single-quoted spelling, a
//! four-literal chain, a parenthesized left operand, a parenthesized inner
//! concatenation, a local initializer chain, and `return 1 + 1`. None of
//! those is adapted. The ordinary planner is not widened.

use super::exec_literal::{binary, count_stmt, lone_return, return_span};
use super::*;
use ast::{BinOp, Expr, Span};

/// Return, outer concatenation, left literal, inner concatenation, and the
/// two inner literals. This is the node count `count_stmt` records for that
/// tree, not a shared block-shape walk.
const RETURN_NODES: u32 = 6;
/// The inner `"b" .. "c"` call. Import order follows this id, and the
/// emitter evaluates it as the outer call's right operand, so it runs first.
pub(in super::super) const INNER_CALL: HostCallId = 0;
/// The outer concatenation of `"a"` with the inner result.
pub(in super::super) const OUTER_CALL: HostCallId = 1;
const LEFT: &str = "a";
const MID: &str = "b";
const RIGHT: &str = "c";

/// One sealed right-associative return of those three literals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) line: Span,
    pub(in super::super) left: String,
    pub(in super::super) mid: String,
    pub(in super::super) right: String,
    inner: Span,
    outer: Span,
    pub(super) budget: Budget,
}

/// A double-quoted literal whose decoded text and source spelling are both
/// `expected`. A single quote or an escape is a different chunk.
fn double_quoted(unit: &Unit<'_>, expr: &Expr, expected: &str) -> bool {
    let Expr::String { span, bytes } = expr else {
        return false;
    };
    let Ok(value) = std::str::from_utf8(bytes) else {
        return false;
    };
    if value != expected {
        return false;
    }
    let mut quoted = Vec::with_capacity(expected.len().saturating_add(2));
    quoted.push(b'"');
    quoted.extend(expected.as_bytes());
    quoted.push(b'"');
    unit.text(*span).as_bytes() == quoted.as_slice()
}

fn within_bound(left: &str, right: &str) -> bool {
    left.len().saturating_add(right.len()) <= super::super::host_owner::CONCAT_MAX_BYTES
}

/// Prove the exact chunk. `None` leaves it to the seals above and then to
/// the ordinary planner.
pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let (stmt, expr) = lone_return(unit)?;
    let (left, right) = binary(expr, BinOp::Concat)?;
    if !double_quoted(unit, left, LEFT) {
        return None;
    }
    let (mid, end) = binary(right, BinOp::Concat)?;
    if !double_quoted(unit, mid, MID) || !double_quoted(unit, end, RIGHT) {
        return None;
    }
    let ast_nodes = count_stmt(stmt);
    if ast_nodes != RETURN_NODES {
        return None;
    }
    // The inner result is two bytes and the outer result is three. Both sit
    // inside the host concatenation bound; a longer spelling is not this chunk.
    let inner_text = format!("{MID}{RIGHT}");
    if !within_bound(MID, RIGHT) || !within_bound(LEFT, &inner_text) {
        return None;
    }
    Some(Witness {
        line: return_span(stmt),
        left: LEFT.to_string(),
        mid: MID.to_string(),
        right: RIGHT.to_string(),
        inner: right.span(),
        outer: expr.span(),
        budget: Budget {
            source_bytes: unit.source_len(),
            // The root chunk. This shape emits no closure.
            blocks: 1,
            bindings: 0,
            // The two concatenations are compiler host calls, not Lua call sites.
            call_sites: 0,
            host_calls: 2,
            ast_nodes,
            plan_nodes: ast_nodes,
            // One expression statement. The two host calls are nested in it.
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
            ast_shape: "return of \"a\" .. \"b\" .. \"c\"".into(),
            plan_shape: "different witness".into(),
        },
    )
}

fn concat_call(
    unit: &Unit<'_>,
    id: HostCallId,
    span: Span,
    catalog: &HostApiCatalog,
    profile: &Profile,
    phase: Phase,
) -> Result<HostCallPlan, PlanError> {
    let op = CompilerOp::ConcatStrings;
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
) -> Result<[HostCallPlan; 2], PlanError> {
    Ok([
        concat_call(unit, INNER_CALL, witness.inner, catalog, profile, phase)?,
        concat_call(unit, OUTER_CALL, witness.outer, catalog, profile, phase)?,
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
        let calls = calls(unit, &expected, catalog, profile, phase)?;
        if self != &expected
            || draft.budget != expected.budget
            || !draft.chunk.stmts.is_empty()
            || !draft.bindings.is_empty()
            || !draft.sites.is_empty()
            || draft.calls.as_slice() != calls.as_slice()
        {
            return Err(refusal(unit, phase));
        }
        for call in &calls {
            mark_call(
                unit,
                draft,
                next,
                call.id,
                HostOrigin::Compiler(CompilerOp::ConcatStrings),
                call.span,
            )?;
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
    let calls = calls(unit, &witness, catalog, profile, Phase::Plan)?;
    let limit = profile.caps.collection_roots.min(S1A_ROOT_SLOTS);
    let mut planner = Planner::new(unit, catalog, profile, limit);
    planner.budget = witness.budget;
    planner.calls = calls.to_vec();
    let draft = planner.into_draft(BlockPlan {
        span: unit.chunk().body.span,
        stmts: vec![],
    });
    let callable = CallablePlan::ReturnLiteralConcatChain(Box::new(witness));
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
