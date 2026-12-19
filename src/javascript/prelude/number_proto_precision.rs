//! Bounded exact-binary64 implementation of `Number.prototype.toPrecision`.
//!
//! The binary value is expanded into a bounded base-2^26 integer, converted
//! into base-10^7 groups, and rounded from its exact decimal digits. The
//! largest intermediate is the exact decimal numerator of a binary64
//! subnormal (`mantissa * 5^1074`), which fits in 100 limbs. Formatting then
//! follows Micro's significant-digit cutover: fixed for exponent -6 through
//! `precision - 1`, scientific otherwise.

use super::super::{
    lowerer::{Lowerer, assert_stmt},
    representation as value,
};
use super::object::{
    Emit, add, and, assign, branch, call, choose, eq, int, lt, mul, not, num, or, sub, var,
};
use swc_common::Span;
use vm::{BuiltinFunction as B, Expr as E, FrontendIr, ParseError, Stmt as S, TypeSchema as T};

const NAME: &str = "__compat_es5_number_proto_to_precision";
const RANGE_ERROR: &str = "invalid number of digits";
const LIMB_BASE: f64 = 67_108_864.0;
const DECIMAL_BASE: f64 = 10_000_000.0;
const LIMBS: i64 = 100;
const MAX_GROUPS: i64 = 110;
const MAX_PRECISION: f64 = 100.0;

fn f(value: f64) -> E {
    E::Float(value)
}

fn get(array: u16, index: E) -> E {
    call(
        B::Get.call_index(),
        vec![E::Borrow(Box::new(var(array))), index],
    )
}

fn push(array: u16, value: E, line: u32) -> S {
    assign(
        array,
        call(B::ArrayPush.call_index(), vec![E::MoveVar(array), value]),
        line,
    )
}

fn put(array: u16, index: E, value: E, line: u32) -> S {
    assign(
        array,
        call(B::Set.call_index(), vec![E::MoveVar(array), index, value]),
        line,
    )
}

fn floor(value: E) -> E {
    call(B::MathFloor.call_index(), vec![value])
}

fn pow2(value: E) -> E {
    call(B::MathExp2.call_index(), vec![value])
}

fn mod_(left: E, right: E) -> E {
    E::Mod(Box::new(left), Box::new(right))
}

fn div(left: E, right: E) -> E {
    E::Div(Box::new(left), Box::new(right))
}

fn loop_(condition: E, body: Vec<S>, line: u32) -> S {
    S::While {
        condition,
        body,
        line,
    }
}

fn ascii(units: u16, unit: u16, text: &str, line: u32) -> Vec<S> {
    let mut body = Vec::with_capacity(text.len() * 2);
    for byte in text.bytes() {
        body.push(assign(unit, int(i64::from(byte)), line));
        body.push(push(units, var(unit), line));
    }
    body
}

