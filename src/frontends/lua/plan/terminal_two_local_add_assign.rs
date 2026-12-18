//! One sealed terminal addition assignment between two numeric chunk locals.
//!
//! The chunk is exactly two canonical integer declarations, assignment of the
//! first binding plus the second, then a terminal read of the first binding.
//! Resolver identity pins the ordered operands and target. Reversing the
//! operands is outside this witness. The emitter loads the left slot then the
//! right slot, adds once, stores back into the left slot and reads it again
//! without folding.

use super::terminal_add_assign_common as common;
use super::*;

const NAME_USES: usize = 4;
const DECLARATIONS: usize = 2;
const DECLARATION_NODES: u32 = 2;
const ASSIGN_NODES: u32 = 5;
const RETURN_NODES: u32 = 2;
const EMITTED_STATEMENTS: u32 = 4;
const EMITTED_LOCALS: u32 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) lines: Vec<ast::Span>,
    pub(in super::super) initialisers: Vec<u64>,
    left: BindingId,
    right: BindingId,
    budget: Budget,
}

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let [left_stmt, right_stmt, assignment, return_stmt] = unit.chunk().body.stmts.as_slice()
    else {
        return None;
    };
    let left = common::declared(unit, left_stmt)?;
    let right = common::declared(unit, right_stmt)?;
    if left.binding == right.binding || left.name == right.name {
        return None;
    }
    let value = common::assigned_value(unit, assignment, left.binding)?;
    let (operand_left, operand_right) = common::add_of_two_names(value)?;
    let returned = common::returned_name(return_stmt)?;
    if !common::role_use(unit, operand_left, left.binding)
        || !common::role_use(unit, operand_right, right.binding)
        || !common::role_use(unit, returned, left.binding)
    {
        return None;
    }

    let resolution = unit.resolution();
    if resolution.bindings.len() != DECLARATIONS || resolution.uses.len() != NAME_USES {
        return None;
    }
    for declared in [&left, &right] {
        let resolved = resolution.bindings.get(declared.binding)?;
        if resolved.function_id != 0
            || resolved.kind != resolve::BindingKind::Local
            || resolved.const_binding
            || resolved.name != declared.name
        {
            return None;
        }
    }
    let ast_nodes = unit
        .chunk()
        .body
        .stmts
        .iter()
        .map(common::count_stmt)
        .sum::<u32>();
    let expected_nodes = u32::try_from(DECLARATIONS)
        .unwrap_or(u32::MAX)
        .saturating_mul(DECLARATION_NODES)
        .saturating_add(ASSIGN_NODES)
        .saturating_add(RETURN_NODES);
    if ast_nodes != expected_nodes {
        return None;
    }
    let declared_count = u32::try_from(DECLARATIONS).unwrap_or(u32::MAX);
    Some(Witness {
        lines: vec![
            left.span,
            right.span,
            stmt_span(assignment),
            stmt_span(return_stmt),
        ],
        initialisers: vec![left.bits, right.bits],
        left: left.binding,
        right: right.binding,
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 1,
            bindings: declared_count,
            call_sites: 0,
            host_calls: 0,
            ast_nodes,
            plan_nodes: ast_nodes,
            instructions: EMITTED_STATEMENTS,
            locals: EMITTED_LOCALS,
        },
    })
}

fn refusal(unit: &Unit<'_>, phase: Phase) -> PlanError {
    error(
        unit,
        phase,
        unit.chunk().body.span,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "assignment of the first numeric local plus the second".into(),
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
        let expected = derive(unit).ok_or_else(|| refusal(unit, Phase::Validate))?;
        if *self != expected
            || draft.budget != expected.budget
            || !draft.chunk.stmts.is_empty()
            || !draft.bindings.is_empty()
            || !draft.sites.is_empty()
            || !draft.calls.is_empty()
        {
            return Err(refusal(unit, Phase::Validate));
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
    let callable = CallablePlan::TerminalTwoLocalAddAssign(Box::new(witness));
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
