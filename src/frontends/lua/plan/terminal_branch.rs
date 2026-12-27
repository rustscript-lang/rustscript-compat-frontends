//! One sealed terminal if/else whose arms each return a scalar.
//!
//! The admitted chunk is exactly two statements. The first is a non-const
//! one-name numeric local initialised from a canonical decimal integer
//! literal. The second is an `if` with no `elseif` and an `else`, whose
//! condition is that local compared with `<=` against the literal `0`. The
//! `then` body is exactly `return 0`. The `else` body is exactly `return` of
//! the same local. Nothing follows the `if`.
//!
//! Every name is pinned by resolver identity, not by spelling. The condition
//! and the else return both resolve to the local binding. The ordinary
//! planner still refuses every other return inside an if/else arm; this
//! module does not own those chunks and does not change that refusal.
//!
//! [`derive`] admits only the shape above. [`Witness::validate`] re-runs
//! [`derive`] and compares the pins and the static budget. The emitter
//! re-checks the instruction and local figures against the statements it
//! builds and the slot it allocates.
use super::*;
use ast::{BinOp, Expr, Name, NumberKind, Span, Stmt};

/// The chunk function. This shape declares no nested function.
const CHUNK_FUNCTION: u32 = 0;
/// The one numeric local. No `_ENV`, no other declaration.
const BINDINGS: usize = 1;
/// Condition use and else-return use.
const NAME_USES: usize = 2;
/// The largest exact integer this seal treats as a finite bound.
const EXACT_INTEGER: u64 = 1 << 53;
/// Slot store, the branch, and the two scalar returns.
const EMITTED_STATEMENTS: u32 = 4;
/// The one local slot.
const EMITTED_LOCALS: u32 = 1;
/// Walked statement and expression nodes of the admitted chunk.
///
/// Local, its initialiser, the if, the comparison, the condition name, the
/// condition zero, the then return, its zero, the else return, and its name.
const WALKED_NODES: u32 = 10;

/// One sealed terminal branch. The pins are the statement spans, the
/// initialiser as binary64 bits, the resolver role and the static budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    /// `[local, if, then return, else return]`.
    pub(in super::super) lines: [Span; 4],
    /// Initialiser, binary64 bits. The spelling is a canonical decimal integer.
    pub(in super::super) initialiser: u64,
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

fn zero(expr: &Expr) -> bool {
    canonical_integer(expr).is_some_and(|bits| bits == 0.0f64.to_bits())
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
        else_body: Some(else_body),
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
    let [else_return] = else_body.stmts.as_slice() else {
        return None;
    };
    let (cond_base, cond_step) = binary(&arm.cond, BinOp::Le)?;
    if !role_use(unit, cond_base, local) || !zero(cond_step) {
        return None;
    }
    let then_value = returned(then_return)?;
    if !zero(then_value) {
        return None;
    }
    let else_value = returned(else_return)?;
    if !role_use(unit, else_value, local) {
        return None;
    }

    let resolution = unit.resolution();
    if resolution.bindings.len() != BINDINGS
        || resolution.uses.len() != NAME_USES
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
            stmt_span(else_return),
        ],
        initialiser,
        local,
        // One block: the root chunk. The if is not a function frame. One
        // resolver binding, no call site and no host call. `ast_nodes` and
        // `plan_nodes` are the walked nodes; the ordinary plan stays empty.
        // The emitter independently re-checks `instructions` and `locals`
        // against the four statements it builds and the one slot it allocates.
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
            ast_shape: "terminal numeric branch".into(),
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
    let callable = CallablePlan::TerminalBranch(Box::new(witness));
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
