//! Demand-gated ES5 `setTimeout` / `clearTimeout` call lowering.
//!
//! Pinned MicroQuickJS exposes exactly two timer globals. Both coerce their
//! first Number argument with `ToInt32` (observable through `valueOf` for
//! object arguments), so the coercion runs in guest IR and the host only ever
//! sees an `Int`. `setTimeout` clamps a negative delay to zero (past due is
//! due now); `clearTimeout` keeps the sign, because the pinned reference
//! silently ignores handles outside `0..16` instead of aliasing slot 0.
//!
//! `setTimeout(callback, delay)` also has to bridge two worlds: the guest
//! callback is a JS function record, while the Core owned-timer descriptor
//! transfers a core `Callable{Bool -> Unknown}`. A plain JS record cannot be
//! handed across that boundary, so every admitted call site emits one
//! prelude-authored adapter closure: it captures the guest callback and its
//! realm carrier, ignores the `premature` Bool every owned timer round
//! receives, and re-enters the ordinary realm dispatch with a `null` receiver
//! (`this === null`) and an empty argument vector.
//!
//! The captured carrier is what fixes the execution model: it is a VM-owned
//! host resource (the B1 owned-array carrier), so the adapter can only run on
//! the VM that created it. Compat therefore keeps the source VM alive and
//! drives the stored adapter with `Vm::start_callable` after the script halts
//! (`runtime::timer::Es5TimerBackend::drain`); Core's isolated
//! `spawn_owned_callable_vm` builds a fresh resource table and would reject the
//! captured handle before the callback body runs.
//!
//! The adapter also owns the callback's failure contract. The realm dispatch
//! returns `Result<Completion, JsValue>`; a `throw` arrives as an `Ok` completion
//! of kind `throw`, and a failed dispatch as `Err`. A callback root has no
//! enclosing statement to carry that completion, so the adapter raises the
//! realm's own fatal `uncaught JavaScript throw` host error for both cases —
//! exactly what a throw at the script top level produces. The drain records
//! that error against the slot and keeps running the remaining timers.
//!
//! Open boundary: none. The captured *values* are realm references, and the
//! realm collector cannot see a Core adapter's captures, so every admitted
//! registration pins the transferred callback record in the permanent bottom
//! intrinsic frame (`pin_callback`), and `clearTimeout` drops that pin for a
//! slot the host reports as released. The drain releases a slot id *before*
//! it starts that callback, so a nested registration from inside the body can
//! legitimately take the id over and rewrite that slot entry; the adapter body
//! therefore also pins *itself* at a separate running entry
//! (`running_pin`, `timer_pin_base + TIMER_RUNNING_PIN`) for the whole of its
//! body, outside the `0..16` handle domain no registration or `clearTimeout`
//! can reach. The permanent frame is released only by owner teardown, so a
//! drained callback's `ref_slot`/`generation` pair is still current after
//! collections, after the registering activation's frame has left, after the
//! script halts, and for the duration of the callback's own body.
//!
//! The timer imports themselves are not part of the shared catalog. A source
//! that never names a timer pays nothing; callers that admit these calls must
//! compose [`crate::runtime::timer::extend_catalog`] into the catalog they
//! hand the frontend, exactly like the clock slices.
//!
//! Private dispatch codes `375` and `376` are reserved here for the published
//! function values. This slice lowers direct calls only; a bare value read of
//! either name resolves to `undefined` (see `reference::lower_get`), so no
//! realm function node and therefore no dispatch arm is installed yet.

use swc_ecma_ast as ast;
use vm::compiler::ir::ClosureExpr;
use vm::{BuiltinFunction as B, Expr as E, ParseError, Stmt as S, TypeSchema as T};

use super::super::heap as layout;
use super::super::lowerer::{Kind, Lowered, Lowerer};
use super::super::representation as value;
use super::heap::{decode_int_call, read_cell};
use super::object::{call as host_call, choose, eq, int, var};

/// The permanent-frame entry count reserved for ES5 timer pins must exactly
/// match the live timer slot ceiling plus the one running-callback entry: one
/// pin per live slot, and one for the callback whose body is executing.
const _: () =
    assert!(layout::TIMER_PIN_ENTRIES as usize == crate::runtime::timer::ES5_TIMER_SLOTS + 1);
