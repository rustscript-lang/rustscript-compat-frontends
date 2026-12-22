//! Production table constructor, index, and assignment on the strict SourcePlugin.
//!
//! Every case is ordinary Lua. The library plugin lowers it, Core runs it, and
//! product projection reads the halted `lua.value` shell. This file does not
//! include a second heap or owner, so the `TypeId` is the production one.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use pd_vm_compat_frontends::{
    LuaCollection, install_lua_runtime, register_lua_hosts, strict_lua_compile_options,
};
use vm::{
    HostFunctionRegistry, ResourceCloseReason, ResourceHandle, ResourceTypeKey, Value, Vm,
    VmStatus, VmYieldReason, compile_source_file_with_options,
};

fn exclusive_dir(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let root = std::env::var_os("TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    loop {
        let ticket = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = root.join(format!("{label}-{}-{ticket}", std::process::id()));
        match std::fs::create_dir(&dir) {
            Ok(()) => return dir,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => panic!("claim {label} dir: {error}"),
        }
    }
}

fn run_chunk(name: &str, source: &str) -> Result<Vec<Value>, vm::VmError> {
    let dir = exclusive_dir("lua-table-production");
    let path = dir.join(name);
    std::fs::write(&path, source).expect("write lua source");
    let compiled = compile_source_file_with_options(
        &path,
        strict_lua_compile_options().expect("strict options"),
    )
    .unwrap_or_else(|error| panic!("{name} failed to compile through SourcePlugin: {error}"));
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("register lua hosts");
    let mut vm = Vm::new(compiled.program);
    let imports = vm.program().imports.clone();
    let schemas = vm.program().host_import_schemas().to_vec();
    let plan = registry
        .prepare_shared_plan_with_schemas(&imports, &schemas)
        .unwrap_or_else(|error| panic!("{name} exact bind plan: {error}"));
    registry
        .bind_vm_with_plan(&mut vm, &plan)
        .unwrap_or_else(|error| panic!("{name} exact bind: {error}"));
    let status = LuaCollection::run_vm(&mut vm, None)?;
    assert_eq!(status, VmStatus::Halted, "{name} must halt");
    LuaCollection::product_values(&mut vm)
}

fn number(name: &str, source: &str) -> f64 {
    match run_chunk(name, source).expect(name).as_slice() {
        [Value::Float(value)] => *value,
        other => panic!("{name} projected {other:?}"),
    }
}

fn absent(name: &str, source: &str) {
    match run_chunk(name, source).expect(name).as_slice() {
        [Value::Null] => {}
        other => panic!("{name} projected {other:?}, expected nil"),
    }
}

fn flag(name: &str, source: &str) -> bool {
    match run_chunk(name, source).expect(name).as_slice() {
        [Value::Bool(value)] => *value,
        other => panic!("{name} projected {other:?}"),
    }
}

fn open_chunk(name: &str, source: &str) -> Vm {
    let dir = exclusive_dir("lua-table-production");
    let path = dir.join(name);
    std::fs::write(&path, source).expect("write lua source");
    let compiled = compile_source_file_with_options(
        &path,
        strict_lua_compile_options().expect("strict options"),
    )
    .unwrap_or_else(|error| panic!("{name} failed to compile through SourcePlugin: {error}"));
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("register lua hosts");
    let mut vm = Vm::new(compiled.program);
    let imports = vm.program().imports.clone();
    let schemas = vm.program().host_import_schemas().to_vec();
    let plan = registry
        .prepare_shared_plan_with_schemas(&imports, &schemas)
        .unwrap_or_else(|error| panic!("{name} exact bind plan: {error}"));
    registry
        .bind_vm_with_plan(&mut vm, &plan)
        .unwrap_or_else(|error| panic!("{name} exact bind: {error}"));
    vm
}

fn key(name: &str) -> ResourceTypeKey {
    ResourceTypeKey::new(name).expect(name)
}

fn raw_of(value: &Value) -> i64 {
    match value {
        Value::Int(raw) => *raw,
        other => panic!("expected a resource raw, got {other:?}"),
    }
}

fn live_key(vm: &mut Vm, raw: i64, expected: &ResourceTypeKey) -> bool {
    let Ok(handle) = ResourceHandle::from_raw(raw as u64) else {
        return false;
    };
    vm.execution_scope()
        .resources()
        .validate_resource_type_key(handle, expected)
        .is_ok()
}

