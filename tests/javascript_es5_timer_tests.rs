//! ES5 `setTimeout` / `clearTimeout` integration tests.
//!
//! Every test drives the real JavaScript ES5 frontend, the real
//! `compat_timer` catalog and registry, the real owned-argument transfer
//! (`take_arg`), and the real post-script drain on the source VM. The pinned
//! reference is MicroQuickJS `6d4d7eb6` (`mqjs`), whose `js_setTimeout` is
//! `setTimeout(callback, delay)`: callback first, `ToInt32` on the optional
//! second argument, `undefined` from `clearTimeout`, and a 16-slot table whose
//! seventeenth live registration raises `InternalError: too many timers`.
//!
//! Compilation of the ES5 prelude dominates wall-clock here (several minutes
//! per program in a debug build), so each test compiles as few programs as it
//! can and the multi-case scripts are deliberate.
//!
//! Callback execution model:
//! - A callback runs after the script, on the *source* VM, through
//!   `Vm::start_callable` on the adapter closure the call site emitted, with
//!   fuel recharged before every callback. Core's isolated
//!   `spawn_owned_callable_vm` is not used: it builds a fresh resource table and
//!   would reject the adapter's captured realm carrier with
//!   `resource_handle_wrong_table` before the body ran.
//! - The drain re-selects the next `(due_ms, id)` slot after every callback, so
//!   a callback may cancel a live slot (`clearTimeout` inside a callback) and a
//!   timer registered by a callback runs in the *same* drain. `runtime::timer`
//!   unit tests (`timer_tests.rs`) prove both on fixture IR, where no realm is
//!   involved.
//! - The adapter raises the realm's own fatal `uncaught JavaScript throw` host
//!   error when the callback's dispatch completes with a `throw`, so a throwing
//!   callback is reported against its slot instead of vanishing.
//!
//! Realm-reference lifetime: a transferred callback is a guest function
//! record (`ref_slot` + `generation`) that the timer host holds inside a Core
//! adapter value. The realm collector cannot see that Core value, and the
//! call expression's own root entry is released right after registration, so
//! each registration pins the record in the permanent bottom intrinsic frame
//! at `timer_pin_base + slot` (`prelude::timer::pin_callback`). The permanent
//! frame is never popped before owner teardown, so the slot/generation stays
//! current through collections and through the post-Halt drain, including
//! callbacks registered by a callback whose activation frame has already
//! left. `clearTimeout` drops a pin only when the host reports that it really
//! released that live slot; an ignored handle (already cancelled, out of
//! range, or the running callback's own slot) leaves the pin in place.
//!
//! The drain releases a slot id before it starts that callback, so a
//! `setTimeout` from inside the body takes the id over and rewrites that slot
//! pin. The running callback therefore also pins *itself* at a separate entry
//! past the slot range (`prelude::timer::running_pin`,
//! `timer_pin_base + TIMER_RUNNING_PIN`) for the whole of its body, which no
//! registration and no `clearTimeout` can address. A forced `gc()` between
//! registration and drain therefore cannot invalidate a pending callback, and
//! a forced `gc()` inside a draining callback cannot invalidate the running
//! callback's own record.
//!
//! Remaining pinned-behavior boundaries:
//! - `setTimeout()` with no callback is a runtime `TypeError` in the pinned
//!   reference; this frontend refuses it at compile time (static refusal).
//!   `clearTimeout()` with no handle is **not** refused: the pinned reference
//!   reads `argv[0]` as undefined, whose `ToInt32` is zero, so it cancels
//!   slot 0, and this slice emits exactly that.
//! - Arity beyond the pinned two reads is tolerated the way the pinned
//!   reference tolerates it: every extra actual is evaluated left to right
//!   for its side effects and then ignored.
//! - Timer callback values (`typeof setTimeout`) are not first-class in this
//!   slice: a bare read resolves to `undefined` and publishes no realm
//!   function node (see `prelude::timer` and the reference lowering).
//! - The seventeenth live registration raises a fatal host error
//!   (`too many timers`); this frontend's `try/catch` does not intercept host
//!   errors from the timer import, so the run fails instead of the pinned
//!   catchable `InternalError`.
//! - A failing script runs no callbacks: both product routes report the error
//!   and stop before the drain.

