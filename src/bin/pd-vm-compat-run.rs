use pd_vm_compat_frontends::{LuaCollection, register_lua_hosts};
use std::{io, path::PathBuf};
use vm::{
    CallOutcome, CallReturn, Debugger, HostFunctionRegistry, JitConfig, Value, Vm, VmError,
    VmStatus, VmYieldReason,
};

const NAME: &str = "pd-vm-compat-run";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--strict-module") {
        return run_strict_module(&args);
    }
    if let Some(config) = Execution::parse(&args)? {
        config.run()
    } else {
        // Core still handles modes that never execute a guest instruction.
        vm::cli::main_with_services(
            vm::cli::CliRuntime {
                binary_name: NAME,
                default_source: "",
                compile_options: strict_compile_options,
            },
            vm::cli::CliHostServices::default(),
        )
    }
}

fn run_strict_module(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    use std::path::Path;
    let usage = || io::Error::other("expected --strict-module NAME MODULE.lua MAIN.lua [--fuel N]");
    let [flag, name, module, main, rest @ ..] = args else {
        return Err(usage().into());
    };
    if flag != "--strict-module" || [name, module, main].iter().any(|arg| arg.starts_with('-')) {
        return Err(usage().into());
    }
    let fuel = match rest {
        [] => None,
        [flag, count] if flag == "--fuel" => Some(number::<std::num::NonZeroU64>(flag, count)?),
        _ => return Err(usage().into()),
    };
    let stack = pd_vm_compat_frontends::run_strict_module_files(
        Path::new(main),
        name,
        Path::new(module),
        fuel,
    )?;
    println!("vm halted\nstack: {stack:?}");
    Ok(())
}

fn strict_compile_options() -> vm::CompileSourceFileOptions {
    match pd_vm_compat_frontends::strict_lua_compile_options() {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{NAME}: failed to initialize the strict Lua catalog: {error}");
            std::process::exit(1);
        }
    }
}

// The pinned Core CLI has no execution callback. Keep only the execution
// options here; non-execution modes still use Core's parser and handlers.
#[derive(Default)]
struct Execution<'a> {
    source: Option<&'a str>,
    record: Option<&'a str>,
    debug: bool,
    tcp: Option<&'a str>,
    no_stop_on_entry: bool,
    aot: bool,
    aot_dump: bool,
    aot_save: Option<&'a str>,
    jit_dump: bool,
    jit_dump_no_code: bool,
    jit_hot_loop: Option<u32>,
    max_call_depth: Option<usize>,
    fuel: Option<u64>,
    epoch_deadline: Option<u64>,
    epoch_interval: Option<u32>,
}

fn number<T: std::str::FromStr>(flag: &str, raw: &str) -> Result<T, io::Error> {
    raw.parse()
        .map_err(|_| io::Error::other(format!("invalid {flag} value '{raw}'")))
}

