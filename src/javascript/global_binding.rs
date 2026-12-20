//! Canonical owners and bounded initializedness for writable global names.
use super::scope::{Binding, BindingId, ScopeGraph, ScopeId};
use std::collections::HashSet;
use swc_common::Span;
use swc_ecma_ast as a;

pub(super) const NAMES: [&str; 14] = [
    "Object",
    "Math",
    "parseInt",
    "parseFloat",
    "isNaN",
    "isFinite",
    "encodeURIComponent",
    "decodeURIComponent",
    "encodeURI",
    "decodeURI",
    "gc",
    "print",
    "console",
    "globalThis",
];
pub(super) const GC_INDEX: u8 = 10;
pub(super) const PRINT_INDEX: u8 = 11;
pub(super) const CONSOLE_INDEX: u8 = 12;
pub(super) const GLOBAL_THIS_INDEX: u8 = 13;
pub(super) fn print_requested(plan: &Plan) -> bool {
    plan.initial & (1 << PRINT_INDEX) != 0
}
pub(super) fn console_requested(plan: &Plan) -> bool {
    plan.initial & (1 << CONSOLE_INDEX) != 0
}
pub(super) fn index(name: &str) -> Option<u8> {
    NAMES.iter().position(|n| *n == name).map(|i| i as u8)
}
#[derive(Default)]
pub(super) struct Plan {
    pub mutated: u16,
    pub initial: u16,
    pub shared: bool,
    /// Script bindings whose values must remain visible to nested
    /// globalThis-property writes. These are ordinary shared environment
    /// entries, not lexical captures.
    pub source_bindings: Vec<BindingId>,
    /// Bindings statically initialized or assigned from `globalThis` (directly
    /// or transitively), collected before statement scanning so function
    /// declarations see aliases declared later in the script.
    pub global_this_aliases: HashSet<BindingId>,
}
impl Plan {
    pub fn contains(&self, i: u8) -> bool {
        self.mutated & (1 << i) != 0
    }
    pub fn is_global_this_alias(&self, id: BindingId) -> bool {
        self.global_this_aliases.contains(&id)
    }
    pub fn entry(&self, i: u8) -> i64 {
        (self.mutated & ((1 << i) - 1)).count_ones() as i64
    }
    pub fn builtin_count(&self) -> i64 {
        self.mutated.count_ones() as i64
    }
    pub fn count(&self) -> i64 {
        self.builtin_count() + self.source_bindings.len() as i64
    }
    pub fn source_entry(&self, id: BindingId) -> Option<i64> {
        self.source_bindings
            .iter()
            .position(|candidate| *candidate == id)
            .map(|index| self.builtin_count() + index as i64)
    }
}
pub(super) fn gc_requested(plan: &Plan) -> bool {
    plan.initial & (1 << GC_INDEX) != 0
}
fn canonical(g: &ScopeGraph, mut scope: ScopeId, name: &str) -> Option<u8> {
    let i = index(name)?;
    loop {
        if g.scope(scope).by_name.contains_key(name) {
            return (scope == g.script).then_some(i);
        }
        let Some(parent) = g.scope(scope).parent else {
            return Some(i);
        };
        scope = parent;
    }
}
struct Scan<'a> {
    g: &'a ScopeGraph,
    plan: Plan,
    deferred_access: u16,
    first: [Option<Span>; NAMES.len()],
    defined: u16,
    global_this_aliases: HashSet<BindingId>,
    source_property_writes: HashSet<BindingId>,
}
impl Scan<'_> {
    fn binding(&self, mut scope: ScopeId, name: &str) -> Option<BindingId> {
        loop {
            if let Some(id) = self.g.scope(scope).by_name.get(name).copied() {
                return Some(id);
            }
            scope = self.g.scope(scope).parent?;
        }
    }

    fn is_global_this_value(&self, expression: &a::Expr, scope: ScopeId) -> bool {
        match expression {
            a::Expr::Paren(paren) => self.is_global_this_value(&paren.expr, scope),
            a::Expr::Ident(ident) => {
                let name = ident.sym.as_str();
                if name == "globalThis" && self.defined & (1 << GLOBAL_THIS_INDEX) == 0 {
                    return self
                        .binding(scope, name)
                        .is_none_or(|id| self.g.binding(id).scope == self.g.script);
                }
                self.binding(scope, name)
                    .is_some_and(|id| self.global_this_aliases.contains(&id))
            }
            _ => false,
        }
    }

    fn member_static_prop(member: &a::MemberExpr) -> Option<String> {
        match &member.prop {
            a::MemberProp::Ident(property) => Some(property.sym.to_string()),
            a::MemberProp::Computed(property) => {
                let mut expr = property.expr.as_ref();
                while let a::Expr::Paren(paren) = expr {
                    expr = paren.expr.as_ref();
                }
                match expr {
                    a::Expr::Lit(a::Lit::Str(value)) => {
                        Some(value.value.to_string_lossy().into_owned())
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn script_property_binding(&self, member: &a::MemberExpr) -> Option<BindingId> {
        let name = Self::member_static_prop(member)?;
        if index(&name).is_some() {
            return None;
        }
        let id = self.g.scope(self.g.script).by_name.get(&name).copied()?;
        (self.g.binding(id).scope == self.g.script).then_some(id)
    }

    fn access(&mut self, scope: ScopeId, name: &str, write: bool, span: Span, proof: bool) {
        if let Some(i) = canonical(self.g, scope, name) {
            let bit = 1 << i;
            if scope != self.g.script {
                self.deferred_access |= bit;
            }
            if write {
                self.plan.mutated |= bit;
                self.first[i as usize].get_or_insert(span);
                if proof && scope == self.g.script {
                    self.defined |= bit;
                }
            } else if scope != self.g.script || self.defined & bit == 0 {
                self.plan.initial |= bit;
            }
        }
    }

    fn global_numeric_member(
        &mut self,
        scope: ScopeId,
        name: &str,
        write: bool,
        span: Span,
        proof: bool,
    ) {
        let Some(i) = index(name).filter(|i| (2..6).contains(i)) else {
            return;
        };
        let bit = 1 << i;
        if scope != self.g.script {
            self.deferred_access |= bit;
        }
        if write {
            self.plan.mutated |= bit;
            self.first[i as usize].get_or_insert(span);
            if proof && scope == self.g.script {
                self.defined |= bit;
            }
        } else if scope != self.g.script || self.defined & bit == 0 {
            self.plan.initial |= bit;
        }
    }
    fn collect_aliases(&mut self, ss: &[a::Stmt], s: ScopeId) {
        loop {
            let before = self.global_this_aliases.len();
            self.collect_aliases_list(ss, s);
            if self.global_this_aliases.len() == before {
                break;
            }
        }
    }
    fn collect_aliases_function(&mut self, f: &a::Function) {
        if let Some(&s) = self.g.function_scopes.get(&(f.span.lo.0, f.span.hi.0))
            && let Some(b) = &f.body
        {
            self.collect_aliases_list(&b.stmts, s);
        }
    }
    fn collect_aliases_list(&mut self, ss: &[a::Stmt], s: ScopeId) {
        for st in ss {
            self.collect_aliases_stmt(st, s);
        }
    }
    fn collect_aliases_var(&mut self, d: &a::VarDecl, s: ScopeId) {
        for v in &d.decls {
            if let Some(e) = &v.init {
                let global_this_value = self.is_global_this_value(e, s);
                self.collect_aliases_expr(e, s);
                if global_this_value
                    && let a::Pat::Ident(n) = &v.name
                    && let Some(id) = self.binding(s, n.id.sym.as_str())
                {
                    self.global_this_aliases.insert(id);
                }
            }
        }
    }
    fn collect_aliases_stmt(&mut self, st: &a::Stmt, s: ScopeId) {
        match st {
            a::Stmt::Decl(a::Decl::Var(d)) => self.collect_aliases_var(d, s),
            a::Stmt::Decl(a::Decl::Fn(d)) => self.collect_aliases_function(&d.function),
            a::Stmt::Expr(e) => self.collect_aliases_expr(&e.expr, s),
            a::Stmt::Block(b) => self.collect_aliases_list(&b.stmts, s),
            a::Stmt::Return(r) => {
                if let Some(e) = &r.arg {
                    self.collect_aliases_expr(e, s);
                }
            }
            a::Stmt::Throw(t) => self.collect_aliases_expr(&t.arg, s),
            a::Stmt::If(b) => {
                self.collect_aliases_expr(&b.test, s);
                self.collect_aliases_stmt(&b.cons, s);
                if let Some(e) = &b.alt {
                    self.collect_aliases_stmt(e, s);
                }
            }
            a::Stmt::While(l) => {
                self.collect_aliases_expr(&l.test, s);
                self.collect_aliases_stmt(&l.body, s);
            }
            a::Stmt::DoWhile(l) => {
                self.collect_aliases_stmt(&l.body, s);
                self.collect_aliases_expr(&l.test, s);
            }
            a::Stmt::For(l) => {
                if let Some(i) = &l.init {
                    match i {
                        a::VarDeclOrExpr::VarDecl(d) => self.collect_aliases_var(d, s),
                        a::VarDeclOrExpr::Expr(e) => self.collect_aliases_expr(e, s),
                    }
                }
                if let Some(e) = &l.test {
                    self.collect_aliases_expr(e, s);
                }
                if let Some(e) = &l.update {
                    self.collect_aliases_expr(e, s);
                }
                self.collect_aliases_stmt(&l.body, s);
            }
            a::Stmt::ForIn(l) => {
                self.collect_aliases_expr(&l.right, s);
                self.collect_aliases_stmt(&l.body, s);
            }
            a::Stmt::ForOf(l) => {
                self.collect_aliases_expr(&l.right, s);
                self.collect_aliases_stmt(&l.body, s);
            }
            a::Stmt::Labeled(l) => self.collect_aliases_stmt(&l.body, s),
            a::Stmt::Switch(v) => {
                self.collect_aliases_expr(&v.discriminant, s);
                for c in &v.cases {
                    if let Some(e) = &c.test {
                        self.collect_aliases_expr(e, s);
                    }
                    self.collect_aliases_list(&c.cons, s);
                }
            }
            a::Stmt::Try(t) => {
                self.collect_aliases_list(&t.block.stmts, s);
                if let Some(h) = &t.handler {
                    let hs = self
                        .g
                        .catch_scopes
                        .get(&(h.span.lo.0, h.span.hi.0))
                        .copied()
                        .unwrap_or(s);
                    self.collect_aliases_list(&h.body.stmts, hs);
                }
                if let Some(f) = &t.finalizer {
                    self.collect_aliases_list(&f.stmts, s);
                }
            }
            _ => {}
        }
    }
    fn collect_aliases_expr(&mut self, e: &a::Expr, s: ScopeId) {
        match e {
            a::Expr::Paren(p) => self.collect_aliases_expr(&p.expr, s),
            a::Expr::Assign(x) => {
                if let a::AssignTarget::Simple(a::SimpleAssignTarget::Member(m)) = &x.left {
                    self.collect_aliases_member(m, s);
                }
                let global_this_value =
                    x.op == a::AssignOp::Assign && self.is_global_this_value(&x.right, s);
                self.collect_aliases_expr(&x.right, s);
                if global_this_value
                    && let a::AssignTarget::Simple(a::SimpleAssignTarget::Ident(n)) = &x.left
                    && let Some(id) = self.binding(s, n.id.sym.as_str())
                {
                    self.global_this_aliases.insert(id);
                }
            }
            a::Expr::Fn(f) => self.collect_aliases_function(&f.function),
            a::Expr::Member(m) => self.collect_aliases_member(m, s),
            a::Expr::Call(c) => {
                if let a::Callee::Expr(e) = &c.callee {
                    self.collect_aliases_expr(e, s);
                }
                for arg in &c.args {
                    self.collect_aliases_expr(&arg.expr, s);
                }
            }
            a::Expr::New(n) => {
                self.collect_aliases_expr(&n.callee, s);
                if let Some(args) = &n.args {
                    for arg in args {
                        self.collect_aliases_expr(&arg.expr, s);
                    }
                }
            }
            a::Expr::Unary(u) => self.collect_aliases_expr(&u.arg, s),
            a::Expr::Update(u) => self.collect_aliases_expr(&u.arg, s),
            a::Expr::Bin(b) => {
                self.collect_aliases_expr(&b.left, s);
                self.collect_aliases_expr(&b.right, s);
            }
            a::Expr::Seq(v) => {
                for e in &v.exprs {
                    self.collect_aliases_expr(e, s);
                }
            }
            a::Expr::Cond(c) => {
                self.collect_aliases_expr(&c.test, s);
                self.collect_aliases_expr(&c.cons, s);
                self.collect_aliases_expr(&c.alt, s);
            }
            a::Expr::Array(v) => {
                for e in v.elems.iter().flatten() {
                    self.collect_aliases_expr(&e.expr, s);
                }
            }
            a::Expr::Object(v) => {
                for p in &v.props {
                    if let a::PropOrSpread::Prop(p) = p {
                        match p.as_ref() {
                            a::Prop::KeyValue(p) => {
                                if let a::PropName::Computed(k) = &p.key {
                                    self.collect_aliases_expr(&k.expr, s);
                                }
                                self.collect_aliases_expr(&p.value, s);
                            }
                            a::Prop::Getter(p) => self.collect_aliases_function(&p.function),
                            a::Prop::Setter(p) => self.collect_aliases_function(&p.function),
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    fn collect_aliases_member(&mut self, m: &a::MemberExpr, s: ScopeId) {
        self.collect_aliases_expr(&m.obj, s);
        if let a::MemberProp::Computed(k) = &m.prop {
            self.collect_aliases_expr(&k.expr, s);
        }
    }

    fn function(&mut self, f: &a::Function) {
        if let Some(&s) = self.g.function_scopes.get(&(f.span.lo.0, f.span.hi.0))
            && let Some(b) = &f.body
        {
            self.list(&b.stmts, s, false);
        }
    }
    fn list(&mut self, ss: &[a::Stmt], s: ScopeId, proof: bool) {
        for st in ss {
            self.stmt(st, s, proof);
        }
    }
    fn var(&mut self, d: &a::VarDecl, s: ScopeId, proof: bool) {
        for v in &d.decls {
            if let Some(e) = &v.init {
                let global_this_value = self.is_global_this_value(e, s);
                self.expr(e, s, proof);
                if let a::Pat::Ident(n) = &v.name {
                    self.access(s, n.id.sym.as_str(), true, n.span, proof);
                    if global_this_value && let Some(id) = self.binding(s, n.id.sym.as_str()) {
                        self.global_this_aliases.insert(id);
                    }
                }
            }
        }
    }
    fn stmt(&mut self, st: &a::Stmt, s: ScopeId, proof: bool) {
        match st {
            a::Stmt::Decl(a::Decl::Var(d)) => self.var(d, s, proof),
            a::Stmt::Decl(a::Decl::Fn(d)) => self.function(&d.function),
            a::Stmt::Expr(e) => self.expr(&e.expr, s, proof),
            a::Stmt::Block(b) => self.list(&b.stmts, s, proof),
            a::Stmt::Return(r) => {
                if let Some(e) = &r.arg {
                    self.expr(e, s, false);
                }
            }
            a::Stmt::Throw(t) => self.expr(&t.arg, s, false),
            a::Stmt::If(b) => {
                self.expr(&b.test, s, proof);
                let before = self.defined;
                self.stmt(&b.cons, s, false);
                self.defined = before;
                if let Some(e) = &b.alt {
                    self.stmt(e, s, false);
                }
                self.defined = before;
            }
            a::Stmt::While(l) => {
                self.expr(&l.test, s, false);
                self.stmt(&l.body, s, false);
            }
            a::Stmt::DoWhile(l) => {
                self.stmt(&l.body, s, false);
                self.expr(&l.test, s, false);
            }
            a::Stmt::For(l) => {
                if let Some(i) = &l.init {
                    match i {
                        a::VarDeclOrExpr::VarDecl(d) => self.var(d, s, false),
                        a::VarDeclOrExpr::Expr(e) => self.expr(e, s, false),
                    }
                }
                if let Some(e) = &l.test {
                    self.expr(e, s, false);
                }
                if let Some(e) = &l.update {
                    self.expr(e, s, false);
                }
                self.stmt(&l.body, s, false);
            }
            a::Stmt::ForOf(l) => {
                match &l.left {
                    a::ForHead::VarDecl(d) => {
                        for v in &d.decls {
                            if let a::Pat::Ident(n) = &v.name {
                                self.access(s, n.id.sym.as_str(), true, n.span, false);
                            }
                        }
                    }
                    a::ForHead::Pat(p) => match p.as_ref() {
                        a::Pat::Ident(n) => {
                            self.access(s, n.id.sym.as_str(), true, n.span, false);
                        }
                        a::Pat::Expr(e) => {
                            if let a::Expr::Member(m) = e.as_ref() {
                                self.member(m, s, false);
                            } else {
                                self.expr(e, s, false);
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
                self.expr(&l.right, s, false);
                self.stmt(&l.body, s, false);
            }
            a::Stmt::Labeled(l) => self.stmt(&l.body, s, false),
            a::Stmt::Switch(v) => {
                self.expr(&v.discriminant, s, false);
                for c in &v.cases {
                    if let Some(e) = &c.test {
                        self.expr(e, s, false);
                    }
                    self.list(&c.cons, s, false);
                }
            }
            a::Stmt::Try(t) => {
                let before = self.defined;
                self.list(&t.block.stmts, s, false);
                self.defined = before;
                if let Some(h) = &t.handler {
                    let hs = self
                        .g
                        .catch_scopes
                        .get(&(h.span.lo.0, h.span.hi.0))
                        .copied()
                        .unwrap_or(s);
                    self.list(&h.body.stmts, hs, false);
                }
                self.defined = before;
                if let Some(f) = &t.finalizer {
                    self.list(&f.stmts, s, false);
                }
                self.defined = before;
            }
            _ => {}
        }
    }
    fn expr(&mut self, e: &a::Expr, s: ScopeId, proof: bool) {
        match e {
            a::Expr::Ident(n) => self.access(s, n.sym.as_str(), false, n.span, proof),
            a::Expr::Paren(p) => self.expr(&p.expr, s, proof),
            a::Expr::Assign(x) => {
                if let a::AssignTarget::Simple(a::SimpleAssignTarget::Member(m)) = &x.left {
                    let global_this_value = self.is_global_this_value(&m.obj, s);
                    if global_this_value
                        && s != self.g.script
                        && let Some(id) = self.script_property_binding(m)
                    {
                        self.source_property_writes.insert(id);
                    }
                    self.member(m, s, proof);
                    if global_this_value && let Some(prop_name) = Self::member_static_prop(m) {
                        if canonical(self.g, s, &prop_name).is_some() {
                            self.access(s, &prop_name, true, x.span, proof);
                        } else {
                            self.global_numeric_member(s, &prop_name, true, x.span, proof);
                        }
                    }
                }
                self.expr(&x.right, s, proof);
                if let a::AssignTarget::Simple(a::SimpleAssignTarget::Ident(n)) = &x.left {
                    let name = n.id.sym.as_str();
                    self.access(s, name, true, n.span, proof);
                }
            }
            a::Expr::Fn(f) => self.function(&f.function),
            a::Expr::Member(m) => {
                let global_this_value = self.is_global_this_value(&m.obj, s);
                self.member(m, s, proof);
                if global_this_value && let Some(prop_name) = Self::member_static_prop(m) {
                    self.global_numeric_member(s, &prop_name, false, m.span, proof);
                }
            }
            a::Expr::Call(c) => {
                if let a::Callee::Expr(e) = &c.callee {
                    self.expr(e, s, proof);
                }
                for arg in &c.args {
                    self.expr(&arg.expr, s, proof);
                }
            }
            a::Expr::Unary(u) => {
                if u.op == a::UnaryOp::Delete {
                    let mut target = u.arg.as_ref();
                    while let a::Expr::Paren(p) = target {
                        target = p.expr.as_ref();
                    }
                    if let a::Expr::Member(m) = target {
                        let global_this_value = self.is_global_this_value(&m.obj, s);
                        self.member(m, s, proof);
                        if global_this_value && let Some(prop_name) = Self::member_static_prop(m) {
                            self.global_numeric_member(s, &prop_name, false, m.span, false);
                            self.global_numeric_member(s, &prop_name, true, u.span, false);
                        }
                        return;
                    }
                }
                self.expr(&u.arg, s, proof);
            }
            a::Expr::Update(u) => {
                self.expr(&u.arg, s, false);
            }
            a::Expr::Bin(b) => {
                self.expr(&b.left, s, proof);
                self.expr(
                    &b.right,
                    s,
                    proof && !matches!(b.op, a::BinaryOp::LogicalAnd | a::BinaryOp::LogicalOr),
                );
            }
            a::Expr::Seq(v) => {
                for e in &v.exprs {
                    self.expr(e, s, proof);
                }
            }
            a::Expr::Cond(c) => {
                self.expr(&c.test, s, proof);
                let before = self.defined;
                self.expr(&c.cons, s, false);
                self.defined = before;
                self.expr(&c.alt, s, false);
                self.defined = before;
            }
            a::Expr::Array(v) => {
                for e in v.elems.iter().flatten() {
                    self.expr(&e.expr, s, proof);
                }
            }
            a::Expr::Object(v) => {
                for p in &v.props {
                    if let a::PropOrSpread::Prop(p) = p {
                        match p.as_ref() {
                            a::Prop::KeyValue(p) => {
                                if let a::PropName::Computed(k) = &p.key {
                                    self.expr(&k.expr, s, proof);
                                }
                                self.expr(&p.value, s, proof);
                            }
                            a::Prop::Getter(p) => self.function(&p.function),
                            a::Prop::Setter(p) => self.function(&p.function),
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    fn member(&mut self, m: &a::MemberExpr, s: ScopeId, proof: bool) {
        self.expr(&m.obj, s, proof);
        if let a::MemberProp::Computed(k) = &m.prop {
            self.expr(&k.expr, s, proof);
        }
    }
}
/// Add compiler binding identities only for newly writable fallback names.
/// Scope ownership/shadow rules remain the existing graph's rules.
pub(super) fn prepare(g: &mut ScopeGraph, script: &a::Script) -> Plan {
    let mut scan = Scan {
        g,
        plan: Plan::default(),
        deferred_access: 0,
        first: [None; NAMES.len()],
        defined: 0,
        global_this_aliases: HashSet::new(),
        source_property_writes: HashSet::new(),
    };
    for id in &g.scope(g.script).order {
        let b = g.binding(*id);
        if !b.fn_sites.is_empty() && index(&b.name).is_some() {
            scan.access(g.script, &b.name, true, b.first_span, true);
        }
    }
    scan.collect_aliases(&script.body, g.script);
    scan.list(&script.body, g.script, true);
    scan.plan.shared = scan.plan.mutated & scan.deferred_access != 0;
    let Scan {
        mut plan,
        first,
        global_this_aliases,
        source_property_writes,
        ..
    } = scan;
    let mut source_bindings: Vec<_> = source_property_writes.into_iter().collect();
    source_bindings.sort_unstable_by_key(|id| id.0);
    plan.shared |= !source_bindings.is_empty();
    plan.source_bindings = source_bindings;
    plan.global_this_aliases = global_this_aliases;
    for (i, span) in first.into_iter().enumerate() {
        if let Some(span) = span {
            let name = NAMES[i];
            if !g.scope(g.script).by_name.contains_key(name) {
                let id = BindingId(g.bindings.len() as u32);
                g.bindings.push(Binding {
                    id,
                    name: name.into(),
                    scope: g.script,
                    first_span: span,
                    fn_sites: Vec::new(),
                    alias: None,
                    written: true,
                });
                g.scopes[g.script.0 as usize]
                    .by_name
                    .insert(name.into(), id);
                g.scopes[g.script.0 as usize].order.push(id);
            }
        }
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_uri123_upper_owner_masks() {
        assert_eq!(
            NAMES,
            [
                "Object",
                "Math",
                "parseInt",
                "parseFloat",
                "isNaN",
                "isFinite",
                "encodeURIComponent",
                "decodeURIComponent",
                "encodeURI",
                "decodeURI",
                "gc",
                "print",
                "console",
                "globalThis"
            ]
        );
        for (source, mutated, initial, shared) in [
            ("encodeURI=1;encodeURI;", 1u16 << 8, 0u16, false),
            ("decodeURI=1;decodeURI;", 1 << 9, 0, false),
            ("encodeURI;encodeURI=1;", 1 << 8, 1 << 8, false),
            ("decodeURI;decodeURI=1;", 1 << 9, 1 << 9, false),
            (
                "function f(){return encodeURI;}encodeURI=1;",
                1 << 8,
                1 << 8,
                true,
            ),
            (
                "function f(){return decodeURI;}decodeURI=1;",
                1 << 9,
                1 << 9,
                true,
            ),
            (
                "function f(){return encodeURI+decodeURI;}encodeURI=1;decodeURI=2;",
                0x300,
                0x300,
                true,
            ),
            (
                "Object;Math;encodeURIComponent;decodeURIComponent;encodeURI;decodeURI;Object=1;Math=2;encodeURIComponent=3;decodeURIComponent=4;encodeURI=5;decodeURI=6;",
                0x3c3,
                0x3c3,
                false,
            ),
            (
                "function f(encodeURI,decodeURI){encodeURI=1;decodeURI=2;return encodeURI;}",
                0,
                0,
                false,
            ),
            ("gc=1;gc;", 1 << GC_INDEX, 0, false),
            ("gc;gc=1;", 1 << GC_INDEX, 1 << GC_INDEX, false),
            (
                "function f(){return gc;}gc=1;",
                1 << GC_INDEX,
                1 << GC_INDEX,
                true,
            ),
            ("function f(gc){return gc;}f(1);", 0, 0, false),
        ] {
            let (script, base) = crate::javascript::parser::parse_script(source, 0).unwrap();
            let mut graph = crate::javascript::scope::build(&script, source, 0, base).unwrap();
            let plan = prepare(&mut graph, &script);
            assert_eq!(
                (plan.mutated, plan.initial & plan.mutated, plan.shared),
                (mutated, initial, shared),
                "{source}"
            );
            let mut entry = 0;
            for i in 0..NAMES.len() as u8 {
                assert_eq!(plan.contains(i), mutated & (1u16 << i) != 0);
                if plan.contains(i) {
                    assert_eq!(plan.entry(i), entry);
                    entry += 1;
                }
            }
            assert_eq!(plan.count(), entry);
            eprintln!(
                "URI123_OWNER source={source:?} mutated={mutated} initial={initial} shared={shared} count={entry}"
            );
        }
    }

    #[test]
    fn global_this_numeric_delete_and_member_read_masks() {
        for (source, mutated, initial, shared) in [
            ("globalThis.parseInt('42');", 0u16, 0u16, false),
            ("delete globalThis.parseInt;", 1 << 2, 1 << 2, false),
            (
                "if(false) delete globalThis.parseInt; globalThis.parseInt('3');",
                1 << 2,
                1 << 2,
                false,
            ),
            (
                "var f=globalThis.parseInt; globalThis.parseInt=1;",
                1 << 2,
                1 << 2,
                false,
            ),
            (
                "globalThis.parseInt=1; delete globalThis.parseInt;",
                1 << 2,
                0,
                false,
            ),
            (
                "function f(){return globalThis.parseInt('3');} delete globalThis.parseInt;",
                1 << 2,
                1 << 2,
                true,
            ),
            ("delete globalThis.parseFloat;", 1 << 3, 1 << 3, false),
            ("delete globalThis.isNaN;", 1 << 4, 1 << 4, false),
            ("delete globalThis.isFinite;", 1 << 5, 1 << 5, false),
            (
                "function drop(){ delete g.parseInt; } var g = globalThis; drop();",
                1 << 2,
                1 << 2,
                true,
            ),
            (
                "function drop(){ delete g['parseInt']; } var g = globalThis; drop();",
                1 << 2,
                1 << 2,
                true,
            ),
            (
                "function f(){ var parseInt = function(x){ return x + 10; }; delete g.parseInt; return parseInt(5); } var g = globalThis;",
                1 << 2,
                1 << 2,
                true,
            ),
            (
                "function shadow(globalThis){ var g = globalThis; delete g.parseInt; }",
                0,
                0,
                false,
            ),
        ] {
            let (script, base) = crate::javascript::parser::parse_script(source, 0).unwrap();
            let mut graph = crate::javascript::scope::build(&script, source, 0, base).unwrap();
            let plan = prepare(&mut graph, &script);
            assert_eq!(
                (plan.mutated, plan.initial & plan.mutated, plan.shared),
                (mutated, initial, shared),
                "{source}"
            );
        }
    }
}
