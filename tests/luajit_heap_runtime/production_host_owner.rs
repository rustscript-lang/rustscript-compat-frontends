//! Runtime owner acceptance using real Core bytecode, without the future planner.

use super::heap::{GuestClass, HeapLimits, LuaHeap};
use super::host_owner::{Collection, catalog, install, register, snapshot, table_identity};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use vm::bytecode::HostImport;
use vm::{
    BuiltinFunction, CallOutcome, CallReturn, HostApiBuilder, HostApiCatalog, HostFunctionRegistry,
    HostFunctionSchema, HostImportSchema, HostOwnedFunction, HostParamSchema, HostTypeSchema,
    OpCode, OwnedHostCall, Program, Value, ValueType, Vm, VmError,
};

const NAMES: [&str; 21] = [
    "lua_internal::new_table",
    "lua_internal::set_edge",
    "lua_internal::set_metatable",
    "lua_internal::collect",
    "lua_internal::raw_len",
    "lua_internal::return_scalar",
    "lua_internal::raw_get_object",
    "lua_internal::next_is_empty",
    "lua_internal::alloc_userdata_local",
    "lua_internal::set_number_userdata",
    "lua_internal::userdata_rawequal_number",
    "lua_internal::install_userdata_gc",
    "lua_internal::alloc_finalizable_userdata_local",
    "lua_internal::collect_pending_finalizers",
    "lua_internal::finish_finalizer_handoff",
    "lua_internal::issue_rooted_finalizer",
    "lua_internal::complete_rooted_finalizer",
    "lua_internal::retire_rooted_finalizer",
    "lua_internal::get_rooted_finalizer_metatable",
    "lua_internal::count",
    "lua_internal::read_number",
];
const NEW_TABLE: u16 = 0;
const EDGE: u16 = 1;
const METATABLE: u16 = 2;
const COLLECT: u16 = 3;
const LEN: u16 = 4;
const RETURN: u16 = 5;
const RAW_GET: u16 = 6;
const NEXT_IS_EMPTY: u16 = 7;
const ALLOC_USERDATA: u16 = 8;
const STORE_USERDATA: u16 = 9;
const EQUAL_USERDATA: u16 = 10;
const INSTALL_GC: u16 = 11;
const ALLOC_FINALIZABLE: u16 = 12;
const COLLECT_PENDING: u16 = 13;
const FINISH_HANDOFF: u16 = 14;
const ISSUE_ROOTED: u16 = 15;
const COMPLETE_ROOTED: u16 = 16;
const RETIRE_ROOTED: u16 = 17;
const GET_ROOTED_METATABLE: u16 = 18;
const COUNT: u16 = 19;
const READ_NUMBER: u16 = 20;
const ARITIES: [u8; 21] = [
    0, 3, 2, 1, 1, 1, 2, 1, 1, 3, 3, 3, 1, 1, 1, 1, 2, 1, 1, 0, 2,
];

fn manifest() -> HostApiCatalog {
    use HostTypeSchema::{Bool, Bytes, Callable, Float, Null, Unknown};
    let mut builder = HostApiBuilder::new();
    builder.resource(vm::ResourceTypeSchema::new(
        vm::ResourceTypeKey::new("lua.table").unwrap(),
        "Lua table",
    ));
    builder.resource(vm::ResourceTypeSchema::new(
        vm::ResourceTypeKey::new("lua.userdata").unwrap(),
        "Lua userdata",
    ));
    for (i, (params, result)) in [
        (&[][..], Unknown),
        (&["from", "key", "to"][..], Unknown),
        (&["owner", "metatable"][..], Unknown),
        (&["roots"][..], Float),
        (&["value"][..], Float),
        (&["value"][..], Unknown),
        (&["owner", "key"][..], Unknown),
        (&["owner"][..], Bool),
    ]
    .into_iter()
    .enumerate()
    {
        builder.function(HostFunctionSchema::with_return(
            NAMES[i],
            params
                .iter()
                .map(|name| HostParamSchema::value(*name, Unknown))
                .collect(),
            result,
        ));
    }
    for (index, params, result) in [
        (ALLOC_USERDATA, &[("id", Float)][..], Null),
        (
            STORE_USERDATA,
            &[("table", Unknown), ("key", Float), ("id", Float)][..],
            Null,
        ),
        (
            EQUAL_USERDATA,
            &[("table", Unknown), ("key", Float), ("id", Float)][..],
            Bool,
        ),
        (
            INSTALL_GC,
            &[
                ("id", Float),
                ("metatable", Unknown),
                (
                    "finalizer",
                    Callable {
                        params: vec![Float],
                        result: Box::new(Bytes),
                    },
                ),
            ][..],
            Null,
        ),
        (ALLOC_FINALIZABLE, &[("id", Float)][..], Null),
        (COLLECT_PENDING, &[("id", Float)][..], Float),
        (FINISH_HANDOFF, &[("id", Float)][..], Null),
        (
            ISSUE_ROOTED,
            &[("id", Float)][..],
            Callable {
                params: vec![Float],
                result: Box::new(Bytes),
            },
        ),
        (
            COMPLETE_ROOTED,
            &[("id", Float), ("result", Bytes)][..],
            Null,
        ),
        (RETIRE_ROOTED, &[("id", Float)][..], Null),
        (GET_ROOTED_METATABLE, &[("id", Float)][..], Unknown),
        (COUNT, &[][..], Float),
        (
            READ_NUMBER,
            &[("owner", Unknown), ("key", Float)][..],
            Float,
        ),
    ] {
        builder.function(HostFunctionSchema::with_return(
            NAMES[usize::from(index)],
            params
                .iter()
                .map(|(name, ty)| HostParamSchema::value(*name, ty.clone()))
                .collect(),
            result,
        ));
    }
    builder.build().unwrap()
}

#[derive(Default, Clone)]
struct Code {
    bytes: Vec<u8>,
    constants: Vec<Value>,
}

impl Code {
    fn constant(&mut self, value: Value) {
        self.bytes.push(OpCode::Ldc as u8);
        self.bytes
            .extend(u32::try_from(self.constants.len()).unwrap().to_le_bytes());
        self.constants.push(value);
    }

    fn op(&mut self, op: OpCode, index: u8) {
        self.bytes.extend([op as u8, index]);
    }

    fn load(&mut self, local: u8) {
        self.op(OpCode::Ldloc, local);
    }

    fn call(&mut self, index: u16, arity: u8) {
        self.bytes.push(OpCode::Call as u8);
        self.bytes.extend(index.to_le_bytes());
        self.bytes.push(arity);
    }

    fn host(&mut self, index: u16) {
        self.call(index, ARITIES[usize::from(index)]);
    }

