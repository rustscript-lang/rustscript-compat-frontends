//! Exact binary64 implementation of `Number.prototype.toExponential`.
//!
//! Finite numbers are decomposed into an integer mantissa and a power of two.
//! Multiplying the mantissa by the matching power of five yields the exact
//! terminating decimal expansion; the requested significant digits can then
//! be rounded directly from that expansion, including exact half-way cases.
//! The no-digits form scans Core's shortest Number spelling and converts its
//! decimal-point placement to exponential notation.

use super::super::{
    lowerer::{Lowerer, assert_stmt},
    representation as value,
};
use super::object::{
    Emit, add, and, assign, branch, call, choose, eq, int, lt, mul, not, num, or, sub, var,
};
use swc_common::Span;
use vm::{BuiltinFunction as B, Expr as E, FrontendIr, ParseError, Stmt as S, TypeSchema as T};

const NAME: &str = "__compat_es5_number_proto_to_exponential";
const DIGITS_ERROR: &str = "invalid number of digits";
const MAX_FRACTION_DIGITS: f64 = 100.0;
const LIMB_BASE: f64 = 67_108_864.0;
const DECIMAL_BASE: f64 = 10_000_000.0;
const LIMBS: usize = 100;
const MAX_GROUPS: usize = 112;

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

fn append_exponent(
    exponent: u16,
    units: u16,
    unit: u16,
    exp_value: u16,
    exp_digit: u16,
    exp_cursor: u16,
    exp_digits: u16,
    decode: u16,
    line: u32,
) -> Vec<S> {
    let mut body = push_ascii(units, unit, 101, line);
    body.push(branch(
        lt(var(exponent), f(0.0)),
        push_ascii(units, unit, 45, line),
        push_ascii(units, unit, 43, line),
        line,
    ));
    body.extend([
        assign(
            exp_value,
            choose(
                lt(var(exponent), f(0.0)),
                E::Neg(Box::new(var(exponent))),
                var(exponent),
            ),
            line,
        ),
        assign(exp_digits, call(B::ArrayNew.call_index(), vec![]), line),
        branch(
            eq(var(exp_value), f(0.0)),
            vec![push(exp_digits, f(0.0), line)],
            vec![loop_(
                lt(f(0.0), var(exp_value)),
                vec![
                    assign(exp_digit, mod_(var(exp_value), f(10.0)), line),
                    assign(exp_value, floor(div(var(exp_value), f(10.0))), line),
                    push(exp_digits, var(exp_digit), line),
                ],
                line,
            )],
            line,
        ),
        assign(
            exp_cursor,
            sub(
                call(
                    B::Len.call_index(),
                    vec![E::Borrow(Box::new(var(exp_digits)))],
                ),
                int(1),
            ),
            line,
        ),
    ]);
    body.push(loop_(
        not(lt(var(exp_cursor), int(0))),
        vec![
            assign(exp_digit, get(exp_digits, var(exp_cursor)), line),
            assign(
                unit,
                call(decode, vec![num(add(var(exp_digit), f(48.0)))]),
                line,
            ),
            push(units, var(unit), line),
            assign(exp_cursor, sub(var(exp_cursor), int(1)), line),
        ],
        line,
    ));
    body
}

