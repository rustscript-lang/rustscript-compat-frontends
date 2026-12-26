//! Lifetime-wide Number proof for the production Lua lowerer.
use std::collections::{BTreeMap, VecDeque};

use super::ast::*;
use super::resolve::{BindingKind, Resolution};
use super::runtime::host_owner::value_carrier;

#[derive(Default)]
pub(super) struct NumberPlan {
    uses: BTreeMap<u32, usize>,
    proved: Vec<bool>,
    for_control: ForControlPlan,
}

impl NumberPlan {
    pub(super) fn analyze(chunk: &Chunk, resolution: &Resolution) -> Self {
        let mut collector = Definitions {
            declared: resolution
                .bindings
                .iter()
                .enumerate()
                .map(|(id, b)| (b.span.start, id))
                .collect(),
            uses: resolution
                .uses
                .iter()
                .filter_map(|u| Some((u.span.start, u.binding?)))
                .collect(),
            rejected: resolution
                .bindings
                .iter()
                .map(|b| b.kind != BindingKind::Local)
                .collect(),
            initialized: vec![false; resolution.bindings.len()],
            dependents: vec![Vec::new(); resolution.bindings.len()],
            for_indices: BTreeMap::new(),
            for_writes: BTreeMap::new(),
        };
        for use_ in &resolution.uses {
            if let Some(id) = use_.binding
                && resolution.bindings[id].function_id != use_.function_id
            {
                collector.rejected[id] = true;
            }
        }
        collector.block(&chunk.body);
        let mut queue = VecDeque::new();
        for (id, rejected) in collector.rejected.iter_mut().enumerate() {
            *rejected |= !collector.initialized[id];
            if *rejected {
                queue.push_back(id);
            }
        }
        // Each exclusion is permanent. Cycles in updates are allowed only
        // after every binding independently passed the initialization gate.
        while let Some(id) = queue.pop_front() {
            for &dependent in &collector.dependents[id] {
                if !collector.rejected[dependent] {
                    collector.rejected[dependent] = true;
                    queue.push_back(dependent);
                }
            }
        }
        let for_control = ForControlPlan::from_definitions(&collector, resolution);
        Self {
            uses: collector.uses,
            for_control,
            proved: collector
                .rejected
                .into_iter()
                .map(|rejected| !rejected)
                .collect(),
        }
    }

    pub(super) fn binding(&self, id: usize) -> bool {
        self.proved.get(id).copied().unwrap_or(false)
    }

    pub(super) fn for_index(&self, id: usize) -> Option<ForIndex> {
        self.for_control.indices.get(&id).copied()
    }

    pub(super) fn for_binding(&self, span: Span) -> Option<usize> {
        self.for_control.declarations.get(&span.start).copied()
    }

    pub(super) fn float_binding(&self, id: usize) -> bool {
        self.binding(id) || self.for_index(id) == Some(ForIndex::Float)
    }

    pub(super) fn number_use(&self, span: Span) -> Option<usize> {
        self.uses
            .get(&span.start)
            .copied()
            .filter(|id| self.float_binding(*id))
    }

