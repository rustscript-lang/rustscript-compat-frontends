//! Bounded declarative-prefix analysis for the production Lua frontend.
//!
//! This module is the production home of the accepted declarative-prefix
//! analyzer. Both `SourcePlugin` hooks call it on unchanged bytes: module-edge
//! discovery before any module I/O, and source compilation before lowering.
//! There is no object handoff between the hooks, so each hook runs the same
//! pure lexer/parser/resolver/analyzer over the same text.
//!
//! The prefix is the longest leading run of empty statements and exact
//! declaration shapes. Every other statement closes it permanently. Candidate
//! classification is separate from admission: no projected edge and no
//! statement-skip identity exists until the whole unit is admitted.
//!
//! Structures are sealed on purpose. `AnalyzedLuaUnit` exposes read-only
//! candidate evidence; only [`admit`] can build an [`AdmittedUnit`], and only
//! an `AdmittedUnit` projects ordered edges or statement-skip identities.

use super::ast::{
    Args, AssignTarget, Block, Chunk, Expr, ExprList, Field, FuncBody, LocalName, Name, ShortBody,
    Span, Stmt, Suffix,
};
use super::lexer::{self, Token};
use super::parser;
use super::resolve::{self, Resolution};

/// Hard cap on analyzed source. A larger unit refuses before every
/// input-proportional allocation, scan, lex or parse step.
pub(crate) const MAX_SOURCE_BYTES: usize = 64 * 1024;

/// Hard cap on structural nodes visited by the single admission walk. The
/// 4,096th charge is accepted; the 4,097th is refused and ends the walk.
pub(crate) const MAX_TRAVERSAL: u32 = 4096;

/// Test-private budget counters. Production never sees these; they exist so
/// the parity selectors can prove that the walk stops on the first refused
/// charge instead of only checking the diagnostic kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TraversalStats {
    /// Charges offered to the budget, including the one refused charge.
    pub attempts: u32,
    /// Charges accepted. Every accepted charge is followed by exactly one
    /// inspection of that node, and nothing is inspected after a refusal.
    pub inspected: u32,
    /// Refused charges. The walk stops on the first refusal, so this is one
    /// for a traversal failure and zero otherwise.
    pub refused: u32,
}

/// Test-private traversal evidence. `charged_spans` proves which nodes were
/// paid for; `callee_spans` records the paren/name nodes classified by the
/// charged suffix-chain callee descent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TraversalEvidence {
    pub stats: TraversalStats,
    /// Every successfully charged span, in walk order.
    pub charged_spans: Vec<Span>,
    /// Paren and name spans inspected by the charged callee descent. An entry
    /// is appended only after its span has been charged successfully.
    pub callee_spans: Vec<Span>,
}

/// Phase precedence for the one reported diagnostic. Within a phase the
/// earliest physical byte offset wins; resolver vector order is not order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Phase {
    SourceLimit,
    Lex,
    Parse,
    Resolve,
    ResolveLimit,
    TraversalLimit,
    Admission,
}

/// Structural use of an import binding, recorded by the single walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UseContext {
    /// `alias(...)`, the only named-import call shape.
    DirectCall,
    /// `alias.member(...)`, the only namespace/host call shape.
    MemberCall,
    /// Return, local value, argument, table item, or any other read.
    Value,
    /// `alias = ...` or `alias += ...`.
    AssignTarget,
    /// `alias.field = ...` or `alias[key] = ...` receiver.
    Receiver,
    /// `function alias.field()` / `function alias:method()` target.
    FunctionTarget,
    /// `alias:method(...)`.
    MethodCall,
    /// `alias.field` read or `alias[key]` read.
    IndexUse,
}

/// Import-specific refusal reason. A refused unit never reports a partial edge
/// set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ImportIssueKind {
    OutsidePrefix,
    UnsupportedShape,
    UnsupportedSpec,
    NamedHost,
    ReservedSpec,
    DuplicateAlias,
    ReservedAlias,
    NonAsciiAlias,
    NonAsciiMember,
    GlobalRequireCall,
    UnknownHost,
    ProfileDisabled,
    ImportUse(UseContext),
    Capture,
    UnresolvedBinding,
}

/// One diagnostic. `physical_line` always comes from `PhysicalMap`, never from
/// the lexer's logical `Token.line` or a line directive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AnalysisError {
    pub phase: Phase,
    pub span: Span,
    pub physical_line: u32,
    pub physical_column: u32,
    pub kind: Option<ImportIssueKind>,
    pub message: String,
}

impl AnalysisError {
    fn new(
        phase: Phase,
        span: Span,
        physical: &PhysicalMap,
        kind: Option<ImportIssueKind>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            phase,
            span,
            physical_line: physical.line_of(span.start),
            physical_column: physical.column_of(span.start),
            kind,
            message: message.into(),
        }
    }
}

/// Decoded static spec. The original literal span stays on `ImportDecl`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StaticSpec {
    RssFile { text: String, extensionless: bool },
    HostNamespace { text: String },
}

impl StaticSpec {
    pub(crate) fn text(&self) -> &str {
        match self {
            Self::RssFile { text, .. } | Self::HostNamespace { text } => text,
        }
    }
}

/// Admitted role of one declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ImportRole {
    Namespace {
        alias: String,
        spec: StaticSpec,
    },
    Named {
        alias: String,
        imported: String,
        spec: StaticSpec,
    },
    Host {
        alias: String,
        spec: StaticSpec,
    },
}

impl ImportRole {
    /// Alias spelling for the production lowering alias table.
    pub(crate) fn alias(&self) -> &str {
        match self {
            Self::Namespace { alias, .. }
            | Self::Named { alias, .. }
            | Self::Host { alias, .. } => alias,
        }
    }
}

/// One proven prefix declaration with exact source spans.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ImportDecl {
    pub stmt_index: u32,
    pub stmt_span: Span,
    pub binding: usize,
    pub name_span: Span,
    pub require_span: Span,
    pub call_span: Span,
    pub spec_span: Span,
    pub spec: StaticSpec,
    pub member_span: Option<Span>,
    pub physical_line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ImportCandidate {
    pub decl: ImportDecl,
    pub role: ImportRole,
}

/// A source-ordered import refusal found while classifying a unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ImportIssue {
    pub kind: ImportIssueKind,
    pub span: Span,
    pub stmt_index: u32,
}

/// Structural use context keyed by enclosing top-level statement and resolver
/// binding identity. Spelling is never the key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UseSite {
    pub stmt_index: u32,
    pub span: Span,
    pub binding: usize,
    pub function_id: u32,
    pub context: UseContext,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RetainedStmt {
    pub index: u32,
    pub span: Span,
    pub physical_line: u32,
}