use std::sync::Arc;

use pd_vm_compat_frontends::javascript::cli::{
    compile_javascript_es5_timer_source, run_javascript_es5_with_timers,
};
use pd_vm_compat_frontends::runtime::timer::{Es5TimerBackend, TimerCallbackFailure};
use vm::Value;

const STACK: usize = 33_554_432;

/// The realm's fatal throw text, carried inside the recorded
/// `VmError::HostError` rendering (`host error: uncaught JavaScript throw`).
const UNCAUGHT_THROW: &str = "uncaught JavaScript throw";

struct TimerTestRun {
    output: String,
    failures: Vec<TimerCallbackFailure>,
    completion: Option<Value>,
    pending_after_drain: usize,
}

fn run(source: String) -> TimerTestRun {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || {
            let ran = run_javascript_es5_with_timers(&source)
                .unwrap_or_else(|error| panic!("compile/run {source:?}: {error}"));
            TimerTestRun {
                output: ran.output().to_string(),
                failures: ran.backend().callback_failures(),
                completion: ran.machine().stack().last().cloned(),
                pending_after_drain: ran.backend().pending_count(),
            }
        })
        .expect("timer test thread")
        .join()
        .expect("timer test thread panics surface")
}

fn failed_slots(failures: &[TimerCallbackFailure]) -> Vec<i32> {
    failures.iter().map(|failure| failure.slot).collect()
}

fn field(value: &Value, name: &str) -> Value {
    let Value::Map(map) = value else {
        panic!("boxed value: {value:?}")
    };
    map.get(&Value::string(name))
        .unwrap_or_else(|| panic!("missing {name} in {value:?}"))
        .clone()
}

fn assert_true(run: &TimerTestRun) {
    let completion = run.completion.as_ref().expect("completion value");
    assert_eq!(field(completion, "tag"), Value::Int(2), "{completion:?}");
    assert_eq!(
        field(completion, "flag"),
        Value::Bool(true),
        "{completion:?}"
    );
}

/// Script-side output only: everything up to the first drained callback. A
/// callback that cannot run leaves the prefix intact, so the prefix is the part
/// these tests can assert until the realm reference boundary is closed.
fn assert_script_output(run: &TimerTestRun, expected_prefix: &str) {
    assert!(
        run.output.starts_with(expected_prefix),
        "script output prefix mismatch:\n  left:  {:?}\n  right: {:?}\n  failures: {:?}",
        run.output,
        expected_prefix,
        run.failures
    );
}

#[test]
fn sixteen_slots_are_lowest_free_and_drained_in_order() {
    // The seventeenth live timer aborts the script (the host error is not
    // catchable through this frontend's `try/catch`; see the module header),
    // so the ceiling is asserted by the separate test below. Slot assignment is
    // observable in the script's own `handles` line; the per-slot `cb<n>`
    // lines depend on callback bodies and are asserted by
    // `sixteen_callbacks_run_bodies_in_slot_order`.
    let slots = run(
        "\
         function probe(n) { return function () { print('cb' + n); }; }\
         var handles = '';\
         for (var i = 0; i < 16; i++) { handles = handles + setTimeout(probe(i), 0) + (i === 15 ? '' : ','); }\
         print('handles=' + handles);\
         handles === '0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15';"
            .to_string(),
    );
    assert_script_output(
        &slots,
        "handles=0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15\n",
    );
    assert_eq!(slots.pending_after_drain, 0);
    assert_true(&slots);
}

#[test]
fn sixteen_callbacks_run_bodies_in_slot_order() {
    let slots = run(
        "\
         function probe(n) { return function () { print('cb' + n); }; }\
         var handles = '';\
         for (var i = 0; i < 16; i++) { handles = handles + setTimeout(probe(i), 0) + (i === 15 ? '' : ','); }\
         print('handles=' + handles);\
         handles === '0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15';"
            .to_string(),
    );
    assert_eq!(
        slots.output,
        "handles=0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15\n\
         cb0\ncb1\ncb2\ncb3\ncb4\ncb5\ncb6\ncb7\ncb8\ncb9\ncb10\ncb11\ncb12\ncb13\ncb14\ncb15\n"
    );
    assert!(slots.failures.is_empty(), "{:?}", slots.failures);
}

