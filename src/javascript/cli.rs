//! Explicit JavaScript ES5 embedding and language-specific CLI helpers.
//!
//! The ordinary product entry is the shared `pd-vm-compat-run` file route and
//! public [`crate::compile_options`]; these helpers stay available for
//! JavaScript-focused embedding and corpus callers and install the same exact
//! catalog and per-VM runtime services. They do not select a second product
//! mode.
use std::sync::{Arc, Mutex};

use vm::{HostFunctionRegistry, cli::CliHostServices};

/// The existing descriptors are the complete host boundary; JS adds no host
/// handler. A JavaScript-only plugin list is used here because the caller has
/// already selected the JavaScript flavor explicitly.
pub fn javascript_es5_cli_compile_options() -> vm::CompileSourceFileOptions {
    super::javascript_es5_compile_options()
        .with_host_api_catalog(crate::runtime::cli::reference_array_cli_effective_catalog())
}

fn registry(catalog: &vm::HostApiCatalog) -> vm::VmResult<HostFunctionRegistry> {
    let mut registry = HostFunctionRegistry::new();
    crate::runtime::array::typescript_array_host_module()
        .install_from_catalog(&mut registry, catalog)?;
    crate::runtime::array::typescript_owned_array_host_module()
        .install_from_catalog(&mut registry, catalog)?;
    crate::runtime::array::typescript_array_snapshot_host_module()
        .install_from_catalog(&mut registry, catalog)?;
    crate::runtime::scalar_math::typescript_scalar_math_host_module()
        .install_from_catalog(&mut registry, catalog)?;
    crate::runtime::scalar_error::typescript_error_host_module()
        .install_from_catalog(&mut registry, catalog)?;
    for builtin in [
        "math::floor",
        "math::sqrt",
        "math::round",
        "math::powf",
        "math::is_nan",
        "math::is_finite",
    ] {
        registry.allow_builtin(builtin)?;
    }
    Ok(registry)
}

fn initialize(machine: &mut vm::Vm) -> vm::VmResult<()> {
    // Only the opted-in JS service changes trace policy. Explicit backend flags
    // remain Core-owned; disabling trace compilation does not select AOT.
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    crate::runtime::array::initialize_typescript_owned_arrays(
        machine,
        crate::runtime::array::OwnedArrayLimits::default(),
    )?;
    // Same sink Core's CLI installs. In-process compilation does not pass
    // through that path, so the demand-gated `println` wrap would otherwise
    // discard its line.
    machine.set_runtime_print_sink(|rendered| {
        print!("{rendered}");
    });
    Ok(())
}

/// Fresh exact registry per VM; Core retains source facts via `into_vm` before
/// binding and this initialization, including the ordinary VMBC emit route.
pub fn javascript_es5_cli_host_services() -> CliHostServices<'static> {
    let catalog = crate::runtime::cli::reference_array_cli_effective_catalog();
    let registry_catalog = Arc::clone(&catalog);
    CliHostServices::new(catalog, move || registry(&registry_catalog))
        .with_capture_certification()
        .with_vm_init(initialize)
}

/// Compile options for a source that may mention `Date.now`.
///
/// The catalog is the shared reference-array catalog plus
/// `compat_date::now_ms`. Sources that never mention `Date.now` must keep
/// using [`javascript_es5_cli_compile_options`]: this catalog is a different
/// fingerprint and is only for the demand-gated clock.
pub fn javascript_es5_date_now_compile_options() -> vm::CompileSourceFileOptions {
    let catalog = super::date_clock::extend_catalog(
        &crate::runtime::cli::reference_array_cli_effective_catalog(),
    );
    super::javascript_es5_compile_options().with_host_api_catalog(catalog)
}

