//! One sealed self-recursive numeric accumulator.
//!
//! The admitted chunk is exactly two statements: a two-parameter
//! `local function` and a terminal `return <function>(<literal>, <literal>)`.
//! The function has no vararg and no self parameter. Its body is exactly an
//! `if` whose condition is the first parameter compared with `<=` against the
//! integer `0`, a `then` arm that returns the second parameter, and a tail
//! `return <function>(<first> - 1, <second> + <first>)`. The pinned base-case
//! spelling is `n <= 0`, not `n < 0`.
//!
//! Every name is pinned by resolver identity. Both calls resolve to the
//! function binding; every parameter use resolves to that parameter's binding.
//! The four literals are the integer spellings `0`, `1`, `3` and `0`: the
//! base bound, the decrement, and the two terminal arguments. Each is finite
//! and exact, so the call chain from the terminal arguments is bounded.
//!
//! The one-parameter recursive sum cannot own this chunk, and the producer
//! prefix gate admits only a later local assignment or while-body call of a
//! two-parameter function. [`derive`] admits only the shape above.
//! [`Witness::validate`] re-runs [`derive`] and compares the pins and the
//! static budget. The emitter independently re-checks `instructions` and
//! `locals` against the two statements it pushes and the four slots it
//! allocates.
use super::*;
use ast::{Args, BinOp, Expr, Name, NumberKind, Span, Stmt, Suffix};

/// The chunk function. The local function is the first nested function.
const CHUNK_FUNCTION: u32 = 0;
const INNER_FUNCTION: u32 = 1;
/// Function binding and its two parameters. No `_ENV`, no other declaration.
const BINDINGS: usize = 3;
/// Condition, base return, recursive callee, minuend, addend, added, terminal callee.
const NAME_USES: usize = 7;
/// The largest exact integer this seal treats as a finite bound.
const EXACT_INTEGER: u64 = 1 << 53;
/// Root statements the emitter pushes: the closure binding and the terminal call.
const EMITTED_STATEMENTS: u32 = 2;
/// Function binding, two parameters, and the self-capture target.
const EMITTED_LOCALS: u32 = 4;
/// Walked statement and expression nodes of the admitted chunk.
const WALKED_NODES: u32 = 21;

/// Pinned integer spellings. `0` is the base bound and the terminal seed, `1`
/// is the decrement, and `3` is the terminal counter. Each is a finite exact
/// bound.
const BASE: &str = "0";
const STEP: &str = "1";
const ARGUMENT: &str = "3";

/// One sealed recursive accumulator. The pins are the statement spans, the
/// four literal bounds as binary64 bits, the three resolver roles and the
/// static budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    /// `[declaration, if, base return, recursive return, terminal return]`.
    pub(in super::super) lines: [Span; 5],
    /// `n <= 0` right-hand side, binary64 bits. Pinned spelling is `0`.
    pub(in super::super) base: u64,
    /// `n - 1` subtrahend, binary64 bits. Pinned spelling is `1`.
    pub(in super::super) step: u64,
    /// Terminal counter, binary64 bits. Pinned spelling is `3`.
    pub(in super::super) argument: u64,
    /// Terminal seed, binary64 bits. Pinned spelling is `0`.
    pub(in super::super) seed: u64,
    /// `[function, first parameter, second parameter]`.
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

fn role_use(unit: &Unit<'_>, expr: &Expr, role: BindingId, function_id: u32) -> bool {
    let Expr::Name { span, .. } = expr else {
        return false;
    };
    unit.use_at(*span)
        .is_some_and(|site| site.binding == Some(role) && site.function_id == function_id)
}

/// A decimal integer spelling that parses to a finite exact integer inside
/// `0..=2^53`, returned as binary64 bits. Any other number kind, a different
/// spelling, or a non-finite value is refused.
fn integer(expr: &Expr, spelling: &str) -> Option<u64> {
    let Expr::Number {
        raw,
        kind: NumberKind::Integer,
        ..
    } = expr
    else {
        return None;
    };
    if raw != spelling {
        return None;
    }
    let value = raw.parse::<f64>().ok()?;
    (value.is_finite() && value.fract() == 0.0 && value.abs() <= EXACT_INTEGER as f64)
        .then(|| value.to_bits())
}

fn binary(expr: &Expr, op: BinOp) -> Option<(&Expr, &Expr)> {
    let Expr::BinaryChain { base, steps, .. } = expr else {
        return None;
    };
    let [step] = steps.as_slice() else {
        return None;
    };
    (step.op == op).then_some((base.as_ref(), &step.expr))
}

