//! Chunk scalar control lowering.
//!
//! Production `LuaPlugin` does not call this module. A test `SourcePlugin`
//! feeds the same parser and resolver, then asks here for Core IR. This is
//! not a file entry and not a fallback to the line lowerer.
//!
//! A chunk with no goto and no early return is emitted as ordinary
//! statements, including a source `while` or `repeat`. Gotos and early returns
//! use private integer state to dispatch basic blocks. A same-loop goto uses a
//! separate dispatcher for the current iteration, reset at the start of each
//! iteration. The source condition and post stay outside that dispatcher.
//! A source `continue` ends the iteration dispatcher normally, reaching the
//! post or next condition; `break` also leaves the source loop. Loops without
//! same-loop gotos need no iteration dispatcher.
//! A `return` in `while`, `repeat`, or numeric `for` writes the one result,
//! stores the exit state, and `Break`s the nearest Core loop. Exit-state guards
//! then `Break` through enclosing loops so their posts do not run, or `Continue` the
//! dispatch loop once the source loop is already in the dispatch arm. A later
//! arm transfer therefore cannot overwrite the exit state. A `goto` in `while`, `repeat`,
//! or numeric `for` may target a label the resolver has already accepted outside
//! source loop. That goto stores a negative state — the resolver label index,
//! not an arm id — and `Break`s, so this loop's tail and post do not run.
//! Enclosing source loops see the same non-positive state and `Break` too.
//! After the outermost source loop, the one dispatch loop maps that negative
//! value through the finished label table and continues to the existing arm.
//! Positive arm ids stay positive, and `0` remains the chunk return. The
//! negative carrier is required because the loop body is lowered before arm
//! ids exist. Storing the positive id inside the loop would compare equal to
//! the current arm when the label is that arm's own entry, and the statements
//! after the loop would overwrite the jump. A goto targeting a different
//! source loop, or a target label inside an `if` branch of the same region,
//! remains outside this slice. A source `repeat` is one Core `for`, not a
//! copied body. Its private bool starts true, so the body runs before `until`.
//! The `for` post stores whether another round is required. Fallthrough and
//! `continue` both reach that post; `break` skips it and leaves this `for`,
//! not an outer dispatch loop. `until` is placed once and can read the
//! same-round body locals. In this numeric/bool slice only `false` is falsy:
//! `0` and every other number are truthy, so `until 0` stops after one body.
//! `if`, `elseif`, `while`, and `not` / `!` pass the operand through
//! `core_truthy` before a Core branch or `Not`. `until` does the same, once,
//! in the `for` post. The operand expression is placed once. The state id is
//! a private Core int and is not a Lua number.
//!
//! A numeric `for` is also one Core `for`, in the same dispatch arm as the
//! surrounding chunk. Its three header expressions are assigned once, left to
//! right, into private float slots. The default step is `+1`. Those slots are
//! declared at the chunk root so a nested loop can assign them again without
//! a second `let`. The visible index is a different slot, copied from the
//! hidden counter at the start of each iteration, so a write to the Lua local
//! does not move the counter and a same-name header reference still sees the
//! outer binding. Core has no sign-bit opcode, so the condition is one call of
//! `lua_control::numeric_for_holds`. The test catalog owns that predicate:
//! direction is the step's sign bit, and the closed interval uses ordered
//! comparisons. `continue` reaches the post, which adds the saved step to the
//! hidden counter. `break` skips that post and leaves this `for`.
//!
//! A top-level named static link is not a local value. The declaration span
//! selects the resolver binding; a direct zero-argument call of that binding
//! is an implicit extern. Another binding with the same spelling stays a
//! local. A non-call use or a rebinding is refused.
//!
//! A closure captures an outer local as a shared upvalue. Leaving the block
//! that declared it detaches the open cell: the end of a loop body, `break`,
//! `continue`, an outward `goto`, a block `end`, a cross-block `goto`, or the
//! function `return`. The cell keeps the value written before the leave. The
//! next use of that slot does not update the closed cell.
//!
use super::ast::{
    self, Args, BinOp, Block, Chunk, Expr, FuncBody, Name, NumberKind, Span, Stmt, UnOp,
};
use super::imports::{self, ClassifiedLink};
use super::lexer;
use super::parser;
use super::resolve::{self, LexicalLimitKind, Resolution, ResolveError};
use std::collections::HashMap;
use vm::compiler::HostCallResolver;
use vm::{
    AssignmentKind, ClosureExpr, Expr as CoreExpr, FrontendIr, LocalIrBuilder, LocalSlot,
    ParseError, Stmt as CoreStmt, TypeSchema,
};

const STATE_SLOT: &str = "$lua_dispatch_state";
const RESULT_SLOT: &str = "$lua_return_value";
const EXIT_STATE: i64 = 0;
const ITERATION_BREAK: i64 = -1;

pub(super) const NUMERIC_FOR_HOLDS: &str = "lua_control::numeric_for_holds";

pub(super) fn lower_source(source: &str) -> Result<FrontendIr, ParseError> {
    lower_source_with(source, None)
}

pub(super) fn lower_source_with(
    source: &str,
    holds: Option<&HostCallResolver<'_>>,
) -> Result<FrontendIr, ParseError> {
    let chunk = parser::parse_chunk(source.as_bytes()).map_err(syntax_error)?;
    let resolution = resolve::resolve(&chunk);
    if let Some(error) = resolution.errors.first() {
        let line = line_of(source, error_span(error));
        return Err(ParseError::at_line(line, static_message(error)));
    }
    if let Some(limit) = resolution.limits.first() {
        let kind = match limit.kind {
            LexicalLimitKind::Locals => "active local slots",
            LexicalLimitKind::Upvalues => "distinct upvalues",
        };
        return Err(ParseError::at_line(
            line_of(source, limit.span),
            format!(
                "Lua lexical limit exceeded: {kind} ({} > {})",
                limit.count, limit.limit
            ),
        ));
    }
    let links = imports::top_level_links(&chunk);
    let mut lower = Lower::new(
        source,
        &resolution,
        holds,
        label_loop_owners(&chunk, &resolution),
        label_scope_depths(&chunk, &resolution),
        links,
    );
    let stmts = if needs_dispatch(&chunk) {
        lower.lower_dispatch(&chunk)?
    } else {
        lower.lower_direct(&chunk)?
    };
    let mut ir = lower.builder.finish(stmts);
    ir.implicit_extern_names = lower.externs;
    Ok(ir)
}

struct Lower<'a> {
    source: &'a str,
    resolution: &'a Resolution,
    builder: LocalIrBuilder,
    slots: Vec<Option<LocalSlot>>,
    dispatching: bool,
    state: Option<LocalSlot>,
    result: Option<LocalSlot>,
    label_state: Vec<Option<i64>>,
    repeat_flags: u32,
    nfor_ordinal: u32,
    nfor_slots: Vec<LocalSlot>,
    for_indexes: Vec<LocalSlot>,
    holds: Option<&'a HostCallResolver<'a>>,
    label_loops: Vec<Option<Span>>,
    label_scope_depth: Vec<Option<usize>>,
    pending_labels: Vec<usize>,
    link_by_binding: Vec<Option<String>>,
    externs: Vec<String>,
    function_id: u32,
    captured: Vec<bool>,
    callable: Vec<bool>,
    scopes: Vec<Scope>,
    captures: HashMap<u32, Vec<(usize, LocalSlot, LocalSlot)>>,
    close_scratch: Option<LocalSlot>,
    upvalue_seq: u32,
}

#[derive(Clone, Copy)]
struct Iteration {
    owner: Span,
    state: LocalSlot,
}

struct Scope {
    bindings: Vec<usize>,
    is_loop: bool,
}

struct BlockBuf {
    finished: Vec<BuiltBlock>,
    current: Vec<Item>,
    current_label: Option<usize>,
}

struct BuiltBlock {
    label: Option<usize>,
    items: Vec<Item>,
    exit: Exit,
}

enum Item {
    Core(CoreStmt),
    If {
        cond: CoreExpr,
        then_body: Vec<Item>,
        else_body: Vec<Item>,
        line: u32,
    },
    Goto {
        label: usize,
        line: u32,
        closes: Vec<CoreStmt>,
    },
    Return {
        expr: CoreExpr,
        line: u32,
        closes: Vec<CoreStmt>,
    },
}

enum Exit {
    Fallthrough,
    Goto {
        label: usize,
        line: u32,
    },
    Return {
        expr: CoreExpr,
        line: u32,
        closes: Vec<CoreStmt>,
    },
    Stop,
}

impl<'a> Lower<'a> {
    fn new(
        source: &'a str,
        resolution: &'a Resolution,
        holds: Option<&'a HostCallResolver<'a>>,
        label_loops: Vec<Option<Span>>,
        label_scope_depth: Vec<Option<usize>>,
        links: Vec<ClassifiedLink>,
    ) -> Self {
        let slots = vec![None; resolution.bindings.len()];
        let label_state = vec![None; resolution.labels.len()];
        let mut link_by_binding = vec![None; resolution.bindings.len()];
        for link in links {
            if link.member.is_none() {
                continue;
            }
            let Some(index) = resolution
                .bindings
                .iter()
                .position(|binding| binding.function_id == 0 && binding.span == link.decl_span)
            else {
                continue;
            };
            link_by_binding[index] = Some(link.alias);
        }
        Self {
            source,
            resolution,
            builder: LocalIrBuilder::new(),
            slots,
            dispatching: false,
            state: None,
            result: None,
            label_state,
            repeat_flags: 0,
            nfor_ordinal: 0,
            nfor_slots: Vec::new(),
            for_indexes: Vec::new(),
            holds,
            label_loops,
            label_scope_depth,
            pending_labels: Vec::new(),
            link_by_binding,
            externs: Vec::new(),
            function_id: 0,
            captured: vec![false; resolution.bindings.len()],
            callable: vec![false; resolution.bindings.len()],
            scopes: Vec::new(),
            captures: HashMap::new(),
            close_scratch: None,
            upvalue_seq: 0,
        }
    }

    fn lower_direct(&mut self, chunk: &Chunk) -> Result<Vec<CoreStmt>, ParseError> {
        let (mut stmts, value) = self.straight(&chunk.body.stmts, false)?;
        if let Some(expr) = value {
            stmts.push(CoreStmt::Expr { expr, line: 1 });
        }
        Ok(self.hoist_numeric_for(stmts))
    }

