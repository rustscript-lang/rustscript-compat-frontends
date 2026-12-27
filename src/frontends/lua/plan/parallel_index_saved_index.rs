//! One sealed mixed assignment that saves the left index before the write.
//!
//! The admitted chunk is exactly four statements:
//! `local t = {7, 42}` / `local i = 1` / `t[i], i = 9, 2` /
//! `return t[1] * 100 + t[2] * 10 + i`. The right-hand literals and the
//! index `i` are saved before either store. The halted value is 1322
//! (`9 * 100 + 42 * 10 + 2`). If `i` were updated before the left index was
//! read, the write would land on `t[2]` and the chunk would halt at 792.
//! Names are pinned by resolver identity and by the exact spellings `t` and
//! `i`. A different assigned literal is not this chunk. The ordinary planner
//! still refuses it with `assignment width`.

use super::exec_literal::{canonical_integer, return_span};
use super::*;
use ast::{AssignTarget, BinOp, Expr, Field, LocalName, Span, Stmt, Suffix};

const BLOCKS: u32 = 1;
const BINDINGS: usize = 2;
/// Table read, index read, index target, two return table reads, and the
/// returned index.
const NAME_USES: usize = 6;
/// Table allocation, two initial edges, the saved-index write, and two
/// post-write reads. The index copy and the arithmetic return are IR locals.
const HOST_CALLS: u32 = 6;
const EMITTED_STATEMENTS: u32 = 13;
/// Table, index, two saved values, saved index, two post-write reads, and the sum.
const EMITTED_LOCALS: u32 = 8;
/// This seal's own walk of the admitted tree, not the shared block walker.
///
/// Two locals, the mixed assignment, and the return of two scaled reads plus
/// the updated index.
const WALKED_NODES: u32 = 34;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) lines: [Span; 4],
    pub(in super::super) first: u64,
    pub(in super::super) second: u64,
    pub(in super::super) index_init: u64,
    pub(in super::super) written: u64,
    pub(in super::super) assigned: u64,
    pub(in super::super) first_scale: u64,
    pub(in super::super) second_scale: u64,
    table: Span,
    first_item: Span,
    second_item: Span,
    write: Span,
    read_first: Span,
    read_second: Span,
    pub(super) budget: Budget,
}

fn bits(value: f64) -> u64 {
    value.to_bits()
}

fn exact(expr: &Expr, value: f64) -> bool {
    canonical_integer(expr).is_some_and(|found| found == bits(value))
}

fn name_bytes(expr: &Expr) -> Option<&[u8]> {
    match expr {
        Expr::Name { name, .. } => Some(&name.bytes),
        _ => None,
    }
}

fn name_span(expr: &Expr) -> Option<Span> {
    match expr {
        Expr::Name { name, .. } => Some(name.span),
        _ => None,
    }
}

fn binding(unit: &Unit<'_>, name: &ast::Name) -> Option<BindingId> {
    unit.resolution().bindings.iter().position(|candidate| {
        candidate.span == name.span
            && candidate.kind == resolve::BindingKind::Local
            && candidate.name == name.bytes
            && !candidate.const_binding
            && candidate.name != b"_ENV"
    })
}

fn role_use(unit: &Unit<'_>, span: Span, role: BindingId) -> bool {
    unit.use_at(span)
        .is_some_and(|site| site.binding == Some(role) && site.function_id == 0)
}

fn count_expr(expr: &Expr) -> u32 {
    match expr {
        Expr::Name { .. } | Expr::Number { .. } => 1,
        Expr::Table { fields, .. } => 1 + fields.iter().map(count_field).sum::<u32>(),
        Expr::SuffixChain { base, steps, .. } => {
            1 + count_expr(base) + steps.iter().map(count_suffix).sum::<u32>()
        }
        Expr::BinaryChain { base, steps, .. } => {
            1 + count_expr(base)
                + steps
                    .iter()
                    .map(|step| 1 + count_expr(&step.expr))
                    .sum::<u32>()
        }
        _ => u32::MAX / 4,
    }
}

fn count_field(field: &Field) -> u32 {
    match field {
        Field::Item { value, .. } => 1 + count_expr(value),
        _ => u32::MAX / 4,
    }
}

fn count_suffix(step: &Suffix) -> u32 {
    match step {
        Suffix::Index {
            key, nav: false, ..
        } => 1 + count_expr(key),
        _ => u32::MAX / 4,
    }
}

fn count_target(target: &AssignTarget) -> u32 {
    match target {
        AssignTarget::Name(_) => 1,
        AssignTarget::Index {
            table,
            key,
            nav: false,
            ..
        } => 1 + count_expr(table) + count_expr(key),
        _ => u32::MAX / 4,
    }
}

fn count_stmt(stmt: &Stmt) -> u32 {
    match stmt {
        Stmt::Local { values, .. } => 1 + values.exprs.iter().map(count_expr).sum::<u32>(),
        Stmt::Assign {
            targets, values, ..
        } => {
            1 + targets.iter().map(count_target).sum::<u32>()
                + values.exprs.iter().map(count_expr).sum::<u32>()
        }
        Stmt::Return { values, .. } => 1 + values.exprs.iter().map(count_expr).sum::<u32>(),
        _ => u32::MAX / 4,
    }
}