/// Physical line starts. A CR, LF, CRLF or LFCR sequence advances exactly one
/// line. BOM, shebang, comments and directives never shift byte offsets.
#[derive(Clone, Debug)]
pub(crate) struct PhysicalMap {
    starts: Vec<u32>,
}

impl PhysicalMap {
    /// Constant-size map for diagnostics that must be produced before any
    /// input-proportional allocation. Every offset reports line one.
    pub(crate) fn none() -> Self {
        Self { starts: vec![0] }
    }

    pub(crate) fn new(bytes: &[u8]) -> Self {
        let mut starts = vec![0];
        let mut offset = 0;
        while offset < bytes.len() {
            let width = lexer::newline_width(&bytes[offset..]);
            if width == 0 {
                offset += 1;
                continue;
            }
            offset += width;
            starts.push(u32::try_from(offset).unwrap_or(u32::MAX));
        }
        Self { starts }
    }

    /// One-based physical line for a byte offset.
    pub(crate) fn line_of(&self, offset: u32) -> u32 {
        let index = self.starts.partition_point(|start| *start <= offset);
        u32::try_from(index).unwrap_or(u32::MAX).max(1)
    }

    pub(super) fn column_of(&self, offset: u32) -> u32 {
        let index = self.starts.partition_point(|start| *start <= offset);
        offset
            .saturating_sub(self.starts[index - 1])
            .saturating_add(1)
    }
}

/// The analyzed unit. Candidate evidence is readable but immutable; admission
/// state and the only projection path stay private to this module. An
/// unadmitted unit has no statement-to-import map, no edge list and no skip
/// list, so a caller cannot project or reopen a refused unit.
pub(crate) struct AnalyzedLuaUnit<'a> {
    source: &'a str,
    chunk: Chunk,
    resolution: Resolution,
    tokens: Vec<Token>,
    has_bom: bool,
    chunk_name: Option<Vec<u8>>,
    physical: PhysicalMap,
    candidates: Vec<ImportCandidate>,
    import_by_binding: Vec<Option<ImportRole>>,
    issues: Vec<ImportIssue>,
    uses: Vec<UseSite>,
    retained: Vec<RetainedStmt>,
    /// Sorted resolver evidence. Lookups are indexed; vector order is never
    /// treated as source order.
    name_uses: Vec<(Span, Option<usize>, u32)>,
    binding_spans: Vec<(Span, usize)>,
    /// The exact already-classified global `require` call per top-level
    /// statement. The structural walk still visits the whole statement and
    /// suppresses only this one duplicate diagnostic.
    classified_requires: Vec<Option<Span>>,
}

impl<'a> AnalyzedLuaUnit<'a> {
    pub(super) fn source(&self) -> &'a str {
        self.source
    }

    /// Exact source slice for a recorded span.
    pub(crate) fn slice(&self, span: Span) -> &'a str {
        &self.source[span.start as usize..span.end as usize]
    }

    pub(crate) fn chunk(&self) -> &Chunk {
        &self.chunk
    }

    pub(crate) fn resolution(&self) -> &Resolution {
        &self.resolution
    }

    pub(crate) fn tokens(&self) -> &[Token] {
        &self.tokens
    }

    pub(crate) fn has_bom(&self) -> bool {
        self.has_bom
    }

    /// Directive chunk name, if one was supplied. A leading space name and a
    /// BOM-prefixed name are different byte strings.
    pub(crate) fn chunk_name(&self) -> Option<&[u8]> {
        self.chunk_name.as_deref()
    }

    pub(crate) fn physical(&self) -> &PhysicalMap {
        &self.physical
    }

    pub(crate) fn candidates(&self) -> &[ImportCandidate] {
        &self.candidates
    }

    /// Read-only candidate refusals. Admission cannot be reopened or cleared
    /// through this accessor.
    pub(crate) fn issues(&self) -> &[ImportIssue] {
        &self.issues
    }

    pub(crate) fn uses(&self) -> &[UseSite] {
        &self.uses
    }

    pub(crate) fn retained(&self) -> &[RetainedStmt] {
        &self.retained
    }

    /// Read-only import role for one resolver binding.
    pub(crate) fn import_role(&self, binding: usize) -> Option<&ImportRole> {
        self.import_by_binding.get(binding)?.as_ref()
    }

    pub(super) fn use_binding(&self, span: Span) -> Option<usize> {
        lookup_name_use(&self.name_uses, span)?.0
    }

    pub(super) fn declaration_binding(&self, span: Span) -> Option<usize> {
        lookup_span(&self.binding_spans, span)
    }
}

fn lookup_name_use(
    entries: &[(Span, Option<usize>, u32)],
    span: Span,
) -> Option<(Option<usize>, u32)> {
    entries
        .binary_search_by(|(candidate, _, _)| {
            (candidate.start, candidate.end).cmp(&(span.start, span.end))
        })
        .ok()
        .map(|index| (entries[index].1, entries[index].2))
}

fn lookup_span<T: Copy>(entries: &[(Span, T)], span: Span) -> Option<T> {
    entries
        .binary_search_by(|(candidate, _)| {
            (candidate.start, candidate.end).cmp(&(span.start, span.end))
        })
        .ok()
        .map(|index| entries[index].1)
}

/// Lowerer profile. Both production hooks use one shared constant; there is no
/// discovery-mode difference.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LowererProfile {
    pub namespace_rss: bool,
    pub named_rss_direct_call: bool,
    pub host_namespace: bool,
    pub import_binding_as_value: bool,
    pub member_calls_on_import_namespace: bool,
    pub runtime_require: bool,
}

/// Production profile.
///
/// `named_rss_direct_call` stays disabled until the typed lowerer binds a
/// named alias. A named prefix import therefore refuses deterministically
/// instead of producing an edge that lowering cannot use.
pub(crate) const PRODUCTION_PROFILE: LowererProfile = LowererProfile {
    namespace_rss: true,
    named_rss_direct_call: false,
    host_namespace: true,
    import_binding_as_value: false,
    member_calls_on_import_namespace: true,
    runtime_require: false,
};

/// The accepted analyzer-spike profile. Parity selectors keep exercising the
/// full accepted contract, including named clause projection.
pub(crate) const TEST_PROFILE: LowererProfile = LowererProfile {
    namespace_rss: true,
    named_rss_direct_call: true,
    host_namespace: true,
    import_binding_as_value: false,
    member_calls_on_import_namespace: true,
    runtime_require: false,
};

/// Explicit immutable catalog. A host identifier is admitted only when this
/// exact catalog proves that namespace.
#[derive(Clone, Copy, Debug)]
pub(crate) struct HostCatalog {
    names: &'static [&'static str],
}

