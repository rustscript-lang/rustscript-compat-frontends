//! Numeric-for bounds that are proven constant locals.
//!
//! A bound may be the existing finite decimal literal, or a chunk local
//! initialised once from a canonical decimal integer in `-32..=32`. The
//! emitted loop still loads that constant. Every other bound spelling keeps
//! the original plan refusal on the bound expression.

use std::path::PathBuf;
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{SourceFlavor, Value};

const BOUND_SHAPE: &str = "numeric for bound must be a finite decimal literal in -32..=32";

const LIMIT_LOCAL: &str = "\
local n = 5
local total = 0
for i = 1, n do total = total + i end
return total
";

const START_LOCAL: &str = "\
local first = 1
local total = 0
for i = first, 5 do total = total + i end
return total
";

const BOTH_LOCALS: &str = "\
local first = 1
local n = 5
local total = 0
for i = first, n, 2 do total = total + i end
return total
";

fn strict_options() -> vm::CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn compile(source: &str) -> vm::CompiledProgram {
    vm::compile_source_with_flavor_and_options(source, SourceFlavor::Lua, strict_options())
        .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
}

fn write_source(label: &str, source: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "lua52-numeric-for-bound-{label}-{}.lua",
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

/// How many aligned `ldc` instructions load `value`. A proven local bound is
/// lowered to that constant, so the initialiser and the bound each contribute
/// one. Scanning on instruction boundaries avoids a `stloc` slot byte that
/// happens to look like an `ldc`.
fn ldc_count(program: &vm::CompiledProgram, value: f64) -> usize {
    let Some(index) = program
        .program
        .constants
        .iter()
        .position(|constant| constant == &Value::Float(value))
    else {
        return 0;
    };
    let index = u32::try_from(index).expect("constant index");
    let code = &program.program.code;
    let mut at = 0;
    let mut count = 0;
    while at < code.len() {
        let opcode = code[at];
        let len = match opcode {
            0x01 | 0x03 | 0x09 | 0x17 => 1,
            0x0f | 0x10 => 2,
            0x11 => 4,
            0x02 | 0x0b | 0x0c => 5,
            other => panic!("unknown opcode {other:#x} at {at} in {code:02x?}"),
        };
        if opcode == 0x02 {
            let loaded = u32::from_le_bytes(code[at + 1..at + 5].try_into().expect("ldc index"));
            if loaded == index {
                count += 1;
            }
        }
        at += len;
    }
    count
}

/// The bound expression's span, taken from the source bytes. The marker is
/// the comma that introduces the limit.
fn bound_span(source: &str, bound: &str) -> (usize, usize) {
    let marker = format!(", {bound} do");
    let at = source
        .find(&marker)
        .unwrap_or_else(|| panic!("missing bound marker {marker:?} in {source}"));
    let start = at + ", ".len();
    let end = start + bound.len();
    assert_eq!(&source[start..end], bound, "{source}");
    (start, end)
}

fn assert_bound_refused(label: &str, source: &str, bound: &str) {
    let (start, end) = bound_span(source, bound);
    let line = source[..start].matches('\n').count() + 1;
    let line_start = source[..start].rfind('\n').map_or(0, |index| index + 1);
    let column = start - line_start + 1;
    let diagnostic = format!(
        "Plan refusal at bytes {start}..{end} (line {line}, column {column}): \
         UnsupportedExpression {{ shape: \\\"{BOUND_SHAPE}\\\" }}"
    );
    let output = run_cli(label, source);
    let stdout = String::from_utf8(output.stdout).expect("cli stdout");
    let stderr = String::from_utf8(output.stderr).expect("cli stderr");
    assert_eq!(output.status.code(), Some(1), "{label}: {stderr}");
    assert!(stdout.is_empty(), "{label}: {stdout}");
    assert!(
        stderr.contains(&diagnostic),
        "{label}: expected {diagnostic}\n{stderr}"
    );
}

#[test]
fn proven_constant_locals_sum_through_the_public_cli() {
    assert_cli_stack("limit-local", LIMIT_LOCAL, "[Float(15.0)]");
    assert_cli_stack("start-local", START_LOCAL, "[Float(15.0)]");
    assert_cli_stack("both-locals", BOTH_LOCALS, "[Float(9.0)]");

    let limit = compile(LIMIT_LOCAL);
    assert_eq!(
        ldc_count(&limit, 5.0),
        2,
        "limit local was not lowered to its constant: {:02x?}",
        limit.program.code
    );
    let start = compile(START_LOCAL);
    assert_eq!(
        ldc_count(&start, 1.0),
        3,
        "start local was not lowered to its constant: {:02x?}",
        start.program.code
    );
    let both = compile(BOTH_LOCALS);
    assert_eq!(
        ldc_count(&both, 1.0),
        2,
        "start: {:02x?}",
        both.program.code
    );
    assert_eq!(
        ldc_count(&both, 5.0),
        2,
        "limit: {:02x?}",
        both.program.code
    );
}

#[test]
fn unproven_local_bounds_keep_the_bound_refusal() {
    let cases = [
        (
            "reassigned",
            "\
local n = 5
n = 4
local total = 0
for i = 1, n do total = total + i end
return total
",
            "n",
        ),
        (
            "shadowed",
            "\
local n = 5
local n = 1
local total = 0
for i = 1, n do total = total + i end
return total
",
            "n",
        ),
        (
            "float",
            "\
local n = 5.0
local total = 0
for i = 1, n do total = total + i end
return total
",
            "n",
        ),
        (
            "hexadecimal",
            "\
local n = 0x5
local total = 0
for i = 1, n do total = total + i end
return total
",
            "n",
        ),
        (
            "out-of-range",
            "\
local n = 40
local total = 0
for i = 1, n do total = total + i end
return total
",
            "n",
        ),
        (
            "expression",
            "\
local n = 5
local total = 0
for i = 1, n + 1 do total = total + i end
return total
",
            "n + 1",
        ),
    ];
    for (label, source, bound) in cases {
        assert_bound_refused(label, source, bound);
    }
}
