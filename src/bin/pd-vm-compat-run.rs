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

/// Global names that select the ES5 indirect-`eval` family route. Same
/// heuristic as the timer scan: a widened catalog leaves a quiet source
/// byte-identical (the eval module contributes catalog entries only), and a
/// missed name would compile against a catalog that cannot lower the call at
/// all. `load` needs the same `compat_eval` module as `eval`; `Function`
/// joins this list in its own slice (its construction is still a Core seam).
const EVAL_NAMES: [&str; 3] = ["eval", "load", "Function"];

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

/// Whether the source file names any of `names`.
///
/// The file is the one Compat is about to compile, so this is the only place
/// `CliRuntime::compile_options` (a bare `fn()` with no source visibility)
/// can be decided. A missing or non-UTF-8 (`.vmbc`) file scans as false:
/// Core reports the missing path, and a VMBC image cannot contain a source
/// call.
fn source_mentions(path: &str, names: &[&str]) -> bool {
    std::fs::read_to_string(path).is_ok_and(|source| names.iter().any(|name| source.contains(name)))
}

/// Whether the source file names either timer global.
fn source_mentions_timers(path: &str) -> bool {
    source_mentions(path, &TIMER_NAMES)
}

/// Whether the source file names any of the eval-family globals (`eval`,
/// `load`).
fn source_mentions_eval_family(path: &str) -> bool {
    source_mentions(path, &EVAL_NAMES)
}

/// Arguments accepted by the ES5 file routes: one source path, optionally with
/// a `--fuel` budget.
///
/// The routes own their VM (see `main`), so they can only honour the flags
/// they apply themselves. Rather than silently dropping a Core flag that would
/// have changed the run, any other token is refused with a message naming the
/// route's two accepted arguments. `--fuel` keeps Core's meaning: the initial
/// per-run budget, recharged by the run loop when it is exhausted.
fn es5_file_route_args(args: &[String], route: &str) -> Result<(String, Option<u64>), String> {
    let mut source: Option<String> = None;
    let mut fuel: Option<u64> = None;
    let mut index = 0usize;
    while index < args.len() {
        let argument = args[index].as_str();
        let fuel_value = if let Some(value) = argument.strip_prefix("--fuel=") {
            Some(value.to_string())
        } else if argument == "--fuel" {
            index += 1;
            Some(
                args.get(index)
                    .ok_or_else(|| {
                        format!(
                            "{route}: `--fuel` requires a value ({usage})",
                            usage = ES5_FILE_ROUTE_USAGE
                        )
                    })?
                    .clone(),
            )
        } else {
            None
        };
        if let Some(value) = fuel_value {
            fuel = Some(
                value.parse::<u64>().map_err(|error| {
                    format!("{route}: invalid `--fuel` value {value:?}: {error}")
                })?,
            );
            index += 1;
            continue;
        }
        if argument.starts_with('-') {
            return Err(format!(
                "{route}: unsupported argument {argument:?}; accepted arguments are {ES5_FILE_ROUTE_USAGE}"
            ));
        }
        if source.is_some() {
            return Err(format!(
                "{route}: more than one source path; accepted arguments are {ES5_FILE_ROUTE_USAGE}"
            ));
        }
        source = Some(argument.to_string());
        index += 1;
    }
    let source = source
        .ok_or_else(|| format!("{route}: missing source path ({ES5_FILE_ROUTE_USAGE})"))?;
    Ok((source, fuel))
}

/// Accepted argument shape of the ES5 file routes.
const ES5_FILE_ROUTE_USAGE: &str = "`<source.js>` and `--fuel N`";

/// The timer route's name in refusals.
const TIMER_ROUTE: &str = "ES5 timer file route";

