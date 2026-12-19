//! Two sealed returns of a local integer list at one exact key.
//!
//! `local t = {7}` / `return t[1]` halts at 7. `local t = {7, 42}` /
//! `return t[2]` halts at 42. The emitter allocates the table, writes
//! the integer edges, reads the returned key, and returns that float.
//! The read is not folded. A parenthesized list belongs to the list
//! seal. An empty table, a renamed local, another literal, the other
//! key, and a local initializer read do not match.
//!
//! The test module covers 2 runtime halts, 2 existing-path regressions,
//! and 3 ordinary refusal messages across 13 spellings.

use super::exec_literal::{canonical_integer, return_span};
use super::*;
use ast::{Expr, Field, LocalName, Span, Stmt, Suffix};

/// Root chunk only. This shape emits no closure frame.
const BLOCKS: u32 = 1;
/// The table local. No other binding is declared.
const BINDINGS: u32 = 1;
/// No Lua call. Allocation, edge writes, the numeric read and the
/// scalar return are host calls.
const CALL_SITES: u32 = 0;
const LOCALS: u32 = 1;

const SEVEN: f64 = 7.0;
const FORTY_TWO: f64 = 42.0;
const KEY_ONE: f64 = 1.0;
const KEY_TWO: f64 = 2.0;
const ONE_EDGE: &[(f64, f64)] = &[(KEY_ONE, SEVEN)];
const TWO_EDGES: &[(f64, f64)] = &[(KEY_ONE, SEVEN), (KEY_TWO, FORTY_TWO)];

#[derive(Clone, Debug, PartialEq, Eq)]
enum Written {
    Seven { field: Span },
    SevenAndFortyTwo { first: Span, second: Span },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) line: Span,
    written: Written,
    table: Span,
    index: Span,
    pub(super) budget: Budget,
}

impl Witness {
    pub(in super::super) fn edge_values(&self) -> &'static [(f64, f64)] {
        match self.written {
            Written::Seven { .. } => ONE_EDGE,
            Written::SevenAndFortyTwo { .. } => TWO_EDGES,
        }
    }

    pub(in super::super) fn read_key(&self) -> f64 {
        match self.written {
            Written::Seven { .. } => KEY_ONE,
            Written::SevenAndFortyTwo { .. } => KEY_TWO,
        }
    }
}

fn name_is(expr: &Expr, bytes: &[u8]) -> Option<Span> {
    match expr {
        Expr::Name { name, .. } if name.bytes == bytes => Some(name.span),
        _ => None,
    }
}

fn integer_item(field: &Field, expected: f64) -> Option<Span> {
    let Field::Item { span, value } = field else {
        return None;
    };
    let bits = canonical_integer(value)?;
    (bits == expected.to_bits()).then_some(*span)
}

fn written_list(fields: &[Field]) -> Option<Written> {
    match fields {
        [only] => Some(Written::Seven {
            field: integer_item(only, SEVEN)?,
        }),
        [first, second] => Some(Written::SevenAndFortyTwo {
            first: integer_item(first, SEVEN)?,
            second: integer_item(second, FORTY_TWO)?,
        }),
        _ => None,
    }
}

