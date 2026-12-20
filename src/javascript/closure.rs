//! Static lexical capture analysis over the compiler-owned ScopeGraph.
//!
//! Computes, for every scope that owns at least one binding referenced from a
//! nested function activation, the ordered list of captured `BindingId`s and
//! their entry indices inside that scope's `KIND_ENVIRONMENT` record.
//! A script with zero captured bindings keeps `Plan::active() == false` and
//! pays zero helpers, zero environment nodes, and zero runtime overhead.

use std::collections::{HashMap, HashSet};

use swc_ecma_ast as a;

use super::global_binding;
use super::scope::{BindingId, ScopeGraph, ScopeId, ScopeKind};

#[derive(Default)]
pub(super) struct Plan {
    /// Captured bindings owned by each scope, in declaration order.
    /// Scopes with no captured bindings are omitted.
    scope_entries: HashMap<ScopeId, Vec<BindingId>>,
    /// Maps each captured `BindingId` to `(owner_scope, entry_index)`.
    binding_entry: HashMap<BindingId, (ScopeId, i64)>,
}

impl Plan {
    pub(super) fn active(&self) -> bool {
        !self.binding_entry.is_empty()
    }

    pub(super) fn is_captured(&self, id: BindingId) -> bool {
        self.binding_entry.contains_key(&id)
    }

    pub(super) fn entry(&self, id: BindingId) -> Option<(ScopeId, i64)> {
        self.binding_entry.get(&id).copied()
    }

    pub(super) fn scope_owns_env(&self, scope: ScopeId) -> bool {
        self.scope_entries.contains_key(&scope)
    }

    pub(super) fn scope_entry_count(&self, scope: ScopeId) -> i64 {
        self.scope_entries
            .get(&scope)
            .map_or(0, |entries| entries.len() as i64)
    }

    pub(super) fn scope_first_binding(&self, scope: ScopeId) -> Option<BindingId> {
        self.scope_entries
            .get(&scope)
            .and_then(|entries| entries.first().copied())
    }

    /// Static number of `KIND_ENVIRONMENT` parent hops from `from_scope`'s
    /// active environment to `target_scope`'s owned environment.
    pub(super) fn hops_to_scope(
        &self,
        graph: &ScopeGraph,
        from_scope: ScopeId,
        target_scope: ScopeId,
    ) -> Option<usize> {
        let mut hops = 0usize;
        let mut cursor = from_scope;
        loop {
            if cursor == target_scope {
                return self.scope_owns_env(target_scope).then_some(hops);
            }
            if self.scope_owns_env(cursor) {
                hops += 1;
            }
            cursor = graph.scope(cursor).parent?;
        }
    }

    /// Static number of `KIND_ENVIRONMENT` parent hops from a function's
    /// incoming `param_env` (before the function allocates its own environment)
    /// to the root shared `global_env`.
    pub(super) fn hops_to_global_from_param_env(
        &self,
        graph: &ScopeGraph,
        fn_scope: ScopeId,
    ) -> usize {
        let mut hops = 0usize;
        let mut cursor = graph.scope(fn_scope).parent;
        while let Some(scope) = cursor {
            if self.scope_owns_env(scope) {
                hops += 1;
            }
            cursor = graph.scope(scope).parent;
        }
        hops
    }

    /// Whether `scope` inherits a non-empty environment from its enclosing
    /// lexical chain (either an ancestor's closure environment or the shared
    /// global environment).
    pub(super) fn has_enclosing_env(
        &self,
        graph: &ScopeGraph,
        scope: ScopeId,
        globals_shared: bool,
    ) -> bool {
        if globals_shared {
            return true;
        }
        let mut cursor = graph.scope(scope).parent;
        while let Some(ancestor) = cursor {
            if self.scope_owns_env(ancestor) {
                return true;
            }
            cursor = graph.scope(ancestor).parent;
        }
        false
    }
}

struct Scan<'a> {
    graph: &'a ScopeGraph,
    globals: &'a global_binding::Plan,
    captured: HashSet<BindingId>,
}