    fn table(&mut self, local: u8) {
        self.host(NEW_TABLE);
        self.op(OpCode::Stloc, local);
    }

    fn ignore(&mut self) {
        self.bytes.push(OpCode::Pop as u8);
    }

    fn roots(&mut self, locals: &[u8]) {
        self.call(BuiltinFunction::ArrayNew.call_index(), 0);
        for local in locals {
            self.load(*local);
            self.call(BuiltinFunction::ArrayPush.call_index(), 2);
        }
    }

    fn table_edge(&mut self, owner: u8, key: Value, target: u8) {
        self.load(owner);
        self.constant(key);
        self.load(target);
        self.host(EDGE);
        self.ignore();
    }

    fn program(self, exact: bool) -> Program {
        let manifest = manifest();
        let mut code = self.bytes;
        code.push(OpCode::Ret as u8);
        let program = Program::with_imports_and_debug(
            self.constants,
            code,
            NAMES
                .iter()
                .enumerate()
                .map(|(i, name)| HostImport {
                    name: (*name).into(),
                    arity: ARITIES[i],
                    return_type: match i as u16 {
                        COLLECT | LEN | COLLECT_PENDING | COUNT | READ_NUMBER => ValueType::Float,
                        NEXT_IS_EMPTY | EQUAL_USERDATA => ValueType::Bool,
                        ALLOC_USERDATA | STORE_USERDATA | INSTALL_GC | ALLOC_FINALIZABLE
                        | FINISH_HANDOFF => ValueType::Null,
                        _ => ValueType::Unknown,
                    },
                })
                .collect(),
            None,
        );
        if exact {
            program
                .with_host_import_schemas(
                    NAMES
                        .iter()
                        .map(|name| {
                            HostImportSchema::from_function(
                                &manifest,
                                manifest.function(name).unwrap(),
                            )
                        })
                        .collect(),
                )
                .unwrap()
        } else {
            program
        }
    }
}

fn bind(program: Program, collection: Collection) -> Vm {
    let mut vm = Vm::new(program);
    registry().bind_vm_cached(&mut vm).unwrap();
    install(&mut vm, collection).unwrap();
    vm
}

fn registry() -> HostFunctionRegistry {
    let mut registry = HostFunctionRegistry::empty();
    register(&mut registry).unwrap();
    registry
}

fn run(code: Code) -> Vm {
    let mut vm = bind(code.program(true), Collection::Enabled);
    vm.run().unwrap();
    vm
}

fn assert_host_error(vm: &mut Vm, expected: &str) {
    let error = vm.run().expect_err("invalid host call was accepted");
    assert!(
        matches!(&error, VmError::HostError(message) if message.contains(expected)),
        "{error:?}"
    );
}

fn assert_host_fault(vm: &mut Vm, expected: &str) {
    let error = vm.run().expect_err("invalid host call was accepted");
    assert!(
        matches!(&error, VmError::HostError(message) if message == expected),
        "{error:?}"
    );
}

/// The metatable ref stored on the table held by `local`, as a slot and
/// generation pair so two issued tables compare by identity.
fn metatable_ref(vm: &mut Vm, local: usize) -> Option<(u32, u32)> {
    let value = vm.locals()[local].clone();
    let host = vm.host_context();
    let heap = host.scope_state::<LuaHeap>().unwrap();
    let GuestClass::Table(table) = heap.guest_class(&value) else {
        panic!("expected an issued table in local {local}")
    };
    heap.metatable(table)
        .unwrap()
        .map(|metatable| (metatable.slot(), metatable.generation()))
}

#[test]
fn userdata_identity_survives_fuel_and_reallocates_after_reset() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-userdata/identity-same.lua");
    let program = vm::compile_source_file_with_options(
        &path,
        pd_vm_compat_frontends::strict_lua_compile_options().unwrap(),
    )
    .unwrap()
    .program;
    let registry = registry();
    let mut vm = Vm::new(program);
    registry.bind_vm_cached(&mut vm).unwrap();
    let mut yielded_with_userdata = false;
    let mut halted = false;
    for _ in 0..128 {
        vm.set_fuel(1);
        match vm.run().unwrap() {
            vm::VmStatus::Yielded => {
                if let Some(heap) = vm.host_context().scope_state::<LuaHeap>() {
                    yielded_with_userdata |= heap.stats().live_nodes >= 2;
                }
            }
            vm::VmStatus::Halted => {
                halted = true;
                break;
            }
            status => panic!("unexpected status: {status:?}"),
        }
    }
    assert!(
        yielded_with_userdata,
        "no fuel yield with allocated userdata"
    );
    assert!(halted, "refueled chunk never halted");
    assert_eq!(vm.stack(), &[Value::Bool(true)]);
    let (stats, _, resources) = snapshot(&mut vm);
    assert_eq!(
        (
            stats.live_nodes,
            stats.peak_roots,
            stats.collections,
            resources
        ),
        (3, 0, 0, 1)
    );

    vm.reset_for_reuse().unwrap();
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(matches!(
        vm.poll_reset_for_reuse(&mut context),
        std::task::Poll::Ready(Ok(()))
    ));
    assert!(vm.host_context().scope_state::<LuaHeap>().is_none());
    vm.set_fuel(1000);
    assert_eq!(vm.run().unwrap(), vm::VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Bool(true)]);
    assert_eq!(snapshot(&mut vm).0.live_nodes, 3);
}

#[test]
fn userdata_calls_reject_duplicate_missing_and_stale_ids() {
    let mut code = Code::default();
    code.table(0);
    code.constant(Value::Float(1.0));
    code.host(ALLOC_USERDATA);
    code.ignore();

    let mut duplicate = code.clone();
    duplicate.constant(Value::Float(1.0));
    duplicate.host(ALLOC_USERDATA);
    let mut vm = bind(duplicate.program(true), Collection::Enabled);
    assert_host_error(&mut vm, "duplicate userdata local allocation");
    assert_eq!(snapshot(&mut vm).0.live_nodes, 2);

    let mut missing = code.clone();
    missing.load(0);
    missing.constant(Value::Float(1.0));
    missing.constant(Value::Float(2.0));
    missing.host(STORE_USERDATA);
    let mut vm = bind(missing.program(true), Collection::Enabled);
    assert_host_error(&mut vm, "missing userdata local");
    assert_eq!(snapshot(&mut vm).0.live_edges, 0);

    // Only the table is rooted. The bare registry token becomes stale.
    code.roots(&[0]);
    code.host(COLLECT);
    code.ignore();
    code.load(0);
    code.constant(Value::Float(1.0));
    code.constant(Value::Float(1.0));
    code.host(EQUAL_USERDATA);
    let mut vm = bind(code.program(true), Collection::Enabled);
    assert_host_error(&mut vm, &super::heap::HeapError::StaleHandle.to_string());
    let (stats, meter, resources) = snapshot(&mut vm);
    assert_eq!(
        (
            stats.collections,
            stats.live_nodes,
            stats.live_roots,
            resources
        ),
        (1, 1, 0, 1)
    );
    assert_eq!(
        meter.pending_finalizer_scan_slots, 0,
        "ordinary collector must not run finalizer selection"
    );
}

