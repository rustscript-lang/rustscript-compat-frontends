//! Certificate for the restricted object-index/local parallel assignment.
use super::*;
use ast::{AssignTarget, BinOp, Expr, Name, NumberKind, Span, Stmt, Suffix};
use resolve::{Binding, BindingKind};
use zero_arg_collect::direct_call_parts;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Slot {
    Local(BindingId),
    Before(BindingId),
    After(BindingId),
    SavedReceiver(BindingId),
    SavedKey,
    SavedFirst,
    Carry(u8),
    Discard(u32),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ValuePlan {
    Read(Slot),
    Integer(u32),
    Text(&'static str),
    Packet(Vec<Slot>),
    Host(HostCallId, Vec<Self>),
    Add(Box<Self>, Box<Self>),
    Invoke(Slot, [Slot; 4]),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    Table(Slot, ValuePlan),
    Closure(Slot),
    Discard(Slot, ValuePlan),
    Rebind(Slot, ValuePlan),
    Finish(ValuePlan),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Action(pub Span, pub Effect);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Evidence {
    Node(Span),
    Block(Span),
    Declare(BindingId, Binding),
    Use(Span, u32, Option<BindingId>, bool, Option<Slot>),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ParallelAssignmentGc {
    pub caller: Vec<Action>,
    pub child: Vec<Action>,
    pub params: [Slot; 4],
    pub returned: (Span, Slot),
    evidence: Vec<Evidence>,
    calls: Vec<(HostRole, Span)>,
    budget: Budget,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostRole {
    Compiler(CompilerOp),
    Allocate,
    Pace,
    Metatable,
    Length,
}

impl HostRole {
    fn origin(self) -> HostOrigin {
        match self {
            Self::Compiler(op) => HostOrigin::Compiler(op),
            Self::Allocate => HostOrigin::RunningCallAllocation,
            Self::Pace | Self::Metatable => HostOrigin::RunningCallControl,
            Self::Length => HostOrigin::TableLength,
        }
    }

    fn target(
        self,
        walk: &Shape<'_, '_>,
        catalogs: &Catalogs<'_>,
        at: Span,
    ) -> Result<HostTarget, PlanError> {
        let position = diagnostic_position(walk.unit, at);
        let name = match self {
            Self::Compiler(op) => catalogs
                .profile
                .compiler_op(op)
                .map_or(op.name(), |s| s.name),
            Self::Allocate => {
                return match_target_spec(
                    &catalogs.allocation,
                    &allocation_spec(),
                    super::super::host_owner::NEW_TABLE_WITH_CALL_ROOTS,
                    at,
                    position,
                    walk.phase,
                );
            }
            Self::Pace => super::super::host_owner::GC_OPTION,
            Self::Metatable => "lua_internal::set_metatable",
            Self::Length => RAW_LEN_HOST,
        };
        if walk.phase == Phase::Validate {
            validate_target(catalogs.main, catalogs.profile, name, at, position)
        } else {
            resolve_target(catalogs.main, catalogs.profile, name, at, position)
        }
    }
}

struct Catalogs<'a> {
    main: &'a HostApiCatalog,
    profile: &'a Profile,
    allocation: std::sync::Arc<HostApiCatalog>,
}

fn allocation_spec() -> HostTargetSpec {
    let carrier = HostTypeSchema::Array(Box::new(HostTypeSchema::Unknown));
    spec(
        super::super::host_owner::NEW_TABLE_WITH_CALL_ROOTS,
        &[("roots", carrier.clone())],
        carrier,
    )
}

fn local(stmt: &Stmt) -> Option<(&Name, &Expr)> {
    match stmt {
        Stmt::Local { names, values, .. } => match (names.as_slice(), values.exprs.as_slice()) {
            ([name], [value]) if !name.const_binding => Some((&name.name, value)),
            _ => None,
        },
        _ => None,
    }
}

fn empty(value: &Expr) -> bool {
    matches!(value, Expr::Table { fields, .. } if fields.is_empty())
}

fn binding_at<'a>(unit: &'a Unit<'_>, name: &Name) -> Option<(BindingId, &'a Binding)> {
    unit.resolution()
        .bindings
        .iter()
        .enumerate()
        .find(|(_, b)| b.span == name.span)
}

fn name_read(unit: &Unit<'_>, expr: &Expr) -> Option<BindingId> {
    if !matches!(expr, Expr::Name { .. }) {
        return None;
    }
    unit.use_at(expr.span())?.binding
}

// Only a complete source match selects this seal. Near misses keep the
// original route and diagnostics; sealing validates the derived plan separately.
pub(super) fn has_shape(unit: &Unit<'_>) -> bool {
    has_skeleton(unit) && derive(unit, Phase::Plan).is_ok()
}

fn has_skeleton(unit: &Unit<'_>) -> bool {
    let [
        w,
        m,
        t,
        k,
        f,
        Stmt::Assign { .. },
        Stmt::Call { .. },
        Stmt::Assign { .. },
        Stmt::Do { body, .. },
        Stmt::LocalFunction {
            name,
            func,
            const_binding: false,
            ..
        },
        Stmt::Call { .. },
        Stmt::Call { .. },
        Stmt::Assign {
            targets, values, ..
        },
        Stmt::Call { .. },
        Stmt::Local { .. },
        Stmt::Return { .. },
    ] = unit.chunk().body.stmts.as_slice()
    else {
        return false;
    };
    let [
        AssignTarget::Index {
            table,
            key,
            nav: false,
            ..
        },
        AssignTarget::Name(dest),
    ] = targets.as_slice()
    else {
        return false;
    };
    let [first, rhs] = values.exprs.as_slice() else {
        return false;
    };
    let Some((_, callee, _, [])) = direct_call_parts(rhs) else {
        return false;
    };
    let [fresh, Stmt::Assign { .. }, Stmt::Return { .. }] = func.body.stmts.as_slice() else {
        return false;
    };
    let [orphan, Stmt::Assign { .. }, Stmt::Assign { .. }] = body.stmts.as_slice() else {
        return false;
    };

    [w, m, t, k, f, orphan, fresh]
        .into_iter()
        .all(|stmt| local(stmt).is_some_and(|(_, v)| empty(v)))
        && !func.vararg
        && !func.self_param
        && func.params.is_empty()
        && matches!(key.as_ref(), Expr::Name { .. })
        && matches!(first, Expr::Name { .. })
        && name_read(unit, table).is_some_and(|b| {
            unit.use_at(dest.span)
                .is_some_and(|u| u.function_id == 0 && u.binding == Some(b))
        })
        && binding_at(unit, name).is_some_and(|(b, decl)| {
            decl.kind == BindingKind::Function
                && unit
                    .use_at(callee)
                    .is_some_and(|u| u.function_id == 0 && u.binding == Some(b))
        })
}

struct Shape<'a, 'src> {
    unit: &'a Unit<'src>,
    phase: Phase,
    owner: u32,
    evidence: Vec<Evidence>,
    calls: Vec<(HostRole, Span)>,
    source_calls: u32,
}

impl<'a, 'src> Shape<'a, 'src> {
    fn new(unit: &'a Unit<'src>, phase: Phase) -> Self {
        Self {
            unit,
            phase,
            owner: 0,
            evidence: vec![],
            calls: vec![],
            source_calls: 0,
        }
    }

    fn reject(&self, at: Span) -> PlanError {
        error(
            self.unit,
            self.phase,
            at,
            PlanErrorKind::ShapeMismatch {
                ast_shape: "restricted parallel assignment roles and source order".into(),
                plan_shape: "different assignment role or operation".into(),
            },
        )
    }

    fn need(&self, ok: bool, at: Span) -> Result<(), PlanError> {
        if ok { Ok(()) } else { Err(self.reject(at)) }
    }

    fn node(&mut self, at: Span) {
        self.evidence.push(Evidence::Node(at));
    }

    fn declare(&mut self, name: &Name, kind: BindingKind) -> Result<BindingId, PlanError> {
        let (id, b) = binding_at(self.unit, name).ok_or_else(|| self.reject(name.span))?;
        self.need(
            b.kind == kind && b.function_id == self.owner && !b.const_binding,
            name.span,
        )?;
        self.evidence.push(Evidence::Declare(id, b.clone()));
        Ok(id)
    }

    fn name_use(
        &mut self,
        at: Span,
        id: Option<BindingId>,
        write: bool,
        slot: Option<Slot>,
    ) -> Result<(), PlanError> {
        let u = self.unit.use_at(at).ok_or_else(|| self.reject(at))?;
        self.need(u.binding == id && u.function_id == self.owner, at)?;
        if let Some(id) = id {
            let b = &self.unit.resolution().bindings[id];
            self.need(
                b.function_id == self.owner
                    && b.visible_from <= at.start
                    && at.end <= b.visible_to
                    && (!write || !b.const_binding),
                at,
            )?;
        }
        self.evidence
            .push(Evidence::Use(at, u.function_id, id, write, slot));
        Ok(())
    }

    fn read(&mut self, expr: &Expr, id: BindingId, slot: Slot) -> Result<ValuePlan, PlanError> {
        self.need(matches!(expr, Expr::Name { .. }), expr.span())?;
        self.node(expr.span());
        self.name_use(expr.span(), Some(id), false, Some(slot))?;
        Ok(ValuePlan::Read(slot))
    }

    fn number(&mut self, expr: &Expr, expected: u32) -> Result<ValuePlan, PlanError> {
        self.need(matches!(expr, Expr::Number { raw, kind: NumberKind::Integer, .. } if raw.parse::<u32>() == Ok(expected)), expr.span())?;
        self.node(expr.span());
        Ok(ValuePlan::Integer(expected))
    }

    fn text(&mut self, expr: &Expr, expected: &'static str) -> Result<ValuePlan, PlanError> {
        self.need(
            matches!(expr, Expr::String { bytes, .. } if bytes == expected.as_bytes()),
            expr.span(),
        )?;
        self.node(expr.span());
        Ok(ValuePlan::Text(expected))
    }

    fn direct<'e>(
        &mut self,
        expr: &'e Expr,
        builtin: Option<&str>,
        id: Option<BindingId>,
    ) -> Result<&'e [Expr], PlanError> {
        let (span, base, name, args) =
            direct_call_parts(expr).ok_or_else(|| self.reject(expr.span()))?;
        self.node(span);
        self.node(base);
        if let Some(builtin) = builtin {
            self.need(name.is(builtin), base)?;
        }
        self.name_use(base, id, false, id.map(Slot::Local))?;
        self.source_calls += 1;
        Ok(args)
    }

    fn host(&mut self, role: HostRole, at: Span, args: Vec<ValuePlan>) -> ValuePlan {
        let id = self.calls.len() as HostCallId;
        self.calls.push((role, at));
        ValuePlan::Host(id, args)
    }

    fn table(
        &mut self,
        stmt: &Stmt,
        packet: Option<Vec<Slot>>,
        before: bool,
    ) -> Result<(BindingId, Action), PlanError> {
        let at = stmt_span(stmt);
        let (name, expr) = local(stmt).ok_or_else(|| self.reject(at))?;
        self.node(at);
        let id = self.declare(name, BindingKind::Local)?;
        self.need(empty(expr), expr.span())?;
        self.node(expr.span());
        let (role, args) = packet.map_or(
            (HostRole::Compiler(CompilerOp::NewTable), vec![]),
            |packet| (HostRole::Allocate, vec![ValuePlan::Packet(packet)]),
        );
        let v = self.host(role, expr.span(), args);
        let slot = if before {
            Slot::Before(id)
        } else {
            Slot::Local(id)
        };
        Ok((id, Action(at, Effect::Table(slot, v))))
    }

    fn write_parts<'s>(
        &mut self,
        stmt: &'s Stmt,
    ) -> Result<(&'s AssignTarget, &'s Expr), PlanError> {
        let at = stmt_span(stmt);
        self.node(at);
        if let Stmt::Assign {
            targets, values, ..
        } = stmt
            && let ([target], [value]) = (targets.as_slice(), values.exprs.as_slice())
        {
            self.node(target.span());
            return Ok((target, value));
        }
        Err(self.reject(at))
    }

    fn field<'e>(
        &mut self,
        stmt: &'e Stmt,
        receiver: BindingId,
        field: &'static str,
    ) -> Result<&'e Expr, PlanError> {
        let (target, value) = self.write_parts(stmt)?;
        let AssignTarget::Field {
            table,
            name,
            nav: false,
            ..
        } = target
        else {
            return Err(self.reject(target.span()));
        };
        self.read(table, receiver, Slot::Local(receiver))?;
        self.need(name.is(field), name.span)?;
        Ok(value)
    }

    fn index<'e>(
        &mut self,
        stmt: &'e Stmt,
        receiver: BindingId,
        n: u32,
    ) -> Result<&'e Expr, PlanError> {
        let (target, value) = self.write_parts(stmt)?;
        let AssignTarget::Index {
            table,
            key,
            nav: false,
            ..
        } = target
        else {
            return Err(self.reject(target.span()));
        };
        self.read(table, receiver, Slot::Local(receiver))?;
        self.number(key, n)?;
        Ok(value)
    }

    fn effect(&mut self, role: HostRole, at: Span, args: Vec<ValuePlan>) -> Action {
        let v = self.host(role, at, args);
        Action(at, Effect::Discard(Slot::Discard(self.owner), v))
    }

    fn stmt_call<'e>(
        &mut self,
        stmt: &'e Stmt,
        builtin: &str,
    ) -> Result<(Span, &'e [Expr]), PlanError> {
        self.node(stmt_span(stmt));
        let Stmt::Call { call, .. } = stmt else {
            return Err(self.reject(stmt_span(stmt)));
        };
        Ok((call.span(), self.direct(call, Some(builtin), None)?))
    }

    fn pace(&mut self, stmt: &Stmt, mode: &'static str, n: u32) -> Result<Action, PlanError> {
        let (at, args) = self.stmt_call(stmt, "collectgarbage")?;
        let [arg, value] = args else {
            return Err(self.reject(at));
        };
        let arg = self.text(arg, mode)?;
        let value = self.number(value, n)?;
        Ok(self.effect(HostRole::Pace, at, vec![arg, value]))
    }

    fn ret<'e>(&mut self, stmt: &'e Stmt) -> Result<&'e Expr, PlanError> {
        let at = stmt_span(stmt);
        self.node(at);
        if let Stmt::Return { values, .. } = stmt
            && let [value] = values.exprs.as_slice()
        {
            return Ok(value);
        }
        Err(self.reject(at))
    }

    fn length(&mut self, expr: &Expr, id: BindingId) -> Result<ValuePlan, PlanError> {
        let [arg] = self.direct(expr, Some("rawlen"), None)? else {
            return Err(self.reject(expr.span()));
        };
        let arg = self.read(arg, id, Slot::Local(id))?;
        Ok(self.host(HostRole::Length, expr.span(), vec![arg]))
    }
}

