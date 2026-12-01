//! Source seal for a staged table argument that must survive a later collection.
//!
//! The admitted suffix is exactly:
//!
//! ```lua
//! local function sweep()
//!   collectgarbage('collect')
//!   return nil
//! end
//! setmetatable(rawget(weak, 1), (sweep()))
//! collectgarbage('collect')
//! return 41
//! ```
//!
//! The prefix is the existing straight-line/`do` table-building graph. It must
//! prove that the private read of `weak[1]` can yield only the issued table
//! written there or nil: exactly one numeric write to that key, from a fresh
//! table local whose `do` scope has already expired, with `weak` proven to be a
//! weak-value table and no alias between that target and the live root packet.
//!
//! The caller stages the read once, before the child call. The child's one
//! internal argument is the current lexical root packet with the staged table
//! appended when it is nonnil. The child hands that packet straight to the
//! existing ordinary collection adapter, so the adapter's own frame cleanup
//! releases the staged root before the consumer runs. The nil case adds no root
//! and still executes the child; the existing `set_metatable` adapter then
//! reports its ordinary consumer error. The second source collection uses a
//! separately derived lexical-only packet and therefore cannot keep the staged
//! item alive.
//!
//! A new compiler-private, exact catalog holds the single staged-read host
//! operation. The existing `CompilerOp`, every old catalog and the runtime's
//! collection contract are untouched.

use super::zero_arg_collect::{child_decimal_return, unsupported};
use super::*;
use ast::{AssignTarget, Expr, Span, Stmt};
use resolve::BindingKind;

/// Exact private host name of the staged numeric-key read.
pub(crate) const PENDING_READ_HOST: &str = super::super::host_owner::PENDING_TABLE_READ;

/// The sealed form of one staged table argument across a collecting child.
#[derive(Debug)]
pub(crate) struct PendingTableArgument {
    /// Resolver binding of the caller's lexical child function.
    pub lexical: BindingId,
    /// Span of the whole `local function` declaration.
    pub declaration: Span,
    /// Span of the declared lexical name.
    pub name_span: Span,
    /// Span of the child callee name (`sweep`) inside the consumer.
    pub child_call_span: Span,
    /// Span of the child call expression, including its optional parentheses.
    pub child_call_expr_span: Span,
    /// The private staged read of `rawget(weak, 1)`.
    pub read_call: HostCallId,
    pub read_span: Span,
    pub rawget_callee_span: Span,
    pub key_span: Span,
    /// The exact lexical table read by the staged lookup.
    pub weak: BindingId,
    /// The fresh, expired table local written to `weak[1]`.
    pub target: BindingId,
    /// Child-owned ordinary collection site and its paired host call.
    pub child_collect_site: SiteId,
    pub child_collect_call: HostCallId,
    pub child_collect_span: Span,
    pub child_collect_callee_span: Span,
    pub child_collect_arg_span: Span,
    /// Span of the child's `return nil` token.
    pub child_nil_span: Span,
    /// The real consumer call into the existing `set_metatable` host operation.
    pub consumer_call: HostCallId,
    pub consumer_span: Span,
    pub consumer_callee_span: Span,
    /// The independent second source collection, lexical roots only.
    pub source_collect_site: SiteId,
    pub source_collect_call: HostCallId,
    pub source_collect_span: Span,
    pub source_collect_callee_span: Span,
    pub source_collect_arg_span: Span,
    /// Exact visible caller table bindings at the staging point.
    pub roots: Vec<BindingId>,
    /// Production always appends the staged table when nonnil. The seal re-derives
    /// this flag; a test-only mutation can drop the append to prove the first
    /// collection really retired the staged object before consumption.
    pub staged_root: bool,
    /// Test-only control order. Production always stages the read before the
    /// child call; the reverse control evaluates the child first so the later
    /// read observes the already-cleared weak entry.
    pub read_after_child: bool,
    /// The finite decimal value the chunk returns.
    pub value: f64,
    pub value_span: Span,
    /// Caller's `ReturnScalar` compiler call.
    pub finish: HostCallId,
    pub finish_span: Span,
}

/// Structural route selector. It is deliberately narrower than the seal: the
/// seal re-derives every span, binding and operand before emission.
pub(super) fn has_shape(unit: &Unit<'_>) -> bool {
    let stmts = &unit.chunk().body.stmts;
    let Some(declaration) = stmts
        .iter()
        .position(|stmt| matches!(stmt, Stmt::LocalFunction { .. }))
    else {
        return false;
    };
    if stmts
        .iter()
        .filter(|stmt| matches!(stmt, Stmt::LocalFunction { .. }))
        .count()
        != 1
    {
        return false;
    }
    let Stmt::LocalFunction {
        func,
        const_binding: false,
        ..
    } = &stmts[declaration]
    else {
        return false;
    };
    if !func.params.is_empty() || func.vararg || func.self_param {
        return false;
    }
    // Exactly three suffix statements: consumer, second collection, return.
    if stmts.len() != declaration + 4 {
        return false;
    }
    let [consumer, source_collect, Stmt::Return { values, .. }] = &stmts[declaration + 1..] else {
        return false;
    };
    matches!(values.exprs.as_slice(), [Expr::Number { .. }])
        && matches!(consumer, Stmt::Call { call, .. } if consumer_parts(call).is_some())
        && matches!(source_collect, Stmt::Call { call, .. }
            if zero_arg_collect::direct_call_parts(call).is_some())
}

