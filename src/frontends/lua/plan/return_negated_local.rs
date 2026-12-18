//! One sealed terminal return of a negated numeric chunk local.
//!
//! The admitted chunk is exactly two statements. The last is `return` of
//! exactly one value, and that value is a unary minus whose operand is a
//! name. `Parser` builds `Expr::Unary { span, op: UnOp::Neg, expr }` for a
//! leading `-`. For this seal `expr` is an `Expr::Name`. A call would be a
//! `SuffixChain`; a sum would be a `BinaryChain`; a second minus or a pair of
//! parentheses would make `expr` another unary or a `Paren`. This return
//! value is none of those.
//!
//! The name resolves to the one non-const numeric chunk local, declared from
//! a canonical decimal integer whose value is not zero. Nothing else is
//! present, and nothing else uses the local. The pin is the resolver binding
//! and a use count of one, not the spelling. The use span is the name span
//! inside the unary, not the minus span.
//!
//! The seal excludes zero so the sign of zero is not misreported. The sealed
//! strict emitter has no negate path, so it subtracts the loaded slot from
//! `0.0`. `0 - 0` is `+0.0`, while Lua unary minus of zero is `-0.0`, so a
//! zero initialiser is not a witness and falls through to the ordinary
//! planner. Canonical integers are otherwise non-negative. A unary minus is
//! not an initialiser spelling, so `local x = -5` cannot be declared here.
//!
//! A bare `return name` is an `Expr::Name`, so it stays the ordinary bare-name
//! return. `return (name)` is a `Paren` of a name, so it stays the
//! parenthesised return. `return -(name)` is a unary minus of a `Paren`, so it
//! stays the negated-parenthesised seal. `return -1` is a unary minus of a literal, so it
//! stays the ordinary literal refusal. A parenthesised sum, difference or
//! product is a `Paren` of a chain. The self-sum, self-diff and self-product
//! seals require an unparenthesised chain. An assignment belongs to an assign
//! seal. Every terminal comparison seal requires an `if`. None of those
//! checks can own this chunk, and this check cannot own theirs: it requires
//! one unary minus of one name, a use count of one, a non-zero canonical
//! integer, and no other statement. A statement after an `if` is not this
//! shape, so the empty-then trailing-return pins stay with the ordinary
//! planner.
//!
//! [`derive`] admits only the shape above. [`Witness::validate`] re-runs
//! [`derive`] and compares the pins and the static budget. The emitter
//! re-checks the instruction and local figures against the statements it
//! builds and the slots it allocates. The loaded value is not folded.
//!
use super::*;
use ast::{Expr, Name, NumberKind, Span, Stmt, UnOp};

/// The chunk function. This shape declares no nested function.
const CHUNK_FUNCTION: u32 = 0;
/// One use: the name inside the unary minus.
const NAME_USES: usize = 1;
/// Exactly the one operand declaration. A second local is a different chunk.
const DECLARATIONS: usize = 1;
/// The largest exact integer this seal treats as a finite bound.
const EXACT_INTEGER: u64 = 1 << 53;
/// Statement, unary minus, and the name inside it.
const RETURN_NODES: u32 = 3;
/// Statement plus the canonical decimal initialiser.
const DECLARATION_NODES: u32 = 2;

/// One declared numeric local. The bits are the initialiser as binary64.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Declared {
    span: Span,
    bits: u64,
    binding: BindingId,
}

/// One sealed terminal unary minus of a local. The pins are the statement
/// spans, the initialiser bits, the resolver role and the budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    /// The declaration span, then the return span.
    pub(in super::super) lines: Vec<Span>,
    /// The declared initialiser, binary64 bits. This is not a folded negation.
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
/// spelling. `0` is canonical and is rejected by [`nonzero_canonical_integer`].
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

/// The same canonical integer, excluding zero. `0 - 0` is `+0.0`, which is
/// not Lua's unary minus of zero, so a zero initialiser must not become a
/// witness.
fn nonzero_canonical_integer(expr: &Expr) -> Option<u64> {
    let bits = canonical_integer(expr)?;
    (bits != 0.0f64.to_bits()).then_some(bits)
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

/// One unary minus whose operand is a name. The minus is the start of this
/// node's span: the source text must start with `-`, and the name must begin
/// after that minus and end at or before the unary span. A unary of a name
/// ends on the name, so the name is not strictly inside the way a
/// parenthesised name is. A chain, a literal, a call, a nested minus, a
/// parenthesised name and a bare name fail the match.
fn negated_name<'a>(unit: &Unit<'_>, expr: &'a Expr) -> Option<&'a Expr> {
    let Expr::Unary {
        span,
        op: UnOp::Neg,
        expr: inner,
    } = expr
    else {
        return None;
    };
    let Expr::Name {
        span: name_span, ..
    } = inner.as_ref()
    else {
        return None;
    };
    if span.start >= name_span.start || span.end < name_span.end {
        return None;
    }
    let text = unit.text(*span);
    if !text.starts_with('-') {
        return None;
    }
    Some(inner.as_ref())
}

fn count_expr(expr: &Expr) -> u32 {
    match expr {
        Expr::Name { .. } | Expr::Number { .. } => 1,
        Expr::Unary { expr, .. } => 1 + count_expr(expr),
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
        bits: nonzero_canonical_integer(initialiser)?,
        binding: binding(unit, &name.name)?,
    })
}

/// The name span is the one resolver use, and that use is the declared
/// binding. A second binding, a use of another name, or the minus span counted
/// as the use fails the pin.
fn same_binding_once(unit: &Unit<'_>, name: &Expr, role: BindingId) -> bool {
    if !role_use(unit, name, role) {
        return false;
    }
    let Some(span) = name_span(name) else {
        return false;
    };
    let uses = &unit.resolution().uses;
    if uses.len() != NAME_USES {
        return false;
    }
    let site = &uses[0];
    site.binding == Some(role) && site.function_id == CHUNK_FUNCTION && site.span == span
}

/// Prove the exact chunk and pin the local from the resolver, never from a
/// spelling-based guess.
pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let stmts = unit.chunk().body.stmts.as_slice();
    // One declaration and the terminal unary minus. A third statement,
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
    let name = negated_name(unit, returned_expr)?;
    if !same_binding_once(unit, name, declared.binding) {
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
    // unary minus + name. The comparison pins that walk; a walker change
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
        // declaration, one let that subtracts one load of that slot from
        // `0.0` into a fresh return slot, and one scalar return of that slot.
        // `instructions` is that statement count. `locals` is the declaration
        // slot plus the return slot. The emitter re-checks both against the
        // statements it builds and the slots it allocates; `finish` checks
        // them again. The difference is not folded, and the return slot is
        // not the local slot. The sealed strict emitter has no negate path,
        // so the unary minus is this subtract: first operand `0.0`, second
        // the loaded slot.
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
            ast_shape: "return of a negated numeric local".into(),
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
    let callable = CallablePlan::ReturnNegatedLocal(Box::new(witness));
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
