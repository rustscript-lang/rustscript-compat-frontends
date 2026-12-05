//! Positive seals for one-shot userdata callables. Keeping this
//! grammar separate prevents a registry ID from becoming a general Float value.
use super::*;
use ast::{Args, Expr, Name, Span, Stmt, Suffix};
use resolve::BindingKind;

#[derive(Debug, Clone, Copy)]
pub(crate) enum UserdataOperand {
    UserdataLocal(BindingId),
    UserdataParam(BindingId),
}

#[derive(Debug)]
pub(crate) struct UserdataCallable {
    pub binding: BindingId,
    pub param: BindingId,
    pub caller: BindingId,
    pub declaration: Span,
    pub child_setup: BlockPlan,
    pub table: BindingId,
    pub key: f64,
    pub stored: UserdataOperand,
    pub store: HostCallId,
    pub store_span: Span,
    pub compare: HostCallId,
    pub compare_span: Span,
    pub finish_span: Span,
}

#[derive(Debug)]
pub(crate) struct NormalResult {
    pub completion: Completion,
    pub assert_span: Span,
    pub return_span: Span,
}

#[derive(Debug)]
pub(crate) struct FinalizerInstall {
    #[cfg(test)]
    install_only: Option<InstallOnlyShape>,
    pub run_control: Option<ExprPlan>,
    pub setup: BlockPlan,
    pub metatable: BindingId,
    pub write: HostCallId,
    pub write_span: Span,
    pub shared_table: Option<BlockPlan>,
    pub publish: Option<FinalizerPublish>,
    pub child_metatable_write: Option<(HostCallId, Span)>,
    pub retained_metatable: Option<(BindingId, Span)>,
    pub read_metatable: Option<(HostCallId, Span)>,
    pub fresh: Option<FinalizerFresh>,
}

#[derive(Debug)]
pub(crate) struct FinalizerFresh {
    pub local: BindingId,
    pub alloc: (HostCallId, Span),
    pub clear: (HostCallId, Span),
    pub select: (HostCallId, Span),
    pub handoff: Option<(HostCallId, Span)>,
    pub invoke: Option<(HostCallId, Span)>,
    pub complete: Option<(HostCallId, Span)>,
    pub retire: Option<(HostCallId, Span)>,
    pub reclaim: Option<Box<FreshReclaim>>,
}

/// The post-retirement clear and the ordinary collection that closes the
/// settled fresh resource. Both reuse imports the artifact already projects.
#[derive(Debug)]
pub(crate) struct FreshReclaim {
    pub clear: (HostCallId, Span),
    pub collect: (HostCallId, Span),
}

#[derive(Debug)]
pub(crate) struct FinalizerPublish {
    pub call: HostCallId,
    pub span: Span,
    pub handoff: Option<FinalizerHandoff>,
}

#[derive(Debug)]
pub(crate) struct FinalizerHandoff {
    pub call: HostCallId,
    pub span: Span,
    pub invoke: Option<FinalizerInvoke>,
}

#[derive(Debug)]
pub(crate) struct FinalizerInvoke {
    pub issue: HostCallId,
    pub span: Span,
    pub complete: Option<FinalizerComplete>,
}

#[derive(Debug)]
pub(crate) struct FinalizerComplete {
    pub call: HostCallId,
    pub span: Span,
    pub retire: Option<FinalizerRetire>,
}

#[derive(Debug)]
pub(crate) struct FinalizerRetire {
    pub call: HostCallId,
    pub span: Span,
    pub collect: Option<(HostCallId, Span)>,
}

#[derive(Clone, Copy)]
struct FinalizerMarkers<'a> {
    stage: Option<FinalizerStage>,
    handoff: Span,
    invoke: Option<Span>,
    complete: Option<Span>,
    retire: Option<Span>,
    collect: Option<(&'a Expr, Span)>,
    table_exclusion: bool,
    child_metatable_write: bool,
    retained_metatable: Option<(&'a Stmt, &'a Stmt)>,
    fresh: Option<(&'a Stmt, &'a Stmt, (&'a Expr, Span))>,
    fresh_handoff: Option<Span>,
    fresh_invoke: Option<Span>,
    fresh_complete: Option<Span>,
    fresh_retire: Option<Span>,
    /// The post-retirement `keep[1] = nil` and literal collection statements.
    fresh_reclaim: Option<(&'a Stmt, &'a Expr, Span)>,
}

/// Compiler-owned Result for the only protected exit in this seal.
#[derive(Debug)]
pub(crate) enum CallableResult {
    ErrBytes {
        payload: Vec<u8>,
        len: u8,
        assert_span: Span,
        error_span: Span,
    },
}

enum Terminal<'a> {
    Bool,
    Normal(&'a Stmt),
    Error(&'a Stmt, &'a Expr),
}

#[derive(Debug)]
pub(crate) enum Completion {
    Zero,
    FalseBytes { payload: Vec<u8>, len: u8 },
}

const PAIR_DECODER_BUDGET: (usize, usize) = (11, 3);

impl Completion {
    pub(crate) fn decoder_budget(&self) -> (usize, usize) {
        // Counts of statements and locals, including the staged envelope.
        match self {
            Self::Zero => (5, 1),
            Self::FalseBytes { .. } => PAIR_DECODER_BUDGET,
        }
    }
}

impl UserdataCallable {
    pub(super) fn validate_calls(
        &self,
        unit: &Unit<'_>,
        draft: &PlanDraft<'_>,
        next: &mut usize,
    ) -> Result<(), PlanError> {
        mark_block_calls(unit, draft, &self.child_setup, next)?;
        for (id, origin, span) in [
            (
                self.store,
                HostOrigin::Compiler(CompilerOp::SetNumberUserdata),
                self.store_span,
            ),
            (
                self.compare,
                HostOrigin::UserdataCallableObserver,
                self.compare_span,
            ),
        ] {
            mark_call(unit, draft, next, id, origin, span)?;
        }
        Ok(())
    }
}

pub(super) fn observer_target(
    unit: &Unit<'_>,
    profile: &Profile,
    span: Span,
) -> Result<&'static str, PlanError> {
    let op = BuiltinOp::UserdataRawEqualNumber;
    profile.builtin_target_name(op).ok_or_else(|| {
        error(
            unit,
            Phase::Validate,
            span,
            PlanErrorKind::MissingCatalogEntry {
                name: op.name().into(),
            },
        )
    })
}

pub(super) fn seal<'a>(
    unit: &'a Unit<'a>,
    catalog: &'a HostApiCatalog,
    profile: &'a Profile,
) -> Result<PlannedUnit, PlanError> {
    let root = &unit.chunk().body;
    let host = Planner::new(unit, catalog, profile, 0);
    let (init, function, finish, install) = match root.stmts.as_slice() {
        [init, function, finish] => (init, function, finish, None),
        [
            init,
            function,
            mt @ Stmt::Local { .. },
            write @ Stmt::Assign { .. },
            finish @ Stmt::Return { values, .. },
        ] if values.exprs.is_empty() => (init, function, finish, Some((mt, write))),
        _ => return Err(host.unsupported_stmt(
            root.span,
            "one userdata initializer, callable and terminal invocation or finalizer installation",
        )),
    };
    #[cfg(test)]
    let install_only = install.is_some();
    let plan = seal_callable(
        host,
        CallableRoot {
            init,
            function,
            finish,
            install,
            publication: None,
            handoff: None,
            shared_table: None,
        },
    )?;
    #[cfg(test)]
    let mut plan = plan;
    #[cfg(test)]
    if install_only {
        let shape = InstallOnlyShape::project(&plan);
        if let Some(CallablePlan::UserdataFinalizer(_, _, install)) = &mut plan.callable {
            install.install_only = shape;
        }
    }
    Ok(plan)
}

/// Only the completed, top-level five-statement seal can produce this projection.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstallOnlyShape {
    // LocalIrBuilder declaration order, not resolver BindingId order. None is
    // an emitter-owned discard local. The hidden callable is a Core local.
    pub slots: [Option<BindingId>; 8],
    // Instruction order; these IDs resolve through the independent import list.
    pub calls: [HostCallId; 7],
}

#[cfg(test)]
impl InstallOnlyShape {
    pub(crate) fn from_plan(plan: &PlannedUnit) -> Option<&Self> {
        match plan.callable()? {
            CallablePlan::UserdataFinalizer(_, _, install) => install.install_only.as_ref(),
            _ => None,
        }
    }

    fn project(plan: &PlannedUnit) -> Option<Self> {
        let CallablePlan::UserdataFinalizer(
            child,
            CallableResult::ErrBytes { payload, len, .. },
            install,
        ) = plan.callable()?
        else {
            return None;
        };
        let [
            PlanStmt::Local {
                binding: caller,
                value:
                    ExprPlan::AllocUserdataLocal {
                        with_metatable: true,
                        finalizable: false,
                        alloc: caller_alloc,
                        ..
                    },
                ..
            },
        ] = plan.chunk.stmts.as_slice()
        else {
            return None;
        };
        let [
            PlanStmt::Local {
                binding: meta,
                value: ExprPlan::Table {
                    alloc: meta_alloc, ..
                },
                ..
            },
        ] = install.setup.stmts.as_slice()
        else {
            return None;
        };
        let [
            PlanStmt::Local {
                binding: table,
                value:
                    ExprPlan::Table {
                        alloc: table_alloc, ..
                    },
                ..
            },
            PlanStmt::Local {
                binding: peer,
                value:
                    ExprPlan::AllocUserdataLocal {
                        with_metatable: false,
                        finalizable: false,
                        alloc: peer_alloc,
                        ..
                    },
                ..
            },
        ] = child.child_setup.stmts.as_slice()
        else {
            return None;
        };
        if *caller != child.caller
            || *meta != install.metatable
            || *table != child.table
            || caller == peer
            || child.key != 1.0
            || *len != 2
            || payload != &[0, 255]
            || !matches!(child.stored, UserdataOperand::UserdataParam(id) if id == child.param)
        {
            return None;
        }
        Some(Self {
            slots: [
                Some(*caller),
                Some(child.binding),
                Some(child.param),
                Some(*meta),
                None,
                Some(*table),
                Some(*peer),
                None,
            ],
            calls: [
                *caller_alloc,
                *meta_alloc,
                install.write,
                *table_alloc,
                *peer_alloc,
                child.store,
                child.compare,
            ],
        })
    }
}

