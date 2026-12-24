//! Product file route for indirect `eval`.
//!
//! `pd-vm-compat-run <file.js>` selects the ES5 eval route when the source
//! names `eval`, exactly as the timer route is selected by its own names.
//! The route installs the `compat_eval` host module on the VM it owns, so
//! `(1,eval)(source)` compiles a fragment, appends it to the running program,
//! and runs it on the same realm.

use std::process::Command;

fn route(path: &std::path::Path, extra: &[&str]) -> (bool, String, String) {
    let mut args: Vec<String> = extra.iter().map(|argument| argument.to_string()).collect();
    args.push(path.to_str().expect("utf-8 path").to_string());
    let output = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .args(&args)
        .output()
        .expect("run pd-vm-compat-run");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

fn fixture(name: &str, source: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join("pd-vm-compat-eval-route");
    std::fs::create_dir_all(&dir).expect("eval route temp dir");
    let path = dir.join(name);
    std::fs::write(&path, source).expect("eval route fixture");
    path
}

/// The product binary runs a real file through the eval route: the fragment
/// executes on the enclosing realm and the parent observes its value.
#[test]
fn eval_file_route_runs_indirect_eval_on_the_product_binary() {
    let path = fixture(
        "adds.js",
        "print((1,eval)('1+1')===2); (1,eval)('1+1')===2;",
    );
    let (success, stdout, stderr) = route(&path, &["--fuel", "40000000"]);
    assert!(
        success,
        "eval file route failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("true"), "the realm printed true:\n{stdout}");
    assert!(
        stdout.contains("vm halted"),
        "the route keeps Core's halt line:\n{stdout}"
    );
    assert!(
        !stderr.contains("uncaught JavaScript throw"),
        "the fragment must complete normally:\n{stderr}"
    );
}

/// The same route serves the enclosing-realm globals, so a real file can read
/// a value the parent declared.
///
/// Deferred today on the Core host-import identity boundary: the fragment
/// merges (declared-name type unification), but its 12 host imports are
/// appended rather than adopted (16 parent imports become 28), and the
/// fragment's first host call fails to resolve
/// (`UnboundImport("__compat_array_owner::allocate")` at the fragment's code
/// offset). The lowering and product wiring that reach the append are covered by
/// `javascript_es5_eval_globals_wiring_tests.rs`.
#[ignore = "the realm fragment's appended host imports have no resolvable slot (16 -> 28, UnboundImport(\"__compat_array_owner::allocate\")); needs fingerprint-insensitive import adoption in Core"]
#[test]
fn eval_file_route_reads_the_enclosing_realm_globals() {
    let path = fixture("globals.js", "var x=41; print((1,eval)('x')===41);");
    let (success, stdout, stderr) = route(&path, &[]);
    assert!(
        success,
        "eval file route failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("true"), "{stdout}");
}

/// A source that never mentions `eval` keeps the default route: no eval route
/// refusal for Core flags, and the ordinary file path still runs.
#[test]
fn quiet_source_keeps_the_default_route() {
    let path = fixture("quiet.js", "print(1+1);");
    let (success, stdout, stderr) = route(&path, &["--fuel", "40000000"]);
    assert!(success, "quiet source failed:\n{stdout}\n{stderr}");
    assert!(stdout.contains("vm halted"), "{stdout}");
    assert!(!stdout.contains("ES5 eval file route"), "{stdout}");
}