    fn hoist_numeric_for(&self, stmts: Vec<CoreStmt>) -> Vec<CoreStmt> {
        let mut root = Vec::new();
        for slot in &self.nfor_slots {
            root.push(let_float(*slot, CoreExpr::Float(0.0), 1));
        }
        for slot in &self.for_indexes {
            root.push(let_float(*slot, CoreExpr::Float(0.0), 1));
        }
        root.extend(stmts);
        root
    }

    fn lower_dispatch(&mut self, chunk: &Chunk) -> Result<Vec<CoreStmt>, ParseError> {
        self.dispatching = true;
        self.push_scope(false);
        // A loop return assigns these slots while its body is lowered. Allocate
        // them before walking so that assign can name the same slots the root
        // `let` declares below. The `let` still dominates every arm.
        let state = self.alloc_private(STATE_SLOT)?;
        self.state = Some(state);
        if contains_return_block(&chunk.body) {
            let result = self.alloc_private(RESULT_SLOT)?;
            self.result = Some(result);
        }
        let mut blocks = BlockBuf::new();
        self.walk_list(&chunk.body.stmts, &mut blocks, None)?;
        let chain = self.emit_dispatch(blocks, state)?;
        // An outward goto carries a negative label index until this point.
        // Arm ids exist only after the walk, so the rewrite stays here, on
        // the one dispatch loop, and only when a loop goto needs it.
        let mut dispatch_body = Vec::new();
        if !self.pending_labels.is_empty() {
            dispatch_body.push(self.resolve_pending_labels(state)?);
        }
        dispatch_body.push(chain);
        let closes = self.pop_closes(1)?;
        // Core requires a `let` on every path before an assign. The arms do
        // not dominate each other, so user slots are declared here. The
        // source initializer still runs at the declaration, as an assign.
        let mut root = Vec::new();
        for (index, slot) in self.slots.iter().enumerate() {
            let Some(slot) = *slot else {
                continue;
            };
            if self
                .resolution
                .bindings
                .get(index)
                .is_some_and(|binding| binding.function_id != 0)
            {
                continue;
            }
            root.push(let_expr(slot, CoreExpr::Null, 1));
        }
        for slot in &self.nfor_slots {
            root.push(let_float(*slot, CoreExpr::Float(0.0), 1));
        }
        root.push(let_expr(state, CoreExpr::Int(1), 1));
        if let Some(result) = self.result {
            root.push(let_expr(result, CoreExpr::Null, 1));
        }
        root.push(dispatch_loop(state, dispatch_body, 1));
        root.extend(closes);
        if let Some(result) = self.result {
            root.push(CoreStmt::Expr {
                expr: CoreExpr::Var(result),
                line: 1,
            });
        }
        Ok(root)
    }

    fn state_id_of(&self, block_index: usize) -> i64 {
        i64::try_from(block_index).expect("block index") + 1
    }

    fn walk_list(
        &mut self,
        stmts: &[Stmt],
        blocks: &mut BlockBuf,
        iteration: Option<Iteration>,
    ) -> Result<(), ParseError> {
        for stmt in stmts {
            match stmt {
                Stmt::Empty { .. } => {}
                Stmt::Do { body, .. } => {
                    self.push_scope(false);
                    self.walk_list(&body.stmts, blocks, iteration)?;
                    let closes = self.pop_closes(self.line(body.span))?;
                    blocks.current.extend(closes.into_iter().map(Item::Core));
                }
                Stmt::Label { name, .. } => {
                    let index = self.label_index(name)?;
                    blocks.split_label(index);
                }
                Stmt::Goto { span, .. } => {
                    let label = self.goto_target(*span)?;
                    let line = self.line(*span);
                    if self.label_loops[label] == iteration.map(|iteration| iteration.owner) {
                        let closes = self.closes_leaving_label(label, line)?;
                        blocks.current.extend(closes.into_iter().map(Item::Core));
                        blocks.flush(Exit::Goto { label, line });
                    } else {
                        self.append_items(stmt, &mut blocks.current, iteration)?;
                    }
                }
                Stmt::Return { values, span } if iteration.is_none() => {
                    let line = self.line(*span);
                    blocks.flush(Exit::Return {
                        expr: self.one_value(values, *span)?,
                        line,
                        closes: self.closes_from(0, line)?,
                    });
                }
                other => self.append_items(other, &mut blocks.current, iteration)?,
            }
        }
        Ok(())
    }

    fn append_items(
        &mut self,
        stmt: &Stmt,
        items: &mut Vec<Item>,
        iteration: Option<Iteration>,
    ) -> Result<(), ParseError> {
        // Inside an iteration dispatcher, a nested source loop's exit guard
        // breaks that dispatcher before the outer source loop can unwind.
        let enclosing_loop = iteration.is_some();
        let cores = match (stmt, iteration) {
            (Stmt::While { cond, body, span }, _) => {
                self.while_stmt(cond, body, *span, enclosing_loop)?
            }
            (Stmt::Repeat { body, until, span }, _) => {
                self.repeat_stmt(body, until, *span, enclosing_loop)?
            }
            (
                Stmt::NumericFor {
                    name,
                    start,
                    limit,
                    step,
                    body,
                    span,
                },
                _,
            ) => {
                let cores =
                    self.numeric_for_stmts(name, start, limit, step.as_ref(), body, *span)?;
                self.with_return_guard(cores, body, self.line(*span), enclosing_loop)?
            }
            (Stmt::Break { span } | Stmt::Continue { span }, Some(iteration)) => {
                let line = self.line(*span);
                let target = if matches!(stmt, Stmt::Break { .. }) {
                    ITERATION_BREAK
                } else {
                    EXIT_STATE
                };
                let mut stmts = self.closes_through_loop(line)?;
                stmts.push(set_slot(iteration.state, CoreExpr::Int(target), line));
                stmts.push(CoreStmt::Break { line });
                stmts
            }
            (Stmt::Goto { span, .. }, Some(iteration)) => {
                let label = self.goto_target(*span)?;
                let line = self.line(*span);
                if self.label_loops[label] == Some(iteration.owner) {
                    items.push(self.goto_item(label, line)?);
                    return Ok(());
                }
                self.loop_goto(label, *span)?
            }
            (Stmt::Return { values, span }, Some(_)) => self.loop_return(values, *span)?,
            (other, iteration) => {
                items.push(self.arm_item(other, iteration)?);
                return Ok(());
            }
        };
        items.extend(cores.into_iter().map(Item::Core));
        Ok(())
    }

    fn arm_item(&mut self, stmt: &Stmt, iteration: Option<Iteration>) -> Result<Item, ParseError> {
        match stmt {
            Stmt::Empty { .. } => Ok(Item::Core(CoreStmt::Noop { line: 1 })),
            Stmt::Local {
                names,
                values,
                span,
            } => Ok(Item::Core(self.local_stmt(names, values, *span)?)),
            Stmt::Assign {
                targets,
                values,
                span,
            } => Ok(Item::Core(self.assign_stmt(targets, values, *span)?)),
            Stmt::If {
                arms,
                else_body,
                span,
            } => self.if_item(arms, else_body.as_ref(), *span, iteration),
            Stmt::Break { span } | Stmt::Continue { span } => {
                Err(self.fail(*span, "break or continue outside a source loop"))
            }
            Stmt::LocalFunction {
                name,
                const_binding,
                func,
                span,
            } => Ok(Item::Core(self.local_function_stmt(
                name,
                *const_binding,
                func,
                *span,
            )?)),
            Stmt::Goto { span, .. } => {
                let line = self.line(*span);
                self.goto_item(self.goto_target(*span)?, line)
            }
            Stmt::Return { values, span } => self.return_item(values, *span),
            Stmt::Label { span, .. } => Err(self.fail(
                *span,
                "a label inside if or a transferred branch is not in this slice",
            )),
            other => Err(self.fail(
                stmt_span(other),
                "statement is not in this chunk control slice",
            )),
        }
    }

    fn branch_items(
        &mut self,
        stmts: &[Stmt],
        iteration: Option<Iteration>,
    ) -> Result<Vec<Item>, ParseError> {
        let mut items = Vec::new();
        for stmt in stmts {
            if matches!(stmt, Stmt::Empty { .. }) {
                continue;
            }
            if let Stmt::Do { body, .. } = stmt {
                self.push_scope(false);
                let mut inner = self.branch_items(&body.stmts, iteration)?;
                let closes = self.pop_closes(self.line(body.span))?;
                inner.extend(closes.into_iter().map(Item::Core));
                items.extend(inner);
            } else {
                self.append_items(stmt, &mut items, iteration)?;
            }
        }
        Ok(items)
    }

    fn if_item(
        &mut self,
        arms: &[ast::IfArm],
        else_body: Option<&Block>,
        span: Span,
        iteration: Option<Iteration>,
    ) -> Result<Item, ParseError> {
        if arms.is_empty() {
            return Err(self.fail(span, "if has no arm"));
        }
        if if_has_label(arms, else_body) {
            return Err(self.fail(span, "a label inside if is not in this slice"));
        }
        if iteration.is_none() && !if_has_transfer(arms, else_body) {
            return Ok(Item::Core(self.if_core(arms, else_body, span, false)?));
        }
        let line = self.line(span);
        let mut else_body_items = match else_body {
            Some(body) => self.branch_items(&body.stmts, iteration)?,
            None => Vec::new(),
        };
        for arm in arms.iter().rev() {
            let then_body = self.branch_items(&arm.body.stmts, iteration)?;
            let cond = core_truthy(self.expr(&arm.cond)?);
            else_body_items = vec![Item::If {
                cond,
                then_body,
                else_body: else_body_items,
                line,
            }];
        }
        else_body_items
            .pop()
            .ok_or_else(|| self.fail(span, "if has no arm"))
    }

