//! One sealed terminal if/else whose condition is a less-or-equal of two locals.
//!
//! The admitted chunk is exactly three statements. The first two are
//! non-const one-name numeric locals, each initialised from a canonical
//! decimal integer literal, with distinct names. The third is an `if` with
//! no `elseif` and an `else`. The condition is exactly `left <= right`, where
//! each side is one of those two bindings by resolver identity, in source
//! order. Each arm is exactly one return of one of those two bindings. Either
//! binding may appear in either arm. Nothing follows the `if`.
//!
//! Every name is pinned by resolver identity, not by spelling. The at-most-zero
//! seal requires `<=` against `0` and one local. The less-or-equal literal
//! seal requires `<=` against one canonical integer and a canonical integer in
//! each arm. The equality seal requires `==` between one local and a literal.
//! The less-than seal requires `<` and literal arms. The local-arms seal
//! requires `<` and a return of one of those bindings in each arm. The
//! not-equal seal requires `~=` and literal arms. The two-name inequality seal
//! requires `~=` and a return of one of those bindings in each arm. The
//! two-name equality seal requires `==` and a canonical integer in each arm.
//! The two-name equality named-arms seal requires `==` and a return of one of
//! those bindings in each arm. The local-literal and mixed-arms seals require
//! one local and `<`. None owns this chunk, and this module does not own
//! theirs.
//!
//! Ten near-miss categories stay with the ordinary planner. The arm check
//! runs before the condition is planned, so a less-than the local-arms seal
//! declines, an equality the named-arms seal declines, here a float operand,
//! a not-equal the two-name inequality seal declines, two literals, a literal
//! arm and a float initialiser all still report `return in if/else arm`. A
//! two-statement arm reports `local declaration in if/else arm`. An `elseif`
//! reports `if with elseif`. A const local reports `const local` at the name.
//! A statement after the if still reports `return in if/else arm`, because
//! the arm gate runs first. The exact two-local `<` with named arms, the
//! exact two-local `~=` with named arms, the exact two-local `==` with named
//! arms and the exact one-local `<=` with canonical integer arms are not
//! among those ten. An empty then arm, no else and a trailing
//! return is not this shape, so `local n = 2` / `if n <= 3 then end` /
//! `return n` stays with the ordinary planner and keeps `if condition does
//! not support the <= operator` on the condition span.
//!
//! [`derive`] admits only the shape above. [`Witness::validate`] re-runs
//! [`derive`] and compares the pins and the static budget. The emitter
//! re-checks the instruction and local figures against the statements it
//! builds and the slots it allocates.
use super::*;
use ast::{BinOp, Expr, Name, NumberKind, Span, Stmt};

/// The chunk function. This shape declares no nested function.
const CHUNK_FUNCTION: u32 = 0;
/// The two numeric locals. No `_ENV`, no other declaration.
const BINDINGS: usize = 2;
/// The condition names each local once, and each arm returns one of them.
const NAME_USES: usize = 4;
/// The largest exact integer this seal treats as a finite bound.
const EXACT_INTEGER: u64 = 1 << 53;
/// Two slot stores, the branch, and the two scalar returns.
///
/// The emitter walks the two lets, the if, and one expression statement in
/// each arm. Those five statements are the instruction budget. The
/// less-or-equal is one expression inside the if, not another statement.
const EMITTED_STATEMENTS: u32 = 5;
/// The two local slots. The comparison and the arm loads allocate nothing else.
const EMITTED_LOCALS: u32 = 2;
/// Walked statement and expression nodes of the admitted chunk.
///
/// Two locals and their initialisers, the if, the comparison, the two
/// condition names, the two returns and their names.
const WALKED_NODES: u32 = 12;

/// One sealed terminal two-name less-or-equal whose arms return the locals.
///
/// The pins are the statement spans, the two initialisers as binary64 bits,
/// which binding each arm returns, the operand order and the budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    /// `[first local, second local, if, then return, else return]`.
    pub(in super::super) lines: [Span; 5],
    /// Initialisers in declaration order, binary64 bits.
    pub(in super::super) initialisers: [u64; 2],
    /// `true` when the then arm returns the first-declared local.
    pub(in super::super) then_returns_first: bool,
    /// `true` when the else arm returns the first-declared local.
    pub(in super::super) else_returns_first: bool,
    /// `true` when the first-declared local is the left operand of `<=`.
    pub(in super::super) first_on_left: bool,
    locals: [BindingId; 2],
    budget: Budget,
}

fn binding(unit: &Unit<'_>, name: &Name) -> Option<BindingId> {
    unit.resolution().bindings.iter().position(|candidate| {
        candidate.span == name.span
            && candidate.kind == resolve::BindingKind::Local
            && candidate.name == name.bytes
            && !candidate.const_binding
            && candidate.name != b"_ENV"
    })
}

fn role_use(unit: &Unit<'_>, expr: &Expr) -> Option<BindingId> {
    let Expr::Name { span, .. } = expr else {
        return None;
    };
    let site = unit.use_at(*span)?;
    let binding = site.binding?;
    (site.function_id == CHUNK_FUNCTION).then_some(binding)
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

fn binary(expr: &Expr, op: BinOp) -> Option<(&Expr, &Expr)> {
    let Expr::BinaryChain { base, steps, .. } = expr else {
        return None;
    };
    let [step] = steps.as_slice() else {
        return None;
    };
    (step.op == op).then_some((base.as_ref(), &step.expr))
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
        _ => 1,
    }
}

