//! The sealed synchronous table-returning call with three allocation points.
use super::super::host_owner;
use super::*;
use ast::{AssignTarget, BinOp, Expr, Name, NumberKind, Span, Stmt, Suffix};
use resolve::BindingKind;
use zero_arg_collect::direct_call_parts;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Slot {
    Source(BindingId),
    EarlierArg,
    LaterArg,
    CarryWeak,
    CarryKeep,
    CallerDiscard,
    ChildDiscard,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Operand {
    Local(Slot),
    Integer(u32),
    String(&'static str),
    Packet(Vec<Slot>),
    Sum(Vec<Operand>),
    Host(HostCallId, Vec<Operand>),
    Child(Slot, [Slot; 4]),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Bind {
        slot: Slot,
        at: Span,
        value: Operand,
        table: bool,
    },
    Closure {
        slot: Slot,
        at: Span,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Compiler(CompilerOp),
    Allocation,
    Option,
    OptionAbsent,
    Metatable,
    Length,
}

impl Target {
    fn origin(self) -> HostOrigin {
        match self {
            Self::Compiler(op) => HostOrigin::Compiler(op),
            Self::Allocation => HostOrigin::RunningCallAllocation,
            Self::Length => HostOrigin::TableLength,
            Self::Option | Self::OptionAbsent | Self::Metatable => HostOrigin::RunningCallControl,
        }
    }

    fn resolve(
        self,
        unit: &Unit<'_>,
        catalog: &HostApiCatalog,
        profile: &Profile,
        span: Span,
        phase: Phase,
    ) -> Result<HostTarget, PlanError> {
        let position = diagnostic_position(unit, span);
        let name = match self {
            Self::Allocation => return allocation_target(unit, span, phase),
            Self::Compiler(op) => profile
                .compiler_op(op)
                .map_or(op.name(), |target| target.name),
            Self::Option => host_owner::GC_OPTION,
            Self::OptionAbsent => host_owner::GC_OPTION_ABSENT,
            Self::Metatable => "lua_internal::set_metatable",
            Self::Length => RAW_LEN_HOST,
        };
        match phase {
            Phase::Validate => validate_target(catalog, profile, name, span, position),
            _ => resolve_target(catalog, profile, name, span, position),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RunningCallGc {
    pub caller: Vec<Action>,
    pub callee: Vec<Action>,
    pub params: [Slot; 4],
    pub returned: Slot,
    pub return_span: Span,
    pub finish: Operand,
    pub finish_span: Span,
    calls: Vec<(Target, Span)>,
    budget: Budget,
}

fn allocation_spec() -> HostTargetSpec {
    let packet = HostTypeSchema::Array(Box::new(HostTypeSchema::Unknown));
    spec(
        host_owner::NEW_TABLE_WITH_CALL_ROOTS,
        &[("roots", packet.clone())],
        packet,
    )
}

fn allocation_target(unit: &Unit<'_>, span: Span, phase: Phase) -> Result<HostTarget, PlanError> {
    let name = host_owner::NEW_TABLE_WITH_CALL_ROOTS;
    let catalog = host_owner::running_call_gc_catalog().map_err(|_| {
        error(
            unit,
            phase,
            span,
            PlanErrorKind::MissingCatalogEntry { name: name.into() },
        )
    })?;
    match_target_spec(
        &catalog,
        &allocation_spec(),
        name,
        span,
        diagnostic_position(unit, span),
        phase,
    )
}

fn local(stmt: &Stmt) -> Option<(&Name, &Expr)> {
    let Stmt::Local { names, values, .. } = stmt else {
        return None;
    };
    match (names.as_slice(), values.exprs.as_slice()) {
        ([name], [value]) if !name.const_binding => Some((&name.name, value)),
        _ => None,
    }
}

fn ret(stmt: &Stmt) -> Option<&Expr> {
    let Stmt::Return { values, .. } = stmt else {
        return None;
    };
    match values.exprs.as_slice() {
        [value] => Some(value),
        _ => None,
    }
}

fn assignment(stmt: &Stmt) -> Option<(&AssignTarget, &Expr)> {
    let Stmt::Assign {
        targets, values, ..
    } = stmt
    else {
        return None;
    };
    match (targets.as_slice(), values.exprs.as_slice()) {
        ([target], [value]) => Some((target, value)),
        _ => None,
    }
}

fn empty_table(expr: &Expr) -> bool {
    matches!(expr, Expr::Table { fields, .. } if fields.is_empty())
}

/// Route on the resolved positive conjunction, leaving exact role and operand
/// checks to the two independent walks of the selected seal.
pub(super) fn has_shape(unit: &Unit<'_>) -> bool {
    let [
        w,
        m,
        k,
        f,
        mode,
        Stmt::Call { .. },
        _,
        _,
        Stmt::Do { body, .. },
        Stmt::LocalFunction {
            name,
            const_binding: false,
            func,
            ..
        },
        suffix @ ..,
    ] = unit.chunk().body.stmts.as_slice()
    else {
        return false;
    };
    if ![w, m, k, f]
        .into_iter()
        .all(|stmt| local(stmt).is_some_and(|(_, value)| empty_table(value)))
        || !matches!(assignment(mode), Some((AssignTarget::Field { name, .. }, Expr::String { bytes, .. })) if name.bytes == b"__mode" && bytes == b"v")
        || func.params.len() != 2
        || func.vararg
        || func.self_param
    {
        return false;
    }
    let [orphan, link, install] = body.stmts.as_slice() else {
        return false;
    };
    let Some((orphan_name, value)) = local(orphan) else {
        return false;
    };
    let Some(orphan_id) = producer::declaration_id(unit, orphan_name, 0, BindingKind::Local).ok()
    else {
        return false;
    };
    let resolves_orphan = |value: &Expr| {
        matches!(value, Expr::Name { .. })
            && unit
                .use_at(value.span())
                .is_some_and(|site| site.binding == Some(orphan_id))
    };
    if !empty_table(value)
        || !matches!(assignment(link), Some((AssignTarget::Field { table, name, nav: false, .. }, value)) if name.bytes == b"self" && resolves_orphan(table) && resolves_orphan(value))
        || !matches!(assignment(install), Some((AssignTarget::Index { .. }, value)) if resolves_orphan(value))
    {
        return false;
    }
    let [_, child_table, Stmt::Assign { .. }, child_return] = func.body.stmts.as_slice() else {
        return false;
    };
    if !local(child_table).is_some_and(|(_, value)| empty_table(value))
        || !matches!(ret(child_return), Some(Expr::Name { .. }))
    {
        return false;
    }
    let (call, probe, finish) = match suffix {
        [_, call, _, probe, finish] | [_, _, call, _, probe, finish] => (call, probe, finish),
        _ => return false,
    };
    let Some((_, init)) = local(call) else {
        return false;
    };
    let Some((_, callee, _, [_, later])) = direct_call_parts(init) else {
        return false;
    };
    empty_table(later)
        && local(probe).is_some_and(|(_, value)| empty_table(value))
        && matches!(ret(finish), Some(Expr::BinaryChain { .. }))
        && producer::declaration_id(unit, name, 0, BindingKind::Function)
            .ok()
            .is_some_and(|id| {
                unit.use_at(callee)
                    .is_some_and(|site| site.binding == Some(id))
            })
}

struct Walk<'a, 'u> {
    unit: &'a Unit<'u>,
    phase: Phase,
    owner: u32,
    calls: Vec<(Target, Span)>,
}

impl Walk<'_, '_> {
    fn mismatch(&self, span: Span) -> PlanError {
        error(
            self.unit,
            self.phase,
            span,
            PlanErrorKind::UnsupportedStatement {
                shape: "running-call allocation GC role or operand",
            },
        )
    }

    fn declare(&self, name: &Name, kind: BindingKind) -> Result<Slot, PlanError> {
        producer::declaration_id(self.unit, name, self.owner, kind)
            .map(Slot::Source)
            .map_err(|_| self.mismatch(name.span))
    }

    fn check_local(&self, expr: &Expr, expected: Slot) -> Result<(), PlanError> {
        if let Slot::Source(binding) = expected
            && matches!(expr, Expr::Name { .. })
            && self
                .unit
                .use_at(expr.span())
                .is_some_and(|site| site.function_id == self.owner && site.binding == Some(binding))
        {
            return Ok(());
        }
        Err(self.mismatch(expr.span()))
    }

    fn call_parts<'a>(&self, expr: &'a Expr, spelling: &str) -> Result<&'a [Expr], PlanError> {
        let (_, callee, name, args) =
            direct_call_parts(expr).ok_or_else(|| self.mismatch(expr.span()))?;
        if name.bytes != spelling.as_bytes()
            || !self
                .unit
                .use_at(callee)
                .is_some_and(|site| site.function_id == self.owner && site.binding.is_none())
        {
            return Err(self.mismatch(callee));
        }
        Ok(args)
    }

    fn host(&mut self, target: Target, span: Span, args: Vec<Operand>) -> Operand {
        let id = self.calls.len() as HostCallId;
        self.calls.push((target, span));
        Operand::Host(id, args)
    }

    fn table(
        &mut self,
        stmt: &Stmt,
        packet: Option<Vec<Slot>>,
    ) -> Result<(Slot, Action), PlanError> {
        let (name, expr) = local(stmt).ok_or_else(|| self.mismatch(stmt_span(stmt)))?;
        if !empty_table(expr) {
            return Err(self.mismatch(expr.span()));
        }
        let slot = self.declare(name, BindingKind::Local)?;
        let value = match packet {
            Some(roots) => self.host(
                Target::Allocation,
                expr.span(),
                vec![Operand::Packet(roots)],
            ),
            None => self.host(Target::Compiler(CompilerOp::NewTable), expr.span(), vec![]),
        };
        Ok((slot, bind(slot, stmt_span(stmt), value, true)))
    }

    fn numeric_assignment<'a>(&self, stmt: &'a Stmt, slot: Slot) -> Result<&'a Expr, PlanError> {
        let Some((
            AssignTarget::Index {
                table,
                key,
                nav: false,
                ..
            },
            rhs,
        )) = assignment(stmt)
        else {
            return Err(self.mismatch(stmt_span(stmt)));
        };
        self.check_local(table, slot)?;
        if integer(key) != Some(1) {
            return Err(self.mismatch(key.span()));
        }
        Ok(rhs)
    }

    fn named_assignment<'a>(
        &self,
        stmt: &'a Stmt,
        slot: Slot,
        field: &str,
    ) -> Result<&'a Expr, PlanError> {
        let Some((
            AssignTarget::Field {
                table,
                name,
                nav: false,
                ..
            },
            rhs,
        )) = assignment(stmt)
        else {
            return Err(self.mismatch(stmt_span(stmt)));
        };
        self.check_local(table, slot)?;
        if name.bytes != field.as_bytes() {
            return Err(self.mismatch(name.span));
        }
        Ok(rhs)
    }

    fn write(&mut self, at: Span, table: Slot, key: Operand, rhs: Operand) -> Action {
        let value = self.host(
            Target::Compiler(CompilerOp::SetEdge),
            at,
            vec![Operand::Local(table), key, rhs],
        );
        bind(self.discard(), at, value, false)
    }

    fn discard(&self) -> Slot {
        if self.owner == 0 {
            Slot::CallerDiscard
        } else {
            Slot::ChildDiscard
        }
    }

    fn pacing(&mut self, stmt: &Stmt, stepmul: bool) -> Result<Action, PlanError> {
        let Stmt::Call { call, .. } = stmt else {
            return Err(self.mismatch(stmt_span(stmt)));
        };
        let args = self.call_parts(call, "collectgarbage")?;
        let (target, args) = match args {
            [name, value] if stepmul && literal(name, b"setstepmul") => {
                let n = integer(value)
                    .filter(|n| *n <= i32::MAX as u32)
                    .ok_or_else(|| self.mismatch(value.span()))?;
                (
                    Target::Option,
                    vec![Operand::String("setstepmul"), Operand::Integer(n)],
                )
            }
            [name, value] if !stepmul && literal(name, b"restart") && integer(value) == Some(0) => {
                (
                    Target::Option,
                    vec![Operand::String("restart"), Operand::Integer(0)],
                )
            }
            [name] if !stepmul && literal(name, b"stop") => {
                (Target::OptionAbsent, vec![Operand::String("stop")])
            }
            _ => return Err(self.mismatch(call.span())),
        };
        let value = self.host(target, call.span(), args);
        Ok(bind(self.discard(), stmt_span(stmt), value, false))
    }

    fn read(&mut self, expr: &Expr, slot: Slot) -> Result<Operand, PlanError> {
        if let Expr::SuffixChain { base, steps, .. } = expr
            && let [
                Suffix::Index {
                    key, nav: false, ..
                },
            ] = steps.as_slice()
        {
            self.check_local(base, slot)?;
            if integer(key) != Some(1) {
                return Err(self.mismatch(key.span()));
            }
            return Ok(self.host(
                Target::Compiler(CompilerOp::ReadNumber),
                expr.span(),
                vec![Operand::Local(slot), Operand::Integer(1)],
            ));
        }
        Err(self.mismatch(expr.span()))
    }

    fn length(&mut self, expr: &Expr, slot: Slot) -> Result<Operand, PlanError> {
        let [arg] = self.call_parts(expr, "rawlen")? else {
            return Err(self.mismatch(expr.span()));
        };
        self.check_local(arg, slot)?;
        Ok(self.host(Target::Length, expr.span(), vec![Operand::Local(slot)]))
    }

    fn sum<'a, const N: usize>(&self, expr: &'a Expr) -> Result<[&'a Expr; N], PlanError> {
        if let Expr::BinaryChain { base, steps, .. } = expr
            && steps.iter().all(|step| step.op == BinOp::Add)
            && let Ok(terms) = std::iter::once(base.as_ref())
                .chain(steps.iter().map(|step| &step.expr))
                .collect::<Vec<_>>()
                .try_into()
        {
            return Ok(terms);
        }
        Err(self.mismatch(expr.span()))
    }
}

