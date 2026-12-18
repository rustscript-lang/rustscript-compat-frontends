//! One sealed terminal return of a numeric chunk local modulo itself.
//!
//! The admitted chunk is exactly two statements. The last is `return` of
//! exactly one `%` whose two operands resolve to the same non-const numeric
//! chunk local. That local is declared from a canonical decimal integer,
//! including `0`. Nothing else is present, and nothing else uses the local.
//! Both operand positions are that binding: the pin is the resolver binding
//! and a use count of two, not the spelling.
//!
//! Canonical integers are non-negative. A unary minus is not this spelling, so
//! `local x = -5` cannot be an initialiser here. The emitter loads the slot
//! twice, applies modulo of the first load by the second into a fresh return
//! slot, and does not fold. A non-zero value is mathematically zero; `0 % 0`
//! is NaN, so the remainder is not replaced by the constant zero.
//!
//! A remainder of a local and a literal belongs to the local-mod-literal seal.
//! A remainder of two distinct locals in a three-statement chunk belongs to
//! the two-local modulo seal. A remainder with another statement stays an
//! ordinary refusal. A quotient of one
//! local with itself belongs to the self-quotient seal. A product of one local
//! with itself belongs to the self-product seal. A sum of one local with
//! itself belongs to the self-sum seal. A difference of one local with itself
//! belongs to the self-diff seal. A product, quotient or difference of a local
//! and a literal belongs to that literal seal. An assignment of a product
//! belongs to the mul-assign seal. Every terminal comparison seal requires an
//! `if`. None of those checks can own this chunk, and this check cannot own
//! theirs: it requires one `%` of one name with itself, and no other statement.
//! A statement after an `if` is not this shape, so the empty-then
//! trailing-return pins stay with the ordinary planner.
//!
//! [`derive`] admits only the shape above. [`Witness::validate`] re-runs
//! [`derive`] and compares the pins and the static budget. The emitter
//! re-checks the instruction and local figures against the statements it
//! builds and the slots it allocates. The remainder is not folded.
//!
use super::*;
use ast::{BinOp, Expr, Name, NumberKind, Span, Stmt};

/// The chunk function. This shape declares no nested function.
const CHUNK_FUNCTION: u32 = 0;
/// Two uses: both operand positions of the one binding.
const NAME_USES: usize = 2;
/// Exactly the one operand declaration. A second local is a different chunk.
const DECLARATIONS: usize = 1;
/// The largest exact integer this seal treats as a finite bound.
const EXACT_INTEGER: u64 = 1 << 53;
/// Statement, remainder, left name, and right name.
const RETURN_NODES: u32 = 4;
/// Statement plus the canonical decimal initialiser.
const DECLARATION_NODES: u32 = 2;

/// One declared numeric local. The bits are the initialiser as binary64.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Declared {
    span: Span,
    bits: u64,
    binding: BindingId,
}

/// One sealed terminal self-remainder. The pins are the statement spans, the
/// initialiser bits, the resolver role and the budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    /// The declaration span, then the return span.
    pub(in super::super) lines: Vec<Span>,
    /// The declared initialiser, binary64 bits. This is not the folded remainder.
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

fn role_use(unit: &Unit<'_>, expr: &Expr, role: BindingId) -> bool {
    let Expr::Name { span, .. } = expr else {
        return false;
    };
    unit.use_at(*span)
        .is_some_and(|site| site.binding == Some(role) && site.function_id == CHUNK_FUNCTION)
}