pub(super) fn seal_publication<'a>(
    unit: &'a Unit<'a>,
    catalog: &'a HostApiCatalog,
    profile: &'a Profile,
) -> Result<PlannedUnit, PlanError> {
    let root = &unit.chunk().body;
    let host = Planner::new(unit, catalog, profile, 0);
    let [
        Stmt::Do { span, body },
        Stmt::Call { span: stmt, call },
        finish @ Stmt::Return { .. },
    ] = root.stmts.as_slice()
    else {
        return Err(host.unsupported_stmt(
            root.span,
            "one scoped finalizer installation and terminal collection",
        ));
    };
    seal_scoped_finalizer(host, (*span, body), (*stmt, call), finish, None)
}

#[cfg(test)]
#[test]
fn publication_seal_refuses_the_exact_handoff_marker() {
    let source =
        include_str!("../../../../tests/fixtures/luajit/strict-userdata/finalizer-handoff.lua");
    let profile = s1a_profile();
    let unit = analyze_with_caps(source, profile.caps).unwrap();
    let catalog = Default::default();
    let error = seal_publication(&unit, &catalog, profile).unwrap_err();
    assert!(matches!(
        error.kind,
        PlanErrorKind::UnsupportedStatement { .. }
    ));
    let error = seal_invocation(&unit, &catalog, profile).unwrap_err();
    assert!(matches!(
        error.kind,
        PlanErrorKind::UnsupportedStatement { .. }
    ));

    let source =
        include_str!("../../../../tests/fixtures/luajit/strict-userdata/finalizer-publish.lua");
    let unit = analyze_with_caps(source, profile.caps).unwrap();
    let error = seal_invocation(&unit, &catalog, profile).unwrap_err();
    assert!(matches!(
        error.kind,
        PlanErrorKind::UnsupportedStatement { .. }
    ));

    let source =
        include_str!("../../../../tests/fixtures/luajit/strict-userdata/finalizer-invoke.lua");
    let unit = analyze_with_caps(source, profile.caps).unwrap();
    for error in [
        seal_publication(&unit, &catalog, profile).unwrap_err(),
        seal_handoff(&unit, &catalog, profile).unwrap_err(),
    ] {
        assert!(matches!(
            error.kind,
            PlanErrorKind::UnsupportedStatement { .. }
        ));
    }
}

pub(super) fn seal_handoff<'a>(
    unit: &'a Unit<'a>,
    catalog: &'a HostApiCatalog,
    profile: &'a Profile,
) -> Result<PlannedUnit, PlanError> {
    seal_handoff_shape(unit, catalog, profile, false)
}

pub(super) fn seal_table_exclusion<'a>(
    unit: &'a Unit<'a>,
    catalog: &'a HostApiCatalog,
    profile: &'a Profile,
) -> Result<PlannedUnit, PlanError> {
    seal_handoff_shape(unit, catalog, profile, true)
}

fn seal_handoff_shape<'a>(
    unit: &'a Unit<'a>,
    catalog: &'a HostApiCatalog,
    profile: &'a Profile,
    table_exclusion: bool,
) -> Result<PlannedUnit, PlanError> {
    let root = &unit.chunk().body;
    let mut host = Planner::new(unit, catalog, profile, 0);
    let [
        Stmt::Do { span, body },
        Stmt::Call { span: stmt, call },
        Stmt::Do {
            span: marker,
            body: empty,
        },
        finish @ Stmt::Return { .. },
    ] = root.stmts.as_slice()
    else {
        return Err(host.unsupported_stmt(root.span, "scoped finalizer handoff"));
    };
    if !empty.stmts.is_empty() {
        return Err(host.unsupported_stmt(*marker, "empty finalizer handoff marker"));
    }
    host.budget.add_block(profile.caps, empty.span, unit)?;
    node(&mut host, *marker)?;
    seal_scoped_finalizer(
        host,
        (*span, body),
        (*stmt, call),
        finish,
        Some(FinalizerMarkers {
            stage: None,
            handoff: *marker,
            invoke: None,
            complete: None,
            retire: None,
            collect: None,
            table_exclusion,
            child_metatable_write: false,
            retained_metatable: None,
            fresh: None,
            fresh_handoff: None,
            fresh_invoke: None,
            fresh_complete: None,
            fresh_retire: None,
            fresh_reclaim: None,
        }),
    )
}

pub(super) fn seal_invocation<'a>(
    unit: &'a Unit<'a>,
    catalog: &'a HostApiCatalog,
    profile: &'a Profile,
) -> Result<PlannedUnit, PlanError> {
    seal_invocation_stage(unit, catalog, profile, FinalizerStage::Invoke)
}

pub(super) fn seal_finalizer_completion<'a>(
    unit: &'a Unit<'a>,
    catalog: &'a HostApiCatalog,
    profile: &'a Profile,
) -> Result<PlannedUnit, PlanError> {
    seal_invocation_stage(unit, catalog, profile, FinalizerStage::Complete)
}

pub(super) fn has_child_metatable_write_shape(unit: &Unit<'_>) -> bool {
    matches!(unit.chunk().body.stmts.first(), Some(Stmt::Do { body, .. })
        if has_child_metatable_write_body(body))
}

fn has_child_metatable_write_body(body: &ast::Block) -> bool {
    matches!(body.stmts.get(1), Some(Stmt::LocalFunction { func, .. })
        if matches!(func.body.stmts.as_slice(), [_, _, _, _, Stmt::Assign { .. }, Stmt::Call { .. }]))
}

pub(super) fn seal_child_metatable_write<'a>(
    unit: &'a Unit<'a>,
    catalog: &'a HostApiCatalog,
    profile: &'a Profile,
) -> Result<PlannedUnit, PlanError> {
    seal_invocation_stage(unit, catalog, profile, FinalizerStage::ChildMetatableWrite)
}

pub(super) fn seal_finalizer_retirement<'a>(
    unit: &'a Unit<'a>,
    catalog: &'a HostApiCatalog,
    profile: &'a Profile,
) -> Result<PlannedUnit, PlanError> {
    seal_invocation_stage(unit, catalog, profile, FinalizerStage::Retire)
}

pub(super) fn seal_finalizer_reclaim<'a>(
    unit: &'a Unit<'a>,
    catalog: &'a HostApiCatalog,
    profile: &'a Profile,
) -> Result<PlannedUnit, PlanError> {
    seal_invocation_stage(unit, catalog, profile, FinalizerStage::Reclaim)
}

fn fixed_callable(stmt: &Stmt) -> bool {
    matches!(stmt, Stmt::LocalFunction { const_binding: false, func, .. }
        if func.params.len() == 1 && !func.vararg && !func.self_param)
}

fn proxy_initializer(unit: &Unit<'_>, stmt: &Stmt, with_metatable: bool) -> bool {
    let Stmt::Local { names, values, .. } = stmt else {
        return false;
    };
    let ([name], [value]) = (names.as_slice(), values.exprs.as_slice()) else {
        return false;
    };
    (!with_metatable || !name.const_binding)
        && matches!(direct_call(value), Some((Expr::Name { span, name }, [Expr::Bool { value, .. }], _))
            if name.bytes == b"newproxy" && *value == with_metatable
                && unit.use_at(*span).is_some_and(|site| site.binding.is_none()))
}

fn finalizer_installation_prefix(unit: &Unit<'_>, stmts: &[Stmt]) -> bool {
    matches!(stmts, [init, function, Stmt::Local { .. }, Stmt::Assign { .. }, ..]
        if proxy_initializer(unit, init, true) && fixed_callable(function))
}

pub(super) fn has_scoped_finalizer_shape(unit: &Unit<'_>) -> bool {
    matches!(unit.chunk().body.stmts.first(), Some(Stmt::Do { body, .. })
        if finalizer_installation_prefix(unit, &body.stmts))
}

pub(super) fn has_metatable_root_shape(unit: &Unit<'_>) -> bool {
    matches!(unit.chunk().body.stmts.as_slice(),
        [Stmt::Local { names, values, .. }, Stmt::Do { body, .. }, ..]
        if matches!(names.as_slice(), [name] if !name.const_binding)
            && values.exprs.is_empty()
            && finalizer_installation_prefix(unit, &body.stmts))
}

pub(super) fn has_callable_root_shape(unit: &Unit<'_>) -> bool {
    match unit.chunk().body.stmts.as_slice() {
        [init, function, Stmt::Return { .. }] => {
            proxy_initializer(unit, init, false) && fixed_callable(function)
        }
        stmts @ [_, _, _, _, Stmt::Return { values, .. }] => {
            values.exprs.is_empty() && finalizer_installation_prefix(unit, stmts)
        }
        _ => false,
    }
}

pub(super) fn seal_metatable_root<'a>(
    unit: &'a Unit<'a>,
    catalog: &'a HostApiCatalog,
    profile: &'a Profile,
) -> Result<PlannedUnit, PlanError> {
    let stage = match unit.chunk().body.stmts.last() {
        Some(Stmt::Return { values, .. }) if !values.exprs.is_empty() => {
            FinalizerStage::MetatableRead
        }
        _ if unit.chunk().body.stmts.len() == 12 => FinalizerStage::SettledFresh,
        _ if unit.chunk().body.stmts.len() == 13 => FinalizerStage::SettledFreshHandoff,
        _ if unit.chunk().body.stmts.len() == 14 => FinalizerStage::SettledFreshInvoke,
        _ if unit.chunk().body.stmts.len() == 15 => FinalizerStage::SettledFreshComplete,
        _ if unit.chunk().body.stmts.len() == 16 => FinalizerStage::SettledFreshRetire,
        _ if unit.chunk().body.stmts.len() == 18 => FinalizerStage::SettledFreshReclaim,
        _ => FinalizerStage::MetatableRoot,
    };
    seal_invocation_stage(unit, catalog, profile, stage)
}

