//! Production Lua standard-library host implementations on the single `LuaHeap`.
//!
//! Every function is exposed to guest code as a real Lua closure on `LuaHeap`
//! (registered on demand in `execute.rs`), so aliasing, shadowing, `type(...)`,
//! and `pcall`/`xpcall` error completions work uniformly.

use vm::{Vm, VmError};

use super::super::heap::TableRef;
use super::gc_numeric_string::parse_runtime_number;
use super::table_runtime;
use super::value_carrier::{self, Payload};

pub(crate) const OP_RAWGET: i64 = 1;
pub(crate) const OP_TEST_NEW_USERDATA: i64 = 9001;
pub(crate) const OP_TEST_RECORD_CLOSE: i64 = 9002;

#[derive(Default)]
pub(crate) struct TestUserdataHostAdapter {
    pub(crate) close_markers: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    pub(crate) created_userdata: Vec<(super::super::heap::UserdataRef, i64)>,
    #[cfg(test)]
    pub(crate) pinned_frames: Vec<(
        super::super::heap::RootFrameId,
        super::super::heap::UserdataRef,
    )>,
    #[cfg(test)]
    pub(crate) on_marker: Option<fn(&mut Vm, &str) -> Result<bool, VmError>>,
}
pub(crate) const OP_RAWSET: i64 = 2;
pub(crate) const OP_RAWEQUAL: i64 = 3;
pub(crate) const OP_RAWLEN: i64 = 4;
pub(crate) const OP_TONUMBER: i64 = 5;
pub(crate) const OP_TOSTRING_RAW: i64 = 6;
pub(crate) const OP_NEXT: i64 = 7;
pub(crate) const OP_IPAIRS_AUX: i64 = 8;

pub(crate) const OP_TABLE_CONCAT: i64 = 10;
pub(crate) const OP_TABLE_PACK: i64 = 11;
pub(crate) const OP_TABLE_UNPACK: i64 = 12;
pub(crate) const OP_TABLE_INSERT: i64 = 13;
pub(crate) const OP_TABLE_REMOVE: i64 = 14;
pub(crate) const OP_TABLE_MAXN: i64 = 15;
pub(crate) const OP_TABLE_MOVE: i64 = 16;

pub(crate) const OP_STRING_LEN: i64 = 20;
pub(crate) const OP_STRING_BYTE: i64 = 21;
pub(crate) const OP_STRING_CHAR: i64 = 22;
pub(crate) const OP_STRING_SUB: i64 = 23;
pub(crate) const OP_STRING_REP: i64 = 24;
pub(crate) const OP_STRING_REVERSE: i64 = 25;
pub(crate) const OP_STRING_LOWER: i64 = 26;
pub(crate) const OP_STRING_UPPER: i64 = 27;

pub(crate) const OP_MATH_ABS: i64 = 30;
pub(crate) const OP_MATH_FLOOR: i64 = 31;
pub(crate) const OP_MATH_CEIL: i64 = 32;
pub(crate) const OP_MATH_SQRT: i64 = 33;
pub(crate) const OP_MATH_SIN: i64 = 34;
pub(crate) const OP_MATH_COS: i64 = 35;
pub(crate) const OP_MATH_TAN: i64 = 36;
pub(crate) const OP_MATH_ASIN: i64 = 37;
pub(crate) const OP_MATH_ACOS: i64 = 38;
pub(crate) const OP_MATH_ATAN: i64 = 39;
pub(crate) const OP_MATH_ATAN2: i64 = 40;
pub(crate) const OP_MATH_EXP: i64 = 41;
pub(crate) const OP_MATH_LOG: i64 = 42;
pub(crate) const OP_MATH_LOG10: i64 = 43;
pub(crate) const OP_MATH_POW: i64 = 44;
pub(crate) const OP_MATH_FMOD: i64 = 45;
pub(crate) const OP_MATH_MODF: i64 = 46;
pub(crate) const OP_MATH_FREXP: i64 = 47;
pub(crate) const OP_MATH_LDEXP: i64 = 48;
pub(crate) const OP_MATH_DEG: i64 = 49;
pub(crate) const OP_MATH_RAD: i64 = 50;
pub(crate) const OP_MATH_MIN: i64 = 51;
pub(crate) const OP_MATH_MAX: i64 = 52;
pub(crate) const OP_MATH_SINH: i64 = 53;
pub(crate) const OP_MATH_COSH: i64 = 54;
pub(crate) const OP_MATH_TANH: i64 = 55;

pub(crate) const OP_REQUIRE_PREPARE: i64 = 60;
pub(crate) const OP_REQUIRE_COMMIT: i64 = 61;

/// Private key inside the internal `failures` table holding bounded scan
/// exclusion metadata. Normal candidate paths reject NUL bytes and cannot
/// collide with this key.
pub(crate) const SCAN_EXCLUSIONS_KEY: &[u8] = b"\0scan_exclusions";

pub(crate) enum StdlibResult {
    /// Returned values whose table/closure payloads are NOT yet retained for the completion.
    Ok(Vec<Payload>),
    /// One newly allocated payload that ALREADY carries one lease hold for the completion.
    OkHeld(Payload),
    /// One newly constructed `table.pack` transaction that owns its table, typed token,
    /// hold, and optional fresh anchor until completion handoff commits or rolls back.
    OkPacked(table_runtime::PackTableTransaction),
    /// Guest-catchable Lua error message.
    Err(String),
}

pub(crate) fn dispatch(vm: &mut Vm, op: i64, args: &[Payload]) -> Result<StdlibResult, VmError> {
    match op {
        OP_RAWGET => op_rawget(vm, args),
        OP_TEST_NEW_USERDATA => op_test_new_userdata(vm, args),
        OP_TEST_RECORD_CLOSE => op_test_record_close(vm, args),
        OP_RAWSET => op_rawset(vm, args),
        OP_RAWEQUAL => Ok(op_rawequal(args)),
        OP_RAWLEN => op_rawlen(vm, args),
        OP_TONUMBER => Ok(op_tonumber(args)),
        OP_TOSTRING_RAW => Ok(op_tostring_raw(args)),
        OP_NEXT => op_next(vm, args),
        OP_IPAIRS_AUX => op_ipairs_aux(vm, args),
        OP_TABLE_CONCAT => op_table_concat(vm, args),
        OP_TABLE_PACK => op_table_pack(vm, args),
        OP_TABLE_UNPACK => op_table_unpack(vm, args),
        OP_TABLE_INSERT => op_table_insert(vm, args),
        OP_TABLE_REMOVE => op_table_remove(vm, args),
        OP_TABLE_MAXN => op_table_maxn(vm, args),
        OP_TABLE_MOVE => op_table_move(vm, args),
        OP_STRING_LEN => Ok(op_string_len(args)),
        OP_STRING_BYTE => Ok(op_string_byte(args)),
        OP_STRING_CHAR => Ok(op_string_char(args)),
        OP_STRING_SUB => Ok(op_string_sub(args)),
        OP_STRING_REP => Ok(op_string_rep(args)),
        OP_STRING_REVERSE => Ok(op_string_reverse(args)),
        OP_STRING_LOWER => Ok(op_string_lower(args)),
        OP_STRING_UPPER => Ok(op_string_upper(args)),
        OP_MATH_ABS..=OP_MATH_TANH => Ok(op_math(op, args)),
        OP_REQUIRE_PREPARE => op_require_prepare(vm, args),
        OP_REQUIRE_COMMIT => op_require_commit(vm, args),
        _ => Err(super::fault(format!("unknown lua stdlib op {op}"))),
    }
}

