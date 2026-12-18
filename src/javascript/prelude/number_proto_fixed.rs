//! Bounded exact-binary64 implementation of `Number.prototype.toFixed`.
//!
//! For finite magnitudes below 1e21, the input is represented as an exact
//! integer mantissa times a power of two. Multiplication by 5^digits and the
//! binary shift are performed in base-2^26 limbs, then rounded by inspecting
//! the first discarded bit (Micro chooses the larger magnitude on ties).
//! The rounded scaled integer is converted to decimal in base-10^7 groups.
//! Larger values and non-finite values reuse the admitted Number-to-string
//! producer, matching Micro's 1e21 notation cutoff.

use super::super::{
    lowerer::{Lowerer, assert_stmt},
    representation as value,
};
use super::object::{
    Emit, add, and, assign, branch, call, choose, eq, int, lt, mul, not, num, or, sub, var,
};
use swc_common::Span;
use vm::{BuiltinFunction as B, Expr as E, FrontendIr, ParseError, Stmt as S, TypeSchema as T};

const NAME: &str = "__compat_es5_number_proto_to_fixed";
const FRACTION_ERROR: &str = "invalid number of digits";
const MAX_FRACTION_DIGITS: f64 = 20.0;
const FREE_FORMAT_LIMIT: f64 = 1e21;
const LIMB_BITS: f64 = 26.0;
const LIMB_BASE: f64 = 67_108_864.0;
const DECIMAL_BASE: f64 = 10_000_000.0;
const LIMBS: usize = 6;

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