#[test]
fn userdata_rawequal_treats_a_table_valued_edge_as_a_value() {
    let mut code = Code::default();
    code.table(0);
    code.constant(Value::Float(1.0));
    code.host(ALLOC_USERDATA);
    code.ignore();
    code.table(1);
    code.table_edge(0, Value::Float(1.0), 1);
    code.load(0);
    code.constant(Value::Float(1.0));
    code.constant(Value::Float(1.0));
    code.host(EQUAL_USERDATA);
    let vm = run(code);
    // Lua compares identity: a table under the numeric index is a value of a
    // different type, so it is unequal rather than a malformed userdata ID.
    assert_eq!(vm.stack(), &[Value::Bool(false)]);
}

fn guarded_tables() -> Code {
    let mut code = Code::default();
    for local in 0..4 {
        code.table(local);
    }
    code
}

fn named_scalar(code: &mut Code, owner: u8, key: &str, value: Value) {
    code.load(owner);
    code.constant(Value::string(key));
    code.constant(value);
    code.host(EDGE);
    code.ignore();
}

fn attach_metatable(code: &mut Code, owner: u8, metatable: u8) {
    code.load(owner);
    code.load(metatable);
    code.host(METATABLE);
    code.ignore();
}

#[test]
fn setmetatable_refuses_a_protected_metatable() {
    let mut code = guarded_tables();
    named_scalar(&mut code, 1, "__metatable", Value::string("sealed"));
    attach_metatable(&mut code, 0, 1);
    attach_metatable(&mut code, 0, 2);
    let mut vm = bind(code.program(true), Collection::Enabled);
    assert_host_fault(&mut vm, "cannot change a protected metatable");
    assert_eq!(metatable_ref(&mut vm, 0), Some((1, 1)));
}

#[test]
fn setmetatable_refuses_a_false_guard() {
    let mut code = guarded_tables();
    named_scalar(&mut code, 1, "__metatable", Value::Bool(false));
    attach_metatable(&mut code, 0, 1);
    attach_metatable(&mut code, 0, 2);
    let mut vm = bind(code.program(true), Collection::Enabled);
    // A false guard is a value, not an absent field.
    assert_host_fault(&mut vm, "cannot change a protected metatable");
    assert_eq!(metatable_ref(&mut vm, 0), Some((1, 1)));
}

#[test]
fn setmetatable_allows_a_nil_guard() {
    let mut code = guarded_tables();
    named_scalar(&mut code, 1, "__metatable", Value::Bool(false));
    named_scalar(&mut code, 1, "__metatable", Value::Null);
    attach_metatable(&mut code, 0, 1);
    attach_metatable(&mut code, 0, 2);
    let mut vm = run(code);
    assert_eq!(metatable_ref(&mut vm, 0), Some((2, 1)));
}

#[test]
fn setmetatable_allows_an_unprotected_target() {
    let mut code = guarded_tables();
    attach_metatable(&mut code, 0, 1);
    let mut vm = run(code);
    assert_eq!(metatable_ref(&mut vm, 0), Some((1, 1)));
}

#[test]
fn setmetatable_refuses_clearing_a_protected_metatable() {
    let mut code = guarded_tables();
    named_scalar(&mut code, 1, "__metatable", Value::string("sealed"));
    attach_metatable(&mut code, 0, 1);
    code.load(0);
    code.constant(Value::Null);
    code.host(METATABLE);
    let mut vm = bind(code.program(true), Collection::Enabled);
    // The guard does not look at the new value, so clearing is protected too.
    assert_host_fault(&mut vm, "cannot change a protected metatable");
    assert_eq!(metatable_ref(&mut vm, 0), Some((1, 1)));
}

#[test]
fn setmetatable_reads_the_guard_raw() {
    let mut code = guarded_tables();
    // Table 2 is the metatable of table 1 and carries the only guard, reachable
    // only through table 1's own metatable. A raw read of table 1 sees nothing.
    named_scalar(&mut code, 2, "__metatable", Value::string("inherited"));
    attach_metatable(&mut code, 1, 2);
    attach_metatable(&mut code, 0, 1);
    attach_metatable(&mut code, 0, 3);
    let mut vm = run(code);
    assert_eq!(metatable_ref(&mut vm, 0), Some((3, 1)));
    assert_eq!(metatable_ref(&mut vm, 1), Some((2, 1)));
}

#[test]
fn setmetatable_checks_types_before_the_guard() {
    let mut code = guarded_tables();
    named_scalar(&mut code, 1, "__metatable", Value::string("sealed"));
    attach_metatable(&mut code, 0, 1);

    let mut bad_metatable = code.clone();
    bad_metatable.load(0);
    bad_metatable.constant(Value::Float(5.0));
    bad_metatable.host(METATABLE);
    let mut vm = bind(bad_metatable.program(true), Collection::Enabled);
    assert_host_fault(&mut vm, "metatable target is not a live Lua table");
    assert_eq!(metatable_ref(&mut vm, 0), Some((1, 1)));

    let mut bad_owner = code;
    bad_owner.constant(Value::Float(5.0));
    bad_owner.load(1);
    bad_owner.host(METATABLE);
    let mut vm = bind(bad_owner.program(true), Collection::Enabled);
    assert_host_fault(&mut vm, "metatable owner is not a live Lua table");
    assert_eq!(metatable_ref(&mut vm, 0), Some((1, 1)));
}

#[test]
fn rooted_metatable_getter_refuses_root_without_dispatch() {
    let mut code = Code::default();
    code.constant(Value::Float(0.0));
    code.host(GET_ROOTED_METATABLE);
    code.ignore();
    let mut vm = bind(code.program(true), Collection::Enabled);
    let before = snapshot(&mut vm);
    assert_host_error(&mut vm, "metatable getter requires a finalizer child loan");
    assert_eq!(snapshot(&mut vm), before);
}

