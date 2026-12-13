//! Finite RegExp witnesses pinned to bellard/mquickjs `6d4d7eb6b99011d5aab6e88a9b99e8fd4d86c6e9`.
//! Default runs replay the pinned expectations against Compat. For live comparison,
//! build `mqjs` at that revision and run with its absolute path:
//! `REGEXP_MICRO_MQJS=/path/to/mqjs cargo test --locked --test javascript_es5_regexp_tests -- --nocapture`.

use std::{fmt::Write, path::Path, process::Command};

use pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source;
use vm::{SourcePathError, Value, VmStatus};

type Point = (&'static str, bool);

fn check_micro(script: &str, points: &[Point]) {
    let Some(mqjs) = std::env::var_os("REGEXP_MICRO_MQJS") else {
        return;
    };
    assert!(
        Path::new(&mqjs).is_absolute(),
        "REGEXP_MICRO_MQJS must be an absolute path"
    );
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
    let label = points[0].0;
    let mut machine = compile_javascript_es5_source(script)
        .unwrap_or_else(|error| panic!("{label}: unexpected Compat compile error: {error:?}"));
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(10_000_000);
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
fn fixed_micro_regexp_difference_metadata_and_non_global_index() {
    differences(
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
            ("metadataOnPrototype", true, false),
            ("nonGlobalInitial", true, false),
            ("nonGlobalUnchanged", true, false),
        ],
    );
}

#[test]
fn fixed_micro_regexp_difference_prototype_receiver_brand() {
    differences(
        r#"
var p = Object.getPrototypeOf(/a/);
var sourceBrand = false;
var flagsBrand = false;
var indexBrand = false;
try { p.source; } catch (badSource) { sourceBrand = badSource.name === "TypeError"; }
try { p.flags; } catch (badFlags) { flagsBrand = badFlags.name === "TypeError"; }
try { p.lastIndex; } catch (badIndex) { indexBrand = badIndex.name === "TypeError"; }
sourceBrand && flagsBrand && indexBrand;
"#,
        &[("prototype-accessors-reject-unbranded-receiver", true, false)],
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
fn fixed_micro_regexp_difference_global_search_match_domain() {
    // The admitted `/a/g` value is a real RegExp, but global `search`/`match`
    // stay outside this slice; the frontend keeps the managed TypeError while
    // the reference answers the first match. The fixed Micro side is the
    // oracle for that difference.
    differences(
        r#"
var r = /a/g;
function domain(regexObject) {
    try {
        var found = "xa".search(regexObject);
        var matched = "xa".match(regexObject);
        return found === 1 && matched !== null && matched.length === 1 && regexObject.lastIndex === 0;
    } catch (caughtSearch) {
        return false;
    }
}
var works = domain(r);
works;
"#,
        &[("global-search-match-domain", true, false)],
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
