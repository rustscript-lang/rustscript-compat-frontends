//! Private Lua value shell. Specs and operators live here.
//!
//! The owner registers the catalog and the exact adapters. This module does
//! not build a catalog, does not own a heap, and does not treat an upvalue as
//! a guest value kind. A table or closure reference, when present, is an
//! existing LuaHeap handle; the shell is not a GC root.

use std::sync::LazyLock;
use vm::resource::HostResource;
use vm::{
    CallOutcome, CallReturn, HostFunctionSchema, HostOwnedFunction, HostParamPassing,
    HostParamSchema, HostTypeSchema, OwnedHostCall, ResourceHandle, ResourceTypeKey, Value, Vm,
    VmError,
};

use super::gc_numeric_string::{parse_literal_number, parse_runtime_number};

pub(crate) const KEY: &str = "lua.value";
pub(crate) const NIL: &str = "lua_value::nil";
pub(crate) const BOOL: &str = "lua_value::bool";
pub(crate) const NUMBER: &str = "lua_value::number";
pub(crate) const BYTES: &str = "lua_value::bytes";
pub(crate) const CLONE: &str = "lua_value::clone";
pub(crate) const TRUTHY: &str = "lua_value::truthy";
pub(crate) const UNM: &str = "lua_value::unm";
pub(crate) const LEN: &str = "lua_value::len";
pub(crate) const BNOT: &str = "lua_value::bnot";
pub(crate) const ADD: &str = "lua_value::add";
pub(crate) const SUB: &str = "lua_value::sub";
pub(crate) const MUL: &str = "lua_value::mul";
pub(crate) const DIV: &str = "lua_value::div";
pub(crate) const MOD: &str = "lua_value::mod";
pub(crate) const POW: &str = "lua_value::pow";
pub(crate) const CONCAT: &str = "lua_value::concat";
pub(crate) const BAND: &str = "lua_value::band";
pub(crate) const BOR: &str = "lua_value::bor";
pub(crate) const BXOR: &str = "lua_value::bxor";
pub(crate) const SHL: &str = "lua_value::shl";
pub(crate) const SHR: &str = "lua_value::shr";
pub(crate) const SAR: &str = "lua_value::sar";
pub(crate) const EQ: &str = "lua_value::eq";
pub(crate) const LT: &str = "lua_value::lt";
pub(crate) const LE: &str = "lua_value::le";
pub(crate) const NOT: &str = "lua_value::not";
pub(crate) const HOLDS: &str = "lua_value::holds";
pub(crate) const IS_NIL: &str = "lua_value::is_nil";
pub(crate) const CLOSE: &str = "lua_value::close";
pub(crate) const COERCE: &str = "lua_value::coerce";

