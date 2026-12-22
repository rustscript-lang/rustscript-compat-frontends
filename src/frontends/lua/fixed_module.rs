//! Immutable two-file snapshot, private source plugin and single-VM runner.
use super::{emit, host_owner, plan::fixed_module as shape};
use std::{
    fmt, fs,
    io::{self, Read},
    num::NonZeroU64,
    path::{Path, PathBuf},
    sync::Arc,
    task::{Context, Poll, Waker},
};
use vm::{
    CompileSourceFileOptions, FrontendIr, FrontendTypingPolicy, HostImportSchema, ModuleImport,
    ParseError, Program, SourceFrontendContext, SourceFrontendDescriptor, SourcePathError,
    SourcePlugin, Value, Vm, VmError, VmStatus, VmYieldReason,
};

pub(super) const BEGIN: &str = "lua_internal::module_begin";
pub(super) const COMMIT: &str = "lua_internal::module_commit";
pub(super) const HIT: &str = "lua_internal::module_hit";
const EDGE: &str = "lua_internal::set_edge";
const READ: &str = "lua_internal::read_number";
const COLLECT: &str = "lua_internal::collect";
const SCALAR: &str = "lua_internal::return_scalar";
const ALLOC: &str = host_owner::NEW_TABLE_AT_SAFEPOINT;

pub(super) fn imports() -> Result<Vec<(&'static str, HostImportSchema)>, VmError> {
    let main = host_owner::catalog()?;
    let allocation = host_owner::allocation_safepoint_catalog()?;
    let module = host_owner::fixed_module_catalog()?;
    [
        (ALLOC, &allocation),
        (EDGE, &main),
        (READ, &main),
        (COLLECT, &main),
        (SCALAR, &main),
        (BEGIN, &module),
        (COMMIT, &module),
        (HIT, &module),
    ]
    .into_iter()
    .map(|(name, catalog)| {
        let function = catalog
            .function(name)
            .ok_or_else(|| fault("missing bundle import"))?;
        Ok((name, HostImportSchema::from_function(catalog, function)))
    })
    .collect()
}

fn fault(message: &'static str) -> VmError {
    VmError::InvalidFrameState(message)
}

#[derive(Debug)]
pub(super) struct BundleError(String);
impl fmt::Display for BundleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for BundleError {}

