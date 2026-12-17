//! Descending bounded while: `counter > limit` stepped down by a canonical integer.
//!
//! The ascending `<` form is untouched. A descending loop is admitted only when
//! the body subtracts a canonical non-zero integer in `1..=32` from the counter.
//! The trip count follows the same `0..=32` bound cap as the ascending proof.
//! An odd start overshoots the bound, the same way `n < 7` stepped by `+ 2`
//! halts at 8: `n = 5` with `- 2` halts at -1, not at the last positive value.

use std::path::PathBuf;
use std::process::Command;

const CONDITION_SHAPE: &str = "while condition must be counter < limit";
const STEP_SHAPE: &str = "while increment must be counter + 1";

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
    // Step 1 from 6 would write 5. Step 2 never does, so the read stays refused.
    let missing = written.replace("t[4]", "t[5]");
    assert_plan_refusal(
        "descend-step-2-missing-key",
        &missing,
        "t[5]",
        "t[5]",
        "this key is missing at the read",
    );
}

#[test]
fn unproven_descending_while_forms_are_refused_at_plan_phase_on_the_source_span() {
    let zero = "local n = 6\nwhile n > 0 do n = n - 0 end\nreturn n\n";
    let float = "local n = 6\nwhile n > 0 do n = n - 1.5 end\nreturn n\n";
    let hex = "local n = 6\nwhile n > 0 do n = n - 0x2 end\nreturn n\n";
    let variable = "local k = 2\nlocal n = 6\nwhile n > 0 do n = n - k end\nreturn n\n";
    let expression = "local n = 6\nwhile n > 0 do n = n - 1 - 1 end\nreturn n\n";
    let away = "local n = 6\nwhile n > 0 do n = n - -2 end\nreturn n\n";
    let adds = "local n = 6\nwhile n > 0 do n = n + 2 end\nreturn n\n";
    let greater_equal = "local n = 6\nwhile n >= 0 do n = n - 2 end\nreturn n\n";
    // Today's refusal: the condition span, and the `<` shape string. `<=` must
    // keep both; admitting `>` must not retarget this diagnostic.
    let less_equal = "local n = 0\nwhile n <= 3 do n = n + 1 end\nreturn n\n";
    for (label, source, marker, span_text, shape) in [
        ("decrement-zero", zero, "n - 0", "0", STEP_SHAPE),
        ("decrement-float", float, "1.5", "1.5", STEP_SHAPE),
        (
            "decrement-hex",
            hex,
            "0x2",
            "0x2",
            "non-decimal number literal",
        ),
        ("decrement-variable", variable, "n - k", "k", STEP_SHAPE),
        (
            "decrement-expression",
            expression,
            "n - 1 - 1",
            "n - 1 - 1",
            "binary chain with more than one operator",
        ),
        ("decrement-walks-away", away, "-2", "-2", STEP_SHAPE),
        ("descending-adds", adds, "n + 2", "n + 2", STEP_SHAPE),
        (
            "greater-or-equal",
            greater_equal,
            "n >= 0",
            "n >= 0",
            CONDITION_SHAPE,
        ),
        (
            "less-or-equal-keeps-today",
            less_equal,
            "n <= 3",
            "n <= 3",
            CONDITION_SHAPE,
        ),
    ] {
        assert_plan_refusal(label, source, marker, span_text, shape);
    }
}
