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
//!
//! `compat_eval::load_file` is the same seam for the pinned global `load`:
//! the path arrives as a String the guest adapter converted, the host reads
//! it at the process cwd, and everything else — the pinned catalog, the label,
//! the entry call and the completion passthrough — is identical to
//! `eval_indirect`. Two things differ on purpose. A compile/append refusal is
//! *process-fatal* here (the pin exits 1 and nothing further runs) rather
//! than a `COMPLETION_COMPILE_FAILURE` record, and a U+FEFF anywhere in the
//! file is refused before the compile because the locked SWC lexer treats it
//! as whitespace while the pin rejects it at the character's own position.
//! Both travel as a `LOAD_FATAL_MARK`-prefixed `HostError`, which the route's
//! run loop prints verbatim and exits 1 on.
//!
//! Enclosing globals. Indirect eval code must observe the enclosing realm's
//! global variables, but this realm keeps script `var` bindings in
//! script-frame local slots, which an appended fragment cannot address. A
//! program that names `eval` therefore publishes every script binding into
//! the realm's shared environment node (the existing
//! `__compat_es5_global_env_*` machinery), and its script calls
//! `compat_eval::bind_globals` once with the packed environment handle and
//! the name→entry layout it just allocated. `eval_indirect` pins the
//! fragment compile to that layout through the only per-compile channel a
//! `&'static` source plugin can read (the host catalog), the fragment imports
//! `compat_eval::realm_globals` for the handle, and emits the realm's own
//! environment helpers with the parent's entry count. A name outside the
//! published layout is not a global of the realm: the fragment refuses it at
//! lowering instead of reading a wrong entry.

use std::collections::BTreeMap;
use std::sync::Arc;

use vm::host_extension::{guest_resource_effects, HostResourceTypeMeta};
use vm::{
    CallOutcome, CallReturn, CompileSourceFileOptions, FragmentError, HostAdapterDescriptor,
    HostBindingDescriptor, HostBindingKind, HostFunctionDescriptor, HostFunctionSchema,
    HostModuleDescriptor, HostParamSchema, HostTypeSchema, Value, Vm, VmResult,
};

use crate::javascript::{javascript_es5_fragment_compile_options, javascript_es5_fragment_flavor};

pub const EVAL_INDIRECT_FUNCTION: &str = "compat_eval::eval_indirect";
/// Same-VM file execution for the pinned global `load`: reads a path at the
/// process cwd, compiles it as a fragment of the running program, and runs it
/// on the enclosing realm.
pub const LOAD_FILE_FUNCTION: &str = "compat_eval::load_file";
/// Private sentinel prefix on a `VmError::HostError` payload that means
/// "`load` failed fatally, print this text verbatim and exit 1". It is the
/// only token shared between this module and the route's run loop; pin
/// messages can never contain U+0001, so it cannot collide with a real
/// message.
pub const LOAD_FATAL_MARK: &str = "\u{1}load-fatal\u{1}";
pub const REALM_CARRIER_FUNCTION: &str = "compat_eval::realm_carrier";
pub const BIND_REALM_FUNCTION: &str = "compat_eval::bind_realm";
pub const REALM_GLOBALS_FUNCTION: &str = "compat_eval::realm_globals";
pub const BIND_GLOBALS_FUNCTION: &str = "compat_eval::bind_globals";
/// Compiles one `Function(…)` body as a fragment and records it in the
/// per-VM foreign table. Answers the fresh foreign id, or `-1` when the
/// body/param text cannot be compiled — a construction-time refusal the guest
/// maps to a catchable realm `SyntaxError`, never a fatal run.
pub const FUNCTION_CONSTRUCT_FUNCTION: &str = "compat_eval::function_construct";
/// The arity the construction counted, for the node's `FUNCTION_LENGTH` and
/// `length` row. Split from `FUNCTION_CONSTRUCT_FUNCTION` so both host
/// answers stay plain `Int`s and the guest never re-splits the parameter text.
pub const FOREIGN_ARITY_FUNCTION: &str = "compat_eval::foreign_arity";
/// The receiver the current foreign-body entry was called with. Called once
/// per body fragment entry, so `this` is the call site's receiver.
pub const FOREIGN_RECEIVER_FUNCTION: &str = "compat_eval::foreign_receiver";
/// The packed argument Array the current foreign-body entry was called with.
pub const FOREIGN_ARGS_FUNCTION: &str = "compat_eval::foreign_args";
/// Re-enters one foreign body fragment with the receiver and the packed
/// actuals the realm dispatch received, and answers the fragment's completion
/// record (the exact throw payload crosses unchanged).
pub const CALL_FOREIGN_FUNCTION: &str = "compat_eval::call_foreign";
/// Catalog-only marker naming the formals of the one `Function` body about to
/// be compiled. Like the pinned layouts it rides in a host-function
/// description because that is a `&'static` source plugin's only per-compile
/// input.
pub const FUNCTION_BODY_MANIFEST_FUNCTION: &str = "compat_eval::function_body_manifest";
/// The wrapper function name every `Function` body source is compiled under.
/// The fragment lowering refuses anything but exactly one declaration of this
/// name, so a params/body text that escapes its own wrapper cannot add code.
pub const FUNCTION_BODY_WRAPPER: &str = "__compat_es5_function_body";
/// First frontend-owned code of a `Function`-made function node. The range
/// sits above both the source domain (`0..=255`) and every private intrinsic
/// code (`>= 257`) and stays inside the 1024-aligned host of no intrinsic.
pub const FOREIGN_CODE_BASE: i64 = 1024;
pub const FOREIGN_CODE_LIMIT: i64 = 1024 + 256;
/// Enclosing-realm permanent-root layout handoff. The enclosing program calls
/// it once at script entry, right before user code can reach `eval`/`load`, so
/// a fragment compile can pin every permanent-frame index to the realm the
/// fragment actually runs on.
pub const BIND_ROOT_LAYOUT_FUNCTION: &str = "compat_eval::bind_root_layout";
/// Catalog-only marker: carries the enclosing realm's permanent-root layout to
/// the one fragment compile the eval/load host starts. Never imported or
/// called; the catalog is a `&'static` source plugin's only per-compile input.
pub const ROOT_LAYOUT_MANIFEST_FUNCTION: &str = "compat_eval::eval_root_layout_manifest";
/// Catalog-only marker: carries the enclosing realm's global-environment
/// layout to the one fragment compile the eval host starts. It is never
/// imported, never installed, and never called; it exists because a
/// `&'static` source plugin's only per-compile input is the host catalog.
pub const GLOBALS_MANIFEST_FUNCTION: &str = "compat_eval::eval_globals_manifest";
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