/// One direct call of `role` with exactly two list arguments and no navigation.
fn call<'a>(
    unit: &Unit<'_>,
    expr: &'a Expr,
    role: BindingId,
    function_id: u32,
) -> Option<(&'a Expr, &'a Expr)> {
    let Expr::SuffixChain { base, steps, .. } = expr else {
        return None;
    };
    let [
        Suffix::Call {
            args: Args::List(list),
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    let [first, second] = list.exprs.as_slice() else {
        return None;
    };
    role_use(unit, base, role, function_id).then_some((first, second))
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
        Expr::BinaryChain { base, steps, .. } => {
            1 + count_expr(base) + steps.iter().map(|step| count_expr(&step.expr)).sum::<u32>()
        }
        Expr::SuffixChain { base, steps, .. } => {
            let args = steps
                .iter()
                .map(|step| match step {
                    Suffix::Call {
                        args: Args::List(list),
                        ..
                    } => list.exprs.iter().map(count_expr).sum(),
                    _ => 0,
                })
                .sum::<u32>();
            1 + count_expr(base) + args
        }
        _ => 1,
    }
}

fn count_stmt(stmt: &Stmt) -> u32 {
    match stmt {
        Stmt::LocalFunction { func, .. } => 1 + func.body.stmts.iter().map(count_stmt).sum::<u32>(),
        Stmt::If { arms, .. } => {
            1 + arms
                .iter()
                .map(|arm| {
                    count_expr(&arm.cond) + arm.body.stmts.iter().map(count_stmt).sum::<u32>()
                })
                .sum::<u32>()
        }
        Stmt::Return { values, .. } => 1 + values.exprs.iter().map(count_expr).sum::<u32>(),
        _ => 1,
    }
}

/// Prove the exact chunk and pin every role from the resolver identities,
/// never from a spelling-based guess.
pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let [function_stmt, return_stmt] = unit.chunk().body.stmts.as_slice() else {
        return None;
    };
    let Stmt::LocalFunction {
        name,
        const_binding: false,
        func,
        ..
    } = function_stmt
    else {
        return None;
    };
    let [first_name, second_name] = func.params.as_slice() else {
        return None;
    };
    if func.vararg || func.self_param {
        return None;
    }
    let function = binding(unit, name, resolve::BindingKind::Function)?;
    let first = binding(unit, first_name, resolve::BindingKind::Param)?;
    let second = binding(unit, second_name, resolve::BindingKind::Param)?;
    if function == first || function == second || first == second {
        return None;
    }

    let [if_stmt, tail] = func.body.stmts.as_slice() else {
        return None;
    };
    let Stmt::If {
        arms,
        else_body: None,
        ..
    } = if_stmt
    else {
        return None;
    };
    let [arm] = arms.as_slice() else {
        return None;
    };
    let [then_return] = arm.body.stmts.as_slice() else {
        return None;
    };
    let (cond_base, cond_step) = binary(&arm.cond, BinOp::Le)?;
    if !role_use(unit, cond_base, first, INNER_FUNCTION) {
        return None;
    }
    let base = integer(cond_step, BASE)?;
    let then_value = returned(then_return)?;
    if !role_use(unit, then_value, second, INNER_FUNCTION) {
        return None;
    }

    let tail_value = returned(tail)?;
    let (decrement, sum) = call(unit, tail_value, function, INNER_FUNCTION)?;
    let (minuend, subtrahend) = binary(decrement, BinOp::Sub)?;
    if !role_use(unit, minuend, first, INNER_FUNCTION) {
        return None;
    }
    let step = integer(subtrahend, STEP)?;
    let (addend, added) = binary(sum, BinOp::Add)?;
    if !role_use(unit, addend, second, INNER_FUNCTION)
        || !role_use(unit, added, first, INNER_FUNCTION)
    {
        return None;
    }

    let terminal = returned(return_stmt)?;
    let (argument_expr, seed_expr) = call(unit, terminal, function, CHUNK_FUNCTION)?;
    let argument = integer(argument_expr, ARGUMENT)?;
    let seed = integer(seed_expr, BASE)?;

    let resolution = unit.resolution();
    if resolution.bindings.len() != BINDINGS
        || resolution.uses.len() != NAME_USES
        || resolution.bindings[function].function_id != CHUNK_FUNCTION
        || resolution.bindings[first].function_id != INNER_FUNCTION
        || resolution.bindings[second].function_id != INNER_FUNCTION
        || resolution.bindings[function].kind != resolve::BindingKind::Function
        || resolution.bindings[first].kind != resolve::BindingKind::Param
        || resolution.bindings[second].kind != resolve::BindingKind::Param
    {
        return None;
    }
    let ast_nodes = count_stmt(function_stmt) + count_stmt(return_stmt);
    // The walker is the source of the node counters. The constant records the
    // count of this exact tree so a walker change cannot silently move the
    // budget.
    if ast_nodes != WALKED_NODES {
        return None;
    }
    Some(Witness {
        lines: [
            stmt_span(function_stmt),
            stmt_span(if_stmt),
            stmt_span(then_return),
            stmt_span(tail),
            stmt_span(return_stmt),
        ],
        base,
        step,
        argument,
        seed,
        roles: [function, first, second],
        // Two blocks: the root chunk and the closure's own frame. Two call
        // sites: the recursive call in the body and the terminal call. Both
        // pass two arguments. The three resolver bindings, no host call and
        // no host call site. `ast_nodes` and `plan_nodes` are the walked nodes
        // of the admitted chunk; the ordinary plan stays empty. The emitter
        // independently re-checks `instructions` and `locals` against the two
        // statements it pushes and the four slots it allocates.
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 2,
            bindings: BINDINGS as u32,
            call_sites: 2,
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
            ast_shape: "recursive numeric accumulator".into(),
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
    let callable = CallablePlan::RecursiveAccumulator(Box::new(witness));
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
