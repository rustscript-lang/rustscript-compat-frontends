//! While increments beyond the literal `+ 1`.
//!
//! A canonical decimal integer step in `1..=32` is admitted when its sign
//! moves the counter toward the `<` bound. Every other step spelling keeps
//! the original plan refusal, on a span derived from the source bytes.

use std::path::PathBuf;
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{SourceFlavor, Value};

const STEP_SHAPE: &str = "while increment must be counter + 1";

fn strict_options() -> vm::CompileSourceFileOptions {
    strict_lua_compile_options().expect("strict Lua catalog")
}

fn compile(source: &str) -> vm::CompiledProgram {
    vm::compile_source_with_flavor_and_options(source, SourceFlavor::Lua, strict_options())
        .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
}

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

/// Byte range of `offending` in `source`. The marker must occur once.
fn offending_span(source: &str, offending: &str) -> (usize, usize) {
    let start = source
        .find(offending)
        .unwrap_or_else(|| panic!("missing {offending:?} in {source}"));
    let end = start + offending.len();
    assert_eq!(&source[start..end], offending, "{source}");
    assert_eq!(
        source.rfind(offending),
        Some(start),
        "span marker {offending:?} is not unique in {source}"
    );
    (start, end)
}

fn assert_plan_refusal(label: &str, source: &str, marker: &str, span_text: &str, shape: &str) {
    let (marker_start, marker_end) = offending_span(source, marker);
    assert!(
        marker.ends_with(span_text),
        "{label}: marker {marker:?} must end with the refused span {span_text:?}"
    );
    let start = marker_end - span_text.len();
    let end = marker_end;
    assert_eq!(&source[start..end], span_text, "{label}");
    assert!(start >= marker_start, "{label}");
    let line = source[..start].matches('\n').count() + 1;
    let line_start = source[..start].rfind('\n').map_or(0, |index| index + 1);
    let column = start - line_start + 1;
    let diagnostic = format!(
        "Plan refusal at bytes {start}..{end} (line {line}, column {column}): \
         UnsupportedExpression {{ shape: \\\"{shape}\\\" }}"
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

/// Instruction bytes of `local n = 0; while n < 3 do n = n + 1 end; return n`.
/// The widening does not retarget emission, so this spelling keeps this code.
const UNIT_STEP_CODE: &[u8] = &[
    0x02, 0x00, 0x00, 0x00, 0x00, // ldc 0 ; Float(0.0)
    0x10, 0x00, // stloc 0
    0x0f, 0x00, // ldloc 0
    0x02, 0x01, 0x00, 0x00, 0x00, // ldc 1 ; Float(3.0)
    0x09, // clt
    0x0c, 0x23, 0x00, 0x00, 0x00, // brfalse 35
    0x0f, 0x00, // ldloc 0
    0x02, 0x02, 0x00, 0x00, 0x00, // ldc 2 ; Float(1.0)
    0x03, // add
    0x10, 0x00, // stloc 0
    0x0b, 0x07, 0x00, 0x00, 0x00, // br 7
    0x0f, 0x00, // ldloc 0
    0x11, 0x00, 0x00, 0x01, // call 0 1
    0x02, 0x03, 0x00, 0x00, 0x00, // ldc 3 ; Null
    0x10, 0x00, // stloc 0
    0x01, // ret
];

#[test]
fn unit_while_step_keeps_the_captured_instructions() {
    let source = "local n = 0\nwhile n < 3 do n = n + 1 end\nreturn n\n";
    let compiled = compile(source);
    assert_eq!(
        compiled.program.code, UNIT_STEP_CODE,
        "unit step instructions changed: {:02x?}",
        compiled.program.code
    );
    assert_eq!(
        compiled.program.constants,
        vec![
            Value::Float(0.0),
            Value::Float(3.0),
            Value::Float(1.0),
            Value::Null,
        ]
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
    assert_plan_refusal(
        "step-2-missing-key",
        &missing,
        "t[1]",
        "t[1]",
        "this key is missing at the read",
    );
}

#[test]
fn unproven_while_steps_are_refused_at_plan_phase_on_the_source_span() {
    let zero = "local n = 0\nwhile n < 3 do n = n + 0 end\nreturn n\n";
    let float = "local n = 0\nwhile n < 3 do n = n + 1.5 end\nreturn n\n";
    let hex = "local n = 0\nwhile n < 3 do n = n + 0x2 end\nreturn n\n";
    let variable = "local k = 2\nlocal n = 0\nwhile n < 7 do n = n + k end\nreturn n\n";
    let expression = "local n = 0\nwhile n < 7 do n = n + 1 + 1 end\nreturn n\n";
    let away = "local n = 0\nwhile n < 3 do n = n + -2 end\nreturn n\n";
    let not_increment = "local n = 3\nwhile n < 3 do n = n - 1 end\nreturn n\n";
    for (label, source, marker, span_text, shape) in [
        ("step-zero", zero, "n + 0", "0", STEP_SHAPE),
        ("step-float", float, "1.5", "1.5", STEP_SHAPE),
        ("step-hex", hex, "0x2", "0x2", "non-decimal number literal"),
        ("step-variable", variable, "n + k", "k", STEP_SHAPE),
        (
            "step-expression",
            expression,
            "n + 1 + 1",
            "n + 1 + 1",
            "binary chain with more than one operator",
        ),
        ("step-walks-away", away, "-2", "-2", STEP_SHAPE),
        (
            "step-not-increment",
            not_increment,
            "n - 1",
            "n - 1",
            STEP_SHAPE,
        ),
    ] {
        assert_plan_refusal(label, source, marker, span_text, shape);
    }
}