fn derive(unit: &Unit<'_>, phase: Phase) -> Result<ParallelAssignmentGc, PlanError> {
    use Effect::{Closure, Finish, Rebind, Table};
    use Slot::*;
    use ValuePlan::{Add, Integer, Read, Text};
    let mut s = Shape::new(unit, phase);
    let root = &unit.chunk().body;
    s.evidence.push(Evidence::Block(root.span));
    let [
        weak,
        meta,
        old,
        key,
        first,
        mode,
        install,
        weak_one,
        seed,
        make,
        step,
        restart,
        assign,
        resume,
        probe,
        finish,
    ] = root.stmts.as_slice()
    else {
        return Err(s.reject(root.span));
    };
    let (w, a) = s.table(weak, None, false)?;
    let (m, b) = s.table(meta, None, false)?;
    let (t, c) = s.table(old, None, true)?;
    let (k, d) = s.table(key, None, false)?;
    let (f, e) = s.table(first, None, false)?;
    let mut caller = vec![a, b, c, d, e];
    let write = HostRole::Compiler(CompilerOp::SetEdge);
    let value = s.field(mode, m, "__mode")?;
    let value = s.text(value, "v")?;
    caller.push(s.effect(
        write,
        stmt_span(mode),
        vec![Read(Local(m)), Text("__mode"), value],
    ));
    let (install_at, args) = s.stmt_call(install, "setmetatable")?;
    let [receiver, meta] = args else {
        return Err(s.reject(install_at));
    };
    let receiver = s.read(receiver, w, Local(w))?;
    let meta = s.read(meta, m, Local(m))?;
    caller.push(s.effect(HostRole::Metatable, install_at, vec![receiver, meta]));
    let value = s.index(weak_one, w, 1)?;
    let value = s.read(value, t, Before(t))?;
    caller.push(s.effect(
        write,
        stmt_span(weak_one),
        vec![Read(Local(w)), Integer(1), value],
    ));
    let Stmt::Do { span, body } = seed else {
        return Err(s.reject(stmt_span(seed)));
    };
    s.node(*span);
    s.evidence.push(Evidence::Block(body.span));
    let [orphan, link, weak_two] = body.stmts.as_slice() else {
        return Err(s.reject(body.span));
    };
    let (o, action) = s.table(orphan, None, false)?;
    caller.push(action);
    let value = s.field(link, o, "self")?;
    let value = s.read(value, o, Local(o))?;
    caller.push(s.effect(
        write,
        stmt_span(link),
        vec![Read(Local(o)), Text("self"), value],
    ));
    let value = s.index(weak_two, w, 2)?;
    let value = s.read(value, o, Local(o))?;
    caller.push(s.effect(
        write,
        stmt_span(weak_two),
        vec![Read(Local(w)), Integer(2), value],
    ));
    let Stmt::LocalFunction {
        span,
        name,
        func,
        const_binding: false,
    } = make
    else {
        return Err(s.reject(stmt_span(make)));
    };
    s.node(*span);
    let function = s.declare(name, BindingKind::Function)?;
    caller.push(Action(*span, Closure(Local(function))));
    s.need(
        func.params.is_empty() && !func.vararg && !func.self_param,
        func.span,
    )?;
    s.evidence.push(Evidence::Block(func.body.span));
    let [allocate, marker, returned] = func.body.stmts.as_slice() else {
        return Err(s.reject(func.body.span));
    };
    let (fresh, _) = local(allocate).ok_or_else(|| s.reject(stmt_span(allocate)))?;
    s.owner = binding_at(unit, fresh)
        .filter(|(_, b)| b.function_id != 0)
        .ok_or_else(|| s.reject(fresh.span))?
        .1
        .function_id;
    let params = [Carry(0), Carry(1), Carry(2), Carry(3)];
    let (n, allocation) = s.table(allocate, Some(params.to_vec()), false)?;
    let value = s.index(marker, n, 1)?;
    let value = s.number(value, 23)?;
    let child = vec![
        allocation,
        s.effect(
            write,
            stmt_span(marker),
            vec![Read(Local(n)), Integer(1), value],
        ),
    ];
    let ret = s.ret(returned)?;
    s.read(ret, n, Local(n))?;
    let returned = (ret.span(), Local(n));
    s.owner = 0;
    caller.push(s.pace(step, "setstepmul", 200)?);
    caller.push(s.pace(restart, "restart", 0)?);

    let Stmt::Assign {
        span,
        targets,
        values,
    } = assign
    else {
        return Err(s.reject(stmt_span(assign)));
    };
    s.node(*span);
    let [
        left @ AssignTarget::Index {
            table,
            key,
            nav: false,
            ..
        },
        AssignTarget::Name(dest),
    ] = targets.as_slice()
    else {
        return Err(s.reject(*span));
    };
    s.node(left.span());
    let receiver = s.read(table, t, Before(t))?;
    let object_key = s.read(key, k, Local(k))?;
    s.node(dest.span);
    s.name_use(dest.span, Some(t), true, Some(After(t)))?;
    let [first, rhs] = values.exprs.as_slice() else {
        return Err(s.reject(values.span));
    };
    let first_value = s.read(first, f, Local(f))?;
    let args = s.direct(rhs, None, Some(function))?;
    s.need(args.is_empty(), rhs.span())?;
    caller.extend([
        Action(table.span(), Table(SavedReceiver(t), receiver)),
        Action(key.span(), Table(SavedKey, object_key)),
        Action(first.span(), Table(SavedFirst, first_value)),
        Action(
            dest.span,
            Rebind(
                After(t),
                ValuePlan::Invoke(
                    Local(function),
                    [Local(w), SavedReceiver(t), SavedKey, SavedFirst],
                ),
            ),
        ),
        s.effect(
            write,
            left.span(),
            vec![Read(SavedReceiver(t)), Read(SavedKey), Read(SavedFirst)],
        ),
    ]);
    // No reads of a saved assignment slot occur past the successful left write.
    caller.push(s.pace(resume, "restart", 0)?);
    let (p, action) = s.table(probe, Some(vec![Local(w), After(t)]), false)?;
    caller.push(action);
    let sum = s.ret(finish)?;
    s.node(sum.span());
    let Expr::BinaryChain { base, steps, .. } = sum else {
        return Err(s.reject(sum.span()));
    };
    let [second, third] = steps.as_slice() else {
        return Err(s.reject(sum.span()));
    };
    let Expr::SuffixChain {
        base: owner, steps, ..
    } = base.as_ref()
    else {
        return Err(s.reject(base.span()));
    };
    let [
        Suffix::Index {
            key, nav: false, ..
        },
    ] = steps.as_slice()
    else {
        return Err(s.reject(base.span()));
    };
    s.node(base.span());
    let owner = s.read(owner, t, After(t))?;
    let index = s.number(key, 1)?;
    s.source_calls += 1; // Indexed read has its own compiler-host site.
    let a = s.host(
        HostRole::Compiler(CompilerOp::ReadNumber),
        base.span(),
        vec![owner, index],
    );
    s.need(second.op == BinOp::Add, second.expr.span())?;
    let b = s.length(&second.expr, w)?;
    s.need(third.op == BinOp::Add, third.expr.span())?;
    let c = s.length(&third.expr, p)?;
    let finish_at = stmt_span(finish);
    let result = s.host(
        HostRole::Compiler(CompilerOp::ReturnScalar),
        finish_at,
        vec![Add(Box::new(Add(Box::new(a), Box::new(b))), Box::new(c))],
    );
    caller.push(Action(finish_at, Finish(result)));

    let bindings = unit.resolution().bindings.len() as u32;
    let ast_nodes = s
        .evidence
        .iter()
        .filter(|node| matches!(node, Evidence::Node(_)))
        .count() as u32;
    let blocks = s
        .evidence
        .iter()
        .filter(|node| matches!(node, Evidence::Block(_)))
        .count() as u32;
    let budget = Budget {
        source_bytes: unit.source_len(),
        blocks,
        bindings,
        call_sites: s.source_calls,
        host_calls: s.calls.len() as u32,
        ast_nodes,
        plan_nodes: ast_nodes,
        instructions: (caller.len() + child.len()) as u32,
        locals: bindings + 3 + params.len() as u32 + 2,
    };
    Ok(ParallelAssignmentGc {
        caller,
        child,
        params,
        returned,
        evidence: s.evidence,
        calls: s.calls,
        budget,
    })
}