impl HostCatalog {
    pub(crate) const fn new(names: &'static [&'static str]) -> Self {
        Self { names }
    }

    fn contains(self, name: &str) -> bool {
        self.names.contains(&name)
    }
}

/// Production host catalog. Each entry is an exact host namespace this
/// frontend proves; nothing is inferred from a registered callback, a schema,
/// or the alias spelling. Adding a host namespace is an explicit edit here.
pub(crate) const PRODUCTION_HOST_CATALOG: HostCatalog =
    HostCatalog::new(&["io", "json", "re", "runtime"]);

/// Small explicit test catalog used by the accepted parity selectors.
pub(crate) const TEST_HOST_CATALOG: HostCatalog = HostCatalog::new(&["io"]);

/// Projected clause shape. This is analysis data only, not `ModuleImport`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ImportClauseProjection {
    Namespace(String),
    Named { imported: String, local: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProjectedImport {
    pub stmt_index: u32,
    pub spec: String,
    pub extensionless: bool,
    pub clause: ImportClauseProjection,
    pub physical_line: u32,
}

/// An admitted unit. This is the only type that owns ordered projected edges
/// and statement-skip identities, and only [`admit`] can construct it.
pub(crate) struct AdmittedUnit<'a> {
    unit: AnalyzedLuaUnit<'a>,
    projected: Vec<ProjectedImport>,
    statements_to_skip: Vec<u32>,
}

impl<'a> AdmittedUnit<'a> {
    /// Read-only view of the admitted analysis. Lowering reads statement spans
    /// and physical lines from here; it cannot add candidates or edges.
    pub(crate) fn unit(&self) -> &AnalyzedLuaUnit<'a> {
        &self.unit
    }

    pub(crate) fn candidates(&self) -> &[ImportCandidate] {
        self.unit.candidates()
    }

    /// Exact top-level statement indices consumed by admitted declarations, in
    /// source order. This is the only statement-skip authority.
    pub(crate) fn statements_to_skip(&self) -> &[u32] {
        &self.statements_to_skip
    }

    pub(crate) fn projected(&self) -> &[ProjectedImport] {
        &self.projected
    }
}

/// Project candidates in their existing source order. This is called only
/// after every admission check passed.
fn project_candidates(candidates: &[ImportCandidate]) -> Vec<ProjectedImport> {
    candidates
        .iter()
        .filter_map(|candidate| {
            let (spec, extensionless, clause) = match &candidate.role {
                ImportRole::Namespace { alias, spec } => match spec {
                    StaticSpec::RssFile {
                        text,
                        extensionless,
                    } => (
                        text,
                        *extensionless,
                        ImportClauseProjection::Namespace(alias.clone()),
                    ),
                    StaticSpec::HostNamespace { .. } => return None,
                },
                ImportRole::Named {
                    alias,
                    imported,
                    spec,
                } => match spec {
                    StaticSpec::RssFile {
                        text,
                        extensionless,
                    } => (
                        text,
                        *extensionless,
                        ImportClauseProjection::Named {
                            imported: imported.clone(),
                            local: alias.clone(),
                        },
                    ),
                    StaticSpec::HostNamespace { .. } => return None,
                },
                ImportRole::Host { .. } => return None,
            };
            Some(ProjectedImport {
                stmt_index: candidate.decl.stmt_index,
                spec: spec.clone(),
                extensionless,
                clause,
                physical_line: candidate.decl.physical_line,
            })
        })
        .collect()
}

/// Build the unit from unchanged bytes. The byte cap is checked before every
/// input-proportional allocation, scan, lex or parse step. Import refusals are
/// recorded for admission.
pub(crate) fn analyze(source: &str) -> Result<AnalyzedLuaUnit<'_>, AnalysisError> {
    analyze_core(source, false, false).0
}

/// Test-only entry point that also returns the structural-walk budget
/// evidence, including when the walk refused a charge.
pub(crate) fn analyze_with_traversal_evidence(
    source: &str,
) -> (
    Result<AnalyzedLuaUnit<'_>, AnalysisError>,
    TraversalEvidence,
) {
    let (result, evidence) = analyze_core(source, true, false);
    (result, evidence.unwrap_or_default())
}

fn analyze_core<'a>(
    source: &'a str,
    record: bool,
    compat_statements: bool,
) -> (
    Result<AnalyzedLuaUnit<'a>, AnalysisError>,
    Option<TraversalEvidence>,
) {
    if source.len() > MAX_SOURCE_BYTES {
        let physical = PhysicalMap::none();
        return (
            Err(AnalysisError::new(
                Phase::SourceLimit,
                Span::new(0, source.len()),
                &physical,
                None,
                "source byte cap exceeded",
            )),
            None,
        );
    }
    let physical = PhysicalMap::new(source.as_bytes());
    let (lexed, chunk_name) = match lexer::lex_with_metadata(source.as_bytes()) {
        Ok(scanned) => scanned,
        Err(error) => {
            return (
                Err(AnalysisError::new(
                    Phase::Lex,
                    error.span,
                    &physical,
                    None,
                    error.message,
                )),
                None,
            );
        }
    };
    let chunk = match parser::parse_with_statements(
        source.as_bytes(),
        &lexed.tokens,
        lexed.has_bom,
        compat_statements,
    ) {
        Ok(chunk) => chunk,
        Err(error) => {
            return (
                Err(AnalysisError::new(
                    Phase::Parse,
                    error.span,
                    &physical,
                    None,
                    error.message,
                )),
                None,
            );
        }
    };
    let resolution = resolve::resolve(&chunk);
    if let Some(error) = first_resolve_error(&resolution) {
        let span = resolve_error_span(error);
        return (
            Err(AnalysisError::new(
                Phase::Resolve,
                span,
                &physical,
                None,
                format!("resolve error: {error:?}"),
            )),
            None,
        );
    }
    if let Some(limit) = first_resolve_limit(&resolution) {
        return (
            Err(AnalysisError::new(
                Phase::ResolveLimit,
                limit.span,
                &physical,
                None,
                format!(
                    "lexical {:?} limit: slot {} exceeds {}",
                    limit.kind, limit.count, limit.limit
                ),
            )),
            None,
        );
    }
    let mut name_uses: Vec<(Span, Option<usize>, u32)> = resolution
        .uses
        .iter()
        .map(|use_site| (use_site.span, use_site.binding, use_site.function_id))
        .collect();
    name_uses.sort_by_key(|(span, _, _)| (span.start, span.end));
    let mut binding_spans: Vec<(Span, usize)> = resolution
        .bindings
        .iter()
        .enumerate()
        .map(|(index, binding)| (binding.span, index))
        .collect();
    binding_spans.sort_by_key(|(span, _)| (span.start, span.end));
    let stmt_count = chunk.body.stmts.len();
    let mut unit = AnalyzedLuaUnit {
        source,
        has_bom: lexed.has_bom,
        chunk_name,
        tokens: lexed.tokens,
        chunk,
        import_by_binding: vec![None; resolution.bindings.len()],
        resolution,
        physical,
        candidates: Vec::new(),
        issues: Vec::new(),
        uses: Vec::new(),
        retained: Vec::new(),
        name_uses,
        binding_spans,
        classified_requires: vec![None; stmt_count],
    };
    unit.build_retained();
    unit.classify_prefix();
    let (outcome, evidence) = unit.collect_structural_evidence(record);
    if let Err(error) = outcome {
        return (Err(error), evidence);
    }
    (Ok(unit), evidence)
}