fn bind(slot: Slot, at: Span, value: Operand, table: bool) -> Action {
    Action::Bind {
        slot,
        at,
        value,
        table,
    }
}

fn integer(expr: &Expr) -> Option<u32> {
    match expr {
        Expr::Number {
            raw,
            kind: NumberKind::Integer,
            ..
        } if raw.bytes().all(|b| b.is_ascii_digit()) => raw.parse().ok(),
        _ => None,
    }
}

fn literal(expr: &Expr, expected: &[u8]) -> bool {
    matches!(expr, Expr::String { bytes, .. } if bytes == expected)
}

fn derive(unit: &Unit<'_>, phase: Phase) -> Result<RunningCallGc, PlanError> {
    use Operand::{Integer, Local, Packet, String, Sum};
    use Slot::*;
    let block = &unit.chunk().body;
    let mut walk = Walk {
        unit,
        phase,
        owner: 0,
        calls: Vec::new(),
    };
    let [
        weak,
        mt,
        keep,
        first,
        mode,
        Stmt::Call { call: install, .. },
        save,
        seed,
        Stmt::Do { body: scoped, .. },
        Stmt::LocalFunction {
            span: decl,
            name,
            const_binding: false,
            func,
        },
        suffix @ ..,
    ] = block.stmts.as_slice()
    else {
        return Err(walk.mismatch(block.span));
    };
    let (weak, w) = walk.table(weak, None)?;
    let (mt, m) = walk.table(mt, None)?;
    let (keep, k) = walk.table(keep, None)?;
    let (first, f) = walk.table(first, None)?;
    let mut caller = vec![w, m, k, f];
    let rhs = walk.named_assignment(mode, mt, "__mode")?;
    if !literal(rhs, b"v") {
        return Err(walk.mismatch(rhs.span()));
    }
    caller.push(walk.write(stmt_span(mode), mt, String("__mode"), String("v")));
    let [owner, metatable] = walk.call_parts(install, "setmetatable")? else {
        return Err(walk.mismatch(install.span()));
    };
    walk.check_local(owner, weak)?;
    walk.check_local(metatable, mt)?;
    let value = walk.host(
        Target::Metatable,
        install.span(),
        vec![Local(weak), Local(mt)],
    );
    caller.push(bind(CallerDiscard, install.span(), value, false));
    for (stmt, slot) in [(save, keep), (seed, first)] {
        let value = walk.numeric_assignment(stmt, slot)?;
        let n = integer(value)
            .filter(|n| *n <= 65535)
            .ok_or_else(|| walk.mismatch(value.span()))?;
        caller.push(walk.write(stmt_span(stmt), slot, Integer(1), Integer(n)));
    }
    let [orphan, link, store] = scoped.stmts.as_slice() else {
        return Err(walk.mismatch(scoped.span));
    };
    let (orphan, o) = walk.table(orphan, None)?;
    caller.push(o);
    walk.check_local(walk.named_assignment(link, orphan, "self")?, orphan)?;
    caller.push(walk.write(stmt_span(link), orphan, String("self"), Local(orphan)));
    walk.check_local(walk.numeric_assignment(store, weak)?, orphan)?;
    caller.push(walk.write(stmt_span(store), weak, Integer(1), Local(orphan)));
    let lexical = walk.declare(name, BindingKind::Function)?;
    caller.push(Action::Closure {
        slot: lexical,
        at: *decl,
    });

    let [a, b] = func.params.as_slice() else {
        return Err(walk.mismatch(*decl));
    };
    let [pace, table, write, returned] = func.body.stmts.as_slice() else {
        return Err(walk.mismatch(func.body.span));
    };
    if func.vararg || func.self_param {
        return Err(walk.mismatch(*decl));
    }
    walk.owner = unit
        .resolution()
        .bindings
        .iter()
        .find(|binding| {
            binding.span == a.span && binding.kind == BindingKind::Param && binding.function_id != 0
        })
        .ok_or_else(|| walk.mismatch(a.span))?
        .function_id;
    let a = walk.declare(a, BindingKind::Param)?;
    let b = walk.declare(b, BindingKind::Param)?;
    let params = [a, b, CarryWeak, CarryKeep];
    let child_pace = walk.pacing(pace, false)?;
    let (r, child_table) = walk.table(table, Some(vec![CarryWeak, CarryKeep, a, b]))?;
    let rhs = walk.numeric_assignment(write, r)?;
    let [read, len] = walk.sum(rhs)?;
    let read = walk.read(read, a)?;
    let len = walk.length(len, b)?;
    let child_write = walk.write(stmt_span(write), r, Integer(1), Sum(vec![read, len]));
    let child_ret = ret(returned).ok_or_else(|| walk.mismatch(stmt_span(returned)))?;
    walk.check_local(child_ret, r)?;
    let return_span = child_ret.span();
    walk.owner = 0;

    let (step, a1, init, a3, probe, finish) = match suffix {
        [step, a1, init, a3, probe, finish] => (Some(step), a1, init, a3, probe, finish),
        [a1, init, a3, probe, finish] => (None, a1, init, a3, probe, finish),
        _ => return Err(walk.mismatch(block.span)),
    };
    if let Some(step) = step {
        caller.push(walk.pacing(step, true)?);
    }
    caller.push(walk.pacing(a1, false)?);
    let (result, call) = local(init).ok_or_else(|| walk.mismatch(stmt_span(init)))?;
    let (_, callee, _, [earlier, later]) =
        direct_call_parts(call).ok_or_else(|| walk.mismatch(call.span()))?
    else {
        return Err(walk.mismatch(call.span()));
    };
    let Slot::Source(function) = lexical else {
        unreachable!()
    };
    if !unit
        .use_at(callee)
        .is_some_and(|use_| use_.function_id == 0 && use_.binding == Some(function))
    {
        return Err(walk.mismatch(callee));
    }
    walk.check_local(earlier, first)?;
    if !empty_table(later) {
        return Err(walk.mismatch(later.span()));
    }
    caller.push(bind(EarlierArg, earlier.span(), Local(first), true));
    let allocation = walk.host(
        Target::Allocation,
        later.span(),
        vec![Packet(vec![weak, keep, EarlierArg])],
    );
    caller.push(bind(LaterArg, later.span(), allocation, true));
    let result = walk.declare(result, BindingKind::Local)?;
    caller.push(bind(
        result,
        call.span(),
        Operand::Child(lexical, [EarlierArg, LaterArg, weak, keep]),
        true,
    ));
    caller.push(walk.pacing(a3, false)?);
    let (probe, a3) = walk.table(probe, Some(vec![weak, keep, result]))?;
    caller.push(a3);
    let value = ret(finish).ok_or_else(|| walk.mismatch(stmt_span(finish)))?;
    let [read_result, read_keep, len_weak, len_probe] = walk.sum(value)?;
    let sum = vec![
        walk.read(read_result, result)?,
        walk.read(read_keep, keep)?,
        walk.length(len_weak, weak)?,
        walk.length(len_probe, probe)?,
    ];
    let finish_span = stmt_span(finish);
    let finish = walk.host(
        Target::Compiler(CompilerOp::ReturnScalar),
        finish_span,
        vec![Sum(sum)],
    );
    let callee = vec![child_pace, child_table, child_write];
    let mut nodes = Vec::new();
    ast_block_shape(block, &mut nodes);
    ast_block_shape(&func.body, &mut nodes);
    let nodes = 1 + func.params.len() as u32 + counted_nodes(&nodes) as u32;
    let bindings = unit.resolution().bindings.len() as u32;
    Ok(RunningCallGc {
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 3,
            bindings,
            call_sites: 8 + u32::from(step.is_some()), // setmetatable, three pacing, three rawlen, one lexical call
            host_calls: walk.calls.len() as u32,
            ast_nodes: nodes,
            plan_nodes: nodes,
            instructions: (caller.len() + callee.len() + 1) as u32,
            locals: bindings + 6,
        },
        caller,
        callee,
        params,
        returned: r,
        return_span,
        finish,
        finish_span,
        calls: walk.calls,
    })
}

