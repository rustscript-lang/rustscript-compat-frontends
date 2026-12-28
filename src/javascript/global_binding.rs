//! Canonical owners and bounded initializedness for writable global names.
use super::scope::{Binding, BindingId, ScopeGraph, ScopeId, ScopeKind};
use std::collections::{HashMap, HashSet, VecDeque};
use swc_common::Span;
use swc_ecma_ast as a;

pub(super) const NAMES: [&str; 16] = [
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
    "setTimeout",
    "clearTimeout",
];
pub(super) const GC_INDEX: u8 = 10;
pub(super) const PRINT_INDEX: u8 = 11;
pub(super) const CONSOLE_INDEX: u8 = 12;
pub(super) const GLOBAL_THIS_INDEX: u8 = 13;
pub(super) const SET_TIMEOUT_INDEX: u8 = 14;
pub(super) const CLEAR_TIMEOUT_INDEX: u8 = 15;
pub(super) fn set_timeout_requested(plan: &Plan) -> bool {
    plan.initial & (1 << SET_TIMEOUT_INDEX) != 0
}
pub(super) fn clear_timeout_requested(plan: &Plan) -> bool {
    plan.initial & (1 << CLEAR_TIMEOUT_INDEX) != 0
}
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
    /// The source references a same-VM fragment consumer (`eval` or `load`),
    /// so every script binding is published in the shared environment: the
    /// fragment reaches enclosing globals by name, and a name is only
    /// reachable when its value lives in the environment node rather than in
    /// a script-frame local slot.
    pub eval_pinned: bool,
    /// The source references `eval` or `load`, independent of whether it
    /// publishes any script binding. The enclosing realm's permanent-root
    /// layout is published for every such source: a fragment reads roots
    /// whether or not the parent also published an environment.
    pub family_reference: bool,
    /// Fragment mode only: the enclosing program's environment layout, pinned
    /// at eval-compile time. The fragment emits helpers with exactly this
    /// entry count and reads/writes entries of this node; it allocates no
    /// environment of its own.
    pub pinned: Option<super::super::runtime::eval::PinnedGlobals>,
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
        match &self.pinned {
            Some(pinned) => pinned.count,
            None => self.builtin_count() + self.source_bindings.len() as i64,
        }
    }
    pub fn source_entry(&self, id: BindingId) -> Option<i64> {
        self.source_bindings
            .iter()
            .position(|candidate| *candidate == id)
            .map(|index| self.builtin_count() + index as i64)
    }
    /// Fragment mode: entry index of an enclosing-realm global name.
    pub fn pinned_entry(&self, name: &str) -> Option<i64> {
        self.pinned.as_ref()?.entries.get(name).copied()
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
/// Program-order position of a call site.
///
/// `path` is the chain of source offsets that reaches the site: the first
/// element names the call site in the script body, the second the call site in
/// the body that call entered, and so on. Lexicographic comparison of chains is
/// program order, because both sides of a comparison name the same body at
/// every level their prefixes share: a longer chain extends the call that
/// contains it, and the first differing element names an earlier or later site
/// within one body.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct CallOrder {
    path: Vec<u32>,
    /// The site can execute more than once: it sits in a loop body, or the call
    /// chain reaching it does. Earlier sites in the same body can then run
    /// again after it, on the loop back edge.
    repeat: bool,
}

impl CallOrder {
    /// Position of a call site inside the body currently being scanned.
    ///
    /// The position is the end of the call expression, not its start: the
    /// callee expression and every argument are evaluated before the callee
    /// body runs, so an effect an argument call creates is live when the
    /// enclosing call's body starts. Anchoring at the start instead would
    /// order an enclosing call before the argument effects its body observes.
    fn at(&self, span: Span, in_loop: bool) -> CallOrder {
        let mut path = self.path.clone();
        path.push(span.hi.0);
        CallOrder {
            path,
            repeat: self.repeat || in_loop,
        }
    }

    /// Position of a function that the script never calls: it may run only
    /// after the whole script body, so no earlier site can observe effects it
    /// creates.
    fn script_exit() -> CallOrder {
        CallOrder {
            path: vec![u32::MAX],
            repeat: false,
        }
    }

    /// Whether an effect created at `earlier` can be live at `self`.
    fn may_execute_after(&self, earlier: &CallOrder) -> bool {
        if self.path == earlier.path {
            return true;
        }
        if earlier.path.is_empty() {
            return true;
        }
        if self.path.starts_with(&earlier.path) {
            return true;
        }
        if earlier.path.starts_with(&self.path) {
            // The creating call runs inside this call, so the remainder of this
            // body and the outer aliases it derives there follow the effect.
            // Re-deriving those rescans sites that precede the nested call too;
            // that is the conservative half of this otherwise-ordered rule.
            return true;
        }
        self.path > earlier.path || self.repeat
    }

    /// Whether a creation observed at `self` may start executing before one
    /// observed at `other`, ignoring repetition.
    ///
    /// Distinct call sites must stay distinct: folding an earlier site into a
    /// later one would move a creation observation after calls that really
    /// observe it. Keeping the earliest observation only ever propagates
    /// effects to more contexts, never fewer.
    fn may_execute_before(&self, other: &CallOrder) -> bool {
        if self.path == other.path {
            return false;
        }
        if self.path.starts_with(&other.path) {
            // `self` runs inside the call at `other`, so it starts later.
            return false;
        }
        if other.path.starts_with(&self.path) {
            return true;
        }
        self.path < other.path
    }

    /// Whether the two sites are one call repeated through itself: one path
    /// extends the other, so the function is re-entered from its own body
    /// (possibly mutually). Such observations fold to the enclosing site.
    fn same_recursion(&self, other: &CallOrder) -> bool {
        self.path.starts_with(&other.path) || other.path.starts_with(&self.path)
    }
}

