//! Product file route for the pinned global `load`.
//!
//! `pd-vm-compat-run <file.js>` selects the ES5 eval family route when the
//! source names `eval` or `load`, so the same `compat_eval` host module that
//! runs indirect `eval` also reads a path and runs its file as a fragment of
//! the running program.
//!
//! Every fixture runs with the binary's working directory set to the fixture
//! directory, which is what the pin does: `load` resolves a relative path
//! against the process cwd, and the fatal record carries that same relative
//! text.
//!
//! Fatal expectations are the pin's: exit 1 and exactly one stderr record with
//! the path prefix, no `runtime error:` / `host error:` prefix, no `at ip`
//! tail and no ` (os error N)` suffix.
//!
//! **Seam contract these fixtures observe: permanent-root index parity.** A
//! fragment compiles its declarations with its *own* demand set, while every
//! permanent-frame index it reads (`print`, `gc`, the metadata globals, the
//! prototypes) is derived from that demand set (for example
//! `intrinsics::print_root` sits after `function_name_empty_root`, which the
//! names `eval`/`load`/`Function` reserve). A loaded file therefore has to
//! select the same demand-gated globals as the enclosing program, or its root
//! read lands on the neighbouring entry and trips the root-kind assert.
//!
//! The enclosing program publishes the root indices its intrinsic bootstrap
//! actually used (`compat_eval::bind_root_layout`, called once at script
//! entry) and the load host hands that layout to the fragment compile through
//! the catalog, beside the pinned globals manifest. Fragment lowering then
//! reads every root accessor from that layout instead of recomputing it, so a
//! loaded file that prints, reads `load`, or touches the environment lands on
//! the parent realm's exact entries even when its own demand set differs.
//! A heap-using fragment also leaves its script root frame before returning:
//! the enclosing program keeps running, so its own root frames must stay the
//! top of the LIFO stack a later `root_leave` expects.

use std::process::Command;

/// Fuel for one route run, matching the eval file route's budget.
const FUEL: &str = "40000000";

struct Outcome {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run_route(name: &str, files: &[(&str, &[u8])], script: &str) -> Outcome {
    let dir = std::env::temp_dir().join(format!("pd-vm-compat-load-route-{name}"));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).expect("load route temp dir");
    for (file, source) in files {
        std::fs::write(dir.join(file), source).expect("load route fixture");
    }
    std::fs::write(dir.join("main.js"), script).expect("parent script");
    let output = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .args(["--fuel", FUEL, "main.js"])
        .current_dir(&dir)
        .output()
        .expect("run pd-vm-compat-run");
    Outcome {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
    }
}

/// Text fixtures are the common case; the byte form exists for a BOM and for
/// invalid UTF-8.
fn text_files<'a>(files: &'a [(&'a str, &'a str)]) -> Vec<(&'a str, &'a [u8])> {
    files
        .iter()
        .map(|(name, source)| (*name, source.as_bytes()))
        .collect()
}

fn describe(outcome: &Outcome) -> String {
    format!(
        "exit: {:?}\nstdout:\n{}\nstderr:\n{}",
        outcome.code, outcome.stdout, outcome.stderr
    )
}

/// The pin's fatal record: `<path>: <message>` for a real path, and no prefix
/// at all for an empty one.
fn assert_fatal(outcome: &Outcome, expected: &str) {
    assert_eq!(outcome.code, Some(1), "{}", describe(outcome));
    assert_eq!(
        outcome.stderr.trim(),
        expected,
        "one unadorned fatal record expected:\n{}",
        describe(outcome)
    );
    for decorator in ["runtime error:", "host error:", "at ip", " (os error "] {
        assert!(
            !outcome.stderr.contains(decorator),
            "fatal record must not be decorated with {decorator:?}:\n{}",
            describe(outcome)
        );
    }
    assert!(
        !outcome.stdout.contains("vm halted"),
        "a fatal load must stop the run:\n{}",
        describe(outcome)
    );
}

fn halted(outcome: &Outcome) {
    assert_eq!(outcome.code, Some(0), "{}", describe(outcome));
    assert!(
        outcome.stdout.contains("vm halted"),
        "{}",
        describe(outcome)
    );
}

/// L1: a real file runs on the enclosing realm and `load` answers
/// `undefined`, even though the file's own tail is `1+1`.
///
/// The file deliberately selects no demand-gated global: a fragment reads its
/// permanent-frame indices from its own demand set (see the module note), so a
/// file that also prints or reads `load` needs the parity follow-up. What this
/// witness proves is the executed path itself: read, fragment compile, append,
/// entry call, completion, `undefined`.
#[test]
fn load_runs_the_file_and_returns_undefined() {
    let outcome = run_route(
        "l1",
        &text_files(&[("ok.js", "1+1;")]),
        "print(load(\"ok.js\"));",
    );
    halted(&outcome);
    assert!(
        outcome.stdout.contains("undefined"),
        "`load` always returns undefined:\n{}",
        describe(&outcome)
    );
    assert!(outcome.stderr.trim().is_empty(), "{}", describe(&outcome));
}

