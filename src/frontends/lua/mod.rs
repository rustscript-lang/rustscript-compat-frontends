//! Production Lua integration. Discovery and lowering admit the same source
//! independently before projecting anything to Core.

#[allow(dead_code)]
mod analysis;
#[allow(dead_code)]
mod ast;
mod expr;
mod imports;
#[allow(dead_code)]
mod lexer;
#[allow(dead_code)]
mod parser;
#[allow(dead_code)]
mod resolve;
// The integration harness compiles the same owner with the legacy heap tests,
// which depend on their test crate's support modules.
#[cfg(not(test))]
mod emit;
#[cfg(not(test))]
mod plan;
#[cfg(not(test))]
#[allow(dead_code)] // The shared heap also defines APIs outside the strict profile.
pub(super) mod runtime;
mod support;
#[cfg(not(test))]
use runtime::host_owner;

#[cfg(not(test))]
const _: () = assert!(plan::S1A_ROOT_SLOTS == host_owner::ROOT_LIMIT);

#[cfg(not(test))]
pub(super) fn strict_catalog() -> Result<std::sync::Arc<vm::HostApiCatalog>, vm::VmError> {
    use std::sync::{Arc, OnceLock};
    static CATALOG: OnceLock<Arc<vm::HostApiCatalog>> = OnceLock::new();
    if let Some(catalog) = CATALOG.get() {
        return Ok(Arc::clone(catalog));
    }
    let catalog = Arc::new(host_owner::catalog()?);
    Ok(Arc::clone(CATALOG.get_or_init(|| catalog)))
}

#[cfg(not(test))]
fn strict_plan(source: &str) -> Result<plan::PlannedUnit, ParseError> {
    let catalog = strict_catalog().map_err(|error| ParseError::at_line(1, error.to_string()))?;
    plan::seal_source(source, &catalog).map_err(|error| ParseError {
        line: error.line as usize,
        message: error.to_string(),
        span: Some(vm::Span::new(
            0,
            error.span.start as usize,
            error.span.end as usize,
        )),
        code: None,
    })
}

#[cfg(not(test))]
pub(super) fn lower_strict(source: &str) -> Result<FrontendIr, ParseError> {
    let plan = strict_plan(source)?;
    emit::emit(&plan).map_err(|error| ParseError::at_line(1, error.to_string()))
}

#[cfg(not(test))]
pub(super) fn strict_module_imports(
    source: &str,
) -> Result<Vec<vm::ModuleImport>, vm::SourcePathError> {
    // Discovery is read-only, but must refuse the same whole unit as lowering
    // before Core can start any module I/O. S1a admits no source imports.
    strict_plan(source)
        .map_err(|error| vm::SourcePathError::Source(vm::SourceError::Parse(error)))?;
    Ok(Vec::new())
}

use analysis::{AdmittedUnit, AnalyzedLuaUnit};
use ast::{AssignTarget, Block, FuncBody, Name, Span};
use expr::build_lua_unpack_get_expr;
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{build_lua_return_expr, lua_return_arity};
use vm::{AssignmentKind, Expr, FrontendIr, LocalIrBuilder, LocalSlot, ParseError, Stmt};

static LUA_DIRECT_TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn fresh_lua_direct_temp(prefix: &str) -> String {
    let id = LUA_DIRECT_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("__lua_direct_{prefix}_{id}")
}

#[derive(Clone, Debug)]
struct LuaLoweredExpr {
    expr: Expr,
    unpack_arity: usize,
    callable_return_arity: Option<usize>,
}

impl LuaLoweredExpr {
    fn scalar(expr: Expr) -> Self {
        Self {
            expr,
            unpack_arity: 1,
            callable_return_arity: None,
        }
    }

    fn callable(expr: Expr, return_arity: usize) -> Self {
        Self {
            expr,
            unpack_arity: 1,
            callable_return_arity: Some(return_arity.max(1)),
        }
    }

