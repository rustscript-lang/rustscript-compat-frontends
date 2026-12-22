//! While increments beyond the literal `+ 1`.

use std::path::PathBuf;
use std::process::Command;

fn write_source(label: &str, source: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "lua52-while-step-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write while-step source");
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
fn public_cli_runs_a_proven_positive_while_step() {
    assert_cli_stack(
        "step-2-from-0",
        "local n = 0\nwhile n < 7 do n = n + 2 end\nreturn n\n",
        "[Float(8.0)]",
    );
    assert_cli_stack(
        "step-2-from-1",
        "local n = 1\nwhile n < 6 do n = n + 2 end\nreturn n\n",
        "[Float(7.0)]",
    );
}

#[test]
fn public_cli_keeps_the_unit_while_step() {
    assert_cli_stack(
        "step-1",
        "local n = 0\nwhile n < 3 do n = n + 1 end\nreturn n\n",
        "[Float(3.0)]",
    );
}

#[test]
fn proven_step_tracks_only_the_keys_the_counter_actually_writes() {
    let written = "\
local t = {}
local n = 0
while n < 7 do
  n = n + 2
  t[n] = 1
end
local x = t[2]
return x
";
    assert_cli_stack("step-2-key", written, "[Float(1.0)]");
    let missing = written.replace("t[2]", "t[1]");
    assert_cli_stack("step-2-missing-key", &missing, "[Null]");
}
