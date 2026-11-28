//! Plan-only emitter for the sealed weak-table spike.
//!
//! The emitter accepts exactly one type ([`PlannedUnit`]) and walks plan
//! nodes only. It never reparses, never looks up a catalog entry by source
//! spelling and never reclassifies a call target. Source bytes live only in
//! the analyzed unit used for diagnostics outside this module.

use std::collections::HashMap;

use vm::compiler::ir::{ResolvedHostCall, ResolvedHostParam};
use vm::{
    AssignmentKind, Expr, FrontendIr, HostImportSchema, HostTypeSchema, LocalIrBuilder, LocalSlot,
    Stmt, TypeSchema, ValueType,
};

use super::plan::{
    BindingId, BlockPlan, BuiltinOp, ExprPlan, HostCallId, HostCallPlan, PlanErrorKind, PlanStmt,
    PlannedImport, PlannedUnit, SiteId, SitePlan, TargetPlan,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmitError {
    NotSealed,
    PlanInvalid(PlanErrorKind),
    Builder(String),
    DuplicateImport(String),
    UnknownBinding(BindingId),
    UnknownCall(HostCallId),
    UnknownSite(SiteId),
    TargetArityMismatch {
        site: SiteId,
        expected: usize,
        actual: usize,
    },
    GlobalCalleeEmitted(String),
    BudgetMismatch {
        counter: &'static str,
        planned: u32,
        actual: u32,
    },
}

impl std::fmt::Display for EmitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "emit refusal: {self:?}")
    }
}

impl std::error::Error for EmitError {}

/// Build one real Core IR from one sealed plan.
pub fn emit(plan: &PlannedUnit) -> Result<FrontendIr, EmitError> {
    if !plan.is_sealed() {
        return Err(EmitError::NotSealed);
    }
    let imports = plan
        .project_imports()
        .map_err(|error| EmitError::PlanInvalid(error.kind))?;
    let mut emitter = Emitter::new(plan, imports)?;
    emitter.emit_block(&plan.chunk)?;
    emitter.finish()
}

struct Emitter<'a> {
    plan: &'a PlannedUnit,
    builder: LocalIrBuilder,
    imports: Vec<PlannedImport>,
    slots: HashMap<BindingId, LocalSlot>,
    ignored: Option<LocalSlot>,
    ignored_initialized: bool,
    stmts: Vec<Stmt>,
    instructions: u32,
}

impl<'a> Emitter<'a> {
    fn new(plan: &'a PlannedUnit, imports: Vec<PlannedImport>) -> Result<Self, EmitError> {
        let mut builder = LocalIrBuilder::new();
        let mut seen = HashMap::new();
        for import in &imports {
            if seen.insert(import.name.clone(), ()).is_some() {
                return Err(EmitError::DuplicateImport(import.name.clone()));
            }
            builder
                .declare_function(&import.name, Some(import.arity))
                .map_err(|error| EmitError::Builder(error.message))?;
        }
        Ok(Self {
            plan,
            builder,
            imports,
            slots: HashMap::new(),
            ignored: None,
            ignored_initialized: false,
            stmts: Vec::new(),
            instructions: 0,
        })
    }

    fn finish(mut self) -> Result<FrontendIr, EmitError> {
        let mut ir = self.builder.finish(std::mem::take(&mut self.stmts));
        for decl in &mut ir.functions {
            if let Some(import) = self.imports.iter().find(|import| import.name == decl.name) {
                decl.return_type = coarse_value_type(&import.return_type);
                decl.return_schema = None;
            }
        }
        if self.instructions != self.plan.budget.instructions {
            return Err(EmitError::BudgetMismatch {
                counter: "instructions",
                planned: self.plan.budget.instructions,
                actual: self.instructions,
            });
        }
        let locals = u32::try_from(ir.locals).unwrap_or(u32::MAX);
        if locals != self.plan.budget.locals {
            return Err(EmitError::BudgetMismatch {
                counter: "locals",
                planned: self.plan.budget.locals,
                actual: locals,
            });
        }
        Ok(ir)
    }

    fn emit_block(&mut self, block: &BlockPlan) -> Result<(), EmitError> {
        for stmt in &block.stmts {
            self.emit_stmt(stmt)?;
        }
        Ok(())
    }

