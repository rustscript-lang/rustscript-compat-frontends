//! Sealed source subset for the Lua 5.2 table iteration callbacks.
use super::super::host_owner::table_iteration as hosts;
use super::zero_arg_collect::direct_call_parts;
use super::*;
use ast::{AssignTarget, BinOp, Expr, Field, Name, Span, Stmt, Suffix};

pub(in super::super) const MAX_WRITES: usize = 8;
pub(in super::super) const MAX_CLAUSES: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) enum Number {
    Literal(u64),
    Read(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Clause {
    pub(in super::super) control: u64,
    pub(in super::super) next: u64,
    pub(in super::super) value: Number,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) lines: [Span; 9],
    pub(in super::super) writes: Vec<(u64, Option<u64>, Span)>,
    pub(in super::super) clauses: Vec<Clause>,
    pub(in super::super) terminal: u64,
    pub(in super::super) initial: u64,
    pub(in super::super) sum: u64,
    pub(in super::super) sum_keys: bool,
    pub(in super::super) kind: hosts::Kind,
    pub(in super::super) collect: bool,
    roles: [BindingId; 10],
    budget: Budget,
}

fn binding(unit: &Unit<'_>, name: &Name, kind: resolve::BindingKind) -> Option<BindingId> {
    unit.resolution().bindings.iter().position(|b| {
        b.span == name.span && b.kind == kind && !b.const_binding && b.name != b"_ENV"
    })
}

fn var(unit: &Unit<'_>, e: &Expr, role: BindingId) -> bool {
    matches!(e, Expr::Name { .. })
        && unit
            .use_at(e.span())
            .is_some_and(|u| u.binding == Some(role))
}

fn local<'a>(unit: &Unit<'_>, s: &'a Stmt) -> Option<(BindingId, &'a Expr)> {
    let Stmt::Local { names, values, .. } = s else {
        return None;
    };
    let ([name], [value]) = (names.as_slice(), values.exprs.as_slice()) else {
        return None;
    };
    Some((
        binding(unit, &name.name, resolve::BindingKind::Local)?,
        value,
    ))
}

fn function<'a>(unit: &Unit<'_>, s: &'a Stmt) -> Option<(BindingId, &'a ast::FuncBody)> {
    let Stmt::LocalFunction {
        name,
        const_binding: false,
        func,
        ..
    } = s
    else {
        return None;
    };
    if func.vararg || func.self_param {
        return None;
    }
    Some((binding(unit, name, resolve::BindingKind::Function)?, func))
}

fn ret(s: &Stmt) -> Option<&[Expr]> {
    let Stmt::Return { values, .. } = s else {
        return None;
    };
    Some(&values.exprs)
}

fn global<'a>(unit: &Unit<'_>, e: &'a Expr, spelling: &str) -> Option<&'a [Expr]> {
    let (_, base, name, args) = direct_call_parts(e)?;
    (name.is(spelling)
        && unit
            .use_at(base)
            .is_some_and(|u| u.binding.is_none() && u.function_id == 0))
    .then_some(args)
}

fn call(s: &Stmt) -> Option<&Expr> {
    let Stmt::Call { call, .. } = s else {
        return None;
    };
    Some(call)
}

fn number(e: &Expr) -> Option<u64> {
    let Expr::Number { raw, .. } = e else {
        return None;
    };
    let n = raw.parse::<f64>().ok()?;
    // Only finite decimal numerals. Canonicalize zero for the transition proof.
    n.is_finite()
        .then(|| (if n == 0.0 { 0.0 } else { n }).to_bits())
}

fn key(e: &Expr) -> Option<u64> {
    let bits = number(e)?;
    let n = f64::from_bits(bits);
    (n.fract() == 0.0 && (1.0..=32.0).contains(&n)).then_some(bits)
}

fn binary(e: &Expr, op: BinOp) -> Option<(&Expr, &Expr)> {
    let Expr::BinaryChain { base, steps, .. } = e else {
        return None;
    };
    let [step] = steps.as_slice() else {
        return None;
    };
    (step.op == op).then_some((base, &step.expr))
}