fn load_file_schema() -> HostFunctionSchema {
    HostFunctionSchema::with_return(
        LOAD_FILE_FUNCTION,
        vec![HostParamSchema::value("path", HostTypeSchema::String)],
        HostTypeSchema::Unknown,
    )
    .with_description("Reads a JavaScript file and runs it on the current VM realm")
}

fn realm_carrier_schema() -> HostFunctionSchema {
    HostFunctionSchema::with_return(REALM_CARRIER_FUNCTION, Vec::new(), HostTypeSchema::Unknown)
        .with_description("Carrier record of the enclosing realm")
}

fn realm_globals_schema() -> HostFunctionSchema {
    HostFunctionSchema::with_return(REALM_GLOBALS_FUNCTION, Vec::new(), HostTypeSchema::Int)
        .with_description("Packed global-environment handle of the enclosing realm")
}

fn bind_globals_schema() -> HostFunctionSchema {
    HostFunctionSchema::with_return(
        BIND_GLOBALS_FUNCTION,
        vec![
            HostParamSchema::value("environment", HostTypeSchema::Int),
            HostParamSchema::value("layout", HostTypeSchema::String),
        ],
        HostTypeSchema::Null,
    )
    .with_description("Publishes the realm global-environment handle and its name layout")
}

/// The enclosing realm's global environment, pinned for one eval fragment.
///
/// `count` is the enclosing program's environment entry count (the value the
/// realm's own `__compat_es5_global_env_*` helpers assert against), and
/// `entries` maps a script-global name to its entry index. The fragment's
/// lowering emits exactly those entries and no allocation, so a read or a
/// write lands in the enclosing program's environment node.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PinnedGlobals {
    pub count: i64,
    pub entries: BTreeMap<String, i64>,
}

impl PinnedGlobals {
    /// `count|name=entry|name=entry`. Names are JS identifiers, which can
    /// hold neither `|` nor `=`, so the encoding is unambiguous and
    /// round-trips exactly.
    pub fn encode(&self) -> String {
        let mut text = self.count.to_string();
        for (name, entry) in &self.entries {
            text.push('|');
            text.push_str(name);
            text.push('=');
            text.push_str(&entry.to_string());
        }
        text
    }

    pub fn decode(text: &str) -> Option<Self> {
        let mut parts = text.split('|');
        let count = parts.next()?.parse::<i64>().ok()?;
        let mut entries = BTreeMap::new();
        for part in parts {
            let (name, entry) = part.split_once('=')?;
            if name.is_empty() || entries.insert(name.to_owned(), entry.parse::<i64>().ok()?).is_some() {
                return None;
            }
        }
        Some(Self { count, entries })
    }
}

/// The enclosing realm's permanent-root layout, pinned for one fragment
/// compile.
///
/// Every index is the exact value the enclosing program's intrinsic bootstrap
/// used for that root entry, and `capacity` is the capacity the frame was
/// created with. A fragment emits no bootstrap of its own, so its reads must
/// land on the realm's actual entries; deriving them from the fragment's own
/// demand set points at the neighbouring entry and trips the root-kind assert.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RootLayout {
    pub capacity: i64,
    pub entries: BTreeMap<String, i64>,
}

impl RootLayout {
    /// `capacity|name=index|name=index`. Slot names are fixed ASCII keys, so
    /// the encoding is unambiguous and round-trips exactly.
    pub fn encode(&self) -> String {
        let mut text = self.capacity.to_string();
        for (name, index) in &self.entries {
            text.push('|');
            text.push_str(name);
            text.push('=');
            text.push_str(&index.to_string());
        }
        text
    }

    pub fn decode(text: &str) -> Option<Self> {
        let mut parts = text.split('|');
        let capacity = parts.next()?.parse::<i64>().ok()?;
        let mut entries = BTreeMap::new();
        for part in parts {
            let (name, index) = part.split_once('=')?;
            if name.is_empty()
                || entries
                    .insert(name.to_owned(), index.parse::<i64>().ok()?)
                    .is_some()
            {
                return None;
            }
        }
        Some(Self { capacity, entries })
    }
}

fn bind_root_layout_schema() -> HostFunctionSchema {
    HostFunctionSchema::with_return(
        BIND_ROOT_LAYOUT_FUNCTION,
        vec![HostParamSchema::value("layout", HostTypeSchema::String)],
        HostTypeSchema::Null,
    )
    .with_description("Publishes the enclosing realm permanent-root layout")
}

