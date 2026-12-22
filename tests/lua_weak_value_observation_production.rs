//! Ordinary-source production tests for multi-phase weak-value table observations.
//!
//! Every case compiles real Lua through `strict_lua_compile_options()` (`StrictLuaPlugin`)
//! into a Core `Program` and runs on the product `Vm` + single `LuaHeap` in both default
//! and single-unit fuel (`fuel = 1`) execution modes.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use pd_vm_compat_frontends::{LuaCollection, register_lua_hosts, strict_lua_compile_options};
use vm::{
    HostFunctionRegistry, Value, Vm, VmStatus, VmYieldReason, compile_source_file_with_options,
};

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn exclusive_dir(label: &str) -> TempDirGuard {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let root = std::env::var_os("TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    loop {
        let ticket = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = root.join(format!("{label}-{}-{ticket}", std::process::id()));
        match std::fs::create_dir(&dir) {
            Ok(()) => return TempDirGuard(dir),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => panic!("claim {label} dir: {error}"),
        }
    }
}

fn fixture_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit")
        .join(rel)
}

fn run_lua_file_with_fuel(path: &Path, fuel_step: Option<u64>) -> Vec<Value> {
    let compiled = compile_source_file_with_options(
        path,
        strict_lua_compile_options().expect("strict options"),
    )
    .unwrap_or_else(|error| {
        panic!(
            "{} failed to compile through StrictLuaPlugin: {error}",
            path.display()
        )
    });
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("register lua hosts");
    let mut vm = Vm::new(compiled.program);
    let imports = vm.program().imports.clone();
    let schemas = vm.program().host_import_schemas().to_vec();
    let plan = registry
        .prepare_shared_plan_with_schemas(&imports, &schemas)
        .unwrap_or_else(|error| panic!("{} exact bind plan: {error}", path.display()));
    registry
        .bind_vm_with_plan(&mut vm, &plan)
        .unwrap_or_else(|error| panic!("{} exact bind: {error}", path.display()));

    if let Some(step) = fuel_step {
        vm.set_fuel(step);
        let mut pauses = 0usize;
        loop {
            let status = LuaCollection::run_vm(&mut vm, None)
                .unwrap_or_else(|error| panic!("{} fuel run failed: {error}", path.display()));
            match status {
                VmStatus::Halted => break,
                VmStatus::Yielded => {
                    assert_eq!(
                        vm.last_yield_reason(),
                        Some(VmYieldReason::Fuel),
                        "{} unexpected yield reason",
                        path.display()
                    );
                    pauses += 1;
                    vm.set_fuel(step);
                }
                other => panic!("{} unexpected status: {other:?}", path.display()),
            }
        }
        assert!(
            pauses >= 1,
            "{} expected at least one fuel pause under fuel={step}",
            path.display()
        );
    } else {
        let status = LuaCollection::run_vm(&mut vm, None)
            .unwrap_or_else(|error| panic!("{} default run failed: {error}", path.display()));
        assert_eq!(status, VmStatus::Halted, "{} must halt", path.display());
    }

    let values = LuaCollection::product_values(&mut vm)
        .unwrap_or_else(|error| panic!("{} product_values failed: {error}", path.display()));
    LuaCollection::close_vm(&mut vm)
        .unwrap_or_else(|error| panic!("{} close_vm failed: {error}", path.display()));
    values
}

fn assert_file_default_and_fuel1(rel: &str, expected: &[Value]) {
    let path = fixture_path(rel);
    let default_values = run_lua_file_with_fuel(&path, None);
    assert_eq!(default_values, expected, "{rel} (default VM)");
    let fuel1_values = run_lua_file_with_fuel(&path, Some(1));
    assert_eq!(fuel1_values, expected, "{rel} (fuel=1 VM)");
}

fn assert_source_default_and_fuel1(name: &str, source: &str, expected: &[Value]) {
    let guard = exclusive_dir("lua-weak-value-obs");
    let path = guard.0.join(name);
    std::fs::write(&path, source).expect("write lua source");
    let default_values = run_lua_file_with_fuel(&path, None);
    assert_eq!(default_values, expected, "{name} (default VM)");
    let fuel1_values = run_lua_file_with_fuel(&path, Some(1));
    assert_eq!(fuel1_values, expected, "{name} (fuel=1 VM)");
}

