//! Shared print formatter used by demand-gated global `print` and `console.log`.
//!
//! Straight-line formatting only. Pinned Micro `6d4d7eb6` prints every
//! argument (`print(1,2,3,4,5,6,7,8,9)` / `console.log(1,2,3,4,5,6,7,8,9)`
//! is `1 2 3 4 5 6 7 8 9`). Arguments past the fixed cap of 8 are ignored.
//! There is no guest loop.
//!
//! Each admitted argument is rendered by tag without a guest loop: tag 0 as
//! `undefined`, tag 1 as `null`, tag 2 as `true` or `false` from `flag`, tag 3
//! via a straight-line number formatter matching pinned MicroQuickJS
//! `6d4d7eb6` (decimal notation inside `[1e-6, 1e21)`, exponent notation
//! outside it, `-0` rendered as `-0`, `Infinity`/`-Infinity`/`NaN`), and tag 4
//! by reading the managed string's UTF-16 units through the private
//! `__compat_es5_managed_to_units` bridge and converting them with the
//! compiler-private `__compat_units_to_text` host builtin. The number
//! formatter does not scan UTF-16 units. Pieces are joined with one space.
//! Zero arguments still call `println` with an empty string, so the host
//! writes a blank line. The helper returns undefined.
//!
//! The host call is one discarded call of the existing `println` import, the
//! same statement shape as the `gc` wrap.

use super::super::lowerer::Lowerer;
use super::super::representation as value;
use super::heap::{declare_helper, fresh_index_above};
use super::object::{
    Emit, add, and, assign, branch, call, choose, declare, eq, field, int, lt, not, num, sub,
    tag_is, var,
};
use vm::compiler::ir::FunctionDecl;
use vm::{
    BuiltinFunction as B, Expr as E, FrontendIr, ParseError, Stmt as S, TypeSchema as T, ValueType,
};

const PRINT_API: &str = "__compat_es5_print";
const PRINT_NUMBER_API: &str = "__compat_es5_print_number";
const PRINTLN_NAME: &str = "println";
/// Focused tests use at most two arguments. Eight is the fixed unroll.
const ARG_CAP: i64 = 8;
/// Shortest roundtrip f64 decimal output has at most 17 significant digits.
const MAX_SIGNIFICANT_DIGITS: i64 = 17;

pub(crate) fn append(
    lower: &mut Lowerer<'_>,
    ir: &mut FrontendIr,
    carrier_schema: &T,
    span: swc_common::Span,
    stmts: &mut Vec<S>,
) -> Result<u16, ParseError> {
    // Tag-4 formatting needs the realm's managed UTF-16 bridge. Print is
    // installed before source lowering, so it can be the first string user;
    // append the bridge before reserving any print helper index because the
    // bridge allocates fresh indices above every declared function.
    let managed_to_units = lower.ensure_print_managed_to_units(ir, span)?;
    let reserved = ir
        .functions
        .iter()
        .map(|function| function.index)
        .max()
        .unwrap_or(0);
    let println = fresh_index_above(lower, ir, span, reserved)?;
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
    // The units converter is a compiler-private Core builtin, dispatched by
    // its special-call index. It is not a bindable host import name, so the
    // print helper calls the builtin directly (same shape as `Len`/`Get`).
    let units_to_text = B::CompatUnitsToText.call_index();
    let number_text = fresh_index_above(lower, ir, span, println)?;
    let api = fresh_index_above(lower, ir, span, number_text)?;
    append_number_formatter(lower, ir, span, stmts, number_text)?;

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
            format_slot(
                &e,
                out,
                value,
                part,
                args,
                index,
                number_text,
                managed_to_units,
                units_to_text,
            ),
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

#[allow(clippy::too_many_arguments)]
fn format_slot(
    e: &Emit<'_, '_>,
    out: u16,
    value: u16,
    part: u16,
    args: u16,
    index: i64,
    number_text: u16,
    managed_to_units: u16,
    units_to_text: u16,
) -> Vec<S> {
    let line = e.line;
    let mut slot = Vec::new();
    if index != 0 {
        slot.push(assign(
            out,
            concat(var(out), E::String(" ".to_string())),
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
        call(number_text, vec![num(field(var(value), "number"))]),
        line,
    )];
    // Tag 4: read the managed string's UTF-16 units through the existing
    // bridge helper, then decode them with the compiler-private Core builtin.
    // No guest loop scans units here.
    let string_branch = vec![assign(
        part,
        call(
            units_to_text,
            vec![call(managed_to_units, vec![var(e.carrier), var(value)])],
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
                vec![branch(
                    tag_is(var(value), value::STRING),
                    string_branch,
                    fallback_number,
                    line,
                )],
                line,
            )],
            line,
        )],
        line,
    ));
    slot.push(assign(out, concat(var(out), var(part)), line));
    slot
}