#[test]
fn seventeenth_live_timer_is_a_fatal_too_many_timers_error() {
    let result = std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(|| {
            let source = "\
                 for (var i = 0; i < 16; i++) { setTimeout(function () {}, 0); }\
                 setTimeout(function () {}, 0);";
            run_javascript_es5_with_timers(source)
                .err()
                .map(|error| error.to_string())
        })
        .expect("seventeenth thread")
        .join()
        .expect("seventeenth thread panics surface");
    let message = result.expect("the seventeenth live timer must fail the run");
    assert!(message.contains("too many timers"), "{message}");
}

#[test]
fn delay_and_extra_arguments_follow_the_pinned_evaluation_order() {
    // Pinned order: every actual evaluates left to right, then `ToInt32` runs
    // inside `js_setTimeout`. The extra actual must therefore run before
    // `valueOf`, and `toString` is never consulted. A missing delay reads as
    // `ToInt32(undefined) === 0`.
    //
    // The due-order assertion over the callbacks themselves needs callback
    // bodies; `delay_and_extra_arguments_order_the_drained_callbacks` records
    // that. `30.9` is kept as the `valueOf` result so the ToInt32 truncation is
    // also exercised.
    let run = run(
        "\
         var order = '';\
         var d = { valueOf: function () { order = order + 'V'; return 30.9; }, toString: function () { order = order + 'S'; return '7'; } };\
         setTimeout(function () { print('due30'); }, d, (order = order + 'E'));\
         print('order=' + order);\
         setTimeout(function () { print('neg'); }, -3.7);\
         setTimeout(function () { print('missing'); });\
         order === 'EV';"
            .to_string(),
    );
    assert_script_output(&run, "order=EV\n");
    assert_eq!(run.pending_after_drain, 0);
    assert_true(&run);
}

#[test]
fn delay_and_extra_arguments_order_the_drained_callbacks() {
    // `valueOf` returns 1000.9 and the delay truncates to 1000 ms; the other
    // two registrations are past-due (negative clamps to zero, a missing delay
    // is zero), so they run first. 1000 ms keeps that order a property of the
    // scheduler even when a loaded machine makes registration cost tens of
    // milliseconds.
    let run = run(
        "\
         var order = '';\
         var d = { valueOf: function () { order = order + 'V'; return 1000.9; }, toString: function () { order = order + 'S'; return '7'; } };\
         setTimeout(function () { print('due1000'); }, d, (order = order + 'E'));\
         print('order=' + order);\
         setTimeout(function () { print('neg'); }, -3.7);\
         setTimeout(function () { print('missing'); });\
         order === 'EV';"
            .to_string(),
    );
    assert_eq!(
        run.output,
        "order=EV\nneg\nmissing\ndue1000\n",
        "{:?}",
        run.output
    );
    assert!(run.failures.is_empty(), "{:?}", run.failures);
}

#[test]
fn clear_timeout_is_undefined_silent_and_sign_exact() {
    // Pinned reference, verified against `mqjs` `6d4d7eb6`:
    // - `clearTimeout(x)` returns undefined for every argument, live or not.
    // - `clearTimeout()` reads `argv[0]` as undefined; `ToInt32(undefined)` is
    //   zero, so it cancels slot 0, and the next registration reuses slot 0.
    // - `clearTimeout(99)`, `clearTimeout(-1)` and
    //   `clearTimeout(4294967295)` (ToInt32 = -1) are silent no-ops: a live
    //   slot keeps running and the next registration takes the next free id.
    // - A live handle that is cleared never fires, and `clearTimeout` with an
    //   extra actual evaluates and ignores it.
    //
    // Every slot/handle/undefined fact here is produced by the script; the
    // "which callbacks fired" half is asserted by the sibling test below.
    let run = run(
        "\
         var h0 = setTimeout(function () { print('f0'); }, 0);\
         clearTimeout();\
         var h1 = setTimeout(function () { print('f1'); }, 0);\
         var h2 = setTimeout(function () { print('f2'); }, 0);\
         print('slots=' + h0 + ',' + h1 + ',' + h2);\
         print('neg=' + clearTimeout(-1));\
         var h3 = setTimeout(function () { print('f3'); }, 0);\
         print('h3=' + h3);\
         print('n99=' + clearTimeout(99));\
         print('nbig=' + clearTimeout(4294967295));\
         print('u=' + (clearTimeout(h3) === undefined));\
         var h4 = setTimeout(function () { print('f4'); }, 0);\
         print('h4=' + h4);\
         var h5 = setTimeout(function () { print('f5'); }, 0);\
         print('h5=' + h5);\
         print('extra=' + clearTimeout(h5, 'ignored'));\
         var h6 = setTimeout(function () { print('f6'); }, 0);\
         print('h6=' + h6);\
         (h0 === 0) && (h1 === 0) && (h2 === 1) && (h3 === 2) && (h4 === 2) && (h5 === 3) && (h6 === 3);"
            .to_string(),
    );
    assert_script_output(
        &run,
        "slots=0,0,1\nneg=undefined\nh3=2\nn99=undefined\nnbig=undefined\nu=true\n\
         h4=2\nh5=3\nextra=undefined\nh6=3\n",
    );
    assert_eq!(run.pending_after_drain, 0);
    assert_true(&run);
}

