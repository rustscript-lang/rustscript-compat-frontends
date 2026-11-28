//! Bounded, test-owned S1a planner for the exact weak-table fixture.
//!
//! The planner consumes an immutable analyzed/resolved unit, one immutable
//! host catalog and one explicit strict profile. Its only successful product
//! is a sealed [`PlannedUnit`]. There is no legacy outcome, no source-shape
//! retry and no IR produced before the whole plan succeeds.

use std::sync::OnceLock;

use vm::{HostApiCatalog, HostFunctionSchema, HostImportSchema, HostTypeSchema};

use super::{ast, parser, resolve};

pub type BindingId = usize;
pub type SiteId = u32;
pub type HostCallId = u32;

/// The phase that produced a refusal. Every error keeps the exact half-open
/// byte span and the physical line derived from the original bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Analyze,
    Plan,
    Validate,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanErrorKind {
    Parse {
        message: String,
    },
    Resolve {
        message: String,
    },
    ImportRefused {
        spec: String,
    },
    ShadowedBuiltin {
        spelling: String,
    },
    BuiltinWrite {
        spelling: String,
    },
    UnsupportedStatement {
        shape: &'static str,
    },
    UnsupportedExpression {
        shape: &'static str,
    },
    UnsupportedCall {
        shape: &'static str,
    },
    UnsupportedTarget {
        shape: &'static str,
    },
    WrongArity {
        expected: u8,
        actual: usize,
    },
    MissingCatalogEntry {
        name: String,
    },
    DuplicateCatalogIdentity {
        name: String,
    },
    CatalogSchemaMismatch {
        name: String,
        expected: String,
        actual: String,
    },
    DuplicateImportIdentity {
        name: String,
    },
    CapExceeded {
        cap: &'static str,
        used: u32,
        limit: u32,
    },
    NotSealed,
    UnplannedAstNode {
        span: ast::Span,
    },
    ExtraPlanNode {
        span: ast::Span,
    },
    ShapeMismatch {
        ast_shape: String,
        plan_shape: String,
    },
    DuplicateSite {
        site: SiteId,
    },
    ForeignBinding {
        binding: BindingId,
    },
    CallWithoutSite {
        call: HostCallId,
    },
    SiteWithoutCall {
        site: SiteId,
    },
    SecondTarget {
        site: SiteId,
    },
    BudgetMismatch {
        counter: &'static str,
        planned: u32,
        actual: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanError {
    pub phase: Phase,
    pub span: ast::Span,
    pub line: u32,
    pub kind: PlanErrorKind,
}

impl std::fmt::Display for PlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:?} refusal at bytes {}..{} (line {}): {:?}",
            self.phase, self.span.start, self.span.end, self.line, self.kind
        )
    }
}

impl std::error::Error for PlanError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps {
    pub source_bytes: u32,
    pub blocks: u32,
    pub bindings: u32,
    pub call_sites: u32,
    pub host_calls: u32,
    pub ast_nodes: u32,
    pub plan_nodes: u32,
    pub instructions: u32,
    pub locals: u32,
}