    fn scalarized(self) -> Self {
        if self.unpack_arity <= 1 {
            return self;
        }
        Self {
            expr: build_lua_unpack_get_expr(self.expr, 0),
            unpack_arity: 1,
            callable_return_arity: None,
        }
    }
}

pub(crate) fn lower_to_ir(source: &str) -> Result<FrontendIr, ParseError> {
    let admitted = analysis::admit_production(source).map_err(imports::analysis_parse_error)?;
    DirectLowerer::new(admitted.unit()).lower(&admitted)
}

pub(crate) fn module_imports(source: &str) -> Result<Vec<vm::ModuleImport>, vm::SourcePathError> {
    imports::module_imports(source)
}

#[derive(Default)]
struct ClosureFrame {
    // Bindings declared in this frame are never captured by this frame.
    locals: BTreeSet<LocalSlot>,
    captures: HashMap<LocalSlot, LocalSlot>,
}

struct DirectLowerer<'a> {
    unit: &'a AnalyzedLuaUnit<'a>,
    builder: LocalIrBuilder,
    slots: HashMap<usize, LocalSlot>,
    global_functions: HashMap<String, LocalSlot>,
    frames: Vec<ClosureFrame>,
    callable_arities: HashMap<LocalSlot, usize>,
    implicit_externs: BTreeSet<String>,
}

impl<'a> DirectLowerer<'a> {
    fn new(unit: &'a AnalyzedLuaUnit<'a>) -> Self {
        Self {
            unit,
            builder: LocalIrBuilder::new(),
            slots: HashMap::new(),
            global_functions: HashMap::new(),
            frames: Vec::new(),
            callable_arities: HashMap::new(),
            implicit_externs: BTreeSet::new(),
        }
    }

    fn lower(mut self, admitted: &AdmittedUnit<'_>) -> Result<FrontendIr, ParseError> {
        let mut stmts = Vec::new();
        let mut skipped = admitted.statements_to_skip().iter().copied().peekable();
        for (index, stmt) in self.unit.chunk().body.stmts.iter().enumerate() {
            if skipped.peek().is_some_and(|skip| *skip as usize == index) {
                skipped.next();
                continue;
            }
            self.statement(stmt, &mut stmts)?;
        }
        debug_assert!(skipped.next().is_none());
        let mut ir = self.builder.finish(stmts);
        ir.implicit_extern_names = self.implicit_externs.into_iter().collect();
        Ok(ir)
    }

    fn line(&self, span: Span) -> u32 {
        self.unit.physical().line_of(span.start)
    }

    fn error(&self, span: Span, message: impl Into<String>) -> ParseError {
        ParseError {
            line: self.line(span) as usize,
            span: Some(vm::Span::new(0, span.start as usize, span.end as usize)),
            message: message.into(),
            code: None,
        }
    }

    fn unsupported(&self, span: Span) -> ParseError {
        self.error(
            span,
            "lua direct lowering does not yet support this construct",
        )
    }

    fn name(&self, name: &Name) -> Result<String, ParseError> {
        String::from_utf8(name.bytes.clone()).map_err(|_| self.unsupported(name.span))
    }

    fn declare(&mut self, name: &Name) -> Result<LocalSlot, ParseError> {
        let binding = self
            .unit
            .declaration_binding(name.span)
            .ok_or_else(|| self.unsupported(name.span))?;
        let label = format!("__lua_binding_{binding}_{}", self.name(name)?);
        let slot = self.builder.alloc_local_named(&label)?;
        self.slots.insert(binding, slot);
        if let Some(frame) = self.frames.last_mut() {
            frame.locals.insert(slot);
        }
        Ok(slot)
    }

