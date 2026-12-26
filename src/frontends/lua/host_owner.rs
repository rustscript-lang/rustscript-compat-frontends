//! Owns the compiler-private Lua table host catalog and its per-VM heap.
//! Core owns the registry and the bind; this module only appends the exact
//! adapters and installs their execution-scope state.

#[path = "host_owner/closure_capture_gc.rs"]
pub(crate) mod closure_capture_gc;
#[path = "gc_numeric_string.rs"]
mod gc_numeric_string;
#[path = "host_owner/nested_table_field_chain.rs"]
pub(crate) mod nested_table_field_chain;
use nested_table_field_chain::detached_inner_capture;
#[cfg(test)]
#[path = "host_owner/call_final_acceptance.rs"]
mod call_final_acceptance;
#[path = "host_owner/call_runtime.rs"]
pub(crate) mod call_runtime;
#[cfg(test)]
#[path = "host_owner/gc_production_tests.rs"]
mod gc_production_tests;
#[path = "host_owner/index_meta.rs"]
pub(crate) mod index_meta;
#[path = "host_owner/method_call.rs"]
pub(crate) mod method_call;
#[path = "host_owner/mutable_number_upvalue.rs"]
pub(crate) mod mutable_number_upvalue;
#[path = "host_owner/numeric_for_payload.rs"]
pub(crate) mod numeric_for_payload;
#[path = "host_owner/shared_upvalue_gc.rs"]
pub(crate) mod shared_upvalue_gc;
#[path = "host_owner/stdlib_runtime.rs"]
pub(crate) mod stdlib_runtime;
#[path = "host_owner/table_call.rs"]
pub(crate) mod table_call;
#[path = "host_owner/table_field_callable.rs"]
pub(crate) mod table_field_callable;
#[path = "host_owner/table_iteration.rs"]
pub(crate) mod table_iteration;
#[path = "host_owner/table_length.rs"]
pub(crate) mod table_length;
#[path = "host_owner/table_runtime.rs"]
pub(crate) mod table_runtime;
#[path = "host_owner/value_carrier.rs"]
pub(crate) mod value_carrier;

pub(crate) use gc_numeric_string::parse_gc_numeric_string;

use super::heap;
use heap::{GuestClass, HeapError, HeapLimits, LuaHeap, TableRef, UserdataRef};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use vm::{
    CallOutcome, CallReturn, CallableKind, CallableTarget, CallableValue, Debugger, HostApiBuilder,
    HostApiCatalog, HostContext, HostFunctionRegistry, HostFunctionSchema, HostImportSchema,
    HostOwnedFunction, HostParamSchema, HostTypeSchema, OpCode, OwnedHostCall, ResourceHandle,
    ResourceTypeSchema, TypeSchema, Value, Vm, VmError, VmStatus,
};

pub(crate) const ROOT_LIMIT: u32 = 16;
pub(crate) const USERDATA_LOCAL_LIMIT: u32 = 80;

/// Selected for the VM before execution, never via source text.
#[derive(Clone, Copy)]
pub enum Collection {
    Enabled,
    Disabled,
}

impl Collection {
    /// Execute or resume an already bound Compat VM. The selected collection
    /// mode remains the one installed on the VM (or its lazy default).
    ///
    /// Embedders must use this boundary, rather than calling Core directly,
    /// for sealed Lua finalizers to be unwound on errors and invoke-only Halt,
    /// and for metered scalar numeric-for execution to resume at VM instructions.
    pub fn run_vm(vm: &mut Vm, debugger: Option<&mut Debugger>) -> Result<VmStatus, VmError> {
        let outcome = match debugger {
            Some(debugger) => vm.run_with_debugger(debugger),
            // Core's native interrupt check at a LoopBack can yield without
            // materializing the carried scalar locals. A refuel then re-enters
            // with the same values. Use Core's instruction interpreter entry
            // for metered programs with this lowering. Restore the caller's
            // settings afterward; Core discards traces on a config change.
            None if vm.jit_config().enabled
                && (vm.get_fuel().is_some() || vm.epoch_deadline().is_some())
                && vm
                    .program()
                    .imports
                    .iter()
                    .any(|import| import.name == numeric_for_payload::ADMITTED) =>
            {
                let config = *vm.jit_config();
                vm.set_jit_config(vm::JitConfig {
                    enabled: false,
                    ..config
                });
                let result = vm.run();
                vm.set_jit_config(config);
                result
            }
            None => vm.run(),
        };
        if matches!(outcome, Err(_) | Ok(VmStatus::Halted)) {
            heap::scheduler_restore_finalizer(&mut vm.host_context());
            if let Some(state) = vm.host_context().scope_state_mut::<RuntimeState>() {
                state.capture.retire();
                state.shared_capture.retire();
                state.table_field.retire();
                state.nested_table_chain.retire();
                state.detached_inner_capture.retire();
                state.mutable_number_upvalue.retire();
            }
            if outcome.is_err() {
                value_carrier::close_owned(vm);
            }
            call_runtime::close_open(vm);
        }
        outcome
    }

    /// Strict Lua product projection. A halted chunk leaves one `lua.completion`
    /// transport; an Ok completion expands to the exact guest list, including
    /// zero values. A stack of live `lua.value` carriers is still projected for
    /// the existing carrier checks. Raw integers, foreign resources, closed
    /// handles, and handles from another arena are rejected. Callers that need
    /// the original stack use `vm.stack()`. Projection borrows and does not
    /// consume the transport.
    pub fn product_values(vm: &mut Vm) -> Result<Vec<Value>, VmError> {
        let stack = vm.stack().to_vec();
        if stack.len() == 1 {
            if let Some(payloads) = call_runtime::expand_root(vm, &stack[0])? {
                return payloads
                    .iter()
                    .map(|payload| Ok(value_carrier::project_payload(payload)))
                    .collect();
            }
        }
        stack
            .iter()
            .map(|value| project_product_value(vm, value))
            .collect()
    }

    /// Separates a Lua guest fault from host, fuel, and cancellation failures.
    pub fn fault_class(error: &VmError) -> &'static str {
        value_carrier::fault_class(error)
    }

    /// Explicit Lua VM close lifecycle, distinct from normal `VmStatus::Halted`,
    /// `Arc` drop, and `reset_for_reuse`.
    ///
    /// Runs every remaining live unfinalized userdata `__gc` callback on the
    /// same halted VM via Core's `Vm::invoke_callable` in LIFO order, records
    /// callback errors without aborting remaining finalizers, retires host
    /// carriers/transports/roots, and shuts down the VM so all Core tokens are
    /// invalidated.
    pub fn close_vm(vm: &mut Vm) -> Result<(), VmError> {
        Self::close_vm_with_error_log(vm).map(|_| ())
    }

    pub(crate) fn close_vm_with_error_log(
        vm: &mut Vm,
    ) -> Result<Vec<call_runtime::DetachedFinalizerError>, VmError> {
        Self::close_vm_with_error_diagnostics(vm).map(|drain| drain.records)
    }

    pub(crate) fn close_vm_with_error_diagnostics(
        vm: &mut Vm,
    ) -> Result<call_runtime::DetachedFinalizerErrorDrain, VmError> {
        call_runtime::require_quiescent_for_close(vm)?;
        call_runtime::close_vm_finalizers(vm)?;
        let drained = call_runtime::drain_finalizer_error_diagnostics(vm);
        value_carrier::close_owned(vm);
        call_runtime::close_open(vm);
        vm.shutdown();
        Ok(drained)
    }
}

/// Immutable catalog shared by strict planning and exact runtime registration.
pub(crate) fn catalog() -> Result<Arc<HostApiCatalog>, VmError> {
    static CATALOG: OnceLock<Result<Arc<HostApiCatalog>, String>> = OnceLock::new();
    CATALOG
        .get_or_init(build_catalog)
        .as_ref()
        .map(Arc::clone)
        .map_err(|message| fault(message.clone()))
}

fn build_catalog() -> Result<Arc<HostApiCatalog>, String> {
    let mut builder = HostApiBuilder::new();
    builder.resource(ResourceTypeSchema::new(
        heap::LuaTableResource::key(),
        "Lua table",
    ));
    builder.resource(ResourceTypeSchema::new(
        heap::LuaUserdataResource::key(),
        "Lua userdata",
    ));
    for op in Op::ALL {
        builder.function(op.schema());
    }
    builder
        .build()
        .map(Arc::new)
        .map_err(|error| error.to_string())
}

pub(crate) const FINALIZER_READ: &str = "lua_internal::read_retained_finalizer_userdata";
pub(crate) const FINALIZER_FRESH_ALLOC: &str = "lua_internal::alloc_fresh_finalizer_userdata";
pub(crate) const FINALIZER_FRESH_CLEAR: &str = "lua_internal::clear_retained_finalizer_edge";
pub(crate) const FINALIZER_FRESH_SELECT: &str = "lua_internal::select_fresh_finalizer";

pub(crate) fn finalizer_fresh_catalog() -> Result<Arc<HostApiCatalog>, VmError> {
    static CATALOG: OnceLock<Result<Arc<HostApiCatalog>, String>> = OnceLock::new();
    CATALOG
        .get_or_init(|| {
            let mut builder = HostApiBuilder::new();
            builder.resource(ResourceTypeSchema::new(
                heap::LuaUserdataResource::key(),
                "Lua userdata",
            ));
            for op in [
                Op::AllocFreshFinalizerUserdata,
                Op::ClearRetainedFinalizerEdge,
                Op::SelectFreshFinalizer,
            ] {
                builder.function(op.schema());
            }
            builder.build().map(Arc::new).map_err(|e| e.to_string())
        })
        .as_ref()
        .map(Arc::clone)
        .map_err(|message| fault(message.clone()))
}

pub(crate) fn finalizer_read_result() -> HostTypeSchema {
    HostTypeSchema::Optional(Box::new(HostTypeSchema::Resource(
        heap::LuaUserdataResource::key(),
    )))
}

// Keep the established catalog (including its fingerprint) unchanged.
pub(crate) fn finalizer_read_catalog() -> Result<Arc<HostApiCatalog>, VmError> {
    static CATALOG: OnceLock<Result<Arc<HostApiCatalog>, String>> = OnceLock::new();
    CATALOG
        .get_or_init(|| {
            let mut builder = HostApiBuilder::new();
            builder.resource(ResourceTypeSchema::new(
                heap::LuaUserdataResource::key(),
                "Lua userdata",
            ));
            builder.function(Op::ReadRetainedFinalizerUserdata.schema());
            builder.build().map(Arc::new).map_err(|e| e.to_string())
        })
        .as_ref()
        .map(Arc::clone)
        .map_err(|message| fault(message.clone()))
}

