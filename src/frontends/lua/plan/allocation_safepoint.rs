//! Source seal for the first production allocation safepoint.
//!
//! The admitted source is an otherwise ordinary straight-line chunk whose
//! penultimate statement is exactly one table local initialised from a
//! single-element numeric list constructor with one finite unsuffixed decimal
//! token, and whose last statement is the top-level terminal return of one
//! finite unsuffixed decimal token. The prefix keeps the ordinary rules,
//! including existing `do` lifetime boundaries; no branch, loop, function or
//! special-profile form is introduced.
//!
//! The seal recognises this by AST and resolver binding identity. The compiler
//! then independently proves the allocation's exact live root packet, the
//! immediate numeric write to index 1, and the non-collecting suffix. The one
//! selected constructor is planned through the private
//! `lua_internal::new_table_at_safepoint` operation; every other constructor
//! and every nonselected shape keeps the unchanged zero-argument `NewTable`
//! path, diagnostics and imports.

use super::*;
use ast::{Expr, Field, Span, Stmt};

/// The sealed form of one penultimate single-element numeric constructor.
#[derive(Debug)]
pub(crate) struct AllocationSafepoint {
    /// Resolver binding declared by the penultimate local statement.
    pub binding: BindingId,
    /// Span of the declared lexical name.
    pub name_span: Span,
    /// Span of the whole local statement.
    pub local_span: Span,
    /// Span of the single-element table constructor.
    pub table_span: Span,
    /// Span of the one field wrapper (the literal carries its own node).
    pub field_span: Span,
    /// The finite decimal element value. The implicit key is `1.0`.
    pub value: f64,
    /// The private constructor call.
    pub alloc: HostCallId,
    /// The immediate numeric `SetEdge` to index `1.0`.
    pub edge: HostCallId,
    /// Exact visible caller table bindings at the constructor.
    pub roots: Vec<BindingId>,
    /// Span of the whole terminal return statement.
    pub return_span: Span,
    /// The finite decimal value the chunk returns.
    pub return_value: f64,
    pub return_value_span: Span,
    /// The terminal scalar return call.
    pub finish: HostCallId,
}

/// A re-derived reading of the sealed tail, used by both build and validate.
struct TailShape {
    binding: BindingId,
    name_span: Span,
    local_span: Span,
    table_span: Span,
    field_span: Span,
    value: f64,
    return_span: Span,
    return_value: f64,
    return_value_span: Span,
}

/// Route selector. It is deliberately structural: exactly two trailing
/// statements, one fresh non-const local whose single value is a one-element
/// finite-decimal numeric list, and one terminal finite-decimal return.
pub(super) fn has_shape(unit: &Unit<'_>) -> bool {
    shape_parts(unit).is_ok()
}

pub(super) fn seal<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
) -> Result<PlannedUnit, PlanError> {
    let (draft, callable, full_chunk) = build(unit, catalog)?;
    validate(
        unit,
        catalog,
        allocation_safepoint_profile(),
        draft,
        callable,
        &full_chunk,
    )
}

/// Routing entry for the production selector.
///
/// A source the seal cannot own is not an error: it returns `None` so
/// [`super::seal_source`] continues to the completely original strict plan,
/// with that path's own diagnostics and imports. A qualified source still
/// returns the sealed unit, and every positive acceptance is pinned by the
/// exact tests. Only a sealed source reaches the runtime root policy.
pub(super) fn try_seal<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
) -> Result<Option<PlannedUnit>, PlanError> {
    match seal(unit, catalog) {
        Ok(planned) => Ok(Some(planned)),
        Err(error) => {
            debug_assert!(
                matches!(error.phase, Phase::Plan | Phase::Validate),
                "the seal never emits an Analyze error"
            );
            Ok(None)
        }
    }
}