fn arg<'a>(args: &'a [Payload], index: usize) -> &'a Payload {
    args.get(index).unwrap_or(&Payload::Nil)
}

fn bad_arg(index: usize, func: &str, msg: &str) -> StdlibResult {
    StdlibResult::Err(format!("bad argument #{index} to '{func}' ({msg})"))
}

fn expected_type(index: usize, func: &str, expected: &str, got: &Payload) -> StdlibResult {
    bad_arg(
        index,
        func,
        &format!(
            "{expected} expected, got {}",
            value_carrier::type_label(got)
        ),
    )
}

fn check_table(args: &[Payload], index: usize, func: &str) -> Result<TableRef, StdlibResult> {
    match arg(args, index) {
        Payload::Table { table, .. } => Ok(*table),
        other => Err(expected_type(index + 1, func, "table", other)),
    }
}

fn coerce_number(payload: &Payload) -> Option<f64> {
    match payload {
        Payload::Number(bits) => Some(f64::from_bits(*bits)),
        Payload::Bytes(bytes) => {
            let text = std::str::from_utf8(bytes).ok()?;
            parse_runtime_number(text)
        }
        _ => None,
    }
}

fn check_number(args: &[Payload], index: usize, func: &str) -> Result<f64, StdlibResult> {
    let value = arg(args, index);
    coerce_number(value).ok_or_else(|| expected_type(index + 1, func, "number", value))
}

/// Largest exactly representable integer in an `f64`. Index and count arguments
/// beyond it are rejected instead of silently truncating into a different range
/// of host work; normal finite integer-valued numbers inside the range keep the
/// pinned truncation semantics.
const MAX_EXACT_INT: f64 = 9_007_199_254_740_992.0;
/// Repetition count ceiling even when the repeated bytes are empty.
const MAX_STRING_REP_COUNT: i64 = 1 << 20;
/// Result byte ceiling for `string.rep`.
const MAX_STRING_REP_BYTES: usize = 16 * 1024 * 1024;
/// Elements one `table.move` call may copy.
const MAX_TABLE_MOVE_COUNT: i64 = 1 << 18;
/// Shift distance one `table.insert` call may copy.
const MAX_TABLE_INSERT_SHIFT: i64 = 1 << 12;
/// Values one `table.concat` range may visit.
const MAX_TABLE_CONCAT_COUNT: i64 = 1 << 20;

fn check_int(args: &[Payload], index: usize, func: &str) -> Result<i64, StdlibResult> {
    let value = check_number(args, index, func)?;
    if !value.is_finite() || value.abs() > MAX_EXACT_INT {
        return Err(bad_arg(index + 1, func, "number out of range"));
    }
    Ok(value.trunc() as i64)
}

fn opt_int(args: &[Payload], index: usize, func: &str, default: i64) -> Result<i64, StdlibResult> {
    match arg(args, index) {
        Payload::Nil => Ok(default),
        _ => check_int(args, index, func),
    }
}

fn coerce_bytes(payload: &Payload) -> Option<Vec<u8>> {
    match payload {
        Payload::Bytes(bytes) => Some(bytes.clone()),
        Payload::Number(bits) => Some(value_carrier::number_to_bytes(f64::from_bits(*bits))),
        _ => None,
    }
}

fn check_bytes(args: &[Payload], index: usize, func: &str) -> Result<Vec<u8>, StdlibResult> {
    let value = arg(args, index);
    coerce_bytes(value).ok_or_else(|| expected_type(index + 1, func, "string", value))
}

fn num(value: f64) -> Payload {
    Payload::Number(value.to_bits())
}

// ---------------------------------------------------------------------------
// Base / raw operations
// ---------------------------------------------------------------------------

fn op_rawget(vm: &mut Vm, args: &[Payload]) -> Result<StdlibResult, VmError> {
    let table = match check_table(args, 0, "rawget") {
        Ok(t) => t,
        Err(err) => return Ok(err),
    };
    if args.len() < 2 {
        return Ok(bad_arg(2, "rawget", "value expected"));
    }
    let value = table_runtime::raw_get_unretained(vm, table, arg(args, 1))?;
    Ok(StdlibResult::Ok(vec![value]))
}

fn op_rawset(vm: &mut Vm, args: &[Payload]) -> Result<StdlibResult, VmError> {
    let table = match check_table(args, 0, "rawset") {
        Ok(t) => t,
        Err(err) => return Ok(err),
    };
    if args.len() < 2 {
        return Ok(bad_arg(2, "rawset", "value expected"));
    }
    if args.len() < 3 {
        return Ok(bad_arg(3, "rawset", "value expected"));
    }
    match table_runtime::raw_set_checked(vm, table, arg(args, 1), arg(args, 2))? {
        Ok(()) => Ok(StdlibResult::Ok(vec![args[0].clone()])),
        Err(msg) => Ok(StdlibResult::Err(msg.to_string())),
    }
}

fn op_rawequal(args: &[Payload]) -> StdlibResult {
    if args.is_empty() {
        return bad_arg(1, "rawequal", "value expected");
    }
    if args.len() < 2 {
        return bad_arg(2, "rawequal", "value expected");
    }
    StdlibResult::Ok(vec![Payload::Bool(value_carrier::eq_payload(
        &args[0], &args[1],
    ))])
}

fn op_rawlen(vm: &mut Vm, args: &[Payload]) -> Result<StdlibResult, VmError> {
    match arg(args, 0) {
        Payload::Bytes(bytes) => Ok(StdlibResult::Ok(vec![num(bytes.len() as f64)])),
        Payload::Table { table, .. } => {
            let len = table_runtime::raw_border_len(vm, *table)?;
            Ok(StdlibResult::Ok(vec![num(len)]))
        }
        other => Ok(expected_type(1, "rawlen", "table or string", other)),
    }
}

