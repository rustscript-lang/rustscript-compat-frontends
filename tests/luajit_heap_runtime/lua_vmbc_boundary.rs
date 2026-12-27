use std::fmt::Write as _;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use vm::{Program, Value, Vm, VmStatus, decode_program, validate_program};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("lua-vmbc-{}-{id}", std::process::id()));
            match fs::create_dir(&dir) {
                Ok(()) => return Self(dir),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create {}: {error}", dir.display()),
            }
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(text, "{byte:02x}").unwrap();
    }
    text
}

fn emit(scratch: &Scratch, source: &Path) -> Program {
    let artifact = scratch.0.join("emitted.vmbc");
    assert!(!artifact.exists(), "emission requires a fresh output path");
    let source_bytes = fs::read(source).expect("read source input bytes");
    println!(
        "source {} ({} bytes) hex: {}",
        source.display(),
        source_bytes.len(),
        hex(&source_bytes)
    );

    // Redirect to files so a child cannot block on full pipes while we wait.
    let stdout_path = scratch.0.join("stdout");
    let stderr_path = scratch.0.join("stderr");
    let mut command = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"));
    command
        .arg("--emit-vmbc")
        .arg(&artifact)
        .arg(source)
        .stdin(Stdio::null())
        .stdout(File::create(&stdout_path).expect("create stdout capture"))
        .stderr(File::create(&stderr_path).expect("create stderr capture"));
    println!("CLI argv: {command:?}");
    let mut child = command.spawn().expect("launch production VMBC emitter");
    let deadline = Instant::now() + Duration::from_secs(30);
    let (status, timed_out): (ExitStatus, bool) = loop {
        if let Some(status) = child.try_wait().expect("poll emitter") {
            break (status, false);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            break (child.wait().expect("reap timed-out emitter"), true);
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let stdout = fs::read_to_string(stdout_path).expect("read CLI stdout");
    let stderr = fs::read_to_string(stderr_path).expect("read CLI stderr");
    println!("CLI {status}; timed_out={timed_out}; stdout={stdout:?}; stderr={stderr:?}");
    assert!(!timed_out, "VMBC emitter exceeded its deadline");
    assert_eq!(status.code(), Some(0), "VMBC emitter failed: {stderr}");
    assert!(stderr.is_empty(), "unexpected emitter stderr: {stderr:?}");
    assert_eq!(fs::read(source).expect("reread source input"), source_bytes);

    let bytes = fs::read(&artifact).expect("read production-emitted VMBC bytes");
    println!(
        "artifact {} ({} bytes) hex: {}",
        artifact.display(),
        bytes.len(),
        hex(&bytes)
    );
    // Exact stdout rules out a Halt, stack dump, or other runtime output. The
    // pinned Core's emit arm returns before VM construction and registration.
    assert_eq!(
        stdout,
        format!("wrote {} bytes to {}\n", bytes.len(), artifact.display())
    );
    assert_eq!(
        bytes.get(..8),
        Some(b"VMBC\x0e\x00\x00\x00".as_slice()),
        "VMBC v14 with zero flags"
    );
    let program = decode_program(&bytes).expect("decode actual emitted VMBC");
    validate_program(&program, 0).expect("validate bytecode against its import table");
    program
}

#[test]
fn core_replay_halts_for_import_free_rss() {
    let scratch = Scratch::new();
    let path = scratch.0.join("control.rss");
    fs::write(&path, "42;\n").expect("write import-free RSS control");
    let decoded = emit(&scratch, &path);
    assert!(decoded.imports.is_empty());
    assert!(decoded.host_import_schemas().is_empty());
    let mut vm = Vm::new(decoded);
    let status = vm.run().expect("ordinary Core runs import-free VMBC");
    println!(
        "ordinary VM replay of RSS: {status:?}; stack={:?}",
        vm.stack()
    );
    assert_eq!(status, VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Int(42)]);
}
