//! Terminal assignment of one proven string local concatenated with itself.
//!
//! `local s = "ab"; s = s .. s; return s` is four uses of one binding: the
//! assignment target, both operands and the returned name. The declaration is
//! the binding, not a fifth use. The right operand is that same binding, not
//! another local and not a literal, so the literal and two-local seals cannot
//! own this chunk. Concatenation is not swapped: a right-hand copy of the
//! target with a different left operand stays out.
//!
//! The admitted value is one host `concat_strings` of the declared slot with
//! itself. The result is stored back into that slot. The last statement reads
//! the slot. Neither the concatenation nor the final read is folded.

use super::*;
use ast::{AssignTarget, BinOp, Expr, Name, Span, Stmt};

/// The chunk function. This shape declares no nested function.
const CHUNK_FUNCTION: u32 = 0;
/// Assignment target, both operands, and the returned name.
const NAME_USES: usize = 4;
/// Exactly one operand declaration. A second local is a different chunk.
const DECLARATIONS: usize = 1;
/// Statement plus the canonical string initialiser.
const DECLARATION_NODES: u32 = 2;
/// Statement, target name, concatenation, and the two operand names.
const ASSIGN_NODES: u32 = 5;
/// Statement plus the returned name.
const RETURN_NODES: u32 = 2;
/// The declaration let, the store of the concatenation back into that slot,
/// and the terminal read of that slot.
const EMITTED_STATEMENTS: u32 = 3;
/// The one declaration slot. The concatenation is stored back into it.
const EMITTED_LOCALS: u32 = 1;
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

/// One sealed self-concatenation. The pins are the statement spans, the
/// initialiser text, the resolver role and the budget. The concatenation is
/// not stored here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    /// Declaration span, assignment span, then the return.
    pub(in super::super) lines: Vec<Span>,
    /// The declared literal. This is not the concatenated result.
    pub(in super::super) text: String,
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

/// A canonical short string: UTF-8 bytes whose source is that text between one
/// pair of matching quotes, with no escape. A long string, an escape and a
/// parenthesised literal are not this spelling.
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

fn within_bound(text: &str) -> bool {
    text.len().saturating_mul(2) <= super::super::host_owner::CONCAT_MAX_BYTES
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

/// One `..` of one name with itself. A literal, a different name, parentheses,
/// another operator and a nested concatenation fail the match.
fn concat_of_one_name(expr: &Expr) -> Option<(Span, Span)> {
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
    let text = canonical_string(unit, initialiser)?;
    if !within_bound(&text) {
        return None;
    }
    Some(Declared {
        span: stmt_span(stmt),
        text,
        binding: binding(unit, &name.name)?,
        name: name.name.bytes.clone(),
    })
}

/// One assignment to the binding whose value is exactly one concatenation of
/// that binding with itself.
fn assigned(unit: &Unit<'_>, stmt: &Stmt, role: BindingId) -> Option<()> {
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
    let (left, right) = concat_of_one_name(value)?;
    if !role_use(unit, left, role) || !role_use(unit, right, role) {
        return None;
    }
    Some(())
}

/// Prove the exact chunk and pin the local from the resolver, never from a
/// spelling-based guess. `None` leaves the chunk to the seals above and then
/// to the ordinary planner.
pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let stmts = unit.chunk().body.stmts.as_slice();
    // One declaration, the concatenation assignment, and the terminal return.
    // A fourth statement, including an `if` before a trailing return, is a
    // different chunk. The frozen empty-then pins are that other shape.
    if stmts.len() != DECLARATIONS + 2 {
        return None;
    }
    let [declaration, assignment, return_stmt] = stmts else {
        return None;
    };
    let declared = declared(unit, declaration)?;
    assigned(unit, assignment, declared.binding)?;
    let returned = returned_name(return_stmt)?;
    if !role_use(unit, returned, declared.binding) {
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
        || resolved.name != declared.name
    {
        return None;
    }
    let ast_nodes = stmts.iter().map(count_stmt).sum::<u32>();
    let expected_nodes = DECLARATION_NODES
        .saturating_add(ASSIGN_NODES)
        .saturating_add(RETURN_NODES);
    if ast_nodes != expected_nodes {
        return None;
    }
    Some(Witness {
        lines: vec![declared.span, stmt_span(assignment), stmt_span(return_stmt)],
        text: declared.text,
        binding: declared.binding,
        // One block: the root chunk. No closure frame and no call site. One
        // host call: the concatenation. `ast_nodes` and `plan_nodes` are this
        // seal's walk of the admitted tree, not the shared block-shape walker;
        // the ordinary plan stays empty. `instructions` is the three statements
        // the emitter builds. `locals` is the one declaration slot. The
        // concatenation is stored back into that slot, not into a fresh slot.
        // The emitter re-checks both against the statements it builds and the
        // slots it allocates; `finish` checks them again. The concatenation is
        // not folded, and the final read is not folded.
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 1,
            bindings: u32::try_from(DECLARATIONS).unwrap_or(u32::MAX),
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
            ast_shape: "assignment of one string local concatenated with itself".into(),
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
        let call = concat_call(unit, expected.lines[1], catalog, profile, phase)?;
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
    let call = concat_call(unit, witness.lines[1], catalog, profile, Phase::Plan)?;
    let limit = profile.caps.collection_roots.min(S1A_ROOT_SLOTS);
    let mut planner = Planner::new(unit, catalog, profile, limit);
    planner.budget = witness.budget;
    planner.calls = vec![call];
    let draft = planner.into_draft(BlockPlan {
        span: unit.chunk().body.span,
        stmts: vec![],
    });
    let callable = CallablePlan::TerminalLocalSelfConcatAssign(Box::new(witness));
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