#[derive(Clone, Debug)]
pub(crate) enum Payload {
    Nil,
    Bool(bool),
    Number(u64),
    Bytes(Vec<u8>),
    Table {
        table: super::super::heap::TableRef,
        token: i64,
    },
    Closure {
        closure: super::super::heap::ClosureRef,
    },
    Userdata {
        userdata: super::super::heap::UserdataRef,
        token: i64,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct LuaValueCarrier {
    payload: Payload,
}

impl LuaValueCarrier {
    pub(crate) fn key() -> ResourceTypeKey {
        ResourceTypeKey::new(KEY).expect("lua.value is a valid resource key")
    }

    pub(super) fn key_ref() -> &'static ResourceTypeKey {
        static KEY: LazyLock<ResourceTypeKey> = LazyLock::new(LuaValueCarrier::key);
        &KEY
    }

    pub(crate) fn payload(&self) -> &Payload {
        &self.payload
    }

    pub(crate) fn nil() -> Self {
        Self {
            payload: Payload::Nil,
        }
    }

    pub(crate) fn from_bool(value: bool) -> Self {
        Self {
            payload: Payload::Bool(value),
        }
    }

    pub(crate) fn from_number(bits: u64) -> Self {
        Self {
            payload: Payload::Number(bits),
        }
    }

    pub(crate) fn from_bytes(bytes: Vec<u8>) -> Self {
        Self {
            payload: Payload::Bytes(bytes),
        }
    }

    /// New shell, same payload. Object identity, once stored, is the copied
    /// LuaHeap handle, not a copied Core resource id.
    pub(crate) fn cloned_shell(&self) -> Self {
        Self {
            payload: self.payload.clone(),
        }
    }

    pub(crate) fn truthy(&self) -> bool {
        !matches!(self.payload, Payload::Nil | Payload::Bool(false))
    }
}

impl HostResource for LuaValueCarrier {
    fn resource_type_key() -> Option<ResourceTypeKey> {
        Some(Self::key())
    }
}

pub(crate) fn resource_schema() -> HostTypeSchema {
    HostTypeSchema::Resource(LuaValueCarrier::key())
}

pub(crate) fn specs() -> Vec<HostFunctionSchema> {
    let value = resource_schema();
    let borrowed =
        |name: &str| HostParamSchema::with_passing(name, value.clone(), HostParamPassing::Borrow);
    let mut specs = vec![
        HostFunctionSchema::with_return(NIL, Vec::new(), value.clone()),
        HostFunctionSchema::with_return(
            BOOL,
            vec![HostParamSchema::value("value", HostTypeSchema::Bool)],
            value.clone(),
        ),
        HostFunctionSchema::with_return(
            NUMBER,
            vec![HostParamSchema::value("bits", HostTypeSchema::Float)],
            value.clone(),
        ),
        HostFunctionSchema::with_return(
            BYTES,
            vec![HostParamSchema::value("bytes", HostTypeSchema::Bytes)],
            value.clone(),
        ),
        HostFunctionSchema::with_return(CLONE, vec![borrowed("value")], value.clone()),
        HostFunctionSchema::with_return(TRUTHY, vec![borrowed("value")], HostTypeSchema::Bool),
        HostFunctionSchema::with_return(NOT, vec![borrowed("value")], value.clone()),
    ];
    for name in [UNM, LEN, BNOT] {
        specs.push(HostFunctionSchema::with_return(
            name,
            vec![borrowed("value")],
            value.clone(),
        ));
    }
    for name in [
        ADD, SUB, MUL, DIV, MOD, POW, CONCAT, BAND, BOR, BXOR, SHL, SHR, SAR,
    ] {
        specs.push(HostFunctionSchema::with_return(
            name,
            vec![borrowed("left"), borrowed("right")],
            value.clone(),
        ));
    }
    for name in [EQ, LT, LE] {
        specs.push(HostFunctionSchema::with_return(
            name,
            vec![borrowed("left"), borrowed("right")],
            HostTypeSchema::Bool,
        ));
    }
    specs.push(HostFunctionSchema::with_return(
        IS_NIL,
        vec![borrowed("value")],
        HostTypeSchema::Bool,
    ));
    specs.push(HostFunctionSchema::with_return(
        HOLDS,
        vec![borrowed("index"), borrowed("limit"), borrowed("step")],
        HostTypeSchema::Bool,
    ));
    specs.push(HostFunctionSchema::with_return(
        COERCE,
        vec![borrowed("value")],
        value.clone(),
    ));
    specs.push(HostFunctionSchema::with_return(
        CLOSE,
        vec![HostParamSchema::with_passing(
            "value",
            value,
            HostParamPassing::TakeOwned,
        )],
        HostTypeSchema::Null,
    ));
    specs
}

pub(crate) fn owned_adapter(name: &str) -> Box<dyn HostOwnedFunction> {
    if name == CLOSE {
        Box::new(Close)
    } else if is_predicate(name) {
        Box::new(Predicate {
            name: name.to_string(),
        })
    } else {
        Box::new(Adapter {
            name: name.to_string(),
        })
    }
}

struct Predicate {
    name: String,
}

impl HostOwnedFunction for Predicate {
    fn call(&mut self, call: &mut OwnedHostCall<'_>) -> Result<CallOutcome, VmError> {
        let value = predicate(self.name.as_str(), call)?;
        Ok(CallOutcome::Return(CallReturn::one(value)))
    }
}

struct Adapter {
    name: String,
}

impl HostOwnedFunction for Adapter {
    fn call(&mut self, call: &mut OwnedHostCall<'_>) -> Result<CallOutcome, VmError> {
        let payload = dispatch(self.name.as_str(), call).map_err(carrier_fault)?;
        let raw = issue_owned(call, payload)?;
        Ok(CallOutcome::Return(CallReturn::one(Value::Int(raw))))
    }
}

struct Close;

impl HostOwnedFunction for Close {
    fn call(&mut self, call: &mut OwnedHostCall<'_>) -> Result<CallOutcome, VmError> {
        let raw = match call.args().first() {
            Some(Value::Int(raw)) => *raw,
            _ => {
                return Err(carrier_fault(
                    "lua value close argument is not a resource handle",
                ));
            }
        };
        take_raw(call, raw)?;
        Ok(CallOutcome::Return(CallReturn::one(Value::Null)))
    }
}

fn dispatch(name: &str, call: &mut OwnedHostCall<'_>) -> Result<Payload, String> {
    if name == NIL {
        return Ok(Payload::Nil);
    }
    if name == BOOL {
        return Ok(Payload::Bool(bool_arg(call, 0)?));
    }
    if name == NUMBER {
        return Ok(Payload::Number(float_arg(call, 0)?.to_bits()));
    }
    if name == BYTES {
        return Ok(Payload::Bytes(bytes_arg(call, 0)?));
    }
    if name == CLONE || name == NOT || name == UNM || name == LEN || name == BNOT || name == COERCE
    {
        let value = borrow_payload(call, 0)?;
        return match name {
            CLONE => {
                match &value {
                    Payload::Table { table, .. } => {
                        super::table_runtime::retain(call.vm(), *table)
                            .map_err(|error| error.to_string())?;
                    }
                    Payload::Closure { closure } => {
                        super::table_runtime::retain_closure(call.vm(), *closure)
                            .map_err(|error| error.to_string())?;
                    }
                    Payload::Userdata { userdata, .. } => {
                        super::table_runtime::retain_userdata(call.vm(), *userdata)
                            .map_err(|error| error.to_string())?;
                    }
                    _ => {}
                }
                Ok(value)
            }
            NOT => Ok(Payload::Bool(!truthy_payload(&value))),
            LEN => {
                if let Payload::Table { table, .. } = &value {
                    return super::table_runtime::length(call.vm(), *table)
                        .map_err(|error| error.to_string());
                }
                unary(name, &value)
            }
            COERCE => {
                let negated = unary(UNM, &value)?;
                unary(UNM, &negated)
            }
            _ => unary(name, &value),
        };
    }
    if name == TRUTHY || name == EQ || name == LT || name == LE {
        return Err("predicate host must not create a value shell".to_string());
    }
    let left = borrow_payload(call, 0)?;
    let right = borrow_payload(call, 1)?;
    binary(name, &left, &right)
}

pub(crate) fn predicate(name: &str, call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let value = if name == TRUTHY {
        let payload = borrow_payload(call, 0).map_err(carrier_fault)?;
        Value::Bool(truthy_payload(&payload))
    } else if name == IS_NIL {
        let payload = borrow_payload(call, 0).map_err(carrier_fault)?;
        Value::Bool(matches!(payload, Payload::Nil))
    } else if name == HOLDS {
        let index = borrow_payload(call, 0).map_err(carrier_fault)?;
        let limit = borrow_payload(call, 1).map_err(carrier_fault)?;
        let step = borrow_payload(call, 2).map_err(carrier_fault)?;
        let index = as_number(&index, "perform arithmetic on").map_err(carrier_fault)?;
        let limit = as_number(&limit, "perform arithmetic on").map_err(carrier_fault)?;
        let step = as_number(&step, "perform arithmetic on").map_err(carrier_fault)?;
        let holds = if step >= 0.0 {
            index <= limit
        } else {
            index >= limit
        };
        Value::Bool(holds)
    } else {
        let left = borrow_payload(call, 0).map_err(carrier_fault)?;
        let right = borrow_payload(call, 1).map_err(carrier_fault)?;
        Value::Bool(compare(name, &left, &right).map_err(carrier_fault)?)
    };
    Ok(value)
}

pub(crate) fn is_predicate(name: &str) -> bool {
    matches!(name, TRUTHY | EQ | LT | LE | IS_NIL | HOLDS)
}

fn unary(name: &str, value: &Payload) -> Result<Payload, String> {
    if name == LEN {
        let Payload::Bytes(bytes) = value else {
            return Err("attempt to get length of a non-string value".to_string());
        };
        return Ok(Payload::Number((bytes.len() as f64).to_bits()));
    }
    let number = as_number(value, "perform arithmetic on")?;
    let result = if name == UNM {
        -number
    } else if name == BNOT {
        bitwise_not(number)?
    } else {
        return Err(format!("unknown unary host {name}"));
    };
    Ok(Payload::Number(result.to_bits()))
}

fn binary(name: &str, left: &Payload, right: &Payload) -> Result<Payload, String> {
    if name == CONCAT {
        if !is_string_or_number(left) || !is_string_or_number(right) {
            return Err("attempt to concatenate a non-string value".to_string());
        }
        let mut bytes = string_bytes(left);
        bytes.extend(string_bytes(right));
        return Ok(Payload::Bytes(bytes));
    }
    let left_number = as_number(left, "perform arithmetic on")?;
    let right_number = as_number(right, "perform arithmetic on")?;
    let result = match name {
        ADD => left_number + right_number,
        SUB => left_number - right_number,
        MUL => left_number * right_number,
        DIV => left_number / right_number,
        MOD => lua_mod(left_number, right_number),
        POW => left_number.powf(right_number),
        BAND => bitwise(left_number, right_number, |a, b| a & b)?,
        BOR => bitwise(left_number, right_number, |a, b| a | b)?,
        BXOR => bitwise(left_number, right_number, |a, b| a ^ b)?,
        SHL => bitwise(left_number, right_number, |a, b| a.wrapping_shl(b as u32))?,
        SHR => bitwise(left_number, right_number, |a, b| {
            (a as u64).wrapping_shr(b as u32) as i64
        })?,
        SAR => bitwise(left_number, right_number, |a, b| a.wrapping_shr(b as u32))?,
        _ => return Err(format!("unknown binary host {name}")),
    };
    Ok(Payload::Number(result.to_bits()))
}

fn compare(name: &str, left: &Payload, right: &Payload) -> Result<bool, String> {
    if name == EQ {
        return Ok(eq_payload(left, right));
    }
    match (left, right) {
        (Payload::Number(left_bits), Payload::Number(right_bits)) => {
            let left_number = f64::from_bits(*left_bits);
            let right_number = f64::from_bits(*right_bits);
            Ok(if name == LE {
                left_number <= right_number
            } else {
                left_number < right_number
            })
        }
        (Payload::Bytes(left_bytes), Payload::Bytes(right_bytes)) => Ok(if name == LE {
            left_bytes <= right_bytes
        } else {
            left_bytes < right_bytes
        }),
        (Payload::Table { .. }, Payload::Table { .. }) => {
            Err("attempt to compare two table values".to_string())
        }
        (Payload::Closure { .. }, Payload::Closure { .. }) => {
            Err("attempt to compare two function values".to_string())
        }
        (Payload::Userdata { .. }, Payload::Userdata { .. }) => {
            Err("attempt to compare two userdata values".to_string())
        }
        _ => Err("attempt to compare incompatible values".to_string()),
    }
}

pub(crate) fn eval_binary(name: &str, left: &Payload, right: &Payload) -> Result<Payload, String> {
    binary(name, left, right)
}

pub(crate) fn eval_unary(name: &str, value: &Payload) -> Result<Payload, String> {
    unary(name, value)
}

pub(crate) fn eval_compare(name: &str, left: &Payload, right: &Payload) -> Result<bool, String> {
    compare(name, left, right)
}

pub(crate) fn is_guest_message(message: &str) -> bool {
    message.starts_with("attempt to ")
}

pub(crate) fn type_label(payload: &Payload) -> &'static str {
    match payload {
        Payload::Nil => "nil",
        Payload::Bool(_) => "boolean",
        Payload::Number(_) => "number",
        Payload::Bytes(_) => "string",
        Payload::Table { .. } => "table",
        Payload::Closure { .. } => "function",
        Payload::Userdata { .. } => "userdata",
    }
}