/// Deliberately small bounds so both the exact-at-cap acceptance and the first
/// over-cap refusal are reachable through the pinned parser/resolver.
pub const S1A_CAPS: Caps = Caps {
    source_bytes: 8192,
    blocks: 16,
    bindings: 80,
    call_sites: 64,
    host_calls: 1024,
    ast_nodes: 634,
    plan_nodes: 634,
    instructions: 128,
    locals: 80,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Budget {
    pub source_bytes: u32,
    pub blocks: u32,
    pub bindings: u32,
    pub call_sites: u32,
    pub host_calls: u32,
    pub ast_nodes: u32,
    pub plan_nodes: u32,
    pub instructions: u32,
    pub locals: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuiltinOp {
    SetMetatable,
    CollectGarbageCollect,
    RawLen,
}

impl BuiltinOp {
    pub fn name(self) -> &'static str {
        match self {
            Self::SetMetatable => "setmetatable",
            Self::CollectGarbageCollect => "collectgarbage('collect')",
            Self::RawLen => "rawlen",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompilerOp {
    NewTable,
    SetEdge,
    ReturnScalar,
}

impl CompilerOp {
    pub fn name(self) -> &'static str {
        match self {
            Self::NewTable => "new_table",
            Self::SetEdge => "set_edge",
            Self::ReturnScalar => "return_scalar",
        }
    }
}

/// The exact catalog shape one profile entry requires. Parameter names take
/// part in [`HostImportSchema`] identity, so they are frozen here too.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostTargetSpec {
    pub name: &'static str,
    pub params: Vec<(&'static str, HostTypeSchema)>,
    pub return_type: HostTypeSchema,
}

#[derive(Clone, Debug)]
pub struct BuiltinRule {
    pub spelling: &'static str,
    pub op: BuiltinOp,
    pub target: HostTargetSpec,
}

#[derive(Clone, Debug)]
pub struct Profile {
    pub id: &'static str,
    pub caps: Caps,
    pub builtins: Vec<BuiltinRule>,
    pub compiler_ops: Vec<(CompilerOp, HostTargetSpec)>,
}

fn unknown() -> HostTypeSchema {
    HostTypeSchema::Unknown
}

fn spec(
    name: &'static str,
    params: &[(&'static str, HostTypeSchema)],
    return_type: HostTypeSchema,
) -> HostTargetSpec {
    HostTargetSpec {
        name,
        params: params.to_vec(),
        return_type,
    }
}

/// The one explicit strict profile. It admits only the weak-table pair:
/// top-level table locals, literal field/index writes, a `do` scope exit,
/// `setmetatable`, `collectgarbage("collect")`, `rawlen` and the exact
/// compiler-owned operations those need.
pub fn s1a_profile() -> &'static Profile {
    static PROFILE: OnceLock<Profile> = OnceLock::new();
    PROFILE.get_or_init(|| Profile {
        id: "s1a-weak-table-v1",
        caps: S1A_CAPS,
        builtins: vec![
            BuiltinRule {
                spelling: "setmetatable",
                op: BuiltinOp::SetMetatable,
                target: spec(
                    "lua_internal::set_metatable",
                    &[("owner", unknown()), ("metatable", unknown())],
                    unknown(),
                ),
            },
            BuiltinRule {
                spelling: "collectgarbage",
                op: BuiltinOp::CollectGarbageCollect,
                target: spec(
                    "lua_internal::collect",
                    &[("roots", unknown())],
                    HostTypeSchema::Float,
                ),
            },
            BuiltinRule {
                spelling: "rawlen",
                op: BuiltinOp::RawLen,
                target: spec(
                    "lua_internal::raw_len",
                    &[("value", unknown())],
                    HostTypeSchema::Float,
                ),
            },
        ],
        compiler_ops: vec![
            (
                CompilerOp::NewTable,
                spec("lua_internal::new_table", &[], unknown()),
            ),
            (
                CompilerOp::SetEdge,
                spec(
                    "lua_internal::set_edge",
                    &[("from", unknown()), ("key", unknown()), ("to", unknown())],
                    unknown(),
                ),
            ),
            (
                CompilerOp::ReturnScalar,
                spec(
                    "lua_internal::return_scalar",
                    &[("value", unknown())],
                    unknown(),
                ),
            ),
            // Test-only alternate target with an exact, valid schema. The
            // planner never selects it from source; only the sealed-target
            // mutation gate replaces one already-planned target with it.
            (
                CompilerOp::NewTable,
                spec(
                    "lua_internal::raw_len_alt",
                    &[("value", unknown())],
                    HostTypeSchema::Float,
                ),
            ),
        ],
    })
}

impl Profile {
    pub fn target_spec(&self, name: &str) -> Option<&HostTargetSpec> {
        self.builtins
            .iter()
            .map(|rule| &rule.target)
            .chain(self.compiler_ops.iter().map(|(_, target)| target))
            .find(|target| target.name == name)
    }

    pub fn builtin(&self, spelling: &str) -> Option<&BuiltinRule> {
        self.builtins.iter().find(|rule| rule.spelling == spelling)
    }

    pub fn compiler_op(&self, op: CompilerOp) -> Option<&HostTargetSpec> {
        self.compiler_ops
            .iter()
            .find_map(|(candidate, target)| (*candidate == op).then_some(target))
    }

    pub fn is_builtin_spelling(&self, spelling: &str) -> bool {
        self.builtin(spelling).is_some()
    }
}

/// An exact resolved host target: full schema (which carries the catalog
/// fingerprint) plus the pieces the emitter needs to build a host call without
/// ever consulting a catalog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostTarget {
    pub name: String,
    pub params: Vec<HostTypeSchema>,
    pub return_type: HostTypeSchema,
    pub schema: HostImportSchema,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedImport {
    pub name: String,
    pub arity: u8,
    pub return_type: HostTypeSchema,
    pub schema: HostImportSchema,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    EmptyStatement,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiteOrigin {
    CallStatement,
    ReturnValue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiteDecision {
    Admit(BuiltinOp),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExprPlan {
    Table {
        span: ast::Span,
        alloc: HostCallId,
    },
    String {
        span: ast::Span,
        value: String,
    },
    Number {
        span: ast::Span,
        value: f64,
    },
    Bool {
        span: ast::Span,
        value: bool,
    },
    Nil {
        span: ast::Span,
    },
    Local {
        span: ast::Span,
        binding: BindingId,
        use_span: ast::Span,
    },
    GlobalName {
        span: ast::Span,
        name: String,
    },
    Call {
        span: ast::Span,
        site: SiteId,
    },
}

impl ExprPlan {
    pub fn span(&self) -> ast::Span {
        match self {
            Self::Table { span, .. }
            | Self::String { span, .. }
            | Self::Number { span, .. }
            | Self::Bool { span, .. }
            | Self::Nil { span }
            | Self::Local { span, .. }
            | Self::GlobalName { span, .. }
            | Self::Call { span, .. } => *span,
        }
    }

    fn shape(&self) -> &'static str {
        match self {
            Self::Table { .. } => "expr:table",
            Self::String { .. } => "expr:string",
            Self::Number { .. } => "expr:number",
            Self::Bool { .. } => "expr:bool",
            Self::Nil { .. } => "expr:nil",
            Self::Local { .. } | Self::GlobalName { .. } => "expr:name",
            Self::Call { .. } => "expr:call",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum TargetPlan {
    Field {
        span: ast::Span,
        table: Box<ExprPlan>,
        name: String,
    },
    Index {
        span: ast::Span,
        table: Box<ExprPlan>,
        key: Box<ExprPlan>,
    },
}

impl TargetPlan {
    pub fn span(&self) -> ast::Span {
        match self {
            Self::Field { span, .. } | Self::Index { span, .. } => *span,
        }
    }

    fn shape(&self) -> &'static str {
        match self {
            Self::Field { .. } => "target:field",
            Self::Index { .. } => "target:index",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum PlanStmt {
    Local {
        span: ast::Span,
        binding: BindingId,
        value: ExprPlan,
    },
    Assign {
        span: ast::Span,
        target: TargetPlan,
        value: ExprPlan,
        edge: HostCallId,
    },
    Call {
        span: ast::Span,
        call: ExprPlan,
    },
    Return {
        span: ast::Span,
        value: ExprPlan,
        finish: HostCallId,
    },
    Do {
        span: ast::Span,
        block: BlockPlan,
    },
    Skipped {
        span: ast::Span,
        reason: SkipReason,
    },
}

impl PlanStmt {
    pub fn span(&self) -> ast::Span {
        match self {
            Self::Local { span, .. }
            | Self::Assign { span, .. }
            | Self::Call { span, .. }
            | Self::Return { span, .. }
            | Self::Do { span, .. }
            | Self::Skipped { span, .. } => *span,
        }
    }

    fn shape(&self) -> &'static str {
        match self {
            Self::Local { .. } => "stmt:local",
            Self::Assign { .. } => "stmt:assign",
            Self::Call { .. } => "stmt:call",
            Self::Return { .. } => "stmt:return",
            Self::Do { .. } => "stmt:do",
            Self::Skipped { .. } => "stmt:empty",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BlockPlan {
    pub span: ast::Span,
    pub stmts: Vec<PlanStmt>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingKindPlan {
    Local,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindingPlan {
    pub id: BindingId,
    pub name: String,
    pub decl_span: ast::Span,
    pub scope_id: u32,
    pub kind: BindingKindPlan,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostOrigin {
    Compiler(CompilerOp),
    Source(SiteId),
}

#[derive(Clone, Debug, PartialEq)]
pub struct HostCallPlan {
    pub id: HostCallId,
    pub span: ast::Span,
    pub line: u32,
    pub origin: HostOrigin,
    pub target: HostTarget,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SitePlan {
    pub id: SiteId,
    pub span: ast::Span,
    pub callee_span: ast::Span,
    pub line: u32,
    pub origin: SiteOrigin,
    pub call: HostCallId,
    pub callee: ExprPlan,
    pub args: Vec<ExprPlan>,
    pub decision: SiteDecision,
    /// Exact resolver bindings live at a collection decision. The emitter
    /// gathers only these slots; it never asks the AST about reachability.
    pub roots: Vec<BindingId>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Seal;

#[derive(Clone, Debug)]
pub struct PlannedUnit {
    pub profile_id: &'static str,
    pub caps: Caps,
    pub chunk: BlockPlan,
    pub bindings: Vec<BindingPlan>,
    pub sites: Vec<SitePlan>,
    pub calls: Vec<HostCallPlan>,
    pub budget: Budget,
    pub(super) seal: Option<Seal>,
}

impl PlannedUnit {
    pub fn is_sealed(&self) -> bool {
        self.seal.is_some()
    }

    /// Project the exact import list from the planned host calls, in first-use
    /// order. Same name with a different exact schema is refused rather than
    /// collapsed by name or arity.
    pub fn project_imports(&self) -> Result<Vec<PlannedImport>, PlanError> {
        let mut imports: Vec<PlannedImport> = Vec::new();
        for call in &self.calls {
            let import = PlannedImport {
                name: call.target.name.clone(),
                arity: u8::try_from(call.target.schema.params.len()).unwrap_or(u8::MAX),
                return_type: call.target.schema.return_type.clone(),
                schema: call.target.schema.clone(),
            };
            if let Some(existing) = imports.iter().find(|existing| existing.name == import.name) {
                if existing.schema != import.schema {
                    return Err(PlanError {
                        phase: Phase::Validate,
                        span: call.span,
                        line: call.line,
                        kind: PlanErrorKind::DuplicateImportIdentity { name: import.name },
                    });
                }
                continue;
            }
            imports.push(import);
        }
        Ok(imports)
    }
}

/// One immutable analyzed unit. The AST and resolver output are owned, so no
/// parser handle or process-global cache escapes.
#[derive(Debug)]
pub struct Unit {
    pub source: String,
    pub chunk: ast::Chunk,
    pub resolution: resolve::Resolution,
    line_starts: Vec<u32>,
}

impl Unit {
    pub fn line_of(&self, span: ast::Span) -> u32 {
        match self.line_starts.binary_search(&span.start) {
            Ok(index) => u32::try_from(index + 1).unwrap_or(u32::MAX),
            Err(index) => u32::try_from(index).unwrap_or(u32::MAX).max(1),
        }
    }

    pub fn text(&self, span: ast::Span) -> &str {
        let start = usize::try_from(span.start)
            .unwrap_or(usize::MAX)
            .min(self.source.len());
        let end = usize::try_from(span.end)
            .unwrap_or(usize::MAX)
            .min(self.source.len());
        self.source.get(start..end).unwrap_or("")
    }

    fn use_at(&self, span: ast::Span) -> Option<&resolve::NameUse> {
        self.resolution
            .uses
            .iter()
            .find(|use_site| use_site.span == span)
    }
}

fn error(phase: Phase, span: ast::Span, line: u32, kind: PlanErrorKind) -> PlanError {
    PlanError {
        phase,
        span,
        line,
        kind,
    }
}

fn line_starts(source: &[u8]) -> Vec<u32> {
    let mut starts = vec![0u32];
    for (index, byte) in source.iter().enumerate() {
        if *byte == b'\n' {
            starts.push(u32::try_from(index + 1).unwrap_or(u32::MAX));
        }
    }
    starts
}

pub fn analyze(source: &str) -> Result<Unit, PlanError> {
    let chunk = parser::parse_chunk(source.as_bytes()).map_err(|failure| {
        error(
            Phase::Analyze,
            failure.span,
            failure.line.max(1),
            PlanErrorKind::Parse {
                message: failure.message,
            },
        )
    })?;
    let resolution = resolve::resolve(&chunk);
    let unit = Unit {
        source: source.to_string(),
        chunk,
        resolution,
        line_starts: line_starts(source.as_bytes()),
    };
    if let Some(failure) = unit.resolution.errors.first() {
        return Err(error(
            Phase::Analyze,
            ast::Span::new(0, 0),
            1,
            PlanErrorKind::Resolve {
                message: format!("{failure:?}"),
            },
        ));
    }
    if let Some(limit) = unit.resolution.limits.first() {
        return Err(error(
            Phase::Analyze,
            limit.span,
            unit.line_of(limit.span),
            PlanErrorKind::Resolve {
                message: format!("lexical limit {:?} at count {}", limit.kind, limit.count),
            },
        ));
    }
    if let Some(import) = unit.resolution.imports.first() {
        return Err(error(
            Phase::Analyze,
            import.spec_span,
            unit.line_of(import.spec_span),
            PlanErrorKind::ImportRefused {
                spec: String::from_utf8_lossy(&import.spec).into_owned(),
            },
        ));
    }
    Ok(unit)
}

/// Resolve one profile target against the exact immutable catalog.
pub fn resolve_target(
    catalog: &HostApiCatalog,
    profile: &Profile,
    name: &str,
    span: ast::Span,
    line: u32,
) -> Result<HostTarget, PlanError> {
    let Some(spec) = profile.target_spec(name) else {
        return Err(error(
            Phase::Plan,
            span,
            line,
            PlanErrorKind::MissingCatalogEntry {
                name: name.to_string(),
            },
        ));
    };
    let named = catalog.functions_named(name);
    let function: &HostFunctionSchema = match named.as_slice() {
        [] => {
            return Err(error(
                Phase::Plan,
                span,
                line,
                PlanErrorKind::MissingCatalogEntry {
                    name: name.to_string(),
                },
            ));
        }
        [single] => single,
        _ => {
            return Err(error(
                Phase::Plan,
                span,
                line,
                PlanErrorKind::DuplicateCatalogIdentity {
                    name: name.to_string(),
                },
            ));
        }
    };
    let expected_params = spec
        .params
        .iter()
        .map(|(name, ty)| format!("{name}:{ty:?}:Value"))
        .collect::<Vec<_>>()
        .join(",");
    let actual_params = function
        .params
        .iter()
        .map(|param| format!("{}:{:?}:{:?}", param.name, param.ty, param.passing))
        .collect::<Vec<_>>()
        .join(",");
    if function.params.len() != spec.params.len() {
        return Err(error(
            Phase::Plan,
            span,
            line,
            PlanErrorKind::WrongArity {
                expected: u8::try_from(spec.params.len()).unwrap_or(u8::MAX),
                actual: function.params.len(),
            },
        ));
    }
    if expected_params != actual_params || function.return_type != spec.return_type {
        return Err(error(
            Phase::Plan,
            span,
            line,
            PlanErrorKind::CatalogSchemaMismatch {
                name: name.to_string(),
                expected: format!("({expected_params}) -> {:?}", spec.return_type),
                actual: format!("({actual_params}) -> {:?}", function.return_type),
            },
        ));
    }
    Ok(HostTarget {
        name: function.name.clone(),
        params: function
            .params
            .iter()
            .map(|param| param.ty.clone())
            .collect(),
        return_type: function.return_type.clone(),
        schema: HostImportSchema::from_function(catalog, function),
    })
}

fn cap_error(cap: &'static str, used: u32, limit: u32, span: ast::Span, line: u32) -> PlanError {
    error(
        Phase::Plan,
        span,
        line,
        PlanErrorKind::CapExceeded { cap, used, limit },
    )
}

impl Budget {
    fn add_source(
        &mut self,
        source_len: usize,
        caps: Caps,
        span: ast::Span,
        line: u32,
    ) -> Result<(), PlanError> {
        self.source_bytes = u32::try_from(source_len).unwrap_or(u32::MAX);
        if self.source_bytes > caps.source_bytes {
            return Err(cap_error(
                "source_bytes",
                self.source_bytes,
                caps.source_bytes,
                span,
                line,
            ));
        }
        Ok(())
    }

    fn add_block(&mut self, caps: Caps, span: ast::Span, line: u32) -> Result<(), PlanError> {
        self.blocks = self.blocks.saturating_add(1);
        if self.blocks > caps.blocks {
            return Err(cap_error("blocks", self.blocks, caps.blocks, span, line));
        }
        Ok(())
    }

    fn add_binding(&mut self, caps: Caps, span: ast::Span, line: u32) -> Result<(), PlanError> {
        self.bindings = self.bindings.saturating_add(1);
        if self.bindings > caps.bindings {
            return Err(cap_error(
                "bindings",
                self.bindings,
                caps.bindings,
                span,
                line,
            ));
        }
        self.add_local(caps, span, line)
    }

    fn add_local(&mut self, caps: Caps, span: ast::Span, line: u32) -> Result<(), PlanError> {
        self.locals = self.locals.saturating_add(1);
        if self.locals > caps.locals {
            return Err(cap_error("locals", self.locals, caps.locals, span, line));
        }
        Ok(())
    }

    fn add_call_site(&mut self, caps: Caps, span: ast::Span, line: u32) -> Result<(), PlanError> {
        self.call_sites = self.call_sites.saturating_add(1);
        if self.call_sites > caps.call_sites {
            return Err(cap_error(
                "call_sites",
                self.call_sites,
                caps.call_sites,
                span,
                line,
            ));
        }
        Ok(())
    }

    fn add_host_call(&mut self, caps: Caps, span: ast::Span, line: u32) -> Result<(), PlanError> {
        self.host_calls = self.host_calls.saturating_add(1);
        if self.host_calls > caps.host_calls {
            return Err(cap_error(
                "host_calls",
                self.host_calls,
                caps.host_calls,
                span,
                line,
            ));
        }
        Ok(())
    }

    fn add_ast(&mut self, caps: Caps, span: ast::Span, line: u32) -> Result<(), PlanError> {
        self.ast_nodes = self.ast_nodes.saturating_add(1);
        if self.ast_nodes > caps.ast_nodes {
            return Err(cap_error(
                "ast_nodes",
                self.ast_nodes,
                caps.ast_nodes,
                span,
                line,
            ));
        }
        Ok(())
    }

    fn add_plan_node(&mut self, caps: Caps, span: ast::Span, line: u32) -> Result<(), PlanError> {
        self.plan_nodes = self.plan_nodes.saturating_add(1);
        if self.plan_nodes > caps.plan_nodes {
            return Err(cap_error(
                "plan_nodes",
                self.plan_nodes,
                caps.plan_nodes,
                span,
                line,
            ));
        }
        Ok(())
    }

    fn add_instruction(&mut self, caps: Caps, span: ast::Span, line: u32) -> Result<(), PlanError> {
        self.instructions = self.instructions.saturating_add(1);
        if self.instructions > caps.instructions {
            return Err(cap_error(
                "instructions",
                self.instructions,
                caps.instructions,
                span,
                line,
            ));
        }
        Ok(())
    }
}

/// A resolver-backed shadow gate over every direct call in the unit, including
/// calls inside function bodies that the strict profile refuses later. It uses
/// resolver binding identity, never spelling lookup of a scope.
fn scan_shadowed_builtin_calls(unit: &Unit, profile: &Profile) -> Result<(), PlanError> {
    fn walk_block(unit: &Unit, profile: &Profile, block: &ast::Block) -> Result<(), PlanError> {
        for stmt in &block.stmts {
            walk_stmt(unit, profile, stmt)?;
        }
        Ok(())
    }

    fn walk_stmt(unit: &Unit, profile: &Profile, stmt: &ast::Stmt) -> Result<(), PlanError> {
        match stmt {
            ast::Stmt::Do { body, .. } => walk_block(unit, profile, body),
            ast::Stmt::While { cond, body, .. } => {
                walk_expr(unit, profile, cond)?;
                walk_block(unit, profile, body)
            }
            ast::Stmt::Repeat { body, until, .. } => {
                walk_block(unit, profile, body)?;
                walk_expr(unit, profile, until)
            }
            ast::Stmt::If {
                arms, else_body, ..
            } => {
                for arm in arms {
                    walk_expr(unit, profile, &arm.cond)?;
                    walk_block(unit, profile, &arm.body)?;
                }
                if let Some(body) = else_body {
                    walk_block(unit, profile, body)?;
                }
                Ok(())
            }
            ast::Stmt::NumericFor {
                start,
                limit,
                step,
                body,
                ..
            } => {
                walk_expr(unit, profile, start)?;
                walk_expr(unit, profile, limit)?;
                if let Some(step) = step {
                    walk_expr(unit, profile, step)?;
                }
                walk_block(unit, profile, body)
            }
            ast::Stmt::GenericFor { iters, body, .. } => {
                for iter in &iters.exprs {
                    walk_expr(unit, profile, iter)?;
                }
                walk_block(unit, profile, body)
            }
            ast::Stmt::Local { values, .. } => {
                for value in &values.exprs {
                    walk_expr(unit, profile, value)?;
                }
                Ok(())
            }
            ast::Stmt::LocalFunction { func, .. } => walk_func(unit, profile, func),
            ast::Stmt::Function { body, .. } => walk_func(unit, profile, body),
            ast::Stmt::Assign {
                targets, values, ..
            } => {
                for target in targets {
                    walk_target(unit, profile, target)?;
                }
                for value in &values.exprs {
                    walk_expr(unit, profile, value)?;
                }
                Ok(())
            }
            ast::Stmt::CompoundAssign { target, value, .. } => {
                walk_target(unit, profile, target)?;
                walk_expr(unit, profile, value)
            }
            ast::Stmt::Call { call, .. } => walk_expr(unit, profile, call),
            ast::Stmt::Return { values, .. } => {
                for value in &values.exprs {
                    walk_expr(unit, profile, value)?;
                }
                Ok(())
            }
            ast::Stmt::Empty { .. }
            | ast::Stmt::Label { .. }
            | ast::Stmt::Goto { .. }
            | ast::Stmt::Break { .. }
            | ast::Stmt::Continue { .. } => Ok(()),
        }
    }

    fn walk_func(unit: &Unit, profile: &Profile, func: &ast::FuncBody) -> Result<(), PlanError> {
        walk_block(unit, profile, &func.body)
    }

    fn walk_target(
        unit: &Unit,
        profile: &Profile,
        target: &ast::AssignTarget,
    ) -> Result<(), PlanError> {
        match target {
            ast::AssignTarget::Name(_) => Ok(()),
            ast::AssignTarget::Index { table, key, .. } => {
                walk_expr(unit, profile, table)?;
                walk_expr(unit, profile, key)
            }
            ast::AssignTarget::Field { table, .. } => walk_expr(unit, profile, table),
        }
    }

    fn walk_expr(unit: &Unit, profile: &Profile, expr: &ast::Expr) -> Result<(), PlanError> {
        if let ast::Expr::SuffixChain { base, steps, .. } = expr
            && let ast::Expr::Name { span, name } = base.as_ref()
            && let [
                ast::Suffix::Call {
                    args: ast::Args::List(list),
                    nav: false,
                    ..
                },
            ] = steps.as_slice()
        {
            let spelling = std::str::from_utf8(&name.bytes).ok();
            if let Some(spelling) = spelling
                && profile.is_builtin_spelling(spelling)
                && let Some(use_site) = unit.use_at(*span)
                && use_site.binding.is_some()
            {
                return Err(error(
                    Phase::Plan,
                    *span,
                    unit.line_of(*span),
                    PlanErrorKind::ShadowedBuiltin {
                        spelling: spelling.to_string(),
                    },
                ));
            }
            for arg in &list.exprs {
                walk_expr(unit, profile, arg)?;
            }
            return Ok(());
        }
        match expr {
            ast::Expr::Paren { inner, .. } => walk_expr(unit, profile, inner),
            ast::Expr::Unary { expr, .. } => walk_expr(unit, profile, expr),
            ast::Expr::Binary { left, right, .. } => {
                walk_expr(unit, profile, left)?;
                walk_expr(unit, profile, right)
            }
            ast::Expr::BinaryChain { base, steps, .. } => {
                walk_expr(unit, profile, base)?;
                for step in steps {
                    walk_expr(unit, profile, &step.expr)?;
                }
                Ok(())
            }
            ast::Expr::Ternary {
                cond,
                then_expr,
                else_expr,
                ..
            } => {
                walk_expr(unit, profile, cond)?;
                walk_expr(unit, profile, then_expr)?;
                walk_expr(unit, profile, else_expr)
            }
            ast::Expr::SuffixChain { base, steps, .. } => {
                walk_expr(unit, profile, base)?;
                for step in steps {
                    match step {
                        ast::Suffix::Field { .. } => {}
                        ast::Suffix::Index { key, .. } => walk_expr(unit, profile, key)?,
                        ast::Suffix::Call { args, .. } | ast::Suffix::Method { args, .. } => {
                            match args {
                                ast::Args::List(list) => {
                                    for arg in &list.exprs {
                                        walk_expr(unit, profile, arg)?;
                                    }
                                }
                                ast::Args::String { .. } => {}
                                ast::Args::Table { fields, .. } => {
                                    for field in fields {
                                        walk_field(unit, profile, field)?;
                                    }
                                }
                            }
                        }
                    }
                }
                Ok(())
            }
            ast::Expr::Function { body, .. } => walk_func(unit, profile, body),
            ast::Expr::ShortFunction { body, .. } => match body.as_ref() {
                ast::ShortBody::Expr(inner) => walk_expr(unit, profile, inner),
                ast::ShortBody::Block(block) => walk_block(unit, profile, block),
            },
            ast::Expr::Table { fields, .. } => {
                for field in fields {
                    walk_field(unit, profile, field)?;
                }
                Ok(())
            }
            ast::Expr::Nil { .. }
            | ast::Expr::Bool { .. }
            | ast::Expr::Number { .. }
            | ast::Expr::String { .. }
            | ast::Expr::Vararg { .. }
            | ast::Expr::Name { .. } => Ok(()),
        }
    }

    fn walk_field(unit: &Unit, profile: &Profile, field: &ast::Field) -> Result<(), PlanError> {
        match field {
            ast::Field::Index { key, value, .. } => {
                walk_expr(unit, profile, key)?;
                walk_expr(unit, profile, value)
            }
            ast::Field::Name { value, .. } | ast::Field::Item { value, .. } => {
                walk_expr(unit, profile, value)
            }
        }
    }

    walk_block(unit, profile, &unit.chunk.body)
}

struct Planner<'a> {
    unit: &'a Unit,
    catalog: &'a HostApiCatalog,
    profile: &'a Profile,
    budget: Budget,
    bindings: Vec<BindingPlan>,
    sites: Vec<SitePlan>,
    calls: Vec<HostCallPlan>,
    scopes: Vec<Vec<BindingId>>,
    block_depth: u32,
    ignored_slot_charged: bool,
}

pub fn plan(
    unit: &Unit,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    scan_shadowed_builtin_calls(unit, profile)?;
    let mut planner = Planner {
        unit,
        catalog,
        profile,
        budget: Budget::default(),
        bindings: Vec::new(),
        sites: Vec::new(),
        calls: Vec::new(),
        scopes: Vec::new(),
        block_depth: 0,
        ignored_slot_charged: false,
    };
    planner
        .budget
        .add_source(unit.source.len(), profile.caps, ast::Span::new(0, 0), 1)?;
    let chunk = planner.plan_block(&unit.chunk.body, true)?;
    let plan = PlannedUnit {
        profile_id: profile.id,
        caps: profile.caps,
        chunk,
        bindings: planner.bindings,
        sites: planner.sites,
        calls: planner.calls,
        budget: planner.budget,
        seal: None,
    };
    Ok(plan)
}

impl<'a> Planner<'a> {
    fn err(&self, span: ast::Span, kind: PlanErrorKind) -> PlanError {
        error(Phase::Plan, span, self.unit.line_of(span), kind)
    }

    fn unsupported_stmt(&self, span: ast::Span, shape: &'static str) -> PlanError {
        self.err(span, PlanErrorKind::UnsupportedStatement { shape })
    }

    fn unsupported_expr(&self, span: ast::Span, shape: &'static str) -> PlanError {
        self.err(span, PlanErrorKind::UnsupportedExpression { shape })
    }

    fn unsupported_call(&self, span: ast::Span, shape: &'static str) -> PlanError {
        self.err(span, PlanErrorKind::UnsupportedCall { shape })
    }

    fn unsupported_target(&self, span: ast::Span, shape: &'static str) -> PlanError {
        self.err(span, PlanErrorKind::UnsupportedTarget { shape })
    }

    fn add_ast(&mut self, span: ast::Span) -> Result<(), PlanError> {
        self.budget
            .add_ast(self.profile.caps, span, self.unit.line_of(span))
    }

    fn add_plan_node(&mut self, span: ast::Span) -> Result<(), PlanError> {
        self.budget
            .add_plan_node(self.profile.caps, span, self.unit.line_of(span))
    }

    fn add_instruction(&mut self, span: ast::Span) -> Result<(), PlanError> {
        self.budget
            .add_instruction(self.profile.caps, span, self.unit.line_of(span))
    }

    fn charge_ignored_slot(&mut self, span: ast::Span) -> Result<(), PlanError> {
        if self.ignored_slot_charged {
            return Ok(());
        }
        self.ignored_slot_charged = true;
        self.budget
            .add_local(self.profile.caps, span, self.unit.line_of(span))
    }

    fn push_call(
        &mut self,
        span: ast::Span,
        origin: HostOrigin,
        target: HostTarget,
    ) -> Result<HostCallId, PlanError> {
        let line = self.unit.line_of(span);
        self.budget.add_host_call(self.profile.caps, span, line)?;
        let id = u32::try_from(self.calls.len()).unwrap_or(u32::MAX);
        self.calls.push(HostCallPlan {
            id,
            span,
            line,
            origin,
            target,
        });
        Ok(id)
    }

    fn compiler_call(&mut self, op: CompilerOp, span: ast::Span) -> Result<HostCallId, PlanError> {
        let Some(spec) = self.profile.compiler_op(op) else {
            return Err(self.err(
                span,
                PlanErrorKind::MissingCatalogEntry {
                    name: op.name().to_string(),
                },
            ));
        };
        let line = self.unit.line_of(span);
        let target = resolve_target(self.catalog, self.profile, spec.name, span, line)?;
        self.push_call(span, HostOrigin::Compiler(op), target)
    }

    fn plan_block(&mut self, block: &ast::Block, top: bool) -> Result<BlockPlan, PlanError> {
        self.scopes.push(Vec::new());
        let mut stmts = Vec::with_capacity(block.stmts.len());
        let last = block.stmts.len().saturating_sub(1);
        for (index, stmt) in block.stmts.iter().enumerate() {
            stmts.push(self.plan_stmt(stmt, top, index == last)?);
        }
        self.scopes.pop();
        Ok(BlockPlan {
            span: block.span,
            stmts,
        })
    }

    fn plan_stmt(
        &mut self,
        stmt: &ast::Stmt,
        top: bool,
        is_last: bool,
    ) -> Result<PlanStmt, PlanError> {
        let span = stmt_span(stmt);
        self.add_ast(span)?;
        match stmt {
            ast::Stmt::Empty { span } => {
                self.add_plan_node(*span)?;
                Ok(PlanStmt::Skipped {
                    span: *span,
                    reason: SkipReason::EmptyStatement,
                })
            }
            ast::Stmt::Local {
                span,
                names,
                values,
            } => {
                if names.len() != 1 || values.exprs.len() != 1 {
                    return Err(self.unsupported_stmt(*span, "local declaration width"));
                }
                let name = &names[0];
                if name.const_binding {
                    return Err(self.unsupported_stmt(name.name.span, "const local"));
                }
                let value = self.plan_table_literal(&values.exprs[0])?;
                self.add_plan_node(*span)?;
                let binding = self.declare_binding(&name.name)?;
                self.add_instruction(*span)?;
                Ok(PlanStmt::Local {
                    span: *span,
                    binding,
                    value,
                })
            }
            ast::Stmt::Assign {
                span,
                targets,
                values,
            } => {
                if targets.len() != 1 || values.exprs.len() != 1 {
                    return Err(self.unsupported_stmt(*span, "assignment width"));
                }
                let target = self.plan_target(&targets[0])?;
                let value = self.plan_value(&values.exprs[0])?;
                self.add_plan_node(*span)?;
                self.charge_ignored_slot(*span)?;
                let edge = self.compiler_call(CompilerOp::SetEdge, target.span())?;
                self.add_instruction(*span)?;
                Ok(PlanStmt::Assign {
                    span: *span,
                    target,
                    value,
                    edge,
                })
            }
            ast::Stmt::Call { span, call } => {
                let call_expr = self.plan_call_expr(call, SiteOrigin::CallStatement)?;
                self.add_plan_node(*span)?;
                self.charge_ignored_slot(*span)?;
                self.add_instruction(*span)?;
                Ok(PlanStmt::Call {
                    span: *span,
                    call: call_expr,
                })
            }
            ast::Stmt::Return { span, values } => {
                if !top || self.block_depth != 0 {
                    return Err(self.unsupported_stmt(*span, "return inside do"));
                }
                if !is_last {
                    return Err(self.unsupported_stmt(*span, "return with following statement"));
                }
                if values.exprs.len() != 1 {
                    return Err(self.unsupported_stmt(*span, "return width"));
                }
                let value = self.plan_return_value(&values.exprs[0])?;
                self.add_plan_node(*span)?;
                self.add_instruction(*span)?;
                let finish = self.compiler_call(CompilerOp::ReturnScalar, *span)?;
                Ok(PlanStmt::Return {
                    span: *span,
                    value,
                    finish,
                })
            }
            ast::Stmt::Do { span, body } => {
                self.add_plan_node(*span)?;
                self.block_depth += 1;
                let line = self.unit.line_of(*span);
                if self.block_depth > self.profile.caps.blocks {
                    return Err(cap_error(
                        "blocks",
                        self.block_depth,
                        self.profile.caps.blocks,
                        *span,
                        line,
                    ));
                }
                self.budget.add_block(self.profile.caps, *span, line)?;
                let block = self.plan_block(body, false)?;
                self.block_depth -= 1;
                Ok(PlanStmt::Do { span: *span, block })
            }
            ast::Stmt::Function { span, name, .. } => {
                if name.segments.len() == 1
                    && self.profile.is_builtin_spelling(
                        std::str::from_utf8(&name.segments[0].bytes).unwrap_or(""),
                    )
                {
                    return Err(self.err(
                        name.segments[0].span,
                        PlanErrorKind::BuiltinWrite {
                            spelling: String::from_utf8_lossy(&name.segments[0].bytes).into_owned(),
                        },
                    ));
                }
                Err(self.unsupported_stmt(*span, "function declaration"))
            }
            ast::Stmt::While { span, .. } => Err(self.unsupported_stmt(*span, "while")),
            ast::Stmt::Repeat { span, .. } => Err(self.unsupported_stmt(*span, "repeat")),
            ast::Stmt::If { span, .. } => Err(self.unsupported_stmt(*span, "if")),
            ast::Stmt::NumericFor { span, .. } => Err(self.unsupported_stmt(*span, "numeric for")),
            ast::Stmt::GenericFor { span, .. } => Err(self.unsupported_stmt(*span, "generic for")),
            ast::Stmt::LocalFunction { span, .. } => {
                Err(self.unsupported_stmt(*span, "local function"))
            }
            ast::Stmt::CompoundAssign { span, .. } => {
                Err(self.unsupported_stmt(*span, "compound assignment"))
            }
            ast::Stmt::Label { span, .. } => Err(self.unsupported_stmt(*span, "label")),
            ast::Stmt::Goto { span, .. } => Err(self.unsupported_stmt(*span, "goto")),
            ast::Stmt::Break { .. } => Err(self.unsupported_stmt(span, "break")),
            ast::Stmt::Continue { .. } => Err(self.unsupported_stmt(span, "continue")),
        }
    }

    fn plan_table_literal(&mut self, expr: &ast::Expr) -> Result<ExprPlan, PlanError> {
        let ast::Expr::Table { span, fields } = expr else {
            return Err(self.unsupported_expr(expr.span(), "non-table local initializer"));
        };
        if !fields.is_empty() {
            return Err(self.unsupported_expr(*span, "non-empty table constructor"));
        }
        self.add_ast(*span)?;
        self.add_plan_node(*span)?;
        let alloc = self.compiler_call(CompilerOp::NewTable, *span)?;
        Ok(ExprPlan::Table { span: *span, alloc })
    }

    fn plan_value(&mut self, expr: &ast::Expr) -> Result<ExprPlan, PlanError> {
        match expr {
            ast::Expr::Table { .. } => self.plan_table_literal(expr),
            ast::Expr::String { span, bytes } => {
                let value = String::from_utf8(bytes.clone())
                    .map_err(|_| self.unsupported_expr(*span, "non-UTF-8 string literal"))?;
                self.add_ast(*span)?;
                self.add_plan_node(*span)?;
                Ok(ExprPlan::String { span: *span, value })
            }
            ast::Expr::Number { span, raw, kind } => {
                if !matches!(kind, ast::NumberKind::Integer | ast::NumberKind::Float) {
                    return Err(self.unsupported_expr(*span, "non-decimal number literal"));
                }
                let value = raw
                    .parse::<f64>()
                    .map_err(|_| self.unsupported_expr(*span, "unparseable number literal"))?;
                self.add_ast(*span)?;
                self.add_plan_node(*span)?;
                Ok(ExprPlan::Number { span: *span, value })
            }
            ast::Expr::Bool { span, value } => {
                self.add_ast(*span)?;
                self.add_plan_node(*span)?;
                Ok(ExprPlan::Bool {
                    span: *span,
                    value: *value,
                })
            }
            ast::Expr::Nil { span } => {
                self.add_ast(*span)?;
                self.add_plan_node(*span)?;
                Ok(ExprPlan::Nil { span: *span })
            }
            ast::Expr::Name { span, name } => self.plan_local_name(*span, name),
            other => Err(self.unsupported_expr(other.span(), "value expression")),
        }
    }

    fn plan_local_name(
        &mut self,
        span: ast::Span,
        _name: &ast::Name,
    ) -> Result<ExprPlan, PlanError> {
        let Some(use_site) = self.unit.use_at(span) else {
            return Err(self.err(
                span,
                PlanErrorKind::ForeignBinding {
                    binding: usize::MAX,
                },
            ));
        };
        let Some(binding) = use_site.binding else {
            return Err(self.unsupported_expr(span, "global name value"));
        };
        if use_site.function_id != 0 {
            return Err(self.unsupported_expr(span, "captured name value"));
        }
        self.add_ast(span)?;
        self.add_plan_node(span)?;
        Ok(ExprPlan::Local {
            span,
            binding,
            use_span: use_site.span,
        })
    }

    fn plan_target(&mut self, target: &ast::AssignTarget) -> Result<TargetPlan, PlanError> {
        match target {
            ast::AssignTarget::Name(name) => {
                if self
                    .profile
                    .is_builtin_spelling(&String::from_utf8_lossy(&name.bytes))
                {
                    return Err(self.err(
                        name.span,
                        PlanErrorKind::BuiltinWrite {
                            spelling: String::from_utf8_lossy(&name.bytes).into_owned(),
                        },
                    ));
                }
                Err(self.unsupported_target(name.span, "plain name assignment target"))
            }
            ast::AssignTarget::Field {
                span,
                table,
                name,
                nav,
            } => {
                if *nav {
                    return Err(self.unsupported_target(*span, "optional field target"));
                }
                let base = self.plan_target_base(table)?;
                let field = String::from_utf8(name.bytes.clone())
                    .map_err(|_| self.unsupported_target(*span, "non-UTF-8 field name"))?;
                self.add_ast(*span)?;
                self.add_plan_node(*span)?;
                Ok(TargetPlan::Field {
                    span: *span,
                    table: Box::new(base),
                    name: field,
                })
            }
            ast::AssignTarget::Index {
                span,
                table,
                key,
                nav,
            } => {
                if *nav {
                    return Err(self.unsupported_target(*span, "optional index target"));
                }
                let base = self.plan_target_base(table)?;
                let key = self.plan_index_key(key)?;
                self.add_ast(*span)?;
                self.add_plan_node(*span)?;
                Ok(TargetPlan::Index {
                    span: *span,
                    table: Box::new(base),
                    key: Box::new(key),
                })
            }
        }
    }

    fn plan_target_base(&mut self, expr: &ast::Expr) -> Result<ExprPlan, PlanError> {
        match expr {
            ast::Expr::Name { span, name } => {
                let spelling = String::from_utf8_lossy(&name.bytes);
                if spelling == "_G" || spelling == "_ENV" {
                    return Err(self.unsupported_target(*span, "_G/_ENV receiver"));
                }
                self.plan_local_name(*span, name)
            }
            other => Err(self.unsupported_target(other.span(), "non-local target receiver")),
        }
    }

    fn plan_index_key(&mut self, expr: &ast::Expr) -> Result<ExprPlan, PlanError> {
        match expr {
            ast::Expr::String { .. } | ast::Expr::Number { .. } => self.plan_value(expr),
            other => Err(self.unsupported_target(other.span(), "non-literal index key")),
        }
    }

    fn plan_call_expr(
        &mut self,
        expr: &ast::Expr,
        origin: SiteOrigin,
    ) -> Result<ExprPlan, PlanError> {
        let ast::Expr::SuffixChain { span, base, steps } = expr else {
            return Err(self.unsupported_call(expr.span(), "non-chain call expression"));
        };
        let ast::Expr::Name {
            span: callee_span,
            name,
        } = base.as_ref()
        else {
            return Err(self.unsupported_call(*span, "non-name callee"));
        };
        let [
            ast::Suffix::Call {
                args: ast::Args::List(list),
                nav: false,
                ..
            },
        ] = steps.as_slice()
        else {
            return Err(self.unsupported_call(*span, "method or complex call chain"));
        };
        let spelling = std::str::from_utf8(&name.bytes)
            .map_err(|_| self.unsupported_call(*callee_span, "non-UTF-8 callee"))?
            .to_string();
        let use_site = self.unit.use_at(*callee_span).ok_or_else(|| {
            self.err(
                *callee_span,
                PlanErrorKind::ForeignBinding {
                    binding: usize::MAX,
                },
            )
        })?;
        if use_site.binding.is_some() {
            if self.profile.is_builtin_spelling(&spelling) {
                return Err(self.err(*callee_span, PlanErrorKind::ShadowedBuiltin { spelling }));
            }
            return Err(self.unsupported_call(*callee_span, "lexically bound callee"));
        }
        let Some(rule) = self.profile.builtin(&spelling) else {
            if spelling == "require" {
                let spec_span = list.exprs.first().map(ast::Expr::span).unwrap_or(*span);
                return Err(self.err(
                    spec_span,
                    PlanErrorKind::ImportRefused {
                        spec: self.unit.text(spec_span).to_string(),
                    },
                ));
            }
            return Err(self.unsupported_call(*callee_span, "unknown callee"));
        };
        self.add_ast(*span)?;
        self.add_plan_node(*span)?;
        self.add_ast(*callee_span)?;
        self.add_plan_node(*callee_span)?;
        let callee = ExprPlan::GlobalName {
            span: *callee_span,
            name: spelling.clone(),
        };
        let mut args = Vec::with_capacity(list.exprs.len());
        for arg in &list.exprs {
            args.push(self.plan_value(arg)?);
        }
        let line = self.unit.line_of(*callee_span);
        match rule.op {
            BuiltinOp::SetMetatable => {
                if args.len() != 2 {
                    return Err(self.err(
                        *span,
                        PlanErrorKind::WrongArity {
                            expected: 2,
                            actual: args.len(),
                        },
                    ));
                }
                if !matches!(args[0], ExprPlan::Local { .. })
                    || !matches!(args[1], ExprPlan::Local { .. } | ExprPlan::Nil { .. })
                {
                    return Err(self.unsupported_call(*span, "setmetatable argument shape"));
                }
            }
            BuiltinOp::CollectGarbageCollect => {
                if args.len() != 1 {
                    return Err(self.err(
                        *span,
                        PlanErrorKind::WrongArity {
                            expected: 1,
                            actual: args.len(),
                        },
                    ));
                }
                let ExprPlan::String { value, .. } = &args[0] else {
                    return Err(self.unsupported_call(*span, "non-literal collectgarbage mode"));
                };
                if value != "collect" {
                    return Err(self.unsupported_call(*span, "collectgarbage mode"));
                }
            }
            BuiltinOp::RawLen => {
                if args.len() != 1 {
                    return Err(self.err(
                        *span,
                        PlanErrorKind::WrongArity {
                            expected: 1,
                            actual: args.len(),
                        },
                    ));
                }
                if !matches!(args[0], ExprPlan::Local { .. }) {
                    return Err(self.unsupported_call(*span, "rawlen argument shape"));
                }
            }
        }
        self.budget.add_call_site(self.profile.caps, *span, line)?;
        let target = resolve_target(self.catalog, self.profile, rule.target.name, *span, line)?;
        let id = u32::try_from(self.sites.len()).unwrap_or(u32::MAX);
        let call = self.push_call(*span, HostOrigin::Source(id), target)?;
        let roots = if rule.op == BuiltinOp::CollectGarbageCollect {
            self.scopes.iter().flatten().copied().collect()
        } else {
            Vec::new()
        };
        self.sites.push(SitePlan {
            id,
            span: *span,
            callee_span: *callee_span,
            line,
            origin,
            call,
            callee,
            args,
            decision: SiteDecision::Admit(rule.op),
            roots,
        });
        Ok(ExprPlan::Call {
            span: *span,
            site: id,
        })
    }

    fn plan_return_value(&mut self, expr: &ast::Expr) -> Result<ExprPlan, PlanError> {
        let value = self.plan_call_expr(expr, SiteOrigin::ReturnValue)?;
        let ExprPlan::Call { site, .. } = value else {
            return Err(self.unsupported_expr(expr.span(), "non-call return value"));
        };
        if !matches!(
            self.sites[site as usize].decision,
            SiteDecision::Admit(BuiltinOp::RawLen)
        ) {
            return Err(self.unsupported_expr(expr.span(), "return call is not rawlen"));
        }
        Ok(value)
    }

    fn declare_binding(&mut self, name: &ast::Name) -> Result<BindingId, PlanError> {
        let Some(binding) = self
            .unit
            .resolution
            .bindings
            .iter()
            .position(|binding| binding.span == name.span && binding.name == name.bytes)
        else {
            return Err(self.err(
                name.span,
                PlanErrorKind::ForeignBinding {
                    binding: usize::MAX,
                },
            ));
        };
        let resolved = &self.unit.resolution.bindings[binding];
        if resolved.function_id != 0 || resolved.kind != resolve::BindingKind::Local {
            return Err(self.unsupported_stmt(name.span, "non-chunk local binding"));
        }
        let line = self.unit.line_of(name.span);
        self.budget
            .add_binding(self.profile.caps, name.span, line)?;
        let id = self.bindings.len();
        self.bindings.push(BindingPlan {
            id,
            name: String::from_utf8_lossy(&name.bytes).into_owned(),
            decl_span: name.span,
            scope_id: resolved.scope_id,
            kind: BindingKindPlan::Local,
        });
        if let Some(scope) = self.scopes.last_mut() {
            scope.push(id);
        }
        Ok(id)
    }
}

fn stmt_span(stmt: &ast::Stmt) -> ast::Span {
    match stmt {
        ast::Stmt::Empty { span }
        | ast::Stmt::Do { span, .. }
        | ast::Stmt::While { span, .. }
        | ast::Stmt::Repeat { span, .. }
        | ast::Stmt::If { span, .. }
        | ast::Stmt::NumericFor { span, .. }
        | ast::Stmt::GenericFor { span, .. }
        | ast::Stmt::Local { span, .. }
        | ast::Stmt::LocalFunction { span, .. }
        | ast::Stmt::Function { span, .. }
        | ast::Stmt::Assign { span, .. }
        | ast::Stmt::CompoundAssign { span, .. }
        | ast::Stmt::Call { span, .. }
        | ast::Stmt::Label { span, .. }
        | ast::Stmt::Goto { span, .. }
        | ast::Stmt::Break { span }
        | ast::Stmt::Continue { span }
        | ast::Stmt::Return { span, .. } => *span,
    }
}

/// Independent structural validation. It never re-plans; it compares the AST
/// shape, resolver identities, site/call references, projected imports and the
/// recorded budget. Success installs the emitter's seal.
pub fn validate_plan(
    unit: &Unit,
    catalog: &HostApiCatalog,
    profile: &Profile,
    plan: &mut PlannedUnit,
) -> Result<(), PlanError> {
    let mut ast_shape = Vec::new();
    ast_shape_block(&unit.chunk.body, &mut ast_shape);
    let mut plan_shape = Vec::new();
    plan_shape_block(&plan.chunk, plan, &mut plan_shape);
    validate_shape(unit, &ast_shape, &plan_shape)?;

    validate_bindings(unit, plan)?;
    validate_calls_and_sites(unit, plan)?;

    let actual = count_budget(plan, ast_shape.len(), plan_shape.len());
    for (counter, planned, actual) in [
        (
            "source_bytes",
            plan.budget.source_bytes,
            actual.source_bytes,
        ),
        ("ast_nodes", plan.budget.ast_nodes, actual.ast_nodes),
        ("plan_nodes", plan.budget.plan_nodes, actual.plan_nodes),
        ("bindings", plan.budget.bindings, actual.bindings),
        ("call_sites", plan.budget.call_sites, actual.call_sites),
        ("host_calls", plan.budget.host_calls, actual.host_calls),
        (
            "instructions",
            plan.budget.instructions,
            actual.instructions,
        ),
        ("locals", plan.budget.locals, actual.locals),
        ("blocks", plan.budget.blocks, actual.blocks),
    ] {
        if planned != actual {
            return Err(error(
                Phase::Validate,
                plan.chunk.span,
                unit.line_of(plan.chunk.span),
                PlanErrorKind::BudgetMismatch {
                    counter,
                    planned,
                    actual,
                },
            ));
        }
    }
    check_caps(plan, unit)?;
    validate_bindings(unit, plan)?;
    validate_calls_and_sites(unit, plan)?;
    validate_imports(plan, catalog, profile)?;
    plan.seal = Some(Seal);
    Ok(())
}

fn validate_shape(
    unit: &Unit,
    ast_shape: &[(&'static str, ast::Span)],
    plan_shape: &[(&'static str, ast::Span)],
) -> Result<(), PlanError> {
    let common = ast_shape.len().min(plan_shape.len());
    for index in 0..common {
        if ast_shape[index] != plan_shape[index] {
            return Err(error(
                Phase::Validate,
                ast_shape[index].1,
                unit.line_of(ast_shape[index].1),
                PlanErrorKind::ShapeMismatch {
                    ast_shape: format!("{}@{:?}", ast_shape[index].0, ast_shape[index].1),
                    plan_shape: format!("{}@{:?}", plan_shape[index].0, plan_shape[index].1),
                },
            ));
        }
    }
    if ast_shape.len() > plan_shape.len() {
        let span = ast_shape[plan_shape.len()].1;
        return Err(error(
            Phase::Validate,
            span,
            unit.line_of(span),
            PlanErrorKind::UnplannedAstNode { span },
        ));
    }
    if plan_shape.len() > ast_shape.len() {
        let (_, span) = plan_shape[ast_shape.len()];
        return Err(error(
            Phase::Validate,
            span,
            unit.line_of(span),
            PlanErrorKind::ExtraPlanNode { span },
        ));
    }
    Ok(())
}

fn ast_shape_block(block: &ast::Block, out: &mut Vec<(&'static str, ast::Span)>) {
    for stmt in &block.stmts {
        match stmt {
            ast::Stmt::Empty { span } => out.push(("stmt:empty", *span)),
            ast::Stmt::Local { span, values, .. } => {
                out.push(("stmt:local", *span));
                for value in &values.exprs {
                    ast_shape_expr(value, out);
                }
            }
            ast::Stmt::Assign {
                span,
                targets,
                values,
                ..
            } => {
                out.push(("stmt:assign", *span));
                for target in targets {
                    ast_shape_target(target, out);
                }
                for value in &values.exprs {
                    ast_shape_expr(value, out);
                }
            }
            ast::Stmt::Call { span, call } => {
                out.push(("stmt:call", *span));
                ast_shape_expr(call, out);
            }
            ast::Stmt::Return { span, values, .. } => {
                out.push(("stmt:return", *span));
                for value in &values.exprs {
                    ast_shape_expr(value, out);
                }
            }
            ast::Stmt::Do { span, body } => {
                out.push(("stmt:do", *span));
                ast_shape_block(body, out);
            }
            other => out.push(("stmt:other", stmt_span(other))),
        }
    }
}

fn ast_shape_target(target: &ast::AssignTarget, out: &mut Vec<(&'static str, ast::Span)>) {
    match target {
        ast::AssignTarget::Name(name) => out.push(("target:name", name.span)),
        ast::AssignTarget::Field { span, table, .. } => {
            out.push(("target:field", *span));
            ast_shape_expr(table, out);
        }
        ast::AssignTarget::Index {
            span, table, key, ..
        } => {
            out.push(("target:index", *span));
            ast_shape_expr(table, out);
            ast_shape_expr(key, out);
        }
    }
}

fn ast_shape_expr(expr: &ast::Expr, out: &mut Vec<(&'static str, ast::Span)>) {
    match expr {
        ast::Expr::Nil { span } => out.push(("expr:nil", *span)),
        ast::Expr::Bool { span, .. } => out.push(("expr:bool", *span)),
        ast::Expr::Number { span, .. } => out.push(("expr:number", *span)),
        ast::Expr::String { span, .. } => out.push(("expr:string", *span)),
        ast::Expr::Name { span, .. } => out.push(("expr:name", *span)),
        ast::Expr::Paren { span, inner } => {
            out.push(("expr:paren", *span));
            ast_shape_expr(inner, out);
        }
        ast::Expr::Table { span, fields } => {
            out.push(("expr:table", *span));
            for field in fields {
                match field {
                    ast::Field::Index { span, key, value } => {
                        out.push(("field:index", *span));
                        ast_shape_expr(key, out);
                        ast_shape_expr(value, out);
                    }
                    ast::Field::Name { span, value, .. } => {
                        out.push(("field:name", *span));
                        ast_shape_expr(value, out);
                    }
                    ast::Field::Item { span, value } => {
                        out.push(("field:item", *span));
                        ast_shape_expr(value, out);
                    }
                }
            }
        }
        ast::Expr::SuffixChain { span, base, steps }
            if matches!(
                steps.as_slice(),
                [ast::Suffix::Call {
                    args: ast::Args::List(_),
                    nav: false,
                    ..
                }]
            ) =>
        {
            out.push(("expr:call", *span));
            ast_shape_expr(base, out);
            if let [
                ast::Suffix::Call {
                    args: ast::Args::List(list),
                    ..
                },
            ] = steps.as_slice()
            {
                for arg in &list.exprs {
                    ast_shape_expr(arg, out);
                }
            }
        }
        other => out.push(("expr:other", other.span())),
    }
}

fn plan_shape_block(
    block: &BlockPlan,
    plan: &PlannedUnit,
    out: &mut Vec<(&'static str, ast::Span)>,
) {
    for stmt in &block.stmts {
        out.push((stmt.shape(), stmt.span()));
        match stmt {
            PlanStmt::Local { value, .. } => plan_shape_expr(value, plan, out),
            PlanStmt::Assign { target, value, .. } => {
                plan_shape_target(target, plan, out);
                plan_shape_expr(value, plan, out);
            }
            PlanStmt::Call { call, .. } => plan_shape_expr(call, plan, out),
            PlanStmt::Return { value, .. } => plan_shape_expr(value, plan, out),
            PlanStmt::Do { block, .. } => plan_shape_block(block, plan, out),
            PlanStmt::Skipped { .. } => {}
        }
    }
}

fn plan_shape_target(
    target: &TargetPlan,
    plan: &PlannedUnit,
    out: &mut Vec<(&'static str, ast::Span)>,
) {
    out.push((target.shape(), target.span()));
    match target {
        TargetPlan::Field { table, .. } => plan_shape_expr(table, plan, out),
        TargetPlan::Index { table, key, .. } => {
            plan_shape_expr(table, plan, out);
            plan_shape_expr(key, plan, out);
        }
    }
}

/// Emit the same normalized shape as [`ast_shape_expr`]. A planned call owns
/// its callee and argument expression plans in the site table, so the walker
/// expands them here rather than storing duplicate expression nodes.
fn plan_shape_expr(expr: &ExprPlan, plan: &PlannedUnit, out: &mut Vec<(&'static str, ast::Span)>) {
    out.push((expr.shape(), expr.span()));
    if let ExprPlan::Call { site, .. } = expr {
        let site = &plan.sites[*site as usize];
        out.push((site.callee.shape(), site.callee.span()));
        for arg in &site.args {
            plan_shape_expr(arg, plan, out);
        }
    }
}

fn count_budget(plan: &PlannedUnit, ast_nodes: usize, plan_nodes: usize) -> Budget {
    let mut budget = Budget {
        source_bytes: plan.budget.source_bytes,
        ..Budget::default()
    };
    budget.plan_nodes = u32::try_from(plan_nodes).unwrap_or(u32::MAX);
    budget.ast_nodes = u32::try_from(ast_nodes).unwrap_or(u32::MAX);
    budget.bindings = u32::try_from(plan.bindings.len()).unwrap_or(u32::MAX);
    budget.call_sites = u32::try_from(plan.sites.len()).unwrap_or(u32::MAX);
    budget.host_calls = u32::try_from(plan.calls.len()).unwrap_or(u32::MAX);
    budget.blocks = count_blocks(&plan.chunk);
    budget.instructions = count_instructions(&plan.chunk);
    budget.locals = budget.bindings + u32::from(has_ignored_slot(&plan.chunk));
    budget
}

fn count_blocks(block: &BlockPlan) -> u32 {
    block
        .stmts
        .iter()
        .map(|stmt| match stmt {
            PlanStmt::Do { block, .. } => 1 + count_blocks(block),
            _ => 0,
        })
        .sum()
}

fn count_instructions(block: &BlockPlan) -> u32 {
    block
        .stmts
        .iter()
        .map(|stmt| match stmt {
            PlanStmt::Local { .. }
            | PlanStmt::Assign { .. }
            | PlanStmt::Call { .. }
            | PlanStmt::Return { .. } => 1,
            PlanStmt::Do { block, .. } => count_instructions(block),
            PlanStmt::Skipped { .. } => 0,
        })
        .sum()
}

fn has_ignored_slot(block: &BlockPlan) -> bool {
    block.stmts.iter().any(|stmt| match stmt {
        PlanStmt::Assign { .. } | PlanStmt::Call { .. } => true,
        PlanStmt::Do { block, .. } => has_ignored_slot(block),
        _ => false,
    })
}

fn check_caps(plan: &PlannedUnit, unit: &Unit) -> Result<(), PlanError> {
    let caps = plan.caps;
    for (cap, used, limit) in [
        ("source_bytes", plan.budget.source_bytes, caps.source_bytes),
        ("bindings", plan.budget.bindings, caps.bindings),
        ("call_sites", plan.budget.call_sites, caps.call_sites),
        ("host_calls", plan.budget.host_calls, caps.host_calls),
        ("ast_nodes", plan.budget.ast_nodes, caps.ast_nodes),
        ("plan_nodes", plan.budget.plan_nodes, caps.plan_nodes),
        ("instructions", plan.budget.instructions, caps.instructions),
        ("locals", plan.budget.locals, caps.locals),
        ("blocks", plan.budget.blocks, caps.blocks),
    ] {
        if used > limit {
            return Err(cap_error(
                cap,
                used,
                limit,
                plan.chunk.span,
                unit.line_of(plan.chunk.span),
            ));
        }
    }
    Ok(())
}

fn validate_bindings(unit: &Unit, plan: &PlannedUnit) -> Result<(), PlanError> {
    for (index, binding) in plan.bindings.iter().enumerate() {
        if binding.id != index {
            return Err(error(
                Phase::Validate,
                binding.decl_span,
                unit.line_of(binding.decl_span),
                PlanErrorKind::ForeignBinding {
                    binding: binding.id,
                },
            ));
        }
        let resolved = &unit.resolution.bindings[binding.id];
        if resolved.span != binding.decl_span
            || resolved.name != binding.name.as_bytes()
            || resolved.function_id != 0
            || resolved.kind != resolve::BindingKind::Local
            || resolved.scope_id != binding.scope_id
        {
            return Err(error(
                Phase::Validate,
                binding.decl_span,
                unit.line_of(binding.decl_span),
                PlanErrorKind::ForeignBinding {
                    binding: binding.id,
                },
            ));
        }
    }
    let mut visit = |expr: &ExprPlan| -> Result<(), PlanError> {
        if let ExprPlan::Local {
            span,
            binding,
            use_span,
        } = expr
        {
            let Some(use_site) = unit.use_at(*use_span) else {
                return Err(error(
                    Phase::Validate,
                    *span,
                    unit.line_of(*span),
                    PlanErrorKind::ForeignBinding { binding: *binding },
                ));
            };
            if use_site.binding != Some(*binding) || *use_span != *span {
                return Err(error(
                    Phase::Validate,
                    *span,
                    unit.line_of(*span),
                    PlanErrorKind::ForeignBinding { binding: *binding },
                ));
            }
        }
        Ok(())
    };
    visit_block_exprs(&plan.chunk, &mut visit)?;
    for site in &plan.sites {
        if !matches!(site.callee, ExprPlan::GlobalName { .. }) {
            return Err(error(
                Phase::Validate,
                site.callee_span,
                unit.line_of(site.callee_span),
                PlanErrorKind::ShapeMismatch {
                    ast_shape: "expr:name(global)".to_string(),
                    plan_shape: format!("{:?}", site.decision),
                },
            ));
        }
        if let ExprPlan::GlobalName { span, .. } = &site.callee {
            let Some(use_site) = unit.use_at(*span) else {
                return Err(error(
                    Phase::Validate,
                    *span,
                    unit.line_of(*span),
                    PlanErrorKind::ForeignBinding {
                        binding: usize::MAX,
                    },
                ));
            };
            if use_site.binding.is_some() || use_site.function_id != 0 {
                return Err(error(
                    Phase::Validate,
                    *span,
                    unit.line_of(*span),
                    PlanErrorKind::ShadowedBuiltin {
                        spelling: "lexical callee".to_string(),
                    },
                ));
            }
        }
        for arg in &site.args {
            visit(arg)?;
        }
        for root in &site.roots {
            if *root >= plan.bindings.len() {
                return Err(error(
                    Phase::Validate,
                    site.span,
                    site.line,
                    PlanErrorKind::ForeignBinding { binding: *root },
                ));
            }
        }
    }
    Ok(())
}

fn visit_block_exprs(
    block: &BlockPlan,
    visit: &mut impl FnMut(&ExprPlan) -> Result<(), PlanError>,
) -> Result<(), PlanError> {
    fn visit_expr(
        expr: &ExprPlan,
        visit: &mut impl FnMut(&ExprPlan) -> Result<(), PlanError>,
    ) -> Result<(), PlanError> {
        visit(expr)?;
        if let ExprPlan::Call { .. } = expr {
            // Site args are visited from the site table.
        }
        Ok(())
    }
    for stmt in &block.stmts {
        match stmt {
            PlanStmt::Local { value, .. } => visit_expr(value, visit)?,
            PlanStmt::Assign { target, value, .. } => {
                match target {
                    TargetPlan::Field { table, .. } => visit_expr(table, visit)?,
                    TargetPlan::Index { table, key, .. } => {
                        visit_expr(table, visit)?;
                        visit_expr(key, visit)?;
                    }
                }
                visit_expr(value, visit)?;
            }
            PlanStmt::Call { call, .. } => visit_expr(call, visit)?,
            PlanStmt::Return { value, .. } => visit_expr(value, visit)?,
            PlanStmt::Do { block, .. } => visit_block_exprs(block, visit)?,
            PlanStmt::Skipped { .. } => {}
        }
    }
    Ok(())
}

fn validate_calls_and_sites(unit: &Unit, plan: &PlannedUnit) -> Result<(), PlanError> {
    for (index, call) in plan.calls.iter().enumerate() {
        if call.id != u32::try_from(index).unwrap_or(u32::MAX) {
            return Err(error(
                Phase::Validate,
                call.span,
                call.line,
                PlanErrorKind::BudgetMismatch {
                    counter: "host_calls",
                    planned: call.id,
                    actual: u32::try_from(index).unwrap_or(u32::MAX),
                },
            ));
        }
    }
    for (index, site) in plan.sites.iter().enumerate() {
        if site.id != u32::try_from(index).unwrap_or(u32::MAX) {
            return Err(error(
                Phase::Validate,
                site.span,
                site.line,
                PlanErrorKind::DuplicateSite { site: site.id },
            ));
        }
        let Some(call) = plan.calls.get(site.call as usize) else {
            return Err(error(
                Phase::Validate,
                site.span,
                site.line,
                PlanErrorKind::SiteWithoutCall { site: site.id },
            ));
        };
        if call.origin != HostOrigin::Source(site.id) {
            return Err(error(
                Phase::Validate,
                site.span,
                site.line,
                PlanErrorKind::SecondTarget { site: site.id },
            ));
        }
    }

    let mut referenced = vec![0u8; plan.calls.len()];
    for site in &plan.sites {
        mark_call(plan, &mut referenced, site.call, None, site)?;
    }
    mark_block_calls(plan, &plan.chunk, &mut referenced)?;
    for (index, count) in referenced.iter().enumerate() {
        if *count != 1 {
            let call = &plan.calls[index];
            return Err(error(
                Phase::Validate,
                call.span,
                call.line,
                PlanErrorKind::CallWithoutSite {
                    call: u32::try_from(index).unwrap_or(u32::MAX),
                },
            ));
        }
    }
    let _ = unit;
    Ok(())
}

fn mark_call(
    plan: &PlannedUnit,
    referenced: &mut [u8],
    call: HostCallId,
    expected: Option<CompilerOp>,
    site_or_stmt: &impl Spanned,
) -> Result<(), PlanError> {
    let Some(target) = referenced.get_mut(call as usize) else {
        return Err(error(
            Phase::Validate,
            site_or_stmt.span(),
            1,
            PlanErrorKind::CallWithoutSite { call },
        ));
    };
    *target = target.saturating_add(1);
    if let Some(expected) = expected
        && plan.calls[call as usize].origin != HostOrigin::Compiler(expected)
    {
        return Err(error(
            Phase::Validate,
            site_or_stmt.span(),
            1,
            PlanErrorKind::SecondTarget { site: call },
        ));
    }
    Ok(())
}

trait Spanned {
    fn span(&self) -> ast::Span;
}

impl Spanned for SitePlan {
    fn span(&self) -> ast::Span {
        self.span
    }
}

impl Spanned for PlanStmt {
    fn span(&self) -> ast::Span {
        PlanStmt::span(self)
    }
}

fn mark_block_calls(
    plan: &PlannedUnit,
    block: &BlockPlan,
    referenced: &mut [u8],
) -> Result<(), PlanError> {
    for stmt in &block.stmts {
        match stmt {
            PlanStmt::Local { value, .. } => mark_expr_calls(plan, value, referenced, stmt)?,
            PlanStmt::Assign {
                target,
                value,
                edge,
                ..
            } => {
                mark_call(plan, referenced, *edge, Some(CompilerOp::SetEdge), stmt)?;
                mark_target_calls(plan, target, referenced, stmt)?;
                mark_expr_calls(plan, value, referenced, stmt)?;
            }
            PlanStmt::Call { call, .. } => mark_expr_calls(plan, call, referenced, stmt)?,
            PlanStmt::Return { value, finish, .. } => {
                mark_call(
                    plan,
                    referenced,
                    *finish,
                    Some(CompilerOp::ReturnScalar),
                    stmt,
                )?;
                mark_expr_calls(plan, value, referenced, stmt)?;
            }
            PlanStmt::Do { block, .. } => mark_block_calls(plan, block, referenced)?,
            PlanStmt::Skipped { .. } => {}
        }
    }
    Ok(())
}

fn mark_target_calls(
    plan: &PlannedUnit,
    target: &TargetPlan,
    referenced: &mut [u8],
    stmt: &impl Spanned,
) -> Result<(), PlanError> {
    match target {
        TargetPlan::Field { table, .. } => mark_expr_calls(plan, table, referenced, stmt),
        TargetPlan::Index { table, key, .. } => {
            mark_expr_calls(plan, table, referenced, stmt)?;
            mark_expr_calls(plan, key, referenced, stmt)
        }
    }
}

fn mark_expr_calls(
    plan: &PlannedUnit,
    expr: &ExprPlan,
    referenced: &mut [u8],
    stmt: &impl Spanned,
) -> Result<(), PlanError> {
    if let ExprPlan::Table { alloc, .. } = expr {
        mark_call(plan, referenced, *alloc, Some(CompilerOp::NewTable), stmt)?;
    }
    Ok(())
}

fn validate_imports(
    plan: &PlannedUnit,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<(), PlanError> {
    let imports = plan.project_imports()?;
    for import in &imports {
        let Some(spec) = profile.target_spec(&import.name) else {
            return Err(error(
                Phase::Validate,
                plan.chunk.span,
                1,
                PlanErrorKind::SecondTarget { site: 0 },
            ));
        };
        if spec.name != import.name {
            return Err(error(
                Phase::Validate,
                plan.chunk.span,
                1,
                PlanErrorKind::CatalogSchemaMismatch {
                    name: import.name.clone(),
                    expected: spec.name.to_string(),
                    actual: import.name.clone(),
                },
            ));
        }
        let named = catalog.functions_named(&import.name);
        let function = match named.as_slice() {
            [] => {
                return Err(error(
                    Phase::Validate,
                    plan.chunk.span,
                    1,
                    PlanErrorKind::MissingCatalogEntry {
                        name: import.name.clone(),
                    },
                ));
            }
            [single] => single,
            _ => {
                return Err(error(
                    Phase::Validate,
                    plan.chunk.span,
                    1,
                    PlanErrorKind::DuplicateCatalogIdentity {
                        name: import.name.clone(),
                    },
                ));
            }
        };
        let actual = HostImportSchema::from_function(catalog, function);
        if actual != import.schema {
            return Err(error(
                Phase::Validate,
                plan.chunk.span,
                1,
                PlanErrorKind::CatalogSchemaMismatch {
                    name: import.name.clone(),
                    expected: format!("{:?}", import.schema),
                    actual: format!("{actual:?}"),
                },
            ));
        }
    }
    Ok(())
}

// Test-only mutation API. Every mutation except the explicitly authorized
// sealed-target replacement clears the validation seal, so the emitter refuses
// the plan before producing any IR.
impl PlannedUnit {
    pub fn clear_seal(&mut self) {
        self.seal = None;
    }

    pub fn mutate_delete_first_statement(&mut self) {
        if !self.chunk.stmts.is_empty() {
            self.chunk.stmts.remove(0);
        }
        self.seal = None;
    }

    pub fn mutate_duplicate_first_statement(&mut self) {
        if let Some(stmt) = self.chunk.stmts.first().cloned() {
            self.chunk.stmts.push(stmt);
        }
        self.seal = None;
    }

    pub fn mutate_unplan_first_local(&mut self) {
        for stmt in &mut self.chunk.stmts {
            if matches!(stmt, PlanStmt::Local { .. }) {
                let span = stmt.span();
                *stmt = PlanStmt::Skipped {
                    span,
                    reason: SkipReason::EmptyStatement,
                };
                break;
            }
        }
        self.seal = None;
    }

    pub fn mutate_first_binding(&mut self, binding: BindingId) {
        fn retag_expr(expr: &mut ExprPlan, old: BindingId, new: BindingId) -> bool {
            if let ExprPlan::Local {
                binding: current, ..
            } = expr
                && *current == old
            {
                *current = new;
                return true;
            }
            false
        }
        fn retag_target(target: &mut TargetPlan, old: BindingId, new: BindingId) -> bool {
            match target {
                TargetPlan::Field { table, .. } => retag_expr(table, old, new),
                TargetPlan::Index { table, key, .. } => {
                    retag_expr(table, old, new) || retag_expr(key, old, new)
                }
            }
        }
        fn retag_block(block: &mut BlockPlan, old: BindingId, new: BindingId) -> bool {
            for stmt in &mut block.stmts {
                let changed = match stmt {
                    PlanStmt::Local { value, .. } => retag_expr(value, old, new),
                    PlanStmt::Assign { target, value, .. } => {
                        retag_target(target, old, new) || retag_expr(value, old, new)
                    }
                    PlanStmt::Call { call, .. } => retag_expr(call, old, new),
                    PlanStmt::Return { value, .. } => retag_expr(value, old, new),
                    PlanStmt::Do { block, .. } => retag_block(block, old, new),
                    PlanStmt::Skipped { .. } => false,
                };
                if changed {
                    return true;
                }
            }
            false
        }
        retag_block(&mut self.chunk, 0, binding);
        for site in &mut self.sites {
            for arg in &mut site.args {
                if retag_expr(arg, 0, binding) {
                    break;
                }
            }
        }
        self.seal = None;
    }

    pub fn mutate_push_second_site(&mut self) {
        if let Some(site) = self.sites.first().cloned() {
            self.sites.push(site);
        }
        self.seal = None;
    }

    /// Authorized sealed-target replacement for the emitter drift gate. The
    /// seal is intentionally retained: this models a test-only mutation of one
    /// already-validated plan target, not a new plan.
    pub fn mutate_site_target(&mut self, site: SiteId, target: HostTarget) {
        if let Some(site) = self.sites.get(site as usize)
            && let Some(call) = self.calls.get_mut(site.call as usize)
        {
            call.target = target;
        }
    }
}