#[test]
fn count_reads_logical_kib_without_collecting() {
    let mut without_count = Code::default();
    without_count.table(0);
    named_scalar(&mut without_count, 0, "sample", Value::string("extra"));
    let before = snapshot(&mut run(without_count));

    let mut code = Code::default();
    code.host(COUNT);
    code.table(0);
    named_scalar(&mut code, 0, "sample", Value::string("x"));
    code.host(COUNT);
    named_scalar(&mut code, 0, "sample", Value::string("extra"));
    code.host(COUNT);

    let mut vm = Vm::new(code.program(true));
    registry().bind_vm_cached(&mut vm).unwrap();
    assert!(vm.host_context().scope_state::<LuaHeap>().is_none());
    assert_eq!(vm.run().unwrap(), vm::VmStatus::Halted);
    let logical_bytes = vm
        .host_context()
        .scope_state::<LuaHeap>()
        .unwrap()
        .logical_bytes();
    assert!(logical_bytes > 4);
    assert_eq!(
        vm.stack(),
        &[
            Value::Float(0.0),
            Value::Float((logical_bytes - 4) as f64 / 1024.0),
            Value::Float(logical_bytes as f64 / 1024.0),
        ]
    );
    assert_eq!(snapshot(&mut vm), before);
}

#[test]
fn read_number_requires_a_live_table_and_numeric_entry() {
    let mut prefix = Code::default();
    prefix.table(0);
    for (key, value) in [(0.0, Value::Float(17.0)), (1.0, Value::string("text"))] {
        prefix.load(0);
        prefix.constant(Value::Float(key));
        prefix.constant(value);
        prefix.host(EDGE);
        prefix.ignore();
    }
    let mut valid = prefix.clone();
    valid.load(0);
    valid.constant(Value::Float(-0.0));
    valid.host(READ_NUMBER);
    let mut vm = run(valid);
    assert_eq!(vm.stack(), &[Value::Float(17.0)]);
    assert_eq!(snapshot(&mut vm), snapshot(&mut run(prefix.clone())));
    for (owner, key, diagnostic) in [
        (true, 1.0, "numeric table read requires a stored number"),
        (true, 2.0, "numeric table read requires a stored number"),
        (false, 0.0, "numeric read owner is not a live Lua table"),
    ] {
        let mut invalid = prefix.clone();
        if owner {
            invalid.load(0);
        } else {
            invalid.constant(Value::Null);
        }
        invalid.constant(Value::Float(key));
        invalid.host(READ_NUMBER);
        assert_host_error(
            &mut bind(invalid.program(true), Collection::Enabled),
            diagnostic,
        );
    }
}

#[test]
fn sealed_catalog_inventory_matches_manifest() {
    let expected = manifest();
    let actual = &catalog().unwrap();
    let repeated = catalog().unwrap();
    assert!(
        std::ptr::eq(actual.functions(), repeated.functions()),
        "the owner must reuse its canonical catalog"
    );
    assert_eq!(actual.functions(), expected.functions());
    assert_eq!(actual.resources(), expected.resources());
    assert_eq!(actual.fingerprint(), expected.fingerprint());
    assert_eq!(actual.fingerprint().as_u64(), 0x4d4e_d1ac_8a4d_eade);
    assert_eq!(
        actual
            .functions()
            .iter()
            .map(|function| function.name.as_str())
            .collect::<Vec<_>>(),
        NAMES,
    );
    let options = pd_vm_compat_frontends::strict_lua_compile_options().unwrap();
    assert!(
        options.host_api_catalog().is_none(),
        "the Lua catalog is owner-local, not shared with other source flavors"
    );
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/file-entry-weak-self-cycle.lua");
    let emitted = vm::compile_source_file_with_options(&path, options)
        .expect("strict source uses the owner-local catalog")
        .program;
    let expected_exact = Code::default().program(true);
    // The new catalog changes all exact fingerprints, not the weak file's
    // six first-use imports or their parameter/result shapes.
    let weak_import_count = usize::from(RAW_GET);
    assert_eq!(emitted.imports, expected_exact.imports[..weak_import_count]);
    assert_eq!(
        emitted.host_import_schemas(),
        &expected_exact.host_import_schemas()[..weak_import_count]
    );
    for (i, name) in NAMES.iter().enumerate() {
        let functions = actual.functions_named(name);
        assert_eq!(functions.len(), 1, "{name}");
        assert_eq!(functions[0].params.len(), usize::from(ARITIES[i]));
        assert_eq!(
            HostImportSchema::from_function(actual, functions[0]),
            HostImportSchema::from_function(&expected, expected.function(name).unwrap())
        );
    }
    let mut exact = Vm::new(Code::default().program(true));
    let mut registry = HostFunctionRegistry::empty();
    pd_vm_compat_frontends::register_lua_hosts(&mut registry).unwrap();
    assert!(pd_vm_compat_frontends::register_lua_hosts(&mut registry).is_err());
    registry
        .bind_vm_cached(&mut exact)
        .expect("bind all twenty independently declared schemas");
    let mut changed = Code::default().program(true);
    let mut schemas = changed
        .host_import_schemas()
        .iter()
        .cloned()
        .map(Option::unwrap)
        .collect::<Vec<_>>();
    schemas[usize::from(LEN)].params[0].schema = HostTypeSchema::String;
    changed = changed.with_host_import_schemas(schemas).unwrap();
    let error = registry.bind_vm_cached(&mut Vm::new(changed)).unwrap_err();
    assert!(matches!(error, VmError::UnboundImport(name) if name == NAMES[usize::from(LEN)]));
    let mut legacy = Vm::new(Code::default().program(false));
    registry
        .bind_vm_cached(&mut legacy)
        .expect_err("schema-less import bound");

    let mut decoy = HostFunctionRegistry::empty();
    for (name, arity) in NAMES.into_iter().zip(ARITIES) {
        decoy.register_static(name, arity, |_, _| panic!("legacy decoy ran"));
    }
    let error = decoy
        .bind_vm_cached(&mut Vm::new(Code::default().program(true)))
        .unwrap_err();
    assert!(matches!(error, VmError::UnboundImport(_)), "{error:?}");
}

