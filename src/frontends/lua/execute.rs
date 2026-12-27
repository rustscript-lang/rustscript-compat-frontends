//! Production expression and control lowering.
//!
//! One recursive walk over the resolved AST. Source text is never matched,
//! and a failure here is not retried through the sealed expression path.

use super::analysis::{self, AnalysisError, AnalyzedLuaUnit};
use super::ast::{self, AssignTarget, BinOp, Block, Chunk, Expr, Span, Stmt, UnOp};
use super::resolve::{self, Resolution};
use super::runtime::host_owner::{
    self, call_runtime, numeric_for_payload, stdlib_runtime, table_runtime, value_carrier,
};
use super::scalar::{self, ForIndex, NumberPlan};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use vm::compiler::{HostCallResolver, ResolvedHostCall};
use vm::{
    AssignmentKind, Expr as CoreExpr, FrontendIr, HostApiCatalog, LocalIrBuilder, LocalSlot,
    ParseError, Stmt as CoreStmt, TypeSchema,
};

thread_local! {
    static PENDING_ENTRY_PATH: RefCell<Option<(u64, PathBuf)>> = const { RefCell::new(None) };
}

fn source_fingerprint(source: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    source.hash(&mut hasher);
    hasher.finish()
}

/// Shared static check for imports and lowering. A parse or resolver failure
/// is returned as-is and is not retried through another planner.
pub(super) fn admit(source: &str) -> Result<(), ParseError> {
    let unit = analysis::analyze(source).map_err(analysis_error)?;
    admit_unit(source, &unit)
}

pub(super) fn admit_at_path(source: &str, path: &Path) -> Result<(), ParseError> {
    admit(source)?;
    let fp = source_fingerprint(source);
    PENDING_ENTRY_PATH.with(|cell| {
        *cell.borrow_mut() = Some((fp, path.to_path_buf()));
    });
    Ok(())
}

fn take_pending_entry_path(source: &str) -> Option<PathBuf> {
    let fp = source_fingerprint(source);
    PENDING_ENTRY_PATH.with(|cell| {
        let mut slot = cell.borrow_mut();
        match slot.as_ref() {
            Some((stored_fp, _)) if *stored_fp == fp => slot.take().map(|(_, path)| path),
            _ => None,
        }
    })
}

/// True when an unshadowed standard-global entry is reachable from this chunk.
///
/// `require` and `package` are reachable directly by name, but a chunk can also
/// reach the same function objects through the standard global table (`_G`,
/// `_ENV`) with a dynamic key that no static scan can see. Referencing either
/// environment object therefore selects the same module catalog, so
/// `_G.require("name")` observes the ordinary `require` and `package`.
fn chunk_reaches_standard_globals(source: &str, resolution: &Resolution) -> bool {
    resolution.uses.iter().any(|u| {
        u.binding.is_none()
            && matches!(
                source
                    .as_bytes()
                    .get(u.span.start as usize..u.span.end as usize),
                Some(b"require" | b"package" | b"_G" | b"_ENV")
            )
    })
}

#[path = "module_scan.rs"]
mod module_scan;
use module_scan::{
    ModuleFileState, ModuleScan, ScanExclusion, encode_scan_exclusions, scan_lua_modules,
};

/// Combined lowering locals the whole entry program may spend on module
/// catalogs. Core colors every lowering local; keeping the program under this
/// budget keeps a directory of modules inside the existing 256-slot frame
/// limit instead of aborting the entry compile.
const MODULE_LOCAL_BUDGET: usize = 176;

/// One scanned module after parse/admission classification.
///
/// A catalog entry either carries a lowered-later analyzed unit or a deferred
/// load failure. Failed entries never abort entry compilation; they only
/// produce a guest error when their name is actually requested.
struct PreparedModule<'a> {
    rel: &'a str,
    source: &'a str,
    unit: Option<AnalyzedLuaUnit<'a>>,
    failure: Option<String>,
}

fn prepare_modules<'a>(scan: &'a ModuleScan) -> Vec<PreparedModule<'a>> {
    let mut prepared = Vec::with_capacity(scan.files.len());
    for file in &scan.files {
        match &file.state {
            ModuleFileState::Rejected(detail) => prepared.push(PreparedModule {
                rel: &file.rel,
                source: "",
                unit: None,
                failure: Some(detail.clone()),
            }),
            ModuleFileState::Text(text) => match analysis::analyze(text) {
                Ok(unit) => match admit_unit(text, &unit) {
                    Ok(()) => prepared.push(PreparedModule {
                        rel: &file.rel,
                        source: text,
                        unit: Some(unit),
                        failure: None,
                    }),
                    Err(error) => prepared.push(PreparedModule {
                        rel: &file.rel,
                        source: text,
                        unit: None,
                        failure: Some(format!("line {}: {}", error.line, error.message)),
                    }),
                },
                Err(error) => prepared.push(PreparedModule {
                    rel: &file.rel,
                    source: text,
                    unit: None,
                    failure: Some(format!("line {}: {}", error.physical_line, error.message)),
                }),
            },
        }
    }
    prepared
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
    let entry_path = take_pending_entry_path(source);
    let unit = analysis::analyze(source).map_err(analysis_error)?;
    admit_unit(source, &unit)?;
    let scan = match entry_path {
        Some(entry) if chunk_reaches_standard_globals(source, unit.resolution()) => entry
            .parent()
            .map(|root| scan_lua_modules(root, &entry))
            .unwrap_or_default(),
        _ => ModuleScan::default(),
    };
    let prepared = prepare_modules(&scan);
    let catalog =
        host_owner::value_catalog().map_err(|error| ParseError::at_line(1, error.to_string()))?;
    let table_catalog =
        host_owner::table_catalog().map_err(|error| ParseError::at_line(1, error.to_string()))?;
    let call_catalog =
        host_owner::call_catalog().map_err(|error| ParseError::at_line(1, error.to_string()))?;
    let mut lower = Lowerer::new(
        source,
        unit.resolution(),
        catalog,
        table_catalog,
        call_catalog,
    )?;
    lower.finish(unit.chunk(), &prepared, &scan.exclusions)
}

struct Lowerer<'a> {
    source: &'a str,
    resolution: &'a Resolution,
    numbers: Arc<NumberPlan>,
    builder: LocalIrBuilder,
    catalog: Arc<HostApiCatalog>,
    table_catalog: Arc<HostApiCatalog>,
    call_catalog: Arc<HostApiCatalog>,
    preamble: Vec<CoreStmt>,
    frame_lets: Option<Vec<CoreStmt>>,
    bindings: Vec<Option<Place>>,
    transfer: LocalSlot,
    exited: LocalSlot,
    discard: LocalSlot,
    loops: Vec<LoopFrame>,
    dispatch_labels: Vec<Vec<usize>>,
    live: BTreeSet<LocalSlot>,
    temp_seq: u32,
    scratch: FrameScratch,
    open_owned: Vec<OwnedTransport>,
    emitted_host: Vec<&'static str>,
    function_id: u32,
    cell_map: Vec<(Span, Vec<usize>)>,
    func_span: Span,
    outcome: LocalSlot,
    arg_pack: Option<LocalSlot>,
    param_count: u32,
    env_slot: Option<LocalSlot>,
    chunk_env: Option<LocalSlot>,
    dispatch_env: Option<LocalSlot>,
    call_dispatch: Option<u16>,
    stdlib_dispatch_code: Option<u16>,
    globals: Option<LocalSlot>,
    code_seq: u32,
    codes: Vec<ScriptCode>,
    resolved_calls: Vec<(&'static str, Vec<TypeSchema>, ResolvedHostCall)>,
    allocated_names: BTreeSet<String>,
    local_total: usize,
    get_helper: Option<u16>,
    set_helper: Option<u16>,
    #[cfg(test)]
    last_catalog_pre_local_total: usize,
    #[cfg(test)]
    last_catalog_peak_checked_local_total: usize,
    #[cfg(test)]
    last_catalog_post_local_total: usize,
    #[cfg(test)]
    last_catalog_over_budget: bool,
    #[cfg(test)]
    last_catalog_retained_modules: Vec<String>,
    #[cfg(test)]
    last_catalog_deferred_failures: Vec<(String, String)>,
}

#[derive(Clone, Copy)]
struct Place {
    slot: LocalSlot,
}

#[derive(Clone, Copy)]
struct FloatSlot(LocalSlot);

const LOOP_NORMAL: i64 = 0;
const LOOP_BREAK: i64 = 1;
const LOOP_CONTINUE: i64 = 2;

#[derive(Clone)]
struct LoopFrame {
    break_flag: LocalSlot,
}

/// Frame bookkeeping a module body can perturb while it is lowered inside the
/// entry frame. A failed module lowering restores this checkpoint so the rest
/// of the entry still lowers normally.
struct ModuleFrameCheckpoint {
    preamble_len: usize,
    codes_len: usize,
    frame_lets: Option<Vec<CoreStmt>>,
    transfer: LocalSlot,
    exited: LocalSlot,
    discard: LocalSlot,
    loops: Vec<LoopFrame>,
    dispatch_labels: Vec<Vec<usize>>,
    live: BTreeSet<LocalSlot>,
    scratch: FrameScratch,
    open_owned: Vec<OwnedTransport>,
    function_id: u32,
    outcome: LocalSlot,
    arg_pack: Option<LocalSlot>,
    param_count: u32,
    chunk_env: Option<LocalSlot>,
    dispatch_env: Option<LocalSlot>,
    call_dispatch: Option<u16>,
    stdlib_dispatch_code: Option<u16>,
    globals: Option<LocalSlot>,
}

/// Source/resolution scope of one lowering walk. Module bodies swap this to
/// their own unit and restore the entry scope afterwards.
struct ModuleScope<'a> {
    source: &'a str,
    resolution: &'a Resolution,
    numbers: Arc<NumberPlan>,
    bindings: Vec<Option<Place>>,
    cell_map: Vec<(Span, Vec<usize>)>,
    func_span: Span,
    env_slot: Option<LocalSlot>,
}

/// Slots reused inside one function frame. High water follows active nesting,
/// not source statement count. Lexical bindings never enter these lists.
/// Nested functions save and restore the whole scratch so their pools cannot
/// alias the caller.
#[derive(Clone, Default)]
struct FrameScratch {
    for_controls: u16,
    float_bindings: BTreeMap<usize, FloatSlot>,
    floats_free: Vec<FloatSlot>,
    floats_created: u16,
    values_free: Vec<Place>,
    values_out: BTreeSet<LocalSlot>,
    values_created: u16,
    lexical: BTreeSet<LocalSlot>,
    install_free: Vec<LocalSlot>,
    install_created: u16,
    completion_free: Vec<LocalSlot>,
    completion_live: BTreeSet<LocalSlot>,
    completion_created: u16,
    pack_free: Vec<LocalSlot>,
    pack_live: BTreeSet<LocalSlot>,
    pack_created: u16,
    env_free: Vec<LocalSlot>,
    env_live: BTreeSet<LocalSlot>,
    env_created: u16,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OwnedTransport {
    Pack(LocalSlot),
    Env(LocalSlot),
    Completion(LocalSlot),
}

/// Typed frame-local slot roles shared across mutually independent Core
/// script-function frames. Each role maps to one complete nominal schema so
/// `LocalIrBuilder::alloc_local_named` reuses the physical slot number across
/// distinct frames without aliasing distinct schemas or runtime activations.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameRoleSlot {
    CodeEnv,
    CodePack,
    CodeTransfer,
    CodeExited,
    CodeDiscard,
    CodeOutcome,
    CodeFrameEnv,
    ForCounter(u16),
    ForLimit(u16),
    ForStep(u16),
    ForAdmitted(u16),
    ForPositive(u16),
    FrameFloatBinding(u16),
    FrameFloatScratch(u16),
    FrameValue(u16),
    FrameInstall(u16),
    FramePack(u16),
    FrameEnv(u16),
    FrameCompletion(u16),
    FrameLoaded(u16),
    HelperLoaded,
}

impl FrameRoleSlot {
    fn slot_name(self) -> String {
        match self {
            Self::CodeEnv => "$lua_code_env".to_string(),
            Self::CodePack => "$lua_code_pack".to_string(),
            Self::CodeTransfer => "$lua_transfer".to_string(),
            Self::CodeExited => "$lua_exited".to_string(),
            Self::CodeDiscard => "$lua_discard".to_string(),
            Self::CodeOutcome => "$lua_outcome".to_string(),
            Self::CodeFrameEnv => "$lua_code_frame_env".to_string(),
            Self::ForCounter(depth) => format!("$lua_for_counter_{depth}"),
            Self::ForLimit(depth) => format!("$lua_for_limit_{depth}"),
            Self::ForStep(depth) => format!("$lua_for_step_{depth}"),
            Self::ForAdmitted(depth) => format!("$lua_for_admitted_{depth}"),
            Self::ForPositive(depth) => format!("$lua_for_positive_{depth}"),
            Self::FrameFloatBinding(index) => format!("$lua_float_binding_{index}"),
            Self::FrameFloatScratch(index) => format!("$lua_float_scratch_{index}"),
            Self::FrameValue(index) => format!("$lua_frame_value_{index}"),
            Self::FrameInstall(index) => format!("$lua_frame_install_{index}"),
            Self::FramePack(index) => format!("$lua_frame_pack_{index}"),
            Self::FrameEnv(index) => format!("$lua_frame_env_{index}"),
            Self::FrameCompletion(index) => format!("$lua_frame_completion_{index}"),
            Self::FrameLoaded(index) => format!("$lua_frame_loaded_{index}"),
            Self::HelperLoaded => "$lua_helper_loaded".to_string(),
        }
    }
}

/// How a failed guest comparison callback exits. Full frames must propagate
/// (abort the expression/loop); shared prototype bodies return the error
/// completion directly because the body ends there.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CompareErrorExit {
    Propagate,
    Outcome,
}