#[test]
fn clear_timeout_writes_let_only_the_uncleared_slots_fire() {
    let run = run(
        "\
         var h0 = setTimeout(function () { print('f0'); }, 0);\
         clearTimeout();\
         var h1 = setTimeout(function () { print('f1'); }, 0);\
         var h2 = setTimeout(function () { print('f2'); }, 0);\
         print('slots=' + h0 + ',' + h1 + ',' + h2);\
         print('neg=' + clearTimeout(-1));\
         var h3 = setTimeout(function () { print('f3'); }, 0);\
         print('h3=' + h3);\
         print('n99=' + clearTimeout(99));\
         print('nbig=' + clearTimeout(4294967295));\
         print('u=' + (clearTimeout(h3) === undefined));\
         var h4 = setTimeout(function () { print('f4'); }, 0);\
         print('h4=' + h4);\
         var h5 = setTimeout(function () { print('f5'); }, 0);\
         print('h5=' + h5);\
         print('extra=' + clearTimeout(h5, 'ignored'));\
         var h6 = setTimeout(function () { print('f6'); }, 0);\
         print('h6=' + h6);\
         (h0 === 0) && (h1 === 0) && (h2 === 1) && (h3 === 2) && (h4 === 2) && (h5 === 3) && (h6 === 3);"
            .to_string(),
    );
    assert_eq!(
        run.output,
        "slots=0,0,1\nneg=undefined\nh3=2\nn99=undefined\nnbig=undefined\nu=true\n\
         h4=2\nh5=3\nextra=undefined\nh6=3\n\
         f1\nf2\nf4\nf6\n"
    );
    assert!(run.failures.is_empty(), "{:?}", run.failures);
}

#[test]
fn clear_timeout_coerces_a_dynamic_handle_through_value_of() {
    // `ToInt32` must reach `valueOf` even when the argument's source kind is
    // not proven. A parameter is exactly such a value (`Kind::Dynamic`), and
    // treating it as NaN would convert to `0` and silently cancel slot 0.
    //
    // `valueOf` returns 99, which is out of range, so nothing is cancelled. The
    // script-side proof is that `valueOf` ran at all; the surviving live slot
    // proof (`keep` printing) needs a callback body, recorded below.
    let run = run(
        "\
         function probeHandle(x) { return clearTimeout(x); }\
         function makeHandle() { return { valueOf: function () { print('valueOf'); return 99; } }; }\
         var keep = setTimeout(function () { print('keep'); }, 0);\
         print('dyn=' + probeHandle(makeHandle()));\
         'ok';"
            .to_string(),
    );
    assert_script_output(&run, "valueOf\ndyn=undefined\n");
    assert_eq!(run.pending_after_drain, 0);
    // The script's own result is the string `'ok'`, and it survives the drain
    // unchanged even when a callback fails: the drain never touches the script
    // stack.
    assert_eq!(
        field(run.completion.as_ref().unwrap(), "tag"),
        Value::Int(4)
    );
}