fn build<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
) -> Result<(PlanDraft<'u>, AllocationSafepoint, BlockPlan), PlanError> {
    let profile = allocation_safepoint_profile();
    let shape = shape_parts(unit).map_err(|mut error| {
        error.phase = Phase::Plan;
        error
    })?;
    let prefix = &unit.chunk().body.stmts[..unit.chunk().body.stmts.len() - 2];
    validate_prefix_shape(unit, prefix, Phase::Plan)?;

    let mut draft = build_draft_with(unit, catalog, profile, Some(shape.table_span))?;

    // Identify the three records this seal owns. They are the only calls with
    // these origins in a draft whose tail constructor was planned through the
    // private operation, and each must sit at the re-derived span.
    let alloc = unique_call(&draft, HostOrigin::SafepointNewTable, shape.table_span)?;
    let edge = unique_call(
        &draft,
        HostOrigin::Compiler(CompilerOp::SetEdge),
        shape.field_span,
    )?;
    let finish = unique_call(
        &draft,
        HostOrigin::Compiler(CompilerOp::ReturnScalar),
        shape.return_span,
    )?;

    let roots = live_table_roots(unit, &draft.bindings, shape.table_span.start)?;
    // The issued result is this call's own extra root entry in the same batch.
    // A source whose packet plus that reserved result cannot fit even the
    // smallest empty frame has no qualification to seal; it keeps the
    // completely original path, and only sealed sources meet the runtime
    // 15-plus-one/16-plus-one policy.
    let root_limit = profile.caps.collection_roots.min(S1A_ROOT_SLOTS);
    let root_count = u32::try_from(roots.len()).unwrap_or(u32::MAX);
    if root_count.saturating_add(1) > root_limit {
        return Err(cap_error(
            unit,
            "collection_roots",
            root_count.saturating_add(1),
            root_limit,
            shape.table_span,
        ));
    }

    // The emitter owns one extra packed-array temporary for the root packet.
    // It is a compiler slot, not a guest local, so it is charged here rather
    // than by any source statement.
    draft.budget.instructions = draft.budget.instructions.saturating_add(1);
    draft.budget.locals = draft.budget.locals.saturating_add(1);

    let callable = AllocationSafepoint {
        binding: shape.binding,
        name_span: shape.name_span,
        local_span: shape.local_span,
        table_span: shape.table_span,
        field_span: shape.field_span,
        value: shape.value,
        alloc,
        edge,
        roots,
        return_span: shape.return_span,
        return_value: shape.return_value,
        return_value_span: shape.return_value_span,
        finish,
    };

    // The binding walk needs the complete chunk because the penultimate local
    // is a real plan declaration; every block-shape, mark and import walk
    // below sees only the prefix.
    let mut draft = draft;
    let full_chunk = draft.chunk.clone();
    let tail = draft.chunk.stmts.len().saturating_sub(2);
    draft.chunk.stmts.truncate(tail);
    Ok((draft, callable, full_chunk))
}