struct Scan<'a> {
    g: &'a ScopeGraph,
    plan: Plan,
    deferred_access: u16,
    first: [Option<Span>; NAMES.len()],
    defined: u16,
    global_this_aliases: HashSet<BindingId>,
    used_aliases: HashSet<BindingId>,
    deferred_functions: Vec<&'a a::Function>,
    fn_indices: HashMap<usize, usize>,
    fn_decls: HashMap<BindingId, Vec<usize>>,
    reassigned_fn_bindings: HashSet<BindingId>,
    any_script_fn_reassigned: bool,
    called_functions: HashSet<usize>,
    /// Queued call contexts keyed by their distinct live alias set. Each
    /// context keeps every distinct program-order site observed for it: two
    /// sibling sites must be scanned separately, because folding the earlier
    /// one into the later one would let effects created at the later site
    /// escape calls that execute in between. Recursive re-entry through the
    /// same context folds back to its enclosing site with `repeat` set, so
    /// the set stays finite.
    queued_calls: HashMap<(usize, Vec<BindingId>), Vec<CallOrder>>,
    call_worklist: VecDeque<(usize, Vec<BindingId>, CallOrder)>,
    /// Outer aliases created by a function body, with the earliest
    /// program-order site at which a call created them. A later observation
    /// never moves this forward, and an earlier one replaces it and repropagates.
    fn_created_outer_aliases: HashMap<BindingId, CallOrder>,
    /// Program-order position of the call chain currently being scanned.
    order: CallOrder,
    /// Syntactic loop nesting of the body currently being scanned.
    loop_depth: u32,
    source_property_writes: HashSet<BindingId>,
    /// A member write inside a function body that the static
    /// `globalThis.<name> = value` sync cannot select: the receiver is not a
    /// statically known `globalThis`/alias, or the key is computed. Every
    /// script binding must then live in the shared environment, because the
    /// write only learns which binding it targets at run time and the script
    /// frame's local slot is unreachable from the callee.
    untracked_member_put: bool,
    /// Fragment mode: the enclosing realm's pinned environment layout.
    pinned: Option<super::super::runtime::eval::PinnedGlobals>,
    /// Fragment mode: the source reads at least one name from that layout.
    pinned_reference: bool,
}
impl<'a> Scan<'a> {
    fn binding(&self, mut scope: ScopeId, name: &str) -> Option<BindingId> {
        loop {
            if let Some(id) = self.g.scope(scope).by_name.get(name).copied() {
                return Some(id);
            }
            scope = self.g.scope(scope).parent?;
        }
    }

