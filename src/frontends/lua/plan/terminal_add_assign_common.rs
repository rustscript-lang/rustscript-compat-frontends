//! Shared AST and resolver checks for terminal addition assignments.

use super::*;
use ast::{AssignTarget, BinOp, Expr, Name, NumberKind, Span, Stmt};

const CHUNK_FUNCTION: u32 = 0;
const EXACT_INTEGER: u64 = 1 << 53;

pub(super) struct Declared {
    pub(super) span: Span,
    pub(super) bits: u64,
    pub(super) binding: BindingId,
    pub(super) name: Vec<u8>,
}

pub(super) fn binding(unit: &Unit<'_>, name: &Name) -> Option<BindingId> {
    unit.resolution().bindings.iter().position(|candidate| {
        candidate.span == name.span
            && candidate.kind == resolve::BindingKind::Local
            && candidate.name == name.bytes
            && !candidate.const_binding
            && candidate.name != b"_ENV"
            && candidate.function_id == CHUNK_FUNCTION
    })
}

pub(super) fn role_use(unit: &Unit<'_>, span: Span, role: BindingId) -> bool {
    unit.use_at(span)
        .is_some_and(|site| site.binding == Some(role) && site.function_id == CHUNK_FUNCTION)
}

/// A canonical decimal integer, returned as binary64 bits.
pub(super) fn canonical_integer(expr: &Expr) -> Option<u64> {
    let Expr::Number {
        raw,
        kind: NumberKind::Integer,
        ..
    } = expr
    else {
        return None;
    };
    let bytes = raw.as_bytes();
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    if bytes != b"0" && bytes[0] == b'0' {
        return None;
    }
    let value = raw.parse::<f64>().ok()?;
    if !value.is_finite() || value.fract() != 0.0 || value.abs() > EXACT_INTEGER as f64 {
        return None;
    }
    let rendered = (value as i64).to_string();
    (rendered == *raw).then(|| value.to_bits())
}

pub(super) fn returned_name(stmt: &Stmt) -> Option<Span> {
    let Stmt::Return { values, .. } = stmt else {
        return None;
    };
    let [Expr::Name { span, .. }] = values.exprs.as_slice() else {
        return None;
    };
    Some(*span)
}

pub(super) fn add_of_two_names(expr: &Expr) -> Option<(Span, Span)> {
    let Expr::BinaryChain { base, steps, .. } = expr else {
        return None;
    };
    let [step] = steps.as_slice() else {
        return None;
    };
    if step.op != BinOp::Add {
        return None;
    }
    let Expr::Name { span: left, .. } = base.as_ref() else {
        return None;
    };
    let Expr::Name { span: right, .. } = &step.expr else {
        return None;
    };
    Some((*left, *right))
}

pub(super) fn add_of_name_and_literal(expr: &Expr) -> Option<(Span, u64)> {
    let Expr::BinaryChain { base, steps, .. } = expr else {
        return None;
    };
    let [step] = steps.as_slice() else {
        return None;
    };
    if step.op != BinOp::Add {
        return None;
    }
    let Expr::Name { span, .. } = base.as_ref() else {
        return None;
    };
    Some((*span, canonical_integer(&step.expr)?))
}

pub(super) fn count_expr(expr: &Expr) -> u32 {
    match expr {
        Expr::Name { .. } | Expr::Number { .. } => 1,
        Expr::Unary { expr, .. } => 1 + count_expr(expr),
        Expr::BinaryChain { base, steps, .. } => {
            1 + count_expr(base) + steps.iter().map(|step| count_expr(&step.expr)).sum::<u32>()
        }
        _ => 1,
    }
}

fn count_target(target: &AssignTarget) -> u32 {
    match target {
        AssignTarget::Name(_) => 1,
        AssignTarget::Index { table, key, .. } => 1 + count_expr(table) + count_expr(key),
        AssignTarget::Field { table, .. } => 1 + count_expr(table),
    }
}

pub(super) fn count_stmt(stmt: &Stmt) -> u32 {
    match stmt {
        Stmt::Local { values, .. } | Stmt::Return { values, .. } => {
            1 + values.exprs.iter().map(count_expr).sum::<u32>()
        }
        Stmt::Assign {
            targets, values, ..
        } => {
            1 + targets.iter().map(count_target).sum::<u32>()
                + values.exprs.iter().map(count_expr).sum::<u32>()
        }
        _ => 1,
    }
}

pub(super) fn declared(unit: &Unit<'_>, stmt: &Stmt) -> Option<Declared> {
    let Stmt::Local { names, values, .. } = stmt else {
        return None;
    };
    let [name] = names.as_slice() else {
        return None;
    };
    if name.const_binding {
        return None;
    }
    let [initialiser] = values.exprs.as_slice() else {
        return None;
    };
    Some(Declared {
        span: stmt_span(stmt),
        bits: canonical_integer(initialiser)?,
        binding: binding(unit, &name.name)?,
        name: name.name.bytes.clone(),
    })
}

pub(super) fn assigned_value<'a>(
    unit: &Unit<'_>,
    stmt: &'a Stmt,
    role: BindingId,
) -> Option<&'a Expr> {
    let Stmt::Assign {
        targets, values, ..
    } = stmt
    else {
        return None;
    };
    let [AssignTarget::Name(target)] = targets.as_slice() else {
        return None;
    };
    if !role_use(unit, target.span, role) {
        return None;
    }
    let [value] = values.exprs.as_slice() else {
        return None;
    };
    Some(value)
}
