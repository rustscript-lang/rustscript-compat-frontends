//! Exact same-program table return. No caller table exists before the call;
//! the allocation pulse protects its own new result, and each explicit
//! collection receives a separate singleton packet from its own activation.

use super::*;
use ast::{Expr, Field, NumberKind, Span, Stmt, Suffix};
use resolve::BindingKind;
use zero_arg_collect::{child_collect_call, direct_call_parts};

#[derive(Debug, PartialEq, Eq)]
struct Shape {
    lexical: BindingId,
    table: BindingId,
    returned: BindingId,
    result: BindingId,
    declaration: Span,
    allocation: Span,
    field: Span,
    value: u64,
    initializer: Span,
    child_collect: (Span, Span, Span),
    caller_collect: (Span, Span, Span),
    child_return: Span,
    read: Span,
    finish: Span,
    nodes: u32,
}

#[derive(Debug)]
pub(crate) struct LexicalTableResult {
    shape: Shape,
    pub child_collect: SiteId,
    pub caller_collect: SiteId,
    pub allocation: HostCallId,
    pub edge: HostCallId,
    pub read: HostCallId,
    pub finish: HostCallId,
}

impl LexicalTableResult {
    pub fn lexical(&self) -> BindingId {
        self.shape.lexical
    }
    pub fn table(&self) -> BindingId {
        self.shape.table
    }
    pub fn result(&self) -> BindingId {
        self.shape.result
    }
    pub fn returned(&self) -> BindingId {
        self.shape.returned
    }
    pub fn declaration(&self) -> Span {
        self.shape.declaration
    }
    pub fn initializer(&self) -> Span {
        self.shape.initializer
    }
    pub fn child_return(&self) -> Span {
        self.shape.child_return
    }
    pub fn field(&self) -> Span {
        self.shape.field
    }
    pub fn value(&self) -> f64 {
        f64::from_bits(self.shape.value)
    }
    pub fn schema() -> vm::TypeSchema {
        vm::TypeSchema::Array(Box::new(vm::TypeSchema::Unknown))
    }

    pub(super) fn validate_calls(
        &self,
        unit: &Unit<'_>,
        draft: &PlanDraft<'_>,
        next: &mut usize,
        profile: &Profile,
    ) -> Result<(), PlanError> {
        let mismatch = |span| {
            error(
                unit,
                Phase::Validate,
                span,
                PlanErrorKind::ShapeMismatch {
                    ast_shape: "lexical child returns its freshly allocated table".into(),
                    plan_shape: "different lexical table result".into(),
                },
            )
        };
        let shape = shape(unit, profile).ok_or_else(|| mismatch(unit.chunk().body.span))?;
        if self.shape != shape || !draft.chunk.stmts.is_empty() {
            return Err(mismatch(shape.child_return));
        }
        if !draft.bindings.is_empty() || draft.budget != budget(unit, &shape) {
            return Err(mismatch(shape.declaration));
        }
        if profile.caps.collection_roots.min(S1A_ROOT_SLOTS) < 1 {
            return Err(cap_error(unit, "collection_roots", 1, 0, shape.allocation));
        }
        mark_call(
            unit,
            draft,
            next,
            self.allocation,
            HostOrigin::SafepointNewTable,
            shape.allocation,
        )?;
        mark_call(
            unit,
            draft,
            next,
            self.edge,
            HostOrigin::Compiler(CompilerOp::SetEdge),
            shape.field,
        )?;
        for (id, spans, root) in [
            (self.child_collect, shape.child_collect, shape.table),
            (self.caller_collect, shape.caller_collect, shape.result),
        ] {
            let site = &draft.sites[id as usize]; // checked by validate_site_references
            if *site != collect_site(unit, id, spans, root, site.call) {
                return Err(mismatch(spans.0));
            }
            mark_source_call(unit, draft, next, id, spans.0, SiteOrigin::CallStatement)?;
        }
        mark_call(
            unit,
            draft,
            next,
            self.read,
            HostOrigin::Compiler(CompilerOp::ReadNumber),
            shape.read,
        )?;
        mark_call(
            unit,
            draft,
            next,
            self.finish,
            HostOrigin::Compiler(CompilerOp::ReturnScalar),
            shape.finish,
        )
    }
}

pub(super) fn has_shape(unit: &Unit<'_>, profile: &Profile) -> bool {
    shape(unit, profile).is_some()
}

