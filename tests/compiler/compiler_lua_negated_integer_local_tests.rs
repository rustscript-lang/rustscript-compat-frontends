//! A local initialised from one unary minus of a canonical decimal integer.
//!
//! `local n = -N` plans as the signed number when `N` is a canonical decimal
//! integer in `1..=2^53`. Uses of that local stay on the ordinary number-local
//! path: a return prints the signed value, and an in-range numeric-for start
//! is admitted by the existing bound proof. `-0`, a second minus, a float, a
//! hexadecimal token, a name, parentheses and arithmetic keep the plan refusal
//! on the offending expression.

use std::path::PathBuf;
use std::process::Command;

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{SourceFlavor, Value};

const REFUSED_SHAPE: &str = "non-table local initializer";
const BOUND_SHAPE: &str = "numeric for bound must be a finite decimal literal in -32..=32";

const RETURN_NEGATIVE: &str = "\
local n = -5
return n
";

const RETURN_POSITIVE: &str = "\
local n = 5
return n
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
        "lua52-negated-integer-local-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write negated-integer source");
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

fn expression_span(source: &str, offending: &str) -> (usize, usize, usize, usize) {
    assert_eq!(
        source.matches(offending).count(),
        1,
        "offending expression must occur once: {offending:?} in {source:?}"
    );
    let start = source.find(offending).expect("offending expression");
    let end = start + offending.len();
    let line = source[..start].matches('\n').count() + 1;
    let line_start = source[..start].rfind('\n').map_or(0, |index| index + 1);
    let column = start - line_start + 1;
    (start, end, line, column)
}

fn assert_initializer_refused(label: &str, source: &str, offending: &str) {
    let (start, end, line, column) = expression_span(source, offending);
    let diagnostic = format!(
        "Plan refusal at bytes {start}..{end} (line {line}, column {column}): \
         UnsupportedExpression {{ shape: \\\"{REFUSED_SHAPE}\\\" }}"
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

/// `return n` prints the signed number. The instruction stream matches the
/// positive number arm, so the local stays an ordinary scalar and the planned
/// value is the negation rather than a unary operator.
#[test]
fn negated_decimal_local_returns_the_signed_number() {
    assert_cli_stack("return-negative-five", RETURN_NEGATIVE, "[Float(-5.0)]");
    let positive = compile(RETURN_POSITIVE);
    let negative = compile(RETURN_NEGATIVE);
    assert_eq!(
        positive.program.code, negative.program.code,
        "a negated integer local must emit the ordinary number-local path"
    );
    let signed = positive
        .program
        .constants
        .iter()
        .map(|constant| match constant {
            Value::Float(value) if *value == 5.0 => Value::Float(-5.0),
            other => other.clone(),
        })
        .collect::<Vec<_>>();
    assert_eq!(negative.program.constants, signed);
}

/// The gate is `1..=2^53`, wider than the numeric-for bound window. A value
/// outside `-32..=32` is still a planned signed number on the scalar-local path.
#[test]
fn negated_decimal_local_admits_the_full_exact_integer_range() {
    assert_cli_stack(
        "return-beyond-for-window",
        "local n = -33\nreturn n\n",
        "[Float(-33.0)]",
    );
    assert_cli_stack(
        "return-exact-integer-limit",
        "local n = -9007199254740992\nreturn n\n",
        "[Float(-9007199254740992.0)]",
    );
}

/// The existing bound proof sees the planned negative number. A descending
/// loop from `-3` to `-5` is `-3 + -4 + -5`.
#[test]
fn negated_decimal_local_is_a_descending_for_start() {
    assert_cli_stack(
        "descending-start",
        "\
local n = -3
local total = 0
for i = n, -5, -1 do total = total + i end
return total
",
        "[Float(-12.0)]",
    );
}

/// Step `2` is the existing non-unit step proof. `-5 + -3 + -1`.
#[test]
fn negated_decimal_local_for_start_with_step_two_stays_admitted() {
    assert_cli_stack(
        "step-two-start",
        "\
local n = -5
local total = 0
for i = n, -1, 2 do total = total + i end
return total
",
        "[Float(-9.0)]",
    );
}

/// Outside the bound window the existing proof still refuses the use, not the
/// initialiser. Widening the local must not widen the bound proof.
#[test]
fn negated_decimal_beyond_the_for_window_keeps_the_bound_refusal() {
    let source = "\
local n = -33
local total = 0
for i = n, 1 do total = total + i end
return total
";
    let (marker, _, line, marker_column) = expression_span(source, "= n,");
    let start = marker + "= ".len();
    let end = start + 1;
    let column = marker_column + "= ".len();
    assert_eq!(&source[start..end], "n");
    let diagnostic = format!(
        "Plan refusal at bytes {start}..{end} (line {line}, column {column}): \
         UnsupportedExpression {{ shape: \\\"{BOUND_SHAPE}\\\" }}"
    );
    let output = run_cli("for-window", source);
    let stdout = String::from_utf8(output.stdout).expect("cli stdout");
    let stderr = String::from_utf8(output.stderr).expect("cli stderr");
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stdout.is_empty(), "{stdout}");
    assert!(
        stderr.contains(&diagnostic),
        "expected {diagnostic}\n{stderr}"
    );
}

#[test]
fn negated_decimal_local_refuses_the_six_non_canonical_spellings() {
    let cases = [
        ("double-negation", "local n = -(-5)\nreturn n\n", "-(-5)"),
        ("float", "local n = -1.5\nreturn n\n", "-1.5"),
        ("hexadecimal", "local n = -0x10\nreturn n\n", "-0x10"),
        ("variable", "local n = 1\nlocal m = -n\nreturn m\n", "-n"),
        ("parenthesised", "local n = -(5)\nreturn n\n", "-(5)"),
        ("arithmetic", "local n = -(1 + 2)\nreturn n\n", "-(1 + 2)"),
        ("negative-zero", "local n = -0\nreturn n\n", "-0"),
    ];
    for (label, source, offending) in cases {
        assert_initializer_refused(label, source, offending);
    }
}

/// `2^53 + 2` is an exact binary64 integer, so only the inclusive range check
/// refuses it. The span is still the unary expression.
#[test]
fn negated_decimal_above_the_exact_integer_limit_is_refused() {
    assert_initializer_refused(
        "above-exact-integer",
        "local n = -9007199254740994\nreturn n\n",
        "-9007199254740994",
    );
}

/// `2^53 + 1` rounds to `2^53` in binary64, so the range comparison admits the
/// magnitude and only the canonical re-render of the planned value refuses it.
/// This case pins that second guard rather than the range.
#[test]
fn negated_decimal_that_rounds_onto_the_limit_is_refused() {
    assert_initializer_refused(
        "rounds-onto-limit",
        "local n = -9007199254740993\nreturn n\n",
        "-9007199254740993",
    );
}