/// One `Function` body's formal parameter names, carried to the one fragment
/// compile that lowers that body.
///
/// The names are what the body fragment declares as its own locals and seeds
/// from `compat_eval::foreign_args`, and `arity` is what the construction site
/// writes into the function node's `FUNCTION_LENGTH` cell. They are computed
/// once, in the host, from the comma-split parameter text, so the guest never
/// needs a second split.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FunctionBodyManifest {
    pub arity: i64,
    pub params: Vec<String>,
}

impl FunctionBodyManifest {
    /// `arity|param|param`. A parameter name is a JS identifier and can hold
    /// neither `|` nor `=`, so the encoding is unambiguous.
    pub fn encode(&self) -> String {
        let mut text = self.arity.to_string();
        for param in &self.params {
            text.push('|');
            text.push_str(param);
        }
        text
    }

    pub fn decode(text: &str) -> Option<Self> {
        let mut parts = text.split('|');
        let arity = parts.next()?.parse::<i64>().ok()?;
        let params: Vec<String> = parts.map(str::to_owned).collect();
        if arity != params.len() as i64 {
            return None;
        }
        Some(Self { arity, params })
    }
}

/// One `Function`-made function's call target: the appended body fragment's
/// synthetic entry plus the arity the node's `FUNCTION_LENGTH` carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForeignFunction {
    pub prototype_id: u32,
    pub arity: i64,
}

fn bind_realm_schema() -> HostFunctionSchema {
    HostFunctionSchema::with_return(
        BIND_REALM_FUNCTION,
        vec![HostParamSchema::value("carrier", HostTypeSchema::Unknown)],
        HostTypeSchema::Null,
    )
    .with_description("Records the enclosing realm carrier for later eval fragments")
}

/// Per-VM eval realm binding captured by `bind_realm`/`bind_globals`: the
/// enclosing realm's `__CompatRefCarrier` record (a guest map sharing one
/// dispatcher/backing) and, when the enclosing program published one, its
/// shared global environment.
#[derive(Clone, Debug, Default)]
pub struct EvalRealmBinding {
    carrier: Option<Value>,
    /// Packed guest reference of the enclosing program's environment node.
    environment: Option<i64>,
    globals: Option<PinnedGlobals>,
    /// Permanent-root layout of the enclosing program's intrinsic frame.
    roots: Option<RootLayout>,
    /// `Function`-made functions of this realm, keyed by the id in the node's
    /// code cell (`FOREIGN_CODE_BASE + id`). One entry per construction, so two
    /// `Function(…)` calls never share a target.
    foreign: BTreeMap<i64, ForeignFunction>,
    /// The id the next construction will take. Ids are never reused, so a
    /// stale node can only miss the table, never address a newer body.
    next_foreign: i64,
    /// Receiver and packed actuals of the body fragment entry currently
    /// running. Set by `call_foreign` right before the re-entry and restored
    /// after it, so nested calls keep the outer values.
    pending_receiver: Option<Value>,
    pending_args: Option<Value>,
}

impl EvalRealmBinding {
    pub fn carrier(&self) -> Option<Value> {
        self.carrier.clone()
    }

    pub fn globals(&self) -> Option<&PinnedGlobals> {
        self.globals.as_ref()
    }

    pub fn roots(&self) -> Option<&RootLayout> {
        self.roots.as_ref()
    }

    fn foreign(&self, id: i64) -> Option<&ForeignFunction> {
        self.foreign.get(&id)
    }

