use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const CLI: &str = env!("CARGO_BIN_EXE_pd-vm-compat-run");
const MAX_CAPTURE_BYTES: usize = 16 * 1024;
const MAX_CHILD_RUNTIME: Duration = Duration::from_secs(5);
static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

struct BoundedOutput {
    status: Option<ExitStatus>,
    stdout: String,
    stderr: String,
    terminated_reason: Option<&'static str>,
}

fn unique_temp_path(name: &str) -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "compat-fuel-guard-{}-{id}-{name}",
        std::process::id()
    ))
}

struct TempFile(PathBuf);

impl TempFile {
    fn write(name: &str, contents: &[u8]) -> Self {
        let path = unique_temp_path(name);
        fs::write(&path, contents).expect("write temporary source fixture");
        Self(path)
    }

    fn as_str(&self) -> &str {
        self.0.to_str().expect("utf-8 temp path")
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn spawn_bounded_reader<R: Read + Send + 'static>(
    mut reader: R,
    limit_hit: Arc<AtomicBool>,
) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut captured = Vec::new();
        let mut chunk = [0u8; 512];
        while captured.len() < MAX_CAPTURE_BYTES {
            let remaining = MAX_CAPTURE_BYTES - captured.len();
            let to_read = remaining.min(chunk.len());
            match reader.read(&mut chunk[..to_read]) {
                Ok(0) => break,
                Ok(n) => {
                    captured.extend_from_slice(&chunk[..n]);
                    if captured.len() >= MAX_CAPTURE_BYTES {
                        limit_hit.store(true, Ordering::SeqCst);
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        captured
    })
}

fn run_cli_bounded(args: &[&str]) -> BoundedOutput {
    let mut child = Command::new(CLI)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn pd-vm-compat-run");
    let limit_hit = Arc::new(AtomicBool::new(false));
    let stdout_handle = spawn_bounded_reader(
        child.stdout.take().expect("piped stdout"),
        Arc::clone(&limit_hit),
    );
    let stderr_handle = spawn_bounded_reader(
        child.stderr.take().expect("piped stderr"),
        Arc::clone(&limit_hit),
    );

    let start = Instant::now();
    let status;
    let mut terminated_reason = None;
    loop {
        if limit_hit.load(Ordering::SeqCst) {
            let _ = child.kill();
            status = child.wait().ok();
            terminated_reason = Some("output_limit");
            break;
        }
        if let Some(exited) = child.try_wait().expect("poll child process") {
            status = Some(exited);
            if limit_hit.load(Ordering::SeqCst) {
                terminated_reason = Some("output_limit");
            }
            break;
        }
        if start.elapsed() >= MAX_CHILD_RUNTIME {
            let _ = child.kill();
            status = child.wait().ok();
            terminated_reason = Some("timeout");
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    let stdout_bytes = stdout_handle.join().expect("join stdout reader");
    let stderr_bytes = stderr_handle.join().expect("join stderr reader");
    BoundedOutput {
        status,
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        terminated_reason,
    }
}

fn assert_zero_fuel_rejected(args: &[&str]) {
    let result = run_cli_bounded(args);
    assert_eq!(
        result.terminated_reason,
        None,
        "CLI did not exit cleanly for {args:?}; stdout_prefix={:?}; stderr_prefix={:?}",
        &result.stdout[..result.stdout.len().min(200)],
        &result.stderr[..result.stderr.len().min(200)]
    );
    assert_eq!(
        result.status.and_then(|s| s.code()),
        Some(1),
        "expected exit code 1 for {args:?}, got status={:?}, stderr={:?}",
        result.status,
        result.stderr
    );
    assert!(
        result.stdout.is_empty(),
        "expected empty stdout for {args:?}, got {:?}",
        result.stdout
    );
    assert!(
        result.stderr.contains("--fuel must be greater than zero"),
        "expected zero-fuel diagnostic for {args:?}, got {:?}",
        result.stderr
    );
}

fn manifest_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

#[test]
fn rejects_zero_fuel_for_ordinary_lua_before_execution() {
    let source = TempFile::write("fuel-zero-return.lua", b"return 41\n");
    assert_zero_fuel_rejected(&["--fuel", "0", source.as_str()]);
    assert_zero_fuel_rejected(&[source.as_str(), "--fuel", "0"]);
}

#[test]
fn rejects_zero_fuel_before_source_io_and_preserves_parser_errors() {
    let absent = unique_temp_path("missing.lua");
    assert!(!absent.exists(), "test path already exists: {absent:?}");
    let absent_str = absent.to_str().expect("utf-8 absent path");

    assert_zero_fuel_rejected(&["--fuel", "0", absent_str]);
    assert_zero_fuel_rejected(&["--fuel", "0"]);

    let missing_value = run_cli_bounded(&["--fuel"]);
    assert_eq!(missing_value.terminated_reason, None);
    assert_eq!(missing_value.status.and_then(|s| s.code()), Some(1));
    assert!(missing_value.stdout.is_empty());
    assert!(
        missing_value.stderr.contains("missing value for --fuel"),
        "unexpected stderr: {:?}",
        missing_value.stderr
    );

    let non_numeric = run_cli_bounded(&["--fuel", "abc", absent_str]);
    assert_eq!(non_numeric.terminated_reason, None);
    assert_eq!(non_numeric.status.and_then(|s| s.code()), Some(1));
    assert!(non_numeric.stdout.is_empty());
    assert!(
        non_numeric.stderr.contains("invalid --fuel value 'abc'"),
        "unexpected stderr: {:?}",
        non_numeric.stderr
    );
}

#[test]
fn preserves_omitted_and_positive_fuel_for_ordinary_lua() {
    let source = TempFile::write("fuel-positive-return.lua", b"return 41\n");
    let path_str = source.as_str();

    let omitted = run_cli_bounded(&[path_str]);
    assert_eq!(omitted.terminated_reason, None);
    assert_eq!(
        omitted.status.and_then(|s| s.code()),
        Some(0),
        "{}",
        omitted.stderr
    );
    assert!(omitted.stderr.is_empty(), "{}", omitted.stderr);
    assert_eq!(omitted.stdout, "vm halted\nstack: [Float(41.0)]\n");

    let positive = run_cli_bounded(&["--fuel", "4096", path_str]);
    assert_eq!(positive.terminated_reason, None);
    assert_eq!(
        positive.status.and_then(|s| s.code()),
        Some(0),
        "{}",
        positive.stderr
    );
    assert!(positive.stderr.is_empty(), "{}", positive.stderr);
    assert_eq!(positive.stdout, "vm halted\nstack: [Float(41.0)]\n");

    let refill = run_cli_bounded(&["--fuel", "1", path_str]);
    assert_eq!(refill.terminated_reason, None);
    assert_eq!(
        refill.status.and_then(|s| s.code()),
        Some(0),
        "{}",
        refill.stderr
    );
    assert!(refill.stderr.is_empty(), "{}", refill.stderr);
    assert!(
        refill
            .stdout
            .contains("vm yielded, recharged 1 fuel, resuming..."),
        "expected fuel refill notice, got {:?}",
        refill.stdout
    );
    assert!(
        refill.stdout.ends_with("vm halted\nstack: [Float(41.0)]\n"),
        "expected halted Lua stack, got {:?}",
        refill.stdout
    );
}

#[test]
fn preserves_shared_cli_js_and_rss_controls() {
    let js = manifest_path("examples/example.js");
    let js_str = js.to_str().expect("utf-8 js path");

    assert_zero_fuel_rejected(&["--fuel", "0", js_str]);

    for args in [vec![js_str], vec!["--fuel", "4096", js_str]] {
        let result = run_cli_bounded(&args);
        assert_eq!(result.terminated_reason, None);
        assert_eq!(
            result.status.and_then(|s| s.code()),
            Some(0),
            "{}",
            result.stderr
        );
        assert!(result.stderr.is_empty(), "{}", result.stderr);
        assert_eq!(
            result.stdout, "6vm halted\nstack: [Int(6)]\n",
            "unexpected JS output for {args:?}: {:?}",
            result.stdout
        );
    }

    let rss = TempFile::write(
        "fuel-control.rss",
        b"fn add_one(x);\nfn echo(x);\necho(add_one(41));\n",
    );
    let rss_str = rss.as_str();

    assert_zero_fuel_rejected(&["--fuel", "0", rss_str]);

    for args in [vec![rss_str], vec!["--fuel", "4096", rss_str]] {
        let result = run_cli_bounded(&args);
        assert_eq!(result.terminated_reason, None);
        assert_eq!(
            result.status.and_then(|s| s.code()),
            Some(0),
            "{}",
            result.stderr
        );
        assert!(result.stderr.is_empty(), "{}", result.stderr);
        assert!(
            result.stdout.contains("vm halted\nstack: [Int(42)]"),
            "unexpected RSS output for {args:?}: {:?}",
            result.stdout
        );
    }
}