    /// Records that the source names a same-VM fragment consumer (`eval` or
    /// `load`).
    ///
    /// Code compiled through either name runs as an appended fragment of the
    /// enclosing realm and addresses that realm's globals by name, so the
    /// enclosing program must publish every script binding into the shared
    /// environment (see the `eval_pinned` handling below).
    /// A binding of the same name outside the script scope shadows it and the
    /// pin is unnecessary. A script-scope binding spelled `eval`/`load` really
    /// does replace the global one, and over-approximating there only costs
    /// environment entries, never correctness, so an unresolved name pins
    /// too.
    fn note_family_reference(&mut self, name: &str, scope: ScopeId) {
        if !matches!(name, "eval" | "load" | "Function") {
            return;
        }
        if self
            .binding(scope, name)
            .is_some_and(|id| self.g.binding(id).scope != self.g.script)
        {
            return;
        }
        self.plan.family_reference = true;
        self.plan.eval_pinned = true;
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

    fn record_global_this_receiver(&mut self, expression: &a::Expr, scope: ScopeId) -> bool {
        let mut expr = expression;
        while let a::Expr::Paren(paren) = expr {
            expr = &paren.expr;
        }
        let a::Expr::Ident(ident) = expr else {
            return false;
        };
        let name = ident.sym.as_str();
        if name == "globalThis" && self.defined & (1 << GLOBAL_THIS_INDEX) == 0 {
            return self
                .binding(scope, name)
                .is_none_or(|id| self.g.binding(id).scope == self.g.script);
        }
        if let Some(id) = self.binding(scope, name)
            && self.global_this_aliases.contains(&id)
        {
            self.used_aliases.insert(id);
            return true;
        }
        false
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
        self.note_family_reference(name, scope);
        if self.binding(scope, name).is_none()
            && index(name).is_none()
            && self
                .pinned
                .as_ref()
                .is_some_and(|pinned| pinned.entries.contains_key(name))
        {
            // A fragment reads this name from the enclosing realm's pinned
            // environment, so the fragment must lower on the realm route and
            // emit the environment helpers pinned to that layout.
            self.pinned_reference = true;
        }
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
    fn variable_owner(&self, mut scope: ScopeId) -> ScopeId {
        loop {
            match self.g.scope(scope).kind {
                ScopeKind::Script | ScopeKind::Function => return scope,
                ScopeKind::Catch => {
                    scope = self.g.scope(scope).parent.expect("catch scope has parent");
                }
            }
        }
    }

    fn is_ancestor_scope(&self, ancestor: ScopeId, mut scope: ScopeId) -> bool {
        while let Some(parent) = self.g.scope(scope).parent {
            if parent == ancestor {
                return true;
            }
            scope = parent;
        }
        false
    }

    fn is_pure_fn_binding(&self, id: BindingId) -> bool {
        self.fn_decls.contains_key(&id)
            && !self.reassigned_fn_bindings.contains(&id)
            && !(self.any_script_fn_reassigned && self.g.binding(id).scope == self.g.script)
    }

    fn register_function(&mut self, f: &'a a::Function) -> usize {
        let ptr = f as *const a::Function as usize;
        if let Some(&idx) = self.fn_indices.get(&ptr) {
            return idx;
        }
        let idx = self.deferred_functions.len();
        self.deferred_functions.push(f);
        self.fn_indices.insert(ptr, idx);
        idx
    }

    fn collect_stmts(&mut self, ss: &'a [a::Stmt], s: ScopeId) {
        for st in ss {
            self.collect_stmt(st, s);
        }
    }

    fn collect_function_body(&mut self, f: &'a a::Function) {
        if let Some(&fs) = self.g.function_scopes.get(&(f.span.lo.0, f.span.hi.0))
            && let Some(b) = &f.body
        {
            self.collect_stmts(&b.stmts, fs);
        }
    }

    fn collect_var(&mut self, d: &'a a::VarDecl, s: ScopeId) {
        for v in &d.decls {
            if let Some(e) = &v.init {
                if let a::Pat::Ident(n) = &v.name
                    && let Some(id) = self.binding(s, n.id.sym.as_str())
                {
                    self.reassigned_fn_bindings.insert(id);
                }
                self.collect_expr(e, s);
            }
        }
    }

    fn collect_stmt(&mut self, st: &'a a::Stmt, s: ScopeId) {
        match st {
            a::Stmt::Decl(a::Decl::Var(d)) => self.collect_var(d, s),
            a::Stmt::Decl(a::Decl::Fn(d)) => {
                let idx = self.register_function(&d.function);
                let owner = self.variable_owner(s);
                if let Some(&id) = self.g.scope(owner).by_name.get(d.ident.sym.as_str()) {
                    let targets = self.fn_decls.entry(id).or_default();
                    if !targets.contains(&idx) {
                        targets.push(idx);
                    }
                }
                self.collect_function_body(&d.function);
            }
            a::Stmt::Expr(e) => self.collect_expr(&e.expr, s),
            a::Stmt::Block(b) => self.collect_stmts(&b.stmts, s),
            a::Stmt::Return(r) => {
                if let Some(e) = &r.arg {
                    self.collect_expr(e, s);
                }
            }
            a::Stmt::Throw(t) => self.collect_expr(&t.arg, s),
            a::Stmt::If(b) => {
                self.collect_expr(&b.test, s);
                self.collect_stmt(&b.cons, s);
                if let Some(e) = &b.alt {
                    self.collect_stmt(e, s);
                }
            }
            a::Stmt::While(l) => {
                self.collect_expr(&l.test, s);
                self.collect_stmt(&l.body, s);
            }
            a::Stmt::DoWhile(l) => {
                self.collect_stmt(&l.body, s);
                self.collect_expr(&l.test, s);
            }
            a::Stmt::For(l) => {
                if let Some(i) = &l.init {
                    match i {
                        a::VarDeclOrExpr::VarDecl(d) => self.collect_var(d, s),
                        a::VarDeclOrExpr::Expr(e) => self.collect_expr(e, s),
                    }
                }
                if let Some(e) = &l.test {
                    self.collect_expr(e, s);
                }
                if let Some(e) = &l.update {
                    self.collect_expr(e, s);
                }
                self.collect_stmt(&l.body, s);
            }
            a::Stmt::ForOf(l) => {
                match &l.left {
                    a::ForHead::VarDecl(d) => {
                        for v in &d.decls {
                            if let a::Pat::Ident(n) = &v.name
                                && let Some(id) = self.binding(s, n.id.sym.as_str())
                            {
                                self.reassigned_fn_bindings.insert(id);
                            }
                        }
                    }
                    a::ForHead::Pat(p) => match p.as_ref() {
                        a::Pat::Ident(n) => {
                            if let Some(id) = self.binding(s, n.id.sym.as_str()) {
                                self.reassigned_fn_bindings.insert(id);
                            }
                        }
                        a::Pat::Expr(e) => self.collect_expr(e, s),
                        _ => {}
                    },
                    _ => {}
                }
                self.collect_expr(&l.right, s);
                self.collect_stmt(&l.body, s);
            }
            a::Stmt::Labeled(l) => self.collect_stmt(&l.body, s),
            a::Stmt::Switch(v) => {
                self.collect_expr(&v.discriminant, s);
                for c in &v.cases {
                    if let Some(e) = &c.test {
                        self.collect_expr(e, s);
                    }
                    self.collect_stmts(&c.cons, s);
                }
            }
            a::Stmt::Try(t) => {
                self.collect_stmts(&t.block.stmts, s);
                if let Some(h) = &t.handler {
                    let hs = self
                        .g
                        .catch_scopes
                        .get(&(h.span.lo.0, h.span.hi.0))
                        .copied()
                        .unwrap_or(s);
                    self.collect_stmts(&h.body.stmts, hs);
                }
                if let Some(f) = &t.finalizer {
                    self.collect_stmts(&f.stmts, s);
                }
            }
            _ => {}
        }
    }

    fn collect_expr(&mut self, e: &'a a::Expr, s: ScopeId) {
        match e {
            a::Expr::Paren(p) => self.collect_expr(&p.expr, s),
            a::Expr::Assign(x) => {
                match &x.left {
                    a::AssignTarget::Simple(a::SimpleAssignTarget::Ident(n)) => {
                        if let Some(id) = self.binding(s, n.id.sym.as_str()) {
                            self.reassigned_fn_bindings.insert(id);
                        }
                    }
                    a::AssignTarget::Simple(a::SimpleAssignTarget::Member(m)) => {
                        self.collect_expr(&m.obj, s);
                        if let a::MemberProp::Computed(k) = &m.prop {
                            self.collect_expr(&k.expr, s);
                        }
                    }
                    _ => {}
                }
                self.collect_expr(&x.right, s);
            }
            a::Expr::Fn(f) => {
                self.register_function(&f.function);
                self.collect_function_body(&f.function);
            }
            a::Expr::Member(m) => {
                self.collect_expr(&m.obj, s);
                if let a::MemberProp::Computed(k) = &m.prop {
                    self.collect_expr(&k.expr, s);
                }
            }
            a::Expr::Call(c) => {
                if let a::Callee::Expr(e) = &c.callee {
                    self.collect_expr(e, s);
                }
                for arg in &c.args {
                    self.collect_expr(&arg.expr, s);
                }
            }
            a::Expr::New(n) => {
                self.collect_expr(&n.callee, s);
                if let Some(args) = &n.args {
                    for arg in args {
                        self.collect_expr(&arg.expr, s);
                    }
                }
            }
            a::Expr::Unary(u) => self.collect_expr(&u.arg, s),
            a::Expr::Update(u) => {
                if let a::Expr::Ident(ident) = u.arg.as_ref()
                    && let Some(id) = self.binding(s, ident.sym.as_str())
                {
                    self.reassigned_fn_bindings.insert(id);
                }
                self.collect_expr(&u.arg, s);
            }
            a::Expr::Bin(b) => {
                self.collect_expr(&b.left, s);
                self.collect_expr(&b.right, s);
            }
            a::Expr::Seq(v) => {
                for e in &v.exprs {
                    self.collect_expr(e, s);
                }
            }
            a::Expr::Cond(c) => {
                self.collect_expr(&c.test, s);
                self.collect_expr(&c.cons, s);
                self.collect_expr(&c.alt, s);
            }
            a::Expr::Array(v) => {
                for e in v.elems.iter().flatten() {
                    self.collect_expr(&e.expr, s);
                }
            }
            a::Expr::Object(v) => {
                for p in &v.props {
                    if let a::PropOrSpread::Prop(p) = p {
                        match p.as_ref() {
                            a::Prop::KeyValue(p) => {
                                if let a::PropName::Computed(k) = &p.key {
                                    self.collect_expr(&k.expr, s);
                                }
                                self.collect_expr(&p.value, s);
                            }
                            a::Prop::Getter(p) => {
                                self.register_function(&p.function);
                                self.collect_function_body(&p.function);
                            }
                            a::Prop::Setter(p) => {
                                self.register_function(&p.function);
                                self.collect_function_body(&p.function);
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn alias_snapshot(&self) -> Vec<BindingId> {
        let mut ids: Vec<BindingId> = self.global_this_aliases.iter().copied().collect();
        for (&id, created) in &self.fn_created_outer_aliases {
            if !self.global_this_aliases.contains(&id) && self.order.may_execute_after(created) {
                ids.push(id);
            }
        }
        ids.sort_unstable_by_key(|id| id.0);
        ids
    }

    fn enqueue_fn(&mut self, fn_idx: usize, aliases: Vec<BindingId>, order: CallOrder) {
        self.called_functions.insert(fn_idx);
        let key = (fn_idx, aliases);
        let orders = self.queued_calls.entry(key.clone()).or_default();
        if orders.contains(&order) {
            // Exact (function, live set, position) observation: already queued
            // or scanned, so scheduling it again cannot add information.
            return;
        }
        if let Some(index) = orders.iter().position(|queued| queued.path == order.path) {
            // Same site and live set, but now known to run more than once.
            // Rescan once so body sites inherit the repetition, which lets
            // later-created effects reach them on the back edge.
            if order.repeat && !orders[index].repeat {
                orders[index].repeat = true;
                let order = orders[index].clone();
                self.call_worklist.push_back((key.0, key.1, order));
            }
            return;
        }
        let mut related = Vec::new();
        let mut kept = Vec::new();
        for queued in std::mem::take(orders) {
            if queued.same_recursion(&order) {
                related.push(queued);
            } else {
                kept.push(queued);
            }
        }
        if related.is_empty() {
            kept.push(order.clone());
            *orders = kept;
            self.call_worklist.push_back((key.0, key.1, order));
            return;
        }
        // The function was re-entered through one of its own (or a mutual)
        // call sites. Fold the chain to its shortest site and mark it
        // repeating: every body site may then observe every iteration's
        // effects. Keeping one entry per enclosing site keeps this finite.
        let mut folded = CallOrder {
            path: order.path,
            repeat: true,
        };
        let mut prior_repeat = false;
        for queued in &related {
            prior_repeat |= queued.repeat;
            if queued.path.len() < folded.path.len() {
                folded.path.clone_from(&queued.path);
            }
        }
        let changed = related.len() > 1 || related[0].path != folded.path || !prior_repeat;
        kept.push(folded.clone());
        *orders = kept;
        if changed {
            self.call_worklist.push_back((key.0, key.1, folded));
        }
    }

    fn record_call(&mut self, callee: Option<&a::Expr>, s: ScopeId, span: Span) {
        let aliases = self.alias_snapshot();
        let order = self.order.at(span, self.loop_depth > 0);
        if let Some(mut expr) = callee {
            while let a::Expr::Paren(p) = expr {
                expr = &p.expr;
            }
            match expr {
                a::Expr::Fn(f) => {
                    if let Some(&idx) = self
                        .fn_indices
                        .get(&(&*f.function as *const a::Function as usize))
                    {
                        self.enqueue_fn(idx, aliases, order);
                        return;
                    }
                }
                a::Expr::Ident(ident) => {
                    if let Some(id) = self.binding(s, ident.sym.as_str())
                        && self.is_pure_fn_binding(id)
                        && let Some(targets) = self.fn_decls.get(&id).cloned()
                    {
                        for idx in targets {
                            self.enqueue_fn(idx, aliases.clone(), order.clone());
                        }
                        return;
                    }
                }
                _ => {}
            }
        }
        for idx in 0..self.deferred_functions.len() {
            self.enqueue_fn(idx, aliases.clone(), order.clone());
        }
    }

    fn scan_deferred_functions(&mut self) {
        // Top-level statement scanning has finished; this is the alias set the
        // script body exits with.
        let script_exit_aliases = self.alias_snapshot();
        self.run_call_worklist();
        // A function the script never calls can still be entered from outside.
        // Scan it at the script-exit position: effects created earlier reach it
        // there, and effects it creates never reach a real call site that
        // precedes them.
        let pending: Vec<usize> = (0..self.deferred_functions.len())
            .filter(|idx| !self.called_functions.contains(idx))
            .collect();
        if pending.is_empty() {
            return;
        }
        let mut aliases = script_exit_aliases;
        for &id in self.fn_created_outer_aliases.keys() {
            if !aliases.contains(&id) {
                aliases.push(id);
            }
        }
        aliases.sort_unstable_by_key(|id| id.0);
        let order = CallOrder::script_exit();
        for idx in pending {
            self.enqueue_fn(idx, aliases.clone(), order.clone());
        }
        self.run_call_worklist();
    }

    fn run_call_worklist(&mut self) {
        while let Some((idx, aliases, order)) = self.call_worklist.pop_front() {
            // Folded recursion chains and replaced observations can leave
            // stale entries behind; only exact queued observations are scanned.
            if !self
                .queued_calls
                .get(&(idx, aliases.clone()))
                .is_some_and(|orders| orders.contains(&order))
            {
                continue;
            }
            let f = self.deferred_functions[idx];
            if let Some(&s) = self.g.function_scopes.get(&(f.span.lo.0, f.span.hi.0))
                && let Some(b) = &f.body
            {
                self.order = order.clone();
                self.loop_depth = 0;
                self.global_this_aliases = aliases.iter().copied().collect();
                self.list(&b.stmts, s, false);
                let mut propagate = false;
                for &id in &self.global_this_aliases {
                    if aliases.contains(&id) || !self.is_ancestor_scope(self.g.binding(id).scope, s)
                    {
                        continue;
                    }
                    // Record creation at its earliest observed site. A later
                    // observation keeps the stored order; an earlier one
                    // replaces it, because calls between the two sites really
                    // do observe the alias.
                    let replace = match self.fn_created_outer_aliases.get(&id) {
                        Some(prev) => order.may_execute_before(prev),
                        None => true,
                    };
                    if replace {
                        self.fn_created_outer_aliases.insert(id, order.clone());
                        propagate = true;
                    }
                }
                if propagate {
                    let created: Vec<(BindingId, CallOrder)> = self
                        .fn_created_outer_aliases
                        .iter()
                        .map(|(id, at)| (*id, at.clone()))
                        .collect();
                    let existing: Vec<((usize, Vec<BindingId>), CallOrder)> = self
                        .queued_calls
                        .iter()
                        .flat_map(|(key, orders)| {
                            orders.iter().map(move |at| (key.clone(), at.clone()))
                        })
                        .collect();
                    for ((prev_idx, mut prev_aliases), prev_order) in existing {
                        let mut grew = false;
                        for (id, at) in &created {
                            if !prev_aliases.contains(id) && prev_order.may_execute_after(at) {
                                prev_aliases.push(*id);
                                grew = true;
                            }
                        }
                        if grew {
                            prev_aliases.sort_unstable_by_key(|id| id.0);
                            self.enqueue_fn(prev_idx, prev_aliases, prev_order);
                        }
                    }
                }
            }
        }
    }
    fn list(&mut self, ss: &'a [a::Stmt], s: ScopeId, proof: bool) {
        for st in ss {
            self.stmt(st, s, proof);
        }
    }
    fn var(&mut self, d: &'a a::VarDecl, s: ScopeId, proof: bool) {
        for v in &d.decls {
            if let Some(e) = &v.init {
                let global_this_value = self.is_global_this_value(e, s);
                self.expr(e, s, proof);
                if let a::Pat::Ident(n) = &v.name {
                    self.access(s, n.id.sym.as_str(), true, n.span, proof);
                    if let Some(id) = self.binding(s, n.id.sym.as_str()) {
                        if global_this_value {
                            self.global_this_aliases.insert(id);
                        } else {
                            self.global_this_aliases.remove(&id);
                        }
                    }
                }
            }
        }
    }
    fn stmt(&mut self, st: &'a a::Stmt, s: ScopeId, proof: bool) {
        match st {
            a::Stmt::Decl(a::Decl::Var(d)) => self.var(d, s, proof),
            a::Stmt::Decl(a::Decl::Fn(_)) => {}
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
                let aliases_before = self.global_this_aliases.clone();
                self.stmt(&b.cons, s, false);
                self.defined = before;
                let cons_aliases =
                    std::mem::replace(&mut self.global_this_aliases, aliases_before);
                if let Some(e) = &b.alt {
                    self.stmt(e, s, false);
                }
                self.global_this_aliases.extend(cons_aliases);
                self.defined = before;
            }
            a::Stmt::While(l) => {
                let aliases_before = self.global_this_aliases.clone();
                self.loop_depth += 1;
                loop {
                    let iter_start = self.global_this_aliases.clone();
                    self.expr(&l.test, s, false);
                    self.stmt(&l.body, s, false);
                    let mut next = iter_start.clone();
                    next.extend(self.global_this_aliases.iter().copied());
                    if next.len() == iter_start.len() {
                        self.global_this_aliases = next;
                        break;
                    }
                    self.global_this_aliases = next;
                }
                self.loop_depth -= 1;
                self.global_this_aliases.extend(aliases_before);
            }
            a::Stmt::DoWhile(l) => {
                self.loop_depth += 1;
                loop {
                    let iter_start = self.global_this_aliases.clone();
                    self.stmt(&l.body, s, false);
                    self.expr(&l.test, s, false);
                    let mut next = iter_start.clone();
                    next.extend(self.global_this_aliases.iter().copied());
                    if next.len() == iter_start.len() {
                        self.global_this_aliases = next;
                        break;
                    }
                    self.global_this_aliases = next;
                }
                self.loop_depth -= 1;
            }
            a::Stmt::For(l) => {
                self.loop_depth += 1;
                if let Some(i) = &l.init {
                    match i {
                        a::VarDeclOrExpr::VarDecl(d) => self.var(d, s, false),
                        a::VarDeclOrExpr::Expr(e) => self.expr(e, s, false),
                    }
                }
                let aliases_before = self.global_this_aliases.clone();
                loop {
                    let iter_start = self.global_this_aliases.clone();
                    if let Some(e) = &l.test {
                        self.expr(e, s, false);
                    }
                    self.stmt(&l.body, s, false);
                    if let Some(e) = &l.update {
                        self.expr(e, s, false);
                    }
                    let mut next = iter_start.clone();
                    next.extend(self.global_this_aliases.iter().copied());
                    if next.len() == iter_start.len() {
                        self.global_this_aliases = next;
                        break;
                    }
                    self.global_this_aliases = next;
                }
                self.loop_depth -= 1;
                self.global_this_aliases.extend(aliases_before);
            }
            a::Stmt::ForOf(l) => {
                self.expr(&l.right, s, false);
                let aliases_before = self.global_this_aliases.clone();
                self.loop_depth += 1;
                loop {
                    let iter_start = self.global_this_aliases.clone();
                    match &l.left {
                        a::ForHead::VarDecl(d) => {
                            for v in &d.decls {
                                if let a::Pat::Ident(n) = &v.name {
                                    self.access(s, n.id.sym.as_str(), true, n.span, false);
                                    if let Some(id) = self.binding(s, n.id.sym.as_str()) {
                                        self.global_this_aliases.remove(&id);
                                    }
                                }
                            }
                        }
                        a::ForHead::Pat(p) => match p.as_ref() {
                            a::Pat::Ident(n) => {
                                self.access(s, n.id.sym.as_str(), true, n.span, false);
                                if let Some(id) = self.binding(s, n.id.sym.as_str()) {
                                    self.global_this_aliases.remove(&id);
                                }
                            }
                            a::Pat::Expr(e) => {
                                if let a::Expr::Member(m) = e.as_ref() {
                                    let global_this_value = self.is_global_this_value(&m.obj, s);
                                    if s != self.g.script
                                        && !(global_this_value
                                            && Self::member_static_prop(m).is_some())
                                    {
                                        self.untracked_member_put = true;
                                    }
                                    self.member(m, s, false);
                                } else {
                                    self.expr(e, s, false);
                                }
                            }
                            _ => {}
                        },
                        _ => {}
                    }
                    self.stmt(&l.body, s, false);
                    let mut next = iter_start.clone();
                    next.extend(self.global_this_aliases.iter().copied());
                    if next.len() == iter_start.len() {
                        self.global_this_aliases = next;
                        break;
                    }
                    self.global_this_aliases = next;
                }
                self.loop_depth -= 1;
                self.global_this_aliases.extend(aliases_before);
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
                let aliases_before = self.global_this_aliases.clone();
                self.list(&t.block.stmts, s, false);
                self.defined = before;
                let mut merged_aliases = self.global_this_aliases.clone();
                merged_aliases.extend(aliases_before.iter().copied());
                if let Some(h) = &t.handler {
                    self.global_this_aliases = merged_aliases.clone();
                    let hs = self
                        .g
                        .catch_scopes
                        .get(&(h.span.lo.0, h.span.hi.0))
                        .copied()
                        .unwrap_or(s);
                    self.list(&h.body.stmts, hs, false);
                    merged_aliases.extend(self.global_this_aliases.iter().copied());
                }
                self.global_this_aliases = merged_aliases;
                self.defined = before;
                if let Some(f) = &t.finalizer {
                    self.list(&f.stmts, s, false);
                }
                self.defined = before;
            }
            _ => {}
        }
    }
    fn expr(&mut self, e: &'a a::Expr, s: ScopeId, proof: bool) {
        match e {
            a::Expr::Ident(n) => self.access(s, n.sym.as_str(), false, n.span, proof),
            a::Expr::Paren(p) => self.expr(&p.expr, s, proof),
            a::Expr::Assign(x) => {
                if let a::AssignTarget::Simple(a::SimpleAssignTarget::Member(m)) = &x.left {
                    let global_this_value = self.record_global_this_receiver(&m.obj, s);
                    if s != self.g.script
                        && !(global_this_value && Self::member_static_prop(m).is_some())
                    {
                        self.untracked_member_put = true;
                    }
                    if global_this_value {
                        if let Some(id) = self.script_property_binding(m) {
                            if s != self.g.script {
                                self.source_property_writes.insert(id);
                            }
                            self.reassigned_fn_bindings.insert(id);
                        } else if Self::member_static_prop(m).is_none() {
                            self.any_script_fn_reassigned = true;
                        }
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
                let global_this_rhs =
                    x.op == a::AssignOp::Assign && self.is_global_this_value(&x.right, s);
                self.expr(&x.right, s, proof);
                if let a::AssignTarget::Simple(a::SimpleAssignTarget::Ident(n)) = &x.left {
                    let name = n.id.sym.as_str();
                    if let Some(id) = self.binding(s, name) {
                        if global_this_rhs {
                            self.global_this_aliases.insert(id);
                        } else {
                            self.global_this_aliases.remove(&id);
                        }
                    }
                    self.access(s, name, true, n.span, proof);
                }
            }
            a::Expr::Fn(_) => {}
            a::Expr::Member(m) => {
                let global_this_value = self.record_global_this_receiver(&m.obj, s);
                self.member(m, s, proof);
                if global_this_value && let Some(prop_name) = Self::member_static_prop(m) {
                    self.global_numeric_member(s, &prop_name, false, m.span, proof);
                }
            }
            a::Expr::Call(c) => {
                let callee_expr = match &c.callee {
                    a::Callee::Expr(e) => {
                        self.expr(e, s, proof);
                        Some(e.as_ref())
                    }
                    _ => None,
                };
                for arg in &c.args {
                    self.expr(&arg.expr, s, proof);
                }
                self.record_call(callee_expr, s, c.span);
            }
            a::Expr::New(n) => {
                self.expr(&n.callee, s, proof);
                if let Some(args) = &n.args {
                    for arg in args {
                        self.expr(&arg.expr, s, proof);
                    }
                }
                self.record_call(Some(n.callee.as_ref()), s, n.span);
            }
            a::Expr::Unary(u) => {
                if u.op == a::UnaryOp::Delete {
                    let mut target = u.arg.as_ref();
                    while let a::Expr::Paren(p) = target {
                        target = p.expr.as_ref();
                    }
                    if let a::Expr::Member(m) = target {
                        let global_this_value = self.record_global_this_receiver(&m.obj, s);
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
                if let a::Expr::Ident(ident) = u.arg.as_ref()
                    && let Some(id) = self.binding(s, ident.sym.as_str())
                {
                    self.global_this_aliases.remove(&id);
                }
                if let a::Expr::Member(m) = u.arg.as_ref() {
                    let global_this_value = self.is_global_this_value(&m.obj, s);
                    if s != self.g.script
                        && !(global_this_value && Self::member_static_prop(m).is_some())
                    {
                        self.untracked_member_put = true;
                    }
                }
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
                let aliases_before = self.global_this_aliases.clone();
                self.expr(&c.cons, s, false);
                self.defined = before;
                let cons_aliases =
                    std::mem::replace(&mut self.global_this_aliases, aliases_before);
                self.expr(&c.alt, s, false);
                self.global_this_aliases.extend(cons_aliases);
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
                            a::Prop::Getter(_) | a::Prop::Setter(_) => {}
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    fn member(&mut self, m: &'a a::MemberExpr, s: ScopeId, proof: bool) {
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
        used_aliases: HashSet::new(),
        deferred_functions: Vec::new(),
        fn_indices: HashMap::new(),
        fn_decls: HashMap::new(),
        reassigned_fn_bindings: HashSet::new(),
        any_script_fn_reassigned: false,
        called_functions: HashSet::new(),
        queued_calls: HashMap::new(),
        call_worklist: VecDeque::new(),
        fn_created_outer_aliases: HashMap::new(),
        order: CallOrder::default(),
        loop_depth: 0,
        source_property_writes: HashSet::new(),
        untracked_member_put: false,
        pinned: if super::lowerer::fragment_mode() {
            super::lowerer::pinned_globals()
        } else {
            None
        },
        pinned_reference: false,
    };
    scan.collect_stmts(&script.body, g.script);
    for id in &g.scope(g.script).order {
        let b = g.binding(*id);
        if !b.fn_sites.is_empty() && index(&b.name).is_some() {
            scan.access(g.script, &b.name, true, b.first_span, true);
        }
    }
    scan.list(&script.body, g.script, true);
    scan.scan_deferred_functions();
    scan.plan.shared = scan.plan.mutated & scan.deferred_access != 0;
    let Scan {
        mut plan,
        first,
        used_aliases,
        source_property_writes,
        untracked_member_put,
        pinned,
        pinned_reference,
        ..
    } = scan;
    let mut source_bindings: Vec<_> = source_property_writes.into_iter().collect();
    source_bindings.sort_unstable_by_key(|id| id.0);
    if plan.eval_pinned && !super::lowerer::fragment_mode() {
        // Indirect eval code addresses the enclosing realm's globals by name,
        // so every script-owned binding must be an environment entry: a value
        // that only lives in a script-frame local slot is unreachable from an
        // appended fragment. Ordered by binding id, which is the declaration
        // order the environment layout is published with.
        let mut published = Vec::new();
        for id in g.scope(g.script).order.iter().copied() {
            if index(&g.binding(id).name).is_some() || source_bindings.contains(&id) {
                continue;
            }
            published.push(id);
        }
        if published.is_empty() && source_bindings.is_empty() {
            // Nothing to publish and no binding already lives in the shared
            // environment: no environment, no layout, and the program keeps
            // the exact IR it had before `eval` became observable.
            plan.eval_pinned = false;
        } else {
            // Bindings already recorded as environment entries (nested
            // `globalThis`-property writes) still need the layout published;
            // otherwise `bind_globals` never runs and indirect eval cannot see
            // them.
            source_bindings.extend(published);
            source_bindings.sort_unstable_by_key(|id| id.0);
        }
    }
    // Identity sharing: a write through an untracked `globalThis` receiver is
    // resolved to its script binding at run time, so every script binding that
    // owns a row must live in the shared environment rather than in the script
    // frame's local slot. Builtin-named bindings keep their realm entry; the
    // shared flag alone makes `instantiate` give them that entry instead of a
    // slot. The ceiling and fragment gates stay with `seed_installed_globals`.
    if untracked_member_put
        && (plan.initial | plan.mutated) & (1 << GLOBAL_THIS_INDEX) != 0
        && !super::lowerer::fragment_mode()
    {
        let mut published = Vec::new();
        for id in g.scope(g.script).order.iter().copied() {
            if index(&g.binding(id).name).is_some() || source_bindings.contains(&id) {
                continue;
            }
            published.push(id);
        }
        source_bindings.extend(published);
        source_bindings.sort_unstable_by_key(|id| id.0);
        plan.shared = true;
    }
    plan.shared |= !source_bindings.is_empty();
    plan.source_bindings = source_bindings;
    if pinned_reference
        && let Some(pinned) = pinned
    {
        // A fragment owns no environment: it adopts the enclosing realm's node
        // and entry layout, so its helpers assert against the parent's count
        // and address the parent's entries. Writable environment state also
        // means this source must lower on the realm route. A fragment that
        // references no enclosing global keeps its ordinary route and cost.
        plan.pinned = Some(pinned);
        plan.shared = true;
    }
    plan.global_this_aliases = used_aliases;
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
    fn has_helper(ir: &vm::FrontendIr, name: &str) -> bool {
        ir.functions.iter().any(|function| function.name == name)
    }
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
                "globalThis",
                "setTimeout",
                "clearTimeout"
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
            (
                "function drop(){ delete g.parseInt; } var g = globalThis; g = {}; drop();",
                0,
                0,
                false,
            ),
            (
                "function drop(){ delete g.parseInt; } var g = globalThis; drop(); g = {};",
                1 << 2,
                1 << 2,
                true,
            ),
            (
                "var g = globalThis; g = {}; delete g.parseInt;",
                0,
                0,
                false,
            ),
            (
                "var g = globalThis; if (false) { g = {}; } g.parseInt = 1; g = {};",
                1 << 2,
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
            if source == "function drop(){ delete g.parseInt; } var g = globalThis; g = {}; drop();"
            {
                assert!(
                    plan.global_this_aliases.is_empty(),
                    "reassigned alias before call must not stay in global_this_aliases: {source}"
                );
            }
        }
    }

    #[test]
    fn per_call_site_global_this_alias_liveness() {
        let counterexample = "\
function drop(){ delete g.parseInt; }
function noop(){}
var g = globalThis;
noop();
g = {};
drop();";
        let (script, base) = crate::javascript::parser::parse_script(counterexample, 0).unwrap();
        let mut graph = crate::javascript::scope::build(&script, counterexample, 0, base).unwrap();
        let plan = prepare(&mut graph, &script);
        assert_eq!(
            (plan.mutated, plan.initial & plan.mutated, plan.shared),
            (0, 0, false),
            "unrelated call with live alias must not taint later call after reassignment"
        );
        assert_eq!(
            plan.initial & (0b1111 << 2),
            0,
            "counterexample must not mark any numeric builtin initial bit"
        );
        assert!(
            plan.global_this_aliases.is_empty(),
            "dead alias at drop() must not stay in plan.global_this_aliases"
        );

        let catalog = crate::runtime::cli::reference_array_cli_effective_catalog();
        let context = vm::SourceFrontendContext {
            source_id: 0,
            original_path: None,
            phase: vm::compiler::ParsePhase::Standalone,
            host_api_catalog: Some(&catalog),
            imports: &[],
        };
        let ir = vm::SourcePlugin::parse_source(
            &crate::JAVASCRIPT_ES5_PLUGIN,
            counterexample,
            &context,
        )
        .expect("counterexample compiles");
        assert!(
            !ir.functions.iter().any(|f| matches!(
                f.name.as_str(),
                "__compat_es5_global_env_get"
                    | "__compat_es5_global_env_set"
                    | "__compat_es5_numeric_call"
            )),
            "counterexample must not add shared global env or numeric intrinsic demand"
        );

        for (source, mutated, initial, shared) in [
            (
                "function drop(){ delete g.parseInt; } var g = {}; drop(); g = globalThis; drop();",
                1u16 << 2,
                1u16 << 2,
                true,
            ),
            (
                "function drop(){ delete g.parseInt; } var g = globalThis; drop(); g = {}; drop();",
                1 << 2,
                1 << 2,
                true,
            ),
            (
                "function drop(){ delete g.parseInt; } function wrap(){ drop(); } var g = globalThis; wrap(); g = {};",
                1 << 2,
                1 << 2,
                true,
            ),
            (
                "function setG(){ g = globalThis; } function drop(){ delete g.parseInt; } var g = {}; setG(); drop();",
                1 << 2,
                1 << 2,
                true,
            ),
            (
                "var g = globalThis; (function(){})(); g = {}; (function(){ delete g.parseInt; })();",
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

    /// A call that creates an outer globalThis alias may only affect program
    /// positions after it. The first `drop()` runs with `g = {}`, so the later
    /// `setG()` must not be rescanned into it.
    #[test]
    fn ordered_alias_effects_never_reach_earlier_calls() {
        let repro = "\
function drop(){ delete g.parseInt; }
function setG(){ g = globalThis; }
var g = {};
drop();
setG();
g = {};";
        let (script, base) = crate::javascript::parser::parse_script(repro, 0).unwrap();
        let mut graph = crate::javascript::scope::build(&script, repro, 0, base).unwrap();
        let plan = prepare(&mut graph, &script);
        assert_eq!(
            (plan.mutated, plan.initial & plan.mutated, plan.shared),
            (0, 0, false),
            "alias created after drop() must not mark mutation at the earlier call"
        );
        assert_eq!(
            plan.initial & (0b1111 << 2),
            0,
            "earlier drop() must not gain a numeric initial bit"
        );
        assert!(
            plan.global_this_aliases.is_empty(),
            "dead alias at the earlier drop() must not stay in plan.global_this_aliases"
        );

        let catalog = crate::runtime::cli::reference_array_cli_effective_catalog();
        let context = vm::SourceFrontendContext {
            source_id: 0,
            original_path: None,
            phase: vm::compiler::ParsePhase::Standalone,
            host_api_catalog: Some(&catalog),
            imports: &[],
        };
        let ir = vm::SourcePlugin::parse_source(&crate::JAVASCRIPT_ES5_PLUGIN, repro, &context)
            .expect("repro compiles");
        assert!(
            !ir.functions.iter().any(|f| matches!(
                f.name.as_str(),
                "__compat_es5_global_env_get"
                    | "__compat_es5_global_env_set"
                    | "__compat_es5_numeric_call"
            )),
            "earlier drop() must not add shared global env or numeric intrinsic demand"
        );

        for (source, mutated, initial, shared) in [
            (
                "function setG(){ g = globalThis; } function drop(){ delete g.parseInt; } var g = {}; setG(); drop();",
                1u16 << 2,
                1u16 << 2,
                true,
            ),
            (
                "function drop(){ delete g.parseInt; } function wrap(){ drop(); } function setG(){ g = globalThis; } var g = {}; wrap(); setG();",
                0,
                0,
                false,
            ),
            (
                "function setG(){ g = globalThis; } function drop(){ delete g.parseInt; } var g = {}; while (false) { drop(); setG(); }",
                1 << 2,
                1 << 2,
                true,
            ),
            (
                "function setG(){ g = globalThis; } function setup(){ setG(); h = g; } function drop(){ delete h.parseInt; } var g = {}; var h; setup(); drop();",
                1 << 2,
                1 << 2,
                true,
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

    /// Luna repro: `outer()` creates the globalThis alias before `drop()`
    /// executes, while a later top-level `setG()` is a distinct call site with
    /// the same (function, alias set). Folding the nested site into the later
    /// one made `drop()` see a non-alias and miss the delete.
    #[test]
    fn nested_alias_creation_before_later_sibling_site_is_detected() {
        let repro = "\
function setG(){ g = globalThis; }
function outer(){ setG(); }
function drop(){ delete g.parseInt; }
var g = {};
outer();
drop();
setG();";
        let (script, base) = crate::javascript::parser::parse_script(repro, 0).unwrap();
        let mut graph = crate::javascript::scope::build(&script, repro, 0, base).unwrap();
        let plan = prepare(&mut graph, &script);
        assert_eq!(
            (plan.mutated, plan.initial & plan.mutated, plan.shared),
            (1u16 << 2, 1u16 << 2, true),
            "alias created by outer() before drop() must reach the earlier call"
        );
        assert_eq!(
            plan.initial & (0b1111 << 2),
            1 << 2,
            "parseInt must be the only numeric builtin demanded"
        );
        assert!(
            plan.contains(2),
            "delete through the early alias must mutate parseInt"
        );

        let catalog = crate::runtime::cli::reference_array_cli_effective_catalog();
        let context = vm::SourceFrontendContext {
            source_id: 0,
            original_path: None,
            phase: vm::compiler::ParsePhase::Standalone,
            host_api_catalog: Some(&catalog),
            imports: &[],
        };
        let ir = vm::SourcePlugin::parse_source(&crate::JAVASCRIPT_ES5_PLUGIN, repro, &context)
            .expect("repro compiles");
        for helper in [
            "__compat_es5_global_env_get",
            "__compat_es5_global_env_set",
            "__compat_es5_numeric_call",
        ] {
            assert!(
                has_helper(&ir, helper),
                "mutated delete must independently install {helper}"
            );
        }

        // Control: no alias creation executes before drop(), so no mutation
        // is planned at the earlier call even though the same functions exist.
        let control = "\
function setG(){ g = globalThis; }
function outer(){ setG(); }
function drop(){ delete g.parseInt; }
var g = {};
drop();
setG();";
        let (script, base) = crate::javascript::parser::parse_script(control, 0).unwrap();
        let mut graph = crate::javascript::scope::build(&script, control, 0, base).unwrap();
        let plan = prepare(&mut graph, &script);
        assert_eq!(
            (plan.mutated, plan.initial & plan.mutated, plan.shared),
            (0, 0, false),
            "alias created after drop() must not taint the earlier call"
        );
        assert_eq!(
            plan.initial & (0b1111 << 2),
            0,
            "control must not demand any numeric builtin"
        );
        let ir = vm::SourcePlugin::parse_source(&crate::JAVASCRIPT_ES5_PLUGIN, control, &context)
            .expect("control compiles");
        for helper in [
            "__compat_es5_global_env_get",
            "__compat_es5_global_env_set",
            "__compat_es5_numeric_call",
        ] {
            assert!(
                !has_helper(&ir, helper),
                "control must not install {helper}"
            );
        }

        // The same shape with the top-level alias creator removed entirely:
        // drop() still runs before outer(), so no mutation is planned.
        let control = "\
function setG(){ g = globalThis; }
function outer(){ setG(); }
function drop(){ delete g.parseInt; }
var g = {};
drop();";
        let (script, base) = crate::javascript::parser::parse_script(control, 0).unwrap();
        let mut graph = crate::javascript::scope::build(&script, control, 0, base).unwrap();
        let plan = prepare(&mut graph, &script);
        assert_eq!(
            (plan.mutated, plan.initial & plan.mutated, plan.shared),
            (0, 0, false),
            "drop() before any alias-creating call must stay unmutated"
        );

        // The earlier CEW-52 overcharge repro must still plan no mutation.
        let overcharge = "\
function drop(){ delete g.parseInt; }
function setG(){ g = globalThis; }
var g = {};
drop();
setG();
g = {};";
        let (script, base) = crate::javascript::parser::parse_script(overcharge, 0).unwrap();
        let mut graph = crate::javascript::scope::build(&script, overcharge, 0, base).unwrap();
        let plan = prepare(&mut graph, &script);
        assert_eq!(
            (plan.mutated, plan.initial & plan.mutated, plan.shared),
            (0, 0, false),
            "CEW-52 overcharge repro must stay unmutated"
        );
        assert_eq!(
            plan.initial & (0b1111 << 2),
            0,
            "CEW-52 overcharge repro must not demand any numeric builtin"
        );
    }

    /// Luna repro: JavaScript evaluates `setG()` before running drop's body, so
    /// the alias exists when `delete g.parseInt` executes even though drop's
    /// call expression starts at an earlier source offset than the argument.
    #[test]
    fn argument_call_alias_creation_reaches_enclosing_call_body() {
        let repro = "\
function setG(){ g = globalThis; }
function drop(){ delete g.parseInt; }
var g = {};
drop(setG());";
        let (script, base) = crate::javascript::parser::parse_script(repro, 0).unwrap();
        let mut graph = crate::javascript::scope::build(&script, repro, 0, base).unwrap();
        let plan = prepare(&mut graph, &script);
        assert_eq!(
            (plan.mutated, plan.initial & plan.mutated, plan.shared),
            (1u16 << 2, 1u16 << 2, true),
            "alias created by drop's argument must reach drop's body"
        );
        assert!(
            plan.contains(2),
            "delete through the argument-created alias must mutate parseInt"
        );

        let catalog = crate::runtime::cli::reference_array_cli_effective_catalog();
        let context = vm::SourceFrontendContext {
            source_id: 0,
            original_path: None,
            phase: vm::compiler::ParsePhase::Standalone,
            host_api_catalog: Some(&catalog),
            imports: &[],
        };
        let ir = vm::SourcePlugin::parse_source(&crate::JAVASCRIPT_ES5_PLUGIN, repro, &context)
            .expect("repro compiles");
        for helper in [
            "__compat_es5_global_env_get",
            "__compat_es5_global_env_set",
            "__compat_es5_numeric_call",
        ] {
            assert!(has_helper(&ir, helper), "repro must install {helper}");
        }

        // Control: setG() is a later sibling statement, not an argument, so it
        // runs after drop() returns and drop() still sees `g = {}`.
        let control = "\
function setG(){ g = globalThis; }
function drop(){ delete g.parseInt; }
var g = {};
drop();
setG();";
        let (script, base) = crate::javascript::parser::parse_script(control, 0).unwrap();
        let mut graph = crate::javascript::scope::build(&script, control, 0, base).unwrap();
        let plan = prepare(&mut graph, &script);
        assert_eq!(
            (plan.mutated, plan.initial & plan.mutated, plan.shared),
            (0, 0, false),
            "alias created after drop() must not taint its body"
        );
        assert_eq!(
            plan.initial & (0b1111 << 2),
            0,
            "control must not demand any numeric builtin"
        );
        let ir = vm::SourcePlugin::parse_source(&crate::JAVASCRIPT_ES5_PLUGIN, control, &context)
            .expect("control compiles");
        for helper in [
            "__compat_es5_global_env_get",
            "__compat_es5_global_env_set",
            "__compat_es5_numeric_call",
        ] {
            assert!(
                !has_helper(&ir, helper),
                "control must not install {helper}"
            );
        }
    }
}