    fn emit_stmt(&mut self, stmt: &PlanStmt) -> Result<(), EmitError> {
        match stmt {
            PlanStmt::Local {
                span,
                binding,
                value,
            } => {
                let expr = self.emit_expr(value)?;
                let index = self.binding_slot(*binding)?;
                self.stmts.push(Stmt::Let {
                    index,
                    declared_schema: None,
                    expr,
                    line: self.line(*span),
                });
                self.instructions = self.instructions.saturating_add(1);
            }
            PlanStmt::Assign {
                span,
                target,
                value,
                edge,
            } => {
                let call = self.plan.call(*edge)?;
                let (table, key) = match target {
                    TargetPlan::Field { table, name, .. } => {
                        (self.emit_expr(table)?, Expr::String(name.clone()))
                    }
                    TargetPlan::Index { table, key, .. } => {
                        (self.emit_expr(table)?, self.emit_expr(key)?)
                    }
                };
                let value = self.emit_expr(value)?;
                let args = vec![table, key, value];
                let expr = self.call_expr(call, args, None)?;
                self.push_ignored(expr, self.line(*span))?;
                self.instructions = self.instructions.saturating_add(1);
            }
            PlanStmt::Call { span, call } => {
                let expr = self.emit_expr(call)?;
                self.push_ignored(expr, self.line(*span))?;
                self.instructions = self.instructions.saturating_add(1);
            }
            PlanStmt::Return {
                span,
                value,
                finish,
            } => {
                let call = self.plan.call(*finish)?;
                let value = self.emit_expr(value)?;
                let expr = self.call_expr(call, vec![value], None)?;
                // The chunk's last expression is the guest result observed by
                // the Core VM stack.
                self.stmts.push(Stmt::Expr {
                    expr,
                    line: self.line(*span),
                });
                self.instructions = self.instructions.saturating_add(1);
            }
            PlanStmt::Do { block, .. } => self.emit_block(block)?,
            PlanStmt::Skipped { .. } => {}
        }
        Ok(())
    }

    fn emit_expr(&mut self, expr: &ExprPlan) -> Result<Expr, EmitError> {
        match expr {
            ExprPlan::Table { alloc, .. } => {
                let call = self.plan.call(*alloc)?;
                self.call_expr(call, Vec::new(), None)
            }
            ExprPlan::String { value, .. } => Ok(Expr::String(value.clone())),
            ExprPlan::Number { value, .. } => Ok(Expr::Float(*value)),
            ExprPlan::Bool { value, .. } => Ok(Expr::Bool(*value)),
            ExprPlan::Nil { .. } => Ok(Expr::Null),
            ExprPlan::Local { binding, .. } => Ok(Expr::Var(self.binding_slot(*binding)?)),
            ExprPlan::GlobalName { name, .. } => Err(EmitError::GlobalCalleeEmitted(name.clone())),
            ExprPlan::Call { site, .. } => self.emit_site(*site),
        }
    }

    fn emit_site(&mut self, site: SiteId) -> Result<Expr, EmitError> {
        let site = self.site(site)?.clone();
        let call = self.plan.call(site.call)?;
        let args = match site.decision {
            super::plan::SiteDecision::Admit(BuiltinOp::SetMetatable) => site
                .args
                .iter()
                .map(|arg| self.emit_expr(arg))
                .collect::<Result<Vec<_>, _>>()?,
            super::plan::SiteDecision::Admit(BuiltinOp::RawLen) => site
                .args
                .iter()
                .map(|arg| self.emit_expr(arg))
                .collect::<Result<Vec<_>, _>>()?,
            super::plan::SiteDecision::Admit(BuiltinOp::CollectGarbageCollect) => {
                // The literal mode argument is the planner's explicit
                // collection decision and is not part of the emitted call.
                // Only the exact live binding roots cross into the host.
                let roots = site
                    .roots
                    .iter()
                    .map(|binding| Ok(Expr::Var(self.binding_slot(*binding)?)))
                    .collect::<Result<Vec<_>, EmitError>>()?;
                vec![pack_array(roots)]
            }
        };
        self.call_expr(call, args, Some(site.id))
    }

    fn call_expr(
        &mut self,
        call: &HostCallPlan,
        args: Vec<Expr>,
        site: Option<SiteId>,
    ) -> Result<Expr, EmitError> {
        let expected = call.target.schema.params.len();
        if args.len() != expected {
            return Err(EmitError::TargetArityMismatch {
                site: site.unwrap_or(call.id),
                expected,
                actual: args.len(),
            });
        }
        let index = self
            .builder
            .function_index(&call.target.name)
            .ok_or(EmitError::UnknownCall(call.id))?;
        let resolution = resolution_from_schema(&call.target.schema);
        Ok(Expr::Call(
            index,
            Vec::new(),
            args,
            Some(Box::new(resolution)),
            None,
        ))
    }

    fn binding_slot(&mut self, binding: BindingId) -> Result<LocalSlot, EmitError> {
        if let Some(slot) = self.slots.get(&binding) {
            return Ok(*slot);
        }
        let name = format!("$lua.binding.{binding}");
        let slot = self
            .builder
            .alloc_local_named(&name)
            .map_err(|error| EmitError::Builder(error.message))?;
        self.slots.insert(binding, slot);
        Ok(slot)
    }