/// The running pin sits immediately past the last slot entry, so it is outside
/// the `0..ES5_TIMER_SLOTS` handle domain: no registration and no
/// `clearTimeout` can address it.
const _: () = assert!(layout::TIMER_RUNNING_PIN as usize == crate::runtime::timer::ES5_TIMER_SLOTS);

/// Reserved dispatch code for the published `setTimeout` function value.
/// 375 is the first free private code above `performance.now` (374) and below
/// the 512 ceiling. No dispatch arm installs it in this slice; the constant
/// stays reserved so a later first-class slice cannot silently renumber.
pub(crate) const SET_TIMEOUT_CODE: i64 = 375;
/// Reserved dispatch code for the published `clearTimeout` function value.
pub(crate) const CLEAR_TIMEOUT_CODE: i64 = 376;
const _: () = assert!(SET_TIMEOUT_CODE == 375);
const _: () = assert!(CLEAR_TIMEOUT_CODE == 376);
const _: () = assert!(SET_TIMEOUT_CODE > 374);
const _: () = assert!(CLEAR_TIMEOUT_CODE > SET_TIMEOUT_CODE);
const _: () = assert!(CLEAR_TIMEOUT_CODE < 377);
const _: () = assert!(SET_TIMEOUT_CODE > super::intrinsics::SOURCE_FUNCTION_CODE_LIMIT);
const _: () = assert!(CLEAR_TIMEOUT_CODE < 512);

fn callable_schema() -> T {
    T::Callable {
        params: vec![T::Bool],
        result: Box::new(T::Unknown),
    }
}

fn empty_args() -> E {
    E::Call(
        B::ArrayNew.call_index(),
        Vec::new(),
        Vec::new(),
        None,
        None,
    )
}

/// Read the permanent bottom root frame created by the intrinsic bootstrap.
///
/// The frame address lives in the realm header, so any activation — the
/// script itself or a source function body running as a drained callback —
/// can address the same frame without threading a frame slot through the
/// call chain. Returns the `(frame_num, frame)` slots after emitting the
/// read and decode.
fn intrinsic_frame_slots(
    lower: &mut Lowerer<'_>,
    carrier: u16,
    span: swc_common::Span,
    line: u32,
    stmts: &mut Vec<S>,
) -> Result<(u16, u16), ParseError> {
    let heap = lower.heap_ref(span)?;
    let helper_read = heap.helper_read;
    let decode = lower
        .helper_decode
        .ok_or_else(|| lower.error(span, "ES5 timer pin requires the realm Int decoder"))?;
    let frame_num = lower.slot(span)?;
    let frame = lower.slot(span)?;
    stmts.push(S::Let {
        index: frame_num,
        declared_schema: Some(T::Number),
        expr: read_cell(
            helper_read,
            carrier,
            E::Int(super::super::heap::HDR_INTRINSIC_FRAME),
        ),
        line,
    });
    stmts.push(S::Let {
        index: frame,
        declared_schema: Some(T::Int),
        expr: decode_int_call(decode, var(frame_num)),
        line,
    });
    Ok((frame_num, frame))
}

/// Pin one transferred ES5 callback's realm reference in the permanent
/// intrinsic frame, at `timer_pin_base + slot`.
///
/// A registered callback is a guest function record (`ref_slot` +
/// `generation`) held by a Core adapter value inside the timer host, and the
/// realm collector cannot see that Core value. Without this pin the record's
/// root entry (published for the call expression and released right after
/// the registration) is the only protection, so any later collection could
/// free and reuse the row; the drain would then fail the realm's
/// `__compat_ref_read` generation check before a callback body ran. The
/// permanent frame is never popped (owner teardown releases it), so the pin
/// keeps every captured record valid through the drain, including records
/// registered by a callback whose own activation frame has already left.
fn pin_callback(
    lower: &mut Lowerer<'_>,
    carrier: u16,
    handle: u16,
    callback: u16,
    span: swc_common::Span,
    line: u32,
    stmts: &mut Vec<S>,
) -> Result<(), ParseError> {
    let base = lower
        .timer_pin_base
        .ok_or_else(|| lower.error(span, "setTimeout requires the ES5 timer pin reserve"))?;
    let heap = lower.heap_ref(span)?.helpers;
    let (_frame_num, frame) = intrinsic_frame_slots(lower, carrier, span, line, stmts)?;
    let ack = lower.slot(span)?;
    stmts.push(S::Let {
        index: ack,
        declared_schema: Some(T::Int),
        expr: Lowerer::guest_call(
            heap.root_write,
            vec![
                var(carrier),
                var(frame),
                E::Add(Box::new(E::Int(base)), Box::new(var(handle))),
                var(callback),
            ],
        ),
        line,
    });
    Ok(())
}