/// Compile options for a source that may mention `performance`.
///
/// The catalog is the shared reference-array catalog plus
/// `compat_performance::now_ms`. Sources that never mention `performance`
/// must keep using [`javascript_es5_cli_compile_options`]: this catalog is a
/// different fingerprint and is only for the demand-gated clock.
pub fn javascript_es5_performance_now_compile_options() -> vm::CompileSourceFileOptions {
    let catalog = super::performance_clock::extend_catalog(
        &crate::runtime::cli::reference_array_cli_effective_catalog(),
    );
    super::javascript_es5_compile_options().with_host_api_catalog(catalog)
}

fn date_now_registry(catalog: &vm::HostApiCatalog) -> vm::VmResult<HostFunctionRegistry> {
    let mut registry = registry(catalog)?;
    super::date_clock::date_now_host_module().install_from_catalog(&mut registry, catalog)?;
    Ok(registry)
}

/// Same services as the ES5 CLI, plus the clock host. Pair with
/// [`javascript_es5_date_now_compile_options`].
pub fn javascript_es5_date_now_cli_host_services() -> CliHostServices<'static> {
    let catalog = super::date_clock::extend_catalog(
        &crate::runtime::cli::reference_array_cli_effective_catalog(),
    );
    let registry_catalog = Arc::clone(&catalog);
    CliHostServices::new(catalog, move || date_now_registry(&registry_catalog))
        .with_capture_certification()
        .with_vm_init(initialize)
}

fn performance_now_registry(catalog: &vm::HostApiCatalog) -> vm::VmResult<HostFunctionRegistry> {
    let mut registry = registry(catalog)?;
    super::performance_clock::performance_now_host_module()
        .install_from_catalog(&mut registry, catalog)?;
    Ok(registry)
}

/// Same services as the ES5 CLI, plus the monotonic clock host. Pair with
/// [`javascript_es5_performance_now_compile_options`].
pub fn javascript_es5_performance_now_cli_host_services() -> CliHostServices<'static> {
    let catalog = super::performance_clock::extend_catalog(
        &crate::runtime::cli::reference_array_cli_effective_catalog(),
    );
    let registry_catalog = Arc::clone(&catalog);
    CliHostServices::new(catalog, move || performance_now_registry(&registry_catalog))
        .with_capture_certification()
        .with_vm_init(initialize)
}

fn default_source_catalog() -> Arc<vm::HostApiCatalog> {
    let base = crate::runtime::cli::reference_array_cli_effective_catalog();
    let with_date = super::date_clock::extend_catalog(&base);
    super::performance_clock::extend_catalog(&with_date)
}

fn default_source_registry(catalog: &vm::HostApiCatalog) -> vm::VmResult<HostFunctionRegistry> {
    let mut registry = registry(catalog)?;
    super::date_clock::date_now_host_module().install_from_catalog(&mut registry, catalog)?;
    super::performance_clock::performance_now_host_module()
        .install_from_catalog(&mut registry, catalog)?;
    Ok(registry)
}

/// Compile an in-memory Script, retain opaque source authority, and install the
/// full ES5 demand-gated host services (including the optional clock hosts).
/// Sources that never mention `Date.now` or `performance` still install no
/// clock host imports in IR. Compilation errors retain their concrete
/// `SourcePathError` type in the boxed embedding boundary.
pub fn compile_javascript_es5_source(source: &str) -> Result<vm::Vm, Box<dyn std::error::Error>> {
    let catalog = default_source_catalog();
    let options =
        super::javascript_es5_compile_options().with_host_api_catalog(Arc::clone(&catalog));
    let issued = vm::compile_source_with_flavor_and_options_with_capture_certification(
        source,
        super::javascript_es5_flavor(),
        options,
    )?;
    let mut machine = issued.into_vm()?;
    default_source_registry(&catalog)?.bind_vm_cached(&mut machine)?;
    initialize(&mut machine)?;
    Ok(machine)
}

