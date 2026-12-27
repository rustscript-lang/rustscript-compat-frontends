//! Private hosts for the two sealed metatable field shapes.
//!
//! `__index` reads a raw named number. An own field wins. An absent field
//! follows a table-valued `__index` once and returns that stored number.
//! A missing metatable, a missing fallback field, or a function `__index`
//! does not invent a number and does not call a function.
//!
//! `__newindex` writes a raw named number. An own field is updated in place.
//! An absent field with a table-valued `__newindex` is written on that table,
//! not on the owner. A function `__newindex` is not called.
use vm::{
    CallOutcome, CallReturn, HostApiCatalog, HostOwnedFunction, HostTypeSchema, OwnedHostCall,
    Value, VmError,
};

use super::super::heap::{HeapError, LuaHeap, TableRef};
use super::{checked_heap, checked_table, fault, heap_fault};

pub(crate) const INDEX: &str = "lua_internal::index_named_number";
pub(crate) const NEWINDEX: &str = "lua_internal::newindex_named_number";

type Spec = (
    &'static str,
    Vec<(&'static str, HostTypeSchema)>,
    HostTypeSchema,
);

pub(crate) fn specs() -> [Spec; 2] {
    let table = || HostTypeSchema::Array(Box::new(HostTypeSchema::Unknown));
    [
        (
            INDEX,
            vec![("owner", table()), ("key", HostTypeSchema::String)],
            HostTypeSchema::Float,
        ),
        (
            NEWINDEX,
            vec![
                ("owner", table()),
                ("key", HostTypeSchema::String),
                ("value", HostTypeSchema::Float),
            ],
            HostTypeSchema::Null,
        ),
    ]
}

pub(crate) fn catalog() -> Result<HostApiCatalog, VmError> {
    super::index_meta_catalog()
}

#[derive(Clone, Copy)]
pub(super) enum Site {
    Index,
    Newindex,
}

pub(super) const OPERATIONS: [(Site, &str); 2] = [(Site::Index, INDEX), (Site::Newindex, NEWINDEX)];

pub(super) struct Adapter(pub(super) Site);

impl HostOwnedFunction for Adapter {
    fn call(&mut self, call: &mut OwnedHostCall<'_>) -> Result<CallOutcome, VmError> {
        let value = match self.0 {
            Site::Index => read_index(call)?,
            Site::Newindex => write_newindex(call)?,
        };
        Ok(CallOutcome::Return(CallReturn::one(value)))
    }
}

fn read_index(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let args = call.args().to_vec();
    let [owner, Value::String(key)] = args.as_slice() else {
        return Err(fault("index read arguments"));
    };
    let host = call.vm().host_context();
    let heap = checked_heap(&host)?;
    let table = checked_table(heap, owner, "index owner is not a live Lua table")?;
    let value = lookup_named_number(heap, table, key)?;
    match value {
        Value::Float(number) if number.is_finite() => Ok(Value::Float(number)),
        Value::Null => Err(fault("index read is nil")),
        _ => Err(fault("index read is not a stored number")),
    }
}

fn lookup_named_number(heap: &LuaHeap, owner: TableRef, key: &str) -> Result<Value, VmError> {
    match heap.named_value(owner, key).map_err(heap_fault)? {
        Value::Float(number) => return Ok(Value::Float(number)),
        Value::Null => {}
        _ => return Err(fault("own field is not a number")),
    }
    let Some(metatable) = heap.metatable(owner).map_err(heap_fault)? else {
        return Ok(Value::Null);
    };
    let fallback = match heap.named_edge(metatable, "__index") {
        Ok(Some(fallback)) => fallback,
        Ok(None) => return Ok(Value::Null),
        Err(HeapError::WrongKind) => {
            return Err(fault("function __index is not admitted"));
        }
        Err(error) => return Err(heap_fault(error)),
    };
    match heap.named_value(fallback, key).map_err(heap_fault)? {
        Value::Float(number) => Ok(Value::Float(number)),
        Value::Null => Ok(Value::Null),
        _ => Err(fault("index fallback is not a number")),
    }
}

fn write_newindex(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let args = call.args().to_vec();
    let [owner, Value::String(key), Value::Float(number)] = args.as_slice() else {
        return Err(fault("newindex write arguments"));
    };
    if !number.is_finite() {
        return Err(fault("newindex write requires a finite number"));
    }
    let key = key.clone();
    let number = *number;
    let owner = owner.clone();
    let mut host = call.vm().host_context();
    let target = {
        let heap = checked_heap(&host)?;
        let owner_table = checked_table(heap, &owner, "newindex owner is not a live Lua table")?;
        newindex_target(heap, owner_table, &key)?
    };
    super::super::heap::with_heap(&mut host, |heap| {
        heap.set_named_scalar(target, &key, Value::Float(number))
    })
    .map_err(heap_fault)?;
    Ok(Value::Null)
}

fn newindex_target(heap: &LuaHeap, owner: TableRef, key: &str) -> Result<TableRef, VmError> {
    match heap.named_value(owner, key).map_err(heap_fault)? {
        Value::Null => {}
        _ => return Ok(owner),
    }
    let Some(metatable) = heap.metatable(owner).map_err(heap_fault)? else {
        return Ok(owner);
    };
    match heap.named_edge(metatable, "__newindex") {
        Ok(Some(store)) => Ok(store),
        Ok(None) => Ok(owner),
        Err(HeapError::WrongKind) => Err(fault("function __newindex is not admitted")),
        Err(error) => Err(heap_fault(error)),
    }
}