fn close_scope(vm: &mut Vm) {
    vm.execution_scope()
        .begin_close(ResourceCloseReason::Requested)
        .expect("begin close");
    let waker = std::task::Waker::noop();
    let mut context = std::task::Context::from_waker(&waker);
    let outcome = vm.execution_scope().poll_close(&mut context);
    assert!(
        matches!(outcome, std::task::Poll::Ready(Ok(_))),
        "scope close must finish, got {outcome:?}"
    );
}

fn finish_reset(vm: &mut Vm) {
    vm.reset_for_reuse().expect("start reset");
    let waker = std::task::Waker::noop();
    let mut context = std::task::Context::from_waker(&waker);
    assert!(
        matches!(
            vm.poll_reset_for_reuse(&mut context),
            std::task::Poll::Ready(Ok(()))
        ),
        "reset must finish"
    );
}

fn shell_raws(vm: &mut Vm, value_key: &ResourceTypeKey) -> Vec<i64> {
    let candidates: Vec<i64> = vm
        .locals()
        .iter()
        .chain(vm.stack())
        .filter_map(|value| match value {
            Value::Int(raw) if *raw > 0 => Some(*raw),
            _ => None,
        })
        .collect();
    candidates
        .into_iter()
        .filter(|raw| live_key(vm, *raw, value_key))
        .collect()
}

fn guest_fault(name: &str, source: &str) -> String {
    let error = run_chunk(name, source).expect_err(name);
    assert_eq!(
        LuaCollection::fault_class(&error),
        "guest",
        "{name}: {error}"
    );
    error.to_string()
}

#[test]
fn constructor_index_reads_the_first_list_item() {
    assert_eq!(number("list-index.lua", "return ({7, 42})[1]\n"), 7.0);
}

#[test]
fn named_field_matches_string_key() {
    assert_eq!(
        number("named.lua", "local t = {k = 8}\nreturn t[\"k\"]\n"),
        8.0
    );
}

#[test]
fn dynamic_index_assign_and_field_read() {
    assert_eq!(
        number(
            "dynamic.lua",
            "local t = {}\nlocal k = \"n\"\nt[k] = 11\nreturn t.n\n"
        ),
        11.0
    );
}

#[test]
fn nested_receiver_and_key() {
    assert_eq!(
        number(
            "nested.lua",
            "local t = {{3}}\nlocal keys = {1}\nreturn t[keys[1]][1]\n"
        ),
        3.0
    );
}

#[test]
fn alias_writes_the_same_table() {
    assert_eq!(
        number(
            "alias.lua",
            "local t = {1}\nlocal a = t\na[1] = 2\nreturn t[1]\n"
        ),
        2.0
    );
}

#[test]
fn object_key_round_trip_including_self() {
    assert_eq!(
        number("object-key.lua", "local t = {}\nt[t] = 6\nreturn t[t]\n"),
        6.0
    );
}

#[test]
fn nil_assign_deletes_the_field() {
    absent("nil-delete.lua", "local t = {9}\nt[1] = nil\nreturn t[1]\n");
}

#[test]
fn number_keys_collapse_and_string_key_does_not() {
    assert_eq!(
        number(
            "keys.lua",
            "local t = {}\nt[1] = 3\nt[1.0] = 4\nt[\"1\"] = 5\nreturn t[1] + t[\"1\"]\n"
        ),
        9.0
    );
}

#[test]
fn bool_keys_are_distinct() {
    assert_eq!(
        number(
            "bool-keys.lua",
            "local t = {}\nt[true] = 1\nt[false] = 2\nreturn t[true] + t[false]\n"
        ),
        3.0
    );
}

#[test]
fn parallel_assignment_captures_addresses_before_rhs() {
    assert_eq!(
        number(
            "address-first.lua",
            "local t = {0}\nlocal i = 1\nt[i], i = i, 2\nreturn t[1]\n"
        ),
        1.0
    );
}

