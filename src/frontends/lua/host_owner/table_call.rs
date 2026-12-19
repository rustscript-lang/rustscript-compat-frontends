//! Private hosts for one sealed table `__call`.
//!
//! The closure is stored as the metatable's raw `__call` and read back from
//! the receiver's own current metatable. This is not a general metamethod
//! writer and does not follow `__index`.
use std::sync::Arc;

use vm::{
    CallOutcome, CallReturn, CallableKind, HostApiBuilder, HostApiCatalog, HostFunctionSchema,
    HostOwnedFunction, HostParamSchema, HostTypeSchema, OwnedHostCall, Value, VmError,
};

use super::{checked_heap, checked_table, fault, heap_fault};

pub(crate) const INSTALL: &str = "lua_internal::install_raw_call";
pub(crate) const READ: &str = "lua_internal::read_metatable_raw_call";

type Spec = (
    &'static str,
    Vec<(&'static str, HostTypeSchema)>,
    HostTypeSchema,
);

pub(crate) fn call_type() -> HostTypeSchema {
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
            vec![("owner", table()), ("method", call_type())],
            HostTypeSchema::Null,
        ),
        (READ, vec![("owner", table())], call_type()),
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
    builder.build().map_err(|error| fault(error.to_string()))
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

fn install(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let [owner, Value::Callable(method)] = call.args() else {
        return Err(fault("raw call install arguments"));
    };
    if method.kind != CallableKind::Closure {
        return Err(fault("raw call install requires a closure"));
    }
    let (owner, method) = (owner.clone(), Arc::clone(method));
    let mut host = call.vm().host_context();
    let table = {
        let heap = checked_heap(&host)?;
        checked_table(heap, &owner, "raw call owner is not a live Lua table")?
    };
    super::super::heap::with_heap(&mut host, |heap| heap.install_raw_call(table, method))
        .map_err(heap_fault)?;
    Ok(Value::Null)
}

fn read(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let [owner] = call.args() else {
        return Err(fault("raw call read arguments"));
    };
    let owner = owner.clone();
    let host = call.vm().host_context();
    let heap = checked_heap(&host)?;
    let table = checked_table(heap, &owner, "raw call receiver is not a live Lua table")?;
    let callable = heap
        .read_metatable_raw_call(table)
        .map_err(heap_fault)?;
    Ok(Value::Callable(callable))
}
