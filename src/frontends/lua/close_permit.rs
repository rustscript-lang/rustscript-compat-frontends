//! Tests-only transaction. This module is included by the compiler harness,
//! never by the library or any public execution mode.

use super::{emit, host_owner, plan};
use crate::heap::{HandleKind, LuaTableResource, TableCloseEvent, TableRef};
use plan::userdata_callable::InstallOnlyShape;
use std::{path::Path, sync::Arc};
use vm::execution_scope::{ScopeCloseOutcome, ScopeState};
use vm::resource::{ResourceCloseReason, ResourceErrorCode};
use vm::{
    CallableKind, CallableTarget, CallableValue, CompileSourceFileOptions, FrontendId, FrontendIr,
    FrontendTypingPolicy, HostApiCatalog, OpCode, ParseError, ParsePhase, Program, SourceFlavor,
    SourceFrontendContext, SourceFrontendDescriptor, SourcePathError, SourcePlugin, TypeSchema,
    Value, Vm, VmStatus,
};

const LUA_FRONTEND_ID: FrontendId = FrontendId::new("lua");
const LUA_FLAVOR: SourceFlavor = SourceFlavor::Plugin(LUA_FRONTEND_ID);

fn seal(source: &str, catalog: &HostApiCatalog) -> Result<plan::PlannedUnit, ParseError> {
    let plan = plan::seal_source(source, catalog).map_err(|error| ParseError {
        line: error.line as usize,
        message: error.to_string(),
        span: Some(vm::Span::new(
            0,
            error.span.start as usize,
            error.span.end as usize,
        )),
        code: None,
    })?;
    if InstallOnlyShape::from_plan(&plan).is_none() {
        return Err(ParseError::at_line(1, "not a sealed install-only source"));
    }
    Ok(plan)
}

struct InstallPlugin;

impl SourcePlugin for InstallPlugin {
    fn descriptor(&self) -> SourceFrontendDescriptor {
        SourceFrontendDescriptor {
            id: LUA_FRONTEND_ID,
            extensions: &["lua"],
            typing_policy: FrontendTypingPolicy::Dynamic,
            supports_ownership_checking: false,
        }
    }

    fn parse_module_imports(
        &self,
        source: &str,
        _: &Path,
        _context: &SourceFrontendContext<'_>,
    ) -> Result<Vec<vm::ModuleImport>, SourcePathError> {
        let catalog = host_owner::catalog()
            .map_err(|error| ParseError::at_line(1, error.to_string()))
            .map_err(|error| SourcePathError::Source(vm::SourceError::Parse(error)))?;
        seal(source, &catalog)
            .map_err(|error| SourcePathError::Source(vm::SourceError::Parse(error)))?;
        Ok(Vec::new())
    }

    fn parse_source(
        &self,
        source: &str,
        _context: &SourceFrontendContext<'_>,
    ) -> Result<FrontendIr, ParseError> {
        let catalog =
            host_owner::catalog().map_err(|error| ParseError::at_line(1, error.to_string()))?;
        let plan = seal(source, &catalog)?;
        let ir = emit::emit(&plan).map_err(|error| ParseError::at_line(1, error.to_string()))?;
        check_slots(
            InstallOnlyShape::from_plan(&plan).expect("checked seal"),
            &ir,
        )
        .map_err(|error| ParseError::at_line(1, error))?;
        Ok(ir)
    }
}

#[derive(Clone, Copy)]
#[repr(u8)]
enum Role {
    Caller,
    Lexical,
    Parameter,
    Metatable,
    InstallDiscard,
    Table,
    Peer,
    StoreDiscard,
}

const DATA_SLOTS: usize = 8;

fn check_slots(shape: &InstallOnlyShape, ir: &FrontendIr) -> Result<(), &'static str> {
    if ir.locals > DATA_SLOTS {
        return Err("IR exceeds eight data slots");
    }
    if ir.locals != DATA_SLOTS || ir.local_bindings.len() != DATA_SLOTS {
        return Err("IR data local inventory");
    }
    for (slot, binding) in shape.slots.iter().enumerate() {
        let expected = match binding {
            Some(id) => format!("$lua.binding.{id}"),
            None if slot == Role::InstallDiscard as usize => "$lua.ignored".into(),
            None if slot == Role::StoreDiscard as usize => "__userdata_store_result".into(),
            None => return Err("IR data local role"),
        };
        if !ir
            .local_bindings
            .iter()
            .any(|(name, physical)| name == &expected && *physical as usize == slot)
        {
            return Err("IR data local role");
        }
    }
    Ok(())
}

struct SealedInstallRun {
    source: Box<str>,
    shape: InstallOnlyShape,
    program: Arc<Program>,
    sites: CertifiedSites,
}

fn issue(path: &Path, source: Box<str>) -> Result<SealedInstallRun, Box<dyn std::error::Error>> {
    if path.extension().and_then(std::ffi::OsStr::to_str) != Some("lua") {
        return Err("expected a single .lua source snapshot".into());
    }
    // catalog() returns clones of the same immutable catalog in discovery,
    // lowering and here. Only the successful in-compiler seal emits IR.
    let catalog = host_owner::catalog()?;
    let plan = seal(&source, &catalog).map_err(|error| error.message)?;
    let compiled = vm::compile_source_at_path_with_flavor_and_options(
        path,
        &source,
        LUA_FLAVOR,
        CompileSourceFileOptions::new().with_source_plugin(&InstallPlugin),
    )?;
    let program = Arc::new(compiled.program.with_local_count(compiled.locals));
    let sites = certify(&plan, &program)?;
    let shape = InstallOnlyShape::from_plan(&plan)
        .expect("checked seal")
        .clone();
    Ok(SealedInstallRun {
        source,
        shape,
        program,
        sites,
    })
}

#[derive(Debug)]
struct CertifiedSites {
    root_ret: usize,
    post_ret: usize,
    child_end: usize,
    first_child_call: usize,
}

fn certify(plan: &plan::PlannedUnit, program: &Program) -> Result<CertifiedSites, String> {
    let shape = InstallOnlyShape::from_plan(plan).ok_or("missing install-only shape")?;
    let imports = plan.project_imports().map_err(|error| error.to_string())?;
    if imports.len() != program.imports.len()
        || imports.len() != program.host_import_schemas().len()
    {
        return Err("ordered import inventory".into());
    }
    for (index, expected) in imports.iter().enumerate() {
        let import = &program.imports[index];
        if import.name != expected.name
            || import.arity != expected.arity
            || !matches!(
                (&expected.return_type, import.return_type),
                (vm::HostTypeSchema::Null, vm::ValueType::Null)
                    | (vm::HostTypeSchema::Bool, vm::ValueType::Bool)
                    | (vm::HostTypeSchema::Unknown, vm::ValueType::Unknown)
            )
            || program.host_import_schemas()[index].as_ref() != Some(&expected.schema)
        {
            return Err(format!("ordered import {index}"));
        }
    }
    let import = |id| {
        let target = &plan.call(id).ok_or("missing sealed call")?.target;
        let index = imports
            .iter()
            .position(|import| import.name == target.name && import.schema == target.schema)
            .ok_or("sealed call does not map to an import")?;
        Ok::<_, &str>(Expected::Call(
            u16::try_from(index).map_err(|_| "import index overflow")?,
            imports[index].arity,
        ))
    };
    let [caller, meta, install, table, peer, store, compare] = shape.calls.map(import);

    let [binding] = program.root_callable_bindings.as_slice() else {
        return Err("root callable binding inventory".into());
    };
    let [prototype] = program.callable_prototypes.as_slice() else {
        return Err("child prototype inventory".into());
    };
    let [child] = program.script_functions.as_slice() else {
        return Err("script function inventory".into());
    };
    let hidden = DATA_SLOTS as u8;
    let entry = child.entry_ip as usize;
    let end = child.end_ip as usize;
    if !program.exported_callables.is_empty()
        || binding.prototype_id != 0
        || binding.local_slot != u16::from(hidden)
        || program.local_count != DATA_SLOTS + 1
    {
        return Err("root callable metadata".into());
    }
    if prototype.kind != CallableKind::FunctionItem
        || prototype.target != CallableTarget::ScriptFunction(0)
        || prototype.arity != 1
        || prototype.self_slot != Some(binding.local_slot)
        || prototype.parameter_slots != [Role::Parameter as u16]
        || prototype.frame_local_count != DATA_SLOTS + 1
        || !prototype.capture_slots.is_empty()
        || !prototype.capture_source_slots.is_empty()
        || !prototype.capture_modes.is_empty()
        || prototype.schema
            != Some(TypeSchema::Callable {
                params: vec![TypeSchema::Float],
                result: Box::new(TypeSchema::Bytes),
            })
    {
        return Err(format!("child frame metadata: {prototype:?}"));
    }
    if !(0 < entry && entry < end && end == program.code.len()) {
        return Err("child code range".into());
    }
    let caller_id = binding_bits(shape, Role::Caller);
    let peer_id = binding_bits(shape, Role::Peer);
    use Expected::{Bytes, Call, Float, Load, Ret, Store};
    use Role::{Caller, InstallDiscard, Lexical, Metatable, Parameter, Peer, StoreDiscard, Table};
    let root = certify_frame(
        program,
        0..entry,
        1 << hidden,
        &[
            Float(caller_id),
            caller?,
            Store(Caller as u8),
            Load(hidden),
            Store(Lexical as u8),
            meta?,
            Store(Metatable as u8),
            Float(caller_id),
            Load(Metatable as u8),
            Load(Lexical as u8),
            install?,
            Store(InstallDiscard as u8),
            Ret,
        ],
    )?;
    let child = certify_frame(
        program,
        entry..end,
        1 << Parameter as u8,
        &[
            table?,
            Store(Table as u8),
            Float(peer_id),
            peer?,
            Store(Peer as u8),
            Load(Table as u8),
            Float(1.0_f64.to_bits()),
            Load(Parameter as u8),
            store?,
            Store(StoreDiscard as u8),
            Load(Table as u8),
            Float(1.0_f64.to_bits()),
            Load(Parameter as u8),
            compare?,
            Call(0xFFA1, 1),
            Bytes,
            Ret,
        ],
    )?;
    Ok(CertifiedSites {
        root_ret: root.ret,
        post_ret: entry,
        child_end: end,
        first_child_call: child.first_call,
    })
}

fn binding_bits(shape: &InstallOnlyShape, role: Role) -> u64 {
    (shape.slots[role as usize].expect("sealed binding role") as f64).to_bits()
}

#[derive(Clone, Copy, Debug)]
enum Expected {
    Load(u8),
    Store(u8),
    Call(u16, u8),
    Float(u64),
    Bytes,
    Ret,
}

#[derive(Clone, Copy)]
struct Insn<'a> {
    op: OpCode,
    args: &'a [u8],
    next: usize,
}

impl<'a> Insn<'a> {
    fn at(code: &'a [u8], ip: usize) -> Option<Self> {
        let op = OpCode::try_from(*code.get(ip)?).ok()?;
        let next = ip + 1 + op.operand_len();
        Some(Self {
            op,
            args: code.get(ip + 1..next)?,
            next,
        })
    }

    fn constant(self, program: &Program) -> Option<&Value> {
        (self.op == OpCode::Ldc).then_some(())?;
        program
            .constants
            .get(u32::from_le_bytes(self.args.try_into().ok()?) as usize)
    }

    fn matches(self, op: Expected, program: &Program) -> bool {
        match op {
            Expected::Load(slot) => self.op == OpCode::Ldloc && self.args == [slot],
            Expected::Store(slot) => self.op == OpCode::Stloc && self.args == [slot],
            Expected::Call(id, arity) => {
                let [lo, hi] = id.to_le_bytes();
                self.op == OpCode::Call && self.args == [lo, hi, arity]
            }
            Expected::Float(bits) => {
                matches!(self.constant(program), Some(Value::Float(value)) if value.to_bits() == bits)
            }
            Expected::Bytes => {
                matches!(self.constant(program), Some(Value::Bytes(value)) if value.as_slice() == [1, 2, 2, 0, 0, 255])
            }
            Expected::Ret => self.op == OpCode::Ret,
        }
    }
}

struct FrameSites {
    first_call: usize,
    ret: usize,
}

fn certify_frame(
    program: &Program,
    range: std::ops::Range<usize>,
    mut defined: u16,
    expected: &[Expected],
) -> Result<FrameSites, String> {
    let code = &program.code[..range.end];
    let mut ip = range.start;
    let mut first_call = None;
    let mut ret = None;
    for (i, &step) in expected.iter().enumerate() {
        loop {
            let insn =
                Insn::at(code, ip).ok_or_else(|| format!("decode at {ip}, expected {step:?}"))?;
            if insn.matches(step, program) {
                match step {
                    Expected::Store(slot) => defined |= 1 << slot,
                    Expected::Call(..) => {
                        first_call.get_or_insert(ip);
                    }
                    Expected::Ret => ret = Some(ip),
                    _ => {}
                }
                ip = insn.next;
                break;
            }
            // Clearing is stack-neutral. A defined role can be nulled only
            // once its remaining required uses in this frame are exhausted.
            if matches!(insn.constant(program), Some(Value::Null))
                && let Some(clear) = Insn::at(code, insn.next)
                && clear.op == OpCode::Stloc
                && let [slot] = clear.args
                && *slot <= DATA_SLOTS as u8
                && defined & (1 << slot) != 0
                && !expected[i..]
                    .iter()
                    .any(|op| matches!(op, Expected::Load(read) if read == slot))
            {
                ip = clear.next;
                continue;
            }
            return Err(format!(
                "at {ip}: expected {step:?}, got {:?} {:?}",
                insn.op, insn.args
            ));
        }
    }
    if ip != range.end {
        return Err(format!("extra frame code at {ip}"));
    }
    Ok(FrameSites {
        first_call: first_call.ok_or("missing first call")?,
        ret: ret.ok_or("missing Ret")?,
    })
}

enum RunState {
    AwaitRootHalt,
    Observed(host_owner::CloseRootGraph),
    Spent,
    Revoked,
}

