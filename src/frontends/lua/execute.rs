//! Production expression and control lowering.
//!
//! One recursive walk over the resolved AST. Source text is never matched,
//! and a failure here is not retried through the sealed expression path.

use super::analysis::{self, AnalysisError, AnalyzedLuaUnit};
use super::ast::{self, AssignTarget, BinOp, Block, Chunk, Expr, Span, Stmt, UnOp};
use super::resolve::{self, Resolution};
use super::runtime::host_owner::{self, table_runtime, value_carrier};
use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;
use vm::compiler::HostCallResolver;
use vm::{
    AssignmentKind, Expr as CoreExpr, FrontendIr, HostApiCatalog, LocalIrBuilder, LocalSlot,
    ParseError, Stmt as CoreStmt, TypeSchema,
};

/// Shared static check for imports and lowering. A parse or resolver failure
/// is returned as-is and is not retried through another planner.
pub(super) fn admit(source: &str) -> Result<(), ParseError> {
    let unit = analysis::analyze(source).map_err(analysis_error)?;
    admit_unit(source, &unit)
}

fn admit_unit(source: &str, unit: &AnalyzedLuaUnit) -> Result<(), ParseError> {
    let resolution = unit.resolution();
    if let Some(error) = resolution.errors.first() {
        return Err(fail(
            source,
            resolve_error_span(error),
            format!("resolver rejected this chunk: {error:?}"),
        ));
    }
    if let Some(limit) = resolution.limits.first() {
        return Err(fail(
            source,
            limit.span,
            format!(
                "Lua lexical limit exceeded ({} > {})",
                limit.count, limit.limit
            ),
        ));
    }
    Ok(())
}

pub(super) fn lower_production(source: &str) -> Result<FrontendIr, ParseError> {
    let unit = analysis::analyze(source).map_err(analysis_error)?;
    admit_unit(source, &unit)?;
    let catalog =
        host_owner::value_catalog().map_err(|error| ParseError::at_line(1, error.to_string()))?;
    let table_catalog =
        host_owner::table_catalog().map_err(|error| ParseError::at_line(1, error.to_string()))?;
    let mut lower = Lowerer::new(source, unit.resolution(), catalog, table_catalog)?;
    lower.finish(unit.chunk())
}

struct Lowerer<'a> {
    source: &'a str,
    resolution: &'a Resolution,
    builder: LocalIrBuilder,
    catalog: Arc<HostApiCatalog>,
    table_catalog: Arc<HostApiCatalog>,
    preamble: Vec<CoreStmt>,
    bindings: Vec<Option<Place>>,
    transfer: LocalSlot,
    exited: LocalSlot,
    displace: LocalSlot,
    discard: LocalSlot,
    result: Place,
    loops: Vec<LoopFrame>,
    dispatch_labels: Vec<Vec<usize>>,
    live: HashSet<LocalSlot>,
    temp_seq: u32,
    spare: Vec<Place>,
}

#[derive(Clone, Copy)]
struct Place {
    slot: LocalSlot,
}

struct LoopFrame {
    break_flag: LocalSlot,
}

struct Region {
    label: Option<usize>,
    range: Range<usize>,
}

impl<'a> Lowerer<'a> {
    fn new(
        source: &'a str,
        resolution: &'a Resolution,
        catalog: Arc<HostApiCatalog>,
        table_catalog: Arc<HostApiCatalog>,
    ) -> Result<Self, ParseError> {
        let mut builder = LocalIrBuilder::new();
        let transfer = builder
            .alloc_local_named("$lua_transfer")
            .map_err(|error| ParseError::at_line(1, error.message))?;
        let exited = builder
            .alloc_local_named("$lua_exited")
            .map_err(|error| ParseError::at_line(1, error.message))?;
        let displace = builder
            .alloc_local_named("$lua_displace")
            .map_err(|error| ParseError::at_line(1, error.message))?;
        let discard = builder
            .alloc_local_named("$lua_discard")
            .map_err(|error| ParseError::at_line(1, error.message))?;
        let mut lower = Self {
            source,
            resolution,
            builder,
            catalog,
            table_catalog,
            preamble: Vec::new(),
            bindings: vec![None; resolution.bindings.len()],
            transfer,
            exited,
            displace,
            discard,
            result: Place { slot: 0 },
            loops: Vec::new(),
            dispatch_labels: Vec::new(),
            live: HashSet::new(),
            temp_seq: 0,
            spare: Vec::new(),
        };
        lower.preamble.push(let_int(transfer, 0));
        lower.preamble.push(let_int(exited, 0));
        let nil = lower.host_call(value_carrier::NIL, Vec::new(), &[], 1)?;
        lower.preamble.push(CoreStmt::Let {
            index: displace,
            declared_schema: Some(value_schema()),
            expr: nil,
            line: 1,
        });
        lower.preamble.push(CoreStmt::Let {
            index: discard,
            declared_schema: Some(TypeSchema::Null),
            expr: CoreExpr::Null,
            line: 1,
        });
        lower.live.insert(displace);
        lower.result = lower.fresh_place()?;
        Ok(lower)
    }

    fn finish(&mut self, chunk: &Chunk) -> Result<FrontendIr, ParseError> {
        let body = self.emit_sequence(&chunk.body)?;
        let mut stmts = std::mem::take(&mut self.preamble);
        stmts.extend(body);
        stmts.extend(self.close_remaining(1)?);
        stmts.push(CoreStmt::Expr {
            expr: var(self.result.slot),
            line: 1,
        });
        let builder = std::mem::take(&mut self.builder);
        Ok(builder.finish(stmts))
    }

    fn emit_sequence(&mut self, block: &Block) -> Result<Vec<CoreStmt>, ParseError> {
        if self.block_has_label(block) {
            self.dispatch(block)
        } else {
            self.stmts(block)
        }
    }

    fn block_has_label(&self, block: &Block) -> bool {
        block.stmts.iter().any(|stmt| self.stmt_has_label(stmt))
    }

    fn stmt_has_label(&self, stmt: &Stmt) -> bool {
        match stmt {
            Stmt::Label { .. } => true,
            Stmt::Do { body, .. } => self.block_has_label(body),
            Stmt::If {
                arms, else_body, ..
            } => {
                arms.iter().any(|arm| self.block_has_label(&arm.body))
                    || else_body
                        .as_ref()
                        .is_some_and(|body| self.block_has_label(body))
            }
            _ => false,
        }
    }

