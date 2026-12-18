//! Shared spelling checks for the execution-value seals.
//!
//! These seals admit canonical decimal integers and short strings. A unary
//! minus is not part of the integer spelling. The walk counts only the nodes
//! those seals match, so an extra paren or a second operator is a different
//! chunk.

use super::ast::{BinOp, Expr, NumberKind, Span, Stmt, UnOp};

/// Exact integers that binary64 can spell without rounding.
pub(super) const EXACT_INTEGER: u64 = 1 << 53;
/// A short string the zero-and-string seal will return. Longer text is a
/// different chunk.
pub(super) const SHORT_STRING: usize = 16;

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

pub(super) fn short_string(expr: &Expr) -> Option<String> {
    let Expr::String { bytes, .. } = expr else {
        return None;
    };
    if bytes.is_empty() || bytes.len() > SHORT_STRING || bytes.contains(&0) {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    if !text.chars().all(|ch| ch.is_ascii_graphic() && ch != '\\') {
        return None;
    }
    Some(text.to_string())
}

pub(super) fn count_expr(expr: &Expr) -> u32 {
    match expr {
        Expr::Number { .. } | Expr::String { .. } | Expr::Nil { .. } | Expr::Bool { .. } => 1,
        Expr::Unary { expr, .. } => 1 + count_expr(expr),
        Expr::Binary { left, right, .. } => 1 + count_expr(left) + count_expr(right),
        Expr::BinaryChain { base, steps, .. } => {
            1 + count_expr(base)
                + steps
                    .iter()
                    .map(|step| count_expr(&step.expr))
                    .sum::<u32>()
        }
        Expr::Paren { inner, .. } => 1 + count_expr(inner),
        _ => u32::MAX,
    }
}

pub(super) fn count_stmt(stmt: &Stmt) -> u32 {
    match stmt {
        Stmt::Return { values, .. } => 1 + values.exprs.iter().map(count_expr).sum::<u32>(),
        _ => u32::MAX,
    }
}

/// One return of one expression, and no resolver binding. A local, a second
/// statement, or a name is a different chunk.
pub(super) fn lone_return<'a>(unit: &'a super::Unit<'a>) -> Option<(&'a Stmt, &'a Expr)> {
    let stmts = unit.chunk().body.stmts.as_slice();
    let [stmt] = stmts else {
        return None;
    };
    let Stmt::Return { values, .. } = stmt else {
        return None;
    };
    let [expr] = values.exprs.as_slice() else {
        return None;
    };
    let resolution = unit.resolution();
    if !resolution.bindings.is_empty() || !resolution.uses.is_empty() {
        return None;
    }
    Some((stmt, expr))
}

pub(super) fn unary(expr: &Expr, op: UnOp) -> Option<&Expr> {
    match expr {
        Expr::Unary {
            op: found, expr, ..
        } if *found == op => Some(expr),
        _ => None,
    }
}

pub(super) fn binary(expr: &Expr, op: BinOp) -> Option<(&Expr, &Expr)> {
    match expr {
        Expr::Binary {
            op: found,
            left,
            right,
            ..
        } if *found == op => Some((left, right)),
        _ => None,
    }
}

pub(super) fn chain_one(expr: &Expr, op: BinOp) -> Option<(&Expr, &Expr)> {
    let Expr::BinaryChain { base, steps, .. } = expr else {
        return None;
    };
    let [step] = steps.as_slice() else {
        return None;
    };
    (step.op == op).then_some((base.as_ref(), &step.expr))
}

pub(super) fn return_span(stmt: &Stmt) -> Span {
    super::stmt_span(stmt)
}
