//! Shared print formatter used by demand-gated global `print` and `console.log`.
//!
//! Straight-line formatting only. Pinned Micro `6d4d7eb6` prints every
//! argument (`print(1,2,3,4,5,6,7,8,9)` / `console.log(1,2,3,4,5,6,7,8,9)`
//! is `1 2 3 4 5 6 7 8 9`). Arguments past the fixed cap of 8 are ignored.
//! There is no guest loop.
//!
//! Each admitted argument is rendered by tag without a guest loop: tag 0 as
//! `undefined`, tag 1 as `null`, tag 2 as `true` or `false` from `flag`, and
//! tag 3 (plus the existing fallback for tags 4 and 5) via the `ToString`
//! builtin on the Core number field, which does not scan UTF-16 units. Pieces
//! are joined with one space. Zero arguments still call `println` with an empty
//! string, so the host writes a blank line. The helper returns undefined.
//!
//! The host call is one discarded call of the existing `println` import, the
//! same statement shape as the `gc` wrap.

use super::super::lowerer::Lowerer;
use super::super::representation as value;
use super::heap::fresh_index_above;
use super::object::{Emit, assign, branch, call, declare, field, int, lt, num, tag_is, var};
use vm::compiler::ir::FunctionDecl;
use vm::{
    BuiltinFunction as B, Expr as E, FrontendIr, ParseError, Stmt as S, TypeSchema as T, ValueType,
};

const PRINT_API: &str = "__compat_es5_print";
const PRINTLN_NAME: &str = "println";
/// Focused tests use at most two arguments. Eight is the fixed unroll.
const ARG_CAP: i64 = 8;

pub(crate) fn append(
    lower: &mut Lowerer<'_>,
    ir: &mut FrontendIr,
    carrier_schema: &T,
    span: swc_common::Span,
    stmts: &mut Vec<S>,
) -> Result<u16, ParseError> {
    let reserved = ir
        .functions
        .iter()
        .map(|function| function.index)
        .max()
        .unwrap_or(0);
    let println = fresh_index_above(lower, ir, span, reserved)?;
    let api = fresh_index_above(lower, ir, span, println)?;
    // Same declaration shape as `install_host_function`: no schema, unknown
    // return. A typed `println` import is what the compiler failed to finish.
    ir.functions.push(FunctionDecl {
        name: PRINTLN_NAME.to_string(),
        arity: 1,
        index: println,
        args: vec!["arg0".to_string()],
        arg_schemas: vec![None],
        return_schema: None,
        type_params: Vec::new(),
        exported: false,
        return_type: ValueType::Unknown,
        symbol: None,
    });

    let carrier = lower.slot(span)?;
    let args = lower.slot(span)?;
    let mut e = Emit::new(lower, span, carrier)?;
    let out = e.temp(T::String, E::String(String::new()))?;
    let argc = e.integer()?;
    let value = e.boxed()?;
    let part = e.temp(T::String, E::String(String::new()))?;
    let ignored = e.lower.slot(span)?;
    let line = e.line;
    let mut body = vec![assign(
        argc,
        call(B::Len.call_index(), vec![E::Borrow(Box::new(var(args)))]),
        line,
    )];
    for index in 0..ARG_CAP {
        body.push(branch(
            lt(int(index), var(argc)),
            format_slot(&e, out, value, part, args, index),
            Vec::new(),
            line,
        ));
    }
    // One discarded host call, the same statement shape as the `gc` wrap.
    body.push(S::Let {
        index: ignored,
        declared_schema: None,
        expr: Lowerer::guest_call(println, vec![var(out)]),
        line,
    });
    declare(
        ir,
        stmts,
        PRINT_API,
        api,
        vec![carrier, args],
        vec![
            carrier_schema.clone(),
            T::Array(Box::new(super::super::representation::schema())),
        ],
        super::super::representation::schema(),
        e.finish(body),
        super::super::representation::undefined(),
        line,
    );
    Ok(api)
}

fn format_slot(e: &Emit<'_, '_>, out: u16, value: u16, part: u16, args: u16, index: i64) -> Vec<S> {
    let line = e.line;
    let mut slot = Vec::new();
    if index != 0 {
        slot.push(assign(
            out,
            call(
                B::Concat.call_index(),
                vec![var(out), E::String(" ".to_string())],
            ),
            line,
        ));
    }
    slot.push(assign(
        value,
        call(
            B::Get.call_index(),
            vec![E::Borrow(Box::new(var(args))), int(index)],
        ),
        line,
    ));
    // Generic record Get stays Tagged. `tag_is` and `num` project numeric
    // fields with single-call helpers; conditional branches unbox `flag`.
    let fallback_number = vec![assign(
        part,
        call(
            B::ToString.call_index(),
            vec![num(field(var(value), "number"))],
        ),
        line,
    )];
    let boolean_branch = vec![branch(
        field(var(value), "flag"),
        vec![assign(part, E::String("true".to_string()), line)],
        vec![assign(part, E::String("false".to_string()), line)],
        line,
    )];
    slot.push(branch(
        tag_is(var(value), value::UNDEFINED),
        vec![assign(part, E::String("undefined".to_string()), line)],
        vec![branch(
            tag_is(var(value), value::NULL),
            vec![assign(part, E::String("null".to_string()), line)],
            vec![branch(
                tag_is(var(value), value::BOOLEAN),
                boolean_branch,
                fallback_number,
                line,
            )],
            line,
        )],
        line,
    ));
    slot.push(assign(
        out,
        call(B::Concat.call_index(), vec![var(out), var(part)]),
        line,
    ));
    slot
}
