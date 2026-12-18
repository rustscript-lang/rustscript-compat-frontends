//! One sealed return of integer zero short-circuited with a short string.
//!
//! `return 0 and "yes"` must yield the string. Zero is Lua-truthy. The
//! emitter compares the zero with nil and false, then selects the string or
//! the zero through `return_scalar`. It does not fold the `and` to the
//! string, and it does not use Core boolean `and`. A sum stays refused.

use super::exec_literal::{
    canonical_integer, chain_one, count_stmt, lone_return, return_span, short_string,
};
use super::*;
use ast::{BinOp, Span};

/// Return, chain, the zero, and the string.
const RETURN_NODES: u32 = 4;
const SCALAR_CALL: HostCallId = 0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) line: Span,
    pub(in super::super) text: String,
    pub(super) budget: Budget,
}

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let (stmt, expr) = lone_return(unit)?;
    let (left, right) = chain_one(expr, BinOp::And)?;
    if canonical_integer(left)? != 0.0f64.to_bits() {
        return None;
    }
    let text = short_string(right)?;
    let ast_nodes = count_stmt(stmt);
    if ast_nodes != RETURN_NODES {
        return None;
    }
    Some(Witness {
        line: return_span(stmt),
        text,
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 1,
            bindings: 0,
            call_sites: 0,
            host_calls: 1,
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
            ast_shape: "return of zero and a short string".into(),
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
    let callable = CallablePlan::ReturnZeroAndString(Box::new(witness));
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