    fn if_core(
        &mut self,
        arms: &[ast::IfArm],
        else_body: Option<&Block>,
        span: Span,
        in_loop: bool,
    ) -> Result<CoreStmt, ParseError> {
        let line = self.line(span);
        let mut else_branch = match else_body {
            Some(body) => {
                let (stmts, value) = self.straight(&body.stmts, in_loop)?;
                if value.is_some() {
                    return Err(self.fail(span, "return inside if is not a direct tail"));
                }
                stmts
            }
            None => Vec::new(),
        };
        for arm in arms.iter().rev() {
            let (then_branch, value) = self.straight(&arm.body.stmts, in_loop)?;
            if value.is_some() {
                return Err(self.fail(span, "return inside if is not a direct tail"));
            }
            else_branch = vec![CoreStmt::IfElse {
                condition: core_truthy(self.expr(&arm.cond)?),
                then_branch,
                else_branch,
                line,
            }];
        }
        else_branch
            .pop()
            .ok_or_else(|| self.fail(span, "if has no arm"))
    }

    fn while_stmt(
        &mut self,
        cond: &Expr,
        body: &Block,
        span: Span,
        enclosing_loop: bool,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let body_stmts = self.loop_body(body, span)?;
        let line = self.line(span);
        let stmt = CoreStmt::While {
            condition: core_truthy(self.expr(cond)?),
            body: body_stmts,
            line,
        };
        self.with_return_guard(vec![stmt], body, line, enclosing_loop)
    }

    fn repeat_stmt(
        &mut self,
        body: &Block,
        until: &Expr,
        span: Span,
        enclosing_loop: bool,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let body_stmts = self.loop_body(body, span)?;
        let line = self.line(span);
        let again = self.alloc_repeat_flag()?;
        let until_value = self.expr(until)?;
        // Core `while` tests its condition before the body and sends
        // `continue` there, so `until` cannot live in that condition: it
        // would run before the body locals exist, and a Core `continue`
        // would skip it. A `for` post is reached only after the body or a
        // `continue`, and a `break` in the body skips the post. The private
        // flag is a Core bool, not a Lua value.
        let stmt = CoreStmt::For {
            init: Box::new(let_expr(again, CoreExpr::Bool(true), line)),
            condition: CoreExpr::Var(again),
            post: Box::new(set_slot(
                again,
                CoreExpr::Not(Box::new(core_truthy(until_value))),
                line,
            )),
            body: body_stmts,
            line,
        };
        self.with_return_guard(vec![stmt], body, line, enclosing_loop)
    }

    fn numeric_for_stmts(
        &mut self,
        name: &Name,
        start: &Expr,
        limit: &Expr,
        step: Option<&Expr>,
        body: &Block,
        span: Span,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let body_stmts = self.loop_body(body, span)?;
        let line = self.line(span);
        let visible = self.slot(self.binding_for_index(name, body)?)?;
        if !self.dispatching {
            self.for_indexes.push(visible);
        }
        let hidden = self.alloc_nfor("index")?;
        let limit_slot = self.alloc_nfor("limit")?;
        let step_slot = self.alloc_nfor("step")?;
        // `expr` builds IR. The assigns below are the only runtime evaluation,
        // left to right, once per time this loop statement is reached.
        let start_expr = self.expr(start)?;
        let limit_expr = self.expr(limit)?;
        let step_expr = match step {
            Some(expr) => self.expr(expr)?,
            None => CoreExpr::Float(1.0),
        };
        let mut loop_body = vec![set_slot(visible, CoreExpr::Var(hidden), line)];
        loop_body.extend(body_stmts);
        let stmts = vec![
            set_slot(hidden, start_expr, line),
            set_slot(limit_slot, limit_expr, line),
            set_slot(step_slot, step_expr, line),
            CoreStmt::For {
                init: Box::new(CoreStmt::Noop { line }),
                condition: self.holds_call(hidden, limit_slot, step_slot, span)?,
                post: Box::new(set_slot(
                    hidden,
                    CoreExpr::Add(
                        Box::new(CoreExpr::Var(hidden)),
                        Box::new(CoreExpr::Var(step_slot)),
                    ),
                    line,
                )),
                body: loop_body,
                line,
            },
        ];
        Ok(stmts)
    }

    fn loop_body(&mut self, body: &Block, owner: Span) -> Result<Vec<CoreStmt>, ParseError> {
        self.push_scope(true);
        let stmts = if !self.block_has_goto(body, Some(owner)) {
            let (mut stmts, value) = self.straight(&body.stmts, true)?;
            debug_assert!(value.is_none());
            stmts.extend(self.pop_closes(self.line(owner))?);
            stmts
        } else {
            let line = self.line(owner);
            let state = self.alloc_private(&format!("$lua_iteration_state_{}", owner.start))?;
            let mut blocks = BlockBuf::new();
            self.walk_list(&body.stmts, &mut blocks, Some(Iteration { owner, state }))?;
            let chain = self.emit_dispatch(blocks, state)?;
            let mut stmts = vec![
                let_expr(state, CoreExpr::Int(1), line),
                dispatch_loop(state, vec![chain], line),
            ];
            // Break and outward goto leave this source loop from inside the
            // dispatcher. Close captured body locals before either Break.
            stmts.extend(self.pop_closes(line)?);
            stmts.push(CoreStmt::IfElse {
                condition: CoreExpr::Eq(
                    Box::new(CoreExpr::Var(state)),
                    Box::new(CoreExpr::Int(ITERATION_BREAK)),
                ),
                then_branch: vec![CoreStmt::Break { line }],
                else_branch: Vec::new(),
                line,
            });
            // A return or outward goto may have left the dispatcher directly, or
            // via a nested loop's guard. Leave the source loop before its post.
            if self.loop_can_exit_chunk_arm(body) {
                stmts.push(self.exit_propagation(line, true)?);
            }
            stmts
        };
        Ok(stmts)
    }

    fn loop_can_exit_chunk_arm(&self, body: &Block) -> bool {
        contains_return_block(body) || self.block_has_goto(body, None)
    }

    fn with_return_guard(
        &self,
        mut stmts: Vec<CoreStmt>,
        body: &Block,
        line: u32,
        enclosing_loop: bool,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        if self.loop_can_exit_chunk_arm(body) {
            stmts.push(self.exit_propagation(line, enclosing_loop)?);
        }
        Ok(stmts)
    }

    fn exit_propagation(&self, line: u32, enclosing_loop: bool) -> Result<CoreStmt, ParseError> {
        let Some(state) = self.state else {
            return Err(self.fail_line(line, "return leaves a loop without a dispatch state"));
        };
        // Break leaves the nearest source loop or iteration dispatcher.
        // In a chunk dispatch arm, Continue takes the pending transfer before
        // a later store can overwrite it.
        let leave = if enclosing_loop {
            CoreStmt::Break { line }
        } else {
            CoreStmt::Continue { line }
        };
        // 0 is a chunk return. A negative value is an outward goto whose arm
        // id is applied only when this state leaves the last source loop.
        // Both must leave before a later store in this arm replaces them.
        let pending_exit = CoreExpr::Not(Box::new(CoreExpr::Gt(
            Box::new(CoreExpr::Var(state)),
            Box::new(CoreExpr::Int(0)),
        )));
        Ok(CoreStmt::IfElse {
            condition: pending_exit,
            then_branch: vec![leave],
            else_branch: Vec::new(),
            line,
        })
    }

    fn loop_return(
        &mut self,
        values: &ast::ExprList,
        span: Span,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let expr = self.one_value(values, span)?;
        let line = self.line(span);
        let Some(result) = self.result else {
            return Err(self.fail(span, "return without a result slot"));
        };
        let Some(state) = self.state else {
            return Err(self.fail(span, "return leaves a loop without a dispatch state"));
        };
        // Exit the nearest Core loop; the guards skip each source loop's post.
        // Evaluate the result once, before recording the pending return.
        let mut stmts = vec![set_slot(result, expr, line)];
        stmts.extend(self.closes_from(0, line)?);
        stmts.push(set_slot(state, CoreExpr::Int(EXIT_STATE), line));
        stmts.push(CoreStmt::Break { line });
        Ok(stmts)
    }

    fn loop_goto(&mut self, label: usize, span: Span) -> Result<Vec<CoreStmt>, ParseError> {
        if self.label_loops[label].is_some() {
            return Err(self.fail(
                span,
                "goto targeting a different source loop is not in this slice",
            ));
        }
        let Some(state) = self.state else {
            return Err(self.fail(span, "goto leaves a loop without a dispatch state"));
        };
        // The arm id does not exist yet. The negative value is the resolver
        // label index, never 0 and never a positive arm id. Break skips this
        // loop's tail and post; the dispatch loop applies the finished map.
        let pending = self.pending_label_state(label, span)?;
        let line = self.line(span);
        self.pending_labels.push(label);
        let mut stmts = self.closes_leaving_label(label, line)?;
        stmts.push(set_slot(state, CoreExpr::Int(pending), line));
        stmts.push(CoreStmt::Break { line });
        Ok(stmts)
    }

    fn pending_label_state(&self, label: usize, span: Span) -> Result<i64, ParseError> {
        let index = i64::try_from(label)
            .ok()
            .and_then(|index| index.checked_add(1))
            .and_then(i64::checked_neg);
        index.ok_or_else(|| self.fail(span, "loop goto label index does not fit in a state"))
    }

    fn block_has_goto(&self, block: &Block, owner: Option<Span>) -> bool {
        block
            .stmts
            .iter()
            .any(|stmt| self.stmt_has_goto(stmt, owner))
    }

    fn stmt_has_goto(&self, stmt: &Stmt, owner: Option<Span>) -> bool {
        match stmt {
            Stmt::Goto { span, .. } => self
                .goto_target(*span)
                .is_ok_and(|label| self.label_loops[label] == owner),
            Stmt::Do { body, .. }
            | Stmt::While { body, .. }
            | Stmt::Repeat { body, .. }
            | Stmt::NumericFor { body, .. }
            | Stmt::GenericFor { body, .. } => self.block_has_goto(body, owner),
            Stmt::If {
                arms, else_body, ..
            } => {
                arms.iter().any(|arm| self.block_has_goto(&arm.body, owner))
                    || else_body
                        .as_ref()
                        .is_some_and(|body| self.block_has_goto(body, owner))
            }
            _ => false,
        }
    }