/// A re-derivable structural view of the whole closed shape. Both `build` and
/// `validate` call [`parse`], so the seal cannot drift from its own construction.
struct Shape {
    declaration_index: usize,
    declaration: Span,
    name_span: Span,
    lexical: BindingId,
    child_call_span: Span,
    child_call_expr_span: Span,
    child_collect_stmt_span: Span,
    child_collect_span: Span,
    child_collect_callee_span: Span,
    child_collect_arg_span: Span,
    child_nil_span: Span,
    read_span: Span,
    rawget_callee_span: Span,
    key_span: Span,
    weak: BindingId,
    weak_name_span: Span,
    mode: BindingId,
    target: BindingId,
    consumer_span: Span,
    consumer_callee_span: Span,
    source_collect_span: Span,
    source_collect_callee_span: Span,
    source_collect_arg_span: Span,
    value: f64,
    value_span: Span,
    return_span: Span,
}

pub(super) fn seal<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    let (draft, callable) = build(unit, catalog, profile)?;
    validate(unit, catalog, profile, draft, callable)
}

fn parse(unit: &Unit<'_>, profile: &Profile, phase: Phase) -> Result<Shape, PlanError> {
    let stmts = &unit.chunk().body.stmts;
    let declaration_index = stmts
        .iter()
        .position(|stmt| matches!(stmt, Stmt::LocalFunction { .. }))
        .expect("has_shape found the declaration");
    let Stmt::LocalFunction {
        span,
        name,
        const_binding,
        func,
    } = &stmts[declaration_index]
    else {
        unreachable!("position matched a local function")
    };
    if *const_binding || !func.params.is_empty() || func.vararg || func.self_param {
        return Err(unsupported(
            unit,
            phase,
            *span,
            "zero-parameter pending-table child",
        ));
    }
    if stmts.len() != declaration_index + 4 {
        return Err(unsupported(unit, phase, *span, "pending-table suffix"));
    }
    let [consumer_stmt, source_collect_stmt, return_stmt] = &stmts[declaration_index + 1..] else {
        unreachable!("statement count checked")
    };

    // Child body: exactly `collectgarbage('collect')` then `return nil`.
    let [collect_stmt, child_return] = func.body.stmts.as_slice() else {
        return Err(unsupported(
            unit,
            phase,
            func.body.span,
            "collect then nil return",
        ));
    };
    let (child_collect_span, child_collect_callee_span, child_collect_arg_span) =
        zero_arg_collect::child_collect_call(unit, profile, collect_stmt).map_err(
            |mut error| {
                error.phase = phase;
                error
            },
        )?;
    let Stmt::Return {
        span: child_return_span,
        values: child_values,
    } = child_return
    else {
        return Err(unsupported(
            unit,
            phase,
            stmt_span(child_return),
            "nil return statement",
        ));
    };
    let [
        Expr::Nil {
            span: child_nil_span,
        },
    ] = child_values.exprs.as_slice()
    else {
        return Err(unsupported(
            unit,
            phase,
            *child_return_span,
            "one nil return token",
        ));
    };

    // Consumer: `setmetatable(rawget(weak, 1), (<child call>))`.
    let Stmt::Call { call, .. } = consumer_stmt else {
        return Err(unsupported(
            unit,
            phase,
            stmt_span(consumer_stmt),
            "setmetatable call statement",
        ));
    };
    let (consumer_span, consumer_callee_span, consumer_name, consumer_args) = consumer_parts(call)
        .ok_or_else(|| unsupported(unit, phase, call.span(), "setmetatable call expression"))?;
    if consumer_name.bytes != b"setmetatable" {
        return Err(unsupported(
            unit,
            phase,
            consumer_callee_span,
            "unshadowed setmetatable consumer",
        ));
    }
    let Some(consumer_use) = unit.use_at(consumer_callee_span) else {
        return Err(error(
            unit,
            phase,
            consumer_callee_span,
            PlanErrorKind::ForeignBinding {
                binding: usize::MAX,
            },
        ));
    };
    if consumer_use.binding.is_some() {
        return Err(error(
            unit,
            phase,
            consumer_callee_span,
            PlanErrorKind::ShadowedBuiltin {
                spelling: "setmetatable".to_string(),
                binding: consumer_use.binding.unwrap_or(usize::MAX),
            },
        ));
    }
    if profile.builtin_with_mode("setmetatable", None).is_none() {
        return Err(unsupported(
            unit,
            phase,
            consumer_callee_span,
            "setmetatable profile rule",
        ));
    }
    let [first, second] = consumer_args else {
        return Err(unsupported(
            unit,
            phase,
            consumer_span,
            "setmetatable two arguments",
        ));
    };

    // First operand is the private numeric-key read of this exact table.
    let (read_span, rawget_callee_span, rawget_name, rawget_args) =
        zero_arg_collect::direct_call_parts(first)
            .ok_or_else(|| unsupported(unit, phase, first.span(), "staged rawget call"))?;
    if rawget_name.bytes != b"rawget" {
        return Err(unsupported(
            unit,
            phase,
            rawget_callee_span,
            "unshadowed rawget staged read",
        ));
    }
    let Some(rawget_use) = unit.use_at(rawget_callee_span) else {
        return Err(error(
            unit,
            phase,
            rawget_callee_span,
            PlanErrorKind::ForeignBinding {
                binding: usize::MAX,
            },
        ));
    };
    if rawget_use.binding.is_some() {
        return Err(error(
            unit,
            phase,
            rawget_callee_span,
            PlanErrorKind::ShadowedBuiltin {
                spelling: "rawget".to_string(),
                binding: rawget_use.binding.unwrap_or(usize::MAX),
            },
        ));
    }
    if profile.builtin_with_mode("rawget", None).is_none() {
        return Err(unsupported(
            unit,
            phase,
            rawget_callee_span,
            "rawget profile rule",
        ));
    }
    let [
        Expr::Name {
            span: weak_span, ..
        },
        key,
    ] = rawget_args
    else {
        return Err(unsupported(
            unit,
            phase,
            read_span,
            "rawget table and numeric key",
        ));
    };
    let Some(weak) = unit.use_at(*weak_span).and_then(|site| site.binding) else {
        return Err(error(
            unit,
            phase,
            *weak_span,
            PlanErrorKind::ForeignBinding {
                binding: usize::MAX,
            },
        ));
    };
    let Expr::Number {
        span: key_span,
        raw,
        kind,
    } = key
    else {
        return Err(unsupported(
            unit,
            phase,
            key.span(),
            "finite decimal staged key",
        ));
    };
    if !matches!(kind, ast::NumberKind::Integer | ast::NumberKind::Float)
        || raw.parse::<f64>().ok().map(f64::to_bits) != Some(1.0f64.to_bits())
    {
        return Err(unsupported(
            unit,
            phase,
            *key_span,
            "staged key is exactly one",
        ));
    }

    // Second operand is the declared lexical child's direct zero-argument
    // call; parentheses may wrap its result but never its callee.
    let inner = unwrap_paren(second);
    let (child_call_expr_span, child_call_span, child_name, child_args) =
        zero_arg_collect::direct_call_parts(inner)
            .ok_or_else(|| unsupported(unit, phase, second.span(), "staged child call"))?;
    let lexical = producer::declaration_id(unit, name, 0, BindingKind::Function)?;
    let Some(child_use) = unit.use_at(child_call_span) else {
        return Err(error(
            unit,
            phase,
            child_call_span,
            PlanErrorKind::ForeignBinding { binding: lexical },
        ));
    };
    if child_use.binding != Some(lexical) || child_use.function_id != 0 {
        return Err(error(
            unit,
            phase,
            child_call_span,
            PlanErrorKind::UnsupportedCall {
                shape: "consumer argument calls the declared lexical function",
            },
        ));
    }
    if !child_args.is_empty() {
        return Err(error(
            unit,
            phase,
            child_call_expr_span,
            PlanErrorKind::WrongArity {
                expected: 0,
                actual: child_args.len(),
            },
        ));
    }
    if child_name.bytes != name.bytes {
        return Err(error(
            unit,
            phase,
            child_call_span,
            PlanErrorKind::UnsupportedCall {
                shape: "consumer argument calls the declared lexical function",
            },
        ));
    }

    // Independent second source collection statement.
    let (source_collect_span, source_collect_callee_span, source_collect_arg_span) =
        zero_arg_collect::child_collect_call(unit, profile, source_collect_stmt).map_err(
            |mut error| {
                error.phase = phase;
                error
            },
        )?;

    // Terminal finite decimal return.
    let (value, value_span) = child_decimal_return(unit, return_stmt).map_err(|mut error| {
        error.phase = phase;
        error
    })?;

    let proof = prove_prefix(unit, &stmts[..declaration_index], weak, phase)?;

    Ok(Shape {
        declaration_index,
        declaration: *span,
        name_span: name.span,
        lexical,
        child_call_span,
        child_call_expr_span,
        child_collect_stmt_span: stmt_span(collect_stmt),
        child_collect_span,
        child_collect_callee_span,
        child_collect_arg_span,
        child_nil_span: *child_nil_span,
        read_span,
        rawget_callee_span,
        key_span: *key_span,
        weak,
        weak_name_span: *weak_span,
        mode: proof.mode,
        target: proof.target,
        consumer_span,
        consumer_callee_span,
        source_collect_span,
        source_collect_callee_span,
        source_collect_arg_span,
        value,
        value_span,
        return_span: return_stmt_span(return_stmt),
    })
}

