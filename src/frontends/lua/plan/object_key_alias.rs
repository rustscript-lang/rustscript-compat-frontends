//! Object-key alias rewrite.
//!
//! The admitted chunk declares four empty tables, then aliases the second.
//! It writes a string through that alias as the key, writes another string
//! through the third table, and returns unshadowed `rawget` of the owner and
//! the original table. The alias slot is a copy of the original table, so the
//! write and the read name the same identity. A numeric alias write, a
//! receiver alias, and any other local alias stay with the ordinary planner.
//! A visible lexical `_ENV` among the five locals also stays there: `rawget`
//! would then be `_ENV.rawget`, not the implicit root builtin.

use super::exec_literal::return_span;
use super::*;
use ast::{AssignTarget, Expr, LocalName, Span, Stmt, Suffix};

const HOST_CALLS: u32 = 8;
const INSTRUCTIONS: u32 = 8;
const LOCALS: u32 = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) line: Span,
    pub(in super::super) written: String,
    pub(in super::super) other_value: String,
    owner: Span,
    original: Span,
    other: Span,
    absent: Span,
    alias_write: Span,
    other_write: Span,
    read: Span,
    pub(super) budget: Budget,
}

fn name_bytes(expr: &Expr) -> Option<&[u8]> {
    match expr {
        Expr::Name { name, .. } => Some(name.bytes.as_slice()),
        _ => None,
    }
}

fn name_is(expr: &Expr, bytes: &[u8]) -> bool {
    name_bytes(expr) == Some(bytes)
}

fn empty_table(stmt: &Stmt) -> Option<(&[u8], Span)> {
    let Stmt::Local { names, values, .. } = stmt else {
        return None;
    };
    let [
        LocalName {
            name,
            const_binding: false,
        },
    ] = names.as_slice()
    else {
        return None;
    };
    let [Expr::Table { span, fields }] = values.exprs.as_slice() else {
        return None;
    };
    if !fields.is_empty() || name.bytes.is_empty() {
        return None;
    }
    Some((name.bytes.as_slice(), *span))
}

fn distinct(names: &[&[u8]]) -> bool {
    names
        .iter()
        .enumerate()
        .all(|(index, name)| !name.is_empty() && !names[..index].contains(name))
}

fn object_write<'a>(stmt: &'a Stmt, owner: &[u8], key: &[u8]) -> Option<(&'a Span, String)> {
    let Stmt::Assign {
        targets,
        values,
        span,
        ..
    } = stmt
    else {
        return None;
    };
    let [
        AssignTarget::Index {
            table,
            key: index,
            nav: false,
            ..
        },
    ] = targets.as_slice()
    else {
        return None;
    };
    if !name_is(table, owner) || !name_is(index, key) {
        return None;
    }
    let [Expr::String { bytes, .. }] = values.exprs.as_slice() else {
        return None;
    };
    let text = std::str::from_utf8(bytes).ok()?;
    Some((span, text.to_string()))
}