    /// Record one new body fragment and answer its fresh id.
    fn add_foreign(&mut self, prototype_id: u32, arity: i64) -> i64 {
        let id = self.next_foreign;
        self.next_foreign += 1;
        self.foreign.insert(id, ForeignFunction { prototype_id, arity });
        id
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

fn load_file_descriptor() -> HostFunctionDescriptor {
    let schema = load_file_schema();
    let effects = guest_resource_effects(&schema);
    HostFunctionDescriptor {
        schema,
        binding: HostBindingDescriptor {
            kind: HostBindingKind::Static,
        },
        adapter: HostAdapterDescriptor::Static(load_file),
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

fn realm_globals_descriptor() -> HostFunctionDescriptor {
    let schema = realm_globals_schema();
    let effects = guest_resource_effects(&schema);
    HostFunctionDescriptor {
        schema,
        binding: HostBindingDescriptor {
            kind: HostBindingKind::Static,
        },
        adapter: HostAdapterDescriptor::Static(realm_globals),
        effects,
        resource_types: Vec::new(),
    }
}

fn bind_globals_descriptor() -> HostFunctionDescriptor {
    let schema = bind_globals_schema();
    let effects = guest_resource_effects(&schema);
    HostFunctionDescriptor {
        schema,
        binding: HostBindingDescriptor {
            kind: HostBindingKind::Static,
        },
        adapter: HostAdapterDescriptor::Static(bind_globals),
        effects,
        resource_types: Vec::new(),
    }
}

fn bind_root_layout_descriptor() -> HostFunctionDescriptor {
    let schema = bind_root_layout_schema();
    let effects = guest_resource_effects(&schema);
    HostFunctionDescriptor {
        schema,
        binding: HostBindingDescriptor {
            kind: HostBindingKind::Static,
        },
        adapter: HostAdapterDescriptor::Static(bind_root_layout),
        effects,
        resource_types: Vec::new(),
    }
}

fn function_construct_schema() -> HostFunctionSchema {
    HostFunctionSchema::with_return(
        FUNCTION_CONSTRUCT_FUNCTION,
        vec![
            HostParamSchema::value(
                "params",
                HostTypeSchema::Array(Box::new(HostTypeSchema::String)),
            ),
            HostParamSchema::value("body", HostTypeSchema::String),
        ],
        HostTypeSchema::Int,
    )
    .with_description("Compiles one Function(...) body as a fragment of the running realm")
}

fn foreign_arity_schema() -> HostFunctionSchema {
    HostFunctionSchema::with_return(
        FOREIGN_ARITY_FUNCTION,
        vec![HostParamSchema::value("id", HostTypeSchema::Int)],
        HostTypeSchema::Int,
    )
    .with_description("Arity of one constructed foreign function")
}

fn foreign_receiver_schema() -> HostFunctionSchema {
    HostFunctionSchema::with_return(FOREIGN_RECEIVER_FUNCTION, Vec::new(), HostTypeSchema::Unknown)
        .with_description("Receiver of the foreign function body currently running")
}

fn foreign_args_schema() -> HostFunctionSchema {
    HostFunctionSchema::with_return(FOREIGN_ARGS_FUNCTION, Vec::new(), HostTypeSchema::Unknown)
        .with_description("Packed actuals of the foreign function body currently running")
}

fn call_foreign_schema() -> HostFunctionSchema {
    HostFunctionSchema::with_return(
        CALL_FOREIGN_FUNCTION,
        vec![
            HostParamSchema::value("code", HostTypeSchema::Int),
            HostParamSchema::value("receiver", HostTypeSchema::Unknown),
            HostParamSchema::value("args", HostTypeSchema::Unknown),
        ],
        HostTypeSchema::Unknown,
    )
    .with_description("Runs one Function-made function on the current VM realm")
}

fn call_foreign_descriptor() -> HostFunctionDescriptor {
    let schema = call_foreign_schema();
    let effects = guest_resource_effects(&schema);
    HostFunctionDescriptor {
        schema,
        binding: HostBindingDescriptor {
            kind: HostBindingKind::Static,
        },
        adapter: HostAdapterDescriptor::Static(call_foreign),
        effects,
        resource_types: Vec::new(),
    }
}

fn function_construct_descriptor() -> HostFunctionDescriptor {
    let schema = function_construct_schema();
    let effects = guest_resource_effects(&schema);
    HostFunctionDescriptor {
        schema,
        binding: HostBindingDescriptor {
            kind: HostBindingKind::Static,
        },
        adapter: HostAdapterDescriptor::Static(function_construct),
        effects,
        resource_types: Vec::new(),
    }
}

fn foreign_arity_descriptor() -> HostFunctionDescriptor {
    let schema = foreign_arity_schema();
    let effects = guest_resource_effects(&schema);
    HostFunctionDescriptor {
        schema,
        binding: HostBindingDescriptor {
            kind: HostBindingKind::Static,
        },
        adapter: HostAdapterDescriptor::Static(foreign_arity),
        effects,
        resource_types: Vec::new(),
    }
}

fn foreign_receiver_descriptor() -> HostFunctionDescriptor {
    let schema = foreign_receiver_schema();
    let effects = guest_resource_effects(&schema);
    HostFunctionDescriptor {
        schema,
        binding: HostBindingDescriptor {
            kind: HostBindingKind::Static,
        },
        adapter: HostAdapterDescriptor::Static(foreign_receiver),
        effects,
        resource_types: Vec::new(),
    }
}

fn foreign_args_descriptor() -> HostFunctionDescriptor {
    let schema = foreign_args_schema();
    let effects = guest_resource_effects(&schema);
    HostFunctionDescriptor {
        schema,
        binding: HostBindingDescriptor {
            kind: HostBindingKind::Static,
        },
        adapter: HostAdapterDescriptor::Static(foreign_args),
        effects,
        resource_types: Vec::new(),
    }
}

const EVAL_FUNCTIONS: &[fn() -> HostFunctionDescriptor] = &[
    eval_indirect_descriptor,
    load_file_descriptor,
    realm_carrier_descriptor,
    bind_realm_descriptor,
    realm_globals_descriptor,
    bind_globals_descriptor,
    bind_root_layout_descriptor,
    function_construct_descriptor,
    foreign_arity_descriptor,
    foreign_receiver_descriptor,
    foreign_args_descriptor,
    call_foreign_descriptor,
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

/// Compile options for one eval/load fragment: the fragment plugin plus the
/// host surface the fragment helper layer imports, and — when the enclosing
/// realm published them — the pinned permanent-root layout and the shared
/// global-environment layout, both carried in the one per-compile channel a
/// `&'static` plugin can read (the host catalog).
pub fn fragment_compile_options(
    pinned: Option<&PinnedGlobals>,
) -> Result<CompileSourceFileOptions, vm::HostApiCatalogError> {
    fragment_compile_options_with_layout(pinned, None)
}

/// [`fragment_compile_options`] plus the enclosing realm's permanent-root
/// layout. A fragment emits no intrinsic bootstrap, so every permanent-frame
/// index it reads has to be the one the enclosing program bootstrapped; the
/// layout travels beside the globals manifest through the same catalog.
pub fn fragment_compile_options_with_layout(
    pinned: Option<&PinnedGlobals>,
    roots: Option<&RootLayout>,
) -> Result<CompileSourceFileOptions, vm::HostApiCatalogError> {
    fragment_compile_options_for_body(pinned, roots, None)
}

/// [`fragment_compile_options_with_layout`] plus the formal list of the one
/// `Function` body this compile lowers. The marker tells the fragment plugin
/// to lower the verified wrapper declaration's body as the entry (its formals
/// become the entry's own locals, seeded from the packed actuals the host
/// hands back), and it carries the exact names and arity the construction
/// site counted.
pub fn fragment_compile_options_for_body(
    pinned: Option<&PinnedGlobals>,
    roots: Option<&RootLayout>,
    body: Option<&FunctionBodyManifest>,
) -> Result<CompileSourceFileOptions, vm::HostApiCatalogError> {
    let base = extend_catalog(&crate::runtime::cli::reference_array_cli_effective_catalog());
    if pinned.is_none() && roots.is_none() && body.is_none() {
        return Ok(javascript_es5_fragment_compile_options().with_host_api_catalog(base));
    }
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
    if let Some(roots) = roots {
        builder.function(
            HostFunctionSchema::with_return(
                ROOT_LAYOUT_MANIFEST_FUNCTION,
                Vec::new(),
                HostTypeSchema::Null,
            )
            .with_description(roots.encode()),
        );
    }
    if let Some(body) = body {
        builder.function(
            HostFunctionSchema::with_return(
                FUNCTION_BODY_MANIFEST_FUNCTION,
                Vec::new(),
                HostTypeSchema::Null,
            )
            .with_description(body.encode()),
        );
    }
    if let Some(globals) = pinned {
        builder.function(
            HostFunctionSchema::with_return(
                GLOBALS_MANIFEST_FUNCTION,
                Vec::new(),
                HostTypeSchema::Null,
            )
            .with_description(globals.encode()),
        );
    }
    // The manifests ride in host-function descriptions, which the catalog
    // caps at `MAX_HOST_DESCRIPTION_LEN` (4096 bytes). A realm whose layout
    // outgrows that cap is a guest-visible compile refusal, never a host
    // panic: the caller maps the error to the fragment compile-failure
    // completion.
    Ok(javascript_es5_fragment_compile_options().with_host_api_catalog(Arc::new(
        builder.build()?,
    )))
}

/// Reads the permanent-root layout an enclosing realm handed to a fragment
/// compile. `None` means the fragment was compiled without the realm layout,
/// so its own demand-derived indices are the only ones available.
pub fn root_layout_from_catalog(catalog: &vm::HostApiCatalog) -> Option<RootLayout> {
    let candidates = catalog.functions_named(ROOT_LAYOUT_MANIFEST_FUNCTION);
    let [manifest] = candidates.as_slice() else {
        return None;
    };
    RootLayout::decode(&manifest.description)
}

/// Reads the pinned global layout an enclosing realm handed to a fragment
/// compile. `None` means the enclosing program published no shared global
/// environment, so fragment code sees no enclosing globals at all.
pub fn pinned_globals_from_catalog(catalog: &vm::HostApiCatalog) -> Option<PinnedGlobals> {
    let candidates = catalog.functions_named(GLOBALS_MANIFEST_FUNCTION);
    let [manifest] = candidates.as_slice() else {
        return None;
    };
    PinnedGlobals::decode(&manifest.description)
}

/// Reads the formals a `Function` construction handed to this fragment
/// compile. `None` means the fragment is an ordinary script fragment (`eval`,
/// `load`), never a function body.
pub fn function_body_from_catalog(catalog: &vm::HostApiCatalog) -> Option<FunctionBodyManifest> {
    let candidates = catalog.functions_named(FUNCTION_BODY_MANIFEST_FUNCTION);
    let [manifest] = candidates.as_slice() else {
        return None;
    };
    FunctionBodyManifest::decode(&manifest.description)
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
    // The enclosing program published its shared global environment (when it
    // has one) before running, so this compile is pinned to that exact
    // layout: the fragment reads and writes the enclosing realm's own
    // environment entries and allocates nothing.
    let pinned = vm
        .host_context()
        .module_state::<EvalRealmBinding>()
        .and_then(EvalRealmBinding::globals)
        .cloned();
    let roots = vm
        .host_context()
        .module_state::<EvalRealmBinding>()
        .and_then(EvalRealmBinding::roots)
        .cloned();
    let Ok(options) = fragment_compile_options_with_layout(pinned.as_ref(), roots.as_ref()) else {
        // A pinned layout too large for the catalog is a compile refusal, the
        // same guest-visible completion as an unparseable fragment.
        return Ok(CallOutcome::Return(CallReturn::one(
            compile_failure_record(),
        )));
    };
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

/// The OS text the pin prints for a failed open/read.
///
/// `io::Error`'s `Display` for an OS error is `"{strerror} (os error {n})"`;
/// the pin carries the strerror text alone. The suffix is stripped exactly
/// (no locale or `libc` dependency), and a non-OS error — `read_to_string`'s
/// `InvalidData` for invalid UTF-8 — has no suffix and passes through.
fn os_message(error: &std::io::Error) -> String {
    let text = error.to_string();
    match error.raw_os_error() {
        Some(code) => {
            let suffix = format!(" (os error {code})");
            match text.strip_suffix(&suffix) {
                Some(message) => message.to_owned(),
                None => text,
            }
        }
        None => text,
    }
}

/// `"<path>: <message>"`, or the bare message for an empty path (the pin
/// prints no `": "` separator then). The path text is used verbatim, newlines
/// and all, exactly as the pin renders a function's source text.
fn fatal_text(path: &str, message: &str) -> String {
    if path.is_empty() {
        message.to_owned()
    } else {
        format!("{path}: {message}")
    }
}

/// One process-fatal `load` refusal. The sentinel is matched by the route's
/// run loop before it renders anything, so the text reaches stderr unadorned.
fn fatal(path: &str, message: &str) -> vm::VmError {
    vm::VmError::HostError(format!("{LOAD_FATAL_MARK}{}", fatal_text(path, message)))
}

/// One-based `(line, column)` of the character at `byte`.
fn position_of(text: &str, byte: usize) -> (usize, usize) {
    let limit = byte.min(text.len());
    let mut line = 1usize;
    let mut column = 1usize;
    for (offset, character) in text.char_indices() {
        if offset >= limit {
            break;
        }
        if character == '\n' {
            line += 1;
            column = 1;
        } else {
            column += 1;
        }
    }
    (line, column)
}

/// U+FEFF is whitespace to the locked SWC lexer but an error to the pin, at
/// the character's own position. The check lives in the host and runs before
/// the fragment compile, so a BOM'd file never becomes a fragment.
fn reject_bom(path: &str, text: &str) -> Result<(), vm::VmError> {
    let Some(byte) = text.find('\u{feff}') else {
        return Ok(());
    };
    let (line, column) = position_of(text, byte);
    Err(fatal(
        path,
        &format!("SyntaxError: unexpected character at {path}:{line}:{column}"),
    ))
}

/// The compile refusal the pin reports for a file that does not parse. The
/// wording is this frontend's: the message class, the path and a position are
/// pinned shape, the diagnostic text is SWC's.
fn compile_message(path: &str, text: &str, error: &vm::SourcePathError) -> String {
    let parsed = match error {
        vm::SourcePathError::Source(error) => Some(error),
        vm::SourcePathError::SourceWithMap { error, .. } => Some(error),
        _ => None,
    };
    let (message, position) = match parsed {
        Some(vm::SourceError::Parse(parse)) => {
            let position = parse
                .span
                .filter(|span| span.lo <= text.len())
                .map(|span| position_of(text, span.lo))
                .unwrap_or((parse.line, 1));
            (parse.message.clone(), position)
        }
        Some(error) => (error.to_string(), (1, 1)),
        None => (error.to_string(), (1, 1)),
    };
    let message = message.replace(['\n', '\r'], " ");
    format!("SyntaxError: {message} at {path}:{}:{}", position.0, position.1)
}

/// `compat_eval::load_file`: read the path at the process cwd, compile the
/// file as a fragment of the running program and run it on the enclosing
/// realm. Success always answers `undefined` through the realm's completion
/// record; a throw inside the file passes through as the exact thrown value;
/// open/read refusal, a U+FEFF in the file and a compile/append refusal are
/// process-fatal (the pin exits 1 and nothing further runs).
fn load_file(vm: &mut Vm, args: &[Value]) -> VmResult<CallOutcome> {
    let Some(path) = args.first().and_then(|value| match value {
        Value::String(text) => Some(text.clone()),
        _ => None,
    }) else {
        return Err(vm::VmError::HostError(
            "compat_eval::load_file requires one string actual".to_owned(),
        ));
    };
    let path = path.as_str();
    let text = std::fs::read_to_string(path).map_err(|error| fatal(path, &os_message(&error)))?;
    reject_bom(&path, &text)?;
    let pinned = vm
        .host_context()
        .module_state::<EvalRealmBinding>()
        .and_then(EvalRealmBinding::globals)
        .cloned();
    let roots = vm
        .host_context()
        .module_state::<EvalRealmBinding>()
        .and_then(EvalRealmBinding::roots)
        .cloned();
    let options = fragment_compile_options_with_layout(pinned.as_ref(), roots.as_ref())
        .map_err(|_| fatal(&path, "global layout exceeds the catalog description cap"))?;
    let entry = vm
        .append_source_fragment(
            &text,
            javascript_es5_fragment_flavor(),
            &options,
            Some(path),
        )
        .map_err(|error| match error {
            FragmentError::Compile(error) => fatal(&path, &compile_message(&path, &text, &error)),
            FragmentError::Append(error) => {
                fatal(&path, &format!("fragment append refused: {error}"))
            }
            FragmentError::Frame(error) => error,
        })?;
    let value = vm.call_fragment_entry(entry.prototype_id, &[])?;
    Ok(CallOutcome::Return(CallReturn::one(completion_of(value))))
}

fn realm_carrier(vm: &mut Vm, _args: &[Value]) -> VmResult<CallOutcome> {
    let carrier = {
        let context = vm.host_context();
        context
            .module_state::<EvalRealmBinding>()
            .and_then(|binding| binding.carrier())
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
    let mut binding = vm
        .host_context()
        .module_state::<EvalRealmBinding>()
        .cloned()
        .unwrap_or_default();
    binding.carrier = Some(carrier);
    vm.host_context().set_module_state(binding);
    Ok(CallOutcome::Return(CallReturn::one(Value::Null)))
}

/// The enclosing realm's packed global-environment handle.
///
/// A fragment uses it as the environment operand of the realm's
/// `__compat_es5_global_env_*` helpers, so its reads and writes land in the
/// enclosing program's environment node instead of a second one. `0` means
/// the enclosing program published no environment, and a fragment only ever
/// imports this name when it was compiled against a pinned layout.
fn realm_globals(vm: &mut Vm, _args: &[Value]) -> VmResult<CallOutcome> {
    let environment = {
        let context = vm.host_context();
        context
            .module_state::<EvalRealmBinding>()
            .and_then(|binding| binding.environment)
    };
    Ok(CallOutcome::Return(CallReturn::one(Value::Int(
        environment.unwrap_or(0),
    ))))
}

/// Publishes the enclosing program's environment handle and entry layout.
///
/// The enclosing script calls this once, right after it creates the
/// environment node, so a later eval fragment can be pinned to that exact
/// node and layout without a second environment or a shifted entry index.
fn bind_globals(vm: &mut Vm, args: &[Value]) -> VmResult<CallOutcome> {
    let environment = args.first().and_then(|value| match value {
        Value::Int(handle) => Some(*handle),
        _ => None,
    });
    let layout = args.get(1).and_then(|value| match value {
        Value::String(text) => Some(text.clone()),
        _ => None,
    });
    let (Some(environment), Some(layout)) = (environment, layout) else {
        return Err(vm::VmError::HostError(
            "compat_eval::bind_globals requires the environment handle and its name layout"
                .to_owned(),
        ));
    };
    let Some(globals) = PinnedGlobals::decode(&layout) else {
        return Err(vm::VmError::HostError(
            "compat_eval::bind_globals received a malformed global name layout".to_owned(),
        ));
    };
    let mut binding = vm
        .host_context()
        .module_state::<EvalRealmBinding>()
        .cloned()
        .unwrap_or_default();
    binding.environment = Some(environment);
    binding.globals = Some(globals);
    vm.host_context().set_module_state(binding);
    Ok(CallOutcome::Return(CallReturn::one(Value::Null)))
}

/// Publishes the enclosing program's permanent-root layout.
///
/// The enclosing script calls this once before user code can reach
/// `eval`/`load`: the fragment emits no intrinsic bootstrap, so every
/// permanent-frame index it reads must be the realm's actual entry, and the
/// layout is a compile-time fact of the enclosing program, not a state a
/// fragment can derive from its own demand set.
fn bind_root_layout(vm: &mut Vm, args: &[Value]) -> VmResult<CallOutcome> {
    let layout = args.first().and_then(|value| match value {
        Value::String(text) => Some(text.clone()),
        _ => None,
    });
    let Some(layout) = layout else {
        return Err(vm::VmError::HostError(
            "compat_eval::bind_root_layout requires the layout text".to_owned(),
        ));
    };
    let Some(roots) = RootLayout::decode(&layout) else {
        return Err(vm::VmError::HostError(
            "compat_eval::bind_root_layout received a malformed root layout".to_owned(),
        ));
    };
    let mut binding = vm
        .host_context()
        .module_state::<EvalRealmBinding>()
        .cloned()
        .unwrap_or_default();
    binding.roots = Some(roots);
    vm.host_context().set_module_state(binding);
    Ok(CallOutcome::Return(CallReturn::one(Value::Null)))
}

/// The comma split of the pinned `Function` parameter text: each part is
/// trimmed and an empty part is dropped, so `Function("a,b","…").length` is
/// 2 and `Function("","…")` has no formals at all.
fn split_params(params: &str) -> Vec<String> {
    params
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

/// One `Function(…)` construction result: the foreign id (`-1` = refused).
fn string_actual(args: &[Value], index: usize, what: &str) -> vm::VmResult<String> {
    args.get(index)
        .and_then(|value| match value {
            Value::String(text) => Some(text.to_string()),
            _ => None,
        })
        .ok_or_else(|| {
            vm::VmError::HostError(format!(
                "compat_eval::function_construct requires a string {what} actual"
            ))
        })
}

/// `compat_eval::function_construct`: compile one `Function` body as an
/// appended fragment of the running realm.
///
/// The guest converts every actual with the realm's managed ToString in
/// pinned left-to-right order, splits the list at the last element (the body)
/// and hands the parameter texts over as one String Array. The host joins
/// them with `,`, then splits/trims/drops-empty exactly like the pin, so a
/// comma *inside* one actual's text still creates a formal — the same list
/// the pin's join-then-split produces. The body is compiled as a *function
/// body* under a wrapper whose parameter list is that formal list, and the
/// catalog marker names those formals so the fragment lowering can declare
/// them and seed them from `compat_eval::foreign_args`.
///
/// A compile or append refusal answers `-1` — a construction-time
/// `SyntaxError` for the guest, never a fatal run — because a `Function` body
/// is source text the guest supplied, exactly like `eval` source.
fn function_construct(vm: &mut Vm, args: &[Value]) -> VmResult<CallOutcome> {
    let params_text = args
        .first()
        .and_then(|value| match value {
            Value::Array(items) => items
                .iter()
                .map(|item| match item {
                    Value::String(text) => Some(text.to_string()),
                    _ => None,
                })
                .collect::<Option<Vec<String>>>(),
            _ => None,
        })
        .ok_or_else(|| {
            vm::VmError::HostError(
                "compat_eval::function_construct requires the parameter text array".to_owned(),
            )
        })?;
    let body = string_actual(args, 1, "body")?;
    let formals = split_params(&params_text.join(","));
    let manifest = FunctionBodyManifest {
        arity: formals.len() as i64,
        params: formals.clone(),
    };
    let source = format!(
        "function {FUNCTION_BODY_WRAPPER}({}) {{\n{}\n}}",
        formals.join(", "),
        body
    );
    let binding = vm
        .host_context()
        .module_state::<EvalRealmBinding>()
        .cloned()
        .unwrap_or_default();
    let refused = || Ok(CallOutcome::Return(CallReturn::one(Value::Int(-1))));
    let Ok(options) = fragment_compile_options_for_body(
        binding.globals(),
        binding.roots(),
        Some(&manifest),
    ) else {
        return refused();
    };
    let entry = match vm.append_source_fragment(
        &source,
        javascript_es5_fragment_flavor(),
        &options,
        Some("Function"),
    ) {
        Ok(entry) => entry,
        Err(FragmentError::Compile(_)) | Err(FragmentError::Append(_)) => return refused(),
        Err(FragmentError::Frame(error)) => return Err(error),
    };
    let mut binding = vm
        .host_context()
        .module_state::<EvalRealmBinding>()
        .cloned()
        .unwrap_or_default();
    let id = binding.add_foreign(entry.prototype_id, manifest.arity);
    vm.host_context().set_module_state(binding);
    Ok(CallOutcome::Return(CallReturn::one(Value::Int(id))))
}

/// `compat_eval::foreign_arity`: the arity the construction counted. It is
/// answered from the table rather than carried in the node, so the node's
/// `FUNCTION_LENGTH` and `length` row can never disagree with the formals the
/// body fragment actually declares.
fn foreign_arity(vm: &mut Vm, args: &[Value]) -> VmResult<CallOutcome> {
    let id = args.first().and_then(|value| match value {
        Value::Int(id) => Some(*id),
        _ => None,
    });
    let Some(id) = id else {
        return Err(vm::VmError::HostError(
            "compat_eval::foreign_arity requires the foreign id".to_owned(),
        ));
    };
    let arity = {
        let context = vm.host_context();
        context
            .module_state::<EvalRealmBinding>()
            .and_then(|binding| binding.foreign(id))
            .map(|entry| entry.arity)
    };
    let Some(arity) = arity else {
        return Err(vm::VmError::HostError(format!(
            "compat_eval::foreign_arity received an unknown foreign id: {id}"
        )));
    };
    Ok(CallOutcome::Return(CallReturn::one(Value::Int(arity))))
}

/// `compat_eval::foreign_receiver`: the receiver of the body entry that is
/// running right now.
fn foreign_receiver(vm: &mut Vm, _args: &[Value]) -> VmResult<CallOutcome> {
    let receiver = {
        let context = vm.host_context();
        context
            .module_state::<EvalRealmBinding>()
            .and_then(|binding| binding.pending_receiver.clone())
    };
    // Outside a body the answer is the realm `undefined` value: the
    // construction adapter emits one registered call site for this name (the
    // appended body fragment resolves its import through it) and never reads
    // the value.
    Ok(CallOutcome::Return(CallReturn::one(
        receiver.unwrap_or_else(undefined_record),
    )))
}

/// `compat_eval::foreign_args`: the packed actuals of the body entry that is
/// running right now. It is the realm's own Array, so an index read or a
/// `length` read uses the ordinary Array machinery.
fn foreign_args(vm: &mut Vm, _args: &[Value]) -> VmResult<CallOutcome> {
    let args = {
        let context = vm.host_context();
        context
            .module_state::<EvalRealmBinding>()
            .and_then(|binding| binding.pending_args.clone())
    };
    // Same registry-binding call site as `foreign_receiver`; outside a body
    // the answer is an empty Array so the declared Array return type holds.
    Ok(CallOutcome::Return(CallReturn::one(
        args.unwrap_or_else(|| Value::Array(Arc::new(Vec::new())).into()),
    )))
}

/// `compat_eval::call_foreign`: run one `Function`-made function.
///
/// The realm's dispatch reached a node whose code is `FOREIGN_CODE_BASE + id`
/// and hands over the receiver and the packed actuals it received. The body
/// fragment entry is zero-argument (each JS call nests one fragment entry), so
/// the receiver and the actuals travel through module state and the fragment
/// reads them back with `foreign_receiver`/`foreign_args`. The answer is the
/// fragment's completion record, exactly like `eval_indirect`: a throw keeps
/// its payload identity, and a normal or returning body hands back its value.
fn call_foreign(vm: &mut Vm, args: &[Value]) -> VmResult<CallOutcome> {
    let code = args.first().and_then(|value| match value {
        Value::Int(code) => Some(*code),
        _ => None,
    });
    let Some(code) = code else {
        return Err(vm::VmError::HostError(
            "compat_eval::call_foreign requires the callee code".to_owned(),
        ));
    };
    let id = code - FOREIGN_CODE_BASE;
    if !(0..FOREIGN_CODE_LIMIT - FOREIGN_CODE_BASE).contains(&id) {
        return Err(vm::VmError::HostError(format!(
            "compat_eval::call_foreign received a code outside the foreign range: {code}"
        )));
    }
    let receiver = args.get(1).cloned().unwrap_or_else(undefined_record);
    let actuals = args.get(2).cloned().unwrap_or_else(undefined_record);
    let (prototype_id, previous_receiver, previous_args) = {
        let context = vm.host_context();
        let Some(binding) = context.module_state::<EvalRealmBinding>() else {
            return Err(vm::VmError::HostError(
                "compat_eval::call_foreign without a bound realm".to_owned(),
            ));
        };
        let Some(entry) = binding.foreign(id) else {
            return Err(vm::VmError::HostError(format!(
                "compat_eval::call_foreign received an unknown foreign id: {id}"
            )));
        };
        (
            entry.prototype_id,
            binding.pending_receiver.clone(),
            binding.pending_args.clone(),
        )
    };
    {
        let mut binding = vm
            .host_context()
            .module_state::<EvalRealmBinding>()
            .cloned()
            .unwrap_or_default();
        binding.pending_receiver = Some(receiver);
        binding.pending_args = Some(actuals);
        vm.host_context().set_module_state(binding);
    }
    let result = vm.call_fragment_entry(prototype_id, &[]);
    {
        // Restore the outer call's values before anything else runs: a nested
        // call returns here and the outer body keeps its own receiver/args.
        let mut binding = vm
            .host_context()
            .module_state::<EvalRealmBinding>()
            .cloned()
            .unwrap_or_default();
        binding.pending_receiver = previous_receiver;
        binding.pending_args = previous_args;
        vm.host_context().set_module_state(binding);
    }
    let value = result?;
    Ok(CallOutcome::Return(CallReturn::one(completion_of(value))))
}

/// Install the eval realm binding consumed by `realm_carrier`.
///
/// The guest adapter refreshes it with `bind_realm` before each eval call so
/// a VM that hosts more than one realm never reads a stale carrier.
pub fn install_eval_realm(machine: &mut Vm, carrier: Value) {
    let mut binding = machine
        .host_context()
        .module_state::<EvalRealmBinding>()
        .cloned()
        .unwrap_or_default();
    binding.carrier = Some(carrier);
    machine.host_context().set_module_state(binding);
}
