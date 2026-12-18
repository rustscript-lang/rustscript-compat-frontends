//! One sealed terminal copy of a numeric chunk local through parentheses.
//!
//! The admitted chunk is exactly three statements. The first declares one
//! non-const numeric chunk local from a canonical decimal integer, including
//! `0`. The second assigns that same binding the parenthesised name. The
//! third returns that binding. Nothing else is present, and nothing else uses
//! the local. The assignment target, the name inside the parentheses and the
//! returned name are that binding: the pin is the resolver binding and a use
//! count of three, not the spelling. The declaration is the one binding, not
//! a use. The use span is the name inside the `Paren`, not the parenthesis
//! span.
//!
//! The parentheses are an `Expr::Paren` around an `Expr::Name`, not a call.
//! `Expr::MoveVar` lowers to `Ldloc` plus a `DetachLocal` call, so it is not a
//! move of a number. The copy is `Expr::Var`: one `Ldloc` of the declared slot
//! and one `Stloc` back into that same slot. The loaded value is not folded.
//!
//! A `return (name)` belongs to the parenthesised-return seal and has no
//! assignment. A `return ((name))` belongs to the double-parenthesised seal
//! and has no assignment. A unary self-assignment belongs to the neg-assign
//! seal and is a unary minus, not a `Paren`. Every binary assignment seal
//! requires `*`, `/` or `%`. Every terminal comparison seal requires an `if`.
//! None of those checks can own this chunk, and this check cannot own theirs:
//! it requires one assignment of one `Paren` of one name, a use count of
//! three, and no other statement. A statement after an `if` is not this
//! shape, so the empty-then trailing-return pins stay with the ordinary
//! planner.
//!
//! [`derive`] admits only the shape above. [`Witness::validate`] re-runs
//! [`derive`] and compares the pins and the static budget. The emitter
//! re-checks the instruction and local figures against the statements it
//! builds and the slot it allocates. The loaded value is not folded.
//!
use super::*;
use ast::{AssignTarget, Expr, Name, NumberKind, Span, Stmt};

/// The chunk function. This shape declares no nested function.
const CHUNK_FUNCTION: u32 = 0;
/// Assignment target, the name inside the parentheses, and the returned name.
const NAME_USES: usize = 3;
/// Exactly the one operand declaration. A second local is a different chunk.
const DECLARATIONS: usize = 1;
/// The largest exact integer this seal treats as a finite bound.
const EXACT_INTEGER: u64 = 1 << 53;
/// Statement plus the canonical decimal initialiser.
const DECLARATION_NODES: u32 = 2;
/// Statement, target name, `Paren`, and the name inside it.
const ASSIGN_NODES: u32 = 4;
/// Statement plus the returned name.
const RETURN_NODES: u32 = 2;
/// The declaration let, the store of one load back into that slot, and the
/// terminal read of that slot.
const EMITTED_STATEMENTS: u32 = 3;
/// The one declaration slot. The copy is stored back into it.
const EMITTED_LOCALS: u32 = 1;

/// One declared numeric local. The bits are the initialiser as binary64.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Declared {
    span: Span,
    bits: u64,
    binding: BindingId,
}

/// One sealed terminal parenthesised self-assignment. The pins are the
/// statement spans, the initialiser bits, the resolver role and the budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    /// The declaration span, the assignment span, then the return span.
    pub(in super::super) lines: Vec<Span>,
    /// The declared initialiser, binary64 bits. This is not a folded copy.
    pub(in super::super) initialiser: u64,
    binding: BindingId,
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

/// A canonical decimal integer, including `0`. A unary minus is not this
/// spelling. Digits only, no leading zero except the literal `0`, and an
/// exact finite binary64 value whose canonical spelling is that source text.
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