fn count_stmt(stmt: &Stmt) -> u32 {
    match stmt {
        Stmt::Local { values, .. } => 1 + values.exprs.iter().map(count_expr).sum::<u32>(),
        Stmt::If {
            arms, else_body, ..
        } => {
            let arms = arms
                .iter()
                .map(|arm| {
                    count_expr(&arm.cond) + arm.body.stmts.iter().map(count_stmt).sum::<u32>()
                })
                .sum::<u32>();
            let else_nodes = else_body
                .iter()
                .flat_map(|body| body.stmts.iter())
                .map(count_stmt)
                .sum::<u32>();
            1 + arms + else_nodes
        }
        Stmt::Return { values, .. } => 1 + values.exprs.iter().map(count_expr).sum::<u32>(),
        _ => 1,
    }
}

fn arm_returns_first(binding: BindingId, first: BindingId, second: BindingId) -> Option<bool> {
    if binding == first {
        Some(true)
    } else if binding == second {
        Some(false)
    } else {
        None
    }
}

/// Prove the exact chunk and pin both locals from the resolver, never from a
/// spelling-based guess. Operand order is the source order of the two names.
pub(super) fn derive(unit: &Unit<'_>) -> Option<Witness> {
    let [first_stmt, second_stmt, if_stmt] = unit.chunk().body.stmts.as_slice() else {
        return None;
    };
    let declared = |stmt: &Stmt| -> Option<(u64, BindingId)> {
        let Stmt::Local { names, values, .. } = stmt else {
            return None;
        };
        let [local_name] = names.as_slice() else {
            return None;
        };
        if local_name.const_binding {
            return None;
        }
        let [initialiser] = values.exprs.as_slice() else {
            return None;
        };
        let initialiser = canonical_integer(initialiser)?;
        let local = binding(unit, &local_name.name)?;
        Some((initialiser, local))
    };
    let (first_bits, first) = declared(first_stmt)?;
    let (second_bits, second) = declared(second_stmt)?;
    let Stmt::Local {
        names: first_names, ..
    } = first_stmt
    else {
        return None;
    };
    let Stmt::Local {
        names: second_names,
        ..
    } = second_stmt
    else {
        return None;
    };
    let [first_name] = first_names.as_slice() else {
        return None;
    };
    let [second_name] = second_names.as_slice() else {
        return None;
    };
    if first_name.name.bytes == second_name.name.bytes || first == second {
        return None;
    }

    let Stmt::If {
        arms,
        else_body: Some(else_body),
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
    let [else_return] = else_body.stmts.as_slice() else {
        return None;
    };
    let (cond_left, cond_right) = binary(&arm.cond, BinOp::Le)?;
    let left = role_use(unit, cond_left)?;
    let right = role_use(unit, cond_right)?;
    let first_on_left = if left == first && right == second {
        true
    } else if left == second && right == first {
        false
    } else {
        return None;
    };
    let then_binding = role_use(unit, returned(then_return)?)?;
    let else_binding = role_use(unit, returned(else_return)?)?;
    let then_returns_first = arm_returns_first(then_binding, first, second)?;
    let else_returns_first = arm_returns_first(else_binding, first, second)?;

    let resolution = unit.resolution();
    if resolution.bindings.len() != BINDINGS
        || resolution.uses.len() != NAME_USES
        || resolution.uses.iter().any(|site| {
            site.function_id != CHUNK_FUNCTION
                || !matches!(site.binding, Some(id) if id == first || id == second)
        })
        || resolution.bindings[first].function_id != CHUNK_FUNCTION
        || resolution.bindings[second].function_id != CHUNK_FUNCTION
        || resolution.bindings[first].kind != resolve::BindingKind::Local
        || resolution.bindings[second].kind != resolve::BindingKind::Local
        || resolution.bindings[first].const_binding
        || resolution.bindings[second].const_binding
    {
        return None;
    }
    let ast_nodes = count_stmt(first_stmt) + count_stmt(second_stmt) + count_stmt(if_stmt);
    // The constant records this seal's own count of the exact admitted tree.
    // A walker change refuses the chunk instead of moving the budget.
    if ast_nodes != WALKED_NODES {
        return None;
    }
    Some(Witness {
        lines: [
            stmt_span(first_stmt),
            stmt_span(second_stmt),
            stmt_span(if_stmt),
            stmt_span(then_return),
            stmt_span(else_return),
        ],
        initialisers: [first_bits, second_bits],
        then_returns_first,
        else_returns_first,
        first_on_left,
        locals: [first, second],
        // One block: the root chunk. The if is not a function frame. Two
        // resolver bindings, no call site and no host call. `ast_nodes` and
        // `plan_nodes` are the walked nodes; the ordinary plan stays empty.
        // `instructions` is the two lets, the if and the two arm returns the
        // emitter builds. `locals` is the two slots it allocates. The emitter
        // independently re-checks both against those statements and those slots.
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 1,
            bindings: BINDINGS as u32,
            call_sites: 0,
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
            ast_shape: "terminal two-name less-or-equal".into(),
            plan_shape: "different witness".into(),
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
    let callable = CallablePlan::TerminalTwoNameLe(Box::new(witness));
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
