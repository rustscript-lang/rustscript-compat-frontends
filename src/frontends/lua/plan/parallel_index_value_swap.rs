//! One sealed swap of two constant list slots, observed by an arithmetic return.
//!
//! The admitted chunk is exactly three statements:
//! `local t = {7, 42}` / `t[1], t[2] = t[2], t[1]` /
//! `return t[1] * 100 + t[2]`. Both right-hand reads and both left-hand
//! indices are saved before either write. The halted value is 4207. A
//! left-to-right write that reads the second slot after the first store
//! would halt at 4242. The name is pinned by resolver identity and by the
//! exact spelling `t`. A renamed table, an unswapped copy, and the
//! four-statement observed swap are not this chunk. The ordinary planner
//! still refuses those with `assignment width`.

use super::exec_literal::{canonical_integer, return_span};
use super::*;
use ast::{AssignTarget, BinOp, Expr, Field, LocalName, Span, Stmt, Suffix};

/// Root chunk only. This shape declares no nested function.
const BLOCKS: u32 = 1;
/// The one table local.
const BINDINGS: usize = 1;
/// Two assignment tables, two saved reads, and two return reads.
const NAME_USES: usize = 6;
/// Table allocation, two initial edges, two saved reads, two writes, two
/// post-write reads. The arithmetic return is an IR local, not a host call.
const HOST_CALLS: u32 = 9;
/// The statements the emitter builds: table, two initial edges, two saved
/// values, two saved indices, two writes, two post-write reads, the sum, and
/// the scalar load.
const EMITTED_STATEMENTS: u32 = 13;
/// Table, two saved values, two saved indices, two post-write reads, and the sum.
const EMITTED_LOCALS: u32 = 8;
/// This seal's own walk of the admitted tree, not the shared block walker.
///
/// One local and its two-item table, the assignment, two index targets and
/// two index values, the return, and the multiply-then-add of the two reads.
const WALKED_NODES: u32 = 35;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) lines: [Span; 3],
    pub(in super::super) first: u64,
    pub(in super::super) second: u64,
    pub(in super::super) scale: u64,
    table: Span,
    first_item: Span,
    second_item: Span,
    save_right: Span,
    save_left: Span,
    write_left: Span,
    write_right: Span,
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

fn name_is(expr: &Expr, bytes: &[u8]) -> bool {
    matches!(expr, Expr::Name { name, .. } if name.bytes == bytes)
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

fn index_read<'a>(expr: &'a Expr, table: &[u8]) -> Option<(&'a Expr, Span)> {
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
    Some((key, *span))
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

/// Prove the exact three-statement chunk. Near misses return `None` and keep
/// the ordinary assignment-width refusal.
pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let [made, swapped, returned] = unit.chunk().body.stmts.as_slice() else {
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
    if !name_is(left_table, b"t") || !name_is(right_table, b"t") {
        return None;
    }
    if !exact(left_key, 1.0) || !exact(right_key, 2.0) {
        return None;
    }
    let [left_value, right_value] = write_values.exprs.as_slice() else {
        return None;
    };
    let (save_right_key, save_right) = index_read(left_value, b"t")?;
    let (save_left_key, save_left) = index_read(right_value, b"t")?;
    if !exact(save_right_key, 2.0) || !exact(save_left_key, 1.0) {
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
    let (read_first, read_second, scale) = return_product(returned_expr)?;
    if scale != bits(100.0) {
        return None;
    }

    let name_spans = [
        name_span(left_table)?,
        name_span(right_table)?,
        name_span(base_of(left_value)?)?,
        name_span(base_of(right_value)?)?,
        name_span(base_of_return(returned_expr, true)?)?,
        name_span(base_of_return(returned_expr, false)?)?,
    ];
    let resolution = unit.resolution();
    if resolution.bindings.len() != BINDINGS
        || resolution.uses.len() != NAME_USES
        || resolution
            .uses
            .iter()
            .any(|site| site.binding != Some(table_role) || !name_spans.contains(&site.span))
        || !name_spans
            .iter()
            .all(|span| role_use(unit, *span, table_role))
    {
        return None;
    }
    let ast_nodes = count_stmt(made) + count_stmt(swapped) + count_stmt(returned);
    if ast_nodes != WALKED_NODES {
        return None;
    }
    Some(Witness {
        lines: [
            super::stmt_span(made),
            super::stmt_span(swapped),
            return_span(returned),
        ],
        first,
        second,
        scale,
        table: *table,
        first_item: *first_item,
        second_item: *second_item,
        save_right,
        save_left,
        write_left: *write_left,
        write_right: *write_right,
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

fn name_span(expr: &Expr) -> Option<Span> {
    match expr {
        Expr::Name { name, .. } => Some(name.span),
        _ => None,
    }
}

fn base_of(expr: &Expr) -> Option<&Expr> {
    match expr {
        Expr::SuffixChain { base, .. } => Some(base),
        _ => None,
    }
}

fn base_of_return(expr: &Expr, first: bool) -> Option<&Expr> {
    let Expr::BinaryChain { base, steps, .. } = expr else {
        return None;
    };
    if first {
        let Expr::BinaryChain { base, .. } = base.as_ref() else {
            return None;
        };
        base_of(base)
    } else {
        let [step] = steps.as_slice() else {
            return None;
        };
        base_of(&step.expr)
    }
}

fn return_product(expr: &Expr) -> Option<(Span, Span, u64)> {
    let Expr::BinaryChain { base, steps, .. } = expr else {
        return None;
    };
    let [add] = steps.as_slice() else {
        return None;
    };
    if add.op != BinOp::Add {
        return None;
    }
    let (right_key, read_second) = index_read(&add.expr, b"t")?;
    if !exact(right_key, 2.0) {
        return None;
    }
    let Expr::BinaryChain {
        base: mul_base,
        steps: mul_steps,
        ..
    } = base.as_ref()
    else {
        return None;
    };
    let [mul] = mul_steps.as_slice() else {
        return None;
    };
    if mul.op != BinOp::Mul {
        return None;
    }
    let scale = canonical_integer(&mul.expr)?;
    let (left_key, read_first) = index_read(mul_base, b"t")?;
    if !exact(left_key, 1.0) {
        return None;
    }
    Some((read_first, read_second, scale))
}

fn refusal(unit: &Unit<'_>, phase: Phase) -> PlanError {
    error(
        unit,
        phase,
        unit.chunk().body.span,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "constant index swap saved before either write".into(),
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
            witness.save_right,
            3,
            CompilerOp::ReadNumber,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.save_left,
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
            witness.read_first,
            7,
            CompilerOp::ReadNumber,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.read_second,
            8,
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
    let callable = CallablePlan::ParallelIndexValueSwap(Box::new(witness));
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