struct SourceFile {
    path: PathBuf,
    text: String,
}
pub(super) struct SealedInputs {
    name: String,
    main: SourceFile,
    module: SourceFile,
    plan: shape::FixedModulePlan,
}
impl SourceFile {
    fn diagnostic(&self, phase: &str, span: super::ast::Span, message: &str) -> BundleError {
        let line = self.text.as_bytes()[..(span.start as usize).min(self.text.len())]
            .iter()
            .filter(|b| **b == b'\n')
            .count()
            + 1;
        BundleError(format!(
            "{}: {phase} refusal at bytes {}..{} (line {line}): {message}",
            self.path.display(),
            span.start,
            span.end
        ))
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= shape::NAME_LIMIT
        && name.bytes().all(|b| b.is_ascii() && !b.is_ascii_control())
}

#[cfg(target_os = "linux")]
pub(super) fn read_and_seal_bundle(
    main: &Path,
    name: &str,
    module: &Path,
) -> Result<SealedInputs, BundleError> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    fn open(path: &Path, name: &str) -> Result<(fs::File, (u64, u64)), BundleError> {
        let error = |err: io::Error| {
            BundleError(format!(
                "{}: bundle input for {name:?}: {err}",
                path.display()
            ))
        };
        if path.extension().and_then(|s| s.to_str()) != Some("lua") {
            return Err(error(io::Error::other("expected an explicit .lua path")));
        }
        // Linux O_NONBLOCK prevents a FIFO substitution from blocking before fstat.
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(0o4000)
            .open(path)
            .map_err(error)?;
        let metadata = file.metadata().map_err(error)?;
        if !metadata.is_file() {
            return Err(error(io::Error::other("expected a regular file")));
        }
        Ok((file, (metadata.dev(), metadata.ino())))
    }
    fn read(path: &Path, file: fs::File, name: &str) -> Result<SourceFile, BundleError> {
        let error = |reason: &str| {
            BundleError(format!(
                "{}: bundle input for {name:?}: {reason}",
                path.display()
            ))
        };
        let mut bytes = Vec::new();
        file.take((shape::SOURCE_LIMIT + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|e| error(&e.to_string()))?;
        if bytes.len() > shape::SOURCE_LIMIT {
            return Err(error("source exceeds 16384 bytes"));
        }
        if bytes.contains(&0) || bytes.starts_with(b"\x1b") {
            return Err(error("expected textual Lua source"));
        }
        let text = String::from_utf8(bytes).map_err(|_| error("expected UTF-8 Lua source"))?;
        Ok(SourceFile {
            path: path.into(),
            text,
        })
    }
    if !valid_name(name) {
        return Err(BundleError(
            "expected a nonempty ASCII request name of at most 64 bytes".into(),
        ));
    }
    let (main_file, main_id) = open(main, name)?;
    let main = read(main, main_file, name)?;
    shape::validate_entry(&main.text, name.as_bytes())
        .map_err(|e| main.diagnostic(e.phase, e.span, e.message))?;
    let (module_file, module_id) = open(module, name)?;
    if main_id == module_id {
        return Err(BundleError(format!(
            "{}: {name:?} module and entry must be distinct files",
            module.display()
        )));
    }
    let module = read(module, module_file, name)?;
    let plan = shape::seal_bundle(&main.text, name.as_bytes(), &module.text).map_err(|e| {
        let file = match e.origin {
            shape::Origin::Main => &main,
            shape::Origin::Module => &module,
        };
        file.diagnostic(e.phase, e.span, e.message)
    })?;
    Ok(SealedInputs {
        name: name.into(),
        main,
        module,
        plan,
    })
}

#[cfg(not(target_os = "linux"))]
pub(super) fn read_and_seal_bundle(
    _: &Path,
    _: &str,
    _: &Path,
) -> Result<SealedInputs, BundleError> {
    Err(BundleError(
        "fixed-module runner requires Linux file identity checks".into(),
    ))
}

fn envelope(name: &str, main: &str, module: &str) -> String {
    format!(
        "{}\n{}\n{}\n{name}{main}{module}",
        name.len(),
        main.len(),
        module.len()
    )
}

fn unpack(mut raw: &str) -> Option<[&str; 3]> {
    let mut sizes = [0; 3];
    for (out, max) in
        sizes
            .iter_mut()
            .zip([shape::NAME_LIMIT, shape::SOURCE_LIMIT, shape::SOURCE_LIMIT])
    {
        let (size, rest) = raw.split_once('\n')?;
        if size.is_empty()
            || size.len() > 5
            || (size.len() > 1 && size.starts_with('0'))
            || !size.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        *out = size.parse().ok().filter(|n| *n <= max)?;
        raw = rest;
    }
    let (name, rest) = raw.split_at_checked(sizes[0])?;
    let (main, module) = rest.split_at_checked(sizes[1])?;
    (valid_name(name) && module.len() == sizes[2]).then_some([name, main, module])
}

struct BundlePlugin;
static BUNDLE_PLUGIN: BundlePlugin = BundlePlugin;
impl BundlePlugin {
    fn seal(text: &str) -> Result<shape::FixedModulePlan, ParseError> {
        let [name, main, module] =
            unpack(text).ok_or_else(|| ParseError::new("invalid internal bundle envelope"))?;
        shape::seal_bundle(main, name.as_bytes(), module)
            .map_err(|_| ParseError::new("internal bundle seal disagreement"))
    }
}
impl SourcePlugin for BundlePlugin {
    fn descriptor(&self) -> SourceFrontendDescriptor {
        SourceFrontendDescriptor {
            id: crate::LUA_FRONTEND_ID,
            extensions: &["lua"],
            typing_policy: FrontendTypingPolicy::Dynamic,
            supports_ownership_checking: false,
        }
    }
    fn parse_module_imports(
        &self,
        text: &str,
        path: &Path,
        _context: &SourceFrontendContext<'_>,
    ) -> Result<Vec<ModuleImport>, SourcePathError> {
        Self::seal(text).map_err(|e| SourcePathError::InvalidImportSyntax {
            path: path.into(),
            line: 1,
            message: e.message,
        })?;
        Ok(Vec::new())
    }
    fn parse_source(
        &self,
        text: &str,
        context: &SourceFrontendContext<'_>,
    ) -> Result<FrontendIr, ParseError> {
        let ir = emit::emit_bundle(&Self::seal(text)?)
            .map(|(ir, _)| ir)
            .map_err(|e| ParseError::new(e.to_string()))?;
        crate::attach_lua_host_catalog_metadata(ir, context)
    }
}

#[derive(Clone)]
pub(super) struct SealedBundle {
    program: Arc<Program>,
    proof: ActivationProof,
}

pub(super) fn compile_bundle(inputs: SealedInputs) -> Result<SealedBundle, BundleError> {
    let (_, origins) = emit::emit_bundle(&inputs.plan)
        .map_err(|e| BundleError(format!("internal bundle emission: {e}")))?;
    let src = envelope(&inputs.name, &inputs.main.text, &inputs.module.text);
    let compiled = vm::compile_source_at_path_with_flavor_and_options(
        &inputs.main.path,
        &src,
        crate::LUA_FLAVOR,
        CompileSourceFileOptions::new().with_source_plugin(&BUNDLE_PLUGIN),
    )
    .map_err(|e| compile_diagnostic(e, &origins, &inputs))?;
    let program = Arc::new(compiled.program.with_local_count(compiled.locals));
    let proof = certify(&program, &inputs.plan)?;
    Ok(SealedBundle { program, proof })
}

fn compile_diagnostic(
    error: SourcePathError,
    origins: &[shape::At],
    inputs: &SealedInputs,
) -> BundleError {
    let source_error = match &error {
        SourcePathError::Source(error) | SourcePathError::SourceWithMap { error, .. } => {
            Some(error)
        }
        _ => None,
    };
    if let Some(vm::SourceError::Compile(error)) = source_error
        && let Some(at) = error
            .line()
            .and_then(|line| line.checked_sub(1))
            .and_then(|line| origins.get(line))
    {
        let file = match at.origin {
            shape::Origin::Main => &inputs.main,
            shape::Origin::Module => &inputs.module,
        };
        return file.diagnostic("Compile", at.span, "generated bundle is not compilable");
    }
    BundleError(format!("internal bundle compilation: {error}"))
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Site {
    pub begin: usize,
    pub commit: usize,
    pub hit: usize,
}

#[derive(Debug, Clone, Copy)]
struct ActivationProof {
    sites: [Site; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Prepared,
    Fuel,
    Halted,
    Failed,
}
pub(super) struct FixedModuleRun {
    vm: Vm,
    bundle: SealedBundle,
    scope: u64,
    state: State,
}

impl FixedModuleRun {
    pub(super) fn prepare(bundle: SealedBundle) -> Result<Self, VmError> {
        let mut vm = Vm::new_shared_with_jit_config(
            Arc::clone(&bundle.program),
            vm::JitConfig {
                enabled: false,
                ..Default::default()
            },
        );
        host_owner::bind_fixed_module_hosts(&mut vm)?;
        let scope = Self::activate(&mut vm, &bundle)?;
        Ok(Self {
            vm,
            bundle,
            scope,
            state: State::Prepared,
        })
    }
    fn activate(vm: &mut Vm, bundle: &SealedBundle) -> Result<u64, VmError> {
        if !std::ptr::eq(vm.program(), bundle.program.as_ref()) {
            return Err(fault("bundle program mismatch"));
        }
        let scope = vm.execution_scope().resources().arena_id();
        host_owner::install(vm, host_owner::Collection::Enabled)?;
        host_owner::authorize_fixed_module(
            vm,
            &bundle.program,
            scope,
            bundle.proof.sites.map(|s| [s.begin, s.commit, s.hit]),
        )?;
        Ok(scope)
    }
    pub(super) fn run(&mut self) -> Result<VmStatus, VmError> {
        if self.state != State::Prepared {
            return Err(fault("bundle is not prepared"));
        }
        self.advance()
    }
    pub(super) fn resume_fuel(&mut self, more: NonZeroU64) -> Result<VmStatus, VmError> {
        if self.state != State::Fuel {
            return Err(fault("bundle is not suspended for fuel"));
        }
        if let Err(error) = self.vm.recharge_fuel(more.get()) {
            return self.fail(error);
        }
        self.advance()
    }
    fn advance(&mut self) -> Result<VmStatus, VmError> {
        if !std::ptr::eq(self.vm.program(), self.bundle.program.as_ref())
            || self.vm.execution_scope().resources().arena_id() != self.scope
        {
            return self.fail(fault("bundle execution scope changed"));
        }
        match host_owner::Collection::run_vm(&mut self.vm, None) {
            Ok(VmStatus::Yielded) if self.vm.last_yield_reason() == Some(VmYieldReason::Fuel) => {
                self.state = State::Fuel;
                Ok(VmStatus::Yielded)
            }
            Ok(VmStatus::Halted) if host_owner::fixed_module_finished(&mut self.vm) => {
                self.state = State::Halted;
                Ok(VmStatus::Halted)
            }
            Ok(_) => self.fail(fault(
                "unexpected bundle suspension or unfinished cache at halt",
            )),
            Err(error) => self.fail(error),
        }
    }
    fn fail(&mut self, error: VmError) -> Result<VmStatus, VmError> {
        host_owner::abandon_fixed_module(&mut self.vm);
        self.state = State::Failed;
        Err(error)
    }
    pub(super) fn cancel(&mut self) {
        host_owner::abandon_fixed_module(&mut self.vm);
        self.state = State::Failed;
    }
    pub(super) fn close(&mut self) -> Result<(), VmError> {
        self.vm.shutdown();
        let mut context = Context::from_waker(Waker::noop());
        let scope = self.vm.execution_scope();
        match scope.poll_close(&mut context) {
            Poll::Ready(Ok(vm::execution_scope::ScopeCloseOutcome::Success))
                if scope.is_quiescent() =>
            {
                Ok(())
            }
            Poll::Ready(Ok(vm::execution_scope::ScopeCloseOutcome::SuccessWithErrors(error))) => {
                Err(VmError::HostError(format!("{error:?}")))
            }
            Poll::Ready(Err(error)) => Err(VmError::HostError(error.to_string())),
            _ => Err(fault("fixed-module scope did not close synchronously")),
        }
    }
}

pub(crate) fn run_files(
    main: &Path,
    name: &str,
    module: &Path,
    fuel: Option<NonZeroU64>,
) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
    let bundle = compile_bundle(read_and_seal_bundle(main, name, module)?)?;
    let mut run = FixedModuleRun::prepare(bundle)?;
    let result = (|| {
        if let Some(fuel) = fuel {
            run.vm.set_fuel_check_interval(1)?;
            run.vm.set_fuel(fuel.get());
        }
        let mut status = run.run()?;
        while status == VmStatus::Yielded {
            status = run.resume_fuel(fuel.ok_or_else(|| fault("missing bundle fuel policy"))?)?;
        }
        let [value @ Value::Float(_)] = run.vm.stack() else {
            return Err(fault("non-scalar bundle halt stack"));
        };
        Ok(vec![value.clone()])
    })();
    if result.is_err() {
        run.cancel();
    }
    let close = run.close();
    Ok(result.and_then(|stack| close.map(|()| stack))?)
}

/// Read the actual executable bytes; only straight-line operations and the
/// two complete diamonds are accepted. Null clears have no external effects
/// but may not clobber a local still needed on that control-flow edge.
fn certify(
    program: &Program,
    plan: &shape::FixedModulePlan,
) -> Result<ActivationProof, BundleError> {
    use vm::{BuiltinFunction as B, OpCode as O};
    fn check(program: &Program, plan: &shape::FixedModulePlan) -> Option<ActivationProof> {
        let [prototype] = program.callable_prototypes.as_slice() else {
            return None;
        };
        let [child] = program.script_functions.as_slice() else {
            return None;
        };
        let [root_binding] = program.root_callable_bindings.as_slice() else {
            return None;
        };
        let array = vm::TypeSchema::Array(Box::new(vm::TypeSchema::Unknown));
        if prototype.target != vm::CallableTarget::ScriptFunction(0)
            || prototype.arity != 0
            || !prototype.parameter_slots.is_empty()
            || !prototype.capture_source_slots.is_empty()
            || !prototype.capture_slots.is_empty()
            || !prototype.capture_modes.is_empty()
            || prototype.self_slot != Some(root_binding.local_slot)
            || prototype.kind != vm::CallableKind::FunctionItem
            || root_binding.prototype_id != 0
            || !matches!(&prototype.schema, Some(vm::TypeSchema::Callable { params, result }) if params.is_empty() && **result == array)
            || !program.exported_callables.is_empty()
            || program.local_count > 32
            || prototype.frame_local_count > 32
            || child.end_ip as usize != program.code.len()
            || program.code.len() > 4096
        {
            return None;
        }
        let catalog = imports().ok()?;
        let schemas = program.host_import_schemas();
        if schemas.len() != program.imports.len() || program.imports.len() > catalog.len() {
            return None;
        }
        let mut unique = std::collections::HashSet::new();
        for (import, schema) in program.imports.iter().zip(schemas) {
            let (_, exact) = catalog.iter().find(|(name, _)| *name == import.name)?;
            if schema.as_ref() != Some(exact)
                || import.arity as usize != exact.arity()
                || !unique.insert(&import.name)
            {
                return None;
            }
        }
        let mut c = Cursor {
            program,
            ip: 0,
            locals: program.local_count,
        };
        c.local(O::Ldloc, root_binding.local_slot as u8)?;
        let lexical = c.slot(O::Stloc)?;
        if lexical == root_binding.local_slot as u8 {
            return None;
        }
        let mut sites = Vec::new();
        let mut slots = std::collections::HashMap::new();
        let mut reserved = vec![lexical, root_binding.local_slot as u8];
        let protected = |slots: &std::collections::HashMap<usize, u8>, extra: &[u8]| {
            let mut keep: Vec<_> = slots.values().copied().collect();
            keep.extend(extra);
            keep
        };
        for (index, (_, action)) in plan.entry().iter().enumerate() {
            let live_slots: std::collections::HashMap<_, _> = slots
                .iter()
                .filter(|(binding, _)| {
                    plan.entry()[index..]
                        .iter()
                        .any(|(_, action)| match action {
                            shape::Action::Write { binding: used, .. }
                            | shape::Action::Return(shape::Scalar::Read {
                                binding: used, ..
                            }) => used == *binding,
                            shape::Action::Collect(roots) => roots.contains(binding),
                            _ => false,
                        })
                })
                .map(|(b, s)| (*b, *s))
                .collect();
            let live = protected(
                &live_slots,
                if sites.len() < 2 { &reserved[..2] } else { &[] },
            );
            match action {
                shape::Action::Request {
                    binding,
                    site,
                    slot,
                } => {
                    if *site != sites.len() || *slot != 0 {
                        return None;
                    }
                    c.clears(&live)?;
                    c.builtin(B::ArrayNew, 0)?;
                    let joined = c.slot(O::Stloc)?;
                    if reserved.contains(&joined) {
                        return None;
                    }
                    reserved.push(joined);
                    c.constant(&Value::Int(*slot))?;
                    c.host(BEGIN, 1)?;
                    let begin = c.ip;
                    let hot = c.target(O::Brfalse)?;
                    c.clears(&live)?;
                    c.local(O::Ldloc, lexical)?;
                    c.ins(O::CallValue, &[0])?;
                    let staged = c.slot(O::Stloc)?;
                    if reserved.contains(&staged) {
                        return None;
                    }
                    reserved.push(staged);
                    // No host execution (and hence no GC) from Ret to commit.
                    let saved_branch =
                        protected(&live_slots, if *site == 0 { &reserved[..2] } else { &[] });
                    let mut during = saved_branch.clone();
                    during.push(staged);
                    c.clears(&during)?;
                    c.constant(&Value::Int(*slot))?;
                    c.local(O::Ldloc, staged)?;
                    c.host(COMMIT, 2)?;
                    let commit = c.ip;
                    c.local(O::Stloc, joined)?;
                    let mut after = saved_branch.clone();
                    after.push(joined);
                    c.clears(&after)?;
                    let join = c.target(O::Br)?;
                    if hot != c.ip {
                        return None;
                    }
                    c.clears(&saved_branch)?;
                    c.constant(&Value::Int(*slot))?;
                    c.host(HIT, 1)?;
                    let hit = c.ip;
                    c.local(O::Stloc, joined)?;
                    c.clears_to(join, &after)?;
                    if slots.insert(*binding, joined).is_some() {
                        return None;
                    }
                    sites.push(Site { begin, commit, hit });
                }
                shape::Action::Write {
                    binding,
                    key,
                    value,
                } => {
                    c.clears(&live)?;
                    c.local(O::Ldloc, *slots.get(binding)?)?;
                    c.float(*key)?;
                    c.float(*value)?;
                    c.host(EDGE, 3)?;
                    c.discard(&reserved)?;
                }
                shape::Action::Clear(binding) => {
                    let slot = slots.remove(binding)?;
                    let remaining = protected(
                        &live_slots,
                        if sites.len() < 2 { &reserved[..2] } else { &[] },
                    );
                    c.clear_binding(slot, &remaining)?;
                }
                shape::Action::Collect(roots) => {
                    c.clears(&live)?;
                    c.builtin(B::ArrayNew, 0)?;
                    for binding in roots {
                        c.local(O::Ldloc, *slots.get(binding)?)?;
                        c.builtin(B::ArrayPush, 2)?;
                    }
                    c.host(COLLECT, 1)?;
                    c.discard(&reserved)?;
                }
                shape::Action::Return(scalar) => {
                    // Core may clear unused alias locals before evaluating the
                    // scalar expression; preserve its one actual operand.
                    let keep = match scalar {
                        shape::Scalar::Read { binding, .. } => vec![*slots.get(binding)?],
                        _ => vec![],
                    };
                    c.clears(&keep)?;
                    match scalar {
                        shape::Scalar::Read { binding, key } => {
                            c.local(O::Ldloc, *slots.get(binding)?)?;
                            c.float(*key)?;
                            c.host(READ, 2)?;
                        }
                        shape::Scalar::Literal(bits) => c.float(*bits)?,
                    }
                    c.host(SCALAR, 1)?;
                    c.clears(&[])?;
                    c.ins(O::Ret, &[])?;
                }
            }
        }
        if c.ip != child.entry_ip as usize {
            return None;
        }
        c.locals = prototype.frame_local_count;
        let body = plan.child();
        c.builtin(B::ArrayNew, 0)?;
        c.host(ALLOC, 1)?;
        let table = c.slot(O::Stloc)?;
        for (index, (_, value)) in body.fields.iter().enumerate() {
            c.clears(&[table])?;
            c.local(O::Ldloc, table)?;
            c.float(((index + 1) as f64).to_bits())?;
            c.float(*value)?;
            c.host(EDGE, 3)?;
            c.discard(&[table])?;
        }
        c.clears(&[table])?;
        c.builtin(B::ArrayNew, 0)?;
        if body.roots.as_slice() != [body.binding] || body.returned != body.binding {
            return None;
        }
        c.local(O::Ldloc, table)?;
        c.builtin(B::ArrayPush, 2)?;
        c.host(COLLECT, 1)?;
        c.discard(&[table])?;
        c.clears(&[table])?;
        c.local(O::Ldloc, table)?;
        c.clears(&[])?;
        c.ins(O::Ret, &[])?;
        if c.ip != program.code.len() {
            return None;
        }
        Some(ActivationProof {
            sites: sites.try_into().ok()?,
        })
    }
    check(program, plan)
        .ok_or_else(|| BundleError("internal bundle bytecode certification refused".into()))
}

struct Cursor<'a> {
    program: &'a Program,
    ip: usize,
    locals: usize,
}
impl<'a> Cursor<'a> {
    fn take(&mut self, op: vm::OpCode) -> Option<&'a [u8]> {
        if *self.program.code.get(self.ip)? != op as u8 {
            return None;
        }
        let end = self.ip + 1 + op.operand_len();
        let bytes = self.program.code.get(self.ip + 1..end)?;
        self.ip = end;
        Some(bytes)
    }
    fn ins(&mut self, op: vm::OpCode, bytes: &[u8]) -> Option<()> {
        (self.take(op)? == bytes).then_some(())
    }
    fn slot(&mut self, op: vm::OpCode) -> Option<u8> {
        let slot = self.take(op)?[0];
        (usize::from(slot) < self.locals).then_some(slot)
    }
    fn local(&mut self, op: vm::OpCode, slot: u8) -> Option<()> {
        (self.slot(op)? == slot).then_some(())
    }
    fn ldc(&mut self) -> Option<&'a Value> {
        let index = u32::from_le_bytes(self.take(vm::OpCode::Ldc)?.try_into().ok()?) as usize;
        self.program.constants.get(index)
    }
    fn constant(&mut self, value: &Value) -> Option<()> {
        (self.ldc()? == value).then_some(())
    }
    fn float(&mut self, bits: u64) -> Option<()> {
        matches!(self.ldc()?, Value::Float(f) if f.to_bits() == bits).then_some(())
    }
    fn call(&mut self, index: u16, argc: u8) -> Option<()> {
        let [lo, hi] = index.to_le_bytes();
        self.ins(vm::OpCode::Call, &[lo, hi, argc])
    }
    fn builtin(&mut self, func: vm::BuiltinFunction, argc: u8) -> Option<()> {
        self.call(func.call_index(), argc)
    }
    fn host(&mut self, name: &str, argc: u8) -> Option<()> {
        let i = self
            .program
            .imports
            .iter()
            .position(|entry| entry.name == name && entry.arity == argc)?;
        self.call(i.try_into().ok()?, argc)
    }
    fn discard(&mut self, protected: &[u8]) -> Option<()> {
        let slot = self.slot(vm::OpCode::Stloc)?;
        (!protected.contains(&slot)).then_some(())
    }
    fn target(&mut self, op: vm::OpCode) -> Option<usize> {
        Some(u32::from_le_bytes(self.take(op)?.try_into().ok()?) as usize)
    }
    fn next_clear(&mut self, protected: &[u8]) -> Option<Option<u8>> {
        let start = self.ip;
        if !matches!(self.ldc(), Some(Value::Null)) {
            self.ip = start;
            return Some(None);
        }
        let slot = self.slot(vm::OpCode::Stloc)?;
        (!protected.contains(&slot)).then_some(Some(slot))
    }
    fn clears(&mut self, protected: &[u8]) -> Option<()> {
        while self.next_clear(protected)?.is_some() {}
        Some(())
    }
    fn clears_to(&mut self, end: usize, protected: &[u8]) -> Option<()> {
        while self.ip < end {
            self.next_clear(protected)??;
        }
        (self.ip == end).then_some(())
    }
    fn clear_binding(&mut self, binding: u8, protected: &[u8]) -> Option<()> {
        let mut found = false;
        while let Some(slot) = self.next_clear(protected)? {
            found |= slot == binding;
        }
        found.then_some(())
    }
}

#[cfg(test)]
impl SealedBundle {
    pub(super) fn program(&self) -> &Program {
        &self.program
    }
    pub(super) fn request_sites(&self) -> [Site; 2] {
        self.proof.sites
    }
}

#[cfg(test)]
impl FixedModuleRun {
    pub(super) fn probe_vm(&mut self) -> &mut Vm {
        &mut self.vm
    }
    pub(super) fn probe_restart_after_reset(&mut self) -> Result<(), VmError> {
        self.scope = Self::activate(&mut self.vm, &self.bundle)?;
        self.state = State::Prepared;
        Ok(())
    }
    pub(super) fn probe_fail(&mut self, error: VmError) -> Result<VmStatus, VmError> {
        self.fail(error)
    }
}