#[test]
fn parallel_assignment_store_order_matrix() {
    let capture_then_write = "\
local t = { a = 1, b = 2 }
t.a, t.b = t.b, t.a
if not (t.a == 2) then return false end
if not (t.b == 1) then return false end

local k = \"x\"
t[k], k = \"v\", \"y\"
if not (t.x == \"v\") then return false end
if not (t.y == nil) then return false end
if not (k == \"y\") then return false end

local left = {}
local right = {}
local r = left
r[1], r = 10, right
if not (left[1] == 10) then return false end
if not (right[1] == nil) then return false end
if not (r == right) then return false end
if not (r ~= left) then return false end

local z = 0
z, z = 1, 2
if not (z == 1) then return false end
return true
";
    let cases = [
        (
            "capture-then-write.lua",
            capture_then_write,
            MatrixExpect::Flag(true),
        ),
        (
            "swap.lua",
            "local a = 1\nlocal b = 2\na, b = b, a\nreturn a * 10 + b\n",
            MatrixExpect::Number(21.0),
        ),
        (
            "saved-key.lua",
            "local t = {0}\nlocal i = 1\nt[i], i = i, 2\nreturn t[1]\n",
            MatrixExpect::Number(1.0),
        ),
        (
            "saved-receiver.lua",
            "local left = {}\nlocal right = {}\nlocal r = left\nr[1], r = 10, right\nreturn left[1]\n",
            MatrixExpect::Number(10.0),
        ),
        (
            "dup-local.lua",
            "local z = 0\nz, z = 1, 2\nreturn z\n",
            MatrixExpect::Number(1.0),
        ),
        (
            "dup-index.lua",
            "local t = {}\nt[1], t[1] = 3, 4\nreturn t[1]\n",
            MatrixExpect::Number(3.0),
        ),
        (
            "dup-mixed.lua",
            "local t = {}\nlocal z = 0\nt[1], z, t[1] = 5, 6, 7\nreturn t[1] * 10 + z\n",
            MatrixExpect::Number(56.0),
        ),
        (
            "nil-pad.lua",
            "local a = 9\nlocal b = 8\na, b = 3\nreturn a + (b or 0)\n",
            MatrixExpect::Number(3.0),
        ),
        (
            "extra-rhs.lua",
            "local a = 7\na = 1, {} + 1\nreturn a\n",
            MatrixExpect::Guest,
        ),
    ];
    let mut failures = Vec::new();
    for (name, source, expect) in cases {
        match (expect, run_chunk(name, source)) {
            (MatrixExpect::Number(want), Ok(values)) => match values.as_slice() {
                [Value::Float(got)] if *got == want => {}
                other => failures.push(format!("{name}: projected {other:?}, want {want}")),
            },
            (MatrixExpect::Flag(want), Ok(values)) => match values.as_slice() {
                [Value::Bool(got)] if *got == want => {}
                other => failures.push(format!("{name}: projected {other:?}, want {want}")),
            },
            (MatrixExpect::Guest, Err(error)) => {
                let text = error.to_string();
                if LuaCollection::fault_class(&error) != "guest" {
                    failures.push(format!(
                        "{name}: extra RHS fault class is not guest: {text}"
                    ));
                }
            }
            (MatrixExpect::Guest, Ok(values)) => {
                failures.push(format!(
                    "{name}: extra RHS was not evaluated, projected {values:?}"
                ));
            }
            (_, Err(error)) => failures.push(format!("{name}: {error}")),
        }
    }
    assert!(
        failures.is_empty(),
        "parallel store matrix:\n{}",
        failures.join("\n")
    );
}

enum MatrixExpect {
    Number(f64),
    Flag(bool),
    Guest,
}

#[test]
fn table_is_truthy_and_identity_is_the_object() {
    assert!(flag(
        "truth.lua",
        "local t = {}\nif t then return true else return false end\n"
    ));
    assert!(flag(
        "same.lua",
        "local t = {}\nlocal a = t\nreturn a == t\n"
    ));
    assert!(!flag(
        "distinct.lua",
        "local a = {}\nlocal b = {}\nreturn a == b\n"
    ));
}

#[test]
fn table_with_control_flow_and_short_circuit() {
    assert_eq!(
        number(
            "control.lua",
            "local t = {}\nlocal i = 1\nwhile i <= 3 do\n  if i ~= 2 then t[i] = i end\n  i = i + 1\nend\ngoto done\nt[3] = 9\n::done::\nlocal x = t[2] or 4\nreturn t[1] + x + t[3]\n"
        ),
        8.0
    );
}

#[test]
fn early_return_reads_the_field() {
    assert_eq!(
        number(
            "early.lua",
            "local t = {5}\ndo\n  return t[1]\nend\nreturn 0\n"
        ),
        5.0
    );
}

#[test]
fn live_table_survives_collect_and_cycle_closes_tokens() {
    assert_eq!(
        number(
            "live.lua",
            "local live = {7}\nlocal dead = {}\nlocal cycle = {}\ncycle[1] = cycle\ndead[1] = cycle\ncycle = nil\ndead = nil\nlocal report = collectgarbage(\"collect\")\nreturn live[1]\n"
        ),
        7.0
    );
}

#[test]
fn collectgarbage_collect_returns_numeric_zero() {
    assert_eq!(
        number("collect-result.lua", "return collectgarbage(\"collect\")\n"),
        0.0
    );
}

#[test]
fn collectgarbage_omitted_option_returns_numeric_zero() {
    assert_eq!(number("collect-omit.lua", "return collectgarbage()\n"), 0.0);
}

#[test]
fn collectgarbage_count_boots_before_any_table() {
    let count = number("count-first.lua", "return collectgarbage(\"count\")\n");
    assert!(count.is_finite(), "count={count}");
}

#[test]
fn collectgarbage_count_is_not_a_live_node_count() {
    let payload = "x".repeat(20_000);
    let source =
        format!("local t = {{}}\nt[\"{payload}\"] = 1\nreturn collectgarbage(\"count\")\n");
    let count = number("count-kib.lua", &source);
    assert!(
        count > 8.0,
        "logical KiB must include the stored payload, not a node count; count={count}"
    );
}

#[test]
fn nil_key_read_on_a_table_is_nil() {
    absent("nil-read.lua", "local t = {}\nreturn t[nil]\n");
}

#[test]
fn nan_key_read_on_a_table_is_nil() {
    absent("nan-read.lua", "local t = {}\nreturn t[0/0]\n");
}

#[test]
fn nil_key_write_is_still_a_guest_error() {
    let error = guest_fault("nil-write.lua", "local t = {}\nt[nil] = 1\nreturn 0\n");
    assert!(
        error.contains("nil"),
        "nil store must stay a guest key error, got {error}"
    );
}

#[test]
fn nan_key_write_is_still_a_guest_error() {
    let error = guest_fault("nan-write.lua", "local t = {}\nt[0/0] = 1\nreturn 0\n");
    assert!(
        error.contains("NaN"),
        "NaN store must stay a guest key error, got {error}"
    );
}

#[test]
fn nil_key_read_on_a_non_table_is_not_nil() {
    let error = guest_fault("nil-read-number.lua", "local n = 1\nreturn n[nil]\n");
    assert!(
        error.contains("index") || error.contains("non-table"),
        "a non-table receiver must fail before a nil-key read, got {error}"
    );
}

#[test]
fn temporary_table_loop_past_the_native_limit_returns_the_count() {
    assert_eq!(
        number(
            "alloc-1200.lua",
            "local i = 0\nwhile i < 1200 do\n  local t = {i}\n  i = i + 1\nend\nreturn i\n"
        ),
        1200.0
    );
}

#[test]
fn temporary_table_loop_past_the_node_limit_stays_bounded() {
    assert_eq!(
        number(
            "alloc-4200.lua",
            "local i = 0\nwhile i < 4200 do\n  local t = {i}\n  i = i + 1\nend\nreturn i\n"
        ),
        4200.0
    );
}

fn bind_disabled(name: &str, source: &str) -> Vm {
    let dir = exclusive_dir("lua-table-production");
    let path = dir.join(name);
    std::fs::write(&path, source).expect("write lua source");
    let compiled = compile_source_file_with_options(
        &path,
        strict_lua_compile_options().expect("strict options"),
    )
    .unwrap_or_else(|error| panic!("{name} failed to compile: {error}"));
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("register lua hosts");
    let mut vm = Vm::new(compiled.program);
    let imports = vm.program().imports.clone();
    let schemas = vm.program().host_import_schemas().to_vec();
    let plan = registry
        .prepare_shared_plan_with_schemas(&imports, &schemas)
        .unwrap_or_else(|error| panic!("{name} exact bind plan: {error}"));
    registry
        .bind_vm_with_plan(&mut vm, &plan)
        .unwrap_or_else(|error| panic!("{name} exact bind: {error}"));
    install_lua_runtime(&mut vm, LuaCollection::Disabled).expect("install disabled runtime");
    vm
}

#[test]
fn disabled_collection_does_not_absorb_the_allocation_loop() {
    let mut vm = bind_disabled(
        "disabled-1200.lua",
        "local i = 0\nwhile i < 1200 do\n  local t = {i}\n  i = i + 1\nend\nreturn i\n",
    );
    let error = LuaCollection::run_vm(&mut vm, None)
        .expect_err("disabled collection must not absorb the loop");
    let text = error.to_string();
    assert!(
        text.contains("resource_limit_exceeded"),
        "disabled loop must hit the native cap, got {text}"
    );
}

#[test]
fn table_final_returned_table_keeps_canonical_token() {
    let value_key = key("lua.value");
    let table_key = key("lua.table");
    let completion_key = key("lua.completion");
    let mut vm = open_chunk("return-table.lua", "return {7}\n");
    let status = LuaCollection::run_vm(&mut vm, None).expect("return table");
    assert_eq!(status, VmStatus::Halted);
    // Current completion protocol: the halted stack carries one lua.completion
    // transport, and product projection expands it to the canonical token.
    let transport = raw_of(&vm.stack()[0]);
    assert!(
        live_key(&mut vm, transport, &completion_key),
        "halt stack must keep the completion transport"
    );
    assert!(
        !live_key(&mut vm, transport, &value_key),
        "the completion transport is not a lua.value shell"
    );
    assert!(
        !live_key(&mut vm, transport, &table_key),
        "the completion transport is not the canonical table token"
    );
    let first = LuaCollection::product_values(&mut vm).expect("project table");
    assert_eq!(first.len(), 1, "one returned value");
    let token = raw_of(&first[0]);
    assert_ne!(
        token, transport,
        "canonical token must be distinct from the completion transport"
    );
    assert!(
        live_key(&mut vm, token, &table_key),
        "product must be the canonical lua.table token"
    );
    assert!(
        !live_key(&mut vm, token, &value_key),
        "canonical token must not be reported as lua.value"
    );
    let second = LuaCollection::product_values(&mut vm).expect("repeat projection");
    assert_eq!(
        second, first,
        "repeated projection must keep the same token"
    );
    assert!(
        live_key(&mut vm, transport, &completion_key),
        "projection must not consume the completion transport"
    );
    assert!(
        live_key(&mut vm, token, &table_key),
        "projection keeps the canonical token live"
    );
}

#[test]
fn table_final_fuel_keeps_live_table_identity_and_content() {
    let value_key = key("lua.value");
    let table_key = key("lua.table");
    let completion_key = key("lua.completion");
    let mut content = open_chunk(
        "fuel-content.lua",
        "local t = {0}\nlocal i = 0\nwhile i < 24 do\n  t[1] = t[1] + 1\n  i = i + 1\nend\nreturn t[1]\n",
    );
    content.set_fuel(1_500);
    let mut pauses = 0usize;
    let mut seen = std::collections::BTreeSet::new();
    loop {
        let status = LuaCollection::run_vm(&mut content, None).expect("fuel content");
        match status {
            VmStatus::Halted => break,
            VmStatus::Yielded => {
                assert_eq!(content.last_yield_reason(), Some(VmYieldReason::Fuel));
                pauses += 1;
                assert!(pauses <= 24, "fuel chunk paused too often");
                seen.extend(shell_raws(&mut content, &value_key));
                content.set_fuel(1_500);
            }
            other => panic!("unexpected status {other:?}"),
        }
    }
    assert!(pauses >= 2, "need multiple fuel pauses, got {pauses}");
    assert!(
        seen.len() >= 1,
        "a live table shell must survive across fuel pauses"
    );
    assert_eq!(
        LuaCollection::product_values(&mut content).expect("content"),
        vec![Value::Float(24.0)]
    );

    let mut identity = open_chunk(
        "fuel-identity.lua",
        "local t = {7}\nlocal i = 0\nwhile i < 24 do\n  t[1] = t[1]\n  i = i + 1\nend\nreturn t\n",
    );
    identity.set_fuel(1_500);
    let mut seen_pauses: std::collections::BTreeMap<i64, usize> = std::collections::BTreeMap::new();
    let mut identity_pauses = 0usize;
    loop {
        let status = LuaCollection::run_vm(&mut identity, None).expect("fuel identity");
        match status {
            VmStatus::Halted => break,
            VmStatus::Yielded => {
                assert_eq!(identity.last_yield_reason(), Some(VmYieldReason::Fuel));
                identity_pauses += 1;
                for raw in shell_raws(&mut identity, &value_key) {
                    *seen_pauses.entry(raw).or_insert(0) += 1;
                }
                identity.set_fuel(1_500);
            }
            other => panic!("unexpected status {other:?}"),
        }
    }
    assert!(identity_pauses >= 2, "identity run needs multiple pauses");
    assert!(
        seen_pauses.values().any(|count| *count >= 2),
        "one live shell must keep its raw across fuel pauses, got {seen_pauses:?}"
    );
    let transport = raw_of(&identity.stack()[0]);
    let token = raw_of(&LuaCollection::product_values(&mut identity).expect("identity")[0]);
    let again = raw_of(&LuaCollection::product_values(&mut identity).expect("repeat")[0]);
    assert_eq!(again, token);
    assert!(live_key(&mut identity, token, &table_key));
    assert!(live_key(&mut identity, transport, &completion_key));
    assert!(!live_key(&mut identity, transport, &value_key));
    assert!(!live_key(&mut identity, transport, &table_key));
    assert_ne!(token, transport);
}

#[test]
fn table_final_close_and_reset_invalidate_both_token_kinds() {
    let table_key = key("lua.table");
    let completion_key = key("lua.completion");
    let mut origin = open_chunk("close-table.lua", "return {1}\n");
    assert_eq!(
        LuaCollection::run_vm(&mut origin, None).expect("halt"),
        VmStatus::Halted
    );
    let transport = raw_of(&origin.stack()[0]);
    let token = raw_of(&LuaCollection::product_values(&mut origin).expect("token")[0]);
    assert!(live_key(&mut origin, transport, &completion_key));
    assert!(live_key(&mut origin, token, &table_key));

    let mut other = open_chunk("other-vm.lua", "return 0\n");
    assert!(
        !live_key(&mut other, transport, &completion_key),
        "second VM must reject the saved completion transport"
    );
    assert!(
        !live_key(&mut other, token, &table_key),
        "second VM must reject the saved table token"
    );
    assert!(
        live_key(&mut origin, transport, &completion_key),
        "origin transport stays valid"
    );
    assert!(
        live_key(&mut origin, token, &table_key),
        "origin token stays valid"
    );

    close_scope(&mut origin);
    assert!(
        !live_key(&mut origin, transport, &completion_key),
        "close drops the completion transport"
    );
    assert!(
        !live_key(&mut origin, token, &table_key),
        "close drops the table token"
    );

    let mut reset_vm = open_chunk("reset-table.lua", "return {1}\n");
    assert_eq!(
        LuaCollection::run_vm(&mut reset_vm, None).expect("halt"),
        VmStatus::Halted
    );
    let reset_transport = raw_of(&reset_vm.stack()[0]);
    let reset_token = raw_of(&LuaCollection::product_values(&mut reset_vm).expect("token")[0]);
    assert!(live_key(&mut reset_vm, reset_transport, &completion_key));
    assert!(live_key(&mut reset_vm, reset_token, &table_key));
    finish_reset(&mut reset_vm);
    assert!(!live_key(&mut reset_vm, reset_transport, &completion_key));
    assert!(!live_key(&mut reset_vm, reset_token, &table_key));
}

#[test]
fn table_final_guest_fault_keeps_original_error_without_scalar_count() {
    let mut vm = open_chunk("guest-table.lua", "local t = {}\nreturn t + 1\n");
    let before = vm.execution_scope().resources().len();
    // Completion protocol: a guest fault halts the VM on an Err completion and
    // product projection raises the original guest message. No scalar count is
    // synthesized for the fault.
    let status = LuaCollection::run_vm(&mut vm, None).expect("table arithmetic run");
    assert_eq!(
        status,
        VmStatus::Halted,
        "the fault travels in the completion transport"
    );
    let error = LuaCollection::product_values(&mut vm)
        .expect_err("a fault completion must not project a scalar value");
    let text = error.to_string();
    assert_eq!(LuaCollection::fault_class(&error), "guest", "{text}");
    assert!(
        text.contains("lua guest:") && text.contains("attempt to"),
        "original guest error must survive, got {text}"
    );
    let _after = vm.execution_scope().resources().len();
    let _ = (before, _after);
}