impl Scan<'_> {
    fn reference(&mut self, mut scope: ScopeId, name: &str) {
        let mut crossed = false;
        loop {
            if let Some(id) = self.graph.scope(scope).by_name.get(name).copied() {
                if scope == self.graph.script
                    && let Some(i) = global_binding::index(name)
                {
                    if self.globals.contains(i) && !self.globals.shared && crossed {
                        self.captured.insert(id);
                    }
                    return;
                }
                if crossed && self.globals.source_entry(id).is_none() {
                    self.captured.insert(id);
                }
                return;
            }
            let kind = self.graph.scope(scope).kind;
            let Some(parent) = self.graph.scope(scope).parent else {
                return;
            };
            if kind == ScopeKind::Function {
                crossed = true;
            }
            scope = parent;
        }
    }

    fn function(&mut self, function: &a::Function) {
        if let Some(&scope) = self
            .graph
            .function_scopes
            .get(&(function.span.lo.0, function.span.hi.0))
            && let Some(body) = &function.body
        {
            self.list(&body.stmts, scope);
        }
    }

    fn list(&mut self, stmts: &[a::Stmt], scope: ScopeId) {
        for stmt in stmts {
            self.stmt(stmt, scope);
        }
    }

    fn var(&mut self, decl: &a::VarDecl, scope: ScopeId) {
        for declarator in &decl.decls {
            if let Some(init) = &declarator.init {
                self.expr(init, scope);
            }
        }
    }

    fn for_head(&mut self, head: &a::ForHead, scope: ScopeId) {
        match head {
            a::ForHead::VarDecl(decl) => self.var(decl, scope),
            a::ForHead::Pat(pat) => match pat.as_ref() {
                a::Pat::Ident(binding) => self.reference(scope, binding.id.sym.as_str()),
                a::Pat::Expr(expr) => self.expr(expr, scope),
                _ => {}
            },
            _ => {}
        }
    }

    fn stmt(&mut self, stmt: &a::Stmt, scope: ScopeId) {
        match stmt {
            a::Stmt::Decl(a::Decl::Var(decl)) => self.var(decl, scope),
            a::Stmt::Decl(a::Decl::Fn(decl)) => self.function(&decl.function),
            a::Stmt::Expr(expr) => self.expr(&expr.expr, scope),
            a::Stmt::Block(block) => self.list(&block.stmts, scope),
            a::Stmt::Return(ret) => {
                if let Some(arg) = &ret.arg {
                    self.expr(arg, scope);
                }
            }
            a::Stmt::Throw(throw) => self.expr(&throw.arg, scope),
            a::Stmt::If(branch) => {
                self.expr(&branch.test, scope);
                self.stmt(&branch.cons, scope);
                if let Some(alt) = &branch.alt {
                    self.stmt(alt, scope);
                }
            }
            a::Stmt::While(loop_) => {
                self.expr(&loop_.test, scope);
                self.stmt(&loop_.body, scope);
            }
            a::Stmt::DoWhile(loop_) => {
                self.stmt(&loop_.body, scope);
                self.expr(&loop_.test, scope);
            }
            a::Stmt::For(loop_) => {
                if let Some(init) = &loop_.init {
                    match init {
                        a::VarDeclOrExpr::VarDecl(decl) => self.var(decl, scope),
                        a::VarDeclOrExpr::Expr(expr) => self.expr(expr, scope),
                    }
                }
                if let Some(test) = &loop_.test {
                    self.expr(test, scope);
                }
                if let Some(update) = &loop_.update {
                    self.expr(update, scope);
                }
                self.stmt(&loop_.body, scope);
            }
            a::Stmt::ForIn(loop_) => {
                self.for_head(&loop_.left, scope);
                self.expr(&loop_.right, scope);
                self.stmt(&loop_.body, scope);
            }
            a::Stmt::ForOf(loop_) => {
                self.for_head(&loop_.left, scope);
                self.expr(&loop_.right, scope);
                self.stmt(&loop_.body, scope);
            }
            a::Stmt::Labeled(labeled) => self.stmt(&labeled.body, scope),
            a::Stmt::Switch(select) => {
                self.expr(&select.discriminant, scope);
                for case in &select.cases {
                    if let Some(test) = &case.test {
                        self.expr(test, scope);
                    }
                    self.list(&case.cons, scope);
                }
            }
            a::Stmt::Try(try_stmt) => {
                self.list(&try_stmt.block.stmts, scope);
                if let Some(handler) = &try_stmt.handler {
                    let handler_scope = self
                        .graph
                        .catch_scopes
                        .get(&(handler.span.lo.0, handler.span.hi.0))
                        .copied()
                        .unwrap_or(scope);
                    self.list(&handler.body.stmts, handler_scope);
                }
                if let Some(finalizer) = &try_stmt.finalizer {
                    self.list(&finalizer.stmts, scope);
                }
            }
            a::Stmt::With(with_stmt) => {
                self.expr(&with_stmt.obj, scope);
                self.stmt(&with_stmt.body, scope);
            }
            _ => {}
        }
    }

    fn expr(&mut self, expr: &a::Expr, scope: ScopeId) {
        match expr {
            a::Expr::Ident(ident) => self.reference(scope, ident.sym.as_str()),
            a::Expr::Paren(paren) => self.expr(&paren.expr, scope),
            a::Expr::Assign(assign) => {
                if let a::AssignTarget::Simple(target) = &assign.left {
                    match target {
                        a::SimpleAssignTarget::Ident(ident) => {
                            self.reference(scope, ident.id.sym.as_str());
                        }
                        a::SimpleAssignTarget::Member(member) => self.member(member, scope),
                        _ => {}
                    }
                }
                self.expr(&assign.right, scope);
            }
            a::Expr::Fn(function) => self.function(&function.function),
            a::Expr::Member(member) => self.member(member, scope),
            a::Expr::Call(call) => {
                if let a::Callee::Expr(callee) = &call.callee {
                    self.expr(callee, scope);
                }
                for arg in &call.args {
                    self.expr(&arg.expr, scope);
                }
            }
            a::Expr::New(new_expr) => {
                self.expr(&new_expr.callee, scope);
                if let Some(args) = &new_expr.args {
                    for arg in args {
                        self.expr(&arg.expr, scope);
                    }
                }
            }
            a::Expr::Unary(unary) => self.expr(&unary.arg, scope),
            a::Expr::Update(update) => self.expr(&update.arg, scope),
            a::Expr::Bin(binary) => {
                self.expr(&binary.left, scope);
                self.expr(&binary.right, scope);
            }
            a::Expr::Seq(seq) => {
                for item in &seq.exprs {
                    self.expr(item, scope);
                }
            }
            a::Expr::Cond(cond) => {
                self.expr(&cond.test, scope);
                self.expr(&cond.cons, scope);
                self.expr(&cond.alt, scope);
            }
            a::Expr::Array(array) => {
                for element in array.elems.iter().flatten() {
                    self.expr(&element.expr, scope);
                }
            }
            a::Expr::Object(object) => {
                for prop in &object.props {
                    if let a::PropOrSpread::Prop(prop) = prop {
                        match prop.as_ref() {
                            a::Prop::KeyValue(kv) => {
                                if let a::PropName::Computed(key) = &kv.key {
                                    self.expr(&key.expr, scope);
                                }
                                self.expr(&kv.value, scope);
                            }
                            a::Prop::Getter(getter) => self.function(&getter.function),
                            a::Prop::Setter(setter) => self.function(&setter.function),
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn member(&mut self, member: &a::MemberExpr, scope: ScopeId) {
        self.expr(&member.obj, scope);
        if let a::MemberProp::Computed(key) = &member.prop {
            self.expr(&key.expr, scope);
        }
    }
}

pub(super) fn plan(
    graph: &ScopeGraph,
    globals: &global_binding::Plan,
    script: &a::Script,
) -> Plan {
    let mut scan = Scan {
        graph,
        globals,
        captured: HashSet::new(),
    };
    scan.list(&script.body, graph.script);
    if scan.captured.is_empty() {
        return Plan::default();
    }
    let mut plan = Plan::default();
    for scope in &graph.scopes {
        let mut entries = Vec::new();
        for &id in &scope.order {
            if scan.captured.contains(&id) {
                let index = entries.len() as i64;
                entries.push(id);
                plan.binding_entry.insert(id, (scope.id, index));
            }
        }
        if !entries.is_empty() {
            plan.scope_entries.insert(scope.id, entries);
        }
    }
    plan
}
