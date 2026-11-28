//! Exact test host catalog, exact test host bodies and the test-owned heap
//! path for the weak-table runtime witness.
//!
//! Every body is bound through `register_exact_owned` with the full planned
//! schema; there is no name/arity fallback. The heap itself is the pinned
//! private Lua heap compiled into this target.

use std::sync::Arc;

use vm::{
    CallOutcome, CallReturn, HostApiBuilder, HostApiCatalog, HostFunctionRegistry,
    HostFunctionSchema, HostImportSchema, HostOwnedFunction, HostParamSchema, HostTypeSchema,
    OwnedHostCall, Value, VmError,
};

use super::heap;
use super::plan::{BuiltinOp, CompilerOp, Profile};

pub const NEW_TABLE: &str = "lua_internal::new_table";
pub const SET_EDGE: &str = "lua_internal::set_edge";
pub const SET_METATABLE: &str = "lua_internal::set_metatable";
pub const COLLECT: &str = "lua_internal::collect";
pub const RAW_LEN: &str = "lua_internal::raw_len";
pub const RAW_LEN_ALT: &str = "lua_internal::raw_len_alt";
pub const RETURN_SCALAR: &str = "lua_internal::return_scalar";

/// Test-only collection decision. It is the single explicit host behavior the
/// two runtime cases differ in; the source, plan and IR are identical.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CollectionDecision {
    pub enabled: bool,
}

/// Bounded observation of what the host bodies actually did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CollectionWitness {
    pub collect_calls: u32,
    pub collections: u32,
    pub live_nodes_after: u32,
    pub set_metatable_calls: u32,
    pub raw_len_calls: u32,
    pub allocations: u32,
    pub entry_allocations: u32,
    pub edge_writes: u32,
    pub returns: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogVariant {
    Exact,
    MissingRawLen,
    RawLenWrongArity,
    RawLenWrongReturn,
    DuplicateRawLen,
}

pub fn exact_catalog(profile: &Profile) -> Arc<HostApiCatalog> {
    Arc::new(
        build_catalog(profile, CatalogVariant::Exact).expect("the exact spike catalog is valid"),
    )
}

pub fn build_catalog(profile: &Profile, variant: CatalogVariant) -> Result<HostApiCatalog, String> {
    let mut builder = HostApiBuilder::new();
    builder.resource(vm::ResourceTypeSchema::new(
        heap::LuaTableResource::key(),
        "Lua table",
    ));
    let mut names = Vec::new();
    for spec in profile
        .builtins
        .iter()
        .map(|rule| &rule.target)
        .chain(profile.compiler_ops.iter().map(|(_, target)| target))
    {
        if names.contains(&spec.name) {
            continue;
        }
        names.push(spec.name);
        if variant == CatalogVariant::MissingRawLen && spec.name == RAW_LEN {
            continue;
        }
        if spec.name == RAW_LEN {
            match variant {
                CatalogVariant::RawLenWrongArity => {
                    builder.function(HostFunctionSchema::with_return(
                        RAW_LEN,
                        vec![
                            HostParamSchema::value("value", HostTypeSchema::Unknown),
                            HostParamSchema::value("decoy", HostTypeSchema::Unknown),
                        ],
                        HostTypeSchema::Float,
                    ));
                    continue;
                }
                CatalogVariant::RawLenWrongReturn => {
                    builder.function(HostFunctionSchema::with_return(
                        RAW_LEN,
                        vec![HostParamSchema::value("value", HostTypeSchema::Unknown)],
                        HostTypeSchema::Bool,
                    ));
                    continue;
                }
                CatalogVariant::DuplicateRawLen => {
                    // Two legal overloads under one name: catalog lookup is
                    // ambiguous, so the planner must refuse rather than pick
                    // the first candidate by name and arity.
                    builder.function(HostFunctionSchema::with_return(
                        RAW_LEN,
                        vec![HostParamSchema::value("value", HostTypeSchema::Unknown)],
                        HostTypeSchema::Float,
                    ));
                    builder.function(HostFunctionSchema::with_return(
                        RAW_LEN,
                        vec![HostParamSchema::value("value", HostTypeSchema::String)],
                        HostTypeSchema::Float,
                    ));
                    continue;
                }
                _ => {}
            }
        }
        builder.function(function_schema(spec));
    }
    builder.build().map_err(|error| error.to_string())
}