#[test]
fn dynamic_handle_does_not_cancel_a_live_slot() {
    let run = run(
        "\
         function probeHandle(x) { return clearTimeout(x); }\
         function makeHandle() { return { valueOf: function () { print('valueOf'); return 99; } }; }\
         var keep = setTimeout(function () { print('keep'); }, 0);\
         print('dyn=' + probeHandle(makeHandle()));\
         'ok';"
            .to_string(),
    );
    assert_eq!(run.output, "valueOf\ndyn=undefined\nkeep\n", "{:?}", run.output);
    assert!(run.failures.is_empty(), "{:?}", run.failures);
}

#[test]
fn callbacks_run_after_the_script_with_null_this() {
    // Slot 0 is a late (300 ms) callback that must be cancelled from inside
    // the slot 1 probe callback. Slot 1 runs first and, only when `this === null`,
    // clears slot 0 with a nested `clearTimeout` before throwing its own
    // identifiable error.
    //
    // Expected failure log: exactly slot 1 with the realm's uncaught-throw
    // text. A `this` that is not null lets slot 0 run as well (slots [1, 0]),
    // and a callback that never executed leaves the log empty.
    //
    // The probe callback is strict: this frontend refuses own `this`
    // observations in sloppy functions, and the pinned reference passes null
    // as the receiver for strict and sloppy callbacks alike.
    let run = run(
        "\
         var later = setTimeout(function () { throw new Error('late callback ran'); }, 300);\
         setTimeout(function () { 'use strict'; var self = this; if (self === null) { clearTimeout(later); } throw new Error('this probe ran'); }, 0);\
         print('script');\
         'ok';"
            .to_string(),
    );
    assert_eq!(run.output, "script\n");
    assert_eq!(failed_slots(&run.failures), vec![1], "{:?}", run.failures);
    assert!(
        run.failures[0].message.contains(UNCAUGHT_THROW),
        "{:?}",
        run.failures[0].message
    );
}

#[test]
fn drain_runs_uncleared_timers_in_due_order_after_the_script() {
    // Due order: slot 1 (500 ms), slot 2 (1000 ms), slot 0 (1500 ms). The
    // delays are spaced widely on purpose: due time is `registration_time +
    // delay` (the pinned reference schedules from each call), so a debug-build
    // registration costs milliseconds and tight 10/20/30 delays can
    // legitimately reorder. Wide spacing keeps the asserted order a property of
    // the scheduler, not of registration cost.
    let run = run("\
         setTimeout(function () { print('due1500'); }, 1500);\
         setTimeout(function () { print('due500'); }, 500);\
         setTimeout(function () { print('due1000'); }, 1000);\
         print('script');\
         'ok';"
        .to_string());
    assert_eq!(
        run.output,
        "script\ndue500\ndue1000\ndue1500\n",
        "{:?}",
        run.output
    );
    assert!(run.failures.is_empty(), "{:?}", run.failures);
}

#[test]
fn nested_timers_register_and_run_in_the_same_drain() {
    // Slot 1 (50 ms) registers a nested timer before printing. The drain
    // released slot 1 when it started that callback, so the nested
    // registration takes slot 1 back and runs next, before slots 2 (200 ms),
    // 0 (300 ms) and 3 (1000 ms). Slot 3 throws at the end of the round: the
    // drain records it and keeps going, which is why due200 and due300 still
    // print. The wide 1000 ms slot keeps the nested-vs-slot-3 order stable
    // even when a loaded machine delays the drain start.
    //
    // `runtime::timer::timer_tests` already proves this re-selection on fixture
    // IR (`drain_honours_cancellation_and_nested_registration_from_a_callback`);
    // this test is its end-to-end ES5 form once the realm boundary is closed.
    let run = run(
        "\
         setTimeout(function () { print('due300'); }, 300);\
         setTimeout(function () { setTimeout(function () { print('nested'); }, 0); print('due50'); }, 50);\
         setTimeout(function () { print('due200'); }, 200);\
         setTimeout(function () { throw new Error('boom'); }, 1000);\
         print('script');\
         'ok';"
            .to_string(),
    );
    assert_eq!(
        run.output,
        "script\ndue50\nnested\ndue200\ndue300\n",
        "{:?}",
        run.output
    );
    assert_eq!(failed_slots(&run.failures), vec![3], "{:?}", run.failures);
    assert!(
        run.failures[0].message.contains(UNCAUGHT_THROW),
        "{:?}",
        run.failures[0].message
    );
}

