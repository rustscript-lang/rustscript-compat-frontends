//! Narrow source proof for `rawget` of a weak-table string after collection.
//!
//! This proof does not change table analysis or the host read path. It admits
//! one straight-line source shape only; the ordinary table-read proof still
//! verifies the current numeric slot contains a string, and sealing calls this
//! source derivation again.

use super::resolve::BindingKind;
use super::{BindingId, Unit, ast};
use ast::{Args, AssignTarget, Expr, LocalName, NumberKind, Span, Stmt, Suffix};

/// Whether this exact production `rawget` call has the weak-string source
/// shape. Names are resolved by binding identity; the string value itself is
/// classified from its AST type, never from its contents.
pub(super) fn proves(unit: &Unit<'_>, read_span: Span, owner: BindingId) -> bool {
    let statements = &unit.chunk().body.stmts;
    let first = statements.first();
    let offset = if first.is_some_and(|stmt| gc_option(unit, stmt, b"stop").is_some()) {
        1
    } else {
        0
    };
    if statements.len() != offset + 8 {
        return false;
    }

    let Some((watch_decl, watch)) = empty_table_local(unit, &statements[offset]) else {
        return false;
    };
    let Some((mode_decl, mode)) = empty_table_local(unit, &statements[offset + 1]) else {
        return false;
    };
    if watch == mode || !mode_write(unit, &statements[offset + 2], mode) {
        return false;
    }
    let Some(setmeta) = setmetatable(unit, &statements[offset + 3], watch, mode) else {
        return false;
    };
    let Stmt::Do {
        span: do_span,
        body,
    } = &statements[offset + 4]
    else {
        return false;
    };
    let [value_stmt, weak_write, orphan_stmt, cycle_write] = body.stmts.as_slice() else {
        return false;
    };
    let Some((value_decl, value)) = string_local(unit, value_stmt) else {
        return false;
    };
    let Some((orphan_decl, orphan)) = empty_table_local(unit, orphan_stmt) else {
        return false;
    };
    if [watch, mode, value, orphan]
        .into_iter()
        .enumerate()
        .any(|(index, binding)| [watch, mode, value, orphan][..index].contains(&binding))
        || !numeric_write(unit, weak_write, watch, value)
        || !numeric_write(unit, cycle_write, orphan, orphan)
    {
        return false;
    }
    let Some(collect) = gc_option(unit, &statements[offset + 5], b"collect") else {
        return false;
    };
    let Some((seen_decl, seen, rawget_owner)) =
        rawget_local(unit, &statements[offset + 6], read_span)
    else {
        return false;
    };
    let Stmt::Return {
        span: return_span,
        values,
    } = &statements[offset + 7]
    else {
        return false;
    };
    let [returned] = values.exprs.as_slice() else {
        return false;
    };
    if !resolved_local(unit, returned, seen)
        || owner != watch
        || rawget_owner != watch
        || !root_live_through(unit, watch, setmeta, collect, *return_span)
        || !root_live_through(unit, mode, setmeta, collect, *return_span)
        || !scoped_out_before(unit, value, *do_span, collect)
        || !scoped_out_before(unit, orphan, *do_span, collect)
        || seen == watch
        || seen == mode
        || seen == value
        || seen == orphan
        || watch_decl.start >= mode_decl.start
        || value_decl.start < do_span.start
        || value_decl.end > do_span.end
        || orphan_decl.start < do_span.start
        || orphan_decl.end > do_span.end
        || seen_decl.start <= collect
        || return_span.start <= seen_decl.start
    {
        return false;
    }
    true
}

fn empty_table_local(unit: &Unit<'_>, stmt: &Stmt) -> Option<(Span, BindingId)> {
    let Stmt::Local {
        span,
        names,
        values,
    } = stmt
    else {
        return None;
    };
    let [
        LocalName {
            name,
            const_binding: false,
        },
    ] = names.as_slice()
    else {
        return None;
    };
    let [Expr::Table { fields, .. }] = values.exprs.as_slice() else {
        return None;
    };
    if !fields.is_empty() {
        return None;
    }
    Some((*span, local_binding(unit, name.span)?))
}

fn string_local(unit: &Unit<'_>, stmt: &Stmt) -> Option<(Span, BindingId)> {
    let Stmt::Local {
        span,
        names,
        values,
    } = stmt
    else {
        return None;
    };
    let [
        LocalName {
            name,
            const_binding: false,
        },
    ] = names.as_slice()
    else {
        return None;
    };
    let [Expr::String { .. }] = values.exprs.as_slice() else {
        return None;
    };
    Some((*span, local_binding(unit, name.span)?))
}

fn local_binding(unit: &Unit<'_>, span: Span) -> Option<BindingId> {
    unit.resolution().bindings.iter().position(|binding| {
        binding.span == span && binding.kind == BindingKind::Local && binding.function_id == 0
    })
}

fn resolved_local(unit: &Unit<'_>, expr: &Expr, expected: BindingId) -> bool {
    let Expr::Name { span, .. } = expr else {
        return false;
    };
    unit.use_at(*span)
        .is_some_and(|usage| usage.binding == Some(expected) && usage.function_id == 0)
}