#[cfg(test)]
#[test]
fn completion_seal_is_distinct_from_earlier_seals() {
    let profile = s1a_profile();
    let catalog = Default::default();
    let completion = analyze_with_caps(
        include_str!("../../../../tests/fixtures/luajit/strict-userdata/finalizer-complete.lua"),
        profile.caps,
    )
    .unwrap();
    for error in [
        seal_publication(&completion, &catalog, profile).unwrap_err(),
        seal_handoff(&completion, &catalog, profile).unwrap_err(),
        seal_invocation(&completion, &catalog, profile).unwrap_err(),
    ] {
        assert!(matches!(
            error.kind,
            PlanErrorKind::UnsupportedStatement { .. }
        ));
    }
    for earlier in [
        include_str!("../../../../tests/fixtures/luajit/strict-userdata/finalizer-publish.lua"),
        include_str!("../../../../tests/fixtures/luajit/strict-userdata/finalizer-handoff.lua"),
        include_str!("../../../../tests/fixtures/luajit/strict-userdata/finalizer-invoke.lua"),
    ] {
        let unit = analyze_with_caps(earlier, profile.caps).unwrap();
        let error = seal_finalizer_completion(&unit, &catalog, profile).unwrap_err();
        assert!(matches!(
            error.kind,
            PlanErrorKind::UnsupportedStatement { .. }
        ));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FinalizerStage {
    Invoke,
    Complete,
    ChildMetatableWrite,
    Retire,
    Reclaim,
    MetatableRoot,
    MetatableRead,
    SettledFresh,
    SettledFreshHandoff,
    SettledFreshInvoke,
    SettledFreshComplete,
    SettledFreshRetire,
    SettledFreshReclaim,
}

fn seal_invocation_stage<'a>(
    unit: &'a Unit<'a>,
    catalog: &'a HostApiCatalog,
    profile: &'a Profile,
    stage: FinalizerStage,
) -> Result<PlannedUnit, PlanError> {
    let root = &unit.chunk().body;
    let mut host = Planner::new(unit, catalog, profile, 0);
    let (keep, stmts) = if matches!(
        stage,
        FinalizerStage::MetatableRoot
            | FinalizerStage::MetatableRead
            | FinalizerStage::SettledFresh
            | FinalizerStage::SettledFreshHandoff
            | FinalizerStage::SettledFreshInvoke
            | FinalizerStage::SettledFreshComplete
            | FinalizerStage::SettledFreshRetire
            | FinalizerStage::SettledFreshReclaim
    ) {
        let [keep, stmts @ ..] = root.stmts.as_slice() else {
            return Err(host.unsupported_stmt(root.span, "outer metatable root declaration"));
        };
        (Some(keep), stmts)
    } else {
        (None, root.stmts.as_slice())
    };
    let [
        Stmt::Do { span, body },
        Stmt::Call { span: stmt, call },
        handoff,
        invoke,
        rest @ ..,
        finish @ Stmt::Return { .. },
    ] = stmts
    else {
        return Err(host.unsupported_stmt(root.span, "scoped finalizer invocation"));
    };
    let handoff = empty_do_marker(&mut host, handoff, 1)?;
    let invoke = empty_do_marker(&mut host, invoke, 2)?;
    let body_writes_child_metatable = keep.is_some() && has_child_metatable_write_body(body);
    // The settled-fresh suffix imports the child getter before its allocation,
    // so the write is part of that stage's shape. The earlier keep stages stay
    // readable without it.
    if matches!(
        stage,
        FinalizerStage::SettledFresh
            | FinalizerStage::SettledFreshHandoff
            | FinalizerStage::SettledFreshInvoke
            | FinalizerStage::SettledFreshComplete
            | FinalizerStage::SettledFreshRetire
            | FinalizerStage::SettledFreshReclaim
    ) && !body_writes_child_metatable
    {
        let at = body.stmts.get(1).map_or(body.span, stmt_span);
        return Err(host.unsupported_stmt(at, "settled fresh requires the child metatable write"));
    }
    let child_metatable_write =
        matches!(stage, FinalizerStage::ChildMetatableWrite) || body_writes_child_metatable;
    let retained_metatable = if let Some(keep) = keep {
        let [_, _, _, _, alias @ Stmt::Assign { .. }] = body.stmts.as_slice() else {
            return Err(host.unsupported_stmt(body.span, "exact metatable root assignment"));
        };
        Some((keep, alias))
    } else {
        None
    };
    let mut fresh_reclaim = None;
    let (
        complete,
        retire,
        collect,
        fresh,
        fresh_handoff,
        fresh_invoke,
        fresh_complete,
        fresh_retire,
    ) = match (stage, rest) {
        (FinalizerStage::Invoke, []) => (None, None, None, None, None, None, None, None),
        (
            FinalizerStage::SettledFreshRetire,
            [
                complete,
                retire,
                Stmt::Call { span, call },
                fresh @ Stmt::Do { .. },
                clear @ Stmt::Assign { .. },
                Stmt::Call {
                    span: last,
                    call: select,
                },
                marker @ Stmt::Do { .. },
                invoke_marker @ Stmt::Do { .. },
                complete_marker @ Stmt::Do { .. },
                retire_marker @ Stmt::Do { .. },
            ],
        ) => (
            Some(empty_do_marker(&mut host, complete, 3)?),
            Some(empty_do_marker(&mut host, retire, 4)?),
            Some(literal_collection(&mut host, *span, call)?),
            Some((fresh, clear, literal_collection(&mut host, *last, select)?)),
            Some(empty_do_marker(&mut host, marker, 1)?),
            Some(empty_do_marker(&mut host, invoke_marker, 2)?),
            Some(empty_do_marker(&mut host, complete_marker, 3)?),
            Some(empty_do_marker(&mut host, retire_marker, 4)?),
        ),
        (FinalizerStage::Complete | FinalizerStage::ChildMetatableWrite, [marker]) => (
            Some(empty_do_marker(&mut host, marker, 3)?),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        ),
        (FinalizerStage::Retire, [complete, retire]) => (
            Some(empty_do_marker(&mut host, complete, 3)?),
            Some(empty_do_marker(&mut host, retire, 4)?),
            None,
            None,
            None,
            None,
            None,
            None,
        ),
        (
            FinalizerStage::Reclaim | FinalizerStage::MetatableRoot | FinalizerStage::MetatableRead,
            [complete, retire, Stmt::Call { span, call }],
        ) => (
            Some(empty_do_marker(&mut host, complete, 3)?),
            Some(empty_do_marker(&mut host, retire, 4)?),
            Some(literal_collection(&mut host, *span, call)?),
            None,
            None,
            None,
            None,
            None,
        ),
        (
            FinalizerStage::SettledFresh,
            [
                complete,
                retire,
                Stmt::Call { span, call },
                fresh @ Stmt::Do { .. },
                clear @ Stmt::Assign { .. },
                Stmt::Call {
                    span: last,
                    call: select,
                },
            ],
        ) => (
            Some(empty_do_marker(&mut host, complete, 3)?),
            Some(empty_do_marker(&mut host, retire, 4)?),
            Some(literal_collection(&mut host, *span, call)?),
            Some((fresh, clear, literal_collection(&mut host, *last, select)?)),
            None,
            None,
            None,
            None,
        ),
        (
            FinalizerStage::SettledFreshHandoff,
            [
                complete,
                retire,
                Stmt::Call { span, call },
                fresh @ Stmt::Do { .. },
                clear @ Stmt::Assign { .. },
                Stmt::Call {
                    span: last,
                    call: select,
                },
                marker @ Stmt::Do { .. },
            ],
        ) => (
            Some(empty_do_marker(&mut host, complete, 3)?),
            Some(empty_do_marker(&mut host, retire, 4)?),
            Some(literal_collection(&mut host, *span, call)?),
            Some((fresh, clear, literal_collection(&mut host, *last, select)?)),
            Some(empty_do_marker(&mut host, marker, 1)?),
            None,
            None,
            None,
        ),
        (
            FinalizerStage::SettledFreshInvoke,
            [
                complete,
                retire,
                Stmt::Call { span, call },
                fresh @ Stmt::Do { .. },
                clear @ Stmt::Assign { .. },
                Stmt::Call {
                    span: last,
                    call: select,
                },
                marker @ Stmt::Do { .. },
                invoke_marker @ Stmt::Do { .. },
            ],
        ) => (
            Some(empty_do_marker(&mut host, complete, 3)?),
            Some(empty_do_marker(&mut host, retire, 4)?),
            Some(literal_collection(&mut host, *span, call)?),
            Some((fresh, clear, literal_collection(&mut host, *last, select)?)),
            Some(empty_do_marker(&mut host, marker, 1)?),
            Some(empty_do_marker(&mut host, invoke_marker, 2)?),
            None,
            None,
        ),
        // The third empty marker seals the value-level completion of the
        // fresh dispatch. It is the same source shape as the invoke stage
        // plus one depth-three marker, so nothing else can be interleaved.
        (
            FinalizerStage::SettledFreshComplete,
            [
                complete,
                retire,
                Stmt::Call { span, call },
                fresh @ Stmt::Do { .. },
                clear @ Stmt::Assign { .. },
                Stmt::Call {
                    span: last,
                    call: select,
                },
                marker @ Stmt::Do { .. },
                invoke_marker @ Stmt::Do { .. },
                complete_marker @ Stmt::Do { .. },
            ],
        ) => (
            Some(empty_do_marker(&mut host, complete, 3)?),
            Some(empty_do_marker(&mut host, retire, 4)?),
            Some(literal_collection(&mut host, *span, call)?),
            Some((fresh, clear, literal_collection(&mut host, *last, select)?)),
            Some(empty_do_marker(&mut host, marker, 1)?),
            Some(empty_do_marker(&mut host, invoke_marker, 2)?),
            Some(empty_do_marker(&mut host, complete_marker, 3)?),
            None,
        ),
        // The fifth group appends the ordinary reclamation of the fresh
        // object: after the fourth marker, the guest clears the back edge the
        // second child installed and runs one plain collection. Both
        // statements reuse imports the artifact already projects.
        (
            FinalizerStage::SettledFreshReclaim,
            [
                complete,
                retire,
                Stmt::Call { span, call },
                fresh @ Stmt::Do { .. },
                clear @ Stmt::Assign { .. },
                Stmt::Call {
                    span: last,
                    call: select,
                },
                marker @ Stmt::Do { .. },
                invoke_marker @ Stmt::Do { .. },
                complete_marker @ Stmt::Do { .. },
                retire_marker @ Stmt::Do { .. },
                reclaim_clear @ Stmt::Assign { .. },
                Stmt::Call {
                    span: reclaim_span,
                    call: reclaim_call,
                },
            ],
        ) => {
            let (reclaim_callee, reclaim_call_span) =
                literal_collection(&mut host, *reclaim_span, reclaim_call)?;
            fresh_reclaim = Some((reclaim_clear, reclaim_callee, reclaim_call_span));
            (
                Some(empty_do_marker(&mut host, complete, 3)?),
                Some(empty_do_marker(&mut host, retire, 4)?),
                Some(literal_collection(&mut host, *span, call)?),
                Some((fresh, clear, literal_collection(&mut host, *last, select)?)),
                Some(empty_do_marker(&mut host, marker, 1)?),
                Some(empty_do_marker(&mut host, invoke_marker, 2)?),
                Some(empty_do_marker(&mut host, complete_marker, 3)?),
                Some(empty_do_marker(&mut host, retire_marker, 4)?),
            )
        }
        _ => return Err(host.unsupported_stmt(root.span, "exact finalizer continuation")),
    };
    seal_scoped_finalizer(
        host,
        (*span, body),
        (*stmt, call),
        finish,
        Some(FinalizerMarkers {
            stage: Some(stage),
            handoff,
            invoke: Some(invoke),
            complete,
            retire,
            collect,
            table_exclusion: false,
            child_metatable_write,
            retained_metatable,
            fresh,
            fresh_handoff,
            fresh_invoke,
            fresh_complete,
            fresh_retire,
            fresh_reclaim,
        }),
    )
}

pub(super) fn is_empty_do_marker(stmt: &Stmt, depth: usize) -> bool {
    let Stmt::Do { body, .. } = stmt else {
        return false;
    };
    match (depth, body.stmts.as_slice()) {
        (1, []) => true,
        (2.., [inner]) => is_empty_do_marker(inner, depth - 1),
        _ => false,
    }
}

fn empty_do_marker(
    host: &mut Planner<'_, '_>,
    stmt: &Stmt,
    depth: usize,
) -> Result<Span, PlanError> {
    let here = stmt_span(stmt);
    let Stmt::Do { span, body } = stmt else {
        return Err(host.unsupported_stmt(here, "nested empty finalizer marker"));
    };
    match (depth, body.stmts.as_slice()) {
        (1, []) => {}
        (2.., [inner]) => {
            empty_do_marker(host, inner, depth - 1)?;
        }
        _ => return Err(host.unsupported_stmt(here, "nested empty finalizer marker")),
    }
    host.budget
        .add_block(host.profile.caps, body.span, host.unit)?;
    node(host, *span)?;
    Ok(*span)
}

fn seal_scoped_finalizer<'a>(
    mut host: Planner<'a, 'a>,
    (span, body): (Span, &'a ast::Block),
    (stmt, call): (Span, &'a Expr),
    finish: &'a Stmt,
    handoff: Option<FinalizerMarkers<'a>>,
) -> Result<PlannedUnit, PlanError> {
    let (unit, profile) = (host.unit, host.profile);
    let table_exclusion = handoff.is_some_and(|markers| markers.table_exclusion);
    let stmts = if handoff.is_some_and(|markers| markers.retained_metatable.is_some()) {
        &body.stmts[..body.stmts.len() - 1]
    } else {
        body.stmts.as_slice()
    };
    let (init, function, mt, write, shared_table) = match (table_exclusion, stmts) {
        (
            false,
            [
                init,
                function,
                mt @ Stmt::Local { .. },
                write @ Stmt::Assign { .. },
            ],
        ) => (init, function, mt, write, None),
        (
            true,
            [
                init,
                function,
                mt @ Stmt::Local { .. },
                write @ Stmt::Assign { .. },
                table @ Stmt::Local { .. },
                attach @ Stmt::Call { .. },
            ],
        ) => (init, function, mt, write, Some((table, attach))),
        _ => return Err(host.unsupported_stmt(body.span, "exact scoped finalizer installation")),
    };
    if !handoff.is_some_and(|markers| markers.retained_metatable.is_some())
        && !matches!(finish, Stmt::Return { values, .. } if values.exprs.is_empty())
    {
        return Err(host.unsupported_stmt(stmt_span(finish), "empty return after publication"));
    }
    host.budget.add_block(profile.caps, body.span, unit)?;
    node(&mut host, span)?;
    let (callee, call_span) = literal_collection(&mut host, stmt, call)?;
    seal_callable(
        host,
        CallableRoot {
            init,
            function,
            finish,
            install: Some((mt, write)),
            publication: Some((callee, call_span, span)),
            handoff,
            shared_table,
        },
    )
}

fn literal_collection<'a>(
    host: &mut Planner<'a, '_>,
    stmt: Span,
    call: &'a Expr,
) -> Result<(&'a Expr, Span), PlanError> {
    let Some((callee, [mode @ Expr::String { bytes, .. }], call_span)) = direct_call(call) else {
        return Err(host.unsupported_expr(call.span(), "collectgarbage with literal collect mode"));
    };
    if bytes != b"collect" {
        return Err(host.unsupported_expr(mode.span(), "literal collect mode"));
    }
    for at in [stmt, call_span, callee.span(), mode.span()] {
        node(host, at)?;
    }
    host.budget
        .add_call_site(host.profile.caps, call_span, host.unit)?;
    Ok((callee, call_span))
}

struct CallableRoot<'a> {
    init: &'a Stmt,
    function: &'a Stmt,
    finish: &'a Stmt,
    install: Option<(&'a Stmt, &'a Stmt)>,
    publication: Option<(&'a Expr, Span, Span)>,
    handoff: Option<FinalizerMarkers<'a>>,
    shared_table: Option<(&'a Stmt, &'a Stmt)>,
}

struct RunControlSource<'a> {
    stmt_span: Span,
    call: &'a Expr,
    span: Span,
    callee: &'a Expr,
    option_span: Span,
    option: &'a [u8],
    data: Option<(Span, i32)>,
}