#[test]
fn timer_free_source_pays_no_timer_import() {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(|| {
            let backend = Arc::new(Es5TimerBackend::new());
            let machine = compile_javascript_es5_timer_source("1;", &backend)
                .expect("timer-free source compiles against the timer catalog");
            let program = machine.program();
            assert!(
                !program
                    .imports
                    .iter()
                    .any(|import| import.name.starts_with("compat_timer::")),
                "a `1;` source must not import the timer module: {:?}",
                program.imports
            );
            assert!(backend.callback_failures().is_empty());
            assert_eq!(machine.stack().len(), 0);
        })
        .expect("timer-free thread")
        .join()
        .expect("timer-free thread panics surface");
}

#[test]
fn timer_catalog_keeps_the_global_for_in_prefix_byte_identical() {
    // Same literal prefix as tests/javascript_es5_global_object_tests.rs
    // (`global_object_for_in_order_prefix`). The two timer names join
    // global_binding::NAMES but not `frontend_installs_global`, so enumeration
    // stays byte-identical to the pinned prefix filtered to installed names.
    let prefix = "Object,Number,Boolean,String,Array,Math,JSON,EvalError,RangeError,ReferenceError,SyntaxError,TypeError,URIError,InternalError,ArrayBuffer,Uint8ClampedArray,Int8Array,Uint8Array,Int16Array,Uint16Array,Int32Array,Uint32Array,Float32Array,Float64Array,parseInt,parseFloat,isNaN,isFinite,Infinity,NaN,undefined,globalThis,names,k,";
    let source =
        format!("var names=''; for(var k in globalThis) names=names+k+','; names==='{prefix}';");
    let run = run(source);
    assert_eq!(run.output, "");
    assert_eq!(run.pending_after_drain, 0);
    assert_true(&run);
}

#[test]
#[ignore = "runs the CLI binary; a dev-profile file-route compile alone took \
            52m52s on 2026-12-23, so this cannot sit in the focused gate"]
fn binary_file_route_drains_after_vm_halted() {
    use std::process::Command;

    // The route must not regress silently: script print, then the Compat
    // route's own `vm halted` / `stack:` lines, then the drained callback's
    // print. The pinned reference has no halt line at all, so the relative
    // order to assert here is "script before the route's halt marker, callback
    // after it"; a route that registered the timer but never drained prints no
    // callback line, and one that drained before halting prints it too early.
    // This assertion is duplicated from the in-process shape on purpose.
    let dir = std::env::temp_dir().join("pd-vm-compat-timer-binary");
    std::fs::create_dir_all(&dir).expect("binary fixture dir");
    let path = dir.join("timer-entry.js");
    std::fs::write(
        &path,
        "print('script'); setTimeout(function () { print('cb-at 1'); }, 0); 'ok';",
    )
    .expect("binary fixture");
    let output = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .args(["--fuel", "20000000", path.to_str().unwrap()])
        .output()
        .expect("run pd-vm-compat-run");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        output.status.success(),
        "timer file route failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let script = stdout.find("script").expect("script print");
    let halted = stdout.find("vm halted").expect("halted line");
    assert!(script < halted, "script print must precede Halt:\n{stdout}");
    let callback = stdout.find("cb-at 1").expect("callback print after drain");
    assert!(
        halted < callback,
        "callback output must follow Halt:\n{stdout}"
    );
    assert!(
        !stderr.contains("compat timer callback error"),
        "the callback must run without a timer error:\n{stderr}"
    );
}

#[test]
#[ignore = "requires the pinned external mqjs (MQJS) and a debug compile"]
fn timer_order_matches_pinned_mqjs() {
    use std::process::Command;

    let mqjs = std::path::PathBuf::from(std::env::var_os("MQJS").expect("set MQJS"));
    assert!(mqjs.is_absolute());
    let source = "setTimeout(function () { print('cb'); }, 0); setTimeout(function () { print('late'); }, 50); print('script');";
    let reference = Command::new(mqjs)
        .args(["-e", source])
        .output()
        .expect("run pinned mqjs");
    assert!(reference.status.success());
    let expected = String::from_utf8_lossy(&reference.stdout).to_string();
    let ours = run(source.to_string());
    assert_eq!(ours.output, expected);
}