fn validate(
    unit: &Unit<'_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    draft: PlanDraft<'_>,
    callable: AllocationSafepoint,
    full_chunk: &BlockPlan,
) -> Result<PlannedUnit, PlanError> {
    // The seal's own proof runs on the draft before the shared consumer takes
    // it. Re-derive the tail from the immutable unit and compare every
    // identity the emitter will consume.
    let shape = shape_parts(unit).map_err(|mut error| {
        error.phase = Phase::Validate;
        error
    })?;
    if shape.binding != callable.binding
        || shape.name_span != callable.name_span
        || shape.local_span != callable.local_span
        || shape.table_span != callable.table_span
        || shape.field_span != callable.field_span
        || shape.return_span != callable.return_span
        || shape.return_value_span != callable.return_value_span
    {
        return Err(error(
            unit,
            Phase::Validate,
            shape.local_span,
            PlanErrorKind::ShapeMismatch {
                ast_shape: "the sealed penultimate constructor and terminal return".into(),
                plan_shape: format!(
                    "local {:?} table {:?} field {:?} return {:?}",
                    shape.local_span, shape.table_span, shape.field_span, shape.return_span
                ),
            },
        ));
    }
    if shape.value.to_bits() != callable.value.to_bits() {
        return Err(error(
            unit,
            Phase::Validate,
            shape.field_span,
            PlanErrorKind::ShapeMismatch {
                ast_shape: "finite decimal element literal".into(),
                plan_shape: format!(
                    "planned payload {:?} bits {:#x}",
                    callable.value,
                    callable.value.to_bits()
                ),
            },
        ));
    }
    if shape.return_value.to_bits() != callable.return_value.to_bits() {
        return Err(error(
            unit,
            Phase::Validate,
            shape.return_value_span,
            PlanErrorKind::ShapeMismatch {
                ast_shape: "finite decimal number literal return value".into(),
                plan_shape: format!(
                    "planned payload {:?} bits {:#x}",
                    callable.return_value,
                    callable.return_value.to_bits()
                ),
            },
        ));
    }

    // The declared local must be a fresh non-const table binding whose
    // resolver declaration is exactly this name span.
    let resolved = unit
        .resolution()
        .bindings
        .get(callable.binding)
        .filter(|resolved| {
            resolved.span == callable.name_span
                && resolved.function_id == 0
                && resolved.kind == resolve::BindingKind::Local
                && !resolved.const_binding
        })
        .ok_or_else(|| {
            error(
                unit,
                Phase::Validate,
                callable.local_span,
                PlanErrorKind::ForeignBinding {
                    binding: callable.binding,
                },
            )
        })?;
    if resolved.visible_from > callable.return_span.start
        || callable.return_span.end > resolved.visible_to
    {
        return Err(error(
            unit,
            Phase::Validate,
            callable.name_span,
            PlanErrorKind::ForeignBinding {
                binding: callable.binding,
            },
        ));
    }
    let planned = draft.bindings.get(callable.binding).ok_or_else(|| {
        error(
            unit,
            Phase::Validate,
            callable.name_span,
            PlanErrorKind::ForeignBinding {
                binding: callable.binding,
            },
        )
    })?;
    if planned.kind != BindingKindPlan::TableLocal || planned.decl_span != callable.name_span {
        return Err(error(
            unit,
            Phase::Validate,
            callable.name_span,
            PlanErrorKind::ShapeMismatch {
                ast_shape: "fresh table local".into(),
                plan_shape: format!("{:?}", planned.kind),
            },
        ));
    }
    // The penultimate local is the next resolver declaration after the
    // prefix, so a same-width substitution of an earlier, expired lexical
    // binding fails here even when every span and payload matches.
    if callable.binding.checked_add(1) != Some(draft.bindings.len()) {
        return Err(error(
            unit,
            Phase::Validate,
            callable.name_span,
            PlanErrorKind::ForeignBinding {
                binding: callable.binding,
            },
        ));
    }

    // Exact live root packet: the visible caller table bindings at the
    // constructor, with no userdata handle in scope and no expired `do`
    // local. Re-derive it here so a forged packet cannot reach emission.
    let live = live_table_roots(unit, &draft.bindings, callable.table_span.start).map_err(
        |mut error| {
            error.phase = Phase::Validate;
            error
        },
    )?;
    if live != callable.roots {
        let kind = callable
            .roots
            .iter()
            .find(|root| !live.contains(root))
            .map_or(
                PlanErrorKind::WrongRoots {
                    site: callable.alloc,
                },
                |binding| PlanErrorKind::RootNotLive {
                    site: callable.alloc,
                    binding: *binding,
                },
            );
        return Err(error(unit, Phase::Validate, callable.table_span, kind));
    }

    // The immediate write and the terminal return are the suffix. No source
    // call site, and therefore no collection or other host-bearing observation,
    // may sit anywhere in that suffix window, and the return must be the
    // chunk's last statement.
    for site in &draft.sites {
        if site.span.start >= callable.table_span.start && site.span.end <= callable.return_span.end
        {
            return Err(error(
                unit,
                Phase::Validate,
                site.span,
                PlanErrorKind::UnsupportedCall {
                    shape: "collecting call inside the allocation safepoint suffix",
                },
            ));
        }
    }
    if unit.chunk().body.stmts.last().map(stmt_span) != Some(callable.return_span) {
        return Err(error(
            unit,
            Phase::Validate,
            callable.return_span,
            PlanErrorKind::UnsupportedStatement {
                shape: "terminal decimal return",
            },
        ));
    }

    // Shared validation. The draft chunk is the prefix only, so the generic
    // block walk can never read the private call record as an ordinary
    // constructor; the seal's own call pass below marks the three suffix
    // calls with their declared origins, in plan order.
    validate_ignored_slot_declaration(unit, &draft.chunk, Phase::Validate)?;
    validate_numeric_for_structure(&draft, Phase::Validate)?;
    super::validate_bindings_in(unit, &draft, BindingCoverage::WholeChunk, full_chunk)?;
    validate_site_references(unit, &draft, &[])?;
    let callable_plan = CallablePlan::AllocationSafepoint(callable);
    validate_sites_and_calls(unit, catalog, profile, &draft, Some(&callable_plan))?;

    let mut ast_shape = Vec::new();
    let stmts = &unit.chunk().body.stmts;
    let prefix = ast::Block {
        span: unit.chunk().body.span,
        stmts: stmts[..stmts.len().saturating_sub(2)].to_vec(),
    };
    ast_block_shape(&prefix, &mut ast_shape);
    let mut plan_shape = Vec::new();
    plan_block_shape(&draft.chunk, &draft, &mut plan_shape)?;
    validate_shape(unit, &ast_shape, &plan_shape)?;
    // The instruction counter is not recounted here: the seal charges one
    // compiler-owned packed-array temporary that no source statement owns.
    check_caps(unit, &draft)?;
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
        callable: Some(callable_plan),
        _seal: Seal,
    })
}

