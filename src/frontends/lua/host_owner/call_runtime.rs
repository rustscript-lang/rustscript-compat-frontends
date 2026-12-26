//! Private call transport. Packs and completions are nominal resources, not
//! guest values and not user arrays. A closure shell names one LuaHeap
//! closure; the callable Arc lives on that slot.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::{Arc, LazyLock};

use vm::resource::HostResource;
use vm::{
    CallOutcome, CallReturn, CallableKind, CallableTarget, HostFunctionSchema, HostOwnedFunction,
    HostParamPassing, HostParamSchema, HostTypeSchema, OwnedHostCall, ResourceHandle,
    ResourceTypeKey, TypeSchema, Value, Vm, VmError,
};

use super::super::heap::{self, ClosureRef};
use super::table_runtime;
use super::value_carrier::{self, Payload};

pub(crate) const PUBLISH: &str = "lua_call::publish";
pub(crate) const LOAD: &str = "lua_call::load";
pub(crate) const RESOLVE: &str = "lua_call::resolve";
pub(crate) const PUSH_RECEIVER: &str = "lua_call::push_receiver";
pub(crate) const PACK_NEW: &str = "lua_call::pack_new";
pub(crate) const PACK_PUSH: &str = "lua_call::pack_push";
pub(crate) const PACK_GET: &str = "lua_call::pack_get";
pub(crate) const PACK_CLOSE: &str = "lua_call::pack_close";
pub(crate) const OK_EMPTY: &str = "lua_call::ok_empty";
pub(crate) const OK_ONE: &str = "lua_call::ok_one";
pub(crate) const IS_OK: &str = "lua_call::is_ok";
pub(crate) const FIRST: &str = "lua_call::first";
pub(crate) const FAIL_ONE: &str = "lua_call::fail_one";
pub(crate) const ERROR_OBJECT: &str = "lua_call::error_object";
pub(crate) const RAISE: &str = "lua_call::raise";
pub(crate) const COMPLETION_CLOSE: &str = "lua_call::completion_close";
pub(crate) const ENV_NEW: &str = "lua_call::env_new";
pub(crate) const ENV_ADD: &str = "lua_call::env_add";
pub(crate) const ENV_DETACH: &str = "lua_call::env_detach";
pub(crate) const ENV_LINK: &str = "lua_call::env_link";
pub(crate) const ENV_GET: &str = "lua_call::env_get";
pub(crate) const ENV_SET: &str = "lua_call::env_set";
pub(crate) const ENV_CLOSE: &str = "lua_call::env_close";
pub(crate) const ENV_OF: &str = "lua_call::env_of";
pub(crate) const ENV_PIN: &str = "lua_call::env_pin";
pub(crate) const PACK_PIN: &str = "lua_call::pack_pin";
pub(crate) const PACK_COUNT: &str = "lua_call::pack_count";
pub(crate) const PACK_SLICE: &str = "lua_call::pack_slice";
pub(crate) const PACK_CONCAT: &str = "lua_call::pack_concat";
pub(crate) const APPEND_OK: &str = "lua_call::append_ok";
pub(crate) const OK_PACK: &str = "lua_call::ok_pack";
pub(crate) const OK_ROOT: &str = "lua_call::ok_root";
pub(crate) const GUEST_BIN: &str = "lua_call::guest_bin";
pub(crate) const GUEST_UN: &str = "lua_call::guest_un";
pub(crate) const GUEST_GET: &str = "lua_call::guest_get";
pub(crate) const GUEST_SET: &str = "lua_call::guest_set";
pub(crate) const RESOLVE_GUEST: &str = "lua_call::resolve_guest";
pub(crate) const TABLE_SPILL: &str = "lua_call::table_spill";
pub(crate) const TYPE_NAME: &str = "lua_call::type_name";
pub(crate) const SELECT: &str = "lua_call::select";
pub(crate) const BUILTIN_INSTALL: &str = "lua_call::builtin_install";
pub(crate) const BUILTIN_GET: &str = "lua_call::builtin_get";
pub(crate) const PROTECT_WRAP: &str = "lua_call::protect_wrap";
pub(crate) const XP_FINISH: &str = "lua_call::xp_finish";
pub(crate) const GUEST_SET_META: &str = "lua_call::guest_set_meta";
pub(crate) const GUEST_GET_META: &str = "lua_call::guest_get_meta";
pub(crate) const GUEST_COLLECT: &str = "lua_call::guest_collect";
pub(crate) const FINALIZER_NEXT: &str = "lua_call::finalizer_next";
pub(crate) const FINALIZER_PACK: &str = "lua_call::finalizer_pack";
pub(crate) const FINALIZER_DONE: &str = "lua_call::finalizer_done";
pub(crate) const STDLIB_CALL: &str = "lua_call::stdlib_call";
pub(crate) const META_FIELD: &str = "lua_call::meta_field";
pub(crate) const IS_NIL: &str = "lua_call::is_nil";
pub(crate) const AS_INT: &str = "lua_call::as_int";
pub(crate) const INT_VALUE: &str = "lua_call::int_value";
pub(crate) const COMPLETION_LEN: &str = "lua_call::completion_len";
pub(crate) const COMPLETION_AT: &str = "lua_call::completion_at";
pub(crate) const SET_STRING_LIB: &str = "lua_call::set_string_lib";
pub(crate) const SELECT_VALUE: &str = "lua_call::select_value";

const PACK_KEY: &str = "lua.pack";
const COMPLETION_KEY: &str = "lua.completion";
const ENV_KEY: &str = "lua.env";

pub(crate) struct PackCarrier {
    values: RefCell<Vec<Payload>>,
    holds: RefCell<Vec<Hold>>,
}

struct CompletionCarrier {
    kind: RefCell<CompletionKind>,
    holds: RefCell<Vec<Hold>>,
}

#[derive(Clone)]
enum CompletionKind {
    Ok(Vec<Payload>),
    Err(Payload),
}

#[derive(Clone, Copy)]
enum Hold {
    Table(heap::TableRef),
    Closure(ClosureRef),
    Userdata(heap::UserdataRef),
}

#[derive(Default)]
struct TransportLedger {
    packs: Vec<ResourceHandle>,
    completions: Vec<ResourceHandle>,
    envs: Vec<ResourceHandle>,
}

struct GuestFault {
    handle: ResourceHandle,
}

impl PackCarrier {
    fn key() -> ResourceTypeKey {
        ResourceTypeKey::new(PACK_KEY).expect("lua.pack is a valid resource key")
    }

    fn key_ref() -> &'static ResourceTypeKey {
        static KEY: LazyLock<ResourceTypeKey> = LazyLock::new(PackCarrier::key);
        &KEY
    }

    fn schema() -> HostTypeSchema {
        HostTypeSchema::Resource(Self::key())
    }
}

impl HostResource for PackCarrier {
    fn resource_type_key() -> Option<ResourceTypeKey> {
        Some(Self::key())
    }
}

impl CompletionCarrier {
    fn key() -> ResourceTypeKey {
        ResourceTypeKey::new(COMPLETION_KEY).expect("lua.completion is a valid resource key")
    }

    fn key_ref() -> &'static ResourceTypeKey {
        static KEY: LazyLock<ResourceTypeKey> = LazyLock::new(CompletionCarrier::key);
        &KEY
    }

    fn schema() -> HostTypeSchema {
        HostTypeSchema::Resource(Self::key())
    }
}

impl HostResource for CompletionCarrier {
    fn resource_type_key() -> Option<ResourceTypeKey> {
        Some(Self::key())
    }
}

struct EnvCarrier {
    table: heap::TableRef,
}

impl EnvCarrier {
    fn key() -> ResourceTypeKey {
        ResourceTypeKey::new(ENV_KEY).expect("lua.env is a valid resource key")
    }

    fn key_ref() -> &'static ResourceTypeKey {
        static KEY: LazyLock<ResourceTypeKey> = LazyLock::new(EnvCarrier::key);
        &KEY
    }

    fn schema() -> HostTypeSchema {
        HostTypeSchema::Resource(Self::key())
    }

    fn table(&self) -> heap::TableRef {
        self.table
    }
}

impl HostResource for EnvCarrier {
    fn resource_type_key() -> Option<ResourceTypeKey> {
        Some(Self::key())
    }
}

pub(super) fn prepare_key_refs() {
    PackCarrier::key_ref();
    CompletionCarrier::key_ref();
    EnvCarrier::key_ref();
}

pub(crate) fn pack_key() -> ResourceTypeKey {
    PackCarrier::key()
}

pub(crate) fn completion_key() -> ResourceTypeKey {
    CompletionCarrier::key()
}

pub(crate) fn pack_type() -> TypeSchema {
    TypeSchema::Resource(PackCarrier::key())
}

pub(crate) fn completion_type() -> TypeSchema {
    TypeSchema::Resource(CompletionCarrier::key())
}

pub(crate) fn env_key() -> ResourceTypeKey {
    EnvCarrier::key()
}

pub(crate) fn env_type() -> TypeSchema {
    TypeSchema::Resource(EnvCarrier::key())
}

// The handle ABI cannot name this aggregate: a Callable whose params are
// resources is neither a passable host parameter nor a representable return.
// Core closures still use these param and result types directly. Runtime
// validation compares a prototype schema with this nominal type.
pub(crate) fn callable_type() -> TypeSchema {
    TypeSchema::Callable {
        params: vec![env_type(), pack_type()],
        result: Box::new(completion_type()),
    }
}

