//! Numeric-for steps beyond the literal `1` and `-1`.

use std::path::PathBuf;
use std::process::Command;

fn write_source(label: &str, source: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "lua52-numeric-for-step-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write numeric-for source");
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
fn public_cli_runs_a_proven_positive_step() {
    assert_cli_stack(
        "step-2",
        "local total = 0\nfor i = 1, 5, 2 do total = total + i end\nreturn total\n",
        "[Float(9.0)]",
    );
}

#[test]
fn public_cli_runs_a_proven_negative_step() {
    assert_cli_stack(
        "step-minus-2",
        "local total = 0\nfor i = 5, 1, -2 do total = total + i end\nreturn total\n",
        "[Float(9.0)]",
    );
}

#[test]
fn public_cli_runs_one_trip_at_magnitude_32() {
    // 1 then 33 is past 32, so the proven counter admits exactly one trip.
    // A step of 1 would sum 1..=32 instead of returning the first index.
    assert_cli_stack(
        "step-32",
        "local total = 0\nfor i = 1, 32, 32 do total = total + i end\nreturn total\n",
        "[Float(1.0)]",
    );
}