impl RunningCallGc {
    pub(super) fn validate_calls(
        &self,
        unit: &Unit<'_>,
        catalog: &HostApiCatalog,
        draft: &PlanDraft<'_>,
        next: &mut usize,
        profile: &Profile,
    ) -> Result<(), PlanError> {
        let actual = derive(unit, Phase::Validate)?;
        let wrong_action_span = actual
            .caller
            .iter()
            .zip(&self.caller)
            .chain(actual.callee.iter().zip(&self.callee))
            .find_map(|(expected, provided)| {
                (expected != provided).then_some(match expected {
                    Action::Bind { at, .. } | Action::Closure { at, .. } => *at,
                })
            });
        if actual != *self
            || draft.budget != actual.budget
            || !draft.chunk.stmts.is_empty()
            || !draft.bindings.is_empty()
            || !draft.sites.is_empty()
        {
            return Err(error(
                unit,
                Phase::Validate,
                wrong_action_span.unwrap_or(draft.chunk.span),
                PlanErrorKind::ShapeMismatch {
                    ast_shape: "sealed running-call root recipes".into(),
                    plan_shape: "different running-call plan".into(),
                },
            ));
        }
        for (index, (kind, span)) in actual.calls.into_iter().enumerate() {
            let id = index as HostCallId;
            mark_call(unit, draft, next, id, kind.origin(), span)?;
            let expected = kind.resolve(unit, catalog, profile, span, Phase::Validate)?;
            if draft.calls[index].target != expected {
                return Err(error(
                    unit,
                    Phase::Validate,
                    span,
                    PlanErrorKind::CallOwnerMismatch { call: id },
                ));
            }
        }
        Ok(())
    }
}