/// Write or clear the running-callback pin at
/// `timer_pin_base + TIMER_RUNNING_PIN`.
///
/// A drained callback's record is the one the realm cannot see while its
/// adapter body runs. The drain released the callback's slot id before
/// `start_callable`, so a `setTimeout` from inside the body legitimately takes
/// that id over and rewrites the ordinary slot entry — the pin that covered the
/// running record until the drain started it. The running record's remaining
/// guest root is therefore this entry: outside `0..ES5_TIMER_SLOTS`, so no
/// registration writes it (`pin_callback` addresses only `base + handle`) and
/// no `clearTimeout` clears it (`unpin_callback` clears only handles inside the
/// slot domain). Writing it as the body's first statement and clearing it as
/// the body's last statement bounds the retention to the callback's own
/// execution.
fn running_pin(
    lower: &mut Lowerer<'_>,
    carrier: u16,
    callback: u16,
    pin: bool,
    span: swc_common::Span,
    line: u32,
    stmts: &mut Vec<S>,
) -> Result<(), ParseError> {
    let base = lower
        .timer_pin_base
        .ok_or_else(|| lower.error(span, "the ES5 timer pin reserve is missing"))?;
    let heap = lower.heap_ref(span)?.helpers;
    let (_frame_num, frame) = intrinsic_frame_slots(lower, carrier, span, line, stmts)?;
    let ack = lower.slot(span)?;
    let entry = E::Int(base + layout::TIMER_RUNNING_PIN);
    let call = if pin {
        Lowerer::guest_call(
            heap.root_write,
            vec![var(carrier), var(frame), entry, var(callback)],
        )
    } else {
        Lowerer::guest_call(heap.root_clear, vec![var(carrier), var(frame), entry])
    };
    stmts.push(S::Let {
        index: ack,
        declared_schema: Some(T::Int),
        expr: call,
        line,
    });
    Ok(())
}

/// Drop the pin for one slot the host released. Slot handles outside
/// `0..ES5_TIMER_SLOTS` are the pinned reference's silent no-op, so the clear
/// runs only inside that exact domain; an empty entry is cleared harmlessly
/// when the slot was never pinned.
///
/// `released` is the host's own answer: `compat_timer::clear_timeout` reports
/// whether it really removed a live slot. The pin is dropped only when it did —
/// a handle the host silently ignored (already cancelled, out of range, or the
/// slot of the callback that is currently running) released nothing, so its pin
/// must stay. Dropping it there used to clear the running callback's own record
/// mid-body, which is exactly what a later collection could then invalidate.
fn unpin_callback(
    lower: &mut Lowerer<'_>,
    carrier: u16,
    handle: u16,
    released: u16,
    span: swc_common::Span,
    line: u32,
    stmts: &mut Vec<S>,
) -> Result<(), ParseError> {
    let base = lower
        .timer_pin_base
        .ok_or_else(|| lower.error(span, "clearTimeout requires the ES5 timer pin reserve"))?;
    let heap = lower.heap_ref(span)?.helpers;
    let frame_num = lower.slot(span)?;
    let frame = lower.slot(span)?;
    let ack = lower.slot(span)?;
    let helper_read = lower.heap_ref(span)?.helper_read;
    let decode = lower
        .helper_decode
        .ok_or_else(|| lower.error(span, "clearTimeout requires the realm Int decoder"))?;
    let slot = var(handle);
    let in_range = E::And(
        Box::new(E::Not(Box::new(E::Lt(
            Box::new(slot.clone()),
            Box::new(int(0)),
        )))),
        Box::new(E::Lt(
            Box::new(slot.clone()),
            Box::new(int(crate::runtime::timer::ES5_TIMER_SLOTS as i64)),
        )),
    );
    stmts.push(S::IfElse {
        condition: E::And(Box::new(var(released)), Box::new(in_range)),
        then_branch: vec![
            S::Let {
                index: frame_num,
                declared_schema: Some(T::Number),
                expr: read_cell(
                    helper_read,
                    carrier,
                    E::Int(super::super::heap::HDR_INTRINSIC_FRAME),
                ),
                line,
            },
            S::Let {
                index: frame,
                declared_schema: Some(T::Int),
                expr: decode_int_call(decode, var(frame_num)),
                line,
            },
            S::Let {
                index: ack,
                declared_schema: Some(T::Int),
                expr: Lowerer::guest_call(
                    heap.root_clear,
                    vec![
                        var(carrier),
                        var(frame),
                        E::Add(Box::new(E::Int(base)), Box::new(slot)),
                    ],
                ),
                line,
            },
        ],
        else_branch: Vec::new(),
        line,
    });
    Ok(())
}

