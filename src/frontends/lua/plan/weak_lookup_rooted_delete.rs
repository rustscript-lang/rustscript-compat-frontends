//! Closed straight-line admission for one rooted weak lookup used as a delete receiver.
//!
//! The first slice is only the shape whose locals and field may be renamed:
//! stop collection, install one weak-value table and an independent weak
//! observer, root an ordinary no-metatable table at key 1, publish a child
//! through one named field, collect, read that same key with an unshadowed
//! `rawget`, delete that same field with nil, collect again, and return
//! `rawlen` of the observer. Permission comes from the resolved bindings and
//! this source structure, not from a path, a fixture spelling, or a forged
//! call record.

use super::pending_table_argument;
use super::*;
use ast::{Args, AssignTarget, Expr, LocalName, NumberKind, Span, Stmt, Suffix};
use resolve::BindingKind;

pub(super) struct Proof {
    pub(super) watch: BindingId,
    pub(super) target: BindingId,
    pub(super) child: BindingId,
    pub(super) field: Vec<u8>,
    pub(super) receiver_span: Span,
    pub(super) call_span: Span,
    pub(super) owner_span: Span,
    pub(super) key_span: Span,
    collect_spans: [Span; 2],
}

pub(super) fn profile_admits(profile: &Profile) -> bool {
    ["rawget", "rawlen", "collectgarbage", "setmetatable"]
        .into_iter()
        .all(|spelling| profile.is_builtin_spelling(spelling))
}

pub(super) fn try_plan_receiver(
    planner: &mut Planner<'_, '_>,
    table: &Expr,
    field: &ast::Name,
) -> Result<Option<ExprPlan>, PlanError> {
    if paren_span(table).is_none() || !profile_admits(planner.profile) {
        return Ok(None);
    }
    let Some(proof) = prove(planner.unit) else {
        return Ok(None);
    };
    if proof.receiver_span != table.span() || proof.field != field.bytes {
        return Ok(None);
    }
    let Ok(field_name) = std::str::from_utf8(&proof.field) else {
        return Ok(None);
    };
    let _ = field_name;
    planner.add_ast(proof.receiver_span)?;
    planner.add_plan_node(proof.receiver_span)?;
    planner
        .budget
        .add_call_site(planner.profile.caps, proof.call_span, planner.unit)?;
    let target = pending_table_argument::read_target(planner.unit, proof.call_span, Phase::Plan)?;
    let call = planner.push_call(proof.call_span, HostOrigin::RootedWeakLookupRead, target)?;
    Ok(Some(ExprPlan::RootedWeakLookup {
        span: proof.receiver_span,
        call_span: proof.call_span,
        owner: proof.watch,
        owner_span: proof.owner_span,
        key_span: proof.key_span,
        key: 1.0,
        call,
    }))
}

pub(super) fn certify_read(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    expr: &ExprPlan,
) -> Result<(), PlanError> {
    let ExprPlan::RootedWeakLookup {
        span,
        call_span,
        owner,
        owner_span,
        key_span,
        key,
        call,
    } = expr
    else {
        return Err(refuse(unit, expr.span()));
    };
    let Some(proof) = prove(unit) else {
        return Err(refuse(unit, *span));
    };
    if proof.receiver_span != *span
        || proof.call_span != *call_span
        || proof.watch != *owner
        || proof.owner_span != *owner_span
        || proof.key_span != *key_span
        || key.to_bits() != 1.0f64.to_bits()
    {
        return Err(refuse(unit, *span));
    }
    let Some(local) = draft.bindings.get(*owner) else {
        return Err(error(
            unit,
            Phase::Validate,
            *span,
            PlanErrorKind::BindingOutOfRange {
                binding: *owner,
                len: u32::try_from(draft.bindings.len()).unwrap_or(u32::MAX),
            },
        ));
    };
    if !local.kind.is_table() {
        return Err(refuse(unit, *span));
    }
    let expected = pending_table_argument::read_target(unit, *call_span, Phase::Validate)?;
    let Some(record) = draft.calls.get(*call as usize) else {
        return Err(error(
            unit,
            Phase::Validate,
            *call_span,
            PlanErrorKind::OutOfRangeReference {
                what: "host call",
                value: u64::from(*call),
                len: draft.calls.len() as u32,
            },
        ));
    };
    if record.id != *call
        || record.origin != HostOrigin::RootedWeakLookupRead
        || record.span != *call_span
        || record.target != expected
    {
        return Err(error(
            unit,
            Phase::Validate,
            *call_span,
            PlanErrorKind::CallOwnerMismatch { call: *call },
        ));
    }
    certify_packets(unit, draft, &proof)
}

pub(super) fn certify_write(
    unit: &Unit<'_>,
    field: &str,
    value: &ExprPlan,
) -> Result<(), PlanError> {
    let Some(proof) = prove(unit) else {
        return Err(refuse(unit, value.span()));
    };
    if proof.field != field.as_bytes() || !matches!(value, ExprPlan::Nil { .. }) {
        return Err(refuse(unit, value.span()));
    }
    Ok(())
}