impl RunControlSource<'_> {
    fn matches_args(&self, args: &[ExprPlan]) -> bool {
        let Some((ExprPlan::String { span, value }, rest)) = args.split_first() else {
            return false;
        };
        *span == self.option_span
            && value.as_bytes() == self.option
            && match (self.data, rest) {
                (None, []) => true,
                (
                    Some((span, value)),
                    [
                        ExprPlan::Number {
                            span: planned,
                            value: number,
                        },
                    ],
                ) => *planned == span && number.to_bits() == f64::from(value).to_bits(),
                _ => false,
            }
    }

    fn target(&self) -> &'static str {
        if self.data.is_some() {
            super::super::host_owner::GC_OPTION
        } else {
            super::super::host_owner::GC_OPTION_ABSENT
        }
    }
}

fn completion_run_control<'a>(
    unit: &Unit<'_>,
    stage: Option<FinalizerStage>,
    child: &'a ast::Block,
) -> Option<RunControlSource<'a>> {
    if stage != Some(FinalizerStage::Complete) {
        return None;
    }
    let [
        _,
        _,
        _,
        Stmt::Call { .. },
        Stmt::Call {
            span: stmt_span,
            call,
        },
        Stmt::Call { .. },
    ] = child.stmts.as_slice()
    else {
        return None;
    };
    // The surrounding seal still proves the assertion and terminal error.
    let (callee, option, data, span) = if let Some((callee, [option], span)) = direct_call(call) {
        (callee, option, None, span)
    } else {
        let (callee, [option, data], span) = direct_call(call)?;
        (callee, option, Some(data), span)
    };
    let Expr::String {
        span: option_span,
        bytes,
    } = option
    else {
        return None;
    };
    if !matches!(callee, Expr::Name { name, span } if name.bytes == b"collectgarbage"
            && unit.use_at(*span).is_some_and(|site| site.binding.is_none() && site.function_id == 1))
    {
        return None;
    }
    let data = match (bytes.as_slice(), data) {
        (b"stop" | b"restart", None) => None,
        (
            b"setpause" | b"setstepmul",
            Some(Expr::Number {
                span,
                raw,
                kind: ast::NumberKind::Integer,
            }),
        ) if unit.text(*span) == raw && raw.bytes().all(|byte| byte.is_ascii_digit()) => {
            Some((*span, raw.parse::<i32>().ok()?))
        }
        _ => return None,
    };
    Some(RunControlSource {
        stmt_span: *stmt_span,
        call,
        span,
        callee,
        option_span: *option_span,
        option: bytes,
        data,
    })
}

fn validate_run_control(
    unit: &Unit<'_>,
    stage: Option<FinalizerStage>,
    child: &ast::Block,
    draft: &PlanDraft<'_>,
    planned: Option<&ExprPlan>,
) -> Result<(), PlanError> {
    let source = completion_run_control(unit, stage, child);
    match (source, planned) {
        (None, None) => Ok(()),
        (Some(source), Some(ExprPlan::Call { span, site }))
            if *span == source.span
                && draft.sites.get(*site as usize).is_some_and(|site| {
                    site.span == source.span
                        && site.callee_span == source.callee.span()
                        && site.origin == SiteOrigin::FinalizerRunControl
                        && site.roots.is_empty()
                        && source.matches_args(&site.args)
                        && draft
                            .calls
                            .get(site.call as usize)
                            .is_some_and(|call| call.target.name == source.target())
                }) =>
        {
            Ok(())
        }
        (_, planned) => Err(error(
            unit,
            Phase::Validate,
            planned.map_or(child.span, ExprPlan::span),
            PlanErrorKind::ShapeMismatch {
                ast_shape: "completion callback literal run-control statement".into(),
                plan_shape: "mismatched run-control call site".into(),
            },
        )),
    }
}