fn first_resolve_error(resolution: &Resolution) -> Option<&resolve::ResolveError> {
    resolution.errors.iter().min_by_key(|error| {
        let span = resolve_error_span(error);
        (span.start, span.end)
    })
}

fn resolve_error_span(error: &resolve::ResolveError) -> Span {
    match error {
        resolve::ResolveError::JumpIntoLocal { goto_span, .. } => *goto_span,
        resolve::ResolveError::UndefinedLabel { span, .. }
        | resolve::ResolveError::DuplicateLabel { span, .. }
        | resolve::ResolveError::BreakOutsideLoop { span }
        | resolve::ResolveError::ContinueOutsideLoop { span }
        | resolve::ResolveError::AssignConst { span, .. }
        | resolve::ResolveError::RedeclareConst { span, .. }
        | resolve::ResolveError::VarargOutside { span } => *span,
    }
}

fn first_resolve_limit(resolution: &Resolution) -> Option<&resolve::LexicalLimit> {
    resolution
        .limits
        .iter()
        .min_by_key(|limit| (limit.span.start, limit.span.end))
}

/// Admit the whole unit atomically. Any import-related refusal returns no
/// partial edge list and no skip set.
pub(crate) fn admit<'a>(
    unit: AnalyzedLuaUnit<'a>,
    profile: LowererProfile,
    catalog: HostCatalog,
) -> Result<AdmittedUnit<'a>, AnalysisError> {
    debug_assert!(
        !profile.runtime_require,
        "the Lua frontend never models runtime require"
    );
    let mut failures: Vec<(u32, u8, Span, ImportIssueKind, String)> = Vec::new();
    for issue in &unit.issues {
        failures.push((
            issue.span.start,
            0,
            issue.span,
            issue.kind.clone(),
            issue_message(&issue.kind),
        ));
    }
    for candidate in &unit.candidates {
        if let Some(kind) = profile_refusal(&candidate.role, profile) {
            failures.push((
                candidate.decl.name_span.start,
                1,
                candidate.decl.name_span,
                kind.clone(),
                issue_message(&kind),
            ));
        }
        if let ImportRole::Host { spec, .. } = &candidate.role
            && let StaticSpec::HostNamespace { text } = spec
            && !catalog.contains(text)
        {
            failures.push((
                candidate.decl.spec_span.start,
                1,
                candidate.decl.spec_span,
                ImportIssueKind::UnknownHost,
                issue_message(&ImportIssueKind::UnknownHost),
            ));
        }
    }
    for use_site in &unit.uses {
        let Some(role) = unit.import_by_binding[use_site.binding].as_ref() else {
            continue;
        };
        let binding = &unit.resolution.bindings[use_site.binding];
        if use_site.function_id != binding.function_id {
            failures.push((
                use_site.span.start,
                2,
                use_site.span,
                ImportIssueKind::Capture,
                issue_message(&ImportIssueKind::Capture),
            ));
            continue;
        }
        let shape_supported = matches!(
            (role, use_site.context),
            (ImportRole::Named { .. }, UseContext::DirectCall)
                | (
                    ImportRole::Namespace { .. } | ImportRole::Host { .. },
                    UseContext::MemberCall
                )
        );
        let profile_enabled = match role {
            ImportRole::Named { .. } => profile.named_rss_direct_call,
            ImportRole::Namespace { .. } => {
                profile.namespace_rss && profile.member_calls_on_import_namespace
            }
            ImportRole::Host { .. } => {
                profile.host_namespace && profile.member_calls_on_import_namespace
            }
        };
        let as_value = use_site.context == UseContext::Value && profile.import_binding_as_value;
        if !(as_value || (shape_supported && profile_enabled)) {
            let kind = ImportIssueKind::ImportUse(use_site.context);
            failures.push((
                use_site.span.start,
                2,
                use_site.span,
                kind.clone(),
                issue_message(&kind),
            ));
        }
    }
    if let Some((_, _, span, kind, message)) = failures
        .into_iter()
        .min_by_key(|(offset, priority, _, _, _)| (*offset, *priority))
    {
        return Err(AnalysisError::new(
            Phase::Admission,
            span,
            &unit.physical,
            Some(kind),
            message,
        ));
    }
    let projected = project_candidates(&unit.candidates);
    let statements_to_skip = unit
        .candidates
        .iter()
        .map(|candidate| candidate.decl.stmt_index)
        .collect();
    Ok(AdmittedUnit {
        unit,
        projected,
        statements_to_skip,
    })
}

/// Production admission: the only entry point both Core hooks use.
///
/// Analysis and admission are one atomic step over unchanged bytes with the
/// immutable production catalog and profile. A refusal carries no edges, no
/// skip set and no lowering input.
pub(crate) fn admit_production(source: &str) -> Result<AdmittedUnit<'_>, AnalysisError> {
    let unit = analyze_core(source, false, true).0?;
    admit(unit, PRODUCTION_PROFILE, PRODUCTION_HOST_CATALOG)
}