/// L1 (output): the loaded file's own output is visible on the enclosing realm.
#[test]
fn loaded_file_output_is_visible() {
    let outcome = run_route(
        "l1-output",
        &text_files(&[("ok.js", "print(\"loaded-ok\"); load; 1+1;")]),
        "print(load(\"ok.js\"));",
    );
    halted(&outcome);
    assert!(outcome.stdout.contains("loaded-ok"), "{}", describe(&outcome));
    assert!(outcome.stdout.contains("undefined"), "{}", describe(&outcome));
}

/// L1b: a path that cannot be opened is process-fatal — exit 1, one stderr
/// record, and nothing after the call runs.
#[test]
fn load_missing_file_is_fatal_with_exit_one() {
    let outcome = run_route(
        "l1b",
        &[],
        "print(load(\"definitely-missing.js\")); print(\"after\");",
    );
    assert_fatal(&outcome, "definitely-missing.js: No such file or directory");
    assert!(
        !outcome.stdout.contains("after"),
        "nothing further runs:\n{}",
        describe(&outcome)
    );
}

/// L2: a throw inside the file is an ordinary catchable exception with the
/// exact thrown payload.
#[test]
fn load_throw_is_catchable_with_the_exact_payload() {
    let outcome = run_route(
        "l2",
        &text_files(&[("boom.js", "load; throw {code:7};")]),
        "try { load(\"boom.js\"); } catch(e) { print(\"caught\", e.code); }",
    );
    halted(&outcome);
    assert!(
        outcome.stdout.contains("caught 7"),
        "{}",
        describe(&outcome)
    );
}

/// L2b: the loaded file reads a binding the enclosing script published.
#[test]
fn load_file_observes_the_enclosing_global() {
    let outcome = run_route(
        "l2b",
        &text_files(&[("readx.js", "print(\"inner\", x); load;")]),
        // The parent names `print` too: a fragment read of the permanent root
        // frame is indexed by the compiling source's own demand set, so a
        // loaded file must not select a root its parent never published.
        "var x=41; load(\"readx.js\"); print(\"parent-done\");",
    );
    halted(&outcome);
    assert!(
        outcome.stdout.contains("inner 41"),
        "{}",
        describe(&outcome)
    );
}

/// L3: the path is ToString'd by our own managed conversion. `undefined`,
/// `3`, `[object Object]`, `null` and `true` are the pinned texts, and the
/// units bridge alone (which returns a non-String unchanged) could not have
/// produced any of them.
#[test]
fn load_argument_is_to_stringed() {
    let cases: [(&str, &str); 5] = [
        ("load();", "undefined: No such file or directory"),
        ("load(3);", "3: No such file or directory"),
        ("load({});", "[object Object]: No such file or directory"),
        ("load(null);", "null: No such file or directory"),
        ("load(true);", "true: No such file or directory"),
    ];
    for (index, (source, expected)) in cases.into_iter().enumerate() {
        let outcome = run_route(&format!("l3-{index}"), &[], source);
        assert_fatal(&outcome, expected);
    }
}

/// L4a: U+FEFF as the file's first character is a SyntaxError at 1:1, not
/// whitespace. The locked SWC lexer would skip it and run the file.
#[test]
fn load_leading_bom_is_a_syntax_error() {
    let outcome = run_route(
        "l4a",
        &[("bom.js", "\u{feff}print(\"bom-ran\");".as_bytes())],
        "load(\"bom.js\");",
    );
    assert_eq!(outcome.code, Some(1), "{}", describe(&outcome));
    assert!(
        outcome
            .stderr
            .trim()
            .starts_with("bom.js: SyntaxError: unexpected character at bom.js:1:1"),
        "exact position expected:\n{}",
        describe(&outcome)
    );
    assert!(
        !outcome.stderr.contains("runtime error:"),
        "{}",
        describe(&outcome)
    );
    assert!(
        !outcome.stderr.contains("host error:"),
        "{}",
        describe(&outcome)
    );
    assert!(
        !outcome.stdout.contains("bom-ran"),
        "the file must not run:\n{}",
        describe(&outcome)
    );
}

