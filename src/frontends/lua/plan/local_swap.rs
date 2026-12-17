//! One sealed exchange of two numeric locals.
//!
//! The admitted chunk is exactly four statements. The first two are
//! non-const one-name locals, each initialised from a canonical decimal
//! integer literal. The names are distinct and the values are distinct. The
//! third statement assigns those two bindings, in either order, from those
//! same bindings in the swapped order. The fourth is a terminal return of
//! the first declared local. Nothing else uses either binding, and neither
//! binding is assigned anywhere else.
//!
//! Every name is pinned by resolver identity, not by spelling. The ordinary
//! planner still refuses every other assignment width; this module does not
//! own those chunks and does not change that refusal.
//!
//! [`derive`] admits only the shape above. [`Witness::validate`] re-runs
//! [`derive`] and compares the pins and the static budget. The emitter
//! re-checks the instruction and local figures against the statements it
//! builds and the slots it allocates.

use super::*;
use ast::{AssignTarget, Expr, Name, NumberKind, Span, Stmt};

/// The chunk function. This shape declares no nested function.
const CHUNK_FUNCTION: u32 = 0;
/// The two exchanged locals. No `_ENV`, no other declaration.
const BINDINGS: usize = 2;
/// Two assignment values, two assignment targets, and the returned name.
const NAME_USES: usize = 5;
/// The largest exact integer this seal treats as a finite bound.
const EXACT_INTEGER: u64 = 1 << 53;
/// Two literal lets, two reads into temporaries, two write-backs, and the return.
const EMITTED_STATEMENTS: u32 = 7;
/// The two declared slots and the two read temporaries.
const EMITTED_LOCALS: u32 = 4;
/// Walked statement and expression nodes of the admitted chunk.
///
/// Two one-name locals and their literals, the assignment, its two name
/// targets and two name values, the return, and the returned name. This is
/// the seal's own walk of that tree, not the shared block walker.
const WALKED_NODES: u32 = 11;

/// One sealed two-local numeric swap. The pins are the statement spans, the
/// two initialisers as binary64 bits, the resolver roles and the static budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    /// `[first local, second local, assignment, return]`.
    pub(in super::super) lines: [Span; 4],
    /// Initialisers, binary64 bits, in declaration order.
    pub(in super::super) literals: [u64; 2],
    first: BindingId,
    second: BindingId,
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