fn op_tonumber(args: &[Payload]) -> StdlibResult {
    if args.is_empty() {
        return bad_arg(1, "tonumber", "value expected");
    }
    let base_arg = arg(args, 1);
    if matches!(base_arg, Payload::Nil) {
        let result = match &args[0] {
            Payload::Number(bits) => Payload::Number(*bits),
            Payload::Bytes(bytes) => match std::str::from_utf8(bytes)
                .ok()
                .and_then(parse_runtime_number)
            {
                Some(n) => num(n),
                None => Payload::Nil,
            },
            _ => Payload::Nil,
        };
        return StdlibResult::Ok(vec![result]);
    }
    let base = match check_int(args, 1, "tonumber") {
        Ok(b) => b,
        Err(err) => return err,
    };
    if !(2..=36).contains(&base) {
        return bad_arg(2, "tonumber", "base out of range");
    }
    let bytes = match check_bytes(args, 0, "tonumber") {
        Ok(b) => b,
        Err(err) => return err,
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return StdlibResult::Ok(vec![Payload::Nil]);
    };
    let trimmed =
        text.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c'));
    if trimmed.is_empty() {
        return StdlibResult::Ok(vec![Payload::Nil]);
    }
    let (neg, digits) = if let Some(rest) = trimmed.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = trimmed.strip_prefix('+') {
        (false, rest)
    } else {
        (false, trimmed)
    };
    if digits.is_empty() {
        return StdlibResult::Ok(vec![Payload::Nil]);
    }
    let mut acc = 0.0f64;
    let radix = base as u32;
    for ch in digits.chars() {
        let Some(d) = ch.to_digit(radix) else {
            return StdlibResult::Ok(vec![Payload::Nil]);
        };
        acc = acc * (radix as f64) + (d as f64);
    }
    if neg {
        acc = -acc;
    }
    StdlibResult::Ok(vec![num(acc)])
}

fn op_tostring_raw(args: &[Payload]) -> StdlibResult {
    if args.is_empty() {
        return bad_arg(1, "tostring", "value expected");
    }
    let bytes = match &args[0] {
        Payload::Nil => b"nil".to_vec(),
        Payload::Bool(true) => b"true".to_vec(),
        Payload::Bool(false) => b"false".to_vec(),
        Payload::Number(bits) => value_carrier::number_to_bytes(f64::from_bits(*bits)),
        Payload::Bytes(bytes) => bytes.clone(),
        Payload::Table { token, .. } => format!("table: 0x{token:x}").into_bytes(),
        Payload::Closure { closure } => format!(
            "function: 0x{:x}_{:x}",
            closure.slot(),
            closure.generation()
        )
        .into_bytes(),
        Payload::Userdata { token, .. } => format!("userdata: 0x{token:x}").into_bytes(),
    };
    StdlibResult::Ok(vec![Payload::Bytes(bytes)])
}

fn op_next(vm: &mut Vm, args: &[Payload]) -> Result<StdlibResult, VmError> {
    let table = match check_table(args, 0, "next") {
        Ok(t) => t,
        Err(err) => return Ok(err),
    };
    let cursor = arg(args, 1);
    match table_runtime::next_entry_unretained(vm, table, cursor)? {
        Ok(Some((k, v))) => Ok(StdlibResult::Ok(vec![k, v])),
        Ok(None) => Ok(StdlibResult::Ok(vec![Payload::Nil])),
        Err(msg) => Ok(StdlibResult::Err(msg)),
    }
}

fn op_ipairs_aux(vm: &mut Vm, args: &[Payload]) -> Result<StdlibResult, VmError> {
    let table = match check_table(args, 0, "ipairs") {
        Ok(t) => t,
        Err(err) => return Ok(err),
    };
    let idx = match check_int(args, 1, "ipairs") {
        Ok(i) => i.saturating_add(1),
        Err(err) => return Ok(err),
    };
    let key = num(idx as f64);
    let val = table_runtime::raw_get_unretained(vm, table, &key)?;
    if matches!(val, Payload::Nil) {
        Ok(StdlibResult::Ok(vec![Payload::Nil]))
    } else {
        Ok(StdlibResult::Ok(vec![key, val]))
    }
}

// ---------------------------------------------------------------------------
// Table library
// ---------------------------------------------------------------------------

fn op_table_concat(vm: &mut Vm, args: &[Payload]) -> Result<StdlibResult, VmError> {
    let table = match check_table(args, 0, "concat") {
        Ok(t) => t,
        Err(err) => return Ok(err),
    };
    let sep = match arg(args, 1) {
        Payload::Nil => Vec::new(),
        other => match coerce_bytes(other) {
            Some(b) => b,
            None => return Ok(expected_type(2, "concat", "string", other)),
        },
    };
    let i = match opt_int(args, 2, "concat", 1) {
        Ok(v) => v,
        Err(err) => return Ok(err),
    };
    let j = match arg(args, 3) {
        Payload::Nil => table_runtime::raw_border_len(vm, table)? as i64,
        _ => match check_int(args, 3, "concat") {
            Ok(v) => v,
            Err(err) => return Ok(err),
        },
    };
    let mut out = Vec::new();
    if i <= j {
        let count = match j.checked_sub(i).and_then(|delta| delta.checked_add(1)) {
            Some(count) if count <= MAX_TABLE_CONCAT_COUNT => count,
            _ => {
                return Ok(StdlibResult::Err(
                    "too many values for 'concat'".to_string(),
                ));
            }
        };
        for step in 0..count {
            let val = table_runtime::raw_get_unretained(vm, table, &num((i + step) as f64))?;
            match coerce_bytes(&val) {
                Some(bytes) => {
                    if let Err(msg) =
                        append_concat_step(&mut out, &sep, &bytes, step > 0, MAX_STRING_REP_BYTES)
                    {
                        return Ok(StdlibResult::Err(msg.to_string()));
                    }
                }
                None => {
                    return Ok(StdlibResult::Err(format!(
                        "invalid value ({}) at index {} in table for 'concat'",
                        value_carrier::type_label(&val),
                        i + step
                    )));
                }
            }
        }
    }
    Ok(StdlibResult::Ok(vec![Payload::Bytes(out)]))
}

fn op_table_pack(vm: &mut Vm, args: &[Payload]) -> Result<StdlibResult, VmError> {
    let txn = table_runtime::pack_table_atomic(vm, args)?;
    Ok(StdlibResult::OkPacked(txn))
}

fn op_table_unpack(vm: &mut Vm, args: &[Payload]) -> Result<StdlibResult, VmError> {
    let table = match check_table(args, 0, "unpack") {
        Ok(t) => t,
        Err(err) => return Ok(err),
    };
    let i = match opt_int(args, 1, "unpack", 1) {
        Ok(v) => v,
        Err(err) => return Ok(err),
    };
    let j = match arg(args, 2) {
        Payload::Nil => table_runtime::raw_border_len(vm, table)? as i64,
        _ => match check_int(args, 2, "unpack") {
            Ok(v) => v,
            Err(err) => return Ok(err),
        },
    };
    if i > j {
        return Ok(StdlibResult::Ok(Vec::new()));
    }
    let count = match j.checked_sub(i).and_then(|delta| delta.checked_add(1)) {
        Some(count) if count <= 8192 => count,
        _ => return Ok(StdlibResult::Err("too many results to unpack".to_string())),
    };
    let mut out = Vec::with_capacity(count as usize);
    let mut k = i;
    loop {
        out.push(table_runtime::raw_get_unretained(
            vm,
            table,
            &num(k as f64),
        )?);
        if k == j {
            break;
        }
        k += 1;
    }
    Ok(StdlibResult::Ok(out))
}

