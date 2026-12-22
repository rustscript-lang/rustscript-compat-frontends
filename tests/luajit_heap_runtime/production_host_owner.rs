//! Runtime owner acceptance using real Core bytecode, without the future planner.

use super::heap;
use super::heap::{
    GuestClass, HeapError, HeapLimits, HeapStats, LuaHeap, LuaTableResource, LuaUserdataResource,
    PublishedBoundary, PublishedResume, SavedMarkWatch, SavedTailPhase, SavedTailState, ScanMeter,
    StepOutcome, TableRef,
};
use super::host_owner::{Collection, catalog, install, register, snapshot, table_identity};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use vm::bytecode::HostImport;
use vm::{
    BuiltinFunction, CallOutcome, CallReturn, HostApiBuilder, HostApiCatalog, HostContext,
    HostFunctionRegistry, HostFunctionSchema, HostImportSchema, HostOwnedFunction, HostParamSchema,
    HostTypeSchema, OpCode, OwnedHostCall, Program, ResourceHandle, Value, ValueType, Vm, VmError,
    VmStatus, VmYieldReason,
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
const SAFEPOINT: u16 = 21;
const SAFEPOINT_NAME: &str = "lua_internal::new_table_at_safepoint";
const STEP_IMPORT: u16 = 21;
const STEP_NAME: &str = "lua_internal::collectgarbage_step";
const STEP_ABSENT_NAME: &str = "lua_internal::collectgarbage_step_absent";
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
    /// Instructions emitted so far. A fuel budget of this size stops a run
    /// immediately before the next instruction.
    instructions: u64,
    /// Byte ip and instruction index of every emitted host call.
    call_ips: Vec<usize>,
    call_instructions: Vec<u64>,
    /// Append the private allocation-safepoint constructor import.
    safepoint_import: bool,
    option_absent: bool,
    /// Append the private source-step import. When both private imports are
    /// present the step takes index 22; alone it keeps index 21.
    step_import: Option<(&'static str, u8)>,
    /// Byte offsets of every emitted step-call import index, patched when the
    /// program carries both private imports.
    step_call_offsets: Vec<usize>,
}

impl Code {
    fn constant(&mut self, value: Value) {
        self.bytes.push(OpCode::Ldc as u8);
        self.bytes
            .extend(u32::try_from(self.constants.len()).unwrap().to_le_bytes());
        self.constants.push(value);
        self.instructions += 1;
    }

    fn op(&mut self, op: OpCode, index: u8) {
        self.bytes.extend([op as u8, index]);
        self.instructions += 1;
    }

    fn load(&mut self, local: u8) {
        self.op(OpCode::Ldloc, local);
    }

    fn call(&mut self, index: u16, arity: u8) {
        self.call_ips.push(self.bytes.len());
        self.call_instructions.push(self.instructions);
        self.bytes.push(OpCode::Call as u8);
        self.bytes.extend(index.to_le_bytes());
        self.bytes.push(arity);
        self.instructions += 1;
    }

    fn host(&mut self, index: u16) {
        let arity = if index == SAFEPOINT {
            1
        } else {
            ARITIES[usize::from(index)]
        };
        self.call(index, arity);
    }

    /// Final SetEdge whose host answer stays on the guest stack.
    fn edge(&mut self, owner: u8, key: Value, value: Value) {
        self.load(owner);
        self.constant(key);
        self.constant(value);
        self.host(EDGE);
    }

    fn table(&mut self, local: u8) {
        self.host(NEW_TABLE);
        self.op(OpCode::Stloc, local);
    }

    fn ignore(&mut self) {
        self.bytes.push(OpCode::Pop as u8);
        self.instructions += 1;
    }

    fn roots(&mut self, locals: &[u8]) {
        self.call(BuiltinFunction::ArrayNew.call_index(), 0);
        for local in locals {
            self.load(*local);
            self.call(BuiltinFunction::ArrayPush.call_index(), 2);
        }
    }

    /// The private allocation constructor with its packed root packet, stored
    /// into one destination local.
    fn safepoint(&mut self, dest: u8, packet: &[u8]) -> usize {
        self.safepoint_import = true;
        self.roots(packet);
        let position = self.call_ips.len();
        self.host(SAFEPOINT);
        self.op(OpCode::Stloc, dest);
        position
    }

    /// The private source-step import with its literal data argument and packed
    /// root packet. The call is left on the stack so a `Ret` returns its
    /// boolean. The import index is patched in `program` when the same fixture
    /// also carries the allocation constructor.
    fn step(&mut self, data: Value, roots: &[u8]) -> usize {
        self.constant(data);
        self.roots(roots);
        self.step_call(true)
    }

    // The fixture binds one of the two step imports. Stage the packet first so
    // the same entry can also be exercised with malformed operands.
    fn step_call(&mut self, explicit_data: bool) -> usize {
        let import = if explicit_data {
            (STEP_NAME, 2)
        } else {
            (STEP_ABSENT_NAME, 1)
        };
        assert!(self.step_import.is_none() || self.step_import == Some(import));
        self.step_import = Some(import);
        let position = self.call_ips.len();
        self.step_call_offsets.push(self.bytes.len() + 1);
        self.call(STEP_IMPORT, import.1);
        position
    }

    fn table_edge(&mut self, owner: u8, key: Value, target: u8) {
        self.load(owner);
        self.constant(key);
        self.load(target);
        self.host(EDGE);
        self.ignore();
    }

    fn program(self, exact: bool) -> Program {
        let mut code = self.bytes;
        if self.safepoint_import && self.step_import.is_some() {
            // The constructor keeps index 21; the step import lands after it.
            for offset in &self.step_call_offsets {
                let index = (STEP_IMPORT + 1).to_le_bytes();
                code[*offset..*offset + 2].copy_from_slice(&index);
            }
        }
        code.push(OpCode::Ret as u8);
        let mut names: Vec<(&str, u8, ValueType)> = NAMES
            .iter()
            .enumerate()
            .map(|(i, name)| {
                (
                    *name,
                    ARITIES[i],
                    match i as u16 {
                        COLLECT | LEN | COLLECT_PENDING | COUNT | READ_NUMBER => ValueType::Float,
                        NEXT_IS_EMPTY | EQUAL_USERDATA => ValueType::Bool,
                        ALLOC_USERDATA | STORE_USERDATA | INSTALL_GC | ALLOC_FINALIZABLE
                        | FINISH_HANDOFF => ValueType::Null,
                        _ => ValueType::Unknown,
                    },
                )
            })
            .collect();
        if self.safepoint_import {
            names.push((SAFEPOINT_NAME, 1, ValueType::Unknown));
        }
        if let Some((name, arity)) = self.step_import {
            names.push((name, arity, ValueType::Bool));
        }
        if self.option_absent {
            names.push((crate::host_owner::GC_OPTION_ABSENT, 1, ValueType::Unknown));
        }
        let program = Program::with_imports_and_debug(
            self.constants,
            code,
            names
                .iter()
                .map(|(name, arity, return_type)| HostImport {
                    name: (*name).into(),
                    arity: *arity,
                    return_type: *return_type,
                })
                .collect(),
            None,
        );
        if exact {
            // The exact schemas come from the same owner catalogs the runtime
            // binds, so the separately fingerprinted private constructor keeps
            // its exact identity rather than a test-local lookalike.
            let main = crate::host_owner::catalog().unwrap();
            let private = crate::host_owner::allocation_safepoint_catalog().unwrap();
            let options = crate::host_owner::scheduler_option_catalog().unwrap();
            let steps = crate::host_owner::scheduler_step_catalog().unwrap();
            program
                .with_host_import_schemas(
                    names
                        .iter()
                        .map(|(name, _, _)| match main.function(name) {
                            Some(function) => HostImportSchema::from_function(&main, function),
                            None => match private.function(name) {
                                Some(function) => {
                                    HostImportSchema::from_function(&private, function)
                                }
                                None => match options.function(name) {
                                    Some(function) => {
                                        HostImportSchema::from_function(&options, function)
                                    }
                                    None => {
                                        let function = steps
                                            .function(name)
                                            .expect("the private import is in an owner catalog");
                                        HostImportSchema::from_function(&steps, function)
                                    }
                                },
                            },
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
fn fixed_module_hosts_keep_the_issued_table_across_collection() {
    use super::host_owner::{
        abandon_fixed_module, authorize_fixed_module, bind_fixed_module_hosts,
        fixed_module_finished,
    };

    fn pause(vm: &mut Vm, ip: usize) {
        for _ in 0..512 {
            vm.recharge_fuel(1).unwrap();
            assert_eq!(Collection::run_vm(vm, None).unwrap(), VmStatus::Yielded);
            assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
            if (vm.ip(), vm.call_depth()) == (ip, 0) {
                return;
            }
        }
        panic!("missing module call at {ip}");
    }

    // Frozen output of the production read_and_seal_bundle / compile_bundle,
    // serialized with Core encode_program. Reuse the emitted Program rather
    // than loading a second lexer/parser or using the library's distinct heap.
    let program = Arc::new(
        vm::decode_program(include_bytes!(
            "../fixtures/luajit/strict-fixed-module/after-last-local-and-collect.vmbc"
        ))
        .unwrap(),
    );
    let main =
        include_str!("../fixtures/luajit/strict-fixed-module/after-last-local-and-collect.lua");
    let module = include_str!("../fixtures/luajit/strict-fixed-module/module.lua");
    let name = "pd_fixed_bundle_fixture";
    let source = format!(
        "{}\n{}\n{}\n{name}{main}{module}",
        name.len(),
        main.len(),
        module.len()
    );
    // Request return IPs from the same production activation proof.
    let sites = [[26, 69, 92], [186, 257, 280]];
    let [[_, cold_commit, _], [hot_begin, _, hot_hit]] = sites;
    let prepare = || {
        let mut vm = Vm::new_shared_with_jit_config(
            Arc::clone(&program),
            vm::JitConfig {
                enabled: false,
                ..Default::default()
            },
        );
        bind_fixed_module_hosts(&mut vm).unwrap();
        install(&mut vm, Collection::Enabled).unwrap();
        let scope = vm.execution_scope().resources().arena_id();
        authorize_fixed_module(&mut vm, &program, scope, sites).unwrap();
        vm.set_fuel_check_interval(1).unwrap();
        vm.set_fuel(1);
        vm
    };

    let mut vm = prepare();
    assert_eq!(
        vm.debug_info().unwrap().source.as_deref(),
        Some(source.as_str())
    );
    // The certified sites are the return IPs observed by owned host calls.
    pause(&mut vm, cold_commit);
    let issued = vm.stack().last().unwrap().clone();
    let Value::Array(carrier) = &issued else {
        panic!("commit must return the issued carrier")
    };
    let table = table_of_value(&mut vm, &issued);
    let (child, orphan, collections) = heap::with_heap(&mut vm.host_context(), |heap| {
        let child = heap.alloc()?;
        let orphan = heap.alloc()?;
        heap.set_number_edge(table, 2.0, child)?;
        Ok((child, orphan, heap.stats().collections))
    })
    .unwrap();

    pause(&mut vm, hot_begin);
    assert!(
        !vm.locals()
            .iter()
            .chain(vm.stack())
            .any(|value| matches!(value, Value::Array(alias) if Arc::ptr_eq(carrier, alias)))
    );
    heap::with_heap(&mut vm.host_context(), |heap| {
        assert_eq!(heap.stats().collections, collections + 1);
        assert_eq!(
            heap.rooted_table(heap.current_frame().unwrap(), 0)?,
            Some(table)
        );
        assert!(heap.alive(table) && heap.alive(child));
        assert!(!heap.alive(orphan));
        Ok(())
    })
    .unwrap();

    pause(&mut vm, hot_hit - 4);
    assert!(!fixed_module_finished(&mut vm));
    pause(&mut vm, hot_hit);
    assert!(matches!(vm.stack().last(), Some(Value::Array(hit)) if Arc::ptr_eq(carrier, hit)));
    assert!(fixed_module_finished(&mut vm));
    vm.recharge_fuel(128).unwrap();
    assert_eq!(Collection::run_vm(&mut vm, None).unwrap(), VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Float(73.0)]);

    // Abandon a live hit ticket in a separate execution scope. Without
    // clearing it, resuming this very call would return the cached table.
    let mut abandoned = prepare();
    pause(&mut abandoned, hot_hit - 4);
    assert!(!fixed_module_finished(&mut abandoned));
    abandon_fixed_module(&mut abandoned);
    abandoned.recharge_fuel(128).unwrap();
    assert_host_error(&mut abandoned, "unauthorized fixed-module cache operation");
    assert!(!fixed_module_finished(&mut abandoned));
}

fn compile_adapted_lua(label: &str, source: &str) -> vm::CompiledProgram {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let root = std::env::var_os("TMPDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let ticket = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = root.join(format!("{label}-{}-{ticket}.lua", std::process::id()));
    std::fs::write(&path, source).expect("write adapted lua fixture");
    let compiled = vm::compile_source_file_with_options(
        &path,
        pd_vm_compat_frontends::strict_lua_compile_options().unwrap(),
    );
    let _ = std::fs::remove_file(&path);
    compiled.unwrap_or_else(|error| panic!("compile adapted fixture {label}: {error}"))
}

fn run_to_halted_bounded(vm: &mut Vm, quantum: u64, max_slices: usize) {
    let mut halted = false;
    for _ in 0..max_slices {
        vm.set_fuel(quantum);
        match Collection::run_vm(vm, None).unwrap() {
            VmStatus::Halted => {
                halted = true;
                break;
            }
            VmStatus::Yielded => {
                assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
            }
            status => panic!("unexpected status: {status:?}"),
        }
    }
    assert!(
        halted,
        "refueled chunk never halted within bounded fuel budget"
    );
}

#[test]
fn userdata_identity_survives_fuel_and_reallocates_after_reset() {
    // ADAPTED from tests/fixtures/luajit/strict-userdata/identity-same.lua:
    // LuaJIT's host-only `newproxy(false)` is not an approved public Lua
    // constructor. Preserve real typed userdata identity, fuel yield/resume,
    // reset, and second-generation isolation through the approved private
    // owner TestUserdataHostAdapter (`__host_new_userdata(false)`).
    use super::host_owner::stdlib_runtime::TestUserdataHostAdapter;

    let compiled = compile_adapted_lua(
        "owner-userdata-identity-adapted",
        concat!(
            "-- ADAPTED from tests/fixtures/luajit/strict-userdata/identity-same.lua\n",
            "local t = {}\n",
            "local original = __host_new_userdata(false)\n",
            "local other = __host_new_userdata(false)\n",
            "t[1] = original\n",
            "return rawequal(t[1], original), rawequal(t[1], other)\n",
        ),
    );
    let program = compiled.program.with_local_count(compiled.locals);
    let registry = registry();
    let mut vm = Vm::new_with_jit_config(
        program,
        vm::JitConfig {
            enabled: false,
            ..Default::default()
        },
    );
    registry.bind_vm_cached(&mut vm).unwrap();
    install(&mut vm, Collection::Enabled).unwrap();
    vm.host_context()
        .scope_state_or_insert_with(TestUserdataHostAdapter::default)
        .unwrap();

    let mut yielded_with_userdata = false;
    let mut halted = false;
    for _ in 0..512 {
        vm.set_fuel(64);
        match Collection::run_vm(&mut vm, None).unwrap() {
            VmStatus::Yielded => {
                assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
                let created = vm
                    .host_context()
                    .scope_state::<TestUserdataHostAdapter>()
                    .map(|adapter| adapter.created_userdata.clone())
                    .unwrap_or_default();
                if !created.is_empty() {
                    yielded_with_userdata = true;
                    for (ud, token) in &created {
                        let handle = ResourceHandle::from_raw(*token as u64).unwrap();
                        vm.execution_scope()
                            .resources()
                            .validate_resource_type_key(handle, &LuaUserdataResource::key())
                            .expect("live userdata token must remain valid across fuel yield");
                        let alive =
                            heap::with_heap(&mut vm.host_context(), |h| Ok(h.userdata_alive(*ud)))
                                .unwrap();
                        assert!(
                            alive,
                            "allocated userdata must remain alive across fuel yield"
                        );
                    }
                }
            }
            VmStatus::Halted => {
                halted = true;
                break;
            }
            status => panic!("unexpected status: {status:?}"),
        }
    }
    assert!(
        yielded_with_userdata,
        "no fuel yield observed with allocated typed userdata"
    );
    assert!(halted, "refueled chunk never halted");
    assert_eq!(
        Collection::product_values(&mut vm).unwrap(),
        vec![Value::Bool(true), Value::Bool(false)]
    );

    let first_created = vm
        .host_context()
        .scope_state::<TestUserdataHostAdapter>()
        .unwrap()
        .created_userdata
        .clone();
    assert_eq!(first_created.len(), 2, "two distinct userdata allocated");
    assert_ne!(first_created[0].0, first_created[1].0);
    assert_ne!(first_created[0].1, first_created[1].1);
    let (first_stats, _, first_resources) = snapshot(&mut vm);
    assert!(first_stats.live_nodes >= 3);
    assert!(first_resources >= 2);
    for (ud, token) in &first_created {
        let handle = ResourceHandle::from_raw(*token as u64).unwrap();
        vm.execution_scope()
            .resources()
            .validate_resource_type_key(handle, &LuaUserdataResource::key())
            .unwrap();
        assert!(heap::with_heap(&mut vm.host_context(), |h| Ok(h.userdata_alive(*ud))).unwrap());
    }

    vm.reset_for_reuse().unwrap();
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(matches!(
        vm.poll_reset_for_reuse(&mut context),
        std::task::Poll::Ready(Ok(()))
    ));
    assert!(vm.host_context().scope_state::<LuaHeap>().is_none());
    assert!(
        vm.host_context()
            .scope_state::<TestUserdataHostAdapter>()
            .is_none()
    );
    for (_, old_token) in &first_created {
        let handle = ResourceHandle::from_raw(*old_token as u64).unwrap();
        assert!(
            vm.execution_scope()
                .resources()
                .validate_resource_type_key(handle, &LuaUserdataResource::key())
                .is_err(),
            "reset_for_reuse must invalidate first-generation userdata tokens"
        );
    }

    install(&mut vm, Collection::Enabled).unwrap();
    vm.host_context()
        .scope_state_or_insert_with(TestUserdataHostAdapter::default)
        .unwrap();
    run_to_halted_bounded(&mut vm, 1_000, 128);
    assert_eq!(
        Collection::product_values(&mut vm).unwrap(),
        vec![Value::Bool(true), Value::Bool(false)]
    );
    let second_created = vm
        .host_context()
        .scope_state::<TestUserdataHostAdapter>()
        .unwrap()
        .created_userdata
        .clone();
    assert_eq!(second_created.len(), 2);
    assert_ne!(second_created[0].0, second_created[1].0);
    assert_ne!(second_created[0].1, second_created[1].1);
    assert_ne!(
        second_created[0].0, first_created[0].0,
        "second generation must allocate in a fresh heap domain"
    );
    for (ud, token) in &second_created {
        let handle = ResourceHandle::from_raw(*token as u64).unwrap();
        vm.execution_scope()
            .resources()
            .validate_resource_type_key(handle, &LuaUserdataResource::key())
            .unwrap();
        assert!(heap::with_heap(&mut vm.host_context(), |h| Ok(h.userdata_alive(*ud))).unwrap());
    }
    let (second_stats, _, second_resources) = snapshot(&mut vm);
    assert_eq!(second_stats.live_nodes, first_stats.live_nodes);
    assert_eq!(second_stats.collections, first_stats.collections);
    assert_eq!(second_resources, first_resources);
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
    assert_eq!(actual.fingerprint().as_u64(), 0x0246_8956_7c64_7b8d);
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
    // General-entry Lua lowers through the canonical owner value/table/call
    // catalogs rather than the historical 6-import sealed slice. Verify every
    // emitted import against its exact Core schema and live dispatch.
    let value_cat = super::host_owner::value_catalog().unwrap();
    let table_cat = super::host_owner::table_catalog().unwrap();
    let call_cat = super::host_owner::call_catalog().unwrap();
    assert!(std::ptr::eq(
        value_cat.functions(),
        super::host_owner::value_catalog().unwrap().functions()
    ));
    assert!(std::ptr::eq(
        table_cat.functions(),
        super::host_owner::table_catalog().unwrap().functions()
    ));
    assert!(std::ptr::eq(
        call_cat.functions(),
        super::host_owner::call_catalog().unwrap().functions()
    ));
    assert!(!emitted.imports.is_empty());
    assert_eq!(emitted.imports.len(), emitted.host_import_schemas().len());
    let mut saw_value = false;
    let mut saw_table = false;
    let mut saw_call = false;
    let mut saw_table_new = false;
    let mut saw_set_meta = false;
    let mut saw_collect = false;
    for (import, schema) in emitted.imports.iter().zip(emitted.host_import_schemas()) {
        let schema = schema
            .as_ref()
            .unwrap_or_else(|| panic!("general-entry import {} missing exact schema", import.name));
        let owner_cat = if import.name.starts_with("lua_value::") {
            saw_value = true;
            &value_cat
        } else if import.name.starts_with("lua_table::") {
            saw_table = true;
            saw_table_new |= import.name == "lua_table::new";
            &table_cat
        } else if import.name.starts_with("lua_call::") {
            saw_call = true;
            saw_set_meta |= import.name == "lua_call::guest_set_meta";
            saw_collect |= import.name == "lua_call::guest_collect";
            &call_cat
        } else {
            panic!("unexpected general-entry import catalog: {}", import.name);
        };
        let functions = owner_cat.functions_named(&import.name);
        assert_eq!(functions.len(), 1, "{}", import.name);
        assert_eq!(
            usize::from(import.arity),
            functions[0].params.len(),
            "{}",
            import.name
        );
        assert_eq!(
            schema,
            &HostImportSchema::from_function(owner_cat, functions[0]),
            "exact Core schema mismatch for {}",
            import.name
        );
    }
    assert!(
        saw_value && saw_table && saw_call && saw_table_new && saw_set_meta && saw_collect,
        "general-entry weak-self-cycle program must exercise value/table/call catalogs"
    );
    let mut emitted_vm = Vm::new_with_jit_config(
        emitted,
        vm::JitConfig {
            enabled: false,
            ..Default::default()
        },
    );
    registry().bind_vm_cached(&mut emitted_vm).unwrap();
    install(&mut emitted_vm, Collection::Enabled).unwrap();
    run_to_halted_bounded(&mut emitted_vm, 1_000, 128);
    assert_eq!(
        Collection::product_values(&mut emitted_vm).unwrap(),
        vec![Value::Float(1.0)],
        "weak-self-cycle general-entry dispatch must preserve rawlen(weak) == 1"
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

/// One weak-key table collected twice in one production VM. The held key has a
/// guest root and stores the string `held`; the other key is reachable only
/// through the strong value stored under it. Deleting that value's `back`
/// field between the rounds is the only difference between the two groups, and
/// it decides whether the second collection selects the transient key.
#[test]
fn weak_key_value_back_reference_selects_the_key_for_a_second_collection() {
    for cut in [false, true] {
        let label = if cut { "cut" } else { "keep" };
        // 0 metatable, 1 weak-key table, 2 externally held key,
        // 3 transient key, 4 strong value that optionally points back.
        let mut code = Code::default();
        for local in 0..5u8 {
            code.table(local);
        }
        code.load(0);
        code.constant(Value::string("__mode"));
        code.constant(Value::string("k"));
        code.host(EDGE);
        code.ignore();
        code.load(1);
        code.load(0);
        code.host(METATABLE);
        code.ignore();
        code.load(1);
        code.load(2);
        code.constant(Value::string("held"));
        code.host(EDGE);
        code.ignore();
        code.load(1);
        code.load(3);
        code.load(4);
        code.host(EDGE);
        code.ignore();
        code.table_edge(4, Value::string("back"), 3);

        // Round one: the weak table, its metatable and the held key are the
        // whole guest root packet. Only the value's `back` edge keeps the
        // transient key reachable.
        code.roots(&[0, 1, 2]);
        code.host(COLLECT);
        code.ignore();
        // The only graph difference between the groups is this delete.
        let resume = code.call_ips.len();
        if cut {
            code.edge(4, Value::string("back"), Value::Null);
            code.ignore();
        }
        code.roots(&[0, 1, 2]);
        code.host(COLLECT);
        code.ignore();
        // Read the held entry through the production object-key rawget.
        code.load(1);
        code.load(2);
        code.host(RAW_GET);

        let fuel = code.call_instructions[resume];
        let ip = code.call_ips[resume];
        let mut vm = pause_before_call(code.program(true), fuel, ip, Collection::Enabled);
        assert_eq!(vm.ip(), ip, "{label}: paused between the rounds");

        let before = heap_stats(&mut vm);
        assert_eq!(before.collections, 1, "{label}: first collection completed");
        assert!(!sweep_tail_pending(&mut vm), "{label}: no sweep is pending");
        assert_eq!(
            before.live_edges, 4,
            "{label}: two entries, the back edge and the mode field"
        );

        let weak = table_local(&mut vm, 1);
        let rooted = table_local(&mut vm, 2);
        let transient = table_local(&mut vm, 3);
        let back = table_local(&mut vm, 4);
        let rooted_identity = local_table_identity(&mut vm, 2).expect("the held key is issued");
        let transient_identity =
            local_table_identity(&mut vm, 3).expect("the transient key is issued");

        let entries = next_table_entries(&mut vm, weak);
        assert_eq!(entries.len(), 2, "{label}: round one keeps both entries");
        let mut keys = Vec::new();
        for (key, value) in entries {
            keys.push(key);
            if key == rooted {
                assert_eq!(value, Value::string("held"), "{label}: held entry");
            } else if key == transient {
                assert_eq!(
                    table_of_value(&mut vm, &value),
                    back,
                    "{label}: the entry value is the strong table"
                );
            } else {
                panic!("{label}: unexpected weak key {key:?}");
            }
        }
        assert!(
            keys.contains(&rooted) && keys.contains(&transient),
            "{label}: the iteration reports both real table keys"
        );
        assert_eq!(
            named_table_edge(&mut vm, 4, "back"),
            Some(transient),
            "{label}: the value points back at its own key"
        );

        // Resume the same VM at the exact instruction after the sample.
        vm.set_fuel(1_000);
        assert_eq!(
            vm.run().unwrap(),
            VmStatus::Halted,
            "{label}: the second collection halts the resumed VM"
        );
        assert_eq!(
            vm.stack(),
            &[Value::string("held")],
            "{label}: the production rawget reads the held entry"
        );

        let after = heap_stats(&mut vm);
        assert_eq!(after.collections, 2, "{label}: exactly two collections");
        assert!(
            !sweep_tail_pending(&mut vm),
            "{label}: no sweep is pending after round two"
        );
        assert_eq!(
            local_table_identity(&mut vm, 2),
            Some(rooted_identity),
            "{label}: the held key keeps its original slot"
        );

        let entries = next_table_entries(&mut vm, weak);
        if cut {
            assert_eq!(
                after.live_edges, 2,
                "{label}: only the held entry and the mode field remain"
            );
            assert_eq!(
                entries.len(),
                1,
                "{label}: the uncoupled key's entry is gone"
            );
            assert_eq!(entries[0].0, rooted, "{label}: the surviving key");
            assert_eq!(
                entries[0].1,
                Value::string("held"),
                "{label}: the surviving value"
            );
            assert_eq!(
                local_table_identity(&mut vm, 3),
                None,
                "{label}: the transient key's original handle expired"
            );
            assert!(
                table_alive(&mut vm, back),
                "{label}: the strong value outlives its key one round"
            );
            assert_eq!(
                named_table_edge(&mut vm, 4, "back"),
                None,
                "{label}: the deleted back edge stays deleted"
            );
        } else {
            assert_eq!(
                after.live_edges, 4,
                "{label}: both entries and the back edge remain"
            );
            assert_eq!(entries.len(), 2, "{label}: round two keeps both entries");
            let mut keys = Vec::new();
            for (key, value) in entries {
                keys.push(key);
                if key == rooted {
                    assert_eq!(value, Value::string("held"), "{label}: held entry");
                } else if key == transient {
                    assert_eq!(
                        table_of_value(&mut vm, &value),
                        back,
                        "{label}: the entry value is the strong table"
                    );
                } else {
                    panic!("{label}: unexpected weak key {key:?}");
                }
            }
            assert!(
                keys.contains(&rooted) && keys.contains(&transient),
                "{label}: round two reports both real table keys"
            );
            assert_eq!(
                local_table_identity(&mut vm, 3),
                Some(transient_identity),
                "{label}: the transient key keeps its original slot"
            );
            assert_eq!(
                named_table_edge(&mut vm, 4, "back"),
                Some(transient),
                "{label}: the value still points back at its own key"
            );
        }
    }
}

fn local_table_identity(vm: &mut Vm, local: usize) -> Option<(u64, u32, u32)> {
    let value = vm.locals()[local].clone();
    table_identity(vm, &value)
}

fn named_table_edge(vm: &mut Vm, local: usize, name: &str) -> Option<TableRef> {
    let value = vm.locals()[local].clone();
    let host = vm.host_context();
    let heap = host.scope_state::<LuaHeap>().unwrap();
    let GuestClass::Table(table) = heap.guest_class(&value) else {
        panic!("local {local} is not an issued table")
    };
    heap.named_edge(table, name).unwrap()
}

fn next_table_entries(vm: &mut Vm, owner: TableRef) -> Vec<(TableRef, Value)> {
    let mut host = vm.host_context();
    heap::with_heap(&mut host, |heap| {
        let mut entries = Vec::new();
        let mut cursor = Value::Null;
        for _ in 0..8 {
            let Some((key, value)) = heap.next_guest(owner, &cursor)? else {
                return Ok(entries);
            };
            let GuestClass::Table(table) = heap.guest_class(&key) else {
                panic!("weak-key entry key is not an issued table: {key:?}")
            };
            entries.push((table, value));
            cursor = key;
        }
        panic!("weak-key table iteration did not reach its tail")
    })
    .expect("weak-key table iteration")
}

fn sweep_tail_pending(vm: &mut Vm) -> bool {
    let mut host = vm.host_context();
    heap::saved_sweep_tail(&mut host).expect("tail query")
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

const PACK: &str = "lua_internal::pack_table";
const PACK_TEXT: &str = "lua_internal::pack_table_text";

fn pack_call(code: &mut Code, values: Value, n: f64, dest: u8) -> usize {
    code.constant(values);
    code.constant(Value::Float(n));
    let call = code.call_ips.len();
    code.call(NAMES.len() as u16, 2);
    code.op(OpCode::Stloc, dest);
    call
}

fn pack_program(code: Code) -> Program {
    pack_program_for(code, PACK)
}

fn pack_program_for(code: Code, name: &str) -> Program {
    let mut program = code.program(true);
    let mut schemas: Vec<_> = program
        .host_import_schemas()
        .iter()
        .cloned()
        .map(Option::unwrap)
        .collect();
    let mut builder = HostApiBuilder::new();
    builder.function(HostFunctionSchema::with_return(
        name,
        vec![
            HostParamSchema::value("values", HostTypeSchema::Unknown),
            HostParamSchema::value("n", HostTypeSchema::Float),
        ],
        HostTypeSchema::Unknown,
    ));
    let catalog = builder.build().unwrap();
    schemas.push(HostImportSchema::from_function(
        &catalog,
        catalog.function(name).unwrap(),
    ));
    program.imports.push(HostImport {
        name: name.into(),
        arity: 2,
        return_type: ValueType::Unknown,
    });
    program.with_host_import_schemas(schemas).unwrap()
}

fn pack_pause(code: Code, values: Value, n: f64, dest: u8) -> Vm {
    pack_pause_for(code, values, n, dest, PACK)
}

fn pack_pause_for(mut code: Code, values: Value, n: f64, dest: u8, name: &str) -> Vm {
    let call = pack_call(&mut code, values, n, dest);
    let (fuel, ip) = (code.call_instructions[call], code.call_ips[call]);
    pause_before_final_call(pack_program_for(code, name), fuel, ip)
}

fn assert_pack_refused(vm: &mut Vm, dest: usize, reason: &str) {
    let (tail, stats, scheduler, frame) = tail_contract(vm);
    let resources = vm.host_context().resource_count();
    let progress = safepoint_progress(vm);
    let previous = vm.locals().get(dest).cloned().unwrap_or(Value::Null);
    vm.clear_fuel();
    assert_host_error(vm, reason);
    let (after_tail, after, after_scheduler, after_frame) = tail_contract(vm);
    assert_eq!(
        (
            after.live_nodes,
            after.live_edges,
            after.live_roots,
            after.collections,
            after.edge_slots
        ),
        (
            stats.live_nodes,
            stats.live_edges,
            stats.live_roots,
            stats.collections,
            stats.edge_slots
        )
    );
    assert_eq!(
        (after_tail, after_scheduler, after_frame),
        (tail, scheduler, frame)
    );
    assert_eq!(vm.host_context().resource_count(), resources);
    assert_eq!(safepoint_progress(vm), progress);
    assert_eq!(
        vm.locals().get(dest).cloned().unwrap_or(Value::Null),
        previous
    );
}

#[test]
fn pack_table_capacity_preflight_is_atomic() {
    for (name, values, needed) in [
        (PACK, vec![Value::Null; 32], 1),
        (
            PACK,
            vec![Value::Float(10.0), Value::Null, Value::Float(20.0)],
            3,
        ),
        (
            PACK_TEXT,
            vec![Value::string(""), Value::Null, Value::string("a\0b")],
            3,
        ),
    ] {
        for room in [needed - 1, needed] {
            let mut code = Code::default();
            code.table(0);
            let mut vm = pack_pause_for(
                code,
                Value::array(values.clone()),
                values.len() as f64,
                1,
                name,
            );
            let owner = table_local(&mut vm, 0);
            heap::with_heap(&mut vm.host_context(), |heap| {
                let mut occupied = heap.limits_for_test().edges - room;
                for batch in 0.. {
                    let table = if batch == 0 { owner } else { heap.alloc()? };
                    let count = occupied.min(512);
                    for key in 1..=count {
                        heap.set_number_scalar(table, f64::from(key), Value::Float(7.0))?;
                    }
                    occupied -= count;
                    if occupied == 0 {
                        break;
                    }
                }
                heap.note_safepoint_commit();
                Ok(())
            })
            .unwrap();
            let before = heap_stats(&mut vm);
            if room < needed {
                assert_pack_refused(&mut vm, 1, "lua heap edge capacity");
                assert_eq!(heap_stats(&mut vm), before);
                assert_eq!(number_value(&mut vm, 0, 1.0), Value::Float(7.0));
            } else {
                vm.clear_fuel();
                assert_eq!(vm.run().unwrap(), VmStatus::Halted);
                assert_eq!(
                    named_value(&mut vm, 1, "n"),
                    Value::Float(values.len() as f64)
                );
                assert_eq!(heap_stats(&mut vm).live_edges, before.live_edges + needed);
                for (offset, expected) in values.iter().enumerate() {
                    assert_eq!(&number_value(&mut vm, 1, (offset + 1) as f64), expected);
                }
            }
        }
    }
}

#[test]
fn pack_table_registration_failure_rolls_back() {
    for (name, value) in [(PACK, Value::Float(10.0)), (PACK_TEXT, Value::string("猫"))] {
        let mut code = Code::default();
        code.table(0);
        let mut vm = pack_pause_for(code, Value::array(vec![value]), 1.0, 1, name);
        let seed = table_local(&mut vm, 0);
        root_graph(&mut vm, &[seed], 1);
        let filler = vm.host_context().push_resource(QuotaFill).unwrap().handle();
        fill_resource_table(
            &mut vm.host_context(),
            vm::resource::handle::DEFAULT_MAX_RESOURCES,
        );
        // The existing registration rollback preserves occupancy and roots, but
        // may leave a new free slot at a higher generation.
        assert_pack_refused(&mut vm, 1, "resource_limit_exceeded");
        let mut host = vm.host_context();
        host.close_resource::<QuotaFill>(filler, vm::ResourceCloseReason::Requested)
            .unwrap();
        let next = heap::publish_guest(&mut host).unwrap();
        let table = table_of_value(&mut vm, &next);
        assert_eq!(table.slot(), 1);
        assert!(table.generation() > seed.generation());
    }
}

#[test]
fn pack_table_keeps_saved_sweep_and_trigger_isolated() {
    let payload = || Value::array(vec![Value::Float(10.0), Value::Null, Value::Float(20.0)]);
    for name in [PACK, PACK_TEXT] {
        let last = if name == PACK {
            Value::Float(20.0)
        } else {
            Value::string("a\0b")
        };
        let values = || Value::array(vec![Value::Float(10.0), Value::Null, last.clone()]);
        for roots in [false, true] {
            let mut vm = pack_pause_for(strong_and_weak_graph(), values(), 3.0, 8, name);
            let weak = table_local(&mut vm, 3);
            root_graph(&mut vm, &[weak], 4);
            publish_release_tail(&mut vm);
            heap::with_heap(&mut vm.host_context(), |heap| {
                heap.note_safepoint_commit();
                Ok(())
            })
            .unwrap();
            let release = saved_tail(&mut vm).unwrap();
            assert_eq!(release.phase, SavedTailPhase::Release);
            if roots {
                for _ in 0..=release.dead_len {
                    assert!(matches!(resume_tail(&mut vm, 1), PublishedResume::Paused));
                }
                assert_eq!(saved_tail(&mut vm).unwrap().phase, SavedTailPhase::Roots);
                assert_pack_refused(&mut vm, 8, "lua sweep is still pending");
            } else {
                let (tail, before, scheduler, frame) = tail_contract(&mut vm);
                let progress = safepoint_progress(&mut vm);
                let meter = heap::copy_scan_meter(&mut vm.host_context()).unwrap();
                let resources = vm.host_context().resource_count();
                vm.clear_fuel();
                assert_eq!(vm.run().unwrap(), VmStatus::Halted);
                let (after_tail, after, after_scheduler, after_frame) = tail_contract(&mut vm);
                assert_eq!(
                    (after_tail, after_scheduler, after_frame),
                    (tail, scheduler, frame)
                );
                assert_eq!(
                    heap::copy_scan_meter(&mut vm.host_context()).unwrap(),
                    meter
                );
                assert_eq!(safepoint_progress(&mut vm), progress);
                assert_eq!(vm.host_context().resource_count(), resources + 1);
                assert_eq!(
                    (
                        after.live_nodes,
                        after.live_edges,
                        after.live_roots,
                        after.collections
                    ),
                    (
                        before.live_nodes + 1,
                        before.live_edges + 3,
                        before.live_roots,
                        before.collections
                    )
                );
                let table = table_local(&mut vm, 8);
                assert!(!heap::table_marked(&vm.host_context(), table));
                assert!(!saved_tail_releases(&mut vm, table));
                assert_eq!(number_value(&mut vm, 8, 3.0), last);
            }
        }
    }

    let mut vm = pack_pause(Code::default(), payload(), 3.0, 0);
    {
        let mut host = vm.host_context();
        let userdata = heap::publish_userdata(&mut host).unwrap();
        heap::with_heap(&mut host, |heap| {
            let metatable = heap.alloc()?;
            heap.install_userdata_gc(
                userdata,
                metatable,
                Arc::new(vm::CallableValue {
                    prototype_id: 0,
                    kind: vm::CallableKind::Closure,
                    env: None,
                }),
            )
        })
        .unwrap();
        assert!(matches!(
            heap::collect_pending_finalizers(&mut host).unwrap(),
            PublishedBoundary::Published { .. }
        ));
    }
    assert_eq!(saved_tail(&mut vm).unwrap().phase, SavedTailPhase::Release);
    assert_pack_refused(&mut vm, 0, "lua sweep is still pending");
    assert_eq!(
        heap::pending_finalizer_published_count(&mut vm.host_context()).unwrap(),
        1
    );
}

#[test]
fn pack_text_validates_the_entire_payload_before_allocating() {
    const BAD_VALUE: &str = "pack_table_text requires finite floats, strings or nil";
    for (values, n, reason) in [
        (
            vec![Value::string("x"), Value::Float(f64::NAN)],
            2.0,
            BAD_VALUE,
        ),
        (
            vec![Value::string("x"), Value::Float(f64::INFINITY)],
            2.0,
            BAD_VALUE,
        ),
        (vec![Value::string("x"), Value::Bool(false)], 2.0, BAD_VALUE),
        (vec![Value::string("x"), Value::Int(1)], 2.0, BAD_VALUE),
        (
            vec![Value::string("x"), Value::array(vec![])],
            2.0,
            BAD_VALUE,
        ),
        (
            vec![Value::string("x")],
            f64::NAN,
            "width or count mismatch",
        ),
        (vec![Value::string("x")], 2.0, "width or count mismatch"),
        (vec![Value::string(""); 33], 33.0, "width or count mismatch"),
        (
            vec![Value::Float(1.0), Value::Null],
            2.0,
            "requires at least one string",
        ),
    ] {
        let mut vm = pack_pause_for(Code::default(), Value::array(values), n, 0, PACK_TEXT);
        let before = heap_stats(&mut vm);
        assert_pack_refused(&mut vm, 0, reason);
        assert_eq!(heap_stats(&mut vm), before);
    }
}

#[test]
fn pack_text_accounts_for_nul_bytes_and_releases_payload_on_collection() {
    let run = |text: &str| {
        let mut vm = pack_pause_for(
            Code::default(),
            Value::array(vec![Value::string(text)]),
            1.0,
            0,
            PACK_TEXT,
        );
        let logical_bytes = |vm: &mut Vm| {
            heap::with_heap(&mut vm.host_context(), |heap| Ok(heap.logical_bytes())).unwrap()
        };
        let baseline = logical_bytes(&mut vm);
        vm.clear_fuel();
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        assert_eq!(number_value(&mut vm, 0, 1.0), Value::string(text));
        let stats = heap_stats(&mut vm);
        assert_eq!((stats.live_nodes, stats.live_edges), (1, 2));
        let charged = logical_bytes(&mut vm) - baseline;
        heap::collect(&mut vm.host_context()).unwrap();
        assert!(logical_bytes(&mut vm) - baseline < charged);
        let after = heap_stats(&mut vm);
        assert_eq!(
            (after.live_nodes, after.live_edges, after.collections),
            (0, 0, stats.collections + 1)
        );
        // A free node slot remains charged; the edge records and string
        // payload must be gone. Compare equal-sized graphs after collection.
        (charged, logical_bytes(&mut vm) - baseline)
    };
    let empty = run("");
    let nul = run("a\0b");
    assert_eq!(nul.0 - empty.0, 3);
    assert_eq!(nul.1, empty.1);
}

#[test]
fn pack_table_returns_fresh_issued_tables_and_absent_holes() {
    let values = Value::array(vec![
        Value::Null,
        Value::Float(10.0),
        Value::Null,
        Value::Float(20.0),
        Value::Null,
    ]);
    let mut code = Code::default();
    pack_call(&mut code, values.clone(), 5.0, 0);
    pack_call(&mut code, values, 5.0, 1);
    named_scalar(&mut code, 0, "n", Value::Float(9.0));
    let mut vm = bind(pack_program(code), Collection::Enabled);
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    let a = table_local(&mut vm, 0);
    let b = table_local(&mut vm, 1);
    assert_ne!(a, b);
    for table in [a, b] {
        heap::with_heap(&mut vm.host_context(), |heap| {
            assert_eq!(heap.metatable(table)?, None);
            for key in [1.0, 3.0, 5.0] {
                assert_eq!(heap.number_value(table, key)?, Value::Null);
            }
            assert_eq!(heap.number_value(table, 2.0)?, Value::Float(10.0));
            assert_eq!(heap.number_value(table, 4.0)?, Value::Float(20.0));
            Ok(())
        })
        .unwrap();
    }
    assert_eq!(heap_stats(&mut vm).live_edges, 6);
    assert_eq!(named_value(&mut vm, 0, "n"), Value::Float(9.0));
    assert_eq!(named_value(&mut vm, 1, "n"), Value::Float(5.0));
}

#[test]
fn pack_table_checks_payload_and_width_before_allocation() {
    for (value, n, reason) in [
        (Value::Bool(false), 0.0, "requires an array"),
        (
            Value::array(vec![Value::Float(f64::INFINITY)]),
            1.0,
            "requires finite floats or nil",
        ),
        (
            Value::array(vec![Value::string("10")]),
            1.0,
            "requires finite floats or nil",
        ),
        (
            Value::array(vec![Value::Int(10)]),
            1.0,
            "requires finite floats or nil",
        ),
        (
            Value::array(vec![Value::Null]),
            f64::NAN,
            "width or count mismatch",
        ),
        (
            Value::array(vec![Value::Null]),
            2.0,
            "width or count mismatch",
        ),
        (
            Value::array(vec![Value::Null; 33]),
            33.0,
            "width or count mismatch",
        ),
    ] {
        let mut vm = pack_pause(Code::default(), value, n, 0);
        let before = heap_stats(&mut vm);
        assert_pack_refused(&mut vm, 0, reason);
        assert_eq!(heap_stats(&mut vm), before);
    }
    for width in [0, 1, 16, 17, 32] {
        let mut code = Code::default();
        let mut values = vec![Value::Null; width];
        if width >= 16 {
            values[width - 1] = Value::Float(20.0);
        }
        pack_call(&mut code, Value::array(values), width as f64, 0);
        let mut vm = bind(pack_program(code), Collection::Enabled);
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        assert_eq!(named_value(&mut vm, 0, "n"), Value::Float(width as f64));
        assert_eq!(
            heap_stats(&mut vm).live_edges,
            if width >= 16 { 2 } else { 1 }
        );
        if width >= 16 {
            assert_eq!(number_value(&mut vm, 0, width as f64), Value::Float(20.0));
        }
    }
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

// ---------------------------------------------------------------------------
// The first numeric-scalar write during a saved Release tail.
// ---------------------------------------------------------------------------

/// Fuel budget and byte ip of the last emitted host call. A graph builder
/// ends with the write under test, so the pair names the exact SetEdge
/// dispatch that must observe the saved tail.
fn final_call_pause(code: &Code) -> (u64, usize) {
    (
        *code
            .call_instructions
            .last()
            .expect("the graph ends with a host call"),
        *code
            .call_ips
            .last()
            .expect("the graph ends with a host call"),
    )
}

/// Runs a bound VM up to the exact instruction before `ip`. The first
/// candidate is the static instruction count; the neighbours cover a VM that
/// charges the boundary instruction differently.
fn pause_before_final_call(program: Program, fuel: u64, ip: usize) -> Vm {
    pause_before_call(program, fuel, ip, Collection::Enabled)
}

fn pause_before_call(program: Program, fuel: u64, ip: usize, collection: Collection) -> Vm {
    let mut last = None;
    for candidate in [
        fuel,
        fuel.saturating_sub(1),
        fuel + 1,
        fuel.saturating_sub(2),
        fuel + 2,
    ] {
        let mut vm = bind(program.clone(), collection);
        vm.set_fuel_check_interval(1).unwrap();
        vm.set_fuel(candidate);
        let status = vm.run().unwrap();
        if status == VmStatus::Yielded && vm.ip() == ip {
            assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
            return vm;
        }
        last = Some((candidate, status, vm.ip()));
    }
    panic!("no fuel budget paused immediately before {ip}: {last:?}");
}

fn table_local(vm: &mut Vm, local: usize) -> TableRef {
    let value = vm.locals()[local].clone();
    table_of_value(vm, &value)
}

fn table_of_value(vm: &mut Vm, value: &Value) -> TableRef {
    let host = vm.host_context();
    let heap = host.scope_state::<LuaHeap>().unwrap();
    match heap.guest_class(value) {
        GuestClass::Table(table) => table,
        _ => panic!("expected an issued table, got {value:?}"),
    }
}

fn root_graph(vm: &mut Vm, roots: &[TableRef], width: u32) {
    let mut host = vm.host_context();
    heap::with_heap(&mut host, |heap| {
        let frame = heap.enter_roots(width)?;
        for (index, table) in roots.iter().enumerate() {
            heap.write_root(frame, u32::try_from(index).unwrap(), *table)?;
        }
        Ok(())
    })
    .expect("root frame");
}

fn heap_stats(vm: &mut Vm) -> HeapStats {
    let mut host = vm.host_context();
    heap::stats(&mut host).expect("heap stats")
}

fn saved_tail(vm: &mut Vm) -> Option<SavedTailState> {
    let mut host = vm.host_context();
    heap::saved_tail_state(&mut host).expect("witnessed tail")
}

fn clear_meter(vm: &mut Vm) {
    let mut host = vm.host_context();
    let _ = heap::take_scan_meter(&mut host).expect("scan meter");
}

/// Marks from the test's roots and stops at the published Release tail.
/// Returns the Owners window counts and the unchanged completed count.
fn publish_release_tail(vm: &mut Vm) -> (u64, u64, u32) {
    let mut host = vm.host_context();
    let completed = heap::stats(&mut host).expect("stats").collections;
    let published = heap::collect_until_published(&mut host).expect("publish");
    let PublishedBoundary::Published {
        window_heads,
        window_edges,
    } = published
    else {
        panic!("publish must stop before release, got {published:?}");
    };
    assert_eq!(
        heap::stats(&mut host).expect("stats").collections,
        completed,
        "publication must not complete a collection"
    );
    (window_heads, window_edges, completed)
}

/// Six issued tables: 0 is the write target, 1 and 2 are one strong chain,
/// 3 observes them weakly, 4 is the mode table, 5 is the weak-only orphan.
fn strong_and_weak_graph() -> Code {
    let mut code = Code::default();
    for local in 0..=5u8 {
        code.table(local);
    }
    named_scalar(&mut code, 4, "__mode", Value::string("v"));
    attach_metatable(&mut code, 3, 4);
    code.table_edge(1, Value::string("link"), 2);
    code.table_edge(3, Value::string("orphan"), 5);
    code.table_edge(3, Value::string("a"), 1);
    code
}

fn write_mode_table_after_owner_scan(initial_mode: Value) {
    let mut code = Code::default();
    for local in 0..5 {
        code.table(local);
    }
    named_scalar(&mut code, 0, "pending", Value::Bool(true));
    named_scalar(&mut code, 1, "scanned", Value::Bool(true));
    if initial_mode != Value::Null {
        named_scalar(&mut code, 1, "__mode", initial_mode.clone());
    }
    code.table_edge(2, Value::string("child"), 3);
    let mut vm = bind(code.program(true), Collection::Enabled);
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    let [sentinel, owner, target, child, orphan] = [0, 1, 2, 3, 4].map(|i| table_local(&mut vm, i));
    // Gray visits the last root first. The sentinel's open cursor proves the
    // owner has been scanned and the write cannot be found by that scan.
    root_graph(&mut vm, &[sentinel, owner], 2);
    let mut host = vm.host_context();
    heap::open_fixed_step(&mut host).unwrap();
    assert!((0..64).any(|_| {
        assert_eq!(
            heap::step_fixed_frames(&mut host, 1).unwrap(),
            StepOutcome::Paused { tail: false }
        );
        heap::saved_mark_watch(&host)
            .is_some_and(|mark| mark.phase == "gray" && mark.cursor_owner == Some(sentinel.slot()))
    }));
    assert!(heap::table_marked(&host, owner));
    assert!(!heap::table_in_gray(&host, owner));
    assert!(!heap::table_marked(&host, target));
    assert!(!heap::table_marked(&host, child));

    heap::with_heap(&mut host, |heap| {
        assert_eq!(heap.named_value(owner, "__mode")?, initial_mode);
        heap.set_named_edge(owner, "__mode", target)?;
        assert_eq!(heap.named_edge(owner, "__mode")?, Some(target));
        Ok(())
    })
    .unwrap();
    assert!(matches!(
        heap::step_fixed_frames(&mut host, 128).unwrap(),
        StepOutcome::Published { .. }
    ));
    assert!(matches!(
        heap::step_fixed_frames(&mut host, 128).unwrap(),
        StepOutcome::Completed(_)
    ));
    heap::with_heap(&mut host, |heap| {
        assert_eq!(heap.stats().collections, 1);
        assert!(!heap.alive(orphan));
        assert!(
            heap.alive(target),
            "table written to __mode must survive the same collection"
        );
        assert!(heap.alive(child), "marking must also reach the child");
        assert_eq!(heap.named_edge(owner, "__mode")?, Some(target));
        assert_eq!(heap.named_edge(target, "child")?, Some(child));
        Ok(())
    })
    .unwrap();
}

#[test]
fn parked_mark_mode_table_insert_keeps_target_alive() {
    write_mode_table_after_owner_scan(Value::Null);
}

#[test]
fn parked_mark_mode_table_replacement_keeps_target_alive() {
    write_mode_table_after_owner_scan(Value::string("v"));
}

/// A real saved mark stops at the sentinel, after the only rooted owner that
/// can reach the newly written graph has finished scanning. VM locals are
/// merely carriers: only the explicitly installed heap roots are traced.
fn barrier_matrix_vm() -> (Vm, TableRef, TableRef, TableRef, TableRef, TableRef) {
    let mut code = Code::default();
    for slot in 0..5 {
        code.table(slot);
    }
    named_scalar(&mut code, 0, "pending", Value::Bool(true));
    named_scalar(&mut code, 1, "scanned", Value::Bool(true));
    let mut vm = run(code);
    let [sentinel, owner, target, child, orphan] = [0, 1, 2, 3, 4].map(|i| table_local(&mut vm, i));
    root_graph(&mut vm, &[sentinel, owner], 6);
    heap::with_heap(&mut vm.host_context(), |heap| {
        heap.set_named_edge(target, "child", child)
    })
    .unwrap();
    (vm, sentinel, owner, target, child, orphan)
}

fn barrier_matrix_pause(host: &mut HostContext<'_>, sentinel: TableRef, owner: TableRef) {
    heap::open_fixed_step(host).unwrap();
    assert!((0..128).any(|_| {
        assert_eq!(
            heap::step_fixed_frames(host, 1).unwrap(),
            StepOutcome::Paused { tail: false }
        );
        heap::saved_mark_watch(host).is_some_and(|mark| {
            mark.phase == "gray"
                && mark.cursor_owner == Some(sentinel.slot())
                && mark.cursor_index.is_some()
        })
    }));
    assert!(heap::table_marked(host, owner));
    assert!(!heap::table_in_gray(host, owner));
}

fn barrier_matrix_finish(host: &mut HostContext<'_>) {
    assert!(matches!(
        heap::step_fixed_frames(host, 512).unwrap(),
        StepOutcome::Published { .. }
    ));
    assert!(matches!(
        heap::step_fixed_frames(host, 512).unwrap(),
        StepOutcome::Completed(_)
    ));
}

fn barrier_matrix_cursor(host: &HostContext<'_>) -> (&'static str, Option<u32>, Option<u32>) {
    let mark = heap::saved_mark_watch(host).unwrap();
    (mark.phase, mark.cursor_owner, mark.cursor_index)
}

#[derive(Clone, Copy)]
enum MatrixTableKey {
    Field(u32),
    Name(&'static str),
    Number,
    Object,
    Closure,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MatrixWrite {
    Insert,
    Replace,
    Reinsert,
    Refill,
    RefillScalar,
    Scalar,
}

fn barrier_matrix_table_value(key: MatrixTableKey, write: MatrixWrite) {
    use MatrixTableKey::*;
    use MatrixWrite::*;
    let (mut vm, sentinel, owner, target, child, orphan) = barrier_matrix_vm();
    let mut host = vm.host_context();
    let (object, closure) =
        heap::with_heap(&mut host, |heap| Ok((heap.alloc()?, heap.alloc_closure()?))).unwrap();
    let store = |heap: &mut LuaHeap, target| match key {
        Field(field) => heap.set_edge(owner, field, target),
        Name(name) => heap.set_named_edge(owner, name, target),
        Number => heap.set_number_edge(owner, 1.0, target),
        Object => heap.set_object_edge(owner, object, target),
        Closure => heap.set_closure_key_edge(owner, closure, target),
    };
    let clear = |heap: &mut LuaHeap| match key {
        Field(field) => heap.set_field_scalar(owner, field, Value::Null),
        Name(name) => heap.set_named_scalar(owner, name, Value::Null),
        Number => heap.clear_number_edge(owner, 1.0),
        Object => heap.clear_object_edge(owner, object),
        Closure => heap.clear_closure_key(owner, closure),
    };
    let refill = matches!(write, Refill | RefillScalar);
    let scalar = matches!(write, Scalar | RefillScalar);
    if refill {
        // Let real weak publication leave a gap. Root the incoming graph only
        // for this setup collection, then remove that temporary root.
        let (frame, mt, old) = heap::with_heap(&mut host, |heap| {
            let frame = heap.current_frame().unwrap();
            heap.write_root(frame, 2, target)?;
            heap.write_root(frame, 3, orphan)?;
            let mt = heap.alloc()?;
            heap.set_mode_scalar(mt, Value::string("v"))?;
            heap.set_metatable(owner, Some(mt))?;
            let old = heap.alloc()?;
            store(heap, old)?;
            Ok((frame, mt, old))
        })
        .unwrap();
        heap::open_fixed_step(&mut host).unwrap();
        barrier_matrix_finish(&mut host);
        heap::with_heap(&mut host, |heap| {
            assert!(!heap.alive(old));
            assert_eq!(heap.scan_meter().weak_values_cleared, 1);
            assert_eq!(heap.metatable(owner)?, Some(mt));
            heap.set_metatable(owner, None)?;
            heap.clear_root(frame, 2)?;
            heap.clear_root(frame, 3)
        })
        .unwrap();
    } else if matches!(write, Replace | Reinsert) {
        heap::with_heap(&mut host, |heap| {
            let old = heap.alloc()?;
            store(heap, old)
        })
        .unwrap();
    }
    barrier_matrix_pause(&mut host, sentinel, owner);
    assert!(!heap::table_marked(&host, target));
    assert!(!heap::table_marked(&host, child));
    let cursor = barrier_matrix_cursor(&host);
    let (marks, expected) = heap::with_heap(&mut host, |heap| {
        let before = heap.scan_meter();
        if write == Reinsert {
            clear(heap)?;
        }
        if scalar {
            match key {
                Object => heap.set_object_scalar(owner, object, Value::string("live"))?,
                Closure => heap.set_closure_key_scalar(owner, closure, Value::string("live"))?,
                _ => unreachable!(),
            }
        } else {
            store(heap, target)?;
        }
        let after = heap.scan_meter();
        assert_eq!(after.outgoing_edge_checks, before.outgoing_edge_checks);
        let mark_key = matches!(key, Object | Closure)
            && matches!(write, Insert | Refill | RefillScalar | Scalar);
        Ok((
            after.parked_barrier_marks - before.parked_barrier_marks,
            u64::from(mark_key) + u64::from(!scalar),
        ))
    })
    .unwrap();
    assert_eq!(barrier_matrix_cursor(&host), cursor);
    barrier_matrix_finish(&mut host);
    heap::with_heap(&mut host, |heap| {
        assert!(!heap.alive(orphan));
        if !scalar {
            assert!(
                heap.alive(target),
                "written table was reclaimed in the same collection"
            );
            assert!(heap.alive(child), "written table's child was reclaimed");
        }
        if matches!(key, Object) {
            assert!(heap.alive(object), "written object key was reclaimed");
        }
        if matches!(key, Closure) {
            assert!(
                heap.closure_alive(closure),
                "written closure key was reclaimed"
            );
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(
        marks, expected,
        "barrier must queue only the newly strong white endpoints"
    );
}

macro_rules! barrier_matrix_cases {
    ($($test:ident: $key:expr, $write:ident;)*) => {$(
        #[test]
        fn $test() {
            barrier_matrix_table_value($key, MatrixWrite::$write);
        }
    )*};
}

barrier_matrix_cases! {
    barrier_matrix_field_insert: MatrixTableKey::Field(41), Insert;
    barrier_matrix_field_replace: MatrixTableKey::Field(41), Replace;
    barrier_matrix_field_reinsert: MatrixTableKey::Field(41), Reinsert;
    barrier_matrix_reserved_cell_field_table_replace: MatrixTableKey::Field(2), Replace;
    barrier_matrix_utf8_insert: MatrixTableKey::Name("field"), Insert;
    barrier_matrix_utf8_replace: MatrixTableKey::Name("field"), Replace;
    barrier_matrix_utf8_reinsert: MatrixTableKey::Name("field"), Reinsert;
    barrier_matrix_utf8_refill: MatrixTableKey::Name("field"), Refill;
    barrier_matrix_number_insert: MatrixTableKey::Number, Insert;
    barrier_matrix_number_replace: MatrixTableKey::Number, Replace;
    barrier_matrix_number_reinsert: MatrixTableKey::Number, Reinsert;
    barrier_matrix_number_refill: MatrixTableKey::Number, Refill;
    barrier_matrix_object_insert: MatrixTableKey::Object, Insert;
    barrier_matrix_object_replace: MatrixTableKey::Object, Replace;
    barrier_matrix_object_reinsert: MatrixTableKey::Object, Reinsert;
    barrier_matrix_object_refill: MatrixTableKey::Object, Refill;
    barrier_matrix_object_refill_scalar: MatrixTableKey::Object, RefillScalar;
    barrier_matrix_object_scalar: MatrixTableKey::Object, Scalar;
    barrier_matrix_closure_key_insert: MatrixTableKey::Closure, Insert;
    barrier_matrix_closure_key_replace: MatrixTableKey::Closure, Replace;
    barrier_matrix_closure_key_reinsert: MatrixTableKey::Closure, Reinsert;
    barrier_matrix_closure_key_scalar: MatrixTableKey::Closure, Scalar;
    barrier_matrix_mode_field_reinsert: MatrixTableKey::Field(LuaHeap::MODE_FIELD), Reinsert;
    barrier_matrix_mode_field_refill: MatrixTableKey::Name("__mode"), Refill;
}

#[test]
fn barrier_matrix_object_reinsert_white_key() {
    let (mut vm, sentinel, owner, target, child, orphan) = barrier_matrix_vm();
    let mut host = vm.host_context();
    let (key, old) = heap::with_heap(&mut host, |heap| {
        let mt = heap.alloc()?;
        heap.set_mode_scalar(mt, Value::string("k"))?;
        heap.set_metatable(owner, Some(mt))?;
        let key = heap.alloc()?;
        let old = heap.alloc()?;
        heap.set_object_edge(owner, key, old)?;
        Ok((key, old))
    })
    .unwrap();
    barrier_matrix_pause(&mut host, sentinel, owner);
    assert!(heap::table_marked(&host, old));
    assert!(!heap::table_marked(&host, key), "the old key was weak");
    assert!(!heap::table_marked(&host, target));
    let cursor = barrier_matrix_cursor(&host);
    heap::with_heap(&mut host, |heap| {
        assert_eq!(heap.object_edge(owner, key)?, Some(old));
        heap.clear_object_edge(owner, key)?;
        assert_eq!(heap.object_edge(owner, key)?, None);
        heap.set_metatable(owner, None)?;
        let before = heap.scan_meter();
        heap.set_object_edge(owner, key, target)?;
        let after = heap.scan_meter();
        assert_eq!(heap.object_edge(owner, key)?, Some(target));
        assert_eq!(after.outgoing_edge_checks, before.outgoing_edge_checks);
        assert_eq!(after.parked_barrier_marks - before.parked_barrier_marks, 2);
        Ok(())
    })
    .unwrap();
    // Check before the owner rescan can hide a missed barrier.
    assert!(
        heap::table_marked(&host, key),
        "reinsertion shades the white key"
    );
    assert!(heap::table_marked(&host, target));
    assert!(!heap::table_marked(&host, child));
    assert_eq!(barrier_matrix_cursor(&host), cursor);
    barrier_matrix_finish(&mut host);
    heap::with_heap(&mut host, |heap| {
        assert!(heap.alive(key) && heap.alive(target) && heap.alive(child));
        assert!(!heap.alive(orphan));
        assert_eq!(heap.object_edge(owner, key)?, Some(target));
        Ok(())
    })
    .unwrap();
}

#[test]
fn barrier_matrix_known_weak_object_key() {
    let (mut vm, sentinel, owner, target, child, key) = barrier_matrix_vm();
    let mut host = vm.host_context();
    heap::with_heap(&mut host, |heap| {
        let mt = heap.alloc()?;
        heap.set_mode_scalar(mt, Value::string("k"))?;
        heap.set_metatable(owner, Some(mt))
    })
    .unwrap();
    barrier_matrix_pause(&mut host, sentinel, owner);
    assert!(!heap::table_marked(&host, key));
    assert!(!heap::table_marked(&host, target));
    let cursor = barrier_matrix_cursor(&host);
    heap::with_heap(&mut host, |heap| {
        let before = heap.scan_meter();
        heap.set_object_edge(owner, key, target)?;
        let after = heap.scan_meter();
        assert_eq!(heap.object_edge(owner, key)?, Some(target));
        assert_eq!(after.outgoing_edge_checks, before.outgoing_edge_checks);
        assert_eq!(after.parked_barrier_marks - before.parked_barrier_marks, 1);
        Ok(())
    })
    .unwrap();
    assert!(
        !heap::table_marked(&host, key),
        "known weak key stays white"
    );
    assert!(heap::table_marked(&host, target));
    assert!(!heap::table_marked(&host, child));
    assert_eq!(barrier_matrix_cursor(&host), cursor);
    barrier_matrix_finish(&mut host);
    heap::with_heap(&mut host, |heap| {
        assert!(
            !heap.alive(key),
            "weak key must clear in the same collection"
        );
        assert!(heap.alive(target) && heap.alive(child));
        Ok(())
    })
    .unwrap();
}

#[test]
fn barrier_matrix_field_insert_after_weak_drop() {
    const FIELD: u32 = 41;
    let (mut vm, sentinel, owner, target, child, _) = barrier_matrix_vm();
    let mut host = vm.host_context();
    let (frame, old) = heap::with_heap(&mut host, |heap| {
        let frame = heap.current_frame().unwrap();
        heap.write_root(frame, 2, target)?;
        let mt = heap.alloc()?;
        heap.set_mode_scalar(mt, Value::string("v"))?;
        heap.set_metatable(owner, Some(mt))?;
        let old = heap.alloc()?;
        heap.set_edge(owner, FIELD, old)?;
        assert_eq!(heap.edge(owner, FIELD)?, Some(old));
        Ok((frame, old))
    })
    .unwrap();
    heap::open_fixed_step(&mut host).unwrap();
    barrier_matrix_finish(&mut host);
    heap::with_heap(&mut host, |heap| {
        assert!(!heap.alive(old));
        assert_eq!(heap.edge(owner, FIELD)?, None);
        assert_eq!(heap.scan_meter().weak_values_cleared, 0, "no cursor gap");
        heap.set_metatable(owner, None)?;
        heap.clear_root(frame, 2)
    })
    .unwrap();
    barrier_matrix_pause(&mut host, sentinel, owner);
    assert!(!heap::table_marked(&host, target));
    let cursor = barrier_matrix_cursor(&host);
    heap::with_heap(&mut host, |heap| {
        heap.set_edge(owner, FIELD, target)?;
        assert_eq!(heap.edge(owner, FIELD)?, Some(target));
        Ok(())
    })
    .unwrap();
    assert_eq!(barrier_matrix_cursor(&host), cursor);
    assert!(!heap::table_marked(&host, child));
    barrier_matrix_finish(&mut host);
    heap::with_heap(&mut host, |heap| {
        assert!(heap.alive(target), "reinserted field target was reclaimed");
        assert!(heap.alive(child));
        assert_eq!(heap.edge(owner, FIELD)?, Some(target));
        Ok(())
    })
    .unwrap();
}

fn barrier_matrix_closure_key_after_weak_drop(mode: &str, key_survives: bool) {
    let (mut vm, sentinel, owner, target, child, _) = barrier_matrix_vm();
    let mut host = vm.host_context();
    let (frame, key, old, edge_slots) = heap::with_heap(&mut host, |heap| {
        let frame = heap.current_frame().unwrap();
        heap.write_root(frame, 2, target)?;
        let mt = heap.alloc()?;
        heap.set_mode_scalar(mt, Value::string(mode))?;
        heap.set_metatable(owner, Some(mt))?;
        let key = heap.alloc_closure()?;
        let old = heap.alloc()?;
        heap.set_closure_key_edge(owner, key, old)?;
        assert_eq!(heap.closure_key_edge(owner, key)?, Some(old));
        Ok((frame, key, old, heap.stats().edge_slots))
    })
    .unwrap();

    heap::open_fixed_step(&mut host).unwrap();
    assert!(matches!(
        heap::step_fixed_frames(&mut host, 512).unwrap(),
        StepOutcome::Published { .. }
    ));
    heap::with_heap(&mut host, |heap| {
        assert!(heap.slot_is_live(key.slot()) && heap.slot_is_live(old.slot()));
        assert_eq!(heap.closure_key_edge(owner, key)?, None);
        assert_eq!(
            heap.scan_meter().weak_values_cleared,
            0,
            "weak publication must not leave a closure-key cursor gap"
        );
        Ok(())
    })
    .unwrap();
    assert!(matches!(
        heap::step_fixed_frames(&mut host, 512).unwrap(),
        StepOutcome::Completed(_)
    ));

    let inserted_key = heap::with_heap(&mut host, |heap| {
        assert!(!heap.alive(old));
        assert_eq!(heap.closure_alive(key), key_survives);
        let inserted_key = if key_survives {
            assert_eq!(heap.closure_key_edge(owner, key)?, None);
            key
        } else {
            assert_eq!(
                heap.closure_key_edge(owner, key),
                Err(HeapError::StaleHandle)
            );
            heap.alloc_closure()?
        };
        heap.set_metatable(owner, None)?;
        heap.clear_root(frame, 2)?;
        // All other edge records survived. A different key must be able to
        // take the published record's slot without growing storage.
        heap.set_named_scalar(owner, "after-publish", Value::Bool(true))?;
        assert_eq!(
            heap.stats().edge_slots,
            edge_slots,
            "publication freed the record"
        );
        Ok(inserted_key)
    })
    .unwrap();

    barrier_matrix_pause(&mut host, sentinel, owner);
    assert!(!heap::table_marked(&host, target));
    let cursor = barrier_matrix_cursor(&host);
    let marks = heap::with_heap(&mut host, |heap| {
        let before = heap.scan_meter();
        assert_eq!(before.outgoing_gap_checks, 0);
        heap.set_closure_key_edge(owner, inserted_key, target)?;
        assert_eq!(heap.closure_key_edge(owner, inserted_key)?, Some(target));
        assert_eq!(
            heap.stats().edge_slots,
            edge_slots + 1,
            "the closure key must insert a new record, not refill a gap"
        );
        Ok(heap.scan_meter().parked_barrier_marks - before.parked_barrier_marks)
    })
    .unwrap();
    assert_eq!(barrier_matrix_cursor(&host), cursor);
    barrier_matrix_finish(&mut host);
    heap::with_heap(&mut host, |heap| {
        assert!(
            heap.closure_alive(inserted_key),
            "inserted key was reclaimed"
        );
        assert!(heap.alive(target), "inserted value was reclaimed");
        assert_eq!(heap.named_edge(target, "child")?, Some(child));
        assert!(heap.alive(child));
        assert_eq!(heap.closure_key_edge(owner, inserted_key)?, Some(target));
        Ok(())
    })
    .unwrap();
    assert_eq!(marks, 2, "the new edge must shade both white endpoints");
}

#[test]
fn barrier_matrix_closure_key_insert_after_weak_key_and_value_drop() {
    barrier_matrix_closure_key_after_weak_drop("kv", false);
}

#[test]
fn barrier_matrix_closure_key_insert_after_weak_value_drop_with_live_key() {
    barrier_matrix_closure_key_after_weak_drop("v", true);
}

#[test]
fn barrier_matrix_private_edges_drop_at_weak_value_publication() {
    const FIELD: u32 = 41;
    let (mut vm, sentinel, owner, target, child, _) = barrier_matrix_vm();
    let mut host = vm.host_context();
    let (closure, cell) = heap::with_heap(&mut host, |heap| {
        let mt = heap.alloc()?;
        heap.set_mode_scalar(mt, Value::string("v"))?;
        heap.set_metatable(owner, Some(mt))?;
        let closure = heap.alloc_closure()?;
        let cell = heap.alloc_upvalue()?;
        heap.set_upvalue_edge(closure, cell)?;
        heap.write_upvalue(cell, target)?;
        Ok((closure, cell))
    })
    .unwrap();
    barrier_matrix_pause(&mut host, sentinel, owner);
    assert!(!heap::table_marked(&host, target));
    let cursor = barrier_matrix_cursor(&host);
    heap::with_heap(&mut host, |heap| {
        let marks = heap.scan_meter().parked_barrier_marks;
        heap.set_closure_edge(owner, FIELD, closure)?;
        heap.set_cell_edge(owner, cell)?;
        assert_eq!(heap.closure_edge(owner, FIELD)?, closure);
        assert_eq!(heap.cell_edge(owner)?, cell);
        assert_eq!(heap.scan_meter().parked_barrier_marks, marks);
        Ok(())
    })
    .unwrap();
    assert_eq!(barrier_matrix_cursor(&host), cursor);
    assert!(matches!(
        heap::step_fixed_frames(&mut host, 512).unwrap(),
        StepOutcome::Published { .. }
    ));
    heap::with_heap(&mut host, |heap| {
        assert!(heap.slot_is_live(closure.slot()) && heap.slot_is_live(cell.slot()));
        assert_eq!(heap.closure_edge(owner, FIELD), Err(HeapError::StaleHandle));
        assert_eq!(heap.cell_edge(owner), Err(HeapError::StaleHandle));
        assert_eq!(
            heap.scan_meter().weak_values_cleared,
            0,
            "private edges must be removed without leaving cursor gaps"
        );
        Ok(())
    })
    .unwrap();
    assert!(matches!(
        heap::step_fixed_frames(&mut host, 512).unwrap(),
        StepOutcome::Completed(_)
    ));
    heap::with_heap(&mut host, |heap| {
        assert!(!heap.closure_alive(closure) && !heap.upvalue_alive(cell));
        assert!(!heap.alive(target) && !heap.alive(child));
        Ok(())
    })
    .unwrap();
}

fn barrier_matrix_private_value(is_cell: bool, replace: bool, weak_values: bool) {
    let (mut vm, sentinel, owner, target, child, orphan) = barrier_matrix_vm();
    let mut host = vm.host_context();
    let (closure, cell) = heap::with_heap(&mut host, |heap| {
        let closure = heap.alloc_closure()?;
        let cell = heap.alloc_upvalue()?;
        heap.set_upvalue_edge(closure, cell)?;
        heap.write_upvalue(cell, target)?;
        if weak_values {
            let mt = heap.alloc()?;
            heap.set_mode_scalar(mt, Value::string("v"))?;
            heap.set_metatable(owner, Some(mt))?;
        }
        if replace {
            if is_cell {
                let old = heap.alloc_upvalue()?;
                heap.set_cell_edge(owner, old)?;
            } else {
                let old = heap.alloc_closure()?;
                heap.set_closure_edge(owner, 41, old)?;
            }
        }
        Ok((closure, cell))
    })
    .unwrap();
    barrier_matrix_pause(&mut host, sentinel, owner);
    assert!(!heap::table_marked(&host, target));
    let cursor = barrier_matrix_cursor(&host);
    let marks = heap::with_heap(&mut host, |heap| {
        let before = heap.scan_meter().parked_barrier_marks;
        if is_cell {
            heap.set_cell_edge(owner, cell)?;
            assert_eq!(heap.cell_edge(owner)?, cell);
        } else {
            heap.set_closure_edge(owner, 41, closure)?;
            assert_eq!(heap.closure_edge(owner, 41)?, closure);
        }
        Ok(heap.scan_meter().parked_barrier_marks - before)
    })
    .unwrap();
    assert_eq!(barrier_matrix_cursor(&host), cursor);
    barrier_matrix_finish(&mut host);
    heap::with_heap(&mut host, |heap| {
        if weak_values {
            assert!(!heap.upvalue_alive(cell), "weak cell graph must clear");
        } else {
            assert!(heap.upvalue_alive(cell), "written cell was reclaimed");
        }
        assert_eq!(
            heap.closure_alive(closure),
            !is_cell && !weak_values,
            "closure retention must follow the stored edge"
        );
        assert_eq!(heap.alive(target), !weak_values);
        assert_eq!(heap.alive(child), !weak_values);
        assert!(!heap.alive(orphan));
        Ok(())
    })
    .unwrap();
    assert_eq!(marks, u64::from(!weak_values));
}

#[test]
fn barrier_matrix_private_closure_insert() {
    barrier_matrix_private_value(false, false, false);
}
#[test]
fn barrier_matrix_private_closure_replace() {
    barrier_matrix_private_value(false, true, false);
}
#[test]
fn barrier_matrix_private_cell_insert() {
    barrier_matrix_private_value(true, false, false);
}
#[test]
fn barrier_matrix_private_cell_replace() {
    barrier_matrix_private_value(true, true, false);
}

#[test]
fn barrier_matrix_private_closure_weak_value() {
    barrier_matrix_private_value(false, false, true);
}

#[test]
fn barrier_matrix_private_cell_weak_value() {
    barrier_matrix_private_value(true, false, true);
}

fn barrier_matrix_late_closure_key(mode: &str, retain_key: bool, retain_value: bool) {
    let (mut vm, sentinel, owner, target, child, _) = barrier_matrix_vm();
    let mut host = vm.host_context();
    let (mt, closure) = heap::with_heap(&mut host, |heap| {
        let mt = heap.alloc()?;
        heap.set_mode_scalar(mt, Value::string(mode))?;
        Ok((mt, heap.alloc_closure()?))
    })
    .unwrap();
    barrier_matrix_pause(&mut host, sentinel, owner);
    heap::with_heap(&mut host, |heap| heap.set_metatable(owner, Some(mt))).unwrap();
    assert_eq!(
        heap::step_fixed_frames(&mut host, 1).unwrap(),
        StepOutcome::Paused { tail: false }
    );
    let cursor = heap::saved_mark_watch(&host).unwrap();
    assert_eq!(cursor.phase, "mode-late");
    heap::with_heap(&mut host, |heap| {
        let before = heap.scan_meter();
        heap.set_closure_key_edge(owner, closure, target)?;
        assert_eq!(
            heap.scan_meter().parked_barrier_marks,
            before.parked_barrier_marks
        );
        Ok(())
    })
    .unwrap();
    assert_eq!(heap::saved_mark_watch(&host), Some(cursor));
    barrier_matrix_finish(&mut host);
    heap::with_heap(&mut host, |heap| {
        assert_eq!(
            heap.closure_alive(closure),
            retain_key,
            "late replay must respect the key side"
        );
        assert_eq!(
            heap.alive(target),
            retain_value,
            "late replay must respect the value side"
        );
        assert_eq!(heap.alive(child), retain_value);
        let stored = if retain_key {
            heap.closure_key_edge(owner, closure)?
        } else {
            None
        };
        if retain_key {
            assert_eq!(stored, retain_value.then_some(target));
        }
        Ok(())
    })
    .unwrap();
}

#[test]
fn barrier_matrix_late_closure_key_strong() {
    barrier_matrix_late_closure_key("xx", true, true);
}
#[test]
fn barrier_matrix_late_closure_key_weak_value() {
    barrier_matrix_late_closure_key("v", true, false);
}
#[test]
fn barrier_matrix_late_closure_key_weak_key() {
    barrier_matrix_late_closure_key("k", false, true);
}
#[test]
fn barrier_matrix_late_closure_key_weak_both() {
    barrier_matrix_late_closure_key("kv", false, false);
}

// Each refusal runs in an independent heap, so one attempted mutation cannot
// hide a later path's effect by changing its inputs.
macro_rules! barrier_matrix_controls {
    ($helper:ident, $($test:ident => $arm:expr),+ $(,)?) => {$(
        #[test]
        fn $test() {
            $helper($arm);
        }
    )+};
}

#[derive(Clone, Copy)]
enum RefusedWrite {
    NamedClosure,
    NamedUserdata,
    NumericUserdata,
    UserdataKeyScalar,
    UserdataKeyDelete,
    UserdataKeyUserdata,
    UserdataMetatable,
}

barrier_matrix_controls!(barrier_matrix_refused_write,
    barrier_matrix_named_closure_refuses => RefusedWrite::NamedClosure,
    barrier_matrix_named_userdata_refuses => RefusedWrite::NamedUserdata,
    barrier_matrix_numeric_userdata_refuses => RefusedWrite::NumericUserdata,
    barrier_matrix_userdata_key_scalar_refuses => RefusedWrite::UserdataKeyScalar,
    barrier_matrix_userdata_key_delete_refuses => RefusedWrite::UserdataKeyDelete,
    barrier_matrix_userdata_key_userdata_refuses => RefusedWrite::UserdataKeyUserdata,
    barrier_matrix_userdata_metatable_refuses => RefusedWrite::UserdataMetatable,
);

fn barrier_matrix_refused_write(write: RefusedWrite) {
    let (mut vm, sentinel, owner, target, _, _) = barrier_matrix_vm();
    let mut host = vm.host_context();
    let (key, userdata, closure) = heap::with_heap(&mut host, |heap| {
        let key = heap.alloc_userdata()?;
        heap.set_userdata_key_scalar(owner, key, Value::Bool(true))?;
        heap.set_number_scalar(owner, 1.0, Value::Float(9.0))?;
        Ok((key, heap.alloc_userdata()?, heap.alloc_closure()?))
    })
    .unwrap();
    barrier_matrix_pause(&mut host, sentinel, owner);
    let cursor = heap::saved_mark_watch(&host);
    heap::with_heap(&mut host, |heap| {
        let before = heap.stats();
        let marks = heap.scan_meter().parked_barrier_marks;
        let result = match write {
            RefusedWrite::NamedClosure => heap.set_named_closure(owner, "scanned", closure),
            RefusedWrite::NamedUserdata => heap.set_named_userdata(owner, "scanned", userdata),
            RefusedWrite::NumericUserdata => heap.set_number_userdata(owner, 1.0, userdata),
            RefusedWrite::UserdataKeyScalar => {
                heap.set_userdata_key_scalar(owner, key, Value::Bool(false))
            }
            RefusedWrite::UserdataKeyDelete => {
                heap.set_userdata_key_scalar(owner, key, Value::Null)
            }
            RefusedWrite::UserdataKeyUserdata => {
                heap.set_userdata_key_userdata(owner, key, userdata)
            }
            RefusedWrite::UserdataMetatable => heap.set_userdata_metatable(key, Some(target)),
        };
        assert_eq!(result, Err(HeapError::MarkDenied));
        assert_eq!(heap.stats(), before);
        assert_eq!(heap.scan_meter().parked_barrier_marks, marks);
        assert_eq!(heap.named_value(owner, "scanned")?, Value::Bool(true));
        assert_eq!(heap.number_value(owner, 1.0)?, Value::Float(9.0));
        assert_eq!(heap.userdata_key_value(owner, key)?, Value::Bool(true));
        assert_eq!(heap.userdata_metatable(key)?, None);
        Ok(())
    })
    .unwrap();
    assert_eq!(heap::saved_mark_watch(&host), cursor);
    barrier_matrix_finish(&mut host);
    heap::with_heap(&mut host, |heap| {
        assert!(heap.userdata_alive(key));
        assert!(
            !heap.userdata_alive(userdata) && !heap.closure_alive(closure) && !heap.alive(target)
        );
        Ok(())
    })
    .unwrap();
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RootWrite {
    Table,
    Closure,
    Cell,
    Userdata,
}

barrier_matrix_controls!(barrier_matrix_root_write,
    barrier_matrix_table_root_write => RootWrite::Table,
    barrier_matrix_closure_root_write => RootWrite::Closure,
    barrier_matrix_upvalue_root_write => RootWrite::Cell,
    barrier_matrix_userdata_root_write => RootWrite::Userdata,
);

fn barrier_matrix_root_write(write: RootWrite) {
    let (mut vm, sentinel, owner, target, child, orphan) = barrier_matrix_vm();
    let mut host = vm.host_context();
    let (frame, closure, cell, userdata) = heap::with_heap(&mut host, |heap| {
        Ok((
            heap.current_frame().unwrap(),
            heap.alloc_closure()?,
            heap.alloc_upvalue()?,
            heap.alloc_userdata()?,
        ))
    })
    .unwrap();
    barrier_matrix_pause(&mut host, sentinel, owner);
    let before = heap::saved_mark_watch(&host).unwrap();
    heap::with_heap(&mut host, |heap| {
        let scan = heap.scan_meter();
        match write {
            RootWrite::Table => heap.write_root(frame, 2, target),
            RootWrite::Closure => heap.write_closure_root(frame, 2, closure),
            RootWrite::Cell => heap.write_upvalue_root(frame, 2, cell),
            RootWrite::Userdata => heap.write_userdata_root(frame, 2, userdata),
        }?;
        assert_eq!(
            heap.scan_meter().parked_root_writes - scan.parked_root_writes,
            1
        );
        assert_eq!(
            heap.scan_meter().parked_barrier_marks - scan.parked_barrier_marks,
            1
        );
        Ok(())
    })
    .unwrap();
    let after = heap::saved_mark_watch(&host).unwrap();
    assert_eq!(before.cursor_index, after.cursor_index);
    barrier_matrix_finish(&mut host);
    heap::with_heap(&mut host, |heap| {
        assert_eq!(heap.alive(target), write == RootWrite::Table);
        assert_eq!(heap.alive(child), write == RootWrite::Table);
        assert_eq!(heap.closure_alive(closure), write == RootWrite::Closure);
        assert_eq!(heap.upvalue_alive(cell), write == RootWrite::Cell);
        assert_eq!(heap.userdata_alive(userdata), write == RootWrite::Userdata);
        assert!(!heap.alive(orphan));
        Ok(())
    })
    .unwrap();
}

enum PendingWrite {
    Select,
    Handoff,
    ActionHandoff,
    Retire,
}

barrier_matrix_controls!(barrier_matrix_pending_refusal,
    barrier_matrix_pending_select_refuses => PendingWrite::Select,
    barrier_matrix_pending_handoff_refuses => PendingWrite::Handoff,
    barrier_matrix_pending_action_handoff_refuses => PendingWrite::ActionHandoff,
    barrier_matrix_pending_retire_refuses => PendingWrite::Retire,
);

fn barrier_matrix_pending_refusal(write: PendingWrite) {
    let (mut vm, sentinel, owner, _, _, _) = barrier_matrix_vm();
    let mut host = vm.host_context();
    let userdata = heap::publish_userdata(&mut host).unwrap();
    let frame = heap::with_heap(&mut host, |heap| {
        let mt = heap.alloc()?;
        heap.set_named_scalar(mt, "__gc", Value::Bool(false))?;
        heap.set_userdata_metatable(userdata, Some(mt))?;
        Ok(heap.current_frame().unwrap())
    })
    .unwrap();
    assert!(matches!(
        heap::collect_pending_finalizers(&mut host).unwrap(),
        PublishedBoundary::Published { .. }
    ));
    assert!(matches!(
        heap::resume_published_sweep(&mut host, 512).unwrap(),
        PublishedResume::Completed(_)
    ));
    barrier_matrix_pause(&mut host, sentinel, owner);
    let cursor = heap::saved_mark_watch(&host);
    let records = heap::with_heap(&mut host, |heap| Ok(heap.pending_finalizer_records())).unwrap();
    assert_eq!(records.len(), 1);
    let (refused, expected) = match write {
        PendingWrite::Select => (
            heap::collect_pending_finalizers(&mut host).err(),
            HeapError::MarkActive,
        ),
        PendingWrite::Handoff => (
            heap::take_published_pending_finalizer(&mut host, frame, 2).err(),
            HeapError::MarkActive,
        ),
        PendingWrite::ActionHandoff => (
            heap::take_published_pending_finalizer_action(&mut host, frame, &[2]).err(),
            HeapError::MarkActive,
        ),
        PendingWrite::Retire => (
            heap::retire_pending_finalizer_test_control(&mut host, userdata).err(),
            HeapError::MarkDenied,
        ),
    };
    assert_eq!(refused, Some(expected));
    assert_eq!(heap::rooted_userdata(&mut host, frame, 2).unwrap(), None);
    assert_eq!(heap::saved_mark_watch(&host), cursor);
    barrier_matrix_finish(&mut host);
    assert_eq!(
        heap::pending_finalizer_published_count(&mut host).unwrap(),
        1
    );
    heap::with_heap(&mut host, |heap| {
        assert_eq!(heap.pending_finalizer_records(), records);
        assert!(heap.userdata_alive(userdata));
        Ok(())
    })
    .unwrap();
}

#[test]
fn barrier_matrix_shared_metatable_switch_preserves_new_mode_and_edges() {
    let (mut vm, sentinel, owner, target, child, orphan) = barrier_matrix_vm();
    let mut host = vm.host_context();
    let (old, new) = heap::with_heap(&mut host, |heap| {
        let old = heap.alloc()?;
        let new = heap.alloc()?;
        heap.set_mode_scalar(old, Value::string("v"))?;
        heap.set_metatable(owner, Some(old))?;
        heap.set_metatable(sentinel, Some(old))?;
        heap.set_named_edge(owner, "kept", target)?;
        heap.set_named_edge(sentinel, "cleared", orphan)?;
        Ok((old, new))
    })
    .unwrap();
    barrier_matrix_pause(&mut host, sentinel, owner);
    assert!(!heap::table_marked(&host, new));
    assert!(!heap::table_marked(&host, target));
    heap::with_heap(&mut host, |heap| heap.set_metatable(owner, Some(new))).unwrap();
    assert!(heap::table_marked(&host, new));
    barrier_matrix_finish(&mut host);
    heap::with_heap(&mut host, |heap| {
        assert_eq!(heap.metatable(owner)?, Some(new));
        assert_eq!(heap.metatable(sentinel)?, Some(old));
        assert_eq!(heap.named_edge(owner, "kept")?, Some(target));
        assert!(heap.alive(target) && heap.alive(child));
        assert_eq!(heap.named_value(sentinel, "cleared")?, Value::Null);
        assert!(!heap.alive(orphan));
        Ok(())
    })
    .unwrap();
}

/// Pauses before the final SetEdge, roots the named locals, and publishes.
fn paused_release_tail(code: Code, roots: &[usize], width: u32) -> (Vm, SavedTailState, HeapStats) {
    let (fuel, ip) = final_call_pause(&code);
    let mut vm = pause_before_final_call(code.program(true), fuel, ip);
    let tables: Vec<TableRef> = roots
        .iter()
        .map(|local| table_local(&mut vm, *local))
        .collect();
    root_graph(&mut vm, &tables, width);
    let (_heads, _edges, completed) = publish_release_tail(&mut vm);
    assert_eq!(completed, 0);
    let tail = saved_tail(&mut vm).expect("publish saves a Release tail");
    assert_eq!(tail.phase, SavedTailPhase::Release);
    let stats = heap_stats(&mut vm);
    clear_meter(&mut vm);
    (vm, tail, stats)
}

fn assert_write_refused(vm: &mut Vm, expected: &str) {
    vm.set_fuel(1_000);
    let error = vm
        .run()
        .expect_err("an ineligible numeric write was accepted");
    assert!(
        matches!(&error, VmError::HostError(message) if message == expected),
        "{error:?}"
    );
}

/// A refusal leaves the saved cursor, phase, counts, roots, and target intact.
fn assert_refusal_preserved(
    vm: &mut Vm,
    target: TableRef,
    tail: SavedTailState,
    stats: HeapStats,
    empty: bool,
) {
    assert_eq!(
        saved_tail(vm),
        Some(tail),
        "the refusal keeps the saved tail"
    );
    let after = heap_stats(vm);
    assert_eq!(after.collections, stats.collections);
    assert_eq!(after.live_nodes, stats.live_nodes);
    assert_eq!(after.live_roots, stats.live_roots);
    assert_eq!(after.live_edges, stats.live_edges);
    assert_eq!(after.edge_slots, stats.edge_slots);
    if empty {
        let mut host = vm.host_context();
        let still_empty = heap::with_heap(&mut host, |heap| heap.next_guest_empty(target))
            .expect("the target is readable");
        assert!(still_empty, "the refusal writes no entry");
    }
    let mut host = vm.host_context();
    assert_eq!(
        heap::take_scan_meter(&mut host).expect("meter"),
        ScanMeter::default(),
        "a refusal charges no scan work"
    );
}

#[test]
fn published_release_accepts_first_numeric_scalar_write() {
    let mut code = strong_and_weak_graph();
    code.edge(0, Value::Float(1.0), Value::Float(7.0));
    let (fuel, ip) = final_call_pause(&code);
    let mut vm = pause_before_final_call(code.program(true), fuel, ip);

    let target = table_local(&mut vm, 0);
    let a = table_local(&mut vm, 1);
    let b = table_local(&mut vm, 2);
    let weak = table_local(&mut vm, 3);
    let meta = table_local(&mut vm, 4);
    let orphan = table_local(&mut vm, 5);
    let carrier = vm.locals()[0].clone();
    let a_carrier = vm.locals()[1].clone();

    root_graph(&mut vm, &[target, a, weak], 3);
    let (heads, edges, completed) = publish_release_tail(&mut vm);
    assert_eq!(
        (heads, edges, completed),
        (6, 4, 0),
        "six owners, four records, no completion"
    );
    let tail_before = saved_tail(&mut vm).expect("the publish saves a tail");
    assert_eq!(tail_before.phase, SavedTailPhase::Release);
    assert_eq!(tail_before.cursor, 0);
    assert_eq!(tail_before.dead_len, 1);
    let before = heap_stats(&mut vm);

    {
        let mut host = vm.host_context();
        assert!(
            heap::table_marked(&host, target),
            "the write target is marked this round"
        );
        heap::with_heap(&mut host, |heap| {
            assert!(heap.alive(orphan), "the dead slot is physical at Release");
            assert_eq!(
                heap.named_edge(weak, "orphan")?,
                None,
                "the weak orphan value was cleared"
            );
            assert_eq!(
                heap.next_guest(weak, &Value::string("orphan"))?
                    .expect("the cleared key stays a cursor gap"),
                (Value::string("a"), a_carrier.clone()),
                "the gap cursor continues at the next entry"
            );
            assert!(heap.next_guest_empty(target)?, "the target chain is empty");
            assert_eq!(heap.metatable(target)?, None, "the target has no metatable");
            let issued = heap.issued_value(target)?;
            let (Value::Array(issued), Value::Array(expected)) = (&issued, &carrier) else {
                panic!("a table carrier is an array")
            };
            assert!(
                Arc::ptr_eq(issued, expected),
                "the target carrier is its issued identity"
            );
            Ok(())
        })
        .expect("published facts");
    }
    clear_meter(&mut vm);

    vm.set_fuel(1_000);
    let status = vm
        .run()
        .expect("the first numeric write runs during a saved Release tail");
    assert_eq!(status, VmStatus::Halted);
    assert_eq!(vm.stack().len(), 1, "only the SetEdge answer is left");
    let reply = vm.stack()[0].clone();
    let (Value::Array(reply), Value::Array(request)) = (&reply, &carrier) else {
        panic!("SetEdge returns the issued carrier")
    };
    assert!(
        Arc::ptr_eq(reply, request),
        "SetEdge returns the same exact carrier"
    );

    let after = heap_stats(&mut vm);
    assert_eq!(
        after.live_edges,
        before.live_edges + 1,
        "one appended record"
    );
    assert_eq!(after.edge_slots, before.edge_slots + 1);
    assert_eq!(after.live_nodes, before.live_nodes);
    assert_eq!(after.live_roots, before.live_roots);
    assert_eq!(after.collections, 0, "the write completes nothing");
    assert_eq!(
        saved_tail(&mut vm),
        Some(tail_before),
        "the write does not move the saved cursor or phase"
    );
    {
        let mut host = vm.host_context();
        heap::with_heap(&mut host, |heap| {
            assert_eq!(
                heap.number_value(target, 1.0)?,
                Value::Float(7.0),
                "the heap reads the stored value before any sweep"
            );
            assert!(!heap.next_guest_empty(target)?);
            assert_eq!(
                heap.next_guest(target, &Value::Null)?,
                Some((Value::Float(1.0), Value::Float(7.0)))
            );
            Ok(())
        })
        .expect("the written entry");
    }
    {
        let mut host = vm.host_context();
        assert_eq!(
            heap::take_scan_meter(&mut host).expect("meter"),
            ScanMeter::default(),
            "the continuation does not scan"
        );
    }

    let mut completions = 0u32;
    let mut report_live = 0u32;
    for _ in 0..16 {
        let mut host = vm.host_context();
        match heap::resume_published_sweep(&mut host, 1).expect("one-unit pulse") {
            PublishedResume::Paused => {}
            PublishedResume::Completed(report) => {
                completions += 1;
                report_live = report.live_nodes;
                break;
            }
        }
    }
    assert_eq!(completions, 1, "the saved tail completes exactly once");
    assert_eq!(
        report_live, 5,
        "the orphan is released; five marked nodes stay"
    );
    assert_eq!(heap_stats(&mut vm).collections, 1);
    assert_eq!(
        saved_tail(&mut vm),
        None,
        "the tail is gone after its report"
    );
    {
        let mut host = vm.host_context();
        heap::with_heap(&mut host, |heap| {
            for table in [target, a, b, weak, meta] {
                assert!(heap.alive(table), "the strong graph keeps its identity");
            }
            assert_eq!(heap.named_edge(a, "link")?, Some(b));
            assert_eq!(heap.named_edge(weak, "a")?, Some(a));
            assert_eq!(
                heap.number_value(target, 1.0)?,
                Value::Float(7.0),
                "the entry survives the rest of the saved tail"
            );
            Ok(())
        })
        .expect("the completed tail keeps the graph and the entry");
    }
}

#[test]
fn published_release_first_numeric_write_refuses_ineligible_targets() {
    // The ordinary no-tail route is unchanged: the same compiled SetEdge,
    // with no collection, still stores the value.
    let mut code = strong_and_weak_graph();
    code.edge(0, Value::Float(1.0), Value::Float(7.0));
    let mut plain = bind(code.program(true), Collection::Enabled);
    plain.set_fuel(1_000);
    assert_eq!(plain.run().unwrap(), VmStatus::Halted);
    assert_eq!(saved_tail(&mut plain), None, "no collection, no tail");
    let target = table_local(&mut plain, 0);
    {
        let mut host = plain.host_context();
        heap::with_heap(&mut host, |heap| {
            assert_eq!(heap.number_value(target, 1.0)?, Value::Float(7.0));
            Ok(())
        })
        .expect("the ordinary numeric write");
    }

    // An issued target this round's mark never reached. It is still physical
    // at Release cursor 0, but the writer must refuse it.
    let mut code = strong_and_weak_graph();
    code.edge(0, Value::Float(1.0), Value::Float(7.0));
    let (mut vm, tail, stats) = paused_release_tail(code, &[1, 3], 2);
    assert_eq!(tail.dead_len, 2, "the target and the orphan are dead");
    let target = table_local(&mut vm, 0);
    assert_write_refused(&mut vm, "lua sweep is still pending");
    assert_refusal_preserved(&mut vm, target, tail, stats, true);

    // A metatable on an otherwise eligible target.
    let mut code = strong_and_weak_graph();
    attach_metatable(&mut code, 0, 4);
    code.edge(0, Value::Float(1.0), Value::Float(7.0));
    let (mut vm, tail, stats) = paused_release_tail(code, &[0, 1, 3], 3);
    let target = table_local(&mut vm, 0);
    assert_write_refused(&mut vm, "lua sweep is still pending");
    assert_refusal_preserved(&mut vm, target, tail, stats, true);

    // A nonempty owner chain: the write is not the first record.
    let mut code = strong_and_weak_graph();
    named_scalar(&mut code, 0, "keep", Value::Float(3.0));
    code.edge(0, Value::Float(1.0), Value::Float(7.0));
    let (mut vm, tail, stats) = paused_release_tail(code, &[0, 1, 3], 3);
    let target = table_local(&mut vm, 0);
    assert_write_refused(&mut vm, "lua sweep is still pending");
    assert_refusal_preserved(&mut vm, target, tail, stats, false);

    // The wrong numeric key reaches the ordinary writer, not this slice.
    let mut code = strong_and_weak_graph();
    code.edge(0, Value::Float(2.0), Value::Float(7.0));
    let (mut vm, tail, stats) = paused_release_tail(code, &[0, 1, 3], 3);
    let target = table_local(&mut vm, 0);
    assert_write_refused(&mut vm, "lua sweep is still pending");
    assert_refusal_preserved(&mut vm, target, tail, stats, true);

    // A string value under the first numeric key belongs to the ordinary
    // numeric-scalar writer.
    let mut code = strong_and_weak_graph();
    code.edge(0, Value::Float(1.0), Value::string("seven"));
    let (mut vm, tail, stats) = paused_release_tail(code, &[0, 1, 3], 3);
    let target = table_local(&mut vm, 0);
    assert_write_refused(&mut vm, "lua sweep is still pending");
    assert_refusal_preserved(&mut vm, target, tail, stats, true);

    // Nil under the first numeric key is the ordinary clear path.
    let mut code = strong_and_weak_graph();
    code.edge(0, Value::Float(1.0), Value::Null);
    let (mut vm, tail, stats) = paused_release_tail(code, &[0, 1, 3], 3);
    let target = table_local(&mut vm, 0);
    assert_write_refused(&mut vm, "lua sweep is still pending");
    assert_refusal_preserved(&mut vm, target, tail, stats, true);

    // The wrong tail stage: Release has released the orphan and Roots counts
    // root slots. The write is refused and the Roots cursor stays put.
    let mut code = strong_and_weak_graph();
    code.edge(0, Value::Float(1.0), Value::Float(7.0));
    let (mut vm, _tail, _stats) = paused_release_tail(code, &[0, 1, 3], 3);
    let target = table_local(&mut vm, 0);
    let mut roots_tail = None;
    for _ in 0..8 {
        {
            let mut host = vm.host_context();
            match heap::resume_published_sweep(&mut host, 1).expect("one-unit pulse") {
                PublishedResume::Paused => {}
                PublishedResume::Completed(_) => break,
            }
        }
        let state = saved_tail(&mut vm).expect("the tail is still saved");
        if state.phase == SavedTailPhase::Roots {
            roots_tail = Some(state);
            break;
        }
    }
    let roots_tail = roots_tail.expect("one-unit pulses reach Roots before Done");
    clear_meter(&mut vm);
    let stats = heap_stats(&mut vm);
    assert_write_refused(&mut vm, "lua sweep is still pending");
    assert_refusal_preserved(&mut vm, target, roots_tail, stats, true);

    // A full record quota with an independent reclaimable gap. The write is
    // refused for capacity, and the weak-cleared cursor is not reclaimed.
    let mut code = strong_and_weak_graph();
    code.edge(0, Value::Float(1.0), Value::Float(7.0));
    let (fuel, ip) = final_call_pause(&code);
    let mut vm = pause_before_final_call(code.program(true), fuel, ip);
    let target = table_local(&mut vm, 0);
    let a = table_local(&mut vm, 1);
    let weak = table_local(&mut vm, 3);
    let limit = {
        let mut host = vm.host_context();
        heap::with_heap(&mut host, |heap| Ok(heap.limits_for_test().edges)).expect("limits")
    };
    // Filler owners are reached from the roots, so Owners keeps every record
    // and only the weak orphan value becomes a gap at publication. Each owner
    // holds 1024 numeric scalars, keeping the insert walk short.
    let fillers = {
        let mut host = vm.host_context();
        heap::with_heap(&mut host, |heap| {
            let mut remaining = limit - heap.stats().live_edges;
            let mut owners = Vec::new();
            while remaining > 0 {
                let table = heap.alloc()?;
                owners.push(table);
                let take = remaining.min(1024);
                for key in 0..take {
                    heap.set_number_scalar(table, f64::from(key) + 1.0, Value::Float(1.0))?;
                }
                remaining -= take;
            }
            assert_eq!(heap.stats().live_edges, limit, "the record quota is full");
            Ok(owners)
        })
        .expect("fill the edge quota")
    };
    let mut roots = vec![target, a, weak];
    roots.extend(fillers.iter().copied());
    let width = u32::try_from(roots.len()).expect("root width fits u32");
    root_graph(&mut vm, &roots, width);
    assert!(width <= 16, "the production root limit admits the fillers");
    let (_heads, _edges, completed) = publish_release_tail(&mut vm);
    assert_eq!(completed, 0);
    let tail = saved_tail(&mut vm).expect("publish saves a Release tail");
    let before = heap_stats(&mut vm);
    assert_eq!(
        before.live_edges,
        limit - 1,
        "the cleared weak value is the one independent gap"
    );
    assert_eq!(before.edge_slots, limit);
    clear_meter(&mut vm);
    assert_write_refused(&mut vm, "lua heap edge capacity");
    assert_eq!(
        saved_tail(&mut vm),
        Some(tail),
        "the refusal keeps the tail"
    );
    let after = heap_stats(&mut vm);
    assert_eq!(
        after.live_edges, before.live_edges,
        "no cursor gap was reclaimed"
    );
    assert_eq!(after.edge_slots, before.edge_slots);
    assert_eq!(after.collections, 0);
    {
        let mut host = vm.host_context();
        assert!(
            heap::utf8_edge_watch(&host, weak, "orphan").is_some(),
            "the reclaimable gap record is still saved"
        );
        assert!(heap::number_edge_watch(&host, target, 1.0).is_none());
        let still_empty = heap::with_heap(&mut host, |heap| heap.next_guest_empty(target))
            .expect("the target is readable");
        assert!(still_empty, "a full quota writes no record");
    }
}

/// The same eligible target, key, and value as the ordinary success control,
/// but the saved Release tail was published by the private pending-finalizer
/// slice. That slice keeps the target alive through the selected userdata's
/// metatable instead of the ordinary roots, so the first numeric-scalar
/// continuation must be refused: it belongs to an ordinary publication only.
#[test]
fn finalizer_release_refuses_first_numeric_scalar_write() {
    let mut code = Code::default();
    code.table(0);
    code.edge(0, Value::Float(1.0), Value::Float(7.0));
    let (fuel, ip) = final_call_pause(&code);
    let mut vm = pause_before_final_call(code.program(true), fuel, ip);
    let target = table_local(&mut vm, 0);
    let carrier = vm.locals()[0].clone();

    // One real typed finalizable userdata: `publish_userdata` binds the exact
    // `lua.userdata` token, `install_userdata_gc` writes the raw closure
    // `__gc`, and the metatable holds the otherwise eligible empty target as
    // its own strong entry. The userdata itself is unrooted, so the ordinary
    // mark does not reach the target and only the selected pending record's
    // metatable edge does.
    let userdata = {
        let mut host = vm.host_context();
        let userdata = heap::publish_userdata(&mut host).expect("typed userdata");
        let callable = Arc::new(vm::CallableValue {
            prototype_id: 0,
            kind: vm::CallableKind::Closure,
            env: None,
        });
        heap::with_heap(&mut host, |heap| {
            let metatable = heap.alloc()?;
            heap.install_userdata_gc(userdata, metatable, callable)?;
            heap.set_named_edge(metatable, "target", target)
        })
        .expect("the finalizer metatable installs and holds the target");
        userdata
    };

    // The real private slice publishes the weak edges and saves the Release
    // tail. Neither the ordinary entry nor a handoff runs here.
    {
        let mut host = vm.host_context();
        let boundary = heap::collect_pending_finalizers(&mut host).expect("finalizer publication");
        assert!(
            matches!(boundary, PublishedBoundary::Published { .. }),
            "the retained pending finalizer publishes: {boundary:?}"
        );
        assert_eq!(
            heap::pending_finalizer_count(&mut host).expect("queue"),
            1,
            "one real retained record"
        );
        assert_eq!(
            heap::pending_finalizer_published_count(&mut host).expect("published prefix"),
            1,
            "the queue head is published before any handoff"
        );
    }
    let tail = saved_tail(&mut vm).expect("the finalizer publication saves a Release tail");
    assert_eq!(tail.phase, SavedTailPhase::Release);
    assert_eq!(tail.cursor, 0);
    assert_eq!(
        tail.dead_len, 0,
        "no dead slot: the pending record alone forced the publication"
    );
    let before = heap_stats(&mut vm);
    assert_eq!(before.collections, 0);
    {
        let mut host = vm.host_context();
        assert!(
            heap::table_marked(&host, target),
            "the selected finalizer's metatable edge marks the target this round"
        );
        heap::with_heap(&mut host, |heap| {
            assert!(heap.alive(target), "the target is still physical");
            assert_eq!(heap.metatable(target)?, None, "the target has no metatable");
            assert!(heap.next_guest_empty(target)?, "the owner chain is empty");
            let issued = heap.issued_value(target)?;
            let (Value::Array(issued), Value::Array(expected)) = (&issued, &carrier) else {
                panic!("a table carrier is an array")
            };
            assert!(
                Arc::ptr_eq(issued, expected),
                "the target carrier is its issued identity"
            );
            assert!(
                heap.userdata_alive(userdata),
                "the finalizable userdata stays live"
            );
            assert!(
                heap.slot_pending_finalizer(userdata)?,
                "the record still marks this generation pending"
            );
            Ok(())
        })
        .expect("the published prerequisites");
    }
    clear_meter(&mut vm);

    // The exact production registry SetEdge, resumed at its own dispatch.
    vm.set_fuel(1_000);
    let outcome = vm.run();
    assert!(
        matches!(&outcome, Err(VmError::HostError(message)) if message == "lua sweep is still pending"),
        "a finalizer-published Release must refuse the first numeric-scalar write; got {outcome:?} with stack {:?}",
        vm.stack()
    );
    assert_refusal_preserved(&mut vm, target, tail, before, true);
    {
        let mut host = vm.host_context();
        assert_eq!(
            heap::pending_finalizer_count(&mut host).expect("queue"),
            1,
            "the refusal dequeues no record"
        );
        assert_eq!(
            heap::pending_finalizer_published_count(&mut host).expect("published prefix"),
            1,
            "the refusal consumes no publication"
        );
        assert!(heap::number_edge_watch(&host, target, 1.0).is_none());
        assert!(
            heap::take_scan_meter(&mut host).expect("meter") == ScanMeter::default(),
            "the refusal charges no scan work"
        );
    }
    {
        let mut host = vm.host_context();
        heap::with_heap(&mut host, |heap| {
            assert!(
                heap.slot_pending_finalizer(userdata)?,
                "the userdata is still pending after the refusal"
            );
            Ok(())
        })
        .expect("the refused write leaves the queue untouched");
    }
}

// ---------------------------------------------------------------------------
// Production NewTable registration rollback at a saved pre-publication mark.

/// Test-only resource value. It occupies one real slot in the scope resource
/// table and has no heap payload, so filling the table is bounded and does
/// not touch any Lua node.
struct QuotaFill;

impl vm::resource::HostResource for QuotaFill {}

fn fill_resource_table(host: &mut HostContext<'_>, target: usize) {
    assert!(
        host.resource_count() <= target,
        "the fill target is above the current resource count"
    );
    let mut filled = 0usize;
    while host.resource_count() < target {
        host.push_resource(QuotaFill)
            .expect("fill the real scope resource table");
        filled += 1;
        assert!(filled <= target, "the test-only quota fill stays bounded");
    }
    assert_eq!(host.resource_count(), target);
}

/// Exact sampling of the setup graph in one VM. Every figure is the heap's own
/// (slot, generation) pair for the named table or the raw stored value, so a
/// later comparison holds identities instead of reassembling them from counts.
#[derive(Clone, Debug, PartialEq, Eq)]
struct WeakGraphWitness {
    tables: [(u32, u32); 6],
    roots: Vec<Option<(u32, u32)>>,
    strong_link: (u32, u32),
    weak_a: (u32, u32),
    weak_orphan: (u32, u32),
    weak_metatable: (u32, u32),
    weak_mode: Vec<u8>,
}

/// Reads one named field as a live issued table. A missing field is a panic:
/// the sample must exist, not be inferred from absence.
fn issued_table_at(heap: &LuaHeap, from: TableRef, field: &str) -> TableRef {
    let value = heap
        .named_value(from, field)
        .expect("the sampled field is readable");
    assert!(
        !matches!(value, Value::Null),
        "the sampled field {field} must exist"
    );
    match heap.guest_class(&value) {
        GuestClass::Table(table) => table,
        _ => panic!("the sampled field {field} does not hold an issued table"),
    }
}

/// Samples the strong link, both weak value edges, the weak metatable, its raw
/// `__mode` bytes, the rooted frame, and all six table identities. Each edge is
/// checked against its named table here, so a later equality compares exact
/// slot/generation pairs rather than bare presence.
fn sample_graph(host: &mut HostContext<'_>, tables: [TableRef; 6]) -> WeakGraphWitness {
    let [_, a, b, weak, meta, orphan] = tables;
    let roots = heap::top_frame_tables(host)
        .expect("the root frame is readable")
        .into_iter()
        .map(|root| root.map(|table| (table.slot(), table.generation())))
        .collect();
    heap::with_heap(host, |heap| {
        let link = issued_table_at(heap, a, "link");
        let weak_a = issued_table_at(heap, weak, "a");
        let weak_orphan = issued_table_at(heap, weak, "orphan");
        let metatable = heap
            .metatable(weak)?
            .expect("the weak table keeps its metatable");
        let Value::String(mode) = heap.named_value(metatable, "__mode")? else {
            panic!("the weak metatable stores a raw string __mode");
        };
        assert_eq!(
            (link.slot(), link.generation()),
            (b.slot(), b.generation()),
            "the strong link names the exact second link node"
        );
        assert_eq!(
            (weak_a.slot(), weak_a.generation()),
            (a.slot(), a.generation()),
            "weak.a names the exact first link node"
        );
        assert_eq!(
            (weak_orphan.slot(), weak_orphan.generation()),
            (orphan.slot(), orphan.generation()),
            "weak.orphan names the exact weak-only node"
        );
        assert_eq!(
            (metatable.slot(), metatable.generation()),
            (meta.slot(), meta.generation()),
            "the weak table keeps the exact metatable identity"
        );
        assert_eq!(
            mode.as_bytes(),
            &b"v"[..],
            "the metatable stores raw __mode bytes for a value-weak table"
        );
        Ok(WeakGraphWitness {
            tables: tables.map(|table| (table.slot(), table.generation())),
            roots,
            strong_link: (link.slot(), link.generation()),
            weak_a: (weak_a.slot(), weak_a.generation()),
            weak_orphan: (weak_orphan.slot(), weak_orphan.generation()),
            weak_metatable: (metatable.slot(), metatable.generation()),
            weak_mode: mode.as_bytes().to_vec(),
        })
    })
    .expect("the setup graph is readable")
}

/// The six setup tables in the order the witness names them.
fn pause_tables(arm: &NewTableGrayPause) -> [TableRef; 6] {
    [arm.target, arm.a, arm.b, arm.weak, arm.meta, arm.orphan]
}

/// One isomorphic arm paused before the production `NewTable` dispatch.
///
/// The setup program is Core bytecode built from the production host manifest
/// and bound through `host_owner::register`; it is the compiled production
/// registry witness, not the formal Lua source admission path. The heap has a
/// real saved ordinary mark in `Gray` (before weak publication and before any
/// Release tail) and one known free Lua slot from the setup graph.
struct NewTableGrayPause {
    vm: Vm,
    target: TableRef,
    a: TableRef,
    b: TableRef,
    weak: TableRef,
    meta: TableRef,
    orphan: TableRef,
    spare: TableRef,
    slot: u32,
    generation: u32,
    tokens: [u64; 6],
    mark: SavedMarkWatch,
    work: ScanMeter,
    stats: HeapStats,
    resources: usize,
    result_local: Value,
    graph: WeakGraphWitness,
    gray_chain: Vec<(u32, u32)>,
}

/// Builds the strong-rooted graph with one independent weak object, leaves the
/// mark paused in `Gray`, and stops the VM immediately before the `NewTable`
/// instruction that follows the setup. Every arm calls this separately, so its
/// own pre/post readings belong to one VM.
fn new_table_gray_pause() -> NewTableGrayPause {
    let mut code = strong_and_weak_graph();
    code.table(6);
    let (fuel, ip) = (
        *code.call_instructions.last().expect("the NewTable call"),
        *code.call_ips.last().expect("the NewTable call"),
    );
    assert_eq!(
        code.bytes[ip],
        OpCode::Call as u8,
        "the pause point names a host call"
    );
    assert_eq!(
        u16::from_le_bytes([code.bytes[ip + 1], code.bytes[ip + 2]]),
        NEW_TABLE,
        "the pause point names the production NewTable import"
    );
    code.edge(6, Value::Float(1.0), Value::Float(7.0));
    let mut vm = pause_before_final_call(code.program(true), fuel, ip);
    assert_eq!(
        vm.locals().len(),
        7,
        "the NewTable destination exists before it is written"
    );

    let target = table_local(&mut vm, 0);
    let a = table_local(&mut vm, 1);
    let b = table_local(&mut vm, 2);
    let weak = table_local(&mut vm, 3);
    let meta = table_local(&mut vm, 4);
    let orphan = table_local(&mut vm, 5);
    root_graph(&mut vm, &[target, a, weak], 3);
    let result_local = vm.locals()[6].clone();

    let (tokens, spare, slot, generation, mark, work, stats, resources, graph, gray_chain) = {
        let mut host = vm.host_context();
        let tokens = heap::with_heap(&mut host, |heap| {
            Ok([
                heap.published_token(target)?,
                heap.published_token(a)?,
                heap.published_token(b)?,
                heap.published_token(weak)?,
                heap.published_token(meta)?,
                heap.published_token(orphan)?,
            ])
        })
        .expect("the setup graph keeps its typed tokens");

        // One known reusable slot: a spare node is released before the mark
        // opens, so it cannot join the saved Gray queue.
        let spare = heap::with_heap(&mut host, LuaHeap::alloc).expect("one spare table");
        let (slot, generation) = heap::with_heap(&mut host, |heap| {
            let slot = spare.slot();
            heap.rollback(spare)?;
            Ok((
                slot,
                heap.slot_generation(slot).ok_or(HeapError::StaleHandle)?,
            ))
        })
        .expect("the spare slot is free and reusable");
        assert!(
            !heap::with_heap(&mut host, |heap| Ok(heap.slot_is_live(slot))).expect("free slot")
        );

        heap::open_fixed_step(&mut host).expect("open a private fixed-frame step");
        let mut gray = None;
        for _ in 0..64 {
            match heap::step_fixed_frames(&mut host, 1).expect("one real mark unit") {
                StepOutcome::Paused { tail: false } => {}
                other => panic!("the setup mark must not publish, got {other:?}"),
            }
            let watch = heap::saved_mark_watch(&host).expect("a saved mark");
            if watch.phase == "gray" && watch.gray_len > 0 {
                assert!(watch.pending, "pre-publication Gray has pending work");
                assert!(
                    heap::table_in_gray(&host, target),
                    "the rooted target is linked in the Gray queue"
                );
                gray = Some(watch);
                break;
            }
        }
        let gray = gray.expect("the mark reaches pre-publication Gray");
        assert_eq!(heap::saved_mark_query(&host), Some(("gray", true)));
        assert!(
            !heap::saved_sweep_tail(&mut host).expect("tail query"),
            "pre-publication Gray has no Release tail"
        );
        assert!(
            gray.gray_len >= 2,
            "the pause keeps at least two pending Gray items, got {}",
            gray.gray_len
        );
        let gray_chain = heap::with_heap(&mut host, |heap| Ok(heap.saved_mark_gray_snapshot()))
            .expect("the saved ordinary Gray chain is readable")
            .expect("a saved mark keeps its ordinary Gray chain");
        assert!(
            gray_chain.len() >= 2,
            "the sampled chain holds at least two links, got {gray_chain:?}"
        );
        let graph = sample_graph(&mut host, [target, a, b, weak, meta, orphan]);
        // The first two sampled root reads are ordinary strong roots, so the
        // LIFO puts them at the tail in reverse order. Checking that adjacency
        // proves the chain covers order and links, not just a length or a head.
        let roots = &graph.roots;
        assert_eq!(
            gray_chain.last(),
            Some(&roots[0].expect("the first root is an exact table")),
            "the first root read is the ordinary Gray tail"
        );
        assert_eq!(
            &gray_chain[gray_chain.len() - 2],
            &roots[1].expect("the second root is an exact table"),
            "the second root read is the node before the tail"
        );

        let work = heap::copy_scan_meter(&mut host).expect("mark meter");
        let stats = heap::stats(&mut host).expect("stats before registration");
        let resources = host.resource_count();
        assert!(resources < vm::resource::handle::DEFAULT_MAX_RESOURCES);
        (
            tokens, spare, slot, generation, gray, work, stats, resources, graph, gray_chain,
        )
    };

    NewTableGrayPause {
        vm,
        target,
        a,
        b,
        weak,
        meta,
        orphan,
        spare,
        slot,
        generation,
        tokens,
        mark,
        work,
        stats,
        resources,
        result_local,
        graph,
        gray_chain,
    }
}

fn graph_tokens(host: &mut HostContext<'_>, tables: [TableRef; 6]) -> [u64; 6] {
    heap::with_heap(host, |heap| {
        Ok([
            heap.published_token(tables[0])?,
            heap.published_token(tables[1])?,
            heap.published_token(tables[2])?,
            heap.published_token(tables[3])?,
            heap.published_token(tables[4])?,
            heap.published_token(tables[5])?,
        ])
    })
    .expect("the setup graph keeps its typed tokens")
}

fn assert_conflicting_gray_pause_isomorphic(
    accepted: &NewTableGrayPause,
    refused: &NewTableGrayPause,
) {
    assert_eq!(accepted.slot, refused.slot, "the same free Lua slot");
    assert_eq!(
        accepted.generation, refused.generation,
        "the same free slot generation"
    );
    assert_eq!(accepted.stats, refused.stats, "the same heap occupancy");
    assert_eq!(
        accepted.resources, refused.resources,
        "the same setup token count"
    );
    assert_eq!(accepted.mark, refused.mark, "the same saved Gray cursor");
    assert_eq!(
        accepted.gray_chain, refused.gray_chain,
        "the same ordered ordinary Gray chain"
    );
    assert_eq!(
        accepted.graph, refused.graph,
        "the same strong edge, weak value edges, weak metatable, __mode bytes, roots, and table identities"
    );
    assert_eq!(
        accepted.result_local, refused.result_local,
        "the same empty destination local"
    );
}

#[test]
fn new_table_rolls_back_resource_registration_failure_with_saved_gray_work() {
    // Negative arm: the real scope resource table is full. The production
    // NewTable takes the known free Lua slot and then the real push_resource
    // refuses the typed token, so only that reservation is rolled back.
    let mut refused = new_table_gray_pause();
    let filled = {
        let mut host = refused.vm.host_context();
        fill_resource_table(&mut host, vm::resource::handle::DEFAULT_MAX_RESOURCES);
        host.resource_count()
    };
    assert_eq!(filled, vm::resource::handle::DEFAULT_MAX_RESOURCES);

    refused.vm.set_fuel(1_000);
    let error = refused
        .vm
        .run()
        .expect_err("a full resource table must refuse NewTable");
    assert!(
        matches!(&error, VmError::HostError(message) if message.contains("resource_limit_exceeded")),
        "the refusal must be the real push_resource limit, got {error:?}"
    );
    assert!(
        refused
            .vm
            .stack()
            .iter()
            .all(|value| !matches!(value, Value::Array(_))),
        "the refused NewTable leaves no carrier on the guest stack"
    );
    assert_eq!(
        refused.vm.locals()[6],
        refused.result_local,
        "the refused NewTable writes no result local"
    );

    {
        let setup_tables = pause_tables(&refused);
        let mut host = refused.vm.host_context();
        let after = heap::stats(&mut host).expect("stats after the refusal");
        assert_eq!(
            after.node_slots, refused.stats.node_slots,
            "the known free slot is reused, not grown"
        );
        assert_eq!(after.peak_nodes, refused.stats.peak_nodes);
        assert_eq!(
            after.live_nodes, refused.stats.live_nodes,
            "the occupied reservation is released"
        );
        assert_eq!(after.live_roots, refused.stats.live_roots);
        assert_eq!(after.live_edges, refused.stats.live_edges);
        assert_eq!(after.edge_slots, refused.stats.edge_slots);
        assert_eq!(after.collections, refused.stats.collections);
        assert_eq!(
            host.resource_count(),
            filled,
            "the refused registration opens no token"
        );

        assert_eq!(
            heap::saved_mark_watch(&host),
            Some(refused.mark),
            "the saved mark cursor and pending work are unchanged"
        );
        assert_eq!(heap::saved_mark_query(&host), Some(("gray", true)));
        assert!(
            heap::table_in_gray(&host, refused.target),
            "the rooted target keeps its Gray link"
        );
        assert_eq!(
            heap::copy_scan_meter(&mut host).expect("meter after the refusal"),
            refused.work,
            "the rollback charges no mark work"
        );
        assert!(
            !heap::saved_sweep_tail(&mut host).expect("tail after the refusal"),
            "the rollback does not publish a Release tail"
        );

        let tokens_after = graph_tokens(&mut host, setup_tables);
        assert_eq!(
            tokens_after, refused.tokens,
            "the existing tokens keep their bindings"
        );
        for (raw, table) in refused.tokens.into_iter().zip(setup_tables) {
            let handle = ResourceHandle::from_raw(raw).expect("token handle");
            // Borrow only to compare the payload and drop it immediately: no
            // heap observation happens while the typed resource is borrowed.
            let bound = {
                let borrowed = host
                    .borrow_resource_with_key::<LuaTableResource>(handle, &LuaTableResource::key())
                    .expect("the existing token stays open");
                borrowed.get().table()
            };
            assert_eq!(
                bound, table,
                "the existing open token binds the exact table payload"
            );
        }

        assert_eq!(
            sample_graph(&mut host, setup_tables),
            refused.graph,
            "the refusal keeps the strong edge, both weak value edges, the weak metatable, \
             its raw __mode bytes, the root frame, and every table identity"
        );
        for table in setup_tables {
            assert!(
                heap::with_heap(&mut host, |heap| Ok(heap.alive(table))).expect("live graph"),
                "the refusal keeps every sampled table alive"
            );
        }
        assert_eq!(
            heap::with_heap(&mut host, |heap| Ok(heap.saved_mark_gray_snapshot()))
                .expect("chain after the refusal")
                .expect("a saved mark keeps its ordinary Gray chain"),
            refused.gray_chain,
            "the rollback keeps the exact ordered Gray chain"
        );

        assert!(
            !heap::with_heap(&mut host, |heap| Ok(heap.slot_is_live(refused.slot)))
                .expect("slot state"),
            "the reserved slot is free again"
        );
        assert_eq!(
            heap::with_heap(&mut host, |heap| Ok(heap.slot_generation(refused.slot)))
                .expect("generation after the rollback"),
            Some(refused.generation + 1),
            "the rollback advances exactly one generation on the real Lua slot"
        );
        assert!(
            !heap::with_heap(&mut host, |heap| Ok(heap.alive(refused.spare)))
                .expect("the reserved generation is not live")
        );
        assert_eq!(
            heap::with_heap(&mut host, |heap| heap.issued_value(refused.spare)),
            Err(HeapError::StaleHandle),
            "the rollback leaves no carrier for the reserved generation"
        );

        // Trial after the preserved-state readings: the host fault froze this
        // VM before the NewTable result local could be written, so the original
        // instruction cannot be replayed. The same heap is still here, so claim
        // the freed slot through the existing allocator helper. This is a real
        // free-list take, not a second production NewTable: it opens no typed
        // token, unlike the two production arms above.
        let claimed = heap::with_heap(&mut host, LuaHeap::alloc)
            .expect("the frozen heap still offers its free slot");
        assert_eq!(
            (claimed.slot(), claimed.generation()),
            (refused.slot, refused.generation + 1),
            "the failed slot is reallocated at the generation the rollback left"
        );
        assert!(
            heap::with_heap(&mut host, |heap| Ok(heap.slot_is_live(refused.slot)))
                .expect("the trial slot is live"),
            "the trial claim occupies the same Lua slot"
        );
        assert_eq!(
            host.resource_count(),
            filled,
            "the trial claim opens no typed token, unlike either production NewTable arm"
        );
        assert_eq!(
            heap::with_heap(&mut host, |heap| Ok(heap.saved_mark_gray_snapshot()))
                .expect("chain after the trial claim")
                .expect("a saved mark keeps its ordinary Gray chain"),
            refused.gray_chain,
            "the trial claim does not touch the parked Gray chain"
        );
        heap::with_heap(&mut host, |heap| heap.rollback(claimed))
            .expect("the trial claim rolls back");
        assert!(
            !heap::with_heap(&mut host, |heap| Ok(heap.slot_is_live(refused.slot)))
                .expect("the trial slot is free again"),
            "the trial rollback frees the same Lua slot"
        );
        assert_eq!(
            heap::with_heap(&mut host, |heap| Ok(heap.slot_generation(refused.slot)))
                .expect("generation after the trial rollback"),
            Some(refused.generation + 2),
            "the trial claim and rollback advance the same slot twice"
        );
        assert_eq!(
            heap::stats(&mut host)
                .expect("stats after the trial")
                .live_nodes,
            refused.stats.live_nodes,
            "the trial leaves occupancy exactly as the refusal left it"
        );
    }

    // Positive arm: same program, heap, and pause point; one fewer resource
    // fill, so the production NewTable registers its token. The following real
    // SetEdge(1.0, Float(7.0)) runs and the VM halts normally. The saved mark
    // is deliberately left before publication: this test covers allocation
    // registration, not automatic collection scheduling.
    let mut accepted = new_table_gray_pause();
    assert_conflicting_gray_pause_isomorphic(&accepted, &refused);
    let filled = {
        let mut host = accepted.vm.host_context();
        fill_resource_table(&mut host, vm::resource::handle::DEFAULT_MAX_RESOURCES - 1);
        host.resource_count()
    };
    assert_eq!(filled, vm::resource::handle::DEFAULT_MAX_RESOURCES - 1);

    accepted.vm.set_fuel(1_000);
    assert_eq!(
        accepted
            .vm
            .run()
            .expect("the production NewTable registers the last resource slot"),
        VmStatus::Halted
    );
    assert_eq!(
        accepted.vm.stack().len(),
        1,
        "only the SetEdge answer stays on the guest stack"
    );
    let written = accepted.vm.locals()[6].clone();
    let issued = table_of_value(&mut accepted.vm, &written);
    assert_eq!(
        issued.slot(),
        accepted.slot,
        "the known free Lua slot is reused"
    );
    assert_eq!(
        issued.generation(),
        accepted.generation,
        "the reused slot keeps its recorded generation"
    );
    let answer = accepted.vm.stack()[0].clone();
    let (Value::Array(answer), Value::Array(carrier)) = (&answer, &written) else {
        panic!("NewTable and SetEdge exchange issued carriers")
    };
    assert!(
        Arc::ptr_eq(answer, carrier),
        "SetEdge returns the exact NewTable carrier"
    );

    {
        let setup_tables = pause_tables(&accepted);
        let mut host = accepted.vm.host_context();
        assert_eq!(
            host.resource_count(),
            vm::resource::handle::DEFAULT_MAX_RESOURCES,
            "the new table owns the last resource slot"
        );
        let raw = heap::with_heap(&mut host, |heap| heap.published_token(issued))
            .expect("the new table token");
        let handle = ResourceHandle::from_raw(raw).expect("new token handle");
        // Borrow only to compare the payload and drop it immediately: no heap
        // observation happens while the typed resource is borrowed.
        let bound = {
            let borrowed = host
                .borrow_resource_with_key::<LuaTableResource>(handle, &LuaTableResource::key())
                .expect("the new token is open");
            borrowed.get().table()
        };
        assert_eq!(
            bound, issued,
            "the newly issued open token binds this exact reused table"
        );
        assert!(
            heap::with_heap(&mut host, |heap| Ok(heap.slot_is_live(issued.slot())))
                .expect("the reused slot is live")
        );
        let after = heap::stats(&mut host).expect("stats after registration");
        assert_eq!(
            after.node_slots, accepted.stats.node_slots,
            "registration reuses the free slot without growing storage"
        );
        assert_eq!(after.peak_nodes, accepted.stats.peak_nodes);
        assert_eq!(after.live_nodes, accepted.stats.live_nodes + 1);
        assert_eq!(after.live_roots, accepted.stats.live_roots);
        assert_eq!(after.collections, accepted.stats.collections);
        assert_eq!(
            heap::saved_mark_watch(&host),
            Some(accepted.mark),
            "registration keeps the saved Gray cursor and pending work"
        );
        assert_eq!(
            heap::with_heap(&mut host, |heap| heap.number_value(issued, 1.0))
                .expect("the written value"),
            Value::Float(7.0),
            "the continuation reads back the stored Float value"
        );
        let tokens_after = graph_tokens(&mut host, setup_tables);
        assert_eq!(
            tokens_after, accepted.tokens,
            "the setup tokens keep their bindings"
        );
        assert_eq!(
            sample_graph(&mut host, setup_tables),
            accepted.graph,
            "the continuation keeps the strong edge, both weak value edges, the weak metatable, \
             its raw __mode bytes, the root frame, and every table identity"
        );
        assert_eq!(
            heap::with_heap(&mut host, |heap| Ok(heap.saved_mark_gray_snapshot()))
                .expect("chain after the continuation")
                .expect("a saved mark keeps its ordinary Gray chain"),
            accepted.gray_chain,
            "registration and the numeric write keep the exact ordered Gray chain"
        );
    }
}

// ---------------------------------------------------------------------------
// Production allocation safepoint: root admission, registration refusal, and
// the unchanged saved trigger.

/// One isomorphic arm paused before the private safepoint constructor with the
/// same graph, one known free Lua slot and one real pre-publication Gray mark
/// the production zero-argument `NewTable` witness uses. The program is Core
/// bytecode built from the production owner manifest; only the pause point
/// differs, so the heap state stays comparable across arms.
struct SafepointGrayPause {
    vm: Vm,
    target: TableRef,
    a: TableRef,
    b: TableRef,
    weak: TableRef,
    meta: TableRef,
    orphan: TableRef,
    spare: TableRef,
    slot: u32,
    generation: u32,
    tokens: [u64; 6],
    mark: SavedMarkWatch,
    work: ScanMeter,
    stats: HeapStats,
    resources: usize,
    packet: Vec<u8>,
    dest: u8,
    result_local: Value,
    graph: WeakGraphWitness,
    gray_chain: Vec<(u32, u32)>,
}

fn safepoint_gray_pause(packet: &[u8]) -> SafepointGrayPause {
    let mut code = strong_and_weak_graph();
    for local in packet {
        code.table(*local);
    }
    let dest = packet.iter().copied().max().unwrap_or(5) + 1;
    let position = code.safepoint(dest, packet);
    let ip = code.call_ips[position];
    let fuel = code.call_instructions[position];
    assert_eq!(
        code.bytes[ip],
        OpCode::Call as u8,
        "the pause point names a host call"
    );
    assert_eq!(
        u16::from_le_bytes([code.bytes[ip + 1], code.bytes[ip + 2]]),
        SAFEPOINT,
        "the pause point names the private allocation constructor"
    );
    // The following ordinary numeric write is the shipped continuation the
    // production VM must execute after a successful registration.
    code.edge(dest, Value::Float(1.0), Value::Float(7.0));
    let mut vm = pause_before_final_call(code.program(true), fuel, ip);
    assert_eq!(vm.ip(), ip, "the pause sits on the exact Call instruction");
    assert_eq!(
        u16::from_le_bytes([vm.program().code[ip + 1], vm.program().code[ip + 2]]),
        SAFEPOINT,
        "the bound program keeps the private import at the pause IP"
    );
    assert_eq!(
        vm.program().imports[usize::from(SAFEPOINT)].name,
        SAFEPOINT_NAME,
        "the pause IP resolves to the fingerprinted private constructor"
    );
    assert_eq!(
        vm.locals().len(),
        usize::from(dest) + 1,
        "the constructor destination exists before it is written"
    );
    let staged = vm.stack().to_vec();
    assert_eq!(
        staged.len(),
        1,
        "the constructor stages exactly its packed packet: {staged:?}"
    );

    let target = table_local(&mut vm, 0);
    let a = table_local(&mut vm, 1);
    let b = table_local(&mut vm, 2);
    let weak = table_local(&mut vm, 3);
    let meta = table_local(&mut vm, 4);
    let orphan = table_local(&mut vm, 5);
    root_graph(&mut vm, &[target, a, weak], 3);
    let result_local = vm.locals()[usize::from(dest)].clone();
    assert!(
        matches!(result_local, Value::Null),
        "the destination local is unwritten before the call"
    );
    {
        let packet_tables = packet
            .iter()
            .map(|local| table_local(&mut vm, usize::from(*local)))
            .collect::<Vec<_>>();
        let staged_tables = {
            let host = vm.host_context();
            let heap = host.scope_state::<LuaHeap>().expect("owner heap");
            let Value::Array(values) = &staged[0] else {
                panic!("the constructor stages one packed root set: {staged:?}");
            };
            values
                .iter()
                .map(|value| match heap.guest_class(value) {
                    GuestClass::Table(table) => table,
                    other => panic!("the packet admits issued tables only: {other:?}"),
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            staged_tables, packet_tables,
            "the staged packet is exactly the packet registers"
        );
        assert_eq!(
            staged_tables.len(),
            packet.len(),
            "the packet width is exact"
        );
    }

    let (tokens, spare, slot, generation, mark, work, stats, resources, graph, gray_chain) = {
        let mut host = vm.host_context();
        let tokens = graph_tokens(&mut host, [target, a, b, weak, meta, orphan]);

        // One known reusable slot: a spare node is released before the mark
        // opens, so it cannot join the saved Gray queue.
        let spare = heap::with_heap(&mut host, LuaHeap::alloc).expect("one spare table");
        let (slot, generation) = heap::with_heap(&mut host, |heap| {
            let slot = spare.slot();
            heap.rollback(spare)?;
            Ok((
                slot,
                heap.slot_generation(slot).ok_or(HeapError::StaleHandle)?,
            ))
        })
        .expect("the spare slot is free and reusable");

        heap::open_fixed_step(&mut host).expect("open a private fixed-frame step");
        let mut gray = None;
        for _ in 0..1024 {
            match heap::step_fixed_frames(&mut host, 1).expect("one real mark unit") {
                StepOutcome::Paused { tail: false } => {}
                other => panic!("the setup mark must not publish, got {other:?}"),
            }
            let watch = heap::saved_mark_watch(&host).expect("a saved mark");
            if watch.phase == "gray" && watch.gray_len > 0 {
                assert!(watch.pending, "pre-publication Gray has pending work");
                assert!(
                    heap::table_in_gray(&host, target),
                    "the rooted target is linked in the Gray queue"
                );
                gray = Some(watch);
                break;
            }
        }
        let gray = gray.expect("the mark reaches pre-publication Gray");
        assert_eq!(heap::saved_mark_query(&host), Some(("gray", true)));
        assert!(
            !heap::saved_sweep_tail(&mut host).expect("tail query"),
            "pre-publication Gray has no Release tail"
        );
        assert!(
            gray.gray_len >= 2,
            "the pause keeps at least two pending Gray items, got {}",
            gray.gray_len
        );
        let gray_chain = heap::with_heap(&mut host, |heap| Ok(heap.saved_mark_gray_snapshot()))
            .expect("the saved ordinary Gray chain is readable")
            .expect("a saved mark keeps its ordinary Gray chain");
        assert!(
            gray_chain.len() >= 2,
            "the sampled chain holds at least two ordered identities, got {gray_chain:?}"
        );
        let graph = sample_graph(&mut host, [target, a, b, weak, meta, orphan]);
        let roots = &graph.roots;
        assert_eq!(
            gray_chain.last(),
            Some(&roots[0].expect("the first root is an exact table")),
            "the first root read is the ordinary Gray tail"
        );
        assert_eq!(
            &gray_chain[gray_chain.len() - 2],
            &roots[1].expect("the second root is an exact table"),
            "the second root read is the node before the tail"
        );
        let work = heap::copy_scan_meter(&mut host).expect("mark meter");
        let stats = heap::stats(&mut host).expect("stats before registration");
        let resources = host.resource_count();
        assert!(resources < vm::resource::handle::DEFAULT_MAX_RESOURCES);
        (
            tokens, spare, slot, generation, gray, work, stats, resources, graph, gray_chain,
        )
    };

    SafepointGrayPause {
        vm,
        target,
        a,
        b,
        weak,
        meta,
        orphan,
        spare,
        slot,
        generation,
        tokens,
        mark,
        work,
        stats,
        resources,
        packet: packet.to_vec(),
        dest,
        result_local,
        graph,
        gray_chain,
    }
}

fn assert_safepoint_gray_pause_isomorphic(
    accepted: &SafepointGrayPause,
    refused: &SafepointGrayPause,
) {
    assert_eq!(
        accepted.packet, refused.packet,
        "the same advertised packet"
    );
    assert_eq!(accepted.dest, refused.dest, "the same result destination");
    assert_eq!(accepted.slot, refused.slot, "the same free Lua slot");
    assert_eq!(
        accepted.generation, refused.generation,
        "the same free slot generation"
    );
    assert_eq!(accepted.stats, refused.stats, "the same heap occupancy");
    assert_eq!(
        accepted.resources, refused.resources,
        "the same setup token count"
    );
    assert_eq!(accepted.mark, refused.mark, "the same saved Gray cursor");
    assert_eq!(
        accepted.gray_chain, refused.gray_chain,
        "the same ordered ordinary Gray chain"
    );
    assert_eq!(
        accepted.graph, refused.graph,
        "the same strong edge, weak value edges, weak metatable, __mode bytes, roots, and table identities"
    );
    // Typed token raws are per-VM resource handles, not heap identities, so
    // each arm checks its own open token's exact payload binding instead.
    assert_eq!(
        accepted.result_local, refused.result_local,
        "the same empty destination local"
    );
}

/// One paused arm immediately before the private allocation constructor, with
/// a known free Lua slot, an optional occupied empty root frame, and one real
/// saved ordinary mark paused in its opened `start` phase.
struct SafepointPause {
    vm: Vm,
    slot: u32,
    generation: u32,
    mark: Option<SavedMarkWatch>,
    stats: HeapStats,
}

fn safepoint_pause(packet: &[u8], frame_width: u32) -> SafepointPause {
    safepoint_pause_with(packet, frame_width, true, false)
}

fn fresh_safepoint_pause(packet: &[u8], frame_width: u32) -> SafepointPause {
    safepoint_pause_with(packet, frame_width, false, false)
}

fn safepoint_pause_with(
    packet: &[u8],
    frame_width: u32,
    private: bool,
    step_after: bool,
) -> SafepointPause {
    let mut code = strong_and_weak_graph();
    if packet.contains(&30) {
        // A valid local carrying a non-table value: the packet decoder must
        // refuse it as a non-issued root, not treat the register as absent.
        code.constant(Value::Float(1.0));
        code.op(OpCode::Stloc, 30);
    }
    for local in packet {
        code.table(*local);
    }
    let dest = packet.iter().copied().max().unwrap_or(5) + 1;
    let position = code.safepoint(dest, packet);
    code.edge(dest, Value::Float(1.0), Value::Float(7.0));
    if step_after {
        code.step(Value::Float(0.0), &[]);
    }
    let ip = code.call_ips[position];
    let fuel = code.call_instructions[position];
    assert_eq!(
        u16::from_le_bytes([code.bytes[ip + 1], code.bytes[ip + 2]]),
        SAFEPOINT,
        "the pause point names the private allocation constructor"
    );
    let mut vm = pause_before_final_call(code.program(true), fuel, ip);

    let (slot, generation, mark, stats) = {
        let mut host = vm.host_context();
        // One known reusable slot: a spare node is released before the mark
        // opens, so it cannot join the saved Gray queue.
        let spare = heap::with_heap(&mut host, LuaHeap::alloc).expect("one spare table");
        let (slot, generation) = heap::with_heap(&mut host, |heap| {
            let slot = spare.slot();
            heap.rollback(spare)?;
            Ok((
                slot,
                heap.slot_generation(slot).ok_or(HeapError::StaleHandle)?,
            ))
        })
        .expect("the spare slot is reusable");
        if frame_width > 0 {
            // An occupied frame, including its empty slots, is charged against
            // the same root reservation as the packet and the result.
            heap::with_heap(&mut host, |heap| heap.enter_roots(frame_width))
                .expect("one empty occupied root frame");
        }
        if private {
            heap::open_fixed_step(&mut host).expect("open a private fixed-frame step");
        }
        let mark = heap::saved_mark_watch(&host);
        assert_eq!(
            mark.as_ref().map(|mark| mark.phase),
            private.then_some("start")
        );
        let stats = heap::stats(&mut host).expect("stats before the call");
        (slot, generation, mark, stats)
    };

    SafepointPause {
        vm,
        slot,
        generation,
        mark,
        stats,
    }
}

fn safepoint_progress(vm: &mut Vm) -> u64 {
    let mut host = vm.host_context();
    heap::with_heap(&mut host, |heap| Ok(heap.safepoint_committed())).expect("progress read")
}

fn scheduler_record(vm: &mut Vm) -> heap::SchedulerState {
    let mut host = vm.host_context();
    heap::with_heap(&mut host, |heap| Ok(heap.scheduler_state())).expect("scheduler record")
}

fn gc_option(vm: &mut Vm, option: Option<Value>, data: Option<Value>) -> Result<Value, VmError> {
    let mut host = vm.host_context();
    crate::host_owner::collectgarbage_option(&mut host, option.as_ref(), data.as_ref())
}

fn gc_apply(vm: &mut Vm, option: &str, data: f64) -> Value {
    gc_option(vm, Some(Value::string(option)), Some(Value::Float(data))).expect("scheduler option")
}

/// One weak owner whose 37 value entries all name the same unrooted table.
/// The key facts are storage bounds: 40 occupied edge records, but only a
/// handful of physical slots.
fn weak_gap_graph() -> Code {
    let mut code = strong_and_weak_graph();
    code.table(6);
    for index in 0..36u16 {
        code.table_edge(3, Value::Float(f64::from(index) + 10.0), 6);
    }
    code
}

#[test]
fn allocation_safepoint_preflights_roots_and_keeps_failed_trigger() {
    let fifteen: Vec<u8> = (6..21).collect();
    let sixteen: Vec<u8> = (6..22).collect();

    // --- empty frame: 15 packet roots plus the result fit; 16 plus the
    // result is refused before any allocation or GC effect. ---
    let mut accepted = fresh_safepoint_pause(&fifteen, 0);
    {
        // Due under the default scheduler (threshold starts at zero) and a
        // ten-visit ceiling opens and parks the ordinary mark in Reset.
        gc_apply(&mut accepted.vm, "setstepmul", 1.0);
        accepted.vm.set_fuel(1);
        assert_eq!(
            accepted.vm.run().expect("fifteen roots plus the result"),
            VmStatus::Yielded
        );
    }
    // The accepted arm advanced a real pulse but did not publish.
    assert_eq!(safepoint_progress(&mut accepted.vm), 1);
    {
        let mut host = accepted.vm.host_context();
        assert!(
            heap::with_heap(&mut host, |heap| Ok(heap.slot_is_live(accepted.slot)))
                .expect("slot state"),
            "the accepted allocation reuses the known free Lua slot"
        );
        // The pulse spends its allowance in Reset and does not submit roots yet.
        assert!(
            heap::saved_mark_watch(&host).is_some_and(|watch| watch.phase != "done"),
            "the borrowed packet's pulse leaves a real saved mark"
        );
    }
    let accepted_record = scheduler_record(&mut accepted.vm);
    assert_eq!(
        accepted_record.logical_total, accepted_record.threshold,
        "the committed pulse settles the post-loop threshold at the total: {accepted_record:?}"
    );

    let mut refused = safepoint_pause(&sixteen, 0);
    {
        // One earlier committed allocation leaves the trigger pending at the
        // threshold; the refusal must keep exactly that pending trigger.
        let mut host = refused.vm.host_context();
        heap::with_heap(&mut host, |heap| {
            heap.note_safepoint_commit();
            Ok(())
        })
        .expect("one pending committed allocation");
    }
    {
        refused.vm.set_fuel(16 * 8);
        let error = refused
            .vm
            .run()
            .expect_err("sixteen roots plus the result must be refused");
        assert!(
            matches!(&error, VmError::HostError(message)
                if message.contains("root capacity")),
            "the refusal is the pre-allocation root reservation, got {error:?}"
        );
    }
    assert_eq!(
        safepoint_progress(&mut refused.vm),
        1,
        "a refused admission keeps the pending trigger"
    );
    {
        let mut host = refused.vm.host_context();
        let after = heap::stats(&mut host).expect("stats after the refusal");
        assert_eq!(after, refused.stats, "the heap graph is unchanged");
        assert_eq!(
            heap::saved_mark_watch(&host),
            refused.mark,
            "the saved mark cursor and pending work are unchanged"
        );
        assert!(
            !heap::with_heap(&mut host, |heap| Ok(heap.slot_is_live(refused.slot)))
                .expect("slot state"),
            "the refused slot is still free"
        );
        assert_eq!(
            heap::with_heap(&mut host, |heap| Ok(heap.slot_generation(refused.slot)))
                .expect("generation"),
            Some(refused.generation),
            "a pre-allocation refusal does not bump the free slot generation"
        );
        assert!(
            !heap::saved_sweep_tail(&mut host).expect("tail query"),
            "a refused admission publishes nothing"
        );
    }

    // --- occupied frame control: 2 empty slots admit 13 packet roots plus the
    // result, and refuse 14 plus the result. ---
    let thirteen: Vec<u8> = (6..19).collect();
    let fourteen: Vec<u8> = (6..20).collect();
    let mut framed = fresh_safepoint_pause(&thirteen, 2);
    {
        gc_apply(&mut framed.vm, "setstepmul", 1.0);
        framed.vm.set_fuel(1);
        assert_eq!(framed.vm.run().unwrap(), VmStatus::Yielded);
    }
    assert_eq!(safepoint_progress(&mut framed.vm), 1);
    let mut framed_refused = safepoint_pause(&fourteen, 2);
    {
        framed_refused.vm.set_fuel(16 * 8);
        let error = framed_refused
            .vm
            .run()
            .expect_err("fourteen roots plus the result over an occupied frame is refused");
        assert!(
            matches!(&error, VmError::HostError(message)
                if message.contains("root capacity")),
            "the occupied frame is charged, got {error:?}"
        );
    }
    assert_eq!(safepoint_progress(&mut framed_refused.vm), 0);
    {
        let mut host = framed_refused.vm.host_context();
        assert_eq!(
            heap::stats(&mut host).expect("stats"),
            framed_refused.stats,
            "the occupied-frame refusal changes no heap state"
        );
        assert_eq!(heap::saved_mark_watch(&host), framed_refused.mark);
    }

    // --- direct edge room: a full edge store commits the allocation but skips
    // the pulse, leaving the pending trigger and the saved mark in place. ---
    let mut edge_full = safepoint_pause(&[0], 0);
    {
        let mut host = edge_full.vm.host_context();
        let limits =
            heap::with_heap(&mut host, |heap| Ok(heap.limits_for_test())).expect("heap limits");
        let root = heap::live_tables(&host)[0];
        for key in 100..(100 + i64::from(limits.edges) + 8) {
            if heap::with_heap(&mut host, |heap| {
                heap.set_number_scalar(root, key as f64, Value::Float(1.0))
            })
            .is_err()
            {
                break;
            }
        }
        assert!(
            !heap::with_heap(&mut host, |heap| Ok(heap.safepoint_direct_edge_room()))
                .expect("edge room")
        );
    }
    {
        edge_full.vm.set_fuel(1);
        assert_eq!(edge_full.vm.run().unwrap(), VmStatus::Yielded);
    }
    assert_eq!(
        safepoint_progress(&mut edge_full.vm),
        1,
        "a skipped pulse keeps the committed allocation as a pending trigger"
    );
    {
        let mut host = edge_full.vm.host_context();
        assert!(
            heap::with_heap(&mut host, |heap| Ok(heap.slot_is_live(edge_full.slot)))
                .expect("slot state"),
            "the allocation is still committed without direct edge room"
        );
        assert_eq!(
            heap::saved_mark_watch(&host),
            edge_full.mark,
            "no pulse runs and the saved mark is untouched"
        );
        assert!(
            !heap::saved_sweep_tail(&mut host).expect("tail query"),
            "a skipped pulse publishes no tail"
        );
    }

    // --- wrong/expired root and duplicate identity: the production entry
    // refuses both before any allocation or GC effect. ---
    let mut bad = safepoint_pause(&fifteen, 0);
    {
        let tables: Vec<TableRef> = {
            let host = bad.vm.host_context();
            heap::live_tables(&host)
        };
        let stale = {
            let mut host = bad.vm.host_context();
            let stale = heap::with_heap(&mut host, LuaHeap::alloc).expect("one staged table");
            heap::with_heap(&mut host, |heap| {
                heap.rollback(stale)?;
                Ok(stale)
            })
            .expect("the staged table is released")
        };
        let mut host = bad.vm.host_context();
        let error = heap::publish_at_allocation_safepoint(&mut host, &[tables[0], stale])
            .expect_err("an expired issued root must be refused");
        assert!(
            matches!(error, HeapError::StaleHandle),
            "an expired root is a stale handle, got {error:?}"
        );
    }
    assert_eq!(safepoint_progress(&mut bad.vm), 0);
    {
        let mut host = bad.vm.host_context();
        assert_eq!(
            heap::stats(&mut host).expect("stats"),
            bad.stats,
            "the expired root changes no heap state"
        );
        assert_eq!(heap::saved_mark_watch(&host), bad.mark);
        assert!(
            !heap::with_heap(&mut host, |heap| Ok(heap.slot_is_live(bad.slot)))
                .expect("slot state")
        );
    }

    let mut duplicate = safepoint_pause(&fifteen, 0);
    {
        let table = {
            let host = duplicate.vm.host_context();
            heap::live_tables(&host)[0]
        };
        let mut host = duplicate.vm.host_context();
        let error = heap::publish_at_allocation_safepoint(&mut host, &[table, table])
            .expect_err("a duplicate root identity must be refused");
        assert!(
            matches!(error, HeapError::RootCapacity),
            "a duplicate identity is refused as an over-wide reservation, got {error:?}"
        );
    }
    assert_eq!(safepoint_progress(&mut duplicate.vm), 0);

    // --- real registration failure from real pre-publication Gray ----------
    // The witness pauses through the shipped eligibility adapter on the exact
    // private `Call` IP, with the packed twelve-root packet staged and the
    // destination local unwritten; the heap is already parked in Gray with two
    // ordered chain identities. The scope resource table is then full, so the
    // production push_resource refuses the typed token after the heap slot was
    // reserved. The slot, the saved mark and the pending trigger are kept.
    // The setup roots the three-table frame, so the twelve-root packet plus the
    // result is exactly the sixteen-slot admission bound; a wider packet would
    // be refused before any allocation and would not witness the real resource
    // quota. The empty-frame fifteen/sixteen arms above stay unchanged.
    let twelve: Vec<u8> = (6..18).collect();
    let mut full = safepoint_gray_pause(&twelve);
    {
        let host = full.vm.host_context();
        assert_eq!(
            heap::saved_mark_query(&host),
            Some(("gray", true)),
            "the private-entry failure witness pauses in real pre-publication Gray"
        );
    }
    assert_eq!(
        full.packet, twelve,
        "the pause carries the twelve-root packet the occupied frame admits"
    );
    assert_eq!(
        full.dest, 18,
        "the constructor destination follows the packet's last register"
    );
    assert!(
        matches!(full.result_local, Value::Null),
        "the destination local is unwritten before the call"
    );
    {
        let staged = full.vm.stack().to_vec();
        assert_eq!(
            staged.len(),
            1,
            "the constructor stages exactly one packed packet: {staged:?}"
        );
        let Value::Array(values) = &staged[0] else {
            panic!("the constructor stages one packed root set: {staged:?}");
        };
        assert_eq!(
            values.len(),
            12,
            "the staged packet carries the twelve advertised roots"
        );
    }
    {
        let mut host = full.vm.host_context();
        fill_resource_table(&mut host, vm::resource::handle::DEFAULT_MAX_RESOURCES);
        assert_eq!(
            host.resource_count(),
            vm::resource::handle::DEFAULT_MAX_RESOURCES
        );
        // The same pending trigger as the root-capacity arm: one earlier
        // committed allocation at threshold two.
        heap::with_heap(&mut host, |heap| {
            heap.note_safepoint_commit();
            Ok(())
        })
        .expect("one pending committed allocation");
    }
    {
        full.vm.set_fuel(16 * 8);
        let error = full
            .vm
            .run()
            .expect_err("a full resource table must refuse the token");
        assert!(
            matches!(&error, VmError::HostError(message)
                if message.contains("resource_limit_exceeded")),
            "the refusal is the real push_resource limit, got {error:?}"
        );
    }
    assert_eq!(
        safepoint_progress(&mut full.vm),
        1,
        "a registration failure keeps the pending trigger"
    );
    assert_eq!(
        full.vm.locals()[usize::from(full.dest)],
        full.result_local,
        "the refused construction leaves the destination local unwritten"
    );
    {
        // The fault leaves the borrowed packet staged exactly as the compiler
        // packed it: a successful construction would have replaced the stack
        // with the single issued carrier instead.
        let staged = full.vm.stack().to_vec();
        let [Value::Array(values)] = staged.as_slice() else {
            panic!("the refused construction leaves the borrowed packet staged: {staged:?}");
        };
        assert_eq!(
            values.len(),
            12,
            "the refused construction appends no issued carrier to the borrowed packet"
        );
    }
    {
        let setup_tables = [
            full.target,
            full.a,
            full.b,
            full.weak,
            full.meta,
            full.orphan,
        ];
        let mut host = full.vm.host_context();
        let after = heap::stats(&mut host).expect("stats after the registration refusal");
        assert_eq!(
            after, full.stats,
            "the failed registration releases only its empty reservation"
        );
        assert_eq!(
            heap::saved_mark_watch(&host),
            Some(full.mark),
            "the registration failure keeps the saved Gray cursor and pending work"
        );
        assert_eq!(
            heap::saved_mark_query(&host),
            Some(("gray", true)),
            "the registration failure keeps the real Gray phase"
        );
        assert!(
            heap::table_in_gray(&host, full.target),
            "the rooted target keeps its Gray link"
        );
        assert_eq!(
            heap::copy_scan_meter(&mut host).expect("meter after the refusal"),
            full.work,
            "the failed registration charges no mark work"
        );
        assert!(
            !heap::saved_sweep_tail(&mut host).expect("tail after the refusal"),
            "the failed registration publishes no Release tail"
        );
        assert_eq!(
            host.resource_count(),
            vm::resource::handle::DEFAULT_MAX_RESOURCES,
            "the refused registration opens no token"
        );
        assert_eq!(
            graph_tokens(&mut host, setup_tables),
            full.tokens,
            "the existing tokens keep their typed bindings"
        );
        for (raw, table) in full.tokens.into_iter().zip(setup_tables) {
            let handle = ResourceHandle::from_raw(raw).expect("token handle");
            // Borrow only to compare the payload and drop it immediately: no
            // heap observation happens while the typed resource is borrowed.
            let bound = {
                let borrowed = host
                    .borrow_resource_with_key::<LuaTableResource>(handle, &LuaTableResource::key())
                    .expect("the existing token stays open");
                borrowed.get().table()
            };
            assert_eq!(
                bound, table,
                "the existing open token binds the exact table payload"
            );
        }
        assert_eq!(
            sample_graph(&mut host, setup_tables),
            full.graph,
            "the failure keeps the strong edge, both weak value edges, the weak metatable, \
             its raw __mode bytes, the root frame, and every table identity"
        );
        assert_eq!(
            heap::with_heap(&mut host, |heap| Ok(heap.saved_mark_gray_snapshot()))
                .expect("chain after the refusal")
                .expect("a saved mark keeps its ordinary Gray chain"),
            full.gray_chain,
            "the failure keeps the exact ordered Gray chain"
        );
        assert!(
            !heap::with_heap(&mut host, |heap| Ok(heap.slot_is_live(full.slot)))
                .expect("slot state"),
            "the reserved slot is free again"
        );
        assert_eq!(
            heap::with_heap(&mut host, |heap| Ok(heap.slot_generation(full.slot)))
                .expect("generation after the rollback"),
            Some(full.generation + 1),
            "the rollback advances exactly one generation on the real Lua slot"
        );
        assert!(
            !heap::with_heap(&mut host, |heap| Ok(heap.alive(full.spare)))
                .expect("the reserved generation is not live")
        );
        assert_eq!(
            heap::with_heap(&mut host, |heap| heap.issued_value(full.spare)),
            Err(HeapError::StaleHandle),
            "the rollback leaves no carrier for the reserved generation"
        );

        // Heap-level trial allocation, not a replayed production constructor:
        // the host fault froze this VM after the reservation rolled back, so the
        // original instruction cannot run again. The same heap is still here, so
        // claim the freed slot through the existing allocator helper. This is a
        // real free-list take that opens no typed token and does not touch the
        // parked Gray chain. The quota fillers stay in place for this claim, so
        // it proves the heap take needs no resource slot; they remain owned by
        // this arm and the recovery protocol is untouched.
        let claimed = heap::with_heap(&mut host, LuaHeap::alloc)
            .expect("the frozen heap still offers its free slot");
        assert_eq!(
            (claimed.slot(), claimed.generation()),
            (full.slot, full.generation + 1),
            "the failed slot is reallocated at the generation the rollback left"
        );
        assert!(
            heap::with_heap(&mut host, |heap| Ok(heap.slot_is_live(full.slot)))
                .expect("the trial slot is live"),
            "the heap-level trial occupies the same Lua slot"
        );
        assert_eq!(
            host.resource_count(),
            vm::resource::handle::DEFAULT_MAX_RESOURCES,
            "the heap-level trial opens no typed token"
        );
        assert_eq!(
            heap::copy_scan_meter(&mut host).expect("meter after the trial claim"),
            full.work,
            "the heap-level trial charges no mark work"
        );
        assert_eq!(
            heap::with_heap(&mut host, |heap| Ok(heap.saved_mark_gray_snapshot()))
                .expect("chain after the trial claim")
                .expect("a saved mark keeps its ordinary Gray chain"),
            full.gray_chain,
            "the heap-level trial does not touch the parked Gray chain"
        );
        heap::with_heap(&mut host, |heap| heap.rollback(claimed))
            .expect("the trial claim rolls back");
        assert!(
            !heap::with_heap(&mut host, |heap| Ok(heap.slot_is_live(full.slot)))
                .expect("the trial slot is free again"),
            "the trial rollback frees the same Lua slot"
        );
        assert_eq!(
            heap::with_heap(&mut host, |heap| Ok(heap.slot_generation(full.slot)))
                .expect("generation after the trial rollback"),
            Some(full.generation + 2),
            "the trial claim and rollback advance the same slot twice"
        );
        assert_eq!(
            heap::stats(&mut host)
                .expect("stats after the trial")
                .live_nodes,
            full.stats.live_nodes,
            "the trial leaves occupancy exactly as the refusal left it"
        );
    }

    // Positive arm: a second VM with the same paused Gray heap, the same packet
    // and pause IP, and one fewer resource fill, so the production constructor
    // registers its token. The following real SetEdge(1.0, 7.0) runs and the VM
    // halts normally.
    let mut retry = safepoint_gray_pause(&twelve);
    assert_safepoint_gray_pause_isomorphic(&retry, &full);
    let filled = {
        let mut host = retry.vm.host_context();
        fill_resource_table(&mut host, vm::resource::handle::DEFAULT_MAX_RESOURCES - 1);
        host.resource_count()
    };
    assert_eq!(filled, vm::resource::handle::DEFAULT_MAX_RESOURCES - 1);
    gc_apply(&mut retry.vm, "setstepmul", 1.0);
    retry.vm.set_fuel(16 * 8);
    assert_eq!(
        retry
            .vm
            .run()
            .expect("the production constructor registers the last resource slot"),
        VmStatus::Halted
    );
    assert_eq!(
        retry.vm.stack().len(),
        1,
        "only the SetEdge answer stays on the guest stack"
    );
    let written = retry.vm.locals()[usize::from(retry.dest)].clone();
    let issued = table_of_value(&mut retry.vm, &written);
    assert_eq!(
        issued.slot(),
        retry.slot,
        "the known free Lua slot is reused"
    );
    assert_eq!(
        issued.generation(),
        retry.generation,
        "the reused slot keeps its recorded generation"
    );
    let answer = retry.vm.stack()[0].clone();
    let (Value::Array(answer), Value::Array(carrier)) = (&answer, &written) else {
        panic!("the constructor and SetEdge exchange issued carriers")
    };
    assert!(
        Arc::ptr_eq(answer, carrier),
        "SetEdge returns the exact constructor carrier"
    );
    {
        let setup_tables = [
            retry.target,
            retry.a,
            retry.b,
            retry.weak,
            retry.meta,
            retry.orphan,
        ];
        let mut host = retry.vm.host_context();
        assert_eq!(
            host.resource_count(),
            vm::resource::handle::DEFAULT_MAX_RESOURCES,
            "the new table owns the last resource slot"
        );
        let raw = heap::with_heap(&mut host, |heap| heap.published_token(issued))
            .expect("the new table token");
        let handle = ResourceHandle::from_raw(raw).expect("new token handle");
        // Borrow only to compare the payload and drop it immediately: no heap
        // observation happens while the typed resource is borrowed.
        let bound = {
            let borrowed = host
                .borrow_resource_with_key::<LuaTableResource>(handle, &LuaTableResource::key())
                .expect("the new token is open");
            borrowed.get().table()
        };
        assert_eq!(
            bound, issued,
            "the newly issued open token binds this exact reused table"
        );
        assert!(
            heap::with_heap(&mut host, |heap| Ok(heap.slot_is_live(issued.slot())))
                .expect("the reused slot is live")
        );
        let after = heap::stats(&mut host).expect("stats after registration");
        assert_eq!(
            after.node_slots, retry.stats.node_slots,
            "registration reuses the free slot without growing storage"
        );
        assert_eq!(after.peak_nodes, retry.stats.peak_nodes);
        assert_eq!(after.live_nodes, retry.stats.live_nodes + 1);
        assert_eq!(after.live_roots, retry.stats.live_roots);
        assert_eq!(after.collections, retry.stats.collections);
        assert_eq!(
            heap::with_heap(&mut host, |heap| heap.number_value(issued, 1.0))
                .expect("the written value"),
            Value::Float(7.0),
            "the continuation reads back the stored Float value"
        );
        assert_eq!(
            graph_tokens(&mut host, setup_tables),
            retry.tokens,
            "the setup tokens keep their bindings"
        );
        assert_eq!(
            sample_graph(&mut host, setup_tables),
            retry.graph,
            "the continuation keeps the strong edge, both weak value edges, the weak metatable, \
             its raw __mode bytes, the root frame, and every table identity"
        );
        assert_eq!(heap::saved_mark_watch(&host), Some(retry.mark));
        assert_eq!(
            heap::copy_scan_meter(&mut host).unwrap(),
            retry.work,
            "a scalar first write on the new owner adds no marking work"
        );
        assert!(!heap::saved_sweep_tail(&mut host).unwrap());
    }
    assert_eq!(
        safepoint_progress(&mut retry.vm),
        1,
        "the skipped pulse keeps the trigger"
    );
    assert_eq!(
        retry.slot, full.slot,
        "the retry targets the same reusable Lua slot in an isomorphic arm"
    );
    assert_eq!(
        retry.generation, full.generation,
        "both arms start from the same free slot generation"
    );
    {
        let mut host = retry.vm.host_context();
        assert!(
            heap::with_heap(&mut host, |heap| Ok(heap.slot_is_live(retry.slot)))
                .expect("slot state"),
            "the retry's issued table occupies the same reusable slot"
        );
    }

    // --- two real registration calls from zero at threshold two -----------
    // The first call is active but below the threshold: it validates the
    // packet, publishes a real slot/token/carrier, and accrues one committed
    // allocation without running a pulse. The second call is then due and
    // starts a fresh ordinary cycle, which clears the window.
    let mut code = strong_and_weak_graph();
    let first = code.safepoint(6, &[3]);
    let second = code.safepoint(7, &[3, 6]);
    let (fuel, first_ip, second_ip) = (
        code.call_instructions[first],
        code.call_ips[first],
        code.call_ips[second],
    );
    let mut two = pause_before_final_call(code.program(true), fuel, first_ip);
    gc_apply(&mut two, "setpause", 400.0);
    gc_apply(&mut two, "restart", -1.0);
    advance_to_fuel_ip(&mut two, second_ip);
    assert_eq!(safepoint_progress(&mut two), 1);
    assert!(heap::saved_mark_watch(&two.host_context()).is_none());
    let first_table = table_local(&mut two, 6);
    assert!(table_alive(&mut two, first_table));
    gc_apply(&mut two, "setpause", 100.0);
    gc_apply(&mut two, "restart", -1.0);
    stage_one_run(&mut two);
    assert_eq!(safepoint_progress(&mut two), 0);
    assert!(saved_tail(&mut two).is_some());
    assert_eq!(table_local(&mut two, 6), first_table);
    let second_table = table_local(&mut two, 7);
    assert!(table_alive(&mut two, second_table));

    // --- real registration refusal does not accrue ------------------------
    let mut denied = safepoint_pause(&[0], 0);
    let denied_roots = {
        let host = denied.vm.host_context();
        heap::live_tables(&host)
    };
    {
        let mut host = denied.vm.host_context();
        fill_resource_table(&mut host, vm::resource::handle::DEFAULT_MAX_RESOURCES);
        let error = heap::publish_at_allocation_safepoint(&mut host, &denied_roots)
            .expect_err("a full resource table refuses the token");
        assert!(
            matches!(&error, HeapError::Scope(message) if message.contains("resource_limit_exceeded")),
            "the refusal is the real push_resource limit, got {error:?}"
        );
    }
    assert_eq!(
        safepoint_progress(&mut denied.vm),
        0,
        "a refused registration must not accrue committed progress"
    );
    {
        let host = denied.vm.host_context();
        assert_eq!(
            heap::saved_mark_watch(&host),
            denied.mark,
            "the refused registration leaves the saved mark untouched"
        );
    }

    // --- historical physical slots over the work bound --------------------
    // Retired and free slot records still occupy the physical vector. Even
    // though live nodes stay small, the enumerated token/owner upper bound
    // refuses the pulse before it scans. The allocation itself still commits
    // and keeps the trigger pending, exactly as the default fallback requires.
    let mut slots = safepoint_pause(&[0], 0);
    {
        let mut host = slots.vm.host_context();
        let mut grown = Vec::new();
        for _ in 0..40 {
            grown.push(heap::with_heap(&mut host, LuaHeap::alloc).expect("one spare table"));
        }
        for table in grown {
            heap::with_heap(&mut host, |heap| {
                heap.rollback(table)?;
                Ok(())
            })
            .expect("the spare slot is released");
        }
        let stats = heap::stats(&mut host).expect("stats");
        assert!(
            stats.node_slots > 32,
            "historical physical slots exceed the work bound: {stats:?}"
        );
        assert!(
            stats.live_nodes <= 8,
            "the live graph itself is still small: {stats:?}"
        );
        let bound = heap::with_heap(&mut host, |heap| Ok(heap.safepoint_work_bound()))
            .expect("O(1) work bound");
        assert_eq!(
            bound.slot_records, stats.node_slots,
            "a free-list reuse keeps the physical slot count unchanged"
        );
        assert!(bound.slot_records > 32, "the slot component is over bound");
        assert_eq!(
            bound.edge_records, stats.edge_slots,
            "the edge component is the occupied storage count"
        );
        assert_eq!(bound.slot_passes, 4, "snapshot, close, sweep and Owners");
        assert_eq!(
            bound.token_closes, bound.slot_records,
            "at most one token close per live unmarked slot"
        );
        match heap::with_heap(&mut host, |heap| heap.safepoint_pulse_preflight()) {
            Err(HeapError::MarkDenied) => {}
            other => panic!("the physical slot bound must refuse before any scan: {other:?}"),
        }
    }
    {
        let live_before = {
            let mut host = slots.vm.host_context();
            heap::take_scan_meter(&mut host).expect("scan meter");
            heap::live_tables(&host).len()
        };
        slots.vm.set_fuel(1);
        assert_eq!(slots.vm.run().unwrap(), VmStatus::Yielded);
        let mut host = slots.vm.host_context();
        let meter_after = heap::take_scan_meter(&mut host).expect("scan meter");
        assert_eq!(
            meter_after.node_slot_visits, 0,
            "a refused pulse visits no physical slot"
        );
        assert_eq!(
            meter_after.owner_head_checks, 0,
            "a refused pulse opens no owner chain"
        );
        assert_eq!(
            meter_after.token_closes, 0,
            "a refused pulse closes no token"
        );
        assert_eq!(
            heap::live_tables(&host).len(),
            live_before + 1,
            "the allocation issued one real table"
        );
        assert_eq!(
            heap::saved_mark_watch(&host),
            slots.mark,
            "the refused pulse leaves the exact saved mark"
        );
        assert!(
            !heap::saved_sweep_tail(&mut host).expect("tail query"),
            "the refused pulse publishes no tail"
        );
    }
    assert_eq!(
        safepoint_progress(&mut slots.vm),
        1,
        "the committed allocation keeps the pending trigger"
    );

    // --- weak cursor gaps over the occupied-edge bound --------------------
    // Every cleared weak value leaves an occupied edge record (a cursor gap).
    // These gaps are not live edges, but the Owners walk would still read every
    // record, so the pulse refuses on the occupied-edge upper bound.
    let mut code = weak_gap_graph();
    let position = code.safepoint(7, &[3]);
    code.edge(7, Value::Float(1.0), Value::Float(7.0));
    let ip = code.call_ips[position];
    let fuel = code.call_instructions[position];
    let mut gaps = pause_before_final_call(code.program(true), fuel, ip);
    let weak = table_local(&mut gaps, 3);
    {
        let mut host = gaps.host_context();
        // A real private pulse marks the caller weak owner, clears the
        // unrooted values into gaps, and finishes its Release tail. The
        // preparation uses the explicit test stepper, which does not apply the
        // production work bound; the bound under test is the following pulse.
        let budget = std::num::NonZeroU64::new(64).expect("positive budget");
        let mut batch = vec![weak];
        for _ in 0..64 {
            match heap::step_source_safepoint(&mut host, budget, batch)
                .expect("the preparation pulse")
            {
                StepOutcome::Completed(_) => break,
                StepOutcome::Paused { .. } | StepOutcome::Published { .. } => {}
            }
            batch = Vec::new();
        }
        let stats = heap::stats(&mut host).expect("stats");
        assert!(
            stats.edge_slots > 32,
            "occupied weak gaps exceed the edge bound: {stats:?}"
        );
        assert!(
            stats.live_edges <= 3,
            "the over-bound records are cleared gaps, not live entries: {stats:?}"
        );
        assert!(
            stats.node_slots <= 32,
            "the slot bound is not what refuses this pulse: {stats:?}"
        );
        let bound = heap::with_heap(&mut host, |heap| Ok(heap.safepoint_work_bound()))
            .expect("O(1) work bound");
        assert_eq!(
            bound.edge_records, stats.edge_slots,
            "the edge component includes weak-cleared cursor gaps"
        );
        assert!(bound.edge_records > 32, "the edge component is over bound");
        assert!(
            bound.slot_records <= 32,
            "the slot component stays inside its own bound"
        );
        assert_eq!(
            bound.token_closes, bound.slot_records,
            "token closes are itemised separately from the mark budget"
        );
        assert!(
            heap::with_heap(&mut host, |heap| Ok(heap.safepoint_direct_edge_room()))
                .expect("edge room"),
            "direct edge room is still available; the edge work bound is the refusal"
        );
        match heap::with_heap(&mut host, |heap| heap.safepoint_pulse_preflight()) {
            Err(HeapError::MarkDenied) => {}
            other => panic!("the occupied-edge bound must refuse before any scan: {other:?}"),
        }
    }
    {
        {
            let mut host = gaps.host_context();
            heap::take_scan_meter(&mut host).expect("scan meter");
        }
        gaps.set_fuel(1);
        assert_eq!(gaps.run().unwrap(), VmStatus::Yielded);
        let mut host = gaps.host_context();
        let meter_after = heap::take_scan_meter(&mut host).expect("scan meter");
        assert_eq!(
            meter_after.node_slot_visits, 0,
            "no physical slot is scanned"
        );
        assert_eq!(
            meter_after.owner_head_checks, 0,
            "the Owners walk does not start"
        );
        assert_eq!(meter_after.token_closes, 0, "no token is closed");
        assert!(
            !heap::saved_sweep_tail(&mut host).expect("tail query"),
            "no tail is published"
        );
        assert_eq!(
            heap::saved_mark_watch(&host),
            None,
            "an ineligible pulse opens no mark"
        );
    }
    assert_eq!(
        safepoint_progress(&mut gaps),
        1,
        "the committed allocation keeps the pending trigger"
    );

    // --- post-commit pulse error is reported independently -----------------
    // A foreign resource token on an unrooted doomed table makes the real
    // pending-close pass fail after the allocation was already committed. The
    // error must be the dedicated pulse attribution, the committed accounting
    // must stay, and the published table must not be rolled back.
    let mut failed = fresh_safepoint_pause(&[0], 0);
    {
        let mut host = failed.vm.host_context();
        let foreign = host
            .push_resource(QuotaFill)
            .expect("a foreign typed resource");
        let raw = foreign.handle().raw();
        heap::with_heap(&mut host, |heap| {
            let doomed = heap.alloc()?;
            heap.issue_carrier(doomed)?;
            heap.bind_token(doomed, raw)
        })
        .expect("a bare unmarked table with a foreign token");
    }
    let live_before_error = {
        let host = failed.vm.host_context();
        heap::live_tables(&host).len()
    };
    let entry = scheduler_record(&mut failed.vm);
    {
        failed.vm.set_fuel(1);
        let error = failed
            .vm
            .run()
            .expect_err("the doomed foreign token must fail the pulse");
        assert!(
            matches!(&error, VmError::HostError(message)
                if message.contains("allocation safepoint pulse failed after commit")),
            "a post-commit close failure has its own attribution, got {error:?}"
        );
    }
    let restored = scheduler_record(&mut failed.vm);
    assert_eq!(
        (restored.threshold, restored.debt, restored.logical_total),
        (entry.threshold, entry.debt, entry.logical_total),
        "a typed-close failure after the debt commit restores the entry threshold, debt and total: {restored:?}"
    );
    assert_eq!(
        safepoint_progress(&mut failed.vm),
        1,
        "a post-commit pulse error keeps the committed allocation accounting"
    );
    {
        let host = failed.vm.host_context();
        assert_eq!(
            heap::live_tables(&host).len(),
            live_before_error + 1,
            "the committed table and its slot are not rolled back"
        );
    }
}

// ---------------------------------------------------------------------------
// Production GC scheduler: options, state, the sealed automatic check, the
// host hard cap, one-cycle reporting, and the finalizer threshold bracket.

fn expect_number(value: &Value) -> f64 {
    match value {
        Value::Float(number) => *number,
        Value::Int(number) => *number as f64,
        other => panic!("expected a Lua number, got {other:?}"),
    }
}

fn expect_bool(value: &Value) -> bool {
    match value {
        Value::Bool(flag) => *flag,
        other => panic!("expected a Lua boolean, got {other:?}"),
    }
}

/// The weak owner is the live issued table holding the `orphan` edge. Its
/// value reads nil exactly when the Owners walk published the clear; if the
/// whole weak owner was swept, the orphan is gone as well.
fn weak_orphan_present(vm: &mut Vm) -> bool {
    let weak = {
        let host = vm.host_context();
        heap::live_tables(&host)
            .into_iter()
            .find(|table| heap::utf8_edge_watch(&host, *table, "orphan").is_some())
    };
    let Some(weak) = weak else {
        return false;
    };
    !matches!(
        heap::with_heap(&mut vm.host_context(), |heap| heap
            .named_value(weak, "orphan"))
        .expect("weak.orphan"),
        Value::Null
    )
}

/// Roots the weak owner in one explicit frame so a published clear leaves the
/// owner alive and its cleared edge record observable.
fn root_weak_owner(vm: &mut Vm) {
    let weak = table_local(vm, 3);
    root_graph(vm, &[weak], 1);
}

fn run_one_safepoint(vm: &mut Vm) {
    vm.set_fuel(1);
    assert_eq!(
        vm.run().expect("the sealed safepoint call"),
        VmStatus::Yielded
    );
}

#[test]
fn scheduler_gc_float_data_matches_oracle() {
    let mut vm = safepoint_pause(&[0], 0).vm;
    let mut readback = |name: &str, data: Value| {
        gc_apply(&mut vm, "setpause", 200.0);
        assert_eq!(
            gc_option(&mut vm, Some(Value::string("setpause")), Some(data))
                .unwrap_or_else(|err| panic!("{name}: {err}")),
            Value::Float(200.0),
            "previous pause for {name}"
        );
        gc_apply(&mut vm, "setpause", 200.0)
    };

    // Readbacks from the locked LuaJIT x86-64 oracle with the JIT disabled.
    for (name, number, expected, equivalent) in [
        ("fraction", 16.75, 16, None),
        ("negative-fraction", -16.75, -16, None),
        ("max-truncation", 2147483647.9, i32::MAX, None),
        ("max-plus-one", 2147483648.0, i32::MIN, Some("2147483648.0")),
        ("min-truncation", -2147483648.9, i32::MIN, None),
        ("min-minus-one", -2147483649.0, i32::MIN, None),
        ("nan", f64::NAN, i32::MIN, Some("NaN")),
        ("positive-infinity", f64::INFINITY, i32::MIN, Some("inf")),
        ("negative-infinity", f64::NEG_INFINITY, i32::MIN, None),
        ("negative-zero", -0.0, 0, None),
    ] {
        let actual = readback(name, Value::Float(number));
        assert_eq!(
            actual,
            Value::Float(f64::from(expected)),
            "readback for {name}"
        );
        if let Some(text) = equivalent {
            assert_eq!(
                readback(text, Value::string(text)),
                actual,
                "readback for {text:?}"
            );
        }
    }

    for (number, expected) in [(16, 16.0), (4_294_967_312, 16.0)] {
        assert_eq!(
            readback("direct integer", Value::Int(number)),
            Value::Float(expected),
            "readback for integer {number}"
        );
    }
}

#[test]
fn scheduler_gc_numeric_string_data_matches_oracle() {
    let mut vm = safepoint_pause(&[0], 0).vm;
    let mut check = |name: &str, text: Option<&str>, expected: Option<i32>| {
        let before = step_snapshot(&mut vm);
        let result = gc_option(
            &mut vm,
            Some(Value::string("setpause")),
            text.map(Value::string),
        );
        match expected {
            Some(_) => assert_eq!(
                result.unwrap_or_else(|err| panic!("{name}: {err}")),
                Value::Float(200.0),
                "{name}"
            ),
            None => {
                let err = result.expect_err(name).to_string();
                assert!(
                    err.contains(
                        "bad argument #2 to 'collectgarbage' (number expected, got string)"
                    ),
                    "{name}: {err}"
                );
                assert_eq!(step_snapshot(&mut vm), before, "{name}");
            }
        }
        assert_eq!(
            gc_apply(&mut vm, "setpause", 200.0),
            Value::Float(f64::from(expected.unwrap_or(200))),
            "{name}"
        );
    };

    // Readbacks from the locked LuaJIT x86-64, JIT-off oracle. None denotes
    // a refusal in the result column and omission in the input column.
    const MIN: Option<i32> = Some(i32::MIN);
    check("absent", None, Some(0));
    for (name, text, expected) in [
        ("decimal", "16", Some(16)),
        ("decimal-fraction", "16.75", Some(16)),
        ("negative-fraction", "-16.75", Some(-16)),
        ("decimal-exp", "1.6e1", Some(16)),
        ("ascii-space", " \t+16\r\n", Some(16)),
        ("hex", "0x10", Some(16)),
        ("signed-hex", "-0X10", Some(-16)),
        ("hex-exp", "0x1p4", Some(16)),
        ("hex-fraction", "0x1.08p4", Some(16)),
        ("binary", "0b10000", Some(16)),
        ("uint-suffix", "16ULL", None),
        ("non-ascii-space", "\u{a0}16\u{a0}", None),
        ("nan", "NaN", MIN),
        ("infinity", "inf", MIN),
        ("signed-infinity", "+inf", MIN),
        ("overflow", "1e309", MIN),
        ("i32-overflow", "2147483648", MIN),
        ("empty", "", None),
        ("trailing", "16junk", None),
        // 17 integer-conversion boundaries.
        ("vt-ff", "\x0b16\x0c", Some(16)),
        ("nul", "16\0", None),
        ("underscore", "1_6", None),
        (
            "bin64",
            "0b1000000000000000000000000000000000000000000000000000000000000000",
            MIN,
        ),
        (
            "bin65",
            "0b10000000000000000000000000000000000000000000000000000000000000000",
            None,
        ),
        (
            "bin-padding",
            "0b000000000000000000000000000000000000000000000000000000000000000001",
            Some(1),
        ),
        ("bin-not-binary", "0b102", None),
        ("dec-exp-last", "1e1048575", MIN),
        ("dec-exp-refuse", "1e1048576", None),
        ("hex-exp-last", "0x1p1048575", MIN),
        ("hex-exp-refuse", "0x1p1048576", None),
        ("hex-below-tie", "0x1.fffffffffffff7", Some(1)),
        ("hex-tie", "0x1.fffffffffffff8", Some(2)),
        ("i32-max-fraction", "2147483647.9", Some(i32::MAX)),
        ("i32-outside", "2147483648", MIN),
        ("signed-nan", "-nAn", MIN),
        ("internal-space", "+ 16", None),
    ] {
        check(name, Some(text), expected);
    }
    // 27 grammar and rounding boundaries, including generated long inputs.
    for (text, expected) in [
        ("InFiNiTy", MIN),
        ("-inf", MIN),
        ("+nan", MIN),
        ("+0X10", Some(16)),
        ("-0B10000", Some(-16)),
        ("0X1P4", Some(16)),
        (".5", Some(0)),
        ("5.", Some(5)),
        ("0x.8", Some(0)),
        ("0x1.", Some(1)),
        ("2147483646.9999999999999999", Some(i32::MAX)),
        ("-2147483647.9", Some(-2147483647)),
        ("-2147483649", MIN),
    ] {
        check(text, Some(text), expected);
    }
    for prefix in ["1e", "0x1p"] {
        for (suffix, expected) in [
            ("+1048575", MIN),
            ("+1048576", None),
            ("-1048575", Some(0)),
            ("-1048576", None),
        ] {
            let text = format!("{prefix}{suffix}");
            check(&text, Some(&text), expected);
        }
    }
    for prefix in ["0.", "0x0."] {
        for (zeros, expected) in [(1_048_574, Some(0)), (1_048_575, None)] {
            check(
                &format!("{prefix}zeroes-{zeros}"),
                Some(&format!("{prefix}{}1", "0".repeat(zeros))),
                expected,
            );
        }
        check(
            &format!("{prefix}trailing-zeroes"),
            Some(&format!("{prefix}1{}", "0".repeat(1_048_576))),
            Some(0),
        );
    }
    for text in [
        "+", "0x", "0b", ".", "0x.p1", "0b1.0", "0b1e1", "1e+", "1..0", "0x1p-", "++1",
    ] {
        check(text, Some(text), None);
    }
    for text in ["1e+00000000000", "0X1P-00000000000"] {
        check(text, Some(text), Some(1));
    }
    // An in-range explicit exponent can cancel a distant decimal point.
    // Parsing the whole spelling directly with Rust saturates this exponent.
    for text in [
        format!("0.{}1e1048575", "0".repeat(1_048_574)),
        format!("1{}e-1048575", "0".repeat(1_048_575)),
    ] {
        check("large decimal exponent cancellation", Some(&text), Some(1));
    }

    assert_eq!(
        gc_option(
            &mut vm,
            Some(Value::string("setstepmul")),
            Some(Value::string("0x20"))
        )
        .unwrap(),
        Value::Float(200.0)
    );
    assert_eq!(gc_apply(&mut vm, "setstepmul", 200.0), Value::Float(32.0));
    let before = step_snapshot(&mut vm);
    for data in [
        Value::Bool(true),
        Value::array(Vec::new()),
        Value::map(Default::default()),
        Value::bytes(b"16".to_vec()),
        Value::string("junk"),
    ] {
        let err = gc_option(&mut vm, Some(Value::string("stop")), Some(data))
            .unwrap_err()
            .to_string();
        assert!(err.contains("bad argument #2"), "{err}");
        assert_eq!(step_snapshot(&mut vm), before);
    }
    let err = gc_option(
        &mut vm,
        Some(Value::string("bogus")),
        Some(Value::string("junk")),
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("bad argument #1") && err.contains("invalid option 'bogus'"),
        "{err}"
    );
    assert_eq!(step_snapshot(&mut vm), before);

    for valid in [true, false] {
        let mut code = Code::default();
        code.constant(Value::string("junk"));
        let expected = if valid {
            code.roots(&[]);
            "bad argument #2 to 'collectgarbage' (number expected, got string)"
        } else {
            code.constant(Value::Null);
            "collection requires a packed root set"
        };
        code.step_call(true);
        let (fuel, ip) = final_call_pause(&code);
        let mut vm = pause_before_call(code.program(true), fuel, ip, Collection::Enabled);
        let before = step_snapshot(&mut vm);
        vm.set_fuel(1_000);
        assert_host_error(&mut vm, expected);
        assert_eq!(step_snapshot(&mut vm), before);
    }
}

#[test]
fn scheduler_options_report_upstream_returns_and_defaults() {
    // Fixture bounds: physical slots, edge records, Core resources, packet
    // width. The graph is far inside the 4096-node / 8192-edge production cap.
    let mut vm = safepoint_pause(&[0], 0).vm;
    let stats = heap_stats(&mut vm);
    assert!(
        stats.node_slots <= 4096,
        "fixture records physical slots: {stats:?}"
    );
    assert!(
        stats.edge_slots <= 8192,
        "fixture records edge records: {stats:?}"
    );
    assert!(stats.node_slots < 32, "the option fixture is small");
    let resources = vm.host_context().resource_count();
    assert!(
        resources > 0 && resources < vm::resource::handle::DEFAULT_MAX_RESOURCES,
        "Core resources: {resources}"
    );

    // A separate scope is created with its own record: 200/200 and the
    // initial `4*total` threshold of an empty heap.
    let mut fresh = safepoint_pause(&[0], 0).vm;
    let defaults = scheduler_record(&mut fresh);
    assert_eq!(defaults.pause, 200, "documented pause default");
    assert_eq!(defaults.stepmul, 200, "documented stepmul default");
    assert_eq!(defaults.threshold, 0, "4*total at scope creation");
    assert_eq!(defaults.debt, 0);

    let previous_pause = gc_option(
        &mut fresh,
        Some(Value::string("setpause")),
        Some(Value::Float(200.0)),
    )
    .expect("default setpause readback");
    assert_eq!(expect_number(&previous_pause), 200.0);
    let previous_mul = gc_option(
        &mut fresh,
        Some(Value::string("setstepmul")),
        Some(Value::Float(200.0)),
    )
    .expect("default setstepmul readback");
    assert_eq!(expect_number(&previous_mul), 200.0);
    // Write-back of the same values keeps the defaults.
    assert_eq!(
        expect_number(
            &gc_option(
                &mut fresh,
                Some(Value::string("setpause")),
                Some(Value::Float(200.0))
            )
            .unwrap()
        ),
        200.0
    );
    assert_eq!(
        expect_number(
            &gc_option(
                &mut fresh,
                Some(Value::string("setstepmul")),
                Some(Value::Float(200.0))
            )
            .unwrap()
        ),
        200.0
    );

    // Return types per option, structurally matching gc-option-surface.lua.
    assert_eq!(
        gc_option(&mut vm, Some(Value::string("stop")), None).unwrap(),
        Value::Float(0.0)
    );
    assert_eq!(
        gc_option(&mut vm, Some(Value::string("isrunning")), None).unwrap(),
        Value::Bool(false)
    );
    assert_eq!(
        gc_option(&mut vm, Some(Value::string("restart")), None).unwrap(),
        Value::Float(0.0)
    );
    assert_eq!(
        gc_option(&mut vm, Some(Value::string("isrunning")), None).unwrap(),
        Value::Bool(true)
    );
    assert_eq!(
        gc_option(&mut vm, Some(Value::string("collect")), None).unwrap(),
        Value::Float(0.0)
    );
    assert!(matches!(
        gc_option(&mut vm, Some(Value::string("count")), None).unwrap(),
        Value::Float(_)
    ));
    let mut bound = Code::default();
    bound.table(0);
    bound.step(Value::Float(0.0), &[]);
    assert!(matches!(run(bound).stack(), [Value::Bool(_)]));
    assert!(matches!(
        gc_option(
            &mut vm,
            Some(Value::string("setpause")),
            Some(Value::Float(200.0))
        )
        .unwrap(),
        Value::Float(_)
    ));
    assert!(matches!(
        gc_option(
            &mut vm,
            Some(Value::string("setstepmul")),
            Some(Value::Float(200.0))
        )
        .unwrap(),
        Value::Float(_)
    ));

    // An absent or `nil` first argument means collect.
    assert!(matches!(
        gc_option(&mut vm, None, None).unwrap(),
        Value::Float(_)
    ));
    assert!(matches!(
        gc_option(&mut vm, Some(Value::Null), None).unwrap(),
        Value::Float(_)
    ));

    // `count` keeps the sub-KiB fraction of the logical total. If the small
    // fixture's logical byte total lands on an exact 1024-byte multiple after
    // `Slot`/`Edge` layout changes, store a 1-byte key so the total is
    // guaranteed non-KiB-aligned regardless of record size.
    {
        let mut host = vm.host_context();
        heap::with_heap(&mut host, |heap| {
            if heap.logical_bytes() % 1024 == 0 {
                let table = heap.alloc()?;
                heap.write_guest_scalar(
                    table,
                    &heap::GuestKey::Bytes(b"k".to_vec()),
                    Value::Float(1.0),
                )?;
            }
            Ok(())
        })
        .unwrap();
    }
    let count = expect_number(&gc_option(&mut vm, Some(Value::string("count")), None).unwrap());
    assert!(
        (count * 1024.0) % 1024.0 != 0.0,
        "count is not truncated to whole KiB: {count}"
    );

    // Readbacks for integer, numeric-string and fractional spellings. The
    // setter returns the previous stored `int32`, which truncates toward zero.
    let anchor = 17.0;
    gc_apply(&mut vm, "setstepmul", anchor);
    let observed = |vm: &mut Vm, value: Value| {
        let previous =
            expect_number(&gc_option(vm, Some(Value::string("setstepmul")), Some(value)).unwrap());
        assert_eq!(previous, anchor, "the anchor was the previous stepmul");
        expect_number(
            &gc_option(
                vm,
                Some(Value::string("setstepmul")),
                Some(Value::Float(anchor)),
            )
            .unwrap(),
        )
    };
    assert_eq!(observed(&mut vm, Value::Float(41.0)), 41.0, "integer");
    assert_eq!(
        observed(&mut vm, Value::string("41")),
        41.0,
        "numeric string"
    );
    assert_eq!(
        observed(&mut vm, Value::string("41.9")),
        41.0,
        "positive fractional string truncates"
    );
    assert_eq!(
        observed(&mut vm, Value::Float(41.9)),
        41.0,
        "positive fractional number truncates"
    );
    assert_eq!(
        observed(&mut vm, Value::string("-1.9")),
        -1.0,
        "negative fractional string truncates toward zero"
    );
    assert_eq!(
        observed(&mut vm, Value::Float(-1.9)),
        -1.0,
        "negative fractional number truncates toward zero"
    );
    assert_eq!(
        expect_number(
            &gc_option(
                &mut vm,
                Some(Value::string("setstepmul")),
                Some(Value::Float(200.0))
            )
            .unwrap()
        ),
        17.0,
        "restore reports the anchor"
    );

    // The option matches before the second argument converts. An unknown
    // option never reaches the data conversion, while `count`/`stop` convert
    // and reject a bad data value even though they ignore it.
    let mut seen = 0usize;
    let mut bump = || {
        seen += 1;
        Value::Float(7.0)
    };
    // Guest argument evaluation precedes both checks; an ignored data value
    // (and an ignored third value) still run.
    let data = bump();
    let ignored_third = bump();
    assert!(matches!(ignored_third, Value::Float(_)));
    gc_option(&mut vm, Some(Value::string("count")), Some(data)).unwrap();
    assert_eq!(seen, 2, "both evaluated values ran");

    let unknown = gc_option(
        &mut vm,
        Some(Value::string("bogus")),
        Some(Value::array(Vec::new())),
    )
    .unwrap_err();
    let unknown = format!("{unknown:?}");
    assert!(
        unknown.contains("invalid option 'bogus'"),
        "unknown option wins: {unknown}"
    );
    assert!(
        !unknown.contains("argument #2"),
        "the data argument was not converted: {unknown}"
    );
    for option in ["count", "stop"] {
        let error = gc_option(
            &mut vm,
            Some(Value::string(option)),
            Some(Value::array(Vec::new())),
        )
        .unwrap_err();
        let message = format!("{error:?}");
        assert!(
            message.contains("argument #2") && message.contains("number expected"),
            "{option} still converts its data: {message}"
        );
    }
    // A numeric option names the invalid option rather than a type error.
    let numeric = gc_option(&mut vm, Some(Value::Float(6.0)), None).unwrap_err();
    assert!(format!("{numeric:?}").contains("invalid option '6'"));

    // Upstream receipt fields: defaults 200/200, two evaluated bump values,
    // unknown/invalid diagnostics distinct, count fractional.
    assert_eq!(scheduler_record(&mut fresh).pause, 200);
    assert_eq!(scheduler_record(&mut fresh).stepmul, 200);
}

#[test]
fn scheduler_stop_restart_and_isrunning() {
    let mut vm = safepoint_pause_with(&[0], 0, false, true).vm;
    root_weak_owner(&mut vm);
    let stats = heap_stats(&mut vm);
    assert!(stats.node_slots <= 32 && stats.edge_slots <= 32);
    let resources = vm.host_context().resource_count();
    assert!(resources < vm::resource::handle::DEFAULT_MAX_RESOURCES);

    // --- stopped arm: no automatic work, independent weak orphan kept ----
    assert_eq!(
        gc_option(&mut vm, Some(Value::string("stop")), None).unwrap(),
        Value::Float(0.0)
    );
    assert!(!expect_bool(
        &gc_option(&mut vm, Some(Value::string("isrunning")), None).unwrap()
    ));
    let stopped = scheduler_record(&mut vm);
    assert_eq!(stopped.threshold, heap::LJ_MAX_MEM);
    assert!(weak_orphan_present(&mut vm));
    // One safepoint allocation at the same graph and allocation count.
    run_one_safepoint(&mut vm);
    assert!(weak_orphan_present(&mut vm), "stopped keeps the orphan");
    assert_eq!(
        heap_stats(&mut vm).collections,
        0,
        "stopped accrues no collection"
    );
    assert!(saved_tail(&mut vm).is_none(), "stopped opens no tail");
    assert_eq!(
        scheduler_record(&mut vm).threshold,
        heap::LJ_MAX_MEM,
        "stopped threshold survives the allocation"
    );

    // --- restart restores `isrunning` without clearing the orphan ---------
    assert_eq!(
        gc_option(
            &mut vm,
            Some(Value::string("restart")),
            Some(Value::Float(0.0))
        )
        .unwrap(),
        Value::Float(0.0)
    );
    assert!(expect_bool(
        &gc_option(&mut vm, Some(Value::string("isrunning")), None).unwrap()
    ));
    let restarted = scheduler_record(&mut vm);
    assert_eq!(
        restarted.threshold, restarted.logical_total,
        "restart with non -1 data stores the current total"
    );
    assert!(weak_orphan_present(&mut vm), "restart clears no orphan");

    // `restart(-1)` scales with the pause: 100 differs from 200.
    gc_apply(&mut vm, "setpause", 100.0);
    gc_apply(&mut vm, "restart", -1.0);
    let scaled_100 = scheduler_record(&mut vm);
    assert_eq!(
        scaled_100.threshold,
        (scaled_100.logical_total / 100) * 100,
        "restart(-1) uses the pause-scaled total"
    );
    gc_apply(&mut vm, "setpause", 200.0);
    gc_apply(&mut vm, "restart", -1.0);
    let scaled_200 = scheduler_record(&mut vm);
    assert_eq!(
        scaled_200.threshold,
        (scaled_200.logical_total / 100) * 200,
        "pause 200 scales the same total differently"
    );
    assert_ne!(
        scaled_100.threshold, scaled_200.threshold,
        "pause 100 and pause 200 differ"
    );

    // A finite threshold re-entered from stopped really runs again.
    gc_apply(&mut vm, "setpause", 200.0);
    assert_eq!(
        gc_option(
            &mut vm,
            Some(Value::string("restart")),
            Some(Value::Float(0.0))
        )
        .unwrap(),
        Value::Float(0.0)
    );
    let meter_before = {
        let mut host = vm.host_context();
        heap::copy_scan_meter(&mut host).expect("meter before")
    };
    stage_one_run(&mut vm);
    assert!(matches!(vm.stack().last(), Some(Value::Bool(_))));
    let meter_after = {
        let mut host = vm.host_context();
        heap::copy_scan_meter(&mut host).expect("meter after")
    };
    assert!(
        meter_after.node_slot_visits > meter_before.node_slot_visits,
        "the re-entered finite threshold advanced a real mark unit"
    );
    assert!(expect_bool(
        &gc_option(&mut vm, Some(Value::string("isrunning")), None).unwrap()
    ));
}

#[test]
fn scheduler_auto_check_runs_only_on_the_sealed_safepoint() {
    // --- due arm: the default threshold is due and the pulse publishes -----
    let mut due = fresh_safepoint_pause(&[0], 0).vm;
    root_weak_owner(&mut due);
    let due_stats = heap_stats(&mut due);
    assert!(due_stats.node_slots <= 32 && due_stats.edge_slots <= 32);
    assert!(weak_orphan_present(&mut due));
    run_one_safepoint(&mut due);
    assert!(
        !weak_orphan_present(&mut due),
        "the due arm clears the orphan"
    );
    assert!(
        saved_tail(&mut due).is_some(),
        "the due arm publishes the weak edges and saves the Release tail"
    );
    assert_eq!(
        heap_stats(&mut due).collections,
        0,
        "publication is not completion"
    );
    assert_eq!(
        safepoint_progress(&mut due),
        0,
        "the served pulse clears the committed window"
    );
    let due_record = scheduler_record(&mut due);
    assert_eq!(
        due_record.logical_total, due_record.threshold,
        "the post-loop rule pins total==threshold after a committed pulse: {due_record:?}"
    );

    // --- below-threshold arm: pause-scaled threshold above the total --------
    let mut below = fresh_safepoint_pause(&[0], 0).vm;
    root_weak_owner(&mut below);
    gc_apply(&mut below, "restart", -1.0);
    run_one_safepoint(&mut below);
    assert!(weak_orphan_present(&mut below), "below threshold keeps it");
    assert!(saved_tail(&mut below).is_none());
    assert_eq!(
        safepoint_progress(&mut below),
        1,
        "a below-threshold allocation keeps the pending trigger"
    );
    let below_record = scheduler_record(&mut below);
    assert!(
        below_record.threshold > below_record.logical_total,
        "the pause-scaled threshold stays above the total: {below_record:?}"
    );

    // --- stopped arm -------------------------------------------------------
    let mut stopped = fresh_safepoint_pause(&[0], 0).vm;
    root_weak_owner(&mut stopped);
    gc_apply(&mut stopped, "stop", 0.0);
    run_one_safepoint(&mut stopped);
    assert!(weak_orphan_present(&mut stopped), "stopped keeps it");
    assert!(saved_tail(&mut stopped).is_none());
    assert_eq!(safepoint_progress(&mut stopped), 1);
    assert_eq!(scheduler_record(&mut stopped).threshold, heap::LJ_MAX_MEM);

    // --- multiplier arm: a ten-visit ceiling parks the mark ----------------
    let mut limited = fresh_safepoint_pause(&[0], 0).vm;
    root_weak_owner(&mut limited);
    gc_apply(&mut limited, "setstepmul", 1.0);
    run_one_safepoint(&mut limited);
    assert!(weak_orphan_present(&mut limited), "a short run keeps it");
    assert!(saved_tail(&mut limited).is_none());
    assert_eq!(
        safepoint_progress(&mut limited),
        1,
        "a marking pause keeps the allocation trigger armed"
    );
    assert!(
        heap::saved_mark_watch(&limited.host_context()).is_some_and(|watch| watch.phase != "done"),
        "the multiplier arm parks a saved mark"
    );

    // --- zero multiplier arm: unlimited, but the graph must fit the preflight
    // Physical slots and occupied edges are the preflight components; both
    // stay inside the 32/32 bound, so `setstepmul(0)` really completes.
    let mut unlimited = fresh_safepoint_pause(&[0], 0).vm;
    root_weak_owner(&mut unlimited);
    let bound_stats = heap_stats(&mut unlimited);
    assert!(
        bound_stats.node_slots <= heap::SAFEPOINT_GRAPH_SLOT_BOUND
            && bound_stats.edge_slots <= heap::SAFEPOINT_GRAPH_EDGE_BOUND,
        "graph {:?} is inside the 32-slot/32-edge cap",
        bound_stats
    );
    gc_apply(&mut unlimited, "setstepmul", 0.0);
    run_one_safepoint(&mut unlimited);
    assert!(
        !weak_orphan_present(&mut unlimited),
        "an unlimited run inside the cap completes the mark and clears the orphan"
    );
    assert!(saved_tail(&mut unlimited).is_some());

    // --- no ordinary allocation advances the phase -------------------------
    let mut ordinary = bind(strong_and_weak_graph().program(true), Collection::Enabled);
    assert_eq!(ordinary.run().unwrap(), VmStatus::Halted);
    assert_eq!(
        heap_stats(&mut ordinary).collections,
        0,
        "ordinary allocation meters nothing"
    );
    assert!(saved_tail(&mut ordinary).is_none());
    {
        let host = ordinary.host_context();
        assert_eq!(
            heap::saved_mark_query(&host),
            None,
            "ordinary allocation opens no mark"
        );
        let tables = heap::live_tables(&host);
        assert!(
            tables
                .iter()
                .any(|table| heap::utf8_edge_watch(&host, *table, "link").is_some()),
            "the neighbourhood graph is unchanged"
        );
    }
    assert!(weak_orphan_present(&mut ordinary));
    assert_eq!(scheduler_record(&mut ordinary).threshold, 0);
}

fn scheduler_ceiling(suffix: impl FnOnce(&mut Code)) -> Vm {
    let (mut vm, _) = stage_one_graph(16, 1.0, 0, suffix);
    assert_eq!(
        heap::saved_mark_query(&vm.host_context()).unwrap().0,
        "reset"
    );
    // Grow during Reset so the real driver sees all physical records.
    while heap_stats(&mut vm).node_slots < 32 {
        heap::publish_guest(&mut vm.host_context()).unwrap();
    }
    let owner = table_local(&mut vm, 0);
    for key in 1..=21 {
        heap::with_heap(&mut vm.host_context(), |heap| {
            heap.set_number_scalar(owner, f64::from(key), Value::Float(1.0))
        })
        .unwrap();
    }
    let stats = heap_stats(&mut vm);
    assert_eq!(
        (stats.node_slots, stats.edge_slots, stats.root_slots),
        (32, 32, 16)
    );
    assert_eq!(
        heap::with_heap(&mut vm.host_context(), |heap| Ok(heap.free_slot_count())).unwrap(),
        0
    );
    vm
}

fn scheduler_drained(vm: &mut Vm) -> bool {
    let mut host = vm.host_context();
    let meter = heap::copy_scan_meter(&mut host).unwrap();
    let drained = heap::with_heap(&mut host, |heap| Ok(heap.scheduler_mark_drained())).unwrap();
    assert_eq!(
        heap::copy_scan_meter(&mut host).unwrap(),
        meter,
        "quiescence does no work"
    );
    drained
}

#[test]
fn scheduler_hard_cap_keeps_the_phase_and_advances_later() {
    let mut vm = scheduler_ceiling(|code| {
        code.step(Value::Float(0.0), &[]);
    });
    let _ = stage_one_budget(&mut vm, 240);
    assert!(scheduler_drained(&mut vm));
    let before = step_snapshot(&mut vm);
    assert_eq!(
        stage_one_budget(&mut vm, 495),
        heap::SchedulerPulse::Paused {
            progressed: false,
            remaining: 495
        }
    );
    let after = step_snapshot(&mut vm);
    assert_eq!(after.record, before.record);
    assert_eq!(after.accounting, before.accounting);
    assert_eq!(after.mark, before.mark);
    assert_eq!(after.stats, before.stats);
    assert_eq!(after.resources, before.resources);
    assert_eq!(
        after.meter,
        ScanMeter {
            ordinary_root_submissions: before.meter.ordinary_root_submissions + 1,
            ..before.meter
        }
    );
    assert!(after.tail.is_none());
    assert_eq!(
        stage_one_budget(&mut vm, 10),
        heap::SchedulerPulse::Paused {
            progressed: false,
            remaining: 10
        }
    );
    assert_eq!(scheduler_record(&mut vm), before.record);
    assert_eq!(
        stage_one_budget(&mut vm, 496),
        heap::SchedulerPulse::Paused {
            progressed: true,
            remaining: 0
        }
    );
    let published = step_snapshot(&mut vm);
    let tail = published.tail.unwrap();
    assert_eq!(
        (tail.phase, tail.cursor, tail.dead_len),
        (SavedTailPhase::Release, 0, 20)
    );
    assert!(published.mark.is_none());
    assert_eq!(published.resources + 20, before.resources);
    assert_eq!(published.stats.collections, before.stats.collections);
    let charged = (published.meter.node_slot_visits - after.meter.node_slot_visits)
        + (published.meter.owner_head_checks - after.meter.owner_head_checks)
        + (published.meter.sweep_edge_checks - after.meter.sweep_edge_checks)
        + (published.meter.token_closes - after.meter.token_closes) * 10;
    assert!(charged > 0 && charged <= 496);
    gc_apply(&mut vm, "setstepmul", 50.0);
    stage_one_run(&mut vm);
    assert_eq!(vm.stack(), &[Value::Bool(true)]);
    assert_eq!(
        heap_stats(&mut vm).collections,
        before.stats.collections + 1
    );
}

#[test]
fn scheduler_collect_reports_one_cycle() {
    // --- full collection without a tail: exactly one completion ----------
    let mut whole = safepoint_pause(&[0], 0).vm;
    root_weak_owner(&mut whole);
    assert_eq!(heap_stats(&mut whole).collections, 0);
    assert_eq!(
        gc_option(&mut whole, Some(Value::string("collect")), None).unwrap(),
        Value::Float(0.0)
    );
    assert_eq!(
        heap_stats(&mut whole).collections,
        1,
        "collect reports one completion"
    );
    assert!(!weak_orphan_present(&mut whole));
    assert!(saved_tail(&mut whole).is_none());
    let after = scheduler_record(&mut whole);
    assert!(after.threshold != 0 && after.threshold != heap::LJ_MAX_MEM);
    assert_eq!(after.debt, 0, "completion clears debt");

    // --- collect over a live tail finishes it, then reports the fresh cycle --
    // The former live-tail refusal is gone: the call first resumes the parked
    // publication to completion and then runs one fresh cycle from its own
    // roots, so the completion counter rises by exactly two.
    let mut pending = fresh_safepoint_pause(&[0], 0).vm;
    root_weak_owner(&mut pending);
    run_one_safepoint(&mut pending);
    assert!(
        saved_tail(&mut pending).is_some(),
        "the due pulse published a live tail"
    );
    let tail = saved_tail(&mut pending).expect("the parked tail");
    let before = heap_stats(&mut pending).collections;
    assert_eq!(
        gc_option(&mut pending, Some(Value::string("collect")), None).unwrap(),
        Value::Float(0.0)
    );
    let after = heap_stats(&mut pending);
    assert_eq!(
        after.collections,
        before + 2,
        "the finished tail and the fresh cycle each report one completion: {tail:?}"
    );
    assert!(
        saved_tail(&mut pending).is_none(),
        "a full collect returns with no parked tail"
    );
    assert!(
        !weak_orphan_present(&mut pending),
        "the parked cycle's weak clear is published exactly once"
    );

    // A genuine ordinary mark and bound steps share one budget each.
    let mut ip_after_close = None;
    let mut stepped = scheduler_ceiling(|code| {
        let close = code.step(Value::Float(0.0), &[]);
        ip_after_close = Some(code.call_ips[close] + 4);
        code.ignore();
        code.step(Value::Float(0.0), &[]);
    });
    let _ = stage_one_budget(&mut stepped, 240);
    assert!(scheduler_drained(&mut stepped));
    gc_apply(&mut stepped, "setstepmul", 50.0);
    let before = step_snapshot(&mut stepped);
    advance_to_fuel_ip(&mut stepped, ip_after_close.unwrap());
    assert_eq!(stepped.stack().last(), Some(&Value::Bool(false)));
    let partial = step_snapshot(&mut stepped);
    assert_eq!(partial.stats.collections, before.stats.collections);
    assert!(partial.meter.token_closes > before.meter.token_closes);
    let tail = partial.tail.unwrap();
    assert_eq!((tail.phase, tail.cursor), (SavedTailPhase::Release, 4));
    stage_one_run(&mut stepped);
    assert_eq!(stepped.stack(), &[Value::Bool(true)]);
    let after = step_snapshot(&mut stepped);
    assert_eq!(after.stats.collections, before.stats.collections + 1);
    assert_eq!(
        after.meter.ordinary_root_submissions,
        partial.meter.ordinary_root_submissions
    );
    assert_eq!(after.meter.mark_passes, before.meter.mark_passes);
    assert!(after.tail.is_none());
}

#[test]
fn scheduler_finalizer_threshold_is_restored() {
    let mut vm = safepoint_pause(&[0], 0).vm;
    root_weak_owner(&mut vm);
    let outer = scheduler_record(&mut vm);
    assert_eq!(outer.threshold, 0, "fresh scope: 4*total of an empty heap");

    // --- callback entry stops the scheduler -------------------------------
    {
        let mut host = vm.host_context();
        crate::host_owner::enter_finalizer_callback(&mut host).expect("enter the callback");
    }
    let inside = scheduler_record(&mut vm);
    assert_eq!(
        inside.threshold,
        heap::LJ_MAX_MEM,
        "callback entry sees the stopped threshold"
    );
    assert!(!expect_bool(
        &gc_option(&mut vm, Some(Value::string("isrunning")), None).unwrap()
    ));

    // `restart` changes the readable threshold without admitting a step.
    gc_apply(&mut vm, "restart", -1.0);
    let restarted = scheduler_record(&mut vm);
    assert_eq!(
        restarted.threshold,
        (restarted.logical_total / 100) * 200,
        "restart(-1) inside the callback writes the pause-scaled threshold"
    );
    assert!(expect_bool(
        &gc_option(&mut vm, Some(Value::string("isrunning")), None).unwrap()
    ));
    let before = step_snapshot(&mut vm);
    assert_eq!(gc_apply(&mut vm, "step", 1.0), Value::Bool(false));
    assert_eq!(
        step_snapshot(&mut vm),
        before,
        "step must leave the bracket untouched"
    );

    // `pause` and `stepmul` written inside persist.
    gc_apply(&mut vm, "setpause", 150.0);
    gc_apply(&mut vm, "setstepmul", 75.0);

    // --- normal return restores the outer threshold -----------------------
    {
        let mut host = vm.host_context();
        crate::host_owner::leave_finalizer_callback(&mut host).expect("leave the callback");
    }
    let after_normal = scheduler_record(&mut vm);
    assert_eq!(
        after_normal.threshold, outer.threshold,
        "the outer threshold returns on normal exit"
    );
    assert_eq!(after_normal.pause, 150, "pause written inside persists");
    assert_eq!(after_normal.stepmul, 75, "stepmul written inside persists");

    // --- an error exit restores through the same leave path ----------------
    // Finalizer-driven arms are out of scope in this slice: no real `__gc`
    // callback body is executed here. This is deliberately the helper-level
    // bracket the future driver calls on a throw — enter, observe an error
    // from the owner surface, leave — and it must restore the saved threshold
    // exactly like a normal exit.
    {
        let mut host = vm.host_context();
        crate::host_owner::enter_finalizer_callback(&mut host).expect("enter the callback");
    }
    let error = gc_option(&mut vm, Some(Value::string("not-an-option")), None)
        .expect_err("an owner-surface error inside the callback");
    assert!(
        format!("{error:?}").contains("invalid option"),
        "the callback error is the real option refusal, got {error:?}"
    );
    {
        let mut host = vm.host_context();
        crate::host_owner::leave_finalizer_callback(&mut host).expect("leave after the error");
    }
    assert_eq!(
        scheduler_record(&mut vm).threshold,
        after_normal.threshold,
        "the outer threshold returns after the callback's error exit"
    );
    assert_eq!(scheduler_record(&mut vm).pause, 150);
    assert_eq!(scheduler_record(&mut vm).stepmul, 75);
}

fn finalizer_at_child(fault: bool) -> (Vm, heap::SchedulerState, usize) {
    // ADAPTED from tests/fixtures/luajit/strict-userdata/finalizer-complete.lua:
    // LuaJIT's host-only `newproxy` is not an approved public Lua constructor;
    // preserve the exact finalizer script structure via the approved private
    // owner TestUserdataHostAdapter (`__host_new_userdata`).
    use super::host_owner::stdlib_runtime::TestUserdataHostAdapter;

    let compiled = compile_adapted_lua(
        "scheduler-finalizer-complete-adapted",
        concat!(
            "-- ADAPTED from tests/fixtures/luajit/strict-userdata/finalizer-complete.lua\n",
            "do\n",
            "    local u = __host_new_userdata(true)\n",
            "    local function check(proxy)\n",
            "        local t = {}\n",
            "        local other = __host_new_userdata(false)\n",
            "        t[1] = proxy\n",
            "        assert(rawequal(t[1], proxy))\n",
            "        error(\"\\000\\255\", 0)\n",
            "    end\n",
            "    local mt = getmetatable(u)\n",
            "    mt.__gc = check\n",
            "end\n",
            "collectgarbage(\"collect\")\n",
            "do end\n",
            "do do end end\n",
            "do do do end end end\n",
            "return\n",
        ),
    );
    let mut program = compiled.program.with_local_count(compiled.locals);

    fn run_to_child_entry(program: Program) -> (Vm, heap::SchedulerState, usize, usize) {
        let next_ips = find_import_call_ips(&program, "lua_call::finalizer_next");
        assert!(!next_ips.is_empty(), "missing lua_call::finalizer_next");
        let mut vm = Vm::new_with_jit_config(
            program,
            vm::JitConfig {
                enabled: false,
                ..Default::default()
            },
        );
        let mut registry = HostFunctionRegistry::empty();
        register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut vm).unwrap();
        install(&mut vm, Collection::Enabled).unwrap();
        vm.host_context()
            .scope_state_or_insert_with(TestUserdataHostAdapter::default)
            .unwrap();
        run_to_any_ip(&mut vm, &next_ips, 16_384);
        assert!(
            heap::pending_finalizer_count(&mut vm.host_context()).unwrap() > 0,
            "pending finalizer must be queued before lua_call::finalizer_next"
        );
        assert!(!finalizer_bracket_open(&mut vm));
        let outer = scheduler_record(&mut vm);
        assert_ne!(outer.threshold, heap::LJ_MAX_MEM);
        let helper_depth = vm.call_depth();
        for _ in 0..256 {
            vm.recharge_fuel(1).unwrap();
            assert_eq!(
                Collection::run_vm(&mut vm, None).unwrap(),
                VmStatus::Yielded
            );
            assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
            if vm.call_depth() == helper_depth + 1 {
                let entry = vm.ip();
                return (vm, outer, helper_depth, entry);
            }
        }
        panic!("missing entry into __gc finalizer callback");
    }

    let (vm, outer, helper_depth, entry) = run_to_child_entry(program.clone());
    if !fault {
        return (vm, outer, helper_depth);
    }
    // Patch the first instruction of the __gc callback to Pop (+ Nop padding)
    // so the child triggers an actual VM StackUnderflow before its first
    // allocation.
    let op = OpCode::try_from(program.code[entry]).unwrap();
    let len = 1 + op.operand_len();
    program.code[entry] = OpCode::Pop as u8;
    for byte in &mut program.code[entry + 1..entry + len] {
        *byte = OpCode::Nop as u8;
    }
    program = vm::decode_program(&vm::encode_program(&program).unwrap()).unwrap();
    let (vm, outer, helper_depth, fault_entry) = run_to_child_entry(program);
    assert_eq!(fault_entry, entry);
    (vm, outer, helper_depth)
}

fn finalizer_done_ips(program: &Program) -> (usize, usize) {
    let ips = find_import_call_ips(program, "lua_call::finalizer_done");
    assert_eq!(ips.len(), 1, "expected one lua_call::finalizer_done site");
    let ip = ips[0];
    let op = OpCode::try_from(program.code[ip]).unwrap();
    assert_eq!(op, OpCode::Call);
    (ip, ip + 1 + op.operand_len())
}

fn run_to_fuel_ip(vm: &mut Vm, target: usize) {
    for _ in 0..256 {
        assert_eq!(Collection::run_vm(vm, None).unwrap(), VmStatus::Yielded);
        assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
        if vm.ip() == target {
            return;
        }
        vm.recharge_fuel(1).unwrap();
    }
    panic!("missing Fuel yield at {target:#x}");
}

fn advance_to_fuel_ip(vm: &mut Vm, target: usize) {
    vm.recharge_fuel(1).unwrap();
    run_to_fuel_ip(vm, target);
}

fn find_import_call_ips(program: &Program, name: &str) -> Vec<usize> {
    let mut ips = Vec::new();
    for region in &program.function_regions {
        let mut ip = region.start_ip as usize;
        let end = region.end_ip as usize;
        while ip < end {
            let op = OpCode::try_from(program.code[ip]).unwrap();
            if op == OpCode::Call {
                let idx = u16::from_le_bytes(program.code[ip + 1..ip + 3].try_into().unwrap());
                if program
                    .imports
                    .get(usize::from(idx))
                    .is_some_and(|import| import.name == name)
                {
                    ips.push(ip);
                }
            }
            ip += 1 + op.operand_len();
        }
    }
    ips
}

fn run_to_any_ip(vm: &mut Vm, targets: &[usize], max_steps: usize) {
    assert!(!targets.is_empty(), "no target IPs to pause at");
    vm.set_fuel_check_interval(1).unwrap();
    vm.set_fuel(1);
    for _ in 0..max_steps {
        if targets.contains(&vm.ip()) {
            return;
        }
        assert_eq!(Collection::run_vm(vm, None).unwrap(), VmStatus::Yielded);
        assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
        if targets.contains(&vm.ip()) {
            return;
        }
        vm.recharge_fuel(1).unwrap();
    }
    panic!("missing Fuel yield at any target IP {targets:?}");
}

fn run_until_collections(vm: &mut Vm, target_collections: u32, max_steps: usize) {
    vm.set_fuel_check_interval(1).unwrap();
    for _ in 0..max_steps {
        if heap_stats(vm).collections >= target_collections {
            return;
        }
        vm.set_fuel(1);
        assert_eq!(Collection::run_vm(vm, None).unwrap(), VmStatus::Yielded);
        assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
        if heap_stats(vm).collections >= target_collections {
            return;
        }
    }
    panic!("collection count did not reach {target_collections}");
}

fn find_metatable_closure_owner(
    vm: &mut Vm,
    field: &[u8],
) -> (
    TableRef,
    TableRef,
    heap::ClosureRef,
    std::sync::Weak<vm::CallableValue>,
) {
    let raw_ints: Vec<i64> = vm
        .locals()
        .iter()
        .chain(vm.stack().iter())
        .filter_map(|value| match value {
            Value::Int(raw) if *raw > 0 => Some(*raw),
            _ => None,
        })
        .collect();
    let mut tables = Vec::new();
    for raw in raw_ints {
        if let Some(identity) = super::host_owner::value_carrier::table_identity(vm, raw) {
            if !tables.contains(&identity.table) {
                tables.push(identity.table);
            }
        }
    }
    let key = heap::GuestKey::Bytes(field.to_vec());
    let mut found = Vec::new();
    heap::with_heap(&mut vm.host_context(), |h| {
        for table in tables {
            if let Some(meta) = h.metatable(table)? {
                if let heap::StoredField::Closure(closure) = h.read_guest(meta, &key)? {
                    let weak = Arc::downgrade(&h.closure_callable(closure)?);
                    found.push((table, meta, closure, weak));
                }
            }
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(
        found.len(),
        1,
        "expected unique live table with metatable closure {:?}, got {}",
        String::from_utf8_lossy(field),
        found.len()
    );
    found.pop().unwrap()
}

#[test]
fn table_length_callback_survives_only_through_the_attached_metatable() {
    let call_cat = super::host_owner::call_catalog().unwrap();
    let table_cat = super::host_owner::table_catalog().unwrap();

    // 1. Real current-source fixture: VMBC round-trip, typed host schemas, and
    // exact Lua product projection.
    let fixture_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-table-length/after-collect.lua");
    let compiled = vm::compile_source_file_with_options(
        &fixture_path,
        pd_vm_compat_frontends::strict_lua_compile_options().unwrap(),
    )
    .unwrap();
    let fixture_program =
        vm::decode_program(&vm::encode_program(&compiled.program).unwrap()).unwrap();
    vm::validate_program(
        &fixture_program,
        u16::try_from(fixture_program.imports.len()).unwrap(),
    )
    .unwrap();
    fn schema<'a>(program: &'a Program, name: &str) -> &'a HostImportSchema {
        let i = program
            .imports
            .iter()
            .position(|import| import.name == name)
            .unwrap_or_else(|| panic!("missing import {name}"));
        program.host_import_schemas()[i].as_ref().unwrap()
    }
    assert_eq!(
        schema(&fixture_program, "lua_call::meta_field"),
        &HostImportSchema::from_function(
            &call_cat,
            call_cat.function("lua_call::meta_field").unwrap()
        )
    );
    assert_eq!(
        schema(&fixture_program, "lua_call::guest_collect"),
        &HostImportSchema::from_function(
            &call_cat,
            call_cat.function("lua_call::guest_collect").unwrap()
        )
    );
    assert_ne!(
        schema(&fixture_program, "lua_call::meta_field").fingerprint,
        schema(&fixture_program, "lua_table::new").fingerprint
    );
    assert_eq!(
        schema(&fixture_program, "lua_table::new"),
        &HostImportSchema::from_function(&table_cat, table_cat.function("lua_table::new").unwrap())
    );
    let registry = registry();
    let mut fixture_vm = Vm::new_with_jit_config(
        fixture_program,
        vm::JitConfig {
            enabled: false,
            ..vm::JitConfig::default()
        },
    );
    registry.bind_vm_cached(&mut fixture_vm).unwrap();
    install(&mut fixture_vm, Collection::Enabled).unwrap();
    run_to_halted_bounded(&mut fixture_vm, 1_000, 128);
    assert_eq!(
        Collection::product_values(&mut fixture_vm).unwrap(),
        vec![Value::Float(37.0)]
    );

    // 2. Attached-metatable-only survival across full collection: `m` and
    // `length` live in a completed helper frame before `collectgarbage('collect')`,
    // so no local lease or frame slot retains them and they survive strictly
    // through `t`'s metatable.
    let scoped = compile_adapted_lua(
        "owner-table-length-scoped",
        concat!(
            "local t = {7, 11}\n",
            "local function attach(target)\n",
            "  local function length(first, second)\n",
            "    return first[1] + second[2] + 19\n",
            "  end\n",
            "  local m = {}\n",
            "  m.__len = length\n",
            "  setmetatable(target, m)\n",
            "end\n",
            "attach(t)\n",
            "collectgarbage('collect')\n",
            "return #t\n",
        ),
    );
    let program = vm::decode_program(&vm::encode_program(&scoped.program).unwrap()).unwrap();
    vm::validate_program(&program, u16::try_from(program.imports.len()).unwrap()).unwrap();
    let collect_ips = find_import_call_ips(&program, "lua_call::guest_collect");
    let fresh = || {
        let mut vm = Vm::new_with_jit_config(
            program.clone(),
            vm::JitConfig {
                enabled: false,
                ..vm::JitConfig::default()
            },
        );
        registry.bind_vm_cached(&mut vm).unwrap();
        install(&mut vm, Collection::Enabled).unwrap();
        vm
    };

    for detached in [false, true] {
        let mut vm = fresh();
        run_to_any_ip(&mut vm, &collect_ips, 200_000);
        let (receiver, metatable, closure, callback) =
            find_metatable_closure_owner(&mut vm, b"__len");
        assert_eq!(
            super::host_owner::table_runtime::table_lease_count(&mut vm, metatable),
            0,
            "metatable must have no live local lease before collect"
        );
        let strong_before = callback.strong_count();
        assert!(
            strong_before >= 1,
            "published __len closure must hold a live callable carrier"
        );
        let before = heap::with_heap(&mut vm.host_context(), |h| {
            if detached {
                h.set_metatable(receiver, None)?;
            }
            Ok(h.stats().collections)
        })
        .unwrap();
        run_until_collections(&mut vm, before + 1, 50_000);
        heap::with_heap(&mut vm.host_context(), |h| {
            assert_eq!(h.stats().collections, before + 1);
            assert!(h.alive(receiver));
            assert_eq!(h.alive(metatable), !detached);
            assert_eq!(h.closure_alive(closure), !detached);
            if detached {
                assert!(matches!(
                    h.closure_callable(closure),
                    Err(heap::HeapError::StaleHandle)
                ));
            } else {
                assert_eq!(h.metatable(receiver)?, Some(metatable));
                assert_eq!(
                    h.read_guest(metatable, &heap::GuestKey::Bytes(b"__len".to_vec()))?,
                    heap::StoredField::Closure(closure)
                );
                assert!(callback.ptr_eq(&Arc::downgrade(&h.closure_callable(closure)?)));
                // Mutate t[2] after collection to prove dynamic __len execution
                // on the live table rather than a constant-result surrogate.
                h.set_number_scalar(receiver, 2.0, Value::Float(40.0))?;
            }
            Ok(())
        })
        .unwrap();
        if detached {
            // The VM root keeps the reusable FunctionItem prototype, while
            // collecting the detached closure releases the heap's callable clone.
            assert_eq!(callback.strong_count(), strong_before - 1);
            vm.clear_fuel();
            assert_eq!(Collection::run_vm(&mut vm, None).unwrap(), VmStatus::Halted);
            assert_eq!(
                Collection::product_values(&mut vm).unwrap(),
                vec![Value::Float(2.0)],
                "detached metatable falls back to raw table length"
            );
            vm.reset_for_reuse().unwrap();
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(matches!(
                vm.poll_reset_for_reuse(&mut cx),
                std::task::Poll::Ready(Ok(()))
            ));
            assert!(callback.upgrade().is_none());
            continue;
        }

        assert_eq!(callback.strong_count(), strong_before);
        vm.clear_fuel();
        assert_eq!(Collection::run_vm(&mut vm, None).unwrap(), VmStatus::Halted);
        assert_eq!(
            Collection::product_values(&mut vm).unwrap(),
            vec![Value::Float(66.0)]
        );

        vm.reset_for_reuse().unwrap();
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(matches!(
            vm.poll_reset_for_reuse(&mut cx),
            std::task::Poll::Ready(Ok(()))
        ));
        assert!(vm.host_context().scope_state::<LuaHeap>().is_none());
        assert!(callback.upgrade().is_none());
        install(&mut vm, Collection::Enabled).unwrap();
        run_to_halted_bounded(&mut vm, 1_000, 128);
        assert_eq!(
            Collection::product_values(&mut vm).unwrap(),
            vec![Value::Float(37.0)]
        );
        assert_eq!(snapshot(&mut vm).0.collections, before + 1);
    }
}

#[test]
fn table_iteration_calls_original_hook_and_step_after_full_collection() {
    let call_cat = super::host_owner::call_catalog().unwrap();
    let registry = registry();
    for kind in ["pairs", "ipairs"] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "tests/fixtures/luajit/{kind}-custom-post-collect.lua"
        ));
        let compiled = vm::compile_source_file_with_options(
            &path,
            pd_vm_compat_frontends::strict_lua_compile_options().unwrap(),
        )
        .unwrap();
        let program = vm::decode_program(&vm::encode_program(&compiled.program).unwrap()).unwrap();
        vm::validate_program(&program, u16::try_from(program.imports.len()).unwrap()).unwrap();
        for required in [
            "lua_call::meta_field",
            "lua_call::guest_set_meta",
            "lua_call::guest_collect",
        ] {
            let idx = program
                .imports
                .iter()
                .position(|import| import.name == required)
                .unwrap_or_else(|| panic!("{kind}: missing import {required}"));
            assert_eq!(
                program.host_import_schemas()[idx].as_ref().unwrap(),
                &HostImportSchema::from_function(&call_cat, call_cat.function(required).unwrap())
            );
        }

        let collect_ips = find_import_call_ips(&program, "lua_call::guest_collect");
        let mut vm = Vm::new_with_jit_config(
            program.clone(),
            vm::JitConfig {
                enabled: false,
                ..vm::JitConfig::default()
            },
        );
        registry.bind_vm_cached(&mut vm).unwrap();
        install(&mut vm, Collection::Enabled).unwrap();
        run_to_any_ip(&mut vm, &collect_ips, 200_000);

        let expected_field = format!("__{kind}");
        let (receiver_id, metatable, hook_closure, hook_weak) =
            find_metatable_closure_owner(&mut vm, expected_field.as_bytes());
        assert_eq!(
            super::host_owner::table_runtime::table_lease_count(&mut vm, metatable),
            0,
            "{kind}: metatable must survive only through receiver attachment"
        );
        let before = heap_stats(&mut vm).collections;
        run_until_collections(&mut vm, before + 1, 50_000);
        heap::with_heap(&mut vm.host_context(), |h| {
            assert_eq!(h.stats().collections, before + 1);
            assert!(h.alive(receiver_id));
            assert!(h.alive(metatable));
            assert!(h.closure_alive(hook_closure));
            assert_eq!(h.metatable(receiver_id)?, Some(metatable));
            assert_eq!(
                h.read_guest(
                    metatable,
                    &heap::GuestKey::Bytes(expected_field.as_bytes().to_vec())
                )?,
                heap::StoredField::Closure(hook_closure)
            );
            // Mutate t[3] after GC from 11 to 29 to prove dynamic post-GC
            // iterator evaluation on the live receiver rather than cached state.
            h.set_number_scalar(receiver_id, 3.0, Value::Float(29.0))?;
            Ok(())
        })
        .unwrap();
        assert!(hook_weak.upgrade().is_some());

        vm.clear_fuel();
        assert_eq!(Collection::run_vm(&mut vm, None).unwrap(), VmStatus::Halted);
        assert_eq!(
            Collection::product_values(&mut vm).unwrap(),
            vec![Value::Float(31.0)],
            "{kind}: mutated post-GC iteration must observe t[1]=2 + t[3]=29"
        );

        vm.reset_for_reuse().unwrap();
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(matches!(
            vm.poll_reset_for_reuse(&mut cx),
            std::task::Poll::Ready(Ok(()))
        ));
        assert!(hook_weak.upgrade().is_none());
        install(&mut vm, Collection::Enabled).unwrap();
        run_to_halted_bounded(&mut vm, 1_000, 128);
        assert_eq!(
            Collection::product_values(&mut vm).unwrap(),
            vec![Value::Float(13.0)],
            "{kind}: clean post-reset run must return 13"
        );

        // Exact evaluation counts, control progression, receiver identity, and
        // side effects after full collection (1 hook call, 3 step calls with
        // controls 3/4/5, 2 loop body executions, no 4th step or extra hook).
        let trace_source = format!(
            concat!(
                "local t = {{2, 5, 11}}\n",
                "t[2] = nil\n",
                "t[5] = 19\n",
                "local hook_calls = 0\n",
                "local step_calls = 0\n",
                "local body_calls = 0\n",
                "local controls = {{}}\n",
                "local state_ok = true\n",
                "do\n",
                "    local function step(state, control)\n",
                "        step_calls = step_calls + 1\n",
                "        controls[step_calls] = control\n",
                "        if not rawequal(state, t) then state_ok = false end\n",
                "        if control == 3 then return 4, state[1] end\n",
                "        if control == 4 then return 5, state[3] end\n",
                "        return nil, 1000\n",
                "    end\n",
                "    local function hook(self)\n",
                "        hook_calls = hook_calls + 1\n",
                "        if not rawequal(self, t) then state_ok = false end\n",
                "        return step, self, 3\n",
                "    end\n",
                "    local mt = {{}}\n",
                "    mt.__{kind} = hook\n",
                "    setmetatable(t, mt)\n",
                "end\n",
                "collectgarbage(\"collect\")\n",
                "local sum = 0\n",
                "for k, v in {kind}(t) do\n",
                "    body_calls = body_calls + 1\n",
                "    sum = sum + v\n",
                "end\n",
                "return sum, hook_calls, step_calls, body_calls, controls[1], controls[2], controls[3], state_ok\n",
            ),
            kind = kind,
        );
        let trace_compiled =
            compile_adapted_lua(&format!("owner-iter-trace-{kind}"), &trace_source);
        let mut trace_vm = Vm::new_with_jit_config(
            trace_compiled
                .program
                .with_local_count(trace_compiled.locals),
            vm::JitConfig {
                enabled: false,
                ..vm::JitConfig::default()
            },
        );
        registry.bind_vm_cached(&mut trace_vm).unwrap();
        install(&mut trace_vm, Collection::Enabled).unwrap();
        run_to_halted_bounded(&mut trace_vm, 1_000, 128);
        assert_eq!(
            Collection::product_values(&mut trace_vm).unwrap(),
            vec![
                Value::Float(13.0),
                Value::Float(1.0),
                Value::Float(3.0),
                Value::Float(2.0),
                Value::Float(3.0),
                Value::Float(4.0),
                Value::Float(5.0),
                Value::Bool(true),
            ],
            "{kind}: exact post-GC hook/step/body counts and receiver identity"
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct StepSnapshot {
    tail: Option<SavedTailState>,
    stats: HeapStats,
    record: heap::SchedulerState,
    frame: Option<heap::RootFrameId>,
    mark: Option<SavedMarkWatch>,
    accounting: (u64, bool),
    meter: ScanMeter,
    resources: usize,
}

fn step_snapshot(vm: &mut Vm) -> StepSnapshot {
    let (tail, stats, record, frame) = tail_contract(vm);
    let mut host = vm.host_context();
    StepSnapshot {
        tail,
        stats,
        record,
        frame,
        mark: heap::saved_mark_watch(&host),
        accounting: heap::with_heap(&mut host, |heap| Ok(heap.scheduler_release_accounting()))
            .unwrap(),
        meter: heap::copy_scan_meter(&mut host).unwrap(),
        resources: host.resource_count(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WeakStepLane {
    Legacy,
    InterpreterControl,
    Aot,
}

#[test]
fn production_bound_step_weak_value_scan_meter() {
    run_weak_value_scan_meter(WeakStepLane::Legacy, &mut None);
}

#[test]
fn production_aot_step_weak_value_reclamation() {
    let mut frozen_vmbc = None;
    run_weak_value_scan_meter(WeakStepLane::InterpreterControl, &mut frozen_vmbc);
    run_weak_value_scan_meter(WeakStepLane::Aot, &mut frozen_vmbc);
}

#[test]
fn production_aot_step_weak_value_reclamation_sparse() {
    assert_wide_weak_step_parity("sparse");
}

#[test]
fn production_aot_step_weak_value_reclamation_more_live() {
    assert_wide_weak_step_parity("more_live");
}

#[test]
fn production_close_enumeration_visits_only_bound_slots() {
    // The high close window may enumerate only slots that actually store a
    // host token. Two real production graphs with the same live/bound work
    // but 8 vs 32 capacity must differ only by the all-slot Select and
    // Snapshot walks (2N): the bound enumeration visits the same real slots
    // in both, and one Release still follows. This is a business assertion on
    // the existing measurement helper, not a new host or guest path.
    let mut frozen_compact = None;
    let compact = run_selected_weak_step(
        WeakStepLane::InterpreterControl,
        &mut frozen_compact,
        Some("compact"),
    );
    let mut frozen_sparse = None;
    let sparse = run_selected_weak_step(
        WeakStepLane::InterpreterControl,
        &mut frozen_sparse,
        Some("sparse"),
    );
    let high = |observations: &[WeakStepObservation], case: &str| {
        let observation = observations
            .iter()
            .find(|observation| observation.stage == "high")
            .unwrap_or_else(|| panic!("{case}: missing high close window"));
        let visits =
            observation.after.meter.node_slot_visits - observation.before.meter.node_slot_visits;
        let slots = u64::from(observation.before.stats.node_slots);
        let bound = observation.before.resources as u64;
        assert_eq!(
            visits,
            2 * slots + bound + 1,
            "{case}: the close window must enumerate {bound} bound slots, \
             walk all {slots} slots twice for Select/Snapshot, and one Release"
        );
        assert_eq!(
            observation.after.meter.token_closes - observation.before.meter.token_closes,
            1,
            "{case}: exactly one real typed close"
        );
        assert_eq!(
            observation.after.meter.token_slot_checks - observation.before.meter.token_slot_checks,
            2,
            "{case}: the close rechecks and clears the exact slot"
        );
        (slots, bound, visits)
    };
    let compact = high(&compact, "compact");
    let sparse = high(&sparse, "sparse");
    assert_eq!(compact.1, sparse.1, "same live and bound work");
    assert_eq!(
        sparse.2 - compact.2,
        2 * (sparse.0 - compact.0),
        "capacity 8 -> 32 with the same bound work adds only Select/Snapshot 2N"
    );
    assert!(
        compact.2 < 3 * compact.0 + 1,
        "compact enumeration must not visit tokenless slots"
    );
    assert!(
        sparse.2 < 3 * sparse.0 + 1,
        "sparse enumeration must not visit tokenless slots"
    );
}

#[test]
fn bound_slot_index_tracks_bind_close_reuse_and_userdata() {
    // Minimal Rust state witness for the private index the production close
    // window walks. It covers the table bind/unbind, a real typed userdata
    // bind/unbind, the duplicate-binding refusal, the release boundary, and
    // slot reuse. The production graphs above cover the actual typed close
    // and its survivor read-back; this witness does not close a Core resource.
    let limits = HeapLimits {
        nodes: 8,
        roots: 4,
        edges: 8,
        max_generation: 8,
    };
    let mut heap = LuaHeap::new(limits);
    let table = heap.alloc().expect("table");
    heap.bind_token(table, 41).expect("bind table token");
    assert_eq!(heap.bound_slots_witness(), vec![table.slot()]);

    let userdata = heap.alloc_userdata().expect("userdata");
    heap.bind_userdata_token(userdata, 42)
        .expect("bind userdata token");
    let mut expected = vec![table.slot(), userdata.slot()];
    expected.sort_unstable();
    assert_eq!(heap.bound_slots_witness(), expected);
    assert_eq!(
        heap.bind_token(table, 43),
        Err(HeapError::StaleHandle),
        "a duplicate binding must not add a second record"
    );
    assert_eq!(heap.bound_slots_witness(), expected);

    heap.unbind_userdata_token(userdata)
        .expect("unbind userdata token");
    assert_eq!(heap.bound_slots_witness(), vec![table.slot()]);

    heap.unbind_token(table).expect("unbind table token");
    assert!(heap.bound_slots_witness().is_empty());

    heap.rollback(table)
        .expect("release the unbound table slot");
    let reused = heap.alloc().expect("reuse the released table slot");
    assert_eq!(reused.slot(), table.slot());
    assert_ne!(reused.generation(), table.generation());
    let later = heap.alloc().expect("later table");
    // Bind the higher slot first; the index must still report the lower slot
    // first, so the order is slot order and not binding order.
    heap.bind_token(later, 45).expect("bind later table token");
    heap.bind_token(reused, 44)
        .expect("bind reused table token");
    assert_eq!(
        heap.bound_slots_witness(),
        vec![reused.slot(), later.slot()],
        "the index is ascending by slot, not by binding order"
    );
}

#[test]
fn production_step_closes_only_unreachable_typed_userdata() {
    // One real VM and one real production step. Local 0 holds the ordinary
    // issued table that the step's exact root packet keeps alive. While that
    // same frame is paused immediately before the dispatch, two
    // non-finalizable typed userdata are issued through the production
    // boundary: the first is attached to the rooted table with the public
    // numeric userdata edge, the second has neither an edge nor a root. The
    // unchanged production close window must then close exactly the
    // unreachable typed Core resource and leave the reachable one open and
    // readable through its kept edge. This is a typed resource close, not a
    // Lua guest finalizer callback.
    let mut code = Code::default();
    code.table(0);
    let step = code.step(Value::Float(0.0), &[0]);
    let ip = code.call_ips[step];
    let fuel = code.call_instructions[step];
    let mut vm = pause_before_call(code.program(true), fuel, ip, Collection::Enabled);
    let table = table_local(&mut vm, 0);

    let (kept, doomed, kept_raw, doomed_raw) = {
        let mut host = vm.host_context();
        let kept = heap::publish_userdata(&mut host).expect("kept typed userdata");
        let doomed = heap::publish_userdata(&mut host).expect("doomed typed userdata");
        assert_eq!(kept.domain(), doomed.domain(), "one heap domain");
        assert_ne!(kept.slot(), doomed.slot(), "two independent slots");
        heap::with_heap(&mut host, |heap| heap.set_number_userdata(table, 1.0, kept))
            .expect("the rooted table holds the kept userdata");
        let heap = host.scope_state::<LuaHeap>().expect("installed heap");
        assert!(heap.userdata_alive(kept) && heap.userdata_alive(doomed));
        assert_eq!(heap.number_userdata(table, 1.0).unwrap(), Some(kept));
        assert_eq!(
            heap.number_userdata(table, 2.0).unwrap(),
            None,
            "the doomed userdata has no edge"
        );
        let kept_raw = heap.published_userdata_token(kept).expect("kept token");
        let doomed_raw = heap.published_userdata_token(doomed).expect("doomed token");
        assert_ne!(kept_raw, doomed_raw, "two independent typed resources");
        for (raw, expected) in [(kept_raw, kept), (doomed_raw, doomed)] {
            let handle = ResourceHandle::from_raw(raw).expect("resource carrier");
            let payload = host
                .borrow_resource_with_key::<LuaUserdataResource>(
                    handle,
                    &LuaUserdataResource::key(),
                )
                .expect("open lua.userdata resource");
            assert_eq!(
                payload.get().userdata(),
                expected,
                "the Core payload names that exact heap identity"
            );
        }
        (kept, doomed, kept_raw, doomed_raw)
    };

    let (before, before_meter, before_resources) = snapshot(&mut vm);
    assert_eq!(before.collections, 0);
    assert_eq!(before_meter.token_closes, 0);
    assert_eq!(before.live_nodes, 3, "one table plus two userdata");
    assert_eq!(
        before_resources, 3,
        "both typed userdata are open before the step"
    );

    vm.set_fuel(10_000);
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(
        vm.stack(),
        &[Value::Bool(true)],
        "one real dispatch completes one collection cycle"
    );

    let (after, after_meter, after_resources) = snapshot(&mut vm);
    assert_eq!(after.collections, before.collections + 1);
    assert_eq!(
        after_meter.token_closes,
        before_meter.token_closes + 1,
        "the unreachable userdata token is the single typed close"
    );
    assert_eq!(
        after_resources + 1,
        before_resources,
        "the doomed typed resource left the open count"
    );
    assert_eq!(
        after.live_nodes, 2,
        "the rooted table and the kept userdata"
    );
    assert!(
        saved_tail(&mut vm).is_none(),
        "the cycle finished with no parked Release tail"
    );

    let mut host = vm.host_context();
    assert_eq!(
        heap::pending_finalizer_count(&mut host).expect("finalizer queue"),
        0,
        "no pending finalizer record survives an ordinary typed close"
    );
    assert!(
        heap::typed_userdata_closed(&host, doomed_raw).unwrap(),
        "the doomed token is a real closed Core resource"
    );
    assert!(
        !heap::typed_userdata_closed(&host, kept_raw).unwrap(),
        "the kept token is still open"
    );
    let heap = host.scope_state::<LuaHeap>().expect("installed heap");
    assert!(heap.alive(table));
    assert!(heap.userdata_alive(kept) && !heap.userdata_alive(doomed));
    assert_eq!(
        heap.number_userdata(table, 1.0).unwrap(),
        Some(kept),
        "the kept edge still names the original identity"
    );
    let handle = ResourceHandle::from_raw(kept_raw).expect("kept carrier");
    let payload = host
        .borrow_resource_with_key::<LuaUserdataResource>(handle, &LuaUserdataResource::key())
        .expect("the kept resource stays open");
    assert_eq!(payload.get().userdata(), kept);
}

fn assert_wide_weak_step_parity(case: &str) {
    let normalize_frame = |frame: Option<heap::RootFrameId>| {
        frame.map(|id| {
            let (index, generation) = id.parts();
            heap::RootFrameId::from_parts(index, generation)
        })
    };
    let normalize = |obs: &WeakStepObservation| WeakStepObservation {
        before: StepSnapshot {
            frame: normalize_frame(obs.before.frame),
            ..obs.before
        },
        after: StepSnapshot {
            frame: normalize_frame(obs.after.frame),
            ..obs.after
        },
        ..*obs
    };
    let mut frozen_vmbc = None;
    let interpreter = run_selected_weak_step(
        WeakStepLane::InterpreterControl,
        &mut frozen_vmbc,
        Some(case),
    );
    assert_eq!(interpreter.len(), 8, "{case}: interpreter windows");
    let aot = run_selected_weak_step(WeakStepLane::Aot, &mut frozen_vmbc, Some(case));
    assert_eq!(aot.len(), 8, "{case}: AOT windows");
    for (interpreted, native) in interpreter.iter().zip(&aot) {
        // InterpreterControl and Aot run in separate LuaHeap instances, so
        // their RootFrameIds carry distinct per-heap isolation domains while
        // every logical (index, generation), HeapStats, SchedulerState,
        // ScanMeter, and tail/mark field must match identically.
        assert_ne!(
            interpreted.before.frame, native.before.frame,
            "{case}: independent lanes must carry distinct heap domains"
        );
        assert_eq!(
            normalize(interpreted),
            normalize(native),
            "{case}: {} call {}",
            interpreted.stage,
            interpreted.ordinal
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct WeakStepObservation {
    stage: &'static str,
    ordinal: usize,
    ip: usize,
    next: usize,
    done: bool,
    drained_before: bool,
    drained_after: bool,
    before: StepSnapshot,
    after: StepSnapshot,
}

fn run_weak_value_scan_meter(lane: WeakStepLane, frozen_vmbc: &mut Option<Vec<u8>>) {
    run_selected_weak_step(lane, frozen_vmbc, None);
}

fn run_selected_weak_step(
    lane: WeakStepLane,
    frozen_vmbc: &mut Option<Vec<u8>>,
    selected_case: Option<&str>,
) -> Vec<WeakStepObservation> {
    use std::collections::BTreeMap;
    use std::fmt::Write as _;

    const ROOT_WIDTH: u32 = 12;
    const ROOT_SLOT: u32 = 11;
    const MARK_STEPS: usize = 64;
    const TAIL_STEPS: usize = 3;
    const CALLS: usize = 1 + MARK_STEPS + 2 + TAIL_STEPS;

    fn observe(vm: &mut Vm, frame: heap::RootFrameId, w: TableRef) -> (StepSnapshot, bool) {
        let meter = heap::copy_scan_meter(&mut vm.host_context()).unwrap();
        let snapshot = step_snapshot(vm);
        let drained = scheduler_drained(vm);
        assert_eq!(snapshot.frame, Some(frame));
        assert_eq!(
            (snapshot.stats.root_slots, snapshot.stats.live_roots),
            (ROOT_WIDTH, 1)
        );
        let mut roots = [None; ROOT_WIDTH as usize];
        roots[ROOT_SLOT as usize] = Some(w);
        assert_eq!(
            heap::top_frame_tables(&mut vm.host_context())
                .unwrap()
                .as_slice(),
            &roots
        );
        assert_eq!(
            snapshot.meter, meter,
            "the snapshot must not change the meter"
        );
        assert_eq!(
            heap::copy_scan_meter(&mut vm.host_context()).unwrap(),
            meter,
            "the remaining observations must not change the meter"
        );
        (snapshot, drained)
    }

    fn check_staged(vm: &Vm, ip: usize) {
        assert_eq!(vm.ip(), ip);
        assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
        assert_eq!(vm.call_depth(), 0);
        let [Value::Float(data), Value::Array(packet)] = vm.stack() else {
            panic!(
                "step at {ip:#x} did not stage data and a packed root set: {:?}",
                vm.stack()
            );
        };
        assert_eq!(data.to_bits(), 0.0f64.to_bits());
        assert!(packet.is_empty());
    }

    fn step_to_adjacent(vm: &mut Vm, ip: usize, next: usize, before: &StepSnapshot) -> bool {
        // Core may stop again at the same IP while charging the call. Such
        // stops may not submit roots or do any collector work.
        for _ in 0..16 {
            vm.recharge_fuel(1).unwrap();
            assert_eq!(Collection::run_vm(vm, None).unwrap(), VmStatus::Yielded);
            assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
            assert_eq!(vm.call_depth(), 0);
            if vm.ip() == ip {
                check_staged(vm, ip);
                assert_eq!(&step_snapshot(vm), before, "work before the Call advanced");
                continue;
            }
            assert_eq!(
                vm.ip(),
                next,
                "step at {ip:#x} must stop before its adjacent instruction"
            );
            let [Value::Bool(done)] = vm.stack() else {
                panic!(
                    "step at {ip:#x} did not return one boolean: {:?}",
                    vm.stack()
                );
            };
            return *done;
        }
        panic!("step at {ip:#x} did not reach adjacent Fuel stop at {next:#x}");
    }

    fn call_hits(vm: &Vm) -> u64 {
        vm.jit_native_bridge_stats_snapshot()
            .into_iter()
            .find_map(|(name, count)| (name == "call").then_some(count))
            .unwrap_or(0)
    }

    fn require_aot_step_route(entries: u64, calls: u64) -> Result<(), (u64, u64)> {
        // The Call returns CONTINUE; the following Call re-enters AOT and
        // yields at its interrupt check, before entering the bridge itself.
        (entries == 2 && calls == 1)
            .then_some(())
            .ok_or((entries, calls))
    }

    fn sample_window(
        vm: &mut Vm,
        lane: WeakStepLane,
        ip: usize,
        next: usize,
        before: &StepSnapshot,
        location: &str,
    ) -> bool {
        if lane == WeakStepLane::Legacy {
            return step_to_adjacent(vm, ip, next, before);
        }
        assert!(!vm.has_aot_program());
        assert_eq!(vm.jit_native_exec_count(), 0);
        if lane == WeakStepLane::Aot {
            vm.compile_aot()
                .expect("compile step VMBC on the pinned Core");
            let info = vm.dump_aot_info();
            println!("weak_step_aot_dispatch ip={ip} next={next}{location}\n{info}");
            assert!(info.lines().any(|line| line.trim() == "lowering=ssa"));
            let checkpoints = vm.aot_resume_ips().expect("AOT resume checkpoints");
            assert!(checkpoints.contains(&ip) && checkpoints.contains(&next));
        }
        vm.clear_jit_native_bridge_stats();
        let (entries_before, calls_before) = (vm.aot_exec_count(), call_hits(vm));
        let done = if lane == WeakStepLane::Aot {
            // Exact two adjacent host Calls, no intervening bytecode. Pay just
            // the first call-boundary charge, leaving COUNT unexecuted.
            vm.set_fuel(1);
            assert_eq!(Collection::run_vm(vm, None).unwrap(), VmStatus::Yielded);
            assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
            assert_eq!(vm.get_fuel(), Some(0));
            assert_eq!(vm.ip(), next, "AOT must stop before the COUNT sentinel");
            assert_eq!(vm.call_depth(), 0);
            let [Value::Bool(done)] = vm.stack() else {
                panic!("expected only the step Bool, got {:?}", vm.stack());
            };
            *done
        } else {
            step_to_adjacent(vm, ip, next, before)
        };
        let entries = vm.aot_exec_count().checked_sub(entries_before).unwrap();
        let calls = call_hits(vm).checked_sub(calls_before).unwrap();
        let jit_execs = vm.jit_native_exec_count();
        assert_eq!(jit_execs, 0);
        let wide_details = if location.is_empty() {
            String::new()
        } else {
            let fuel = vm.get_fuel();
            assert_eq!(fuel, Some(0));
            format!("{location} fuel={fuel:?} jit_execs={jit_execs}")
        };
        println!(
            "weak_step_route lane={lane:?} ip={ip} next={next} done={done} aot_entries={entries} native_call_hits={calls}{wide_details}"
        );
        let route = require_aot_step_route(entries, calls);
        match lane {
            WeakStepLane::Aot => assert_eq!(route, Ok(()), "missing native step at {ip:#x}"),
            WeakStepLane::InterpreterControl => {
                assert_eq!(
                    route,
                    Err((0, 0)),
                    "interpreter must fail the native oracle"
                );
            }
            WeakStepLane::Legacy => unreachable!(),
        }
        // Advance through sentinel/argument preparation in the interpreter;
        // keep binding, Lua heap, collector cursor and execution on this VM.
        if lane == WeakStepLane::Aot {
            vm.clear_aot();
        }
        done
    }

    fn phase(s: &StepSnapshot) -> &str {
        match s.tail.map(|tail| tail.phase) {
            Some(SavedTailPhase::Release) => "release",
            Some(SavedTailPhase::Roots) => "roots",
            Some(SavedTailPhase::Done) => "done",
            None => s.mark.map_or("idle", |mark| mark.phase),
        }
    }

    fn cursor_fields(s: &StepSnapshot) -> (i64, i64, i64) {
        match (s.tail, s.mark) {
            (Some(tail), _) => (tail.cursor as i64, -1, -1),
            (None, Some(mark)) => (
                -1,
                mark.cursor_owner.map_or(-1, i64::from),
                mark.cursor_index.map_or(-1, i64::from),
            ),
            (None, None) => (-1, -1, -1),
        }
    }

    fn exact_live_tables(vm: &mut Vm, expected: &[TableRef]) {
        let actual = heap::live_tables(&vm.host_context());
        assert_eq!(actual.len(), expected.len());
        assert!(
            expected.iter().all(|table| actual.contains(table)),
            "live table identities: {actual:?}"
        );
        for &table in expected {
            assert_issued_table_token(vm, table);
        }
    }

    fn strong_graph(vm: &mut Vm, kept: &[TableRef]) {
        let (w, mt, t) = (kept[0], kept[1], kept[2]);
        heap::with_heap(&mut vm.host_context(), |heap| {
            assert_eq!(heap.metatable(w)?, Some(mt));
            assert_eq!(heap.named_value(mt, "__mode")?, Value::string("v"));
            assert_eq!(issued_table_at(heap, mt, "keep"), t);
            if let [_, _, _, first, second] = kept {
                assert_eq!(issued_table_at(heap, t, "first"), *first);
                assert_eq!(issued_table_at(heap, *first, "second"), *second);
            }
            Ok(())
        })
        .unwrap();
    }

    // Each row freezes independently derived admission and scan expectations.
    // Meter regressions here include clearing before admission, re-marking on
    // tail continuation, and counting weak publication as cycle completion.
    let mut observations = Vec::new();
    // `nodes` is the close window's real node-slot work: the bound-only
    // pending-close enumeration, the all-slot Select and Snapshot walks
    // (2*slots), and one Release. It is not an admission threshold; `bound`,
    // `low`, and `high` are unchanged. A tokenless capacity slot is not a
    // close candidate and is not visited by the enumeration.
    for (case, slots, live, edges, bound, low, high, roots_cursor, nodes, heads, sweep_edges) in [
        (
            "compact", 8u8, 4u32, 3u32, 127u64, 120u64, 130u64, 2usize, 21u64, 8u64, 3u64,
        ),
        ("sparse", 32, 4, 3, 463, 460, 470, 6, 69, 32, 3),
        ("more_live", 32, 6, 5, 465, 460, 470, 4, 71, 32, 5),
    ] {
        if lane != WeakStepLane::Legacy && case != selected_case.unwrap_or("compact") {
            continue;
        }
        let lane_label = if selected_case.is_some() {
            format!(" lane={lane:?}")
        } else {
            String::new()
        };
        if lane != WeakStepLane::Legacy {
            println!("weak_step_replay lane={lane:?} case={case}");
        }
        println!("weak_step_case case={case} close_bound_expected={bound}");
        assert!(low < bound && bound <= high && high == low + 10);
        let kept_len = (live - 1) as usize;
        let mut code = Code::default();
        for local in 0..slots {
            code.table(local);
        }
        code.edge(1, Value::string("__mode"), Value::string("v"));
        code.ignore();
        code.table_edge(1, Value::string("keep"), 2);
        code.load(0);
        code.load(1);
        code.host(METATABLE);
        code.ignore();
        if kept_len == 5 {
            code.table_edge(2, Value::string("first"), 3);
            code.table_edge(3, Value::string("second"), 4);
        }
        // Freeze the post-seed counts from the Legacy observations: each
        // graph also has one low and one high call. No spare native sites.
        let (mark_calls, tail_calls) = if case == "compact" { (2, 2) } else { (5, 1) };
        let call_count = if lane == WeakStepLane::Legacy {
            CALLS
        } else {
            1 + mark_calls + 2 + tail_calls
        };
        for ordinal in 0..call_count {
            code.step(Value::Float(0.0), &[]);
            if lane != WeakStepLane::Legacy && ordinal != 0 {
                code.host(COUNT);
                code.ignore(); // discard the sentinel's Float between samples
            }
            if lane == WeakStepLane::Legacy || ordinal + 1 != call_count {
                code.ignore(); // retain the final step Bool at Halt in the new lanes
            }
        }
        let program = code.program(true);
        let program = if lane == WeakStepLane::Legacy {
            program
        } else {
            let bytes = vm::vmbc::encode_program(&program).expect("encode exact fixture VMBC");
            if let Some(frozen) = frozen_vmbc.as_ref() {
                assert_eq!(
                    &bytes, frozen,
                    "native and interpreter must use identical VMBC"
                );
            } else {
                if selected_case.is_some() {
                    println!("weak_step_vmbc case={case}{lane_label} bytes={bytes:02x?}");
                } else {
                    println!("weak_step_vmbc bytes={bytes:02x?}");
                }
                *frozen_vmbc = Some(bytes.clone());
            }
            vm::vmbc::decode_program(&bytes).expect("decode the exact fixture to execute")
        };
        let mut vm = Vm::new_with_jit_config(
            program,
            vm::JitConfig {
                enabled: false,
                ..Default::default()
            },
        );
        registry().bind_vm_cached(&mut vm).unwrap();
        install(&mut vm, Collection::Enabled).unwrap();
        assert!(vm.host_context().scope_state::<LuaHeap>().is_some());
        vm.set_fuel_check_interval(1).unwrap();
        vm.set_fuel(1);

        let import = &vm.program().imports[usize::from(STEP_IMPORT)];
        assert_eq!(
            (import.name.as_str(), import.arity, import.return_type),
            (STEP_NAME, 2, ValueType::Bool)
        );
        let catalog = crate::host_owner::scheduler_step_catalog().unwrap();
        let schema =
            HostImportSchema::from_function(&catalog, catalog.function(STEP_NAME).unwrap());
        assert_eq!(schema.arity(), 2);
        assert_eq!(
            vm.program().host_import_schemas()[usize::from(STEP_IMPORT)].as_ref(),
            Some(&schema)
        );
        let ips = stage_one_call_ips(&vm, STEP_IMPORT, 2);
        assert_eq!(ips.len(), call_count);
        let sentinels = stage_one_call_ips(&vm, COUNT, 0);
        if lane != WeakStepLane::Legacy {
            let sentinel = &vm.program().imports[usize::from(COUNT)];
            assert_eq!(
                (sentinel.name.as_str(), sentinel.arity, sentinel.return_type),
                (NAMES[usize::from(COUNT)], 0, ValueType::Float)
            );
            assert_eq!(sentinels.len(), call_count - 1);
            vm.set_jit_native_bridge_stats_enabled(true);
        }
        let seed_ip = ips[0];
        let adjacent = |vm: &Vm, ip| {
            let next = ip + 1 + OpCode::Call.operand_len();
            if lane == WeakStepLane::Legacy || ip == seed_ip {
                assert_eq!(
                    OpCode::try_from(vm.program().code[next]).unwrap(),
                    OpCode::Pop
                );
            } else {
                assert!(
                    sentinels.contains(&next),
                    "step must immediately precede a COUNT Call"
                );
            }
            next
        };
        let seed_next = adjacent(&vm, seed_ip);
        run_to_fuel_ip(&mut vm, seed_ip);
        check_staged(&vm, seed_ip);
        let initial = step_snapshot(&mut vm);
        assert_eq!(
            (initial.stats.node_slots, initial.stats.live_nodes),
            (u32::from(slots), u32::from(slots))
        );
        assert_eq!(
            (initial.stats.edge_slots, initial.stats.live_edges),
            (edges - 1, edges - 1)
        );
        assert_eq!(
            (
                initial.stats.root_slots,
                initial.stats.live_roots,
                initial.stats.collections
            ),
            (0, 0, 0)
        );
        assert_eq!(initial.resources, usize::from(slots));
        assert!(initial.frame.is_none() && initial.mark.is_none() && initial.tail.is_none());
        assert_eq!(initial.meter.mark_passes, 0);

        let tables: Vec<_> = (0..usize::from(slots))
            .map(|local| table_local(&mut vm, local))
            .collect();
        let (kept, fillers) = tables.split_at(kept_len);
        let w = kept[0];
        let frame = heap::with_heap(&mut vm.host_context(), |heap| {
            let frame = heap.enter_roots(ROOT_WIDTH)?;
            heap.write_root(frame, ROOT_SLOT, w)?;
            Ok(frame)
        })
        .unwrap();
        gc_apply(&mut vm, "setstepmul", 0.0);
        let (seed, _) = observe(&mut vm, frame, w);
        assert_eq!(seed.record.lim(), heap::LJ_MAX_MEM);
        assert!(step_to_adjacent(&mut vm, seed_ip, seed_next, &seed));
        let (burned, _) = observe(&mut vm, frame, w);
        assert_eq!(burned.stats.collections, initial.stats.collections + 1);
        assert_eq!(burned.stats.node_slots, initial.stats.node_slots);
        assert_eq!(burned.stats.live_nodes, live - 1);
        assert_eq!(
            (burned.stats.live_edges, burned.stats.edge_slots),
            (edges - 1, edges - 1)
        );
        assert_eq!(burned.resources, kept_len);
        assert!(burned.mark.is_none() && burned.tail.is_none());
        exact_live_tables(&mut vm, kept);
        strong_graph(&mut vm, kept);
        assert_eq!(named_value(&mut vm, 0, "orphan"), Value::Null);

        let carrier = heap::publish_guest(&mut vm.host_context()).unwrap();
        let orphan = table_of_value(&mut vm, &carrier);
        let old = fillers
            .iter()
            .find(|table| table.slot() == orphan.slot())
            .expect("reuse a filler slot");
        assert_eq!(orphan.generation(), old.generation() + 1);
        assert!(!table_alive(&mut vm, *old));
        let orphan_token = heap::with_heap(&mut vm.host_context(), |heap| {
            heap.set_named_edge(w, "orphan", orphan)?;
            heap.published_token(orphan)
        })
        .unwrap();
        let orphan_token = ResourceHandle::from_raw(orphan_token).unwrap();
        let edge =
            heap::utf8_edge_watch(&vm.host_context(), w, "orphan").expect("the live weak edge");
        assert_eq!(edge.value_slot, Some(orphan.slot()));
        let before_value = |vm: &mut Vm| {
            // These graph reads are outside any sample window.
            let meter = heap::copy_scan_meter(&mut vm.host_context()).unwrap();
            let seen = named_value(vm, 0, "orphan");
            let (Value::Array(stored), Value::Array(issued)) = (&seen, &carrier) else {
                panic!("{case}: orphan value must still be the issued carrier: {seen:?}");
            };
            assert!(Arc::ptr_eq(stored, issued));
            assert_eq!(table_of_value(vm, &seen), orphan);
            assert_issued_table_token(vm, orphan);
            assert_eq!(
                heap::copy_scan_meter(&mut vm.host_context()).unwrap(),
                meter
            );
        };
        before_value(&mut vm);
        let (ready, _) = observe(&mut vm, frame, w);
        assert_eq!(
            (ready.stats.node_slots, ready.stats.live_nodes),
            (u32::from(slots), live)
        );
        assert_eq!(
            (ready.stats.edge_slots, ready.stats.live_edges),
            (edges, edges)
        );
        assert_eq!(ready.stats.collections, burned.stats.collections);
        assert_eq!(ready.resources, kept_len + 1);
        assert!(ready.mark.is_none() && ready.tail.is_none());
        println!(
            "weak_step_fixture case={case} old_slot={} old_generation={} orphan_slot={} orphan_generation={}",
            old.slot(),
            old.generation(),
            orphan.slot(),
            orphan.generation()
        );

        let mut sites = ips.into_iter().enumerate().skip(1);
        let mut groups = BTreeMap::<&str, (usize, usize)>::new();
        let mut totals = BTreeMap::<(&str, &str), (u64, u64)>::new();
        let mut sample = |vm: &mut Vm, stage: &'static str, limit: u64| {
            let (ordinal, ip) = sites.next().expect("enough step sites for the bounded run");
            let next = adjacent(vm, ip);
            advance_to_fuel_ip(vm, ip);
            check_staged(vm, ip);
            if scheduler_record(vm).lim() != limit {
                assert_eq!(limit % 10, 0);
                gc_apply(vm, "setstepmul", u32::try_from(limit / 10).unwrap().into());
            }
            let (before, was_drained) = observe(vm, frame, w);
            assert_eq!(before.record.lim(), limit);
            // Print the exact entry before dispatch so a failed window has a locator.
            println!(
                "weak_step_entry case={case}{lane_label} stage={stage} call={ordinal} ip={ip} next={next} budget={limit}"
            );
            let location = if selected_case.is_some() {
                format!(" case={case} stage={stage} call={ordinal}")
            } else {
                String::new()
            };
            let done = sample_window(vm, lane, ip, next, &before, &location);
            let (after, drained) = observe(vm, frame, w);
            let after_ip = vm.ip();
            println!(
                "weak_step_raw case={case}{lane_label} stage={stage} call={ordinal} before={before:?} after={after:?}"
            );
            let done_count = groups.entry(stage).or_default();
            done_count.0 += 1;
            done_count.1 += usize::from(done);
            let mut deltas = String::new();
            macro_rules! field_deltas {
                ($($field:ident),+ $(,)?) => {
                    $({
                        let name = stringify!($field);
                        let delta = after.meter.$field.checked_sub(before.meter.$field).expect(name);
                        let (max, total) = totals.entry((stage, name)).or_default();
                        *max = (*max).max(delta);
                        *total += delta;
                        write!(deltas, " {name}={delta}").unwrap();
                    })+
                };
            }
            field_deltas!(
                mark_passes,
                node_slot_visits,
                root_slot_visits,
                owner_head_checks,
                outgoing_edge_checks,
                outgoing_gap_checks,
                sweep_edge_checks,
                metatable_edge_checks,
                weak_mode_slot_checks,
                weak_mode_edge_checks,
                weak_mode_lookups,
                weak_mode_bytes,
                weak_values_cleared,
                token_slot_checks,
                token_closes,
                ordinary_root_submissions,
                ordinary_root_discoveries
            );
            let state = |s: &StepSnapshot| {
                let (tail_cursor, mark_owner, mark_cursor) = cursor_fields(s);
                let stats = s.stats;
                format!(
                    "{},{tail_cursor},{mark_owner},{mark_cursor},{},{},{},{},{},{},{},{}",
                    phase(s),
                    stats.collections,
                    s.resources,
                    stats.live_nodes,
                    stats.node_slots,
                    stats.live_edges,
                    stats.edge_slots,
                    stats.live_roots,
                    stats.root_slots
                )
            };
            println!(
                "weak_step_sample case={case}{lane_label} stage={stage} call={ordinal} before_ip={ip} after_ip={after_ip} budget={limit} done={done} before_drained={was_drained} after_drained={drained} before={} after={}{deltas}",
                state(&before),
                state(&after)
            );
            if selected_case.is_some() {
                observations.push(WeakStepObservation {
                    stage,
                    ordinal,
                    ip,
                    next: after_ip,
                    done,
                    drained_before: was_drained,
                    drained_after: drained,
                    before,
                    after,
                });
            }
            (done, before, after, drained)
        };

        let mut quiescent = false;
        for _ in 0..MARK_STEPS {
            let (done, before, after, drained) = sample(&mut vm, "mark", 20);
            assert!(
                !done && after.tail.is_none() && after.mark.is_some(),
                "{case}: mark only"
            );
            assert_eq!(after.stats, ready.stats);
            assert_eq!(after.resources, ready.resources);
            assert_eq!(after.meter.token_closes, before.meter.token_closes);
            assert_eq!(
                after.meter.weak_values_cleared,
                before.meter.weak_values_cleared
            );
            assert_eq!(after.meter.mark_passes, ready.meter.mark_passes + 1);
            before_value(&mut vm);
            if drained {
                quiescent = true;
                break;
            }
        }
        assert!(
            quiescent,
            "{case}: mark not quiescent within {MARK_STEPS} steps"
        );
        assert!(!heap::table_marked(&vm.host_context(), orphan));

        let (done, before, after, drained) = sample(&mut vm, "low", low);
        assert!(!done && drained && after.mark.is_some() && after.tail.is_none());
        assert_eq!(
            after,
            StepSnapshot {
                meter: ScanMeter {
                    ordinary_root_submissions: before.meter.ordinary_root_submissions + 1,
                    ..before.meter
                },
                ..before
            },
            "{case}: rejected close only submits the exact empty packet"
        );
        before_value(&mut vm);

        let (done, before, published, drained) = sample(&mut vm, "high", high);
        assert!(
            !done && !drained && published.mark.is_none(),
            "{case}: publication precedes completion"
        );
        assert_eq!(
            published.tail,
            Some(SavedTailState {
                phase: SavedTailPhase::Roots,
                cursor: roots_cursor,
                live_roots: 0,
                dead_len: 1,
            })
        );
        assert_eq!(
            published.stats,
            HeapStats {
                live_nodes: live - 1,
                live_edges: edges - 1,
                ..before.stats
            }
        );
        assert_eq!(published.resources + 1, before.resources);
        let (a, b) = (published.meter, before.meter);
        assert_eq!(
            (
                a.node_slot_visits - b.node_slot_visits,
                a.owner_head_checks - b.owner_head_checks,
                a.sweep_edge_checks - b.sweep_edge_checks,
                a.root_slot_visits - b.root_slot_visits
            ),
            (nodes, heads, sweep_edges, roots_cursor as u64),
            "{case}: raw high sample"
        );
        assert_eq!(
            (
                a.weak_values_cleared - b.weak_values_cleared,
                a.token_closes - b.token_closes,
                a.ordinary_root_submissions - b.ordinary_root_submissions
            ),
            (1, 1, 1)
        );
        assert_eq!(a.mark_passes, b.mark_passes);
        assert_eq!(named_value(&mut vm, 0, "orphan"), Value::Null);
        let gap =
            heap::utf8_edge_watch(&vm.host_context(), w, "orphan").expect("the retained weak gap");
        assert_eq!((gap.index, gap.value_slot), (edge.index, None));
        assert!(!table_alive(&mut vm, orphan));
        heap::with_heap(&mut vm.host_context(), |heap| {
            assert!(!heap.slot_is_live(orphan.slot()));
            assert_eq!(
                heap.slot_generation(orphan.slot()),
                Some(orphan.generation() + 1)
            );
            Ok(())
        })
        .unwrap();
        assert!(
            vm.host_context()
                .borrow_resource_with_key::<LuaTableResource>(
                    orphan_token,
                    &LuaTableResource::key()
                )
                .is_err()
        );
        exact_live_tables(&mut vm, kept);
        strong_graph(&mut vm, kept);

        let expected_roots = [ROOT_WIDTH as usize - roots_cursor, 0];
        let mut completed = false;
        for tail_index in 0..TAIL_STEPS {
            let (done, before, after, drained) = sample(&mut vm, "tail", 10);
            let roots = *expected_roots
                .get(tail_index)
                .expect("extra tail step before completion");
            let node = u64::from(tail_index == 0);
            assert!(!drained && after.mark.is_none());
            assert_eq!(
                after.meter,
                ScanMeter {
                    root_slot_visits: before.meter.root_slot_visits + roots as u64,
                    node_slot_visits: before.meter.node_slot_visits + node,
                    ..before.meter
                },
                "{case}: tail only visits remaining root slots"
            );
            assert_eq!(after.resources, published.resources);
            let finishes = case != "compact" || tail_index == 1;
            assert_eq!(done, finishes);
            assert_eq!(
                after.stats,
                if done {
                    HeapStats {
                        collections: published.stats.collections + 1,
                        last_marked: live - 1,
                        ..published.stats
                    }
                } else {
                    published.stats
                }
            );
            if done {
                assert!(after.tail.is_none());
                completed = true;
                break;
            }
            assert_eq!(
                after.tail,
                Some(SavedTailState {
                    phase: SavedTailPhase::Roots,
                    cursor: ROOT_WIDTH as usize,
                    live_roots: 1,
                    dead_len: 1,
                })
            );
        }
        assert!(
            completed,
            "{case}: no completed cycle within {TAIL_STEPS} tail steps"
        );
        assert_eq!(groups["low"], (1, 0));
        assert_eq!(groups["high"], (1, 0));
        assert_eq!(groups.values().map(|(_, done)| done).sum::<usize>(), 1);
        if lane != WeakStepLane::Legacy {
            assert_eq!(groups["mark"], (mark_calls, 0));
            assert_eq!(groups["tail"], (tail_calls, 1));
            assert!(sites.next().is_none());
            let completed = step_snapshot(&mut vm);
            vm.clear_fuel();
            assert_eq!(Collection::run_vm(&mut vm, None).unwrap(), VmStatus::Halted);
            assert_eq!(vm.stack(), &[Value::Bool(true)]);
            assert_eq!(step_snapshot(&mut vm), completed);
        }
        for ((stage, field), (max, total)) in totals {
            println!(
                "weak_step_summary case={case}{lane_label} stage={stage} calls={} field={field} max={max} total={total}",
                groups[stage].0
            );
        }
    }
    observations
}

fn finalizer_bracket_open(vm: &mut Vm) -> bool {
    heap::with_heap(&mut vm.host_context(), |heap| {
        Ok(heap.scheduler_finalizer_open())
    })
    .unwrap()
}

#[test]
fn scheduler_finalizer_bracket_saves_and_restores_the_threshold() {
    let (mut vm, outer, helper_depth) = finalizer_at_child(false);
    assert_eq!(
        scheduler_record(&mut vm).threshold,
        heap::LJ_MAX_MEM,
        "child entry threshold"
    );
    gc_apply(&mut vm, "restart", 0.0);
    let restarted = scheduler_record(&mut vm);
    assert_eq!(restarted.threshold, restarted.logical_total);
    assert_ne!(restarted.threshold, heap::LJ_MAX_MEM);
    assert!(finalizer_bracket_open(&mut vm));
    assert!(
        heap::with_heap(&mut vm.host_context(), |heap| {
            Ok(heap.scheduler_at_or_over_threshold() && !heap.scheduler_due())
        })
        .unwrap(),
        "restart is visible but does not authorize a pulse inside the bracket"
    );
    let duplicate =
        crate::host_owner::enter_finalizer_callback(&mut vm.host_context()).unwrap_err();
    assert!(
        duplicate.to_string().contains("already open"),
        "{duplicate:?}"
    );
    assert_eq!(scheduler_record(&mut vm), restarted);
    let before = step_snapshot(&mut vm);
    assert_eq!(gc_apply(&mut vm, "step", 1.0), Value::Bool(false));
    assert_eq!(
        step_snapshot(&mut vm),
        before,
        "step must leave the callback idle"
    );
    let (complete, after_complete) = finalizer_done_ips(vm.program());
    run_to_any_ip(&mut vm, &[complete], 8_192);
    assert_eq!(vm.call_depth(), helper_depth);
    assert!(finalizer_bracket_open(&mut vm));
    let before = step_snapshot(&mut vm);
    let (before_packs, before_completions, before_envs) =
        super::host_owner::call_runtime::transport_ledger_counts(&mut vm);
    assert!(
        super::host_owner::call_runtime::finalizer_error_records(&mut vm).is_empty(),
        "callback error is only recorded when lua_call::finalizer_done consumes completion"
    );
    assert!(before.mark.is_none() && before.tail.is_none());
    assert_eq!(gc_apply(&mut vm, "step", 1.0), Value::Bool(false));
    assert_eq!(
        step_snapshot(&mut vm),
        before,
        "child Ret must not admit step"
    );
    run_to_any_ip(&mut vm, &[after_complete], 16);
    assert_eq!(vm.call_depth(), helper_depth);
    assert_eq!(vm.stack().last(), Some(&Value::Null));
    assert!(!finalizer_bracket_open(&mut vm));
    assert_eq!(
        super::host_owner::call_runtime::transport_ledger_counts(&mut vm),
        (before_packs - 1, before_completions - 1, before_envs),
        "finalizer_done retires the callback's pack and lua.completion transports"
    );
    let recorded_errors = super::host_owner::call_runtime::finalizer_error_records(&mut vm);
    assert_eq!(recorded_errors.len(), 1);
    assert!(
        matches!(
            recorded_errors[0].payload,
            super::host_owner::value_carrier::Payload::Bytes(ref bytes) if bytes == &[0, 255]
        ),
        "unexpected finalizer error payload: {:?}",
        recorded_errors[0]
    );
    let after = step_snapshot(&mut vm);
    // `lua_call::finalizer_done` restores only the outer threshold on SchedulerState,
    // consumes the callback's `CompletionCarrier` and `PackCarrier` (-2 resources),
    // and releases the pack's userdata hold (-1 live/slot edge). All other fields
    // (debt, estimate, logical_total, pause, stepmul, frame, accounting, meter,
    // mark, tail, and remaining HeapStats) must match `before` verbatim.
    let mut expected_after = before;
    expected_after.record.threshold = outer.threshold;
    expected_after.stats.live_edges -= 1;
    expected_after.stats.edge_slots -= 1;
    expected_after.resources -= 2;
    assert_eq!(
        after, expected_after,
        "completion only restores the outer threshold and retires callback transports"
    );
    vm.recharge_fuel(4_096).unwrap();
    assert_eq!(Collection::run_vm(&mut vm, None).unwrap(), VmStatus::Halted);
    let halted = step_snapshot(&mut vm);
    assert!(!finalizer_bracket_open(&mut vm));
    // Halting the chunk runs `call_runtime::close_open`, retiring remaining non-root
    // packs/completions/envs and their lease edges while leaving the full
    // SchedulerState, frame, accounting, meter, mark, tail, and node/root/collection
    // stats unchanged.
    let mut expected_halted = after;
    expected_halted.stats.live_edges = halted.stats.live_edges;
    expected_halted.stats.edge_slots = halted.stats.edge_slots;
    expected_halted.resources = halted.resources;
    assert_eq!(
        halted, expected_halted,
        "chunk halt preserves full scheduler state, frame, accounting, and scan meter"
    );
    assert!(halted.stats.live_edges < after.stats.live_edges);
    assert_eq!(halted.stats.edge_slots, halted.stats.live_edges);
    assert!(halted.resources < after.resources);
    assert_eq!(
        super::host_owner::call_runtime::transport_ledger_counts(&mut vm),
        (0, 1, 0),
        "halted chunk keeps only its root lua.completion transport"
    );
    assert_eq!(vm.stack().len(), 1);
    assert!(Collection::product_values(&mut vm).unwrap().is_empty());
}

#[test]
fn scheduler_finalizer_bracket_restores_on_a_faulting_callback() {
    for recorded in [false, true] {
        let (mut vm, outer, _helper_depth) = finalizer_at_child(true);
        let at_child = step_snapshot(&mut vm);
        assert_eq!(
            at_child.record.threshold,
            heap::LJ_MAX_MEM,
            "faulting child entry threshold"
        );
        assert_eq!(
            heap::pending_finalizer_count(&mut vm.host_context()).unwrap(),
            0,
            "dispatched finalizer ticket is already committed at child entry"
        );
        let (child_packs, child_completions, child_envs) =
            super::host_owner::call_runtime::transport_ledger_counts(&mut vm);
        assert!(
            child_packs > 0 && child_completions > 0 && child_envs > 0,
            "active finalizer transports must be open before the callback faults"
        );
        assert!(
            super::host_owner::call_runtime::finalizer_error_records(&mut vm).is_empty(),
            "no finalizer error recorded before callback executes"
        );
        vm.recharge_fuel(256).unwrap();
        assert!(finalizer_bracket_open(&mut vm));
        let mut debugger = vm::Debugger::with_recording(vm.program().clone());
        let fault = Collection::run_vm(&mut vm, recorded.then_some(&mut debugger)).unwrap_err();
        assert!(matches!(fault, VmError::StackUnderflow), "{fault:?}");
        let after_fault = step_snapshot(&mut vm);
        assert_eq!(after_fault.record, outer);
        assert!(!finalizer_bracket_open(&mut vm));
        // Fault unwinding in `Collection::run_vm` restores the full outer SchedulerState,
        // closes owned carriers (`release_frame` -> frame = None, live_roots/root_slots = 0),
        // and closes all open transports (`close_open`), while leaving mark, tail,
        // accounting, scan meter, and node/collection stats untouched.
        let mut expected_fault = at_child;
        expected_fault.record = outer;
        expected_fault.frame = None;
        expected_fault.stats.live_roots = 0;
        expected_fault.stats.root_slots = 0;
        expected_fault.stats.live_edges = after_fault.stats.live_edges;
        expected_fault.stats.edge_slots = after_fault.stats.edge_slots;
        expected_fault.resources = after_fault.resources;
        assert_eq!(
            after_fault, expected_fault,
            "fault unwinding restores outer scheduler state and retires only root/transport leases"
        );
        assert!(after_fault.stats.live_edges < at_child.stats.live_edges);
        assert_eq!(after_fault.stats.edge_slots, after_fault.stats.live_edges);
        assert!(after_fault.resources < at_child.resources);
        assert_eq!(
            super::host_owner::call_runtime::transport_ledger_counts(&mut vm),
            (0, 0, 0),
            "fault unwinding retires all open finalizer transports without completing the callback"
        );
        assert!(
            super::host_owner::call_runtime::finalizer_error_records(&mut vm).is_empty(),
            "faulting callback must not reach lua_call::finalizer_done"
        );
        assert_eq!(
            heap::pending_finalizer_count(&mut vm.host_context()).unwrap(),
            0
        );
        assert!(vm.stack().is_empty());
    }
}

#[test]
fn scheduler_finalizer_pause_and_stepmul_persist() {
    let (mut vm, outer, _helper_depth) = finalizer_at_child(false);
    assert_eq!(
        scheduler_record(&mut vm).threshold,
        heap::LJ_MAX_MEM,
        "child entry threshold"
    );
    assert_eq!(
        gc_apply(&mut vm, "setpause", 150.0),
        Value::Float(outer.pause.into())
    );
    assert_eq!(
        gc_apply(&mut vm, "setstepmul", 75.0),
        Value::Float(outer.stepmul.into())
    );
    vm.recharge_fuel(8_192).unwrap();
    assert_eq!(Collection::run_vm(&mut vm, None).unwrap(), VmStatus::Halted);
    let after = scheduler_record(&mut vm);
    assert!(!finalizer_bracket_open(&mut vm));
    assert_eq!(
        (after.threshold, after.pause, after.stepmul),
        (outer.threshold, 150, 75)
    );
    assert_eq!((after.debt, after.estimate), (outer.debt, outer.estimate));
    assert!(after.logical_total >= outer.logical_total);
}

#[test]
fn scheduler_step_validates_the_bound_packet_before_data_or_admission() {
    let mut other_scope = Code::default();
    other_scope.host(NEW_TABLE);
    let foreign = run(other_scope).stack()[0].clone();
    for collection in [Collection::Enabled, Collection::Disabled] {
        for explicit_data in [true, false] {
            for packet in 0..=8 {
                let mut code = Code::default();
                code.table(0);
                if explicit_data {
                    code.constant(if packet == 6 {
                        Value::Float(1.0)
                    } else {
                        Value::Bool(true)
                    });
                }
                let error = match packet {
                    0 => {
                        code.constant(Value::Null);
                        Some("collection requires a packed root set")
                    }
                    1 => {
                        code.constant(Value::Bool(false));
                        Some("collection requires a packed root set")
                    }
                    2 => {
                        code.roots(&[0; 17]);
                        Some("collection root limit exceeded")
                    }
                    3 => {
                        code.call(BuiltinFunction::ArrayNew.call_index(), 0);
                        code.constant(Value::Float(3.0));
                        code.call(BuiltinFunction::ArrayPush.call_index(), 2);
                        Some("collection requires a live table root")
                    }
                    4 => {
                        code.roots(&[0, 0]);
                        Some("duplicate root in collection")
                    }
                    7 => {
                        code.roots(&[0]);
                        code.constant(foreign.clone());
                        code.call(BuiltinFunction::ArrayPush.call_index(), 2);
                        Some("collection requires a live table root")
                    }
                    8 => {
                        code.roots(&[0]);
                        Some("collection requires a live table root")
                    }
                    _ => {
                        code.roots(&[]);
                        (packet == 5 && explicit_data).then_some("bad argument #2")
                    }
                };
                code.step_call(explicit_data);
                let (fuel, ip) = final_call_pause(&code);
                let mut vm = pause_before_call(code.program(true), fuel, ip, collection);
                if packet == 8 {
                    // Collect the staged table without admitting the VM packet;
                    // its carrier still exists but its original slot is stale.
                    let stale = table_local(&mut vm, 0);
                    heap::scheduler_collect(&mut vm.host_context()).unwrap();
                    assert!(!table_alive(&mut vm, stale));
                }
                // Enabled would return false here on a valid packet. Neither
                // this gate nor Disabled may conceal a malformed input.
                crate::host_owner::enter_finalizer_callback(&mut vm.host_context()).unwrap();
                gc_apply(&mut vm, "restart", 0.0);
                let before = step_snapshot(&mut vm);
                vm.set_fuel(1_000);
                match error {
                    Some(error) => assert_host_error(&mut vm, error),
                    None => {
                        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
                        assert_eq!(vm.stack(), &[Value::Bool(false)]);
                    }
                }
                assert_eq!(
                    step_snapshot(&mut vm),
                    before,
                    "explicit data: {explicit_data}, packet: {packet}"
                );
            }
        }
    }
}

#[test]
fn scheduler_step_checks_the_bracket_before_ordinary_admission() {
    for state in ["saved mark", "ordinary tail", "no tail"] {
        let mut code = if state == "ordinary tail" {
            strong_and_weak_graph()
        } else {
            let mut code = Code::default();
            for local in 0..16 {
                code.table(local);
            }
            for local in 0..15 {
                code.table_edge(local, Value::string("next"), local + 1);
            }
            code
        };
        let local = if state == "ordinary tail" { 3 } else { 0 };
        let init = if state == "saved mark" {
            let init = code.step(Value::Float(0.0), &[local]);
            code.ignore();
            Some(init)
        } else {
            None
        };
        let first = code.step(Value::Float(1.0), &[local]);
        code.ignore();
        let second = code.step(Value::Float(1.0), &[local]);
        let (fuel, ip) = (code.call_instructions[first], code.call_ips[first]);
        let second_ip = code.call_ips[second];
        let (start_fuel, start_ip) = init.map_or((fuel, ip), |i| {
            (code.call_instructions[i], code.call_ips[i])
        });
        let mut vm = pause_before_final_call(code.program(true), start_fuel, start_ip);
        let root = table_local(&mut vm, usize::from(local));
        if state == "saved mark" {
            gc_apply(&mut vm, "setstepmul", 2.0);
            advance_to_fuel_ip(&mut vm, ip);
            assert_eq!(step_snapshot(&mut vm).meter.ordinary_root_submissions, 1);
            assert_eq!(
                heap::saved_mark_query(&vm.host_context()),
                Some(("gray", true))
            );
        }
        // Growing the frame would cancel the committed mark. Qualify that
        // refusal with its original frame layout, and charge full occupancy
        // separately for the ordinary-tail and no-tail controls.
        if state != "saved mark" {
            root_graph(&mut vm, &[root], 16);
        }
        if state == "ordinary tail" {
            publish_release_tail(&mut vm);
            assert_eq!(saved_tail(&mut vm).unwrap().phase, SavedTailPhase::Release);
            assert!(!saved_tail_releases(&mut vm, root));
        }

        crate::host_owner::enter_finalizer_callback(&mut vm.host_context()).unwrap();
        gc_apply(&mut vm, "restart", 0.0);
        let before = step_snapshot(&mut vm);
        advance_to_fuel_ip(&mut vm, ip + 1 + OpCode::Call.operand_len());
        assert_eq!(vm.stack(), &[Value::Bool(false)], "{state}");
        assert_eq!(step_snapshot(&mut vm), before, "{state}");

        advance_to_fuel_ip(&mut vm, second_ip);
        crate::host_owner::leave_finalizer_callback(&mut vm.host_context()).unwrap();
        let before = step_snapshot(&mut vm);
        vm.set_fuel(1_000);
        match state {
            "saved mark" => {
                gc_apply(&mut vm, "setstepmul", 200.0);
                assert_eq!(vm.run().unwrap(), VmStatus::Halted);
                assert_eq!(vm.stack(), &[Value::Bool(true)]);
                let after = step_snapshot(&mut vm);
                assert_eq!(after.meter.mark_passes, before.meter.mark_passes);
                assert_eq!(
                    after.meter.ordinary_root_submissions,
                    before.meter.ordinary_root_submissions + 1
                );
                assert_eq!(after.stats.collections, before.stats.collections + 1);
                continue;
            }
            "no tail" => assert_host_error(&mut vm, "root capacity"),
            _ => {
                assert_eq!(vm.run().unwrap(), VmStatus::Halted);
                assert_eq!(vm.stack(), &[Value::Bool(true)]);
                let after = step_snapshot(&mut vm);
                assert!(after.tail.is_none() && after.mark.is_none());
                assert_eq!(after.stats.collections, before.stats.collections + 1);
                assert_eq!(after.frame, before.frame);
                assert_eq!(after.stats.live_roots, before.stats.live_roots);
                continue;
            }
        }
        assert_eq!(step_snapshot(&mut vm), before, "{state}");
    }
}

#[test]
fn scheduler_step_exact_empty_packet_submits_once() {
    for explicit in [false, true] {
        let (mut vm, _) = stage_one_graph_bound(16, 1.0, 0, explicit, |code| {
            if explicit {
                code.step(Value::Float(0.0), &[]);
            } else {
                code.roots(&[]);
                code.step_call(false);
            }
        });
        let before = step_snapshot(&mut vm);
        assert_eq!(before.meter.ordinary_root_submissions, 0);
        assert_eq!(
            stage_one_budget(&mut vm, 0),
            heap::SchedulerPulse::Paused {
                progressed: false,
                remaining: 0
            }
        );
        assert_eq!(step_snapshot(&mut vm), before);
        gc_apply(&mut vm, "setstepmul", 20.0);
        stage_one_run(&mut vm);
        assert_eq!(vm.stack(), &[Value::Bool(false)]);
        let after = step_snapshot(&mut vm);
        assert_eq!(after.meter.ordinary_root_submissions, 1);
        assert_eq!(after.meter.parked_root_batch_accepts, 0);
        assert_eq!(after.meter.ordinary_root_discoveries, 0);
        assert_eq!(after.meter.mark_passes, before.meter.mark_passes);
        assert!(scheduler_drained(&mut vm));
        assert!(after.tail.is_none());
    }
}

#[test]
fn scheduler_close_admission_recomputes_the_bound_after_the_packet() {
    let (mut vm, _) = stage_one_graph(1, 2.0, 0, |_| {});
    let _ = stage_one_budget(&mut vm, 128);
    assert!(scheduler_drained(&mut vm));
    // 16 slots + 11 occupied edges + 1 physical root. One additional
    // physical slot raises the bound by 14; one additional edge raises it by 1.
    assert_eq!(close_bound(&mut vm), 236);
    let root = heap::publish_guest(&mut vm.host_context()).unwrap();
    let root_ref = table_of_value(&mut vm, &root);
    let child = table_local(&mut vm, 13);
    let before = step_snapshot(&mut vm);
    assert_eq!(close_bound(&mut vm), 250);
    assert_eq!(
        stage_one_budget(&mut vm, 236),
        heap::SchedulerPulse::Paused {
            progressed: false,
            remaining: 236
        }
    );
    heap::with_heap(&mut vm.host_context(), |heap| {
        heap.set_named_edge(root_ref, "child", child)
    })
    .unwrap();
    assert_eq!(close_bound(&mut vm), 251);
    assert_eq!(
        stage_one_budget(&mut vm, 250),
        heap::SchedulerPulse::Paused {
            progressed: false,
            remaining: 250
        }
    );
    assert_eq!(
        step_snapshot(&mut vm).meter.token_slot_checks,
        before.meter.token_slot_checks
    );
    let pulse = scheduler_budget_packet(&mut vm, 251, vec![root]);
    assert_eq!(
        pulse,
        heap::SchedulerPulse::Paused {
            progressed: true,
            remaining: 248
        }
    );
    let after = step_snapshot(&mut vm);
    assert_eq!(
        after.meter.ordinary_root_discoveries,
        before.meter.ordinary_root_discoveries + 1
    );
    assert_eq!(
        after.meter.parked_root_batch_accepts,
        before.meter.parked_root_batch_accepts + 1
    );
    assert_eq!(
        after.meter.token_slot_checks,
        before.meter.token_slot_checks
    );
    assert!(scheduler_drained(&mut vm));
    assert_eq!(
        stage_one_budget(&mut vm, 251),
        heap::SchedulerPulse::Paused {
            progressed: true,
            remaining: 0
        }
    );
    heap::finish_parked_tail(&mut vm.host_context()).unwrap();
    assert!(table_alive(&mut vm, root_ref));
    assert!(table_alive(&mut vm, child));
}

fn close_bound(vm: &mut Vm) -> u64 {
    heap::with_heap(&mut vm.host_context(), |heap| {
        Ok(heap.scheduler_close_bound())
    })
    .unwrap()
}

#[test]
fn scheduler_close_rejects_b_minus_one_and_exhausted_allowance() {
    let (mut vm, _) = stage_one_graph(1, 2.0, 0, |_| {});
    // Use a real quiescent marker, then feed one new leaf. Opening its empty
    // owner consumes exactly one marking unit and leaves no close allowance.
    let _ = stage_one_budget(&mut vm, 128);
    assert!(scheduler_drained(&mut vm));
    let new = vm.locals()[15].clone();
    let before = step_snapshot(&mut vm);
    assert_eq!(
        scheduler_budget_packet(&mut vm, 1, vec![new]),
        heap::SchedulerPulse::Paused {
            progressed: true,
            remaining: 0
        }
    );
    let exhausted = step_snapshot(&mut vm);
    assert!(exhausted.mark.is_some() && exhausted.tail.is_none());
    assert_eq!(exhausted.accounting, before.accounting);
    assert_eq!(exhausted.record.estimate, before.record.estimate);
    assert_eq!(
        exhausted.meter.token_slot_checks,
        before.meter.token_slot_checks
    );
    assert_eq!(
        exhausted.meter.ordinary_root_submissions,
        before.meter.ordinary_root_submissions + 1
    );
    let bound = close_bound(&mut vm);
    assert_eq!(
        stage_one_budget(&mut vm, bound - 1),
        heap::SchedulerPulse::Paused {
            progressed: false,
            remaining: bound - 1
        }
    );
    assert!(scheduler_drained(&mut vm));
    let short = step_snapshot(&mut vm);
    assert_eq!(short.record, exhausted.record);
    assert_eq!(short.accounting, before.accounting);
    assert_eq!(short.stats.collections, before.stats.collections);
    assert_eq!(
        short.meter.token_slot_checks,
        before.meter.token_slot_checks
    );
    assert_eq!(
        short.meter.weak_values_cleared,
        before.meter.weak_values_cleared
    );
    assert!(short.tail.is_none());
}

#[test]
fn scheduler_step_close_failure_keeps_the_closed_prefix() {
    let (mut vm, _) = stage_one_graph(1, 2.0, 0, |code| {
        code.step(Value::Float(400.0), &[]);
    });
    let [owner, meta, prefix, failing, suffix] =
        [0, 12, 13, 14, 15].map(|local| table_local(&mut vm, local));
    let (prefix_token, foreign, suffix_token) = {
        let mut host = vm.host_context();
        let foreign = host.push_resource(QuotaFill).unwrap().handle();
        heap::with_heap(&mut host, |heap| {
            heap.set_metatable(owner, Some(meta))?;
            heap.set_mode_scalar(meta, Value::string("v"))?;
            heap.set_number_edge(owner, 1.0, prefix)?;
            heap.unbind_token(failing)?;
            heap.bind_token(failing, foreign.raw())?;
            Ok((
                heap.published_token(prefix)?,
                foreign,
                heap.published_token(suffix)?,
            ))
        })
        .unwrap()
    };
    let _ = stage_one_budget(&mut vm, 180);
    assert!(scheduler_drained(&mut vm));
    gc_apply(&mut vm, "restart", -1.0);
    gc_apply(&mut vm, "setstepmul", 100.0);
    let before = step_snapshot(&mut vm);
    let original = vm
        .host_context()
        .close_resource::<LuaTableResource>(foreign, vm::ResourceCloseReason::Requested)
        .err()
        .unwrap();
    let expected = HeapError::Scope(original.to_string()).to_string();
    vm.set_fuel(1_000);
    assert_host_error(&mut vm, &expected);
    let after = step_snapshot(&mut vm);
    assert_eq!(after.record, before.record);
    assert_eq!(after.accounting, before.accounting);
    assert_eq!(after.frame, before.frame);
    assert_eq!(after.stats, before.stats);
    assert_eq!(after.resources + 1, before.resources);
    assert_eq!(
        after.meter.weak_values_cleared,
        before.meter.weak_values_cleared
    );
    // The meter counts attempted typed calls, including the faulting call.
    assert_eq!(after.meter.token_closes, before.meter.token_closes + 2);
    assert!(after.mark.is_none() && after.tail.is_none());
    let value = number_value(&mut vm, 0, 1.0);
    assert_eq!(table_of_value(&mut vm, &value), prefix);
    let mut host = vm.host_context();
    assert!(
        host.borrow_resource_with_key::<LuaTableResource>(
            ResourceHandle::from_raw(prefix_token).unwrap(),
            &LuaTableResource::key()
        )
        .is_err()
    );
    heap::with_heap(&mut host, |heap| {
        assert!(heap.alive(prefix) && heap.alive(failing) && heap.alive(suffix));
        assert!(heap.published_token(prefix).is_err());
        assert_eq!(heap.published_token(failing)?, foreign.raw());
        assert_eq!(heap.published_token(suffix)?, suffix_token);
        Ok(())
    })
    .unwrap();
}

#[test]
fn root_frame_growth_after_drained_gray_cancels_before_close() {
    let (mut vm, _) = stage_one_graph(1, 2.0, 0, |_| {});
    let _ = stage_one_budget(&mut vm, 128);
    assert!(scheduler_drained(&mut vm));
    let before = step_snapshot(&mut vm);
    let frame = stage_one_cancel(&mut vm);
    let after = step_snapshot(&mut vm);
    assert_eq!(after.frame, Some(frame));
    assert!(after.mark.is_none());
    assert_eq!(after.record, before.record);
    assert_eq!(after.meter, before.meter);
    assert_eq!(
        stage_one_budget(&mut vm, 1_000),
        heap::SchedulerPulse::CleanupOnly { removed: 0 }
    );
    assert_eq!(step_snapshot(&mut vm), after);
    assert!(matches!(
        stage_one_budget(&mut vm, 1_000),
        heap::SchedulerPulse::Completed(_)
    ));
    let completed = step_snapshot(&mut vm);
    assert_eq!(completed.meter.mark_passes, before.meter.mark_passes + 1);
    assert_eq!(completed.stats.collections, before.stats.collections + 1);
}

#[test]
fn scheduler_step_continues_a_published_tail_without_a_packet() {
    let (mut vm, _, _) = before_safepoints_over_tail();
    let before = step_snapshot(&mut vm);
    gc_apply(&mut vm, "setstepmul", 100.0);
    assert_eq!(gc_apply(&mut vm, "step", 0.0), Value::Bool(true));
    let after = step_snapshot(&mut vm);
    assert!(after.tail.is_none() && after.mark.is_none());
    assert_eq!(after.frame, before.frame);
    assert_eq!(
        after.meter.ordinary_root_submissions,
        before.meter.ordinary_root_submissions
    );
    assert_eq!(
        after.meter.parked_root_batch_accepts,
        before.meter.parked_root_batch_accepts
    );
    assert_eq!(after.meter.mark_passes, before.meter.mark_passes);
    assert_eq!(after.stats.collections, before.stats.collections + 1);
}

#[test]
fn scheduler_step_missing_packet_precedes_ordinary_records() {
    let mut vm = run({
        let mut code = Code::default();
        code.table(0);
        code
    });
    let before = step_snapshot(&mut vm);
    assert!(
        gc_option(
            &mut vm,
            Some(Value::string("step")),
            Some(Value::Float(400.0))
        )
        .is_err()
    );
    assert_eq!(step_snapshot(&mut vm), before);
}

#[test]
fn scheduler_drained_gray_stays_writable_after_a_short_close() {
    let (mut vm, frame) = stage_one_graph(1, 2.0, 0, |_| {});
    let target = table_local(&mut vm, 15);
    let before = step_snapshot(&mut vm);
    let _ = stage_one_budget(&mut vm, 128);
    let after = step_snapshot(&mut vm);
    assert_eq!(after.mark.as_ref().map(|_| ()), Some(()));
    assert_eq!(
        heap::saved_mark_query(&vm.host_context()).unwrap().0,
        "gray"
    );
    assert_eq!(
        after.meter.token_slot_checks,
        before.meter.token_slot_checks
    );
    assert_eq!(after.record.estimate, before.record.estimate);
    assert!(after.tail.is_none());
    heap::with_heap(&mut vm.host_context(), |heap| {
        heap.write_root(frame, 0, target)?;
        assert!(heap.table_marked(target));
        Ok(())
    })
    .unwrap();
}

#[test]
fn scheduler_step_resumes_with_current_packet() {
    let (mut vm, frame) = stage_one_graph(1, 2.0, 0, |code| {
        code.step(Value::Float(0.0), &[14]);
    });
    let before = step_snapshot(&mut vm);
    assert_eq!(before.meter.ordinary_root_submissions, 1);
    assert_eq!(before.meter.parked_root_batch_accepts, 1);
    let fresh_root = table_local(&mut vm, 14);
    let child = table_local(&mut vm, 13);
    let orphan = table_local(&mut vm, 15);
    let weak = table_local(&mut vm, 0);
    let metatable = table_local(&mut vm, 12);
    heap::with_heap(&mut vm.host_context(), |heap| {
        heap.set_named_edge(fresh_root, "child", child)?;
        heap.set_metatable(weak, Some(metatable))?;
        heap.set_mode_scalar(metatable, Value::string("v"))?;
        heap.set_number_edge(weak, 1.0, fresh_root)?;
        heap.set_number_edge(weak, 2.0, child)?;
        heap.set_number_edge(weak, 3.0, orphan)?;
        Ok(())
    })
    .unwrap();
    gc_apply(&mut vm, "setstepmul", 200.0);
    stage_one_run(&mut vm);
    assert_eq!(vm.stack(), &[Value::Bool(true)]);
    let after = step_snapshot(&mut vm);
    assert_eq!(after.frame, Some(frame));
    assert_eq!(after.meter.mark_passes, before.meter.mark_passes);
    assert_eq!(after.meter.ordinary_root_submissions, 2);
    assert_eq!(after.meter.parked_root_batch_accepts, 2);
    assert_eq!(
        after.meter.ordinary_root_discoveries,
        before.meter.ordinary_root_discoveries + 1
    );
    assert_eq!(after.stats.collections, before.stats.collections + 1);
    assert!(table_alive(&mut vm, fresh_root));
    assert!(table_alive(&mut vm, child));
    assert!(!table_alive(&mut vm, orphan));
    let first = number_value(&mut vm, 0, 1.0);
    let second = number_value(&mut vm, 0, 2.0);
    assert_eq!(table_of_value(&mut vm, &first), fresh_root);
    assert_eq!(table_of_value(&mut vm, &second), child);
    assert_eq!(number_value(&mut vm, 0, 3.0), Value::Null);
}

#[test]
fn scheduler_ordinary_drivers_keep_private_marks_and_cleanup_separate() {
    let mut code = Code::default();
    code.table(0);
    code.step(Value::Float(0.0), &[]);
    let (fuel, ip) = final_call_pause(&code);
    let mut vm = pause_before_final_call(code.program(true), fuel, ip);
    heap::open_fixed_step(&mut vm.host_context()).unwrap();
    let before = step_snapshot(&mut vm);
    vm.set_fuel(1_000);
    assert_host_error(&mut vm, &HeapError::MarkActive.to_string());
    assert_eq!(step_snapshot(&mut vm), before);
    let (mut cleanup, _) = stage_one_graph(1, 2.0, 3, |_| {});
    stage_one_cancel(&mut cleanup);
    let queue = stage_one_cleanup(&mut cleanup);
    assert!(queue.is_some());
    assert_eq!(
        heap::open_fixed_step(&mut cleanup.host_context()),
        Err(HeapError::MarkActive)
    );
    assert_eq!(stage_one_cleanup(&mut cleanup), queue);

    // A disabled collection returns false from a source step even when the
    // root frame is full: the adapter checks only the packet, and the disabled
    // short-circuit runs before the heap charges any occupancy, so the step
    // stays a no-op and writes no threshold.
    let mut code = Code::default();
    code.table(0);
    let position = code.step(Value::Float(0.0), &[0]);
    let (fuel, ip) = final_call_pause(&code);
    let instruction = code.call_instructions[position];
    assert_eq!(instruction, fuel, "the step is the last host call");
    let program = code.program(true);
    let mut paused = None;
    for candidate in [
        fuel,
        fuel.saturating_sub(1),
        fuel + 1,
        fuel.saturating_sub(2),
        fuel + 2,
    ] {
        let mut candidate_vm = bind(program.clone(), Collection::Disabled);
        candidate_vm
            .set_fuel_check_interval(1)
            .expect("one-instruction fuel checks");
        candidate_vm.set_fuel(candidate);
        let status = candidate_vm.run().expect("run to the source step");
        if status == VmStatus::Yielded && candidate_vm.ip() == ip {
            paused = Some(candidate_vm);
            break;
        }
    }
    let mut disabled = paused.expect("no fuel budget paused before the source step");
    let table = table_local(&mut disabled, 0);
    root_graph(&mut disabled, &[table], 16);
    {
        let mut host = disabled.host_context();
        assert_eq!(
            heap::with_heap(&mut host, |heap| heap.root_batch_fits(1)),
            Err(HeapError::RootCapacity),
            "the frame occupies every root slot"
        );
    }
    let record = scheduler_record(&mut disabled);
    disabled.set_fuel(1_000);
    assert_eq!(
        disabled
            .run()
            .expect("the disabled source step stays a no-op"),
        VmStatus::Halted
    );
    assert_eq!(
        disabled.stack(),
        &[Value::Bool(false)],
        "a disabled collection returns false from a step even with a full frame"
    );
    assert_eq!(
        scheduler_record(&mut disabled),
        record,
        "the disabled step writes no threshold"
    );

    // The first bound packet fits; the second has two live roots and would
    // exceed the existing 15-slot frame. No structural change can cancel the
    // mark in between; capacity refusal preserves the live mark.
    let (mut stepping, _) = stage_one_graph(15, 4.0, 0, |code| {
        code.step(Value::Float(400.0), &[0, 1]);
    });
    let before = step_snapshot(&mut stepping);
    assert!(before.mark.is_some());
    assert_eq!(before.stats.root_slots, 15);
    assert_eq!(stage_one_cleanup(&mut stepping), None);
    stepping.set_fuel(1_000);
    let error = stepping
        .run()
        .expect_err("the second step refuses the over-capacity packet");
    assert!(
        matches!(&error, VmError::HostError(message)
            if message.contains("root capacity")),
        "the adapter reports the full frame: {error:?}"
    );
    assert_eq!(step_snapshot(&mut stepping), before);
}

/// After a published Release tail, the source step continues the tail: it
/// opens no frame, marks nothing, publishes once and settles the record like
/// an ordinary completion. The step travels through the real private import.
#[test]
fn scheduler_step_continues_a_published_tail() {
    let mut code = strong_and_weak_graph();
    let position = code.step(Value::Float(0.0), &[1, 3]);
    let ip = code.call_ips[position];
    let fuel = code.call_instructions[position];
    assert_eq!(
        u16::from_le_bytes([code.bytes[ip + 1], code.bytes[ip + 2]]),
        STEP_IMPORT,
        "the last call is the private source step"
    );
    let mut vm = pause_before_final_call(code.program(true), fuel, ip);
    assert_eq!(vm.ip(), ip, "paused immediately before the source step");

    // Publish the tail before the step runs. The weak orphan is already gone
    // at publication; the step only finishes the saved Release cursor.
    let weak = table_local(&mut vm, 3);
    root_graph(&mut vm, &[weak], 1);
    let (_heads, _edges, completed) = publish_release_tail(&mut vm);
    assert_eq!(completed, 0, "publication is not completion");
    let tail = saved_tail(&mut vm).expect("a published Release tail");
    assert_eq!(tail.phase, SavedTailPhase::Release);
    assert!(
        !weak_orphan_present(&mut vm),
        "publication already cleared the weak orphan"
    );
    let before = heap_stats(&mut vm);
    assert_eq!(before.live_roots, 1, "one explicit root frame is open");
    assert_eq!(before.collections, 0);

    vm.set_fuel(1_000);
    assert_eq!(
        vm.run().expect("the source step resumes the tail"),
        VmStatus::Halted
    );
    assert_eq!(
        vm.stack(),
        &[Value::Bool(true)],
        "a finished tail reports true"
    );

    let after = heap_stats(&mut vm);
    assert!(saved_tail(&mut vm).is_none(), "the step finished the tail");
    assert_eq!(
        heap::saved_mark_query(&vm.host_context()),
        None,
        "the tail path opened no mark"
    );
    assert_eq!(
        after.live_roots, before.live_roots,
        "the tail path opened no root frame"
    );
    assert_eq!(
        after.collections, 1,
        "the finished tail records exactly one completion"
    );
    assert!(
        heap::saved_mark_watch(&vm.host_context()).is_none(),
        "the tail path stores no close batch"
    );
    let settled = scheduler_record(&mut vm);
    let expected = ((settled.estimate / 100) as u32).wrapping_mul(settled.pause) as u64;
    assert_eq!(
        settled.threshold, expected,
        "the record settles exactly as an ordinary completion: {settled:?}"
    );
    assert_eq!(settled.debt, 0, "completion clears debt: {settled:?}");
}

/// Park the source step in Release, then stop immediately before each of two
/// sealed allocation calls. A long dead suffix makes a ten-visit pulse pause.
fn before_safepoints_over_tail() -> (Vm, TableRef, usize) {
    let mut code = strong_and_weak_graph();
    for local in 6..26 {
        code.table(local);
    }
    // Put the weak-only target at the end of the Release walk.
    code.table_edge(3, Value::string("orphan"), 25);
    let step = code.step(Value::Float(0.0), &[3]);
    code.ignore();
    let first = code.safepoint(26, &[3]);
    let second = code.safepoint(27, &[3]);
    let (first_ip, second_ip) = (code.call_ips[first], code.call_ips[second]);
    let (step_fuel, step_ip) = (code.call_instructions[step], code.call_ips[step]);
    let mut vm = pause_before_final_call(code.program(true), step_fuel, step_ip);
    let orphan = table_local(&mut vm, 25);
    let weak = table_local(&mut vm, 3);
    root_graph(&mut vm, &[weak], 14);
    // Two opaque scalar entries on an unmarked owner add to the close
    // allowance, not to marking, while leaving root room for allocation.
    let dead = table_local(&mut vm, 0);
    heap::with_heap(&mut vm.host_context(), |heap| {
        heap.set_number_scalar(dead, 1.0, Value::Float(1.0))?;
        heap.set_number_scalar(dead, 2.0, Value::Float(2.0))
    })
    .unwrap();
    // The 460-unit allowance leaves three Release visits.
    gc_apply(&mut vm, "setstepmul", 46.0);
    vm.set_fuel(1);
    assert_eq!(vm.run().expect("source step"), VmStatus::Yielded);
    assert_eq!(vm.stack(), &[Value::Bool(false)]);
    let tail = saved_tail(&mut vm).expect("source step parked a published tail");
    assert_eq!(tail.phase, SavedTailPhase::Release);
    assert_eq!(tail.dead_len, 24);
    assert!(
        tail.cursor == 3,
        "source step left a long Release suffix: {tail:?}"
    );
    assert!(saved_tail_releases(&mut vm, orphan));
    assert_eq!(heap_stats(&mut vm).collections, 0);
    assert!(!weak_orphan_present(&mut vm));
    gc_apply(&mut vm, "restart", 0.0);
    advance_to_safepoint(&mut vm, first_ip);
    (vm, orphan, second_ip)
}

fn advance_to_safepoint(vm: &mut Vm, ip: usize) {
    for _ in 0..8 {
        if vm.ip() == ip {
            return;
        }
        vm.set_fuel(1);
        assert_eq!(vm.run().expect("advance to next call"), VmStatus::Yielded);
    }
    panic!("did not reach call at {ip}; stopped at {}", vm.ip());
}

#[test]
fn scheduler_auto_pulse_continues_a_parked_tail() {
    let (mut vm, _, second) = before_safepoints_over_tail();
    let (entry_tail, stats, record, frame) = tail_contract(&mut vm);
    let mark_before = heap::copy_scan_meter(&mut vm.host_context()).unwrap();
    gc_apply(&mut vm, "setstepmul", 2.0);
    run_one_safepoint(&mut vm);
    assert_ne!(
        saved_tail(&mut vm),
        entry_tail,
        "first pulse advances the tail"
    );
    assert!(saved_tail(&mut vm).is_some(), "first pulse must not finish");
    assert_eq!(heap_stats(&mut vm).collections, stats.collections);

    advance_to_safepoint(&mut vm, second);
    run_one_safepoint(&mut vm);
    let (tail, after, settled, after_frame) = tail_contract(&mut vm);
    assert!(tail.is_none(), "the second pulse finished the old cycle");
    assert_eq!(after.collections, stats.collections + 1);
    assert_eq!(after_frame, frame);
    assert_eq!(after.live_roots, stats.live_roots);
    assert_eq!(
        after.last_marked, 2,
        "only the old weak owner and its mode were marked"
    );
    assert_eq!(heap::saved_mark_query(&vm.host_context()), None);
    let mark_after = heap::copy_scan_meter(&mut vm.host_context()).unwrap();
    assert_eq!(mark_after.mark_passes, mark_before.mark_passes);
    assert_eq!(
        mark_after.parked_root_batch_accepts,
        mark_before.parked_root_batch_accepts
    );
    assert_eq!(step_snapshot(&mut vm).accounting, (0, false));
    assert!(
        settled.estimate <= record.estimate,
        "late tables do not inflate the estimate"
    );
    assert_eq!(
        settled.threshold,
        (settled.estimate / 100) * u64::from(settled.pause)
    );
    assert_eq!(settled.debt, 0);
    assert_eq!(
        safepoint_progress(&mut vm),
        0,
        "completion clears the pending trigger"
    );
}

#[test]
fn scheduler_auto_pulse_keeps_its_result_table_over_a_parked_tail() {
    let (mut vm, orphan, second) = before_safepoints_over_tail();
    let published = heap::copy_scan_meter(&mut vm.host_context()).expect("publication meter");
    assert_eq!(published.weak_values_cleared, 2);
    assert!(
        table_alive(&mut vm, orphan),
        "the orphan is still in Release"
    );
    gc_apply(&mut vm, "setstepmul", 1.0);
    run_one_safepoint(&mut vm);
    let first = vm.stack().last().unwrap().clone();

    advance_to_safepoint(&mut vm, second);
    gc_apply(&mut vm, "setstepmul", 0.0);
    run_one_safepoint(&mut vm);
    let value = vm.stack().last().unwrap().clone();
    let result = table_of_value(&mut vm, &value);
    assert!(
        result.slot() < 26 && result.generation() == 2,
        "the result reused a released slot"
    );
    assert!(table_alive(&mut vm, result));
    assert!(
        result != table_of_value(&mut vm, &first),
        "both late results are still issued"
    );
    let raw = heap::with_heap(&mut vm.host_context(), |heap| heap.published_token(result)).unwrap();
    assert!(
        vm.host_context()
            .borrow_resource_with_key::<LuaTableResource>(
                ResourceHandle::from_raw(raw).unwrap(),
                &LuaTableResource::key(),
            )
            .is_ok()
    );
    assert!(saved_tail(&mut vm).is_none());
    assert!(!table_alive(&mut vm, orphan));
    assert!(!weak_orphan_present(&mut vm));
    let after = heap::copy_scan_meter(&mut vm.host_context()).unwrap();
    assert_eq!(after.weak_values_cleared, published.weak_values_cleared);
    assert_eq!(heap_stats(&mut vm).collections, 1);
    assert_eq!(
        heap_stats(&mut vm).live_nodes,
        4,
        "only the two marked and two late tables remain"
    );
}

#[test]
fn scheduler_auto_pulse_budget_stops_mid_tail() {
    let (mut vm, _, second) = before_safepoints_over_tail();
    gc_apply(&mut vm, "setstepmul", 1.0);
    let (tail, stats, record, frame) = tail_contract(&mut vm);
    let tail = tail.unwrap();
    let pending = safepoint_progress(&mut vm);
    run_one_safepoint(&mut vm);
    let (next, after, after_record, after_frame) = tail_contract(&mut vm);
    let next = next.expect("ten visits cannot finish the tail");
    assert_eq!(next.phase, SavedTailPhase::Release);
    assert_eq!(next.cursor, tail.cursor + 10, "one pulse gets ten visits");
    assert_eq!(next.dead_len, tail.dead_len);
    assert_eq!(after.collections, stats.collections);
    assert_eq!(after_record, record);
    assert_eq!(after_frame, frame);
    assert_eq!(safepoint_progress(&mut vm), pending + 1);

    advance_to_safepoint(&mut vm, second);
    run_one_safepoint(&mut vm);
    let (next_again, after, after_record, after_frame) = tail_contract(&mut vm);
    let next_again = next_again.expect("the next budget also ends before completion");
    assert_eq!(next_again.phase, SavedTailPhase::Release);
    assert_eq!(
        next_again.cursor,
        tail.cursor + 20,
        "the trigger stayed armed"
    );
    assert_eq!(after.collections, stats.collections);
    assert_eq!(after_record, record);
    assert_eq!(after_frame, frame);
    assert_eq!(safepoint_progress(&mut vm), pending + 2);

    // Open the scheduler bracket by hand to exercise allocation scheduling,
    // without claiming that a production callback can reach this safepoint.
    for restore in [true, false] {
        let (mut vm, orphan, second) = before_safepoints_over_tail();
        gc_apply(&mut vm, "setstepmul", 1.0);
        // Choose a due outer threshold distinct from the callback's restart.
        gc_apply(&mut vm, "setpause", 50.0);
        gc_apply(&mut vm, "restart", -1.0);
        let outer = scheduler_record(&mut vm);
        let due = |vm: &mut Vm| {
            heap::with_heap(&mut vm.host_context(), |heap| Ok(heap.scheduler_due())).unwrap()
        };
        let origin = |vm: &mut Vm| {
            heap::with_heap(&mut vm.host_context(), |heap| Ok(heap.sweep_tail_origin())).unwrap()
        };
        assert!(due(&mut vm), "the outer threshold is already due");
        assert_eq!(origin(&mut vm), Some(heap::TailOrigin::Ordinary));

        // Record the original identities in the unreleased suffix, not the
        // slot numbers alone: either allocation may reuse a released slot.
        let locals = vm.locals()[..26].to_vec();
        let dead: Vec<_> = heap::with_heap(&mut vm.host_context(), |heap| {
            Ok(locals
                .iter()
                .filter_map(|value| match heap.guest_class(value) {
                    GuestClass::Table(table) if heap.saved_tail_releases(table) => Some(table),
                    _ => None,
                })
                .collect())
        })
        .unwrap();

        heap::scheduler_enter_finalizer(&mut vm.host_context()).unwrap();
        gc_apply(&mut vm, "restart", 0.0);
        let (tail, before, temporary, frame) = tail_contract(&mut vm);
        let tail = tail.unwrap();
        assert_eq!(dead.len(), tail.dead_len - tail.cursor);
        assert_ne!(temporary.threshold, outer.threshold);
        assert!(
            heap::with_heap(&mut vm.host_context(), |heap| {
                Ok(heap.scheduler_at_or_over_threshold() && !heap.scheduler_due())
            })
            .unwrap()
        );
        let pending = safepoint_progress(&mut vm);
        let meter = heap::copy_scan_meter(&mut vm.host_context()).unwrap();
        run_one_safepoint(&mut vm);
        let first_value = vm.stack().last().unwrap().clone();
        let first = table_of_value(&mut vm, &first_value);
        let (after_tail, after, after_record, after_frame) = tail_contract(&mut vm);
        assert_eq!(
            after_tail,
            Some(tail),
            "the open bracket suppresses the pulse"
        );
        assert_eq!(after_record, temporary);
        assert_eq!(after_frame, frame);
        assert_eq!(after.collections, before.collections);
        assert_eq!(after.live_nodes, before.live_nodes + 1);
        assert_eq!(safepoint_progress(&mut vm), pending + 1);
        assert_eq!(
            heap::copy_scan_meter(&mut vm.host_context()).unwrap(),
            meter
        );

        let expected_record = if restore {
            assert!(heap::scheduler_restore_finalizer(&mut vm.host_context()));
            heap::SchedulerState {
                threshold: outer.threshold,
                ..temporary
            }
        } else {
            temporary
        };
        assert_eq!(
            tail_contract(&mut vm),
            (Some(tail), after, expected_record, frame),
            "restore changes only the outer threshold, with no sweep work"
        );
        assert_eq!(safepoint_progress(&mut vm), pending + 1);
        assert_eq!(
            heap::copy_scan_meter(&mut vm.host_context()).unwrap(),
            meter
        );
        assert!(
            dead.iter()
                .all(|&table| saved_tail_releases(&mut vm, table))
        );

        advance_to_safepoint(&mut vm, second);
        assert_eq!(
            due(&mut vm),
            restore,
            "eligibility uses the restored threshold"
        );
        assert_eq!(
            tail_contract(&mut vm),
            (Some(tail), after, expected_record, frame)
        );
        run_one_safepoint(&mut vm);
        let second_value = vm.stack().last().unwrap().clone();
        let second = table_of_value(&mut vm, &second_value);
        assert_ne!(first, second);
        assert!(table_alive(&mut vm, first) && table_alive(&mut vm, second));
        assert_eq!(safepoint_progress(&mut vm), pending + 2);

        let (next, after, record, after_frame) = tail_contract(&mut vm);
        let visits = if restore { 10 } else { 0 };
        assert_eq!(
            next,
            Some(SavedTailState {
                cursor: tail.cursor + visits,
                ..tail
            }),
            "only the next due allocation after restore advances Release by one budget"
        );
        assert_eq!(origin(&mut vm), Some(heap::TailOrigin::Ordinary));
        assert_eq!(record, expected_record);
        assert_eq!(after_frame, frame);
        assert_eq!(after.live_roots, before.live_roots);
        assert_eq!(after.live_nodes, before.live_nodes + 2 - visits as u32);
        assert_eq!(after.collections, before.collections);
        assert_eq!(heap::saved_mark_query(&vm.host_context()), None);
        assert_eq!(
            heap::copy_scan_meter(&mut vm.host_context()).unwrap(),
            heap::ScanMeter {
                node_slot_visits: meter.node_slot_visits + visits as u64,
                ..meter
            },
            "only Release visits change: no marking, root handoff or repeat weak publication"
        );
        for (index, &table) in dead.iter().enumerate() {
            assert_eq!(saved_tail_releases(&mut vm, table), index >= visits);
            assert_eq!(table_alive(&mut vm, table), index >= visits);
        }
        assert!(saved_tail_releases(&mut vm, orphan));
        assert!(!weak_orphan_present(&mut vm));
    }
}

fn assert_issued_table_token(vm: &mut Vm, table: TableRef) {
    let mut host = vm.host_context();
    let raw = heap::with_heap(&mut host, |heap| heap.published_token(table)).unwrap();
    let resource = host
        .borrow_resource_with_key::<LuaTableResource>(
            ResourceHandle::from_raw(raw).unwrap(),
            &LuaTableResource::key(),
        )
        .unwrap();
    assert_eq!(resource.table(), table);
}

#[test]
fn scheduler_auto_pulse_resumes_a_saved_mark_with_current_roots_and_result() {
    for (stepmul, phase, submissions) in [(1.0, "mode-init", 0), (4.0, "gray", 1)] {
        let mut code = strong_and_weak_graph();
        for local in 6..16 {
            code.table(local);
        }
        for local in 6..15 {
            code.table_edge(local, Value::string("next"), local + 1);
        }
        let step = code.step(Value::Float(0.0), &[6]);
        code.ignore();
        let allocation = code.safepoint(17, &[3, 1, 6]);
        code.edge(17, Value::Float(1.0), Value::Float(7.0));
        let (fuel, ip, alloc_ip) = (
            code.call_instructions[step],
            code.call_ips[step],
            code.call_ips[allocation],
        );
        let mut vm = pause_before_final_call(code.program(true), fuel, ip);
        gc_apply(&mut vm, "setstepmul", stepmul);
        advance_to_fuel_ip(&mut vm, alloc_ip);
        let mark = heap::saved_mark_watch(&vm.host_context()).unwrap();
        assert_eq!(mark.phase, phase);
        gc_apply(&mut vm, "setstepmul", 0.0);
        gc_apply(&mut vm, "restart", 0.0);
        let before = step_snapshot(&mut vm);
        assert_eq!(before.meter.ordinary_root_submissions, submissions);
        assert_eq!(before.stats.node_slots, 16);
        assert_eq!(before.stats.edge_slots, 13);
        let [child, orphan] = [2, 5].map(|local| table_local(&mut vm, local));
        assert!(!heap::table_marked(&vm.host_context(), child));
        assert!(weak_orphan_present(&mut vm));
        run_one_safepoint(&mut vm);
        let after = step_snapshot(&mut vm);
        assert_eq!(after.stats.node_slots, 17);
        let result_value = vm.stack().last().unwrap().clone();
        let result = table_of_value(&mut vm, &result_value);
        assert_ne!(
            after.mark, before.mark,
            "the committed allocation must advance the saved mark"
        );
        assert_eq!(after.meter.mark_passes, before.meter.mark_passes);
        assert_eq!(after.meter.ordinary_root_submissions, submissions + 1);
        assert_eq!(
            after.meter.parked_root_batch_accepts,
            before.meter.parked_root_batch_accepts + 4
        );
        assert_eq!(after.frame, before.frame);
        assert_eq!(after.stats.collections, before.stats.collections);
        assert_eq!(after.tail.unwrap().cursor, 0);
        assert_eq!(safepoint_progress(&mut vm), 0);
        assert!(!weak_orphan_present(&mut vm));
        assert!(saved_tail_releases(&mut vm, orphan));
        assert!(heap::table_marked(&vm.host_context(), child));
        assert!(heap::table_marked(&vm.host_context(), result));
        assert_issued_table_token(&mut vm, result);
        stage_one_run(&mut vm);
        assert_eq!(number_value(&mut vm, 17, 1.0), Value::Float(7.0));
        assert_eq!(table_local(&mut vm, 17), result);
        heap::finish_parked_tail(&mut vm.host_context()).unwrap();
        assert!(table_alive(&mut vm, child));
        assert!(!table_alive(&mut vm, orphan));
        assert_eq!(heap_stats(&mut vm).collections, 1);
    }

    // Both allocations submit in the same already-scanned ordinary round.
    // The first packet's discoveries persist, but its packet must not replay.
    let mut code = strong_and_weak_graph();
    code.table(6);
    let first = code.safepoint(7, &[1]);
    let second = code.safepoint(8, &[3, 6]);
    code.edge(8, Value::Float(1.0), Value::Float(7.0));
    let first_ip = code.call_ips[first];
    let second_ip = code.call_ips[second];
    let fuel = code.call_instructions[first];
    let mut vm = pause_before_final_call(code.program(true), fuel, first_ip);
    let _ = stage_one_budget(&mut vm, 50);
    assert!(scheduler_drained(&mut vm));
    let before = step_snapshot(&mut vm);
    gc_apply(&mut vm, "setstepmul", 1.0);
    gc_apply(&mut vm, "restart", 0.0);
    run_one_safepoint(&mut vm);
    let first_value = vm.stack().last().unwrap().clone();
    let first_result = table_of_value(&mut vm, &first_value);
    let partial = step_snapshot(&mut vm);
    assert_eq!(
        partial.meter.ordinary_root_submissions,
        before.meter.ordinary_root_submissions + 1
    );
    assert_eq!(
        partial.meter.parked_root_batch_accepts,
        before.meter.parked_root_batch_accepts + 2
    );
    assert!(partial.mark.is_some() && partial.tail.is_none());
    assert_eq!(safepoint_progress(&mut vm), 1);
    assert!(heap::table_marked(&vm.host_context(), first_result));

    advance_to_fuel_ip(&mut vm, second_ip);
    gc_apply(&mut vm, "setstepmul", 0.0);
    gc_apply(&mut vm, "restart", 0.0);
    run_one_safepoint(&mut vm);
    let second_value = vm.stack().last().unwrap().clone();
    let second_result = table_of_value(&mut vm, &second_value);
    let published = step_snapshot(&mut vm);
    assert_eq!(published.meter.mark_passes, before.meter.mark_passes);
    assert_eq!(
        published.meter.ordinary_root_submissions,
        partial.meter.ordinary_root_submissions + 1
    );
    assert_eq!(
        published.meter.parked_root_batch_accepts,
        partial.meter.parked_root_batch_accepts + 3
    );
    assert_eq!(published.frame, before.frame);
    assert_eq!(published.tail.unwrap().cursor, 0);
    for table in [
        table_local(&mut vm, 2),
        table_local(&mut vm, 6),
        first_result,
        second_result,
    ] {
        assert!(heap::table_marked(&vm.host_context(), table));
        assert_issued_table_token(&mut vm, table);
    }
    assert!(!weak_orphan_present(&mut vm));
    stage_one_run(&mut vm);
    assert_eq!(number_value(&mut vm, 8, 1.0), Value::Float(7.0));
}

#[test]
fn scheduler_auto_pulse_serves_mark_trigger_only_after_publication() {
    for resume in [false, true] {
        let mut code = strong_and_weak_graph();
        for local in 6..26 {
            code.table(local);
        }
        let step = resume.then(|| {
            let step = code.step(Value::Float(0.0), &[3]);
            code.ignore();
            step
        });
        let first = code.safepoint(26, &[3, 1]);
        let second = code.safepoint(27, &[3, 6]);
        let third = code.safepoint(28, &[3]);
        let entry = step.unwrap_or(first);
        let (fuel, ip) = (code.call_instructions[entry], code.call_ips[entry]);
        let [first_ip, second_ip, third_ip] =
            [first, second, third].map(|call| code.call_ips[call]);
        let mut vm = pause_before_final_call(code.program(true), fuel, ip);
        gc_apply(&mut vm, "setstepmul", 1.0);
        if resume {
            advance_to_fuel_ip(&mut vm, first_ip);
        }
        gc_apply(&mut vm, "setpause", 50.0);
        gc_apply(&mut vm, "restart", 0.0);
        let before = step_snapshot(&mut vm);
        assert_eq!(before.mark.is_some(), resume);
        run_one_safepoint(&mut vm);
        let paused = step_snapshot(&mut vm);
        assert_eq!(paused.mark.as_ref().unwrap().phase, "mode-init");
        let reset_work = |m: ScanMeter| {
            m.node_slot_visits
                + m.weak_mode_edge_checks
                + m.weak_mode_bytes
                + m.scratch.weak_modes_inited
        };
        assert_eq!(reset_work(paused.meter) - reset_work(before.meter), 10);
        assert_eq!(
            paused.meter.ordinary_root_submissions,
            before.meter.ordinary_root_submissions
        );
        assert_eq!(paused.meter.token_closes, before.meter.token_closes);
        assert!(paused.tail.is_none() && weak_orphan_present(&mut vm));
        assert_eq!(paused.stats.collections, before.stats.collections);
        assert_eq!(safepoint_progress(&mut vm), 1);
        assert!(paused.record.threshold > paused.record.logical_total);

        // An armed trigger does not bypass the threshold. This allocation
        // commits but its different packet and result are never submitted.
        advance_to_fuel_ip(&mut vm, second_ip);
        run_one_safepoint(&mut vm);
        let skipped = step_snapshot(&mut vm);
        assert_eq!(skipped.mark, paused.mark);
        assert_eq!(skipped.meter, paused.meter);
        assert_eq!(skipped.record, paused.record);
        assert_eq!(safepoint_progress(&mut vm), 2);

        advance_to_fuel_ip(&mut vm, third_ip);
        gc_apply(&mut vm, "setstepmul", 0.0);
        gc_apply(&mut vm, "restart", 0.0);
        let [omitted_first, omitted_second] = [26, 27].map(|local| table_local(&mut vm, local));
        run_one_safepoint(&mut vm);
        let value = vm.stack().last().unwrap().clone();
        let result = table_of_value(&mut vm, &value);
        let published = step_snapshot(&mut vm);
        assert_eq!(published.meter.mark_passes, paused.meter.mark_passes);
        assert_eq!(
            published.meter.ordinary_root_submissions,
            paused.meter.ordinary_root_submissions + 1
        );
        assert_eq!(
            published.meter.parked_root_batch_accepts,
            paused.meter.parked_root_batch_accepts + 2
        );
        assert_eq!(
            published.meter.weak_values_cleared,
            before.meter.weak_values_cleared + 2
        );
        assert_eq!(published.stats.collections, before.stats.collections);
        assert_eq!(published.tail.unwrap().cursor, 0);
        assert!(
            saved_tail_releases(&mut vm, omitted_first)
                && saved_tail_releases(&mut vm, omitted_second)
        );
        assert!(heap::table_marked(&vm.host_context(), result));
        assert_eq!(safepoint_progress(&mut vm), 0);
        heap::finish_parked_tail(&mut vm.host_context()).unwrap();
        let finished = step_snapshot(&mut vm);
        assert_eq!(finished.stats.collections, before.stats.collections + 1);
        assert_eq!(
            finished.meter.weak_values_cleared,
            published.meter.weak_values_cleared
        );
        assert_eq!(safepoint_progress(&mut vm), 0);
    }
}

#[test]
fn scheduler_auto_saved_mark_guards_leave_mark_and_trigger_unchanged() {
    for guard in [
        "not due",
        "stopped",
        "bracket",
        "disabled",
        "private",
        "slots",
        "edges",
        "first write",
    ] {
        let mut code = strong_and_weak_graph();
        let step = (guard != "private").then(|| {
            let step = code.step(Value::Float(0.0), &[3]);
            code.ignore();
            step
        });
        let allocation = code.safepoint(7, &[3]);
        code.edge(7, Value::Float(1.0), Value::Float(7.0));
        let private = matches!(guard, "private" | "disabled");
        let entry = step.unwrap_or(allocation);
        let (fuel, ip) = (code.call_instructions[entry], code.call_ips[entry]);
        let alloc_ip = code.call_ips[allocation];
        // A Disabled step returns without opening an ordinary mark.
        let mut vm = pause_before_call(
            code.program(true),
            fuel,
            ip,
            if guard == "disabled" {
                Collection::Disabled
            } else {
                Collection::Enabled
            },
        );
        gc_apply(&mut vm, "setstepmul", 1.0);
        if vm.ip() != alloc_ip {
            advance_to_fuel_ip(&mut vm, alloc_ip);
        }
        if private {
            heap::open_fixed_step(&mut vm.host_context()).unwrap();
        }
        match guard {
            "not due" => {
                gc_apply(&mut vm, "restart", -1.0);
            }
            "stopped" => {
                gc_apply(&mut vm, "stop", 0.0);
            }
            "bracket" => {
                heap::scheduler_enter_finalizer(&mut vm.host_context()).unwrap();
                gc_apply(&mut vm, "restart", 0.0);
            }
            _ => {
                gc_apply(&mut vm, "restart", 0.0);
            }
        }
        let edge_owner = matches!(guard, "edges" | "first write").then(|| table_local(&mut vm, 3));
        heap::with_heap(&mut vm.host_context(), |heap| {
            if guard == "slots" {
                while heap.stats().node_slots < 32 {
                    heap.alloc()?;
                }
            }
            if let Some(owner) = edge_owner {
                let bound = if guard == "edges" {
                    33
                } else {
                    heap.limits_for_test().edges
                };
                for key in 4..bound {
                    heap.set_number_scalar(owner, f64::from(key), Value::Float(7.0))?;
                }
            }
            Ok(())
        })
        .unwrap();
        let before = step_snapshot(&mut vm);
        assert!(before.mark.is_some(), "{guard}");
        let pending = safepoint_progress(&mut vm);
        run_one_safepoint(&mut vm);
        let after = step_snapshot(&mut vm);
        assert_eq!(after.mark, before.mark, "{guard}");
        assert_eq!(after.meter, before.meter, "{guard}");
        assert_eq!(after.record, before.record, "{guard}");
        assert_eq!(after.frame, before.frame, "{guard}");
        assert_eq!(after.resources, before.resources + 1, "{guard}");
        assert_eq!(
            after.stats.live_nodes,
            before.stats.live_nodes + 1,
            "{guard}"
        );
        assert_eq!(after.stats.collections, before.stats.collections, "{guard}");
        assert_eq!(
            safepoint_progress(&mut vm),
            pending + u64::from(guard != "disabled"),
            "{guard}"
        );
        assert!(weak_orphan_present(&mut vm));
        let value = vm.stack().last().unwrap().clone();
        let result = table_of_value(&mut vm, &value);
        assert_issued_table_token(&mut vm, result);
    }
}

#[test]
fn scheduler_auto_saved_mark_refuses_root_overflow_before_commit() {
    for width in [0u32, 2] {
        for overflow in [false, true] {
            let mut code = Code::default();
            for local in 0..16 {
                code.table(local);
            }
            let step = code.step(Value::Float(0.0), &[]);
            code.ignore();
            let packet: Vec<_> = (0..(15 - width as u8 + u8::from(overflow))).collect();
            let allocation = code.safepoint(16, &packet);
            code.edge(16, Value::Float(1.0), Value::Float(7.0));
            let (fuel, ip) = (code.call_instructions[step], code.call_ips[step]);
            let alloc_ip = code.call_ips[allocation];
            let mut vm = pause_before_final_call(code.program(true), fuel, ip);
            if width > 0 {
                root_graph(&mut vm, &[], width);
            }
            gc_apply(&mut vm, "setstepmul", 1.0);
            advance_to_fuel_ip(&mut vm, alloc_ip);
            gc_apply(&mut vm, "setstepmul", 0.0);
            gc_apply(&mut vm, "restart", 0.0);
            let before = step_snapshot(&mut vm);
            assert!(before.mark.is_some());
            let pending = safepoint_progress(&mut vm);
            if overflow {
                vm.set_fuel(1_000);
                assert_host_error(&mut vm, "root capacity");
                assert_eq!(step_snapshot(&mut vm), before);
                assert_eq!(safepoint_progress(&mut vm), pending);
            } else {
                run_one_safepoint(&mut vm);
                let after = step_snapshot(&mut vm);
                assert_eq!(
                    after.resources,
                    before.resources + 1 - after.tail.map_or(0, |tail| tail.dead_len)
                );
                assert_eq!(after.frame, before.frame);
                assert_eq!(
                    after.meter.ordinary_root_submissions,
                    before.meter.ordinary_root_submissions + 1
                );
                assert_eq!(
                    after.meter.parked_root_batch_accepts,
                    before.meter.parked_root_batch_accepts + packet.len() as u64 + 1
                );
                assert_eq!(safepoint_progress(&mut vm), 0);
                stage_one_run(&mut vm);
                assert_eq!(number_value(&mut vm, 16, 1.0), Value::Float(7.0));
            }
        }
    }
}

#[test]
fn scheduler_auto_saved_mark_close_failure_keeps_committed_allocation() {
    let mut control = None;
    for fault in [false, true] {
        let mut code = Code::default();
        for local in 0..6 {
            code.table(local);
        }
        code.table_edge(0, Value::Float(1.0), 2);
        let allocation = code.safepoint(6, &[]);
        code.edge(6, Value::Float(1.0), Value::Float(7.0));
        let (fuel, ip) = (
            code.call_instructions[allocation],
            code.call_ips[allocation],
        );
        let mut vm = pause_before_final_call(code.program(true), fuel, ip);
        let [owner, meta, prefix, failing, suffix] =
            [0, 1, 2, 3, 4].map(|local| table_local(&mut vm, local));
        root_graph(&mut vm, &[owner], 1);
        let foreign = vm.host_context().push_resource(QuotaFill).unwrap().handle();
        let (prefix_token, suffix_token) = heap::with_heap(&mut vm.host_context(), |heap| {
            heap.set_metatable(owner, Some(meta))?;
            heap.set_mode_scalar(meta, Value::string("v"))?;
            heap.unbind_token(failing)?;
            heap.bind_token(failing, foreign.raw())?;
            Ok((heap.published_token(prefix)?, heap.published_token(suffix)?))
        })
        .unwrap();
        let _ = stage_one_budget(&mut vm, 50);
        assert!(scheduler_drained(&mut vm));
        assert!(!heap::table_marked(&vm.host_context(), prefix));
        gc_apply(&mut vm, "setstepmul", 0.0);
        if !fault {
            heap::scheduler_enter_finalizer(&mut vm.host_context()).unwrap();
        }
        gc_apply(&mut vm, "restart", 0.0);
        let before = step_snapshot(&mut vm);
        let dest = vm.locals()[6].clone();
        let pending = safepoint_progress(&mut vm);
        let original = vm
            .host_context()
            .close_resource::<LuaTableResource>(foreign, vm::ResourceCloseReason::Requested)
            .unwrap_err();
        if fault {
            let expected =
                HeapError::SafepointPulseFailed(HeapError::Scope(original.to_string()).to_string());
            vm.set_fuel(1_000);
            assert_host_error(&mut vm, &expected.to_string());
            assert_eq!(
                vm.locals()[6],
                dest,
                "a VM error does not assign the result local"
            );
        } else {
            run_one_safepoint(&mut vm);
        }
        let after = step_snapshot(&mut vm);
        assert_eq!(after.stats.node_slots, before.stats.node_slots + 1);
        assert_eq!(after.stats.live_nodes, before.stats.live_nodes + 1);
        assert_eq!(after.stats.collections, before.stats.collections);
        assert_eq!(after.frame, before.frame);
        assert_eq!(
            after.meter.weak_values_cleared,
            before.meter.weak_values_cleared
        );
        assert_eq!(safepoint_progress(&mut vm), pending + 1);
        assert_eq!(heap::live_tables(&vm.host_context()).len(), 7);
        let result = *heap::live_tables(&vm.host_context()).last().unwrap();
        assert_eq!(result.slot(), before.stats.node_slots);
        assert_issued_table_token(&mut vm, result);
        let retained = number_value(&mut vm, 0, 1.0);
        assert_eq!(table_of_value(&mut vm, &retained), prefix);
        if !fault {
            control = Some((after.record, after.accounting));
            continue;
        }
        assert_eq!(Some((after.record, after.accounting)), control);
        assert!(after.mark.is_none() && after.tail.is_none());
        assert_eq!(after.meter.token_closes, before.meter.token_closes + 2);
        assert_eq!(
            after.resources, before.resources,
            "the allocation and one close offset"
        );
        let mut host = vm.host_context();
        assert!(
            host.borrow_resource_with_key::<LuaTableResource>(
                ResourceHandle::from_raw(prefix_token).unwrap(),
                &LuaTableResource::key()
            )
            .is_err()
        );
        heap::with_heap(&mut host, |heap| {
            assert!(heap.alive(prefix) && heap.published_token(prefix).is_err());
            assert_eq!(heap.published_token(failing)?, foreign.raw());
            assert_eq!(heap.published_token(suffix)?, suffix_token);
            Ok(())
        })
        .unwrap();
    }
}

#[test]
fn scheduler_auto_parked_tail_controls_preserve_admission_and_settlement() {
    for (stopped, collection) in [
        (true, Collection::Enabled),
        (false, Collection::Disabled),
        (false, Collection::Enabled),
    ] {
        let mut code = strong_and_weak_graph();
        let allocation = code.safepoint(6, &[3]);
        code.edge(6, Value::Float(1.0), Value::Float(7.0));
        let (fuel, ip) = (
            code.call_instructions[allocation],
            code.call_ips[allocation],
        );
        let mut vm = pause_before_call(code.program(true), fuel, ip, collection);
        let weak = table_local(&mut vm, 3);
        root_graph(&mut vm, &[weak], 1);
        let _ = stage_one_budget(&mut vm, 50);
        assert!(scheduler_drained(&mut vm));
        let bound = close_bound(&mut vm);
        let _ = stage_one_budget(&mut vm, bound);
        gc_apply(&mut vm, "setstepmul", 0.0);
        gc_apply(&mut vm, if stopped { "stop" } else { "restart" }, 0.0);
        let before = step_snapshot(&mut vm);
        assert_eq!(before.tail.unwrap().phase, SavedTailPhase::Release);
        let pending = safepoint_progress(&mut vm);
        run_one_safepoint(&mut vm);
        let after = step_snapshot(&mut vm);
        let finished = !stopped && matches!(collection, Collection::Enabled);
        assert_eq!(
            after.stats.collections,
            before.stats.collections + u32::from(finished)
        );
        assert_eq!(after.frame, before.frame);
        assert!(after.mark.is_none());
        if finished {
            assert!(after.tail.is_none());
            assert!(after.record.estimate > 0);
            assert_eq!(
                after.record.threshold,
                (after.record.estimate / 100) * u64::from(after.record.pause)
            );
            assert_eq!(after.record.debt, 0);
            assert_eq!(safepoint_progress(&mut vm), 0);
        } else {
            assert_eq!(after.tail, before.tail);
            assert_eq!(after.record, before.record);
            assert_eq!(after.meter, before.meter);
            assert_eq!(safepoint_progress(&mut vm), pending + u64::from(stopped));
        }
        assert_eq!(after.meter.mark_passes, before.meter.mark_passes);
        assert_eq!(
            after.meter.ordinary_root_submissions,
            before.meter.ordinary_root_submissions
        );
        assert_eq!(
            after.meter.weak_values_cleared,
            before.meter.weak_values_cleared
        );
        stage_one_run(&mut vm);
        assert_eq!(number_value(&mut vm, 6, 1.0), Value::Float(7.0));
    }

    for overflow in [false, true] {
        let mut code = Code::default();
        for local in 0..16 {
            code.table(local);
        }
        for local in 0..15 {
            code.table_edge(local, Value::string("next"), local + 1);
        }
        // The finalizer retains table 0 and its entire strong chain.
        // All sixteen carriers pass packet validation, but only fifteen
        // leave room for the result.
        let packet: Vec<_> = (0..(15 + u8::from(overflow))).collect();
        code.safepoint(16, &packet);
        let (mut vm, _) = park_private_finalizer_tail(code);
        let before = step_snapshot(&mut vm);
        let pending = safepoint_progress(&mut vm);
        vm.set_fuel(1_000);
        let sweep_pending = HeapError::SweepPending.to_string();
        assert_host_error(
            &mut vm,
            if overflow {
                "root capacity"
            } else {
                &sweep_pending
            },
        );
        assert_eq!(step_snapshot(&mut vm), before);
        assert_eq!(safepoint_progress(&mut vm), pending);
    }
}

// ---------------------------------------------------------------------------
// Full collection over a published sweep tail: finish the parked cycle, then
// run one fresh cycle from the packet.
// ---------------------------------------------------------------------------

/// A VM paused immediately before its `collect` host call, with a parked
/// Release tail from the automatic allocation pulse over `[3, 6]`: the weak
/// owner (3), its mode (4) and table 6 are alive; the weak orphan (5) and the
/// unrooted tables 0..2 are judged dead but not released yet.
fn paused_collect_over_tail(packet: &[u8]) -> Vm {
    let mut code = strong_and_weak_graph();
    code.table(6);
    code.safepoint(7, &[3, 6]);
    code.roots(packet);
    let position = code.call_ips.len();
    code.host(COLLECT);
    code.ignore();
    let (fuel, ip) = (code.call_instructions[position], code.call_ips[position]);
    pause_before_final_call(code.program(true), fuel, ip)
}

/// The parked tail, occupancy, scheduler record and frame identity a refusal
/// must not move. The record catches a threshold/debt write and the frame
/// identity catches a root frame that was opened or left behind.
fn tail_contract(
    vm: &mut Vm,
) -> (
    Option<SavedTailState>,
    HeapStats,
    heap::SchedulerState,
    Option<heap::RootFrameId>,
) {
    let (tail, stats, record) = (saved_tail(vm), heap_stats(vm), scheduler_record(vm));
    let frame = heap::with_heap(&mut vm.host_context(), |heap| Ok(heap.current_frame()))
        .expect("frame identity");
    (tail, stats, record, frame)
}

fn saved_tail_releases(vm: &mut Vm, table: TableRef) -> bool {
    heap::with_heap(&mut vm.host_context(), |heap| {
        Ok(heap.saved_tail_releases(table))
    })
    .expect("tail membership")
}

fn packet_admitted(vm: &mut Vm, tables: &[TableRef]) -> Result<(), HeapError> {
    let mut host = vm.host_context();
    heap::collect_packet_admission(&mut host, tables)
}

fn resume_tail(vm: &mut Vm, budget: u64) -> heap::PublishedResume {
    let mut host = vm.host_context();
    heap::resume_published_sweep(&mut host, budget).expect("tail resume")
}

fn table_alive(vm: &mut Vm, table: TableRef) -> bool {
    let mut host = vm.host_context();
    heap::with_heap(&mut host, |heap| Ok(heap.alive(table))).expect("table liveness")
}

struct LateAllocationFixture {
    vm: Vm,
    first_dead: TableRef,
    orphan: TableRef,
    kept: TableRef,
    collect_packet_ip: usize,
}

fn before_ordinary_allocations(park_tail: bool) -> LateAllocationFixture {
    let mut code = strong_and_weak_graph();
    code.table(6);
    let pulse = code.safepoint(7, &[3, 6]);
    let allocation_ip = code.bytes.len();
    code.table(8);
    code.table(9);
    let collect_packet_ip = code.bytes.len();
    code.roots(&[3, 6, 7, 8]);
    code.host(COLLECT);
    code.ignore();
    let (fuel, ip) = (code.call_instructions[pulse], code.call_ips[pulse]);
    let mut vm = pause_before_final_call(code.program(true), fuel, ip);
    let first_dead = table_local(&mut vm, 0);
    let orphan = table_local(&mut vm, 5);
    let kept = table_local(&mut vm, 6);
    assert!(weak_orphan_present(&mut vm));
    if !park_tail {
        gc_apply(&mut vm, "stop", 0.0);
    }
    vm.set_fuel(2);
    assert_eq!(vm.run().expect("allocation pulse"), VmStatus::Yielded);
    assert_eq!(vm.ip(), allocation_ip, "pause before ordinary new_table");
    LateAllocationFixture {
        vm,
        first_dead,
        orphan,
        kept,
        collect_packet_ip,
    }
}

impl LateAllocationFixture {
    fn allocate(&mut self) -> (Value, TableRef, TableRef) {
        self.vm.set_fuel(4);
        assert_eq!(
            self.vm.run().expect("ordinary new_table must be admitted"),
            VmStatus::Yielded
        );
        assert_eq!(self.vm.ip(), self.collect_packet_ip);
        let value = self.vm.locals()[8].clone();
        let rooted = table_of_value(&mut self.vm, &value);
        let unrooted = table_local(&mut self.vm, 9);
        (value, rooted, unrooted)
    }

    fn collect_and_check(&mut self, value: &Value, rooted: TableRef, unrooted: TableRef) {
        let before = heap_stats(&mut self.vm).collections;
        self.vm.set_fuel(1_000);
        assert_eq!(self.vm.run().expect("fresh collect"), VmStatus::Halted);
        let stats = heap_stats(&mut self.vm);
        assert_eq!(stats.collections, before + 1);
        assert_eq!(stats.last_marked, 5);
        assert_eq!(stats.live_nodes, 5);
        assert_eq!(table_of_value(&mut self.vm, value), rooted);
        assert!(table_alive(&mut self.vm, self.kept));
        assert!(!table_alive(&mut self.vm, unrooted));
        assert!(!table_alive(&mut self.vm, self.orphan));
        assert!(!weak_orphan_present(&mut self.vm));
        let meter = heap::copy_scan_meter(&mut self.vm.host_context()).expect("clear meter");
        // The weak owner has two dead values: `a` and `orphan`. No repeat clear.
        assert_eq!(meter.weak_values_cleared, 2);
    }
}

#[test]
fn scheduler_late_allocation_survives_a_parked_tail() {
    let mut fixture = before_ordinary_allocations(true);
    let vm = &mut fixture.vm;
    let tail = saved_tail(vm).expect("published tail");
    assert_eq!(tail.phase, SavedTailPhase::Release);
    assert_eq!((tail.cursor, tail.dead_len), (0, 4));
    assert!(saved_tail_releases(vm, fixture.first_dead));
    assert!(saved_tail_releases(vm, fixture.orphan));
    assert!(!weak_orphan_present(vm));
    assert!(table_alive(vm, fixture.orphan));
    assert!(matches!(resume_tail(vm, 1), heap::PublishedResume::Paused));
    assert!(!table_alive(vm, fixture.first_dead));
    assert!(saved_tail_releases(vm, fixture.orphan));

    let (value, rooted, unrooted) = fixture.allocate();
    let vm = &mut fixture.vm;
    assert_eq!(rooted.slot(), fixture.first_dead.slot());
    assert_ne!(rooted.generation(), fixture.first_dead.generation());
    assert!(
        !saved_tail_releases(vm, fixture.first_dead),
        "the original generation stays outside the suffix after reuse"
    );
    assert!(!saved_tail_releases(vm, rooted));
    assert!(packet_admitted(vm, &[rooted]).is_ok());
    let raw = heap::with_heap(&mut vm.host_context(), |heap| heap.published_token(rooted))
        .expect("the carrier's token is bound");
    let handle = ResourceHandle::from_raw(raw).expect("valid Core handle");

    let report = heap::finish_parked_tail(&mut vm.host_context()).expect("finish old tail only");
    assert_eq!((report.marked_nodes, report.live_nodes), (4, 6));
    assert_eq!(heap_stats(vm).collections, 1);
    assert!(saved_tail(vm).is_none());
    assert_eq!(table_of_value(vm, &value), rooted);
    assert!(table_alive(vm, unrooted), "the old tail did not judge it");
    assert!(!table_alive(vm, fixture.orphan));
    assert!(
        vm.host_context()
            .borrow_resource_with_key::<LuaTableResource>(handle, &LuaTableResource::key())
            .is_ok()
    );

    fixture.collect_and_check(&value, rooted, unrooted);
}

#[test]
fn scheduler_late_allocation_does_not_advance_the_parked_cycle() {
    let mut fixture = before_ordinary_allocations(true);
    let vm = &mut fixture.vm;
    assert!(matches!(resume_tail(vm, 1), heap::PublishedResume::Paused));
    let (tail, stats, record, frame) = tail_contract(vm);
    assert_eq!(tail.expect("parked tail").cursor, 1);
    let resources = vm.host_context().resource_count();
    let progress = safepoint_progress(vm);
    let meter = heap::copy_scan_meter(&mut vm.host_context()).expect("publication meter");

    let (_, rooted, _) = fixture.allocate();
    let vm = &mut fixture.vm;
    assert_eq!(vm.host_context().resource_count(), resources + 2);
    assert_eq!(
        heap::scheduler_run_with_roots(
            &mut vm.host_context(),
            1_000,
            crate::host_owner::SchedulerRoots::Missing(&[]),
            Some(rooted),
            false,
            true
        )
        .expect("automatic scheduler decision"),
        heap::SchedulerPulse::TailPending
    );
    let (after_tail, after_stats, after_record, after_frame) = tail_contract(vm);
    assert_eq!(after_tail, tail);
    assert_eq!(after_stats.collections, stats.collections);
    assert_eq!(after_record, record);
    assert_eq!(after_frame, frame);
    assert_eq!(safepoint_progress(vm), progress);
    assert_eq!(
        heap::copy_scan_meter(&mut vm.host_context()).unwrap(),
        meter
    );
    assert!(table_alive(vm, fixture.orphan), "Release did not advance");
}

#[test]
fn scheduler_late_allocation_control_without_a_tail() {
    let mut fixture = before_ordinary_allocations(false);
    assert!(saved_tail(&mut fixture.vm).is_none());
    assert!(weak_orphan_present(&mut fixture.vm));
    let (value, rooted, unrooted) = fixture.allocate();
    assert!(saved_tail(&mut fixture.vm).is_none());
    assert!(weak_orphan_present(&mut fixture.vm));
    assert_eq!(heap_stats(&mut fixture.vm).collections, 0);
    fixture.collect_and_check(&value, rooted, unrooted);
}

/// The first safepoint publishes from [3, 6] and its own result (7). Pause
/// with that tail still parked and the second safepoint's packet staged.
fn before_safepoint_over_tail(keep_result: bool) -> (Vm, usize) {
    let mut code = strong_and_weak_graph();
    code.table(6);
    code.safepoint(7, &[3, 6]);
    let allocation = code.safepoint(8, &[3, 6, 7]);
    let collect_packet_ip = code.bytes.len();
    let roots: &[u8] = if keep_result {
        &[3, 6, 7, 8]
    } else {
        &[3, 6, 7]
    };
    code.roots(roots);
    code.host(COLLECT);
    code.ignore();
    let fuel = code.call_instructions[allocation];
    let ip = code.call_ips[allocation];
    let mut vm = pause_before_final_call(code.program(true), fuel, ip);
    let tail = saved_tail(&mut vm).expect("the first safepoint parks a tail");
    assert_eq!(tail.phase, SavedTailPhase::Release);
    assert_eq!((tail.cursor, tail.dead_len), (0, 4));
    (vm, collect_packet_ip)
}

fn allocate_at_parked_safepoint(vm: &mut Vm, collect_packet_ip: usize) -> Value {
    vm.set_fuel(2);
    assert_eq!(
        vm.run().expect("the second safepoint must admit a table"),
        VmStatus::Yielded
    );
    assert_eq!(vm.ip(), collect_packet_ip, "pause before the fresh packet");
    vm.locals()[8].clone()
}

enum LateOperand {
    Literal(Value),
    Local(u8),
}

fn late_write(code: &mut Code, owner: u8, key: LateOperand, value: LateOperand) {
    code.load(owner);
    for operand in [key, value] {
        match operand {
            LateOperand::Literal(value) => code.constant(value),
            LateOperand::Local(local) => code.load(local),
        }
    }
    code.host(EDGE);
    code.ignore();
}

fn late_write_fixture() -> (Code, usize) {
    let mut code = strong_and_weak_graph();
    code.table(6);
    code.safepoint(7, &[3, 6]);
    let allocation = code.safepoint(8, &[3, 6, 7]);
    (code, allocation)
}

fn pause_at_late_writes(code: Code, allocation: usize, first_write: usize) -> Vm {
    let (fuel, alloc_ip) = (
        code.call_instructions[allocation],
        code.call_ips[allocation],
    );
    let write_ip = code.call_ips[first_write];
    let mut vm = pause_before_final_call(code.program(true), fuel, alloc_ip);
    gc_apply(&mut vm, "stop", 0.0);
    let old = table_local(&mut vm, 0);
    assert!(saved_tail_releases(&mut vm, old));
    assert!(matches!(resume_tail(&mut vm, 1), PublishedResume::Paused));
    for _ in 0..16 {
        if vm.ip() == write_ip {
            break;
        }
        vm.set_fuel(1);
        assert_eq!(vm.run().unwrap(), VmStatus::Yielded);
    }
    assert_eq!(vm.ip(), write_ip);
    let issued = table_local(&mut vm, 8);
    assert_eq!(issued.slot(), old.slot(), "reuse the released prefix");
    assert_ne!(issued.generation(), old.generation());
    assert!(!saved_tail_releases(&mut vm, issued));
    assert!(!heap::table_marked(&vm.host_context(), issued));
    assert_eq!(saved_tail(&mut vm).unwrap().phase, SavedTailPhase::Release);
    vm
}

#[test]
fn late_table_string_key_write_survives_a_parked_tail() {
    let (mut code, allocation) = late_write_fixture();
    let first_write = code.call_ips.len();
    for (name, value) in [
        ("score", Value::Float(7.0)),
        ("score", Value::Float(11.0)),
        ("flag", Value::Bool(false)),
        ("flag", Value::Null),
    ] {
        late_write(
            &mut code,
            8,
            LateOperand::Literal(Value::string(name)),
            LateOperand::Literal(value),
        );
    }
    late_write(
        &mut code,
        8,
        LateOperand::Literal(Value::Float(2.0)),
        LateOperand::Literal(Value::string("text")),
    );

    let mut vm = pause_at_late_writes(code, allocation, first_write);
    let owner = table_local(&mut vm, 8);
    let (tail, stats, scheduler, frame) = tail_contract(&mut vm);
    let meter = heap::copy_scan_meter(&mut vm.host_context()).unwrap();
    let logical_bytes = |vm: &mut Vm| {
        heap::with_heap(&mut vm.host_context(), |heap| Ok(heap.logical_bytes())).unwrap()
    };
    let bytes = logical_bytes(&mut vm);
    vm.set_fuel(2);
    assert_eq!(vm.run().expect("insert a named number"), VmStatus::Yielded);
    let record_bytes = logical_bytes(&mut vm) - bytes - 5; // "score"
    vm.set_fuel(1_000);
    assert_eq!(
        vm.run().expect("ordinary fields on the issued late table"),
        VmStatus::Halted
    );

    let (after_tail, after, after_scheduler, after_frame) = tail_contract(&mut vm);
    assert_eq!(
        (after_tail, after_scheduler, after_frame),
        (tail, scheduler, frame)
    );
    assert_eq!(
        (after.collections, after.live_roots),
        (stats.collections, stats.live_roots)
    );
    assert_eq!(after.live_edges, stats.live_edges + 2);
    // Replacement keeps one record. Deletion drops a record before the
    // numeric insertion, so occupancy and its peak grow by only two.
    assert_eq!(after.edge_slots, stats.edge_slots + 2);
    assert_eq!(after.peak_edges, stats.peak_edges.max(after.edge_slots));
    assert!(record_bytes > 0);
    assert_eq!(logical_bytes(&mut vm) - bytes, 2 * record_bytes + 9); // "score" + "text"
    assert_eq!(
        heap::copy_scan_meter(&mut vm.host_context()).unwrap(),
        meter
    );
    assert!(!heap::table_marked(&vm.host_context(), owner));
    heap::finish_parked_tail(&mut vm.host_context()).unwrap();
    heap::with_heap(&mut vm.host_context(), |heap| {
        assert_eq!(heap.named_value(owner, "score")?, Value::Float(11.0));
        assert_eq!(heap.named_value(owner, "flag")?, Value::Null);
        assert_eq!(heap.number_value(owner, 2.0)?, Value::string("text"));
        Ok(())
    })
    .unwrap();
}

#[test]
fn late_table_table_value_and_table_key_writes_survive_a_parked_tail() {
    use LateOperand::{Literal, Local};

    for keep_owner in [true, false] {
        let (mut code, allocation) = late_write_fixture();
        code.table(9);
        code.table(10);
        let first_write = code.call_ips.len();
        late_write(&mut code, 8, Literal(Value::string("child")), Local(10));
        late_write(&mut code, 8, Literal(Value::Float(3.0)), Local(10));
        late_write(&mut code, 8, Local(9), Literal(Value::string("temporary")));
        late_write(&mut code, 8, Local(9), Local(10));
        late_write(
            &mut code,
            8,
            Literal(Value::string("child")),
            Literal(Value::Null),
        );
        late_write(
            &mut code,
            8,
            Literal(Value::Float(3.0)),
            Literal(Value::Null),
        );
        let collect_ip = code.bytes.len();
        code.roots(if keep_owner {
            &[3, 6, 7, 8]
        } else {
            &[3, 6, 7]
        });
        code.host(COLLECT);
        code.ignore();

        let mut vm = pause_at_late_writes(code, allocation, first_write);
        let (owner, key, child) = (
            table_local(&mut vm, 8),
            table_local(&mut vm, 9),
            table_local(&mut vm, 10),
        );
        let tail = saved_tail(&mut vm);
        // The first write's operands are already staged: one call and pop,
        // then five complete load/load/load/call/pop sequences.
        vm.set_fuel(27);
        assert_eq!(
            vm.run().expect("late table and table-key writes"),
            VmStatus::Yielded
        );
        assert_eq!(vm.ip(), collect_ip);
        assert_eq!(saved_tail(&mut vm), tail);
        let check_value = |vm: &mut Vm| {
            let value = heap::with_heap(&mut vm.host_context(), |heap| {
                assert_eq!(heap.named_value(owner, "child")?, Value::Null);
                assert_eq!(heap.number_value(owner, 3.0)?, Value::Null);
                heap.object_value(owner, key)
            })
            .unwrap();
            assert_eq!(table_of_value(vm, &value), child);
        };
        check_value(&mut vm);
        let report = heap::finish_parked_tail(&mut vm.host_context()).unwrap();
        assert_eq!((report.marked_nodes, report.live_nodes), (4, 7));
        for table in [owner, key, child] {
            assert!(table_alive(&mut vm, table));
        }
        check_value(&mut vm);
        vm.set_fuel(1_000);
        assert_eq!(
            vm.run().expect("fresh collection of the late graph"),
            VmStatus::Halted
        );
        let stats = heap_stats(&mut vm);
        assert_eq!(stats.collections, 2);
        assert_eq!(stats.live_edges, u32::from(keep_owner) + 1); // plus the weak owner's mode field
        for table in [owner, key, child] {
            assert_eq!(table_alive(&mut vm, table), keep_owner);
        }
        if keep_owner {
            check_value(&mut vm);
        }
    }
}

#[test]
fn late_table_writes_still_refuse_a_condemned_target() {
    use LateOperand::{Literal, Local};

    for (owner, key, value) in [
        (5, Literal(Value::string("x")), Literal(Value::Float(7.0))),
        (5, Literal(Value::string("x")), Local(8)),
        (5, Literal(Value::string("x")), Literal(Value::Null)),
        (5, Literal(Value::Float(3.0)), Local(8)),
        (
            5,
            Literal(Value::Float(3.0)),
            Literal(Value::string("text")),
        ),
        (5, Literal(Value::Float(3.0)), Literal(Value::Null)),
        (5, Local(8), Local(8)),
        (5, Local(8), Literal(Value::string("text"))),
        (5, Local(8), Literal(Value::Null)),
        (8, Literal(Value::string("x")), Local(5)),
        (8, Local(5), Local(8)),
    ] {
        let (mut code, allocation) = late_write_fixture();
        let first_write = code.call_ips.len();
        late_write(&mut code, owner, key, value);
        let mut vm = pause_at_late_writes(code, allocation, first_write);
        let condemned = table_local(&mut vm, 5);
        assert!(saved_tail_releases(&mut vm, condemned));
        let before = tail_contract(&mut vm);
        let meter = heap::copy_scan_meter(&mut vm.host_context()).unwrap();
        vm.set_fuel(1_000);
        assert_host_fault(&mut vm, "lua sweep is still pending");
        assert_eq!(tail_contract(&mut vm), before);
        assert_eq!(
            heap::copy_scan_meter(&mut vm.host_context()).unwrap(),
            meter
        );
        heap::finish_parked_tail(&mut vm.host_context()).unwrap();
        assert!(!table_alive(&mut vm, condemned));
    }

    // Keep an explicit frame open so the ordinary tail can park in Roots
    // with the late owner still live and outside the now-empty dead suffix.
    let mut code = strong_and_weak_graph();
    let allocate = code.safepoint(8, &[3]);
    let write = code.call_ips.len();
    late_write(
        &mut code,
        8,
        Literal(Value::string("x")),
        Literal(Value::Float(7.0)),
    );
    let write_ip = code.call_ips[write];
    let (fuel, alloc_ip) = (code.call_instructions[allocate], code.call_ips[allocate]);
    let mut vm = pause_before_final_call(code.program(true), fuel, alloc_ip);
    let weak = table_local(&mut vm, 3);
    root_graph(&mut vm, &[weak], 4);
    publish_release_tail(&mut vm);
    gc_apply(&mut vm, "stop", 0.0);
    advance_to_safepoint(&mut vm, write_ip);
    let owner = table_local(&mut vm, 8);
    let release = saved_tail(&mut vm).unwrap();
    assert_eq!(release.phase, SavedTailPhase::Release);
    for _ in 0..=release.dead_len {
        assert!(matches!(resume_tail(&mut vm, 1), PublishedResume::Paused));
    }
    assert_eq!(saved_tail(&mut vm).unwrap().phase, SavedTailPhase::Roots);
    assert!(table_alive(&mut vm, owner));
    assert!(!saved_tail_releases(&mut vm, owner));
    let before = tail_contract(&mut vm);
    vm.set_fuel(1_000);
    assert_host_fault(&mut vm, "lua sweep is still pending");
    assert_eq!(tail_contract(&mut vm), before);
    assert!(heap::with_heap(&mut vm.host_context(), |heap| heap.next_guest_empty(owner)).unwrap());
}

#[test]
fn late_table_number_scalar_after_an_existing_edge() {
    let (mut code, allocation) = late_write_fixture();
    let first_write = code.call_ips.len();
    named_scalar(&mut code, 8, "x", Value::Float(1.0));
    code.edge(8, Value::Float(1.0), Value::Float(3.0));

    let mut vm = pause_at_late_writes(code, allocation, first_write);
    let owner = table_local(&mut vm, 8);
    let (tail, stats, scheduler, frame) = tail_contract(&mut vm);
    let meter = heap::copy_scan_meter(&mut vm.host_context()).unwrap();
    vm.set_fuel(2);
    assert_eq!(vm.run().expect("write t.x first"), VmStatus::Yielded);
    assert_eq!(heap_stats(&mut vm).live_edges, stats.live_edges + 1);
    heap::with_heap(&mut vm.host_context(), |heap| {
        assert_eq!(heap.named_value(owner, "x")?, Value::Float(1.0));
        Ok(())
    })
    .unwrap();

    vm.set_fuel(1_000);
    assert_eq!(
        vm.run().expect("write t[1] on the nonempty late table"),
        VmStatus::Halted
    );
    assert_eq!(vm.stack().len(), 1);
    let reply = vm.stack()[0].clone();
    assert_eq!(table_of_value(&mut vm, &reply), owner);
    let (after_tail, after, after_scheduler, after_frame) = tail_contract(&mut vm);
    assert_eq!(
        (after_tail, after_scheduler, after_frame),
        (tail, scheduler, frame)
    );
    assert_eq!(
        (after.collections, after.live_roots),
        (stats.collections, stats.live_roots)
    );
    assert_eq!(after.live_edges, stats.live_edges + 2);
    assert_eq!(after.edge_slots, stats.edge_slots + 2);
    assert_eq!(
        heap::copy_scan_meter(&mut vm.host_context()).unwrap(),
        meter
    );
    assert!(!heap::table_marked(&vm.host_context(), owner));
    for finish_tail in [false, true] {
        if finish_tail {
            heap::finish_parked_tail(&mut vm.host_context()).unwrap();
        }
        heap::with_heap(&mut vm.host_context(), |heap| {
            assert_eq!(heap.named_value(owner, "x")?, Value::Float(1.0));
            assert_eq!(heap.number_value(owner, 1.0)?, Value::Float(3.0));
            Ok(())
        })
        .unwrap();
    }
}

#[test]
fn late_table_marked_receiver_keeps_the_narrow_path() {
    let mut code = strong_and_weak_graph();
    let first = code.call_ips.len();
    code.edge(0, Value::Float(1.0), Value::Float(3.0));
    code.ignore();
    let second = code.call_ips.len();
    code.edge(0, Value::Float(1.0), Value::Float(4.0));
    let (first_ip, second_ip) = (code.call_ips[first], code.call_ips[second]);
    let first_fuel = code.call_instructions[first];
    let fuel = code.call_instructions[second] - first_fuel;
    let mut vm = pause_before_final_call(code.program(true), first_fuel, first_ip);
    let owner = table_local(&mut vm, 0);
    let weak = table_local(&mut vm, 3);
    root_graph(&mut vm, &[owner, weak], 2);
    publish_release_tail(&mut vm);
    assert!(heap::table_marked(&vm.host_context(), owner));
    let tail = saved_tail(&mut vm).unwrap();
    assert_eq!(tail.phase, SavedTailPhase::Release);
    assert!(!saved_tail_releases(&mut vm, owner));

    vm.set_fuel(fuel);
    assert_eq!(
        vm.run()
            .expect("the marked empty receiver admits its first write"),
        VmStatus::Yielded
    );
    assert_eq!(vm.ip(), second_ip);
    assert_eq!(saved_tail(&mut vm), Some(tail));
    let before = tail_contract(&mut vm);
    assert_write_refused(&mut vm, "lua sweep is still pending");
    assert_eq!(tail_contract(&mut vm), before);
    heap::with_heap(&mut vm.host_context(), |heap| {
        assert_eq!(heap.number_value(owner, 1.0)?, Value::Float(3.0));
        Ok(())
    })
    .unwrap();
}

#[test]
fn late_table_table_key_delete_succeeds() {
    use LateOperand::{Literal, Local};

    let (mut code, allocation) = late_write_fixture();
    code.table(9);
    let first = code.call_ips.len();
    late_write(&mut code, 8, Local(9), Literal(Value::string("erase")));
    let delete = code.call_ips.len();
    late_write(&mut code, 8, Local(9), Literal(Value::Null));
    let delete_ip = code.call_ips[delete];
    let fuel = code.call_instructions[delete] - code.call_instructions[first];
    let mut vm = pause_at_late_writes(code, allocation, first);
    let (owner, key) = (table_local(&mut vm, 8), table_local(&mut vm, 9));
    let (tail, stats, scheduler, frame) = tail_contract(&mut vm);
    let meter = heap::copy_scan_meter(&mut vm.host_context()).unwrap();
    vm.set_fuel(fuel);
    assert_eq!(vm.run().unwrap(), VmStatus::Yielded);
    assert_eq!(vm.ip(), delete_ip);
    let inserted = heap_stats(&mut vm);
    assert_eq!(inserted.live_edges, stats.live_edges + 1);
    assert_eq!(inserted.edge_slots, stats.edge_slots + 1);
    heap::with_heap(&mut vm.host_context(), |heap| {
        assert_eq!(heap.object_value(owner, key)?, Value::string("erase"));
        Ok(())
    })
    .unwrap();

    vm.set_fuel(1_000);
    assert_eq!(
        vm.run().expect("delete a live table key with nil"),
        VmStatus::Halted
    );
    let (after_tail, after, after_scheduler, after_frame) = tail_contract(&mut vm);
    assert_eq!(
        (after_tail, after_scheduler, after_frame),
        (tail, scheduler, frame)
    );
    assert_eq!(
        (after.collections, after.live_roots),
        (stats.collections, stats.live_roots)
    );
    assert_eq!(after.live_edges, stats.live_edges);
    assert_eq!(after.edge_slots, stats.edge_slots);
    assert_eq!(
        heap::copy_scan_meter(&mut vm.host_context()).unwrap(),
        meter
    );
    for finish_tail in [false, true] {
        if finish_tail {
            heap::finish_parked_tail(&mut vm.host_context()).unwrap();
        }
        heap::with_heap(&mut vm.host_context(), |heap| {
            assert_eq!(heap.object_value(owner, key)?, Value::Null);
            assert!(heap.next_guest_empty(owner)?);
            Ok(())
        })
        .unwrap();
    }
}

#[test]
fn late_table_full_quota_with_gap_admits() {
    let mut code = strong_and_weak_graph();
    let allocation = code.safepoint(8, &[1, 3]);
    let first = code.call_ips.len();
    named_scalar(&mut code, 8, "x", Value::Float(1.0));
    let replace = code.call_ips.len();
    named_scalar(&mut code, 8, "x", Value::Float(2.0));
    let overflow = code.call_ips.len();
    named_scalar(&mut code, 8, "new", Value::Float(3.0));
    let (first_ip, replace_ip, overflow_ip) = (
        code.call_ips[first],
        code.call_ips[replace],
        code.call_ips[overflow],
    );
    let (to_replace, to_overflow) = (
        code.call_instructions[replace] - code.call_instructions[first],
        code.call_instructions[overflow] - code.call_instructions[replace],
    );
    let (fuel, alloc_ip) = (
        code.call_instructions[allocation],
        code.call_ips[allocation],
    );
    let mut vm = pause_before_final_call(code.program(true), fuel, alloc_ip);
    let (a, weak) = (table_local(&mut vm, 1), table_local(&mut vm, 3));

    // Keep filler owners rooted and reserve exactly one record for t.x.
    let mut roots = vec![a, weak];
    let limit = heap::with_heap(&mut vm.host_context(), |heap| {
        let limit = heap.limits_for_test().edges;
        let mut remaining = limit - heap.stats().edge_slots - 1;
        while remaining > 0 {
            let filler = heap.alloc()?;
            roots.push(filler);
            let take = remaining.min(1024);
            for key in 1..=take {
                heap.set_number_scalar(filler, f64::from(key), Value::Float(1.0))?;
            }
            remaining -= take;
        }
        Ok(limit)
    })
    .unwrap();
    root_graph(&mut vm, &roots, roots.len().try_into().unwrap());
    publish_release_tail(&mut vm);
    gc_apply(&mut vm, "stop", 0.0);
    advance_to_safepoint(&mut vm, first_ip);
    let owner = table_local(&mut vm, 8);
    let tail = saved_tail(&mut vm).unwrap();
    assert_eq!(tail.phase, SavedTailPhase::Release);
    assert!(!heap::table_marked(&vm.host_context(), owner));
    assert!(!saved_tail_releases(&mut vm, owner));

    vm.set_fuel(to_replace);
    assert_eq!(
        vm.run().expect("use the last free record"),
        VmStatus::Yielded
    );
    assert_eq!(vm.ip(), replace_ip);
    let full = tail_contract(&mut vm);
    assert_eq!(full.0, Some(tail));
    assert_eq!((full.1.edge_slots, full.1.live_edges), (limit, limit - 1));
    let gap = heap::utf8_edge_watch(&vm.host_context(), weak, "orphan").expect("weak cursor gap");
    heap::with_heap(&mut vm.host_context(), |heap| {
        assert_eq!(heap.named_value(weak, "orphan")?, Value::Null);
        assert_eq!(heap.named_value(owner, "x")?, Value::Float(1.0));
        Ok(())
    })
    .unwrap();
    let meter = heap::copy_scan_meter(&mut vm.host_context()).unwrap();

    vm.set_fuel(to_overflow);
    assert_eq!(
        vm.run().expect("replace t.x at full quota"),
        VmStatus::Yielded
    );
    assert_eq!(vm.ip(), overflow_ip);
    assert_eq!(tail_contract(&mut vm), full);
    assert_write_refused(&mut vm, "lua heap edge capacity");
    assert_eq!(tail_contract(&mut vm), full);
    assert_eq!(
        heap::copy_scan_meter(&mut vm.host_context()).unwrap(),
        meter
    );
    assert_eq!(
        heap::utf8_edge_watch(&vm.host_context(), weak, "orphan"),
        Some(gap)
    );
    heap::with_heap(&mut vm.host_context(), |heap| {
        assert_eq!(heap.named_value(owner, "x")?, Value::Float(2.0));
        assert_eq!(heap.named_value(owner, "new")?, Value::Null);
        Ok(())
    })
    .unwrap();
}

#[test]
fn scheduler_safepoint_table_allocation_survives_a_parked_tail() {
    for keep_result in [true, false] {
        let (mut vm, collect_packet_ip) = before_safepoint_over_tail(keep_result);
        gc_apply(&mut vm, "stop", 0.0);
        let first_dead = table_local(&mut vm, 0);
        let orphan = table_local(&mut vm, 5);
        assert!(table_alive(&mut vm, orphan));
        assert!(!weak_orphan_present(&mut vm));
        assert!(matches!(resume_tail(&mut vm, 1), PublishedResume::Paused));
        assert!(!table_alive(&mut vm, first_dead));

        let value = allocate_at_parked_safepoint(&mut vm, collect_packet_ip);
        let result = table_of_value(&mut vm, &value);
        assert!(!saved_tail_releases(&mut vm, result));
        assert_eq!(result.slot(), first_dead.slot());
        assert_ne!(result.generation(), first_dead.generation());
        let table = result;
        let raw = heap::with_heap(&mut vm.host_context(), |heap| heap.published_token(table))
            .expect("issued result has a bound token");
        let handle = ResourceHandle::from_raw(raw).expect("valid Core handle");

        let report =
            heap::finish_parked_tail(&mut vm.host_context()).expect("finish just the tail");
        assert_eq!((report.marked_nodes, report.live_nodes), (4, 5));
        assert_eq!(heap_stats(&mut vm).collections, 1);
        assert!(!table_alive(&mut vm, orphan));
        assert_eq!(table_of_value(&mut vm, &value), table);
        assert!(
            vm.host_context()
                .borrow_resource_with_key::<LuaTableResource>(handle, &LuaTableResource::key())
                .is_ok()
        );

        vm.set_fuel(1_000);
        assert_eq!(
            vm.run().expect("collect from the fresh packet"),
            VmStatus::Halted
        );
        assert_eq!(heap_stats(&mut vm).collections, 2);
        assert_eq!(table_alive(&mut vm, table), keep_result);
        if keep_result {
            assert_eq!(table_of_value(&mut vm, &value), table);
        }
        assert!(!weak_orphan_present(&mut vm));
        let meter = heap::copy_scan_meter(&mut vm.host_context()).expect("weak clear meter");
        assert_eq!(
            meter.weak_values_cleared, 2,
            "only `a` and `orphan` cleared"
        );
    }
}

#[test]
fn scheduler_late_table_first_write_survives_and_settles_next_cycle() {
    for keep_result in [true, false] {
        let (mut vm, collect_packet_ip) = before_safepoint_over_tail(keep_result);
        gc_apply(&mut vm, "stop", 0.0);
        let tail = saved_tail(&mut vm).expect("parked Release tail");
        let carrier = allocate_at_parked_safepoint(&mut vm, collect_packet_ip);
        let table = table_of_value(&mut vm, &carrier);
        assert!(!heap::table_marked(&vm.host_context(), table));
        assert!(!saved_tail_releases(&mut vm, table));

        let before = heap_stats(&mut vm);
        let token = heap::with_heap(&mut vm.host_context(), |heap| {
            assert_eq!(heap.number_value(table, 1.0)?, Value::Null);
            heap.set_first_published_number_scalar(table, 1.0, Value::Float(7.0))?;
            assert_eq!(heap.number_value(table, 1.0)?, Value::Float(7.0));
            heap.published_token(table)
        })
        .expect("first numeric write on an unmarked late table");
        let token = ResourceHandle::from_raw(token).expect("valid table token");
        assert_eq!(saved_tail(&mut vm), Some(tail));
        assert!(!heap::table_marked(&vm.host_context(), table));
        let after = heap_stats(&mut vm);
        assert_eq!(after.collections, before.collections);
        assert_eq!(after.live_roots, before.live_roots);
        assert_eq!(after.live_edges, before.live_edges + 1);

        let report =
            heap::finish_parked_tail(&mut vm.host_context()).expect("finish only the tail");
        assert_eq!((report.marked_nodes, report.live_nodes), (4, 5));
        assert_eq!(saved_tail(&mut vm), None);
        assert_eq!(table_of_value(&mut vm, &carrier), table);
        let read_entry = |vm: &mut Vm| {
            heap::with_heap(&mut vm.host_context(), |heap| heap.number_value(table, 1.0))
                .expect("read the late table")
        };
        assert_eq!(read_entry(&mut vm), Value::Float(7.0));
        let after_tail = heap_stats(&mut vm);
        assert_eq!(after_tail.collections, before.collections + 1);

        // The unrooted arm enters Owners with a live edge on a dead owner.
        // Release checks that Owners already cleared that owner's chain.
        vm.clear_fuel();
        assert_eq!(vm.run().expect("fresh collection"), VmStatus::Halted);
        let after_fresh = heap_stats(&mut vm);
        assert_eq!(after_fresh.collections, after_tail.collections + 1);
        assert_eq!(after_fresh.live_nodes, if keep_result { 5 } else { 4 });
        assert_eq!(
            after_fresh.live_edges,
            after_tail.live_edges - u32::from(!keep_result)
        );
        assert_eq!(table_alive(&mut vm, table), keep_result);
        assert_eq!(
            vm.host_context()
                .borrow_resource_with_key::<LuaTableResource>(token, &LuaTableResource::key())
                .is_ok(),
            keep_result
        );
        if keep_result {
            assert_eq!(table_of_value(&mut vm, &carrier), table);
            assert_eq!(read_entry(&mut vm), Value::Float(7.0));
        }
    }
}

#[test]
fn scheduler_safepoint_tail_admission_does_not_mark_or_root() {
    let mut code = strong_and_weak_graph();
    code.table(6);
    code.safepoint(7, &[3, 6]);
    let allocations: Vec<_> = (8..16).map(|dest| code.safepoint(dest, &[3])).collect();
    let fuel = code.call_instructions[allocations[0]];
    let ips: Vec<_> = allocations
        .iter()
        .map(|&call| code.call_ips[call])
        .collect();
    let mut vm = pause_before_final_call(code.program(true), fuel, ips[0]);

    // Set the threshold above the live total once, then let sealed allocations
    // cross it. No further option, explicit step, or collect advances the tail.
    gc_apply(&mut vm, "setpause", 130.0);
    gc_apply(&mut vm, "restart", -1.0);
    gc_apply(&mut vm, "setstepmul", 0.0);
    let (tail, stats, record, frame) = tail_contract(&mut vm);
    assert_eq!(
        tail.expect("the first safepoint publishes").phase,
        SavedTailPhase::Release
    );
    let orphan = table_local(&mut vm, 5);
    let progress = safepoint_progress(&mut vm);
    let meter = heap::copy_scan_meter(&mut vm.host_context()).unwrap();
    let total = |vm: &mut Vm| {
        heap::with_heap(&mut vm.host_context(), |heap| Ok(heap.logical_bytes())).unwrap()
    };
    let mut slot_bytes = None;
    for (i, ip) in ips.into_iter().enumerate() {
        advance_to_safepoint(&mut vm, ip);
        let before = total(&mut vm);
        assert!(
            before < record.threshold,
            "only allocation growth makes the pulse due"
        );
        run_one_safepoint(&mut vm);
        let value = vm.stack().last().expect("issued allocation result").clone();
        let table = table_of_value(&mut vm, &value);
        assert_eq!(
            table.slot(),
            stats.node_slots + u32::try_from(i).unwrap(),
            "allocate before Release"
        );
        assert!(!heap::table_marked(&vm.host_context(), table));
        assert_eq!(heap::saved_mark_query(&vm.host_context()), None);
        let (after_tail, after_stats, after_record, after_frame) = tail_contract(&mut vm);
        assert_eq!(after_frame, frame);
        assert_eq!(after_stats.live_roots, stats.live_roots);
        let after_meter = heap::copy_scan_meter(&mut vm.host_context()).unwrap();
        assert_eq!(after_meter.mark_passes, meter.mark_passes);
        assert_eq!(
            after_meter.parked_root_batch_accepts,
            meter.parked_root_batch_accepts
        );
        assert_eq!(after_meter.weak_values_cleared, meter.weak_values_cleared);
        if slot_bytes.is_some_and(|bytes| before + bytes >= record.threshold) {
            assert_eq!(
                after_tail, None,
                "crossing the threshold finishes the old tail"
            );
            assert_eq!(after_stats.collections, stats.collections + 1);
            assert_eq!(after_stats.last_marked, 4, "only the old cycle's marks");
            assert_eq!(after_record.debt, 0);
            assert_eq!(safepoint_progress(&mut vm), 0);
            assert!(!table_alive(&mut vm, orphan));
            return;
        }
        let after = total(&mut vm);
        assert!(after < record.threshold, "admission starts below threshold");
        let bytes = after - before;
        assert!(bytes > 0);
        assert_eq!(*slot_bytes.get_or_insert(bytes), bytes);
        assert_eq!(
            after_tail, tail,
            "below threshold, the cursor does not move"
        );
        assert_eq!(after_record, record);
        assert_eq!(after_stats.collections, stats.collections);
        assert_eq!(after_stats.last_marked, stats.last_marked);
        assert_eq!(
            safepoint_progress(&mut vm),
            progress + u64::try_from(i + 1).unwrap()
        );
        assert!(table_alive(&mut vm, orphan));
    }
    panic!("allocation growth did not reach the scheduler threshold");
}

#[test]
fn scheduler_late_allocation_rolls_back_a_full_resource_table() {
    let mut fixture = before_ordinary_allocations(true);
    let vm = &mut fixture.vm;
    assert!(matches!(resume_tail(vm, 1), PublishedResume::Paused));
    let slot = fixture.first_dead.slot();
    let generation = fixture.first_dead.generation() + 1;
    let quota = vm::resource::handle::DEFAULT_MAX_RESOURCES;
    fill_resource_table(&mut vm.host_context(), quota);
    let rollback_state = |vm: &mut Vm| {
        heap::with_heap(&mut vm.host_context(), |heap| {
            Ok(heap.late_rollback_state(slot))
        })
        .expect("late reservation state")
    };
    let (before_slot, before_free, before_late) = rollback_state(vm);
    assert_eq!(before_slot, (true, generation, false, false));
    assert_eq!(before_free, Some(slot), "new_table will reuse this slot");
    let before = tail_contract(vm);
    let progress = safepoint_progress(vm);
    let dest = vm.locals()[8].clone();
    let stack = vm.stack().to_vec();

    vm.set_fuel(1_000);
    assert_host_error(vm, "resource_limit_exceeded");

    let (after_slot, after_free, after_late) = rollback_state(vm);
    assert_eq!(
        after_slot,
        (true, generation + 1, false, false),
        "rollback frees the reservation, advances its generation and drops carrier and token"
    );
    assert_eq!(
        after_free, before_free,
        "rollback restores the free-list top"
    );
    assert_eq!(
        after_late, before_late,
        "a failed registration commits no late node"
    );
    assert_eq!(vm.host_context().resource_count(), quota);
    assert_eq!(tail_contract(vm), before);
    assert_eq!(safepoint_progress(vm), progress);
    assert_eq!(vm.locals()[8], dest);
    assert_eq!(vm.stack(), stack.as_slice());
    assert!(saved_tail_releases(vm, fixture.orphan));
}

#[test]
fn scheduler_late_allocation_inside_a_parked_collect() {
    let mut fixture = before_ordinary_allocations(true);
    assert!(matches!(
        resume_tail(&mut fixture.vm, 1),
        PublishedResume::Paused
    ));
    let (value, rooted, unrooted) = fixture.allocate();
    let vm = &mut fixture.vm;
    let (tail, stats, _, frame) = tail_contract(vm);
    assert_eq!(
        tail.expect("collect starts over the original tail").cursor,
        1
    );
    assert_eq!(rooted.slot(), fixture.first_dead.slot());
    assert_ne!(rooted.generation(), fixture.first_dead.generation());
    assert!(saved_tail_releases(vm, fixture.orphan));
    assert!(table_alive(vm, fixture.orphan));
    assert!(table_alive(vm, unrooted));
    let meter = heap::copy_scan_meter(&mut vm.host_context()).expect("meter before collect");
    assert_eq!(meter.weak_values_cleared, 2);
    let token = |vm: &mut Vm, table| {
        let raw = heap::with_heap(&mut vm.host_context(), |heap| heap.published_token(table))
            .expect("issued table token");
        ResourceHandle::from_raw(raw).expect("valid Core handle")
    };
    let rooted_token = token(vm, rooted);
    let unrooted_token = token(vm, unrooted);

    // Resume the same VM into one production Collect, with the rooted late
    // carrier in its packet and the other late carrier only in a VM local.
    vm.set_fuel(1_000);
    assert_eq!(
        vm.run().expect("collect with the late root"),
        VmStatus::Halted
    );

    let (after_tail, after_stats, _, after_frame) = tail_contract(vm);
    assert_eq!(after_stats.collections, stats.collections + 2);
    assert_eq!((after_stats.last_marked, after_stats.live_nodes), (5, 5));
    assert_eq!(after_tail, None);
    assert_eq!(after_frame, frame);
    assert_eq!(table_of_value(vm, &value), rooted);
    assert_eq!(token(vm, rooted), rooted_token);
    assert!(table_alive(vm, fixture.kept));
    assert!(!table_alive(vm, unrooted));
    assert!(!table_alive(vm, fixture.orphan));
    assert!(!weak_orphan_present(vm));
    let mut host = vm.host_context();
    let after_meter = heap::copy_scan_meter(&mut host).expect("meter after collect");
    assert_eq!(after_meter.mark_passes, meter.mark_passes + 1);
    assert_eq!(after_meter.weak_values_cleared, meter.weak_values_cleared);
    let key = LuaTableResource::key();
    assert!(
        host.borrow_resource_with_key::<LuaTableResource>(rooted_token, &key)
            .is_ok()
    );
    assert!(
        host.borrow_resource_with_key::<LuaTableResource>(unrooted_token, &key)
            .is_err()
    );
}

/// Pause at the real Collect import after a short, bound step. The late
/// graph was issued after that step and is reachable only via this packet.
fn paused_collect_over_mark(packet: &[u8]) -> Vm {
    let mut code = Code::default();
    for local in 0..16u8 {
        code.table(local);
    }
    for local in 0..15u8 {
        code.table_edge(local, Value::string("next"), local + 1);
    }
    let step = code.step(Value::Float(0.0), &[0]);
    code.ignore();
    for local in 16..19u8 {
        code.table(local);
    }
    code.table_edge(16, Value::string("child"), 17);
    code.roots(packet);
    let collect = code.call_ips.len();
    code.host(COLLECT);
    code.ignore();
    let collect_ip = code.call_ips[collect];
    let (step_fuel, step_ip) = (code.call_instructions[step], code.call_ips[step]);
    let mut vm = pause_before_final_call(code.program(true), step_fuel, step_ip);
    gc_apply(&mut vm, "setstepmul", 2.0);
    let head = table_local(&mut vm, 0);
    root_graph(&mut vm, &[head], 1);
    advance_to_fuel_ip(&mut vm, collect_ip);
    let state = step_snapshot(&mut vm);
    let mark = state.mark.expect("the bound step parks a mark");
    assert_eq!(mark.phase, "gray", "the root write barrier is open");
    assert!(mark.pending && state.meter.ordinary_root_submissions == 1);
    assert_eq!(state.tail, None);
    assert_eq!(state.stats.collections, 0);
    assert_eq!(state.stats.root_slots, 1);
    vm
}

#[test]
fn scheduler_full_collect_installs_packet_only_for_the_fresh_round() {
    let mut vm = paused_collect_over_mark(&[16]);
    let root = table_local(&mut vm, 16);
    let child = table_local(&mut vm, 17);
    let orphan = table_local(&mut vm, 18);
    let before = step_snapshot(&mut vm);

    vm.set_fuel(1_000);
    assert_eq!(
        vm.run().expect("the real Collect succeeds"),
        VmStatus::Halted
    );

    let after = step_snapshot(&mut vm);
    assert_eq!(after.stats.collections, before.stats.collections + 1);
    assert_eq!(after.meter.mark_passes, before.meter.mark_passes + 1);
    assert_eq!(after.mark, None);
    assert_eq!(after.tail, None);
    assert!(!after.accounting.1);
    assert_eq!(after.frame, before.frame);
    assert_eq!(after.stats.root_slots, before.stats.root_slots);
    assert_eq!(table_local(&mut vm, 16), root);
    let retained_child = named_value(&mut vm, 16, "child");
    assert_eq!(table_of_value(&mut vm, &retained_child), child);
    assert!(!table_alive(&mut vm, orphan));
    assert_eq!(after.resources + 1, before.resources);
    assert_eq!(
        after.meter.parked_root_writes, before.meter.parked_root_writes,
        "the Collect packet must not write roots into the abandoned mark"
    );
}

#[test]
fn scheduler_full_collect_bad_packet_keeps_the_saved_mark() {
    for (packet, full, error) in [
        (&[16, 16][..], false, "duplicate root in collection"),
        (&[16][..], true, "root capacity"),
    ] {
        let mut vm = paused_collect_over_mark(packet);
        if full {
            // Fill the remaining quota after Step has admitted its own packet.
            heap::with_heap(&mut vm.host_context(), |heap| {
                heap.enter_roots(crate::host_owner::ROOT_LIMIT - 1)
            })
            .expect("reserve the remaining root slots before Collect");
        }
        let tables = [16, 17, 18].map(|local| table_local(&mut vm, local));
        let before = step_snapshot(&mut vm);
        let gray = |vm: &mut Vm| {
            heap::with_heap(&mut vm.host_context(), |heap| {
                Ok(heap.saved_mark_gray_snapshot())
            })
            .expect("saved Gray queue")
        };
        let queue = gray(&mut vm);

        vm.set_fuel(1_000);
        assert_host_error(&mut vm, error);

        assert_eq!(step_snapshot(&mut vm), before, "refusal for {error}");
        assert_eq!(gray(&mut vm), queue);
        assert_eq!(
            [16, 17, 18].map(|local| table_local(&mut vm, local)),
            tables
        );
    }
}

#[test]
fn scheduler_collect_finishes_a_parked_tail_then_runs_fresh() {
    // The parked cycle marks [3, 6, 7]; 7 (the pulse's own result) is a late
    // table allocated after publication. The fresh packet keeps [3, 6].
    let mut code = strong_and_weak_graph();
    code.table(6);
    code.table(7);
    code.safepoint(8, &[3, 6, 7]);
    code.roots(&[3, 6]);
    let position = code.call_ips.len();
    code.host(COLLECT);
    code.ignore();
    let (fuel, ip) = (code.call_instructions[position], code.call_ips[position]);
    let mut vm = pause_before_final_call(code.program(true), fuel, ip);

    let tail = saved_tail(&mut vm).expect("the allocation pulse parks a Release tail");
    assert_eq!(tail.phase, SavedTailPhase::Release, "{tail:?}");
    assert!(
        tail.dead_len > 0,
        "the parked cycle judged a slot dead: {tail:?}"
    );
    assert_eq!(tail.cursor, 0, "publication stops before Release: {tail:?}");
    assert!(
        !weak_orphan_present(&mut vm),
        "the parked cycle published its weak clear"
    );
    let before = heap_stats(&mut vm);
    assert_eq!(
        before.collections, 0,
        "publication reports no completion: {before:?}"
    );
    let before_meter = {
        let mut host = vm.host_context();
        heap::copy_scan_meter(&mut host).expect("meter before the collect")
    };
    let orphan = table_local(&mut vm, 5);
    let kept = table_local(&mut vm, 6);
    let dropped = table_local(&mut vm, 7);
    assert!(
        table_alive(&mut vm, orphan),
        "the orphan slot is still physical"
    );
    assert!(
        table_alive(&mut vm, dropped),
        "7 was live when the tail parked"
    );

    vm.set_fuel(100_000);
    assert_eq!(
        vm.run().expect("the collect finishes both phases"),
        VmStatus::Halted
    );

    let after = heap_stats(&mut vm);
    assert_eq!(
        after.collections,
        before.collections + 2,
        "the tail and the fresh cycle each report one completion: {before:?} -> {after:?}"
    );
    assert!(
        saved_tail(&mut vm).is_none(),
        "the call returns with no tail: {after:?}"
    );
    assert_eq!(
        heap::saved_mark_query(&vm.host_context()),
        None,
        "the call returns with no saved mark"
    );
    assert_eq!(step_snapshot(&mut vm).accounting, (0, false));
    assert!(
        !weak_orphan_present(&mut vm),
        "the parked cycle's weak clear appears exactly once and stays"
    );
    assert!(!table_alive(&mut vm, orphan), "the old slot is released");
    assert!(table_alive(&mut vm, kept), "the packet-kept table survives");
    assert!(
        !table_alive(&mut vm, dropped),
        "an object alive when the tail parked but unrooted now is freed"
    );
    let delta = {
        let mut host = vm.host_context();
        heap::take_scan_meter(&mut host).expect("meter after the collect")
    };
    assert_eq!(
        delta.mark_passes,
        before_meter.mark_passes + 1,
        "the fresh cycle runs exactly one new mark pass"
    );
    let record = scheduler_record(&mut vm);
    assert_eq!(
        record.debt, 0,
        "the fresh cycle settles the debt: {record:?}"
    );
    assert_ne!(record.threshold, 0, "the fresh cycle settles a threshold");
    assert_ne!(
        record.threshold,
        heap::LJ_MAX_MEM,
        "the scheduler stays running: {record:?}"
    );

    // --- a close failure in the fresh cycle keeps only the tail's +1 -------
    // Tables 6 and 7 are alive in the parked cycle (their packet roots them)
    // but not in the fresh packet. 7's typed token is replaced with a foreign
    // resource before the pulse, so 6 is the already-closed prefix and 7 is
    // the failing token: the fresh close fails after the tail completed.
    let mut code = strong_and_weak_graph();
    code.table(6);
    code.table(7);
    code.safepoint(8, &[3, 6, 7]);
    code.roots(&[3]);
    let position = code.call_ips.len();
    code.host(COLLECT);
    code.ignore();
    let safepoint_position = position - 3; // roots push, array new and the pulse precede
    let (fuel, ip) = (
        code.call_instructions[safepoint_position],
        code.call_ips[safepoint_position],
    );
    let mut failed = pause_before_final_call(code.clone().program(true), fuel, ip);
    let prefix = table_local(&mut failed, 6);
    let corrupted = table_local(&mut failed, 7);
    {
        let mut host = failed.host_context();
        let foreign = host
            .push_resource(QuotaFill)
            .expect("a foreign typed resource");
        let raw = foreign.handle().raw();
        heap::with_heap(&mut host, |heap| {
            heap.unbind_token(corrupted)?;
            heap.bind_token(corrupted, raw)
        })
        .expect("a bare table with a foreign token");
    }
    let prefix_raw = heap::with_heap(&mut failed.host_context(), |heap| {
        Ok(heap.published_token(prefix))
    })
    .expect("the prefix token before the call")
    .expect("the prefix slot is live");
    let error = {
        failed.set_fuel(100_000);
        failed
            .run()
            .expect_err("the fresh close of a foreign token must fail")
    };
    assert!(
        matches!(&error, VmError::HostError(_)),
        "the fresh close failure is a host error, got {error:?}"
    );
    let broken = heap_stats(&mut failed);
    assert_eq!(
        broken.collections, 1,
        "the completed tail keeps its +1 and the failed fresh cycle reports none: {broken:?}"
    );
    assert!(
        saved_tail(&mut failed).is_none(),
        "the completed tail is not restored after the fresh failure"
    );
    assert!(
        !weak_orphan_present(&mut failed),
        "the completed tail's weak effects stay published"
    );
    // The resource closed before the failing token stays closed: 6's binding
    // is gone, 7's foreign binding is still there.
    let prefix_token = heap::with_heap(&mut failed.host_context(), |heap| {
        Ok(heap.published_token(prefix))
    })
    .expect("prefix slot is live");
    assert!(
        prefix_token.is_err(),
        "a resource already closed before the failure stays closed"
    );
    // The Core typed token itself is retired, not merely unbound from the
    // slot: the same `LuaTableResource` handle can no longer be borrowed.
    let prefix_handle = ResourceHandle::from_raw(prefix_raw).expect("the prefix token handle");
    let prefix_core = {
        let host = failed.host_context();
        host.borrow_resource_with_key::<LuaTableResource>(prefix_handle, &LuaTableResource::key())
            .is_err()
    };
    assert!(
        prefix_core,
        "the prefix's Core typed resource is closed before the failing close"
    );
    let bound = heap::with_heap(&mut failed.host_context(), |heap| {
        Ok(heap.published_token(corrupted))
    })
    .expect("failing slot is live");
    assert!(
        bound.is_ok(),
        "the failed token keeps its binding so a retry still re-marks"
    );
    assert!(
        table_alive(&mut failed, corrupted),
        "the failed close keeps the failing table physical"
    );
    // The temporary packet frame exited on the failure.
    let frame = heap::with_heap(&mut failed.host_context(), |heap| Ok(heap.current_frame()))
        .expect("frame identity after the failure");
    assert_eq!(
        frame, None,
        "the temporary root frame exits when the fresh close faults"
    );
    // A retry of the fresh cycle marks again from the frames that exist now.
    {
        let mut host = failed.host_context();
        let _residue = heap::take_scan_meter(&mut host).expect("meter before the retry");
    }
    let retried = heap::collect_fresh(&mut failed.host_context())
        .expect_err("the retry meets the same foreign token");
    assert!(
        matches!(&retried, HeapError::Scope(_)),
        "the retry reaches the close again, got {retried:?}"
    );
    let after_retry = {
        let mut host = failed.host_context();
        heap::take_scan_meter(&mut host).expect("meter after the retry")
    };
    assert_eq!(
        after_retry.mark_passes, 1,
        "the retry runs exactly one fresh mark pass"
    );
    // The record equals a standalone tail resume of the same fixture: the
    // phase-2 settlement is complete and untouched by the failed fresh cycle.
    let (collect_fuel, collect_ip) = (code.call_instructions[position], code.call_ips[position]);
    let mut control = pause_before_final_call(code.program(true), collect_fuel, collect_ip);
    heap::finish_parked_tail(&mut control.host_context()).expect("resume the tail alone");
    let control_stats = heap_stats(&mut control);
    assert_eq!(
        control_stats.collections, 1,
        "the standalone resume records exactly the parked completion: {control_stats:?}"
    );
    let control_record = scheduler_record(&mut control);
    let broken_record = scheduler_record(&mut failed);
    assert_eq!(
        step_snapshot(&mut failed).accounting,
        step_snapshot(&mut control).accounting
    );
    assert_eq!(
        broken_record, control_record,
        "the failed call restores the full phase-2 record: {broken_record:?} != {control_record:?}"
    );
    assert_eq!(
        broken_record.debt, 0,
        "the completed tail's settled debt survives: {broken_record:?}"
    );
    assert_ne!(
        broken_record.threshold,
        heap::LJ_MAX_MEM,
        "the settled record is not overwritten by an entry snapshot: {broken_record:?}"
    );
}

#[test]
fn scheduler_collect_over_a_tail_keeps_the_packet_contract() {
    // --- duplicate identity: refused before the tail is touched ------------
    let mut duplicate = paused_collect_over_tail(&[3, 3]);
    let before = tail_contract(&mut duplicate);
    assert!(
        before.0.is_some(),
        "the fixture parks a Release tail: {:?}",
        before.0
    );
    duplicate.set_fuel(1_000);
    assert_host_error(&mut duplicate, "duplicate root in collection");
    assert_eq!(
        tail_contract(&mut duplicate),
        before,
        "the duplicate refusal leaves the tail, record, frame and occupancy untouched"
    );

    // --- runtime over-width: refused before the tail is touched ------------
    let mut wide = Code::default();
    for local in 0..18u8 {
        wide.table(local);
    }
    named_scalar(&mut wide, 1, "__mode", Value::string("v"));
    attach_metatable(&mut wide, 0, 1);
    wide.table_edge(0, Value::Float(1.0), 2);
    let wide_packet: Vec<u8> = [0u8, 1].into_iter().chain(3u8..=15).collect();
    wide.safepoint(17, &wide_packet);
    wide.roots(&(0..=16).collect::<Vec<_>>());
    let position = wide.call_ips.len();
    wide.host(COLLECT);
    wide.ignore();
    let (fuel, ip) = (wide.call_instructions[position], wide.call_ips[position]);
    let mut oversized = pause_before_final_call(wide.program(true), fuel, ip);
    let before = tail_contract(&mut oversized);
    assert!(
        before.0.is_some(),
        "the wide fixture parks a Release tail before the collect: {:?}",
        before.0
    );
    oversized.set_fuel(1_000);
    assert_host_error(&mut oversized, "collection root limit");
    assert_eq!(
        tail_contract(&mut oversized),
        before,
        "the width refusal leaves the tail, record, frame and occupancy untouched"
    );

    // --- a table the parked tail will release is stale before any write ----
    // The weak orphan (5) is still issued but already judged dead by the
    // parked cycle. It must be refused as a stale handle before the tail
    // resumes, not after Release made it unreadable.
    let mut doomed = paused_collect_over_tail(&[5]);
    let doomed_table = table_local(&mut doomed, 5);
    let before = tail_contract(&mut doomed);
    let tail = before.0.expect("the fixture parks a Release tail");
    assert_eq!(tail.phase, SavedTailPhase::Release);
    assert!(
        saved_tail_releases(&mut doomed, doomed_table),
        "the parked cycle's unreleased suffix condemns this exact generation"
    );
    assert!(
        table_alive(&mut doomed, doomed_table),
        "the doomed table is still an issued handle"
    );
    doomed.set_fuel(1_000);
    assert_host_error(&mut doomed, "stale lua table handle");
    assert_eq!(
        tail_contract(&mut doomed),
        before,
        "the stale refusal leaves the tail, record, frame and occupancy untouched"
    );

    // --- control: an already released slot is stale through identity -------
    // After four releases the dead suffix is empty for the old table, so the
    // tail does not claim it any more; the ordinary issued-handle check is
    // what refuses it, and nothing moves.
    let mut released = paused_collect_over_tail(&[5]);
    let old = table_local(&mut released, 5);
    assert!(
        saved_tail_releases(&mut released, old),
        "the table is condemned before Release reaches it"
    );
    assert!(
        matches!(resume_tail(&mut released, 4), heap::PublishedResume::Paused),
        "four releases exhaust the Release dead list"
    );
    assert!(
        !table_alive(&mut released, old),
        "the old generation is released"
    );
    assert!(
        !saved_tail_releases(&mut released, old),
        "a released slot is no longer in the unreleased dead suffix"
    );
    let before = tail_contract(&mut released);
    assert!(
        before.0.is_some(),
        "the partially resumed tail stays parked"
    );
    released.set_fuel(1_000);
    assert_host_error(&mut released, "collection requires a live table root");
    assert_eq!(
        tail_contract(&mut released),
        before,
        "the released-handle refusal leaves the parked tail untouched"
    );

    // --- control: a table allocated after publication is not condemned -----
    let mut late_vm = paused_collect_over_tail(&[]);
    let (tail_before, stats_before, record_before, frame_before) = tail_contract(&mut late_vm);
    let (late, _handle) =
        heap::publish_late(&mut late_vm.host_context()).expect("a late unmarked table");
    assert_eq!(
        late.slot(),
        stats_before.node_slots,
        "the late table grows past the parked slots"
    );
    assert!(
        !saved_tail_releases(&mut late_vm, late),
        "a table allocated after publication is unmarked but not condemned"
    );
    assert!(
        packet_admitted(&mut late_vm, &[late]).is_ok(),
        "the late table is admitted as a root packet entry"
    );
    let (tail_after, _stats_after, record_after, frame_after) = tail_contract(&mut late_vm);
    assert_eq!(
        (tail_after, record_after, frame_after),
        (tail_before, record_before, frame_before),
        "the late allocation itself moves no tail, record or frame"
    );

    // --- control: a reused slot has a new generation, not the old identity --
    let mut reused_vm = paused_collect_over_tail(&[]);
    let dead: Vec<TableRef> = [0usize, 1, 2, 5]
        .into_iter()
        .map(|local| table_local(&mut reused_vm, local))
        .collect();
    assert!(
        matches!(
            resume_tail(&mut reused_vm, 4),
            heap::PublishedResume::Paused
        ),
        "the four dead slots are released"
    );
    for table in &dead {
        assert!(
            !table_alive(&mut reused_vm, *table),
            "all four are released"
        );
        assert!(
            !saved_tail_releases(&mut reused_vm, *table),
            "a released generation is out of the suffix"
        );
    }
    let (late, _handle) =
        heap::publish_late(&mut reused_vm.host_context()).expect("a reused late table");
    let old = dead
        .iter()
        .find(|table| table.slot() == late.slot())
        .expect("the late table reuses a released slot");
    assert_ne!(
        late.generation(),
        old.generation(),
        "the reused slot carries a new generation"
    );
    assert!(
        !saved_tail_releases(&mut reused_vm, late),
        "a reused slot is not mistaken for the judged-dead original"
    );
    assert!(
        packet_admitted(&mut reused_vm, &[late]).is_ok(),
        "the reused generation is admitted as a root packet entry"
    );

    // --- control: a reused slot while the tail is parked in Roots ----------
    // Release reaches the end of the dead list and the shared machine moves to
    // Roots, which restarts the cursor at zero for the root scan. The dead
    // suffix must stay empty in that phase: a late table on one of the
    // released slots passes `slot_matches` with its new generation, so only
    // the phase gate keeps it out of the preflight.
    let mut code = strong_and_weak_graph();
    code.edge(0, Value::Float(1.0), Value::Float(7.0));
    let (mut roots_vm, _tail, _stats) = paused_release_tail(code, &[0], 1);
    let roots_dead: Vec<TableRef> = [1usize, 2, 3, 4, 5]
        .into_iter()
        .map(|local| table_local(&mut roots_vm, local))
        .collect();
    assert!(
        roots_dead
            .iter()
            .all(|table| saved_tail_releases(&mut roots_vm, *table)),
        "every unrooted table is in the Release suffix: state {:?}",
        saved_tail(&mut roots_vm)
    );
    let mut roots_state = None;
    for _ in 0..16 {
        {
            let mut host = roots_vm.host_context();
            match heap::resume_published_sweep(&mut host, 1).expect("one-unit pulse") {
                heap::PublishedResume::Paused => {}
                heap::PublishedResume::Completed(_) => break,
            }
        }
        let state = saved_tail(&mut roots_vm).expect("the tail stays saved");
        if state.phase == SavedTailPhase::Roots {
            roots_state = Some(state);
            break;
        }
    }
    let roots_state = roots_state.expect("one-unit pulses park the tail in Roots");
    assert_eq!(
        roots_state.dead_len,
        roots_dead.len(),
        "the Roots tail still records its dead list"
    );
    assert!(
        roots_state.cursor < roots_state.dead_len,
        "the restarted root cursor is inside the dead list, {roots_state:?}"
    );
    let roots_carrier =
        heap::publish_guest(&mut roots_vm.host_context()).expect("a reused Roots table");
    let roots_late = table_of_value(&mut roots_vm, &roots_carrier);
    let roots_old_index = roots_dead
        .iter()
        .position(|table| table.slot() == roots_late.slot())
        .expect("the late table reuses a released slot");
    assert!(
        roots_old_index >= roots_state.cursor,
        "the reused slot sits in the suffix a Roots cursor would slice"
    );
    assert_ne!(
        roots_late.generation(),
        roots_dead[roots_old_index].generation(),
        "the reused slot carries a new generation while the tail is in Roots"
    );
    assert!(
        !saved_tail_releases(&mut roots_vm, roots_dead[roots_old_index]),
        "the restarted cursor also excludes the original generation"
    );
    assert!(
        !saved_tail_releases(&mut roots_vm, roots_late),
        "the Roots dead-list restart does not resurrect the released suffix"
    );
    assert!(
        packet_admitted(&mut roots_vm, &[roots_late]).is_ok(),
        "the new generation passes the preflight while the tail scans roots"
    );
    assert!(matches!(
        resume_tail(&mut roots_vm, u64::MAX),
        PublishedResume::Completed(_)
    ));
    assert_eq!(table_of_value(&mut roots_vm, &roots_carrier), roots_late);
    assert!(!table_alive(&mut roots_vm, roots_dead[roots_old_index]));
}

#[test]
fn scheduler_collect_preflight_refuses_a_condemned_root() {
    // --- a packet entry both condemned and over capacity: stale first ------
    // The stopped tail has judged table 3 dead, and a nine-entry packet over
    // the eight-slot frame would also exceed the root ceiling. The preflight
    // checks the condemned suffix before it checks capacity, so the stale
    // refusal is the one reported and nothing moves.
    let mut code = Code::default();
    for local in 0..10u8 {
        code.table(local);
    }
    code.roots(&[0, 1, 2, 3, 4, 6, 7, 8, 9]);
    let position = code.call_ips.len();
    code.host(COLLECT);
    code.ignore();
    let (fuel, ip) = (code.call_instructions[position], code.call_ips[position]);
    let mut mixed = pause_before_final_call(code.program(true), fuel, ip);
    let frame_tables: Vec<TableRef> = [0usize, 1, 2, 4, 6, 7, 8, 9]
        .into_iter()
        .map(|local| table_local(&mut mixed, local))
        .collect();
    root_graph(&mut mixed, &frame_tables, 8);
    {
        let mut host = mixed.host_context();
        let published = heap::collect_until_published(&mut host).expect("publish over the frame");
        assert!(
            matches!(published, PublishedBoundary::Published { .. }),
            "the frame leaves judged-dead slots, so the cycle publishes: {published:?}"
        );
    }
    let condemned = table_local(&mut mixed, 3);
    assert!(
        saved_tail_releases(&mut mixed, condemned),
        "table 3 is in the tail's unreleased suffix but outside the frame"
    );
    let before = tail_contract(&mut mixed);
    assert!(before.0.is_some(), "the mixed fixture parks a tail");
    mixed.set_fuel(1_000);
    assert_host_error(&mut mixed, "stale lua table handle");
    assert_eq!(
        tail_contract(&mut mixed),
        before,
        "the condemned root outranks capacity and leaves the tail untouched"
    );

    // --- a pure capacity fixture still reports capacity --------------------
    // Nine live tables occupy the frame and the same nine are the packet, so
    // no entry is condemned and only the root ceiling can refuse.
    let mut code = Code::default();
    for local in 0..11u8 {
        code.table(local);
    }
    code.roots(&[0, 1, 2, 3, 4, 6, 7, 8, 9]);
    let position = code.call_ips.len();
    code.host(COLLECT);
    code.ignore();
    let (fuel, ip) = (code.call_instructions[position], code.call_ips[position]);
    let mut full = pause_before_final_call(code.program(true), fuel, ip);
    let frame_tables: Vec<TableRef> = [0usize, 1, 2, 3, 4, 6, 7, 8, 9]
        .into_iter()
        .map(|local| table_local(&mut full, local))
        .collect();
    root_graph(&mut full, &frame_tables, 9);
    {
        let mut host = full.host_context();
        let published = heap::collect_until_published(&mut host).expect("publish over the frame");
        assert!(
            matches!(published, PublishedBoundary::Published { .. }),
            "the unrooted tables 5 and 10 leave judged-dead slots: {published:?}"
        );
    }
    for table in &frame_tables {
        assert!(
            !saved_tail_releases(&mut full, *table),
            "every packet entry is a live frame root, not a condemned original"
        );
    }
    let before = tail_contract(&mut full);
    assert!(before.0.is_some(), "the pure capacity fixture parks a tail");
    full.set_fuel(1_000);
    assert_host_error(&mut full, "root capacity");
    assert_eq!(
        tail_contract(&mut full),
        before,
        "the capacity refusal leaves the tail, record, frame and occupancy untouched"
    );
}

fn park_private_finalizer_tail(code: Code) -> (Vm, heap::FinalizerPublication) {
    let (fuel, ip) = final_call_pause(&code);
    publish_private_finalizer_tail(pause_before_final_call(code.program(true), fuel, ip))
}

fn publish_private_finalizer_tail(mut vm: Vm) -> (Vm, heap::FinalizerPublication) {
    // One real publication saves a private Release tail at cursor zero.
    // Only the private handoff may finish it.
    let target = table_local(&mut vm, 0);
    let userdata = {
        let mut host = vm.host_context();
        let userdata = heap::publish_userdata(&mut host).expect("typed userdata");
        let callable = Arc::new(vm::CallableValue {
            prototype_id: 0,
            kind: vm::CallableKind::Closure,
            env: None,
        });
        // The publication preflight resolves the metatable's own typed token,
        // so the fixture allocates it through the issued-table path.
        let metatable = {
            let value = heap::publish_guest(&mut host).expect("issued metatable");
            match host
                .scope_state::<LuaHeap>()
                .expect("installed heap")
                .guest_class(&value)
            {
                GuestClass::Table(table) => table,
                other => panic!("expected an issued metatable, got {other:?}"),
            }
        };
        heap::with_heap(&mut host, |heap| {
            heap.install_userdata_gc(userdata, metatable, callable)?;
            heap.set_named_edge(metatable, "target", target)
        })
        .expect("the finalizer metatable installs and holds the target");
        userdata
    };
    let publication = {
        let host = vm.host_context();
        heap::FinalizerPublication::preflight(&host, userdata)
            .expect("fresh finalizer publication preflight")
    };
    {
        let mut host = vm.host_context();
        let boundary = heap::collect_pending_finalizers(&mut host).expect("finalizer publication");
        assert!(
            matches!(boundary, PublishedBoundary::Published { .. }),
            "the retained pending finalizer publishes: {boundary:?}"
        );
    }
    let tail = saved_tail(&mut vm).expect("a private Release tail is parked");
    assert_eq!(tail.phase, SavedTailPhase::Release);
    assert_eq!(tail.cursor, 0, "the private handoff needs the zero cursor");
    assert_eq!(
        tail.dead_len, 0,
        "the pending record alone forced the publish"
    );
    let origin = heap::with_heap(&mut vm.host_context(), |heap| Ok(heap.sweep_tail_origin()))
        .expect("tail origin");
    assert_eq!(origin, Some(heap::TailOrigin::Finalizer));
    (vm, publication)
}

#[test]
fn scheduler_step_admission_over_a_private_finalizer_tail() {
    for collection in [Collection::Enabled, Collection::Disabled] {
        let mut code = Code::default();
        code.table(0);
        let first = code.step(Value::Float(1.0), &[0]);
        let enabled = matches!(collection, Collection::Enabled);
        let second_ip = if enabled {
            code.ignore();
            let second = code.step(Value::Float(1.0), &[0]);
            Some(code.call_ips[second])
        } else {
            None
        };
        let (fuel, ip) = (code.call_instructions[first], code.call_ips[first]);
        let vm = pause_before_call(code.program(true), fuel, ip, collection);
        let (mut vm, publication) = publish_private_finalizer_tail(vm);
        let userdata = publication.userdata();
        let token = publication.raw();
        assert_eq!(step_snapshot(&mut vm).meter.ordinary_root_submissions, 0);
        assert_eq!(publication.observe(&vm.host_context()).unwrap(), 1);
        assert_eq!(
            heap::pending_finalizer_published_count(&mut vm.host_context()).unwrap(),
            1
        );

        if let Some(second_ip) = second_ip {
            crate::host_owner::enter_finalizer_callback(&mut vm.host_context()).unwrap();
            gc_apply(&mut vm, "restart", 0.0);
            let before = step_snapshot(&mut vm);
            advance_to_fuel_ip(&mut vm, ip + 1 + OpCode::Call.operand_len());
            assert_eq!(vm.stack(), &[Value::Bool(false)]);
            assert_eq!(
                step_snapshot(&mut vm),
                before,
                "open bracket precedes the private-tail error"
            );
            assert_eq!(publication.observe(&vm.host_context()).unwrap(), 1);

            advance_to_fuel_ip(&mut vm, second_ip);
            crate::host_owner::leave_finalizer_callback(&mut vm.host_context()).unwrap();
            let before = step_snapshot(&mut vm);
            vm.set_fuel(1_000);
            assert_host_fault(&mut vm, "lua sweep is still pending");
            assert_eq!(
                step_snapshot(&mut vm),
                before,
                "closed-bracket refusal preserves the tail"
            );
        } else {
            assert!(!finalizer_bracket_open(&mut vm));
            let before = step_snapshot(&mut vm);
            vm.set_fuel(1_000);
            assert_eq!(vm.run().unwrap(), VmStatus::Halted);
            assert_eq!(vm.stack(), &[Value::Bool(false)]);
            assert_eq!(
                step_snapshot(&mut vm),
                before,
                "Disabled must bypass the private-tail gate"
            );
        }

        let mut host = vm.host_context();
        assert_eq!(publication.observe(&host).unwrap(), 1);
        assert!(matches!(
            heap::resume_published_sweep(&mut host, u64::MAX).unwrap(),
            PublishedResume::Completed(_)
        ));
        let (head, frame) = publication.take_into_new_roots(&mut host).unwrap();
        assert_eq!(head.userdata, userdata);
        assert_eq!(
            head.action,
            heap::PendingFinalizerAction::Closure(publication.closure())
        );
        let graph = host.scope_state::<LuaHeap>().unwrap();
        assert_eq!(graph.current_frame(), Some(frame));
        assert_eq!(graph.stats().live_roots, 2);
        assert_eq!(graph.published_userdata_token(userdata).unwrap(), token);
        assert!(!heap::typed_userdata_closed(&host, token).unwrap());
    }
}

#[test]
fn scheduler_late_allocation_refuses_a_private_finalizer_tail() {
    let mut code = Code::default();
    code.table(0);
    code.table(1);
    let (mut vm, publication) = park_private_finalizer_tail(code);
    let before = tail_contract(&mut vm);
    let progress = safepoint_progress(&mut vm);
    let resources = vm.host_context().resource_count();
    let dest = vm.locals()[1].clone();
    let stack = vm.stack().to_vec();

    vm.set_fuel(1_000);
    assert_host_fault(&mut vm, "lua sweep is still pending");

    assert_eq!(tail_contract(&mut vm), before);
    assert_eq!(safepoint_progress(&mut vm), progress);
    assert_eq!(vm.locals()[1], dest);
    assert_eq!(vm.stack(), stack.as_slice());
    let mut host = vm.host_context();
    assert_eq!(host.resource_count(), resources);
    assert_eq!(heap::pending_finalizer_count(&mut host).expect("queue"), 1);
    assert_eq!(publication.observe(&host).expect("original handoff"), 1);
}

#[test]
fn scheduler_safepoint_table_allocation_refuses_a_private_finalizer_tail() {
    let mut code = Code::default();
    code.table(0);
    code.safepoint(1, &[0]);
    let (mut vm, publication) = park_private_finalizer_tail(code);
    let before = tail_contract(&mut vm);
    let progress = safepoint_progress(&mut vm);
    let resources = vm.host_context().resource_count();
    let meter = heap::copy_scan_meter(&mut vm.host_context()).expect("publication meter");
    let dest = vm.locals()[1].clone();

    vm.set_fuel(1_000);
    assert_host_fault(&mut vm, "lua sweep is still pending");
    assert_eq!(tail_contract(&mut vm), before);
    assert_eq!(safepoint_progress(&mut vm), progress);
    assert_eq!(vm.locals()[1], dest);
    let mut host = vm.host_context();
    assert_eq!(host.resource_count(), resources);
    assert_eq!(heap::copy_scan_meter(&mut host).unwrap(), meter);
    assert_eq!(heap::pending_finalizer_count(&mut host).expect("queue"), 1);
    assert_eq!(publication.observe(&host).expect("original handoff"), 1);
    assert!(matches!(
        heap::resume_published_sweep(&mut host, u64::MAX).expect("handoff resume"),
        PublishedResume::Completed(_)
    ));
    publication
        .take_into_new_roots(&mut host)
        .expect("the original handoff takes the published head");
}

#[test]
fn scheduler_collect_refuses_a_private_finalizer_tail() {
    let mut code = Code::default();
    code.table(0);
    code.edge(0, Value::Float(1.0), Value::Float(7.0));
    let (mut vm, publication) = park_private_finalizer_tail(code);
    let before = tail_contract(&mut vm);

    // Ordinary collect refuses before resuming and moves nothing.
    let refused = heap::scheduler_collect(&mut vm.host_context());
    assert!(
        matches!(refused, Err(HeapError::SweepPending)),
        "an ordinary collect refuses a private finalizer tail, got {refused:?}"
    );
    assert_eq!(
        tail_contract(&mut vm),
        before,
        "the refusal leaves the private tail, record, frame and occupancy untouched"
    );
    assert_eq!(
        heap::pending_finalizer_count(&mut vm.host_context()).expect("queue"),
        1,
        "the queue head is still published"
    );
    assert_eq!(
        heap::pending_finalizer_published_count(&mut vm.host_context()).expect("prefix"),
        1,
        "the consumable prefix is unchanged"
    );

    // The legal private handoff still observes and finishes the original tail.
    {
        let host = vm.host_context();
        assert_eq!(
            publication.observe(&host).expect("handoff observation"),
            1,
            "the handoff still sees Release with a zero cursor"
        );
    }
    let mut host = vm.host_context();
    assert!(
        matches!(
            heap::resume_published_sweep(&mut host, usize::MAX as u64).expect("handoff resume"),
            heap::PublishedResume::Completed(_)
        ),
        "the private handoff finishes the tail"
    );
    publication
        .take_into_new_roots(&mut host)
        .expect("the private handoff takes the published head");
}

#[test]
fn allocation_safepoint_respects_the_exact_physical_slot_limit() {
    let mut code = strong_and_weak_graph();
    for local in 6..31 {
        code.table(local);
    }
    let step = code.step(Value::Float(0.0), &[3]);
    code.ignore();
    let allocation = code.safepoint(31, &[3, 1]);
    code.edge(31, Value::Float(1.0), Value::Float(7.0));
    let [step_ip, alloc_ip, write_ip] =
        [step, allocation, allocation + 1].map(|i| code.call_ips[i]);
    let fuel = code.call_instructions[step];
    let program = code.program(true);

    // Both VMs run identical bytecode. One extra empty, unrooted table
    // changes only which side of the post-commit slot bound the pulse sees.
    for (initial_slots, final_slots, publishes) in [(31, 32, true), (32, 33, false)] {
        let mut vm = pause_before_final_call(program.clone(), fuel, step_ip);
        if initial_slots == 32 {
            heap::publish_table(&mut vm.host_context()).unwrap();
        }
        gc_apply(&mut vm, "setstepmul", 1.0);
        advance_to_fuel_ip(&mut vm, alloc_ip);
        gc_apply(&mut vm, "setstepmul", 100.0);
        gc_apply(&mut vm, "restart", 0.0);
        let [weak, strong, child, mode, orphan] =
            [3, 1, 2, 4, 5].map(|local| table_local(&mut vm, local));
        let before = step_snapshot(&mut vm);
        assert_eq!(before.mark.unwrap().phase, "mode-init");
        assert_eq!(before.meter.mark_passes, 1);
        assert_eq!(before.meter.ordinary_root_submissions, 0);
        assert_eq!(before.stats.node_slots, initial_slots);
        assert_eq!(before.stats.live_nodes, initial_slots);
        assert_eq!(before.stats.edge_slots, 4);
        assert_eq!(before.stats.live_edges, 4);
        assert_eq!(before.record.lim(), 1_000);
        assert_eq!(before.record.threshold, before.record.logical_total);
        assert_eq!(before.tail, None);
        assert_eq!(safepoint_progress(&mut vm), 0);
        assert!(weak_orphan_present(&mut vm));
        for table in [weak, strong, child, mode] {
            assert!(!heap::table_marked(&vm.host_context(), table));
            assert_issued_table_token(&mut vm, table);
        }
        heap::with_heap(&mut vm.host_context(), |heap| {
            assert_eq!(heap.free_slot_count(), 0);
            assert!(heap.scheduler_due() && !heap.scheduler_finalizer_open());
            assert!(!heap.has_private_mark() && !heap.has_mark_cleanup());
            assert!(heap.safepoint_direct_edge_room());
            heap.safepoint_roots_fit(&[weak, strong])
        })
        .expect("both arms are due and have identical packet and first-write room");

        run_one_safepoint(&mut vm);
        assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
        assert_eq!(vm.ip(), alloc_ip + 4, "inspect the returned allocation");
        assert!(vm.ip() < write_ip);
        let value = vm.stack().last().expect("allocation result").clone();
        let issued = table_of_value(&mut vm, &value);
        assert_eq!(issued.slot(), initial_slots);
        assert_issued_table_token(&mut vm, issued);
        let after = step_snapshot(&mut vm);
        let pending = safepoint_progress(&mut vm);
        assert_eq!(after.stats.node_slots, final_slots);
        assert_eq!(after.stats.edge_slots, before.stats.edge_slots);
        assert_eq!(after.stats.collections, before.stats.collections);
        assert_eq!(after.frame, before.frame);
        assert_eq!(after.meter.mark_passes, before.meter.mark_passes);
        if publishes {
            assert!(after.mark.is_none(), "32 slots must advance the saved mark");
            let tail = after.tail.expect("32 slots permit ordinary publication");
            assert_eq!((tail.phase, tail.cursor), (SavedTailPhase::Release, 0));
            assert!(after.meter.node_slot_visits > before.meter.node_slot_visits);
            assert_eq!(after.meter.ordinary_root_submissions, 1);
            assert_eq!(
                after.meter.parked_root_batch_accepts,
                before.meter.parked_root_batch_accepts + 3
            );
            assert_eq!(
                after.meter.weak_values_cleared,
                before.meter.weak_values_cleared + 1
            );
            assert!(!weak_orphan_present(&mut vm));
            assert!(saved_tail_releases(&mut vm, orphan));
            assert_eq!(after.resources + tail.dead_len, before.resources + 1);
            assert_eq!(pending, 0, "publication serves the new allocation");
        } else {
            assert_eq!(
                after.mark, before.mark,
                "33 slots must not move the saved mark"
            );
            assert_eq!(after.meter, before.meter);
            assert_eq!(after.record, before.record);
            assert_eq!(after.accounting, before.accounting);
            assert_eq!(after.tail, None);
            assert_eq!(after.stats.live_nodes, before.stats.live_nodes + 1);
            assert_eq!(after.stats.live_edges, before.stats.live_edges);
            assert_eq!(after.resources, before.resources + 1);
            assert!(weak_orphan_present(&mut vm));
            assert_eq!(pending, 1, "the committed allocation stays pending");
        }
        for table in [weak, strong, child, mode, issued] {
            assert_eq!(heap::table_marked(&vm.host_context(), table), publishes);
            assert_issued_table_token(&mut vm, table);
        }
        let linked = named_value(&mut vm, 1, "link");
        assert_eq!(table_of_value(&mut vm, &linked), child);

        stage_one_run(&mut vm);
        assert_eq!(vm.stack(), &[value]);
        assert_eq!(table_local(&mut vm, 31), issued);
        assert_eq!(number_value(&mut vm, 31, 1.0), Value::Float(7.0));
        assert_eq!(heap_stats(&mut vm).edge_slots, 5);
        println!(
            "slots {initial_slots}->{final_slots}, edges {}, mark {:?}->{:?}, tail {:?}, \
             slot visits {}->{}, root submissions {}->{}, pending 0->{pending}, first write 7",
            before.stats.edge_slots,
            before.mark,
            after.mark,
            after.tail,
            before.meter.node_slot_visits,
            after.meter.node_slot_visits,
            before.meter.ordinary_root_submissions,
            after.meter.ordinary_root_submissions,
        );
    }
}

#[test]
fn allocation_safepoint_uses_physical_slots_when_reusing() {
    let mut code = strong_and_weak_graph();
    for local in 6..31 {
        code.table(local);
    }
    let step = code.step(Value::Float(0.0), &[3]);
    code.ignore();
    let allocation = code.safepoint(31, &[3, 1]);
    code.edge(31, Value::Float(1.0), Value::Float(7.0));
    let [step_ip, alloc_ip, write_ip] =
        [step, allocation, allocation + 1].map(|i| code.call_ips[i]);
    let fuel = code.call_instructions[step];
    let program = code.program(true);

    let mut saved_phase = None;
    for (slots, free, publishes) in [(32, 27, true), (33, 28, false)] {
        let mut vm = pause_before_final_call(program.clone(), fuel, step_ip);
        let [weak, strong, child, mode, orphan] =
            [3, 1, 2, 4, 5].map(|local| table_local(&mut vm, local));
        let mut fillers: Vec<_> = [0]
            .into_iter()
            .chain(6..31)
            .map(|i| table_local(&mut vm, i))
            .collect();
        for _ in 31..slots {
            fillers.push(heap::publish_table(&mut vm.host_context()).unwrap().0);
        }
        let initial = step_snapshot(&mut vm);
        assert_eq!(
            (initial.stats.node_slots, initial.stats.live_nodes),
            (slots, slots)
        );
        assert!(initial.tail.is_none() && initial.mark.is_none() && initial.frame.is_none());
        let initial_free =
            heap::with_heap(&mut vm.host_context(), |heap| Ok(heap.free_slot_count())).unwrap();
        assert_eq!(initial_free, 0);

        // Retain the orphan only for preparation. The later sealed packet
        // omits it, and no dead filler local is passed to another host call.
        heap::scheduler_collect_with_roots(&mut vm.host_context(), &[weak, strong, orphan])
            .expect("finish preparation with checked temporary roots");
        let prepared = step_snapshot(&mut vm);
        assert_eq!(prepared.stats.collections, initial.stats.collections + 1);
        assert_eq!(
            (prepared.stats.node_slots, prepared.stats.live_nodes),
            (slots, 5)
        );
        assert_eq!(
            (prepared.stats.edge_slots, prepared.stats.live_edges),
            (4, 4)
        );
        assert_eq!(
            (prepared.stats.root_slots, prepared.stats.live_roots),
            (0, 0)
        );
        assert!(prepared.tail.is_none() && prepared.mark.is_none() && prepared.frame.is_none());
        let (prepared_free, reclaimed) = heap::with_heap(&mut vm.host_context(), |heap| {
            assert!(!heap.has_private_mark() && !heap.has_mark_cleanup());
            assert!(!heap.scheduler_finalizer_open());
            assert_eq!(heap.metatable(weak)?, Some(mode));
            let reclaimed: Vec<_> = fillers
                .iter()
                .map(|old| {
                    assert!(!heap.slot_is_live(old.slot()));
                    let generation = heap
                        .slot_generation(old.slot())
                        .expect("physical record retained");
                    assert_eq!(generation, old.generation() + 1);
                    (old.slot(), generation)
                })
                .collect();
            Ok((heap.free_slot_count(), reclaimed))
        })
        .unwrap();
        assert_eq!(prepared_free, free);
        assert_eq!(reclaimed.len(), free);
        for table in [weak, strong, child, mode, orphan] {
            assert_issued_table_token(&mut vm, table);
        }
        let observed = named_value(&mut vm, 3, "orphan");
        assert_eq!(table_of_value(&mut vm, &observed), orphan);

        gc_apply(&mut vm, "setstepmul", 1.0);
        advance_to_fuel_ip(&mut vm, alloc_ip);
        gc_apply(&mut vm, "setstepmul", 100.0);
        gc_apply(&mut vm, "restart", 0.0);
        let before = step_snapshot(&mut vm);
        let mark = before.mark.expect("the small ordinary step saves its mark");
        assert_eq!(*saved_phase.get_or_insert(mark.phase), mark.phase);
        assert_eq!(before.stats, prepared.stats);
        assert_eq!(before.meter.mark_passes, prepared.meter.mark_passes + 1);
        assert_eq!(
            before.meter.ordinary_root_submissions,
            prepared.meter.ordinary_root_submissions
        );
        assert!(before.tail.is_none() && before.frame.is_none() && !before.accounting.1);
        assert_eq!(before.record.lim(), 1_000);
        assert_eq!(before.record.threshold, before.record.logical_total);
        let before_pending = safepoint_progress(&mut vm);
        assert_eq!(before_pending, 0);
        let observed = named_value(&mut vm, 3, "orphan");
        assert_eq!(table_of_value(&mut vm, &observed), orphan);
        let before_free = heap::with_heap(&mut vm.host_context(), |heap| {
            assert!(heap.scheduler_due() && !heap.scheduler_finalizer_open());
            assert!(!heap.has_private_mark() && !heap.has_mark_cleanup());
            assert!(heap.safepoint_direct_edge_room());
            heap.safepoint_roots_fit(&[weak, strong])?;
            Ok(heap.free_slot_count())
        })
        .expect("both arms are due and have identical packet and first-write room");
        assert_eq!(before_free, prepared_free);
        println!(
            "slots {slots}: preparation slots/live/free {:?} -> {:?}, roots {:?}, before sealed call: phase {}, edges {}, threshold/total {}/{}, allowance {}, due, pending {before_pending}",
            (
                initial.stats.node_slots,
                initial.stats.live_nodes,
                initial_free
            ),
            (
                prepared.stats.node_slots,
                prepared.stats.live_nodes,
                prepared_free
            ),
            prepared.frame,
            mark.phase,
            before.stats.edge_slots,
            before.record.threshold,
            before.record.logical_total,
            before.record.lim(),
        );

        run_one_safepoint(&mut vm);
        assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
        assert_eq!(vm.ip(), alloc_ip + 4, "inspect the returned allocation");
        assert!(vm.ip() < write_ip);
        let value = vm.stack().last().expect("allocation result").clone();
        let issued = table_of_value(&mut vm, &value);
        let old = fillers
            .iter()
            .find(|old| old.slot() == issued.slot())
            .expect("reuse a reclaimed filler slot");
        assert_ne!(issued.generation(), old.generation());
        assert!(reclaimed.contains(&(issued.slot(), issued.generation())));
        assert_issued_table_token(&mut vm, issued);
        let after = step_snapshot(&mut vm);
        let pending = safepoint_progress(&mut vm);
        let after_free = heap::with_heap(&mut vm.host_context(), |heap| {
            assert!(heap.slot_is_live(issued.slot()));
            Ok(heap.free_slot_count())
        })
        .unwrap();
        assert_eq!(after_free, before_free - 1);
        assert_eq!(after.stats.node_slots, before.stats.node_slots);
        assert_eq!(after.stats.live_nodes, before.stats.live_nodes + 1);
        assert_eq!(after.stats.edge_slots, before.stats.edge_slots);
        assert_eq!(after.stats.collections, before.stats.collections);
        assert_eq!(after.frame, before.frame);
        assert_eq!(after.meter.mark_passes, before.meter.mark_passes);
        let weak_value = named_value(&mut vm, 3, "orphan");
        if publishes {
            assert!(
                after.mark.is_none(),
                "32 physical slots must advance the saved mark"
            );
            let tail = after
                .tail
                .expect("32 physical slots permit ordinary publication");
            assert_eq!((tail.phase, tail.cursor), (SavedTailPhase::Release, 0));
            assert_eq!(tail.dead_len, 1);
            assert!(saved_tail_releases(&mut vm, orphan));
            assert!(after.meter.node_slot_visits > before.meter.node_slot_visits);
            assert_eq!(
                after.meter.ordinary_root_submissions,
                before.meter.ordinary_root_submissions + 1
            );
            assert_eq!(
                after.meter.parked_root_batch_accepts,
                before.meter.parked_root_batch_accepts + 3
            );
            assert_eq!(
                after.meter.weak_values_cleared,
                before.meter.weak_values_cleared + 1
            );
            assert_eq!(weak_value, Value::Null);
            assert_eq!(after.resources + tail.dead_len, before.resources + 1);
            assert_eq!(pending, 0, "publication serves the new allocation");
        } else {
            assert_eq!(
                after.mark, before.mark,
                "33 physical slots must not move the saved mark even with only six live tables"
            );
            assert_eq!(after.meter, before.meter);
            assert_eq!(after.record, before.record);
            assert_eq!(after.accounting, before.accounting);
            assert_eq!(after.tail, before.tail);
            assert_eq!(after.stats.live_edges, before.stats.live_edges);
            assert_eq!(after.resources, before.resources + 1);
            assert_eq!(table_of_value(&mut vm, &weak_value), orphan);
            assert_eq!(pending, 1, "the committed allocation stays pending");
        }
        assert_eq!(heap::table_marked(&vm.host_context(), issued), publishes);
        let kept = named_value(&mut vm, 3, "a");
        assert_eq!(table_of_value(&mut vm, &kept), strong);
        let linked = named_value(&mut vm, 1, "link");
        assert_eq!(table_of_value(&mut vm, &linked), child);

        stage_one_run(&mut vm);
        assert_eq!(vm.stack(), &[value]);
        assert_eq!(table_local(&mut vm, 31), issued);
        let first_write = number_value(&mut vm, 31, 1.0);
        assert_eq!(first_write, Value::Float(7.0));
        assert_eq!(heap_stats(&mut vm).edge_slots, before.stats.edge_slots + 1);
        println!(
            "slots {slots}: committed slots/live/free {:?}, reused slot {} generation {}->{}, mark {:?}, tail {:?}, slot visits {}->{}, root submissions {}->{}, accepted roots {}->{}, cleared weak values {}->{}, orphan present {}, pending {pending}, first write {first_write:?}",
            (after.stats.node_slots, after.stats.live_nodes, after_free),
            issued.slot(),
            old.generation(),
            issued.generation(),
            after.mark,
            after.tail,
            before.meter.node_slot_visits,
            after.meter.node_slot_visits,
            before.meter.ordinary_root_submissions,
            after.meter.ordinary_root_submissions,
            before.meter.parked_root_batch_accepts,
            after.meter.parked_root_batch_accepts,
            before.meter.weak_values_cleared,
            after.meter.weak_values_cleared,
            weak_value != Value::Null,
        );
    }
}

#[test]
fn allocation_safepoint_respects_the_exact_occupied_edge_limit() {
    for (extra_weak_values, occupied_edges, pulse_runs) in [(28, 32, true), (29, 33, false)] {
        // The shared graph contributes four records, including weak.orphan.
        // Every additional record points to the same weak-only table; the
        // two arms differ by one field, not by any node or live edge.
        let mut code = strong_and_weak_graph();
        code.table(6);
        for index in 0..extra_weak_values {
            code.table_edge(3, Value::Float(10.0 + f64::from(index)), 6);
        }
        let allocation = code.safepoint(7, &[3, 1]);
        code.edge(7, Value::Float(1.0), Value::Float(7.0));
        let write_ip = code.call_ips[allocation + 1];
        let ip = code.call_ips[allocation];
        let fuel = code.call_instructions[allocation];
        let mut vm = pause_before_final_call(code.program(true), fuel, ip);
        let [strong, child, weak, mode] = [1, 2, 3, 4].map(|local| table_local(&mut vm, local));
        let prep_meter = {
            let mut host = vm.host_context();
            heap::take_scan_meter(&mut host).expect("clear setup meter");
            let budget = std::num::NonZeroU64::new(64).unwrap();
            let mut roots = vec![weak, strong];
            let mut completed = false;
            for _ in 0..64 {
                if matches!(
                    heap::step_source_safepoint(&mut host, budget, std::mem::take(&mut roots))
                        .expect("prepare gaps through actual weak clearing"),
                    StepOutcome::Completed(_)
                ) {
                    completed = true;
                    break;
                }
            }
            assert!(completed, "preparation must finish the sweep");
            heap::take_scan_meter(&mut host).expect("preparation meter")
        };
        assert_eq!(
            prep_meter.weak_values_cleared,
            u64::from(occupied_edges - 3)
        );
        let kept = named_value(&mut vm, 3, "a");
        assert_eq!(table_of_value(&mut vm, &kept), strong);
        let kept = named_value(&mut vm, 1, "link");
        assert_eq!(table_of_value(&mut vm, &kept), child);
        assert_eq!(named_value(&mut vm, 4, "__mode"), Value::string("v"));
        assert_eq!(named_value(&mut vm, 3, "orphan"), Value::Null);
        assert_eq!(number_value(&mut vm, 3, 10.0), Value::Null);
        let gap = heap::number_edge_watch(&vm.host_context(), weak, 10.0)
            .expect("the cleared value leaves an occupied cursor record");
        assert_eq!(gap.value_slot, None);

        gc_apply(&mut vm, "setstepmul", 1.0);
        let scheduler = scheduler_record(&mut vm);
        assert_eq!(scheduler.stepmul, 1);
        let before = heap_stats(&mut vm);
        assert_eq!(before.collections, 1);
        assert_eq!(before.edge_slots, occupied_edges);
        assert_eq!(before.live_edges, 3);
        assert_eq!(before.node_slots, 7);
        assert_eq!(before.live_nodes, 4);
        assert_eq!(safepoint_progress(&mut vm), 0);
        let tail = saved_tail(&mut vm);
        assert_eq!(tail, None);
        let mark = heap::saved_mark_watch(&vm.host_context());
        assert_eq!(mark, None);
        heap::with_heap(&mut vm.host_context(), |heap| {
            assert_eq!(heap.metatable(weak)?, Some(mode));
            assert_eq!(heap.free_slot_count(), 3);
            assert!(heap.safepoint_direct_edge_room());
            assert!(heap.scheduler_due());
            heap.safepoint_roots_fit(&[weak, strong])
        })
        .expect("both arms can issue the result with the same roots and first-write room");

        clear_meter(&mut vm);
        run_one_safepoint(&mut vm);
        assert!(
            vm.ip() < write_ip,
            "inspect the pulse before the field write"
        );
        let value = vm.stack().last().expect("allocation result").clone();
        let issued = table_of_value(&mut vm, &value);
        let after = heap_stats(&mut vm);
        assert_eq!(after.node_slots, before.node_slots);
        assert_eq!(after.live_nodes, before.live_nodes + 1);
        assert_eq!(after.edge_slots, occupied_edges);
        assert_eq!(after.live_edges, before.live_edges);
        assert_eq!(after.collections, before.collections);
        assert_eq!(saved_tail(&mut vm), tail);
        let meter = heap::take_scan_meter(&mut vm.host_context()).expect("allocation pulse meter");
        let saved_mark = heap::saved_mark_watch(&vm.host_context());
        if pulse_runs {
            assert!(meter.node_slot_visits > 0, "32 records permit mark work");
            assert!(saved_mark.is_some(), "the budget leaves a partial mark");
            assert_eq!(
                safepoint_progress(&mut vm),
                1,
                "a marking pause leaves the allocation pending"
            );
        } else {
            assert_eq!(meter, ScanMeter::default(), "33 records prevent all work");
            assert_eq!(saved_mark, mark);
            assert_eq!(scheduler_record(&mut vm), scheduler);
            assert_eq!(
                safepoint_progress(&mut vm),
                1,
                "the allocation remains recorded"
            );
        }

        vm.set_fuel(1_000);
        assert_eq!(
            vm.run().expect("the following numeric write"),
            VmStatus::Halted
        );
        assert_eq!(vm.stack().len(), 1);
        let answer = vm.stack()[0].clone();
        assert_eq!(table_of_value(&mut vm, &answer), issued);
        assert_eq!(number_value(&mut vm, 7, 1.0), Value::Float(7.0));
        assert_eq!(heap_stats(&mut vm).edge_slots, occupied_edges + 1);
    }
}

fn stage_one_graph(
    width: u32,
    stepmul: f64,
    entries: usize,
    suffix: impl FnOnce(&mut Code),
) -> (Vm, heap::RootFrameId) {
    stage_one_graph_bound(width, stepmul, entries, true, suffix)
}

fn stage_one_graph_bound(
    width: u32,
    stepmul: f64,
    entries: usize,
    with_data: bool,
    suffix: impl FnOnce(&mut Code),
) -> (Vm, heap::RootFrameId) {
    let mut code = Code::default();
    for local in 0..16 {
        code.table(local);
    }
    for local in 0..11 {
        code.table_edge(local, Value::string("next"), local + 1);
    }
    let packet = if width < 16 { &[0][..] } else { &[] };
    let first = if !with_data {
        code.roots(packet);
        code.step_call(false)
    } else {
        code.step(Value::Float(0.0), packet)
    };
    code.ignore();
    suffix(&mut code);
    let ip = code.call_ips[first];
    let fuel = code.call_instructions[first];
    let mut vm = pause_before_final_call(code.program(true), fuel, ip);
    let owner = table_local(&mut vm, 0);
    let frame = heap::with_heap(&mut vm.host_context(), |heap| {
        let frame = heap.enter_roots(width)?;
        heap.write_root(frame, 0, owner)?;
        Ok(frame)
    })
    .unwrap();
    gc_apply(&mut vm, "setstepmul", stepmul);
    advance_to_fuel_ip(&mut vm, ip + 4);
    assert_eq!(vm.stack().last(), Some(&Value::Bool(false)));
    if entries > 0 {
        let metatable = table_local(&mut vm, 12);
        let target = table_local(&mut vm, 13);
        heap::with_heap(&mut vm.host_context(), |heap| {
            assert_eq!(heap.saved_mark_query().unwrap().0, "gray");
            assert!(heap.table_marked(owner));
            heap.set_metatable(owner, Some(metatable))?;
            heap.set_mode_scalar(metatable, Value::string("x"))?;
            for i in 0..entries {
                heap.set_number_edge(owner, (i + 1) as f64, target)?;
            }
            Ok(())
        })
        .unwrap();
    }
    (vm, frame)
}

#[test]
fn root_frame_growth_cancels_a_scanned_mark() {
    let (mut vm, _) = stage_one_graph(1, 2.0, 3, |_| {});
    let before = step_snapshot(&mut vm);
    assert!(before.mark.is_some());
    let chain = heap::with_heap(&mut vm.host_context(), |heap| {
        Ok(heap.saved_deferred_edges().unwrap())
    })
    .unwrap();
    assert!(
        chain.1.is_some() && chain.2.is_some() && chain.1 != chain.2,
        "real deferred entries: {chain:?}"
    );
    heap::with_heap(&mut vm.host_context(), |heap| heap.enter_roots(1)).unwrap();
    let after = step_snapshot(&mut vm);
    assert!(
        after.mark.is_none(),
        "frame growth must cancel the scanned ordinary mark"
    );
    assert!(!after.accounting.1);
    assert_eq!(stage_one_cleanup(&mut vm), Some(chain));
    println!("transferred {chain:?}");
    assert_eq!(after.record, before.record);
    assert_eq!(after.meter, before.meter);
    assert_eq!(after.resources, before.resources);
    assert_eq!(after.stats.collections, before.stats.collections);
}

#[test]
fn root_frame_shrink_then_restore_width_cancels_once() {
    let (mut vm, frame) = stage_one_graph(16, 2.0, 0, |_| {});
    let cursor =
        heap::with_heap(&mut vm.host_context(), |heap| Ok(heap.saved_root_cursor())).unwrap();
    assert!(
        matches!(cursor, Some(1..=16)),
        "must cross an actual Roots cursor: {cursor:?}"
    );
    heap::with_heap(&mut vm.host_context(), |heap| heap.leave_roots(frame)).unwrap();
    assert!(
        step_snapshot(&mut vm).mark.is_none(),
        "shrink across the Roots cursor must cancel"
    );
    let cleanup = stage_one_cleanup(&mut vm).unwrap();
    assert_eq!((cleanup.1, cleanup.2), (None, None));
    heap::with_heap(&mut vm.host_context(), |heap| heap.enter_roots(16)).unwrap();
    assert!(step_snapshot(&mut vm).mark.is_none());
    assert_eq!(stage_one_cleanup(&mut vm), Some(cleanup));
    println!("Roots cursor {cursor:?} -> {cleanup:?}");
}

fn stage_one_cleanup(vm: &mut Vm) -> Option<(u64, Option<u32>, Option<u32>)> {
    heap::with_heap(&mut vm.host_context(), |heap| {
        Ok(heap.cleanup_deferred_edges())
    })
    .unwrap()
}

fn stage_one_cancel(vm: &mut Vm) -> heap::RootFrameId {
    heap::with_heap(&mut vm.host_context(), |heap| heap.enter_roots(1)).unwrap()
}

fn stage_one_run(vm: &mut Vm) {
    vm.set_fuel(10_000);
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
}

#[test]
fn root_frame_growth_keeps_a_private_mark() {
    let mut code = Code::default();
    code.table(0);
    code.table_edge(0, Value::string("self"), 0);
    let mut vm = run(code);
    heap::open_fixed_step(&mut vm.host_context()).unwrap();
    let owner = heap::live_tables(&vm.host_context())[0];
    let frame = stage_one_cancel(&mut vm);
    heap::with_heap(&mut vm.host_context(), |heap| {
        heap.write_root(frame, 0, owner)
    })
    .unwrap();
    for _ in 0..16 {
        heap::step_fixed_frames(&mut vm.host_context(), 1).unwrap();
        if heap::with_heap(&mut vm.host_context(), |heap| Ok(heap.saved_root_cursor())).unwrap()
            == Some(1)
        {
            break;
        }
    }
    let before = step_snapshot(&mut vm);
    assert_eq!(before.mark.as_ref().unwrap().phase, "roots");
    let watch = |vm: &mut Vm| {
        heap::with_heap(&mut vm.host_context(), |heap| {
            Ok(heap.saved_deferred_edges())
        })
        .unwrap()
    };
    let origin = watch(&mut vm);
    stage_one_cancel(&mut vm);
    let after = step_snapshot(&mut vm);
    assert_eq!(
        (after.mark, after.meter, after.record),
        (before.mark, before.meter, before.record)
    );
    assert_eq!(watch(&mut vm), origin);
    assert_eq!(stage_one_cleanup(&mut vm), None);
}

#[test]
fn root_frame_growth_in_early_phase_keeps_the_round() {
    let (mut vm, _) = stage_one_graph(1, 1.0, 0, |code| {
        code.step(Value::Float(0.0), &[]);
    });
    let before = step_snapshot(&mut vm);
    assert_eq!(before.mark.unwrap().phase, "reset");
    let table = table_local(&mut vm, 15);
    let frame = stage_one_cancel(&mut vm);
    heap::with_heap(&mut vm.host_context(), |heap| {
        heap.write_root(frame, 0, table)
    })
    .unwrap();
    assert_eq!(stage_one_cleanup(&mut vm), None);
    gc_apply(&mut vm, "setstepmul", 0.0);
    stage_one_run(&mut vm);
    assert_eq!(vm.stack(), &[Value::Bool(true)]);
    assert!(table_alive(&mut vm, table));
    let after = step_snapshot(&mut vm);
    assert_eq!(after.meter.mark_passes, before.meter.mark_passes);
    assert_eq!(after.stats.collections, before.stats.collections + 1);
}

#[test]
fn frame_change_rejection_leaves_the_mark_and_cleanup_alone() {
    let (mut vm, frame) = stage_one_graph(1, 2.0, 3, |_| {});
    let mut stale = frame;
    for cleaning in [false, true] {
        let before = step_snapshot(&mut vm);
        let queue = stage_one_cleanup(&mut vm);
        heap::with_heap(&mut vm.host_context(), |heap| {
            assert_eq!(heap.enter_roots(16), Err(HeapError::RootCapacity));
            assert_eq!(heap.enter_roots(0), Err(HeapError::StaleFrame));
            if cleaning {
                assert_eq!(heap.leave_roots(frame), Err(HeapError::StaleFrame));
                assert_eq!(heap.leave_roots(stale), Err(HeapError::StaleFrame));
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(step_snapshot(&mut vm), before);
        assert_eq!(stage_one_cleanup(&mut vm), queue);
        println!(
            "frame refusals: cleaning={cleaning}, frame={:?}, queue={queue:?}",
            before.frame
        );
        if !cleaning {
            stale = stage_one_cancel(&mut vm);
            heap::with_heap(&mut vm.host_context(), |heap| heap.leave_roots(stale)).unwrap();
            stage_one_cancel(&mut vm);
        }
    }
}

#[test]
fn cleanup_empty_chain_consumes_the_invocation() {
    let (mut vm, _) = stage_one_graph(1, 2.0, 0, |code| {
        code.step(Value::Float(-1.0), &[]);
        code.ignore();
        code.step(Value::Float(0.0), &[15]);
    });
    stage_one_cancel(&mut vm);
    let before = step_snapshot(&mut vm);
    let fresh = table_local(&mut vm, 15);
    let calls = stage_one_call_ips(&vm, STEP_IMPORT, 2);
    assert_eq!(calls.len(), 3);
    advance_to_fuel_ip(&mut vm, calls[1] + 4);
    assert_eq!(
        vm.stack().last(),
        Some(&Value::Bool(false)),
        "empty cleanup consumes the invocation"
    );
    assert_eq!(step_snapshot(&mut vm), before);
    assert_eq!(stage_one_cleanup(&mut vm), None);
    gc_apply(&mut vm, "setstepmul", 0.0);
    stage_one_run(&mut vm);
    assert_eq!(vm.stack(), &[Value::Bool(true)]);
    assert!(table_alive(&mut vm, fresh));
    assert_eq!(
        step_snapshot(&mut vm).meter.mark_passes,
        before.meter.mark_passes + 1
    );
}

#[test]
fn cleanup_skips_root_occupancy_but_not_identity() {
    let mut other = Code::default();
    other.host(NEW_TABLE);
    let foreign = run(other).stack()[0].clone();
    for packet in 0..5 {
        let (mut vm, _) = stage_one_graph(15, 4.0, 3, |code| {
            code.constant(Value::Float(-1.0));
            match packet {
                0 => code.constant(Value::Null),
                1 => code.roots(&[15, 15]),
                2 => {
                    code.roots(&[]);
                    code.constant(foreign.clone());
                    code.call(BuiltinFunction::ArrayPush.call_index(), 2);
                }
                3 | 4 => code.roots(&[15]),
                _ => unreachable!(),
            }
            code.step_call(true);
        });
        stage_one_cancel(&mut vm);
        if packet == 3 {
            // The issued local still stages its original carrier after the
            // installed heap retires that slot. No fresh cycle drains cleanup.
            let stale = table_local(&mut vm, 15);
            heap::with_heap(&mut vm.host_context(), |heap| heap.rollback(stale)).unwrap();
            assert!(!table_alive(&mut vm, stale));
        }
        let before = step_snapshot(&mut vm);
        let queue = stage_one_cleanup(&mut vm);
        vm.set_fuel(10_000);
        if let Some(error) = [
            "packed root set",
            "duplicate root",
            "live table root",
            "live table root",
        ]
        .get(packet)
        {
            assert_host_error(&mut vm, error);
            assert_eq!(step_snapshot(&mut vm), before);
            assert_eq!(stage_one_cleanup(&mut vm), queue);
        } else {
            stage_one_run(&mut vm);
            assert_eq!(vm.stack(), &[Value::Bool(false)]);
            assert_eq!(stage_one_cleanup(&mut vm), None);
            assert_eq!(
                step_snapshot(&mut vm).meter.mark_passes,
                before.meter.mark_passes
            );
        }
    }
}

#[test]
fn cleanup_missing_packet_is_refused() {
    for (disabled, bracket) in [(true, true), (false, true), (false, false)] {
        let (mut vm, _) = stage_one_graph(1, 2.0, 3, |code| {
            code.option_absent = true;
            code.constant(Value::string("step"));
            code.call(STEP_IMPORT + 1, 1);
        });
        stage_one_cancel(&mut vm);
        if bracket {
            crate::host_owner::enter_finalizer_callback(&mut vm.host_context()).unwrap();
        }
        if disabled {
            crate::host_owner::set_collection_for_test(
                &mut vm.host_context(),
                Collection::Disabled,
            );
        }
        let before = step_snapshot(&mut vm);
        let queue = stage_one_cleanup(&mut vm);
        if disabled || bracket {
            stage_one_run(&mut vm);
            assert_eq!(vm.stack(), &[Value::Bool(false)]);
        } else {
            vm.set_fuel(10_000);
            assert_host_error(&mut vm, &HeapError::MarkDenied.to_string());
        }
        assert_eq!(step_snapshot(&mut vm), before);
        assert_eq!(stage_one_cleanup(&mut vm), queue);
    }
    for absent in [false, true] {
        let (mut vm, _) = stage_one_graph_bound(1, 2.0, 3, !absent, |code| {
            if !absent {
                code.constant(Value::Float(0.0));
            }
            code.roots(&[]);
            code.step_call(!absent);
        });
        stage_one_cancel(&mut vm);
        crate::host_owner::enter_finalizer_callback(&mut vm.host_context()).unwrap();
        let bracketed = step_snapshot(&mut vm);
        assert_eq!(gc_apply(&mut vm, "step", 0.0), Value::Bool(false));
        assert_eq!(step_snapshot(&mut vm), bracketed);
        crate::host_owner::leave_finalizer_callback(&mut vm.host_context()).unwrap();
        let before = step_snapshot(&mut vm);
        let queue = stage_one_cleanup(&mut vm);
        let refusal = gc_option(&mut vm, Some(Value::string("step")), None);
        assert!(
            refusal.is_err(),
            "generic option must refuse cleanup: {refusal:?}"
        );
        assert_eq!(
            heap::scheduler_step(&mut vm.host_context(), 0, &[]),
            Err(HeapError::MarkDenied)
        );
        assert_eq!(step_snapshot(&mut vm), before);
        assert_eq!(stage_one_cleanup(&mut vm), queue);
        stage_one_run(&mut vm);
        assert_eq!(vm.stack(), &[Value::Bool(false)]);
        assert_eq!(stage_one_cleanup(&mut vm), None);
        assert_eq!(
            step_snapshot(&mut vm).meter.mark_passes,
            before.meter.mark_passes
        );
    }
}

#[test]
fn cleanup_private_entries_leave_ownership_unchanged() {
    let (mut vm, _) = stage_one_graph(1, 2.0, 3, |_| {});
    let frame = stage_one_cancel(&mut vm);
    let userdata = heap::publish_userdata(&mut vm.host_context()).unwrap();
    let before = step_snapshot(&mut vm);
    let queue = stage_one_cleanup(&mut vm);
    let mut host = vm.host_context();
    assert!(matches!(
        heap::collect_until_published(&mut host),
        Err(HeapError::MarkActive)
    ));
    assert!(matches!(
        heap::collect_pending_finalizers(&mut host),
        Err(HeapError::MarkActive)
    ));
    assert!(matches!(
        heap::FinalizerPublication::preflight(&host, userdata),
        Err(HeapError::MarkActive)
    ));
    assert!(matches!(
        heap::take_published_pending_finalizer(&mut host, frame, 0),
        Err(HeapError::MarkActive)
    ));
    assert_eq!(heap::open_fixed_step(&mut host), Err(HeapError::MarkActive));
    assert_eq!(heap::fixed_step_idle(&mut host), Err(HeapError::MarkActive));
    assert!(matches!(
        heap::step_fixed_frames(&mut host, 1),
        Err(HeapError::MarkDenied)
    ));
    assert!(matches!(
        heap::take_published_pending_finalizer_action(&mut host, frame, &[0]),
        Err(HeapError::MarkActive)
    ));
    assert!(matches!(
        heap::retire_saved_tail_frame(&mut host, frame),
        Err(HeapError::SweepDenied)
    ));
    assert_eq!(step_snapshot(&mut vm), before);
    assert_eq!(stage_one_cleanup(&mut vm), queue);
}

#[test]
fn cleanup_full_collect_bad_then_good() {
    for packet in [0, 1, 2, 3] {
        let (mut vm, _) = stage_one_graph(
            if packet == 1 { 15 } else { 1 },
            if packet == 1 { 4.0 } else { 2.0 },
            3,
            |code| {
                match packet {
                    0 => code.roots(&[15, 15]),
                    1 | 2 => code.roots(&[15]),
                    _ => code.roots(&[]),
                }
                code.host(COLLECT);
            },
        );
        let frame = stage_one_cancel(&mut vm);
        let owner = table_local(&mut vm, 15);
        let child = table_local(&mut vm, 14);
        let orphan = table_local(&mut vm, 13);
        heap::with_heap(&mut vm.host_context(), |heap| {
            heap.set_named_edge(owner, "child", child)?;
            Ok(())
        })
        .unwrap();
        let independent = heap::publish_guest(&mut vm.host_context()).unwrap();
        let independent = table_of_value(&mut vm, &independent);
        let before = step_snapshot(&mut vm);
        let queue = stage_one_cleanup(&mut vm);
        vm.set_fuel(10_000);
        if packet < 2 {
            assert_host_error(
                &mut vm,
                if packet == 0 {
                    "duplicate root"
                } else {
                    "root capacity"
                },
            );
            assert_eq!(step_snapshot(&mut vm), before);
            assert_eq!(stage_one_cleanup(&mut vm), queue);
        } else {
            if packet == 2 {
                stage_one_run(&mut vm);
            } else {
                assert_eq!(gc_apply(&mut vm, "collect", 0.0), Value::Float(0.0));
            }
            let after = step_snapshot(&mut vm);
            assert_eq!(after.frame, Some(frame));
            assert_eq!(after.stats.collections, before.stats.collections + 1);
            assert_eq!(after.meter.mark_passes, before.meter.mark_passes + 1);
            assert_eq!(
                stage_one_cleanup(&mut vm),
                None,
                "full collect drains the queue"
            );
            assert!(!table_alive(&mut vm, independent));
            assert_eq!(table_alive(&mut vm, owner), packet == 2);
            assert_eq!(table_alive(&mut vm, child), packet == 2);
            assert!(table_alive(&mut vm, orphan));
        }
    }
}

// Use the real packet decoder for the installed scheduler's budget seam.
fn stage_one_budget(vm: &mut Vm, lim: u64) -> heap::SchedulerPulse {
    scheduler_budget_packet(vm, lim, Vec::new())
}

fn scheduler_budget_packet(vm: &mut Vm, lim: u64, values: Vec<Value>) -> heap::SchedulerPulse {
    let mut host = vm.host_context();
    let packet = crate::host_owner::step_root_tables(&host, &Value::array(values)).unwrap();
    heap::scheduler_run_with_roots(
        &mut host,
        lim,
        crate::host_owner::SchedulerRoots::Exact(&packet),
        None,
        true,
        true,
    )
    .unwrap()
}

#[test]
fn cleanup_step_charges_one_edge_per_unit() {
    let (mut vm, _) = stage_one_graph(1, 2.0, 3, |_| {});
    stage_one_cancel(&mut vm);
    let chain = stage_one_cleanup(&mut vm).unwrap();
    let before = step_snapshot(&mut vm);
    assert_eq!(
        stage_one_budget(&mut vm, 1),
        heap::SchedulerPulse::CleanupOnly { removed: 1 }
    );
    let middle = stage_one_cleanup(&mut vm).unwrap();
    assert_eq!((middle.0, middle.2), (chain.0, chain.2));
    assert_ne!(middle.1, chain.1);
    assert_ne!(middle.1, middle.2);
    let mut meter = before.meter;
    meter.scheduler_cleanup_edges += 1;
    assert_eq!(step_snapshot(&mut vm).meter, meter);
    assert_eq!(
        stage_one_budget(&mut vm, 9),
        heap::SchedulerPulse::CleanupOnly { removed: 2 }
    );
    meter.scheduler_cleanup_edges += 2;
    let after = step_snapshot(&mut vm);
    assert_eq!(after.meter, meter);
    assert_eq!(after.stats, before.stats);
    assert!(after.mark.is_none() && after.tail.is_none());
    assert_eq!(stage_one_cleanup(&mut vm), None);
    println!("{chain:?} -> {middle:?} -> none; removed 1 + 2");
}

#[test]
fn cleanup_zero_budget_and_no_reentry() {
    let (mut vm, _) = stage_one_graph(1, 2.0, 3, |code| {
        code.step(Value::Float(-1.0), &[15]);
    });
    stage_one_cancel(&mut vm);
    gc_apply(&mut vm, "setstepmul", 0.0);
    let before = step_snapshot(&mut vm);
    let chain = stage_one_cleanup(&mut vm);
    assert_eq!(
        stage_one_budget(&mut vm, 0),
        heap::SchedulerPulse::Paused {
            progressed: false,
            remaining: 0
        }
    );
    assert_eq!(stage_one_cleanup(&mut vm), chain);
    assert_eq!(step_snapshot(&mut vm), before);
    stage_one_run(&mut vm);
    assert_eq!(vm.stack(), &[Value::Bool(false)]);
    assert_eq!(stage_one_cleanup(&mut vm), None);
    let after = step_snapshot(&mut vm);
    let mut meter = before.meter;
    meter.scheduler_cleanup_edges += 3;
    assert_eq!(after.meter, meter);
    assert_eq!(after.stats, before.stats);
    assert!(after.mark.is_none() && after.tail.is_none());
    let debt = before.record.debt + after.record.logical_total;
    if debt >= 1024 {
        assert_eq!(
            (after.record.threshold, after.record.debt),
            (after.record.logical_total, debt - 1024)
        );
    } else {
        assert_eq!(
            (after.record.threshold, after.record.debt),
            (after.record.logical_total + 1024, debt)
        );
    }
    println!(
        "zero budget unchanged; unlimited cleanup removed 3; debt {debt} settled once: {:?}",
        after.record
    );
}

#[test]
fn cleanup_allocation_pulse_then_first_write() {
    for mode in ["due", "full", "stopped", "not-due", "large-due"] {
        let large_due = mode == "large-due";
        let due = mode == "due" || large_due;
        let (mut vm, _) = stage_one_graph(
            if mode == "full" { 15 } else { 1 },
            if mode == "full" { 4.0 } else { 2.0 },
            3,
            |code| {
                code.safepoint(16, if large_due { &[15] } else { &[] });
                code.edge(16, Value::Float(1.0), Value::Float(7.0));
                code.ignore();
                code.load(16);
                code.constant(Value::Float(1.0));
                code.host(READ_NUMBER);
                code.op(OpCode::Stloc, 17);
                if large_due {
                    code.load(17);
                } else {
                    code.step(Value::Float(0.0), &[16]);
                }
            },
        );
        stage_one_cancel(&mut vm);
        if large_due {
            let root = table_local(&mut vm, 15);
            // Cross the same occupied-edge boundary as
            // allocation_safepoint_respects_the_exact_occupied_edge_limit.
            // Scalar entries added after cancellation do not extend the deferred chain.
            heap::with_heap(&mut vm.host_context(), |heap| {
                let extra = heap::SAFEPOINT_GRAPH_EDGE_BOUND + 1 - heap.stats().edge_slots;
                for key in 1..=extra {
                    heap.set_number_scalar(root, f64::from(key), Value::Float(1.0))?;
                }
                Ok(())
            })
            .unwrap();
        }
        match mode {
            "due" | "large-due" => {
                gc_apply(&mut vm, "restart", 0.0);
            }
            "stopped" => {
                gc_apply(&mut vm, "stop", 0.0);
            }
            "not-due" => {
                gc_apply(&mut vm, "setpause", 1000.0);
                gc_apply(&mut vm, "restart", -1.0);
            }
            _ => {}
        }
        let allocation_ip = stage_one_call_ips(&vm, SAFEPOINT, 1)[0];
        advance_to_fuel_ip(&mut vm, allocation_ip);
        let before = step_snapshot(&mut vm);
        let chain = stage_one_cleanup(&mut vm);
        let trigger = safepoint_progress(&mut vm);
        if large_due {
            let root = table_local(&mut vm, 15);
            let (_, head, tail) = chain.expect("the cancelled mark has deferred edges");
            assert!(head.is_some() && tail.is_some() && head != tail);
            assert!(before.mark.is_none() && before.tail.is_none() && !before.accounting.1);
            assert!(before.record.lim() > 3, "the pulse has spare budget");
            heap::with_heap(&mut vm.host_context(), |heap| {
                let bound = heap.safepoint_work_bound();
                assert_eq!(bound.edge_records, heap::SAFEPOINT_GRAPH_EDGE_BOUND + 1);
                assert!(bound.slot_records < heap::SAFEPOINT_GRAPH_SLOT_BOUND);
                assert_eq!(heap.free_slot_count(), 0);
                assert!(heap.safepoint_direct_edge_room());
                assert!(matches!(
                    heap.safepoint_pulse_preflight(),
                    Err(HeapError::MarkDenied)
                ));
                assert!(!heap.scheduler_finalizer_open());
                assert!(heap.scheduler_due());
                heap.safepoint_roots_fit(&[root])
            })
            .expect("the packet and result fit despite the ordinary mark work bound");
        }
        if mode == "full" {
            vm.set_fuel(10_000);
            assert_host_error(&mut vm, "root capacity");
            assert_eq!(step_snapshot(&mut vm), before);
            assert_eq!(stage_one_cleanup(&mut vm), chain);
            assert_eq!(safepoint_progress(&mut vm), trigger);
            continue;
        }
        advance_to_fuel_ip(&mut vm, allocation_ip + 4);
        let issued = vm.stack().last().expect("issued allocation result").clone();
        let result = table_of_value(&mut vm, &issued);
        assert_eq!(safepoint_progress(&mut vm), trigger + 1);
        assert_eq!(
            stage_one_cleanup(&mut vm),
            if due { None } else { chain },
            "{mode}: deferred cleanup after the allocation pulse"
        );
        let after = step_snapshot(&mut vm);
        assert_eq!(after.record.threshold, before.record.threshold);
        assert_eq!(after.record.debt, before.record.debt);
        assert_eq!(after.stats.collections, before.stats.collections);
        assert_eq!(after.meter.mark_passes, before.meter.mark_passes);
        let removed = if due { 3 } else { 0 };
        assert_eq!(
            after.meter.scheduler_cleanup_edges - before.meter.scheduler_cleanup_edges,
            removed
        );
        if large_due {
            let mut meter = before.meter;
            meter.scheduler_cleanup_edges += removed;
            assert_eq!(after.meter, meter, "only deferred cleanup may do work");
            assert!(after.mark.is_none() && after.tail.is_none() && !after.accounting.1);
            assert_eq!(after.frame, before.frame);
            assert_eq!(after.resources, before.resources + 1);
            assert_eq!(
                after.stats,
                HeapStats {
                    live_nodes: before.stats.live_nodes + 1,
                    node_slots: before.stats.node_slots + 1,
                    peak_nodes: before.stats.peak_nodes.max(before.stats.node_slots + 1),
                    ..before.stats
                }
            );
            assert_eq!(after.record, before.record);
        }

        let read_ip = stage_one_call_ips(&vm, READ_NUMBER, 2)[0];
        advance_to_fuel_ip(&mut vm, read_ip + 4);
        assert_eq!(table_local(&mut vm, 16), result);
        assert_eq!(vm.stack().last(), Some(&Value::Float(7.0)));
        if large_due {
            stage_one_run(&mut vm);
            assert_eq!(vm.stack(), &[Value::Float(7.0)]);
            assert!(table_alive(&mut vm, result));
            println!(
                "large-due: {} occupied edges, budget {}, first write read back 7",
                before.stats.edge_slots,
                before.record.lim()
            );
        }
        if mode == "due" {
            gc_apply(&mut vm, "setstepmul", 0.0);
            stage_one_run(&mut vm);
            assert_eq!(vm.stack(), &[Value::Bool(true)]);
            assert!(table_alive(&mut vm, result));
            assert_eq!(
                step_snapshot(&mut vm).meter.mark_passes,
                before.meter.mark_passes + 1
            );
        }
        println!(
            "{mode}: {chain:?}; cleanup removals {}, trigger {}",
            after.meter.scheduler_cleanup_edges - before.meter.scheduler_cleanup_edges,
            trigger + 1
        );
    }
}

fn stage_one_call_ips(vm: &Vm, import: u16, arity: u8) -> Vec<usize> {
    let mut calls = Vec::new();
    let code = &vm.program().code;
    let mut ip = 0;
    let [lo, hi] = import.to_le_bytes();
    while ip < code.len() {
        let op = OpCode::try_from(code[ip]).unwrap();
        let next = ip + 1 + op.operand_len();
        if op == OpCode::Call && code[ip + 1..next] == [lo, hi, arity] {
            calls.push(ip);
        }
        ip = next;
    }
    calls
}

#[test]
fn strict_source_new_table_refuses_when_the_scope_resource_table_is_full() {
    // A real `.lua` file through Core, run against a scope registry that is
    // already full, so the refusal is the product push_resource limit rather
    // than a hand-built Code program or an injected fault.
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-new-table/resource-limit.lua");
    let compiled = vm::compile_source_file_with_options(
        &path,
        pd_vm_compat_frontends::strict_lua_compile_options().unwrap(),
    )
    .unwrap();
    let program = compiled.program.with_local_count(compiled.locals);
    let mut vm = Vm::new_with_jit_config(
        program,
        vm::JitConfig {
            enabled: false,
            ..Default::default()
        },
    );
    let mut registry = HostFunctionRegistry::empty();
    register(&mut registry).unwrap();
    registry.bind_vm_cached(&mut vm).unwrap();
    install(&mut vm, Collection::Enabled).unwrap();
    let before = heap_stats(&mut vm);
    let filled = {
        let mut host = vm.host_context();
        fill_resource_table(&mut host, vm::resource::handle::DEFAULT_MAX_RESOURCES);
        host.resource_count()
    };
    assert_eq!(filled, vm::resource::handle::DEFAULT_MAX_RESOURCES);
    let error = vm
        .run()
        .expect_err("a full scope resource table must refuse the source NewTable");
    assert!(
        matches!(&error, VmError::HostError(message) if message.contains("resource_limit_exceeded")),
        "the refusal must be the real push_resource limit, got {error:?}"
    );
    assert!(
        vm.stack()
            .iter()
            .all(|value| !matches!(value, Value::Array(_))),
        "the refused source NewTable leaves no carrier on the guest stack"
    );
    let after = heap_stats(&mut vm);
    assert_eq!(
        after.live_nodes, before.live_nodes,
        "the refused reservation leaves no live node"
    );
    assert_eq!(
        after.live_roots, before.live_roots,
        "the refused reservation adds no root"
    );
    assert_eq!(
        after.live_edges, before.live_edges,
        "the refused reservation adds no edge"
    );
}

#[test]
fn strict_source_table_pack_refuses_when_the_edge_capacity_is_full() {
    // Part A: Initialization boundary on ordinary source `strict-pack-text.lua`
    // under cap2. Verify the refusal happens at `_G` raw-set (`lua_table::set`,
    // since `execute.rs::raw_set_field` invokes `table_runtime::SET` directly)
    // BEFORE table library / body / `table.pack`, and the two occupied edges
    // are exact `anchor -> global` hold and `global._ENV == global` self-link.
    {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/luajit/strict-pack-text.lua");
        let compiled = vm::compile_source_file_with_options(
            &path,
            pd_vm_compat_frontends::strict_lua_compile_options().unwrap(),
        )
        .unwrap();
        let program = compiled.program.with_local_count(compiled.locals);
        let mut vm = Vm::new_with_jit_config(
            program,
            vm::JitConfig {
                enabled: false,
                ..Default::default()
            },
        );
        let mut registry = HostFunctionRegistry::empty();
        register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut vm).unwrap();
        install(&mut vm, Collection::Enabled).unwrap();
        {
            let mut host = vm.host_context();
            let heap = host.scope_state_mut::<LuaHeap>().unwrap();
            let mut limits = heap.limits_for_test();
            limits.edges = 2;
            heap.constrain_capture_limits(limits);
        }
        vm.set_fuel(1_000);
        let error = vm
            .run()
            .expect_err("cap2 must refuse strict-pack-text.lua during _G initialization");
        assert!(
            matches!(&error, VmError::HostError(message) if message.contains("lua heap edge capacity")),
            "expected real edge capacity limit during _G init, got {error:?}"
        );
        let fail_ip = vm.ip();
        let failing_import = decoded_call_import_at_ip(vm.program(), fail_ip)
            .expect("failing IP must decode to a host Call instruction");
        // `execute.rs::raw_set_field` lowers builtin `_ENV`/`_G` writes directly
        // to `table_runtime::SET` (`lua_table::set`) rather than `lua_call::guest_set`.
        assert_eq!(
            failing_import, "lua_table::set",
            "cap2 source refusal must occur at _G lua_table::set, not {failing_import}"
        );
        let stdlib_ips = decoded_call_ips_for_import(vm.program(), "lua_call::stdlib_call");
        assert!(
            !stdlib_ips.is_empty() && stdlib_ips.iter().all(|ip| fail_ip < *ip),
            "source cap2 refusal at ip={fail_ip} must precede every lua_call::stdlib_call ({stdlib_ips:?})"
        );
        let after = heap_stats(&mut vm);
        assert_eq!(
            after.live_nodes, 2,
            "init boundary holds anchor + global _ENV"
        );
        assert_eq!(
            after.live_roots, 1,
            "init boundary holds one anchor root frame"
        );
        assert_eq!(after.live_edges, 2, "init boundary occupies exact 2 edges");
        assert_eq!(
            after.edge_slots, 2,
            "init boundary occupies exact 2 edge slots"
        );
        let anchor = super::host_owner::table_runtime::anchor_table(&mut vm)
            .expect("anchor must exist after _ENV creation");
        let leased = super::host_owner::table_runtime::leased_tables(&mut vm);
        assert_eq!(
            leased.len(),
            1,
            "only global _ENV table may be leased on anchor, got {leased:?}"
        );
        let (global, lease_count) = leased[0];
        assert_ne!(
            global, anchor,
            "leased global table must be distinct from anchor"
        );
        assert!(
            lease_count >= 1,
            "global table must hold an active anchor lease"
        );
        let mut host = vm.host_context();
        let env_self = heap::with_heap(&mut host, |h| {
            h.read_guest(global, &heap::GuestKey::Bytes(b"_ENV".to_vec()))
        })
        .unwrap();
        assert_eq!(
            env_self,
            heap::StoredField::Table(global),
            "second occupied edge must be global._ENV -> global self-link"
        );
        for absent_key in [&b"_G"[..], &b"_VERSION"[..], &b"table"[..]] {
            let found = heap::with_heap(&mut host, |h| {
                h.read_guest(global, &heap::GuestKey::Bytes(absent_key.to_vec()))
            })
            .unwrap();
            assert_eq!(
                found,
                heap::StoredField::Absent,
                "key {:?} must be absent after _G init refusal",
                std::str::from_utf8(absent_key)
            );
        }
    }

    // Part B1 & B2: Real minimal Core caller invoking
    // `lua_call::stdlib_call(OP_TABLE_PACK, pack)` with the exact fixture
    // payload `(nil, '', 7, '猫', 'a\0b', nil)` under fresh heap cap2,
    // tested on independent fresh raw `Vm::run()` and `Collection::run_vm()` VMs.
    let fixture_args = vec![
        PackArg::Nil,
        PackArg::Bytes(b"".to_vec()),
        PackArg::Number(7.0),
        PackArg::Bytes("猫".as_bytes().to_vec()),
        PackArg::Bytes(b"a\0b".to_vec()),
        PackArg::Nil,
    ];
    for use_collection_wrapper in [false, true] {
        let (mut vm, stdlib_call_ip) = build_minimal_pack_caller(&fixture_args);
        advance_to_exact_ip(&mut vm, stdlib_call_ip);
        {
            let mut host = vm.host_context();
            let heap = host.scope_state_mut::<LuaHeap>().unwrap();
            let mut limits = heap.limits_for_test();
            limits.edges = 2;
            heap.constrain_capture_limits(limits);
        }
        let before_stats = heap_stats(&mut vm);
        let before_leases = super::host_owner::table_runtime::lease_total(&mut vm);
        let before_resources = vm.execution_scope().resources().len();
        assert!(super::host_owner::table_runtime::anchor_table(&mut vm).is_none());
        vm.set_fuel(1_000);
        let error = if use_collection_wrapper {
            Collection::run_vm(&mut vm, None)
        } else {
            vm.run()
        }
        .expect_err("cap2 must refuse fixture OP_TABLE_PACK");
        assert!(
            matches!(&error, VmError::HostError(message) if message.contains("lua heap edge capacity")),
            "wrapper={use_collection_wrapper} expected real edge capacity error, got {error:?}"
        );
        let after_stats = heap_stats(&mut vm);
        let after_leases = super::host_owner::table_runtime::lease_total(&mut vm);
        let after_resources = vm.execution_scope().resources().len();
        assert_eq!(
            after_stats.live_nodes, before_stats.live_nodes,
            "wrapper={use_collection_wrapper} refused OP_TABLE_PACK leaked live_nodes"
        );
        assert_eq!(
            after_stats.live_edges, before_stats.live_edges,
            "wrapper={use_collection_wrapper} refused OP_TABLE_PACK leaked live_edges"
        );
        assert_eq!(
            after_stats.edge_slots, before_stats.edge_slots,
            "wrapper={use_collection_wrapper} refused OP_TABLE_PACK leaked edge_slots"
        );
        assert_eq!(
            after_stats.live_roots, before_stats.live_roots,
            "wrapper={use_collection_wrapper} refused OP_TABLE_PACK leaked live_roots"
        );
        assert_eq!(
            after_leases, before_leases,
            "wrapper={use_collection_wrapper} refused OP_TABLE_PACK leaked table leases"
        );
        assert_eq!(
            after_resources, before_resources,
            "wrapper={use_collection_wrapper} refused OP_TABLE_PACK leaked Core resources/table tokens"
        );
        assert!(
            super::host_owner::table_runtime::anchor_table(&mut vm).is_none(),
            "wrapper={use_collection_wrapper} refused OP_TABLE_PACK leaked fresh anchor"
        );
    }

    // Part B3: Existing input table identity & fields survive cap refusal on
    // both raw `Vm::run()` and `Collection::run_vm()`.
    for use_collection_wrapper in [false, true] {
        let (mut vm, stdlib_call_ip, existing, existing_token) =
            build_pack_caller_with_existing_table(&[
                PackArg::ExistingTable(2),
                PackArg::Number(7.0),
            ]);
        advance_to_exact_ip(&mut vm, stdlib_call_ip);
        {
            let mut host = vm.host_context();
            let heap = host.scope_state_mut::<LuaHeap>().unwrap();
            let mut limits = heap.limits_for_test();
            // anchor->existing (1) + existing.keep (1) = 2 occupied; cap3 leaves 1 edge,
            // insufficient for pack (hold + 2 fields + n = 4 edges).
            limits.edges = 3;
            heap.constrain_capture_limits(limits);
        }
        let before_stats = heap_stats(&mut vm);
        let before_leases = super::host_owner::table_runtime::lease_total(&mut vm);
        let before_existing_leases =
            super::host_owner::table_runtime::table_lease_count(&mut vm, existing);
        let before_resources = vm.execution_scope().resources().len();
        vm.set_fuel(1_000);
        let error = if use_collection_wrapper {
            Collection::run_vm(&mut vm, None)
        } else {
            vm.run()
        }
        .expect_err("cap3 with 2 occupied edges must refuse 4-edge OP_TABLE_PACK");
        assert!(
            matches!(&error, VmError::HostError(message) if message.contains("lua heap edge capacity")),
            "wrapper={use_collection_wrapper} expected edge capacity error, got {error:?}"
        );
        let after_stats = heap_stats(&mut vm);
        assert_eq!(after_stats.live_nodes, before_stats.live_nodes);
        assert_eq!(after_stats.live_edges, before_stats.live_edges);
        assert_eq!(after_stats.edge_slots, before_stats.edge_slots);
        if !use_collection_wrapper {
            assert_eq!(after_stats.live_roots, before_stats.live_roots);
            assert_eq!(
                super::host_owner::table_runtime::lease_total(&mut vm),
                before_leases
            );
            assert_eq!(
                super::host_owner::table_runtime::table_lease_count(&mut vm, existing),
                before_existing_leases
            );
            assert_eq!(vm.execution_scope().resources().len(), before_resources);
        }
        assert!(table_token_is_open(&mut vm, existing_token));
        let kept = heap::with_heap(&mut vm.host_context(), |h| {
            h.read_guest(existing, &heap::GuestKey::Bytes(b"keep".to_vec()))
        })
        .unwrap();
        assert_eq!(kept, heap::StoredField::Scalar(Value::Float(42.0)));
    }

    // Part B4: Empty `table.pack()` cap2 POSITIVE boundary (hold + n == 2 edges).
    {
        let (mut vm, stdlib_call_ip) = build_minimal_pack_caller(&[]);
        advance_to_exact_ip(&mut vm, stdlib_call_ip);
        {
            let mut host = vm.host_context();
            let heap = host.scope_state_mut::<LuaHeap>().unwrap();
            let mut limits = heap.limits_for_test();
            limits.edges = 2;
            heap.constrain_capture_limits(limits);
        }
        vm.set_fuel(1_000);
        let status = vm
            .run()
            .expect("empty table.pack() must succeed at exact cap2 (hold + n = 2 edges)");
        assert_eq!(status, VmStatus::Halted);
        let after = heap_stats(&mut vm);
        assert_eq!(after.live_nodes, 2, "anchor + packed table");
        assert_eq!(after.live_roots, 1, "anchor root frame");
        assert_eq!(after.live_edges, 2, "anchor hold + n field");
        assert_eq!(after.edge_slots, 2);
        let packed = completion_first_table(&mut vm);
        let mut host = vm.host_context();
        let n_field = heap::with_heap(&mut host, |h| {
            h.read_guest(packed, &heap::GuestKey::Bytes(b"n".to_vec()))
        })
        .unwrap();
        assert_eq!(n_field, heap::StoredField::Scalar(Value::Float(0.0)));
        let border = heap::with_heap(&mut host, |h| h.raw_border(packed)).unwrap();
        assert_eq!(border, 0.0);
    }

    // Part B5: Representative successful pack preserving nil holes, empty string,
    // number, UTF-8, NUL bytes, and existing table object identity.
    {
        let (mut vm, stdlib_call_ip, existing, existing_token) =
            build_pack_caller_with_existing_table(&[
                PackArg::Nil,
                PackArg::Bytes(b"".to_vec()),
                PackArg::Number(7.0),
                PackArg::Bytes("猫".as_bytes().to_vec()),
                PackArg::Bytes(b"a\0b".to_vec()),
                PackArg::ExistingTable(2),
                PackArg::Nil,
            ]);
        advance_to_exact_ip(&mut vm, stdlib_call_ip);
        vm.set_fuel(1_000);
        let status = vm.run().expect("representative OP_TABLE_PACK must succeed");
        assert_eq!(status, VmStatus::Halted);
        let packed = completion_first_table(&mut vm);
        assert!(table_token_is_open(&mut vm, existing_token));
        let mut host = vm.host_context();
        assert_eq!(
            heap::with_heap(&mut host, |h| {
                h.read_guest(packed, &heap::GuestKey::Bytes(b"n".to_vec()))
            })
            .unwrap(),
            heap::StoredField::Scalar(Value::Float(7.0))
        );
        assert_eq!(
            heap::with_heap(&mut host, |h| h
                .read_guest(packed, &heap::GuestKey::Number(1.0)))
            .unwrap(),
            heap::StoredField::Absent
        );
        assert_eq!(
            heap::with_heap(&mut host, |h| h
                .read_guest(packed, &heap::GuestKey::Number(2.0)))
            .unwrap(),
            heap::StoredField::Scalar(Value::bytes(b"".to_vec()))
        );
        assert_eq!(
            heap::with_heap(&mut host, |h| h
                .read_guest(packed, &heap::GuestKey::Number(3.0)))
            .unwrap(),
            heap::StoredField::Scalar(Value::Float(7.0))
        );
        assert_eq!(
            heap::with_heap(&mut host, |h| h
                .read_guest(packed, &heap::GuestKey::Number(4.0)))
            .unwrap(),
            heap::StoredField::Scalar(Value::bytes("猫".as_bytes().to_vec()))
        );
        assert_eq!(
            heap::with_heap(&mut host, |h| h
                .read_guest(packed, &heap::GuestKey::Number(5.0)))
            .unwrap(),
            heap::StoredField::Scalar(Value::bytes(b"a\0b".to_vec()))
        );
        assert_eq!(
            heap::with_heap(&mut host, |h| h
                .read_guest(packed, &heap::GuestKey::Number(6.0)))
            .unwrap(),
            heap::StoredField::Table(existing)
        );
        assert_eq!(
            heap::with_heap(&mut host, |h| h
                .read_guest(packed, &heap::GuestKey::Number(7.0)))
            .unwrap(),
            heap::StoredField::Absent
        );
    }

    // Part B6: `occupied > limit` refusal (no remaining-capacity underflow).
    for args in [Vec::new(), vec![PackArg::Number(7.0)]] {
        let (mut vm, stdlib_call_ip, existing, existing_token) =
            build_pack_caller_with_existing_table(&args);
        advance_to_exact_ip(&mut vm, stdlib_call_ip);
        {
            let mut host = vm.host_context();
            heap::with_heap(&mut host, |h| {
                h.write_guest_scalar(
                    existing,
                    &heap::GuestKey::Bytes(b"extra".to_vec()),
                    Value::Float(99.0),
                )
            })
            .unwrap();
            // occupied_edges == 3 > limits.edges == 2
            let heap = host.scope_state_mut::<LuaHeap>().unwrap();
            let mut limits = heap.limits_for_test();
            limits.edges = 2;
            heap.constrain_capture_limits(limits);
        }
        let before_stats = heap_stats(&mut vm);
        assert_eq!(before_stats.edge_slots, 3);
        let before_leases = super::host_owner::table_runtime::lease_total(&mut vm);
        let before_resources = vm.execution_scope().resources().len();
        vm.set_fuel(1_000);
        let error = vm
            .run()
            .expect_err("occupied_edges > limits.edges must refuse without underflow");
        assert!(
            matches!(&error, VmError::HostError(message) if message.contains("lua heap edge capacity")),
            "expected edge capacity error on occupied>limit, got {error:?}"
        );
        let after_stats = heap_stats(&mut vm);
        assert_eq!(after_stats.live_nodes, before_stats.live_nodes);
        assert_eq!(after_stats.live_edges, before_stats.live_edges);
        assert_eq!(after_stats.edge_slots, before_stats.edge_slots);
        assert_eq!(after_stats.live_roots, before_stats.live_roots);
        assert_eq!(
            super::host_owner::table_runtime::lease_total(&mut vm),
            before_leases
        );
        assert_eq!(vm.execution_scope().resources().len(), before_resources);
        assert!(table_token_is_open(&mut vm, existing_token));
    }

    // Part B7: One remaining Core resource slot permits the new `lua.table` token
    // but fails `CompletionCarrier` publication with `resource_limit_exceeded`.
    // Tested on independent fresh raw `Vm::run()` and `Collection::run_vm()` VMs
    // (both fresh anchor and existing-input table cases), without lowering heap
    // edge limits or dropping filler resources.
    for use_collection_wrapper in [false, true] {
        let (mut vm, stdlib_call_ip) = build_minimal_pack_caller(&fixture_args);
        advance_to_exact_ip(&mut vm, stdlib_call_ip);
        let fillers = fill_resource_table_leaving(&mut vm, 1);
        let before_stats = heap_stats(&mut vm);
        let before_leases = super::host_owner::table_runtime::lease_total(&mut vm);
        let before_resources = vm.execution_scope().resources().len();
        assert_eq!(
            before_resources + 1,
            vm::resource::handle::DEFAULT_MAX_RESOURCES,
            "exactly one Core resource slot must remain before OP_TABLE_PACK"
        );
        assert!(super::host_owner::table_runtime::anchor_table(&mut vm).is_none());
        vm.set_fuel(1_000);
        let error = if use_collection_wrapper {
            Collection::run_vm(&mut vm, None)
        } else {
            vm.run()
        }
        .expect_err("one remaining resource slot must fail CompletionCarrier publication");
        assert!(
            matches!(&error, VmError::HostError(message) if message.contains("resource_limit_exceeded")),
            "wrapper={use_collection_wrapper} expected real resource_limit_exceeded at completion handoff, got {error:?}"
        );
        let after_stats = heap_stats(&mut vm);
        let after_leases = super::host_owner::table_runtime::lease_total(&mut vm);
        let after_resources = vm.execution_scope().resources().len();
        assert_eq!(
            after_stats.live_nodes, before_stats.live_nodes,
            "wrapper={use_collection_wrapper} one-slot completion failure leaked live_nodes (before={before_stats:?} after={after_stats:?} before_res={before_resources} after_res={after_resources})"
        );
        assert_eq!(
            after_stats.live_edges, before_stats.live_edges,
            "wrapper={use_collection_wrapper} one-slot completion failure leaked live_edges"
        );
        assert_eq!(
            after_stats.edge_slots, before_stats.edge_slots,
            "wrapper={use_collection_wrapper} one-slot completion failure leaked edge_slots"
        );
        assert_eq!(
            after_stats.live_roots, before_stats.live_roots,
            "wrapper={use_collection_wrapper} one-slot completion failure leaked live_roots"
        );
        assert_eq!(
            after_leases, before_leases,
            "wrapper={use_collection_wrapper} one-slot completion failure leaked table leases"
        );
        assert_eq!(
            after_resources, before_resources,
            "wrapper={use_collection_wrapper} one-slot completion failure leaked lua.table resource token"
        );
        assert!(
            super::host_owner::table_runtime::anchor_table(&mut vm).is_none(),
            "wrapper={use_collection_wrapper} one-slot completion failure leaked fresh anchor"
        );
        assert!(
            fillers.iter().all(|raw| quota_fill_is_open(&mut vm, *raw)),
            "wrapper={use_collection_wrapper} filler resources must stay intact"
        );
    }

    for use_collection_wrapper in [false, true] {
        let (mut vm, stdlib_call_ip, existing, existing_token) =
            build_pack_caller_with_existing_table(&[
                PackArg::ExistingTable(2),
                PackArg::Number(7.0),
            ]);
        advance_to_exact_ip(&mut vm, stdlib_call_ip);
        let fillers = fill_resource_table_leaving(&mut vm, 1);
        let before_stats = heap_stats(&mut vm);
        let before_leases = super::host_owner::table_runtime::lease_total(&mut vm);
        let before_existing_leases =
            super::host_owner::table_runtime::table_lease_count(&mut vm, existing);
        let before_resources = vm.execution_scope().resources().len();
        assert_eq!(
            before_resources + 1,
            vm::resource::handle::DEFAULT_MAX_RESOURCES
        );
        vm.set_fuel(1_000);
        let error = if use_collection_wrapper {
            Collection::run_vm(&mut vm, None)
        } else {
            vm.run()
        }
        .expect_err("one remaining resource slot with existing input must fail CompletionCarrier publication");
        assert!(
            matches!(&error, VmError::HostError(message) if message.contains("resource_limit_exceeded")),
            "wrapper={use_collection_wrapper} expected resource_limit_exceeded, got {error:?}"
        );
        let after_stats = heap_stats(&mut vm);
        let after_resources = vm.execution_scope().resources().len();
        assert_eq!(
            after_stats.live_nodes, before_stats.live_nodes,
            "wrapper={use_collection_wrapper} existing-input one-slot failure leaked live_nodes"
        );
        assert_eq!(
            after_stats.live_edges, before_stats.live_edges,
            "wrapper={use_collection_wrapper} existing-input one-slot failure leaked live_edges"
        );
        assert_eq!(
            after_stats.edge_slots, before_stats.edge_slots,
            "wrapper={use_collection_wrapper} existing-input one-slot failure leaked edge_slots"
        );
        if !use_collection_wrapper {
            assert_eq!(after_stats.live_roots, before_stats.live_roots);
            assert_eq!(
                super::host_owner::table_runtime::lease_total(&mut vm),
                before_leases
            );
            assert_eq!(
                super::host_owner::table_runtime::table_lease_count(&mut vm, existing),
                before_existing_leases
            );
            assert_eq!(after_resources, before_resources);
        } else {
            // Wrapper frame cleanup closes guest carriers (PackCarrier + local table shell),
            // never the leaked table token; verify the new table token was NOT left behind.
            assert!(
                after_resources <= before_resources,
                "wrapper={use_collection_wrapper} leaked resource slot: before={before_resources} after={after_resources}"
            );
        }
        assert!(table_token_is_open(&mut vm, existing_token));
        assert!(fillers.iter().all(|raw| quota_fill_is_open(&mut vm, *raw)));
        let kept = heap::with_heap(&mut vm.host_context(), |h| {
            h.read_guest(existing, &heap::GuestKey::Bytes(b"keep".to_vec()))
        })
        .unwrap();
        assert_eq!(kept, heap::StoredField::Scalar(Value::Float(42.0)));
    }

    // Part B8: Zero remaining Core resource slots cleanly refuses table token
    // publication with `resource_limit_exceeded` and zero leaked state.
    for use_collection_wrapper in [false, true] {
        let (mut vm, stdlib_call_ip) = build_minimal_pack_caller(&fixture_args);
        advance_to_exact_ip(&mut vm, stdlib_call_ip);
        let fillers = fill_resource_table_leaving(&mut vm, 0);
        let before_stats = heap_stats(&mut vm);
        let before_leases = super::host_owner::table_runtime::lease_total(&mut vm);
        let before_resources = vm.execution_scope().resources().len();
        assert_eq!(
            before_resources,
            vm::resource::handle::DEFAULT_MAX_RESOURCES
        );
        vm.set_fuel(1_000);
        let error = if use_collection_wrapper {
            Collection::run_vm(&mut vm, None)
        } else {
            vm.run()
        }
        .expect_err("zero remaining resource slots must fail table token publication");
        assert!(
            matches!(&error, VmError::HostError(message) if message.contains("resource_limit_exceeded")),
            "wrapper={use_collection_wrapper} expected resource_limit_exceeded at zero slots, got {error:?}"
        );
        let after_stats = heap_stats(&mut vm);
        assert_eq!(after_stats.live_nodes, before_stats.live_nodes);
        assert_eq!(after_stats.live_edges, before_stats.live_edges);
        assert_eq!(after_stats.edge_slots, before_stats.edge_slots);
        assert_eq!(after_stats.live_roots, before_stats.live_roots);
        assert_eq!(
            super::host_owner::table_runtime::lease_total(&mut vm),
            before_leases
        );
        assert_eq!(vm.execution_scope().resources().len(), before_resources);
        assert!(super::host_owner::table_runtime::anchor_table(&mut vm).is_none());
        assert!(fillers.iter().all(|raw| quota_fill_is_open(&mut vm, *raw)));
    }

    // Part B9: Two remaining Core resource slots (exact budget for new `lua.table`
    // token + `CompletionCarrier`) succeed on both fresh-anchor and existing-input
    // `OP_TABLE_PACK` calls, preserving arity, bytes, and checked identity.
    {
        let (mut vm, stdlib_call_ip) = build_minimal_pack_caller(&fixture_args);
        advance_to_exact_ip(&mut vm, stdlib_call_ip);
        let fillers = fill_resource_table_leaving(&mut vm, 2);
        let before_resources = vm.execution_scope().resources().len();
        assert_eq!(
            before_resources + 2,
            vm::resource::handle::DEFAULT_MAX_RESOURCES
        );
        vm.set_fuel(1_000);
        let status = vm
            .run()
            .expect("two remaining resource slots must succeed for OP_TABLE_PACK");
        assert_eq!(status, VmStatus::Halted);
        assert_eq!(
            vm.execution_scope().resources().len(),
            vm::resource::handle::DEFAULT_MAX_RESOURCES,
            "two-slot pack must consume exact 2 slots (lua.table token + CompletionCarrier)"
        );
        assert!(fillers.iter().all(|raw| quota_fill_is_open(&mut vm, *raw)));
        let packed = completion_first_table(&mut vm);
        let mut host = vm.host_context();
        assert_eq!(
            heap::with_heap(&mut host, |h| {
                h.read_guest(packed, &heap::GuestKey::Bytes(b"n".to_vec()))
            })
            .unwrap(),
            heap::StoredField::Scalar(Value::Float(6.0))
        );
        assert_eq!(
            heap::with_heap(&mut host, |h| {
                h.read_guest(packed, &heap::GuestKey::Number(1.0))
            })
            .unwrap(),
            heap::StoredField::Absent
        );
        assert_eq!(
            heap::with_heap(&mut host, |h| {
                h.read_guest(packed, &heap::GuestKey::Number(2.0))
            })
            .unwrap(),
            heap::StoredField::Scalar(Value::bytes(b"".to_vec()))
        );
        assert_eq!(
            heap::with_heap(&mut host, |h| {
                h.read_guest(packed, &heap::GuestKey::Number(3.0))
            })
            .unwrap(),
            heap::StoredField::Scalar(Value::Float(7.0))
        );
        assert_eq!(
            heap::with_heap(&mut host, |h| {
                h.read_guest(packed, &heap::GuestKey::Number(4.0))
            })
            .unwrap(),
            heap::StoredField::Scalar(Value::bytes("猫".as_bytes().to_vec()))
        );
        assert_eq!(
            heap::with_heap(&mut host, |h| {
                h.read_guest(packed, &heap::GuestKey::Number(5.0))
            })
            .unwrap(),
            heap::StoredField::Scalar(Value::bytes(b"a\0b".to_vec()))
        );
        assert_eq!(
            heap::with_heap(&mut host, |h| {
                h.read_guest(packed, &heap::GuestKey::Number(6.0))
            })
            .unwrap(),
            heap::StoredField::Absent
        );
    }

    {
        let (mut vm, stdlib_call_ip, existing, existing_token) =
            build_pack_caller_with_existing_table(&[
                PackArg::ExistingTable(2),
                PackArg::Bytes(b"a\0b".to_vec()),
            ]);
        advance_to_exact_ip(&mut vm, stdlib_call_ip);
        let fillers = fill_resource_table_leaving(&mut vm, 2);
        assert_eq!(
            vm.execution_scope().resources().len() + 2,
            vm::resource::handle::DEFAULT_MAX_RESOURCES
        );
        vm.set_fuel(1_000);
        let status = vm
            .run()
            .expect("two remaining resource slots with existing input must succeed");
        assert_eq!(status, VmStatus::Halted);
        assert_eq!(
            vm.execution_scope().resources().len(),
            vm::resource::handle::DEFAULT_MAX_RESOURCES
        );
        assert!(table_token_is_open(&mut vm, existing_token));
        assert!(fillers.iter().all(|raw| quota_fill_is_open(&mut vm, *raw)));
        let packed = completion_first_table(&mut vm);
        let mut host = vm.host_context();
        assert_eq!(
            heap::with_heap(&mut host, |h| {
                h.read_guest(packed, &heap::GuestKey::Bytes(b"n".to_vec()))
            })
            .unwrap(),
            heap::StoredField::Scalar(Value::Float(2.0))
        );
        assert_eq!(
            heap::with_heap(&mut host, |h| {
                h.read_guest(packed, &heap::GuestKey::Number(1.0))
            })
            .unwrap(),
            heap::StoredField::Table(existing)
        );
        assert_eq!(
            heap::with_heap(&mut host, |h| {
                h.read_guest(packed, &heap::GuestKey::Number(2.0))
            })
            .unwrap(),
            heap::StoredField::Scalar(Value::bytes(b"a\0b".to_vec()))
        );
        assert_eq!(
            heap::with_heap(&mut host, |h| {
                h.read_guest(existing, &heap::GuestKey::Bytes(b"keep".to_vec()))
            })
            .unwrap(),
            heap::StoredField::Scalar(Value::Float(42.0))
        );
    }
}

#[test]
fn strict_source_restart_after_stop_scales_the_scheduler_threshold() {
    // A real `.lua` scheduling path: the guest stops the collector, allocates
    // while stopped, sets pause 300, restarts with -1, and reads the table.
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-restart-minus-one.lua");
    let compiled = vm::compile_source_file_with_options(
        &path,
        pd_vm_compat_frontends::strict_lua_compile_options().unwrap(),
    )
    .unwrap();
    let program = compiled.program.with_local_count(compiled.locals);
    let mut vm = Vm::new_with_jit_config(
        program,
        vm::JitConfig {
            enabled: false,
            ..Default::default()
        },
    );
    let mut registry = HostFunctionRegistry::empty();
    register(&mut registry).unwrap();
    registry.bind_vm_cached(&mut vm).unwrap();
    install(&mut vm, Collection::Enabled).unwrap();
    run_to_halted_bounded(&mut vm, 1_000, 128);
    assert_eq!(
        Collection::product_values(&mut vm).unwrap(),
        vec![Value::Float(1.0)],
        "rawlen(t) is one"
    );
    let scheduler = scheduler_record(&mut vm);
    assert_eq!(scheduler.pause, 300, "the guest set pause to 300");
    assert_ne!(
        scheduler.threshold,
        heap::LJ_MAX_MEM,
        "restart -1 leaves the collector running"
    );
    assert_eq!(
        scheduler.threshold,
        (scheduler.logical_total / 100) * 300,
        "the restart -1 threshold scales the recorded total by pause"
    );
}

enum PackArg {
    Nil,
    Number(f64),
    Bytes(Vec<u8>),
    ExistingTable(usize),
}

fn pack_host_catalog(name: &str) -> Arc<HostApiCatalog> {
    if name.starts_with("lua_call::") {
        super::host_owner::call_catalog().expect("call catalog")
    } else if name.starts_with("lua_table::") {
        super::host_owner::table_catalog().expect("table catalog")
    } else {
        super::host_owner::value_catalog().expect("value catalog")
    }
}

fn build_minimal_pack_caller(args: &[PackArg]) -> (Vm, usize) {
    let ops: &[(&str, ValueType)] = &[
        ("lua_call::pack_new", ValueType::Int),
        ("lua_call::pack_push", ValueType::Null),
        ("lua_call::stdlib_call", ValueType::Int),
        ("lua_value::nil", ValueType::Int),
        ("lua_value::number", ValueType::Int),
        ("lua_value::bytes", ValueType::Int),
        ("lua_value::close", ValueType::Null),
    ];
    const PACK_NEW: u16 = 0;
    const PACK_PUSH: u16 = 1;
    const STDLIB_CALL: u16 = 2;
    const VAL_NIL: u16 = 3;
    const VAL_NUM: u16 = 4;
    const VAL_BYTES: u16 = 5;
    const VAL_CLOSE: u16 = 6;

    let imports: Vec<HostImport> = ops
        .iter()
        .map(|(name, return_type)| {
            let cat = pack_host_catalog(name);
            let func = cat.function(name).expect(name);
            HostImport {
                name: (*name).into(),
                arity: u8::try_from(func.params.len()).expect("arity"),
                return_type: *return_type,
            }
        })
        .collect();
    let schemas: Vec<HostImportSchema> = ops
        .iter()
        .map(|(name, _)| {
            let cat = pack_host_catalog(name);
            let func = cat.function(name).expect(name);
            HostImportSchema::from_function(&cat, func)
        })
        .collect();

    let mut constants: Vec<Value> = Vec::new();
    let mut code: Vec<u8> = Vec::new();
    let emit_ldc = |code: &mut Vec<u8>, constants: &mut Vec<Value>, value: Value| {
        let idx = u32::try_from(constants.len()).expect("const idx");
        constants.push(value);
        code.push(OpCode::Ldc as u8);
        code.extend(idx.to_le_bytes());
    };
    let emit_call = |code: &mut Vec<u8>, import: u16, arity: u8| {
        code.push(OpCode::Call as u8);
        code.extend(import.to_le_bytes());
        code.push(arity);
    };

    // local 0 = pack carrier; local 1 = scratch value shell; locals 2.. = optional preloaded tables
    emit_call(&mut code, PACK_NEW, 0);
    code.extend([OpCode::Stloc as u8, 0]);
    for arg in args {
        match arg {
            PackArg::Nil => {
                emit_call(&mut code, VAL_NIL, 0);
                code.extend([OpCode::Stloc as u8, 1]);
                code.extend([OpCode::Ldloc as u8, 0]);
                code.extend([OpCode::Ldloc as u8, 1]);
                emit_call(&mut code, PACK_PUSH, 2);
                code.push(OpCode::Pop as u8);
                code.extend([OpCode::Ldloc as u8, 1]);
                emit_call(&mut code, VAL_CLOSE, 1);
                code.push(OpCode::Pop as u8);
            }
            PackArg::Number(n) => {
                emit_ldc(&mut code, &mut constants, Value::Float(*n));
                emit_call(&mut code, VAL_NUM, 1);
                code.extend([OpCode::Stloc as u8, 1]);
                code.extend([OpCode::Ldloc as u8, 0]);
                code.extend([OpCode::Ldloc as u8, 1]);
                emit_call(&mut code, PACK_PUSH, 2);
                code.push(OpCode::Pop as u8);
                code.extend([OpCode::Ldloc as u8, 1]);
                emit_call(&mut code, VAL_CLOSE, 1);
                code.push(OpCode::Pop as u8);
            }
            PackArg::Bytes(bytes) => {
                emit_ldc(&mut code, &mut constants, Value::bytes(bytes.clone()));
                emit_call(&mut code, VAL_BYTES, 1);
                code.extend([OpCode::Stloc as u8, 1]);
                code.extend([OpCode::Ldloc as u8, 0]);
                code.extend([OpCode::Ldloc as u8, 1]);
                emit_call(&mut code, PACK_PUSH, 2);
                code.push(OpCode::Pop as u8);
                code.extend([OpCode::Ldloc as u8, 1]);
                emit_call(&mut code, VAL_CLOSE, 1);
                code.push(OpCode::Pop as u8);
            }
            PackArg::ExistingTable(local_idx) => {
                code.extend([OpCode::Ldloc as u8, 0]);
                code.extend([
                    OpCode::Ldloc as u8,
                    u8::try_from(*local_idx).expect("local"),
                ]);
                emit_call(&mut code, PACK_PUSH, 2);
                code.push(OpCode::Pop as u8);
            }
        }
    }
    let stdlib_call_ip = code.len();
    emit_ldc(
        &mut code,
        &mut constants,
        Value::Int(super::host_owner::stdlib_runtime::OP_TABLE_PACK),
    );
    code.extend([OpCode::Ldloc as u8, 0]);
    emit_call(&mut code, STDLIB_CALL, 2);
    code.push(OpCode::Ret as u8);

    let program = Program::with_imports_and_debug(constants, code, imports, None)
        .with_host_import_schemas(schemas)
        .expect("valid pack caller schemas")
        .with_local_count(4);
    let mut vm = Vm::new_with_jit_config(
        program,
        vm::JitConfig {
            enabled: false,
            ..Default::default()
        },
    );
    let mut registry = HostFunctionRegistry::empty();
    register(&mut registry).unwrap();
    registry.bind_vm_cached(&mut vm).unwrap();
    install(&mut vm, Collection::Enabled).unwrap();
    (vm, stdlib_call_ip)
}

fn advance_to_exact_ip(vm: &mut Vm, target_ip: usize) {
    for _ in 0..512 {
        if vm.ip() == target_ip {
            return;
        }
        vm.set_fuel(1);
        let status = vm.run().expect("setup before stdlib_call must not fail");
        assert_eq!(
            status,
            VmStatus::Yielded,
            "unexpected halt before target_ip"
        );
    }
    panic!(
        "did not reach target_ip {target_ip}, stopped at {}",
        vm.ip()
    );
}

fn decoded_call_import_at_ip(program: &Program, target_ip: usize) -> Option<&str> {
    let code = &program.code;
    let mut ip = 0usize;
    while ip < code.len() {
        let op = OpCode::try_from(code[ip]).ok()?;
        let next = ip + 1 + op.operand_len();
        if op == OpCode::Call && (ip == target_ip || next == target_ip) {
            let import_idx = u16::from_le_bytes([code[ip + 1], code[ip + 2]]);
            return program
                .imports
                .get(usize::from(import_idx))
                .map(|imp| imp.name.as_str());
        }
        ip = next;
    }
    None
}

fn decoded_call_ips_for_import(program: &Program, name: &str) -> Vec<usize> {
    let code = &program.code;
    let mut ip = 0usize;
    let mut out = Vec::new();
    while ip < code.len() {
        let op = OpCode::try_from(code[ip]).expect("valid opcode");
        let next = ip + 1 + op.operand_len();
        if op == OpCode::Call {
            let import_idx = u16::from_le_bytes([code[ip + 1], code[ip + 2]]);
            if program
                .imports
                .get(usize::from(import_idx))
                .is_some_and(|imp| imp.name == name)
            {
                out.push(ip);
            }
        }
        ip = next;
    }
    out
}

fn build_pack_caller_with_existing_table(args: &[PackArg]) -> (Vm, usize, TableRef, i64) {
    let ops: &[(&str, ValueType)] = &[
        ("lua_call::pack_new", ValueType::Int),
        ("lua_call::pack_push", ValueType::Null),
        ("lua_call::stdlib_call", ValueType::Int),
        ("lua_value::nil", ValueType::Int),
        ("lua_value::number", ValueType::Int),
        ("lua_value::bytes", ValueType::Int),
        ("lua_value::close", ValueType::Null),
        ("lua_table::new", ValueType::Int),
    ];
    const PACK_NEW: u16 = 0;
    const PACK_PUSH: u16 = 1;
    const STDLIB_CALL: u16 = 2;
    const VAL_NIL: u16 = 3;
    const VAL_NUM: u16 = 4;
    const VAL_BYTES: u16 = 5;
    const VAL_CLOSE: u16 = 6;
    const TABLE_NEW: u16 = 7;

    let imports: Vec<HostImport> = ops
        .iter()
        .map(|(name, return_type)| {
            let cat = pack_host_catalog(name);
            let func = cat.function(name).expect(name);
            HostImport {
                name: (*name).into(),
                arity: u8::try_from(func.params.len()).expect("arity"),
                return_type: *return_type,
            }
        })
        .collect();
    let schemas: Vec<HostImportSchema> = ops
        .iter()
        .map(|(name, _)| {
            let cat = pack_host_catalog(name);
            let func = cat.function(name).expect(name);
            HostImportSchema::from_function(&cat, func)
        })
        .collect();

    let mut constants: Vec<Value> = Vec::new();
    let mut code: Vec<u8> = Vec::new();
    let emit_ldc = |code: &mut Vec<u8>, constants: &mut Vec<Value>, value: Value| {
        let idx = u32::try_from(constants.len()).expect("const idx");
        constants.push(value);
        code.push(OpCode::Ldc as u8);
        code.extend(idx.to_le_bytes());
    };
    let emit_call = |code: &mut Vec<u8>, import: u16, arity: u8| {
        code.push(OpCode::Call as u8);
        code.extend(import.to_le_bytes());
        code.push(arity);
    };

    // local 2 = existing table shell created via real lua_table::new
    emit_call(&mut code, TABLE_NEW, 0);
    code.extend([OpCode::Stloc as u8, 2]);
    let after_table_ip = code.len();
    emit_call(&mut code, PACK_NEW, 0);
    code.extend([OpCode::Stloc as u8, 0]);
    for arg in args {
        match arg {
            PackArg::Nil => {
                emit_call(&mut code, VAL_NIL, 0);
                code.extend([OpCode::Stloc as u8, 1]);
                code.extend([OpCode::Ldloc as u8, 0]);
                code.extend([OpCode::Ldloc as u8, 1]);
                emit_call(&mut code, PACK_PUSH, 2);
                code.push(OpCode::Pop as u8);
                code.extend([OpCode::Ldloc as u8, 1]);
                emit_call(&mut code, VAL_CLOSE, 1);
                code.push(OpCode::Pop as u8);
            }
            PackArg::Number(n) => {
                emit_ldc(&mut code, &mut constants, Value::Float(*n));
                emit_call(&mut code, VAL_NUM, 1);
                code.extend([OpCode::Stloc as u8, 1]);
                code.extend([OpCode::Ldloc as u8, 0]);
                code.extend([OpCode::Ldloc as u8, 1]);
                emit_call(&mut code, PACK_PUSH, 2);
                code.push(OpCode::Pop as u8);
                code.extend([OpCode::Ldloc as u8, 1]);
                emit_call(&mut code, VAL_CLOSE, 1);
                code.push(OpCode::Pop as u8);
            }
            PackArg::Bytes(bytes) => {
                emit_ldc(&mut code, &mut constants, Value::bytes(bytes.clone()));
                emit_call(&mut code, VAL_BYTES, 1);
                code.extend([OpCode::Stloc as u8, 1]);
                code.extend([OpCode::Ldloc as u8, 0]);
                code.extend([OpCode::Ldloc as u8, 1]);
                emit_call(&mut code, PACK_PUSH, 2);
                code.push(OpCode::Pop as u8);
                code.extend([OpCode::Ldloc as u8, 1]);
                emit_call(&mut code, VAL_CLOSE, 1);
                code.push(OpCode::Pop as u8);
            }
            PackArg::ExistingTable(local_idx) => {
                code.extend([OpCode::Ldloc as u8, 0]);
                code.extend([
                    OpCode::Ldloc as u8,
                    u8::try_from(*local_idx).expect("local"),
                ]);
                emit_call(&mut code, PACK_PUSH, 2);
                code.push(OpCode::Pop as u8);
            }
        }
    }
    let stdlib_call_ip = code.len();
    emit_ldc(
        &mut code,
        &mut constants,
        Value::Int(super::host_owner::stdlib_runtime::OP_TABLE_PACK),
    );
    code.extend([OpCode::Ldloc as u8, 0]);
    emit_call(&mut code, STDLIB_CALL, 2);
    code.push(OpCode::Ret as u8);

    let program = Program::with_imports_and_debug(constants, code, imports, None)
        .with_host_import_schemas(schemas)
        .expect("valid pack caller schemas")
        .with_local_count(4);
    let mut vm = Vm::new_with_jit_config(
        program,
        vm::JitConfig {
            enabled: false,
            ..Default::default()
        },
    );
    let mut registry = HostFunctionRegistry::empty();
    register(&mut registry).unwrap();
    registry.bind_vm_cached(&mut vm).unwrap();
    install(&mut vm, Collection::Enabled).unwrap();
    advance_to_exact_ip(&mut vm, after_table_ip);
    let Value::Int(shell_raw) = vm.locals()[2] else {
        panic!("existing table shell missing in local 2");
    };
    let (existing, existing_token) = {
        let handle = ResourceHandle::from_raw(shell_raw as u64).expect("shell handle");
        let key = super::host_owner::value_carrier::LuaValueCarrier::key();
        let host = vm.host_context();
        let borrowed = host
            .borrow_resource_with_key::<super::host_owner::value_carrier::LuaValueCarrier>(
                handle, &key,
            )
            .expect("borrow existing shell");
        match borrowed.get().payload() {
            super::host_owner::value_carrier::Payload::Table { table, token } => (*table, *token),
            other => panic!("expected table shell in local 2, got {other:?}"),
        }
    };
    {
        let mut host = vm.host_context();
        heap::with_heap(&mut host, |h| {
            h.write_guest_scalar(
                existing,
                &heap::GuestKey::Bytes(b"keep".to_vec()),
                Value::Float(42.0),
            )
        })
        .expect("write keep field");
    }
    (vm, stdlib_call_ip, existing, existing_token)
}

fn fill_resource_table_leaving(vm: &mut Vm, leave: usize) -> Vec<u64> {
    let target = vm::resource::handle::DEFAULT_MAX_RESOURCES
        .checked_sub(leave)
        .expect("leave exceeds DEFAULT_MAX_RESOURCES");
    let mut host = vm.host_context();
    assert!(
        host.resource_count() <= target,
        "current resource count {} already exceeds target {target}",
        host.resource_count()
    );
    let mut raws = Vec::new();
    while host.resource_count() < target {
        let created = host
            .push_resource(QuotaFill)
            .expect("fill the real scope resource table");
        raws.push(created.handle().raw());
    }
    assert_eq!(host.resource_count(), target);
    raws
}

fn quota_fill_is_open(vm: &mut Vm, raw: u64) -> bool {
    let Ok(handle) = ResourceHandle::from_raw(raw) else {
        return false;
    };
    vm.host_context()
        .borrow_resource::<QuotaFill>(handle)
        .is_ok()
}

fn table_token_is_open(vm: &mut Vm, token: i64) -> bool {
    use vm::resource::HostResource;
    let Ok(raw) = u64::try_from(token) else {
        return false;
    };
    let Ok(handle) = ResourceHandle::from_raw(raw) else {
        return false;
    };
    let key = LuaTableResource::resource_type_key().expect("table key");
    vm.execution_scope()
        .resources()
        .validate_resource_type_key(handle, &key)
        .is_ok()
}

fn completion_first_table(vm: &mut Vm) -> TableRef {
    let top = vm
        .stack()
        .last()
        .cloned()
        .expect("completion handle on stack");
    let payloads = super::host_owner::call_runtime::expand_root(vm, &top)
        .expect("expand completion")
        .expect("ok completion payloads");
    match payloads.first() {
        Some(super::host_owner::value_carrier::Payload::Table { table, .. }) => *table,
        other => panic!("expected packed table in completion, got {other:?}"),
    }
}