/// The eval-family route's name in refusals.
const EVAL_ROUTE: &str = "ES5 eval/load file route";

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
    // gets the timer-extended catalog and the Compat timer file route; every
    // other source keeps the untouched default route below, including the
    // exact catalog fingerprint and the Core-owned `main_with_services` error
    // path.
    //
    // The timer route cannot use `vm::cli::run_with_args`: that entry point
    // builds the VM and drops it before returning, so the halted source VM —
    // the only VM whose resource table can execute a transferred ES5 callback
    // adapter — would be gone before the drain. The route therefore owns
    // compile/run/drain itself (`javascript::cli::run_javascript_es5_timer_file`).
    let timer_requested = source_argument(&args).is_some_and(source_mentions_timers);
    let eval_requested = source_argument(&args).is_some_and(source_mentions_eval_family);
    // The two demand-gated ES5 catalogs are separate routes, and each route
    // installs only its own host module. A source that asks for both would
    // compile against one of them and lose the other, so it is refused rather
    // than run with a host surface it did not ask for.
    if timer_requested && eval_requested {
        eprintln!(
            "ES5 timer/eval family file routes: a source that names setTimeout/clearTimeout and \
             needs both demand-gated host catalogs, which no single route installs"
        );
        std::process::exit(1);
    }
    if timer_requested {
        let (source_path, fuel) = match es5_file_route_args(&args, TIMER_ROUTE) {
            Ok(parsed) => parsed,
            Err(message) => {
                eprintln!("{message}");
                std::process::exit(1);
            }
        };
        if let Err(error) = pd_vm_compat_frontends::javascript::cli::run_javascript_es5_timer_file(
            std::path::Path::new(&source_path),
            fuel,
        ) {
            // Error paths keep today's print + exit(1): a failing script
            // runs no timers, exactly as the preserved contract states.
            eprintln!("{error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if eval_requested {
        // Same contract as the timer route: the route owns its VM so the
        // halted realm survives the eval call that ran inside it, and only
        // `<source.js>` / `--fuel N` are applied.
        let (source_path, fuel) = match es5_file_route_args(&args, EVAL_ROUTE) {
            Ok(parsed) => parsed,
            Err(message) => {
                eprintln!("{message}");
                std::process::exit(1);
            }
        };
        if let Err(error) = pd_vm_compat_frontends::javascript::cli::run_javascript_es5_eval_file(
            std::path::Path::new(&source_path),
            fuel,
        ) {
            eprintln!("{error}");
            std::process::exit(1);
        }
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
    use super::{
        EVAL_ROUTE, TIMER_ROUTE, es5_file_route_args, source_argument, source_mentions,
        source_mentions_eval_family, source_mentions_timers,
    };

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
        let eval = dir.join("eval.js");
        let load = dir.join("load.js");
        std::fs::write(&plain, "var x = 1; x;").expect("plain fixture");
        std::fs::write(&timer, "setTimeout(function () {}, 0);").expect("timer fixture");
        std::fs::write(&eval, "(1,eval)('1+1');").expect("eval fixture");
        std::fs::write(&load, "load('other.js');").expect("load fixture");
        assert!(!source_mentions_timers(plain.to_str().unwrap()));
        assert!(source_mentions_timers(timer.to_str().unwrap()));
        assert!(!source_mentions(plain.to_str().unwrap(), &["eval"]));
        assert!(source_mentions_eval_family(eval.to_str().unwrap()));
        assert!(
            source_mentions_eval_family(load.to_str().unwrap()),
            "load selects the same demand-gated catalog as eval"
        );
        assert!(!source_mentions_timers(eval.to_str().unwrap()));
        assert!(!source_mentions_timers(
            dir.join("missing.js").to_str().unwrap()
        ));
        assert!(!source_mentions_eval_family(
            dir.join("missing.js").to_str().unwrap()
        ));
    }

    #[test]
    fn timer_route_accepts_a_source_and_a_fuel_budget_only() {
        let owned = |args: &[&str]| args.iter().map(|argument| argument.to_string()).collect::<Vec<_>>();
        assert_eq!(
            es5_file_route_args(&owned(&["timer.js"]), TIMER_ROUTE),
            Ok(("timer.js".to_string(), None))
        );
        assert_eq!(
            es5_file_route_args(&owned(&["--fuel", "20", "timer.js"]), TIMER_ROUTE),
            Ok(("timer.js".to_string(), Some(20)))
        );
        assert_eq!(
            es5_file_route_args(&owned(&["--fuel=20", "timer.js"]), TIMER_ROUTE),
            Ok(("timer.js".to_string(), Some(20)))
        );
        // A Core flag the route does not apply itself must never be silently
        // dropped: the run would differ from what the caller asked for.
        let unsupported = es5_file_route_args(&owned(&["--aot-save", "x.aot", "timer.js"]), TIMER_ROUTE)
            .expect_err("unsupported flags are refused");
        assert!(unsupported.contains("--aot-save"), "{unsupported}");
        assert!(unsupported.contains("--fuel N"), "{unsupported}");
        let missing = es5_file_route_args(&owned(&["--fuel", "20"]), TIMER_ROUTE)
            .expect_err("a fuel budget alone is not a source");
        assert!(missing.contains("missing source path"), "{missing}");
        let duplicate = es5_file_route_args(&owned(&["a.js", "b.js"]), TIMER_ROUTE)
            .expect_err("two sources are refused");
        assert!(duplicate.contains("more than one source path"), "{duplicate}");
    }

    #[test]
    fn eval_route_accepts_a_source_and_a_fuel_budget_only() {
        let owned = |args: &[&str]| args.iter().map(|argument| argument.to_string()).collect::<Vec<_>>();
        assert_eq!(
            es5_file_route_args(&owned(&["eval.js"]), EVAL_ROUTE),
            Ok(("eval.js".to_string(), None))
        );
        assert_eq!(
            es5_file_route_args(&owned(&["--fuel=40", "eval.js"]), EVAL_ROUTE),
            Ok(("eval.js".to_string(), Some(40)))
        );
        let unsupported = es5_file_route_args(&owned(&["--aot-load", "x.aot", "eval.js"]), EVAL_ROUTE)
            .expect_err("unsupported flags are refused");
        assert!(unsupported.contains(EVAL_ROUTE), "{unsupported}");
        assert!(unsupported.contains("--aot-load"), "{unsupported}");
        let missing = es5_file_route_args(&owned(&["--fuel"]), EVAL_ROUTE)
            .expect_err("`--fuel` needs a value");
        assert!(missing.contains("`--fuel` requires a value"), "{missing}");
    }
}