fn returned_index(expr: &Expr, written: &Written) -> Option<(Span, Span)> {
    let Expr::SuffixChain { base, steps, .. } = expr else {
        return None;
    };
    let base_span = name_is(base, b"t")?;
    let [
        Suffix::Index {
            key,
            nav: false,
            span: index,
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    let key_bits = canonical_integer(key)?;
    let expected = match written {
        Written::Seven { .. } => KEY_ONE,
        Written::SevenAndFortyTwo { .. } => KEY_TWO,
    };
    (key_bits == expected.to_bits()).then_some((base_span, *index))
}

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let [made, returned] = unit.chunk().body.stmts.as_slice() else {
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
    if table_name.bytes != b"t" {
        return None;
    }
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
    let written = written_list(fields)?;
    let Stmt::Return { values, .. } = returned else {
        return None;
    };
    let [returned_expr] = values.exprs.as_slice() else {
        return None;
    };
    let (base_span, index) = returned_index(returned_expr, &written)?;
    let resolution = unit.resolution();
    if resolution.bindings.len() != 1
        || resolution.uses.len() != 1
        || !resolution.errors.is_empty()
        || !resolution.labels.is_empty()
        || !resolution.gotos.is_empty()
        || !resolution.imports.is_empty()
        || !resolution.limits.is_empty()
    {
        return None;
    }
    let [table_binding] = resolution.bindings.as_slice() else {
        return None;
    };
    if table_binding.name != b"t"
        || table_binding.span != table_name.span
        || table_binding.kind != resolve::BindingKind::Local
        || table_binding.const_binding
        || table_binding.function_id != 0
    {
        return None;
    }
    let [table_use] = resolution.uses.as_slice() else {
        return None;
    };
    if table_use.span != base_span || table_use.binding != Some(0) || table_use.function_id != 0 {
        return None;
    }
    // This is the seal's own walk, not the shared block walker, and both
    // figures are cap-only. One-item: 2 statements, 1 declared name, the
    // table, 1 field item, 1 integer field value, the suffix chain, the
    // base name, the index step and the integer key. Two-item adds the
    // second field item and its integer.
    let ast_nodes = match written {
        Written::Seven { .. } => 10,
        Written::SevenAndFortyTwo { .. } => 12,
    };
    let host_calls = match written {
        Written::Seven { .. } => 4,
        Written::SevenAndFortyTwo { .. } => 5,
    };
    // Let the table, one assign per edge, then the scalar return.
    let instructions = match written {
        Written::Seven { .. } => 3,
        Written::SevenAndFortyTwo { .. } => 4,
    };
    Some(Witness {
        line: return_span(returned),
        written,
        table: *table,
        index,
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: BLOCKS,
            bindings: BINDINGS,
            call_sites: CALL_SITES,
            host_calls,
            ast_nodes,
            plan_nodes: ast_nodes,
            instructions,
            locals: LOCALS,
        },
    })
}

fn refusal(unit: &Unit<'_>, phase: Phase) -> PlanError {
    error(
        unit,
        phase,
        unit.chunk().body.span,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "local t = {7} returned at 1, or local t = {7, 42} returned at 2".into(),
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

fn edge_spans(witness: &Witness) -> Vec<Span> {
    match witness.written {
        Written::Seven { field } => vec![field],
        Written::SevenAndFortyTwo { first, second } => vec![first, second],
    }
}

fn calls(
    unit: &Unit<'_>,
    witness: &Witness,
    catalog: &HostApiCatalog,
    profile: &Profile,
    phase: Phase,
) -> Result<Vec<HostCallPlan>, PlanError> {
    let mut planned = vec![host_call(
        unit,
        witness.table,
        0,
        CompilerOp::NewTable,
        catalog,
        profile,
        phase,
    )?];
    for (offset, span) in edge_spans(witness).into_iter().enumerate() {
        let id = u32::try_from(offset).unwrap_or(u32::MAX).saturating_add(1);
        planned.push(host_call(
            unit,
            span,
            id,
            CompilerOp::SetEdge,
            catalog,
            profile,
            phase,
        )?);
    }
    let read_id = u32::try_from(planned.len()).unwrap_or(u32::MAX);
    planned.push(host_call(
        unit,
        witness.index,
        read_id,
        CompilerOp::ReadNumber,
        catalog,
        profile,
        phase,
    )?);
    planned.push(host_call(
        unit,
        witness.line,
        read_id.saturating_add(1),
        CompilerOp::ReturnScalar,
        catalog,
        profile,
        phase,
    )?);
    Ok(planned)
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
    let callable = CallablePlan::ReturnLocalIndex(Box::new(witness));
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