impl AnalyzedLuaUnit<'_> {
    fn build_retained(&mut self) {
        self.retained = self
            .chunk
            .body
            .stmts
            .iter()
            .enumerate()
            .map(|(index, stmt)| {
                let span = statement_span(stmt);
                RetainedStmt {
                    index: u32::try_from(index).unwrap_or(u32::MAX),
                    span,
                    physical_line: self.physical.line_of(span.start),
                }
            })
            .collect();
    }

    fn classify_prefix(&mut self) {
        let mut open = true;
        let mut aliases: Vec<String> = Vec::new();
        for (index, stmt) in self.chunk.body.stmts.iter().enumerate() {
            match stmt {
                Stmt::Empty { .. } => {}
                Stmt::Local {
                    span,
                    names,
                    values,
                } if open => {
                    match classify_local_decl(
                        index,
                        *span,
                        names,
                        values,
                        &self.name_uses,
                        &self.binding_spans,
                        &self.physical,
                    ) {
                        LocalClass::Import(candidate) => {
                            self.classified_requires[index] = Some(candidate.decl.call_span);
                            let alias = candidate.role.alias().to_string();
                            if aliases.contains(&alias) {
                                self.issues.push(ImportIssue {
                                    kind: ImportIssueKind::DuplicateAlias,
                                    span: candidate.decl.name_span,
                                    stmt_index: candidate.decl.stmt_index,
                                });
                                open = false;
                            } else {
                                aliases.push(alias);
                                self.import_by_binding[candidate.decl.binding] =
                                    Some(candidate.role.clone());
                                self.candidates.push(candidate);
                            }
                        }
                        LocalClass::Unsupported { issue, call_span } => {
                            self.classified_requires[index] = Some(call_span);
                            self.issues.push(issue);
                            open = false;
                        }
                        LocalClass::Ordinary => open = false,
                    }
                }
                Stmt::Local { values, .. } => {
                    if let Some(require) = single_local_require(values, &self.name_uses) {
                        self.classified_requires[index] = Some(require.call_span);
                        self.issues.push(ImportIssue {
                            kind: ImportIssueKind::OutsidePrefix,
                            span: require.call_span,
                            stmt_index: u32::try_from(index).unwrap_or(u32::MAX),
                        });
                    }
                }
                _ => open = false,
            }
        }
    }
}

enum LocalClass {
    Import(ImportCandidate),
    Unsupported { issue: ImportIssue, call_span: Span },
    Ordinary,
}

struct RequireCall<'e> {
    require_span: Span,
    call_span: Span,
    literal: Option<(Span, &'e [u8])>,
    shape: RequireShape<'e>,
}

enum RequireShape<'e> {
    Namespace,
    Named(&'e Name),
    Other,
}

fn single_local_require<'e>(
    values: &'e ExprList,
    name_uses: &[(Span, Option<usize>, u32)],
) -> Option<RequireCall<'e>> {
    let [value] = values.exprs.as_slice() else {
        return None;
    };
    global_require_call(value, name_uses)
}

fn global_require_call<'e>(
    expr: &'e Expr,
    name_uses: &[(Span, Option<usize>, u32)],
) -> Option<RequireCall<'e>> {
    let Expr::SuffixChain { base, steps, .. } = expr else {
        return None;
    };
    let Expr::Name { name, span } = base.as_ref() else {
        return None;
    };
    if !name.is("require")
        || lookup_name_use(name_uses, *span).map(|(binding, _)| binding) != Some(None)
    {
        return None;
    }
    let Some(Suffix::Call {
        span: call_span,
        args,
        ..
    }) = steps.first()
    else {
        return None;
    };
    let literal = match args {
        Args::List(list) => match list.exprs.as_slice() {
            [Expr::String { span, bytes }] => Some((*span, bytes.as_slice())),
            _ => None,
        },
        Args::String { .. } | Args::Table { .. } => None,
    };
    let shape = match steps.as_slice() {
        [Suffix::Call { nav: false, .. }] => RequireShape::Namespace,
        [
            Suffix::Call { nav: false, .. },
            Suffix::Field {
                name, nav: false, ..
            },
        ] => RequireShape::Named(name),
        _ => RequireShape::Other,
    };
    Some(RequireCall {
        require_span: *span,
        call_span: *call_span,
        literal,
        shape,
    })
}

fn classify_local_decl(
    stmt_index: usize,
    stmt_span: Span,
    names: &[LocalName],
    values: &ExprList,
    name_uses: &[(Span, Option<usize>, u32)],
    binding_spans: &[(Span, usize)],
    physical: &PhysicalMap,
) -> LocalClass {
    let [value] = values.exprs.as_slice() else {
        return LocalClass::Ordinary;
    };
    let Some(require) = global_require_call(value, name_uses) else {
        return LocalClass::Ordinary;
    };
    let stmt_index = u32::try_from(stmt_index).unwrap_or(u32::MAX);
    let call_span = require.call_span;
    let unsupported = |kind, span| LocalClass::Unsupported {
        issue: ImportIssue {
            kind,
            span,
            stmt_index,
        },
        call_span,
    };
    let [local] = names else {
        return unsupported(ImportIssueKind::UnsupportedShape, require.call_span);
    };
    if local.const_binding {
        return unsupported(ImportIssueKind::UnsupportedShape, require.call_span);
    }
    let Some(alias) = ascii_ident(&local.name.bytes) else {
        return unsupported(ImportIssueKind::NonAsciiAlias, local.name.span);
    };
    if matches!(alias, "require" | "_ENV" | "_G") {
        return unsupported(ImportIssueKind::ReservedAlias, local.name.span);
    }
    let Some((spec_span, spec_bytes)) = require.literal else {
        return unsupported(ImportIssueKind::UnsupportedShape, require.call_span);
    };
    let Some(spec) = classify_spec(spec_bytes) else {
        return unsupported(ImportIssueKind::UnsupportedSpec, spec_span);
    };
    if spec.text() == "lua_internal" {
        return unsupported(ImportIssueKind::ReservedSpec, spec_span);
    }
    let (role, member_span) = match require.shape {
        RequireShape::Namespace => {
            let role = match spec {
                StaticSpec::HostNamespace { .. } => ImportRole::Host {
                    alias: alias.to_string(),
                    spec: spec.clone(),
                },
                StaticSpec::RssFile { .. } => ImportRole::Namespace {
                    alias: alias.to_string(),
                    spec: spec.clone(),
                },
            };
            (role, None)
        }
        RequireShape::Named(member) => {
            let Some(imported) = ascii_ident(&member.bytes) else {
                return unsupported(ImportIssueKind::NonAsciiMember, member.span);
            };
            if matches!(spec, StaticSpec::HostNamespace { .. }) {
                return unsupported(ImportIssueKind::NamedHost, member.span);
            }
            (
                ImportRole::Named {
                    alias: alias.to_string(),
                    imported: imported.to_string(),
                    spec: spec.clone(),
                },
                Some(member.span),
            )
        }
        RequireShape::Other => {
            return unsupported(ImportIssueKind::UnsupportedShape, require.call_span);
        }
    };
    let Some(binding) = lookup_span(binding_spans, local.name.span) else {
        return unsupported(ImportIssueKind::UnresolvedBinding, local.name.span);
    };
    let decl = ImportDecl {
        stmt_index,
        stmt_span,
        binding,
        name_span: local.name.span,
        require_span: require.require_span,
        call_span: require.call_span,
        spec_span,
        spec,
        member_span,
        physical_line: physical.line_of(stmt_span.start),
    };
    LocalClass::Import(ImportCandidate { decl, role })
}

