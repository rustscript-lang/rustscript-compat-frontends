//! Numeric-for steps beyond the literal `1` and `-1`.
//!
//! A canonical decimal integer step whose magnitude is 1..=32 is admitted
//! when the existing trip counter can prove the loop. Every other step
//! spelling keeps the original plan refusal on the step expression. Sources
//! that already used step `1` or `-1` keep the instruction bytes captured
//! before that gate was widened.

use std::path::PathBuf;
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{SourceFlavor, Value};

const STEP_SHAPE: &str = "numeric for step must be the literal 1 or -1";

const STEP_ONE: &str = "\
local total = 0
for i = 1, 3, 1 do total = total + i end
return total
";

const STEP_MINUS_ONE: &str = "\
local total = 0
for i = 3, 1, -1 do total = total + i end
return total
";

/// Instruction bytes of `STEP_ONE`, captured before non-unit steps were admitted.
const STEP_ONE_CODE: &[u8] = &[
    0x02, 0x00, 0x00, 0x00, 0x00, // ldc 0 ; Float(0.0)
    0x10, 0x00, // stloc 0
    0x02, 0x01, 0x00, 0x00, 0x00, // ldc 1 ; Float(1.0) start
    0x10, 0x01, // stloc 1
    0x02, 0x02, 0x00, 0x00, 0x00, // ldc 2 ; Float(3.0) limit
    0x0f, 0x01, // ldloc 1
    0x09, // clt
    0x17, // not
    0x0c, 0x36, 0x00, 0x00, 0x00, // brfalse 54
    0x0f, 0x01, // ldloc 1
    0x10, 0x02, // stloc 2
    0x0f, 0x00, // ldloc 0
    0x0f, 0x02, // ldloc 2
    0x03, // add
    0x10, 0x00, // stloc 0
    0x0f, 0x01, // ldloc 1
    0x02, 0x01, 0x00, 0x00, 0x00, // ldc 1 ; Float(1.0) step
    0x03, // add
    0x10, 0x01, // stloc 1
    0x0b, 0x0e, 0x00, 0x00, 0x00, // br 14
    0x02, 0x03, 0x00, 0x00, 0x00, // ldc 3 ; Null
    0x10, 0x02, // stloc 2
    0x0f, 0x00, // ldloc 0
    0x11, 0x00, 0x00, 0x01, // call 0 1
    0x02, 0x04, 0x00, 0x00, 0x00, // ldc 4 ; Null
    0x10, 0x00, // stloc 0
    0x01, // ret
];

/// Instruction bytes of `STEP_MINUS_ONE`, captured before non-unit steps were admitted.
const STEP_MINUS_ONE_CODE: &[u8] = &[
    0x02, 0x00, 0x00, 0x00, 0x00, // ldc 0 ; Float(0.0)
    0x10, 0x00, // stloc 0
    0x02, 0x01, 0x00, 0x00, 0x00, // ldc 1 ; Float(3.0) start
    0x10, 0x01, // stloc 1
    0x0f, 0x01, // ldloc 1
    0x02, 0x02, 0x00, 0x00, 0x00, // ldc 2 ; Float(1.0) limit
    0x09, // clt
    0x17, // not
    0x0c, 0x36, 0x00, 0x00, 0x00, // brfalse 54
    0x0f, 0x01, // ldloc 1
    0x10, 0x02, // stloc 2
    0x0f, 0x00, // ldloc 0
    0x0f, 0x02, // ldloc 2
    0x03, // add
    0x10, 0x00, // stloc 0
    0x0f, 0x01, // ldloc 1
    0x02, 0x03, 0x00, 0x00, 0x00, // ldc 3 ; Float(-1.0) step
    0x03, // add
    0x10, 0x01, // stloc 1
    0x0b, 0x0e, 0x00, 0x00, 0x00, // br 14
    0x02, 0x04, 0x00, 0x00, 0x00, // ldc 4 ; Null
    0x10, 0x02, // stloc 2
    0x0f, 0x00, // ldloc 0
    0x11, 0x00, 0x00, 0x01, // call 0 1
    0x02, 0x05, 0x00, 0x00, 0x00, // ldc 5 ; Null
    0x10, 0x00, // stloc 0
    0x01, // ret
];

fn strict_options() -> vm::CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn compile(source: &str) -> vm::CompiledProgram {
    vm::compile_source_with_flavor_and_options(source, SourceFlavor::Lua, strict_options())
        .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
}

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

/// The step expression's span, taken from the source bytes rather than a
/// hardcoded offset. The marker is the comma that introduces the step.
fn step_span(source: &str, step: &str) -> (usize, usize) {
    let marker = format!(", {step} do");
    let at = source
        .find(&marker)
        .unwrap_or_else(|| panic!("missing step marker {marker:?} in {source}"));
    let start = at + ", ".len();
    let end = start + step.len();
    assert_eq!(&source[start..end], step, "{source}");
    (start, end)
}

fn assert_step_refused(label: &str, source: &str, step: &str) {
    let (start, end) = step_span(source, step);
    let line = source[..start].matches('\n').count() + 1;
    let line_start = source[..start].rfind('\n').map_or(0, |index| index + 1);
    let column = start - line_start + 1;
    let diagnostic = format!(
        "Plan refusal at bytes {start}..{end} (line {line}, column {column}): \
         UnsupportedExpression {{ shape: \\\"{STEP_SHAPE}\\\" }}"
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
fn step_one_and_minus_one_keep_the_captured_instructions() {
    let up = compile(STEP_ONE);
    assert_eq!(
        up.program.code, STEP_ONE_CODE,
        "step 1 instructions changed: {:02x?}",
        up.program.code
    );
    assert_eq!(
        up.program.constants,
        vec![
            Value::Float(0.0),
            Value::Float(1.0),
            Value::Float(3.0),
            Value::Null,
            Value::Null,
        ]
    );

    let down = compile(STEP_MINUS_ONE);
    assert_eq!(
        down.program.code, STEP_MINUS_ONE_CODE,
        "step -1 instructions changed: {:02x?}",
        down.program.code
    );
    assert_eq!(
        down.program.constants,
        vec![
            Value::Float(0.0),
            Value::Float(3.0),
            Value::Float(1.0),
            Value::Float(-1.0),
            Value::Null,
            Value::Null,
        ]
    );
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

#[test]
fn unproven_steps_are_refused_at_plan_phase_on_the_step_span() {
    for (label, source, step) in [
        (
            "step-0",
            "local total = 0; for i = 1, 2, 0 do end; return total\n",
            "0",
        ),
        (
            "step-float",
            "local total = 0; for i = 1, 2, 2.5 do end; return total\n",
            "2.5",
        ),
        (
            "step-hex",
            "local total = 0; for i = 1, 2, 0x2 do end; return total\n",
            "0x2",
        ),
        (
            "step-name",
            "local k = 2; for i = 1, 5, k do end; return k\n",
            "k",
        ),
        (
            "step-expr",
            "local total = 0; for i = 1, 2, 1 + 1 do end; return total\n",
            "1 + 1",
        ),
        (
            "step-33",
            "local total = 0; for i = 1, 1, 33 do end; return total\n",
            "33",
        ),
    ] {
        assert_step_refused(label, source, step);
    }
}