#[test]
fn object_key_set_read_clear_stays_in_one_heap() {
    let mut setup = Code::default();
    for local in 0..4 {
        setup.table(local);
    }
    setup.load(1);
    setup.op(OpCode::Stloc, 4); // Same issued identity, not a new table.
    let write = |code: &mut Code, key, value| {
        code.load(0);
        code.load(key);
        code.constant(value);
        code.host(EDGE);
        code.ignore();
    };
    let read = |code: &mut Code, key| {
        code.load(0);
        code.load(key);
        code.host(RAW_GET);
    };
    let original = Value::string("original");
    let sibling = Value::string("sibling");
    write(&mut setup, 1, original.clone());
    write(&mut setup, 2, sibling.clone());
    let mut code = setup.clone();
    read(&mut code, 1);
    read(&mut code, 4);
    read(&mut code, 2);
    read(&mut code, 3);
    write(&mut code, 4, Value::Null);
    read(&mut code, 1);
    read(&mut code, 2);
    let mut vm = bind(code.program(true), Collection::Enabled);
    assert_eq!(vm.run().unwrap(), vm::VmStatus::Halted);
    assert_eq!(
        vm.stack(),
        &[
            original.clone(),
            original.clone(),
            sibling.clone(),
            Value::Null,
            Value::Null,
            sibling.clone()
        ]
    );
    let identities = (0..4)
        .map(|index| {
            let carrier = vm.locals()[index].clone();
            table_identity(&mut vm, &carrier).unwrap()
        })
        .collect::<Vec<_>>();
    assert!(identities.iter().all(|id| id.0 == identities[0].0));
    assert_ne!(identities[1], identities[2]);

    // Retire all but the owner and the two stored keys before the failure
    // probes. The absent key local still carries the old array.
    setup.roots(&[0, 1, 2]);
    setup.host(COLLECT);
    setup.ignore();
    let mut control = run(setup.clone());
    let before = snapshot(&mut control);
    let retired = control.locals()[3].clone();
    assert!(table_identity(&mut control, &retired).is_none());
    let mut foreign_code = Code::default();
    foreign_code.table(0);
    foreign_code.host(NEW_TABLE);
    let foreign = run(foreign_code).stack()[0].clone();
    let Value::Array(valid_key) = &control.locals()[1] else {
        panic!("issued key array")
    };
    let forged = Value::Array(Arc::new(valid_key.as_ref().clone()));
    let wrong_kind = Value::Bool(false);
    for (key, error) in [
        (Some(wrong_kind), "requires a Lua table"),
        (Some(forged), "not a live issued Lua table"),
        (Some(foreign), "not a live issued Lua table"),
        (None, "not a live issued Lua table"), // use retired local 3
    ] {
        for (op, bad_operand) in [
            (EDGE, 0),
            (EDGE, 1),
            (EDGE, 2),
            (RAW_GET, 0),
            (RAW_GET, 1),
            (NEXT_IS_EMPTY, 0),
        ] {
            let mut code = setup.clone();
            let load_invalid = |code: &mut Code| match &key {
                Some(value) => code.constant(value.clone()),
                None => code.load(3),
            };
            for operand in 0..ARITIES[usize::from(op)] {
                if operand == bad_operand {
                    load_invalid(&mut code);
                } else if operand == 2 {
                    code.load(2); // valid table RHS for the receiver and key probes
                } else {
                    code.load(operand);
                }
            }
            code.host(op);
            let mut vm = bind(code.program(true), Collection::Enabled);
            let error = match (op, bad_operand) {
                (EDGE, 0) => "edge source",
                (EDGE, 2) => "object edge target",
                _ => error,
            };
            assert_host_error(&mut vm, error);
            assert_eq!(snapshot(&mut vm), before);
            assert_eq!(stored_object_value(&mut vm, 1), original);
            assert_eq!(stored_object_value(&mut vm, 2), sibling);
        }
    }
}

#[test]
fn next_presence_and_object_table_edges_share_one_heap() {
    let mut code = Code::default();
    for local in 0..4 {
        code.table(local);
    }
    code.load(1);
    code.constant(Value::string("__mode"));
    code.constant(Value::string("kv"));
    code.host(EDGE);
    code.ignore();
    code.load(0);
    code.load(1);
    code.host(METATABLE);
    code.ignore();
    code.load(0);
    code.load(2);
    code.load(3);
    code.host(EDGE);
    code.ignore();

    let mut table_lookup = code.clone();
    table_lookup.load(0);
    table_lookup.load(2);
    table_lookup.host(RAW_GET);
    let mut refused = bind(table_lookup.program(true), Collection::Enabled);
    assert_host_error(&mut refused, "string or nil result");
    assert_eq!(stored_object_value(&mut refused, 2), refused.locals()[3]);

    // The value expires but the explicitly rooted key remains usable as a
    // cursor. The weak clear leaves its record at the head of the chain.
    code.load(0);
    code.host(NEXT_IS_EMPTY);
    code.roots(&[0, 1, 2]);
    code.host(COLLECT);
    code.ignore();
    code.load(0);
    code.host(NEXT_IS_EMPTY);
    let mut gap_only = run(code.clone());
    let check_gap = |vm: &mut Vm, successor| {
        let [owner, key] = [vm.locals()[0].clone(), vm.locals()[2].clone()];
        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().unwrap();
        let GuestClass::Table(owner) = heap.guest_class(&owner) else {
            panic!("owner not issued by this heap")
        };
        assert_eq!(
            heap.next_guest(owner, &key).unwrap(),
            successor,
            "retained cursor gap"
        );
    };
    check_gap(&mut gap_only, None);
    assert_eq!(
        gap_only.stack(),
        &[Value::Bool(false), Value::Bool(true)],
        "adapter must skip a cleared gap"
    );

    code.load(0);
    code.constant(Value::string("sibling"));
    code.constant(Value::string("live"));
    code.host(EDGE);
    code.ignore();
    code.load(0);
    code.host(NEXT_IS_EMPTY);
    let mut sibling = run(code);
    check_gap(
        &mut sibling,
        Some((Value::string("sibling"), Value::string("live"))),
    );
    assert_eq!(
        sibling.stack(),
        &[Value::Bool(false), Value::Bool(true), Value::Bool(false)]
    );
}

fn stored_object_value(vm: &mut Vm, key: usize) -> Value {
    let values = [vm.locals()[0].clone(), vm.locals()[key].clone()];
    let host = vm.host_context();
    let heap = host.scope_state::<LuaHeap>().unwrap();
    let [GuestClass::Table(owner), GuestClass::Table(key)] =
        values.map(|value| heap.guest_class(&value))
    else {
        panic!("expected two issued tables");
    };
    heap.object_value(owner, key).unwrap()
}

fn self_cycles() -> Code {
    let mut code = Code::default();
    for local in 0..4 {
        code.table(local);
    }
    code.load(1);
    code.constant(Value::string("__mode"));
    code.constant(Value::string("v"));
    code.host(EDGE);
    code.ignore();
    code.load(0);
    code.load(1);
    code.host(METATABLE);
    code.ignore();
    code.table_edge(2, Value::string("self"), 2);
    code.table_edge(0, Value::Float(1.0), 2);
    code.table_edge(3, Value::string("self"), 3);
    code.table_edge(0, Value::Float(2.0), 3);
    code
}

