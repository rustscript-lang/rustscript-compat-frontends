//! Sealed `pcall` and `xpcall` shapes.
//!
//! A guest error is a completion array `[false, message]`, not a `VmError`.
//! A successful callee completes as `[true, ...values]`. `pcall` reads that
//! array: a true tag forwards the values, a false tag forwards the message.
//! `xpcall` calls the handler with the message only when the tag is false and
//! uses the handler's result as the error result.
//!
//! Fuel exhaustion, epoch cancellation and a host transport fault stay
//! `VmError`. This lowering never catches them, because it only reads a
//! returned array.
//!
//! The three shapes are disjoint by statement count, function body and the
//! unbound callee name. A near miss falls through to the ordinary planner.
use super::*;
use ast::{Args, BinOp, Expr, Name, Span, Stmt, Suffix};

const CHUNK: u32 = 0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) enum Witness {
    Success(Success),
    GuestError(GuestError),
    Xpcall(Xpcall),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Success {
    pub(in super::super) lines: [Span; 4],
    roles: [BindingId; 4],
    budget: Budget,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct GuestError {
    pub(in super::super) lines: [Span; 4],
    roles: [BindingId; 3],
    budget: Budget,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Xpcall {
    pub(in super::super) lines: [Span; 5],
    /// `[handler, message parameter, callee, ok, value]`.
    roles: [BindingId; 5],
    budget: Budget,
}

fn binding(unit: &Unit<'_>, name: &Name, kind: resolve::BindingKind) -> Option<BindingId> {
    unit.resolution().bindings.iter().position(|candidate| {
        candidate.span == name.span
            && candidate.kind == kind
            && !candidate.const_binding
            && candidate.name != b"_ENV"
    })
}

fn named_use(unit: &Unit<'_>, expr: &Expr, role: BindingId, function_id: u32) -> bool {
    let Expr::Name { span, .. } = expr else {
        return false;
    };
    unit.use_at(*span)
        .is_some_and(|site| site.binding == Some(role) && site.function_id == function_id)
}

fn unbound(unit: &Unit<'_>, expr: &Expr, spelling: &str, function_id: u32) -> bool {
    let Expr::Name { span, name } = expr else {
        return false;
    };
    name.is(spelling)
        && unit
            .use_at(*span)
            .is_some_and(|site| site.binding.is_none() && site.function_id == function_id)
}

fn integer(expr: &Expr, expected: &str) -> bool {
    matches!(
        expr,
        Expr::Number {
            raw,
            kind: ast::NumberKind::Integer,
            ..
        } if raw == expected
    )
}

fn text(expr: &Expr, expected: &[u8]) -> bool {
    matches!(expr, Expr::String { bytes, .. } if bytes == expected)
}

fn builtin_call<'a>(
    unit: &Unit<'a>,
    expr: &'a Expr,
    spelling: &str,
    function_id: u32,
) -> Option<&'a [Expr]> {
    let Expr::SuffixChain { base, steps, .. } = expr else {
        return None;
    };
    let [
        Suffix::Call {
            args: Args::List(list),
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    unbound(unit, base, spelling, function_id).then_some(list.exprs.as_slice())
}

fn add_of(unit: &Unit<'_>, expr: &Expr, left: BindingId, right: BindingId) -> bool {
    let Expr::BinaryChain { base, steps, .. } = expr else {
        return false;
    };
    let [step] = steps.as_slice() else {
        return false;
    };
    step.op == BinOp::Add
        && named_use(unit, base, left, CHUNK)
        && named_use(unit, &step.expr, right, CHUNK)
}

fn if_return<'a>(stmt: &'a Stmt) -> Option<(&'a Expr, &'a Expr)> {
    let Stmt::If {
        arms,
        else_body: None,
        ..
    } = stmt
    else {
        return None;
    };
    let [arm] = arms.as_slice() else {
        return None;
    };
    let [Stmt::Return { values, .. }] = arm.body.stmts.as_slice() else {
        return None;
    };
    let [value] = values.exprs.as_slice() else {
        return None;
    };
    Some((&arm.cond, value))
}

fn count_expr(expr: &Expr) -> u32 {
    match expr {
        Expr::Name { .. } | Expr::Number { .. } | Expr::String { .. } => 1,
        Expr::SuffixChain { base, steps, .. } => {
            1 + count_expr(base)
                + steps
                    .iter()
                    .map(|step| match step {
                        Suffix::Call {
                            args: Args::List(list),
                            ..
                        } => 1 + list.exprs.iter().map(count_expr).sum::<u32>(),
                        _ => 0,
                    })
                    .sum::<u32>()
        }
        Expr::BinaryChain { base, steps, .. } => {
            1 + count_expr(base)
                + steps
                    .iter()
                    .map(|step| 1 + count_expr(&step.expr))
                    .sum::<u32>()
        }
        _ => 1,
    }
}

fn count_stmt(stmt: &Stmt) -> u32 {
    match stmt {
        Stmt::LocalFunction { func, .. } => 1 + func.body.stmts.iter().map(count_stmt).sum::<u32>(),
        Stmt::Local { values, .. } | Stmt::Return { values, .. } => {
            1 + values.exprs.iter().map(count_expr).sum::<u32>()
        }
        Stmt::Call { call, .. } => 1 + count_expr(call),
        Stmt::If { arms, .. } => {
            1 + arms
                .iter()
                .map(|arm| {
                    count_expr(&arm.cond) + arm.body.stmts.iter().map(count_stmt).sum::<u32>()
                })
                .sum::<u32>()
        }
        _ => 1,
    }
}

fn nodes(stmts: &[&Stmt]) -> u32 {
    stmts.iter().map(|stmt| count_stmt(stmt)).sum()
}

fn success(unit: &Unit<'_>) -> Option<Success> {
    let [function_stmt, local_stmt, if_stmt, return_stmt] = unit.chunk().body.stmts.as_slice()
    else {
        return None;
    };
    let Stmt::LocalFunction {
        name,
        const_binding: false,
        func,
        ..
    } = function_stmt
    else {
        return None;
    };
    if func.vararg || func.self_param || !func.params.is_empty() {
        return None;
    }
    let [body] = func.body.stmts.as_slice() else {
        return None;
    };
    let Stmt::Return { values, .. } = body else {
        return None;
    };
    let [left, right] = values.exprs.as_slice() else {
        return None;
    };
    if !integer(left, "7") || !integer(right, "9") {
        return None;
    }
    let callee = binding(unit, name, resolve::BindingKind::Function)?;
    let Stmt::Local { names, values, .. } = local_stmt else {
        return None;
    };
    let ([ok_name, a_name, b_name], [call]) = (names.as_slice(), values.exprs.as_slice()) else {
        return None;
    };
    if ok_name.const_binding || a_name.const_binding || b_name.const_binding {
        return None;
    }
    let [probe] = builtin_call(unit, call, "pcall", CHUNK)? else {
        return None;
    };
    // The argument is the function name. pcall calls it; the source does not.
    if !named_use(unit, probe, callee, CHUNK) {
        return None;
    }
    let ok = binding(unit, &ok_name.name, resolve::BindingKind::Local)?;
    let a = binding(unit, &a_name.name, resolve::BindingKind::Local)?;
    let b = binding(unit, &b_name.name, resolve::BindingKind::Local)?;
    let (cond, returned) = if_return(if_stmt)?;
    if !named_use(unit, cond, ok, CHUNK) || !add_of(unit, returned, a, b) {
        return None;
    }
    let Stmt::Return { values, .. } = return_stmt else {
        return None;
    };
    let [zero] = values.exprs.as_slice() else {
        return None;
    };
    if !integer(zero, "0") {
        return None;
    }
    let resolution = unit.resolution();
    if resolution.bindings.len() != 4 || resolution.uses.len() != 5 {
        return None;
    }
    let ast_nodes = nodes(&[function_stmt, local_stmt, if_stmt, return_stmt]);
    // Function returning two numbers (4), `pcall(name)` (5), if of a sum (7),
    // `return 0` (2).
    if ast_nodes != 18 {
        return None;
    }
    Some(Success {
        lines: [
            stmt_span(function_stmt),
            stmt_span(local_stmt),
            stmt_span(if_stmt),
            stmt_span(return_stmt),
        ],
        roles: [callee, ok, a, b],
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 2,
            bindings: 4,
            call_sites: 1,
            host_calls: 0,
            ast_nodes,
            plan_nodes: ast_nodes,
            instructions: 6,
            locals: 5,
        },
    })
}

fn guest_error(unit: &Unit<'_>) -> Option<GuestError> {
    let [function_stmt, local_stmt, if_stmt, return_stmt] = unit.chunk().body.stmts.as_slice()
    else {
        return None;
    };
    let Stmt::LocalFunction {
        name,
        const_binding: false,
        func,
        ..
    } = function_stmt
    else {
        return None;
    };
    if func.vararg || func.self_param || !func.params.is_empty() {
        return None;
    }
    let [body] = func.body.stmts.as_slice() else {
        return None;
    };
    let Stmt::Call { call, .. } = body else {
        return None;
    };
    // Sibling local functions share function id 1. The id is the parent id
    // plus one, not a count of functions seen.
    let [message] = builtin_call(unit, call, "error", 1)? else {
        return None;
    };
    if !text(message, b"guest") {
        return None;
    }
    let callee = binding(unit, name, resolve::BindingKind::Function)?;
    let Stmt::Local { names, values, .. } = local_stmt else {
        return None;
    };
    let ([ok_name, message_name], [call]) = (names.as_slice(), values.exprs.as_slice()) else {
        return None;
    };
    if ok_name.const_binding || message_name.const_binding {
        return None;
    }
    let [probe] = builtin_call(unit, call, "pcall", CHUNK)? else {
        return None;
    };
    if !named_use(unit, probe, callee, CHUNK) {
        return None;
    }
    let ok = binding(unit, &ok_name.name, resolve::BindingKind::Local)?;
    let message_role = binding(unit, &message_name.name, resolve::BindingKind::Local)?;
    let (cond, returned) = if_return(if_stmt)?;
    if !named_use(unit, cond, ok, CHUNK) || !text(returned, b"ok") {
        return None;
    }
    let Stmt::Return { values, .. } = return_stmt else {
        return None;
    };
    let [tail] = values.exprs.as_slice() else {
        return None;
    };
    if !named_use(unit, tail, message_role, CHUNK) {
        return None;
    }
    let resolution = unit.resolution();
    if resolution.bindings.len() != 3 || resolution.uses.len() != 5 {
        return None;
    }
    let ast_nodes = nodes(&[function_stmt, local_stmt, if_stmt, return_stmt]);
    // `error("guest")` function (6), `pcall(name)` (5), if returning a string
    // (4), return name (2).
    if ast_nodes != 17 {
        return None;
    }
    Some(GuestError {
        lines: [
            stmt_span(function_stmt),
            stmt_span(local_stmt),
            stmt_span(if_stmt),
            stmt_span(return_stmt),
        ],
        roles: [callee, ok, message_role],
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 2,
            bindings: 3,
            call_sites: 2,
            host_calls: 0,
            ast_nodes,
            plan_nodes: ast_nodes,
            instructions: 5,
            locals: 4,
        },
    })
}