    pub(super) fn expression(&self, expr: &Expr) -> bool {
        numeric(expr, &mut |span| self.number_use(span).is_some())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ForIndex {
    Dead,
    Float,
}

// Separate from the lifetime-wide Local proof: a numeric for assigns a Number
// to its visible index at the start of each trip, including fallback trips.
// Only writes preserving that invariant may use the independent Float place.
#[derive(Default)]
struct ForControlPlan {
    declarations: BTreeMap<u32, usize>,
    indices: BTreeMap<usize, ForIndex>,
}

impl ForControlPlan {
    fn from_definitions(definitions: &Definitions, resolution: &Resolution) -> Self {
        let mut plan = Self {
            declarations: definitions.for_indices.clone(),
            indices: definitions
                .for_indices
                .values()
                .map(|&id| (id, ForIndex::Dead))
                .collect(),
        };
        for use_ in &resolution.uses {
            if let Some(id) = use_.binding
                && let Some(index) = plan.indices.get_mut(&id)
            {
                if resolution.bindings[id].function_id == use_.function_id {
                    *index = ForIndex::Float;
                } else {
                    plan.indices.remove(&id);
                }
            }
        }
        for (&id, writes) in &definitions.for_writes {
            if writes.invalid
                || writes
                    .dependencies
                    .iter()
                    .any(|&source| definitions.rejected[source])
            {
                plan.indices.remove(&id);
            }
        }
        plan
    }
}

#[derive(Default)]
struct ForWrites {
    invalid: bool,
    dependencies: Vec<usize>,
}

pub(super) fn arithmetic(op: BinOp) -> bool {
    matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul)
}

fn numeric(expr: &Expr, name: &mut impl FnMut(Span) -> bool) -> bool {
    match expr {
        Expr::Number { raw, .. } => value_carrier::literal_number(raw).is_some(),
        Expr::Name { name: read, .. } => name(read.span),
        Expr::Paren { inner, .. } => numeric(inner, name),
        Expr::Binary {
            op, left, right, ..
        } if arithmetic(*op) => numeric(left, name) && numeric(right, name),
        Expr::BinaryChain { base, steps, .. } => {
            numeric(base, name)
                && steps
                    .iter()
                    .all(|step| arithmetic(step.op) && numeric(&step.expr, name))
        }
        _ => false,
    }
}

struct Definitions {
    declared: BTreeMap<u32, usize>,
    uses: BTreeMap<u32, usize>,
    rejected: Vec<bool>,
    initialized: Vec<bool>,
    dependents: Vec<Vec<usize>>,
    for_indices: BTreeMap<u32, usize>,
    for_writes: BTreeMap<usize, ForWrites>,
}

impl Definitions {
    fn index_write(&mut self, id: usize, expr: Option<&Expr>) {
        let Some(writes) = self.for_writes.get_mut(&id) else {
            return;
        };
        writes.invalid |= !expr.is_some_and(|expr| {
            numeric(expr, &mut |span| {
                let Some(&source) = self.uses.get(&span.start) else {
                    return false;
                };
                if source != id {
                    writes.dependencies.push(source);
                }
                true
            })
        });
    }

    fn definition(&mut self, id: usize, expr: Option<&Expr>, initializing: bool) {
        let eligible = expr.is_some_and(|expr| {
            numeric(expr, &mut |span| {
                if let Some(&source) = self.uses.get(&span.start) {
                    self.dependents[source].push(id);
                    true
                } else {
                    false
                }
            })
        });
        self.rejected[id] |= !eligible;
        self.initialized[id] |= initializing && eligible;
    }

    // Only exact-arity groups of proved local destinations bypass Lua's pack
    // and address protocol. Couple their eligibility with a linear star so
    // excluding any destination also retains the entire statement's protocol.
    fn definitions(&mut self, ids: Vec<Option<usize>>, values: &ExprList, initializing: bool) {
        let exact = ids.len() == values.exprs.len()
            && !values.tail_multi()
            && ids.iter().all(Option::is_some);
        let single = exact && ids.len() == 1;
        let anchor = ids.first().copied().flatten();
        for (index, id) in ids.into_iter().enumerate() {
            let Some(id) = id else { continue };
            self.index_write(id, single.then(|| &values.exprs[index]));
            self.definition(id, exact.then(|| &values.exprs[index]), initializing);
            if let Some(anchor) = anchor.filter(|anchor| exact && *anchor != id) {
                self.dependents[anchor].push(id);
                self.dependents[id].push(anchor);
            }
        }
    }

    fn block(&mut self, block: &Block) {
        for stmt in &block.stmts {
            self.statement(stmt);
        }
    }

    fn list(&mut self, values: &ExprList) {
        for expr in &values.exprs {
            self.expr(expr);
        }
    }

    fn target(&mut self, target: &AssignTarget) -> Option<usize> {
        match target {
            AssignTarget::Name(name) => self.uses.get(&name.span.start).copied(),
            AssignTarget::Field { table, .. } => {
                self.expr(table);
                None
            }
            AssignTarget::Index { table, key, .. } => {
                self.expr(table);
                self.expr(key);
                None
            }
        }
    }

