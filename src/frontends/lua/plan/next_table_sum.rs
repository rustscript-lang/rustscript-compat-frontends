//! The `next`-driven generic-for sum over one literal entry of a fresh private
//! table.
//!
//! Lua 5.2 defines `for k, v in next, t` exactly as `for k, v in pairs(t)`
//! without the `__pairs` lookup: `next` is looked up in the visible
//! environment and receives the table and the previous key. A fresh,
//! non-escaping table whose only write is one literal numeric key holds
//! exactly one live entry, so the traversal visits that key once with the
//! stored value and then answers nil. The sealed chunk pins that whole five
//! statement schedule and lowers the certified loop to the ordinary numeric
//! read of the one live slot: no `next` host operation, no iterator triple and
//! no two-value step is introduced, and the emitter never touches a host
//! operation outside the profile's compiler operations.
//!
//! The shape is:
//!
//! ```lua
//! local t = {}
//! t[KEY] = VALUE
//! local total = INITIAL
//! for k, v in next, t do
//!   total = total + v
//! end
//! return total
//! ```
//!
//! Pinning discipline: [`derive`] re-derives every role from the resolver
//! identities and refuses any deviation — a different statement list, a
//! shadowed or `_ENV`-visible `next`, a second iterator expression, a table
//! constructor with fields, more than one write, a non-literal key or value,
//! a seed that is not a number literal or one unary minus of a number literal,
//! a non-exact integer, the wrong loop variables, a body that mentions the key
//! or rebinds the accumulator, a non-terminal return. [`Witness::validate`]
//! re-runs [`derive`] against the original bytes, compares every pinned field
//! and the static budget, and requires an empty ordinary plan.
use super::*;
use ast::{AssignTarget, BinOp, BinStep, Expr, Name, Span, Stmt, UnOp};

/// The largest numeric key this seal admits, shared with the other bounded
/// numeric-table routes.
const MAX_KEY: i32 = 32;
/// Any single exact-integer addition stays exact below this magnitude, so the
/// accumulator sum cannot round.
const EXACT_INTEGER: u64 = 1 << 53;
/// The chunk has exactly these four bindings and no other declaration.
const BINDINGS: usize = 4;

/// One sealed `next`-table sum. The pins are the exact statement spans, the
/// literal key, the literal stored value, the literal accumulator seed, the
/// four resolver roles in declaration order and the static budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    /// `[table declaration, table write, accumulator declaration, loop body
    /// assignment, terminal return]`.
    pub(in super::super) lines: [Span; 5],
    /// The literal index key as binary64 bits.
    pub(in super::super) key: u64,
    /// The literal stored value as binary64 bits.
    pub(in super::super) value: u64,
    /// The literal accumulator seed as binary64 bits, including a negated seed.
    pub(in super::super) initial: u64,
    /// `[table, accumulator, key variable, value variable]`.
    roles: [BindingId; BINDINGS],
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

fn var(unit: &Unit<'_>, expr: &Expr, role: BindingId) -> bool {
    matches!(expr, Expr::Name { .. })
        && unit
            .use_at(expr.span())
            .is_some_and(|use_| use_.binding == Some(role))
}

/// One `local NAME = EXPR` statement, returning the declared name, its
/// initializer and its resolver identity. A constant local is refused: the
/// seal only owns ordinary mutable declarations.
fn local<'a>(unit: &Unit<'_>, stmt: &'a Stmt) -> Option<(&'a Name, &'a Expr, BindingId)> {
    let Stmt::Local { names, values, .. } = stmt else {
        return None;
    };
    let ([name], [value]) = (names.as_slice(), values.exprs.as_slice()) else {
        return None;
    };
    if name.const_binding {
        return None;
    }
    Some((
        &name.name,
        value,
        binding(unit, &name.name, resolve::BindingKind::Local)?,
    ))
}

/// A plain decimal numeral that is an exact integer in `0..=2^53`, returned
/// as binary64 bits. A leading minus is a separate unary node, so this
/// function accepts only `Expr::Number`; [`signed_literal`] owns that spelling.
fn literal(expr: &Expr) -> Option<u64> {
    let Expr::Number { raw, .. } = expr else {
        return None;
    };
    let value = raw.parse::<f64>().ok()?;
    (value.is_finite() && value.fract() == 0.0 && value.abs() <= EXACT_INTEGER as f64)
        .then(|| value.to_bits())
}

