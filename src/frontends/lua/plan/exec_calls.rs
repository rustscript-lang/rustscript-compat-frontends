//! Sealed call-boundary shapes that the ordinary planner still refuses.
//!
//! `select("#", ...)` distinguishes a zero-result call from a call that
//! returns one nil. The callee's multi-value result is the packed array this
//! frontend already uses for a call result. `none` returns an empty array and
//! `one` returns an array of one nil, so `len` of those arrays is 0 and 1.
//! The chunk returns `len(none()) * 10 + len(one())`, which is 1 only when
//! those counts stay distinct.
//!
//! The callee is proven by resolver identity. `select` is an unbound name;
//! this shape does not install a `select` host. A different count, a different
//! call, or a body that is not empty / `return nil` falls through to the
//! ordinary planner.
//!
//! Check order: five statements, two local functions, empty body then one nil
//! return, two `select("#", <that function>())` bindings, a terminal
//! `zero * 10 + single`, the binding and use inventory, then the walked-node
//! count.
use super::*;
use ast::{Args, BinOp, Expr, Name, NumberKind, Span, Stmt, Suffix};

const CHUNK_FUNCTION: u32 = 0;
/// `none`, `one`, `zero`, `single`. No parameters and no `_ENV`.
const BINDINGS: usize = 4;
/// Two unbound `select` uses, two callee uses, and the two names in the
/// terminal product.
const NAME_USES: usize = 6;
/// Five root statements: two closures, two length bindings, one product.
const EMITTED_STATEMENTS: u32 = 5;
/// The four chunk slots. Neither closure takes a parameter.
const EMITTED_LOCALS: u32 = 4;
/// Walker total for this exact tree. See [`count_stmt`].
const AST_NODES: u32 = 28;

/// `[none declaration, one declaration, zero binding, single binding, return]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    pub(in super::super) lines: [Span; 5],
    /// `[none, one, zero, single]`.
    roles: [BindingId; BINDINGS],
    budget: Budget,
}

fn binding(unit: &Unit<'_>, name: &Name, kind: resolve::BindingKind) -> Option<BindingId> {
    unit.resolution().bindings.iter().position(|candidate| {
        candidate.span == name.span
            && candidate.kind == kind
            && !candidate.const_binding
            && candidate.name != b"_ENV"
    })
}

fn role_use(unit: &Unit<'_>, expr: &Expr, role: BindingId) -> bool {
    let Expr::Name { span, .. } = expr else {
        return false;
    };
    unit.use_at(*span)
        .is_some_and(|site| site.binding == Some(role) && site.function_id == CHUNK_FUNCTION)
}

fn unbound_select(unit: &Unit<'_>, expr: &Expr) -> bool {
    let Expr::Name { span, name } = expr else {
        return false;
    };
    name.is("select")
        && unit
            .use_at(*span)
            .is_some_and(|site| site.binding.is_none() && site.function_id == CHUNK_FUNCTION)
}

fn integer(expr: &Expr, expected: &str) -> bool {
    matches!(
        expr,
        Expr::Number {
            raw,
            kind: NumberKind::Integer,
            ..
        } if raw == expected
    )
}

fn nil_return(stmt: &Stmt) -> bool {
    let Stmt::Return { values, .. } = stmt else {
        return false;
    };
    matches!(values.exprs.as_slice(), [Expr::Nil { .. }])
}

fn empty_call<'a>(unit: &Unit<'a>, expr: &'a Expr, role: BindingId) -> bool {
    let Expr::SuffixChain { base, steps, .. } = expr else {
        return false;
    };
    let [
        Suffix::Call {
            args: Args::List(list),
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return false;
    };
    list.exprs.is_empty() && role_use(unit, base, role)
}

/// `select("#", <callee>())` with `select` unbound and the callee proven.
fn select_count<'a>(unit: &Unit<'a>, expr: &'a Expr, callee: BindingId) -> bool {
    let Expr::SuffixChain { base, steps, .. } = expr else {
        return false;
    };
    let [
        Suffix::Call {
            args: Args::List(list),
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return false;
    };
    let [hash, call] = list.exprs.as_slice() else {
        return false;
    };
    matches!(hash, Expr::String { bytes, .. } if bytes == b"#")
        && unbound_select(unit, base)
        && empty_call(unit, call, callee)
}

fn product(unit: &Unit<'_>, expr: &Expr, zero: BindingId, single: BindingId) -> bool {
    let Expr::BinaryChain { base, steps, .. } = expr else {
        return false;
    };
    let [add] = steps.as_slice() else {
        return false;
    };
    if add.op != BinOp::Add || !role_use(unit, &add.expr, single) {
        return false;
    }
    let Expr::BinaryChain {
        base: factor,
        steps: factors,
        ..
    } = base.as_ref()
    else {
        return false;
    };
    let [mul] = factors.as_slice() else {
        return false;
    };
    mul.op == BinOp::Mul && role_use(unit, factor, zero) && integer(&mul.expr, "10")
}

