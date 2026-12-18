//! One sealed terminal return of a doubly parenthesised numeric chunk local.
//!
//! The admitted chunk is exactly two statements. The last is `return` of
//! exactly one value, and that value is a parenthesised parenthesised name.
//! The outer parentheses are an `Expr::Paren` whose inner node is another
//! `Expr::Paren` of an `Expr::Name`. A single pair is a `Paren` of a name, so
//! it stays the parenthesised-return seal. A call would be a `SuffixChain`.
//! This return value has no suffix step.
//!
//! The name resolves to the one non-const numeric chunk local, declared from
//! a canonical decimal integer, including `0`. Nothing else is present, and
//! nothing else uses the local. The pin is the resolver binding and a use
//! count of one, not the spelling. The use span is the name span inside the
//! inner `Paren`, not either parenthesis span.
//!
//! The emitter copies the slot once into a fresh return slot and does not
//! fold. `Expr::MoveVar` lowers to `Ldloc` plus a `DetachLocal` call, so it
//! is not a move of a number. The copy is `Expr::Var`: one `Ldloc` of the
//! local slot and one `Stloc` into a different return slot, then a scalar
//! read of that return slot. The parentheses are not a call.
//!
//! A bare `return name` is an `Expr::Name`, so it stays the ordinary bare-name
//! return. `return (name)` is a `Paren` of a name, so it stays the
//! parenthesised return. `return -name` is a unary minus of a name. `return
//! -(name)` is a unary minus of a `Paren`. An assignment belongs to an assign
//! seal. Every terminal comparison seal requires an `if`. None of those
//! checks can own this chunk, and this check cannot own theirs: it requires
//! one outer `Paren` of one inner `Paren` of one name, a use count of one,
//! and no other statement. A statement after an `if` is not this shape, so
//! the empty-then trailing-return pins stay with the ordinary planner.
//!
//! [`derive`] admits only the shape above. [`Witness::validate`] re-runs
//! [`derive`] and compares the pins and the static budget. The emitter
//! re-checks the instruction and local figures against the statements it
//! builds and the slots it allocates. The loaded value is not folded.
//!
use super::*;
use ast::{Expr, Name, NumberKind, Span, Stmt};

/// The chunk function. This shape declares no nested function.
const CHUNK_FUNCTION: u32 = 0;
/// One use: the name inside the inner parentheses.
const NAME_USES: usize = 1;
/// Exactly the one operand declaration. A second local is a different chunk.
const DECLARATIONS: usize = 1;
/// The largest exact integer this seal treats as a finite bound.
const EXACT_INTEGER: u64 = 1 << 53;
/// Statement, outer `Paren`, inner `Paren`, and the name.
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

/// One sealed terminal double-parenthesised name. The pins are the statement
/// spans, the initialiser bits, the resolver role and the budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    /// The declaration span, then the return span.
    pub(in super::super) lines: Vec<Span>,
    /// The declared initialiser, binary64 bits. This is not a folded return.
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

/// A canonical decimal integer, including `0`. A unary minus is not this
/// spelling. Digits only, no leading zero except the literal `0`.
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

/// One outer `Paren` whose inner node is a `Paren` of a name. A single pair,
/// a chain, a literal, a call and a bare name fail the match. Both pairs must
/// start with `(` and end with `)`, and the name must sit strictly inside the
/// inner pair, which must sit strictly inside the outer pair.
fn double_parenthesised_name<'a>(unit: &Unit<'_>, expr: &'a Expr) -> Option<&'a Expr> {
    let Expr::Paren { span, inner } = expr else {
        return None;
    };
    let Expr::Paren {
        span: inner_span,
        inner: name,
    } = inner.as_ref()
    else {
        return None;
    };
    let Expr::Name {
        span: name_span, ..
    } = name.as_ref()
    else {
        return None;
    };
    if span.start >= inner_span.start || span.end <= inner_span.end {
        return None;
    }
    if inner_span.start >= name_span.start || inner_span.end <= name_span.end {
        return None;
    }
    let outer = unit.text(*span);
    let inner_text = unit.text(*inner_span);
    if !outer.starts_with('(') || !outer.ends_with(')') {
        return None;
    }
    if !inner_text.starts_with('(') || !inner_text.ends_with(')') {
        return None;
    }
    Some(name.as_ref())
}

fn count_expr(expr: &Expr) -> u32 {
    match expr {
        Expr::Name { .. } | Expr::Number { .. } => 1,
        Expr::Paren { inner, .. } => 1 + count_expr(inner),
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
        bits: canonical_integer(initialiser)?,
        binding: binding(unit, &name.name)?,
    })
}

/// The name span is the one resolver use, and that use is the declared
/// binding. A second binding, a use of another name, or a parenthesis span
/// counted as the use fails the pin.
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
    // One declaration and the terminal double-parenthesised name. A third
    // statement, including an `if` before a trailing return, is a different
    // chunk. The frozen empty-then pins are that third-statement shape.
    if stmts.len() != DECLARATIONS + 1 {
        return None;
    }
    let (return_stmt, earlier) = stmts.split_last()?;
    let [declaration] = earlier else {
        return None;
    };
    let declared = declared(unit, declaration)?;
    let returned_expr = returned(return_stmt)?;
    let name = double_parenthesised_name(unit, returned_expr)?;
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
    // outer `Paren` + inner `Paren` + name. The comparison pins that walk.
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
        // declaration, one let that loads that slot once into a fresh return
        // slot, and one scalar return of that slot. `instructions` is that
        // statement count. `locals` is the declaration slot plus the return
        // slot. The emitter re-checks both against the statements it builds
        // and the slots it allocates; `finish` checks them again. The loaded
        // value is not folded, and the return slot is not the local slot.
        // `Expr::MoveVar` is a detach call, so the copy is `Expr::Var`.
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
            ast_shape: "return of a doubly parenthesised numeric local".into(),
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
    let callable = CallablePlan::ReturnDoubleParenthesisedSelf(Box::new(witness));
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