impl AllocationSafepoint {
    /// Re-derive the tail binding and the three call records, then mark the
    /// constructor, its immediate numeric write and the terminal return in
    /// plan order.
    pub(super) fn validate_calls(
        &self,
        unit: &Unit<'_>,
        draft: &PlanDraft<'_>,
        next: &mut usize,
        _profile: &Profile,
    ) -> Result<(), PlanError> {
        let shape = shape_parts(unit).map_err(|mut error| {
            error.phase = Phase::Validate;
            error
        })?;
        if shape.binding != self.binding
            || shape.name_span != self.name_span
            || shape.local_span != self.local_span
            || shape.table_span != self.table_span
            || shape.field_span != self.field_span
            || shape.return_span != self.return_span
            || shape.return_value_span != self.return_value_span
            || shape.value.to_bits() != self.value.to_bits()
            || shape.return_value.to_bits() != self.return_value.to_bits()
        {
            return Err(error(
                unit,
                Phase::Validate,
                shape.local_span,
                PlanErrorKind::ShapeMismatch {
                    ast_shape: "the sealed penultimate constructor and terminal return".into(),
                    plan_shape: "a mutated allocation safepoint payload".into(),
                },
            ));
        }

        // Independent re-read of the declared binding: the penultimate local
        // is the next resolver declaration after the prefix, a fresh non-const
        // table local, and the draft agrees on the same span and kind. A
        // same-width substitution of an expired lexical binding fails here.
        let resolved = unit
            .resolution()
            .bindings
            .get(self.binding)
            .filter(|resolved| {
                resolved.span == self.name_span
                    && resolved.function_id == 0
                    && resolved.kind == resolve::BindingKind::Local
                    && !resolved.const_binding
            })
            .ok_or_else(|| {
                error(
                    unit,
                    Phase::Validate,
                    self.name_span,
                    PlanErrorKind::ForeignBinding {
                        binding: self.binding,
                    },
                )
            })?;
        if resolved.visible_from > self.return_span.start
            || self.return_span.end > resolved.visible_to
        {
            return Err(error(
                unit,
                Phase::Validate,
                self.name_span,
                PlanErrorKind::ForeignBinding {
                    binding: self.binding,
                },
            ));
        }
        if self.binding.checked_add(1) != Some(draft.bindings.len()) {
            return Err(error(
                unit,
                Phase::Validate,
                self.name_span,
                PlanErrorKind::ForeignBinding {
                    binding: self.binding,
                },
            ));
        }
        let _planned = draft
            .bindings
            .get(self.binding)
            .filter(|planned| {
                planned.kind == BindingKindPlan::TableLocal && planned.decl_span == self.name_span
            })
            .ok_or_else(|| {
                error(
                    unit,
                    Phase::Validate,
                    self.name_span,
                    PlanErrorKind::ForeignBinding {
                        binding: self.binding,
                    },
                )
            })?;

        // Independent re-read of the exact root packet at the constructor.
        let live = live_table_roots(unit, &draft.bindings, self.table_span.start).map_err(
            |mut error| {
                error.phase = Phase::Validate;
                error
            },
        )?;
        if live != self.roots {
            let kind = self.roots.iter().find(|root| !live.contains(root)).map_or(
                PlanErrorKind::WrongRoots { site: self.alloc },
                |binding| PlanErrorKind::RootNotLive {
                    site: self.alloc,
                    binding: *binding,
                },
            );
            return Err(error(unit, Phase::Validate, self.table_span, kind));
        }
        let limit = draft.caps.collection_roots.min(S1A_ROOT_SLOTS);
        let count = u32::try_from(self.roots.len()).unwrap_or(u32::MAX);
        if count.saturating_add(1) > limit {
            return Err(cap_error(
                unit,
                "collection_roots",
                count.saturating_add(1),
                limit,
                self.table_span,
            ));
        }
        // Independent re-read of the tail: `shape_parts` admits exactly the
        // penultimate local and the terminal decimal return, so no source call
        // or other host-bearing statement can sit in the suffix, and the
        // return is the chunk's last statement.
        if unit.chunk().body.stmts.last().map(stmt_span) != Some(self.return_span) {
            return Err(error(
                unit,
                Phase::Validate,
                self.return_span,
                PlanErrorKind::UnsupportedStatement {
                    shape: "terminal decimal return",
                },
            ));
        }
        mark_call(
            unit,
            draft,
            next,
            self.alloc,
            HostOrigin::SafepointNewTable,
            self.table_span,
        )?;
        mark_call(
            unit,
            draft,
            next,
            self.edge,
            HostOrigin::Compiler(CompilerOp::SetEdge),
            self.field_span,
        )?;
        mark_call(
            unit,
            draft,
            next,
            self.finish,
            HostOrigin::Compiler(CompilerOp::ReturnScalar),
            self.return_span,
        )
    }
}

