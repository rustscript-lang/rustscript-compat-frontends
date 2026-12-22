/// Leading Compat-only selector for the accepted explicit
/// reference-array/generator mode. It must come first: only this exact first
/// token is stripped, and every remaining argument reaches Core's existing
/// CLI parser unchanged. A selector-looking token anywhere else stays
/// Core-owned (file argument or Core's own `unknown flag` refusal).
const TYPESCRIPT_REFERENCE_ARRAYS: &str = "--typescript-reference-arrays";

/// Global names that select the demand-gated ES5 timer catalog. The scan is
/// intentionally a plain substring heuristic over the file about to be
/// handed to Core: it can widen the catalog for a source that only mentions
/// the name in a string literal, which is harmless (unused catalog imports
/// cost nothing in IR), and it must never miss a real timer call.
const TIMER_NAMES: [&str; 2] = ["setTimeout", "clearTimeout"];

/// Core CLI flags that consume the following argument as their value. This
/// mirrors the value-taking arms of `vm::cli::parse_cli_args`; a new flag
/// added there without a matching entry here can only make the pre-scan
/// treat a value as a source path (a harmless over-scan, never an
/// under-scan of a real source path).
const VALUE_FLAGS: [&str; 11] = [
    "--tcp",
    "--aot-save",
    "--aot-load",
    "--jit-hot-loop",
    "--fuel",
    "--max-call-depth",
    "--epoch-deadline",
    "--emit-vmbc",
    "--epoch-check-interval",
    "--disasm-vmbc",
    "--record",
];

/// One `--view-record` value is also consumed by Core's parser.
const VIEW_RECORD: &str = "--view-record";

/// Returns the positional source path Core will use, if any.
///
/// This is a narrow reimplementation of Core's argument grammar, not a
/// replacement: it only needs to find the one positional argument so the
/// pre-scan reads the file that will actually be compiled. `debug`,
/// `repl` and `fmt` leading subcommands are skipped, every known
/// value-taking flag consumes its value, `--flag=value` and other flag
/// tokens are skipped, and the first remaining token is the source.
fn source_argument(args: &[String]) -> Option<&str> {
    let mut index = 0usize;
    if matches!(
        args.first().map(String::as_str),
        Some("debug" | "repl" | "fmt")
    ) {
        index = 1;
    }
    while index < args.len() {
        let argument = args[index].as_str();
        if argument == VIEW_RECORD || VALUE_FLAGS.contains(&argument) {
            index = index.saturating_add(2);
            continue;
        }
        if argument.starts_with('-') {
            index += 1;
            continue;
        }
        return Some(argument);
    }
    None
}

/// Whether the source file names either timer global.
///
/// The file is the one Compat is about to compile, so this is the only place
/// `CliRuntime::compile_options` (a bare `fn()` with no source visibility)
/// can be decided. A missing or non-UTF-8 (`.vmbc`) file scans as false:
/// Core reports the missing path, and a VMBC image cannot contain a source
/// timer call.
fn source_mentions_timers(path: &str) -> bool {
    std::fs::read_to_string(path)
        .is_ok_and(|source| TIMER_NAMES.iter().any(|name| source.contains(name)))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args
        .first()
        .is_some_and(|first| first == TYPESCRIPT_REFERENCE_ARRAYS)
    {
        // Selected route: remove only the leading selector, pass the rest
        // through untouched, and run the exact per-VM production
        // reference-array services. Exit/error behavior stays Core's.
        args.remove(0);
        let runtime = vm::cli::CliRuntime {
            binary_name: "pd-vm-compat-run",
            default_source: "examples/example.ts",
            compile_options:
                pd_vm_compat_frontends::runtime::cli::reference_array_cli_compile_options,
        };
        if let Err(error) = vm::cli::run_with_args(
            &runtime,
            &args,
            &pd_vm_compat_frontends::runtime::cli::typescript_reference_array_cli_host_services(),
        ) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    // Demand-gated ES5 timers. A source that names `setTimeout`/`clearTimeout`
    // gets the timer-extended catalog and the matching services; every other
    // source keeps the untouched default route below, including the exact
    // catalog fingerprint and the Core-owned `main_with_services` error path.
    let timer_requested = source_argument(&args).is_some_and(source_mentions_timers);
    if timer_requested {
        // One backend owns the live slots. The services install it per VM
        // before guest code; the drain below runs on this same (CLI) thread
        // after `run_with_args` returns, which is where the VM has already
        // halted and been dropped.
        let backend =
            std::sync::Arc::new(pd_vm_compat_frontends::runtime::timer::Es5TimerBackend::new());
        let runtime = vm::cli::CliRuntime {
            binary_name: "pd-vm-compat-run",
            default_source: "examples/example.ts",
            compile_options: pd_vm_compat_frontends::runtime::cli::es5_timer_compile_options,
        };
        let services = pd_vm_compat_frontends::runtime::cli::es5_timer_cli_host_services(
            std::sync::Arc::clone(&backend),
        );
        if let Err(error) = vm::cli::run_with_args(&runtime, &args, &services) {
            // Error paths keep today's print + exit(1): a failing script
            // runs no timers, exactly as the preserved contract states.
            eprintln!("{error}");
            std::process::exit(1);
        }
        backend.drain();
        return Ok(());
    }
    // Default route: one ordinary Core file path for every registered
    // frontend plus the exact shared catalog/runtime services.
    let runtime = vm::cli::CliRuntime {
        binary_name: "pd-vm-compat-run",
        default_source: "examples/example.ts",
        compile_options: pd_vm_compat_frontends::compile_options,
    };
    vm::cli::main_with_services(
        runtime,
        pd_vm_compat_frontends::runtime::cli::typescript_cli_host_services(),
    )
}

#[cfg(test)]
mod tests {
    use super::{source_argument, source_mentions_timers};

    #[test]
    fn source_argument_mirrors_core_positional_grammar() {
        let cases: [(&[&str], Option<&str>); 8] = [
            (&["script.js"], Some("script.js")),
            (&["--fuel", "10", "script.js"], Some("script.js")),
            (
                &["debug", "--no-stop-on-entry", "script.js"],
                Some("script.js"),
            ),
            (&["--max-call-depth=8", "script.js"], Some("script.js")),
            (&["--emit-vmbc", "out.vmbc", "script.js"], Some("script.js")),
            (
                &["--view-record", "rec.json", "script.js"],
                Some("script.js"),
            ),
            (&["--repl"], None),
            (&["--version"], None),
        ];
        for (args, expected) in cases {
            let owned: Vec<String> = args.iter().map(|argument| argument.to_string()).collect();
            assert_eq!(source_argument(&owned), expected, "{args:?}");
        }
    }

    #[test]
    fn scan_reads_the_file_and_misses_nothing() {
        let dir = std::env::temp_dir().join("pd-vm-compat-timer-scan");
        std::fs::create_dir_all(&dir).expect("scan temp dir");
        let plain = dir.join("plain.js");
        let timer = dir.join("timer.js");
        std::fs::write(&plain, "var x = 1; x;").expect("plain fixture");
        std::fs::write(&timer, "setTimeout(function () {}, 0);").expect("timer fixture");
        assert!(!source_mentions_timers(plain.to_str().unwrap()));
        assert!(source_mentions_timers(timer.to_str().unwrap()));
        assert!(!source_mentions_timers(
            dir.join("missing.js").to_str().unwrap()
        ));
    }
}