#[test]
fn weak_value_first_collect_clears_key_one_while_live_key_two_and_strong_remain() {
    let source = r#"
local weak = {}
local mode = {}
local strong = {}
mode.__mode = "v"
setmetatable(weak, mode)
do
    local orphan = { tag = 101 }
    orphan.self = orphan
    weak[1] = orphan
    local live2 = { tag = 202 }
    weak[2] = live2
    strong[2] = live2
    local held = { tag = 303 }
    held.self = held
    strong[1] = held
end
collectgarbage("collect")
return rawget(weak, 1) == nil,
    rawget(weak, 2) ~= nil,
    type(rawget(weak, 2)) == "table",
    rawequal(rawget(weak, 2), rawget(strong, 2)),
    rawget(weak, 2).tag,
    rawget(strong, 1) ~= nil,
    rawequal(rawget(strong, 1).self, rawget(strong, 1)),
    rawget(strong, 1).tag
"#;
    assert_source_default_and_fuel1(
        "first-collect-key1-nil-key2-live.lua",
        source,
        &[
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Float(202.0),
            Value::Bool(true),
            Value::Bool(true),
            Value::Float(303.0),
        ],
    );
}

#[test]
fn weak_value_refill_recollect_and_second_write_lifecycle() {
    let source = r#"
local weak = {}
local mode = {}
local strong = {}
mode.__mode = "v"
setmetatable(weak, mode)
do
    local orphan = { tag = 11 }
    orphan.self = orphan
    weak[1] = orphan
    local live2 = { tag = 202 }
    weak[2] = live2
    strong[2] = live2
    local held = { tag = 99 }
    held.self = held
    strong[1] = held
end
collectgarbage("collect")
local after_c1_nil = rawget(weak, 1) == nil
local after_c1_key2 = rawget(weak, 2).tag
do
    local first = { tag = 22 }
    first.self = first
    weak[1] = first
end
local after_r1_non_nil = rawget(weak, 1) ~= nil
local after_r1_is_table = type(rawget(weak, 1)) == "table"
local after_r1_tag = rawget(weak, 1).tag
collectgarbage("collect")
local after_c2_nil = rawget(weak, 1) == nil
local after_c2_strong_ok = rawequal(rawget(strong, 1).self, rawget(strong, 1))
local after_c2_strong_tag = rawget(strong, 1).tag
local after_c2_key2_same = rawequal(rawget(weak, 2), rawget(strong, 2))
do
    local second = { tag = 33 }
    second.self = second
    weak[1] = second
end
local after_r2_non_nil = rawget(weak, 1) ~= nil
local after_r2_is_table = type(rawget(weak, 1)) == "table"
local after_r2_tag = rawget(weak, 1).tag
collectgarbage("collect")
local after_c3_nil = rawget(weak, 1) == nil
local after_c3_strong_tag = rawget(strong, 1).tag
return after_c1_nil,
    after_c1_key2,
    after_r1_non_nil,
    after_r1_is_table,
    after_r1_tag,
    after_c2_nil,
    after_c2_strong_ok,
    after_c2_strong_tag,
    after_c2_key2_same,
    after_r2_non_nil,
    after_r2_is_table,
    after_r2_tag,
    after_c3_nil,
    after_c3_strong_tag
"#;
    assert_source_default_and_fuel1(
        "refill-recollect-second-write.lua",
        source,
        &[
            Value::Bool(true),
            Value::Float(202.0),
            Value::Bool(true),
            Value::Bool(true),
            Value::Float(22.0),
            Value::Bool(true),
            Value::Bool(true),
            Value::Float(99.0),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Float(33.0),
            Value::Bool(true),
            Value::Float(99.0),
        ],
    );
}