#[test]
fn all_bindings_share_one_checked_heap_domain() {
    let mut code = self_cycles();
    code.load(0);
    code.load(1);
    code.load(2);
    code.load(3);
    code.load(0);
    code.host(LEN);
    let mut vm = run(code);
    let [a, b, c, d, Value::Float(2.0)] = vm.stack() else {
        panic!("{:?}", vm.stack());
    };
    let values = [a.clone(), b.clone(), c.clone(), d.clone()];
    let identities = values
        .each_ref()
        .map(|value| table_identity(&mut vm, value).unwrap());
    assert_eq!(
        identities.map(|(domain, _, _)| domain),
        [identities[0].0; 4]
    );
    assert_eq!(
        identities.map(|(_, slot, generation)| (slot, generation)),
        [(0, 1), (1, 1), (2, 1), (3, 1)]
    );
    let before = snapshot(&mut vm);
    install(&mut vm, Collection::Disabled).expect_err("a second heap was installed in the same VM");
    assert_eq!(snapshot(&mut vm), before);
    assert_eq!(table_identity(&mut vm, &values[0]), Some(identities[0]));

    let Value::Array(carrier) = &values[0] else {
        panic!("expected issued array");
    };
    for invalid in [values[0].clone(), Value::array(carrier.to_vec())] {
        let mut code = self_cycles();
        code.constant(invalid);
        code.constant(Value::Float(3.0));
        code.load(2);
        code.host(EDGE);
        let mut refused = bind(code.program(true), Collection::Enabled);
        assert_host_error(&mut refused, "edge source");
        assert_eq!(snapshot(&mut refused), snapshot(&mut vm));
    }

    // A live successor occupies the same slot, but the retired carrier in
    // local 0 must not name it (and local 1 must never become its victim).
    let mut code = Code::default();
    code.table(0);
    code.roots(&[]);
    code.host(COLLECT);
    code.ignore();
    code.table(1);
    let mut control = run(code.clone());
    code.load(1);
    code.constant(Value::Float(1.0));
    code.load(0);
    code.host(EDGE);
    let mut refused = bind(code.program(true), Collection::Enabled);
    assert_host_error(&mut refused, "edge target");
    assert_eq!(snapshot(&mut refused), snapshot(&mut control));
}

#[test]
fn planned_roots_collect_once_and_disabled_mode_skips() {
    let mut code = self_cycles();
    code.roots(&[0, 1, 2]);
    code.host(COLLECT);
    code.ignore();
    code.table_edge(2, Value::string("self"), 2); // held stays usable
    code.load(0);
    code.host(LEN);
    code.host(RETURN);
    let program = code.program(true);
    for (collection, length, collections, nodes, peak_roots) in [
        (Collection::Enabled, 1.0, 1, 3, 3),
        (Collection::Disabled, 2.0, 0, 4, 0),
    ] {
        let mut vm = bind(program.clone(), collection);
        vm.run().unwrap();
        assert_eq!(vm.stack(), &[Value::Float(length)]);
        let (stats, _, resources) = snapshot(&mut vm);
        assert_eq!(
            (
                stats.collections,
                stats.live_nodes,
                stats.live_roots,
                stats.peak_roots,
                resources
            ),
            (
                collections,
                nodes,
                0,
                peak_roots,
                usize::try_from(nodes).unwrap()
            )
        );
    }
}

#[test]
fn root_validation_is_atomic() {
    let mut prefix = Code::default();
    for i in 0..17 {
        prefix.table(i);
    }
    let roots: Vec<u8> = (0..16).collect();
    let mut valid = prefix.clone();
    valid.roots(&roots);
    valid.host(COLLECT);
    let mut accepted = run(valid);
    let (stats, _, resources) = snapshot(&mut accepted);
    assert_eq!(
        (
            stats.collections,
            stats.live_nodes,
            stats.live_roots,
            stats.peak_roots,
            resources
        ),
        (1, 16, 0, 16, 16)
    );

    let mut foreign = Code::default();
    foreign.host(NEW_TABLE);
    let foreign = run(foreign).stack()[0].clone();
    let before = snapshot(&mut run(prefix.clone()));
    let mut missing = prefix.clone();
    missing.constant(Value::Null);
    missing.host(COLLECT);
    let mut missing = bind(missing.program(true), Collection::Enabled);
    assert_host_error(&mut missing, "packed root set");
    assert_eq!(snapshot(&mut missing), before);
    for (locals, tail, expected) in [
        ((0..17).collect::<Vec<_>>(), None, "root limit"),
        (vec![0, 0], None, "duplicate root"),
        (vec![0], Some(Value::Null), "live table root"),
        (vec![0], Some(foreign), "live table root"),
    ] {
        for collection in [Collection::Enabled, Collection::Disabled] {
            let mut code = prefix.clone();
            code.roots(&locals);
            if let Some(tail) = &tail {
                code.constant(tail.clone());
                code.call(BuiltinFunction::ArrayPush.call_index(), 2);
            }
            code.host(COLLECT);
            let mut vm = bind(code.program(true), collection);
            assert_host_error(&mut vm, expected);
            assert_eq!(snapshot(&mut vm), before);
        }
    }

    let mut stale = Code::default();
    stale.table(0);
    stale.roots(&[]);
    stale.host(COLLECT);
    stale.ignore();
    stale.table(1);
    let before = snapshot(&mut run(stale.clone()));
    stale.roots(&[1, 0]);
    stale.host(COLLECT);
    let mut vm = bind(stale.program(true), Collection::Enabled);
    assert_host_error(&mut vm, "live table root");
    assert_eq!(snapshot(&mut vm), before);
}

#[test]
fn edge_and_metatable_preflight_before_mutation() {
    let prefix = self_cycles();
    let mut control = run(prefix.clone());
    let before = snapshot(&mut control);
    let graph = weak_table_contents(&mut control);
    assert_eq!(
        graph.0,
        Some((1, 1)),
        "metatable established before refusal"
    );
    for (op, args, expected) in [
        (
            EDGE,
            vec![Some(Value::Null), Some(Value::Float(1.0)), None],
            "edge source",
        ),
        (
            EDGE,
            vec![None, Some(Value::Float(1.0)), Some(Value::Int(1))],
            "edge target",
        ),
        (EDGE, vec![None, Some(Value::Float(f64::NAN)), None], "NaN"),
        (EDGE, vec![None, Some(Value::Bool(false)), None], "edge key"),
        (
            METATABLE,
            vec![None, Some(Value::Int(1))],
            "metatable target",
        ),
        (METATABLE, vec![Some(Value::Null), None], "metatable owner"),
        (RETURN, vec![None], "scalar"),
    ] {
        let mut code = prefix.clone();
        for arg in args {
            match arg {
                Some(value) => code.constant(value),
                None => code.load(0),
            }
        }
        code.host(op);
        let mut vm = bind(code.program(true), Collection::Enabled);
        assert_host_error(&mut vm, expected);
        assert_eq!(snapshot(&mut vm), before);
        assert_eq!(weak_table_contents(&mut vm), graph);
    }
}

