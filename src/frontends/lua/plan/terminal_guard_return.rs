//! One sealed terminal less-than with no else and one literal return.
//!
//! The admitted chunk is exactly two statements. The first is a non-const
//! one-name numeric local initialised from a canonical decimal integer
//! literal. The second is an `if` with no `elseif` and no `else`. The
//! condition is exactly that local compared with `<` against one canonical
//! decimal integer literal, in either source order. The sole arm returns a
//! canonical decimal integer. Nothing follows the `if`.
//!
//! Every name is pinned by resolver identity, not by spelling. The
//! local-literal seal requires an else and a canonical integer in each arm.
//! The mixed-arms seal requires an else and a named arm. The less-or-equal,
//! equality and not-equal seals require those operators and an else. The
//! two-local seals require three statements. None owns this chunk, and this
//! module does not own theirs.
//!
//! [`derive`] checks, in order: two statements, one non-const name, a
//! canonical initialiser, resolver identity, an if with no else and no
//! elseif, one statement in the arm, one less-than, one name and one
//! canonical integer in the recorded source order, a return of a canonical
//! integer, one binding and one use, then the walked-node count. A miss
//! returns `None` and the ordinary planner keeps its refusal.
//!
//! Ten refusal categories stay with that planner, separate from the one
//! projection test and the four runtime cases. With no else the condition is
//! planned before the arm, so a less-or-equal predicate reports `if condition
//! does not support the <= operator`, an equality predicate reports `if
//! condition compares against a non-nil value`, a not-equal predicate reports
//! `if condition does not support the ~= operator`, and a literal standing
//! where the local belongs next to another name reports `number operand is a
//! global name`. A less-than of two literals, a float then return and a
//! statement after the if still reach the arm and report `return inside if`.
//! An `elseif` reports `if with elseif`. A const local reports `const local`.
//! An else is checked before the condition, so it reports `return in if/else
//! arm`. A canonical `<` with a canonical integer in each arm belongs to the
//! local-literal seal, so the else pin returns `0.0`. The empty-arm chunks
//! `local n = 2` / `if n == 3 then end` / `return n` and `local n = 2` /
//! `if n <= 3 then end` / `return n` are three statements with an empty arm,
//! so this seal declines both and the ordinary planner keeps `if condition
//! compares against a non-nil value` and `if condition does not support the
//! <= operator`.
//!
//! [`derive`] admits only the shape above. [`Witness::validate`] re-runs
//! [`derive`] and compares the pins and the static budget. The emitter
//! re-checks the instruction and local figures against the statements it
//! builds and the slot it allocates, including that the empty else reaches
//! the end of that statement list.
use super::*;
use ast::{BinOp, Expr, Name, NumberKind, Span, Stmt};

/// The chunk function. This shape declares no nested function.
const CHUNK_FUNCTION: u32 = 0;
/// The one numeric local. No `_ENV`, no other declaration.
const BINDINGS: usize = 1;
/// The condition names the local once. The then arm is a literal.
const NAME_USES: usize = 1;
/// The largest exact integer this seal treats as a finite bound.
const EXACT_INTEGER: u64 = 1 << 53;
/// Slot store, the branch, and the one scalar return.
///
/// The emitter walks the let, the if, and the one expression statement in
/// the then arm. Those three statements are the instruction budget. The
/// less-than is one expression inside the if, not another statement. The
/// else arm is empty, so it adds no statement: that path reaches the end of
/// the chunk.
const EMITTED_STATEMENTS: u32 = 3;
/// The one local slot. The comparison and the literal return allocate nothing else.
const EMITTED_LOCALS: u32 = 1;
/// Walked statement and expression nodes of the admitted chunk.
///
/// Local, its initialiser, the if, the comparison, the condition name, the
/// condition literal, the then return, and the return literal. A name and a
/// number are each one node, so both operand orders walk the same eight
/// nodes. There is no else arm.
const WALKED_NODES: u32 = 8;

/// One sealed terminal less-than with no else and one literal return.
///
/// The pins are the statement spans, the three literals as binary64 bits, the
/// operand order and the budget. The sole arm is always the pinned integer.
/// The false path is the empty else, which is the end of the chunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    /// `[local, if, then return]`.
    pub(in super::super) lines: [Span; 3],
    /// Initialiser, binary64 bits. The spelling is a canonical decimal integer.
    pub(in super::super) initialiser: u64,
    /// Literal compared with the local, binary64 bits.
    pub(in super::super) compared: u64,
    /// Then-arm return, binary64 bits. The spelling is a canonical decimal integer.
    pub(in super::super) then_value: u64,
    /// `true` when the source is `literal < name`, not `name < literal`.
    pub(in super::super) literal_on_left: bool,
    local: BindingId,
    budget: Budget,
}

fn binding(unit: &Unit<'_>, name: &Name) -> Option<BindingId> {
    unit.resolution().bindings.iter().position(|candidate| {
        candidate.span == name.span
            && candidate.kind == resolve::BindingKind::Local
            && candidate.name == name.bytes
            && !candidate.const_binding
            && candidate.name != b"_ENV"
    })
}

fn role_use(unit: &Unit<'_>, expr: &Expr, role: BindingId) -> bool {
    let Expr::Name { span, .. } = expr else {
        return false;
    };
    unit.use_at(*span)
        .is_some_and(|site| site.binding == Some(role) && site.function_id == CHUNK_FUNCTION)
}