    fn resolve_pending_labels(&self, state: LocalSlot) -> Result<CoreStmt, ParseError> {
        let mut labels = self.pending_labels.clone();
        labels.sort_unstable();
        labels.dedup();
        let mut else_branch = Vec::new();
        for label in labels.into_iter().rev() {
            let arm = self.label_state_id(label)?;
            let span = self
                .resolution
                .labels
                .get(label)
                .map(|item| item.span)
                .unwrap_or(Span::new(0, 0));
            let pending = self.pending_label_state(label, span)?;
            else_branch = vec![CoreStmt::IfElse {
                condition: CoreExpr::Eq(
                    Box::new(CoreExpr::Var(state)),
                    Box::new(CoreExpr::Int(pending)),
                ),
                then_branch: vec![set_slot(state, CoreExpr::Int(arm), 1)],
                else_branch,
                line: 1,
            }];
        }
        Ok(CoreStmt::IfElse {
            condition: CoreExpr::Lt(Box::new(CoreExpr::Var(state)), Box::new(CoreExpr::Int(0))),
            then_branch: else_branch,
            else_branch: Vec::new(),
            line: 1,
        })
    }

    fn holds_call(
        &mut self,
        index: LocalSlot,
        limit: LocalSlot,
        step: LocalSlot,
        span: Span,
    ) -> Result<CoreExpr, ParseError> {
        let Some(resolver) = self.holds else {
            return Err(self.fail(span, "numeric for predicate is not bound"));
        };
        let signature = [TypeSchema::Float, TypeSchema::Float, TypeSchema::Float];
        let resolved = resolver
            .resolve(NUMERIC_FOR_HOLDS, &signature)
            .map_err(|error| self.fail(span, format!("numeric for predicate: {error}")))?;
        if resolved.return_type != TypeSchema::Bool
            || resolved.params.len() != signature.len()
            || resolved
                .params
                .iter()
                .any(|param| param.schema != TypeSchema::Float)
        {
            return Err(self.fail(
                span,
                "numeric for predicate signature is not three floats to bool",
            ));
        }
        self.builder
            .declare_function(NUMERIC_FOR_HOLDS, Some(signature.len() as u8))?;
        let index_fn = self
            .builder
            .function_index(NUMERIC_FOR_HOLDS)
            .ok_or_else(|| self.fail(span, "numeric for predicate was not declared"))?;
        Ok(CoreExpr::Call(
            index_fn,
            Vec::new(),
            vec![
                CoreExpr::Var(index),
                CoreExpr::Var(limit),
                CoreExpr::Var(step),
            ],
            Some(Box::new(resolved)),
            None,
        ))
    }

    fn straight(
        &mut self,
        stmts: &[Stmt],
        in_loop: bool,
    ) -> Result<(Vec<CoreStmt>, Option<CoreExpr>), ParseError> {
        let mut out = Vec::new();
        for (index, stmt) in stmts.iter().enumerate() {
            let last = index + 1 == stmts.len();
            match stmt {
                Stmt::Empty { .. } => {}
                Stmt::Return { values, span } => {
                    if in_loop && self.dispatching {
                        out.extend(self.loop_return(values, *span)?);
                        return Ok((out, None));
                    }
                    if !last || in_loop {
                        return Err(self.fail(*span, "early return needs dispatch"));
                    }
                    return Ok((out, Some(self.one_value(values, *span)?)));
                }
                Stmt::Do { body, .. } => {
                    self.push_scope(false);
                    let (inner, value) = self.straight(&body.stmts, in_loop)?;
                    let closes = self.pop_closes(self.line(body.span))?;
                    out.extend(inner);
                    out.extend(closes);
                    if value.is_some() {
                        if !last || in_loop {
                            return Err(self.fail(body.span, "early return needs dispatch"));
                        }
                        return Ok((out, value));
                    }
                }
                Stmt::Break { span } => {
                    if !in_loop {
                        return Err(self.fail(*span, "break outside a source loop"));
                    }
                    let line = self.line(*span);
                    out.extend(self.closes_through_loop(line)?);
                    out.push(CoreStmt::Break { line });
                }
                Stmt::Continue { span } => {
                    if !in_loop {
                        return Err(self.fail(*span, "continue outside a source loop"));
                    }
                    let line = self.line(*span);
                    out.extend(self.closes_through_loop(line)?);
                    out.push(CoreStmt::Continue { line });
                }
                Stmt::Goto { span, .. } => {
                    if !in_loop {
                        return Err(self.fail(*span, "goto or label in a direct statement"));
                    }
                    let label = self.goto_target(*span)?;
                    out.extend(self.loop_goto(label, *span)?);
                    return Ok((out, None));
                }
                Stmt::Label { .. } if in_loop => {}
                Stmt::Label { span, .. } => {
                    return Err(self.fail(*span, "goto or label in a direct statement"));
                }
                Stmt::While { cond, body, span } => {
                    out.extend(self.while_stmt(cond, body, *span, in_loop)?);
                }
                Stmt::Repeat { body, until, span } => {
                    out.extend(self.repeat_stmt(body, until, *span, in_loop)?);
                }
                Stmt::NumericFor {
                    name,
                    start,
                    limit,
                    step,
                    body,
                    span,
                } => {
                    let stmts =
                        self.numeric_for_stmts(name, start, limit, step.as_ref(), body, *span)?;
                    out.extend(self.with_return_guard(stmts, body, self.line(*span), in_loop)?);
                }
                other => out.push(self.straight_stmt(other, in_loop)?),
            }
        }
        Ok((out, None))
    }

    fn straight_stmt(&mut self, stmt: &Stmt, in_loop: bool) -> Result<CoreStmt, ParseError> {
        match stmt {
            Stmt::Local {
                names,
                values,
                span,
            } => self.local_stmt(names, values, *span),
            Stmt::Assign {
                targets,
                values,
                span,
            } => self.assign_stmt(targets, values, *span),
            Stmt::If {
                arms,
                else_body,
                span,
            } => self.if_core(arms, else_body.as_ref(), *span, in_loop),
            Stmt::LocalFunction {
                name,
                const_binding,
                func,
                span,
            } => self.local_function_stmt(name, *const_binding, func, *span),
            Stmt::Break { span } if in_loop => Ok(CoreStmt::Break {
                line: self.line(*span),
            }),
            Stmt::Continue { span } if in_loop => Ok(CoreStmt::Continue {
                line: self.line(*span),
            }),
            other => Err(self.fail(
                stmt_span(other),
                "statement is not in this chunk control slice",
            )),
        }
    }

    fn local_stmt(
        &mut self,
        names: &[ast::LocalName],
        values: &ast::ExprList,
        span: Span,
    ) -> Result<CoreStmt, ParseError> {
        if names.len() != 1 || values.exprs.len() != 1 {
            return Err(self.fail(span, "this slice lowers one local and one initializer"));
        }
        if names[0].const_binding {
            return Err(self.fail(span, "const locals are not in this slice"));
        }
        if let Some(alias) = self.link_alias_for_decl(&names[0].name).map(str::to_string) {
            self.declare_link(&alias, names[0].name.span)?;
            return Ok(CoreStmt::Noop {
                line: self.line(span),
            });
        }
        let init = self.expr(&values.exprs[0])?;
        let index = self.binding_for_local(&names[0].name, span)?;
        self.note_declared(index);
        self.note_callable(index, &values.exprs[0]);
        let slot = self.slot(index)?;
        let line = self.line(span);
        if self.dispatching {
            Ok(set_slot(slot, init, line))
        } else {
            Ok(let_expr(slot, init, line))
        }
    }

    fn assign_stmt(
        &mut self,
        targets: &[ast::AssignTarget],
        values: &ast::ExprList,
        span: Span,
    ) -> Result<CoreStmt, ParseError> {
        if targets.len() != 1 || values.exprs.len() != 1 {
            return Err(self.fail(span, "this slice lowers one assignment"));
        }
        let ast::AssignTarget::Name(name) = &targets[0] else {
            return Err(self.fail(span, "only a local name can be assigned in this slice"));
        };
        let expr = self.expr(&values.exprs[0])?;
        let index = self.binding_at(&name.bytes, name.span)?;
        if self.link_alias(index).is_some() {
            return Err(self.fail(span, "static link cannot be rebound in this slice"));
        }
        self.note_callable(index, &values.exprs[0]);
        let slot = self.assign_slot(index)?;
        Ok(set_slot(slot, expr, self.line(span)))
    }

    fn one_value(&mut self, values: &ast::ExprList, span: Span) -> Result<CoreExpr, ParseError> {
        if values.exprs.len() != 1 {
            return Err(self.fail(span, "this slice returns one value"));
        }
        self.expr(&values.exprs[0])
    }

    fn expr(&mut self, expr: &Expr) -> Result<CoreExpr, ParseError> {
        match expr {
            Expr::Bool { value, .. } => Ok(CoreExpr::Bool(*value)),
            Expr::Number { raw, kind, span } => self.number(raw, *kind, *span),
            Expr::Name { name, .. } => {
                let index = self.binding_at(&name.bytes, name.span)?;
                if self.link_alias(index).is_some() {
                    return Err(
                        self.fail(name.span, "static link is only a direct call in this slice")
                    );
                }
                self.read_local(index)
            }
            Expr::Paren { inner, .. } => self.expr(inner),
            Expr::Unary { op, expr, span } => {
                let inner = Box::new(self.expr(expr)?);
                match op {
                    UnOp::Not | UnOp::Bang => Ok(CoreExpr::Not(Box::new(core_truthy(*inner)))),
                    UnOp::Neg => Ok(CoreExpr::Neg(inner)),
                    _ => Err(self.fail(*span, "unary operator is not in this slice")),
                }
            }
            Expr::Binary {
                op,
                left,
                right,
                span,
            } => {
                let lhs = self.expr(left)?;
                let rhs = self.expr(right)?;
                self.bin(*op, lhs, rhs, *span)
            }
            Expr::BinaryChain { base, steps, span } => {
                let mut acc = self.expr(base)?;
                for step in steps {
                    let rhs = self.expr(&step.expr)?;
                    acc = self.bin(step.op, acc, rhs, *span)?;
                }
                Ok(acc)
            }
            Expr::SuffixChain { base, steps, span } => {
                if let Some(call) = self.try_local_call(base, steps)? {
                    return Ok(call);
                }
                self.direct_link_call(base, steps, *span)
            }
            Expr::Function { body, .. } => self.lower_function(body),
            other => Err(self.fail(expr_span(other), "expression is not in this slice")),
        }
    }