fn op_table_insert(vm: &mut Vm, args: &[Payload]) -> Result<StdlibResult, VmError> {
    let table = match check_table(args, 0, "insert") {
        Ok(t) => t,
        Err(err) => return Ok(err),
    };
    let len = table_runtime::raw_border_len(vm, table)? as i64;
    let end = len + 1;
    match args.len() {
        2 => {
            if let Err(msg) = table_runtime::raw_set_checked(vm, table, &num(end as f64), &args[1])?
            {
                return Ok(StdlibResult::Err(msg.to_string()));
            }
            Ok(StdlibResult::Ok(Vec::new()))
        }
        3 => {
            let pos = match check_int(args, 1, "insert") {
                Ok(p) => p,
                Err(err) => return Ok(err),
            };
            if pos < end {
                let shift = match end.checked_sub(pos) {
                    Some(shift) if shift <= MAX_TABLE_INSERT_SHIFT => shift,
                    _ => {
                        return Ok(StdlibResult::Err(
                            "table.insert position is outside the supported shift range"
                                .to_string(),
                        ));
                    }
                };
                for step in (1..=shift).rev() {
                    let dst = pos + step;
                    let prev =
                        table_runtime::raw_get_unretained(vm, table, &num((dst - 1) as f64))?;
                    let _ = table_runtime::raw_set_checked(vm, table, &num(dst as f64), &prev)?;
                }
            }
            if let Err(msg) = table_runtime::raw_set_checked(vm, table, &num(pos as f64), &args[2])?
            {
                return Ok(StdlibResult::Err(msg.to_string()));
            }
            Ok(StdlibResult::Ok(Vec::new()))
        }
        _ => Ok(StdlibResult::Err(
            "wrong number of arguments to 'insert'".to_string(),
        )),
    }
}

fn op_table_remove(vm: &mut Vm, args: &[Payload]) -> Result<StdlibResult, VmError> {
    let table = match check_table(args, 0, "remove") {
        Ok(t) => t,
        Err(err) => return Ok(err),
    };
    let len = table_runtime::raw_border_len(vm, table)? as i64;
    let pos = match opt_int(args, 1, "remove", len) {
        Ok(p) => p,
        Err(err) => return Ok(err),
    };
    if len == 0 && pos == 0 {
        return Ok(StdlibResult::Ok(Vec::new()));
    }
    let removed = table_runtime::raw_get_unretained(vm, table, &num(pos as f64))?;
    if pos >= 1 && pos <= len {
        for k in pos..len {
            let next = table_runtime::raw_get_unretained(vm, table, &num((k + 1) as f64))?;
            let _ = table_runtime::raw_set_checked(vm, table, &num(k as f64), &next)?;
        }
        let _ = table_runtime::raw_set_checked(vm, table, &num(len as f64), &Payload::Nil)?;
    } else {
        let _ = table_runtime::raw_set_checked(vm, table, &num(pos as f64), &Payload::Nil)?;
    }
    Ok(StdlibResult::Ok(vec![removed]))
}

fn op_table_maxn(vm: &mut Vm, args: &[Payload]) -> Result<StdlibResult, VmError> {
    let table = match check_table(args, 0, "maxn") {
        Ok(t) => t,
        Err(err) => return Ok(err),
    };
    let mut max = 0.0f64;
    let mut cursor = Payload::Nil;
    loop {
        match table_runtime::next_entry_unretained(vm, table, &cursor)? {
            Ok(Some((k, _))) => {
                if let Payload::Number(bits) = k {
                    let v = f64::from_bits(bits);
                    if v > max {
                        max = v;
                    }
                }
                cursor = k;
            }
            Ok(None) => break,
            Err(msg) => return Ok(StdlibResult::Err(msg)),
        }
    }
    Ok(StdlibResult::Ok(vec![num(max)]))
}

fn op_table_move(vm: &mut Vm, args: &[Payload]) -> Result<StdlibResult, VmError> {
    let a1 = match check_table(args, 0, "move") {
        Ok(t) => t,
        Err(err) => return Ok(err),
    };
    let f = match check_int(args, 1, "move") {
        Ok(v) => v,
        Err(err) => return Ok(err),
    };
    let e = match check_int(args, 2, "move") {
        Ok(v) => v,
        Err(err) => return Ok(err),
    };
    let t = match check_int(args, 3, "move") {
        Ok(v) => v,
        Err(err) => return Ok(err),
    };
    let (a2, ret_payload) = match arg(args, 4) {
        Payload::Nil => (a1, args[0].clone()),
        Payload::Table { table, .. } => (*table, args[4].clone()),
        other => return Ok(expected_type(5, "move", "table", other)),
    };
    if e >= f {
        let count = match e.checked_sub(f).and_then(|delta| delta.checked_add(1)) {
            Some(count) if count <= MAX_TABLE_MOVE_COUNT => count,
            _ => {
                return Ok(StdlibResult::Err(
                    "table.move range is too large".to_string(),
                ));
            }
        };
        let reverse = t > f && t <= e && a1 == a2;
        for step in 0..count {
            let offset = if reverse { count - 1 - step } else { step };
            let Some(src) = f.checked_add(offset) else {
                return Ok(StdlibResult::Err(
                    "table.move source index overflow".to_string(),
                ));
            };
            let Some(dst) = t.checked_add(offset) else {
                return Ok(StdlibResult::Err(
                    "table.move destination index overflow".to_string(),
                ));
            };
            let v = table_runtime::raw_get_unretained(vm, a1, &num(src as f64))?;
            let _ = table_runtime::raw_set_checked(vm, a2, &num(dst as f64), &v)?;
        }
    }
    Ok(StdlibResult::Ok(vec![ret_payload]))
}

// ---------------------------------------------------------------------------
// String byte library
// ---------------------------------------------------------------------------

fn normalize_rel_index(pos: i64, len: usize) -> i64 {
    if pos >= 0 {
        pos
    } else {
        (len as i64) + 1 + pos
    }
}

fn op_string_len(args: &[Payload]) -> StdlibResult {
    let bytes = match check_bytes(args, 0, "len") {
        Ok(b) => b,
        Err(err) => return err,
    };
    StdlibResult::Ok(vec![num(bytes.len() as f64)])
}

fn op_string_byte(args: &[Payload]) -> StdlibResult {
    let bytes = match check_bytes(args, 0, "byte") {
        Ok(b) => b,
        Err(err) => return err,
    };
    let i_raw = match opt_int(args, 1, "byte", 1) {
        Ok(v) => v,
        Err(err) => return err,
    };
    let i = normalize_rel_index(i_raw, bytes.len()).max(1);
    let j_raw = match opt_int(args, 2, "byte", i_raw) {
        Ok(v) => v,
        Err(err) => return err,
    };
    let j = normalize_rel_index(j_raw, bytes.len()).min(bytes.len() as i64);
    if i > j {
        return StdlibResult::Ok(Vec::new());
    }
    let start = (i - 1) as usize;
    let end = j as usize;
    let out = bytes[start..end].iter().map(|b| num(*b as f64)).collect();
    StdlibResult::Ok(out)
}