fn classify_spec(bytes: &[u8]) -> Option<StaticSpec> {
    let text = std::str::from_utf8(bytes).ok()?;
    if text.is_empty() || text.contains(['\r', '\n', '\0', '\\']) {
        return None;
    }
    if text.ends_with(".rss") {
        return Some(StaticSpec::RssFile {
            text: text.to_string(),
            extensionless: false,
        });
    }
    if (text.starts_with("./") || text.starts_with("../")) && !text.ends_with('/') {
        let last = text.rsplit('/').next().unwrap_or("");
        if !last.is_empty() && !last.contains('.') {
            return Some(StaticSpec::RssFile {
                text: text.to_string(),
                extensionless: true,
            });
        }
    }
    if is_ascii_lua_ident(text.as_bytes()) {
        return Some(StaticSpec::HostNamespace {
            text: text.to_string(),
        });
    }
    None
}

fn ascii_ident(bytes: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(bytes).ok()?;
    is_ascii_lua_ident(bytes).then_some(text)
}

fn is_ascii_lua_ident(bytes: &[u8]) -> bool {
    let Some((first, rest)) = bytes.split_first() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || *first == b'_') {
        return false;
    }
    rest.iter()
        .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
}

fn profile_refusal(role: &ImportRole, profile: LowererProfile) -> Option<ImportIssueKind> {
    let enabled = match role {
        ImportRole::Namespace { .. } => profile.namespace_rss,
        ImportRole::Named { .. } => profile.named_rss_direct_call,
        ImportRole::Host { .. } => profile.host_namespace,
    };
    (!enabled).then_some(ImportIssueKind::ProfileDisabled)
}

fn issue_message(kind: &ImportIssueKind) -> String {
    match kind {
        ImportIssueKind::OutsidePrefix => "import declaration is outside the prefix".to_string(),
        ImportIssueKind::UnsupportedShape => "unsupported import declaration shape".to_string(),
        ImportIssueKind::UnsupportedSpec => "unsupported static import spec".to_string(),
        ImportIssueKind::NamedHost => "named host import is unsupported".to_string(),
        ImportIssueKind::ReservedSpec => "reserved import spec".to_string(),
        ImportIssueKind::DuplicateAlias => "duplicate import alias".to_string(),
        ImportIssueKind::ReservedAlias => "reserved import alias".to_string(),
        ImportIssueKind::NonAsciiAlias => "import alias must be ASCII".to_string(),
        ImportIssueKind::NonAsciiMember => "import member must be ASCII".to_string(),
        ImportIssueKind::GlobalRequireCall => "global require call is not an import".to_string(),
        ImportIssueKind::UnknownHost => "unknown host namespace".to_string(),
        ImportIssueKind::ProfileDisabled => "import kind is disabled by the profile".to_string(),
        ImportIssueKind::ImportUse(context) => format!("unsupported import use: {context:?}"),
        ImportIssueKind::Capture => "import binding is captured by a function".to_string(),
        ImportIssueKind::UnresolvedBinding => {
            "import declaration has no resolver binding".to_string()
        }
    }
}

impl AnalyzedLuaUnit<'_> {
    fn collect_structural_evidence(
        &mut self,
        record: bool,
    ) -> (Result<(), AnalysisError>, Option<TraversalEvidence>) {
        let mut walk = StructuralWalk {
            name_uses: &self.name_uses,
            import_by_binding: &self.import_by_binding,
            requires: Vec::new(),
            uses: Vec::new(),
            suppressed_require: None,
            attempts: 0,
            inspected: 0,
            refused: 0,
            charged_spans: Vec::new(),
            callee_spans: Vec::new(),
            record,
        };
        let outcome = walk.walk_unit(&self.chunk, &self.classified_requires);
        let requires = std::mem::take(&mut walk.requires);
        let uses = std::mem::take(&mut walk.uses);
        let evidence = walk.evidence();
        if let Err(overflow) = outcome {
            return (
                Err(AnalysisError::new(
                    Phase::TraversalLimit,
                    overflow.span,
                    &self.physical,
                    None,
                    "structural traversal cap exceeded",
                )),
                evidence,
            );
        }
        self.issues
            .extend(requires.into_iter().map(|(span, stmt_index)| ImportIssue {
                kind: ImportIssueKind::GlobalRequireCall,
                span,
                stmt_index,
            }));
        self.uses = uses;
        (Ok(()), evidence)
    }
}

/// The one structural walk. Import uses are resolved by the binding recorded
/// for the exact name span; spelling is never the key. Every AST node and
/// every flat-loop item charges the same bounded budget, so wide suffixes,
/// arguments, targets, names, arms and fields cannot hide behind a shallow
/// recursive entry charge. Every charge is fallible: the first refusal ends
/// the whole walk, so no node is inspected, resolved, classified or recorded
/// after it.
struct StructuralWalk<'a> {
    name_uses: &'a [(Span, Option<usize>, u32)],
    import_by_binding: &'a [Option<ImportRole>],
    requires: Vec<(Span, u32)>,
    uses: Vec<UseSite>,
    /// Exact call to suppress because import classification already reported
    /// it. Every other expression in the same statement is still visited.
    suppressed_require: Option<Span>,
    attempts: u32,
    inspected: u32,
    refused: u32,
    charged_spans: Vec<Span>,
    callee_spans: Vec<Span>,
    record: bool,
}

/// One refused charge. Carries the exact span the diagnostic reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WalkOverflow {
    span: Span,
}

/// Charged classification of a suffix-chain base.
enum ChainBase {
    /// Already walked and charged; it contributes no import or require use.
    Plain,
    /// An import binding charged on the way to the base name.
    Import {
        span: Span,
        binding: usize,
        function_id: u32,
        /// True only when the base was the direct `Name`, false through
        /// parentheses. Parenthesized import uses keep the old value context.
        direct: bool,
    },
    /// A global `require` name charged on the way to the base name.
    GlobalRequire,
}