pub(crate) fn specs() -> Vec<HostFunctionSchema> {
    let value = value_carrier::resource_schema();
    let pack = PackCarrier::schema();
    let completion = CompletionCarrier::schema();
    let env = EnvCarrier::schema();
    let borrowed = |name: &'static str, ty: HostTypeSchema| {
        HostParamSchema::with_passing(name, ty, HostParamPassing::Borrow)
    };
    vec![
        HostFunctionSchema::with_return(
            PUBLISH,
            vec![
                HostParamSchema::value("callee", HostTypeSchema::Unknown),
                borrowed("env", env.clone()),
            ],
            value.clone(),
        ),
        HostFunctionSchema::with_return(
            LOAD,
            vec![borrowed("value", value.clone())],
            HostTypeSchema::Unknown,
        ),
        HostFunctionSchema::with_return(
            RESOLVE,
            vec![borrowed("value", value.clone())],
            value.clone(),
        ),
        HostFunctionSchema::with_return(
            PUSH_RECEIVER,
            vec![
                borrowed("pack", pack.clone()),
                borrowed("value", value.clone()),
            ],
            HostTypeSchema::Null,
        ),
        HostFunctionSchema::with_return(PACK_NEW, Vec::new(), pack.clone()),
        HostFunctionSchema::with_return(
            PACK_PUSH,
            vec![
                borrowed("pack", pack.clone()),
                borrowed("value", value.clone()),
            ],
            HostTypeSchema::Null,
        ),
        HostFunctionSchema::with_return(
            PACK_GET,
            vec![
                borrowed("pack", pack.clone()),
                HostParamSchema::value("index", HostTypeSchema::Int),
            ],
            value.clone(),
        ),
        HostFunctionSchema::with_return(
            PACK_CLOSE,
            vec![HostParamSchema::with_passing(
                "pack",
                pack.clone(),
                HostParamPassing::TakeOwned,
            )],
            HostTypeSchema::Null,
        ),
        HostFunctionSchema::with_return(OK_EMPTY, Vec::new(), completion.clone()),
        HostFunctionSchema::with_return(
            SELECT_VALUE,
            vec![
                HostParamSchema::value("condition", HostTypeSchema::Bool),
                borrowed("when_true", value.clone()),
                borrowed("when_false", value.clone()),
            ],
            value.clone(),
        ),
        HostFunctionSchema::with_return(
            OK_ONE,
            vec![borrowed("value", value.clone())],
            completion.clone(),
        ),
        HostFunctionSchema::with_return(
            IS_OK,
            vec![borrowed("completion", completion.clone())],
            HostTypeSchema::Bool,
        ),
        HostFunctionSchema::with_return(
            FIRST,
            vec![borrowed("completion", completion.clone())],
            value.clone(),
        ),
        HostFunctionSchema::with_return(
            FAIL_ONE,
            vec![borrowed("error", value.clone())],
            completion.clone(),
        ),
        HostFunctionSchema::with_return(
            ERROR_OBJECT,
            vec![borrowed("completion", completion.clone())],
            value.clone(),
        ),
        HostFunctionSchema::with_return(
            RAISE,
            vec![HostParamSchema::with_passing(
                "completion",
                completion.clone(),
                HostParamPassing::TakeOwned,
            )],
            HostTypeSchema::Null,
        ),
        HostFunctionSchema::with_return(
            COMPLETION_CLOSE,
            vec![HostParamSchema::with_passing(
                "completion",
                completion.clone(),
                HostParamPassing::TakeOwned,
            )],
            HostTypeSchema::Null,
        ),
        HostFunctionSchema::with_return(ENV_NEW, Vec::new(), env.clone()),
        HostFunctionSchema::with_return(
            ENV_ADD,
            vec![
                borrowed("env", env.clone()),
                HostParamSchema::value("index", HostTypeSchema::Int),
            ],
            HostTypeSchema::Null,
        ),
        HostFunctionSchema::with_return(
            ENV_DETACH,
            vec![
                borrowed("env", env.clone()),
                HostParamSchema::value("index", HostTypeSchema::Int),
            ],
            HostTypeSchema::Null,
        ),
        HostFunctionSchema::with_return(
            ENV_LINK,
            vec![
                borrowed("child", env.clone()),
                borrowed("parent", env.clone()),
                HostParamSchema::value("parent_index", HostTypeSchema::Int),
                HostParamSchema::value("child_index", HostTypeSchema::Int),
            ],
            HostTypeSchema::Null,
        ),
        HostFunctionSchema::with_return(
            ENV_GET,
            vec![
                borrowed("env", env.clone()),
                HostParamSchema::value("index", HostTypeSchema::Int),
            ],
            value.clone(),
        ),
        HostFunctionSchema::with_return(
            ENV_SET,
            vec![
                borrowed("env", env.clone()),
                HostParamSchema::value("index", HostTypeSchema::Int),
                borrowed("value", value.clone()),
            ],
            HostTypeSchema::Null,
        ),
        HostFunctionSchema::with_return(
            ENV_CLOSE,
            vec![HostParamSchema::with_passing(
                "env",
                env.clone(),
                HostParamPassing::TakeOwned,
            )],
            HostTypeSchema::Null,
        ),
        HostFunctionSchema::with_return(
            ENV_OF,
            vec![borrowed("value", value.clone())],
            env.clone(),
        ),
        HostFunctionSchema::with_return(ENV_PIN, vec![borrowed("env", env)], HostTypeSchema::Null),
        HostFunctionSchema::with_return(
            PACK_PIN,
            vec![borrowed("pack", pack.clone())],
            HostTypeSchema::Null,
        ),
        HostFunctionSchema::with_return(
            PACK_COUNT,
            vec![borrowed("pack", pack.clone())],
            HostTypeSchema::Int,
        ),
        HostFunctionSchema::with_return(
            PACK_SLICE,
            vec![
                borrowed("pack", pack.clone()),
                HostParamSchema::value("start", HostTypeSchema::Int),
            ],
            pack.clone(),
        ),
        HostFunctionSchema::with_return(
            PACK_CONCAT,
            vec![
                borrowed("dest", pack.clone()),
                borrowed("src", pack.clone()),
            ],
            HostTypeSchema::Null,
        ),
        HostFunctionSchema::with_return(
            APPEND_OK,
            vec![
                borrowed("dest", pack.clone()),
                borrowed("completion", completion.clone()),
            ],
            HostTypeSchema::Null,
        ),
        HostFunctionSchema::with_return(
            OK_PACK,
            vec![borrowed("pack", pack.clone())],
            completion.clone(),
        ),
        HostFunctionSchema::with_return(
            OK_ROOT,
            vec![borrowed("pack", pack.clone())],
            completion.clone(),
        ),
        HostFunctionSchema::with_return(
            GUEST_BIN,
            vec![
                HostParamSchema::value("op", HostTypeSchema::Int),
                borrowed("left", value.clone()),
                borrowed("right", value.clone()),
            ],
            completion.clone(),
        ),
        HostFunctionSchema::with_return(
            GUEST_UN,
            vec![
                HostParamSchema::value("op", HostTypeSchema::Int),
                borrowed("value", value.clone()),
            ],
            completion.clone(),
        ),
        HostFunctionSchema::with_return(
            GUEST_GET,
            vec![
                borrowed("receiver", value.clone()),
                borrowed("key", value.clone()),
            ],
            completion.clone(),
        ),
        HostFunctionSchema::with_return(
            GUEST_SET,
            vec![
                borrowed("receiver", value.clone()),
                borrowed("key", value.clone()),
                borrowed("value", value.clone()),
            ],
            completion.clone(),
        ),
        HostFunctionSchema::with_return(
            RESOLVE_GUEST,
            vec![
                borrowed("value", value.clone()),
                borrowed("label", value.clone()),
            ],
            completion.clone(),
        ),
        HostFunctionSchema::with_return(
            TABLE_SPILL,
            vec![
                borrowed("table", value.clone()),
                borrowed("pack", pack.clone()),
                HostParamSchema::value("start", HostTypeSchema::Int),
            ],
            completion.clone(),
        ),
        HostFunctionSchema::with_return(
            TYPE_NAME,
            vec![borrowed("value", value.clone())],
            value.clone(),
        ),
        HostFunctionSchema::with_return(
            SELECT,
            vec![borrowed("pack", pack.clone())],
            completion.clone(),
        ),
        HostFunctionSchema::with_return(
            BUILTIN_INSTALL,
            vec![
                HostParamSchema::value("id", HostTypeSchema::Int),
                borrowed("value", value.clone()),
            ],
            HostTypeSchema::Null,
        ),
        HostFunctionSchema::with_return(
            BUILTIN_GET,
            vec![HostParamSchema::value("id", HostTypeSchema::Int)],
            value.clone(),
        ),
        HostFunctionSchema::with_return(
            PROTECT_WRAP,
            vec![borrowed("completion", completion.clone())],
            completion.clone(),
        ),
        HostFunctionSchema::with_return(
            XP_FINISH,
            vec![borrowed("completion", completion.clone())],
            completion.clone(),
        ),
        HostFunctionSchema::with_return(
            GUEST_SET_META,
            vec![borrowed("pack", pack.clone())],
            completion.clone(),
        ),
        HostFunctionSchema::with_return(
            GUEST_GET_META,
            vec![borrowed("pack", pack.clone())],
            completion.clone(),
        ),
        HostFunctionSchema::with_return(
            GUEST_COLLECT,
            vec![borrowed("pack", pack.clone())],
            completion.clone(),
        ),
        HostFunctionSchema::with_return(FINALIZER_NEXT, Vec::new(), value.clone()),
        HostFunctionSchema::with_return(FINALIZER_PACK, Vec::new(), pack.clone()),
        HostFunctionSchema::with_return(
            FINALIZER_DONE,
            vec![HostParamSchema::with_passing(
                "completion",
                completion.clone(),
                HostParamPassing::TakeOwned,
            )],
            HostTypeSchema::Null,
        ),
        HostFunctionSchema::with_return(
            STDLIB_CALL,
            vec![
                HostParamSchema::value("op", HostTypeSchema::Int),
                borrowed("pack", pack),
            ],
            completion.clone(),
        ),
        HostFunctionSchema::with_return(
            META_FIELD,
            vec![
                borrowed("value", value_carrier::resource_schema()),
                HostParamSchema::value("field", HostTypeSchema::Bytes),
            ],
            value_carrier::resource_schema(),
        ),
        HostFunctionSchema::with_return(
            IS_NIL,
            vec![borrowed("value", value_carrier::resource_schema())],
            HostTypeSchema::Bool,
        ),
        HostFunctionSchema::with_return(
            AS_INT,
            vec![borrowed("value", value_carrier::resource_schema())],
            HostTypeSchema::Int,
        ),
        HostFunctionSchema::with_return(
            INT_VALUE,
            vec![HostParamSchema::value("value", HostTypeSchema::Int)],
            value_carrier::resource_schema(),
        ),
        HostFunctionSchema::with_return(
            COMPLETION_LEN,
            vec![borrowed("completion", completion.clone())],
            HostTypeSchema::Int,
        ),
        HostFunctionSchema::with_return(
            COMPLETION_AT,
            vec![
                borrowed("completion", completion.clone()),
                HostParamSchema::value("index", HostTypeSchema::Int),
            ],
            value_carrier::resource_schema(),
        ),
        HostFunctionSchema::with_return(
            SET_STRING_LIB,
            vec![borrowed("value", value_carrier::resource_schema())],
            HostTypeSchema::Null,
        ),
    ]
}

pub(crate) fn owned_adapter(name: &str) -> Box<dyn HostOwnedFunction> {
    Box::new(Adapter {
        name: name.to_string(),
    })
}

struct Adapter {
    name: String,
}

impl HostOwnedFunction for Adapter {
    fn call(&mut self, call: &mut OwnedHostCall<'_>) -> Result<CallOutcome, VmError> {
        let value = dispatch(self.name.as_str(), call)?;
        Ok(CallOutcome::Return(CallReturn::one(value)))
    }
}

fn dispatch(name: &str, call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    match name {
        PUBLISH => Ok(Value::Int(publish(call)?)),
        LOAD => load(call),
        RESOLVE => Ok(Value::Int(resolve(call)?)),
        PUSH_RECEIVER => {
            push_receiver(call)?;
            Ok(Value::Null)
        }
        PACK_NEW => Ok(Value::Int(pack_new(call)?)),
        PACK_PUSH => {
            pack_push(call)?;
            Ok(Value::Null)
        }
        PACK_GET => Ok(Value::Int(pack_get(call)?)),
        PACK_CLOSE => {
            pack_close(call)?;
            Ok(Value::Null)
        }
        OK_EMPTY => Ok(Value::Int(ok_values(call, Vec::new())?)),
        OK_ONE => {
            let (payload, hold) = owned_payload(call, 0)?;
            let holds: Vec<Hold> = hold.into_iter().collect();
            match issue_owned_completion(call, CompletionKind::Ok(vec![payload]), holds.clone()) {
                Ok(raw) => Ok(Value::Int(raw)),
                Err(error) => {
                    release_new(call.vm(), &holds);
                    Err(error)
                }
            }
        }
        IS_OK => Ok(Value::Bool(is_ok(call)?)),
        FIRST => Ok(Value::Int(first(call)?)),
        FAIL_ONE => Ok(Value::Int(fail_one(call)?)),
        ERROR_OBJECT => Ok(Value::Int(error_object(call)?)),
        RAISE => raise(call),
        COMPLETION_CLOSE => {
            completion_close(call)?;
            Ok(Value::Null)
        }
        ENV_NEW => Ok(Value::Int(env_new(call)?)),
        ENV_ADD => {
            env_add(call)?;
            Ok(Value::Null)
        }
        ENV_DETACH => {
            env_detach(call)?;
            Ok(Value::Null)
        }
        ENV_LINK => {
            env_link(call)?;
            Ok(Value::Null)
        }
        ENV_GET => Ok(Value::Int(env_get(call)?)),
        ENV_SET => {
            env_set(call)?;
            Ok(Value::Null)
        }
        ENV_CLOSE => {
            env_close(call)?;
            Ok(Value::Null)
        }
        ENV_OF => Ok(Value::Int(env_of(call)?)),
        ENV_PIN | PACK_PIN => Ok(Value::Null),
        PACK_COUNT => Ok(Value::Int(pack_count(call)?)),
        PACK_SLICE => Ok(Value::Int(pack_slice(call)?)),
        PACK_CONCAT => {
            pack_concat(call)?;
            Ok(Value::Null)
        }
        APPEND_OK => {
            append_ok(call)?;
            Ok(Value::Null)
        }
        OK_PACK => Ok(Value::Int(ok_from_pack(call, true)?)),
        OK_ROOT => Ok(Value::Int(ok_from_pack(call, false)?)),
        GUEST_BIN => Ok(Value::Int(guest_bin(call)?)),
        GUEST_UN => Ok(Value::Int(guest_un(call)?)),
        GUEST_GET => Ok(Value::Int(guest_get(call)?)),
        GUEST_SET => Ok(Value::Int(guest_set(call)?)),
        RESOLVE_GUEST => Ok(Value::Int(resolve_guest(call)?)),
        TABLE_SPILL => Ok(Value::Int(table_spill(call)?)),
        TYPE_NAME => Ok(Value::Int(type_name(call)?)),
        SELECT => Ok(Value::Int(select_values(call)?)),
        BUILTIN_INSTALL => {
            builtin_install(call)?;
            Ok(Value::Null)
        }
        BUILTIN_GET => Ok(Value::Int(builtin_get(call)?)),
        PROTECT_WRAP => Ok(Value::Int(protect_wrap(call)?)),
        XP_FINISH => Ok(Value::Int(xp_finish(call)?)),
        GUEST_SET_META => Ok(Value::Int(guest_set_meta(call)?)),
        GUEST_GET_META => Ok(Value::Int(guest_get_meta(call)?)),
        GUEST_COLLECT => Ok(Value::Int(guest_collect(call)?)),
        FINALIZER_NEXT => Ok(Value::Int(finalizer_next(call)?)),
        FINALIZER_PACK => Ok(Value::Int(finalizer_pack(call)?)),
        FINALIZER_DONE => {
            finalizer_done(call)?;
            Ok(Value::Null)
        }
        STDLIB_CALL => Ok(Value::Int(stdlib_call(call)?)),
        META_FIELD => Ok(Value::Int(meta_field(call)?)),
        SELECT_VALUE => Ok(Value::Int(select_value(call)?)),
        IS_NIL => Ok(Value::Bool(is_nil_value(call)?)),
        AS_INT => Ok(Value::Int(as_int_value(call)?)),
        INT_VALUE => Ok(Value::Int(int_to_value(call)?)),
        COMPLETION_LEN => Ok(Value::Int(completion_len(call)?)),
        COMPLETION_AT => Ok(Value::Int(completion_at(call)?)),
        SET_STRING_LIB => {
            set_string_lib(call)?;
            Ok(Value::Null)
        }
        _ => Err(super::fault(format!("unknown call host {name}"))),
    }
}

fn require_bridge(program: &vm::Program, callable: &vm::CallableValue) -> Result<(), VmError> {
    if callable.kind != CallableKind::FunctionItem {
        return Err(super::fault("lua call bridge kind is not a function item"));
    }
    let Some(prototype) = program
        .callable_prototypes
        .get(callable.prototype_id as usize)
    else {
        return Err(super::fault("lua call bridge prototype is absent"));
    };
    if prototype.kind != CallableKind::FunctionItem {
        return Err(super::fault(
            "lua call bridge prototype kind is not a function item",
        ));
    }
    let CallableTarget::ScriptFunction(function) = prototype.target else {
        return Err(super::fault(
            "lua call bridge target is not a script function",
        ));
    };
    if program.script_functions.get(function as usize).is_none() {
        return Err(super::fault("lua call bridge script function is absent"));
    }
    if prototype.arity != 2 || prototype.parameter_slots.len() != 2 {
        return Err(super::fault(
            "lua call bridge signature is not env plus pack",
        ));
    }
    if !prototype.capture_source_slots.is_empty()
        || !prototype.capture_slots.is_empty()
        || !prototype.capture_modes.is_empty()
    {
        return Err(super::fault("lua call bridge has an escaping core capture"));
    }
    if prototype.schema.as_ref() != Some(&callable_type()) {
        return Err(super::fault(format!(
            "lua call bridge schema does not match the nominal callable: {:?}",
            prototype.schema
        )));
    }
    Ok(())
}