fn op_string_char(args: &[Payload]) -> StdlibResult {
    let mut out = Vec::with_capacity(args.len());
    for idx in 0..args.len() {
        let v = match check_int(args, idx, "char") {
            Ok(n) => n,
            Err(err) => return err,
        };
        if !(0..=255).contains(&v) {
            return bad_arg(idx + 1, "char", "invalid value");
        }
        out.push(v as u8);
    }
    StdlibResult::Ok(vec![Payload::Bytes(out)])
}

fn op_string_sub(args: &[Payload]) -> StdlibResult {
    let bytes = match check_bytes(args, 0, "sub") {
        Ok(b) => b,
        Err(err) => return err,
    };
    let i_raw = match check_int(args, 1, "sub") {
        Ok(v) => v,
        Err(err) => return err,
    };
    let j_raw = match opt_int(args, 2, "sub", -1) {
        Ok(v) => v,
        Err(err) => return err,
    };
    let i = normalize_rel_index(i_raw, bytes.len()).max(1);
    let j = normalize_rel_index(j_raw, bytes.len()).min(bytes.len() as i64);
    if i > j {
        return StdlibResult::Ok(vec![Payload::Bytes(Vec::new())]);
    }
    let start = (i - 1) as usize;
    let end = j as usize;
    StdlibResult::Ok(vec![Payload::Bytes(bytes[start..end].to_vec())])
}

fn op_string_rep(args: &[Payload]) -> StdlibResult {
    let bytes = match check_bytes(args, 0, "rep") {
        Ok(b) => b,
        Err(err) => return err,
    };
    let n = match check_int(args, 1, "rep") {
        Ok(v) => v,
        Err(err) => return err,
    };
    let sep = match arg(args, 2) {
        Payload::Nil => Vec::new(),
        other => match coerce_bytes(other) {
            Some(b) => b,
            None => return expected_type(3, "rep", "string", other),
        },
    };
    if n <= 0 {
        return StdlibResult::Ok(vec![Payload::Bytes(Vec::new())]);
    }
    if n > MAX_STRING_REP_COUNT {
        return StdlibResult::Err("too many repetitions".to_string());
    }
    let count = n as usize;
    let total = bytes.len().checked_mul(count).and_then(|body| {
        sep.len()
            .checked_mul(count.saturating_sub(1))
            .and_then(|separators| body.checked_add(separators))
    });
    let Some(total) = total else {
        return StdlibResult::Err("resulting string too large".to_string());
    };
    if total > MAX_STRING_REP_BYTES {
        return StdlibResult::Err("resulting string too large".to_string());
    }
    let mut out = Vec::with_capacity(total);
    for idx in 0..count {
        if idx > 0 {
            out.extend_from_slice(&sep);
        }
        out.extend_from_slice(&bytes);
    }
    StdlibResult::Ok(vec![Payload::Bytes(out)])
}

fn op_string_reverse(args: &[Payload]) -> StdlibResult {
    let mut bytes = match check_bytes(args, 0, "reverse") {
        Ok(b) => b,
        Err(err) => return err,
    };
    bytes.reverse();
    StdlibResult::Ok(vec![Payload::Bytes(bytes)])
}

fn op_string_lower(args: &[Payload]) -> StdlibResult {
    let mut bytes = match check_bytes(args, 0, "lower") {
        Ok(b) => b,
        Err(err) => return err,
    };
    bytes.make_ascii_lowercase();
    StdlibResult::Ok(vec![Payload::Bytes(bytes)])
}

fn op_string_upper(args: &[Payload]) -> StdlibResult {
    let mut bytes = match check_bytes(args, 0, "upper") {
        Ok(b) => b,
        Err(err) => return err,
    };
    bytes.make_ascii_uppercase();
    StdlibResult::Ok(vec![Payload::Bytes(bytes)])
}

// ---------------------------------------------------------------------------
// Math library
// ---------------------------------------------------------------------------