fn consumer_parts<'a>(expr: &'a Expr) -> Option<(Span, Span, &'a ast::Name, &'a [Expr])> {
    let (span, callee_span, name, args) = zero_arg_collect::direct_call_parts(expr)?;
    Some((span, callee_span, name, args))
}

fn unwrap_paren(expr: &Expr) -> &Expr {
    match expr {
        Expr::Paren { inner, .. } => unwrap_paren(inner),
        other => other,
    }
}

fn return_stmt_span(stmt: &Stmt) -> Span {
    stmt_span(stmt)
}

struct PrefixProof {
    mode: BindingId,
    target: BindingId,
}

/// Prove the staged read from the prefix itself: the table is weak-value, it
/// has exactly one write at key one, that write stores a fresh local table whose
/// scope expires before the consumer, and the write target is not the weak
/// table or its mode table.
fn prove_prefix(
    unit: &Unit<'_>,
    stmts: &[Stmt],
    weak: BindingId,
    phase: Phase,
) -> Result<PrefixProof, PlanError> {
    let mut key_writes = 0usize;
    let mut target: Option<BindingId> = None;
    let mut weak_reassigned = false;
    let mut mode: Option<BindingId> = None;
    let mut weak_mode_installed = false;
    walk_prefix(
        unit,
        stmts,
        weak,
        phase,
        &mut key_writes,
        &mut target,
        &mut weak_reassigned,
        &mut mode,
        &mut weak_mode_installed,
    )?;
    if weak_reassigned {
        return Err(unsupported(
            unit,
            phase,
            unit.resolution()
                .bindings
                .get(weak)
                .map_or(ast::Span::new(0, 0), |binding| binding.span),
            "pending-table owner is rebound",
        ));
    }
    let Some(target) = target else {
        return Err(unsupported(
            unit,
            phase,
            ast::Span::new(0, 0),
            "pending-table read has no issued table write",
        ));
    };
    if key_writes != 1 {
        return Err(unsupported(
            unit,
            phase,
            ast::Span::new(0, 0),
            "pending-table key is written more than once",
        ));
    }
    let Some(mode) = mode.filter(|_| weak_mode_installed) else {
        return Err(unsupported(
            unit,
            phase,
            ast::Span::new(0, 0),
            "pending-table owner is not a weak-value table",
        ));
    };
    if target == weak || target == mode {
        return Err(unsupported(
            unit,
            phase,
            ast::Span::new(0, 0),
            "pending-table target aliases the live packet",
        ));
    }
    Ok(PrefixProof { mode, target })
}

