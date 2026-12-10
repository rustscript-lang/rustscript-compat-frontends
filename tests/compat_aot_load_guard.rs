use std::path::PathBuf;
use std::process::Command;

const CLI: &str = env!("CARGO_BIN_EXE_pd-vm-compat-run");

fn absent_path(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("compat-aot-guard-{}-{name}", std::process::id()));
    assert!(!path.exists(), "test path already exists: {path:?}");
    path
}

fn assert_load_refused(command: &mut Command) {
    let output = command.output().expect("run Compat file executor");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{command:?}: {output:?}");
    assert!(output.stdout.is_empty(), "{command:?}: {output:?}");
    assert!(
        stderr.contains("--aot-load is not supported by this version")
            && stderr.contains("run from source")
            && stderr.contains("--aot"),
        "{command:?}: {stderr}"
    );
}

#[test]
fn refuses_standalone_aot_load_before_opening_artifact() {
    let artifact = absent_path("standalone.pat");
    assert_load_refused(Command::new(CLI).arg("--aot-load").arg(artifact));
}

#[test]
fn refuses_source_aot_load_in_either_order() {
    let source = absent_path("with-source.lua");
    let artifact = absent_path("with-source.pat");
    assert_load_refused(
        Command::new(CLI)
            .arg(&source)
            .arg("--aot-load")
            .arg(&artifact),
    );
    assert_load_refused(
        Command::new(CLI)
            .arg("--aot-load")
            .arg(&artifact)
            .arg(&source),
    );
}

#[test]
fn refuses_aot_load_and_save_before_source_or_output_io() {
    let source = absent_path("missing.lua");
    let artifact = absent_path("missing-input.pat");
    let save = absent_path("unused-output.pat");
    assert_load_refused(
        Command::new(CLI)
            .arg(source)
            .arg("--aot-save")
            .arg(&save)
            .arg("--aot-dump")
            .arg("--aot-load")
            .arg(artifact),
    );
    assert!(!save.exists(), "unexpected output: {save:?}");
}

#[test]
fn preserves_missing_aot_load_value_diagnostic() {
    let output = Command::new(CLI)
        .arg("--aot-load")
        .output()
        .expect("run Compat file executor");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("missing value for --aot-load"),
        "{output:?}"
    );
}
