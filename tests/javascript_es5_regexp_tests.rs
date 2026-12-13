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
var g = /a/g;
var p = Object.getPrototypeOf(r);
var globalFlags = g.flags === "g";
globalFlags;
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
            ("globalFlags", true, false),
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
fn fixed_micro_regexp_difference_global_state_machine() {
    // Guard the Micro trace from Compat's missing global method. The guest
    // TypeError is checked separately and never treated as a test miss.
    differences(
        r#"
var r = /a/g;
var globalInitial = r.lastIndex === 0;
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
var start = callable ? (r.lastIndex = 1, r.lastIndex) : undefined;
var anchoredHit = callable ? r.test("aa") : undefined;
var anchored = start === 1 && anchoredHit === true && r.lastIndex === 2;
anchored;
"#,
        &[
            ("globalInitial", true, false),
            ("end", true, false),
            ("reset", true, false),
            ("retry", true, false),
            ("anchored", true, false),
        ],
    );
}

#[test]
fn fixed_micro_regexp_difference_global_test_type_error() {
    differences(
        r#"
var r = /a/g;
var rejected = false;
try { r.test("xa"); } catch (badTest) { rejected = badTest.name === "TypeError"; }
typeof r.test === "undefined" && rejected;
"#,
        &[("global-test-absent-and-call-throws", false, true)],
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