fn push_ascii(units: u16, unit: u16, code: i64, line: u32) -> Vec<S> {
    vec![assign(unit, int(code), line), push(units, var(unit), line)]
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
            "Number.prototype.toFixed requires the installed UTF-16 bridge",
        )
    })?;
    let number_string = lower.number_string_managed();
    let heap = lower.heap_ref(span)?.helpers;
    let c = lower.slot(span)?;
    let input = lower.slot(span)?;
    let digits = lower.slot(span)?;
    let mut e = Emit::new(lower, span, c)?;
    let line = e.line;
    let source_span = e.lower.ir_span(span);
    let out = e.temp(
        value::logical_result_schema(),
        value::result_ok(value::completion_normal(), source_span),
    )?;
    let frame = e.integer()?;
    let number = e.temp(T::Number, f(0.0))?;
    let fraction_digits = e.temp(T::Number, f(0.0))?;
    let magnitude = e.temp(T::Number, f(0.0))?;
    let negative = e.boolean()?;
    let zero = e.boolean()?;
    let nan = e.boolean()?;
    let fallback = e.boolean()?;
    let published = e.boxed()?;
    let error = e.boxed()?;
    let units = e.temp(
        T::Array(Box::new(T::Int)),
        call(B::ArrayNew.call_index(), vec![]),
    )?;
    let groups = e.temp(
        T::Array(Box::new(T::Number)),
        call(B::ArrayNew.call_index(), vec![]),
    )?;
    let group_digits = e.temp(
        T::Array(Box::new(T::Number)),
        call(B::ArrayNew.call_index(), vec![]),
    )?;
    let limbs = e.temp(
        T::Array(Box::new(T::Number)),
        call(B::ArrayNew.call_index(), vec![]),
    )?;
    let scaled = e.temp(
        T::Array(Box::new(T::Number)),
        call(B::ArrayNew.call_index(), vec![]),
    )?;
    let work = e.temp(
        T::Array(Box::new(T::Number)),
        call(B::ArrayNew.call_index(), vec![]),
    )?;

    let exponent = e.temp(T::Number, f(0.0))?;
    let binary_exponent = e.temp(T::Number, f(0.0))?;
    let exponent_power = e.temp(T::Number, f(0.0))?;
    let mantissa = e.temp(T::Number, f(0.0))?;
    let shift = e.temp(T::Number, f(0.0))?;
    let shift_magnitude = e.temp(T::Number, f(0.0))?;
    let whole = e.temp(T::Number, f(0.0))?;
    let bit_shift = e.temp(T::Number, f(0.0))?;
    let factor = e.temp(T::Number, f(1.0))?;
    let whole_index = e.integer()?;
    let source_index = e.integer()?;
    let adjacent_index = e.integer()?;
    let dropped_bit = e.temp(T::Number, f(0.0))?;
    let dropped_whole = e.temp(T::Number, f(0.0))?;
    let dropped_index = e.integer()?;
    let dropped_offset = e.temp(T::Number, f(0.0))?;
    let dropped_factor = e.temp(T::Number, f(1.0))?;
    let round_bit = e.temp(T::Number, f(0.0))?;
    let round_up = e.boolean()?;
    let carry = e.temp(T::Number, f(0.0))?;
    let scratch = e.temp(T::Number, f(0.0))?;
    let quotient = e.temp(T::Number, f(0.0))?;
    let index_slot = e.integer()?;
    let multiply_count = e.temp(T::Number, f(0.0))?;
    let any = e.boolean()?;
    let group_count = e.integer()?;
    let group_index = e.integer()?;
    let group_value = e.temp(T::Number, f(0.0))?;
    let top_value = e.temp(T::Number, f(0.0))?;
    let high_width = e.integer()?;
    let width = e.integer()?;
    let group_digit_count = e.integer()?;
    let cursor = e.integer()?;
    let digit = e.temp(T::Number, f(0.0))?;
    let unit = e.integer()?;
    let total_digits = e.temp(T::Number, f(0.0))?;
    let integer_digits = e.temp(T::Number, f(0.0))?;
    let digits_emitted = e.temp(T::Number, f(0.0))?;
    let zeros = e.temp(T::Number, f(0.0))?;
    let short_format = e.boolean()?;
    let decode = e.decode;

    let mut range_error = Vec::new();
    let message = FRACTION_ERROR;
    let rejection_cells = (super::super::heap::FRAME_FIXED_CELLS
        + 2 * super::super::heap::FRAME_CELLS_PER_ENTRY)
        + (super::super::heap::STRING_HEADER_CELLS
            + message.len() as i64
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
    let message_value = super::intrinsics::string(&mut e, message, frame, 0, &mut range_error)?;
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

    let fallback_body = vec![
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

    let mut algorithm = vec![
        assign(units, call(B::ArrayNew.call_index(), vec![]), line),
        assign(groups, call(B::ArrayNew.call_index(), vec![]), line),
        assign(group_digits, call(B::ArrayNew.call_index(), vec![]), line),
        assign(limbs, call(B::ArrayNew.call_index(), vec![]), line),
        assign(scaled, call(B::ArrayNew.call_index(), vec![]), line),
        assign(work, call(B::ArrayNew.call_index(), vec![]), line),
    ];
    for _ in 0..LIMBS {
        algorithm.push(push(limbs, f(0.0), line));
        algorithm.push(push(scaled, f(0.0), line));
        algorithm.push(push(work, f(0.0), line));
    }
    algorithm.extend([
        assign(negative, lt(var(number), f(0.0)), line),
        assign(
            magnitude,
            choose(var(negative), E::Neg(Box::new(var(number))), var(number)),
            line,
        ),
        assign(zero, eq(var(magnitude), f(0.0)), line),
        assign(exponent, f(0.0), line),
        assign(binary_exponent, f(-1074.0), line),
        assign(mantissa, f(0.0), line),
    ]);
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
    algorithm.push(branch(var(zero), Vec::new(), exponent_body, line));
    algorithm.extend([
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
        assign(multiply_count, f(0.0), line),
    ]);
    algorithm.push(loop_(
        lt(var(multiply_count), var(fraction_digits)),
        {
            let mut body = vec![
                assign(carry, f(0.0), line),
                assign(index_slot, int(0), line),
            ];
            body.push(loop_(
                lt(var(index_slot), int(LIMBS as i64)),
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
            body.push(assign(
                multiply_count,
                add(var(multiply_count), f(1.0)),
                line,
            ));
            body
        },
        line,
    ));
    algorithm.extend([
        assign(shift, add(var(binary_exponent), var(fraction_digits)), line),
        assign(index_slot, int(0), line),
    ]);

    let mut left_shift = vec![
        assign(whole, floor(div(var(shift), f(LIMB_BITS))), line),
        assign(whole_index, call(decode, vec![var(whole)]), line),
        assign(
            bit_shift,
            sub(var(shift), mul(var(whole), f(LIMB_BITS))),
            line,
        ),
        assign(factor, pow2(var(bit_shift)), line),
        assign(index_slot, int(0), line),
    ];
    left_shift.push(loop_(
        lt(var(index_slot), int(LIMBS as i64)),
        vec![
            assign(source_index, sub(var(index_slot), var(whole_index)), line),
            assign(carry, f(0.0), line),
            assign(round_bit, f(0.0), line),
            branch(
                not(lt(var(source_index), int(0))),
                vec![assign(
                    carry,
                    mod_(
                        mul(get(limbs, var(source_index)), var(factor)),
                        f(LIMB_BASE),
                    ),
                    line,
                )],
                Vec::new(),
                line,
            ),
            branch(
                lt(var(whole_index), var(index_slot)),
                vec![
                    assign(adjacent_index, sub(var(source_index), int(1)), line),
                    assign(
                        round_bit,
                        floor(div(
                            mul(get(limbs, var(adjacent_index)), var(factor)),
                            f(LIMB_BASE),
                        )),
                        line,
                    ),
                ],
                Vec::new(),
                line,
            ),
            put(
                scaled,
                var(index_slot),
                add(var(carry), var(round_bit)),
                line,
            ),
            assign(index_slot, add(var(index_slot), int(1)), line),
        ],
        line,
    ));

    let mut right_shift = vec![
        assign(shift_magnitude, E::Neg(Box::new(var(shift))), line),
        assign(whole, floor(div(var(shift_magnitude), f(LIMB_BITS))), line),
        assign(whole_index, call(decode, vec![var(whole)]), line),
        assign(
            bit_shift,
            sub(var(shift_magnitude), mul(var(whole), f(LIMB_BITS))),
            line,
        ),
        assign(factor, pow2(var(bit_shift)), line),
        assign(index_slot, int(0), line),
    ];
    right_shift.push(loop_(
        lt(var(index_slot), int(LIMBS as i64)),
        vec![
            assign(source_index, add(var(index_slot), var(whole_index)), line),
            assign(carry, f(0.0), line),
            assign(round_bit, f(0.0), line),
            branch(
                lt(var(source_index), int(LIMBS as i64)),
                vec![
                    assign(
                        carry,
                        floor(div(get(limbs, var(source_index)), var(factor))),
                        line,
                    ),
                    assign(adjacent_index, add(var(source_index), int(1)), line),
                    branch(
                        lt(var(adjacent_index), int(LIMBS as i64)),
                        vec![assign(
                            round_bit,
                            mul(
                                mod_(get(limbs, var(adjacent_index)), var(factor)),
                                div(f(LIMB_BASE), var(factor)),
                            ),
                            line,
                        )],
                        Vec::new(),
                        line,
                    ),
                ],
                Vec::new(),
                line,
            ),
            put(
                scaled,
                var(index_slot),
                add(var(carry), var(round_bit)),
                line,
            ),
            assign(index_slot, add(var(index_slot), int(1)), line),
        ],
        line,
    ));
    right_shift.extend([
        assign(dropped_bit, sub(var(shift_magnitude), f(1.0)), line),
        assign(
            dropped_whole,
            floor(div(var(dropped_bit), f(LIMB_BITS))),
            line,
        ),
        assign(dropped_index, call(decode, vec![var(dropped_whole)]), line),
        assign(
            dropped_offset,
            sub(var(dropped_bit), mul(var(dropped_whole), f(LIMB_BITS))),
            line,
        ),
        assign(dropped_factor, pow2(var(dropped_offset)), line),
        assign(round_bit, f(0.0), line),
        assign(round_up, E::Bool(false), line),
        branch(
            lt(var(dropped_index), int(LIMBS as i64)),
            vec![
                assign(
                    round_bit,
                    mod_(
                        floor(div(get(limbs, var(dropped_index)), var(dropped_factor))),
                        f(2.0),
                    ),
                    line,
                ),
                assign(round_up, eq(var(round_bit), f(1.0)), line),
            ],
            Vec::new(),
            line,
        ),
        assign(carry, choose(var(round_up), f(1.0), f(0.0)), line),
        assign(index_slot, int(0), line),
    ]);
    right_shift.push(loop_(
        lt(var(index_slot), int(LIMBS as i64)),
        vec![
            assign(scratch, add(get(scaled, var(index_slot)), var(carry)), line),
            put(
                scaled,
                var(index_slot),
                mod_(var(scratch), f(LIMB_BASE)),
                line,
            ),
            assign(carry, floor(div(var(scratch), f(LIMB_BASE))), line),
            assign(index_slot, add(var(index_slot), int(1)), line),
        ],
        line,
    ));
    algorithm.push(branch(
        not(lt(var(shift), f(0.0))),
        left_shift,
        right_shift,
        line,
    ));

    for index in 0..LIMBS {
        algorithm.push(put(
            work,
            int(index as i64),
            get(scaled, int(index as i64)),
            line,
        ));
    }
    algorithm.extend([
        assign(group_count, int(0), line),
        assign(
            any,
            or(
                or(
                    not(eq(get(work, int(0)), f(0.0))),
                    not(eq(get(work, int(1)), f(0.0))),
                ),
                or(
                    or(
                        not(eq(get(work, int(2)), f(0.0))),
                        not(eq(get(work, int(3)), f(0.0))),
                    ),
                    or(
                        not(eq(get(work, int(4)), f(0.0))),
                        not(eq(get(work, int(5)), f(0.0))),
                    ),
                ),
            ),
            line,
        ),
    ]);
    let mut divide_to_groups = vec![
        assign(carry, f(0.0), line),
        assign(index_slot, int((LIMBS - 1) as i64), line),
    ];
    divide_to_groups.push(loop_(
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
            assign(index_slot, sub(var(index_slot), int(1)), line),
        ],
        line,
    ));
    divide_to_groups.extend([
        push(groups, var(carry), line),
        assign(group_count, add(var(group_count), int(1)), line),
        assert_stmt(not(lt(int(LIMBS as i64), var(group_count))), line),
        assign(
            any,
            or(
                or(
                    not(eq(get(work, int(0)), f(0.0))),
                    not(eq(get(work, int(1)), f(0.0))),
                ),
                or(
                    or(
                        not(eq(get(work, int(2)), f(0.0))),
                        not(eq(get(work, int(3)), f(0.0))),
                    ),
                    or(
                        not(eq(get(work, int(4)), f(0.0))),
                        not(eq(get(work, int(5)), f(0.0))),
                    ),
                ),
            ),
            line,
        ),
    ]);
    algorithm.push(loop_(
        or(var(any), eq(var(group_count), int(0))),
        divide_to_groups,
        line,
    ));
    algorithm.extend([
        assign(group_index, sub(var(group_count), int(1)), line),
        assign(top_value, get(groups, var(group_index)), line),
        assign(scratch, var(top_value), line),
        assign(high_width, int(1), line),
    ]);
    algorithm.push(loop_(
        not(lt(var(scratch), f(10.0))),
        vec![
            assign(scratch, floor(div(var(scratch), f(10.0))), line),
            assign(high_width, add(var(high_width), int(1)), line),
        ],
        line,
    ));
    algorithm.extend([
        assign(
            total_digits,
            add(
                mul(num(sub(var(group_count), int(1))), f(7.0)),
                num(var(high_width)),
            ),
            line,
        ),
        assign(
            short_format,
            not(lt(var(fraction_digits), var(total_digits))),
            line,
        ),
        assign(digits_emitted, f(0.0), line),
        branch(
            var(negative),
            push_ascii(units, unit, 45, line),
            Vec::new(),
            line,
        ),
        branch(
            var(short_format),
            {
                let mut body = push_ascii(units, unit, 48, line);
                body.push(branch(
                    lt(f(0.0), var(fraction_digits)),
                    {
                        let mut fraction = push_ascii(units, unit, 46, line);
                        fraction.extend([
                            assign(zeros, sub(var(fraction_digits), var(total_digits)), line),
                            loop_(
                                lt(f(0.0), var(zeros)),
                                {
                                    let mut zero = push_ascii(units, unit, 48, line);
                                    zero.push(assign(zeros, sub(var(zeros), f(1.0)), line));
                                    zero
                                },
                                line,
                            ),
                        ]);
                        fraction
                    },
                    Vec::new(),
                    line,
                ));
                body
            },
            vec![assign(
                integer_digits,
                sub(var(total_digits), var(fraction_digits)),
                line,
            )],
            line,
        ),
        assign(group_index, sub(var(group_count), int(1)), line),
    ]);
    let mut emit_group = vec![
        assign(group_value, get(groups, var(group_index)), line),
        assign(
            width,
            choose(
                eq(var(group_index), sub(var(group_count), int(1))),
                var(high_width),
                int(7),
            ),
            line,
        ),
        assign(group_digits, call(B::ArrayNew.call_index(), vec![]), line),
        assign(group_digit_count, int(0), line),
    ];
    emit_group.push(loop_(
        lt(var(group_digit_count), var(width)),
        vec![
            assign(digit, mod_(var(group_value), f(10.0)), line),
            assign(group_value, floor(div(var(group_value), f(10.0))), line),
            push(group_digits, var(digit), line),
            assign(group_digit_count, add(var(group_digit_count), int(1)), line),
        ],
        line,
    ));
    emit_group.push(assign(cursor, sub(var(width), int(1)), line));
    emit_group.push(loop_(
        not(lt(var(cursor), int(0))),
        {
            let mut body = vec![branch(
                and(
                    and(not(var(short_format)), lt(f(0.0), var(fraction_digits))),
                    eq(var(digits_emitted), var(integer_digits)),
                ),
                push_ascii(units, unit, 46, line),
                Vec::new(),
                line,
            )];
            body.extend([
                assign(digit, get(group_digits, var(cursor)), line),
                assign(unit, call(decode, vec![add(var(digit), f(48.0))]), line),
                push(units, var(unit), line),
                assign(digits_emitted, add(var(digits_emitted), f(1.0)), line),
                assign(cursor, sub(var(cursor), int(1)), line),
            ]);
            body
        },
        line,
    ));
    emit_group.push(assign(group_index, sub(var(group_index), int(1)), line));
    algorithm.push(loop_(not(lt(var(group_index), int(0))), emit_group, line));
    algorithm.extend([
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
    ]);

    let body = e.finish(vec![
        assign(number, var(input), line),
        assign(
            fraction_digits,
            choose(eq(var(digits), var(digits)), var(digits), f(0.0)),
            line,
        ),
        assign(negative, lt(var(number), f(0.0)), line),
        assign(
            magnitude,
            choose(var(negative), E::Neg(Box::new(var(number))), var(number)),
            line,
        ),
        assign(nan, not(eq(var(number), var(number))), line),
        assign(
            fallback,
            or(var(nan), not(lt(var(magnitude), f(FREE_FORMAT_LIMIT)))),
            line,
        ),
        branch(
            or(
                lt(var(fraction_digits), f(0.0)),
                lt(f(MAX_FRACTION_DIGITS), var(fraction_digits)),
            ),
            range_error,
            vec![branch(var(fallback), fallback_body, algorithm, line)],
            line,
        ),
    ]);
    super::object::declare(
        ir,
        stmts,
        NAME,
        index,
        vec![c, input, digits],
        vec![carrier_schema.clone(), T::Number, T::Number],
        value::logical_result_schema(),
        body,
        var(out),
        line,
    );
    Ok(())
}