#[allow(clippy::too_many_arguments)]
fn walk_prefix(
    unit: &Unit<'_>,
    stmts: &[Stmt],
    weak: BindingId,
    phase: Phase,
    key_writes: &mut usize,
    target: &mut Option<BindingId>,
    weak_reassigned: &mut bool,
    mode: &mut Option<BindingId>,
    weak_mode_installed: &mut bool,
) -> Result<(), PlanError> {
    for stmt in stmts {
        match stmt {
            Stmt::Do { body, .. } => walk_prefix(
                unit,
                &body.stmts,
                weak,
                phase,
                key_writes,
                target,
                weak_reassigned,
                mode,
                weak_mode_installed,
            )?,
            Stmt::Assign {
                targets, values, ..
            } => {
                if let [AssignTarget::Name(name)] = targets.as_slice()
                    && unit.use_at(name.span).and_then(|site| site.binding) == Some(weak)
                {
                    *weak_reassigned = true;
                }
                if let [AssignTarget::Index { table, key, .. }] = targets.as_slice()
                    && matches!(
                        table.as_ref(),
                        Expr::Name { span, .. }
                            if unit.use_at(*span).and_then(|site| site.binding) == Some(weak)
                    )
                {
                    let Expr::Number { raw, kind, .. } = key.as_ref() else {
                        continue;
                    };
                    if !matches!(kind, ast::NumberKind::Integer | ast::NumberKind::Float)
                        || raw.parse::<f64>().ok().map(f64::to_bits) != Some(1.0f64.to_bits())
                    {
                        continue;
                    }
                    *key_writes += 1;
                    let [Expr::Name { span, .. }] = values.exprs.as_slice() else {
                        return Err(unsupported(
                            unit,
                            phase,
                            key.span(),
                            "pending-table write value is a local table",
                        ));
                    };
                    let Some(binding) = unit.use_at(*span).and_then(|site| site.binding) else {
                        return Err(unsupported(
                            unit,
                            phase,
                            *span,
                            "pending-table write value is a local table",
                        ));
                    };
                    *target = Some(binding);
                }
                // `mode.__mode = 'v'` names the weak-value mode table.
                if let [AssignTarget::Field { table, name, .. }] = targets.as_slice()
                    && name.bytes == b"__mode"
                    && matches!(
                        values.exprs.as_slice(),
                        [Expr::String { bytes, .. }] if bytes.as_slice() == b"v"
                    )
                    && let Expr::Name { span, .. } = table.as_ref()
                    && let Some(binding) = unit.use_at(*span).and_then(|site| site.binding)
                {
                    *mode = Some(binding);
                }
                // `setmetatable(weak, mode)` installs that mode.
                if let [AssignTarget::Name(_)] = targets.as_slice() {
                    // handled above
                }
            }
            Stmt::Call { call, .. } => {
                if let Some((_, callee_span, name, args)) =
                    zero_arg_collect::direct_call_parts(call)
                    && name.bytes == b"setmetatable"
                    && unit
                        .use_at(callee_span)
                        .is_some_and(|site| site.binding.is_none())
                    && let [
                        Expr::Name {
                            span: weak_span, ..
                        },
                        Expr::Name {
                            span: mode_span, ..
                        },
                    ] = args
                    && unit.use_at(*weak_span).and_then(|site| site.binding) == Some(weak)
                    && let Some(mode_binding) =
                        unit.use_at(*mode_span).and_then(|site| site.binding)
                {
                    *mode = Some(mode_binding);
                    *weak_mode_installed = true;
                }
            }
            Stmt::LocalFunction { .. } | Stmt::Function { .. } => {}
            _ => {}
        }
    }
    Ok(())
}