/// In-memory Script compiled against the `compat_eval` catalog and registry.
///
/// The parent program declares the eval host surface (including the fragment
/// helper imports), so the VM registry must expose it before the first run.
pub fn compile_javascript_es5_eval_source(source: &str) -> Result<vm::Vm, Box<dyn std::error::Error>> {
    let catalog = crate::runtime::eval::extend_catalog(&default_source_catalog());
    let options =
        super::javascript_es5_compile_options().with_host_api_catalog(Arc::clone(&catalog));
    let issued = vm::compile_source_with_flavor_and_options_with_capture_certification(
        source,
        super::javascript_es5_flavor(),
        options,
    )?;
    let mut machine = issued.into_vm()?;
    let mut registry = default_source_registry(&catalog)?;
    crate::runtime::eval::eval_host_module().install_from_catalog(&mut registry, &catalog)?;
    registry.bind_vm_cached(&mut machine)?;
    initialize(&mut machine)?;
    install_es5_fragment_budget(&mut machine);
    Ok(machine)
}

/// In-memory Script compiled against the `Date.now` catalog and registry.
pub fn compile_javascript_es5_date_now_source(
    source: &str,
) -> Result<vm::Vm, Box<dyn std::error::Error>> {
    let issued = vm::compile_source_with_flavor_and_options_with_capture_certification(
        source,
        super::javascript_es5_flavor(),
        javascript_es5_date_now_compile_options(),
    )?;
    let mut machine = issued.into_vm()?;
    let catalog = super::date_clock::extend_catalog(
        &crate::runtime::cli::reference_array_cli_effective_catalog(),
    );
    date_now_registry(&catalog)?.bind_vm_cached(&mut machine)?;
    initialize(&mut machine)?;
    Ok(machine)
}

/// In-memory Script compiled against the `performance.now` catalog and registry.
pub fn compile_javascript_es5_performance_now_source(
    source: &str,
) -> Result<vm::Vm, Box<dyn std::error::Error>> {
    let issued = vm::compile_source_with_flavor_and_options_with_capture_certification(
        source,
        super::javascript_es5_flavor(),
        javascript_es5_performance_now_compile_options(),
    )?;
    let mut machine = issued.into_vm()?;
    let catalog = super::performance_clock::extend_catalog(
        &crate::runtime::cli::reference_array_cli_effective_catalog(),
    );
    performance_now_registry(&catalog)?.bind_vm_cached(&mut machine)?;
    initialize(&mut machine)?;
    Ok(machine)
}

/// Certified file compilation. Source facts attach in `into_vm` before the
/// exact registry bind and owned-array initialization. This is not an
/// in-memory source or artifact loader.
pub(crate) fn compile_javascript_es5_file(
    path: &std::path::Path,
) -> Result<vm::Vm, CertifiedFileError> {
    let issued = vm::compile_source_file_with_capture_certification_and_options(
        path,
        javascript_es5_cli_compile_options(),
    )
    .map_err(|error| CertifiedFileError::Source(Box::new(error)))?;
    let mut machine = issued
        .into_vm()
        .map_err(|error| CertifiedFileError::Vm(Box::new(error)))?;
    assemble(&mut machine).map_err(|error| CertifiedFileError::Vm(Box::new(error)))?;
    Ok(machine)
}

#[derive(Debug)]
pub(crate) enum CertifiedFileError {
    Source(Box<vm::SourcePathError>),
    Vm(Box<vm::VmError>),
}

fn assemble(machine: &mut vm::Vm) -> vm::VmResult<()> {
    let catalog = crate::runtime::cli::reference_array_cli_effective_catalog();
    registry(&catalog)?.bind_vm_cached(machine)?;
    initialize(machine)
}

// ---- ES5 timers -----------------------------------------------------------
//
// The timer imports are a different catalog fingerprint, so they are not part
// of [`default_source_catalog`]. The helpers below are the in-process mirror
// of the file route: they compile against the clock catalog plus
// `compat_timer`, bind the matching registry, install the Compat backend
// handle, run to Halt, and drain the same backend **on the same halted VM**.
// A callback is an adapter closure that captured this VM's realm carrier, and
// the carrier is a VM-owned host resource, so the drain cannot use Core's
// isolated callback VM: it drives the stored adapter through `Vm::start_callable`
// on the source VM (see `runtime::timer`). Each registration also pins the
// captured callback record in the realm's permanent frame, so the guest
// references stay generation-valid across collections and across Halt.
//
// `run_javascript_es5_timer_file` is the process entrypoint's timer route. It
// owns the compile/run/drain sequence because `vm::cli::run_with_args` drops
// the halted VM before any post-run statement could reach it.