impl ParallelAssignmentGc {
    pub(super) fn validate(
        &self,
        unit: &Unit<'_>,
        catalog: &HostApiCatalog,
        profile: &Profile,
        draft: &PlanDraft<'_>,
        next: &mut usize,
    ) -> Result<(), PlanError> {
        let walk = Shape::new(unit, Phase::Validate);
        let expected = derive(unit, Phase::Validate)?;
        for (want, got) in expected.evidence.iter().zip(&self.evidence) {
            if want != got {
                return Err(walk.reject(match want {
                    Evidence::Node(at) | Evidence::Block(at) | Evidence::Use(at, ..) => *at,
                    Evidence::Declare(_, b) => b.span,
                }));
            }
        }
        if expected.params != self.params {
            return Err(walk.reject(expected.child[0].0));
        }
        if expected.returned != self.returned {
            return Err(walk.reject(expected.returned.0));
        }
        for (want, got) in expected
            .caller
            .iter()
            .zip(&self.caller)
            .chain(expected.child.iter().zip(&self.child))
        {
            if want != got {
                return Err(walk.reject(want.0));
            }
        }
        let at = unit.chunk().body.span;
        if expected != *self
            || draft.budget != expected.budget
            || !draft.chunk.stmts.is_empty()
            || !draft.bindings.is_empty()
            || !draft.sites.is_empty()
        {
            return Err(walk.reject(at));
        }
        let catalogs = catalogs(catalog, profile, &walk, at)?;
        let mut expected_calls = Vec::with_capacity(expected.calls.len());
        for (ordinal, (role, span)) in expected.calls.into_iter().enumerate() {
            let id = ordinal as HostCallId;
            mark_call(unit, draft, next, id, role.origin(), span)?;
            let target = role.target(&walk, &catalogs, span)?;
            let call = &draft.calls[ordinal];
            if call.target != target {
                return Err(error(
                    unit,
                    Phase::Validate,
                    span,
                    PlanErrorKind::CallOwnerMismatch { call: id },
                ));
            }
            let position = diagnostic_position(unit, span);
            expected_calls.push(HostCallPlan {
                id,
                span,
                line: position.line,
                column: position.column,
                origin: role.origin(),
                target,
            });
        }
        let imports = project_imports(&expected_calls, &draft.positions)?;
        if project_imports(&draft.calls, &draft.positions)? != imports {
            return Err(walk.reject(at));
        }
        validate_imports_with(
            unit,
            catalog,
            profile,
            draft,
            &[(
                super::super::host_owner::NEW_TABLE_WITH_CALL_ROOTS,
                &catalogs.allocation,
                allocation_spec(),
            )],
        )
    }
}