impl<'a> Execution<'a> {
    fn parse(args: &'a [String]) -> Result<Option<Self>, io::Error> {
        let mut cfg = Self::default();
        let mut args = args.iter().map(String::as_str).peekable();
        if args.clone().any(|arg| matches!(arg, "-V" | "--version")) {
            return Ok(None);
        }
        match args.peek().copied() {
            None | Some("repl") => {
                return Err(io::Error::other(
                    "file runner mode requires a source path; REPL mode is not available",
                ));
            }
            Some("fmt") => return Ok(None),
            Some("debug") => {
                cfg.debug = true;
                args.next();
            }
            _ => {}
        }
        while let Some(flag) = args.next() {
            let mut next = || {
                args.next()
                    .ok_or_else(|| io::Error::other(format!("missing value for {flag}")))
            };
            match flag {
                "-h" | "--help" | "--emit-vmbc" | "--disasm-vmbc" | "--view-record" => {
                    return Ok(None);
                }
                "--repl" => {
                    return Err(io::Error::other(
                        "file runner mode requires a source path; REPL mode is not available",
                    ));
                }
                "--debug" => cfg.debug = true,
                "--tcp" => {
                    cfg.debug = true;
                    cfg.tcp = Some(next()?);
                }
                "--stop-on-entry" | "--no-stop-on-entry" => {
                    cfg.debug = true;
                    cfg.no_stop_on_entry = flag == "--no-stop-on-entry";
                }
                "--aot" => cfg.aot = true,
                "--aot-dump" => cfg.aot_dump = true,
                "--aot-save" => cfg.aot_save = Some(next()?),
                "--aot-load" => {
                    next()?;
                    // The pinned Core cannot safely reload persisted native code.
                    return Err(io::Error::other(
                        "--aot-load is not supported by this version of pd-vm-compat-run; run from source with --aot or without AOT",
                    ));
                }
                "--jit-dump" | "--dump-jit" => cfg.jit_dump = true,
                "--jit-dump-no-code" => cfg.jit_dump_no_code = true,
                "--jit-hot-loop" => cfg.jit_hot_loop = Some(number(flag, next()?)?),
                "--max-call-depth" => cfg.max_call_depth = Some(number(flag, next()?)?),
                "--fuel" => cfg.fuel = Some(number(flag, next()?)?),
                "--epoch-deadline" => cfg.epoch_deadline = Some(number(flag, next()?)?),
                "--epoch-check-interval" => cfg.epoch_interval = Some(number(flag, next()?)?),
                "--record" => cfg.record = Some(next()?),
                "--show-source" | "--check" => {
                    // Core validates these even when their required mode is absent.
                    return Ok(None);
                }
                value if let Some(raw) = value.strip_prefix("--max-call-depth=") => {
                    cfg.max_call_depth = Some(number("--max-call-depth", raw)?);
                }
                value if let Some(raw) = value.strip_prefix("--epoch-check-interval=") => {
                    cfg.epoch_interval = Some(number("--epoch-check-interval", raw)?);
                }
                value if value.starts_with('-') => {
                    return Err(io::Error::other(format!("unknown flag '{value}'")));
                }
                path if cfg.source.replace(path).is_some() => {
                    return Err(io::Error::other("multiple source paths provided"));
                }
                _ => {}
            }
        }
        let aot = cfg.aot || cfg.aot_dump || cfg.aot_save.is_some();
        let error = if cfg.max_call_depth == Some(0) {
            "--max-call-depth must be greater than zero"
        } else if cfg.fuel == Some(0) {
            "--fuel must be greater than zero"
        } else if cfg.jit_dump_no_code && !cfg.jit_dump {
            "--jit-dump-no-code requires --jit-dump or --dump-jit"
        } else if cfg.fuel.is_some() && cfg.epoch_deadline.is_some() {
            "--fuel and --epoch-deadline are mutually exclusive"
        } else if cfg.fuel.is_some() && cfg.epoch_interval.is_some() {
            "--fuel cannot be combined with --epoch-check-interval"
        } else if cfg.debug && aot {
            "debug mode cannot be combined with aot runtime flags"
        } else if cfg.epoch_interval.is_some() && cfg.epoch_deadline.is_none() && !cfg.debug {
            "--epoch-check-interval requires --epoch-deadline or --debug"
        } else if cfg.record.is_some()
            && (cfg.debug || aot || cfg.jit_dump || cfg.jit_hot_loop.is_some())
        {
            "record mode cannot be combined with debug/aot/jit/emit/disasm/view-record flags"
        } else if cfg.source.is_none() {
            "file runner mode requires an explicit source path"
        } else {
            return Ok(Some(cfg));
        };
        Err(io::Error::other(error))
    }

    fn run(self) -> Result<(), Box<dyn std::error::Error>> {
        let mut jit = JitConfig::default();
        if let Some(hot) = self.jit_hot_loop {
            jit.hot_loop_threshold = hot;
        }
        let provided = PathBuf::from(self.source.expect("parsed source path"));
        let cwd = std::env::current_dir()?.join(&provided);
        let path = if provided.is_absolute() || cwd.exists() {
            cwd
        } else {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(provided)
        };
        let compiled = vm::compile_source_file_with_options(&path, strict_compile_options())
            .map_err(|err| io::Error::other(vm::render_source_path_error(&path, &err, true)))?;
        let mut guest =
            Vm::new_with_jit_config(compiled.program.with_local_count(compiled.locals), jit);
        guest.set_runtime_print_sink(|rendered| print!("{rendered}"));
        guest.set_jit_native_bridge_stats_enabled(self.jit_dump);
        if let Some(limit) = self.max_call_depth {
            guest
                .set_max_script_call_depth(limit)
                .map_err(|e| render(&guest, &e))?;
        }
        if let Some(interval) = self.epoch_interval {
            guest
                .set_epoch_check_interval(interval)
                .map_err(|e| render(&guest, &e))?;
        }
        if let Some(fuel) = self.fuel {
            guest.set_fuel(fuel);
        }
        if let Some(deadline) = self.epoch_deadline {
            guest
                .set_epoch_deadline(deadline)
                .map_err(|e| render(&guest, &e))?;
        }
        bind_imports(&mut guest)?;
        if self.aot || self.aot_save.is_some() {
            guest.compile_aot().map_err(|e| render(&guest, &e))?;
        }
        if let Some(path) = self.aot_save {
            guest
                .save_aot_artifact_to_file(path)
                .map_err(io::Error::other)?;
        }
        let mut debugger = if self.record.is_some() {
            Some(Debugger::with_recording(guest.program().clone()))
        } else if self.debug {
            let mut debugger = if let Some(addr) = self.tcp {
                println!("[debug] tcp debugger listening on {addr}");
                Debugger::with_tcp(addr)?
            } else {
                Debugger::new()
            };
            if !self.no_stop_on_entry {
                debugger.stop_on_entry();
            }
            Some(debugger)
        } else {
            None
        };
        let is_lua = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lua"));
        run_vm_loop(&mut guest, debugger.as_mut(), self.fuel, is_lua)?;
        if let Some(path) = self.record {
            let recording = debugger
                .as_mut()
                .and_then(Debugger::take_recording)
                .ok_or_else(|| io::Error::other("recording state unavailable"))?;
            recording.save_to_file(path)?;
            println!(
                "recording saved to {path} (frames={})",
                recording.frames.len()
            );
        }
        if self.aot_dump {
            println!("{}", guest.dump_aot_info());
        }
        if self.jit_dump {
            println!(
                "{}",
                guest.dump_jit_info_with_machine_code(!self.jit_dump_no_code)
            );
        }
        Ok(())
    }
}

