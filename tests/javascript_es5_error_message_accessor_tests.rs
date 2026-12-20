//! `API:Error.prototype.message`: the pinned MicroQuickJS reference has one
//! getter-only own row on `Error.prototype`. The Error instance holds the
//! message internally. Subclass prototypes inherit the accessor; a receiver
//! without the Error instance brand gets a guest TypeError when the getter runs.

const PROBE_FUEL: u64 = 40_000_000;

fn with_big_stack<T: Send + 'static>(body: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(33_554_432)
        .spawn(body)
        .unwrap()
        .join()
        .unwrap()
}

fn run_mask(source: &str) -> u32 {
    let source = source.to_owned();
    with_big_stack(move || {
        let mut machine =
            pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(&source)
                .unwrap_or_else(|error| panic!("source={source:?} {error:?}"));
        machine.set_jit_config(vm::JitConfig {
            enabled: false,
            ..*machine.jit_config()
        });
        machine.set_fuel(PROBE_FUEL);
        let status = machine.run();
        assert!(
            matches!(status, Ok(vm::VmStatus::Halted)),
            "source={source:?} must halt: {status:?} stack={:?}",
            machine.stack()
        );
        let Some(vm::Value::Map(map)) = machine.stack().last() else {
            panic!(
                "source={source:?} must return a Number box: {:?}",
                machine.stack()
            );
        };
        assert_eq!(map.get(&vm::Value::string("tag")), Some(&vm::Value::Int(3)));
        let Some(vm::Value::Float(number)) = map.get(&vm::Value::string("number")) else {
            panic!("source={source:?} must return a Float payload");
        };
        assert!((0.0..=f64::from(u32::MAX)).contains(number) && number.fract() == 0.0);
        *number as u32
    })
}

// Each addition is an independent witness. Bit numbers below are zero-based.
// The `instanceof` admission probe is separate so a rejected operator cannot
// hide any runtime result. Setter and prototype keys have separate receipts.
const MESSAGE_ACCESSOR_PROGRAM: &str = r#"
var hits = 0;
var e = new Error("boom");
if (e.message === "boom") { hits = hits + 1; }
if (e.hasOwnProperty("message") === false) { hits = hits + 2; }
if (Object.keys(e).length === 0) { hits = hits + 4; }
if (e.toString() === "Error: boom") { hits = hits + 8; }
var removed = delete e.message;
if (removed === true) { hits = hits + 16; }
if (e.message === "boom") { hits = hits + 32; }
var p = Object.getPrototypeOf(e);
if (p.hasOwnProperty("message") === true) { hits = hits + 64; }
try { var q = p.message; } catch (x) {
    hits = hits + 128;
    if (x.name === "TypeError") { hits = hits + 256; }
    if (x.message === "not an Error object") { hits = hits + 512; }
}
if (TypeError.prototype.hasOwnProperty("message") === false) { hits = hits + 1024; }
var o = { a: 1 };
if (o.message === undefined) { hits = hits + 2048; }
hits;
"#;

const LABELS: [&str; 12] = [
    "instance reads the constructor message", // bit 0
    "instance has no own message row",        // bit 1
    "Object.keys(instance) is empty",         // bit 2
    "toString() composes name and message",   // bit 3
    "delete e.message returns true",          // bit 4
    "instance still reads the original message after delete", // bit 5
    "Object.getPrototypeOf(e) owns the message row", // bit 6
    "reading the prototype's message throws", // bit 7
    "prototype read exception has name TypeError", // bit 8
    "prototype read exception has message not an Error object", // bit 9
    "TypeError.prototype has no own message row", // bit 10
    "a plain object's message is undefined",  // bit 11
];

#[test]
fn error_message_is_a_getter_only_prototype_accessor() {
    let mask = run_mask(MESSAGE_ACCESSOR_PROGRAM);
    // Literal oracle from the pinned Micro run, independent of LABELS.len().
    let expected = 4095;
    eprintln!("mask={mask} expected={expected}");
    for (bit, label) in LABELS.iter().enumerate() {
        let weight = 1 << bit;
        eprintln!(
            "bit {bit:2} ({weight:4}) {} {label}",
            if mask & weight != 0 { "PASS" } else { "FAIL" }
        );
    }
    assert_eq!(mask, expected, "guest message accessor witnesses");
}