    fn capture(&mut self, slot: LocalSlot) -> Result<LocalSlot, ParseError> {
        let first = self
            .frames
            .iter()
            .rposition(|frame| frame.locals.contains(&slot))
            .map_or(0, |index| index + 1);
        let mut source = slot;
        for frame in &mut self.frames[first..] {
            source = if let Some(&capture) = frame.captures.get(&source) {
                capture
            } else {
                let capture = self
                    .builder
                    .alloc_local_named(&fresh_lua_direct_temp("capture_slot"))?;
                frame.captures.insert(source, capture);
                capture
            };
        }
        Ok(source)
    }

    fn raw_local_slot(&self, name: &Name) -> Option<LocalSlot> {
        if let Some(binding) = self.unit.use_binding(name.span) {
            return self.slots.get(&binding).copied();
        }
        self.global_functions
            .get(std::str::from_utf8(&name.bytes).ok()?)
            .copied()
    }

    fn read_local(&mut self, name: &Name) -> Result<LuaLoweredExpr, ParseError> {
        let name_text = self.name(name)?;
        let source = self
            .raw_local_slot(name)
            .ok_or_else(|| self.error(name.span, format!("unknown local '{name_text}'")))?;
        Ok(LuaLoweredExpr {
            expr: Expr::Var(self.capture(source)?),
            unpack_arity: 1,
            callable_return_arity: self.callable_arities.get(&source).copied(),
        })
    }

    fn bind_value(
        &mut self,
        slot: LocalSlot,
        value: LuaLoweredExpr,
        line: u32,
        assign: bool,
    ) -> Stmt {
        match value.callable_return_arity {
            Some(arity) => {
                self.callable_arities.insert(slot, arity);
            }
            None => {
                self.callable_arities.remove(&slot);
            }
        }
        if assign {
            Stmt::Assign {
                index: slot,
                kind: AssignmentKind::Set,
                expr: value.expr,
                line,
            }
        } else {
            let_value(slot, value.expr, line)
        }
    }

    fn block(&mut self, block: &Block) -> Result<Vec<Stmt>, ParseError> {
        let mut stmts = Vec::new();
        for stmt in &block.stmts {
            self.statement(stmt, &mut stmts)?;
        }
        Ok(stmts)
    }