/// Fuel for one in-process timer run, matching the print gate's budget.
pub const TIMER_RUN_FUEL: u64 = 100_000_000;

fn timer_source_catalog() -> Arc<vm::HostApiCatalog> {
    crate::runtime::timer::extend_catalog(&default_source_catalog())
}

/// Fragment-budget policy for the ES5 eval/`load` route.
///
/// Every fragment this route appends carries the ES5 realm helper prelude the
/// frontend emits, so a fragment is generated code on the order of hundreds of
/// kilobytes, not a hand-written script. Core's default
/// `max_appended_code_bytes` is 1 MiB and counts the new fragment *plus every
/// already-appended entry*: the measured second nested `load` append requested
/// 1,330,926 bytes against the default 1,048,576 limit and was refused before
/// the nesting bound could be reached. The route allows Core's default
/// fragment call depth (8), so the budget is sized for that chain (8 generated
/// fragments) with margin; depth itself stays Core's typed bound, never the
/// budget.
fn install_es5_fragment_budget(machine: &mut vm::Vm) {
    machine.set_fragment_budget(vm::FragmentBudget {
        max_entries: 256,
        max_appended_code_bytes: 16 * 1024 * 1024,
        max_appended_prototypes: 16 * 1024,
        max_appended_constants: 1024 * 1024,
    });
}

/// The eval file route's catalog: the default source catalog plus the same-VM
/// fragment `eval` host surface.
fn eval_source_catalog() -> Arc<vm::HostApiCatalog> {
    crate::runtime::eval::extend_catalog(&default_source_catalog())
}

fn eval_source_registry(catalog: &vm::HostApiCatalog) -> vm::VmResult<HostFunctionRegistry> {
    let mut registry = default_source_registry(catalog)?;
    crate::runtime::eval::eval_host_module().install_from_catalog(&mut registry, catalog)?;
    Ok(registry)
}

/// Compile and run one ES5 source file that may call indirect `eval`.
///
/// This is the file-route mirror of
/// [`compile_javascript_es5_eval_source`]: the same eval-extended catalog,
/// the same registry including the `compat_eval` module, the same per-VM
/// initialization, and Core's halt lines. A source that never mentions
/// `eval` keeps byte-identical IR under this catalog (the eval module adds
/// catalog entries only), so the route can be selected by a source scan
/// without changing what a quiet source compiles to.
pub fn run_javascript_es5_eval_file(
    path: &std::path::Path,
    fuel: Option<u64>,
) -> Result<(), Box<dyn std::error::Error>> {
    let catalog = eval_source_catalog();
    let options =
        super::javascript_es5_compile_options().with_host_api_catalog(Arc::clone(&catalog));
    let issued = vm::compile_source_file_with_capture_certification_and_options(path, options)?;
    let mut machine = issued.into_vm()?;
    eval_source_registry(&catalog)?.bind_vm_cached(&mut machine)?;
    initialize(&mut machine)?;
    install_es5_fragment_budget(&mut machine);
    if let Some(fuel) = fuel {
        machine.set_fuel(fuel);
    }
    run_es5_source_to_halt(&mut machine, fuel)
}

fn timer_source_registry(catalog: &vm::HostApiCatalog) -> vm::VmResult<HostFunctionRegistry> {
    let mut registry = default_source_registry(catalog)?;
    crate::runtime::timer::timer_host_module().install_from_catalog(&mut registry, catalog)?;
    Ok(registry)
}

