//! One sealed chunk where a table alias write is visible through the original.
//!
//! `local t = {7}` / `local alias = t` / `alias[1] = 9` / `local seen = t[1]`
//! / `return seen` halts at 9. The write goes through the alias local. The
//! read goes through the original local. The ordinary planner refuses an
//! alias initializer, so this chunk is not that seal. A length read is not
//! this chunk.

use super::exec_literal::{canonical_integer, return_span};
use super::*;
use ast::{AssignTarget, Expr, Field, LocalName, Span, Stmt, Suffix};

const HOST_CALLS: u32 = 5;
const INSTRUCTIONS: u32 = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) line: Span,
    pub(in super::super) initial: u64,
    pub(in super::super) written: u64,
    table: Span,
    item: Span,
    write: Span,
    read: Span,
    pub(super) budget: Budget,
}

fn name_is(expr: &Expr, bytes: &[u8]) -> bool {
    matches!(expr, Expr::Name { name, .. } if name.bytes == bytes)
}

fn index_of<'a>(expr: &'a Expr, table: &[u8]) -> Option<(&'a Span, &'a Expr)> {
    let Expr::SuffixChain { steps, base, .. } = expr else {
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

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let [made, aliased, wrote, seen, returned] = unit.chunk().body.stmts.as_slice() else {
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
    let [Field::Item { span: item, value }] = fields.as_slice() else {
        return None;
    };
    let initial = canonical_integer(value)?;
    let Stmt::Local {
        names: alias_names,
        values: alias_values,
        ..
    } = aliased
    else {
        return None;
    };
    let [
        LocalName {
            name: alias_name,
            const_binding: false,
        },
    ] = alias_names.as_slice()
    else {
        return None;
    };
    let [alias_init] = alias_values.exprs.as_slice() else {
        return None;
    };
    if !name_is(alias_init, &table_name.bytes) || alias_name.bytes == table_name.bytes {
        return None;
    }
    let Stmt::Assign {
        targets,
        values: write_values,
        span: write,
        ..
    } = wrote
    else {
        return None;
    };
    let [
        AssignTarget::Index {
            table: write_table,
            key: write_key,
            nav: false,
            ..
        },
    ] = targets.as_slice()
    else {
        return None;
    };
    if !name_is(write_table, &alias_name.bytes) {
        return None;
    }
    let write_key_bits = canonical_integer(write_key)?;
    if write_key_bits != 1.0f64.to_bits() {
        return None;
    }
    let [written_expr] = write_values.exprs.as_slice() else {
        return None;
    };
    let written = canonical_integer(written_expr)?;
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
    let (read, read_key) = index_of(seen_expr, &table_name.bytes)?;
    if canonical_integer(read_key)? != 1.0f64.to_bits() {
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
    let _ = (table_name, alias_name, seen_name);
    let ast_nodes = 16;
    Some(Witness {
        line: return_span(returned),
        initial,
        written,
        table: *table,
        item: *item,
        write: *write,
        read: *read,
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 1,
            bindings: 3,
            call_sites: 0,
            host_calls: HOST_CALLS,
            ast_nodes,
            plan_nodes: ast_nodes,
            instructions: INSTRUCTIONS,
            locals: 2,
        },
    })
}

fn refusal(unit: &Unit<'_>, phase: Phase) -> PlanError {
    error(
        unit,
        phase,
        unit.chunk().body.span,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "alias write visible through the original table".into(),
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
            witness.item,
            1,
            CompilerOp::SetEdge,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.write,
            2,
            CompilerOp::SetEdge,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.read,
            3,
            CompilerOp::ReadNumber,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.line,
            4,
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
    let callable = CallablePlan::ReturnAliasWrite(Box::new(witness));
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