/// Keep construction in the owner, while the dedicated schema stays isolated.
fn build_table_field_catalog() -> Result<HostApiCatalog, VmError> {
    let mut builder = HostApiBuilder::new();
    for (name, params, result) in table_field_callable::specs() {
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

fn table_iteration_catalog() -> Result<&'static HostApiCatalog, VmError> {
    static CATALOG: OnceLock<Result<HostApiCatalog, String>> = OnceLock::new();
    CATALOG
        .get_or_init(|| {
            let mut builder = HostApiBuilder::new();
            for (name, params, result) in table_iteration::specs() {
                builder.function(HostFunctionSchema::with_return(
                    name,
                    params
                        .into_iter()
                        .map(|(name, ty)| HostParamSchema::value(name, ty))
                        .collect(),
                    result,
                ));
            }
            builder.build().map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(|message| fault(message.clone()))
}

fn table_length_catalog() -> Result<&'static HostApiCatalog, VmError> {
    static CATALOG: OnceLock<Result<HostApiCatalog, String>> = OnceLock::new();
    CATALOG
        .get_or_init(|| {
            let mut builder = HostApiBuilder::new();
            for (name, params, result) in table_length::specs() {
                builder.function(HostFunctionSchema::with_return(
                    name,
                    params
                        .into_iter()
                        .map(|(name, ty)| HostParamSchema::value(name, ty))
                        .collect(),
                    result,
                ));
            }
            builder.build().map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(|message| fault(message.clone()))
}

fn build_nested_table_chain_catalog() -> Result<HostApiCatalog, VmError> {
    let mut builder = HostApiBuilder::new();
    for (name, params, result) in nested_table_field_chain::specs() {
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

fn build_detached_inner_capture_catalog() -> Result<HostApiCatalog, VmError> {
    let mut builder = HostApiBuilder::new();
    for (name, params, result) in detached_inner_capture::specs() {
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

fn build_mutable_number_upvalue_catalog() -> Result<HostApiCatalog, VmError> {
    let mut builder = HostApiBuilder::new();
    for (name, params, result) in mutable_number_upvalue::specs() {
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

pub(crate) const READ_NAMED_NUMBER: &str = "lua_internal::read_named_number";
pub(crate) const CONCAT_STRINGS: &str = "lua_internal::concat_strings";
pub(crate) const CONCAT_MAX_BYTES: usize = 8192;
pub(crate) const PENDING_TABLE_READ: &str = "lua_internal::read_pending_table";

// The staged read is compiler-private. It lives in its own exact catalog so
// every pre-existing catalog, including `catalog()` and its fingerprint, stays
// byte-for-byte identical for programs that do not use it.
pub(crate) fn pending_table_catalog() -> Result<Arc<HostApiCatalog>, VmError> {
    static CATALOG: OnceLock<Result<Arc<HostApiCatalog>, String>> = OnceLock::new();
    CATALOG
        .get_or_init(|| {
            let mut builder = HostApiBuilder::new();
            builder.function(Op::ReadPendingTable.schema());
            builder.build().map(Arc::new).map_err(|e| e.to_string())
        })
        .as_ref()
        .map(Arc::clone)
        .map_err(|message| fault(message.clone()))
}

/// The private exact import behind the strict source form of
/// `collectgarbage(option[, data])`. It is deliberately absent from the main
/// catalog: only the dedicated catalog below carries it, and only the profile
/// rules for the six statement options project it. The host implementation is
/// the same [`collectgarbage_option`] the owner helper calls.
pub(crate) const GC_OPTION: &str = "lua_internal::collectgarbage_option";

/// The one-argument form: `collectgarbage(<literal option>)` with no second
/// argument. It reaches the same implementation with `data = None`, and exists
/// so the plan emits exactly the AST's arguments instead of inventing a nil.
pub(crate) const GC_OPTION_ABSENT: &str = "lua_internal::collectgarbage_option_absent";

/// The two-argument source `step`: the converted data literal followed by the
/// exactly proven packed root packet. Only the source rule for
/// `collectgarbage('step', n)` projects it; it never scans the VM stack.
pub(crate) const GC_STEP: &str = "lua_internal::collectgarbage_step";

/// The one-argument source `step` with no data argument. The data is the
/// upstream zero, and the packed root packet is its only parameter.
pub(crate) const GC_STEP_ABSENT: &str = "lua_internal::collectgarbage_step_absent";

/// Exact catalog for [`GC_OPTION`] and [`GC_OPTION_ABSENT`]. The main catalog
/// keeps its existing identity and fingerprint unchanged.
///
/// The source `step` imports live in their own catalog below: appending them
/// here would change the bytes and fingerprint of this catalog, and any old
/// program that imported an option would then see a different exact schema.
pub(crate) fn scheduler_option_catalog() -> Result<Arc<HostApiCatalog>, VmError> {
    static CATALOG: OnceLock<Result<Arc<HostApiCatalog>, String>> = OnceLock::new();
    CATALOG
        .get_or_init(|| {
            let mut builder = HostApiBuilder::new();
            builder.resource(ResourceTypeSchema::new(
                heap::LuaTableResource::key(),
                "Lua table",
            ));
            builder.function(Op::GcOption.schema());
            builder.function(Op::GcOptionAbsent.schema());
            builder.build().map(Arc::new).map_err(|e| e.to_string())
        })
        .as_ref()
        .map(Arc::clone)
        .map_err(|message| fault(message.clone()))
}

/// Exact catalog for the two source `step` imports, kept separate so the
/// established option catalog above keeps its pre-step bytes and fingerprint.
pub(crate) fn scheduler_step_catalog() -> Result<Arc<HostApiCatalog>, VmError> {
    static CATALOG: OnceLock<Result<Arc<HostApiCatalog>, String>> = OnceLock::new();
    CATALOG
        .get_or_init(|| {
            let mut builder = HostApiBuilder::new();
            builder.resource(ResourceTypeSchema::new(
                heap::LuaTableResource::key(),
                "Lua table",
            ));
            builder.function(Op::GcStep.schema());
            builder.function(Op::GcStepAbsent.schema());
            builder.build().map(Arc::new).map_err(|e| e.to_string())
        })
        .as_ref()
        .map(Arc::clone)
        .map_err(|message| fault(message.clone()))
}

/// The separately fingerprinted private exact import for the sealed first
/// allocation safepoint. It is deliberately absent from the main catalog and
/// from `Op::ALL`: only the dedicated exact catalog below carries it, and only
/// the sealed strict allocation constructor projects it. Guest source cannot
/// spell it because the strict frontend admits no source imports at all.
pub(crate) const NEW_TABLE_AT_SAFEPOINT: &str = "lua_internal::new_table_at_safepoint";

/// Exact catalog for [`NEW_TABLE_AT_SAFEPOINT`]. The main catalog keeps its
/// existing identity and fingerprint unchanged.
pub(crate) fn allocation_safepoint_catalog() -> Result<Arc<HostApiCatalog>, VmError> {
    static CATALOG: OnceLock<Result<Arc<HostApiCatalog>, String>> = OnceLock::new();
    CATALOG
        .get_or_init(|| {
            let mut builder = HostApiBuilder::new();
            builder.resource(ResourceTypeSchema::new(
                heap::LuaTableResource::key(),
                "Lua table",
            ));
            builder.function(Op::NewTableAtSafepoint.schema());
            builder.build().map(Arc::new).map_err(|e| e.to_string())
        })
        .as_ref()
        .map(Arc::clone)
        .map_err(|message| fault(message.clone()))
}

pub(crate) const NEW_TABLE_WITH_CALL_ROOTS: &str = "lua_internal::new_table_with_call_roots";

pub(crate) fn running_call_gc_catalog() -> Result<Arc<HostApiCatalog>, VmError> {
    static CATALOG: OnceLock<Result<Arc<HostApiCatalog>, String>> = OnceLock::new();
    CATALOG
        .get_or_init(|| {
            let mut builder = HostApiBuilder::new();
            builder.resource(ResourceTypeSchema::new(
                heap::LuaTableResource::key(),
                "Lua table",
            ));
            let packet = HostTypeSchema::Array(Box::new(HostTypeSchema::Unknown));
            builder.function(HostFunctionSchema::with_return(
                NEW_TABLE_WITH_CALL_ROOTS,
                vec![HostParamSchema::value("roots", packet.clone())],
                packet,
            ));
            builder.build().map(Arc::new).map_err(|e| e.to_string())
        })
        .as_ref()
        .map(Arc::clone)
        .map_err(|message| fault(message.clone()))
}

struct RunningCallAllocation;

impl HostOwnedFunction for RunningCallAllocation {
    fn call(&mut self, call: &mut OwnedHostCall<'_>) -> Result<CallOutcome, VmError> {
        let [roots @ Value::Array(values)] = call.args() else {
            return Err(fault(
                "running-call allocation requires one exact root packet",
            ));
        };
        if values.len() > 4 {
            return Err(fault("running-call allocation root width exceeds four"));
        }
        let roots = roots.clone();
        let mut host = call.vm().host_context();
        let collection = runtime_collection(&mut host)?;
        let roots = allocation_safepoint_roots(&mut host, &roots)?;
        let value = heap::publish_with_call_roots(
            &mut host,
            &roots,
            matches!(collection, Collection::Enabled),
        )
        .map_err(heap_fault)?;
        Ok(CallOutcome::Return(CallReturn::one(value)))
    }
}

// Use an independent schema identity so programs without this operator retain
// exactly the same catalog fingerprints and import operands.
pub(crate) fn string_catalog() -> Result<Arc<HostApiCatalog>, VmError> {
    static CATALOG: OnceLock<Result<Arc<HostApiCatalog>, String>> = OnceLock::new();
    CATALOG
        .get_or_init(|| {
            let mut builder = HostApiBuilder::new();
            builder.function(Op::ConcatStrings.schema());
            builder.build().map(Arc::new).map_err(|e| e.to_string())
        })
        .as_ref()
        .map(Arc::clone)
        .map_err(|message| fault(message.clone()))
}

pub(crate) fn named_number_catalog() -> Result<Arc<HostApiCatalog>, VmError> {
    static CATALOG: OnceLock<Result<Arc<HostApiCatalog>, String>> = OnceLock::new();
    CATALOG
        .get_or_init(|| {
            let mut builder = HostApiBuilder::new();
            builder.function(Op::ReadNamedNumber.schema());
            builder.build().map(Arc::new).map_err(|e| e.to_string())
        })
        .as_ref()
        .map(Arc::clone)
        .map_err(|message| fault(message.clone()))
}

pub(crate) const PACK_TABLE: &str = "lua_internal::pack_table";
pub(crate) const PACK_TABLE_TEXT: &str = "lua_internal::pack_table_text";
pub(crate) const PACK_MAX_WIDTH: usize = 32;

pub(crate) fn pack_table_catalog() -> Result<Arc<HostApiCatalog>, VmError> {
    static CATALOG: OnceLock<Result<Arc<HostApiCatalog>, String>> = OnceLock::new();
    CATALOG
        .get_or_init(|| {
            let mut builder = HostApiBuilder::new();
            builder.function(Op::PackTable.schema());
            builder.build().map(Arc::new).map_err(|e| e.to_string())
        })
        .as_ref()
        .map(Arc::clone)
        .map_err(|message| fault(message.clone()))
}

pub(crate) fn pack_table_text_catalog() -> Result<Arc<HostApiCatalog>, VmError> {
    static CATALOG: OnceLock<Result<Arc<HostApiCatalog>, String>> = OnceLock::new();
    CATALOG
        .get_or_init(|| {
            let mut builder = HostApiBuilder::new();
            builder.function(Op::PackTableText.schema());
            builder.build().map(Arc::new).map_err(|e| e.to_string())
        })
        .as_ref()
        .map(Arc::clone)
        .map_err(|message| fault(message.clone()))
}

pub(crate) fn index_meta_catalog() -> Result<HostApiCatalog, VmError> {
    let mut builder = HostApiBuilder::new();
    for (name, params, result) in index_meta::specs() {
        builder.function(HostFunctionSchema::with_return(
            name,
            params
                .into_iter()
                .map(|(param, ty)| HostParamSchema::value(param, ty))
                .collect(),
            result,
        ));
    }
    builder.build().map_err(|error| fault(error.to_string()))
}

pub use register as register_lua_hosts;

/// Appends Lua's exact host adapters to Core's registry without binding a VM.
pub fn register(registry: &mut HostFunctionRegistry) -> Result<(), VmError> {
    register_adapters(registry, |op| Box::new(Adapter { op }))?;
    register_values(registry)?;
    register_tables(registry)?;
    register_calls(registry)
}

#[cfg(test)]
pub(crate) fn empty_registry_for_test() -> HostFunctionRegistry {
    HostFunctionRegistry::empty()
}

fn build_function_catalog(
    specs: impl IntoIterator<
        Item = (
            &'static str,
            Vec<(&'static str, HostTypeSchema)>,
            HostTypeSchema,
        ),
    >,
) -> Result<HostApiCatalog, VmError> {
    let mut builder = HostApiBuilder::new();
    for (name, params, result) in specs {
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

fn register_values(registry: &mut HostFunctionRegistry) -> Result<(), VmError> {
    let catalog = value_catalog()?;
    // Prepare only immutable nominal keys. Resource handles are still checked per call.
    value_carrier::LuaValueCarrier::key_ref();
    for function in value_carrier::specs() {
        let name = function.name.clone();
        let schema = HostImportSchema::from_function(&catalog, &function);
        let arity =
            u8::try_from(schema.arity()).map_err(|_| fault("value carrier arity overflow"))?;
        let owned_name = name.clone();
        registry.register_exact_owned(&name, arity, schema, move |_| {
            value_carrier::owned_adapter(&owned_name)
        })?;
        registry.authorize_registered_builtin_import(&name);
    }
    Ok(())
}

pub(crate) fn value_catalog() -> Result<Arc<HostApiCatalog>, VmError> {
    static CATALOG: OnceLock<Result<Arc<HostApiCatalog>, String>> = OnceLock::new();
    CATALOG
        .get_or_init(|| {
            let mut builder = HostApiBuilder::new();
            builder.resource(ResourceTypeSchema::new(
                value_carrier::LuaValueCarrier::key(),
                "Lua value",
            ));
            for function in value_carrier::specs() {
                builder.function(function);
            }
            builder
                .build()
                .map(Arc::new)
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map(Arc::clone)
        .map_err(|message| fault(message.clone()))
}

pub(crate) fn table_catalog() -> Result<Arc<HostApiCatalog>, VmError> {
    static CATALOG: OnceLock<Result<Arc<HostApiCatalog>, String>> = OnceLock::new();
    CATALOG
        .get_or_init(|| {
            let mut builder = HostApiBuilder::new();
            builder.resource(ResourceTypeSchema::new(
                value_carrier::LuaValueCarrier::key(),
                "Lua value",
            ));
            for function in table_runtime::specs() {
                builder.function(function);
            }
            builder
                .build()
                .map(Arc::new)
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map(Arc::clone)
        .map_err(|message| fault(message.clone()))
}

fn register_tables(registry: &mut HostFunctionRegistry) -> Result<(), VmError> {
    let catalog = table_catalog()?;
    for function in table_runtime::specs() {
        let name = function.name.clone();
        let schema = HostImportSchema::from_function(&catalog, &function);
        let arity = u8::try_from(schema.arity()).map_err(|_| fault("table host arity overflow"))?;
        let owned_name = name.clone();
        registry.register_exact_owned(&name, arity, schema, move |_| {
            table_runtime::owned_adapter(&owned_name)
        })?;
        registry.authorize_registered_builtin_import(&name);
    }
    Ok(())
}

pub(crate) fn call_catalog() -> Result<Arc<HostApiCatalog>, VmError> {
    static CATALOG: OnceLock<Result<Arc<HostApiCatalog>, String>> = OnceLock::new();
    CATALOG
        .get_or_init(|| {
            let mut builder = HostApiBuilder::new();
            builder.resource(ResourceTypeSchema::new(
                value_carrier::LuaValueCarrier::key(),
                "Lua value",
            ));
            builder.resource(ResourceTypeSchema::new(
                call_runtime::pack_key(),
                "Lua pack",
            ));
            builder.resource(ResourceTypeSchema::new(
                call_runtime::completion_key(),
                "Lua completion",
            ));
            builder.resource(ResourceTypeSchema::new(
                call_runtime::env_key(),
                "Lua environment",
            ));
            for function in call_runtime::specs() {
                builder.function(function);
            }
            builder
                .build()
                .map(Arc::new)
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map(Arc::clone)
        .map_err(|message| fault(message.clone()))
}

fn register_calls(registry: &mut HostFunctionRegistry) -> Result<(), VmError> {
    let catalog = call_catalog()?;
    call_runtime::prepare_key_refs();
    for function in call_runtime::specs() {
        let name = function.name.clone();
        let schema = HostImportSchema::from_function(&catalog, &function);
        let arity = u8::try_from(schema.arity()).map_err(|_| fault("call host arity overflow"))?;
        let owned_name = name.clone();
        registry.register_exact_owned(&name, arity, schema, move |_| {
            call_runtime::owned_adapter(&owned_name)
        })?;
        registry.authorize_registered_builtin_import(&name);
    }
    Ok(())
}

fn project_product_value(vm: &mut Vm, value: &Value) -> Result<Value, VmError> {
    let Value::Int(raw) = value else {
        return Err(fault("strict lua product is not a lua.value carrier"));
    };
    if *raw <= 0 {
        return Err(fault("strict lua product is not a live lua.value carrier"));
    }
    let handle = ResourceHandle::from_raw(*raw as u64).map_err(|error| fault(error.to_string()))?;
    let key = value_carrier::LuaValueCarrier::key_ref();
    vm.execution_scope()
        .resources()
        .validate_resource_type_key(handle, key)
        .map_err(|error| fault(format!("strict lua product rejected: {error}")))?;
    let host = vm.host_context();
    let borrowed = host
        .borrow_resource_with_key::<value_carrier::LuaValueCarrier>(handle, key)
        .map_err(|error| fault(error.to_string()))?;
    Ok(value_carrier::project_payload(borrowed.get().payload()))
}

fn register_adapters(
    registry: &mut HostFunctionRegistry,
    make: impl Fn(Op) -> Box<dyn HostOwnedFunction> + Copy + Send + Sync + 'static,
) -> Result<(), VmError> {
    numeric_for_payload::register(registry)?;
    let catalog = catalog()?;
    for op in Op::ALL {
        register_adapter(registry, &catalog, op, make)?;
    }
    let read_catalog = finalizer_read_catalog()?;
    register_adapter(
        registry,
        &read_catalog,
        Op::ReadRetainedFinalizerUserdata,
        make,
    )?;
    let fresh_catalog = finalizer_fresh_catalog()?;
    for op in [
        Op::AllocFreshFinalizerUserdata,
        Op::ClearRetainedFinalizerEdge,
        Op::SelectFreshFinalizer,
    ] {
        register_adapter(registry, &fresh_catalog, op, make)?;
    }
    let strings = string_catalog()?;
    register_adapter(registry, &strings, Op::ConcatStrings, make)?;
    let safepoint = allocation_safepoint_catalog()?;
    register_adapter(registry, &safepoint, Op::NewTableAtSafepoint, make)?;
    let pending = pending_table_catalog()?;
    register_adapter(registry, &pending, Op::ReadPendingTable, make)?;
    let options = scheduler_option_catalog()?;
    register_adapter(registry, &options, Op::GcOption, make)?;
    register_adapter(registry, &options, Op::GcOptionAbsent, make)?;
    let steps = scheduler_step_catalog()?;
    register_adapter(registry, &steps, Op::GcStep, make)?;
    register_adapter(registry, &steps, Op::GcStepAbsent, make)?;
    let named = named_number_catalog()?;
    register_adapter(registry, &named, Op::ReadNamedNumber, make)?;
    let pack = pack_table_catalog()?;
    register_adapter(registry, &pack, Op::PackTable, make)?;
    let running_calls = running_call_gc_catalog()?;
    let function = running_calls
        .function(NEW_TABLE_WITH_CALL_ROOTS)
        .ok_or_else(|| fault("missing running-call allocation schema"))?;
    let schema = HostImportSchema::from_function(&running_calls, function);
    registry.register_exact_owned(NEW_TABLE_WITH_CALL_ROOTS, 1, schema, |_| {
        Box::new(RunningCallAllocation)
    })?;
    registry.authorize_registered_builtin_import(NEW_TABLE_WITH_CALL_ROOTS);
    let private = closure_capture_gc::catalog()?;
    use closure_capture_gc::{ACTIVE, Adapter as CaptureAdapter, CLOSED, ISSUE, Operation};
    for (name, op) in [
        (ISSUE, Operation::Issue),
        (CLOSED, Operation::Closed),
        (ACTIVE, Operation::Active),
    ] {
        let function = private
            .function(name)
            .ok_or_else(|| fault("missing closed capture schema"))?;
        let schema = HostImportSchema::from_function(&private, function);
        registry.register_exact_owned(name, 2, schema, move |_| Box::new(CaptureAdapter(op)))?;
        registry.authorize_registered_builtin_import(name);
    }
    let private = shared_upvalue_gc::catalog()?;
    for (site, name) in shared_upvalue_gc::OPERATIONS {
        let function = private
            .function(name)
            .ok_or_else(|| fault("missing shared upvalue schema"))?;
        let schema = HostImportSchema::from_function(&private, function);
        let argc = u8::try_from(schema.arity()).map_err(|_| fault("shared host arity"))?;
        registry.register_exact_owned(name, argc, schema, move |_| {
            Box::new(shared_upvalue_gc::Adapter(site))
        })?;
        registry.authorize_registered_builtin_import(name);
    }
    let private = table_field_callable::catalog()?;
    for (site, name) in table_field_callable::OPERATIONS {
        let function = private
            .function(name)
            .ok_or_else(|| fault("missing table field callable schema"))?;
        let schema = HostImportSchema::from_function(&private, function);
        let argc =
            u8::try_from(schema.arity()).map_err(|_| fault("table field callable host arity"))?;
        registry.register_exact_owned(name, argc, schema, move |_| {
            Box::new(table_field_callable::Adapter(site))
        })?;
        registry.authorize_registered_builtin_import(name);
    }
    let private = method_call::catalog()?;
    for (site, name) in method_call::OPERATIONS {
        let function = private
            .function(name)
            .ok_or_else(|| fault("missing method call schema"))?;
        let schema = HostImportSchema::from_function(&private, function);
        let argc = u8::try_from(schema.arity()).map_err(|_| fault("method call host arity"))?;
        registry.register_exact_owned(name, argc, schema, move |_| {
            Box::new(method_call::Adapter(site))
        })?;
        registry.authorize_registered_builtin_import(name);
    }
    let private = table_call::catalog()?;
    for (site, name) in table_call::OPERATIONS {
        let function = private
            .function(name)
            .ok_or_else(|| fault("missing table call schema"))?;
        let schema = HostImportSchema::from_function(&private, function);
        let argc = u8::try_from(schema.arity()).map_err(|_| fault("table call host arity"))?;
        registry.register_exact_owned(name, argc, schema, move |_| {
            Box::new(table_call::Adapter(site))
        })?;
        registry.authorize_registered_builtin_import(name);
    }
    let private = index_meta::catalog()?;
    for (site, name) in index_meta::OPERATIONS {
        let function = private
            .function(name)
            .ok_or_else(|| fault("missing index meta schema"))?;
        let schema = HostImportSchema::from_function(&private, function);
        let argc = u8::try_from(schema.arity()).map_err(|_| fault("index meta host arity"))?;
        registry.register_exact_owned(name, argc, schema, move |_| {
            Box::new(index_meta::Adapter(site))
        })?;
        registry.authorize_registered_builtin_import(name);
    }
    let private = nested_table_field_chain::catalog()?;
    for (site, name) in nested_table_field_chain::OPERATIONS {
        let function = private
            .function(name)
            .ok_or_else(|| fault("missing nested table field chain schema"))?;
        let schema = HostImportSchema::from_function(&private, function);
        let argc = u8::try_from(schema.arity())
            .map_err(|_| fault("nested table field chain host arity"))?;
        registry.register_exact_owned(name, argc, schema, move |_| {
            Box::new(nested_table_field_chain::Adapter(site))
        })?;
        registry.authorize_registered_builtin_import(name);
    }
    let private = detached_inner_capture::catalog()?;
    for (site, name) in detached_inner_capture::OPERATIONS {
        let function = private
            .function(name)
            .ok_or_else(|| fault("missing detached inner capture schema"))?;
        let schema = HostImportSchema::from_function(&private, function);
        let argc =
            u8::try_from(schema.arity()).map_err(|_| fault("detached inner capture host arity"))?;
        registry.register_exact_owned(name, argc, schema, move |_| {
            Box::new(detached_inner_capture::Adapter(site))
        })?;
        registry.authorize_registered_builtin_import(name);
    }
    let private = mutable_number_upvalue::catalog()?;
    for (site, name) in mutable_number_upvalue::OPERATIONS {
        let function = private
            .function(name)
            .ok_or_else(|| fault("missing mutable number upvalue schema"))?;
        let schema = HostImportSchema::from_function(&private, function);
        let argc =
            u8::try_from(schema.arity()).map_err(|_| fault("mutable number upvalue host arity"))?;
        registry.register_exact_owned(name, argc, schema, move |_| {
            Box::new(mutable_number_upvalue::Adapter(site))
        })?;
        registry.authorize_registered_builtin_import(name);
    }
    let private = table_length::catalog()?;
    for (site, name) in table_length::OPERATIONS {
        let function = private
            .function(name)
            .ok_or_else(|| fault("missing table length schema"))?;
        let schema = HostImportSchema::from_function(private, function);
        let argc = u8::try_from(schema.arity()).map_err(|_| fault("table length host arity"))?;
        registry.register_exact_owned(name, argc, schema, move |_| {
            Box::new(table_length::Adapter(site))
        })?;
        registry.authorize_registered_builtin_import(name);
    }
    let private = table_iteration::catalog()?;
    for (name, _, _) in table_iteration::specs() {
        let function = private
            .function(name)
            .ok_or_else(|| fault("missing table iteration schema"))?;
        let schema = HostImportSchema::from_function(private, function);
        let argc = u8::try_from(schema.arity()).map_err(|_| fault("table iteration host arity"))?;
        registry.register_exact_owned(name, argc, schema, move |_| {
            Box::new(table_iteration::Adapter(name))
        })?;
        registry.authorize_registered_builtin_import(name);
    }
    let pack_text = pack_table_text_catalog()?;
    register_adapter(registry, &pack_text, Op::PackTableText, make)
}

fn build_shared_capture_catalog() -> Result<HostApiCatalog, VmError> {
    let mut builder = HostApiBuilder::new();
    for (name, params, result) in shared_upvalue_gc::specs() {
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

fn build_capture_catalog() -> Result<HostApiCatalog, VmError> {
    let mut builder = HostApiBuilder::new();
    for (name, params, result) in closure_capture_gc::specs() {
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

#[cfg(test)]
fn bind_capture_test(vm: &mut Vm) -> Result<(), VmError> {
    let mut registry = HostFunctionRegistry::empty();
    register(&mut registry)?;
    registry.bind_vm_cached(vm)
}

fn register_adapter(
    registry: &mut HostFunctionRegistry,
    catalog: &HostApiCatalog,
    op: Op,
    make: impl Fn(Op) -> Box<dyn HostOwnedFunction> + Send + Sync + 'static,
) -> Result<(), VmError> {
    let name = op.name();
    let function = catalog
        .function(name)
        .ok_or_else(|| fault("missing Lua host schema"))?;
    let schema = HostImportSchema::from_function(catalog, function);
    let arity = u8::try_from(schema.arity()).map_err(|_| fault("Lua host arity overflow"))?;
    registry.register_exact_owned(name, arity, schema, move |_| make(op))?;
    registry.authorize_registered_builtin_import(name);
    Ok(())
}

// These tokens retain identity, not liveness. The sealed plan enforces
// lexical visibility, and the execution scope owns the registry lifetime.
#[derive(Default)]
struct UserdataLocals(HashMap<u32, UserdataRef>);

struct RuntimeState {
    collection: Collection,
    finalizer: FinalizerState,
    fresh: Option<FreshSite>,
    capture: closure_capture_gc::State,
    shared_capture: shared_upvalue_gc::State,
    table_field: table_field_callable::State,
    table_length: Option<table_length::Ticket>,
    nested_table_chain: nested_table_field_chain::State,
    detached_inner_capture: detached_inner_capture::State,
    mutable_number_upvalue: mutable_number_upvalue::State,
}

#[derive(Clone, Copy)]
struct FreshSite {
    alloc_ip: usize,
    clear_ip: usize,
    select_ip: usize,
    handoff: Option<FreshHandoffOffset>,
    dispatch: Option<FreshDispatchOffset>,
    completion: Option<FreshCompletionOffset>,
    retirement: Option<FreshRetirementOffset>,
    reclaim: Option<FreshReclaimOffset>,
    peer: Option<u32>,
    child: Option<ChildMetatableSite>,
    /// Certified post-call IP of the second round's peer allocation.
    peer_alloc_post_ip: Option<usize>,
    metatable: TableRef,
    original: UserdataRef,
    local: u32,
    userdata: Option<UserdataRef>,
    cleared: bool,
}

/// One certified second-handoff call site after the selecting scan.
#[derive(Clone, Copy)]
struct FreshHandoffOffset {
    post_ip: usize,
}

/// One certified second-issuance site after the handoff. `tail_ip` is the
/// `Call` instruction; the checked eleven-byte dispatch follows it.
#[derive(Clone, Copy)]
struct FreshDispatchOffset {
    tail_ip: usize,
}

impl FreshDispatchOffset {
    const CALL_LEN: usize = 4;

    fn post_ip(self) -> usize {
        self.tail_ip + Self::CALL_LEN
    }

    fn call_value_ip(self) -> usize {
        self.post_ip() + 9
    }

    fn return_ip(self) -> usize {
        self.call_value_ip() + 2
    }
}

/// One certified value-level completion after the second dispatch result
/// store. `call_ip` is the completion `Call`; its two operands are the fresh
/// binding constant and the dispatched result local.
#[derive(Clone, Copy)]
struct FreshCompletionOffset {
    call_ip: usize,
    result_slot: u8,
}

impl FreshCompletionOffset {
    const CALL_LEN: usize = 4;

    fn return_ip(self) -> usize {
        self.call_ip + Self::CALL_LEN
    }
}

/// One certified retirement of the fresh owner root frame after the sealed
/// value-level completion. `call_ip` is the retirement `Call`; its only
/// operand is the fresh binding constant.
#[derive(Clone, Copy)]
struct FreshRetirementOffset {
    call_ip: usize,
}

impl FreshRetirementOffset {
    const CALL_LEN: usize = 4;

    fn return_ip(self) -> usize {
        self.call_ip + Self::CALL_LEN
    }
}

/// One certified post-retirement reclamation: the guest cleared the second
/// round's back edge and then ran one ordinary collection on the retained
/// metatable. `clear_ip` is the post-call IP of the clear, exactly like the
/// first edge clear; `call_ip` is the ordinary collection `Call`.
#[derive(Clone, Copy)]
struct FreshReclaimOffset {
    clear_ip: usize,
    call_ip: usize,
}

impl FreshReclaimOffset {
    const CALL_LEN: usize = 4;

    fn return_ip(self) -> usize {
        self.call_ip + Self::CALL_LEN
    }
}

/// Identity-only proof that the first published object completed, was
/// released from its owner frame, and still holds its original slot
/// generation. It retains no heap authority.
#[derive(Clone, Copy)]
struct OriginalFinalizer {
    local: u32,
    frame: heap::RootFrameId,
    publication: heap::FinalizerPublication,
    action: heap::TakenPendingFinalizer,
}

/// The exact fresh identity and the certified suffix site recorded by the
/// selecting scan. It keeps no queue or frame authority.
#[derive(Clone, Copy)]
struct FreshHandoffSite {
    post_ip: usize,
    local: u32,
    metatable: TableRef,
    original: UserdataRef,
    fresh: UserdataRef,
    original_frame_generation: u32,
    dispatch: Option<FreshDispatchOffset>,
    completion: Option<FreshCompletionOffset>,
    retirement: Option<FreshRetirementOffset>,
    reclaim: Option<FreshReclaimOffset>,
    peer: Option<u32>,
    child: Option<ChildMetatableSite>,
    /// Certified post-call IP of the second round's peer allocation.
    peer_alloc_post_ip: Option<usize>,
}

#[derive(Clone, Copy)]
enum FinalizerState {
    Idle,
    Published(u32, heap::FinalizerPublication),
    HandedOff {
        local: u32,
        publication: heap::FinalizerPublication,
        action: heap::TakenPendingFinalizer,
        frame: heap::RootFrameId,
    },
    DispatchIssued,
    CompletionIssued {
        local: u32,
        publication: heap::FinalizerPublication,
        action: heap::TakenPendingFinalizer,
        frame: heap::RootFrameId,
        site: CompletionSite,
    },
    Completed,
    RetirementReady {
        local: u32,
        publication: heap::FinalizerPublication,
        action: heap::TakenPendingFinalizer,
        frame: heap::RootFrameId,
        return_ip: usize,
        read_return_ip: Option<usize>,
    },
    Retired {
        read: Option<RetainedRead>,
        original: OriginalFinalizer,
    },
    /// The selecting scan published the fresh object and the owner is parked
    /// at Release cursor 0. Both identities are retained; no dispatch exists.
    FreshPublished {
        original: OriginalFinalizer,
        publication: heap::FinalizerPublication,
        site: FreshHandoffSite,
    },
    /// The parked sweep finished, so the release tail is gone, but the real
    /// two-slot take has not committed. This is not Idle and not Release 0.
    // The retained identity is the state contract; the later dispatch
    // milestone is its first consumer.
    #[allow(dead_code)]
    FreshResumedPending {
        original: OriginalFinalizer,
        publication: heap::FinalizerPublication,
        site: FreshHandoffSite,
    },
    /// The fresh action owns a two-slot frame. A callback is not authorized.
    FreshHandedOff {
        local: u32,
        publication: heap::FinalizerPublication,
        action: heap::TakenPendingFinalizer,
        frame: heap::RootFrameId,
        site: FreshHandoffSite,
    },
    /// The fresh action's second issuance is staged, including its own
    /// one-use child metatable loan. The token stays open and no completion
    /// is written; this milestone ends here.
    FreshDispatchIssued {
        local: u32,
        publication: heap::FinalizerPublication,
        action: heap::TakenPendingFinalizer,
        frame: heap::RootFrameId,
        site: FreshHandoffSite,
        peer: Option<u32>,
        metatable_stage: Option<ChildMetatableStage>,
        /// One use only: the second round may replace the peer binding once.
        peer_reallocated: bool,
    },
    /// The fresh dispatch result was validated against the certified
    /// completion site and the post-completion state was written once. The
    /// two-slot root frame and the open typed token are untouched; a later
    /// retirement stage is the only consumer of the retained site.
    FreshCompleted {
        local: u32,
        publication: heap::FinalizerPublication,
        action: heap::TakenPendingFinalizer,
        frame: heap::RootFrameId,
        site: FreshHandoffSite,
        completion: FreshCompletionOffset,
    },
    /// The certified fresh retirement dropped the fresh owner root frame once,
    /// after the sealed value-level completion. The typed token is still open
    /// and this state carries no root or frame authority.
    FreshRetired {
        local: u32,
        publication: heap::FinalizerPublication,
        action: heap::TakenPendingFinalizer,
        frame: heap::RootFrameId,
        /// The certified clear-and-collect tail, when the artifact has one.
        reclaim: Option<FreshReclaimOffset>,
    },
    /// The ordinary collection swept the settled fresh userdata: its typed
    /// resource is closed, its slot is released, and the back edge is gone.
    /// This state carries no root or frame authority.
    FreshReclaimed {
        local: u32,
        publication: heap::FinalizerPublication,
        action: heap::TakenPendingFinalizer,
        frame: heap::RootFrameId,
    },
}

#[derive(Clone, Copy)]
struct RetainedRead {
    return_ip: usize,
    metatable: TableRef,
    userdata: UserdataRef,
}

#[derive(Clone, Copy)]
struct CompletionSite {
    // The proof ties these to the completion call when issuing the loan.
    _callable_slot: u8,
    call_value_ip: usize,
    result_slot: u8,
    _import: u16,
    return_ip: usize,
    retirement_ip: Option<usize>,
    read_return_ip: Option<usize>,
    /// The child's peer binding ordinal. Every stage certifies the whole child
    /// body, so the ordinal is recorded even when the artifact has no
    /// retirement suffix to reclaim it.
    child_peer: u32,
    reclaim_peer: Option<u32>,
    metatable_root_slot: Option<u8>,
    child_metatable: Option<ChildMetatableSite>,
    fresh: Option<FreshOffsets>,
}

#[derive(Clone, Copy)]
struct FreshOffsets {
    alloc_ip: usize,
    clear_ip: usize,
    /// Exclusive upper bound of the region in which no accepted store may name
    /// the retained metatable local. It is the end of the final packing
    /// `Ldloc keep` when the suffix carries a reclamation site, and the
    /// first-round clear otherwise.
    metatable_alias_bound: usize,
    select_ip: usize,
    handoff: Option<FreshHandoffOffset>,
    dispatch: Option<FreshDispatchOffset>,
    completion: Option<FreshCompletionOffset>,
    retirement: Option<FreshRetirementOffset>,
    reclaim: Option<FreshReclaimOffset>,
    peer: Option<u32>,
    local: u32,
}

#[derive(Clone, Copy)]
struct ChildMetatableSite {
    getter_return_ip: usize,
    store_return_ip: usize,
    param_slot: u8,
    stage: ChildMetatableStage,
    /// Post-call IP of the certified peer allocation inside the child. The
    /// whole child body is certified straight-line for every stage, so every
    /// stage records this; only the fresh dispatch site consumes it.
    peer_alloc_post_ip: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChildMetatableStage {
    Getter,
    Store,
    Written,
}

// Neither the parent nor the sibling heap can mint construction authority.
// Keep the field private and do not make this capability Clone or Copy.
pub(super) struct HeapOwnerCapability(());

/// Explicit mode selection for an already bound VM, before running it.
pub fn install(vm: &mut Vm, collection: Collection) -> Result<(), VmError> {
    install_runtime(&mut vm.host_context(), collection)
}

fn install_runtime(host: &mut HostContext<'_>, collection: Collection) -> Result<(), VmError> {
    if host.scope_state::<RuntimeState>().is_some()
        || host.scope_state::<LuaHeap>().is_some()
        || host.scope_state::<UserdataLocals>().is_some()
    {
        return Err(heap_fault(HeapError::AlreadyInstalled));
    }
    host.scope_state_or_insert_with(|| {
        heap::for_owner(
            HeapOwnerCapability(()),
            HeapLimits {
                roots: ROOT_LIMIT,
                ..HeapLimits::production()
            },
        )
    })
    .map_err(|error| heap_fault(HeapError::Scope(error.to_string())))?;
    host.scope_state_or_insert_with(UserdataLocals::default)
        .map_err(|error| fault(error.to_string()))?;
    host.scope_state_or_insert_with(|| RuntimeState {
        collection,
        finalizer: FinalizerState::Idle,
        fresh: None,
        capture: closure_capture_gc::State::default(),
        shared_capture: shared_upvalue_gc::State::default(),
        table_field: table_field_callable::State::default(),
        table_length: None,
        nested_table_chain: nested_table_field_chain::State::default(),
        detached_inner_capture: detached_inner_capture::State::default(),
        mutable_number_upvalue: mutable_number_upvalue::State::default(),
    })
    .map_err(|error| fault(error.to_string()))?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn set_collection_for_test(host: &mut HostContext<'_>, collection: Collection) {
    host.scope_state_mut::<RuntimeState>()
        .expect("installed runtime")
        .collection = collection;
}

fn runtime_collection(host: &mut HostContext<'_>) -> Result<Collection, VmError> {
    if let Some(state) = host.scope_state::<RuntimeState>() {
        checked_heap(host)?;
        return Ok(state.collection);
    }
    // Core's file runner has no pre-run VM callback. Bootstrap its normal
    // mode on the already bound VM, never via the generic heap defaults.
    let collection = Collection::Enabled;
    install_runtime(host, collection)?;
    Ok(collection)
}

/// The tuple field stays private to this owner; plain host slices do not
/// carry the authority of the bound packed packet, even at width zero.
pub(super) struct ValidatedPacket(Vec<TableRef>);

impl ValidatedPacket {
    pub(super) fn empty() -> Self {
        Self(Vec::new())
    }
}

#[derive(Clone, Copy)]
pub(super) enum SchedulerRoots<'a> {
    Missing(&'a [TableRef]),
    Exact(&'a ValidatedPacket),
}

impl<'a> SchedulerRoots<'a> {
    pub(super) fn tables(self) -> &'a [TableRef] {
        match self {
            Self::Missing(tables) => tables,
            Self::Exact(packet) => &packet.0,
        }
    }

    pub(super) fn require_exact(self) -> Result<(), HeapError> {
        match self {
            Self::Exact(_) => Ok(()),
            Self::Missing(_) => Err(HeapError::MarkDenied),
        }
    }

    #[cfg(test)]
    pub(super) fn without_call_root_for_test(self, entry: TableRef) -> ValidatedPacket {
        let Self::Exact(packet) = self else {
            panic!("test omission requires an already validated packet");
        };
        let mut tables = packet.0.clone();
        let index = tables
            .iter()
            .position(|table| *table == entry)
            .expect("test omission must name an original packet entry");
        tables.remove(index);
        ValidatedPacket(tables)
    }
}

/// Decodes the compiler-owned packed root packet for the safepoint import.
/// Each entry must be a live issued table and the packet admits no duplicate
/// identity. It performs no heap write and no collection.
pub(super) fn allocation_safepoint_roots(
    host: &mut HostContext<'_>,
    roots: &Value,
) -> Result<ValidatedPacket, VmError> {
    let Value::Array(values) = roots else {
        return Err(fault("allocation safepoint requires a packed root set"));
    };
    if u32::try_from(values.len()).map_or(true, |width| width > ROOT_LIMIT) {
        return Err(fault("allocation safepoint root limit exceeded"));
    }
    let heap = checked_heap(host)?;
    let mut tables = Vec::with_capacity(values.len());
    for value in values.iter() {
        let table = checked_table(
            heap,
            value,
            "allocation safepoint requires a live issued table root",
        )?;
        if tables.contains(&table) {
            return Err(fault("duplicate root in allocation safepoint"));
        }
        tables.push(table);
    }
    Ok(ValidatedPacket(tables))
}

#[derive(Clone, Copy)]
enum Op {
    NewTable,
    NewTableAtSafepoint,
    SetEdge,
    SetMetatable,
    Collect,
    RawLen,
    ReturnScalar,
    RawGetObject,
    NextIsEmpty,
    AllocUserdataLocal,
    SetNumberUserdata,
    UserdataRawEqualNumber,
    InstallUserdataGc,
    AllocFinalizableUserdataLocal,
    CollectPendingFinalizers,
    FinishFinalizerHandoff,
    IssueRootedFinalizer,
    CompleteRootedFinalizer,
    RetireRootedFinalizer,
    GetRootedFinalizerMetatable,
    ReadRetainedFinalizerUserdata,
    AllocFreshFinalizerUserdata,
    ClearRetainedFinalizerEdge,
    SelectFreshFinalizer,
    CollectCount,
    ReadNumber,
    ReadNamedNumber,
    PackTable,
    PackTableText,
    ConcatStrings,
    ReadPendingTable,
    GcOption,
    GcOptionAbsent,
    GcStep,
    GcStepAbsent,
}

impl Op {
    const ALL: [Self; 21] = [
        Self::NewTable,
        Self::SetEdge,
        Self::SetMetatable,
        Self::Collect,
        Self::RawLen,
        Self::ReturnScalar,
        Self::RawGetObject,
        Self::NextIsEmpty,
        Self::AllocUserdataLocal,
        Self::SetNumberUserdata,
        Self::UserdataRawEqualNumber,
        Self::InstallUserdataGc,
        Self::AllocFinalizableUserdataLocal,
        Self::CollectPendingFinalizers,
        Self::FinishFinalizerHandoff,
        Self::IssueRootedFinalizer,
        Self::CompleteRootedFinalizer,
        Self::RetireRootedFinalizer,
        Self::GetRootedFinalizerMetatable,
        Self::CollectCount,
        Self::ReadNumber,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::NewTable => "lua_internal::new_table",
            Self::NewTableAtSafepoint => NEW_TABLE_AT_SAFEPOINT,
            Self::SetEdge => "lua_internal::set_edge",
            Self::SetMetatable => "lua_internal::set_metatable",
            Self::Collect => "lua_internal::collect",
            Self::RawLen => "lua_internal::raw_len",
            Self::ReturnScalar => "lua_internal::return_scalar",
            Self::RawGetObject => "lua_internal::raw_get_object",
            Self::NextIsEmpty => "lua_internal::next_is_empty",
            Self::AllocUserdataLocal => "lua_internal::alloc_userdata_local",
            Self::SetNumberUserdata => "lua_internal::set_number_userdata",
            Self::UserdataRawEqualNumber => "lua_internal::userdata_rawequal_number",
            Self::InstallUserdataGc => "lua_internal::install_userdata_gc",
            Self::AllocFinalizableUserdataLocal => "lua_internal::alloc_finalizable_userdata_local",
            Self::CollectPendingFinalizers => "lua_internal::collect_pending_finalizers",
            Self::FinishFinalizerHandoff => "lua_internal::finish_finalizer_handoff",
            Self::IssueRootedFinalizer => "lua_internal::issue_rooted_finalizer",
            Self::CompleteRootedFinalizer => "lua_internal::complete_rooted_finalizer",
            Self::RetireRootedFinalizer => "lua_internal::retire_rooted_finalizer",
            Self::GetRootedFinalizerMetatable => "lua_internal::get_rooted_finalizer_metatable",
            Self::ReadRetainedFinalizerUserdata => FINALIZER_READ,
            Self::AllocFreshFinalizerUserdata => FINALIZER_FRESH_ALLOC,
            Self::ClearRetainedFinalizerEdge => FINALIZER_FRESH_CLEAR,
            Self::SelectFreshFinalizer => FINALIZER_FRESH_SELECT,
            Self::CollectCount => "lua_internal::count",
            Self::ReadNumber => "lua_internal::read_number",
            Self::ReadNamedNumber => READ_NAMED_NUMBER,
            Self::PackTable => PACK_TABLE,
            Self::PackTableText => PACK_TABLE_TEXT,
            Self::ConcatStrings => CONCAT_STRINGS,
            Self::ReadPendingTable => PENDING_TABLE_READ,
            Self::GcOption => GC_OPTION,
            Self::GcOptionAbsent => GC_OPTION_ABSENT,
            Self::GcStep => GC_STEP,
            Self::GcStepAbsent => GC_STEP_ABSENT,
        }
    }

    fn schema(self) -> HostFunctionSchema {
        use HostTypeSchema::{Bool, Bytes, Float, Null, String, Unknown};
        // Core has no schema for an identity-checked issued Lua array. The
        // private table carriers keep their existing dispatch checks.
        let userdata_access = &[("table", Unknown), ("key", Float), ("id", Float)];
        let finalizer = &[
            ("id", Float),
            ("metatable", Unknown),
            (
                "finalizer",
                HostTypeSchema::Callable {
                    params: vec![Float],
                    result: Box::new(Bytes),
                },
            ),
        ];
        let (params, result): (&[(&str, HostTypeSchema)], _) = match self {
            Self::NewTable => (&[], Unknown),
            Self::NewTableAtSafepoint => (&[("roots", Unknown)], Unknown),
            Self::SetEdge => (
                &[("from", Unknown), ("key", Unknown), ("to", Unknown)],
                Unknown,
            ),
            Self::SetMetatable => (&[("owner", Unknown), ("metatable", Unknown)], Unknown),
            Self::Collect => (&[("roots", Unknown)], Float),
            Self::CollectCount => (&[], Float),
            Self::ReadNumber => (&[("owner", Unknown), ("key", Float)], Float),
            Self::ReadNamedNumber => (&[("owner", Unknown), ("key", String)], Float),
            Self::PackTable | Self::PackTableText => {
                (&[("values", Unknown), ("n", Float)], Unknown)
            }
            Self::ConcatStrings => (&[("left", String), ("right", String)], String),
            Self::ReadPendingTable => (&[("owner", Unknown), ("key", Float)], Unknown),
            Self::RawLen => (&[("value", Unknown)], Float),
            Self::ReturnScalar => (&[("value", Unknown)], Unknown),
            Self::RawGetObject => (&[("owner", Unknown), ("key", Unknown)], Unknown),
            Self::NextIsEmpty => (&[("owner", Unknown)], Bool),
            Self::AllocUserdataLocal
            | Self::AllocFinalizableUserdataLocal
            | Self::FinishFinalizerHandoff
            | Self::RetireRootedFinalizer => (&[("id", Float)], Null),
            Self::CollectPendingFinalizers => (&[("id", Float)], Float),
            Self::IssueRootedFinalizer => (
                &[("id", Float)],
                HostTypeSchema::Callable {
                    params: vec![Float],
                    result: Box::new(Bytes),
                },
            ),
            Self::CompleteRootedFinalizer => (&[("id", Float), ("result", Bytes)], Null),
            Self::GetRootedFinalizerMetatable => (&[("id", Float)], Unknown),
            Self::ReadRetainedFinalizerUserdata => (
                &[("metatable", Unknown), ("key", Float)],
                finalizer_read_result(),
            ),
            Self::AllocFreshFinalizerUserdata => (
                &[("metatable", Unknown), ("key", Float), ("id", Float)],
                Null,
            ),
            Self::ClearRetainedFinalizerEdge => (&[("metatable", Unknown), ("key", Float)], Null),
            Self::SelectFreshFinalizer => (&[("id", Float)], Float),
            Self::SetNumberUserdata => (userdata_access, Null),
            Self::UserdataRawEqualNumber => (userdata_access, Bool),
            Self::InstallUserdataGc => (finalizer, Null),
            Self::GcOption => (&[("option", String), ("data", Unknown)], Unknown),
            Self::GcOptionAbsent => (&[("option", String)], Unknown),
            Self::GcStep => (&[("data", Unknown), ("roots", Unknown)], Bool),
            Self::GcStepAbsent => (&[("roots", Unknown)], Bool),
        };
        HostFunctionSchema::with_return(
            self.name(),
            params
                .iter()
                .map(|(name, schema)| HostParamSchema::value(*name, schema.clone()))
                .collect(),
            result,
        )
    }
}

struct Adapter {
    op: Op,
}

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct CloseChildNewTableFault {
    pub(crate) program: Arc<vm::Program>,
    pub(crate) post_call_ip: usize,
    pub(crate) frame: vm::vm::VmExecutionFrameSnapshot,
    pub(crate) parameter_slot: usize,
    pub(crate) self_slot: usize,
    pub(crate) caller_bits: u64,
    pub(crate) issued: std::sync::Weak<CallableValue>,
    pub(crate) hit: bool,
}

#[cfg(test)]
impl CloseChildNewTableFault {
    pub(crate) const MESSAGE: &str = "close child test fault before new_table commit";

    fn matches(&self, vm: &Vm) -> bool {
        if self.hit
            || !std::ptr::eq(vm.program(), self.program.as_ref())
            || vm.ip() != self.post_call_ip
            || vm.call_depth() != 2
            || vm.execution_frames() != std::slice::from_ref(&self.frame)
            || self.frame.continuation != vm::vm::VmFrameContinuation::ReturnToHost
            || vm.stack().len() != self.frame.operand_stack_base
        {
            return false;
        }
        let Some(locals) = vm.locals().get(self.frame.local_base..) else {
            return false;
        };
        locals.len() == self.frame.local_count
            && matches!(locals.get(self.parameter_slot), Some(Value::Float(value)) if value.to_bits() == self.caller_bits)
            && matches!(locals.get(self.self_slot), Some(Value::Callable(this)) if std::ptr::eq(Arc::as_ptr(this), self.issued.as_ptr()))
    }

    fn hit_in(vm: &mut Vm) -> bool {
        // Snapshot only an armed scope's marker; the VM and its scope
        // cannot be borrowed together through Core's mutable scope accessor.
        let expected = vm.execution_scope().scope_state::<Self>().cloned();
        let Some(expected) = expected else {
            return false;
        };
        if !expected.matches(vm) {
            return false;
        }
        let mut host = vm.host_context();
        if !host
            .scope_state::<LuaHeap>()
            .is_some_and(LuaHeap::scheduler_finalizer_open)
        {
            return false;
        }
        let Some(fault) = host.scope_state_mut::<Self>() else {
            return false;
        };
        fault.hit = true;
        true
    }
}

impl HostOwnedFunction for Adapter {
    fn call(&mut self, call: &mut OwnedHostCall<'_>) -> Result<CallOutcome, VmError> {
        let args = call.args().to_vec();
        if matches!(self.op, Op::ConcatStrings) {
            let [Value::String(left), Value::String(right)] = args.as_slice() else {
                return Err(fault("concat_strings requires two Lua strings"));
            };
            let len = left
                .len()
                .checked_add(right.len())
                .filter(|len| *len <= CONCAT_MAX_BYTES)
                .ok_or_else(|| {
                    fault(format!(
                        "Lua string concatenation exceeds {CONCAT_MAX_BYTES} bytes"
                    ))
                })?;
            let mut result = String::with_capacity(len);
            result.push_str(left);
            result.push_str(right);
            return Ok(CallOutcome::Return(CallReturn::one(Value::string(result))));
        }
        let vm = call.vm();
        #[cfg(test)]
        if matches!(self.op, Op::NewTable) && args.is_empty() && CloseChildNewTableFault::hit_in(vm)
        {
            return Err(fault(CloseChildNewTableFault::MESSAGE));
        }
        if let (Op::ReadPendingTable, [owner, Value::Float(key)]) = (self.op, args.as_slice()) {
            let value = read_pending_table(vm, owner, *key)?;
            return Ok(CallOutcome::Return(CallReturn::one(value)));
        }
        if let (Op::InstallUserdataGc, [id, metatable, finalizer]) = (self.op, args.as_slice()) {
            install_userdata_gc(vm, id, metatable, finalizer)?;
            return Ok(CallOutcome::Return(CallReturn::one(Value::Null)));
        }
        if let (Op::CollectPendingFinalizers, [id]) = (self.op, args.as_slice()) {
            let value = collect_pending_finalizers(vm, id)?;
            return Ok(CallOutcome::Return(CallReturn::one(value)));
        }
        if let (Op::FinishFinalizerHandoff, [id]) = (self.op, args.as_slice()) {
            finish_finalizer_handoff(vm, id)?;
            return Ok(CallOutcome::Return(CallReturn::one(Value::Null)));
        }
        if let (Op::IssueRootedFinalizer, [id]) = (self.op, args.as_slice()) {
            let callable = issue_rooted_finalizer(vm, id)?;
            return Ok(CallOutcome::Return(CallReturn::one(Value::Callable(
                callable,
            ))));
        }
        if let (Op::CompleteRootedFinalizer, [id, result]) = (self.op, args.as_slice()) {
            complete_rooted_finalizer(vm, id, result)?;
            return Ok(CallOutcome::Return(CallReturn::one(Value::Null)));
        }
        if let (Op::RetireRootedFinalizer, [id]) = (self.op, args.as_slice()) {
            retire_rooted_finalizer(vm, id)?;
            return Ok(CallOutcome::Return(CallReturn::one(Value::Null)));
        }
        if let (Op::GetRootedFinalizerMetatable, [id]) = (self.op, args.as_slice()) {
            let value = get_rooted_finalizer_metatable(vm, id)?;
            return Ok(CallOutcome::Return(CallReturn::one(value)));
        }
        if let (Op::ReadRetainedFinalizerUserdata, [table, Value::Float(key)]) =
            (self.op, args.as_slice())
        {
            let value = read_retained_finalizer_userdata(vm, table, *key)?;
            return Ok(CallOutcome::Return(CallReturn::one(value)));
        }
        if let (Op::AllocFreshFinalizerUserdata, [table, Value::Float(key), id]) =
            (self.op, args.as_slice())
        {
            alloc_fresh_finalizer_userdata(vm, table, *key, id)?;
            return Ok(CallOutcome::Return(CallReturn::one(Value::Null)));
        }
        if let (Op::ClearRetainedFinalizerEdge, [table, Value::Float(key)]) =
            (self.op, args.as_slice())
        {
            clear_retained_finalizer_edge(vm, table, *key)?;
            return Ok(CallOutcome::Return(CallReturn::one(Value::Null)));
        }
        if let (Op::SelectFreshFinalizer, [id]) = (self.op, args.as_slice()) {
            let count = select_fresh_finalizer(vm, id)?;
            return Ok(CallOutcome::Return(CallReturn::one(count)));
        }
        if let (Op::GcOption, [option, data]) = (self.op, args.as_slice()) {
            let mut host = vm.host_context();
            let value = collectgarbage_option(&mut host, Some(option), Some(data))?;
            return Ok(CallOutcome::Return(CallReturn::one(value)));
        }
        if let (Op::GcOptionAbsent, [option]) = (self.op, args.as_slice()) {
            let mut host = vm.host_context();
            let value = collectgarbage_option(&mut host, Some(option), None)?;
            return Ok(CallOutcome::Return(CallReturn::one(value)));
        }
        if let (Op::GcStep, [data, roots]) = (self.op, args.as_slice()) {
            let mut host = vm.host_context();
            // A file whose first statement is a step has no runtime yet; the
            // ordinary entry bootstraps it before any heap is inspected.
            let _ = runtime_collection(&mut host)?;
            let tables = step_root_tables(&host, roots)?;
            let value = collectgarbage_step(&mut host, Some(data), SchedulerRoots::Exact(&tables))?;
            return Ok(CallOutcome::Return(CallReturn::one(value)));
        }
        if let (Op::GcStepAbsent, [roots]) = (self.op, args.as_slice()) {
            let mut host = vm.host_context();
            let _ = runtime_collection(&mut host)?;
            let tables = step_root_tables(&host, roots)?;
            let value = collectgarbage_step(&mut host, None, SchedulerRoots::Exact(&tables))?;
            return Ok(CallOutcome::Return(CallReturn::one(value)));
        }
        if let (Op::Collect, [roots]) = (self.op, args.as_slice()) {
            // The certified post-retirement reclamation owns the ordinary
            // collection at its recorded site. Every other collection keeps
            // the generic path below.
            let reclaiming = vm
                .host_context()
                .scope_state::<RuntimeState>()
                .is_some_and(|state| {
                    matches!(
                        state.finalizer,
                        FinalizerState::FreshRetired {
                            reclaim: Some(_),
                            ..
                        }
                    )
                });
            if reclaiming {
                let value = reclaim_fresh_rooted_finalizer(vm, roots)?;
                return Ok(CallOutcome::Return(CallReturn::one(value)));
            }
        }
        if let (Op::SetNumberUserdata, [table, Value::Float(key), id]) = (self.op, args.as_slice())
        {
            let value = store_number_userdata(vm, table, *key, id)?;
            return Ok(CallOutcome::Return(CallReturn::one(value)));
        }
        if let (Op::AllocUserdataLocal, [id @ Value::Float(number)]) = (self.op, args.as_slice())
            && vm.call_depth() == 2
        {
            let (alloc_ip, alloc_depth) = (vm.ip(), vm.call_depth());
            // The second round replaces the peer binding only at its certified
            // child call site, exactly once, and only after the new typed
            // token has been published.
            if let Some(value) = second_peer_reallocation(vm, id, *number, alloc_ip, alloc_depth)? {
                return Ok(CallOutcome::Return(CallReturn::one(value)));
            }
            let mut host = vm.host_context();
            let peer = match host
                .scope_state::<RuntimeState>()
                .map(|state| state.finalizer)
            {
                // The peer binding is certified with the completion site and
                // travels with the fresh dispatch instead of becoming a new
                // constant.
                Some(FinalizerState::CompletionIssued { site, .. }) => site.reclaim_peer,
                _ => None,
            };
            if peer.is_some_and(|peer| *number == f64::from(peer)) {
                // Preserve the child call and binding. This peer has a typed
                // token, while newproxy(false) still has no finalizer.
                let value = alloc_typed_userdata_local(&mut host, id)?;
                return Ok(CallOutcome::Return(CallReturn::one(value)));
            }
        }
        if let (Op::NewTableAtSafepoint, [roots]) = (self.op, args.as_slice()) {
            let mut host = vm.host_context();
            let collection = runtime_collection(&mut host)?;
            let tables = allocation_safepoint_roots(&mut host, roots)?;
            let value = if matches!(collection, Collection::Disabled) {
                heap::publish_guest(&mut host).map_err(heap_fault)?
            } else {
                heap::publish_with_safepoint_roots(&mut host, SchedulerRoots::Exact(&tables))
                    .map_err(heap_fault)?
            };
            return Ok(CallOutcome::Return(CallReturn::one(value)));
        }
        let mut host = vm.host_context();
        if matches!(self.op, Op::PackTable | Op::PackTableText) {
            let text = matches!(self.op, Op::PackTableText);
            let value = pack_table(&mut host, args.as_slice(), text)?;
            return Ok(CallOutcome::Return(CallReturn::one(value)));
        }
        let collection = runtime_collection(&mut host)?;
        let value = match (self.op, args.as_slice()) {
            (Op::NewTable, []) => heap::publish_guest(&mut host).map_err(heap_fault)?,
            (Op::SetEdge, [from, key, to]) => set_edge(&mut host, from, key, to)?,
            (Op::SetMetatable, [owner, metatable]) => set_metatable(&mut host, owner, metatable)?,
            (Op::Collect, [roots]) => collect(&mut host, roots, collection)?,
            (Op::CollectCount, []) => collect_count(&host)?,
            (Op::ReadNumber, [owner, Value::Float(key)]) => read_number(&host, owner, *key)?,
            (Op::ReadNamedNumber, [owner, Value::String(key)]) => {
                read_named_number(&host, owner, key)?
            }
            (Op::RawLen, [value]) => raw_len(&host, value)?,
            (Op::RawGetObject, [owner, key]) => raw_get_object(&host, owner, key)?,
            (Op::NextIsEmpty, [owner]) => next_is_empty(&host, owner)?,
            (Op::AllocUserdataLocal, [id]) => alloc_userdata_local(&mut host, id)?,
            (Op::AllocFinalizableUserdataLocal, [id]) => alloc_typed_userdata_local(&mut host, id)?,
            (Op::UserdataRawEqualNumber, [table, Value::Float(key), id]) => {
                userdata_rawequal_number(&host, table, *key, id)?
            }
            (
                Op::ReturnScalar,
                [value @ (Value::Float(_) | Value::String(_) | Value::Bool(_) | Value::Null)],
            ) => value.clone(),
            (Op::ReturnScalar, [_]) => return Err(fault("return_scalar requires a Lua scalar")),
            (op, _) => return Err(fault(format!("invalid argument count for {}", op.name()))),
        };
        Ok(CallOutcome::Return(CallReturn::one(value)))
    }
}

fn fault(message: impl Into<String>) -> VmError {
    VmError::HostError(message.into())
}

fn heap_fault(error: HeapError) -> VmError {
    fault(error.to_string())
}

fn checked_heap<'a>(host: &'a HostContext<'_>) -> Result<&'a LuaHeap, VmError> {
    host.scope_state::<LuaHeap>()
        .ok_or_else(|| fault("Lua host owner heap is not installed"))
}

fn checked_table(heap: &LuaHeap, value: &Value, error: &'static str) -> Result<TableRef, VmError> {
    match heap.guest_class(value) {
        GuestClass::Table(table) => Ok(table),
        _ => Err(fault(error)),
    }
}

fn userdata_id(value: &Value) -> Result<u32, VmError> {
    if let Value::Float(id) = value
        && *id >= 0.0
        && *id < f64::from(USERDATA_LOCAL_LIMIT)
        && id.fract() == 0.0
    {
        return Ok(*id as u32);
    }
    Err(fault("invalid userdata local ID"))
}

fn userdata_locals<'a>(host: &'a HostContext<'_>) -> Result<&'a UserdataLocals, VmError> {
    host.scope_state::<UserdataLocals>()
        .ok_or_else(|| fault("Lua userdata locals are not installed"))
}

#[cfg(test)]
pub(crate) fn userdata_local_tokens<'a>(
    host: &'a HostContext<'_>,
) -> &'a HashMap<u32, UserdataRef> {
    &userdata_locals(host).unwrap().0
}

fn alloc_userdata_local(host: &mut HostContext<'_>, id: &Value) -> Result<Value, VmError> {
    alloc_userdata(host, id, |host| {
        heap::with_heap(host, |heap| {
            let token = heap.alloc_userdata()?;
            heap.require_userdata(token)?;
            Ok(token)
        })
    })
}

fn alloc_typed_userdata_local(host: &mut HostContext<'_>, id: &Value) -> Result<Value, VmError> {
    alloc_userdata(host, id, |host| {
        heap::require_no_userdata_reservation(host)?;
        heap::publish_userdata(host)
    })
}

// The second round rebinds the peer local to a new typed, non-finalizable
// userdata. It is legal only at the child allocation site certified with the
// second issuance, only once per round, and the previous binding is replaced
// only after the new typed token has been published.
fn second_peer_reallocation(
    vm: &mut Vm,
    id: &Value,
    number: f64,
    alloc_ip: usize,
    alloc_depth: usize,
) -> Result<Option<Value>, VmError> {
    let mut host = vm.host_context();
    let (peer, certified_ip, spent) = match host.scope_state::<RuntimeState>() {
        Some(state) => match &state.finalizer {
            FinalizerState::FreshDispatchIssued {
                peer,
                site,
                peer_reallocated,
                ..
            } => (*peer, site.peer_alloc_post_ip, *peer_reallocated),
            _ => return Ok(None),
        },
        None => return Ok(None),
    };
    if !peer.is_some_and(|peer| number == f64::from(peer)) {
        return Ok(None);
    }
    if alloc_depth != 2 {
        return Err(fault(
            "fresh peer reallocation requires the recorded child stack depth",
        ));
    }
    if spent {
        return Err(fault("fresh peer reallocation is already spent"));
    }
    if certified_ip != Some(alloc_ip) {
        return Err(fault(
            "fresh peer reallocation requires the certified child allocation site",
        ));
    }
    let value = reallocate_typed_userdata_local(&mut host, id)?;
    match &mut host
        .scope_state_mut::<RuntimeState>()
        .expect("checked fresh owner")
        .finalizer
    {
        FinalizerState::FreshDispatchIssued {
            peer_reallocated, ..
        } => *peer_reallocated = true,
        _ => unreachable!("checked fresh dispatch"),
    }
    Ok(Some(value))
}

fn reallocate_typed_userdata_local(
    host: &mut HostContext<'_>,
    id: &Value,
) -> Result<Value, VmError> {
    let id = userdata_id(id)?;
    if host.scope_state::<UserdataLocals>().is_none() {
        return Err(fault("Lua userdata locals are not installed"));
    }
    let token = (|| {
        heap::require_no_userdata_reservation(host)?;
        heap::publish_userdata(host)
    })()
    .map_err(heap_fault)?;
    host.scope_state_mut::<UserdataLocals>()
        .expect("checked userdata locals")
        .0
        .insert(id, token);
    Ok(Value::Null)
}

fn alloc_userdata(
    host: &mut HostContext<'_>,
    id: &Value,
    issue: impl FnOnce(&mut HostContext<'_>) -> Result<UserdataRef, HeapError>,
) -> Result<Value, VmError> {
    let id = userdata_id(id)?;
    if userdata_locals(host)?.0.contains_key(&id) {
        return Err(fault("duplicate userdata local allocation"));
    }
    let token = issue(host).map_err(heap_fault)?;
    host.scope_state_mut::<UserdataLocals>()
        .ok_or_else(|| fault("Lua userdata locals are not installed"))?
        .0
        .insert(id, token);
    Ok(Value::Null)
}

fn checked_userdata_local(
    host: &HostContext<'_>,
    heap: &LuaHeap,
    id: &Value,
) -> Result<UserdataRef, VmError> {
    let id = userdata_id(id)?;
    let token = *userdata_locals(host)?
        .0
        .get(&id)
        .ok_or_else(|| fault("missing userdata local"))?;
    heap.require_userdata(token).map_err(heap_fault)?;
    Ok(token)
}

// The compiler harness holds the only permit runner. These helpers expose
// neither a host adapter nor writable access to its installed graph.
#[cfg(test)]
pub(crate) struct CloseRootOrigin {
    arena: u64,
    heap: *const LuaHeap,
}

#[cfg(test)]
impl CloseRootOrigin {
    pub(crate) fn bind(program: Arc<vm::Program>) -> Result<(Vm, Self), VmError> {
        let mut vm = Vm::new_shared_with_jit_config(
            program,
            vm::JitConfig {
                enabled: false,
                ..vm::JitConfig::default()
            },
        );
        let mut registry = HostFunctionRegistry::empty();
        register(&mut registry)?;
        registry.bind_vm_cached(&mut vm)?;
        install(&mut vm, Collection::Enabled)?;
        let host = vm.host_context();
        if !host.is_scope_active() || host.scope_state::<RuntimeState>().is_none() {
            return Err(fault("close permit requires an active original owner"));
        }
        let origin = Self {
            arena: host.execution_scope().resources().arena_id(),
            heap: std::ptr::from_ref(checked_heap(&host)?),
        };
        Ok((vm, origin))
    }

    fn original_heap<'a>(&self, host: &'a HostContext<'_>) -> Result<&'a LuaHeap, VmError> {
        if !host.is_scope_active()
            || host.execution_scope().resources().arena_id() != self.arena
            || host.scope_state::<RuntimeState>().is_none()
        {
            return Err(fault("close permit original active arena"));
        }
        let heap = checked_heap(host)?;
        if !std::ptr::eq(heap, self.heap) {
            return Err(fault("close permit original heap"));
        }
        Ok(heap)
    }

    pub(crate) fn check(&self, vm: &mut Vm) -> Result<(), VmError> {
        self.original_heap(&vm.host_context()).map(|_| ())
    }

    pub(crate) fn arm_original_metatable_close(
        &self,
        vm: &mut Vm,
        graph: &CloseRootGraph,
    ) -> Result<OriginalMetatableClose, VmError> {
        let mut host = vm.host_context();
        let heap = self.original_heap(&host)?;
        if heap.published_token(graph.metatable).map_err(heap_fault)? != graph.raw {
            return Err(fault("close permit original published token changed"));
        }
        let handle = graph.metatable_handle()?;
        let mut token = host
            .borrow_resource_mut_with_key::<heap::LuaTableResource>(
                handle,
                &heap::LuaTableResource::key(),
            )
            .map_err(|error| fault(format!("close permit original metatable token: {error}")))?;
        if token.handle() != handle || token.get().table() != graph.metatable {
            return Err(fault("close permit original metatable token identity"));
        }
        let probe = token
            .get()
            .arm_close_probe()
            .ok_or_else(|| fault("close permit original metatable probe already attached"))?;
        Ok(OriginalMetatableClose {
            arena: self.arena,
            handle,
            table: graph.metatable,
            probe,
        })
    }

    pub(crate) fn observe(&self, vm: &mut Vm, bits: u64) -> Result<CloseRootGraph, VmError> {
        let host = vm.host_context();
        let heap = self.original_heap(&host)?;
        let binding = Value::Float(f64::from_bits(bits));
        let id = userdata_id(&binding)?;
        let userdata = checked_userdata_local(&host, heap, &binding)?;
        if !matches!(
            heap.published_userdata_token(userdata),
            Err(HeapError::StaleHandle)
        ) {
            return Err(fault("close permit expected bare userdata without token"));
        }
        let (metatable, closure, callable) =
            heap::observe_installed_userdata_gc(heap, userdata).map_err(heap_fault)?;
        let raw = heap.published_token(metatable).map_err(heap_fault)?;
        let handle = ResourceHandle::from_raw(raw).map_err(|error| fault(error.to_string()))?;
        let token = host
            .borrow_resource_with_key::<heap::LuaTableResource>(
                handle,
                &heap::LuaTableResource::key(),
            )
            .map_err(|error| fault(format!("close permit metatable token: {error}")))?;
        if token.get().table() != metatable {
            return Err(fault("close permit token payload"));
        }
        Ok(CloseRootGraph {
            bits,
            id,
            userdata,
            metatable,
            closure,
            raw,
            callable,
        })
    }
}

#[cfg(test)]
pub(crate) struct OriginalMetatableClose {
    pub(crate) arena: u64,
    pub(crate) handle: ResourceHandle,
    pub(crate) table: TableRef,
    pub(crate) probe: heap::TableCloseProbe,
}

#[cfg(test)]
#[derive(Debug)]
pub(crate) struct CloseRootGraph {
    bits: u64,
    id: u32,
    userdata: UserdataRef,
    metatable: TableRef,
    closure: heap::ClosureRef,
    raw: u64,
    callable: Arc<CallableValue>,
}

#[cfg(test)]
impl PartialEq for CloseRootGraph {
    fn eq(&self, other: &Self) -> bool {
        self.bits == other.bits
            && self.id == other.id
            && self.userdata == other.userdata
            && self.metatable == other.metatable
            && self.closure == other.closure
            && self.raw == other.raw
            && Arc::ptr_eq(&self.callable, &other.callable)
    }
}

#[cfg(test)]
impl CloseRootGraph {
    pub(crate) fn metatable_handle(&self) -> Result<ResourceHandle, VmError> {
        ResourceHandle::from_raw(self.raw).map_err(|error| fault(error.to_string()))
    }

    pub(crate) fn into_observation(self) -> (Arc<CallableValue>, Value) {
        (self.callable, Value::Float(f64::from_bits(self.bits)))
    }
}

fn install_userdata_gc(
    vm: &mut Vm,
    id: &Value,
    metatable: &Value,
    finalizer: &Value,
) -> Result<(), VmError> {
    let Value::Callable(callable) = finalizer else {
        return Err(fault("userdata finalizer requires a callable"));
    };
    require_issued_finalizer(vm, callable)?;
    let mut host = vm.host_context();
    let heap = checked_heap(&host)?;
    let userdata = checked_userdata_local(&host, heap, id)?;
    let metatable = checked_table(
        heap,
        metatable,
        "userdata finalizer requires an issued Lua metatable",
    )?;
    heap::with_heap(&mut host, |heap| {
        heap.install_userdata_gc(userdata, metatable, Arc::clone(callable))
    })
    .map_err(heap_fault)
}

fn require_issued_finalizer(vm: &Vm, callable: &Arc<CallableValue>) -> Result<(), VmError> {
    let program = vm.program();
    let valid = callable.kind == CallableKind::FunctionItem
        && callable.env.is_none()
        && program
            .callable_prototypes
            .get(callable.prototype_id as usize)
            .is_some_and(|prototype| {
                prototype.kind == callable.kind
                    && matches!(prototype.target, CallableTarget::ScriptFunction(_))
                    && prototype.arity == 1
                    && prototype.capture_slots.is_empty()
                    && prototype.capture_source_slots.is_empty()
                    && prototype.capture_modes.is_empty()
                    && matches!(&prototype.schema, Some(TypeSchema::Callable { params, result })
                    if params == &[TypeSchema::Float] && **result == TypeSchema::Bytes)
            }) && program.root_callable_bindings.iter().any(|binding| {
        binding.prototype_id == callable.prototype_id
            && matches!(vm.locals().get(binding.local_slot as usize), Some(Value::Callable(issued))
                    if Arc::ptr_eq(issued, callable))
    });
    if !valid {
        return Err(fault(
            "userdata finalizer requires the VM-issued zero-capture function",
        ));
    }
    Ok(())
}

fn collect_pending_finalizers(vm: &mut Vm, id: &Value) -> Result<Value, VmError> {
    let local = userdata_id(id)?;
    let (publication, callable) = {
        let mut host = vm.host_context();
        if matches!(runtime_collection(&mut host)?, Collection::Disabled) {
            return Err(fault("finalizer collection is disabled"));
        }
        let heap = checked_heap(&host)?;
        let userdata = checked_userdata_local(&host, heap, id)?;
        if userdata_locals(&host)?.0.len() != 1 {
            return Err(fault(
                "finalizer collection requires one issued userdata local",
            ));
        }
        let publication =
            heap::FinalizerPublication::preflight(&host, userdata).map_err(heap_fault)?;
        let callable = heap
            .closure_callable(publication.closure())
            .map_err(heap_fault)?;
        (publication, callable)
    };
    require_issued_finalizer(vm, &callable)?;
    drop(callable);

    let mut host = vm.host_context();
    if !matches!(
        heap::collect_pending_finalizers(&mut host).map_err(heap_fault)?,
        heap::PublishedBoundary::Published { .. }
    ) {
        return Err(fault("finalizer collection did not stop at Published"));
    }
    let count = publication.observe(&host).map_err(heap_fault)?;
    host.scope_state_mut::<RuntimeState>()
        .expect("publication requires an installed owner")
        .finalizer = FinalizerState::Published(local, publication);
    Ok(Value::Float(count as f64))
}

fn finish_finalizer_handoff(vm: &mut Vm, id: &Value) -> Result<(), VmError> {
    match vm
        .host_context()
        .scope_state::<RuntimeState>()
        .map(|state| state.finalizer)
    {
        Some(FinalizerState::FreshPublished { .. }) => {
            return finish_fresh_finalizer_handoff(vm, id);
        }
        Some(FinalizerState::FreshResumedPending { .. }) => {
            return Err(fault("fresh handoff already consumed the parked sweep"));
        }
        Some(FinalizerState::FreshHandedOff { .. }) => {
            return Err(fault("fresh finalizer already handed off"));
        }
        Some(FinalizerState::FreshDispatchIssued { .. }) => {
            return Err(fault("fresh finalizer already handed off"));
        }
        Some(FinalizerState::FreshCompleted { .. } | FinalizerState::FreshRetired { .. }) => {
            return Err(fault("fresh finalizer already completed"));
        }
        Some(FinalizerState::FreshReclaimed { .. }) => {
            return Err(fault("fresh finalizer already reclaimed"));
        }
        _ => {}
    }
    let (local, publication, callable) = {
        let host = vm.host_context();
        let (local, publication) = match host
            .scope_state::<RuntimeState>()
            .map(|state| state.finalizer)
        {
            Some(FinalizerState::Published(expected, publication))
                if expected == userdata_id(id)? =>
            {
                (expected, publication)
            }
            Some(
                FinalizerState::HandedOff { .. }
                | FinalizerState::DispatchIssued
                | FinalizerState::CompletionIssued { .. }
                | FinalizerState::Completed
                | FinalizerState::RetirementReady { .. }
                | FinalizerState::Retired { .. },
            ) => {
                return Err(fault("finalizer already handed off"));
            }
            _ => return Err(fault("handoff requires a matching publication")),
        };
        let heap = checked_heap(&host)?;
        if userdata_locals(&host)?.0.len() != 1
            || checked_userdata_local(&host, heap, id)? != publication.userdata()
        {
            return Err(heap_fault(HeapError::TokenMismatch));
        }
        publication.observe(&host).map_err(heap_fault)?;
        let callable = heap
            .closure_callable(publication.closure())
            .map_err(heap_fault)?;
        (local, publication, callable)
    };
    require_issued_finalizer(vm, &callable)?;
    drop(callable);

    let mut host = vm.host_context();
    if !matches!(
        heap::resume_published_sweep(&mut host, u64::MAX).map_err(heap_fault)?,
        heap::PublishedResume::Completed(_)
    ) {
        return Err(fault("finalizer handoff did not finish the parked sweep"));
    }
    let result = publication.take_into_new_roots(&mut host);
    // The owner was checked above and the sweep and take only mutate the heap
    // and its resources. No fallible step follows the queue/root commit.
    host.scope_state_mut::<RuntimeState>()
        .expect("handoff requires an installed owner")
        .finalizer = match result {
        Ok((action, frame)) => FinalizerState::HandedOff {
            local,
            publication,
            action,
            frame,
        },
        Err(_) => FinalizerState::Idle,
    };
    result.map(|_| ()).map_err(heap_fault)
}

// The second handoff is a distinct arm: the first publication is already
// completed, released, and closed, while the fresh record is the only
// published queue entry parked at Release cursor 0.
fn finish_fresh_finalizer_handoff(vm: &mut Vm, id: &Value) -> Result<(), VmError> {
    let (original, publication, site) = match vm
        .host_context()
        .scope_state::<RuntimeState>()
        .map(|state| state.finalizer)
    {
        Some(FinalizerState::FreshPublished {
            original,
            publication,
            site,
        }) => (original, publication, site),
        _ => {
            return Err(fault(
                "fresh handoff requires the sealed second publication",
            ));
        }
    };
    if vm.call_depth() != 1 || vm.ip() != site.post_ip {
        return Err(fault(
            "fresh handoff requires the recorded post-publication site",
        ));
    }
    if userdata_id(id)? != site.local || publication.userdata() != site.fresh {
        return Err(fault(
            "fresh handoff requires the published fresh userdata ID",
        ));
    }
    if original.publication.metatable() != publication.metatable()
        || original.publication.closure() != publication.closure()
    {
        return Err(fault("fresh handoff requires the shared finalizer graph"));
    }
    let callable = {
        let host = vm.host_context();
        let heap = checked_heap(&host)?;
        if checked_userdata_local(&host, heap, id)? != site.fresh
            || heap
                .published_userdata_token(site.fresh)
                .map_err(heap_fault)?
                != publication.raw()
            || heap.userdata_metatable(site.fresh).map_err(heap_fault)? != Some(site.metatable)
        {
            return Err(fault("fresh handoff requires the published fresh token"));
        }
        // One published record, saved Release at cursor 0, no roots, and the
        // exact raw token/metatable/closure graph travel with this snapshot.
        publication.observe(&host).map_err(heap_fault)?;
        check_original_finalizer(&host, original)?;
        heap.closure_callable(publication.closure())
            .map_err(heap_fault)?
    };
    require_issued_finalizer(vm, &callable)?;
    drop(callable);

    let mut host = vm.host_context();
    if !matches!(
        heap::resume_published_sweep(&mut host, u64::MAX).map_err(heap_fault)?,
        heap::PublishedResume::Completed(_)
    ) {
        return Err(fault("fresh handoff did not finish the parked sweep"));
    }
    // The saved tail is gone from here on. Record the honest intermediate
    // state before the real two-slot take, so a refused take is neither Idle
    // nor a second Release-parked publication.
    host.scope_state_mut::<RuntimeState>()
        .expect("fresh handoff requires an installed owner")
        .finalizer = FinalizerState::FreshResumedPending {
        original,
        publication,
        site,
    };
    let (pending, published) = heap::pending_finalizer_watermark(&host).map_err(heap_fault)?;
    if !fresh_handoff_resumed(&host, site, publication, pending, published)? {
        return Err(fault(
            "fresh handoff requires the completed release of the settled original",
        ));
    }
    let result = publication.take_into_new_roots(&mut host);
    match result {
        Ok((action, frame)) => {
            host.scope_state_mut::<RuntimeState>()
                .expect("fresh handoff requires an installed owner")
                .finalizer = FinalizerState::FreshHandedOff {
                local: site.local,
                publication,
                action,
                frame,
                site,
            };
            let (pending, published) =
                heap::pending_finalizer_watermark(&host).map_err(heap_fault)?;
            fresh_handoff_rooted(&host, site, publication, action, frame, pending, published)
        }
        Err(error) => Err(heap_fault(error)),
    }
}

fn check_original_finalizer(
    host: &HostContext<'_>,
    original: OriginalFinalizer,
) -> Result<(), VmError> {
    let heap = checked_heap(host)?;
    let userdata = original.publication.userdata();
    let metatable = original.publication.metatable();
    if original.action.userdata != userdata
        || original.action.action
            != heap::PendingFinalizerAction::Closure(original.publication.closure())
        || original.action.roots_written != 2
        || userdata_locals(host)?.0.get(&original.local) != Some(&userdata)
        || heap.finalizer_flags(userdata).map_err(heap_fault)? != (false, true)
        || !heap.userdata_alive(userdata)
        || heap.userdata_metatable(userdata).map_err(heap_fault)? != Some(metatable)
        || !heap::typed_userdata_closed(host, original.publication.raw()).map_err(heap_fault)?
    {
        return Err(fault("fresh handoff requires the settled first finalizer"));
    }
    Ok(())
}

fn fresh_handoff_resumed(
    host: &HostContext<'_>,
    site: FreshHandoffSite,
    publication: heap::FinalizerPublication,
    pending: usize,
    published: usize,
) -> Result<bool, VmError> {
    let heap = checked_heap(host)?;
    let old = site.original;
    Ok((pending, published) == (1, 1)
        && heap.stats().collections == 3
        && heap.stats().live_roots == 0
        && heap.current_frame().is_none()
        && heap.finalizer_flags(site.fresh).map_err(heap_fault)? == (true, false)
        && heap.pending_finalizer_records()
            == [(
                publication.raw(),
                site.fresh.slot(),
                site.fresh.generation(),
            )]
        && !heap.userdata_alive(old)
        && !heap::typed_userdata_closed(host, publication.raw()).map_err(heap_fault)?)
}

fn fresh_handoff_rooted(
    host: &HostContext<'_>,
    site: FreshHandoffSite,
    publication: heap::FinalizerPublication,
    action: heap::TakenPendingFinalizer,
    frame: heap::RootFrameId,
    pending: usize,
    published: usize,
) -> Result<(), VmError> {
    let heap = checked_heap(host)?;
    if (pending, published) != (0, 0)
        || action.userdata != site.fresh
        || action.action != heap::PendingFinalizerAction::Closure(publication.closure())
        || action.roots_written != 2
        || heap.current_frame() != Some(frame)
        || (heap.stats().root_slots, heap.stats().live_roots) != (2, 2)
        || heap.rooted_userdata(frame, 0).map_err(heap_fault)? != Some(site.fresh)
        || heap.rooted_closure(frame, 1).map_err(heap_fault)? != Some(publication.closure())
        || heap.finalizer_flags(site.fresh).map_err(heap_fault)? != (false, true)
        || frame.parts().1 == site.original_frame_generation
        || heap::typed_userdata_closed(host, publication.raw()).map_err(heap_fault)?
    {
        return Err(fault(
            "fresh handoff requires the fresh two-slot owner frame",
        ));
    }
    Ok(())
}

fn issue_rooted_finalizer(vm: &mut Vm, id: &Value) -> Result<Arc<CallableValue>, VmError> {
    let id_local = userdata_id(id)?;
    if let Some(FinalizerState::FreshHandedOff {
        local,
        publication,
        action,
        frame,
        site,
    }) = vm
        .host_context()
        .scope_state::<RuntimeState>()
        .map(|state| state.finalizer)
        && local == site.local
    {
        return issue_fresh_finalizer_dispatch(vm, id, id_local, publication, action, frame, site);
    }
    let (callable, local, publication, action, frame) = {
        let host = vm.host_context();
        let (local, publication, action, frame) = match host
            .scope_state::<RuntimeState>()
            .map(|state| state.finalizer)
        {
            Some(FinalizerState::HandedOff {
                local,
                publication,
                action,
                frame,
            }) => (local, publication, action, frame),
            Some(
                FinalizerState::DispatchIssued
                | FinalizerState::CompletionIssued { .. }
                | FinalizerState::Completed
                | FinalizerState::RetirementReady { .. }
                | FinalizerState::Retired { .. }
                | FinalizerState::FreshPublished { .. }
                | FinalizerState::FreshResumedPending { .. }
                | FinalizerState::FreshHandedOff { .. }
                | FinalizerState::FreshDispatchIssued { .. }
                | FinalizerState::FreshCompleted { .. }
                | FinalizerState::FreshRetired { .. },
            ) => {
                return Err(fault("finalizer dispatch already issued"));
            }
            Some(FinalizerState::FreshReclaimed { .. }) => {
                return Err(fault("fresh finalizer already reclaimed"));
            }
            _ => return Err(fault("dispatch requires a finalizer handoff")),
        };
        let heap = checked_heap(&host)?;
        if id_local != local || checked_userdata_local(&host, heap, id)? != action.userdata {
            return Err(fault("dispatch requires the handed-off userdata ID"));
        }
        if action.userdata != publication.userdata()
            || action.action != heap::PendingFinalizerAction::Closure(publication.closure())
            || action.roots_written != 2
        {
            return Err(fault("dispatch requires the handed-off closure action"));
        }
        let callable = publication
            .rooted_callable(&host, frame)
            .map_err(heap_fault)?;
        (callable, local, publication, action, frame)
    };
    if vm.program().root_callable_bindings.len() != 1 {
        return Err(fault("dispatch requires one VM-issued root callable"));
    }
    require_issued_finalizer(vm, &callable)?;
    require_finalizer_dispatch(vm, id)?;
    let import_index = |op: Op| {
        vm.program()
            .imports
            .iter()
            .position(|import| import.name == op.name())
    };
    let retirement = import_index(Op::RetireRootedFinalizer);
    let collect = import_index(Op::Collect);
    let getter = import_index(Op::GetRootedFinalizerMetatable);
    let read = import_index(Op::ReadRetainedFinalizerUserdata);
    let fresh = import_index(Op::AllocFreshFinalizerUserdata);
    let continuation = ContinuationImports {
        retirement,
        collect,
        getter,
        read,
        fresh,
    };
    let state = if let Some(import) = import_index(Op::CompleteRootedFinalizer) {
        let mut site = completion_site(vm, id, import, continuation)
            .ok_or_else(|| fault("dispatch requires the sealed finalizer result consumer"))?;
        if let Some(slot) = site.metatable_root_slot {
            let issued = publication
                .rooted_metatable(&vm.host_context(), frame)
                .map_err(heap_fault)?;
            if !matches!((&issued, vm.locals().get(usize::from(slot))),
                (Value::Array(expected), Some(Value::Array(retained))) if Arc::ptr_eq(expected, retained))
            {
                return Err(fault(
                    "dispatch requires the retained finalizer metatable carrier",
                ));
            }
        }
        if let Some(getter) = getter {
            site.child_metatable = Some(
                child_metatable_site(vm.program(), import, getter, site)
                    .ok_or_else(|| fault("dispatch requires the sealed child metatable write"))?,
            );
        }
        FinalizerState::CompletionIssued {
            local,
            publication,
            action,
            frame,
            site,
        }
    } else if retirement.is_none() && collect.is_none() && getter.is_none() && read.is_none() {
        FinalizerState::DispatchIssued
    } else {
        return Err(fault(
            "dispatch requires the sealed finalizer result consumer",
        ));
    };
    let mut host = vm.host_context();
    enter_finalizer_callback(&mut host)?;
    host.scope_state_mut::<RuntimeState>()
        .expect("dispatch requires an installed owner")
        .finalizer = state;
    if let FinalizerState::CompletionIssued { site, .. } = state
        && let Some(fresh) = site.fresh
    {
        vm.host_context()
            .scope_state_mut::<RuntimeState>()
            .unwrap()
            .fresh = Some(FreshSite {
            alloc_ip: fresh.alloc_ip,
            clear_ip: fresh.clear_ip,
            select_ip: fresh.select_ip,
            handoff: fresh.handoff,
            dispatch: fresh.dispatch,
            completion: fresh.completion,
            retirement: fresh.retirement,
            reclaim: fresh.reclaim,
            peer: fresh.peer,
            child: site.child_metatable,
            peer_alloc_post_ip: site
                .child_metatable
                .and_then(|child| child.peer_alloc_post_ip),
            metatable: publication.metatable(),
            original: action.userdata,
            local: fresh.local,
            userdata: None,
            cleared: false,
        });
    }
    Ok(callable)
}

// The loan is for the sealed root continuation only, not a general callable
// getter. The pinned VM has advanced past the host Call's operands here.
fn require_finalizer_dispatch(vm: &Vm, id: &Value) -> Result<(), VmError> {
    let program = vm.program();
    let ip = vm.ip();
    // Stloc, Ldloc, Ldc, CallValue(1). Check that the callable is loaded
    // from the slot that receives this return, not from the lexical root.
    let tail = program.code.get(ip..ip.saturating_add(11));
    if vm.call_depth() == 1
        && let Some([store, dst, load, src, ldc, a, b, c, d, call, argc]) = tail
        && *store == OpCode::Stloc as u8
        && *load == OpCode::Ldloc as u8
        && dst == src
        && u16::from(*dst) != program.root_callable_bindings[0].local_slot
        && *ldc == OpCode::Ldc as u8
        && program
            .constants
            .get(u32::from_le_bytes([*a, *b, *c, *d]) as usize)
            == Some(id)
        && *call == OpCode::CallValue as u8
        && *argc == 1
    {
        return Ok(());
    }
    Err(fault("dispatch requires the staged rooted CallValue"))
}

// The second issuance reuses the same canonical import and the same staged
// dispatch shape as the first round, but the certified site and the fresh
// owner state replace the original handoff. Nothing is completed or retired.
fn issue_fresh_finalizer_dispatch(
    vm: &mut Vm,
    id: &Value,
    id_local: u32,
    publication: heap::FinalizerPublication,
    action: heap::TakenPendingFinalizer,
    frame: heap::RootFrameId,
    site: FreshHandoffSite,
) -> Result<Arc<CallableValue>, VmError> {
    let dispatch = site
        .dispatch
        .ok_or_else(|| fault("fresh dispatch requires the sealed second issuance"))?;
    let callable = {
        let host = vm.host_context();
        let heap = checked_heap(&host)?;
        if id_local != site.local || checked_userdata_local(&host, heap, id)? != action.userdata {
            return Err(fault("dispatch requires the handed-off userdata ID"));
        }
        if action.userdata != publication.userdata()
            || action.action != heap::PendingFinalizerAction::Closure(publication.closure())
            || action.roots_written != 2
            || publication.userdata() != site.fresh
        {
            return Err(fault("dispatch requires the handed-off closure action"));
        }
        // Empty queue, no saved tail or mark, the exact two-slot frame at its
        // current generation, the fresh slot, the closure slot, the raw token,
        // the settled flags and the installed gc graph all travel with this
        // proof.
        publication
            .rooted_callable(&host, frame)
            .map_err(heap_fault)?
    };
    if vm.program().root_callable_bindings.len() != 1 {
        return Err(fault("dispatch requires one VM-issued root callable"));
    }
    require_issued_finalizer(vm, &callable)?;
    require_finalizer_dispatch(vm, id)?;
    if vm.ip() != dispatch.post_ip() {
        return Err(fault(
            "fresh dispatch requires the recorded second issuance site",
        ));
    }
    let mut host = vm.host_context();
    enter_finalizer_callback(&mut host)?;
    host.scope_state_mut::<RuntimeState>()
        .expect("dispatch requires an installed owner")
        .finalizer = FinalizerState::FreshDispatchIssued {
        local: site.local,
        publication,
        action,
        frame,
        site,
        peer: site.peer,
        metatable_stage: site.child.map(|_| ChildMetatableStage::Getter),
        peer_reallocated: false,
    };
    Ok(callable)
}

// Called after the existing dispatch-prefix check. In the completion
// artifact, certify the straight-line dataflow from that CallValue to the
// owned consumer. Core may schedule synthetic local clears between uses.
#[derive(Clone, Copy)]
struct ContinuationImports {
    retirement: Option<usize>,
    collect: Option<usize>,
    getter: Option<usize>,
    read: Option<usize>,
    fresh: Option<usize>,
}

fn completion_site(
    vm: &Vm,
    id: &Value,
    import: usize,
    ContinuationImports {
        retirement,
        collect,
        getter,
        read,
        fresh,
    }: ContinuationImports,
) -> Option<CompletionSite> {
    let program = vm.program();
    let [child] = program.script_functions.as_slice() else {
        return None;
    };
    let import = u16::try_from(import).ok()?;
    let start = vm.ip();
    let code = program.code.get(start..child.entry_ip as usize)?;
    let callable_slot = *code.get(1)?;
    let callable_guard = fresh
        .is_some()
        .then_some(IssuedCallableGuard::binding_only());
    let mut tail = code.get(11..)?;
    skip_callable_clears(program, &mut tail, None, callable_guard)?;
    let [store, result_slot, rest @ ..] = tail else {
        return None;
    };
    if *store != OpCode::Stloc as u8
        || store_overwrites_issued_callable(program, callable_guard, *result_slot)
    {
        return None;
    }
    let result_slot = *result_slot;
    tail = rest;
    skip_callable_clears(program, &mut tail, Some(result_slot), callable_guard)?;
    let [ldc, a, b, c, d, rest @ ..] = tail else {
        return None;
    };
    if *ldc != OpCode::Ldc as u8
        || program
            .constants
            .get(u32::from_le_bytes([*a, *b, *c, *d]) as usize)
            != Some(id)
    {
        return None;
    }
    tail = rest;
    skip_callable_clears(program, &mut tail, Some(result_slot), callable_guard)?;
    let [load, src, rest @ ..] = tail else {
        return None;
    };
    if *load != OpCode::Ldloc as u8 || *src != result_slot {
        return None;
    }
    tail = rest;
    skip_callable_clears(program, &mut tail, Some(result_slot), callable_guard)?;
    let [call, lo, hi, argc, rest @ ..] = tail else {
        return None;
    };
    if *call != OpCode::Call as u8 || u16::from_le_bytes([*lo, *hi]) != import || *argc != 2 {
        return None;
    }
    let return_ip = start + (code.len() - rest.len());
    // The new outer binding precedes the scoped userdata (ID 1 instead
    // of 0). Each source layout must supply its own exact root packing.
    let collection_roots = match (retirement, collect, getter, id) {
        (None, None, _, _) | (Some(10), None, None, _) => None,
        (Some(10), Some(11), None, Value::Float(0.0)) => Some(CollectionRoots::Empty),
        (Some(10), Some(11), None | Some(12), Value::Float(1.0)) => {
            Some(CollectionRoots::Metatable)
        }
        _ => return None,
    };
    if let Some(read) = read {
        if !matches!(collection_roots, Some(CollectionRoots::Metatable)) {
            return None;
        }
        check_read_import(program, read, getter.is_some())?;
    }
    if fresh.is_some() {
        if fresh != Some(13)
            || read.is_some()
            || getter != Some(12)
            || !matches!(collection_roots, Some(CollectionRoots::Metatable))
        {
            return None;
        }
        check_fresh_imports(program)?;
    }
    if collection_roots.is_some() {
        check_reclaim_import(program, getter.is_some(), read.is_some(), fresh.is_some())?;
    }
    // Child peer declaration follows the four prior bindings, plus the outer
    // local in the metatable-root comparison.
    let child_peer = match collection_roots {
        None | Some(CollectionRoots::Empty) => 4,
        Some(CollectionRoots::Metatable) => 5,
    };
    // Only a retirement suffix reclaims a peer. The dispatch path keeps
    // reading `None` for the child-metatable-write stage; certification reads
    // the ordinal above instead.
    let reclaim_peer = collection_roots.is_some().then_some(child_peer);
    let mut metatable_root_slot = None;
    let mut read_return_ip = None;
    let mut fresh_offsets = None;
    let retirement_ip = if retirement.is_some() {
        let suffix = retirement_offset(
            program,
            id,
            rest,
            collection_roots,
            read,
            fresh.is_some(),
            callable_slot,
        )?;
        if let Some(root) = suffix.root {
            // Protect the retained carrier up to its final read: the terminal
            // guest read, the first-round clear, or — when the suffix carries a
            // reclamation site — the packing `Ldloc keep` that feeds the root
            // array of the second collection.
            let last_use = suffix.fresh.as_ref().map_or_else(
                || {
                    suffix
                        .read
                        .as_ref()
                        .map_or(root.offset, |read| read.load_offset)
                },
                |fresh| fresh.metatable_alias_bound,
            );
            check_metatable_alias(program, start, return_ip + last_use, root.slot)?;
            metatable_root_slot = Some(root.slot);
        }
        read_return_ip = suffix.read.map(|read| return_ip + read.return_offset);
        fresh_offsets = suffix.fresh.map(|fresh| FreshOffsets {
            alloc_ip: return_ip + fresh.alloc_ip,
            clear_ip: return_ip + fresh.clear_ip,
            metatable_alias_bound: return_ip + fresh.metatable_alias_bound,
            select_ip: return_ip + fresh.select_ip,
            handoff: fresh.handoff.map(|handoff| FreshHandoffOffset {
                post_ip: return_ip + handoff.post_ip,
            }),
            dispatch: fresh.dispatch.map(|dispatch| FreshDispatchOffset {
                tail_ip: return_ip + dispatch.tail_ip,
            }),
            completion: fresh.completion.map(|complete| FreshCompletionOffset {
                call_ip: return_ip + complete.call_ip,
                result_slot: complete.result_slot,
            }),
            retirement: fresh.retirement.map(|retirement| FreshRetirementOffset {
                call_ip: return_ip + retirement.call_ip,
            }),
            reclaim: fresh.reclaim.map(|reclaim| FreshReclaimOffset {
                clear_ip: return_ip + reclaim.clear_ip,
                call_ip: return_ip + reclaim.call_ip,
            }),
            peer: reclaim_peer,
            local: fresh.local,
        });
        Some(return_ip + suffix.return_offset)
    } else {
        None
    };
    Some(CompletionSite {
        _callable_slot: callable_slot,
        call_value_ip: start + 9,
        result_slot,
        _import: import,
        return_ip,
        retirement_ip,
        read_return_ip,
        child_peer,
        reclaim_peer,
        metatable_root_slot,
        child_metatable: None,
        fresh: fresh_offsets,
    })
}

/// A constant referenced by the exact child-body plan.
#[derive(Clone, Copy)]
enum ChildConstant {
    Number(f64),
    Null,
    Envelope,
}

/// One expected straight-line child instruction for the two-round artifact.
#[derive(Clone, Copy)]
enum ChildInsn {
    Ldc(ChildConstant),
    Ldloc(u8),
    Stloc(u8),
    Call(u16, u8),
    Ret,
}

fn child_constant_matches(expected: ChildConstant, value: &Value) -> bool {
    match (expected, value) {
        (ChildConstant::Number(expected), Value::Float(actual)) => {
            expected.to_bits() == actual.to_bits()
        }
        (ChildConstant::Null, Value::Null) => true,
        (ChildConstant::Envelope, Value::Bytes(bytes)) => bytes.as_slice() == [1, 2, 2, 0, 0, 255],
        _ => false,
    }
}

fn child_insn_matches(
    expected: ChildInsn,
    program: &vm::Program,
    op: OpCode,
    operands: &[u8],
) -> bool {
    match expected {
        ChildInsn::Ldc(constant) => {
            op == OpCode::Ldc
                && operands.len() == 4
                && program
                    .constants
                    .get(
                        u32::from_le_bytes([operands[0], operands[1], operands[2], operands[3]])
                            as usize,
                    )
                    .is_some_and(|value| child_constant_matches(constant, value))
        }
        ChildInsn::Ldloc(slot) => op == OpCode::Ldloc && operands == [slot],
        ChildInsn::Stloc(slot) => op == OpCode::Stloc && operands == [slot],
        ChildInsn::Call(target, argc) => {
            op == OpCode::Call
                && operands.len() == 3
                && u16::from_le_bytes([operands[0], operands[1]]) == target
                && operands[2] == argc
        }
        ChildInsn::Ret => op == OpCode::Ret && operands.is_empty(),
    }
}

// The finalizer loan is only safe when the child reaches the metatable getter
// and store unconditionally in both rounds. Certify the whole emitted child
// body as one exact straight-line plan: every opcode, operand, slot and
// constant value must match, so no branch, extra instruction, deleted
// assertion or relocated/rebound peer allocation can be interleaved. Every
// stage that carries a child runs this, not only the second issuance.
// Returns the certified peer allocation's post-call IP.
fn certify_child_body(
    program: &vm::Program,
    entry: usize,
    end: usize,
    getter: usize,
    param_slot: u8,
    peer: u32,
) -> Option<usize> {
    use ChildConstant::{Envelope, Null, Number};
    let one = Number(1.0);
    let peer = Number(f64::from(peer));
    let getter = u16::try_from(getter).ok()?;
    // The child frame is `proxy`, `t`, `other` and nothing else. Core may place
    // that frame at any base, so the three slots are pinned relative to the
    // parameter slot the prototype reports. The discarded store results land in
    // the last declared local's slot, exactly as in the earlier artifact.
    let table = param_slot.checked_add(1)?;
    let other = param_slot.checked_add(2)?;
    let discard = other;
    let expected = [
        ChildInsn::Call(1, 0), // new_table
        ChildInsn::Stloc(table),
        ChildInsn::Ldc(peer),  // newproxy(false) binding ID
        ChildInsn::Call(2, 1), // alloc_userdata_local: the peer
        ChildInsn::Stloc(other),
        ChildInsn::Ldc(Null),
        ChildInsn::Stloc(other),
        ChildInsn::Ldloc(table),
        ChildInsn::Ldc(one),
        ChildInsn::Ldloc(param_slot),
        ChildInsn::Call(3, 3), // set_number_userdata: t[1] = proxy
        ChildInsn::Stloc(discard),
        ChildInsn::Ldc(Null),
        ChildInsn::Stloc(discard),
        ChildInsn::Ldloc(table),
        ChildInsn::Ldc(one),
        ChildInsn::Ldloc(param_slot),
        ChildInsn::Call(4, 3),      // userdata_rawequal_number
        ChildInsn::Call(0xffa1, 1), // builtin assert
        ChildInsn::Ldc(Null),
        ChildInsn::Stloc(table),
        ChildInsn::Ldloc(param_slot),
        ChildInsn::Call(getter, 1), // get_rooted_finalizer_metatable
        ChildInsn::Ldc(one),
        ChildInsn::Ldloc(param_slot),
        ChildInsn::Call(3, 3), // set_number_userdata: metatable[1] = proxy
        ChildInsn::Stloc(discard),
        ChildInsn::Ldc(Null),
        ChildInsn::Stloc(param_slot),
        ChildInsn::Ldc(Null),
        ChildInsn::Stloc(discard),
        ChildInsn::Ldc(Envelope),
        ChildInsn::Ret,
    ];
    let code = program.code.get(entry..end)?;
    let mut tail = code;
    let mut peer_post_ip = None;
    for expected in expected {
        let (&byte, _) = tail.split_first()?;
        let op = OpCode::try_from(byte).ok()?;
        let (insn, rest) = tail.split_at_checked(1 + op.operand_len())?;
        if !child_insn_matches(expected, program, op, &insn[1..]) {
            return None;
        }
        if matches!(expected, ChildInsn::Call(2, 1)) {
            peer_post_ip = Some(entry + code.len() - rest.len());
        }
        tail = rest;
    }
    if !tail.is_empty() {
        return None;
    }
    peer_post_ip
}

fn child_metatable_site(
    program: &vm::Program,
    complete: usize,
    getter: usize,
    completion: CompletionSite,
) -> Option<ChildMetatableSite> {
    const STORE: usize = 3;
    let expected_getter = if completion.metatable_root_slot.is_some() {
        12
    } else {
        10
    };
    if (complete, getter, program.imports.len())
        != (
            9,
            expected_getter,
            expected_getter
                + 1
                + usize::from(completion.read_return_ip.is_some())
                + 3 * usize::from(completion.fresh.is_some()),
        )
        || program.imports.get(STORE)?.name != Op::SetNumberUserdata.name()
    {
        return None;
    }
    let [child] = program.script_functions.as_slice() else {
        return None;
    };
    let [prototype] = program.callable_prototypes.as_slice() else {
        return None;
    };
    let [param_slot] = prototype.parameter_slots.as_slice() else {
        return None;
    };
    let param_slot = u8::try_from(*param_slot).ok()?;
    let entry = child.entry_ip as usize;
    // Every stage that carries a child certifies its whole body, so the read,
    // select, handoff and metatable-root stages refuse a never-taken branch, a
    // relocated peer allocation or a rebound peer binding exactly like the
    // second issuance does.
    let peer_alloc_post_ip = Some(certify_child_body(
        program,
        entry,
        child.end_ip as usize,
        getter,
        param_slot,
        completion.child_peer,
    )?);
    if completion.metatable_root_slot.is_none() {
        let mut root_tail = program.code.get(completion.return_ip..entry)?;
        skip_finalizer_clears(program, &mut root_tail, None)?;
        let [discard, _, rest @ ..] = root_tail else {
            return None;
        };
        let mut root_tail = rest;
        skip_finalizer_clears(program, &mut root_tail, None)?;
        if *discard != OpCode::Stloc as u8 || root_tail != [OpCode::Ret as u8] {
            return None;
        }
    }

    // Walk decoded instruction boundaries; do not match immediates as opcodes.
    let code = program.code.get(entry..child.end_ip as usize)?;
    let mut tail = code;
    let mut previous = None;
    while let Some(&byte) = tail.first() {
        let op = OpCode::try_from(byte).ok()?;
        let (insn, rest) = tail.split_at_checked(1 + op.operand_len())?;
        tail = rest;
        if op != OpCode::Call || insn[1..] != [u8::try_from(getter).ok()?, 0, 1] {
            previous = Some(insn);
            continue;
        }
        if previous? != [OpCode::Ldloc as u8, param_slot] {
            return None;
        }
        let getter_return_ip = entry + code.len() - tail.len();
        skip_finalizer_clears(program, &mut tail, Some(param_slot))?;
        let [ldc, a, b, c, d, rest @ ..] = tail else {
            return None;
        };
        if *ldc != OpCode::Ldc as u8
            || program
                .constants
                .get(u32::from_le_bytes([*a, *b, *c, *d]) as usize)
                != Some(&Value::Float(1.0))
        {
            return None;
        }
        tail = rest;
        skip_finalizer_clears(program, &mut tail, Some(param_slot))?;
        let [load, slot, rest @ ..] = tail else {
            return None;
        };
        if *load != OpCode::Ldloc as u8 || *slot != param_slot {
            return None;
        }
        tail = rest;
        skip_finalizer_clears(program, &mut tail, Some(param_slot))?;
        let [call, 3, 0, 3, rest @ ..] = tail else {
            return None;
        };
        if *call != OpCode::Call as u8 {
            return None;
        }
        let store_return_ip = entry + code.len() - rest.len();
        tail = rest;
        skip_finalizer_clears(program, &mut tail, None)?;
        let [store, _, rest @ ..] = tail else {
            return None;
        };
        if *store != OpCode::Stloc as u8 {
            return None;
        }
        tail = rest;
        skip_finalizer_clears(program, &mut tail, None)?;
        let [ldc, a, b, c, d, ret] = tail else {
            return None;
        };
        if *ldc != OpCode::Ldc as u8
            || *ret != OpCode::Ret as u8
            || !matches!(program.constants.get(u32::from_le_bytes([*a, *b, *c, *d]) as usize),
                Some(Value::Bytes(bytes)) if bytes.as_slice() == [1, 2, 2, 0, 0, 255])
        {
            return None;
        }
        return Some(ChildMetatableSite {
            getter_return_ip,
            store_return_ip,
            param_slot,
            stage: ChildMetatableStage::Getter,
            peer_alloc_post_ip,
        });
    }
    None
}

#[derive(Clone, Copy)]
enum CollectionRoots {
    Empty,
    Metatable,
}

struct GuestRootLoad {
    slot: u8,
    offset: usize,
}

// Tie the collection operand to the copy of the metatable passed to the
// installer. The retained slot must not be written again between the dispatch
// and its final read, and that read is the final packing `Ldloc keep` whenever
// the artifact ends in the reclamation tail. This single scan is the only
// authority for the rule: the reclaim whitelist and the completion/retirement
// destination exclusions below rely on the fact it proves, so neither may
// accept a store that this scan would reject.
fn check_metatable_alias(
    program: &vm::Program,
    dispatch_ip: usize,
    load_ip: usize,
    keep: u8,
) -> Option<()> {
    let mut prefix = program.code.get(..dispatch_ip)?;
    let (mut previous, mut metatable_arg) = (None, None);
    while !prefix.is_empty() {
        skip_finalizer_clears(program, &mut prefix, None)?;
        let op = OpCode::try_from(*prefix.first()?).ok()?;
        let (insn, rest) = prefix.split_at_checked(1 + op.operand_len())?;
        prefix = rest;
        if insn != [OpCode::Call as u8, 5, 0, 3] {
            metatable_arg = previous;
            previous = Some(insn);
            continue;
        }
        let [load, metatable] = metatable_arg? else {
            return None;
        };
        if *load != OpCode::Ldloc as u8 || *metatable == keep {
            return None;
        }
        skip_finalizer_clears(program, &mut prefix, Some(*metatable))?;
        let [discard, slot, rest @ ..] = prefix else {
            return None;
        };
        if *discard != OpCode::Stloc as u8 || slot == metatable {
            return None;
        }
        prefix = rest;
        skip_finalizer_clears(program, &mut prefix, Some(*metatable))?;
        prefix = prefix.strip_prefix(&[OpCode::Ldloc as u8, *metatable])?;
        skip_finalizer_clears(program, &mut prefix, None)?;
        prefix = prefix.strip_prefix(&[OpCode::Stloc as u8, keep])?;
        let mut live = program.code.get(dispatch_ip - prefix.len()..load_ip)?;
        while let Some(&byte) = live.first() {
            let op = OpCode::try_from(byte).ok()?;
            let (insn, next) = live.split_at_checked(1 + op.operand_len())?;
            if op == OpCode::Stloc && insn[1] == keep {
                return None;
            }
            live = next;
        }
        return Some(());
    }
    None
}

struct RetirementSuffix {
    return_offset: usize,
    root: Option<GuestRootLoad>,
    read: Option<ReadOffsets>,
    fresh: Option<FreshOffsets>,
}

struct ReadOffsets {
    load_offset: usize,
    return_offset: usize,
}

// Certify the rest of the root before issuing the callable. Retirement must
// follow completion and discard both Nulls. Collection has exactly the
// certified root packing before Ret or the terminal read.
fn retirement_offset(
    program: &vm::Program,
    id: &Value,
    code: &[u8],
    roots: Option<CollectionRoots>,
    read: Option<usize>,
    with_fresh: bool,
    callable_slot: u8,
) -> Option<RetirementSuffix> {
    // Only a fresh artifact can publish a record and then recheck the root
    // callable binding at the second handoff. Keep every other accepted
    // retirement shape unchanged.
    let callable_guard = with_fresh.then_some(IssuedCallableGuard::fresh(callable_slot));
    let mut tail = code;
    skip_callable_clears(program, &mut tail, None, callable_guard)?;
    let [store, discard, rest @ ..] = tail else {
        return None;
    };
    if *store != OpCode::Stloc as u8
        || store_overwrites_issued_callable(program, callable_guard, *discard)
    {
        return None;
    }
    tail = rest;
    skip_callable_clears(program, &mut tail, None, callable_guard)?;
    let [ldc, a, b, c, d, rest @ ..] = tail else {
        return None;
    };
    if *ldc != OpCode::Ldc as u8
        || program
            .constants
            .get(u32::from_le_bytes([*a, *b, *c, *d]) as usize)
            != Some(id)
    {
        return None;
    }
    tail = rest;
    skip_callable_clears(program, &mut tail, None, callable_guard)?;
    let [call, 10, 0, 1, rest @ ..] = tail else {
        return None;
    };
    if *call != OpCode::Call as u8 {
        return None;
    }
    let offset = code.len() - rest.len();
    tail = rest;
    skip_callable_clears(program, &mut tail, None, callable_guard)?;
    let [store, slot, rest @ ..] = tail else {
        return None;
    };
    if *store != OpCode::Stloc as u8 || slot != discard {
        return None;
    }
    tail = rest;
    skip_callable_clears(program, &mut tail, None, callable_guard)?;
    let root = if let Some(roots) = roots {
        let (rest, root) = reclaim_suffix(
            program,
            tail,
            *discard,
            roots,
            read.is_some(),
            callable_guard,
        )?;
        let suffix_start = code.len() - tail.len();
        tail = rest;
        root.map(|root| GuestRootLoad {
            offset: suffix_start + root.offset,
            ..root
        })
    } else {
        None
    };
    let read = if let Some(read) = read {
        let load_offset = code.len() - tail.len();
        tail = read_suffix(program, tail, root.as_ref()?.slot, read)?;
        Some(ReadOffsets {
            load_offset,
            return_offset: code.len() - tail.len(),
        })
    } else {
        None
    };
    let fresh = if with_fresh {
        let (rest, offsets) = fresh_suffix(
            program,
            tail,
            root.as_ref()?.slot,
            code.len(),
            callable_guard?,
        )?;
        tail = rest;
        Some(offsets)
    } else {
        None
    };
    if read.is_some() || fresh.is_some() {
        // Past the last recheck only the staged copies may die. Core clears
        // them at function exit; the issued callable's binding slots stay
        // protected.
        let exit_guard = callable_guard.map(|_| IssuedCallableGuard::binding_only());
        skip_callable_clears(program, &mut tail, None, exit_guard)?;
    }
    (tail == [OpCode::Ret as u8]).then_some(RetirementSuffix {
        return_offset: offset,
        root,
        read,
        fresh,
    })
}

fn fresh_constant<'a>(program: &vm::Program, tail: &'a [u8], value: &Value) -> Option<&'a [u8]> {
    let [ldc, a, b, c, d, rest @ ..] = tail else {
        return None;
    };
    (*ldc == OpCode::Ldc as u8
        && program
            .constants
            .get(u32::from_le_bytes([*a, *b, *c, *d]) as usize)
            == Some(value))
    .then_some(rest)
}

fn fresh_suffix<'a>(
    program: &vm::Program,
    mut tail: &'a [u8],
    keep: u8,
    code_len: usize,
    guard: IssuedCallableGuard,
) -> Option<(&'a [u8], FreshOffsets)> {
    let local = Value::Float(7.0);
    tail = tail.strip_prefix(&[OpCode::Ldloc as u8, keep])?;
    tail = fresh_constant(program, tail, &Value::Float(1.0))?;
    tail = fresh_constant(program, tail, &local)?;
    tail = tail.strip_prefix(&[OpCode::Call as u8, 13, 0, 3])?;
    let alloc_ip = code_len - tail.len();
    let [store, dst, rest @ ..] = tail else {
        return None;
    };
    if *store != OpCode::Stloc as u8 || store_overwrites_issued_callable(program, Some(guard), *dst)
    {
        return None;
    }
    tail = rest;
    skip_callable_clears(program, &mut tail, Some(keep), Some(guard))?;
    tail = tail.strip_prefix(&[OpCode::Ldloc as u8, keep])?;
    tail = fresh_constant(program, tail, &Value::Float(1.0))?;
    tail = tail.strip_prefix(&[OpCode::Call as u8, 14, 0, 2])?;
    let clear_ip = code_len - tail.len();
    // Until the reclamation site below is certified this bound is the same
    // first-round clear every older artifact uses.
    let mut metatable_alias_bound = clear_ip;
    let [store, dst, rest @ ..] = tail else {
        return None;
    };
    if *store != OpCode::Stloc as u8 || store_overwrites_issued_callable(program, Some(guard), *dst)
    {
        return None;
    }
    tail = rest;
    skip_callable_clears(program, &mut tail, None, Some(guard))?;
    tail = fresh_constant(program, tail, &local)?;
    tail = tail.strip_prefix(&[OpCode::Call as u8, 15, 0, 1])?;
    let select_ip = code_len - tail.len();
    let [store, count, load, loaded, rest @ ..] = tail else {
        return None;
    };
    if *store != OpCode::Stloc as u8
        || *load != OpCode::Ldloc as u8
        || count != loaded
        || store_overwrites_issued_callable(program, Some(guard), *count)
    {
        return None;
    }
    tail = fresh_constant(program, rest, &Value::Float(1.0))?;
    tail = tail.strip_prefix(&[OpCode::Ceq as u8, OpCode::Call as u8, 0xa1, 0xff, 1])?;
    // The exact second handoff is one optional call on the already-projected
    // canonical import, with the fresh binding slot as its only argument.
    let mut probe = tail;
    skip_callable_clears(program, &mut probe, None, Some(guard))?;
    let handoff = match fresh_constant(program, probe, &local) {
        Some(after) => {
            let after = after.strip_prefix(&[OpCode::Call as u8, 7, 0, 1])?;
            check_handoff_import(program)?;
            let post_ip = code_len - after.len();
            let [store, dst, rest @ ..] = after else {
                return None;
            };
            if *store != OpCode::Stloc as u8
                || store_overwrites_issued_callable(program, Some(guard), *dst)
            {
                return None;
            }
            tail = rest;
            Some(FreshHandoffOffset { post_ip })
        }
        None => None,
    };
    // The second sealed issuance and its callable-local dispatch, certified
    // verbatim before the first dispatch can publish a fresh record. The
    // staged copy and the result may not name any protected slot.
    let mut completion_destination = None;
    let mut staged_copy = None;
    let mut probe = tail;
    skip_callable_clears(program, &mut probe, None, Some(guard))?;
    let (dispatch, completion) = match fresh_constant(program, probe, &local) {
        Some(after) => {
            let after = after.strip_prefix(&[OpCode::Call as u8, 8, 0, 1])?;
            check_issue_import(program)?;
            let tail_ip = code_len - after.len() - FreshDispatchOffset::CALL_LEN;
            let [store, staged, rest @ ..] = after else {
                return None;
            };
            if *store != OpCode::Stloc as u8
                || store_overwrites_issued_callable(program, Some(guard), *staged)
            {
                return None;
            }
            staged_copy = Some(*staged);
            let [load, loaded, rest @ ..] = rest else {
                return None;
            };
            if *load != OpCode::Ldloc as u8 || *loaded != *staged {
                return None;
            }
            let rest = fresh_constant(program, rest, &local)?;
            let [call, argc, rest @ ..] = rest else {
                return None;
            };
            if *call != OpCode::CallValue as u8 || *argc != 1 {
                return None;
            }
            let [result, discarded, rest @ ..] = rest else {
                return None;
            };
            if *result != OpCode::Stloc as u8
                || *discarded == *staged
                || store_overwrites_issued_callable(program, Some(guard), *discarded)
            {
                return None;
            }
            tail = rest;
            // The optional third marker turns the dispatch result into the
            // same canonical completion call the first round uses. The value
            // is consumed by name, so the destination may be neither the
            // staged copy, the result local, nor any protected slot. It also
            // cannot be the retained metatable: `check_metatable_alias` proves
            // that no accepted store names `keep` between the dispatch and the
            // final packing load, and this store is inside that region rather
            // than excluded from it by assumption. The retirement store reuses
            // the same destination, so the same proof covers it.
            //
            // The second handoff has already been certified at this point, so
            // the round-one dispatch copy may die here exactly as it does on
            // the plain exit path. Each empty trailing marker closes a scope
            // and Core clears the root locals it opened, so those clears must
            // be skipped with the binding-only guard. The destination is still
            // checked against the strict guard below.
            let clear_guard = IssuedCallableGuard::binding_only();
            // The earlier invoke artifact ends in the plain exit convention, so
            // a failed probe is not fatal: it only means this suffix has no
            // completion. Once the marker's own constant is present the rest
            // of the shape is strict.
            let mut probe = tail;
            let marked =
                skip_callable_clears(program, &mut probe, Some(*discarded), Some(clear_guard))
                    .is_some()
                    && fresh_constant(program, probe, &local).is_some();
            let completion = if marked {
                let mut after = fresh_constant(program, probe, &local)?;
                skip_callable_clears(program, &mut after, Some(*discarded), Some(clear_guard))?;
                let [load, src, rest @ ..] = after else {
                    return None;
                };
                if *load != OpCode::Ldloc as u8 || *src != *discarded {
                    return None;
                }
                after = rest;
                skip_callable_clears(program, &mut after, Some(*discarded), Some(clear_guard))?;
                let [call, lo, hi, argc, rest @ ..] = after else {
                    return None;
                };
                if *call != OpCode::Call as u8 || u16::from_le_bytes([*lo, *hi]) != 9 || *argc != 2
                {
                    return None;
                }
                let call_ip = code_len - rest.len() - FreshCompletionOffset::CALL_LEN;
                let [store, dst, rest @ ..] = rest else {
                    return None;
                };
                if *store != OpCode::Stloc as u8
                    || *dst == *discarded
                    || *dst == *staged
                    || store_overwrites_issued_callable(program, Some(guard), *dst)
                {
                    return None;
                }
                check_completion_import(program)?;
                completion_destination = Some(*dst);
                tail = rest;
                Some(FreshCompletionOffset {
                    call_ip,
                    result_slot: *discarded,
                })
            } else {
                None
            };
            (Some(FreshDispatchOffset { tail_ip }), completion)
        }
        None => (None, None),
    };
    // The optional fourth marker retires the fresh owner root frame after the
    // completion store. The completion artifact ends here, so an absent probe
    // is not fatal; once the fresh binding constant is seen the rest of the
    // shape is strict and any mismatch refuses the whole suffix.
    let retirement = if let (Some(completion), Some(destination), Some(staged)) =
        (completion, completion_destination, staged_copy)
    {
        let mut probe = tail;
        let marked =
            skip_retirement_clears(program, &mut probe, completion.result_slot, staged, guard)
                .is_some()
                && fresh_constant(program, probe, &local).is_some();
        if marked {
            let after = fresh_constant(program, probe, &local)?;
            let after = after.strip_prefix(&[OpCode::Call as u8, 10, 0, 1])?;
            check_retire_import(program)?;
            let call_ip = code_len - after.len() - FreshRetirementOffset::CALL_LEN;
            let [store, dst, rest @ ..] = after else {
                return None;
            };
            if *store != OpCode::Stloc as u8 || *dst != destination {
                return None;
            }
            tail = rest;
            Some(FreshRetirementOffset { call_ip })
        } else {
            None
        }
    } else {
        None
    };
    // The optional fifth group clears the second round's back edge and then
    // runs one ordinary collection. The retirement artifact ends here, so an
    // absent probe is not fatal; once the second clear's `keep` load is seen
    // every following byte must match strictly and any mismatch refuses the
    // whole suffix.
    let reclaim = if let (Some(_), Some(destination), Some(staged)) =
        (retirement, completion_destination, staged_copy)
    {
        let mut probe = tail;
        let marked = skip_reclaim_clears(program, &mut probe, destination, staged, None).is_some()
            && probe.first() == Some(&(OpCode::Ldloc as u8))
            && probe.get(1) == Some(&keep);
        if marked {
            let after = fresh_constant(program, &probe[2..], &Value::Float(1.0))?;
            let after = after.strip_prefix(&[OpCode::Call as u8, 14, 0, 2])?;
            let clear_ip = code_len - after.len();
            let [store, dst, rest @ ..] = after else {
                return None;
            };
            if *store != OpCode::Stloc as u8 || *dst != destination {
                return None;
            }
            let mut after = rest;
            skip_reclaim_clears(program, &mut after, destination, staged, None)?;
            let [array, lo, hi, 0, rest @ ..] = after else {
                return None;
            };
            if *array != OpCode::Call as u8
                || u16::from_le_bytes([*lo, *hi]) != vm::BuiltinFunction::ArrayNew.call_index()
            {
                return None;
            }
            let mut after = rest;
            skip_reclaim_clears(program, &mut after, destination, staged, None)?;
            let [load, slot, rest @ ..] = after else {
                return None;
            };
            if *load != OpCode::Ldloc as u8 || *slot != keep {
                return None;
            }
            // The retained metatable is live up to this load, which feeds the
            // root array of the second collection, so the alias rule has to
            // reach all the way here rather than stop at the first-round
            // clear.
            metatable_alias_bound = code_len - rest.len();
            let mut after = rest;
            skip_reclaim_clears(program, &mut after, destination, staged, None)?;
            let [push, lo, hi, 2, rest @ ..] = after else {
                return None;
            };
            if *push != OpCode::Call as u8
                || u16::from_le_bytes([*lo, *hi]) != vm::BuiltinFunction::ArrayPush.call_index()
            {
                return None;
            }
            let mut after = rest;
            skip_reclaim_clears(program, &mut after, destination, staged, None)?;
            let [collect, 11, 0, 1, rest @ ..] = after else {
                return None;
            };
            if *collect != OpCode::Call as u8 {
                return None;
            }
            check_reclaim_import(program, true, false, true)?;
            let call_ip = code_len - rest.len() - FreshReclaimOffset::CALL_LEN;
            let [store, dst, rest @ ..] = rest else {
                return None;
            };
            if *store != OpCode::Stloc as u8 || *dst != destination {
                return None;
            }
            let mut after = rest;
            skip_reclaim_clears(program, &mut after, destination, staged, Some(keep))?;
            tail = after;
            Some(FreshReclaimOffset { clear_ip, call_ip })
        } else {
            None
        }
    } else {
        None
    };
    Some((
        tail,
        FreshOffsets {
            alloc_ip,
            clear_ip,
            metatable_alias_bound,
            select_ip,
            handoff,
            dispatch,
            completion,
            retirement,
            reclaim,
            peer: None,
            local: 7,
        },
    ))
}

fn check_completion_import(program: &vm::Program) -> Option<()> {
    if program.imports.len() != 16 {
        return None;
    }
    let import = program.imports.get(9)?;
    if import.name != Op::CompleteRootedFinalizer.name() || import.arity != 2 {
        return None;
    }
    let catalog = catalog().ok()?;
    let expected = HostImportSchema::from_function(
        &catalog,
        catalog.function(Op::CompleteRootedFinalizer.name())?,
    );
    (program.host_import_schemas().get(9)?.as_ref()? == &expected).then_some(())
}

fn check_handoff_import(program: &vm::Program) -> Option<()> {
    if program.imports.len() != 16 {
        return None;
    }
    let import = program.imports.get(7)?;
    if import.name != Op::FinishFinalizerHandoff.name() || import.arity != 1 {
        return None;
    }
    let catalog = catalog().ok()?;
    let expected = HostImportSchema::from_function(
        &catalog,
        catalog.function(Op::FinishFinalizerHandoff.name())?,
    );
    (program.host_import_schemas().get(7)?.as_ref()? == &expected).then_some(())
}

fn check_issue_import(program: &vm::Program) -> Option<()> {
    if program.imports.len() != 16 {
        return None;
    }
    let import = program.imports.get(8)?;
    if import.name != Op::IssueRootedFinalizer.name() || import.arity != 1 {
        return None;
    }
    let catalog = catalog().ok()?;
    let expected = HostImportSchema::from_function(
        &catalog,
        catalog.function(Op::IssueRootedFinalizer.name())?,
    );
    (program.host_import_schemas().get(8)?.as_ref()? == &expected).then_some(())
}

fn check_retire_import(program: &vm::Program) -> Option<()> {
    if program.imports.len() != 16 {
        return None;
    }
    let import = program.imports.get(10)?;
    if import.name != Op::RetireRootedFinalizer.name() || import.arity != 1 {
        return None;
    }
    let catalog = catalog().ok()?;
    let expected = HostImportSchema::from_function(
        &catalog,
        catalog.function(Op::RetireRootedFinalizer.name())?,
    );
    (program.host_import_schemas().get(10)?.as_ref()? == &expected).then_some(())
}

fn read_suffix<'a>(
    program: &vm::Program,
    tail: &'a [u8],
    keep: u8,
    import: usize,
) -> Option<&'a [u8]> {
    let mut tail = tail.strip_prefix(&[OpCode::Ldloc as u8, keep])?;
    skip_finalizer_clears(program, &mut tail, None)?;
    let [ldc, a, b, c, d, rest @ ..] = tail else {
        return None;
    };
    if *ldc != OpCode::Ldc as u8
        || program
            .constants
            .get(u32::from_le_bytes([*a, *b, *c, *d]) as usize)
            != Some(&Value::Float(1.0))
    {
        return None;
    }
    tail = rest;
    skip_finalizer_clears(program, &mut tail, None)?;
    let [lo, hi] = u16::try_from(import).ok()?.to_le_bytes();
    tail.strip_prefix(&[OpCode::Call as u8, lo, hi, 2])
}

fn check_read_import(program: &vm::Program, read: usize, with_getter: bool) -> Option<()> {
    let import = program.imports.get(read)?;
    if read != 12 + usize::from(with_getter) || import.name != FINALIZER_READ || import.arity != 2 {
        return None;
    }
    let catalog = finalizer_read_catalog().ok()?;
    let expected = HostImportSchema::from_function(&catalog, catalog.function(FINALIZER_READ)?);
    (program.host_import_schemas().get(read)?.as_ref()? == &expected).then_some(())
}

fn check_fresh_imports(program: &vm::Program) -> Option<()> {
    if program.imports.len() != 16 {
        return None;
    }
    let catalog = finalizer_fresh_catalog().ok()?;
    for (index, op, arity) in [
        (13, Op::AllocFreshFinalizerUserdata, 3),
        (14, Op::ClearRetainedFinalizerEdge, 2),
        (15, Op::SelectFreshFinalizer, 1),
    ] {
        let import = program.imports.get(index)?;
        if import.name != op.name()
            || import.arity != arity
            || program.host_import_schemas().get(index)?.as_ref()?
                != &HostImportSchema::from_function(&catalog, catalog.function(op.name())?)
        {
            return None;
        }
    }
    Some(())
}

fn check_reclaim_import(
    program: &vm::Program,
    with_getter: bool,
    with_read: bool,
    with_fresh: bool,
) -> Option<()> {
    const COLLECT: usize = 11;
    let import = program.imports.get(COLLECT)?;
    if program.imports.len()
        != COLLECT
            + 1
            + usize::from(with_getter)
            + usize::from(with_read)
            + 3 * usize::from(with_fresh)
        || import.name != Op::Collect.name()
        || import.arity != 1
        || import.return_type != vm::ValueType::Float
    {
        return None;
    }
    let catalog = catalog().ok()?;
    let expected = HostImportSchema::from_function(&catalog, catalog.function(Op::Collect.name())?);
    (program.host_import_schemas().get(COLLECT)?.as_ref()? == &expected).then_some(())
}

fn reclaim_suffix<'a>(
    program: &vm::Program,
    mut tail: &'a [u8],
    discard: u8,
    roots: CollectionRoots,
    followed_by_read: bool,
    guard: Option<IssuedCallableGuard>,
) -> Option<(&'a [u8], Option<GuestRootLoad>)> {
    let len = tail.len();
    let [array, lo, hi, 0, rest @ ..] = tail else {
        return None;
    };
    if *array != OpCode::Call as u8
        || u16::from_le_bytes([*lo, *hi]) != vm::BuiltinFunction::ArrayNew.call_index()
    {
        return None;
    }
    tail = rest;
    skip_callable_clears(program, &mut tail, None, guard)?;
    let root = if matches!(roots, CollectionRoots::Metatable) {
        let [load, slot, rest @ ..] = tail else {
            return None;
        };
        if *load != OpCode::Ldloc as u8 {
            return None;
        }
        let root = GuestRootLoad {
            slot: *slot,
            offset: len - tail.len(),
        };
        tail = rest;
        skip_callable_clears(program, &mut tail, None, guard)?;
        let [push, lo, hi, 2, rest @ ..] = tail else {
            return None;
        };
        if *push != OpCode::Call as u8
            || u16::from_le_bytes([*lo, *hi]) != vm::BuiltinFunction::ArrayPush.call_index()
        {
            return None;
        }
        tail = rest;
        skip_callable_clears(program, &mut tail, None, guard)?;
        Some(root)
    } else {
        None
    };
    let [collect, 11, 0, 1, rest @ ..] = tail else {
        return None;
    };
    if *collect != OpCode::Call as u8 {
        return None;
    }
    tail = rest;
    skip_callable_clears(program, &mut tail, None, guard)?;
    let [store, slot, rest @ ..] = tail else {
        return None;
    };
    if *store != OpCode::Stloc as u8 || *slot != discard {
        return None;
    }
    tail = rest;
    let protected = if followed_by_read {
        Some(root.as_ref()?.slot)
    } else {
        None
    };
    skip_callable_clears(program, &mut tail, protected, guard)?;
    Some((tail, root))
}

fn skip_finalizer_clears(
    program: &vm::Program,
    tail: &mut &[u8],
    protected_slot: Option<u8>,
) -> Option<()> {
    skip_finalizer_clears_where(program, tail, |dst| Some(dst) == protected_slot)
}

// Core schedules synthetic `Ldc Null; Stloc` clears between uses. While a
// fresh record can still be published, the second handoff rechecks the root
// callable binding, so certification refuses any clear that names a slot
// holding the issued callable. Otherwise the store would only be rejected
// after the first callback and the selecting scan, with the fresh record
// already parked at Release cursor 0.
#[derive(Clone, Copy)]
struct IssuedCallableGuard {
    dispatch_copy: Option<u8>,
}

impl IssuedCallableGuard {
    fn binding_only() -> Self {
        Self {
            dispatch_copy: None,
        }
    }

    fn fresh(dispatch_copy: u8) -> Self {
        Self {
            dispatch_copy: Some(dispatch_copy),
        }
    }

    fn protects(self, program: &vm::Program, slot: u8) -> bool {
        self.dispatch_copy == Some(slot)
            || program
                .root_callable_bindings
                .iter()
                .any(|binding| binding.local_slot == u16::from(slot))
    }
}

fn skip_callable_clears(
    program: &vm::Program,
    tail: &mut &[u8],
    keep: Option<u8>,
    guard: Option<IssuedCallableGuard>,
) -> Option<()> {
    skip_finalizer_clears_where(program, tail, |dst| {
        Some(dst) == keep || guard.is_some_and(|guard| guard.protects(program, dst))
    })
}

// Core's liveness pass emits one `Ldc Null; Stloc` per local whose last use has
// passed, and the scope exit that ends the completion marker clears the second
// dispatch result only after the completion consumer read it by name. The
// retirement tail therefore begins with those clears, and the dispatched result
// is the only protected slot among them: the completion store has already
// happened (this tail begins at its first byte), the certified read of the slot
// is the consumer's own `Ldloc`, and the tail accepts nothing but null stores
// and the fresh binding constant, so the retired value cannot be read again. The
// staged callable copy and every root callable binding — including the dispatch
// copy — are still live at the retirement `Call`, so a clear that names any of
// those refuses the suffix exactly like the completion tail does with
// `store_overwrites_issued_callable`.
fn skip_retirement_clears(
    program: &vm::Program,
    tail: &mut &[u8],
    consumed_result: u8,
    staged: u8,
    guard: IssuedCallableGuard,
) -> Option<()> {
    skip_finalizer_clears_where(program, tail, |dst| {
        dst == staged || (dst != consumed_result && guard.protects(program, dst))
    })
}

// After the fresh retirement store the two dispatch results and the staged
// callable copy are dead: the completion consumer already read the result,
// the retirement overwrote the shared ignored slot, and the certified tail
// itself proves nothing else can read them. `keep` is still live until the
// second edge clear consumes it, and every root callable binding stays
// protected until the function exits, so the clears before that `keep` load
// may target exactly the shared ignored destination and the staged copy.
// The clear+collect store reuses the same destination, so the clears after it
// may additionally target `keep`, whose last use the packing load just spent.
//
// The whitelist is sound only because `check_metatable_alias` already proved
// that no accepted store names `keep` anywhere between the dispatch and that
// packing load. Without that proof a synthetic clear — or the shared
// destination itself — could coincide with `keep`, and the `Some(keep)` branch
// would be reasoning about a slot that the certified tail had already
// overwritten.
fn skip_reclaim_clears(
    program: &vm::Program,
    tail: &mut &[u8],
    destination: u8,
    staged: u8,
    keep: Option<u8>,
) -> Option<()> {
    skip_finalizer_clears_where(program, tail, |dst| {
        dst != destination && dst != staged && Some(dst) != keep
    })
}

// A stored result is the same hazard as a synthetic clear: once the store
// names a protected slot, the issued callable is gone before the second
// handoff rechecks the root binding, and the parked fresh record is stranded
// at Release cursor 0. Refuse at certification instead of at that handoff.
fn store_overwrites_issued_callable(
    program: &vm::Program,
    guard: Option<IssuedCallableGuard>,
    slot: u8,
) -> bool {
    guard.is_some_and(|guard| guard.protects(program, slot))
}

fn skip_finalizer_clears_where(
    program: &vm::Program,
    tail: &mut &[u8],
    protected: impl Fn(u8) -> bool,
) -> Option<()> {
    while let [ldc, a, b, c, d, store, dst, rest @ ..] = *tail {
        if *ldc != OpCode::Ldc as u8
            || *store != OpCode::Stloc as u8
            || program
                .constants
                .get(u32::from_le_bytes([*a, *b, *c, *d]) as usize)
                != Some(&Value::Null)
        {
            break;
        }
        if protected(*dst) {
            return None;
        }
        *tail = rest;
    }
    Some(())
}

fn complete_rooted_finalizer(vm: &mut Vm, id: &Value, result: &Value) -> Result<(), VmError> {
    if let Some(state @ FinalizerState::FreshDispatchIssued { local, site, .. }) = vm
        .host_context()
        .scope_state::<RuntimeState>()
        .map(|state| state.finalizer)
        && local == site.local
    {
        return complete_fresh_rooted_finalizer(vm, id, result, state);
    }
    let (local, publication, action, frame, site) = match vm
        .host_context()
        .scope_state::<RuntimeState>()
        .map(|state| state.finalizer)
    {
        Some(FinalizerState::CompletionIssued {
            local,
            publication,
            action,
            frame,
            site,
        }) => (local, publication, action, frame, site),
        Some(
            FinalizerState::Completed
            | FinalizerState::RetirementReady { .. }
            | FinalizerState::Retired { .. },
        ) => return Err(fault("finalizer already completed")),
        Some(FinalizerState::FreshCompleted { .. } | FinalizerState::FreshRetired { .. }) => {
            return Err(fault("fresh finalizer already completed"));
        }
        Some(FinalizerState::FreshReclaimed { .. }) => {
            return Err(fault("fresh finalizer already reclaimed"));
        }
        _ => return Err(fault("completion requires a finalizer dispatch")),
    };
    if vm.call_depth() != 1 || vm.ip() != site.return_ip {
        return Err(fault("completion requires the recorded root call site"));
    }
    if site
        .child_metatable
        .is_some_and(|child| child.stage != ChildMetatableStage::Written)
    {
        return Err(fault(
            "completion requires the sealed child metatable write",
        ));
    }
    if userdata_id(id)? != local {
        return Err(fault("completion requires the dispatched userdata ID"));
    }
    if !matches!(result, Value::Bytes(bytes) if bytes.as_slice() == [1, 2, 2, 0, 0, 255]) {
        return Err(fault("completion requires the sealed finalizer envelope"));
    }
    if vm.locals().get(usize::from(site.result_slot)) != Some(result) {
        return Err(fault("completion requires the recorded result slot"));
    }
    let mut host = vm.host_context();
    check_rooted_finalizer(&host, id, publication, action, frame)?;
    leave_finalizer_callback(&mut host)?;
    // Completion alone leaves the roots and open token untouched. Only a
    // certified retirement continuation retains the original frame authority.
    host.scope_state_mut::<RuntimeState>()
        .expect("completion requires an installed owner")
        .finalizer = match site.retirement_ip {
        Some(return_ip) => FinalizerState::RetirementReady {
            local,
            publication,
            action,
            frame,
            return_ip,
            read_return_ip: site.read_return_ip,
        },
        None => FinalizerState::Completed,
    };
    Ok(())
}

// The second round's completion: the same sealed consumer, applied to the
// result of the second `CallValue`. Everything is proven before the single
// infallible write, and the write retires nothing: the two root slots and the
// open typed token stay exactly as the dispatch left them.
fn complete_fresh_rooted_finalizer(
    vm: &mut Vm,
    id: &Value,
    result: &Value,
    state: FinalizerState,
) -> Result<(), VmError> {
    let FinalizerState::FreshDispatchIssued {
        local,
        publication,
        action,
        frame,
        site,
        metatable_stage,
        ..
    } = state
    else {
        return Err(fault("completion requires a finalizer dispatch"));
    };
    let completion = site
        .completion
        .ok_or_else(|| fault("fresh completion requires the certified completion site"))?;
    if vm.call_depth() != 1 || vm.ip() != completion.return_ip() {
        return Err(fault(
            "fresh completion requires the recorded root call site",
        ));
    }
    if metatable_stage != Some(ChildMetatableStage::Written) {
        return Err(fault(
            "fresh completion requires the sealed child metatable write",
        ));
    }
    if userdata_id(id)? != local {
        return Err(fault(
            "fresh completion requires the dispatched userdata ID",
        ));
    }
    if !matches!(result, Value::Bytes(bytes) if bytes.as_slice() == [1, 2, 2, 0, 0, 255]) {
        return Err(fault(
            "fresh completion requires the sealed finalizer envelope",
        ));
    }
    if vm.locals().get(usize::from(completion.result_slot)) != Some(result) {
        return Err(fault("fresh completion requires the recorded result slot"));
    }
    let mut host = vm.host_context();
    check_rooted_finalizer(&host, id, publication, action, frame)?;
    if heap::typed_userdata_closed(&host, publication.raw()).map_err(heap_fault)? {
        return Err(fault("fresh completion requires the open typed token"));
    }
    leave_finalizer_callback(&mut host)?;
    host.scope_state_mut::<RuntimeState>()
        .expect("completion requires an installed owner")
        .finalizer = FinalizerState::FreshCompleted {
        local,
        publication,
        action,
        frame,
        site,
        completion,
    };
    Ok(())
}

fn check_rooted_finalizer(
    host: &HostContext<'_>,
    id: &Value,
    publication: heap::FinalizerPublication,
    action: heap::TakenPendingFinalizer,
    frame: heap::RootFrameId,
) -> Result<(), VmError> {
    check_finalizer_action(host, id, publication, action)?;
    publication
        .rooted_callable(host, frame)
        .map(|_| ())
        .map_err(heap_fault)
}

fn check_finalizer_action(
    host: &HostContext<'_>,
    id: &Value,
    publication: heap::FinalizerPublication,
    action: heap::TakenPendingFinalizer,
) -> Result<(), VmError> {
    let heap = checked_heap(host)?;
    if checked_userdata_local(host, heap, id)? != action.userdata
        || action.userdata != publication.userdata()
        || action.action != heap::PendingFinalizerAction::Closure(publication.closure())
        || action.roots_written != 2
    {
        return Err(fault("completion requires the dispatched closure action"));
    }
    Ok(())
}

fn retire_rooted_finalizer(vm: &mut Vm, id: &Value) -> Result<(), VmError> {
    if let Some(
        state @ (FinalizerState::FreshCompleted { .. } | FinalizerState::FreshRetired { .. }),
    ) = vm
        .host_context()
        .scope_state::<RuntimeState>()
        .map(|state| state.finalizer)
    {
        return retire_fresh_rooted_finalizer(vm, id, state);
    }
    if let Some(FinalizerState::FreshReclaimed { .. }) = vm
        .host_context()
        .scope_state::<RuntimeState>()
        .map(|state| state.finalizer)
    {
        return Err(fault("fresh finalizer already reclaimed"));
    }
    let (local, publication, action, frame, return_ip, read_return_ip) = match vm
        .host_context()
        .scope_state::<RuntimeState>()
        .map(|state| state.finalizer)
    {
        Some(FinalizerState::RetirementReady {
            local,
            publication,
            action,
            frame,
            return_ip,
            read_return_ip,
        }) => (local, publication, action, frame, return_ip, read_return_ip),
        Some(FinalizerState::Retired { .. }) => {
            return Err(fault("finalizer roots already retired"));
        }
        _ => return Err(fault("retirement requires sealed finalizer completion")),
    };
    if vm.call_depth() != 1 || vm.ip() != return_ip {
        return Err(fault("retirement requires the recorded root call site"));
    }
    if userdata_id(id)? != local {
        return Err(fault("retirement requires the completed userdata ID"));
    }
    let mut host = vm.host_context();
    check_rooted_finalizer(&host, id, publication, action, frame)?;
    heap::with_heap(&mut host, |heap| heap.leave_roots(frame)).map_err(heap_fault)?;
    host.scope_state_mut::<RuntimeState>()
        .expect("retirement requires an installed owner")
        .finalizer = FinalizerState::Retired {
        read: read_return_ip.map(|return_ip| RetainedRead {
            return_ip,
            metatable: publication.metatable(),
            userdata: action.userdata,
        }),
        original: OriginalFinalizer {
            local,
            frame,
            publication,
            action,
        },
    };
    Ok(())
}

// The fresh retirement: the one place the second round gives up its owner root
// frame. Everything is proven before the single infallible write, and the
// open typed token, its metatable back edge and the settled finalizer flags
// are all deliberately left untouched. No loan bookkeeping is needed because
// the metatable stage and the peer only live in `FreshDispatchIssued`.
fn retire_fresh_rooted_finalizer(
    vm: &mut Vm,
    id: &Value,
    state: FinalizerState,
) -> Result<(), VmError> {
    let FinalizerState::FreshCompleted {
        local,
        publication,
        action,
        frame,
        site,
        completion,
    } = state
    else {
        return Err(fault("fresh finalizer roots already retired"));
    };
    // The certified retirement must follow the completion store; a site that
    // does not is not the site this stage recorded.
    let retirement = site
        .retirement
        .filter(|retirement| retirement.call_ip >= completion.return_ip())
        .ok_or_else(|| fault("fresh retirement requires the certified retirement site"))?;
    if vm.call_depth() != 1 || vm.ip() != retirement.return_ip() {
        return Err(fault(
            "fresh retirement requires the recorded root call site",
        ));
    }
    if userdata_id(id)? != local {
        return Err(fault("fresh retirement requires the completed userdata ID"));
    }
    let mut host = vm.host_context();
    // The token check precedes the shared root check because that check
    // borrows the same typed resource: a closed fresh token must keep its own
    // refusal instead of surfacing as a generic scope fault.
    if heap::typed_userdata_closed(&host, publication.raw()).map_err(heap_fault)? {
        return Err(fault("fresh retirement requires the open typed token"));
    }
    check_rooted_finalizer(&host, id, publication, action, frame)?;
    heap::with_heap(&mut host, |heap| heap.leave_roots(frame)).map_err(heap_fault)?;
    host.scope_state_mut::<RuntimeState>()
        .expect("retirement requires an installed owner")
        .finalizer = FinalizerState::FreshRetired {
        local,
        publication,
        action,
        frame,
        reclaim: site.reclaim,
    };
    Ok(())
}

fn checked_fresh_site(vm: &mut Vm) -> Result<(FreshSite, OriginalFinalizer), VmError> {
    let (site, finalizer) = vm
        .host_context()
        .scope_state::<RuntimeState>()
        .map(|state| (state.fresh, state.finalizer))
        .ok_or_else(|| fault("fresh finalizer requires the sealed continuation"))?;
    let site = site.ok_or_else(|| fault("fresh finalizer requires the sealed continuation"))?;
    if vm.call_depth() != 1 {
        return Err(fault("fresh finalizer requires the recorded root site"));
    }
    let original = match finalizer {
        FinalizerState::Retired {
            read: None,
            original,
        } => original,
        _ => return Err(fault("fresh finalizer requires retired original roots")),
    };
    Ok((site, original))
}

fn alloc_fresh_finalizer_userdata(
    vm: &mut Vm,
    table: &Value,
    key: f64,
    id: &Value,
) -> Result<(), VmError> {
    let (site, _) = checked_fresh_site(vm)?;
    if vm.ip() != site.alloc_ip
        || key != 1.0
        || userdata_id(id)? != site.local
        || site.userdata.is_some()
        || site.cleared
    {
        return Err(fault("fresh allocation requires the sealed source edge"));
    }
    let mut host = vm.host_context();
    let heap = checked_heap(&host)?;
    if checked_table(
        heap,
        table,
        "fresh allocation requires the issued metatable",
    )? != site.metatable
        || heap
            .number_userdata(site.metatable, key)
            .map_err(heap_fault)?
            != Some(site.original)
        || heap.finalizer_flags(site.original).map_err(heap_fault)? != (false, true)
        || heap.stats().collections != 2
        || heap.current_frame().is_some()
        || userdata_locals(&host)?.0.contains_key(&site.local)
    {
        return Err(fault(
            "fresh allocation requires the settled original and idle collection",
        ));
    }
    heap::borrow_published_userdata(&host, site.original).map_err(heap_fault)?;
    let fresh = heap::publish_userdata(&mut host).map_err(heap_fault)?;
    heap::with_heap(&mut host, |heap| {
        heap.set_userdata_metatable(fresh, Some(site.metatable))
    })
    .map_err(heap_fault)?;
    host.scope_state_mut::<UserdataLocals>()
        .unwrap()
        .0
        .insert(site.local, fresh);
    host.scope_state_mut::<RuntimeState>()
        .unwrap()
        .fresh
        .as_mut()
        .unwrap()
        .userdata = Some(fresh);
    Ok(())
}

fn clear_retained_finalizer_edge(vm: &mut Vm, table: &Value, key: f64) -> Result<(), VmError> {
    let state = vm
        .host_context()
        .scope_state::<RuntimeState>()
        .map(|state| state.finalizer);
    if let Some(FinalizerState::FreshRetired {
        publication,
        reclaim,
        ..
    }) = state
    {
        return clear_fresh_reclaim_edge(vm, table, key, publication, reclaim);
    }
    if let Some(FinalizerState::FreshReclaimed { .. }) = state {
        return Err(fault("fresh finalizer already reclaimed"));
    }
    let (site, _) = checked_fresh_site(vm)?;
    if vm.ip() != site.clear_ip || key != 1.0 || site.userdata.is_none() || site.cleared {
        return Err(fault("fresh edge deletion requires the recorded site"));
    }
    let mut host = vm.host_context();
    let heap = checked_heap(&host)?;
    if checked_table(heap, table, "fresh deletion requires the issued metatable")? != site.metatable
        || heap
            .number_userdata(site.metatable, key)
            .map_err(heap_fault)?
            != Some(site.original)
    {
        return Err(fault("fresh deletion requires the original back edge"));
    }
    heap::with_heap(&mut host, |heap| {
        heap.clear_number_edge(site.metatable, key)
    })
    .map_err(heap_fault)?;
    host.scope_state_mut::<RuntimeState>()
        .unwrap()
        .fresh
        .as_mut()
        .unwrap()
        .cleared = true;
    Ok(())
}

// The second certified edge clear, after the fresh owner root frame is gone.
// The first clear removed the original back edge before selection; this one
// removes the edge the second round's child installed, and it may only target
// the fresh typed object on the issued metatable at the recorded post-call IP.
fn clear_fresh_reclaim_edge(
    vm: &mut Vm,
    table: &Value,
    key: f64,
    publication: heap::FinalizerPublication,
    reclaim: Option<FreshReclaimOffset>,
) -> Result<(), VmError> {
    let reclaim =
        reclaim.ok_or_else(|| fault("fresh reclamation requires the certified reclaim site"))?;
    if vm.call_depth() != 1 || vm.ip() != reclaim.clear_ip || key != 1.0 {
        return Err(fault("fresh reclamation requires the recorded clear site"));
    }
    let fresh = publication.userdata();
    let metatable = publication.metatable();
    let mut host = vm.host_context();
    let heap = checked_heap(&host)?;
    if checked_table(
        heap,
        table,
        "fresh reclamation requires the issued metatable",
    )? != metatable
        || heap.number_userdata(metatable, key).map_err(heap_fault)? != Some(fresh)
    {
        return Err(fault("fresh reclamation requires the fresh back edge"));
    }
    heap::with_heap(&mut host, |heap| heap.clear_number_edge(metatable, key))
        .map_err(heap_fault)?;
    Ok(())
}

// The ordinary reclamation of the fresh object. The retirement already proved
// the frame is gone and left the typed token open; this path proves the frame
// generation is stale, the back edge is cleared and the publication still
// names the recorded raw token, then runs one ordinary collection through the
// shared helper. Only the post-collection proof writes the new state.
fn reclaim_fresh_rooted_finalizer(vm: &mut Vm, roots: &Value) -> Result<Value, VmError> {
    let state = vm
        .host_context()
        .scope_state::<RuntimeState>()
        .map(|state| state.finalizer);
    let (local, publication, action, frame, reclaim) = match state {
        Some(FinalizerState::FreshRetired {
            local,
            publication,
            action,
            frame,
            reclaim,
        }) => (local, publication, action, frame, reclaim),
        Some(FinalizerState::FreshReclaimed { .. }) => {
            return Err(fault("fresh finalizer already reclaimed"));
        }
        Some(FinalizerState::FreshCompleted { .. }) => {
            return Err(fault("fresh reclamation requires retired fresh roots"));
        }
        _ => {
            return Err(fault(
                "fresh reclamation requires the certified fresh retirement",
            ));
        }
    };
    let reclaim =
        reclaim.ok_or_else(|| fault("fresh reclamation requires the certified reclaim site"))?;
    if vm.call_depth() != 1 || vm.ip() != reclaim.return_ip() {
        return Err(fault(
            "fresh reclamation requires the recorded root call site",
        ));
    }
    let fresh = publication.userdata();
    let mut host = vm.host_context();
    let heap = checked_heap(&host)?;
    if heap.stats().root_slots != 0
        || heap.stats().live_roots != 0
        || heap.current_frame().is_some()
        || !matches!(heap.rooted_userdata(frame, 0), Err(HeapError::StaleFrame))
        || !matches!(heap.rooted_closure(frame, 1), Err(HeapError::StaleFrame))
        || !heap.userdata_alive(fresh)
        || heap.finalizer_flags(fresh).map_err(heap_fault)? != (false, true)
        || heap
            .number_userdata(publication.metatable(), 1.0)
            .map_err(heap_fault)?
            .is_some()
        || heap.published_userdata_token(fresh).map_err(heap_fault)? != publication.raw()
        || heap::typed_userdata_closed(&host, publication.raw()).map_err(heap_fault)?
    {
        return Err(fault(
            "fresh reclamation requires the cleared edge and stale frame",
        ));
    }
    let collection = runtime_collection(&mut host)?;
    let value = collect(&mut host, roots, collection)?;
    if !heap::typed_userdata_closed(&host, publication.raw()).map_err(heap_fault)? {
        return Err(fault(
            "fresh reclamation requires the closed fresh resource",
        ));
    }
    host.scope_state_mut::<RuntimeState>()
        .expect("reclamation requires an installed owner")
        .finalizer = FinalizerState::FreshReclaimed {
        local,
        publication,
        action,
        frame,
    };
    Ok(value)
}

fn select_fresh_finalizer(vm: &mut Vm, id: &Value) -> Result<Value, VmError> {
    let (site, original) = checked_fresh_site(vm)?;
    if vm.ip() != site.select_ip || userdata_id(id)? != site.local || !site.cleared {
        return Err(fault("fresh selection requires the deleted guest edge"));
    }
    let (publication, callable) = {
        let host = vm.host_context();
        let heap = checked_heap(&host)?;
        let fresh = site
            .userdata
            .ok_or_else(|| fault("fresh userdata missing"))?;
        if checked_userdata_local(&host, heap, id)? != fresh
            || heap
                .number_userdata(site.metatable, 1.0)
                .map_err(heap_fault)?
                .is_some()
            || heap.finalizer_flags(site.original).map_err(heap_fault)? != (false, true)
            || heap.current_frame().is_some()
            || heap.stats().collections != 2
        {
            return Err(fault("fresh selection requires unrooted settled original"));
        }
        let publication =
            heap::FinalizerPublication::preflight(&host, fresh).map_err(heap_fault)?;
        let callable = heap
            .closure_callable(publication.closure())
            .map_err(heap_fault)?;
        (publication, callable)
    };
    require_issued_finalizer(vm, &callable)?;
    let mut host = vm.host_context();
    if !matches!(
        heap::collect_pending_finalizers(&mut host).map_err(heap_fault)?,
        heap::PublishedBoundary::Published { .. }
    ) {
        return Err(fault("fresh selection did not park at Published"));
    }
    let count = publication.observe(&host).map_err(heap_fault)?;
    let fresh = site
        .userdata
        .ok_or_else(|| fault("fresh userdata missing"))?;
    let state = host
        .scope_state_mut::<RuntimeState>()
        .expect("selection requires an installed owner");
    state.fresh = None;
    if let Some(handoff) = site.handoff {
        // The certified suffix owns exactly one fresh handoff. Only that
        // shape transitions out of Retired; the earlier select-only program
        // keeps its established terminal state.
        state.finalizer = FinalizerState::FreshPublished {
            original,
            publication,
            site: FreshHandoffSite {
                post_ip: handoff.post_ip,
                local: site.local,
                metatable: site.metatable,
                original: site.original,
                fresh,
                original_frame_generation: original.frame.parts().1,
                dispatch: site.dispatch,
                completion: site.completion,
                retirement: site.retirement,
                reclaim: site.reclaim,
                peer: site.peer,
                child: site.child,
                peer_alloc_post_ip: site.peer_alloc_post_ip,
            },
        };
    }
    Ok(Value::Float(count as f64))
}

fn read_retained_finalizer_userdata(
    vm: &mut Vm,
    table: &Value,
    key: f64,
) -> Result<Value, VmError> {
    let (depth, ip) = (vm.call_depth(), vm.ip());
    let host = vm.host_context();
    let Some(FinalizerState::Retired {
        read: Some(read), ..
    }) = host
        .scope_state::<RuntimeState>()
        .map(|state| state.finalizer)
    else {
        return Err(fault("metatable read requires sealed finalizer retirement"));
    };
    if depth != 1 || ip != read.return_ip || key != 1.0 {
        return Err(fault(
            "metatable read requires the recorded root site and key",
        ));
    }
    let heap = checked_heap(&host)?;
    if checked_table(heap, table, "metatable read requires a live Lua table")? != read.metatable {
        return Err(fault(
            "metatable read requires the retained finalizer carrier",
        ));
    }
    let Some(userdata) = heap
        .number_userdata(read.metatable, key)
        .map_err(heap_fault)?
    else {
        return Ok(Value::Null);
    };
    if userdata != read.userdata {
        return Err(heap_fault(HeapError::TokenMismatch));
    }
    let raw = heap
        .published_userdata_token(userdata)
        .map_err(heap_fault)?;
    let handle = ResourceHandle::from_raw(raw).map_err(|error| fault(error.to_string()))?;
    let resource = host
        .borrow_resource_with_key::<heap::LuaUserdataResource>(
            handle,
            &heap::LuaUserdataResource::key(),
        )
        .map_err(|error| fault(error.to_string()))?;
    if resource.get().userdata() != userdata {
        return Err(heap_fault(HeapError::TokenMismatch));
    }
    Ok(Value::Int(raw as i64))
}

#[cfg(test)]
pub(crate) fn probe_finalizer_retirement(vm: &mut Vm, id: &Value) -> Result<(), VmError> {
    retire_rooted_finalizer(vm, id)
}

#[cfg(test)]
pub(crate) fn probe_finalizer_completion(
    vm: &mut Vm,
    id: &Value,
    result: &Value,
) -> Result<(), VmError> {
    complete_rooted_finalizer(vm, id, result)
}

#[cfg(test)]
pub(crate) fn probe_fresh_reclamation(vm: &mut Vm, roots: &Value) -> Result<Value, VmError> {
    reclaim_fresh_rooted_finalizer(vm, roots)
}

#[cfg(test)]
pub(crate) fn finalizer_completion_state(host: &HostContext<'_>) -> Option<&'static str> {
    match host.scope_state::<RuntimeState>()?.finalizer {
        FinalizerState::CompletionIssued { .. } => Some("CompletionIssued"),
        FinalizerState::Completed => Some("Completed"),
        FinalizerState::RetirementReady { .. } => Some("RetirementReady"),
        FinalizerState::Retired { .. } => Some("Retired"),
        FinalizerState::FreshPublished { .. } => Some("FreshPublished"),
        FinalizerState::FreshResumedPending { .. } => Some("FreshResumedPending"),
        FinalizerState::FreshHandedOff { .. } => Some("FreshHandedOff"),
        FinalizerState::FreshDispatchIssued { .. } => Some("FreshDispatchIssued"),
        FinalizerState::FreshCompleted { .. } => Some("FreshCompleted"),
        FinalizerState::FreshRetired { .. } => Some("FreshRetired"),
        FinalizerState::FreshReclaimed { .. } => Some("FreshReclaimed"),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) fn finalizer_handoff(
    host: &HostContext<'_>,
) -> Option<(heap::TakenPendingFinalizer, heap::RootFrameId)> {
    match host.scope_state::<RuntimeState>()?.finalizer {
        FinalizerState::HandedOff { action, frame, .. } => Some((action, frame)),
        _ => None,
    }
}

/// The identity the fresh retirement state retains. It is the whole state
/// contract, and the observation exists so a test can prove the retired
/// identity is the completion's and that no frame authority travels with it.
#[cfg(test)]
pub(crate) fn finalizer_fresh_retirement(
    host: &HostContext<'_>,
) -> Option<(
    u32,
    heap::FinalizerPublication,
    heap::TakenPendingFinalizer,
    heap::RootFrameId,
)> {
    match host.scope_state::<RuntimeState>()?.finalizer {
        FinalizerState::FreshRetired {
            local,
            publication,
            action,
            frame,
            ..
        } => Some((local, publication, action, frame)),
        _ => None,
    }
}

/// The identity the reclamation state retains after the ordinary collection
/// closed the fresh resource. The frame it names is already stale.
#[cfg(test)]
pub(crate) fn finalizer_fresh_reclamation(
    host: &HostContext<'_>,
) -> Option<(
    u32,
    heap::FinalizerPublication,
    heap::TakenPendingFinalizer,
    heap::RootFrameId,
)> {
    match host.scope_state::<RuntimeState>()?.finalizer {
        FinalizerState::FreshReclaimed {
            local,
            publication,
            action,
            frame,
        } => Some((local, publication, action, frame)),
        _ => None,
    }
}

fn require_child_metatable_frame(
    vm: &Vm,
    id: &Value,
    slot: u8,
    return_ip: usize,
) -> Result<(), VmError> {
    let frames = vm.execution_frames();
    let valid = vm.call_depth() == 2
        && frames.last().is_some_and(|child| {
            child.prototype_id == Some(vm.program().root_callable_bindings[0].prototype_id)
                && matches!(child.continuation, vm::vm::VmFrameContinuation::ResumeBytecode { return_ip: actual }
                    if actual == return_ip)
                && vm.locals().get(child.local_base + usize::from(slot)) == Some(id)
        });
    if !valid {
        return Err(fault(
            "metatable write requires the recorded finalizer child frame",
        ));
    }
    Ok(())
}

// One child metatable loan: the certified child site, the state that spends
// it and the return IP the child frame must resume at. The first completion
// round and the fresh dispatch round each own a separate, one-use loan.
fn metatable_loan(
    state: FinalizerState,
) -> Option<(
    u32,
    heap::FinalizerPublication,
    heap::TakenPendingFinalizer,
    heap::RootFrameId,
    ChildMetatableSite,
    usize,
)> {
    match state {
        FinalizerState::CompletionIssued {
            local,
            publication,
            action,
            frame,
            site,
        } => {
            let child = site.child_metatable?;
            Some((
                local,
                publication,
                action,
                frame,
                child,
                site.call_value_ip + 2,
            ))
        }
        FinalizerState::FreshDispatchIssued {
            local,
            publication,
            action,
            frame,
            site,
            metatable_stage,
            ..
        } => {
            let child = site.child?;
            Some((
                local,
                publication,
                action,
                frame,
                ChildMetatableSite {
                    stage: metatable_stage?,
                    ..child
                },
                site.dispatch?.return_ip(),
            ))
        }
        _ => None,
    }
}

fn get_rooted_finalizer_metatable(vm: &mut Vm, id: &Value) -> Result<Value, VmError> {
    let state = vm
        .host_context()
        .scope_state::<RuntimeState>()
        .map(|state| state.finalizer);
    let Some((local, publication, action, frame, child, return_ip)) =
        state.and_then(metatable_loan)
    else {
        return Err(fault("metatable getter requires a finalizer child loan"));
    };
    if child.stage != ChildMetatableStage::Getter {
        return Err(fault(
            "metatable getter requires an unused finalizer child loan",
        ));
    }
    if vm.ip() != child.getter_return_ip || userdata_id(id)? != local {
        return Err(fault(
            "metatable getter requires the recorded child site and userdata ID",
        ));
    }
    require_child_metatable_frame(vm, id, child.param_slot, return_ip)?;
    let mut host = vm.host_context();
    check_finalizer_action(&host, id, publication, action)?;
    let metatable = publication
        .rooted_metatable(&host, frame)
        .map_err(heap_fault)?;
    advance_metatable_loan(&mut host, ChildMetatableStage::Store);
    Ok(metatable)
}

fn advance_metatable_loan(host: &mut HostContext<'_>, stage: ChildMetatableStage) {
    let state = host
        .scope_state_mut::<RuntimeState>()
        .expect("checked owner");
    match &mut state.finalizer {
        FinalizerState::CompletionIssued { site, .. } => {
            site.child_metatable
                .as_mut()
                .expect("checked child loan")
                .stage = stage;
        }
        FinalizerState::FreshDispatchIssued {
            metatable_stage, ..
        } => {
            *metatable_stage.as_mut().expect("checked fresh child loan") = stage;
        }
        _ => unreachable!("checked finalizer state"),
    }
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) enum ChildMetatableControl {
    EarlyGetter,
    WrongGetterId,
    WrongStoreId,
    WrongKey,
    WrongCarrier,
    Replay,
}

#[cfg(test)]
pub(crate) fn register_child_metatable_control(
    registry: &mut HostFunctionRegistry,
    control: ChildMetatableControl,
) -> Result<(), VmError> {
    struct Control {
        op: Op,
        control: ChildMetatableControl,
        first_table: Option<Value>,
    }
    impl HostOwnedFunction for Control {
        fn call(&mut self, call: &mut OwnedHostCall<'_>) -> Result<CallOutcome, VmError> {
            use ChildMetatableControl::*;
            match (self.op, self.control) {
                (Op::GetRootedFinalizerMetatable, WrongGetterId) => {
                    get_rooted_finalizer_metatable(call.vm(), &Value::Float(4.0))?;
                    panic!("getter accepted the peer ID");
                }
                (Op::SetNumberUserdata, control) => {
                    let [table, Value::Float(key), id] = call.args() else {
                        panic!("sealed numeric store arguments");
                    };
                    let (table, key, id) = (table.clone(), *key, id.clone());
                    if let Some(first) = &self.first_table {
                        let vm = call.vm();
                        match control {
                            WrongStoreId => {
                                store_number_userdata(vm, &table, key, &Value::Float(4.0))?;
                            }
                            WrongKey => {
                                store_number_userdata(vm, &table, 2.0, &id)?;
                            }
                            WrongCarrier => {
                                store_number_userdata(vm, first, key, &id)?;
                            }
                            Replay => {
                                store_number_userdata(vm, &table, key, &id)?;
                                store_number_userdata(vm, &table, key, &id)?;
                            }
                            EarlyGetter | WrongGetterId => unreachable!(),
                        }
                        panic!("store accepted invalid child metatable authority");
                    }
                    if matches!(control, EarlyGetter) {
                        get_rooted_finalizer_metatable(call.vm(), &id)?;
                        panic!("getter accepted another child call site");
                    }
                    self.first_table = Some(table);
                }
                _ => {}
            }
            Adapter { op: self.op }.call(call)
        }
    }
    register_adapters(registry, move |op| {
        Box::new(Control {
            op,
            control,
            first_table: None,
        })
    })
}

/// Forge the second peer reallocation at a wrong site, a wrong depth, or a
/// second time. Each variant drives the same guard the production adapter
/// uses, so a refusal must leave the mapping and owner state unchanged.
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) enum SecondPeerControl {
    WrongIp,
    WrongDepth,
    Repeat,
}

#[cfg(test)]
pub(crate) fn register_second_peer_control(
    registry: &mut HostFunctionRegistry,
    control: SecondPeerControl,
) -> Result<(), VmError> {
    use SecondPeerControl::*;
    struct Control {
        op: Op,
        control: SecondPeerControl,
    }
    impl HostOwnedFunction for Control {
        fn call(&mut self, call: &mut OwnedHostCall<'_>) -> Result<CallOutcome, VmError> {
            let number = match call.args() {
                [Value::Float(number)] => Some(*number),
                _ => None,
            };
            if matches!(self.op, Op::AllocUserdataLocal)
                && let Some(number) = number
            {
                let id = Value::Float(number);
                let (ip, depth) = (call.vm().ip(), call.vm().call_depth());
                let outcome = match self.control {
                    WrongIp => second_peer_reallocation(call.vm(), &id, number, ip + 1, depth),
                    WrongDepth => second_peer_reallocation(call.vm(), &id, number, ip, depth + 1),
                    Repeat => match second_peer_reallocation(call.vm(), &id, number, ip, depth)? {
                        // The first replacement succeeded; the second must be
                        // refused as already spent.
                        Some(_) => second_peer_reallocation(call.vm(), &id, number, ip, depth),
                        None => Ok(None),
                    },
                };
                if let Some(value) = outcome? {
                    return Ok(CallOutcome::Return(CallReturn::one(value)));
                }
            }
            Adapter { op: self.op }.call(call)
        }
    }
    register_adapters(registry, move |op| Box::new(Control { op, control }))
}

#[cfg(test)]
pub(crate) fn peer_reallocated(host: &HostContext<'_>) -> Option<bool> {
    match &host.scope_state::<RuntimeState>()?.finalizer {
        FinalizerState::FreshDispatchIssued {
            peer_reallocated, ..
        } => Some(*peer_reallocated),
        _ => None,
    }
}

fn store_number_userdata(
    vm: &mut Vm,
    table: &Value,
    key: f64,
    id: &Value,
) -> Result<Value, VmError> {
    let (target, token, state) = {
        let mut host = vm.host_context();
        runtime_collection(&mut host)?;
        let heap = checked_heap(&host)?;
        (
            checked_table(heap, table, "userdata store requires a live Lua table")?,
            checked_userdata_local(&host, heap, id)?,
            host.scope_state::<RuntimeState>()
                .expect("checked owner")
                .finalizer,
        )
    };
    let mut spends_loan = false;
    if let Some((local, publication, action, frame, child, return_ip)) = metatable_loan(state)
        && (vm.ip() == child.store_return_ip
            || target == publication.metatable()
            || child.stage != ChildMetatableStage::Getter)
    {
        if child.stage != ChildMetatableStage::Store
            || vm.ip() != child.store_return_ip
            || target != publication.metatable()
            || key != 1.0
            || userdata_id(id)? != local
        {
            return Err(fault(
                "metatable store requires the one-use child site, key, ID and carrier",
            ));
        }
        require_child_metatable_frame(vm, id, child.param_slot, return_ip)?;
        let host = vm.host_context();
        check_finalizer_action(&host, id, publication, action)?;
        publication
            .rooted_metatable(&host, frame)
            .map_err(heap_fault)?;
        spends_loan = true;
    }
    let mut host = vm.host_context();
    heap::with_heap(&mut host, |heap| {
        heap.set_number_userdata(target, key, token)
    })
    .map_err(heap_fault)?;
    if spends_loan {
        advance_metatable_loan(&mut host, ChildMetatableStage::Written);
    }
    Ok(Value::Null)
}

/// `rawequal(table[key], id)` for one numeric key and one userdata local.
///
/// Lua compares identity, so two values of different types are unequal rather
/// than an error. The admitted operand pair is one numeric index of a table
/// local and one userdata local, and an admitted write can leave nil, a
/// number, a string, a table, or another userdata under that index. Each pair
/// answers:
///
/// - no entry, a number, a string, a table, a closure or a cell: `false`;
/// - the same userdata identity: `true`;
/// - a different userdata identity: `false`.
///
/// `LuaHeap::number_userdata` reports a stored table, closure or cell as
/// `WrongKind` because it is a userdata-only reader. That error is the answer
/// here and not a fault. A missing table handle, a stale generation or an
/// out-of-range userdata local still faults: those are broken calls, not
/// different values.
fn userdata_rawequal_number(
    host: &HostContext<'_>,
    table: &Value,
    key: f64,
    id: &Value,
) -> Result<Value, VmError> {
    let heap = checked_heap(host)?;
    let table = checked_table(
        heap,
        table,
        "userdata observation requires a live Lua table",
    )?;
    let local = checked_userdata_local(host, heap, id)?;
    match heap.number_userdata(table, key) {
        Ok(edge) => Ok(Value::Bool(edge == Some(local))),
        Err(HeapError::WrongKind) => Ok(Value::Bool(false)),
        Err(error) => Err(heap_fault(error)),
    }
}

fn pack_table(host: &mut HostContext<'_>, args: &[Value], text: bool) -> Result<Value, VmError> {
    let [Value::Array(values), Value::Float(n)] = args else {
        return Err(fault("pack_table requires an array and a float count"));
    };
    let width = values.len();
    if width > PACK_MAX_WIDTH || *n != width as f64 {
        return Err(fault("pack_table argument width or count mismatch"));
    }
    let mut payload = [None; PACK_MAX_WIDTH];
    let mut has_text = false;
    for (slot, value) in payload.iter_mut().zip(values.iter()) {
        *slot = match value {
            Value::Null => None,
            Value::Float(number) if number.is_finite() => Some(value),
            Value::String(_) if text => {
                has_text = true;
                Some(value)
            }
            _ if text => {
                return Err(fault(
                    "pack_table_text requires finite floats, strings or nil",
                ));
            }
            _ => return Err(fault("pack_table requires finite floats or nil")),
        };
    }
    if text && !has_text {
        return Err(fault("pack_table_text requires at least one string"));
    }
    let payload = &payload[..width];
    let _ = runtime_collection(host)?;
    checked_heap(host)?
        .preflight_pack(payload)
        .map_err(heap_fault)?;
    let (table, value) = heap::publish_issued_guest(host).map_err(heap_fault)?;
    host.scope_state_mut::<LuaHeap>()
        .expect("the published pack retains its heap")
        .fill_pack(table, payload);
    Ok(value)
}

fn set_edge(
    host: &mut HostContext<'_>,
    from: &Value,
    key: &Value,
    to: &Value,
) -> Result<Value, VmError> {
    let heap = checked_heap(host)?;
    let from = checked_table(heap, from, "edge source is not a live Lua table")?;
    let class = heap.guest_class(to);
    let issued = heap.issued_value(from).map_err(heap_fault)?;
    // Determine the full write before entering the mutation. The heap's
    // number-key operations preflight NaN and the storage/phase limits.
    //
    // The value classes here are the ones the heap stores. A number is an
    // ordinary scalar field under a named key and an ordinary scalar record
    // under a numeric key: `write_edge` keeps it as `EdgeValue::Scalar`, and
    // `named_value` / `number_value` return it unchanged. A bool at a numeric
    // key has no arm, because there is no numeric-key bool writer to call.
    let write = match (key, class, to) {
        (Value::String(name), GuestClass::Table(target), _) => EdgeWrite::NamedTable(name, target),
        // A number is an ordinary scalar at any named key. Under the reserved
        // `__mode` name it is stored but never parsed, which disables weak
        // mode exactly as Lua ignores a non-string mode.
        (
            Value::String(name),
            _,
            Value::Bool(_) | Value::String(_) | Value::Null | Value::Float(_),
        ) => EdgeWrite::NamedScalar(name, to),
        (Value::Float(key), GuestClass::Table(target), _) => EdgeWrite::NumberTable(*key, target),
        (Value::Float(key), _, Value::String(_) | Value::Float(_)) => {
            EdgeWrite::NumberScalar(*key, to)
        }
        (Value::Float(key), _, Value::Null) => EdgeWrite::NumberClear(*key),
        (Value::String(_) | Value::Float(_), _, _) => {
            return Err(fault("edge target is not an admitted Lua value"));
        }
        _ => {
            let key = checked_object_operand(heap, key, "object edge key")?;
            match (class, to) {
                (GuestClass::Table(target), _) => EdgeWrite::ObjectTable(key, target),
                (_, Value::String(_)) => EdgeWrite::ObjectString(key, to),
                (_, Value::Null) => EdgeWrite::ObjectClear(key),
                _ => {
                    return Err(fault(
                        "object edge target requires a Lua string, nil or live issued table",
                    ));
                }
            }
        }
    };
    heap::with_heap(host, |heap| match write {
        EdgeWrite::NamedTable(name, target) => heap.set_named_edge(from, name, target),
        EdgeWrite::NamedScalar(name, value) => heap.set_named_scalar(from, name, value.clone()),
        EdgeWrite::NumberTable(key, target) => heap.set_number_edge(from, key, target),
        // Preserve the narrow first list-initializer write on a marked
        // survivor. Unmarked receivers use the ordinary writer, which checks
        // whether the saved tail condemns them and allows nonempty late tables.
        EdgeWrite::NumberScalar(key, value)
            if key == 1.0
                && matches!(value, Value::Float(_))
                && heap.has_sweep_tail()
                && heap.table_marked(from) =>
        {
            heap.set_first_published_number_scalar(from, key, value.clone())
        }
        EdgeWrite::NumberScalar(key, value) => heap.set_number_scalar(from, key, value.clone()),
        EdgeWrite::NumberClear(key) => heap.clear_number_edge(from, key),
        EdgeWrite::ObjectTable(key, target) => heap.set_object_edge(from, key, target),
        EdgeWrite::ObjectString(key, value) => heap.set_object_scalar(from, key, value.clone()),
        EdgeWrite::ObjectClear(key) => heap.clear_object_edge(from, key),
    })
    .map_err(heap_fault)?;
    Ok(issued)
}

enum EdgeWrite<'a> {
    NamedTable(&'a str, TableRef),
    NamedScalar(&'a str, &'a Value),
    NumberTable(f64, TableRef),
    NumberScalar(f64, &'a Value),
    NumberClear(f64),
    ObjectTable(TableRef, TableRef),
    ObjectString(TableRef, &'a Value),
    ObjectClear(TableRef),
}

fn checked_object_operand(heap: &LuaHeap, value: &Value, role: &str) -> Result<TableRef, VmError> {
    match heap.guest_class(value) {
        GuestClass::Table(table) => Ok(table),
        GuestClass::Unissued if matches!(value, Value::Array(_)) => {
            Err(fault(format!("{role} is not a live issued Lua table")))
        }
        _ => Err(fault(format!("{role} requires a Lua table"))),
    }
}

fn read_number(host: &HostContext<'_>, owner: &Value, key: f64) -> Result<Value, VmError> {
    let heap = checked_heap(host)?;
    let owner = checked_table(heap, owner, "numeric read owner is not a live Lua table")?;
    match heap.number_value(owner, key).map_err(heap_fault)? {
        value @ Value::Float(_) => Ok(value),
        _ => Err(fault("numeric table read requires a stored number")),
    }
}

fn read_named_number(host: &HostContext<'_>, owner: &Value, key: &str) -> Result<Value, VmError> {
    let heap = checked_heap(host)?;
    let owner = checked_table(heap, owner, "named read owner is not a live Lua table")?;
    match heap.named_value(owner, key).map_err(heap_fault)? {
        value @ Value::Float(_) => Ok(value),
        _ => Err(fault("named table read requires a stored number")),
    }
}

/// Private staged numeric-key read: return the exact table stored at the key,
/// or nil when the weak entry was already cleared. Any other stored class is a
/// contract fault, not a guest value. This uses the existing heap lookup.
fn read_pending_table(vm: &mut Vm, owner: &Value, key: f64) -> Result<Value, VmError> {
    if !key.is_finite() {
        return Err(fault("pending read requires a finite numeric key"));
    }
    let host = vm.host_context();
    let heap = checked_heap(&host)?;
    let owner = checked_table(heap, owner, "pending read owner is not a live Lua table")?;
    let value = heap.number_value(owner, key).map_err(heap_fault)?;
    match &value {
        Value::Null => Ok(Value::Null),
        value => match heap.guest_class(value) {
            GuestClass::Table(_) => Ok(value.clone()),
            _ => Err(fault("pending read requires a table or nil result")),
        },
    }
}

fn raw_get_object(host: &HostContext<'_>, owner: &Value, key: &Value) -> Result<Value, VmError> {
    let heap = checked_heap(host)?;
    let owner = checked_object_operand(heap, owner, "rawget owner")?;
    // Only the proven initializer path dispatches a numeric operand. Keep
    // the established object-key string-or-nil contract and import schema.
    if let Value::Float(key) = key {
        if !key.is_finite() {
            return Err(fault("numeric rawget requires a finite key"));
        }
        return match heap.number_value(owner, *key).map_err(heap_fault)? {
            result @ Value::String(_) => Ok(result),
            _ => Err(fault("numeric rawget requires a stored string")),
        };
    }
    let key = checked_object_operand(heap, key, "rawget key")?;
    match heap.object_value(owner, key).map_err(heap_fault)? {
        result @ (Value::String(_) | Value::Null) => Ok(result),
        _ => Err(fault("object rawget requires a Lua string or nil result")),
    }
}

/// `next(owner) == nil`, answered from the edge chain.
///
/// The question is about keys only: a table is empty exactly when it has no
/// guest key, whatever class of value sits under those keys. Asking
/// `next_guest` would decode the stored value, and a userdata, closure or cell
/// edge faults that decode with `NextUnsupported`, "next key is not a guest
/// key". This asks the heap's emptiness query instead, which walks the same
/// chain and decodes nothing.
fn next_is_empty(host: &HostContext<'_>, owner: &Value) -> Result<Value, VmError> {
    let heap = checked_heap(host)?;
    let owner = checked_object_operand(heap, owner, "next owner")?;
    let empty = heap.next_guest_empty(owner).map_err(heap_fault)?;
    Ok(Value::Bool(empty))
}

fn set_metatable(
    host: &mut HostContext<'_>,
    owner: &Value,
    metatable: &Value,
) -> Result<Value, VmError> {
    let heap = checked_heap(host)?;
    let owner = checked_table(heap, owner, "metatable owner is not a live Lua table")?;
    let metatable = match metatable {
        Value::Null => None,
        value => Some(checked_table(
            heap,
            value,
            "metatable target is not a live Lua table",
        )?),
    };
    // Lua 5.2 checks both operand types before the protection guard. The
    // current metatable and its `__metatable` field are read raw: no
    // `__index`, no metatable-of-the-metatable. A nil field is absent, while
    // every other value, including false, protects the binding. The guard does
    // not look at the new value, so clearing a protected binding is refused.
    if let Some(current) = heap.metatable(owner).map_err(heap_fault)?
        && !matches!(
            heap.named_value(current, "__metatable")
                .map_err(heap_fault)?,
            Value::Null
        )
    {
        return Err(fault("cannot change a protected metatable"));
    }
    let issued = heap.issued_value(owner).map_err(heap_fault)?;
    heap::with_heap(host, |heap| heap.set_metatable(owner, metatable)).map_err(heap_fault)?;
    Ok(issued)
}

fn raw_len(host: &HostContext<'_>, value: &Value) -> Result<Value, VmError> {
    let length = match value {
        Value::String(text) => text.len() as f64,
        Value::Bytes(bytes) => bytes.len() as f64,
        value => {
            let heap = checked_heap(host)?;
            let table = checked_table(heap, value, "rawlen operand is not a live Lua table")?;
            heap.raw_sequence_len(table).map_err(heap_fault)?
        }
    };
    Ok(Value::Float(length))
}

fn collect_count(host: &HostContext<'_>) -> Result<Value, VmError> {
    Ok(Value::Float(checked_heap(host)?.logical_kib()))
}

/// The eight upstream `collectgarbage` options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GcOption {
    Stop,
    Restart,
    Collect,
    Count,
    Step,
    SetPause,
    SetStepMul,
    IsRunning,
}

fn lua_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "nil",
        Value::Int(_) | Value::Float(_) => "number",
        Value::Bool(_) => "boolean",
        Value::String(_) | Value::Bytes(_) => "string",
        Value::Array(_) | Value::Map(_) => "table",
        Value::Callable(_) => "function",
    }
}

/// The option matches before the data argument converts; an absent or `nil`
/// first argument means `collect`, and a numeric option is reported as the
/// invalid option text rather than a type error.
fn parse_gc_option(option: Option<&Value>) -> Result<GcOption, VmError> {
    let text = match option {
        None | Some(Value::Null) => return Ok(GcOption::Collect),
        Some(Value::String(text)) => text.as_str(),
        Some(Value::Float(number)) => {
            return Err(fault(format!(
                "bad argument #1 to 'collectgarbage' (invalid option '{number}')"
            )));
        }
        Some(Value::Int(number)) => {
            return Err(fault(format!(
                "bad argument #1 to 'collectgarbage' (invalid option '{number}')"
            )));
        }
        Some(other) => {
            return Err(fault(format!(
                "bad argument #1 to 'collectgarbage' (string expected, got {})",
                lua_type_name(other)
            )));
        }
    };
    Ok(match text {
        "stop" => GcOption::Stop,
        "restart" => GcOption::Restart,
        "collect" => GcOption::Collect,
        "count" => GcOption::Count,
        "step" => GcOption::Step,
        "setpause" => GcOption::SetPause,
        "setstepmul" => GcOption::SetStepMul,
        "isrunning" => GcOption::IsRunning,
        _ => {
            return Err(fault(format!(
                "bad argument #1 to 'collectgarbage' (invalid option '{text}')"
            )));
        }
    })
}

/// Converts the second argument even when the option ignores it. Absent or
/// `nil` is 0; a number truncates toward zero; a numeric string converts.
fn parse_gc_data(data: Option<&Value>) -> Result<i32, VmError> {
    let value = match data {
        None | Some(Value::Null) => return Ok(0),
        Some(value) => value,
    };
    match value {
        Value::Float(number) => Ok(gc_numeric_string::gc_float_to_i32(*number)),
        Value::Int(number) => Ok(*number as i32),
        Value::String(text) => parse_gc_numeric_string(text).ok_or_else(|| {
            fault("bad argument #2 to 'collectgarbage' (number expected, got string)")
        }),
        other => Err(fault(format!(
            "bad argument #2 to 'collectgarbage' (number expected, got {})",
            lua_type_name(other)
        ))),
    }
}

/// Strict production `collectgarbage(option, data)` surface.
///
/// Option parsing precedes data conversion, the data value converts even for
/// options that ignore it, and the returned type matches upstream: `0` for
/// `stop`/`restart`/`collect`, a fractional KiB number for `count`, a boolean
/// for `step`/`isrunning`, and the previous value for the two setters.
pub(crate) fn collectgarbage_option(
    host: &mut HostContext<'_>,
    option: Option<&Value>,
    data: Option<&Value>,
) -> Result<Value, VmError> {
    let option = parse_gc_option(option)?;
    let data = parse_gc_data(data)?;
    let collection = runtime_collection(host)?;
    match option {
        GcOption::Stop => {
            heap::with_heap(host, |heap| {
                heap.scheduler_stop();
                Ok(())
            })
            .map_err(heap_fault)?;
            Ok(Value::Float(0.0))
        }
        GcOption::Restart => {
            heap::with_heap(host, |heap| {
                heap.scheduler_restart(data);
                Ok(())
            })
            .map_err(heap_fault)?;
            Ok(Value::Float(0.0))
        }
        GcOption::Collect => {
            // `Collection::Disabled` stays distinct from guest `stop`: a
            // disabled explicit collection is a no-op and does not write the
            // stopped threshold.
            if matches!(collection, Collection::Disabled) {
                return Ok(Value::Float(0.0));
            }
            heap::scheduler_collect(host).map_err(heap_fault)?;
            Ok(Value::Float(0.0))
        }
        GcOption::Count => Ok(Value::Float(checked_heap(host)?.logical_kib())),
        GcOption::Step => {
            step_after_validation(host, collection, data, SchedulerRoots::Missing(&[]))
        }
        GcOption::SetPause => {
            let previous = heap::with_heap(host, |heap| Ok(heap.scheduler_set_pause(data as u32)))
                .map_err(heap_fault)?;
            Ok(Value::Float(f64::from(previous as i32)))
        }
        GcOption::SetStepMul => {
            let previous =
                heap::with_heap(host, |heap| Ok(heap.scheduler_set_stepmul(data as u32)))
                    .map_err(heap_fault)?;
            Ok(Value::Float(f64::from(previous as i32)))
        }
        GcOption::IsRunning => {
            let running = heap::with_heap(host, |heap| Ok(!heap.scheduler_state().stopped()))
                .map_err(heap_fault)?;
            Ok(Value::Bool(running))
        }
    }
}

fn collectgarbage_step(
    host: &mut HostContext<'_>,
    data: Option<&Value>,
    roots: SchedulerRoots<'_>,
) -> Result<Value, VmError> {
    let data = parse_gc_data(data)?;
    let collection = runtime_collection(host)?;
    step_after_validation(host, collection, data, roots)
}

fn step_after_validation(
    host: &mut HostContext<'_>,
    collection: Collection,
    data: i32,
    roots: SchedulerRoots<'_>,
) -> Result<Value, VmError> {
    if matches!(collection, Collection::Disabled) {
        return Ok(Value::Bool(false));
    }
    heap::scheduler_step_with_roots(host, data, roots)
        .map(Value::Bool)
        .map_err(heap_fault)
}

/// Same step `collectgarbage('step')` calls, with an exact root packet.
/// Production lowering builds that packet itself; this entry only lets a
/// test supply one.
#[cfg(test)]
pub(crate) fn step_exact_for_test(
    host: &mut HostContext<'_>,
    data: i32,
    roots: &[TableRef],
) -> Result<bool, HeapError> {
    let packet = ValidatedPacket(roots.to_vec());
    heap::scheduler_step_with_roots(host, data, SchedulerRoots::Exact(&packet))
}

/// Called after all issuance checks, before publishing the dispatch state.
pub(crate) fn enter_finalizer_callback(host: &mut HostContext<'_>) -> Result<(), VmError> {
    heap::scheduler_enter_finalizer(host).map_err(heap_fault)
}

pub(crate) fn leave_finalizer_callback(host: &mut HostContext<'_>) -> Result<(), VmError> {
    if !heap::scheduler_restore_finalizer(host) {
        return Err(fault("finalizer callback scope is not open"));
    }
    Ok(())
}

/// Decodes the exactly proven source-step root packet with the same read-only
/// preflight `collect` uses: packed array width, every entry a live table and
/// no duplicate identity. It deliberately charges no frame occupancy: the
/// heap charges the no-tail packet after the committed-batch refusal and the
/// disabled short-circuit, before any threshold, debt or mark write, so this
/// preflight can never mask those diagnostics. A published tail opens no frame
/// and marks nothing, so its step never consumes root occupancy.
pub(super) fn step_root_tables(
    host: &HostContext<'_>,
    roots: &Value,
) -> Result<ValidatedPacket, VmError> {
    let Value::Array(values) = roots else {
        return Err(fault("collection requires a packed root set"));
    };
    let width = u32::try_from(values.len()).map_err(|_| fault("collection root limit exceeded"))?;
    if width > ROOT_LIMIT {
        return Err(fault("collection root limit exceeded"));
    }
    let heap = checked_heap(host)?;
    let mut tables = Vec::with_capacity(values.len());
    for value in values.iter() {
        let table = checked_table(heap, value, "collection requires a live table root")?;
        if tables.contains(&table) {
            return Err(fault("duplicate root in collection"));
        }
        tables.push(table);
    }
    Ok(ValidatedPacket(tables))
}

fn collect(
    host: &mut HostContext<'_>,
    roots: &Value,
    collection: Collection,
) -> Result<Value, VmError> {
    let Value::Array(values) = roots else {
        return Err(fault("collection requires a packed root set"));
    };
    let width = u32::try_from(values.len()).map_err(|_| fault("collection root limit exceeded"))?;
    if width > ROOT_LIMIT {
        return Err(fault("collection root limit exceeded"));
    }

    let heap = checked_heap(host)?;
    let mut tables = Vec::with_capacity(values.len());
    for value in values.iter() {
        let table = checked_table(heap, value, "collection requires a live table root")?;
        if tables.contains(&table) {
            return Err(fault("duplicate root in collection"));
        }
        tables.push(table);
    }
    if matches!(collection, Collection::Disabled) {
        return Ok(Value::Float(0.0));
    }
    heap::scheduler_collect_with_roots(host, &tables).map_err(heap_fault)?;
    Ok(Value::Float(0.0))
}

#[cfg(test)]
pub(super) fn snapshot(vm: &mut Vm) -> (heap::HeapStats, heap::ScanMeter, usize) {
    let host = vm.host_context();
    let heap = checked_heap(&host).expect("owner heap");
    (heap.stats(), heap.scan_meter(), host.resource_count())
}

#[cfg(test)]
pub(super) fn table_identity(vm: &mut Vm, value: &Value) -> Option<(u64, u32, u32)> {
    let host = vm.host_context();
    let table = checked_table(checked_heap(&host).ok()?, value, "not a table").ok()?;
    Some((table.domain(), table.slot(), table.generation()))
}

pub(crate) fn fixed_module_catalog() -> Result<Arc<HostApiCatalog>, VmError> {
    static CATALOG: OnceLock<Result<Arc<HostApiCatalog>, String>> = OnceLock::new();
    CATALOG
        .get_or_init(|| {
            let mut builder = HostApiBuilder::new();
            let array = HostTypeSchema::Array(Box::new(HostTypeSchema::Unknown));
            for (index, name) in MODULE_OPS.into_iter().enumerate() {
                let mut params = vec![HostParamSchema::value("slot", HostTypeSchema::Int)];
                if index == 1 {
                    params.push(HostParamSchema::value("value", array.clone()));
                }
                builder.function(HostFunctionSchema::with_return(
                    name,
                    params,
                    if index == 0 {
                        HostTypeSchema::Bool
                    } else {
                        array.clone()
                    },
                ));
            }
            builder.build().map(Arc::new).map_err(|e| e.to_string())
        })
        .as_ref()
        .map(Arc::clone)
        .map_err(|err| fault(err.clone()))
}

const MODULE_OPS: [&str; 3] = [
    "lua_internal::module_begin",
    "lua_internal::module_commit",
    "lua_internal::module_hit",
];

pub(crate) fn bind_fixed_module_hosts(vm: &mut Vm) -> Result<(), VmError> {
    let mut registry = HostFunctionRegistry::new();
    register(&mut registry)?;
    register_fixed_module(&mut registry)?;
    registry.bind_vm_cached(vm)
}

fn register_fixed_module(registry: &mut HostFunctionRegistry) -> Result<(), VmError> {
    let catalog = fixed_module_catalog()?;
    for (op, name) in MODULE_OPS.into_iter().enumerate() {
        let function = catalog
            .function(name)
            .ok_or_else(|| fault("missing fixed-module schema"))?;
        let schema = HostImportSchema::from_function(&catalog, function);
        registry.register_exact_owned(name, schema.arity() as u8, schema, move |_| {
            Box::new(ModuleAdapter(op))
        })?;
        registry.authorize_registered_builtin_import(name);
    }
    Ok(())
}

struct ModuleAdapter(usize);
impl HostOwnedFunction for ModuleAdapter {
    fn call(&mut self, call: &mut OwnedHostCall<'_>) -> Result<CallOutcome, VmError> {
        let value = match (self.0, call.args()) {
            (0 | 2, [Value::Int(0)]) => None,
            (1, [Value::Int(0), value]) => Some(value.clone()),
            _ => return Err(fault("invalid module slot or arguments")),
        };
        let vm = call.vm();
        let ip = vm.ip();
        // Owned Core host dispatch includes its own frame in call_depth.
        let depth = vm
            .call_depth()
            .checked_sub(1)
            .ok_or_else(|| fault("missing owned host frame"))?;
        let scope = vm.execution_scope().resources().arena_id();
        let program = std::ptr::from_ref(vm.program());
        let mut host = vm.host_context();
        let owner = host
            .scope_state_mut::<LuaHeap>()
            .ok_or_else(|| fault("missing fixed-module heap"))?;
        let result = owner
            .module_cache_dispatch(program, scope, depth, ip, self.0, value.as_ref())
            .map_err(heap_fault)?;
        Ok(CallOutcome::Return(CallReturn::one(result)))
    }
}

pub(crate) fn authorize_fixed_module(
    vm: &mut Vm,
    program: &Arc<vm::Program>,
    scope: u64,
    sites: [[usize; 3]; 2],
) -> Result<(), VmError> {
    if !std::ptr::eq(vm.program(), program.as_ref())
        || vm.execution_scope().resources().arena_id() != scope
        || vm.ip() != 0
        || vm.call_depth() != 0
    {
        return Err(fault(
            "fixed-module authorization does not match the VM entry",
        ));
    }
    let mut host = vm.host_context();
    host.scope_state_mut::<LuaHeap>()
        .ok_or_else(|| fault("missing fixed-module heap"))?
        .install_module_cache(Arc::clone(program), scope, sites)
        .map_err(heap_fault)
}

pub(crate) fn abandon_fixed_module(vm: &mut Vm) {
    if let Some(owner) = vm.host_context().scope_state_mut::<LuaHeap>() {
        owner.abandon_module_cache();
    }
}

pub(crate) fn fixed_module_finished(vm: &mut Vm) -> bool {
    vm.host_context()
        .scope_state::<LuaHeap>()
        .is_some_and(LuaHeap::module_cache_finished)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_metatable_close_probe_refuses_rebinding_on_the_published_slot() {
        use vm::resource::{CloseProgress, HostResource, ResourceCloseReason};

        // Unit coverage for probe attachment in every harness sharing the owner.
        // The compiler harness separately proves admission from a real root Halt.
        let (mut vm, origin) = CloseRootOrigin::bind(Arc::new(
            vm::Program::with_imports_and_debug(vec![], vec![], vec![], None),
        ))
        .unwrap();
        let binding = Value::Float(0.0);
        {
            let mut host = vm.host_context();
            alloc_userdata_local(&mut host, &binding).unwrap();
            let carrier = heap::publish_guest(&mut host).unwrap();
            let heap = checked_heap(&host).unwrap();
            let userdata = checked_userdata_local(&host, heap, &binding).unwrap();
            let metatable = checked_table(heap, &carrier, "missing published table").unwrap();
            heap::with_heap(&mut host, |heap| {
                heap.install_userdata_gc(
                    userdata,
                    metatable,
                    Arc::new(CallableValue {
                        prototype_id: 0,
                        kind: CallableKind::FunctionItem,
                        env: None,
                    }),
                )
            })
            .unwrap();
        }
        let graph = origin.observe(&mut vm, 0.0_f64.to_bits()).unwrap();
        let original = origin
            .arm_original_metatable_close(&mut vm, &graph)
            .unwrap();
        assert!(matches!(
            origin.arm_original_metatable_close(&mut vm, &graph),
            Err(VmError::HostError(message)) if message.contains("probe already attached")
        ));
        assert!(original.probe.lock().unwrap().is_empty());
        let mut host = vm.host_context();
        assert_eq!(
            host.execution_scope().resources().arena_id(),
            original.arena
        );
        let mut token = host
            .borrow_resource_mut_with_key::<heap::LuaTableResource>(
                original.handle,
                &heap::LuaTableResource::key(),
            )
            .unwrap();
        assert_eq!(
            token
                .get()
                .begin_close(ResourceCloseReason::Requested)
                .unwrap(),
            CloseProgress::Ready
        );
        assert_eq!(
            *original.probe.lock().unwrap(),
            [heap::TableCloseEvent::Begin {
                table: original.table,
                reason: ResourceCloseReason::Requested,
            }]
        );
    }

    #[test]
    fn userdata_registry_does_not_adopt_foreign_identity() {
        let new_vm = || {
            Vm::new(vm::Program::with_imports_and_debug(
                vec![],
                vec![],
                vec![],
                None,
            ))
        };
        let (mut a, mut b) = (new_vm(), new_vm());
        install(&mut a, Collection::Enabled).unwrap();
        install(&mut b, Collection::Enabled).unwrap();
        let id = Value::Float(1.0);
        alloc_userdata_local(&mut a.host_context(), &id).unwrap();
        let foreign = userdata_locals(&a.host_context()).unwrap().0[&1];
        let mut host = b.host_context();
        let table = heap::publish_guest(&mut host).unwrap();
        host.scope_state_mut::<UserdataLocals>()
            .unwrap()
            .0
            .insert(1, foreign);
        let wrong_domain = HeapError::WrongDomain.to_string();
        for error in [
            store_number_userdata(&mut b, &table, 1.0, &id).unwrap_err(),
            userdata_rawequal_number(&b.host_context(), &table, 1.0, &id).unwrap_err(),
        ] {
            assert!(matches!(error, VmError::HostError(message) if message == wrong_domain));
        }
        assert_eq!(
            checked_heap(&b.host_context()).unwrap().stats().live_edges,
            0
        );
    }
}