fn render(guest: &Vm, error: &VmError) -> io::Error {
    if LuaCollection::fault_class(error) == "guest" {
        if let VmError::HostError(message) = error {
            if let Some(text) = message.strip_prefix("lua guest: ") {
                return io::Error::other(format!("lua error: {text}"));
            }
        }
    }
    io::Error::other(vm::render_vm_error(guest, error))
}

fn bind_imports(guest: &mut Vm) -> Result<(), io::Error> {
    let imports = &guest.program().imports;
    if let Some(import) = imports.iter().find(|i| i.name.starts_with("http::")) {
        return Err(io::Error::other(format!(
            "host function '{}' requires pd-edge runtime context",
            import.name
        )));
    }
    if imports.is_empty() {
        return Ok(());
    }
    let mut registry = HostFunctionRegistry::new();
    registry.register_static("add_one", 1, |_, args| {
        let Some(Value::Int(value)) = args.first() else {
            return Err(VmError::TypeMismatch("int"));
        };
        Ok(CallOutcome::Return(CallReturn::one(Value::Int(value + 1))))
    });
    registry.register_static("echo", 1, |_, args| {
        let value = args.first().cloned().ok_or(VmError::StackUnderflow)?;
        Ok(CallOutcome::Return(CallReturn::one(value)))
    });
    register_lua_hosts(&mut registry).map_err(io::Error::other)?;
    let plan = registry
        .prepare_shared_plan_with_schemas(imports, guest.program().host_import_schemas())
        .map_err(|e| render(guest, &e))?;
    registry
        .bind_vm_with_plan(guest, &plan)
        .map_err(|e| render(guest, &e))
}

fn run_vm_loop(
    guest: &mut Vm,
    mut debugger: Option<&mut Debugger>,
    fuel: Option<u64>,
    is_lua: bool,
) -> Result<(), io::Error> {
    loop {
        match LuaCollection::run_vm(guest, debugger.as_deref_mut())
            .map_err(|e| render(guest, &e))?
        {
            VmStatus::Halted => {
                if is_lua {
                    let values = LuaCollection::product_values(guest)
                        .map_err(|error| render(guest, &error))?;
                    println!("vm halted\nstack: {values:?}");
                } else {
                    println!("vm halted\nstack: {:?}", guest.stack());
                }
                return Ok(());
            }
            VmStatus::Yielded => match guest.last_yield_reason() {
                Some(VmYieldReason::Fuel)
                    if guest.get_fuel() == Some(0) && fuel.is_some_and(|amount| amount > 0) =>
                {
                    let amount = fuel.unwrap();
                    guest.recharge_fuel(amount).map_err(|e| render(guest, &e))?;
                    println!("vm yielded, recharged {amount} fuel, resuming...");
                }
                Some(VmYieldReason::Epoch) => {
                    let deadline = guest
                        .epoch_deadline()
                        .map_or_else(|| "disabled".to_string(), |value| value.to_string());
                    println!(
                        "vm yielded at epoch deadline (current={}, deadline={deadline})",
                        guest.current_epoch()
                    );
                    return Ok(());
                }
                _ => println!("vm yielded, resuming..."),
            },
            VmStatus::Waiting(_) => guest
                .wait_for_host_op_blocking()
                .map_err(|e| render(guest, &e))?,
        }
    }
}