fn unbound_rawget<'a>(
    unit: &Unit<'a>,
    expr: &'a Expr,
    owner: &[u8],
    original: &[u8],
) -> Option<&'a Span> {
    let Expr::SuffixChain { span, base, steps } = expr else {
        return None;
    };
    let Expr::Name { name, .. } = base.as_ref() else {
        return None;
    };
    if name.bytes.as_slice() != b"rawget" {
        return None;
    }
    let site = unit.use_at(name.span)?;
    // Lua 5.2 looks `rawget` up as a free name in the lexically visible
    // environment. A local binding, a nested function, or a visible `_ENV`
    // selects a different callable and leaves this seal.
    if site.binding.is_some() || site.function_id != 0 {
        return None;
    }
    if !has_no_visible_env(unit.resolution(), name.span, site.function_id) {
        return None;
    }
    let [
        Suffix::Call {
            args: ast::Args::List(list),
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    let [left, right] = list.exprs.as_slice() else {
        return None;
    };
    if !name_is(left, owner) || !name_is(right, original) {
        return None;
    }
    Some(span)
}

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let [
        owner_stmt,
        original_stmt,
        other_stmt,
        absent_stmt,
        alias_stmt,
        alias_write_stmt,
        other_write_stmt,
        returned,
    ] = unit.chunk().body.stmts.as_slice()
    else {
        return None;
    };
    let (owner_name, owner) = empty_table(owner_stmt)?;
    let (original_name, original) = empty_table(original_stmt)?;
    let (other_name, other) = empty_table(other_stmt)?;
    let (_absent_name, absent) = empty_table(absent_stmt)?;
    let Stmt::Local { names, values, .. } = alias_stmt else {
        return None;
    };
    let [
        LocalName {
            name: alias_name,
            const_binding: false,
        },
    ] = names.as_slice()
    else {
        return None;
    };
    let [alias_init] = values.exprs.as_slice() else {
        return None;
    };
    if !name_is(alias_init, original_name) || alias_name.bytes.as_slice() == original_name {
        return None;
    }
    if !distinct(&[
        owner_name,
        original_name,
        other_name,
        _absent_name,
        alias_name.bytes.as_slice(),
    ]) {
        return None;
    }
    let (alias_write, written) = object_write(alias_write_stmt, owner_name, &alias_name.bytes)?;
    let (other_write, other_value) = object_write(other_write_stmt, owner_name, other_name)?;
    let Stmt::Return { values, .. } = returned else {
        return None;
    };
    let [returned_expr] = values.exprs.as_slice() else {
        return None;
    };
    let read = unbound_rawget(unit, returned_expr, owner_name, original_name)?;
    // Five locals, five names, four empty tables, one alias name, two assigns,
    // two index targets, two receivers, two keys, two strings, one return,
    // one call chain, one callee, one call step, and two arguments.
    let ast_nodes = 31;
    Some(Witness {
        line: return_span(returned),
        written,
        other_value,
        owner,
        original,
        other,
        absent,
        alias_write: *alias_write,
        other_write: *other_write,
        read: *read,
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 1,
            bindings: LOCALS,
            call_sites: 1,
            host_calls: HOST_CALLS,
            ast_nodes,
            plan_nodes: ast_nodes,
            instructions: INSTRUCTIONS,
            locals: LOCALS,
        },
    })
}

fn refusal(unit: &Unit<'_>, phase: Phase) -> PlanError {
    error(
        unit,
        phase,
        unit.chunk().body.span,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "object-key alias write visible through the original table".into(),
            plan_shape: "different witness".into(),
        },
    )
}

fn host_call(
    unit: &Unit<'_>,
    span: Span,
    id: HostCallId,
    op: CompilerOp,
    catalog: &HostApiCatalog,
    profile: &Profile,
    phase: Phase,
) -> Result<HostCallPlan, PlanError> {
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
        id,
        span,
        line: position.line,
        column: position.column,
        origin: HostOrigin::Compiler(op),
        target,
    })
}

fn calls(
    unit: &Unit<'_>,
    witness: &Witness,
    catalog: &HostApiCatalog,
    profile: &Profile,
    phase: Phase,
) -> Result<Vec<HostCallPlan>, PlanError> {
    Ok(vec![
        host_call(
            unit,
            witness.owner,
            0,
            CompilerOp::NewTable,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.original,
            1,
            CompilerOp::NewTable,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.other,
            2,
            CompilerOp::NewTable,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.absent,
            3,
            CompilerOp::NewTable,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.alias_write,
            4,
            CompilerOp::SetEdge,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.other_write,
            5,
            CompilerOp::SetEdge,
            catalog,
            profile,
            phase,
        )?,
        // Same host import as object-key rawget. The key is a table value.
        host_call(
            unit,
            witness.read,
            6,
            CompilerOp::ReadPackedText,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.line,
            7,
            CompilerOp::ReturnScalar,
            catalog,
            profile,
            phase,
        )?,
    ])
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
        if self != &expected
            || draft.budget != expected.budget
            || !draft.chunk.stmts.is_empty()
            || !draft.sites.is_empty()
        {
            return Err(refusal(unit, phase));
        }
        let expected_calls = calls(unit, &expected, catalog, profile, phase)?;
        if draft.calls != expected_calls {
            return Err(refusal(unit, phase));
        }
        for call in &expected_calls {
            mark_call(unit, draft, next, call.id, call.origin, call.span)?;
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
    planner.calls = calls(unit, &witness, catalog, profile, Phase::Plan)?;
    let draft = planner.into_draft(BlockPlan {
        span: unit.chunk().body.span,
        stmts: vec![],
    });
    let callable = CallablePlan::ObjectKeyAlias(Box::new(witness));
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
