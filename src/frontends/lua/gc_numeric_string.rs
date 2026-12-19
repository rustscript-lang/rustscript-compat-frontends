//! Conversion for the existing private GC `data` operand. This is not the
//! source-number grammar: it consumes decoded UTF-8 and never invokes the lexer.

#[path = "hex_binary64.rs"]
mod hex_binary64;

use std::io::Write;

const EXPONENT_LIMIT: i32 = 1 << 20;

pub(crate) fn parse_gc_numeric_string(text: &str) -> Option<i32> {
    let trimmed = text.trim_matches(|ch| matches!(ch, '\u{9}'..='\u{d}' | ' '));
    let (negative, body) = strip_sign(trimmed);
    let bytes = body.as_bytes();
    let magnitude = match bytes {
        [b'0', b'x' | b'X', ..] => {
            let (digits, exp) = split_exponent(&body[2..], 'p', 'P')?;
            let _ = scan_mantissa(digits, |byte| hex_binary64::hex_value(byte).is_some())?;
            hex_binary64::hex_digits_to_f64(digits.as_bytes(), i64::from(exp))?
        }
        [b'0', b'b' | b'B', ..] => binary_magnitude(&bytes[2..])?,
        _ if body.eq_ignore_ascii_case("nan") => f64::NAN,
        _ if body.eq_ignore_ascii_case("inf") || body.eq_ignore_ascii_case("infinity") => {
            f64::INFINITY
        }
        _ => {
            let (digits, exp) = split_exponent(body, 'e', 'E')?;
            let mantissa = scan_mantissa(digits, |byte| byte.is_ascii_digit())?;
            decimal_magnitude(digits, mantissa, exp)?
        }
    };
    let number = if negative { -magnitude } else { magnitude };
    Some(gc_float_to_i32(number))
}

/// Match the pinned LuaJIT x86-64 conversion without relying on a target
/// instruction: truncate toward zero, then use `i32::MIN` when the truncated
/// value is out of range or nonfinite.
pub(super) fn gc_float_to_i32(number: f64) -> i32 {
    let number = number.trunc();
    if (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&number) {
        number as i32
    } else {
        i32::MIN
    }
}

fn strip_sign(text: &str) -> (bool, &str) {
    match text.as_bytes() {
        [b'+', ..] => (false, &text[1..]),
        [b'-', ..] => (true, &text[1..]),
        _ => (false, text),
    }
}

fn split_exponent(text: &str, lower: char, upper: char) -> Option<(&str, i32)> {
    let Some((digits, exp)) = text.split_once([lower, upper]) else {
        return Some((text, 0));
    };
    let (negative, exp) = strip_sign(exp);
    if exp.is_empty() {
        return None;
    }
    let mut magnitude = 0;
    for byte in exp.bytes() {
        if !byte.is_ascii_digit() {
            return None;
        }
        magnitude = magnitude * 10 + i32::from(byte - b'0');
        if magnitude >= EXPONENT_LIMIT {
            return None;
        }
    }
    Some((digits, if negative { -magnitude } else { magnitude }))
}

struct Mantissa {
    integer_digits: usize,
    first_nonzero: Option<usize>,
}

fn scan_mantissa(text: &str, is_digit: impl Fn(u8) -> bool) -> Option<Mantissa> {
    let mut digits = 0;
    let mut point = None;
    let mut first_nonzero = None;
    for byte in text.bytes() {
        if byte == b'.' && point.is_none() {
            point = Some(digits);
            continue;
        }
        if !is_digit(byte) {
            return None;
        }
        if byte != b'0' {
            if point.is_some_and(|point| digits - point + 1 >= EXPONENT_LIMIT as usize) {
                return None;
            }
            first_nonzero.get_or_insert(digits);
        }
        digits += 1;
    }
    (digits != 0).then_some(Mantissa {
        integer_digits: point.unwrap_or(digits),
        first_nonzero,
    })
}