    fn direct_link_call(
        &mut self,
        base: &Expr,
        steps: &[ast::Suffix],
        span: Span,
    ) -> Result<CoreExpr, ParseError> {
        let Expr::Name { name, .. } = base else {
            return Err(self.fail(span, "expression is not in this slice"));
        };
        let [
            ast::Suffix::Call {
                args: ast::Args::List(list),
                nav: false,
                ..
            },
        ] = steps
        else {
            return Err(self.fail(span, "expression is not in this slice"));
        };
        if !list.exprs.is_empty() {
            return Err(self.fail(span, "expression is not in this slice"));
        }
        let index = self.binding_at(&name.bytes, name.span)?;
        let Some(alias) = self.link_alias(index).map(str::to_string) else {
            return Err(self.fail(span, "expression is not in this slice"));
        };
        let func = self.declare_link(&alias, name.span)?;
        Ok(CoreExpr::Call(func, Vec::new(), Vec::new(), None, None))
    }

    fn link_alias(&self, index: usize) -> Option<&str> {
        self.link_by_binding.get(index)?.as_deref()
    }

    fn link_alias_for_decl(&self, name: &Name) -> Option<&str> {
        let index = self
            .resolution
            .bindings
            .iter()
            .position(|binding| binding.function_id == 0 && binding.span == name.span)?;
        self.link_alias(index)
    }

    fn declare_link(&mut self, alias: &str, span: Span) -> Result<u16, ParseError> {
        if let Some(index) = self.builder.function_index(alias) {
            return Ok(index);
        }
        self.builder
            .declare_function(alias, Some(0))
            .map_err(|error| self.fail(span, error.message))?;
        self.externs.push(alias.to_string());
        self.builder
            .function_index(alias)
            .ok_or_else(|| self.fail(span, "static link was not declared"))
    }

    fn bin(
        &self,
        op: BinOp,
        lhs: CoreExpr,
        rhs: CoreExpr,
        span: Span,
    ) -> Result<CoreExpr, ParseError> {
        let lhs = Box::new(lhs);
        let rhs = Box::new(rhs);
        match op {
            BinOp::Add => Ok(CoreExpr::Add(lhs, rhs)),
            BinOp::Sub => Ok(CoreExpr::Sub(lhs, rhs)),
            BinOp::Mul => Ok(CoreExpr::Mul(lhs, rhs)),
            BinOp::Eq => Ok(CoreExpr::Eq(lhs, rhs)),
            BinOp::Lt => Ok(CoreExpr::Lt(lhs, rhs)),
            BinOp::Gt => Ok(CoreExpr::Gt(lhs, rhs)),
            BinOp::Ne => Ok(CoreExpr::Not(Box::new(CoreExpr::Eq(lhs, rhs)))),
            _ => Err(self.fail(span, "operator is not in this slice")),
        }
    }

    fn number(&self, raw: &str, kind: NumberKind, span: Span) -> Result<CoreExpr, ParseError> {
        match kind {
            NumberKind::Integer | NumberKind::Float => {}
            _ => return Err(self.fail(span, "only decimal binary64 literals are in this slice")),
        }
        let value = raw
            .parse::<f64>()
            .map_err(|_| self.fail(span, format!("not a binary64 literal: {raw}")))?;
        if !value.is_finite() {
            return Err(self.fail(span, "non-finite number is not in this slice"));
        }
        Ok(CoreExpr::Float(value))
    }

    fn emit_dispatch(
        &mut self,
        mut blocks: BlockBuf,
        state: LocalSlot,
    ) -> Result<CoreStmt, ParseError> {
        blocks.finish();
        for (index, block) in blocks.finished.iter().enumerate() {
            if let Some(label) = block.label {
                self.label_state[label] = Some(self.state_id_of(index));
            }
        }
        let mut arms = Vec::with_capacity(blocks.finished.len());
        for (index, block) in blocks.finished.iter().enumerate() {
            let mut body = self.emit_items(&block.items, state)?;
            body.extend(self.emit_exit(&block.exit, index, blocks.finished.len(), state)?);
            arms.push((self.state_id_of(index), body));
        }
        Ok(dispatch_chain(state, arms))
    }

    fn emit_items(
        &mut self,
        items: &[Item],
        state: LocalSlot,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let mut out = Vec::new();
        for item in items {
            out.extend(self.emit_item(item, state)?);
        }
        Ok(out)
    }

    fn emit_item(&mut self, item: &Item, state: LocalSlot) -> Result<Vec<CoreStmt>, ParseError> {
        match item {
            Item::Core(stmt) => Ok(vec![stmt.clone()]),
            Item::If {
                cond,
                then_body,
                else_body,
                line,
            } => Ok(vec![CoreStmt::IfElse {
                condition: cond.clone(),
                then_branch: self.emit_items(then_body, state)?,
                else_branch: self.emit_items(else_body, state)?,
                line: *line,
            }]),
            Item::Goto {
                label,
                line,
                closes,
            } => {
                let mut stmts = closes.clone();
                stmts.extend(transfer(state, self.label_state_id(*label)?, *line));
                Ok(stmts)
            }
            Item::Return { expr, line, closes } => {
                self.return_transfer(state, expr.clone(), *line, closes.clone())
            }
        }
    }

    fn emit_exit(
        &mut self,
        exit: &Exit,
        index: usize,
        len: usize,
        state: LocalSlot,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        match exit {
            Exit::Fallthrough => {
                let next = if index + 1 < len {
                    self.state_id_of(index + 1)
                } else {
                    EXIT_STATE
                };
                Ok(transfer(state, next, 1))
            }
            Exit::Goto { label, line } => Ok(transfer(state, self.label_state_id(*label)?, *line)),
            Exit::Return { expr, line, closes } => {
                self.return_transfer(state, expr.clone(), *line, closes.clone())
            }
            Exit::Stop => Ok(transfer(state, EXIT_STATE, 1)),
        }
    }

    fn return_transfer(
        &mut self,
        state: LocalSlot,
        expr: CoreExpr,
        line: u32,
        closes: Vec<CoreStmt>,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let Some(result) = self.result else {
            return Err(self.fail_line(line, "return without a result slot"));
        };
        let mut stmts = vec![set_slot(result, expr, line)];
        stmts.extend(closes);
        stmts.extend(transfer(state, EXIT_STATE, line));
        Ok(stmts)
    }

    fn label_state_id(&self, label: usize) -> Result<i64, ParseError> {
        self.label_state
            .get(label)
            .copied()
            .flatten()
            .ok_or_else(|| {
                self.fail_line(
                    1,
                    format!("label {label} was not placed in a dispatch block"),
                )
            })
    }

    fn binding_for_local(&self, name: &Name, stmt_span: Span) -> Result<usize, ParseError> {
        self.resolution
            .bindings
            .iter()
            .position(|binding| {
                binding.function_id == self.function_id
                    && binding.name == name.bytes
                    && binding.visible_from == stmt_span.end
            })
            .ok_or_else(|| self.fail(name.span, "local has no resolver binding"))
    }

    fn binding_for_index(&self, name: &Name, body: &Block) -> Result<usize, ParseError> {
        self.resolution
            .bindings
            .iter()
            .position(|binding| {
                binding.function_id == self.function_id
                    && binding.name == name.bytes
                    && binding.visible_from == body.span.start
            })
            .ok_or_else(|| self.fail(name.span, "numeric for index has no resolver binding"))
    }

    fn binding_at(&self, name: &[u8], span: Span) -> Result<usize, ParseError> {
        let mut best: Option<(usize, u32)> = None;
        for (index, binding) in self.resolution.bindings.iter().enumerate() {
            if binding.name != name {
                continue;
            }
            if span.start < binding.visible_from || span.start >= binding.visible_to {
                continue;
            }
            if best.is_none_or(|(_, from)| binding.visible_from >= from) {
                best = Some((index, binding.visible_from));
            }
        }
        best.map(|(index, _)| index).ok_or_else(|| {
            self.fail(
                span,
                format!("unresolved local {}", String::from_utf8_lossy(name)),
            )
        })
    }

    fn slot(&mut self, index: usize) -> Result<LocalSlot, ParseError> {
        if let Some(slot) = self.slots[index] {
            return Ok(slot);
        }
        let name = format!("$binding_{index}");
        let slot = self.alloc_private(&name)?;
        self.slots[index] = Some(slot);
        Ok(slot)
    }

    fn alloc_private(&mut self, name: &str) -> Result<LocalSlot, ParseError> {
        self.builder.alloc_local_named(name)
    }

    fn alloc_repeat_flag(&mut self) -> Result<LocalSlot, ParseError> {
        let name = format!("$lua_repeat_again_{}", self.repeat_flags);
        self.repeat_flags += 1;
        self.alloc_private(&name)
    }

    fn alloc_nfor(&mut self, role: &str) -> Result<LocalSlot, ParseError> {
        let name = format!("$lua_nfor_{role}_{}", self.nfor_ordinal);
        self.nfor_ordinal += 1;
        let slot = self.alloc_private(&name)?;
        self.nfor_slots.push(slot);
        Ok(slot)
    }

    fn goto_target(&self, span: Span) -> Result<usize, ParseError> {
        let goto = self
            .resolution
            .gotos
            .iter()
            .find(|goto| goto.span == span)
            .ok_or_else(|| self.fail(span, "goto has no resolver record"))?;
        goto.target
            .ok_or_else(|| self.fail(span, "goto has no resolved target"))
    }

    fn label_index(&self, name: &Name) -> Result<usize, ParseError> {
        self.resolution
            .labels
            .iter()
            .position(|label| label.span == name.span)
            .ok_or_else(|| self.fail(name.span, "label has no resolver record"))
    }

    fn line(&self, span: Span) -> u32 {
        u32::try_from(line_of(self.source, span)).unwrap_or(u32::MAX)
    }

    fn fail(&self, span: Span, message: impl Into<String>) -> ParseError {
        ParseError::at_line(self.line(span) as usize, message.into())
    }

    fn fail_line(&self, line: u32, message: impl Into<String>) -> ParseError {
        ParseError::at_line(line as usize, message.into())
    }