struct CloseRun {
    sealed: SealedInstallRun,
    vm: Vm,
    origin: host_owner::CloseRootOrigin,
    state: RunState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TableIdentity {
    domain: u64,
    slot: u32,
    generation: u32,
    kind: HandleKind,
}

impl From<TableRef> for TableIdentity {
    fn from(table: TableRef) -> Self {
        Self {
            domain: table.domain(),
            slot: table.slot(),
            generation: table.generation(),
            kind: table.kind(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseEventSnapshot {
    Begin {
        table: TableIdentity,
        reason: ResourceCloseReason,
    },
    Poll {
        table: TableIdentity,
    },
}

impl From<TableCloseEvent> for CloseEventSnapshot {
    fn from(event: TableCloseEvent) -> Self {
        match event {
            TableCloseEvent::Begin { table, reason } => Self::Begin {
                table: table.into(),
                reason,
            },
            TableCloseEvent::Poll { table } => Self::Poll {
                table: table.into(),
            },
        }
    }
}

#[derive(Clone, Debug)]
struct ScopeSnapshot {
    arena: u64,
    state: ScopeState,
    terminal: Option<ScopeCloseOutcome>,
    reason: Option<ResourceCloseReason>,
    failed: usize,
    resources: (usize, bool), // occupied, is_empty
    operations: (usize, bool),
    original: Result<(), ResourceErrorCode>,
    events: Vec<CloseEventSnapshot>,
}

impl ScopeSnapshot {
    fn read(vm: &mut Vm, original: &host_owner::OriginalMetatableClose) -> Self {
        let scope = &*vm.execution_scope();
        let resources = scope.resources();
        let operations = scope.operations();
        Self {
            arena: resources.arena_id(),
            state: scope.state(),
            terminal: scope.terminal().cloned(),
            reason: scope.close_reason(),
            failed: scope.failed_count(),
            resources: (resources.len(), resources.is_empty()),
            operations: (operations.len(), operations.is_empty()),
            original: resources
                .typed::<LuaTableResource>(original.handle)
                .map(|_| ())
                .map_err(|error| error.code()),
            events: original
                .probe
                .lock()
                .unwrap()
                .iter()
                .copied()
                .map(Into::into)
                .collect(),
        }
    }

    fn check_before(&self, arena: u64) -> Result<(), &'static str> {
        require([
            ("original_arena", self.arena == arena),
            ("scope_active", self.state == ScopeState::Active),
            (
                "scope_not_closing",
                self.terminal.is_none() && self.reason.is_none() && self.failed == 0,
            ),
            ("one_resource", self.resources == (1, false)),
            ("no_operations", self.operations == (0, true)),
            ("original_handle_open", self.original == Ok(())),
            ("probe_initially_empty", self.events.is_empty()),
        ])
    }

    fn check_after(&self, arena: u64, table: TableIdentity) -> Result<(), &'static str> {
        let mut begins = self
            .events
            .iter()
            .filter(|event| matches!(event, CloseEventSnapshot::Begin { .. }));
        let begin_once = begins.next()
            == Some(&CloseEventSnapshot::Begin {
                table,
                reason: ResourceCloseReason::VmDrop,
            })
            && begins.next().is_none();
        require([
            ("same_arena", self.arena == arena),
            ("scope_quiescent", self.state == ScopeState::Quiescent),
            (
                "scope_success",
                self.terminal == Some(ScopeCloseOutcome::Success),
            ),
            (
                "scope_reason_vm_drop",
                self.reason == Some(ResourceCloseReason::VmDrop),
            ),
            ("scope_no_cleanup_failures", self.failed == 0),
            ("resource_registry_empty", self.resources == (0, true)),
            ("operation_registry_empty", self.operations == (0, true)),
            (
                "original_handle_closed",
                self.original == Err(ResourceErrorCode::ResourceAlreadyClosed),
            ),
            ("original_begin_once_vm_drop", begin_once),
            (
                "original_poll_zero",
                !self
                    .events
                    .iter()
                    .any(|event| matches!(event, CloseEventSnapshot::Poll { .. })),
            ),
        ])
    }
}

fn require<const N: usize>(conditions: [(&'static str, bool); N]) -> Result<(), &'static str> {
    conditions
        .into_iter()
        .find_map(|(name, holds)| (!holds).then_some(name))
        .map_or(Ok(()), Err)
}

#[derive(Debug)]
struct ShutdownObservation {
    before: ScopeSnapshot,
    after: ScopeSnapshot,
    table: TableIdentity,
}

impl ShutdownObservation {
    fn validate(&self) -> Result<(), &'static str> {
        self.after.check_after(self.before.arena, self.table)
    }
}

#[derive(Debug)]
enum ShutdownError {
    NotRootHalted,
    Spent,
    Revoked,
    Revalidate(Box<dyn std::error::Error>),
    Arm(vm::VmError),
    Preflight(&'static str, Box<ScopeSnapshot>),
    Postcondition(&'static str, Box<ShutdownObservation>),
}

impl std::fmt::Display for ShutdownError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRootHalted | Self::Spent | Self::Revoked => write!(f, "{self:?}"),
            Self::Revalidate(error) => write!(f, "revalidate: {error}"),
            Self::Arm(error) => write!(f, "arm: {error}"),
            Self::Preflight(name, before) => write!(f, "preflight {name}: {before:?}"),
            Self::Postcondition(name, observation) => {
                write!(f, "postcondition {name}: {observation:?}")
            }
        }
    }
}

impl CloseRun {
    fn new(sealed: SealedInstallRun) -> Result<Self, vm::VmError> {
        let (vm, origin) = host_owner::CloseRootOrigin::bind(Arc::clone(&sealed.program))?;
        if vm.ip() != 0 || !std::ptr::eq(vm.program(), sealed.program.as_ref()) {
            return Err(vm::VmError::HostError(
                "close permit original VM entry".into(),
            ));
        }
        Ok(Self {
            sealed,
            vm,
            origin,
            state: RunState::AwaitRootHalt,
        })
    }

    fn run_root(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        match self.state {
            RunState::AwaitRootHalt => self.state = RunState::Revoked,
            RunState::Observed(_) => {
                self.state = RunState::Revoked;
                return Err("close permit root already ran".into());
            }
            RunState::Spent | RunState::Revoked => return Err("close permit is terminal".into()),
        }
        // Moving out of Await before any work makes every early return terminal.
        if !std::ptr::eq(self.vm.program(), self.sealed.program.as_ref()) || self.vm.ip() != 0 {
            return Err("close permit original VM entry".into());
        }
        self.origin.check(&mut self.vm)?;
        match host_owner::Collection::run_vm(&mut self.vm, None)? {
            VmStatus::Halted => self.state = RunState::Observed(self.read_halt_graph()?),
            status => return Err(format!("close permit expected root Halt, got {status:?}").into()),
        }
        Ok(())
    }

    fn read_halt_graph(
        &mut self,
    ) -> Result<host_owner::CloseRootGraph, Box<dyn std::error::Error>> {
        if !std::ptr::eq(self.vm.program(), self.sealed.program.as_ref()) {
            return Err("close permit original Program Arc".into());
        }
        if self.vm.ip() != self.sealed.sites.post_ret
            || !self.vm.execution_frames().is_empty()
            || !self.vm.stack().is_empty()
        {
            return Err("close permit certified root halt boundary".into());
        }
        // The live hidden slot was checked by the unchanged install adapter.
        // Complete code certification and exclusive VM ownership connect that
        // input to the raw closure at this Halt; the hidden slot may be gone.
        Ok(self
            .origin
            .observe(&mut self.vm, binding_bits(&self.sealed.shape, Role::Caller))?)
    }

    fn take(&mut self) -> Result<(Arc<CallableValue>, Value), Box<dyn std::error::Error>> {
        self.take_graph()
            .map(host_owner::CloseRootGraph::into_observation)
    }

    fn take_graph(&mut self) -> Result<host_owner::CloseRootGraph, Box<dyn std::error::Error>> {
        if !matches!(self.state, RunState::Observed(_)) {
            return Err("close permit has no unspent observation".into());
        }
        let current = match self.read_halt_graph() {
            Ok(graph) => graph,
            Err(error) => {
                self.state = RunState::Revoked;
                return Err(error);
            }
        };
        if !matches!(&self.state, RunState::Observed(original) if *original == current) {
            self.state = RunState::Revoked;
            return Err("close permit original installed graph changed".into());
        }
        let RunState::Observed(original) = std::mem::replace(&mut self.state, RunState::Spent)
        else {
            unreachable!("observed immediately before spending");
        };
        Ok(original)
    }

    fn shutdown_after_install(&mut self) -> Result<ShutdownObservation, ShutdownError> {
        match self.state {
            RunState::AwaitRootHalt => {
                self.state = RunState::Revoked;
                return Err(ShutdownError::NotRootHalted);
            }
            RunState::Spent => return Err(ShutdownError::Spent),
            RunState::Revoked => return Err(ShutdownError::Revoked),
            RunState::Observed(_) => {}
        }
        let original = {
            let graph = self.take_graph().map_err(ShutdownError::Revalidate)?;
            let original = self
                .origin
                .arm_original_metatable_close(&mut self.vm, &graph)
                .map_err(ShutdownError::Arm)?;
            println!(
                "certified real root Halt: Ret={} post-Ret={} frames={} stack={} original Program/graph verified; arena={} raw={:?} checked key=lua.table; graph={graph:?}",
                self.sealed.sites.root_ret,
                self.vm.ip(),
                self.vm.execution_frames().len(),
                self.vm.stack().len(),
                original.arena,
                original.handle,
            );
            original
        };
        let before = ScopeSnapshot::read(&mut self.vm, &original);
        if let Err(name) = before.check_before(original.arena) {
            return Err(ShutdownError::Preflight(name, Box::new(before)));
        }
        self.vm.shutdown();
        let after = ScopeSnapshot::read(&mut self.vm, &original);
        let observation = ShutdownObservation {
            before,
            after,
            table: original.table.into(),
        };
        if let Err(name) = observation.validate() {
            return Err(ShutdownError::Postcondition(name, Box::new(observation)));
        }
        Ok(observation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const INSTALL: &str =
        include_str!("../../../tests/fixtures/luajit/strict-userdata/finalizer-install.lua");

    #[test]
    fn close_permit_real_root_halt_is_consumed_once() {
        let mut run = fresh_run();
        let hidden = run.sealed.program.root_callable_bindings[0].local_slot as usize;
        let Value::Callable(issued) = &run.vm.locals()[hidden] else {
            panic!("VM issuance")
        };
        let issued = Arc::downgrade(issued);
        assert!(run.take().is_err());
        run.run_root().unwrap();
        let RunState::Observed(graph) = &run.state else {
            panic!("missing Halt observation")
        };
        println!(
            "root Ret={} post-Ret={} child end={} first child call={}; graph={graph:?}",
            run.sealed.sites.root_ret,
            run.sealed.sites.post_ret,
            run.sealed.sites.child_end,
            run.sealed.sites.first_child_call
        );
        let (callable, id) = run.take().unwrap();
        assert!(std::ptr::eq(issued.as_ptr(), Arc::as_ptr(&callable)));
        assert_eq!(callable.prototype_id, 0);
        assert_eq!(id, Value::Float(0.0));
        assert!(matches!(run.state, RunState::Spent));
        assert!(run.take().is_err());
        assert!(run.run_root().is_err());
        assert!(matches!(run.state, RunState::Spent));
        println!("original VM-issued Arc observed; one take; replay refused");
    }

    fn fresh_run() -> CloseRun {
        CloseRun::new(issue(Path::new("finalizer-install.lua"), INSTALL.into()).unwrap()).unwrap()
    }

    fn observe_first_shutdown() -> ShutdownObservation {
        let mut run = fresh_run();
        run.run_root().expect("real install-only root Halt");
        let observation = run.shutdown_after_install().unwrap_or_else(|error| {
            panic!("first shutdown rejected: {error}");
        });
        assert!(matches!(run.state, RunState::Spent));
        assert!(run.take().is_err(), "shutdown must consume the only permit");
        println!("first shutdown observed before VM Drop: {observation:?}");
        observation
    }

    #[test]
    fn close_permit_first_shutdown_closes_original_install_resource_once() {
        observe_first_shutdown();
    }

    #[test]
    fn close_permit_first_shutdown_refuses_unproved_or_spent_run() {
        fn original_handle(run: &CloseRun) -> vm::ResourceHandle {
            let RunState::Observed(graph) = &run.state else {
                panic!("missing original Halt observation");
            };
            graph.metatable_handle().unwrap()
        }

        fn assert_untouched(label: &str, run: &mut CloseRun, handle: Option<vm::ResourceHandle>) {
            let scope = &*run.vm.execution_scope();
            assert_eq!(scope.state(), ScopeState::Active, "{label}");
            assert_eq!(scope.close_reason(), None, "{label}");
            assert_eq!(scope.terminal(), None, "{label}");
            if let Some(handle) = handle {
                scope
                    .resources()
                    .typed::<LuaTableResource>(handle)
                    .expect("original token still open");
            }
            println!(
                "{label}: scope Active; no close reason or terminal; original token open if installed"
            );
        }

        {
            let mut run = fresh_run();
            assert!(matches!(
                run.shutdown_after_install(),
                Err(ShutdownError::NotRootHalted)
            ));
            assert!(matches!(run.state, RunState::Revoked));
            assert!(matches!(
                run.shutdown_after_install(),
                Err(ShutdownError::Revoked)
            ));
            assert_untouched("awaiting_root_halt", &mut run, None);
        }
        {
            let mut run = fresh_run();
            run.run_root().unwrap();
            let handle = original_handle(&run);
            run.take().unwrap();
            assert!(matches!(
                run.shutdown_after_install(),
                Err(ShutdownError::Spent)
            ));
            assert!(matches!(run.state, RunState::Spent));
            assert_untouched("spent_by_take", &mut run, Some(handle));
        }
        {
            let mut run = fresh_run();
            run.vm.set_fuel_check_interval(1).unwrap();
            run.vm.set_fuel(1);
            assert!(run.run_root().unwrap_err().to_string().contains("Yielded"));
            assert_eq!(run.vm.last_yield_reason(), Some(vm::VmYieldReason::Fuel));
            assert!(matches!(
                run.shutdown_after_install(),
                Err(ShutdownError::Revoked)
            ));
            assert!(matches!(run.state, RunState::Revoked));
            assert_untouched("root_fuel_interrupted", &mut run, None);
        }
        {
            let mut run = fresh_run();
            run.run_root().unwrap();
            let handle = original_handle(&run);
            run.sealed.sites.post_ret += 1;
            let Err(ShutdownError::Revalidate(error)) = run.shutdown_after_install() else {
                panic!("invalidated post-Ret certificate must fail revalidation");
            };
            assert!(error.to_string().contains("root halt boundary"), "{error}");
            assert!(matches!(run.state, RunState::Revoked));
            assert_untouched("halt_certificate_changed", &mut run, Some(handle));
        }
    }

    #[test]
    fn close_permit_first_shutdown_oracle_rejects_independent_defects() {
        use vm::execution_scope::{ScopeCloseError, ScopeCloseFailure};
        use vm::resource::ResourceError;

        let observation = observe_first_shutdown();
        let original = &observation.after;
        let table = observation.table;
        let arena = observation.before.arena;

        let mut labels = std::collections::HashSet::new();
        let mut check = |label, expected, delta: fn(&mut ScopeSnapshot)| {
            assert!(labels.insert(label), "duplicate control label: {label}");
            let mut mutated = original.clone();
            delta(&mut mutated);
            assert_eq!(
                mutated.check_after(arena, table),
                Err(expected),
                "{label}: {mutated:?}"
            );
            println!("oracle control {label}: {expected}");
        };
        check("different_arena", "same_arena", |s| s.arena ^= 1);
        check("scope_still_closing", "scope_quiescent", |s| {
            s.state = ScopeState::Closing
        });
        check("terminal_missing", "scope_success", |s| s.terminal = None);
        check("terminal_success_with_error", "scope_success", |s| {
            s.terminal = Some(ScopeCloseOutcome::SuccessWithErrors(ScopeCloseFailure {
                first: ScopeCloseError::Resource(ResourceError::new(
                    ResourceErrorCode::ResourceCleanupFailed,
                    "test",
                    "injected outcome only",
                )),
                failed: 1,
            }));
        });
        check("wrong_scope_reason", "scope_reason_vm_drop", |s| {
            s.reason = Some(ResourceCloseReason::Requested)
        });
        check("cleanup_failure_count", "scope_no_cleanup_failures", |s| {
            s.failed = 1
        });
        check(
            "resource_registry_occupied",
            "resource_registry_empty",
            |s| s.resources = (1, false),
        );
        check("resource_is_empty_false", "resource_registry_empty", |s| {
            s.resources.1 = false
        });
        check(
            "operation_registry_occupied",
            "operation_registry_empty",
            |s| s.operations = (1, false),
        );
        check(
            "operation_is_empty_false",
            "operation_registry_empty",
            |s| s.operations.1 = false,
        );
        check("original_open", "original_handle_closed", |s| {
            s.original = Ok(())
        });
        check("original_wrong_table", "original_handle_closed", |s| {
            s.original = Err(ResourceErrorCode::ResourceHandleWrongTable)
        });
        check("original_stale", "original_handle_closed", |s| {
            s.original = Err(ResourceErrorCode::ResourceStale)
        });
        check("original_wrong_type", "original_handle_closed", |s| {
            s.original = Err(ResourceErrorCode::ResourceTypeMismatch)
        });
        check("begin_missing", "original_begin_once_vm_drop", |s| {
            s.events.clear()
        });
        check("begin_duplicated", "original_begin_once_vm_drop", |s| {
            s.events.push(s.events[0])
        });
        check("begin_wrong_reason", "original_begin_once_vm_drop", |s| {
            let CloseEventSnapshot::Begin { reason, .. } = &mut s.events[0] else {
                unreachable!()
            };
            *reason = ResourceCloseReason::Requested;
        });
        check("resource_polled", "original_poll_zero", |s| {
            let CloseEventSnapshot::Begin { table, .. } = s.events[0] else {
                unreachable!()
            };
            s.events.push(CloseEventSnapshot::Poll { table });
        });
        check("begin_wrong_payload", "original_begin_once_vm_drop", |s| {
            let CloseEventSnapshot::Begin { table, .. } = &mut s.events[0] else {
                unreachable!()
            };
            table.generation ^= 1;
        });
    }

    #[test]
    fn close_permit_child_entry_observes_original_parameter_and_self() {
        let mut run = fresh_run();
        let hidden = run.sealed.program.root_callable_bindings[0].local_slot as usize;
        let Value::Callable(issued) = &run.vm.locals()[hidden] else {
            panic!("missing pre-root issuance")
        };
        let issued = Arc::downgrade(issued);
        run.run_root().unwrap();
        let observation = run.observe_child_entry().expect("observe real child entry");
        assert!(observation.frame.local_base > 0);
        assert_eq!(observation.parameter_bits, 0.0_f64.to_bits());
        assert!(
            observation.self_address == issued.as_ptr().addr(),
            "self does not match pre-root issuance"
        );
        println!(
            "{}; self matches pre-root issuance; original graph and token match; VM dropped without resume",
            observation.boundary
        );
    }

    struct ChildEntryObservation {
        frame: vm::vm::VmExecutionFrameSnapshot,
        parameter_bits: u64,
        self_address: usize,
        boundary: String,
    }

    struct ChildFrame {
        entry_ip: usize,
        end_ip: usize,
        prototype_id: u32,
        local_count: usize,
        parameter_slot: usize,
        self_slot: usize,
    }

    impl ChildFrame {
        // Read from the exact Program already checked by certify. In particular,
        // neither post-Ret nor the first Call serves as the child entry oracle.
        fn certified(program: &Program) -> Result<Self, &'static str> {
            let [binding] = program.root_callable_bindings.as_slice() else {
                return Err("child metadata: expected one root binding");
            };
            let prototype = program
                .callable_prototypes
                .get(binding.prototype_id as usize)
                .ok_or("child metadata: missing prototype")?;
            let CallableTarget::ScriptFunction(index) = prototype.target else {
                return Err("child metadata: missing script target");
            };
            let child = program
                .script_functions
                .get(index as usize)
                .ok_or("child metadata: missing script function")?;
            let [parameter_slot] = prototype.parameter_slots.as_slice() else {
                return Err("child metadata: expected one parameter slot");
            };
            Ok(Self {
                entry_ip: child.entry_ip as usize,
                end_ip: child.end_ip as usize,
                prototype_id: binding.prototype_id,
                local_count: prototype.frame_local_count,
                parameter_slot: usize::from(*parameter_slot),
                self_slot: usize::from(
                    prototype
                        .self_slot
                        .ok_or("child metadata: missing self slot")?,
                ),
            })
        }

        fn read_entry(
            &self,
            vm: &Vm,
            before: EntryBases,
            expected_bits: u64,
            original: &Arc<CallableValue>,
        ) -> Result<(vm::vm::VmExecutionFrameSnapshot, u64, usize), &'static str> {
            use vm::vm::VmFrameContinuation::ReturnToHost;

            let [frame] = vm
                .execution_frames()
                .try_into()
                .map_err(|_| "child frame: expected one live frame")?;
            if vm.ip() != self.entry_ip
                || vm.call_depth() != 1
                || frame.continuation != ReturnToHost
                || frame.prototype_id != Some(self.prototype_id)
                || frame.local_count != self.local_count
                || frame.local_base != before.locals
                || frame.operand_stack_base != before.stack
                || vm.stack().len() != before.stack
            {
                return Err("child frame: incorrect entry boundary");
            }
            let end = frame
                .local_base
                .checked_add(frame.local_count)
                .ok_or("child frame: local range overflow")?;
            if end != vm.locals().len() || self.parameter_slot == self.self_slot {
                return Err("child frame: incorrect local range or overlapping slots");
            }
            let locals = vm
                .locals()
                .get(frame.local_base..end)
                .ok_or("child frame: missing frame locals")?;
            let Some(Value::Float(parameter)) = locals.get(self.parameter_slot) else {
                return Err("child parameter: expected Float in certified slot");
            };
            let actual_bits = parameter.to_bits();
            if actual_bits != expected_bits {
                return Err("child parameter: original Float bits changed");
            }
            let Some(Value::Callable(actual_self)) = locals.get(self.self_slot) else {
                return Err("child self: expected callable in certified slot");
            };
            if actual_self.prototype_id != self.prototype_id || !Arc::ptr_eq(actual_self, original)
            {
                return Err("child self: expected original issued Arc");
            }
            Ok((frame, actual_bits, Arc::as_ptr(actual_self).addr()))
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct EntryBases {
        locals: usize,
        stack: usize,
    }

    impl EntryBases {
        fn read(vm: &Vm) -> Self {
            Self {
                locals: vm.locals().len(),
                stack: vm.stack().len(),
            }
        }
    }

    impl CloseRun {
        fn require_unspent_child_permit(&self) -> Result<(), &'static str> {
            if !matches!(self.state, RunState::Observed(_)) {
                return Err("child permit: no unspent original root Halt");
            }
            Ok(())
        }

        fn check_child_vm(&self) -> Result<(), &'static str> {
            if !std::ptr::eq(self.vm.program(), self.sealed.program.as_ref())
                || self.vm.jit_config().enabled
                || self.vm.has_aot_program()
            {
                return Err("child origin: expected original interpreter Program");
            }
            Ok(())
        }

        fn observe_child_entry(
            mut self,
        ) -> Result<ChildEntryObservation, Box<dyn std::error::Error>> {
            self.require_unspent_child_permit()?;
            let halt_graph = self.read_halt_graph()?;
            if !matches!(&self.state, RunState::Observed(original) if *original == halt_graph) {
                return Err("child permit: original root Halt graph changed".into());
            }
            let (original, parameter) = self.take()?;
            let child = ChildFrame::certified(&self.sealed.program)?;
            let certified_bits = binding_bits(&self.sealed.shape, Role::Caller);
            let Value::Float(number) = parameter else {
                return Err("child parameter: permit did not return a Float".into());
            };
            let original_bits = number.to_bits();
            if original_bits != certified_bits {
                return Err("child parameter: permit did not return certified Caller bits".into());
            }
            if original.prototype_id != child.prototype_id
                || original.kind != CallableKind::FunctionItem
                || original.env.is_some()
            {
                return Err(
                    "child self: permit did not return certified uncaptured FunctionItem".into(),
                );
            }

            self.check_child_vm()?;
            // Both Halt graph reads verified the original Active arena/heap,
            // empty frames and empty stack. Check Core's depth as well.
            if self.vm.call_depth() != 0 {
                return Err("child frame: expected root Halt depth zero".into());
            }
            let before = EntryBases::read(&self.vm);
            self.vm
                .set_fuel_check_interval(1)
                .map_err(|error| format!("child Fuel setup: {error}"))?;
            self.vm.set_fuel(1);
            let interval = self.vm.fuel_check_interval();
            let initial_fuel = self.vm.get_fuel();
            if interval != 1 || initial_fuel != Some(1) {
                return Err("child Fuel setup: fixed budget readback differed".into());
            }
            // One tick enters the frame. The next tick must yield before the
            // first opcode, with the real ReturnToHost continuation installed.
            let status = self
                .vm
                .start_callable(Value::Callable(Arc::clone(&original)), &[parameter]);
            let Ok(VmStatus::Yielded) = status else {
                return Err(format!("child start: expected Yielded, got {status:?}").into());
            };
            let reason = self.vm.last_yield_reason();
            let remaining = self.vm.get_fuel();
            if reason != Some(vm::VmYieldReason::Fuel)
                || self.vm.fuel_check_interval() != interval
                || remaining != Some(0)
            {
                return Err(format!(
                    "child start: unexpected Fuel pause: {reason:?}, remaining={remaining:?}"
                )
                .into());
            }
            let (frame, parameter_bits, self_address) =
                child.read_entry(&self.vm, before, original_bits, &original)?;
            self.check_child_vm()?;
            let paused_graph = self
                .origin
                .observe(&mut self.vm, certified_bits)
                .map_err(|error| format!("child origin/graph: {error}"))?;
            if paused_graph != halt_graph {
                return Err("child graph: original installed graph or token changed".into());
            }
            let sites = &self.sealed.sites;
            let boundary = format!(
                "root Ret={} post-Ret={} frames=0 depth=0 locals={} stack={}; child=[{},{}) first Call={} ip={} frames=1 depth={} locals={} stack={} {frame:?}; status=Yielded reason={reason:?} interval={interval} fuel={initial_fuel:?}->{remaining:?}; parameter slot={} bits={parameter_bits:#018x} certified={certified_bits:#018x}; self slot={} original Arc matches",
                sites.root_ret,
                sites.post_ret,
                before.locals,
                before.stack,
                child.entry_ip,
                child.end_ip,
                sites.first_child_call,
                self.vm.ip(),
                self.vm.call_depth(),
                self.vm.locals().len(),
                self.vm.stack().len(),
                child.parameter_slot,
                child.self_slot,
            );
            // The runner and all graph handles die here, even on early return.
            Ok(ChildEntryObservation {
                frame,
                parameter_bits,
                self_address,
                boundary,
            })
        }
    }

    #[test]
    fn close_permit_child_entry_rejects_bad_fuel_setup() {
        let mut run = fresh_run();
        run.run_root().unwrap();
        let _taken = run.take().unwrap();
        let before = EntryBases::read(&run.vm);
        assert!(matches!(
            run.vm.set_fuel_check_interval(0),
            Err(vm::VmError::InvalidFuelCheckInterval(0))
        ));
        assert!(run.vm.execution_frames().is_empty());
        assert_eq!(run.vm.call_depth(), 0);
        assert_eq!(EntryBases::read(&run.vm), before);
        println!("InvalidFuelCheckInterval(0) before start; no child call; bases={before:?}");

        let mut run = fresh_run();
        run.run_root().unwrap();
        let (original, parameter) = run.take().unwrap();
        let before = EntryBases::read(&run.vm);
        run.vm.set_fuel_check_interval(1).unwrap();
        run.vm.set_fuel(0);
        assert_eq!(run.vm.fuel_check_interval(), 1);
        assert_eq!(run.vm.get_fuel(), Some(0));
        assert!(matches!(
            run.vm
                .start_callable(Value::Callable(original), &[parameter]),
            Err(vm::VmError::OutOfFuel {
                needed: 1,
                remaining: 0
            })
        ));
        assert!(run.vm.execution_frames().is_empty());
        assert_eq!(run.vm.call_depth(), 0);
        assert_eq!(EntryBases::read(&run.vm), before);
        println!(
            "OutOfFuel {{ needed: 1, remaining: 0 }} at entry; abort cleared frames/depth and restored bases={before:?}"
        );
    }

    #[test]
    fn close_permit_child_entry_rejects_missing_frame_and_wrong_identity() {
        let mut run = fresh_run();
        run.run_root().unwrap();
        let (original, _) = run.take().unwrap();
        let child = ChildFrame::certified(&run.sealed.program).unwrap();
        let before = EntryBases::read(&run.vm);
        let bits = binding_bits(&run.sealed.shape, Role::Caller);
        assert_eq!(run.vm.ip(), child.entry_ip);
        assert_eq!(
            child
                .read_entry(&run.vm, before, bits, &original)
                .unwrap_err(),
            "child frame: expected one live frame"
        );
        println!(
            "root Halt shares child entry IP {}, but has no live child frame",
            run.vm.ip()
        );

        // Each faulty expectation is checked against its own real pause,
        // after the same VM has passed the checker with the original operands.
        for check_parameter in [true, false] {
            let mut run = fresh_run();
            run.run_root().unwrap();
            let (original, parameter) = run.take().unwrap();
            let child = ChildFrame::certified(&run.sealed.program).unwrap();
            let before = EntryBases::read(&run.vm);
            let bits = binding_bits(&run.sealed.shape, Role::Caller);
            run.vm.set_fuel_check_interval(1).unwrap();
            run.vm.set_fuel(1);
            assert_eq!(
                run.vm
                    .start_callable(Value::Callable(Arc::clone(&original)), &[parameter])
                    .unwrap(),
                VmStatus::Yielded
            );
            assert_eq!(run.vm.last_yield_reason(), Some(vm::VmYieldReason::Fuel));
            assert_eq!(run.vm.fuel_check_interval(), 1);
            assert_eq!(run.vm.get_fuel(), Some(0));
            let (_, actual_bits, _) = child.read_entry(&run.vm, before, bits, &original).unwrap();
            if check_parameter {
                assert_eq!(actual_bits, 0.0_f64.to_bits());
                let wrong_bits = (-0.0_f64).to_bits();
                assert_eq!(f64::from_bits(actual_bits), f64::from_bits(wrong_bits));
                assert_ne!(actual_bits, wrong_bits);
                assert_eq!(
                    child
                        .read_entry(&run.vm, before, wrong_bits, &original)
                        .unwrap_err(),
                    "child parameter: original Float bits changed"
                );
                println!("live frame accepted +0.0 bits and rejected the -0.0 expectation");
            } else {
                // Never start the second VM's callable; only change the checker expectation.
                let (other_vm, _) =
                    host_owner::CloseRootOrigin::bind(Arc::clone(&run.sealed.program)).unwrap();
                let hidden = usize::from(run.sealed.program.root_callable_bindings[0].local_slot);
                let Value::Callable(other) = &other_vm.locals()[hidden] else {
                    panic!("missing second VM's issuance")
                };
                assert!(std::ptr::eq(run.vm.program(), other_vm.program()));
                assert_eq!(other.prototype_id, original.prototype_id);
                assert_eq!(other.kind, original.kind);
                assert!(other.env.is_none() && original.env.is_none());
                assert!(!Arc::ptr_eq(other, &original));
                assert_eq!(
                    child.read_entry(&run.vm, before, bits, other).unwrap_err(),
                    "child self: expected original issued Arc"
                );
                println!(
                    "live frame accepted original self and rejected another VM's same-shape Arc expectation"
                );
            }
        }
    }

    #[test]
    fn close_permit_child_entry_requires_unspent_original_halt() {
        let await_halt = fresh_run();
        assert!(matches!(await_halt.state, RunState::AwaitRootHalt));
        let mut spent = fresh_run();
        spent.run_root().unwrap();
        spent.take().unwrap();
        assert!(matches!(spent.state, RunState::Spent));
        let mut revoked = fresh_run();
        revoked.run_root().unwrap();
        assert_eq!(
            revoked.run_root().unwrap_err().to_string(),
            "close permit root already ran"
        );
        assert!(matches!(revoked.state, RunState::Revoked));

        for (state, run) in [
            ("AwaitRootHalt", await_halt),
            ("Spent", spent),
            ("Revoked", revoked),
        ] {
            let before = EntryBases::read(&run.vm);
            let frames = run.vm.execution_frames();
            let depth = run.vm.call_depth();
            let ip = run.vm.ip();
            let rejected = "child permit: no unspent original root Halt";
            // Observe the read-only first gate before consuming the runner,
            // then require the entry point itself to fail at that same gate.
            assert_eq!(run.require_unspent_child_permit(), Err(rejected));
            assert_eq!(EntryBases::read(&run.vm), before);
            assert_eq!(run.vm.execution_frames(), frames);
            assert_eq!(run.vm.call_depth(), depth);
            assert_eq!(run.vm.ip(), ip);
            assert_eq!(
                run.observe_child_entry()
                    .err()
                    .expect("permit state must reject")
                    .to_string(),
                rejected
            );
            println!(
                "{state} rejected at permit state gate before start; frames={}, depth={depth}, ip={ip}, bases={before:?}",
                frames.len()
            );
        }
    }

    fn ordinary(path: &Path, source: &str) -> Result<Program, SourcePathError> {
        let compiled = vm::compile_source_at_path_with_flavor_and_options(
            path,
            source,
            LUA_FLAVOR,
            pd_vm_compat_frontends::strict_lua_compile_options().unwrap(),
        )?;
        Ok(compiled.program.with_local_count(compiled.locals))
    }

    #[test]
    fn close_permit_snapshot_and_ordinary_strict_agree() {
        let path = Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/luajit/strict-userdata/finalizer-install.lua"
        ));
        let copy = path.with_file_name("renamed-install.lua");
        assert!(!copy.exists());
        let (original, renamed) = std::thread::scope(|scope| {
            let original = scope.spawn(|| issue(path, INSTALL.into()).unwrap());
            let renamed = scope.spawn(|| issue(&copy, INSTALL.into()).unwrap());
            (original.join().unwrap(), renamed.join().unwrap())
        });
        assert_eq!(&*original.source, INSTALL);
        assert_eq!(&*renamed.source, INSTALL);
        assert_eq!(original.shape, renamed.shape);
        assert!(!Arc::ptr_eq(&original.program, &renamed.program));
        assert_eq!(
            vm::encode_program(&original.program).unwrap(),
            vm::encode_program(&renamed.program).unwrap()
        );
        for target in [path, copy.as_path()] {
            assert!(ordinary(target, INSTALL).is_ok());
        }

        let complete =
            include_str!("../../../tests/fixtures/luajit/strict-userdata/finalizer-complete.lua");
        assert!(ordinary(path, complete).is_ok());
        assert!(issue(path, complete.into()).is_err()); // Existing file still holds the install source.
        assert!(issue(&path.with_extension("rss"), INSTALL.into()).is_err());
        for (from, to) in [
            ("newproxy(true)", "newproxy(false)"),
            ("newproxy(false)", "newproxy(true)"),
            ("getmetatable(u)", "getmetatable(check)"),
            ("t[1] = proxy", "t[1] = other"),
            ("rawequal(t[1], proxy)", "rawequal(t[2], proxy)"),
            ("mt.__gc = check", "local alias = check\nmt.__gc = alias"),
            ("\nreturn", "\nreturn u"),
            (r#"error("\000\255", 0)"#, r#"error("\000\254", 0)"#),
            (r#"error("\000\255", 0)"#, r#"error("\000\255", 1)"#),
        ] {
            let changed = INSTALL.replace(from, to);
            assert_ne!(changed, INSTALL);
            assert!(issue(path, changed.clone().into()).is_err(), "{to}");
            let context = SourceFrontendContext {
                source_id: 0,
                original_path: None,
                phase: ParsePhase::Standalone,
                host_api_catalog: None,
                imports: &[],
            };
            assert!(
                InstallPlugin.parse_source(&changed, &context).is_err(),
                "{to}"
            );
        }
    }

    #[test]
    fn close_permit_cannot_import_another_program_or_vm() {
        let mut run = fresh_run();
        let bytes = vm::encode_program(&run.sealed.program).unwrap();
        let different = Arc::new(vm::decode_program(&bytes).unwrap());
        assert_eq!(vm::encode_program(&different).unwrap(), bytes);
        let (vm, _) = host_owner::CloseRootOrigin::bind(different).unwrap();
        run.vm = vm;
        assert!(
            run.run_root()
                .unwrap_err()
                .to_string()
                .contains("original VM entry")
        );
        assert!(matches!(run.state, RunState::Revoked));

        let mut run = fresh_run();
        let (vm, _) = host_owner::CloseRootOrigin::bind(Arc::clone(&run.sealed.program)).unwrap();
        run.vm = vm;
        assert!(
            run.run_root()
                .unwrap_err()
                .to_string()
                .contains("original active arena")
        );
        assert_eq!(run.vm.ip(), 0);
        assert!(run.take().is_err());
    }

    #[test]
    fn close_permit_requires_the_current_real_root_halt() {
        let mut run = fresh_run();
        run.sealed.sites.post_ret = 0;
        assert!(!run.vm.execution_frames().is_empty());
        assert!(
            run.read_halt_graph()
                .unwrap_err()
                .to_string()
                .contains("root halt boundary")
        );
        assert!(
            run.run_root()
                .unwrap_err()
                .to_string()
                .contains("root halt boundary")
        );
        assert!(run.take().is_err());

        let mut run = fresh_run();
        assert_eq!(
            host_owner::Collection::run_vm(&mut run.vm, None).unwrap(),
            VmStatus::Halted
        );
        assert!(run.vm.execution_frames().is_empty());
        assert!(run.take().is_err());
        assert!(run.run_root().is_err());
        assert!(matches!(run.state, RunState::Revoked));

        let mut run = fresh_run();
        run.run_root().unwrap();
        assert!(
            run.run_root()
                .unwrap_err()
                .to_string()
                .contains("root already ran")
        );
        assert!(matches!(run.state, RunState::Revoked));
        assert!(run.take().is_err());
    }

    #[test]
    fn close_permit_revokes_on_reset_error_or_interrupt() {
        let mut run = fresh_run();
        run.run_root().unwrap();
        run.vm.reset_for_reuse().unwrap();
        assert!(
            run.take()
                .unwrap_err()
                .to_string()
                .contains("root halt boundary")
        );
        assert!(matches!(run.state, RunState::Revoked));

        let mut run = fresh_run();
        let hidden = run.sealed.program.root_callable_bindings[0].local_slot as u8;
        // The actual adapter must reject an equal-shape but unissued input to
        // this fixture. Invalidate the source slot so the live test faults.
        run.vm.set_local(hidden, Value::Null).unwrap();
        let error = run.run_root().unwrap_err();
        assert!(error.to_string().contains("callable"), "{error}");
        assert!(matches!(run.state, RunState::Revoked));
        assert!(run.take().is_err());

        for reason in [vm::VmYieldReason::Fuel, vm::VmYieldReason::Epoch] {
            let mut run = fresh_run();
            match reason {
                vm::VmYieldReason::Fuel => {
                    run.vm.set_fuel_check_interval(1).unwrap();
                    run.vm.set_fuel(1);
                }
                vm::VmYieldReason::Epoch => {
                    run.vm.set_epoch_check_interval(1).unwrap();
                    run.vm.set_epoch_deadline(1).unwrap();
                    run.vm.increment_epoch();
                }
                _ => unreachable!(),
            }
            assert!(run.run_root().unwrap_err().to_string().contains("Yielded"));
            assert_eq!(run.vm.last_yield_reason(), Some(reason));
            assert!(matches!(run.state, RunState::Revoked));
            assert!(run.take().is_err());
            assert!(run.run_root().is_err());
        }
    }

    #[test]
    fn close_permit_certifies_ordered_imports_and_complete_metadata() {
        let source = INSTALL;
        let catalog = host_owner::catalog().unwrap();
        let plan = seal(source, &catalog).unwrap();
        let sealed = issue(Path::new("metadata.lua"), source.into()).unwrap();
        let program = &sealed.program;
        let mut swapped = (**program).clone();
        swapped.imports.swap(0, 1);
        assert!(
            certify(&plan, &swapped)
                .unwrap_err()
                .contains("ordered import 0")
        );
        let mut appended = (**program).clone();
        appended.imports.push(appended.imports[0].clone());
        assert_eq!(
            certify(&plan, &appended).unwrap_err(),
            "ordered import inventory"
        );
        let mut schema = program
            .host_import_schemas()
            .iter()
            .cloned()
            .map(Option::unwrap)
            .collect::<Vec<_>>();
        schema[0].params[0].schema = vm::HostTypeSchema::Unknown;
        let changed = (**program)
            .clone()
            .with_host_import_schemas(schema)
            .unwrap();
        assert_eq!(certify(&plan, &changed).unwrap_err(), "ordered import 0");
        let mut bad = (**program).clone();
        bad.callable_prototypes[0].self_slot = Some(2);
        assert!(
            certify(&plan, &bad)
                .unwrap_err()
                .contains("child frame metadata")
        );
        let mut bad = (**program).clone();
        bad.root_callable_bindings[0].local_slot = 1;
        assert_eq!(certify(&plan, &bad).unwrap_err(), "root callable metadata");
        let mut ir = emit::emit(&plan).unwrap();
        ir.locals = 9;
        assert_eq!(
            check_slots(&sealed.shape, &ir),
            Err("IR exceeds eight data slots")
        );
        ir.locals = 8;
        ir.local_bindings.swap_remove(0);
        assert_eq!(
            check_slots(&sealed.shape, &ir),
            Err("IR data local inventory")
        );
    }

    #[test]
    fn close_permit_certifies_every_instruction_and_only_dead_slot_clears() {
        let catalog = host_owner::catalog().unwrap();
        let plan = seal(INSTALL, &catalog).unwrap();
        let sealed = issue(Path::new("instructions.lua"), INSTALL.into()).unwrap();
        let program = &sealed.program;
        let mut ip = 0;
        let mut calls = Vec::new();
        let mut stores = Vec::new();
        while ip < program.code.len() {
            let insn = Insn::at(&program.code, ip).unwrap();
            if insn.op == OpCode::Call {
                calls.push(ip);
            }
            if insn.op == OpCode::Stloc {
                stores.push(ip);
            }
            ip = insn.next;
        }
        assert_eq!(calls.len(), 8);
        let mut swapped = (**program).clone();
        swapped.code[calls[1] + 1] = 4;
        swapped.code[calls[2] + 1] = 1;
        assert!(
            certify(&plan, &swapped)
                .unwrap_err()
                .contains("expected Call")
        );
        let mut local_instead_of_float = (**program).clone();
        let install_id_ip = calls[1] + 4 + 2; // CALL new_table then Stloc.
        assert_eq!(program.code[install_id_ip], OpCode::Ldc as u8);
        local_instead_of_float.code[install_id_ip..install_id_ip + 2]
            .copy_from_slice(&[OpCode::Ldloc as u8, 0]);
        assert!(
            certify(&plan, &local_instead_of_float)
                .unwrap_err()
                .contains("expected Float")
        );
        let mut builtin = (**program).clone();
        builtin.code[calls[7] + 1] ^= 1;
        assert!(
            certify(&plan, &builtin)
                .unwrap_err()
                .contains("expected Call(65441, 1)")
        );
        for at in stores {
            let mut clobber = (**program).clone();
            clobber.code[at + 1] = 9;
            assert!(certify(&plan, &clobber).is_err(), "store at {at}");
        }
        for op in [OpCode::Ret, OpCode::Nop] {
            let mut early = (**program).clone();
            early.code[0] = op as u8;
            assert!(
                certify(&plan, &early)
                    .unwrap_err()
                    .contains("expected Float")
            );
        }
        let mut trailing = (**program).clone();
        trailing.code.push(OpCode::Nop as u8);
        assert_eq!(certify(&plan, &trailing).unwrap_err(), "child code range");

        // Insert a decoded, pure Null/store pair at controlled root positions.
        // These static controls never enter a VM and use no decode cache.
        let insert_clear = |at: usize, slot: u8| {
            let mut control = (**program).clone();
            let index = (control.constants.len() as u32).to_le_bytes();
            control.constants.push(Value::Null);
            let clear = [
                OpCode::Ldc as u8,
                index[0],
                index[1],
                index[2],
                index[3],
                OpCode::Stloc as u8,
                slot,
            ];
            control.code.splice(at..at, clear.into_iter().chain(clear));
            let delta = (clear.len() * 2) as u32;
            control.script_functions[0].entry_ip += delta;
            control.script_functions[0].end_ip += delta;
            control
        };
        assert!(certify(&plan, &insert_clear(sealed.sites.root_ret, 4)).is_ok());
        assert!(certify(&plan, &insert_clear(sealed.sites.root_ret, 1)).is_ok());
        assert!(certify(&plan, &insert_clear(0, 0)).is_err());
        assert!(certify(&plan, &insert_clear(0, 8)).is_err());
        assert!(certify(&plan, &insert_clear(sealed.sites.root_ret, 2)).is_err());
    }

    #[test]
    fn close_permit_original_child_survives_both_allocation_collections() {
        let completion = drive_child_collections(fresh_run(), None)
            .unwrap_or_else(|error| panic!("original child completion: {error}"));
        assert_eq!(completion, Some([1, 2, 2, 0, 0, 255]));
    }

    #[test]
    fn close_permit_original_child_caller_root_is_required_at_each_allocation() {
        for cut in [AllocationCut::Table, AllocationCut::Peer] {
            let completion = drive_child_collections(fresh_run(), Some(cut))
                .unwrap_or_else(|error| panic!("{cut:?} caller omission: {error}"));
            assert_eq!(completion, None, "{cut:?} must end at the collection");
        }
    }

    use crate::heap::{self, ClosureRef, GuestClass, HeapError, LuaHeap, RootFrameId, UserdataRef};
    use vm::vm::VmExecutionFrameSnapshot;
    use vm::{HostContext, ResourceHandle, VmYieldReason};

    type ChildResult<T> = Result<T, Box<dyn std::error::Error>>;
    const CHILD_ERROR: [u8; 6] = [1, 2, 2, 0, 0, 255];

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum AllocationCut {
        Table,
        Peer,
    }

    #[derive(Clone, Copy, Debug)]
    struct CallCut {
        ip: usize,
        next: usize,
    }

    #[derive(Debug)]
    struct ChildCuts {
        starts: Vec<usize>,
        table: CallCut,
        peer: CallCut,
        store: CallCut,
        compare: CallCut,
        ret: usize,
        end: usize,
    }

    impl ChildCuts {
        fn from_certified(
            program: &Program,
            sites: &CertifiedSites,
            child: &ChildFrame,
        ) -> ChildResult<Self> {
            let code = program.code.get(..child.end_ip).ok_or("child code range")?;
            let mut starts = Vec::new();
            let mut calls = Vec::new();
            let mut ret = None;
            let mut ip = child.entry_ip;
            while ip < child.end_ip {
                let insn = Insn::at(code, ip).ok_or("decode certified child")?;
                starts.push(ip);
                match insn.op {
                    OpCode::Call => {
                        let [lo, hi, arity]: [u8; 3] = insn.args.try_into()?;
                        calls.push((
                            CallCut {
                                ip,
                                next: insn.next,
                            },
                            u16::from_le_bytes([lo, hi]),
                            arity,
                        ));
                    }
                    OpCode::Ret if insn.next == child.end_ip => ret = Some(ip),
                    OpCode::Ret => return Err("premature child Ret".into()),
                    _ => {}
                }
                ip = insn.next;
            }
            let [
                (table, _, _),
                (peer, _, _),
                (store, _, _),
                (compare, _, _),
                (assert, 0xFFA1, 1),
            ] = calls.as_slice()
            else {
                return Err("certified child Call inventory".into());
            };
            for ((_, id, arity), (name, count)) in calls.iter().zip([
                ("lua_internal::new_table", 0),
                ("lua_internal::alloc_userdata_local", 1),
                ("lua_internal::set_number_userdata", 3),
                ("lua_internal::userdata_rawequal_number", 3),
            ]) {
                let import = program
                    .imports
                    .get(usize::from(*id))
                    .ok_or("child Call import")?;
                if import.name != name || import.arity != count || *arity != count {
                    return Err(format!("child Call does not match {name}/{count}").into());
                }
            }
            let ret = ret.ok_or("missing child Ret")?;
            require([
                (
                    "certified child bounds",
                    ip == sites.child_end && table.ip == sites.first_child_call,
                ),
                (
                    "unfused allocation and host Calls",
                    calls.iter().all(|(cut, _, _)| cut.next < ret),
                ),
                ("compare is followed by Assert", compare.next == assert.ip),
            ])?;
            Ok(Self {
                starts,
                table: *table,
                peer: *peer,
                store: *store,
                compare: *compare,
                ret,
                end: ip,
            })
        }

        fn budget_to(&self, from: usize, to: usize) -> ChildResult<u64> {
            let from = self
                .starts
                .binary_search(&from)
                .map_err(|_| "not a child opcode start")?;
            let to = self
                .starts
                .binary_search(&to)
                .map_err(|_| "not a child opcode target")?;
            Ok(to.checked_sub(from).ok_or("backward child fuel segment")? as u64)
        }
    }

    fn installed_heap<'a>(host: &'a HostContext<'_>) -> ChildResult<&'a LuaHeap> {
        host.scope_state::<LuaHeap>()
            .ok_or_else(|| "missing installed Lua heap".into())
    }

    fn child_heap_error(error: HeapError) -> Box<dyn std::error::Error> {
        format!("child heap: {error:?}").into()
    }

    fn with_child_heap<T>(
        vm: &mut Vm,
        use_heap: impl FnOnce(&mut LuaHeap) -> Result<T, HeapError>,
    ) -> ChildResult<T> {
        heap::with_heap(&mut vm.host_context(), use_heap).map_err(child_heap_error)
    }

    fn binding_ref(vm: &mut Vm, bits: u64) -> Option<UserdataRef> {
        host_owner::userdata_local_tokens(&vm.host_context())
            .get(&(f64::from_bits(bits) as u32))
            .copied()
    }

    #[derive(Clone, Copy)]
    struct OpenTable {
        table: TableRef,
        token: ResourceHandle,
    }

    impl OpenTable {
        fn read(vm: &mut Vm, table: TableRef) -> ChildResult<Self> {
            let host = vm.host_context();
            let token = ResourceHandle::from_raw(
                installed_heap(&host)?
                    .published_token(table)
                    .map_err(child_heap_error)?,
            )?;
            let borrowed =
                host.borrow_resource_with_key::<LuaTableResource>(token, &LuaTableResource::key())?;
            require([(
                "original typed table token and payload",
                borrowed.handle() == token && borrowed.get().table() == table,
            )])?;
            Ok(Self { table, token })
        }

        fn check(self, vm: &mut Vm) -> ChildResult<()> {
            require([(
                "unchanged published table token",
                Self::read(vm, self.table)?.token == self.token,
            )])?;
            Ok(())
        }
    }

    struct ChildGraph {
        halt: host_owner::CloseRootGraph,
        caller: UserdataRef,
        metatable: OpenTable,
        closure: ClosureRef,
        bits: u64,
    }

    impl ChildGraph {
        fn check(&self, run: &mut CloseRun) -> ChildResult<()> {
            require([(
                "original graph readback",
                run.origin.observe(&mut run.vm, self.bits)? == self.halt,
            )])?;
            self.metatable.check(&mut run.vm)
        }

        fn check_reclaimed(&self, run: &mut CloseRun) -> ChildResult<()> {
            let graph = self.check(run);
            let host = run.vm.host_context();
            let heap = installed_heap(&host)?;
            let token_refused = host
                .borrow_resource_with_key::<LuaTableResource>(
                    self.metatable.token,
                    &LuaTableResource::key(),
                )
                .is_err();
            let token_state = host
                .execution_scope()
                .resources()
                .typed::<LuaTableResource>(self.metatable.token);
            require([
                ("original graph oracle refuses", graph.is_err()),
                (
                    "original Caller reclaimed",
                    matches!(
                        heap.require_userdata(self.caller),
                        Err(HeapError::StaleHandle)
                    ),
                ),
                (
                    "original metatable reclaimed",
                    matches!(
                        heap.published_token(self.metatable.table),
                        Err(HeapError::StaleHandle)
                    ),
                ),
                (
                    "original closure reclaimed",
                    matches!(
                        heap.closure_callable(self.closure),
                        Err(HeapError::StaleHandle)
                    ),
                ),
                (
                    "original typed metatable token closed",
                    token_refused
                        && matches!(token_state, Err(error) if error.code() == ResourceErrorCode::ResourceAlreadyClosed),
                ),
            ])?;
            Ok(())
        }
    }

    #[derive(Debug)]
    struct ChildHeapSample {
        stats: heap::HeapStats,
        mark_passes: u64,
        selection: (u64, u64), // candidate slots scanned, finalizers selected
        scheduler: heap::SchedulerState,
        release: (u64, bool),
        resources: usize,
        logical_bytes: u64,
    }

    impl ChildHeapSample {
        fn read(run: &mut CloseRun) -> ChildResult<Self> {
            run.check_child_vm()?;
            run.origin.check(&mut run.vm)?;
            let mut host = run.vm.host_context();
            require([
                (
                    "no pending finalizers",
                    heap::pending_finalizer_count(&mut host).map_err(child_heap_error)? == 0,
                ),
                (
                    "no published finalizers",
                    heap::pending_finalizer_published_count(&mut host).map_err(child_heap_error)?
                        == 0,
                ),
            ])?;
            let heap = installed_heap(&host)?;
            let scheduler = heap.scheduler_state();
            let scan = heap.scan_meter();
            require([
                ("no saved sweep tail", !heap.has_sweep_tail()),
                (
                    "unbracketed running scheduler",
                    !heap.scheduler_finalizer_open() && !scheduler.stopped(),
                ),
                (
                    "no suspended host operations",
                    host.execution_scope().operations().is_empty(),
                ),
            ])?;
            Ok(Self {
                stats: heap.stats(),
                mark_passes: scan.mark_passes,
                selection: (
                    scan.pending_finalizer_scan_slots,
                    scan.pending_finalizers_selected,
                ),
                scheduler,
                release: heap.scheduler_release_accounting(),
                resources: host.execution_scope().resources().len(),
                logical_bytes: heap.logical_bytes(),
            })
        }

        fn check_no_collection(&self, after: &Self) -> ChildResult<()> {
            require([
                (
                    "no implicit collection",
                    after.stats.collections == self.stats.collections
                        && after.mark_passes == self.mark_passes,
                ),
                (
                    "unchanged scheduler accounting",
                    after.scheduler == self.scheduler && after.release == self.release,
                ),
            ])?;
            self.check_no_selection(after)
        }

        fn check_no_selection(&self, after: &Self) -> ChildResult<()> {
            require([("no finalizer selection", after.selection == self.selection)])?;
            Ok(())
        }
    }

    struct ChildExecution {
        child: ChildFrame,
        cuts: ChildCuts,
        bases: EntryBases,
        frame: VmExecutionFrameSnapshot,
        original: Arc<CallableValue>,
    }

    impl ChildExecution {
        fn operands<'a>(&self, vm: &'a Vm) -> ChildResult<&'a [Value]> {
            vm.stack()
                .get(self.bases.stack..)
                .ok_or_else(|| "missing child operand range".into())
        }

        fn check_paused(
            &self,
            run: &mut CloseRun,
            status: VmStatus,
            target: usize,
        ) -> ChildResult<()> {
            if !matches!(status, VmStatus::Yielded) {
                return Err(
                    format!("expected Yielded at child IP {target}, got {status:?}").into(),
                );
            }
            self.check_paused_frame(run, target)
        }

        fn check_paused_frame(&self, run: &mut CloseRun, target: usize) -> ChildResult<()> {
            run.check_child_vm()?;
            run.origin.check(&mut run.vm)?;
            let vm = &run.vm;
            if vm.ip() != target
                || vm.call_depth() != 1
                || vm.last_yield_reason() != Some(VmYieldReason::Fuel)
                || vm.get_fuel() != Some(0)
                || vm.fuel_check_interval() != 1
                || vm.execution_frames() != std::slice::from_ref(&self.frame)
                || vm.locals().len() != self.frame.local_base + self.frame.local_count
                || !matches!(vm.locals().get(self.frame.local_base + self.child.self_slot), Some(Value::Callable(this)) if Arc::ptr_eq(this, &self.original))
            {
                return Err(format!(
                    "expected original Fuel pause at {target}, got IP {} (fuel {:?})",
                    vm.ip(),
                    vm.get_fuel()
                )
                .into());
            }
            Ok(())
        }

        fn pause_at(&self, run: &mut CloseRun, target: usize) -> ChildResult<()> {
            let from = run.vm.ip();
            let budget = self.cuts.budget_to(from, target)?;
            if budget != 0 {
                run.vm.set_fuel(budget);
                let status = host_owner::Collection::run_vm(&mut run.vm, None)?;
                self.check_paused(run, status, target)?;
                println!(
                    "child Fuel pause: {from} -> {target}, credits={budget}, remaining=0, original frame and self"
                );
            }
            Ok(())
        }

        fn allocation(&self, run: &mut CloseRun, cut: CallCut) -> ChildResult<()> {
            require([(
                "single exact allocation opcode",
                run.vm.ip() == cut.ip && self.cuts.budget_to(cut.ip, cut.next)? == 1,
            )])?;
            self.pause_at(run, cut.next)
        }

        fn check_parameter(&self, vm: &Vm, bits: u64) -> ChildResult<()> {
            require([(
                "original frame-relative Caller Float",
                matches!(vm.locals().get(self.frame.local_base + self.child.parameter_slot), Some(Value::Float(value)) if value.to_bits() == bits),
            )])?;
            Ok(())
        }
    }

    fn check_child_roots(
        vm: &mut Vm,
        frame: RootFrameId,
        caller: Option<UserdataRef>,
        table: Option<TableRef>,
    ) -> ChildResult<()> {
        let host = vm.host_context();
        let heap = installed_heap(&host)?;
        let stats = heap.stats();
        require([
            (
                "same explicit root frame",
                heap.current_frame() == Some(frame) && stats.root_slots == 2,
            ),
            (
                "only expected occupied root slots",
                stats.live_roots == u32::from(caller.is_some()) + u32::from(table.is_some()),
            ),
            (
                "Caller root slot",
                heap.rooted_userdata(frame, 0).map_err(child_heap_error)? == caller,
            ),
            (
                "child table root slot",
                heap.rooted_table(frame, 1).map_err(child_heap_error)? == table,
            ),
        ])?;
        Ok(())
    }

    fn collect_at(
        run: &mut CloseRun,
        cut: AllocationCut,
        frame: RootFrameId,
        graph: &ChildGraph,
        table: OpenTable,
        omit_caller: bool,
    ) -> ChildResult<ChildHeapSample> {
        graph.check(run)?;
        table.check(&mut run.vm)?;
        check_child_roots(&mut run.vm, frame, Some(graph.caller), Some(table.table))?;
        require([(
            "collection before table-to-Caller store",
            with_child_heap(&mut run.vm, |heap| heap.number_userdata(table.table, 1.0))?.is_none(),
        )])?;
        if omit_caller {
            with_child_heap(&mut run.vm, |heap| heap.clear_root(frame, 0))?;
        }
        let caller = (!omit_caller).then_some(graph.caller);
        check_child_roots(&mut run.vm, frame, caller, Some(table.table))?;
        let before = ChildHeapSample::read(run)?;
        let report =
            heap::scheduler_collect(&mut run.vm.host_context()).map_err(child_heap_error)?;
        let after = ChildHeapSample::read(run)?;
        if after.stats.collections != before.stats.collections + 1 {
            return Err(format!(
                "{cut:?} collection delta: {} -> {} (expected +1)",
                before.stats.collections, after.stats.collections
            )
            .into());
        }
        let (nodes, roots) = if omit_caller { (1, 1) } else { (4, 2) };
        require([
            (
                "one actual ordinary mark",
                after.mark_passes == before.mark_passes + 1,
            ),
            (
                "exact ordinary report",
                (report.marked_nodes, report.live_nodes, report.live_roots)
                    == (nodes, nodes, roots),
            ),
            (
                "exact actual post-GC occupancy",
                after.stats.live_nodes == nodes
                    && after.stats.last_marked == nodes
                    && after.stats.live_roots == roots
                    && after.resources == roots as usize,
            ),
            (
                "scheduler retained pause and stepmul",
                (after.scheduler.pause, after.scheduler.stepmul)
                    == (before.scheduler.pause, before.scheduler.stepmul),
            ),
            (
                "scheduler cycle settled",
                after.scheduler.threshold
                    == (after.scheduler.estimate / 100) * u64::from(after.scheduler.pause)
                    && after.scheduler.logical_total == after.logical_bytes
                    && after.scheduler.debt == 0
                    && after.release == (0, false),
            ),
        ])?;
        before.check_no_selection(&after)?;
        check_child_roots(&mut run.vm, frame, caller, Some(table.table))?;
        table.check(&mut run.vm)?;
        if omit_caller {
            graph.check_reclaimed(run)?;
        } else {
            graph.check(run)?;
        }
        println!(
            "{cut:?} explicit ordinary GC at IP {}: omitted_caller={omit_caller}, report={report:?}, before={before:?}, after={after:?}; exact root slots and typed table token checked; original graph {}",
            run.vm.ip(),
            if omit_caller {
                "reclaimed, original token closed"
            } else {
                "live, original token open"
            }
        );
        Ok(after)
    }

    fn drive_child_collections(
        mut run: CloseRun,
        omission: Option<AllocationCut>,
    ) -> ChildResult<Option<[u8; 6]>> {
        let [binding] = run.sealed.program.root_callable_bindings.as_slice() else {
            return Err("expected one original issuance".into());
        };
        let Some(Value::Callable(issued)) = run.vm.locals().get(binding.local_slot as usize) else {
            return Err("missing original pre-root issuance".into());
        };
        let issued = Arc::downgrade(issued);
        run.run_root()?;
        run.require_unspent_child_permit()?;
        let halt = run.read_halt_graph()?;
        require([(
            "unchanged observed Halt graph",
            matches!(&run.state, RunState::Observed(graph) if *graph == halt),
        )])?;
        let (original, parameter) = run.take()?;
        let bits = binding_bits(&run.sealed.shape, Role::Caller);
        let peer_bits = binding_bits(&run.sealed.shape, Role::Peer);
        let child = ChildFrame::certified(&run.sealed.program)?;
        let cuts = ChildCuts::from_certified(&run.sealed.program, &run.sealed.sites, &child)?;
        require([
            (
                "single spent original permit",
                matches!(run.state, RunState::Spent),
            ),
            (
                "original VM-issued callable",
                std::ptr::eq(issued.as_ptr(), Arc::as_ptr(&original))
                    && original.prototype_id == child.prototype_id
                    && original.kind == CallableKind::FunctionItem
                    && original.env.is_none(),
            ),
            (
                "original permit parameter",
                matches!(parameter, Value::Float(value) if value.to_bits() == bits),
            ),
            (
                "root Halt Core bases",
                run.vm.call_depth() == 0 && run.vm.take_callable_result().is_none(),
            ),
            (
                "Peer initially unallocated",
                binding_ref(&mut run.vm, peer_bits).is_none(),
            ),
        ])?;
        let bases = EntryBases::read(&run.vm);
        let caller = binding_ref(&mut run.vm, bits).ok_or("missing original Caller binding")?;
        let (mt, closure, installed) = {
            let host = run.vm.host_context();
            let heap = installed_heap(&host)?;
            require([
                ("no initial Lua roots", heap.current_frame().is_none()),
                (
                    "Caller finalizer not selected or settled",
                    heap.finalizer_flags(caller).map_err(child_heap_error)? == (false, false),
                ),
            ])?;
            heap::observe_installed_userdata_gc(heap, caller).map_err(child_heap_error)?
        };
        let metatable = OpenTable::read(&mut run.vm, mt)?;
        require([(
            "same installed callable and token",
            Arc::ptr_eq(&original, &installed) && metatable.token == halt.metatable_handle()?,
        )])?;
        let graph = ChildGraph {
            halt,
            caller,
            metatable,
            closure,
            bits,
        };
        let baseline = ChildHeapSample::read(&mut run)?;
        require([(
            "original graph only at root Halt",
            (
                baseline.stats.live_nodes,
                baseline.stats.root_slots,
                baseline.stats.live_roots,
                baseline.resources,
            ) == (3, 0, 0, 1),
        )])?;
        let frame = with_child_heap(&mut run.vm, |heap| heap.enter_roots(2))?;

        // All normal exits after entering the frame retire that exact frame.
        let outcome = (|| {
            with_child_heap(&mut run.vm, |heap| {
                heap.write_userdata_root(frame, 0, caller)
            })?;
            run.vm.set_fuel_check_interval(1)?;
            run.vm.set_fuel(1);
            let self_witness = Arc::clone(&original);
            let status = run
                .vm
                .start_callable(Value::Callable(original), &[parameter])?;
            let (core_frame, _, _) = child.read_entry(&run.vm, bases, bits, &self_witness)?;
            let exec = ChildExecution {
                child,
                cuts,
                bases,
                frame: core_frame,
                original: self_witness,
            };
            exec.check_paused(&mut run, status, exec.child.entry_ip)?;
            println!(
                "original root Halt, original Program/arena/heap and one permit take; child cuts={:?}, entry={}, frame={:?}, original Caller bits={bits:#x}",
                exec.cuts, exec.child.entry_ip, exec.frame
            );
            drive_child_cuts(
                &mut run, &exec, frame, &graph, peer_bits, omission, &baseline,
            )
        })();
        let cleanup: ChildResult<()> = (|| {
            with_child_heap(&mut run.vm, |heap| heap.leave_roots(frame))?;
            let host = run.vm.host_context();
            let heap = installed_heap(&host)?;
            let stats = heap.stats();
            require([(
                "exact child root frame retired",
                heap.current_frame().is_none()
                    && (stats.root_slots, stats.live_roots)
                        == (baseline.stats.root_slots, baseline.stats.live_roots)
                    && matches!(heap.rooted_userdata(frame, 0), Err(HeapError::StaleFrame)),
            )])?;
            println!(
                "retired original test root frame: slots={}, live={}",
                stats.root_slots, stats.live_roots
            );
            Ok(())
        })();
        match (outcome, cleanup) {
            (outcome, Ok(())) => outcome,
            (Ok(_), Err(cleanup)) => Err(format!("child root retirement: {cleanup}").into()),
            (Err(error), Err(cleanup)) => {
                Err(format!("child execution: {error}; root retirement: {cleanup}").into())
            }
        }
    }

    fn drive_child_cuts(
        run: &mut CloseRun,
        exec: &ChildExecution,
        frame: RootFrameId,
        graph: &ChildGraph,
        peer_bits: u64,
        omission: Option<AllocationCut>,
        baseline: &ChildHeapSample,
    ) -> ChildResult<Option<[u8; 6]>> {
        exec.pause_at(run, exec.cuts.table.ip)?;
        exec.check_parameter(&run.vm, graph.bits)?;
        graph.check(run)?;
        check_child_roots(&mut run.vm, frame, Some(graph.caller), None)?;
        require([(
            "empty stack before new_table",
            exec.operands(&run.vm)?.is_empty(),
        )])?;
        let pre = ChildHeapSample::read(run)?;
        baseline.check_no_collection(&pre)?;
        require([(
            "A1 begins with original occupancy",
            (pre.stats.live_nodes, pre.resources)
                == (baseline.stats.live_nodes, baseline.resources),
        )])?;
        exec.allocation(run, exec.cuts.table)?;
        exec.check_parameter(&run.vm, graph.bits)?;
        check_child_roots(&mut run.vm, frame, Some(graph.caller), None)?;
        let table = {
            let [value @ Value::Array(_)] = exec.operands(&run.vm)? else {
                return Err("new_table did not return its Array carrier".into());
            };
            let carrier = value.clone();
            let host = run.vm.host_context();
            let GuestClass::Table(table) = installed_heap(&host)?.guest_class(&carrier) else {
                return Err("new_table result is not an original heap table".into());
            };
            table
        };
        let table = OpenTable::read(&mut run.vm, table)?;
        let post = ChildHeapSample::read(run)?;
        pre.check_no_collection(&post)?;
        require([
            (
                "new table and token differ from original metatable",
                table.table != graph.metatable.table && table.token != graph.metatable.token,
            ),
            (
                "new table allocation commits one node and resource",
                (post.stats.live_nodes, post.resources)
                    == (pre.stats.live_nodes + 1, pre.resources + 1),
            ),
        ])?;
        println!(
            "Table allocation {:?}: before={pre:?}, after={post:?}; actual issued carrier, open token, identical Caller and self",
            exec.cuts.table
        );
        with_child_heap(&mut run.vm, |heap| heap.write_root(frame, 1, table.table))?;
        let after_gc1 = collect_at(
            run,
            AllocationCut::Table,
            frame,
            graph,
            table,
            omission == Some(AllocationCut::Table),
        )?;
        exec.check_paused_frame(run, exec.cuts.table.next)?;
        exec.check_parameter(&run.vm, graph.bits)?;
        if omission == Some(AllocationCut::Table) {
            return Ok(None);
        }

        exec.pause_at(run, exec.cuts.peer.ip)?;
        exec.check_parameter(&run.vm, graph.bits)?;
        graph.check(run)?;
        table.check(&mut run.vm)?;
        check_child_roots(&mut run.vm, frame, Some(graph.caller), Some(table.table))?;
        require([
            (
                "original Peer operand staged",
                matches!(exec.operands(&run.vm)?, [Value::Float(value)] if value.to_bits() == peer_bits),
            ),
            (
                "Peer not allocated before Call",
                binding_ref(&mut run.vm, peer_bits).is_none(),
            ),
            (
                "no table-to-Caller edge before Peer allocation",
                with_child_heap(&mut run.vm, |heap| heap.number_userdata(table.table, 1.0))?
                    .is_none(),
            ),
        ])?;
        let saved_table = run
            .vm
            .locals()
            .get(exec.frame.local_base + Role::Table as usize)
            .ok_or("child table local")?
            .clone();
        require([(
            "frame-relative child table local",
            with_child_heap(&mut run.vm, |heap| Ok(heap.guest_class(&saved_table)))?
                == GuestClass::Table(table.table),
        )])?;
        let pre = ChildHeapSample::read(run)?;
        after_gc1.check_no_collection(&pre)?;
        exec.allocation(run, exec.cuts.peer)?;
        exec.check_parameter(&run.vm, graph.bits)?;
        let peer =
            binding_ref(&mut run.vm, peer_bits).ok_or("allocation did not publish Peer binding")?;
        require([(
            "real bare Peer allocation",
            matches!(exec.operands(&run.vm)?, [Value::Null])
                && graph.caller != peer
                && with_child_heap(&mut run.vm, |heap| {
                    Ok(heap.userdata_metatable(peer)?.is_none()
                        && heap.finalizer_flags(peer)? == (false, false)
                        && matches!(
                            heap.published_userdata_token(peer),
                            Err(HeapError::StaleHandle)
                        ))
                })?,
        )])?;
        let post = ChildHeapSample::read(run)?;
        pre.check_no_collection(&post)?;
        require([(
            "Peer allocation commits one bare node",
            (post.stats.live_nodes, post.resources) == (pre.stats.live_nodes + 1, pre.resources),
        )])?;
        println!(
            "Peer allocation {:?}: before={pre:?}, after={post:?}; new bare Peer, identical Caller and self",
            exec.cuts.peer
        );
        let after_gc2 = collect_at(
            run,
            AllocationCut::Peer,
            frame,
            graph,
            table,
            omission == Some(AllocationCut::Peer),
        )?;
        exec.check_paused_frame(run, exec.cuts.peer.next)?;
        exec.check_parameter(&run.vm, graph.bits)?;
        require([(
            "GC2 reclaimed the unrooted Peer, keeping its stale binding",
            binding_ref(&mut run.vm, peer_bits) == Some(peer)
                && with_child_heap(&mut run.vm, |heap| {
                    Ok(matches!(
                        heap.require_userdata(peer),
                        Err(HeapError::StaleHandle)
                    ))
                })?,
        )])?;
        println!(
            "GC2 reclaimed the real unrooted Peer; original binding still holds that stale generation"
        );
        if omission == Some(AllocationCut::Peer) {
            return Ok(None);
        }

        exec.pause_at(run, exec.cuts.store.ip)?;
        let [value, Value::Float(key), Value::Float(caller)] = exec.operands(&run.vm)? else {
            return Err("original store operands have wrong shape".into());
        };
        require([(
            "original store numeric operands",
            key.to_bits() == 1.0_f64.to_bits() && caller.to_bits() == graph.bits,
        )])?;
        let carrier = value.clone();
        require([(
            "original store table operand",
            with_child_heap(&mut run.vm, |heap| Ok(heap.guest_class(&carrier)))?
                == GuestClass::Table(table.table),
        )])?;
        exec.pause_at(run, exec.cuts.compare.next)?;
        require([
            (
                "real comparison result",
                matches!(exec.operands(&run.vm)?, [Value::Bool(true)]),
            ),
            (
                "real stored edge to Caller",
                with_child_heap(&mut run.vm, |heap| heap.number_userdata(table.table, 1.0))?
                    == Some(graph.caller),
            ),
        ])?;
        println!(
            "original store and compare: table[1] is the original Caller; Bool(true) at IP {}",
            run.vm.ip()
        );
        exec.pause_at(run, exec.cuts.ret)?;
        require([
            (
                "in-flight Bytes before Ret",
                matches!(exec.operands(&run.vm)?, [Value::Bytes(bytes)] if bytes.as_slice() == CHILD_ERROR),
            ),
            (
                "no host result before Ret",
                run.vm.take_callable_result().is_none(),
            ),
        ])?;
        run.vm.set_fuel(1);
        let status = host_owner::Collection::run_vm(&mut run.vm, None)?;
        require([
            (
                "actual child Ret/Halt",
                matches!(status, VmStatus::Halted)
                    && run.vm.ip() == exec.cuts.end
                    && run.vm.get_fuel() == Some(0),
            ),
            (
                "child continuation retired to root bases",
                run.vm.call_depth() == 0
                    && run.vm.execution_frames().is_empty()
                    && EntryBases::read(&run.vm) == exec.bases,
            ),
        ])?;
        let Some(Value::Bytes(returned)) = run.vm.take_callable_result() else {
            return Err("actual child Halt did not publish Bytes".into());
        };
        let bytes: [u8; 6] = returned.as_slice().try_into()?;
        require([
            (
                "guest error envelope and binary payload",
                bytes == CHILD_ERROR,
            ),
            (
                "host return drained exactly once",
                run.vm.take_callable_result().is_none(),
            ),
        ])?;
        graph.check(run)?;
        table.check(&mut run.vm)?;
        check_child_roots(&mut run.vm, frame, Some(graph.caller), Some(table.table))?;
        let halt = ChildHeapSample::read(run)?;
        after_gc2.check_no_collection(&halt)?;
        println!(
            "actual child Halt at IP {}, Core bases {:?} restored; returned {bytes:?} once, original graph and typed tokens still live",
            run.vm.ip(),
            exec.bases
        );
        Ok(Some(bytes))
    }

    use vm::VmError;

    #[test]
    fn close_permit_original_child_invoke_returns_guest_error_bytes_and_restores_scheduler() {
        check_atomic_child(AtomicExit::GuestBytes);
    }

    #[test]
    fn close_permit_original_child_invoke_propagates_host_fault_and_restores_scheduler() {
        check_atomic_child(AtomicExit::HostError);
        drive_scheduler_child(fresh_run(), SchedulerLane::StagedHostError)
            .unwrap_or_else(|error| panic!("staged HostError: {error}"));
    }

    #[test]
    fn close_permit_original_child_invoke_fuel_exits_restore_scheduler() {
        check_atomic_child(AtomicExit::FuelEntry);
        check_atomic_child(AtomicExit::FuelYield);
    }

    #[test]
    fn close_permit_original_child_invoke_epoch_entry_error_restores_scheduler() {
        check_atomic_child(AtomicExit::EpochEntry);
    }

    #[test]
    fn close_permit_original_child_staged_yields_keep_bracket_until_halt() {
        drive_scheduler_child(fresh_run(), SchedulerLane::StagedHalt)
            .unwrap_or_else(|error| panic!("staged Fuel/Epoch/Halt: {error}"));
    }

    #[derive(Clone, Copy, Debug)]
    enum AtomicExit {
        GuestBytes,
        HostError,
        FuelEntry,
        FuelYield,
        EpochEntry,
    }

    #[derive(Clone, Copy, Debug)]
    enum SchedulerLane {
        Atomic(AtomicExit),
        StagedHostError,
        StagedHalt,
    }

    fn check_atomic_child(exit: AtomicExit) {
        drive_scheduler_child(fresh_run(), SchedulerLane::Atomic(exit))
            .unwrap_or_else(|error| panic!("atomic {exit:?}: {error}"));
    }

    #[derive(Debug, PartialEq, Eq)]
    struct SchedulerRecord {
        state: heap::SchedulerState,
        release: (u64, bool),
        bracket_open: bool,
        due: bool,
    }

    #[derive(Debug, PartialEq, Eq)]
    struct SchedulerChildSample {
        scheduler: SchedulerRecord,
        stats: heap::HeapStats,
        resources: usize,
        scan: (u64, u64, u64),
    }

    impl SchedulerChildSample {
        fn read(run: &mut CloseRun) -> ChildResult<Self> {
            run.check_child_vm()?;
            run.origin.check(&mut run.vm)?;
            let mut host = run.vm.host_context();
            require([
                (
                    "no pending or published finalizer",
                    heap::pending_finalizer_count(&mut host).map_err(child_heap_error)? == 0
                        && heap::pending_finalizer_published_count(&mut host)
                            .map_err(child_heap_error)?
                            == 0,
                ),
                (
                    "no host operations",
                    host.execution_scope().operations().is_empty(),
                ),
            ])?;
            let heap = installed_heap(&host)?;
            require([("no saved sweep tail", !heap.has_sweep_tail())])?;
            let scan = heap.scan_meter();
            Ok(Self {
                scheduler: SchedulerRecord {
                    state: heap.scheduler_state(),
                    release: heap.scheduler_release_accounting(),
                    bracket_open: heap.scheduler_finalizer_open(),
                    due: heap.scheduler_due(),
                },
                stats: heap.stats(),
                resources: host.resource_count(),
                scan: (
                    scan.mark_passes,
                    scan.pending_finalizer_scan_slots,
                    scan.pending_finalizers_selected,
                ),
            })
        }

        fn check_no_collection(&self, after: &Self) -> ChildResult<()> {
            require([(
                "no collection, mark, or finalizer selection during callback",
                self.stats.collections == after.stats.collections && self.scan == after.scan,
            )])?;
            Ok(())
        }
    }

    struct SchedulerChild {
        child: ChildFrame,
        cuts: ChildCuts,
        bases: EntryBases,
        graph: ChildGraph,
        peer_bits: u64,
        issued: std::sync::Weak<CallableValue>,
    }

    impl SchedulerChild {
        fn prepare(run: &mut CloseRun) -> ChildResult<(Self, Arc<CallableValue>, Value)> {
            let [binding] = run.sealed.program.root_callable_bindings.as_slice() else {
                return Err("scheduler child: expected one issuance".into());
            };
            let Some(Value::Callable(issued)) = run.vm.locals().get(binding.local_slot as usize)
            else {
                return Err("scheduler child: missing pre-root issuance".into());
            };
            let issued = Arc::downgrade(issued);
            run.run_root()?;
            run.require_unspent_child_permit()?;
            let halt = run.read_halt_graph()?;
            require([(
                "original observed Halt graph",
                matches!(&run.state, RunState::Observed(graph) if *graph == halt),
            )])?;
            let (original, parameter) = run.take()?;
            let child = ChildFrame::certified(&run.sealed.program)?;
            let cuts = ChildCuts::from_certified(&run.sealed.program, &run.sealed.sites, &child)?;
            let bits = binding_bits(&run.sealed.shape, Role::Caller);
            let peer_bits = binding_bits(&run.sealed.shape, Role::Peer);
            let bases = EntryBases::read(&run.vm);
            require([
                (
                    "one spent permit holds the original Arc and Float",
                    matches!(run.state, RunState::Spent)
                        && std::ptr::eq(issued.as_ptr(), Arc::as_ptr(&original))
                        && original.prototype_id == child.prototype_id
                        && matches!(parameter, Value::Float(value) if value.to_bits() == bits),
                ),
                (
                    "Peer absent at root Halt",
                    binding_ref(&mut run.vm, peer_bits).is_none(),
                ),
            ])?;
            Self::check_core_exit(run, bases)?;
            let caller = binding_ref(&mut run.vm, bits).ok_or("missing original Caller binding")?;
            let (mt, closure, installed) = with_child_heap(&mut run.vm, |heap| {
                heap::observe_installed_userdata_gc(heap, caller)
            })?;
            let metatable = OpenTable::read(&mut run.vm, mt)?;
            require([
                (
                    "original installed closure and metatable token",
                    Arc::ptr_eq(&installed, &original)
                        && metatable.token == halt.metatable_handle()?,
                ),
                (
                    "no original Lua roots or selected Caller",
                    with_child_heap(&mut run.vm, |heap| {
                        Ok(heap.current_frame().is_none()
                            && heap.finalizer_flags(caller)? == (false, false))
                    })?,
                ),
            ])?;
            let graph = ChildGraph {
                halt,
                caller,
                metatable,
                closure,
                bits,
            };
            println!(
                "original root Halt and single permit take; original Program/arena/heap and Arc; Caller bits={bits:#x}; entry={}, new_table={:?}, Ret={}, end={}",
                child.entry_ip, cuts.table, cuts.ret, cuts.end
            );
            Ok((
                Self {
                    child,
                    cuts,
                    bases,
                    graph,
                    peer_bits,
                    issued,
                },
                original,
                parameter,
            ))
        }

        fn check_core_exit(run: &mut CloseRun, bases: EntryBases) -> ChildResult<()> {
            require([
                (
                    "Core returned to root frame/stack/local bases",
                    run.vm.call_depth() == 0
                        && run.vm.execution_frames().is_empty()
                        && EntryBases::read(&run.vm) == bases,
                ),
                (
                    "Core result slot empty",
                    run.vm.take_callable_result().is_none(),
                ),
            ])?;
            Ok(())
        }

        fn check_root(&self, run: &mut CloseRun, frame: RootFrameId) -> ChildResult<()> {
            require([(
                "one current root slot contains the original Caller",
                with_child_heap(&mut run.vm, |heap| {
                    let stats = heap.stats();
                    Ok(heap.current_frame() == Some(frame)
                        && (stats.root_slots, stats.live_roots) == (1, 1)
                        && heap.rooted_userdata(frame, 0)? == Some(self.graph.caller))
                })?,
            )])?;
            self.graph.check(run)
        }

        fn check_effects(
            &self,
            run: &mut CloseRun,
            before: &SchedulerChildSample,
            after: &SchedulerChildSample,
            completed: bool,
        ) -> ChildResult<()> {
            before.check_no_collection(after)?;
            self.graph.check(run)?;
            if !completed {
                require([
                    (
                        "no child allocation or store committed",
                        before.stats == after.stats && before.resources == after.resources,
                    ),
                    (
                        "no Peer binding committed",
                        binding_ref(&mut run.vm, self.peer_bits).is_none(),
                    ),
                ])?;
                return Ok(());
            }
            let peer = binding_ref(&mut run.vm, self.peer_bits).ok_or("missing allocated Peer")?;
            let table = with_child_heap(&mut run.vm, |heap| {
                heap.require_userdata(peer)?;
                let table = heap
                    .live_table_refs()
                    .into_iter()
                    .find(|table| *table != self.graph.metatable.table);
                Ok((
                    table,
                    heap.userdata_metatable(peer)?.is_none()
                        && heap.finalizer_flags(peer)? == (false, false)
                        && heap.published_userdata_token(peer).is_err(),
                ))
            })?;
            let (Some(table), true) = table else {
                return Err("missing actual child table or bare Peer".into());
            };
            let table = OpenTable::read(&mut run.vm, table)?;
            require([
                ("actual Ret end IP", run.vm.ip() == self.cuts.end),
                (
                    "two live allocations, one resource and one edge",
                    after.stats.live_nodes == before.stats.live_nodes + 2
                        && after.resources == before.resources + 1
                        && after.stats.live_edges == before.stats.live_edges + 1,
                ),
                (
                    "fresh Peer and table token; actual table[1] is the original Caller",
                    peer != self.graph.caller
                        && table.token != self.graph.metatable.token
                        && with_child_heap(&mut run.vm, |heap| {
                            heap.number_userdata(table.table, 1.0)
                        })? == Some(self.graph.caller),
                ),
            ])?;
            Ok(())
        }

        fn arm_fault(&self, run: &mut CloseRun) -> ChildResult<()> {
            let fault = host_owner::CloseChildNewTableFault {
                program: Arc::clone(&run.sealed.program),
                post_call_ip: self.cuts.table.next,
                frame: VmExecutionFrameSnapshot {
                    continuation: vm::vm::VmFrameContinuation::ReturnToHost,
                    operand_stack_base: self.bases.stack,
                    local_base: self.bases.locals,
                    local_count: self.child.local_count,
                    prototype_id: Some(self.child.prototype_id),
                },
                parameter_slot: self.child.parameter_slot,
                self_slot: self.child.self_slot,
                caller_bits: self.graph.bits,
                issued: self.issued.clone(),
                hit: false,
            };
            let mut host = run.vm.host_context();
            require([(
                "unarmed original scope",
                host.scope_state::<host_owner::CloseChildNewTableFault>()
                    .is_none(),
            )])?;
            host.scope_state_or_insert_with(|| fault)?;
            Ok(())
        }

        fn check_fault(run: &mut CloseRun, expected: Option<bool>) -> ChildResult<()> {
            let actual = run
                .vm
                .host_context()
                .scope_state::<host_owner::CloseChildNewTableFault>()
                .map(|fault| fault.hit);
            println!("first new_table one-shot fault: hit={actual:?}");
            require([("actual fault presence and hit", actual == expected)])?;
            Ok(())
        }
    }

    fn combine_child_cleanup<T>(
        outcome: ChildResult<T>,
        context: &str,
        cleanup: ChildResult<()>,
    ) -> ChildResult<T> {
        match (outcome, cleanup) {
            (outcome, Ok(())) => outcome,
            (Ok(_), Err(cleanup)) => Err(format!("{context}: {cleanup}").into()),
            (Err(outcome), Err(cleanup)) => Err(format!("{outcome}; {context}: {cleanup}").into()),
        }
    }

    fn drive_scheduler_child(mut run: CloseRun, lane: SchedulerLane) -> ChildResult<()> {
        let (child, original, parameter) = SchedulerChild::prepare(&mut run)?;
        let baseline = SchedulerChildSample::read(&mut run)?;
        require([(
            "root Halt has only the original installed graph",
            (
                baseline.stats.live_nodes,
                baseline.stats.root_slots,
                baseline.stats.live_roots,
                baseline.resources,
            ) == (3, 0, 0, 1),
        )])?;
        let frame = with_child_heap(&mut run.vm, |heap| heap.enter_roots(1))?;
        let mut needs_leave = false;
        let outcome = (|| {
            with_child_heap(&mut run.vm, |heap| {
                heap.write_userdata_root(frame, 0, child.graph.caller)?;
                heap.scheduler_set_pause(155);
                heap.scheduler_set_stepmul(33);
                heap.scheduler_restart(0);
                Ok(())
            })?;
            child.check_root(&mut run, frame)?;
            let outer = SchedulerChildSample::read(&mut run)?;
            require([(
                "outer scheduler is nondefault, due, running, and unbracketed",
                outer.scheduler.state.pause == 155
                    && outer.scheduler.state.stepmul == 33
                    && !outer.scheduler.state.stopped()
                    && outer.scheduler.due
                    && !outer.scheduler.bracket_open
                    && !outer.scheduler.release.1,
            )])?;
            host_owner::enter_finalizer_callback(&mut run.vm.host_context())?;
            needs_leave = true;
            let entered = SchedulerChildSample::read(&mut run)?;
            let mut stopped = outer.scheduler.state;
            stopped.threshold = heap::LJ_MAX_MEM;
            require([(
                "enter changes only threshold, bracket and due",
                entered.scheduler
                    == SchedulerRecord {
                        state: stopped,
                        release: outer.scheduler.release,
                        bracket_open: true,
                        due: false,
                    },
            )])?;
            println!(
                "{lane:?} S_outer={:?}; S_entered={:?}",
                outer.scheduler, entered.scheduler
            );

            match lane {
                SchedulerLane::Atomic(exit) => {
                    let config = configure_atomic(&mut run, &child.cuts, exit)?;
                    if matches!(exit, AtomicExit::HostError) {
                        child.arm_fault(&mut run)?;
                    }
                    let raw = run
                        .vm
                        .invoke_callable(Value::Callable(original), &[parameter]);
                    let raw_sample = SchedulerChildSample::read(&mut run);
                    let core_exit = SchedulerChild::check_core_exit(&mut run, child.bases);
                    let leave = host_owner::leave_finalizer_callback(&mut run.vm.host_context());
                    needs_leave = false; // Exactly one explicit restoration attempt after invoke.
                    let clean = SchedulerChildSample::read(&mut run);
                    println!(
                        "{exit:?} raw={raw:?}; S_raw={:?}; leave={leave:?}; S_clean={:?}",
                        raw_sample.as_ref().map(|sample| &sample.scheduler),
                        clean.as_ref().map(|sample| &sample.scheduler)
                    );
                    let outcome = (|| {
                        check_atomic_result(&raw, exit, config)?;
                        core_exit?;
                        let raw_sample = raw_sample?;
                        require([(
                            "raw invoke preserves the entered bracket",
                            raw_sample.scheduler == entered.scheduler,
                        )])?;
                        let clean = clean?;
                        require([(
                            "atomic scheduler restore after real invoke (S_clean == S_outer)",
                            clean.scheduler == outer.scheduler,
                        )])?;
                        child.check_effects(
                            &mut run,
                            &outer,
                            &raw_sample,
                            matches!(exit, AtomicExit::GuestBytes),
                        )?;
                        SchedulerChild::check_fault(
                            &mut run,
                            matches!(exit, AtomicExit::HostError).then_some(true),
                        )
                    })();
                    combine_child_cleanup(
                        outcome,
                        "atomic explicit leave",
                        leave.map_err(Into::into),
                    )?;
                }
                SchedulerLane::StagedHostError | SchedulerLane::StagedHalt => {
                    let staged = StagedSchedulerChild {
                        child: &child,
                        outer: &outer,
                        entered: &entered,
                    };
                    staged.drive(
                        &mut run,
                        original,
                        parameter,
                        matches!(lane, SchedulerLane::StagedHostError),
                    )?;
                }
            }
            child.check_root(&mut run, frame)
        })();

        // Only faulted setup or staged failures can leave an open bracket here.
        // The sampled outcome is kept even if this fallback successfully cleans it.
        let bracket_cleanup: ChildResult<()> = (|| {
            if needs_leave && installed_heap(&run.vm.host_context())?.scheduler_finalizer_open() {
                host_owner::leave_finalizer_callback(&mut run.vm.host_context())?;
            }
            Ok(())
        })();
        let root_cleanup: ChildResult<()> = (|| {
            with_child_heap(&mut run.vm, |heap| heap.leave_roots(frame))?;
            let host = run.vm.host_context();
            let heap = installed_heap(&host)?;
            let stats = heap.stats();
            require([(
                "original test frame retired; root occupancy restored",
                heap.current_frame().is_none()
                    && (stats.root_slots, stats.live_roots) == (0, 0)
                    && matches!(heap.rooted_userdata(frame, 0), Err(HeapError::StaleFrame)),
            )])?;
            println!(
                "{lane:?} retired original test root; slots={}, live={}",
                stats.root_slots, stats.live_roots
            );
            Ok(())
        })();
        let outcome =
            combine_child_cleanup(outcome, "fallback bracket retirement", bracket_cleanup);
        combine_child_cleanup(outcome, "Caller root retirement", root_cleanup)
    }

    fn configure_atomic(
        run: &mut CloseRun,
        cuts: &ChildCuts,
        exit: AtomicExit,
    ) -> ChildResult<Option<u64>> {
        let vm = &mut run.vm;
        if matches!(exit, AtomicExit::EpochEntry) {
            vm.clear_fuel();
            vm.set_epoch_check_interval(1)?;
            vm.set_epoch_deadline(0)?;
            let deadline = vm.current_epoch();
            require([(
                "zero-delta epoch deadline established",
                vm.epoch_deadline() == Some(deadline)
                    && vm.epoch_deadline_delta() == Some(0)
                    && vm.epoch_check_interval() == 1
                    && vm.get_fuel().is_none(),
            )])?;
            return Ok(Some(deadline));
        }
        vm.set_fuel_check_interval(1)?;
        vm.set_fuel(match exit {
            AtomicExit::FuelEntry => 0,
            AtomicExit::FuelYield => 1,
            _ => 1 + cuts.starts.len() as u64,
        });
        Ok(None)
    }

    fn check_atomic_result(
        raw: &Result<Value, VmError>,
        exit: AtomicExit,
        epoch: Option<u64>,
    ) -> ChildResult<()> {
        let correct = match (exit, raw) {
            (AtomicExit::GuestBytes, Ok(Value::Bytes(bytes))) => bytes.as_slice() == CHILD_ERROR,
            (AtomicExit::HostError, Err(VmError::HostError(message))) => {
                message == host_owner::CloseChildNewTableFault::MESSAGE
            }
            (
                AtomicExit::FuelEntry,
                Err(VmError::OutOfFuel {
                    needed: 1,
                    remaining: 0,
                }),
            ) => true,
            (AtomicExit::FuelYield, Err(VmError::InvalidFrameState("host invocation yielded"))) => {
                true
            }
            (AtomicExit::EpochEntry, Err(VmError::EpochDeadlineReached { current, deadline })) => {
                Some(*current) == epoch && current == deadline
            }
            _ => false,
        };
        if !correct {
            return Err(format!("wrong atomic {exit:?} result: {raw:?}").into());
        }
        Ok(())
    }

    struct StagedSchedulerChild<'a> {
        child: &'a SchedulerChild,
        outer: &'a SchedulerChildSample,
        entered: &'a SchedulerChildSample,
    }