fn op_math(op: i64, args: &[Payload]) -> StdlibResult {
    match op {
        OP_MATH_ABS => match check_number(args, 0, "abs") {
            Ok(x) => StdlibResult::Ok(vec![num(x.abs())]),
            Err(e) => e,
        },
        OP_MATH_FLOOR => match check_number(args, 0, "floor") {
            Ok(x) => StdlibResult::Ok(vec![num(x.floor())]),
            Err(e) => e,
        },
        OP_MATH_CEIL => match check_number(args, 0, "ceil") {
            Ok(x) => StdlibResult::Ok(vec![num(x.ceil())]),
            Err(e) => e,
        },
        OP_MATH_SQRT => match check_number(args, 0, "sqrt") {
            Ok(x) => StdlibResult::Ok(vec![num(x.sqrt())]),
            Err(e) => e,
        },
        OP_MATH_SIN => match check_number(args, 0, "sin") {
            Ok(x) => StdlibResult::Ok(vec![num(x.sin())]),
            Err(e) => e,
        },
        OP_MATH_COS => match check_number(args, 0, "cos") {
            Ok(x) => StdlibResult::Ok(vec![num(x.cos())]),
            Err(e) => e,
        },
        OP_MATH_TAN => match check_number(args, 0, "tan") {
            Ok(x) => StdlibResult::Ok(vec![num(x.tan())]),
            Err(e) => e,
        },
        OP_MATH_ASIN => match check_number(args, 0, "asin") {
            Ok(x) => StdlibResult::Ok(vec![num(x.asin())]),
            Err(e) => e,
        },
        OP_MATH_ACOS => match check_number(args, 0, "acos") {
            Ok(x) => StdlibResult::Ok(vec![num(x.acos())]),
            Err(e) => e,
        },
        OP_MATH_ATAN => match check_number(args, 0, "atan") {
            Ok(x) => StdlibResult::Ok(vec![num(x.atan())]),
            Err(e) => e,
        },
        OP_MATH_ATAN2 => {
            let y = match check_number(args, 0, "atan2") {
                Ok(v) => v,
                Err(e) => return e,
            };
            let x = match check_number(args, 1, "atan2") {
                Ok(v) => v,
                Err(e) => return e,
            };
            StdlibResult::Ok(vec![num(y.atan2(x))])
        }
        OP_MATH_EXP => match check_number(args, 0, "exp") {
            Ok(x) => StdlibResult::Ok(vec![num(x.exp())]),
            Err(e) => e,
        },
        OP_MATH_LOG => {
            let x = match check_number(args, 0, "log") {
                Ok(v) => v,
                Err(e) => return e,
            };
            match arg(args, 1) {
                Payload::Nil => StdlibResult::Ok(vec![num(x.ln())]),
                _ => match check_number(args, 1, "log") {
                    Ok(base) => {
                        let res = if base == 10.0 {
                            x.log10()
                        } else if base == 2.0 {
                            x.log2()
                        } else {
                            x.ln() / base.ln()
                        };
                        StdlibResult::Ok(vec![num(res)])
                    }
                    Err(e) => e,
                },
            }
        }
        OP_MATH_LOG10 => match check_number(args, 0, "log10") {
            Ok(x) => StdlibResult::Ok(vec![num(x.log10())]),
            Err(e) => e,
        },
        OP_MATH_POW => {
            let x = match check_number(args, 0, "pow") {
                Ok(v) => v,
                Err(e) => return e,
            };
            let y = match check_number(args, 1, "pow") {
                Ok(v) => v,
                Err(e) => return e,
            };
            StdlibResult::Ok(vec![num(x.powf(y))])
        }
        OP_MATH_FMOD => {
            let x = match check_number(args, 0, "fmod") {
                Ok(v) => v,
                Err(e) => return e,
            };
            let y = match check_number(args, 1, "fmod") {
                Ok(v) => v,
                Err(e) => return e,
            };
            StdlibResult::Ok(vec![num(x % y)])
        }
        OP_MATH_MODF => {
            let x = match check_number(args, 0, "modf") {
                Ok(v) => v,
                Err(e) => return e,
            };
            if x.is_infinite() {
                StdlibResult::Ok(vec![num(x), num(0.0)])
            } else {
                let i = x.trunc();
                let f = x - i;
                StdlibResult::Ok(vec![num(i), num(f)])
            }
        }
        OP_MATH_FREXP => {
            let x = match check_number(args, 0, "frexp") {
                Ok(v) => v,
                Err(e) => return e,
            };
            let (m, e) = frexp_f64(x);
            StdlibResult::Ok(vec![num(m), num(e as f64)])
        }
        OP_MATH_LDEXP => {
            let x = match check_number(args, 0, "ldexp") {
                Ok(v) => v,
                Err(e) => return e,
            };
            let e = match check_int(args, 1, "ldexp") {
                Ok(v) => v,
                Err(err) => return err,
            };
            StdlibResult::Ok(vec![num(x * (2.0f64).powi(e.clamp(-2048, 2048) as i32))])
        }
        OP_MATH_DEG => match check_number(args, 0, "deg") {
            Ok(x) => StdlibResult::Ok(vec![num(x.to_degrees())]),
            Err(e) => e,
        },
        OP_MATH_RAD => match check_number(args, 0, "rad") {
            Ok(x) => StdlibResult::Ok(vec![num(x.to_radians())]),
            Err(e) => e,
        },
        OP_MATH_MIN => {
            if args.is_empty() {
                return bad_arg(1, "min", "number expected, got no value");
            }
            let mut best = match check_number(args, 0, "min") {
                Ok(v) => v,
                Err(e) => return e,
            };
            for idx in 1..args.len() {
                let v = match check_number(args, idx, "min") {
                    Ok(n) => n,
                    Err(e) => return e,
                };
                if v < best {
                    best = v;
                }
            }
            StdlibResult::Ok(vec![num(best)])
        }
        OP_MATH_MAX => {
            if args.is_empty() {
                return bad_arg(1, "max", "number expected, got no value");
            }
            let mut best = match check_number(args, 0, "max") {
                Ok(v) => v,
                Err(e) => return e,
            };
            for idx in 1..args.len() {
                let v = match check_number(args, idx, "max") {
                    Ok(n) => n,
                    Err(e) => return e,
                };
                if v > best {
                    best = v;
                }
            }
            StdlibResult::Ok(vec![num(best)])
        }
        OP_MATH_SINH => match check_number(args, 0, "sinh") {
            Ok(x) => StdlibResult::Ok(vec![num(x.sinh())]),
            Err(e) => e,
        },
        OP_MATH_COSH => match check_number(args, 0, "cosh") {
            Ok(x) => StdlibResult::Ok(vec![num(x.cosh())]),
            Err(e) => e,
        },
        OP_MATH_TANH => match check_number(args, 0, "tanh") {
            Ok(x) => StdlibResult::Ok(vec![num(x.tanh())]),
            Err(e) => e,
        },
        _ => StdlibResult::Err(format!("unknown math op {op}")),
    }
}

fn frexp_f64(x: f64) -> (f64, i32) {
    if x == 0.0 || !x.is_finite() {
        return (x, 0);
    }
    let bits = x.to_bits();
    let sign = bits & (1u64 << 63);
    let exp = ((bits >> 52) & 0x7ff) as i32;
    if exp == 0 {
        let scaled = x * (2.0f64).powi(54);
        let (m, e) = frexp_f64(scaled);
        return (m, e - 54);
    }
    let mantissa = f64::from_bits(sign | (0x3feu64 << 52) | (bits & 0x000f_ffff_ffff_ffff));
    (mantissa, exp - 1022)
}

const REQUIRE_SENTINEL_BITS: u64 = 0x8100_0000_0000_0073;

fn require_sentinel() -> Payload {
    Payload::Number(REQUIRE_SENTINEL_BITS)
}

fn is_require_sentinel(payload: &Payload) -> bool {
    matches!(payload, Payload::Number(bits) if *bits == REQUIRE_SENTINEL_BITS)
}

fn normalize_candidate_rel(candidate: &str) -> Option<String> {
    if candidate.contains('\0') || candidate.starts_with('/') {
        return None;
    }
    let mut segs: Vec<&str> = Vec::new();
    for seg in candidate.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return None;
        }
        segs.push(seg);
    }
    if segs.is_empty() {
        return None;
    }
    Some(segs.join("/"))
}

fn read_len_prefixed<'a>(cursor: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (len_bytes, rest) = cursor.split_at_checked(4)?;
    let len = u32::from_le_bytes(len_bytes.try_into().ok()?) as usize;
    let (field, tail) = rest.split_at_checked(len)?;
    *cursor = tail;
    Some(field)
}

pub(crate) fn match_scan_exclusion<'a>(encoded: &'a [u8], rel: &str) -> Option<&'a str> {
    let cand_segs: Vec<&str> = rel.split('/').collect();
    if cand_segs.is_empty() {
        return None;
    }
    let mut cursor = encoded;
    while !cursor.is_empty() {
        let kind = *cursor.first()?;
        cursor = &cursor[1..];
        let dir_bytes = read_len_prefixed(&mut cursor)?;
        let from_bytes = read_len_prefixed(&mut cursor)?;
        let reason_bytes = read_len_prefixed(&mut cursor)?;
        let dir = std::str::from_utf8(dir_bytes).ok()?;
        let reason = std::str::from_utf8(reason_bytes).ok()?;

        let rest = if dir.is_empty() {
            &cand_segs[..]
        } else {
            let mut matched = 0usize;
            let mut ok = true;
            for dir_seg in dir.split('/') {
                if cand_segs.get(matched) == Some(&dir_seg) {
                    matched += 1;
                } else {
                    ok = false;
                    break;
                }
            }
            if !ok || matched >= cand_segs.len() {
                continue;
            }
            &cand_segs[matched..]
        };

        let is_match = match kind {
            b'W' => true,
            b'D' => rest.len() >= 2,
            b'F' => rest[0].as_bytes() >= from_bytes,
            _ => false,
        };
        if is_match {
            return Some(reason);
        }
    }
    None
}