fn publish(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let callable = match call.arg(0) {
        Some(Value::Callable(callable)) if callable.kind == CallableKind::FunctionItem => {
            Arc::clone(callable)
        }
        _ => return Err(super::fault("lua call publish requires a function item")),
    };
    require_bridge(call.vm().program(), &callable)?;
    let env = env_table(call, 1)?;
    let mut host = call.vm().host_context();
    let _ = super::runtime_collection(&mut host)?;
    let closure = table_runtime::alloc_with_gc_retry(&mut host, |host| {
        let callable = Arc::clone(&callable);
        heap::with_heap(host, |heap| {
            let closure = heap.alloc_closure_production()?;
            if let Err(error) = heap.bind_closure_callable(closure, callable) {
                let _ = heap.rollback_closure(closure);
                return Err(error);
            }
            if let Err(error) = heap.link_closure_env(closure, env) {
                let _ = heap.rollback_closure(closure);
                return Err(error);
            }
            Ok(closure)
        })
        .map_err(|error| super::fault(error.to_string()))
    })?;
    if let Err(error) = table_runtime::retain_closure(call.vm(), closure) {
        let _ = heap::with_heap(&mut call.vm().host_context(), |heap| {
            heap.rollback_closure(closure)
        });
        return Err(error);
    }
    match value_carrier::issue_shell(call, Payload::Closure { closure }) {
        Ok(raw) => Ok(raw),
        Err(error) => {
            let _ = table_runtime::release_closure(call.vm(), closure);
            let _ = heap::with_heap(&mut call.vm().host_context(), |heap| {
                heap.rollback_closure(closure)
            });
            Err(error)
        }
    }
}

fn load(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let payload = value_carrier::borrow_payload(call, 0).map_err(super::fault)?;
    let Payload::Closure { closure } = payload else {
        return Err(super::fault("lua call load requires a function value"));
    };
    let mut host = call.vm().host_context();
    let _ = super::runtime_collection(&mut host)?;
    let callable = heap::with_heap(&mut host, |heap| heap.closure_callable(closure))
        .map_err(|error| super::fault(error.to_string()))?;
    drop(host);
    require_bridge(call.vm().program(), &callable)?;
    Ok(Value::Callable(callable))
}

fn pack_new(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    issue_pack(call, Vec::new())
}

fn call_function(
    vm: &mut Vm,
    payload: &Payload,
) -> Result<(ClosureRef, Option<heap::TableRef>), VmError> {
    match payload {
        Payload::Closure { closure } => Ok((*closure, None)),
        Payload::Table { table, .. } => {
            let mut host = vm.host_context();
            let found = heap::with_heap(&mut host, |heap| {
                let meta = heap.metatable(*table)?.ok_or(heap::HeapError::WrongKind)?;
                let key = heap::GuestKey::Bytes(b"__call".to_vec());
                match heap.read_guest(meta, &key)? {
                    heap::StoredField::Closure(closure) => Ok(closure),
                    _ => Err(heap::HeapError::WrongKind),
                }
            })
            .map_err(|_| guest_call())?;
            Ok((found, Some(*table)))
        }
        _ => Err(guest_call()),
    }
}

fn guest_call() -> VmError {
    VmError::HostError("lua guest: attempt to call a non-function".into())
}

fn resolve(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let (payload, held) = owned_payload(call, 0)?;
    let resolved = call_function(call.vm(), &payload);
    let (closure, _) = match resolved {
        Ok(found) => found,
        Err(error) => {
            release_optional(call.vm(), held);
            return Err(error);
        }
    };
    if let Err(error) = table_runtime::retain_closure(call.vm(), closure) {
        release_optional(call.vm(), held);
        return Err(error);
    }
    match value_carrier::issue_shell(call, Payload::Closure { closure }) {
        Ok(raw) => {
            release_optional(call.vm(), held);
            Ok(raw)
        }
        Err(error) => {
            // The closure already existed. Release only the retains this call
            // added; do not destroy the callee.
            let _ = table_runtime::release_closure(call.vm(), closure);
            release_optional(call.vm(), held);
            Err(error)
        }
    }
}

fn push_receiver(call: &mut OwnedHostCall<'_>) -> Result<(), VmError> {
    let pack = handle_arg(call, 0)?;
    let target_ok = {
        let host = call.vm().host_context();
        host.borrow_resource_with_key::<PackCarrier>(pack, PackCarrier::key_ref())
            .is_ok()
    };
    if !target_ok {
        return Err(super::fault("lua push receiver target is not an open pack"));
    }
    let (payload, hold) = owned_payload(call, 1)?;
    let receiver = match callable_of(call.vm(), &payload) {
        Ok(Ok((_, receiver))) => receiver,
        Ok(Err(())) => {
            release_optional(call.vm(), hold);
            return Ok(());
        }
        Err(error) => {
            release_optional(call.vm(), hold);
            return Err(error);
        }
    };
    if receiver.is_none() {
        release_optional(call.vm(), hold);
        return Ok(());
    }
    let pushed = {
        let host = call.vm().host_context();
        match host.borrow_resource_with_key::<PackCarrier>(pack, PackCarrier::key_ref()) {
            Ok(borrowed) => {
                if let Some(hold) = hold {
                    borrowed.get().holds.borrow_mut().push(hold);
                }
                borrowed.get().values.borrow_mut().insert(0, payload);
                Ok(())
            }
            Err(error) => Err(error.to_string()),
        }
    };
    match pushed {
        Ok(()) => Ok(()),
        Err(error) => {
            release_optional(call.vm(), hold);
            Err(super::fault(error))
        }
    }
}

fn pack_push(call: &mut OwnedHostCall<'_>) -> Result<(), VmError> {
    let pack = handle_arg(call, 0)?;
    let target_ok = {
        let host = call.vm().host_context();
        host.borrow_resource_with_key::<PackCarrier>(pack, PackCarrier::key_ref())
            .is_ok()
    };
    if !target_ok {
        return Err(super::fault("lua pack push target is not an open pack"));
    }
    let (payload, hold) = owned_payload(call, 1)?;
    let pushed = {
        let host = call.vm().host_context();
        match host.borrow_resource_with_key::<PackCarrier>(pack, PackCarrier::key_ref()) {
            Ok(borrowed) => {
                if let Some(hold) = hold {
                    borrowed.get().holds.borrow_mut().push(hold);
                }
                borrowed.get().values.borrow_mut().push(payload);
                Ok(())
            }
            Err(error) => Err(error.to_string()),
        }
    };
    match pushed {
        Ok(()) => Ok(()),
        Err(error) => {
            release_optional(call.vm(), hold);
            Err(super::fault(error))
        }
    }
}

fn pack_get(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let pack = handle_arg(call, 0)?;
    let index = match call.arg(1) {
        Some(Value::Int(index)) if *index >= 0 => *index as usize,
        _ => return Err(super::fault("lua pack index is not a non-negative int")),
    };
    let payload = {
        let host = call.vm().host_context();
        let borrowed = host
            .borrow_resource_with_key::<PackCarrier>(pack, PackCarrier::key_ref())
            .map_err(|error| super::fault(error.to_string()))?;
        borrowed.get().values.borrow().get(index).cloned()
    };
    match payload {
        Some(payload) => issue_copy(call, payload),
        None => value_carrier::issue_shell(call, Payload::Nil),
    }
}

fn pack_close(call: &mut OwnedHostCall<'_>) -> Result<(), VmError> {
    let raw = raw_arg(call, 0)?;
    take_pack(call, raw)
}

fn ok_values(call: &mut OwnedHostCall<'_>, values: Vec<Payload>) -> Result<i64, VmError> {
    let mut holds = Vec::new();
    for payload in &values {
        if let Some(hold) = hold_of(payload) {
            if let Err(error) = retain_hold(call.vm(), hold) {
                release_new(call.vm(), &holds);
                return Err(error);
            }
            holds.push(hold);
        }
    }
    match issue_completion(call, CompletionKind::Ok(values), holds.clone()) {
        Ok(raw) => Ok(raw),
        Err(error) => {
            release_new(call.vm(), &holds);
            Err(error)
        }
    }
}

fn fail_one(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let (payload, hold) = owned_payload(call, 0)?;
    let holds: Vec<Hold> = hold.into_iter().collect();
    match issue_owned_completion(call, CompletionKind::Err(payload), holds.clone()) {
        Ok(raw) => Ok(raw),
        Err(error) => {
            release_new(call.vm(), &holds);
            Err(error)
        }
    }
}

fn is_ok(call: &mut OwnedHostCall<'_>) -> Result<bool, VmError> {
    Ok(matches!(completion_kind(call, 0)?, CompletionKind::Ok(_)))
}

fn first(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let payload = match completion_kind(call, 0)? {
        CompletionKind::Ok(values) => values.first().cloned(),
        CompletionKind::Err(_) => {
            return Err(super::fault(
                "lua completion first requires an ok completion",
            ));
        }
    };
    match payload {
        Some(payload) => issue_copy(call, payload),
        None => value_carrier::issue_shell(call, Payload::Nil),
    }
}

fn error_object(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let CompletionKind::Err(payload) = completion_kind(call, 0)? else {
        return Err(super::fault(
            "lua completion error object requires an error completion",
        ));
    };
    issue_copy(call, payload)
}

fn raise(call: &mut OwnedHostCall<'_>) -> Result<Value, VmError> {
    let raw = raw_arg(call, 0)?;
    let CompletionKind::Err(payload) = completion_kind(call, 0)? else {
        return Err(super::fault("lua call raise requires an error completion"));
    };
    let text = guest_display(&payload);
    let object = issue_copy(call, payload)?;
    let handle =
        ResourceHandle::from_raw(object as u64).map_err(|error| super::fault(error.to_string()))?;
    park_fault(call.vm(), handle)?;
    let _ = take_completion(call, raw);
    Err(VmError::HostError(format!("lua guest: {text}")))
}

fn completion_kind(call: &mut OwnedHostCall<'_>, index: usize) -> Result<CompletionKind, VmError> {
    let handle = handle_arg(call, index)?;
    let host = call.vm().host_context();
    let borrowed = host
        .borrow_resource_with_key::<CompletionCarrier>(handle, CompletionCarrier::key_ref())
        .map_err(|error| super::fault(error.to_string()))?;
    Ok(borrowed.get().kind.borrow().clone())
}

fn completion_close(call: &mut OwnedHostCall<'_>) -> Result<(), VmError> {
    let raw = raw_arg(call, 0)?;
    if raw == 0 {
        return Ok(());
    }
    take_completion(call, raw)
}

fn owned_payload(
    call: &mut OwnedHostCall<'_>,
    index: usize,
) -> Result<(Payload, Option<Hold>), VmError> {
    let payload = value_carrier::borrow_payload(call, index).map_err(super::fault)?;
    let hold = hold_of(&payload);
    if let Some(hold) = hold {
        retain_hold(call.vm(), hold)?;
    }
    Ok((payload, hold))
}

fn issue_copy(call: &mut OwnedHostCall<'_>, payload: Payload) -> Result<i64, VmError> {
    let hold = hold_of(&payload);
    if let Some(hold) = hold {
        retain_hold(call.vm(), hold)?;
    }
    match value_carrier::issue_shell(call, payload) {
        Ok(raw) => Ok(raw),
        Err(error) => {
            release_optional(call.vm(), hold);
            Err(error)
        }
    }
}

fn release_optional(vm: &mut Vm, hold: Option<Hold>) {
    if let Some(hold) = hold {
        let _ = release_hold(vm, hold);
    }
}

fn issue_owned_completion(
    call: &mut OwnedHostCall<'_>,
    kind: CompletionKind,
    holds: Vec<Hold>,
) -> Result<i64, VmError> {
    issue_completion(call, kind, holds)
}

fn hold_of(payload: &Payload) -> Option<Hold> {
    match payload {
        Payload::Table { table, .. } => Some(Hold::Table(*table)),
        Payload::Closure { closure } => Some(Hold::Closure(*closure)),
        Payload::Userdata { userdata, .. } => Some(Hold::Userdata(*userdata)),
        _ => None,
    }
}

fn retain_hold(vm: &mut Vm, hold: Hold) -> Result<(), VmError> {
    match hold {
        Hold::Table(table) => table_runtime::retain_direct(vm, table),
        Hold::Closure(closure) => table_runtime::retain_closure(vm, closure),
        Hold::Userdata(userdata) => table_runtime::retain_userdata(vm, userdata),
    }
}

fn release_hold(vm: &mut Vm, hold: Hold) -> Result<(), VmError> {
    match hold {
        Hold::Table(table) => table_runtime::release(vm, table),
        Hold::Closure(closure) => table_runtime::release_closure(vm, closure),
        Hold::Userdata(userdata) => table_runtime::release_userdata(vm, userdata),
    }
}

fn raw_arg(call: &OwnedHostCall<'_>, index: usize) -> Result<i64, VmError> {
    match call.arg(index) {
        Some(Value::Int(raw)) if *raw > 0 => Ok(*raw),
        _ => Err(super::fault(
            "lua call transport argument is not a positive handle",
        )),
    }
}