fn char_at(text: u16, index: E) -> E {
    call(
        B::Get.call_index(),
        vec![E::Borrow(Box::new(var(text))), index],
    )
}

fn concat(a: E, b: E) -> E {
    call(B::Concat.call_index(), vec![a, b])
}

fn let_slot(
    lower: &mut Lowerer<'_>,
    span: swc_common::Span,
    line: u32,
    decls: &mut Vec<S>,
    schema: T,
    expr: E,
) -> Result<u16, ParseError> {
    let index = lower.slot(span)?;
    decls.push(S::Let {
        index,
        declared_schema: Some(schema),
        expr,
        line,
    });
    Ok(index)
}

/// Straight-line number-to-text helper matching pinned MicroQuickJS `6d4d7eb6`
/// `print` / `console.log` formatting without any guest loop:
/// - `NaN`, `Infinity`, `-Infinity`
/// - `-0` renders as `"-0"`, `+0` as `"0"`
/// - `1e-6 <= |x| < 1e21` renders in decimal via Core `ToString`
/// - `|x| >= 1e21` renders as `[-]<d>[.<frac>]e+<exp>` using the first <=17
///   significant digits of Core `ToString(|x|)` and `exp = len - 1`
/// - `0 < |x| < 1e-6` renders as `[-]<d>[.<frac>]e-<exp>` scanning the final
///   <=17 characters of Core `ToString(|x|)` to locate the first non-zero digit
fn append_number_formatter(
    lower: &mut Lowerer<'_>,
    ir: &mut FrontendIr,
    span: swc_common::Span,
    stmts: &mut Vec<S>,
    index: u16,
) -> Result<(), ParseError> {
    let line = lower.line(span);
    let number = lower.slot(span)?;
    let mut decls = Vec::new();
    let out = let_slot(
        lower,
        span,
        line,
        &mut decls,
        T::String,
        E::String(String::new()),
    )?;
    let negative = let_slot(lower, span, line, &mut decls, T::Bool, E::Bool(false))?;
    let mag = let_slot(lower, span, line, &mut decls, T::Number, E::Float(0.0))?;
    let raw = let_slot(
        lower,
        span,
        line,
        &mut decls,
        T::String,
        E::String(String::new()),
    )?;
    let len = let_slot(lower, span, line, &mut decls, T::Int, int(0))?;
    let exp = let_slot(lower, span, line, &mut decls, T::Int, int(0))?;
    let end = let_slot(lower, span, line, &mut decls, T::Int, int(0))?;
    let first = let_slot(lower, span, line, &mut decls, T::Int, int(0))?;
    let probe = let_slot(lower, span, line, &mut decls, T::Int, int(0))?;

    let mut large_exp = vec![
        assign(raw, call(B::ToString.call_index(), vec![var(mag)]), line),
        assign(
            len,
            call(B::Len.call_index(), vec![E::Borrow(Box::new(var(raw)))]),
            line,
        ),
        assign(exp, sub(var(len), int(1)), line),
        assign(end, int(MAX_SIGNIFICANT_DIGITS), line),
    ];
    for idx in (1..MAX_SIGNIFICANT_DIGITS).rev() {
        large_exp.push(branch(
            and(
                eq(var(end), int(idx + 1)),
                eq(char_at(raw, int(idx)), E::String("0".to_string())),
            ),
            vec![assign(end, int(idx), line)],
            Vec::new(),
            line,
        ));
    }
    large_exp.push(branch(
        var(negative),
        vec![assign(out, E::String("-".to_string()), line)],
        vec![assign(out, E::String(String::new()), line)],
        line,
    ));
    large_exp.push(assign(out, concat(var(out), char_at(raw, int(0))), line));
    let mut large_frac = vec![assign(
        out,
        concat(var(out), E::String(".".to_string())),
        line,
    )];
    for idx in 1..MAX_SIGNIFICANT_DIGITS {
        large_frac.push(branch(
            lt(int(idx), var(end)),
            vec![assign(out, concat(var(out), char_at(raw, int(idx))), line)],
            Vec::new(),
            line,
        ));
    }
    large_exp.push(branch(lt(int(1), var(end)), large_frac, Vec::new(), line));
    large_exp.push(assign(
        out,
        concat(var(out), E::String("e+".to_string())),
        line,
    ));
    large_exp.push(assign(
        out,
        concat(
            var(out),
            call(B::ToString.call_index(), vec![num(var(exp))]),
        ),
        line,
    ));

    let mut small_exp = vec![
        assign(raw, call(B::ToString.call_index(), vec![var(mag)]), line),
        assign(
            len,
            call(B::Len.call_index(), vec![E::Borrow(Box::new(var(raw)))]),
            line,
        ),
        assign(first, sub(var(len), int(1)), line),
    ];
    for offset in 2..=MAX_SIGNIFICANT_DIGITS {
        small_exp.push(assign(probe, sub(var(len), int(offset)), line));
        small_exp.push(branch(
            not(lt(var(probe), int(2))),
            vec![branch(
                not(eq(char_at(raw, var(probe)), E::String("0".to_string()))),
                vec![assign(first, var(probe), line)],
                Vec::new(),
                line,
            )],
            Vec::new(),
            line,
        ));
    }
    small_exp.push(assign(exp, sub(var(first), int(1)), line));
    small_exp.push(branch(
        var(negative),
        vec![assign(out, E::String("-".to_string()), line)],
        vec![assign(out, E::String(String::new()), line)],
        line,
    ));
    small_exp.push(assign(
        out,
        concat(var(out), char_at(raw, var(first))),
        line,
    ));
    let mut small_frac = vec![assign(
        out,
        concat(var(out), E::String(".".to_string())),
        line,
    )];
    for offset in 1..MAX_SIGNIFICANT_DIGITS {
        small_frac.push(assign(probe, add(var(first), int(offset)), line));
        small_frac.push(branch(
            lt(var(probe), var(len)),
            vec![assign(
                out,
                concat(var(out), char_at(raw, var(probe))),
                line,
            )],
            Vec::new(),
            line,
        ));
    }
    small_exp.push(branch(
        lt(add(var(first), int(1)), var(len)),
        small_frac,
        Vec::new(),
        line,
    ));
    small_exp.push(assign(
        out,
        concat(var(out), E::String("e-".to_string())),
        line,
    ));
    small_exp.push(assign(
        out,
        concat(
            var(out),
            call(B::ToString.call_index(), vec![num(var(exp))]),
        ),
        line,
    ));

    let decimal_window = vec![assign(
        out,
        call(B::ToString.call_index(), vec![var(number)]),
        line,
    )];
    let finite_nonzero = vec![
        assign(negative, lt(var(number), E::Float(0.0)), line),
        assign(
            mag,
            choose(var(negative), E::Neg(Box::new(var(number))), var(number)),
            line,
        ),
        branch(
            not(lt(var(mag), E::Float(1e21))),
            large_exp,
            vec![branch(
                lt(var(mag), E::Float(1e-6)),
                small_exp,
                decimal_window,
                line,
            )],
            line,
        ),
    ];
    let zero_branch = vec![branch(
        lt(
            E::Div(Box::new(E::Float(1.0)), Box::new(var(number))),
            E::Float(0.0),
        ),
        vec![assign(out, E::String("-0".to_string()), line)],
        vec![assign(out, E::String("0".to_string()), line)],
        line,
    )];
    decls.push(branch(
        not(eq(var(number), var(number))),
        vec![assign(out, E::String("NaN".to_string()), line)],
        vec![branch(
            eq(var(number), E::Float(f64::INFINITY)),
            vec![assign(out, E::String("Infinity".to_string()), line)],
            vec![branch(
                eq(var(number), E::Float(f64::NEG_INFINITY)),
                vec![assign(out, E::String("-Infinity".to_string()), line)],
                vec![branch(
                    eq(var(number), E::Float(0.0)),
                    zero_branch,
                    finite_nonzero,
                    line,
                )],
                line,
            )],
            line,
        )],
        line,
    ));
    declare_helper(
        ir,
        stmts,
        PRINT_NUMBER_API,
        index,
        1,
        vec!["number".to_string()],
        vec![Some(T::Number)],
        Some(T::String),
        ValueType::String,
        vec![number],
        decls,
        var(out),
        line,
    );
    Ok(())
}