fn function_schema(spec: &super::plan::HostTargetSpec) -> HostFunctionSchema {
    HostFunctionSchema::with_return(
        spec.name,
        spec.params
            .iter()
            .map(|(name, ty)| HostParamSchema::value(*name, ty.clone()))
            .collect(),
        spec.return_type.clone(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    NewTable,
    SetEdge,
    SetMetatable,
    Collect,
    RawLen,
    RawLenAlt,
    ReturnScalar,
}

pub fn register_exact(
    registry: &mut HostFunctionRegistry,
    catalog: &HostApiCatalog,
) -> Result<(), VmError> {
    for (name, op) in [
        (NEW_TABLE, Op::NewTable),
        (SET_EDGE, Op::SetEdge),
        (SET_METATABLE, Op::SetMetatable),
        (COLLECT, Op::Collect),
        (RAW_LEN, Op::RawLen),
        (RAW_LEN_ALT, Op::RawLenAlt),
        (RETURN_SCALAR, Op::ReturnScalar),
    ] {
        let Some(function) = catalog.function(name) else {
            continue;
        };
        let schema = HostImportSchema::from_function(catalog, function);
        registry.register_exact_owned(
            name,
            u8::try_from(function.params.len()).unwrap_or(u8::MAX),
            schema,
            move |_| Box::new(op),
        )?;
    }
    Ok(())
}

pub fn install_heap(vm: &mut vm::Vm) -> Result<(), VmError> {
    heap::install(
        &mut vm.host_context(),
        heap::HeapLimits {
            nodes: 32,
            roots: super::plan::S1A_ROOT_SLOTS,
            edges: 64,
            max_generation: 8,
        },
    )
    .map_err(|error| VmError::HostError(error.to_string()))
}

impl HostOwnedFunction for Op {
    fn call(&mut self, call: &mut OwnedHostCall<'_>) -> Result<CallOutcome, VmError> {
        let value = match self {
            Self::NewTable => {
                // Core advances IP past Call and its operands before dispatch.
                let at_entry = call.vm_ref().ip() == 1 + vm::OpCode::Call.operand_len();
                let host = &mut call.vm().host_context();
                let value = heap::publish_guest(host).map_err(heap_error)?;
                note_witness(host, |witness| {
                    witness.allocations += 1;
                    witness.entry_allocations += u32::from(at_entry);
                });
                value
            }
            Self::SetEdge => {
                let value = set_edge(call)?;
                note_witness(&mut call.vm().host_context(), |witness| {
                    witness.edge_writes += 1
                });
                value
            }
            Self::SetMetatable => set_metatable(call)?,
            Self::Collect => collect(call)?,
            Self::RawLen => raw_len(call, 0.0)?,
            Self::RawLenAlt => raw_len(call, 100.0)?,
            Self::ReturnScalar => match call.args() {
                [value @ (Value::Float(_) | Value::String(_) | Value::Bool(_) | Value::Null)] => {
                    let value = value.clone();
                    note_witness(&mut call.vm().host_context(), |witness| {
                        witness.returns += 1
                    });
                    value
                }
                _ => {
                    return Err(host_fault("return_scalar needs one scalar Lua value"));
                }
            },
        };
        Ok(CallOutcome::Return(CallReturn::one(value)))
    }
}

fn host_fault(message: &str) -> VmError {
    VmError::HostError(message.to_string())
}

fn heap_error(error: heap::HeapError) -> VmError {
    VmError::HostError(error.to_string())
}

fn classify(host: &mut vm::HostContext<'_>, value: &Value) -> Result<heap::GuestClass, VmError> {
    heap::with_heap(host, |heap| Ok(heap.guest_class(value))).map_err(heap_error)
}

fn witness_call(host: &mut vm::HostContext<'_>) -> u32 {
    host.scope_state::<CollectionWitness>()
        .map(|witness| witness.collect_calls)
        .unwrap_or(0)
}

fn note_witness(host: &mut vm::HostContext<'_>, update: impl FnOnce(&mut CollectionWitness)) {
    let _ = host
        .scope_state_or_insert_with(CollectionWitness::default)
        .map(update);
}

fn set_edge(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let (from, key, to) = match call.args() {
        [from, key, to] => (from.clone(), key.clone(), to.clone()),
        _ => return Err(host_fault("set_edge needs exactly three arguments")),
    };
    let from = match classify(&mut call.vm().host_context(), &from)? {
        heap::GuestClass::Table(table) => table,
        _ => return Err(host_fault("edge source is not a Lua table")),
    };
    match key {
        Value::String(name) => {
            let mut host = call.vm().host_context();
            match classify(&mut host, &to)? {
                heap::GuestClass::Table(target) => {
                    heap::with_heap(&mut host, |heap| heap.set_named_edge(from, &name, target))
                        .map_err(heap_error)?
                }
                heap::GuestClass::String | heap::GuestClass::Boolean | heap::GuestClass::Number => {
                    heap::with_heap(&mut host, |heap| {
                        heap.set_named_scalar(from, &name, to.clone())
                    })
                    .map_err(heap_error)?
                }
                _ if matches!(to, Value::Null) => heap::with_heap(&mut host, |heap| {
                    heap.set_named_scalar(from, &name, Value::Null)
                })
                .map_err(heap_error)?,
                _ => return Err(host_fault("edge target is not a Lua value")),
            }
        }
        Value::Float(number) => {
            let mut host = call.vm().host_context();
            match classify(&mut host, &to)? {
                heap::GuestClass::Table(target) => {
                    heap::with_heap(&mut host, |heap| heap.set_number_edge(from, number, target))
                        .map_err(heap_error)?
                }
                heap::GuestClass::String => heap::with_heap(&mut host, |heap| {
                    heap.set_number_scalar(from, number, to.clone())
                })
                .map_err(heap_error)?,
                _ if matches!(to, Value::Null) => {
                    heap::with_heap(&mut host, |heap| heap.clear_number_edge(from, number))
                        .map_err(heap_error)?
                }
                _ => return Err(host_fault("numeric edge target is not a Lua value")),
            }
        }
        _ => return Err(host_fault("edge key is not a string or number")),
    }
    let value = heap::with_heap(&mut call.vm().host_context(), |heap| {
        heap.issued_value(from)
    })
    .map_err(heap_error)?;
    Ok(value)
}

fn set_metatable(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let (owner, metatable) = match call.args() {
        [owner, metatable] => (owner.clone(), metatable.clone()),
        _ => return Err(host_fault("set_metatable needs exactly two arguments")),
    };
    let owner = match classify(&mut call.vm().host_context(), &owner)? {
        heap::GuestClass::Table(table) => table,
        _ => return Err(host_fault("metatable owner is not a Lua table")),
    };
    let metatable = match &metatable {
        Value::Null => None,
        other => match classify(&mut call.vm().host_context(), other)? {
            heap::GuestClass::Table(table) => Some(table),
            _ => return Err(host_fault("metatable target is not a Lua table")),
        },
    };
    note_witness(&mut call.vm().host_context(), |witness| {
        witness.set_metatable_calls = witness.set_metatable_calls.saturating_add(1);
    });
    heap::with_heap(&mut call.vm().host_context(), |heap| {
        heap.set_metatable(owner, metatable)?;
        heap.issued_value(owner)
    })
    .map_err(heap_error)
}

fn raw_len(call: &mut OwnedHostCall<'_>, offset: f64) -> Result<Value, VmError> {
    let value = match call.args() {
        [value] => value.clone(),
        _ => return Err(host_fault("rawlen needs exactly one argument")),
    };
    note_witness(&mut call.vm().host_context(), |witness| {
        witness.raw_len_calls = witness.raw_len_calls.saturating_add(1);
    });
    if let Value::String(text) = &value {
        return Ok(Value::Float(text.len() as f64 + offset));
    }
    if let Value::Bytes(bytes) = &value {
        return Ok(Value::Float(bytes.len() as f64 + offset));
    }
    let table = match classify(&mut call.vm().host_context(), &value)? {
        heap::GuestClass::Table(table) => table,
        _ => return Err(host_fault("rawlen operand is not a Lua table")),
    };
    let len = heap::with_heap(&mut call.vm().host_context(), |heap| {
        heap.raw_sequence_len(table)
    })
    .map_err(heap_error)?;
    Ok(Value::Float(len + offset))
}

fn collect(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let roots = match call.args() {
        [Value::Null] => Vec::new(),
        [Value::Array(values)] => values.to_vec(),
        _ => return Err(host_fault("collect roots are not one private array")),
    };
    let decision = call
        .vm()
        .host_context()
        .scope_state::<CollectionDecision>()
        .copied()
        .unwrap_or(CollectionDecision { enabled: true });
    let mut tables = Vec::with_capacity(roots.len());
    for root in &roots {
        match classify(&mut call.vm().host_context(), root)? {
            heap::GuestClass::Table(table) => tables.push(table),
            heap::GuestClass::Number | heap::GuestClass::Boolean | heap::GuestClass::String => {}
            heap::GuestClass::Unissued => {
                return Err(host_fault("collect root is not a live Lua table"));
            }
        }
    }
    let host = &mut call.vm().host_context();
    let calls = witness_call(host).saturating_add(1);
    note_witness(host, |witness| {
        witness.collect_calls = calls;
    });
    if !decision.enabled {
        return Ok(Value::Float(0.0));
    }
    let frame = if tables.is_empty() {
        None
    } else {
        let frame = heap::with_heap(host, |heap| {
            let width = u32::try_from(tables.len()).map_err(|_| heap::HeapError::RootCapacity)?;
            let frame = heap.enter_roots(width)?;
            for (index, table) in tables.iter().enumerate() {
                if let Err(error) = heap.write_root(frame, index as u32, *table) {
                    heap.leave_roots(frame)?;
                    return Err(error);
                }
            }
            Ok(frame)
        })
        .map_err(heap_error)?;
        Some(frame)
    };
    let report = heap::collect(host);
    if let Some(frame) = frame {
        heap::with_heap(host, |heap| heap.leave_roots(frame)).map_err(heap_error)?;
    }
    report.map_err(heap_error)?;
    let stats = heap::stats(host).map_err(heap_error)?;
    note_witness(host, |witness| {
        witness.collections = witness.collections.saturating_add(1);
        witness.live_nodes_after = stats.live_nodes;
    });
    Ok(Value::Float(0.0))
}

/// The exact builtin target name for a planner decision, used by tests that
/// need to mutate one sealed target without consulting source text.
pub fn builtin_target(op: BuiltinOp) -> &'static str {
    match op {
        BuiltinOp::SetMetatable => SET_METATABLE,
        BuiltinOp::CollectGarbageCollect => COLLECT,
        BuiltinOp::RawLen => RAW_LEN,
    }
}

pub fn compiler_target(op: CompilerOp) -> &'static str {
    match op {
        CompilerOp::NewTable => NEW_TABLE,
        CompilerOp::SetEdge => SET_EDGE,
        CompilerOp::ReturnScalar => RETURN_SCALAR,
    }
}