    fn flatten<'b>(&self, block: &'b Block) -> Vec<&'b Stmt> {
        let mut flat = Vec::new();
        self.flatten_into(block, &mut flat);
        flat
    }

    fn flatten_into<'b>(&self, block: &'b Block, flat: &mut Vec<&'b Stmt>) {
        for stmt in &block.stmts {
            if let Stmt::Do { body, .. } = stmt {
                self.flatten_into(body, flat);
            } else {
                flat.push(stmt);
            }
        }
    }

    fn dispatch(&mut self, block: &Block) -> Result<Vec<CoreStmt>, ParseError> {
        let flat = self.flatten(block);
        let regions = self.regions_of(&flat)?;
        let labels = regions.iter().filter_map(|region| region.label).collect();
        self.dispatch_labels.push(labels);
        let state = self.fresh_int(0)?;
        let mut loop_body = Vec::new();
        for (index, region) in regions.iter().enumerate() {
            let mut arm = Vec::new();
            for stmt in &flat[region.range.clone()] {
                if matches!(stmt, Stmt::Label { .. }) {
                    continue;
                }
                let line = self.line(stmt_span(stmt));
                let body = self.statement(stmt)?;
                arm.extend(self.guarded(body, line));
            }
            let next = if index + 1 == regions.len() {
                -1
            } else {
                index as i64 + 1
            };
            arm.extend(self.epilogue(state, &regions, next));
            loop_body.push(CoreStmt::IfElse {
                condition: eq(var(state), int(index as i64)),
                then_branch: arm,
                else_branch: Vec::new(),
                line: 1,
            });
        }
        self.dispatch_labels.pop();
        Ok(vec![CoreStmt::While {
            condition: and(not(eq(var(state), int(-1))), eq(var(self.exited), int(0))),
            body: loop_body,
            line: 1,
        }])
    }

    fn regions_of(&self, stmts: &[&Stmt]) -> Result<Vec<Region>, ParseError> {
        let mut regions = vec![Region {
            label: None,
            range: 0..0,
        }];
        for (index, stmt) in stmts.iter().enumerate() {
            if let Stmt::Label { name, .. } = stmt {
                let label = self.label_index(name.span)?;
                regions.push(Region {
                    label: Some(label),
                    range: index + 1..index + 1,
                });
            } else if let Some(region) = regions.last_mut() {
                region.range.end = index + 1;
            }
        }
        Ok(regions)
    }

    fn epilogue(&self, state: LocalSlot, regions: &[Region], next: i64) -> Vec<CoreStmt> {
        let mut landed = int(-1);
        for (index, region) in regions.iter().enumerate().rev() {
            let Some(label) = region.label else {
                continue;
            };
            landed = CoreExpr::IfElse {
                condition: Box::new(eq(var(self.transfer), int(label as i64 + 1))),
                then_expr: Box::new(int(index as i64)),
                else_expr: Box::new(landed),
            };
        }
        vec![CoreStmt::IfElse {
            condition: not(eq(var(self.exited), int(0))),
            then_branch: vec![assign(state, int(-1), 1)],
            else_branch: vec![CoreStmt::IfElse {
                condition: not(eq(var(self.transfer), int(0))),
                then_branch: vec![assign(state, landed, 1), assign(self.transfer, int(0), 1)],
                else_branch: vec![assign(state, int(next), 1)],
                line: 1,
            }],
            line: 1,
        }]
    }

    fn stmts(&mut self, block: &Block) -> Result<Vec<CoreStmt>, ParseError> {
        let mut out = Vec::new();
        for stmt in &block.stmts {
            let line = self.line(stmt_span(stmt));
            let body = self.statement(stmt)?;
            out.extend(self.guarded(body, line));
        }
        out.extend(self.close_ended(block.span.end, self.line(block.span))?);
        Ok(out)
    }

    fn statement(&mut self, stmt: &Stmt) -> Result<Vec<CoreStmt>, ParseError> {
        let line = self.line(stmt_span(stmt));
        match stmt {
            Stmt::Empty { .. } | Stmt::Label { .. } => Ok(Vec::new()),
            Stmt::Do { body, span } => {
                let mut out = self.emit_sequence(body)?;
                out.extend(self.close_ended(span.end, self.line(*span))?);
                Ok(out)
            }
            Stmt::While { cond, body, span } => {
                let mut out = self.emit_while(cond, body, self.line(*span))?;
                out.extend(self.close_within(span.end, self.line(*span))?);
                Ok(out)
            }
            Stmt::Repeat { body, until, span } => {
                let mut out = self.emit_repeat(body, until, self.line(*span))?;
                out.extend(self.close_within(span.end, self.line(*span))?);
                Ok(out)
            }
            Stmt::If { arms, else_body, .. } => self.emit_if(arms, else_body.as_ref(), line),
            Stmt::NumericFor {
                name,
                start,
                limit,
                step,
                body,
                span,
            } => {
                let mut out = self.emit_numeric_for(
                    name,
                    start,
                    limit,
                    step.as_ref(),
                    body,
                    self.line(*span),
                )?;
                out.extend(self.close_within(span.end, self.line(*span))?);
                Ok(out)
            }
            Stmt::GenericFor { span, .. } => Err(self.fail(
                *span,
                "uncomposed: generic-for iterator call is not closed; the call work package is not composed into this lowering",
            )),
            Stmt::Local { names, values, .. } => self.emit_local(names, values, line),
            Stmt::Assign { targets, values, span } => self.emit_assign(targets, values, *span),
            Stmt::CompoundAssign {
                target,
                op,
                value,
                span,
            } => self.emit_compound(target, *op, value, *span),
            Stmt::Goto { span, .. } => self.emit_goto(*span),
            Stmt::Break { span } => self.emit_break(*span),
            Stmt::Continue { span } => self.emit_continue(*span),
            Stmt::Return { values, span } => self.emit_return(values, *span),
            Stmt::LocalFunction { span, .. } | Stmt::Function { span, .. } => Err(self.fail(
                *span,
                "uncomposed: call is not closed; the call work package is not composed into this lowering",
            )),
            Stmt::Call { call, span } => self.emit_call_stmt(call, *span),
        }
    }

    fn emit_while(
        &mut self,
        cond: &Expr,
        body: &Block,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let flag = self.fresh_int(0)?;
        let cont = self.fresh_bool(false)?;
        let cond_place = self.fresh_place()?;
        let mut out = self.eval(cond, &cond_place)?;
        out.push(assign(cont, self.truthy(&cond_place, line)?, line));
        let mut loop_body = vec![assign(flag, int(0), line)];
        let inner = self.with_loop(flag, |this| this.emit_sequence(body))?;
        loop_body.push(once(inner, line));
        loop_body.push(self.leave_loop(flag, line));
        loop_body.extend(self.eval(cond, &cond_place)?);
        loop_body.push(assign(cont, self.truthy(&cond_place, line)?, line));
        out.push(CoreStmt::While {
            condition: and(var(cont), self.running()),
            body: loop_body,
            line,
        });
        out.extend(self.release(cond_place, line)?);
        Ok(out)
    }

    fn emit_repeat(
        &mut self,
        body: &Block,
        until: &Expr,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let flag = self.fresh_int(0)?;
        let until_place = self.fresh_place()?;
        let mut loop_body = vec![assign(flag, int(0), line)];
        let inner = self.with_loop(flag, |this| this.emit_sequence(body))?;
        loop_body.push(once(inner, line));
        loop_body.push(self.leave_loop(flag, line));
        loop_body.extend(self.eval(until, &until_place)?);
        loop_body.push(CoreStmt::IfElse {
            condition: self.truthy(&until_place, line)?,
            then_branch: vec![CoreStmt::Break { line }],
            else_branch: Vec::new(),
            line,
        });
        let mut out = vec![CoreStmt::While {
            condition: self.running(),
            body: loop_body,
            line,
        }];
        out.extend(self.release(until_place, line)?);
        Ok(out)
    }

    fn emit_numeric_for(
        &mut self,
        name: &ast::Name,
        start: &Expr,
        limit: &Expr,
        step: Option<&Expr>,
        body: &Block,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let start_place = self.fresh_place()?;
        let limit_place = self.fresh_place()?;
        let step_place = self.fresh_place()?;
        let mut out = self.eval(start, &start_place)?;
        out.extend(self.eval(limit, &limit_place)?);
        if let Some(step) = step {
            out.extend(self.eval(step, &step_place)?);
        } else {
            out.extend(self.store_number(&step_place, 1.0, line)?);
        }
        let counter = self.fresh_place()?;
        let limit_n = self.fresh_place()?;
        let step_n = self.fresh_place()?;
        out.extend(self.coerce(&start_place, &counter, line)?);
        out.extend(self.coerce(&limit_place, &limit_n, line)?);
        out.extend(self.coerce(&step_place, &step_n, line)?);
        let binding = self.binding_of_decl(name.span)?;
        let index = self.place_for(binding)?;
        let flag = self.fresh_int(0)?;
        let holds = self.host_call(
            value_carrier::HOLDS,
            vec![var(counter.slot), var(limit_n.slot), var(step_n.slot)],
            &[value_schema(), value_schema(), value_schema()],
            line,
        )?;
        let mut loop_body = vec![assign(flag, int(0), line)];
        loop_body.extend(self.copy(&counter, &index, line)?);
        let inner = self.with_loop(flag, |this| this.emit_sequence(body))?;
        loop_body.push(once(inner, line));
        loop_body.push(self.leave_loop(flag, line));
        loop_body.extend(self.apply_binary(BinOp::Add, &counter, &step_n, &counter, line)?);
        out.push(CoreStmt::While {
            condition: and(holds, self.running()),
            body: loop_body,
            line,
        });
        out.extend(self.release(start_place, line)?);
        out.extend(self.release(limit_place, line)?);
        out.extend(self.release(step_place, line)?);
        out.extend(self.release(counter, line)?);
        out.extend(self.release(limit_n, line)?);
        out.extend(self.release(step_n, line)?);
        Ok(out)
    }

    fn emit_if(
        &mut self,
        arms: &[ast::IfArm],
        else_body: Option<&Block>,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let mut tail = if let Some(body) = else_body {
            self.emit_sequence(body)?
        } else {
            Vec::new()
        };
        for arm in arms.iter().rev() {
            let place = self.fresh_place()?;
            let mut head = self.eval(&arm.cond, &place)?;
            let then_body = self.emit_sequence(&arm.body)?;
            head.push(CoreStmt::IfElse {
                condition: self.truthy(&place, line)?,
                then_branch: then_body,
                else_branch: tail,
                line,
            });
            head.extend(self.release(place, line)?);
            tail = head;
        }
        Ok(tail)
    }

    fn emit_local(
        &mut self,
        names: &[ast::LocalName],
        values: &ast::ExprList,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let mut temps = Vec::new();
        let mut out = Vec::new();
        for expr in &values.exprs {
            let temp = self.fresh_place()?;
            out.extend(self.eval(expr, &temp)?);
            temps.push(temp);
        }
        for (index, name) in names.iter().enumerate() {
            let binding = self.binding_of_decl(name.name.span)?;
            let place = self.place_for(binding)?;
            if let Some(temp) = temps.get(index) {
                out.extend(self.copy(temp, &place, line)?);
            } else {
                out.extend(self.store_nil(&place, line)?);
            }
        }
        for temp in temps {
            out.extend(self.release(temp, line)?);
        }
        Ok(out)
    }

    fn emit_assign(
        &mut self,
        targets: &[AssignTarget],
        values: &ast::ExprList,
        span: Span,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let line = self.line(span);
        let mut out = Vec::new();
        let mut addresses = Vec::new();
        for target in targets {
            addresses.push(self.capture_address(target, &mut out)?);
        }
        let mut temps = Vec::new();
        for expr in &values.exprs {
            let temp = self.fresh_place()?;
            out.extend(self.eval(expr, &temp)?);
            temps.push(temp);
        }
        for (index, address) in addresses.iter().enumerate().rev() {
            if let Some(temp) = temps.get(index) {
                out.extend(self.store_address(address, temp, line)?);
            } else {
                let nil = self.fresh_place()?;
                out.extend(self.store_nil(&nil, line)?);
                out.extend(self.store_address(address, &nil, line)?);
                out.extend(self.release(nil, line)?);
            }
        }
        for temp in temps {
            out.extend(self.release(temp, line)?);
        }
        for address in addresses {
            self.release_address(address, line, &mut out)?;
        }
        Ok(out)
    }

    fn emit_compound(
        &mut self,
        target: &AssignTarget,
        op: BinOp,
        value: &Expr,
        span: Span,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let AssignTarget::Name(name) = target else {
            return Err(self.fail(span, "uncomposed: index assignment is not closed; the table work package is not composed into this lowering"));
        };
        let binding = self.binding_of_use(name.span)?;
        let place = self
            .bindings
            .get(binding)
            .and_then(|slot| *slot)
            .ok_or_else(|| self.fail(name.span, "local is not initialized"))?;
        let rhs = self.fresh_place()?;
        let mut out = self.eval(value, &rhs)?;
        out.extend(self.apply_binary(op, &place, &rhs, &place, self.line(span))?);
        out.extend(self.release(rhs, self.line(span))?);
        Ok(out)
    }

    fn emit_goto(&mut self, span: Span) -> Result<Vec<CoreStmt>, ParseError> {
        let target = self.goto_target(span)?;
        let line = self.line(span);
        let owned_here = self
            .dispatch_labels
            .last()
            .is_some_and(|labels| labels.contains(&target));
        let owned_outer = self
            .dispatch_labels
            .iter()
            .any(|labels| labels.contains(&target));
        if !owned_here && !owned_outer {
            return Err(self.fail(span, "goto target is not in an active dispatch region"));
        }
        let mut out = vec![assign(self.transfer, int(target as i64 + 1), line)];
        if !owned_here {
            if let Some(frame) = self.loops.last() {
                out.push(assign(frame.break_flag, int(1), line));
            }
            out.push(CoreStmt::Break { line });
        }
        Ok(out)
    }

    fn emit_break(&mut self, span: Span) -> Result<Vec<CoreStmt>, ParseError> {
        let line = self.line(span);
        let flag = self
            .loops
            .last()
            .map(|frame| frame.break_flag)
            .ok_or_else(|| self.fail(span, "break is outside a loop"))?;
        Ok(vec![assign(flag, int(1), line), CoreStmt::Break { line }])
    }

    fn emit_continue(&mut self, span: Span) -> Result<Vec<CoreStmt>, ParseError> {
        if self.loops.is_empty() {
            return Err(self.fail(span, "continue is outside a loop"));
        }
        Ok(vec![CoreStmt::Break {
            line: self.line(span),
        }])
    }

    fn emit_return(
        &mut self,
        values: &ast::ExprList,
        span: Span,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        if values.exprs.len() > 1 {
            return Err(self.fail(span, "uncomposed: multiple return values are not closed; the call work package is not composed into this lowering"));
        }
        let line = self.line(span);
        let dest = self.result;
        let mut out = if let Some(expr) = values.exprs.first() {
            self.eval(expr, &dest)?
        } else {
            self.store_nil(&dest, line)?
        };
        out.push(assign(self.exited, int(1), line));
        if let Some(frame) = self.loops.last() {
            out.push(assign(frame.break_flag, int(1), line));
            out.push(CoreStmt::Break { line });
        }
        Ok(out)
    }

    fn eval(&mut self, expr: &Expr, dest: &Place) -> Result<Vec<CoreStmt>, ParseError> {
        let line = self.line(expr.span());
        match expr {
            Expr::Nil { .. } => self.store_nil(dest, line),
            Expr::Bool { value, .. } => self.store_bool(dest, *value, line),
            Expr::Number { raw, .. } => {
                let number = value_carrier::literal_number(raw).ok_or_else(|| {
                    self.fail(
                        expr.span(),
                        format!("number literal is not a Lua number: {raw}"),
                    )
                })?;
                self.store_number(dest, number, line)
            }
            Expr::String { bytes, .. } => self.store_bytes(dest, bytes.clone(), line),
            Expr::Table { fields, span } => self.eval_table(fields, dest, *span),
            Expr::SuffixChain { base, steps, span } => self.eval_suffix(base, steps, dest, *span),
            Expr::Name { name, .. } => {
                let binding = self.binding_of_use(name.span)?;
                let src = self
                    .bindings
                    .get(binding)
                    .and_then(|place| *place)
                    .ok_or_else(|| self.fail(name.span, "local is not initialized"))?;
                Ok(self.copy(&src, dest, line)?)
            }
            Expr::Paren { inner, .. } => self.eval(inner, dest),
            Expr::Unary { op, expr, span } => self.eval_unary(*op, expr, dest, *span),
            Expr::Binary {
                op,
                left,
                right,
                span,
            } => self.eval_binary(*op, left, right, dest, *span),
            Expr::BinaryChain { base, steps, span } => {
                let mut out = self.eval(base, dest)?;
                for step in steps {
                    if matches!(step.op, BinOp::And | BinOp::Or | BinOp::Coal) {
                        out.extend(self.eval_logic(step.op, dest, &step.expr, dest, *span)?);
                    } else {
                        let rhs = self.fresh_place()?;
                        let left = *dest;
                        let mut step_out = self.eval(&step.expr, &rhs)?;
                        step_out.extend(self.apply_binary(
                            step.op,
                            &left,
                            &rhs,
                            dest,
                            self.line(*span),
                        )?);
                        step_out.extend(self.release(rhs, self.line(*span))?);
                        out.extend(step_out);
                    }
                }
                Ok(out)
            }
            Expr::Ternary {
                cond,
                then_expr,
                else_expr,
                span,
            } => {
                let cond_place = self.fresh_place()?;
                let mut out = self.eval(cond, &cond_place)?;
                let then_body = self.eval(then_expr, dest)?;
                let else_body = self.eval(else_expr, dest)?;
                out.push(CoreStmt::IfElse {
                    condition: self.truthy(&cond_place, self.line(*span))?,
                    then_branch: then_body,
                    else_branch: else_body,
                    line: self.line(*span),
                });
                out.extend(self.release(cond_place, self.line(*span))?);
                Ok(out)
            }
            other => Err(self.uncomposed_expr(other)),
        }
    }

    fn eval_unary(
        &mut self,
        op: UnOp,
        expr: &Expr,
        dest: &Place,
        span: Span,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let line = self.line(span);
        let mut out = self.eval(expr, dest)?;
        match op {
            UnOp::Not | UnOp::Bang => {
                let call = self.host_call(
                    value_carrier::NOT,
                    vec![var(dest.slot)],
                    &[value_schema()],
                    line,
                )?;
                out.extend(self.install(dest, call, line)?);
            }
            UnOp::Neg => out.extend(self.apply_unary(value_carrier::UNM, dest, dest, line)?),
            UnOp::Len => out.extend(self.apply_unary(value_carrier::LEN, dest, dest, line)?),
            UnOp::BNot => out.extend(self.apply_unary(value_carrier::BNOT, dest, dest, line)?),
        }
        Ok(out)
    }

    fn eval_binary(
        &mut self,
        op: BinOp,
        left: &Expr,
        right: &Expr,
        dest: &Place,
        span: Span,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        if matches!(op, BinOp::And | BinOp::Or | BinOp::Coal) {
            let mut out = self.eval(left, dest)?;
            out.extend(self.eval_logic(op, dest, right, dest, span)?);
            return Ok(out);
        }
        let left_place = self.fresh_place()?;
        let right_place = self.fresh_place()?;
        let mut out = self.eval(left, &left_place)?;
        out.extend(self.eval(right, &right_place)?);
        out.extend(self.apply_binary(op, &left_place, &right_place, dest, self.line(span))?);
        out.extend(self.release(left_place, self.line(span))?);
        out.extend(self.release(right_place, self.line(span))?);
        Ok(out)
    }

    fn eval_logic(
        &mut self,
        op: BinOp,
        left: &Place,
        right: &Expr,
        dest: &Place,
        span: Span,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let saved = *left;
        let right_body = self.eval(right, dest)?;
        let mut out = Vec::new();
        if saved.slot != dest.slot {
            out.extend(self.copy(&saved, dest, self.line(span))?);
        }
        let take_right = match op {
            BinOp::And => self.truthy(dest, self.line(span))?,
            BinOp::Or => not(self.truthy(dest, self.line(span))?),
            BinOp::Coal => self.host_call(
                value_carrier::IS_NIL,
                vec![var(dest.slot)],
                &[value_schema()],
                self.line(span),
            )?,
            _ => return Err(self.fail(span, "not a short-circuit operator")),
        };
        out.push(CoreStmt::IfElse {
            condition: take_right,
            then_branch: right_body,
            else_branch: Vec::new(),
            line: self.line(span),
        });
        Ok(out)
    }

    fn apply_unary(
        &mut self,
        name: &'static str,
        src: &Place,
        dest: &Place,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let call = self.host_call(name, vec![var(src.slot)], &[value_schema()], line)?;
        self.install(dest, call, line)
    }

    fn apply_binary(
        &mut self,
        op: BinOp,
        left: &Place,
        right: &Place,
        dest: &Place,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let (name, swapped, negate) = match op {
            BinOp::Add => (value_carrier::ADD, false, false),
            BinOp::Sub => (value_carrier::SUB, false, false),
            BinOp::Mul => (value_carrier::MUL, false, false),
            BinOp::Div => (value_carrier::DIV, false, false),
            BinOp::Mod => (value_carrier::MOD, false, false),
            BinOp::Pow => (value_carrier::POW, false, false),
            BinOp::Concat => (value_carrier::CONCAT, false, false),
            BinOp::Band => (value_carrier::BAND, false, false),
            BinOp::Bor => (value_carrier::BOR, false, false),
            BinOp::BXor => (value_carrier::BXOR, false, false),
            BinOp::Shl => (value_carrier::SHL, false, false),
            BinOp::Shr => (value_carrier::SHR, false, false),
            BinOp::Sar => (value_carrier::SAR, false, false),
            BinOp::Eq => (value_carrier::EQ, false, false),
            BinOp::Ne => (value_carrier::EQ, false, true),
            BinOp::Lt => (value_carrier::LT, false, false),
            BinOp::Gt => (value_carrier::LT, true, false),
            BinOp::Le => (value_carrier::LE, false, false),
            BinOp::Ge => (value_carrier::LE, true, false),
            BinOp::And | BinOp::Or | BinOp::Coal => {
                return Err(ParseError::at_line(
                    line as usize,
                    "logical operator is not a host arithmetic call",
                ));
            }
        };
        let (left, right) = if swapped {
            (right, left)
        } else {
            (left, right)
        };
        let call = self.host_call(
            name,
            vec![var(left.slot), var(right.slot)],
            &[value_schema(), value_schema()],
            line,
        )?;
        let value = if negate {
            let shell =
                self.host_call(value_carrier::BOOL, vec![call], &[TypeSchema::Bool], line)?;
            let temp = self.fresh_place()?;
            let mut out = self.install(&temp, shell, line)?;
            let flipped = self.host_call(
                value_carrier::NOT,
                vec![var(temp.slot)],
                &[value_schema()],
                line,
            )?;
            out.extend(self.install(dest, flipped, line)?);
            out.extend(self.release(temp, line)?);
            return Ok(out);
        } else if matches!(
            op,
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge
        ) {
            self.host_call(value_carrier::BOOL, vec![call], &[TypeSchema::Bool], line)?
        } else {
            call
        };
        self.install(dest, value, line)
    }

    fn coerce(
        &mut self,
        src: &Place,
        dest: &Place,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let call = self.host_call(
            value_carrier::COERCE,
            vec![var(src.slot)],
            &[value_schema()],
            line,
        )?;
        self.install(dest, call, line)
    }

    fn host_call(
        &mut self,
        name: &'static str,
        args: Vec<CoreExpr>,
        schemas: &[TypeSchema],
        line: u32,
    ) -> Result<CoreExpr, ParseError> {
        let resolved = HostCallResolver::new(self.catalog_for(name))
            .resolve(name, schemas)
            .map_err(|error| ParseError::at_line(line as usize, error.to_string()))?;
        self.builder
            .declare_function(name, Some(u8::try_from(schemas.len()).unwrap_or(255)))
            .map_err(|error| ParseError::at_line(line as usize, error.message))?;
        let index = self.builder.function_index(name).ok_or_else(|| {
            ParseError::at_line(line as usize, format!("{name} was not declared"))
        })?;
        Ok(CoreExpr::Call(
            index,
            Vec::new(),
            args,
            Some(Box::new(resolved)),
            None,
        ))
    }

    fn catalog_for(&self, name: &str) -> &HostApiCatalog {
        if name.starts_with("lua_table::") {
            self.table_catalog.as_ref()
        } else {
            self.catalog.as_ref()
        }
    }

    fn with_loop<T>(
        &mut self,
        break_flag: LocalSlot,
        body: impl FnOnce(&mut Self) -> Result<T, ParseError>,
    ) -> Result<T, ParseError> {
        self.loops.push(LoopFrame { break_flag });
        let value = body(self);
        self.loops.pop();
        value
    }

    fn leave_loop(&self, flag: LocalSlot, line: u32) -> CoreStmt {
        CoreStmt::IfElse {
            condition: or(
                or(eq(var(flag), int(1)), not(eq(var(self.transfer), int(0)))),
                not(eq(var(self.exited), int(0))),
            ),
            then_branch: vec![CoreStmt::Break { line }],
            else_branch: Vec::new(),
            line,
        }
    }

    fn guarded(&self, body: Vec<CoreStmt>, line: u32) -> Vec<CoreStmt> {
        if body.is_empty() {
            return body;
        }
        vec![CoreStmt::IfElse {
            condition: self.running(),
            then_branch: body,
            else_branch: Vec::new(),
            line,
        }]
    }

    fn running(&self) -> CoreExpr {
        and(eq(var(self.transfer), int(0)), eq(var(self.exited), int(0)))
    }

    fn truthy(&mut self, place: &Place, line: u32) -> Result<CoreExpr, ParseError> {
        self.host_call(
            value_carrier::TRUTHY,
            vec![var(place.slot)],
            &[value_schema()],
            line,
        )
    }

    fn copy(&mut self, src: &Place, dest: &Place, line: u32) -> Result<Vec<CoreStmt>, ParseError> {
        let call = self.host_call(
            value_carrier::CLONE,
            vec![var(src.slot)],
            &[value_schema()],
            line,
        )?;
        self.install(dest, call, line)
    }

    fn store_nil(&mut self, dest: &Place, line: u32) -> Result<Vec<CoreStmt>, ParseError> {
        let call = self.host_call(value_carrier::NIL, Vec::new(), &[], line)?;
        self.install(dest, call, line)
    }

    fn store_bool(
        &mut self,
        dest: &Place,
        value: bool,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let call = self.host_call(
            value_carrier::BOOL,
            vec![CoreExpr::Bool(value)],
            &[TypeSchema::Bool],
            line,
        )?;
        self.install(dest, call, line)
    }

    fn store_number(
        &mut self,
        dest: &Place,
        value: f64,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        self.store_number_expr(dest, float(value), line)
    }

    fn store_number_expr(
        &mut self,
        dest: &Place,
        value: CoreExpr,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let call = self.host_call(
            value_carrier::NUMBER,
            vec![value],
            &[TypeSchema::Float],
            line,
        )?;
        self.install(dest, call, line)
    }

    fn store_bytes(
        &mut self,
        dest: &Place,
        bytes: Vec<u8>,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        self.store_bytes_expr(dest, CoreExpr::Bytes(bytes), line)
    }

    fn store_bytes_expr(
        &mut self,
        dest: &Place,
        value: CoreExpr,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let call = self.host_call(
            value_carrier::BYTES,
            vec![value],
            &[TypeSchema::Bytes],
            line,
        )?;
        self.install(dest, call, line)
    }

    /// Stores a fresh shell. The new handle is evaluated before the previous
    /// owner is closed, then moved into `dest`. `displace` is cleared so the
    /// raw id is not a second owner.
    fn install(
        &mut self,
        dest: &Place,
        value: CoreExpr,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let mut out = self.take_shell(self.displace, line)?;
        out.push(assign(self.displace, value, line));
        out.extend(self.take_shell(dest.slot, line)?);
        out.push(assign(dest.slot, var(self.displace), line));
        let nil = self.host_call(value_carrier::NIL, Vec::new(), &[], line)?;
        out.push(assign(self.displace, nil, line));
        self.live.insert(self.displace);
        self.live.insert(dest.slot);
        Ok(out)
    }

    fn release(&mut self, place: Place, line: u32) -> Result<Vec<CoreStmt>, ParseError> {
        let out = self.close_slot(place.slot, line)?;
        self.spare.push(place);
        Ok(out)
    }

    fn take_shell(&mut self, slot: LocalSlot, line: u32) -> Result<Vec<CoreStmt>, ParseError> {
        if !self.live.remove(&slot) {
            return Ok(Vec::new());
        }
        let call = self.host_call(
            value_carrier::CLOSE,
            vec![var(slot)],
            &[value_schema()],
            line,
        )?;
        Ok(vec![assign(self.discard, call, line)])
    }

    /// Closes a shell only when the slot still holds a handle. The replacement
    /// nil keeps the resource-typed local initialized for a later overwrite.
    fn close_slot(&mut self, slot: LocalSlot, line: u32) -> Result<Vec<CoreStmt>, ParseError> {
        let mut out = self.take_shell(slot, line)?;
        if out.is_empty() {
            return Ok(out);
        }
        let nil = self.host_call(value_carrier::NIL, Vec::new(), &[], line)?;
        out.push(assign(slot, nil, line));
        self.live.insert(slot);
        Ok(out)
    }

    fn close_ended(&mut self, end: u32, line: u32) -> Result<Vec<CoreStmt>, ParseError> {
        let slots = self
            .resolution
            .bindings
            .iter()
            .enumerate()
            .filter(|(_, binding)| binding.visible_to == end)
            .filter_map(|(index, _)| self.bindings.get(index).and_then(|place| *place))
            .map(|place| place.slot)
            .collect::<Vec<_>>();
        let mut out = Vec::new();
        for slot in slots {
            out.extend(self.close_slot(slot, line)?);
        }
        Ok(out)
    }

    fn close_within(&mut self, end: u32, line: u32) -> Result<Vec<CoreStmt>, ParseError> {
        let slots = self
            .resolution
            .bindings
            .iter()
            .enumerate()
            .filter(|(_, binding)| binding.span.start < end && binding.visible_to <= end)
            .filter_map(|(index, _)| self.bindings.get(index).and_then(|place| *place))
            .map(|place| place.slot)
            .collect::<Vec<_>>();
        let mut out = Vec::new();
        for slot in slots {
            out.extend(self.close_slot(slot, line)?);
        }
        Ok(out)
    }

    fn close_remaining(&mut self, line: u32) -> Result<Vec<CoreStmt>, ParseError> {
        let slots = self
            .live
            .iter()
            .copied()
            .filter(|slot| *slot != self.result.slot)
            .collect::<Vec<_>>();
        let mut out = Vec::new();
        for slot in slots {
            // Terminal destruction consumes the shell. Re-issuing nil here would
            // leave a live replacement for every local and the displace scratch.
            out.extend(self.take_shell(slot, line)?);
        }
        Ok(out)
    }

    fn eval_table(
        &mut self,
        fields: &[ast::Field],
        dest: &Place,
        span: Span,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let line = self.line(span);
        let call = self.host_call(table_runtime::NEW, Vec::new(), &[], line)?;
        let mut out = self.install(dest, call, line)?;
        let mut index = 1.0f64;
        for field in fields {
            match field {
                ast::Field::Item { value, span } => {
                    let stored = self.fresh_place()?;
                    let key = self.fresh_place()?;
                    out.extend(self.eval(value, &stored)?);
                    out.extend(self.store_number(&key, index, self.line(*span))?);
                    out.extend(self.set_field(dest, &key, &stored, self.line(*span))?);
                    out.extend(self.release(stored, self.line(*span))?);
                    out.extend(self.release(key, self.line(*span))?);
                    index += 1.0;
                }
                ast::Field::Name { name, value, span } => {
                    let stored = self.fresh_place()?;
                    let key = self.fresh_place()?;
                    out.extend(self.eval(value, &stored)?);
                    out.extend(self.store_bytes(&key, name.bytes.clone(), self.line(*span))?);
                    out.extend(self.set_field(dest, &key, &stored, self.line(*span))?);
                    out.extend(self.release(stored, self.line(*span))?);
                    out.extend(self.release(key, self.line(*span))?);
                }
                ast::Field::Index { key, value, span } => {
                    let key_place = self.fresh_place()?;
                    let value_place = self.fresh_place()?;
                    out.extend(self.eval(key, &key_place)?);
                    out.extend(self.eval(value, &value_place)?);
                    out.extend(self.set_field(dest, &key_place, &value_place, self.line(*span))?);
                    out.extend(self.release(key_place, self.line(*span))?);
                    out.extend(self.release(value_place, self.line(*span))?);
                }
            }
        }
        Ok(out)
    }

    fn eval_suffix(
        &mut self,
        base: &Expr,
        steps: &[ast::Suffix],
        dest: &Place,
        span: Span,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        if let Some(out) = self.try_collect(base, steps, dest)? {
            return Ok(out);
        }
        let line = self.line(span);
        let mut current = self.fresh_place()?;
        let mut out = self.eval(base, &current)?;
        for step in steps {
            if step_nav(step) {
                return Err(self.fail(
                    step.span(),
                    "uncomposed: safe navigation is not closed in the table lowering",
                ));
            }
            let next = self.fresh_place()?;
            match step {
                ast::Suffix::Field { name, span, .. } => {
                    let key = self.fresh_place()?;
                    out.extend(self.store_bytes(&key, name.bytes.clone(), self.line(*span))?);
                    out.extend(self.get_field(&current, &key, &next, self.line(*span))?);
                    out.extend(self.release(key, self.line(*span))?);
                }
                ast::Suffix::Index { key, span, .. } => {
                    let key_place = self.fresh_place()?;
                    out.extend(self.eval(key, &key_place)?);
                    out.extend(self.get_field(&current, &key_place, &next, self.line(*span))?);
                    out.extend(self.release(key_place, self.line(*span))?);
                }
                ast::Suffix::Call { span, .. } | ast::Suffix::Method { span, .. } => {
                    return Err(self.fail(
                        *span,
                        "uncomposed: call is not closed; the call work package is not composed into this lowering",
                    ));
                }
            }
            out.extend(self.release(current, line)?);
            current = next;
        }
        out.extend(self.copy(&current, dest, line)?);
        out.extend(self.release(current, line)?);
        Ok(out)
    }

    fn try_collect(
        &mut self,
        base: &Expr,
        steps: &[ast::Suffix],
        dest: &Place,
    ) -> Result<Option<Vec<CoreStmt>>, ParseError> {
        let Expr::Name { name, .. } = base else {
            return Ok(None);
        };
        if name.bytes.as_slice() != b"collectgarbage" || steps.len() != 1 {
            return Ok(None);
        }
        let ast::Suffix::Call { args, span, nav } = &steps[0] else {
            return Ok(None);
        };
        if *nav {
            return Err(self.fail(*span, "uncomposed: safe navigation is not closed"));
        }
        let ast::Args::List(list) = args else {
            return Err(self.fail(
                *span,
                "uncomposed: collectgarbage argument shape is not a list",
            ));
        };
        if list.exprs.len() > 1 {
            return Err(self.fail(
                *span,
                "collectgarbage in this lowering takes at most one option",
            ));
        }
        let line = self.line(*span);
        let option = self.fresh_place()?;
        let mut out = if list.exprs.is_empty() {
            let nil = self.host_call(value_carrier::NIL, Vec::new(), &[], line)?;
            self.install(&option, nil, line)?
        } else {
            self.eval(&list.exprs[0], &option)?
        };
        let call = self.host_call(
            table_runtime::COLLECT,
            vec![var(option.slot)],
            &[value_schema()],
            line,
        )?;
        out.extend(self.install(dest, call, line)?);
        out.extend(self.release(option, line)?);
        Ok(Some(out))
    }

    fn emit_call_stmt(&mut self, call: &Expr, span: Span) -> Result<Vec<CoreStmt>, ParseError> {
        let Expr::SuffixChain { base, steps, .. } = call else {
            return Err(self.fail(
                span,
                "uncomposed: call is not closed; the call work package is not composed into this lowering",
            ));
        };
        if !is_collect_name(base) {
            return Err(self.fail(
                span,
                "uncomposed: call is not closed; the call work package is not composed into this lowering",
            ));
        }
        let temp = self.fresh_place()?;
        let mut out = self.eval_suffix(base, steps, &temp, span)?;
        out.extend(self.release(temp, self.line(span))?);
        Ok(out)
    }

    fn capture_address(
        &mut self,
        target: &AssignTarget,
        out: &mut Vec<CoreStmt>,
    ) -> Result<Address, ParseError> {
        if target.has_nav() {
            return Err(self.fail(
                target.span(),
                "uncomposed: safe navigation is not closed in the table lowering",
            ));
        }
        match target {
            AssignTarget::Name(name) => {
                let binding = self.binding_of_use(name.span)?;
                let place = self
                    .bindings
                    .get(binding)
                    .and_then(|place| *place)
                    .ok_or_else(|| self.fail(name.span, "local is not initialized"))?;
                Ok(Address::Name(place))
            }
            AssignTarget::Index { table, key, span, .. } => {
                let receiver = self.fresh_place()?;
                let key_place = self.fresh_place()?;
                out.extend(self.eval(table, &receiver)?);
                out.extend(self.eval(key, &key_place)?);
                Ok(Address::Field {
                    receiver,
                    key: key_place,
                    span: *span,
                })
            }
            AssignTarget::Field {
                table,
                name,
                span,
                ..
            } => {
                let receiver = self.fresh_place()?;
                let key_place = self.fresh_place()?;
                out.extend(self.eval(table, &receiver)?);
                out.extend(self.store_bytes(&key_place, name.bytes.clone(), self.line(*span))?);
                Ok(Address::Field {
                    receiver,
                    key: key_place,
                    span: *span,
                })
            }
        }
    }

    fn store_address(
        &mut self,
        address: &Address,
        value: &Place,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        match address {
            Address::Name(place) => self.copy(value, place, line),
            Address::Field { receiver, key, span } => {
                self.set_field(receiver, key, value, self.line(*span).max(line))
            }
        }
    }

    fn release_address(
        &mut self,
        address: Address,
        line: u32,
        out: &mut Vec<CoreStmt>,
    ) -> Result<(), ParseError> {
        if let Address::Field { receiver, key, .. } = address {
            out.extend(self.release(receiver, line)?);
            out.extend(self.release(key, line)?);
        }
        Ok(())
    }

    fn get_field(
        &mut self,
        receiver: &Place,
        key: &Place,
        dest: &Place,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let call = self.host_call(
            table_runtime::GET,
            vec![var(receiver.slot), var(key.slot)],
            &[value_schema(), value_schema()],
            line,
        )?;
        self.install(dest, call, line)
    }

    fn set_field(
        &mut self,
        receiver: &Place,
        key: &Place,
        value: &Place,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let call = self.host_call(
            table_runtime::SET,
            vec![var(receiver.slot), var(key.slot), var(value.slot)],
            &[value_schema(), value_schema(), value_schema()],
            line,
        )?;
        Ok(vec![assign(self.discard, call, line)])
    }

    fn uncomposed_expr(&self, expr: &Expr) -> ParseError {
        let (span, message) = match expr {
            Expr::Table { span, .. } => (
                *span,
                "uncomposed: table constructor is not closed; lua_internal::new_table is not composed into this lowering",
            ),
            Expr::SuffixChain { span, .. } => (
                *span,
                "uncomposed: index or call is not closed; the table and call work packages are not composed into this lowering",
            ),
            Expr::Function { span, .. } | Expr::ShortFunction { span, .. } => (
                *span,
                "uncomposed: function expression is not closed; the call work package is not composed into this lowering",
            ),
            Expr::Vararg { span, .. } => (
                *span,
                "uncomposed: vararg is not closed; the call work package is not composed into this lowering",
            ),
            other => (
                other.span(),
                "uncomposed: this expression is not closed in the scalar lowering",
            ),
        };
        self.fail(span, message)
    }

    fn fresh_int(&mut self, value: i64) -> Result<LocalSlot, ParseError> {
        self.temp_seq += 1;
        let slot = self.alloc(&format!("$int{}", self.temp_seq))?;
        self.preamble.push(let_int(slot, value));
        Ok(slot)
    }

    fn fresh_bool(&mut self, value: bool) -> Result<LocalSlot, ParseError> {
        self.temp_seq += 1;
        let slot = self.alloc(&format!("$bool{}", self.temp_seq))?;
        self.preamble.push(CoreStmt::Let {
            index: slot,
            declared_schema: Some(TypeSchema::Bool),
            expr: CoreExpr::Bool(value),
            line: 1,
        });
        Ok(slot)
    }

    fn fresh_place(&mut self) -> Result<Place, ParseError> {
        if let Some(place) = self.spare.pop() {
            return Ok(place);
        }
        self.temp_seq += 1;
        let slot = self.alloc(&format!("$value{}", self.temp_seq))?;
        let place = Place { slot };
        let call = self.host_call(value_carrier::NIL, Vec::new(), &[], 1)?;
        self.preamble.push(CoreStmt::Let {
            index: slot,
            declared_schema: Some(value_schema()),
            expr: call,
            line: 1,
        });
        self.live.insert(slot);
        Ok(place)
    }

    fn place_for(&mut self, binding: usize) -> Result<Place, ParseError> {
        if let Some(place) = self.bindings.get(binding).and_then(|place| *place) {
            return Ok(place);
        }
        let place = self.fresh_place()?;
        if let Some(slot) = self.bindings.get_mut(binding) {
            *slot = Some(place);
        }
        Ok(place)
    }

    fn alloc(&mut self, name: &str) -> Result<LocalSlot, ParseError> {
        self.builder
            .alloc_local_named(name)
            .map_err(|error| ParseError::at_line(1, error.message))
    }

    fn binding_of_decl(&self, span: Span) -> Result<usize, ParseError> {
        self.resolution
            .bindings
            .iter()
            .position(|binding| binding.span == span)
            .ok_or_else(|| self.fail(span, "local was not bound"))
    }

    fn binding_of_use(&self, span: Span) -> Result<usize, ParseError> {
        let use_ = self
            .resolution
            .uses
            .iter()
            .find(|item| item.span == span)
            .ok_or_else(|| self.fail(span, "name was not resolved"))?;
        use_.binding.ok_or_else(|| {
            self.fail(
                span,
                "uncomposed: unbound name; globals are not composed into this lowering",
            )
        })
    }

    fn label_index(&self, span: Span) -> Result<usize, ParseError> {
        self.resolution
            .labels
            .iter()
            .position(|label| label.span == span)
            .ok_or_else(|| self.fail(span, "label was not bound"))
    }

    fn goto_target(&self, span: Span) -> Result<usize, ParseError> {
        self.resolution
            .gotos
            .iter()
            .find(|goto| goto.span == span)
            .and_then(|goto| goto.target)
            .ok_or_else(|| self.fail(span, "goto target was not resolved"))
    }

    fn line(&self, span: Span) -> u32 {
        line_of(self.source, span)
    }

    fn fail(&self, span: Span, message: impl Into<String>) -> ParseError {
        fail(self.source, span, message)
    }
}

