//! Source-entry regression for a rooted weak lookup used as a delete receiver.
//!
//! Three local-receiver controls must execute from source and halt. Four
//! near-misses stay compile-only. The rooted lookup delete is the success
//! contract: emit an artifact, execute the source, and halt at 0.0.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const FIXTURE_DIR: &str = "tests/fixtures/luajit/strict-weak-lookup-rooted-delete";
const HALT_ZERO: &str = "vm halted\nstack: [Float(0.0)]\n";
const HALT_ONE: &str = "vm halted\nstack: [Float(1.0)]\n";
const WORK_PREFIX: &str = "weak-lookup-rooted-delete-";

struct OwnedWork {
    dir: PathBuf,
    parent: PathBuf,
}

impl OwnedWork {
    fn create() -> Self {
        let parent = std::env::temp_dir();
        assert!(
            parent.is_dir(),
            "test temp parent missing: {}",
            parent.display()
        );
        let dir = parent.join(format!(
            "{WORK_PREFIX}{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        assert_eq!(dir.parent(), Some(parent.as_path()));
        assert!(
            !dir.exists(),
            "refusing an existing test directory: {}",
            dir.display()
        );
        fs::create_dir(&dir).unwrap();
        Self { dir, parent }
    }

    fn fresh_output(&self, name: &str) -> PathBuf {
        let output = self.dir.join(format!("{name}.vmbc"));
        assert_eq!(output.parent(), Some(self.dir.as_path()));
        assert!(
            !output.exists(),
            "{name}: pre-existing artifact would be a false target: {}",
            output.display()
        );
        output
    }

    fn names(&self) -> Vec<String> {
        let mut names = fs::read_dir(&self.dir)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                assert!(
                    !entry.file_type().unwrap().is_symlink(),
                    "unexpected symlink in {}",
                    self.dir.display()
                );
                entry.file_name().into_string().unwrap()
            })
            .collect::<Vec<_>>();
        names.sort();
        names
    }
}

impl Drop for OwnedWork {
    fn drop(&mut self) {
        let Ok(meta) = fs::symlink_metadata(&self.dir) else {
            return;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return;
        }
        if self.dir.parent() != Some(self.parent.as_path()) {
            return;
        }
        let Some(name) = self.dir.file_name().and_then(|item| item.to_str()) else {
            return;
        };
        if !name.starts_with(WORK_PREFIX) {
            return;
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(FIXTURE_DIR)
        .join(format!("{name}.lua"))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap_or_else(|err| format!("{:?}", err.into_bytes()))
}

fn emit(path: &Path, output: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg("--emit-vmbc")
        .arg(output)
        .arg(path)
        .output()
        .unwrap()
}

fn run_source(path: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(path)
        .output()
        .unwrap()
}

fn assert_runtime_index_error(work: &OwnedWork, role: u32, name: &str) {
    let path = fixture(name);
    let output = work.fresh_output(name);
    let before = work.names();
    let emitted = emit(&path, &output);
    assert!(
        emitted.status.success(),
        "role={role} name={name}: {}",
        text(&emitted.stderr)
    );
    assert!(emitted.stderr.is_empty(), "role={role} name={name}");
    assert!(
        output.is_file(),
        "role={role} name={name}: missing artifact"
    );
    let mut after = work.names();
    after.retain(|item| item != output.file_name().unwrap().to_str().unwrap());
    assert_eq!(
        after, before,
        "role={role} name={name}: unexpected artifact"
    );
    let before_run = work.names();
    let run = run_source(&path);
    assert_eq!(
        run.status.code(),
        Some(1),
        "role={role} name={name}: {}",
        text(&run.stdout)
    );
    assert_eq!(
        work.names(),
        before_run,
        "role={role} name={name}: leaked file"
    );
    let stderr = text(&run.stderr);
    assert!(
        stderr.contains("attempt to index a non-table value"),
        "role={role} name={name}: unexpected stderr {stderr}"
    );
    println!("role={role} name={name} executed=source runtime_error={stderr:?}");
}

fn assert_control(work: &OwnedWork, role: u32, name: &str, halt: &str) {
    let path = fixture(name);
    let output = work.fresh_output(name);
    let before = work.names();
    let emitted = emit(&path, &output);
    assert!(
        emitted.status.success(),
        "role={role} name={name}: {}",
        text(&emitted.stderr)
    );
    assert!(emitted.stderr.is_empty(), "role={role} name={name}");
    assert!(
        output.is_file(),
        "role={role} name={name}: missing artifact"
    );
    let mut after = work.names();
    after.retain(|item| item != output.file_name().unwrap().to_str().unwrap());
    assert_eq!(
        after, before,
        "role={role} name={name}: unexpected artifact"
    );
    let before_run = work.names();
    let run = run_source(&path);
    assert!(
        run.status.success(),
        "role={role} name={name}: {}",
        text(&run.stderr)
    );
    assert!(run.stderr.is_empty(), "role={role} name={name}");
    assert_eq!(
        work.names(),
        before_run,
        "role={role} name={name}: leaked file"
    );
    let stdout = text(&run.stdout);
    assert_eq!(stdout, halt, "role={role} name={name}");
    println!("role={role} name={name} executed=source halt={stdout:?}");
}

fn assert_success(work: &OwnedWork, role: u32, name: &str, halt: &str) {
    let path = fixture(name);
    let output = work.fresh_output(name);
    let before = work.names();
    println!("role={role} name={name} success-contract begin executed=false");
    let emitted = emit(&path, &output);
    let after = work.names();
    let artifact = output.is_file();
    let stderr = text(&emitted.stderr);
    assert!(
        emitted.status.success() && artifact && emitted.stderr.is_empty(),
        "role={role} name={name} success-contract failed before source execution: exit={:?} artifact={artifact} files_before={before:?} files_after={after:?} stderr={stderr}",
        emitted.status.code()
    );
    let run = run_source(&path);
    assert!(
        run.status.success(),
        "role={role} name={name}: {}",
        text(&run.stderr)
    );
    assert!(run.stderr.is_empty(), "role={role} name={name}");
    let stdout = text(&run.stdout);
    assert_eq!(stdout, halt, "role={role} name={name}");
    println!("role={role} name={name} executed=source halt={stdout:?}");
}

#[test]
fn source_cli_admits_only_the_rooted_lookup_delete() {
    let work = OwnedWork::create();
    assert_control(&work, 1, "child-direct-delete", HALT_ZERO);
    assert_control(&work, 2, "child-keep", HALT_ONE);
    assert_control(&work, 3, "child-direct-delete-no-second-collect", HALT_ONE);
    assert_control(&work, 4, "different-receiver", HALT_ONE);
    assert_runtime_index_error(&work, 5, "empty-slot");
    assert_runtime_index_error(&work, 6, "numeric-slot");
    assert_control(&work, 7, "child-lookup-delete-no-second-collect", HALT_ONE);
    assert_success(&work, 8, "child-lookup-delete", HALT_ZERO);
}