fn unique_call(
    draft: &PlanDraft<'_>,
    origin: HostOrigin,
    span: Span,
) -> Result<HostCallId, PlanError> {
    let mut found = None;
    for call in &draft.calls {
        if call.origin == origin && call.span == span {
            if found.is_some() {
                return Err(error(
                    draft.unit,
                    Phase::Plan,
                    span,
                    PlanErrorKind::CallOwnerMismatch { call: call.id },
                ));
            }
            found = Some(call.id);
        }
    }
    found.ok_or_else(|| {
        error(
            draft.unit,
            Phase::Plan,
            span,
            PlanErrorKind::CallOwnerMismatch { call: u32::MAX },
        )
    })
}

fn shape_parts(unit: &Unit<'_>) -> Result<TailShape, PlanError> {
    let stmts = &unit.chunk().body.stmts;
    let Some((return_stmt, prefix)) = stmts.split_last() else {
        return Err(unsupported(
            unit,
            Phase::Plan,
            unit.chunk().body.span,
            "allocating penultimate constructor and terminal return",
        ));
    };
    let Some((local_stmt, _)) = prefix.split_last() else {
        return Err(unsupported(
            unit,
            Phase::Plan,
            unit.chunk().body.span,
            "allocating penultimate constructor and terminal return",
        ));
    };

    let Stmt::Local {
        span: local_span,
        names,
        values,
    } = local_stmt
    else {
        return Err(unsupported(
            unit,
            Phase::Plan,
            stmt_span(local_stmt),
            "penultimate one-local table constructor",
        ));
    };
    let [name] = names.as_slice() else {
        return Err(unsupported(
            unit,
            Phase::Plan,
            *local_span,
            "penultimate one-local table constructor",
        ));
    };
    if name.const_binding {
        return Err(unsupported(
            unit,
            Phase::Plan,
            name.name.span,
            "const local",
        ));
    }
    let [initializer] = values.exprs.as_slice() else {
        return Err(unsupported(
            unit,
            Phase::Plan,
            *local_span,
            "penultimate one-local table constructor",
        ));
    };
    let Expr::Table {
        span: table_span,
        fields,
    } = initializer
    else {
        return Err(unsupported(
            unit,
            Phase::Plan,
            initializer.span(),
            "single-element numeric table constructor",
        ));
    };
    let [
        Field::Item {
            span: field_span,
            value: literal,
        },
    ] = fields.as_slice()
    else {
        return Err(unsupported(
            unit,
            Phase::Plan,
            *table_span,
            "single-element numeric table constructor",
        ));
    };
    let (value, _literal_span) = finite_decimal(unit, literal)?;

    let Stmt::Return {
        span: return_span,
        values: returned,
    } = return_stmt
    else {
        return Err(unsupported(
            unit,
            Phase::Plan,
            stmt_span(return_stmt),
            "terminal decimal return",
        ));
    };
    let [
        Expr::Number {
            span: return_value_span,
            ..
        },
    ] = returned.exprs.as_slice()
    else {
        return Err(unsupported(
            unit,
            Phase::Plan,
            *return_span,
            "one terminal decimal return",
        ));
    };
    let (return_value, _) = finite_decimal(unit, &returned.exprs[0])?;

    let binding = unit
        .resolution()
        .bindings
        .iter()
        .position(|resolved| {
            resolved.span == name.name.span
                && resolved.name == name.name.bytes
                && resolved.function_id == 0
                && resolved.kind == resolve::BindingKind::Local
                && !resolved.const_binding
        })
        .ok_or_else(|| {
            error(
                unit,
                Phase::Plan,
                name.name.span,
                PlanErrorKind::ForeignBinding {
                    binding: usize::MAX,
                },
            )
        })?;

    Ok(TailShape {
        binding,
        name_span: name.name.span,
        local_span: *local_span,
        table_span: *table_span,
        field_span: *field_span,
        value,
        return_span: *return_span,
        return_value,
        return_value_span: *return_value_span,
    })
}

