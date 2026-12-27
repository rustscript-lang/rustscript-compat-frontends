//! One sealed swap of two list slots, observed after both writes.
//!
//! `local t = {1, 2}` / `t[1], t[2] = t[2], t[1]` / `local seen = t[2]` /
//! `return seen` halts at 1. Both indexed values are read before either
//! write. The ordinary planner refuses this assignment width. A single
//! assignment is not this chunk.

use super::exec_literal::{canonical_integer, return_span};
use super::*;
use ast::{AssignTarget, Expr, Field, LocalName, Span, Stmt, Suffix};

const HOST_CALLS: u32 = 9;
const INSTRUCTIONS: u32 = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) line: Span,
    pub(in super::super) first: u64,
    pub(in super::super) second: u64,
    table: Span,
    first_item: Span,
    second_item: Span,
    save_left: Span,
    save_right: Span,
    write_left: Span,
    write_right: Span,
    observe: Span,
    pub(super) budget: Budget,
}

fn name_is(expr: &Expr, bytes: &[u8]) -> bool {
    matches!(expr, Expr::Name { name, .. } if name.bytes == bytes)
}

fn key_one(expr: &Expr) -> bool {
    canonical_integer(expr).is_some_and(|bits| bits == 1.0f64.to_bits())
}

fn key_two(expr: &Expr) -> bool {
    canonical_integer(expr).is_some_and(|bits| bits == 2.0f64.to_bits())
}

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let [made, swapped, seen, returned] = unit.chunk().body.stmts.as_slice() else {
        return None;
    };
    let Stmt::Local { names, values, .. } = made else {
        return None;
    };
    let [
        LocalName {
            name: table_name,
            const_binding: false,
        },
    ] = names.as_slice()
    else {
        return None;
    };
    let [table_expr] = values.exprs.as_slice() else {
        return None;
    };
    let Expr::Table {
        span: table,
        fields,
    } = table_expr
    else {
        return None;
    };
    let [
        Field::Item {
            span: first_item,
            value: first_expr,
        },
        Field::Item {
            span: second_item,
            value: second_expr,
        },
    ] = fields.as_slice()
    else {
        return None;
    };
    let first = canonical_integer(first_expr)?;
    let second = canonical_integer(second_expr)?;
    let Stmt::Assign {
        targets,
        values: write_values,
        ..
    } = swapped
    else {
        return None;
    };
    let [
        AssignTarget::Index {
            span: write_left,
            table: left_table,
            key: left_key,
            nav: false,
        },
        AssignTarget::Index {
            span: write_right,
            table: right_table,
            key: right_key,
            nav: false,
        },
    ] = targets.as_slice()
    else {
        return None;
    };
    if !name_is(left_table, &table_name.bytes) || !name_is(right_table, &table_name.bytes) {
        return None;
    }
    if !key_one(left_key) || !key_two(right_key) {
        return None;
    }
    let [left_value, right_value] = write_values.exprs.as_slice() else {
        return None;
    };
    let (save_right, save_right_key) = index_name(left_value, &table_name.bytes)?;
    let (save_left, save_left_key) = index_name(right_value, &table_name.bytes)?;
    if !key_two(save_right_key) || !key_one(save_left_key) {
        return None;
    }
    let Stmt::Local {
        names: seen_names,
        values: seen_values,
        ..
    } = seen
    else {
        return None;
    };
    let [
        LocalName {
            name: seen_name,
            const_binding: false,
        },
    ] = seen_names.as_slice()
    else {
        return None;
    };
    let [seen_expr] = seen_values.exprs.as_slice() else {
        return None;
    };
    let (observe, observe_key) = index_name(seen_expr, &table_name.bytes)?;
    if !key_two(observe_key) {
        return None;
    }
    let Stmt::Return {
        values: returned_values,
        ..
    } = returned
    else {
        return None;
    };
    let [returned_expr] = returned_values.exprs.as_slice() else {
        return None;
    };
    if !name_is(returned_expr, &seen_name.bytes) {
        return None;
    }
    let ast_nodes = 20;
    Some(Witness {
        line: return_span(returned),
        first,
        second,
        table: *table,
        first_item: *first_item,
        second_item: *second_item,
        save_left: *save_left,
        save_right: *save_right,
        write_left: *write_left,
        write_right: *write_right,
        observe: *observe,
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 1,
            bindings: 2,
            call_sites: 0,
            host_calls: HOST_CALLS,
            ast_nodes,
            plan_nodes: ast_nodes,
            instructions: INSTRUCTIONS,
            locals: 3,
        },
    })
}

fn index_name<'a>(expr: &'a Expr, table: &[u8]) -> Option<(&'a Span, &'a Expr)> {
    let Expr::SuffixChain { base, steps, .. } = expr else {
        return None;
    };
    if !name_is(base, table) {
        return None;
    }
    let [
        Suffix::Index {
            key,
            nav: false,
            span,
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    Some((span, key))
}

fn refusal(unit: &Unit<'_>, phase: Phase) -> PlanError {
    error(
        unit,
        phase,
        unit.chunk().body.span,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "parallel index swap observed at the second slot".into(),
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
            witness.first_item,
            1,
            CompilerOp::SetEdge,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.second_item,
            2,
            CompilerOp::SetEdge,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.save_left,
            3,
            CompilerOp::ReadNumber,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.save_right,
            4,
            CompilerOp::ReadNumber,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.write_left,
            5,
            CompilerOp::SetEdge,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.write_right,
            6,
            CompilerOp::SetEdge,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.observe,
            7,
            CompilerOp::ReadNumber,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.line,
            8,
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
    let callable = CallablePlan::ReturnParallelIndexSwap(Box::new(witness));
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