fn decimal_magnitude(digits: &str, mantissa: Mantissa, exp: i32) -> Option<f64> {
    let Some(first) = mantissa.first_nonzero else {
        return Some(0.0);
    };
    // Normalize before calling Rust's decimal parser: its exponent scan can
    // saturate before a large explicit exponent cancels the point position.
    let exp = (mantissa.integer_digits as i64 - first as i64 - 1).saturating_add(i64::from(exp));
    if exp > 308 {
        return Some(f64::INFINITY);
    }
    if exp < -324 {
        return Some(0.0);
    }

    // Binary64 rounding boundaries have at most a 54-bit numerator and a
    // power-of-two denominator no larger than 2^1075 (or are integers of
    // at most 309 decimal digits). Their exact decimal expansions need fewer
    // than 800 significant digits. Beyond that prefix only the presence of
    // a nonzero digit matters, to distinguish a midpoint from above it.
    const WINDOW: usize = 800;
    let mut buffer = [0; WINDOW + 10];
    let mut out = buffer.as_mut_slice();
    let mut significant = digits.bytes().filter(|&byte| byte != b'.').skip(first);
    let leading = significant.next()?;
    out.write_all(&[leading, b'.']).ok()?;
    for byte in significant.by_ref().take(WINDOW - 1) {
        out.write_all(&[byte]).ok()?;
    }
    if significant.any(|byte| byte != b'0') {
        out.write_all(b"1").ok()?;
    }
    write!(out, "e{exp}").ok()?;
    let unused = out.len();
    std::str::from_utf8(&buffer[..buffer.len() - unused])
        .ok()?
        .parse()
        .ok()
}

fn binary_magnitude(digits: &[u8]) -> Option<f64> {
    if digits.is_empty() {
        return None;
    }
    let mut magnitude = 0u64;
    for byte in digits {
        let bit = match byte {
            b'0' => 0,
            b'1' => 1,
            _ => return None,
        };
        magnitude = magnitude.checked_mul(2)? | bit;
    }
    Some(magnitude as f64)
}

/// Locked LuaJIT accepts at most six exponent digits. A seventh digit is
/// malformed in a literal and non-numeric at runtime; it is not an overflow.
const LUA_EXPONENT_DIGITS: usize = 6;

/// Source-number grammar. The caller has already separated the token, so this
/// does not trim. Overflow and underflow inside the digit limit become inf/0.
pub(crate) fn parse_literal_number(token: &str) -> Option<f64> {
    parse_lua_f64(token)
}

/// Runtime coercion. ASCII whitespace is stripped here; the literal parser is
/// not reused for that step. Binary and hex prefixes are accepted because the
/// locked oracle accepts them on `+`, not because the literal lexer does.
pub(crate) fn parse_runtime_number(text: &str) -> Option<f64> {
    let trimmed = text.trim_matches(|ch| matches!(ch, '\u{9}'..='\u{d}' | ' '));
    if trimmed.is_empty() {
        return None;
    }
    parse_lua_f64(trimmed)
}

fn parse_lua_f64(text: &str) -> Option<f64> {
    let (negative, body) = strip_sign(text);
    if body.is_empty() {
        return None;
    }
    let bytes = body.as_bytes();
    let magnitude = match bytes {
        [b'0', b'x' | b'X', rest @ ..] => parse_hex_magnitude(std::str::from_utf8(rest).ok()?)?,
        [b'0', b'b' | b'B', rest @ ..] => binary_magnitude(rest)?,
        _ => parse_decimal_magnitude(body)?,
    };
    Some(if negative { -magnitude } else { magnitude })
}

fn parse_hex_magnitude(body: &str) -> Option<f64> {
    let (digits, exp) = split_lua_exponent(body, 'p', 'P')?;
    if digits.is_empty() || digits == "." {
        return None;
    }
    hex_binary64::hex_digits_to_f64(digits.as_bytes(), i64::from(exp))
}

fn parse_decimal_magnitude(body: &str) -> Option<f64> {
    let (digits, exp) = split_lua_exponent(body, 'e', 'E')?;
    let mantissa = scan_mantissa(digits, |byte| byte.is_ascii_digit())?;
    decimal_magnitude(digits, mantissa, exp)
}

fn split_lua_exponent(text: &str, lower: char, upper: char) -> Option<(&str, i32)> {
    let Some((digits, exp)) = text.split_once([lower, upper]) else {
        return Some((text, 0));
    };
    let (negative, exp) = strip_sign(exp);
    if exp.is_empty() || !exp.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if exp.len() > LUA_EXPONENT_DIGITS {
        return None;
    }
    let magnitude = exp.parse::<i32>().ok()?;
    Some((digits, if negative { -magnitude } else { magnitude }))
}