/// Compile an in-memory Script against the ES5 timer catalog and install the
/// per-VM timer backend for `backend`.
///
/// The caller owns the returned VM and must run it to [`vm::VmStatus::Halted`]
/// before calling [`crate::runtime::timer::Es5TimerBackend::drain`] **with that
/// same VM**; the convenience [`run_javascript_es5_with_timers`] does both.
pub fn compile_javascript_es5_timer_source(
    source: &str,
    backend: &Arc<crate::runtime::timer::Es5TimerBackend>,
) -> Result<vm::Vm, Box<dyn std::error::Error>> {
    let catalog = timer_source_catalog();
    let options =
        super::javascript_es5_compile_options().with_host_api_catalog(Arc::clone(&catalog));
    let issued = vm::compile_source_with_flavor_and_options_with_capture_certification(
        source,
        super::javascript_es5_flavor(),
        options,
    )?;
    let mut machine = issued.into_vm()?;
    timer_source_registry(&catalog)?.bind_vm_cached(&mut machine)?;
    initialize(&mut machine)?;
    crate::runtime::timer::install_es5_timer_backend(&mut machine, Arc::clone(backend));
    Ok(machine)
}

/// One in-process timer run: the halted VM, the backend that drained, and
/// every line the script and its callbacks printed.
pub struct TimerRun {
    machine: vm::Vm,
    backend: Arc<crate::runtime::timer::Es5TimerBackend>,
    output: String,
}

impl TimerRun {
    /// The halted source VM. `machine().stack()` retains the script result;
    /// drained callbacks ran on this same VM (never on an isolated callback
    /// VM) and left the stack untouched.
    pub fn machine(&self) -> &vm::Vm {
        &self.machine
    }

    pub fn backend(&self) -> &Arc<crate::runtime::timer::Es5TimerBackend> {
        &self.backend
    }

    /// Captured `print` / `console.log` output of the script and of every
    /// callback the drain ran, in emission order.
    pub fn output(&self) -> &str {
        &self.output
    }
}

/// Compile, run to Halt, and drain one ES5 timer Script in-process.
///
/// This is the in-process end-to-end mirror of the CLI file route: the same
/// catalog, registry, per-VM backend installation, and the same post-Halt
/// [`crate::runtime::timer::Es5TimerBackend::drain`] on the halted source VM.
/// Callback output is captured through the VM print sink rather than written
/// to stdout.
pub fn run_javascript_es5_with_timers(
    source: &str,
) -> Result<TimerRun, Box<dyn std::error::Error>> {
    let backend = Arc::new(crate::runtime::timer::Es5TimerBackend::new());
    let mut machine = compile_javascript_es5_timer_source(source, &backend)?;
    let captured = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&captured);
    machine.set_runtime_print_sink(move |rendered| {
        sink.lock().expect("timer print sink").push_str(&rendered);
    });
    machine.set_fuel(TIMER_RUN_FUEL);
    let status = machine.run()?;
    if status != vm::VmStatus::Halted {
        return Err(format!("timer script did not halt: {status:?}").into());
    }
    backend.drain(&mut machine);
    let output = captured.lock().expect("timer print sink").clone();
    Ok(TimerRun {
        machine,
        backend,
        output,
    })
}