fn finite_decimal(unit: &Unit<'_>, expr: &Expr) -> Result<(f64, Span), PlanError> {
    let Expr::Number { span, raw, kind } = expr else {
        return Err(unsupported(
            unit,
            Phase::Plan,
            expr.span(),
            "finite decimal number literal",
        ));
    };
    if !matches!(kind, ast::NumberKind::Integer | ast::NumberKind::Float) {
        return Err(unsupported(
            unit,
            Phase::Plan,
            *span,
            "non-decimal number literal",
        ));
    }
    let value = raw
        .parse::<f64>()
        .map_err(|_| unsupported(unit, Phase::Plan, *span, "unparseable number literal"))?;
    if !value.is_finite() {
        return Err(unsupported(
            unit,
            Phase::Plan,
            *span,
            "non-finite number literal",
        ));
    }
    Ok((value, *span))
}

/// The straight-line prefix keeps the zero-argument collect rule: `do`
/// lifetime boundaries are admitted and every branch, loop or function form
/// is refused at its own span. A conditional would own its own emit buffer,
/// so the straight-line constructor call could not be proved to follow it.
fn validate_prefix_shape(unit: &Unit<'_>, stmts: &[Stmt], phase: Phase) -> Result<(), PlanError> {
    for stmt in stmts {
        match stmt {
            Stmt::Do { body, .. } => validate_prefix_shape(unit, &body.stmts, phase)?,
            Stmt::If { span, .. } => {
                return Err(unsupported(
                    unit,
                    phase,
                    *span,
                    "if in allocation safepoint prefix",
                ));
            }
            Stmt::While { span, .. } => {
                return Err(unsupported(
                    unit,
                    phase,
                    *span,
                    "while in allocation safepoint prefix",
                ));
            }
            Stmt::Repeat { span, .. } => {
                return Err(unsupported(
                    unit,
                    phase,
                    *span,
                    "repeat in allocation safepoint prefix",
                ));
            }
            Stmt::NumericFor { span, .. } => {
                return Err(unsupported(
                    unit,
                    phase,
                    *span,
                    "numeric for in allocation safepoint prefix",
                ));
            }
            Stmt::GenericFor { span, .. } => {
                return Err(unsupported(
                    unit,
                    phase,
                    *span,
                    "generic for in allocation safepoint prefix",
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

fn live_table_roots(
    unit: &Unit<'_>,
    bindings: &[BindingPlan],
    at: u32,
) -> Result<Vec<BindingId>, PlanError> {
    let visible = visible_binding_ids(unit, bindings, at)?;
    if let Some(&handle) = visible
        .iter()
        .find(|&&id| bindings[id].kind == BindingKindPlan::UserdataLocal)
    {
        return Err(error(
            unit,
            Phase::Plan,
            bindings[handle].decl_span,
            PlanErrorKind::UnsupportedCall {
                shape: "the allocation safepoint requires userdata locals to be out of scope",
            },
        ));
    }
    Ok(visible
        .into_iter()
        .filter(|&id| bindings[id].kind.is_table())
        .collect())
}

fn unsupported(unit: &Unit<'_>, phase: Phase, span: Span, shape: &'static str) -> PlanError {
    error(
        unit,
        phase,
        span,
        PlanErrorKind::UnsupportedStatement { shape },
    )
}

/// Test-only draft mutation: keep the shape, ledger and every call record,
/// but replace the penultimate local binding with an earlier, expired lexical
/// binding of the same one-slot width. The seal must refuse at Validate and
/// never hand an inconsistent package to emission.
#[cfg(test)]
pub(crate) fn seal_with_stale_binding<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
) -> Result<PlannedUnit, PlanError> {
    let (draft, mut callable, full_chunk) = build(unit, catalog)?;
    let stale = unit
        .resolution()
        .bindings
        .iter()
        .position(|resolved| {
            resolved.function_id == 0
                && resolved.kind == resolve::BindingKind::Local
                && !resolved.const_binding
                && resolved.visible_to <= callable.table_span.start
        })
        .expect("the fixture has an expired lexical binding");
    assert_ne!(stale, callable.binding, "the stale binding must differ");
    callable.binding = stale;
    validate(
        unit,
        catalog,
        allocation_safepoint_profile(),
        draft,
        callable,
        &full_chunk,
    )
}