/// Lower one admitted `setTimeout(callback, delay, ...)` call.
///
/// Pinned MicroQuickJS takes the callback first and the delay second
/// (`js_setTimeout` reads `argv[0]` as the function and `argv[1]` as the
/// delay). A missing delay is legal there (`ToInt32(undefined)` is zero), and
/// every further actual is evaluated and ignored. This lowering keeps that
/// shape: actuals evaluate left to right, the delay conversion is
/// `ToInt32`-then-clamp only when a delay actual exists, extra actuals are
/// evaluated for their side effects and discarded, and only the callback and
/// delay are passed to the owned import.
///
/// Emits, in guest order: the callback evaluation, the delay evaluation and
/// its conversion, any extra actuals, the adapter closure, the owned import
/// call, the callback pin in the permanent frame, and the `Int`-handle -> guest
/// `NUMBER` wrap. The adapter body brackets itself with the running pin (see
/// [`running_pin`]), so the callback stays generation-valid for the whole of
/// its own body even when a nested registration reuses its slot id.
pub(crate) fn lower_set_timeout(
    lower: &mut Lowerer<'_>,
    call: &ast::CallExpr,
) -> Result<Lowered, ParseError> {
    let span = call.span;
    let line = lower.line(span);
    if call.args.is_empty() {
        return Err(lower.error(
            span,
            "setTimeout expects a callback (the pinned reference raises TypeError at run time)",
        ));
    }
    let host = lower
        .set_timeout_host
        .ok_or_else(|| lower.error(span, "setTimeout requires the approved catalog"))?;
    let carrier = lower.active_carrier(span)?;
    let dispatch = lower
        .helper_dispatch
        .ok_or_else(|| lower.error(span, "setTimeout requires the ordinary realm dispatch"))?;
    // ES5 evaluates every actual left to right: callback, delay, then extras.
    let callback_value = lower.expr(&call.args[0].expr)?;
    let mut owned = callback_value.owned_roots;
    let (callback_slot, mut stmts) = lower.bind_temp(callback_value.expr, span)?;
    if lower.has_root(callback_slot) {
        owned.push(callback_slot);
    }
    let delay_value = match call.args.get(1) {
        Some(argument) => {
            let value = lower.expr(&argument.expr)?;
            let kind = value.kind;
            owned.extend(value.owned_roots);
            let (slot, mut init) = lower.bind_evaluation(value.expr, kind, span)?;
            stmts.append(&mut init);
            if lower.has_root(slot) {
                owned.push(slot);
            }
            Some((slot, kind))
        }
        None => None,
    };
    // The pinned reference evaluates every extra actual and ignores it. Bind
    // and clear each one immediately: the value is discarded, so no root may
    // outlive this expression's own frame.
    for extra in call.args.iter().skip(2) {
        let extra_value = lower.expr(&extra.expr)?;
        let extra_owned = extra_value.owned_roots;
        let extra_kind = extra_value.kind;
        let (extra_slot, mut extra_init) =
            lower.bind_evaluation(extra_value.expr, extra_kind, span)?;
        stmts.append(&mut extra_init);
        super::super::reference::release_consumed_roots(
            lower,
            &extra_owned,
            extra_slot,
            span,
            &mut stmts,
        )?;
    }
    // ToInt32 runs inside the callee, after every actual has evaluated, so
    // the conversion statements follow the extra-argument evaluation.
    let delay_argument = match delay_value {
        Some((slot, kind)) => {
            let (delay_int, mut convert) = lower.es5_to_int32_nonnegative(slot, kind, span)?;
            stmts.append(&mut convert);
            var(delay_int)
        }
        // Pinned `setTimeout(callback)` reads `argv[1]` as undefined, whose
        // ToInt32 is zero.
        None => int(0),
    };
    let parameter = lower.slot(span)?;
    let captured_callback = lower.slot(span)?;
    let captured_carrier = lower.slot(span)?;
    let adapter = lower.slot(span)?;
    // The dispatch result is `Result<Completion, JsValue>`: an ordinary call
    // whose completion record the call site ignores. A `throw` inside the
    // callback must not vanish, because the callback is a *drain* root exactly
    // like a script top level: the pinned reference reports an uncaught
    // exception and keeps the timer table running. Both a failed dispatch
    // (`Err`) and an `Ok` completion of kind `throw` therefore raise the
    // realm's own fatal uncaught-throw host error, which the drain records
    // against the slot and survives.
    let uncaught = lower.uncaught_host;
    // The adapter body's statements and its result are built separately so the
    // running pin can bracket them: a pin write before the dispatch, a pin
    // clear after it.
    let (mut body_stmts, body_expr) = match uncaught {
        Some(uncaught) => {
            let identity = lower.helper_int_identity;
            let call = E::Call(
                dispatch,
                Vec::new(),
                vec![
                    var(captured_carrier),
                    var(captured_callback),
                    value::null(),
                    empty_args(),
                ],
                None,
                None,
            );
            let (raw, init) = lower.bind_typed(call, value::logical_result_schema(), span)?;
            let ok_slot = lower.slot(span)?;
            let err_slot = lower.slot(span)?;
            let raise = || {
                Lowerer::guest_call(uncaught, vec![E::String("uncaught JavaScript throw".into())])
            };
            let ok_arm = match identity {
                Some(identity) => choose(
                    eq(
                        Lowerer::guest_call(identity, vec![value::field(ok_slot, "kind")]),
                        int(value::COMPLETION_THROW),
                    ),
                    raise(),
                    value::undefined(),
                ),
                None => raise(),
            };
            let err_arm = raise();
            // The match is evaluated for its raise side effect and the
            // scrutinee's own declared schema stays the closure body's result
            // (a closure whose body is a bare `ResultMatch`/`IfElse` loses its
            // schema and the host's `Callable{Bool->Unknown}` check rejects it).
            (
                vec![
                    init,
                    S::Expr {
                        expr: E::ResultMatch {
                            value: Box::new(var(raw)),
                            value_slot: raw,
                            ok_binding: Some(ok_slot),
                            ok_expr: Box::new(ok_arm),
                            err_binding: Some(err_slot),
                            err_expr: Box::new(err_arm),
                            scrutinee_schema: value::logical_result_schema(),
                            span: lower.ir_span(span),
                            semantic_id: None,
                        },
                        line,
                    },
                ],
                var(raw),
            )
        }
        // Without the uncaught-throw adapter the realm cannot report a
        // callback throw; the pinned `throw_error` entry is part of every ES5
        // catalog this slice compiles against, so this is only a defensive
        // fallback. The dispatch result is discarded by the drain, so the body
        // returns `undefined` and still brackets the dispatch with the running
        // pin.
        None => (
            vec![S::Expr {
                expr: E::Call(
                    dispatch,
                    Vec::new(),
                    vec![
                        var(captured_carrier),
                        var(captured_callback),
                        value::null(),
                        empty_args(),
                    ],
                    None,
                    None,
                ),
                line,
            }],
            value::undefined(),
        ),
    };
    // Bracket the whole body with the running pin. The pin write is the body's
    // first statement, so no nested registration the callback makes can precede
    // it; the clear is the last, so the running record is protected for exactly
    // as long as its body needs it. A callback that raises leaves the pin in
    // place because the realm's fatal throw ends the invocation: one retained
    // record until the next adapter overwrites the entry, which is a bounded
    // retention, not a lifetime hazard.
    let mut pinned = Vec::new();
    running_pin(
        lower,
        captured_carrier,
        captured_callback,
        true,
        span,
        line,
        &mut pinned,
    )?;
    pinned.append(&mut body_stmts);
    running_pin(
        lower,
        captured_carrier,
        captured_callback,
        false,
        span,
        line,
        &mut pinned,
    )?;
    let body = E::Block {
        stmts: pinned,
        expr: Box::new(body_expr),
    };
    stmts.push(S::Let {
        index: adapter,
        declared_schema: Some(callable_schema()),
        expr: E::Closure(ClosureExpr {
            param_slots: vec![parameter],
            capture_copies: vec![
                (callback_slot, captured_callback),
                (carrier, captured_carrier),
            ],
            body: Box::new(body),
        }),
        line,
    });
    let handle = lower.slot(span)?;
    stmts.push(S::Let {
        index: handle,
        declared_schema: Some(T::Int),
        expr: E::Call(
            host,
            Vec::new(),
            vec![var(adapter), delay_argument],
            None,
            None,
        ),
        line,
    });
    // The registration succeeded; pin the transferred callback record into
    // the permanent frame before the enclosing statement releases its temp
    // root. The pin is what keeps the record's slot/generation valid across
    // any later collection and across the post-Halt drain.
    pin_callback(
        lower,
        carrier,
        handle,
        callback_slot,
        span,
        line,
        &mut stmts,
    )?;
    let result = value::number(Lowerer::as_number(var(handle)));
    // Keep the conversion/closure statements inside one expression block: an
    // expression lowering has no statement channel of its own.
    Ok(Lowered {
        expr: E::Block {
            stmts,
            expr: Box::new(result),
        },
        kind: Kind::Number,
        array_length: None,
        owned_roots: owned,
    })
}

