//! One sealed terminal quotient of a numeric chunk local over an integer.
//!
//! The admitted chunk is exactly three statements. The first declares one
//! non-const numeric chunk local from a canonical decimal integer. The second
//! assigns that same binding the quotient of itself over one canonical
//! integer. The third returns that binding. Nothing else is present, and
//! nothing else uses the local. The literal is the divisor, so it is the right
//! operand. [`derive`] refuses `literal / name`: division is not commutative,
//! and that source is the quotient of the literal over the binding, not the
//! quotient of the binding over the literal. The use pin is three: the
//! assignment target, the left operand and the returned name. Four uses would
//! be both operands plus the target and the return, which is the self-quotient
//! assignment, not this shape.
//!
//! Every name is pinned by resolver identity, not by spelling. A quotient of
//! that local with itself belongs to the self-div-assign seal and halts. A
//! remainder of that local over an integer belongs to the mod-assign seal and
//! halts. A product of that local and an integer belongs to the mul-assign
//! seal and halts. A sum of a local and a literal is an ordinary number-local
//! assignment and halts; this module requires `/` and does not own that chunk.
//! A quotient of one local and a literal in a return belongs to the
//! local-div-literal seal. Every terminal comparison seal requires an `if`.
//! The swap requires four statements and two locals. None of those checks can
//! own this chunk, and this check cannot own theirs: it requires one
//! assignment of one `/` whose left operand is one name and whose right
//! operand is one integer, then a return of that name. A statement after an
//! `if` is not this shape, so the empty-then trailing-return pins stay with
//! the ordinary planner.
//!
//! [`derive`] admits only the shape above. [`Witness::validate`] re-runs
//! [`derive`] and compares the pins and the static budget. The emitter
//! re-checks the instruction and local figures against the statements it
//! builds and the slot it allocates. The quotient is not folded. `x / 0` is
//! inf, not a trap.
//!
use super::*;
use ast::{AssignTarget, BinOp, Expr, Name, NumberKind, Span, Stmt};

/// The chunk function. This shape declares no nested function.
const CHUNK_FUNCTION: u32 = 0;
/// Assignment target, left divide operand, and the returned name.
const NAME_USES: usize = 3;
/// Exactly the one operand declaration. A second local is a different chunk.
const DECLARATIONS: usize = 1;
/// The largest exact integer this seal treats as a finite bound.
const EXACT_INTEGER: u64 = 1 << 53;
/// Statement plus the canonical decimal initialiser.
const DECLARATION_NODES: u32 = 2;
/// Statement, target name, divide, name, and literal.
const ASSIGN_NODES: u32 = 5;
/// Statement plus the returned name.
const RETURN_NODES: u32 = 2;
/// The declaration let, the store of the quotient back into that slot, and the
/// terminal read of that slot. This is the statement count the emitter builds.
const EMITTED_STATEMENTS: u32 = 3;
/// The one declaration slot. The quotient is stored back into it, not into a
/// fresh slot.
const EMITTED_LOCALS: u32 = 1;

/// One declared numeric local. The bits are the initialiser as binary64.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Declared {
    span: Span,
    bits: u64,
    binding: BindingId,
}

/// One sealed terminal divide-assign. The pins are the statement spans, the
/// initialiser bits, the divisor bits, the resolver role and the budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    /// The declaration span, the assignment span, then the return span.
    pub(in super::super) lines: Vec<Span>,
    /// The declared initialiser, binary64 bits. This is not the folded quotient.
    pub(in super::super) initialiser: u64,
    /// The literal divisor, binary64 bits. This is not the folded quotient.
    pub(in super::super) literal: u64,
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

/// A canonical decimal integer: `NumberKind::Integer`, digits only, no
/// leading zero except the literal `0`, and an exact finite binary64 value
/// whose canonical spelling is that source text. A unary minus is not this
/// spelling; the negated-initialiser path owns that form. `0` is canonical,
/// including as a divisor.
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

/// `name / literal`. A literal on the left, both names, a call, a field,
/// parentheses, any other operator and a longer chain fail the match. The
/// span is the dividend name. The bits are the divisor.
fn div_of_name_over_literal(expr: &Expr) -> Option<(Span, u64)> {
    let Expr::BinaryChain { base, steps, .. } = expr else {
        return None;
    };
    let [step] = steps.as_slice() else {
        return None;
    };
    if step.op != BinOp::Div {
        return None;
    }
    let Expr::Name { span, .. } = base.as_ref() else {
        return None;
    };
    Some((*span, canonical_integer(&step.expr)?))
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
    })
}

/// One assignment to the declared binding whose value is exactly one quotient
/// of that binding over a canonical integer.
fn assigned(unit: &Unit<'_>, stmt: &Stmt, role: BindingId) -> Option<(Span, u64)> {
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
    let (name, literal) = div_of_name_over_literal(value)?;
    if !role_use(unit, name, role) {
        return None;
    }
    Some((name, literal))
}

/// Prove the exact chunk and pin the local from the resolver, never from a
/// spelling-based guess.
pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let stmts = unit.chunk().body.stmts.as_slice();
    // One declaration, the divide assignment, and the terminal return. A
    // fourth statement, including an `if` before a trailing return, is a
    // different chunk. The frozen empty-then pins are that other shape.
    if stmts.len() != DECLARATIONS + 2 {
        return None;
    }
    let [declaration, assignment, return_stmt] = stmts else {
        return None;
    };
    let declared = declared(unit, declaration)?;
    let (name, literal) = assigned(unit, assignment, declared.binding)?;
    let returned = returned_name(return_stmt)?;
    if !role_use(unit, returned, declared.binding) || !role_use(unit, name, declared.binding) {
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
    // target + divide + name + literal. The return is statement + name. The
    // comparison pins that walk; a walker change refuses the chunk.
    let expected_nodes = DECLARATION_NODES + ASSIGN_NODES + RETURN_NODES;
    if ast_nodes != expected_nodes {
        return None;
    }
    let declared_count = u32::try_from(DECLARATIONS).unwrap_or(u32::MAX);
    Some(Witness {
        lines: vec![declared.span, stmt_span(assignment), stmt_span(return_stmt)],
        initialiser: declared.bits,
        literal,
        binding: declared.binding,
        // One block: the root chunk. No closure frame, no call site and no
        // host call. `ast_nodes` and `plan_nodes` are this seal's walk of the
        // admitted tree, not the shared block-shape walker; the ordinary plan
        // stays empty. `instructions` is the three statements the emitter
        // builds. `locals` is the one declaration slot the quotient is stored
        // back into. The emitter re-checks both against the statements it
        // builds and the slot it allocates; `finish` checks them again. The
        // quotient is not folded.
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
            ast_shape: "assignment of a numeric local divided by an integer".into(),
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
    let callable = CallablePlan::TerminalLocalDivAssign(Box::new(witness));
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
