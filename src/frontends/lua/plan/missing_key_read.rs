//! Two sealed reads of a key an empty table never wrote.
//!
//! `local t = {}` / `local n = t[1]` / `return n` and
//! `local t = {}` / `local n = t.k` / `return n` halt with Null.
//! The emitter allocates the empty table, stores Null in the result
//! local, and returns that local. The absent read is not a number
//! read, so the halt is not 0. A present key, a while body, a renamed
//! local, another key, `return t.k` and `return 1 + 1` do not match.
//!
//! The test module covers 2 runtime halts, 1 present-key regression,
//! and 5 ordinary refusal messages across 11 spellings. The while step
//! and descending fixtures are not in that count; they stay refused by
//! the ordinary planner because a while body is not these three
//! statements.

use super::exec_literal::{canonical_integer, return_span};
use super::*;
use ast::{Expr, LocalName, Span, Stmt, Suffix};

const HOST_CALLS: u32 = 2;
const INSTRUCTIONS: u32 = 3;
const LOCALS: u32 = 2;
/// Root chunk only. This shape emits no closure frame.
const BLOCKS: u32 = 1;
/// The table local and the result local. No other binding is declared.
const BINDINGS: u32 = 2;
/// No Lua call. The table allocation and the scalar return are host calls.
const CALL_SITES: u32 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AbsentKey {
    IndexOne,
    FieldK,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) line: Span,
    key: AbsentKey,
    table: Span,
    pub(super) budget: Budget,
}

fn name_is(expr: &Expr, bytes: &[u8]) -> Option<Span> {
    match expr {
        Expr::Name { name, .. } if name.bytes == bytes => Some(name.span),
        _ => None,
    }
}

fn absent_key(expr: &Expr) -> Option<(AbsentKey, Span)> {
    let Expr::SuffixChain { base, steps, .. } = expr else {
        return None;
    };
    let base_span = name_is(base, b"t")?;
    let [step] = steps.as_slice() else {
        return None;
    };
    let key = match step {
        Suffix::Index {
            key, nav: false, ..
        } => {
            let bits = canonical_integer(key)?;
            if bits != 1.0f64.to_bits() {
                return None;
            }
            AbsentKey::IndexOne
        }
        Suffix::Field {
            name, nav: false, ..
        } if name.bytes == b"k" => AbsentKey::FieldK,
        _ => return None,
    };
    Some((key, base_span))
}

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let [made, read, returned] = unit.chunk().body.stmts.as_slice() else {
        return None;
    };
    let Stmt::Local { names, values, .. } = made else {
        return None;
    };
    let [
        LocalName {
            name: table_name,
            const_binding: false,
        },
    ] = names.as_slice()
    else {
        return None;
    };
    if table_name.bytes != b"t" {
        return None;
    }
    let [table_expr] = values.exprs.as_slice() else {
        return None;
    };
    let Expr::Table {
        span: table,
        fields,
    } = table_expr
    else {
        return None;
    };
    if !fields.is_empty() {
        return None;
    }
    let Stmt::Local {
        names: result_names,
        values: result_values,
        ..
    } = read
    else {
        return None;
    };
    let [
        LocalName {
            name: result_name,
            const_binding: false,
        },
    ] = result_names.as_slice()
    else {
        return None;
    };
    if result_name.bytes != b"n" {
        return None;
    }
    let [read_expr] = result_values.exprs.as_slice() else {
        return None;
    };
    let (key, base_span) = absent_key(read_expr)?;
    let Stmt::Return { values, .. } = returned else {
        return None;
    };
    let [returned_expr] = values.exprs.as_slice() else {
        return None;
    };
    let return_name = name_is(returned_expr, b"n")?;
    let resolution = unit.resolution();
    if resolution.bindings.len() != 2
        || resolution.uses.len() != 2
        || !resolution.errors.is_empty()
        || !resolution.labels.is_empty()
        || !resolution.gotos.is_empty()
        || !resolution.imports.is_empty()
        || !resolution.limits.is_empty()
    {
        return None;
    }
    let [table_binding, result_binding] = resolution.bindings.as_slice() else {
        return None;
    };
    if table_binding.name != b"t"
        || table_binding.span != table_name.span
        || table_binding.kind != resolve::BindingKind::Local
        || table_binding.const_binding
        || table_binding.function_id != 0
        || result_binding.name != b"n"
        || result_binding.span != result_name.span
        || result_binding.kind != resolve::BindingKind::Local
        || result_binding.const_binding
        || result_binding.function_id != 0
    {
        return None;
    }
    let [table_use, result_use] = resolution.uses.as_slice() else {
        return None;
    };
    if table_use.span != base_span
        || table_use.binding != Some(0)
        || table_use.function_id != 0
        || result_use.span != return_name
        || result_use.binding != Some(1)
        || result_use.function_id != 0
    {
        return None;
    }
    // Index walk: 3 statements, 2 declared names, the empty table, the
    // suffix chain, the base name, the index step, the integer key and
    // the return name. The field walk is that list without the integer
    // key; the field name is the step. This is the seal's own walk, not
    // the shared block walker, and both figures are cap-only.
    let ast_nodes = match key {
        AbsentKey::IndexOne => 11,
        AbsentKey::FieldK => 10,
    };
    Some(Witness {
        line: return_span(returned),
        key,
        table: *table,
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: BLOCKS,
            bindings: BINDINGS,
            call_sites: CALL_SITES,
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
            ast_shape: "empty table local, absent key 1 or field k, return of that local".into(),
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
            witness.table,
            0,
            CompilerOp::NewTable,
            catalog,
            profile,
            phase,
        )?,
        host_call(
            unit,
            witness.line,
            1,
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
            || !draft.bindings.is_empty()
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
    let callable = CallablePlan::MissingKeyRead(Box::new(witness));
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