    fn push_scope(&mut self, is_loop: bool) {
        self.scopes.push(Scope {
            bindings: Vec::new(),
            is_loop,
        });
    }

    fn note_declared(&mut self, binding: usize) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.bindings.push(binding);
        }
    }

    fn note_callable(&mut self, index: usize, expr: &Expr) {
        self.callable[index] = self.expr_is_callable(expr);
    }

    fn expr_is_callable(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Function { .. } => true,
            Expr::Name { name, .. } => self
                .binding_at(&name.bytes, name.span)
                .ok()
                .is_some_and(|index| self.callable[index]),
            Expr::SuffixChain { base, steps, .. } => self.call_yields_callable(base, steps),
            _ => false,
        }
    }

    fn call_yields_callable(&self, base: &Expr, steps: &[ast::Suffix]) -> bool {
        let [
            ast::Suffix::Call {
                args: Args::List(list),
                ..
            },
        ] = steps
        else {
            return false;
        };
        list.exprs.is_empty() && self.expr_is_callable(base)
    }

    fn pop_closes(&mut self, line: u32) -> Result<Vec<CoreStmt>, ParseError> {
        let depth = self.scopes.len().saturating_sub(1);
        let stmts = self.closes_from(depth, line)?;
        self.scopes.pop();
        Ok(stmts)
    }

    fn closes_through_loop(&mut self, line: u32) -> Result<Vec<CoreStmt>, ParseError> {
        let mut depth = 0;
        for (index, scope) in self.scopes.iter().enumerate().rev() {
            depth = index;
            if scope.is_loop {
                break;
            }
        }
        self.closes_from(depth, line)
    }

    fn closes_leaving_label(
        &mut self,
        label: usize,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let Some(depth) = self.label_scope_depth.get(label).copied().flatten() else {
            return Err(self.fail_line(line, "label has no scope depth"));
        };
        if depth > self.scopes.len() {
            return Err(self.fail_line(line, "goto enters a local scope"));
        }
        self.closes_from(depth, line)
    }

    fn goto_item(&mut self, label: usize, line: u32) -> Result<Item, ParseError> {
        Ok(Item::Goto {
            label,
            line,
            closes: self.closes_leaving_label(label, line)?,
        })
    }

    fn return_item(&mut self, values: &ast::ExprList, span: Span) -> Result<Item, ParseError> {
        let line = self.line(span);
        let expr = self.one_value(values, span)?;
        Ok(Item::Return {
            expr,
            line,
            closes: self.closes_from(0, line)?,
        })
    }

    fn closes_from(&mut self, depth: usize, line: u32) -> Result<Vec<CoreStmt>, ParseError> {
        let mut slots = Vec::new();
        for scope in self.scopes.iter().skip(depth).rev() {
            for binding in scope.bindings.iter().rev() {
                if !self.captured[*binding] {
                    continue;
                }
                let Some(slot) = self.slots[*binding] else {
                    continue;
                };
                slots.push(slot);
            }
        }
        let mut stmts = Vec::new();
        for slot in slots {
            stmts.push(self.close_stmt(slot, line)?);
        }
        Ok(stmts)
    }

    fn read_local(&mut self, index: usize) -> Result<CoreExpr, ParseError> {
        if self.resolution.bindings[index].function_id != self.function_id {
            let target = self.capture_target(index)?;
            return Ok(CoreExpr::BorrowMut(Box::new(CoreExpr::Var(target))));
        }
        let slot = self.slot(index)?;
        Ok(CoreExpr::Var(slot))
    }

    fn assign_slot(&mut self, index: usize) -> Result<LocalSlot, ParseError> {
        if self.resolution.bindings[index].function_id != self.function_id {
            self.capture_target(index)
        } else {
            self.slot(index)
        }
    }

    fn callee_slot(&mut self, index: usize) -> Result<LocalSlot, ParseError> {
        if self.resolution.bindings[index].function_id != self.function_id {
            self.capture_target(index)
        } else {
            self.slot(index)
        }
    }

    fn capture_target(&mut self, binding: usize) -> Result<LocalSlot, ParseError> {
        if let Some(pairs) = self.captures.get(&self.function_id) {
            if let Some((_, _, target)) = pairs.iter().find(|(index, _, _)| *index == binding) {
                return Ok(*target);
            }
        }
        let source = self.slot(binding)?;
        let target = self.alloc_private(&format!(
            "$upvalue_{}_{binding}_{}",
            self.function_id, self.upvalue_seq
        ))?;
        self.upvalue_seq += 1;
        self.captures
            .entry(self.function_id)
            .or_default()
            .push((binding, source, target));
        self.captured[binding] = true;
        Ok(target)
    }

    fn close_scratch(&mut self) -> Result<LocalSlot, ParseError> {
        if let Some(slot) = self.close_scratch {
            return Ok(slot);
        }
        let slot = self.alloc_private("$upvalue_close")?;
        self.close_scratch = Some(slot);
        Ok(slot)
    }

    fn close_stmt(&mut self, slot: LocalSlot, line: u32) -> Result<CoreStmt, ParseError> {
        let scratch = self.close_scratch()?;
        // MoveVar is remapped by slot compaction and lowers to ldloc + DetachLocal.
        // A raw slot integer would keep the pre-compaction index.
        Ok(let_expr(scratch, CoreExpr::MoveVar(slot), line))
    }

    fn try_local_call(
        &mut self,
        base: &Expr,
        steps: &[ast::Suffix],
    ) -> Result<Option<CoreExpr>, ParseError> {
        let Expr::Name { name, .. } = base else {
            return Ok(None);
        };
        let [ast::Suffix::Call { args, .. }] = steps else {
            return Ok(None);
        };
        let Args::List(list) = args else {
            return Ok(None);
        };
        if !list.exprs.is_empty() {
            return Ok(None);
        }
        let Ok(index) = self.binding_at(&name.bytes, name.span) else {
            return Ok(None);
        };
        if self.link_alias(index).is_some() || !self.callable[index] {
            return Ok(None);
        }
        let slot = self.callee_slot(index)?;
        Ok(Some(CoreExpr::LocalCall(
            slot,
            Vec::new(),
            Vec::new(),
            None,
        )))
    }

    fn local_function_stmt(
        &mut self,
        name: &Name,
        const_binding: bool,
        func: &FuncBody,
        span: Span,
    ) -> Result<CoreStmt, ParseError> {
        if const_binding {
            return Err(self.fail(span, "const locals are not in this slice"));
        }
        let closure = self.lower_function(func)?;
        let index = self.binding_for_function(name)?;
        self.callable[index] = true;
        self.note_declared(index);
        let slot = self.slot(index)?;
        let line = self.line(span);
        if self.dispatching {
            Ok(set_slot(slot, closure, line))
        } else {
            Ok(let_expr(slot, closure, line))
        }
    }

    fn binding_for_function(&self, name: &Name) -> Result<usize, ParseError> {
        self.resolution
            .bindings
            .iter()
            .position(|binding| {
                binding.function_id == self.function_id
                    && binding.name == name.bytes
                    && binding.span == name.span
            })
            .ok_or_else(|| self.fail(name.span, "function has no resolver binding"))
    }

    fn lower_function(&mut self, func: &FuncBody) -> Result<CoreExpr, ParseError> {
        if func.vararg || func.self_param || !func.params.is_empty() {
            return Err(self.fail(func.span, "function parameters are not in this slice"));
        }
        // A nested function must not close the caller's scopes. Those slots
        // belong to the enclosing frame.
        let saved_scopes = std::mem::take(&mut self.scopes);
        let lowered = self.lower_function_body(func);
        self.scopes = saved_scopes;
        lowered
    }

    fn lower_function_body(&mut self, func: &FuncBody) -> Result<CoreExpr, ParseError> {
        let saved_dispatching = self.dispatching;
        let saved_state = self.state;
        let saved_result = self.result;
        let saved_function = self.function_id;
        let depth = saved_function + 1;
        self.function_id = depth;
        self.dispatching = false;
        self.state = None;
        self.result = None;
        let body = if contains_goto(&func.body) || has_early_return(&func.body.stmts) {
            self.lower_function_dispatch(func)?
        } else {
            self.lower_function_direct(func)?
        };
        let captures = self.captures.remove(&depth).unwrap_or_default();
        let capture_copies = captures
            .iter()
            .map(|(_, source, target)| (*source, *target))
            .collect();
        let body = self.anchor_captures(&captures, body, self.line(func.span))?;
        self.function_id = saved_function;
        self.dispatching = saved_dispatching;
        self.state = saved_state;
        self.result = saved_result;
        Ok(CoreExpr::Closure(ClosureExpr {
            param_slots: Vec::new(),
            capture_copies,
            body: Box::new(body),
        }))
    }

    fn lower_function_direct(&mut self, func: &FuncBody) -> Result<CoreExpr, ParseError> {
        self.push_scope(false);
        let (mut stmts, value) = self.straight(&func.body.stmts, false)?;
        let line = self.line(func.span);
        let closes = self.pop_closes(line)?;
        let expr = value.unwrap_or(CoreExpr::Null);
        let result = self.alloc_private(&format!("$lua_fn_value_{}", self.function_id))?;
        stmts.push(let_expr(result, expr, line));
        stmts.extend(closes);
        self.clear_returned_frame(&mut stmts, line);
        Ok(CoreExpr::Block {
            stmts,
            expr: Box::new(CoreExpr::Var(result)),
        })
    }

    fn lower_function_dispatch(&mut self, func: &FuncBody) -> Result<CoreExpr, ParseError> {
        self.dispatching = true;
        self.push_scope(false);
        let line = self.line(func.span);
        let state = self.alloc_private(&format!("$lua_fn_state_{}", self.function_id))?;
        self.state = Some(state);
        let result = self.alloc_private(&format!("$lua_fn_result_{}", self.function_id))?;
        self.result = Some(result);
        let mut blocks = BlockBuf::new();
        self.walk_list(&func.body.stmts, &mut blocks, None)?;
        let chain = self.emit_dispatch(blocks, state)?;
        let closes = self.pop_closes(line)?;
        let mut stmts = Vec::new();
        for (index, slot) in self.slots.iter().enumerate() {
            let Some(slot) = *slot else {
                continue;
            };
            if self
                .resolution
                .bindings
                .get(index)
                .is_some_and(|binding| binding.function_id == self.function_id)
            {
                stmts.push(let_expr(slot, CoreExpr::Null, line));
            }
        }
        stmts.push(let_expr(state, CoreExpr::Int(1), line));
        stmts.push(let_expr(result, CoreExpr::Null, line));
        stmts.push(dispatch_loop(state, vec![chain], line));
        stmts.extend(closes);
        self.clear_returned_frame(&mut stmts, line);
        Ok(CoreExpr::Block {
            stmts,
            expr: Box::new(CoreExpr::Var(result)),
        })
    }

    fn clear_returned_frame(&self, stmts: &mut Vec<CoreStmt>, line: u32) {
        // Return closes with DetachLocal, then the frame still stores Null into
        // each captured slot. That store updates an open cell. After DetachLocal
        // it only clears the slot, so the closed cell keeps the value from
        // before the return.
        for (index, slot) in self.slots.iter().enumerate() {
            let Some(slot) = *slot else {
                continue;
            };
            if self.result == Some(slot) || self.state == Some(slot) {
                continue;
            }
            if !self.captured.get(index).copied().unwrap_or(false) {
                continue;
            }
            if self
                .resolution
                .bindings
                .get(index)
                .is_some_and(|binding| binding.function_id == self.function_id)
            {
                stmts.push(let_expr(slot, CoreExpr::Null, line));
            }
        }
    }

    fn anchor_captures(
        &mut self,
        captures: &[(usize, LocalSlot, LocalSlot)],
        body: CoreExpr,
        line: u32,
    ) -> Result<CoreExpr, ParseError> {
        if captures.is_empty() {
            return Ok(body);
        }
        let mut stmts = Vec::new();
        for (_, _, target) in captures {
            let anchor = self.alloc_private(&format!("$upvalue_anchor_{target}"))?;
            stmts.push(let_expr(
                anchor,
                CoreExpr::BorrowMut(Box::new(CoreExpr::Var(*target))),
                line,
            ));
        }
        match body {
            CoreExpr::Block {
                stmts: mut inner,
                expr,
            } => {
                stmts.append(&mut inner);
                Ok(CoreExpr::Block { stmts, expr })
            }
            other => Ok(CoreExpr::Block {
                stmts,
                expr: Box::new(other),
            }),
        }
    }
}