fn certify_packets(unit: &Unit<'_>, draft: &PlanDraft<'_>, proof: &Proof) -> Result<(), PlanError> {
    for span in proof.collect_spans {
        let Some(site) = draft.sites.iter().find(|site| {
            site.span == span && site.decision.op() == BuiltinOp::CollectGarbageCollect
        }) else {
            return Err(refuse(unit, span));
        };
        if !site.roots.contains(&proof.target) || site.roots.contains(&proof.child) {
            return Err(error(
                unit,
                Phase::Validate,
                span,
                PlanErrorKind::WrongRoots { site: site.id },
            ));
        }
    }
    Ok(())
}

fn prove(unit: &Unit<'_>) -> Option<Proof> {
    let stmts = unit.chunk().body.stmts.as_slice();
    let [
        stop,
        watch_decl,
        mt_decl,
        mode_write,
        watch_meta,
        child_watch_decl,
        child_watch_meta,
        target_decl,
        root_write,
        child_block,
        first_collect,
        delete_block,
        second_collect,
        returned,
    ] = stmts
    else {
        return None;
    };
    if unit.resolution().bindings.len() != 5 {
        return None;
    }
    collect_mode(unit, stop, b"stop")?;
    let watch = local_table(unit, watch_decl)?;
    let mt = local_table(unit, mt_decl)?;
    mode_assignment(unit, mode_write, mt)?;
    setmetatable(unit, watch_meta, watch, mt)?;
    let child_watch = local_table(unit, child_watch_decl)?;
    setmetatable(unit, child_watch_meta, child_watch, mt)?;
    let target = local_table(unit, target_decl)?;
    index_write(unit, root_write, watch, target)?;
    let (child, field) = child_block_proof(unit, child_block, target, child_watch)?;
    let first = collect_mode(unit, first_collect, b"collect")?;
    let delete = delete_block_proof(unit, delete_block, watch, &field)?;
    let second = collect_mode(unit, second_collect, b"collect")?;
    rawlen_return(unit, returned, child_watch)?;
    let ids = [watch, mt, child_watch, target, child];
    if ids.iter().collect::<std::collections::BTreeSet<_>>().len() != 5 {
        return None;
    }
    for at in [first.start, second.start] {
        if !visible(unit, target, at)
            || !visible(unit, watch, at)
            || !visible(unit, mt, at)
            || !visible(unit, child_watch, at)
            || visible(unit, child, at)
        {
            return None;
        }
    }
    if !visible(unit, watch, delete.owner_span.start) {
        return None;
    }
    Some(Proof {
        watch,
        target,
        child,
        field,
        receiver_span: delete.receiver_span,
        call_span: delete.call_span,
        owner_span: delete.owner_span,
        key_span: delete.key_span,
        collect_spans: [first, second],
    })
}

struct Delete {
    receiver_span: Span,
    call_span: Span,
    owner_span: Span,
    key_span: Span,
}

fn child_block_proof(
    unit: &Unit<'_>,
    stmt: &Stmt,
    target: BindingId,
    child_watch: BindingId,
) -> Option<(BindingId, Vec<u8>)> {
    let Stmt::Do { body, .. } = stmt else {
        return None;
    };
    let [child_decl, field_write, index_write_stmt] = body.stmts.as_slice() else {
        return None;
    };
    let child = local_table(unit, child_decl)?;
    let field = named_write(unit, field_write, target, child)?;
    index_write(unit, index_write_stmt, child_watch, child)?;
    Some((child, field))
}

fn delete_block_proof(
    unit: &Unit<'_>,
    stmt: &Stmt,
    watch: BindingId,
    field: &[u8],
) -> Option<Delete> {
    let Stmt::Do { body, .. } = stmt else {
        return None;
    };
    let [
        Stmt::Assign {
            targets, values, ..
        },
    ] = body.stmts.as_slice()
    else {
        return None;
    };
    let [target] = targets.as_slice() else {
        return None;
    };
    let [Expr::Nil { .. }] = values.exprs.as_slice() else {
        return None;
    };
    let AssignTarget::Field {
        table,
        name,
        nav: false,
        ..
    } = target
    else {
        return None;
    };
    if name.bytes != field {
        return None;
    }
    let Expr::Paren { span, inner } = table.as_ref() else {
        return None;
    };
    let (call_span, owner_span, key_span) = rawget_key_one(unit, inner, watch)?;
    Some(Delete {
        receiver_span: *span,
        call_span,
        owner_span,
        key_span,
    })
}

fn rawlen_return(unit: &Unit<'_>, stmt: &Stmt, observer: BindingId) -> Option<()> {
    let Stmt::Return { values, .. } = stmt else {
        return None;
    };
    let [expr] = values.exprs.as_slice() else {
        return None;
    };
    let Expr::SuffixChain { base, steps, .. } = expr else {
        return None;
    };
    unshadowed(unit, base, b"rawlen")?;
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
    let [arg] = args.exprs.as_slice() else {
        return None;
    };
    resolved_local(unit, arg, observer).then_some(())
}