pub(super) fn seal<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    finish_seal(unit, catalog, profile, derive(unit, Phase::Plan)?)
}

fn finish_seal<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    plan: RunningCallGc,
) -> Result<PlannedUnit, PlanError> {
    let root_limit = profile.caps.collection_roots.min(S1A_ROOT_SLOTS);
    if root_limit < 5 {
        return Err(cap_error(
            unit,
            "collection_roots",
            5,
            root_limit,
            plan.return_span,
        ));
    }
    let mut planner = Planner::new(unit, catalog, profile, root_limit);
    for &(kind, span) in &plan.calls {
        planner.push_call(
            span,
            kind.origin(),
            kind.resolve(unit, catalog, profile, span, Phase::Plan)?,
        )?;
    }
    planner.budget = plan.budget;
    let span = unit.chunk().body.span;
    let mut draft = planner.into_draft(BlockPlan {
        span,
        stmts: vec![],
    });
    let callable = CallablePlan::RunningCallGc(Box::new(plan));
    validate_sites_and_calls(unit, catalog, profile, &draft, Some(&callable))?;
    let private = host_owner::running_call_gc_catalog().map_err(|_| {
        error(
            unit,
            Phase::Validate,
            span,
            PlanErrorKind::MissingCatalogEntry {
                name: host_owner::NEW_TABLE_WITH_CALL_ROOTS.into(),
            },
        )
    })?;
    validate_imports_with(
        unit,
        catalog,
        profile,
        &draft,
        &[(
            host_owner::NEW_TABLE_WITH_CALL_ROOTS,
            &private,
            allocation_spec(),
        )],
    )?;
    draft.budget.locals += 1; // Core's hidden callable slot.
    check_caps(unit, &draft)?;
    draft.budget.locals -= 1;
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

#[cfg(test)]
pub(crate) fn seal_with_forged_packet(
    source: &str,
    catalog: &HostApiCatalog,
    site: usize,
    change: impl FnOnce(&mut Vec<Slot>),
) -> Result<PlannedUnit, PlanError> {
    let profile = s1a_profile();
    let unit = analyze_with_caps(source, profile.caps)?;
    let mut plan = derive(&unit, Phase::Plan)?;
    let mut packets = plan
        .caller
        .iter_mut()
        .chain(&mut plan.callee)
        .filter_map(|action| {
            if let Action::Bind {
                value: Operand::Host(_, args),
                ..
            } = action
                && let [Operand::Packet(roots)] = args.as_mut_slice()
            {
                Some(roots)
            } else {
                None
            }
        });
    change(
        packets
            .nth(site)
            .expect("one of the three real allocation recipes"),
    );
    finish_seal(&unit, catalog, profile, plan)
}