fn assign(s: &Stmt) -> Option<(&AssignTarget, &Expr)> {
    let Stmt::Assign {
        targets, values, ..
    } = s
    else {
        return None;
    };
    let ([target], [value]) = (targets.as_slice(), values.exprs.as_slice()) else {
        return None;
    };
    Some((target, value))
}

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let [table, tail @ .., sum, iterator, output] = unit.chunk().body.stmts.as_slice() else {
        return None;
    };
    let (t, init) = local(unit, table)?;
    let Expr::Table { fields, .. } = init else {
        return None;
    };
    let (prefix, attach_block, collect) = match tail {
        [
            prefix @ ..,
            block @ Stmt::Do { .. },
            collect @ Stmt::Call { .. },
        ] => {
            if !matches!(global(unit, call(collect)?, "collectgarbage")?, [Expr::String { bytes, .. }] if bytes == b"collect")
            {
                return None;
            }
            (prefix, block, Some(collect))
        }
        [prefix @ .., block @ Stmt::Do { .. }] => (prefix, block, None),
        _ => return None,
    };
    if fields.len() + prefix.len() > MAX_WRITES {
        return None;
    }
    let mut writes = Vec::new();
    for (i, f) in fields.iter().enumerate() {
        let Field::Item { value, .. } = f else {
            return None;
        };
        writes.push((
            ((i + 1) as f64).to_bits(),
            Some(number(value)?),
            value.span(),
        ));
    }
    for stmt in prefix {
        let (
            AssignTarget::Index {
                table,
                key: index,
                nav: false,
                ..
            },
            value,
        ) = assign(stmt)?
        else {
            return None;
        };
        if !var(unit, table, t) {
            return None;
        }
        let value = if matches!(value, Expr::Nil { .. }) {
            None
        } else {
            Some(number(value)?)
        };
        writes.push((key(index)?, value, stmt_span(stmt)));
    }
    let Stmt::Do { body, .. } = attach_block else {
        return None;
    };
    let [step, hook, meta, store, attach] = body.stmts.as_slice() else {
        return None;
    };
    let (step_binding, step_fun) = function(unit, step)?;
    let (hook_binding, hook_fun) = function(unit, hook)?;
    let ([state, control], [receiver]) = (step_fun.params.as_slice(), hook_fun.params.as_slice())
    else {
        return None;
    };
    let state = binding(unit, state, resolve::BindingKind::Param)?;
    let control = binding(unit, control, resolve::BindingKind::Param)?;
    let receiver = binding(unit, receiver, resolve::BindingKind::Param)?;
    let [hook_body] = hook_fun.body.stmts.as_slice() else {
        return None;
    };
    let [returned_step, returned_receiver, initial] = ret(hook_body)? else {
        return None;
    };
    if !var(unit, returned_step, step_binding) || !var(unit, returned_receiver, receiver) {
        return None;
    }
    let initial = number(initial)?;
    let (m, empty) = local(unit, meta)?;
    if !matches!(empty, Expr::Table { fields, .. } if fields.is_empty()) {
        return None;
    }
    let (
        AssignTarget::Field {
            table: target,
            name,
            nav: false,
            ..
        },
        value,
    ) = assign(store)?
    else {
        return None;
    };
    let kind = hosts::Kind::from_field(&name.bytes)?;
    if !var(unit, target, m)
        || !var(unit, value, hook_binding)
        || !matches!(global(unit, call(attach)?, "setmetatable")?, [owner, meta] if var(unit, owner, t) && var(unit, meta, m))
    {
        return None;
    }

    let [cases @ .., terminal] = step_fun.body.stmts.as_slice() else {
        return None;
    };
    if cases.len() > MAX_CLAUSES {
        return None;
    }
    let [Expr::Nil { .. }, terminal] = ret(terminal)? else {
        return None;
    };
    let mut clauses: Vec<Clause> = Vec::new();
    for case in cases {
        let Stmt::If {
            arms,
            else_body: None,
            ..
        } = case
        else {
            return None;
        };
        let [arm] = arms.as_slice() else {
            return None;
        };
        let (lhs, rhs) = binary(&arm.cond, BinOp::Eq)?;
        if !var(unit, lhs, control) {
            return None;
        }
        let control = number(rhs)?;
        if clauses.iter().any(|c| c.control == control) {
            return None;
        }
        let [arm_ret] = arm.body.stmts.as_slice() else {
            return None;
        };
        let [next, value] = ret(arm_ret)? else {
            return None;
        };
        let value = if let Some(literal) = number(value) {
            Number::Literal(literal)
        } else {
            let Expr::SuffixChain { base, steps, .. } = value else {
                return None;
            };
            let [
                Suffix::Index {
                    key: index,
                    nav: false,
                    ..
                },
            ] = steps.as_slice()
            else {
                return None;
            };
            if !var(unit, base, state) {
                return None;
            }
            let key = key(index)?;
            // Read a proven numeric field of the original strong table (no __index).
            writes.iter().rev().find(|(k, _, _)| *k == key)?.1?;
            Number::Read(key)
        };
        clauses.push(Clause {
            control,
            next: number(next)?,
            value,
        });
    }
    // Every control path terminates in at most clauses.len() successes. This
    // proves the bound; the runtime loop never uses this graph to pick a step.
    for start in clauses.iter().map(|c| c.control).chain([initial]) {
        let mut control = start;
        for _ in 0..clauses.len() {
            let Some(c) = clauses.iter().find(|c| c.control == control) else {
                break;
            };
            control = c.next;
        }
        if clauses.iter().any(|c| c.control == control) {
            return None;
        }
    }

    let (acc, sum_init) = local(unit, sum)?;
    let Stmt::GenericFor {
        names, iters, body, ..
    } = iterator
    else {
        return None;
    };
    let ([k, v], [iter], [stmt], [output]) = (
        names.as_slice(),
        iters.exprs.as_slice(),
        body.stmts.as_slice(),
        ret(output)?,
    ) else {
        return None;
    };
    let (k, v) = (
        binding(unit, k, resolve::BindingKind::ForIndex)?,
        binding(unit, v, resolve::BindingKind::ForIndex)?,
    );
    let (AssignTarget::Name(target), rhs) = assign(stmt)? else {
        return None;
    };
    let (left, right) = binary(rhs, BinOp::Add)?;
    let sum_keys = var(unit, right, k);
    let spelling = match kind {
        hosts::Kind::Pairs => "pairs",
        hosts::Kind::IPairs => "ipairs",
    };
    if !matches!(global(unit, iter, spelling)?, [owner] if var(unit, owner, t))
        || unit.use_at(target.span)?.binding != Some(acc)
        || !var(unit, left, acc)
        || !(sum_keys || var(unit, right, v))
        || !var(unit, output, acc)
    {
        return None;
    }
    let roles = [
        t,
        step_binding,
        hook_binding,
        m,
        state,
        control,
        receiver,
        acc,
        k,
        v,
    ];
    if unit.resolution().bindings.len() != roles.len() {
        return None;
    }
    let write_count = writes.len() as u32;
    let clause_count = clauses.len() as u32;
    let reads = clauses
        .iter()
        .filter(|c| matches!(c.value, Number::Read(_)))
        .count() as u32;
    let collect_count = u32::from(collect.is_some());
    Some(Witness {
        lines: [
            init.span(),
            stmt_span(step),
            stmt_span(hook),
            empty.span(),
            stmt_span(store),
            stmt_span(attach),
            collect.map_or(stmt_span(attach_block), stmt_span),
            stmt_span(iterator),
            output.span(),
        ],
        writes,
        clauses,
        terminal: number(terminal)?,
        initial,
        sum: number(sum_init)?,
        sum_keys,
        kind,
        collect: collect.is_some(),
        roles,
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 5 + clause_count,
            bindings: 10,
            call_sites: 2 + collect_count,
            host_calls: 10 + u32::from(!sum_keys) + write_count + reads + collect_count,
            ast_nodes: 62 + 5 * write_count + 10 * clause_count,
            plan_nodes: 62 + 5 * write_count + 10 * clause_count,
            locals: 13,
            instructions: 27 + write_count + clause_count + collect_count,
        },
    })
}

