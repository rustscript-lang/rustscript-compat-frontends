//! Source seal for the fixed-width Float producer. AST and resolver access
//! stop here; the emitter only sees the typed operations below.
use std::collections::HashMap;

use super::*;
use ast::{BinOp, Expr, Span, Stmt};
use resolve::BindingKind;

#[derive(Debug)]
pub(crate) enum Float {
    Literal(f64),
    Local(BindingId),
    Host(ExprPlan),
    Add(Box<Self>, Box<Self>),
    Sub(Box<Self>, Box<Self>),
}

#[derive(Debug)]
pub(crate) enum Test {
    Literal(bool),
    Eq(Float, Float),
    Lt(Float, Float),
    Not(Box<Self>),
    And(Box<Self>, Box<Self>),
    Or(Box<Self>, Box<Self>),
}

#[derive(Debug)]
pub(crate) enum Terminal<T> {
    Value(T),
    Branch(Box<Test>, Box<Self>, Box<Self>),
}

#[derive(Debug)]
pub(crate) enum Root {
    Let(BindingId, Float),
    Set(BindingId, Float),
    Invoke(Vec<BindingId>, [Float; 2]),
    If(Test, Vec<Located>, Vec<Located>),
    While(Test, Vec<Located>),
    Break,
}

pub(crate) type Located = (Span, Root);
pub(crate) type Callee = (Vec<(Span, BindingId, Float)>, Terminal<Vec<Float>>);

#[derive(Debug)]
pub(crate) struct Producer {
    pub binding: BindingId,
    pub params: [BindingId; 2],
    pub span: Span,
    pub width: usize,
    pub body: Vec<Located>,
    pub callee: Callee,
    pub result: Terminal<String>,
    pub finish: HostCallId,
    pub finish_span: Span,
}

impl Producer {
    pub(super) fn validate_calls(
        &self,
        unit: &Unit<'_>,
        draft: &PlanDraft<'_>,
        next: &mut usize,
    ) -> Result<(), PlanError> {
        for expr in self.host_exprs() {
            validate_expr(unit, draft, &expr)?;
            let ExprPlan::Call { span, site } = expr else {
                unreachable!()
            };
            mark_source_call(unit, draft, next, site, span, SiteOrigin::ProducerFloat)?;
        }
        mark_call(
            unit,
            draft,
            next,
            self.finish,
            HostOrigin::Compiler(CompilerOp::ReturnScalar),
            self.finish_span,
        )
    }

    fn host_exprs(&self) -> Vec<ExprPlan> {
        fn float(value: &Float, out: &mut Vec<ExprPlan>) {
            match value {
                Float::Host(expr) => out.push(expr.clone()),
                Float::Add(a, b) | Float::Sub(a, b) => {
                    float(a, out);
                    float(b, out);
                }
                Float::Literal(_) | Float::Local(_) => {}
            }
        }
        fn test(value: &Test, out: &mut Vec<ExprPlan>) {
            match value {
                Test::Eq(a, b) | Test::Lt(a, b) => {
                    float(a, out);
                    float(b, out);
                }
                Test::Not(v) => test(v, out),
                Test::And(a, b) | Test::Or(a, b) => {
                    test(a, out);
                    test(b, out);
                }
                Test::Literal(_) => {}
            }
        }
        fn walk(body: &[Located], out: &mut Vec<ExprPlan>) {
            for (_, stmt) in body {
                match stmt {
                    Root::Let(_, v) | Root::Set(_, v) => float(v, out),
                    Root::Invoke(_, args) => args.iter().for_each(|v| float(v, out)),
                    Root::If(cond, a, b) => {
                        test(cond, out);
                        walk(a, out);
                        walk(b, out);
                    }
                    Root::While(cond, body) => {
                        test(cond, out);
                        walk(body, out);
                    }
                    Root::Break => {}
                }
            }
        }
        fn result(v: &Terminal<String>, out: &mut Vec<ExprPlan>) {
            if let Terminal::Branch(cond, a, b) = v {
                test(cond, out);
                result(a, out);
                result(b, out);
            }
        }
        let mut out = Vec::new();
        walk(&self.body, &mut out);
        result(&self.result, &mut out);
        out
    }
}