impl StructuralWalk<'_> {
    fn walk_unit(
        &mut self,
        chunk: &Chunk,
        classified_requires: &[Option<Span>],
    ) -> Result<(), WalkOverflow> {
        self.charge(chunk.span)?;
        self.charge(chunk.body.span)?;
        for (index, stmt) in chunk.body.stmts.iter().enumerate() {
            self.suppressed_require = classified_requires[index];
            let stmt_index = u32::try_from(index).unwrap_or(u32::MAX);
            self.walk_stmt(stmt, stmt_index)?;
        }
        Ok(())
    }

    fn charge(&mut self, span: Span) -> Result<(), WalkOverflow> {
        debug_assert_eq!(
            self.refused, 0,
            "the structural walk must stop at its first refused charge"
        );
        self.attempts = self.attempts.saturating_add(1);
        if self.inspected >= MAX_TRAVERSAL {
            self.refused = self.refused.saturating_add(1);
            return Err(WalkOverflow { span });
        }
        self.inspected = self.inspected.saturating_add(1);
        if self.record {
            self.charged_spans.push(span);
        }
        Ok(())
    }

    fn evidence(&self) -> Option<TraversalEvidence> {
        self.record.then(|| TraversalEvidence {
            stats: TraversalStats {
                attempts: self.attempts,
                inspected: self.inspected,
                refused: self.refused,
            },
            charged_spans: self.charged_spans.clone(),
            callee_spans: self.callee_spans.clone(),
        })
    }

    fn import_use(&self, span: Span) -> Option<(usize, u32)> {
        let (binding, function_id) = lookup_name_use(self.name_uses, span)?;
        let binding = binding?;
        self.import_by_binding.get(binding)?.as_ref()?;
        Some((binding, function_id))
    }

    fn is_global_name(&self, span: Span) -> bool {
        lookup_name_use(self.name_uses, span).map(|(binding, _)| binding) == Some(None)
    }

    fn record_name(&mut self, stmt_index: u32, span: Span, context: UseContext) {
        if let Some((binding, function_id)) = self.import_use(span) {
            self.record_use(stmt_index, span, binding, function_id, context);
        }
    }

    fn record_use(
        &mut self,
        stmt_index: u32,
        span: Span,
        binding: usize,
        function_id: u32,
        context: UseContext,
    ) {
        self.uses.push(UseSite {
            stmt_index,
            span,
            binding,
            function_id,
            context,
        });
    }

    fn walk_stmt(&mut self, stmt: &Stmt, stmt_index: u32) -> Result<(), WalkOverflow> {
        self.charge(statement_span(stmt))?;
        match stmt {
            Stmt::Empty { .. } | Stmt::Break { .. } | Stmt::Continue { .. } => {}
            Stmt::Label { name, .. } | Stmt::Goto { name, .. } => {
                self.charge(name.span)?;
            }
            Stmt::Do { body, .. } => self.walk_block(body, stmt_index)?,
            Stmt::While { cond, body, .. } => {
                self.walk_expr(cond, stmt_index, UseContext::Value)?;
                self.walk_block(body, stmt_index)?;
            }
            Stmt::Repeat { body, until, .. } => {
                self.walk_block(body, stmt_index)?;
                self.walk_expr(until, stmt_index, UseContext::Value)?;
            }
            Stmt::If {
                arms, else_body, ..
            } => {
                for arm in arms {
                    self.charge(arm.cond.span())?;
                    self.walk_expr(&arm.cond, stmt_index, UseContext::Value)?;
                    self.walk_block(&arm.body, stmt_index)?;
                }
                if let Some(body) = else_body {
                    self.walk_block(body, stmt_index)?;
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
                self.charge(name.span)?;
                self.walk_expr(start, stmt_index, UseContext::Value)?;
                self.walk_expr(limit, stmt_index, UseContext::Value)?;
                if let Some(step) = step {
                    self.walk_expr(step, stmt_index, UseContext::Value)?;
                }
                self.walk_block(body, stmt_index)?;
            }
            Stmt::GenericFor {
                names, iters, body, ..
            } => {
                for name in names {
                    self.charge(name.span)?;
                }
                self.walk_expr_list(iters, stmt_index)?;
                self.walk_block(body, stmt_index)?;
            }
            Stmt::Local { names, values, .. } => {
                for local in names {
                    self.charge(local.name.span)?;
                }
                self.walk_expr_list(values, stmt_index)?;
            }
            Stmt::LocalFunction { name, func, .. } => {
                self.charge(name.span)?;
                self.walk_func_body(func, stmt_index)?;
            }
            Stmt::Function { name, body, .. } => {
                self.charge(name.span)?;
                for segment in &name.segments {
                    self.charge(segment.span)?;
                }
                if let Some(method) = &name.method {
                    self.charge(method.span)?;
                }
                if let Some(base) = name.segments.first() {
                    self.record_name(stmt_index, base.span, UseContext::FunctionTarget);
                }
                self.walk_func_body(body, stmt_index)?;
            }
            Stmt::Assign {
                targets, values, ..
            } => {
                self.walk_expr_list(values, stmt_index)?;
                for target in targets {
                    self.walk_target(target, stmt_index)?;
                }
            }
            Stmt::CompoundAssign { target, value, .. } => {
                self.walk_target(target, stmt_index)?;
                self.walk_expr(value, stmt_index, UseContext::Value)?;
            }
            Stmt::Call { call, .. } => self.walk_expr(call, stmt_index, UseContext::Value)?,
            Stmt::Return { values, .. } => self.walk_expr_list(values, stmt_index)?,
        }
        Ok(())
    }

    fn walk_block(&mut self, block: &Block, stmt_index: u32) -> Result<(), WalkOverflow> {
        self.charge(block.span)?;
        for stmt in &block.stmts {
            self.walk_stmt(stmt, stmt_index)?;
        }
        Ok(())
    }

    fn walk_func_body(&mut self, body: &FuncBody, stmt_index: u32) -> Result<(), WalkOverflow> {
        self.charge(body.span)?;
        for param in &body.params {
            self.charge(param.span)?;
        }
        self.walk_block(&body.body, stmt_index)
    }

    fn walk_expr_list(&mut self, list: &ExprList, stmt_index: u32) -> Result<(), WalkOverflow> {
        self.charge(list.span)?;
        for expr in &list.exprs {
            self.walk_expr(expr, stmt_index, UseContext::Value)?;
        }
        Ok(())
    }

    fn walk_args(&mut self, args: &Args, stmt_index: u32) -> Result<(), WalkOverflow> {
        self.charge(args_span(args))?;
        match args {
            Args::List(list) => self.walk_expr_list(list, stmt_index),
            Args::String { .. } => Ok(()),
            Args::Table { fields, .. } => self.walk_fields(fields, stmt_index),
        }
    }

    fn walk_fields(&mut self, fields: &[Field], stmt_index: u32) -> Result<(), WalkOverflow> {
        for field in fields {
            self.charge(field_span(field))?;
            match field {
                Field::Index { key, value, .. } => {
                    self.walk_expr(key, stmt_index, UseContext::Value)?;
                    self.walk_expr(value, stmt_index, UseContext::Value)?;
                }
                Field::Name { name, value, .. } => {
                    self.charge(name.span)?;
                    self.walk_expr(value, stmt_index, UseContext::Value)?;
                }
                Field::Item { value, .. } => {
                    self.walk_expr(value, stmt_index, UseContext::Value)?;
                }
            }
        }
        Ok(())
    }

    fn walk_target(&mut self, target: &AssignTarget, stmt_index: u32) -> Result<(), WalkOverflow> {
        self.charge(target.span())?;
        match target {
            AssignTarget::Name(name) => {
                self.charge(name.span)?;
                self.record_name(stmt_index, name.span, UseContext::AssignTarget);
            }
            AssignTarget::Field { table, name, .. } => {
                self.charge(name.span)?;
                self.walk_expr(table, stmt_index, UseContext::Receiver)?;
            }
            AssignTarget::Index { table, key, .. } => {
                self.walk_expr(table, stmt_index, UseContext::Receiver)?;
                self.walk_expr(key, stmt_index, UseContext::Value)?;
            }
        }
        Ok(())
    }

    fn walk_expr(
        &mut self,
        expr: &Expr,
        stmt_index: u32,
        context: UseContext,
    ) -> Result<(), WalkOverflow> {
        self.charge(expr.span())?;
        match expr {
            Expr::Nil { .. }
            | Expr::Bool { .. }
            | Expr::Number { .. }
            | Expr::String { .. }
            | Expr::Vararg { .. } => {}
            Expr::Name { span, .. } => self.record_name(stmt_index, *span, context),
            Expr::Paren { inner, .. } => self.walk_expr(inner, stmt_index, context)?,
            Expr::Unary { expr, .. } => {
                self.walk_expr(expr, stmt_index, UseContext::Value)?;
            }
            Expr::Binary { left, right, .. } => {
                self.walk_expr(left, stmt_index, UseContext::Value)?;
                self.walk_expr(right, stmt_index, UseContext::Value)?;
            }
            Expr::BinaryChain { base, steps, .. } => {
                self.walk_expr(base, stmt_index, UseContext::Value)?;
                for step in steps {
                    self.charge(step.expr.span())?;
                    self.walk_expr(&step.expr, stmt_index, UseContext::Value)?;
                }
            }
            Expr::Ternary {
                cond,
                then_expr,
                else_expr,
                ..
            } => {
                self.walk_expr(cond, stmt_index, UseContext::Value)?;
                self.walk_expr(then_expr, stmt_index, UseContext::Value)?;
                self.walk_expr(else_expr, stmt_index, UseContext::Value)?;
            }
            Expr::SuffixChain { base, steps, .. } => {
                self.walk_suffix_chain(base, steps, stmt_index)?;
            }
            Expr::Function { body, .. } => self.walk_func_body(body, stmt_index)?,
            Expr::ShortFunction { params, body, .. } => {
                for param in params {
                    self.charge(param.span)?;
                }
                match body.as_ref() {
                    ShortBody::Expr(expr) => {
                        self.walk_expr(expr, stmt_index, UseContext::Value)?;
                    }
                    ShortBody::Block(block) => self.walk_block(block, stmt_index)?,
                }
            }
            Expr::Table { fields, .. } => self.walk_fields(fields, stmt_index)?,
        }
        Ok(())
    }

    /// Walk a suffix chain. The base is classified by the same charged
    /// descent that pays for every parenthesis and the terminal name, so no
    /// callee node is inspected before its charge. Suffix step spans are all
    /// charged before their shapes are used to classify the base context or
    /// the first call.
    fn walk_suffix_chain(
        &mut self,
        base: &Expr,
        steps: &[Suffix],
        stmt_index: u32,
    ) -> Result<(), WalkOverflow> {
        let base = self.walk_chain_base(base, stmt_index, true)?;
        for step in steps {
            self.charge(step.span())?;
        }
        match base {
            ChainBase::Import {
                span,
                binding,
                function_id,
                direct,
            } => {
                let context = if direct {
                    chain_context(steps)
                } else {
                    UseContext::Value
                };
                self.record_use(stmt_index, span, binding, function_id, context);
            }
            ChainBase::GlobalRequire => {
                if let Some(Suffix::Call { span, .. }) = steps.first()
                    && Some(*span) != self.suppressed_require
                {
                    self.requires.push((*span, stmt_index));
                }
            }
            ChainBase::Plain => {}
        }
        for step in steps {
            self.walk_suffix_step(step, stmt_index)?;
        }
        Ok(())
    }

    fn walk_chain_base(
        &mut self,
        expr: &Expr,
        stmt_index: u32,
        direct: bool,
    ) -> Result<ChainBase, WalkOverflow> {
        match expr {
            Expr::Paren { span, inner } => {
                self.charge(*span)?;
                if self.record {
                    self.callee_spans.push(*span);
                }
                self.walk_chain_base(inner, stmt_index, false)
            }
            Expr::Name { name, span } => {
                self.charge(*span)?;
                if self.record {
                    self.callee_spans.push(*span);
                }
                if let Some((binding, function_id)) = self.import_use(*span) {
                    Ok(ChainBase::Import {
                        span: *span,
                        binding,
                        function_id,
                        direct,
                    })
                } else if name.is("require") && self.is_global_name(*span) {
                    Ok(ChainBase::GlobalRequire)
                } else {
                    Ok(ChainBase::Plain)
                }
            }
            _ => {
                self.walk_expr(expr, stmt_index, UseContext::Value)?;
                Ok(ChainBase::Plain)
            }
        }
    }

    fn walk_suffix_step(&mut self, step: &Suffix, stmt_index: u32) -> Result<(), WalkOverflow> {
        match step {
            Suffix::Field { name, .. } => {
                self.charge(name.span)?;
            }
            Suffix::Index { key, .. } => {
                self.walk_expr(key, stmt_index, UseContext::Value)?;
            }
            Suffix::Call { args, .. } => self.walk_args(args, stmt_index)?,
            Suffix::Method { method, args, .. } => {
                self.charge(method.span)?;
                self.walk_args(args, stmt_index)?;
            }
        }
        Ok(())
    }
}

fn args_span(args: &Args) -> Span {
    match args {
        Args::List(list) => list.span,
        Args::String { span, .. } | Args::Table { span, .. } => *span,
    }
}

fn field_span(field: &Field) -> Span {
    match field {
        Field::Index { span, .. } | Field::Name { span, .. } | Field::Item { span, .. } => *span,
    }
}

fn chain_context(steps: &[Suffix]) -> UseContext {
    match steps {
        [Suffix::Call { nav: false, .. }] => UseContext::DirectCall,
        [
            Suffix::Field { nav: false, .. },
            Suffix::Call { nav: false, .. },
        ] => UseContext::MemberCall,
        [Suffix::Method { .. }, ..] => UseContext::MethodCall,
        [Suffix::Index { .. }, ..] => UseContext::IndexUse,
        [Suffix::Field { .. }, ..] => UseContext::IndexUse,
        _ => UseContext::Value,
    }
}

/// Exact statement span. Semicolons stay outside; comments stay trivia.
pub(crate) fn statement_span(stmt: &Stmt) -> Span {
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