impl BlockBuf {
    fn new() -> Self {
        Self {
            finished: Vec::new(),
            current: Vec::new(),
            current_label: None,
        }
    }

    fn split_label(&mut self, index: usize) {
        if self.current.is_empty() && self.current_label.is_none() {
            self.current_label = Some(index);
            return;
        }
        self.flush(Exit::Fallthrough);
        self.current_label = Some(index);
    }

    fn flush(&mut self, exit: Exit) {
        self.finished.push(BuiltBlock {
            label: self.current_label.take(),
            items: std::mem::take(&mut self.current),
            exit,
        });
    }

    fn finish(&mut self) {
        if self.current.is_empty() && self.current_label.is_none() {
            if self.finished.is_empty() {
                self.flush(Exit::Stop);
            }
            return;
        }
        self.flush(Exit::Stop);
    }
}

fn transfer(state: LocalSlot, target: i64, line: u32) -> Vec<CoreStmt> {
    vec![
        set_slot(state, CoreExpr::Int(target), line),
        CoreStmt::Continue { line },
    ]
}

fn dispatch_loop(state: LocalSlot, body: Vec<CoreStmt>, line: u32) -> CoreStmt {
    CoreStmt::While {
        condition: CoreExpr::Not(Box::new(CoreExpr::Eq(
            Box::new(CoreExpr::Var(state)),
            Box::new(CoreExpr::Int(EXIT_STATE)),
        ))),
        body,
        line,
    }
}

fn dispatch_chain(state: LocalSlot, arms: Vec<(i64, Vec<CoreStmt>)>) -> CoreStmt {
    let mut pending = vec![CoreStmt::Break { line: 1 }];
    for (state_id, body) in arms.into_iter().rev() {
        pending = vec![CoreStmt::IfElse {
            condition: CoreExpr::Eq(
                Box::new(CoreExpr::Var(state)),
                Box::new(CoreExpr::Int(state_id)),
            ),
            then_branch: body,
            else_branch: pending,
            line: 1,
        }];
    }
    pending
        .pop()
        .expect("dispatch chain includes the unknown-state break")
}

fn core_truthy(value: CoreExpr) -> CoreExpr {
    // Core equality keeps bool and float apart, so this matches only `false`.
    // `0` and every other number stay truthy. The value expression is used once.
    CoreExpr::Not(Box::new(CoreExpr::Eq(
        Box::new(value),
        Box::new(CoreExpr::Bool(false)),
    )))
}

fn let_expr(slot: LocalSlot, expr: CoreExpr, line: u32) -> CoreStmt {
    CoreStmt::Let {
        index: slot,
        declared_schema: None,
        expr,
        line,
    }
}

fn let_float(slot: LocalSlot, expr: CoreExpr, line: u32) -> CoreStmt {
    CoreStmt::Let {
        index: slot,
        declared_schema: Some(TypeSchema::Float),
        expr,
        line,
    }
}

fn set_slot(slot: LocalSlot, expr: CoreExpr, line: u32) -> CoreStmt {
    CoreStmt::Assign {
        kind: AssignmentKind::Set,
        index: slot,
        expr,
        line,
    }
}

fn label_scope_depths(chunk: &Chunk, resolution: &Resolution) -> Vec<Option<usize>> {
    let mut depths = vec![None; resolution.labels.len()];
    // `lower_dispatch` pushes the chunk scope before walking, so a label in
    // the chunk body is depth 1. Nested `do` and loop bodies add one. A
    // function starts its own stack at that same depth.
    walk_label_depth(&chunk.body, resolution, &mut depths, 1);
    depths
}

fn walk_label_depth(
    block: &Block,
    resolution: &Resolution,
    depths: &mut [Option<usize>],
    depth: usize,
) {
    for stmt in &block.stmts {
        match stmt {
            Stmt::Do { body, .. } => walk_label_depth(body, resolution, depths, depth + 1),
            Stmt::While { cond, body, .. } => {
                walk_expr_label_depth(cond, resolution, depths);
                walk_label_depth(body, resolution, depths, depth + 1);
            }
            Stmt::Repeat { body, until, .. } => {
                walk_label_depth(body, resolution, depths, depth + 1);
                walk_expr_label_depth(until, resolution, depths);
            }
            Stmt::If {
                arms, else_body, ..
            } => {
                for arm in arms {
                    walk_expr_label_depth(&arm.cond, resolution, depths);
                    // `if` arms do not push a close scope. Locals there stay
                    // in the enclosing scope, matching `branch_items`.
                    walk_label_depth(&arm.body, resolution, depths, depth);
                }
                if let Some(body) = else_body {
                    walk_label_depth(body, resolution, depths, depth);
                }
            }
            Stmt::NumericFor {
                start,
                limit,
                step,
                body,
                ..
            } => {
                walk_expr_label_depth(start, resolution, depths);
                walk_expr_label_depth(limit, resolution, depths);
                if let Some(step) = step {
                    walk_expr_label_depth(step, resolution, depths);
                }
                walk_label_depth(body, resolution, depths, depth + 1);
            }
            Stmt::GenericFor { iters, body, .. } => {
                walk_expr_list_label_depth(iters, resolution, depths);
                walk_label_depth(body, resolution, depths, depth + 1);
            }
            Stmt::Local { values, .. } => walk_expr_list_label_depth(values, resolution, depths),
            Stmt::Assign {
                targets, values, ..
            } => {
                for target in targets {
                    match target {
                        ast::AssignTarget::Name(_) => {}
                        ast::AssignTarget::Index { table, key, .. } => {
                            walk_expr_label_depth(table, resolution, depths);
                            walk_expr_label_depth(key, resolution, depths);
                        }
                        ast::AssignTarget::Field { table, .. } => {
                            walk_expr_label_depth(table, resolution, depths);
                        }
                    }
                }
                walk_expr_list_label_depth(values, resolution, depths);
            }
            Stmt::CompoundAssign { target, value, .. } => {
                match target {
                    ast::AssignTarget::Name(_) => {}
                    ast::AssignTarget::Index { table, key, .. } => {
                        walk_expr_label_depth(table, resolution, depths);
                        walk_expr_label_depth(key, resolution, depths);
                    }
                    ast::AssignTarget::Field { table, .. } => {
                        walk_expr_label_depth(table, resolution, depths);
                    }
                }
                walk_expr_label_depth(value, resolution, depths);
            }
            Stmt::Call { call, .. } => walk_expr_label_depth(call, resolution, depths),
            Stmt::Function { body, .. } => walk_label_depth(&body.body, resolution, depths, 1),
            Stmt::LocalFunction { func, .. } => walk_label_depth(&func.body, resolution, depths, 1),
            Stmt::Label { name, .. } => {
                if let Some(index) = resolution
                    .labels
                    .iter()
                    .position(|label| label.span == name.span)
                {
                    depths[index] = Some(depth);
                }
            }
            Stmt::Return { values, .. } => walk_expr_list_label_depth(values, resolution, depths),
            Stmt::Empty { .. } | Stmt::Goto { .. } | Stmt::Break { .. } | Stmt::Continue { .. } => {
            }
        }
    }
}

fn walk_expr_list_label_depth(
    list: &ast::ExprList,
    resolution: &Resolution,
    depths: &mut [Option<usize>],
) {
    for expr in &list.exprs {
        walk_expr_label_depth(expr, resolution, depths);
    }
}