fn seal_callable<'a>(
    mut host: Planner<'a, 'a>,
    CallableRoot {
        init,
        function,
        finish,
        install,
        publication,
        handoff,
        shared_table,
    }: CallableRoot<'a>,
) -> Result<PlannedUnit, PlanError> {
    let (unit, catalog, profile) = (host.unit, host.catalog, host.profile);
    let root = &unit.chunk().body;
    scan_shadowed_builtin_calls(unit, profile)?;
    let Stmt::LocalFunction {
        span,
        name,
        const_binding: false,
        func,
    } = function
    else {
        return Err(host.unsupported_stmt(
            root.span,
            "one userdata initializer, callable and terminal invocation",
        ));
    };
    let [param] = func.params.as_slice() else {
        return Err(host.unsupported_stmt(*span, "one userdata parameter"));
    };
    if func.vararg || func.self_param {
        return Err(host.unsupported_stmt(*span, "one fixed userdata parameter"));
    }
    let child = &func.body;
    let [new_table, new_other, store, compare, tail @ ..] = child.stmts.as_slice() else {
        return Err(host.unsupported_stmt(child.span, "userdata callable body"));
    };
    // Each terminal form seals its own observer and root invocation below.
    let writes_metatable = handoff.is_some_and(|markers| markers.child_metatable_write);
    let stage = handoff.and_then(|markers| markers.stage);
    let run_control_stmt = completion_run_control(unit, stage, child);
    let tail = if run_control_stmt.is_some() {
        &tail[1..]
    } else {
        tail
    };
    let (terminal, metatable_write) = match (writes_metatable, tail) {
        (false, []) => (Terminal::Bool, None),
        (false, [result @ Stmt::Return { .. }]) => (Terminal::Normal(result), None),
        (false, [stmt @ Stmt::Call { call, .. }]) => (Terminal::Error(stmt, call), None),
        (true, [write @ Stmt::Assign { .. }, stmt @ Stmt::Call { call, .. }]) => {
            (Terminal::Error(stmt, call), Some(write))
        }
        _ => return Err(host.unsupported_stmt(child.span, "userdata callable body")),
    };
    let has_assertion = !matches!(terminal, Terminal::Bool);
    let mut uses = Uses {
        unit,
        spans: Vec::new(),
    };
    let fresh_suffix = handoff.and_then(|markers| markers.fresh);
    let fresh_handoff = handoff.and_then(|markers| markers.fresh_handoff);
    let fresh_invoke = handoff.and_then(|markers| markers.fresh_invoke);
    let fresh_complete = handoff.and_then(|markers| markers.fresh_complete);
    let fresh_retire = handoff.and_then(|markers| markers.fresh_retire);
    let fresh_reclaim = handoff.and_then(|markers| markers.fresh_reclaim);
    let retained = handoff
        .and_then(|markers| markers.retained_metatable)
        .map(|(keep, alias)| declare_metatable_root(&mut host, keep).map(|id| (id, alias)))
        .transpose()?;
    let (caller, init) = if install.is_some() {
        finalizer_userdata(&mut host, &mut uses, init, publication.is_some())?
    } else {
        local(&mut host, &mut uses, init, 0, true)?
    };
    let binding = declare(&mut host, name, 0, BindingKind::Function)?;
    let param = declare(&mut host, param, 1, BindingKind::Param)?;
    host.budget.add_block(profile.caps, child.span, unit)?;
    let (table, new_table) = local(&mut host, &mut uses, new_table, 1, false)?;
    let (other, new_other) = local(&mut host, &mut uses, new_other, 1, true)?;
    // Positive syntax accounts for the metatable and optional plain table
    // locals after the five callable declarations.
    if unit.resolution().bindings.len()
        != host.budget.bindings as usize
            + usize::from(install.is_some())
            + usize::from(shared_table.is_some())
            + usize::from(fresh_suffix.is_some())
    {
        return Err(host.unsupported_stmt(*span, "userdata callable binding inventory"));
    }
    let Stmt::Assign {
        targets, values, ..
    } = store
    else {
        return Err(host.unsupported_stmt(stmt_span(store), "userdata numeric store"));
    };
    let ([target], [value]) = (targets.as_slice(), values.exprs.as_slice()) else {
        return Err(host.unsupported_stmt(stmt_span(store), "one userdata store operand"));
    };
    let ast::AssignTarget::Index {
        span: target_span,
        table: base,
        key,
        nav: false,
    } = target
    else {
        return Err(host.unsupported_target(target.span(), "userdata numeric store"));
    };
    let key = index_operands(&mut host, &mut uses, *target_span, base, key, table)?;
    let stored = if uses.is_binding(value, 1, param) {
        uses.binding(&host, value, 1, param)?;
        UserdataOperand::UserdataParam(param)
    } else if !has_assertion {
        uses.binding(&host, value, 1, other)?;
        UserdataOperand::UserdataLocal(other)
    } else {
        return Err(host.unsupported_expr(value.span(), "expected the incoming userdata"));
    };
    let store_span = target.span();
    let store = host.compiler_call(CompilerOp::SetNumberUserdata, store_span)?;

    let (observer, [observed, operand], compare_span) = if has_assertion {
        let Stmt::Call { span, call } = compare else {
            return Err(host.unsupported_stmt(stmt_span(compare), "userdata assertion"));
        };
        let (assertion, [condition], assert_span) = direct_call(call)
            .ok_or_else(|| host.unsupported_stmt(*span, "assert(rawequal(t[1], userdata))"))?;
        uses.global(&host, assertion, 1, b"assert")?;
        node(&mut host, assert_span)?;
        node(&mut host, assertion.span())?;
        host.budget.add_call_site(profile.caps, assert_span, unit)?;
        direct_call(condition).ok_or_else(|| {
            host.unsupported_expr(condition.span(), "expected the userdata identity observer")
        })?
    } else {
        terminal_call(&host, compare)?
    };
    uses.global(&host, observer, 1, b"rawequal")?;
    if has_assertion && key != 1.0 {
        return Err(host.unsupported_expr(*target_span, "expected userdata key 1"));
    }
    if key != index(&mut host, &mut uses, observed, table)? {
        return Err(
            host.unsupported_expr(observed.span(), "store and observer must use the same key")
        );
    }
    uses.binding(&host, operand, 1, param)?;
    host.budget
        .add_call_site(profile.caps, compare_span, unit)?;
    let target = observer_target(unit, profile, compare_span)?;
    let target = resolve_target(
        catalog,
        profile,
        target,
        compare_span,
        diagnostic_position(unit, observer.span()),
    )?;
    let assert_span = stmt_span(compare);
    let compare = host.push_call(compare_span, HostOrigin::UserdataCallableObserver, target)?;
    let run_control = if let Some(option) = run_control_stmt {
        uses.global(&host, option.callee, 1, b"collectgarbage")?;
        node(&mut host, option.stmt_span)?;
        // One emitted let discards the scheduler result in a child local.
        host.add_instruction(option.stmt_span)?;
        host.budget
            .add_local(profile.caps, option.stmt_span, unit)?;
        Some(host.plan_call_expr(option.call, SiteOrigin::FinalizerRunControl)?)
    } else {
        None
    };

    let invoke = if install.is_some() {
        if !matches!(terminal, Terminal::Error(..)) {
            return Err(host.unsupported_stmt(child.span, "sealed userdata Result-error body"));
        }
        None
    } else {
        let (callee, arg, span) = if matches!(terminal, Terminal::Error(..)) {
            let (protected, [callee, arg], span) = terminal_call(&host, finish)?;
            uses.global(&host, protected, 0, b"pcall")?;
            node(&mut host, protected.span())?;
            host.budget.add_call_site(profile.caps, span, unit)?;
            (callee, arg, span)
        } else {
            let (callee, [arg], span) = terminal_call(&host, finish)?;
            (callee, arg, span)
        };
        uses.binding(&host, callee, 0, binding)?;
        uses.binding(&host, arg, 0, caller)?;
        Some([span, callee.span(), arg.span()])
    };
    let result = if let Terminal::Error(stmt, call) = terminal {
        Some(error_result(
            &mut host,
            &mut uses,
            call,
            stmt_span(stmt),
            assert_span,
        )?)
    } else {
        None
    };
    let install = if let Some((metatable, write)) = install {
        if !matches!(&result, Some(CallableResult::ErrBytes { payload, .. }) if payload == &[0, 255])
        {
            return Err(host.unsupported_stmt(child.span, "exact userdata finalizer error payload"));
        }
        let mut install =
            finalizer_install(&mut host, &mut uses, metatable, write, caller, binding)?;
        install.run_control = run_control;
        if let Some((keep, alias)) = retained {
            install.retained_metatable = Some((
                keep,
                plan_metatable_alias(&mut host, &mut uses, alias, keep, install.metatable)?,
            ));
        }
        if let Some((callee, span, scope)) = publication {
            uses.global(&host, callee, 0, b"collectgarbage")?;
            let bindings = &unit.resolution().bindings;
            let scope_id = bindings[caller].scope_id;
            let expires = |id: BindingId| {
                bindings[id].scope_id == scope_id
                    && bindings[id].visible_to == scope.end
                    && bindings[id].visible_to <= callee.span().start
            };
            if ![caller, binding, install.metatable]
                .into_iter()
                .all(expires)
            {
                return Err(host.unsupported_stmt(
                    scope,
                    "finalizer locals must leave scope before collection",
                ));
            }
            host.add_instruction(span)?;
            host.add_instruction(span)?;
            host.budget.add_local(profile.caps, span, unit)?;
            let call = host.compiler_call(CompilerOp::CollectPendingFinalizers, span)?;
            let handoff = if let Some(FinalizerMarkers {
                handoff: span,
                invoke,
                complete,
                retire,
                collect,
                ..
            }) = handoff
            {
                host.budget.add_call_site(profile.caps, span, unit)?;
                host.add_instruction(span)?;
                let call = host.compiler_call(CompilerOp::FinishFinalizerHandoff, span)?;
                let invoke = if let Some(span) = invoke {
                    host.budget.add_call_site(profile.caps, span, unit)?;
                    for _ in 0..2 {
                        host.add_instruction(span)?;
                        host.budget.add_local(profile.caps, span, unit)?;
                    }
                    let issue = host.compiler_call(CompilerOp::IssueRootedFinalizer, span)?;
                    let complete = if let Some(at) = complete {
                        host.budget.add_call_site(profile.caps, at, unit)?;
                        host.add_instruction(at)?;
                        let call = host.compiler_call(CompilerOp::CompleteRootedFinalizer, at)?;
                        let retire = if let Some(span) = retire {
                            host.budget.add_call_site(profile.caps, span, unit)?;
                            host.add_instruction(span)?;
                            let call =
                                host.compiler_call(CompilerOp::RetireRootedFinalizer, span)?;
                            // The exact root shape has no binding in scope here.
                            let collect = if let Some((callee, span)) = collect {
                                uses.global(&host, callee, 0, b"collectgarbage")?;
                                host.add_instruction(span)?;
                                Some((
                                    host.compiler_call(
                                        CompilerOp::CollectAfterFinalizerRetirement,
                                        span,
                                    )?,
                                    span,
                                ))
                            } else {
                                None
                            };
                            Some(FinalizerRetire {
                                call,
                                span,
                                collect,
                            })
                        } else {
                            None
                        };
                        Some(FinalizerComplete {
                            call,
                            span: at,
                            retire,
                        })
                    } else {
                        None
                    };
                    Some(FinalizerInvoke {
                        issue,
                        span,
                        complete,
                    })
                } else {
                    None
                };
                Some(FinalizerHandoff { call, span, invoke })
            } else {
                None
            };
            install.publish = Some(FinalizerPublish {
                call,
                span,
                handoff,
            });
            // Keep the handoff import prefix. This setup executes before
            // collection, but its new source import follows the handoff.
            if let Some((table, attach)) = shared_table {
                let (plain, setup) = plan_shared_table(
                    &mut host,
                    &mut uses,
                    table,
                    attach,
                    [caller, other],
                    install.metatable,
                )?;
                if !expires(plain) {
                    return Err(host.unsupported_stmt(
                        scope,
                        "plain table must leave scope before collection",
                    ));
                }
                install.shared_table = Some(setup);
            }
            // The child runs first, but the getter import follows the completion prefix.
            if let Some(write) = metatable_write {
                install.child_metatable_write = Some(plan_child_metatable_write(
                    &mut host, &mut uses, write, param,
                )?);
            }
            // The terminal read import follows the unchanged prefix, including
            // the child getter when present.
            if let Some((keep, _)) = retained {
                install.read_metatable = plan_metatable_read(&mut host, &mut uses, finish, keep)?;
                if let Some((block, clear, select)) = fresh_suffix {
                    install.fresh = Some(plan_settled_fresh(
                        &mut host,
                        &mut uses,
                        keep,
                        block,
                        clear,
                        select,
                        FreshSuffixMarkers {
                            handoff: fresh_handoff,
                            invoke: fresh_invoke,
                            complete: fresh_complete,
                            retire: fresh_retire,
                            reclaim: fresh_reclaim,
                        },
                    )?);
                }
            }
        }
        Some(install)
    } else {
        None
    };
    if uses.spans.len() != unit.resolution().uses.len() {
        return Err(host.unsupported_stmt(root.span, "userdata callable use inventory"));
    }
    let finish_span = stmt_span(finish);
    // Root materialization and terminal operation, then the child store and observer.
    // The three allocation statements were already charged by local().
    for at in [*span, finish_span, store_span, compare_span] {
        host.add_instruction(at)?;
    }
    // Shared syntax not yet charged: declaration and parameter, store and
    // operand, child observer statement, root return, and the call operands.
    for at in [
        *span,
        unit.resolution().bindings[param].span,
        stmt_span(&child.stmts[2]),
        value.span(),
        assert_span,
        compare_span,
        observer.span(),
        operand.span(),
        finish_span,
    ] {
        node(&mut host, at)?;
    }
    for at in invoke.into_iter().flatten() {
        node(&mut host, at)?;
    }
    for at in [store_span, *span] {
        // Discarded store result and Core's hidden callable slot.
        host.budget.add_local(profile.caps, at, unit)?;
    }
    if install.is_none() {
        host.budget.add_local(profile.caps, finish_span, unit)?; // Staged ID.
    }
    let transport = UserdataCallable {
        binding,
        param,
        caller,
        declaration: *span,
        child_setup: BlockPlan {
            span: child.span,
            stmts: vec![new_table, new_other],
        },
        table,
        key,
        stored,
        store,
        store_span,
        compare,
        compare_span,
        finish_span,
    };
    let (callable, decoder_budget) = if let Terminal::Normal(result) = terminal {
        let return_span = stmt_span(result);
        let completion = completion(&mut host, result)?;
        let budget = completion.decoder_budget();
        (
            CallablePlan::UserdataCompletion(
                transport,
                NormalResult {
                    completion,
                    assert_span,
                    return_span,
                },
            ),
            Some((return_span, budget)),
        )
    } else if let Some(result @ CallableResult::ErrBytes { error_span, .. }) = result {
        if let Some(install) = install {
            host.add_instruction(error_span)?;
            (
                CallablePlan::UserdataFinalizer(transport, result, Box::new(install)),
                None,
            )
        } else {
            (
                CallablePlan::UserdataResult(transport, result),
                Some((error_span, PAIR_DECODER_BUDGET)),
            )
        }
    } else {
        host.add_instruction(finish_span)?;
        let finish = host.compiler_call(CompilerOp::ReturnScalar, finish_span)?;
        (CallablePlan::UserdataBool(transport, finish), None)
    };
    if let Some((exit_span, (stmts, locals))) = decoder_budget {
        for _ in 0..stmts {
            host.add_instruction(finish_span)?;
        }
        for _ in 0..locals {
            host.budget.add_local(profile.caps, finish_span, unit)?;
        }
        host.add_instruction(exit_span)?;
    }
    let mut draft = host.into_draft(BlockPlan {
        span: root.span,
        stmts: vec![init],
    });
    check_caps(unit, &draft)?;
    draft.budget.locals -= 1; // Hidden slot belongs to Core, not the frontend builder.
    let (shared_site, run_control) = match &callable {
        CallablePlan::UserdataFinalizer(_, _, install) => {
            let shared = install.shared_table.as_ref().map(|block| {
                let [_, PlanStmt::Call { call, .. }] = block.stmts.as_slice() else {
                    unreachable!("sealed shared table setup")
                };
                call
            });
            (shared, install.run_control.as_ref())
        }
        _ => (None, None),
    };
    validate_run_control(unit, stage, child, &draft, run_control)?;
    // Shared-table exclusion and completion run control are disjoint stages.
    validate_site_references(
        unit,
        &draft,
        shared_site
            .or(run_control)
            .map_or(&[], std::slice::from_ref),
    )?;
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

fn finalizer_userdata(
    host: &mut Planner<'_, '_>,
    uses: &mut Uses<'_>,
    stmt: &Stmt,
    finalizable: bool,
) -> Result<(BindingId, PlanStmt), PlanError> {
    let (span, name, value) = finalizer_local(host, stmt)?;
    let Some((callee, [arg @ Expr::Bool { value: true, .. }], call_span)) = direct_call(value)
    else {
        return Err(host.unsupported_stmt(span, "sealed newproxy(true) initializer"));
    };
    uses.global(host, callee, 0, b"newproxy")?;
    host.budget
        .add_call_site(host.profile.caps, call_span, host.unit)?;
    for at in [span, call_span, callee.span(), arg.span()] {
        node(host, at)?;
    }
    let op = if finalizable {
        CompilerOp::AllocFinalizableUserdataLocal
    } else {
        CompilerOp::AllocUserdataLocal
    };
    let alloc = host.compiler_call(op, call_span)?;
    host.add_instruction(span)?;
    let binding = declare(host, name, 0, BindingKind::Local)?;
    Ok((
        binding,
        PlanStmt::Local {
            span,
            binding,
            // The seal absorbs the literal; only the binding ID reaches this op.
            value: ExprPlan::AllocUserdataLocal {
                span: call_span,
                callee_span: callee.span(),
                arg_span: arg.span(),
                with_metatable: true,
                finalizable,
                alloc,
            },
        },
    ))
}

fn finalizer_local<'a>(
    host: &Planner<'_, '_>,
    stmt: &'a Stmt,
) -> Result<(Span, &'a Name, &'a Expr), PlanError> {
    if let Stmt::Local {
        span,
        names,
        values,
    } = stmt
        && let (
            [
                ast::LocalName {
                    name,
                    const_binding: false,
                },
            ],
            [value],
        ) = (names.as_slice(), values.exprs.as_slice())
    {
        return Ok((*span, name, value));
    }
    Err(host.unsupported_stmt(
        stmt_span(stmt),
        "one mutable finalizer local with one initializer",
    ))
}