struct Check<'a> {
    host: Planner<'a, 'a>,
    floats: HashMap<BindingId, u32>,
    claims: Vec<BindingClaim>,
    callable: BindingId,
    call: Option<(Span, usize)>,
    loop_seen: bool,
    stores: Vec<BindingId>,
    sealed_counter: Option<BindingId>,
}

pub(super) fn has_producer_shape(unit: &Unit<'_>) -> bool {
    let stmts = &unit.chunk().body.stmts;
    let Some((
        declaration,
        Stmt::LocalFunction {
            name,
            func,
            const_binding: false,
            ..
        },
    )) = stmts
        .iter()
        .enumerate()
        .find(|(_, stmt)| matches!(stmt, Stmt::LocalFunction { .. }))
    else {
        return false;
    };
    if func.params.len() != 2 || func.vararg || func.self_param {
        return false;
    }
    let Ok(binding) = declaration_id(unit, name, 0, BindingKind::Function) else {
        return false;
    };
    let invokes = |stmt: &Stmt| {
        matches!(stmt, Stmt::Local { values, .. }
            if matches!(values.exprs.as_slice(), [value]
                if producer_call_parts(unit, binding, value).is_some()))
    };
    stmts[declaration + 1..].iter().any(|stmt| {
        invokes(stmt) || matches!(stmt, Stmt::While { body, .. } if body.stmts.iter().any(invokes))
    })
}

