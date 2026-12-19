//! Private hosts for the sealed colon-method shape.
//!
//! The method is stored as a named closure edge and read back as that same
//! callable. This is not a metatable protocol and does not dispatch `__call`.
use std::sync::Arc;

use vm::{
    CallOutcome, CallReturn, CallableKind, HostApiBuilder, HostApiCatalog,
    HostFunctionSchema, HostOwnedFunction, HostParamSchema, HostTypeSchema, OwnedHostCall, Value,
    VmError,
};

use super::{checked_heap, checked_table, fault, heap_fault};

pub(crate) const INSTALL: &str = "lua_internal::install_named_method";
pub(crate) const READ: &str = "lua_internal::read_named_method";

type Spec = (
    &'static str,
    Vec<(&'static str, HostTypeSchema)>,
    HostTypeSchema,
);

pub(crate) fn method_type() -> HostTypeSchema {
    HostTypeSchema::Callable {
        params: vec![
            HostTypeSchema::Array(Box::new(HostTypeSchema::Unknown)),
            HostTypeSchema::Float,
        ],
        result: Box::new(HostTypeSchema::Float),
    }
}

pub(crate) fn specs() -> [Spec; 2] {
    let table = || HostTypeSchema::Array(Box::new(HostTypeSchema::Unknown));
    [
        (
            INSTALL,
            vec![
                ("owner", table()),
                ("key", HostTypeSchema::String),
                ("method", method_type()),
            ],
            HostTypeSchema::Null,
        ),
        (
            READ,
            vec![("owner", table()), ("key", HostTypeSchema::String)],
            method_type(),
        ),
    ]
}

pub(crate) fn catalog() -> Result<HostApiCatalog, VmError> {
    let mut builder = HostApiBuilder::new();
    for (name, params, result) in specs() {
        builder.function(HostFunctionSchema::with_return(
            name,
            params
                .into_iter()
                .map(|(name, ty)| HostParamSchema::value(name, ty))
                .collect(),
            result,
        ));
    }
    builder
        .build()
        .map_err(|error| fault(error.to_string()))
}

#[derive(Clone, Copy)]
pub(super) enum Site {
    Install,
    Read,
}

pub(super) const OPERATIONS: [(Site, &str); 2] = [(Site::Install, INSTALL), (Site::Read, READ)];

pub(super) struct Adapter(pub(super) Site);

impl HostOwnedFunction for Adapter {
    fn call(&mut self, call: &mut OwnedHostCall<'_>) -> Result<CallOutcome, VmError> {
        let value = match self.0 {
            Site::Install => install(call)?,
            Site::Read => read(call)?,
        };
        Ok(CallOutcome::Return(CallReturn::one(value)))
    }
}

fn method_key(value: &Value) -> Result<&str, VmError> {
    let Value::String(name) = value else {
        return Err(fault("method key must be a string"));
    };
    if name.is_empty() || name.starts_with("__") {
        return Err(fault("method key is not an ordinary field"));
    }
    Ok(name)
}

fn install(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let [owner, key, Value::Callable(method)] = call.args() else {
        return Err(fault("method install arguments"));
    };
    let name = method_key(key)?.to_string();
    if method.kind != CallableKind::Closure {
        return Err(fault("method install requires a closure"));
    }
    let (owner, method) = (owner.clone(), Arc::clone(method));
    let mut host = call.vm().host_context();
    let table = {
        let heap = checked_heap(&host)?;
        checked_table(heap, &owner, "method owner is not a live Lua table")?
    };
    super::super::heap::with_heap(&mut host, |heap| {
        heap.install_named_method(table, &name, method)
    })
    .map_err(heap_fault)?;
    Ok(Value::Null)
}

fn read(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let [owner, key] = call.args() else {
        return Err(fault("method read arguments"));
    };
    let name = method_key(key)?;
    let (owner, name) = (owner.clone(), name.to_string());
    let host = call.vm().host_context();
    let heap = checked_heap(&host)?;
    let table = checked_table(heap, &owner, "method owner is not a live Lua table")?;
    let (_, callable) = heap
        .read_table_field_callable(table, &name)
        .map_err(heap_fault)?;
    Ok(Value::Callable(callable))
}