fn catalogs<'a>(
    main: &'a HostApiCatalog,
    profile: &'a Profile,
    walk: &Shape<'_, '_>,
    at: Span,
) -> Result<Catalogs<'a>, PlanError> {
    let allocation = super::super::host_owner::running_call_gc_catalog().map_err(|_| {
        error(
            walk.unit,
            walk.phase,
            at,
            PlanErrorKind::MissingCatalogEntry {
                name: super::super::host_owner::NEW_TABLE_WITH_CALL_ROOTS.into(),
            },
        )
    })?;
    Ok(Catalogs {
        main,
        profile,
        allocation,
    })
}

pub(super) fn seal(
    unit: &Unit<'_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    seal_with(unit, catalog, profile, |_, _| {})
}

fn seal_with<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    change: impl FnOnce(&mut ParallelAssignmentGc, &mut [HostCallPlan]),
) -> Result<PlannedUnit, PlanError> {
    let mut plan = derive(unit, Phase::Plan)?;
    let span = unit.chunk().body.span;
    let root_limit = profile.caps.collection_roots.min(S1A_ROOT_SLOTS);
    let required = plan.params.len() as u32 + 1;
    if root_limit < required {
        return Err(cap_error(
            unit,
            "collection_roots",
            required,
            root_limit,
            plan.child[0].0,
        ));
    }
    let walk = Shape::new(unit, Phase::Plan);
    let catalogs = catalogs(catalog, profile, &walk, span)?;
    let mut planner = Planner::new(unit, catalog, profile, root_limit);
    for &(role, at) in &plan.calls {
        planner.push_call(at, role.origin(), role.target(&walk, &catalogs, at)?)?;
    }
    planner.budget = plan.budget;
    let mut draft = planner.into_draft(BlockPlan {
        span,
        stmts: vec![],
    });
    change(&mut plan, &mut draft.calls);
    let callable = CallablePlan::ParallelAssignmentGc(Box::new(plan));
    validate_sites_and_calls(unit, catalog, profile, &draft, Some(&callable))?;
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
pub(crate) fn seal_mutated(
    source: &str,
    catalog: &HostApiCatalog,
    caps: Caps,
    change: impl FnOnce(&mut ParallelAssignmentGc, &mut [HostCallPlan]),
) -> Result<PlannedUnit, PlanError> {
    let mut profile = s1a_profile().clone();
    profile.caps = caps;
    let unit = analyze_with_caps(source, profile.caps)?;
    seal_with(&unit, catalog, &profile, change)
}