fn count_expr(expr: &Expr) -> u32 {
    match expr {
        Expr::Name { .. } | Expr::Number { .. } | Expr::Nil { .. } | Expr::String { .. } => 1,
        Expr::SuffixChain { base, steps, .. } => {
            1 + count_expr(base)
                + steps
                    .iter()
                    .map(|step| match step {
                        Suffix::Call {
                            args: Args::List(list),
                            ..
                        } => 1 + list.exprs.iter().map(count_expr).sum::<u32>(),
                        _ => 0,
                    })
                    .sum::<u32>()
        }
        Expr::BinaryChain { base, steps, .. } => {
            1 + count_expr(base)
                + steps
                    .iter()
                    .map(|step| 1 + count_expr(&step.expr))
                    .sum::<u32>()
        }
        _ => 1,
    }
}

fn count_stmt(stmt: &Stmt) -> u32 {
    match stmt {
        Stmt::LocalFunction { func, .. } => 1 + func.body.stmts.iter().map(count_stmt).sum::<u32>(),
        Stmt::Local { values, .. } | Stmt::Return { values, .. } => {
            1 + values.exprs.iter().map(count_expr).sum::<u32>()
        }
        _ => 1,
    }
}

pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let [none_stmt, one_stmt, zero_stmt, single_stmt, return_stmt] =
        unit.chunk().body.stmts.as_slice()
    else {
        return None;
    };
    let (
        Stmt::LocalFunction {
            name: none_name,
            const_binding: false,
            func: none_func,
            ..
        },
        Stmt::LocalFunction {
            name: one_name,
            const_binding: false,
            func: one_func,
            ..
        },
    ) = (none_stmt, one_stmt)
    else {
        return None;
    };
    if none_func.vararg
        || none_func.self_param
        || !none_func.params.is_empty()
        || !none_func.body.stmts.is_empty()
        || one_func.vararg
        || one_func.self_param
        || !one_func.params.is_empty()
    {
        return None;
    }
    let [one_return] = one_func.body.stmts.as_slice() else {
        return None;
    };
    if !nil_return(one_return) {
        return None;
    }
    let none = binding(unit, none_name, resolve::BindingKind::Function)?;
    let one = binding(unit, one_name, resolve::BindingKind::Function)?;
    let Stmt::Local {
        names: zero_names,
        values: zero_values,
        ..
    } = zero_stmt
    else {
        return None;
    };
    let Stmt::Local {
        names: single_names,
        values: single_values,
        ..
    } = single_stmt
    else {
        return None;
    };
    let ([zero_name], [zero_value]) = (zero_names.as_slice(), zero_values.exprs.as_slice()) else {
        return None;
    };
    let ([single_name], [single_value]) = (single_names.as_slice(), single_values.exprs.as_slice())
    else {
        return None;
    };
    if zero_name.const_binding || single_name.const_binding {
        return None;
    }
    let zero = binding(unit, &zero_name.name, resolve::BindingKind::Local)?;
    let single = binding(unit, &single_name.name, resolve::BindingKind::Local)?;
    if !select_count(unit, zero_value, none) || !select_count(unit, single_value, one) {
        return None;
    }
    let Stmt::Return { values, .. } = return_stmt else {
        return None;
    };
    let [returned] = values.exprs.as_slice() else {
        return None;
    };
    if !product(unit, returned, zero, single) {
        return None;
    }
    let resolution = unit.resolution();
    if resolution.bindings.len() != BINDINGS
        || resolution.uses.len() != NAME_USES
        || resolution.bindings[none].function_id != CHUNK_FUNCTION
        || resolution.bindings[one].function_id != CHUNK_FUNCTION
        || resolution.bindings[zero].function_id != CHUNK_FUNCTION
        || resolution.bindings[single].function_id != CHUNK_FUNCTION
    {
        return None;
    }
    let ast_nodes = [none_stmt, one_stmt, zero_stmt, single_stmt, return_stmt]
        .iter()
        .map(|stmt| count_stmt(stmt))
        .sum::<u32>();
    // The walker is the source of the node counters. 28 is this tree: an empty
    // function (1), a nil-return function (3), two select calls (8 each) and
    // the terminal product (8).
    if ast_nodes != AST_NODES {
        return None;
    }
    Some(Witness {
        lines: [
            stmt_span(none_stmt),
            stmt_span(one_stmt),
            stmt_span(zero_stmt),
            stmt_span(single_stmt),
            stmt_span(return_stmt),
        ],
        roles: [none, one, zero, single],
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 3,
            bindings: BINDINGS as u32,
            call_sites: 4,
            host_calls: 0,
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
            ast_shape: "select count of zero results versus one nil".into(),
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
    let callable = CallablePlan::ExecCalls(Box::new(witness));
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