fn build<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<(PlanDraft<'u>, CallablePlan), PlanError> {
    let shape = parse(unit, profile, Phase::Plan)?;
    let chunk = &unit.chunk().body;

    // The terminal direct zero-argument child call is the proof that exempts a
    // nominal builtin spelling; no other builtin may be shadowed.
    scan_shadowed_builtin_calls_except(unit, profile, Some(shape.child_call_span))?;

    zero_arg_collect::validate_prefix_shape(
        unit,
        &chunk.stmts[..shape.declaration_index],
        Phase::Plan,
    )?;

    let mut host = Planner::new(
        unit,
        catalog,
        profile,
        profile.caps.collection_roots.min(S1A_ROOT_SLOTS),
    );
    host.scopes.push(Vec::new());
    let prefix = BlockPlan {
        span: chunk.span,
        stmts: chunk.stmts[..shape.declaration_index]
            .iter()
            .map(|stmt| host.plan_stmt(stmt, false, false))
            .collect::<Result<_, _>>()?,
    };
    validate_ignored_slot_declaration(unit, &prefix, Phase::Plan)?;

    host.budget
        .add_binding(profile.caps, shape.declaration, unit)?;
    for span in [
        shape.declaration,
        shape.name_span,
        shape.child_collect_stmt_span,
        shape.child_collect_callee_span,
        shape.child_collect_arg_span,
        shape.child_nil_span,
        shape.child_call_span,
        shape.child_call_expr_span,
        shape.read_span,
        shape.rawget_callee_span,
        shape.key_span,
        shape.consumer_span,
        shape.consumer_callee_span,
        shape.source_collect_span,
        shape.source_collect_callee_span,
        shape.source_collect_arg_span,
        shape.value_span,
        shape.return_span,
    ] {
        host.add_ast(span)?;
        host.add_plan_node(span)?;
    }

    let roots =
        zero_arg_collect::live_table_roots(unit, &host.bindings, shape.consumer_span.start)?;
    if !roots.contains(&shape.weak) {
        return Err(error(
            unit,
            Phase::Plan,
            shape.consumer_span,
            PlanErrorKind::WrongRoots { site: 0 },
        ));
    }
    if roots.contains(&shape.target) {
        return Err(error(
            unit,
            Phase::Plan,
            shape.consumer_span,
            PlanErrorKind::RootNotLive {
                site: 0,
                binding: shape.target,
            },
        ));
    }
    let limit = profile.caps.collection_roots.min(S1A_ROOT_SLOTS);
    let staged_total = u32::try_from(roots.len())
        .unwrap_or(u32::MAX)
        .saturating_add(1);
    if staged_total > limit {
        return Err(cap_error(
            unit,
            "collection_roots",
            staged_total,
            limit,
            shape.consumer_span,
        ));
    }
    if host.bindings.get(shape.weak).map(|binding| binding.kind)
        != Some(BindingKindPlan::TableLocal)
    {
        return Err(unsupported(
            unit,
            Phase::Plan,
            shape.weak_name_span,
            "pending-table owner is not a table local",
        ));
    }
    if host.bindings.get(shape.target).map(|binding| binding.kind)
        != Some(BindingKindPlan::TableLocal)
    {
        return Err(unsupported(
            unit,
            Phase::Plan,
            shape.consumer_span,
            "pending-table target is not a fresh table local",
        ));
    }

    // Four source call sites: the private read, the child collection, the
    // consumer and the independent second collection.
    for span in [
        shape.read_span,
        shape.child_collect_span,
        shape.consumer_span,
        shape.source_collect_span,
    ] {
        host.budget.add_call_site(profile.caps, span, unit)?;
    }

    let read_target = read_target(unit, shape.read_span, Phase::Plan)?;
    let read_call = host.push_call(shape.read_span, HostOrigin::PendingTableRead, read_target)?;

    let child_collect_site = u32::try_from(host.sites.len()).unwrap_or(u32::MAX);
    let child_collect_call = push_collect_site(
        &mut host,
        catalog,
        profile,
        unit,
        shape.child_collect_span,
        shape.child_collect_callee_span,
        shape.child_collect_span,
        shape.child_collect_arg_span,
        roots.clone(),
    )?;

    let consumer_position = diagnostic_position(unit, shape.consumer_callee_span);
    let consumer_target = resolve_target(
        catalog,
        profile,
        "lua_internal::set_metatable",
        shape.consumer_callee_span,
        consumer_position,
    )?;
    let consumer_call = host.push_call(
        shape.consumer_span,
        HostOrigin::PendingTableConsume,
        consumer_target,
    )?;

    let source_collect_site = u32::try_from(host.sites.len()).unwrap_or(u32::MAX);
    let source_collect_call = push_collect_site(
        &mut host,
        catalog,
        profile,
        unit,
        shape.source_collect_span,
        shape.source_collect_callee_span,
        shape.source_collect_span,
        shape.source_collect_arg_span,
        roots.clone(),
    )?;

    for span in [
        shape.declaration,
        shape.read_span,
        shape.child_call_expr_span,
        shape.consumer_span,
        shape.source_collect_span,
        shape.return_span,
        shape.child_collect_span,
    ] {
        host.add_instruction(span)?;
    }
    for span in [
        shape.read_span,
        shape.child_call_expr_span,
        shape.child_collect_span,
        shape.child_collect_span,
    ] {
        host.budget.add_local(profile.caps, span, unit)?;
    }
    let finish = host.compiler_call(CompilerOp::ReturnScalar, shape.return_span)?;

    let plan = PendingTableArgument {
        lexical: shape.lexical,
        declaration: shape.declaration,
        name_span: shape.name_span,
        child_call_span: shape.child_call_span,
        child_call_expr_span: shape.child_call_expr_span,
        read_call,
        read_span: shape.read_span,
        rawget_callee_span: shape.rawget_callee_span,
        key_span: shape.key_span,
        weak: shape.weak,
        target: shape.target,
        child_collect_site,
        child_collect_call,
        child_collect_span: shape.child_collect_span,
        child_collect_callee_span: shape.child_collect_callee_span,
        child_collect_arg_span: shape.child_collect_arg_span,
        child_nil_span: shape.child_nil_span,
        consumer_call,
        consumer_span: shape.consumer_span,
        consumer_callee_span: shape.consumer_callee_span,
        source_collect_site,
        source_collect_call,
        source_collect_span: shape.source_collect_span,
        source_collect_callee_span: shape.source_collect_callee_span,
        source_collect_arg_span: shape.source_collect_arg_span,
        roots,
        staged_root: true,
        read_after_child: false,
        value: shape.value,
        value_span: shape.value_span,
        finish,
        finish_span: shape.return_span,
    };
    let draft = host.into_draft(prefix);
    Ok((draft, CallablePlan::PendingTableArgument(plan)))
}