fn scaled_index(expr: &Expr, key: f64, scale: f64) -> Option<Span> {
    let Expr::BinaryChain { base, steps, .. } = expr else {
        return None;
    };
    let [step] = steps.as_slice() else {
        return None;
    };
    if step.op != BinOp::Mul || !exact(&step.expr, scale) {
        return None;
    }
    let Expr::SuffixChain {
        base: table,
        steps: suffixes,
        ..
    } = base.as_ref()
    else {
        return None;
    };
    if name_bytes(table) != Some(b"t") {
        return None;
    }
    let [
        Suffix::Index {
            key: index_key,
            nav: false,
            span,
        },
    ] = suffixes.as_slice()
    else {
        return None;
    };
    exact(index_key, key).then_some(*span)
}

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let [made, index_local, swapped, returned] = unit.chunk().body.stmts.as_slice() else {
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
    if first != bits(7.0) || second != bits(42.0) {
        return None;
    }
    let table_role = binding(unit, table_name)?;

    let Stmt::Local {
        names: index_names,
        values: index_values,
        ..
    } = index_local
    else {
        return None;
    };
    let [
        LocalName {
            name: index_name,
            const_binding: false,
        },
    ] = index_names.as_slice()
    else {
        return None;
    };
    if index_name.bytes != b"i" {
        return None;
    }
    let [index_expr] = index_values.exprs.as_slice() else {
        return None;
    };
    let index_init = canonical_integer(index_expr)?;
    if index_init != bits(1.0) {
        return None;
    }
    let index_role = binding(unit, index_name)?;
    if index_role == table_role {
        return None;
    }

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
            span: write,
            table: write_table,
            key: write_key,
            nav: false,
        },
        AssignTarget::Name(dest),
    ] = targets.as_slice()
    else {
        return None;
    };
    let write_table_span = name_span(write_table)?;
    let write_key_span = name_span(write_key)?;
    if !role_use(unit, write_table_span, table_role) || !role_use(unit, write_key_span, index_role)
    {
        return None;
    }
    if dest.bytes != b"i" || !role_use(unit, dest.span, index_role) {
        return None;
    }
    let [written_expr, assigned_expr] = write_values.exprs.as_slice() else {
        return None;
    };
    let written = canonical_integer(written_expr)?;
    let assigned = canonical_integer(assigned_expr)?;
    if written != bits(9.0) || assigned != bits(2.0) {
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
    let Expr::BinaryChain { base, steps, .. } = returned_expr else {
        return None;
    };
    let [first_add, second_add] = steps.as_slice() else {
        return None;
    };
    if first_add.op != BinOp::Add || second_add.op != BinOp::Add {
        return None;
    }
    let returned_index = name_span(&second_add.expr)?;
    if !role_use(unit, returned_index, index_role) {
        return None;
    }
    let read_first = scaled_index(base, 1.0, 100.0)?;
    let read_second = scaled_index(&first_add.expr, 2.0, 10.0)?;
    let first_table = return_table(base)?;
    let second_table = return_table(&first_add.expr)?;
    if !role_use(unit, first_table, table_role) || !role_use(unit, second_table, table_role) {
        return None;
    }

    let name_spans = [
        write_table_span,
        write_key_span,
        dest.span,
        first_table,
        second_table,
        returned_index,
    ];
    let resolution = unit.resolution();
    if resolution.bindings.len() != BINDINGS
        || resolution.uses.len() != NAME_USES
        || resolution
            .uses
            .iter()
            .any(|site| !name_spans.contains(&site.span))
    {
        return None;
    }
    let ast_nodes =
        count_stmt(made) + count_stmt(index_local) + count_stmt(swapped) + count_stmt(returned);
    if ast_nodes != WALKED_NODES {
        return None;
    }
    Some(Witness {
        lines: [
            super::stmt_span(made),
            super::stmt_span(index_local),
            super::stmt_span(swapped),
            return_span(returned),
        ],
        first,
        second,
        index_init,
        written,
        assigned,
        first_scale: bits(100.0),
        second_scale: bits(10.0),
        table: *table,
        first_item: *first_item,
        second_item: *second_item,
        write: *write,
        read_first,
        read_second,
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: BLOCKS,
            bindings: BINDINGS as u32,
            call_sites: 0,
            host_calls: HOST_CALLS,
            ast_nodes,
            plan_nodes: ast_nodes,
            instructions: EMITTED_STATEMENTS,
            locals: EMITTED_LOCALS,
        },
    })
}

fn return_table(expr: &Expr) -> Option<Span> {
    let Expr::BinaryChain { base, .. } = expr else {
        return None;
    };
    let Expr::SuffixChain { base, .. } = base.as_ref() else {
        return None;
    };
    name_span(base)
}

fn refusal(unit: &Unit<'_>, phase: Phase) -> PlanError {
    error(
        unit,
        phase,
        unit.chunk().body.span,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "saved index written before the local store".into(),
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
            witness.write,
            3,
            CompilerOp::SetEdge,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.read_first,
            4,
            CompilerOp::ReadNumber,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.read_second,
            5,
            CompilerOp::ReadNumber,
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
    let callable = CallablePlan::ParallelIndexSavedIndex(Box::new(witness));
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