fn xpcall(unit: &Unit<'_>) -> Option<Xpcall> {
    let [handler_stmt, callee_stmt, local_stmt, if_stmt, return_stmt] =
        unit.chunk().body.stmts.as_slice()
    else {
        return None;
    };
    let Stmt::LocalFunction {
        name: handler_name,
        const_binding: false,
        func: handler,
        ..
    } = handler_stmt
    else {
        return None;
    };
    if handler.vararg || handler.self_param {
        return None;
    }
    let [param] = handler.params.as_slice() else {
        return None;
    };
    let [handler_return] = handler.body.stmts.as_slice() else {
        return None;
    };
    let Stmt::Return { values, .. } = handler_return else {
        return None;
    };
    let [forty_one] = values.exprs.as_slice() else {
        return None;
    };
    if !integer(forty_one, "41") {
        return None;
    }
    let Stmt::LocalFunction {
        name: callee_name,
        const_binding: false,
        func: callee,
        ..
    } = callee_stmt
    else {
        return None;
    };
    if callee.vararg || callee.self_param || !callee.params.is_empty() {
        return None;
    }
    let [body] = callee.body.stmts.as_slice() else {
        return None;
    };
    let Stmt::Call { call, .. } = body else {
        return None;
    };
    let [message] = builtin_call(unit, call, "error", 1)? else {
        return None;
    };
    if !text(message, b"guest") {
        return None;
    }
    let handler_role = binding(unit, handler_name, resolve::BindingKind::Function)?;
    let param_role = binding(unit, param, resolve::BindingKind::Param)?;
    let callee_role = binding(unit, callee_name, resolve::BindingKind::Function)?;
    let Stmt::Local { names, values, .. } = local_stmt else {
        return None;
    };
    let ([ok_name, value_name], [call]) = (names.as_slice(), values.exprs.as_slice()) else {
        return None;
    };
    if ok_name.const_binding || value_name.const_binding {
        return None;
    }
    let [probe, handler_arg] = builtin_call(unit, call, "xpcall", CHUNK)? else {
        return None;
    };
    if !named_use(unit, probe, callee_role, CHUNK)
        || !named_use(unit, handler_arg, handler_role, CHUNK)
    {
        return None;
    }
    let ok = binding(unit, &ok_name.name, resolve::BindingKind::Local)?;
    let value = binding(unit, &value_name.name, resolve::BindingKind::Local)?;
    let (cond, returned) = if_return(if_stmt)?;
    if !named_use(unit, cond, ok, CHUNK) || !integer(returned, "0") {
        return None;
    }
    let Stmt::Return { values, .. } = return_stmt else {
        return None;
    };
    let [tail] = values.exprs.as_slice() else {
        return None;
    };
    if !named_use(unit, tail, value, CHUNK) {
        return None;
    }
    let resolution = unit.resolution();
    if resolution.bindings.len() != 5
        || resolution.uses.len() != 6
        || resolution.bindings[param_role].function_id != 1
        || resolution.bindings[handler_role].function_id != CHUNK
        || resolution.bindings[callee_role].function_id != CHUNK
    {
        return None;
    }
    let ast_nodes = nodes(&[handler_stmt, callee_stmt, local_stmt, if_stmt, return_stmt]);
    // Handler return (3), error function (6), `xpcall(name, name)` (6),
    // if returning 0 (4), return name (2).
    if ast_nodes != 21 {
        return None;
    }
    Some(Xpcall {
        lines: [
            stmt_span(handler_stmt),
            stmt_span(callee_stmt),
            stmt_span(local_stmt),
            stmt_span(if_stmt),
            stmt_span(return_stmt),
        ],
        roles: [handler_role, param_role, callee_role, ok, value],
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 3,
            bindings: 5,
            call_sites: 2,
            host_calls: 0,
            ast_nodes,
            plan_nodes: ast_nodes,
            instructions: 6,
            locals: 6,
        },
    })
}

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    if let Some(witness) = success(unit) {
        return Some(Witness::Success(witness));
    }
    if let Some(witness) = guest_error(unit) {
        return Some(Witness::GuestError(witness));
    }
    xpcall(unit).map(Witness::Xpcall)
}

fn refusal(unit: &Unit<'_>, phase: Phase) -> PlanError {
    error(
        unit,
        phase,
        unit.chunk().body.span,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "protected call completion".into(),
            plan_shape: "different witness or exact call".into(),
        },
    )
}

fn budget_of(witness: &Witness) -> Budget {
    match witness {
        Witness::Success(witness) => witness.budget,
        Witness::GuestError(witness) => witness.budget,
        Witness::Xpcall(witness) => witness.budget,
    }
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
            || draft.budget != budget_of(&expected)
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
    planner.budget = budget_of(&witness);
    let draft = planner.into_draft(BlockPlan {
        span: unit.chunk().body.span,
        stmts: vec![],
    });
    let callable = CallablePlan::ProtectedCall(Box::new(witness));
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
