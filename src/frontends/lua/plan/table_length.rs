//! Source seal for the bounded, full-collection table length route.
use super::super::host_owner::table_length as hosts;
use super::zero_arg_collect::direct_call_parts;
use super::*;
use ast::{AssignTarget, BinOp, Expr, Field, Name, Span, Stmt, Suffix, UnOp};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) lines: [Span; 8],
    pub(in super::super) items: [u64; 2],
    pub(in super::super) keys: [u8; 2],
    pub(in super::super) offset: Option<u64>,
    pub(in super::super) raw: bool,
    roles: [BindingId; 5],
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

fn ret(s: &Stmt) -> Option<&Expr> {
    let Stmt::Return { values, .. } = s else {
        return None;
    };
    let [value] = values.exprs.as_slice() else {
        return None;
    };
    Some(value)
}

fn global<'a>(unit: &Unit<'_>, e: &'a Expr, spelling: &str, root: u32) -> Option<&'a [Expr]> {
    let (_, base, name, args) = direct_call_parts(e)?;
    (name.is(spelling)
        && unit.use_at(base).is_some_and(|u| {
            u.binding.is_none()
                && u.function_id == root
                && super::has_no_visible_env(unit.resolution(), base, root)
        }))
    .then_some(args)
}

fn number(e: &Expr) -> Option<u64> {
    let Expr::Number { raw, .. } = e else {
        return None;
    };
    let n = raw.parse::<f64>().ok()?;
    n.is_finite().then(|| n.to_bits())
}

fn index(unit: &Unit<'_>, e: &Expr, param: BindingId) -> Option<u8> {
    let Expr::SuffixChain { base, steps, .. } = e else {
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
    if !var(unit, base, param) {
        return None;
    }
    match f64::from_bits(number(key)?) {
        1.0 => Some(1),
        2.0 => Some(2),
        _ => None,
    }
}

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let [function, table, metatable, store, attach, collect, terminal] =
        unit.chunk().body.stmts.as_slice()
    else {
        return None;
    };
    let Stmt::LocalFunction {
        name,
        const_binding: false,
        func,
        ..
    } = function
    else {
        return None;
    };
    let (false, false, [first, second], [body]) = (
        func.vararg,
        func.self_param,
        func.params.as_slice(),
        func.body.stmts.as_slice(),
    ) else {
        return None;
    };
    let f = binding(unit, name, resolve::BindingKind::Function)?;
    let first = binding(unit, first, resolve::BindingKind::Param)?;
    let second = binding(unit, second, resolve::BindingKind::Param)?;
    let (t, init) = local(unit, table)?;
    let (m, empty) = local(unit, metatable)?;
    let bindings = &unit.resolution().bindings;
    let root = bindings[f].function_id;
    let child = bindings[first].function_id;
    if bindings.len() != 5
        || t == m
        || first == second
        || child == root
        || bindings[t].function_id != root
        || bindings[m].function_id != root
        || bindings[second].function_id != child
    {
        return None;
    }
    let Expr::Table { fields, .. } = init else {
        return None;
    };
    let [Field::Item { value: a, .. }, Field::Item { value: b, .. }] = fields.as_slice() else {
        return None;
    };
    let items = [number(a)?, number(b)?];
    if !matches!(empty, Expr::Table { fields, .. } if fields.is_empty()) {
        return None;
    }

    let Expr::BinaryChain { base, steps, .. } = ret(body)? else {
        return None;
    };
    let (right, offset) = match steps.as_slice() {
        [right] if right.op == BinOp::Add => (right, None),
        [right, offset] if right.op == BinOp::Add && offset.op == BinOp::Add => {
            (right, Some(number(&offset.expr)?))
        }
        _ => return None,
    };
    let keys = [index(unit, base, first)?, index(unit, &right.expr, second)?];

    let Stmt::Assign {
        targets, values, ..
    } = store
    else {
        return None;
    };
    let (
        [
            AssignTarget::Field {
                table: target,
                name,
                nav: false,
                ..
            },
        ],
        [value],
    ) = (targets.as_slice(), values.exprs.as_slice())
    else {
        return None;
    };
    let (
        Stmt::Call {
            call: attach_call, ..
        },
        Stmt::Call {
            call: collect_call, ..
        },
    ) = (attach, collect)
    else {
        return None;
    };
    if !name.is("__len")
        || !var(unit, target, m)
        || !var(unit, value, f)
        || !matches!(global(unit, attach_call, "setmetatable", root)?, [owner, meta] if var(unit, owner, t) && var(unit, meta, m))
        || !matches!(global(unit, collect_call, "collectgarbage", root)?, [Expr::String { bytes, .. }] if bytes == b"collect")
    {
        return None;
    }
    let output = ret(terminal)?;
    let raw = match output {
        Expr::Unary {
            op: UnOp::Len,
            expr,
            ..
        } if var(unit, expr, t) => false,
        _ if matches!(global(unit, output, "rawlen", root), Some([value]) if var(unit, value, t)) => {
            true
        }
        _ => return None,
    };
    Some(Witness {
        lines: [
            stmt_span(function),
            init.span(),
            empty.span(),
            stmt_span(store),
            stmt_span(attach),
            stmt_span(collect),
            output.span(),
            stmt_span(body),
        ],
        items,
        keys,
        offset,
        raw,
        roles: [f, first, second, t, m],
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 2,
            bindings: 5,
            call_sites: if raw { 3 } else { 2 },
            host_calls: 10,
            ast_nodes: 48,
            plan_nodes: 48,
            locals: if raw { 7 } else { 8 },
            instructions: if raw { 11 } else { 12 },
        },
    })
}

fn overrides(private: &HostApiCatalog) -> [(&'static str, &HostApiCatalog, HostTargetSpec); 2] {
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
                .expect("canonical length compiler operation")
                .clone(),
        )
    };
    let builtin = |spelling, mode| {
        (
            catalog,
            profile
                .builtins
                .iter()
                .find(|r| r.spelling == spelling && r.mode == mode)
                .expect("canonical length builtin")
                .target
                .clone(),
        )
    };
    let [install, read] = overrides(private).map(|(_, cat, spec)| (cat, spec));
    use CompilerOp::{NewTable, ReadNumber, SetEdge};
    [
        op(ReadNumber),
        op(ReadNumber),
        op(NewTable),
        op(SetEdge),
        op(SetEdge),
        op(NewTable),
        install,
        builtin("setmetatable", None),
        (catalog, ordinary_collection_spec()),
        if w.raw { builtin("rawlen", None) } else { read },
    ]
    .into_iter()
    .zip([7, 7, 1, 1, 1, 2, 3, 4, 5, 6])
    .enumerate()
    .map(|(id, ((cat, spec), i))| {
        let span = w.lines[i];
        let pos = diagnostic_position(unit, span);
        Ok(HostCallPlan {
            id: id as HostCallId,
            span,
            line: pos.line,
            column: pos.column,
            origin: HostOrigin::TableLengthCallback,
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
            ast_shape: "restricted table length".into(),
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
                HostOrigin::TableLengthCallback,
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
    if limit == 0 {
        return Err(cap_error(unit, "collection_roots", 1, limit, w.lines[5]));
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
    let callable = CallablePlan::TableLength(Box::new(w));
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