/// A canonical decimal integer: `NumberKind::Integer`, digits only, no
/// leading zero except the literal `0`, and an exact finite binary64 value
/// whose canonical spelling is that source text.
fn canonical_integer(expr: &Expr) -> Option<u64> {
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

fn binary(expr: &Expr, op: BinOp) -> Option<(&Expr, &Expr)> {
    let Expr::BinaryChain { base, steps, .. } = expr else {
        return None;
    };
    let [step] = steps.as_slice() else {
        return None;
    };
    (step.op == op).then_some((base.as_ref(), &step.expr))
}

fn returned(stmt: &Stmt) -> Option<&Expr> {
    let Stmt::Return { values, .. } = stmt else {
        return None;
    };
    let [value] = values.exprs.as_slice() else {
        return None;
    };
    Some(value)
}

/// `name < literal` or `literal < name`. A name on both sides, or a literal
/// on both sides, is neither.
fn lt_operands(
    unit: &Unit<'_>,
    left: &Expr,
    right: &Expr,
    local: BindingId,
) -> Option<(bool, u64)> {
    if role_use(unit, left, local) {
        let compared = canonical_integer(right)?;
        return Some((false, compared));
    }
    if role_use(unit, right, local) {
        let compared = canonical_integer(left)?;
        return Some((true, compared));
    }
    None
}

fn count_expr(expr: &Expr) -> u32 {
    match expr {
        Expr::Name { .. } | Expr::Number { .. } => 1,
        Expr::BinaryChain { base, steps, .. } => {
            1 + count_expr(base) + steps.iter().map(|step| count_expr(&step.expr)).sum::<u32>()
        }
        _ => 1,
    }
}

fn count_stmt(stmt: &Stmt) -> u32 {
    match stmt {
        Stmt::Local { values, .. } => 1 + values.exprs.iter().map(count_expr).sum::<u32>(),
        Stmt::If {
            arms, else_body, ..
        } => {
            let arms = arms
                .iter()
                .map(|arm| {
                    count_expr(&arm.cond) + arm.body.stmts.iter().map(count_stmt).sum::<u32>()
                })
                .sum::<u32>();
            let else_nodes = else_body
                .iter()
                .flat_map(|body| body.stmts.iter())
                .map(count_stmt)
                .sum::<u32>();
            1 + arms + else_nodes
        }
        Stmt::Return { values, .. } => 1 + values.exprs.iter().map(count_expr).sum::<u32>(),
        _ => 1,
    }
}

/// Prove the exact chunk and pin the local from the resolver, never from a
/// spelling-based guess.
pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let [local_stmt, if_stmt] = unit.chunk().body.stmts.as_slice() else {
        return None;
    };
    let Stmt::Local { names, values, .. } = local_stmt else {
        return None;
    };
    let [local_name] = names.as_slice() else {
        return None;
    };
    if local_name.const_binding {
        return None;
    }
    let [initialiser] = values.exprs.as_slice() else {
        return None;
    };
    let initialiser = canonical_integer(initialiser)?;
    let local = binding(unit, &local_name.name)?;

    let Stmt::If {
        arms,
        else_body: None,
        ..
    } = if_stmt
    else {
        return None;
    };
    let [arm] = arms.as_slice() else {
        return None;
    };
    let [then_return] = arm.body.stmts.as_slice() else {
        return None;
    };
    let (cond_left, cond_right) = binary(&arm.cond, BinOp::Lt)?;
    let (literal_on_left, compared) = lt_operands(unit, cond_left, cond_right, local)?;
    let then_value = canonical_integer(returned(then_return)?)?;

    let resolution = unit.resolution();
    if resolution.bindings.len() != BINDINGS
        || resolution.uses.len() != NAME_USES
        || resolution
            .uses
            .iter()
            .any(|site| site.binding != Some(local) || site.function_id != CHUNK_FUNCTION)
        || resolution.bindings[local].function_id != CHUNK_FUNCTION
        || resolution.bindings[local].kind != resolve::BindingKind::Local
        || resolution.bindings[local].const_binding
    {
        return None;
    }
    let ast_nodes = count_stmt(local_stmt) + count_stmt(if_stmt);
    // The constant records this seal's own count of the exact admitted tree.
    // A walker change refuses the chunk instead of moving the budget.
    if ast_nodes != WALKED_NODES {
        return None;
    }
    Some(Witness {
        lines: [
            stmt_span(local_stmt),
            stmt_span(if_stmt),
            stmt_span(then_return),
        ],
        initialiser,
        compared,
        then_value,
        literal_on_left,
        local,
        // One block: the root chunk. The if is not a function frame. One
        // resolver binding, no call site and no host call. `ast_nodes` and
        // `plan_nodes` are the walked nodes; the ordinary plan stays empty.
        // `instructions` is the let, the if and the one arm return the
        // emitter builds. `locals` is the one slot it allocates. The emitter
        // independently re-checks both against those statements and that slot,
        // and requires the empty else to be the end of that list.
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 1,
            bindings: BINDINGS as u32,
            call_sites: 0,
            host_calls: 0,
            ast_nodes,
            plan_nodes: ast_nodes,
            instructions: EMITTED_STATEMENTS,
            locals: EMITTED_LOCALS,
        },
    })
}

fn refusal(unit: &Unit<'_>, phase: Phase) -> PlanError {
    error(
        unit,
        phase,
        unit.chunk().body.span,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "terminal guard-return branch".into(),
            plan_shape: "different witness".into(),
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
        _next: &mut usize,
    ) -> Result<(), PlanError> {
        let phase = Phase::Validate;
        let expected = derive(unit).ok_or_else(|| refusal(unit, phase))?;
        if *self != expected
            || draft.budget != expected.budget
            || !draft.chunk.stmts.is_empty()
            || !draft.bindings.is_empty()
            || !draft.sites.is_empty()
            || !draft.calls.is_empty()
        {
            return Err(refusal(unit, phase));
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
    let draft = planner.into_draft(BlockPlan {
        span: unit.chunk().body.span,
        stmts: vec![],
    });
    let callable = CallablePlan::TerminalGuardReturn(Box::new(witness));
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