fn walk_expr_label_depth(expr: &Expr, resolution: &Resolution, depths: &mut [Option<usize>]) {
    match expr {
        Expr::Nil { .. }
        | Expr::Bool { .. }
        | Expr::Number { .. }
        | Expr::String { .. }
        | Expr::Vararg { .. }
        | Expr::Name { .. } => {}
        Expr::Paren { inner, .. } | Expr::Unary { expr: inner, .. } => {
            walk_expr_label_depth(inner, resolution, depths);
        }
        Expr::Binary { left, right, .. } => {
            walk_expr_label_depth(left, resolution, depths);
            walk_expr_label_depth(right, resolution, depths);
        }
        Expr::BinaryChain { base, steps, .. } => {
            walk_expr_label_depth(base, resolution, depths);
            for step in steps {
                walk_expr_label_depth(&step.expr, resolution, depths);
            }
        }
        Expr::Ternary {
            cond,
            then_expr,
            else_expr,
            ..
        } => {
            walk_expr_label_depth(cond, resolution, depths);
            walk_expr_label_depth(then_expr, resolution, depths);
            walk_expr_label_depth(else_expr, resolution, depths);
        }
        Expr::SuffixChain { base, steps, .. } => {
            walk_expr_label_depth(base, resolution, depths);
            for step in steps {
                match step {
                    ast::Suffix::Field { .. } => {}
                    ast::Suffix::Index { key, .. } => {
                        walk_expr_label_depth(key, resolution, depths);
                    }
                    ast::Suffix::Call { args, .. } => {
                        walk_args_label_depth(args, resolution, depths)
                    }
                    ast::Suffix::Method { args, .. } => {
                        walk_args_label_depth(args, resolution, depths);
                    }
                }
            }
        }
        Expr::Function { body, .. } => walk_label_depth(&body.body, resolution, depths, 1),
        Expr::ShortFunction { body, .. } => match body.as_ref() {
            ast::ShortBody::Expr(expr) => walk_expr_label_depth(expr, resolution, depths),
            ast::ShortBody::Block(block) => walk_label_depth(block, resolution, depths, 1),
        },
        Expr::Table { fields, .. } => {
            for field in fields {
                match field {
                    ast::Field::Index { key, value, .. } => {
                        walk_expr_label_depth(key, resolution, depths);
                        walk_expr_label_depth(value, resolution, depths);
                    }
                    ast::Field::Name { value, .. } | ast::Field::Item { value, .. } => {
                        walk_expr_label_depth(value, resolution, depths);
                    }
                }
            }
        }
    }
}

fn walk_args_label_depth(args: &ast::Args, resolution: &Resolution, depths: &mut [Option<usize>]) {
    match args {
        ast::Args::List(list) => walk_expr_list_label_depth(list, resolution, depths),
        ast::Args::String { .. } => {}
        ast::Args::Table { fields, .. } => {
            for field in fields {
                match field {
                    ast::Field::Index { key, value, .. } => {
                        walk_expr_label_depth(key, resolution, depths);
                        walk_expr_label_depth(value, resolution, depths);
                    }
                    ast::Field::Name { value, .. } | ast::Field::Item { value, .. } => {
                        walk_expr_label_depth(value, resolution, depths);
                    }
                }
            }
        }
    }
}

fn needs_dispatch(chunk: &Chunk) -> bool {
    contains_goto(&chunk.body) || has_early_return(&chunk.body.stmts)
}

fn has_early_return(stmts: &[Stmt]) -> bool {
    if stmts.is_empty() {
        return false;
    }
    let last = stmts.len() - 1;
    if stmts[..last].iter().any(contains_return_stmt) {
        return true;
    }
    match &stmts[last] {
        Stmt::Return { .. } => false,
        Stmt::Do { body, .. } => has_early_return(&body.stmts),
        other => contains_return_stmt(other),
    }
}

fn contains_goto(block: &Block) -> bool {
    block.stmts.iter().any(stmt_contains_goto)
}

fn stmt_contains_goto(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Goto { .. } => true,
        Stmt::Do { body, .. } | Stmt::While { body, .. } | Stmt::Repeat { body, .. } => {
            contains_goto(body)
        }
        Stmt::If {
            arms, else_body, ..
        } => {
            arms.iter().any(|arm| contains_goto(&arm.body))
                || else_body.as_ref().is_some_and(contains_goto)
        }
        Stmt::NumericFor { body, .. } | Stmt::GenericFor { body, .. } => contains_goto(body),
        _ => false,
    }
}

fn contains_return_block(block: &Block) -> bool {
    block.stmts.iter().any(contains_return_stmt)
}

fn contains_return_stmt(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Return { .. } => true,
        Stmt::Do { body, .. } | Stmt::While { body, .. } | Stmt::Repeat { body, .. } => {
            contains_return_block(body)
        }
        Stmt::If {
            arms, else_body, ..
        } => {
            arms.iter().any(|arm| contains_return_block(&arm.body))
                || else_body.as_ref().is_some_and(contains_return_block)
        }
        Stmt::NumericFor { body, .. } | Stmt::GenericFor { body, .. } => {
            contains_return_block(body)
        }
        _ => false,
    }
}

fn contains_transfer(block: &Block) -> bool {
    block.stmts.iter().any(stmt_contains_transfer)
}

fn stmt_contains_transfer(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Goto { .. } | Stmt::Return { .. } => true,
        Stmt::Do { body, .. } | Stmt::While { body, .. } | Stmt::Repeat { body, .. } => {
            contains_transfer(body)
        }
        Stmt::If {
            arms, else_body, ..
        } => {
            arms.iter().any(|arm| contains_transfer(&arm.body))
                || else_body.as_ref().is_some_and(contains_transfer)
        }
        Stmt::NumericFor { body, .. } | Stmt::GenericFor { body, .. } => contains_transfer(body),
        _ => false,
    }
}

fn contains_label(block: &Block) -> bool {
    block.stmts.iter().any(stmt_contains_label)
}

fn label_loop_owners(chunk: &Chunk, resolution: &Resolution) -> Vec<Option<Span>> {
    let mut owners = vec![None; resolution.labels.len()];
    mark_label_owners(&chunk.body, None, resolution, &mut owners);
    owners
}

fn mark_label_owners(
    block: &Block,
    owner: Option<Span>,
    resolution: &Resolution,
    owners: &mut [Option<Span>],
) {
    for stmt in &block.stmts {
        match stmt {
            Stmt::Label { name, .. } if owner.is_some() => {
                if let Some(index) = resolution
                    .labels
                    .iter()
                    .position(|label| label.span == name.span)
                {
                    owners[index] = owner;
                }
            }
            Stmt::Do { body, .. } => mark_label_owners(body, owner, resolution, owners),
            Stmt::While { body, span, .. }
            | Stmt::Repeat { body, span, .. }
            | Stmt::NumericFor { body, span, .. }
            | Stmt::GenericFor { body, span, .. } => {
                mark_label_owners(body, Some(*span), resolution, owners);
            }
            Stmt::If {
                arms, else_body, ..
            } => {
                for arm in arms {
                    mark_label_owners(&arm.body, owner, resolution, owners);
                }
                if let Some(body) = else_body {
                    mark_label_owners(body, owner, resolution, owners);
                }
            }
            _ => {}
        }
    }
}

fn stmt_contains_label(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Label { .. } => true,
        Stmt::Do { body, .. } => contains_label(body),
        Stmt::If {
            arms, else_body, ..
        } => {
            arms.iter().any(|arm| contains_label(&arm.body))
                || else_body.as_ref().is_some_and(contains_label)
        }
        // Nested loops own their labels and lower them in their own regions.
        _ => false,
    }
}

fn if_has_label(arms: &[ast::IfArm], else_body: Option<&Block>) -> bool {
    arms.iter().any(|arm| contains_label(&arm.body)) || else_body.is_some_and(contains_label)
}

fn if_has_transfer(arms: &[ast::IfArm], else_body: Option<&Block>) -> bool {
    arms.iter().any(|arm| contains_transfer(&arm.body)) || else_body.is_some_and(contains_transfer)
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

fn expr_span(expr: &Expr) -> Span {
    match expr {
        Expr::Nil { span }
        | Expr::Bool { span, .. }
        | Expr::Number { span, .. }
        | Expr::String { span, .. }
        | Expr::Vararg { span }
        | Expr::Name { span, .. }
        | Expr::Paren { span, .. }
        | Expr::Unary { span, .. }
        | Expr::Binary { span, .. }
        | Expr::BinaryChain { span, .. }
        | Expr::Ternary { span, .. }
        | Expr::SuffixChain { span, .. }
        | Expr::Function { span, .. }
        | Expr::ShortFunction { span, .. }
        | Expr::Table { span, .. } => *span,
    }
}

fn syntax_error(error: lexer::SyntaxError) -> ParseError {
    ParseError::at_line(
        usize::try_from(error.line).unwrap_or(usize::MAX),
        error.message,
    )
}

fn line_of(source: &str, span: Span) -> usize {
    let end = usize::try_from(span.start).unwrap_or(source.len());
    let prefix = &source.as_bytes()[..end.min(source.len())];
    1 + prefix.iter().filter(|byte| **byte == b'\n').count()
}

fn error_span(error: &ResolveError) -> Span {
    match error {
        ResolveError::JumpIntoLocal { goto_span, .. }
        | ResolveError::UndefinedLabel {
            span: goto_span, ..
        }
        | ResolveError::DuplicateLabel {
            span: goto_span, ..
        }
        | ResolveError::BreakOutsideLoop { span: goto_span }
        | ResolveError::ContinueOutsideLoop { span: goto_span }
        | ResolveError::AssignConst {
            span: goto_span, ..
        }
        | ResolveError::RedeclareConst {
            span: goto_span, ..
        }
        | ResolveError::VarargOutside { span: goto_span } => *goto_span,
    }
}

fn static_message(error: &ResolveError) -> String {
    match error {
        ResolveError::JumpIntoLocal { local_name, .. } => format!(
            "jump into the scope of local {}",
            String::from_utf8_lossy(local_name)
        ),
        ResolveError::UndefinedLabel { name, .. } => {
            format!("undefined label {}", String::from_utf8_lossy(name))
        }
        ResolveError::DuplicateLabel { name, .. } => {
            format!("duplicate label {}", String::from_utf8_lossy(name))
        }
        ResolveError::BreakOutsideLoop { .. } => "break outside loop".to_string(),
        ResolveError::ContinueOutsideLoop { .. } => "continue outside loop".to_string(),
        ResolveError::AssignConst { name, .. } => {
            format!("assign to const {}", String::from_utf8_lossy(name))
        }
        ResolveError::RedeclareConst { name, .. } => {
            format!("redeclare const {}", String::from_utf8_lossy(name))
        }
        ResolveError::VarargOutside { .. } => "vararg outside vararg function".to_string(),
    }
}