    impl StagedSchedulerChild<'_> {
        fn drive(
            &self,
            run: &mut CloseRun,
            original: Arc<CallableValue>,
            parameter: Value,
            fault: bool,
        ) -> ChildResult<()> {
            let child = self.child;
            if fault {
                child.arm_fault(run)?;
            }
            run.vm.set_fuel_check_interval(1)?;
            run.vm.set_fuel(1);
            let original_self = Arc::clone(&original);
            let status = run
                .vm
                .start_callable(Value::Callable(original), &[parameter])?;
            let (frame, _, _) =
                child
                    .child
                    .read_entry(&run.vm, child.bases, child.graph.bits, &original_self)?;
            require([(
                "actual Fuel pause before any child opcode",
                matches!(status, VmStatus::Yielded)
                    && run.vm.last_yield_reason() == Some(VmYieldReason::Fuel)
                    && run.vm.get_fuel() == Some(0)
                    && run.vm.take_callable_result().is_none(),
            )])?;
            self.check_pause(run, "Fuel", &frame)?;

            if fault {
                let from = run.vm.ip();
                let to = child.cuts.table.ip;
                let budget = child.cuts.budget_to(from, to)?;
                if budget != 0 {
                    run.vm.set_fuel(budget);
                    let stopped = host_owner::Collection::run_vm(&mut run.vm, None)?;
                    require([(
                        "actual pre-new_table Fuel pause",
                        matches!(stopped, VmStatus::Yielded)
                            && run.vm.ip() == to
                            && run.vm.last_yield_reason() == Some(VmYieldReason::Fuel)
                            && run.vm.get_fuel() == Some(0),
                    )])?;
                    self.check_pause(run, "pre-new_table Fuel", &frame)?;
                }
                run.vm.set_fuel(1);
                let raw = host_owner::Collection::run_vm(&mut run.vm, None);
                let clean = SchedulerChildSample::read(run)?;
                println!(
                    "staged HostError raw={raw:?}; S_clean={:?}; IP={}, depth={}, frames={:?}",
                    clean.scheduler,
                    run.vm.ip(),
                    run.vm.call_depth(),
                    run.vm.execution_frames()
                );
                require([
                    (
                        "actual staged first-new_table HostError",
                        matches!(&raw, Err(VmError::HostError(message)) if message == host_owner::CloseChildNewTableFault::MESSAGE),
                    ),
                    (
                        "staged error restored scheduler through Collection::run_vm",
                        clean.scheduler == self.outer.scheduler,
                    ),
                    (
                        "staged error leaves the real child frame, with no host result",
                        run.vm.ip() == child.cuts.table.next
                            && run.vm.call_depth() == 1
                            && run.vm.execution_frames() == std::slice::from_ref(&frame)
                            && run.vm.take_callable_result().is_none(),
                    ),
                ])?;
                child.check_effects(run, self.outer, &clean, false)?;
                return SchedulerChild::check_fault(run, Some(true));
            }

            let locals = run.vm.locals().to_vec();
            run.vm.clear_fuel();
            run.vm.set_epoch_check_interval(1)?;
            run.vm.set_epoch_deadline(0)?;
            require([(
                "Epoch armed on the live Fuel-paused frame",
                run.vm.get_fuel().is_none()
                    && run.vm.epoch_deadline() == Some(run.vm.current_epoch())
                    && run.vm.epoch_check_interval() == 1,
            )])?;
            let status = host_owner::Collection::run_vm(&mut run.vm, None)?;
            let (epoch_frame, _, _) =
                child
                    .child
                    .read_entry(&run.vm, child.bases, child.graph.bits, &original_self)?;
            require([(
                "actual Epoch pause without advancing IP, frame, stack or locals",
                matches!(status, VmStatus::Yielded)
                    && run.vm.last_yield_reason() == Some(VmYieldReason::Epoch)
                    && epoch_frame == frame
                    && run.vm.locals() == locals
                    && run.vm.take_callable_result().is_none(),
            )])?;
            self.check_pause(run, "Epoch", &frame)?;

            run.vm.clear_epoch_deadline();
            run.vm.set_fuel_check_interval(1)?;
            let budget = child.cuts.budget_to(run.vm.ip(), child.cuts.ret)? + 1;
            run.vm.set_fuel(budget);
            let raw = host_owner::Collection::run_vm(&mut run.vm, None);
            let clean = SchedulerChildSample::read(run)?;
            let result = run.vm.take_callable_result();
            println!(
                "staged Halt raw={raw:?}; S_clean={:?}; result={result:?}",
                clean.scheduler
            );
            require([
                (
                    "real Halt after resuming the same child",
                    matches!(raw, Ok(VmStatus::Halted)) && run.vm.get_fuel() == Some(0),
                ),
                (
                    "staged Halt restored scheduler through Collection::run_vm",
                    clean.scheduler == self.outer.scheduler,
                ),
                (
                    "real host return contains guest error envelope",
                    matches!(result, Some(Value::Bytes(bytes)) if bytes.as_slice() == CHILD_ERROR),
                ),
            ])?;
            SchedulerChild::check_core_exit(run, child.bases)?;
            child.check_effects(run, self.outer, &clean, true)?;
            SchedulerChild::check_fault(run, None)
        }

        fn check_pause(
            &self,
            run: &mut CloseRun,
            reason: &str,
            frame: &VmExecutionFrameSnapshot,
        ) -> ChildResult<()> {
            let pause = SchedulerChildSample::read(run)?;
            println!(
                "actual {reason} yield at IP {}; frame={frame:?}; scheduler={:?}",
                run.vm.ip(),
                pause.scheduler
            );
            if pause.scheduler != self.entered.scheduler {
                return Err(format!(
                    "{reason} yield must preserve the original open scheduler bracket"
                )
                .into());
            }
            self.child.check_effects(run, self.entered, &pause, false)
        }
    }
}