fn weak_table_contents(vm: &mut Vm) -> (Option<(u32, u32)>, [Value; 2]) {
    let weak = vm.locals()[0].clone();
    let host = vm.host_context();
    let heap = host.scope_state::<LuaHeap>().unwrap();
    let GuestClass::Table(weak) = heap.guest_class(&weak) else {
        panic!("weak table no longer live");
    };
    (
        heap.metatable(weak)
            .unwrap()
            .map(|table| (table.slot(), table.generation())),
        [
            heap.number_value(weak, 1.0).unwrap(),
            heap.number_value(weak, 2.0).unwrap(),
        ],
    )
}

/// A `Value::Float` is a stored scalar, so `set_edge` stores it under a named
/// key and under a numeric key. Only a broken call faults: a missing receiver,
/// and a numeric class the dispatcher does not admit (`Value::Int`, which the
/// Lua plan never emits — a source number is a `Value::Float`).
#[test]
fn float_target_is_stored_at_a_named_or_numeric_key() {
    let mut prefix = self_cycles();
    prefix.load(0);
    prefix.constant(Value::string("ordinary"));
    prefix.constant(Value::string("keep"));
    prefix.host(EDGE);
    prefix.ignore();
    let mut control = run(prefix.clone());
    let before = snapshot(&mut control);
    let graph = weak_table_contents(&mut control);

    for (valid_owner, key, target, expected) in [
        (
            false,
            Value::string("__mode"),
            Value::Float(8.0),
            "edge source",
        ),
        (true, Value::string("__mode"), Value::Int(8), "edge target"),
        (
            true,
            Value::string("__mode\0"),
            Value::Int(8),
            "edge target",
        ),
    ] {
        let mut code = prefix.clone();
        if valid_owner {
            code.load(0);
        } else {
            code.constant(Value::Null);
        }
        code.constant(key);
        code.constant(target);
        code.host(EDGE);
        let mut vm = bind(code.program(true), Collection::Enabled);
        assert_host_error(&mut vm, expected);
        assert_eq!(snapshot(&mut vm), before);
        assert_eq!(weak_table_contents(&mut vm), graph);
        assert_eq!(named_value(&mut vm, 0, "ordinary"), Value::string("keep"));
        let owner = vm.locals()[0].clone();
        let target = vm.locals()[2].clone();
        let (domain, slot, generation) = table_identity(&mut vm, &owner).unwrap();
        assert_eq!((slot, generation), (0, 1));
        assert_eq!(table_identity(&mut vm, &target), Some((domain, 2, 1)));
    }

    // Each accepted form is read back through the reader the heap already has.
    // The named field the weak metatable parses is not one of them: the write to
    // `__mode\0` is an ordinary UTF-8 field, and the reserved mode field itself
    // is not touched by any of the three writes.
    prefix.load(0);
    prefix.constant(Value::string("ordinary"));
    prefix.constant(Value::Float(9.0));
    prefix.host(EDGE);
    prefix.ignore();
    prefix.load(0);
    prefix.constant(Value::string("__mode\0"));
    prefix.constant(Value::Float(8.0));
    prefix.host(EDGE);
    prefix.ignore();
    prefix.load(0);
    prefix.constant(Value::Float(1.0));
    prefix.constant(Value::Float(8.0));
    prefix.host(EDGE);
    prefix.ignore();
    let mut vm = run(prefix);
    assert_eq!(named_value(&mut vm, 0, "ordinary"), Value::Float(9.0));
    assert_eq!(named_value(&mut vm, 0, "__mode\0"), Value::Float(8.0));
    assert_eq!(number_value(&mut vm, 0, 1.0), Value::Float(8.0));
    assert_eq!(named_value(&mut vm, 0, "__mode"), Value::Null);
}

fn number_value(vm: &mut Vm, local: usize, key: f64) -> Value {
    let value = vm.locals()[local].clone();
    let host = vm.host_context();
    let heap = host.scope_state::<LuaHeap>().unwrap();
    let GuestClass::Table(table) = heap.guest_class(&value) else {
        panic!("expected live table");
    };
    heap.number_value(table, key).unwrap()
}

fn named_value(vm: &mut Vm, local: usize, name: &str) -> Value {
    let value = vm.locals()[local].clone();
    let host = vm.host_context();
    let heap = host.scope_state::<LuaHeap>().unwrap();
    let GuestClass::Table(table) = heap.guest_class(&value) else {
        panic!("expected live table");
    };
    heap.named_value(table, name).unwrap()
}

#[test]
fn public_registration_is_the_exact_owner_function() {
    type Register = fn(&mut HostFunctionRegistry) -> vm::VmResult<()>;
    let public: Register = pd_vm_compat_frontends::register_lua_hosts;
    // The harness compiles the owner source in its own crate for heap
    // inspection. Compare addresses within that copy, not across crates.
    let reexport: Register = super::host_owner::register_lua_hosts;
    let canonical: Register = register;
    assert!(std::ptr::fn_addr_eq(reexport, canonical));

    let mut registry = HostFunctionRegistry::new();
    public(&mut registry).unwrap();
    let mut code = self_cycles();
    code.load(0);
    code.host(LEN);
    let mut vm = Vm::new(code.program(true));
    registry.bind_vm_cached(&mut vm).unwrap();
    vm.run().unwrap();
    assert_eq!(vm.stack(), &[Value::Float(2.0)]);
}

#[test]
fn register_appends_to_core_registry_without_binding_or_replacing_hosts() {
    const CONTROL: &str = "runner::control";
    let mut builder = HostApiBuilder::new();
    builder.function(HostFunctionSchema::with_return(
        CONTROL,
        vec![],
        HostTypeSchema::Float,
    ));
    let control_catalog = builder.build().unwrap();
    let schema = HostImportSchema::from_function(
        &control_catalog,
        control_catalog.function(CONTROL).unwrap(),
    );
    let mut registry = HostFunctionRegistry::new();
    let binds = Arc::new(AtomicUsize::new(0));
    registry
        .register_exact_owned(CONTROL, 0, schema.clone(), {
            let binds = Arc::clone(&binds);
            move |_| {
                binds.fetch_add(1, Ordering::Relaxed);
                Box::new(Control)
            }
        })
        .unwrap();
    registry.authorize_registered_builtin_import(CONTROL);
    registry.register_static(NAMES[usize::from(LEN)], 1, |_, _| {
        panic!("legacy decoy ran")
    });

    let append: fn(&mut HostFunctionRegistry) -> vm::VmResult<()> = register;
    append(&mut registry).unwrap();
    assert_eq!(binds.load(Ordering::Relaxed), 0);

    let mut code = self_cycles();
    code.roots(&[0, 1, 2]);
    code.host(COLLECT);
    code.ignore();
    code.load(0);
    code.host(LEN);
    code.host(RETURN);
    code.call(u16::try_from(NAMES.len()).unwrap(), 0);
    let mut program = code.program(true);
    let mut schemas = program
        .host_import_schemas()
        .iter()
        .cloned()
        .map(Option::unwrap)
        .collect::<Vec<_>>();
    program.imports.push(HostImport {
        name: CONTROL.into(),
        arity: 0,
        return_type: ValueType::Float,
    });
    schemas.push(schema);
    let program = program.with_host_import_schemas(schemas.clone()).unwrap();
    schemas[usize::from(LEN)].params[0].schema = HostTypeSchema::String;
    let mut wrong = Vm::new(program.clone().with_host_import_schemas(schemas).unwrap());
    assert!(
        matches!(registry.bind_vm_cached(&mut wrong), Err(VmError::UnboundImport(name)) if name == NAMES[usize::from(LEN)])
    );
    assert_eq!(binds.load(Ordering::Relaxed), 0);
    let mut vm = Vm::new(program);
    registry.bind_vm_cached(&mut vm).unwrap();
    assert_eq!(binds.load(Ordering::Relaxed), 1);
    assert!(vm.host_context().scope_state::<LuaHeap>().is_none());
    vm.run().unwrap();
    assert_eq!(vm.stack(), &[Value::Float(1.0), Value::Float(37.0)]);
    assert_eq!(binds.load(Ordering::Relaxed), 1);
}