    fn ignored_slot(&mut self) -> Result<LocalSlot, EmitError> {
        if let Some(slot) = self.ignored {
            return Ok(slot);
        }
        let slot = self
            .builder
            .alloc_local_named("$lua.ignored")
            .map_err(|error| EmitError::Builder(error.message))?;
        self.ignored = Some(slot);
        Ok(slot)
    }

    /// The first discarded value declares the slot; later ones assign it. Core
    /// definite-assignment rejects an assignment to a never-`let` local.
    fn push_ignored(&mut self, expr: Expr, line: u32) -> Result<(), EmitError> {
        let index = self.ignored_slot()?;
        if self.ignored_initialized {
            self.stmts.push(Stmt::Assign {
                kind: AssignmentKind::Set,
                index,
                expr,
                line,
            });
        } else {
            self.ignored_initialized = true;
            self.stmts.push(Stmt::Let {
                index,
                declared_schema: None,
                expr,
                line,
            });
        }
        Ok(())
    }

    fn site(&self, site: SiteId) -> Result<&SitePlan, EmitError> {
        self.plan
            .sites
            .get(site as usize)
            .filter(|candidate| candidate.id == site)
            .ok_or(EmitError::UnknownSite(site))
    }

    fn line(&self, span: super::ast::Span) -> u32 {
        // Plan nodes carry exact spans; the physical line is only diagnostic
        // text here and never a classification input.
        self.plan
            .calls
            .iter()
            .find(|call| call.span == span)
            .map(|call| call.line)
            .unwrap_or(1)
    }
}

impl PlannedUnit {
    fn call(&self, call: HostCallId) -> Result<&HostCallPlan, EmitError> {
        self.calls
            .get(call as usize)
            .filter(|candidate| candidate.id == call)
            .ok_or(EmitError::UnknownCall(call))
    }
}

fn resolution_from_schema(schema: &HostImportSchema) -> ResolvedHostCall {
    ResolvedHostCall {
        name: schema.name.clone(),
        params: schema
            .params
            .iter()
            .map(|param| ResolvedHostParam {
                name: param.name.clone(),
                schema: type_schema(&param.schema),
            })
            .collect(),
        return_type: type_schema(&schema.return_type),
        passing: schema.params.iter().map(|param| param.passing).collect(),
        fingerprint: schema.fingerprint,
        host_params: schema
            .params
            .iter()
            .map(|param| param.schema.clone())
            .collect(),
        host_return_type: schema.return_type.clone(),
    }
}

fn type_schema(schema: &HostTypeSchema) -> TypeSchema {
    match schema {
        HostTypeSchema::Unknown => TypeSchema::Unknown,
        HostTypeSchema::Null => TypeSchema::Null,
        HostTypeSchema::Int => TypeSchema::Int,
        HostTypeSchema::Float => TypeSchema::Float,
        HostTypeSchema::Number => TypeSchema::Number,
        HostTypeSchema::Bool => TypeSchema::Bool,
        HostTypeSchema::String => TypeSchema::String,
        HostTypeSchema::Bytes => TypeSchema::Bytes,
        HostTypeSchema::Resource(key) => TypeSchema::Resource(key.clone()),
        HostTypeSchema::Array(inner) => TypeSchema::Array(Box::new(type_schema(inner))),
        HostTypeSchema::Optional(inner) => TypeSchema::Optional(Box::new(type_schema(inner))),
        HostTypeSchema::Map(inner) => TypeSchema::Map(Box::new(type_schema(inner))),
        HostTypeSchema::Callable { params, result } => TypeSchema::Callable {
            params: params.iter().map(type_schema).collect(),
            result: Box::new(type_schema(result)),
        },
        HostTypeSchema::Named { name, .. } => TypeSchema::Named(name.clone(), Vec::new()),
    }
}

fn coarse_value_type(schema: &HostTypeSchema) -> ValueType {
    match schema {
        HostTypeSchema::Null => ValueType::Null,
        HostTypeSchema::Int => ValueType::Int,
        HostTypeSchema::Float | HostTypeSchema::Number => ValueType::Float,
        HostTypeSchema::Bool => ValueType::Bool,
        HostTypeSchema::String => ValueType::String,
        HostTypeSchema::Bytes => ValueType::Bytes,
        HostTypeSchema::Array(_) => ValueType::Array,
        HostTypeSchema::Map(_) | HostTypeSchema::Named { .. } => ValueType::Map,
        _ => ValueType::Unknown,
    }
}

/// A pure-expression array construction. Core builtins are not host imports.
fn pack_array(values: Vec<Expr>) -> Expr {
    let new_array = vm::BuiltinFunction::ArrayNew.call_index();
    let push = vm::BuiltinFunction::ArrayPush.call_index();
    values.into_iter().fold(
        Expr::Call(new_array, Vec::new(), Vec::new(), None, None),
        |array, value| Expr::Call(push, Vec::new(), vec![array, value], None, None),
    )
}