/// A forced collection between registration and drain must not invalidate a
/// pending callback: every registration pins its record in the permanent
/// frame, so the collector keeps the row (and its `generation`) alive even
/// though only the Core adapter value references it.
#[test]
fn forced_collections_do_not_invalidate_registered_callbacks() {
    let run = run(
        "\
         var a = setTimeout(function () { print('a'); }, 0);\
         gc();\
         setTimeout(function () { print('b'); }, 0);\
         gc();\
         gc();\
         print('s');\
         'ok';"
            .to_string(),
    );
    assert_eq!(run.output, "s\na\nb\n", "{:?}", run.output);
    assert!(run.failures.is_empty(), "{:?}", run.failures);
    assert_eq!(run.pending_after_drain, 0);
    assert_eq!(
        field(run.completion.as_ref().unwrap(), "tag"),
        Value::Int(4)
    );
}

/// The drain must also survive a record registered from *inside* a callback
/// whose own activation frame has already left. Slot 1 registers two nested
/// callbacks and returns; a forced collection then runs before the nested
/// adapters are drained, and both must still be generation-valid.
#[test]
fn nested_registration_survives_collection_after_the_registering_frame() {
    let run = run(
        "\
         setTimeout(function () {\
           setTimeout(function () { print('n1'); }, 0);\
           setTimeout(function () { print('n2'); }, 1);\
           gc();\
           print('outer');\
         }, 0);\
         print('s');\
         'ok';"
            .to_string(),
    );
    assert_eq!(
        run.output,
        "s\nouter\nn1\nn2\n",
        "{:?}",
        run.output
    );
    assert!(run.failures.is_empty(), "{:?}", run.failures);
}

/// The **running** callback's own record must stay generation-valid for the
/// whole body, not just until the drain hands the slot to it.
///
/// A callback that registers a foreign nested callback hands its just-released
/// slot id back to the nested registration, so that registration's pin lands
/// on the entry the *running* record was pinned at. A forced collection
/// immediately afterwards must not invalidate the running callback's captured
/// environment, and the nested callback must still run generation-valid from
/// its own pin.
#[test]
fn running_callback_survives_gc_after_a_nested_foreign_registration() {
    let run = run(
        "\
         function make(n) {\
           var box = { v: n };\
           function label() { return 'v=' + box.v; }\
           return function () {\
             setTimeout(function () { print('nested'); }, 0);\
             gc();\
             print(label());\
           };\
         }\
         setTimeout(make(7), 0);\
         print('s');\
         'ok';"
            .to_string(),
    );
    assert_eq!(run.output, "s\nv=7\nnested\n", "{:?}", run.output);
    assert!(run.failures.is_empty(), "{:?}", run.failures);
    assert_eq!(run.pending_after_drain, 0);
}

/// The running callback must survive both clear shapes that reach its own
/// entry: clearing its own (already-released) handle, whose host cancel is a
/// silent no-op, and clearing a nested slot that reused the running id, whose
/// host cancel really does release a live slot.
///
/// Neither clear may drop the running record: the no-op cannot clear a pin the
/// host did not release, and the real release must not clear anything the
/// running callback still needs. A forced collection then runs, and the
/// callback still reads its captured environment.
#[test]
fn running_callback_survives_gc_after_clearing_its_own_handle() {
    let run = run(
        "\
         function make(n) {\
           var box = { v: n };\
           return function () {\
             clearTimeout(h);\
             var inner = setTimeout(function () { print('inner'); }, 0);\
             clearTimeout(inner);\
             gc();\
             print('own=' + box.v);\
           };\
         }\
         var h = setTimeout(make(5), 0);\
         print('s');\
         'ok';"
            .to_string(),
    );
    assert_eq!(run.output, "s\nown=5\n", "{:?}", run.output);
    assert!(run.failures.is_empty(), "{:?}", run.failures);
    assert_eq!(run.pending_after_drain, 0);
}