fn op_require_prepare(vm: &mut Vm, args: &[Payload]) -> Result<StdlibResult, VmError> {
    let pkg_tbl = match arg(args, 0) {
        Payload::Table { table, .. } => *table,
        _ => return Ok(StdlibResult::Err("'package' must be a table".to_string())),
    };
    let modules_tbl = match arg(args, 1) {
        Payload::Table { table, .. } => *table,
        _ => {
            return Ok(StdlibResult::Err(
                "internal require module table missing".to_string(),
            ));
        }
    };
    let failures_tbl = match arg(args, 2) {
        Payload::Table { table, .. } => Some(*table),
        _ => None,
    };
    let name_bytes = match arg(args, 3) {
        Payload::Bytes(b) => b.clone(),
        Payload::Number(bits) => value_carrier::number_to_bytes(f64::from_bits(*bits)),
        other => return Ok(expected_type(1, "require", "string", other)),
    };
    let name_payload = Payload::Bytes(name_bytes.clone());
    let name_str = String::from_utf8_lossy(&name_bytes);
    let loaded_tbl = match table_runtime::raw_get_unretained(
        vm,
        pkg_tbl,
        &Payload::Bytes(b"loaded".to_vec()),
    )? {
        Payload::Table { table, .. } => table,
        _ => {
            return Ok(StdlibResult::Err(
                "'package.loaded' must be a table".to_string(),
            ));
        }
    };
    let cur = table_runtime::raw_get_unretained(vm, loaded_tbl, &name_payload)?;
    if is_require_sentinel(&cur) {
        return Ok(StdlibResult::Err(format!(
            "loop or previous error loading module '{name_str}'"
        )));
    }
    if !matches!(cur, Payload::Nil | Payload::Bool(false)) {
        return Ok(StdlibResult::Ok(vec![cur]));
    }
    let mut loader: Option<Payload> = None;
    if let Payload::Table {
        table: preload_tbl, ..
    } = table_runtime::raw_get_unretained(vm, pkg_tbl, &Payload::Bytes(b"preload".to_vec()))?
    {
        let pre = table_runtime::raw_get_unretained(vm, preload_tbl, &name_payload)?;
        if !matches!(pre, Payload::Nil) {
            loader = Some(pre);
        }
    }
    if loader.is_none() {
        let path_bytes = match table_runtime::raw_get_unretained(
            vm,
            pkg_tbl,
            &Payload::Bytes(b"path".to_vec()),
        )? {
            Payload::Bytes(b) => b,
            _ => b"./?.lua;./?/init.lua".to_vec(),
        };
        let path_str = String::from_utf8_lossy(&path_bytes);
        let slash_name = name_str.replace('.', "/");
        let scan_exclusions = match failures_tbl {
            Some(failures) => match table_runtime::raw_get_unretained(
                vm,
                failures,
                &Payload::Bytes(SCAN_EXCLUSIONS_KEY.to_vec()),
            )? {
                Payload::Bytes(bytes) => Some(bytes),
                _ => None,
            },
            None => None,
        };
        for template in path_str.split(';') {
            let trimmed = template.trim();
            if trimmed.is_empty() {
                continue;
            }
            let candidate = trimmed.replace('?', &slash_name);
            let Some(rel) = normalize_candidate_rel(&candidate) else {
                continue;
            };
            let found = table_runtime::raw_get_unretained(
                vm,
                modules_tbl,
                &Payload::Bytes(rel.as_bytes().to_vec()),
            )?;
            if !matches!(found, Payload::Nil) {
                loader = Some(found);
                break;
            }
            if let Some(failures) = failures_tbl {
                let failure = table_runtime::raw_get_unretained(
                    vm,
                    failures,
                    &Payload::Bytes(rel.as_bytes().to_vec()),
                )?;
                if let Payload::Bytes(detail) = failure {
                    // LuaJIT raises a loader failure before installing the
                    // in-progress sentinel, so a later request re-attempts the
                    // load and raises the same error instead of reporting a
                    // cached loop.
                    return Ok(StdlibResult::Err(format!(
                        "error loading module '{name_str}' from file '{rel}':\n\t{}",
                        String::from_utf8_lossy(&detail)
                    )));
                }
            }
            if let Some(exclusions) = scan_exclusions.as_deref() {
                if let Some(reason) = match_scan_exclusion(exclusions, &rel) {
                    return Ok(StdlibResult::Err(format!(
                        "error loading module '{name_str}' from file '{rel}':\n\t{reason}"
                    )));
                }
            }
        }
    }
    let Some(loader_fn) = loader else {
        return Ok(StdlibResult::Err(format!("module '{name_str}' not found:")));
    };
    let _ = table_runtime::raw_set_checked(vm, loaded_tbl, &name_payload, &require_sentinel())?;
    Ok(StdlibResult::Ok(vec![loader_fn, name_payload]))
}

fn op_require_commit(vm: &mut Vm, args: &[Payload]) -> Result<StdlibResult, VmError> {
    let pkg_tbl = match arg(args, 0) {
        Payload::Table { table, .. } => *table,
        _ => return Ok(StdlibResult::Err("'package' must be a table".to_string())),
    };
    let name_payload = arg(args, 1).clone();
    let res = arg(args, 2);
    let loaded_tbl = match table_runtime::raw_get_unretained(
        vm,
        pkg_tbl,
        &Payload::Bytes(b"loaded".to_vec()),
    )? {
        Payload::Table { table, .. } => table,
        _ => {
            return Ok(StdlibResult::Err(
                "'package.loaded' must be a table".to_string(),
            ));
        }
    };
    if !matches!(res, Payload::Nil) {
        let _ = table_runtime::raw_set_checked(vm, loaded_tbl, &name_payload, res)?;
    } else {
        let cur = table_runtime::raw_get_unretained(vm, loaded_tbl, &name_payload)?;
        if is_require_sentinel(&cur) {
            let _ = table_runtime::raw_set_checked(
                vm,
                loaded_tbl,
                &name_payload,
                &Payload::Bool(true),
            )?;
        }
    }
    let final_val = table_runtime::raw_get_unretained(vm, loaded_tbl, &name_payload)?;
    Ok(StdlibResult::Ok(vec![final_val]))
}

fn checked_concat_next_len(
    current_len: usize,
    sep_len: usize,
    elem_len: usize,
    limit: usize,
) -> Option<usize> {
    let next = current_len.checked_add(sep_len)?.checked_add(elem_len)?;
    (next <= limit).then_some(next)
}

fn append_concat_step(
    out: &mut Vec<u8>,
    sep: &[u8],
    bytes: &[u8],
    need_sep: bool,
    limit: usize,
) -> Result<(), &'static str> {
    let sep_len = if need_sep { sep.len() } else { 0 };
    checked_concat_next_len(out.len(), sep_len, bytes.len(), limit)
        .ok_or("resulting string too large")?;
    if need_sep {
        out.extend_from_slice(sep);
    }
    out.extend_from_slice(bytes);
    Ok(())
}