enum Address {
    Name(Place),
    Field {
        receiver: Place,
        key: Place,
        span: Span,
    },
}

fn step_nav(step: &ast::Suffix) -> bool {
    match step {
        ast::Suffix::Field { nav, .. }
        | ast::Suffix::Index { nav, .. }
        | ast::Suffix::Call { nav, .. } => *nav,
        ast::Suffix::Method {
            receiver_nav,
            method_nav,
            ..
        } => *receiver_nav || *method_nav,
    }
}

fn is_collect_name(expr: &Expr) -> bool {
    matches!(expr, Expr::Name { name, .. } if name.bytes.as_slice() == b"collectgarbage")
}

fn once(body: Vec<CoreStmt>, line: u32) -> CoreStmt {
    let mut once_body = body;
    once_body.push(CoreStmt::Break { line });
    CoreStmt::While {
        condition: CoreExpr::Bool(true),
        body: once_body,
        line,
    }
}

fn assign(slot: LocalSlot, expr: CoreExpr, line: u32) -> CoreStmt {
    CoreStmt::Assign {
        kind: AssignmentKind::Set,
        index: slot,
        expr,
        line,
    }
}

fn let_int(slot: LocalSlot, value: i64) -> CoreStmt {
    CoreStmt::Let {
        index: slot,
        declared_schema: Some(TypeSchema::Int),
        expr: int(value),
        line: 1,
    }
}