fn named_write(
    unit: &Unit<'_>,
    stmt: &Stmt,
    owner: BindingId,
    value: BindingId,
) -> Option<Vec<u8>> {
    let Stmt::Assign {
        targets, values, ..
    } = stmt
    else {
        return None;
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
        return None;
    };
    let [expr] = values.exprs.as_slice() else {
        return None;
    };
    if !resolved_local(unit, table, owner) || !resolved_local(unit, expr, value) {
        return None;
    }
    Some(name.bytes.clone())
}

fn index_write(unit: &Unit<'_>, stmt: &Stmt, owner: BindingId, value: BindingId) -> Option<()> {
    let Stmt::Assign {
        targets, values, ..
    } = stmt
    else {
        return None;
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
        return None;
    };
    let [expr] = values.exprs.as_slice() else {
        return None;
    };
    key_one(key)?;
    if resolved_local(unit, table, owner) && resolved_local(unit, expr, value) {
        Some(())
    } else {
        None
    }
}

fn mode_assignment(unit: &Unit<'_>, stmt: &Stmt, mt: BindingId) -> Option<()> {
    let Stmt::Assign {
        targets, values, ..
    } = stmt
    else {
        return None;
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
        return None;
    };
    let [Expr::String { bytes, .. }] = values.exprs.as_slice() else {
        return None;
    };
    if name.bytes != b"__mode" || bytes != b"v" || !resolved_local(unit, table, mt) {
        return None;
    }
    Some(())
}

fn setmetatable(unit: &Unit<'_>, stmt: &Stmt, table: BindingId, mt: BindingId) -> Option<()> {
    let Stmt::Call { call, .. } = stmt else {
        return None;
    };
    let Expr::SuffixChain { base, steps, .. } = call else {
        return None;
    };
    unshadowed(unit, base, b"setmetatable")?;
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
    let [owner, meta] = args.exprs.as_slice() else {
        return None;
    };
    if resolved_local(unit, owner, table) && resolved_local(unit, meta, mt) {
        Some(())
    } else {
        None
    }
}

fn collect_mode(unit: &Unit<'_>, stmt: &Stmt, mode: &[u8]) -> Option<Span> {
    let Stmt::Call { call, .. } = stmt else {
        return None;
    };
    let Expr::SuffixChain { base, steps, span } = call else {
        return None;
    };
    unshadowed(unit, base, b"collectgarbage")?;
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
    (bytes == mode).then_some(*span)
}

fn rawget_key_one(unit: &Unit<'_>, expr: &Expr, watch: BindingId) -> Option<(Span, Span, Span)> {
    let Expr::SuffixChain { base, steps, .. } = expr else {
        return None;
    };
    unshadowed(unit, base, b"rawget")?;
    let [
        Suffix::Call {
            span,
            args: Args::List(args),
            nav: false,
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    let [owner, key] = args.exprs.as_slice() else {
        return None;
    };
    let Expr::Name {
        span: owner_span, ..
    } = owner
    else {
        return None;
    };
    if !resolved_local(unit, owner, watch) {
        return None;
    }
    let key_span = key_one(key)?;
    Some((*span, *owner_span, key_span))
}

fn local_table(unit: &Unit<'_>, stmt: &Stmt) -> Option<BindingId> {
    let Stmt::Local { names, values, .. } = stmt else {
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
    unit.resolution().bindings.iter().position(|binding| {
        binding.span == name.span
            && binding.kind == BindingKind::Local
            && binding.function_id == 0
            && !binding.const_binding
    })
}

fn resolved_local(unit: &Unit<'_>, expr: &Expr, expected: BindingId) -> bool {
    let Expr::Name { span, .. } = expr else {
        return false;
    };
    unit.use_at(*span)
        .is_some_and(|use_site| use_site.binding == Some(expected) && use_site.function_id == 0)
}

fn unshadowed(unit: &Unit<'_>, expr: &Expr, spelling: &[u8]) -> Option<Span> {
    let Expr::Name { span, name } = expr else {
        return None;
    };
    if name.bytes != spelling {
        return None;
    }
    unit.use_at(*span)
        .is_some_and(|use_site| use_site.binding.is_none() && use_site.function_id == 0)
        .then_some(*span)
}

fn key_one(expr: &Expr) -> Option<Span> {
    let Expr::Number {
        span,
        raw,
        kind: NumberKind::Integer | NumberKind::Float,
    } = expr
    else {
        return None;
    };
    let value = raw.parse::<f64>().ok()?;
    (value.to_bits() == 1.0f64.to_bits()).then_some(*span)
}

fn paren_span(expr: &Expr) -> Option<Span> {
    match expr {
        Expr::Paren { span, .. } => Some(*span),
        _ => None,
    }
}

fn visible(unit: &Unit<'_>, binding: BindingId, at: u32) -> bool {
    unit.resolution()
        .bindings
        .get(binding)
        .is_some_and(|resolved| {
            resolved.function_id == 0
                && resolved.kind == BindingKind::Local
                && resolved.visible_from <= at
                && at < resolved.visible_to
        })
}

fn refuse(unit: &Unit<'_>, span: Span) -> PlanError {
    error(
        unit,
        Phase::Validate,
        span,
        PlanErrorKind::UnsupportedTarget {
            shape: "unproven rooted weak lookup",
        },
    )
}
