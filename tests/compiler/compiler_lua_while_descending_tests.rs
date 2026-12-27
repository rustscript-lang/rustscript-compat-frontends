//! Descending bounded while: `counter > limit` stepped down by a canonical integer.
//!
//! The ascending `<` form is untouched. A descending loop is admitted only when
//! the body subtracts a canonical non-zero integer in `1..=32` from the counter.
//! The trip count follows the same `0..=32` bound cap as the ascending proof.
//! An odd start overshoots the bound, the same way `n < 7` stepped by `+ 2`
//! halts at 8: `n = 5` with `- 2` halts at -1, not at the last positive value.

use std::path::PathBuf;
use std::process::Command;

fn write_source(label: &str, source: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "lua52-while-descending-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write descending-while source");
    path
}

fn run_cli(label: &str, source: &str) -> std::process::Output {
    let path = write_source(label, source);
    Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(&path)
        .output()
        .expect("run public CLI")
}

fn assert_cli_stack(label: &str, source: &str, stack: &str) {
    let output = run_cli(label, source);
    let stdout = String::from_utf8(output.stdout).expect("cli stdout");
    let stderr = String::from_utf8(output.stderr).expect("cli stderr");
    assert_eq!(output.status.code(), Some(0), "{label}: {stderr}");
    assert!(stderr.is_empty(), "{label}: {stderr}");
    assert_eq!(stdout, format!("vm halted\nstack: {stack}\n"), "{label}");
}

#[test]
fn public_cli_runs_a_descending_bounded_while() {
    assert_cli_stack(
        "descend-6",
        "local n = 6\nwhile n > 0 do\n  n = n - 2\nend\nreturn n\n",
        "[Float(0.0)]",
    );
    // The body still runs when n is 1, so the counter overshoots to -1.
    assert_cli_stack(
        "descend-5",
        "local n = 5\nwhile n > 0 do\n  n = n - 2\nend\nreturn n\n",
        "[Float(-1.0)]",
    );
    assert_cli_stack(
        "descend-0",
        "local n = 0\nwhile n > 0 do n = n - 2 end\nreturn n\n",
        "[Float(0.0)]",
    );
}

#[test]
fn descending_step_tracks_only_the_keys_the_counter_actually_writes() {
    let written = "\
local t = {}
local n = 6
while n > 0 do
  n = n - 2
  t[n] = 1
end
local x = t[4]
return x
";
    assert_cli_stack("descend-step-2-key", written, "[Float(1.0)]");
    // Step 1 from 6 would write 5. Step 2 never does, so reading t[5] yields nil.
    let missing = written.replace("t[4]", "t[5]");
    assert_cli_stack("descend-step-2-missing-key", &missing, "[Null]");
}