fn unshadowed_global(unit: &Unit<'_>, expr: &Expr, expected: &[u8]) -> Option<Span> {
    let Expr::Name { span, name } = expr else {
        return None;
    };
    if name.bytes != expected {
        return None;
    }
    unit.use_at(*span)
        .is_some_and(|usage| usage.binding.is_none() && usage.function_id == 0)
        .then_some(*span)
}

fn mode_write(unit: &Unit<'_>, stmt: &Stmt, mode: BindingId) -> bool {
    let Stmt::Assign {
        targets, values, ..
    } = stmt
    else {
        return false;
    };
    let [
        AssignTarget::Field {
            table,
            name,
            nav: false,
            ..
        },
    ] = targets.as_slice()
    else {
        return false;
    };
    let [Expr::String { bytes, .. }] = values.exprs.as_slice() else {
        return false;
    };
    let weak_mode = bytes == b"v" || bytes == b"kv";
    name.bytes == b"__mode" && resolved_local(unit, table, mode) && weak_mode
}

fn setmetatable(unit: &Unit<'_>, stmt: &Stmt, watch: BindingId, mode: BindingId) -> Option<Span> {
    let Stmt::Call { span, call } = stmt else {
        return None;
    };
    let Expr::SuffixChain { base, steps, .. } = call else {
        return None;
    };
    unshadowed_global(unit, base, b"setmetatable")?;
    let [
        Suffix::Call {
            args: Args::List(args),
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    let [receiver, metatable] = args.exprs.as_slice() else {
        return None;
    };
    (resolved_local(unit, receiver, watch) && resolved_local(unit, metatable, mode))
        .then_some(*span)
}

fn gc_option(unit: &Unit<'_>, stmt: &Stmt, expected: &[u8]) -> Option<u32> {
    let Stmt::Call { span, call } = stmt else {
        return None;
    };
    let Expr::SuffixChain { base, steps, .. } = call else {
        return None;
    };
    unshadowed_global(unit, base, b"collectgarbage")?;
    let [
        Suffix::Call {
            args: Args::List(args),
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    let [Expr::String { bytes, .. }] = args.exprs.as_slice() else {
        return None;
    };
    (bytes == expected).then_some(span.start)
}

fn numeric_write(unit: &Unit<'_>, stmt: &Stmt, owner: BindingId, value: BindingId) -> bool {
    let Stmt::Assign {
        targets, values, ..
    } = stmt
    else {
        return false;
    };
    let [
        AssignTarget::Index {
            table,
            key,
            nav: false,
            ..
        },
    ] = targets.as_slice()
    else {
        return false;
    };
    let [value_expr] = values.exprs.as_slice() else {
        return false;
    };
    matches!(key.as_ref(), Expr::Number { raw, kind: NumberKind::Integer, .. } if raw == "1")
        && resolved_local(unit, table, owner)
        && resolved_local(unit, value_expr, value)
}

fn rawget_local(
    unit: &Unit<'_>,
    stmt: &Stmt,
    read_span: Span,
) -> Option<(Span, BindingId, BindingId)> {
    let Stmt::Local {
        span: decl_span,
        names,
        values,
    } = stmt
    else {
        return None;
    };
    let [
        LocalName {
            name,
            const_binding: false,
        },
    ] = names.as_slice()
    else {
        return None;
    };
    let [Expr::SuffixChain { span, base, steps }] = values.exprs.as_slice() else {
        return None;
    };
    if *span != read_span {
        return None;
    }
    unshadowed_global(unit, base, b"rawget")?;
    let [
        Suffix::Call {
            args: Args::List(args),
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    let [owner_expr, key_expr] = args.exprs.as_slice() else {
        return None;
    };
    let Expr::Number {
        raw,
        kind: NumberKind::Integer,
        ..
    } = key_expr
    else {
        return None;
    };
    if raw != "1" {
        return None;
    }
    let owner = match owner_expr {
        Expr::Name { span, .. } => unit.use_at(*span)?.binding?,
        _ => return None,
    };
    if !resolved_local(unit, owner_expr, owner) {
        return None;
    }
    Some((*decl_span, local_binding(unit, name.span)?, owner))
}

fn root_live_through(
    unit: &Unit<'_>,
    binding: BindingId,
    setmeta: Span,
    collect: u32,
    return_span: Span,
) -> bool {
    unit.resolution()
        .bindings
        .get(binding)
        .is_some_and(|local| {
            local.visible_from <= setmeta.start
                && collect < local.visible_to
                && return_span.start < local.visible_to
        })
}

fn scoped_out_before(unit: &Unit<'_>, binding: BindingId, block: Span, collect: u32) -> bool {
    unit.resolution()
        .bindings
        .get(binding)
        .is_some_and(|local| {
            block.start <= local.span.start
                && local.span.end <= block.end
                && local.visible_to <= block.end
                && local.visible_to <= collect
        })
}
