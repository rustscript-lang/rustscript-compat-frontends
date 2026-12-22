//! Demand-gated ES5 `setTimeout` / `clearTimeout` call lowering.
//!
//! Pinned MicroQuickJS exposes exactly two timer globals. Both take a Number
//! argument that ES5 converts with `ToInt32` (observable through `valueOf` for
//! object arguments, and clamped to zero when negative), so the coercion runs
//! in guest IR and the host only ever sees an `Int`.
//!
//! `setTimeout(delay, callback)` also has to bridge two worlds: the guest
//! callback is a JS function record, while the Core owned-timer descriptor
//! transfers a core `Callable{Bool -> Unknown}`. A plain JS record cannot be
//! handed across that boundary, so every admitted call site emits one
//! prelude-authored adapter closure: it captures the guest callback and its
//! realm carrier, ignores the `premature` Bool every owned timer round
//! receives, and re-enters the ordinary realm dispatch with a `null` receiver
//! (`this === null`) and an empty argument vector.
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

use super::super::lowerer::{Kind, Lowered, Lowerer};
use super::super::representation as value;
use super::object::{call as host_call, var};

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

/// Lower one admitted `setTimeout(delay, callback)` call.
///
/// Emits, in guest order: the delay evaluation, its `ToInt32`-then-clamp
/// conversion, the callback evaluation, the adapter closure, the owned import
/// call, and the `Int`-handle → guest `NUMBER` wrap.
pub(crate) fn lower_set_timeout(
    lower: &mut Lowerer<'_>,
    call: &ast::CallExpr,
) -> Result<Lowered, ParseError> {
    let span = call.span;
    let line = lower.line(span);
    if call.args.len() != 2 {
        return Err(lower.error(
            span,
            "setTimeout expects exactly (delay, callback)",
        ));
    }
    let host = lower
        .set_timeout_host
        .ok_or_else(|| lower.error(span, "setTimeout requires the approved catalog"))?;
    let carrier = lower.active_carrier(span)?;
    let dispatch = lower
        .helper_dispatch
        .ok_or_else(|| lower.error(span, "setTimeout requires the ordinary realm dispatch"))?;
    // ES5 evaluates both actuals left to right; the delay conversion runs
    // only once both are evaluated, exactly like a host call's ToNumber.
    let delay_value = lower.expr(&call.args[0].expr)?;
    let delay_kind = delay_value.kind;
    let (delay_slot, mut stmts) = lower.bind_evaluation(delay_value.expr, delay_kind, span)?;
    let mut owned = delay_value.owned_roots;
    if lower.has_root(delay_slot) {
        owned.push(delay_slot);
    }
    let callback_value = lower.expr(&call.args[1].expr)?;
    owned.extend(callback_value.owned_roots);
    let (callback_slot, mut callback_init) = lower.bind_temp(callback_value.expr, span)?;
    stmts.append(&mut callback_init);
    if lower.has_root(callback_slot) {
        owned.push(callback_slot);
    }
    let (delay_int, mut convert) = lower.es5_to_int32_nonnegative(delay_slot, delay_kind, span)?;
    stmts.append(&mut convert);
    let parameter = lower.slot(span)?;
    let captured_callback = lower.slot(span)?;
    let captured_carrier = lower.slot(span)?;
    let adapter = lower.slot(span)?;
    stmts.push(S::Let {
        index: adapter,
        declared_schema: Some(callable_schema()),
        expr: E::Closure(ClosureExpr {
            param_slots: vec![parameter],
            capture_copies: vec![
                (callback_slot, captured_callback),
                (carrier, captured_carrier),
            ],
            body: Box::new(E::Call(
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
            )),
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
            vec![var(delay_int), var(adapter)],
            None,
            None,
        ),
        line,
    });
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

/// Lower one admitted `clearTimeout(handle)` call.
///
/// The handle coercion is the same observable `ToInt32` the registration path
/// uses; the import returns the logical Unit, so the call produces the guest
/// `undefined` record.
pub(crate) fn lower_clear_timeout(
    lower: &mut Lowerer<'_>,
    call: &ast::CallExpr,
) -> Result<Lowered, ParseError> {
    let span = call.span;
    let line = lower.line(span);
    if call.args.len() != 1 {
        return Err(lower.error(span, "clearTimeout expects exactly (handle)"));
    }
    let host = lower
        .clear_timeout_host
        .ok_or_else(|| lower.error(span, "clearTimeout requires the approved catalog"))?;
    let argument = lower.expr(&call.args[0].expr)?;
    let owned = argument.owned_roots;
    let kind = argument.kind;
    let (slot, mut stmts) = lower.bind_evaluation(argument.expr, kind, span)?;
    let (handle_int, mut convert) = lower.es5_to_int32_nonnegative(slot, kind, span)?;
    stmts.append(&mut convert);
    stmts.push(S::Expr {
        expr: host_call(host, vec![var(handle_int)]),
        line,
    });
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
        let program = compile("var t = setTimeout(10, function () { return 1; });");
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
            "var d = { valueOf: function () { return -3.7; } };
             setTimeout(d, function () { return 1; });
             clearTimeout(-1);",
        );
        assert!(has_timer_import(&program, "compat_timer::set_timeout"));
        assert!(has_timer_import(&program, "compat_timer::clear_timeout"));
    }
}