fn op_test_new_userdata(vm: &mut Vm, args: &[Payload]) -> Result<StdlibResult, VmError> {
    if vm
        .host_context()
        .scope_state::<TestUserdataHostAdapter>()
        .is_none()
    {
        return Ok(StdlibResult::Err("attempt to call a nil value".to_string()));
    }
    let with_meta = !matches!(
        args.first(),
        None | Some(Payload::Nil) | Some(Payload::Bool(false))
    );
    let (userdata, token) = {
        let mut host = vm.host_context();
        table_runtime::alloc_with_gc_retry(&mut host, |host| {
            super::super::heap::publish_userdata_production(host)
                .map_err(|error| super::fault(error.to_string()))
        })?
    };
    if let Err(error) = table_runtime::retain_userdata(vm, userdata) {
        let _ =
            super::super::heap::abandon_published_userdata(&mut vm.host_context(), userdata, token);
        return Err(error);
    }
    if with_meta {
        let meta_payload = match table_runtime::new_table_untracked(vm) {
            Ok(payload) => payload,
            Err(error) => {
                let _ = table_runtime::release_userdata(vm, userdata);
                let _ = super::super::heap::abandon_published_userdata(
                    &mut vm.host_context(),
                    userdata,
                    token,
                );
                return Err(error);
            }
        };
        if let Payload::Table {
            table: meta,
            token: meta_token,
        } = meta_payload
        {
            let attach_res = {
                let mut host = vm.host_context();
                super::super::heap::with_heap(&mut host, |heap| {
                    heap.set_userdata_metatable_production(userdata, Some(meta))
                })
                .map_err(|error| super::fault(error.to_string()))
            };
            if let Err(error) = attach_res {
                let _ = table_runtime::release(vm, meta);
                let _ = super::super::heap::abandon_published_table(
                    &mut vm.host_context(),
                    meta,
                    meta_token,
                );
                let _ = table_runtime::release_userdata(vm, userdata);
                let _ = super::super::heap::abandon_published_userdata(
                    &mut vm.host_context(),
                    userdata,
                    token,
                );
                return Err(error);
            }
            if let Err(error) = table_runtime::release(vm, meta) {
                let _ = super::super::heap::with_heap(&mut vm.host_context(), |heap| {
                    heap.set_userdata_metatable_production(userdata, None)
                });
                let _ = super::super::heap::abandon_published_table(
                    &mut vm.host_context(),
                    meta,
                    meta_token,
                );
                let _ = table_runtime::release_userdata(vm, userdata);
                let _ = super::super::heap::abandon_published_userdata(
                    &mut vm.host_context(),
                    userdata,
                    token,
                );
                return Err(error);
            }
        }
    }
    if let Some(adapter) = vm
        .host_context()
        .scope_state_mut::<TestUserdataHostAdapter>()
    {
        adapter.created_userdata.push((userdata, token));
    }
    Ok(StdlibResult::OkHeld(Payload::Userdata { userdata, token }))
}

fn op_test_record_close(vm: &mut Vm, args: &[Payload]) -> Result<StdlibResult, VmError> {
    let text = match args.first() {
        Some(Payload::Bytes(bytes)) => String::from_utf8_lossy(bytes).into_owned(),
        Some(other) => format!("{other:?}"),
        None => String::new(),
    };
    #[cfg(test)]
    let marker_hook = {
        let mut host = vm.host_context();
        let Some(adapter) = host.scope_state_mut::<TestUserdataHostAdapter>() else {
            return Ok(StdlibResult::Err("attempt to call a nil value".to_string()));
        };
        adapter.on_marker
    };
    #[cfg(test)]
    if let Some(hook) = marker_hook {
        if hook(vm, &text)? {
            return Ok(StdlibResult::Ok(Vec::new()));
        }
    }
    let mut host = vm.host_context();
    let Some(adapter) = host.scope_state_mut::<TestUserdataHostAdapter>() else {
        return Ok(StdlibResult::Err("attempt to call a nil value".to_string()));
    };
    adapter
        .close_markers
        .lock()
        .expect("lock close_markers")
        .push(text);
    Ok(StdlibResult::Ok(Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concat_budget_checks_separator_before_extending() {
        let sep = b"12345678";
        let mut out = Vec::with_capacity(8);
        assert_eq!(append_concat_step(&mut out, sep, b"", false, 8), Ok(()));
        assert_eq!(out, b"");
        assert_eq!(append_concat_step(&mut out, sep, b"", true, 8), Ok(()));
        assert_eq!(out, b"12345678");
        let cap_before = out.capacity();
        assert_eq!(
            append_concat_step(&mut out, sep, b"", true, 8),
            Err("resulting string too large")
        );
        assert_eq!(out, b"12345678");
        assert_eq!(out.capacity(), cap_before);
    }

    #[test]
    fn concat_budget_checks_separator_plus_element_and_overflow() {
        let mut out = Vec::with_capacity(8);
        out.extend_from_slice(b"abcd");
        let cap_before = out.capacity();
        assert_eq!(
            append_concat_step(&mut out, b"efg", b"hi", true, 8),
            Err("resulting string too large")
        );
        assert_eq!(out, b"abcd");
        assert_eq!(out.capacity(), cap_before);
        assert_eq!(
            checked_concat_next_len(usize::MAX - 2, 3, 0, usize::MAX),
            None
        );
        assert_eq!(checked_concat_next_len(4, 3, usize::MAX, usize::MAX), None);
        assert_eq!(checked_concat_next_len(4, 2, 2, 8), Some(8));
    }

    #[test]
    fn scan_exclusion_matcher_enforces_whole_segments_and_frontiers() {
        fn push_entry(out: &mut Vec<u8>, tag: u8, dir: &str, from: &str, reason: &str) {
            out.push(tag);
            for field in [dir.as_bytes(), from.as_bytes(), reason.as_bytes()] {
                out.extend_from_slice(&(field.len() as u32).to_le_bytes());
                out.extend_from_slice(field);
            }
        }
        let mut encoded = Vec::new();
        push_entry(&mut encoded, b'W', "lib", "", "whole-lib");
        push_entry(&mut encoded, b'F', "pkg", "m064.lua", "file-cap");
        push_entry(&mut encoded, b'D', "deep", "", "depth-cap");

        assert_eq!(
            match_scan_exclusion(&encoded, "lib/a.lua"),
            Some("whole-lib")
        );
        assert_eq!(match_scan_exclusion(&encoded, "lib.lua"), None);
        assert_eq!(match_scan_exclusion(&encoded, "lib2/a.lua"), None);

        assert_eq!(match_scan_exclusion(&encoded, "pkg/m063.lua"), None);
        assert_eq!(
            match_scan_exclusion(&encoded, "pkg/m064.lua"),
            Some("file-cap")
        );
        assert_eq!(
            match_scan_exclusion(&encoded, "pkg/z/sub.lua"),
            Some("file-cap")
        );

        assert_eq!(match_scan_exclusion(&encoded, "deep/at_limit.lua"), None);
        assert_eq!(
            match_scan_exclusion(&encoded, "deep/sub/too_deep.lua"),
            Some("depth-cap")
        );

        assert_eq!(
            normalize_candidate_rel("./lib//a.lua"),
            Some("lib/a.lua".to_string())
        );
        assert_eq!(normalize_candidate_rel("../escape.lua"), None);
        assert_eq!(normalize_candidate_rel("/abs/path.lua"), None);
    }
}