#[test]
fn concat_host_checks_byte_limit_and_allocates_a_fresh_string() {
    const NAME: &str = "lua_internal::concat_strings";
    let mut builder = HostApiBuilder::new();
    builder.function(HostFunctionSchema::with_return(
        NAME,
        vec![
            HostParamSchema::value("left", HostTypeSchema::String),
            HostParamSchema::value("right", HostTypeSchema::String),
        ],
        HostTypeSchema::String,
    ));
    let catalog = builder.build().unwrap();
    let schema = HostImportSchema::from_function(&catalog, catalog.function(NAME).unwrap());
    let run = |right: Value| {
        let left = Value::string("é".repeat(2048));
        let mut code = Code::default();
        code.constant(left.clone());
        code.constant(right);
        code.call(0, 2);
        let mut program = code.program(false);
        program.imports = vec![HostImport {
            name: NAME.into(),
            arity: 2,
            return_type: ValueType::String,
        }];
        let mut vm = Vm::new(
            program
                .with_host_import_schemas(vec![schema.clone()])
                .unwrap(),
        );
        registry().bind_vm_cached(&mut vm).unwrap();
        vm.run()?;
        let ([Value::String(result)], Value::String(left)) = (vm.stack(), left) else {
            panic!("expected exactly one string")
        };
        assert!(!Arc::ptr_eq(result, &left));
        Ok::<_, VmError>((**result).clone())
    };

    assert_eq!(
        run(Value::string("é".repeat(2048))).unwrap(),
        "é".repeat(4096)
    );
    assert_eq!(run(Value::string("")).unwrap(), "é".repeat(2048));
    assert!(matches!(
        run(Value::string("é".repeat(2049))),
        Err(VmError::HostError(message)) if message.contains("8192 bytes")
    ));
}

struct Control;

impl HostOwnedFunction for Control {
    fn call(&mut self, _: &mut OwnedHostCall<'_>) -> vm::VmResult<CallOutcome> {
        Ok(CallOutcome::Return(CallReturn::one(Value::Float(37.0))))
    }
}

#[test]
fn owner_capability_is_not_cloneable() {
    // If the capability gains Clone (and therefore possibly Copy), both
    // marker impls match and this test stops compiling.
    trait CloneCheck<Marker> {
        fn check() {}
    }
    impl<T> CloneCheck<()> for T {}
    impl<T: Clone> CloneCheck<u8> for T {}
    <super::host_owner::HeapOwnerCapability as CloneCheck<_>>::check();
}

#[test]
fn one_exact_heap_is_installed_in_core_owned_vm() {
    let mut code = self_cycles();
    code.load(0);
    code.host(LEN);
    let program = code.program(true);
    let registry = registry();
    for eager in [true, false] {
        let mut vm = Vm::new(program.clone());
        registry.bind_vm_cached(&mut vm).unwrap();
        assert!(vm.host_context().scope_state::<LuaHeap>().is_none());
        if eager {
            install(&mut vm, Collection::Enabled).unwrap();
            assert_eq!(snapshot(&mut vm).0.live_nodes, 0);
        }
        vm.run().unwrap();
        assert_eq!(vm.stack(), &[Value::Float(2.0)]);
        let host = vm.host_context();
        assert_eq!(
            host.scope_state::<LuaHeap>().unwrap().limits_for_test(),
            HeapLimits {
                roots: 16,
                ..HeapLimits::production()
            }
        );
        let before = snapshot(&mut vm);
        let a = vm.locals()[0].clone();
        let b = vm.locals()[1].clone();
        let identity = table_identity(&mut vm, &a).unwrap();
        assert_eq!(table_identity(&mut vm, &b), Some((identity.0, 1, 1)));
        for mode in [Collection::Enabled, Collection::Disabled] {
            assert!(
                matches!(install(&mut vm, mode), Err(VmError::HostError(message)) if message.contains("already installed"))
            );
            assert_eq!(snapshot(&mut vm), before);
            assert_eq!(table_identity(&mut vm, &a), Some(identity));
        }
    }

    let mut incompatible = Vm::new(program);
    registry.bind_vm_cached(&mut incompatible).unwrap();
    super::heap::install(&mut incompatible.host_context(), HeapLimits::production()).unwrap();
    install(&mut incompatible, Collection::Enabled).expect_err("foreign heap was adopted");
    assert_host_error(&mut incompatible, "already installed");
    assert_eq!(snapshot(&mut incompatible).0.live_nodes, 0);
}

#[test]
fn collection_mode_is_runtime_state_not_registry_state() {
    let mut code = self_cycles();
    code.roots(&[0, 1, 2]);
    code.host(COLLECT);
    code.ignore();
    code.load(0);
    code.host(LEN);
    let program = code.program(true);
    let registry = registry();
    let mut enabled = Vm::new(program.clone());
    let mut disabled = Vm::new(program);
    registry.bind_vm_cached(&mut enabled).unwrap();
    registry.bind_vm_cached(&mut disabled).unwrap();
    install(&mut enabled, Collection::Enabled).unwrap();
    install(&mut disabled, Collection::Disabled).unwrap();
    install(&mut disabled, Collection::Enabled).expect_err("collection mode was replaced");
    for (mut vm, len, collections) in [(enabled, 1.0, 1), (disabled, 2.0, 0)] {
        vm.run().unwrap();
        assert_eq!(vm.stack(), &[Value::Float(len)]);
        assert_eq!(snapshot(&mut vm).0.collections, collections);
    }
}
