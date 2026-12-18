//! Terminal assignment of one proven string local concatenated with another.
//!
//! `local s = "ab"; local t = "cd"; s = s .. t; return s` is four uses of two
//! bindings: the assignment target, the left operand and the returned name are
//! the first binding, and the right operand is the second. Concatenation is
//! not swapped. `s = t .. s` is a different chunk and stays refused. A literal
//! right operand belongs to the literal seal. A self-concatenation belongs to
//! the self seal. A return of `s .. t` with no assignment stays with the
//! ordinary planner.

use super::*;
use ast::{AssignTarget, BinOp, Expr, Name, Span, Stmt};

/// The chunk function. This shape declares no nested function.
const CHUNK_FUNCTION: u32 = 0;
/// Assignment target, left operand, right operand, and the returned name.
const NAME_USES: usize = 4;
/// Exactly the two operand declarations. A third local is a different chunk.
const DECLARATIONS: usize = 2;
/// Statement plus the canonical string initialiser.
const DECLARATION_NODES: u32 = 2;
/// Statement, target name, concatenation, left name, and right name.
const ASSIGN_NODES: u32 = 5;
/// Statement plus the returned name.
const RETURN_NODES: u32 = 2;
/// Two declaration lets, the store back into the left slot, and the terminal read.
const EMITTED_STATEMENTS: u32 = 4;
/// The two declaration slots. The concatenation is stored back into the left slot.
const EMITTED_LOCALS: u32 = 2;
/// The only host call. Import order follows this id.
const CONCAT_CALL: HostCallId = 0;

/// One declared string local. The text is the initialiser, not the concatenation.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Declared {
    span: Span,
    text: String,
    binding: BindingId,
    name: Vec<u8>,
}

/// One sealed concatenation of the first local and the second. The pins are
/// the statement spans, the initialiser texts, the resolver roles and the budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    /// Declaration spans in source order, the assignment span, then the return.
    pub(in super::super) lines: Vec<Span>,
    /// Initialisers in declaration order. The first is the left operand and
    /// the second is the right operand. These are not the concatenated result.
    pub(in super::super) texts: Vec<String>,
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

fn canonical_string(unit: &Unit<'_>, expr: &Expr) -> Option<String> {
    let Expr::String { span, bytes } = expr else {
        return None;
    };
    let value = std::str::from_utf8(bytes).ok()?;
    let source = unit.text(*span).as_bytes();
    let quoted = |quote: u8| {
        let mut rendered = Vec::with_capacity(value.len().saturating_add(2));
        rendered.push(quote);
        rendered.extend(value.as_bytes());
        rendered.push(quote);
        rendered
    };
    if source == quoted(b'"') || source == quoted(b'\'') {
        Some(value.to_string())
    } else {
        None
    }
}

fn within_bound(left: &str, right: &str) -> bool {
    left.len().saturating_add(right.len()) <= super::super::host_owner::CONCAT_MAX_BYTES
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

/// One `..` of two names. A literal, parentheses, another operator and a nested
/// concatenation fail the match. The spans are the left name and the right name.
fn concat_of_two_names(expr: &Expr) -> Option<(Span, Span)> {
    let Expr::Binary {
        op: BinOp::Concat,
        left,
        right,
        ..
    } = expr
    else {
        return None;
    };
    let Expr::Name { span: left, .. } = left.as_ref() else {
        return None;
    };
    let Expr::Name { span: right, .. } = right.as_ref() else {
        return None;
    };
    Some((*left, *right))
}

fn count_expr(expr: &Expr) -> u32 {
    match expr {
        Expr::Name { .. } | Expr::String { .. } => 1,
        Expr::Binary { left, right, .. } => 1 + count_expr(left) + count_expr(right),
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
        text: canonical_string(unit, initialiser)?,
        binding: binding(unit, &name.name)?,
        name: name.name.bytes.clone(),
    })
}

/// One assignment to the first binding whose value is exactly one concatenation
/// of that binding with the second binding. The operands are not swapped.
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
    let (operand_left, operand_right) = concat_of_two_names(value)?;
    if !role_use(unit, operand_left, left) || !role_use(unit, operand_right, right) {
        return None;
    }
    Some(())
}

/// Prove the exact chunk. `None` leaves it to the seals above and then to the
/// ordinary planner.
pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let stmts = unit.chunk().body.stmts.as_slice();
    // Two operand declarations, the concatenation assignment, and the terminal
    // return. A fifth statement is a different chunk.
    if stmts.len() != DECLARATIONS + 2 {
        return None;
    }
    let [left_stmt, right_stmt, assignment, return_stmt] = stmts else {
        return None;
    };
    let left = declared(unit, left_stmt)?;
    let right = declared(unit, right_stmt)?;
    if left.binding == right.binding
        || left.name == right.name
        || !within_bound(&left.text, &right.text)
    {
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
        texts: vec![left.text, right.text],
        left: left.binding,
        right: right.binding,
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 1,
            bindings: declared_count,
            call_sites: 0,
            host_calls: 1,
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
            ast_shape: "assignment of one string local concatenated with another".into(),
            plan_shape: "different witness".into(),
        },
    )
}

fn concat_call(
    unit: &Unit<'_>,
    span: Span,
    catalog: &HostApiCatalog,
    profile: &Profile,
    phase: Phase,
) -> Result<HostCallPlan, PlanError> {
    let op = CompilerOp::ConcatStrings;
    let spec = profile.compiler_op(op).ok_or_else(|| {
        error(
            unit,
            phase,
            span,
            PlanErrorKind::MissingCatalogEntry {
                name: op.name().into(),
            },
        )
    })?;
    let position = diagnostic_position(unit, span);
    let target = resolve_target(catalog, profile, spec.name, span, position)?;
    Ok(HostCallPlan {
        id: CONCAT_CALL,
        span,
        line: position.line,
        column: position.column,
        origin: HostOrigin::Compiler(op),
        target,
    })
}

impl Witness {
    pub(super) fn validate(
        &self,
        unit: &Unit<'_>,
        catalog: &HostApiCatalog,
        profile: &Profile,
        draft: &PlanDraft<'_>,
        next: &mut usize,
    ) -> Result<(), PlanError> {
        let phase = Phase::Validate;
        let expected = derive(unit).ok_or_else(|| refusal(unit, phase))?;
        let call = concat_call(unit, expected.lines[2], catalog, profile, phase)?;
        if *self != expected
            || draft.budget != expected.budget
            || !draft.chunk.stmts.is_empty()
            || !draft.bindings.is_empty()
            || !draft.sites.is_empty()
            || draft.calls.as_slice() != [call.clone()]
        {
            return Err(refusal(unit, phase));
        }
        mark_call(
            unit,
            draft,
            next,
            call.id,
            HostOrigin::Compiler(CompilerOp::ConcatStrings),
            call.span,
        )?;
        validate_imports(unit, catalog, profile, draft)
    }
}

pub(super) fn seal(
    unit: &Unit<'_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    witness: Witness,
) -> Result<PlannedUnit, PlanError> {
    let call = concat_call(unit, witness.lines[2], catalog, profile, Phase::Plan)?;
    let limit = profile.caps.collection_roots.min(S1A_ROOT_SLOTS);
    let mut planner = Planner::new(unit, catalog, profile, limit);
    planner.budget = witness.budget;
    planner.calls = vec![call];
    let draft = planner.into_draft(BlockPlan {
        span: unit.chunk().body.span,
        stmts: vec![],
    });
    let callable = CallablePlan::TerminalTwoLocalConcatAssign(Box::new(witness));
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