/// The accumulator seed. A number literal keeps its bits. One unary minus
/// applied to a number literal records the negated bits. A minus over a name,
/// a power, or another minus is not this spelling and is refused. The exact
/// integer bound stays on [`literal`], and the `|INITIAL| + |VALUE| <= 2^53`
/// bracket is unchanged.
fn signed_literal(expr: &Expr) -> Option<u64> {
    match expr {
        Expr::Unary {
            op: UnOp::Neg,
            expr,
            ..
        } => Some((-f64::from_bits(literal(expr)?)).to_bits()),
        other => literal(other),
    }
}

/// Prove the exact chunk and pin every role from the real resolver identities,
/// never from a spelling-based guess or a continuous numbering.
pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let [
        table_stmt,
        write_stmt,
        accumulator_stmt,
        loop_stmt,
        return_stmt,
    ] = unit.chunk().body.stmts.as_slice()
    else {
        return None;
    };
    let (table_name, table_init, table) = local(unit, table_stmt)?;
    let Expr::Table { fields, .. } = table_init else {
        return None;
    };
    if !fields.is_empty() {
        return None;
    }
    let Stmt::Assign {
        targets, values, ..
    } = write_stmt
    else {
        return None;
    };
    let (
        [
            AssignTarget::Index {
                table: receiver,
                key,
                nav: false,
                ..
            },
        ],
        [stored],
    ) = (targets.as_slice(), values.exprs.as_slice())
    else {
        return None;
    };
    if !var(unit, receiver, table) {
        return None;
    }
    let key = literal(key)?;
    if !(0.0..=f64::from(MAX_KEY)).contains(&f64::from_bits(key)) {
        return None;
    }
    let value = literal(stored)?;
    let (accumulator_name, accumulator_init, accumulator) = local(unit, accumulator_stmt)?;
    let initial = signed_literal(accumulator_init)?;
    if table_name.bytes == accumulator_name.bytes || table == accumulator {
        return None;
    }
    // One exact addition is exact iff both magnitudes fit the limit.
    if f64::from_bits(initial).abs() + f64::from_bits(value).abs() > EXACT_INTEGER as f64 {
        return None;
    }

    let Stmt::GenericFor {
        names, iters, body, ..
    } = loop_stmt
    else {
        return None;
    };
    let [key_name, value_name] = names.as_slice() else {
        return None;
    };
    if key_name.bytes == value_name.bytes {
        return None;
    }
    let key_role = binding(unit, key_name, resolve::BindingKind::ForIndex)?;
    let value_role = binding(unit, value_name, resolve::BindingKind::ForIndex)?;
    let [iterator, iterated] = iters.exprs.as_slice() else {
        return None;
    };
    let Expr::Name {
        span: callee_span,
        name,
    } = iterator
    else {
        return None;
    };
    let callee = unit.use_at(*callee_span)?;
    // Lua 5.2 looks `next` up as a free name in the lexically visible
    // environment, so a local `next` binding or a visible lexical `_ENV`
    // selects a different callable and leaves this seal.
    if name.bytes != b"next" || callee.binding.is_some() || callee.function_id != 0 {
        return None;
    }
    if !has_no_visible_env(unit.resolution(), *callee_span, 0) {
        return None;
    }
    if !var(unit, iterated, table) {
        return None;
    }
    let [body_stmt] = body.stmts.as_slice() else {
        return None;
    };
    let Stmt::Assign {
        span: body_span,
        targets,
        values,
    } = body_stmt
    else {
        return None;
    };
    let ([AssignTarget::Name(target)], [Expr::BinaryChain { base, steps, .. }]) =
        (targets.as_slice(), values.exprs.as_slice())
    else {
        return None;
    };
    let [
        BinStep {
            op: BinOp::Add,
            expr: addend,
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    if unit.use_at(target.span)?.binding != Some(accumulator)
        || !var(unit, base, accumulator)
        || !var(unit, addend, value_role)
    {
        return None;
    }

    let Stmt::Return {
        values: result_list,
        ..
    } = return_stmt
    else {
        return None;
    };
    let [result] = result_list.exprs.as_slice() else {
        return None;
    };
    if !var(unit, result, accumulator) {
        return None;
    }

    // The chunk owns exactly the four pinned roles: no `_ENV`, no constant, no
    // other declaration, and every role is declared in the chunk itself.
    let resolution = unit.resolution();
    if resolution.bindings.len() != BINDINGS
        || resolution.bindings[table].function_id != 0
        || resolution.bindings[accumulator].function_id != 0
        || resolution.bindings[table].kind != resolve::BindingKind::Local
        || resolution.bindings[accumulator].kind != resolve::BindingKind::Local
        || resolution.bindings[key_role].kind != resolve::BindingKind::ForIndex
        || resolution.bindings[value_role].kind != resolve::BindingKind::ForIndex
        || resolution.bindings[key_role].function_id != 0
        || resolution.bindings[value_role].function_id != 0
    {
        return None;
    }
    Some(Witness {
        lines: [
            stmt_span(table_stmt),
            stmt_span(write_stmt),
            stmt_span(accumulator_stmt),
            *body_span,
            stmt_span(return_stmt),
        ],
        key,
        value,
        initial,
        roles: [table, accumulator, key_role, value_role],
        // The static plan size of this exact chunk: one emitted block, the four
        // resolver bindings, one call site and one host call per emitted
        // operation, five statements plus eleven expression nodes on both node
        // counters, two emitted locals and five instructions. A signed seed is
        // folded into `initial` and is not an extra node, so the budget does
        // not move. The emitter independently re-checks `locals` and
        // `instructions`; `check_caps` re-checks the rest against the profile.
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 1,
            bindings: BINDINGS as u32,
            call_sites: 4,
            host_calls: 4,
            ast_nodes: 16,
            plan_nodes: 16,
            instructions: 5,
            locals: 2,
        },
    })
}

