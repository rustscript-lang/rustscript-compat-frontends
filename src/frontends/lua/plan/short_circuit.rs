//! Literal `and`/`or` of one zero-argument call, with the call's side effect
//! counted in a captured field.
//!
//! Admitted, in this order and with no other statement:
//!
//! ```lua
//! local observed = {}
//! observed[1] = 0
//! local function bump()
//!   observed[1] = observed[1] + 1
//! end
//! local kept = <false|true|0|nil> <and|or> bump()
//! return observed[1]
//! ```
//!
//! Only `false` and `nil` are falsy. `0` is truthy, so `0 and` runs the call.
//! The emitter loads the left literal once, tests that slot against nil and
//! false, and puts `bump()` in exactly one branch. A skipped branch does not
//! contain the call. This is not Core's boolean `and`/`or`, and it is not a
//! coroutine.

use super::*;
use ast::{AssignTarget, BinOp, BinStep, Expr, NumberKind, Stmt, Suffix};
use resolve::BindingKind;

const SHAPE: &str = "short-circuit side effect";

/// Which literal gate the chunk uses. The emitter still tests the loaded
/// value; this only records the admitted spelling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum Gate {
    FalseAnd,
    TrueOr,
    ZeroAnd,
    NilOr,
}

impl Gate {
    pub(in super::super) fn runs_when_truthy(self) -> bool {
        matches!(self, Self::FalseAnd | Self::ZeroAnd)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) gate: Gate,
    pub(in super::super) lines: [ast::Span; 8],
    budget: Budget,
}

pub(super) fn derive(unit: &Unit<'_>, profile: &Profile) -> Option<Witness> {
    let [table_stmt, init_stmt, function_stmt, gate_stmt, ret_stmt] =
        unit.chunk().body.stmts.as_slice()
    else {
        return None;
    };

    let (observed, observed_name, table) = local_binding(unit, table_stmt)?;
    let Expr::Table { fields, .. } = table else {
        return None;
    };
    if !fields.is_empty() {
        return None;
    }

    let Stmt::Assign {
        targets, values, ..
    } = init_stmt
    else {
        return None;
    };
    let (
        [
            AssignTarget::Index {
                table: init_table,
                key: init_key,
                nav: false,
                ..
            },
        ],
        [init_value],
    ) = (targets.as_slice(), values.exprs.as_slice())
    else {
        return None;
    };
    let Expr::Name {
        name: init_name, ..
    } = init_table.as_ref()
    else {
        return None;
    };
    if init_name.bytes != observed_name.bytes
        || !is_integer(init_key, "1")
        || !is_integer(init_value, "0")
    {
        return None;
    }

    let (bump, bump_name, func) = local_function(unit, function_stmt)?;
    if !func.params.is_empty() || func.vararg || func.self_param {
        return None;
    }
    let [body_stmt] = func.body.stmts.as_slice() else {
        return None;
    };
    let Stmt::Assign {
        targets: body_targets,
        values: body_values,
        ..
    } = body_stmt
    else {
        return None;
    };
    let (
        [
            AssignTarget::Index {
                table: write_table,
                key: write_key,
                nav: false,
                ..
            },
        ],
        [body_value],
    ) = (body_targets.as_slice(), body_values.exprs.as_slice())
    else {
        return None;
    };
    let (read_name, read_key, increment) = read_plus_one(body_value)?;
    let Expr::Name {
        name: write_name, ..
    } = write_table.as_ref()
    else {
        return None;
    };
    if write_name.bytes != observed_name.bytes
        || read_name.bytes != observed_name.bytes
        || !is_integer(write_key, "1")
        || !is_integer(read_key, "1")
        || !is_integer(increment, "1")
    {
        return None;
    }

    let (kept, kept_name, gate_expr) = local_binding(unit, gate_stmt)?;
    let (gate, callee) = gate_of(gate_expr)?;
    if callee.bytes != bump_name.bytes {
        return None;
    }

    let Stmt::Return { values, .. } = ret_stmt else {
        return None;
    };
    let [ret_value] = values.exprs.as_slice() else {
        return None;
    };
    let (returned, ret_key) = index_read(ret_value)?;
    if returned.bytes != observed_name.bytes || !is_integer(ret_key, "1") {
        return None;
    }

    for name in [observed_name, bump_name, kept_name] {
        let spelling = std::str::from_utf8(&name.bytes).ok()?;
        if profile.is_builtin_spelling(spelling) {
            return None;
        }
    }
    let roles = [observed, bump, kept];
    if unit.resolution().bindings.len() != roles.len()
        || roles
            .iter()
            .enumerate()
            .any(|(index, binding)| roles[..index].contains(binding))
    {
        return None;
    }
    let child = unit.use_at(write_table.span())?.function_id;
    if unit.resolution().bindings[observed].function_id != 0
        || unit.resolution().bindings[bump].function_id != 0
        || unit.resolution().bindings[kept].function_id != 0
        || child == 0
        || unit.resolution().uses.len() != 5
        || !used_in(unit, init_name.span, observed, 0)
        || !used_in(unit, read_name.span, observed, child)
        || !used_in(unit, write_table.span(), observed, child)
        || !used_in(unit, callee.span, bump, 0)
        || !used_in(unit, returned.span, observed, 0)
    {
        return None;
    }

    let mut ast_shape = Vec::new();
    // The shared walker counts a local function as one statement and does not
    // enter its body. `derive` already pinned that body to one increment.
    ast_block_shape(&unit.chunk().body, &mut ast_shape);
    let ast_nodes = u32::try_from(counted_nodes(&ast_shape)).unwrap_or(u32::MAX);
    Some(Witness {
        gate,
        lines: [
            table.span(),
            stmt_span(init_stmt),
            stmt_span(function_stmt),
            stmt_span(body_stmt),
            read_name.span,
            stmt_span(gate_stmt),
            stmt_span(ret_stmt),
            ret_key.span(),
        ],
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 2,
            bindings: 3,
            call_sites: 1,
            // New table, initializer write, body read, body write, returned read.
            host_calls: 5,
            ast_nodes,
            plan_nodes: ast_nodes,
            // Seven root statements (table, initializer write, closure, one
            // load of the left literal, the null slot that receives the call,
            // the branch, and the returned read), plus the increment inside
            // the closure and the one call inside the taken branch.
            instructions: 9,
            // observed, bump, gate, initializer discard, call discard, capture,
            // child discard.
            locals: 7,
        },
    })
}

