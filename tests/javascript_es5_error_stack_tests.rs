//! `API:Error.prototype.stack`: pinned MicroQuickJS has one getter-only own
//! row on `Error.prototype`. The row is demand-gated: a program that never
//! spells `.stack` or `hasOwnProperty("stack")` does not install it.
//!
//! Computed `["stack"]` and `"stack" in` also select the row, but this
//! frontend's computed-member and `in` lowerers do not return for a string
//! key (pre-existing; `e["message"]` and `"message" in` hang the same way).
//! Those spellings stay in the demand scan and out of the executable tests.
//!
//! The frame text is one realm template in the pinned shape
//! `    at <eval> (<cmdline>:1:1)\n`. This frontend has no backtrace walker,
//! so the column is not the construct site, a callee is not named, and the
//! getter's own TypeError does not grow an `at get stack (native)` frame.
//! Every branded error, including a thrown TypeError, returns that template.

const PROBE_FUEL: u64 = 40_000_000;
const STACK_TEXT: &str = "    at <eval> (<cmdline>:1:1)\\n";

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

fn assert_mask(label: &str, source: &str, expected: u32) {
    let mask = run_mask(source);
    eprintln!("{label}={mask} expected={expected}");
    assert_eq!(mask, expected, "{label}");
}

#[test]
fn error_stack_is_absent_until_named() {
    // This source must not spell the property. An always-installed enumerable
    // row would make Object.keys length 1.
    assert_mask(
        "absent",
        r#"
var e = new Error("boom");
var k = Object.keys(Object.getPrototypeOf(e));
var hits = 0;
if (k.length === 0) { hits = hits + 1; }
if (e.message === "boom") { hits = hits + 2; }
hits;
"#,
        3,
    );
}

#[test]
fn error_stack_is_a_getter_only_prototype_accessor() {
    let source = format!(
        r#"
var hits = 0;
var e = new Error("boom");
var s = e.stack;
if (typeof s === "string") {{ hits = hits + 1; }}
if (s === "{STACK_TEXT}") {{ hits = hits + 2; }}
if (Object.getPrototypeOf(e).hasOwnProperty("stack") === true) {{ hits = hits + 8; }}
if (e.hasOwnProperty("stack") === false) {{ hits = hits + 16; }}
if (TypeError.prototype.hasOwnProperty("stack") === false) {{ hits = hits + 32; }}
var k = Object.keys(Object.getPrototypeOf(e));
if (k.length === 1) {{ hits = hits + 64; }}
var removed = delete e.stack;
if (removed === true) {{ hits = hits + 128; }}
if (e.stack === "{STACK_TEXT}") {{ hits = hits + 256; }}
try {{ var q = Object.getPrototypeOf(e).stack; }} catch (x) {{
    hits = hits + 512;
    if (x.name === "TypeError") {{ hits = hits + 1024; }}
    if (x.message === "not an Error object") {{ hits = hits + 2048; }}
    if (x.stack === "{STACK_TEXT}") {{ hits = hits + 4096; }}
}}
hits;
"#
    );
    assert_mask("getter", &source, 8187);
}

#[test]
fn error_stack_setter_sloppy() {
    let source = format!(
        r#"
var e = new Error("boom"); var hits = 0;
try {{ e.stack = "z"; }} catch (err) {{
    hits = hits + 1;
    if (err.name === "TypeError") {{ hits = hits + 2; }}
    if (err.message === "not a function") {{ hits = hits + 4; }}
}}
if (e.stack === "{STACK_TEXT}") {{ hits = hits + 8; }}
if (e.hasOwnProperty("stack") === false) {{ hits = hits + 16; }}
hits;
"#
    );
    assert_mask("setter-sloppy", &source, 31);
}

#[test]
fn error_stack_setter_strict() {
    let source = format!(
        r#"
"use strict";
var e = new Error("boom"); var hits = 0;
try {{ e.stack = "z"; }} catch (err) {{
    hits = hits + 1;
    if (err.name === "TypeError") {{ hits = hits + 2; }}
    if (err.message === "not a function") {{ hits = hits + 4; }}
}}
if (e.stack === "{STACK_TEXT}") {{ hits = hits + 8; }}
if (e.hasOwnProperty("stack") === false) {{ hits = hits + 16; }}
hits;
"#
    );
    assert_mask("setter-strict", &source, 31);
}

#[test]
fn error_stack_function_body_mention_installs_the_row() {
    let source = format!(
        r#"
function f() {{ return new Error("boom").stack; }}
var s = f();
var hits = 0;
if (s === "{STACK_TEXT}") {{ hits = hits + 1; }}
hits;
"#
    );
    assert_mask("function-body", &source, 1);
}
