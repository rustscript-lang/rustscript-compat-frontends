//! Pure rounding kernel shared by hex literals and GC data strings.

/// Round the full hex significand once onto binary64, nearest-even.
/// A 64-bit window and a sticky flag retain all bits needed for rounding;
/// the exponent is applied as a bit place, not as a floating multiply.
pub(super) fn hex_digits_to_f64(digits: &[u8], bin_exp: i64) -> Option<f64> {
    let mut saw_digit = false;
    let mut seen_dot = false;
    let mut integer_len = 0usize;
    let mut first_nz: Option<(usize, u8)> = None;
    for (index, byte) in digits.iter().copied().enumerate() {
        if byte == b'.' {
            if seen_dot {
                return None;
            }
            seen_dot = true;
            continue;
        }
        let digit = hex_value(byte)?;
        saw_digit = true;
        if !seen_dot {
            integer_len += 1;
        }
        if digit != 0 && first_nz.is_none() {
            first_nz = Some((index, digit));
        }
    }
    if !saw_digit {
        return None;
    }
    let Some((index, digit)) = first_nz else {
        return Some(0.0);
    };
    let place = match hex_place(index, integer_len) {
        Place::Over => return Some(f64::INFINITY),
        Place::Under => return Some(0.0),
        Place::Exact(place) => place,
    };
    let bitlen = 32 - u32::from(digit).leading_zeros();
    let msb_exp = match msb_exponent(bin_exp, place, bitlen) {
        Place::Over => return Some(f64::INFINITY),
        Place::Under => return Some(0.0),
        Place::Exact(exp) => exp,
    };
    if msb_exp > 1023 {
        return Some(f64::INFINITY);
    }
    if msb_exp < -1075 {
        return Some(0.0);
    }
    let (mag, sticky) = hex_window(digits, index, digit, bitlen);
    Some(round_hex_window(mag, msb_exp, sticky))
}

enum Place {
    Exact(i64),
    Over,
    Under,
}

fn hex_place(index: usize, integer_len: usize) -> Place {
    if index < integer_len {
        match i64::try_from(integer_len - 1 - index) {
            Ok(place) => Place::Exact(place),
            Err(_) => Place::Over,
        }
    } else {
        let fraction_index = index - integer_len - 1;
        match i64::try_from(fraction_index) {
            Ok(place) => Place::Exact(-1 - place),
            Err(_) => Place::Under,
        }
    }
}

fn msb_exponent(bin_exp: i64, place: i64, bitlen: u32) -> Place {
    let shift = match place.checked_mul(4) {
        Some(shift) => shift,
        None => return if place < 0 { Place::Under } else { Place::Over },
    };
    let placed = match bin_exp.checked_add(shift) {
        Some(placed) => placed,
        None => {
            return if place < 0 && bin_exp < 0 {
                Place::Under
            } else {
                Place::Over
            };
        }
    };
    match placed.checked_add(i64::from(bitlen - 1)) {
        Some(exp) => Place::Exact(exp),
        None => {
            if placed < 0 {
                Place::Under
            } else {
                Place::Over
            }
        }
    }
}

fn hex_window(digits: &[u8], start: usize, first: u8, bitlen: u32) -> (u64, bool) {
    let mut mag = u64::from(first) << (64 - bitlen);
    let mut filled = bitlen;
    let mut sticky = false;
    for byte in &digits[start + 1..] {
        if *byte == b'.' {
            continue;
        }
        let Some(digit) = hex_value(*byte) else {
            break;
        };
        if filled >= 64 {
            if digit != 0 {
                sticky = true;
            }
            continue;
        }
        if filled + 4 <= 64 {
            mag |= u64::from(digit) << (64 - filled - 4);
            filled += 4;
            continue;
        }
        let room = 64 - filled;
        mag |= u64::from(digit) >> (4 - room);
        let dropped = digit & ((1u8 << (4 - room)) - 1);
        if dropped != 0 {
            sticky = true;
        }
        filled = 64;
    }
    (mag, sticky)
}

fn round_hex_window(mag: u64, msb_exp: i64, sticky: bool) -> f64 {
    if msb_exp >= -1022 {
        let mut significand = round_right(mag, 11, sticky);
        let mut exp = msb_exp;
        if significand == 1u64 << 53 {
            significand = 1u64 << 52;
            exp += 1;
        }
        if exp > 1023 {
            return f64::INFINITY;
        }
        let exp_field = u64::try_from(exp + 1023).expect("binary64 exponent");
        let fraction = significand & ((1u64 << 52) - 1);
        return f64::from_bits((exp_field << 52) | fraction);
    }
    let shift = u32::try_from(-msb_exp - 1011).expect("subnormal shift");
    let significand = round_right(mag, shift, sticky);
    if significand >= 1u64 << 52 {
        f64::from_bits(1u64 << 52)
    } else {
        f64::from_bits(significand)
    }
}

fn round_right(mag: u64, shift: u32, sticky: bool) -> u64 {
    if shift == 0 {
        return mag;
    }
    if shift > 64 {
        return 0;
    }
    if shift == 64 {
        let guard = mag >> 63;
        let rest = mag & ((1u64 << 63) - 1);
        let round_up = guard == 1 && (rest != 0 || sticky);
        return u64::from(round_up);
    }
    let kept = mag >> shift;
    let guard = (mag >> (shift - 1)) & 1;
    let rest_mask = (1u64 << (shift - 1)) - 1;
    let rest = mag & rest_mask;
    let round_up = guard == 1 && (rest != 0 || sticky || (kept & 1) == 1);
    if round_up { kept + 1 } else { kept }
}

pub(super) fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