fn name_span(expr: &Expr) -> Option<Span> {
    match expr {
        Expr::Name { span, .. } => Some(*span),
        _ => None,
    }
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

fn returned(stmt: &Stmt) -> Option<&Expr> {
    let Stmt::Return { values, .. } = stmt else {
        return None;
    };
    let [value] = values.exprs.as_slice() else {
        return None;
    };
    Some(value)
}

/// One `%` of two names. A literal, a call, a field, parentheses, any other
/// operator and a longer or mixed chain fail the match. The pair is source
/// order: dividend, then divisor. Sameness is not decided here; the resolver
/// binding decides that.
fn mod_of_two_names(expr: &Expr) -> Option<(&Expr, &Expr)> {
    let Expr::BinaryChain { base, steps, .. } = expr else {
        return None;
    };
    let [step] = steps.as_slice() else {
        return None;
    };
    if step.op != BinOp::Mod {
        return None;
    }
    if matches!(base.as_ref(), Expr::Name { .. }) && matches!(step.expr, Expr::Name { .. }) {
        Some((base.as_ref(), &step.expr))
    } else {
        None
    }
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

fn count_stmt(stmt: &Stmt) -> u32 {
    match stmt {
        Stmt::Local { values, .. } | Stmt::Return { values, .. } => {
            1 + values.exprs.iter().map(count_expr).sum::<u32>()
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

/// The two operand spans are the two resolver uses, and both uses are the
/// declared binding. A second binding, a use of another name, or one span
/// counted twice fails the pin.
fn same_binding_twice(unit: &Unit<'_>, left: &Expr, right: &Expr, role: BindingId) -> bool {
    if !role_use(unit, left, role) || !role_use(unit, right, role) {
        return false;
    }
    let (Some(left_span), Some(right_span)) = (name_span(left), name_span(right)) else {
        return false;
    };
    if left_span == right_span {
        return false;
    }
    let uses = &unit.resolution().uses;
    if uses.len() != NAME_USES {
        return false;
    }
    let uses_of_role = uses
        .iter()
        .filter(|site| site.binding == Some(role) && site.function_id == CHUNK_FUNCTION)
        .count();
    if uses_of_role != NAME_USES {
        return false;
    }
    let mut expected = [left_span, right_span];
    expected.sort_by_key(|span| (span.start, span.end));
    let mut actual = [uses[0].span, uses[1].span];
    actual.sort_by_key(|span| (span.start, span.end));
    expected == actual
}

/// Prove the exact chunk and pin the local from the resolver, never from a
/// spelling-based guess.
pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let stmts = unit.chunk().body.stmts.as_slice();
    // One declaration and the terminal self-remainder. A third statement,
    // including an `if` before a trailing return, is a different chunk. The
    // frozen empty-then pins are that third-statement shape. Two declarations
    // cannot be this one local.
    if stmts.len() != DECLARATIONS + 1 {
        return None;
    }
    let (return_stmt, earlier) = stmts.split_last()?;
    let [declaration] = earlier else {
        return None;
    };
    let declared = declared(unit, declaration)?;
    let returned_expr = returned(return_stmt)?;
    let (left, right) = mod_of_two_names(returned_expr)?;
    if !same_binding_twice(unit, left, right, declared.binding) {
        return None;
    }

    let resolution = unit.resolution();
    if resolution.bindings.len() != DECLARATIONS {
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
    // The declaration is statement + literal. The return is statement +
    // remainder + two names. The comparison pins that walk; a walker change
    // refuses the chunk.
    let expected_nodes = DECLARATION_NODES + RETURN_NODES;
    if ast_nodes != expected_nodes {
        return None;
    }
    let declared_count = u32::try_from(DECLARATIONS).unwrap_or(u32::MAX);
    Some(Witness {
        lines: vec![declared.span, stmt_span(return_stmt)],
        initialiser: declared.bits,
        binding: declared.binding,
        // One block: the root chunk. No closure frame, no call site and no
        // host call. `ast_nodes` and `plan_nodes` are this seal's walk of the
        // admitted tree, not the shared block-shape walker; the ordinary plan
        // stays empty. The emitter builds three statements: one let of the
        // declaration, one let of the remainder that loads that slot twice into
        // a fresh return slot, and one scalar return of that slot.
        // `instructions` is that statement count. `locals` is the declaration
        // slot plus the return slot. The emitter re-checks both against the
        // statements it builds and the slots it allocates; `finish` checks
        // them again. The remainder is not folded, and the return slot is not
        // the local slot. The first load is the dividend and the second load
        // is the divisor, even though both name the same slot.
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 1,
            bindings: declared_count,
            call_sites: 0,
            host_calls: 0,
            ast_nodes,
            plan_nodes: ast_nodes,
            instructions: declared_count.saturating_add(2),
            locals: declared_count.saturating_add(1),
        },
    })
}

fn refusal(unit: &Unit<'_>, phase: Phase) -> PlanError {
    error(
        unit,
        phase,
        unit.chunk().body.span,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "return of a numeric local modulo itself".into(),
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
    let callable = CallablePlan::ReturnLocalSelfRemainder(Box::new(witness));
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