pub(crate) fn eq_payload(left: &Payload, right: &Payload) -> bool {
    match (left, right) {
        (Payload::Nil, Payload::Nil) => true,
        (Payload::Bool(left), Payload::Bool(right)) => left == right,
        (Payload::Number(left), Payload::Number(right)) => {
            f64::from_bits(*left) == f64::from_bits(*right)
        }
        (Payload::Bytes(left), Payload::Bytes(right)) => left == right,
        (Payload::Table { table: left, .. }, Payload::Table { table: right, .. }) => left == right,
        (Payload::Closure { closure: left }, Payload::Closure { closure: right }) => left == right,
        (
            Payload::Userdata { userdata: left, .. },
            Payload::Userdata {
                userdata: right, ..
            },
        ) => left == right,
        _ => false,
    }
}

fn as_number(value: &Payload, verb: &str) -> Result<f64, String> {
    match value {
        Payload::Number(bits) => Ok(f64::from_bits(*bits)),
        Payload::Bytes(bytes) => {
            let text = String::from_utf8_lossy(bytes);
            parse_runtime_number(&text).ok_or_else(|| format!("attempt to {verb} a string value"))
        }
        _ => Err(format!("attempt to {verb} a non-number value")),
    }
}

pub(crate) fn literal_number(token: &str) -> Option<f64> {
    parse_literal_number(token)
}