pub(super) fn seal(
    unit: &Unit<'_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    witness: Witness,
) -> Result<PlannedUnit, PlanError> {
    if derive(unit, profile).as_ref() != Some(&witness) {
        return Err(refusal(unit, Phase::Plan));
    }
    let planned = calls(unit, &witness, catalog, profile, Phase::Plan)?;
    let mut planner = Planner::new(unit, catalog, profile, 0);
    planner.budget = witness.budget;
    planner.calls = planned;
    let draft = planner.into_draft(BlockPlan {
        span: unit.chunk().body.span,
        stmts: vec![],
    });
    let callable = CallablePlan::ShortCircuit(Box::new(witness));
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

impl Witness {
    pub(super) fn validate(
        &self,
        unit: &Unit<'_>,
        catalog: &HostApiCatalog,
        profile: &Profile,
        draft: &PlanDraft<'_>,
        next: &mut usize,
    ) -> Result<(), PlanError> {
        let expected = derive(unit, profile).ok_or_else(|| refusal(unit, Phase::Validate))?;
        let expected_calls = calls(unit, &expected, catalog, profile, Phase::Validate)?;
        if self != &expected
            || draft.calls != expected_calls
            || draft.budget != expected.budget
            || !draft.chunk.stmts.is_empty()
            || !draft.bindings.is_empty()
            || !draft.sites.is_empty()
        {
            return Err(refusal(unit, Phase::Validate));
        }
        for call in expected_calls {
            let op = match call.origin {
                HostOrigin::Compiler(op) => op,
                _ => return Err(refusal(unit, Phase::Validate)),
            };
            mark_call(
                unit,
                draft,
                next,
                call.id,
                HostOrigin::Compiler(op),
                call.span,
            )?;
        }
        validate_imports_with(unit, catalog, profile, draft, &[])
    }
}

fn calls(
    unit: &Unit<'_>,
    witness: &Witness,
    catalog: &HostApiCatalog,
    profile: &Profile,
    phase: Phase,
) -> Result<Vec<HostCallPlan>, PlanError> {
    planned_calls(
        unit,
        vec![
            (CompilerOp::NewTable, witness.lines[0]),
            (CompilerOp::SetEdge, witness.lines[1]),
            (CompilerOp::ReadNumber, witness.lines[4]),
            (CompilerOp::SetEdge, witness.lines[3]),
            (CompilerOp::ReadNumber, witness.lines[7]),
        ],
        catalog,
        profile,
        phase,
    )
}

fn planned_calls(
    unit: &Unit<'_>,
    planned: Vec<(CompilerOp, ast::Span)>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    phase: Phase,
) -> Result<Vec<HostCallPlan>, PlanError> {
    planned
        .into_iter()
        .enumerate()
        .map(|(id, (op, span))| {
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
            let target = match_target_spec(catalog, spec, spec.name, span, position, phase)?;
            Ok(HostCallPlan {
                id: id as HostCallId,
                span,
                line: position.line,
                column: position.column,
                origin: HostOrigin::Compiler(op),
                target,
            })
        })
        .collect()
}

fn refusal(unit: &Unit<'_>, phase: Phase) -> PlanError {
    error(
        unit,
        phase,
        unit.chunk().body.span,
        PlanErrorKind::ShapeMismatch {
            ast_shape: SHAPE.into(),
            plan_shape: "different statement, binding or exact call".into(),
        },
    )
}

fn gate_of(expr: &Expr) -> Option<(Gate, &ast::Name)> {
    let Expr::BinaryChain { base, steps, .. } = expr else {
        return None;
    };
    let [BinStep { op, expr: right }] = steps.as_slice() else {
        return None;
    };
    let (callee, args) = direct_call(right)?;
    if !args.is_empty() {
        return None;
    }
    let gate = match (base.as_ref(), op) {
        (Expr::Bool { value: false, .. }, BinOp::And) => Gate::FalseAnd,
        (Expr::Bool { value: true, .. }, BinOp::Or) => Gate::TrueOr,
        (
            Expr::Number {
                raw,
                kind: NumberKind::Integer,
                ..
            },
            BinOp::And,
        ) if raw == "0" => Gate::ZeroAnd,
        (Expr::Nil { .. }, BinOp::Or) => Gate::NilOr,
        _ => return None,
    };
    Some((gate, callee))
}

fn read_plus_one(expr: &Expr) -> Option<(&ast::Name, &Expr, &Expr)> {
    let Expr::BinaryChain { base, steps, .. } = expr else {
        return None;
    };
    let [
        BinStep {
            op: BinOp::Add,
            expr: increment,
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    let (name, key) = index_read(base)?;
    Some((name, key, increment))
}

fn index_read(expr: &Expr) -> Option<(&ast::Name, &Expr)> {
    let Expr::SuffixChain { base, steps, .. } = expr else {
        return None;
    };
    let Expr::Name { name, .. } = base.as_ref() else {
        return None;
    };
    let [
        Suffix::Index {
            key, nav: false, ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    Some((name, key))
}

fn direct_call(expr: &Expr) -> Option<(&ast::Name, &[Expr])> {
    let Expr::SuffixChain { base, steps, .. } = expr else {
        return None;
    };
    let Expr::Name { name, .. } = base.as_ref() else {
        return None;
    };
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
    Some((name, &list.exprs))
}

fn is_integer(expr: &Expr, raw: &str) -> bool {
    matches!(
        expr,
        Expr::Number {
            raw: found,
            kind: NumberKind::Integer,
            ..
        } if found == raw
    )
}

fn local_binding<'a>(
    unit: &Unit<'_>,
    stmt: &'a Stmt,
) -> Option<(BindingId, &'a ast::Name, &'a Expr)> {
    let Stmt::Local { names, values, .. } = stmt else {
        return None;
    };
    let ([name], [value]) = (names.as_slice(), values.exprs.as_slice()) else {
        return None;
    };
    if name.const_binding {
        return None;
    }
    let binding = declaration(unit, &name.name, BindingKind::Local)?;
    Some((binding, &name.name, value))
}

fn local_function<'a>(
    unit: &Unit<'_>,
    stmt: &'a Stmt,
) -> Option<(BindingId, &'a ast::Name, &'a ast::FuncBody)> {
    let Stmt::LocalFunction {
        name,
        const_binding: false,
        func,
        ..
    } = stmt
    else {
        return None;
    };
    let binding = declaration(unit, name, BindingKind::Function)?;
    Some((binding, name, func))
}

fn declaration(unit: &Unit<'_>, name: &ast::Name, kind: BindingKind) -> Option<BindingId> {
    unit.resolution().bindings.iter().position(|binding| {
        binding.span == name.span
            && binding.name == name.bytes
            && binding.kind == kind
            && !binding.const_binding
    })
}

fn used_in(unit: &Unit<'_>, span: ast::Span, binding: BindingId, function: u32) -> bool {
    unit.use_at(span)
        .is_some_and(|site| site.binding == Some(binding) && site.function_id == function)
}
