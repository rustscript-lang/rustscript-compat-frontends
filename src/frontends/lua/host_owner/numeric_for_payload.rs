//! Private exact imports for already-coerced numeric-for control values.
use std::sync::OnceLock;

use vm::{
    CallOutcome, CallReturn, HostApiBuilder, HostApiCatalog, HostFunctionRegistry,
    HostFunctionSchema, HostImportSchema, HostOwnedFunction, HostParamPassing, HostParamSchema,
    HostTypeSchema, OwnedHostCall, ResourceHandle, ResourceTypeSchema, Value, VmError,
};

use super::value_carrier::{self, LuaValueCarrier, Payload};

pub(crate) const ADMITTED: &str = "lua_internal::numeric_for_payload_admitted";
pub(crate) const READ: &str = "lua_internal::read_number_payload";

pub(crate) fn catalog() -> Result<&'static HostApiCatalog, VmError> {
    // Every import carries its entire catalog's fingerprint. Do not append
    // either operation to a preexisting catalog, even if unused by old code.
    static CATALOG: OnceLock<Result<HostApiCatalog, String>> = OnceLock::new();
    CATALOG
        .get_or_init(|| {
            let mut builder = HostApiBuilder::new();
            builder.resource(ResourceTypeSchema::new(LuaValueCarrier::key(), "Lua value"));
            let borrowed = |name: &str| {
                HostParamSchema::with_passing(
                    name,
                    value_carrier::resource_schema(),
                    HostParamPassing::Borrow,
                )
            };
            builder.function(HostFunctionSchema::with_return(
                ADMITTED,
                vec![borrowed("index"), borrowed("limit"), borrowed("step")],
                HostTypeSchema::Bool,
            ));
            builder.function(HostFunctionSchema::with_return(
                READ,
                vec![borrowed("value")],
                HostTypeSchema::Float,
            ));
            builder.build().map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(|message| super::fault(message.clone()))
}

pub(super) fn register(registry: &mut HostFunctionRegistry) -> Result<(), VmError> {
    let catalog = catalog()?;
    for (name, arity, adapter) in [(ADMITTED, 3, Adapter::Admitted), (READ, 1, Adapter::Read)] {
        let function = catalog
            .function(name)
            .ok_or_else(|| super::fault("missing numeric-for payload schema"))?;
        let schema = HostImportSchema::from_function(catalog, function);
        registry.register_exact_owned(name, arity, schema, move |_| Box::new(adapter))?;
        registry.authorize_registered_builtin_import(name);
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Adapter {
    Admitted,
    Read,
}

impl HostOwnedFunction for Adapter {
    fn call(&mut self, call: &mut OwnedHostCall<'_>) -> Result<CallOutcome, VmError> {
        let first = number(call, 0)?;
        let result = match self {
            Self::Read => Value::Float(first),
            Self::Admitted => {
                // Validate all arguments even if the first is non-finite.
                let limit = number(call, 1)?;
                let step = number(call, 2)?;
                Value::Bool(
                    first.is_finite() && limit.is_finite() && step.is_finite() && step != 0.0,
                )
            }
        };
        Ok(CallOutcome::Return(CallReturn::one(result)))
    }
}

fn number(call: &mut OwnedHostCall<'_>, index: usize) -> Result<f64, VmError> {
    let Some(Value::Int(raw)) = call.args().get(index) else {
        return Err(super::fault("numeric-for payload argument is not a handle"));
    };
    let handle =
        ResourceHandle::from_raw(*raw as u64).map_err(|error| super::fault(error.to_string()))?;
    let host = call.vm().host_context();
    let borrowed = host
        .borrow_resource_with_key::<LuaValueCarrier>(handle, LuaValueCarrier::key_ref())
        .map_err(|error| super::fault(error.to_string()))?;
    match borrowed.get().payload() {
        Payload::Number(bits) => Ok(f64::from_bits(*bits)),
        _ => Err(super::fault("numeric-for payload is not a Number")),
    }
}