    fn statement(&mut self, stmt: &ast::Stmt, out: &mut Vec<Stmt>) -> Result<(), ParseError> {
        use ast::Stmt as Lua;
        let span = analysis::statement_span(stmt);
        let line = self.line(span);
        let lowered = match stmt {
            Lua::Empty { .. } => return Ok(()),
            Lua::Do { body, .. } => {
                // Resolution already encoded lexical scope in the binding IDs.
                out.extend(self.block(body)?);
                return Ok(());
            }
            Lua::Call { call, .. } => Stmt::Expr {
                expr: self.scalar(call)?,
                line,
            },

            Lua::Local { names, values, .. } => {
                let [raw] = values.exprs.as_slice() else {
                    return Err(self.unsupported(span));
                };
                let value = self.expression(raw, names.len() > 1)?;
                if let [name] = names.as_slice() {
                    let slot = self.declare(&name.name)?;
                    self.bind_value(slot, value, line, false)
                } else {
                    let unpack_arity = value.unpack_arity;
                    if unpack_arity <= 1 {
                        for (index, name) in names.iter().enumerate() {
                            let slot = self.declare(&name.name)?;
                            let item = if index == 0 {
                                value.clone()
                            } else {
                                LuaLoweredExpr::scalar(Expr::Null)
                            };
                            out.push(self.bind_value(slot, item, line, false));
                        }
                    } else {
                        let packed = self
                            .builder
                            .alloc_local_named(&fresh_lua_direct_temp("multi_ret"))?;
                        out.push(let_value(packed, value.expr, line));
                        for (index, name) in names.iter().enumerate() {
                            let slot = self.declare(&name.name)?;
                            let item = if index < unpack_arity {
                                build_lua_unpack_get_expr(Expr::Var(packed), index as i64)
                            } else {
                                Expr::Null
                            };
                            out.push(let_value(slot, item, line));
                        }
                    }
                    return Ok(());
                }
            }
            Lua::Assign {
                targets, values, ..
            } => {
                let ([AssignTarget::Name(name)], [raw]) =
                    (targets.as_slice(), values.exprs.as_slice())
                else {
                    return Err(self.unsupported(span));
                };
                let value = self.expression(raw, false)?;
                let slot = self.raw_local_slot(name).ok_or_else(|| {
                    self.error(
                        name.span,
                        format!("unknown local '{}'", String::from_utf8_lossy(&name.bytes)),
                    )
                })?;
                self.bind_value(slot, value, line, true)
            }
            Lua::LocalFunction { name, func, .. } => {
                let value = self.closure(func)?;
                let slot = self.declare(name)?;
                self.bind_value(slot, value, line, false)
            }
            Lua::Function { name, body, .. } if name.external => {
                let name = self.name(&name.segments[0])?;
                let arity = u8::try_from(body.params.len()).map_err(|_| self.unsupported(span))?;
                self.builder.declare_function(&name, Some(arity))?;
                return Ok(());
            }
            Lua::Function { name, body, .. }
                if name.method.is_none() && name.segments.len() == 1 =>
            {
                let name = &name.segments[0];
                let value = self.closure(body)?;
                let (slot, assign) = if let Some(slot) = self.raw_local_slot(name) {
                    (slot, true)
                } else {
                    let name = self.name(name)?;
                    let slot = self
                        .builder
                        .alloc_local_named(&fresh_lua_direct_temp("global_fn"))?;
                    self.global_functions.insert(name, slot);
                    (slot, false)
                };
                self.bind_value(slot, value, line, assign)
            }
            Lua::If {
                arms, else_body, ..
            } => {
                let mut branches = Vec::new();
                for arm in arms {
                    branches.push((self.scalar(&arm.cond)?, self.block(&arm.body)?));
                }
                let mut tail = match else_body {
                    Some(body) => self.block(body)?,
                    None => Vec::new(),
                };
                for (condition, then_branch) in branches.into_iter().rev() {
                    tail = vec![Stmt::IfElse {
                        condition,
                        then_branch,
                        else_branch: tail,
                        line,
                    }];
                }
                out.extend(tail);
                return Ok(());
            }
            Lua::While { cond, body, .. } => Stmt::While {
                condition: self.scalar(cond)?,
                body: self.block(body)?,
                line,
            },
            Lua::Repeat { body, until, .. } => {
                let mut body = self.block(body)?;
                let until_line = self.line(until.span());
                body.push(Stmt::IfElse {
                    condition: self.scalar(until)?,
                    then_branch: vec![Stmt::Break { line: until_line }],
                    else_branch: Vec::new(),
                    line: until_line,
                });
                Stmt::While {
                    condition: Expr::Bool(true),
                    body,
                    line,
                }
            }
            Lua::NumericFor {
                name,
                start,
                limit,
                step,
                body,
                ..
            } => {
                let start = self.scalar(start)?;
                let limit = self.scalar(limit)?;
                let step = match step {
                    Some(step) => self.scalar(step)?,
                    None => Expr::Int(1),
                };
                let slot = self.declare(name)?;
                let var = Expr::Var(slot);
                let bin = |f: fn(Box<Expr>, Box<Expr>) -> Expr, a, b| f(Box::new(a), Box::new(b));
                let positive = bin(
                    Expr::And,
                    bin(Expr::Gt, step.clone(), Expr::Int(0)),
                    Expr::Not(Box::new(bin(Expr::Gt, var.clone(), limit.clone()))),
                );
                let negative = bin(
                    Expr::And,
                    bin(Expr::Lt, step.clone(), Expr::Int(0)),
                    Expr::Not(Box::new(bin(Expr::Lt, var.clone(), limit))),
                );
                Stmt::For {
                    init: Box::new(let_value(slot, start, line)),
                    condition: bin(Expr::Or, positive, negative),
                    post: Box::new(Stmt::Assign {
                        kind: AssignmentKind::Set,
                        index: slot,
                        expr: bin(Expr::Add, var, step),
                        line,
                    }),
                    body: self.block(body)?,
                    line,
                }
            }
            Lua::Break { .. } => Stmt::Break { line },
            Lua::Continue { .. } => Stmt::Continue { line },
            // The production slice previously only lowered the loop `continue` idiom.
            Lua::Label { name, .. } if name.is("continue") => return Ok(()),
            Lua::Goto { name, .. } if name.is("continue") => Stmt::Continue { line },
            _ => return Err(self.unsupported(span)),
        };
        out.push(lowered);
        Ok(())
    }