fn handle_arg(call: &OwnedHostCall<'_>, index: usize) -> Result<ResourceHandle, VmError> {
    let raw = raw_arg(call, index)?;
    ResourceHandle::from_raw(raw as u64).map_err(|error| super::fault(error.to_string()))
}

fn issue_pack(call: &mut OwnedHostCall<'_>, values: Vec<Payload>) -> Result<i64, VmError> {
    let created = call
        .vm()
        .host_context()
        .push_resource(PackCarrier {
            values: RefCell::new(values),
            holds: RefCell::new(Vec::new()),
        })
        .map_err(|error| super::fault(error.to_string()))?;
    note_pack(call, created.handle())?;
    Ok(created.handle().raw() as i64)
}

fn issue_completion(
    call: &mut OwnedHostCall<'_>,
    kind: CompletionKind,
    holds: Vec<Hold>,
) -> Result<i64, VmError> {
    let created = call
        .vm()
        .host_context()
        .push_resource(CompletionCarrier {
            kind: RefCell::new(kind),
            holds: RefCell::new(holds),
        })
        .map_err(|error| super::fault(error.to_string()))?;
    note_completion(call, created.handle())?;
    Ok(created.handle().raw() as i64)
}

fn note_pack(call: &mut OwnedHostCall<'_>, handle: ResourceHandle) -> Result<(), VmError> {
    let mut host = call.vm().host_context();
    let ledger = host
        .scope_state_or_insert_with(TransportLedger::default)
        .map_err(|error| super::fault(error.to_string()))?;
    ledger.packs.push(handle);
    Ok(())
}

fn note_completion(call: &mut OwnedHostCall<'_>, handle: ResourceHandle) -> Result<(), VmError> {
    let mut host = call.vm().host_context();
    let ledger = host
        .scope_state_or_insert_with(TransportLedger::default)
        .map_err(|error| super::fault(error.to_string()))?;
    ledger.completions.push(handle);
    Ok(())
}

fn take_pack(call: &mut OwnedHostCall<'_>, raw: i64) -> Result<(), VmError> {
    let handle =
        ResourceHandle::from_raw(raw as u64).map_err(|error| super::fault(error.to_string()))?;
    let taken = call
        .vm()
        .host_context()
        .take_owned::<PackCarrier>(handle)
        .map_err(|error| super::fault(error.to_string()))?;
    release_holds(call.vm(), &taken.holds.borrow())?;
    forget_pack(call.vm(), handle);
    Ok(())
}

fn take_completion(call: &mut OwnedHostCall<'_>, raw: i64) -> Result<(), VmError> {
    let handle =
        ResourceHandle::from_raw(raw as u64).map_err(|error| super::fault(error.to_string()))?;
    let taken = call
        .vm()
        .host_context()
        .take_owned::<CompletionCarrier>(handle)
        .map_err(|error| super::fault(error.to_string()))?;
    release_holds(call.vm(), &taken.holds.borrow())?;
    forget_completion(call.vm(), handle);
    Ok(())
}

fn release_holds(vm: &mut Vm, holds: &[Hold]) -> Result<(), VmError> {
    for hold in holds {
        release_hold(vm, *hold)?;
    }
    Ok(())
}

fn forget_pack(vm: &mut Vm, handle: ResourceHandle) {
    if let Some(ledger) = vm.host_context().scope_state_mut::<TransportLedger>() {
        ledger.packs.retain(|item| *item != handle);
    }
}

fn forget_completion(vm: &mut Vm, handle: ResourceHandle) {
    if let Some(ledger) = vm.host_context().scope_state_mut::<TransportLedger>() {
        ledger.completions.retain(|item| *item != handle);
    }
}

fn forget_env(vm: &mut Vm, handle: ResourceHandle) {
    if let Some(ledger) = vm.host_context().scope_state_mut::<TransportLedger>() {
        ledger.envs.retain(|item| *item != handle);
    }
}

fn env_new(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let mut host = call.vm().host_context();
    let _ = super::runtime_collection(&mut host)?;
    let table = table_runtime::alloc_with_gc_retry(&mut host, |host| {
        heap::with_heap(host, |heap| heap.alloc_table_production())
            .map_err(|error| super::fault(error.to_string()))
    })?;
    if let Err(error) = table_runtime::retain_direct(call.vm(), table) {
        let _ = heap::with_heap(&mut call.vm().host_context(), |heap| {
            heap.rollback_table_production(table)
        });
        return Err(error);
    }
    match issue_env(call, table) {
        Ok(raw) => Ok(raw),
        Err(error) => {
            let _ = table_runtime::release(call.vm(), table);
            let _ = heap::with_heap(&mut call.vm().host_context(), |heap| {
                heap.rollback_table_production(table)
            });
            Err(error)
        }
    }
}

fn env_add(call: &mut OwnedHostCall<'_>) -> Result<(), VmError> {
    let table = env_table(call, 0)?;
    let index = cell_index(call, 1)?;
    let mut host = call.vm().host_context();
    let _ = super::runtime_collection(&mut host)?;
    table_runtime::alloc_with_gc_retry(&mut host, |host| {
        heap::with_heap(host, |heap| {
            let cell = heap.alloc_upvalue_production()?;
            if let Err(error) = heap.link_env_cell(table, index, cell) {
                let _ = heap.rollback_upvalue(cell);
                return Err(error);
            }
            Ok(())
        })
        .map_err(|error| super::fault(error.to_string()))
    })
}

fn env_detach(call: &mut OwnedHostCall<'_>) -> Result<(), VmError> {
    let table = env_table(call, 0)?;
    let index = cell_index(call, 1)?;
    let mut host = call.vm().host_context();
    let _ = super::runtime_collection(&mut host)?;
    heap::with_heap(&mut host, |heap| heap.unlink_env_cell(table, index))
        .map_err(|error| super::fault(error.to_string()))
}

fn env_link(call: &mut OwnedHostCall<'_>) -> Result<(), VmError> {
    let child = env_table(call, 0)?;
    let parent = env_table(call, 1)?;
    let parent_index = cell_index(call, 2)?;
    let child_index = cell_index(call, 3)?;
    let mut host = call.vm().host_context();
    let _ = super::runtime_collection(&mut host)?;
    table_runtime::alloc_with_gc_retry(&mut host, |host| {
        heap::with_heap(host, |heap| {
            let cell = heap.env_cell(parent, parent_index)?;
            heap.link_env_cell(child, child_index, cell)
        })
        .map_err(|error| super::fault(error.to_string()))
    })
}

fn env_get(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let table = env_table(call, 0)?;
    let index = cell_index(call, 1)?;
    let mut host = call.vm().host_context();
    let _ = super::runtime_collection(&mut host)?;
    let payload = heap::with_heap(&mut host, |heap| {
        let cell = heap.env_cell(table, index)?;
        payload_of_cell(heap, cell)
    })
    .map_err(|error| super::fault(error.to_string()))?;
    issue_copy(call, payload)
}

fn env_set(call: &mut OwnedHostCall<'_>) -> Result<(), VmError> {
    let table = env_table(call, 0)?;
    let index = cell_index(call, 1)?;
    let payload = value_carrier::borrow_payload(call, 2).map_err(super::fault)?;
    let mut host = call.vm().host_context();
    let _ = super::runtime_collection(&mut host)?;
    heap::with_heap(&mut host, |heap| {
        let cell = heap.env_cell(table, index)?;
        write_cell(heap, cell, &payload)
    })
    .map_err(|error| super::fault(error.to_string()))
}

fn env_close(call: &mut OwnedHostCall<'_>) -> Result<(), VmError> {
    let raw = raw_arg(call, 0)?;
    take_env(call, raw)
}

fn env_of(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let payload = value_carrier::borrow_payload(call, 0).map_err(super::fault)?;
    let Payload::Closure { closure } = payload else {
        return Err(super::fault(
            "lua call environment requires a function value",
        ));
    };
    let mut host = call.vm().host_context();
    let _ = super::runtime_collection(&mut host)?;
    let table = heap::with_heap(&mut host, |heap| heap.closure_env(closure))
        .map_err(|error| super::fault(error.to_string()))?;
    if let Err(error) = table_runtime::retain_direct(call.vm(), table) {
        return Err(error);
    }
    match issue_env(call, table) {
        Ok(raw) => Ok(raw),
        Err(error) => {
            let _ = table_runtime::release(call.vm(), table);
            Err(error)
        }
    }
}

fn env_table(call: &mut OwnedHostCall<'_>, index: usize) -> Result<heap::TableRef, VmError> {
    let handle = handle_arg(call, index)?;
    let host = call.vm().host_context();
    let borrowed = host
        .borrow_resource_with_key::<EnvCarrier>(handle, EnvCarrier::key_ref())
        .map_err(|error| super::fault(error.to_string()))?;
    Ok(borrowed.get().table())
}

fn cell_index(call: &OwnedHostCall<'_>, index: usize) -> Result<u32, VmError> {
    match call.arg(index) {
        Some(Value::Int(value)) if *value >= 0 && *value < 60 => Ok(*value as u32),
        _ => Err(super::fault("lua environment index is not a cell index")),
    }
}

fn payload_of_cell(
    heap: &heap::LuaHeap,
    cell: heap::UpvalueRef,
) -> Result<Payload, heap::HeapError> {
    match heap.current_edge(cell)? {
        None => Ok(Payload::Nil),
        Some(heap::CellValue::Scalar(Value::Bool(value))) => Ok(Payload::Bool(value)),
        Some(heap::CellValue::Scalar(Value::Float(value))) => Ok(Payload::Number(value.to_bits())),
        Some(heap::CellValue::Scalar(Value::Bytes(value))) => {
            Ok(Payload::Bytes(value.as_ref().to_vec()))
        }
        Some(heap::CellValue::Scalar(Value::String(value))) => {
            Ok(Payload::Bytes(value.as_bytes().to_vec()))
        }
        Some(heap::CellValue::Table(table)) => {
            let token = heap.published_token(table)? as i64;
            Ok(Payload::Table { table, token })
        }
        Some(heap::CellValue::Closure(closure)) => Ok(Payload::Closure { closure }),
        Some(heap::CellValue::Userdata(userdata)) => {
            let token = heap.bound_userdata_token(userdata)? as i64;
            Ok(Payload::Userdata { userdata, token })
        }
        Some(heap::CellValue::Scalar(_)) => Err(heap::HeapError::WrongKind),
    }
}

fn write_cell(
    heap: &mut heap::LuaHeap,
    cell: heap::UpvalueRef,
    payload: &Payload,
) -> Result<(), heap::HeapError> {
    match payload {
        Payload::Nil => heap.clear_upvalue_production(cell),
        Payload::Bool(value) => heap.write_scalar_upvalue_production(cell, Value::Bool(*value)),
        Payload::Number(bits) => {
            heap.write_scalar_upvalue_production(cell, Value::Float(f64::from_bits(*bits)))
        }
        Payload::Bytes(bytes) => {
            heap.write_scalar_upvalue_production(cell, Value::bytes(bytes.clone()))
        }
        Payload::Table { table, .. } => heap.write_upvalue_production(cell, *table),
        Payload::Closure { closure } => heap.write_closure_upvalue_production(cell, *closure),
        Payload::Userdata { userdata, .. } => {
            heap.write_userdata_upvalue_production(cell, *userdata)
        }
    }
}

fn issue_env(call: &mut OwnedHostCall<'_>, table: heap::TableRef) -> Result<i64, VmError> {
    let created = call
        .vm()
        .host_context()
        .push_resource(EnvCarrier { table })
        .map_err(|error| super::fault(error.to_string()))?;
    note_env(call, created.handle())?;
    Ok(created.handle().raw() as i64)
}

fn note_env(call: &mut OwnedHostCall<'_>, handle: ResourceHandle) -> Result<(), VmError> {
    let mut host = call.vm().host_context();
    let ledger = host
        .scope_state_or_insert_with(TransportLedger::default)
        .map_err(|error| super::fault(error.to_string()))?;
    ledger.envs.push(handle);
    Ok(())
}

fn take_env(call: &mut OwnedHostCall<'_>, raw: i64) -> Result<(), VmError> {
    let handle =
        ResourceHandle::from_raw(raw as u64).map_err(|error| super::fault(error.to_string()))?;
    let taken = call
        .vm()
        .host_context()
        .take_owned::<EnvCarrier>(handle)
        .map_err(|error| super::fault(error.to_string()))?;
    table_runtime::release(call.vm(), taken.table())?;
    forget_env(call.vm(), handle);
    Ok(())
}

fn park_fault(vm: &mut Vm, handle: ResourceHandle) -> Result<(), VmError> {
    let mut host = vm.host_context();
    if host.scope_state::<GuestFault>().is_some() {
        return Err(super::fault("lua guest fault is already parked"));
    }
    host.scope_state_or_insert_with(|| GuestFault { handle })
        .map_err(|error| super::fault(error.to_string()))?;
    Ok(())
}

/// Closes packs, completions, and environment shells still open after a fault
/// or halt. Closing an environment shell drops that shell's table lease. It
/// does not destroy the table: a closure edge keeps the cells. A parked guest
/// object is not a transport and is left for the caller.
pub(crate) fn close_open(vm: &mut Vm) {
    let live: Vec<u64> = vm
        .stack()
        .iter()
        .filter_map(|value| match value {
            Value::Int(raw) if *raw > 0 => Some(*raw as u64),
            _ => None,
        })
        .collect();
    let (packs, completions, envs) = vm
        .host_context()
        .scope_state::<TransportLedger>()
        .map(|ledger| {
            (
                ledger.packs.clone(),
                ledger.completions.clone(),
                ledger.envs.clone(),
            )
        })
        .unwrap_or_default();
    for handle in packs {
        if live.contains(&handle.raw()) {
            continue;
        }
        if let Ok(taken) = vm.host_context().take_owned::<PackCarrier>(handle) {
            let _ = release_holds(vm, &taken.holds.borrow());
        }
        forget_pack(vm, handle);
    }
    for handle in completions {
        if live.contains(&handle.raw()) {
            continue;
        }
        if let Ok(taken) = vm.host_context().take_owned::<CompletionCarrier>(handle) {
            let _ = release_holds(vm, &taken.holds.borrow());
        }
        forget_completion(vm, handle);
    }
    for handle in envs {
        if live.contains(&handle.raw()) {
            continue;
        }
        if let Ok(taken) = vm.host_context().take_owned::<EnvCarrier>(handle) {
            let _ = table_runtime::release(vm, taken.table());
        }
        forget_env(vm, handle);
    }
}