fn var(slot: LocalSlot) -> CoreExpr {
    CoreExpr::Var(slot)
}

fn int(value: i64) -> CoreExpr {
    CoreExpr::Int(value)
}

fn float(value: f64) -> CoreExpr {
    CoreExpr::Float(value)
}

fn value_schema() -> TypeSchema {
    TypeSchema::Resource(value_carrier::LuaValueCarrier::key())
}

fn eq(left: CoreExpr, right: CoreExpr) -> CoreExpr {
    CoreExpr::Eq(Box::new(left), Box::new(right))
}

fn and(left: CoreExpr, right: CoreExpr) -> CoreExpr {
    CoreExpr::And(Box::new(left), Box::new(right))
}

fn or(left: CoreExpr, right: CoreExpr) -> CoreExpr {
    CoreExpr::Or(Box::new(left), Box::new(right))
}

fn not(value: CoreExpr) -> CoreExpr {
    CoreExpr::Not(Box::new(value))
}

fn stmt_span(stmt: &Stmt) -> Span {
    match stmt {
        Stmt::Empty { span }
        | Stmt::Do { span, .. }
        | Stmt::While { span, .. }
        | Stmt::Repeat { span, .. }
        | Stmt::If { span, .. }
        | Stmt::NumericFor { span, .. }
        | Stmt::GenericFor { span, .. }
        | Stmt::Local { span, .. }
        | Stmt::LocalFunction { span, .. }
        | Stmt::Function { span, .. }
        | Stmt::Assign { span, .. }
        | Stmt::CompoundAssign { span, .. }
        | Stmt::Call { span, .. }
        | Stmt::Label { span, .. }
        | Stmt::Goto { span, .. }
        | Stmt::Break { span }
        | Stmt::Continue { span }
        | Stmt::Return { span, .. } => *span,
    }
}