/// Lower one admitted `clearTimeout(handle, ...)` call.
///
/// Pinned MicroQuickJS coerces the first actual with `ToInt32` and returns
/// undefined; extra actuals are evaluated and ignored. A missing handle reads
/// as `undefined`, whose `ToInt32` is zero, so `clearTimeout()` cancels slot 0
/// exactly as the pinned reference does. The handle coercion here is the same
/// observable `ToInt32` the registration path uses — but kept signed, because
/// the pinned reference ignores handles outside `0..16` instead of aliasing
/// them onto slot 0. The import reports whether the host really released a
/// live slot (the guest uses that answer only to decide whether a pin may be
/// dropped), and the call still produces the guest `undefined` record.
pub(crate) fn lower_clear_timeout(
    lower: &mut Lowerer<'_>,
    call: &ast::CallExpr,
) -> Result<Lowered, ParseError> {
    let span = call.span;
    let line = lower.line(span);
    let host = lower
        .clear_timeout_host
        .ok_or_else(|| lower.error(span, "clearTimeout requires the approved catalog"))?;
    let carrier = lower.active_carrier(span)?;
    let mut owned = Vec::new();
    let mut stmts = Vec::new();
    let (handle_int, handle_argument) = match call.args.first() {
        Some(argument) => {
            let argument = lower.expr(&argument.expr)?;
            owned = argument.owned_roots;
            let kind = argument.kind;
            let (slot, mut init) = lower.bind_evaluation(argument.expr, kind, span)?;
            stmts.append(&mut init);
            // Pinned `js_clearTimeout` coerces the first actual with `ToInt32`
            // after every actual has evaluated, and ignores the rest.
            for extra in call.args.iter().skip(1) {
                let extra_value = lower.expr(&extra.expr)?;
                let extra_owned = extra_value.owned_roots;
                let extra_kind = extra_value.kind;
                let (extra_slot, mut extra_init) =
                    lower.bind_evaluation(extra_value.expr, extra_kind, span)?;
                stmts.append(&mut extra_init);
                super::super::reference::release_consumed_roots(
                    lower,
                    &extra_owned,
                    extra_slot,
                    span,
                    &mut stmts,
                )?;
            }
            let (handle_int, mut convert) = lower.es5_to_int32_signed(slot, kind, span)?;
            stmts.append(&mut convert);
            (handle_int, var(handle_int))
        }
        // Pinned `clearTimeout()` reads `argv[0]` as undefined; `ToInt32`
        // of undefined is zero, so the call cancels slot 0.
        None => {
            let handle_int = lower.slot(span)?;
            stmts.push(S::Let {
                index: handle_int,
                declared_schema: Some(T::Int),
                expr: int(0),
                line,
            });
            (handle_int, var(handle_int))
        }
    };
    // The host answers whether it really released a live slot; the guest drops
    // the permanent-frame pin only for that answer. A handle the host ignored
    // (already cancelled, out of range, or the slot of the currently running
    // callback) released nothing, so it must not clear a pin — the running
    // callback's own record used to be cleared here. Out-of-range handles never
    // reach a pin entry, which matches the pinned silent no-op.
    let released = lower.slot(span)?;
    stmts.push(S::Let {
        index: released,
        declared_schema: Some(T::Bool),
        expr: host_call(host, vec![handle_argument]),
        line,
    });
    unpin_callback(lower, carrier, handle_int, released, span, line, &mut stmts)?;
    Ok(Lowered {
        expr: E::Block {
            stmts,
            expr: Box::new(value::undefined()),
        },
        kind: Kind::Undefined,
        array_length: None,
        owned_roots: owned,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use vm::HostApiCatalog;

    fn timer_catalog() -> Arc<HostApiCatalog> {
        crate::runtime::timer::extend_catalog(
            &crate::runtime::cli::reference_array_cli_effective_catalog(),
        )
    }

    fn compile(source: &str) -> vm::Program {
        let options =
            crate::javascript_es5_compile_options().with_host_api_catalog(timer_catalog());
        vm::compile_source_with_flavor_and_options_with_capture_certification(
            source,
            crate::javascript_es5_flavor(),
            options,
        )
        .unwrap_or_else(|error| panic!("compile {source:?}: {error}"))
        .into_uncertified()
        .program
    }

    fn has_timer_import(program: &vm::Program, name: &str) -> bool {
        program
            .imports
            .iter()
            .any(|import| import.name == name && import.arity > 0)
    }

    #[test]
    fn set_timeout_call_lowers_to_the_owned_import() {
        let program = compile("var t = setTimeout(function () { return 1; }, 10);");
        assert!(has_timer_import(&program, "compat_timer::set_timeout"));
        assert!(!has_timer_import(&program, "compat_timer::clear_timeout"));
    }

    #[test]
    fn clear_timeout_call_lowers_to_its_import() {
        let program = compile("var x = clearTimeout(3); x === undefined;");
        assert!(has_timer_import(&program, "compat_timer::clear_timeout"));
        assert!(!has_timer_import(&program, "compat_timer::set_timeout"));
    }

    #[test]
    fn bare_and_member_reads_publish_no_timer_import() {
        let program = compile("typeof setTimeout; globalThis.setTimeout === undefined;");
        assert!(!has_timer_import(&program, "compat_timer::set_timeout"));
        assert!(!has_timer_import(&program, "compat_timer::clear_timeout"));
    }

    #[test]
    fn timer_free_source_imports_nothing() {
        let program = compile("1;");
        assert!(!has_timer_import(&program, "compat_timer::set_timeout"));
        assert!(!has_timer_import(&program, "compat_timer::clear_timeout"));
    }

    #[test]
    fn delay_is_to_int32_clamped_in_guest_ir() {
        // Both the negative clamp and the object coercion are guest work: the
        // host import only ever receives an Int.
        let program = compile(
            "var d = { valueOf: function () { return -3.7; } }; setTimeout(function () { return 1; }, d); clearTimeout(-1);",
        );
        assert!(has_timer_import(&program, "compat_timer::set_timeout"));
        assert!(has_timer_import(&program, "compat_timer::clear_timeout"));
    }

    #[test]
    fn pinned_timer_arity_is_tolerated() {
        // Pinned `js_setTimeout` reads argv[0]/argv[1] and ignores the rest;
        // a missing delay reads as undefined (ToInt32 = 0). Pinned
        // `js_clearTimeout` reads argv[0], so a missing handle is undefined
        // and its ToInt32 (zero) cancels slot 0.
        let program = compile(
            "setTimeout(function () { return 1; }); setTimeout(function () { return 1; }, 0, 'ignored', 1); clearTimeout(0, 'ignored'); clearTimeout();",
        );
        assert!(has_timer_import(&program, "compat_timer::set_timeout"));
        assert!(has_timer_import(&program, "compat_timer::clear_timeout"));
    }

    #[test]
    fn clear_timeout_keeps_the_handle_sign() {
        // A negative handle must stay negative: the pinned reference ignores
        // anything outside `0..16` and never aliases it onto slot 0.
        let program = compile("clearTimeout(-1); clearTimeout(4294967295);");
        assert!(has_timer_import(&program, "compat_timer::clear_timeout"));
    }

    #[test]
    fn timer_calls_inside_function_bodies_install_the_import() {
        // The owned import is installed once, before any function body lowers,
        // so a timer call admitted only inside a function body must be noticed
        // by the body walk as well as the script walk.
        let program = compile(
            "function arm(h) { clearTimeout(h); } var again = function () { setTimeout(again, 0); }; arm(1); again();",
        );
        assert!(has_timer_import(&program, "compat_timer::set_timeout"));
        assert!(has_timer_import(&program, "compat_timer::clear_timeout"));
    }
}
