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
    /// The weak-value mode table installed by the one proven prefix install.
    pub mode: BindingId,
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
    /// Ordered prefix evidence: the single key-one write, the single earlier
    /// `__mode = 'v'` write and the single metatable install. Declarations are
    /// recorded by binding identity, and only the key-one write, the mode write
    /// and the install carry an order stamp; a distinct weak write (a string,
    /// boolean or named-field key, or a numeric literal that is not `1.0`) is a
    /// permitted receiver but leaves no per-write timestamp. Validate re-derives
    /// the three stamped spans and checks them against the drafted prefix's real
    /// key, value, bindings and call records.
    pub weak_decl_span: Span,
    pub target_decl_span: Span,
    pub weak_write_span: Span,
    pub mode_write_span: Span,
    pub install_span: Span,
    pub install_callee_span: Span,
    pub weak_write_order: u32,
    pub mode_write_order: u32,
    pub install_order: u32,
    /// The drafted `setmetatable(weak, mode)` site and its call record.
    pub install_site: SiteId,
    pub install_call: HostCallId,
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
    weak_decl_span: Span,
    target_decl_span: Span,
    weak_write_span: Span,
    mode_write_span: Span,
    install_span: Span,
    install_callee_span: Span,
    weak_write_order: u32,
    mode_write_order: u32,
    install_order: u32,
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

    // The sealed suffix is anchored to one exact payload. Every spelling whose
    // value bits equal `41.0` (`41`, `41.0`, `41e0`) is accepted; any other
    // literal is refused here, before either phase can seal or emit it, and the
    // refusal span is the payload literal itself.
    if value.to_bits() != 41.0f64.to_bits() {
        return Err(error(
            unit,
            phase,
            value_span,
            PlanErrorKind::UnsupportedStatement {
                shape: "pending-table terminal return is not 41.0",
            },
        ));
    }

    let proof = prove_prefix(unit, &stmts[..declaration_index], span.start, weak, phase)?;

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
        weak_decl_span: proof.weak_decl_span,
        target_decl_span: proof.target_decl_span,
        weak_write_span: proof.weak_write_span,
        mode_write_span: proof.mode_write_span,
        install_span: proof.install_span,
        install_callee_span: proof.install_callee_span,
        weak_write_order: proof.weak_write_order,
        mode_write_order: proof.mode_write_order,
        install_order: proof.install_order,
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

/// Ordered, binding-identity-keyed evidence for the private read. Every offset
/// is re-derived by both phases from the same prefix walk; the spans and the
/// three order stamps are what Validate compares against the emitted prefix.
struct PrefixProof {
    mode: BindingId,
    target: BindingId,
    weak_decl_span: Span,
    target_decl_span: Span,
    weak_write_span: Span,
    mode_write_span: Span,
    install_span: Span,
    install_callee_span: Span,
    weak_write_order: u32,
    mode_write_order: u32,
    install_order: u32,
}

/// A prefix declaration whose initializer is (or is not) a plain table
/// constructor. A constructor with exactly `__mode = 'v'` is the only nonempty
/// form that carries a provable key; every other field is recorded so the walk
/// can conservatively refuse it if the binding later becomes the weak owner,
/// its mode table or the issued target.
struct DeclFacts {
    span: Span,
    empty_table: bool,
    unproven_constructor: bool,
}

struct InstallFacts {
    span: Span,
    callee_span: Span,
    weak_arg_span: Span,
    mode_arg_span: Span,
    mode: BindingId,
    order: u32,
}

enum KeyClass {
    One,
    Distinct,
    Unknown,
}

/// The one numeric-key rule shared by the AST proof and the drafted prefix: a
/// literal aliases the observed numeric slot only when its value is
/// bit-identical to `1.0`. Every other numeric literal (`2`, `1.5`, `1e-1`) is
/// a distinct key, so it neither proves nor consumes the key-one write.
fn classify_numeric_key(value: f64) -> KeyClass {
    if value.to_bits() == 1.0f64.to_bits() {
        KeyClass::One
    } else {
        KeyClass::Distinct
    }
}

fn classify_key(key: &Expr) -> KeyClass {
    match key {
        Expr::Number {
            raw,
            kind: ast::NumberKind::Integer | ast::NumberKind::Float,
            ..
        } => match raw.parse::<f64>() {
            Ok(value) => classify_numeric_key(value),
            Err(_) => KeyClass::Unknown,
        },
        Expr::Number { .. } => KeyClass::Unknown,
        Expr::String { .. } | Expr::Bool { .. } => KeyClass::Distinct,
        _ => KeyClass::Unknown,
    }
}

