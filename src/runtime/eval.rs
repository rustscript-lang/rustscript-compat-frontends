//! Same-VM indirect `eval` host bridge (`compat_eval::eval_indirect`).
//!
//! The frontend compiles the source text as a *fragment* of the running VM
//! program, appends it through the Core append seam, and runs the synthetic
//! entry on the same VM. The realm is not rebuilt: the fragment mode lowering
//! suppresses realm construction, so the fragment executes on the enclosing
//! realm's carrier and root-frame discipline.
//!
//! The adapter is a hand-written `HostBindingKind::Static` descriptor on
//! purpose: the `#[pd_host_function]` macro cannot express the detached
//! `&mut Vm` binding class that Core admits for fragment re-entry
//! (`StaticStack` is refused while `host_borrow_depth > 0`).
//!
//! The completion channel is the realm's own private `Completion` record.
//! A normal fragment value is wrapped as a return completion; a realm
//! fragment's tail is already the completion record (fragment lowering
//! publishes it instead of converting an uncaught throw into
//! `typescript::throw_error`). Compile/append failure becomes
//! `syntax_error` (= 9), which the guest adapter maps to the realm's
//! `SyntaxError` when it was already demanded, else its `TypeError`.

use std::sync::Arc;

use vm::host_extension::{guest_resource_effects, HostResourceTypeMeta};
use vm::{
    CallOutcome, CallReturn, CompileSourceFileOptions, FragmentError, HostAdapterDescriptor,
    HostBindingDescriptor, HostBindingKind, HostFunctionDescriptor, HostFunctionSchema,
    HostModuleDescriptor, HostParamSchema, HostTypeSchema, Value, Vm, VmResult,
};

use crate::javascript::{javascript_es5_fragment_compile_options, javascript_es5_fragment_flavor};

pub const EVAL_INDIRECT_FUNCTION: &str = "compat_eval::eval_indirect";
pub const REALM_CARRIER_FUNCTION: &str = "compat_eval::realm_carrier";
pub const BIND_REALM_FUNCTION: &str = "compat_eval::bind_realm";
pub const CARRIER_RESOURCE: &str = "compat.number_array";

/// Completion kinds mirrored from the realm's private record.
pub const COMPLETION_NORMAL: i64 = 0;
pub const COMPLETION_RETURN: i64 = 1;
pub const COMPLETION_THROW: i64 = 2;
/// Not a JS completion kind: the fragment never ran (compile/append refusal).
pub const COMPLETION_COMPILE_FAILURE: i64 = 9;

fn eval_indirect_schema() -> HostFunctionSchema {
    HostFunctionSchema::with_return(
        EVAL_INDIRECT_FUNCTION,
        vec![HostParamSchema::value("source", HostTypeSchema::String)],
        HostTypeSchema::Unknown,
    )
    .with_description("Compiles and runs source text on the current VM realm")
}

fn realm_carrier_schema() -> HostFunctionSchema {
    HostFunctionSchema::with_return(REALM_CARRIER_FUNCTION, Vec::new(), HostTypeSchema::Unknown)
        .with_description("Carrier record of the enclosing realm")
}

fn bind_realm_schema() -> HostFunctionSchema {
    HostFunctionSchema::with_return(
        BIND_REALM_FUNCTION,
        vec![HostParamSchema::value("carrier", HostTypeSchema::Unknown)],
        HostTypeSchema::Null,
    )
    .with_description("Records the enclosing realm carrier for later eval fragments")
}

/// Per-VM eval realm binding captured by `bind_realm`: the enclosing realm's
/// `__CompatRefCarrier` record (a guest map sharing one dispatcher/backing).
#[derive(Clone, Debug)]
pub struct EvalRealmBinding {
    carrier: Value,
}

impl EvalRealmBinding {
    pub fn carrier(&self) -> Value {
        self.carrier.clone()
    }
}

fn eval_indirect_descriptor() -> HostFunctionDescriptor {
    let schema = eval_indirect_schema();
    let effects = guest_resource_effects(&schema);
    HostFunctionDescriptor {
        schema,
        binding: HostBindingDescriptor {
            kind: HostBindingKind::Static,
        },
        adapter: HostAdapterDescriptor::Static(eval_indirect),
        effects,
        resource_types: Vec::new(),
    }
}

fn realm_carrier_descriptor() -> HostFunctionDescriptor {
    let schema = realm_carrier_schema();
    let effects = guest_resource_effects(&schema);
    HostFunctionDescriptor {
        schema,
        binding: HostBindingDescriptor {
            kind: HostBindingKind::Static,
        },
        adapter: HostAdapterDescriptor::Static(realm_carrier),
        effects,
        resource_types: Vec::new(),
    }
}

fn bind_realm_descriptor() -> HostFunctionDescriptor {
    let schema = bind_realm_schema();
    let effects = guest_resource_effects(&schema);
    HostFunctionDescriptor {
        schema,
        binding: HostBindingDescriptor {
            kind: HostBindingKind::Static,
        },
        adapter: HostAdapterDescriptor::Static(bind_realm),
        effects,
        resource_types: Vec::new(),
    }
}

const EVAL_FUNCTIONS: &[fn() -> HostFunctionDescriptor] = &[
    eval_indirect_descriptor,
    realm_carrier_descriptor,
    bind_realm_descriptor,
];