fn push_collect_site(
    host: &mut Planner<'_, '_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    unit: &Unit<'_>,
    site_span: Span,
    callee_span: Span,
    call_span: Span,
    arg_span: Span,
    roots: Vec<BindingId>,
) -> Result<HostCallId, PlanError> {
    let site = u32::try_from(host.sites.len()).unwrap_or(u32::MAX);
    let position = diagnostic_position(unit, callee_span);
    let target = resolve_target(
        catalog,
        profile,
        "lua_internal::collect",
        callee_span,
        position,
    )?;
    let call = host.push_call(call_span, HostOrigin::Source(site), target)?;
    host.sites.push(SitePlan {
        id: site,
        span: site_span,
        callee_span,
        line: position.line,
        column: position.column,
        origin: SiteOrigin::CallStatement,
        call,
        callee: ExprPlan::GlobalName {
            span: callee_span,
            name: "collectgarbage".to_string(),
        },
        args: vec![ExprPlan::String {
            span: arg_span,
            value: "collect".to_string(),
        }],
        decision: SiteDecision::Admit(BuiltinOp::CollectGarbageCollect),
        roots,
    });
    Ok(call)
}

fn validate(
    unit: &Unit<'_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    mut draft: PlanDraft<'_>,
    callable: CallablePlan,
) -> Result<PlannedUnit, PlanError> {
    let CallablePlan::PendingTableArgument(plan) = &callable else {
        unreachable!("this seal only builds one callable kind")
    };
    validate_bindings(unit, &draft, BindingCoverage::Prefix)?;
    let declaration_index = unit.chunk().body.stmts.iter().position(
        |stmt| matches!(stmt, Stmt::LocalFunction { span, .. } if *span == plan.declaration),
    );
    let Some(declaration_index) = declaration_index else {
        return Err(error(
            unit,
            Phase::Validate,
            plan.declaration,
            PlanErrorKind::UnsupportedStatement {
                shape: "pending-table child declaration",
            },
        ));
    };
    zero_arg_collect::validate_prefix_shape(
        unit,
        &unit.chunk().body.stmts[..declaration_index],
        Phase::Validate,
    )?;
    validate_ignored_slot_declaration(unit, &draft.chunk, Phase::Validate)?;

    let resolved = &unit.resolution().bindings;
    let expected_bindings = u32::try_from(resolved.len()).unwrap_or(u32::MAX);
    if draft.budget.bindings != expected_bindings {
        return Err(error(
            unit,
            Phase::Validate,
            draft.chunk.span,
            PlanErrorKind::BudgetMismatch {
                counter: "bindings",
                planned: draft.budget.bindings,
                actual: expected_bindings,
            },
        ));
    }
    if !matches!(
        resolved.get(plan.lexical),
        Some(binding)
            if binding.span == plan.name_span
                && binding.function_id == 0
                && binding.kind == BindingKind::Function
                && !binding.const_binding
    ) {
        return Err(error(
            unit,
            Phase::Validate,
            plan.declaration,
            PlanErrorKind::ForeignBinding {
                binding: plan.lexical,
            },
        ));
    }

    let shape = parse(unit, profile, Phase::Validate)?;
    compare_shape(unit, profile, plan, &shape)?;

    let live = zero_arg_collect::live_table_roots(unit, &draft.bindings, plan.consumer_span.start)
        .map_err(|mut error| {
            error.phase = Phase::Validate;
            error
        })?;
    if live != plan.roots {
        let kind = plan.roots.iter().find(|root| !live.contains(root)).map_or(
            PlanErrorKind::WrongRoots {
                site: plan.child_collect_site,
            },
            |binding| PlanErrorKind::RootNotLive {
                site: plan.child_collect_site,
                binding: *binding,
            },
        );
        return Err(error(unit, Phase::Validate, plan.consumer_span, kind));
    }
    if !live.contains(&plan.weak) || live.contains(&plan.target) {
        return Err(error(
            unit,
            Phase::Validate,
            plan.consumer_span,
            PlanErrorKind::WrongRoots {
                site: plan.child_collect_site,
            },
        ));
    }
    let limit = draft.caps.collection_roots.min(S1A_ROOT_SLOTS);
    let staged_total = u32::try_from(plan.roots.len())
        .unwrap_or(u32::MAX)
        .saturating_add(u32::from(plan.staged_root));
    if staged_total > limit {
        return Err(cap_error(
            unit,
            "collection_roots",
            staged_total,
            limit,
            plan.consumer_span,
        ));
    }

    let refs = [
        ExprPlan::Call {
            span: plan.child_collect_span,
            site: plan.child_collect_site,
        },
        ExprPlan::Call {
            span: plan.source_collect_span,
            site: plan.source_collect_site,
        },
    ];
    validate_site_references(unit, &draft, &refs)?;
    validate_sites_and_calls(unit, catalog, profile, &draft, Some(&callable))?;
    let private_catalog = super::super::host_owner::pending_table_catalog().map_err(|_| {
        error(
            unit,
            Phase::Validate,
            plan.read_span,
            PlanErrorKind::MissingCatalogEntry {
                name: PENDING_READ_HOST.to_string(),
            },
        )
    })?;
    let private = [(PENDING_READ_HOST, private_catalog.as_ref(), read_spec())];
    validate_imports_with(unit, catalog, profile, &draft, &private)?;

    let mut ast_shape = Vec::new();
    for stmt in &unit.chunk().body.stmts[..declaration_index] {
        ast_block_shape(
            &ast::Block {
                span: unit.chunk().body.span,
                stmts: vec![stmt.clone()],
            },
            &mut ast_shape,
        );
    }
    let mut plan_shape = Vec::new();
    plan_block_shape(&draft.chunk, &draft, &mut plan_shape)?;
    validate_shape(unit, &ast_shape, &plan_shape)?;

    draft.budget.locals = draft.budget.locals.saturating_add(1);
    check_caps(unit, &draft)?;
    draft.budget.locals = draft.budget.locals.saturating_sub(1);

    Ok(PlannedUnit {
        #[cfg(test)]
        profile_id: draft.profile_id,
        #[cfg(test)]
        caps: draft.caps,
        chunk: draft.chunk,
        #[cfg(test)]
        bindings: draft.bindings,
        sites: draft.sites,
        calls: draft.calls,
        budget: draft.budget,
        positions: draft.positions,
        callable: Some(callable),
        _seal: Seal,
    })
}