struct BuiltinCache {
    installed: [Option<ResourceHandle>; 6],
}

impl Default for BuiltinCache {
    fn default() -> Self {
        Self {
            installed: [None; 6],
        }
    }
}

fn wide_int(call: &OwnedHostCall<'_>, index: usize) -> Result<i64, VmError> {
    match call.arg(index) {
        Some(Value::Int(value)) if *value >= 0 => Ok(*value),
        _ => Err(super::fault("lua call index is not a non-negative integer")),
    }
}

fn cloned_pack(call: &mut OwnedHostCall<'_>, index: usize) -> Result<Vec<Payload>, VmError> {
    let handle = handle_arg(call, index)?;
    let host = call.vm().host_context();
    let borrowed = host
        .borrow_resource_with_key::<PackCarrier>(handle, PackCarrier::key_ref())
        .map_err(|error| super::fault(error.to_string()))?;
    Ok(borrowed.get().values.borrow().clone())
}

fn pack_count(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    Ok(cloned_pack(call, 0)?.len() as i64)
}

fn retain_values(vm: &mut Vm, values: &[Payload]) -> Result<Vec<Hold>, VmError> {
    let mut holds = Vec::new();
    for value in values {
        if let Some(hold) = hold_of(value) {
            if let Err(error) = retain_hold(vm, hold) {
                release_new(vm, &holds);
                return Err(error);
            }
            holds.push(hold);
        }
    }
    Ok(holds)
}

fn release_new(vm: &mut Vm, holds: &[Hold]) {
    for hold in holds {
        let _ = release_hold(vm, *hold);
    }
}

fn extend_dest_pack(
    call: &mut OwnedHostCall<'_>,
    dest: ResourceHandle,
    values: &[Payload],
    holds: &[Hold],
) -> Result<(), String> {
    let host = call.vm().host_context();
    let borrowed = host
        .borrow_resource_with_key::<PackCarrier>(dest, PackCarrier::key_ref())
        .map_err(|error| error.to_string())?;
    borrowed
        .get()
        .holds
        .borrow_mut()
        .extend(holds.iter().copied());
    borrowed
        .get()
        .values
        .borrow_mut()
        .extend(values.iter().cloned());
    Ok(())
}

fn pack_slice(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let start = usize::try_from(wide_int(call, 1)?).unwrap_or(usize::MAX);
    let values = cloned_pack(call, 0)?;
    let sliced = if start >= values.len() {
        Vec::new()
    } else {
        values[start..].to_vec()
    };
    let holds = match retain_values(call.vm(), &sliced) {
        Ok(holds) => holds,
        Err(error) => return Err(error),
    };
    match issue_pack_held(call, sliced, holds.clone()) {
        Ok(raw) => Ok(raw),
        Err(error) => {
            release_new(call.vm(), &holds);
            Err(error)
        }
    }
}

fn issue_pack_held(
    call: &mut OwnedHostCall<'_>,
    values: Vec<Payload>,
    holds: Vec<Hold>,
) -> Result<i64, VmError> {
    let created = call
        .vm()
        .host_context()
        .push_resource(PackCarrier {
            values: RefCell::new(values),
            holds: RefCell::new(holds),
        })
        .map_err(|error| super::fault(error.to_string()))?;
    note_pack(call, created.handle())?;
    Ok(created.handle().raw() as i64)
}

fn pack_concat(call: &mut OwnedHostCall<'_>) -> Result<(), VmError> {
    let dest = handle_arg(call, 0)?;
    let values = cloned_pack(call, 1)?;
    let holds = retain_values(call.vm(), &values)?;
    if let Err(message) = extend_dest_pack(call, dest, &values, &holds) {
        release_new(call.vm(), &holds);
        return Err(super::fault(message));
    }
    Ok(())
}

fn append_ok(call: &mut OwnedHostCall<'_>) -> Result<(), VmError> {
    let dest = handle_arg(call, 0)?;
    let CompletionKind::Ok(values) = completion_kind(call, 1)? else {
        return Err(super::fault(
            "lua pack append requires a success completion",
        ));
    };
    let holds = retain_values(call.vm(), &values)?;
    if let Err(message) = extend_dest_pack(call, dest, &values, &holds) {
        release_new(call.vm(), &holds);
        return Err(super::fault(message));
    }
    Ok(())
}

fn ok_from_pack(call: &mut OwnedHostCall<'_>, noted: bool) -> Result<i64, VmError> {
    let values = cloned_pack(call, 0)?;
    let holds = retain_values(call.vm(), &values)?;
    let result = if noted {
        issue_completion(call, CompletionKind::Ok(values), holds.clone())
    } else {
        issue_unnoted_completion(call, CompletionKind::Ok(values), holds.clone())
    };
    if result.is_err() {
        release_new(call.vm(), &holds);
    }
    result
}

fn issue_unnoted_completion(
    call: &mut OwnedHostCall<'_>,
    kind: CompletionKind,
    holds: Vec<Hold>,
) -> Result<i64, VmError> {
    let created = call
        .vm()
        .host_context()
        .push_resource(CompletionCarrier {
            kind: RefCell::new(kind),
            holds: RefCell::new(holds),
        })
        .map_err(|error| super::fault(error.to_string()))?;
    Ok(created.handle().raw() as i64)
}

fn ok_payload(
    call: &mut OwnedHostCall<'_>,
    payload: Payload,
    already_held: bool,
) -> Result<i64, VmError> {
    let hold = hold_of(&payload);
    if let Some(hold) = hold {
        if !already_held {
            if let Err(error) = retain_hold(call.vm(), hold) {
                return Err(error);
            }
        }
    }
    let holds: Vec<Hold> = hold.into_iter().collect();
    match issue_completion(call, CompletionKind::Ok(vec![payload]), holds.clone()) {
        Ok(raw) => Ok(raw),
        Err(error) => {
            release_new(call.vm(), &holds);
            Err(error)
        }
    }
}

fn fail_message(call: &mut OwnedHostCall<'_>, message: String) -> Result<i64, VmError> {
    issue_completion(
        call,
        CompletionKind::Err(Payload::Bytes(message.into_bytes())),
        Vec::new(),
    )
}

fn finish_semantic(
    call: &mut OwnedHostCall<'_>,
    result: Result<Payload, String>,
) -> Result<i64, VmError> {
    match result {
        Ok(payload) => ok_payload(call, payload, false),
        Err(message) if value_carrier::is_guest_message(&message) => fail_message(call, message),
        Err(message) => Err(super::fault(message)),
    }
}

fn guest_bin(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let opcode = wide_int(call, 0)?;
    let left = value_carrier::borrow_payload(call, 1).map_err(super::fault)?;
    let right = value_carrier::borrow_payload(call, 2).map_err(super::fault)?;
    if opcode == 14 || opcode == 15 {
        return compare_dispatch(call, &left, &right, opcode == 15);
    }
    let result = match opcode {
        0 => value_carrier::eval_binary(value_carrier::ADD, &left, &right),
        1 => value_carrier::eval_binary(value_carrier::SUB, &left, &right),
        2 => value_carrier::eval_binary(value_carrier::MUL, &left, &right),
        3 => value_carrier::eval_binary(value_carrier::DIV, &left, &right),
        4 => value_carrier::eval_binary(value_carrier::MOD, &left, &right),
        5 => value_carrier::eval_binary(value_carrier::POW, &left, &right),
        6 => value_carrier::eval_binary(value_carrier::CONCAT, &left, &right),
        7 => value_carrier::eval_binary(value_carrier::BAND, &left, &right),
        8 => value_carrier::eval_binary(value_carrier::BOR, &left, &right),
        9 => value_carrier::eval_binary(value_carrier::BXOR, &left, &right),
        10 => value_carrier::eval_binary(value_carrier::SHL, &left, &right),
        11 => value_carrier::eval_binary(value_carrier::SHR, &left, &right),
        12 => value_carrier::eval_binary(value_carrier::SAR, &left, &right),
        13 => {
            let eq = value_carrier::eval_compare(value_carrier::EQ, &left, &right);
            if matches!(eq, Ok(false))
                && matches!(left, Payload::Table { .. })
                && matches!(right, Payload::Table { .. })
            {
                let mm1 = table_runtime::metatable_field_unretained(call.vm(), &left, b"__eq")?;
                let mm2 = table_runtime::metatable_field_unretained(call.vm(), &right, b"__eq")?;
                if let (Some(m1), Some(m2)) = (mm1, mm2) {
                    if !matches!(m1, Payload::Nil) && value_carrier::eq_payload(&m1, &m2) {
                        return ok_values(call, vec![m1, Payload::Bool(false)]);
                    }
                }
            }
            eq.map(Payload::Bool)
        }
        _ => return Err(super::fault("unknown guest binary opcode")),
    };
    finish_semantic(call, result)
}

/// Ordering comparison for `<` and `<=`.
///
/// Numbers and strings compare directly. Anything else consults `__lt` / `__le`
/// on the left then the right operand and returns the callable plus its two
/// arguments, so the lowering performs an ordinary guest call. `<=` falls back
/// to a swapped `__lt` with a negated result, matching the pinned interpreter.
fn compare_dispatch(
    call: &mut OwnedHostCall<'_>,
    left: &Payload,
    right: &Payload,
    inclusive: bool,
) -> Result<i64, VmError> {
    let both_numbers = matches!((left, right), (Payload::Number(_), Payload::Number(_)));
    let both_strings = matches!((left, right), (Payload::Bytes(_), Payload::Bytes(_)));
    if both_numbers || both_strings {
        let name = if inclusive {
            value_carrier::LE
        } else {
            value_carrier::LT
        };
        let result = value_carrier::eval_compare(name, left, right);
        return finish_semantic(call, result.map(Payload::Bool));
    }
    let event: &[u8] = if inclusive { b"__le" } else { b"__lt" };
    for payload in [left, right] {
        if let Some(mm) = table_runtime::metatable_field_unretained(call.vm(), payload, event)? {
            if !matches!(mm, Payload::Nil) {
                return ok_values(
                    call,
                    vec![mm, left.clone(), right.clone(), Payload::Bool(false)],
                );
            }
        }
    }
    if inclusive {
        for payload in [right, left] {
            if let Some(mm) =
                table_runtime::metatable_field_unretained(call.vm(), payload, b"__lt")?
            {
                if !matches!(mm, Payload::Nil) {
                    return ok_values(
                        call,
                        vec![mm, right.clone(), left.clone(), Payload::Bool(true)],
                    );
                }
            }
        }
    }
    let message = if value_carrier::type_label(left) == value_carrier::type_label(right) {
        format!(
            "attempt to compare two {} values",
            value_carrier::type_label(left)
        )
    } else {
        format!(
            "attempt to compare {} with {}",
            value_carrier::type_label(left),
            value_carrier::type_label(right)
        )
    };
    finish_semantic(call, Err(message))
}

fn guest_truthy(payload: &Payload) -> bool {
    !matches!(payload, Payload::Nil | Payload::Bool(false))
}

fn guest_un(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let opcode = wide_int(call, 0)?;
    let value = value_carrier::borrow_payload(call, 1).map_err(super::fault)?;
    if opcode == 1 {
        if let Payload::Table { table, .. } = value {
            return match table_runtime::length(call.vm(), table) {
                Ok(payload) => ok_payload(call, payload, false),
                Err(error) => Err(error),
            };
        }
    }
    if opcode == 3 {
        return ok_payload(call, Payload::Bool(!guest_truthy(&value)), false);
    }
    let result = match opcode {
        0 => value_carrier::eval_unary(value_carrier::UNM, &value),
        1 => value_carrier::eval_unary(value_carrier::LEN, &value),
        2 => value_carrier::eval_unary(value_carrier::BNOT, &value),
        4 => match value_carrier::eval_unary(value_carrier::UNM, &value) {
            Ok(negated) => value_carrier::eval_unary(value_carrier::UNM, &negated),
            Err(message) => Err(message),
        },
        _ => return Err(super::fault("unknown guest unary opcode")),
    };
    finish_semantic(call, result)
}

fn guest_get(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let receiver = value_carrier::borrow_payload(call, 0).map_err(super::fault)?;
    let key = value_carrier::borrow_payload(call, 1).map_err(super::fault)?;
    match table_runtime::semantic_get(call.vm(), &receiver, &key)? {
        table_runtime::SemanticAccess::Value(payload) => ok_payload(call, payload, true),
        table_runtime::SemanticAccess::MetaCall { method, receiver } => {
            ok_values(call, vec![method, receiver])
        }
        table_runtime::SemanticAccess::Guest(message) => fail_message(call, message.to_string()),
    }
}

fn guest_set(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let receiver = value_carrier::borrow_payload(call, 0).map_err(super::fault)?;
    let key = value_carrier::borrow_payload(call, 1).map_err(super::fault)?;
    let value = value_carrier::borrow_payload(call, 2).map_err(super::fault)?;
    match table_runtime::semantic_set(call.vm(), &receiver, &key, &value)? {
        table_runtime::SemanticAccess::Value(_) => {
            issue_completion(call, CompletionKind::Ok(Vec::new()), Vec::new())
        }
        table_runtime::SemanticAccess::MetaCall { method, receiver } => {
            ok_values(call, vec![method, receiver])
        }
        table_runtime::SemanticAccess::Guest(message) => fail_message(call, message.to_string()),
    }
}

