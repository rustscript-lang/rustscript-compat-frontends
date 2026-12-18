//! One sealed terminal return of a numeric chunk local modulo an integer.
//!
//! The admitted chunk is exactly two statements. The last is `return` of
//! exactly `name % literal` or `literal % name`. `name` is one non-const
//! numeric chunk local, declared from a canonical decimal integer. The other
//! operand is a canonical decimal integer, including `0`. A zero divisor is
//! this seal, not an ordinary refusal: Core float `Mod` yields NaN and does
//! not trap. Nothing else is present, and nothing else uses the local.
//! [`Witness::literal_on_left`] records which source side the literal is on.
//! Modulo is not commutative, so that side is part of the pin and the emitter
//! keeps it.
//!
//! Canonical integers are non-negative. A unary minus is not this spelling, so
//! `local x = -5` cannot be an initialiser here and `-2` cannot be the
//! operand. The emitter uses Core `Mod`, which agrees with Lua floor modulo on
//! those non-negative operands. It does not fold the remainder.
//!
//! Every name is pinned by resolver identity, not by spelling. A product or
//! quotient of two distinct numeric locals belongs to the return-product seal
//! and halts; this module requires a literal operand and exactly one local, so
//! it does not own that chunk. A sum of a local and a literal with at most one
//! other local belongs to the return-add seal. A difference of a local and a
//! literal in a two-statement chunk belongs to the local-minus-literal seal. A
//! product of a local and a literal in a two-statement chunk belongs to the
//! local-times-literal seal. A quotient of a local and a literal in a
//! two-statement chunk belongs to the local-div-literal seal. A sum of two
//! locals belongs to the two-local-sum seal. An assignment of a product belongs
//! to the mul-assign seal. Every terminal comparison seal requires an `if`.
//! None of those checks can own this chunk, and this check cannot own theirs:
//! it requires one `%` of one name and one integer, and no other statement. A
//! statement after an `if` is not this shape, so the empty-then
//! trailing-return pins stay with the ordinary planner. A modulo of two
//! distinct locals is not this shape: this check requires a literal operand.
//! The three-statement form belongs to the two-local modulo seal. The
//! return-product seal requires `*` or `/`, so it does not own that chunk
//! either.
//!
//! [`derive`] admits only the shape above. [`Witness::validate`] re-runs
//! [`derive`] and compares the pins and the static budget. The emitter
//! re-checks the instruction and local figures against the statements it
//! builds and the slots it allocates. The remainder is not folded.

use super::*;
use ast::{BinOp, Expr, Name, NumberKind, Span, Stmt};

/// The chunk function. This shape declares no nested function.
const CHUNK_FUNCTION: u32 = 0;
/// One use: the returned name in the remainder.
const NAME_USES: usize = 1;
/// Exactly the one operand declaration. A second local is a different chunk.
const DECLARATIONS: usize = 1;
/// The largest exact integer this seal treats as a finite bound.
const EXACT_INTEGER: u64 = 1 << 53;
/// Statement, remainder, name, and literal.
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

/// One sealed terminal remainder. The pins are the statement spans, the
/// initialiser bits, the literal bits, which side the literal is on, the
/// resolver role and the budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    /// The declaration span, then the return span.
    pub(in super::super) lines: Vec<Span>,
    /// The declared initialiser, binary64 bits. This is not the folded remainder.
    pub(in super::super) initialiser: u64,
    /// The literal operand, binary64 bits. This is not the folded remainder.
    pub(in super::super) literal: u64,
    /// `true` when the source order is `literal % name`.
    pub(in super::super) literal_on_left: bool,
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

fn returned(stmt: &Stmt) -> Option<&Expr> {
    let Stmt::Return { values, .. } = stmt else {
        return None;
    };
    let [value] = values.exprs.as_slice() else {
        return None;
    };
    Some(value)
}

/// `name % literal` or `literal % name`. Both literals, both names, a call,
/// a field, parentheses, any other operator and a longer chain fail the
/// match. The flag records which source side the literal is on. The two
/// orders are not the same remainder.
fn mod_of_name_and_literal(expr: &Expr) -> Option<(&Expr, u64, bool)> {
    let Expr::BinaryChain { base, steps, .. } = expr else {
        return None;
    };
    let [step] = steps.as_slice() else {
        return None;
    };
    if step.op != BinOp::Mod {
        return None;
    }
    if let Some(bits) = canonical_integer(&step.expr)
        && matches!(base.as_ref(), Expr::Name { .. })
    {
        return Some((base.as_ref(), bits, false));
    }
    if let Some(bits) = canonical_integer(base.as_ref())
        && matches!(step.expr, Expr::Name { .. })
    {
        return Some((&step.expr, bits, true));
    }
    None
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

/// Prove the exact chunk and pin the local from the resolver, never from a
/// spelling-based guess.
pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let stmts = unit.chunk().body.stmts.as_slice();
    // One declaration and the terminal remainder. A third statement, including
    // an `if` before a trailing return, is a different chunk. The frozen
    // empty-then pins are that third-statement shape.
    if stmts.len() != DECLARATIONS + 1 {
        return None;
    }
    let (return_stmt, earlier) = stmts.split_last()?;
    let [declaration] = earlier else {
        return None;
    };
    let declared = declared(unit, declaration)?;
    let returned_expr = returned(return_stmt)?;
    let (name, literal, literal_on_left) = mod_of_name_and_literal(returned_expr)?;
    if !role_use(unit, name, declared.binding) {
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
    // The declaration is statement + literal. The return is statement +
    // remainder + name + literal. The comparison pins that walk; a walker
    // change refuses the chunk.
    let expected_nodes = DECLARATION_NODES + RETURN_NODES;
    if ast_nodes != expected_nodes {
        return None;
    }
    let declared_count = u32::try_from(DECLARATIONS).unwrap_or(u32::MAX);
    Some(Witness {
        lines: vec![declared.span, stmt_span(return_stmt)],
        initialiser: declared.bits,
        literal,
        literal_on_left,
        binding: declared.binding,
        // One block: the root chunk. No closure frame, no call site and no
        // host call. `ast_nodes` and `plan_nodes` are this seal's walk of the
        // admitted tree, not the shared block-shape walker; the ordinary plan
        // stays empty. The emitter builds three statements: one let of the
        // declaration, one let of the remainder into a fresh return slot, and
        // one scalar return of that slot. `instructions` is that statement
        // count. `locals` is the declaration slot plus the return slot. The
        // emitter re-checks both against the statements it builds and the
        // slots it allocates; `finish` checks them again. The remainder is not
        // folded, and the return slot is not the local slot.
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
            ast_shape: "return of a remainder of a numeric local and an integer".into(),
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
    let callable = CallablePlan::ReturnLocalModLiteral(Box::new(witness));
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