#[test]
fn weak_value_refill_control_fixtures_match_production_semantics() {
    for (rel, expected) in [
        ("strict-weak-value-entry/collect.lua", 1.0),
        ("strict-weak-value-entry/still-rooted.lua", 0.0),
        ("strict-weak-value-entry/strong-owner.lua", 0.0),
        ("strict-weak-value-entry/weak-keys.lua", 0.0),
        ("strict-weak-value-refill/refill.lua", 2.0),
        ("strict-weak-value-refill/no-refill.lua", 1.0),
        ("strict-weak-value-refill/refill-key-two.lua", 1.0),
        ("strict-weak-value-refill/strong-writeback.lua", 1.0),
        ("strict-weak-value-recollect/recollect.lua", 1.0),
        ("strict-weak-value-recollect/recollect-no-refill.lua", 1.0),
        ("strict-weak-value-recollect/recollect-key-two.lua", 1.0),
        ("strict-weak-value-refill-twice/refill-twice.lua", 3.0),
        (
            "strict-weak-value-refill-twice/refill-twice-key-two.lua",
            1.0,
        ),
        (
            "strict-weak-value-refill-twice/refill-twice-no-second-collect.lua",
            3.0,
        ),
    ] {
        assert_file_default_and_fuel1(rel, &[Value::Float(expected)]);
    }
}

#[test]
fn weak_value_saved_scalar_next_preserves_read_time_across_collection() {
    for (name, collect_stmt) in [
        (
            "next-before-explicit-collect.lua",
            "collectgarbage('collect')",
        ),
        ("next-before-default-collect.lua", "collectgarbage()"),
        ("next-before-nil-collect.lua", "collectgarbage(nil)"),
    ] {
        let source = format!(
            r#"
collectgarbage('stop')
local weak = {{}}
local mode = {{}}
mode.__mode = 'v'
setmetatable(weak, mode)
do
    local orphan = {{}}
    orphan.self = orphan
    weak[2] = orphan
end
local key_before = next(weak)
local empty_before = key_before == nil
{collect_stmt}
local empty_after = next(weak) == nil
return key_before, empty_before, empty_after
"#
        );
        assert_source_default_and_fuel1(
            name,
            &source,
            &[Value::Float(2.0), Value::Bool(false), Value::Bool(true)],
        );
    }

    let retained_source = r#"
local weak = {}
local mode = {}
mode.__mode = 'v'
setmetatable(weak, mode)
local retained = { tag = 77 }
weak[3] = retained
do
    local orphan = {}
    orphan.self = orphan
    weak[2] = orphan
end
collectgarbage('collect')
local key_after = next(weak)
local empty_after = key_after == nil
return key_after,
    empty_after,
    rawequal(rawget(weak, 3), retained),
    rawget(weak, 3).tag,
    rawget(weak, 2) == nil
"#;
    assert_source_default_and_fuel1(
        "next-strong-retained-after-collect.lua",
        retained_source,
        &[
            Value::Float(3.0),
            Value::Bool(false),
            Value::Bool(true),
            Value::Float(77.0),
            Value::Bool(true),
        ],
    );

    for (rel, expected) in [
        ("strict-weak-next-local/local-after-collect.lua", true),
        ("strict-weak-next-local/local-before-collect.lua", false),
        (
            "strict-weak-next-local/local-before-default-collect.lua",
            false,
        ),
        ("strict-weak-next-local/local-before-nil-collect.lua", false),
        (
            "strict-weak-next-local/local-strong-after-collect.lua",
            false,
        ),
        ("strict-weak-next-local/local-without-collect.lua", false),
    ] {
        assert_file_default_and_fuel1(rel, &[Value::Bool(expected)]);
    }
}

#[test]
fn weak_value_signed_table_pack_survives_collection_with_exact_elements() {
    let source = r#"
local weak = {}
local mode = {}
local strong = table.pack(nil, -7, nil, -1.25e1, -0, 0, nil)
mode.__mode = "v"
setmetatable(weak, mode)
do
    local orphan = {}
    orphan.self = orphan
    weak[1] = orphan
end
collectgarbage("collect")
return rawget(weak, 1) == nil,
    rawlen(weak),
    strong.n,
    strong[1] == nil,
    strong[2],
    strong[3] == nil,
    strong[4],
    strong[5],
    1 / strong[5] < 0,
    strong[6],
    1 / strong[6] > 0,
    strong[7] == nil
"#;
    assert_source_default_and_fuel1(
        "signed-pack-exact-elements.lua",
        source,
        &[
            Value::Bool(true),
            Value::Float(0.0),
            Value::Float(7.0),
            Value::Bool(true),
            Value::Float(-7.0),
            Value::Bool(true),
            Value::Float(-12.5),
            Value::Float(-0.0),
            Value::Bool(true),
            Value::Float(0.0),
            Value::Bool(true),
            Value::Bool(true),
        ],
    );
}