/// The drafted-prefix mirror of [`classify_key`]: a numeric literal goes through
/// the same bit-identity rule, a proven string or boolean literal is a distinct
/// key, and every non-literal key (a computed index, a constructor item, an
/// alias) stays conservatively unknown so it is still refused.
fn classify_draft_key(key: &ExprPlan) -> KeyClass {
    match key {
        ExprPlan::Number { value, .. } => classify_numeric_key(*value),
        ExprPlan::String { .. } | ExprPlan::Bool { .. } => KeyClass::Distinct,
        _ => KeyClass::Unknown,
    }
}

/// Prove the staged read from the prefix itself. The walk is ordered: it
/// records the declaration of each fresh table, the literal writes to the weak
/// owner, the `__mode` writes and the metatable installs with one increasing
/// stamp. The final proof requires one install whose mode table has exactly one
/// earlier `__mode = 'v'` write, and a single key-one write whose value is a
/// fresh expired table. Every other use of the three tracked bindings is
/// refused, so aliases, computed keys, constructor items, extra calls and
/// later mode writes cannot be mistaken for the proven graph.
fn prove_prefix(
    unit: &Unit<'_>,
    stmts: &[Stmt],
    declaration_start: u32,
    weak: BindingId,
    phase: Phase,
) -> Result<PrefixProof, PlanError> {
    let mut walk = PrefixWalk {
        unit,
        phase,
        order: 0,
        weak,
        decls: Vec::new(),
        receivers: Vec::new(),
        mode_writes: Vec::new(),
        mode_receivers: Vec::new(),
        installs: Vec::new(),
        weak_writes: Vec::new(),
        weak_value_span: None,
        weak_reassigned: None,
    };
    walk.stmts(stmts)?;

    let Some((_, weak_decl)) = walk.decls.iter().find(|(binding, _)| *binding == weak) else {
        return Err(unsupported(
            unit,
            phase,
            unit.resolution()
                .bindings
                .get(weak)
                .map_or(Span::new(0, 0), |binding| binding.span),
            "pending-table owner is not a prefix declaration",
        ));
    };
    let weak_decl_span = weak_decl.span;
    if !weak_decl.empty_table {
        let shape = if weak_decl.unproven_constructor {
            "pending-table owner constructor has unproven keys"
        } else {
            "pending-table owner is not a fresh table"
        };
        return Err(unsupported(unit, phase, weak_decl.span, shape));
    }
    if let Some(span) = walk.weak_reassigned {
        return Err(unsupported(
            unit,
            phase,
            span,
            "pending-table owner is rebound",
        ));
    }
    let weak_write = match walk.weak_writes.as_slice() {
        [] => {
            return Err(unsupported(
                unit,
                phase,
                weak_decl_span,
                "pending-table read has no issued table write",
            ));
        }
        [(span, target, order)] => (*span, *target, *order),
        [_, (span, ..)] => {
            return Err(unsupported(
                unit,
                phase,
                *span,
                "pending-table key is written more than once",
            ));
        }
        [.., (span, ..)] => {
            return Err(unsupported(
                unit,
                phase,
                *span,
                "pending-table key is written more than once",
            ));
        }
    };
    let (weak_write_span, target, weak_write_order) = weak_write;

    let install = match walk.installs.as_slice() {
        [] => {
            return Err(unsupported(
                unit,
                phase,
                weak_write_span,
                "pending-table owner is not a weak-value table",
            ));
        }
        [one] => one,
        [_, second] => {
            return Err(unsupported(
                unit,
                phase,
                second.span,
                "pending-table owner metatable is installed more than once",
            ));
        }
        [.., second] => {
            return Err(unsupported(
                unit,
                phase,
                second.span,
                "pending-table owner metatable is installed more than once",
            ));
        }
    };
    let mode = install.mode;
    let Some((target_decl_span, target_decl)) = walk
        .decls
        .iter()
        .find(|(binding, _)| *binding == target)
        .map(|(_, facts)| (facts.span, facts))
    else {
        return Err(unsupported(
            unit,
            phase,
            weak_write_span,
            "pending-table target is not a prefix declaration",
        ));
    };
    if !target_decl.empty_table {
        let shape = if target_decl.unproven_constructor {
            "pending-table target constructor has unproven keys"
        } else {
            "pending-table target is not a fresh table local"
        };
        return Err(unsupported(unit, phase, target_decl.span, shape));
    }
    if target == weak || target == mode {
        return Err(unsupported(
            unit,
            phase,
            weak_write_span,
            "pending-table target aliases the live packet",
        ));
    }
    if !walk
        .decls
        .iter()
        .any(|(binding, facts)| *binding == mode && !facts.unproven_constructor)
    {
        return Err(unsupported(
            unit,
            phase,
            install.callee_span,
            "pending-table mode is not a prefix table",
        ));
    }
    let mode_writes: Vec<_> = walk
        .mode_writes
        .iter()
        .filter(|(binding, ..)| *binding == mode)
        .collect();
    let Some(first) = mode_writes.first() else {
        return Err(unsupported(
            unit,
            phase,
            install.callee_span,
            "pending-table owner is not a weak-value table",
        ));
    };
    if !first.3 {
        return Err(unsupported(
            unit,
            phase,
            first.1,
            "pending-table owner is not a weak-value table",
        ));
    }
    if mode_writes.len() != 1 {
        return Err(unsupported(
            unit,
            phase,
            mode_writes[1].1,
            "pending-table mode is written more than once",
        ));
    }
    if first.2 >= install.order {
        return Err(unsupported(
            unit,
            phase,
            first.1,
            "pending-table mode is written after the metatable install",
        ));
    }

    // Only the exact uses that the ordered proof consumed may appear in the
    // prefix. This covers constructor items, assignments, compound writes,
    // call arguments, aliases and any other expression shape in one place.
    let allowed_weak: Vec<Span> = walk
        .receivers
        .iter()
        .filter(|(binding, _, _)| *binding == weak)
        .map(|(_, _, span)| *span)
        .chain(std::iter::once(install.weak_arg_span))
        .collect();
    let allowed_mode: Vec<Span> = walk
        .mode_receivers
        .iter()
        .filter(|(binding, _)| *binding == mode)
        .map(|(_, span)| *span)
        .chain(std::iter::once(install.mode_arg_span))
        .collect();
    let allowed_target: Vec<Span> = walk
        .receivers
        .iter()
        .filter(|(binding, field, _)| *binding == target && *field)
        .map(|(_, _, span)| *span)
        .chain(std::iter::once(
            walk.weak_value_span.unwrap_or(weak_write_span),
        ))
        .collect();
    for site in &unit.resolution().uses {
        if site.span.start >= declaration_start {
            continue;
        }
        let Some(binding) = site.binding else {
            continue;
        };
        let (allowed, shape) = if binding == weak {
            (
                &allowed_weak,
                "pending-table owner is used outside the proven prefix",
            )
        } else if binding == mode {
            (
                &allowed_mode,
                "pending-table mode is used outside the metatable install",
            )
        } else if binding == target {
            (
                &allowed_target,
                "pending-table target escapes the issued weak entry",
            )
        } else {
            continue;
        };
        if !allowed.contains(&site.span) {
            return Err(unsupported(unit, phase, site.span, shape));
        }
    }

    Ok(PrefixProof {
        mode,
        target,
        weak_decl_span,
        target_decl_span,
        weak_write_span,
        mode_write_span: first.1,
        install_span: install.span,
        install_callee_span: install.callee_span,
        weak_write_order,
        mode_write_order: first.2,
        install_order: install.order,
    })
}