fn role_use(unit: &Unit<'_>, span: Span, role: BindingId) -> bool {
    unit.use_at(span)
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

fn one_local(stmt: &Stmt) -> Option<(&Name, &Expr, bool)> {
    let Stmt::Local { names, values, .. } = stmt else {
        return None;
    };
    let [local] = names.as_slice() else {
        return None;
    };
    let [value] = values.exprs.as_slice() else {
        return None;
    };
    Some((&local.name, value, local.const_binding))
}

fn name_expr(expr: &Expr) -> Option<Span> {
    match expr {
        Expr::Name { span, .. } => Some(*span),
        _ => None,
    }
}

fn target_span(target: &AssignTarget) -> Option<Span> {
    match target {
        AssignTarget::Name(name) => Some(name.span),
        _ => None,
    }
}

fn returned(stmt: &Stmt) -> Option<Span> {
    let Stmt::Return { values, .. } = stmt else {
        return None;
    };
    let [value] = values.exprs.as_slice() else {
        return None;
    };
    name_expr(value)
}

fn count_expr(expr: &Expr) -> u32 {
    match expr {
        Expr::Name { .. } | Expr::Number { .. } => 1,
        _ => u32::MAX / 4,
    }
}

fn count_target(target: &AssignTarget) -> u32 {
    match target {
        AssignTarget::Name(_) => 1,
        _ => u32::MAX / 4,
    }
}

fn count_stmt(stmt: &Stmt) -> u32 {
    match stmt {
        Stmt::Local { values, .. } => 1 + values.exprs.iter().map(count_expr).sum::<u32>(),
        Stmt::Assign {
            targets, values, ..
        } => {
            1 + targets.iter().map(count_target).sum::<u32>()
                + values.exprs.iter().map(count_expr).sum::<u32>()
        }
        Stmt::Return { values, .. } => 1 + values.exprs.iter().map(count_expr).sum::<u32>(),
        _ => u32::MAX / 4,
    }
}

/// Prove the exact chunk and pin the two locals from the resolver, never
/// from a spelling-based guess.
pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let [first_stmt, second_stmt, assign_stmt, return_stmt] = unit.chunk().body.stmts.as_slice()
    else {
        return None;
    };
    let (first_name, first_literal, first_const) = one_local(first_stmt)?;
    let (second_name, second_literal, second_const) = one_local(second_stmt)?;
    if first_const || second_const || first_name.bytes == second_name.bytes {
        return None;
    }
    let literals = [
        canonical_integer(first_literal)?,
        canonical_integer(second_literal)?,
    ];
    if literals[0] == literals[1] {
        return None;
    }
    let first = binding(unit, first_name)?;
    let second = binding(unit, second_name)?;
    if first == second {
        return None;
    }

    let Stmt::Assign {
        targets, values, ..
    } = assign_stmt
    else {
        return None;
    };
    let [left_target, right_target] = targets.as_slice() else {
        return None;
    };
    let [left_value, right_value] = values.exprs.as_slice() else {
        return None;
    };
    let left_target = target_span(left_target)?;
    let right_target = target_span(right_target)?;
    let left_value = name_expr(left_value)?;
    let right_value = name_expr(right_value)?;
    let targets = [
        role_use(unit, left_target, first)
            .then_some(first)
            .or_else(|| role_use(unit, left_target, second).then_some(second))?,
        role_use(unit, right_target, first)
            .then_some(first)
            .or_else(|| role_use(unit, right_target, second).then_some(second))?,
    ];
    // Either target order is the same exchange when the values are that
    // order reversed. Any other pairing, including the unswapped order, is
    // not this shape.
    if targets != [first, second] && targets != [second, first] {
        return None;
    }
    if !role_use(unit, left_value, targets[1]) || !role_use(unit, right_value, targets[0]) {
        return None;
    }
    let returned = returned(return_stmt)?;
    if !role_use(unit, returned, first) {
        return None;
    }

    let resolution = unit.resolution();
    let pinned = [left_target, right_target, left_value, right_value, returned];
    if resolution.bindings.len() != BINDINGS
        || resolution.uses.len() != NAME_USES
        || resolution
            .uses
            .iter()
            .any(|site| !pinned.contains(&site.span))
        || resolution.bindings[first].function_id != CHUNK_FUNCTION
        || resolution.bindings[second].function_id != CHUNK_FUNCTION
        || resolution.bindings[first].kind != resolve::BindingKind::Local
        || resolution.bindings[second].kind != resolve::BindingKind::Local
        || resolution.bindings[first].const_binding
        || resolution.bindings[second].const_binding
    {
        return None;
    }
    let ast_nodes = count_stmt(first_stmt)
        + count_stmt(second_stmt)
        + count_stmt(assign_stmt)
        + count_stmt(return_stmt);
    // The constant records this seal's own count of the exact admitted tree.
    // A walker change refuses the chunk instead of moving the budget.
    if ast_nodes != WALKED_NODES {
        return None;
    }
    Some(Witness {
        lines: [
            stmt_span(first_stmt),
            stmt_span(second_stmt),
            stmt_span(assign_stmt),
            stmt_span(return_stmt),
        ],
        literals,
        first,
        second,
        // One block: the root chunk. No call site and no host call. `ast_nodes`
        // and `plan_nodes` are the walked nodes; the ordinary plan stays empty.
        // The emitter independently re-checks `instructions` and `locals`
        // against the seven statements it builds and the four slots it allocates.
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
            ast_shape: "two-local numeric swap".into(),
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
    let callable = CallablePlan::LocalSwap(Box::new(witness));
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
