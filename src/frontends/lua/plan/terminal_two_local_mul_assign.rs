//! One sealed terminal assignment of one numeric local's product with another.
//!
//! The admitted chunk is exactly four statements. The first two declare two
//! distinct single-name non-const numeric chunk locals, each from a canonical
//! decimal integer, including `0`. The third assigns the first binding the
//! product of itself and the second binding. The fourth returns the first
//! binding. Nothing else is present. The use count is four: the assignment
//! target, the left operand, the right operand and the returned name.
//! Declarations are bindings, not uses.
//!
//! The assignment target and the left operand are the same binding, the one
//! declared first. The right operand is the other binding. Finite
//! multiplication is commutative, but this seal still requires the target to
//! be the left operand, so `a = b * a` is a different shape and stays with the
//! ordinary planner. An assignment whose target is the second binding stays
//! there too.
//!
//! Every name is pinned by resolver identity, not by spelling. A product of
//! one local with itself belongs to the self-mul-assign seal and halts. A
//! product of one local and an integer belongs to the mul-assign seal and
//! halts. A return of one local multiplied by another belongs to the
//! return-product seal and halts. A quotient of one local by another belongs
//! to the two-local div-assign seal and halts. A remainder of one local over
//! another belongs to the two-local mod-assign seal and halts. Those seals
//! require a different operator, or three statements and no assignment of two
//! distinct names. This check requires four statements and one assignment
//! whose left operand is the first binding and whose right operand is the
//! second, so it cannot own their chunks, and none of the seals above can own
//! this one. A quotient, a remainder, a sum and a difference are not `*`. The
//! swap requires an exchange of the two bindings, not a product. Every
//! terminal comparison seal requires an `if`. A statement after an `if` is
//! not this shape, so the empty-then trailing-return pins stay with the
//! ordinary planner.
//!
//! [`derive`] admits only the shape above. [`Witness::validate`] re-runs
//! [`derive`] and compares the pins and the static budget. The emitter
//! re-checks the instruction and local figures against the statements it
//! builds and the slots it allocates. The product is not folded. `0 * 0` is
//! 0, not NaN. `1 * 1` is 1.
//!
use super::*;
use ast::{AssignTarget, BinOp, Expr, Name, NumberKind, Span, Stmt};

/// The chunk function. This shape declares no nested function.
const CHUNK_FUNCTION: u32 = 0;
/// Assignment target, left operand, right operand, and the returned name.
const NAME_USES: usize = 4;
/// Exactly the two operand declarations. A third local is a different chunk.
const DECLARATIONS: usize = 2;
/// The largest exact integer this seal treats as a finite bound.
const EXACT_INTEGER: u64 = 1 << 53;
/// Statement plus the canonical decimal initialiser.
const DECLARATION_NODES: u32 = 2;
/// Statement, target name, multiplication, left name, and right name.
const ASSIGN_NODES: u32 = 5;
/// Statement plus the returned name.
const RETURN_NODES: u32 = 2;
/// Two declaration lets, the store of the product back into the left slot,
/// and the terminal read of that slot. This is the statement count the
/// emitter builds.
const EMITTED_STATEMENTS: u32 = 4;
/// The two declaration slots. The product is stored back into the left slot,
/// not into a fresh slot.
const EMITTED_LOCALS: u32 = 2;

/// One declared numeric local. The bits are the initialiser as binary64.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Declared {
    span: Span,
    bits: u64,
    binding: BindingId,
    name: Vec<u8>,
}

/// One sealed terminal product of the first local and the second. The pins
/// are the statement spans, the initialiser bits, the resolver roles and the
/// budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    /// Declaration spans in source order, the assignment span, then the return.
    pub(in super::super) lines: Vec<Span>,
    /// Initialisers, binary64 bits, in declaration order. The first is the
    /// left operand and the second is the right operand. These are not the
    /// folded product.
    pub(in super::super) initialisers: Vec<u64>,
    left: BindingId,
    right: BindingId,
    budget: Budget,
}

fn binding(unit: &Unit<'_>, name: &Name) -> Option<BindingId> {
    unit.resolution().bindings.iter().position(|candidate| {
        candidate.span == name.span
            && candidate.kind == resolve::BindingKind::Local
            && candidate.name == name.bytes
            && !candidate.const_binding
            && candidate.name != b"_ENV"
            && candidate.function_id == CHUNK_FUNCTION
    })
}

fn role_use(unit: &Unit<'_>, span: Span, role: BindingId) -> bool {
    unit.use_at(span)
        .is_some_and(|site| site.binding == Some(role) && site.function_id == CHUNK_FUNCTION)
}

/// A canonical decimal integer: `NumberKind::Integer`, digits only, no
/// leading zero except the literal `0`, and an exact finite binary64 value
/// whose canonical spelling is that source text. A unary minus is not this
/// spelling; the negated-initialiser path owns that form. `0` is canonical.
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

fn returned_name(stmt: &Stmt) -> Option<Span> {
    let Stmt::Return { values, .. } = stmt else {
        return None;
    };
    let [Expr::Name { span, .. }] = values.exprs.as_slice() else {
        return None;
    };
    Some(*span)
}

/// One `*` of two names. A literal, a call, a field, parentheses, another
/// operator and a longer or mixed chain fail the match. The spans are the
/// left name and the right name, in source order.
fn mul_of_two_names(expr: &Expr) -> Option<(Span, Span)> {
    let Expr::BinaryChain { base, steps, .. } = expr else {
        return None;
    };
    let [step] = steps.as_slice() else {
        return None;
    };
    if step.op != BinOp::Mul {
        return None;
    }
    let Expr::Name { span: left, .. } = base.as_ref() else {
        return None;
    };
    let Expr::Name { span: right, .. } = &step.expr else {
        return None;
    };
    Some((*left, *right))
}