fn analysis_error(error: AnalysisError) -> ParseError {
    ParseError::at_line(error.physical_line as usize, error.message)
}

fn fail(source: &str, span: Span, message: impl Into<String>) -> ParseError {
    ParseError::at_line(line_of(source, span) as usize, message.into())
}

fn line_of(source: &str, span: Span) -> u32 {
    let end = usize::try_from(span.start).unwrap_or(source.len());
    let prefix = &source.as_bytes()[..end.min(source.len())];
    1 + prefix.iter().filter(|byte| **byte == b'\n').count() as u32
}

fn resolve_error_span(error: &resolve::ResolveError) -> Span {
    match error {
        resolve::ResolveError::JumpIntoLocal { goto_span, .. }
        | resolve::ResolveError::UndefinedLabel {
            span: goto_span, ..
        }
        | resolve::ResolveError::DuplicateLabel {
            span: goto_span, ..
        }
        | resolve::ResolveError::BreakOutsideLoop { span: goto_span }
        | resolve::ResolveError::ContinueOutsideLoop { span: goto_span }
        | resolve::ResolveError::AssignConst {
            span: goto_span, ..
        }
        | resolve::ResolveError::RedeclareConst {
            span: goto_span, ..
        }
        | resolve::ResolveError::VarargOutside { span: goto_span } => *goto_span,
    }
}
