//! One sealed terminal return of a numeric chunk local plus an integer.
//!
//! The admitted chunk is two or three statements. The last is `return` of
//! exactly `name + literal` or `literal + name`. `name` is a non-const numeric
//! chunk local. The earlier statements are that local's declaration and at
//! most one other non-const one-name numeric local. Each initialiser is a
//! canonical decimal integer, or one unary minus of one. The addend is a
//! canonical decimal integer. Nothing else uses either local.
//!
//! Every name is pinned by resolver identity, not by spelling. A sum of two
//! distinct numeric locals belongs to the two-local-sum seal and halts; this
//! module requires a literal operand, so it does not own that chunk. The
//! ordinary planner still refuses every other return expression this module
//! declines, except a quotient of one local and a canonical integer, which
//! belongs to the local-div-literal seal and halts. A bare name return, a
//! call return, a product, and a negated initialiser used as a bare return
//! stay on their existing paths.
//!
//! [`derive`] admits only the shape above. [`Witness::validate`] re-runs
//! [`derive`] and compares the pins and the static budget. The emitter
//! re-checks the instruction and local figures against the statements it
//! builds and the slots it allocates.

use super::*;
use ast::{BinOp, Expr, Name, NumberKind, Span, Stmt};

/// The chunk function. This shape declares no nested function.
const CHUNK_FUNCTION: u32 = 0;
/// One use: the returned name in the add. The other local, if any, is unused.
const NAME_USES: usize = 1;
/// The largest exact integer this seal treats as a finite bound.
const EXACT_INTEGER: u64 = 1 << 53;
/// Statement, add, name, and literal. The return contributes these four nodes.
const RETURN_NODES: u32 = 4;

/// One declared numeric local. The bits are the initialiser as binary64.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Declared {
    span: Span,
    bits: u64,
    binding: BindingId,
    negated: bool,
}

/// One sealed terminal add. The pins are the statement spans, the initialiser
/// bits, the addend bits, the operand order, the resolver roles and the budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    /// Declaration spans in source order, then the return span.
    pub(in super::super) lines: Vec<Span>,
    /// Initialisers, binary64 bits, in declaration order.
    pub(in super::super) initialisers: Vec<u64>,
    /// Index of the returned local in [`Self::initialisers`].
    pub(in super::super) returned: usize,
    /// The addend, binary64 bits. This is not the folded sum.
    pub(in super::super) addend: u64,
    /// `true` when the source order is `literal + name`.
    pub(in super::super) literal_on_left: bool,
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

/// A canonical decimal integer, or one unary minus of one. The flag records
/// which spelling the node count must charge.
fn numeric_initialiser(expr: &Expr) -> Option<(u64, bool)> {
    if let Some(bits) = canonical_integer(expr) {
        return Some((bits, false));
    }
    let value = super::negated_canonical_integer(expr)?;
    Some((value.to_bits(), true))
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

/// `name + literal` or `literal + name`. Both literals, both names, a call,
/// a field and any other operand fail the match.
fn add_of_name_and_literal(expr: &Expr) -> Option<(&Expr, u64, bool)> {
    let (left, right) = binary_add(expr)?;
    if let Some(bits) = canonical_integer(right)
        && matches!(left, Expr::Name { .. })
    {
        return Some((left, bits, false));
    }
    if let Some(bits) = canonical_integer(left)
        && matches!(right, Expr::Name { .. })
    {
        return Some((right, bits, true));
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
    let (bits, negated) = numeric_initialiser(initialiser)?;
    Some(Declared {
        span: stmt_span(stmt),
        bits,
        binding: binding(unit, &name.name)?,
        negated,
    })
}

/// Prove the exact chunk and pin the locals from the resolver, never from a
/// spelling-based guess.
pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let stmts = unit.chunk().body.stmts.as_slice();
    // One returned local, or that local plus one other numeric local.
    if stmts.len() != 2 && stmts.len() != 3 {
        return None;
    }
    let (return_stmt, earlier) = stmts.split_last()?;
    let declarations = earlier
        .iter()
        .map(|stmt| declared(unit, stmt))
        .collect::<Option<Vec<_>>>()?;
    if declarations.len() == 2 && declarations[0].binding == declarations[1].binding {
        return None;
    }
    let returned_expr = returned(return_stmt)?;
    let (name, addend, literal_on_left) = add_of_name_and_literal(returned_expr)?;
    let returned = declarations
        .iter()
        .position(|decl| role_use(unit, name, decl.binding))?;

    let resolution = unit.resolution();
    if resolution.bindings.len() != declarations.len() || resolution.uses.len() != NAME_USES {
        return None;
    }
    for decl in &declarations {
        let resolved = resolution.bindings.get(decl.binding)?;
        if resolved.function_id != CHUNK_FUNCTION
            || resolved.kind != resolve::BindingKind::Local
            || resolved.const_binding
        {
            return None;
        }
    }
    let ast_nodes = stmts.iter().map(count_stmt).sum::<u32>();
    // Plain declaration: statement + literal. Negated declaration: statement
    // + unary minus + literal. The return is statement + add + name + literal.
    // The comparison pins that walk; a walker change refuses the chunk.
    let expected_nodes = declarations
        .iter()
        .map(|decl| if decl.negated { 3 } else { 2 })
        .sum::<u32>()
        + RETURN_NODES;
    if ast_nodes != expected_nodes {
        return None;
    }
    let declared_count = u32::try_from(declarations.len()).unwrap_or(u32::MAX);
    Some(Witness {
        lines: declarations
            .iter()
            .map(|decl| decl.span)
            .chain(std::iter::once(stmt_span(return_stmt)))
            .collect(),
        initialisers: declarations.iter().map(|decl| decl.bits).collect(),
        returned,
        addend,
        literal_on_left,
        bindings: declarations.iter().map(|decl| decl.binding).collect(),
        // One block: the root chunk. No closure frame, no call site and no
        // host call. `ast_nodes` and `plan_nodes` are this seal's walk of the
        // admitted tree, not the shared block-shape walker; the ordinary plan
        // stays empty. `instructions` is one let per declaration, one let of
        // the add into the return slot, and one scalar return of that slot.
        // `locals` is those declaration slots plus the return slot. The
        // emitter independently re-checks both against the statements it
        // builds and the slots it allocates.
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
            ast_shape: "return of a numeric local plus an integer".into(),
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
    let callable = CallablePlan::ReturnLocalAdd(Box::new(witness));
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