fn overrides(private: &HostApiCatalog) -> [(&'static str, &HostApiCatalog, HostTargetSpec); 6] {
    hosts::specs().map(|(name, params, return_type)| {
        (
            name,
            private,
            HostTargetSpec {
                name,
                params,
                return_type,
            },
        )
    })
}

fn calls(
    unit: &Unit<'_>,
    w: &Witness,
    catalog: &HostApiCatalog,
    profile: &Profile,
    private: &HostApiCatalog,
    phase: Phase,
) -> Result<Vec<HostCallPlan>, PlanError> {
    let op = |id| {
        (
            catalog,
            profile
                .compiler_op(id)
                .expect("canonical table operation")
                .clone(),
        )
    };
    let [install, lookup, iterator, state, number, done] =
        overrides(private).map(|(_, cat, spec)| (cat, spec));
    let attach = (
        catalog,
        profile
            .builtins
            .iter()
            .find(|r| r.spelling == "setmetatable" && r.mode.is_none())
            .expect("canonical setmetatable")
            .target
            .clone(),
    );
    use CompilerOp::{NewTable, ReadNumber, SetEdge};
    let mut targets = Vec::new();
    for c in &w.clauses {
        if let Number::Read(_) = c.value {
            targets.push((op(ReadNumber), w.lines[1]));
        }
    }
    targets.push((op(NewTable), w.lines[0]));
    targets.extend(w.writes.iter().map(|(_, _, span)| (op(SetEdge), *span)));
    targets.extend([
        (op(NewTable), w.lines[3]),
        (install, w.lines[4]),
        (attach, w.lines[5]),
    ]);
    if w.collect {
        targets.push(((catalog, ordinary_collection_spec()), w.lines[6]));
    }
    targets.extend(
        [
            lookup,
            iterator,
            state,
            number.clone(),
            done,
            number.clone(),
        ]
        .into_iter()
        .map(|call| (call, w.lines[7])),
    );
    if !w.sum_keys {
        targets.push((number, w.lines[7]));
    }
    targets
        .into_iter()
        .enumerate()
        .map(|(id, ((cat, spec), span))| {
            let pos = diagnostic_position(unit, span);
            Ok(HostCallPlan {
                id: id as HostCallId,
                span,
                line: pos.line,
                column: pos.column,
                origin: HostOrigin::TableIteration,
                target: match_target_spec(cat, &spec, spec.name, span, pos, phase)?,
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
            ast_shape: "restricted table iteration".into(),
            plan_shape: "different witness or exact call".into(),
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
        next: &mut usize,
    ) -> Result<(), PlanError> {
        let phase = Phase::Validate;
        let private = hosts::catalog().map_err(|_| refusal(unit, phase))?;
        let expected = derive(unit).ok_or_else(|| refusal(unit, phase))?;
        let calls = calls(unit, &expected, catalog, profile, private, phase)?;
        if *self != expected
            || draft.calls != calls
            || draft.budget != expected.budget
            || !draft.chunk.stmts.is_empty()
            || !draft.bindings.is_empty()
            || !draft.sites.is_empty()
        {
            return Err(refusal(unit, phase));
        }
        for call in calls {
            mark_call(
                unit,
                draft,
                next,
                call.id,
                HostOrigin::TableIteration,
                call.span,
            )?;
        }
        validate_imports_with(unit, catalog, profile, draft, &overrides(private))
    }
}

pub(super) fn seal(
    unit: &Unit<'_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    w: Witness,
) -> Result<PlannedUnit, PlanError> {
    let limit = profile.caps.collection_roots.min(S1A_ROOT_SLOTS);
    if w.collect && limit == 0 {
        return Err(cap_error(unit, "collection_roots", 1, limit, w.lines[6]));
    }
    let phase = Phase::Plan;
    let private = hosts::catalog().map_err(|_| refusal(unit, phase))?;
    let mut planner = Planner::new(unit, catalog, profile, limit);
    planner.budget = w.budget;
    planner.calls = calls(unit, &w, catalog, profile, private, phase)?;
    let draft = planner.into_draft(BlockPlan {
        span: unit.chunk().body.span,
        stmts: vec![],
    });
    let callable = CallablePlan::TableIteration(Box::new(w));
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