fn completion_len(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let handle = handle_arg(call, 0)?;
    let key = CompletionCarrier::key_ref();
    let host = call.vm().host_context();
    let borrowed = host
        .borrow_resource_with_key::<CompletionCarrier>(handle, key)
        .map_err(|error| super::fault(error.to_string()))?;
    let len = match &*borrowed.get().kind.borrow() {
        CompletionKind::Ok(values) => values.len() as i64,
        CompletionKind::Err(_) => 0,
    };
    Ok(len)
}

fn completion_at(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let handle = handle_arg(call, 0)?;
    let index = wide_int(call, 1)?;
    let key = CompletionCarrier::key_ref();
    let payload = {
        let host = call.vm().host_context();
        let borrowed = host
            .borrow_resource_with_key::<CompletionCarrier>(handle, key)
            .map_err(|error| super::fault(error.to_string()))?;
        match &*borrowed.get().kind.borrow() {
            CompletionKind::Ok(values) if index >= 0 => {
                values.get(index as usize).cloned().unwrap_or(Payload::Nil)
            }
            _ => Payload::Nil,
        }
    };
    issue_copy(call, payload)
}

fn set_string_lib(call: &mut OwnedHostCall<'_>) -> Result<(), VmError> {
    let payload = value_carrier::borrow_payload(call, 0).map_err(super::fault)?;
    if let Payload::Table { table, .. } = payload {
        table_runtime::set_string_lib(call.vm(), table)?;
    }
    Ok(())
}

fn table_spill(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let receiver = value_carrier::borrow_payload(call, 0).map_err(super::fault)?;
    let values = cloned_pack(call, 1)?;
    let start = wide_int(call, 2)?;
    match table_runtime::spill_list(call.vm(), &receiver, &values, start)? {
        table_runtime::SemanticAccess::Value(_) => {
            issue_completion(call, CompletionKind::Ok(Vec::new()), Vec::new())
        }
        table_runtime::SemanticAccess::MetaCall { .. } => {
            Err(super::fault("unexpected metacall from spill_list"))
        }
        table_runtime::SemanticAccess::Guest(message) => fail_message(call, message.to_string()),
    }
}

fn select_values(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let values = cloned_pack(call, 0)?;
    let Some(selector) = values.first() else {
        return fail_message(
            call,
            "bad argument #1 to 'select' (value expected)".to_string(),
        );
    };
    if let Payload::Bytes(bytes) = selector {
        if bytes.first() == Some(&b'#') {
            let count = (values.len() - 1) as f64;
            return ok_values(call, vec![Payload::Number(count.to_bits())]);
        }
    }
    let index = match selector {
        Payload::Number(bits) => {
            let number = f64::from_bits(*bits);
            if !number.is_finite() || number.fract() != 0.0 {
                return fail_message(
                    call,
                    format!(
                        "bad argument #1 to 'select' (number expected, got {})",
                        value_carrier::type_label(selector)
                    ),
                );
            }
            number as i64
        }
        _ => {
            return fail_message(
                call,
                format!(
                    "bad argument #1 to 'select' (number expected, got {})",
                    value_carrier::type_label(selector)
                ),
            );
        }
    };
    let total = values.len() as i64;
    let start = if index < 0 {
        total + index
    } else if index > total {
        total
    } else {
        index
    };
    if start < 1 {
        return fail_message(
            call,
            "bad argument #1 to 'select' (index out of range)".to_string(),
        );
    }
    ok_values(call, values[start as usize..].to_vec())
}

fn type_name(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let payload = value_carrier::borrow_payload(call, 0).map_err(super::fault)?;
    let name = value_carrier::type_label(&payload);
    value_carrier::issue_shell(call, Payload::Bytes(name.as_bytes().to_vec()))
}

fn guest_set_meta(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let values = cloned_pack(call, 0)?;
    let owner = values.first().unwrap_or(&Payload::Nil);
    let meta = values.get(1).unwrap_or(&Payload::Nil);
    match table_runtime::semantic_set_meta(call.vm(), owner, meta, values.len() >= 2)? {
        table_runtime::SemanticAccess::Value(payload) => ok_payload(call, payload, true),
        table_runtime::SemanticAccess::MetaCall { .. } => {
            Err(super::fault("unexpected metacall from set_meta"))
        }
        table_runtime::SemanticAccess::Guest(message) => fail_message(call, message.to_string()),
    }
}

fn guest_get_meta(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let values = cloned_pack(call, 0)?;
    let value = values.first().unwrap_or(&Payload::Nil);
    match table_runtime::semantic_get_meta(call.vm(), value)? {
        table_runtime::SemanticAccess::Value(payload) => ok_payload(call, payload, true),
        table_runtime::SemanticAccess::MetaCall { .. } => {
            Err(super::fault("unexpected metacall from get_meta"))
        }
        table_runtime::SemanticAccess::Guest(message) => fail_message(call, message.to_string()),
    }
}

fn guest_collect(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let values = cloned_pack(call, 0)?;
    match table_runtime::semantic_collect(call.vm(), values.first(), values.get(1))? {
        Ok(payload) => ok_payload(call, payload, false),
        Err(message) => fail_message(call, message),
    }
}

fn ok_packed_table(
    call: &mut OwnedHostCall<'_>,
    txn: table_runtime::PackTableTransaction,
) -> Result<i64, VmError> {
    let payload = txn.payload();
    let holds = vec![Hold::Table(txn.table())];
    let created = match call.vm().host_context().push_resource(CompletionCarrier {
        kind: RefCell::new(CompletionKind::Ok(vec![payload])),
        holds: RefCell::new(holds),
    }) {
        Ok(created) => created,
        Err(error) => {
            txn.rollback(call.vm());
            return Err(super::fault(error.to_string()));
        }
    };
    let handle = created.handle();
    if let Err(error) = note_completion(call, handle) {
        let _ = call
            .vm()
            .host_context()
            .take_owned::<CompletionCarrier>(handle);
        forget_completion(call.vm(), handle);
        txn.rollback(call.vm());
        return Err(error);
    }
    txn.commit(call.vm());
    Ok(handle.raw() as i64)
}

fn stdlib_call(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let op = wide_int(call, 0)?;
    let values = cloned_pack(call, 1)?;
    match super::stdlib_runtime::dispatch(call.vm(), op, &values)? {
        super::stdlib_runtime::StdlibResult::Ok(out) => ok_values(call, out),
        super::stdlib_runtime::StdlibResult::OkHeld(payload) => ok_payload(call, payload, true),
        super::stdlib_runtime::StdlibResult::OkPacked(txn) => ok_packed_table(call, txn),
        super::stdlib_runtime::StdlibResult::Err(message) => fail_message(call, message),
    }
}

fn meta_field(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let value = value_carrier::borrow_payload(call, 0).map_err(super::fault)?;
    let field = match call.args().get(1) {
        Some(Value::Bytes(bytes)) => bytes.as_slice().to_vec(),
        _ => return Err(super::fault("meta_field name is not bytes")),
    };
    let payload = table_runtime::metatable_field_unretained(call.vm(), &value, &field)?
        .unwrap_or(Payload::Nil);
    issue_copy(call, payload)
}

fn is_nil_value(call: &mut OwnedHostCall<'_>) -> Result<bool, VmError> {
    let value = value_carrier::borrow_payload(call, 0).map_err(super::fault)?;
    Ok(matches!(value, Payload::Nil))
}

/// Returns one of two borrowed values as an owned copy. Used where the lowering
/// must pick a callable without an install/transfer shell (shared prototypes).
fn select_value(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let condition = match call.arg(0) {
        Some(Value::Bool(value)) => *value,
        _ => return Err(super::fault("lua select_value condition is not a bool")),
    };
    let chosen = if condition {
        value_carrier::borrow_payload(call, 1).map_err(super::fault)?
    } else {
        value_carrier::borrow_payload(call, 2).map_err(super::fault)?
    };
    issue_copy(call, chosen)
}

fn as_int_value(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    match value_carrier::borrow_payload(call, 0).map_err(super::fault)? {
        Payload::Number(bits) => Ok(f64::from_bits(bits).trunc() as i64),
        _ => Ok(0),
    }
}

fn int_to_value(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let n = match call.args().first() {
        Some(Value::Int(v)) => *v,
        _ => return Err(super::fault("int_value argument is not an int")),
    };
    value_carrier::issue_shell(call, Payload::Number((n as f64).to_bits()))
}

fn call_message(payload: &Payload, label: &Payload) -> String {
    let kind = value_carrier::type_label(payload);
    match label {
        Payload::Bytes(name) => format!(
            "attempt to call local '{}' (a {kind} value)",
            String::from_utf8_lossy(name)
        ),
        _ => format!("attempt to call a {kind} value"),
    }
}

fn callable_of(
    vm: &mut Vm,
    payload: &Payload,
) -> Result<std::result::Result<(ClosureRef, Option<heap::TableRef>), ()>, VmError> {
    match payload {
        Payload::Closure { closure } => Ok(Ok((*closure, None))),
        Payload::Table { table, .. } => {
            let mut host = vm.host_context();
            let found = heap::with_heap(&mut host, |heap| {
                let meta = heap.metatable(*table)?.ok_or(heap::HeapError::WrongKind)?;
                let key = heap::GuestKey::Bytes(b"__call".to_vec());
                match heap.read_guest(meta, &key)? {
                    heap::StoredField::Closure(closure) => Ok(closure),
                    _ => Err(heap::HeapError::WrongKind),
                }
            });
            match found {
                Ok(closure) => Ok(Ok((closure, Some(*table)))),
                Err(heap::HeapError::WrongKind) => Ok(Err(())),
                Err(error) => Err(super::fault(error.to_string())),
            }
        }
        _ => Ok(Err(())),
    }
}

fn resolve_guest(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let payload = value_carrier::borrow_payload(call, 0).map_err(super::fault)?;
    let label = value_carrier::borrow_payload(call, 1).map_err(super::fault)?;
    match callable_of(call.vm(), &payload)? {
        Ok((closure, _)) => {
            table_runtime::retain_closure(call.vm(), closure)?;
            ok_payload(call, Payload::Closure { closure }, true)
        }
        Err(()) => fail_message(call, call_message(&payload, &label)),
    }
}

fn protect_wrap(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let wrapped = match completion_kind(call, 0)? {
        CompletionKind::Ok(values) => {
            let mut wrapped = vec![Payload::Bool(true)];
            wrapped.extend(values);
            wrapped
        }
        CompletionKind::Err(payload) => vec![Payload::Bool(false), payload],
    };
    let holds = retain_values(call.vm(), &wrapped)?;
    match issue_completion(call, CompletionKind::Ok(wrapped), holds.clone()) {
        Ok(raw) => Ok(raw),
        Err(error) => {
            release_new(call.vm(), &holds);
            Err(error)
        }
    }
}

fn xp_finish(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let second = match completion_kind(call, 0)? {
        CompletionKind::Ok(values) => values.first().cloned().unwrap_or(Payload::Nil),
        CompletionKind::Err(_) => Payload::Bytes(b"error in error handling".to_vec()),
    };
    let wrapped = vec![Payload::Bool(false), second];
    let holds = retain_values(call.vm(), &wrapped)?;
    match issue_completion(call, CompletionKind::Ok(wrapped), holds.clone()) {
        Ok(raw) => Ok(raw),
        Err(error) => {
            release_new(call.vm(), &holds);
            Err(error)
        }
    }
}

fn builtin_install(call: &mut OwnedHostCall<'_>) -> Result<(), VmError> {
    let id = usize::try_from(wide_int(call, 0)?).unwrap_or(usize::MAX);
    if id >= 6 {
        return Err(super::fault("lua builtin id is out of range"));
    }
    let handle = handle_arg(call, 1)?;
    let mut host = call.vm().host_context();
    let cache = host
        .scope_state_or_insert_with(BuiltinCache::default)
        .map_err(|error| super::fault(error.to_string()))?;
    cache.installed[id] = Some(handle);
    Ok(())
}

fn builtin_get(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let id = usize::try_from(wide_int(call, 0)?).unwrap_or(usize::MAX);
    if id >= 6 {
        return Err(super::fault("lua builtin id is out of range"));
    }
    let handle = {
        let host = call.vm().host_context();
        host.scope_state::<BuiltinCache>()
            .and_then(|cache| cache.installed[id])
            .ok_or_else(|| super::fault("lua builtin is not installed"))?
    };
    let key = value_carrier::LuaValueCarrier::key_ref();
    let payload = {
        let host = call.vm().host_context();
        let borrowed = host
            .borrow_resource_with_key::<value_carrier::LuaValueCarrier>(handle, key)
            .map_err(|error| super::fault(error.to_string()))?;
        borrowed.get().payload().clone()
    };
    issue_copy(call, payload)
}