/// One capture-free script body. Core names its prototype from the declaration
/// schemas, not from the flat slot-colored local schema map.
struct ScriptCode {
    index: u16,
    params: Vec<LocalSlot>,
    stmts: Vec<CoreStmt>,
    body_expr: CoreExpr,
    line: u32,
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
        call_catalog: Arc<HostApiCatalog>,
    ) -> Result<Self, ParseError> {
        let mut builder = LocalIrBuilder::new();
        let transfer = builder
            .alloc_local_named("$lua_transfer")
            .map_err(|error| ParseError::at_line(1, error.message))?;
        let exited = builder
            .alloc_local_named("$lua_exited")
            .map_err(|error| ParseError::at_line(1, error.message))?;
        let discard = builder
            .alloc_local_named("$lua_discard")
            .map_err(|error| ParseError::at_line(1, error.message))?;
        let outcome = builder
            .alloc_local_named("$lua_outcome")
            .map_err(|error| ParseError::at_line(1, error.message))?;
        let mut lower = Self {
            source,
            resolution,
            numbers: Arc::default(),
            builder,
            catalog,
            table_catalog,
            call_catalog,
            preamble: Vec::new(),
            frame_lets: None,
            bindings: vec![None; resolution.bindings.len()],
            transfer,
            exited,
            discard,
            loops: Vec::new(),
            dispatch_labels: Vec::new(),
            live: BTreeSet::new(),
            temp_seq: 0,
            scratch: FrameScratch::default(),
            open_owned: Vec::new(),
            emitted_host: Vec::new(),
            function_id: 0,
            cell_map: Vec::new(),
            func_span: Span::new(0, 0),
            outcome,
            arg_pack: None,
            param_count: 0,
            env_slot: None,
            chunk_env: None,
            dispatch_env: None,
            call_dispatch: None,
            stdlib_dispatch_code: None,
            globals: None,
            code_seq: 0,
            codes: Vec::new(),
            resolved_calls: Vec::new(),
            allocated_names: BTreeSet::from([
                "$lua_transfer".to_string(),
                "$lua_exited".to_string(),
                "$lua_discard".to_string(),
                "$lua_outcome".to_string(),
            ]),
            // `new` allocates the four root transport slots directly.
            local_total: 4,
            get_helper: None,
            set_helper: None,
            #[cfg(test)]
            last_catalog_pre_local_total: 0,
            #[cfg(test)]
            last_catalog_peak_checked_local_total: 0,
            #[cfg(test)]
            last_catalog_post_local_total: 0,
            #[cfg(test)]
            last_catalog_over_budget: false,
            #[cfg(test)]
            last_catalog_retained_modules: Vec::new(),
            #[cfg(test)]
            last_catalog_deferred_failures: Vec::new(),
        };
        lower.preamble.push(let_int(transfer, 0));
        lower.preamble.push(let_int(exited, 0));
        lower.preamble.push(CoreStmt::Let {
            index: discard,
            declared_schema: Some(TypeSchema::Null),
            expr: CoreExpr::Null,
            line: 1,
        });
        let empty = lower.host_call(call_runtime::OK_EMPTY, Vec::new(), &[], 1)?;
        lower.preamble.push(CoreStmt::Let {
            index: outcome,
            declared_schema: Some(call_runtime::completion_type()),
            expr: empty,
            line: 1,
        });
        Ok(lower)
    }

    fn finish(
        &mut self,
        chunk: &Chunk,
        modules: &'a [PreparedModule<'a>],
        exclusions: &[ScanExclusion],
    ) -> Result<FrontendIr, ParseError> {
        self.func_span = chunk.span;
        self.numbers = Arc::new(NumberPlan::analyze(chunk, self.resolution));
        self.prepare_cells(chunk)?;
        self.install_builtins()?;
        let body = self.emit_sequence(&chunk.body)?;
        let globals = self.globals_place()?;
        let needs_require =
            self.emitted_host.contains(&"require") || self.emitted_host.contains(&"package");
        let tables = if needs_require {
            Some(self.build_require_tables(modules, exclusions)?)
        } else {
            None
        };
        let mut package_installed = false;
        let hosts = std::mem::take(&mut self.emitted_host);
        for host in hosts {
            if matches!(host, "require" | "package") {
                if !package_installed {
                    package_installed = true;
                    let (mods, failures) = tables.expect("require tables prepared");
                    self.define_package_and_require(&globals, &mods, &failures, 1)?;
                }
                continue;
            }
            self.define_builtin(host, &globals, 1)?;
        }
        if let Some((mods, failures)) = tables {
            for place in [failures, mods] {
                let rel = self.release(place, 1)?;
                self.preamble.extend(rel);
            }
        }
        let mut stmts = std::mem::take(&mut self.preamble);
        stmts.extend(body);
        if let Some(slot) = self.chunk_env {
            let close = self.host_call(
                call_runtime::ENV_CLOSE,
                vec![var(slot)],
                &[call_runtime::env_type()],
                1,
            )?;
            stmts.push(assign(self.discard, close, 1));
        }
        if let Some(slot) = self.dispatch_env {
            let close = self.host_call(
                call_runtime::ENV_CLOSE,
                vec![var(slot)],
                &[call_runtime::env_type()],
                1,
            )?;
            stmts.push(assign(self.discard, close, 1));
        }
        stmts.extend(self.close_remaining(1)?);
        stmts.push(CoreStmt::Expr {
            expr: var(self.outcome),
            line: 1,
        });
        let codes = std::mem::take(&mut self.codes);
        let builder = std::mem::take(&mut self.builder);
        let mut ir = builder.finish(stmts);
        self.attach_codes(&mut ir, codes)?;
        Ok(ir)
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
            let region_stmts: Vec<&Stmt> = flat[region.range.clone()]
                .iter()
                .copied()
                .filter(|stmt| !matches!(stmt, Stmt::Label { .. }))
                .collect();
            let mut seq = Vec::new();
            let count = region_stmts.len();
            for (stmt_idx, stmt) in region_stmts.into_iter().enumerate() {
                let line = self.line(stmt_span(stmt));
                let body = self.statement(stmt)?;
                if body.is_empty() {
                    continue;
                }
                seq.extend(body);
                if stmt_idx + 1 < count && stmt_can_exit_without_break(stmt) {
                    let check = if let Some(frame) = self.loops.last() {
                        self.leave_block_in_loop(frame.break_flag, line)
                    } else {
                        CoreStmt::IfElse {
                            condition: not(self.running()),
                            then_branch: vec![CoreStmt::Break { line }],
                            else_branch: Vec::new(),
                            line,
                        }
                    };
                    seq.push(check);
                }
            }
            let mut arm = if seq.is_empty() {
                Vec::new()
            } else {
                vec![once(seq, 1)]
            };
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
        let mut out = vec![
            assign(state, int(0), 1),
            CoreStmt::While {
                condition: and(not(eq(var(state), int(-1))), eq(var(self.exited), int(0))),
                body: loop_body,
                line: 1,
            },
        ];
        out.extend(self.close_ended(block.span.end, self.line(block.span))?);
        Ok(out)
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
        let exited = if let Some(frame) = self.loops.last() {
            or(
                not(eq(var(self.exited), int(0))),
                not(eq(var(frame.break_flag), int(LOOP_NORMAL))),
            )
        } else {
            not(eq(var(self.exited), int(0)))
        };
        vec![CoreStmt::IfElse {
            condition: exited,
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
        let mut seq = Vec::new();
        let count = block.stmts.len();
        for (idx, stmt) in block.stmts.iter().enumerate() {
            let line = self.line(stmt_span(stmt));
            let body = self.statement(stmt)?;
            if body.is_empty() {
                continue;
            }
            seq.extend(body);
            if idx + 1 < count && stmt_can_exit_without_break(stmt) {
                let check = if let Some(frame) = self.loops.last() {
                    self.leave_block_in_loop(frame.break_flag, line)
                } else {
                    CoreStmt::IfElse {
                        condition: not(self.running()),
                        then_branch: vec![CoreStmt::Break { line }],
                        else_branch: Vec::new(),
                        line,
                    }
                };
                seq.push(check);
            }
        }
        let mut out = if seq.is_empty() {
            Vec::new()
        } else {
            vec![once(seq, self.line(block.span))]
        };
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
            Stmt::If {
                arms, else_body, ..
            } => self.emit_if(arms, else_body.as_ref(), line),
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
            Stmt::GenericFor {
                names,
                iters,
                body,
                span,
            } => {
                let mut out = self.emit_generic_for(names, iters, body, self.line(*span))?;
                out.extend(self.close_within(span.end, self.line(*span))?);
                Ok(out)
            }
            Stmt::Local { names, values, .. } => self.emit_local(names, values, line),
            Stmt::Assign {
                targets,
                values,
                span,
            } => self.emit_assign(targets, values, *span),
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
            Stmt::LocalFunction {
                name, func, span, ..
            } => self.emit_local_function(name, func, *span),
            Stmt::Function { name, body, span } => self.emit_function(name, body, *span),
            Stmt::Call { call, span } => self.emit_call_stmt(call, *span),
        }
    }

    fn emit_while(
        &mut self,
        cond: &Expr,
        body: &Block,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let flag = self.fresh_int(LOOP_NORMAL)?;
        let cont = self.fresh_bool(false)?;
        let mut out = self.eval_condition(cond, cont, line)?;
        let mut loop_body = vec![assign(flag, int(LOOP_NORMAL), line)];
        let inner = self.with_loop(flag, |this| this.emit_sequence(body))?;
        loop_body.push(once(inner, line));
        loop_body.push(self.leave_loop(flag, line));
        loop_body.extend(self.eval_condition(cond, cont, line)?);
        out.push(CoreStmt::While {
            condition: and(var(cont), self.running()),
            body: loop_body,
            line,
        });
        Ok(out)
    }

    fn emit_repeat(
        &mut self,
        body: &Block,
        until: &Expr,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let flag = self.fresh_int(LOOP_NORMAL)?;
        let done = self.fresh_bool(false)?;
        let mut loop_body = vec![assign(flag, int(LOOP_NORMAL), line)];
        let inner = self.with_loop(flag, |this| this.emit_sequence(body))?;
        loop_body.push(once(inner, line));
        loop_body.push(self.leave_loop(flag, line));
        loop_body.extend(self.eval_condition(until, done, line)?);
        loop_body.extend(self.close_ended(until.span().end, line)?);
        loop_body.push(CoreStmt::IfElse {
            condition: var(done),
            then_branch: vec![CoreStmt::Break { line }],
            else_branch: Vec::new(),
            line,
        });
        Ok(vec![CoreStmt::While {
            condition: self.running(),
            body: loop_body,
            line,
        }])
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
        out.extend(self.release(start_place, line)?);
        out.extend(self.release(limit_place, line)?);
        out.extend(self.release(step_place, line)?);
        let binding = self
            .numbers
            .for_binding(name.span)
            .map_or_else(|| self.binding_of_decl(name.span), Ok)?;
        let controls = [counter, limit_n, step_n];
        if let Some(index) = self.numbers.for_index(binding) {
            let index = match index {
                ForIndex::Dead => None,
                ForIndex::Float => Some(self.new_float_binding(binding)?),
            };
            self.emit_float_for(&mut out, controls, index, step.is_none(), body, line)?;
        } else {
            out.push(self.emit_boxed_for(controls, binding, body, line)?);
        }
        out.extend(self.release(counter, line)?);
        out.extend(self.release(limit_n, line)?);
        out.extend(self.release(step_n, line)?);
        Ok(out)
    }

    fn for_holds(
        &mut self,
        [counter, limit, step]: [Place; 3],
        line: u32,
    ) -> Result<CoreExpr, ParseError> {
        self.host_call(
            value_carrier::HOLDS,
            vec![var(counter.slot), var(limit.slot), var(step.slot)],
            &[value_schema(), value_schema(), value_schema()],
            line,
        )
    }

    fn emit_boxed_for(
        &mut self,
        controls @ [counter, _, step]: [Place; 3],
        binding: usize,
        body: &Block,
        line: u32,
    ) -> Result<CoreStmt, ParseError> {
        let index = self.place_for(binding)?;
        let flag = self.fresh_int(0)?;
        let holds = self.for_holds(controls, line)?;
        let mut loop_body = vec![assign(flag, int(0), line)];
        if let Some((env, cell)) = self.cell_access(binding) {
            loop_body.extend(self.renew_cell(env, cell, &counter, line)?);
        } else {
            loop_body.extend(self.copy(&counter, &index, line)?);
        }
        self.emit_for_body(&mut loop_body, flag, body, line)?;
        loop_body.extend(self.apply_binary(BinOp::Add, &counter, &step, &counter, line)?);
        Ok(CoreStmt::While {
            condition: and(holds, self.running()),
            body: loop_body,
            line,
        })
    }

    fn emit_for_body(
        &mut self,
        loop_body: &mut Vec<CoreStmt>,
        flag: LocalSlot,
        body: &Block,
        line: u32,
    ) -> Result<(), ParseError> {
        let inner = self.with_loop(flag, |this| this.emit_sequence(body))?;
        loop_body.push(once(inner, line));
        loop_body.push(self.leave_loop(flag, line));
        Ok(())
    }

    fn emit_float_for(
        &mut self,
        out: &mut Vec<CoreStmt>,
        controls @ [counter, limit, step]: [Place; 3],
        index: Option<FloatSlot>,
        default_step: bool,
        body: &Block,
        line: u32,
    ) -> Result<(), ParseError> {
        let depth = self.scratch.for_controls;
        self.scratch.for_controls = depth.checked_add(1).ok_or_else(|| {
            ParseError::at_line(line as usize, "too many active numeric for loops")
        })?;
        let c = self.alloc_float(FrameRoleSlot::ForCounter(depth))?.0;
        let l = self.alloc_float(FrameRoleSlot::ForLimit(depth))?.0;
        let s = self.alloc_float(FrameRoleSlot::ForStep(depth))?.0;
        let admitted = self.alloc_for_bool(FrameRoleSlot::ForAdmitted(depth))?;
        let admit = self.host_call(
            numeric_for_payload::ADMITTED,
            vec![var(counter.slot), var(limit.slot), var(step.slot)],
            &[value_schema(), value_schema(), value_schema()],
            line,
        )?;
        out.push(assign(admitted, admit, line));
        let mut init = Vec::new();
        for (dest, shell) in [(c, counter), (l, limit), (s, step)] {
            init.push(assign(dest, self.read_for_number(shell, line)?, line));
        }
        let asc = or(
            CoreExpr::Lt(Box::new(var(c)), Box::new(var(l))),
            eq(var(c), var(l)),
        );
        let within = if default_step {
            asc
        } else {
            let positive = self.alloc_for_bool(FrameRoleSlot::ForPositive(depth))?;
            init.push(assign(
                positive,
                CoreExpr::Gt(Box::new(var(s)), Box::new(float(0.0))),
                line,
            ));
            CoreExpr::IfElse {
                condition: Box::new(var(positive)),
                then_expr: Box::new(asc),
                else_expr: Box::new(or(
                    CoreExpr::Gt(Box::new(var(c)), Box::new(var(l))),
                    eq(var(c), var(l)),
                )),
            }
        };
        out.push(CoreStmt::IfElse {
            condition: var(admitted),
            then_branch: init,
            else_branch: Vec::new(),
            line,
        });

        let flag = self.fresh_int(0)?;
        let stop_unless = |condition| CoreStmt::IfElse {
            condition: not(condition),
            then_branch: vec![CoreStmt::Break { line }],
            else_branch: Vec::new(),
            line,
        };
        let mut fast = vec![stop_unless(within)];
        let mut fallback = vec![stop_unless(self.for_holds(controls, line)?)];
        if let Some(index) = index {
            fast.push(assign(index.0, var(c), line));
            fallback.push(assign(index.0, self.read_for_number(counter, line)?, line));
        }
        let mut loop_body = vec![
            assign(flag, int(0), line),
            CoreStmt::IfElse {
                condition: var(admitted),
                then_branch: fast,
                else_branch: fallback,
                line,
            },
        ];
        let inner = self.with_loop(flag, |this| this.emit_sequence(body))?;
        loop_body.push(once(inner, line));
        // Make normal completion the fallthrough. A taken exit must not be
        // recorded as the hot path (it reaches resource cleanup, not the backedge).
        loop_body.push(CoreStmt::IfElse {
            condition: and(not(eq(var(flag), int(LOOP_BREAK))), self.running()),
            then_branch: Vec::new(),
            else_branch: vec![CoreStmt::Break { line }],
            line,
        });
        loop_body.push(CoreStmt::IfElse {
            condition: var(admitted),
            then_branch: vec![assign(
                c,
                float_arithmetic(BinOp::Add, var(c), var(s)),
                line,
            )],
            else_branch: self.apply_binary(BinOp::Add, &counter, &step, &counter, line)?,
            line,
        });
        out.push(CoreStmt::While {
            condition: self.running(),
            body: loop_body,
            line,
        });
        self.scratch.for_controls = depth;
        Ok(())
    }

    fn alloc_for_bool(&mut self, role: FrameRoleSlot) -> Result<LocalSlot, ParseError> {
        let slot = self.alloc_role(role)?;
        self.note_let(self.let_typed(slot, TypeSchema::Bool, CoreExpr::Bool(false), 1));
        Ok(slot)
    }

    fn read_for_number(&mut self, shell: Place, line: u32) -> Result<CoreExpr, ParseError> {
        self.host_call(
            numeric_for_payload::READ,
            vec![var(shell.slot)],
            &[value_schema()],
            line,
        )
    }

    fn emit_generic_for(
        &mut self,
        names: &[ast::Name],
        iters: &ast::ExprList,
        body: &Block,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let init_pack = self.checkout_pack()?;
        let new_pack = self.host_call(call_runtime::PACK_NEW, Vec::new(), &[], line)?;
        let mut out = self.bind_pack(init_pack, new_pack, line)?;
        out.extend(self.collect_list(&iters.exprs, init_pack, line)?);
        let iter_fn = self.fresh_place()?;
        let state = self.fresh_place()?;
        let ctrl = self.fresh_place()?;
        for (idx, place) in [(0i64, &iter_fn), (1i64, &state), (2i64, &ctrl)] {
            let raw = self.host_call(
                call_runtime::PACK_GET,
                vec![var(init_pack), int(idx)],
                &[call_runtime::pack_type(), TypeSchema::Int],
                line,
            )?;
            out.extend(self.install(place, raw, line)?);
        }
        out.extend(self.close_pack(init_pack, line)?);
        self.park_closed_pack(init_pack);
        let flag = self.fresh_int(LOOP_NORMAL)?;
        let cont = self.fresh_bool(true)?;
        let stopped = self.fresh_bool(false)?;
        let mut loop_body = vec![assign(flag, int(LOOP_NORMAL), line)];
        let call_stmts =
            self.call_place_with_handler(&iter_fn, &[&state, &ctrl], line, |this, call_c| {
                let ok = this.host_call(
                    call_runtime::IS_OK,
                    vec![var(call_c)],
                    &[call_runtime::completion_type()],
                    line,
                )?;
                let else_branch = this.propagate(call_c, line)?;
                let next_ctrl = this.fresh_place()?;
                let raw_v0 = this.host_call(
                    call_runtime::COMPLETION_AT,
                    vec![var(call_c), int(0)],
                    &[call_runtime::completion_type(), TypeSchema::Int],
                    line,
                )?;
                let mut then_branch = this.install(&next_ctrl, raw_v0, line)?;
                let is_nil = this.host_call(
                    call_runtime::IS_NIL,
                    vec![var(next_ctrl.slot)],
                    &[value_schema()],
                    line,
                )?;
                then_branch.push(assign(stopped, is_nil, line));
                then_branch.extend(this.copy(&next_ctrl, &ctrl, line)?);
                then_branch.extend(this.release(next_ctrl, line)?);
                let close_stop = this.host_call(
                    call_runtime::COMPLETION_CLOSE,
                    vec![var(call_c)],
                    &[call_runtime::completion_type()],
                    line,
                )?;
                let stop_branch = vec![
                    assign(cont, CoreExpr::Bool(false), line),
                    assign(this.discard, close_stop, line),
                ];
                let mut run_branch = Vec::new();
                for (index, name) in names.iter().enumerate() {
                    let binding = this.binding_of_decl(name.span)?;
                    let temp = this.fresh_place()?;
                    let raw_vi = this.host_call(
                        call_runtime::COMPLETION_AT,
                        vec![var(call_c), int(index as i64)],
                        &[call_runtime::completion_type(), TypeSchema::Int],
                        line,
                    )?;
                    run_branch.extend(this.install(&temp, raw_vi, line)?);
                    if let Some((env, cell)) = this.cell_access(binding) {
                        run_branch.extend(this.renew_cell(env, cell, &temp, line)?);
                    } else {
                        let place = this.place_for(binding)?;
                        run_branch.extend(this.copy(&temp, &place, line)?);
                    }
                    run_branch.extend(this.release(temp, line)?);
                }
                let close_run = this.host_call(
                    call_runtime::COMPLETION_CLOSE,
                    vec![var(call_c)],
                    &[call_runtime::completion_type()],
                    line,
                )?;
                run_branch.push(assign(this.discard, close_run, line));
                let inner = this.with_loop(flag, |this| this.emit_sequence(body))?;
                run_branch.push(once(inner, line));
                then_branch.push(CoreStmt::IfElse {
                    condition: var(stopped),
                    then_branch: stop_branch,
                    else_branch: run_branch,
                    line,
                });
                Ok(vec![CoreStmt::IfElse {
                    condition: ok,
                    then_branch,
                    else_branch,
                    line,
                }])
            })?;
        loop_body.extend(call_stmts);
        loop_body.push(self.leave_loop(flag, line));
        out.push(CoreStmt::While {
            condition: and(var(cont), self.running()),
            body: loop_body,
            line,
        });
        out.extend(self.release(iter_fn, line)?);
        out.extend(self.release(state, line)?);
        out.extend(self.release(ctrl, line)?);
        Ok(out)
    }

    fn call_place_with_handler<F>(
        &mut self,
        callee: &Place,
        args: &[&Place],
        line: u32,
        handle: F,
    ) -> Result<Vec<CoreStmt>, ParseError>
    where
        F: FnOnce(&mut Self, LocalSlot) -> Result<Vec<CoreStmt>, ParseError>,
    {
        let dispatch_index = self.ensure_call_dispatch(line)?;
        let dispatch_env = self.ensure_dispatch_env()?;
        let pack = self.checkout_pack()?;
        let new_pack = self.host_call(call_runtime::PACK_NEW, Vec::new(), &[], line)?;
        let mut out = self.bind_pack(pack, new_pack, line)?;
        let push_callee = self.host_call(
            call_runtime::PACK_PUSH,
            vec![var(pack), var(callee.slot)],
            &[call_runtime::pack_type(), value_schema()],
            line,
        )?;
        out.push(assign(self.discard, push_callee, line));
        let label = self.fresh_place()?;
        out.extend(self.store_nil(&label, line)?);
        let push_label = self.host_call(
            call_runtime::PACK_PUSH,
            vec![var(pack), var(label.slot)],
            &[call_runtime::pack_type(), value_schema()],
            line,
        )?;
        out.push(assign(self.discard, push_label, line));
        out.extend(self.release(label, line)?);
        for arg in args {
            let push = self.host_call(
                call_runtime::PACK_PUSH,
                vec![var(pack), var(arg.slot)],
                &[call_runtime::pack_type(), value_schema()],
                line,
            )?;
            out.push(assign(self.discard, push, line));
        }
        let call_c = self.checkout_completion()?;
        out.extend(self.bind_completion(
            call_c,
            CoreExpr::Call(
                dispatch_index,
                Vec::new(),
                vec![var(dispatch_env), var(pack)],
                None,
                None,
            ),
            line,
        )?);
        out.extend(self.close_pack(pack, line)?);
        self.park_closed_pack(pack);
        out.extend(handle(self, call_c)?);
        self.park_closed_completion(call_c);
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
            let cond = self.fresh_bool(false)?;
            let mut head = self.eval_condition(&arm.cond, cond, line)?;
            let then_body = self.emit_sequence(&arm.body)?;
            head.push(CoreStmt::IfElse {
                condition: var(cond),
                then_branch: then_body,
                else_branch: tail,
                line,
            });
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
        if values.exprs.is_empty() {
            let mut out = Vec::new();
            for name in names {
                let binding = self.binding_of_decl(name.name.span)?;
                if let Some((env, cell)) = self.cell_access(binding) {
                    let temp = self.fresh_place()?;
                    out.extend(self.store_nil(&temp, line)?);
                    if !self.loops.is_empty() {
                        out.extend(self.renew_cell(env, cell, &temp, line)?);
                    } else {
                        out.extend(self.store_cell(env, cell, &temp, line)?);
                    }
                    out.extend(self.release(temp, line)?);
                } else {
                    let place = self.place_for(binding)?;
                    out.extend(self.store_nil(&place, line)?);
                }
            }
            return Ok(out);
        }
        let ids = names
            .iter()
            .map(|name| self.binding_of_decl(name.name.span))
            .collect::<Result<Vec<_>, _>>()?;
        if ids.iter().all(|&id| self.numbers.binding(id)) {
            let dests = ids
                .into_iter()
                .map(|id| self.new_float_binding(id))
                .collect::<Result<Vec<_>, _>>()?;
            return self.assign_floats(&dests, values, line, false);
        }
        if names.len() == 1 && values.exprs.len() == 1 {
            let binding = self.binding_of_decl(names[0].name.span)?;
            if let Some((env, cell)) = self.cell_access(binding) {
                let temp = self.fresh_place()?;
                let mut out = self.eval(&values.exprs[0], &temp)?;
                if !self.loops.is_empty() {
                    out.extend(self.renew_cell(env, cell, &temp, line)?);
                } else {
                    out.extend(self.store_cell(env, cell, &temp, line)?);
                }
                out.extend(self.release(temp, line)?);
                return Ok(out);
            }
            let place = self.place_for(binding)?;
            return self.eval(&values.exprs[0], &place);
        }
        let pack = self.checkout_pack()?;
        let new_pack = self.host_call(call_runtime::PACK_NEW, Vec::new(), &[], line)?;
        let mut out = self.bind_pack(pack, new_pack, line)?;
        out.extend(self.collect_list(&values.exprs, pack, line)?);
        for (index, name) in names.iter().enumerate() {
            let binding = self.binding_of_decl(name.name.span)?;
            let temp = self.fresh_place()?;
            let raw = self.host_call(
                call_runtime::PACK_GET,
                vec![var(pack), int(index as i64)],
                &[call_runtime::pack_type(), TypeSchema::Int],
                line,
            )?;
            out.extend(self.install(&temp, raw, line)?);
            if let Some((env, cell)) = self.cell_access(binding) {
                if !self.loops.is_empty() {
                    out.extend(self.renew_cell(env, cell, &temp, line)?);
                } else {
                    out.extend(self.store_cell(env, cell, &temp, line)?);
                }
            } else {
                let place = self.place_for(binding)?;
                out.extend(self.copy(&temp, &place, line)?);
            }
            out.extend(self.release(temp, line)?);
        }
        out.extend(self.close_pack(pack, line)?);
        self.park_closed_pack(pack);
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
        if let Some(ids) = targets
            .iter()
            .map(|target| match target {
                AssignTarget::Name(name) => {
                    self.numbers.number_use(name.span).map(|id| (id, name.span))
                }
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
        {
            let dests = ids
                .into_iter()
                .map(|(id, span)| self.float_binding(id, span))
                .collect::<Result<Vec<_>, _>>()?;
            return self.assign_floats(&dests, values, line, true);
        }
        let mut addresses = Vec::new();
        for target in targets {
            addresses.push(self.capture_address(target, &mut out)?);
        }
        if addresses.len() == 1 && values.exprs.len() == 1 {
            let address = addresses.pop().expect("checked len == 1");
            let temp = self.fresh_place()?;
            out.extend(self.eval(&values.exprs[0], &temp)?);
            out.extend(self.store_address(&address, &temp, line)?);
            out.extend(self.release(temp, line)?);
            self.release_address(address, line, &mut out)?;
            return Ok(out);
        }
        let pack = self.checkout_pack()?;
        let new_pack = self.host_call(call_runtime::PACK_NEW, Vec::new(), &[], line)?;
        out.extend(self.bind_pack(pack, new_pack, line)?);
        out.extend(self.collect_list(&values.exprs, pack, line)?);
        for (index, address) in addresses.iter().enumerate().rev() {
            let temp = self.fresh_place()?;
            let raw = self.host_call(
                call_runtime::PACK_GET,
                vec![var(pack), int(index as i64)],
                &[call_runtime::pack_type(), TypeSchema::Int],
                line,
            )?;
            out.extend(self.install(&temp, raw, line)?);
            out.extend(self.store_address(address, &temp, line)?);
            out.extend(self.release(temp, line)?);
        }
        out.extend(self.close_pack(pack, line)?);
        self.park_closed_pack(pack);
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
        let place = self.place_of_use(binding, name.span)?;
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
        let line = self.line(span);
        let flag = self
            .loops
            .last()
            .map(|frame| frame.break_flag)
            .ok_or_else(|| self.fail(span, "continue is outside a loop"))?;
        Ok(vec![
            assign(flag, int(LOOP_CONTINUE), line),
            CoreStmt::Break { line },
        ])
    }

    fn emit_return(
        &mut self,
        values: &ast::ExprList,
        span: Span,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let line = self.line(span);
        let pack = self.checkout_pack()?;
        let new_pack = self.host_call(call_runtime::PACK_NEW, Vec::new(), &[], line)?;
        let mut out = self.bind_pack(pack, new_pack, line)?;
        out.extend(self.collect_list(&values.exprs, pack, line)?);
        let ok = self.host_call(
            call_runtime::OK_PACK,
            vec![var(pack)],
            &[call_runtime::pack_type()],
            line,
        )?;
        out.extend(self.replace_outcome(ok, line)?);
        out.extend(self.close_pack(pack, line)?);
        self.park_closed_pack(pack);
        out.push(assign(self.exited, int(1), line));
        if let Some(frame) = self.loops.last() {
            out.push(assign(frame.break_flag, int(1), line));
        }
        out.push(CoreStmt::Break { line });
        Ok(out)
    }

    fn eval(&mut self, expr: &Expr, dest: &Place) -> Result<Vec<CoreStmt>, ParseError> {
        let line = self.line(expr.span());
        if !matches!(expr, Expr::Name { .. } | Expr::Number { .. }) && self.numbers.expression(expr)
        {
            let mut out = Vec::new();
            let (value, scratch) = self.number_operand(expr, &mut out)?;
            out.extend(self.store_number_expr(dest, value, line)?);
            self.recycle_float(scratch);
            return Ok(out);
        }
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
            Expr::Vararg { span } => self.eval_vararg(dest, *span),
            Expr::Table { fields, span } => self.eval_table(fields, dest, *span),
            Expr::SuffixChain { base, steps, span } => self.eval_suffix(base, steps, dest, *span),
            Expr::Name { name, .. } => self.eval_name_place(name, dest),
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
            Expr::Function { body, .. } => self.publish_function(body, dest, line),
            other => Err(self.uncomposed_expr(other)),
        }
    }

    fn eval_condition(
        &mut self,
        expr: &Expr,
        dest: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        if let Some((op, left, right)) = numeric_comparison(expr)
            && self.numbers.expression(left)
            && self.numbers.expression(right)
        {
            let mut out = Vec::new();
            let (left, lhs) = self.number_operand(left, &mut out)?;
            let (right, rhs) = self.number_operand(right, &mut out)?;
            use CoreExpr::{Gt, Lt};
            let compare = match op {
                BinOp::Eq => eq(left, right),
                BinOp::Ne => not(eq(left, right)),
                BinOp::Lt => Lt(Box::new(left), Box::new(right)),
                BinOp::Gt => Gt(Box::new(left), Box::new(right)),
                // Ordered inclusive comparisons: !(a > b) treats NaN as ordered.
                BinOp::Le => or(
                    Lt(Box::new(left.clone()), Box::new(right.clone())),
                    eq(left, right),
                ),
                BinOp::Ge => or(
                    Gt(Box::new(left.clone()), Box::new(right.clone())),
                    eq(left, right),
                ),
                _ => unreachable!("not a comparison"),
            };
            out.push(assign(dest, compare, self.line(expr.span())));
            self.recycle_float(rhs);
            self.recycle_float(lhs);
            return Ok(out);
        }
        if self.numbers.expression(expr) {
            // Proved Number expressions are pure and total; every result is truthy.
            return Ok(vec![assign(dest, CoreExpr::Bool(true), line)]);
        }
        let place = self.fresh_place()?;
        let mut out = self.eval(expr, &place)?;
        out.push(assign(dest, self.truthy(&place, line)?, line));
        out.extend(self.release(place, line)?);
        Ok(out)
    }

    fn assign_floats(
        &mut self,
        dests: &[FloatSlot],
        values: &ast::ExprList,
        line: u32,
        reverse_commit: bool,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        if dests.len() != values.exprs.len() {
            return Err(self.fail(values.span, "Number assignment arity differs from proof"));
        }
        let mut out = Vec::new();
        if let [dest] = dests {
            self.store_float(*dest, &values.exprs[0], line, &mut out)?;
            return Ok(out);
        }
        let mut snapshots = Vec::with_capacity(dests.len());
        for expr in &values.exprs {
            let (value, scratch) = self.number_operand(expr, &mut out)?;
            let snapshot = match scratch {
                Some(slot) => slot,
                None => {
                    let slot = self.checkout_float()?;
                    out.push(assign(slot.0, value, line));
                    slot
                }
            };
            snapshots.push(snapshot);
        }
        let mut pairs = dests.iter().zip(snapshots);
        while let Some((dest, snapshot)) = if reverse_commit {
            pairs.next_back()
        } else {
            pairs.next()
        } {
            out.push(assign(dest.0, var(snapshot.0), line));
            self.recycle_float(Some(snapshot));
        }
        Ok(out)
    }

    fn store_float(
        &mut self,
        dest: FloatSlot,
        expr: &Expr,
        line: u32,
        out: &mut Vec<CoreStmt>,
    ) -> Result<(), ParseError> {
        let (value, scratch) = self.number_operand(expr, out)?;
        out.push(assign(dest.0, value, line));
        self.recycle_float(scratch);
        Ok(())
    }

    // Scratch operands remain live until the caller emits their last use.
    // A chain uses one accumulator, preserving rounding and limiting Core
    // expression depth even for a long Lua operator spine.
    fn number_operand(
        &mut self,
        expr: &Expr,
        out: &mut Vec<CoreStmt>,
    ) -> Result<(CoreExpr, Option<FloatSlot>), ParseError> {
        let line = self.line(expr.span());
        match expr {
            Expr::Number { raw, .. } => {
                let value = value_carrier::literal_number(raw).ok_or_else(|| {
                    self.fail(
                        expr.span(),
                        format!("number literal is not a Lua number: {raw}"),
                    )
                })?;
                Ok((float(value), None))
            }
            Expr::Name { name, .. } => {
                let id = self
                    .numbers
                    .number_use(name.span)
                    .ok_or_else(|| self.fail(name.span, "missing Number proof for local"))?;
                Ok((var(self.float_binding(id, name.span)?.0), None))
            }
            Expr::Paren { inner, .. } => self.number_operand(inner, out),
            Expr::Binary {
                op, left, right, ..
            } if scalar::arithmetic(*op) => {
                let (left, lhs) = self.number_operand(left, out)?;
                let (right, rhs) = self.number_operand(right, out)?;
                let temp = self.checkout_float()?;
                out.push(assign(temp.0, float_arithmetic(*op, left, right), line));
                self.recycle_float(rhs);
                self.recycle_float(lhs);
                Ok((var(temp.0), Some(temp)))
            }
            Expr::BinaryChain { base, steps, .. } => {
                let (mut left, lhs) = self.number_operand(base, out)?;
                let temp = match lhs {
                    Some(temp) => temp,
                    None => self.checkout_float()?,
                };
                for step in steps {
                    let (right, rhs) = self.number_operand(&step.expr, out)?;
                    out.push(assign(temp.0, float_arithmetic(step.op, left, right), line));
                    self.recycle_float(rhs);
                    left = var(temp.0);
                }
                Ok((left, Some(temp)))
            }
            _ => Err(self.fail(expr.span(), "missing Number proof for expression")),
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
            UnOp::Neg => out.extend(self.apply_guest_unary(0, dest, line)?),
            UnOp::Len => out.extend(self.apply_guest_len(dest, line)?),
            UnOp::BNot => out.extend(self.apply_guest_unary(2, dest, line)?),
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

    fn apply_guest_len(&mut self, dest: &Place, line: u32) -> Result<Vec<CoreStmt>, ParseError> {
        let mm = self.fresh_place()?;
        let raw_mm = self.host_call(
            call_runtime::META_FIELD,
            vec![var(dest.slot), CoreExpr::Bytes(b"__len".to_vec())],
            &[value_schema(), TypeSchema::Bytes],
            line,
        )?;
        let mut out = self.install(&mm, raw_mm, line)?;
        let is_nil = self.host_call(
            call_runtime::IS_NIL,
            vec![var(mm.slot)],
            &[value_schema()],
            line,
        )?;
        let saved_live = self.live.clone();
        let then_branch = self.apply_guest_unary(1, dest, line)?;
        self.live = saved_live;
        let else_branch = self.call_place_with_handler(&mm, &[dest, dest], line, |this, c| {
            this.finish_guest(c, Some(dest), line)
        })?;
        out.push(CoreStmt::IfElse {
            condition: is_nil,
            then_branch,
            else_branch,
            line,
        });
        out.extend(self.release(mm, line)?);
        Ok(out)
    }

    fn apply_guest_unary(
        &mut self,
        opcode: i64,
        dest: &Place,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let completion = self.checkout_completion()?;
        let raw = self.host_call(
            call_runtime::GUEST_UN,
            vec![int(opcode), var(dest.slot)],
            &[TypeSchema::Int, value_schema()],
            line,
        )?;
        let mut out = self.bind_completion(completion, raw, line)?;
        out.extend(self.finish_guest(completion, Some(dest), line)?);
        self.park_closed_completion(completion);
        Ok(out)
    }

    fn apply_binary(
        &mut self,
        op: BinOp,
        left: &Place,
        right: &Place,
        dest: &Place,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let (opcode, swapped, negate) = match op {
            BinOp::Add => (0, false, false),
            BinOp::Sub => (1, false, false),
            BinOp::Mul => (2, false, false),
            BinOp::Div => (3, false, false),
            BinOp::Mod => (4, false, false),
            BinOp::Pow => (5, false, false),
            BinOp::Concat => (6, false, false),
            BinOp::Band => (7, false, false),
            BinOp::Bor => (8, false, false),
            BinOp::BXor => (9, false, false),
            BinOp::Shl => (10, false, false),
            BinOp::Shr => (11, false, false),
            BinOp::Sar => (12, false, false),
            BinOp::Eq => (13, false, false),
            BinOp::Ne => (13, false, true),
            BinOp::Lt => (14, false, false),
            BinOp::Gt => (14, true, false),
            BinOp::Le => (15, false, false),
            BinOp::Ge => (15, true, false),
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
        let completion = self.checkout_completion()?;
        let raw = self.host_call(
            call_runtime::GUEST_BIN,
            vec![int(opcode), var(left.slot), var(right.slot)],
            &[TypeSchema::Int, value_schema(), value_schema()],
            line,
        )?;
        let mut out = self.bind_completion(completion, raw, line)?;
        if matches!(op, BinOp::Eq | BinOp::Ne) {
            let ok = self.host_call(
                call_runtime::IS_OK,
                vec![var(completion)],
                &[call_runtime::completion_type()],
                line,
            )?;
            let else_branch = self.propagate(completion, line)?;
            let clen = self.host_call(
                call_runtime::COMPLETION_LEN,
                vec![var(completion)],
                &[call_runtime::completion_type()],
                line,
            )?;
            let saved_live = self.live.clone();
            let mm = self.fresh_place()?;
            let raw_mm = self.host_call(
                call_runtime::COMPLETION_AT,
                vec![var(completion), int(0)],
                &[call_runtime::completion_type(), TypeSchema::Int],
                line,
            )?;
            let mut meta_branch = self.install(&mm, raw_mm, line)?;
            let close_meta = self.host_call(
                call_runtime::COMPLETION_CLOSE,
                vec![var(completion)],
                &[call_runtime::completion_type()],
                line,
            )?;
            meta_branch.push(assign(self.discard, close_meta, line));
            self.scratch.completion_live.remove(&completion);
            self.forget_owned(OwnedTransport::Completion(completion));
            // `completion` is closed on this branch and mutually exclusive with
            // `fast_branch`/`else_branch`, so `call_place_with_handler` can reuse
            // it and return it closed before we unpark it for the join.
            self.scratch.completion_free.push(completion);
            meta_branch.extend(self.call_place_with_handler(
                &mm,
                &[left, right],
                line,
                |this, c| this.finish_guest(c, Some(dest), line),
            )?);
            // `mm` is dead after `call_place_with_handler`; use it as the
            // intermediate for `not (not dest)` to avoid self-aliasing `dest`.
            let not1 = self.host_call(
                value_carrier::NOT,
                vec![var(dest.slot)],
                &[value_schema()],
                line,
            )?;
            meta_branch.extend(self.install(&mm, not1, line)?);
            let not2 = self.host_call(
                value_carrier::NOT,
                vec![var(mm.slot)],
                &[value_schema()],
                line,
            )?;
            meta_branch.extend(self.install(dest, not2, line)?);
            meta_branch.extend(self.release(mm, line)?);
            self.scratch
                .completion_free
                .retain(|slot| *slot != completion);
            self.live = saved_live;
            let first = self.host_call(
                call_runtime::FIRST,
                vec![var(completion)],
                &[call_runtime::completion_type()],
                line,
            )?;
            let mut fast_branch = self.install(dest, first, line)?;
            let close_fast = self.host_call(
                call_runtime::COMPLETION_CLOSE,
                vec![var(completion)],
                &[call_runtime::completion_type()],
                line,
            )?;
            fast_branch.push(assign(self.discard, close_fast, line));
            out.push(CoreStmt::IfElse {
                condition: ok,
                then_branch: vec![CoreStmt::IfElse {
                    condition: CoreExpr::Eq(Box::new(clen), Box::new(int(2))),
                    then_branch: meta_branch,
                    else_branch: fast_branch,
                    line,
                }],
                else_branch,
                line,
            });
        } else if matches!(op, BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge) {
            out.extend(self.finish_compare_guest(completion, dest, line)?);
        } else {
            out.extend(self.finish_guest(completion, Some(dest), line)?);
        }
        self.park_closed_completion(completion);
        if negate {
            let flipped = self.host_call(
                value_carrier::NOT,
                vec![var(dest.slot)],
                &[value_schema()],
                line,
            )?;
            out.extend(self.install(dest, flipped, line)?);
        }
        Ok(out)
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
        let resolved = self.resolve_host_call(name, schemas, line)?;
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

    fn resolve_host_call(
        &mut self,
        name: &'static str,
        schemas: &[TypeSchema],
        line: u32,
    ) -> Result<ResolvedHostCall, ParseError> {
        if let Some((_, _, resolved)) =
            self.resolved_calls
                .iter()
                .find(|(cached_name, cached_schemas, _)| {
                    *cached_name == name && cached_schemas.as_slice() == schemas
                })
        {
            return Ok(resolved.clone());
        }
        let resolved = {
            let catalog = self.catalog_for(name, line)?;
            HostCallResolver::new(catalog)
                .resolve(name, schemas)
                .map_err(|error| ParseError::at_line(line as usize, error.to_string()))?
        };
        self.resolved_calls
            .push((name, schemas.to_vec(), resolved.clone()));
        Ok(resolved)
    }

    fn catalog_for(&self, name: &str, line: u32) -> Result<&HostApiCatalog, ParseError> {
        match name {
            numeric_for_payload::ADMITTED | numeric_for_payload::READ => {
                numeric_for_payload::catalog()
                    .map_err(|error| ParseError::at_line(line as usize, error.to_string()))
            }
            _ if name.starts_with("lua_table::") => Ok(self.table_catalog.as_ref()),
            _ if name.starts_with("lua_call::") => Ok(self.call_catalog.as_ref()),
            _ => Ok(self.catalog.as_ref()),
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

    fn leave_block_in_loop(&self, flag: LocalSlot, line: u32) -> CoreStmt {
        CoreStmt::IfElse {
            condition: or(
                or(
                    not(eq(var(flag), int(LOOP_NORMAL))),
                    not(eq(var(self.transfer), int(0))),
                ),
                not(eq(var(self.exited), int(0))),
            ),
            then_branch: vec![CoreStmt::Break { line }],
            else_branch: Vec::new(),
            line,
        }
    }

    fn leave_loop(&self, flag: LocalSlot, line: u32) -> CoreStmt {
        CoreStmt::IfElse {
            condition: or(
                or(
                    eq(var(flag), int(LOOP_BREAK)),
                    not(eq(var(self.transfer), int(0))),
                ),
                not(eq(var(self.exited), int(0))),
            ),
            then_branch: vec![CoreStmt::Break { line }],
            else_branch: Vec::new(),
            line,
        }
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

    /// Stores a fresh shell. When `value` does not reference `dest.slot`,
    /// closes `dest.slot` directly and assigns `value` without bouncing
    /// through a transfer slot and `clone`/`close`/`nil` churn. Otherwise
    /// evaluates into a dedicated transfer slot before closing `dest.slot`.
    fn install(
        &mut self,
        dest: &Place,
        value: CoreExpr,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        if !expr_uses_slot(&value, dest.slot) {
            let mut out = self.take_shell(dest.slot, line)?;
            out.push(assign(dest.slot, value, line));
            self.live.insert(dest.slot);
            return Ok(out);
        }
        let transfer = self.checkout_install()?;
        if transfer == dest.slot {
            return Err(ParseError::at_line(
                line as usize,
                "install transfer aliases its destination",
            ));
        }
        let mut out = self.take_shell(transfer, line)?;
        out.push(assign(transfer, value, line));
        self.live.insert(transfer);
        out.extend(self.take_shell(dest.slot, line)?);
        let cloned = self.host_call(
            value_carrier::CLONE,
            vec![var(transfer)],
            &[value_schema()],
            line,
        )?;
        out.push(assign(dest.slot, cloned, line));
        self.live.insert(dest.slot);
        out.extend(self.take_shell(transfer, line)?);
        let nil = self.host_call(value_carrier::NIL, Vec::new(), &[], line)?;
        out.push(assign(transfer, nil, line));
        self.live.insert(transfer);
        self.scratch.install_free.push(transfer);
        Ok(out)
    }

    fn release(&mut self, place: Place, line: u32) -> Result<Vec<CoreStmt>, ParseError> {
        if self.scratch.lexical.contains(&place.slot) {
            return Err(ParseError::at_line(
                line as usize,
                "lexical binding cannot enter the temporary pool",
            ));
        }
        let out = self.take_shell(place.slot, line)?;
        if self.scratch.values_out.remove(&place.slot) {
            self.scratch.values_free.push(place);
        }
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
        if let Some(env_slot) = self.env_slot {
            let ended_cells: Vec<u32> = self
                .resolution
                .bindings
                .iter()
                .enumerate()
                .filter(|(_, binding)| binding.visible_to == end)
                .filter_map(|(index, _)| {
                    if self.binding_owned_by(index, self.func_span) {
                        self.cell_index(self.func_span, index)
                    } else {
                        None
                    }
                })
                .collect();
            for cell in ended_cells {
                let detach = self.host_call(
                    call_runtime::ENV_DETACH,
                    vec![var(env_slot), int(i64::from(cell))],
                    &[call_runtime::env_type(), TypeSchema::Int],
                    line,
                )?;
                out.push(assign(self.discard, detach, line));
            }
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
        if let Some(env_slot) = self.env_slot {
            let ended_cells: Vec<u32> = self
                .resolution
                .bindings
                .iter()
                .enumerate()
                .filter(|(_, binding)| binding.span.start < end && binding.visible_to <= end)
                .filter_map(|(index, _)| {
                    if self.binding_owned_by(index, self.func_span) {
                        self.cell_index(self.func_span, index)
                    } else {
                        None
                    }
                })
                .collect();
            for cell in ended_cells {
                let detach = self.host_call(
                    call_runtime::ENV_DETACH,
                    vec![var(env_slot), int(i64::from(cell))],
                    &[call_runtime::env_type(), TypeSchema::Int],
                    line,
                )?;
                out.push(assign(self.discard, detach, line));
            }
        }
        Ok(out)
    }

    fn close_remaining(&mut self, line: u32) -> Result<Vec<CoreStmt>, ParseError> {
        let slots = self.live.iter().copied().collect::<Vec<_>>();
        let mut out = Vec::new();
        for slot in slots {
            // Terminal destruction consumes the shell. Re-issuing nil here would
            // leave a live replacement for every local.
            out.extend(self.take_shell(slot, line)?);
        }
        Ok(out)
    }

    fn eval_vararg(&mut self, dest: &Place, span: Span) -> Result<Vec<CoreStmt>, ParseError> {
        let Some(arg_pack) = self.arg_pack else {
            return Err(self.fail(span, "vararg is outside a function"));
        };
        let line = self.line(span);
        let raw = self.host_call(
            call_runtime::PACK_GET,
            vec![var(arg_pack), int(i64::from(self.param_count))],
            &[call_runtime::pack_type(), TypeSchema::Int],
            line,
        )?;
        self.install(dest, raw, line)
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
        let mut index = 1i64;
        let last_expands =
            matches!(fields.last(), Some(ast::Field::Item { value, .. }) if value.is_multi());
        for (field_index, field) in fields.iter().enumerate() {
            match field {
                ast::Field::Item { value, span }
                    if last_expands && field_index + 1 == fields.len() =>
                {
                    let item_line = self.line(*span);
                    let pack = self.checkout_pack()?;
                    let new_pack =
                        self.host_call(call_runtime::PACK_NEW, Vec::new(), &[], item_line)?;
                    out.extend(self.bind_pack(pack, new_pack, item_line)?);
                    out.extend(self.append_multi(value, pack)?);
                    let spilled = self.host_call(
                        call_runtime::TABLE_SPILL,
                        vec![var(dest.slot), var(pack), int(index)],
                        &[value_schema(), call_runtime::pack_type(), TypeSchema::Int],
                        item_line,
                    )?;
                    let completion = self.checkout_completion()?;
                    out.extend(self.bind_completion(completion, spilled, item_line)?);
                    out.extend(self.finish_guest(completion, None, item_line)?);
                    self.park_closed_completion(completion);
                    out.extend(self.close_pack(pack, item_line)?);
                    self.park_closed_pack(pack);
                }
                ast::Field::Item { value, span } => {
                    let stored = self.fresh_place()?;
                    let key = self.fresh_place()?;
                    out.extend(self.eval(value, &stored)?);
                    out.extend(self.store_number(&key, index as f64, self.line(*span))?);
                    out.extend(self.set_field(dest, &key, &stored, self.line(*span))?);
                    out.extend(self.release(stored, self.line(*span))?);
                    out.extend(self.release(key, self.line(*span))?);
                    index += 1;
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
                ast::Suffix::Call { args, span, .. } => {
                    let callee_name = match base {
                        Expr::Name { name, .. } if steps.len() == 1 => Some(name.bytes.clone()),
                        _ => None,
                    };
                    out.extend(self.emit_dynamic_call(
                        &current,
                        args,
                        &next,
                        *span,
                        None,
                        None,
                        callee_name,
                    )?);
                }
                ast::Suffix::Method {
                    method,
                    args,
                    span,
                    receiver_nav,
                    method_nav,
                } => {
                    if *receiver_nav || *method_nav {
                        return Err(self.fail(*span, "uncomposed: safe navigation is not closed"));
                    }
                    if !self.emitted_host.contains(&"string") {
                        self.emitted_host.push("string");
                    }
                    let method_line = self.line(*span);
                    let receiver = self.fresh_place()?;
                    out.extend(self.copy(&current, &receiver, method_line)?);
                    let key = self.fresh_place()?;
                    out.extend(self.store_bytes(&key, method.bytes.clone(), method_line)?);
                    let callee = self.fresh_place()?;
                    out.extend(self.get_field(&receiver, &key, &callee, method_line)?);
                    out.extend(self.release(key, method_line)?);
                    out.extend(self.emit_dynamic_call(
                        &callee,
                        args,
                        &next,
                        *span,
                        Some(&receiver),
                        None,
                        None,
                    )?);
                    out.extend(self.release(callee, method_line)?);
                    out.extend(self.release(receiver, method_line)?);
                }
            }
            out.extend(self.release(current, line)?);
            current = next;
        }
        out.extend(self.copy(&current, dest, line)?);
        out.extend(self.release(current, line)?);
        Ok(out)
    }

    fn eval_suffix_pack(
        &mut self,
        base: &Expr,
        steps: &[ast::Suffix],
        pack: LocalSlot,
        span: Span,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let line = self.line(span);
        let (prefix, last) = steps.split_at(steps.len().saturating_sub(1));
        let mut current = self.fresh_place()?;
        let mut out = self.eval(base, &current)?;
        for step in prefix {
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
                ast::Suffix::Call { args, span, .. } => {
                    out.extend(
                        self.emit_dynamic_call(&current, args, &next, *span, None, None, None)?,
                    );
                }
                _ => {
                    return Err(self.fail(step.span(), "multi-value suffix is not a trailing call"));
                }
            }
            out.extend(self.release(current, line)?);
            current = next;
        }
        let sink = self.fresh_place()?;
        match last.first() {
            Some(ast::Suffix::Call { args, span, .. }) => {
                let callee_name = match base {
                    Expr::Name { name, .. } if prefix.is_empty() => Some(name.bytes.clone()),
                    _ => None,
                };
                out.extend(self.emit_dynamic_call(
                    &current,
                    args,
                    &sink,
                    *span,
                    None,
                    Some(pack),
                    callee_name,
                )?);
            }
            Some(ast::Suffix::Method {
                method, args, span, ..
            }) => {
                if !self.emitted_host.contains(&"string") {
                    self.emitted_host.push("string");
                }
                let method_line = self.line(*span);
                let receiver = self.fresh_place()?;
                out.extend(self.copy(&current, &receiver, method_line)?);
                let key = self.fresh_place()?;
                out.extend(self.store_bytes(&key, method.bytes.clone(), method_line)?);
                let callee = self.fresh_place()?;
                out.extend(self.get_field(&receiver, &key, &callee, method_line)?);
                out.extend(self.release(key, method_line)?);
                out.extend(self.emit_dynamic_call(
                    &callee,
                    args,
                    &sink,
                    *span,
                    Some(&receiver),
                    Some(pack),
                    None,
                )?);
                out.extend(self.release(callee, method_line)?);
                out.extend(self.release(receiver, method_line)?);
            }
            _ => return Err(self.fail(span, "multi-value expression is not a call")),
        }
        out.extend(self.release(current, line)?);
        out.extend(self.release(sink, line)?);
        Ok(out)
    }

    fn emit_local_function(
        &mut self,
        name: &ast::Name,
        func: &ast::FuncBody,
        span: Span,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let line = self.line(span);
        let binding = self.binding_of_decl(name.span)?;
        if let Some((env, cell)) = self.cell_access(binding) {
            let mut out = Vec::new();
            if !self.loops.is_empty() {
                let fresh_nil = self.fresh_place()?;
                out.extend(self.store_nil(&fresh_nil, line)?);
                out.extend(self.renew_cell(env, cell, &fresh_nil, line)?);
                out.extend(self.release(fresh_nil, line)?);
            }
            let temp = self.fresh_place()?;
            out.extend(self.publish_function(func, &temp, line)?);
            out.extend(self.store_cell(env, cell, &temp, line)?);
            out.extend(self.release(temp, line)?);
            Ok(out)
        } else {
            let place = self.place_for(binding)?;
            self.publish_function(func, &place, line)
        }
    }

    fn emit_function(
        &mut self,
        name: &ast::FuncName,
        func: &ast::FuncBody,
        span: Span,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        if name.external {
            return Err(self.fail(
                span,
                "uncomposed: external function declaration is not a Lua script function",
            ));
        }
        if name.segments.is_empty() {
            return Err(self.fail(span, "function declaration has no name"));
        }
        let line = self.line(span);
        let value = self.fresh_place()?;
        let mut out = self.publish_function(func, &value, line)?;
        if name.method.is_none() && name.segments.len() == 1 {
            out.extend(self.store_function_name(&name.segments[0], &value, line)?);
        } else {
            out.extend(self.store_function_fields(name, &value, line)?);
        }
        out.extend(self.release(value, line)?);
        Ok(out)
    }

    fn store_function_name(
        &mut self,
        name: &ast::Name,
        value: &Place,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        match self.binding_of_use_opt(name.span)? {
            Some(binding) => {
                if let Some((env, cell)) = self.cell_access(binding) {
                    self.store_cell(env, cell, value, line)
                } else {
                    let place = self.place_of_use(binding, name.span)?;
                    self.copy(value, &place, line)
                }
            }
            None => {
                let globals = self.fresh_place()?;
                let key = self.fresh_place()?;
                let mut out = self.read_globals(&globals, line)?;
                out.extend(self.store_bytes(&key, name.bytes.clone(), line)?);
                out.extend(self.set_field(&globals, &key, value, line)?);
                out.extend(self.release(key, line)?);
                out.extend(self.release(globals, line)?);
                Ok(out)
            }
        }
    }

    fn store_function_fields(
        &mut self,
        name: &ast::FuncName,
        value: &Place,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let mut fields: Vec<&ast::Name> = name.segments[1..].iter().collect();
        if let Some(method) = &name.method {
            fields.push(method);
        }
        if fields.is_empty() {
            return Err(self.fail(name.span, "function field path is empty"));
        }
        let base = self.fresh_place()?;
        let mut out = self.eval_name_place(&name.segments[0], &base)?;
        let mut receiver = base;
        for (index, field) in fields.iter().enumerate() {
            let key = self.fresh_place()?;
            out.extend(self.store_bytes(&key, field.bytes.clone(), line)?);
            if index + 1 == fields.len() {
                out.extend(self.set_field(&receiver, &key, value, line)?);
                out.extend(self.release(key, line)?);
                out.extend(self.release(receiver, line)?);
            } else {
                let next = self.fresh_place()?;
                out.extend(self.get_field(&receiver, &key, &next, line)?);
                out.extend(self.release(key, line)?);
                out.extend(self.release(receiver, line)?);
                receiver = next;
            }
        }
        Ok(out)
    }

    fn eval_name_place(
        &mut self,
        name: &ast::Name,
        dest: &Place,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let line = self.line(name.span);
        match self.binding_of_use_opt(name.span)? {
            Some(binding) => {
                if self.numbers.float_binding(binding) {
                    let src = self.float_binding(binding, name.span)?;
                    return self.store_number_expr(dest, var(src.0), line);
                }
                if let Some((env, cell)) = self.cell_access(binding) {
                    let got = self.host_call(
                        call_runtime::ENV_GET,
                        vec![var(env), int(i64::from(cell))],
                        &[call_runtime::env_type(), TypeSchema::Int],
                        line,
                    )?;
                    self.install(dest, got, line)
                } else {
                    let place = self.place_of_use(binding, name.span)?;
                    self.copy(&place, dest, line)
                }
            }
            None => self.load_global(name, dest, line),
        }
    }

    fn publish_function(
        &mut self,
        func: &ast::FuncBody,
        dest: &Place,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let code = self.lower_function(func, line)?;
        let (child_env, seal) = self.seal_env(func.span, line)?;
        let mut out = seal;
        let published = self.host_call(
            call_runtime::PUBLISH,
            vec![code, var(child_env)],
            &[TypeSchema::Unknown, call_runtime::env_type()],
            line,
        )?;
        out.extend(self.install(dest, published, line)?);
        let close = self.host_call(
            call_runtime::ENV_CLOSE,
            vec![var(child_env)],
            &[call_runtime::env_type()],
            line,
        )?;
        out.push(assign(self.discard, close, line));
        self.park_closed_env(child_env);
        Ok(out)
    }

    fn lower_function(&mut self, func: &ast::FuncBody, line: u32) -> Result<CoreExpr, ParseError> {
        let (index, _seq, env, pack) = self.reserve_code(line)?;
        let saved_live = std::mem::take(&mut self.live);
        let saved_loops = std::mem::take(&mut self.loops);
        let saved_exited = self.exited;
        let saved_transfer = self.transfer;
        let saved_discard = self.discard;
        let saved_function_id = self.function_id;
        let saved_env = self.env_slot;
        let saved_span = self.func_span;
        let saved_outcome = self.outcome;
        let saved_pack = self.arg_pack;
        let saved_params = self.param_count;
        let function_id = self.function_id.saturating_add(1);
        self.function_id = function_id;
        self.func_span = func.span;
        self.param_count =
            u32::try_from(func.params.len() + usize::from(func.self_param)).unwrap_or(u32::MAX);
        let cells = self.cells_for(func.span);
        let has_owned_cells = cells
            .iter()
            .any(|binding| self.binding_owned_by(*binding, func.span));
        let transfer = self.alloc_role(FrameRoleSlot::CodeTransfer)?;
        let exited = self.alloc_role(FrameRoleSlot::CodeExited)?;
        let discard = self.alloc_role(FrameRoleSlot::CodeDiscard)?;
        self.transfer = transfer;
        self.exited = exited;
        self.discard = discard;
        self.arg_pack = Some(pack);
        let outcome = self.alloc_role(FrameRoleSlot::CodeOutcome)?;
        self.outcome = outcome;
        let mut prologue = vec![
            CoreStmt::Let {
                index: transfer,
                declared_schema: Some(TypeSchema::Int),
                expr: int(0),
                line,
            },
            CoreStmt::Let {
                index: exited,
                declared_schema: Some(TypeSchema::Int),
                expr: int(0),
                line,
            },
            CoreStmt::Let {
                index: discard,
                declared_schema: Some(TypeSchema::Null),
                expr: CoreExpr::Null,
                line,
            },
        ];
        let pin_env = self.host_call(
            call_runtime::ENV_PIN,
            vec![var(env)],
            &[call_runtime::env_type()],
            line,
        )?;
        let pin_pack = self.host_call(
            call_runtime::PACK_PIN,
            vec![var(pack)],
            &[call_runtime::pack_type()],
            line,
        )?;
        prologue.push(assign(discard, pin_env, line));
        prologue.push(assign(discard, pin_pack, line));
        let frame_env = if has_owned_cells {
            let slot = self.alloc_role(FrameRoleSlot::CodeFrameEnv)?;
            let created = self.host_call(call_runtime::ENV_NEW, Vec::new(), &[], line)?;
            prologue.push(CoreStmt::Let {
                index: slot,
                declared_schema: Some(call_runtime::env_type()),
                expr: created,
                line,
            });
            for (cell_index, binding) in cells.iter().copied().enumerate() {
                if self.binding_owned_by(binding, func.span) {
                    let add = self.host_call(
                        call_runtime::ENV_ADD,
                        vec![var(slot), int(cell_index as i64)],
                        &[call_runtime::env_type(), TypeSchema::Int],
                        line,
                    )?;
                    prologue.push(assign(discard, add, line));
                } else {
                    let link = self.host_call(
                        call_runtime::ENV_LINK,
                        vec![
                            var(slot),
                            var(env),
                            int(cell_index as i64),
                            int(cell_index as i64),
                        ],
                        &[
                            call_runtime::env_type(),
                            call_runtime::env_type(),
                            TypeSchema::Int,
                            TypeSchema::Int,
                        ],
                        line,
                    )?;
                    prologue.push(assign(discard, link, line));
                }
            }
            let globals_index = i64::try_from(cells.len()).unwrap_or(i64::MAX);
            let link_globals = self.host_call(
                call_runtime::ENV_LINK,
                vec![var(slot), var(env), int(globals_index), int(globals_index)],
                &[
                    call_runtime::env_type(),
                    call_runtime::env_type(),
                    TypeSchema::Int,
                    TypeSchema::Int,
                ],
                line,
            )?;
            prologue.push(assign(discard, link_globals, line));
            self.env_slot = Some(slot);
            Some(slot)
        } else {
            self.env_slot = Some(env);
            None
        };
        let empty = self.host_call(call_runtime::OK_EMPTY, Vec::new(), &[], line)?;
        prologue.push(CoreStmt::Let {
            index: outcome,
            declared_schema: Some(call_runtime::completion_type()),
            expr: empty,
            line,
        });
        let saved_frame_lets = self.frame_lets.take();
        let saved_scratch = std::mem::take(&mut self.scratch);
        let saved_owned = std::mem::take(&mut self.open_owned);
        self.frame_lets = Some(Vec::new());
        let mut param_installs = Vec::new();
        let mut pack_index = 0i64;
        if func.self_param {
            let binding = self.self_binding(func)?;
            param_installs.extend(self.install_pack_param(binding, pack, pack_index, line)?);
            pack_index += 1;
        }
        for param in &func.params {
            let binding = self.binding_of_decl(param.span)?;
            param_installs.extend(self.install_pack_param(binding, pack, pack_index, line)?);
            pack_index += 1;
        }
        let param_lets = self.frame_lets.replace(Vec::new()).unwrap_or_default();
        let body = self.emit_sequence(&func.body)?;
        let body_lets = self.frame_lets.take().unwrap_or_default();
        self.frame_lets = saved_frame_lets;
        self.scratch = saved_scratch;
        self.open_owned = saved_owned;
        self.function_id = saved_function_id;
        self.env_slot = saved_env;
        self.func_span = saved_span;
        self.outcome = saved_outcome;
        self.arg_pack = saved_pack;
        self.param_count = saved_params;
        let mut stmts = prologue;
        stmts.extend(param_lets);
        stmts.extend(param_installs);
        stmts.extend(body_lets);
        stmts.extend(body);
        stmts.extend(self.close_remaining(line)?);
        if let Some(slot) = frame_env {
            stmts.extend(self.close_env_stmt(discard, slot, line)?);
        }
        self.live = saved_live;
        self.loops = saved_loops;
        self.exited = saved_exited;
        self.transfer = saved_transfer;
        self.discard = saved_discard;
        self.codes.push(ScriptCode {
            index,
            params: vec![env, pack],
            stmts,
            body_expr: var(outcome),
            line,
        });
        Ok(CoreExpr::FunctionRef(index, Vec::new()))
    }

    fn ensure_dispatch_env(&mut self) -> Result<LocalSlot, ParseError> {
        if let Some(slot) = self.env_slot {
            return Ok(slot);
        }
        if let Some(slot) = self.chunk_env {
            return Ok(slot);
        }
        if let Some(slot) = self.dispatch_env {
            return Ok(slot);
        }
        let slot = self.alloc_role(FrameRoleSlot::CodeEnv)?;
        let created = self.host_call(call_runtime::ENV_NEW, Vec::new(), &[], 1)?;
        self.preamble.push(CoreStmt::Let {
            index: slot,
            declared_schema: Some(call_runtime::env_type()),
            expr: created,
            line: 1,
        });
        self.dispatch_env = Some(slot);
        Ok(slot)
    }

    fn ensure_call_dispatch(&mut self, line: u32) -> Result<u16, ParseError> {
        if let Some(index) = self.call_dispatch {
            return Ok(index);
        }
        let (index, _seq, env, pack) = self.reserve_code(line)?;
        let discard = self.alloc_role(FrameRoleSlot::CodeDiscard)?;
        let outcome = self.alloc_role(FrameRoleSlot::CodeOutcome)?;
        let target = self.alloc_role(FrameRoleSlot::FrameValue(0))?;
        let label = self.alloc_role(FrameRoleSlot::FrameValue(1))?;
        let args = self.alloc_role(FrameRoleSlot::FramePack(0))?;
        let resolve_c = self.alloc_role(FrameRoleSlot::FrameCompletion(0))?;
        let resolved = self.alloc_role(FrameRoleSlot::FrameValue(2))?;
        let loaded = self.alloc_role(FrameRoleSlot::FrameLoaded(0))?;
        let call_env = self.alloc_role(FrameRoleSlot::CodeEnv)?;
        let call_c = self.alloc_role(FrameRoleSlot::FrameCompletion(0))?;
        let empty = self.host_call(call_runtime::OK_EMPTY, Vec::new(), &[], line)?;
        let pin_env = self.host_call(
            call_runtime::ENV_PIN,
            vec![var(env)],
            &[call_runtime::env_type()],
            line,
        )?;
        let pin_pack = self.host_call(
            call_runtime::PACK_PIN,
            vec![var(pack)],
            &[call_runtime::pack_type()],
            line,
        )?;
        let mut stmts = vec![
            CoreStmt::Let {
                index: discard,
                declared_schema: Some(TypeSchema::Null),
                expr: CoreExpr::Null,
                line,
            },
            assign(discard, pin_env, line),
            assign(discard, pin_pack, line),
            CoreStmt::Let {
                index: outcome,
                declared_schema: Some(call_runtime::completion_type()),
                expr: empty,
                line,
            },
        ];
        stmts.extend(self.pack_get_value(pack, target, 0, line)?);
        stmts.extend(self.pack_get_value(pack, label, 1, line)?);
        let slice = self.host_call(
            call_runtime::PACK_SLICE,
            vec![var(pack), int(2)],
            &[call_runtime::pack_type(), TypeSchema::Int],
            line,
        )?;
        stmts.push(self.let_typed(args, call_runtime::pack_type(), slice, line));
        let pushed_self = self.host_call(
            call_runtime::PUSH_RECEIVER,
            vec![var(args), var(target)],
            &[call_runtime::pack_type(), value_schema()],
            line,
        )?;
        stmts.push(assign(discard, pushed_self, line));
        let resolved_raw = self.host_call(
            call_runtime::RESOLVE_GUEST,
            vec![var(target), var(label)],
            &[value_schema(), value_schema()],
            line,
        )?;
        stmts.push(self.let_typed(
            resolve_c,
            call_runtime::completion_type(),
            resolved_raw,
            line,
        ));
        let ok = self.host_call(
            call_runtime::IS_OK,
            vec![var(resolve_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let first_resolved = self.host_call(
            call_runtime::FIRST,
            vec![var(resolve_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let mut then_branch = vec![self.let_typed(resolved, value_schema(), first_resolved, line)];
        then_branch.extend(self.close_completion_stmt(discard, resolve_c, line)?);
        let load_expr = self.host_call(
            call_runtime::LOAD,
            vec![var(resolved)],
            &[value_schema()],
            line,
        )?;
        then_branch.push(self.let_typed(loaded, TypeSchema::Unknown, load_expr, line));
        let opened = self.host_call(
            call_runtime::ENV_OF,
            vec![var(resolved)],
            &[value_schema()],
            line,
        )?;
        then_branch.push(assign(call_env, opened, line));
        then_branch.push(CoreStmt::Let {
            index: call_c,
            declared_schema: Some(call_runtime::completion_type()),
            expr: CoreExpr::LocalCall(loaded, Vec::new(), vec![var(call_env), var(args)], None),
            line,
        });
        then_branch.extend(self.swap_completion(discard, outcome, var(call_c), line)?);
        then_branch.extend(self.close_env_stmt(discard, call_env, line)?);
        then_branch.extend(self.close_pack_stmt(discard, args, line)?);
        then_branch.extend(self.close_value_stmt(discard, resolved, line)?);
        then_branch.extend(self.close_value_stmt(discard, target, line)?);
        then_branch.extend(self.close_value_stmt(discard, label, line)?);
        let mut else_branch = self.swap_completion(discard, outcome, var(resolve_c), line)?;
        else_branch.extend(self.close_pack_stmt(discard, args, line)?);
        else_branch.extend(self.close_value_stmt(discard, target, line)?);
        else_branch.extend(self.close_value_stmt(discard, label, line)?);
        stmts.push(CoreStmt::IfElse {
            condition: ok,
            then_branch,
            else_branch,
            line,
        });
        self.codes.push(ScriptCode {
            index,
            params: vec![env, pack],
            stmts,
            body_expr: var(outcome),
            line,
        });
        self.call_dispatch = Some(index);
        Ok(index)
    }

    fn emit_dynamic_call(
        &mut self,
        callee: &Place,
        args: &ast::Args,
        dest: &Place,
        span: Span,
        prefix: Option<&Place>,
        into_pack: Option<LocalSlot>,
        callee_name: Option<Vec<u8>>,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let line = self.line(span);
        let dispatch_index = self.ensure_call_dispatch(line)?;
        let dispatch_env = self.ensure_dispatch_env()?;
        let pack = self.checkout_pack()?;
        let completion = self.checkout_completion()?;
        let new_pack = self.host_call(call_runtime::PACK_NEW, Vec::new(), &[], line)?;
        let mut out = self.bind_pack(pack, new_pack, line)?;
        let push_callee = self.host_call(
            call_runtime::PACK_PUSH,
            vec![var(pack), var(callee.slot)],
            &[call_runtime::pack_type(), value_schema()],
            line,
        )?;
        out.push(assign(self.discard, push_callee, line));
        let label = self.fresh_place()?;
        if let Some(bytes) = callee_name {
            out.extend(self.store_bytes(&label, bytes, line)?);
        } else {
            out.extend(self.store_nil(&label, line)?);
        }
        let push_label = self.host_call(
            call_runtime::PACK_PUSH,
            vec![var(pack), var(label.slot)],
            &[call_runtime::pack_type(), value_schema()],
            line,
        )?;
        out.push(assign(self.discard, push_label, line));
        out.extend(self.release(label, line)?);
        if let Some(prefix) = prefix {
            let push = self.host_call(
                call_runtime::PACK_PUSH,
                vec![var(pack), var(prefix.slot)],
                &[call_runtime::pack_type(), value_schema()],
                line,
            )?;
            out.push(assign(self.discard, push, line));
        }
        out.extend(self.collect_args(args, pack, line)?);
        let call_expr = CoreExpr::Call(
            dispatch_index,
            Vec::new(),
            vec![var(dispatch_env), var(pack)],
            None,
            None,
        );
        out.extend(self.bind_completion(completion, call_expr, line)?);
        out.extend(self.close_pack(pack, line)?);
        self.park_closed_pack(pack);
        let ok = self.host_call(
            call_runtime::IS_OK,
            vec![var(completion)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let close_completion = self.host_call(
            call_runtime::COMPLETION_CLOSE,
            vec![var(completion)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let else_branch = self.propagate(completion, line)?;
        let mut then_branch = if let Some(dest_pack) = into_pack {
            let append = self.host_call(
                call_runtime::APPEND_OK,
                vec![var(dest_pack), var(completion)],
                &[call_runtime::pack_type(), call_runtime::completion_type()],
                line,
            )?;
            vec![assign(self.discard, append, line)]
        } else {
            let first = self.host_call(
                call_runtime::FIRST,
                vec![var(completion)],
                &[call_runtime::completion_type()],
                line,
            )?;
            self.install(dest, first, line)?
        };
        then_branch.push(assign(self.discard, close_completion, line));
        out.push(CoreStmt::IfElse {
            condition: ok,
            then_branch,
            else_branch,
            line,
        });
        self.park_closed_completion(completion);
        Ok(out)
    }

    fn emit_call_stmt(&mut self, call: &Expr, span: Span) -> Result<Vec<CoreStmt>, ParseError> {
        let Expr::SuffixChain { base, steps, .. } = call else {
            return Err(self.fail(
                span,
                "uncomposed: call is not closed; the call work package is not composed into this lowering",
            ));
        };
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
            AssignTarget::Name(name) => match self.binding_of_use_opt(name.span)? {
                Some(binding) => {
                    if let Some((env, cell)) = self.cell_access(binding) {
                        return Ok(Address::Cell { env, cell });
                    }
                    let place = self.place_of_use(binding, name.span)?;
                    Ok(Address::Name(place))
                }
                None => {
                    let key = self.fresh_place()?;
                    out.extend(self.store_bytes(&key, name.bytes.clone(), self.line(name.span))?);
                    Ok(Address::Global { key })
                }
            },
            AssignTarget::Index {
                table, key, span, ..
            } => {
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
                table, name, span, ..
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
            Address::Global { key } => {
                let globals = self.fresh_place()?;
                let mut out = self.read_globals(&globals, line)?;
                out.extend(self.set_field(&globals, key, value, line)?);
                out.extend(self.release(globals, line)?);
                Ok(out)
            }
            Address::Cell { env, cell } => self.store_cell(*env, *cell, value, line),
            Address::Field {
                receiver,
                key,
                span,
            } => self.set_field(receiver, key, value, self.line(*span).max(line)),
        }
    }

    fn release_address(
        &mut self,
        address: Address,
        line: u32,
        out: &mut Vec<CoreStmt>,
    ) -> Result<(), ParseError> {
        match address {
            Address::Field { receiver, key, .. } => {
                out.extend(self.release(receiver, line)?);
                out.extend(self.release(key, line)?);
            }
            Address::Global { key } => {
                out.extend(self.release(key, line)?);
            }
            Address::Name(_) | Address::Cell { .. } => {}
        }
        Ok(())
    }

    fn raw_get_field(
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

    fn raw_set_field(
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

    /// Shared `__index` dispatch prototype: performs one semantic get and, when
    /// the receiver needs a metamethod, calls it with the original receiver and
    /// key. Every local is declared inside the prototype body, so repeated index
    /// expressions share this code instead of re-emitting the dispatch.
    fn get_helper_body(
        &mut self,
        pack: LocalSlot,
        discard: LocalSlot,
        outcome: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let receiver = self.alloc_role(FrameRoleSlot::FrameValue(0))?;
        let key = self.alloc_role(FrameRoleSlot::FrameValue(1))?;
        let mut out = self.pack_get_value(pack, receiver, 0, line)?;
        out.extend(self.pack_get_value(pack, key, 1, line)?);
        let get_call = self.host_call(
            call_runtime::GUEST_GET,
            vec![var(receiver), var(key)],
            &[value_schema(), value_schema()],
            line,
        )?;
        let get_c = self.alloc_role(FrameRoleSlot::FrameCompletion(0))?;
        out.push(self.let_typed(get_c, call_runtime::completion_type(), get_call, line));
        let ok = self.host_call(
            call_runtime::IS_OK,
            vec![var(get_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let clen = self.host_call(
            call_runtime::COMPLETION_LEN,
            vec![var(get_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let method = self.alloc_role(FrameRoleSlot::FrameValue(2))?;
        let object = self.alloc_role(FrameRoleSlot::FrameValue(3))?;
        let raw_method = self.host_call(
            call_runtime::COMPLETION_AT,
            vec![var(get_c), int(0)],
            &[call_runtime::completion_type(), TypeSchema::Int],
            line,
        )?;
        let raw_object = self.host_call(
            call_runtime::COMPLETION_AT,
            vec![var(get_c), int(1)],
            &[call_runtime::completion_type(), TypeSchema::Int],
            line,
        )?;
        let mut meta = vec![
            self.let_typed(method, value_schema(), raw_method, line),
            self.let_typed(object, value_schema(), raw_object, line),
        ];
        let close_meta = self.host_call(
            call_runtime::COMPLETION_CLOSE,
            vec![var(get_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        meta.push(assign(discard, close_meta, line));
        meta.extend(self.meta_call_body(method, &[object, key], discard, outcome, line)?);
        meta.extend(self.close_value_stmt(discard, method, line)?);
        meta.extend(self.close_value_stmt(discard, object, line)?);
        let direct = self.swap_completion(discard, outcome, var(get_c), line)?;
        out.push(CoreStmt::IfElse {
            condition: ok,
            then_branch: vec![CoreStmt::IfElse {
                condition: CoreExpr::Eq(Box::new(clen), Box::new(int(2))),
                then_branch: meta,
                else_branch: direct.clone(),
                line,
            }],
            else_branch: direct,
            line,
        });
        out.extend(self.close_value_stmt(discard, receiver, line)?);
        out.extend(self.close_value_stmt(discard, key, line)?);
        Ok(out)
    }

    /// Shared `__newindex` dispatch prototype; the callback result is ignored and
    /// completion identity is preserved.
    fn set_helper_body(
        &mut self,
        pack: LocalSlot,
        discard: LocalSlot,
        outcome: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let receiver = self.alloc_role(FrameRoleSlot::FrameValue(0))?;
        let key = self.alloc_role(FrameRoleSlot::FrameValue(1))?;
        let value = self.alloc_role(FrameRoleSlot::FrameValue(2))?;
        let mut out = self.pack_get_value(pack, receiver, 0, line)?;
        out.extend(self.pack_get_value(pack, key, 1, line)?);
        out.extend(self.pack_get_value(pack, value, 2, line)?);
        let set_call = self.host_call(
            call_runtime::GUEST_SET,
            vec![var(receiver), var(key), var(value)],
            &[value_schema(), value_schema(), value_schema()],
            line,
        )?;
        let set_c = self.alloc_role(FrameRoleSlot::FrameCompletion(0))?;
        out.push(self.let_typed(set_c, call_runtime::completion_type(), set_call, line));
        out.extend(self.close_value_stmt(discard, receiver, line)?);
        let ok = self.host_call(
            call_runtime::IS_OK,
            vec![var(set_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let clen = self.host_call(
            call_runtime::COMPLETION_LEN,
            vec![var(set_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let method = self.alloc_role(FrameRoleSlot::FrameValue(3))?;
        let object = self.alloc_role(FrameRoleSlot::FrameValue(0))?;
        let raw_method = self.host_call(
            call_runtime::COMPLETION_AT,
            vec![var(set_c), int(0)],
            &[call_runtime::completion_type(), TypeSchema::Int],
            line,
        )?;
        let raw_object = self.host_call(
            call_runtime::COMPLETION_AT,
            vec![var(set_c), int(1)],
            &[call_runtime::completion_type(), TypeSchema::Int],
            line,
        )?;
        let mut meta = vec![
            self.let_typed(method, value_schema(), raw_method, line),
            assign(object, raw_object, line),
        ];
        let close_meta = self.host_call(
            call_runtime::COMPLETION_CLOSE,
            vec![var(set_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        meta.push(assign(discard, close_meta, line));
        meta.extend(self.meta_call_body(method, &[object, key, value], discard, outcome, line)?);
        meta.extend(self.close_value_stmt(discard, method, line)?);
        meta.extend(self.close_value_stmt(discard, object, line)?);
        let direct = self.swap_completion(discard, outcome, var(set_c), line)?;
        out.push(CoreStmt::IfElse {
            condition: ok,
            then_branch: vec![CoreStmt::IfElse {
                condition: CoreExpr::Eq(Box::new(clen), Box::new(int(2))),
                then_branch: meta,
                else_branch: direct.clone(),
                line,
            }],
            else_branch: direct,
            line,
        });
        out.extend(self.close_value_stmt(discard, key, line)?);
        out.extend(self.close_value_stmt(discard, value, line)?);
        Ok(out)
    }

    /// Calls one guest callback with the provided arguments and leaves the
    /// callback's completion in `outcome`. Prototype-safe: all locals are
    /// declared in the emitted body.
    fn meta_call_body(
        &mut self,
        method: LocalSlot,
        args_values: &[LocalSlot],
        discard: LocalSlot,
        outcome: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let label = self.alloc_role(FrameRoleSlot::FrameValue(4))?;
        let resolve_c = self.alloc_role(FrameRoleSlot::FrameCompletion(0))?;
        let resolved = self.alloc_role(FrameRoleSlot::FrameValue(4))?;
        let loaded = self.alloc_role(FrameRoleSlot::HelperLoaded)?;
        let call_env = self.alloc_role(FrameRoleSlot::CodeEnv)?;
        let args = self.alloc_role(FrameRoleSlot::FramePack(0))?;
        let call_c = self.alloc_role(FrameRoleSlot::FrameCompletion(0))?;
        let mut out = self.store_nil_slot(label, line)?;
        let resolved_raw = self.host_call(
            call_runtime::RESOLVE_GUEST,
            vec![var(method), var(label)],
            &[value_schema(), value_schema()],
            line,
        )?;
        out.push(self.let_typed(
            resolve_c,
            call_runtime::completion_type(),
            resolved_raw,
            line,
        ));
        out.extend(self.close_value_stmt(discard, label, line)?);
        let ok = self.host_call(
            call_runtime::IS_OK,
            vec![var(resolve_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let first_resolved = self.host_call(
            call_runtime::FIRST,
            vec![var(resolve_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let mut then_branch = vec![assign(resolved, first_resolved, line)];
        then_branch.extend(self.close_completion_stmt(discard, resolve_c, line)?);
        let loaded_expr = self.host_call(
            call_runtime::LOAD,
            vec![var(resolved)],
            &[value_schema()],
            line,
        )?;
        then_branch.push(self.let_typed(loaded, TypeSchema::Unknown, loaded_expr, line));
        let env_expr = self.host_call(
            call_runtime::ENV_OF,
            vec![var(resolved)],
            &[value_schema()],
            line,
        )?;
        then_branch.push(assign(call_env, env_expr, line));
        let new_pack = self.host_call(call_runtime::PACK_NEW, Vec::new(), &[], line)?;
        then_branch.push(self.let_typed(args, call_runtime::pack_type(), new_pack, line));
        for arg in args_values {
            let push = self.host_call(
                call_runtime::PACK_PUSH,
                vec![var(args), var(*arg)],
                &[call_runtime::pack_type(), value_schema()],
                line,
            )?;
            then_branch.push(assign(discard, push, line));
        }
        let push_recv = self.host_call(
            call_runtime::PUSH_RECEIVER,
            vec![var(args), var(method)],
            &[call_runtime::pack_type(), value_schema()],
            line,
        )?;
        then_branch.push(assign(discard, push_recv, line));
        then_branch.push(CoreStmt::Let {
            index: call_c,
            declared_schema: Some(call_runtime::completion_type()),
            expr: CoreExpr::LocalCall(loaded, Vec::new(), vec![var(call_env), var(args)], None),
            line,
        });
        then_branch.extend(self.close_env_stmt(discard, call_env, line)?);
        then_branch.extend(self.close_pack_stmt(discard, args, line)?);
        then_branch.extend(self.close_value_stmt(discard, resolved, line)?);
        then_branch.extend(self.swap_completion(discard, outcome, var(call_c), line)?);
        let else_branch = self.swap_completion(discard, outcome, var(resolve_c), line)?;
        out.push(CoreStmt::IfElse {
            condition: ok,
            then_branch,
            else_branch,
            line,
        });
        Ok(out)
    }

    fn ensure_get_helper(&mut self, line: u32) -> Result<u16, ParseError> {
        if let Some(index) = self.get_helper {
            return Ok(index);
        }
        let (index, _seq, env, pack) = self.reserve_code(line)?;
        let discard = self.alloc_role(FrameRoleSlot::CodeDiscard)?;
        let outcome = self.alloc_role(FrameRoleSlot::CodeOutcome)?;
        let empty = self.host_call(call_runtime::OK_EMPTY, Vec::new(), &[], line)?;
        let mut stmts = vec![
            CoreStmt::Let {
                index: discard,
                declared_schema: Some(TypeSchema::Null),
                expr: CoreExpr::Null,
                line,
            },
            CoreStmt::Let {
                index: outcome,
                declared_schema: Some(call_runtime::completion_type()),
                expr: empty,
                line,
            },
        ];
        stmts.extend(self.get_helper_body(pack, discard, outcome, line)?);
        self.codes.push(ScriptCode {
            index,
            params: vec![env, pack],
            stmts,
            body_expr: var(outcome),
            line,
        });
        self.get_helper = Some(index);
        Ok(index)
    }

    fn ensure_set_helper(&mut self, line: u32) -> Result<u16, ParseError> {
        if let Some(index) = self.set_helper {
            return Ok(index);
        }
        let (index, _seq, env, pack) = self.reserve_code(line)?;
        let discard = self.alloc_role(FrameRoleSlot::CodeDiscard)?;
        let outcome = self.alloc_role(FrameRoleSlot::CodeOutcome)?;
        let empty = self.host_call(call_runtime::OK_EMPTY, Vec::new(), &[], line)?;
        let mut stmts = vec![
            CoreStmt::Let {
                index: discard,
                declared_schema: Some(TypeSchema::Null),
                expr: CoreExpr::Null,
                line,
            },
            CoreStmt::Let {
                index: outcome,
                declared_schema: Some(call_runtime::completion_type()),
                expr: empty,
                line,
            },
        ];
        stmts.extend(self.set_helper_body(pack, discard, outcome, line)?);
        self.codes.push(ScriptCode {
            index,
            params: vec![env, pack],
            stmts,
            body_expr: var(outcome),
            line,
        });
        self.set_helper = Some(index);
        Ok(index)
    }

    fn get_field(
        &mut self,
        receiver: &Place,
        key: &Place,
        dest: &Place,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        // One shared `__index` dispatch prototype per program; each site only
        // builds the (receiver, key) pack and projects the completion.
        let env = self.ensure_dispatch_env()?;
        let helper = self.ensure_get_helper(line)?;
        let pack = self.checkout_pack()?;
        let new_pack = self.host_call(call_runtime::PACK_NEW, Vec::new(), &[], line)?;
        let mut out = self.bind_pack(pack, new_pack, line)?;
        for arg in [receiver, key] {
            let push = self.host_call(
                call_runtime::PACK_PUSH,
                vec![var(pack), var(arg.slot)],
                &[call_runtime::pack_type(), value_schema()],
                line,
            )?;
            out.push(assign(self.discard, push, line));
        }
        let completion = self.checkout_completion()?;
        out.extend(self.bind_completion(
            completion,
            CoreExpr::Call(helper, Vec::new(), vec![var(env), var(pack)], None, None),
            line,
        )?);
        out.extend(self.close_pack(pack, line)?);
        self.park_closed_pack(pack);
        out.extend(self.finish_guest(completion, Some(dest), line)?);
        self.park_closed_completion(completion);
        Ok(out)
    }

    fn set_field(
        &mut self,
        receiver: &Place,
        key: &Place,
        value: &Place,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let env = self.ensure_dispatch_env()?;
        let helper = self.ensure_set_helper(line)?;
        let pack = self.checkout_pack()?;
        let new_pack = self.host_call(call_runtime::PACK_NEW, Vec::new(), &[], line)?;
        let mut out = self.bind_pack(pack, new_pack, line)?;
        for arg in [receiver, key, value] {
            let push = self.host_call(
                call_runtime::PACK_PUSH,
                vec![var(pack), var(arg.slot)],
                &[call_runtime::pack_type(), value_schema()],
                line,
            )?;
            out.push(assign(self.discard, push, line));
        }
        let completion = self.checkout_completion()?;
        out.extend(self.bind_completion(
            completion,
            CoreExpr::Call(helper, Vec::new(), vec![var(env), var(pack)], None, None),
            line,
        )?);
        out.extend(self.close_pack(pack, line)?);
        self.park_closed_pack(pack);
        out.extend(self.finish_guest(completion, None, line)?);
        self.park_closed_completion(completion);
        Ok(out)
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

    fn note_let(&mut self, stmt: CoreStmt) {
        self.note_stmt(stmt);
    }

    fn note_stmt(&mut self, stmt: CoreStmt) {
        if let Some(frame) = self.frame_lets.as_mut() {
            frame.push(stmt);
        } else {
            self.preamble.push(stmt);
        }
    }

    fn fresh_int(&mut self, value: i64) -> Result<LocalSlot, ParseError> {
        self.temp_seq += 1;
        let slot = self.alloc(&format!("$int{}", self.temp_seq))?;
        self.note_let(let_int(slot, value));
        Ok(slot)
    }

    fn fresh_bool(&mut self, value: bool) -> Result<LocalSlot, ParseError> {
        self.temp_seq += 1;
        let slot = self.alloc(&format!("$bool{}", self.temp_seq))?;
        self.note_let(CoreStmt::Let {
            index: slot,
            declared_schema: Some(TypeSchema::Bool),
            expr: CoreExpr::Bool(value),
            line: 1,
        });
        Ok(slot)
    }

    fn alloc_float(&mut self, role: FrameRoleSlot) -> Result<FloatSlot, ParseError> {
        let slot = self.alloc_role(role)?;
        self.note_let(self.let_typed(slot, TypeSchema::Float, float(0.0), 1));
        Ok(FloatSlot(slot))
    }

    fn new_float_binding(&mut self, id: usize) -> Result<FloatSlot, ParseError> {
        if let Some(&slot) = self.scratch.float_bindings.get(&id) {
            return Ok(slot);
        }
        let index = u16::try_from(self.scratch.float_bindings.len())
            .map_err(|_| ParseError::at_line(1, "too many Float bindings"))?;
        let slot = self.alloc_float(FrameRoleSlot::FrameFloatBinding(index))?;
        self.scratch.float_bindings.insert(id, slot);
        Ok(slot)
    }

    fn float_binding(&self, id: usize, span: Span) -> Result<FloatSlot, ParseError> {
        self.scratch
            .float_bindings
            .get(&id)
            .copied()
            .ok_or_else(|| self.fail(span, "Number local is not initialized"))
    }

    fn checkout_float(&mut self) -> Result<FloatSlot, ParseError> {
        if let Some(slot) = self.scratch.floats_free.pop() {
            return Ok(slot);
        }
        let index = self.scratch.floats_created;
        self.scratch.floats_created = index
            .checked_add(1)
            .ok_or_else(|| ParseError::at_line(1, "too many Float temporaries"))?;
        self.alloc_float(FrameRoleSlot::FrameFloatScratch(index))
    }

    fn recycle_float(&mut self, slot: Option<FloatSlot>) {
        self.scratch.floats_free.extend(slot);
    }

    fn fresh_place(&mut self) -> Result<Place, ParseError> {
        if let Some(place) = self.scratch.values_free.pop() {
            if !self.scratch.values_out.insert(place.slot) {
                return Err(ParseError::at_line(1, "temporary place checked out twice"));
            }
            return Ok(place);
        }
        let idx = self.scratch.values_created;
        self.scratch.values_created = self.scratch.values_created.saturating_add(1);
        let slot = self.alloc_role(FrameRoleSlot::FrameValue(idx))?;
        let place = Place { slot };
        let call = self.host_call(value_carrier::NIL, Vec::new(), &[], 1)?;
        self.note_let(CoreStmt::Let {
            index: slot,
            declared_schema: Some(value_schema()),
            expr: call,
            line: 1,
        });
        let close = self.host_call(value_carrier::CLOSE, vec![var(slot)], &[value_schema()], 1)?;
        self.note_stmt(assign(self.discard, close, 1));
        self.scratch.values_out.insert(slot);
        Ok(place)
    }

    fn fresh_binding(&mut self) -> Result<Place, ParseError> {
        self.temp_seq += 1;
        let slot = self.alloc(&format!("$bind{}", self.temp_seq))?;
        let place = Place { slot };
        let call = self.host_call(value_carrier::NIL, Vec::new(), &[], 1)?;
        self.note_let(CoreStmt::Let {
            index: slot,
            declared_schema: Some(value_schema()),
            expr: call,
            line: 1,
        });
        self.live.insert(slot);
        self.scratch.lexical.insert(slot);
        Ok(place)
    }

    fn place_of_use(&mut self, binding: usize, span: Span) -> Result<Place, ParseError> {
        self.bindings
            .get(binding)
            .and_then(|place| *place)
            .ok_or_else(|| self.fail(span, "local is not initialized"))
    }

    fn place_for(&mut self, binding: usize) -> Result<Place, ParseError> {
        if self.numbers.float_binding(binding) {
            return Err(self.fail(
                self.resolution.bindings[binding].span,
                "Number binding requested as a resource",
            ));
        }
        if let Some(place) = self.bindings.get(binding).and_then(|place| *place) {
            return Ok(place);
        }
        let place = self.fresh_binding()?;
        if let Some(slot) = self.bindings.get_mut(binding) {
            *slot = Some(place);
        }
        Ok(place)
    }

    fn alloc(&mut self, name: &str) -> Result<LocalSlot, ParseError> {
        if self.allocated_names.insert(name.to_string()) {
            self.local_total = self.local_total.saturating_add(1);
        }
        self.builder
            .alloc_local_named(name)
            .map_err(|error| ParseError::at_line(1, error.message))
    }

    fn alloc_role(&mut self, role: FrameRoleSlot) -> Result<LocalSlot, ParseError> {
        let name = role.slot_name();
        self.alloc(&name)
    }

    fn checkout_install(&mut self) -> Result<LocalSlot, ParseError> {
        if let Some(slot) = self.scratch.install_free.pop() {
            return Ok(slot);
        }
        let idx = self.scratch.install_created;
        self.scratch.install_created = self.scratch.install_created.saturating_add(1);
        let slot = self.alloc_role(FrameRoleSlot::FrameInstall(idx))?;
        let nil = self.host_call(value_carrier::NIL, Vec::new(), &[], 1)?;
        self.note_let(CoreStmt::Let {
            index: slot,
            declared_schema: Some(value_schema()),
            expr: nil,
            line: 1,
        });
        self.live.insert(slot);
        Ok(slot)
    }

    fn checkout_completion(&mut self) -> Result<LocalSlot, ParseError> {
        if let Some(slot) = self.scratch.completion_free.pop() {
            return Ok(slot);
        }
        let idx = self.scratch.completion_created;
        self.scratch.completion_created = self.scratch.completion_created.saturating_add(1);
        let slot = self.alloc_role(FrameRoleSlot::FrameCompletion(idx))?;
        let empty = self.host_call(call_runtime::OK_EMPTY, Vec::new(), &[], 1)?;
        self.note_let(CoreStmt::Let {
            index: slot,
            declared_schema: Some(call_runtime::completion_type()),
            expr: empty,
            line: 1,
        });
        for stmt in self.close_completion_stmt(self.discard, slot, 1)? {
            self.note_stmt(stmt);
        }
        Ok(slot)
    }

    fn bind_completion(
        &mut self,
        slot: LocalSlot,
        expr: CoreExpr,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let mut out = Vec::new();
        if self.scratch.completion_live.remove(&slot) {
            out.extend(self.close_completion_stmt(self.discard, slot, line)?);
            self.forget_owned(OwnedTransport::Completion(slot));
        }
        out.push(assign(slot, expr, line));
        self.scratch.completion_live.insert(slot);
        self.note_owned(OwnedTransport::Completion(slot));
        Ok(out)
    }

    fn checkout_pack(&mut self) -> Result<LocalSlot, ParseError> {
        if let Some(slot) = self.scratch.pack_free.pop() {
            return Ok(slot);
        }
        let idx = self.scratch.pack_created;
        self.scratch.pack_created = self.scratch.pack_created.saturating_add(1);
        let slot = self.alloc_role(FrameRoleSlot::FramePack(idx))?;
        let created = self.host_call(call_runtime::PACK_NEW, Vec::new(), &[], 1)?;
        self.note_let(CoreStmt::Let {
            index: slot,
            declared_schema: Some(call_runtime::pack_type()),
            expr: created,
            line: 1,
        });
        for stmt in self.close_pack(slot, 1)? {
            self.note_stmt(stmt);
        }
        Ok(slot)
    }

    fn bind_pack(
        &mut self,
        slot: LocalSlot,
        expr: CoreExpr,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let mut out = Vec::new();
        if self.scratch.pack_live.remove(&slot) {
            out.extend(self.close_pack(slot, line)?);
            self.forget_owned(OwnedTransport::Pack(slot));
        }
        out.push(assign(slot, expr, line));
        self.scratch.pack_live.insert(slot);
        self.note_owned(OwnedTransport::Pack(slot));
        Ok(out)
    }

    fn checkout_env(&mut self) -> Result<LocalSlot, ParseError> {
        if let Some(slot) = self.scratch.env_free.pop() {
            return Ok(slot);
        }
        let idx = self.scratch.env_created;
        self.scratch.env_created = self.scratch.env_created.saturating_add(1);
        let slot = self.alloc_role(FrameRoleSlot::FrameEnv(idx))?;
        let created = self.host_call(call_runtime::ENV_NEW, Vec::new(), &[], 1)?;
        self.note_let(CoreStmt::Let {
            index: slot,
            declared_schema: Some(call_runtime::env_type()),
            expr: created,
            line: 1,
        });
        for stmt in self.close_env_stmt(self.discard, slot, 1)? {
            self.note_stmt(stmt);
        }
        Ok(slot)
    }

    fn bind_env(
        &mut self,
        slot: LocalSlot,
        expr: CoreExpr,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let mut out = Vec::new();
        if self.scratch.env_live.remove(&slot) {
            out.extend(self.close_env_stmt(self.discard, slot, line)?);
            self.forget_owned(OwnedTransport::Env(slot));
        }
        out.push(assign(slot, expr, line));
        self.scratch.env_live.insert(slot);
        self.note_owned(OwnedTransport::Env(slot));
        Ok(out)
    }

    fn park_closed_pack(&mut self, slot: LocalSlot) {
        self.scratch.pack_live.remove(&slot);
        self.forget_owned(OwnedTransport::Pack(slot));
        self.scratch.pack_free.push(slot);
    }

    fn park_closed_env(&mut self, slot: LocalSlot) {
        self.scratch.env_live.remove(&slot);
        self.forget_owned(OwnedTransport::Env(slot));
        self.scratch.env_free.push(slot);
    }

    fn park_closed_completion(&mut self, slot: LocalSlot) {
        self.scratch.completion_live.remove(&slot);
        self.forget_owned(OwnedTransport::Completion(slot));
        self.scratch.completion_free.push(slot);
    }

    fn note_owned(&mut self, item: OwnedTransport) {
        if !self.open_owned.contains(&item) {
            self.open_owned.push(item);
        }
    }

    fn forget_owned(&mut self, item: OwnedTransport) {
        self.open_owned.retain(|owned| *owned != item);
    }

    fn close_expression_owned(
        &mut self,
        keep: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let owned = self.open_owned.clone();
        let mut out = Vec::new();
        for item in owned.into_iter().rev() {
            match item {
                OwnedTransport::Completion(slot)
                    if slot == keep || !self.scratch.completion_live.contains(&slot) => {}
                OwnedTransport::Completion(slot) => {
                    out.extend(self.close_completion_stmt(self.discard, slot, line)?);
                }
                OwnedTransport::Pack(slot) if !self.scratch.pack_live.contains(&slot) => {}
                OwnedTransport::Pack(slot) => {
                    out.extend(self.close_pack(slot, line)?);
                }
                OwnedTransport::Env(slot) if !self.scratch.env_live.contains(&slot) => {}
                OwnedTransport::Env(slot) => {
                    out.extend(self.close_env_stmt(self.discard, slot, line)?);
                }
            }
        }
        // Close only checked-out temporaries that currently hold a live shell.
        // Parked temporaries are already detached and not closed by close_remaining.
        let live_temps: Vec<LocalSlot> = self
            .scratch
            .values_out
            .iter()
            .copied()
            .filter(|slot| !self.scratch.lexical.contains(slot) && self.live.contains(slot))
            .collect();
        for slot in live_temps {
            let close = self.host_call(
                value_carrier::CLOSE,
                vec![var(slot)],
                &[value_schema()],
                line,
            )?;
            out.push(assign(self.discard, close, line));
        }
        Ok(out)
    }

    fn prepare_cells(&mut self, chunk: &Chunk) -> Result<(), ParseError> {
        self.func_span = chunk.span;
        self.cell_map = span_cell_plan(self.resolution, chunk);
        let owned = self.cells_for(chunk.span);
        if owned.is_empty() {
            return Ok(());
        }
        let slot = self.alloc_role(FrameRoleSlot::CodeFrameEnv)?;
        let created = self.host_call(call_runtime::ENV_NEW, Vec::new(), &[], 1)?;
        self.preamble.push(CoreStmt::Let {
            index: slot,
            declared_schema: Some(call_runtime::env_type()),
            expr: created,
            line: 1,
        });
        for index in 0..owned.len() {
            let add = self.host_call(
                call_runtime::ENV_ADD,
                vec![var(slot), int(index as i64)],
                &[call_runtime::env_type(), TypeSchema::Int],
                1,
            )?;
            self.preamble.push(assign(self.discard, add, 1));
        }
        self.chunk_env = Some(slot);
        self.env_slot = Some(slot);
        Ok(())
    }

    fn seal_env(
        &mut self,
        child_span: Span,
        line: u32,
    ) -> Result<(LocalSlot, Vec<CoreStmt>), ParseError> {
        let slot = self.checkout_env()?;
        let created = self.host_call(call_runtime::ENV_NEW, Vec::new(), &[], line)?;
        let mut out = self.bind_env(slot, created, line)?;
        let cells = self.cells_for(child_span);
        for (child_index, binding) in cells.iter().copied().enumerate() {
            if self.binding_owned_by(binding, child_span) {
                continue;
            }
            if let Some(parent_env) = self.env_slot {
                if let Some(parent_index) = self.cell_index(self.func_span, binding) {
                    let link = self.host_call(
                        call_runtime::ENV_LINK,
                        vec![
                            var(slot),
                            var(parent_env),
                            int(i64::from(parent_index)),
                            int(child_index as i64),
                        ],
                        &[
                            call_runtime::env_type(),
                            call_runtime::env_type(),
                            TypeSchema::Int,
                            TypeSchema::Int,
                        ],
                        line,
                    )?;
                    out.push(assign(self.discard, link, line));
                    continue;
                }
            }
            let add = self.host_call(
                call_runtime::ENV_ADD,
                vec![var(slot), int(child_index as i64)],
                &[call_runtime::env_type(), TypeSchema::Int],
                line,
            )?;
            out.push(assign(self.discard, add, line));
        }
        let globals_index = i64::try_from(cells.len()).unwrap_or(i64::MAX);
        let add_globals = self.host_call(
            call_runtime::ENV_ADD,
            vec![var(slot), int(globals_index)],
            &[call_runtime::env_type(), TypeSchema::Int],
            line,
        )?;
        out.push(assign(self.discard, add_globals, line));
        let holder = self.fresh_place()?;
        out.extend(self.read_globals(&holder, line)?);
        out.extend(self.store_cell(slot, globals_index as u32, &holder, line)?);
        out.extend(self.release(holder, line)?);
        Ok((slot, out))
    }

    fn renew_cell(
        &mut self,
        env: LocalSlot,
        cell: u32,
        value: &Place,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let add = self.host_call(
            call_runtime::ENV_ADD,
            vec![var(env), int(i64::from(cell))],
            &[call_runtime::env_type(), TypeSchema::Int],
            line,
        )?;
        let mut out = vec![assign(self.discard, add, line)];
        out.extend(self.store_cell(env, cell, value, line)?);
        Ok(out)
    }

    fn self_binding(&self, func: &ast::FuncBody) -> Result<usize, ParseError> {
        self.resolution
            .bindings
            .iter()
            .position(|binding| {
                binding.kind == resolve::BindingKind::SelfParam && binding.span == func.span
            })
            .ok_or_else(|| self.fail(func.span, "method self binding is missing"))
    }

    fn install_pack_param(
        &mut self,
        binding: usize,
        pack: LocalSlot,
        index: i64,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let raw = self.host_call(
            call_runtime::PACK_GET,
            vec![var(pack), int(index)],
            &[call_runtime::pack_type(), TypeSchema::Int],
            line,
        )?;
        if let Some((cell_env, cell)) = self.cell_access(binding) {
            let temp = self.fresh_place()?;
            let mut out = self.install(&temp, raw, line)?;
            out.extend(self.store_cell(cell_env, cell, &temp, line)?);
            out.extend(self.release(temp, line)?);
            Ok(out)
        } else {
            let place = self.place_for(binding)?;
            self.install(&place, raw, line)
        }
    }

    fn store_cell(
        &mut self,
        env: LocalSlot,
        cell: u32,
        value: &Place,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let set = self.host_call(
            call_runtime::ENV_SET,
            vec![var(env), int(i64::from(cell)), var(value.slot)],
            &[call_runtime::env_type(), TypeSchema::Int, value_schema()],
            line,
        )?;
        Ok(vec![assign(self.discard, set, line)])
    }

    fn cell_access(&self, binding: usize) -> Option<(LocalSlot, u32)> {
        let env = self.env_slot?;
        let cell = self.cell_index(self.func_span, binding)?;
        Some((env, cell))
    }

    fn cell_index(&self, span: Span, binding: usize) -> Option<u32> {
        self.cells_for(span)
            .iter()
            .position(|item| *item == binding)
            .map(|index| index as u32)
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

    fn reserve_code(&mut self, line: u32) -> Result<(u16, u32, LocalSlot, LocalSlot), ParseError> {
        self.code_seq = self
            .code_seq
            .checked_add(1)
            .ok_or_else(|| ParseError::at_line(line as usize, "too many lua function bodies"))?;
        let seq = self.code_seq;
        let name = format!("$lua_code_{seq}");
        self.builder
            .declare_function(&name, Some(2))
            .map_err(|error| ParseError::at_line(line as usize, error.message))?;
        let index = self
            .builder
            .function_index(&name)
            .ok_or_else(|| ParseError::at_line(line as usize, "lua function was not declared"))?;
        let env = self.alloc_role(FrameRoleSlot::CodeEnv)?;
        let pack = self.alloc_role(FrameRoleSlot::CodePack)?;
        Ok((index, seq, env, pack))
    }

    fn attach_codes(&self, ir: &mut FrontendIr, codes: Vec<ScriptCode>) -> Result<(), ParseError> {
        for code in codes {
            let decl = ir
                .functions
                .iter_mut()
                .find(|decl| decl.index == code.index)
                .ok_or_else(|| {
                    ParseError::at_line(
                        code.line as usize,
                        "lua function declaration was not retained",
                    )
                })?;
            decl.arity = 2;
            decl.args = vec!["env".to_string(), "pack".to_string()];
            decl.arg_schemas = vec![
                Some(call_runtime::env_type()),
                Some(call_runtime::pack_type()),
            ];
            decl.return_schema = Some(call_runtime::completion_type());
            decl.type_params.clear();
            decl.exported = false;
            decl.return_type = vm::ValueType::Unknown;
            decl.symbol = None;
            ir.function_impls.insert(
                code.index,
                vm::compiler::ir::FunctionImpl {
                    param_slots: code.params,
                    capture_copies: Vec::new(),
                    body_stmts: code.stmts,
                    body_expr: code.body_expr,
                    body_expr_line: code.line,
                },
            );
        }
        Ok(())
    }

    fn install_builtins(&mut self) -> Result<(), ParseError> {
        let line = 1;
        let globals = self.fresh_binding()?;
        let created = self.host_call(table_runtime::NEW, Vec::new(), &[], line)?;
        let installed = self.install(&globals, created, line)?;
        self.preamble.extend(installed);
        self.globals = Some(globals.slot);
        let key = self.fresh_place()?;
        for alias in [b"_ENV".as_slice(), b"_G".as_slice()] {
            let stored = self.store_bytes(&key, alias.to_vec(), line)?;
            self.preamble.extend(stored);
            let set = self.raw_set_field(&globals, &key, &globals, line)?;
            self.preamble.push(once(set, line));
        }
        let ver_val = self.fresh_place()?;
        let ver_stored = self.store_bytes(&ver_val, b"Lua 5.1".to_vec(), line)?;
        self.preamble.extend(ver_stored);
        let ver_key = self.store_bytes(&key, b"_VERSION".to_vec(), line)?;
        self.preamble.extend(ver_key);
        let set_ver = self.raw_set_field(&globals, &key, &ver_val, line)?;
        self.preamble.push(once(set_ver, line));
        let released_ver = self.release(ver_val, line)?;
        self.preamble.extend(released_ver);
        let released = self.release(key, line)?;
        self.preamble.extend(released);
        Ok(())
    }

    fn define_builtin(&mut self, name: &str, globals: &Place, line: u32) -> Result<(), ParseError> {
        match name {
            "table" => return self.define_table_library(globals, line),
            "string" => return self.define_string_library(globals, line),
            "math" => return self.define_math_library(globals, line),
            "pairs" => return self.define_pairs_builtin(globals, line),
            "ipairs" => return self.define_ipairs_builtin(globals, line),
            "unpack" => return self.define_unpack_alias(globals, line),
            _ => {}
        }
        let value = self.fresh_place()?;
        self.publish_builtin_into(name, &value, line)?;
        let key = self.fresh_place()?;
        let stored = self.store_bytes(&key, name.as_bytes().to_vec(), line)?;
        self.preamble.extend(stored);
        let set = self.raw_set_field(globals, &key, &value, line)?;
        self.preamble.push(once(set, line));
        let released_value = self.release(value, line)?;
        self.preamble.extend(released_value);
        let released_key = self.release(key, line)?;
        self.preamble.extend(released_key);
        Ok(())
    }

    fn define_library_entries(
        &mut self,
        lib_name: &str,
        entries: &[(&str, &str)],
        numbers: &[(&str, f64)],
        globals: &Place,
        line: u32,
    ) -> Result<(), ParseError> {
        let lib = self.fresh_place()?;
        let created_tbl = self.host_call(table_runtime::NEW, Vec::new(), &[], line)?;
        let installed_tbl = self.install(&lib, created_tbl, line)?;
        self.preamble.extend(installed_tbl);
        let key = self.fresh_place()?;
        let value = self.fresh_place()?;
        for &(field, kind) in entries {
            self.publish_builtin_into(kind, &value, line)?;
            let k_stmt = self.store_bytes(&key, field.as_bytes().to_vec(), line)?;
            self.preamble.extend(k_stmt);
            let set = self.raw_set_field(&lib, &key, &value, line)?;
            self.preamble.push(once(set, line));
        }
        for &(field, num_val) in numbers {
            let n_stmt = self.store_number(&value, num_val, line)?;
            self.preamble.extend(n_stmt);
            let k_stmt = self.store_bytes(&key, field.as_bytes().to_vec(), line)?;
            self.preamble.extend(k_stmt);
            let set = self.raw_set_field(&lib, &key, &value, line)?;
            self.preamble.push(once(set, line));
        }
        let k_lib = self.store_bytes(&key, lib_name.as_bytes().to_vec(), line)?;
        self.preamble.extend(k_lib);
        let set_lib = self.raw_set_field(globals, &key, &lib, line)?;
        self.preamble.push(once(set_lib, line));
        if lib_name == "string" {
            let reg = self.host_call(
                call_runtime::SET_STRING_LIB,
                vec![var(lib.slot)],
                &[value_schema()],
                line,
            )?;
            self.preamble.push(assign(self.discard, reg, line));
        }
        let rel_val = self.release(value, line)?;
        self.preamble.extend(rel_val);
        let rel_key = self.release(key, line)?;
        self.preamble.extend(rel_key);
        let rel_lib = self.release(lib, line)?;
        self.preamble.extend(rel_lib);
        Ok(())
    }

    fn publish_builtin_into(
        &mut self,
        kind: &str,
        dest: &Place,
        line: u32,
    ) -> Result<(), ParseError> {
        let env = self.checkout_env()?;
        let created_env = self.host_call(call_runtime::ENV_NEW, Vec::new(), &[], line)?;
        let bound_env = self.bind_env(env, created_env, line)?;
        self.preamble.extend(bound_env);
        let closure = if let Some(op) = stdlib_op_for(kind) {
            let add = self.host_call(
                call_runtime::ENV_ADD,
                vec![var(env), int(0)],
                &[call_runtime::env_type(), TypeSchema::Int],
                line,
            )?;
            self.preamble.push(assign(self.discard, add, line));
            let op_place = self.fresh_place()?;
            let store_op = self.store_number(&op_place, op as f64, line)?;
            self.preamble.extend(store_op);
            let cell_stmt = self.store_cell(env, 0, &op_place, line)?;
            self.preamble.extend(cell_stmt);
            let rel_op = self.release(op_place, line)?;
            self.preamble.extend(rel_op);
            self.stdlib_dispatch_ref(line)?
        } else if kind == "table.sort" {
            // The default order is the ordinary `<` (including `__lt`), shared as
            // one guest closure in this builtin's environment cell 0.
            let compare = self.fresh_place()?;
            let code = self.builtin_closure("__lt_compare", line)?;
            self.publish_closure(code, &compare, line)?;
            let add = self.host_call(
                call_runtime::ENV_ADD,
                vec![var(env), int(0)],
                &[call_runtime::env_type(), TypeSchema::Int],
                line,
            )?;
            self.preamble.push(assign(self.discard, add, line));
            let stored = self.store_cell(env, 0, &compare, line)?;
            self.preamble.extend(stored);
            let released = self.release(compare, line)?;
            self.preamble.extend(released);
            self.builtin_closure(kind, line)?
        } else {
            self.builtin_closure(kind, line)?
        };
        let published = self.host_call(
            call_runtime::PUBLISH,
            vec![closure, var(env)],
            &[TypeSchema::Unknown, call_runtime::env_type()],
            line,
        )?;
        let inst = self.install(dest, published, line)?;
        self.preamble.extend(inst);
        let close = self.host_call(
            call_runtime::ENV_CLOSE,
            vec![var(env)],
            &[call_runtime::env_type()],
            line,
        )?;
        self.preamble.push(assign(self.discard, close, line));
        self.park_closed_env(env);
        Ok(())
    }

    fn stdlib_dispatch_ref(&mut self, line: u32) -> Result<CoreExpr, ParseError> {
        if let Some(index) = self.stdlib_dispatch_code {
            return Ok(CoreExpr::FunctionRef(index, Vec::new()));
        }
        let (index, _seq, env, pack) = self.reserve_code(line)?;
        let discard = self.alloc_role(FrameRoleSlot::CodeDiscard)?;
        let outcome = self.alloc_role(FrameRoleSlot::CodeOutcome)?;
        let op_val = self.alloc_role(FrameRoleSlot::FrameValue(0))?;
        let empty = self.host_call(call_runtime::OK_EMPTY, Vec::new(), &[], line)?;
        let pin_env = self.host_call(
            call_runtime::ENV_PIN,
            vec![var(env)],
            &[call_runtime::env_type()],
            line,
        )?;
        let pin_pack = self.host_call(
            call_runtime::PACK_PIN,
            vec![var(pack)],
            &[call_runtime::pack_type()],
            line,
        )?;
        let got_op = self.host_call(
            call_runtime::ENV_GET,
            vec![var(env), int(0)],
            &[call_runtime::env_type(), TypeSchema::Int],
            line,
        )?;
        let op_int = self.host_call(
            call_runtime::AS_INT,
            vec![var(op_val)],
            &[value_schema()],
            line,
        )?;
        let result = self.host_call(
            call_runtime::STDLIB_CALL,
            vec![op_int, var(pack)],
            &[TypeSchema::Int, call_runtime::pack_type()],
            line,
        )?;
        let mut stmts = vec![
            CoreStmt::Let {
                index: discard,
                declared_schema: Some(TypeSchema::Null),
                expr: CoreExpr::Null,
                line,
            },
            assign(discard, pin_env, line),
            assign(discard, pin_pack, line),
            CoreStmt::Let {
                index: outcome,
                declared_schema: Some(call_runtime::completion_type()),
                expr: empty,
                line,
            },
            self.let_typed(op_val, value_schema(), got_op, line),
        ];
        stmts.extend(self.swap_completion(discard, outcome, result, line)?);
        stmts.extend(self.close_value_stmt(discard, op_val, line)?);
        self.codes.push(ScriptCode {
            index,
            params: vec![env, pack],
            stmts,
            body_expr: var(outcome),
            line,
        });
        self.stdlib_dispatch_code = Some(index);
        Ok(CoreExpr::FunctionRef(index, Vec::new()))
    }

    fn define_unpack_alias(&mut self, globals: &Place, line: u32) -> Result<(), ParseError> {
        let tkey = self.fresh_place()?;
        let tval = self.fresh_place()?;
        let ukey = self.fresh_place()?;
        let uval = self.fresh_place()?;
        let s1 = self.store_bytes(&tkey, b"table".to_vec(), line)?;
        self.preamble.extend(s1);
        let g1 = self.raw_get_field(globals, &tkey, &tval, line)?;
        self.preamble.push(once(g1, line));
        let s2 = self.store_bytes(&ukey, b"unpack".to_vec(), line)?;
        self.preamble.extend(s2);
        let g2 = self.raw_get_field(&tval, &ukey, &uval, line)?;
        self.preamble.push(once(g2, line));
        let set = self.raw_set_field(globals, &ukey, &uval, line)?;
        self.preamble.push(once(set, line));
        let r1 = self.release(uval, line)?;
        self.preamble.extend(r1);
        let r2 = self.release(ukey, line)?;
        self.preamble.extend(r2);
        let r3 = self.release(tval, line)?;
        self.preamble.extend(r3);
        let r4 = self.release(tkey, line)?;
        self.preamble.extend(r4);
        Ok(())
    }

    fn define_table_library(&mut self, globals: &Place, line: u32) -> Result<(), ParseError> {
        self.define_library_entries(
            "table",
            &[
                ("concat", "table.concat"),
                ("pack", "table.pack"),
                ("unpack", "table.unpack"),
                ("insert", "table.insert"),
                ("remove", "table.remove"),
                ("maxn", "table.maxn"),
                ("move", "table.move"),
                ("sort", "table.sort"),
            ],
            &[],
            globals,
            line,
        )
    }

    fn define_string_library(&mut self, globals: &Place, line: u32) -> Result<(), ParseError> {
        self.define_library_entries(
            "string",
            &[
                ("len", "string.len"),
                ("byte", "string.byte"),
                ("char", "string.char"),
                ("sub", "string.sub"),
                ("rep", "string.rep"),
                ("reverse", "string.reverse"),
                ("lower", "string.lower"),
                ("upper", "string.upper"),
            ],
            &[],
            globals,
            line,
        )
    }

    fn define_math_library(&mut self, globals: &Place, line: u32) -> Result<(), ParseError> {
        self.define_library_entries(
            "math",
            &[
                ("abs", "math.abs"),
                ("floor", "math.floor"),
                ("ceil", "math.ceil"),
                ("sqrt", "math.sqrt"),
                ("sin", "math.sin"),
                ("cos", "math.cos"),
                ("tan", "math.tan"),
                ("asin", "math.asin"),
                ("acos", "math.acos"),
                ("atan", "math.atan"),
                ("atan2", "math.atan2"),
                ("exp", "math.exp"),
                ("log", "math.log"),
                ("log10", "math.log10"),
                ("pow", "math.pow"),
                ("fmod", "math.fmod"),
                ("modf", "math.modf"),
                ("frexp", "math.frexp"),
                ("ldexp", "math.ldexp"),
                ("deg", "math.deg"),
                ("rad", "math.rad"),
                ("min", "math.min"),
                ("max", "math.max"),
                ("sinh", "math.sinh"),
                ("cosh", "math.cosh"),
                ("tanh", "math.tanh"),
            ],
            &[("pi", std::f64::consts::PI), ("huge", f64::INFINITY)],
            globals,
            line,
        )
    }

    fn define_pairs_builtin(&mut self, globals: &Place, line: u32) -> Result<(), ParseError> {
        let next_key = self.fresh_place()?;
        let next_val = self.fresh_place()?;
        let k_stmt = self.store_bytes(&next_key, b"next".to_vec(), line)?;
        self.preamble.extend(k_stmt);
        let get_next = self.raw_get_field(globals, &next_key, &next_val, line)?;
        self.preamble.push(once(get_next, line));
        let env = self.alloc("$builtin_env_pairs")?;
        let created = self.host_call(call_runtime::ENV_NEW, Vec::new(), &[], line)?;
        self.preamble.push(CoreStmt::Let {
            index: env,
            declared_schema: Some(call_runtime::env_type()),
            expr: created,
            line,
        });
        let add = self.host_call(
            call_runtime::ENV_ADD,
            vec![var(env), int(0)],
            &[call_runtime::env_type(), TypeSchema::Int],
            line,
        )?;
        self.preamble.push(assign(self.discard, add, line));
        let store_cell = self.store_cell(env, 0, &next_val, line)?;
        self.preamble.extend(store_cell);
        let closure = self.builtin_closure("pairs", line)?;
        let published = self.host_call(
            call_runtime::PUBLISH,
            vec![closure, var(env)],
            &[TypeSchema::Unknown, call_runtime::env_type()],
            line,
        )?;
        let value = self.fresh_place()?;
        let installed = self.install(&value, published, line)?;
        self.preamble.extend(installed);
        let p_key = self.store_bytes(&next_key, b"pairs".to_vec(), line)?;
        self.preamble.extend(p_key);
        let set = self.raw_set_field(globals, &next_key, &value, line)?;
        self.preamble.push(once(set, line));
        let rel_val = self.release(value, line)?;
        self.preamble.extend(rel_val);
        let rel_next = self.release(next_val, line)?;
        self.preamble.extend(rel_next);
        let rel_key = self.release(next_key, line)?;
        self.preamble.extend(rel_key);
        let close = self.host_call(
            call_runtime::ENV_CLOSE,
            vec![var(env)],
            &[call_runtime::env_type()],
            line,
        )?;
        self.preamble.push(assign(self.discard, close, line));
        Ok(())
    }

    fn define_ipairs_builtin(&mut self, globals: &Place, line: u32) -> Result<(), ParseError> {
        let aux_env = self.alloc("$builtin_env_ipairs_aux")?;
        let created_aux_env = self.host_call(call_runtime::ENV_NEW, Vec::new(), &[], line)?;
        self.preamble.push(CoreStmt::Let {
            index: aux_env,
            declared_schema: Some(call_runtime::env_type()),
            expr: created_aux_env,
            line,
        });
        let aux_closure = self.builtin_closure("__ipairs_aux", line)?;
        let aux_published = self.host_call(
            call_runtime::PUBLISH,
            vec![aux_closure, var(aux_env)],
            &[TypeSchema::Unknown, call_runtime::env_type()],
            line,
        )?;
        let aux_val = self.fresh_place()?;
        let inst_aux = self.install(&aux_val, aux_published, line)?;
        self.preamble.extend(inst_aux);
        let close_aux_env = self.host_call(
            call_runtime::ENV_CLOSE,
            vec![var(aux_env)],
            &[call_runtime::env_type()],
            line,
        )?;
        self.preamble
            .push(assign(self.discard, close_aux_env, line));
        let env = self.alloc("$builtin_env_ipairs")?;
        let created = self.host_call(call_runtime::ENV_NEW, Vec::new(), &[], line)?;
        self.preamble.push(CoreStmt::Let {
            index: env,
            declared_schema: Some(call_runtime::env_type()),
            expr: created,
            line,
        });
        let add = self.host_call(
            call_runtime::ENV_ADD,
            vec![var(env), int(0)],
            &[call_runtime::env_type(), TypeSchema::Int],
            line,
        )?;
        self.preamble.push(assign(self.discard, add, line));
        let store_cell = self.store_cell(env, 0, &aux_val, line)?;
        self.preamble.extend(store_cell);
        let closure = self.builtin_closure("ipairs", line)?;
        let published = self.host_call(
            call_runtime::PUBLISH,
            vec![closure, var(env)],
            &[TypeSchema::Unknown, call_runtime::env_type()],
            line,
        )?;
        let value = self.fresh_place()?;
        let installed = self.install(&value, published, line)?;
        self.preamble.extend(installed);
        let key = self.fresh_place()?;
        let k_stmt = self.store_bytes(&key, b"ipairs".to_vec(), line)?;
        self.preamble.extend(k_stmt);
        let set = self.raw_set_field(globals, &key, &value, line)?;
        self.preamble.push(once(set, line));
        let rel_val = self.release(value, line)?;
        self.preamble.extend(rel_val);
        let rel_aux = self.release(aux_val, line)?;
        self.preamble.extend(rel_aux);
        let rel_key = self.release(key, line)?;
        self.preamble.extend(rel_key);
        let close = self.host_call(
            call_runtime::ENV_CLOSE,
            vec![var(env)],
            &[call_runtime::env_type()],
            line,
        )?;
        self.preamble.push(assign(self.discard, close, line));
        Ok(())
    }

    fn module_scope(&mut self) -> ModuleScope<'a> {
        ModuleScope {
            source: self.source,
            resolution: self.resolution,
            numbers: std::mem::take(&mut self.numbers),
            bindings: std::mem::take(&mut self.bindings),
            cell_map: std::mem::take(&mut self.cell_map),
            func_span: self.func_span,
            env_slot: self.env_slot.take(),
        }
    }

    fn restore_module_scope(&mut self, scope: ModuleScope<'a>) {
        self.source = scope.source;
        self.resolution = scope.resolution;
        self.numbers = scope.numbers;
        self.bindings = scope.bindings;
        self.cell_map = scope.cell_map;
        self.func_span = scope.func_span;
        self.env_slot = scope.env_slot;
    }

    fn frame_checkpoint(&self) -> ModuleFrameCheckpoint {
        ModuleFrameCheckpoint {
            preamble_len: self.preamble.len(),
            codes_len: self.codes.len(),
            frame_lets: self.frame_lets.clone(),
            transfer: self.transfer,
            exited: self.exited,
            discard: self.discard,
            loops: self.loops.clone(),
            dispatch_labels: self.dispatch_labels.clone(),
            live: self.live.clone(),
            scratch: self.scratch.clone(),
            open_owned: self.open_owned.clone(),
            function_id: self.function_id,
            outcome: self.outcome,
            arg_pack: self.arg_pack,
            param_count: self.param_count,
            chunk_env: self.chunk_env,
            dispatch_env: self.dispatch_env,
            call_dispatch: self.call_dispatch,
            stdlib_dispatch_code: self.stdlib_dispatch_code,
            globals: self.globals,
        }
    }

    /// Returns the lowering frame to the checkpoint. The builder's declarations
    /// are append-only, so an abandoned module keeps its declared indices while
    /// its transient statements, codes and ownership bookkeeping are dropped.
    fn restore_frame(&mut self, checkpoint: ModuleFrameCheckpoint) {
        self.preamble.truncate(checkpoint.preamble_len);
        self.codes.truncate(checkpoint.codes_len);
        self.frame_lets = checkpoint.frame_lets;
        self.transfer = checkpoint.transfer;
        self.exited = checkpoint.exited;
        self.discard = checkpoint.discard;
        self.loops = checkpoint.loops;
        self.dispatch_labels = checkpoint.dispatch_labels;
        self.live = checkpoint.live;
        self.scratch = checkpoint.scratch;
        self.open_owned = checkpoint.open_owned;
        self.function_id = checkpoint.function_id;
        self.outcome = checkpoint.outcome;
        self.arg_pack = checkpoint.arg_pack;
        self.param_count = checkpoint.param_count;
        self.chunk_env = checkpoint.chunk_env;
        self.dispatch_env = checkpoint.dispatch_env;
        self.call_dispatch = checkpoint.call_dispatch;
        self.stdlib_dispatch_code = checkpoint.stdlib_dispatch_code;
        self.globals = checkpoint.globals;
    }

    /// Keeps a valid Core function impl for a module body that failed to lower.
    /// The module table never publishes it, so the empty completion is
    /// unreachable guest code, not a fallback interpreter.
    fn abandon_module_code(&mut self, index: u16, _seq: u32, line: u32) -> Result<(), ParseError> {
        let env = self.alloc_role(FrameRoleSlot::CodeEnv)?;
        let pack = self.alloc_role(FrameRoleSlot::CodePack)?;
        let empty = self.host_call(call_runtime::OK_EMPTY, Vec::new(), &[], line)?;
        self.codes.push(ScriptCode {
            index,
            params: vec![env, pack],
            stmts: Vec::new(),
            body_expr: empty,
            line,
        });
        Ok(())
    }

    fn record_module_failure(
        &mut self,
        failures: &Place,
        key: &Place,
        detail: &Place,
        rel: &str,
        message: &str,
        line: u32,
    ) -> Result<(), ParseError> {
        let key_stmts = self.store_bytes(key, rel.as_bytes().to_vec(), line)?;
        self.preamble.extend(key_stmts);
        let detail_stmts = self.store_bytes(detail, message.as_bytes().to_vec(), line)?;
        self.preamble.extend(detail_stmts);
        let set_stmts = self.raw_set_field(failures, key, detail, line)?;
        self.preamble.push(once(set_stmts, line));
        #[cfg(test)]
        {
            self.last_catalog_deferred_failures
                .push((rel.to_string(), message.to_string()));
        }
        Ok(())
    }

    /// Classifies one module body without touching the entry lowering state and
    /// reports how many lowering locals it needs. The probe shares the parent's
    /// resolved-host-call cache and discards its own builder, so an unsupported
    /// or oversized module never pollutes the entry program and never aborts it.
    fn probe_module_cost(
        source: &str,
        unit: &AnalyzedLuaUnit<'_>,
        numbers: Arc<NumberPlan>,
        catalog: Arc<HostApiCatalog>,
        table_catalog: Arc<HostApiCatalog>,
        call_catalog: Arc<HostApiCatalog>,
        shared_calls: &mut Vec<(&'static str, Vec<TypeSchema>, ResolvedHostCall)>,
    ) -> Result<usize, ParseError> {
        let mut probe = Lowerer::new(
            source,
            unit.resolution(),
            catalog,
            table_catalog,
            call_catalog,
        )?;
        std::mem::swap(&mut probe.resolved_calls, shared_calls);
        let result = (|| {
            probe.bindings = vec![None; unit.resolution().bindings.len()];
            probe.numbers = numbers;
            probe.cell_map = span_cell_plan(unit.resolution(), unit.chunk());
            probe.func_span = unit.chunk().span;
            probe.env_slot = None;
            let synthetic = ast::FuncBody {
                span: unit.chunk().span,
                params: Vec::new(),
                vararg: true,
                self_param: false,
                body: unit.chunk().body.clone(),
            };
            let dest = probe.fresh_place()?;
            // The probe discards its IR, so any local stands in for the entry
            // globals slot that `seal_env` links into every child environment.
            probe.globals = Some(dest.slot);
            let published = probe.publish_function(&synthetic, &dest, 1);
            published?;
            Ok::<usize, ParseError>(probe.local_total)
        })();
        std::mem::swap(&mut probe.resolved_calls, shared_calls);
        result
    }

    /// Builds the two compile-time module tables: successful loader closures and
    /// deferred per-entry load failures. A failure entry is metadata for the
    /// ordinary `require` path and never aborts entry compilation.
    fn build_require_tables(
        &mut self,
        modules: &'a [PreparedModule<'a>],
        exclusions: &[ScanExclusion],
    ) -> Result<(Place, Place), ParseError> {
        let line = 1;
        let mods = self.fresh_place()?;
        let created = self.host_call(table_runtime::NEW, Vec::new(), &[], line)?;
        let inst = self.install(&mods, created, line)?;
        self.preamble.extend(inst);
        let failures = self.fresh_place()?;
        let created_failures = self.host_call(table_runtime::NEW, Vec::new(), &[], line)?;
        let inst_failures = self.install(&failures, created_failures, line)?;
        self.preamble.extend(inst_failures);
        let key = self.fresh_place()?;
        let mod_fn = self.fresh_place()?;
        let detail = self.fresh_place()?;
        #[cfg(test)]
        {
            self.last_catalog_pre_local_total = self.local_total;
        }
        let mut over_budget: Option<String> = None;
        for module in modules {
            if let Some(message) = &module.failure {
                self.record_module_failure(&failures, &key, &detail, module.rel, message, line)?;
                continue;
            }
            let Some(unit) = module.unit.as_ref() else {
                continue;
            };
            if let Some(message) = &over_budget {
                let detail_text = message.clone();
                self.record_module_failure(
                    &failures,
                    &key,
                    &detail,
                    module.rel,
                    &detail_text,
                    line,
                )?;
                continue;
            }
            let numbers = Arc::new(NumberPlan::analyze(unit.chunk(), unit.resolution()));
            let catalog = Arc::clone(&self.catalog);
            let table_catalog = Arc::clone(&self.table_catalog);
            let call_catalog = Arc::clone(&self.call_catalog);
            match Self::probe_module_cost(
                module.source,
                unit,
                Arc::clone(&numbers),
                catalog,
                table_catalog,
                call_catalog,
                &mut self.resolved_calls,
            ) {
                Err(error) => {
                    let message = format!("line {}: {}", error.line, error.message);
                    self.record_module_failure(
                        &failures, &key, &detail, module.rel, &message, line,
                    )?;
                    continue;
                }
                Ok(cost) => {
                    let checked = self.local_total.saturating_add(cost);
                    #[cfg(test)]
                    {
                        if checked > self.last_catalog_peak_checked_local_total {
                            self.last_catalog_peak_checked_local_total = checked;
                        }
                    }
                    if checked > MODULE_LOCAL_BUDGET {
                        let message = format!(
                            "module catalog local budget exhausted: the entry program already uses {} lowering locals, this module needs {cost}, and the catalog budget is {MODULE_LOCAL_BUDGET}",
                            self.local_total
                        );
                        self.record_module_failure(
                            &failures, &key, &detail, module.rel, &message, line,
                        )?;
                        over_budget = Some(message);
                        continue;
                    }
                }
            }
            let checkpoint = self.frame_checkpoint();
            let scope = self.module_scope();
            let seq_before = self.code_seq;
            self.bindings = vec![None; unit.resolution().bindings.len()];
            self.cell_map = span_cell_plan(unit.resolution(), unit.chunk());
            self.source = module.source;
            self.resolution = unit.resolution();
            self.numbers = numbers;
            self.func_span = unit.chunk().span;
            self.env_slot = None;
            let synthetic = ast::FuncBody {
                span: unit.chunk().span,
                params: Vec::new(),
                vararg: true,
                self_param: false,
                body: unit.chunk().body.clone(),
            };
            let published = self.publish_function(&synthetic, &mod_fn, line);
            let published = match published {
                Ok(statements) => statements,
                Err(error) => {
                    self.restore_module_scope(scope);
                    self.restore_frame(checkpoint);
                    if self.code_seq > seq_before {
                        let seq = seq_before.saturating_add(1);
                        let name = format!("$lua_code_{seq}");
                        if let Some(index) = self.builder.function_index(&name) {
                            if !self.codes.iter().any(|code| code.index == index) {
                                self.abandon_module_code(index, seq, line)?;
                            }
                        }
                    }
                    let message = format!("line {}: {}", error.line, error.message);
                    self.record_module_failure(
                        &failures, &key, &detail, module.rel, &message, line,
                    )?;
                    continue;
                }
            };
            self.restore_module_scope(scope);
            self.preamble.extend(published);
            if self.local_total > MODULE_LOCAL_BUDGET {
                over_budget = Some(format!(
                    "module catalog local budget exhausted: the entry program already uses {} lowering locals (budget {MODULE_LOCAL_BUDGET})",
                    self.local_total
                ));
            }
            let k_stmts = self.store_bytes(&key, module.rel.as_bytes().to_vec(), line)?;
            self.preamble.extend(k_stmts);
            let set_stmts = self.raw_set_field(&mods, &key, &mod_fn, line)?;
            self.preamble.push(once(set_stmts, line));
            #[cfg(test)]
            {
                self.last_catalog_retained_modules
                    .push(module.rel.to_string());
            }
        }
        if !exclusions.is_empty() {
            let encoded = encode_scan_exclusions(exclusions);
            let k_stmts =
                self.store_bytes(&key, stdlib_runtime::SCAN_EXCLUSIONS_KEY.to_vec(), line)?;
            self.preamble.extend(k_stmts);
            let d_stmts = self.store_bytes(&detail, encoded, line)?;
            self.preamble.extend(d_stmts);
            let set_stmts = self.raw_set_field(&failures, &key, &detail, line)?;
            self.preamble.push(once(set_stmts, line));
        }
        let rel_fn = self.release(mod_fn, line)?;
        self.preamble.extend(rel_fn);
        let rel_key = self.release(key, line)?;
        self.preamble.extend(rel_key);
        let rel_detail = self.release(detail, line)?;
        self.preamble.extend(rel_detail);
        #[cfg(test)]
        {
            self.last_catalog_post_local_total = self.local_total;
            self.last_catalog_over_budget = over_budget.is_some();
        }
        Ok((mods, failures))
    }

    fn define_package_and_require(
        &mut self,
        globals: &Place,
        modules_tbl: &Place,
        failures_tbl: &Place,
        line: u32,
    ) -> Result<(), ParseError> {
        let pkg = self.fresh_place()?;
        let loaded = self.fresh_place()?;
        let preload = self.fresh_place()?;
        let path_val = self.fresh_place()?;
        let key = self.fresh_place()?;

        let new_pkg = self.host_call(table_runtime::NEW, Vec::new(), &[], line)?;
        let inst_pkg = self.install(&pkg, new_pkg, line)?;
        self.preamble.extend(inst_pkg);

        let new_loaded = self.host_call(table_runtime::NEW, Vec::new(), &[], line)?;
        let inst_loaded = self.install(&loaded, new_loaded, line)?;
        self.preamble.extend(inst_loaded);

        let new_preload = self.host_call(table_runtime::NEW, Vec::new(), &[], line)?;
        let inst_preload = self.install(&preload, new_preload, line)?;
        self.preamble.extend(inst_preload);

        let path_stmts = self.store_bytes(&path_val, b"./?.lua;./?/init.lua".to_vec(), line)?;
        self.preamble.extend(path_stmts);

        let k_loaded = self.store_bytes(&key, b"loaded".to_vec(), line)?;
        self.preamble.extend(k_loaded);
        let s_loaded = self.raw_set_field(&pkg, &key, &loaded, line)?;
        self.preamble.push(once(s_loaded, line));

        let k_preload = self.store_bytes(&key, b"preload".to_vec(), line)?;
        self.preamble.extend(k_preload);
        let s_preload = self.raw_set_field(&pkg, &key, &preload, line)?;
        self.preamble.push(once(s_preload, line));

        let k_path = self.store_bytes(&key, b"path".to_vec(), line)?;
        self.preamble.extend(k_path);
        let s_path = self.raw_set_field(&pkg, &key, &path_val, line)?;
        self.preamble.push(once(s_path, line));

        let k_pkg = self.store_bytes(&key, b"package".to_vec(), line)?;
        self.preamble.extend(k_pkg);
        let s_pkg = self.raw_set_field(globals, &key, &pkg, line)?;
        self.preamble.push(once(s_pkg, line));

        let env = self.alloc("$builtin_env_require")?;
        let created = self.host_call(call_runtime::ENV_NEW, Vec::new(), &[], line)?;
        self.preamble.push(CoreStmt::Let {
            index: env,
            declared_schema: Some(call_runtime::env_type()),
            expr: created,
            line,
        });
        for cell_idx in [0i64, 1i64, 2i64] {
            let add = self.host_call(
                call_runtime::ENV_ADD,
                vec![var(env), int(cell_idx)],
                &[call_runtime::env_type(), TypeSchema::Int],
                line,
            )?;
            self.preamble.push(assign(self.discard, add, line));
        }
        let store_pkg = self.store_cell(env, 0, &pkg, line)?;
        self.preamble.extend(store_pkg);
        let store_mods = self.store_cell(env, 1, modules_tbl, line)?;
        self.preamble.extend(store_mods);
        let store_failures = self.store_cell(env, 2, failures_tbl, line)?;
        self.preamble.extend(store_failures);

        let closure = self.builtin_closure("require", line)?;
        let published = self.host_call(
            call_runtime::PUBLISH,
            vec![closure, var(env)],
            &[TypeSchema::Unknown, call_runtime::env_type()],
            line,
        )?;
        let req_val = self.fresh_place()?;
        let inst_req = self.install(&req_val, published, line)?;
        self.preamble.extend(inst_req);

        let k_req = self.store_bytes(&key, b"require".to_vec(), line)?;
        self.preamble.extend(k_req);
        let s_req = self.raw_set_field(globals, &key, &req_val, line)?;
        self.preamble.push(once(s_req, line));

        for place in [req_val, key, path_val, preload, loaded, pkg] {
            let rel = self.release(place, line)?;
            self.preamble.extend(rel);
        }
        let close = self.host_call(
            call_runtime::ENV_CLOSE,
            vec![var(env)],
            &[call_runtime::env_type()],
            line,
        )?;
        self.preamble.push(assign(self.discard, close, line));
        Ok(())
    }

    fn builtin_closure(&mut self, kind: &str, line: u32) -> Result<CoreExpr, ParseError> {
        let (index, _seq, env, pack) = self.reserve_code(line)?;
        let discard = self.alloc_role(FrameRoleSlot::CodeDiscard)?;
        let outcome = self.alloc_role(FrameRoleSlot::CodeOutcome)?;
        let empty = self.host_call(call_runtime::OK_EMPTY, Vec::new(), &[], line)?;
        let pin_env = self.host_call(
            call_runtime::ENV_PIN,
            vec![var(env)],
            &[call_runtime::env_type()],
            line,
        )?;
        let pin_pack = self.host_call(
            call_runtime::PACK_PIN,
            vec![var(pack)],
            &[call_runtime::pack_type()],
            line,
        )?;
        let mut stmts = vec![
            CoreStmt::Let {
                index: discard,
                declared_schema: Some(TypeSchema::Null),
                expr: CoreExpr::Null,
                line,
            },
            assign(discard, pin_env, line),
            assign(discard, pin_pack, line),
            CoreStmt::Let {
                index: outcome,
                declared_schema: Some(call_runtime::completion_type()),
                expr: empty,
                line,
            },
        ];
        stmts.extend(match kind {
            "error" => self.error_builtin_body(pack, discard, outcome, line)?,
            "assert" => self.assert_builtin_body(pack, discard, outcome, line)?,
            "select" => self.select_builtin_body(pack, discard, outcome, line)?,
            "type" => self.type_builtin_body(pack, discard, outcome, line)?,
            "setmetatable" => self.pack_completion_builtin(
                call_runtime::GUEST_SET_META,
                pack,
                discard,
                outcome,
                line,
            )?,
            "getmetatable" => self.pack_completion_builtin(
                call_runtime::GUEST_GET_META,
                pack,
                discard,
                outcome,
                line,
            )?,
            "collectgarbage" => self.collectgarbage_builtin_body(pack, discard, outcome, line)?,
            "pcall" => self.pcall_builtin_body(pack, discard, outcome, line)?,
            "xpcall" => self.xpcall_builtin_body(pack, discard, outcome, line)?,
            "rawget" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_RAWGET, pack, discard, outcome, line)?
            }
            "__host_new_userdata" => self.stdlib_op_builtin(
                stdlib_runtime::OP_TEST_NEW_USERDATA,
                pack,
                discard,
                outcome,
                line,
            )?,
            "__host_record_close" => self.stdlib_op_builtin(
                stdlib_runtime::OP_TEST_RECORD_CLOSE,
                pack,
                discard,
                outcome,
                line,
            )?,
            "rawset" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_RAWSET, pack, discard, outcome, line)?
            }
            "rawequal" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_RAWEQUAL, pack, discard, outcome, line)?
            }
            "rawlen" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_RAWLEN, pack, discard, outcome, line)?
            }
            "tonumber" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_TONUMBER, pack, discard, outcome, line)?
            }
            "tostring" => self.tostring_builtin_body(pack, discard, outcome, line)?,
            "next" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_NEXT, pack, discard, outcome, line)?
            }
            "__ipairs_aux" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_IPAIRS_AUX, pack, discard, outcome, line)?
            }
            "pairs" => self.pairs_builtin_body(env, pack, discard, outcome, line)?,
            "ipairs" => self.ipairs_builtin_body(env, pack, discard, outcome, line)?,
            "require" => self.require_builtin_body(env, pack, discard, outcome, line)?,
            "unpack" | "table.unpack" => self.stdlib_op_builtin(
                stdlib_runtime::OP_TABLE_UNPACK,
                pack,
                discard,
                outcome,
                line,
            )?,
            "table.concat" => self.stdlib_op_builtin(
                stdlib_runtime::OP_TABLE_CONCAT,
                pack,
                discard,
                outcome,
                line,
            )?,
            "table.pack" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_TABLE_PACK, pack, discard, outcome, line)?
            }
            "table.insert" => self.stdlib_op_builtin(
                stdlib_runtime::OP_TABLE_INSERT,
                pack,
                discard,
                outcome,
                line,
            )?,
            "table.remove" => self.stdlib_op_builtin(
                stdlib_runtime::OP_TABLE_REMOVE,
                pack,
                discard,
                outcome,
                line,
            )?,
            "table.maxn" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_TABLE_MAXN, pack, discard, outcome, line)?
            }
            "table.move" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_TABLE_MOVE, pack, discard, outcome, line)?
            }
            "__lt_compare" => self.lt_compare_body(pack, discard, outcome, line)?,
            "table.sort" => self.table_sort_builtin_body(env, pack, discard, outcome, line)?,
            "string.len" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_STRING_LEN, pack, discard, outcome, line)?
            }
            "string.byte" => self.stdlib_op_builtin(
                stdlib_runtime::OP_STRING_BYTE,
                pack,
                discard,
                outcome,
                line,
            )?,
            "string.char" => self.stdlib_op_builtin(
                stdlib_runtime::OP_STRING_CHAR,
                pack,
                discard,
                outcome,
                line,
            )?,
            "string.sub" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_STRING_SUB, pack, discard, outcome, line)?
            }
            "string.rep" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_STRING_REP, pack, discard, outcome, line)?
            }
            "string.reverse" => self.stdlib_op_builtin(
                stdlib_runtime::OP_STRING_REVERSE,
                pack,
                discard,
                outcome,
                line,
            )?,
            "string.lower" => self.stdlib_op_builtin(
                stdlib_runtime::OP_STRING_LOWER,
                pack,
                discard,
                outcome,
                line,
            )?,
            "string.upper" => self.stdlib_op_builtin(
                stdlib_runtime::OP_STRING_UPPER,
                pack,
                discard,
                outcome,
                line,
            )?,
            "math.abs" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_ABS, pack, discard, outcome, line)?
            }
            "math.floor" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_FLOOR, pack, discard, outcome, line)?
            }
            "math.ceil" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_CEIL, pack, discard, outcome, line)?
            }
            "math.sqrt" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_SQRT, pack, discard, outcome, line)?
            }
            "math.sin" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_SIN, pack, discard, outcome, line)?
            }
            "math.cos" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_COS, pack, discard, outcome, line)?
            }
            "math.tan" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_TAN, pack, discard, outcome, line)?
            }
            "math.asin" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_ASIN, pack, discard, outcome, line)?
            }
            "math.acos" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_ACOS, pack, discard, outcome, line)?
            }
            "math.atan" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_ATAN, pack, discard, outcome, line)?
            }
            "math.atan2" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_ATAN2, pack, discard, outcome, line)?
            }
            "math.exp" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_EXP, pack, discard, outcome, line)?
            }
            "math.log" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_LOG, pack, discard, outcome, line)?
            }
            "math.log10" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_LOG10, pack, discard, outcome, line)?
            }
            "math.pow" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_POW, pack, discard, outcome, line)?
            }
            "math.fmod" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_FMOD, pack, discard, outcome, line)?
            }
            "math.modf" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_MODF, pack, discard, outcome, line)?
            }
            "math.frexp" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_FREXP, pack, discard, outcome, line)?
            }
            "math.ldexp" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_LDEXP, pack, discard, outcome, line)?
            }
            "math.deg" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_DEG, pack, discard, outcome, line)?
            }
            "math.rad" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_RAD, pack, discard, outcome, line)?
            }
            "math.min" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_MIN, pack, discard, outcome, line)?
            }
            "math.max" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_MAX, pack, discard, outcome, line)?
            }
            "math.sinh" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_SINH, pack, discard, outcome, line)?
            }
            "math.cosh" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_COSH, pack, discard, outcome, line)?
            }
            "math.tanh" => {
                self.stdlib_op_builtin(stdlib_runtime::OP_MATH_TANH, pack, discard, outcome, line)?
            }
            other => {
                return Err(ParseError::at_line(
                    line as usize,
                    format!("unknown lua builtin {other}"),
                ));
            }
        });
        self.codes.push(ScriptCode {
            index,
            params: vec![env, pack],
            stmts,
            body_expr: var(outcome),
            line,
        });
        Ok(CoreExpr::FunctionRef(index, Vec::new()))
    }

    fn error_builtin_body(
        &mut self,
        pack: LocalSlot,
        discard: LocalSlot,
        outcome: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let value = self.alloc_role(FrameRoleSlot::FrameValue(0))?;
        let mut out = self.pack_get_value(pack, value, 0, line)?;
        let failed = self.host_call(
            call_runtime::FAIL_ONE,
            vec![var(value)],
            &[value_schema()],
            line,
        )?;
        out.extend(self.swap_completion(discard, outcome, failed, line)?);
        out.extend(self.close_value_stmt(discard, value, line)?);
        Ok(out)
    }

    fn assert_builtin_body(
        &mut self,
        pack: LocalSlot,
        discard: LocalSlot,
        outcome: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let value = self.alloc_role(FrameRoleSlot::FrameValue(0))?;
        let message = self.alloc_role(FrameRoleSlot::FrameValue(1))?;
        let mut out = self.pack_get_value(pack, value, 0, line)?;
        let bytes = self.host_call(
            value_carrier::BYTES,
            vec![CoreExpr::Bytes(b"assertion failed!".to_vec())],
            &[TypeSchema::Bytes],
            line,
        )?;
        out.push(self.let_typed(message, value_schema(), bytes, line));
        let cond = self.host_call(
            value_carrier::TRUTHY,
            vec![var(value)],
            &[value_schema()],
            line,
        )?;
        let ok = self.host_call(
            call_runtime::OK_ONE,
            vec![var(value)],
            &[value_schema()],
            line,
        )?;
        let failed = self.host_call(
            call_runtime::FAIL_ONE,
            vec![var(message)],
            &[value_schema()],
            line,
        )?;
        out.push(CoreStmt::IfElse {
            condition: cond,
            then_branch: self.swap_completion(discard, outcome, ok, line)?,
            else_branch: self.swap_completion(discard, outcome, failed, line)?,
            line,
        });
        out.extend(self.close_value_stmt(discard, value, line)?);
        out.extend(self.close_value_stmt(discard, message, line)?);
        Ok(out)
    }

    fn select_builtin_body(
        &mut self,
        pack: LocalSlot,
        discard: LocalSlot,
        outcome: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let selected = self.host_call(
            call_runtime::SELECT,
            vec![var(pack)],
            &[call_runtime::pack_type()],
            line,
        )?;
        self.swap_completion(discard, outcome, selected, line)
    }

    fn collectgarbage_builtin_body(
        &mut self,
        pack: LocalSlot,
        discard: LocalSlot,
        outcome: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let mut out = self.pack_completion_builtin(
            call_runtime::GUEST_COLLECT,
            pack,
            discard,
            outcome,
            line,
        )?;
        let fin_callee = self.alloc_role(FrameRoleSlot::FrameValue(0))?;
        let fin_loaded = self.alloc_role(FrameRoleSlot::HelperLoaded)?;
        let fin_env = self.alloc_role(FrameRoleSlot::FrameEnv(0))?;
        let fin_pack = self.alloc_role(FrameRoleSlot::FramePack(0))?;
        let fin_res = self.alloc_role(FrameRoleSlot::FrameCompletion(0))?;
        let next_expr = self.host_call(call_runtime::FINALIZER_NEXT, Vec::new(), &[], line)?;
        let is_nil = self.host_call(
            call_runtime::IS_NIL,
            vec![var(fin_callee)],
            &[value_schema()],
            line,
        )?;
        let mut stop_branch = self.close_value_stmt(discard, fin_callee, line)?;
        stop_branch.push(CoreStmt::Break { line });

        let loaded_expr = self.host_call(
            call_runtime::LOAD,
            vec![var(fin_callee)],
            &[value_schema()],
            line,
        )?;
        let env_expr = self.host_call(
            call_runtime::ENV_OF,
            vec![var(fin_callee)],
            &[value_schema()],
            line,
        )?;
        let pack_expr = self.host_call(call_runtime::FINALIZER_PACK, Vec::new(), &[], line)?;
        let done_expr = self.host_call(
            call_runtime::FINALIZER_DONE,
            vec![var(fin_res)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let mut run_branch = vec![
            self.let_typed(fin_loaded, TypeSchema::Unknown, loaded_expr, line),
            self.let_typed(fin_env, call_runtime::env_type(), env_expr, line),
            self.let_typed(fin_pack, call_runtime::pack_type(), pack_expr, line),
            self.let_typed(
                fin_res,
                call_runtime::completion_type(),
                CoreExpr::LocalCall(
                    fin_loaded,
                    Vec::new(),
                    vec![var(fin_env), var(fin_pack)],
                    None,
                ),
                line,
            ),
            assign(discard, done_expr, line),
        ];
        let close_env = self.host_call(
            call_runtime::ENV_CLOSE,
            vec![var(fin_env)],
            &[call_runtime::env_type()],
            line,
        )?;
        run_branch.push(assign(discard, close_env, line));
        run_branch.extend(self.close_value_stmt(discard, fin_callee, line)?);

        let loop_body = vec![
            self.let_typed(fin_callee, value_schema(), next_expr, line),
            CoreStmt::IfElse {
                condition: is_nil,
                then_branch: stop_branch,
                else_branch: run_branch,
                line,
            },
        ];
        let outcome_ok = self.host_call(
            call_runtime::IS_OK,
            vec![var(outcome)],
            &[call_runtime::completion_type()],
            line,
        )?;
        out.push(CoreStmt::IfElse {
            condition: outcome_ok,
            then_branch: vec![CoreStmt::While {
                condition: CoreExpr::Bool(true),
                body: loop_body,
                line,
            }],
            else_branch: Vec::new(),
            line,
        });
        Ok(out)
    }

    fn type_builtin_body(
        &mut self,
        pack: LocalSlot,
        discard: LocalSlot,
        outcome: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let arg = self.alloc_role(FrameRoleSlot::FrameValue(0))?;
        let mut out = self.pack_get_value(pack, arg, 0, line)?;
        let named = self.host_call(
            call_runtime::TYPE_NAME,
            vec![var(arg)],
            &[value_schema()],
            line,
        )?;
        let named_slot = self.alloc_role(FrameRoleSlot::FrameValue(1))?;
        out.push(self.let_typed(named_slot, value_schema(), named, line));
        let ok = self.host_call(
            call_runtime::OK_ONE,
            vec![var(named_slot)],
            &[value_schema()],
            line,
        )?;
        out.extend(self.swap_completion(discard, outcome, ok, line)?);
        out.extend(self.close_value_stmt(discard, arg, line)?);
        out.extend(self.close_value_stmt(discard, named_slot, line)?);
        Ok(out)
    }

    /// Calls one guest comparison callback with two arguments and writes its
    /// boolean result into `outcome` (with `negate` applied). Every local is
    /// declared inside the emitted body so this works inside shared prototypes,
    /// not only in full function frames.
    fn meta_compare_result(
        &mut self,
        method: LocalSlot,
        lhs: LocalSlot,
        rhs: LocalSlot,
        negate: LocalSlot,
        dest: Option<&Place>,
        error_exit: CompareErrorExit,
        discard: LocalSlot,
        outcome: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let label = self.alloc("$meta_cmp_label")?;
        let resolve_c = self.alloc("$meta_cmp_resolve")?;
        let resolved = self.alloc("$meta_cmp_resolved")?;
        let loaded = self.alloc("$meta_cmp_loaded")?;
        let call_env = self.alloc("$meta_cmp_env")?;
        let args = self.alloc("$meta_cmp_args")?;
        let call_c = self.alloc("$meta_cmp_call")?;
        let value = self.alloc("$meta_cmp_value")?;
        let predicate = self.alloc("$meta_cmp_pred")?;
        let negated = self.alloc("$meta_cmp_neg")?;
        let mut out = self.store_nil_slot(label, line)?;
        let resolved_raw = self.host_call(
            call_runtime::RESOLVE_GUEST,
            vec![var(method), var(label)],
            &[value_schema(), value_schema()],
            line,
        )?;
        out.push(self.let_typed(
            resolve_c,
            call_runtime::completion_type(),
            resolved_raw,
            line,
        ));
        let resolved_ok = self.host_call(
            call_runtime::IS_OK,
            vec![var(resolve_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let first_resolved = self.host_call(
            call_runtime::FIRST,
            vec![var(resolve_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let mut then_branch = vec![self.let_typed(resolved, value_schema(), first_resolved, line)];
        then_branch.extend(self.close_completion_stmt(discard, resolve_c, line)?);
        let loaded_expr = self.host_call(
            call_runtime::LOAD,
            vec![var(resolved)],
            &[value_schema()],
            line,
        )?;
        then_branch.push(self.let_typed(loaded, TypeSchema::Unknown, loaded_expr, line));
        let env_expr = self.host_call(
            call_runtime::ENV_OF,
            vec![var(resolved)],
            &[value_schema()],
            line,
        )?;
        then_branch.push(self.let_typed(call_env, call_runtime::env_type(), env_expr, line));
        let new_pack = self.host_call(call_runtime::PACK_NEW, Vec::new(), &[], line)?;
        then_branch.push(self.let_typed(args, call_runtime::pack_type(), new_pack, line));
        for arg in [lhs, rhs] {
            let push = self.host_call(
                call_runtime::PACK_PUSH,
                vec![var(args), var(arg)],
                &[call_runtime::pack_type(), value_schema()],
                line,
            )?;
            then_branch.push(assign(discard, push, line));
        }
        let push_recv = self.host_call(
            call_runtime::PUSH_RECEIVER,
            vec![var(args), var(method)],
            &[call_runtime::pack_type(), value_schema()],
            line,
        )?;
        then_branch.push(assign(discard, push_recv, line));
        then_branch.push(CoreStmt::Let {
            index: call_c,
            declared_schema: Some(call_runtime::completion_type()),
            expr: CoreExpr::LocalCall(loaded, Vec::new(), vec![var(call_env), var(args)], None),
            line,
        });
        then_branch.extend(self.close_env_stmt(discard, call_env, line)?);
        then_branch.extend(self.close_pack_stmt(discard, args, line)?);
        then_branch.extend(self.close_value_stmt(discard, resolved, line)?);
        let call_ok = self.host_call(
            call_runtime::IS_OK,
            vec![var(call_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let first_value = self.host_call(
            call_runtime::FIRST,
            vec![var(call_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let mut ok_branch = vec![self.let_typed(value, value_schema(), first_value, line)];
        ok_branch.extend(self.close_completion_stmt(discard, call_c, line)?);
        let truthy = self.host_call(
            value_carrier::TRUTHY,
            vec![var(value)],
            &[value_schema()],
            line,
        )?;
        let bool_value =
            self.host_call(value_carrier::BOOL, vec![truthy], &[TypeSchema::Bool], line)?;
        ok_branch.push(self.let_typed(predicate, value_schema(), bool_value, line));
        let not_expr = self.host_call(
            value_carrier::NOT,
            vec![var(predicate)],
            &[value_schema()],
            line,
        )?;
        let mut flip_branch = vec![self.let_typed(negated, value_schema(), not_expr, line)];
        let mut keep_branch;
        match dest {
            Some(dest) => {
                flip_branch.extend(self.copy(&Place { slot: negated }, dest, line)?);
                flip_branch.extend(self.close_value_stmt(discard, negated, line)?);
                keep_branch = self.copy(&Place { slot: predicate }, dest, line)?;
                keep_branch.extend(self.close_value_stmt(discard, predicate, line)?);
            }
            None => {
                let keep = self.host_call(
                    call_runtime::OK_ONE,
                    vec![var(predicate)],
                    &[value_schema()],
                    line,
                )?;
                let flip = self.host_call(
                    call_runtime::OK_ONE,
                    vec![var(negated)],
                    &[value_schema()],
                    line,
                )?;
                flip_branch.extend(self.swap_completion(discard, outcome, flip, line)?);
                flip_branch.extend(self.close_value_stmt(discard, negated, line)?);
                keep_branch = self.swap_completion(discard, outcome, keep, line)?;
                keep_branch.extend(self.close_value_stmt(discard, predicate, line)?);
            }
        }
        let negate_truth = self.host_call(
            value_carrier::TRUTHY,
            vec![var(negate)],
            &[value_schema()],
            line,
        )?;
        ok_branch.push(CoreStmt::IfElse {
            condition: negate_truth,
            then_branch: flip_branch,
            else_branch: keep_branch,
            line,
        });
        ok_branch.extend(self.close_value_stmt(discard, value, line)?);
        let err_branch = self.compare_fault(call_c, error_exit, discard, outcome, line)?;
        then_branch.push(CoreStmt::IfElse {
            condition: call_ok,
            then_branch: ok_branch,
            else_branch: err_branch,
            line,
        });
        let else_branch = self.compare_fault(resolve_c, error_exit, discard, outcome, line)?;
        out.push(CoreStmt::IfElse {
            condition: resolved_ok,
            then_branch,
            else_branch,
            line,
        });
        out.extend(self.close_value_stmt(discard, label, line)?);
        Ok(out)
    }

    fn compare_fault(
        &mut self,
        completion: LocalSlot,
        error_exit: CompareErrorExit,
        discard: LocalSlot,
        outcome: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        match error_exit {
            CompareErrorExit::Propagate => self.propagate(completion, line),
            CompareErrorExit::Outcome => {
                self.swap_completion(discard, outcome, var(completion), line)
            }
        }
    }

    /// Shared `<` comparator closure used by default `table.sort`.
    ///
    /// The body performs the ordinary `<` comparison through `GUEST_BIN`, so the
    /// applicable `__lt` callback is invoked as an ordinary guest call and its
    /// error completion keeps the original message. `<=` fallback negation is
    /// carried by the host result (`negate`).
    fn lt_compare_body(
        &mut self,
        pack: LocalSlot,
        discard: LocalSlot,
        outcome: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let left = self.alloc("$lt_left")?;
        let right = self.alloc("$lt_right")?;
        let mut out = self.pack_get_value(pack, left, 0, line)?;
        out.extend(self.pack_get_value(pack, right, 1, line)?);
        let call = self.host_call(
            call_runtime::GUEST_BIN,
            vec![int(14), var(left), var(right)],
            &[TypeSchema::Int, value_schema(), value_schema()],
            line,
        )?;
        let compare_c = self.alloc("$lt_compare")?;
        out.push(self.let_typed(compare_c, call_runtime::completion_type(), call, line));
        let ok = self.host_call(
            call_runtime::IS_OK,
            vec![var(compare_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let clen = self.host_call(
            call_runtime::COMPLETION_LEN,
            vec![var(compare_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let direct = self.swap_completion(discard, outcome, var(compare_c), line)?;
        let method = self.alloc("$lt_method")?;
        let lhs = self.alloc("$lt_lhs")?;
        let rhs = self.alloc("$lt_rhs")?;
        let negate = self.alloc("$lt_negate")?;
        let raw_method = self.host_call(
            call_runtime::COMPLETION_AT,
            vec![var(compare_c), int(0)],
            &[call_runtime::completion_type(), TypeSchema::Int],
            line,
        )?;
        let raw_lhs = self.host_call(
            call_runtime::COMPLETION_AT,
            vec![var(compare_c), int(1)],
            &[call_runtime::completion_type(), TypeSchema::Int],
            line,
        )?;
        let raw_rhs = self.host_call(
            call_runtime::COMPLETION_AT,
            vec![var(compare_c), int(2)],
            &[call_runtime::completion_type(), TypeSchema::Int],
            line,
        )?;
        let raw_negate = self.host_call(
            call_runtime::COMPLETION_AT,
            vec![var(compare_c), int(3)],
            &[call_runtime::completion_type(), TypeSchema::Int],
            line,
        )?;
        let mut meta = vec![
            self.let_typed(method, value_schema(), raw_method, line),
            self.let_typed(lhs, value_schema(), raw_lhs, line),
            self.let_typed(rhs, value_schema(), raw_rhs, line),
            self.let_typed(negate, value_schema(), raw_negate, line),
        ];
        let close = self.host_call(
            call_runtime::COMPLETION_CLOSE,
            vec![var(compare_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        meta.push(assign(discard, close, line));
        let negate_slot = negate;
        meta.extend(self.meta_compare_result(
            method,
            lhs,
            rhs,
            negate_slot,
            None,
            CompareErrorExit::Outcome,
            discard,
            outcome,
            line,
        )?);
        for slot in [method, lhs, rhs, negate] {
            meta.extend(self.close_value_stmt(discard, slot, line)?);
        }
        out.push(CoreStmt::IfElse {
            condition: ok,
            then_branch: vec![CoreStmt::IfElse {
                condition: CoreExpr::Eq(Box::new(clen), Box::new(int(4))),
                then_branch: meta,
                else_branch: direct.clone(),
                line,
            }],
            else_branch: direct,
            line,
        });
        out.extend(self.close_value_stmt(discard, left, line)?);
        out.extend(self.close_value_stmt(discard, right, line)?);
        Ok(out)
    }

    /// Publishes one script body as an ordinary guest closure with its own
    /// environment. Used for bindings that live in the entry preamble.
    fn publish_closure(
        &mut self,
        code: CoreExpr,
        dest: &Place,
        line: u32,
    ) -> Result<(), ParseError> {
        let env = self.checkout_env()?;
        let created = self.host_call(call_runtime::ENV_NEW, Vec::new(), &[], line)?;
        let bound = self.bind_env(env, created, line)?;
        self.preamble.extend(bound);
        let published = self.host_call(
            call_runtime::PUBLISH,
            vec![code, var(env)],
            &[TypeSchema::Unknown, call_runtime::env_type()],
            line,
        )?;
        let installed = self.install(dest, published, line)?;
        self.preamble.extend(installed);
        let close = self.host_call(
            call_runtime::ENV_CLOSE,
            vec![var(env)],
            &[call_runtime::env_type()],
            line,
        )?;
        self.preamble.push(assign(self.discard, close, line));
        self.park_closed_env(env);
        Ok(())
    }

    fn pack_completion_builtin(
        &mut self,
        host_name: &'static str,
        pack: LocalSlot,
        discard: LocalSlot,
        outcome: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let completion = self.host_call(
            host_name,
            vec![var(pack)],
            &[call_runtime::pack_type()],
            line,
        )?;
        self.swap_completion(discard, outcome, completion, line)
    }

    fn stdlib_op_builtin(
        &mut self,
        op: i64,
        pack: LocalSlot,
        discard: LocalSlot,
        outcome: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let completion = self.host_call(
            call_runtime::STDLIB_CALL,
            vec![int(op), var(pack)],
            &[TypeSchema::Int, call_runtime::pack_type()],
            line,
        )?;
        self.swap_completion(discard, outcome, completion, line)
    }

    fn meta_invoke_one_arg(
        &mut self,
        mm: LocalSlot,
        arg0: LocalSlot,
        discard: LocalSlot,
        outcome: LocalSlot,
        first_only: bool,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let label = self.alloc("$meta_label")?;
        let resolve_c = self.alloc("$meta_resolve")?;
        let resolved = self.alloc("$meta_resolved")?;
        let loaded = self.alloc("$meta_loaded")?;
        let call_env = self.alloc("$meta_env")?;
        let args = self.alloc("$meta_args")?;
        let call_c = self.alloc("$meta_call")?;
        let mut out = self.store_nil_slot(label, line)?;
        let resolved_raw = self.host_call(
            call_runtime::RESOLVE_GUEST,
            vec![var(mm), var(label)],
            &[value_schema(), value_schema()],
            line,
        )?;
        out.push(self.let_typed(
            resolve_c,
            call_runtime::completion_type(),
            resolved_raw,
            line,
        ));
        let ok = self.host_call(
            call_runtime::IS_OK,
            vec![var(resolve_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let first = self.host_call(
            call_runtime::FIRST,
            vec![var(resolve_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let mut then_branch = vec![self.let_typed(resolved, value_schema(), first, line)];
        then_branch.extend(self.close_completion_stmt(discard, resolve_c, line)?);
        let loaded_expr = self.host_call(
            call_runtime::LOAD,
            vec![var(resolved)],
            &[value_schema()],
            line,
        )?;
        then_branch.push(self.let_typed(loaded, TypeSchema::Unknown, loaded_expr, line));
        let env_expr = self.host_call(
            call_runtime::ENV_OF,
            vec![var(resolved)],
            &[value_schema()],
            line,
        )?;
        then_branch.push(self.let_typed(call_env, call_runtime::env_type(), env_expr, line));
        let new_pack = self.host_call(call_runtime::PACK_NEW, Vec::new(), &[], line)?;
        then_branch.push(self.let_typed(args, call_runtime::pack_type(), new_pack, line));
        let push_arg = self.host_call(
            call_runtime::PACK_PUSH,
            vec![var(args), var(arg0)],
            &[call_runtime::pack_type(), value_schema()],
            line,
        )?;
        then_branch.push(assign(discard, push_arg, line));
        let push_recv = self.host_call(
            call_runtime::PUSH_RECEIVER,
            vec![var(args), var(mm)],
            &[call_runtime::pack_type(), value_schema()],
            line,
        )?;
        then_branch.push(assign(discard, push_recv, line));
        then_branch.push(CoreStmt::Let {
            index: call_c,
            declared_schema: Some(call_runtime::completion_type()),
            expr: CoreExpr::LocalCall(loaded, Vec::new(), vec![var(call_env), var(args)], None),
            line,
        });
        then_branch.extend(self.close_env_stmt(discard, call_env, line)?);
        then_branch.extend(self.close_pack_stmt(discard, args, line)?);
        then_branch.extend(self.close_value_stmt(discard, resolved, line)?);
        if first_only {
            let call_ok = self.host_call(
                call_runtime::IS_OK,
                vec![var(call_c)],
                &[call_runtime::completion_type()],
                line,
            )?;
            let first_val = self.alloc("$meta_first")?;
            let first_call = self.host_call(
                call_runtime::FIRST,
                vec![var(call_c)],
                &[call_runtime::completion_type()],
                line,
            )?;
            let mut ok_branch = vec![self.let_typed(first_val, value_schema(), first_call, line)];
            ok_branch.extend(self.close_completion_stmt(discard, call_c, line)?);
            let one_c = self.host_call(
                call_runtime::OK_ONE,
                vec![var(first_val)],
                &[value_schema()],
                line,
            )?;
            ok_branch.extend(self.swap_completion(discard, outcome, one_c, line)?);
            ok_branch.extend(self.close_value_stmt(discard, first_val, line)?);
            let err_branch = self.swap_completion(discard, outcome, var(call_c), line)?;
            then_branch.push(CoreStmt::IfElse {
                condition: call_ok,
                then_branch: ok_branch,
                else_branch: err_branch,
                line,
            });
        } else {
            then_branch.extend(self.swap_completion(discard, outcome, var(call_c), line)?);
        }
        let else_branch = self.swap_completion(discard, outcome, var(resolve_c), line)?;
        out.push(CoreStmt::IfElse {
            condition: ok,
            then_branch,
            else_branch,
            line,
        });
        out.extend(self.close_value_stmt(discard, label, line)?);
        Ok(out)
    }

    fn tostring_builtin_body(
        &mut self,
        pack: LocalSlot,
        discard: LocalSlot,
        outcome: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let count = self.host_call(
            call_runtime::PACK_COUNT,
            vec![var(pack)],
            &[call_runtime::pack_type()],
            line,
        )?;
        let empty_branch = self.stdlib_op_builtin(
            stdlib_runtime::OP_TOSTRING_RAW,
            pack,
            discard,
            outcome,
            line,
        )?;
        let arg0 = self.alloc("$tostring_arg")?;
        let mm = self.alloc("$tostring_mm")?;
        let mut has_arg = self.pack_get_value(pack, arg0, 0, line)?;
        let raw_mm = self.host_call(
            call_runtime::META_FIELD,
            vec![var(arg0), CoreExpr::Bytes(b"__tostring".to_vec())],
            &[value_schema(), TypeSchema::Bytes],
            line,
        )?;
        has_arg.push(self.let_typed(mm, value_schema(), raw_mm, line));
        let is_nil =
            self.host_call(call_runtime::IS_NIL, vec![var(mm)], &[value_schema()], line)?;
        let raw_branch = self.stdlib_op_builtin(
            stdlib_runtime::OP_TOSTRING_RAW,
            pack,
            discard,
            outcome,
            line,
        )?;
        let meta_branch = self.meta_invoke_one_arg(mm, arg0, discard, outcome, true, line)?;
        has_arg.push(CoreStmt::IfElse {
            condition: is_nil,
            then_branch: raw_branch,
            else_branch: meta_branch,
            line,
        });
        has_arg.extend(self.close_value_stmt(discard, mm, line)?);
        has_arg.extend(self.close_value_stmt(discard, arg0, line)?);
        Ok(vec![CoreStmt::IfElse {
            condition: eq(count, int(0)),
            then_branch: empty_branch,
            else_branch: has_arg,
            line,
        }])
    }

    fn pairs_builtin_body(
        &mut self,
        env: LocalSlot,
        pack: LocalSlot,
        discard: LocalSlot,
        outcome: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let arg0 = self.alloc("$pairs_arg")?;
        let mm = self.alloc("$pairs_mm")?;
        let mut out = self.pack_get_value(pack, arg0, 0, line)?;
        let raw_mm = self.host_call(
            call_runtime::META_FIELD,
            vec![var(arg0), CoreExpr::Bytes(b"__pairs".to_vec())],
            &[value_schema(), TypeSchema::Bytes],
            line,
        )?;
        out.push(self.let_typed(mm, value_schema(), raw_mm, line));
        let is_nil =
            self.host_call(call_runtime::IS_NIL, vec![var(mm)], &[value_schema()], line)?;
        let next_fn = self.alloc("$pairs_next")?;
        let nil_init = self.alloc("$pairs_nil")?;
        let res_pack = self.alloc("$pairs_res")?;
        let got_next = self.host_call(
            call_runtime::ENV_GET,
            vec![var(env), int(0)],
            &[call_runtime::env_type(), TypeSchema::Int],
            line,
        )?;
        let mut ok_branch = vec![self.let_typed(next_fn, value_schema(), got_next, line)];
        ok_branch.extend(self.store_nil_slot(nil_init, line)?);
        let new_pack = self.host_call(call_runtime::PACK_NEW, Vec::new(), &[], line)?;
        ok_branch.push(self.let_typed(res_pack, call_runtime::pack_type(), new_pack, line));
        for slot in [next_fn, arg0, nil_init] {
            let push = self.host_call(
                call_runtime::PACK_PUSH,
                vec![var(res_pack), var(slot)],
                &[call_runtime::pack_type(), value_schema()],
                line,
            )?;
            ok_branch.push(assign(discard, push, line));
        }
        let ok_c = self.host_call(
            call_runtime::OK_PACK,
            vec![var(res_pack)],
            &[call_runtime::pack_type()],
            line,
        )?;
        ok_branch.extend(self.swap_completion(discard, outcome, ok_c, line)?);
        ok_branch.extend(self.close_pack_stmt(discard, res_pack, line)?);
        ok_branch.extend(self.close_value_stmt(discard, nil_init, line)?);
        ok_branch.extend(self.close_value_stmt(discard, next_fn, line)?);
        let ty_slot = self.alloc("$pairs_ty")?;
        let tbl_slot = self.alloc("$pairs_tbl_tag")?;
        let err_slot = self.alloc("$pairs_err")?;
        let ty_expr = self.host_call(
            call_runtime::TYPE_NAME,
            vec![var(arg0)],
            &[value_schema()],
            line,
        )?;
        let tbl_expr = self.host_call(
            value_carrier::BYTES,
            vec![CoreExpr::Bytes(b"table".to_vec())],
            &[TypeSchema::Bytes],
            line,
        )?;
        let is_tbl = self.host_call(
            value_carrier::EQ,
            vec![var(ty_slot), var(tbl_slot)],
            &[value_schema(), value_schema()],
            line,
        )?;
        let err_msg = self.host_call(
            value_carrier::BYTES,
            vec![CoreExpr::Bytes(
                b"bad argument #1 to 'pairs' (table expected)".to_vec(),
            )],
            &[TypeSchema::Bytes],
            line,
        )?;
        let mut err_branch = vec![self.let_typed(err_slot, value_schema(), err_msg, line)];
        let failed = self.host_call(
            call_runtime::FAIL_ONE,
            vec![var(err_slot)],
            &[value_schema()],
            line,
        )?;
        err_branch.extend(self.swap_completion(discard, outcome, failed, line)?);
        err_branch.extend(self.close_value_stmt(discard, err_slot, line)?);
        let mut default_branch = vec![
            self.let_typed(ty_slot, value_schema(), ty_expr, line),
            self.let_typed(tbl_slot, value_schema(), tbl_expr, line),
            CoreStmt::IfElse {
                condition: is_tbl,
                then_branch: ok_branch,
                else_branch: err_branch,
                line,
            },
        ];
        default_branch.extend(self.close_value_stmt(discard, tbl_slot, line)?);
        default_branch.extend(self.close_value_stmt(discard, ty_slot, line)?);
        let meta_branch = self.meta_invoke_one_arg(mm, arg0, discard, outcome, false, line)?;
        out.push(CoreStmt::IfElse {
            condition: is_nil,
            then_branch: default_branch,
            else_branch: meta_branch,
            line,
        });
        out.extend(self.close_value_stmt(discard, mm, line)?);
        out.extend(self.close_value_stmt(discard, arg0, line)?);
        Ok(out)
    }

    fn ipairs_builtin_body(
        &mut self,
        env: LocalSlot,
        pack: LocalSlot,
        discard: LocalSlot,
        outcome: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let arg0 = self.alloc("$ipairs_arg")?;
        let mm = self.alloc("$ipairs_mm")?;
        let mut out = self.pack_get_value(pack, arg0, 0, line)?;
        let raw_mm = self.host_call(
            call_runtime::META_FIELD,
            vec![var(arg0), CoreExpr::Bytes(b"__ipairs".to_vec())],
            &[value_schema(), TypeSchema::Bytes],
            line,
        )?;
        out.push(self.let_typed(mm, value_schema(), raw_mm, line));
        let is_nil =
            self.host_call(call_runtime::IS_NIL, vec![var(mm)], &[value_schema()], line)?;
        let aux_fn = self.alloc("$ipairs_aux")?;
        let zero_init = self.alloc("$ipairs_zero")?;
        let res_pack = self.alloc("$ipairs_res")?;
        let got_aux = self.host_call(
            call_runtime::ENV_GET,
            vec![var(env), int(0)],
            &[call_runtime::env_type(), TypeSchema::Int],
            line,
        )?;
        let mut ok_branch = vec![self.let_typed(aux_fn, value_schema(), got_aux, line)];
        let zero_val = self.host_call(
            value_carrier::NUMBER,
            vec![CoreExpr::Float(0.0)],
            &[TypeSchema::Float],
            line,
        )?;
        ok_branch.push(self.let_typed(zero_init, value_schema(), zero_val, line));
        let new_pack = self.host_call(call_runtime::PACK_NEW, Vec::new(), &[], line)?;
        ok_branch.push(self.let_typed(res_pack, call_runtime::pack_type(), new_pack, line));
        for slot in [aux_fn, arg0, zero_init] {
            let push = self.host_call(
                call_runtime::PACK_PUSH,
                vec![var(res_pack), var(slot)],
                &[call_runtime::pack_type(), value_schema()],
                line,
            )?;
            ok_branch.push(assign(discard, push, line));
        }
        let ok_c = self.host_call(
            call_runtime::OK_PACK,
            vec![var(res_pack)],
            &[call_runtime::pack_type()],
            line,
        )?;
        ok_branch.extend(self.swap_completion(discard, outcome, ok_c, line)?);
        ok_branch.extend(self.close_pack_stmt(discard, res_pack, line)?);
        ok_branch.extend(self.close_value_stmt(discard, zero_init, line)?);
        ok_branch.extend(self.close_value_stmt(discard, aux_fn, line)?);
        let ty_slot = self.alloc("$ipairs_ty")?;
        let tbl_slot = self.alloc("$ipairs_tbl_tag")?;
        let err_slot = self.alloc("$ipairs_err")?;
        let ty_expr = self.host_call(
            call_runtime::TYPE_NAME,
            vec![var(arg0)],
            &[value_schema()],
            line,
        )?;
        let tbl_expr = self.host_call(
            value_carrier::BYTES,
            vec![CoreExpr::Bytes(b"table".to_vec())],
            &[TypeSchema::Bytes],
            line,
        )?;
        let is_tbl = self.host_call(
            value_carrier::EQ,
            vec![var(ty_slot), var(tbl_slot)],
            &[value_schema(), value_schema()],
            line,
        )?;
        let err_msg = self.host_call(
            value_carrier::BYTES,
            vec![CoreExpr::Bytes(
                b"bad argument #1 to 'ipairs' (table expected)".to_vec(),
            )],
            &[TypeSchema::Bytes],
            line,
        )?;
        let mut err_branch = vec![self.let_typed(err_slot, value_schema(), err_msg, line)];
        let failed = self.host_call(
            call_runtime::FAIL_ONE,
            vec![var(err_slot)],
            &[value_schema()],
            line,
        )?;
        err_branch.extend(self.swap_completion(discard, outcome, failed, line)?);
        err_branch.extend(self.close_value_stmt(discard, err_slot, line)?);
        let mut default_branch = vec![
            self.let_typed(ty_slot, value_schema(), ty_expr, line),
            self.let_typed(tbl_slot, value_schema(), tbl_expr, line),
            CoreStmt::IfElse {
                condition: is_tbl,
                then_branch: ok_branch,
                else_branch: err_branch,
                line,
            },
        ];
        default_branch.extend(self.close_value_stmt(discard, tbl_slot, line)?);
        default_branch.extend(self.close_value_stmt(discard, ty_slot, line)?);
        let meta_branch = self.meta_invoke_one_arg(mm, arg0, discard, outcome, false, line)?;
        out.push(CoreStmt::IfElse {
            condition: is_nil,
            then_branch: default_branch,
            else_branch: meta_branch,
            line,
        });
        out.extend(self.close_value_stmt(discard, mm, line)?);
        out.extend(self.close_value_stmt(discard, arg0, line)?);
        Ok(out)
    }

    fn require_builtin_body(
        &mut self,
        env: LocalSlot,
        pack: LocalSlot,
        discard: LocalSlot,
        outcome: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let pkg = self.alloc("$req_pkg")?;
        let mods = self.alloc("$req_mods")?;
        let fails = self.alloc("$req_fails")?;
        let arg0 = self.alloc("$req_arg")?;
        let prep_pack = self.alloc("$req_prep_pack")?;
        let prep_c = self.alloc("$req_prep_c")?;
        let got_pkg = self.host_call(
            call_runtime::ENV_GET,
            vec![var(env), int(0)],
            &[call_runtime::env_type(), TypeSchema::Int],
            line,
        )?;
        let got_mods = self.host_call(
            call_runtime::ENV_GET,
            vec![var(env), int(1)],
            &[call_runtime::env_type(), TypeSchema::Int],
            line,
        )?;
        let got_fails = self.host_call(
            call_runtime::ENV_GET,
            vec![var(env), int(2)],
            &[call_runtime::env_type(), TypeSchema::Int],
            line,
        )?;
        let mut out = vec![
            self.let_typed(pkg, value_schema(), got_pkg, line),
            self.let_typed(mods, value_schema(), got_mods, line),
            self.let_typed(fails, value_schema(), got_fails, line),
        ];
        out.extend(self.pack_get_value(pack, arg0, 0, line)?);
        let new_prep = self.host_call(call_runtime::PACK_NEW, Vec::new(), &[], line)?;
        out.push(self.let_typed(prep_pack, call_runtime::pack_type(), new_prep, line));
        for slot in [pkg, mods, fails, arg0] {
            let push = self.host_call(
                call_runtime::PACK_PUSH,
                vec![var(prep_pack), var(slot)],
                &[call_runtime::pack_type(), value_schema()],
                line,
            )?;
            out.push(assign(discard, push, line));
        }
        let prep_call = self.host_call(
            call_runtime::STDLIB_CALL,
            vec![int(stdlib_runtime::OP_REQUIRE_PREPARE), var(prep_pack)],
            &[TypeSchema::Int, call_runtime::pack_type()],
            line,
        )?;
        out.push(self.let_typed(prep_c, call_runtime::completion_type(), prep_call, line));
        out.extend(self.close_pack_stmt(discard, prep_pack, line)?);

        let is_ok = self.host_call(
            call_runtime::IS_OK,
            vec![var(prep_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let clen = self.host_call(
            call_runtime::COMPLETION_LEN,
            vec![var(prep_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let loader = self.alloc("$req_loader")?;
        let modname = self.alloc("$req_modname")?;
        let raw_loader = self.host_call(
            call_runtime::COMPLETION_AT,
            vec![var(prep_c), int(0)],
            &[call_runtime::completion_type(), TypeSchema::Int],
            line,
        )?;
        let raw_modname = self.host_call(
            call_runtime::COMPLETION_AT,
            vec![var(prep_c), int(1)],
            &[call_runtime::completion_type(), TypeSchema::Int],
            line,
        )?;
        let mut load_branch = vec![
            self.let_typed(loader, value_schema(), raw_loader, line),
            self.let_typed(modname, value_schema(), raw_modname, line),
        ];
        load_branch.extend(self.close_completion_stmt(discard, prep_c, line)?);
        load_branch
            .extend(self.meta_invoke_one_arg(loader, modname, discard, outcome, false, line)?);
        let load_ok = self.host_call(
            call_runtime::IS_OK,
            vec![var(outcome)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let res_slot = self.alloc("$req_res")?;
        let commit_pack = self.alloc("$req_commit_pack")?;
        let first_res = self.host_call(
            call_runtime::FIRST,
            vec![var(outcome)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let mut commit_branch = vec![self.let_typed(res_slot, value_schema(), first_res, line)];
        let new_commit = self.host_call(call_runtime::PACK_NEW, Vec::new(), &[], line)?;
        commit_branch.push(self.let_typed(
            commit_pack,
            call_runtime::pack_type(),
            new_commit,
            line,
        ));
        for slot in [pkg, modname, res_slot] {
            let push = self.host_call(
                call_runtime::PACK_PUSH,
                vec![var(commit_pack), var(slot)],
                &[call_runtime::pack_type(), value_schema()],
                line,
            )?;
            commit_branch.push(assign(discard, push, line));
        }
        let commit_call = self.host_call(
            call_runtime::STDLIB_CALL,
            vec![int(stdlib_runtime::OP_REQUIRE_COMMIT), var(commit_pack)],
            &[TypeSchema::Int, call_runtime::pack_type()],
            line,
        )?;
        commit_branch.extend(self.swap_completion(discard, outcome, commit_call, line)?);
        commit_branch.extend(self.close_pack_stmt(discard, commit_pack, line)?);
        commit_branch.extend(self.close_value_stmt(discard, res_slot, line)?);
        load_branch.push(CoreStmt::IfElse {
            condition: load_ok,
            then_branch: commit_branch,
            else_branch: Vec::new(),
            line,
        });
        load_branch.extend(self.close_value_stmt(discard, modname, line)?);
        load_branch.extend(self.close_value_stmt(discard, loader, line)?);

        let direct_branch = self.swap_completion(discard, outcome, var(prep_c), line)?;

        out.push(CoreStmt::IfElse {
            condition: and(is_ok, CoreExpr::Eq(Box::new(clen), Box::new(int(2)))),
            then_branch: load_branch,
            else_branch: direct_branch,
            line,
        });
        out.extend(self.close_value_stmt(discard, arg0, line)?);
        out.extend(self.close_value_stmt(discard, fails, line)?);
        out.extend(self.close_value_stmt(discard, mods, line)?);
        out.extend(self.close_value_stmt(discard, pkg, line)?);
        Ok(out)
    }

    fn table_sort_builtin_body(
        &mut self,
        env: LocalSlot,
        pack: LocalSlot,
        discard: LocalSlot,
        outcome: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        // Both comparator choices share the same precheck and in-place heap sort.
        // The default path uses the shared `<` closure stored in this builtin's
        // environment cell 0, so applicable `__lt` callbacks are ordinary guest
        // calls with the original error identity; an explicit comparator uses the
        // caller's callable instead.
        let comp = self.alloc("$sort_comp")?;
        let chosen = self.alloc("$sort_chosen")?;
        let mut out = self.pack_get_value(pack, comp, 1, line)?;
        let is_nil = self.host_call(
            call_runtime::IS_NIL,
            vec![var(comp)],
            &[value_schema()],
            line,
        )?;
        let got_default = self.host_call(
            call_runtime::ENV_GET,
            vec![var(env), int(0)],
            &[call_runtime::env_type(), TypeSchema::Int],
            line,
        )?;
        let selected = self.host_call(
            call_runtime::SELECT_VALUE,
            vec![is_nil, got_default, var(comp)],
            &[TypeSchema::Bool, value_schema(), value_schema()],
            line,
        )?;
        out.push(self.let_typed(chosen, value_schema(), selected, line));
        out.extend(self.table_sort_custom_body(pack, chosen, discard, outcome, line)?);
        out.extend(self.close_value_stmt(discard, chosen, line)?);
        out.extend(self.close_value_stmt(discard, comp, line)?);
        Ok(out)
    }

    fn table_sort_load_pair(
        &mut self,
        list: LocalSlot,
        pair_name: &str,
        [lhs, rhs]: [CoreExpr; 2],
        out: &mut Vec<CoreStmt>,
        line: u32,
    ) -> Result<[(LocalSlot, LocalSlot); 2], ParseError> {
        let mut load = |side, index| {
            let key = self.alloc(&format!("${pair_name}_{side}_key"))?;
            let value = self.alloc(&format!("${pair_name}_{side}_value"))?;
            let key_expr = self.host_call(
                call_runtime::INT_VALUE,
                vec![index],
                &[TypeSchema::Int],
                line,
            )?;
            let value_expr = self.host_call(
                table_runtime::GET,
                vec![var(list), var(key)],
                &[value_schema(), value_schema()],
                line,
            )?;
            out.push(self.let_typed(key, value_schema(), key_expr, line));
            out.push(self.let_typed(value, value_schema(), value_expr, line));
            Ok((key, value))
        };
        Ok([load("lhs", lhs)?, load("rhs", rhs)?])
    }

    fn table_sort_swap_pair(
        &mut self,
        list: LocalSlot,
        [(left, lhs), (right, rhs)]: [(LocalSlot, LocalSlot); 2],
        discard: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        [(left, rhs), (right, lhs)]
            .into_iter()
            .map(|(key, value)| {
                let write = self.host_call(
                    table_runtime::SET,
                    vec![var(list), var(key), var(value)],
                    &[value_schema(), value_schema(), value_schema()],
                    line,
                )?;
                Ok(assign(discard, write, line))
            })
            .collect()
    }

    fn table_sort_close_pair(
        &mut self,
        pair: [(LocalSlot, LocalSlot); 2],
        discard: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let mut out = Vec::new();
        for (key, value) in pair.into_iter().rev() {
            out.extend(self.close_value_stmt(discard, value, line)?);
            out.extend(self.close_value_stmt(discard, key, line)?);
        }
        Ok(out)
    }

    fn table_sort_custom_body(
        &mut self,
        pack: LocalSlot,
        comp: LocalSlot,
        discard: LocalSlot,
        outcome: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let list = self.alloc("$sort_list")?;
        let label = self.alloc("$sort_label")?;
        let resolve_c = self.alloc("$sort_resolve")?;
        let resolved = self.alloc("$sort_resolved")?;
        let loaded = self.alloc("$sort_loaded")?;
        let call_env = self.alloc("$sort_env")?;
        let len_c = self.alloc("$sort_len_c")?;
        let len_val = self.alloc("$sort_len_val")?;
        let mut out = self.pack_get_value(pack, list, 0, line)?;
        out.extend(self.store_nil_slot(label, line)?);
        let len_call = self.host_call(
            call_runtime::STDLIB_CALL,
            vec![int(stdlib_runtime::OP_RAWLEN), var(pack)],
            &[TypeSchema::Int, call_runtime::pack_type()],
            line,
        )?;
        out.push(self.let_typed(len_c, call_runtime::completion_type(), len_call, line));
        let len_ok = self.host_call(
            call_runtime::IS_OK,
            vec![var(len_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let first_len = self.host_call(
            call_runtime::FIRST,
            vec![var(len_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let mut sort_ok = vec![self.let_typed(len_val, value_schema(), first_len, line)];
        sort_ok.extend(self.close_completion_stmt(discard, len_c, line)?);
        let resolved_raw = self.host_call(
            call_runtime::RESOLVE_GUEST,
            vec![var(comp), var(label)],
            &[value_schema(), value_schema()],
            line,
        )?;
        sort_ok.push(self.let_typed(
            resolve_c,
            call_runtime::completion_type(),
            resolved_raw,
            line,
        ));
        let comp_ok = self.host_call(
            call_runtime::IS_OK,
            vec![var(resolve_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let first_comp = self.host_call(
            call_runtime::FIRST,
            vec![var(resolve_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let mut run_sort = vec![self.let_typed(resolved, value_schema(), first_comp, line)];
        run_sort.extend(self.close_completion_stmt(discard, resolve_c, line)?);
        let loaded_expr = self.host_call(
            call_runtime::LOAD,
            vec![var(resolved)],
            &[value_schema()],
            line,
        )?;
        run_sort.push(self.let_typed(loaded, TypeSchema::Unknown, loaded_expr, line));
        let env_expr = self.host_call(
            call_runtime::ENV_OF,
            vec![var(resolved)],
            &[value_schema()],
            line,
        )?;
        run_sort.push(self.let_typed(call_env, call_runtime::env_type(), env_expr, line));
        // Bottom-up heap construction followed by root extraction. Each sift
        // advances at most one level per two comparisons. A comparator's order
        // need not match LuaJIT's, and ties and partial order on error are unspecified.
        let end = self.alloc("$sort_end")?;
        let build = self.alloc("$sort_build")?;
        let last_parent = self.alloc("$sort_last_parent")?;
        let root = self.alloc("$sort_root")?;
        let child = self.alloc("$sort_child")?;
        let fresh_level = self.alloc("$sort_fresh_level")?;
        let compare_children = self.alloc("$sort_compare_children")?;
        let done = self.alloc("$sort_done")?;
        let failed = self.alloc("$sort_failed")?;
        let n_int = self.host_call(
            call_runtime::AS_INT,
            vec![var(len_val)],
            &[value_schema()],
            line,
        )?;
        let int_local = |index, expr| CoreStmt::Let {
            index,
            declared_schema: Some(TypeSchema::Int),
            expr,
            line,
        };
        let bool_local = |index, expr| CoreStmt::Let {
            index,
            declared_schema: Some(TypeSchema::Bool),
            expr,
            line,
        };
        let half_end = || CoreExpr::Div(Box::new(var(end)), Box::new(int(2)));
        let has_parent = || CoreExpr::Gt(Box::new(var(build)), Box::new(int(0)));
        run_sort.extend([
            int_local(end, n_int),
            int_local(last_parent, half_end()),
            int_local(build, var(last_parent)),
            bool_local(failed, CoreExpr::Bool(false)),
        ]);

        let cmp_pack = self.alloc("$sort_cpack")?;
        let cmp_c = self.alloc("$sort_cc")?;
        let cmp_res = self.alloc("$sort_cres")?;
        let truth = self.alloc("$sort_truth")?;
        let compare_pair = |lower: &mut Self,
                            pair: [(LocalSlot, LocalSlot); 2],
                            on_success: Vec<CoreStmt>,
                            out: &mut Vec<CoreStmt>|
         -> Result<(), ParseError> {
            let [(_, lhs), (_, rhs)] = pair;
            // The two carriers retain the values across calls (including GC and
            // nested sort). Table access itself never borrows the heap across a call.
            let new_cp = lower.host_call(call_runtime::PACK_NEW, Vec::new(), &[], line)?;
            out.push(lower.let_typed(cmp_pack, call_runtime::pack_type(), new_cp, line));
            let push_a = lower.host_call(
                call_runtime::PACK_PUSH,
                vec![var(cmp_pack), var(lhs)],
                &[call_runtime::pack_type(), value_schema()],
                line,
            )?;
            out.push(assign(discard, push_a, line));
            let push_b = lower.host_call(
                call_runtime::PACK_PUSH,
                vec![var(cmp_pack), var(rhs)],
                &[call_runtime::pack_type(), value_schema()],
                line,
            )?;
            out.push(assign(discard, push_b, line));
            let push_r = lower.host_call(
                call_runtime::PUSH_RECEIVER,
                vec![var(cmp_pack), var(comp)],
                &[call_runtime::pack_type(), value_schema()],
                line,
            )?;
            out.push(assign(discard, push_r, line));
            out.push(CoreStmt::Let {
                index: cmp_c,
                declared_schema: Some(call_runtime::completion_type()),
                expr: CoreExpr::LocalCall(
                    loaded,
                    Vec::new(),
                    vec![var(call_env), var(cmp_pack)],
                    None,
                ),
                line,
            });
            out.extend(lower.close_pack_stmt(discard, cmp_pack, line)?);
            let cmp_ok = lower.host_call(
                call_runtime::IS_OK,
                vec![var(cmp_c)],
                &[call_runtime::completion_type()],
                line,
            )?;
            let first_cmp = lower.host_call(
                call_runtime::FIRST,
                vec![var(cmp_c)],
                &[call_runtime::completion_type()],
                line,
            )?;
            let mut cmp_good = vec![lower.let_typed(cmp_res, value_schema(), first_cmp, line)];
            cmp_good.extend(lower.close_completion_stmt(discard, cmp_c, line)?);
            let is_less = lower.host_call(
                value_carrier::TRUTHY,
                vec![var(cmp_res)],
                &[value_schema()],
                line,
            )?;
            cmp_good.push(bool_local(truth, is_less));
            cmp_good.extend(lower.close_value_stmt(discard, cmp_res, line)?);
            cmp_good.extend(on_success);
            let mut cmp_bad = lower.swap_completion(discard, outcome, var(cmp_c), line)?;
            cmp_bad.push(assign(failed, CoreExpr::Bool(true), line));
            cmp_bad.push(assign(done, CoreExpr::Bool(true), line));
            out.push(CoreStmt::IfElse {
                condition: cmp_ok,
                then_branch: cmp_good,
                else_branch: cmp_bad,
                line,
            });
            out.extend(lower.table_sort_close_pair(pair, discard, line)?);
            Ok(())
        };

        // A nondecreasing sequence has no adjacent pair with next < previous.
        // Stop at the first inversion without writing the table; the heap then
        // takes over with the original bounds. `done` also stops on a guest error.
        let scan = self.alloc("$sort_scan")?;
        run_sort.extend([
            int_local(scan, int(1)),
            bool_local(done, CoreExpr::Bool(false)),
        ]);
        let next = || CoreExpr::Add(Box::new(var(scan)), Box::new(int(1)));
        let mut precheck = Vec::new();
        let adjacent = self.table_sort_load_pair(
            list,
            "sort_precheck",
            [next(), var(scan)],
            &mut precheck,
            line,
        )?;
        compare_pair(
            self,
            adjacent,
            vec![assign(done, var(truth), line)],
            &mut precheck,
        )?;
        precheck.push(assign(scan, next(), line));
        run_sort.push(CoreStmt::While {
            condition: and(
                CoreExpr::Lt(Box::new(var(scan)), Box::new(var(end))),
                not(var(done)),
            ),
            body: precheck,
            line,
        });

        let mut extract = Vec::new();
        let ends = self.table_sort_load_pair(
            list,
            "sort_extract",
            [int(1), var(end)],
            &mut extract,
            line,
        )?;
        extract.extend(self.table_sort_swap_pair(list, ends, discard, line)?);
        extract.extend(self.table_sort_close_pair(ends, discard, line)?);
        extract.push(assign(
            end,
            CoreExpr::Sub(Box::new(var(end)), Box::new(int(1))),
            line,
        ));
        extract.push(assign(last_parent, half_end(), line));
        let mut outer_body = vec![
            int_local(root, int(1)),
            CoreStmt::IfElse {
                condition: has_parent(),
                then_branch: vec![
                    assign(root, var(build), line),
                    assign(
                        build,
                        CoreExpr::Sub(Box::new(var(build)), Box::new(int(1))),
                        line,
                    ),
                ],
                else_branch: extract,
                line,
            },
            int_local(child, int(0)),
            bool_local(fresh_level, CoreExpr::Bool(true)),
            bool_local(done, CoreExpr::Bool(false)),
        ];

        // On each level, choose the later of the two children if both exist,
        // then compare the parent with that child at the same guest call site.
        // The parent guard precedes doubling, so both indices stay within the heap.
        let right_child = || CoreExpr::Add(Box::new(var(child)), Box::new(int(1)));
        let mut inner_body = vec![
            CoreStmt::IfElse {
                condition: var(fresh_level),
                then_branch: vec![assign(
                    child,
                    CoreExpr::Mul(Box::new(var(root)), Box::new(int(2))),
                    line,
                )],
                else_branch: Vec::new(),
                line,
            },
            bool_local(
                compare_children,
                and(
                    var(fresh_level),
                    CoreExpr::Lt(Box::new(var(child)), Box::new(var(end))),
                ),
            ),
        ];
        let select_index = |then_expr, else_expr| CoreExpr::IfElse {
            condition: Box::new(var(compare_children)),
            then_expr: Box::new(then_expr),
            else_expr: Box::new(else_expr),
        };
        let pair = self.table_sort_load_pair(
            list,
            "sort_sift",
            [
                select_index(var(child), var(root)),
                select_index(right_child(), var(child)),
            ],
            &mut inner_body,
            line,
        )?;
        let mut advance = self.table_sort_swap_pair(list, pair, discard, line)?;
        advance.push(assign(root, var(child), line));
        advance.push(assign(fresh_level, CoreExpr::Bool(true), line));
        let sift = CoreStmt::IfElse {
            condition: var(compare_children),
            then_branch: vec![
                CoreStmt::IfElse {
                    condition: var(truth),
                    then_branch: vec![assign(child, right_child(), line)],
                    else_branch: Vec::new(),
                    line,
                },
                assign(fresh_level, CoreExpr::Bool(false), line),
            ],
            else_branch: vec![CoreStmt::IfElse {
                condition: var(truth),
                then_branch: advance,
                else_branch: vec![assign(done, CoreExpr::Bool(true), line)],
                line,
            }],
            line,
        };
        compare_pair(self, pair, vec![sift], &mut inner_body)?;
        outer_body.push(CoreStmt::While {
            condition: and(
                not(CoreExpr::Gt(
                    Box::new(var(root)),
                    Box::new(var(last_parent)),
                )),
                not(var(done)),
            ),
            body: inner_body,
            line,
        });
        run_sort.push(CoreStmt::IfElse {
            condition: and(var(done), not(var(failed))),
            then_branch: vec![CoreStmt::While {
                condition: and(
                    CoreExpr::Gt(Box::new(var(end)), Box::new(int(1))),
                    not(var(failed)),
                ),
                body: outer_body,
                line,
            }],
            else_branch: Vec::new(),
            line,
        });
        run_sort.extend(self.close_env_stmt(discard, call_env, line)?);
        run_sort.extend(self.close_value_stmt(discard, resolved, line)?);
        let comp_err = self.swap_completion(discard, outcome, var(resolve_c), line)?;
        sort_ok.push(CoreStmt::IfElse {
            condition: comp_ok,
            then_branch: run_sort,
            else_branch: comp_err,
            line,
        });
        sort_ok.extend(self.close_value_stmt(discard, len_val, line)?);
        let len_err = self.swap_completion(discard, outcome, var(len_c), line)?;
        out.push(CoreStmt::IfElse {
            condition: len_ok,
            then_branch: sort_ok,
            else_branch: len_err,
            line,
        });
        out.extend(self.close_value_stmt(discard, label, line)?);
        out.extend(self.close_value_stmt(discard, list, line)?);
        Ok(out)
    }

    fn pcall_builtin_body(
        &mut self,
        pack: LocalSlot,
        discard: LocalSlot,
        outcome: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let target = self.alloc("$pcall_target")?;
        let label = self.alloc("$pcall_label")?;
        let resolve_c = self.alloc("$pcall_resolve")?;
        let resolved = self.alloc("$pcall_resolved")?;
        let loaded = self.alloc("$pcall_loaded")?;
        let call_env = self.alloc("$pcall_call_env")?;
        let args = self.alloc("$pcall_args")?;
        let call_c = self.alloc("$pcall_call")?;
        let mut out = self.pack_get_value(pack, target, 0, line)?;
        out.extend(self.store_nil_slot(label, line)?);
        let resolved_raw = self.host_call(
            call_runtime::RESOLVE_GUEST,
            vec![var(target), var(label)],
            &[value_schema(), value_schema()],
            line,
        )?;
        out.push(self.let_typed(
            resolve_c,
            call_runtime::completion_type(),
            resolved_raw,
            line,
        ));
        let ok = self.host_call(
            call_runtime::IS_OK,
            vec![var(resolve_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let first = self.host_call(
            call_runtime::FIRST,
            vec![var(resolve_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let mut then_branch = vec![self.let_typed(resolved, value_schema(), first, line)];
        then_branch.extend(self.close_completion_stmt(discard, resolve_c, line)?);
        let loaded_expr = self.host_call(
            call_runtime::LOAD,
            vec![var(resolved)],
            &[value_schema()],
            line,
        )?;
        then_branch.push(self.let_typed(loaded, TypeSchema::Unknown, loaded_expr, line));
        let env_expr = self.host_call(
            call_runtime::ENV_OF,
            vec![var(resolved)],
            &[value_schema()],
            line,
        )?;
        then_branch.push(self.let_typed(call_env, call_runtime::env_type(), env_expr, line));
        let slice = self.host_call(
            call_runtime::PACK_SLICE,
            vec![var(pack), int(1)],
            &[call_runtime::pack_type(), TypeSchema::Int],
            line,
        )?;
        then_branch.push(self.let_typed(args, call_runtime::pack_type(), slice, line));
        let pushed_self = self.host_call(
            call_runtime::PUSH_RECEIVER,
            vec![var(args), var(target)],
            &[call_runtime::pack_type(), value_schema()],
            line,
        )?;
        then_branch.push(assign(discard, pushed_self, line));
        then_branch.push(CoreStmt::Let {
            index: call_c,
            declared_schema: Some(call_runtime::completion_type()),
            expr: CoreExpr::LocalCall(loaded, Vec::new(), vec![var(call_env), var(args)], None),
            line,
        });
        let wrapped = self.host_call(
            call_runtime::PROTECT_WRAP,
            vec![var(call_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        then_branch.extend(self.swap_completion(discard, outcome, wrapped, line)?);
        then_branch.extend(self.close_completion_stmt(discard, call_c, line)?);
        then_branch.extend(self.close_env_stmt(discard, call_env, line)?);
        then_branch.extend(self.close_pack_stmt(discard, args, line)?);
        then_branch.extend(self.close_value_stmt(discard, resolved, line)?);
        then_branch.extend(self.close_value_stmt(discard, target, line)?);
        then_branch.extend(self.close_value_stmt(discard, label, line)?);
        let wrapped_err = self.host_call(
            call_runtime::PROTECT_WRAP,
            vec![var(resolve_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let mut else_branch = self.swap_completion(discard, outcome, wrapped_err, line)?;
        else_branch.extend(self.close_completion_stmt(discard, resolve_c, line)?);
        else_branch.extend(self.close_value_stmt(discard, target, line)?);
        else_branch.extend(self.close_value_stmt(discard, label, line)?);
        out.push(CoreStmt::IfElse {
            condition: ok,
            then_branch,
            else_branch,
            line,
        });
        Ok(out)
    }

    fn xpcall_builtin_body(
        &mut self,
        pack: LocalSlot,
        discard: LocalSlot,
        outcome: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let target = self.alloc("$xpcall_target")?;
        let handler = self.alloc("$xpcall_handler")?;
        let label = self.alloc("$xpcall_label")?;
        let resolve_c = self.alloc("$xpcall_resolve")?;
        let resolved = self.alloc("$xpcall_resolved")?;
        let loaded = self.alloc("$xpcall_loaded")?;
        let call_env = self.alloc("$xpcall_call_env")?;
        let args = self.alloc("$xpcall_args")?;
        let call_c = self.alloc("$xpcall_call")?;
        let error_value = self.alloc("$xpcall_error")?;
        let handler_resolve = self.alloc("$xpcall_handler_resolve")?;
        let handler_resolved = self.alloc("$xpcall_handler_resolved")?;
        let handler_loaded = self.alloc("$xpcall_handler_loaded")?;
        let handler_env = self.alloc("$xpcall_handler_env")?;
        let handler_pack = self.alloc("$xpcall_handler_pack")?;
        let handler_call = self.alloc("$xpcall_handler_call")?;
        let mut out = self.pack_get_value(pack, target, 0, line)?;
        out.extend(self.pack_get_value(pack, handler, 1, line)?);
        out.extend(self.store_nil_slot(label, line)?);
        let resolved_raw = self.host_call(
            call_runtime::RESOLVE_GUEST,
            vec![var(target), var(label)],
            &[value_schema(), value_schema()],
            line,
        )?;
        out.push(self.let_typed(
            resolve_c,
            call_runtime::completion_type(),
            resolved_raw,
            line,
        ));
        let target_ok = self.host_call(
            call_runtime::IS_OK,
            vec![var(resolve_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let mut call_ok_branch = self.protected_target_call(
            pack, discard, outcome, resolve_c, resolved, loaded, call_env, args, call_c, 2, line,
        )?;
        let call_failed = self.host_call(
            call_runtime::IS_OK,
            vec![var(call_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let wrapped = self.host_call(
            call_runtime::PROTECT_WRAP,
            vec![var(call_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let mut success = self.swap_completion(discard, outcome, wrapped, line)?;
        success.extend(self.close_completion_stmt(discard, call_c, line)?);
        let object = self.host_call(
            call_runtime::ERROR_OBJECT,
            vec![var(call_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let mut failure = vec![self.let_typed(error_value, value_schema(), object, line)];
        failure.extend(self.close_completion_stmt(discard, call_c, line)?);
        failure.extend(self.invoke_handler(
            discard,
            outcome,
            handler,
            label,
            error_value,
            handler_resolve,
            handler_resolved,
            handler_loaded,
            handler_env,
            handler_pack,
            handler_call,
            line,
        )?);
        call_ok_branch.push(CoreStmt::IfElse {
            condition: call_failed,
            then_branch: success,
            else_branch: failure,
            line,
        });
        let resolve_object = self.host_call(
            call_runtime::ERROR_OBJECT,
            vec![var(resolve_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let mut unresolved =
            vec![self.let_typed(error_value, value_schema(), resolve_object, line)];
        unresolved.extend(self.close_completion_stmt(discard, resolve_c, line)?);
        unresolved.extend(self.invoke_handler(
            discard,
            outcome,
            handler,
            label,
            error_value,
            handler_resolve,
            handler_resolved,
            handler_loaded,
            handler_env,
            handler_pack,
            handler_call,
            line,
        )?);
        out.push(CoreStmt::IfElse {
            condition: target_ok,
            then_branch: call_ok_branch,
            else_branch: unresolved,
            line,
        });
        out.extend(self.close_value_stmt(discard, target, line)?);
        out.extend(self.close_value_stmt(discard, handler, line)?);
        out.extend(self.close_value_stmt(discard, label, line)?);
        Ok(out)
    }

    fn protected_target_call(
        &mut self,
        pack: LocalSlot,
        discard: LocalSlot,
        _outcome: LocalSlot,
        resolve_c: LocalSlot,
        resolved: LocalSlot,
        loaded: LocalSlot,
        call_env: LocalSlot,
        args: LocalSlot,
        call_c: LocalSlot,
        slice_at: i64,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let first = self.host_call(
            call_runtime::FIRST,
            vec![var(resolve_c)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let mut out = vec![self.let_typed(resolved, value_schema(), first, line)];
        out.extend(self.close_completion_stmt(discard, resolve_c, line)?);
        let loaded_expr = self.host_call(
            call_runtime::LOAD,
            vec![var(resolved)],
            &[value_schema()],
            line,
        )?;
        out.push(self.let_typed(loaded, TypeSchema::Unknown, loaded_expr, line));
        let env_expr = self.host_call(
            call_runtime::ENV_OF,
            vec![var(resolved)],
            &[value_schema()],
            line,
        )?;
        out.push(self.let_typed(call_env, call_runtime::env_type(), env_expr, line));
        let slice = self.host_call(
            call_runtime::PACK_SLICE,
            vec![var(pack), int(slice_at)],
            &[call_runtime::pack_type(), TypeSchema::Int],
            line,
        )?;
        out.push(self.let_typed(args, call_runtime::pack_type(), slice, line));
        let callee = self.alloc("$protected_callee")?;
        out.extend(self.pack_get_value(pack, callee, 0, line)?);
        let pushed_self = self.host_call(
            call_runtime::PUSH_RECEIVER,
            vec![var(args), var(callee)],
            &[call_runtime::pack_type(), value_schema()],
            line,
        )?;
        out.push(assign(discard, pushed_self, line));
        out.extend(self.close_value_stmt(discard, callee, line)?);
        out.push(CoreStmt::Let {
            index: call_c,
            declared_schema: Some(call_runtime::completion_type()),
            expr: CoreExpr::LocalCall(loaded, Vec::new(), vec![var(call_env), var(args)], None),
            line,
        });
        out.extend(self.close_env_stmt(discard, call_env, line)?);
        out.extend(self.close_pack_stmt(discard, args, line)?);
        out.extend(self.close_value_stmt(discard, resolved, line)?);
        Ok(out)
    }

    fn invoke_handler(
        &mut self,
        discard: LocalSlot,
        outcome: LocalSlot,
        handler: LocalSlot,
        label: LocalSlot,
        error_value: LocalSlot,
        handler_resolve: LocalSlot,
        handler_resolved: LocalSlot,
        handler_loaded: LocalSlot,
        handler_env: LocalSlot,
        handler_pack: LocalSlot,
        handler_call: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let resolved_raw = self.host_call(
            call_runtime::RESOLVE_GUEST,
            vec![var(handler), var(label)],
            &[value_schema(), value_schema()],
            line,
        )?;
        let mut out = vec![self.let_typed(
            handler_resolve,
            call_runtime::completion_type(),
            resolved_raw,
            line,
        )];
        let handler_ok = self.host_call(
            call_runtime::IS_OK,
            vec![var(handler_resolve)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let first = self.host_call(
            call_runtime::FIRST,
            vec![var(handler_resolve)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let mut then_branch = vec![self.let_typed(handler_resolved, value_schema(), first, line)];
        then_branch.extend(self.close_completion_stmt(discard, handler_resolve, line)?);
        let loaded_expr = self.host_call(
            call_runtime::LOAD,
            vec![var(handler_resolved)],
            &[value_schema()],
            line,
        )?;
        then_branch.push(self.let_typed(handler_loaded, TypeSchema::Unknown, loaded_expr, line));
        let env_expr = self.host_call(
            call_runtime::ENV_OF,
            vec![var(handler_resolved)],
            &[value_schema()],
            line,
        )?;
        then_branch.push(self.let_typed(handler_env, call_runtime::env_type(), env_expr, line));
        let new_pack = self.host_call(call_runtime::PACK_NEW, Vec::new(), &[], line)?;
        then_branch.push(self.let_typed(handler_pack, call_runtime::pack_type(), new_pack, line));
        let pushed = self.host_call(
            call_runtime::PACK_PUSH,
            vec![var(handler_pack), var(error_value)],
            &[call_runtime::pack_type(), value_schema()],
            line,
        )?;
        then_branch.push(assign(discard, pushed, line));
        let pushed_self = self.host_call(
            call_runtime::PUSH_RECEIVER,
            vec![var(handler_pack), var(handler)],
            &[call_runtime::pack_type(), value_schema()],
            line,
        )?;
        then_branch.push(assign(discard, pushed_self, line));
        then_branch.push(CoreStmt::Let {
            index: handler_call,
            declared_schema: Some(call_runtime::completion_type()),
            expr: CoreExpr::LocalCall(
                handler_loaded,
                Vec::new(),
                vec![var(handler_env), var(handler_pack)],
                None,
            ),
            line,
        });
        let finished = self.host_call(
            call_runtime::XP_FINISH,
            vec![var(handler_call)],
            &[call_runtime::completion_type()],
            line,
        )?;
        then_branch.extend(self.swap_completion(discard, outcome, finished, line)?);
        then_branch.extend(self.close_completion_stmt(discard, handler_call, line)?);
        then_branch.extend(self.close_env_stmt(discard, handler_env, line)?);
        then_branch.extend(self.close_pack_stmt(discard, handler_pack, line)?);
        then_branch.extend(self.close_value_stmt(discard, handler_resolved, line)?);
        let faulted = self.host_call(
            call_runtime::XP_FINISH,
            vec![var(handler_resolve)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let mut else_branch = self.swap_completion(discard, outcome, faulted, line)?;
        else_branch.extend(self.close_completion_stmt(discard, handler_resolve, line)?);
        out.push(CoreStmt::IfElse {
            condition: handler_ok,
            then_branch,
            else_branch,
            line,
        });
        out.extend(self.close_value_stmt(discard, error_value, line)?);
        Ok(out)
    }

    fn ensure_value_builtin(&mut self, name: &ast::Name, _line: u32) -> Result<(), ParseError> {
        if matches!(name.bytes.as_slice(), b"_ENV" | b"_G") {
            for host in [
                "pcall",
                "xpcall",
                "error",
                "assert",
                "setmetatable",
                "getmetatable",
                "collectgarbage",
                "select",
                "type",
                "rawget",
                "rawset",
                "rawequal",
                "rawlen",
                "tonumber",
                "tostring",
                "next",
                "pairs",
                "ipairs",
                "table",
                "unpack",
                "string",
                "math",
                "require",
                "package",
            ] {
                if !self.emitted_host.contains(&host) {
                    self.emitted_host.push(host);
                }
            }
            return Ok(());
        }
        if name.bytes.as_slice() == b"pairs" && !self.emitted_host.contains(&"next") {
            self.emitted_host.push("next");
        }
        let host = match name.bytes.as_slice() {
            b"pcall" => "pcall",
            b"xpcall" => "xpcall",
            b"error" => "error",
            b"assert" => "assert",
            b"setmetatable" => "setmetatable",
            b"getmetatable" => "getmetatable",
            b"collectgarbage" => "collectgarbage",
            b"select" => "select",
            b"type" => "type",
            b"rawget" => "rawget",
            b"__host_new_userdata" => "__host_new_userdata",
            b"__host_record_close" => "__host_record_close",
            b"rawset" => "rawset",
            b"rawequal" => "rawequal",
            b"rawlen" => "rawlen",
            b"tonumber" => "tonumber",
            b"tostring" => "tostring",
            b"next" => "next",
            b"pairs" => "pairs",
            b"ipairs" => "ipairs",
            b"unpack" => {
                if !self.emitted_host.contains(&"table") {
                    self.emitted_host.push("table");
                }
                "unpack"
            }
            b"table" => "table",
            b"string" => "string",
            b"math" => "math",
            b"require" => "require",
            b"package" => "package",
            _ => return Ok(()),
        };
        if !self.emitted_host.contains(&host) {
            self.emitted_host.push(host);
        }
        Ok(())
    }

    fn load_global(
        &mut self,
        name: &ast::Name,
        dest: &Place,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let globals = self.fresh_place()?;
        let mut out = self.read_globals(&globals, line)?;
        self.ensure_value_builtin(name, line)?;
        let key = self.fresh_place()?;
        out.extend(self.store_bytes(&key, name.bytes.clone(), line)?);
        out.extend(self.get_field(&globals, &key, dest, line)?);
        out.extend(self.release(key, line)?);
        out.extend(self.release(globals, line)?);
        Ok(out)
    }

    fn read_globals(&mut self, dest: &Place, line: u32) -> Result<Vec<CoreStmt>, ParseError> {
        if self.function_id == 0 {
            let globals = self.globals_place()?;
            return self.copy(&globals, dest, line);
        }
        let env = self.env_slot.ok_or_else(|| {
            ParseError::at_line(
                line as usize,
                "lua globals are not installed in this function",
            )
        })?;
        let cell = i64::try_from(self.cells_for(self.func_span).len()).unwrap_or(i64::MAX);
        let got = self.host_call(
            call_runtime::ENV_GET,
            vec![var(env), int(cell)],
            &[call_runtime::env_type(), TypeSchema::Int],
            line,
        )?;
        self.install(dest, got, line)
    }

    fn globals_place(&self) -> Result<Place, ParseError> {
        self.globals
            .map(|slot| Place { slot })
            .ok_or_else(|| ParseError::at_line(1, "lua globals are not installed"))
    }

    fn binding_of_use_opt(&self, span: Span) -> Result<Option<usize>, ParseError> {
        let use_ = self
            .resolution
            .uses
            .iter()
            .find(|item| item.span == span)
            .ok_or_else(|| self.fail(span, "name was not resolved"))?;
        Ok(use_.binding)
    }

    fn let_typed(
        &self,
        slot: LocalSlot,
        schema: TypeSchema,
        expr: CoreExpr,
        line: u32,
    ) -> CoreStmt {
        CoreStmt::Let {
            index: slot,
            declared_schema: Some(schema),
            expr,
            line,
        }
    }

    fn pack_get_value(
        &mut self,
        pack: LocalSlot,
        dest: LocalSlot,
        index: i64,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let got = self.host_call(
            call_runtime::PACK_GET,
            vec![var(pack), int(index)],
            &[call_runtime::pack_type(), TypeSchema::Int],
            line,
        )?;
        Ok(vec![self.let_typed(dest, value_schema(), got, line)])
    }

    fn store_nil_slot(&mut self, slot: LocalSlot, line: u32) -> Result<Vec<CoreStmt>, ParseError> {
        let nil = self.host_call(value_carrier::NIL, Vec::new(), &[], line)?;
        Ok(vec![self.let_typed(slot, value_schema(), nil, line)])
    }

    fn swap_completion(
        &mut self,
        discard: LocalSlot,
        outcome: LocalSlot,
        expr: CoreExpr,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let close = self.host_call(
            call_runtime::COMPLETION_CLOSE,
            vec![var(outcome)],
            &[call_runtime::completion_type()],
            line,
        )?;
        Ok(vec![
            assign(discard, close, line),
            assign(outcome, expr, line),
        ])
    }

    fn close_completion_stmt(
        &mut self,
        discard: LocalSlot,
        slot: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let close = self.host_call(
            call_runtime::COMPLETION_CLOSE,
            vec![var(slot)],
            &[call_runtime::completion_type()],
            line,
        )?;
        Ok(vec![assign(discard, close, line)])
    }

    fn close_env_stmt(
        &mut self,
        discard: LocalSlot,
        slot: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let close = self.host_call(
            call_runtime::ENV_CLOSE,
            vec![var(slot)],
            &[call_runtime::env_type()],
            line,
        )?;
        Ok(vec![assign(discard, close, line)])
    }

    fn close_pack_stmt(
        &mut self,
        discard: LocalSlot,
        slot: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let close = self.host_call(
            call_runtime::PACK_CLOSE,
            vec![var(slot)],
            &[call_runtime::pack_type()],
            line,
        )?;
        Ok(vec![assign(discard, close, line)])
    }

    fn close_value_stmt(
        &mut self,
        discard: LocalSlot,
        slot: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let close = self.host_call(
            value_carrier::CLOSE,
            vec![var(slot)],
            &[value_schema()],
            line,
        )?;
        Ok(vec![assign(discard, close, line)])
    }

    fn close_pack(&mut self, slot: LocalSlot, line: u32) -> Result<Vec<CoreStmt>, ParseError> {
        let close = self.host_call(
            call_runtime::PACK_CLOSE,
            vec![var(slot)],
            &[call_runtime::pack_type()],
            line,
        )?;
        Ok(vec![assign(self.discard, close, line)])
    }

    fn pack_push(
        &mut self,
        pack: LocalSlot,
        value: &Place,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let push = self.host_call(
            call_runtime::PACK_PUSH,
            vec![var(pack), var(value.slot)],
            &[call_runtime::pack_type(), value_schema()],
            line,
        )?;
        Ok(vec![assign(self.discard, push, line)])
    }

    fn collect_args(
        &mut self,
        args: &ast::Args,
        pack: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        match args {
            ast::Args::List(list) => self.collect_list(&list.exprs, pack, line),
            ast::Args::String { span, bytes } => {
                let arg_line = self.line(*span);
                let temp = self.fresh_place()?;
                let mut out = self.store_bytes(&temp, bytes.clone(), arg_line)?;
                out.extend(self.pack_push(pack, &temp, arg_line)?);
                out.extend(self.release(temp, arg_line)?);
                Ok(out)
            }
            ast::Args::Table { span, fields } => {
                let arg_line = self.line(*span);
                let temp = self.fresh_place()?;
                let mut out = self.eval_table(fields, &temp, *span)?;
                out.extend(self.pack_push(pack, &temp, arg_line)?);
                out.extend(self.release(temp, arg_line)?);
                Ok(out)
            }
        }
    }

    fn collect_list(
        &mut self,
        exprs: &[Expr],
        pack: LocalSlot,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let mut out = Vec::new();
        let last = exprs.len().saturating_sub(1);
        for (index, expr) in exprs.iter().enumerate() {
            if index == last && expr.is_multi() {
                out.extend(self.append_multi(expr, pack)?);
            } else {
                let temp = self.fresh_place()?;
                let expr_line = self.line(expr.span());
                out.extend(self.eval(expr, &temp)?);
                out.extend(self.pack_push(pack, &temp, expr_line)?);
                out.extend(self.release(temp, expr_line)?);
            }
        }
        let _ = line;
        Ok(out)
    }

    fn append_multi(&mut self, expr: &Expr, pack: LocalSlot) -> Result<Vec<CoreStmt>, ParseError> {
        match expr {
            Expr::Vararg { span } => self.append_vararg(pack, *span),
            Expr::SuffixChain { base, steps, span } => {
                self.eval_suffix_pack(base, steps, pack, *span)
            }
            other => {
                let temp = self.fresh_place()?;
                let line = self.line(other.span());
                let mut out = self.eval(other, &temp)?;
                out.extend(self.pack_push(pack, &temp, line)?);
                out.extend(self.release(temp, line)?);
                Ok(out)
            }
        }
    }

    fn append_vararg(&mut self, pack: LocalSlot, span: Span) -> Result<Vec<CoreStmt>, ParseError> {
        let Some(arg_pack) = self.arg_pack else {
            return Err(self.fail(span, "vararg is outside a function"));
        };
        let line = self.line(span);
        self.temp_seq += 1;
        let slice = self.alloc(&format!("$varg{}", self.temp_seq))?;
        let created = self.host_call(
            call_runtime::PACK_SLICE,
            vec![var(arg_pack), int(i64::from(self.param_count))],
            &[call_runtime::pack_type(), TypeSchema::Int],
            line,
        )?;
        let mut out = vec![CoreStmt::Let {
            index: slice,
            declared_schema: Some(call_runtime::pack_type()),
            expr: created,
            line,
        }];
        let concat = self.host_call(
            call_runtime::PACK_CONCAT,
            vec![var(pack), var(slice)],
            &[call_runtime::pack_type(), call_runtime::pack_type()],
            line,
        )?;
        out.push(assign(self.discard, concat, line));
        out.extend(self.close_pack(slice, line)?);
        Ok(out)
    }

    fn replace_outcome(&mut self, expr: CoreExpr, line: u32) -> Result<Vec<CoreStmt>, ParseError> {
        let close = self.host_call(
            call_runtime::COMPLETION_CLOSE,
            vec![var(self.outcome)],
            &[call_runtime::completion_type()],
            line,
        )?;
        Ok(vec![
            assign(self.discard, close, line),
            assign(self.outcome, expr, line),
        ])
    }

    fn propagate(&mut self, completion: LocalSlot, line: u32) -> Result<Vec<CoreStmt>, ParseError> {
        let mut out = self.close_expression_owned(completion, line)?;
        out.extend(self.replace_outcome(var(completion), line)?);
        out.push(assign(self.exited, int(1), line));
        if let Some(frame) = self.loops.last() {
            out.push(assign(frame.break_flag, int(1), line));
        }
        out.push(CoreStmt::Break { line });
        Ok(out)
    }

    fn finish_guest(
        &mut self,
        completion: LocalSlot,
        dest: Option<&Place>,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let ok = self.host_call(
            call_runtime::IS_OK,
            vec![var(completion)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let else_branch = self.propagate(completion, line)?;
        let mut then_branch = Vec::new();
        if let Some(dest) = dest {
            let first = self.host_call(
                call_runtime::FIRST,
                vec![var(completion)],
                &[call_runtime::completion_type()],
                line,
            )?;
            then_branch.extend(self.install(dest, first, line)?);
        }
        let close = self.host_call(
            call_runtime::COMPLETION_CLOSE,
            vec![var(completion)],
            &[call_runtime::completion_type()],
            line,
        )?;
        then_branch.push(assign(self.discard, close, line));
        Ok(vec![CoreStmt::IfElse {
            condition: ok,
            then_branch,
            else_branch,
            line,
        }])
    }

    fn finish_compare_guest(
        &mut self,
        completion: LocalSlot,
        dest: &Place,
        line: u32,
    ) -> Result<Vec<CoreStmt>, ParseError> {
        let ok = self.host_call(
            call_runtime::IS_OK,
            vec![var(completion)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let clen = self.host_call(
            call_runtime::COMPLETION_LEN,
            vec![var(completion)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let else_branch = self.propagate(completion, line)?;
        let discard = self.discard;
        let outcome = self.outcome;
        let method = self.alloc("$cmp_method")?;
        let lhs = self.alloc("$cmp_lhs")?;
        let rhs = self.alloc("$cmp_rhs")?;
        let negate = self.alloc("$cmp_negate")?;
        let raw_method = self.host_call(
            call_runtime::COMPLETION_AT,
            vec![var(completion), int(0)],
            &[call_runtime::completion_type(), TypeSchema::Int],
            line,
        )?;
        let raw_lhs = self.host_call(
            call_runtime::COMPLETION_AT,
            vec![var(completion), int(1)],
            &[call_runtime::completion_type(), TypeSchema::Int],
            line,
        )?;
        let raw_rhs = self.host_call(
            call_runtime::COMPLETION_AT,
            vec![var(completion), int(2)],
            &[call_runtime::completion_type(), TypeSchema::Int],
            line,
        )?;
        let raw_negate = self.host_call(
            call_runtime::COMPLETION_AT,
            vec![var(completion), int(3)],
            &[call_runtime::completion_type(), TypeSchema::Int],
            line,
        )?;
        let mut meta_branch = vec![
            self.let_typed(method, value_schema(), raw_method, line),
            self.let_typed(lhs, value_schema(), raw_lhs, line),
            self.let_typed(rhs, value_schema(), raw_rhs, line),
            self.let_typed(negate, value_schema(), raw_negate, line),
        ];
        let close_meta = self.host_call(
            call_runtime::COMPLETION_CLOSE,
            vec![var(completion)],
            &[call_runtime::completion_type()],
            line,
        )?;
        meta_branch.push(assign(discard, close_meta, line));
        self.scratch.completion_live.remove(&completion);
        self.forget_owned(OwnedTransport::Completion(completion));
        meta_branch.extend(self.meta_compare_result(
            method,
            lhs,
            rhs,
            negate,
            Some(dest),
            CompareErrorExit::Propagate,
            discard,
            outcome,
            line,
        )?);
        for slot in [method, lhs, rhs, negate] {
            meta_branch.extend(self.close_value_stmt(discard, slot, line)?);
        }
        let first = self.host_call(
            call_runtime::FIRST,
            vec![var(completion)],
            &[call_runtime::completion_type()],
            line,
        )?;
        let mut fast_branch = self.install(dest, first, line)?;
        let close_fast = self.host_call(
            call_runtime::COMPLETION_CLOSE,
            vec![var(completion)],
            &[call_runtime::completion_type()],
            line,
        )?;
        fast_branch.push(assign(discard, close_fast, line));
        let then_branch = vec![CoreStmt::IfElse {
            condition: CoreExpr::Eq(Box::new(clen), Box::new(int(4))),
            then_branch: meta_branch,
            else_branch: fast_branch,
            line,
        }];
        Ok(vec![CoreStmt::IfElse {
            condition: ok,
            then_branch,
            else_branch,
            line,
        }])
    }

    fn cells_for(&self, span: Span) -> Vec<usize> {
        self.cell_map
            .iter()
            .find(|(key, _)| *key == span)
            .map(|(_, cells)| cells.clone())
            .unwrap_or_default()
    }

    fn binding_owned_by(&self, binding: usize, span: Span) -> bool {
        let Some(binding_span) = self.resolution.bindings.get(binding).map(|item| item.span) else {
            return false;
        };
        innermost_span(&self.cell_map, binding_span) == Some(span)
    }
}

fn span_cell_plan(resolution: &Resolution, chunk: &Chunk) -> Vec<(Span, Vec<usize>)> {
    let mut spans = vec![chunk.span];
    collect_func_spans_block(&chunk.body, &mut spans);
    let mut cells: Vec<(Span, Vec<usize>)> =
        spans.into_iter().map(|span| (span, Vec::new())).collect();
    for use_ in &resolution.uses {
        let Some(binding) = use_.binding else {
            continue;
        };
        let Some(binding_span) = resolution.bindings.get(binding).map(|item| item.span) else {
            continue;
        };
        let Some(owner) = innermost_span(&cells, binding_span) else {
            continue;
        };
        let Some(user) = innermost_span(&cells, use_.span) else {
            continue;
        };
        if owner == user {
            continue;
        }
        for (span, needed) in &mut cells {
            if span_contains(*span, use_.span)
                && span_contains(owner, *span)
                && !needed.contains(&binding)
            {
                needed.push(binding);
            }
        }
    }
    for (_, needed) in &mut cells {
        needed.sort_unstable();
    }
    cells
}

fn innermost_span(cells: &[(Span, Vec<usize>)], point: Span) -> Option<Span> {
    cells
        .iter()
        .map(|(span, _)| *span)
        .filter(|span| span_contains(*span, point))
        .min_by_key(|span| span.end.saturating_sub(span.start))
}

fn span_contains(outer: Span, inner: Span) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

fn collect_func_spans_block(block: &Block, spans: &mut Vec<Span>) {
    for stmt in &block.stmts {
        collect_func_spans_stmt(stmt, spans);
    }
}

fn collect_func_spans_stmt(stmt: &Stmt, spans: &mut Vec<Span>) {
    match stmt {
        Stmt::Do { body, .. } => collect_func_spans_block(body, spans),
        Stmt::While { cond, body, .. } => {
            collect_func_spans_expr(cond, spans);
            collect_func_spans_block(body, spans);
        }
        Stmt::Repeat { body, until, .. } => {
            collect_func_spans_block(body, spans);
            collect_func_spans_expr(until, spans);
        }
        Stmt::If {
            arms, else_body, ..
        } => {
            for arm in arms {
                collect_func_spans_expr(&arm.cond, spans);
                collect_func_spans_block(&arm.body, spans);
            }
            if let Some(body) = else_body {
                collect_func_spans_block(body, spans);
            }
        }
        Stmt::NumericFor {
            start,
            limit,
            step,
            body,
            ..
        } => {
            collect_func_spans_expr(start, spans);
            collect_func_spans_expr(limit, spans);
            if let Some(step) = step {
                collect_func_spans_expr(step, spans);
            }
            collect_func_spans_block(body, spans);
        }
        Stmt::GenericFor { iters, body, .. } => {
            for expr in &iters.exprs {
                collect_func_spans_expr(expr, spans);
            }
            collect_func_spans_block(body, spans);
        }
        Stmt::Local { values, .. } | Stmt::Assign { values, .. } | Stmt::Return { values, .. } => {
            for expr in &values.exprs {
                collect_func_spans_expr(expr, spans);
            }
        }
        Stmt::LocalFunction { func, .. } | Stmt::Function { body: func, .. } => {
            spans.push(func.span);
            collect_func_spans_block(&func.body, spans);
        }
        Stmt::CompoundAssign { value, .. } => collect_func_spans_expr(value, spans),
        Stmt::Call { call, .. } => collect_func_spans_expr(call, spans),
        Stmt::Empty { .. }
        | Stmt::Label { .. }
        | Stmt::Goto { .. }
        | Stmt::Break { .. }
        | Stmt::Continue { .. } => {}
    }
}

fn collect_func_spans_expr(expr: &Expr, spans: &mut Vec<Span>) {
    match expr {
        Expr::Paren { inner, .. } | Expr::Unary { expr: inner, .. } => {
            collect_func_spans_expr(inner, spans)
        }
        Expr::Binary { left, right, .. } => {
            collect_func_spans_expr(left, spans);
            collect_func_spans_expr(right, spans);
        }
        Expr::BinaryChain { base, steps, .. } => {
            collect_func_spans_expr(base, spans);
            for step in steps {
                collect_func_spans_expr(&step.expr, spans);
            }
        }
        Expr::Ternary {
            cond,
            then_expr,
            else_expr,
            ..
        } => {
            collect_func_spans_expr(cond, spans);
            collect_func_spans_expr(then_expr, spans);
            collect_func_spans_expr(else_expr, spans);
        }
        Expr::SuffixChain { base, steps, .. } => {
            collect_func_spans_expr(base, spans);
            for step in steps {
                if let ast::Suffix::Index { key, .. } = step {
                    collect_func_spans_expr(key, spans);
                }
                if let ast::Suffix::Call { args, .. } | ast::Suffix::Method { args, .. } = step {
                    match args {
                        ast::Args::List(list) => {
                            for expr in &list.exprs {
                                collect_func_spans_expr(expr, spans);
                            }
                        }
                        ast::Args::String { .. } => {}
                        ast::Args::Table { fields, .. } => {
                            for field in fields {
                                match field {
                                    ast::Field::Item { value, .. }
                                    | ast::Field::Name { value, .. } => {
                                        collect_func_spans_expr(value, spans);
                                    }
                                    ast::Field::Index { key, value, .. } => {
                                        collect_func_spans_expr(key, spans);
                                        collect_func_spans_expr(value, spans);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        Expr::Function { body, .. } => {
            spans.push(body.span);
            collect_func_spans_block(&body.body, spans);
        }
        Expr::Table { fields, .. } => {
            for field in fields {
                match field {
                    ast::Field::Item { value, .. } => collect_func_spans_expr(value, spans),
                    ast::Field::Name { value, .. } => collect_func_spans_expr(value, spans),
                    ast::Field::Index { key, value, .. } => {
                        collect_func_spans_expr(key, spans);
                        collect_func_spans_expr(value, spans);
                    }
                }
            }
        }
        Expr::Nil { .. }
        | Expr::Bool { .. }
        | Expr::Number { .. }
        | Expr::String { .. }
        | Expr::Vararg { .. }
        | Expr::Name { .. }
        | Expr::ShortFunction { .. } => {}
    }
}

enum Address {
    Name(Place),
    Cell {
        env: LocalSlot,
        cell: u32,
    },
    Field {
        receiver: Place,
        key: Place,
        span: Span,
    },
    Global {
        key: Place,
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

fn once(body: Vec<CoreStmt>, line: u32) -> CoreStmt {
    if body.len() == 1
        && matches!(
            &body[0],
            CoreStmt::While {
                condition: CoreExpr::Bool(true),
                ..
            }
        )
    {
        return body.into_iter().next().expect("checked len == 1");
    }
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

fn float_arithmetic(op: BinOp, left: CoreExpr, right: CoreExpr) -> CoreExpr {
    let (left, right) = (Box::new(left), Box::new(right));
    match op {
        BinOp::Add => CoreExpr::Add(left, right),
        BinOp::Sub => CoreExpr::Sub(left, right),
        BinOp::Mul => CoreExpr::Mul(left, right),
        _ => unreachable!("not a scalar arithmetic operator"),
    }
}

fn numeric_comparison(expr: &Expr) -> Option<(BinOp, &Expr, &Expr)> {
    let (op, left, right) = match expr {
        Expr::Paren { inner, .. } => return numeric_comparison(inner),
        Expr::Binary {
            op, left, right, ..
        } => (*op, left.as_ref(), right.as_ref()),
        Expr::BinaryChain { base, steps, .. } => {
            let [step] = steps.as_slice() else {
                return None;
            };
            (step.op, base.as_ref(), &step.expr)
        }
        _ => return None,
    };
    matches!(
        op,
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge
    )
    .then_some((op, left, right))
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

fn expr_uses_slot(expr: &CoreExpr, slot: LocalSlot) -> bool {
    match expr {
        CoreExpr::Var(other) => *other == slot,
        CoreExpr::Null
        | CoreExpr::Bool(_)
        | CoreExpr::Int(_)
        | CoreExpr::Float(_)
        | CoreExpr::Bytes(_)
        | CoreExpr::String(_) => false,
        CoreExpr::FunctionRef(_, args) => !args.is_empty(),
        CoreExpr::Call(_, _, args, _, _) => args.iter().any(|arg| expr_uses_slot(arg, slot)),
        CoreExpr::LocalCall(callee, _, args, _) => {
            *callee == slot || args.iter().any(|arg| expr_uses_slot(arg, slot))
        }
        CoreExpr::Eq(left, right) | CoreExpr::And(left, right) | CoreExpr::Or(left, right) => {
            expr_uses_slot(left, slot) || expr_uses_slot(right, slot)
        }
        CoreExpr::Not(value) => expr_uses_slot(value, slot),
        CoreExpr::IfElse {
            condition,
            then_expr,
            else_expr,
        } => {
            expr_uses_slot(condition, slot)
                || expr_uses_slot(then_expr, slot)
                || expr_uses_slot(else_expr, slot)
        }
        _ => true,
    }
}

fn stmt_can_exit_without_break(stmt: &Stmt) -> bool {
    matches!(
        stmt,
        Stmt::Do { .. }
            | Stmt::While { .. }
            | Stmt::Repeat { .. }
            | Stmt::If { .. }
            | Stmt::NumericFor { .. }
            | Stmt::GenericFor { .. }
            | Stmt::Goto { .. }
    )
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
    ParseError {
        line: error.physical_line as usize,
        message: error.message,
        span: Some(vm::Span::new(
            0,
            error.span.start as usize,
            error.span.end as usize,
        )),
        code: None,
    }
}

fn fail(source: &str, span: Span, message: impl Into<String>) -> ParseError {
    let lo = (span.start as usize).min(source.len());
    let hi = (span.end as usize).clamp(lo, source.len());
    ParseError {
        line: line_of(source, span) as usize,
        message: message.into(),
        span: Some(vm::Span::new(0, lo, hi)),
        code: None,
    }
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

fn stdlib_op_for(kind: &str) -> Option<i64> {
    Some(match kind {
        "rawget" => stdlib_runtime::OP_RAWGET,
        "__host_new_userdata" => stdlib_runtime::OP_TEST_NEW_USERDATA,
        "__host_record_close" => stdlib_runtime::OP_TEST_RECORD_CLOSE,
        "rawset" => stdlib_runtime::OP_RAWSET,
        "rawequal" => stdlib_runtime::OP_RAWEQUAL,
        "rawlen" => stdlib_runtime::OP_RAWLEN,
        "tonumber" => stdlib_runtime::OP_TONUMBER,
        "next" => stdlib_runtime::OP_NEXT,
        "__ipairs_aux" => stdlib_runtime::OP_IPAIRS_AUX,
        "unpack" | "table.unpack" => stdlib_runtime::OP_TABLE_UNPACK,
        "table.concat" => stdlib_runtime::OP_TABLE_CONCAT,
        "table.pack" => stdlib_runtime::OP_TABLE_PACK,
        "table.insert" => stdlib_runtime::OP_TABLE_INSERT,
        "table.remove" => stdlib_runtime::OP_TABLE_REMOVE,
        "table.maxn" => stdlib_runtime::OP_TABLE_MAXN,
        "table.move" => stdlib_runtime::OP_TABLE_MOVE,
        "string.len" => stdlib_runtime::OP_STRING_LEN,
        "string.byte" => stdlib_runtime::OP_STRING_BYTE,
        "string.char" => stdlib_runtime::OP_STRING_CHAR,
        "string.sub" => stdlib_runtime::OP_STRING_SUB,
        "string.rep" => stdlib_runtime::OP_STRING_REP,
        "string.reverse" => stdlib_runtime::OP_STRING_REVERSE,
        "string.lower" => stdlib_runtime::OP_STRING_LOWER,
        "string.upper" => stdlib_runtime::OP_STRING_UPPER,
        "math.abs" => stdlib_runtime::OP_MATH_ABS,
        "math.floor" => stdlib_runtime::OP_MATH_FLOOR,
        "math.ceil" => stdlib_runtime::OP_MATH_CEIL,
        "math.sqrt" => stdlib_runtime::OP_MATH_SQRT,
        "math.sin" => stdlib_runtime::OP_MATH_SIN,
        "math.cos" => stdlib_runtime::OP_MATH_COS,
        "math.tan" => stdlib_runtime::OP_MATH_TAN,
        "math.asin" => stdlib_runtime::OP_MATH_ASIN,
        "math.acos" => stdlib_runtime::OP_MATH_ACOS,
        "math.atan" => stdlib_runtime::OP_MATH_ATAN,
        "math.atan2" => stdlib_runtime::OP_MATH_ATAN2,
        "math.exp" => stdlib_runtime::OP_MATH_EXP,
        "math.log" => stdlib_runtime::OP_MATH_LOG,
        "math.log10" => stdlib_runtime::OP_MATH_LOG10,
        "math.pow" => stdlib_runtime::OP_MATH_POW,
        "math.fmod" => stdlib_runtime::OP_MATH_FMOD,
        "math.modf" => stdlib_runtime::OP_MATH_MODF,
        "math.frexp" => stdlib_runtime::OP_MATH_FREXP,
        "math.ldexp" => stdlib_runtime::OP_MATH_LDEXP,
        "math.deg" => stdlib_runtime::OP_MATH_DEG,
        "math.rad" => stdlib_runtime::OP_MATH_RAD,
        "math.min" => stdlib_runtime::OP_MATH_MIN,
        "math.max" => stdlib_runtime::OP_MATH_MAX,
        "math.sinh" => stdlib_runtime::OP_MATH_SINH,
        "math.cosh" => stdlib_runtime::OP_MATH_COSH,
        "math.tanh" => stdlib_runtime::OP_MATH_TANH,
        _ => return None,
    })
}

#[cfg(test)]
mod feature_exit_stage_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn exclusive_stage_dir(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::var_os("TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        loop {
            let ticket = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = root.join(format!("{label}-{}-{ticket}", std::process::id()));
            match std::fs::create_dir(&dir) {
                Ok(()) => return dir,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("claim {label} dir: {error}"),
            }
        }
    }

    #[test]
    fn obs6_bad_lower_fixture_passes_admit_unit_and_fails_in_probe_module_cost() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/luajit/feature_exit/deferred_lowering_failure/lib/bad_lower.lua");
        let source = std::fs::read_to_string(&path).expect("read bad_lower.lua");

        // Stage 1: real lexer + parser + resolver analysis must succeed.
        let unit = analysis::analyze(&source)
            .expect("bad_lower.lua must pass lexer, parser, and resolver analysis");
        assert!(
            unit.resolution().errors.is_empty(),
            "bad_lower.lua must have zero resolver errors: {:?}",
            unit.resolution().errors
        );
        assert!(
            unit.resolution().limits.is_empty(),
            "bad_lower.lua must have zero lexical limit errors: {:?}",
            unit.resolution().limits
        );

        // Stage 2: real production admit_unit must accept the analyzed unit.
        admit_unit(&source, &unit).expect("bad_lower.lua must pass production admit_unit");

        // Stage 3: real production Lowerer::probe_module_cost must reject it in lowering.
        let catalog = host_owner::value_catalog().expect("value catalog");
        let table_catalog = host_owner::table_catalog().expect("table catalog");
        let call_catalog = host_owner::call_catalog().expect("call catalog");
        let mut shared_calls = Vec::new();
        let err = Lowerer::probe_module_cost(
            &source,
            &unit,
            Arc::new(NumberPlan::analyze(unit.chunk(), unit.resolution())),
            catalog,
            table_catalog,
            call_catalog,
            &mut shared_calls,
        )
        .expect_err("bad_lower.lua must fail specifically in Lowerer::probe_module_cost");
        assert!(
            err.message
                .contains("number literal is not a Lua number: 1LL"),
            "unexpected probe_module_cost error: {err:?}"
        );
        println!(
            "OBS6_STAGE_PROOF: analyze=ok admit_unit=ok probe_module_cost_err=line {}: {}",
            err.line, err.message
        );
    }

    #[test]
    fn obs7_near_limit_module_set_measures_real_lowering_budget_and_env_discovery() {
        use std::fmt::Write as _;

        // Keep all boxed table reads live until calc sums them. Literal
        // locals no longer create the intended pressure under scalar lowering.
        const TERMS: usize = 32;
        let mut module = String::from("local function calc(input)\n");
        for i in 1..=TERMS {
            writeln!(module, "  local b{i} = input[{i}]").unwrap();
        }
        module.push_str("  return b1");
        for i in 2..=TERMS {
            write!(module, " + b{i}").unwrap();
        }
        module.push_str("\nend\nreturn { calc = calc, base = 1 }\n");
        let module = module.as_str();

        let measure_entry = |label: &str, entry_source: &str, module_count: usize| {
            let root = exclusive_stage_dir(label);
            let lib_dir = root.join("lib");
            std::fs::create_dir_all(&lib_dir).expect("create lib dir");
            for index in 0..module_count {
                std::fs::write(lib_dir.join(format!("m{index}.lua")), module)
                    .expect("write module");
            }
            let entry_path = root.join("main.lua");
            std::fs::write(&entry_path, entry_source).expect("write entry");

            let unit = analysis::analyze(entry_source).expect("analyze entry");
            admit_unit(entry_source, &unit).expect("admit entry");
            let reaches_globals = chunk_reaches_standard_globals(entry_source, unit.resolution());
            let scan = if reaches_globals {
                scan_lua_modules(&root, &entry_path)
            } else {
                ModuleScan::default()
            };
            let prepared = prepare_modules(&scan);
            let catalog = host_owner::value_catalog().expect("value catalog");
            let table_catalog = host_owner::table_catalog().expect("table catalog");
            let call_catalog = host_owner::call_catalog().expect("call catalog");
            let mut shared_calls = Vec::new();
            let mut per_module_probe = Vec::new();
            for item in &prepared {
                if let Some(mod_unit) = item.unit.as_ref() {
                    let cost = Lowerer::probe_module_cost(
                        item.source,
                        mod_unit,
                        Arc::new(NumberPlan::analyze(mod_unit.chunk(), mod_unit.resolution())),
                        Arc::clone(&catalog),
                        Arc::clone(&table_catalog),
                        Arc::clone(&call_catalog),
                        &mut shared_calls,
                    )
                    .expect("module must lower");
                    per_module_probe.push(cost);
                }
            }
            let mut lower = Lowerer::new(
                entry_source,
                unit.resolution(),
                catalog,
                table_catalog,
                call_catalog,
            )
            .expect("lowerer new");
            let ir = lower
                .finish(unit.chunk(), &prepared, &scan.exclusions)
                .expect("lower finish");
            let final_logical = lower.local_total;
            assert_eq!(
                ir.locals, final_logical,
                "FrontendIr.locals must match Lowerer.local_total"
            );
            let core_frame = if reaches_globals {
                let compiled = vm::compile_source_file_with_options(
                    &entry_path,
                    pd_vm_compat_frontends::strict_lua_compile_options().expect("strict options"),
                )
                .expect("entry must compile through Core");
                let root_slots = compiled.program.local_count;
                assert_eq!(
                    compiled.locals, root_slots,
                    "{label}: CompiledProgram.locals must match Program.local_count"
                );
                let max_proto_slots = compiled
                    .program
                    .callable_prototypes
                    .iter()
                    .map(|proto| proto.frame_local_count)
                    .max()
                    .unwrap_or(0);
                Some((root_slots, max_proto_slots))
            } else {
                None
            };
            (
                reaches_globals,
                per_module_probe,
                lower.last_catalog_pre_local_total,
                lower.last_catalog_peak_checked_local_total,
                lower.last_catalog_post_local_total,
                lower.last_catalog_over_budget,
                final_logical,
                lower.last_catalog_retained_modules,
                lower.last_catalog_deferred_failures,
                core_frame,
            )
        };

        let (g_reaches, g_probes, g_pre, g_peak, g_post, g_over, g_final, _g_ret, _g_def, _g_frame) =
            measure_entry(
                "lua-stage-obs7-g",
                "local escaped = _G\nreturn escaped\n",
                4,
            );
        let (
            env_reaches,
            env_probes,
            env_pre,
            env_peak,
            env_post,
            env_over,
            env_final,
            _env_ret,
            _env_def,
            _env_frame,
        ) = measure_entry(
            "lua-stage-obs7-env",
            "local escaped = _ENV\nreturn escaped\n",
            4,
        );
        let (
            shadow_reaches,
            shadow_probes,
            shadow_pre,
            shadow_peak,
            shadow_post,
            shadow_over,
            shadow_final,
            _shadow_ret,
            _shadow_def,
            _shadow_frame,
        ) = measure_entry(
            "lua-stage-obs7-shadow",
            "local _G = { local_only = 1 }\nlocal _ENV = { local_only = 2 }\nreturn _G.local_only, _ENV.local_only\n",
            4,
        );
        println!(
            "OBS7_BUDGET_PROOF: budget={} g=(reaches={}, probes={:?}, pre_catalog={}, peak_checked={}, margin={}, post_catalog={}, over_budget={}, final_logical={}) env=(reaches={}, probes={:?}, pre_catalog={}, peak_checked={}, margin={}, post_catalog={}, over_budget={}, final_logical={}) shadow=(reaches={}, probes={:?}, pre_catalog={}, peak_checked={}, post_catalog={}, over_budget={}, final_logical={})",
            MODULE_LOCAL_BUDGET,
            g_reaches,
            g_probes,
            g_pre,
            g_peak,
            MODULE_LOCAL_BUDGET - g_peak,
            g_post,
            g_over,
            g_final,
            env_reaches,
            env_probes,
            env_pre,
            env_peak,
            MODULE_LOCAL_BUDGET - env_peak,
            env_post,
            env_over,
            env_final,
            shadow_reaches,
            shadow_probes,
            shadow_pre,
            shadow_peak,
            shadow_post,
            shadow_over,
            shadow_final,
        );
        assert!(g_reaches, "escaped _G must reach standard globals");
        assert!(env_reaches, "unshadowed _ENV must reach standard globals");
        assert!(
            !shadow_reaches,
            "lexical _G/_ENV shadowing must not trigger catalog"
        );
        assert_eq!(g_probes.len(), 4);
        assert_eq!(env_probes.len(), 4);
        assert!(shadow_probes.is_empty());
        assert!(
            !g_over && !env_over && !shadow_over,
            "all 4 modules must be accepted without over-budget deferral"
        );
        // Real charge includes entry + catalog setup overhead (`pre_catalog > 0`),
        // approaches the unchanged 176 cap within an explicit small margin (<= 12),
        // and a 5th identical module would immediately exceed MODULE_LOCAL_BUDGET.
        assert!(g_pre > 0 && env_pre == g_pre);
        assert!(g_peak <= MODULE_LOCAL_BUDGET && MODULE_LOCAL_BUDGET - g_peak <= 12);
        assert!(env_peak <= MODULE_LOCAL_BUDGET && MODULE_LOCAL_BUDGET - env_peak <= 12);
        assert!(g_post <= MODULE_LOCAL_BUDGET && env_post == g_post);
        assert!(
            g_post + g_probes[0] > MODULE_LOCAL_BUDGET,
            "4-module fixture must be maximal under budget {MODULE_LOCAL_BUDGET}: post={g_post}, next_probe={}",
            g_probes[0]
        );
        assert!(shadow_post == 0 && shadow_final < g_final && shadow_final < env_final);

        // 5-module over-budget refusal proof for both `_G` and `_ENV`:
        // exercises the real `checked > MODULE_LOCAL_BUDGET` refusal branch in
        // `build_require_tables`, verifies the first 4 modules are retained, the
        // 5th module is recorded as a deferred failure, `last_catalog_over_budget`
        // is true, and the final Core physical frame stays within 256 slots.
        const SHORT_OPERAND_LIMIT: usize = (u8::MAX as usize) + 1;
        let expected_retained = vec![
            "lib/m0.lua".to_string(),
            "lib/m1.lua".to_string(),
            "lib/m2.lua".to_string(),
            "lib/m3.lua".to_string(),
        ];
        for (tag, entry_source) in [
            ("g5", "local escaped = _G\nreturn escaped\n"),
            ("env5", "local escaped = _ENV\nreturn escaped\n"),
        ] {
            let (
                reaches,
                probes,
                pre,
                peak,
                post,
                over,
                final_logical,
                retained,
                deferred,
                core_frame,
            ) = measure_entry(&format!("lua-stage-obs7-{tag}"), entry_source, 5);
            let (root_slots, max_proto_slots) =
                core_frame.expect("5-module entry must compile through Core");
            println!(
                "OBS7_FIVE_MODULE_REFUSAL_PROOF: tag={} budget={} reaches={} probes={:?} pre_catalog={} peak_checked={} post_catalog={} over_budget={} retained={:?} deferred_modules={:?} final_logical={} core_root_slots={} core_max_proto_slots={} short_operand_limit={}",
                tag,
                MODULE_LOCAL_BUDGET,
                reaches,
                probes,
                pre,
                peak,
                post,
                over,
                retained,
                deferred.iter().map(|(m, _)| m.as_str()).collect::<Vec<_>>(),
                final_logical,
                root_slots,
                max_proto_slots,
                SHORT_OPERAND_LIMIT,
            );
            assert!(reaches, "{tag}: entry must reach standard globals");
            assert_eq!(probes.len(), 5, "{tag}: all 5 modules must be probed");
            assert!(
                over,
                "{tag}: 5th module must trigger last_catalog_over_budget == true"
            );
            assert!(
                peak > MODULE_LOCAL_BUDGET,
                "{tag}: 5th module checked local total must exceed {MODULE_LOCAL_BUDGET}, got {peak}"
            );
            assert!(
                post <= MODULE_LOCAL_BUDGET,
                "{tag}: post-catalog local total must remain <= {MODULE_LOCAL_BUDGET}, got {post}"
            );
            assert_eq!(
                retained, expected_retained,
                "{tag}: first 4 modules must still be retained when 5th is refused"
            );
            assert_eq!(
                deferred.len(),
                1,
                "{tag}: exactly the 5th module must be recorded as a deferred failure: {deferred:?}"
            );
            assert_eq!(deferred[0].0, "lib/m4.lua");
            assert!(
                deferred[0]
                    .1
                    .contains("module catalog local budget exhausted"),
                "{tag}: deferred failure detail must record budget exhaustion, got: {}",
                deferred[0].1
            );
            let frame_limit = SHORT_OPERAND_LIMIT.min(vm::MAX_FRAME_LOCAL_COUNT);
            assert!(
                root_slots <= frame_limit,
                "{tag}: final Core root physical frame must stay <= {frame_limit}, got {root_slots}"
            );
            assert!(
                max_proto_slots <= frame_limit,
                "{tag}: final Core prototype physical frame must stay <= {frame_limit}, got {max_proto_slots}"
            );
        }
    }
}