fn finalizer_install(
    host: &mut Planner<'_, '_>,
    uses: &mut Uses<'_>,
    stmt: &Stmt,
    write: &Stmt,
    caller: BindingId,
    binding: BindingId,
) -> Result<FinalizerInstall, PlanError> {
    let (span, name, value) = finalizer_local(host, stmt)?;
    let (callee, [arg], call_span) = direct_call(value)
        .ok_or_else(|| host.unsupported_stmt(span, "sealed getmetatable(userdata) initializer"))?;
    uses.global(host, callee, 0, b"getmetatable")?;
    uses.binding(host, arg, 0, caller)?;
    host.budget
        .add_call_site(host.profile.caps, call_span, host.unit)?;
    let metatable = declare(host, name, 0, BindingKind::Local)?;
    // This temporary cannot escape: the sole consumer attaches it in the
    // same install operation that writes its raw __gc field.
    let alloc = host.compiler_call(CompilerOp::NewTable, call_span)?;
    let Stmt::Assign {
        span: write_span,
        targets,
        values,
    } = write
    else {
        unreachable!("the installation root has an assignment");
    };
    let (
        [
            ast::AssignTarget::Field {
                span: target_span,
                table,
                name: field,
                nav: false,
            },
        ],
        [rhs],
    ) = (targets.as_slice(), values.exprs.as_slice())
    else {
        return Err(host.unsupported_stmt(*write_span, "one raw __gc field assignment"));
    };
    if field.bytes != b"__gc" {
        return Err(host.unsupported_target(*target_span, "expected raw __gc field"));
    }
    uses.binding(host, table, 0, metatable)?;
    uses.binding(host, rhs, 0, binding)?;
    for at in [
        span,
        call_span,
        callee.span(),
        arg.span(),
        *write_span,
        *target_span,
        table.span(),
        rhs.span(),
    ] {
        node(host, at)?;
    }
    host.add_instruction(span)?; // Allocate the fresh metatable.
    host.budget
        .add_local(host.profile.caps, *write_span, host.unit)?; // Discard the write result.
    // The common root terminal instruction accounts for the non-returning write.
    let write = host.compiler_call(CompilerOp::InstallUserdataGc, *write_span)?;
    Ok(FinalizerInstall {
        #[cfg(test)]
        install_only: None,
        run_control: None,
        setup: BlockPlan {
            span,
            stmts: vec![PlanStmt::Local {
                span,
                binding: metatable,
                value: ExprPlan::Table {
                    span: call_span,
                    alloc,
                },
            }],
        },
        metatable,
        write,
        write_span: *write_span,
        shared_table: None,
        publish: None,
        child_metatable_write: None,
        retained_metatable: None,
        read_metatable: None,
        fresh: None,
    })
}

fn declare_metatable_root(host: &mut Planner<'_, '_>, stmt: &Stmt) -> Result<BindingId, PlanError> {
    if let Stmt::Local {
        span,
        names,
        values,
    } = stmt
        && let [name] = names.as_slice()
        && !name.const_binding
        && values.exprs.is_empty()
    {
        node(host, *span)?;
        return declare(host, &name.name, 0, BindingKind::Local);
    }
    Err(host.unsupported_stmt(stmt_span(stmt), "one uninitialized outer metatable local"))
}

fn plan_metatable_alias(
    host: &mut Planner<'_, '_>,
    uses: &mut Uses<'_>,
    stmt: &Stmt,
    keep: BindingId,
    metatable: BindingId,
) -> Result<Span, PlanError> {
    if let Stmt::Assign {
        span,
        targets,
        values,
    } = stmt
        && let ([ast::AssignTarget::Name(name)], [value]) =
            (targets.as_slice(), values.exprs.as_slice())
        && host
            .unit
            .use_at(name.span)
            .is_some_and(|site| site.binding == Some(keep) && site.function_id == 0)
    {
        uses.record(host, name.span)?;
        uses.binding(host, value, 0, metatable)?;
        for at in [*span, name.span, value.span()] {
            node(host, at)?;
        }
        host.add_instruction(*span)?;
        return Ok(*span);
    }
    Err(host.unsupported_stmt(
        stmt_span(stmt),
        "retain the installed metatable in the outer local",
    ))
}