fn compare_shape(
    unit: &Unit<'_>,
    _profile: &Profile,
    plan: &PendingTableArgument,
    shape: &Shape,
) -> Result<(), PlanError> {
    let mismatches = [
        (shape.declaration, plan.declaration, "declaration"),
        (shape.name_span, plan.name_span, "name"),
        (shape.child_call_span, plan.child_call_span, "child callee"),
        (
            shape.child_call_expr_span,
            plan.child_call_expr_span,
            "child call",
        ),
        (
            shape.child_collect_span,
            plan.child_collect_span,
            "child collect",
        ),
        (
            shape.child_collect_callee_span,
            plan.child_collect_callee_span,
            "child collect callee",
        ),
        (
            shape.child_collect_arg_span,
            plan.child_collect_arg_span,
            "child collect arg",
        ),
        (shape.child_nil_span, plan.child_nil_span, "child nil"),
        (shape.read_span, plan.read_span, "staged read"),
        (
            shape.rawget_callee_span,
            plan.rawget_callee_span,
            "staged callee",
        ),
        (shape.key_span, plan.key_span, "staged key"),
        (shape.consumer_span, plan.consumer_span, "consumer"),
        (
            shape.consumer_callee_span,
            plan.consumer_callee_span,
            "consumer callee",
        ),
        (
            shape.source_collect_span,
            plan.source_collect_span,
            "second collect",
        ),
        (
            shape.source_collect_callee_span,
            plan.source_collect_callee_span,
            "second collect callee",
        ),
        (
            shape.source_collect_arg_span,
            plan.source_collect_arg_span,
            "second collect arg",
        ),
        (shape.value_span, plan.value_span, "value"),
        (shape.return_span, plan.finish_span, "return"),
    ];
    for (ast, planned, what) in mismatches {
        if ast != planned {
            return Err(error(
                unit,
                Phase::Validate,
                ast,
                PlanErrorKind::ShapeMismatch {
                    ast_shape: format!("re-read {what} {ast:?}"),
                    plan_shape: format!("planned {what} {planned:?}"),
                },
            ));
        }
    }
    if shape.lexical != plan.lexical || shape.weak != plan.weak || shape.target != plan.target {
        return Err(error(
            unit,
            Phase::Validate,
            shape.consumer_span,
            PlanErrorKind::ForeignBinding {
                binding: plan.lexical,
            },
        ));
    }
    if shape.mode == shape.target || shape.mode == shape.weak {
        return Err(unsupported(
            unit,
            Phase::Validate,
            shape.consumer_span,
            "pending-table mode aliases the packet",
        ));
    }
    if shape.value.to_bits() != plan.value.to_bits() {
        return Err(error(
            unit,
            Phase::Validate,
            shape.value_span,
            PlanErrorKind::ShapeMismatch {
                ast_shape: "finite decimal terminal return".into(),
                plan_shape: format!("planned payload bits {:#x}", plan.value.to_bits()),
            },
        ));
    }
    Ok(())
}

