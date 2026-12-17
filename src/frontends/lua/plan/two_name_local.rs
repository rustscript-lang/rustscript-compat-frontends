//! One sealed two-name numeric local whose sum is returned.
//!
//! The admitted chunk is exactly three statements. The first is a non-const
//! two-name local whose initialisers are canonical decimal integer literals,
//! in name order. The second is a non-const one-name local initialised from
//! those two bindings added in that order. The third is a terminal return of
//! that sum local. Nothing else uses either operand.
//!
//! Every name is pinned by resolver identity, not by spelling. The ordinary
//! planner still refuses every other local width; this module does not own
//! those chunks and does not change that refusal.
//!
//! [`derive`] admits only the shape above. [`Witness::validate`] re-runs
//! [`derive`] and compares the pins and the static budget. The emitter
//! re-checks the instruction and local figures against the statements it
//! builds and the slots it allocates.

use super::*;
use ast::{BinOp, Expr, Name, NumberKind, Span, Stmt};

/// The chunk function. This shape declares no nested function.
const CHUNK_FUNCTION: u32 = 0;
/// The two operands and the sum. No `_ENV`, no other declaration.
const BINDINGS: usize = 3;
/// One use of each operand in the add, and one use of the sum in the return.
const NAME_USES: usize = 3;
/// The largest exact integer this seal treats as a finite bound.
const EXACT_INTEGER: u64 = 1 << 53;
/// Two literal lets, the sum let, and the scalar return.
const EMITTED_STATEMENTS: u32 = 4;
/// The two operand slots and the sum slot.
const EMITTED_LOCALS: u32 = 3;
/// Walked statement and expression nodes of the admitted chunk.
///
/// Pair local, its two literals, the sum local, the add, the two operand
/// names, the return, and the sum name.
const WALKED_NODES: u32 = 9;

/// One sealed two-name numeric local. The pins are the statement spans, the
/// two initialisers as binary64 bits, the resolver roles and the static budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    /// `[pair local, sum local, return]`.
    pub(in super::super) lines: [Span; 3],
    /// Initialisers, binary64 bits, in declaration order.
    pub(in super::super) literals: [u64; 2],
    first: BindingId,
    second: BindingId,
    total: BindingId,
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

fn binary_add(expr: &Expr) -> Option<(&Expr, &Expr)> {
    let Expr::BinaryChain { base, steps, .. } = expr else {
        return None;
    };
    let [step] = steps.as_slice() else {
        return None;
    };
    (step.op == BinOp::Add).then_some((base.as_ref(), &step.expr))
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
        Stmt::Return { values, .. } => 1 + values.exprs.iter().map(count_expr).sum::<u32>(),
        _ => 1,
    }
}

/// Prove the exact chunk and pin the three locals from the resolver, never
/// from a spelling-based guess.
pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let [pair_stmt, sum_stmt, return_stmt] = unit.chunk().body.stmts.as_slice() else {
        return None;
    };
    let Stmt::Local { names, values, .. } = pair_stmt else {
        return None;
    };
    let [first_name, second_name] = names.as_slice() else {
        return None;
    };
    if first_name.const_binding || second_name.const_binding {
        return None;
    }
    let [first_literal, second_literal] = values.exprs.as_slice() else {
        return None;
    };
    let literals = [
        canonical_integer(first_literal)?,
        canonical_integer(second_literal)?,
    ];
    let first = binding(unit, &first_name.name)?;
    let second = binding(unit, &second_name.name)?;

    let Stmt::Local { names, values, .. } = sum_stmt else {
        return None;
    };
    let [total_name] = names.as_slice() else {
        return None;
    };
    if total_name.const_binding {
        return None;
    }
    let [sum] = values.exprs.as_slice() else {
        return None;
    };
    let (sum_left, sum_right) = binary_add(sum)?;
    let total = binding(unit, &total_name.name)?;
    if !role_use(unit, sum_left, first) || !role_use(unit, sum_right, second) {
        return None;
    }
    let returned = returned(return_stmt)?;
    if !role_use(unit, returned, total) {
        return None;
    }
    if first == second || first == total || second == total {
        return None;
    }

    let resolution = unit.resolution();
    if resolution.bindings.len() != BINDINGS
        || resolution.uses.len() != NAME_USES
        || resolution.bindings[first].function_id != CHUNK_FUNCTION
        || resolution.bindings[second].function_id != CHUNK_FUNCTION
        || resolution.bindings[total].function_id != CHUNK_FUNCTION
        || resolution.bindings[first].kind != resolve::BindingKind::Local
        || resolution.bindings[second].kind != resolve::BindingKind::Local
        || resolution.bindings[total].kind != resolve::BindingKind::Local
        || resolution.bindings[first].const_binding
        || resolution.bindings[second].const_binding
        || resolution.bindings[total].const_binding
    {
        return None;
    }
    let ast_nodes = count_stmt(pair_stmt) + count_stmt(sum_stmt) + count_stmt(return_stmt);
    // The constant records this seal's own count of the exact admitted tree.
    // A walker change refuses the chunk instead of moving the budget.
    if ast_nodes != WALKED_NODES {
        return None;
    }
    Some(Witness {
        lines: [
            stmt_span(pair_stmt),
            stmt_span(sum_stmt),
            stmt_span(return_stmt),
        ],
        literals,
        first,
        second,
        total,
        // One block: the root chunk. No call site and no host call. `ast_nodes`
        // and `plan_nodes` are the walked nodes; the ordinary plan stays empty.
        // The emitter independently re-checks `instructions` and `locals`
        // against the four statements it builds and the three slots it allocates.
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
            ast_shape: "two-name numeric local".into(),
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
    let callable = CallablePlan::TwoNameLocal(Box::new(witness));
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