    fn return_values(&mut self, values: &ast::ExprList) -> Result<Vec<LuaLoweredExpr>, ParseError> {
        let tail = values.exprs.len().saturating_sub(1);
        values
            .exprs
            .iter()
            .enumerate()
            .map(|(index, expr)| self.expression(expr, index == tail))
            .collect()
    }

    fn branch_returns(&mut self, block: &Block) -> Result<Vec<LuaLoweredExpr>, ParseError> {
        match block.stmts.as_slice() {
            [] => Ok(Vec::new()),
            [ast::Stmt::Return { values, .. }] => self.return_values(values),
            _ => Err(self.unsupported(block.span)),
        }
    }

    fn closure(&mut self, func: &FuncBody) -> Result<LuaLoweredExpr, ParseError> {
        if func.vararg || func.self_param {
            return Err(self.unsupported(func.span));
        }
        self.frames.push(ClosureFrame::default());
        let param_slots = func
            .params
            .iter()
            .map(|name| self.declare(name))
            .collect::<Result<_, _>>()?;
        let line = self.line(func.span);
        let result = match func.body.stmts.as_slice() {
            [
                ast::Stmt::If {
                    arms, else_body, ..
                },
            ] => {
                let mut branches = Vec::new();
                for arm in arms {
                    branches.push((self.scalar(&arm.cond)?, self.branch_returns(&arm.body)?));
                }
                let otherwise = match else_body {
                    Some(body) => self.branch_returns(body)?,
                    None => Vec::new(),
                };
                let arity = branches
                    .iter()
                    .map(|(_, values)| lua_return_arity(Some(values)))
                    .chain([lua_return_arity(Some(&otherwise))])
                    .max()
                    .unwrap_or(1);
                let mut tail =
                    build_lua_return_expr(Some(otherwise), arity, &mut self.builder, line).expr;
                for (condition, values) in branches.into_iter().rev() {
                    let branch =
                        build_lua_return_expr(Some(values), arity, &mut self.builder, line).expr;
                    tail = Expr::IfElse {
                        condition: Box::new(condition),
                        then_expr: Box::new(branch),
                        else_expr: Box::new(tail),
                    };
                }
                LuaLoweredExpr {
                    expr: tail,
                    unpack_arity: arity,
                    callable_return_arity: None,
                }
            }
            _ => {
                let values = self.branch_returns(&func.body)?;
                let arity = lua_return_arity(Some(&values));
                build_lua_return_expr(Some(values), arity, &mut self.builder, line)
            }
        };
        let mut capture_copies: Vec<_> = self
            .frames
            .pop()
            .expect("closure frame")
            .captures
            .into_iter()
            .collect();
        capture_copies.sort_by_key(|(source, _)| *source);
        Ok(LuaLoweredExpr::callable(
            Expr::Closure(vm::ClosureExpr {
                param_slots,
                capture_copies,
                body: Box::new(result.expr),
            }),
            result.unpack_arity,
        ))
    }
}

fn let_value(index: LocalSlot, expr: Expr, line: u32) -> Stmt {
    Stmt::Let {
        index,
        declared_schema: None,
        expr,
        line,
    }
}