fn truthy_payload(value: &Payload) -> bool {
    !matches!(value, Payload::Nil | Payload::Bool(false))
}

fn is_string_or_number(value: &Payload) -> bool {
    matches!(value, Payload::Number(_) | Payload::Bytes(_))
}

fn string_bytes(value: &Payload) -> Vec<u8> {
    match value {
        Payload::Number(bits) => number_to_bytes(f64::from_bits(*bits)),
        Payload::Bytes(bytes) => bytes.clone(),
        _ => Vec::new(),
    }
}

pub(crate) fn number_to_bytes(value: f64) -> Vec<u8> {
    if value.is_nan() {
        return b"nan".to_vec();
    }
    if value == 0.0 && value.is_sign_negative() {
        return b"-0".to_vec();
    }
    format_g14(value).into_bytes()
}

fn lua_mod(left: f64, right: f64) -> f64 {
    if right == 0.0 {
        return f64::NAN;
    }
    left - (left / right).floor() * right
}

fn bitwise(left: f64, right: f64, op: impl Fn(i64, i64) -> i64) -> Result<f64, String> {
    let left = as_bits(left)?;
    let right = as_bits(right)?;
    Ok(op(left, right) as f64)
}

fn bitwise_not(number: f64) -> Result<f64, String> {
    Ok((!as_bits(number)?) as f64)
}

