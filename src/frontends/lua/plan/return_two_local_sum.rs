//! One sealed terminal return of a sum of two numeric chunk locals.
//!
//! The admitted chunk is exactly three statements. The last is `return` of
//! exactly `left + right`. Both operands are distinct non-const numeric chunk
//! locals, in source order. The earlier statements are those two locals'
//! one-name declarations, each initialised from a canonical decimal integer
//! literal. Nothing else is present, and nothing else uses either local.
//!
//! One declaration cannot supply two distinct locals, so the two declarations
//! are exactly the two operands. A same-local sum, a literal operand, a
//! subtraction, a product, a const, a float, a string, a bare name and a
//! longer chain are not this shape. A sum of a local and a literal with at
//! most one other local belongs to
//! the return-add seal. A difference of two locals belongs to the return-sub
//! seal. A product or quotient belongs to the return-product seal. Every
//! terminal seal requires an `if`. None of those checks can own this chunk,
//! and this check cannot own theirs: it requires one `+` of two names and no
//! other statement. A statement after an `if` is not this shape, so the
//! empty-then trailing-return pins stay with the ordinary planner.
//!
//! Every name is pinned by resolver identity, not by spelling. [`derive`]
//! admits only the shape above. [`Witness::validate`] re-runs [`derive`] and
//! compares the pins and the static budget. The emitter re-checks the
//! instruction and local figures against the statements it builds and the
//! slots it allocates. The sum is not folded.

use super::*;
use ast::{BinOp, Expr, Name, NumberKind, Span, Stmt};

/// The chunk function. This shape declares no nested function.
const CHUNK_FUNCTION: u32 = 0;
/// Two uses: the left name and the right name in the sum.
const NAME_USES: usize = 2;
/// Exactly the two operand declarations. A third local is a different chunk.
const DECLARATIONS: usize = 2;
/// The largest exact integer this seal treats as a finite bound.
const EXACT_INTEGER: u64 = 1 << 53;
/// Statement, addition, left name, and right name.
const RETURN_NODES: u32 = 4;

/// One declared numeric local. The bits are the initialiser as binary64.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Declared {
    span: Span,
    bits: u64,
    binding: BindingId,
    name: Vec<u8>,
}

/// One sealed terminal sum. The pins are the statement spans, the initialiser
/// bits, the operand indices in source order, the resolver roles and the budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    /// Declaration spans in source order, then the return span.
    pub(in super::super) lines: Vec<Span>,
    /// Initialisers, binary64 bits, in declaration order.
    pub(in super::super) initialisers: Vec<u64>,
    /// Index of the left operand in [`Self::initialisers`]. Source order.
    pub(in super::super) left: usize,
    /// Index of the right operand in [`Self::initialisers`]. Source order.
    pub(in super::super) right: usize,
    bindings: Vec<BindingId>,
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
/// spelling; the negated-initialiser path owns that form.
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

/// One `+` of two names. A literal, a call, a field, parentheses, any other
/// operator and a longer or mixed chain fail the match. The pair is source
/// order: base, then the single step.
fn add_of_two_names(expr: &Expr) -> Option<(&Expr, &Expr)> {
    let Expr::BinaryChain { base, steps, .. } = expr else {
        return None;
    };
    let [step] = steps.as_slice() else {
        return None;
    };
    if step.op != BinOp::Add {
        return None;
    }
    if matches!(base.as_ref(), Expr::Name { .. }) && matches!(step.expr, Expr::Name { .. }) {
        Some((base.as_ref(), &step.expr))
    } else {
        None
    }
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
        name: name.name.bytes.clone(),
    })
}

/// Prove the exact chunk and pin the locals from the resolver, never from a
/// spelling-based guess.
pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let stmts = unit.chunk().body.stmts.as_slice();
    // Two operand declarations and the terminal sum. One declaration cannot
    // name two distinct locals, and a third statement is a different chunk.
    // A statement after an `if` is not these three statements.
    if stmts.len() != DECLARATIONS + 1 {
        return None;
    }
    let (return_stmt, earlier) = stmts.split_last()?;
    let declarations = earlier
        .iter()
        .map(|stmt| declared(unit, stmt))
        .collect::<Option<Vec<_>>>()?;
    if declarations.len() != DECLARATIONS
        || declarations[0].binding == declarations[1].binding
        || declarations[0].name == declarations[1].name
    {
        return None;
    }
    let returned_expr = returned(return_stmt)?;
    let (left, right) = add_of_two_names(returned_expr)?;
    let left = declarations
        .iter()
        .position(|decl| role_use(unit, left, decl.binding))?;
    let right = declarations
        .iter()
        .position(|decl| role_use(unit, right, decl.binding))?;
    // `return a + a` uses one local twice. Both declarations must be the
    // two distinct operands, in source order.
    if left == right {
        return None;
    }

    let resolution = unit.resolution();
    if resolution.bindings.len() != DECLARATIONS || resolution.uses.len() != NAME_USES {
        return None;
    }
    for decl in &declarations {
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
    // Each declaration is statement + literal. The return is statement +
    // addition + two names. The comparison pins that walk; a walker change
    // refuses the chunk.
    let expected_nodes = u32::try_from(DECLARATIONS)
        .unwrap_or(u32::MAX)
        .saturating_mul(2)
        .saturating_add(RETURN_NODES);
    if ast_nodes != expected_nodes {
        return None;
    }
    let declared_count = u32::try_from(DECLARATIONS).unwrap_or(u32::MAX);
    Some(Witness {
        lines: declarations
            .iter()
            .map(|decl| decl.span)
            .chain(std::iter::once(stmt_span(return_stmt)))
            .collect(),
        initialisers: declarations.iter().map(|decl| decl.bits).collect(),
        left,
        right,
        bindings: declarations.iter().map(|decl| decl.binding).collect(),
        // One block: the root chunk. No closure frame, no call site and no
        // host call. `ast_nodes` and `plan_nodes` are this seal's walk of the
        // admitted tree, not the shared block-shape walker; the ordinary plan
        // stays empty. The emitter builds four statements: one let per
        // declaration (two slot-allocating locals), one let of the add that
        // reads those two slots in source order, and one scalar return of the
        // fresh return slot. `instructions` is that statement count. `locals`
        // is the two declaration slots plus the return slot. The emitter
        // re-checks both against the statements it builds and the slots it
        // allocates; `finish` checks them again. The sum is not folded.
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
            ast_shape: "return of a sum of two numeric locals".into(),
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
    let callable = CallablePlan::ReturnTwoLocalSum(Box::new(witness));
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