/// `compat_eval` host module: the same-VM fragment eval seam.
pub fn eval_host_module() -> HostModuleDescriptor {
    const RESOURCES: &[fn() -> HostResourceTypeMeta] = &[];
    HostModuleDescriptor {
        name: "compat_eval",
        functions: EVAL_FUNCTIONS,
        resources: RESOURCES,
    }
}

/// Copy `base` and add the `compat_eval` signatures.
pub fn extend_catalog(base: &vm::HostApiCatalog) -> Arc<vm::HostApiCatalog> {
    let mut builder = vm::HostApiCatalog::builder();
    for resource in base.resources() {
        builder.resource(resource.clone());
    }
    for schema in base.structs() {
        builder.named_struct(schema.clone());
    }
    for function in base.functions() {
        builder.function(function.clone());
    }
    for factory in EVAL_FUNCTIONS {
        builder.function((*factory)().schema);
    }
    Arc::new(
        builder
            .build()
            .expect("ES5 eval module extends a valid catalog"),
    )
}

/// Compile options for one eval fragment: the fragment plugin plus the
/// host surface the fragment helper layer imports.
pub fn fragment_compile_options() -> CompileSourceFileOptions {
    let catalog = extend_catalog(&crate::runtime::cli::reference_array_cli_effective_catalog());
    javascript_es5_fragment_compile_options().with_host_api_catalog(catalog)
}

fn map_field(key: &str) -> Value {
    Value::string(key.to_owned())
}

fn undefined_record() -> Value {
    Value::map(vec![
        (map_field("tag"), Value::Int(0)),
        (map_field("number"), Value::Float(0.0)),
        (map_field("flag"), Value::Bool(false)),
        (map_field("ref_slot"), Value::Int(0)),
        (map_field("generation"), Value::Int(0)),
    ])
}

fn completion_record(kind: i64, value: Value, has_value: bool) -> Value {
    Value::map(vec![
        (map_field("kind"), Value::Int(kind)),
        (map_field("value"), value),
        (map_field("has_value"), Value::Bool(has_value)),
        (map_field("target"), Value::Int(0)),
    ])
}

fn compile_failure_record() -> Value {
    completion_record(COMPLETION_COMPILE_FAILURE, undefined_record(), false)
}

/// A fragment tail that is already the realm's completion record is passed
/// through unchanged; every other value is a normal return completion.
fn completion_of(value: Value) -> Value {
    let already_completion = matches!(&value, Value::Map(fields)
        if fields.get(&map_field("kind")).is_some_and(|kind| {
                matches!(kind, Value::Int(
                    COMPLETION_NORMAL | COMPLETION_RETURN | COMPLETION_THROW
                ))
            })
            && fields.get(&map_field("value")).is_some()
            && fields.get(&map_field("has_value")).is_some());
    if already_completion {
        return value;
    }
    completion_record(COMPLETION_RETURN, value, true)
}

fn eval_indirect(vm: &mut Vm, args: &[Value]) -> VmResult<CallOutcome> {
    let Some(source) = args.first().and_then(|value| match value {
        Value::String(text) => Some(text.clone()),
        _ => None,
    }) else {
        return Err(vm::VmError::HostError(
            "compat_eval::eval_indirect requires one string actual".to_owned(),
        ));
    };
    let options = fragment_compile_options();
    let entry = match vm.append_source_fragment(
        &source,
        javascript_es5_fragment_flavor(),
        &options,
        Some("eval"),
    ) {
        Ok(entry) => entry,
        Err(FragmentError::Compile(_)) | Err(FragmentError::Append(_)) => {
            return Ok(CallOutcome::Return(CallReturn::one(compile_failure_record())));
        }
        Err(FragmentError::Frame(error)) => return Err(error),
    };
    let value = match vm.call_fragment_entry(entry.prototype_id, &[]) {
        Ok(value) => value,
        Err(error) => {
            return Err(error);
        }
    };
    Ok(CallOutcome::Return(CallReturn::one(completion_of(value))))
}

fn realm_carrier(vm: &mut Vm, _args: &[Value]) -> VmResult<CallOutcome> {
    let carrier = {
        let context = vm.host_context();
        context
            .module_state::<EvalRealmBinding>()
            .map(EvalRealmBinding::carrier)
    }
    .ok_or_else(|| vm::VmError::HostError("compat eval realm is not bound on this VM".to_owned()))?;
    Ok(CallOutcome::Return(CallReturn::one(carrier)))
}

fn bind_realm(vm: &mut Vm, args: &[Value]) -> VmResult<CallOutcome> {
    let Some(carrier) = args.first().cloned() else {
        return Err(vm::VmError::HostError(
            "compat_eval::bind_realm requires the realm carrier".to_owned(),
        ));
    };
    vm.host_context()
        .set_module_state(EvalRealmBinding { carrier });
    Ok(CallOutcome::Return(CallReturn::one(Value::Null)))
}

/// Install the eval realm binding consumed by `realm_carrier`.
///
/// The guest adapter refreshes it with `bind_realm` before each eval call so
/// a VM that hosts more than one realm never reads a stale carrier.
pub fn install_eval_realm(machine: &mut Vm, carrier: Value) {
    machine
        .host_context()
        .set_module_state(EvalRealmBinding { carrier });
}