fn as_bits(number: f64) -> Result<i64, String> {
    if !number.is_finite() {
        return Err("attempt to perform bitwise operation on a non-finite number".to_string());
    }
    Ok(number as i64)
}

fn bool_arg(call: &OwnedHostCall<'_>, index: usize) -> Result<bool, String> {
    match call.args().get(index) {
        Some(Value::Bool(value)) => Ok(*value),
        _ => Err(format!("value carrier argument {index} is not a bool")),
    }
}

fn float_arg(call: &OwnedHostCall<'_>, index: usize) -> Result<f64, String> {
    match call.args().get(index) {
        Some(Value::Float(value)) => Ok(*value),
        _ => Err(format!("value carrier argument {index} is not a float")),
    }
}

fn bytes_arg(call: &OwnedHostCall<'_>, index: usize) -> Result<Vec<u8>, String> {
    match call.args().get(index) {
        Some(Value::Bytes(value)) => Ok(value.as_ref().clone()),
        _ => Err(format!("value carrier argument {index} is not bytes")),
    }
}

pub(crate) fn borrow_payload(
    call: &mut OwnedHostCall<'_>,
    index: usize,
) -> Result<Payload, String> {
    let raw = match call.args().get(index) {
        Some(Value::Int(raw)) => *raw as u64,
        _ => return Err(format!("value carrier argument {index} is not a handle")),
    };
    let handle = vm::ResourceHandle::from_raw(raw).map_err(|error| error.to_string())?;
    let host = call.vm().host_context();
    let borrowed = host
        .borrow_resource_with_key::<LuaValueCarrier>(handle, LuaValueCarrier::key_ref())
        .map_err(|error| error.to_string())?;
    Ok(borrowed.get().payload.clone())
}

