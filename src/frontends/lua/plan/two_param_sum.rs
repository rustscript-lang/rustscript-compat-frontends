//! One sealed two-parameter numeric sum.
//!
//! The admitted chunk is exactly two statements: a two-parameter
//! `local function` and a terminal `return <function>(<literal>, <literal>)`.
//! The function has no vararg and no self parameter. Its body is exactly one
//! `return` whose expression is `first + second`, pinned by resolver identity
//! rather than by spelling. Each terminal argument is a canonical decimal
//! integer, or one unary minus of one. The pair's binary64 sum must equal the
//! mathematical sum, so a pair that rounds (such as `2^53 + 1`) is refused.
//!
//! Every name is pinned by resolver identity. The terminal callee resolves to
//! the function binding; each side of the add resolves to that parameter's
//! binding. The function does not call itself, so it captures nothing.
//!
//! The one-parameter recursive sum requires one parameter. The accumulator
//! requires an `if` and a recursive tail. The producer prefix gate admits only
//! a later local assignment or while-body call of a two-parameter function.
//! [`derive`] admits only the shape above. [`Witness::validate`] re-runs
//! [`derive`] and compares the pins and the static budget. The emitter
//! independently re-checks `instructions` and `locals` against the two
//! statements it pushes and the three slots it allocates.
//!
//! A near-miss returns [`None`] and keeps the ordinary planner's
//! `local function` refusal. Check order: statement count, local-function
//! shape, parameter count, distinct resolver roles, one body return, one
//! `+` of those two parameters, a terminal two-argument call of the function,
//! canonical arguments, an exact sum, the binding and use inventory, then the
//! walked-node count.
use super::*;
use ast::{Args, BinOp, Expr, Name, NumberKind, Span, Stmt, Suffix};

/// The chunk function. The local function is the first nested function.
const CHUNK_FUNCTION: u32 = 0;
const INNER_FUNCTION: u32 = 1;
/// Function binding and its two parameters. No `_ENV`, no other declaration.
const BINDINGS: usize = 3;
/// Two parameter uses in the body and the terminal callee. No self call.
const NAME_USES: usize = 3;
/// The largest exact integer this seal treats as a finite bound.
const EXACT_INTEGER: u64 = 1 << 53;
/// Root statements the emitter pushes: the closure binding and the terminal call.
const EMITTED_STATEMENTS: u32 = 2;
/// Function binding and two parameters. The body captures nothing.
const EMITTED_LOCALS: u32 = 3;
/// `local function` plus its one return, the add, and the two parameter names.
const FUNCTION_NODES: u32 = 5;
/// Terminal return, the call suffix, and the callee name. Arguments are extra.
const CALL_NODES: u32 = 3;

/// One sealed two-parameter sum. The pins are the statement spans, the two
/// argument values as binary64 bits, the three resolver roles and the static
/// budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    /// `[declaration, body return, terminal return]`.
    pub(in super::super) lines: [Span; 3],
    /// Terminal arguments, binary64 bits, left then right.
    pub(in super::super) arguments: [u64; 2],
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
fn integer_argument(expr: &Expr) -> Option<(u64, bool)> {
    if let Some(bits) = canonical_integer(expr) {
        return Some((bits, false));
    }
    let value = super::negated_canonical_integer(expr)?;
    Some((value.to_bits(), true))
}

/// `left + right` is the mathematical sum. A binary64 sum that rounds, such
/// as `2^53 + 1`, is not this pair.
fn exact_sum(left_bits: u64, right_bits: u64) -> bool {
    let left = f64::from_bits(left_bits);
    let right = f64::from_bits(right_bits);
    let Some(left_i) = exact_i64(left) else {
        return false;
    };
    let Some(right_i) = exact_i64(right) else {
        return false;
    };
    let Some(sum_i) = exact_i64(left + right) else {
        return false;
    };
    i128::from(sum_i) == i128::from(left_i) + i128::from(right_i)
}

fn exact_i64(value: f64) -> Option<i64> {
    if !value.is_finite() || value.fract() != 0.0 {
        return None;
    }
    let rendered = value as i64;
    (rendered as f64 == value).then_some(rendered)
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
        Expr::Unary { expr, .. } => 1 + count_expr(expr),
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
        Stmt::Return { values, .. } => 1 + values.exprs.iter().map(count_expr).sum::<u32>(),
        _ => 1,
    }
}

/// A positive argument is one number node. A negative argument is the unary
/// minus plus that number.
fn argument_nodes(negated: bool) -> u32 {
    if negated { 2 } else { 1 }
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

    let [body_return] = func.body.stmts.as_slice() else {
        return None;
    };
    let body_value = returned(body_return)?;
    let (left, right) = binary(body_value, BinOp::Add)?;
    if !role_use(unit, left, first, INNER_FUNCTION)
        || !role_use(unit, right, second, INNER_FUNCTION)
    {
        return None;
    }

    let terminal = returned(return_stmt)?;
    let (left_arg, right_arg) = call(unit, terminal, function, CHUNK_FUNCTION)?;
    let (left_bits, left_negated) = integer_argument(left_arg)?;
    let (right_bits, right_negated) = integer_argument(right_arg)?;
    if !exact_sum(left_bits, right_bits) {
        return None;
    }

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
    // The walker is the source of the node counters. The formula records this
    // exact tree: the function statement and its add, plus the terminal call
    // and one node per positive argument or two per negated argument. A walker
    // change cannot silently move the budget.
    let expected_nodes =
        FUNCTION_NODES + CALL_NODES + argument_nodes(left_negated) + argument_nodes(right_negated);
    if ast_nodes != expected_nodes {
        return None;
    }
    Some(Witness {
        lines: [
            stmt_span(function_stmt),
            stmt_span(body_return),
            stmt_span(return_stmt),
        ],
        arguments: [left_bits, right_bits],
        roles: [function, first, second],
        // Two blocks: the root chunk and the closure's own frame. One call
        // site: the terminal call, which passes two arguments. The body does
        // not call. The three resolver bindings, no host call and no host
        // call site. `ast_nodes` and `plan_nodes` are the walked nodes of the
        // admitted chunk; the ordinary plan stays empty. The emitter
        // independently re-checks `instructions` and `locals` against the two
        // statements it pushes and the three slots it allocates.
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 2,
            bindings: BINDINGS as u32,
            call_sites: 1,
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
            ast_shape: "two-parameter numeric sum".into(),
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
    let callable = CallablePlan::TwoParamSum(Box::new(witness));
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