    fn statement(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Local { names, values, .. } => {
                let ids = names
                    .iter()
                    .map(|name| self.declared.get(&name.name.span.start).copied())
                    .collect();
                self.definitions(ids, values, true);
                self.list(values);
            }
            Stmt::Assign {
                targets, values, ..
            } => {
                let ids = targets.iter().map(|target| self.target(target)).collect();
                self.definitions(ids, values, false);
                self.list(values);
            }
            Stmt::CompoundAssign { target, value, .. } => {
                if let Some(id) = self.target(target) {
                    self.rejected[id] = true;
                    self.index_write(id, None);
                }
                self.expr(value);
            }
            Stmt::Function { name, body, .. } => {
                if name.segments.len() == 1
                    && name.method.is_none()
                    && let Some(&id) = self.uses.get(&name.segments[0].span.start)
                {
                    self.rejected[id] = true;
                    self.index_write(id, None);
                }
                self.block(&body.body);
            }
            Stmt::LocalFunction { func, .. } => self.block(&func.body),
            Stmt::Do { body, .. } => self.block(body),
            Stmt::While { cond, body, .. }
            | Stmt::Repeat {
                until: cond, body, ..
            } => {
                self.expr(cond);
                self.block(body);
            }
            Stmt::If {
                arms, else_body, ..
            } => {
                for arm in arms {
                    self.expr(&arm.cond);
                    self.block(&arm.body);
                }
                if let Some(body) = else_body {
                    self.block(body);
                }
            }
            Stmt::NumericFor {
                name,
                start,
                limit,
                step,
                body,
                ..
            } => {
                if let Some(&id) = self.declared.get(&name.span.start) {
                    self.for_indices.insert(name.span.start, id);
                    self.for_writes.insert(id, ForWrites::default());
                }
                self.expr(start);
                self.expr(limit);
                if let Some(step) = step {
                    self.expr(step);
                }
                self.block(body);
            }
            Stmt::GenericFor { iters, body, .. } => {
                self.list(iters);
                self.block(body);
            }
            Stmt::Return { values, .. } => self.list(values),
            Stmt::Call { call, .. } => self.expr(call),
            Stmt::Empty { .. }
            | Stmt::Label { .. }
            | Stmt::Goto { .. }
            | Stmt::Break { .. }
            | Stmt::Continue { .. } => {}
        }
    }

    fn fields(&mut self, fields: &[Field]) {
        for field in fields {
            match field {
                Field::Index { key, value, .. } => {
                    self.expr(key);
                    self.expr(value);
                }
                Field::Item { value, .. } | Field::Name { value, .. } => self.expr(value),
            }
        }
    }

    fn expr(&mut self, expr: &Expr) {
        match expr {
            Expr::Function { body, .. } => self.block(&body.body),
            Expr::ShortFunction { body, .. } => match body.as_ref() {
                ShortBody::Expr(expr) => self.expr(expr),
                ShortBody::Block(block) => self.block(block),
            },
            Expr::Paren { inner, .. } | Expr::Unary { expr: inner, .. } => self.expr(inner),
            Expr::Binary { left, right, .. } => {
                self.expr(left);
                self.expr(right);
            }
            Expr::BinaryChain { base, steps, .. } => {
                self.expr(base);
                for step in steps {
                    self.expr(&step.expr);
                }
            }
            Expr::Ternary {
                cond,
                then_expr,
                else_expr,
                ..
            } => {
                self.expr(cond);
                self.expr(then_expr);
                self.expr(else_expr);
            }
            Expr::SuffixChain { base, steps, .. } => {
                self.expr(base);
                for step in steps {
                    match step {
                        Suffix::Index { key, .. } => self.expr(key),
                        Suffix::Call { args, .. } | Suffix::Method { args, .. } => match args {
                            Args::List(values) => self.list(values),
                            Args::Table { fields, .. } => self.fields(fields),
                            Args::String { .. } => {}
                        },
                        Suffix::Field { .. } => {}
                    }
                }
            }
            Expr::Table { fields, .. } => self.fields(fields),
            Expr::Nil { .. }
            | Expr::Bool { .. }
            | Expr::Number { .. }
            | Expr::String { .. }
            | Expr::Vararg { .. }
            | Expr::Name { .. } => {}
        }
    }
}