pub(crate) fn append(
    lower: &mut Lowerer<'_>,
    ir: &mut FrontendIr,
    carrier_schema: &T,
    span: Span,
    stmts: &mut Vec<S>,
    index: u16,
) -> Result<(), ParseError> {
    let publish = lower.utf16_publish_helper().ok_or_else(|| {
        lower.error(
            span,
            "Number.prototype.toPrecision requires the installed UTF-16 bridge",
        )
    })?;
    let number_string = lower.number_string_managed();
    let heap = lower.heap_ref(span)?.helpers;
    let c = lower.slot(span)?;
    let input = lower.slot(span)?;
    let precision_arg = lower.slot(span)?;
    let precision_provided = lower.slot(span)?;
    let mut e = Emit::new(lower, span, c)?;
    let line = e.line;
    let source_span = e.lower.ir_span(span);
    let decode = e.decode;
    let out = e.temp(
        value::logical_result_schema(),
        value::result_ok(value::completion_normal(), source_span),
    )?;
    let frame = e.integer()?;
    let number = e.temp(T::Number, f(0.0))?;
    let magnitude = e.temp(T::Number, f(0.0))?;
    let precision = e.temp(T::Number, f(0.0))?;
    let precision_count = e.integer()?;
    let negative = e.boolean()?;
    let nan = e.boolean()?;
    let infinite = e.boolean()?;
    let zero = e.boolean()?;
    let exponent = e.temp(T::Number, f(0.0))?;
    let exponent_power = e.temp(T::Number, f(0.0))?;
    let binary_exponent = e.temp(T::Number, f(-1074.0))?;
    let mantissa = e.temp(T::Number, f(0.0))?;
    let decimal_scale = e.temp(T::Number, f(0.0))?;
    let multiply_count = e.temp(T::Number, f(0.0))?;
    let limbs = e.temp(
        T::Array(Box::new(T::Number)),
        call(B::ArrayNew.call_index(), vec![]),
    )?;
    let work = e.temp(
        T::Array(Box::new(T::Number)),
        call(B::ArrayNew.call_index(), vec![]),
    )?;
    let groups = e.temp(
        T::Array(Box::new(T::Number)),
        call(B::ArrayNew.call_index(), vec![]),
    )?;
    let digits = e.temp(
        T::Array(Box::new(T::Number)),
        call(B::ArrayNew.call_index(), vec![]),
    )?;
    let significant = e.temp(
        T::Array(Box::new(T::Number)),
        call(B::ArrayNew.call_index(), vec![]),
    )?;
    let exponent_digits = e.temp(
        T::Array(Box::new(T::Number)),
        call(B::ArrayNew.call_index(), vec![]),
    )?;
    let units = e.temp(
        T::Array(Box::new(T::Int)),
        call(B::ArrayNew.call_index(), vec![]),
    )?;
    let unit = e.integer()?;
    let index_slot = e.integer()?;
    let limb_count = e.integer()?;
    let group_count = e.integer()?;
    let quotient_count = e.integer()?;
    let group_index = e.integer()?;
    let group_width = e.integer()?;
    let high_width = e.integer()?;
    let total_digits = e.integer()?;
    let cursor = e.integer()?;
    let integer_digits = e.integer()?;
    let exponent_cursor = e.integer()?;
    let any = e.boolean()?;
    let round_up = e.boolean()?;
    let carry = e.temp(T::Number, f(0.0))?;
    let scratch = e.temp(T::Number, f(0.0))?;
    let quotient = e.temp(T::Number, f(0.0))?;
    let digit = e.temp(T::Number, f(0.0))?;
    let group_value = e.temp(T::Number, f(0.0))?;
    let factor = e.temp(T::Number, f(1.0))?;
    let exponent_value = e.temp(T::Number, f(0.0))?;
    let published = e.boxed()?;
    let error = e.boxed()?;

    let mut range_error = Vec::new();
    let rejection_cells = (super::super::heap::FRAME_FIXED_CELLS
        + 2 * super::super::heap::FRAME_CELLS_PER_ENTRY)
        + (super::super::heap::STRING_HEADER_CELLS
            + RANGE_ERROR.len() as i64
            + super::super::heap::RAW_HEADER_CELLS)
        + (super::super::heap::ERROR_HEADER_CELLS + super::super::heap::RAW_HEADER_CELLS)
        + super::super::heap::DIR_PAGE_CELLS;
    range_error.push(assert_stmt(
        not(lt(
            int(super::super::heap::PHYSICAL_CEILING),
            add(
                e.decoded(int(super::super::heap::HDR_HEAP_END)),
                int(rejection_cells),
            ),
        )),
        line,
    ));
    range_error.push(assign(
        frame,
        call(heap.root_enter, vec![var(c), int(2)]),
        line,
    ));
    let message_value = super::intrinsics::string(&mut e, RANGE_ERROR, frame, 0, &mut range_error)?;
    super::intrinsics::text_error(
        &mut e,
        message_value,
        true,
        error,
        frame,
        1,
        &mut range_error,
    )?;
    range_error.push(assign(
        out,
        value::result_err(var(error), source_span),
        line,
    ));
    range_error.push(e.effect(heap.root_leave, vec![var(c), var(frame)])?);

    let fallback = vec![
        assign(frame, call(heap.root_enter, vec![var(c), int(2)]), line),
        assign(
            published,
            call(number_string, vec![var(c), var(number), var(frame), int(1)]),
            line,
        ),
        assign(
            out,
            value::result_ok(value::completion_return(var(published)), source_span),
            line,
        ),
        e.effect(heap.root_leave, vec![var(c), var(frame)])?,
    ];

    let special = vec![branch(
        var(nan),
        ascii(units, unit, "NaN", line),
        vec![branch(
            var(negative),
            ascii(units, unit, "-Infinity", line),
            ascii(units, unit, "Infinity", line),
            line,
        )],
        line,
    )];

    let mut zero_body = ascii(units, unit, "0", line);
    zero_body.push(branch(
        lt(int(1), var(precision_count)),
        {
            let mut fraction = ascii(units, unit, ".", line);
            fraction.push(assign(cursor, int(1), line));
            fraction.push(loop_(
                lt(var(cursor), var(precision_count)),
                {
                    let mut zero = ascii(units, unit, "0", line);
                    zero.push(assign(cursor, add(var(cursor), int(1)), line));
                    zero
                },
                line,
            ));
            fraction
        },
        Vec::new(),
        line,
    ));

    let mut finite = vec![
        assign(precision_count, call(decode, vec![var(precision)]), line),
        assign(limbs, call(B::ArrayNew.call_index(), vec![]), line),
        assign(work, call(B::ArrayNew.call_index(), vec![]), line),
        assign(groups, call(B::ArrayNew.call_index(), vec![]), line),
        assign(digits, call(B::ArrayNew.call_index(), vec![]), line),
        assign(significant, call(B::ArrayNew.call_index(), vec![]), line),
        assign(
            exponent_digits,
            call(B::ArrayNew.call_index(), vec![]),
            line,
        ),
        assign(index_slot, int(0), line),
    ];
    finite.push(loop_(
        lt(var(index_slot), int(LIMBS)),
        vec![
            push(limbs, f(0.0), line),
            push(work, f(0.0), line),
            assign(index_slot, add(var(index_slot), int(1)), line),
        ],
        line,
    ));

    let exponent_body = vec![
        assign(
            exponent,
            floor(call(B::MathLog2.call_index(), vec![var(magnitude)])),
            line,
        ),
        assign(exponent_power, pow2(var(exponent)), line),
        branch(
            lt(var(magnitude), var(exponent_power)),
            vec![assign(exponent, sub(var(exponent), f(1.0)), line)],
            vec![branch(
                not(lt(var(magnitude), pow2(add(var(exponent), f(1.0))))),
                vec![assign(exponent, add(var(exponent), f(1.0)), line)],
                Vec::new(),
                line,
            )],
            line,
        ),
        branch(
            lt(var(exponent), f(-1022.0)),
            vec![
                assign(binary_exponent, f(-1074.0), line),
                assign(mantissa, div(var(magnitude), pow2(f(-1074.0))), line),
            ],
            vec![
                assign(binary_exponent, sub(var(exponent), f(52.0)), line),
                assign(
                    mantissa,
                    div(var(magnitude), pow2(var(binary_exponent))),
                    line,
                ),
            ],
            line,
        ),
    ];
    finite.push(branch(var(zero), Vec::new(), exponent_body, line));
    finite.extend([
        put(limbs, int(0), mod_(var(mantissa), f(LIMB_BASE)), line),
        put(
            limbs,
            int(1),
            mod_(floor(div(var(mantissa), f(LIMB_BASE))), f(LIMB_BASE)),
            line,
        ),
        put(
            limbs,
            int(2),
            floor(div(var(mantissa), f(LIMB_BASE * LIMB_BASE))),
            line,
        ),
        assign(limb_count, int(1), line),
        branch(
            not(eq(get(limbs, int(1)), f(0.0))),
            vec![assign(limb_count, int(2), line)],
            Vec::new(),
            line,
        ),
        branch(
            not(eq(get(limbs, int(2)), f(0.0))),
            vec![assign(limb_count, int(3), line)],
            Vec::new(),
            line,
        ),
        assign(
            decimal_scale,
            choose(
                lt(var(binary_exponent), f(0.0)),
                E::Neg(Box::new(var(binary_exponent))),
                f(0.0),
            ),
            line,
        ),
        assign(multiply_count, f(0.0), line),
    ]);

    let mut multiply_by_five = vec![
        assign(index_slot, int(0), line),
        assign(carry, f(0.0), line),
    ];
    multiply_by_five.push(loop_(
        lt(var(index_slot), var(limb_count)),
        vec![
            assign(
                scratch,
                add(mul(get(limbs, var(index_slot)), f(5.0)), var(carry)),
                line,
            ),
            put(
                limbs,
                var(index_slot),
                mod_(var(scratch), f(LIMB_BASE)),
                line,
            ),
            assign(carry, floor(div(var(scratch), f(LIMB_BASE))), line),
            assign(index_slot, add(var(index_slot), int(1)), line),
        ],
        line,
    ));
    multiply_by_five.extend([
        branch(
            not(eq(var(carry), f(0.0))),
            vec![
                assert_stmt(lt(var(limb_count), int(LIMBS)), line),
                put(limbs, var(limb_count), var(carry), line),
                assign(limb_count, add(var(limb_count), int(1)), line),
            ],
            Vec::new(),
            line,
        ),
        assign(multiply_count, add(var(multiply_count), f(1.0)), line),
    ]);
    let multiply_by_five = loop_(
        lt(var(multiply_count), var(decimal_scale)),
        multiply_by_five,
        line,
    );

    let mut multiply_by_two = vec![
        assign(index_slot, int(0), line),
        assign(carry, f(0.0), line),
    ];
    multiply_by_two.push(loop_(
        lt(var(index_slot), var(limb_count)),
        vec![
            assign(
                scratch,
                add(mul(get(limbs, var(index_slot)), f(2.0)), var(carry)),
                line,
            ),
            put(
                limbs,
                var(index_slot),
                mod_(var(scratch), f(LIMB_BASE)),
                line,
            ),
            assign(carry, floor(div(var(scratch), f(LIMB_BASE))), line),
            assign(index_slot, add(var(index_slot), int(1)), line),
        ],
        line,
    ));
    multiply_by_two.extend([
        branch(
            not(eq(var(carry), f(0.0))),
            vec![
                assert_stmt(lt(var(limb_count), int(LIMBS)), line),
                put(limbs, var(limb_count), var(carry), line),
                assign(limb_count, add(var(limb_count), int(1)), line),
            ],
            Vec::new(),
            line,
        ),
        assign(multiply_count, add(var(multiply_count), f(1.0)), line),
    ]);
    let multiply_by_two = loop_(
        lt(var(multiply_count), var(binary_exponent)),
        multiply_by_two,
        line,
    );
    finite.push(branch(
        lt(var(binary_exponent), f(0.0)),
        vec![multiply_by_five],
        vec![multiply_by_two],
        line,
    ));

    finite.extend([
        assign(group_count, int(0), line),
        assign(index_slot, int(0), line),
        loop_(
            lt(var(index_slot), var(limb_count)),
            vec![
                put(work, var(index_slot), get(limbs, var(index_slot)), line),
                assign(index_slot, add(var(index_slot), int(1)), line),
            ],
            line,
        ),
        assign(any, E::Bool(true), line),
    ]);

    let mut divide_groups = vec![
        assign(carry, f(0.0), line),
        assign(quotient_count, int(0), line),
        assign(index_slot, sub(var(limb_count), int(1)), line),
    ];
    divide_groups.push(loop_(
        not(lt(var(index_slot), int(0))),
        vec![
            assign(
                scratch,
                add(mul(var(carry), f(LIMB_BASE)), get(work, var(index_slot))),
                line,
            ),
            assign(quotient, floor(div(var(scratch), f(DECIMAL_BASE))), line),
            assign(
                carry,
                sub(var(scratch), mul(var(quotient), f(DECIMAL_BASE))),
                line,
            ),
            put(work, var(index_slot), var(quotient), line),
            branch(
                and(
                    eq(var(quotient_count), int(0)),
                    not(eq(var(quotient), f(0.0))),
                ),
                vec![assign(quotient_count, add(var(index_slot), int(1)), line)],
                Vec::new(),
                line,
            ),
            assign(index_slot, sub(var(index_slot), int(1)), line),
        ],
        line,
    ));
    divide_groups.extend([
        assign(limb_count, var(quotient_count), line),
        assign(any, not(eq(var(quotient_count), int(0))), line),
        push(groups, var(carry), line),
        assign(group_count, add(var(group_count), int(1)), line),
        assert_stmt(not(lt(int(MAX_GROUPS), var(group_count))), line),
    ]);
    finite.push(loop_(
        or(var(any), eq(var(group_count), int(0))),
        divide_groups,
        line,
    ));

    finite.extend([
        assign(group_index, sub(var(group_count), int(1)), line),
        assign(group_value, get(groups, var(group_index)), line),
        assign(scratch, var(group_value), line),
        assign(high_width, int(1), line),
        loop_(
            not(lt(var(scratch), f(10.0))),
            vec![
                assign(scratch, floor(div(var(scratch), f(10.0))), line),
                assign(high_width, add(var(high_width), int(1)), line),
            ],
            line,
        ),
        assign(
            total_digits,
            add(mul(sub(var(group_count), int(1)), int(7)), var(high_width)),
            line,
        ),
        assign(group_index, sub(var(group_count), int(1)), line),
    ]);

    let emit_group = vec![
        assign(group_value, get(groups, var(group_index)), line),
        assign(
            group_width,
            choose(
                eq(var(group_index), sub(var(group_count), int(1))),
                var(high_width),
                int(7),
            ),
            line,
        ),
        assign(factor, f(1.0), line),
        assign(cursor, int(1), line),
        loop_(
            lt(var(cursor), var(group_width)),
            vec![
                assign(factor, mul(var(factor), f(10.0)), line),
                assign(cursor, add(var(cursor), int(1)), line),
            ],
            line,
        ),
        loop_(
            not(lt(var(factor), f(1.0))),
            vec![
                assign(digit, floor(div(var(group_value), var(factor))), line),
                assign(
                    group_value,
                    sub(var(group_value), mul(var(digit), var(factor))),
                    line,
                ),
                push(digits, var(digit), line),
                assign(factor, div(var(factor), f(10.0)), line),
            ],
            line,
        ),
        assign(group_index, sub(var(group_index), int(1)), line),
    ];
    finite.push(loop_(not(lt(var(group_index), int(0))), emit_group, line));
    finite.extend([
        assign(
            exponent,
            sub(sub(num(var(total_digits)), var(decimal_scale)), f(1.0)),
            line,
        ),
        assign(index_slot, int(0), line),
    ]);

    let collect_significant = vec![
        branch(
            lt(var(index_slot), var(total_digits)),
            vec![assign(digit, get(digits, var(index_slot)), line)],
            vec![assign(digit, f(0.0), line)],
            line,
        ),
        push(significant, var(digit), line),
        assign(index_slot, add(var(index_slot), int(1)), line),
    ];
    finite.push(loop_(
        lt(var(index_slot), var(precision_count)),
        collect_significant,
        line,
    ));
    finite.extend([
        assign(round_up, E::Bool(false), line),
        branch(
            lt(var(precision_count), var(total_digits)),
            vec![
                assign(digit, get(digits, var(precision_count)), line),
                assign(round_up, not(lt(var(digit), f(5.0))), line),
            ],
            Vec::new(),
            line,
        ),
        assign(carry, choose(var(round_up), f(1.0), f(0.0)), line),
        assign(index_slot, sub(var(precision_count), int(1)), line),
    ]);
    finite.push(loop_(
        not(lt(var(index_slot), int(0))),
        vec![
            assign(
                digit,
                add(get(significant, var(index_slot)), var(carry)),
                line,
            ),
            branch(
                lt(var(digit), f(10.0)),
                vec![
                    put(significant, var(index_slot), var(digit), line),
                    assign(carry, f(0.0), line),
                ],
                vec![
                    put(significant, var(index_slot), f(0.0), line),
                    assign(carry, f(1.0), line),
                ],
                line,
            ),
            assign(index_slot, sub(var(index_slot), int(1)), line),
        ],
        line,
    ));
    finite.push(branch(
        not(eq(var(carry), f(0.0))),
        vec![
            put(significant, int(0), f(1.0), line),
            assign(exponent, add(var(exponent), f(1.0)), line),
            assign(index_slot, int(1), line),
            loop_(
                lt(var(index_slot), var(precision_count)),
                vec![
                    put(significant, var(index_slot), f(0.0), line),
                    assign(index_slot, add(var(index_slot), int(1)), line),
                ],
                line,
            ),
        ],
        Vec::new(),
        line,
    ));

    let mut fixed = vec![
        branch(
            var(negative),
            ascii(units, unit, "-", line),
            Vec::new(),
            line,
        ),
        assign(
            integer_digits,
            call(
                B::CheckedIntFromNumber.call_index(),
                vec![add(var(exponent), f(1.0))],
            ),
            line,
        ),
    ];
    fixed.push(branch(
        not(lt(int(0), var(integer_digits))),
        {
            let mut fractional = ascii(units, unit, "0.", line);
            fractional.push(assign(cursor, E::Neg(Box::new(var(integer_digits))), line));
            fractional.push(loop_(
                lt(int(0), var(cursor)),
                {
                    let mut zero = ascii(units, unit, "0", line);
                    zero.push(assign(cursor, sub(var(cursor), int(1)), line));
                    zero
                },
                line,
            ));
            fractional.push(assign(cursor, int(0), line));
            fractional.push(loop_(
                lt(var(cursor), var(precision_count)),
                vec![
                    assign(digit, get(significant, var(cursor)), line),
                    assign(unit, call(decode, vec![add(var(digit), f(48.0))]), line),
                    push(units, var(unit), line),
                    assign(cursor, add(var(cursor), int(1)), line),
                ],
                line,
            ));
            fractional
        },
        {
            let mut integer = vec![assign(cursor, int(0), line)];
            integer.push(loop_(
                lt(var(cursor), var(precision_count)),
                vec![
                    branch(
                        and(
                            eq(var(cursor), var(integer_digits)),
                            lt(var(integer_digits), var(precision_count)),
                        ),
                        ascii(units, unit, ".", line),
                        Vec::new(),
                        line,
                    ),
                    assign(digit, get(significant, var(cursor)), line),
                    assign(unit, call(decode, vec![add(var(digit), f(48.0))]), line),
                    push(units, var(unit), line),
                    assign(cursor, add(var(cursor), int(1)), line),
                ],
                line,
            ));
            integer
        },
        line,
    ));

    let mut scientific = vec![
        branch(
            var(negative),
            ascii(units, unit, "-", line),
            Vec::new(),
            line,
        ),
        assign(digit, get(significant, int(0)), line),
        assign(unit, call(decode, vec![add(var(digit), f(48.0))]), line),
        push(units, var(unit), line),
        branch(
            lt(int(1), var(precision_count)),
            {
                let mut fractional = ascii(units, unit, ".", line);
                fractional.push(assign(cursor, int(1), line));
                fractional.push(loop_(
                    lt(var(cursor), var(precision_count)),
                    vec![
                        assign(digit, get(significant, var(cursor)), line),
                        assign(unit, call(decode, vec![add(var(digit), f(48.0))]), line),
                        push(units, var(unit), line),
                        assign(cursor, add(var(cursor), int(1)), line),
                    ],
                    line,
                ));
                fractional
            },
            Vec::new(),
            line,
        ),
        assign(unit, int(i64::from(b'e')), line),
        push(units, var(unit), line),
        branch(
            lt(var(exponent), f(0.0)),
            ascii(units, unit, "-", line),
            ascii(units, unit, "+", line),
            line,
        ),
        assign(
            exponent_value,
            choose(
                lt(var(exponent), f(0.0)),
                E::Neg(Box::new(var(exponent))),
                var(exponent),
            ),
            line,
        ),
        assign(
            exponent_digits,
            call(B::ArrayNew.call_index(), vec![]),
            line,
        ),
    ];
    scientific.push(loop_(
        not(lt(var(exponent_value), f(10.0))),
        vec![
            push(exponent_digits, mod_(var(exponent_value), f(10.0)), line),
            assign(
                exponent_value,
                floor(div(var(exponent_value), f(10.0))),
                line,
            ),
        ],
        line,
    ));
    scientific.extend([
        push(exponent_digits, var(exponent_value), line),
        assign(
            exponent_cursor,
            sub(
                call(
                    B::Len.call_index(),
                    vec![E::Borrow(Box::new(var(exponent_digits)))],
                ),
                int(1),
            ),
            line,
        ),
        loop_(
            not(lt(var(exponent_cursor), int(0))),
            vec![
                assign(digit, get(exponent_digits, var(exponent_cursor)), line),
                assign(unit, call(decode, vec![add(var(digit), f(48.0))]), line),
                push(units, var(unit), line),
                assign(exponent_cursor, sub(var(exponent_cursor), int(1)), line),
            ],
            line,
        ),
    ]);
    finite.push(branch(
        or(
            lt(var(exponent), f(-6.0)),
            not(lt(var(exponent), var(precision))),
        ),
        scientific,
        fixed,
        line,
    ));

    let precision_error = or(
        or(
            not(eq(var(precision), var(precision))),
            lt(var(precision), f(1.0)),
        ),
        lt(f(MAX_PRECISION), var(precision)),
    );
    let finite_number = not(or(var(nan), var(infinite)));
    let publish_result = vec![
        assign(frame, call(heap.root_enter, vec![var(c), int(2)]), line),
        assign(
            published,
            call(publish, vec![var(c), var(units), var(frame), int(1)]),
            line,
        ),
        assign(
            out,
            value::result_ok(value::completion_return(var(published)), source_span),
            line,
        ),
        e.effect(heap.root_leave, vec![var(c), var(frame)])?,
    ];
    let mut format_value = vec![assign(units, call(B::ArrayNew.call_index(), vec![]), line)];
    format_value.push(branch(
        or(var(nan), var(infinite)),
        special,
        vec![branch(
            var(zero),
            {
                let mut body = vec![assign(
                    precision_count,
                    call(decode, vec![var(precision)]),
                    line,
                )];
                body.extend(zero_body);
                body
            },
            finite,
            line,
        )],
        line,
    ));
    format_value.extend(publish_result);

    let body = e.finish(vec![
        assign(number, var(input), line),
        assign(precision, var(precision_arg), line),
        assign(negative, lt(var(number), f(0.0)), line),
        assign(
            magnitude,
            choose(var(negative), E::Neg(Box::new(var(number))), var(number)),
            line,
        ),
        assign(nan, not(eq(var(number), var(number))), line),
        assign(infinite, eq(var(magnitude), f(f64::INFINITY)), line),
        assign(zero, eq(var(magnitude), f(0.0)), line),
        branch(
            and(and(var(precision_provided), finite_number), precision_error),
            range_error,
            vec![branch(
                not(var(precision_provided)),
                fallback,
                format_value,
                line,
            )],
            line,
        ),
    ]);
    super::object::declare(
        ir,
        stmts,
        NAME,
        index,
        vec![c, input, precision_arg, precision_provided],
        vec![carrier_schema.clone(), T::Number, T::Number, T::Bool],
        value::logical_result_schema(),
        body,
        var(out),
        line,
    );
    Ok(())
}