/// One `Paren` whose inner node is a name. A chain, a literal, a call, a
/// second pair of parentheses and a bare name fail the match.
fn parenthesised_name(unit: &Unit<'_>, expr: &Expr) -> Option<Span> {
    let Expr::Paren { span, inner } = expr else {
        return None;
    };
    let Expr::Name {
        span: name_span, ..
    } = inner.as_ref()
    else {
        return None;
    };
    if span.start >= name_span.start || span.end <= name_span.end {
        return None;
    }
    let text = unit.text(*span);
    if !text.starts_with('(') || !text.ends_with(')') {
        return None;
    }
    Some(*name_span)
}

fn count_expr(expr: &Expr) -> u32 {
    match expr {
        Expr::Name { .. } | Expr::Number { .. } => 1,
        Expr::Unary { expr, .. } => 1 + count_expr(expr),
        Expr::Paren { inner, .. } => 1 + count_expr(inner),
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
    })
}

/// One assignment to the declared binding whose value is exactly one `Paren`
/// of that binding.
fn assigned(unit: &Unit<'_>, stmt: &Stmt, role: BindingId) -> Option<Span> {
    let Stmt::Assign {
        targets, values, ..
    } = stmt
    else {
        return None;
    };
    let [AssignTarget::Name(target)] = targets.as_slice() else {
        return None;
    };
    if !role_use(unit, target.span, role) {
        return None;
    }
    let [value] = values.exprs.as_slice() else {
        return None;
    };
    let operand = parenthesised_name(unit, value)?;
    if !role_use(unit, operand, role) {
        return None;
    }
    Some(operand)
}

/// Prove the exact chunk and pin the local from the resolver, never from a
/// spelling-based guess.
pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let stmts = unit.chunk().body.stmts.as_slice();
    // One declaration, the parenthesised self-assignment, and the terminal
    // return. A fourth statement, including an `if` before a trailing return,
    // is a different chunk. The frozen empty-then pins are that other shape.
    if stmts.len() != DECLARATIONS + 2 {
        return None;
    }
    let [declaration, assignment, return_stmt] = stmts else {
        return None;
    };
    let declared = declared(unit, declaration)?;
    let operand = assigned(unit, assignment, declared.binding)?;
    let returned = returned_name(return_stmt)?;
    if !role_use(unit, returned, declared.binding) || !role_use(unit, operand, declared.binding) {
        return None;
    }

    let resolution = unit.resolution();
    if resolution.bindings.len() != DECLARATIONS || resolution.uses.len() != NAME_USES {
        return None;
    }
    let resolved = resolution.bindings.get(declared.binding)?;
    if resolved.function_id != CHUNK_FUNCTION
        || resolved.kind != resolve::BindingKind::Local
        || resolved.const_binding
    {
        return None;
    }
    let ast_nodes = stmts.iter().map(count_stmt).sum::<u32>();
    // The declaration is statement + literal. The assignment is statement +
    // target + `Paren` + name. The return is statement + name. The comparison
    // pins that walk; a walker change refuses the chunk.
    let expected_nodes = DECLARATION_NODES + ASSIGN_NODES + RETURN_NODES;
    if ast_nodes != expected_nodes {
        return None;
    }
    let declared_count = u32::try_from(DECLARATIONS).unwrap_or(u32::MAX);
    Some(Witness {
        lines: vec![declared.span, stmt_span(assignment), stmt_span(return_stmt)],
        initialiser: declared.bits,
        binding: declared.binding,
        // One block: the root chunk. No closure frame, no call site and no
        // host call. `ast_nodes` and `plan_nodes` are this seal's walk of the
        // admitted tree, not the shared block-shape walker; the ordinary plan
        // stays empty. `instructions` is the three statements the emitter
        // builds. `locals` is the one declaration slot the copy is stored
        // back into. The emitter re-checks both against the statements it
        // builds and the slot it allocates; `finish` checks them again. The
        // loaded value is not folded. `Expr::MoveVar` is a detach call, so
        // the copy is `Expr::Var`.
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
            ast_shape: "assignment of a parenthesised numeric local".into(),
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
    let callable = CallablePlan::TerminalLocalParenAssign(Box::new(witness));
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