fn producer_call_parts<'a>(
    unit: &Unit<'_>,
    callable: BindingId,
    expr: &'a Expr,
) -> Option<(Span, &'a [Expr])> {
    let Expr::SuffixChain { base, steps, .. } = expr else {
        return None;
    };
    let Expr::Name { span, .. } = base.as_ref() else {
        return None;
    };
    let [
        ast::Suffix::Call {
            args: ast::Args::List(list),
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    unit.use_at(*span)
        .filter(|site| site.function_id == 0 && site.binding == Some(callable))?;
    Some((*span, &list.exprs))
}

pub(super) fn seal<'a>(
    unit: &'a Unit<'a>,
    catalog: &'a HostApiCatalog,
    profile: &'a Profile,
) -> Result<PlannedUnit, PlanError> {
    scan_shadowed_builtin_calls(unit, profile)?;
    let mut host = Planner::new(
        unit,
        catalog,
        profile,
        profile.caps.collection_roots.min(S1A_ROOT_SLOTS),
    );
    let chunk = &unit.chunk().body;
    let declaration = chunk
        .stmts
        .iter()
        .position(|stmt| matches!(stmt, Stmt::LocalFunction { .. }))
        .unwrap();
    let (prefix_ast, rest) = chunk.stmts.split_at(declaration);
    let Stmt::LocalFunction {
        span,
        name,
        const_binding: false,
        func,
    } = &rest[0]
    else {
        return Err(host.unsupported_stmt(stmt_span(&rest[0]), "producer declaration"));
    };
    let span = *span;
    let [left, right] = func.params.as_slice() else {
        return Err(host.unsupported_stmt(span, "two producer parameters"));
    };
    if func.vararg || func.self_param {
        return Err(host.unsupported_stmt(span, "two fixed producer parameters"));
    }
    let callable = declaration_id(unit, name, 0, BindingKind::Function)?;
    let params = [
        declaration_id(unit, left, 1, BindingKind::Param)?,
        declaration_id(unit, right, 1, BindingKind::Param)?,
    ];
    // This path bypasses `seal_draft` and retains the one-armed prefix policy.
    validate_branch_structure(unit, prefix_ast, BranchPolicy::ProducerPrefix)?;
    // The already sealed table grammar owns the table setup. No scalar or
    // callable symbol is installed in its roots or table operand namespace.
    host.scopes.push(Vec::new());
    let prefix = BlockPlan {
        span: chunk.span,
        stmts: prefix_ast
            .iter()
            .map(|stmt| host.plan_stmt(stmt, false, false))
            .collect::<Result<_, _>>()?,
    };
    let mut check = Check {
        host,
        floats: HashMap::new(),
        claims: vec![BindingClaim {
            id: callable,
            name: name.clone(),
            owner: 0,
            kind: BindingKind::Function,
        }],
        callable,
        call: None,
        loop_seen: false,
        stores: Vec::new(),
        sealed_counter: None,
    };
    check.node(span)?;
    check.host.add_instruction(span)?;
    check.host.budget.add_binding(profile.caps, span, unit)?; // lexical callable
    for (id, param) in params.into_iter().zip([left, right]) {
        check.register(id, param, 1, BindingKind::Param, span)?;
    }
    let (last, body_ast) = rest[1..].split_last().ok_or_else(|| {
        check
            .host
            .unsupported_stmt(span, "producer invocation and terminal return")
    })?;
    let body = check.root(body_ast, false, true, true)?;
    let (call_span, width) = check
        .call
        .ok_or_else(|| check.host.unsupported_stmt(span, "one producer call site"))?;
    validate_callable_uses(unit, &unit.resolution().uses, callable, call_span, span)?;
    let finish_span = stmt_span(last);
    let result = check.terminal(last, 0, &mut |this, values| match values {
        [Expr::String { span, bytes }] => {
            this.node(*span)?;
            String::from_utf8(bytes.clone())
                .map_err(|_| this.host.unsupported_expr(*span, "UTF-8 terminal String"))
        }
        _ => Err(this
            .host
            .unsupported_stmt(finish_span, "one terminal String")),
    })?;
    let finish = check
        .host
        .compiler_call(CompilerOp::ReturnScalar, finish_span)?;
    let (callee_last, callee_prefix) = func
        .body
        .stmts
        .split_last()
        .ok_or_else(|| check.host.unsupported_stmt(span, "total Float return"))?;
    let mut callee_stmts = Vec::new();
    for stmt in callee_prefix {
        let at = stmt_span(stmt);
        check.node(at)?;
        let (id, value) = check.float_let(stmt, 1)?;
        check.host.add_instruction(at)?;
        callee_stmts.push((at, id, value));
    }
    let callee = check.terminal(callee_last, 1, &mut |this, values| {
        if values.len() < width {
            return Err(this.host.unsupported_stmt(span, "missing Float result"));
        }
        this.temp(span)?; // branch-local tuple carrier
        values
            .iter()
            .map(|value| {
                this.temp(value.span())?;
                this.host.add_instruction(value.span())?;
                this.float(value, 1)
            })
            .collect()
    })?;
    check.temp(span)?; // declared merge carrier
    check.temp(span)?; // Core's one hidden callable slot
    let producer = Producer {
        binding: callable,
        params,
        span,
        width,
        body,
        callee: (callee_stmts, callee),
        result,
        finish,
        finish_span,
    };
    let mut draft = check.host.into_draft(prefix);
    // The emitted frontend slots exclude Core's hidden callable; it was
    // charged above against the complete frame budget.
    check_caps(unit, &draft)?;
    draft.budget.locals -= 1;
    let mut ast_shape = Vec::new();
    for stmt in prefix_ast {
        ast_block_shape(
            &ast::Block {
                span: chunk.span,
                stmts: vec![stmt.clone()],
            },
            &mut ast_shape,
        );
    }
    let mut plan_shape = Vec::new();
    plan_block_shape(&draft.chunk, &draft, &mut plan_shape)?;
    validate_shape(unit, &ast_shape, &plan_shape)?;
    validate_site_references(unit, &draft, &producer.host_exprs())?;
    validate_binding_inventory(unit, &draft, &check.claims)?;
    let callable = CallablePlan::FloatProducer(producer);
    validate_sites_and_calls(unit, catalog, profile, &draft, Some(&callable))?;
    validate_imports(unit, catalog, profile, &draft)?;
    Ok(PlannedUnit {
        #[cfg(test)]
        profile_id: draft.profile_id,
        #[cfg(test)]
        caps: draft.caps,
        chunk: draft.chunk,
        #[cfg(test)]
        bindings: draft.bindings,
        sites: draft.sites,
        calls: draft.calls,
        budget: draft.budget,
        positions: draft.positions,
        callable: Some(callable),
        _seal: Seal,
    })
}

#[derive(Clone)]
struct BindingClaim {
    id: BindingId,
    name: ast::Name,
    owner: u32,
    kind: BindingKind,
}

fn validate_binding_inventory(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    claims: &[BindingClaim],
) -> Result<(), PlanError> {
    validate_bindings(unit, draft, super::BindingCoverage::Prefix)?;
    let resolved = &unit.resolution().bindings;
    let mut seen = vec![false; resolved.len()];
    // The prefix validator verified each of these declaration identities.
    for binding in &draft.bindings {
        seen[binding.id] = true;
    }
    for claim in claims {
        let Some(binding) = resolved.get(claim.id) else {
            return Err(error(
                unit,
                Phase::Validate,
                claim.name.span,
                PlanErrorKind::BindingOutOfRange {
                    binding: claim.id,
                    len: u32::try_from(resolved.len()).unwrap_or(u32::MAX),
                },
            ));
        };
        if !matches_declaration(binding, &claim.name, claim.owner, claim.kind) {
            return Err(error(
                unit,
                Phase::Validate,
                claim.name.span,
                PlanErrorKind::ForeignBinding { binding: claim.id },
            ));
        }
        if std::mem::replace(&mut seen[claim.id], true) {
            return Err(error(
                unit,
                Phase::Validate,
                claim.name.span,
                PlanErrorKind::LocalDeclarationMismatch { binding: claim.id },
            ));
        }
    }
    if let Some(binding) = seen.iter().position(|covered| !covered) {
        return Err(error(
            unit,
            Phase::Validate,
            resolved[binding].span,
            PlanErrorKind::LocalDeclarationMismatch { binding },
        ));
    }
    if draft.budget.bindings as usize != resolved.len() {
        return Err(error(
            unit,
            Phase::Validate,
            draft.chunk.span,
            PlanErrorKind::BudgetMismatch {
                counter: "bindings",
                planned: draft.budget.bindings,
                actual: u32::try_from(resolved.len()).unwrap_or(u32::MAX),
            },
        ));
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn producer_binding_inventory_checks_identity() {
    let unit = analyze(
        "local t = {}\nlocal function f(a, b) return a, b end\nlocal x = f(1, 2)\nreturn 'ok'\n",
    )
    .unwrap();
    let catalog = crate::host_owner::catalog().unwrap();
    let profile = s1a_profile();
    let mut host = Planner::new(&unit, &catalog, profile, S1A_ROOT_SLOTS);
    host.scopes.push(Vec::new());
    let chunk = &unit.chunk().body;
    let stmt = host.plan_stmt(&chunk.stmts[0], false, false).unwrap();
    let mut draft = host.into_draft(BlockPlan {
        span: chunk.span,
        stmts: vec![stmt],
    });
    draft.budget.bindings = 5;
    let Stmt::LocalFunction { name, func, .. } = &chunk.stmts[1] else {
        panic!("function fixture");
    };
    let Stmt::Local { names, .. } = &chunk.stmts[2] else {
        panic!("call fixture");
    };
    let claims = [
        BindingClaim {
            id: 1,
            name: name.clone(),
            owner: 0,
            kind: BindingKind::Function,
        },
        BindingClaim {
            id: 2,
            name: func.params[0].clone(),
            owner: 1,
            kind: BindingKind::Param,
        },
        BindingClaim {
            id: 3,
            name: func.params[1].clone(),
            owner: 1,
            kind: BindingKind::Param,
        },
        BindingClaim {
            id: 4,
            name: names[0].name.clone(),
            owner: 0,
            kind: BindingKind::Local,
        },
    ];
    validate_binding_inventory(&unit, &draft, &claims).unwrap();

    let mut duplicate = claims.clone();
    duplicate[3] = claims[2].clone(); // one omitted, one counted twice
    let error = validate_binding_inventory(&unit, &draft, &duplicate).unwrap_err();
    assert_eq!(error.phase, Phase::Validate);
    assert_eq!(
        error.kind,
        PlanErrorKind::LocalDeclarationMismatch { binding: 3 }
    );
    for claim in [
        BindingClaim {
            owner: 0,
            ..claims[2].clone()
        },
        BindingClaim {
            kind: BindingKind::Local,
            ..claims[2].clone()
        },
        BindingClaim {
            name: ast::Name {
                bytes: b"other".to_vec(),
                ..claims[2].name.clone()
            },
            ..claims[2].clone()
        },
        BindingClaim {
            name: ast::Name {
                span: claims[1].name.span,
                ..claims[2].name.clone()
            },
            ..claims[2].clone()
        },
    ] {
        let mut wrong = claims.clone();
        wrong[2] = claim;
        let error = validate_binding_inventory(&unit, &draft, &wrong).unwrap_err();
        assert_eq!(error.phase, Phase::Validate);
        assert_eq!(error.kind, PlanErrorKind::ForeignBinding { binding: 3 });
    }
    let error = validate_binding_inventory(&unit, &draft, &claims[..3]).unwrap_err();
    assert_eq!(
        error.kind,
        PlanErrorKind::LocalDeclarationMismatch { binding: 4 }
    );
}

fn validate_callable_uses(
    unit: &Unit<'_>,
    uses: &[resolve::NameUse],
    callable: BindingId,
    call_span: Span,
    decl_span: Span,
) -> Result<(), PlanError> {
    // Account for the whole resolver inventory, independent of traversal order
    // and of the call-shape checks that selected the invocation.
    let matching: Vec<_> = uses
        .iter()
        .filter(|site| site.binding == Some(callable))
        .collect();
    if !matches!(matching.as_slice(), [site] if site.span == call_span && site.function_id == 0) {
        return Err(error(
            unit,
            Phase::Plan,
            decl_span,
            PlanErrorKind::ProducerCallableUses {
                count: matching.len(),
            },
        ));
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn callable_use_inventory_reports_all_matches() {
    let unit = analyze("local function f(a, b) return a, b, f(a, b), f(b, a) end\nlocal x = f(1, 2)\nreturn 'ok'\n").unwrap();
    let resolution = unit.resolution();
    let decl = resolution.bindings[0].span;
    let call_span = resolution
        .uses
        .iter()
        .find(|site| site.binding == Some(0) && site.function_id == 0)
        .unwrap()
        .span;
    let mut uses = resolution.uses.clone();
    for _ in 0..2 {
        let error = validate_callable_uses(&unit, &uses, 0, call_span, decl).unwrap_err();
        assert_eq!(error.span, decl);
        assert_eq!(error.phase, Phase::Plan);
        assert_eq!(error.kind, PlanErrorKind::ProducerCallableUses { count: 3 });
        uses.reverse();
    }
    uses.retain(|site| site.binding != Some(0) || site.function_id == 0);
    validate_callable_uses(&unit, &uses, 0, call_span, decl).unwrap();
    let only = uses
        .iter_mut()
        .find(|site| site.binding == Some(0))
        .unwrap();
    only.function_id = 1;
    let error = validate_callable_uses(&unit, &uses, 0, call_span, decl).unwrap_err();
    assert_eq!(error.kind, PlanErrorKind::ProducerCallableUses { count: 1 });
    uses.retain(|site| site.binding != Some(0));
    let error = validate_callable_uses(&unit, &uses, 0, call_span, decl).unwrap_err();
    assert_eq!(error.kind, PlanErrorKind::ProducerCallableUses { count: 0 });
}

pub(super) fn declaration_id(
    unit: &Unit<'_>,
    name: &ast::Name,
    owner: u32,
    kind: BindingKind,
) -> Result<BindingId, PlanError> {
    unit.resolution()
        .bindings
        .iter()
        .position(|b| matches_declaration(b, name, owner, kind))
        .ok_or_else(|| {
            error(
                unit,
                Phase::Validate,
                name.span,
                PlanErrorKind::UnsupportedStatement {
                    shape: "callable declaration owner",
                },
            )
        })
}

fn matches_declaration(
    binding: &resolve::Binding,
    name: &ast::Name,
    owner: u32,
    kind: BindingKind,
) -> bool {
    binding.span == name.span
        && binding.name == name.bytes
        && binding.function_id == owner
        && binding.kind == kind
        && !binding.const_binding
}

impl Check<'_> {
    fn temp(&mut self, span: Span) -> Result<(), PlanError> {
        self.host
            .budget
            .add_local(self.host.profile.caps, span, self.host.unit)
    }

    fn node(&mut self, span: Span) -> Result<(), PlanError> {
        self.host.add_ast(span)?;
        self.host.add_plan_node(span)
    }

    fn block(&mut self, span: Span) -> Result<(), PlanError> {
        self.host
            .budget
            .add_block(self.host.profile.caps, span, self.host.unit)
    }

    fn register(
        &mut self,
        binding: BindingId,
        name: &ast::Name,
        owner: u32,
        kind: BindingKind,
        span: Span,
    ) -> Result<(), PlanError> {
        if self.floats.insert(binding, owner).is_some() {
            return Err(self.host.unsupported_stmt(span, "unique Float declaration"));
        }
        self.host
            .budget
            .add_binding(self.host.profile.caps, span, self.host.unit)?;
        self.claims.push(BindingClaim {
            id: binding,
            name: name.clone(),
            owner,
            kind,
        });
        Ok(())
    }

    fn local(&self, span: Span, owner: u32) -> Result<BindingId, PlanError> {
        self.host
            .unit
            .use_at(span)
            .and_then(|site| {
                site.binding.filter(|id| {
                    let b = &self.host.unit.resolution().bindings[*id];
                    site.function_id == owner
                        && self.floats.get(id) == Some(&owner)
                        && b.visible_from <= span.start
                        && span.start < b.visible_to
                })
            })
            .ok_or_else(|| self.host.unsupported_expr(span, "same-owner Float local"))
    }

    fn float(&mut self, expr: &Expr, owner: u32) -> Result<Float, PlanError> {
        self.node(expr.span())?;
        Ok(match expr {
            Expr::Number {
                raw,
                kind: ast::NumberKind::Integer | ast::NumberKind::Float,
                ..
            } => {
                let value = raw
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| {
                        self.host
                            .unsupported_expr(expr.span(), "finite Float literal")
                    })?;
                Float::Literal(value)
            }
            Expr::Name { span, .. } => Float::Local(self.local(*span, owner)?),
            Expr::Paren { inner, .. } => self.float(inner, owner)?,
            Expr::BinaryChain { base, steps, .. } => {
                let mut value = self.float(base, owner)?;
                for step in steps {
                    let next = Box::new(self.float(&step.expr, owner)?);
                    value = match step.op {
                        BinOp::Add => Float::Add(Box::new(value), next),
                        BinOp::Sub => Float::Sub(Box::new(value), next),
                        _ => {
                            return Err(self
                                .host
                                .unsupported_expr(expr.span(), "Float addition/subtraction"));
                        }
                    };
                }
                value
            }
            Expr::SuffixChain { .. } if owner == 0 => {
                Float::Host(self.host.plan_call_expr(expr, SiteOrigin::ProducerFloat)?)
            }
            _ => return Err(self.host.unsupported_expr(expr.span(), "Float expression")),
        })
    }

    fn test(&mut self, expr: &Expr, owner: u32) -> Result<Test, PlanError> {
        self.node(expr.span())?;
        Ok(match expr {
            Expr::Bool { value, .. } => Test::Literal(*value),
            Expr::Paren { inner, .. } => self.test(inner, owner)?,
            Expr::Unary {
                op: ast::UnOp::Not,
                expr,
                ..
            } => Test::Not(Box::new(self.test(expr, owner)?)),
            Expr::BinaryChain { base, steps, .. } => match steps.as_slice() {
                [step]
                    if matches!(
                        step.op,
                        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge
                    ) =>
                {
                    let (a, b) = (self.float(base, owner)?, self.float(&step.expr, owner)?);
                    // Preserve source operand order even for `>` and `<=`:
                    // use an explicit comparison variant for each direction.
                    match step.op {
                        BinOp::Eq => Test::Eq(a, b),
                        BinOp::Ne => Test::Not(Box::new(Test::Eq(a, b))),
                        BinOp::Lt => Test::Lt(a, b),
                        _ => {
                            return Err(self.host.unsupported_expr(
                                expr.span(),
                                "Float equality or less-than test",
                            ));
                        }
                    }
                }
                _ => {
                    let mut value = self.test(base, owner)?;
                    for step in steps {
                        let next = Box::new(self.test(&step.expr, owner)?);
                        value = match step.op {
                            BinOp::And => Test::And(Box::new(value), next),
                            BinOp::Or => Test::Or(Box::new(value), next),
                            _ => {
                                return Err(self
                                    .host
                                    .unsupported_expr(expr.span(), "Boolean condition"));
                            }
                        };
                    }
                    value
                }
            },
            _ => return Err(self.host.unsupported_expr(expr.span(), "Boolean condition")),
        })
    }

    fn float_let(&mut self, stmt: &Stmt, owner: u32) -> Result<(BindingId, Float), PlanError> {
        if let Stmt::Local { names, values, .. } = stmt
            && let ([name], [value]) = (names.as_slice(), values.exprs.as_slice())
        {
            let value = self.float(value, owner)?;
            let id = declaration_id(self.host.unit, &name.name, owner, BindingKind::Local)?;
            self.register(id, &name.name, owner, BindingKind::Local, name.name.span)?;
            Ok((id, value))
        } else {
            Err(self
                .host
                .unsupported_stmt(stmt_span(stmt), "single Float declaration"))
        }
    }

    fn call_parts<'b>(&self, expr: &'b Expr) -> Option<(Span, &'b [Expr])> {
        producer_call_parts(self.host.unit, self.callable, expr)
    }

    fn root(
        &mut self,
        stmts: &[Stmt],
        in_loop: bool,
        top: bool,
        dispatch_allowed: bool,
    ) -> Result<Vec<Located>, PlanError> {
        let mut body = Vec::new();
        let mut initial = HashMap::new();
        for stmt in stmts {
            let span = stmt_span(stmt);
            self.node(span)?;
            let node = match stmt {
                Stmt::Empty { .. } => continue,
                Stmt::Local { names, values, .. } => {
                    if let [value] = values.exprs.as_slice()
                        && let Some((use_span, args)) = self.call_parts(value)
                    {
                        let [a, b] = args else {
                            return Err(self
                                .host
                                .unsupported_stmt(span, "two staged Float arguments"));
                        };
                        let width = names.len();
                        if !dispatch_allowed
                            || !(1..=3).contains(&width)
                            || self.call.replace((use_span, width)).is_some()
                        {
                            return Err(self
                                .host
                                .unsupported_stmt(span, "one producer invocation at width 1–3"));
                        }
                        self.node(value.span())?;
                        self.node(use_span)?;
                        let args = [self.float(a, 0)?, self.float(b, 0)?];
                        let mut ids = Vec::with_capacity(width);
                        for name in names {
                            let id =
                                declaration_id(self.host.unit, &name.name, 0, BindingKind::Local)?;
                            self.register(id, &name.name, 0, BindingKind::Local, name.name.span)?;
                            self.host.add_instruction(span)?;
                            ids.push(id);
                        }
                        self.host.budget.add_call_site(
                            self.host.profile.caps,
                            span,
                            self.host.unit,
                        )?;
                        for _ in 0..3 {
                            self.temp(span)?;
                            self.host.add_instruction(span)?;
                        }
                        Root::Invoke(ids, args)
                    } else {
                        let (id, v) = self.float_let(stmt, 0)?;
                        if let Float::Literal(n) = v {
                            initial.insert(id, n);
                        }
                        Root::Let(id, v)
                    }
                }
                Stmt::Assign {
                    targets, values, ..
                } => {
                    let ([ast::AssignTarget::Name(name)], [v]) =
                        (targets.as_slice(), values.exprs.as_slice())
                    else {
                        return Err(self
                            .host
                            .unsupported_stmt(span, "same-schema Float assignment"));
                    };
                    let id = self.local(name.span, 0)?;
                    if self.sealed_counter == Some(id) {
                        return Err(self.host.unsupported_stmt(span, "sealed while counter"));
                    }
                    self.stores.push(id);
                    self.node(name.span)?;
                    Root::Set(id, self.float(v, 0)?)
                }
                Stmt::If {
                    arms, else_body, ..
                } => {
                    let [arm] = arms.as_slice() else {
                        return Err(self.host.unsupported_stmt(span, "one structured condition"));
                    };
                    let test = self.test(&arm.cond, 0)?;
                    self.block(arm.body.span)?;
                    let yes = self.root(&arm.body.stmts, in_loop, false, false)?;
                    let no = if let Some(block) = else_body {
                        self.block(block.span)?;
                        self.root(&block.stmts, in_loop, false, false)?
                    } else {
                        Vec::new()
                    };
                    Root::If(test, yes, no)
                }
                Stmt::While { cond, body, .. } if top && !self.loop_seen => {
                    self.loop_seen = true;
                    self.block(body.span)?;
                    let test = self.test(cond, 0)?;
                    let store_base = self.stores.len();
                    let loop_body = self.root(&body.stmts, true, false, true)?;
                    if let Test::Lt(Float::Local(counter), Float::Literal(limit)) = &test
                        && let Some(&start) = initial.get(counter)
                        && start.fract() == 0.0
                        && (0.0..=32.0).contains(&start)
                        && limit.fract() == 0.0
                        && *limit > start
                        && *limit <= 32.0
                        && matches!(loop_body.first(), Some((_, Root::Set(id, Float::Add(a,b)))) if id == counter && matches!((&**a,&**b),(Float::Local(x),Float::Literal(1.0)) if x == counter))
                        && !self.stores[..store_base].contains(counter)
                        && self.stores[store_base..]
                            .iter()
                            .filter(|id| *id == counter)
                            .count()
                            == 1
                    {
                        self.sealed_counter = Some(*counter);
                    } else {
                        return Err(self.host.unsupported_stmt(span, "bounded while counter"));
                    }
                    Root::While(test, loop_body)
                }
                Stmt::Break { .. } if in_loop => Root::Break,
                _ => return Err(self.host.unsupported_stmt(span, "producer root statement")),
            };
            self.host.add_instruction(span)?;
            body.push((span, node));
        }
        Ok(body)
    }

    fn terminal<T>(
        &mut self,
        stmt: &Stmt,
        owner: u32,
        leaf: &mut impl FnMut(&mut Self, &[Expr]) -> Result<T, PlanError>,
    ) -> Result<Terminal<T>, PlanError> {
        let span = stmt_span(stmt);
        self.node(span)?;
        self.host.add_instruction(span)?;
        match stmt {
            Stmt::Return { values, .. } => Ok(Terminal::Value(leaf(self, &values.exprs)?)),
            Stmt::If {
                arms,
                else_body: Some(other),
                ..
            } => {
                if let [arm] = arms.as_slice()
                    && let ([yes], [no]) = (arm.body.stmts.as_slice(), other.stmts.as_slice())
                {
                    self.block(arm.body.span)?;
                    self.block(other.span)?;
                    let cond = self.test(&arm.cond, owner)?;
                    Ok(Terminal::Branch(
                        Box::new(cond),
                        Box::new(self.terminal(yes, owner, leaf)?),
                        Box::new(self.terminal(no, owner, leaf)?),
                    ))
                } else {
                    Err(self.host.unsupported_stmt(span, "total terminal branches"))
                }
            }
            _ => Err(self.host.unsupported_stmt(span, "total terminal return")),
        }
    }
}
