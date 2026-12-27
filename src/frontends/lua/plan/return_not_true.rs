//! One sealed return of unary `not` applied to true.
//!
//! The source spelling is exactly `return not true`. True is Lua-truthy, so
//! `not` is false. The emitter compares that true with nil, then with false.
//! Neither comparison matches, so it returns `Bool(false)` through
//! `return_scalar`. A match returns `Bool(true)` through `return_scalar`.
//! It does not fold the `not` to `Bool(false)`, and it does not use Core's
//! boolean `not`. The short-circuit seal's `Not` is a condition, not this
//! return.
//!
//! Exclusion is the unary `not` and the true operand, not dispatch order.
//! False, nil, a number, a second `not`, `and`, and `or` are different
//! shapes. Five near misses stay with the ordinary planner, and none is
//! adapted: `return not nil`, `return not 0`, `return not 1`,
//! `return not not true`, and `return 1 + 1`. The first four stay
//! `UnsupportedCall { shape: "non-chain call expression" }`. `return 1 + 1`
//! stays `UnsupportedExpression { shape: "non-call return value" }`.
//! `return not false` is the false operand, so it is not this seal.
//! `return (42)` and `return -42` are a parenthesis and a unary minus, so
//! they are not this shape either.

use super::exec_literal::{count_stmt, lone_return, return_span, unary};
use super::*;
use ast::{Expr, Span, UnOp};

/// Return, the unary `not`, and the true leaf. This is the node count
/// `count_stmt` records for that tree, not a shared block-shape walk and not
/// the binary return-and-string count.
const RETURN_NODES: u32 = 3;
const NOT_TEXT: &str = "not true";
const RETURN_TEXT: &str = "return not true";
const SCALAR_CALL: HostCallId = 0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) line: Span,
    pub(super) budget: Budget,
}

fn is_true(expr: &Expr) -> bool {
    matches!(expr, Expr::Bool { value: true, .. })
}

fn exact_chunk(unit: &Unit<'_>) -> bool {
    let source = unit.text(Span::new(0, unit.source_len() as usize));
    let body = source.strip_suffix('\n').unwrap_or(source);
    body == RETURN_TEXT
}

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let (stmt, expr) = lone_return(unit)?;
    let operand = unary(expr, UnOp::Not)?;
    if !is_true(operand) {
        return None;
    }
    let ast_nodes = count_stmt(stmt);
    if ast_nodes != RETURN_NODES {
        return None;
    }
    if !exact_chunk(unit)
        || unit.text(expr.span()) != NOT_TEXT
        || unit.text(return_span(stmt)) != RETURN_TEXT
    {
        return None;
    }
    Some(Witness {
        line: return_span(stmt),
        budget: Budget {
            source_bytes: unit.source_len(),
            // The root chunk. This shape emits no closure.
            blocks: 1,
            bindings: 0,
            // `return_scalar` is a compiler host call, not a Lua call site.
            call_sites: 0,
            host_calls: 1,
            ast_nodes,
            plan_nodes: ast_nodes,
            // One expression statement. The comparisons are nested in it.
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
            ast_shape: "return of not true".into(),
            plan_shape: "different witness".into(),
        },
    )
}

fn scalar_call(
    unit: &Unit<'_>,
    span: Span,
    catalog: &HostApiCatalog,
    profile: &Profile,
    phase: Phase,
) -> Result<HostCallPlan, PlanError> {
    let op = CompilerOp::ReturnScalar;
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
        id: SCALAR_CALL,
        span,
        line: position.line,
        column: position.column,
        origin: HostOrigin::Compiler(op),
        target,
    })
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
        let call = scalar_call(unit, expected.line, catalog, profile, phase)?;
        let [found] = draft.calls.as_slice() else {
            return Err(refusal(unit, phase));
        };
        if found != &call {
            return Err(refusal(unit, phase));
        }
        mark_call(
            unit,
            draft,
            next,
            SCALAR_CALL,
            HostOrigin::Compiler(CompilerOp::ReturnScalar),
            expected.line,
        )?;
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
    planner.calls.push(scalar_call(
        unit,
        witness.line,
        catalog,
        profile,
        Phase::Plan,
    )?);
    let draft = planner.into_draft(BlockPlan {
        span: unit.chunk().body.span,
        stmts: vec![],
    });
    let callable = CallablePlan::ReturnNotTrue(Box::new(witness));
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