fn carrier_fault(message: impl Into<String>) -> VmError {
    let message = message.into();
    if message.starts_with("attempt to ") {
        VmError::HostError(format!("lua guest: {message}"))
    } else {
        VmError::HostError(format!("lua value carrier: {message}"))
    }
}

unsafe extern "C" {
    fn snprintf(buffer: *mut i8, size: usize, format: *const i8, ...) -> i32;
}

fn format_g14(value: f64) -> String {
    let mut buffer = [0i8; 64];
    let format = b"%.14g\0";
    let wrote = unsafe {
        snprintf(
            buffer.as_mut_ptr(),
            buffer.len(),
            format.as_ptr() as *const i8,
            value,
        )
    };
    if wrote <= 0 || wrote as usize >= buffer.len() {
        return "nan".to_string();
    }
    buffer[..wrote as usize]
        .iter()
        .map(|byte| char::from(*byte as u8))
        .collect()
}

pub(crate) fn project_payload(payload: &Payload) -> Value {
    match payload {
        Payload::Nil => Value::Null,
        Payload::Bool(value) => Value::Bool(*value),
        Payload::Number(bits) => Value::Float(f64::from_bits(*bits)),
        Payload::Bytes(bytes) => Value::bytes(bytes.clone()),
        Payload::Table { token, .. } => Value::Int(*token),
        // A function has no public product shape. Callers that need the value
        // read the shell; projecting it as a number would invent a result.
        Payload::Closure { .. } => Value::Null,
        Payload::Userdata { token, .. } => Value::Int(*token),
    }
}

/// Scope-local ownership of live `lua.value` handles. Closed handles are
/// removed. This is not a second Lua heap and does not keep tombstones.
#[derive(Default)]
struct CarrierLedger {
    live: Vec<ResourceHandle>,
}

pub(crate) fn issue_shell(call: &mut OwnedHostCall<'_>, payload: Payload) -> Result<i64, VmError> {
    let created = call
        .vm()
        .host_context()
        .push_resource(LuaValueCarrier { payload })
        .map_err(|error| carrier_fault(error.to_string()))?;
    let handle = created.handle();
    let raw = handle.raw();
    if let Err(error) = note_issued(call, handle) {
        dispose_unnoted_shell(call, handle);
        return Err(error);
    }
    Ok(raw as i64)
}

/// Issues the shell, then either transfers the pending table hold to that shell
/// or undoes the hold once. The shell disposal on a ledger failure does not
/// release the hold; this function does that exactly once.
pub(crate) fn issue_owned(call: &mut OwnedHostCall<'_>, payload: Payload) -> Result<i64, VmError> {
    match issue_shell(call, payload) {
        Ok(raw) => {
            super::table_runtime::commit_pending(call.vm());
            Ok(raw)
        }
        Err(error) => {
            super::table_runtime::undo_pending(call.vm());
            Err(error)
        }
    }
}

fn dispose_unnoted_shell(call: &mut OwnedHostCall<'_>, handle: ResourceHandle) {
    let _ = call
        .vm()
        .host_context()
        .take_owned::<LuaValueCarrier>(handle);
}

fn note_issued(call: &mut OwnedHostCall<'_>, handle: ResourceHandle) -> Result<(), VmError> {
    let mut host = call.vm().host_context();
    let ledger = host
        .scope_state_or_insert_with(CarrierLedger::default)
        .map_err(|error| carrier_fault(error.to_string()))?;
    ledger.live.push(handle);
    Ok(())
}

fn note_closed(vm: &mut Vm, handle: ResourceHandle) {
    if let Some(ledger) = vm.host_context().scope_state_mut::<CarrierLedger>() {
        ledger.live.retain(|item| *item != handle);
    }
}

fn take_raw(call: &mut OwnedHostCall<'_>, raw: i64) -> Result<(), VmError> {
    if raw <= 0 {
        return Err(carrier_fault(
            "lua value close argument is not a positive token",
        ));
    }
    let handle =
        ResourceHandle::from_raw(raw as u64).map_err(|error| carrier_fault(error.to_string()))?;
    release_table_lease(call.vm(), handle)?;
    let taken = call
        .vm()
        .host_context()
        .take_owned::<LuaValueCarrier>(handle)
        .map_err(|error| carrier_fault(error.to_string()))?;
    drop(taken);
    note_closed(call.vm(), handle);
    Ok(())
}