fn digit_from_char(character: E) -> E {
    let mut digit = int(0);
    for value in (0..=9).rev() {
        digit = choose(
            eq(character.clone(), E::String(value.to_string())),
            int(value),
            digit,
        );
    }
    digit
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
            "Number.prototype.toExponential requires the installed UTF-16 bridge",
        )
    })?;
    let heap = lower.heap_ref(span)?.helpers;
    let c = lower.slot(span)?;
    let input = lower.slot(span)?;
    let fraction_arg = lower.slot(span)?;
    let has_fraction_arg = lower.slot(span)?;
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
    let fraction_digits = e.temp(T::Number, f(0.0))?;
    let fraction_count = e.integer()?;
    let significant_count = e.integer()?;
    let magnitude = e.temp(T::Number, f(0.0))?;
    let negative = e.boolean()?;
    let nan = e.boolean()?;
    let infinite = e.boolean()?;
    let finite = e.boolean()?;
    let zero = e.boolean()?;
    let exponent = e.temp(T::Number, f(0.0))?;
    let exponent_power = e.temp(T::Number, f(0.0))?;
    let binary_exponent = e.temp(T::Number, f(0.0))?;
    let mantissa = e.temp(T::Number, f(0.0))?;
    let scale = e.integer()?;
    let decimal_scale = e.integer()?;
    let factor = e.temp(T::Number, f(0.0))?;
    let limbs = e.temp(
        T::Array(Box::new(T::Number)),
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
    let decimal_digits = e.temp(
        T::Array(Box::new(T::Number)),
        call(B::ArrayNew.call_index(), vec![]),
    )?;
    let significant_digits = e.temp(
        T::Array(Box::new(T::Number)),
        call(B::ArrayNew.call_index(), vec![]),
    )?;
    let free_digits = e.temp(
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
    let published = e.boxed()?;
    let error = e.boxed()?;
    let used_limbs = e.integer()?;
    let multiply_count = e.integer()?;
    let index_slot = e.integer()?;
    let carry = e.temp(T::Number, f(0.0))?;
    let scratch = e.temp(T::Number, f(0.0))?;
    let quotient = e.temp(T::Number, f(0.0))?;
    let group_count = e.integer()?;
    let group_index = e.integer()?;
    let group_value = e.temp(T::Number, f(0.0))?;
    let top_value = e.temp(T::Number, f(0.0))?;
    let high_width = e.integer()?;
    let group_width = e.integer()?;
    let group_digit_count = e.integer()?;
    let cursor = e.integer()?;
    let decimal_digit_count = e.integer()?;
    let decimal_point = e.integer()?;
    let decimal_exponent = e.integer()?;
    let output_exponent = e.temp(T::Number, f(0.0))?;
    let digit = e.temp(T::Number, f(0.0))?;
    let unit = e.integer()?;
    let round_up = e.boolean()?;
    let round_carry = e.boolean()?;
    let free_text = e.temp(T::String, E::String(String::new()))?;
    let free_text_length = e.integer()?;
    let scan_index = e.integer()?;
    let character = e.temp(T::String, E::String(String::new()))?;
    let character_digit = e.integer()?;
    let in_exponent = e.boolean()?;
    let saw_point = e.boolean()?;
    let exponent_negative = e.boolean()?;
    let parsed_exponent = e.integer()?;
    let free_digit_count = e.integer()?;
    let first_nonzero = e.integer()?;
    let last_nonzero = e.integer()?;
    let trim_active = e.boolean()?;
    let exp_value = e.temp(T::Number, f(0.0))?;
    let exp_digit = e.temp(T::Number, f(0.0))?;
    let exp_cursor = e.integer()?;

    let range_cells = (super::super::heap::FRAME_FIXED_CELLS
        + 2 * super::super::heap::FRAME_CELLS_PER_ENTRY)
        + (super::super::heap::STRING_HEADER_CELLS
            + DIGITS_ERROR.len() as i64
            + super::super::heap::RAW_HEADER_CELLS)
        + (super::super::heap::ERROR_HEADER_CELLS + super::super::heap::RAW_HEADER_CELLS)
        + super::super::heap::DIR_PAGE_CELLS;
    let mut range_error = vec![assert_stmt(
        not(lt(
            int(super::super::heap::PHYSICAL_CEILING),
            add(
                e.decoded(int(super::super::heap::HDR_HEAP_END)),
                int(range_cells),
            ),
        )),
        line,
    )];
    range_error.push(assign(
        frame,
        call(heap.root_enter, vec![var(c), int(2)]),
        line,
    ));
    let message = super::intrinsics::string(&mut e, DIGITS_ERROR, frame, 0, &mut range_error)?;
    super::intrinsics::text_error(&mut e, message, true, error, frame, 1, &mut range_error)?;
    range_error.push(assign(
        out,
        value::result_err(var(error), source_span),
        line,
    ));
    range_error.push(e.effect(heap.root_leave, vec![var(c), var(frame)])?);

    let mut exact_decimal = vec![
        assign(limbs, call(B::ArrayNew.call_index(), vec![]), line),
        assign(groups, call(B::ArrayNew.call_index(), vec![]), line),
        assign(decimal_digits, call(B::ArrayNew.call_index(), vec![]), line),
    ];
    for _ in 0..LIMBS {
        exact_decimal.push(push(limbs, f(0.0), line));
    }
    exact_decimal.extend([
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
        assign(
            used_limbs,
            choose(
                lt(var(mantissa), f(LIMB_BASE)),
                int(1),
                choose(lt(var(mantissa), f(LIMB_BASE * LIMB_BASE)), int(2), int(3)),
            ),
            line,
        ),
        assign(
            exponent_power,
            choose(
                lt(var(binary_exponent), f(0.0)),
                E::Neg(Box::new(var(binary_exponent))),
                var(binary_exponent),
            ),
            line,
        ),
        assign(scale, call(decode, vec![num(var(exponent_power))]), line),
        assign(
            decimal_scale,
            choose(lt(var(binary_exponent), f(0.0)), var(scale), int(0)),
            line,
        ),
        assign(
            factor,
            choose(lt(var(binary_exponent), f(0.0)), f(5.0), f(2.0)),
            line,
        ),
        assign(multiply_count, int(0), line),
    ]);
    let multiply_body = vec![
        assign(carry, f(0.0), line),
        assign(index_slot, int(0), line),
        loop_(
            lt(var(index_slot), var(used_limbs)),
            vec![
                assign(
                    scratch,
                    add(mul(get(limbs, var(index_slot)), var(factor)), var(carry)),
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
        ),
        branch(
            eq(var(carry), f(0.0)),
            Vec::new(),
            vec![
                put(limbs, var(used_limbs), var(carry), line),
                assign(used_limbs, add(var(used_limbs), int(1)), line),
            ],
            line,
        ),
        assign(multiply_count, add(var(multiply_count), int(1)), line),
    ];
    exact_decimal.push(loop_(
        lt(var(multiply_count), var(scale)),
        multiply_body,
        line,
    ));
    exact_decimal.extend([
        assign(group_count, int(0), line),
        loop_(
            lt(int(0), var(used_limbs)),
            {
                let mut divide_group = vec![
                    assign(carry, f(0.0), line),
                    assign(index_slot, sub(var(used_limbs), int(1)), line),
                ];
                divide_group.push(loop_(
                    not(lt(var(index_slot), int(0))),
                    vec![
                        assign(
                            scratch,
                            add(mul(var(carry), f(LIMB_BASE)), get(limbs, var(index_slot))),
                            line,
                        ),
                        assign(quotient, floor(div(var(scratch), f(DECIMAL_BASE))), line),
                        assign(
                            carry,
                            sub(var(scratch), mul(var(quotient), f(DECIMAL_BASE))),
                            line,
                        ),
                        put(limbs, var(index_slot), var(quotient), line),
                        assign(index_slot, sub(var(index_slot), int(1)), line),
                    ],
                    line,
                ));
                divide_group.extend([
                    push(groups, var(carry), line),
                    assign(group_count, add(var(group_count), int(1)), line),
                    assert_stmt(not(lt(int(MAX_GROUPS as i64), var(group_count))), line),
                    assign(trim_active, E::Bool(true), line),
                ]);
                divide_group.push(loop_(
                    and(var(trim_active), lt(int(0), var(used_limbs))),
                    vec![
                        assign(index_slot, sub(var(used_limbs), int(1)), line),
                        assign(top_value, get(limbs, var(index_slot)), line),
                        branch(
                            eq(var(top_value), f(0.0)),
                            vec![assign(used_limbs, sub(var(used_limbs), int(1)), line)],
                            vec![assign(trim_active, E::Bool(false), line)],
                            line,
                        ),
                    ],
                    line,
                ));
                divide_group
            },
            line,
        ),
        assign(group_index, sub(var(group_count), int(1)), line),
        assign(group_value, get(groups, var(group_index)), line),
        assign(high_width, int(1), line),
        loop_(
            not(lt(var(group_value), f(10.0))),
            vec![
                assign(group_value, floor(div(var(group_value), f(10.0))), line),
                assign(high_width, add(var(high_width), int(1)), line),
            ],
            line,
        ),
    ]);
    exact_decimal.push(loop_(
        not(lt(var(group_index), int(0))),
        {
            let mut flatten = vec![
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
                assign(group_digits, call(B::ArrayNew.call_index(), vec![]), line),
                assign(group_digit_count, int(0), line),
            ];
            flatten.push(loop_(
                lt(var(group_digit_count), var(group_width)),
                vec![
                    assign(digit, mod_(var(group_value), f(10.0)), line),
                    assign(group_value, floor(div(var(group_value), f(10.0))), line),
                    push(group_digits, var(digit), line),
                    assign(group_digit_count, add(var(group_digit_count), int(1)), line),
                ],
                line,
            ));
            flatten.extend([
                assign(cursor, sub(var(group_width), int(1)), line),
                loop_(
                    not(lt(var(cursor), int(0))),
                    vec![
                        push(decimal_digits, get(group_digits, var(cursor)), line),
                        assign(cursor, sub(var(cursor), int(1)), line),
                    ],
                    line,
                ),
                assign(group_index, sub(var(group_index), int(1)), line),
            ]);
            flatten
        },
        line,
    ));
    exact_decimal.extend([
        assign(
            decimal_digit_count,
            call(
                B::Len.call_index(),
                vec![E::Borrow(Box::new(var(decimal_digits)))],
            ),
            line,
        ),
        assign(
            decimal_point,
            sub(var(decimal_digit_count), var(decimal_scale)),
            line,
        ),
        assign(decimal_exponent, sub(var(decimal_point), int(1)), line),
        assign(significant_count, add(var(fraction_count), int(1)), line),
        assign(
            significant_digits,
            call(B::ArrayNew.call_index(), vec![]),
            line,
        ),
        assign(cursor, int(0), line),
    ]);
    exact_decimal.push(loop_(
        lt(var(cursor), var(significant_count)),
        vec![
            branch(
                lt(var(cursor), var(decimal_digit_count)),
                vec![assign(digit, get(decimal_digits, var(cursor)), line)],
                vec![assign(digit, f(0.0), line)],
                line,
            ),
            push(significant_digits, var(digit), line),
            assign(cursor, add(var(cursor), int(1)), line),
        ],
        line,
    ));
    exact_decimal.extend([
        assign(round_up, E::Bool(false), line),
        branch(
            lt(var(significant_count), var(decimal_digit_count)),
            vec![assign(
                round_up,
                not(lt(get(decimal_digits, var(significant_count)), f(5.0))),
                line,
            )],
            Vec::new(),
            line,
        ),
        assign(cursor, sub(var(significant_count), int(1)), line),
        assign(round_carry, var(round_up), line),
    ]);
    exact_decimal.push(loop_(
        and(var(round_carry), not(lt(var(cursor), int(0)))),
        vec![
            assign(digit, get(significant_digits, var(cursor)), line),
            branch(
                eq(var(digit), f(9.0)),
                vec![
                    put(significant_digits, var(cursor), f(0.0), line),
                    assign(cursor, sub(var(cursor), int(1)), line),
                ],
                vec![
                    put(
                        significant_digits,
                        var(cursor),
                        add(var(digit), f(1.0)),
                        line,
                    ),
                    assign(round_carry, E::Bool(false), line),
                ],
                line,
            ),
        ],
        line,
    ));
    exact_decimal.push(branch(
        var(round_carry),
        {
            let mut overflow = vec![
                assign(decimal_exponent, add(var(decimal_exponent), int(1)), line),
                put(significant_digits, int(0), f(1.0), line),
                assign(cursor, int(1), line),
            ];
            overflow.push(loop_(
                lt(var(cursor), var(significant_count)),
                vec![
                    put(significant_digits, var(cursor), f(0.0), line),
                    assign(cursor, add(var(cursor), int(1)), line),
                ],
                line,
            ));
            overflow
        },
        Vec::new(),
        line,
    ));
    let mut exact_output = vec![branch(
        var(negative),
        push_ascii(units, unit, 45, line),
        Vec::new(),
        line,
    )];
    exact_output.extend([
        assign(digit, get(significant_digits, int(0)), line),
        assign(
            unit,
            call(decode, vec![num(add(var(digit), f(48.0)))]),
            line,
        ),
        push(units, var(unit), line),
        branch(
            lt(int(0), var(fraction_count)),
            {
                let mut fraction = push_ascii(units, unit, 46, line);
                fraction.extend([
                    assign(cursor, int(1), line),
                    loop_(
                        lt(var(cursor), var(significant_count)),
                        vec![
                            assign(digit, get(significant_digits, var(cursor)), line),
                            assign(
                                unit,
                                call(decode, vec![num(add(var(digit), f(48.0)))]),
                                line,
                            ),
                            push(units, var(unit), line),
                            assign(cursor, add(var(cursor), int(1)), line),
                        ],
                        line,
                    ),
                ]);
                fraction
            },
            Vec::new(),
            line,
        ),
        assign(output_exponent, num(var(decimal_exponent)), line),
    ]);
    exact_output.extend(append_exponent(
        output_exponent,
        units,
        unit,
        exp_value,
        exp_digit,
        exp_cursor,
        exponent_digits,
        decode,
        line,
    ));
    exact_decimal.extend(exact_output);

    let mut free_format = vec![
        assign(free_digits, call(B::ArrayNew.call_index(), vec![]), line),
        assign(
            free_text,
            call(B::ToString.call_index(), vec![var(magnitude)]),
            line,
        ),
        assign(
            free_text_length,
            call(
                B::Len.call_index(),
                vec![E::Borrow(Box::new(var(free_text)))],
            ),
            line,
        ),
        assign(scan_index, int(0), line),
        assign(decimal_point, int(0), line),
        assign(free_digit_count, int(0), line),
        assign(in_exponent, E::Bool(false), line),
        assign(saw_point, E::Bool(false), line),
        assign(exponent_negative, E::Bool(false), line),
        assign(parsed_exponent, int(0), line),
    ];
    free_format.push(loop_(
        lt(var(scan_index), var(free_text_length)),
        {
            let mut scan = vec![
                assign(character, get(free_text, var(scan_index)), line),
                assign(character_digit, digit_from_char(var(character)), line),
            ];
            scan.push(branch(
                or(
                    eq(var(character), E::String("e".into())),
                    eq(var(character), E::String("E".into())),
                ),
                vec![assign(in_exponent, E::Bool(true), line)],
                vec![branch(
                    eq(var(character), E::String(".".into())),
                    vec![branch(
                        not(var(in_exponent)),
                        vec![
                            assign(decimal_point, var(free_digit_count), line),
                            assign(saw_point, E::Bool(true), line),
                        ],
                        Vec::new(),
                        line,
                    )],
                    vec![branch(
                        eq(var(character), E::String("-".into())),
                        vec![branch(
                            var(in_exponent),
                            vec![assign(exponent_negative, E::Bool(true), line)],
                            Vec::new(),
                            line,
                        )],
                        vec![branch(
                            eq(var(character), E::String("+".into())),
                            Vec::new(),
                            vec![branch(
                                var(in_exponent),
                                vec![assign(
                                    parsed_exponent,
                                    add(mul(var(parsed_exponent), int(10)), var(character_digit)),
                                    line,
                                )],
                                {
                                    let mut mantissa_digit = vec![
                                        push(free_digits, num(var(character_digit)), line),
                                        assign(
                                            free_digit_count,
                                            add(var(free_digit_count), int(1)),
                                            line,
                                        ),
                                    ];
                                    mantissa_digit.push(branch(
                                        not(var(saw_point)),
                                        vec![assign(
                                            decimal_point,
                                            add(var(decimal_point), int(1)),
                                            line,
                                        )],
                                        Vec::new(),
                                        line,
                                    ));
                                    mantissa_digit
                                },
                                line,
                            )],
                            line,
                        )],
                        line,
                    )],
                    line,
                )],
                line,
            ));
            scan.push(assign(scan_index, add(var(scan_index), int(1)), line));
            scan
        },
        line,
    ));
    free_format.extend([
        assign(
            decimal_exponent,
            choose(
                var(exponent_negative),
                E::Neg(Box::new(var(parsed_exponent))),
                var(parsed_exponent),
            ),
            line,
        ),
        assign(
            free_digit_count,
            call(
                B::Len.call_index(),
                vec![E::Borrow(Box::new(var(free_digits)))],
            ),
            line,
        ),
        assign(first_nonzero, int(0), line),
    ]);
    free_format.push(loop_(
        and(
            lt(var(first_nonzero), var(free_digit_count)),
            eq(get(free_digits, var(first_nonzero)), f(0.0)),
        ),
        vec![assign(first_nonzero, add(var(first_nonzero), int(1)), line)],
        line,
    ));
    free_format.extend([
        assign(
            decimal_exponent,
            sub(
                add(var(decimal_exponent), var(decimal_point)),
                add(var(first_nonzero), int(1)),
            ),
            line,
        ),
        assign(last_nonzero, sub(var(free_digit_count), int(1)), line),
        assign(trim_active, E::Bool(true), line),
    ]);
    free_format.push(loop_(
        and(
            var(trim_active),
            not(lt(var(last_nonzero), var(first_nonzero))),
        ),
        vec![
            assign(digit, get(free_digits, var(last_nonzero)), line),
            branch(
                eq(var(digit), f(0.0)),
                vec![assign(last_nonzero, sub(var(last_nonzero), int(1)), line)],
                vec![assign(trim_active, E::Bool(false), line)],
                line,
            ),
        ],
        line,
    ));
    free_format.extend([
        branch(
            var(negative),
            push_ascii(units, unit, 45, line),
            Vec::new(),
            line,
        ),
        assign(digit, get(free_digits, var(first_nonzero)), line),
        assign(
            unit,
            call(decode, vec![num(add(var(digit), f(48.0)))]),
            line,
        ),
        push(units, var(unit), line),
        branch(
            lt(var(first_nonzero), var(last_nonzero)),
            {
                let mut fraction = push_ascii(units, unit, 46, line);
                fraction.extend([
                    assign(cursor, add(var(first_nonzero), int(1)), line),
                    loop_(
                        not(lt(var(last_nonzero), var(cursor))),
                        vec![
                            assign(digit, get(free_digits, var(cursor)), line),
                            assign(
                                unit,
                                call(decode, vec![num(add(var(digit), f(48.0)))]),
                                line,
                            ),
                            push(units, var(unit), line),
                            assign(cursor, add(var(cursor), int(1)), line),
                        ],
                        line,
                    ),
                ]);
                fraction
            },
            Vec::new(),
            line,
        ),
        assign(output_exponent, num(var(decimal_exponent)), line),
    ]);
    free_format.extend(append_exponent(
        output_exponent,
        units,
        unit,
        exp_value,
        exp_digit,
        exp_cursor,
        exponent_digits,
        decode,
        line,
    ));

    let mut zero_format = push_ascii(units, unit, 48, line);
    zero_format.push(branch(
        and(var(has_fraction_arg), lt(f(0.0), var(fraction_digits))),
        {
            let mut fraction = push_ascii(units, unit, 46, line);
            fraction.extend([
                assign(cursor, int(0), line),
                loop_(
                    lt(var(cursor), var(fraction_count)),
                    {
                        let mut digit = push_ascii(units, unit, 48, line);
                        digit.push(assign(cursor, add(var(cursor), int(1)), line));
                        digit
                    },
                    line,
                ),
            ]);
            fraction
        },
        Vec::new(),
        line,
    ));
    zero_format.push(assign(decimal_exponent, int(0), line));
    zero_format.push(assign(output_exponent, f(0.0), line));
    zero_format.extend(append_exponent(
        output_exponent,
        units,
        unit,
        exp_value,
        exp_digit,
        exp_cursor,
        exponent_digits,
        decode,
        line,
    ));
    let mut infinity = push_ascii(units, unit, 73, line);
    infinity.extend(push_ascii(units, unit, 110, line));
    infinity.extend(push_ascii(units, unit, 102, line));
    infinity.extend(push_ascii(units, unit, 105, line));
    infinity.extend(push_ascii(units, unit, 110, line));
    infinity.extend(push_ascii(units, unit, 105, line));
    infinity.extend(push_ascii(units, unit, 116, line));
    infinity.extend(push_ascii(units, unit, 121, line));
    let mut negative_infinity = push_ascii(units, unit, 45, line);
    negative_infinity.extend(infinity.clone());
    let special_format = vec![branch(
        var(nan),
        {
            let mut body = push_ascii(units, unit, 78, line);
            body.extend(push_ascii(units, unit, 97, line));
            body.extend(push_ascii(units, unit, 78, line));
            body
        },
        vec![branch(
            var(infinite),
            vec![branch(var(negative), negative_infinity, infinity, line)],
            vec![branch(
                var(zero),
                zero_format,
                vec![branch(
                    var(has_fraction_arg),
                    exact_decimal,
                    free_format,
                    line,
                )],
                line,
            )],
            line,
        )],
        line,
    )];
    let mut success = vec![
        assign(fraction_count, int(0), line),
        branch(
            and(var(has_fraction_arg), var(finite)),
            vec![assign(
                fraction_count,
                call(decode, vec![var(fraction_digits)]),
                line,
            )],
            Vec::new(),
            line,
        ),
        assign(units, call(B::ArrayNew.call_index(), vec![]), line),
    ];
    success.extend(special_format);
    success.extend([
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
            choose(
                eq(var(fraction_arg), var(fraction_arg)),
                var(fraction_arg),
                f(0.0),
            ),
            line,
        ),
        assign(negative, lt(var(number), f(0.0)), line),
        assign(
            magnitude,
            choose(var(negative), E::Neg(Box::new(var(number))), var(number)),
            line,
        ),
        assign(nan, not(eq(var(number), var(number))), line),
        assign(infinite, eq(var(magnitude), f(f64::INFINITY)), line),
        assign(finite, and(not(var(nan)), not(var(infinite))), line),
        assign(zero, eq(var(magnitude), f(0.0)), line),
        branch(
            and(
                and(var(has_fraction_arg), var(finite)),
                or(
                    lt(var(fraction_digits), f(0.0)),
                    lt(f(MAX_FRACTION_DIGITS), var(fraction_digits)),
                ),
            ),
            range_error,
            success,
            line,
        ),
    ]);
    super::object::declare(
        ir,
        stmts,
        NAME,
        index,
        vec![c, input, fraction_arg, has_fraction_arg],
        vec![carrier_schema.clone(), T::Number, T::Number, T::Bool],
        value::logical_result_schema(),
        body,
        var(out),
        line,
    );
    Ok(())
}