impl PendingTableArgument {
    /// Re-derive every record and mark both collection sites plus the private
    /// read, consumer and terminal calls in exact call-record order.
    pub(super) fn validate_calls(
        &self,
        unit: &Unit<'_>,
        draft: &PlanDraft<'_>,
        next: &mut usize,
        profile: &Profile,
    ) -> Result<(), PlanError> {
        let matches: Vec<_> = unit
            .resolution()
            .uses
            .iter()
            .filter(|site| site.binding == Some(self.lexical))
            .collect();
        if !matches!(matches.as_slice(), [site] if site.function_id == 0) {
            return Err(error(
                unit,
                Phase::Validate,
                self.declaration,
                PlanErrorKind::UnsupportedCall {
                    shape: "one consumer argument call to the declared lexical function",
                },
            ));
        }
        let shape = parse(unit, profile, Phase::Validate)?;
        compare_shape(unit, profile, self, &shape)?;

        self.validate_site(
            unit,
            draft,
            BuiltinOp::CollectGarbageCollect,
            self.child_collect_site,
            self.child_collect_call,
            self.child_collect_span,
            self.child_collect_callee_span,
            self.child_collect_arg_span,
            &self.roots,
        )?;
        self.validate_site(
            unit,
            draft,
            BuiltinOp::CollectGarbageCollect,
            self.source_collect_site,
            self.source_collect_call,
            self.source_collect_span,
            self.source_collect_callee_span,
            self.source_collect_arg_span,
            &self.roots,
        )?;

        mark_call(
            unit,
            draft,
            next,
            self.read_call,
            HostOrigin::PendingTableRead,
            self.read_span,
        )?;
        mark_source_call(
            unit,
            draft,
            next,
            self.child_collect_site,
            self.child_collect_span,
            SiteOrigin::CallStatement,
        )?;
        mark_call(
            unit,
            draft,
            next,
            self.consumer_call,
            HostOrigin::PendingTableConsume,
            self.consumer_span,
        )?;
        mark_source_call(
            unit,
            draft,
            next,
            self.source_collect_site,
            self.source_collect_span,
            SiteOrigin::CallStatement,
        )?;
        mark_call(
            unit,
            draft,
            next,
            self.finish,
            HostOrigin::Compiler(CompilerOp::ReturnScalar),
            self.finish_span,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn validate_site(
        &self,
        unit: &Unit<'_>,
        draft: &PlanDraft<'_>,
        op: BuiltinOp,
        site_id: SiteId,
        call_id: HostCallId,
        span: Span,
        callee_span: Span,
        arg_span: Span,
        roots: &[BindingId],
    ) -> Result<(), PlanError> {
        let site = draft
            .sites
            .get(site_id as usize)
            .filter(|site| site.id == site_id)
            .ok_or_else(|| {
                error(
                    unit,
                    Phase::Validate,
                    span,
                    PlanErrorKind::OutOfRangeReference {
                        what: "site",
                        value: u64::from(site_id),
                        len: draft.sites.len() as u32,
                    },
                )
            })?;
        if site.decision != SiteDecision::Admit(op)
            || site.origin != SiteOrigin::CallStatement
            || site.span != span
            || site.callee_span != callee_span
            || site.call != call_id
            || site.roots != roots
        {
            return Err(error(
                unit,
                Phase::Validate,
                span,
                PlanErrorKind::CallOwnerMismatch { call: call_id },
            ));
        }
        if site.callee
            != (ExprPlan::GlobalName {
                span: callee_span,
                name: "collectgarbage".to_string(),
            })
            || site.args.as_slice()
                != [ExprPlan::String {
                    span: arg_span,
                    value: "collect".to_string(),
                }]
        {
            return Err(error(
                unit,
                Phase::Validate,
                span,
                PlanErrorKind::ShapeMismatch {
                    ast_shape: "collectgarbage('collect') callee and argument".into(),
                    plan_shape: format!("{:?}", site.decision),
                },
            ));
        }
        Ok(())
    }
}

/// The single exact private read schema. This is an independent catalog entry;
/// no profile `CompilerOp` or old catalog identity changes.
pub(super) fn read_spec() -> HostTargetSpec {
    HostTargetSpec {
        name: PENDING_READ_HOST,
        params: vec![
            ("owner", HostTypeSchema::Unknown),
            ("key", HostTypeSchema::Float),
        ],
        return_type: HostTypeSchema::Unknown,
    }
}

pub(super) fn read_target(
    unit: &Unit<'_>,
    span: Span,
    phase: Phase,
) -> Result<HostTarget, PlanError> {
    let catalog = super::super::host_owner::pending_table_catalog().map_err(|_| {
        error(
            unit,
            phase,
            span,
            PlanErrorKind::MissingCatalogEntry {
                name: PENDING_READ_HOST.to_string(),
            },
        )
    })?;
    super::resolve_exact_target(unit, &read_spec(), &catalog, span, phase)
}

#[cfg(test)]
pub(crate) fn seal_without_staged_root<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    let mut sealed = seal(unit, catalog, profile)?;
    match sealed.callable.as_mut() {
        Some(CallablePlan::PendingTableArgument(plan)) => plan.staged_root = false,
        _ => unreachable!("this seal only builds one callable kind"),
    }
    Ok(sealed)
}

/// Test-only reverse control: child first, then the read. The same graph then
/// shows the reader its nil branch after a real collection.
#[cfg(test)]
pub(crate) fn seal_reverse_order<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    let mut sealed = seal_without_staged_root(unit, catalog, profile)?;
    match sealed.callable.as_mut() {
        Some(CallablePlan::PendingTableArgument(plan)) => plan.read_after_child = true,
        _ => unreachable!("this seal only builds one callable kind"),
    }
    Ok(sealed)
}

/// Test-only draft mutation: relabel the child collect decision while the
/// source still spells `collectgarbage('collect')`. The re-read must refuse.
#[cfg(test)]
pub(crate) fn seal_with_forged_site_operation<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    let (mut draft, callable) = build(unit, catalog, profile)?;
    let site = match &callable {
        CallablePlan::PendingTableArgument(plan) => plan.child_collect_site,
        _ => unreachable!("this seal only builds one callable kind"),
    };
    draft.sites[site as usize].decision = SiteDecision::Admit(BuiltinOp::CollectGarbageCount);
    validate(unit, catalog, profile, draft, callable)
}

/// Test-only draft mutation: keep every shape and ledger gate but replace a
/// needed live root with the expired staged target. Validate must re-derive the
/// live packet and refuse.
#[cfg(test)]
pub(crate) fn seal_with_stale_root<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    let (mut draft, mut callable) = build(unit, catalog, profile)?;
    let CallablePlan::PendingTableArgument(plan) = &callable else {
        unreachable!("this seal only builds one callable kind")
    };
    let site = plan.child_collect_site as usize;
    let needed = draft.sites[site]
        .roots
        .len()
        .checked_sub(1)
        .expect("the fixture has at least one caller root");
    let stale = plan.target;
    assert_ne!(
        draft.sites[site].roots[needed], stale,
        "the stale binding must replace a live root"
    );
    draft.sites[site].roots[needed] = stale;
    if let CallablePlan::PendingTableArgument(plan) = &mut callable {
        plan.roots = draft.sites[site].roots.clone();
    }
    validate(unit, catalog, profile, draft, callable)
}

/// Test-only draft mutation: point the private read at the terminal call. The
/// seal must bind the read call to its re-derived span and refuse.
#[cfg(test)]
pub(crate) fn seal_with_swapped_read_call<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    let (draft, mut callable) = build(unit, catalog, profile)?;
    if let CallablePlan::PendingTableArgument(plan) = &mut callable {
        plan.read_call = plan.finish;
    } else {
        unreachable!("this seal only builds one callable kind")
    }
    validate(unit, catalog, profile, draft, callable)
}