fn plan_metatable_read(
    host: &mut Planner<'_, '_>,
    uses: &mut Uses<'_>,
    stmt: &Stmt,
    keep: BindingId,
) -> Result<Option<(HostCallId, Span)>, PlanError> {
    let Stmt::Return { span, values } = stmt else {
        unreachable!("sealed finalizer return");
    };
    if values.exprs.is_empty() {
        return Ok(None);
    }
    let [
        Expr::SuffixChain {
            span: index,
            base: table,
            steps,
        },
    ] = values.exprs.as_slice()
    else {
        return Err(host.unsupported_stmt(*span, "return the retained metatable's slot 1"));
    };
    let [
        Suffix::Index {
            key,
            span: subscript,
            nav: false,
        },
    ] = steps.as_slice()
    else {
        return Err(host.unsupported_expr(*index, "one retained metatable subscript"));
    };
    if !matches!(key, Expr::Number { raw, kind: ast::NumberKind::Integer, .. } if raw == "1") {
        return Err(host.unsupported_expr(key.span(), "literal integer metatable slot 1"));
    }
    uses.binding(host, table, 0, keep)?;
    for at in [*index, *subscript, table.span(), key.span()] {
        node(host, at)?;
    }
    host.budget
        .add_call_site(host.profile.caps, *index, host.unit)?;
    host.add_instruction(*span)?;
    Ok(Some((
        host.compiler_call(CompilerOp::ReadRetainedFinalizerUserdata, *index)?,
        *index,
    )))
}

fn retained_slot(
    host: &mut Planner<'_, '_>,
    uses: &mut Uses<'_>,
    expr: &Expr,
    keep: BindingId,
) -> Result<(), PlanError> {
    let Expr::SuffixChain { span, base, steps } = expr else {
        return Err(host.unsupported_expr(expr.span(), "retained metatable slot 1"));
    };
    let [
        Suffix::Index {
            span: subscript,
            key,
            nav: false,
        },
    ] = steps.as_slice()
    else {
        return Err(host.unsupported_expr(*span, "one retained metatable index"));
    };
    if !matches!(key, Expr::Number { raw, kind: ast::NumberKind::Integer, .. } if raw == "1") {
        return Err(host.unsupported_expr(key.span(), "literal integer slot 1"));
    }
    uses.binding(host, base, 0, keep)?;
    for at in [*span, *subscript, base.span(), key.span()] {
        node(host, at)?;
    }
    Ok(())
}

fn plan_retained_edge_clear<'a>(
    host: &mut Planner<'a, '_>,
    uses: &mut Uses<'a>,
    keep: BindingId,
    clear: &'a Stmt,
) -> Result<(HostCallId, Span), PlanError> {
    let Stmt::Assign {
        span: clear_span,
        targets,
        values,
    } = clear
    else {
        unreachable!()
    };
    let (
        [
            ast::AssignTarget::Index {
                span: target_span,
                table,
                key,
                nav: false,
            },
        ],
        [Expr::Nil { span: nil_span }],
    ) = (targets.as_slice(), values.exprs.as_slice())
    else {
        return Err(host.unsupported_stmt(*clear_span, "keep[1] = nil"));
    };
    if !matches!(key.as_ref(), Expr::Number { raw, kind: ast::NumberKind::Integer, .. } if raw == "1")
    {
        return Err(host.unsupported_target(*target_span, "literal integer slot 1"));
    }
    uses.binding(host, table, 0, keep)?;
    for at in [
        *clear_span,
        *target_span,
        table.span(),
        key.span(),
        *nil_span,
    ] {
        node(host, at)?;
    }
    host.add_instruction(*clear_span)?;
    Ok((
        host.compiler_call(CompilerOp::ClearRetainedFinalizerEdge, *clear_span)?,
        *clear_span,
    ))
}

/// The exact empty terminal markers that become the two sealed handoffs.
#[derive(Clone, Copy)]
struct FreshSuffixMarkers<'a> {
    handoff: Option<Span>,
    invoke: Option<Span>,
    complete: Option<Span>,
    retire: Option<Span>,
    reclaim: Option<(&'a Stmt, &'a Expr, Span)>,
}

fn plan_settled_fresh<'a>(
    host: &mut Planner<'a, 'a>,
    uses: &mut Uses<'a>,
    keep: BindingId,
    block: &'a Stmt,
    clear: &'a Stmt,
    (callee, select_span): (&'a Expr, Span),
    markers: FreshSuffixMarkers<'a>,
) -> Result<FinalizerFresh, PlanError> {
    let FreshSuffixMarkers {
        handoff: handoff_marker,
        invoke: invoke_marker,
        complete: complete_marker,
        retire: retire_marker,
        reclaim: reclaim_marker,
    } = markers;
    let Stmt::Do { span, body } = block else {
        unreachable!()
    };
    let [stmt] = body.stmts.as_slice() else {
        return Err(host.unsupported_stmt(*span, "one scoped fresh userdata"));
    };
    let (local_span, name, value) = finalizer_local(host, stmt)?;
    let Some((newproxy, [argument], call_span)) = direct_call(value) else {
        return Err(host.unsupported_stmt(local_span, "newproxy(keep[1])"));
    };
    uses.global(host, newproxy, 0, b"newproxy")?;
    retained_slot(host, uses, argument, keep)?;
    host.budget
        .add_block(host.profile.caps, body.span, host.unit)?;
    host.budget
        .add_call_site(host.profile.caps, call_span, host.unit)?;
    for at in [*span, local_span, call_span, newproxy.span()] {
        node(host, at)?;
    }
    let local = declare(host, name, 0, BindingKind::Local)?;
    host.budget
        .add_local(host.profile.caps, local_span, host.unit)?;
    host.add_instruction(local_span)?;
    let alloc = (
        host.compiler_call(CompilerOp::AllocFreshFinalizerUserdata, call_span)?,
        call_span,
    );
    let clear = plan_retained_edge_clear(host, uses, keep, clear)?;
    uses.global(host, callee, 0, b"collectgarbage")?;
    host.add_instruction(select_span)?;
    host.add_instruction(select_span)?;
    let select = (
        host.compiler_call(CompilerOp::SelectFreshFinalizer, select_span)?,
        select_span,
    );
    // The exact empty terminal marker becomes the canonical second handoff
    // call on the already-projected import; its sole argument is the fresh
    // binding slot, never a registry or original identity.
    let handoff = if let Some(span) = handoff_marker {
        host.budget
            .add_call_site(host.profile.caps, span, host.unit)?;
        host.add_instruction(span)?;
        Some((
            host.compiler_call(CompilerOp::FinishFinalizerHandoff, span)?,
            span,
        ))
    } else {
        None
    };
    // The second sealed issuance reuses the canonical rooted-finalizer import
    // and dispatches the already-rooted callable through the callable-typed
    // local, exactly like the first round.
    let invoke = if let Some(span) = invoke_marker {
        host.budget
            .add_call_site(host.profile.caps, span, host.unit)?;
        for _ in 0..2 {
            host.add_instruction(span)?;
            host.budget.add_local(host.profile.caps, span, host.unit)?;
        }
        Some((
            host.compiler_call(CompilerOp::IssueRootedFinalizer, span)?,
            span,
        ))
    } else {
        None
    };
    // The third marker seals the value-level completion of the second
    // invocation through the already-projected completion import. It reuses
    // the shared discard slot, so no local is declared here.
    let complete = if let (Some(span), Some(_)) = (complete_marker, invoke) {
        host.budget
            .add_call_site(host.profile.caps, span, host.unit)?;
        host.add_instruction(span)?;
        Some((
            host.compiler_call(CompilerOp::CompleteRootedFinalizer, span)?,
            span,
        ))
    } else {
        None
    };
    // The fourth marker retires the fresh owner root frame after the sealed
    // completion. It reuses the canonical retirement import the first round
    // already projected and the shared discard slot, so nothing new is
    // declared: one call site and one instruction.
    let retire = if let (Some(span), Some(_)) = (retire_marker, complete) {
        host.budget
            .add_call_site(host.profile.caps, span, host.unit)?;
        host.add_instruction(span)?;
        Some((
            host.compiler_call(CompilerOp::RetireRootedFinalizer, span)?,
            span,
        ))
    } else {
        None
    };
    // The fifth group clears the back edge the second round's child installed
    // and then runs one ordinary collection. The clear reuses the canonical
    // retained-edge import; the collection reuses the ordinary collection
    // import, so nothing is added to the artifact's import table.
    let reclaim = match (reclaim_marker, retire.is_some()) {
        (Some((clear_stmt, callee, span)), true) => {
            let clear = plan_retained_edge_clear(host, uses, keep, clear_stmt)?;
            uses.global(host, callee, 0, b"collectgarbage")?;
            host.add_instruction(span)?;
            let collect = (
                host.compiler_call(CompilerOp::CollectAfterFinalizerRetirement, span)?,
                span,
            );
            Some(Box::new(FreshReclaim { clear, collect }))
        }
        _ => None,
    };
    Ok(FinalizerFresh {
        local,
        alloc,
        clear,
        select,
        handoff,
        invoke,
        complete,
        retire,
        reclaim,
    })
}

fn plan_child_metatable_write(
    host: &mut Planner<'_, '_>,
    uses: &mut Uses<'_>,
    write: &Stmt,
    param: BindingId,
) -> Result<(HostCallId, Span), PlanError> {
    let refuse = || host.unsupported_stmt(stmt_span(write), "getmetatable(proxy)[1] = proxy");
    let Stmt::Assign {
        span,
        targets,
        values,
    } = write
    else {
        return Err(refuse());
    };
    let (
        [
            ast::AssignTarget::Index {
                span: index,
                table,
                key,
                nav: false,
            },
        ],
        [value],
    ) = (targets.as_slice(), values.exprs.as_slice())
    else {
        return Err(refuse());
    };
    let Some((callee, [arg], call_span)) = direct_call(table) else {
        return Err(refuse());
    };
    if !matches!(key.as_ref(), Expr::Number { raw, kind: ast::NumberKind::Integer, .. } if raw == "1")
    {
        return Err(refuse());
    }
    uses.global(host, callee, 1, b"getmetatable")?;
    uses.binding(host, arg, 1, param)?;
    uses.binding(host, value, 1, param)?;
    for at in [
        *span,
        *index,
        call_span,
        callee.span(),
        arg.span(),
        key.span(),
        value.span(),
    ] {
        node(host, at)?;
    }
    host.budget
        .add_call_site(host.profile.caps, call_span, host.unit)?;
    host.add_instruction(*span)?;
    let call = host.compiler_call(CompilerOp::GetRootedFinalizerMetatable, call_span)?;
    Ok((call, call_span))
}