enum ObjectHold {
    Table(super::super::heap::TableRef),
    Closure(super::super::heap::ClosureRef),
    Userdata(super::super::heap::UserdataRef),
}

fn release_table_lease(vm: &mut Vm, handle: ResourceHandle) -> Result<(), VmError> {
    let hold = vm
        .host_context()
        .borrow_resource_with_key::<LuaValueCarrier>(handle, LuaValueCarrier::key_ref())
        .ok()
        .and_then(|borrowed| match borrowed.get().payload {
            Payload::Table { table, .. } => Some(ObjectHold::Table(table)),
            Payload::Closure { closure } => Some(ObjectHold::Closure(closure)),
            Payload::Userdata { userdata, .. } => Some(ObjectHold::Userdata(userdata)),
            _ => None,
        });
    match hold {
        Some(ObjectHold::Table(table)) => super::table_runtime::release(vm, table)?,
        Some(ObjectHold::Closure(closure)) => super::table_runtime::release_closure(vm, closure)?,
        Some(ObjectHold::Userdata(userdata)) => {
            super::table_runtime::release_userdata(vm, userdata)?
        }
        None => {}
    }
    Ok(())
}

/// Closes a single issued `lua.value` shell, releasing any retained heap hold
/// and removing it from the carrier ledger.
pub(crate) fn close_raw_shell(vm: &mut Vm, raw: i64) {
    if raw <= 0 {
        return;
    }
    let Ok(handle) = ResourceHandle::from_raw(raw as u64) else {
        return;
    };
    let _ = release_table_lease(vm, handle);
    let _ = vm.host_context().take_owned::<LuaValueCarrier>(handle);
    note_closed(vm, handle);
}

/// Drops every shell this scope still owns. A take that already failed is
/// removed from the ledger so a later sweep does not retry it. Callers that
/// already have a guest or VM error must keep that error.
pub(crate) fn close_owned(vm: &mut Vm) {
    let handles = vm
        .host_context()
        .scope_state::<CarrierLedger>()
        .map(|ledger| ledger.live.clone())
        .unwrap_or_default();
    for handle in handles {
        let _ = release_table_lease(vm, handle);
        let _ = vm.host_context().take_owned::<LuaValueCarrier>(handle);
        note_closed(vm, handle);
    }
    super::table_runtime::release_frame(vm);
}

pub(crate) fn fault_class(error: &VmError) -> &'static str {
    match error {
        VmError::OutOfFuel { .. }
        | VmError::FuelOverflow
        | VmError::InvalidFuelCheckInterval(_) => "fuel",
        VmError::EpochDeadlineReached { .. } => "cancel",
        VmError::HostError(message) if message.starts_with("lua guest: ") => "guest",
        _ => "host",
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct TableIdentity {
    pub table: super::super::heap::TableRef,
    pub token: i64,
    pub generation: u32,
}

#[cfg(test)]
pub(crate) fn table_identity(vm: &mut Vm, raw: i64) -> Option<TableIdentity> {
    let handle = vm::ResourceHandle::from_raw(raw as u64).ok()?;
    let host = vm.host_context();
    let borrowed = host
        .borrow_resource_with_key::<LuaValueCarrier>(handle, &LuaValueCarrier::key())
        .ok()?;
    match &borrowed.get().payload {
        Payload::Table { table, token } => Some(TableIdentity {
            table: *table,
            token: *token,
            generation: table.generation(),
        }),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) fn closure_of(vm: &mut Vm, raw: i64) -> Option<super::super::heap::ClosureRef> {
    let handle = vm::ResourceHandle::from_raw(raw as u64).ok()?;
    let host = vm.host_context();
    let borrowed = host
        .borrow_resource_with_key::<LuaValueCarrier>(handle, &LuaValueCarrier::key())
        .ok()?;
    match &borrowed.get().payload {
        Payload::Closure { closure } => Some(*closure),
        _ => None,
    }
}