fn guest_display(payload: &Payload) -> String {
    match payload {
        Payload::Bytes(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        Payload::Nil => "nil".to_string(),
        Payload::Bool(value) => value.to_string(),
        Payload::Number(bits) => {
            let number = f64::from_bits(*bits);
            if number == 0.0 && number.is_sign_negative() {
                "-0".to_string()
            } else {
                number.to_string()
            }
        }
        Payload::Table { .. } => "table".to_string(),
        Payload::Closure { .. } => "function".to_string(),
        Payload::Userdata { .. } => "userdata".to_string(),
    }
}

pub(crate) fn expand_root(vm: &mut Vm, value: &Value) -> Result<Option<Vec<Payload>>, VmError> {
    let Value::Int(raw) = value else {
        return Ok(None);
    };
    if *raw <= 0 {
        return Ok(None);
    }
    let Ok(handle) = ResourceHandle::from_raw(*raw as u64) else {
        return Ok(None);
    };
    let key = CompletionCarrier::key_ref();
    if vm
        .execution_scope()
        .resources()
        .validate_resource_type_key(handle, key)
        .is_err()
    {
        return Ok(None);
    }
    let host = vm.host_context();
    let borrowed = host
        .borrow_resource_with_key::<CompletionCarrier>(handle, key)
        .map_err(|error| super::fault(error.to_string()))?;
    match &*borrowed.get().kind.borrow() {
        CompletionKind::Ok(values) => Ok(Some(values.clone())),
        CompletionKind::Err(payload) => Err(VmError::HostError(format!(
            "lua guest: {}",
            guest_display(payload)
        ))),
    }
}

pub(crate) const FINALIZER_ERROR_LOG_MAX_RECORDS: usize = 32;
pub(crate) const FINALIZER_ERROR_LOG_MAX_RETAINED_BYTES: usize = 4096;
pub(crate) const FINALIZER_ERROR_REPORTER_MAX_BYTES: usize = 256;

#[derive(Clone, Debug)]
pub(crate) struct FinalizerErrorRecord {
    pub(crate) payload: Payload,
    pub(crate) reporter_line: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DetachedFinalizerPayload {
    Nil,
    Bool(bool),
    Number(u64),
    Bytes(Vec<u8>),
    Table { slot: u32, generation: u32 },
    Closure { slot: u32, generation: u32 },
    Userdata { slot: u32, generation: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DetachedFinalizerError {
    pub(crate) payload: DetachedFinalizerPayload,
    pub(crate) reporter_line: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DetachedFinalizerErrorDrain {
    pub(crate) records: Vec<DetachedFinalizerError>,
    pub(crate) evicted_records: u64,
    pub(crate) dropped_oversized: u64,
    pub(crate) dropped_unretainable: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FinalizerErrorLogStats {
    pub(crate) retained_records: usize,
    pub(crate) retained_bytes: usize,
    pub(crate) evicted_records: u64,
    pub(crate) dropped_oversized: u64,
    pub(crate) dropped_unretainable: u64,
}

struct StoredFinalizerError {
    payload: Payload,
    hold: Option<Hold>,
    reporter_line: String,
    retained_bytes: usize,
}

#[derive(Default)]
struct FinalizerErrorLog {
    records: VecDeque<StoredFinalizerError>,
    retained_bytes: usize,
    evicted_records: u64,
    dropped_oversized: u64,
    dropped_unretainable: u64,
}

#[derive(Default)]
struct ActiveFinalizerState {
    pack_handle: Option<ResourceHandle>,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FinalizerSetupFault {
    PackRetain,
    PackResource,
    PackLedger,
    CloseEnvRetain,
    CloseEnvResource,
    CloseEnvLedger,
}

#[cfg(test)]
#[derive(Default)]
struct FinalizerSetupFaultSlot {
    armed: Option<FinalizerSetupFault>,
}

#[cfg(test)]
pub(crate) fn arm_finalizer_setup_fault(vm: &mut Vm, fault: FinalizerSetupFault) {
    let mut host = vm.host_context();
    if let Ok(slot) = host.scope_state_or_insert_with(FinalizerSetupFaultSlot::default) {
        slot.armed = Some(fault);
    }
}

#[cfg(test)]
fn take_finalizer_setup_fault(vm: &mut Vm, expected: FinalizerSetupFault) -> bool {
    let mut host = vm.host_context();
    let Some(slot) = host.scope_state_mut::<FinalizerSetupFaultSlot>() else {
        return false;
    };
    if slot.armed == Some(expected) {
        slot.armed = None;
        return true;
    }
    false
}

fn detach_payload(payload: &Payload) -> DetachedFinalizerPayload {
    match payload {
        Payload::Nil => DetachedFinalizerPayload::Nil,
        Payload::Bool(value) => DetachedFinalizerPayload::Bool(*value),
        Payload::Number(bits) => DetachedFinalizerPayload::Number(*bits),
        Payload::Bytes(bytes) => DetachedFinalizerPayload::Bytes(bytes.clone()),
        Payload::Table { table, .. } => DetachedFinalizerPayload::Table {
            slot: table.slot(),
            generation: table.generation(),
        },
        Payload::Closure { closure } => DetachedFinalizerPayload::Closure {
            slot: closure.slot(),
            generation: closure.generation(),
        },
        Payload::Userdata { userdata, .. } => DetachedFinalizerPayload::Userdata {
            slot: userdata.slot(),
            generation: userdata.generation(),
        },
    }
}

fn format_finalizer_reporter_line(payload: &Payload) -> String {
    match payload {
        Payload::Bytes(bytes) => {
            let prefix = &bytes[..bytes.len().min(FINALIZER_ERROR_REPORTER_MAX_BYTES)];
            let nul_pos = prefix.iter().position(|&b| b == 0).unwrap_or(prefix.len());
            let truncated = String::from_utf8_lossy(&prefix[..nul_pos]);
            format!("ERROR in finalizer: {truncated}")
        }
        other => {
            let display = guest_display(other);
            let raw = display.as_bytes();
            let prefix = &raw[..raw.len().min(FINALIZER_ERROR_REPORTER_MAX_BYTES)];
            let nul_pos = prefix.iter().position(|&b| b == 0).unwrap_or(prefix.len());
            let truncated = String::from_utf8_lossy(&prefix[..nul_pos]);
            format!("ERROR in finalizer: {truncated}")
        }
    }
}

fn finalizer_error_retained_bytes(payload: &Payload, reporter_line: &str) -> usize {
    let payload_bytes = match payload {
        Payload::Bytes(bytes) => bytes.len(),
        _ => 0,
    };
    payload_bytes.saturating_add(reporter_line.len())
}

fn record_finalizer_error(vm: &mut Vm, payload: Payload) -> Result<(), VmError> {
    let reporter_line = format_finalizer_reporter_line(&payload);
    let entry_bytes = finalizer_error_retained_bytes(&payload, &reporter_line);
    if entry_bytes > FINALIZER_ERROR_LOG_MAX_RETAINED_BYTES {
        let mut host = vm.host_context();
        let log = host
            .scope_state_or_insert_with(FinalizerErrorLog::default)
            .map_err(|error| super::fault(error.to_string()))?;
        log.dropped_oversized = log.dropped_oversized.saturating_add(1);
        return Ok(());
    }
    let hold = if let Some(held) = hold_of(&payload) {
        if retain_hold(vm, held).is_err() {
            let mut host = vm.host_context();
            let log = host
                .scope_state_or_insert_with(FinalizerErrorLog::default)
                .map_err(|error| super::fault(error.to_string()))?;
            log.dropped_unretainable = log.dropped_unretainable.saturating_add(1);
            return Ok(());
        }
        Some(held)
    } else {
        None
    };
    let mut evicted_holds = Vec::new();
    {
        let mut host = vm.host_context();
        let log = host
            .scope_state_or_insert_with(FinalizerErrorLog::default)
            .map_err(|error| super::fault(error.to_string()))?;
        while log.records.len() >= FINALIZER_ERROR_LOG_MAX_RECORDS
            || log.retained_bytes.saturating_add(entry_bytes)
                > FINALIZER_ERROR_LOG_MAX_RETAINED_BYTES
        {
            let Some(oldest) = log.records.pop_front() else {
                break;
            };
            log.retained_bytes = log.retained_bytes.saturating_sub(oldest.retained_bytes);
            log.evicted_records = log.evicted_records.saturating_add(1);
            if let Some(old_hold) = oldest.hold {
                evicted_holds.push(old_hold);
            }
        }
        log.retained_bytes = log.retained_bytes.saturating_add(entry_bytes);
        log.records.push_back(StoredFinalizerError {
            payload,
            hold,
            reporter_line,
            retained_bytes: entry_bytes,
        });
    }
    for old_hold in evicted_holds {
        let _ = release_hold(vm, old_hold);
    }
    Ok(())
}

pub(crate) fn finalizer_error_records(vm: &mut Vm) -> Vec<FinalizerErrorRecord> {
    vm.host_context()
        .scope_state::<FinalizerErrorLog>()
        .map(|log| {
            log.records
                .iter()
                .map(|entry| FinalizerErrorRecord {
                    payload: entry.payload.clone(),
                    reporter_line: entry.reporter_line.clone(),
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn finalizer_error_log_stats(vm: &mut Vm) -> FinalizerErrorLogStats {
    vm.host_context()
        .scope_state::<FinalizerErrorLog>()
        .map(|log| FinalizerErrorLogStats {
            retained_records: log.records.len(),
            retained_bytes: log.retained_bytes,
            evicted_records: log.evicted_records,
            dropped_oversized: log.dropped_oversized,
            dropped_unretainable: log.dropped_unretainable,
        })
        .unwrap_or_default()
}

pub(crate) fn drain_finalizer_error_records(vm: &mut Vm) -> Vec<DetachedFinalizerError> {
    drain_finalizer_error_diagnostics(vm).records
}

pub(crate) fn drain_finalizer_error_diagnostics(vm: &mut Vm) -> DetachedFinalizerErrorDrain {
    let (entries, evicted_records, dropped_oversized, dropped_unretainable) = vm
        .host_context()
        .scope_state_mut::<FinalizerErrorLog>()
        .map(|log| {
            log.retained_bytes = 0;
            let evicted = std::mem::take(&mut log.evicted_records);
            let dropped_over = std::mem::take(&mut log.dropped_oversized);
            let dropped_unret = std::mem::take(&mut log.dropped_unretainable);
            (
                log.records.drain(..).collect::<Vec<_>>(),
                evicted,
                dropped_over,
                dropped_unret,
            )
        })
        .unwrap_or_else(|| (Vec::new(), 0, 0, 0));
    let mut detached = Vec::with_capacity(entries.len());
    for entry in entries {
        detached.push(DetachedFinalizerError {
            payload: detach_payload(&entry.payload),
            reporter_line: entry.reporter_line,
        });
        if let Some(hold) = entry.hold {
            let _ = release_hold(vm, hold);
        }
    }
    DetachedFinalizerErrorDrain {
        records: detached,
        evicted_records,
        dropped_oversized,
        dropped_unretainable,
    }
}

pub(crate) fn require_quiescent_for_close(vm: &mut Vm) -> Result<(), VmError> {
    if !vm.execution_frames().is_empty()
        || vm.execution_scope().is_closing()
        || vm.waiting_host_op_id().is_some()
    {
        return Err(super::fault(
            "close_vm requires a quiescent halted VM with no active frames, pending host waits, or shutdown in progress",
        ));
    }
    Ok(())
}

fn build_finalizer_pack(
    vm: &mut Vm,
    userdata: heap::UserdataRef,
    action: heap::PendingFinalizerAction,
) -> Result<(heap::ClosureRef, ResourceHandle), VmError> {
    let mut host = vm.host_context();
    let ud_token = heap::with_heap(&mut host, |heap| heap.bound_userdata_token(userdata))
        .map_err(|error| super::fault(error.to_string()))? as i64;
    let ud_payload = Payload::Userdata {
        userdata,
        token: ud_token,
    };
    let (closure, values): (heap::ClosureRef, Vec<Payload>) = match action {
        heap::PendingFinalizerAction::Closure(closure) => (closure, vec![ud_payload]),
        heap::PendingFinalizerAction::TableCall { receiver, call } => {
            let rec_token = heap::with_heap(&mut host, |heap| heap.bound_token(receiver))
                .map_err(|error| super::fault(error.to_string()))?
                as i64;
            (
                call,
                vec![
                    Payload::Table {
                        table: receiver,
                        token: rec_token,
                    },
                    ud_payload,
                ],
            )
        }
        heap::PendingFinalizerAction::UserdataCall { receiver, call } => {
            let rec_token = heap::with_heap(&mut host, |heap| heap.bound_userdata_token(receiver))
                .map_err(|error| super::fault(error.to_string()))?
                as i64;
            (
                call,
                vec![
                    Payload::Userdata {
                        userdata: receiver,
                        token: rec_token,
                    },
                    ud_payload,
                ],
            )
        }
        heap::PendingFinalizerAction::Skip | heap::PendingFinalizerAction::NonCallable(_) => {
            return Err(super::fault("non-callable finalizer action"));
        }
    };
    drop(host);
    #[cfg(test)]
    if take_finalizer_setup_fault(vm, FinalizerSetupFault::PackRetain) {
        return Err(super::fault("injected finalizer pack retain failure"));
    }
    let mut holds = Vec::new();
    for item in &values {
        if let Some(hold) = hold_of(item) {
            if let Err(error) = retain_hold(vm, hold) {
                for prior in holds {
                    let _ = release_hold(vm, prior);
                }
                return Err(error);
            }
            holds.push(hold);
        }
    }
    #[cfg(test)]
    if take_finalizer_setup_fault(vm, FinalizerSetupFault::PackResource) {
        for hold in holds {
            let _ = release_hold(vm, hold);
        }
        return Err(super::fault("injected finalizer pack resource failure"));
    }
    let created = match vm.host_context().push_resource(PackCarrier {
        values: RefCell::new(values),
        holds: RefCell::new(holds.clone()),
    }) {
        Ok(created) => created,
        Err(error) => {
            for hold in holds {
                let _ = release_hold(vm, hold);
            }
            return Err(super::fault(error.to_string()));
        }
    };
    let handle = created.handle();
    #[cfg(test)]
    if take_finalizer_setup_fault(vm, FinalizerSetupFault::PackLedger) {
        let _ = close_pack_handle(vm, handle);
        return Err(super::fault("injected finalizer pack ledger failure"));
    }
    if let Err(error) = vm
        .host_context()
        .scope_state_or_insert_with(TransportLedger::default)
        .map(|ledger| ledger.packs.push(handle))
    {
        let _ = close_pack_handle(vm, handle);
        return Err(super::fault(error.to_string()));
    }
    Ok((closure, handle))
}

fn close_pack_handle(vm: &mut Vm, handle: ResourceHandle) -> Result<(), VmError> {
    let taken = vm
        .host_context()
        .take_owned::<PackCarrier>(handle)
        .map_err(|error| super::fault(error.to_string()))?;
    let holds = taken.holds.into_inner();
    for hold in holds {
        let _ = release_hold(vm, hold);
    }
    if let Some(ledger) = vm.host_context().scope_state_mut::<TransportLedger>() {
        ledger.packs.retain(|item| *item != handle);
    }
    Ok(())
}

fn consume_finalizer_completion(vm: &mut Vm, handle: ResourceHandle) -> Result<(), VmError> {
    let taken = vm
        .host_context()
        .take_owned::<CompletionCarrier>(handle)
        .map_err(|error| super::fault(error.to_string()))?;
    if let Some(ledger) = vm.host_context().scope_state_mut::<TransportLedger>() {
        ledger.completions.retain(|item| *item != handle);
    }
    let holds = taken.holds.into_inner();
    let record_res = match taken.kind.into_inner() {
        CompletionKind::Err(payload) => record_finalizer_error(vm, payload),
        CompletionKind::Ok(_) => Ok(()),
    };
    for hold in holds {
        let _ = release_hold(vm, hold);
    }
    record_res
}

fn close_env_handle(vm: &mut Vm, handle: ResourceHandle) -> Result<(), VmError> {
    let taken = vm
        .host_context()
        .take_owned::<EnvCarrier>(handle)
        .map_err(|error| super::fault(error.to_string()))?;
    let _ = table_runtime::release(vm, taken.table);
    if let Some(ledger) = vm.host_context().scope_state_mut::<TransportLedger>() {
        ledger.envs.retain(|item| *item != handle);
    }
    Ok(())
}

fn finalizer_next(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let already_open = {
        let mut host = call.vm().host_context();
        let _ = super::runtime_collection(&mut host)?;
        heap::with_heap(&mut host, |heap| Ok(heap.scheduler_finalizer_open()))
            .map_err(|error| super::fault(error.to_string()))?
    };
    if already_open {
        return value_carrier::issue_shell(call, Payload::Nil);
    }
    loop {
        let peeked = {
            let mut host = call.vm().host_context();
            heap::peek_published_pending_finalizer_production(&mut host)
                .map_err(|error| super::fault(error.to_string()))?
        };
        let Some((ticket, action)) = peeked else {
            return value_carrier::issue_shell(call, Payload::Nil);
        };
        match action {
            heap::PendingFinalizerAction::Skip => {
                heap::commit_finalizer_ticket_production(&mut call.vm().host_context(), ticket)
                    .map_err(|error| super::fault(error.to_string()))?;
                continue;
            }
            heap::PendingFinalizerAction::NonCallable(nc) => {
                let msg = format!("attempt to call a {:?} value", nc);
                record_finalizer_error(call.vm(), Payload::Bytes(msg.into_bytes()))?;
                heap::commit_finalizer_ticket_production(&mut call.vm().host_context(), ticket)
                    .map_err(|error| super::fault(error.to_string()))?;
                continue;
            }
            callable_action => {
                let (closure, pack_handle) =
                    build_finalizer_pack(call.vm(), ticket.userdata(), callable_action)?;
                if let Err(error) = table_runtime::retain_closure(call.vm(), closure) {
                    let _ = close_pack_handle(call.vm(), pack_handle);
                    return Err(error);
                }
                if let Err(error) = heap::scheduler_enter_finalizer(&mut call.vm().host_context()) {
                    let _ = table_runtime::release_closure(call.vm(), closure);
                    let _ = close_pack_handle(call.vm(), pack_handle);
                    return Err(super::fault(error.to_string()));
                }
                if let Err(error) = call
                    .vm()
                    .host_context()
                    .scope_state_or_insert_with(ActiveFinalizerState::default)
                    .map(|active| active.pack_handle = Some(pack_handle))
                {
                    let _ = heap::scheduler_restore_finalizer(&mut call.vm().host_context());
                    let _ = table_runtime::release_closure(call.vm(), closure);
                    let _ = close_pack_handle(call.vm(), pack_handle);
                    return Err(super::fault(error.to_string()));
                }
                let raw = match value_carrier::issue_shell(call, Payload::Closure { closure }) {
                    Ok(raw) => raw,
                    Err(error) => {
                        let _ = heap::scheduler_restore_finalizer(&mut call.vm().host_context());
                        let _ = table_runtime::release_closure(call.vm(), closure);
                        let _ = close_pack_handle(call.vm(), pack_handle);
                        if let Some(active) = call
                            .vm()
                            .host_context()
                            .scope_state_mut::<ActiveFinalizerState>()
                        {
                            active.pack_handle = None;
                        }
                        return Err(error);
                    }
                };
                if let Err(error) =
                    heap::commit_finalizer_ticket_production(&mut call.vm().host_context(), ticket)
                {
                    let _ = heap::scheduler_restore_finalizer(&mut call.vm().host_context());
                    value_carrier::close_raw_shell(call.vm(), raw);
                    let _ = close_pack_handle(call.vm(), pack_handle);
                    if let Some(active) = call
                        .vm()
                        .host_context()
                        .scope_state_mut::<ActiveFinalizerState>()
                    {
                        active.pack_handle = None;
                    }
                    return Err(super::fault(error.to_string()));
                }
                return Ok(raw);
            }
        }
    }
}

fn finalizer_pack(call: &mut OwnedHostCall<'_>) -> Result<i64, VmError> {
    let handle = call
        .vm()
        .host_context()
        .scope_state::<ActiveFinalizerState>()
        .and_then(|state| state.pack_handle)
        .ok_or_else(|| super::fault("no active finalizer pack"))?;
    Ok(handle.raw() as i64)
}

fn finalizer_done(call: &mut OwnedHostCall<'_>) -> Result<(), VmError> {
    let comp_handle = handle_arg(call, 0)?;
    let record_res = consume_finalizer_completion(call.vm(), comp_handle);
    let pack_handle = call
        .vm()
        .host_context()
        .scope_state_mut::<ActiveFinalizerState>()
        .and_then(|state| state.pack_handle.take());
    if let Some(handle) = pack_handle {
        let _ = close_pack_handle(call.vm(), handle);
    }
    let _ = heap::scheduler_restore_finalizer(&mut call.vm().host_context());
    record_res
}

/// Runs all remaining live unfinalized userdata `__gc` callbacks on the same
/// quiescent halted VM via Core's `Vm::invoke_callable`, continuing past guest
/// callback errors while propagating real Core/VM faults.
pub(crate) fn close_vm_finalizers(vm: &mut Vm) -> Result<(), VmError> {
    require_quiescent_for_close(vm)?;
    if vm.host_context().scope_state::<heap::LuaHeap>().is_none() {
        return Ok(());
    }
    heap::finish_pending_sweep_for_close(&mut vm.host_context())
        .map_err(|error| super::fault(error.to_string()))?;
    loop {
        let peeked = {
            let mut host = vm.host_context();
            heap::peek_close_finalizer_production(&mut host)
                .map_err(|error| super::fault(error.to_string()))?
        };
        let Some((ticket, action)) = peeked else {
            break;
        };
        match action {
            heap::PendingFinalizerAction::Skip => {
                heap::commit_finalizer_ticket_production(&mut vm.host_context(), ticket)
                    .map_err(|error| super::fault(error.to_string()))?;
                continue;
            }
            heap::PendingFinalizerAction::NonCallable(nc) => {
                let msg = format!("attempt to call a {:?} value", nc);
                record_finalizer_error(vm, Payload::Bytes(msg.into_bytes()))?;
                heap::commit_finalizer_ticket_production(&mut vm.host_context(), ticket)
                    .map_err(|error| super::fault(error.to_string()))?;
                continue;
            }
            callable_action => {
                let (closure, pack_handle) =
                    build_finalizer_pack(vm, ticket.userdata(), callable_action)?;
                let (callable, env_table) = {
                    let mut host = vm.host_context();
                    let callable =
                        match heap::with_heap(&mut host, |heap| heap.closure_callable(closure)) {
                            Ok(callable) => callable,
                            Err(error) => {
                                drop(host);
                                let _ = close_pack_handle(vm, pack_handle);
                                return Err(super::fault(error.to_string()));
                            }
                        };
                    let env_table =
                        match heap::with_heap(&mut host, |heap| heap.closure_env(closure)) {
                            Ok(env_table) => env_table,
                            Err(error) => {
                                drop(host);
                                let _ = close_pack_handle(vm, pack_handle);
                                return Err(super::fault(error.to_string()));
                            }
                        };
                    (callable, env_table)
                };
                #[cfg(test)]
                if take_finalizer_setup_fault(vm, FinalizerSetupFault::CloseEnvRetain) {
                    let _ = close_pack_handle(vm, pack_handle);
                    return Err(super::fault("injected finalizer close env retain failure"));
                }
                if let Err(error) = table_runtime::retain_direct(vm, env_table) {
                    let _ = close_pack_handle(vm, pack_handle);
                    return Err(error);
                }
                #[cfg(test)]
                if take_finalizer_setup_fault(vm, FinalizerSetupFault::CloseEnvResource) {
                    let _ = table_runtime::release(vm, env_table);
                    let _ = close_pack_handle(vm, pack_handle);
                    return Err(super::fault(
                        "injected finalizer close env resource failure",
                    ));
                }
                let env_handle = match vm
                    .host_context()
                    .push_resource(EnvCarrier { table: env_table })
                {
                    Ok(created) => created.handle(),
                    Err(error) => {
                        let _ = table_runtime::release(vm, env_table);
                        let _ = close_pack_handle(vm, pack_handle);
                        return Err(super::fault(error.to_string()));
                    }
                };
                #[cfg(test)]
                if take_finalizer_setup_fault(vm, FinalizerSetupFault::CloseEnvLedger) {
                    let _ = close_env_handle(vm, env_handle);
                    let _ = close_pack_handle(vm, pack_handle);
                    return Err(super::fault("injected finalizer close env ledger failure"));
                }
                if let Err(error) = vm
                    .host_context()
                    .scope_state_or_insert_with(TransportLedger::default)
                    .map(|ledger| ledger.envs.push(env_handle))
                {
                    let _ = close_env_handle(vm, env_handle);
                    let _ = close_pack_handle(vm, pack_handle);
                    return Err(super::fault(error.to_string()));
                }
                if let Err(error) = heap::scheduler_enter_finalizer(&mut vm.host_context()) {
                    let _ = close_env_handle(vm, env_handle);
                    let _ = close_pack_handle(vm, pack_handle);
                    return Err(super::fault(error.to_string()));
                }
                if let Err(error) =
                    heap::commit_finalizer_ticket_production(&mut vm.host_context(), ticket)
                {
                    let _ = heap::scheduler_restore_finalizer(&mut vm.host_context());
                    let _ = close_env_handle(vm, env_handle);
                    let _ = close_pack_handle(vm, pack_handle);
                    return Err(super::fault(error.to_string()));
                }
                let invoke_res = vm.invoke_callable(
                    Value::Callable(callable),
                    &[
                        Value::Int(env_handle.raw() as i64),
                        Value::Int(pack_handle.raw() as i64),
                    ],
                );
                let _ = heap::scheduler_restore_finalizer(&mut vm.host_context());
                let _ = close_pack_handle(vm, pack_handle);
                let _ = close_env_handle(vm, env_handle);
                match invoke_res {
                    Ok(Value::Int(comp_raw)) if comp_raw > 0 => {
                        let comp_handle = ResourceHandle::from_raw(comp_raw as u64)
                            .map_err(|error| super::fault(error.to_string()))?;
                        consume_finalizer_completion(vm, comp_handle)?;
                    }
                    Ok(_) => {}
                    Err(vm_error) => return Err(vm_error),
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn pack_tables(vm: &mut Vm, raw: i64) -> Option<Vec<value_carrier::TableIdentity>> {
    let handle = ResourceHandle::from_raw(raw as u64).ok()?;
    let key = PackCarrier::key();
    if vm
        .execution_scope()
        .resources()
        .validate_resource_type_key(handle, &key)
        .is_err()
    {
        return None;
    }
    let host = vm.host_context();
    let borrowed = host
        .borrow_resource_with_key::<PackCarrier>(handle, &key)
        .ok()?;
    let tables = borrowed
        .get()
        .values
        .borrow()
        .iter()
        .filter_map(|payload| match payload {
            value_carrier::Payload::Table { table, token } => Some(value_carrier::TableIdentity {
                table: *table,
                token: *token,
                generation: table.generation(),
            }),
            _ => None,
        })
        .collect();
    Some(tables)
}

#[cfg(test)]
pub(crate) fn transport_ledger_counts(vm: &mut Vm) -> (usize, usize, usize) {
    vm.host_context()
        .scope_state::<TransportLedger>()
        .map(|ledger| {
            (
                ledger.packs.len(),
                ledger.completions.len(),
                ledger.envs.len(),
            )
        })
        .unwrap_or((0, 0, 0))
}

#[cfg(test)]
pub(crate) fn record_finalizer_error_for_test(
    vm: &mut Vm,
    payload: Payload,
) -> Result<(), VmError> {
    record_finalizer_error(vm, payload)
}
