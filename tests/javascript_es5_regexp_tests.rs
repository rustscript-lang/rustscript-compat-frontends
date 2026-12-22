//! Finite RegExp witnesses pinned to bellard/mquickjs `6d4d7eb6b99011d5aab6e88a9b99e8fd4d86c6e9`.
//! Default runs replay the pinned expectations against Compat. For live comparison,
//! build `mqjs` at that revision and run with its absolute path:
//! `REGEXP_MICRO_MQJS=/path/to/mqjs cargo test --locked --test javascript_es5_regexp_tests -- --nocapture`.

use std::{fmt::Write, path::Path, process::Command};

use pd_vm_compat_frontends::{
    JAVASCRIPT_ES5_PLUGIN, javascript_es5_cli_compile_options,
    javascript::cli::compile_javascript_es5_source,
};
use vm::{SourcePathError, Value, VmStatus};

type Point = (&'static str, bool);

/// The oracle binary must be the pinned bellard/mquickjs build, not merely an
/// arbitrary executable at an absolute path. The pinned checkout carries its
/// commit in `.git`; verify `HEAD` before trusting any live comparison.
const PINNED_MICRO_REVISION: &str = "6d4d7eb6b99011d5aab6e88a9b99e8fd4d86c6e9";

fn assert_pinned_mqjs(path: &Path) {
    assert!(
        path.is_absolute(),
        "REGEXP_MICRO_MQJS must be an absolute path"
    );
    let checkout = path
        .parent()
        .expect("REGEXP_MICRO_MQJS must live inside the pinned mquickjs checkout");
    let output = Command::new("git")
        .args([
            "-C",
            checkout.to_str().expect("mqjs path must be UTF-8"),
            "rev-parse",
            "HEAD",
        ])
        .output()
        .unwrap_or_else(|error| panic!("git rev-parse for pinned mqjs: {error}"));
    assert!(
        output.status.success(),
        "REGEXP_MICRO_MQJS checkout revision probe failed: status={}, stderr={:?}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let revision = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        revision.trim(),
        PINNED_MICRO_REVISION,
        "REGEXP_MICRO_MQJS must be built from pinned mquickjs revision {PINNED_MICRO_REVISION}"
    );
}

fn check_micro(script: &str, points: &[Point]) {
    let Some(mqjs) = std::env::var_os("REGEXP_MICRO_MQJS") else {
        return;
    };
    assert_pinned_mqjs(Path::new(&mqjs));
    // Indirect eval receives the original Script, including its completion
    // expression. Read the earlier globals from the straight-line batches
    // and the actual eval completion for the final observation.
    let argument = serde_json::to_string(script).expect("encode Script for Micro eval");
    let mut observer = format!("var microResult = (1, eval)({argument});");
    for (name, _) in &points[..points.len() - 1] {
        write!(observer, "print(typeof {name}, {name});").unwrap();
    }
    observer.push_str("print(typeof microResult, microResult);");
    let output = Command::new(mqjs)
        .args(["-e", &observer])
        .output()
        .unwrap_or_else(|error| panic!("{}: run mqjs: {error}", points[0].0));
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{}: Micro failed: status={}, stdout={:?}, stderr={:?}",
        points[0].0,
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = std::str::from_utf8(&output.stdout).expect("Micro output must be UTF-8");
    let lines: Vec<_> = stdout.lines().collect();
    assert_eq!(
        lines.len(),
        points.len(),
        "Micro observation count: {stdout:?}"
    );
    for ((name, expected), line) in points.iter().zip(lines) {
        assert_eq!(line, format!("boolean {expected}"), "Micro {name}");
        eprintln!("Micro {name}: {line}");
    }
}

fn check_compat(script: &str, points: &[Point]) {
    check_compat_at_fuel(script, points, 10_000_000);
}

/// Compat replay with an explicit fuel budget. The realm bootstrap and the
/// shared dispatch adapters dominate fuel, so a script with many oracle
/// points legitimately needs more than the default 10M; the budget stays a
/// finite run bound and every point must still reach `Halted`.
fn check_compat_at_fuel(script: &str, points: &[Point], fuel: u64) {
    let label = points[0].0;
    let mut machine = compile_javascript_es5_source(script)
        .unwrap_or_else(|error| panic!("{label}: unexpected Compat compile error: {error:?}"));
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(fuel);
    let status = machine
        .run()
        .unwrap_or_else(|error| panic!("{label}: Compat runtime error: {error:?}"));
    assert_eq!(status, VmStatus::Halted, "{label}: Compat did not halt");
    assert_eq!(
        (machine.aot_exec_count(), machine.jit_native_exec_count()),
        (0, 0),
        "{label}: expected interpreter execution"
    );
    // A single exception-capable completion can have a raw success marker.
    // It is never an observed guest Boolean.
    let stack = machine.stack();
    let stack = if points.len() == 1 && matches!(stack, [Value::Bool(true), Value::Map(_)]) {
        &stack[1..]
    } else {
        stack
    };
    assert_eq!(
        stack.len(),
        points.len(),
        "{label}: Compat stack: {stack:?}"
    );
    for ((name, expected), value) in points.iter().zip(stack) {
        let Value::Map(fields) = value else {
            panic!("{name}: expected boxed Compat completion: {value:?}");
        };
        assert_eq!(
            fields.get(&Value::string("tag")),
            Some(&Value::Int(2)),
            "Compat {name}: Boolean tag"
        );
        assert_eq!(
            fields.get(&Value::string("flag")),
            Some(&Value::Bool(*expected)),
            "Compat {name}: Boolean payload"
        );
        eprintln!("Compat {name}: boolean {expected}");
    }
}

fn shared(script: &str, points: &[Point]) {
    check_micro(script, points);
    check_compat(script, points);
}

fn shared_at_fuel(script: &str, points: &[Point], fuel: u64) {
    check_micro(script, points);
    check_compat_at_fuel(script, points, fuel);
}

fn differences(script: &str, points: &[(&'static str, bool, bool)]) {
    let mut micro = Vec::with_capacity(points.len());
    let mut compat = Vec::with_capacity(points.len());
    for &(name, reference, frontend) in points {
        assert_ne!(reference, frontend, "{name}: expected a distinct signature");
        micro.push((name, reference));
        compat.push((name, frontend));
    }
    check_micro(script, &micro);
    check_compat(script, &compat);
}

#[test]
fn fixed_micro_regexp_shared_literal_metadata() {
    shared(
        r#"
var r = /a/;
var p = Object.getPrototypeOf(r);
r.source === "a" && r.flags === ""
    && !r.hasOwnProperty("source") && !r.hasOwnProperty("flags")
    && p.hasOwnProperty("source") && p.hasOwnProperty("flags");
"#,
        &[("literal-metadata-inherited-from-prototype", true)],
    );
}

#[test]
fn fixed_micro_regexp_shared_metadata_receiver_brand() {
    shared(
        r#"
var p = Object.getPrototypeOf(/a/);
var sourceBrand = false, flagsBrand = false, foreignBrand = false;
try { p.source; } catch (sourceError) { sourceBrand = sourceError.name === "TypeError"; }
try { p.flags; } catch (flagsError) { flagsBrand = flagsError.name === "TypeError"; }
var foreign = Object.create(p);
try { foreign.source; } catch (foreignError) { foreignBrand = foreignError.name === "TypeError"; }
if (!sourceBrand) throw "source receiver brand";
if (!flagsBrand) throw "flags receiver brand";
if (!foreignBrand) throw "inherited receiver brand";
true;
"#,
        &[("metadata-receiver-brands", true)],
    );
}

#[test]
fn fixed_micro_regexp_shared_metadata_readonly() {
    shared(
        r#"
var r = /a/;
var sourceReadonly = false, flagsReadonly = false;
try { r.source = "changed"; } catch (sourceError) { sourceReadonly = sourceError.name === "TypeError"; }
try { r.flags = "g"; } catch (flagsError) { flagsReadonly = flagsError.name === "TypeError"; }
if (!sourceReadonly) throw "source write must throw TypeError";
if (!flagsReadonly) throw "flags write must throw TypeError";
if (r.source !== "a") throw "source changed after rejected write";
if (r.flags !== "") throw "flags changed after rejected write";
if (r.hasOwnProperty("source")) throw "source write created own row";
if (r.hasOwnProperty("flags")) throw "flags write created own row";
true;
"#,
        &[("metadata-readonly-in-non-strict-script", true)],
    );
}

#[test]
fn fixed_micro_regexp_shared_metadata_inherited_after_delete() {
    shared(
        r#"
var r = /a/;
var p = Object.getPrototypeOf(r);
if (!(delete r.source)) throw "delete inherited source";
if (!(delete r.flags)) throw "delete inherited flags";
var other = /a/;
Object.setPrototypeOf(other, p);
if (r.source !== "a") throw "source lost after delete";
if (r.flags !== "") throw "flags lost after delete";
if (other.source !== "a") throw "source through another branded receiver";
if (other.flags !== "") throw "flags through another branded receiver";
if (r.hasOwnProperty("source")) throw "source unexpectedly own";
if (r.hasOwnProperty("flags")) throw "flags unexpectedly own";
if (Object.keys(r).length !== 0) throw "own metadata enumeration";
if (r.test("xa") !== true) throw "existing test method changed";
true;
"#,
        &[("metadata-inherited-after-delete", true)],
    );
}

#[test]
fn fixed_micro_regexp_shared_test_inherited_from_prototype() {
    // One Script, same bytes on both sides. Only the target member is checked:
    // `test` is an actual own row of the private prototype and never an own row
    // of the instance, its function keeps one length, ordinary deletion of the
    // non-own key leaves the inherited method reachable, an own shadow created
    // by ordinary assignment can be deleted again to restore it, and neither
    // the prototype itself nor a plain object inheriting it may reach the
    // owner-branded call. The complete prototype key list, shared realm
    // identity and exec/constructor members stay out of this witness.
    shared(
        r#"
var r = /a/;
var p = Object.getPrototypeOf(r);
if (r.hasOwnProperty("test")) throw "instance owns test";
if (!p.hasOwnProperty("test")) throw "no inherited own test";
if (typeof r.test !== "function") throw "test is not a function";
if (r.test.length !== 1) throw "test length";
var f = r.test;
if (Object.keys(r).length !== 0) throw "instance keys";
var protoKeys = Object.keys(p);
var enumerable = false;
for (var i = 0; i < protoKeys.length; i++) { if (protoKeys[i] === "test") enumerable = true; }
if (!enumerable) throw "prototype test row is not enumerable";
if (!(delete r.test)) throw "delete non-own test";
if (r.test !== f) throw "method lost after delete";
if (r.test("xa") !== true) throw "inherited method call";
r.test = 7;
if (r.test !== 7) throw "own shadow";
if (!r.hasOwnProperty("test")) throw "shadow not own";
if (!(delete r.test)) throw "delete shadow";
if (r.test !== f) throw "shadow delete did not restore inherited method";
if (r.test("xa") !== true) throw "brand behavior after shadow delete";
var fake = Object.create(p);
var prototypeRejected = false;
var fakeRejected = false;
try { p.test("a"); } catch (prototypeError) { prototypeRejected = prototypeError.name === "TypeError"; }
try { fake.test("a"); } catch (fakeError) { fakeRejected = fakeError.name === "TypeError"; }
if (!prototypeRejected) throw "prototype receiver not rejected";
if (!fakeRejected) throw "fake receiver not rejected";
true;
"#,
        &[("test-inherited-from-prototype", true)],
    );
}

#[test]
fn fixed_micro_regexp_shared_test_results() {
    shared(
        r#"
var r = /a/;
var literalType = typeof r === "object";
literalType;
var methodType = typeof r.test === "function";
methodType;
var substringHit = r.test("xa");
substringHit;
var miss = r.test("xx");
miss;
var retryHit = r.test("xa");
retryHit;
"#,
        &[
            ("literalType", true),
            ("methodType", true),
            ("substringHit", true),
            ("miss", false),
            ("retryHit", true),
        ],
    );
}

#[test]
fn fixed_micro_regexp_shared_test_receiver_brand() {
    shared(
        r#"
var r = /a/;
var plain = { m: r.test };
var branded = false;
try { plain.m("a"); } catch (badReceiver) { branded = badReceiver.name === "TypeError"; }
branded && typeof plain.m === "function" && r.test("a") === true;
"#,
        &[("copied-test-rejects-plain-receiver", true)],
    );
}

#[test]
fn fixed_micro_regexp_shared_non_global_index() {
    // This witness started as a difference: the pinned reference published the
    // prototype `lastIndex` row and kept a non-global instance's state while the
    // frontend had no such surface. Both sides now agree, so the three points
    // are shared: the pair is an own prototype row, the instance owns nothing,
    // and `test` neither reads nor writes the state.
    shared(
        r#"
var r = /a/;
var p = Object.getPrototypeOf(r);
var metadataOnPrototype = p.hasOwnProperty("source") && p.hasOwnProperty("flags")
    && p.hasOwnProperty("lastIndex") && !r.hasOwnProperty("source")
    && !r.hasOwnProperty("flags") && !r.hasOwnProperty("lastIndex");
metadataOnPrototype;
var nonGlobalInitial = r.lastIndex === 0;
nonGlobalInitial;
var hit = r.test("xa");
var afterHit = r.lastIndex;
var miss = r.test("xx");
var nonGlobalUnchanged = hit === true && afterHit === 0 && miss === false && r.lastIndex === 0;
nonGlobalUnchanged;
"#,
        &[
            ("metadataOnPrototype", true),
            ("nonGlobalInitial", true),
            ("nonGlobalUnchanged", true),
        ],
    );
}

#[test]
fn fixed_micro_regexp_shared_non_global_prototype_receiver_brand() {
    // Started as a difference over `p.lastIndex`; the getter now brands its
    // receiver exactly like the metadata accessors. Reading the prototype
    // itself or a plain `Object.create(proto)` receiver keeps the managed
    // TypeError on both sides.
    shared(
        r#"
var p = Object.getPrototypeOf(/a/);
var sourceBrand = false;
var flagsBrand = false;
var indexBrand = false;
var foreignBrand = false;
try { p.source; } catch (badSource) { sourceBrand = badSource.name === "TypeError"; }
try { p.flags; } catch (badFlags) { flagsBrand = badFlags.name === "TypeError"; }
try { p.lastIndex; } catch (badIndex) { indexBrand = badIndex.name === "TypeError"; }
var foreign = Object.create(p);
try { foreign.lastIndex; } catch (badForeign) { foreignBrand = badForeign.name === "TypeError"; }
sourceBrand && flagsBrand && indexBrand && foreignBrand;
"#,
        &[("prototype-lastindex-rejects-unbranded-receiver", true)],
    );
}

#[test]
fn fixed_micro_regexp_difference_mixed_flags_source_refusal() {
    let script = r#"var r = /a/mig; r.flags === "gim";"#;
    check_micro(script, &[("mixed-flags-canonical-order", true)]);
    let Err(error) = compile_javascript_es5_source(script) else {
        panic!("mixed flags: expected Compat source refusal before guest execution");
    };
    assert!(
        matches!(
            error.downcast_ref::<SourcePathError>(),
            Some(SourcePathError::Source(_) | SourcePathError::SourceWithMap { .. })
        ) && error
            .to_string()
            .contains("unsupported JavaScript ES5 P0 primitive expression"),
        "mixed flags: expected Compat profile refusal, got {error:?}"
    );
    eprintln!("Compat mixed-flags: source refusal: {error}");
}

#[test]
fn fixed_micro_regexp_shared_global_state_machine() {
    shared(
        r#"
var r = /a/g;
var globalInitial = r.lastIndex === 0 && typeof r.lastIndex === "number";
globalInitial;
var callable = typeof r.test === "function";
var first = callable ? r.test("xa") : undefined;
var end = first === true && r.lastIndex === 2;
end;
var second = callable ? r.test("xa") : undefined;
var reset = second === false && r.lastIndex === 0;
reset;
var third = callable ? r.test("xa") : undefined;
var retry = third === true && r.lastIndex === 2;
retry;
var anchor = (r.lastIndex = 1, r.lastIndex);
var anchoredHit = callable ? r.test("aa") : undefined;
var anchored = anchor === 1 && anchoredHit === true && r.lastIndex === 2;
anchored;
"#,
        &[
            ("globalInitial", true),
            ("end", true),
            ("reset", true),
            ("retry", true),
            ("anchored", true),
        ],
    );
}

#[test]
fn fixed_micro_regexp_shared_global_metadata_accessor() {
    shared(
        r#"
var r = /a/g;
var p = Object.getPrototypeOf(r);
function attemptSource(target) { try { target.source = "b"; } catch (caught) { return caught.name === "TypeError"; } return false; }
function attemptFlags(target) { try { target.flags = "i"; } catch (caught) { return caught.name === "TypeError"; } return false; }
function attemptRead(target) { try { return target.lastIndex; } catch (caught) { return caught.name === "TypeError"; } return false; }
function attemptSourceRead(target) { try { return target.source; } catch (caught) { return caught.name === "TypeError"; } return false; }
function attemptFlagsRead(target) { try { return target.flags; } catch (caught) { return caught.name === "TypeError"; } return false; }
function attemptTest(target) { try { target.test("a"); } catch (caught) { return caught.name === "TypeError"; } return false; }
var metadata = r.source === "a" && r.flags === "g"
    && typeof r.lastIndex === "number" && r.lastIndex === 0;
metadata;
var own = !r.hasOwnProperty("lastIndex") && !r.hasOwnProperty("source")
    && !r.hasOwnProperty("flags") && !r.hasOwnProperty("test");
own;
var keys = Object.keys(r).length === 0;
keys;
var protoRows = p.hasOwnProperty("lastIndex") && p.hasOwnProperty("source")
    && p.hasOwnProperty("flags") && p.hasOwnProperty("test");
protoRows;
var written = (r.lastIndex = 2, r.lastIndex === 2 && !r.hasOwnProperty("lastIndex"));
written;
var deleted = (delete r.lastIndex) === true && r.lastIndex === 2
    && !r.hasOwnProperty("lastIndex");
deleted;
var metadataStable = attemptSource(r) === true && attemptFlags(r) === true
    && r.source === "a" && r.flags === "g";
metadataStable;
var pIndex = attemptRead(p) === true;
var pSource = attemptSourceRead(p) === true;
var pFlags = attemptFlagsRead(p) === true;
var pTest = attemptTest(p) === true;
var protoBrand = pIndex && pSource && pFlags && pTest;
protoBrand;
var fake = Object.create(p);
var fakeStaysPlain = attemptRead(fake) === true && !fake.hasOwnProperty("lastIndex");
fakeStaysPlain;
"#,
        &[
            ("metadata", true),
            ("own", true),
            ("keys", true),
            ("protoRows", true),
            ("written", true),
            ("deleted", true),
            ("metadataStable", true),
            ("protoBrand", true),
            ("fakeStaysPlain", true),
        ],
    );
}

#[test]
fn fixed_micro_regexp_shared_global_lastindex_conversions() {
    shared(
        r#"
var r = /a/g;
var c029 = (r.lastIndex = 2.9, r.lastIndex === 2 && 1 / r.lastIndex === 0.5);
c029;
var cNeg = (r.lastIndex = -2.9, r.lastIndex === -2 && 1 / r.lastIndex === -0.5);
cNeg;
var cNegZero = (r.lastIndex = -0, r.lastIndex === 0 && 1 / r.lastIndex === 1 / 0);
cNegZero;
var cNaN = (r.lastIndex = 0 / 0, r.lastIndex === 0);
cNaN;
var cPosInf = (r.lastIndex = 1 / 0, r.lastIndex === 0);
cPosInf;
var cNegInf = (r.lastIndex = -1 / 0, r.lastIndex === 0);
cNegInf;
var cString = (r.lastIndex = "2", r.lastIndex === 2);
cString;
var cBadString = (r.lastIndex = "x", r.lastIndex === 0);
cBadString;
var cTrue = (r.lastIndex = true, r.lastIndex === 1);
cTrue;
var cNull = (r.lastIndex = null, r.lastIndex === 0);
cNull;
var cUndefined = (r.lastIndex = undefined, r.lastIndex === 0);
cUndefined;
var cObject = (r.lastIndex = {}, r.lastIndex === 0);
cObject;
var cValueOf = (r.lastIndex = {valueOf: function() { return 7; }}, r.lastIndex === 7);
cValueOf;
var cWrapHigh = (r.lastIndex = 2147483648, r.lastIndex === -2147483648 && 1 / r.lastIndex < 0);
cWrapHigh;
var cWrapAll = (r.lastIndex = 4294967295, r.lastIndex === -1);
cWrapAll;
var cWrapZero = (r.lastIndex = 4294967296, r.lastIndex === 0);
cWrapZero;
var cWrapNeg = (r.lastIndex = -2147483649, r.lastIndex === 2147483647);
cWrapNeg;
"#,
        &[
            ("c029", true),
            ("cNeg", true),
            ("cNegZero", true),
            ("cNaN", true),
            ("cPosInf", true),
            ("cNegInf", true),
            ("cString", true),
            ("cBadString", true),
            ("cTrue", true),
            ("cNull", true),
            ("cUndefined", true),
            ("cObject", true),
            ("cValueOf", true),
            ("cWrapHigh", true),
            ("cWrapAll", true),
            ("cWrapZero", true),
            ("cWrapNeg", true),
        ],
    );
}

#[test]
fn fixed_micro_regexp_shared_global_lastindex_string_forms() {
    // The private global-lastIndex setter scans String primitives with the
    // binary/octal literal forms the pinned reference accepts there, while
    // keeping the whole-token rules of the decimal scanner: an empty prefix,
    // an invalid digit, or anything after the token is NaN and therefore 0.
    // `valueOf`/`toString` returning these Strings take the same path.
    shared(
        r#"
var r = /a/g;
var lowerBinary = (r.lastIndex = "0b11", r.lastIndex === 3);
lowerBinary;
var lowerOctal = (r.lastIndex = "0o17", r.lastIndex === 15);
lowerOctal;
var upperBinary = (r.lastIndex = "0B11", r.lastIndex === 3);
upperBinary;
var upperOctal = (r.lastIndex = "0O17", r.lastIndex === 15);
upperOctal;
var trimmedUpper = (r.lastIndex = "  0B11  ", r.lastIndex === 3);
trimmedUpper;
var binaryMiss = (r.lastIndex = "0B11", r.test("xa") === false);
binaryMiss;
var binaryReset = r.lastIndex === 0;
binaryReset;
var emptyPrefix = (r.lastIndex = "0b", r.lastIndex === 0);
emptyPrefix;
var binaryDigit = (r.lastIndex = "0b2", r.lastIndex === 0);
binaryDigit;
var octalDigit = (r.lastIndex = "0o19", r.lastIndex === 0);
octalDigit;
var trailingJunk = (r.lastIndex = "0b11x", r.lastIndex === 0);
trailingJunk;
var spacedJunk = (r.lastIndex = "0b11 junk", r.lastIndex === 0);
spacedJunk;
var hexToken = (r.lastIndex = " 0x1f ", r.lastIndex === 31);
hexToken;
var exponent = (r.lastIndex = "1e2", r.lastIndex === 100);
exponent;
var fraction = (r.lastIndex = ".5", r.lastIndex === 0);
fraction;
var trailingDot = (r.lastIndex = "5.", r.lastIndex === 5);
trailingDot;
var wrap = (r.lastIndex = "2147483648", r.lastIndex === -2147483648);
wrap;
var valueOfBinary = (r.lastIndex = {valueOf: function() { return "0B11"; }}, r.lastIndex === 3);
valueOfBinary;
var toStringOctal = (r.lastIndex = {valueOf: function() { return {}; }, toString: function() { return "0O17"; }}, r.lastIndex === 15);
toStringOctal;
var abruptJunk = (r.lastIndex = {valueOf: function() { return "0o17x"; }}, r.lastIndex === 0);
abruptJunk;
"#,
        &[
            ("lowerBinary", true),
            ("lowerOctal", true),
            ("upperBinary", true),
            ("upperOctal", true),
            ("trimmedUpper", true),
            ("binaryMiss", true),
            ("binaryReset", true),
            ("emptyPrefix", true),
            ("binaryDigit", true),
            ("octalDigit", true),
            ("trailingJunk", true),
            ("spacedJunk", true),
            ("hexToken", true),
            ("exponent", true),
            ("fraction", true),
            ("trailingDot", true),
            ("wrap", true),
            ("valueOfBinary", true),
            ("toStringOctal", true),
            ("abruptJunk", true),
        ],
    );
}

#[test]
fn fixed_micro_regexp_shared_global_lastindex_string_signed_radix() {
    // The fixed Micro `lastIndex` setter accepts an optional sign before the
    // `0x`/`0b`/`0o` forms (either prefix case) and trims only ASCII
    // whitespace around the whole token. The private whole-token mode inherits
    // that domain; `Number`/`parseInt`/`parseFloat` keep theirs.
    shared(
        r#"
var r = /a/g;
var signedHexNeg = (r.lastIndex = "-0x10", r.lastIndex === -16);
signedHexNeg;
var signedHexPos = (r.lastIndex = "+0x10", r.lastIndex === 16);
signedHexPos;
var signedBinaryNeg = (r.lastIndex = "-0b11", r.lastIndex === -3);
signedBinaryNeg;
var signedOctalPos = (r.lastIndex = "+0o17", r.lastIndex === 15);
signedOctalPos;
var signedUpperBinary = (r.lastIndex = "-0B11", r.lastIndex === -3);
signedUpperBinary;
var signedUpperOctal = (r.lastIndex = "-0O17", r.lastIndex === -15);
signedUpperOctal;
var signedTabTrim = (r.lastIndex = "\u00090B11\u000a", r.lastIndex === 3);
signedTabTrim;
"#,
        &[
            ("signedHexNeg", true),
            ("signedHexPos", true),
            ("signedBinaryNeg", true),
            ("signedOctalPos", true),
            ("signedUpperBinary", true),
            ("signedUpperOctal", true),
            ("signedTabTrim", true),
        ],
    );
}

#[test]
fn fixed_micro_regexp_shared_global_lastindex_string_micro_whitespace() {
    // The pinned reference trims only 0x09-0x0d and 0x20 on both sides of the
    // lastIndex String token. Zs characters and U+FEFF are residual units and
    // therefore make the whole conversion NaN, which the setter stores as 0.
    shared(
        r#"
var r = /a/g;
var plainAsciiTrim = (r.lastIndex = "\u0009 2 \u000a", r.lastIndex === 2);
plainAsciiTrim;
var nbspPrefix = (r.lastIndex = "\u00a02", r.lastIndex === 0);
nbspPrefix;
var bomPrefix = (r.lastIndex = "\ufeff2", r.lastIndex === 0);
bomPrefix;
var emSpacePrefix = (r.lastIndex = "\u20032", r.lastIndex === 0);
emSpacePrefix;
var ideographicPrefix = (r.lastIndex = "\u30002", r.lastIndex === 0);
ideographicPrefix;
var nbspSuffix = (r.lastIndex = "2\u00a0", r.lastIndex === 0);
nbspSuffix;
var nbspBoth = (r.lastIndex = "\u00a02\u00a0", r.lastIndex === 0);
nbspBoth;
"#,
        &[
            ("plainAsciiTrim", true),
            ("nbspPrefix", true),
            ("bomPrefix", true),
            ("emSpacePrefix", true),
            ("ideographicPrefix", true),
            ("nbspSuffix", true),
            ("nbspBoth", true),
        ],
    );
}

#[test]
fn fixed_micro_regexp_shared_global_lastindex_string_invalid_forms() {
    // Empty digit spans, sign-only tokens, a second sign, trailing units and
    // the negative-zero token all stay whole-token failures. `"-0"` stores a
    // positive zero in the fixed reference and in the private mode.
    shared(
        r#"
var r = /a/g;
var emptyBinaryPrefix = (r.lastIndex = "0b", r.lastIndex === 0);
emptyBinaryPrefix;
var emptyOctalPrefix = (r.lastIndex = "0o", r.lastIndex === 0);
emptyOctalPrefix;
var signedEmptyBinary = (r.lastIndex = "-0b", r.lastIndex === 0);
signedEmptyBinary;
var signedEmptyOctal = (r.lastIndex = "+0o", r.lastIndex === 0);
signedEmptyOctal;
var signPlusOnly = (r.lastIndex = "+", r.lastIndex === 0);
signPlusOnly;
var signMinusOnly = (r.lastIndex = "-", r.lastIndex === 0);
signMinusOnly;
var doubleSignPM = (r.lastIndex = "+-0b11", r.lastIndex === 0);
doubleSignPM;
var doubleSignMP = (r.lastIndex = "-+0b11", r.lastIndex === 0);
doubleSignMP;
var negativeZeroString = (r.lastIndex = "-0", r.lastIndex === 0 && 1 / r.lastIndex === 1 / 0);
negativeZeroString;
var signedBinaryTail = (r.lastIndex = "-0b11x", r.lastIndex === 0);
signedBinaryTail;
"#,
        &[
            ("emptyBinaryPrefix", true),
            ("emptyOctalPrefix", true),
            ("signedEmptyBinary", true),
            ("signedEmptyOctal", true),
            ("signPlusOnly", true),
            ("signMinusOnly", true),
            ("doubleSignPM", true),
            ("doubleSignMP", true),
            ("negativeZeroString", true),
            ("signedBinaryTail", true),
        ],
    );
}

#[test]
fn fixed_micro_regexp_shared_global_lastindex_string_long_radix() {
    // Literals and values from reference-observations-03. Every row is past
    // the i64 coefficient boundary and must round once to binary64 (ties-even)
    // before ToInt32: no i64 overflow, no saturation, no per-digit float drift.
    shared(
        r#"
var r = /a/g;
var b65RoundCarry = (r.lastIndex = "0b11111111111111111111111111111111111111111111111111111111111111111", r.lastIndex === 0);
b65RoundCarry;
var b70LowBits = (r.lastIndex = "0b1000000000000000000000000000000000000011111111111111100000000000000000", r.lastIndex === -131072);
b70LowBits;
var b68LowBits = (r.lastIndex = "0b10000000000000000000000000000000000000001001000110100000000000000000", r.lastIndex === 152698880);
b68LowBits;
var octalSame65 = (r.lastIndex = "0o3777777777777777777777", r.lastIndex === 0);
octalSame65;
var octalSame70 = (r.lastIndex = "0o100000000000037777400000", r.lastIndex === -131072);
octalSame70;
var octalSame68 = (r.lastIndex = "0o20000000000001106400000", r.lastIndex === 152698880);
octalSame68;
var octal65Plus = (r.lastIndex = "0o4000000000000000221505", r.lastIndex === 73728);
octal65Plus;
var octal70Plus = (r.lastIndex = "0o200000000000037777400000", r.lastIndex === 0);
octal70Plus;
var octal63Plus = (r.lastIndex = "0o1000000000000000000001", r.lastIndex === 0);
octal63Plus;
var signedOctal65 = (r.lastIndex = "-0o4000000000000000221505", r.lastIndex === -73728);
signedOctal65;
"#,
        &[
            ("b65RoundCarry", true),
            ("b70LowBits", true),
            ("b68LowBits", true),
            ("octalSame65", true),
            ("octalSame70", true),
            ("octalSame68", true),
            ("octal65Plus", true),
            ("octal70Plus", true),
            ("octal63Plus", true),
            ("signedOctal65", true),
        ],
    );
}

#[test]
fn fixed_micro_regexp_shared_global_setter_order_and_identity() {
    shared(
        r#"
var r = /a/g;
var box = {calls: 0, valueOf: function() { "use strict"; this.calls = this.calls + 1; return 3; }};
var seed = (r.lastIndex = box, 0);
var once = box.calls === 1 && r.lastIndex === 3;
once;
var w = {
    valueOfCalls: 0,
    toStringCalls: 0,
    valueOf: function() { "use strict"; this.valueOfCalls = this.valueOfCalls + 1; return {}; },
    toString: function() { "use strict"; this.toStringCalls = this.toStringCalls + 1; return "8"; }
};
var seed2 = (r.lastIndex = w, 0);
var fallback = w.valueOfCalls === 1 && w.toStringCalls === 1 && r.lastIndex === 8;
fallback;
function sameSet(target, value, marker) {
    try { target.lastIndex = value; } catch (caught) { return caught === marker; }
    return false;
}
var reset = (r.lastIndex = 3, 0);
var marker1 = {tag: 1};
var bad1 = {payload: marker1, valueOf: function() { "use strict"; throw this.payload; }};
var same1 = sameSet(r, bad1, marker1);
var abrupt1 = same1 === true && r.lastIndex === 3 && !r.hasOwnProperty("lastIndex");
abrupt1;
var marker2 = {tag: 2};
var bad2 = {
    payload: marker2,
    valueOf: function() { "use strict"; return {}; },
    toString: function() { "use strict"; throw this.payload; }
};
var same2 = sameSet(r, bad2, marker2);
var abrupt2 = same2 === true && r.lastIndex === 3;
abrupt2;
"#,
        &[
            ("once", true),
            ("fallback", true),
            ("abrupt1", true),
            ("abrupt2", true),
        ],
    );
}

#[test]
fn fixed_micro_regexp_shared_global_setter_fake_receiver() {
    shared(
        r#"
var r = /a/g;
var p = Object.getPrototypeOf(r);
function attemptSet(target, value) { try { target.lastIndex = value; } catch (caught) { return caught.name === "TypeError"; } return false; }
function sameSet(target, value, marker) { try { target.lastIndex = value; } catch (caught) { return caught === marker; } return false; }
var seed = (r.lastIndex = 3, 0);
var fake = Object.create(p);
var obj = {calls: 0, valueOf: function() { "use strict"; this.calls = this.calls + 1; return 5; }};
var fakeErr = attemptSet(fake, obj);
var fakeObject = obj.calls === 1 && fakeErr === true && r.lastIndex === 3 && !fake.hasOwnProperty("lastIndex");
fakeObject;
var fakePrim = attemptSet(fake, 5);
var fakePrimitive = fakePrim === true && r.lastIndex === 3 && !fake.hasOwnProperty("lastIndex");
fakePrimitive;
var obj2 = {calls: 0, valueOf: function() { "use strict"; this.calls = this.calls + 1; return 4; }};
var protoErr = attemptSet(p, obj2);
var protoConverted = obj2.calls === 1 && protoErr === true && r.lastIndex === 3;
protoConverted;
var marker = {tag: 3};
var bad = {payload: marker, valueOf: function() { "use strict"; throw this.payload; }};
var fakeAbrupt = sameSet(fake, bad, marker) === true && r.lastIndex === 3;
fakeAbrupt;
"#,
        &[
            ("fakeObject", true),
            ("fakePrimitive", true),
            ("protoConverted", true),
            ("fakeAbrupt", true),
        ],
    );
}

#[test]
fn compat_regexp_global_test_adapter_marker_mismatch_is_guest_error() {
    // A non-global accessor borrowed onto a real `/a/g` receiver has three
    // environment entries and the global receiver marker: neither adapter arm
    // may be entered, and the guest must see the managed TypeError rather than
    // a fatal entry-3 decode. The pinned reference does not express this
    // descriptor path, so this witnesses the Compat adapter contract only.
    check_compat(
        r#"
var r = /a/g;
var nongProto = Object.getPrototypeOf(/a/);
var borrowed = Object.getOwnPropertyDescriptor(nongProto, "source").get;
var before = r.lastIndex;
r.borrowedGetter = borrowed;
var rejected = false;
try { r.borrowedGetter(); } catch (caught) { rejected = caught.name === "TypeError"; }
var stable = rejected === true && r.lastIndex === before && !r.hasOwnProperty("lastIndex");
stable;
"#,
        &[("mismatched-nong-accessor-on-global-receiver", true)],
    );
}

#[test]
fn fixed_micro_regexp_shared_global_test_once_and_abrupt() {
    shared(
        r#"
var r = /a/g;
function makeArg(box) { box.calls = box.calls + 1; return "xa"; }
var box = {calls: 0};
var hit = r.test(makeArg(box));
var evaluated = box.calls === 1 && hit === true && r.lastIndex === 2;
evaluated;
function sameCall(target, holder, marker) {
    try { target.test(holder.fn()); } catch (caught) { return caught === marker; }
    return false;
}
var reset = (r.lastIndex = 0, 0);
var marker = {tag: 4};
var holder = {payload: marker, fn: function() { "use strict"; throw this.payload; }};
var abrupt = sameCall(r, holder, marker) === true && r.lastIndex === 0;
abrupt;
"#,
        &[("evaluated", true), ("abrupt", true)],
    );
}

#[test]
fn fixed_micro_regexp_shared_global_utf16_positions() {
    shared(
        r#"
var r = /a/g;
var astral = (r.test("\uD83D\uDE00a") === true && r.lastIndex === 3);
astral;
var astralAgain = (r.test("\uD83D\uDE00a") === false && r.lastIndex === 0);
astralAgain;
var r2 = /a/g;
var firstAtOne = (r2.test("a\uD83D\uDE00a") === true && r2.lastIndex === 1);
firstAtOne;
var secondAtFour = (r2.test("a\uD83D\uDE00a") === true && r2.lastIndex === 4);
secondAtFour;
var loneHigh = (r.lastIndex = 0, r.test("\uD83Da") === true && r.lastIndex === 2);
loneHigh;
var loneLow = (r.lastIndex = 0, r.test("\uDE00a") === true && r.lastIndex === 2);
loneLow;
var beyond = (r.lastIndex = 5, r.test("xa") === false && r.lastIndex === 0);
beyond;
var atLength = (r.lastIndex = 2, r.test("xa") === false && r.lastIndex === 0);
atLength;
var emptiness = (r.lastIndex = 0, r.test("") === false && r.lastIndex === 0);
emptiness;
var emptyAtOne = (r.lastIndex = 1, r.test("") === false && r.lastIndex === 0);
emptyAtOne;
"#,
        &[
            ("astral", true),
            ("astralAgain", true),
            ("firstAtOne", true),
            ("secondAtFour", true),
            ("loneHigh", true),
            ("loneLow", true),
            ("beyond", true),
            ("atLength", true),
            ("emptiness", true),
            ("emptyAtOne", true),
        ],
    );
}

#[test]
fn fixed_micro_regexp_shared_global_literal_only_inside_function() {
    // The global literal appears only in a function body: the realm reservation
    // must still see it and append the two private helpers, so this witnesses
    // the admission gate rather than a hidden top-level literal.
    shared(
        r#"
function build() { return /a/g; }
var r = build();
var shape = typeof r.test === "function" && r.source === "a" && r.flags === "g"
    && r.lastIndex === 0;
shape;
var hit = r.test("xa");
var stateCarried = hit === true && r.lastIndex === 2;
stateCarried;
"#,
        &[("shape", true), ("stateCarried", true)],
    );
}

#[test]
fn fixed_micro_regexp_difference_global_lastindex_string_scope() {
    // Signed radix tokens moved to the shared `lastIndex` group once the
    // private mode 3 followed the pinned reference. The remaining pinned
    // difference is `Number("0b11")`: mode 0 keeps its existing String domain,
    // while the fixed reference ToNumber accepts the binary literal.
    differences(
        r#"
var numberStringBinary = Number("0b11") === 3;
numberStringBinary;
"#,
        &[("numberStringBinary", true, false)],
    );
}

#[test]
fn fixed_micro_regexp_shared_global_nested_literal_and_extreme_start() {
    // The global literal is nested two function bodies deep and the admitted
    // start extremes stay inside the guest Int32 domain: the largest positive
    // start is past a two-unit subject, and the smallest negative start clamps
    // to zero before the kernel scan.
    shared(
        r#"
function outer() { return function() { return /a/g; }; }
var r = outer()();
var nestedShape = r.source === "a" && r.flags === "g" && r.lastIndex === 0;
nestedShape;
var bigStartMiss = (r.lastIndex = 2147483647, r.test("xa") === false);
bigStartMiss;
var bigStartReset = r.lastIndex === 0;
bigStartReset;
var negStartHit = (r.lastIndex = -2147483648, r.test("xa") === true);
negStartHit;
var negStartEnd = r.lastIndex === 2;
negStartEnd;
"#,
        &[
            ("nestedShape", true),
            ("bigStartMiss", true),
            ("bigStartReset", true),
            ("negStartHit", true),
            ("negStartEnd", true),
        ],
    );
}

#[test]
fn fixed_micro_regexp_shared_global_search_state() {
    // Global `search` is shared behavior: it starts at UTF-16 index zero
    // whatever the preset `lastIndex`, a hit preserves the state exactly,
    // and a miss resets the private cell to zero. The state is read back
    // immediately after each call.
    shared(
        r#"
var r = /a/g;
var preset = (r.lastIndex = 2, 0);
var found = "xa".search(r);
var hitKeeps = found === 1 && r.lastIndex === 2;
hitKeeps;
var missed = "xb".search(r);
var missResets = missed === -1 && r.lastIndex === 0;
missResets;
"#,
        &[("hitKeeps", true), ("missResets", true)],
    );
}

#[test]
fn fixed_micro_regexp_difference_global_match_domain() {
    // Global match is shared with the pinned Micro reference: the admitted
    // `/a/g` value answers the one-element array and clears lastIndex.
    shared(
        r#"
var r = /a/g;
function domain(regexObject) {
    try {
        var matched = "xa".match(regexObject);
        return matched !== null && matched.length === 1 && regexObject.lastIndex === 0;
    } catch (caughtMatch) {
        return false;
    }
}
var works = domain(r);
works;
"#,
        &[("global-match-domain", true)],
    );
}

#[test]
fn fixed_micro_regexp_shared_non_global_lastindex_state() {
    // The admitted `/a/` value publishes the public `lastIndex` accessor pair on
    // its private prototype. The private state starts at zero, accepts writes,
    // and is never read or written by `test`: the non-global search always
    // starts at zero, so a written value survives a success and a failure.
    // Deleting the inherited key succeeds and keeps the state.
    shared(
        r#"
var r = /a/;
var initial = r.lastIndex === 0 && typeof r.lastIndex === "number";
initial;
var written = (r.lastIndex = 7, r.lastIndex === 7 && !r.hasOwnProperty("lastIndex"));
written;
var hitKeeps = r.test("xa") === true && r.lastIndex === 7;
hitKeeps;
var missKeeps = r.test("xx") === false && r.lastIndex === 7;
missKeeps;
var anchored = (r.lastIndex = 1, r.test("aa") === true && r.lastIndex === 1);
anchored;
var deleted = (delete r.lastIndex) === true && r.lastIndex === 1
    && !r.hasOwnProperty("lastIndex") && Object.keys(r).length === 0;
deleted;
"#,
        &[
            ("initial", true),
            ("written", true),
            ("hitKeeps", true),
            ("missKeeps", true),
            ("anchored", true),
            ("deleted", true),
        ],
    );
}

#[test]
fn fixed_micro_regexp_shared_non_global_lastindex_conversions() {
    // Same conversion domain as the global setter: numeric-hint DefaultValue for
    // Objects, the bounded ToNumber for primitives, then ToInt32. The state is
    // a private int32 cell, so wrapping, `-0`, NaN and the infinities all land
    // on the documented values.
    shared(
        r#"
var r = /a/;
var c029 = (r.lastIndex = 2.9, r.lastIndex === 2 && 1 / r.lastIndex === 0.5);
c029;
var cNeg = (r.lastIndex = -2.9, r.lastIndex === -2 && 1 / r.lastIndex === -0.5);
cNeg;
var cNegZero = (r.lastIndex = -0, r.lastIndex === 0 && 1 / r.lastIndex === 1 / 0);
cNegZero;
var cNaN = (r.lastIndex = 0 / 0, r.lastIndex === 0);
cNaN;
var cPosInf = (r.lastIndex = 1 / 0, r.lastIndex === 0);
cPosInf;
var cNegInf = (r.lastIndex = -1 / 0, r.lastIndex === 0);
cNegInf;
var cString = (r.lastIndex = "2", r.lastIndex === 2);
cString;
var cBadString = (r.lastIndex = "x", r.lastIndex === 0);
cBadString;
var cTrue = (r.lastIndex = true, r.lastIndex === 1);
cTrue;
var cNull = (r.lastIndex = null, r.lastIndex === 0);
cNull;
var cUndefined = (r.lastIndex = undefined, r.lastIndex === 0);
cUndefined;
var cObject = (r.lastIndex = {}, r.lastIndex === 0);
cObject;
var cValueOf = (r.lastIndex = {valueOf: function() { return 7; }}, r.lastIndex === 7);
cValueOf;
var cWrapHigh = (r.lastIndex = 2147483648, r.lastIndex === -2147483648 && 1 / r.lastIndex < 0);
cWrapHigh;
var cWrapAll = (r.lastIndex = 4294967295, r.lastIndex === -1);
cWrapAll;
var cWrapZero = (r.lastIndex = 4294967296, r.lastIndex === 0);
cWrapZero;
var cWrapNeg = (r.lastIndex = -2147483649, r.lastIndex === 2147483647);
cWrapNeg;
"#,
        &[
            ("c029", true),
            ("cNeg", true),
            ("cNegZero", true),
            ("cNaN", true),
            ("cPosInf", true),
            ("cNegInf", true),
            ("cString", true),
            ("cBadString", true),
            ("cTrue", true),
            ("cNull", true),
            ("cUndefined", true),
            ("cObject", true),
            ("cValueOf", true),
            ("cWrapHigh", true),
            ("cWrapAll", true),
            ("cWrapZero", true),
            ("cWrapNeg", true),
        ],
    );
}

#[test]
fn fixed_micro_regexp_shared_non_global_setter_order_and_identity() {
    // Exactly one conversion (`valueOf`, then `toString` once), and a throwing
    // conversion propagates its original value with the state untouched. The
    // accessor never creates an own row on the instance.
    shared(
        r#"
var r = /a/;
var box = {calls: 0, valueOf: function() { "use strict"; this.calls = this.calls + 1; return 3; }};
var seed = (r.lastIndex = box, 0);
var once = box.calls === 1 && r.lastIndex === 3;
once;
var w = {
    valueOfCalls: 0,
    toStringCalls: 0,
    valueOf: function() { "use strict"; this.valueOfCalls = this.valueOfCalls + 1; return {}; },
    toString: function() { "use strict"; this.toStringCalls = this.toStringCalls + 1; return "8"; }
};
var seed2 = (r.lastIndex = w, 0);
var fallback = w.valueOfCalls === 1 && w.toStringCalls === 1 && r.lastIndex === 8;
fallback;
function sameSet(target, value, marker) {
    try { target.lastIndex = value; } catch (caught) { return caught === marker; }
    return false;
}
var reset = (r.lastIndex = 3, 0);
var marker1 = {tag: 1};
var bad1 = {payload: marker1, valueOf: function() { "use strict"; throw this.payload; }};
var same1 = sameSet(r, bad1, marker1);
var abrupt1 = same1 === true && r.lastIndex === 3 && !r.hasOwnProperty("lastIndex");
abrupt1;
var marker2 = {tag: 2};
var bad2 = {
    payload: marker2,
    valueOf: function() { "use strict"; return {}; },
    toString: function() { "use strict"; throw this.payload; }
};
var same2 = sameSet(r, bad2, marker2);
var abrupt2 = same2 === true && r.lastIndex === 3;
abrupt2;
"#,
        &[
            ("once", true),
            ("fallback", true),
            ("abrupt1", true),
            ("abrupt2", true),
        ],
    );
}

#[test]
fn fixed_micro_regexp_shared_non_global_setter_fake_receiver() {
    // A plain `Object.create(proto)` receiver and the prototype itself reach the
    // inherited setter only after its conversion, and both keep the managed
    // TypeError without creating an own row or changing the real instance.
    shared(
        r#"
var r = /a/;
var p = Object.getPrototypeOf(r);
function attemptSet(target, value) { try { target.lastIndex = value; } catch (caught) { return caught.name === "TypeError"; } return false; }
function sameSet(target, value, marker) { try { target.lastIndex = value; } catch (caught) { return caught === marker; } return false; }
var seed = (r.lastIndex = 3, 0);
var fake = Object.create(p);
var obj = {calls: 0, valueOf: function() { "use strict"; this.calls = this.calls + 1; return 5; }};
var fakeErr = attemptSet(fake, obj);
var fakeObject = obj.calls === 1 && fakeErr === true && r.lastIndex === 3 && !fake.hasOwnProperty("lastIndex");
fakeObject;
var fakePrim = attemptSet(fake, 5);
var fakePrimitive = fakePrim === true && r.lastIndex === 3 && !fake.hasOwnProperty("lastIndex");
fakePrimitive;
var obj2 = {calls: 0, valueOf: function() { "use strict"; this.calls = this.calls + 1; return 4; }};
var protoErr = attemptSet(p, obj2);
var protoConverted = obj2.calls === 1 && protoErr === true && r.lastIndex === 3;
protoConverted;
var marker = {tag: 3};
var bad = {payload: marker, valueOf: function() { "use strict"; throw this.payload; }};
var fakeAbrupt = sameSet(fake, bad, marker) === true && r.lastIndex === 3;
fakeAbrupt;
"#,
        &[
            ("fakeObject", true),
            ("fakePrimitive", true),
            ("protoConverted", true),
            ("fakeAbrupt", true),
        ],
    );
}

#[test]
fn fixed_micro_regexp_shared_non_global_lastindex_metadata() {
    // Prototype row order is `lastIndex`, `source`, `flags`, then `test`; the
    // instance owns nothing and `delete` of the inherited key keeps the state.
    // The complete prototype key list, shared realm identity and prototype
    // rebinding stay out of this witness.
    shared(
        r#"
var r = /a/;
var p = Object.getPrototypeOf(r);
var indexOnPrototype = p.hasOwnProperty("lastIndex") && !r.hasOwnProperty("lastIndex")
    && !r.hasOwnProperty("source") && !r.hasOwnProperty("flags") && !r.hasOwnProperty("test");
indexOnPrototype;
var emptyKeys = Object.keys(r).length === 0;
emptyKeys;
var protoKeys = Object.keys(p);
var rowOrder = protoKeys.length >= 3 && protoKeys[0] === "lastIndex"
    && protoKeys[1] === "source" && protoKeys[2] === "flags";
rowOrder;
var seeded = (r.lastIndex = 4, 0);
var deleted = (delete r.lastIndex) === true && r.lastIndex === 4 && !r.hasOwnProperty("lastIndex");
deleted;
var metadata = r.source === "a" && r.flags === "" && deleted === true;
metadata;
"#,
        &[
            ("indexOnPrototype", true),
            ("emptyKeys", true),
            ("rowOrder", true),
            ("deleted", true),
            ("metadata", true),
        ],
    );
}

#[test]
fn fixed_micro_regexp_shared_non_global_test_row_is_enumerable() {
    // `test` stays an own, enumerable data row of the private prototype after
    // the `lastIndex` pair moves in front of it. Membership is scanned instead
    // of asserting the complete prototype table or its length, because the
    // pinned reference keeps members this frontend does not model. The loop
    // makes the Script an iteration-enhanced completion, so this witness keeps
    // one observable point.
    shared(
        r#"
var r = /a/;
var p = Object.getPrototypeOf(r);
var keys = Object.keys(p);
var enumerable = false;
for (var i = 0; i < keys.length; i++) { if (keys[i] === "test") enumerable = true; }
enumerable === true && r.test("xa") === true && p.hasOwnProperty("test") && !r.hasOwnProperty("test");
"#,
        &[("test-row-enumerable", true)],
    );
}

#[test]
fn fixed_micro_regexp_shared_non_global_index_isolated_by_prototype() {
    // A second branded instance rebound to the first instance's private
    // prototype reads and writes its own private `lastIndex` cell; the first
    // instance keeps its own state. The rebinding is a `var` statement, so only
    // the final expression is an observable completion.
    shared(
        r#"
var r = /a/;
var p = Object.getPrototypeOf(r);
var seeded = (r.lastIndex = 4, 0);
var other = /a/;
var rebound = (Object.setPrototypeOf(other, p), other);
var otherSeeded = (other.lastIndex = 5, other.lastIndex === 5);
otherSeeded === true && r.lastIndex === 4 && other.source === "a" && r.source === "a";
"#,
        &[("second-instance-own-cell", true)],
    );
}

#[test]
fn fixed_micro_regexp_shared_non_global_literal_only_inside_function() {
    // The non-global literal appears only inside function bodies: the coarse
    // feature marker must still force the body walk so the realm reserves the
    // shared setter before it is closed. One- and two-level anonymous returns
    // are both covered; no top-level literal hides the gate.
    shared(
        r#"
function build() { return /a/; }
var r = build();
var shape = r.source === "a" && r.flags === "" && r.lastIndex === 0
    && typeof r.test === "function";
shape;
var state = (r.lastIndex = 6, r.lastIndex === 6);
state;
var hitKeeps = r.test("xa") === true && r.lastIndex === 6;
hitKeeps;
var deleted = (delete r.lastIndex) === true && r.lastIndex === 6;
deleted;
var oneLevel = (function() { return /a/; })();
var oneLevelOk = oneLevel.lastIndex === 0 && oneLevel.test("xa") === true && oneLevel.lastIndex === 0;
oneLevelOk;
function outer() { return function() { return /a/; }; }
var twoLevels = outer()();
var twoLevelsOk = twoLevels.source === "a" && twoLevels.lastIndex === 0
    && (twoLevels.lastIndex = 2, twoLevels.lastIndex === 2);
twoLevelsOk;
"#,
        &[
            ("shape", true),
            ("state", true),
            ("hitKeeps", true),
            ("deleted", true),
            ("oneLevelOk", true),
            ("twoLevelsOk", true),
        ],
    );
}

#[test]
fn fixed_micro_regexp_shared_non_global_and_global_mixed() {
    // One realm that admits both shapes keeps the two private helpers apart:
    // each instance carries its own marker, and neither accessor reads the
    // other instance's state.
    shared(
        r#"
var n = /a/;
var g = /a/g;
var nongShape = n.lastIndex === 0 && n.source === "a" && n.flags === "";
nongShape;
var globalShape = g.lastIndex === 0 && g.flags === "g";
globalShape;
var nongState = (n.lastIndex = 3, n.lastIndex === 3);
nongState;
var globalState = (g.lastIndex = 0, g.test("xa") === true && g.lastIndex === 2);
globalState;
var isolated = n.lastIndex === 3 && !n.hasOwnProperty("lastIndex") && !g.hasOwnProperty("lastIndex");
isolated;
"#,
        &[
            ("nongShape", true),
            ("globalShape", true),
            ("nongState", true),
            ("globalState", true),
            ("isolated", true),
        ],
    );
}

#[test]
fn fixed_micro_regexp_shared_non_global_lastindex_argument_once_and_abrupt() {
    // The assigned expression is evaluated once, an abrupt right-hand side
    // never reaches the setter, and reading the state invokes no conversion
    // callback.
    shared(
        r#"
var r = /a/;
var box = {calls: 0};
function makeValue(holder) { holder.calls = holder.calls + 1; return 9; }
var seeded = r.lastIndex = makeValue(box);
var once = box.calls === 1 && r.lastIndex === 9;
once;
var marker = {tag: 9};
var holder = {payload: marker, fail: function() { "use strict"; throw this.payload; }};
function abruptSet(target, source, expected) {
    try { target.lastIndex = source.fail(); } catch (caught) { return caught === expected; }
    return false;
}
var abrupt = abruptSet(r, holder, marker) === true && r.lastIndex === 9;
abrupt;
var probe = {calls: 0, valueOf: function() { "use strict"; this.calls = this.calls + 1; return 1; }};
var readOnly = (probe.calls = 0, r.lastIndex === 9 && probe.calls === 0 && typeof r.lastIndex === "number");
readOnly;
"#,
        &[("once", true), ("abrupt", true), ("readOnly", true)],
    );
}

#[test]
fn compat_regexp_non_global_lastindex_marker_mismatch_is_guest_error() {
    // Borrowing the non-global setter onto a real `/a/g` receiver and the global
    // setter onto a real `/a/` receiver keeps the managed TypeError: the private
    // marker selects the shape and is never a substitute for the brand. The
    // conversion still runs first, so its callback is observable, and neither
    // instance changes state. The pinned reference has no descriptor surface for
    // this path, so this witnesses the Compat adapter contract only. Every
    // throwing probe lives in a nested function, so the Script keeps one
    // observable completion.
    check_compat(
        r#"
var nong = /a/;
var global = /a/g;
var nongProto = Object.getPrototypeOf(nong);
var globalProto = Object.getPrototypeOf(global);
var nongSetter = Object.getOwnPropertyDescriptor(nongProto, "lastIndex").set;
var globalSetter = Object.getOwnPropertyDescriptor(globalProto, "lastIndex").set;
var seedNong = (nong.lastIndex = 6, nong);
var seedGlobal = (global.lastIndex = 3, global);
var borrowedNong = (global.borrowed = nongSetter, global);
var borrowedGlobal = (nong.borrowed = globalSetter, nong);
function attempt(target, value) {
    try { target.borrowed(value); } catch (caught) { return caught.name === "TypeError"; }
    return false;
}
var box = {calls: 0, valueOf: function() { "use strict"; this.calls = this.calls + 1; return 1; }};
var box2 = {calls: 0, valueOf: function() { "use strict"; this.calls = this.calls + 1; return 2; }};
var rejectedNong = attempt(global, box);
var rejectedGlobal = attempt(nong, box2);
var bothDirections = rejectedNong === true && rejectedGlobal === true
    && box.calls === 1 && box2.calls === 1
    && global.lastIndex === 3 && nong.lastIndex === 6
    && !global.hasOwnProperty("lastIndex") && !nong.hasOwnProperty("lastIndex");
bothDirections;
"#,
        &[("both-directions-marker-mismatch", true)],
    );
}

#[test]
fn fixed_micro_regexp_shared_non_global_search_match_ignore_state() {
    // `String.prototype.search`/`match` keep their non-global marker-zero
    // domain: the admitted `/a/` value is accepted even with a written
    // `lastIndex`, the first match is still found from zero, and neither the
    // search nor the match reads or rewrites the private state.
    shared(
        r#"
var r = /a/;
var seeded = (r.lastIndex = 7, 0);
var found = "xa".search(r);
var direct = "xa".match(r);
var ignoreState = found === 1 && direct !== null && direct.length === 1
    && direct[0] === "a" && r.lastIndex === 7;
ignoreState;
"#,
        &[("ignoreState", true)],
    );
}

#[test]
fn fixed_micro_regexp_shared_global_test_present() {
    shared(
        r#"
var r = /a/g;
var present = typeof r.test === "function" && typeof r.lastIndex === "number";
present;
var hit = r.test("xa");
var carried = hit === true && r.lastIndex === 2;
carried;
"#,
        &[("present", true), ("carried", true)],
    );
}

// ---- Complete limited `/a/` and `/a/g` exec. The two shape scripts are the
// ---- exact bytes of the admitted c169 RED anchors (`baseline-01/sources/
// ---- guest-c-exec-*`); they are reused verbatim for the GREEN proof.

#[test]
fn fixed_micro_regexp_exec_shared_nong_shape() {
    shared(
        r#"var r=/a/;var e=r.exec("ba");e!==null&&e.length===1&&e[0]==="a"&&e.index===1&&e.input==="ba"&&Array.isArray(e)&&typeof e==="object";"#,
        &[("nong-exec-shape", true)],
    );
}

#[test]
fn fixed_micro_regexp_exec_shared_global_shape() {
    shared(
        r#"var r=/a/g;var e=r.exec("xa");e!==null&&e[0]==="a"&&e.index===1&&e.input==="xa"&&r.lastIndex===2;"#,
        &[("global-exec-shape", true)],
    );
}

#[test]
fn fixed_micro_regexp_exec_shared_result_consumers() {
    // Own row order, hasOwnProperty and the element-only JSON view. The
    // virtual own `length` descriptor is a documented frontend difference and
    // stays out of this shared row.
    shared(
        r#"
var r = /a/;
var e = r.exec("ba");
var k = Object.keys(e);
var keysOk = k.length === 3 && k[0] === "0" && k[1] === "index" && k[2] === "input";
keysOk;
var ownOk = e.hasOwnProperty("0") && e.hasOwnProperty("index") && e.hasOwnProperty("input");
ownOk;
JSON.stringify(e) === "[\"a\"]";
"# .trim_start(),
        &[
            ("keysOk", true),
            ("ownOk", true),
            ("exec-json-elements", true),
        ],
    );
}

#[test]
fn fixed_micro_regexp_exec_shared_miss_empty() {
    shared(
        r#"var r=/a/;r.exec("")===null&&r.exec("zzz")===null;"#,
        &[("nong-exec-empty-miss", true)],
    );
}

#[test]
fn fixed_micro_regexp_exec_shared_nong_lastindex() {
    // Non-global exec never reads or writes the private cell, and the match
    // starts at zero. The second script is the E07 discriminating observation:
    // with lastIndex 1 and input "aa" a mistaken anchor read would report
    // index 1, so expecting 0 proves the cell is ignored.
    shared(
        r#"
var r = /a/;
var seeded = (r.lastIndex = 7, 0);
var keepHit = r.exec("aa") !== null && r.lastIndex === 7;
keepHit;
var keepMiss = r.exec("zz") === null && r.lastIndex === 7 && !r.hasOwnProperty("lastIndex");
keepMiss;
"# .trim_start(),
        &[("keepHit", true), ("keepMiss", true)],
    );
    shared(
        r#"var r=/a/;r.lastIndex=1;var e=r.exec("aa");e!==null&&e.index===0&&r.lastIndex===1;"#,
        &[("nong-exec-ignores-state", true)],
    );
}

#[test]
fn fixed_micro_regexp_exec_shared_global_state() {
    shared(
        r#"
var r = /a/g;
var e = r.exec("xa");
var advance = e !== null && e.index === 1 && e.input === "xa" && e[0] === "a" && r.lastIndex === 2;
advance;
r.exec("xa") === null && r.lastIndex === 0;
"# .trim_start(),
        &[("advance", true), ("global-exec-reset", true)],
    );
    shared(
        r#"
var g = /a/g;
g.lastIndex = 1;
var ahead = g.exec("aa");
var anchor = ahead !== null && ahead.index === 1 && g.lastIndex === 2;
anchor;
g.exec("aa") === null && g.lastIndex === 0;
"# .trim_start(),
        &[("anchor", true), ("global-exec-exhausted", true)],
    );
}

#[test]
fn fixed_micro_regexp_exec_shared_mixed_test_exec() {
    // One shared private cell: test advances, exec from that position misses
    // and resets, and the following test starts at zero again.
    shared(
        r#"
var g = /a/g;
var t = g.test("xa");
var e = g.exec("xa");
var after = g.lastIndex;
var t2 = g.test("xa");
t === true && after === 0 && e === null && t2 === true && g.lastIndex === 2;
"# .trim_start(),
        &[("mixed-test-exec-state", true)],
    );
}

#[test]
fn fixed_micro_regexp_exec_shared_utf16_astral() {
    shared(
        r#"
var s = "\uD83D\uDE00a";
var r = /a/;
var e = r.exec(s);
e !== null && e.index === 2 && e[0] === "a" && e.input === s && e.input.length === 3;
"# .trim_start(),
        &[("exec-utf16-astral-index", true)],
    );
}

#[test]
fn fixed_micro_regexp_exec_shared_method_metadata() {
    shared(
        r#"
var r = /a/;
var p = Object.getPrototypeOf(r);
var lengths = r.exec.length === 1 && r.test.length === 1;
lengths;
!r.hasOwnProperty("exec") && p.hasOwnProperty("exec") && p.hasOwnProperty("test") && typeof p.exec === "function";
"# .trim_start(),
        &[("lengths", true), ("exec-inherited-row", true)],
    );
}

#[test]
fn fixed_micro_regexp_exec_shared_argument_once() {
    shared(
        r#"
var r = /a/;
var n = 0;
var e = r.exec((n = n + 1, "ba"));
n === 1 && e !== null && e[0] === "a" && e.index === 1;
"# .trim_start(),
        &[("exec-argument-evaluated-once", true)],
    );
}

#[test]
fn fixed_micro_regexp_exec_shared_argument_shadows_receiver() {
    // The captured callee is resolved before the argument runs; the argument
    // overwrites the receiver's own `exec` row and the captured function must
    // still be called and publish the real result.
    shared(
        r#"
var r = /a/;
var e = r.exec((r.exec = 7, "ba"));
e !== null && e[0] === "a" && e.index === 1;
"# .trim_start(),
        &[("exec-argument-shadows-receiver", true)],
    );
}

#[test]
fn fixed_micro_regexp_exec_shared_borrow_rejections() {
    // Bare, plain-object and private-prototype receivers keep the managed
    // TypeError (shared name check only; message text is a Compat-only row).
    shared(
        r#"
var r = /a/;
var f = r.exec;
var p = Object.getPrototypeOf(r);
var bare = false;
try { f("a"); } catch (bareError) { bare = bareError.name === "TypeError"; }
var o = {exec: f};
var plain = false;
try { o.exec("a"); } catch (plainError) { plain = plainError.name === "TypeError"; }
var proto = false;
try { p.exec("a"); } catch (protoError) { proto = protoError.name === "TypeError"; }
bare && plain && proto;
"# .trim_start(),
        &[("exec-borrow-rejections", true)],
    );
}

#[test]
fn fixed_micro_regexp_exec_difference_own_length() {
    // Compatibility target only: the frontend's existing virtual own `length`
    // descriptor is true, the reference Array result owns no length row.
    differences(
        r#"var r=/a/;var e=r.exec("a");e.hasOwnProperty("length");"#,
        &[("exec-own-length", false, true)],
    );
}

#[test]
fn fixed_micro_regexp_exec_difference_argument_domain() {
    // Object ToString is shared now: an object whose toString returns "a"
    // does not throw TypeError on either side. Number, null, boolean, missing
    // and extra actuals were already shared.
    shared(
        r#"
var r = /a/;
function probe(re, kind) {
  try {
    if (kind === 2) { re.exec(null); }
    else if (kind === 4) { re.exec(true); }
    else if (kind === 5) { re.exec({toString: function () { return "a"; }}); }
    else { re.exec("a", "b"); }
  } catch (error) { return error.name === "TypeError"; }
  return false;
}
var objArg = probe(r, 5);
objArg;
objArg;
"# .trim_start(),
        &[
            ("objArg", false),
            ("exec-argument-domain-combined", false),
        ],
    );
}

#[test]
fn regexp_test_exec_missing_or_undefined_actual() {
    // Fixed Micro ToString(undefined) is the string "undefined". Against /a/
    // a missing or explicit undefined first actual is a normal non-match:
    // test/exec do not throw, and exec returns null.
    shared(
        r#"var r=/a/;var tm=false;var em=false;var tu=false;var eu=false;try{tm=r.test()===false;}catch(e1){}try{em=r.exec()===null;}catch(e2){}try{tu=r.test(undefined)===false;}catch(e3){}try{eu=r.exec(undefined)===null;}catch(e4){}tm&&em&&tu&&eu;"#,
        &[("test-exec-missing-or-undefined", true)],
    );
}

#[test]
fn regexp_test_exec_number_actual() {
    // Fixed Micro ToString maps a Number to its decimal string. Against /a/,
    // "7", "0", "1.25" and "Infinity" miss, so test is false and exec is null.
    // "NaN" contains "a", so that call must not throw and exec returns the
    // match at index 1; a null result there would be the wrong literal.
    shared(
        r#"var r=/a/;var t7=false;var e7=false;var t0=false;var e0=false;var tf=false;var ef=false;var tn=false;var en=false;var ti=false;var ei=false;var m=null;try{t7=r.test(7)===false;}catch(a){}try{e7=r.exec(7)===null;}catch(b){}try{t0=r.test(0)===false;}catch(c){}try{e0=r.exec(0)===null;}catch(d){}try{tf=r.test(1.25)===false;}catch(e){}try{ef=r.exec(1.25)===null;}catch(f){}try{tn=r.test(NaN)===true;}catch(g){}try{m=r.exec(NaN);en=m!==null&&m[0]==="a"&&m.index===1;}catch(h){}try{ti=r.test(Infinity)===false;}catch(i){}try{ei=r.exec(Infinity)===null;}catch(j){}t7&&e7&&t0&&e0&&tf&&ef&&tn&&en&&ti&&ei;"#,
        &[("test-exec-number-actual", true)],
    );
}

#[test]
fn regexp_global_number_argument_state() {
    // Number conversion also runs in the global arms: a miss resets lastIndex
    // to zero, while "NaN" matches at the stored start and advances it.
    shared(
        r#"var g=/a/g;var r1=false;var r2=false;var r3=false;var m=null;try{g.lastIndex=1;r1=g.test(7)===false&&g.lastIndex===0;}catch(e1){}try{g.lastIndex=1;m=g.exec(7);r2=m===null&&g.lastIndex===0;}catch(e2){}try{g.lastIndex=1;r3=g.test(NaN)===true&&g.lastIndex===2;}catch(e3){}r1&&r2&&r3;"#,
        &[("global-number-argument-state", true)],
    );
}

#[test]
fn regexp_test_exec_null_boolean_actual() {
    // Fixed Micro maps null to "null" and booleans to "true"/"false". The only
    // admitted literal is /a/. null and true miss, so test is false and exec
    // is null. "false" contains "a", so that call must not throw and exec
    // returns the match at index 1; a null result there would be the wrong
    // literal. /z/ is not an admitted pattern.
    shared(
        r#"var r=/a/;var tn=false;var en=false;var tt=false;var et=false;var tf=false;var ef=false;var m=null;try{tn=r.test(null)===false;}catch(e1){}try{en=r.exec(null)===null;}catch(e2){}try{tt=r.test(true)===false;}catch(e3){}try{et=r.exec(true)===null;}catch(e4){}try{tf=r.test(false)===true;}catch(e5){}try{m=r.exec(false);ef=m!==null&&m[0]==="a"&&m.index===1;}catch(e6){}tn&&en&&tt&&et&&tf&&ef;"#,
        &[("test-exec-null-boolean", true)],
    );
}

#[test]
fn regexp_test_exec_ignore_extra_actuals() {
    // Pinned Micro ignores a second actual on a real receiver. The requested
    // bare `t("a","b")` / `f("a","b")` form throws
    // TypeError("not a regular expression") before arity is observed, so the
    // witness is the method call that reaches the argument gate.
    shared(
        r#"var r=/a/;var tOk=false;var eOk=false;var m=null;try{tOk=r.test("a","b")===true;}catch(e1){}try{m=r.exec("a","b");eOk=m!==null&&m[0]==="a";}catch(e2){}tOk&&eOk;"#,
        &[("test-exec-ignore-extra-actuals", true)],
    );
}

#[test]
fn regexp_call_apply_extra_actuals() {
    // The call/apply forwarding paths keep the first actual and ignore the
    // rest, matching the direct method-call witness above.
    shared(
        r#"var r=/a/;var t=r.test;var f=r.exec;var c1=t.call(r,"a","b")===true;var c2=f.call(r,"a","b");var c2ok=c2!==null&&c2[0]==="a";var a1=t.apply(r,["a","b"])===true;var a2=f.apply(r,["a","b"]);var a2ok=a2!==null&&a2[0]==="a";c1&&c2ok&&a1&&a2ok;"#,
        &[("call-apply-extra-actuals", true)],
    );
}

#[test]
fn regexp_test_cross_instance_borrow_matches_receiver_state() {
    // The test method is receiver-branded: a method copied from `/a/` uses
    // the borrowed `/a/g` receiver's own global state, then still rejects an
    // ordinary object.
    shared(
        r#"var a=/a/;var b=/a/g;var t=a.test;var r1=false;var r2=false;var obj=false;try{r1=t.call(b,"a")===true;}catch(e1){}try{r2=t.call(b,"a")===false;}catch(e2){}try{t.call({},"a");}catch(e3){obj=e3.name==="TypeError";}r1&&r2&&obj;"#,
        &[("test-cross-instance-borrow", true)],
    );
}

#[test]
fn regexp_test_apply_cross_instance_borrow() {
    // `Function.prototype.apply` uses the same borrowed-receiver contract as
    // `.call`: the dense array is expanded in order, the global receiver's
    // lastIndex advances, and an ordinary object stays a guest TypeError.
    shared(
        r#"var a=/a/;var b=/a/g;var t=a.test;var r1=false;var r2=false;var obj=false;try{r1=t.apply(b,["a"])===true;}catch(e1){}try{r2=t.apply(b,["a"])===false;}catch(e2){}try{t.apply({},["a"]);}catch(e3){obj=e3.name==="TypeError";}r1&&r2&&obj;"#,
        &[("test-apply-cross-instance-borrow", true)],
    );
}

#[test]
fn regexp_global_method_borrows_nonglobal_receiver() {
    // The reverse direction: a method captured from `/a/g` uses the borrowed
    // `/a/` receiver's non-global state, so repeated test/exec calls stay true
    // and the original `/a/g` lastIndex remains zero.
    shared(
        r#"var g=/a/g;var n=/a/;var t=g.test;var f=g.exec;var r1=t.call(n,"a")===true;var r2=t.call(n,"a")===true;var li=g.lastIndex===0;var m1=f.call(n,"a");var ok1=m1!==null&&m1[0]==="a";var m2=f.call(n,"a");var ok2=m2!==null&&m2[0]==="a";r1&&r2&&li&&ok1&&ok2;"#,
        &[("global-method-nonglobal-receiver", true)],
    );
}

#[test]
fn regexp_exec_apply_cross_instance_borrow() {
    // `exec.apply` expands the one-element argument array, returns the real
    // match Array on the first call, then null after the borrowed global
    // lastIndex advances; an ordinary receiver stays a guest TypeError.
    shared(
        r#"var a=/a/;var b=/a/g;var t=a.exec;var r1=t.apply(b,["a"]);var ok1=r1!==null&&r1[0]==="a";var r2=t.apply(b,["a"]);var ok2=r2===null;var obj=false;try{t.apply({},["a"]);}catch(e3){obj=e3.name==="TypeError";}ok1&&ok2&&obj;"#,
        &[("exec-apply-cross-instance-borrow", true)],
    );
}

#[test]
fn fixed_micro_regexp_exec_difference_cross_instance_borrow() {
    // The reference accepts a borrowed exec across `/a/` and `/a/g`; the
    // receiver-branded adapter now accepts it too and returns no TypeError.
    shared(
        r#"var r=/a/;var g=/a/g;var f=r.exec;var caught=false;try{f.call(g,"a");}catch(e){caught=e.name==="TypeError";}caught;"#,
        &[("exec-cross-instance-borrow", false)],
    );
}

#[test]
fn fixed_micro_regexp_exec_difference_error_state() {
    // A plain object is ToString("[object Object]"), a miss. The global arm
    // resets lastIndex to zero and does not throw.
    shared(
        r#"var g=/a/g;g.lastIndex=1;var caught=false;var m=null;try{m=g.exec({});}catch(e){caught=true;}!caught&&m===null&&g.lastIndex===0;"#,
        &[("exec-global-error-state", true)],
    );
}

#[test]
fn compat_regexp_exec_borrow_error_text() {
    // Compat-only: no frozen Micro observation exists for the exact message
    // text of a bare borrowed exec. The frontend's shared empty-message
    // TypeError is recorded with the name and the message asserted separately.
    check_compat(
        r#"
var r = /a/;
var f = r.exec;
var name = "";
var message = "";
try { f("a"); } catch (e) { name = e.name; message = e.message; }
name === "TypeError" && message === "";
"# .trim_start(),
        &[("exec-borrow-error-text", true)],
    );
}

#[test]
fn compat_regexp_exec_result_descriptors() {
    // Compat-only ordinary consume of the private Array: `getOwnPropertyDescriptor`
    // does not exist in the pinned reference build.
    check_compat(
        r#"
var r = /a/;
var e = r.exec("ba");
var d = Object.getOwnPropertyDescriptor(e, "index");
var indexDesc = d.value === 1 && d.writable === true && d.enumerable === true && d.configurable === true;
var di = Object.getOwnPropertyDescriptor(e, "input");
var inputDesc = di.value === "ba" && di.writable === true && di.enumerable === true && di.configurable === true;
var d0 = Object.getOwnPropertyDescriptor(e, "0");
var elementDesc = d0.value === "a" && d0.writable === true && d0.enumerable === true && d0.configurable === true;
indexDesc;
inputDesc;
elementDesc;
"# .trim_start(),
        &[
            ("exec-index-descriptor", true),
            ("exec-input-descriptor", true),
            ("exec-element-descriptor", true),
        ],
    );
}

#[test]
fn compat_regexp_exec_result_delete_and_key_consumers() {
    // Compat-only delete/read consumers of the named rows and the existing
    // numeric-delete no-op. The row order and JSON/element behavior remain the
    // frontend's documented ordinary Array behavior.
    check_compat(
        r#"
var r = /a/;
var e = r.exec("ba");
var keys0 = Object.keys(e);
keys0.length === 3 && keys0[0] === "0" && keys0[1] === "index" && keys0[2] === "input";
var first = (delete e.index) === true && e.index === undefined;
var keys1 = Object.keys(e);
var afterIndex = keys1.length === 2 && keys1[0] === "0" && keys1[1] === "input" && JSON.stringify(e) === "[\"a\"]";
first && afterIndex;
var second = (delete e.input) === true && e.input === undefined;
var keys2 = Object.keys(e);
var numeric = (delete e[0]) === true && e[0] === "a";
second && keys2.length === 1 && keys2[0] === "0" && numeric;
"# .trim_start(),
        &[
            ("exec-key-order-before-delete", true),
            ("exec-delete-index", true),
            ("exec-delete-input-and-numeric-noop", true),
        ],
    );
}

#[test]
fn regexp_test_exec_plain_object_actual_false() {
    // Fixed Micro ToString({}) is "[object Object]". Against /a/ that is a
    // normal non-match: test is false and exec is null.
    shared(
        r#"var r=/a/;var t=false;var e=false;try{t=r.test({})===false;}catch(e1){}try{e=r.exec({})===null;}catch(e2){}t&&e;"#,
        &[("plain-object-false", true)],
    );
}

#[test]
fn regexp_test_exec_object_to_string_actual_true() {
    // Only args[0] is converted. A later actual that would throw is ignored.
    shared(
        r#"var r=/a/;var o={toString:function(){return "a";}};var ignored={toString:function(){throw 9;}};var t=false;var e=false;var m=null;try{t=r.test(o,ignored)===true;}catch(e1){}try{m=r.exec(o,ignored);e=m!==null&&m[0]==="a";}catch(e2){}t&&e;"#,
        &[("object-to-string-true", true)],
    );
}

#[test]
fn regexp_test_exec_object_to_string_throw_propagates() {
    // The thrown 9 is the adapter result. The kernel does not run, so a
    // preset global lastIndex is left unchanged.
    shared(
        r#"var r=/a/;var g=/a/g;g.lastIndex=1;var t=0;var e=0;try{r.test({toString:function(){throw 9;}});}catch(x){t=x;}try{g.exec({toString:function(){throw 9;}});}catch(y){e=y;}t===9&&e===9&&g.lastIndex===1;"#,
        &[("object-to-string-throw-9", true)],
    );
}

#[test]
fn regexp_test_exec_object_value_of_fallback_true() {
    // A null toString is not callable. valueOf then supplies the string.
    shared(
        r#"var r=/a/;var o={toString:null,valueOf:function(){return "a";}};var t=false;var e=false;var m=null;try{t=r.test(o)===true;}catch(e1){}try{m=r.exec(o);e=m!==null&&m[0]==="a";}catch(e2){}t&&e;"#,
        &[("object-value-of-fallback-true", true)],
    );
}

#[test]
fn regexp_global_object_to_string_mutates_last_index() {
    // Pinned Micro converts args[0] before reading lastIndex. A toString that
    // stores 0 is the search start, so exec matches at 0 and lastIndex becomes
    // 1. The reverse store of 2 starts past "a", misses, and resets to 0.
    // `test` uses the same post-conversion read. The closed subset rejects a
    // free capture of `g`, so the callback reaches the regexp through `this.re`.
    shared(
        r#"var g=/a/g;g.lastIndex=2;var o={re:g,toString:function(){"use strict";this.re.lastIndex=0;return "a";}};var m=g.exec(o);var execForward=m!==null&&m.index===0&&g.lastIndex===1;var h=/a/g;h.lastIndex=0;var p={re:h,toString:function(){"use strict";this.re.lastIndex=2;return "a";}};var n=h.exec(p);var execReverse=n===null&&h.lastIndex===0;var gt=/a/g;gt.lastIndex=2;var ot={re:gt,toString:function(){"use strict";this.re.lastIndex=0;return "a";}};var testForward=gt.test(ot)===true&&gt.lastIndex===1;var ht=/a/g;ht.lastIndex=0;var pt={re:ht,toString:function(){"use strict";this.re.lastIndex=2;return "a";}};var testReverse=ht.test(pt)===false&&ht.lastIndex===0;execForward&&execReverse&&testForward&&testReverse;"#,
        &[("global-tostring-mutates-lastindex", true)],
    );
}

#[test]
fn fixed_micro_regexp_shared_function_argument_string_hint() {
    // Micro's Function.prototype.toString text contains "a"; own toString
    // methods and failures still follow ordinary String-hint conversion.
    shared(
        r#"
var r = /a/;
var plainFn = function(){};
var plainExec = r.exec(plainFn);
var plain = r.test(plainFn) === true && plainExec !== null && plainExec[0] === "a";
var body = r.test(function(){return 1;}) === true;
var key = "toString";
var custom = function(){};
custom[key] = function(){return "a";};
var ownExec = r.exec(custom);
var own = r.test(custom) === true && ownExec !== null && ownExec[0] === "a";
var broken = function(){};
broken[key] = null;
var testThrew = false;
var execThrew = false;
try { r.test(broken); } catch (e1) { testThrew = e1.name === "TypeError"; }
try { r.exec(broken); } catch (e2) { execThrew = e2.name === "TypeError"; }
plain && body && own && testThrew && execThrew;
"#,
        &[("function-argument-string-hint", true)],
    );
}

#[test]
fn regexp_function_argument_honors_custom_prototype_to_string() {
    shared(
        r#"var r=/a/;var g=function(){return 7;};var p={toString:function(){return "b";}};var changed=Object.setPrototypeOf(g,p);changed===g&&r.test(g)===false;"#,
        &[("custom-function-prototype-toString", true)],
    );
}

#[test]
fn regexp_function_argument_honors_written_function_prototype_to_string() {
    shared(
        r#"var r=/a/;var fp=Object.getPrototypeOf(function(){});fp.toString=function(){return "b";};r.test(function(){})===false;"#,
        &[("written-function-prototype-toString", true)],
    );
}

/// Pinned `6d4d7eb6` flag surface on the shared `/a/` specialization.
/// Canonical order is `g`, then `i`, then `m`. A plain object has no `flags`
/// data property. `new RegExp` stays refused; general patterns carry their
/// own flags through the same value helper.
#[test]
fn regexp_admitted_flags_match_pinned_order() {
    shared(
        r#"/a/i.flags==="i"&&/a/m.flags==="m"&&/a/g.flags==="g"&&/a/.flags===""&&/a/i.source==="a"&&/a/m.source==="a";"#,
        &[("admitted-flags-canonical", true)],
    );
}

#[test]
fn regexp_ignore_and_multiline_literals_use_the_existing_matcher() {
    shared(
        r#"/a/i.test("A")===true&&/a/i.test("a")===true&&/a/i.test("b")===false&&/a/m.test("A")===false&&/a/m.test("a")===true&&/a/m.test("\na")===true;"#,
        &[("admitted-i-and-m-test", true)],
    );
}

#[test]
fn regexp_flags_on_plain_object_is_undefined() {
    shared(
        r#"({}).flags===undefined&&({flags:1}).flags===1;"#,
        &[("plain-object-flags", true)],
    );
}

#[test]
fn fixed_micro_regexp_shared_single_char_literal_argument_and_base() {
    shared(
        r#"
var matchHit = 'abc'.match(/b/)[0] === 'b';
matchHit;
var matchType = typeof ('abc'.match(/b/)) === 'object';
matchType;
var replaceHit = 'aXc'.replace(/X/, 'b') === 'abc';
replaceHit;
var testHit = /b/.test('abc') === true;
testHit;
"#,
        &[
            ("matchHit", true),
            ("matchType", true),
            ("replaceHit", true),
            ("testHit", true),
        ],
    );
}

#[test]
fn fixed_micro_regexp_shared_extra_ignore_case_string_ops() {
    shared(
        r#"
var r = /B/i;
r.lastIndex = 2;
var m = 'abc'.match(r);
var matchHit = m !== null && m[0] === 'b' && m.index === 1 && m.input === 'abc' && r.lastIndex === 2;
matchHit;
var matchMiss = 'abc'.match(/x/i) === null;
matchMiss;
var searchHit = 'abc'.search(r) === 1 && r.lastIndex === 2;
searchHit;
var searchMiss = 'abc'.search(/x/i) === -1;
searchMiss;
var replaceHit = 'abc'.replace(r, 'Z') === 'aZc' && r.lastIndex === 2;
replaceHit;
var replaceMiss = 'abc'.replace(/x/i, 'Z') === 'abc';
replaceMiss;
var splitParts = 'abc'.split(r);
var splitHit = splitParts.length === 2 && splitParts[0] === 'a' && splitParts[1] === 'c' && r.lastIndex === 0;
splitHit;
var splitMissParts = 'abc'.split(/x/i);
var splitMiss = splitMissParts.length === 1 && splitMissParts[0] === 'abc';
splitMiss;
"#,
        &[
            ("matchHit", true),
            ("matchMiss", true),
            ("searchHit", true),
            ("searchMiss", true),
            ("replaceHit", true),
            ("replaceMiss", true),
            ("splitHit", true),
            ("splitMiss", true),
        ],
    );
}

/// General literal patterns admitted by the kernel compiler: a multi-unit
/// body, capture groups, a character class with a quantifier, general
/// ignore-case folding and `split` with a non-capturing separator all reach
/// per-literal kernels and the real subject. Pinned MicroQuickJS `6d4d7eb6`
/// observes every point as `true` except the three explicit non-matches.
#[test]
fn fixed_micro_regexp_shared_general_literal_domain() {
    shared_at_fuel(
        r#"
var abcTestHit = /abc/.test('xabcx');
abcTestHit;
var abcTestMiss = /abc/.test('xabdx');
abcTestMiss;
var abcExecHit = (function(){ var m = /abc/.exec('xabcx'); return m !== null && m[0] === 'abc' && m.index === 1 && m.input === 'xabcx' && m.length === 1; })();
abcExecHit;
var abcExecMiss = /abc/.exec('ab') === null;
abcExecMiss;
var abcSource = /abc/.source === 'abc' && /abc/.flags === '';
abcSource;
var twoGroups = (function(){ var m = /(a)(b)/.exec('zab'); return m !== null && m.length === 3 && m[0] === 'ab' && m[1] === 'a' && m[2] === 'b' && m.index === 1; })();
twoGroups;
var altGroup = (function(){ var m = /(a)|(b)/.exec('zb'); return m !== null && m.length === 3 && m[0] === 'b' && m[1] === undefined && m[2] === 'b'; })();
altGroup;
var digitMatch = (function(){ var m = 'a12b'.match(/[0-9]+/); return m !== null && m[0] === '12' && m.index === 1; })();
digitMatch;
var digitExec = (function(){ var m = /[0-9]+/.exec('x99y'); return m !== null && m[0] === '99' && m.index === 1; })();
digitExec;
var foldHit = /a/i.test('A');
foldHit;
var foldMiss = /a/.test('A');
foldMiss;
var splitParts = 'xabcx'.split(/abc/);
var splitGeneral = splitParts.length === 2 && splitParts[0] === 'x' && splitParts[1] === 'x';
splitGeneral;
"#,
        &[
            ("abcTestHit", true),
            ("abcTestMiss", false),
            ("abcExecHit", true),
            ("abcExecMiss", true),
            ("abcSource", true),
            ("twoGroups", true),
            ("altGroup", true),
            ("digitMatch", true),
            ("digitExec", true),
            ("foldHit", true),
            ("foldMiss", false),
            ("splitGeneral", true),
        ],
        128_000_000,
    );
}

/// Patterns the kernel compiler rejects, combined/post-ES5 flags, and
/// zero-width-capable patterns keep the existing literal refusal. The
/// `split`/`match`/`replace` adapters assert a positive match width, so
/// `/a*/` and `/^/` stay outside admission until those arms gain a zero-width
/// advance.
#[test]
fn fixed_micro_regexp_refuses_unsupported_patterns() {
    for source in [
        "'abc'.match(/[z-a]/);",
        "/(/.test('a');",
        "/a{2,1}/.test('a');",
        "/\\p{L}/.test('a');",
        "var r=/a/gi;",
        "/a*/.test('b');",
    ] {
        let Err(error) = compile_javascript_es5_source(source) else {
            panic!("unsupported regexp literal was admitted: {source}");
        };
        assert!(
            matches!(
                error.downcast_ref::<SourcePathError>(),
                Some(SourcePathError::Source(_) | SourcePathError::SourceWithMap { .. })
            ) && error
                .to_string()
                .contains("unsupported JavaScript ES5 P0 primitive expression"),
            "unexpected refusal for {source}: {error:?}"
        );
    }
}

/// `split` with a capturing RegExp separator inserts every captured group
/// after its piece (`undefined` for a non-participating group), and captures
/// count toward the result limit. Pinned MicroQuickJS `6d4d7eb6`.
#[test]
fn regexp_cew38_split_capture_groups_oracle() {
    shared(
        r#"
var splitSimple = 'xby'.split(/(b)/);
var splitSimpleOk = splitSimple.length === 3 && splitSimple[0] === 'x' && splitSimple[1] === 'b' && splitSimple[2] === 'y';
splitSimpleOk;
var splitTwo = 'ab'.split(/(a)(b)/);
var splitTwoOk = splitTwo.length === 4 && splitTwo[0] === '' && splitTwo[1] === 'a' && splitTwo[2] === 'b' && splitTwo[3] === '';
splitTwoOk;
var splitUnmatched = 'b'.split(/(a)|(b)/);
var splitUnmatchedOk = splitUnmatched.length === 4 && splitUnmatched[0] === '' && splitUnmatched[1] === undefined && splitUnmatched[2] === 'b' && splitUnmatched[3] === '';
splitUnmatchedOk;
var splitLimit = 'a1b2c'.split(/(\d)/, 3);
var splitLimitOk = splitLimit.length === 3 && splitLimit[0] === 'a' && splitLimit[1] === '1' && splitLimit[2] === 'b';
splitLimitOk;
var splitLimitOne = 'xby'.split(/(b)/, 1);
var splitLimitOneOk = splitLimitOne.length === 1 && splitLimitOne[0] === 'x';
splitLimitOneOk;
"#,
        &[
            ("splitSimpleOk", true),
            ("splitTwoOk", true),
            ("splitUnmatchedOk", true),
            ("splitLimitOk", true),
            ("splitLimitOneOk", true),
        ],
    );
}

/// Non-global `String.prototype.match` returns the full exec-shaped array:
/// group zero plus every capture group (`undefined` when it did not
/// participate), with the own `index` and `input` rows. Pinned MicroQuickJS
/// `6d4d7eb6`.
#[test]
fn regexp_cew38_match_capture_groups_oracle() {
    shared(
        r#"
var matchTwo = 'ab'.match(/(a)(b)/);
var matchTwoOk = matchTwo !== null && matchTwo.length === 3 && matchTwo[0] === 'ab' && matchTwo[1] === 'a' && matchTwo[2] === 'b' && matchTwo.index === 0 && matchTwo.input === 'ab';
matchTwoOk;
var matchUnmatched = 'b'.match(/(a)|(b)/);
var matchUnmatchedOk = matchUnmatched !== null && matchUnmatched.length === 3 && matchUnmatched[0] === 'b' && matchUnmatched[1] === undefined && matchUnmatched[2] === 'b' && matchUnmatched.index === 0 && matchUnmatched.input === 'b';
matchUnmatchedOk;
var matchOffset = 'zab'.match(/(a)(b)/);
var matchOffsetOk = matchOffset !== null && matchOffset.length === 3 && matchOffset[0] === 'ab' && matchOffset[1] === 'a' && matchOffset[2] === 'b' && matchOffset.index === 1 && matchOffset.input === 'zab';
matchOffsetOk;
"#,
        &[
            ("matchTwoOk", true),
            ("matchUnmatchedOk", true),
            ("matchOffsetOk", true),
        ],
    );
}

/// RegExp `replace` expands `$1`/`$01`/`$nn` groups (unmatched groups expand
/// to nothing, out-of-range or `$0` stays literal), keeps the other `$`
/// replacements, and passes function replacements `(match, p1..pn, offset,
/// string)` with `undefined` for unmatched groups. Pinned MicroQuickJS
/// `6d4d7eb6`.
#[test]
fn regexp_cew38_replace_capture_groups_oracle() {
    shared_at_fuel(
        r#"
var replaceOne = 'abc'.replace(/(b)/, '[$1]') === 'a[b]c';
replaceOne;
var replaceUnmatched = 'abc'.replace(/(z)?(b)/, '[$1][$2]') === 'a[][b]c';
replaceUnmatched;
var replaceAlternation = 'b'.replace(/(a)|(b)/, '[$1][$2]') === '[][b]';
replaceAlternation;
var replaceOutOfRange = 'abc'.replace(/(b)/, '$99') === 'a$99c'
    && 'abc'.replace(/(b)/, '$10') === 'a$10c'
    && 'abc'.replace(/(b)/, '$0') === 'a$0c';
replaceOutOfRange;
var replaceLeadingZero = 'abc'.replace(/(b)/, '$01') === 'abc';
replaceLeadingZero;
var replaceSpecial = 'abc'.replace(/(b)/, "[$$][$&][$`][$']") === 'a[$][b][a][c]c';
replaceSpecial;
var replaceStringDollar = 'abc'.replace('b', '[$1]') === 'a[$1]c';
replaceStringDollar;
var fnCapture = 'zabc'.replace(/(b)/, function (m, p1, off, s) {
    return '[' + m + ',' + p1 + ',' + off + ',' + s + ']';
}) === 'za[b,b,2,zabc]c';
fnCapture;
var fnUnmatched = 'b'.replace(/(a)|(b)/, function (m, p1, p2, off, s) {
    return (m === 'b' && p1 === undefined && p2 === 'b' && off === 0 && s === 'b'
        && arguments.length === 5) ? 'OK' : 'BAD';
}) === 'OK';
fnUnmatched;
var fnStringShape = 'abc'.replace('b', function (m, off, s) {
    return '[' + m + ',' + off + ',' + s + ']';
}) === 'a[b,1,abc]c';
fnStringShape;
"#,
        &[
            ("replaceOne", true),
            ("replaceUnmatched", true),
            ("replaceAlternation", true),
            ("replaceOutOfRange", true),
            ("replaceLeadingZero", true),
            ("replaceSpecial", true),
            ("replaceStringDollar", true),
            ("fnCapture", true),
            ("fnUnmatched", true),
            ("fnStringShape", true),
        ],
        32_000_000,
    );
}

/// The saturated minimum-width pattern compiles and publishes its literal
/// metadata without an arithmetic overflow in the frontend compiler. Pinned
/// MicroQuickJS `6d4d7eb6` accepts the same literal and source.
#[test]
fn regexp_cew38_overflow_minimum_width_oracle() {
    shared(
        r#"
var overflow = /((((a{1000001}){1000001}){1000001}){1000001})b/;
var overflowSource = overflow.source === '((((a{1000001}){1000001}){1000001}){1000001})b';
overflowSource;
"#,
        &[("overflowSource", true)],
    );
}

/// Capture-heavy `split` through the kernel compiler. Thirty-two nested
/// groups around `.` over a 64-character subject produce 2,113 elements
/// (length and spot positions checked against pinned MicroQuickJS `6d4d7eb6`).
/// The same source then parses the 254-group/258-character split (65,791
/// elements): the host heap is a single 65,536-cell backing and a tagged
/// Array element is five cells, so the adapter must refuse that result
/// through its managed failure path instead of aborting on an internal
/// assertion. The refusal carries the same catchable InternalError("out of
/// memory") fields MicroQuickJS raises under `--memory-limit 200000`,
/// verified below when `REGEXP_MICRO_MQJS` is set; the same oracle run also
/// checks that MicroQuickJS returns the full 65,791-element Array for the
/// 254-group/258-character capture-heavy split and stops at the same limit
/// boundary. A small `limit` still truncates before the capacity check on the
/// 254-group literal. Pinned MicroQuickJS admits at most 254 capture groups,
/// so a 255-group literal must be refused at admission (its parse-time
/// SyntaxError is "too many captures").
#[test]
fn regexp_cew38_split_capture_heavy_capacity_oracle() {
    const FIT_GROUPS: usize = 32;
    const SUBJECT_UNITS: usize = 64;
    let base = "abcdefghijklmnopqrstuvwxyz0123456789";
    let subject: String = base.chars().cycle().take(SUBJECT_UNITS).collect();
    let last_char = subject.chars().last().expect("nonempty subject");
    let fit_pattern = format!("{}{}", "(".repeat(FIT_GROUPS), format!(".{}", ")".repeat(FIT_GROUPS)));
    let pattern254 = format!("{}{}", "(".repeat(254), format!(".{}", ")".repeat(254)));
    let pattern255 = format!("{}{}", "(".repeat(255), format!(".{}", ")".repeat(255)));
    let fit_len = SUBJECT_UNITS * (FIT_GROUPS + 1) + 1;
    let second_at = FIT_GROUPS + 1;
    let last_at = (SUBJECT_UNITS - 1) * (FIT_GROUPS + 1);
    let mut fit_defs = String::new();
    write!(
        fit_defs,
        r#"
var splitFitParts = "{subject}".split(/{fit_pattern}/);
var splitFitLength = splitFitParts.length === {fit_len};
var splitFitFirst = splitFitParts[0] === "" && splitFitParts[1] === "a" && splitFitParts[{FIT_GROUPS}] === "a";
var splitFitSecond = splitFitParts[{second_at}] === "" && splitFitParts[{second_at_plus_one}] === "b" && splitFitParts[{second_last}] === "b";
var splitFitLast = splitFitParts[{last_at}] === "" && splitFitParts[{last_at_plus_one}] === "{last_char}" && splitFitParts[{last_capture}] === "{last_char}" && splitFitParts[splitFitParts.length - 1] === "";
"#,
        second_at_plus_one = second_at + 1,
        second_last = 2 * FIT_GROUPS + 1,
        last_at_plus_one = last_at + 1,
        last_capture = last_at + FIT_GROUPS,
    )
    .unwrap();
    let fit_script = format!(
        "{fit_defs}splitFitLength;\nsplitFitFirst;\nsplitFitSecond;\nsplitFitLast;\n"
    );
    let fit_points = [
        ("splitFitLength", true),
        ("splitFitFirst", true),
        ("splitFitSecond", true),
        ("splitFitLast", true),
    ];
    check_micro(&fit_script, &fit_points);

    let mut script = String::new();
    script.push_str(&fit_defs);
    write!(
        script,
        r#"
var splitSubject = "a".repeat(258);
var splitCapRefused = false;
try {{
    var splitOversize = splitSubject.split(/{pattern254}/);
    splitCapRefused = false;
}} catch (splitError) {{
    splitCapRefused = splitError.name === "InternalError"
        && splitError.message === "out of memory"
        && typeof splitError === "object"
        && Object.prototype.toString.call(splitError) === "[object Error]"
        && splitError.toString() === "InternalError: out of memory";
}}
var splitCapLimit = false;
try {{
    var splitLimited = splitSubject.split(/{pattern254}/, 100);
    splitCapLimit = splitLimited.length === 100
        && splitLimited[0] === ""
        && splitLimited[1] === "a"
        && splitLimited[99] === "a";
}} catch (splitLimitError) {{
    splitCapLimit = false;
}}
var splitCapExpected = 258 * 255 + 1 === 65791;
var splitCaptureAll = splitFitLength && splitFitFirst && splitFitSecond && splitFitLast
    && splitCapRefused && splitCapLimit && splitCapExpected;
splitCaptureAll;
"#
    )
    .unwrap();
    check_compat_at_fuel(&script, &[("splitCaptureAll", true)], 1_000_000_000);

    let over_limit = format!("var overLimit = /{pattern255}/;");
    let Err(error) = compile_javascript_es5_source(&over_limit) else {
        panic!("255 capture groups must be refused at admission");
    };
    assert!(
        error
            .to_string()
            .contains("unsupported JavaScript ES5 P0 primitive expression"),
        "255-group refusal: {error:?}"
    );

    if let Some(mqjs) = std::env::var_os("REGEXP_MICRO_MQJS") {
        assert_pinned_mqjs(Path::new(&mqjs));
        // MicroQuickJS accepts the 254-group literal at default memory and
        // returns the full 65,791-element Array, with the limit=256 prefix
        // stopping at the same boundary this adapter uses.
        let mut micro254 = String::new();
        write!(
            micro254,
            r#"
var microSrc = /{pattern254}/;
var microParts = "a".repeat(258).split(microSrc);
var microLength = microParts.length === 65791;
microLength;
var microSpots = microParts[0] === "" && microParts[1] === "a" && microParts[254] === "a" && microParts[255] === "" && microParts[65535] === "" && microParts[65536] === "a" && microParts[65790] === "";
microSpots;
var microLimited = "a".repeat(258).split(microSrc, 256);
var microLimit = microLimited.length === 256 && microLimited[0] === "" && microLimited[1] === "a" && microLimited[254] === "a" && microLimited[255] === "";
microLimit;
"#
        )
        .unwrap();
        check_micro(
            &micro254,
            &[("microLength", true), ("microSpots", true), ("microLimit", true)],
        );
        let mut micro255 = String::new();
        write!(
            micro255,
            r#"
var overRejected = false;
try {{
    (1, eval)("/{pattern255}/");
    overRejected = false;
}} catch (overError) {{
    overRejected = overError.name === "SyntaxError" && overError.message === "too many captures";
}}
overRejected;
"#
        )
        .unwrap();
        check_micro(&micro255, &[("overRejected", true)]);
        // The same source under a memory limit refuses inside split with a
        // catchable InternalError("out of memory"). The managed Compat error
        // above must carry that exact visible shape.
        let mut oom = String::new();
        write!(
            oom,
            r#"
var oomShape = false;
try {{
    var oomRx = /{pattern254}/;
    var oomParts = "a".repeat(258).split(oomRx);
    oomShape = false;
}} catch (oomError) {{
    oomShape = oomError.name === "InternalError"
        && oomError.message === "out of memory"
        && typeof oomError === "object"
        && Object.prototype.toString.call(oomError) === "[object Error]"
        && oomError.toString() === "InternalError: out of memory"
        && oomError instanceof InternalError;
}}
print("oomShape=" + oomShape);
"#
        )
        .unwrap();
        let output = Command::new(&mqjs)
            .args(["--memory-limit", "200000", "-e", &oom])
            .output()
            .expect("run pinned mqjs with memory limit");
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "mqjs memory-limit probe failed: status={}, stdout={:?}, stderr={:?}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "oomShape=true",
            "MicroQuickJS memory-limit error shape"
        );
    }
}

/// When the source names `InternalError`, the realm installs the public
/// constructor and the split capacity refusal uses its prototype, so the
/// caught error's prototype is `InternalError.prototype` exactly as it is for
/// the MicroQuickJS memory-limit refusal. A 14,000-unit empty-separator split
/// needs 70,008 tagged-array cells and cannot fit the 65,536-cell heap.
#[test]
fn regexp_cew38_split_capacity_internal_error_binding() {
    check_compat(
        r#"
var splitInternalBinding = false;
try {
    var splitInternalSubject = "a".repeat(14000);
    var splitInternalParts = splitInternalSubject.split("");
    splitInternalBinding = false;
} catch (splitInternalError) {
    splitInternalBinding = Object.getPrototypeOf(splitInternalError) === InternalError.prototype
        && splitInternalError.name === "InternalError"
        && splitInternalError.message === "out of memory"
        && Object.prototype.toString.call(splitInternalError) === "[object Error]"
        && splitInternalError.toString() === "InternalError: out of memory";
}
splitInternalBinding;
"#,
        &[("splitInternalBinding", true)],
    );
}

/// A split whose result array cannot grow the high-water mark but fits a
/// previously freed raw extent must succeed: the preflight models the
/// allocator's reusable free-list capacity instead of rejecting on
/// `heap_end + extent`. A 330-element split first allocates and frees a pool
/// of slots and pages, then a 54,000-unit temporary raises the high-water
/// mark and is collected; the 300-element result array and its piece strings
/// reuse the freed slots and extent while `heap_end + split_cells` alone
/// would exceed the ceiling.
#[test]
fn regexp_cew38_split_reuses_free_extent_capacity() {
    check_compat_at_fuel(
        r#"
function splitReuseProbe() {
    var splitReuseJunk = "x".repeat(330).split("");
    splitReuseJunk = 0;
    var splitReuseTemp = "x".repeat(54000);
    splitReuseTemp = 0;
    gc();
    var splitReuseParts = "a".repeat(300).split("");
    return splitReuseParts.length === 300
        && splitReuseParts[0] === "a"
        && splitReuseParts[149] === "a"
        && splitReuseParts[299] === "a";
}
splitReuseProbe();
"#,
        &[("splitReuseOk", true)],
        400_000_000,
    );
}

/// Test-only plugin for the split capacity refusal under tight memory. On the
/// split capacity fail branch it saves the real heap header cells, moves the
/// heap watermark to one cell below the physical ceiling and empties the raw
/// free list before the managed error is read, then restores the original
/// cells so the catch can inspect the error with the normal backing. A
/// `force_fail` mode instead flips the final capacity branch to the refusal
/// arm for the shape-only check.
const SPLIT_TIGHT_PLUGIN_ID: &str = "javascript-es5-regexp-split-tight-memory";
const SPLIT_HELPER_NAME: &str = "__compat_es5_string_char_code_at";
const SPLIT_READ_HELPER_NAME: &str = "__compat_ref_read";
const SPLIT_WRITE_HELPER_NAME: &str = "__compat_ref_write";
const SPLIT_ROOT_HELPER_NAME: &str = "__compat_es5_intrinsic_root";
const SPLIT_TIGHT_HEAP_END: i64 = 65_535;

fn split_tight_rejection(message: String) -> vm::ParseError {
    vm::ParseError::at_span(vm::compiler::source_map::Span::new(0, 0, 0), message)
}

fn split_tight_helper_index(ir: &vm::FrontendIr, name: &str) -> Result<u16, vm::ParseError> {
    ir.functions
        .iter()
        .find(|function| function.name == name)
        .map(|function| function.index)
        .ok_or_else(|| split_tight_rejection(format!("split tight fixture requires helper '{name}'")))
}

fn split_tight_header_write(carrier: u16, write: u16, offset: i64, value: f64) -> vm::Stmt {
    vm::Stmt::Expr {
        expr: vm::Expr::Call(
            write,
            Vec::new(),
            vec![
                vm::Expr::Var(carrier),
                vm::Expr::Float(offset as f64),
                vm::Expr::Float(value),
            ],
            None,
            None,
        ),
        line: 1,
    }
}

fn split_tight_fresh_slot(locals: &mut usize) -> Result<u16, vm::ParseError> {
    let slot = u16::try_from(*locals)
        .map_err(|_| split_tight_rejection("split tight fixture slot space exhausted".to_owned()))?;
    *locals += 1;
    Ok(slot)
}

fn split_tight_read(carrier: u16, read: u16, offset: i64) -> vm::Expr {
    vm::Expr::Call(
        read,
        Vec::new(),
        vec![
            vm::Expr::Var(carrier),
            vm::Expr::Float(offset as f64),
        ],
        None,
        None,
    )
}

fn is_split_template_read(stmt: &vm::Stmt, root_helper: u16) -> bool {
    matches!(
        stmt,
        vm::Stmt::Assign {
            expr: vm::Expr::Call(target, _, args, _, _),
            ..
        } if *target == root_helper
            && args.len() == 2
            && matches!(args.get(1), Some(vm::Expr::Int(_)))
    )
}

fn inject_fail_branch_expr(
    expr: &mut vm::Expr,
    root_helper: u16,
    carrier: u16,
    read: u16,
    write: u16,
    locals: &mut usize,
    force_fail: bool,
) -> Result<bool, vm::ParseError> {
    match expr {
        vm::Expr::Block { stmts, expr } => {
            let a = inject_fail_branch(stmts, root_helper, carrier, read, write, locals, force_fail)?;
            let b = inject_fail_branch_expr(expr, root_helper, carrier, read, write, locals, force_fail)?;
            Ok(a || b)
        }
        vm::Expr::IfElse {
            condition,
            then_expr,
            else_expr,
        } => {
            let a = inject_fail_branch_expr(condition, root_helper, carrier, read, write, locals, force_fail)?;
            let b = inject_fail_branch_expr(then_expr, root_helper, carrier, read, write, locals, force_fail)?;
            let c = inject_fail_branch_expr(else_expr, root_helper, carrier, read, write, locals, force_fail)?;
            Ok(a || b || c)
        }
        vm::Expr::ResultMatch {
            value,
            ok_expr,
            err_expr,
            ..
        } => {
            let a = inject_fail_branch_expr(value, root_helper, carrier, read, write, locals, force_fail)?;
            let b = inject_fail_branch_expr(ok_expr, root_helper, carrier, read, write, locals, force_fail)?;
            let c = inject_fail_branch_expr(err_expr, root_helper, carrier, read, write, locals, force_fail)?;
            Ok(a || b || c)
        }
        vm::Expr::ResultTry { value, .. } => {
            inject_fail_branch_expr(value, root_helper, carrier, read, write, locals, force_fail)
        }
        vm::Expr::Call(_, _, args, _, _)
        | vm::Expr::LocalCall(_, _, args, _)
        | vm::Expr::ModuleCall(_, _, args, _) => {
            let mut found = false;
            for arg in args {
                found |= inject_fail_branch_expr(arg, root_helper, carrier, read, write, locals, force_fail)?;
            }
            Ok(found)
        }
        _ => Ok(false),
    }
}

fn inject_fail_branch(
    stmts: &mut Vec<vm::Stmt>,
    root_helper: u16,
    carrier: u16,
    read: u16,
    write: u16,
    locals: &mut usize,
    force_fail: bool,
) -> Result<bool, vm::ParseError> {
    let mut found = false;
    for stmt in stmts.iter_mut() {
        match stmt {
            vm::Stmt::IfElse {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                if else_branch
                    .iter()
                    .any(|inner| is_split_template_read(inner, root_helper))
                {
                    if force_fail {
                        *condition = vm::Expr::Bool(false);
                        found = true;
                    } else {
                    let saved_end = split_tight_fresh_slot(locals)?;
                    let saved_free = split_tight_fresh_slot(locals)?;
                    let prefix = [
                        vm::Stmt::Let {
                            index: saved_end,
                            declared_schema: Some(vm::TypeSchema::Number),
                            expr: split_tight_read(carrier, read, 1),
                            line: 1,
                        },
                        vm::Stmt::Let {
                            index: saved_free,
                            declared_schema: Some(vm::TypeSchema::Number),
                            expr: split_tight_read(carrier, read, 2),
                            line: 1,
                        },
                        split_tight_header_write(
                            carrier,
                            write,
                            1,
                            SPLIT_TIGHT_HEAP_END as f64,
                        ),
                        split_tight_header_write(carrier, write, 2, 0.0),
                    ];
                    else_branch.splice(0..0, prefix);
                    else_branch.push(vm::Stmt::Expr {
                        expr: vm::Expr::Call(
                            write,
                            Vec::new(),
                            vec![
                                vm::Expr::Var(carrier),
                                vm::Expr::Float(1.0),
                                vm::Expr::Var(saved_end),
                            ],
                            None,
                            None,
                        ),
                        line: 1,
                    });
                    else_branch.push(vm::Stmt::Expr {
                        expr: vm::Expr::Call(
                            write,
                            Vec::new(),
                            vec![
                                vm::Expr::Var(carrier),
                                vm::Expr::Float(2.0),
                                vm::Expr::Var(saved_free),
                            ],
                            None,
                            None,
                        ),
                        line: 1,
                    });
                    found = true;
                    }
                }
                found |= inject_fail_branch(
                    then_branch,
                    root_helper,
                    carrier,
                    read,
                    write,
                    locals,
                    force_fail,
                )?;
                found |= inject_fail_branch(
                    else_branch,
                    root_helper,
                    carrier,
                    read,
                    write,
                    locals,
                    force_fail,
                )?;
            }
            vm::Stmt::Let { expr, .. }
            | vm::Stmt::Assign { expr, .. }
            | vm::Stmt::Expr { expr, .. } => {
                found |= inject_fail_branch_expr(
                    expr,
                    root_helper,
                    carrier,
                    read,
                    write,
                    locals,
                    force_fail,
                )?;
            }
            vm::Stmt::While { body, .. } => {
                found |= inject_fail_branch(body, root_helper, carrier, read, write, locals, force_fail)?;
            }
            _ => {}
        }
    }
    Ok(found)
}

struct SplitTightMemoryPlugin {
    force_fail: bool,
}

impl vm::SourcePlugin for SplitTightMemoryPlugin {
    fn descriptor(&self) -> vm::SourceFrontendDescriptor {
        let mut descriptor = vm::SourcePlugin::descriptor(&JAVASCRIPT_ES5_PLUGIN);
        descriptor.id = vm::FrontendId::new(SPLIT_TIGHT_PLUGIN_ID);
        descriptor
    }

    fn parse_source(
        &self,
        source: &str,
        context: &vm::SourceFrontendContext<'_>,
    ) -> Result<vm::FrontendIr, vm::ParseError> {
        let mut ir = vm::SourcePlugin::parse_source(&JAVASCRIPT_ES5_PLUGIN, source, context)?;
        let read = split_tight_helper_index(&ir, SPLIT_READ_HELPER_NAME)?;
        let write = split_tight_helper_index(&ir, SPLIT_WRITE_HELPER_NAME)?;
        let root_helper = split_tight_helper_index(&ir, SPLIT_ROOT_HELPER_NAME)?;
        let helper = split_tight_helper_index(&ir, SPLIT_HELPER_NAME)?;
        let (mut body, carrier) = {
            let implementation = ir
                .function_impls
                .get_mut(&helper)
                .ok_or_else(|| split_tight_rejection("split helper implementation missing".to_owned()))?;
            (
                std::mem::take(&mut implementation.body_stmts),
                implementation.param_slots[0],
            )
        };
        let mut locals = ir.locals;
        let found = inject_fail_branch(
            &mut body,
            root_helper,
            carrier,
            read,
            write,
            &mut locals,
            self.force_fail,
        )?;
        ir.locals = locals;
        ir.function_impls
            .get_mut(&helper)
            .expect("split helper implementation")
            .body_stmts = body;
        if !found {
            return Err(split_tight_rejection(
                "split capacity fail branch not found".to_owned(),
            ));
        }
        Ok(ir)
    }
}

fn install_split_tight_cli(machine: &mut vm::Vm) {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    let mut registry = vm::HostFunctionRegistry::new();
    pd_vm_compat_frontends::runtime::array::typescript_array_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("array host module");
    pd_vm_compat_frontends::runtime::array::typescript_owned_array_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("owned array host module");
    pd_vm_compat_frontends::runtime::array::typescript_array_snapshot_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("array snapshot host module");
    pd_vm_compat_frontends::runtime::scalar_math::typescript_scalar_math_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("scalar math host module");
    pd_vm_compat_frontends::runtime::scalar_error::typescript_error_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("scalar error host module");
    registry
        .bind_vm_cached(machine)
        .expect("public CLI registry should bind");
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    pd_vm_compat_frontends::runtime::array::initialize_typescript_owned_arrays(
        machine,
        pd_vm_compat_frontends::runtime::array::OwnedArrayLimits::default(),
    )
    .expect("owned array initialization");
    machine.set_fuel(20_000_000);
}

fn run_split_tight_source(source: &str, force_fail: bool) -> bool {
    let plugin: &'static SplitTightMemoryPlugin =
        Box::leak(Box::new(SplitTightMemoryPlugin { force_fail }));
    let options = javascript_es5_cli_compile_options().with_source_plugin(plugin);
    let issued = vm::compile_source_with_flavor_and_options_with_capture_certification(
        source,
        vm::SourceFlavor::Plugin(vm::FrontendId::new(SPLIT_TIGHT_PLUGIN_ID)),
        options,
    )
    .expect("tight-memory split compilation");
    let mut machine = issued.into_vm().expect("tight-memory split VM");
    install_split_tight_cli(&mut machine);
    match machine.run() {
        Ok(VmStatus::Halted) => {}
        Ok(other) => panic!("tight-memory split did not halt: {other:?}"),
        Err(error) => panic!(
            "tight-memory split refused through host error instead of managed error: {error:?} ip={} stack={:?}",
            machine.ip(),
            machine.stack()
        ),
    }
    assert_eq!(machine.aot_exec_count(), 0);
    assert_eq!(machine.jit_native_exec_count(), 0);
    let last = machine.stack().last().expect("tight-memory split result");
    let Value::Map(fields) = last else {
        panic!("tight-memory split result is not boxed: {last:?}");
    };
    assert_eq!(
        fields.get(&Value::string("tag")),
        Some(&Value::Int(2)),
        "tight-memory split Boolean tag"
    );
    match fields.get(&Value::string("flag")) {
        Some(Value::Bool(flag)) => *flag,
        other => panic!("tight-memory split flag: {other:?}"),
    }
}

/// Over-capacity split under a nearly full live heap. The managed refusal
/// must return the reserved InternalError template instead of calling
/// `node_begin` on the error path and hitting a host assertion. The test-only
/// plugin moves the heap watermark to one cell below the physical ceiling and
/// empties the raw free list at the start of the refusal arm, so the error
/// path itself runs with no allocatable space. The catch performs no
/// allocation, so the managed error must still arrive.
#[test]
fn regexp_cew38_split_tight_memory_managed_error() {
    let pattern254 = format!("{}{}", "(".repeat(254), format!(".{}", ")".repeat(254)));
    let subject = "a".repeat(52);
    let script = format!(
        r#"
var splitTightCaught = false;
try {{
    "{subject}".split(/{pattern254}/);
}} catch (splitTightError) {{
    splitTightCaught = true;
}}
splitTightCaught;
"#
    );
    let caught = run_split_tight_source(&script, false);
    assert!(
        caught,
        "tight-memory split must return the managed catchable error"
    );
}

/// Non-bound InternalError fallback shape: the source never names
/// `InternalError`, yet the caught error must still expose the mqjs
/// observable shape: inherited `name`/`message`, no own `name`, a prototype
/// distinct from `Error.prototype` with its own `name`, and a constructor
/// whose `.prototype` is that prototype.
#[test]
fn regexp_cew38_split_unbound_internal_error_shape() {
    let ok = run_split_tight_source(
        r#"
var splitShapeOk = false;
try {
    "abcdefghij".split("");
    splitShapeOk = false;
} catch (splitShapeError) {
    var splitShapeProto = Object.getPrototypeOf(splitShapeError);
    var splitShapeCtor = splitShapeError.constructor;
    splitShapeOk = true;
    if (splitShapeError.name !== "InternalError") splitShapeOk = false;
    if (splitShapeError.message !== "out of memory") splitShapeOk = false;
    if (typeof splitShapeError !== "object") splitShapeOk = false;
    if (Object.prototype.toString.call(splitShapeError) !== "[object Error]") splitShapeOk = false;
    if (splitShapeError.toString() !== "InternalError: out of memory") splitShapeOk = false;
    if (splitShapeError.hasOwnProperty("name") !== false) splitShapeOk = false;
    if (splitShapeError.hasOwnProperty("message") !== false) splitShapeOk = false;
    if (splitShapeProto === Object.getPrototypeOf(TypeError.prototype)) splitShapeOk = false;
    if (splitShapeProto.name !== "InternalError") splitShapeOk = false;
    if (splitShapeProto.hasOwnProperty("name") !== true) splitShapeOk = false;
    if (splitShapeProto.hasOwnProperty("constructor") !== true) splitShapeOk = false;
    if (splitShapeProto.constructor !== splitShapeCtor) splitShapeOk = false;
    if (typeof splitShapeCtor !== "function") splitShapeOk = false;
    if (splitShapeCtor.name !== "InternalError") splitShapeOk = false;
    if (splitShapeCtor.prototype !== splitShapeProto) splitShapeOk = false;
}
splitShapeOk;
"#,
        true,
    );
    assert!(ok, "non-bound InternalError fallback shape must match mqjs");
}

/// Computed-key `split` under the same tight-memory fixture. The key expression
/// `"sp" + "lit"` is a compile-time constant string concatenation, so it folds
/// to the exact name `split` and takes the precise named String route; no
/// runtime key discovery is admitted. The folded-name scan must still select
/// the reserve, and the capacity-refusal branch returns the reserved managed
/// `InternalError` instead of reaching any terminal dispatch assertion. A
/// constant String computed key keeps the precise literal route and still
/// returns the ordinary parts Array.
#[test]
fn regexp_cew38_split_computed_key_tight_memory_managed_error() {
    let pattern254 = format!("{}{}", "(".repeat(254), format!(".{}", ")".repeat(254)));
    let subject = "a".repeat(52);
    let script = format!(
        r#"
var splitComputedLiteral = "a,b"["split"](",");
var splitComputedLiteralOk = splitComputedLiteral.length === 2
    && splitComputedLiteral[0] === "a" && splitComputedLiteral[1] === "b";
var splitComputedFolded = "a,b"["sp" + "lit"](",");
var splitComputedFoldedOk = splitComputedFolded.length === 2
    && splitComputedFolded[0] === "a" && splitComputedFolded[1] === "b";
var splitComputedNested = "a,b"[("s" + "p") + "lit"](",");
var splitComputedNestedOk = splitComputedNested.length === 2
    && splitComputedNested[0] === "a" && splitComputedNested[1] === "b";
var splitComputedKeyCaught = false;
try {{
    var splitComputedSubject = "{subject}";
    splitComputedSubject["sp" + "lit"](/{pattern254}/);
}} catch (splitComputedKeyError) {{
    splitComputedKeyCaught = splitComputedKeyError.name === "InternalError"
        && splitComputedKeyError.message === "out of memory";
}}
splitComputedLiteralOk && splitComputedFoldedOk && splitComputedNestedOk
    && splitComputedKeyCaught;
"#
    );
    let ok = run_split_tight_source(&script, false);
    assert!(
        ok,
        "computed-key split must return the managed failure"
    );
}

/// The unbound private `InternalError` constructor is reachable through the
/// caught split refusal's prototype `constructor` row. Calling it must publish
/// a fresh Error-branded instance on that same private prototype, with the
/// private constructor identity, inherited `name`, no own `name`/`message`,
/// and the first actual as its message (`""` when absent or Undefined; non-Strings
/// convert through the ordinary String-hint ToString). This is the mqjs
/// observable shape of `new InternalError(message)`.
///
/// The `new` form is exercised through a formal parameter, the existing
/// runtime-gated admission: `new F(argument)` accepts the reserved private
/// constructor at run time exactly like a source function. The member callee
/// spelling `new caughtError.constructor(...)` stays a compile-time refusal
/// (see the refusal test below); it is not a general constructor-call widening.
#[test]
fn regexp_cew38_split_unbound_internal_error_constructor_dispatch() {
    let ok = run_split_tight_source(
        r#"
function splitMakeInternalError(F, argument) { return new F(argument); }
var splitCtorOk = false;
try {
    "abcdefghij".split("");
    splitCtorOk = false;
} catch (splitCtorError) {
    var splitCtorProto = Object.getPrototypeOf(splitCtorError);
    var splitCtor = splitCtorError.constructor;
    var splitCalled = splitCtor("x");
    var splitNew = splitMakeInternalError(splitCtor, "y");
    var splitEmpty = splitCtor();
    var splitNewEmpty = splitMakeInternalError(splitCtor);
    var splitNumber = splitCtor(7);
    splitCtorOk = true;
    if (typeof splitCtor !== "function") splitCtorOk = false;
    if (splitCtor.prototype !== splitCtorProto) splitCtorOk = false;
    if (splitCtor.length !== 1) splitCtorOk = false;
    if (splitCtor.name !== "InternalError") splitCtorOk = false;
    if (Object.getPrototypeOf(splitCalled) !== splitCtorProto) splitCtorOk = false;
    if (splitCalled.constructor !== splitCtor) splitCtorOk = false;
    if (splitCalled.name !== "InternalError") splitCtorOk = false;
    if (splitCalled.message !== "x") splitCtorOk = false;
    if (splitCalled.hasOwnProperty("message")) splitCtorOk = false;
    if (splitCalled.hasOwnProperty("name")) splitCtorOk = false;
    if (Object.prototype.toString.call(splitCalled) !== "[object Error]") splitCtorOk = false;
    if (splitCalled.toString() !== "InternalError: x") splitCtorOk = false;
    if (Object.getPrototypeOf(splitNew) !== splitCtorProto) splitCtorOk = false;
    if (splitNew.constructor !== splitCtor) splitCtorOk = false;
    if (splitNew.message !== "y") splitCtorOk = false;
    if (splitNew.toString() !== "InternalError: y") splitCtorOk = false;
    if (splitEmpty.message !== "") splitCtorOk = false;
    if (splitEmpty.toString() !== "InternalError: ") splitCtorOk = false;
    if (splitNewEmpty.message !== "") splitCtorOk = false;
    if (splitNumber.message !== "7") splitCtorOk = false;
    if (splitCalled === splitNew) splitCtorOk = false;
}
splitCtorOk;
"#,
        true,
    );
    assert!(
        ok,
        "unbound private InternalError constructor call/new must match mqjs"
    );
    if let Some(mqjs) = std::env::var_os("REGEXP_MICRO_MQJS") {
        assert_pinned_mqjs(Path::new(&mqjs));
        check_micro(
            r#"
var ctorShape = false;
var proto = InternalError.prototype;
var ctor = InternalError;
var made = ctor("x");
var newer = new ctor("y");
var empty = ctor();
ctorShape = typeof ctor === "function" && ctor.prototype === proto
    && ctor.length === 1 && ctor.name === "InternalError"
    && Object.getPrototypeOf(made) === proto && made.constructor === ctor
    && made.name === "InternalError" && made.message === "x"
    && !made.hasOwnProperty("message") && !made.hasOwnProperty("name")
    && Object.prototype.toString.call(made) === "[object Error]"
    && made.toString() === "InternalError: x"
    && Object.getPrototypeOf(newer) === proto && newer.constructor === ctor
    && newer.message === "y" && empty.message === "";
ctorShape;
"#,
            &[("unbound-internal-error-constructor", true)],
        );
    }
}

/// The private constructor member never widens `new` admission. A member callee
/// stays outside the admitted source-construct slice even when the member is
/// named `constructor` and the split reservation is live: an unrelated object's
/// `constructor` can be an arbitrary source function, and the caught split
/// error's own `constructor` row is only a run-time value. Both must keep the
/// compile-time refusal; only the formal-parameter admission can hand the
/// reserved private constructor to the construct helper at run time.
#[test]
fn regexp_cew38_private_constructor_member_new_is_refused() {
    for (label, source) in [
        (
            "unrelated-object-constructor",
            "var unrelatedCtor = {constructor: function () { return 1; }};\nnew unrelatedCtor.constructor();\n",
        ),
        (
            "unrelated-literal-constructor",
            "var unrelatedLiteral = {};\nnew unrelatedLiteral.constructor();\n",
        ),
        (
            "caught-split-constructor",
            "var caughtCtorOk = false;\ntry {\n    \"abcdefghij\".split(\"\");\n} catch (caughtCtorError) {\n    new caughtCtorError.constructor(\"x\");\n}\ncaughtCtorOk;\n",
        ),
    ] {
        let error = match compile_javascript_es5_source(source) {
            Ok(_) => panic!("{label}: member-callee new must stay refused"),
            Err(error) => error,
        };
        let text = format!("{error:?}");
        assert!(
            text.contains("unsupported JavaScript ES5 P0 primitive expression"),
            "{label}: member-callee new must keep the source-construct refusal: {text}"
        );
    }
}

/// An unresolved computed key never reaches the String prepared read: the key
/// name is only known at run time, so the member-call refusal stays in place.
/// The scan still sets the conservative `string_split_used` reservation, but
/// no admitted code path can reach split capacity without the reserved error
/// because this call never compiles at all.
#[test]
fn regexp_cew38_unresolved_computed_string_call_is_refused() {
    let source = r#"
var splitUnresolvedKey = "sp" + "lit";
"abcdefghij"[splitUnresolvedKey]("");
"#;
    let error = match compile_javascript_es5_source(source) {
        Ok(_) => panic!("an unresolved computed call on a String receiver must not be admitted"),
        Err(error) => error,
    };
    let text = format!("{error:?}");
    assert!(
        text.contains("P0 plain-object member reads require an object receiver"),
        "unresolved computed String-receiver call must keep the receiver refusal: {text}"
    );
}

/// An unresolved computed member key selects the split reservation even when
/// the source never reaches `split`. The reservation is permanent-root only:
/// ordinary object and Array computed reads must keep their exact behavior.
#[test]
fn regexp_cew38_computed_key_without_split_still_runs() {
    check_compat(
        r#"
var computedObject = {alpha: 7};
var computedKey = "al" + "pha";
var computedArray = [4, 5];
var computedIndex = 1;
computedObject[computedKey] === 7 && computedArray[computedIndex] === 5;
"#,
        &[("computed-key-without-split", true)],
    );
}