#[test]
fn error_message_setter_sloppy() {
    let actual = run_mask(r#"
var e = new Error("boom"); var hits = 0;
try { e.message = "z"; } catch (err) {
    hits = hits + 1;
    if (err.name === "TypeError") { hits = hits + 2; }
    if (err.message === "not a function") { hits = hits + 4; }
}
if (e.message === "boom") { hits = hits + 8; }
if (e.hasOwnProperty("message") === false) { hits = hits + 16; }
hits;
"#);
    eprintln!("setter-sloppy={actual} expected=31");
    assert_eq!(actual, 31);
}

#[test]
fn error_message_setter_strict() {
    let actual = run_mask(r#"
"use strict";
var e = new Error("boom"); var hits = 0;
try { e.message = "z"; } catch (err) {
    hits = hits + 1;
    if (err.name === "TypeError") { hits = hits + 2; }
    if (err.message === "not a function") { hits = hits + 4; }
}
if (e.message === "boom") { hits = hits + 8; }
if (e.hasOwnProperty("message") === false) { hits = hits + 16; }
hits;
"#);
    eprintln!("setter-strict={actual} expected=31");
    assert_eq!(actual, 31);
}

#[test]
fn error_message_keys_shape() {
    let actual = run_mask(r#"
var e = new Error("boom"); var k = Object.keys(Object.getPrototypeOf(e)); var j = k.join(","); var hits = 0;
if (j === "toString,name,message,stack,constructor") { hits = hits + 1; }
if (k.length === 0) { hits = hits + 2; }
hits;
"#);
    eprintln!("keys-shape={actual} expected=2");
    assert_eq!(actual, 2);
}

#[test]
fn error_message_own_shadow() {
    let actual = run_mask(r#"
var e = new Error("boom");
Object.defineProperty(e, "message", { value: "z", writable: true, enumerable: true, configurable: true });
e.message = "w";
var result = e.message + "/" + e.hasOwnProperty("message") + "/" + e.toString();
result += "/" + (delete e.message) + "/" + e.message;
var hit = 0;
if (result === "w/true/Error: boom/true/boom") { hit = 1; }
hit;
"#);
    assert_eq!(actual, 1, "w/true/Error: boom/true/boom");
    eprintln!("own-shadow=w/true/Error: boom/true/boom");
}

#[test]
fn error_message_ordinary_getter_only_put() {
    assert_eq!(run_mask(r#"
var o = {};
Object.defineProperty(o, "message", { get: function () { return 1; } });
var result = 0;
try { o.message = 2; } catch (err) { result = -1; }
if (o.message === 1) { result = result + 1; }
result;
"#), 1);
}

#[test]
fn error_message_put_catches_inherited_builtin_row() {
    assert_eq!(run_mask(r#"
var p = Object.getPrototypeOf(TypeError.prototype);
var o = Object.create(p);
var key = 'mes' + 'sage';
var hits = 0;
try { p.message = 1; } catch (err) {
    if (err.name === 'TypeError') hits = hits + 1;
    if (err.message === 'not a function') hits = hits + 2;
    if (!err.hasOwnProperty('message')) hits = hits + 4;
}
try { o[key] = 1; } catch (err) {
    if (err.name === 'TypeError') hits = hits + 8;
    if (err.message === 'not a function') hits = hits + 16;
    if (!err.hasOwnProperty('message')) hits = hits + 32;
}
if (!o.hasOwnProperty('message')) hits = hits + 64;
hits;
"#), 127);
}

#[test]
fn error_new_expression_as_member_base_and_argument() {
    let actual = run_mask(r#"
function readName(err) { return err.name; }
var hits = 0;
if ((new Error('x')).name === 'Error') { hits = hits + 1; }
if ((new TypeError('y')).message === 'y') { hits = hits + 2; }
var e = new Error('z');
if (e.name === 'Error') { hits = hits + 4; }
if (e.message === 'z') { hits = hits + 32; }
if (((new Error('w')).stack === undefined) === false) { hits = hits + 8; }
if (readName(new Error('x')) === 'Error') { hits = hits + 16; }
hits;
"#);
    assert_eq!(actual, 63);
}