fn singleton_local(stmt: &Stmt) -> Option<(&ast::Name, &Expr)> {
    let Stmt::Local { names, values, .. } = stmt else {
        return None;
    };
    match (names.as_slice(), values.exprs.as_slice()) {
        ([name], [value]) if !name.const_binding => Some((&name.name, value)),
        _ => None,
    }
}

fn singleton_return(stmt: &Stmt) -> Option<&Expr> {
    let Stmt::Return { values, .. } = stmt else {
        return None;
    };
    match values.exprs.as_slice() {
        [value] => Some(value),
        _ => None,
    }
}

fn shape(unit: &Unit<'_>, profile: &Profile) -> Option<Shape> {
    let chunk = &unit.chunk().body;
    let [
        Stmt::LocalFunction {
            span: declaration,
            name,
            const_binding: false,
            func,
        },
        init,
        caller_collect,
        finish,
    ] = chunk.stmts.as_slice()
    else {
        return None;
    };
    if !func.params.is_empty() || func.vararg || func.self_param {
        return None;
    }
    let [local, child_collect, child_return] = func.body.stmts.as_slice() else {
        return None;
    };
    let (
        table_name,
        Expr::Table {
            span: allocation,
            fields,
        },
    ) = singleton_local(local)?
    else {
        return None;
    };
    let [
        Field::Item {
            span: field,
            value:
                Expr::Number {
                    raw,
                    kind: NumberKind::Integer | NumberKind::Float,
                    ..
                },
        },
    ] = fields.as_slice()
    else {
        return None;
    };
    let value = raw.parse::<f64>().ok()?;
    if !value.is_finite() {
        return None;
    }
    let Expr::Name {
        span: returned_span,
        ..
    } = singleton_return(child_return)?
    else {
        return None;
    };
    let (result_name, call) = singleton_local(init)?;
    let (_, callee, _, []) = direct_call_parts(call)? else {
        return None;
    };
    let Expr::SuffixChain {
        span: read,
        base,
        steps,
    } = singleton_return(finish)?
    else {
        return None;
    };
    let Expr::Name {
        span: receiver_span,
        ..
    } = base.as_ref()
    else {
        return None;
    };
    let [
        Suffix::Index {
            key:
                Expr::Number {
                    raw: index,
                    kind: NumberKind::Integer,
                    ..
                },
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    if index != "1" {
        return None;
    }

    let child_collect = child_collect_call(unit, profile, child_collect).ok()?;
    let caller_collect = child_collect_call(unit, profile, caller_collect).ok()?;
    let child = unit.use_at(child_collect.1)?.function_id;
    if child == 0 || unit.use_at(caller_collect.1)?.function_id != 0 {
        return None;
    }
    let lexical = producer::declaration_id(unit, name, 0, BindingKind::Function).ok()?;
    let table = producer::declaration_id(unit, table_name, child, BindingKind::Local).ok()?;
    let result = producer::declaration_id(unit, result_name, 0, BindingKind::Local).ok()?;
    let resolution = unit.resolution();
    // These are all declarations and uses in the fixed shape. In particular,
    // every resolved use stays in its own activation and there are no captures.
    if resolution.bindings.len() != 3 || resolution.uses.len() != 5 {
        return None;
    }
    for (span, owner, binding) in [
        (*returned_span, child, table),
        (callee, 0, lexical),
        (*receiver_span, 0, result),
    ] {
        let used = unit.use_at(span)?;
        let declared = &resolution.bindings[binding];
        if used.function_id != owner
            || used.binding != Some(binding)
            || !(declared.visible_from <= span.start && span.start < declared.visible_to)
        {
            return None;
        }
    }
    for (span, binding) in [(child_collect.0, table), (caller_collect.0, result)] {
        let declared = &resolution.bindings[binding];
        if !(declared.visible_from <= span.start && span.start < declared.visible_to) {
            return None;
        }
    }

    let mut nodes = Vec::new();
    ast_block_shape(chunk, &mut nodes);
    ast_block_shape(&func.body, &mut nodes);
    Some(Shape {
        lexical,
        table,
        returned: table,
        result,
        declaration: *declaration,
        allocation: *allocation,
        field: *field,
        value: value.to_bits(),
        initializer: call.span(),
        child_collect,
        caller_collect,
        child_return: *returned_span,
        read: *read,
        finish: stmt_span(finish),
        nodes: 1 + counted_nodes(&nodes) as u32, // include function name
    })
}

fn collect_site(
    unit: &Unit<'_>,
    id: SiteId,
    (span, callee_span, arg_span): (Span, Span, Span),
    root: BindingId,
    call: HostCallId,
) -> SitePlan {
    let position = diagnostic_position(unit, span);
    SitePlan {
        id,
        span,
        callee_span,
        line: position.line,
        column: position.column,
        origin: SiteOrigin::CallStatement,
        call,
        callee: ExprPlan::GlobalName {
            span: callee_span,
            name: "collectgarbage".into(),
        },
        args: vec![ExprPlan::String {
            span: arg_span,
            value: "collect".into(),
        }],
        decision: SiteDecision::Admit(BuiltinOp::CollectGarbageCollect),
        roots: vec![root],
    }
}

fn budget(unit: &Unit<'_>, shape: &Shape) -> Budget {
    Budget {
        source_bytes: unit.source_len(),
        blocks: 2,
        bindings: 3,
        call_sites: 3, // one lexical call and two collection sites
        host_calls: 6,
        ast_nodes: shape.nodes,
        plan_nodes: shape.nodes,
        instructions: 7, // four root statements plus three child statements
        locals: 5,       // three lexical bindings and one discard per activation
    }
}

fn build<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<(PlanDraft<'u>, LexicalTableResult), PlanError> {
    let shape = shape(unit, profile).ok_or_else(|| {
        zero_arg_collect::unsupported(
            unit,
            Phase::Plan,
            unit.chunk().body.span,
            "lexical table result",
        )
    })?;
    let mut host = Planner::new(
        unit,
        catalog,
        profile,
        profile.caps.collection_roots.min(S1A_ROOT_SLOTS),
    );
    let allocation = host.compiler_call_named(
        HostOrigin::SafepointNewTable,
        super::super::host_owner::NEW_TABLE_AT_SAFEPOINT,
        shape.allocation,
    )?;
    let edge = host.compiler_call(CompilerOp::SetEdge, shape.field)?;
    for (id, spans, root) in [
        (0, shape.child_collect, shape.table),
        (1, shape.caller_collect, shape.result),
    ] {
        let target = resolve_target(
            catalog,
            profile,
            "lua_internal::collect",
            spans.0,
            diagnostic_position(unit, spans.0),
        )?;
        let call = host.push_call(spans.0, HostOrigin::Source(id), target)?;
        host.sites.push(collect_site(unit, id, spans, root, call));
    }
    let read = host.compiler_call(CompilerOp::ReadNumber, shape.read)?;
    let finish = host.compiler_call(CompilerOp::ReturnScalar, shape.finish)?;

    host.budget = budget(unit, &shape);
    let draft = host.into_draft(BlockPlan {
        span: unit.chunk().body.span,
        stmts: vec![],
    });
    let callable = LexicalTableResult {
        shape,
        child_collect: 0,
        caller_collect: 1,
        allocation,
        edge,
        read,
        finish,
    };
    Ok((draft, callable))
}

pub(super) fn seal<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
) -> Result<PlannedUnit, PlanError> {
    let profile = allocation_safepoint_profile();
    let (draft, plan) = build(unit, catalog, profile)?;
    validate(unit, catalog, profile, draft, plan)
}

fn validate(
    unit: &Unit<'_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    mut draft: PlanDraft<'_>,
    plan: LexicalTableResult,
) -> Result<PlannedUnit, PlanError> {
    validate_site_references(
        unit,
        &draft,
        &[
            ExprPlan::Call {
                span: plan.shape.child_collect.0,
                site: plan.child_collect,
            },
            ExprPlan::Call {
                span: plan.shape.caller_collect.0,
                site: plan.caller_collect,
            },
        ],
    )?;
    let callable = CallablePlan::LexicalTableResult(plan);
    validate_sites_and_calls(unit, catalog, profile, &draft, Some(&callable))?;
    validate_imports(unit, catalog, profile, &draft)?;
    // Core materializes a hidden callable slot beyond the frontend locals.
    draft.budget.locals += 1;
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
        budget: draft.budget,
        positions: draft.positions,
        callable: Some(callable),
        _seal: Seal,
    })
}

#[cfg(test)]
pub(crate) fn validate_return_binding_for_test(
    source: &str,
    catalog: &HostApiCatalog,
    forge: bool,
) -> Result<PlannedUnit, PlanError> {
    let profile = allocation_safepoint_profile();
    let unit = analyze_with_caps(source, profile.caps)?;
    let (draft, mut plan) = build(&unit, catalog, profile)?;
    if forge {
        plan.shape.returned = plan.shape.result;
    }
    validate(&unit, catalog, profile, draft, plan)
}