/// Run one ES5 timer source file to Halt and drain its timers, printing the
/// same halt lines Core's CLI loop prints.
///
/// This is the timer file route. It cannot delegate to
/// `vm::cli::run_with_args`: that entry point builds and drops the VM inside,
/// so the halted source VM — the only VM that can execute a transferred
/// adapter whose captured realm carrier lives in its resource table — would be
/// gone before the drain. Compat owns the process entrypoint (design §3.3), so
/// the timer route performs the same phases itself: certified file compile
/// against the timer catalog, registry bind, per-VM initialization, one run
/// loop (fuel recharge / epoch / waiting, as Core's loop does), and the drain.
///
/// The route is deliberately narrow: its only CLI arguments are the source path
/// and `--fuel N` (the binary decides both, because
/// `CliRuntime::compile_options` is a bare `fn()` and Core's `CliConfig` is
/// private). The binary refuses any other token for a timer source instead of
/// silently dropping a flag, so a run that asked for something this route does
/// not apply is never pretended to have happened.
pub fn run_javascript_es5_timer_file(
    path: &std::path::Path,
    fuel: Option<u64>,
) -> Result<(), Box<dyn std::error::Error>> {
    let catalog = timer_source_catalog();
    let options =
        super::javascript_es5_compile_options().with_host_api_catalog(Arc::clone(&catalog));
    let issued = vm::compile_source_file_with_capture_certification_and_options(path, options)?;
    let mut machine = issued.into_vm()?;
    timer_source_registry(&catalog)?.bind_vm_cached(&mut machine)?;
    initialize(&mut machine)?;
    let backend = Arc::new(crate::runtime::timer::Es5TimerBackend::new());
    crate::runtime::timer::install_es5_timer_backend(&mut machine, Arc::clone(&backend));
    if let Some(fuel) = fuel {
        machine.set_fuel(fuel);
    }
    run_es5_source_to_halt(&mut machine, fuel)?;
    backend.drain(&mut machine);
    Ok(())
}

/// A process-fatal `load` refusal.
///
/// The host marks it with [`crate::runtime::eval::LOAD_FATAL_MARK`] so the run
/// loop can print the exact pin-shaped text — `<path>: <message>` — and exit
/// 1 without Core's `runtime error: ` / `host error: ` prefixes, the
/// `at ip …` tail, or the source-caret block. Nothing else mints the mark.
#[derive(Debug)]
struct LoadFatal(String);

impl std::fmt::Display for LoadFatal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for LoadFatal {}

/// The run loop shared by the ES5 file routes, mirroring Core's CLI
/// `run_vm_loop` for the three status kinds that loop handles.
fn run_es5_source_to_halt(
    machine: &mut vm::Vm,
    fuel_recharge: Option<u64>,
) -> Result<(), Box<dyn std::error::Error>> {
    loop {
        let status = match machine.run() {
            Ok(status) => status,
            Err(vm::VmError::HostError(message)) => {
                let mark = crate::runtime::eval::LOAD_FATAL_MARK;
                match message.strip_prefix(mark) {
                    Some(payload) => return Err(Box::new(LoadFatal(payload.to_owned()))),
                    None => {
                        return Err(vm::render_vm_error(
                            machine,
                            &vm::VmError::HostError(message),
                        )
                        .into());
                    }
                }
            }
            Err(error) => return Err(vm::render_vm_error(machine, &error).into()),
        };
        match status {
            vm::VmStatus::Halted => {
                println!("vm halted");
                println!("stack: {:?}", machine.stack());
                return Ok(());
            }
            vm::VmStatus::Yielded => match machine.last_yield_reason() {
                Some(vm::VmYieldReason::Fuel)
                    if fuel_recharge.is_some() && machine.get_fuel() == Some(0) =>
                {
                    let recharge = fuel_recharge.unwrap_or(0);
                    if recharge > 0 {
                        if let Err(error) = machine.recharge_fuel(recharge) {
                            return Err(vm::render_vm_error(machine, &error).into());
                        }
                        println!("vm yielded, recharged {recharge} fuel, resuming...");
                    } else {
                        println!("vm yielded, resuming...");
                    }
                }
                Some(vm::VmYieldReason::Epoch) => {
                    let deadline = machine
                        .epoch_deadline()
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "disabled".to_string());
                    println!(
                        "vm yielded at epoch deadline (current={}, deadline={deadline})",
                        machine.current_epoch()
                    );
                    return Ok(());
                }
                _ => println!("vm yielded, resuming..."),
            },
            vm::VmStatus::Waiting(_op_id) => {
                if let Err(error) = machine.wait_for_host_op_blocking() {
                    return Err(vm::render_vm_error(machine, &error).into());
                }
            }
        }
    }
}