/// The four compiler operations of the certified loop, in first-use order.
/// Their spans are the pinned statement spans of the line table.
fn operations() -> [(CompilerOp, usize); 4] {
    use CompilerOp::{NewTable, ReadNumber, ReturnScalar, SetEdge};
    [
        (NewTable, 0),
        (SetEdge, 1),
        (ReadNumber, 3),
        (ReturnScalar, 4),
    ]
}

fn calls(
    unit: &Unit<'_>,
    witness: &Witness,
    catalog: &HostApiCatalog,
    profile: &Profile,
    phase: Phase,
) -> Result<Vec<HostCallPlan>, PlanError> {
    operations()
        .into_iter()
        .enumerate()
        .map(|(id, (op, line))| {
            let span = witness.lines[line];
            let position = diagnostic_position(unit, span);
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
            Ok(HostCallPlan {
                id: id as HostCallId,
                span,
                line: position.line,
                column: position.column,
                origin: HostOrigin::Compiler(op),
                target: match_target_spec(catalog, spec, spec.name, span, position, phase)?,
            })
        })
        .collect()
}

fn refusal(unit: &Unit<'_>, phase: Phase) -> PlanError {
    error(
        unit,
        phase,
        unit.chunk().body.span,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "restricted next-table sum".into(),
            plan_shape: "different witness or exact call".into(),
        },
    )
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
        let calls = calls(unit, &expected, catalog, profile, phase)?;
        if *self != expected
            || draft.calls != calls
            || draft.budget != expected.budget
            || !draft.chunk.stmts.is_empty()
            || !draft.bindings.is_empty()
            || !draft.sites.is_empty()
        {
            return Err(refusal(unit, phase));
        }
        for (call, (op, _)) in calls.iter().zip(operations()) {
            mark_call(
                unit,
                draft,
                next,
                call.id,
                HostOrigin::Compiler(op),
                call.span,
            )?;
        }
        validate_imports(unit, catalog, profile, draft)
    }
}

pub(super) fn seal(
    unit: &Unit<'_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    w: Witness,
) -> Result<PlannedUnit, PlanError> {
    let limit = profile.caps.collection_roots.min(S1A_ROOT_SLOTS);
    if limit == 0 {
        return Err(cap_error(unit, "collection_roots", 1, limit, w.lines[0]));
    }
    let phase = Phase::Plan;
    let mut planner = Planner::new(unit, catalog, profile, limit);
    planner.budget = w.budget;
    planner.calls = calls(unit, &w, catalog, profile, phase)?;
    let draft = planner.into_draft(BlockPlan {
        span: unit.chunk().body.span,
        stmts: vec![],
    });
    let callable = CallablePlan::NextTableSum(Box::new(w));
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