struct PrefixWalk<'u> {
    unit: &'u Unit<'u>,
    phase: Phase,
    order: u32,
    weak: BindingId,
    /// Direct-table declarations, keyed by the binding they declare.
    decls: Vec<(BindingId, DeclFacts)>,
    /// `binding[index]`/`binding.field` receivers. The second flag records a
    /// field write, the only receiver form allowed to be the issued target.
    receivers: Vec<(BindingId, bool, Span)>,
    mode_writes: Vec<(BindingId, Span, u32, bool)>,
    mode_receivers: Vec<(BindingId, Span)>,
    installs: Vec<InstallFacts>,
    weak_writes: Vec<(Span, BindingId, u32)>,
    weak_value_span: Option<Span>,
    weak_reassigned: Option<Span>,
}

impl PrefixWalk<'_> {
    fn stmts(&mut self, stmts: &[Stmt]) -> Result<(), PlanError> {
        for stmt in stmts {
            self.stmt(stmt)?;
        }
        Ok(())
    }

    fn fail(&self, span: Span, shape: &'static str) -> PlanError {
        unsupported(self.unit, self.phase, span, shape)
    }

    fn binding_at(&self, span: Span) -> Option<BindingId> {
        self.unit.use_at(span).and_then(|site| site.binding)
    }

    fn decl_binding(&self, name: &ast::Name) -> Option<BindingId> {
        self.unit.resolution().bindings.iter().position(|binding| {
            binding.span == name.span
                && binding.name == name.bytes
                && binding.kind == BindingKind::Local
                && !binding.const_binding
        })
    }

    fn stmt(&mut self, stmt: &Stmt) -> Result<(), PlanError> {
        self.order = self.order.saturating_add(1);
        match stmt {
            Stmt::Do { body, .. } => self.stmts(&body.stmts)?,
            Stmt::Local { names, values, .. } => self.local(names, values)?,
            Stmt::Assign {
                targets, values, ..
            } => self.assign(targets, values)?,
            Stmt::Call { call, .. } => self.call(call)?,
            _ => {}
        }
        Ok(())
    }

    fn local(&mut self, names: &[ast::LocalName], values: &ast::ExprList) -> Result<(), PlanError> {
        if names.len() != 1 || values.exprs.len() != 1 {
            return Ok(());
        }
        let Some(binding) = self.decl_binding(&names[0].name) else {
            return Ok(());
        };
        let Some(Expr::Table { span, fields }) = values.exprs.first() else {
            self.decls.push((
                binding,
                DeclFacts {
                    span: names[0].name.span,
                    empty_table: false,
                    unproven_constructor: true,
                },
            ));
            return Ok(());
        };
        let mut facts = DeclFacts {
            span: *span,
            empty_table: fields.is_empty(),
            unproven_constructor: false,
        };
        if fields.len() != 1 {
            facts.unproven_constructor = !fields.is_empty();
        } else if let ast::Field::Name {
            span: field_span,
            name,
            value,
        } = &fields[0]
        {
            if name.bytes == b"__mode" {
                if let Expr::String { bytes, .. } = value {
                    let value_is_v = bytes.as_slice() == b"v";
                    self.mode_writes
                        .push((binding, *field_span, self.order, value_is_v));
                } else {
                    facts.unproven_constructor = true;
                }
            } else {
                facts.unproven_constructor = true;
            }
        } else {
            facts.unproven_constructor = true;
        }
        self.decls.push((binding, facts));
        Ok(())
    }

    fn call(&mut self, call: &Expr) -> Result<(), PlanError> {
        let Some((span, callee_span, name, args)) = zero_arg_collect::direct_call_parts(call)
        else {
            return Ok(());
        };
        if name.bytes != b"setmetatable"
            || !self
                .unit
                .use_at(callee_span)
                .is_some_and(|site| site.binding.is_none())
        {
            return Ok(());
        }
        let [
            Expr::Name { span: weak_arg, .. },
            Expr::Name { span: mode_arg, .. },
        ] = args
        else {
            return Ok(());
        };
        if self.binding_at(*weak_arg) != Some(self.weak) {
            return Ok(());
        }
        let Some(mode) = self.binding_at(*mode_arg) else {
            return Err(self.fail(*mode_arg, "pending-table mode is not a table local"));
        };
        self.installs.push(InstallFacts {
            span,
            callee_span,
            weak_arg_span: *weak_arg,
            mode_arg_span: *mode_arg,
            mode,
            order: self.order,
        });
        Ok(())
    }

    fn assign(
        &mut self,
        targets: &[AssignTarget],
        values: &ast::ExprList,
    ) -> Result<(), PlanError> {
        if let [AssignTarget::Name(name)] = targets {
            if self.binding_at(name.span) == Some(self.weak) {
                self.weak_reassigned = Some(name.span);
            }
            return Ok(());
        }
        let [target] = targets else {
            return Ok(());
        };
        match target {
            AssignTarget::Index { table, key, .. } => {
                let Expr::Name {
                    span: table_span, ..
                } = table.as_ref()
                else {
                    return Ok(());
                };
                let Some(binding) = self.binding_at(*table_span) else {
                    return Ok(());
                };
                self.receivers.push((binding, false, *table_span));
                if binding != self.weak {
                    return Ok(());
                }
                match classify_key(key) {
                    KeyClass::One => {}
                    KeyClass::Distinct => return Ok(()),
                    KeyClass::Unknown => {
                        return Err(
                            self.fail(key.span(), "pending-table write key is not a literal")
                        );
                    }
                }
                let [value] = values.exprs.as_slice() else {
                    return Err(self.fail(key.span(), "pending-table write value is a local table"));
                };
                let Expr::Name {
                    span: value_span, ..
                } = value
                else {
                    return Err(
                        self.fail(value.span(), "pending-table write value is a local table")
                    );
                };
                let Some(target_binding) = self.binding_at(*value_span) else {
                    return Err(
                        self.fail(*value_span, "pending-table write value is a local table")
                    );
                };
                self.weak_writes
                    .push((target.span(), target_binding, self.order));
                self.weak_value_span = Some(*value_span);
            }
            AssignTarget::Field { table, name, .. } => {
                let Expr::Name {
                    span: table_span, ..
                } = table.as_ref()
                else {
                    return Ok(());
                };
                let Some(binding) = self.binding_at(*table_span) else {
                    return Ok(());
                };
                self.receivers.push((binding, true, *table_span));
                if name.bytes != b"__mode" {
                    return Ok(());
                }
                let value_is_v = matches!(
                    values.exprs.as_slice(),
                    [Expr::String { bytes, .. }] if bytes.as_slice() == b"v"
                );
                self.mode_receivers.push((binding, *table_span));
                self.mode_writes
                    .push((binding, target.span(), self.order, value_is_v));
            }
            AssignTarget::Name(_) => {}
        }
        Ok(())
    }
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

    let install = host
        .sites
        .iter()
        .find(|site| {
            site.span == shape.install_span
                && site.callee_span == shape.install_callee_span
                && site.decision == SiteDecision::Admit(BuiltinOp::SetMetatable)
        })
        .ok_or_else(|| {
            error(
                unit,
                Phase::Plan,
                shape.install_callee_span,
                PlanErrorKind::UnsupportedCall {
                    shape: "prefixed setmetatable install",
                },
            )
        })?;
    let install_site = install.id;
    let install_call = install.call;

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
        mode: shape.mode,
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
        weak_decl_span: shape.weak_decl_span,
        target_decl_span: shape.target_decl_span,
        weak_write_span: shape.weak_write_span,
        mode_write_span: shape.mode_write_span,
        install_span: shape.install_span,
        install_callee_span: shape.install_callee_span,
        weak_write_order: shape.weak_write_order,
        mode_write_order: shape.mode_write_order,
        install_order: shape.install_order,
        install_site,
        install_call,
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
        .saturating_add(1);
    if staged_total > limit {
        return Err(cap_error(
            unit,
            "collection_roots",
            staged_total,
            limit,
            plan.consumer_span,
        ));
    }
    verify_prefix_emission(unit, &draft, plan)?;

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
        (
            shape.weak_decl_span,
            plan.weak_decl_span,
            "weak declaration",
        ),
        (
            shape.target_decl_span,
            plan.target_decl_span,
            "target declaration",
        ),
        (shape.weak_write_span, plan.weak_write_span, "key-one write"),
        (shape.mode_write_span, plan.mode_write_span, "mode write"),
        (shape.install_span, plan.install_span, "metatable install"),
        (
            shape.install_callee_span,
            plan.install_callee_span,
            "metatable install callee",
        ),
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
    if shape.lexical != plan.lexical
        || shape.weak != plan.weak
        || shape.mode != plan.mode
        || shape.target != plan.target
    {
        return Err(error(
            unit,
            Phase::Validate,
            shape.consumer_span,
            PlanErrorKind::ForeignBinding {
                binding: plan.lexical,
            },
        ));
    }
    if shape.weak_write_order != plan.weak_write_order
        || shape.mode_write_order != plan.mode_write_order
        || shape.install_order != plan.install_order
    {
        return Err(error(
            unit,
            Phase::Validate,
            shape.install_span,
            PlanErrorKind::ShapeMismatch {
                ast_shape: format!(
                    "write {} mode {} install {}",
                    shape.weak_write_order, shape.mode_write_order, shape.install_order
                ),
                plan_shape: format!(
                    "write {} mode {} install {}",
                    plan.weak_write_order, plan.mode_write_order, plan.install_order
                ),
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

/// Compare the drafted prefix against the AST proof by binding identity: the
/// one key-one write must name the proven weak owner and target, the `__mode`
/// write must name the proven mode table, the install site must pass exactly
/// those two locals, and both emitted root packets must be the proven lexical
/// set. Node-shape comparison alone cannot distinguish two drafts with equal
/// spans, so this check is what makes a same-span mutation refuse at Validate.
fn verify_prefix_emission(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    plan: &PendingTableArgument,
) -> Result<(), PlanError> {
    let mut writes = Vec::new();
    let mut field_writes = Vec::new();
    let mut rebind = None;
    let mut calls = Vec::new();
    collect_prefix_facts(
        &draft.chunk,
        plan.weak,
        &mut writes,
        &mut field_writes,
        &mut rebind,
        &mut calls,
    );

    let mismatch = |span: Span, shape: &str| {
        error(
            unit,
            Phase::Validate,
            span,
            PlanErrorKind::ShapeMismatch {
                ast_shape: "proven pending-table prefix".into(),
                plan_shape: shape.into(),
            },
        )
    };

    if let Some(span) = rebind {
        return Err(mismatch(
            span,
            "weak owner is rebound in the drafted prefix",
        ));
    }
    let mut key_one: Option<(Span, &ExprPlan)> = None;
    for (span, target, value) in &writes {
        match target {
            TargetPlan::Index { table, key, .. } => {
                if !matches!(table.as_ref(), ExprPlan::Local { binding, .. } if *binding == plan.weak)
                {
                    return Err(mismatch(
                        *span,
                        "drafted weak write does not name the proven owner",
                    ));
                }
                match classify_draft_key(key.as_ref()) {
                    KeyClass::One => {
                        if key_one.is_some() {
                            return Err(mismatch(
                                *span,
                                "drafted prefix writes the key-one entry more than once",
                            ));
                        }
                        key_one = Some((target.span(), value));
                    }
                    KeyClass::Distinct => {}
                    KeyClass::Unknown => {
                        return Err(mismatch(*span, "drafted weak write key is not a literal"));
                    }
                }
            }
            TargetPlan::Field { table, .. } => {
                // A named field can never name the numeric slot `1`, so it is a
                // distinct write; it must still point at the proven owner.
                if !matches!(table.as_ref(), ExprPlan::Local { binding, .. } if *binding == plan.weak)
                {
                    return Err(mismatch(
                        *span,
                        "drafted weak write does not name the proven owner",
                    ));
                }
            }
            TargetPlan::Name { .. } => {
                return Err(mismatch(*span, "drafted weak write is not a table write"));
            }
        }
    }
    let Some((write_span, write_value)) = key_one else {
        return Err(mismatch(
            plan.weak_write_span,
            "drafted prefix has no key-one weak write",
        ));
    };
    if write_span != plan.weak_write_span {
        return Err(mismatch(write_span, "drafted weak write span"));
    }
    if !matches!(write_value, ExprPlan::Local { binding, .. } if *binding == plan.target) {
        return Err(mismatch(
            write_span,
            "drafted weak write value is not the proven target binding",
        ));
    }

    let mode_write = field_writes
        .iter()
        .find(|(span, ..)| *span == plan.mode_write_span)
        .ok_or_else(|| mismatch(plan.mode_write_span, "drafted mode write is absent"))?;
    let TargetPlan::Field { table, name, .. } = mode_write.1 else {
        return Err(mismatch(
            mode_write.0,
            "drafted mode write is not a field write",
        ));
    };
    if name != "__mode"
        || !matches!(table.as_ref(), ExprPlan::Local { binding, .. } if *binding == plan.mode)
        || !matches!(mode_write.2, ExprPlan::String { value, .. } if value == "v")
    {
        return Err(mismatch(
            mode_write.0,
            "drafted mode write does not name the proven table and value",
        ));
    }

    let install_site = calls
        .iter()
        .find(|(span, ..)| *span == plan.install_span)
        .ok_or_else(|| mismatch(plan.install_span, "drafted install call is absent"))?;
    if install_site.1 != plan.install_site {
        return Err(error(
            unit,
            Phase::Validate,
            plan.install_span,
            PlanErrorKind::CallOwnerMismatch {
                call: plan.install_call,
            },
        ));
    }
    let site = draft
        .sites
        .get(plan.install_site as usize)
        .filter(|site| site.id == plan.install_site)
        .ok_or_else(|| {
            error(
                unit,
                Phase::Validate,
                plan.install_span,
                PlanErrorKind::OutOfRangeReference {
                    what: "site",
                    value: u64::from(plan.install_site),
                    len: draft.sites.len() as u32,
                },
            )
        })?;
    if site.decision != SiteDecision::Admit(BuiltinOp::SetMetatable)
        || site.span != plan.install_span
        || site.callee_span != plan.install_callee_span
        || site.call != plan.install_call
        || site.callee
            != (ExprPlan::GlobalName {
                span: plan.install_callee_span,
                name: "setmetatable".to_string(),
            })
        || !matches!(
            site.args.as_slice(),
            [ExprPlan::Local { binding: owner, .. }, ExprPlan::Local { binding: metatable, .. }]
                if *owner == plan.weak && *metatable == plan.mode
        )
    {
        return Err(error(
            unit,
            Phase::Validate,
            plan.install_span,
            PlanErrorKind::CallOwnerMismatch {
                call: plan.install_call,
            },
        ));
    }
    let call = draft
        .calls
        .get(plan.install_call as usize)
        .filter(|call| call.id == plan.install_call)
        .ok_or_else(|| {
            error(
                unit,
                Phase::Validate,
                plan.install_span,
                PlanErrorKind::OutOfRangeReference {
                    what: "call",
                    value: u64::from(plan.install_call),
                    len: draft.calls.len() as u32,
                },
            )
        })?;
    if call.span != plan.install_span || call.target.name != "lua_internal::set_metatable" {
        return Err(error(
            unit,
            Phase::Validate,
            plan.install_span,
            PlanErrorKind::CallOwnerMismatch {
                call: plan.install_call,
            },
        ));
    }
    if plan.install_call >= plan.read_call {
        return Err(mismatch(
            plan.install_span,
            "drafted install call does not precede the private read",
        ));
    }

    for site_id in [plan.child_collect_site, plan.source_collect_site] {
        let roots = draft
            .sites
            .get(site_id as usize)
            .filter(|site| site.id == site_id)
            .ok_or_else(|| {
                error(
                    unit,
                    Phase::Validate,
                    plan.install_span,
                    PlanErrorKind::OutOfRangeReference {
                        what: "site",
                        value: u64::from(site_id),
                        len: draft.sites.len() as u32,
                    },
                )
            })?;
        if roots.roots != plan.roots {
            return Err(error(
                unit,
                Phase::Validate,
                roots.span,
                PlanErrorKind::WrongRoots { site: site_id },
            ));
        }
    }
    Ok(())
}

fn collect_prefix_facts<'a>(
    block: &'a BlockPlan,
    weak: BindingId,
    writes: &mut Vec<(Span, &'a TargetPlan, &'a ExprPlan)>,
    field_writes: &mut Vec<(Span, &'a TargetPlan, &'a ExprPlan)>,
    rebind: &mut Option<Span>,
    calls: &mut Vec<(Span, SiteId)>,
) {
    for stmt in &block.stmts {
        match stmt {
            PlanStmt::Assign {
                span,
                target,
                value,
                ..
            } => {
                let receiver_is_weak = match target {
                    TargetPlan::Index { table, .. } | TargetPlan::Field { table, .. } => {
                        matches!(table.as_ref(), ExprPlan::Local { binding, .. } if *binding == weak)
                    }
                    TargetPlan::Name { .. } => false,
                };
                if receiver_is_weak {
                    writes.push((*span, target, value));
                }
                if matches!(target, TargetPlan::Field { name, .. } if name == "__mode") {
                    field_writes.push((target.span(), target, value));
                }
            }
            PlanStmt::SetLocal { span, target, .. } if matches!(target, TargetPlan::Name { binding, .. } if *binding == weak) =>
            {
                *rebind = Some(*span);
            }
            PlanStmt::Call {
                call: ExprPlan::Call { span, site },
                ..
            } => calls.push((*span, *site)),
            PlanStmt::Do { block, .. } => {
                collect_prefix_facts(block, weak, writes, field_writes, rebind, calls)
            }
            _ => {}
        }
    }
}

impl PendingTableArgument {
    /// Mark both collection sites plus the private read, consumer and terminal
    /// calls in exact call-record order. The owning `validate` call already
    /// re-derived and compared the whole AST shape once (its single `parse` +
    /// `compare_shape`); this routine replays only the recorded spans against
    /// the same draft, so the prefix is never parsed a second time.
    pub(super) fn validate_calls(
        &self,
        unit: &Unit<'_>,
        draft: &PlanDraft<'_>,
        next: &mut usize,
        _profile: &Profile,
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

/// Test-only draft mutation: keep every AST span and node shape but change the
/// numeric key of the drafted weak write to two. The AST proof and shape walk
/// still match, so only Validate's binding/value comparison can refuse it.
#[cfg(test)]
pub(crate) fn seal_with_wrong_staged_key<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    let (mut draft, callable) = build(unit, catalog, profile)?;
    let weak = match &callable {
        CallablePlan::PendingTableArgument(plan) => plan.weak,
        _ => unreachable!("this seal only builds one callable kind"),
    };
    retarget_prefix_key(&mut draft.chunk, weak);
    validate(unit, catalog, profile, draft, callable)
}

#[cfg(test)]
fn retarget_prefix_key(block: &mut BlockPlan, weak: BindingId) {
    for stmt in &mut block.stmts {
        match stmt {
            PlanStmt::Assign {
                target: TargetPlan::Index { table, key, .. },
                ..
            } if matches!(table.as_ref(), ExprPlan::Local { binding, .. } if *binding == weak) => {
                if let ExprPlan::Number { value, .. } = key.as_mut() {
                    *value = 2.0;
                }
            }
            PlanStmt::Do { block, .. } => retarget_prefix_key(block, weak),
            _ => {}
        }
    }
}

/// Test-only draft mutation: keep every AST span, node shape and binding name
/// class but point the drafted key-one value at the mode table instead of the
/// proven target. Node-shape comparison cannot see a binding identity change
/// at one span, so only Validate's drafted-prefix comparison can refuse it.
#[cfg(test)]
pub(crate) fn seal_with_swapped_staged_value<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    let (mut draft, callable) = build(unit, catalog, profile)?;
    let (weak, replacement) = match &callable {
        CallablePlan::PendingTableArgument(plan) => (plan.weak, plan.mode),
        _ => unreachable!("this seal only builds one callable kind"),
    };
    swap_prefix_value(&mut draft.chunk, weak, replacement);
    validate(unit, catalog, profile, draft, callable)
}

#[cfg(test)]
fn swap_prefix_value(block: &mut BlockPlan, weak: BindingId, replacement: BindingId) {
    for stmt in &mut block.stmts {
        match stmt {
            PlanStmt::Assign {
                target: TargetPlan::Index { table, .. },
                value: ExprPlan::Local { binding, .. },
                ..
            } if matches!(table.as_ref(), ExprPlan::Local { binding, .. } if *binding == weak) => {
                *binding = replacement;
            }
            PlanStmt::Do { block, .. } => swap_prefix_value(block, weak, replacement),
            _ => {}
        }
    }
}

/// Test-only draft mutation: keep every span and the install's site identity,
/// but change its first argument binding from the weak owner to the mode table.
/// Catalogs and shape still agree; only the semantic prefix comparison can see
/// that the emitted install does not pass the proven owner.
#[cfg(test)]
pub(crate) fn seal_with_swapped_install_owner<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    let (mut draft, callable) = build(unit, catalog, profile)?;
    let (site_id, mode) = match &callable {
        CallablePlan::PendingTableArgument(plan) => (plan.install_site, plan.mode),
        _ => unreachable!("this seal only builds one callable kind"),
    };
    if let Some(site) = draft.sites.get_mut(site_id as usize)
        && let [ExprPlan::Local { binding, .. }, _] = site.args.as_mut_slice()
    {
        *binding = mode;
    }
    validate(unit, catalog, profile, draft, callable)
}

/// Test-only draft mutation: keep every span and the install's site identity,
/// but change its second argument (the metatable) from the proven mode table to
/// the issued target local. The catalog, the site record and the node shape all
/// still agree, so only Validate's drafted-prefix comparison can bind the
/// emitted install back to the proven metatable and refuse it.
#[cfg(test)]
pub(crate) fn seal_with_swapped_install_mode<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    let (mut draft, callable) = build(unit, catalog, profile)?;
    let (site_id, replacement) = match &callable {
        CallablePlan::PendingTableArgument(plan) => (plan.install_site, plan.target),
        _ => unreachable!("this seal only builds one callable kind"),
    };
    if let Some(site) = draft.sites.get_mut(site_id as usize)
        && let [_, ExprPlan::Local { binding, .. }] = site.args.as_mut_slice()
    {
        *binding = replacement;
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