fn count_expr(expr: &Expr) -> u32 {
    match expr {
        Expr::Name { .. } | Expr::Number { .. } => 1,
        Expr::Unary { expr, .. } => 1 + count_expr(expr),
        Expr::BinaryChain { base, steps, .. } => {
            1 + count_expr(base) + steps.iter().map(|step| count_expr(&step.expr)).sum::<u32>()
        }
        _ => 1,
    }
}

fn count_target(target: &AssignTarget) -> u32 {
    match target {
        AssignTarget::Name(_) => 1,
        AssignTarget::Index { table, key, .. } => 1 + count_expr(table) + count_expr(key),
        AssignTarget::Field { table, .. } => 1 + count_expr(table),
    }
}

fn count_stmt(stmt: &Stmt) -> u32 {
    match stmt {
        Stmt::Local { values, .. } | Stmt::Return { values, .. } => {
            1 + values.exprs.iter().map(count_expr).sum::<u32>()
        }
        Stmt::Assign {
            targets, values, ..
        } => {
            1 + targets.iter().map(count_target).sum::<u32>()
                + values.exprs.iter().map(count_expr).sum::<u32>()
        }
        _ => 1,
    }
}

fn declared(unit: &Unit<'_>, stmt: &Stmt) -> Option<Declared> {
    let Stmt::Local { names, values, .. } = stmt else {
        return None;
    };
    let [name] = names.as_slice() else {
        return None;
    };
    if name.const_binding {
        return None;
    }
    let [initialiser] = values.exprs.as_slice() else {
        return None;
    };
    Some(Declared {
        span: stmt_span(stmt),
        bits: canonical_integer(initialiser)?,
        binding: binding(unit, &name.name)?,
        name: name.name.bytes.clone(),
    })
}

/// One assignment to the first binding whose value is exactly one
/// multiplication of that binding by the second binding.
fn assigned(unit: &Unit<'_>, stmt: &Stmt, left: BindingId, right: BindingId) -> Option<()> {
    let Stmt::Assign {
        targets, values, ..
    } = stmt
    else {
        return None;
    };
    let [AssignTarget::Name(target)] = targets.as_slice() else {
        return None;
    };
    if !role_use(unit, target.span, left) {
        return None;
    }
    let [value] = values.exprs.as_slice() else {
        return None;
    };
    let (operand_left, operand_right) = mul_of_two_names(value)?;
    if !role_use(unit, operand_left, left) || !role_use(unit, operand_right, right) {
        return None;
    }
    Some(())
}

/// Prove the exact chunk and pin the locals from the resolver, never from a
/// spelling-based guess.
pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let stmts = unit.chunk().body.stmts.as_slice();
    // Two operand declarations, the multiplication assignment, and the
    // terminal return. A fifth statement, including an `if` before a trailing
    // return, is a different chunk. The frozen empty-then pins are that other
    // shape.
    if stmts.len() != DECLARATIONS + 2 {
        return None;
    }
    let [left_stmt, right_stmt, assignment, return_stmt] = stmts else {
        return None;
    };
    let left = declared(unit, left_stmt)?;
    let right = declared(unit, right_stmt)?;
    if left.binding == right.binding || left.name == right.name {
        return None;
    }
    assigned(unit, assignment, left.binding, right.binding)?;
    let returned = returned_name(return_stmt)?;
    if !role_use(unit, returned, left.binding) {
        return None;
    }

    let resolution = unit.resolution();
    if resolution.bindings.len() != DECLARATIONS || resolution.uses.len() != NAME_USES {
        return None;
    }
    for decl in [&left, &right] {
        let resolved = resolution.bindings.get(decl.binding)?;
        if resolved.function_id != CHUNK_FUNCTION
            || resolved.kind != resolve::BindingKind::Local
            || resolved.const_binding
            || resolved.name != decl.name
        {
            return None;
        }
    }
    let ast_nodes = stmts.iter().map(count_stmt).sum::<u32>();
    // Each declaration is statement + literal. The assignment is statement +
    // target + multiplication + two names. The return is statement + name. The
    // comparison pins that walk; a walker change refuses the chunk.
    let expected_nodes = u32::try_from(DECLARATIONS)
        .unwrap_or(u32::MAX)
        .saturating_mul(DECLARATION_NODES)
        .saturating_add(ASSIGN_NODES)
        .saturating_add(RETURN_NODES);
    if ast_nodes != expected_nodes {
        return None;
    }
    let declared_count = u32::try_from(DECLARATIONS).unwrap_or(u32::MAX);
    Some(Witness {
        lines: vec![
            left.span,
            right.span,
            stmt_span(assignment),
            stmt_span(return_stmt),
        ],
        initialisers: vec![left.bits, right.bits],
        left: left.binding,
        right: right.binding,
        // One block: the root chunk. No closure frame, no call site and no
        // host call. `ast_nodes` and `plan_nodes` are this seal's walk of the
        // admitted tree, not the shared block-shape walker; the ordinary plan
        // stays empty. `instructions` is the four statements the emitter
        // builds: one let per declaration, the store of the product back into
        // the left slot, and the terminal read of that slot. `locals` is the
        // two declaration slots. The product is stored back into the left
        // slot, not into a fresh slot. The emitter re-checks both against the
        // statements it builds and the slots it allocates; `finish` checks
        // them again. The product is not folded.
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 1,
            bindings: declared_count,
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
            ast_shape: "assignment of one numeric local multiplied by another".into(),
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
    let callable = CallablePlan::TerminalTwoLocalMulAssign(Box::new(witness));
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