fn plan_shared_table(
    host: &mut Planner<'_, '_>,
    uses: &mut Uses<'_>,
    table: &Stmt,
    attach: &Stmt,
    userdata: [BindingId; 2],
    metatable: BindingId,
) -> Result<(BindingId, BlockPlan), PlanError> {
    let (table, init) = local(host, uses, table, 0, false)?;
    let Stmt::Call { span, call } = attach else {
        unreachable!("shared table attachment is a call statement");
    };
    let (callee, [owner, mt], _) = direct_call(call)
        .ok_or_else(|| host.unsupported_stmt(*span, "sealed setmetatable(table, metatable)"))?;
    uses.global(host, callee, 0, b"setmetatable")?;
    uses.binding(host, owner, 0, table)?;
    uses.binding(host, mt, 0, metatable)?;

    // The callable seal has checked each declaration in resolver order.
    // Supply that indexed metadata for ordinary source-site validation.
    host.bindings = host
        .unit
        .resolution()
        .bindings
        .iter()
        .enumerate()
        .map(|(id, binding)| BindingPlan {
            id,
            name: String::from_utf8_lossy(&binding.name).into_owned(),
            decl_span: binding.span,
            scope_id: binding.scope_id,
            kind: if userdata.contains(&id) {
                BindingKindPlan::UserdataLocal
            } else {
                BindingKindPlan::TableLocal
            },
            visible_from: binding.visible_from,
            visible_to: binding.visible_to,
        })
        .collect();
    node(host, *span)?;
    host.add_instruction(*span)?; // The installation already owns the discard slot.
    let call = host.plan_call_expr(call, SiteOrigin::CallStatement)?;
    Ok((
        table,
        BlockPlan {
            span: Span {
                start: init.span().start,
                end: span.end,
            },
            stmts: vec![init, PlanStmt::Call { span: *span, call }],
        },
    ))
}

fn error_result(
    host: &mut Planner<'_, '_>,
    uses: &mut Uses<'_>,
    call: &Expr,
    error_span: Span,
    assert_span: Span,
) -> Result<CallableResult, PlanError> {
    let (callee, [payload, level], call_span) = direct_call(call)
        .ok_or_else(|| host.unsupported_stmt(error_span, "error(byte string, 0)"))?;
    uses.global(host, callee, 1, b"error")?;
    let Expr::String { bytes, .. } = payload else {
        return Err(host.unsupported_expr(payload.span(), "literal error byte string"));
    };
    if !matches!(level, Expr::Number { raw, kind: ast::NumberKind::Integer, .. } if raw == "0") {
        return Err(host.unsupported_expr(level.span(), "literal error level 0"));
    }
    let len = u8::try_from(bytes.len()).map_err(|_| {
        host.unsupported_expr(payload.span(), "userdata error payload exceeds 255 bytes")
    })?;
    for span in [
        error_span,
        call_span,
        callee.span(),
        payload.span(),
        level.span(),
    ] {
        node(host, span)?;
    }
    host.budget
        .add_call_site(host.profile.caps, call_span, host.unit)?;
    Ok(CallableResult::ErrBytes {
        payload: bytes.clone(),
        len,
        assert_span,
        error_span,
    })
}

fn completion(host: &mut Planner<'_, '_>, stmt: &Stmt) -> Result<Completion, PlanError> {
    let Stmt::Return { span, values } = stmt else {
        unreachable!("normal completion shape ends in return")
    };
    node(host, *span)?;
    match values.exprs.as_slice() {
        [] => Ok(Completion::Zero),
        [
            Expr::Bool {
                span: bool_span,
                value: false,
            },
            Expr::String {
                span: payload_span,
                bytes,
            },
        ] => {
            let len = u8::try_from(bytes.len()).map_err(|_| {
                host.unsupported_expr(
                    *payload_span,
                    "userdata completion payload exceeds 255 bytes",
                )
            })?;
            node(host, *bool_span)?;
            node(host, *payload_span)?;
            Ok(Completion::FalseBytes {
                payload: bytes.clone(),
                len,
            })
        }
        _ => Err(host.unsupported_stmt(*span, "zero results or false and a byte string")),
    }
}

fn node(host: &mut Planner<'_, '_>, span: Span) -> Result<(), PlanError> {
    host.add_ast(span)?;
    host.add_plan_node(span)
}

fn declare(
    host: &mut Planner<'_, '_>,
    name: &Name,
    owner: u32,
    kind: BindingKind,
) -> Result<BindingId, PlanError> {
    let id = producer::declaration_id(host.unit, name, owner, kind)?;
    if id != host.budget.bindings as usize {
        return Err(host.err(
            name.span,
            PlanErrorKind::LocalDeclarationMismatch { binding: id },
        ));
    }
    host.budget
        .add_binding(host.profile.caps, name.span, host.unit)?;
    Ok(id)
}

fn local(
    host: &mut Planner<'_, '_>,
    uses: &mut Uses<'_>,
    stmt: &Stmt,
    owner: u32,
    userdata: bool,
) -> Result<(BindingId, PlanStmt), PlanError> {
    let Stmt::Local {
        span,
        names,
        values,
    } = stmt
    else {
        return Err(host.unsupported_stmt(stmt_span(stmt), "userdata callable local declaration"));
    };
    let ([name], [value]) = (names.as_slice(), values.exprs.as_slice()) else {
        return Err(host.unsupported_stmt(*span, "one userdata callable local initializer"));
    };
    let value = if userdata {
        host.plan_local_initializer(value)?
    } else {
        host.plan_table_literal(value)?
    };
    if userdata {
        match &value {
            ExprPlan::AllocUserdataLocal { callee_span, .. }
                if host
                    .unit
                    .use_at(*callee_span)
                    .is_some_and(|site| site.binding.is_none() && site.function_id == owner) =>
            {
                uses.record(host, *callee_span)?;
            }
            _ => return Err(host.unsupported_stmt(*span, "bare userdata local initializer")),
        }
    }
    node(host, *span)?;
    host.add_instruction(*span)?;
    let binding = declare(host, &name.name, owner, BindingKind::Local)?;
    Ok((
        binding,
        PlanStmt::Local {
            span: *span,
            binding,
            value,
        },
    ))
}

fn terminal_call<'a, const N: usize>(
    host: &Planner<'_, '_>,
    stmt: &'a Stmt,
) -> Result<(&'a Expr, &'a [Expr; N], Span), PlanError> {
    let refuse = || host.unsupported_stmt(stmt_span(stmt), "one terminal direct call");
    let Stmt::Return { values, .. } = stmt else {
        return Err(refuse());
    };
    let [expr] = values.exprs.as_slice() else {
        return Err(refuse());
    };
    direct_call(expr).ok_or_else(refuse)
}

fn direct_call<const N: usize>(expr: &Expr) -> Option<(&Expr, &[Expr; N], Span)> {
    let Expr::SuffixChain { span, base, steps } = expr else {
        return None;
    };
    let [
        Suffix::Call {
            args: Args::List(args),
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    Some((base, args.exprs.as_slice().try_into().ok()?, *span))
}

fn index(
    host: &mut Planner<'_, '_>,
    uses: &mut Uses<'_>,
    expr: &Expr,
    table: BindingId,
) -> Result<f64, PlanError> {
    let refuse = || {
        host.unsupported_expr(
            expr.span(),
            "numeric literal index of the fresh child table",
        )
    };
    let Expr::SuffixChain { span, base, steps } = expr else {
        return Err(refuse());
    };
    let [
        Suffix::Index {
            key: key @ Expr::Number { .. },
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return Err(refuse());
    };
    index_operands(host, uses, *span, base, key, table)
}

fn index_operands(
    host: &mut Planner<'_, '_>,
    uses: &mut Uses<'_>,
    span: Span,
    base: &Expr,
    key: &Expr,
    table: BindingId,
) -> Result<f64, PlanError> {
    if !matches!(key, Expr::Number { .. }) {
        return Err(host.unsupported_expr(key.span(), "numeric literal userdata key"));
    }
    uses.binding(host, base, 1, table)?;
    node(host, span)?;
    node(host, base.span())?;
    match host.plan_value(key)? {
        ExprPlan::Number { value, .. } if value.is_finite() => Ok(value),
        _ => Err(host.unsupported_expr(key.span(), "finite numeric literal key")),
    }
}

struct Uses<'a> {
    unit: &'a Unit<'a>,
    spans: Vec<Span>,
}

impl Uses<'_> {
    fn is_binding(&self, expr: &Expr, owner: u32, id: BindingId) -> bool {
        matches!(expr, Expr::Name { span, .. }
            if self.unit.use_at(*span).is_some_and(|site| site.binding == Some(id) && site.function_id == owner)
                && self.unit.resolution().bindings[id].function_id == owner
                && binding_visible_at(self.unit, id, span.start) == Ok(true))
    }

    fn binding(
        &mut self,
        host: &Planner<'_, '_>,
        expr: &Expr,
        owner: u32,
        id: BindingId,
    ) -> Result<(), PlanError> {
        if !self.is_binding(expr, owner, id) {
            return Err(
                host.unsupported_expr(expr.span(), "expected a visible callable-local operand")
            );
        }
        self.record(host, expr.span())
    }

    fn global(
        &mut self,
        host: &Planner<'_, '_>,
        expr: &Expr,
        owner: u32,
        spelling: &[u8],
    ) -> Result<(), PlanError> {
        if !matches!(expr, Expr::Name { span, name } if name.bytes == spelling
            && self.unit.use_at(*span).is_some_and(|site| site.binding.is_none() && site.function_id == owner))
        {
            return Err(
                host.unsupported_expr(expr.span(), "expected the unshadowed userdata observer")
            );
        }
        self.record(host, expr.span())
    }

    fn record(&mut self, host: &Planner<'_, '_>, span: Span) -> Result<(), PlanError> {
        if self.spans.contains(&span) {
            return Err(host.unsupported_expr(span, "duplicate callable operand"));
        }
        self.spans.push(span);
        Ok(())
    }
}