/// L4b: a BOM after code reports the character's own position, and the file
/// still does not run.
#[test]
fn load_mid_file_bom_reports_its_position() {
    // `print("a");` is exactly 11 characters, so the BOM is at 1:12.
    let outcome = run_route(
        "l4b",
        &[("bommid.js", "print(\"a\");\u{feff}print(\"b\")".as_bytes())],
        "load(\"bommid.js\");",
    );
    assert_eq!(outcome.code, Some(1), "{}", describe(&outcome));
    assert!(
        outcome.stderr.contains("at bommid.js:1:12"),
        "exact position expected:\n{}",
        describe(&outcome)
    );
    assert!(
        outcome.stderr.contains("SyntaxError"),
        "{}",
        describe(&outcome)
    );
    assert!(
        !outcome.stdout.contains("a"),
        "the file must not run:\n{}",
        describe(&outcome)
    );
}

/// L4c: a non-UTF-8 file is fatal with the read's own message.
#[test]
fn load_non_utf8_file_is_fatal() {
    let outcome = run_route(
        "l4c",
        &[("bad.js", b"print(\"x\");\xff\xfe".as_slice())],
        "load(\"bad.js\");",
    );
    assert_fatal(&outcome, "bad.js: stream did not contain valid UTF-8");
}

/// L5: a compile refusal of the file is fatal, unlike `eval`'s catchable
/// record. The pin also exits 1 here.
#[test]
fn load_compile_failure_is_fatal_not_a_guest_error() {
    let outcome = run_route(
        "l5",
        &text_files(&[("ret.js", "return 9;")]),
        "try { load(\"ret.js\"); } catch(e) { print(\"caught\"); }",
    );
    assert_eq!(outcome.code, Some(1), "{}", describe(&outcome));
    assert!(
        outcome.stderr.contains("SyntaxError"),
        "{}",
        describe(&outcome)
    );
    assert!(
        !outcome.stderr.contains("host error:"),
        "{}",
        describe(&outcome)
    );
    assert!(
        !outcome.stdout.contains("caught"),
        "a compile refusal is not catchable:\n{}",
        describe(&outcome)
    );
    assert!(
        !outcome.stdout.contains("vm halted"),
        "{}",
        describe(&outcome)
    );
}

/// L5b: the one surviving globals direction — a bare assignment to a name
/// that is already an enclosing global writes that realm entry.
#[test]
fn load_assignment_writes_the_enclosing_global() {
    let outcome = run_route(
        "l5b",
        &text_files(&[("assignx.js", "x = 99; load;")]),
        "var x=1; load(\"assignx.js\"); print(x);",
    );
    halted(&outcome);
    assert!(
        outcome.stdout.contains("99"),
        "the assignment reached the parent:\n{}",
        describe(&outcome)
    );
}

/// L6: a loaded file may load another one, three levels deep.
#[test]
fn nested_load_runs_three_levels() {
    let outcome = run_route(
        "l6-chain",
        &text_files(&[
            ("outer.js", "print(\"outer\"); load(\"mid.js\");"),
            ("mid.js", "print(\"mid\"); load(\"inner.js\");"),
            ("inner.js", "print(\"deep-ok\"); load;"),
        ]),
        "print(load(\"outer.js\"));",
    );
    halted(&outcome);
    assert!(
        outcome.stdout.contains("deep-ok"),
        "three levels ran:\n{}",
        describe(&outcome)
    );
}

/// L6 (bound): self-recursion fails closed as a typed depth error rather than
/// an abort. Core's fragment nesting bound (8) is the typed limit; the route's
/// append budget is sized for that chain, so recursion reaches it instead of
/// stopping early at the 1 MiB default budget.
#[test]
fn self_loading_file_fails_closed_typed() {
    let outcome = run_route(
        "l6-self",
        &text_files(&[("self.js", "print(\"self\"); load(\"self.js\");")]),
        "print(load(\"self.js\"));",
    );
    assert_eq!(outcome.code, Some(1), "{}", describe(&outcome));
    assert!(
        !outcome.stderr.contains("assertion failed"),
        "depth failure must be typed, not an abort:\n{}",
        describe(&outcome)
    );
    assert!(
        outcome.stderr.contains("stack") && outcome.stderr.contains("limit"),
        "typed stack-limit error expected:\n{}",
        describe(&outcome)
    );
    assert!(
        !outcome.stdout.contains("vm halted"),
        "{}",
        describe(&outcome)
    );
}

/// L7: an empty path prints the bare OS message with no `": "` separator.
#[test]
fn load_empty_path_message_has_no_prefix() {
    let outcome = run_route("l7", &[], "load(\"\");");
    assert_fatal(&outcome, "No such file or directory");
}
