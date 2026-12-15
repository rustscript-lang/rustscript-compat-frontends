use std::path::{Path, PathBuf};

use pd_vm_compat_frontends::{
    LuaCollection, LuaPlugin, STRICT_LUA_PLUGIN, install_lua_runtime, strict_lua_compile_options,
};
use vm::{SourcePlugin, VmError, VmStatus};

use super::PlanErrorKind;

#[test]
fn strict_pairs_visits_live_entries_after_a_hole() {
    use vm::{OpCode, Value, VmYieldReason};

    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-pairs-hole-sum.lua");
    let program = vm::compile_source_file_with_options(path, strict_lua_compile_options().unwrap())
        .expect("sparse pairs file compiles")
        .program;
    let read = super::import_index(&program, "lua_internal::read_number");
    let code = super::decode_vmbc(&program.code);
    let reads = code
        .windows(2)
        .filter_map(|rows| match rows {
            [(ip, OpCode::Call, operands), (next, ..)] if super::call_import(operands) == read => {
                assert_eq!(operands[2], 2);
                Some((*ip, *next))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(reads.len(), 3);

    let mut guest = super::bind_program(program, LuaCollection::Enabled);
    guest.set_fuel_check_interval(1).unwrap();
    let run_to = |guest: &mut vm::Vm, target| {
        for _ in 0..128 {
            guest.set_fuel(1);
            assert_eq!(guest.run().unwrap(), VmStatus::Yielded);
            assert_eq!(guest.last_yield_reason(), Some(VmYieldReason::Fuel));
            if guest.ip() == target {
                return;
            }
        }
        panic!("did not reach read boundary at {target}");
    };
    for ((ip, next), (key, value)) in reads
        .into_iter()
        .zip([(1.0, 2.0), (3.0, 11.0), (5.0, 19.0)])
    {
        run_to(&mut guest, ip);
        assert_eq!(guest.stack().last(), Some(&Value::Float(key)));
        run_to(&mut guest, next);
        assert_eq!(guest.stack().last(), Some(&Value::Float(value)));
    }
    guest.clear_fuel();
    assert_eq!(guest.run().unwrap(), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(32.0)]);
}

#[test]
fn strict_pairs_defaults_under_an_empty_strong_metatable() {
    check_empty_metatable_iteration("pairs", [("", 32.0), ("-refill", 44.0)]);
}

#[test]
fn strict_ipairs_defaults_under_an_empty_strong_metatable() {
    check_empty_metatable_iteration("ipairs", [("", 2.0), ("-refill", 21.0)]);
}

fn check_empty_metatable_iteration(iterator: &str, cases: [(&str, f64); 2]) {
    use vm::{OpCode, Value, VmYieldReason};

    for (suffix, expected) in cases {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "tests/fixtures/luajit/{iterator}-empty-meta{suffix}.lua"
        ));
        let program =
            vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
                .unwrap_or_else(|err| panic!("{}: {err}", path.display()))
                .program;
        let attach = super::import_index(&program, "lua_internal::set_metatable");
        let read = super::import_index(&program, "lua_internal::read_number");
        let calls = super::decode_vmbc(&program.code)
            .into_iter()
            .filter_map(|(_, opcode, operands)| {
                (opcode == OpCode::Call).then(|| super::call_import(&operands))
            })
            .filter(|import| *import == attach || *import == read)
            .collect::<Vec<_>>();
        let [first, reads @ ..] = calls.as_slice() else {
            panic!("missing attachment and iterator reads: {path:?}");
        };
        assert_eq!(*first, attach, "{path:?}");
        assert!(
            !reads.is_empty() && reads.iter().all(|id| *id == read),
            "{path:?}"
        );
        let mut ordinary = super::bind_program(program.clone(), LuaCollection::Enabled);
        assert_eq!(ordinary.run().unwrap(), VmStatus::Halted);
        assert_eq!(ordinary.stack(), &[Value::Float(expected)], "{path:?}");

        let mut bounded = super::bind_program(program, LuaCollection::Enabled);
        bounded.set_fuel_check_interval(1).unwrap();
        let mut yields = 0;
        let mut halted = false;
        for _ in 0..256 {
            bounded.set_fuel(16);
            match bounded.run().unwrap() {
                VmStatus::Halted => {
                    halted = true;
                    break;
                }
                VmStatus::Yielded => {
                    assert_eq!(bounded.last_yield_reason(), Some(VmYieldReason::Fuel));
                    yields += 1;
                }
                status => panic!("unexpected status {status:?}: {path:?}"),
            }
        }
        assert!(halted && yields > 0, "{path:?}");
        assert_eq!(bounded.stack(), &[Value::Float(expected)], "{path:?}");
    }
}

#[test]
fn strict_empty_metatable_iteration_reads_after_one_full_collection() {
    use crate::heap::{self, GuestClass, LuaHeap};
    use vm::{HostFunctionRegistry, OpCode, Value, Vm, VmYieldReason};

    for (fixture, expected) in [
        ("pairs-empty-meta-after-collect", 32.0),
        ("ipairs-empty-meta-after-collect", 2.0),
        ("pairs-empty-meta-refill-after-collect", 44.0),
        ("ipairs-empty-meta-refill-after-collect", 21.0),
        ("pairs-empty-meta-after-collect-default", 32.0),
        ("ipairs-empty-meta-after-collect-default", 2.0),
        ("pairs-empty-meta-refill-after-collect-nil", 44.0),
        ("ipairs-empty-meta-refill-after-collect-nil", 21.0),
    ] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("tests/fixtures/luajit/{fixture}.lua"));
        let program =
            vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
                .unwrap_or_else(|err| panic!("{fixture}: {err}"))
                .program;
        let attach = super::import_index(&program, "lua_internal::set_metatable");
        let collect = super::import_index(&program, "lua_internal::collect");
        let read = super::import_index(&program, "lua_internal::read_number");
        let calls = super::decode_vmbc(&program.code)
            .into_iter()
            .filter_map(|(ip, opcode, operands)| {
                (opcode == OpCode::Call).then(|| (ip, super::call_import(&operands)))
            })
            .filter(|(_, import)| [attach, collect, read].contains(import))
            .collect::<Vec<_>>();
        let [
            (_, attach_import),
            (collect_ip, collect_import),
            (read_ip, read_import),
            later @ ..,
        ] = calls.as_slice()
        else {
            panic!("missing attach, collect, or read: {fixture}");
        };
        assert_eq!(
            [*attach_import, *collect_import, *read_import],
            [attach, collect, read]
        );
        assert!(later.iter().all(|(_, import)| *import == read));

        let mut guest = Vm::new(program);
        let mut registry = HostFunctionRegistry::empty();
        crate::host_owner::register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut guest).unwrap();
        crate::host_owner::install(&mut guest, crate::host_owner::Collection::Enabled).unwrap();
        guest.set_fuel_check_interval(1).unwrap();
        let run_to = |guest: &mut Vm, target| {
            for _ in 0..256 {
                guest.set_fuel(1);
                assert_eq!(guest.run().unwrap(), VmStatus::Yielded, "{fixture}");
                assert_eq!(guest.last_yield_reason(), Some(VmYieldReason::Fuel));
                if guest.ip() == target {
                    return;
                }
            }
            panic!("{fixture}: did not reach {target}");
        };
        run_to(&mut guest, *collect_ip);
        let (owner, meta) = {
            let [Value::Array(packet)] = guest.stack() else {
                panic!("expected one roots packet");
            };
            let [owner, meta] = packet.as_slice() else {
                panic!("expected two table roots");
            };
            let (owner, meta) = (owner.clone(), meta.clone());
            let mut host = guest.host_context();
            assert_eq!(heap::stats(&mut host).unwrap().collections, 0);
            let heap = host.scope_state::<LuaHeap>().unwrap();
            let (GuestClass::Table(owner), GuestClass::Table(meta)) =
                (heap.guest_class(&owner), heap.guest_class(&meta))
            else {
                panic!("expected issued table roots");
            };
            assert_ne!(owner, meta);
            assert_eq!(heap.metatable(owner).unwrap(), Some(meta));
            (owner, meta)
        };
        run_to(&mut guest, *read_ip);
        {
            let [.., receiver, Value::Float(1.0)] = guest.stack() else {
                panic!(
                    "{fixture}: expected first read arguments, got {:?}",
                    guest.stack()
                );
            };
            let receiver = receiver.clone();
            let mut host = guest.host_context();
            let stats = heap::stats(&mut host).unwrap();
            assert_eq!(stats.collections, 1);
            assert!(!heap::saved_sweep_tail(&mut host).unwrap());
            let heap = host.scope_state::<LuaHeap>().unwrap();
            assert!(
                matches!(heap.guest_class(&receiver), GuestClass::Table(found) if found == owner)
            );
            assert_eq!(heap.metatable(owner).unwrap(), Some(meta));
            for name in ["__mode", "__pairs", "__ipairs", "__index"] {
                assert_eq!(heap.named_value(meta, name).unwrap(), Value::Null);
            }
        }
        guest.clear_fuel();
        assert_eq!(guest.run().unwrap(), VmStatus::Halted);
        assert_eq!(guest.stack(), &[Value::Float(expected)], "{fixture}");
    }
}

#[test]
fn strict_unpack_four_numbers_from_empty_metatable_receiver_after_one_collection() {
    check_unpack_after_one_collection("strict-unpack-empty-meta-after-collect.lua");
}

#[test]
fn strict_unpack_four_numbers_after_one_default_collection() {
    check_unpack_after_one_collection("strict-unpack-empty-meta-after-collect-default.lua");
}

#[test]
fn strict_unpack_four_numbers_after_one_nil_collection() {
    check_unpack_after_one_collection("strict-unpack-empty-meta-after-collect-nil.lua");
}

#[test]
fn strict_unpack_four_numbers_with_nil_start_after_one_explicit_collection() {
    check_nil_start_unpack_after_one_collection(
        "strict-unpack-empty-meta-after-collect-nil-start.lua",
    );
}

#[test]
fn strict_unpack_four_numbers_with_nil_start_after_one_default_collection() {
    check_nil_start_unpack_after_one_collection(
        "strict-unpack-empty-meta-after-collect-default-nil-start.lua",
    );
}

#[test]
fn strict_unpack_four_numbers_with_omitted_end_after_one_default_collection() {
    check_collected_unpack(
        "strict-unpack-empty-meta-after-collect-omitted-end.lua",
        [(1.0, 17.0), (2.0, 29.0), (3.0, 43.0), (4.0, 61.0)],
        143.0,
    );
}

#[test]
fn strict_unpack_four_numbers_with_nil_end_after_one_explicit_collection() {
    check_collected_unpack(
        "strict-unpack-empty-meta-after-collect-nil-end.lua",
        [(1.0, 17.0), (2.0, 29.0), (3.0, 43.0), (4.0, 61.0)],
        143.0,
    );
}

#[test]
fn strict_unpack_four_numbers_with_implicit_bounds_after_one_collection() {
    check_default_bounds_unpack_after_one_collection(
        "strict-unpack-empty-meta-after-collect-implicit-bounds.lua",
    );
}

#[test]
fn strict_unpack_four_numbers_with_one_start_and_omitted_end_after_one_collection() {
    check_default_bounds_unpack_after_one_collection(
        "strict-unpack-empty-meta-after-collect-one-start.lua",
    );
}

#[test]
fn strict_unpack_four_numbers_with_one_start_and_nil_end_after_one_collection() {
    check_default_bounds_unpack_after_one_collection(
        "strict-unpack-empty-meta-after-collect-one-start-nil-end.lua",
    );
}

fn check_default_bounds_unpack_after_one_collection(fixture: &str) {
    check_collected_unpack(
        fixture,
        [(1.0, 17.0), (2.0, 29.0), (3.0, 43.0), (4.0, 61.0)],
        143.0,
    );
}

fn check_unpack_after_one_collection(fixture: &str) {
    check_collected_unpack(
        fixture,
        [(2.0, 21.0), (3.0, 31.0), (4.0, 41.0), (5.0, 71.0)],
        121.0,
    );
}

fn check_nil_start_unpack_after_one_collection(fixture: &str) {
    check_collected_unpack(
        fixture,
        [(1.0, 99.0), (2.0, 21.0), (3.0, 31.0), (4.0, 41.0)],
        139.0,
    );
}

fn check_collected_unpack(fixture: &str, entries: [(f64, f64); 4], expected: f64) {
    use crate::heap::{self, GuestClass, LuaHeap};
    use std::sync::{Arc, Weak};
    use vm::{HostFunctionRegistry, OpCode, Value, Vm, VmYieldReason};

    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit")
        .join(fixture);
    let program = vm::compile_source_file_with_options(path, strict_lua_compile_options().unwrap())
        .expect("empty strong metatable receiver compiles after one full collection")
        .program;
    let attach = super::import_index(&program, "lua_internal::set_metatable");
    let collect = super::import_index(&program, "lua_internal::collect");
    let read = super::import_index(&program, "lua_internal::read_number");
    let code = super::decode_vmbc(&program.code);
    let calls = code
        .windows(2)
        .filter_map(|window| match window {
            [(ip, OpCode::Call, args), (next, ..)] => {
                let id = super::call_import(args);
                [attach, collect, read]
                    .contains(&id)
                    .then_some((id, *ip, *next, args[2]))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    let [(a, attach_ip, _, 2), (c, collect_ip, _, 1), reads @ ..] = calls.as_slice() else {
        panic!("expected attachment, collection and four reads: {calls:?}");
    };
    assert_eq!((*a, *c), (attach, collect));
    assert_eq!(reads.len(), 4);

    let mut guest = Vm::new(program);
    let mut registry = HostFunctionRegistry::empty();
    crate::host_owner::register(&mut registry).unwrap();
    registry.bind_vm_cached(&mut guest).unwrap();
    crate::host_owner::install(&mut guest, crate::host_owner::Collection::Enabled).unwrap();
    guest.set_fuel_check_interval(1).unwrap();
    let run_to = |guest: &mut Vm, target| {
        for _ in 0..256 {
            guest.set_fuel(1);
            assert_eq!(guest.run().unwrap(), VmStatus::Yielded);
            assert_eq!(guest.last_yield_reason(), Some(VmYieldReason::Fuel));
            if guest.ip() == target {
                return;
            }
        }
        panic!("did not reach instruction {target}");
    };
    run_to(&mut guest, *attach_ip);
    let (original_owner, original_meta) = match guest.stack() {
        [Value::Array(owner), Value::Array(meta)] => (Arc::downgrade(owner), Arc::downgrade(meta)),
        stack => panic!("expected original constructor operands: {stack:?}"),
    };
    run_to(&mut guest, *collect_ip);
    let (owner, meta) = {
        let [Value::Array(packet)] = guest.stack() else {
            panic!("expected one roots packet");
        };
        let [
            owner @ Value::Array(owner_arc),
            meta @ Value::Array(meta_arc),
        ] = packet.as_slice()
        else {
            panic!("expected two original table roots");
        };
        assert!(Weak::ptr_eq(&original_owner, &Arc::downgrade(owner_arc)));
        assert!(Weak::ptr_eq(&original_meta, &Arc::downgrade(meta_arc)));
        let (owner, meta) = (owner.clone(), meta.clone());
        let mut host = guest.host_context();
        assert_eq!(heap::stats(&mut host).unwrap().collections, 0);
        let heap = host.scope_state::<LuaHeap>().unwrap();
        let (GuestClass::Table(owner), GuestClass::Table(meta)) =
            (heap.guest_class(&owner), heap.guest_class(&meta))
        else {
            panic!("expected issued tables");
        };
        assert_ne!(owner, meta);
        assert_eq!(heap.metatable(owner).unwrap(), Some(meta));
        assert!(heap.next_guest_empty(meta).unwrap());
        (owner, meta)
    };
    for (&(id, ip, next, argc), (key, value)) in reads.iter().zip(entries) {
        assert_eq!((id, argc), (read, 2));
        run_to(&mut guest, ip);
        let [receiver @ Value::Array(carrier), Value::Float(actual)] = guest.stack() else {
            panic!("expected staged receiver and key: {:?}", guest.stack());
        };
        assert_eq!(*actual, key);
        assert!(Weak::ptr_eq(&original_owner, &Arc::downgrade(carrier)));
        let receiver = receiver.clone();
        {
            let mut host = guest.host_context();
            assert_eq!(heap::stats(&mut host).unwrap().collections, 1);
            assert!(!heap::saved_sweep_tail(&mut host).unwrap());
            let heap = host.scope_state::<LuaHeap>().unwrap();
            assert!(
                matches!(heap.guest_class(&receiver), GuestClass::Table(found) if found == owner)
            );
            assert_eq!(heap.metatable(owner).unwrap(), Some(meta));
            assert!(heap.next_guest_empty(meta).unwrap());
        }
        drop(receiver);
        run_to(&mut guest, next);
        assert_eq!(guest.stack(), &[Value::Float(value)]);
    }
    guest.clear_fuel();
    assert_eq!(guest.run().unwrap(), VmStatus::Halted);
    assert_eq!(guest.stack(), &[Value::Float(expected)]);
    assert_eq!(
        heap::stats(&mut guest.host_context()).unwrap().collections,
        1
    );
}

#[test]
#[cfg(target_os = "linux")]
fn strict_empty_metatable_iteration_after_collect_is_refused_in_fixed_bundles() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/luajit");
    let module = fixtures.join("strict-fixed-module/module.lua");
    for iterator in ["pairs", "ipairs"] {
        let main = fixtures.join(format!("{iterator}-empty-meta-after-collect.lua"));
        let result =
            super::fixed_module::read_and_seal_bundle(&main, "pd_fixed_bundle_fixture", &module);
        let Err(error) = result else {
            panic!("fixed module admitted {iterator}: {main:?}");
        };
        assert!(
            error
                .to_string()
                .contains("expected direct unshadowed literal require"),
            "{iterator}: {error}"
        );
    }
}

#[test]
fn strict_iteration_rejects_unproved_empty_metatable_attachments() {
    for iterator in ["pairs", "ipairs"] {
        let loop_source = format!("for k, v in {iterator}(t) do sum = sum + v end");
        for setup in [
            "local mt = {9}; setmetatable(t, mt)",
            "local mt = {}; setmetatable(t, mt); mt.__mode = 'v'",
            "local mt = {}; setmetatable(t, mt); setmetatable(t, nil)",
            "local mt = {}; setmetatable(t, mt); collectgarbage('collect'); t[1] = 8",
            "local mt = {}; collectgarbage('collect'); setmetatable(t, mt)",
            "local mt = {}; setmetatable(t, mt); collectgarbage('collect'); collectgarbage('collect')",
            "local mt = {}; collectgarbage(); setmetatable(t, mt)",
            "local mt = {}; setmetatable(t, mt); collectgarbage(); collectgarbage(nil)",
            "local mt = {}; setmetatable(t, mt); collectgarbage(nil); t[1] = 8",
            "local mt = {}; mt.__mode = 'v'; setmetatable(t, mt); collectgarbage()",
            "local mt = {9}; setmetatable(t, mt); collectgarbage(nil)",
            "local mt = {}; setmetatable(t, mt); collectgarbage('step')",
            "local mt = {}; mt.__mode = 'v'; setmetatable(t, mt); collectgarbage('collect')",
            "local mt = {9}; setmetatable(t, mt); collectgarbage('collect')",
            "local mt = {}; setmetatable(t, mt); setmetatable(t, nil); collectgarbage('collect')",
            "setmetatable(t, t)",
            &format!("local mt = {{}}; mt.__{iterator} = true; setmetatable(t, mt)"),
        ] {
            let source =
                format!("local t = {{2, 5}}; local sum = 0; {setup}; {loop_source}; return sum");
            assert_planner_refusal(
                &source,
                &loop_source,
                PlanErrorKind::UnsupportedStatement {
                    shape: "generic for",
                },
            );
        }
    }
}

#[test]
fn strict_pairs_uses_final_occupancy_and_preserves_the_empty_seed() {
    for (setup, expected) in [
        ("local a = {}; local total = 7", 7.0),
        (
            "local a = {2}; a[1] = nil; a[5] = 4; a[3] = 13; a[0] = 2; local total = 1",
            20.0,
        ),
        (
            "local a = {2, 3}; a[1] = nil; a[1] = 11; a[2] = 9; a[5] = 7; a[5] = nil; local total = 1",
            21.0,
        ),
        (
            "local a = {9007199254740991, 1}; local total = 0",
            9007199254740992.0,
        ),
    ] {
        let source = format!(
            "{setup}; for unused, item in pairs(a) do total = total + item end; return total"
        );
        assert_eq!(
            super::run_value(&source),
            vm::Value::Float(expected),
            "{source}"
        );
    }
}

#[test]
fn strict_pairs_keeps_generic_for_refusals_outside_the_proof() {
    let prefix = "local t = {2, 5, 11}; t[2] = nil; t[5] = 19; local sum = 0";
    let header = "for k, v in pairs(t) do sum = sum + v end";
    for (setup, loop_source) in [
        (format!("{prefix}; local pairs = 1"), header.into()),
        (format!("{prefix}; local _ENV = 1"), header.into()),
        (
            format!("{prefix}; local m = {{}}; m.__pairs = true; setmetatable(t, m)"),
            header.into(),
        ),
        (
            format!("{prefix}; local m = {{}}; m.__mode = 'v'; setmetatable(t, m)"),
            header.into(),
        ),
        (
            format!("{prefix}; collectgarbage('collect')"),
            header.into(),
        ),
        (format!("{prefix}; local k = 7; t[k] = 3"), header.into()),
        (format!("{prefix}; t[33] = 3"), header.into()),
        (format!("{prefix}; t[4] = 0.5"), header.into()),
        (format!("{prefix}; t[4] = 'text'"), header.into()),
        (
            format!("{prefix}; local owner = {{}}; owner[1] = t"),
            header.into(),
        ),
        (prefix.into(), header.replace("sum + v", "sum + k")),
        (prefix.into(), header.replace("sum + v", "sum - v")),
        (
            prefix.into(),
            header.replace("sum + v", "sum + v; t[5] = nil"),
        ),
        (prefix.into(), header.replace("pairs(t)", "next, t")),
        (prefix.into(), header.replace("pairs(t)", "ipairs((t))")),
        (prefix.into(), header.replace("k, v", "v, v")),
        (
            "local t = {9007199254740992, 1}; local sum = 0".into(),
            header.into(),
        ),
    ] {
        let source = format!("{setup}; {loop_source}; return sum");
        assert_planner_refusal(
            &source,
            &loop_source,
            PlanErrorKind::UnsupportedStatement {
                shape: "generic for",
            },
        );
    }
}

fn assert_planner_refusal(source: &str, at: &str, kind: PlanErrorKind) {
    use super::{Phase, catalog, plan};

    let error = plan::seal_source(source, &catalog()).unwrap_err();
    assert_eq!(error.phase, Phase::Plan, "{source}\n{error}");
    assert_eq!(error.kind, kind, "{source}\n{error}");
    let start = super::span_of(source, at);
    assert_eq!(
        (error.span.start, error.span.end),
        (start, start + at.len() as u32),
        "{source}\n{error}"
    );
}

fn assert_plain_local_function_refusal(source: &str, function: &str) {
    assert_planner_refusal(
        source,
        function,
        PlanErrorKind::UnsupportedStatement {
            shape: "local function",
        },
    );
}

fn assert_true_proxy_refusal(source: &str) {
    assert_planner_refusal(
        source,
        "true",
        PlanErrorKind::UnsupportedCall {
            shape: "newproxy requires literal false",
        },
    );
}

fn replace_requirement(source: &str, from: &str, to: &str) -> String {
    assert!(source.contains(from), "missing {from:?} in fixture");
    source.replacen(from, to, 1)
}

fn weak_string_source(mode: &str, value: &str, read: &str) -> String {
    format!(
        "collectgarbage(\"stop\")\n\
         local watch = {{}}\n\
         local mode = {{}}\n\
         mode.__mode = \"{mode}\"\n\
         setmetatable(watch, mode)\n\
         do\n\
           local value = \"{value}\"\n\
           watch[1] = value\n\
           local orphan = {{}}\n\
           orphan[1] = orphan\n\
         end\n\
         collectgarbage(\"collect\")\n\
         {read}\n"
    )
}

fn write_strict_lua_file(label: &str, source: &str) -> PathBuf {
    static NEXT_FIXTURE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    let temp_root = std::env::var_os("TMPDIR")
        .map(PathBuf::from)
        .expect("TMPDIR must be set for strict Lua source fixtures");
    assert!(temp_root.is_absolute(), "TMPDIR must be an absolute path");
    let directory = temp_root.join("weak-string-source-read");
    std::fs::create_dir_all(&directory).expect("create strict Lua fixture directory under TMPDIR");

    let path = loop {
        let sequence = NEXT_FIXTURE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let candidate = directory.join(format!(
            "strict-lua-weak-string-source-read-{}-{label}-{sequence}.lua",
            std::process::id()
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                use std::io::Write as _;
                file.write_all(source.as_bytes())
                    .expect("write strict Lua source fixture");
                break candidate;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => panic!(
                "create strict Lua source fixture {}: {error}",
                candidate.display()
            ),
        }
    };
    eprintln!("weak-string-source fixture: {}", path.display());
    path
}

#[test]
fn strict_weak_string_source_fixtures_are_tmpdir_scoped_and_parallel_safe() {
    let tmp_root = std::env::var_os("TMPDIR")
        .map(PathBuf::from)
        .expect("TMPDIR must be set for strict Lua source fixtures");
    let fixture_dir = tmp_root.join("weak-string-source-read");
    let parallel_paths = std::thread::scope(|scope| {
        let writers = (0..8)
            .map(|_| scope.spawn(|| write_strict_lua_file("same-label-parallel", "return 17")))
            .collect::<Vec<_>>();
        writers
            .into_iter()
            .map(|writer| writer.join().expect("parallel fixture writer"))
            .collect::<Vec<_>>()
    });
    let replay_path = write_strict_lua_file("same-label-parallel", "return 17");

    let mut all_paths = parallel_paths;
    all_paths.push(replay_path);
    let mut unique_paths = all_paths.clone();
    unique_paths.sort();
    unique_paths.dedup();
    assert_eq!(
        unique_paths.len(),
        all_paths.len(),
        "same-label writes must not collide"
    );
    assert!(
        all_paths
            .iter()
            .all(|path| path.parent() == Some(fixture_dir.as_path())),
        "every fixture must stay below command-local TMPDIR: {all_paths:?}"
    );
    for path in all_paths {
        assert_eq!(
            std::fs::read_to_string(path).expect("read fixture"),
            "return 17"
        );
    }
}

fn compile_strict_lua_file(path: &Path) -> Result<vm::CompiledProgram, vm::SourcePathError> {
    vm::compile_source_file_with_options(
        path,
        strict_lua_compile_options().expect("strict catalog"),
    )
}

fn run_with_test_owner(program: vm::Program) -> (Vec<vm::Value>, crate::heap::HeapStats) {
    use vm::{HostFunctionRegistry, Vm, VmStatus};

    let mut guest = Vm::new(program);
    let mut registry = HostFunctionRegistry::empty();
    crate::host_owner::register(&mut registry).expect("production host registration");
    registry
        .bind_vm_cached(&mut guest)
        .expect("production host schemas bind");
    crate::host_owner::install(&mut guest, crate::host_owner::Collection::Enabled)
        .expect("production Lua runtime");
    assert_eq!(guest.run().expect("strict Lua execution"), VmStatus::Halted);
    let stack = guest.stack().to_vec();
    let stats = crate::heap::stats(&mut guest.host_context()).expect("production heap stats");
    (stack, stats)
}

#[test]
fn strict_weak_string_source_rawget_survives_collection() {
    for (index, (mode, value)) in [
        ("v", "caf\u{e9}-42"),
        ("v", "ordinary-utf8-17"),
        ("kv", "caf\u{e9}-42"),
        ("kv", "ordinary-utf8-17"),
    ]
    .into_iter()
    .enumerate()
    {
        let source = weak_string_source(mode, value, "local seen = rawget(watch, 1)\nreturn seen");
        let path = write_strict_lua_file(&format!("positive-{index}"), &source);
        let compiled = compile_strict_lua_file(&path).unwrap_or_else(|error| {
            panic!(
                "production strict Lua file did not compile: {}: {error}",
                path.display()
            )
        });
        let imports: Vec<_> = compiled
            .program
            .imports
            .iter()
            .map(|import| import.name.as_str())
            .collect();
        assert!(
            imports.contains(&"lua_internal::raw_get_object"),
            "the source must execute the ordinary rawget host path: {imports:?}"
        );
        let (stack, stats) =
            run_with_test_owner(compiled.program.with_local_count(compiled.locals));
        eprintln!(
            "weak-string heap totals: collections={}, last_marked={}, live_nodes={}",
            stats.collections, stats.last_marked, stats.live_nodes
        );
        assert_eq!(stack, [vm::Value::string(value)], "mode {mode}, {path:?}");
        assert_eq!(stats.collections, 1, "a real collection completed");
        assert_eq!(
            stats.last_marked, 2,
            "only the rooted weak table and metatable remain"
        );
        assert_eq!(stats.live_nodes, 2, "the unrelated self-cycle was swept");
    }
}

#[test]
fn strict_weak_string_source_rawget_without_stop_sweeps_orphan_cycle() {
    let source = weak_string_source(
        "v",
        "caf\u{e9}-42",
        "local seen = rawget(watch, 1)\nreturn seen",
    )
    .replacen("collectgarbage(\"stop\")\n", "", 1);
    assert!(!source.contains("collectgarbage(\"stop\")"));

    let path = write_strict_lua_file("without-stop-orphan-cycle", &source);
    let compiled = compile_strict_lua_file(&path)
        .unwrap_or_else(|error| panic!("no-stop strict Lua source did not compile: {error}"));
    let imports: Vec<_> = compiled
        .program
        .imports
        .iter()
        .map(|import| import.name.as_str())
        .collect();
    assert!(imports.contains(&"lua_internal::raw_get_object"));

    let (stack, stats) = run_with_test_owner(compiled.program.with_local_count(compiled.locals));
    eprintln!(
        "no-stop weak-string heap totals: collections={}, last_marked={}, live_nodes={}",
        stats.collections, stats.last_marked, stats.live_nodes
    );
    assert_eq!(stack, [vm::Value::string("caf\u{e9}-42")]);
    assert_eq!(stats.collections, 1, "the explicit collection completed");
    assert_eq!(stats.last_marked, 2);
    assert_eq!(stats.live_nodes, 2);
}

#[test]
fn strict_weak_string_source_rawlen_control_stays_one_after_collection() {
    let source = weak_string_source("v", "caf\u{e9}-42", "return rawlen(watch)");
    let path = write_strict_lua_file("rawlen-control", &source);
    let compiled = compile_strict_lua_file(&path)
        .unwrap_or_else(|error| panic!("rawlen control did not compile: {error}"));
    let (stack, stats) = run_with_test_owner(compiled.program.with_local_count(compiled.locals));
    assert_eq!(stack, [vm::Value::Float(1.0)]);
    assert_eq!(stats.collections, 1);
    assert_eq!(stats.last_marked, 2);
    assert_eq!(stats.live_nodes, 2);
}

#[test]
fn strict_weak_string_source_rawget_refusals_keep_the_parent_diagnostics() {
    let positive_shape = weak_string_source(
        "v",
        "caf\u{e9}-42",
        "local seen = rawget(watch, 1)\nreturn seen",
    );
    let cases = [
        (
            "missing-slot",
            positive_shape.replace("watch[1] = value", "watch[2] = value"),
            "the read table may have had a metatable set",
        ),
        (
            "read-slot-two",
            positive_shape.replace("rawget(watch, 1)", "rawget(watch, 2)"),
            "the read table may have had a metatable set",
        ),
        (
            "mode-mutated",
            positive_shape.replace(
                "collectgarbage(\"collect\")",
                "mode.__mode = \"k\"\ncollectgarbage(\"collect\")",
            ),
            "the read table may have had a metatable set",
        ),
        (
            "last-write-nil",
            positive_shape.replace("local seen = rawget", "watch[1] = nil\nlocal seen = rawget"),
            "the read table may have had a metatable set",
        ),
        (
            "last-write-table",
            positive_shape.replace(
                "local seen = rawget",
                "do\n  local replacement = {}\n  watch[1] = replacement\nend\nlocal seen = rawget",
            ),
            "the read table may have had a metatable set",
        ),
        (
            "metatable-changed",
            positive_shape.replace(
                "local seen = rawget",
                "setmetatable(watch, nil)\nlocal seen = rawget",
            ),
            "the read table may have had a metatable set",
        ),
        (
            "rawget-shadowed",
            positive_shape.replace(
                "local seen = rawget",
                "local rawget = 0\nlocal seen = rawget",
            ),
            "ShadowedBuiltin { spelling: \"rawget\"",
        ),
    ];
    for (label, source, prior_diagnostic) in cases {
        let path = write_strict_lua_file(label, &source);
        let error = match compile_strict_lua_file(&path) {
            Err(error) => error,
            Ok(_) => panic!("{label} compiled but must be rejected before VM execution"),
        };
        let rendered = error.to_string();
        assert!(
            rendered.contains(prior_diagnostic),
            "{label} changed its parent diagnostic: {rendered}"
        );
    }
}

#[test]
fn strict_weak_string_source_rejects_unproven_write_boundaries() {
    let positive_shape = weak_string_source(
        "v",
        "caf\u{e9}-42",
        "local seen = rawget(watch, 1)\nreturn seen",
    );
    let cases = [
        (
            "binding-self-reassignment",
            positive_shape.replace(
                "setmetatable(watch, mode)",
                "setmetatable(watch, mode)\nwatch = watch",
            ),
            "table local is not a number assignment target",
        ),
        (
            "binding-reassigned-empty",
            positive_shape.replace(
                "setmetatable(watch, mode)",
                "setmetatable(watch, mode)\nwatch = {}",
            ),
            "table local is not a number assignment target",
        ),
        (
            "alias-table-write",
            positive_shape.replace(
                "watch[1] = value",
                "local alias = watch\n  alias[1] = value",
            ),
            "local initializer aliases another local",
        ),
        (
            "alias-value-write",
            positive_shape.replace(
                "watch[1] = value",
                "local alias = value\n  watch[1] = alias",
            ),
            "local initializer aliases another local",
        ),
        (
            "cross-block-write",
            positive_shape.replace("watch[1] = value", "do\n    watch[1] = value\n  end"),
            "the read table may have had a metatable set",
        ),
        (
            "conditional-write",
            positive_shape.replace(
                "watch[1] = value",
                "if true then\n    watch[1] = value\n  end",
            ),
            "if condition must be a numeric < or an == against nil",
        ),
        (
            "do-inner-override",
            positive_shape.replace("watch[1] = value\n", "watch[1] = value\n  watch[1] = {}\n"),
            "the read table may have had a metatable set",
        ),
        (
            "non-string-initial",
            positive_shape.replace("local value = \"caf\u{e9}-42\"", "local value = 42"),
            "the read table may have had a metatable set",
        ),
    ];
    for (label, source, diagnostic) in cases {
        let path = write_strict_lua_file(label, &source);
        let error = match compile_strict_lua_file(&path) {
            Err(error) => error,
            Ok(_) => panic!("{label} compiled but must remain outside the weak-string proof"),
        };
        let rendered = error.to_string();
        assert!(
            rendered.contains(diagnostic),
            "{label} changed its first diagnostic: {rendered}"
        );
    }
}

#[test]
fn seal_gate_scoped_finalizer_requires_mutable_true_proxy_and_fixed_arity() {
    let source = include_str!("../fixtures/luajit/strict-userdata/finalizer-publish.lua");
    let constant = replace_requirement(source, "local u =", "const u =");
    // The ordinary planner reports just the binding name for a const local.
    assert_planner_refusal(
        &constant,
        "u",
        PlanErrorKind::UnsupportedStatement {
            shape: "const local",
        },
    );
    let bare_proxy = replace_requirement(source, "newproxy(true)", "newproxy(false)");
    let function = &bare_proxy[bare_proxy.find("local function").unwrap()..];
    let (function, _) = function.split_once("\n    local mt").unwrap();
    assert_plain_local_function_refusal(&bare_proxy, function);
    let two_params = replace_requirement(source, "check(proxy)", "check(proxy, other_arg)");
    assert_true_proxy_refusal(&two_params);
}

#[test]
fn seal_gate_retained_metatable_requires_uninitialised_outer_local() {
    let source =
        include_str!("../fixtures/luajit/strict-userdata/finalizer-metatable-root-no-write.lua");
    let initialised = replace_requirement(source, "local keep\n", "local keep = 1\n");
    assert_true_proxy_refusal(&initialised);
}

#[test]
fn seal_gate_callable_root_distinguishes_bare_proxy_from_installation() {
    let callable = include_str!("../fixtures/luajit/strict-userdata/callable-same.lua");
    let with_metatable = replace_requirement(callable, "newproxy(false)", "newproxy(true)");
    assert_true_proxy_refusal(&with_metatable);

    let install = include_str!("../fixtures/luajit/strict-userdata/finalizer-install.lua");
    let bare_proxy = replace_requirement(install, "newproxy(true)", "newproxy(false)");
    let function = &bare_proxy[bare_proxy.find("local function").unwrap()..];
    let (function, _) = function.split_once("\nlocal mt").unwrap();
    assert_plain_local_function_refusal(&bare_proxy, function);
    let value_return = replace_requirement(install, "\nreturn", "\nreturn true");
    assert_true_proxy_refusal(&value_return);
}

#[test]
fn seal_gate_producer_requires_fixed_arity_and_a_resolved_initializer_call() {
    for (function, tail) in [
        ("local function f(x) return x end", "local a = f(1)"),
        ("local function f(x, y) return x, y end", "f(1, 2)"),
        (
            "local function f(x, y) return x, y end",
            "local f = 0\nlocal a = f(1, 2)",
        ),
    ] {
        assert_plain_local_function_refusal(&format!("{function}\n{tail}"), function);
    }
}

#[test]
fn seal_gate_completion_requires_exact_marker_sequence_and_empty_return() {
    let source = include_str!("../fixtures/luajit/strict-userdata/finalizer-complete.lua");
    for (from, to) in [
        ("\nreturn", "\nlocal extra = 0\nreturn"),
        ("\ndo end\ndo do end end\n", "\ndo do end end\ndo end\n"),
        ("\nreturn", "\nreturn true"),
    ] {
        assert_true_proxy_refusal(&replace_requirement(source, from, to));
    }
}

#[test]
fn strict_finalizer_callback_admits_one_literal_run_control() {
    use super::plan::{ExprPlan, HostOrigin, SiteOrigin};
    use vm::{HostParamPassing, HostTypeSchema};

    const ABSENT: &str = "lua_internal::collectgarbage_option_absent";
    let source = include_str!("../fixtures/luajit/strict-userdata/finalizer-complete.lua");
    let baseline = super::plan::seal_source(source, &super::catalog()).unwrap();
    assert!(baseline.sites().is_empty());
    let original = super::emit::emit(&baseline).unwrap();
    for option in ["stop", "restart"] {
        let terminal = r#"error("\000\255", 0)"#;
        let call_text = format!("collectgarbage('{option}')");
        let added = format!("{call_text}\n        ");
        let source = replace_requirement(source, terminal, &format!("{added}{terminal}"));
        let plan = super::plan::seal_source(&source, &super::catalog())
            .unwrap_or_else(|err| panic!("{option} must seal: {:?}: {err}", err.phase));
        let [site] = plan.sites() else {
            panic!("one source call: {option}");
        };
        let start = super::span_of(&source, &call_text);
        assert_eq!(
            (site.span.start, site.span.end),
            (start, start + call_text.len() as u32)
        );
        assert_eq!((site.line, site.column), (8, 9));
        assert_eq!(site.origin, SiteOrigin::FinalizerRunControl);
        assert!(site.roots.is_empty());
        assert!(matches!(&site.args[..], [ExprPlan::String { value, .. }] if value == option));
        let call = &plan.calls()[site.call as usize];
        assert_eq!(call.origin, HostOrigin::Source(site.id));
        assert_eq!(call.span, site.span);
        assert_eq!(call.target.name, ABSENT);
        let schema = &call.target.schema;
        let [parameter] = schema.params.as_slice() else {
            panic!("no data argument in the bound schema");
        };
        assert_eq!(parameter.name, "option");
        assert_eq!(parameter.schema, HostTypeSchema::String);
        assert_eq!(parameter.passing, HostParamPassing::Value);
        assert_eq!(schema.return_type, HostTypeSchema::Unknown);

        let old = baseline.budget();
        assert_eq!(
            plan.budget(),
            super::plan::Budget {
                source_bytes: old.source_bytes + added.len() as u32,
                call_sites: old.call_sites + 1,
                host_calls: old.host_calls + 1,
                ast_nodes: old.ast_nodes + 4, // statement, call, callee, literal
                plan_nodes: old.plan_nodes + 4,
                instructions: old.instructions + 1, // one child let, not VM opcodes
                locals: old.locals + 1,             // the discarded result
                ..old
            }
        );
        let ir = super::emit::emit(&plan).unwrap();
        assert_eq!(ir.stmts.len(), original.stmts.len());
        assert_eq!(original.function_impls.len(), 1);
        assert_eq!(ir.function_impls.len(), 1);
        let base_child = original.function_impls.values().next().unwrap();
        let child = ir.function_impls.values().next().unwrap();
        assert_eq!(child.body_stmts.len(), base_child.body_stmts.len() + 1);
        assert!(
            matches!(child.body_expr, vm::Expr::Bytes(ref bytes) if bytes == &[1, 2, 2, 0, 0, 255])
        );
        assert!(
            matches!(child.body_stmts.last(), Some(vm::Stmt::Let { expr: vm::Expr::Call(_, _, args, _, _), line: 8, .. })
            if matches!(&args[..], [vm::Expr::String(value)] if value == option))
        );
        println!(
            "{option}: exact source site {:?}, IR budget {:?} -> {:?}",
            site.span,
            old,
            plan.budget()
        );
    }
}

#[test]
fn strict_finalizer_callback_admits_one_literal_pacing_change() {
    use super::plan::{ExprPlan, HostOrigin, SiteOrigin};
    use vm::{BuiltinFunction, HostParamPassing, HostTypeSchema, OpCode, Value};

    const TARGET: &str = "lua_internal::collectgarbage_option";
    let source = include_str!("../fixtures/luajit/strict-userdata/finalizer-complete.lua");
    let catalog = super::catalog();
    let baseline = super::plan::seal_source(source, &catalog).unwrap();
    assert!(baseline.sites().is_empty());
    let old = baseline.budget();
    let terminal = r#"error("\000\255", 0)"#;

    for option in ["setpause", "setstepmul"] {
        for data in [0, 2_147_483_647] {
            let call_text = format!("collectgarbage('{option}', {data})");
            let added = format!("{call_text}\n        ");
            let source = replace_requirement(source, terminal, &format!("{added}{terminal}"));
            let plan = super::plan::seal_source(&source, &catalog)
                .unwrap_or_else(|err| panic!("{call_text} must seal: {:?}: {err}", err.phase));
            let [site] = plan.sites() else {
                panic!("one source call: {call_text}");
            };
            let start = super::span_of(&source, &call_text);
            assert_eq!(
                (site.span.start, site.span.end),
                (start, start + call_text.len() as u32)
            );
            assert_eq!((site.line, site.column), (8, 9));
            assert_eq!(site.origin, SiteOrigin::FinalizerRunControl);
            assert!(site.roots.is_empty());
            let data_start = start + call_text.find(", ").unwrap() as u32 + 2;
            assert!(matches!(site.args.as_slice(),
                [ExprPlan::String { value: mode, .. }, ExprPlan::Number { value, span }]
                if mode == option && *value == f64::from(data)
                    && (span.start, span.end) == (data_start, start + call_text.len() as u32 - 1)));
            let call = &plan.calls()[site.call as usize];
            assert_eq!(call.origin, HostOrigin::Source(site.id));
            assert_eq!(call.span, site.span);
            assert_eq!(call.target.name, TARGET);
            assert_eq!(
                plan.budget(),
                super::plan::Budget {
                    source_bytes: old.source_bytes + added.len() as u32,
                    ast_nodes: old.ast_nodes + 5,
                    plan_nodes: old.plan_nodes + 5,
                    call_sites: old.call_sites + 1,
                    host_calls: old.host_calls + 1,
                    instructions: old.instructions + 1,
                    locals: old.locals + 1,
                    ..old
                }
            );

            let program = super::compile_source(&source);
            let import = super::import_index(&program, TARGET);
            assert_eq!(program.imports[import].arity, 2);
            let schema = program.host_import_schemas()[import].as_ref().unwrap();
            assert_eq!(schema, &call.target.schema);
            assert_eq!(schema.return_type, HostTypeSchema::Unknown);
            assert_eq!(
                schema
                    .params
                    .iter()
                    .map(|p| (p.name.as_str(), &p.schema, p.passing))
                    .collect::<Vec<_>>(),
                [
                    ("option", &HostTypeSchema::String, HostParamPassing::Value),
                    ("data", &HostTypeSchema::Unknown, HostParamPassing::Value),
                ]
            );
            let [child] = program.script_functions.as_slice() else {
                panic!("one callback");
            };
            let code = super::decode_vmbc(&program.code);
            let calls = |index| {
                code.iter().enumerate().filter(move |(_, (_, op, args))| {
                    *op == OpCode::Call && super::call_import(args) == index
                })
            };
            let [(option_pc, (ip, _, args))] = calls(import).collect::<Vec<_>>()[..] else {
                panic!("one scheduler option call");
            };
            let [(assert_pc, (assert_ip, _, _))] =
                calls(usize::from(BuiltinFunction::Assert.call_index()))
                    .filter(|(_, (ip, _, args))| *ip >= child.entry_ip as usize && args[2] == 1)
                    .collect::<Vec<_>>()[..]
            else {
                panic!("one callback assertion");
            };
            assert!(child.entry_ip as usize <= *assert_ip && assert_pc < option_pc);
            assert!(*ip < child.end_ip as usize);
            assert_eq!(args[2], 2);
            let constant = |pc: usize| {
                assert_eq!(code[pc].1, OpCode::Ldc);
                &program.constants[super::jump_target(&code[pc].2)]
            };
            assert_eq!(constant(option_pc - 2), &Value::string(option));
            assert_eq!(constant(option_pc - 1), &Value::Float(f64::from(data)));
            assert_eq!(code[option_pc + 1].1, OpCode::Stloc);
            let ret = code.len() - 1;
            assert!(option_pc + 1 < ret);
            assert_eq!(code[ret].1, OpCode::Ret);
            assert!(
                matches!(constant(ret - 1), Value::Bytes(bytes) if bytes.as_slice() == [1, 2, 2, 0, 0, 255])
            );
            println!(
                "{call_text}: decoded call at {ip:#x}; budget {old:?} -> {:?}",
                plan.budget()
            );
        }
        let source = replace_requirement(
            source,
            terminal,
            &format!("collectgarbage('{option}', 2147483648)\n        {terminal}"),
        );
        let (_, body) = source.split_once("local function check(proxy)\n").unwrap();
        let (body, _) = body.split_once("\n    end\n").unwrap();
        assert_planner_refusal(
            &source,
            body.trim_start(),
            PlanErrorKind::UnsupportedStatement {
                shape: "userdata callable body",
            },
        );
    }
}

#[test]
fn strict_finalizer_callback_rejects_other_pacing_forms() {
    use super::{Phase, ast::Span, plan, resolve::BindingKind};

    let complete = include_str!("../fixtures/luajit/strict-userdata/finalizer-complete.lua");
    let terminal = r#"error("\000\255", 0)"#;
    let at_terminal = |source: &str, call: &str| {
        replace_requirement(source, terminal, &format!("{call}\n        {terminal}"))
    };
    let catalog = super::catalog();
    for option in ["setpause", "setstepmul"] {
        let illegal_data = [
            "", ", nil", ", -1", ", -0", ", 1.0", ", 1e0", ", (1)", ", 0x1", ", 0b1", ", 1LL",
            ", 1ULL", ", '1'", ", 1 + 0", ", proxy", ", 1, nil",
        ];
        for call in illegal_data
            .map(|data| format!("collectgarbage('{option}'{data})"))
            .into_iter()
            .chain([
                format!("collectgarbage(('{option}'), 1)"),
                format!("collectgarbage('set' .. '{}', 1)", &option[3..]),
            ])
        {
            let source = at_terminal(complete, &call);
            let (_, body) = source.split_once("local function check(proxy)\n").unwrap();
            let (body, _) = body.split_once("\n    end\n").unwrap();
            assert_planner_refusal(
                &source,
                body.trim_start(),
                PlanErrorKind::UnsupportedStatement {
                    shape: "userdata callable body",
                },
            );
        }

        let call = format!("collectgarbage('{option}', 1)");
        let valid = at_terminal(complete, &call);
        plan::seal_source(&valid, &catalog).expect("unbound callee must seal");
        // Preserve the exact callback body shape and rebind only the unused peer.
        let shadow = replace_requirement(
            &valid,
            "local other = newproxy(false)",
            "local collectgarbage = newproxy(false)",
        );
        let unit = plan::analyze(&shadow).unwrap();
        let start = shadow.find(&call).unwrap();
        let callee_span = Span::new(start, start + "collectgarbage".len());
        let resolution = unit.resolution();
        let callee = resolution
            .uses
            .iter()
            .find(|site| site.span == callee_span)
            .unwrap();
        let binding = callee.binding.expect("callee resolves to the rebound peer");
        let peer = &resolution.bindings[binding];
        let decl = shadow.find("local collectgarbage =").unwrap() + "local ".len();
        assert_eq!(peer.span, Span::new(decl, decl + "collectgarbage".len()));
        assert_eq!(peer.kind, BindingKind::Local);
        assert_eq!(peer.function_id, callee.function_id);
        let err = plan::seal_source(&shadow, &catalog).expect_err("shadowed callee");
        assert_eq!(
            (err.phase, err.span, err.kind),
            (
                Phase::Plan,
                callee_span,
                PlanErrorKind::ShadowedBuiltin {
                    spelling: "collectgarbage".into(),
                    binding
                }
            )
        );

        let assertion = "assert(rawequal(t[1], proxy))";
        let ordinary = valid
            .split_once("    local mt = getmetatable(u)")
            .unwrap()
            .0
            .strip_prefix("do\n")
            .unwrap()
            .replace("newproxy(true)", "newproxy(false)")
            + "return pcall(check, u)";
        for (label, source) in [
            (
                "two setters",
                at_terminal(
                    complete,
                    &format!("{call}\n        collectgarbage('setstepmul', 2)"),
                ),
            ),
            (
                "setter and stop",
                at_terminal(complete, &format!("{call}\n        collectgarbage('stop')")),
            ),
            (
                "extra statement",
                at_terminal(complete, &format!("{call}\n        do end")),
            ),
            (
                "before assertion",
                replace_requirement(complete, assertion, &format!("{call}\n        {assertion}")),
            ),
            (
                "after terminal",
                replace_requirement(complete, terminal, &format!("{terminal}\n        {call}")),
            ),
            (
                "expression",
                replace_requirement(complete, terminal, &format!("return {call}")),
            ),
            (
                "local initializer",
                at_terminal(complete, &format!("local ignored = {call}")),
            ),
            (
                "parenthesized callee",
                at_terminal(complete, &format!("(collectgarbage)('{option}', 1)")),
            ),
            ("ordinary callable", ordinary),
            (
                "invoke",
                at_terminal(
                    include_str!("../fixtures/luajit/strict-userdata/finalizer-invoke.lua"),
                    &call,
                ),
            ),
            (
                "child metatable write",
                at_terminal(
                    include_str!(
                        "../fixtures/luajit/strict-userdata/finalizer-child-metatable-write.lua"
                    ),
                    &call,
                ),
            ),
            (
                "retire",
                at_terminal(
                    include_str!("../fixtures/luajit/strict-userdata/finalizer-retire.lua"),
                    &call,
                ),
            ),
            (
                "fresh completion",
                at_terminal(
                    include_str!(
                        "../fixtures/luajit/strict-userdata/finalizer-settled-fresh-complete.lua"
                    ),
                    &call,
                ),
            ),
        ] {
            let err = plan::seal_source(&source, &catalog).expect_err(label);
            assert_eq!(err.phase, Phase::Plan, "{label}: {err}");
        }
    }
}

#[test]
fn strict_finalizer_callback_keeps_other_option_forms_out_of_scope() {
    let complete = include_str!("../fixtures/luajit/strict-userdata/finalizer-complete.lua");
    let terminal = r#"error("\000\255", 0)"#;
    let at_terminal = |s: &str, option: &str| {
        replace_requirement(s, terminal, &format!("{option}\n        {terminal}"))
    };
    for option in [
        "collectgarbage()",
        "collectgarbage('step')",
        "collectgarbage('collect')",
        "collectgarbage('setpause', 155.0)",
        "collectgarbage('setstepmul', '33')",
        "collectgarbage('stop', nil)",
        "collectgarbage('restart', 0)",
        "collectgarbage('restart')\n        collectgarbage('stop')",
        "collectgarbage(('stop'))",
        "collectgarbage('st' .. 'op')",
        "collectgarbage 'stop'",
        "local ignored = collectgarbage('stop')",
        "do collectgarbage('stop') end",
    ] {
        let source = at_terminal(complete, option);
        let (_, body) = source.split_once("local function check(proxy)\n").unwrap();
        let (body, _) = body.split_once("\n    end\n").unwrap();
        assert_planner_refusal(
            &source,
            body.trim_start(),
            PlanErrorKind::UnsupportedStatement {
                shape: "userdata callable body",
            },
        );
    }
    let valid = at_terminal(complete, "collectgarbage('stop')");
    // Change only the unused peer's name, so the callback keeps its exact shape.
    let shadow = replace_requirement(
        &valid,
        "local other = newproxy(false)",
        "local collectgarbage = newproxy(false)",
    );
    let mut control_function = None;
    for (source, shadowed) in [(&valid, false), (&shadow, true)] {
        use super::{
            ast::{Span, Stmt},
            plan,
            resolve::BindingKind,
        };

        let unit = plan::analyze(source).expect("callback source analyzes");
        let Stmt::Do { body, .. } = &unit.chunk().body.stmts[0] else {
            panic!("expected finalizer installation block");
        };
        let Stmt::LocalFunction { name, func, .. } = &body.stmts[1] else {
            panic!("expected callback definition");
        };
        assert!(name.is("check"));
        let [proxy] = func.params.as_slice() else {
            panic!("expected one callback parameter");
        };
        assert!(proxy.is("proxy"));
        assert_eq!(func.body.stmts.len(), 6);

        let start = source.find("collectgarbage('stop')").unwrap();
        let callee_span = Span::new(start, start + "collectgarbage".len());
        let resolution = unit.resolution();
        let callee = resolution
            .uses
            .iter()
            .find(|site| site.span == callee_span)
            .unwrap();
        let param = resolution
            .bindings
            .iter()
            .find(|binding| binding.span == proxy.span)
            .unwrap();
        assert_eq!(param.kind, BindingKind::Param);
        assert_eq!(callee.function_id, param.function_id);
        println!(
            "callback function {}: callee {:?}, binding {:?}",
            callee.function_id, callee.span, callee.binding
        );
        if shadowed {
            assert_eq!(Some(callee.function_id), control_function);
            let binding = callee
                .binding
                .expect("callee must resolve to the callback local");
            let declaration = &resolution.bindings[binding];
            let start = source.find("local collectgarbage =").unwrap() + "local ".len();
            assert_eq!(
                declaration.span,
                Span::new(start, start + "collectgarbage".len())
            );
            assert_eq!(declaration.name, b"collectgarbage");
            assert_eq!(declaration.kind, BindingKind::Local);
            assert_eq!(declaration.function_id, callee.function_id);
            let err = plan::seal_source(source, &super::catalog()).expect_err("shadowed callee");
            assert_eq!(err.phase, super::Phase::Plan, "{err}");
            assert_eq!(err.span, callee_span, "{err}");
            assert_eq!(
                err.kind,
                PlanErrorKind::ShadowedBuiltin {
                    spelling: "collectgarbage".into(),
                    binding
                },
                "{err}"
            );
            println!("local declaration {:?}; {err}", declaration.span);
        } else {
            assert_eq!(callee.binding, None);
            control_function = Some(callee.function_id);
            plan::seal_source(source, &super::catalog()).expect("unbound callee must seal");
        }
    }

    let ordinary = valid
        .split_once("    local mt = getmetatable(u)")
        .unwrap()
        .0
        .strip_prefix("do\n")
        .unwrap()
        .replace("newproxy(true)", "newproxy(false)")
        + "return pcall(check, u)";
    let moved = replace_requirement(
        complete,
        "assert(rawequal(t[1], proxy))",
        "collectgarbage('stop')\n        assert(rawequal(t[1], proxy))",
    );
    let terminal_expr = replace_requirement(complete, terminal, "return collectgarbage('stop')");
    for (label, source) in [
        (
            "parenthesized callee",
            at_terminal(complete, "(collectgarbage)('stop')"),
        ),
        ("before assertion", moved),
        ("expression", terminal_expr),
        ("ordinary", ordinary),
        (
            "invoke",
            at_terminal(
                include_str!("../fixtures/luajit/strict-userdata/finalizer-invoke.lua"),
                "collectgarbage('stop')",
            ),
        ),
        (
            "child metatable",
            at_terminal(
                include_str!(
                    "../fixtures/luajit/strict-userdata/finalizer-child-metatable-write.lua"
                ),
                "collectgarbage('stop')",
            ),
        ),
        (
            "retire",
            at_terminal(
                include_str!("../fixtures/luajit/strict-userdata/finalizer-retire.lua"),
                "collectgarbage('restart')",
            ),
        ),
        (
            "fresh completion",
            at_terminal(
                include_str!(
                    "../fixtures/luajit/strict-userdata/finalizer-settled-fresh-complete.lua"
                ),
                "collectgarbage('restart')",
            ),
        ),
    ] {
        let err = super::plan::seal_source(&source, &super::catalog()).expect_err(label);
        assert_eq!(err.phase, super::Phase::Plan, "{label}: {err}");
    }
}

#[test]
fn strict_finalizer_callback_rejects_gc_step_at_plan() {
    let source = include_str!("../fixtures/luajit/strict-userdata/finalizer-complete.lua");
    let terminal_error = r#"error("\000\255", 0)"#;
    let with_step = replace_requirement(
        source,
        terminal_error,
        &format!("collectgarbage(\"step\")\n        {terminal_error}"),
    );
    let (_, callback) = with_step
        .split_once("local function check(proxy)\n")
        .unwrap();
    let (body, _) = callback.split_once("\n    end\n").unwrap();
    assert_planner_refusal(
        &with_step,
        body.trim_start(),
        PlanErrorKind::UnsupportedStatement {
            shape: "userdata callable body",
        },
    );
}

#[test]
fn seal_gate_retirement_requires_exact_marker_sequence_and_empty_return() {
    let source = include_str!("../fixtures/luajit/strict-userdata/finalizer-retire.lua");
    for (from, to) in [
        ("\ndo do do end end end\n", "\n"),
        (
            "\ndo do do end end end\ndo do do do end end end end\n",
            "\ndo do do do end end end end\ndo do do end end end\n",
        ),
        ("\nreturn", "\nreturn true"),
    ] {
        assert_true_proxy_refusal(&replace_requirement(source, from, to));
    }
}

#[test]
fn seal_gate_reclaim_requires_collection_after_retirement_and_empty_return() {
    let source = include_str!("../fixtures/luajit/strict-userdata/finalizer-reclaim.lua");
    for (from, to) in [
        ("\nreturn", "\nlocal extra = 0\nreturn"),
        (
            "\ndo do do do end end end end\ncollectgarbage(\"collect\")\n",
            "\ncollectgarbage(\"collect\")\ndo do do do end end end end\n",
        ),
        ("\nreturn", "\nreturn true"),
    ] {
        assert_true_proxy_refusal(&replace_requirement(source, from, to));
    }
}

#[test]
fn plain_scoped_function_is_not_a_finalizer_installation() {
    assert_plain_local_function_refusal("do local function f() end end", "local function f() end");
}

#[test]
fn plain_scoped_function_after_a_local_is_not_a_metatable_root() {
    assert_plain_local_function_refusal(
        "local n = 1; do local x = 1; local function f() end end; return n",
        "local function f() end",
    );
}

#[test]
fn plain_function_after_a_number_is_not_a_userdata_callable() {
    assert_plain_local_function_refusal(
        "local n = 1; local function f(x) return x end; return n",
        "local function f(x) return x end",
    );
}

#[test]
fn plain_function_without_an_invocation_is_not_a_producer() {
    for function in [
        "local function f() end",
        "local function f(x, y) return x, y end",
    ] {
        assert_plain_local_function_refusal(function, function);
    }
}

#[test]
fn typed_userdata_plan_seals_binding_literals_and_collection_roots() {
    use super::{
        BuiltinOp,
        plan::{BindingKindPlan, CompilerOp, HostOrigin},
    };
    use vm::{Expr, Stmt};

    let source = include_str!("../fixtures/luajit/strict-userdata/identity-distinct.lua");
    let planned = super::planned(source);
    assert_eq!(
        planned
            .bindings()
            .iter()
            .map(|binding| (binding.id, binding.kind))
            .collect::<Vec<_>>(),
        [
            (0, BindingKindPlan::TableLocal),
            (1, BindingKindPlan::UserdataLocal),
            (2, BindingKindPlan::UserdataLocal)
        ]
    );
    assert_eq!(
        (
            planned.budget().bindings,
            planned.budget().instructions,
            planned.budget().locals,
            planned.budget().host_calls
        ),
        (3, 5, 4, 6)
    );
    assert_eq!(
        planned.calls()[1].origin,
        HostOrigin::Compiler(CompilerOp::AllocUserdataLocal)
    );
    assert_eq!(
        planned.calls()[3].origin,
        HostOrigin::Compiler(CompilerOp::SetNumberUserdata)
    );
    let ir = super::emit::emit(&planned).unwrap();
    let [
        Stmt::Let { index: table, .. },
        Stmt::Let {
            expr: Expr::Call(_, _, a, _, _),
            ..
        },
        Stmt::Let {
            expr: Expr::Call(_, _, b, _, _),
            ..
        },
        Stmt::Let {
            expr: Expr::Call(_, _, store, _, _),
            ..
        },
        Stmt::Expr {
            expr: Expr::Call(_, _, finish, _, _),
            ..
        },
    ] = ir.stmts.as_slice()
    else {
        panic!("expected two allocation lets, a typed store, and terminal observer");
    };
    assert!(matches!(a.as_slice(), [Expr::Float(1.0)]));
    assert!(matches!(b.as_slice(), [Expr::Float(2.0)]));
    assert!(
        matches!(store.as_slice(), [Expr::Var(slot), Expr::Float(1.0), Expr::Float(1.0)] if slot == table)
    );
    assert!(matches!(finish.as_slice(), [Expr::Call(_, _, args, _, _)]
        if matches!(args.as_slice(), [Expr::Var(slot), Expr::Float(1.0), Expr::Float(2.0)] if slot == table)));

    let strong = super::planned(include_str!(
        "../fixtures/luajit/strict-userdata/collect-strong.lua"
    ));
    let collect = strong
        .sites()
        .iter()
        .find(|site| site.decision.op() == BuiltinOp::CollectGarbageCollect)
        .unwrap();
    assert_eq!(collect.roots, [0, 1, 2]);
    assert_eq!(strong.bindings()[3].kind, BindingKindPlan::UserdataLocal);
}

#[test]
fn strict_weak_object_key_presence_plan_and_halt() {
    use super::{BuiltinOp, PlanErrorKind, plan};

    let source = include_str!("../fixtures/luajit/strict-weak-object-key/backref-kv-collect.lua");
    let planned = super::planned(source);
    let collect = planned
        .sites()
        .iter()
        .find(|site| site.decision.op() == BuiltinOp::CollectGarbageCollect)
        .unwrap();
    assert_eq!(collect.roots, [0, 1]); // owner and mode; key and value expired

    let plain = include_str!("../fixtures/luajit/strict-weak-object-key/plain-k-collect.lua");
    assert!(matches!(
        super::corruption_error(plain, plan::DraftCorruption::ExpiredRoot).kind,
        PlanErrorKind::RootNotLive { binding: 2, .. }
    ));

    for (file, expected) in [
        ("backref-k-collect.lua", false),
        ("backref-kv-collect.lua", true),
    ] {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/luajit/strict-weak-object-key")
            .join(file);
        let program =
            vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
                .unwrap()
                .program;
        let mut vm = super::bind_program(program, LuaCollection::Enabled);
        assert_eq!(vm.run().unwrap(), VmStatus::Halted, "{file}");
        assert_eq!(vm.stack(), &[vm::Value::Bool(expected)], "{file}");
    }

    let shadowed =
        super::plan_error("local owner = {}\nlocal next = {}\nreturn next(owner) == nil");
    assert!(
        matches!(shadowed.kind, PlanErrorKind::ShadowedBuiltin { spelling, .. } if spelling == "next")
    );
    let prefix = "local owner = {}\nlocal key = {}\n";
    for (tail, expected) in [
        ("return next() == nil", 0),
        ("return next(owner, nil) == nil", 2),
    ] {
        let error = super::plan_error(&format!("{prefix}{tail}"));
        assert!(
            matches!(error.kind, PlanErrorKind::WrongArity { expected: 1, actual } if actual == expected)
        );
    }
    for tail in [
        "return next(global) == nil",
        "return next({}) == nil",
        "return next(owner.key) == nil",
        "return next(owner)",
        "next(owner)",
        "return nil == next(owner)",
        "return next(owner) ~= nil",
        "return next(owner) == false",
        "return (next(owner) == nil)",
        "return rawlen(owner) == nil",
        "return next(owner) == nil, nil",
        "do return next(owner) == nil end",
        "return lua_internal.next_is_empty(owner)",
        "return next_is_empty(owner)",
        "owner[key] = {}",
        "owner[key] = global",
        "owner[key] = owner.value",
        "owner[key] = (owner)",
        "owner[key] = rawlen(owner)",
        "owner[key] = true",
        "local alias = owner\nowner[key] = alias",
    ] {
        assert!(
            STRICT_LUA_PLUGIN
                .parse_source(&format!("{prefix}{tail}"))
                .is_err(),
            "{tail}"
        );
    }
}

#[test]
fn strict_heap_count_returns_logical_kib() {
    use vm::{OpCode, Value, ValueType};

    let sample = |payload: &str| {
        format!("local holder = {{}}\nholder.payload = '{payload}'\nreturn collectgarbage('count')")
    };
    let short = sample("x");
    let plan = super::planned(&short);
    let [site] = plan.sites() else {
        panic!("expected exactly one source call site");
    };
    assert_eq!(site.origin, super::plan::SiteOrigin::ReturnValue);
    assert_eq!(site.decision.op(), super::BuiltinOp::CollectGarbageCount);
    assert!(site.roots.is_empty());
    assert_eq!((plan.budget().instructions, plan.budget().locals), (4, 3));
    assert_eq!(
        plan.calls()[site.call as usize].target.schema.params.len(),
        0
    );

    let read = |source: &str| {
        let program = super::compile_source(source);
        let index = super::import_index(&program, "lua_internal::count");
        assert_eq!(program.imports[index].arity, 0);
        assert_eq!(program.imports[index].return_type, ValueType::Float);
        let code = super::decode_vmbc(&program.code);
        let finish = super::import_index(&program, "lua_internal::return_scalar");
        let mut calls = code
            .windows(4)
            .filter(|pair| pair[0].1 == OpCode::Call && super::call_import(&pair[0].2) == index);
        let [call, store, load, observe] = calls.next().expect("count result flow") else {
            unreachable!("four-instruction window");
        };
        assert_eq!(call.2[2], 0);
        assert_eq!(store.1, OpCode::Stloc);
        assert_eq!(load.1, OpCode::Ldloc);
        assert_eq!(store.2, load.2);
        assert_eq!(observe.1, OpCode::Call);
        assert_eq!(super::call_import(&observe.2), finish);
        assert_eq!(observe.2[2], 1);
        assert!(calls.next().is_none());

        let mut vm = super::bind_program(program, LuaCollection::Enabled);
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        let [Value::Float(kib)] = vm.stack() else {
            panic!("expected one Float, got {:?}", vm.stack());
        };
        assert!(kib.is_finite() && *kib > 0.0);
        *kib
    };
    let short = read(&short);
    let long = read(&sample(&"x".repeat(256)));
    assert_eq!((long - short) * 1024.0, 255.0);
}

#[test]
fn strict_heap_count_local_samples_live_logical_kib() {
    use vm::{OpCode, Value, ValueType};

    // Same-VM samples from the locked LuaJIT baseline. Compare the trend,
    // not LuaJIT's absolute KiB, which includes runtime overhead. Compute the
    // delta in a local to keep the existing terminal return grammar.
    let idle = "collectgarbage('stop')\nlocal before = collectgarbage('count')\nlocal after = collectgarbage('count')\nlocal delta = after - before\nreturn delta\n";
    let allocated = "collectgarbage('stop')\nlocal before = collectgarbage('count')\nlocal holder = {}\nholder.payload = 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx'\nlocal after = collectgarbage('count')\nlocal delta = after - before\nreturn delta\n";
    for (source, grows, slots) in [(idle, false, 4), (allocated, true, 5)] {
        let program = super::compile_source(source);
        let [(index, import)] = program
            .imports
            .iter()
            .enumerate()
            .filter(|(_, import)| import.name == "lua_internal::count")
            .collect::<Vec<_>>()[..]
        else {
            panic!("expected one canonical count import");
        };
        assert_eq!((import.arity, &import.return_type), (0, &ValueType::Float));
        assert_eq!(program.local_count, slots);
        let code = super::decode_vmbc(&program.code);
        let count_stores: Vec<_> = code
            .windows(2)
            .filter(|pair| pair[0].1 == OpCode::Call && super::call_import(&pair[0].2) == index)
            .map(|pair| {
                assert_eq!(pair[0].2[2], 0);
                assert_eq!(pair[1].1, OpCode::Stloc);
                (pair[0].0, &pair[1].2)
            })
            .collect();
        let [(before, before_slot), (after, after_slot)] = count_stores[..] else {
            panic!("expected two count instructions");
        };
        assert!(before < after);
        assert_ne!(before_slot, after_slot);
        if grows {
            for name in ["lua_internal::new_table", "lua_internal::set_edge"] {
                let allocation = super::import_index(&program, name);
                assert!(
                    code.iter().any(|(ip, op, args)| {
                        before < *ip
                            && *ip < after
                            && *op == OpCode::Call
                            && super::call_import(args) == allocation
                    }),
                    "{name} must execute between the samples"
                );
            }
        }

        let mut vm = super::bind_program(program, LuaCollection::Enabled);
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        if grows {
            assert!(matches!(vm.stack(), [Value::Float(n)] if n.is_finite() && *n > 0.0));
        } else {
            assert_eq!(vm.stack(), &[Value::Float(0.0)]);
        }
    }

    let reassigned = "collectgarbage('stop')\nlocal n = collectgarbage('count')\nn = n + 2\nlocal after = collectgarbage('count')\nlocal delta = n - after\nreturn delta\n";
    // A scoped declaration can shadow the spelling after its initializer.
    let nested = "local n = 0\ndo\n  local collectgarbage = collectgarbage('count')\n  n = collectgarbage + 1\nend\nreturn n\n";
    for (source, expected) in [(reassigned, 2.0), (nested, 1.0)] {
        let mut vm = super::bind_program(super::compile_source(source), LuaCollection::Enabled);
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        assert_eq!(vm.stack(), &[Value::Float(expected)]);
    }

    let weak_prefix = "collectgarbage('stop')\nlocal weak = {}\nlocal mode = {}\nmode.__mode = 'v'\nsetmetatable(weak, mode)\ndo\n  local item = {}\n  weak[1] = item\nend\n";
    for (sample, length, collections) in [
        ("local n = collectgarbage('count')\n", 1.0, 0),
        ("", 1.0, 0),
        ("collectgarbage('collect')\n", 0.0, 1),
    ] {
        let source = format!("{weak_prefix}{sample}return rawlen(weak)\n");
        let mut vm = vm::Vm::new(super::compile_source(&source));
        // Use the included production owner for observations of its heap type.
        let mut registry = vm::HostFunctionRegistry::empty();
        crate::host_owner::register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut vm).unwrap();
        crate::host_owner::install(&mut vm, crate::host_owner::Collection::Enabled).unwrap();
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        assert_eq!(vm.stack(), &[Value::Float(length)]);
        let stats = crate::heap::stats(&mut vm.host_context()).unwrap();
        assert_eq!(stats.collections, collections);
        if collections == 0 {
            assert_eq!(stats.last_marked, 0);
            assert!(crate::heap::saved_mark_query(&vm.host_context()).is_none());
        }
        assert!(!crate::heap::saved_sweep_tail(&mut vm.host_context()).unwrap());
    }
}

#[test]
fn strict_heap_count_initializer_preserves_the_seal() {
    use super::plan::{self, BindingKindPlan, ExprPlan, PlanStmt, ScalarClass, SiteOrigin};

    let source = "local n = collectgarbage('count')\nreturn n\n";
    let sealed = plan::seal_source(source, &super::catalog()).unwrap();
    let [site] = sealed.sites() else {
        panic!("expected one count site");
    };
    assert_eq!(site.origin, SiteOrigin::LocalInitializer);
    assert_eq!(site.decision.op(), super::BuiltinOp::CollectGarbageCount);
    assert!(site.roots.is_empty());
    let [binding] = sealed.bindings() else {
        panic!("expected one declared local");
    };
    assert_eq!(
        binding.kind,
        BindingKindPlan::ScalarLocal(ScalarClass::Number)
    );
    assert_eq!(sealed.budget().locals, 1);
    assert!(matches!(
        &sealed.chunk().stmts[0],
        PlanStmt::Local { binding: id, value: ExprPlan::Call { site: init, .. }, .. }
            if *id == binding.id && *init == site.id
    ));

    let original = super::analyzed(source);
    let changed_source = source.replace("'count'", "'other'");
    let changed = super::analyzed(&changed_source);
    let catalog = super::catalog();
    let profile = super::profile();
    let draft = plan::plan(&original, &catalog, profile).expect("valid initializer draft");
    let forged = plan::retarget_count_initializer_draft(draft, &changed);
    let error = plan::validate_plan(&changed, &catalog, profile, forged)
        .expect_err("a count decision must match the source mode");
    assert_eq!(error.phase, super::Phase::Validate);
    assert!(
        matches!(error.kind, PlanErrorKind::ShapeMismatch { .. }),
        "{error}"
    );
    let mode = super::span_of(&changed_source, "'other'");
    assert_eq!((error.span.start, error.span.end), (mode, mode + 7));

    let shadowed = "local collectgarbage = {}; local n = collectgarbage('count')";
    let error = plan::seal_source(shadowed, &catalog).unwrap_err();
    assert_eq!(error.phase, super::Phase::Plan);
    assert_eq!(
        error.kind,
        PlanErrorKind::ShadowedBuiltin {
            spelling: "collectgarbage".into(),
            binding: 0,
        }
    );
    let callee = super::span_of(shadowed, "collectgarbage('count')");
    assert_eq!((error.span.start, error.span.end), (callee, callee + 14));

    for (source, call) in [
        (
            "local n = collectgarbage('count', 0)",
            "collectgarbage('count', 0)",
        ),
        (
            "local mode = 'count'; local n = collectgarbage(mode)",
            "collectgarbage(mode)",
        ),
    ] {
        assert_planner_refusal(
            source,
            call,
            PlanErrorKind::UnsupportedExpression {
                shape: "non-table local initializer",
            },
        );
    }
    assert_planner_refusal(
        "collectgarbage('count')",
        "collectgarbage('count')",
        PlanErrorKind::UnsupportedCall {
            shape: "collectgarbage('count') requires a terminal return or a local initializer",
        },
    );
    assert_planner_refusal(
        "local n = 0; n = 1 + collectgarbage('count')",
        "collectgarbage('count')",
        PlanErrorKind::UnsupportedExpression {
            shape: "number operand is a call",
        },
    );
    assert_planner_refusal(
        "local t = {}\nlocal function produce(state, phase)\n  return state - phase, 99\nend\nlocal observed = produce(collectgarbage('count'), 2)\nreturn 'producer'\n",
        "collectgarbage('count')",
        PlanErrorKind::UnsupportedCall {
            shape: "producer Float expressions do not admit collectgarbage('count')",
        },
    );
}

#[test]
fn terminal_only_calls_name_their_rule_in_local_initializers() {
    use super::{Phase, PlanErrorKind, catalog, plan};

    let call = "rawequal(t[1], u)";
    let shape = "rawequal requires a terminal return";
    let source = format!("local t = {{}}; local u = newproxy(false); local x = {call}");
    let error = plan::seal_source(&source, &catalog()).unwrap_err();
    assert_eq!(error.phase, Phase::Plan);
    assert_eq!(error.kind, PlanErrorKind::UnsupportedCall { shape });
    let start = super::span_of(&source, call);
    assert_eq!(
        (error.span.start, error.span.end),
        (start, start + call.len() as u32)
    );
}

#[test]
fn rawget_initializer_reports_the_unsupported_key() {
    use super::{Phase, PlanErrorKind, catalog, plan};

    let source = "local t = {}; local k = 1; local x = rawget(t, k)";
    let error = plan::seal_source(source, &catalog()).unwrap_err();
    let key = super::span_of(source, "k)");
    assert_eq!(error.phase, Phase::Plan);
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedCall {
            shape: "a rawget string initializer requires a finite decimal literal key or a table local",
        },
    );
    assert_eq!((error.span.start, error.span.end), (key, key + 1));
}

#[test]
fn other_local_initializers_keep_their_generic_refusal() {
    use super::PlanErrorKind;

    for initializer in [
        "collectgarbage('collect')",
        "collectgarbage('restart')",
        "rawlen(t)",
        "unknown(t)",
        "global",
        "(t)",
        "rawget(t)",
    ] {
        let source = format!("local t = {{}}; local x = {initializer}");
        let error = super::plan_error(&source);
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "non-table local initializer"
            },
            "{source}"
        );
        let start = super::span_of(&source, initializer);
        assert_eq!(
            (error.span.start, error.span.end),
            (start, start + initializer.len() as u32),
            "{source}"
        );
    }
}

#[test]
fn strict_source_step_bootstraps_a_cold_runtime() {
    // Core's file runner installs no runtime before the first host call, so a
    // file whose first statement is a step must bootstrap one itself.
    for source in [
        "collectgarbage('step')\nreturn 9.0\n",
        "collectgarbage('step', nil)\nreturn 9.0\n",
        "collectgarbage('step', 400)\nreturn 9.0\n",
    ] {
        let program = super::compile_source(source);
        let mut vm = super::bind_cold_program(program);
        assert_eq!(
            vm.run()
                .unwrap_or_else(|error| panic!("cold run failed for {source:?}: {error}")),
            VmStatus::Halted,
            "{source:?}"
        );
        assert_eq!(vm.stack(), &[vm::Value::Float(9.0)], "{source:?}");
    }
}

#[test]
fn strict_default_collect_completes_with_the_live_root_packet() {
    let prefix = "collectgarbage('stop')\nlocal weak = {}\nlocal mode = {}\nlocal held = {}\nmode.__mode = 'v'\nsetmetatable(weak, mode)\nheld.self = held\nweak[1] = held\ndo\n  local orphan = {}\n  orphan.self = orphan\n  weak[2] = orphan\nend\n";
    for (call, length, collections) in [
        ("collectgarbage()", 1.0, 1),
        ("collectgarbage(nil)", 1.0, 1),
        ("collectgarbage('collect')", 1.0, 1),
        ("", 2.0, 0),
    ] {
        let source = format!("{prefix}{call}\nheld.self = held\nreturn rawlen(weak)\n");
        let program = super::compile_source(&source);
        if collections != 0 {
            let collect = super::import_index(&program, "lua_internal::collect");
            let code = super::decode_vmbc(&program.code);
            let calls: Vec<_> = code
                .iter()
                .filter(|(_, op, args)| {
                    *op == vm::OpCode::Call && super::call_import(args) == collect
                })
                .collect();
            assert_eq!(calls.len(), 1, "{call}");
            assert_eq!(
                calls[0].2[2], 1,
                "only the root packet crosses the host boundary"
            );
        }
        let mut vm = vm::Vm::new(program);
        let mut registry = vm::HostFunctionRegistry::empty();
        crate::host_owner::register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut vm).unwrap();
        crate::host_owner::install(&mut vm, crate::host_owner::Collection::Enabled).unwrap();
        assert_eq!(vm.run().unwrap(), VmStatus::Halted, "{call}");
        assert_eq!(vm.stack(), &[vm::Value::Float(length)], "{call}");
        assert_eq!(
            crate::heap::stats(&mut vm.host_context())
                .unwrap()
                .collections,
            collections,
            "{call}"
        );
        assert!(
            !crate::heap::saved_sweep_tail(&mut vm.host_context()).unwrap(),
            "{call}"
        );
    }
}

#[test]
fn strict_weak_next_snapshot_survives_default_collect() {
    use crate::heap::{GuestClass, LuaHeap};
    use vm::{OpCode, Value, VmYieldReason};

    for file in [
        "local-before-default-collect.lua",
        "local-before-nil-collect.lua",
    ] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/luajit/strict-weak-next-local")
            .join(file);
        let program =
            vm::compile_source_file_with_options(path, strict_lua_compile_options().unwrap())
                .unwrap_or_else(|error| panic!("{file}: {error}"))
                .program;
        let code = super::decode_vmbc(&program.code);
        let call = |name| {
            let import = super::import_index(&program, name);
            let calls: Vec<_> = code
                .iter()
                .filter(|(_, op, args)| *op == OpCode::Call && super::call_import(args) == import)
                .collect();
            let [(ip, _, args)] = calls.as_slice() else {
                panic!("{file}: expected exactly one {name} call");
            };
            assert_eq!(args[2], 1, "{file}: {name}");
            *ip
        };
        let read = call("lua_internal::next_is_empty");
        let collect = call("lua_internal::collect");
        let ret = call("lua_internal::return_scalar");
        assert!(read < collect && collect < ret);

        let mut vm = vm::Vm::new(program);
        let mut registry = vm::HostFunctionRegistry::empty();
        crate::host_owner::register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut vm).unwrap();
        crate::host_owner::install(&mut vm, crate::host_owner::Collection::Enabled).unwrap();
        vm.set_fuel_check_interval(1).unwrap();
        let to = |vm: &mut vm::Vm, target| {
            for _ in 0..256 {
                vm.set_fuel(1);
                assert_eq!(vm.run().unwrap(), VmStatus::Yielded, "{file}");
                assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel), "{file}");
                if vm.ip() == target {
                    return;
                }
            }
            panic!("{file}: missing call boundary {target}");
        };
        to(&mut vm, read);
        let owner = vm.stack().last().unwrap().clone();
        let table = {
            let host = vm.host_context();
            let heap = host.scope_state::<LuaHeap>().unwrap();
            let GuestClass::Table(table) = heap.guest_class(&owner) else {
                panic!("{file}: next must receive a live table");
            };
            assert!(!heap.next_guest_empty(table).unwrap(), "{file}");
            assert_eq!(heap.stats().collections, 0, "{file}");
            assert_eq!(heap.scan_meter().weak_values_cleared, 0, "{file}");
            table
        };
        drop(owner);

        to(&mut vm, ret);
        assert_eq!(vm.stack(), &[Value::Bool(false)], "{file}");
        assert!(!crate::heap::saved_sweep_tail(&mut vm.host_context()).unwrap());
        {
            let host = vm.host_context();
            let heap = host.scope_state::<LuaHeap>().unwrap();
            assert!(heap.next_guest_empty(table).unwrap(), "{file}");
            assert_eq!(heap.stats().collections, 1, "{file}");
            assert_eq!(heap.scan_meter().weak_values_cleared, 1, "{file}");
        }
        vm.set_fuel(64);
        assert_eq!(vm.run().unwrap(), VmStatus::Halted, "{file}");
        assert_eq!(vm.stack(), &[Value::Bool(false)], "{file}");
    }
}

#[test]
fn strict_default_collect_preserves_the_weak_entry_witness_boundary() {
    let witness = include_str!("../fixtures/luajit/strict-weak-value-entry/collect.lua");
    let (prefix, suffix) = witness.split_once("collectgarbage(\"collect\")").unwrap();
    for (call, expected) in [
        (
            "collectgarbage()",
            PlanErrorKind::WrongArity {
                expected: 1,
                actual: 0,
            },
        ),
        (
            "collectgarbage(nil)",
            PlanErrorKind::UnsupportedCall {
                shape: "non-literal collectgarbage mode",
            },
        ),
    ] {
        let source = format!("{prefix}{call}{suffix}");
        let error = super::plan_error(&source);
        assert_eq!(error.phase, super::plan::Phase::Plan, "{call}");
        assert_eq!(error.kind, expected, "{call}");
        assert_eq!(error.span.start as usize, prefix.len(), "{call}");
        assert_eq!(error.span.end as usize, prefix.len() + call.len(), "{call}");
    }
}

#[test]
fn strict_heap_count_preserves_mode_and_context_refusals() {
    use super::PlanErrorKind;

    assert!(matches!(
        super::plan_error("do collectgarbage() end").kind,
        PlanErrorKind::WrongArity {
            expected: 1,
            actual: 0
        },
    ));
    for (source, expected) in [
        (
            "collectgarbage(1)",
            PlanErrorKind::UnsupportedCall {
                shape: "non-literal collectgarbage mode",
            },
        ),
        (
            // `step` is admitted at a proven site, but a negative literal is
            // still refused at the argument.
            "collectgarbage('step', -1)",
            PlanErrorKind::UnsupportedCall {
                shape: "negative collectgarbage argument",
            },
        ),
        (
            // `restart` plans as a scheduler option statement; its result is
            // never a value, so a terminal return cannot carry it.
            "return collectgarbage('restart')",
            PlanErrorKind::UnsupportedExpression {
                shape: "call not admitted as a return value",
            },
        ),
    ] {
        assert_eq!(super::plan_error(source).kind, expected, "{source}");
    }
    for mode in ["'count'", "'restart'", "1", ""] {
        let source = format!("local collectgarbage = {{}}\nreturn collectgarbage({mode})");
        assert!(matches!(
            super::plan_error(&source).kind,
            PlanErrorKind::ShadowedBuiltin { spelling, binding: 0 } if spelling == "collectgarbage"
        ));
    }
    for (source, expected) in [
        (
            "local t = {}\nt[collectgarbage('count')] = 1",
            PlanErrorKind::UnsupportedTarget {
                shape: "non-literal index key",
            },
        ),
        (
            "local t = {}\nt.n = collectgarbage('count')",
            PlanErrorKind::UnsupportedExpression {
                shape: "value expression",
            },
        ),
        (
            "if collectgarbage('count') == nil then end",
            PlanErrorKind::UnsupportedCall {
                shape: "requires an if condition of the form next(owner) == nil",
            },
        ),
        (
            "do return collectgarbage('count') end",
            PlanErrorKind::UnsupportedStatement {
                shape: "return inside do",
            },
        ),
        (
            "return collectgarbage('count', 1)",
            PlanErrorKind::WrongArity {
                expected: 1,
                actual: 2,
            },
        ),
        (
            "return collectgarbage('count'), nil",
            PlanErrorKind::UnsupportedStatement {
                shape: "return width",
            },
        ),
    ] {
        let error = super::plan_error(source);
        assert_eq!(error.phase, super::Phase::Plan, "{source}: {error}");
        assert_eq!(error.kind, expected, "{source}");
    }
}

#[test]
fn strict_isrunning_terminal_return_runs_and_returns_bool() {
    use super::PlanErrorKind;

    const OPTION_ABSENT: &str = crate::host_owner::GC_OPTION_ABSENT;
    const DIRECT: &str = "return collectgarbage('isrunning')\n";
    let planned = super::planned(DIRECT);
    let [site] = planned.sites() else {
        panic!("one terminal builtin site");
    };
    assert_eq!(site.origin, super::plan::SiteOrigin::ReturnValue);
    assert_eq!(
        site.decision,
        super::plan::SiteDecision::Admit(super::plan::BuiltinOp::CollectGarbageIsRunning)
    );
    assert!(matches!(
        site.args.as_slice(),
        [super::plan::ExprPlan::String { value, .. }] if value == "isrunning"
    ));
    assert_eq!(
        planned.call(site.call).unwrap().target.name,
        OPTION_ABSENT,
        "the validated call uses the existing one-argument scheduler import"
    );
    let direct_program = super::compile_source(DIRECT);
    let option_index = direct_program
        .imports
        .iter()
        .position(|import| import.name == OPTION_ABSENT)
        .expect("existing option import");
    let option_schema = direct_program.host_import_schemas()[option_index]
        .as_ref()
        .expect("private option schema");
    let option_catalog = crate::host_owner::scheduler_option_catalog().unwrap();
    assert_eq!(direct_program.imports[option_index].arity, 1);
    assert_eq!(option_schema.name, OPTION_ABSENT);
    assert_eq!(option_schema.params[0].name, "option");
    assert_eq!(option_schema.return_type, vm::HostTypeSchema::Unknown);
    assert_eq!(option_schema.fingerprint, option_catalog.fingerprint());

    for (source, expected) in [
        ("return collectgarbage('isrunning')\n", true),
        (
            "collectgarbage('stop')\nreturn collectgarbage('isrunning')\n",
            false,
        ),
        (
            "collectgarbage('stop')\ncollectgarbage('restart')\nreturn collectgarbage('isrunning')\n",
            true,
        ),
        (
            "collectgarbage('restart')\ncollectgarbage('stop')\ncollectgarbage('restart')\nreturn collectgarbage('isrunning')\n",
            true,
        ),
    ] {
        let mut vm = super::bind_program(
            super::compile_source(source),
            pd_vm_compat_frontends::LuaCollection::Enabled,
        );
        assert_eq!(
            vm.run()
                .unwrap_or_else(|error| panic!("{source:?}: {error}")),
            vm::VmStatus::Halted,
            "{source:?}"
        );
        assert_eq!(vm.stack(), &[vm::Value::Bool(expected)], "{source:?}");
    }

    for option in ["stop", "restart", "step"] {
        let source = format!("return collectgarbage('{option}')\n");
        assert_eq!(
            super::plan_error(&source).kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "call not admitted as a return value",
            },
            "{source}"
        );
    }
    let extra_argument = "return collectgarbage('isrunning', 1)\n";
    assert_eq!(
        super::plan_error(extra_argument).kind,
        PlanErrorKind::UnsupportedExpression {
            shape: "call not admitted as a return value",
        },
        "extra data argument remains outside the returned form"
    );
    let combined = "return collectgarbage('isrunning') or true\n";
    assert_eq!(
        super::plan_error(combined).kind,
        PlanErrorKind::UnsupportedExpression {
            shape: "non-call return value",
        },
        "general return expressions remain outside the admitted form"
    );
    let shadowed =
        super::plan_error("local collectgarbage = {}\nreturn collectgarbage('isrunning')\n");
    assert!(matches!(
        shadowed.kind,
        PlanErrorKind::ShadowedBuiltin { spelling, binding: 0 } if spelling == "collectgarbage"
    ));
}

#[test]
fn strict_isrunning_refuses_other_value_positions_and_call_shapes() {
    use PlanErrorKind::{UnsupportedCall, UnsupportedExpression, UnsupportedStatement};

    const QUERY: &str = "collectgarbage('isrunning')";
    for (source, at, kind) in [
        (
            "local running = collectgarbage('isrunning')\nreturn 9\n",
            QUERY,
            UnsupportedExpression {
                shape: "non-table local initializer",
            },
        ),
        (
            "local t = {}\nsetmetatable(t, collectgarbage('isrunning'))\nreturn 9\n",
            QUERY,
            UnsupportedExpression {
                shape: "value expression",
            },
        ),
        (
            "if collectgarbage('isrunning') == nil then end\nreturn 9\n",
            QUERY,
            UnsupportedCall {
                shape: "requires an if condition of the form next(owner) == nil",
            },
        ),
        (
            "return (collectgarbage('isrunning'))\n",
            "(collectgarbage('isrunning'))",
            UnsupportedCall {
                shape: "non-chain call expression",
            },
        ),
        (
            "return (collectgarbage)('isrunning')\n",
            "(collectgarbage)('isrunning')",
            UnsupportedCall {
                shape: "non-name callee",
            },
        ),
        (
            "return collectgarbage(('isrunning'))\n",
            "('isrunning')",
            UnsupportedExpression {
                shape: "value expression",
            },
        ),
        (
            "return collectgarbage('isrunning'), 9\n",
            "return collectgarbage('isrunning'), 9",
            UnsupportedStatement {
                shape: "return width",
            },
        ),
    ] {
        assert_planner_refusal(source, at, kind);
    }
}

#[test]
fn strict_isrunning_resolves_parameter_and_upvalue_before_builtin_admission() {
    for (source, binding) in [
        (
            "local function probe(collectgarbage)\n  return collectgarbage('isrunning')\nend\nreturn 9\n",
            1,
        ),
        (
            "local collectgarbage = {}\nlocal function probe()\n  return collectgarbage('isrunning')\nend\nreturn 9\n",
            0,
        ),
    ] {
        let error = super::plan::seal_source(source, &super::catalog()).unwrap_err();
        let start = source.rfind("collectgarbage").unwrap() as u32;
        assert_eq!(error.phase, super::Phase::Plan, "{source}: {error}");
        assert_eq!(
            (error.span.start, error.span.end),
            (start, start + "collectgarbage".len() as u32),
            "{source}: {error}"
        );
        assert_eq!(
            error.kind,
            PlanErrorKind::ShadowedBuiltin {
                spelling: "collectgarbage".into(),
                binding,
            },
            "{source}"
        );
    }
}

#[test]
fn strict_isrunning_two_argument_statements_keep_the_legacy_option_import() {
    use vm::{OpCode, Value};

    for source in [
        "collectgarbage('isrunning', 0)\nreturn 9\n",
        "collectgarbage('isrunning', nil)\nreturn 9\n",
        "collectgarbage('isrunning', '7')\nreturn 9\n",
    ] {
        let program = super::compile_source(source);
        let imports: Vec<_> = program
            .imports
            .iter()
            .map(|import| (import.name.as_str(), import.arity))
            .collect();
        assert!(
            !imports.contains(&(crate::host_owner::GC_OPTION_ABSENT, 1)),
            "{source}"
        );
        let option = imports
            .iter()
            .position(|import| *import == (crate::host_owner::GC_OPTION, 2))
            .unwrap_or_else(|| panic!("missing the two-argument import for {source}: {imports:?}"));
        let [lo, hi] = u16::try_from(option).unwrap().to_le_bytes();
        let calls = super::decode_vmbc(&program.code)
            .into_iter()
            .filter(|(_, op, operands)| *op == OpCode::Call && operands.starts_with(&[lo, hi]))
            .map(|(_, _, operands)| operands)
            .collect::<Vec<_>>();
        assert_eq!(calls, [vec![lo, hi, 2]], "{source}");

        let mut vm = super::bind_program(program, LuaCollection::Enabled);
        assert_eq!(vm.run().unwrap(), VmStatus::Halted, "{source}");
        assert_eq!(vm.stack(), &[Value::Float(9.0)], "{source}");
    }
}

#[test]
fn strict_heap_count_statement_requires_terminal_return() {
    let error = super::plan_error("collectgarbage('count')");
    assert_eq!(error.phase, super::Phase::Plan);
    assert_eq!(
        error.kind,
        super::PlanErrorKind::UnsupportedCall {
            shape: "collectgarbage('count') requires a terminal return or a local initializer",
        },
    );
}

#[test]
fn strict_heap_count_is_not_admitted_in_producer_float_expressions() {
    // Enter the producer path with its required prefix; a bare function at
    // chunk start is refused before it can reach the Float expression check.
    let source = "local t = {}\nlocal function produce(state, phase)\n  return state - phase, 99\nend\nlocal observed = produce(collectgarbage('count'), 2)\nreturn 'producer'\n";
    let error = super::plan::seal_source(source, &super::catalog())
        .expect_err("count must be refused in a producer Float expression");
    assert_eq!(error.phase, super::Phase::Plan);
    assert_eq!(
        error.kind,
        super::PlanErrorKind::UnsupportedCall {
            shape: "producer Float expressions do not admit collectgarbage('count')",
        },
    );
}

#[test]
fn strict_heap_count_reports_deletion_and_explicit_collection() {
    use vm::Value;

    let prefix = "local holder = {}\nholder.payload = 'live'\ndo\n  local orphan = {}\n  orphan.payload = 'dead'\nend\n";
    let read = |before_return: &str| {
        let source = format!("{prefix}{before_return}return collectgarbage('count')");
        let mut vm = super::bind_program(super::compile_source(&source), LuaCollection::Enabled);
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        let [Value::Float(kib)] = vm.stack() else {
            panic!("expected one Float, got {:?}", vm.stack());
        };
        *kib
    };
    let full = read("");
    // Table locals cannot be rebound to nil in this subset; delete the edge.
    let deleted = read("holder.payload = nil\n");
    let collected = read("holder.payload = nil\ncollectgarbage('collect')\n");
    assert!(
        full > deleted && deleted > collected,
        "{full}, {deleted}, {collected}"
    );
}

#[test]
fn strict_heap_count_does_not_collect_or_scan_a_weak_cycle() {
    use vm::{HostFunctionRegistry, Value, Vm};

    let prefix = "local weak = {}\nlocal mode = {}\nmode.__mode = 'v'\nsetmetatable(weak, mode)\ndo\n  local cycle = {}\n  cycle.self = cycle\n  weak[1] = cycle\nend\n";
    let run = |tail: &str| {
        let mut vm = Vm::new(super::compile_source(&format!("{prefix}{tail}")));
        // Bind the production owner through the test crate's copy so we can
        // inspect its private state; the source plugin is the public one.
        let mut registry = HostFunctionRegistry::empty();
        crate::host_owner::register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut vm).unwrap();
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        vm
    };
    let mut count = run("return collectgarbage('count')");
    let mut control = run("return rawlen(weak)");
    let mut collected = run("collectgarbage('collect')\nreturn rawlen(weak)");
    assert!(matches!(count.stack(), [Value::Float(kib)] if *kib > 0.0));
    super::assert_exact_int(&control.stack()[0], 1);
    super::assert_exact_int(&collected.stack()[0], 0);

    let observed = crate::host_owner::snapshot(&mut count);
    assert_eq!(observed.0.collections, 0);
    assert_eq!(observed, crate::host_owner::snapshot(&mut control));
    assert_eq!(observed.0.live_nodes, 3);
    assert_eq!(observed.0.live_edges, 3);
    let after_collection = crate::host_owner::snapshot(&mut collected).0;
    assert_eq!(after_collection.collections, 1);
    assert_eq!(after_collection.live_nodes, 2);
    assert_eq!(after_collection.live_edges, 1);
}

#[test]
fn strict_file_executes_exact_weak_table_one_or_two() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/file-entry-weak-self-cycle.lua");
    let program =
        vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
            .expect("strict weak-table file must compile")
            .program;
    for (mode, expected) in [(LuaCollection::Enabled, 1), (LuaCollection::Disabled, 2)] {
        let mut vm = super::bind_program(program.clone(), mode);
        for second_mode in [LuaCollection::Enabled, LuaCollection::Disabled] {
            assert!(matches!(
                install_lua_runtime(&mut vm, second_mode),
                Err(VmError::HostError(message)) if message.contains("already installed")
            ));
        }
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        let [result] = vm.stack() else {
            panic!("unexpected stack: {:?}", vm.stack());
        };
        super::assert_exact_int(result, expected);
    }

    let source = std::fs::read_to_string(path).unwrap();
    assert!(
        LuaPlugin.parse_source(&source).is_err(),
        "compatibility must not route to strict planning"
    );
}

#[test]
fn strict_zero_arg_collect_value_call_keeps_caller_roots() {
    use super::{BuiltinOp, plan};
    use vm::{OpCode, Value, VmStatus};

    let source = "\
local root = {}
local weak = {}
local mode = {}
mode.__mode = 'v'
setmetatable(weak, mode)
do
  local child = {}
  root.child = child
  local orphan = {}
  weak[1] = orphan
end
local function sweep()
  collectgarbage('collect')
  return 41
end
return sweep()
";
    let sealed = plan::seal_source(source, &super::catalog()).expect("zero-arg collect seals");
    let collect_sites = sealed
        .sites()
        .iter()
        .filter(|site| site.decision.op() == BuiltinOp::CollectGarbageCollect)
        .collect::<Vec<_>>();
    let [collect] = collect_sites.as_slice() else {
        panic!("expected exactly one ordinary collection site");
    };
    let root_names = collect
        .roots
        .iter()
        .map(|binding| sealed.bindings()[*binding].name.as_str())
        .collect::<Vec<_>>();
    // The strong child lives inside the expired `do`, so it is reachable only
    // through `root.child` and is not part of the caller root packet.
    assert_eq!(root_names, ["root", "weak", "mode"]);
    assert_eq!(sealed.budget().bindings, 6);
    assert_eq!(sealed.budget().call_sites, 3);
    assert_eq!(sealed.budget().host_calls, 11);

    // The proto has exactly one real child call. The ordinary collection is
    // owned by the child region, not the caller.
    let program = super::compile_source(source);
    let regions = &program.function_regions;
    assert_eq!(regions.len(), 2, "main and one child region");
    let main = regions
        .iter()
        .find(|region| region.prototype_id.is_none())
        .expect("main region");
    let child = regions
        .iter()
        .find(|region| region.prototype_id.is_some())
        .expect("child region");
    let code = super::decode_vmbc(&program.code);
    let callvalue = code
        .iter()
        .filter(|(_, op, _)| *op == OpCode::CallValue)
        .collect::<Vec<_>>();
    assert_eq!(callvalue.len(), 1, "exactly one real child call");
    assert!(
        main.start_ip <= callvalue[0].0 as u32 && callvalue[0].0 < main.end_ip as usize,
        "the child call is a caller instruction"
    );
    let collect_index = super::import_index(&program, "lua_internal::collect");
    let collections = code
        .iter()
        .filter(|(_, op, args)| *op == OpCode::Call && super::call_import(args) == collect_index)
        .collect::<Vec<_>>();
    assert_eq!(collections.len(), 1, "exactly one ordinary collection");
    assert!(
        child.start_ip <= collections[0].0 as u32 && collections[0].0 < child.end_ip as usize,
        "ordinary collection runs inside the child proto"
    );

    // The caller's scalar return instruction is the observation boundary after
    // the real child call: caller locals and their graph are still live there.
    let finish_index = super::import_index(&program, "lua_internal::return_scalar");
    let finish_calls = code
        .iter()
        .filter(|(_, op, args)| *op == OpCode::Call && super::call_import(args) == finish_index)
        .collect::<Vec<_>>();
    assert_eq!(finish_calls.len(), 1, "exactly one caller scalar return");
    let finish_ip = finish_calls[0].0;
    assert!(
        main.start_ip <= finish_ip as u32 && finish_ip < main.end_ip as usize,
        "the scalar return is a caller instruction"
    );
    let callvalue_ip = callvalue[0].0;

    // Bind the production owner through the test crate's copy so its private
    // heap state is observable. The source plugin stays the public production
    // one, so planning and emission are the shipped path.
    let bind_owner = |program: vm::Program, collection: crate::host_owner::Collection| {
        let mut vm = vm::Vm::new(program);
        let mut registry = vm::HostFunctionRegistry::empty();
        crate::host_owner::register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut vm).unwrap();
        crate::host_owner::install(&mut vm, collection).unwrap();
        vm
    };

    // Read-only graph observation. Every step uses only already issued handles
    // and saved edge records: no root is installed and no collection is run.
    // `slot_generation` proves the handle still names the same table node.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum EdgeRecord {
        /// No record exists for the key at all.
        Missing,
        /// The record exists but its value is not a table slot.
        NonTable,
        /// The record names a slot whose generation is already gone.
        DeadTable { slot: u32 },
        /// The record names a live table slot and its exact generation.
        Table { slot: u32, generation: u32 },
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct CallerGraph {
        child: EdgeRecord,
        orphan: EdgeRecord,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct ObservedGraph {
        root_live: bool,
        weak_live: bool,
        child: EdgeRecord,
        orphan: EdgeRecord,
    }

    fn edge_record(
        heap: &crate::heap::LuaHeap,
        watch: Option<crate::heap::SavedEdgeWatch>,
    ) -> EdgeRecord {
        let Some(watch) = watch else {
            return EdgeRecord::Missing;
        };
        match watch.value_slot {
            None => EdgeRecord::NonTable,
            Some(slot) => match heap.slot_generation(slot) {
                Some(generation) => EdgeRecord::Table { slot, generation },
                None => EdgeRecord::DeadTable { slot },
            },
        }
    }

    fn discover(vm: &mut vm::Vm) -> (CallerGraph, crate::heap::TableRef, crate::heap::TableRef) {
        use crate::heap::{GuestClass, LuaHeap};

        let locals = vm.locals().to_vec();
        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        let tables = locals
            .iter()
            .filter_map(|value| match heap.guest_class(value) {
                GuestClass::Table(table) => Some(table),
                _ => None,
            })
            .collect::<Vec<_>>();
        let root = tables
            .iter()
            .copied()
            .find(|table| crate::heap::utf8_edge_watch(&host, *table, "child").is_some())
            .expect("root table with its strong child edge");
        let weak = tables
            .iter()
            .copied()
            .find(|table| crate::heap::number_edge_watch(&host, *table, 1.0).is_some())
            .expect("weak owner table with its orphan entry");
        let child = edge_record(heap, crate::heap::utf8_edge_watch(&host, root, "child"));
        let orphan = edge_record(heap, crate::heap::number_edge_watch(&host, weak, 1.0));
        (CallerGraph { child, orphan }, root, weak)
    }

    fn observe(
        vm: &mut vm::Vm,
        root: crate::heap::TableRef,
        weak: crate::heap::TableRef,
    ) -> ObservedGraph {
        use crate::heap::LuaHeap;

        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        let live = |table: crate::heap::TableRef| {
            heap.slot_generation(table.slot()) == Some(table.generation())
        };
        let child = edge_record(heap, crate::heap::utf8_edge_watch(&host, root, "child"));
        let orphan = edge_record(heap, crate::heap::number_edge_watch(&host, weak, 1.0));
        ObservedGraph {
            root_live: live(root),
            weak_live: live(weak),
            child,
            orphan,
        }
    }

    fn step_until(vm: &mut vm::Vm, done: impl Fn(&vm::Vm) -> bool, label: &str) {
        for _ in 0..100_000 {
            if done(vm) {
                return;
            }
            vm.set_fuel(1);
            match vm.run().expect("zero-arg observation step") {
                VmStatus::Yielded => {}
                other => panic!("{label}: unexpected VM status {other:?}"),
            }
        }
        panic!("{label}: pause point not reached");
    }

    // Exact numeric-key read of the weak table. It walks the owner chain the
    // same way as `number_edge_watch`, but returns the stored guest value:
    // the cleared cursor gap reads as `Ok(Value::Null)`, an untouched entry
    // reads as the issued table array or the stored scalar.
    fn weak_value(
        vm: &mut vm::Vm,
        weak: crate::heap::TableRef,
    ) -> Result<vm::Value, crate::heap::HeapError> {
        use crate::heap::LuaHeap;

        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        heap.number_value(weak, 1.0)
    }

    let mut enabled = bind_owner(program.clone(), crate::host_owner::Collection::Enabled);
    enabled.set_fuel_check_interval(1).unwrap();
    step_until(
        &mut enabled,
        |vm| vm.call_depth() == 0 && vm.ip() == callvalue_ip,
        "before the real child call",
    );
    let (enabled_before, enabled_root, enabled_weak) = discover(&mut enabled);
    let (orphan_slot, orphan_generation) = match enabled_before.orphan {
        EdgeRecord::Table { slot, generation } => (slot, generation),
        other => panic!("the weak orphan starts as a table: {other:?}"),
    };
    step_until(
        &mut enabled,
        |vm| vm.call_depth() == 0 && vm.ip() == finish_ip,
        "after the real child call",
    );
    let enabled_after = observe(&mut enabled, enabled_root, enabled_weak);
    assert!(
        matches!(enabled_before.child, EdgeRecord::Table { .. }),
        "the strong child slot/generation exists before the call: {:?}",
        enabled_before.child
    );
    assert!(
        matches!(enabled_before.orphan, EdgeRecord::Table { .. }),
        "the weak orphan slot/generation exists before the call: {:?}",
        enabled_before.orphan
    );
    assert!(
        enabled_after.root_live,
        "the caller root keeps its exact identity"
    );
    assert!(
        enabled_after.weak_live,
        "the weak owner keeps its exact identity"
    );
    assert_eq!(
        enabled_before.child, enabled_after.child,
        "the strong child keeps its exact slot and generation through the child call"
    );
    assert!(
        matches!(enabled_after.child, EdgeRecord::Table { .. }),
        "the strong child is still a live table record: {:?}",
        enabled_after.child
    );
    assert_eq!(
        enabled_after.orphan,
        EdgeRecord::NonTable,
        "weak[1] survives only as the runtime's cleared gap, never as the original table: {:?}",
        enabled_after.orphan
    );
    // The saved edge record only says "not a table slot". The exact numeric
    // read distinguishes the cleared gap from a stored scalar: the value must
    // be nil, not some other guest value left behind.
    assert_eq!(
        weak_value(&mut enabled, enabled_weak),
        Ok(Value::Null),
        "weak[1] reads nil at the child return pause point: {:?}",
        enabled_after.orphan
    );
    // The cleared weak entry keeps a cursor-gap record so `next` can continue,
    // but its original table target is gone. That is distinct from a record
    // that merely holds a non-table guest scalar: this value was a table
    // before the call, and its exact slot/generation no longer exists.
    {
        use crate::heap::LuaHeap;
        let host = enabled.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        assert_ne!(
            heap.slot_generation(orphan_slot),
            Some(orphan_generation),
            "the original orphan table slot/generation is actually gone"
        );
    }

    enabled.clear_fuel();
    assert_eq!(enabled.run().unwrap(), VmStatus::Halted);
    assert_eq!(enabled.stack(), &[Value::Float(41.0)]);
    let at_halt = observe(&mut enabled, enabled_root, enabled_weak);
    assert!(
        at_halt.root_live && at_halt.weak_live,
        "the rooted caller tables keep their identity at Halt"
    );
    assert_eq!(
        at_halt.child, enabled_before.child,
        "the strong child keeps its exact slot and generation at Halt"
    );
    assert_eq!(
        at_halt.orphan,
        EdgeRecord::NonTable,
        "the weak orphan remains gone at Halt: {:?}",
        at_halt.orphan
    );
    assert_eq!(
        weak_value(&mut enabled, enabled_weak),
        Ok(Value::Null),
        "weak[1] still reads nil at Halt: {:?}",
        at_halt.orphan
    );
    let (enabled_stats, enabled_meter, _) = crate::host_owner::snapshot(&mut enabled);
    // One collection marked exactly the four caller tables: the rooted graph
    // (root, strong child, weak owner and its mode) survived, while the
    // independently weak-only orphan disappeared. Live nodes fell by one and
    // the cleared weak entry left exactly two live edges. The packet itself
    // carried only the three visible tables, not the expired strong child.
    assert_eq!(enabled_stats.collections, 1);
    assert_eq!(enabled_stats.last_marked, 4);
    assert_eq!(enabled_stats.peak_roots, 3);
    assert_eq!(enabled_stats.live_nodes, 4);
    assert_eq!(enabled_stats.live_edges, 2);
    assert_eq!(enabled_meter.mark_passes, 1);
    assert_eq!(enabled_meter.token_closes, 1);

    let mut disabled = bind_owner(program, crate::host_owner::Collection::Disabled);
    disabled.set_fuel_check_interval(1).unwrap();
    step_until(
        &mut disabled,
        |vm| vm.call_depth() == 0 && vm.ip() == callvalue_ip,
        "before the real child call with embedding collection disabled",
    );
    let (disabled_before, disabled_root, disabled_weak) = discover(&mut disabled);
    step_until(
        &mut disabled,
        |vm| vm.call_depth() == 0 && vm.ip() == finish_ip,
        "after the real child call with embedding collection disabled",
    );
    let disabled_after = observe(&mut disabled, disabled_root, disabled_weak);
    assert!(
        disabled_after.root_live,
        "the caller root identity is unchanged"
    );
    assert!(
        disabled_after.weak_live,
        "the weak owner identity is unchanged"
    );
    assert!(
        matches!(disabled_before.child, EdgeRecord::Table { .. }),
        "the strong child slot/generation exists before the disabled call: {:?}",
        disabled_before.child
    );
    assert!(
        matches!(disabled_before.orphan, EdgeRecord::Table { .. }),
        "the weak orphan slot/generation exists before the disabled call: {:?}",
        disabled_before.orphan
    );
    assert_eq!(
        disabled_before.child, disabled_after.child,
        "the strong child keeps its exact slot and generation"
    );
    assert_eq!(
        disabled_before.orphan, disabled_after.orphan,
        "the original weak entry and its table identity are retained"
    );
    assert!(
        matches!(disabled_after.orphan, EdgeRecord::Table { .. }),
        "the original weak entry is still a live table record when embedding collection is disabled: {:?}",
        disabled_after.orphan
    );
    let (retained_slot, retained_generation) = match disabled_before.orphan {
        EdgeRecord::Table { slot, generation } => (slot, generation),
        other => panic!("the disabled weak orphan starts as a table: {other:?}"),
    };
    {
        use crate::heap::{GuestClass, LuaHeap};

        let host = disabled.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        // The exact numeric read must return the original issued table, not a
        // scalar or a lookalike. Compare the slot/generation while the value
        // is alive; the temporary guest value (its carrier clone) is released
        // when this scope ends and is never written to a root.
        let value = heap
            .number_value(disabled_weak, 1.0)
            .expect("the retained weak entry reads");
        let retained = match heap.guest_class(&value) {
            GuestClass::Table(table) => (table.slot(), table.generation()),
            other => panic!("disabled weak[1] must read as the retained table: {other:?}"),
        };
        assert_eq!(
            retained,
            (retained_slot, retained_generation),
            "disabled weak[1] reads the original orphan table identity"
        );
    }
    disabled.clear_fuel();
    assert_eq!(disabled.run().unwrap(), VmStatus::Halted);
    assert_eq!(disabled.stack(), &[Value::Float(41.0)]);
    let (disabled_stats, disabled_meter, _) = crate::host_owner::snapshot(&mut disabled);
    // With embedding collection disabled the weak marker is untouched and the
    // orphan stays live; the guest value is unchanged.
    assert_eq!(disabled_stats.collections, 0);
    assert_eq!(disabled_stats.last_marked, 0);
    assert_eq!(disabled_stats.live_nodes, 5);
    assert_eq!(disabled_stats.live_edges, 3);
    assert_eq!(disabled_meter.mark_passes, 0);
}

#[test]
fn strict_hooks_refuse_compatibility_source_at_same_span() {
    // Multiplication is accepted by the compatibility frontend and refused by
    // both strict hooks, giving the span comparison a shared rejection.
    let source = "-- first\r\nlocal result = 1 * 2\r\n";
    let strict = STRICT_LUA_PLUGIN
        .parse_source(source)
        .expect_err("strict admission");
    let discovery = STRICT_LUA_PLUGIN
        .parse_module_imports(source, Path::new("strict.lua"))
        .expect_err("strict discovery must plan the entire file");
    assert_eq!(strict.line, 2);
    assert!(
        matches!(discovery, vm::SourcePathError::Source(vm::SourceError::Parse(err)) if err.span == strict.span && err.message == strict.message)
    );
    assert!(LuaPlugin.parse_source(source).is_ok());
    let span = strict.span.unwrap();
    assert_eq!(&source[span.lo..span.hi], "1 * 2");

    for spec in ["'./missing.rss'", "'lua_internal'"] {
        let source = format!("local m = require({spec})\nlocal t = {{}}\n");
        let path = Path::new("strict.lua");
        let lower = STRICT_LUA_PLUGIN.parse_source(&source).unwrap_err();
        let Err(vm::SourcePathError::Source(vm::SourceError::Parse(scan))) =
            STRICT_LUA_PLUGIN.parse_module_imports(&source, path)
        else {
            panic!("strict discovery must refuse the complete unit before any edge");
        };
        assert_eq!(lower.message, scan.message);
        assert_eq!(lower.span, scan.span);
        let span = scan.span.unwrap();
        assert_eq!(&source[span.lo..span.hi], spec);
    }
}

#[test]
fn strict_allocation_safepoint_publishes_only_when_due() {
    use super::plan::{self, CallablePlan, CompilerOp, HostOrigin};
    use vm::{OpCode, Value, VmStatus};

    let source = "\
local root = {}
local child = {}
root.child = child
local weak = {}
local mode = {}
mode.__mode = 'v'
setmetatable(weak, mode)
do
  local orphan = {}
  weak[1] = orphan
end
local t = {7.0}
return 9.0
";

    let sealed = plan::seal_source(source, &super::catalog()).expect("allocation safepoint seals");
    let Some(CallablePlan::AllocationSafepoint(safepoint)) = sealed.callable() else {
        panic!("the selected shape must be the allocation safepoint");
    };
    assert_eq!(safepoint.value.to_bits(), 7.0f64.to_bits());
    assert_eq!(safepoint.return_value.to_bits(), 9.0f64.to_bits());
    let root_names = safepoint
        .roots
        .iter()
        .map(|binding| sealed.bindings()[*binding].name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(root_names, ["root", "child", "weak", "mode"]);
    assert_eq!(
        sealed.calls()[safepoint.alloc as usize].origin,
        HostOrigin::SafepointNewTable,
    );
    assert_eq!(
        sealed.calls()[safepoint.alloc as usize].target.name,
        "lua_internal::new_table_at_safepoint"
    );
    assert_eq!(
        sealed.calls()[safepoint.edge as usize].origin,
        HostOrigin::Compiler(CompilerOp::SetEdge),
    );
    assert_eq!(
        sealed.calls()[safepoint.finish as usize].origin,
        HostOrigin::Compiler(CompilerOp::ReturnScalar),
    );
    // The original zero-argument constructor is still the one the ordinary
    // numeric-list path projects; the private import is a separate identity.
    assert!(
        sealed
            .sites()
            .iter()
            .all(|site| site.span.start < safepoint.table_span.start),
        "no source call site may sit inside the suffix"
    );

    let program = super::compile_source(source);
    assert_eq!(
        program
            .imports
            .iter()
            .filter(|import| import.name == "lua_internal::new_table_at_safepoint")
            .count(),
        1,
        "exactly one private constructor import"
    );
    let alloc_index = super::import_index(&program, "lua_internal::new_table_at_safepoint");
    assert_eq!(program.imports[alloc_index].arity, 1);
    assert!(
        program
            .imports
            .iter()
            .any(|import| import.name == "lua_internal::set_edge"),
        "the immediate numeric write keeps the ordinary edge import"
    );
    let code = super::decode_vmbc(&program.code);
    let alloc_ips = code
        .iter()
        .filter(|(_, op, args)| *op == OpCode::Call && super::call_import(args) == alloc_index)
        .map(|(ip, _, _)| *ip)
        .collect::<Vec<_>>();
    assert_eq!(alloc_ips.len(), 1, "exactly one selected allocation");
    let alloc_ip = alloc_ips[0];
    let edge_index = super::import_index(&program, "lua_internal::set_edge");
    let edge_ip = code
        .iter()
        .filter(|(ip, op, args)| {
            *ip > alloc_ip && *op == OpCode::Call && super::call_import(args) == edge_index
        })
        .map(|(ip, _, _)| *ip)
        .next()
        .expect("the immediate numeric write follows the constructor");
    let finish_index = super::import_index(&program, "lua_internal::return_scalar");
    let finish_ip = code
        .iter()
        .filter(|(_, op, args)| *op == OpCode::Call && super::call_import(args) == finish_index)
        .map(|(ip, _, _)| *ip)
        .next()
        .expect("exactly one terminal scalar return");
    assert!(
        alloc_ip < edge_ip && edge_ip < finish_ip,
        "the suffix is constructor, immediate write, then return"
    );
    // The constructor's issued result is stored straight into its source
    // local: no call, branch or collection can sit between it and the write.
    let alloc_pos = code
        .iter()
        .position(|(ip, _, _)| *ip == alloc_ip)
        .expect("the constructor instruction");
    let (_, store, store_args) = code
        .get(alloc_pos + 1)
        .expect("the instruction after the constructor");
    assert_eq!(*store, OpCode::Stloc, "the issued result lands in a local");
    let result_local = store_args[0];
    let post_result_ip = code
        .get(alloc_pos + 2)
        .map(|(ip, _, _)| *ip)
        .expect("the instruction after the result store");

    let bind = |program: vm::Program, collection: crate::host_owner::Collection| {
        let mut vm = vm::Vm::new(program);
        let mut registry = vm::HostFunctionRegistry::empty();
        crate::host_owner::register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut vm).unwrap();
        crate::host_owner::install(&mut vm, collection).unwrap();
        vm
    };

    let gc_apply = |vm: &mut vm::Vm, option: &str, data: f64| {
        let mut host = vm.host_context();
        crate::host_owner::collectgarbage_option(
            &mut host,
            Some(&Value::string(option)),
            Some(&Value::Float(data)),
        )
        .expect("scheduler option");
    };

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Graph {
        root: (u32, u32),
        weak: (u32, u32),
        orphan: Option<(u32, u32)>,
        child: Option<(u32, u32)>,
    }

    fn sample(vm: &mut vm::Vm, root: crate::heap::TableRef, weak: crate::heap::TableRef) -> Graph {
        use crate::heap::LuaHeap;

        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        let table = |watch: Option<crate::heap::SavedEdgeWatch>| {
            watch.and_then(|watch| watch.value_slot).and_then(|slot| {
                heap.slot_generation(slot)
                    .map(|generation| (slot, generation))
            })
        };
        let child = table(crate::heap::utf8_edge_watch(&host, root, "child"));
        let orphan = table(crate::heap::number_edge_watch(&host, weak, 1.0));
        Graph {
            root: (root.slot(), root.generation()),
            weak: (weak.slot(), weak.generation()),
            orphan,
            child,
        }
    }

    fn discover(vm: &mut vm::Vm) -> (crate::heap::TableRef, crate::heap::TableRef) {
        let host = vm.host_context();
        let tables = crate::heap::live_tables(&host);
        // Shape checks read the heap's own issued identities, not the source
        // registers the compiler may already have freed.
        let root = tables
            .iter()
            .copied()
            .find(|table| crate::heap::utf8_edge_watch(&host, *table, "child").is_some())
            .unwrap_or_else(|| panic!("root table with its strong child edge: {tables:?}"));
        let weak = tables
            .iter()
            .copied()
            .find(|table| crate::heap::number_edge_watch(&host, *table, 1.0).is_some())
            .unwrap_or_else(|| panic!("weak owner table with its orphan entry: {tables:?}"));
        (root, weak)
    }

    /// True once the caller strong graph and the independently weak orphan
    /// both exist on the heap. This reads only issued identities and edges.
    fn graph_ready(vm: &mut vm::Vm) -> bool {
        use crate::heap::LuaHeap;

        let host = vm.host_context();
        if host.scope_state::<LuaHeap>().is_none() {
            return false;
        }
        let tables = crate::heap::live_tables(&host);
        tables
            .iter()
            .any(|table| crate::heap::utf8_edge_watch(&host, *table, "child").is_some())
            && tables
                .iter()
                .any(|table| crate::heap::number_edge_watch(&host, *table, 1.0).is_some())
    }

    fn step_until(vm: &mut vm::Vm, done: impl Fn(&mut vm::Vm) -> bool, label: &str) {
        for _ in 0..200_000 {
            if done(vm) {
                return;
            }
            vm.set_fuel(1);
            match vm.run().expect("allocation safepoint observation step") {
                VmStatus::Yielded => {}
                other => panic!("{label}: unexpected VM status {other:?}"),
            }
        }
        panic!("{label}: pause point not reached");
    }

    fn orphan_value(vm: &mut vm::Vm, weak: crate::heap::TableRef) -> Value {
        use crate::heap::LuaHeap;

        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        heap.number_value(weak, 1.0).expect("weak[1] reads")
    }

    fn scheduler(vm: &mut vm::Vm) -> crate::heap::SchedulerState {
        let mut host = vm.host_context();
        crate::heap::with_heap(&mut host, |heap| Ok(heap.scheduler_state()))
            .expect("scheduler record")
    }

    /// Completes one ordinary cycle over the caller's exact issued tables,
    /// through the same root frame the compiler stages for guest `collect`.
    fn complete_cycle(vm: &mut vm::Vm, roots: &[crate::heap::TableRef]) {
        let mut host = vm.host_context();
        let width = u32::try_from(roots.len()).expect("root packet width");
        let frame =
            crate::heap::with_heap(&mut host, |heap| heap.enter_roots(width)).expect("root frame");
        for (index, table) in roots.iter().enumerate() {
            let slot = u32::try_from(index).expect("root slot");
            crate::heap::with_heap(&mut host, |heap| heap.write_root(frame, slot, *table))
                .expect("rooted caller table");
        }
        crate::heap::collect(&mut host).expect("one completed cycle");
        crate::heap::with_heap(&mut host, |heap| heap.leave_roots(frame)).expect("root frame left");
        crate::heap::with_heap(&mut host, |heap| {
            heap.scheduler_complete_cycle();
            Ok(())
        })
        .expect("cycle completion");
    }

    // --- due arm ---------------------------------------------------------
    let mut due = bind(program.clone(), crate::host_owner::Collection::Enabled);
    due.set_fuel_check_interval(1).unwrap();
    step_until(&mut due, graph_ready, "before the selected allocation");
    let (due_root, due_weak) = discover(&mut due);
    let due_before = sample(&mut due, due_root, due_weak);
    assert!(
        due_before.child.is_some() && due_before.orphan.is_some(),
        "the caller strong graph and the independently weak orphan exist before the call"
    );

    step_until(
        &mut due,
        |vm| vm.call_depth() == 0 && vm.ip() == post_result_ip,
        "after the selected allocation's result store",
    );
    step_until(
        &mut due,
        |vm| vm.call_depth() == 0 && vm.ip() == edge_ip,
        "before the immediate numeric write",
    );
    let due_at_write = sample(&mut due, due_root, due_weak);
    assert_eq!(
        due_at_write.root, due_before.root,
        "the caller root keeps its exact identity"
    );
    assert_eq!(
        due_at_write.weak, due_before.weak,
        "the weak owner keeps its exact identity"
    );
    assert_eq!(
        due_at_write.child, due_before.child,
        "the caller strong graph survives the pulse"
    );
    assert_eq!(
        due_at_write.orphan, None,
        "only the due pulse publishes the ordinary weak clear"
    );
    assert_eq!(
        orphan_value(&mut due, due_weak),
        Value::Null,
        "the weak orphan reads nil rather than a scalar"
    );

    let tail_table = {
        use crate::heap::{GuestClass, LuaHeap};

        let value = due.locals()[usize::from(result_local)].clone();
        let host = due.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        match heap.guest_class(&value) {
            GuestClass::Table(table) => table,
            other => panic!("the issued result local must name the allocated table: {other:?}"),
        }
    };
    {
        let mut host = due.host_context();
        assert!(
            crate::heap::saved_sweep_tail(&mut host).expect("tail query"),
            "a due pulse that finishes its mark publishes the ordinary Release tail"
        );
        assert_eq!(
            crate::heap::saved_mark_query(&host),
            None,
            "the published tail leaves no saved mark"
        );
        assert!(
            crate::heap::table_marked(&host, tail_table),
            "the issued result is marked before publication"
        );
    }
    let tail_before = {
        let mut host = due.host_context();
        crate::heap::saved_tail_state(&mut host)
            .expect("tail state")
            .expect("a published tail")
    };
    // Exactly the compiled immediate write. It uses the already qualified
    // ordinary Release continuation for key 1.0 on a marked, empty,
    // metatable-free table.
    due.set_fuel(1);
    assert_eq!(
        due.run().expect("the immediate numeric write"),
        VmStatus::Yielded,
        "one instruction step executes only the write"
    );
    let tail_after = {
        let mut host = due.host_context();
        crate::heap::saved_tail_state(&mut host)
            .expect("tail state")
            .expect("the write leaves the tail saved")
    };
    assert_eq!(
        tail_before, tail_after,
        "the first numeric write leaves the tail cursor, phase and counts unchanged"
    );
    {
        use crate::heap::LuaHeap;

        let host = due.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        assert_eq!(
            heap.number_value(tail_table, 1.0)
                .expect("the written entry reads"),
            Value::Float(7.0),
            "the actual SetEdge(1.0, 7.0) executed and stored 7.0"
        );
    }
    due.clear_fuel();
    assert_eq!(due.run().unwrap(), VmStatus::Halted);
    assert_eq!(
        due.stack(),
        &[Value::Float(9.0)],
        "the terminal finite decimal return is the guest result"
    );

    // The write did not advance the tail. Separate bounded pulses drain it and
    // record exactly one completion.
    let mut completions = 0;
    for _ in 0..64 {
        let mut host = due.host_context();
        match crate::heap::step_fixed_frames(&mut host, 4).expect("one bounded tail pulse") {
            crate::heap::StepOutcome::Completed(_) => {
                completions += 1;
                break;
            }
            crate::heap::StepOutcome::Paused { tail: true } => {}
            other => panic!("unexpected later pulse: {other:?}"),
        }
    }
    assert_eq!(completions, 1, "exactly one completion");
    {
        let mut host = due.host_context();
        assert!(
            !crate::heap::saved_sweep_tail(&mut host).expect("tail after completion"),
            "the completed sweep no longer stores a tail"
        );
    }

    // --- deferred arm ----------------------------------------------------
    let mut deferred = bind(program.clone(), crate::host_owner::Collection::Enabled);
    deferred.set_fuel_check_interval(1).unwrap();
    // A genuinely below-threshold fixture, built the way production builds
    // one: let one real cycle complete with pause 200 while the weak-only
    // orphan does not exist yet. Completion installs
    // `threshold = (estimate / 100) * pause`, which stays strictly above the
    // live total, so the single selected allocation below runs with no pulse
    // due. `restart(0)` is not used to manufacture this state.
    let plain_new_table = super::import_index(&program, "lua_internal::new_table");
    let orphan_ip = code
        .iter()
        .filter(|(_, op, args)| *op == OpCode::Call && super::call_import(args) == plain_new_table)
        .map(|(ip, _, _)| *ip)
        .nth(4)
        .expect("the fifth ordinary table allocation is the weak-only orphan");
    gc_apply(&mut deferred, "setpause", 200.0);
    step_until(
        &mut deferred,
        |vm| vm.call_depth() == 0 && vm.ip() == orphan_ip,
        "deferred: before the weak-only orphan allocation",
    );
    // The caller's four tables are live but not in a fixed root slot yet, so
    // the cycle is completed through the ordinary guest `collect` root frame
    // and completion path, never by `heap::collect` alone.
    let deferred_cycle_roots = {
        let host = deferred.host_context();
        crate::heap::live_tables(&host)
    };
    assert_eq!(
        deferred_cycle_roots.len(),
        4,
        "the fixture's caller tables are live before the cycle: {deferred_cycle_roots:?}"
    );
    complete_cycle(&mut deferred, &deferred_cycle_roots);
    let deferred_settled = scheduler(&mut deferred);
    assert_eq!(deferred_settled.pause, 200, "the cycle keeps pause 200");
    assert_eq!(
        deferred_settled.threshold,
        (deferred_settled.estimate / 100).saturating_mul(u64::from(deferred_settled.pause)),
        "the completed cycle installs the upstream (estimate/100)*pause threshold"
    );
    assert!(
        deferred_settled.threshold > deferred_settled.logical_total,
        "the completed cycle leaves the scheduler strictly below threshold: threshold {} total {}",
        deferred_settled.threshold,
        deferred_settled.logical_total
    );
    step_until(
        &mut deferred,
        graph_ready,
        "deferred: after the weak-only orphan exists",
    );
    let (deferred_root, deferred_weak) = discover(&mut deferred);
    let deferred_before = sample(&mut deferred, deferred_root, deferred_weak);
    let deferred_collections = {
        let mut host = deferred.host_context();
        crate::heap::stats(&mut host)
            .expect("deferred stats after the single cycle")
            .collections
    };
    assert_eq!(deferred_collections, 1, "the fixture ran exactly one cycle");
    step_until(
        &mut deferred,
        |vm| vm.call_depth() == 0 && vm.ip() == alloc_ip,
        "deferred: immediately before the selected allocation",
    );
    let deferred_armed = scheduler(&mut deferred);
    assert!(
        deferred_armed.threshold > deferred_armed.logical_total,
        "the one selected allocation starts strictly below threshold: threshold {} total {}",
        deferred_armed.threshold,
        deferred_armed.logical_total
    );
    step_until(
        &mut deferred,
        |vm| vm.call_depth() == 0 && vm.ip() == post_result_ip,
        "deferred: after the allocation result store",
    );
    let deferred_probe = sample(&mut deferred, deferred_root, deferred_weak);
    step_until(
        &mut deferred,
        |vm| vm.call_depth() == 0 && vm.ip() == edge_ip,
        "deferred: before the immediate numeric write",
    );
    let deferred_at_write = sample(&mut deferred, deferred_root, deferred_weak);
    assert_eq!(
        deferred_at_write.orphan, deferred_before.orphan,
        "a below-threshold allocation publishes no weak clearing"
    );
    assert_eq!(
        deferred_probe.orphan, deferred_before.orphan,
        "the allocation call itself publishes no weak clearing"
    );
    let deferred_after = scheduler(&mut deferred);
    assert_eq!(
        (
            deferred_after.pause,
            deferred_after.threshold,
            deferred_after.debt,
            deferred_after.estimate
        ),
        (
            deferred_armed.pause,
            deferred_armed.threshold,
            deferred_armed.debt,
            deferred_armed.estimate
        ),
        "a below-threshold allocation advances no scheduler phase",
    );
    {
        let mut host = deferred.host_context();
        assert!(
            !crate::heap::saved_sweep_tail(&mut host).expect("tail query"),
            "the deferred allocation starts no pulse and no tail"
        );
        assert_eq!(
            crate::heap::saved_mark_query(&host),
            None,
            "no mark is opened by a not-due allocation"
        );
    }
    let (deferred_root_probe, deferred_weak_probe) = discover(&mut deferred);
    assert!(
        sample(&mut deferred, deferred_root_probe, deferred_weak_probe)
            .orphan
            .is_some(),
        "the weak orphan is still the original table"
    );
    deferred.clear_fuel();
    assert_eq!(deferred.run().unwrap(), VmStatus::Halted);
    assert_eq!(deferred.stack(), &[Value::Float(9.0)]);
    let (deferred_stats, _, _) = crate::host_owner::snapshot(&mut deferred);
    assert_eq!(
        deferred_stats.collections, deferred_collections,
        "the below-threshold allocation starts no second cycle"
    );

    // --- stopped arm -----------------------------------------------------
    let mut stopped = bind(program.clone(), crate::host_owner::Collection::Disabled);
    stopped.set_fuel_check_interval(1).unwrap();
    step_until(
        &mut stopped,
        |vm| vm.call_depth() == 0 && vm.ip() == edge_ip,
        "stopped: before the immediate numeric write",
    );
    {
        let mut host = stopped.host_context();
        assert!(
            !crate::heap::saved_sweep_tail(&mut host).expect("tail query"),
            "stopping embedding collection suppresses the automatic pulse"
        );
        assert_eq!(
            crate::heap::saved_mark_query(&host),
            None,
            "the stopped arm opens no mark"
        );
    }
    stopped.clear_fuel();
    assert_eq!(stopped.run().unwrap(), VmStatus::Halted);
    assert_eq!(stopped.stack(), &[Value::Float(9.0)]);
    let (stopped_stats, _, _) = crate::host_owner::snapshot(&mut stopped);
    assert_eq!(stopped_stats.collections, 0);

    // --- low mark budget control ------------------------------------------
    // A budget that expires before Roots runs exactly one real pulse unit: the
    // saved mark parks in `reset`, no member of the borrowed batch is accepted
    // as a parked root, and the issued result stays unmarked. The allocation
    // still commits and the save point is real: a later ordinary step on the
    // same VM finishes the cycle with a fresh packet from the live locals.
    use crate::heap::LuaHeap;

    let mut low = bind(program, crate::host_owner::Collection::Enabled);
    // Ten plain live nodes exist before the program allocates; every program
    // table and the metatable therefore sit after ten Reset slots. A
    // ten-visit pulse (stepmul 1) parks in Reset, before Roots, with no packet
    // member accepted.
    {
        let mut host = low.host_context();
        for _ in 0..10 {
            crate::heap::with_heap(&mut host, crate::heap::LuaHeap::alloc)
                .expect("one leading plain node");
        }
    }
    low.set_fuel_check_interval(1).unwrap();
    step_until(
        &mut low,
        |vm| vm.call_depth() == 0 && vm.ip() == alloc_ip,
        "low budget: immediately before the selected allocation",
    );
    gc_apply(&mut low, "setstepmul", 1.0);
    // Read the actual operand packet the shipped compiler stages for this call.
    // Only the issued handle identities survive it: the array is borrowed for
    // this pulse, not a persistent parked batch.
    let (advertised, low_root, low_weak, meter_before) = {
        let staged = low.stack().to_vec();
        assert_eq!(
            staged.len(),
            1,
            "the private constructor stages exactly its packed packet: {staged:?}"
        );
        let Value::Array(values) = &staged[0] else {
            panic!("the selected allocation stages one packed root set: {staged:?}");
        };
        assert_eq!(
            values.len(),
            4,
            "the sealed packet advertises the four visible caller tables"
        );
        let advertised = {
            let host = low.host_context();
            let heap = host.scope_state::<LuaHeap>().expect("owner heap");
            values
                .iter()
                .map(|value| match heap.guest_class(value) {
                    crate::heap::GuestClass::Table(table) => table,
                    other => panic!("the packed packet admits issued tables only: {other:?}"),
                })
                .collect::<Vec<_>>()
        };
        let (low_root, low_weak) = {
            let host = low.host_context();
            let root = advertised
                .iter()
                .copied()
                .find(|table| crate::heap::utf8_edge_watch(&host, *table, "child").is_some())
                .expect("the packet names the caller root by its strong child edge");
            let weak = advertised
                .iter()
                .copied()
                .find(|table| crate::heap::number_edge_watch(&host, *table, 1.0).is_some())
                .expect("the packet names the weak owner by its orphan entry");
            (root, weak)
        };
        let mut host = low.host_context();
        let meter = crate::heap::copy_scan_meter(&mut host).expect("meter before the call");
        (advertised, low_root, low_weak, meter)
    };
    step_until(
        &mut low,
        |vm| vm.call_depth() == 0 && vm.ip() == post_result_ip,
        "low budget: after the allocation result store",
    );
    let result_value = low.locals()[usize::from(result_local)].clone();
    let result = {
        let host = low.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        match heap.guest_class(&result_value) {
            crate::heap::GuestClass::Table(table) => table,
            other => panic!("the result store writes the issued table, got {other:?}"),
        }
    };
    assert!(
        !advertised.contains(&result),
        "the issued result is a new identity outside the advertised packet"
    );
    let meter_after = {
        let mut host = low.host_context();
        crate::heap::copy_scan_meter(&mut host).expect("meter after the result store")
    };
    assert_eq!(
        meter_after.parked_root_batch_accepts, meter_before.parked_root_batch_accepts,
        "the pre-Roots deferral accepts no member of the borrowed batch"
    );
    {
        let host = low.host_context();
        assert_eq!(
            crate::heap::saved_mark_query(&host),
            Some(("reset", false)),
            "one pulse unit parks the mark in reset, before Roots"
        );
        assert_eq!(
            host.scope_state::<LuaHeap>()
                .expect("owner heap")
                .safepoint_committed(),
            1,
            "pre-Roots work leaves the allocation pending"
        );
        assert!(
            !crate::heap::table_marked(&host, result),
            "a pre-Roots deferral leaves the issued result unmarked"
        );
    }
    {
        let mut host = low.host_context();
        assert!(
            !crate::heap::saved_sweep_tail(&mut host).expect("tail query"),
            "pre-Roots deferral publishes nothing"
        );
    }
    let at_result = sample(&mut low, low_root, low_weak);
    assert_eq!(
        at_result.root,
        (low_root.slot(), low_root.generation()),
        "the caller root keeps its exact identity across the call"
    );
    assert_eq!(
        at_result.weak,
        (low_weak.slot(), low_weak.generation()),
        "the weak owner keeps its exact identity across the call"
    );
    assert!(
        at_result.child.is_some(),
        "the caller strong child edge survives the deferral"
    );
    assert!(
        at_result.orphan.is_some(),
        "the deferred pulse keeps the weak orphan"
    );
    let child = at_result.child.expect("the strong child edge identity");
    let orphan = at_result.orphan.expect("the weak orphan identity");

    // The old batch had Roots been reached: the four advertised roots plus the
    // issued result, in packet order.
    let old_batch = advertised
        .iter()
        .map(|table| (table.slot(), table.generation()))
        .chain(std::iter::once((result.slot(), result.generation())))
        .collect::<Vec<_>>();
    assert_eq!(
        old_batch.len(),
        5,
        "the deferred batch holds four advertised roots and the result"
    );

    // The production bytecode stages the packed packet through the `Ldloc`
    // directly before the constructor and stores the result through the `Stloc`
    // directly after it: those two decoded slots are the live bindings at this
    // IP. The compiler released the caller's own registers before the call, so
    // the continuation reads only these slots, never the heap.
    let alloc_pos = code
        .iter()
        .position(|(ip, _, _)| *ip == alloc_ip)
        .expect("the constructor instruction");
    let (_, staged_op, staged_args) = code.get(alloc_pos - 1).expect("the staged packet load");
    assert_eq!(
        *staged_op,
        OpCode::Ldloc,
        "the packet is staged through one register load"
    );
    let packet_register = staged_args[0];
    let staged_packet = low.locals()[usize::from(packet_register)].clone();
    let Value::Array(staged_values) = &staged_packet else {
        panic!("the decoded packet register still binds one packed array: {staged_packet:?}");
    };
    let packet_now = {
        let host = low.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        staged_values
            .iter()
            .map(|value| match heap.guest_class(value) {
                crate::heap::GuestClass::Table(table) => table,
                other => panic!("the live packet admits issued tables only: {other:?}"),
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        packet_now
            .iter()
            .map(|table| (table.slot(), table.generation()))
            .collect::<Vec<_>>(),
        advertised
            .iter()
            .map(|table| (table.slot(), table.generation()))
            .collect::<Vec<_>>(),
        "the live packet register still names the four advertised roots"
    );
    let (root_now, weak_now) = {
        let host = low.host_context();
        let root = packet_now
            .iter()
            .copied()
            .find(|table| crate::heap::utf8_edge_watch(&host, *table, "child").is_some())
            .expect("the live packet names the caller root by its strong child edge");
        let weak = packet_now
            .iter()
            .copied()
            .find(|table| crate::heap::number_edge_watch(&host, *table, 1.0).is_some())
            .expect("the live packet names the weak owner by its orphan entry");
        (root, weak)
    };
    assert_eq!(
        (root_now.slot(), root_now.generation()),
        (low_root.slot(), low_root.generation()),
        "the live root binding keeps the advertised identity"
    );
    assert_eq!(
        (weak_now.slot(), weak_now.generation()),
        (low_weak.slot(), low_weak.generation()),
        "the live weak binding keeps the advertised identity"
    );

    // The fresh packet is exactly the live root, the live weak owner and the
    // result local. `child` and `mode` are omitted: the root holds `child` by
    // its strong named edge and the weak owner holds `mode` as its strong
    // metatable edge.
    let fresh = [root_now, weak_now, result];
    assert_eq!(
        fresh.len(),
        3,
        "the fresh packet submits the live root, the live weak owner and the result"
    );
    let fresh_identities = fresh
        .iter()
        .map(|table| (table.slot(), table.generation()))
        .collect::<Vec<_>>();
    {
        let mut distinct = fresh_identities.clone();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(
            distinct.len(),
            3,
            "the fresh packet names three distinct issued identities"
        );
    }
    let mode = {
        let host = low.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        heap.metatable(weak_now)
            .expect("the weak metatable reads")
            .expect("the weak owner keeps its metatable")
    };
    let omitted = old_batch
        .iter()
        .copied()
        .filter(|identity| !fresh_identities.contains(identity))
        .collect::<Vec<_>>();
    assert_eq!(
        omitted,
        vec![child, (mode.slot(), mode.generation())],
        "the fresh packet omits exactly the strongly reachable child and mode"
    );
    assert_eq!(
        old_batch
            .iter()
            .copied()
            .filter(|identity| fresh_identities.contains(identity))
            .collect::<Vec<_>>()
            .len()
            + omitted.len(),
        old_batch.len(),
        "the two exact identity sets differ only by the omitted child and mode"
    );
    {
        let host = low.host_context();
        assert!(
            crate::heap::utf8_edge_watch(&host, root_now, "child").is_some(),
            "the omitted child still hangs off the root by a strong named edge"
        );
        assert_eq!(
            host.scope_state::<LuaHeap>()
                .expect("owner heap")
                .metatable(weak_now)
                .expect("the weak metatable reads"),
            Some(mode),
            "the omitted mode is still the weak owner's strong metatable edge"
        );
    }

    let live_value = |table| {
        let index = packet_now
            .iter()
            .position(|candidate| *candidate == table)
            .expect("root identity has a live packet value");
        staged_values[index].clone()
    };
    let fresh_packet = Value::array(vec![
        live_value(root_now),
        live_value(weak_now),
        result_value,
    ]);

    low.clear_fuel();
    assert_eq!(low.run().unwrap(), VmStatus::Halted);
    assert_eq!(
        low.stack(),
        &[Value::Float(9.0)],
        "the terminal finite decimal return is the guest result"
    );
    {
        let host = low.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        assert_eq!(
            heap.number_value(result, 1.0)
                .expect("the written entry reads"),
            Value::Float(7.0),
            "the production VM still executes the immediate SetEdge(1.0, 7.0)"
        );
    }

    // Use the source step's packet decoder and scheduler entry on this VM.
    // Its 1,000 visit units cover marking, the indivisible close interval,
    // and the published tail in one bounded call.
    gc_apply(&mut low, "setstepmul", 100.0);
    let (before, after) = {
        let mut host = low.host_context();
        let before = crate::heap::copy_scan_meter(&mut host).expect("meter before the step");
        let packet = crate::host_owner::step_root_tables(&host, &fresh_packet)
            .expect("the ordinary step validates the fresh packet");
        let roots = crate::host_owner::SchedulerRoots::Exact(&packet);
        assert_eq!(
            roots.tables(),
            [root_now, weak_now, result],
            "the validated packet contains exactly the three fresh identities"
        );
        let completed = crate::heap::scheduler_step_with_roots(&mut host, 0, roots)
            .expect("the later ordinary step advances the saved mark");
        assert!(completed, "the ordinary step completes the parked cycle");
        let after = crate::heap::copy_scan_meter(&mut host).expect("meter after the step");
        (before, after)
    };
    assert_eq!(
        before.parked_root_batch_accepts, meter_before.parked_root_batch_accepts,
        "no roots were accepted before the ordinary step"
    );
    assert_eq!(
        after.parked_root_batch_accepts - before.parked_root_batch_accepts,
        3,
        "only the fresh three-root packet is accepted, never the old five-member batch"
    );
    let allocation_pass = meter_before.mark_passes + 1;
    assert_eq!(
        (
            meter_after.mark_passes,
            before.mark_passes,
            after.mark_passes
        ),
        (allocation_pass, allocation_pass, allocation_pass),
        "the ordinary step finishes the mark opened by the allocation without starting another"
    );
    {
        let host = low.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        assert_eq!(
            heap.number_value(result, 1.0)
                .expect("the written entry still reads"),
            Value::Float(7.0),
            "the original issued result is retained and readable after the round"
        );
        assert!(
            crate::heap::table_marked(&host, result),
            "the fresh packet marks the retained issued result"
        );
        assert_eq!(
            heap.number_value(low_weak, 1.0)
                .expect("the cleared entry reads"),
            Value::Null,
            "the independent weak orphan reads exactly Value::Null"
        );
        assert!(
            !heap.slot_is_live(orphan.0),
            "the original weak orphan generation is gone"
        );
        assert_ne!(
            heap.slot_generation(orphan.0),
            Some(orphan.1),
            "the orphan slot no longer carries its original generation"
        );
        assert_eq!(
            heap.slot_generation(child.0),
            Some(child.1),
            "the omitted child survives on its strong edge identity"
        );
        assert_eq!(
            heap.slot_generation(mode.slot()),
            Some(mode.generation()),
            "the omitted mode survives on its strong metatable edge identity"
        );
    }
    assert_eq!(
        sample(&mut low, low_root, low_weak).orphan,
        None,
        "the later pulse marks the issued result and clears the orphan"
    );
    let (low_stats, _, _) = crate::host_owner::snapshot(&mut low);
    assert_eq!(low_stats.collections, 1);
}

const PENDING_TABLE_ARGUMENT_SOURCE: &str = "\
local weak = {}
local mode = {}
mode.__mode = 'v'
setmetatable(weak, mode)
do
  local target = {}
  local child = {}
  local orphan = {}
  target.child = child
  weak[1] = target
  weak[2] = child
  weak[3] = orphan
  weak['1'] = 7
  weak.note = 7
end
local function sweep()
  collectgarbage('collect')
  return nil
end
setmetatable(rawget(weak, 1), (sweep()))
collectgarbage('collect')
return 41
";

#[test]
fn strict_pending_table_argument_rejects_child_gc_step_at_plan() {
    let with_step = replace_requirement(
        PENDING_TABLE_ARGUMENT_SOURCE,
        "local function sweep()\n  collectgarbage('collect')",
        "local function sweep()\n  collectgarbage('step')",
    );
    assert_planner_refusal(
        &with_step,
        "'step'",
        PlanErrorKind::UnsupportedStatement {
            shape: "collectgarbage mode",
        },
    );
}

#[test]
fn strict_lexical_table_result_keeps_issued_identity_through_both_collections() {
    observe_lexical_table_result(false, None);
}

#[test]
fn strict_lexical_table_result_distinguishes_parked_completion_from_child_collection() {
    observe_lexical_table_result(true, None);
}

#[test]
fn strict_lexical_table_result_each_collection_reclaims_its_own_weak_target() {
    use crate::host_owner::Collection;
    observe_lexical_table_result(false, Some(Collection::Enabled));
    observe_lexical_table_result(false, Some(Collection::Disabled));
}

fn observe_lexical_table_result(parked: bool, weak_probe: Option<crate::host_owner::Collection>) {
    use crate::heap::{self, GuestClass, LuaHeap, TableRef};
    use crate::host_owner::Collection;
    use std::sync::Arc;
    use vm::{BuiltinFunction, JitConfig, OpCode, Value, Vm, VmYieldReason};

    fn pause(vm: &mut Vm, ip: usize, depth: usize) {
        for _ in 0..256 {
            vm.set_fuel(1);
            assert_eq!(vm.run().expect("fuel step"), VmStatus::Yielded);
            assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
            if (vm.ip(), vm.call_depth()) == (ip, depth) {
                return;
            }
        }
        panic!("did not reach IP {ip} at depth {depth}");
    }

    // Cloning a Value for comparison does not install a guest heap root.
    fn checked(vm: &mut Vm, value: &Value) -> TableRef {
        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("production heap");
        let GuestClass::Table(table) = heap.guest_class(value) else {
            panic!("not a live issued table: {value:?}");
        };
        table
    }

    fn packet(vm: &Vm) -> &[Value] {
        let [Value::Array(packet)] = vm.stack() else {
            panic!("expected exactly one staged roots packet: {:?}", vm.stack());
        };
        packet
    }

    fn state(vm: &mut Vm) -> (u32, Option<heap::SavedTailState>) {
        let mut host = vm.host_context();
        assert!(heap::saved_mark_query(&host).is_none());
        let stats = heap::stats(&mut host).unwrap();
        assert_eq!(stats.live_roots, 0, "no persistent or observer roots");
        (
            stats.collections,
            heap::saved_tail_state(&mut host).unwrap(),
        )
    }

    // Diagnostic graph only: no observer roots, and no external collection.
    fn weak_target(vm: &mut Vm, table: TableRef, key: f64, attach_mode: bool) -> TableRef {
        let carrier = heap::publish_guest(&mut vm.host_context()).unwrap();
        let target = checked(vm, &carrier);
        heap::with_heap(&mut vm.host_context(), |heap| {
            if attach_mode {
                let mt = heap.alloc()?;
                heap.set_mode_scalar(mt, Value::string("v"))?;
                heap.set_metatable(table, Some(mt))?;
            }
            heap.set_number_edge(table, key, target)
        })
        .unwrap();
        assert_weak_target(vm, table, key, target, true);
        target
    }

    fn assert_weak_target(vm: &mut Vm, table: TableRef, key: f64, target: TableRef, alive: bool) {
        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().unwrap();
        let value = heap.number_value(table, key).unwrap();
        if alive {
            assert!(
                matches!(heap.guest_class(&value), GuestClass::Table(found) if found == target)
            );
        } else {
            assert_eq!(value, Value::Null, "weak edge {key} was cleared");
        }
        assert_eq!(
            heap.slot_generation(target.slot()) == Some(target.generation()),
            alive
        );
    }

    let program = super::compile_source(super::LEXICAL_TABLE_RESULT_SOURCE);
    let code = super::decode_vmbc(&program.code);
    let child = program
        .function_regions
        .iter()
        .find(|r| r.prototype_id.is_some())
        .unwrap();
    let in_child = |ip: usize| (child.start_ip as usize..child.end_ip as usize).contains(&ip);
    let host_calls = |name: &str| {
        let import = super::import_index(&program, name);
        code.iter()
            .enumerate()
            .filter_map(|(i, (_, op, args))| {
                (*op == OpCode::Call && super::call_import(args) == import).then_some(i)
            })
            .collect::<Vec<_>>()
    };
    let allocation = host_calls("lua_internal::new_table_at_safepoint");
    let edge = host_calls("lua_internal::set_edge");
    let collect = host_calls("lua_internal::collect");
    let read = host_calls("lua_internal::read_number");
    let [alloc] = allocation.as_slice() else {
        panic!("one allocation")
    };
    let [edge] = edge.as_slice() else {
        panic!("one initialization write")
    };
    let [read] = read.as_slice() else {
        panic!("one final read")
    };
    let [caller_collect, child_collect] = collect.as_slice() else {
        panic!("two collection sites")
    };
    let child_ret = code
        .iter()
        .position(|(ip, op, _)| *op == OpCode::Ret && in_child(*ip))
        .unwrap();
    let call = code
        .iter()
        .position(|(_, op, _)| *op == OpCode::CallValue)
        .unwrap();
    let result_store = call + 1;
    assert_eq!(code[result_store].1, OpCode::Stloc);
    let result_slot = usize::from(code[result_store].2[0]);
    let assert_builtin = |i: usize, builtin: BuiltinFunction, arity| {
        let (_, op, args) = &code[i];
        assert_eq!(*op, OpCode::Call);
        assert_eq!(super::call_import(args), usize::from(builtin.call_index()));
        assert_eq!(args[2], arity);
    };
    assert_builtin(alloc - 1, BuiltinFunction::ArrayNew, 0);
    assert_eq!(code[alloc + 1].1, OpCode::Stloc);
    let table_operand = &code[alloc + 1].2;
    for (collect, operand) in [
        (*child_collect, table_operand),
        (*caller_collect, &code[result_store].2),
    ] {
        assert_builtin(collect - 3, BuiltinFunction::ArrayNew, 0);
        assert_eq!(code[collect - 2].1, OpCode::Ldloc);
        assert_eq!(&code[collect - 2].2, operand);
        assert_builtin(collect - 1, BuiltinFunction::ArrayPush, 2);
        assert_eq!(code[collect].2[2], 1);
    }
    assert!(
        in_child(code[*alloc].0) && in_child(code[*edge].0) && in_child(code[*child_collect].0)
    );
    assert!(!in_child(code[*caller_collect].0));
    assert!(*alloc < *edge && *edge < *child_collect && *child_collect < child_ret);
    assert!(result_store < *caller_collect && *caller_collect < *read);
    let child_return_ip = code[child_ret].0;

    let mut vm = Vm::new_with_jit_config(
        program,
        JitConfig {
            enabled: false,
            ..JitConfig::default()
        },
    );
    let mut registry = vm::HostFunctionRegistry::empty();
    crate::host_owner::register(&mut registry).unwrap();
    registry.bind_vm_cached(&mut vm).unwrap();
    crate::host_owner::install(&mut vm, weak_probe.unwrap_or(Collection::Enabled)).unwrap();
    vm.set_fuel_check_interval(1).unwrap();
    let unrooted = if parked {
        // The guest allocation pulse itself parks the Release tail.
        let value = heap::publish_guest(&mut vm.host_context()).unwrap();
        let orphan = checked(&mut vm, &value);
        heap::with_heap(&mut vm.host_context(), |heap| {
            heap.scheduler_restart(0);
            Ok(())
        })
        .unwrap();
        Some(orphan)
    } else {
        None
    };

    pause(&mut vm, code[call].0, 0);
    assert!(matches!(vm.stack(), [Value::Callable(_)]));
    pause(&mut vm, code[*alloc].0, 1);
    assert!(
        packet(&vm).is_empty(),
        "no caller table exists before allocation"
    );
    assert_eq!(state(&mut vm), (0, None));
    pause(&mut vm, code[*alloc + 1].0, 1);
    let [issued @ Value::Array(carrier)] = vm.stack() else {
        panic!("original allocation result")
    };
    let issued = issued.clone();
    let carrier = Arc::clone(carrier);
    let table = checked(&mut vm, &issued);
    let assert_same = |vm: &mut Vm, value: &Value| {
        let Value::Array(actual) = value else {
            panic!("expected issued array")
        };
        assert!(Arc::ptr_eq(&carrier, actual));
        // TableRef equality includes the domain, slot, generation and kind.
        assert_eq!(checked(vm, value), table);
    };
    if parked {
        let (completed, tail) = state(&mut vm);
        let tail = tail.expect("allocation pulse publishes parked tail");
        assert_eq!(completed, 0);
        assert_eq!(tail.phase, heap::SavedTailPhase::Release);
        assert_eq!((tail.cursor, tail.dead_len), (0, 1));
        assert!(
            heap::table_marked(&vm.host_context(), table),
            "allocation's own extra root"
        );
    }

    pause(&mut vm, code[*child_collect].0, 1);
    let [child_root] = packet(&vm) else {
        panic!("one child root")
    };
    let child_root = child_root.clone();
    assert_same(&mut vm, &child_root);
    let weak_child = weak_probe.map(|_| weak_target(&mut vm, table, 2.0, true));
    let (before_child, child_tail) = state(&mut vm);
    assert_eq!(child_tail.is_some(), parked);
    let collection_enabled = !matches!(weak_probe, Some(Collection::Disabled));
    let child_delta = u32::from(collection_enabled) + u32::from(parked);
    pause(&mut vm, code[*child_collect + 1].0, 1);
    assert_eq!(state(&mut vm), (before_child + child_delta, None));
    if let Some(orphan) = unrooted {
        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().unwrap();
        assert_ne!(
            heap.slot_generation(orphan.slot()),
            Some(orphan.generation())
        );
    }
    if let Some(weak) = weak_child {
        assert_weak_target(&mut vm, table, 2.0, weak, !collection_enabled);
    }
    assert_same(&mut vm, &issued);
    pause(&mut vm, child_return_ip, 1);
    let [returned] = vm.stack() else {
        panic!("one child result")
    };
    let returned = returned.clone();
    assert_same(&mut vm, &returned);

    pause(&mut vm, code[result_store].0, 0);
    let [returned] = vm.stack() else {
        panic!("one result before caller store")
    };
    let returned = returned.clone();
    assert_same(&mut vm, &returned);
    pause(&mut vm, code[result_store + 1].0, 0);
    let stored = vm.locals()[result_slot].clone();
    assert_same(&mut vm, &stored);
    pause(&mut vm, code[*caller_collect].0, 0);
    let [caller_root] = packet(&vm) else {
        panic!("one caller root")
    };
    let caller_root = caller_root.clone();
    assert_same(&mut vm, &caller_root);
    let weak_caller = weak_probe.map(|_| weak_target(&mut vm, table, 3.0, false));
    if let Some(weak) = weak_caller {
        assert_ne!(
            Some(weak),
            weak_child,
            "independent caller target and generation"
        );
    }
    let before_caller = before_child + child_delta;
    assert_eq!(
        state(&mut vm),
        (before_caller, None),
        "no intervening collection"
    );
    pause(&mut vm, code[*caller_collect + 1].0, 0);
    let completed = before_caller + u32::from(collection_enabled);
    assert_eq!(state(&mut vm), (completed, None));
    if let Some(weak) = weak_caller {
        assert_weak_target(&mut vm, table, 3.0, weak, !collection_enabled);
    }
    let stored = vm.locals()[result_slot].clone();
    assert_same(&mut vm, &stored);
    pause(&mut vm, code[*read].0, 0);
    let [receiver, Value::Float(1.0)] = vm.stack() else {
        panic!("final numeric read operands")
    };
    let receiver = receiver.clone();
    assert_same(&mut vm, &receiver);
    vm.clear_fuel();
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Float(41.0)]);
    assert_eq!(state(&mut vm), (completed, None));
}

#[test]
fn strict_pending_table_argument_survives_child_collection_and_then_retires() {
    use super::{BuiltinOp, plan};
    use vm::{OpCode, Value, VmStatus};

    let source = PENDING_TABLE_ARGUMENT_SOURCE;
    let sealed = plan::seal_source(source, &super::catalog()).expect("pending-table source seals");
    let collect_sites = sealed
        .sites()
        .iter()
        .filter(|site| site.decision.op() == BuiltinOp::CollectGarbageCollect)
        .collect::<Vec<_>>();
    assert_eq!(collect_sites.len(), 2, "child and second source collection");

    let program = super::compile_source(source);
    let code = super::decode_vmbc(&program.code);
    let main = program
        .function_regions
        .iter()
        .find(|region| region.prototype_id.is_none())
        .expect("main region");
    let child = program
        .function_regions
        .iter()
        .find(|region| region.prototype_id.is_some())
        .expect("child region");

    // Exactly one real lexical child call; the private read and the consumer
    // each execute once, and the two collections are split between the child
    // and the independent main-region site.
    let callvalues = code
        .iter()
        .filter(|(_, op, _)| *op == OpCode::CallValue)
        .collect::<Vec<_>>();
    assert_eq!(callvalues.len(), 1, "one real child call");
    let callvalue_ip = callvalues[0].0;
    assert!(main.start_ip <= callvalue_ip as u32 && callvalue_ip < main.end_ip as usize);

    let read_index = super::import_index(
        &program,
        super::plan::pending_table_argument::PENDING_READ_HOST,
    );
    let reads = code
        .iter()
        .filter(|(_, op, args)| *op == OpCode::Call && super::call_import(args) == read_index)
        .collect::<Vec<_>>();
    assert_eq!(reads.len(), 1, "one private staged read");
    assert!(
        reads[0].0 < callvalue_ip,
        "the read is staged before the child"
    );

    let setmt_index = super::import_index(&program, "lua_internal::set_metatable");
    let consumers = code
        .iter()
        .filter(|(ip, op, args)| {
            *op == OpCode::Call
                && super::call_import(args) == setmt_index
                && main.start_ip <= *ip as u32
                && *ip < main.end_ip as usize
                && *ip > callvalue_ip
        })
        .collect::<Vec<_>>();
    assert_eq!(consumers.len(), 1, "one real consumer after the child");
    let consumer_ip = consumers[0].0;

    let collect_index = super::import_index(&program, "lua_internal::collect");
    let collect_calls = code
        .iter()
        .filter(|(_, op, args)| *op == OpCode::Call && super::call_import(args) == collect_index)
        .collect::<Vec<_>>();
    assert_eq!(collect_calls.len(), 2, "child and second source collection");
    assert!(
        collect_calls
            .iter()
            .any(|(ip, ..)| child.start_ip <= *ip as u32 && *ip < child.end_ip as usize)
    );
    assert!(
        collect_calls
            .iter()
            .any(|(ip, ..)| *ip > consumer_ip && main.start_ip <= *ip as u32)
    );

    // The staged packet is the only conditional array in the emitted main
    // region, and the collector sees width 3 (weak, mode, staged target) in
    // this witness.
    let read_sites = sealed
        .calls()
        .iter()
        .filter(|call| call.origin == plan::HostOrigin::PendingTableRead)
        .collect::<Vec<_>>();
    assert_eq!(read_sites.len(), 1);

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum EdgeRecord {
        Missing,
        NonTable,
        DeadTable { slot: u32 },
        Table { slot: u32, generation: u32 },
    }

    fn edge_record(
        heap: &crate::heap::LuaHeap,
        watch: Option<crate::heap::SavedEdgeWatch>,
    ) -> EdgeRecord {
        let Some(watch) = watch else {
            return EdgeRecord::Missing;
        };
        match watch.value_slot {
            None => EdgeRecord::NonTable,
            Some(slot) => match heap.slot_generation(slot) {
                Some(generation) => EdgeRecord::Table { slot, generation },
                None => EdgeRecord::DeadTable { slot },
            },
        }
    }

    fn discover(
        vm: &mut vm::Vm,
    ) -> (
        crate::heap::TableRef,
        crate::heap::TableRef,
        crate::heap::TableRef,
        crate::heap::TableRef,
    ) {
        use crate::heap::{GuestClass, LuaHeap};

        let locals = vm.locals().to_vec();
        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        let weak = locals
            .iter()
            .filter_map(|value| match heap.guest_class(value) {
                GuestClass::Table(table) => Some(table),
                _ => None,
            })
            .find(|table| {
                crate::heap::number_edge_watch(&host, *table, 1.0).is_some()
                    && crate::heap::number_edge_watch(&host, *table, 2.0).is_some()
                    && crate::heap::number_edge_watch(&host, *table, 3.0).is_some()
            })
            .expect("weak owner with three numeric entries");
        let table_at = |key: f64| match heap.number_value(weak, key) {
            Ok(value) => match heap.guest_class(&value) {
                GuestClass::Table(table) => table,
                other => panic!("weak[{key}] must hold an issued table before the call: {other:?}"),
            },
            Err(error) => panic!("weak[{key}] must read before the call: {error:?}"),
        };
        let target = table_at(1.0);
        let child = table_at(2.0);
        let orphan = table_at(3.0);
        (weak, target, child, orphan)
    }

    fn observe(
        vm: &mut vm::Vm,
        weak: crate::heap::TableRef,
        target: crate::heap::TableRef,
        _child: crate::heap::TableRef,
    ) -> (EdgeRecord, EdgeRecord, EdgeRecord, bool, bool, bool) {
        use crate::heap::LuaHeap;

        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        let live = |table: crate::heap::TableRef| {
            heap.slot_generation(table.slot()) == Some(table.generation())
        };
        let target_entry = edge_record(heap, crate::heap::number_edge_watch(&host, weak, 1.0));
        let child_entry = edge_record(heap, crate::heap::number_edge_watch(&host, weak, 2.0));
        let orphan_entry = edge_record(heap, crate::heap::number_edge_watch(&host, weak, 3.0));
        let strong_child = edge_record(heap, crate::heap::utf8_edge_watch(&host, target, "child"));
        (
            target_entry,
            child_entry,
            orphan_entry,
            live(weak),
            live(target),
            matches!(strong_child, EdgeRecord::Table { .. }),
        )
    }

    fn weak_value(
        vm: &mut vm::Vm,
        weak: crate::heap::TableRef,
        key: f64,
    ) -> Result<vm::Value, crate::heap::HeapError> {
        use crate::heap::LuaHeap;

        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        heap.number_value(weak, key)
    }

    fn step_until(vm: &mut vm::Vm, done: impl Fn(&vm::Vm) -> bool, label: &str) {
        for _ in 0..100_000 {
            if done(vm) {
                return;
            }
            vm.set_fuel(1);
            match vm.run().expect("pending-table observation step") {
                VmStatus::Yielded => {}
                other => panic!("{label}: unexpected VM status {other:?}"),
            }
        }
        panic!("{label}: pause point not reached");
    }

    fn bind_owner(program: vm::Program, collection: crate::host_owner::Collection) -> vm::Vm {
        let mut vm = vm::Vm::new(program);
        let mut registry = vm::HostFunctionRegistry::empty();
        crate::host_owner::register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut vm).unwrap();
        crate::host_owner::install(&mut vm, collection).unwrap();
        vm
    }

    let mut enabled = bind_owner(program.clone(), crate::host_owner::Collection::Enabled);
    enabled.set_fuel_check_interval(1).unwrap();
    step_until(
        &mut enabled,
        |vm| vm.call_depth() == 0 && vm.ip() == callvalue_ip,
        "before child",
    );
    let (weak, target, child, orphan) = discover(&mut enabled);
    let before = observe(&mut enabled, weak, target, child);
    assert!(
        matches!(before.0, EdgeRecord::Table { .. })
            && matches!(before.1, EdgeRecord::Table { .. })
            && matches!(before.2, EdgeRecord::Table { .. }),
        "all three weak entries are tables before the child: {before:?}"
    );
    // The staged read already executed: the issued target is materialized in a
    // caller slot before the child runs.
    {
        use crate::heap::{GuestClass, LuaHeap};
        let locals = enabled.locals().to_vec();
        let host = enabled.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        assert!(
            locals.iter().any(|value| {
                matches!(heap.guest_class(value), GuestClass::Table(table)
                    if (table.slot(), table.generation()) == (target.slot(), target.generation()))
            }),
            "the staged read materialized the issued target before the child"
        );
    }

    step_until(
        &mut enabled,
        |vm| vm.call_depth() == 0 && vm.ip() == consumer_ip,
        "after child",
    );
    let after_child = observe(&mut enabled, weak, target, child);
    let stats = crate::host_owner::snapshot(&mut enabled).0;
    assert_eq!(stats.collections, 1, "the child collection ran once");
    assert_eq!(stats.peak_roots, 3, "weak, mode and the staged target");
    assert_eq!(stats.live_roots, 0, "the child frame is back at baseline");
    assert_eq!(stats.last_marked, 4, "weak, mode, target and strong child");
    assert_eq!(
        after_child.0, before.0,
        "the staged root keeps the issued target's exact identity"
    );
    assert_eq!(
        after_child.1, before.1,
        "the strong child stays live through the target edge"
    );
    assert!(after_child.5, "target.child is still a strong child record");
    assert!(
        matches!(after_child.2, EdgeRecord::NonTable),
        "the independent orphan clears in the first collection: {:?}",
        after_child.2
    );
    assert_eq!(
        weak_value(&mut enabled, weak, 3.0),
        Ok(Value::Null),
        "the independent weak entry reads exact nil"
    );
    assert!(
        after_child.3 && after_child.4,
        "weak and target identities survive the child collection"
    );
    // The real consumer's first operand is the retained table identity.
    {
        use crate::heap::{GuestClass, LuaHeap};
        let locals = enabled.locals().to_vec();
        let host = enabled.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        assert!(
            locals.iter().any(|value| {
                matches!(heap.guest_class(value), GuestClass::Table(table)
                    if (table.slot(), table.generation()) == (target.slot(), target.generation()))
            }),
            "the consumer holds the retained staged table before set_metatable"
        );
    }
    // The real consumer's operand stack top is the exact staged table followed
    // by the child call's actual nil result.
    {
        use crate::heap::{GuestClass, LuaHeap};
        let stack = enabled.stack().to_vec();
        assert!(stack.len() >= 2, "consumer operand stack: {stack:?}");
        let staged_operand = &stack[stack.len() - 2];
        let child_operand = &stack[stack.len() - 1];
        let host = enabled.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        match heap.guest_class(staged_operand) {
            GuestClass::Table(table) => assert_eq!(
                (table.slot(), table.generation()),
                (target.slot(), target.generation()),
                "the first consumer operand is the original issued table"
            ),
            other => panic!("the first consumer operand is not a table: {other:?}"),
        }
        assert_eq!(
            *child_operand,
            Value::Null,
            "the second consumer operand is the child call's real nil result"
        );
    }
    // The second independent source collection packet is exactly the lexically
    // visible tables, in binding order: no staged table and no expired `do`
    // local leaks into it. Assert the full list, not merely the absence of a
    // few staged names, so a wrong site or a widened packet cannot pass.
    let second_roots = collect_sites[1];
    let names = second_roots
        .roots
        .iter()
        .map(|binding| sealed.bindings()[*binding].name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        ["weak", "mode"],
        "the second collection keeps the exact lexical roots in order: {names:?}"
    );

    enabled.clear_fuel();
    assert_eq!(enabled.run().unwrap(), VmStatus::Halted);
    assert_eq!(enabled.stack(), &[Value::Float(41.0)]);
    let at_halt = observe(&mut enabled, weak, target, child);
    let halt_stats = crate::host_owner::snapshot(&mut enabled).0;
    assert_eq!(
        halt_stats.collections, 2,
        "the second source collection ran"
    );
    assert_eq!(halt_stats.live_roots, 0);
    assert!(matches!(at_halt.0, EdgeRecord::NonTable), "{at_halt:?}");
    assert!(matches!(at_halt.1, EdgeRecord::NonTable), "{at_halt:?}");
    assert_eq!(weak_value(&mut enabled, weak, 1.0), Ok(Value::Null));
    assert_eq!(weak_value(&mut enabled, weak, 2.0), Ok(Value::Null));
    {
        use crate::heap::LuaHeap;
        let host = enabled.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        assert_ne!(
            heap.slot_generation(target.slot()),
            Some(target.generation()),
            "the issued target generation is gone after the second collection"
        );
        assert_ne!(
            heap.slot_generation(child.slot()),
            Some(child.generation()),
            "the strong child generation is gone after the second collection"
        );
        let _ = orphan;
    }

    // Read-only reverse control over the same graph: after a real collection
    // the exact numeric read is nil. This is not the consumer error; it is the
    // reader's nil input observed separately.
    {
        use crate::heap::LuaHeap;
        let host = enabled.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        let later = heap.number_value(weak, 1.0).expect("later read");
        assert_eq!(later, Value::Null, "the later read branch sees nil");
    }

    // Nil branch: at the pause just before the private read, clear only the
    // specified weak entry. The reader returns nil, the child still executes
    // its real CallValue and ordinary collection over a two-wide lexical
    // packet, the frame returns to baseline, and the original set_metatable
    // reports its ordinary nil-owner argument error.
    {
        let mut nil_vm = bind_owner(program.clone(), crate::host_owner::Collection::Enabled);
        nil_vm.set_fuel_check_interval(1).unwrap();
        step_until(
            &mut nil_vm,
            |vm| vm.call_depth() == 0 && vm.ip() == reads[0].0,
            "before private read",
        );
        let (nweak, ntarget, nchild, norphan) = discover(&mut nil_vm);
        {
            use crate::heap::LuaHeap;
            let mut host = nil_vm.host_context();
            let heap = host.scope_state_mut::<LuaHeap>().expect("owner heap");
            heap.clear_number_edge(nweak, 1.0)
                .expect("clear the specified weak entry");
        }
        assert_eq!(
            weak_value(&mut nil_vm, nweak, 1.0),
            Ok(Value::Null),
            "the paused reader now sees an exact nil weak entry"
        );
        step_until(
            &mut nil_vm,
            |vm| vm.call_depth() == 0 && vm.ip() == callvalue_ip,
            "child packet after nil read",
        );
        {
            let stack = nil_vm.stack();
            let packet = stack.last().expect("child packet operand");
            let width = match packet {
                Value::Array(values) => values.len(),
                other => panic!("child packet is not a packed array: {other:?}"),
            };
            assert_eq!(width, 2, "the nil staged read appends no root");
        }
        step_until(
            &mut nil_vm,
            |vm| vm.call_depth() == 0 && vm.ip() == consumer_ip,
            "nil branch consumer pause",
        );
        let nil_stats = crate::host_owner::snapshot(&mut nil_vm).0;
        assert_eq!(nil_stats.collections, 1, "the child collection ran once");
        assert_eq!(nil_stats.peak_roots, 2, "weak and mode only");
        assert_eq!(
            nil_stats.live_roots, 0,
            "the child frame is back at baseline"
        );
        assert_eq!(nil_stats.last_marked, 2, "weak and mode were marked");
        nil_vm.clear_fuel();
        let error = nil_vm
            .run()
            .expect_err("the nil owner must reach the original consumer error");
        assert!(
            matches!(error, vm::VmError::HostError(ref message)
                if message.contains("metatable owner is not a live Lua table")),
            "{error}"
        );
        let _ = (ntarget, nchild, norphan);
    }

    // Reverse control through the already integrated `return sweep()` path:
    // the same weak graph collects before any lookup. After the real
    // collection, every original weak entry reads exact nil and the issued
    // target, strong child and independent orphan generations are gone.
    {
        let prefix = &source[..source
            .find("local function sweep()")
            .expect("prefix boundary")];
        let reverse_source = format!(
            "{prefix}local function sweep()\n  collectgarbage('collect')\n  return 41\nend\nreturn sweep()\n"
        );
        let reverse_program = super::compile_source(&reverse_source);
        let reverse_code = super::decode_vmbc(&reverse_program.code);
        let reverse_call = reverse_code
            .iter()
            .filter(|(_, op, _)| *op == OpCode::CallValue)
            .map(|(ip, ..)| ip)
            .collect::<Vec<_>>();
        assert_eq!(reverse_call.len(), 1, "one zero-argument child call");
        let reverse_call_ip = reverse_call[0];
        let reverse_collect = reverse_code
            .iter()
            .filter_map(|(ip, op, args)| {
                (*op == OpCode::Call
                    && super::call_import(args)
                        == super::import_index(&reverse_program, "lua_internal::collect"))
                .then_some(ip)
            })
            .collect::<Vec<_>>();
        assert_eq!(reverse_collect.len(), 1, "one child collection");
        let mut reverse_vm = bind_owner(reverse_program, crate::host_owner::Collection::Enabled);
        reverse_vm.set_fuel_check_interval(1).unwrap();
        step_until(
            &mut reverse_vm,
            |vm| vm.call_depth() == 0 && vm.ip() == *reverse_call_ip,
            "reverse before child",
        );
        let (reverse_weak, reverse_target, reverse_child, reverse_orphan) =
            discover(&mut reverse_vm);
        let reverse_target_generation = reverse_target.generation();
        let reverse_child_generation = reverse_child.generation();
        let reverse_orphan_generation = reverse_orphan.generation();
        reverse_vm.clear_fuel();
        assert_eq!(reverse_vm.run().unwrap(), VmStatus::Halted);
        assert_eq!(reverse_vm.stack(), &[Value::Float(41.0)]);
        let reverse_stats = crate::host_owner::snapshot(&mut reverse_vm).0;
        assert_eq!(reverse_stats.collections, 1, "the child collection ran");
        for key in [1.0, 2.0, 3.0] {
            assert_eq!(
                weak_value(&mut reverse_vm, reverse_weak, key),
                Ok(Value::Null),
                "reverse control weak[{key}] reads exact nil"
            );
        }
        {
            use crate::heap::LuaHeap;
            let host = reverse_vm.host_context();
            let heap = host.scope_state::<LuaHeap>().expect("owner heap");
            assert_ne!(
                heap.slot_generation(reverse_target.slot()),
                Some(reverse_target_generation),
                "the reverse control retires the issued target"
            );
            assert_ne!(
                heap.slot_generation(reverse_child.slot()),
                Some(reverse_child_generation),
                "the reverse control retires the strong child"
            );
            assert_ne!(
                heap.slot_generation(reverse_orphan.slot()),
                Some(reverse_orphan_generation),
                "the reverse control retires the independent orphan"
            );
        }
    }

    // With embedding collection disabled the target, strong child and orphan
    // all keep their original identities, and the guest still halts at 41.
    let mut disabled = bind_owner(program, crate::host_owner::Collection::Disabled);
    disabled.set_fuel_check_interval(1).unwrap();
    step_until(
        &mut disabled,
        |vm| vm.call_depth() == 0 && vm.ip() == callvalue_ip,
        "disabled before child",
    );
    let (dweak, dtarget, dchild, _dorphan) = discover(&mut disabled);
    step_until(
        &mut disabled,
        |vm| vm.call_depth() == 0 && vm.ip() == consumer_ip,
        "disabled after child",
    );
    let disabled_after = observe(&mut disabled, dweak, dtarget, dchild);
    let disabled_stats = crate::host_owner::snapshot(&mut disabled).0;
    assert_eq!(disabled_stats.collections, 0, "no collection ran");
    assert_eq!(
        disabled_after.0,
        EdgeRecord::Table {
            slot: dtarget.slot(),
            generation: dtarget.generation(),
        },
        "the target entry keeps its original identity"
    );
    assert_eq!(
        disabled_after.1,
        EdgeRecord::Table {
            slot: dchild.slot(),
            generation: dchild.generation(),
        },
        "the strong child entry keeps its original identity"
    );
    assert!(
        matches!(disabled_after.2, EdgeRecord::Table { .. }),
        "the independent orphan stays when collection is disabled"
    );
    disabled.clear_fuel();
    assert_eq!(disabled.run().unwrap(), VmStatus::Halted);
    assert_eq!(disabled.stack(), &[Value::Float(41.0)]);
    assert_eq!(crate::host_owner::snapshot(&mut disabled).0.collections, 0);
}

#[test]
fn strict_scheduler_auto_pulse_bounded_by_the_safepoint_preflight() {
    use crate::heap::{HeapStats, LuaHeap};
    use vm::{OpCode, Value, VmStatus};

    const SAFEPOINT: &str = "lua_internal::new_table_at_safepoint";

    fn bind(program: vm::Program) -> vm::Vm {
        let mut vm = vm::Vm::new(program);
        let mut registry = vm::HostFunctionRegistry::empty();
        crate::host_owner::register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut vm).unwrap();
        crate::host_owner::install(&mut vm, crate::host_owner::Collection::Enabled).unwrap();
        vm
    }

    fn run_to(vm: &mut vm::Vm, ip: usize) {
        vm.set_fuel_check_interval(1).unwrap();
        for _ in 0..100_000 {
            if vm.ip() == ip && vm.call_depth() == 0 {
                return;
            }
            vm.set_fuel(1);
            match vm.run().expect("step to the safepoint") {
                VmStatus::Yielded => {}
                other => panic!("unexpected status before the safepoint: {other:?}"),
            }
        }
        panic!("the safepoint call was not reached");
    }

    fn weak_source() -> &'static str {
        "local root = {}\nlocal child = {}\nroot.child = child\nlocal weak = {}\nlocal mode = {}\nmode.__mode = 'v'\nsetmetatable(weak, mode)\ndo\n  local orphan = {}\n  weak[1] = orphan\nend\nlocal t = {7.0}\nreturn 9.0\n"
    }

    fn weak_program() -> (vm::Program, usize) {
        let program = super::compile_source(weak_source());
        let alloc_index = super::import_index(&program, SAFEPOINT);
        let code = super::decode_vmbc(&program.code);
        let alloc_ip = code
            .iter()
            .filter(|(_, op, args)| *op == OpCode::Call && super::call_import(args) == alloc_index)
            .map(|(ip, _, _)| *ip)
            .next()
            .expect("one selected allocation");
        (program, alloc_ip)
    }

    fn orphan_present(vm: &mut vm::Vm) -> bool {
        let host = vm.host_context();
        let tables = crate::heap::live_tables(&host);
        let weak = tables
            .into_iter()
            .find(|table| crate::heap::number_edge_watch(&host, *table, 1.0).is_some());
        let Some(weak) = weak else {
            return false;
        };
        match crate::heap::number_edge_watch(&host, weak, 1.0) {
            Some(watch) => watch.value_slot.is_some(),
            None => false,
        }
    }

    fn pulse_state(vm: &mut vm::Vm) -> (HeapStats, u64, bool, bool, bool) {
        let mut host = vm.host_context();
        let stats = crate::heap::stats(&mut host).expect("stats");
        let progress = crate::heap::with_heap(&mut host, |heap| Ok(heap.safepoint_committed()))
            .expect("progress");
        let tail = crate::heap::saved_sweep_tail(&mut host).expect("tail");
        let mark = crate::heap::saved_mark_query(&host).is_some();
        let meter = crate::heap::copy_scan_meter(&mut host).expect("meter");
        (stats, progress, tail, mark, meter.node_slot_visits > 0)
    }

    // --- 15 packet roots plus the result are admitted and complete one cycle.
    let mut fifteen = String::new();
    for index in 0..15 {
        fifteen.push_str(&format!("local t{index} = {{}}\n"));
    }
    fifteen.push_str("local t = {7.0}\nreturn 9.0\n");
    let program = super::compile_source(&fifteen);
    assert_eq!(
        program
            .imports
            .iter()
            .filter(|import| import.name == SAFEPOINT)
            .count(),
        1,
        "fifteen visible roots plus the result are sealed"
    );
    let mut admitted = bind(program);
    assert_eq!(admitted.run().unwrap(), VmStatus::Halted);
    assert_eq!(admitted.stack(), &[Value::Float(9.0)]);
    {
        let mut host = admitted.host_context();
        let stats = crate::heap::stats(&mut host).expect("admitted stats");
        assert!(
            stats.node_slots <= 32 && stats.edge_slots <= 32,
            "the admitted fixture stays inside the preflight cap: {stats:?}"
        );
        assert_eq!(
            stats.collections, 1,
            "the automatic pulse completes exactly one cycle"
        );
        assert!(
            crate::heap::saved_mark_query(&host).is_none(),
            "no mark is left behind"
        );
        assert!(
            !crate::heap::saved_sweep_tail(&mut host).expect("tail"),
            "a no-dead-slot cycle publishes no tail"
        );
        assert_eq!(
            crate::heap::with_heap(&mut host, |heap| Ok(heap.safepoint_committed()))
                .expect("progress"),
            0,
            "the served pulse cleared the one-allocation window"
        );
    }

    // --- 16 packet roots plus the result refuse the sealed selection --------
    let mut sixteen = String::new();
    for index in 0..16 {
        sixteen.push_str(&format!("local t{index} = {{}}\n"));
    }
    sixteen.push_str("local t = {7.0}\nreturn 9.0\n");
    let program = super::compile_source(&sixteen);
    assert!(
        program
            .imports
            .iter()
            .all(|import| import.name != SAFEPOINT),
        "sixteen roots plus the result keep the ordinary constructor"
    );
    let mut refused = bind(program);
    assert_eq!(refused.run().unwrap(), VmStatus::Halted);
    assert_eq!(refused.stack(), &[Value::Float(9.0)]);
    {
        let mut host = refused.host_context();
        assert_eq!(
            crate::heap::stats(&mut host).expect("stats").collections,
            0,
            "the unsealed shape runs no scheduler cycle"
        );
        assert!(crate::heap::saved_mark_query(&host).is_none());
    }

    // --- direct-edge-room gate: refused even though the score is over ------
    let (program, alloc_ip) = weak_program();
    let mut edge_full = bind(program);
    run_to(&mut edge_full, alloc_ip);
    let live_before = {
        let host = edge_full.host_context();
        crate::heap::live_tables(&host).len()
    };
    {
        let mut host = edge_full.host_context();
        let root = crate::heap::live_tables(&host)[0];
        let limits =
            crate::heap::with_heap(&mut host, |heap| Ok(heap.limits_for_test())).expect("limits");
        let mut wrote = 0;
        for key in 100..(100 + i64::from(limits.edges) + 4) {
            if crate::heap::with_heap(&mut host, |heap| {
                heap.set_number_scalar(root, f64::from(key as i32), Value::Float(1.0))
            })
            .is_err()
            {
                break;
            }
            wrote += 1;
        }
        assert!(wrote > 0);
        assert!(
            !crate::heap::with_heap(&mut host, |heap| Ok(heap.safepoint_direct_edge_room()))
                .expect("edge room"),
            "the edge store is full before the safepoint"
        );
        // The room gate itself refuses; the count gate cannot be what refuses
        // this arm because the room check runs first.
        match crate::heap::with_heap(&mut host, |heap| Ok(heap.safepoint_pulse_preflight()))
            .expect("room preflight")
        {
            Err(crate::heap::HeapError::EdgeCapacity) => {}
            other => panic!("the direct-edge room gate must refuse first: {other:?}"),
        }
    }
    edge_full.set_fuel(1);
    assert_eq!(edge_full.run().unwrap(), VmStatus::Yielded);
    let (stats, progress, tail, mark, scanned) = pulse_state(&mut edge_full);
    assert_eq!(
        progress, 1,
        "the committed allocation keeps the pending trigger"
    );
    assert!(!tail && !mark && !scanned, "no pulse starts: {stats:?}");
    assert!(
        stats.live_nodes as usize > live_before,
        "the allocation is still committed: {stats:?}"
    );
    assert!(
        orphan_present(&mut edge_full),
        "the weak orphan is untouched"
    );

    // --- 31 to 32 slots with an empty free list is admitted -----------------
    let (program, alloc_ip) = weak_program();
    let mut grown = bind(program);
    run_to(&mut grown, alloc_ip);
    {
        let mut host = grown.host_context();
        while crate::heap::stats(&mut host).expect("stats").node_slots < 31 {
            crate::heap::with_heap(&mut host, LuaHeap::alloc).expect("grow to 31 slots");
        }
        while crate::heap::with_heap(&mut host, |heap| Ok(heap.free_slot_count()))
            .expect("free records")
            > 0
        {
            crate::heap::with_heap(&mut host, LuaHeap::alloc).expect("consume one free slot");
        }
        let stats = crate::heap::stats(&mut host).expect("stats");
        assert_eq!(stats.node_slots, 31, "the pre-call graph has 31 slots");
        let bound = crate::heap::with_heap(&mut host, |heap| Ok(heap.safepoint_work_bound()))
            .expect("work bound");
        assert_eq!(bound.slot_records, 31);
        let preflight =
            crate::heap::with_heap(&mut host, |heap| Ok(heap.safepoint_pulse_preflight()))
                .expect("31-slot preflight");
        assert!(
            preflight.is_ok(),
            "31 slots are inside the bound: {preflight:?}"
        );
        let _ = crate::heap::take_scan_meter(&mut host).expect("clear the setup meter");
    }
    grown.set_fuel(1);
    assert_eq!(grown.run().unwrap(), VmStatus::Yielded);
    let (stats, progress, tail, mark, scanned) = pulse_state(&mut grown);
    assert_eq!(
        stats.node_slots, 32,
        "the allocation grew the empty free list to 32 slots"
    );
    assert_eq!(
        progress, 0,
        "the post-commit 32-slot count was admitted and the pulse served"
    );
    let _ = (tail, mark, scanned);
    assert!(
        !orphan_present(&mut grown)
            || crate::heap::saved_sweep_tail(&mut grown.host_context()).expect("grown tail"),
        "the admitted pulse ran real work (weak clear or a saved tail)"
    );

    // --- a thirty-third slot is refused -------------------------------------
    let (program, alloc_ip) = weak_program();
    let mut too_many = bind(program);
    run_to(&mut too_many, alloc_ip);
    {
        let mut host = too_many.host_context();
        while crate::heap::stats(&mut host).expect("stats").node_slots < 32 {
            crate::heap::with_heap(&mut host, LuaHeap::alloc).expect("grow to 32 slots");
        }
        while crate::heap::with_heap(&mut host, |heap| Ok(heap.free_slot_count()))
            .expect("free records")
            > 0
        {
            crate::heap::with_heap(&mut host, LuaHeap::alloc).expect("consume one free slot");
        }
        let stats = crate::heap::stats(&mut host).expect("stats");
        assert_eq!(stats.node_slots, 32);
        let preflight =
            crate::heap::with_heap(&mut host, |heap| Ok(heap.safepoint_pulse_preflight()))
                .expect("32-slot preflight");
        assert!(preflight.is_ok(), "32 slots are admitted: {preflight:?}");
        let _ = crate::heap::take_scan_meter(&mut host).expect("clear the setup meter");
    }
    too_many.set_fuel(1);
    assert_eq!(too_many.run().unwrap(), VmStatus::Yielded);
    let (stats, progress, tail, mark, scanned) = pulse_state(&mut too_many);
    assert_eq!(
        stats.node_slots, 33,
        "the allocation added the thirty-third slot"
    );
    assert_eq!(
        progress, 1,
        "the 33-slot preflight refused and kept the pending trigger"
    );
    assert!(
        !tail && !mark && !scanned,
        "the slot bound refuses before a scan: {stats:?}"
    );
    assert!(
        orphan_present(&mut too_many),
        "the weak orphan is untouched"
    );

    // --- 32-edge refusal: cleared weak gaps still occupy the edge bound -----
    let (program, alloc_ip) = weak_program();
    let mut gaps = bind(program);
    run_to(&mut gaps, alloc_ip);
    let edge_records_before = {
        let mut host = gaps.host_context();
        let weak = crate::heap::live_tables(&host)
            .into_iter()
            .find(|table| crate::heap::number_edge_watch(&host, *table, 1.0).is_some())
            .expect("the weak owner");
        // Root every current live table so the preparation keeps the packet
        // roots and the weak owner; the one unrooted value below is swept and
        // its forty weak value edges stay as occupied gaps.
        let roots = crate::heap::live_tables(&host);
        let width = u32::try_from(roots.len()).expect("root width");
        let frame = crate::heap::with_heap(&mut host, |heap| heap.enter_roots(width))
            .expect("one root frame");
        for (index, table) in roots.iter().enumerate() {
            crate::heap::with_heap(&mut host, |heap| {
                heap.write_root(frame, u32::try_from(index).expect("root index"), *table)
            })
            .expect("root one live table");
        }
        // One unrooted value table behind forty weak keys: forty value edges
        // clear into gaps, and only one extra physical slot exists.
        let value =
            crate::heap::with_heap(&mut host, LuaHeap::alloc).expect("one unrooted weak value");
        for key in 10..50 {
            crate::heap::with_heap(&mut host, |heap| {
                heap.set_number_edge(weak, f64::from(key), value)
            })
            .expect("one weak value edge");
        }
        crate::heap::collect(&mut host).expect("one preparation cycle");
        let stats = crate::heap::stats(&mut host).expect("stats");
        let bound = crate::heap::with_heap(&mut host, |heap| Ok(heap.safepoint_work_bound()))
            .expect("work bound");
        assert!(
            stats.node_slots <= 32,
            "the slot component is in bound: {stats:?}"
        );
        assert!(
            bound.edge_records > 32,
            "cleared gaps stay in the edge bound: {bound:?}"
        );
        assert!(
            crate::heap::with_heap(&mut host, |heap| Ok(heap.safepoint_direct_edge_room()))
                .expect("edge room"),
            "the direct-edge room gate is open; only the count bound refuses"
        );
        match crate::heap::with_heap(&mut host, |heap| Ok(heap.safepoint_pulse_preflight()))
            .expect("edge-count preflight")
        {
            Err(crate::heap::HeapError::MarkDenied) => {}
            other => panic!("the 32-edge count bound must refuse: {other:?}"),
        }
        let _ = crate::heap::take_scan_meter(&mut host).expect("clear the preparation meter");
        bound.edge_records
    };
    gaps.set_fuel(1);
    assert_eq!(gaps.run().unwrap(), VmStatus::Yielded);
    let (stats, progress, tail, mark, scanned) = pulse_state(&mut gaps);
    assert_eq!(progress, 1);
    assert!(
        !tail && !mark && !scanned,
        "the edge bound refuses before a scan"
    );
    assert_eq!(
        stats.edge_slots, edge_records_before,
        "the refusal advances no edge record"
    );
}

#[test]
fn strict_source_finalizer_bracket_reaches_the_callback() {
    use vm::{HostParamPassing, HostTypeSchema, ValueType};

    fn assert_import(
        program: &vm::Program,
        index: usize,
        name: &str,
        params: &[(&str, HostTypeSchema)],
        result: (ValueType, HostTypeSchema),
    ) {
        let import = &program.imports[index];
        let schema = program.host_import_schemas()[index].as_ref().unwrap();
        assert_eq!(
            (
                import.name.as_str(),
                usize::from(import.arity),
                import.return_type
            ),
            (name, params.len(), result.0)
        );
        assert_eq!(schema.name, name);
        assert_eq!(schema.return_type, result.1);
        assert_eq!(schema.fingerprint.as_u64(), 0x4d4e_d1ac_8a4d_eade);
        assert_eq!(
            schema
                .params
                .iter()
                .map(|p| (p.name.as_str(), p.schema.clone(), p.passing))
                .collect::<Vec<_>>(),
            params
                .iter()
                .map(|(name, ty)| (*name, ty.clone(), HostParamPassing::Value))
                .collect::<Vec<_>>()
        );
    }

    for (file, completes) in [
        ("finalizer-invoke.lua", false),
        ("finalizer-complete.lua", true),
    ] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/luajit/strict-userdata")
            .join(file);
        let compiled =
            vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
                .unwrap();
        let program = compiled.program.with_local_count(compiled.locals);
        // These are the existing issue/completion imports, not new bracket imports.
        assert_eq!(program.imports.len(), if completes { 10 } else { 9 });
        assert_import(
            &program,
            8,
            "lua_internal::issue_rooted_finalizer",
            &[("id", HostTypeSchema::Float)],
            (
                ValueType::Callable,
                HostTypeSchema::Callable {
                    params: vec![HostTypeSchema::Float],
                    result: Box::new(HostTypeSchema::Bytes),
                },
            ),
        );
        if completes {
            assert_import(
                &program,
                9,
                "lua_internal::complete_rooted_finalizer",
                &[
                    ("id", HostTypeSchema::Float),
                    ("result", HostTypeSchema::Bytes),
                ],
                (ValueType::Null, HostTypeSchema::Null),
            );
        }
        let entry = program.script_functions[0].entry_ip as usize;
        let callable_slot = usize::from(program.root_callable_bindings[0].local_slot);
        let param_slot = usize::from(program.callable_prototypes[0].parameter_slots[0]);
        let mut guest = vm::Vm::new_with_jit_config(
            program.clone(),
            vm::JitConfig {
                enabled: false,
                ..Default::default()
            },
        );
        let mut registry = vm::HostFunctionRegistry::empty();
        crate::host_owner::register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut guest).unwrap();
        guest.set_fuel_check_interval(1).unwrap();
        guest.set_fuel(1);
        let state = |guest: &mut vm::Vm| {
            crate::heap::with_heap(&mut guest.host_context(), |heap| {
                Ok((
                    heap.scheduler_state().threshold,
                    heap.scheduler_finalizer_open(),
                ))
            })
            .unwrap()
        };
        let mut handed_off = None;
        let mut published = false;
        let mut staged = false;
        for _ in 0..256 {
            assert_eq!(
                crate::host_owner::Collection::run_vm(&mut guest, None).unwrap(),
                VmStatus::Yielded
            );
            assert_eq!(guest.last_yield_reason(), Some(vm::VmYieldReason::Fuel));
            if let Some((action, _)) = crate::host_owner::finalizer_handoff(&guest.host_context()) {
                let vm::Value::Callable(issued) = &guest.locals()[callable_slot] else {
                    panic!("root callable")
                };
                let issued = std::sync::Arc::clone(issued);
                handed_off = Some((
                    action.userdata,
                    guest.locals().len(),
                    issued,
                    state(&mut guest).0,
                ));
            } else if let Some((_, _, issued, _)) = &handed_off {
                staged |= matches!(guest.stack(), [vm::Value::Callable(callable), vm::Value::Float(id)]
                    if *id == 0.0 && std::sync::Arc::ptr_eq(issued, callable));
            } else if guest
                .host_context()
                .scope_state::<crate::heap::LuaHeap>()
                .is_some()
            {
                published |=
                    crate::heap::pending_finalizer_published_count(&mut guest.host_context())
                        .unwrap()
                        == 1;
            }
            if guest.ip() == entry && guest.call_depth() == 1 {
                break;
            }
            guest.recharge_fuel(1).unwrap();
        }
        assert_eq!((guest.ip(), guest.call_depth()), (entry, 1));
        let (userdata, root_width, _, outer) =
            handed_off.expect("the callback must follow a real handoff");
        assert!(published && staged);
        assert_eq!(
            guest.locals()[root_width + param_slot],
            vm::Value::Float(0.0)
        );
        assert_eq!(
            crate::host_owner::userdata_local_tokens(&guest.host_context())[&0],
            userdata
        );
        assert!(crate::host_owner::finalizer_handoff(&guest.host_context()).is_none());
        assert_eq!(
            state(&mut guest),
            (crate::heap::LJ_MAX_MEM, true),
            "strict source callback threshold"
        );

        let mut completed_before_halt = false;
        let mut halted = false;
        for _ in 0..256 {
            guest.recharge_fuel(1).unwrap();
            match crate::host_owner::Collection::run_vm(&mut guest, None).unwrap() {
                VmStatus::Halted => {
                    halted = true;
                    break;
                }
                VmStatus::Yielded => {
                    assert_eq!(guest.last_yield_reason(), Some(vm::VmYieldReason::Fuel));
                    if crate::host_owner::finalizer_completion_state(&guest.host_context())
                        == Some("Completed")
                    {
                        completed_before_halt = true;
                        assert_eq!(state(&mut guest), (outer, false));
                    } else {
                        assert_eq!(state(&mut guest), (crate::heap::LJ_MAX_MEM, true));
                    }
                }
                status => panic!("unexpected {status:?}"),
            }
        }
        assert!(halted);
        assert!(guest.stack().is_empty());
        assert_eq!(completed_before_halt, completes);
        assert_eq!(state(&mut guest), (outer, false));

        let mut disabled = vm::Vm::new(program);
        registry.bind_vm_cached(&mut disabled).unwrap();
        crate::host_owner::install(&mut disabled, crate::host_owner::Collection::Disabled).unwrap();
        let refused = crate::host_owner::Collection::run_vm(&mut disabled, None).unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("finalizer collection is disabled"),
            "{refused:?}"
        );
        assert!(!state(&mut disabled).1);
    }
}

/// A real `.lua` callback executes the admitted literal run-control statement
/// (`collectgarbage('stop')`) through the ordinary host surface immediately
/// before it returns the sealed completion envelope. Completion restores the
/// dispatch-time threshold, so the running outer scheduler is observable again.
#[test]
fn strict_source_finalizer_callback_run_control_stops_the_scheduler() {
    use vm::{HostTypeSchema, ValueType};

    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-userdata/finalizer-run-control.lua");
    let compiled =
        vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap()).unwrap();
    let program = compiled.program.with_local_count(compiled.locals);
    // The callback body adds exactly one host surface: the absent-option call
    // the planner admits for a finalizer run-control statement.
    assert_eq!(program.imports.len(), 11);
    let control = program
        .imports
        .iter()
        .position(|import| import.name == "lua_internal::collectgarbage_option_absent")
        .expect("the callback run-control import");
    assert_eq!(usize::from(program.imports[control].arity), 1);
    assert_eq!(program.imports[control].return_type, ValueType::Unknown);
    let schema = program.host_import_schemas()[control].as_ref().unwrap();
    assert_eq!(
        schema
            .params
            .iter()
            .map(|p| (p.name.as_str(), &p.schema))
            .collect::<Vec<_>>(),
        [("option", &HostTypeSchema::String)]
    );
    assert_eq!(schema.return_type, HostTypeSchema::Unknown);

    let entry = program.script_functions[0].entry_ip as usize;
    let callable_slot = usize::from(program.root_callable_bindings[0].local_slot);
    let param_slot = usize::from(program.callable_prototypes[0].parameter_slots[0]);
    let mut guest = vm::Vm::new_with_jit_config(
        program.clone(),
        vm::JitConfig {
            enabled: false,
            ..Default::default()
        },
    );
    let mut registry = vm::HostFunctionRegistry::empty();
    crate::host_owner::register(&mut registry).unwrap();
    registry.bind_vm_cached(&mut guest).unwrap();
    guest.set_fuel_check_interval(1).unwrap();
    guest.set_fuel(1);
    let state = |guest: &mut vm::Vm| {
        crate::heap::with_heap(&mut guest.host_context(), |heap| {
            Ok((heap.scheduler_state(), heap.scheduler_finalizer_open()))
        })
        .unwrap()
    };
    let mut handed_off = None;
    let mut published = false;
    let mut staged = false;
    for _ in 0..256 {
        assert_eq!(
            crate::host_owner::Collection::run_vm(&mut guest, None).unwrap(),
            VmStatus::Yielded
        );
        assert_eq!(guest.last_yield_reason(), Some(vm::VmYieldReason::Fuel));
        if let Some((action, _)) = crate::host_owner::finalizer_handoff(&guest.host_context()) {
            let vm::Value::Callable(issued) = &guest.locals()[callable_slot] else {
                panic!("root callable")
            };
            let issued = std::sync::Arc::clone(issued);
            handed_off = Some((
                action.userdata,
                guest.locals().len(),
                issued,
                state(&mut guest).0,
            ));
        } else if let Some((_, _, issued, _)) = &handed_off {
            staged |= matches!(guest.stack(), [vm::Value::Callable(callable), vm::Value::Float(id)]
                if *id == 0.0 && std::sync::Arc::ptr_eq(issued, callable));
        } else if guest
            .host_context()
            .scope_state::<crate::heap::LuaHeap>()
            .is_some()
        {
            published |=
                crate::heap::pending_finalizer_published_count(&mut guest.host_context()).unwrap()
                    == 1;
        }
        if guest.ip() == entry && guest.call_depth() == 1 {
            break;
        }
        guest.recharge_fuel(1).unwrap();
    }
    assert_eq!((guest.ip(), guest.call_depth()), (entry, 1));
    let (userdata, root_width, _, outer) = handed_off.expect("the callback must follow a real handoff");
    assert!(published && staged);
    assert_eq!(
        guest.locals()[root_width + param_slot],
        vm::Value::Float(0.0)
    );
    assert_eq!(
        crate::host_owner::userdata_local_tokens(&guest.host_context())[&0],
        userdata
    );
    assert!(crate::host_owner::finalizer_handoff(&guest.host_context()).is_none());
    let inside = crate::heap::SchedulerState {
        threshold: crate::heap::LJ_MAX_MEM,
        ..outer
    };
    assert_eq!(
        state(&mut guest),
        (inside, true),
        "strict source callback threshold"
    );
    assert!(
        !outer.stopped(),
        "the dispatch-time outer scheduler was running"
    );

    let mut control_entered = false;
    let mut control_returned = false;
    let mut completed_before_halt = false;
    let mut halted = false;
    for _ in 0..256 {
        guest.recharge_fuel(1).unwrap();
        match crate::host_owner::Collection::run_vm(&mut guest, None).unwrap() {
            VmStatus::Halted => {
                halted = true;
                break;
            }
            VmStatus::Yielded => {
                assert_eq!(guest.last_yield_reason(), Some(vm::VmYieldReason::Fuel));
                if matches!(guest.stack(), [vm::Value::String(text)] if text.as_str() == "stop") {
                    control_entered = true;
                } else if control_entered
                    && matches!(guest.stack(), [vm::Value::Float(value)] if *value == 0.0)
                {
                    control_returned = true;
                }
                if crate::host_owner::finalizer_completion_state(&guest.host_context())
                    == Some("Completed")
                {
                    completed_before_halt = true;
                    assert_eq!(state(&mut guest), (outer, false));
                } else {
                    assert_eq!(state(&mut guest), (inside, true));
                }
            }
            status => panic!("unexpected {status:?}"),
        }
    }
    assert!(control_entered && control_returned, "the literal option must run");
    assert!(halted);
    assert!(guest.stack().is_empty());
    assert!(completed_before_halt);
    let completed = state(&mut guest);
    assert_eq!(
        completed,
        (outer, false),
        "completion restores the dispatch-time threshold and closes the bracket"
    );
    assert!(
        !completed.0.stopped(),
        "the restored outer scheduler is running"
    );
    assert!(!completed.1, "the finalizer bracket must close");
    println!(
        "run-control stop: outer stopped={} threshold={} -> completed stopped={} threshold={}",
        outer.stopped(),
        outer.threshold,
        completed.0.stopped(),
        completed.0.threshold
    );
}

/// The strict source form of the scheduler options reaches the same engine as
/// the owner helper: a real `.lua` file spells `collectgarbage('stop')`,
/// `('restart')`, `('setpause', n)`, `('setstepmul', n)`, `('isrunning')`,
/// `('collect')` and `('step', n)` as statements, and their side effects are
/// visible in scheduler state and weak clearing.
#[test]
fn strict_scheduler_source_options_reach_the_same_engine() {
    use vm::{Value, VmStatus};

    const OPTION: &str = crate::host_owner::GC_OPTION;
    const OPTION_ABSENT: &str = crate::host_owner::GC_OPTION_ABSENT;
    const SAFEPOINT: &str = "lua_internal::new_table_at_safepoint";

    fn bind(program: vm::Program) -> vm::Vm {
        let mut vm = vm::Vm::new(program);
        let mut registry = vm::HostFunctionRegistry::empty();
        crate::host_owner::register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut vm).unwrap();
        crate::host_owner::install(&mut vm, crate::host_owner::Collection::Enabled).unwrap();
        vm
    }

    /// One weak owner whose single weak value is unrooted, then the options,
    /// then one sealed safepoint allocation. The terminal scalar keeps the
    /// allocation-safepoint seal selected; the scheduler effects are observed
    /// through the heap instead of the returned value.
    fn source(options: &str) -> String {
        format!(
            "local root = {{}}\nlocal child = {{}}\nroot.child = child\n\
             local weak = {{}}\nlocal mode = {{}}\nmode.__mode = 'v'\n\
             setmetatable(weak, mode)\n\
             {options}do\n  local orphan = {{}}\n  weak[1] = orphan\nend\n\
             local t = {{7.0}}\nreturn 9.0\n"
        )
    }

    fn orphan_present(vm: &mut vm::Vm) -> bool {
        let host = vm.host_context();
        let tables = crate::heap::live_tables(&host);
        let weak = tables
            .into_iter()
            .find(|table| crate::heap::number_edge_watch(&host, *table, 1.0).is_some());
        match weak {
            Some(weak) => match crate::heap::number_edge_watch(&host, weak, 1.0) {
                Some(watch) => watch.value_slot.is_some(),
                None => false,
            },
            None => false,
        }
    }

    fn scheduler(vm: &mut vm::Vm) -> crate::heap::SchedulerState {
        let mut host = vm.host_context();
        crate::heap::with_heap(&mut host, |heap| Ok(heap.scheduler_state()))
            .expect("scheduler record")
    }

    fn run(source: &str, import: &str, arity: u8) -> vm::Vm {
        let program = super::compile_source(source);
        let imports: Vec<(String, u8)> = program
            .imports
            .iter()
            .map(|entry| (entry.name.clone(), entry.arity))
            .collect();
        assert_eq!(
            program
                .imports
                .iter()
                .filter(|entry| entry.name == import)
                .map(|entry| entry.arity)
                .collect::<Vec<_>>(),
            [arity],
            "the source option projects exactly one private import of the expected arity: {imports:?}"
        );
        assert_eq!(
            program
                .imports
                .iter()
                .filter(|entry| entry.name == SAFEPOINT)
                .count(),
            1,
            "the sealed allocation constructor is still projected: {imports:?}"
        );
        let mut vm = bind(program);
        assert_eq!(
            vm.run()
                .unwrap_or_else(|error| panic!("run failed for {source:?}: {error}")),
            VmStatus::Halted
        );
        assert_eq!(vm.stack(), &[Value::Float(9.0)]);
        vm
    }

    // --- stop: the due automatic pulse is prevented ----------------------
    let mut stopped = run(
        &source("do\n  collectgarbage('stop')\nend\n"),
        OPTION_ABSENT,
        1,
    );
    assert!(orphan_present(&mut stopped), "the weak edge is intact");
    assert_eq!(scheduler(&mut stopped).threshold, crate::heap::LJ_MAX_MEM);
    assert_eq!(
        crate::heap::stats(&mut stopped.host_context())
            .expect("stopped stats")
            .collections,
        0,
        "stop prevents the automatic pulse"
    );

    // --- restart(0): the automatic pulse returns --------------------------
    let mut restarted = run(
        &source("do\n  collectgarbage('stop')\nend\ndo\n  collectgarbage('restart', 0.0)\nend\n"),
        OPTION,
        2,
    );
    assert!(
        !orphan_present(&mut restarted),
        "restart restores the due pulse and the weak clear is published"
    );
    assert!(
        crate::heap::saved_sweep_tail(&mut restarted.host_context()).expect("restarted tail"),
        "the restored pulse publishes and saves its Release tail"
    );
    assert_ne!(scheduler(&mut restarted).threshold, crate::heap::LJ_MAX_MEM);

    // --- restart: the absent data argument is the zero the spec defaults ---
    let mut restarted_absent = run(
        &source("do\n  collectgarbage('stop')\nend\ndo\n  collectgarbage('restart')\nend\n"),
        OPTION_ABSENT,
        1,
    );
    assert!(
        !orphan_present(&mut restarted_absent),
        "restart with no data restores the due pulse and publishes the weak clear"
    );
    assert_ne!(
        scheduler(&mut restarted_absent).threshold,
        crate::heap::LJ_MAX_MEM
    );

    // --- setpause: the stored value is the new pause ----------------------
    let mut paused = run(
        &source("do\n  collectgarbage('setpause', 400.0)\nend\n"),
        OPTION,
        2,
    );
    assert_eq!(scheduler(&mut paused).pause, 400, "setpause stored 400");
    assert!(!orphan_present(&mut paused), "the pulse still runs");

    // --- setstepmul: a ten-visit ceiling parks the pulse ------------------
    let mut limited = run(
        &source("do\n  collectgarbage('setstepmul', 1.0)\nend\n"),
        OPTION,
        2,
    );
    assert_eq!(scheduler(&mut limited).stepmul, 1, "setstepmul stored 1");
    assert!(
        orphan_present(&mut limited),
        "a ten-visit ceiling cannot clear the orphan"
    );
    assert!(
        crate::heap::saved_mark_query(&limited.host_context()).is_some(),
        "the bounded pulse parks a real saved mark"
    );

    // --- collect: the source statement settles before any later allocation --
    // The settlement is read at its own boundary, not after the run: the fuel
    // check pauses on the instruction immediately before the sealed
    // allocation that follows the source statement, so the record belongs to
    // the collect alone and no later allocation can have touched it. Only
    // then is one allocation allowed to cross the safepoint, which must not
    // fire the automatic pulse. A served pulse resets the committed-allocation
    // counter to zero, so a counter of one proves the trigger was kept and
    // the settled threshold suppressed the pulse; no cycle and no scan work
    // may appear either.
    fn collect_boundary(source: &str) -> vm::Vm {
        use vm::{OpCode, VmStatus};

        let program = super::compile_source(source);
        let imports: Vec<(&str, u8)> = program
            .imports
            .iter()
            .map(|entry| (entry.name.as_str(), entry.arity))
            .collect();
        assert_eq!(
            program
                .imports
                .iter()
                .filter(|entry| entry.name == "lua_internal::collect")
                .map(|entry| entry.arity)
                .collect::<Vec<_>>(),
            [1],
            "the source collect projects exactly one private import: {imports:?}"
        );
        assert_eq!(
            program
                .imports
                .iter()
                .filter(|entry| entry.name == SAFEPOINT)
                .count(),
            1,
            "the sealed allocation constructor is still projected: {imports:?}"
        );
        let safepoint = super::import_index(&program, SAFEPOINT);
        let code = super::decode_vmbc(&program.code);
        let boundary = code
            .iter()
            .find(|(_, op, args)| *op == OpCode::Call && super::call_import(args) == safepoint)
            .map(|(ip, _, _)| *ip)
            .unwrap_or_else(|| panic!("the sealed allocation call is not projected: {imports:?}"));
        let mut last = None;
        for fuel in 1..=u64::try_from(code.len()).expect("instruction count") {
            let mut vm = bind(program.clone());
            vm.set_fuel_check_interval(1)
                .expect("one-instruction fuel checks");
            vm.set_fuel(fuel);
            let status = vm.run().unwrap();
            if status == VmStatus::Yielded && vm.ip() == boundary {
                return vm;
            }
            last = Some((fuel, status, vm.ip()));
        }
        panic!(
            "no fuel budget paused immediately before the sealed allocation at {boundary}: {last:?}"
        );
    }

    let collecting = "local root = {}\nlocal child = {}\nroot.child = child\n\
         local weak = {}\nlocal mode = {}\nmode.__mode = 'v'\n\
         setmetatable(weak, mode)\ndo\n  local orphan = {}\n  weak[1] = orphan\nend\n\
         collectgarbage('collect')\nlocal t = {7.0}\nreturn 9.0\n";
    let mut collected = collect_boundary(collecting);
    assert!(
        !orphan_present(&mut collected),
        "the source collect clears the weak orphan through the same engine"
    );
    let settled = scheduler(&mut collected);
    let expected = ((settled.estimate / 100) as u32).wrapping_mul(settled.pause) as u64;
    assert_eq!(
        settled.threshold, expected,
        "collect settles exactly (estimate/100)*pause with a u32-wrapped product: {settled:?}"
    );
    assert_ne!(settled.threshold, 0, "collect settles a non-zero threshold");
    assert_ne!(
        settled.threshold,
        crate::heap::LJ_MAX_MEM,
        "collect leaves the scheduler running"
    );
    assert_eq!(settled.debt, 0, "completion clears debt: {settled:?}");
    assert!(
        !crate::heap::saved_sweep_tail(&mut collected.host_context()).expect("collected tail"),
        "the full source collect finished its tail before the boundary"
    );
    assert_eq!(
        crate::heap::saved_mark_query(&collected.host_context()),
        None,
        "a completed collect leaves no saved mark"
    );
    assert!(
        crate::heap::with_heap(&mut collected.host_context(), |heap| Ok(
            heap.scheduler_release_accounting()
        ))
        .unwrap()
            == (0, false),
        "a completed collect leaves no pending close batch"
    );

    // --- one allocation crosses the safepoint without a second pulse -------
    let boundary_stats = crate::heap::stats(&mut collected.host_context()).expect("boundary stats");
    let boundary_meter =
        crate::heap::copy_scan_meter(&mut collected.host_context()).expect("boundary meter");
    collected.clear_fuel();
    assert_eq!(
        collected.run().expect("the sealed allocation resumes"),
        vm::VmStatus::Halted,
        "the sealed allocation resumes to the halted tail"
    );
    assert_eq!(collected.stack(), &[vm::Value::Float(9.0)]);
    assert_eq!(
        crate::heap::with_heap(&mut collected.host_context(), |heap| Ok(
            heap.safepoint_committed()
        ))
        .expect("commit counter"),
        1,
        "the one post-collect allocation commits without advancing the pulse; a served pulse resets this counter"
    );
    let after_stats = crate::heap::stats(&mut collected.host_context()).expect("post stats");
    assert_eq!(
        after_stats.collections, boundary_stats.collections,
        "no new cycle completed after the collect: {after_stats:?}"
    );
    assert_eq!(
        after_stats.collections, 1,
        "the source collect reported exactly one cycle"
    );
    assert_eq!(
        crate::heap::take_scan_meter(&mut collected.host_context()).expect("post meter"),
        boundary_meter,
        "no automatic pulse or mark work ran between the collect and the one post-collect allocation"
    );
    assert!(
        !crate::heap::saved_sweep_tail(&mut collected.host_context()).expect("post tail"),
        "the crossing allocation publishes no tail"
    );

    // --- step reaches the same engine as the helper -----------------------
    // The statement runs a real cycle, so its settled threshold suppresses the
    // automatic pulse at the later sealed allocation; the orphan declared
    // after the step therefore stays reachable only weakly and is not cleared.
    let step_source = source("do\n  collectgarbage('step', 400.0)\nend\n");
    let step_program = super::compile_source(&step_source);
    let step_imports: Vec<(&str, u8)> = step_program
        .imports
        .iter()
        .map(|entry| (entry.name.as_str(), entry.arity))
        .collect();
    assert_eq!(
        step_program
            .imports
            .iter()
            .filter(|entry| entry.name == "lua_internal::collectgarbage_step")
            .map(|entry| entry.arity)
            .collect::<Vec<_>>(),
        [2],
        "the source step projects exactly one private two-argument import: {step_imports:?}"
    );
    assert_eq!(
        step_program
            .imports
            .iter()
            .filter(|entry| entry.name == SAFEPOINT)
            .count(),
        1,
        "the sealed allocation constructor is still projected: {step_imports:?}"
    );
    let mut stepped = bind(step_program);
    assert_eq!(
        stepped
            .run()
            .unwrap_or_else(|error| panic!("step source run failed: {error}")),
        VmStatus::Halted
    );
    assert_eq!(stepped.stack(), &[Value::Float(9.0)]);
    assert_eq!(
        crate::heap::stats(&mut stepped.host_context())
            .expect("stepped stats")
            .collections,
        1,
        "the source step completed exactly one cycle"
    );
    let step_record = scheduler(&mut stepped);
    assert_ne!(
        step_record.threshold,
        crate::heap::LJ_MAX_MEM,
        "the source step leaves the scheduler running: {step_record:?}"
    );
    assert!(
        orphan_present(&mut stepped),
        "the post-step threshold suppresses the automatic pulse, so the later orphan is not cleared"
    );

    for options in [
        "do\n  collectgarbage('restart', -1.0)\nend\n",
        "do\n  collectgarbage('setpause', -200.0)\nend\n",
        "do\n  collectgarbage('setstepmul', -1.0)\nend\n",
    ] {
        let negative = source(options);
        let error = super::plan_error(&negative);
        assert_eq!(error.phase, super::plan::Phase::Plan);
        assert!(
            format!("{error}").contains("negative"),
            "negative scheduler literals are refused at Plan: {error}"
        );
    }

    // --- isrunning: read-only statement keeps the engine running ----------
    let running = run(
        &source("do\n  collectgarbage('isrunning')\nend\n"),
        OPTION_ABSENT,
        1,
    );
    assert_eq!(running.stack(), &[Value::Float(9.0)]);

    // --- the unchanged neighbour keeps its original halt ------------------
    let neighbour = super::compile_source("local t = {7.0}\nreturn 9.0\n");
    assert!(
        neighbour
            .imports
            .iter()
            .all(|entry| entry.name != OPTION && entry.name != OPTION_ABSENT),
        "an unchanged neighbour projects no scheduler option import"
    );
    let mut untouched = bind(neighbour);
    assert_eq!(untouched.run().expect("neighbour runs"), VmStatus::Halted);
    assert_eq!(untouched.stack(), &[Value::Float(9.0)]);
}

#[test]
fn strict_gc_float_source_data_reaches_the_owner() {
    let pause_after_halt = |operand: &str| {
        let source = format!("do\n  collectgarbage('setpause', {operand})\nend\n");
        let program = super::compile_source(&source);
        let mut vm = vm::Vm::new(program);
        // Bind the production owner from the same module tree as the observer.
        let mut registry = vm::HostFunctionRegistry::empty();
        crate::host_owner::register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut vm).unwrap();
        crate::host_owner::install(&mut vm, crate::host_owner::Collection::Enabled).unwrap();
        assert_eq!(vm.run().unwrap(), VmStatus::Halted, "{source}");
        let host = vm.host_context();
        let heap = host
            .scope_state::<crate::heap::LuaHeap>()
            .expect("installed owner heap after Halt");
        heap.scheduler_state().pause as i32
    };

    for (operand, expected) in [
        ("16.75", 16),
        ("2147483647.9", i32::MAX),
        ("2147483648.0", i32::MIN),
        ("1e309", i32::MIN),
    ] {
        assert_eq!(pause_after_halt(operand), expected, "pause for {operand}");
    }
    assert_eq!(
        pause_after_halt("2147483648.0"),
        pause_after_halt("'2147483648.0'")
    );

    let negative = "do\n  collectgarbage('setpause', -2147483649.0)\nend\n";
    let error = super::plan_error(negative);
    assert_eq!(error.phase, super::Phase::Plan, "{error}");
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedCall {
            shape: "negative collectgarbage argument"
        },
        "{error}"
    );
}

#[test]
fn strict_gc_pacing_setter_returns_previous_value_and_updates_scheduler() {
    use crate::{heap, host_owner};
    use vm::{OpCode, Value, Vm};

    for (mode, seed, previous) in [
        ("setpause", None, 200),
        ("setpause", Some(200), 200),
        ("setpause", Some(171), 171),
        ("setstepmul", None, 200),
        ("setstepmul", Some(200), 200),
        ("setstepmul", Some(171), 171),
        ("setstepmul", Some(0), 0),
        ("setpause", Some(i32::MAX), i32::MAX),
    ] {
        let prefix = seed.map_or_else(String::new, |seed| {
            format!("collectgarbage('{mode}', {seed})\n")
        });
        let source = format!("{prefix}return collectgarbage('{mode}', 19)\n");
        let program = super::compile_source(&source);
        let option = super::import_index(&program, host_owner::GC_OPTION);
        let finish = super::import_index(&program, "lua_internal::return_scalar");
        assert_eq!(program.imports[option].arity, 2);
        let instructions = super::decode_vmbc(&program.code);
        let calls: Vec<_> = instructions
            .iter()
            .filter(|(_, op, _)| *op == OpCode::Call)
            .map(|(_, _, args)| (super::call_import(args), args[2]))
            .collect();
        let expected_calls = if seed.is_some() {
            vec![(option, 2), (option, 2), (finish, 1)]
        } else {
            vec![(option, 2), (finish, 1)]
        };
        assert_eq!(calls, expected_calls, "{source}");
        assert!(instructions.windows(2).any(|pair| {
            let [(_, OpCode::Call, setter), (_, OpCode::Call, return_scalar)] = pair else {
                return false;
            };
            super::call_import(setter) == option && super::call_import(return_scalar) == finish
        }));

        let mut vm = Vm::new(program);
        let mut registry = vm::HostFunctionRegistry::empty();
        host_owner::register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut vm).unwrap();
        host_owner::install(&mut vm, host_owner::Collection::Enabled).unwrap();
        let observe = |vm: &mut Vm| {
            let mut host = vm.host_context();
            let state = heap::with_heap(&mut host, |heap| Ok(heap.scheduler_state())).unwrap();
            let collections = heap::stats(&mut host).unwrap().collections;
            (state, collections)
        };
        let (before, collections_before) = observe(&mut vm);
        assert_eq!(vm.run().unwrap(), VmStatus::Halted, "{source}");
        assert_eq!(vm.stack(), &[Value::Float(f64::from(previous))], "{source}");
        let (after, collections_after) = observe(&mut vm);
        let mut expected = before;
        if mode == "setpause" {
            expected.pause = 19;
        } else {
            expected.stepmul = 19;
        }
        assert_eq!(
            after, expected,
            "only the selected option changes: {source}"
        );
        assert_eq!(collections_after, collections_before, "{source}");
    }
}

#[test]
fn strict_gc_pacing_return_preserves_other_value_refusals() {
    let tail = "collectgarbage('setpause', 19)";
    for (prefix, call) in [
        ("", "collectgarbage('setpause', '19')"),
        ("", "collectgarbage('setstepmul', 19.0)"),
        ("", "collectgarbage('setpause', 019)"),
        ("", "collectgarbage('setstepmul', 2147483648)"),
        ("", "collectgarbage('setpause')"),
        ("", "collectgarbage('setpause', nil)"),
        ("", "collectgarbage('stop', 19)"),
        ("collectgarbage('setstepmul', 171)\n", tail),
        ("collectgarbage('setpause', '171')\n", tail),
        (
            "collectgarbage('setpause', 171)\ncollectgarbage('setpause', 72)\n",
            tail,
        ),
        ("local a = {}\nlocal b = {}\n", "setmetatable(a, b)"),
    ] {
        assert_planner_refusal(
            &format!("{prefix}return {call}\n"),
            call,
            PlanErrorKind::UnsupportedExpression {
                shape: "call not admitted as a return value",
            },
        );
    }
}

#[test]
fn strict_restart_numeric_minus_one_reuses_pause_scaled_threshold() {
    use crate::{heap, host_owner};
    use vm::{OpCode, Value};

    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-restart-minus-one.lua");
    let program =
        vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
            .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
            .program;

    fn observe(program: vm::Program, data: Option<Value>) -> (u64, u64) {
        let import = super::import_index(
            &program,
            if data.is_some() {
                host_owner::GC_OPTION
            } else {
                host_owner::GC_OPTION_ABSENT
            },
        );
        let (restart, _, operands) = super::decode_vmbc(&program.code)
            .into_iter()
            .rfind(|(_, op, operands)| {
                *op == OpCode::Call && super::call_import(operands) == import
            })
            .unwrap();
        assert_eq!(operands[2], if data.is_some() { 2 } else { 1 });
        let after_restart = restart + 1 + OpCode::Call.operand_len();

        let mut guest = vm::Vm::new(program);
        let mut registry = vm::HostFunctionRegistry::empty();
        host_owner::register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut guest).unwrap();
        host_owner::install(&mut guest, host_owner::Collection::Enabled).unwrap();
        guest.set_fuel_check_interval(1).unwrap();
        guest.set_fuel(1);

        let advance_to = |guest: &mut vm::Vm, ip| {
            for _ in 0..128 {
                assert_eq!(guest.run().unwrap(), VmStatus::Yielded);
                assert_eq!(guest.last_yield_reason(), Some(vm::VmYieldReason::Fuel));
                if guest.ip() == ip {
                    return;
                }
                guest.recharge_fuel(1).unwrap();
            }
            panic!("no fuel stop at decoded ip {ip}");
        };
        let state = |guest: &mut vm::Vm| {
            heap::with_heap(&mut guest.host_context(), |heap| Ok(heap.scheduler_state())).unwrap()
        };
        let work = |guest: &mut vm::Vm| {
            let mut host = guest.host_context();
            (
                heap::stats(&mut host).unwrap().collections,
                heap::copy_scan_meter(&mut host).unwrap(),
                heap::saved_mark_query(&host),
                heap::saved_sweep_tail(&mut host).unwrap(),
                heap::with_heap(&mut host, |heap| Ok(heap.scheduler_release_accounting())).unwrap(),
            )
        };
        advance_to(&mut guest, restart);
        let mut arguments = vec![Value::string("restart")];
        let scaled = data.is_some();
        arguments.extend(data);
        assert!(guest.stack().ends_with(&arguments), "{:?}", guest.stack());
        let before = state(&mut guest);
        assert_eq!(before.threshold, heap::LJ_MAX_MEM);
        assert_eq!(before.pause, 300);
        let total =
            heap::with_heap(&mut guest.host_context(), |heap| Ok(heap.logical_bytes())).unwrap();
        assert!(total > 0);
        let pause_scaled = (total / 100) * 300;
        assert_ne!(pause_scaled, total);
        let before_work = work(&mut guest);
        assert_eq!(
            (before_work.0, before_work.2, before_work.3, before_work.4),
            (0, None, false, (0, false))
        );

        guest.recharge_fuel(1).unwrap();
        advance_to(&mut guest, after_restart);
        assert_eq!(guest.stack().last(), Some(&Value::Float(0.0)));
        let after = state(&mut guest);
        let threshold = if scaled { pause_scaled } else { total };
        assert_eq!(
            after,
            heap::SchedulerState {
                threshold,
                logical_total: total,
                ..before
            }
        );
        assert_eq!(work(&mut guest), before_work);
        println!(
            "restart {arguments:?}: {before:?} -> {after:?}; collection/scan/phase={before_work:?}"
        );

        guest.clear_fuel();
        assert_eq!(guest.run().unwrap(), VmStatus::Halted);
        assert_eq!(guest.stack(), &[Value::Float(1.0)]);
        (after.logical_total, after.threshold)
    }

    let numeric = observe(program, Some(Value::Float(-1.0)));
    let source = std::fs::read_to_string(path).unwrap();
    let quoted = observe(
        super::compile_source(&source.replace(", -1)", ", '-1')")),
        Some(Value::string("-1")),
    );
    let omitted = observe(super::compile_source(&source.replace(", -1)", ")")), None);
    assert_eq!(numeric, quoted);
    assert_eq!(numeric.0, omitted.0);
    assert_ne!(numeric.1, omitted.1);
}

#[test]
fn strict_gc_numeric_strings_are_forwarded_to_the_existing_scheduler() {
    use crate::{heap, host_owner};
    use vm::{HostTypeSchema, Value, VmStatus};

    fn run(source: &str) -> vm::Vm {
        let program = super::compile_source(source);
        let mut vm = vm::Vm::new(program);
        let mut registry = vm::HostFunctionRegistry::empty();
        host_owner::register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut vm).unwrap();
        host_owner::install(&mut vm, host_owner::Collection::Enabled).unwrap();
        assert_eq!(vm.run().unwrap(), VmStatus::Halted, "{source}");
        assert_eq!(vm.stack(), &[Value::Float(9.0)]);
        vm
    }

    fn scheduler(vm: &mut vm::Vm) -> heap::SchedulerState {
        heap::with_heap(&mut vm.host_context(), |heap| Ok(heap.scheduler_state())).unwrap()
    }

    fn schema(program: &vm::Program, name: &str) -> vm::HostImportSchema {
        program.host_import_schemas()[super::import_index(program, name)]
            .clone()
            .unwrap()
    }

    let prefix = "local t = {}\n";
    let stopped =
        format!("{prefix}do\n do\n collectgarbage('stop', '0x10')\n end\nend\nreturn 9.0\n");
    assert_eq!(scheduler(&mut run(&stopped)).threshold, heap::LJ_MAX_MEM);
    let settings = format!(
        "{prefix}collectgarbage('stop', '0x10')\n\
        collectgarbage('restart', '-1')\ncollectgarbage('isrunning', '0b1')\n\
        collectgarbage('setpause', ' 0x190 ')\ncollectgarbage('setstepmul', '0b100000')\nreturn 9.0\n"
    );
    let mut vm = run(&settings);
    let state = scheduler(&mut vm);
    assert_eq!(state.threshold, (state.logical_total / 100) * 200);
    assert_ne!(state.threshold, state.logical_total, "the signed -1 path");
    assert_eq!(state.pause, 400);
    assert_eq!(state.stepmul, 32);
    for text in ["0x10", "-1", "0b1", " 0x190 ", "0b100000"] {
        assert!(
            vm.program().constants.contains(&Value::string(text)),
            "missing {text:?}"
        );
    }
    let option_schema = schema(vm.program(), host_owner::GC_OPTION);
    assert_eq!(option_schema.params[1].name, "data");
    assert_eq!(option_schema.params[1].schema, HostTypeSchema::Unknown);
    let numeric = super::compile_source(&format!(
        "{prefix}collectgarbage('setpause', 400)\nreturn 9.0\n"
    ));
    assert_eq!(option_schema, schema(&numeric, host_owner::GC_OPTION));

    // The strong root is distinct from the weak owner and is the only path
    // to its scoped child. The orphan expires independently of that child.
    fn graph(operand: &str, stepmul: u32) -> String {
        format!(
            "local root = {{}}\ndo\n local child = {{}}\n root[2] = child\nend\n\
            local weak = {{}}\nlocal mode = {{}}\nmode.__mode = 'v'\nsetmetatable(weak, mode)\n\
            do\n local orphan = {{}}\n weak[1] = orphan\nend\n\
            collectgarbage('stop')\ncollectgarbage('setstepmul', {stepmul})\n\
            collectgarbage('step', {operand})\nreturn 9.0\n"
        )
    }

    let string_source = graph("'0x190'", 200);
    let plan = super::planned(&string_source);
    let step_site = plan
        .sites()
        .iter()
        .find(|site| site.decision.op() == super::BuiltinOp::CollectGarbageStep)
        .unwrap();
    let roots: Vec<_> = step_site
        .roots
        .iter()
        .map(|id| plan.bindings()[*id].name.as_str())
        .collect();
    assert_eq!(
        roots,
        ["root", "weak", "mode"],
        "neither scoped value is a root"
    );
    let mut string_vm = run(&string_source);
    let mut number_vm = run(&graph("400", 200));
    assert_eq!(
        schema(string_vm.program(), host_owner::GC_STEP),
        schema(number_vm.program(), host_owner::GC_STEP)
    );
    assert_eq!(
        schema(string_vm.program(), host_owner::GC_STEP).params[0].schema,
        HostTypeSchema::Unknown
    );
    assert!(
        string_vm
            .program()
            .constants
            .contains(&Value::string("0x190"))
    );
    fn observe(vm: &mut vm::Vm) -> (heap::SchedulerState, u32, bool, bool) {
        let state = scheduler(vm);
        let mut host = vm.host_context();
        let collections = heap::stats(&mut host).unwrap().collections;
        let live = heap::live_tables(&host);
        let present = |key| {
            live.iter().any(|table| {
                heap::number_edge_watch(&host, *table, key).is_some_and(|watch| {
                    watch
                        .value_slot
                        .is_some_and(|slot| live.iter().any(|table| table.slot() == slot))
                })
            })
        };
        (state, collections, present(1.0), present(2.0))
    }
    let string = observe(&mut string_vm);
    assert_eq!(string, observe(&mut number_vm));
    assert_eq!((string.1, string.2, string.3), (1, false, true));
    // Completion resets the threshold and debt regardless of data. Limit the
    // same graph's pulse to expose the allowance before that reset.
    let limited = observe(&mut run(&graph("'0x190'", 1)));
    assert_eq!(limited, observe(&mut run(&graph("400", 1))));
    assert_eq!((limited.1, limited.2, limited.3), (0, true, true));
    let zero = observe(&mut run(&graph("0", 1)));
    assert_eq!((zero.1, zero.2, zero.3), (0, true, true));
    assert_ne!(limited.0, zero.0, "nonzero data must not become zero");

    for call in [
        "collectgarbage('collect', '1')",
        "collectgarbage('count', '1')",
        "return collectgarbage('setpause', '1')",
        "local n = '1'; collectgarbage('step', n)",
    ] {
        let source = format!("{prefix}{call}\n");
        assert_eq!(
            super::plan_error(&source).phase,
            super::Phase::Plan,
            "{call}"
        );
    }
    let third = super::plan_error("collectgarbage('step', 'bad', 1)\n");
    assert!(matches!(
        third.kind,
        PlanErrorKind::WrongArity {
            expected: 2,
            actual: 3
        }
    ));
    let shadowed = super::plan_error("local collectgarbage = {}\ncollectgarbage('step', '1')\n");
    assert!(matches!(
        shadowed.kind,
        PlanErrorKind::ShadowedBuiltin { .. }
    ));
}

/// The strict source `collectgarbage('step', n)` statement clears a weak
/// orphan that was already unreachable when the call began, and the clearing
/// is observable at the instruction boundary immediately before the next
/// sealed allocation, so the automatic pulse cannot be its cause. The
/// neighbouring sealed safepoint program keeps its own value and imports.
#[test]
fn strict_source_step_clears_a_weak_orphan() {
    use vm::{OpCode, Value, VmStatus};

    const STEP: &str = "lua_internal::collectgarbage_step";
    const SAFEPOINT: &str = "lua_internal::new_table_at_safepoint";

    fn bind(program: vm::Program) -> vm::Vm {
        let mut vm = vm::Vm::new(program);
        let mut registry = vm::HostFunctionRegistry::empty();
        crate::host_owner::register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut vm).unwrap();
        crate::host_owner::install(&mut vm, crate::host_owner::Collection::Enabled).unwrap();
        vm
    }

    fn scheduler(vm: &mut vm::Vm) -> crate::heap::SchedulerState {
        let mut host = vm.host_context();
        crate::heap::with_heap(&mut host, |heap| Ok(heap.scheduler_state()))
            .expect("scheduler record")
    }

    fn designated_weak_edge(vm: &mut vm::Vm) -> crate::heap::SavedEdgeWatch {
        let host = vm.host_context();
        let weak = crate::heap::live_tables(&host)
            .into_iter()
            .find(|table| crate::heap::number_edge_watch(&host, *table, 1.0).is_some())
            .expect("the designated weak owner is live");
        crate::heap::number_edge_watch(&host, weak, 1.0)
            .expect("the designated weak key-1 edge record exists")
    }

    let stepping = "local weak = {}\nlocal mode = {}\nmode.__mode = 'v'\n\
         setmetatable(weak, mode)\ndo\n  local orphan = {}\n  weak[1] = orphan\nend\n\
         collectgarbage('step', 400)\nlocal t = {7.0}\nreturn 9.0\n";
    let program = super::compile_source(stepping);
    let imports: Vec<(&str, u8)> = program
        .imports
        .iter()
        .map(|entry| (entry.name.as_str(), entry.arity))
        .collect();
    assert_eq!(
        program
            .imports
            .iter()
            .filter(|entry| entry.name == STEP)
            .map(|entry| entry.arity)
            .collect::<Vec<_>>(),
        [2],
        "the source step projects exactly one private two-argument import: {imports:?}"
    );
    assert_eq!(
        program
            .imports
            .iter()
            .filter(|entry| entry.name == SAFEPOINT)
            .count(),
        1,
        "the sealed allocation constructor is still projected: {imports:?}"
    );

    // Pause on the exact instruction boundary immediately before the sealed
    // allocation that follows the step. Every effect read here belongs to the
    // step alone: no later allocation has run yet.
    let safepoint = super::import_index(&program, SAFEPOINT);
    let code = super::decode_vmbc(&program.code);
    let boundary = code
        .iter()
        .find(|(_, op, args)| *op == OpCode::Call && super::call_import(args) == safepoint)
        .map(|(ip, _, _)| *ip)
        .unwrap_or_else(|| panic!("the sealed allocation call is not projected: {imports:?}"));
    let mut paused = None;
    for fuel in 1..=u64::try_from(code.len()).expect("instruction count") {
        let mut vm = bind(program.clone());
        vm.set_fuel_check_interval(1)
            .expect("one-instruction fuel checks");
        vm.set_fuel(fuel);
        if vm.run().unwrap() == VmStatus::Yielded && vm.ip() == boundary {
            paused = Some(vm);
            break;
        }
    }
    let mut stepped = paused.unwrap_or_else(|| {
        panic!("no fuel budget paused immediately before the sealed allocation at {boundary}")
    });
    assert!(
        designated_weak_edge(&mut stepped).value_slot.is_none(),
        "the source step cleared the designated weak edge before any later allocation"
    );
    let boundary_stats = crate::heap::stats(&mut stepped.host_context()).expect("boundary stats");
    assert_eq!(
        boundary_stats.collections, 1,
        "the step completed exactly one cycle before the boundary: {boundary_stats:?}"
    );
    let settled = scheduler(&mut stepped);
    assert_ne!(
        settled.threshold,
        crate::heap::LJ_MAX_MEM,
        "the step leaves the scheduler running: {settled:?}"
    );
    assert_eq!(settled.debt, 0, "completion clears debt: {settled:?}");
    assert_eq!(
        crate::heap::saved_mark_query(&stepped.host_context()),
        None,
        "the step finished its mark"
    );
    assert!(
        !crate::heap::saved_sweep_tail(&mut stepped.host_context()).expect("tail at the boundary"),
        "the step finished its tail"
    );
    let boundary_meter =
        crate::heap::copy_scan_meter(&mut stepped.host_context()).expect("boundary meter");

    // The one post-step allocation crosses the safepoint without a second
    // pulse, so the clearing above cannot be attributed to it.
    stepped.clear_fuel();
    assert_eq!(
        stepped.run().expect("the sealed allocation resumes"),
        VmStatus::Halted
    );
    assert_eq!(stepped.stack(), &[Value::Float(9.0)]);
    assert_eq!(
        crate::heap::with_heap(&mut stepped.host_context(), |heap| Ok(
            heap.safepoint_committed()
        ))
        .expect("commit counter"),
        1,
        "the one post-step allocation commits without advancing the pulse"
    );
    let after_stats = crate::heap::stats(&mut stepped.host_context()).expect("post stats");
    assert_eq!(
        after_stats.collections, 1,
        "no automatic pulse completed another cycle after the step: {after_stats:?}"
    );
    assert_eq!(
        crate::heap::take_scan_meter(&mut stepped.host_context()).expect("post meter"),
        boundary_meter,
        "no automatic mark work ran between the step and the one post-step allocation"
    );
    assert!(
        !crate::heap::saved_sweep_tail(&mut stepped.host_context()).expect("post tail"),
        "the post-step allocation publishes no tail"
    );

    // The neighbouring sealed safepoint program keeps its own value and
    // imports.
    let neighbour = super::compile_source("local t = {7.0}\nreturn 9.0\n");
    assert!(
        neighbour.imports.iter().all(|entry| entry.name != STEP),
        "an unchanged neighbour projects no source-step import"
    );
    assert_eq!(
        neighbour
            .imports
            .iter()
            .filter(|entry| entry.name == SAFEPOINT)
            .count(),
        1,
        "the unchanged neighbour keeps its sealed construction"
    );
    let mut neighbour_vm = bind(neighbour);
    assert_eq!(
        neighbour_vm.run().expect("neighbour runs"),
        VmStatus::Halted
    );
    assert_eq!(neighbour_vm.stack(), &[Value::Float(9.0)]);
}

/// The source form's argument discipline: absence and `nil` are admitted as
/// the same zero step, while a negative literal is refused at its argument
/// span, a third argument at the call's span, a live userdata local at the
/// site and a non-literal data argument at the operand. The diagnostic kinds
/// are the established option refusals.
#[test]
fn strict_source_step_argument_spans() {
    use vm::{HostApiBuilder, Value, VmStatus};

    const STEP: &str = "lua_internal::collectgarbage_step";
    const STEP_ABSENT: &str = "lua_internal::collectgarbage_step_absent";

    // The two source-step imports keep their own exact catalog. The established
    // option catalog must stay byte-for-byte the pre-step catalog: only its two
    // functions and the table resource, with the same fingerprint when rebuilt
    // from those exact entries.
    let options = crate::host_owner::scheduler_option_catalog().expect("option catalog");
    assert!(
        options.function(crate::host_owner::GC_STEP).is_none()
            && options
                .function(crate::host_owner::GC_STEP_ABSENT)
                .is_none(),
        "the option catalog carries no step import"
    );
    assert_eq!(
        options.functions().len(),
        2,
        "the option catalog has two functions"
    );
    let mut rebuilt = HostApiBuilder::new();
    for resource in options.resources() {
        rebuilt.resource(resource.clone());
    }
    rebuilt.function(
        options
            .function(crate::host_owner::GC_OPTION)
            .expect("the option helper schema")
            .clone(),
    );
    rebuilt.function(
        options
            .function(crate::host_owner::GC_OPTION_ABSENT)
            .expect("the absent option schema")
            .clone(),
    );
    let rebuilt = rebuilt.build().expect("the pre-step option catalog");
    assert_eq!(
        options.fingerprint(),
        rebuilt.fingerprint(),
        "the registered option catalog is byte-identical to its pre-step definition"
    );
    let steps = crate::host_owner::scheduler_step_catalog().expect("step catalog");
    assert!(
        steps.function(STEP).is_some() && steps.function(STEP_ABSENT).is_some(),
        "the step catalog carries both private imports"
    );
    assert_eq!(steps.functions().len(), 2, "the step catalog is separate");
    assert_ne!(
        options.fingerprint(),
        steps.fingerprint(),
        "the two catalogs have distinct fingerprints"
    );

    fn arities(source: &str, name: &str) -> Vec<u8> {
        super::compile_source(source)
            .imports
            .iter()
            .filter(|entry| entry.name == name)
            .map(|entry| entry.arity)
            .collect()
    }

    fn run(source: &str) -> vm::Vm {
        let program = super::compile_source(source);
        let mut vm = super::bind_program(program, LuaCollection::Enabled);
        assert_eq!(
            vm.run()
                .unwrap_or_else(|error| panic!("run failed for {source:?}: {error}")),
            VmStatus::Halted
        );
        vm
    }

    fn scheduler(vm: &mut vm::Vm) -> crate::heap::SchedulerState {
        let mut host = vm.host_context();
        crate::heap::with_heap(&mut host, |heap| Ok(heap.scheduler_state()))
            .expect("scheduler record")
    }

    // Absence and `nil` both mean the zero step: the two runs settle the
    // scheduler record identically.
    let absent = "local t = {}\ncollectgarbage('step')\nreturn 9.0\n";
    let nil = "local t = {}\ncollectgarbage('step', nil)\nreturn 9.0\n";
    assert_eq!(
        arities(absent, STEP_ABSENT),
        [1],
        "absence projects the one-argument private import"
    );
    assert_eq!(arities(absent, STEP), Vec::<u8>::new());
    assert_eq!(
        arities(nil, STEP),
        [2],
        "`nil` projects the two-argument private import"
    );
    let mut absent_vm = run(absent);
    let mut nil_vm = run(nil);
    assert_eq!(absent_vm.stack(), &[Value::Float(9.0)]);
    assert_eq!(nil_vm.stack(), &[Value::Float(9.0)]);
    let absent_record = scheduler(&mut absent_vm);
    assert_ne!(
        absent_record.threshold,
        crate::heap::LJ_MAX_MEM,
        "an absent data argument still runs the step: {absent_record:?}"
    );
    assert_eq!(
        absent_record,
        scheduler(&mut nil_vm),
        "absence and `nil` are both the zero step"
    );

    // A negative literal is refused at the argument's own span.
    let negative = "local t = {}\ncollectgarbage('step', -1)\nreturn 9.0\n";
    let error = super::plan_error(negative);
    assert_eq!(error.phase, super::Phase::Plan, "{error}");
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedCall {
            shape: "negative collectgarbage argument"
        },
        "{error}"
    );
    let start = super::span_of(negative, "-1");
    assert_eq!(
        (error.span.start, error.span.end),
        (start, start + 2),
        "{error}"
    );

    // A third argument is a call-span WrongArity even when its own expression
    // would be unsupported: the arity diagnostic outranks operand planning.
    let third_call = "collectgarbage('step', 1, 1 + 1)";
    let third = format!("local t = {{}}\n{third_call}\nreturn 9.0\n");
    let error = super::plan_error(&third);
    assert_eq!(error.phase, super::Phase::Plan, "{error}");
    assert_eq!(
        error.kind,
        PlanErrorKind::WrongArity {
            expected: 2,
            actual: 3
        },
        "the third argument reports the call's arity, not the operand's UnsupportedExpr: {error}"
    );
    let start = super::span_of(&third, third_call);
    assert_eq!(
        (error.span.start, error.span.end),
        (start, start + third_call.len() as u32),
        "{error}"
    );

    // The same call-span arity outranks a negative data operand: the negative
    // spelling of the second argument is not diagnosed while a third argument
    // is present.
    let third_negative_call = "collectgarbage('step', -1, 0)";
    let third_negative = format!("local t = {{}}\n{third_negative_call}\nreturn 9.0\n");
    let error = super::plan_error(&third_negative);
    assert_eq!(error.phase, super::Phase::Plan, "{error}");
    assert_eq!(
        error.kind,
        PlanErrorKind::WrongArity {
            expected: 2,
            actual: 3
        },
        "the third argument outranks the negative data operand: {error}"
    );
    let start = super::span_of(&third_negative, third_negative_call);
    assert_eq!(
        (error.span.start, error.span.end),
        (start, start + third_negative_call.len() as u32),
        "{error}"
    );

    // A live userdata local refuses the site, exactly as `collect` does.
    let handle = "local u = newproxy(false)\ncollectgarbage('step')\nreturn 9.0\n";
    let handle_call = "collectgarbage('step')";
    let error = super::plan_error(handle);
    assert_eq!(error.phase, super::Phase::Plan, "{error}");
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedCall {
            shape: "collection requires userdata locals to be out of scope"
        },
        "{error}"
    );
    assert_eq!(
        error.span.start,
        super::span_of(handle, handle_call),
        "{error}"
    );

    // A non-literal data argument keeps the established option refusal at the
    // operand, not at the call.
    let dynamic = "local n = 1\ncollectgarbage('step', n)\nreturn 9.0\n";
    let error = super::plan_error(dynamic);
    assert_eq!(error.phase, super::Phase::Plan, "{error}");
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedCall {
            shape: "collectgarbage data requires a literal number or nil"
        },
        "{error}"
    );
    let start = u32::try_from(dynamic.rfind("n)").expect("the data operand")).unwrap();
    assert_eq!(
        (error.span.start, error.span.end),
        (start, start + 1),
        "{error}"
    );
}

// ---------------------------------------------------------------------------
// Full collection over a published sweep tail: the strict source form.
// ---------------------------------------------------------------------------

#[test]
fn strict_source_first_write_over_a_parked_tail() {
    use crate::heap::{self, GuestClass, LuaHeap, SavedTailPhase};
    use vm::{OpCode, Value, VmStatus};

    fn run_to(vm: &mut vm::Vm, ip: usize, budget: usize) {
        for _ in 0..budget {
            vm.set_fuel(1);
            assert_eq!(
                vm.run().expect("reach the next source boundary"),
                VmStatus::Yielded
            );
            if vm.ip() == ip {
                return;
            }
        }
        panic!("did not reach source call at {ip}");
    }

    let mut prefix = String::from(
        "local root = {}\nlocal child = {}\nroot.child = child\nlocal weak = {}\nlocal mode = {}\nmode.__mode = 'v'\nsetmetatable(weak, mode)\n",
    );
    for index in 1..=15 {
        prefix.push_str(&format!(
            "do\n  local orphan = {{}}\n  weak[{index}] = orphan\nend\n"
        ));
    }

    // Choose a step budget that leaves a saved tail. Stop after the explicit
    // step to isolate admission and the immediate write from a due pulse.
    let (mut low, mut high) = (1u32, 120u32);
    let mut parked = None;
    while low <= high {
        let mul = low + (high - low) / 2;
        let source = format!(
            "{prefix}collectgarbage('setstepmul', {mul})\ncollectgarbage('step', 400)\ncollectgarbage('stop')\nlocal t = {{7.0}}\nreturn 9.0\n"
        );
        let program = super::compile_source(&source);
        let code = super::decode_vmbc(&program.code);
        let alloc = super::import_index(&program, "lua_internal::new_table_at_safepoint");
        let edge = super::import_index(&program, "lua_internal::set_edge");
        let alloc_ip = code
            .iter()
            .find(|(_, op, args)| *op == OpCode::Call && super::call_import(args) == alloc)
            .expect("sealed allocation")
            .0;
        let write_ip = code
            .iter()
            .find(|(ip, op, args)| {
                *ip > alloc_ip && *op == OpCode::Call && super::call_import(args) == edge
            })
            .expect("emitted first numeric write")
            .0;
        let mut vm = vm::Vm::new(program);
        let mut registry = vm::HostFunctionRegistry::empty();
        crate::host_owner::register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut vm).unwrap();
        crate::host_owner::install(&mut vm, crate::host_owner::Collection::Enabled).unwrap();
        vm.set_fuel_check_interval(1).unwrap();
        run_to(&mut vm, alloc_ip, code.len() + 2);
        let mut host = vm.host_context();
        if heap::saved_sweep_tail(&mut host).unwrap() {
            parked = Some((vm, write_ip));
            high = mul - 1;
        } else if heap::stats(&mut host).unwrap().collections != 0 {
            // This budget finished the cycle; search lower without accepting it.
            high = mul - 1;
        } else {
            low = mul + 1;
        }
    }

    let (mut vm, write_ip) = parked.expect("a source step leaves a parked tail");
    let tail = heap::saved_tail_state(&mut vm.host_context())
        .unwrap()
        .expect("parked tail");
    assert_eq!(tail.phase, SavedTailPhase::Release);
    assert!(tail.cursor < tail.dead_len);
    run_to(&mut vm, write_ip, 8);
    let [.., receiver, Value::Float(1.0), Value::Float(7.0)] = vm.stack() else {
        panic!(
            "expected the staged receiver, key and scalar: {:?}",
            vm.stack()
        );
    };
    let receiver = receiver.clone();
    let result = heap::with_heap(&mut vm.host_context(), |heap| {
        let GuestClass::Table(table) = heap.guest_class(&receiver) else {
            panic!("the allocation did not issue a table");
        };
        assert!(!heap.saved_tail_releases(table));
        assert_eq!(heap.number_value(table, 1.0)?, Value::Null);
        Ok(table)
    })
    .unwrap();
    assert!(!heap::table_marked(&vm.host_context(), result));
    assert_eq!(
        heap::saved_tail_state(&mut vm.host_context()).unwrap(),
        Some(tail)
    );
    let before = heap::copy_scan_meter(&mut vm.host_context()).unwrap();
    vm.set_fuel(1);
    assert_eq!(
        vm.run().expect("first numeric write on the late table"),
        VmStatus::Yielded
    );
    assert_eq!(
        heap::saved_tail_state(&mut vm.host_context()).unwrap(),
        Some(tail)
    );
    assert_eq!(
        heap::copy_scan_meter(&mut vm.host_context()).unwrap(),
        before
    );
    let check_entry = |vm: &mut vm::Vm| {
        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        assert_eq!(heap.number_value(result, 1.0).unwrap(), Value::Float(7.0));
    };
    check_entry(&mut vm);
    vm.clear_fuel();
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Float(9.0)]);
    heap::finish_parked_tail(&mut vm.host_context()).unwrap();
    check_entry(&mut vm);
}

#[test]
fn strict_source_collect_finishes_a_parked_tail() {
    use super::{Phase, PlanErrorKind};
    use vm::{OpCode, Value, VmStatus};

    const COLLECT: &str = "lua_internal::collect";
    const SAFEPOINT: &str = "lua_internal::new_table_at_safepoint";

    const DEAD: u32 = 15;

    fn source(stepmul: f64) -> String {
        let mut source = String::from(
            "local root = {}\nlocal child = {}\nroot.child = child\nlocal weak = {}\nlocal mode = {}\nmode.__mode = 'v'\nsetmetatable(weak, mode)\ndo\n  local keeper = {}\n",
        );
        for index in 1..=DEAD {
            source.push_str(&format!(
                "  do\n    local o{index} = {{}}\n    weak[{index}] = o{index}\n  end\n"
            ));
        }
        source.push_str(&format!(
            "  collectgarbage('setstepmul', {stepmul})\n  collectgarbage('step', 400)\nend\ncollectgarbage('collect')\nlocal t = {{7.0}}\nreturn 9.0\n"
        ));
        source
    }

    /// Byte ip of the first call of one import.
    fn import_call(program: &vm::Program, name: &str) -> usize {
        let index = super::import_index(program, name);
        let code = super::decode_vmbc(&program.code);
        code.iter()
            .find(|(_, op, args)| *op == OpCode::Call && super::call_import(args) == index)
            .map(|(ip, _, _)| *ip)
            .unwrap_or_else(|| panic!("no call to {name} is projected"))
    }

    /// Binds the program through this crate's owner so `crate::heap` sees the
    /// installed state, then runs it until the exact instruction before `ip`.
    fn pause_at(program: vm::Program, ip: usize) -> vm::Vm {
        let code = super::decode_vmbc(&program.code);
        let index = code
            .iter()
            .position(|(at, _, _)| *at == ip)
            .unwrap_or_else(|| panic!("no instruction starts at {ip}"));
        let fuel = u64::try_from(index).expect("instruction index");
        let mut last = None;
        for candidate in [
            fuel,
            fuel.saturating_sub(1),
            fuel + 1,
            fuel.saturating_sub(2),
            fuel + 2,
        ] {
            let mut vm = bind(program.clone());
            vm.set_fuel_check_interval(1)
                .expect("one-instruction fuel checks");
            vm.set_fuel(candidate);
            let status = vm.run().unwrap_or_else(|error| {
                panic!("the candidate run failed before the boundary {ip}: {error}")
            });
            if status == VmStatus::Yielded && vm.ip() == ip {
                return vm;
            }
            last = Some((candidate, status, vm.ip()));
        }
        panic!("no fuel budget paused immediately before {ip}: {last:?}");
    }

    fn bind(program: vm::Program) -> vm::Vm {
        let mut vm = vm::Vm::new(program);
        let mut registry = vm::HostFunctionRegistry::empty();
        crate::host_owner::register(&mut registry).expect("owner registration");
        registry
            .bind_vm_cached(&mut vm)
            .expect("exact schema binding");
        crate::host_owner::install(&mut vm, crate::host_owner::Collection::Enabled)
            .expect("owner install");
        vm
    }

    fn weak_watch(vm: &mut vm::Vm) -> Option<crate::heap::SavedEdgeWatch> {
        let host = vm.host_context();
        let weak = crate::heap::live_tables(&host)
            .into_iter()
            .find(|table| crate::heap::number_edge_watch(&host, *table, 1.0).is_some())?;
        crate::heap::number_edge_watch(&host, weak, 1.0)
    }

    /// The same Plan refusal through the production file entry. The scratch
    /// file lives in the task TMPDIR, never inside the worktree.
    fn file_plan_error(name: &str, source: &str) -> vm::ParseError {
        let root = std::env::var_os("TMPDIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::PathBuf::from(
                    "/mnt/TEMP/workspace/rustscript-lua/tmp/lua52-collect-over-tail",
                )
            });
        std::fs::create_dir_all(&root).expect("scratch TMPDIR");
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let path = root.join(format!(
            "collect-over-tail-{name}-{}-{stamp}.lua",
            std::process::id()
        ));
        std::fs::write(&path, source).expect("write the source file");
        match vm::compile_source_file_with_options(
            &path,
            pd_vm_compat_frontends::strict_lua_compile_options().expect("strict options"),
        ) {
            Ok(_) => panic!("the file entry accepted a refused Plan"),
            Err(vm::SourcePathError::Source(vm::SourceError::Parse(parse))) => parse,
            Err(vm::SourcePathError::SourceWithMap {
                error: vm::SourceError::Parse(parse),
                ..
            }) => parse,
            Err(other) => panic!("the file entry must refuse at Plan as a parse error: {other}"),
        }
    }

    fn scheduler(vm: &mut vm::Vm) -> crate::heap::SchedulerState {
        let mut host = vm.host_context();
        crate::heap::with_heap(&mut host, |heap| Ok(heap.scheduler_state()))
            .expect("scheduler record")
    }

    // The step's allowance is `10*setstepmul`. Below the publish point the
    // finished mark cannot admit its whole close interval and is discarded;
    // at and above it the cycle publishes. Binary-searching the first
    // publishing allowance therefore lands on the first Release tail, whose
    // cursor is inside the fifteen judged-dead slots.
    let mut found = None;
    let (mut low, mut high) = (1u32, 120u32);
    while low <= high {
        let mid = low + (high - low) / 2;
        let program = super::compile_source(&source(f64::from(mid)));
        let collect_ip = import_call(&program, COLLECT);
        let mut candidate = pause_at(program, collect_ip);
        let published = crate::heap::saved_sweep_tail(&mut candidate.host_context())
            .expect("candidate tail query")
            || crate::heap::stats(&mut candidate.host_context())
                .expect("candidate stats")
                .collections
                > 0;
        if published {
            found = Some(mid);
            high = mid.saturating_sub(1);
        } else {
            low = mid + 1;
        }
    }
    let stepmul = found.expect("some low source step allowance publishes the parked cycle");
    assert!(
        stepmul <= 120,
        "the parked fixture stays on a low step allowance"
    );

    let program = super::compile_source(&source(f64::from(stepmul)));
    let parked = {
        let collect_ip = import_call(&program, COLLECT);
        let mut candidate = pause_at(program.clone(), collect_ip);
        crate::heap::saved_tail_state(&mut candidate.host_context())
            .expect("chosen tail state")
            .expect("the first publishing allowance parks a tail")
    };
    assert_eq!(parked.phase, crate::heap::SavedTailPhase::Release);

    // --- the parked boundary: weak already cleared, slots not yet released --
    let collect_ip = import_call(&program, COLLECT);
    let mut stepped = pause_at(program.clone(), collect_ip);
    assert_eq!(parked.phase, crate::heap::SavedTailPhase::Release);
    assert!(
        parked.cursor < parked.dead_len,
        "a judged-dead slot is still physical at the parked boundary: {parked:?}"
    );
    assert_eq!(
        weak_watch(&mut stepped)
            .expect("the designated weak edge")
            .value_slot,
        None,
        "the parked cycle cleared the weak entries before Release ran"
    );
    let parked_stats = crate::heap::stats(&mut stepped.host_context()).expect("parked stats");
    assert_eq!(
        parked_stats.collections, 0,
        "publication reports no completion: {parked_stats:?}"
    );
    assert_eq!(
        parked_stats.live_nodes,
        5 + u32::try_from(DEAD as usize - parked.cursor).expect("remaining dead slots"),
        "five survivors plus the judged-dead slots Release has not reached: {parked_stats:?}"
    );
    let parked_meter =
        crate::heap::copy_scan_meter(&mut stepped.host_context()).expect("parked meter");
    assert_eq!(
        parked_meter.weak_values_cleared,
        u64::from(DEAD),
        "the parked publication clears each of the {DEAD} weak values exactly once"
    );

    // The source statement runs the real `lua_internal::collect` entry: both
    // phases complete inside this call, before the one following allocation.
    stepped.set_fuel(1_000);
    assert_eq!(
        stepped
            .run()
            .expect("the source collect finishes both phases"),
        VmStatus::Halted
    );
    assert_eq!(stepped.stack(), &[Value::Float(9.0)]);
    let finished = crate::heap::stats(&mut stepped.host_context()).expect("finished stats");
    assert_eq!(
        finished.collections,
        parked_stats.collections + 2,
        "the parked cycle and the fresh cycle each report one completion: {finished:?}"
    );
    assert_eq!(
        finished.live_nodes, 5,
        "the packet-kept tables survive and the old-cycle-then-unrooted keeper and the post-collect allocation are gone: {finished:?}"
    );
    assert!(
        !crate::heap::saved_sweep_tail(&mut stepped.host_context()).expect("finished tail"),
        "the source collect returns with no tail"
    );
    assert_eq!(
        crate::heap::saved_mark_query(&stepped.host_context()),
        None,
        "the source collect returns with no saved mark"
    );
    assert!(
        crate::heap::with_heap(&mut stepped.host_context(), |heap| Ok(
            heap.scheduler_release_accounting()
        ))
        .unwrap()
            == (0, false),
        "the source collect returns with no pending close batch"
    );
    assert_eq!(
        weak_watch(&mut stepped)
            .expect("the cleared weak edge")
            .value_slot,
        None,
        "the parked cycle's weak clear appears exactly once and stays"
    );
    let finished_meter =
        crate::heap::take_scan_meter(&mut stepped.host_context()).expect("finished meter");
    assert_eq!(
        finished_meter.weak_values_cleared, parked_meter.weak_values_cleared,
        "the parked cycle's weak clears stay exactly one per edge and the resume adds no second weak pass"
    );
    assert_eq!(
        finished_meter.mark_passes,
        parked_meter.mark_passes + 1,
        "the fresh cycle runs exactly one new mark pass"
    );
    let record = scheduler(&mut stepped);
    assert_eq!(
        record.debt, 0,
        "the fresh cycle settles the debt: {record:?}"
    );
    assert_ne!(record.threshold, 0, "the fresh cycle settles a threshold");
    assert_ne!(
        record.threshold,
        crate::heap::LJ_MAX_MEM,
        "the scheduler stays running: {record:?}"
    );

    // --- the same call replayed to the boundary before the next allocation --
    let alloc_ip = import_call(&program, SAFEPOINT);
    let mut boundary = pause_at(program.clone(), alloc_ip);
    let boundary_stats = crate::heap::stats(&mut boundary.host_context()).expect("boundary stats");
    assert_eq!(
        boundary_stats.collections, 2,
        "both completions are recorded before the next allocation: {boundary_stats:?}"
    );
    assert_eq!(
        boundary_stats.live_nodes, 4,
        "the old slots are released and only the packet-kept tables remain: {boundary_stats:?}"
    );
    assert!(
        !crate::heap::saved_sweep_tail(&mut boundary.host_context()).expect("boundary tail"),
        "no tail crosses the boundary"
    );
    let boundary_meter =
        crate::heap::copy_scan_meter(&mut boundary.host_context()).expect("boundary meter");
    let node_slots = boundary_stats.node_slots;
    boundary.set_fuel(1_000);
    assert_eq!(
        boundary
            .run()
            .expect("the one post-collect allocation resumes"),
        VmStatus::Halted
    );
    let after_alloc = crate::heap::stats(&mut boundary.host_context()).expect("post stats");
    assert_eq!(after_alloc.collections, 2, "the allocation runs no cycle");
    assert_eq!(
        after_alloc.live_nodes, 5,
        "only the packet-kept tables plus the new allocation are live: {after_alloc:?}"
    );
    assert_eq!(
        after_alloc.node_slots, node_slots,
        "the allocation reuses a slot the finished cycles released"
    );
    assert_eq!(
        crate::heap::take_scan_meter(&mut boundary.host_context()).expect("post meter"),
        boundary_meter,
        "the allocation performs no mark work"
    );

    // --- diagnostics stay separate ----------------------------------------
    // A source packet over the collection-root ceiling is a Plan refusal at the
    // whole call span; the host packet errors above are Vm HostErrors instead.
    let mut wide = String::new();
    for index in 0..17 {
        wide.push_str(&format!("local t{index} = {{}}\n"));
    }
    wide.push_str("collectgarbage('collect')\nreturn 9.0\n");
    let error = super::plan_error(&wide);
    assert_eq!(error.phase, Phase::Plan, "{error}");
    assert_eq!(
        error.kind,
        PlanErrorKind::CapExceeded {
            cap: "collection_roots",
            used: 17,
            limit: 16,
        },
        "{error}"
    );
    let call = wide.rfind("collectgarbage('collect')").expect("the call");
    assert_eq!(
        (error.span.start, error.span.end),
        (
            u32::try_from(call).unwrap(),
            u32::try_from(call + "collectgarbage('collect')".len()).unwrap()
        ),
        "the Plan refusal spans the whole call: {error}"
    );

    // A live userdata local in the packet keeps the established Plan refusal
    // at the call span.
    let userdata = "local weak = {}\nlocal mode = {}\nmode.__mode = 'v'\nsetmetatable(weak, mode)\ndo\n  local proxy = newproxy(false)\n  weak[1] = proxy\n  collectgarbage('collect')\nend\nreturn 9.0\n";
    let error = super::plan_error(userdata);
    assert_eq!(error.phase, Phase::Plan, "{error}");
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedCall {
            shape: "collection requires userdata locals to be out of scope"
        },
        "{error}"
    );
    let call = userdata
        .rfind("collectgarbage('collect')")
        .expect("the call");
    assert_eq!(
        (error.span.start, error.span.end),
        (
            u32::try_from(call).unwrap(),
            u32::try_from(call + "collectgarbage('collect')".len()).unwrap()
        ),
        "the Plan refusal spans the whole call: {error}"
    );

    // The same two Plan refusals through the production file entry: the
    // compiled file reports the plan message and its own call-site line.
    let wide_file = file_plan_error("wide", &wide);
    assert!(
        wide_file.message.contains("Plan refusal")
            && wide_file.message.contains("collection_roots"),
        "the file entry refuses the over-wide packet at Plan: {}",
        wide_file.message
    );
    let wide_call_at = wide.rfind("collectgarbage('collect')").expect("the call");
    let wide_call_line = wide[..wide_call_at].matches('\n').count() + 1;
    assert_eq!(
        wide_file.line, wide_call_line,
        "the file entry keeps the call's own line: {}",
        wide_file.message
    );
    let userdata_file = file_plan_error("userdata", userdata);
    assert!(
        userdata_file.message.contains("Plan refusal")
            && userdata_file
                .message
                .contains("collection requires userdata locals to be out of scope"),
        "the file entry refuses the live userdata local at Plan: {}",
        userdata_file.message
    );
}

#[cfg(target_os = "linux")]
mod fixed_module_support {
    use super::super::fixed_module::{
        FixedModuleRun, SealedBundle, compile_bundle, read_and_seal_bundle,
    };
    use crate::heap::{GuestClass, LuaHeap, TableRef};
    use std::{num::NonZeroU64, path::PathBuf, sync::Arc};
    use vm::{OpCode, Value, Vm, VmStatus};

    pub(super) const NAME: &str = "pd_fixed_bundle_fixture";
    pub(super) const SCOPE_CASE: &str = "after-last-local-and-collect.lua";
    pub(super) fn path(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/luajit/strict-fixed-module")
            .join(name)
    }
    pub(super) fn bundle(main: &str) -> SealedBundle {
        bundle_files(main, "module.lua")
    }
    pub(super) fn bundle_files(main: &str, module: &str) -> SealedBundle {
        compile_bundle(read_and_seal_bundle(&path(main), NAME, &path(module)).unwrap()).unwrap()
    }
    pub(super) fn stepper(bundle: SealedBundle) -> FixedModuleRun {
        let mut run = FixedModuleRun::prepare(bundle).unwrap();
        run.probe_vm().set_fuel_check_interval(1).unwrap();
        run.probe_vm().set_fuel(1);
        assert_eq!(run.run().unwrap(), VmStatus::Yielded);
        run
    }
    pub(super) fn to(run: &mut FixedModuleRun, ip: usize, depth: usize) {
        for _ in 0..512 {
            let vm = run.probe_vm();
            if (vm.ip(), vm.call_depth()) == (ip, depth) {
                return;
            }
            assert_eq!(
                run.resume_fuel(NonZeroU64::MIN).unwrap(),
                VmStatus::Yielded,
                "target {ip} depth {depth}"
            );
        }
        panic!("missing fuel boundary {ip} at depth {depth}");
    }
    pub(super) fn finish(run: &mut FixedModuleRun, expected: f64) {
        for _ in 0..512 {
            if run.resume_fuel(NonZeroU64::MIN).unwrap() == VmStatus::Halted {
                assert_eq!(run.probe_vm().stack(), &[Value::Float(expected)]);
                return;
            }
        }
        panic!("no halt");
    }
    pub(super) fn ips(bundle: &SealedBundle, name: &str) -> Vec<usize> {
        let program = bundle.program();
        let import = program.imports.iter().position(|i| i.name == name).unwrap();
        super::super::decode_vmbc(&program.code)
            .into_iter()
            .filter_map(|(ip, op, args)| {
                (op == OpCode::Call && super::super::call_import(&args) == import).then_some(ip)
            })
            .collect()
    }
    pub(super) fn root(vm: &mut Vm) -> Option<TableRef> {
        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().unwrap();
        heap.rooted_table(heap.current_frame().unwrap(), 0).unwrap()
    }
    pub(super) fn class(vm: &mut Vm, value: &Value) -> GuestClass {
        vm.host_context()
            .scope_state::<LuaHeap>()
            .unwrap()
            .guest_class(value)
    }
    pub(super) fn same(vm: &mut Vm, value: &Value, table: TableRef) {
        let original = vm
            .host_context()
            .scope_state::<LuaHeap>()
            .unwrap()
            .issued_value(table)
            .unwrap();
        let (Value::Array(a), Value::Array(b)) = (value, original) else {
            panic!("expected table carrier");
        };
        assert!(Arc::ptr_eq(a, &b));
        assert_eq!(class(vm, value), GuestClass::Table(table));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn strict_fixed_module_owner_keeps_original_carrier() {
    use crate::heap;
    use fixed_module_support::*;
    let bundle = bundle("write-first-read-second.lua");
    let [cold, hot] = bundle.request_sites();
    let child = bundle.program().script_functions[0].entry_ip as usize;
    let child_collect = ips(&bundle, "lua_internal::collect")[0];
    let mut run = stepper(bundle);
    assert!(root(run.probe_vm()).is_none());
    to(&mut run, cold.begin, 0);
    assert!(root(run.probe_vm()).is_none());
    assert_eq!(run.probe_vm().stack(), &[vm::Value::Bool(true)]);
    to(&mut run, child, 1);
    assert!(root(run.probe_vm()).is_none());
    to(&mut run, child_collect, 1);
    let before_collect = heap::stats(&mut run.probe_vm().host_context())
        .unwrap()
        .collections;
    to(&mut run, cold.commit - 4, 0);
    let [vm::Value::Int(0), staged] = run.probe_vm().stack() else {
        panic!("missing staged original table");
    };
    let staged = staged.clone();
    let heap::GuestClass::Table(table) = class(run.probe_vm(), &staged) else {
        panic!("child table is not live");
    };
    assert!(root(run.probe_vm()).is_none());
    assert_eq!(
        heap::stats(&mut run.probe_vm().host_context())
            .unwrap()
            .collections,
        before_collect + 1
    );
    to(&mut run, cold.commit, 0);
    assert_eq!(root(run.probe_vm()), Some(table));
    let committed = run.probe_vm().stack().last().unwrap().clone();
    same(run.probe_vm(), &committed, table);
    to(&mut run, hot.begin, 0);
    assert_eq!(run.probe_vm().stack(), &[vm::Value::Bool(false)]);
    to(&mut run, hot.hit, 0);
    let hit = run.probe_vm().stack().last().unwrap().clone();
    same(run.probe_vm(), &hit, table);
    finish(&mut run, 73.0);
    let stats = heap::stats(&mut run.probe_vm().host_context()).unwrap();
    assert_eq!(
        (stats.live_nodes, stats.collections, stats.live_roots),
        (1, before_collect + 1, 1)
    );
    println!(
        "cold entries=1 hits=0; hot entries=1 hits=1; original {table:?}; same carrier at commit and hit"
    );
    run.close().unwrap();
    assert!(
        run.probe_vm()
            .host_context()
            .scope_state::<heap::LuaHeap>()
            .is_none()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn strict_fixed_module_owner_survives_alias_scope_collection() {
    use crate::heap;
    use fixed_module_support::*;
    let bundle = bundle(SCOPE_CASE);
    let [cold, hot] = bundle.request_sites();
    let collect = ips(&bundle, "lua_internal::collect")[0];
    let mut run = stepper(bundle);
    to(&mut run, cold.commit, 0);
    let table = root(run.probe_vm()).unwrap();
    let value = run.probe_vm().stack().last().unwrap().clone();
    to(&mut run, collect, 0);
    assert_eq!(run.probe_vm().stack(), &[vm::Value::array(vec![])]);
    let locals = run.probe_vm().locals().to_vec();
    assert!(
        locals
            .iter()
            .all(|v| class(run.probe_vm(), v) != heap::GuestClass::Table(table)),
        "a guest local is still a strong alias at collect"
    );
    let before = heap::stats(&mut run.probe_vm().host_context()).unwrap();
    to(&mut run, collect + 4, 0);
    let after = heap::stats(&mut run.probe_vm().host_context()).unwrap();
    assert_eq!(after.collections, before.collections + 1);
    assert_eq!(after.live_roots, 1);
    to(&mut run, hot.hit, 0);
    same(run.probe_vm(), &value, table);
    let hit = run.probe_vm().stack().last().unwrap().clone();
    same(run.probe_vm(), &hit, table);
    finish(&mut run, 73.0);
}

#[cfg(target_os = "linux")]
#[test]
fn strict_fixed_module_negative_write_keeps_original_cache_object() {
    observe_fixed_module_collections("after-negative-write-and-collect.lua", "module.lua");
}

#[cfg(target_os = "linux")]
#[test]
fn strict_fixed_module_omitted_collect_keeps_original_cache_object() {
    observe_fixed_module_collections("after-negative-write-and-default-collect.lua", "module.lua");
}

#[cfg(target_os = "linux")]
#[test]
fn strict_fixed_module_nil_collect_keeps_original_cache_object() {
    observe_fixed_module_collections(
        "after-negative-write-and-collect.lua",
        "module-collect-nil.lua",
    );
}

#[cfg(target_os = "linux")]
fn observe_fixed_module_collections(main: &str, module: &str) {
    use crate::heap::{GuestClass, LuaHeap, LuaTableResource};
    use fixed_module_support::*;
    use std::sync::Arc;
    use vm::{ResourceHandle, Value};

    let bundle = bundle_files(main, module);
    let [cold, hot] = bundle.request_sites();
    let [collect, child_collect] = ips(&bundle, "lua_internal::collect")[..] else {
        panic!("expected one full collection in each source file");
    };
    assert!(child_collect > bundle.program().script_functions[0].entry_ip as usize);
    let mut run = stepper(bundle);
    to(&mut run, cold.begin, 0);
    assert_eq!(run.probe_vm().stack(), &[Value::Bool(true)]);
    to(&mut run, child_collect, 1);
    let vm = run.probe_vm();
    let [Value::Array(packet)] = vm.stack() else {
        panic!("expected the child collection root packet");
    };
    let [value @ Value::Array(carrier)] = packet.as_slice() else {
        panic!("expected just the module table in the child collection packet");
    };
    let original = Arc::downgrade(carrier);
    let value = value.clone();
    let GuestClass::Table(original_table) = class(vm, &value) else {
        panic!("child collection must root an issued table");
    };
    drop(value);
    assert!(
        root(vm).is_none(),
        "cache must be empty before the first commit"
    );
    let before_child = crate::heap::stats(&mut vm.host_context())
        .unwrap()
        .collections;
    to(&mut run, cold.commit, 0);
    let vm = run.probe_vm();
    let [Value::Array(issued)] = vm.stack() else {
        panic!("first commit must return the issued table");
    };
    // An observer Weak does not keep the issued carrier alive.
    let issued = Arc::downgrade(issued);
    assert!(original.ptr_eq(&issued));
    let table = root(vm).unwrap();
    assert_eq!(table, original_table);
    let token = {
        let mut host = vm.host_context();
        assert!(!crate::heap::saved_sweep_tail(&mut host).unwrap());
        let heap = host.scope_state::<LuaHeap>().unwrap();
        assert_eq!(heap.stats().collections, before_child + 1);
        ResourceHandle::from_raw(heap.published_token(table).unwrap()).unwrap()
    };

    to(&mut run, collect, 0);
    let vm = run.probe_vm();
    assert_eq!(vm.stack(), &[Value::array(vec![])]);
    assert!(!vm.locals().iter().any(|value| {
        matches!(value, Value::Array(alias) if std::ptr::eq(issued.as_ptr(), Arc::as_ptr(alias)))
    }));
    let host = vm.host_context();
    let heap = host.scope_state::<LuaHeap>().unwrap();
    let before = heap.stats();
    assert_eq!(before.collections, before_child + 1);
    assert_eq!(heap.number_value(table, 1.0).unwrap(), Value::Float(-73.5));

    to(&mut run, hot.begin, 0);
    let vm = run.probe_vm();
    assert_eq!(vm.stack(), &[Value::Bool(false)], "second request must hit");
    assert_eq!(root(vm), Some(table));
    let mut host = vm.host_context();
    assert!(!crate::heap::saved_sweep_tail(&mut host).unwrap());
    let heap = host.scope_state::<LuaHeap>().unwrap();
    assert_eq!(heap.stats().collections, before.collections + 1);
    assert_eq!(heap.stats().live_roots, 1);
    assert_eq!(heap.number_value(table, 1.0).unwrap(), Value::Float(-73.5));
    assert_eq!(heap.published_token(table), Ok(token.raw()));
    assert_eq!(
        host.borrow_resource_with_key::<LuaTableResource>(token, &LuaTableResource::key())
            .unwrap()
            .get()
            .table(),
        table
    );

    to(&mut run, hot.hit, 0);
    let vm = run.probe_vm();
    let [Value::Array(hit)] = vm.stack() else {
        panic!("cache hit must return the original table");
    };
    assert!(std::ptr::eq(issued.as_ptr(), Arc::as_ptr(hit)));
    let hit = vm.stack()[0].clone();
    assert_eq!(class(vm, &hit), GuestClass::Table(table));
    drop(hit);
    finish(&mut run, -73.5);
    let after = crate::heap::stats(&mut run.probe_vm().host_context()).unwrap();
    assert_eq!(
        (after.collections, after.live_nodes),
        (before.collections + 1, 1)
    );
    println!(
        "{main} / {module}: collections {before_child} -> {} -> {}; cold load and cache hit share {table:?}",
        before.collections, after.collections
    );
    run.close().unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn strict_fixed_module_owner_reset_is_cold_after_scope_quiescence() {
    use crate::heap::{GuestClass, LuaHeap};
    use fixed_module_support::*;
    use std::task::{Context, Poll, Waker};
    use vm::{Value, VmStatus};
    let bundle = bundle("write-first-read-second.lua");
    let [cold, _] = bundle.request_sites();
    let mut old = stepper(bundle.clone());
    to(&mut old, cold.commit, 0);
    let first_scope = old.probe_vm().execution_scope().resources().arena_id();
    let first_table = root(old.probe_vm()).unwrap();
    let first_value = old.probe_vm().stack().last().unwrap().clone();
    let mut other = stepper(bundle);
    to(&mut other, cold.commit, 0);
    assert_ne!(
        other.probe_vm().execution_scope().resources().arena_id(),
        first_scope
    );
    assert_ne!(root(other.probe_vm()), Some(first_table));
    assert!(!matches!(
        class(other.probe_vm(), &first_value),
        GuestClass::Table(_)
    ));
    finish(&mut old, 73.0);
    old.probe_vm().reset_for_reuse().unwrap();
    assert!(old.run().is_err());
    assert!(matches!(
        old.probe_vm()
            .poll_reset_for_reuse(&mut Context::from_waker(Waker::noop())),
        Poll::Ready(Ok(()))
    ));
    assert!(old.run().is_err());
    assert!(
        old.probe_vm()
            .host_context()
            .scope_state::<LuaHeap>()
            .is_none()
    );
    old.probe_restart_after_reset().unwrap();
    assert_ne!(
        old.probe_vm().execution_scope().resources().arena_id(),
        first_scope
    );
    assert!(root(old.probe_vm()).is_none());
    assert!(!matches!(
        class(old.probe_vm(), &first_value),
        GuestClass::Table(_)
    ));
    old.probe_vm().set_fuel(1000);
    assert_eq!(old.run().unwrap(), VmStatus::Halted);
    assert_eq!(old.probe_vm().stack(), &[Value::Float(73.0)]);
    assert_eq!(
        crate::heap::stats(&mut old.probe_vm().host_context())
            .unwrap()
            .collections,
        2
    );
    old.close().unwrap();
    assert!(old.probe_vm().execution_scope().is_quiescent());
    assert!(
        old.probe_vm()
            .host_context()
            .scope_state::<LuaHeap>()
            .is_none()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn strict_fixed_module_owner_failure_clears_only_loading() {
    use fixed_module_support::*;
    use std::num::NonZeroU64;
    use vm::VmError;
    let bundle = bundle("write-first-read-second.lua");
    let [cold, _] = bundle.request_sites();
    for (ip, ready) in [(cold.begin, false), (cold.commit, true)] {
        let mut run = stepper(bundle.clone());
        to(&mut run, ip, 0);
        let root_before = root(run.probe_vm());
        assert_eq!(root_before.is_some(), ready);
        let expected = VmError::HostError("injected candidate error".into());
        let got = run.probe_fail(expected).unwrap_err();
        assert!(matches!(got, VmError::HostError(s) if s == "injected candidate error"));
        assert_eq!(root(run.probe_vm()), root_before);
        assert!(run.run().is_err());
        assert!(run.resume_fuel(NonZeroU64::MIN).is_err());
        run.close().unwrap();
    }
    let mut cancelled = stepper(bundle);
    to(&mut cancelled, cold.begin, 0);
    cancelled.cancel();
    assert_eq!(root(cancelled.probe_vm()), None);
    assert!(cancelled.resume_fuel(NonZeroU64::MIN).is_err());
    cancelled.close().unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn strict_fixed_module_owner_enters_allocation_with_an_ordinary_release_tail() {
    use crate::heap::{self, GuestClass, SavedTailPhase};
    use fixed_module_support::*;
    let bundle = bundle("write-first-read-second.lua");
    let [cold, _] = bundle.request_sites();
    let allocate = ips(&bundle, "lua_internal::new_table_at_safepoint")[0];
    let write = *ips(&bundle, "lua_internal::set_edge").last().unwrap();
    let collect = ips(&bundle, "lua_internal::collect")[0];
    let mut run = stepper(bundle);
    to(&mut run, allocate, 1);
    let dead = heap::publish_guest(&mut run.probe_vm().host_context()).unwrap();
    let GuestClass::Table(dead_table) = class(run.probe_vm(), &dead) else {
        panic!("orphan not issued");
    };
    heap::with_heap(&mut run.probe_vm().host_context(), |heap| {
        heap.scheduler_stop();
        Ok(())
    })
    .unwrap();
    heap::collect_until_published(&mut run.probe_vm().host_context()).unwrap();
    let tail = heap::saved_tail_state(&mut run.probe_vm().host_context())
        .unwrap()
        .unwrap();
    assert_eq!(tail.phase, SavedTailPhase::Release);
    assert!(tail.cursor < tail.dead_len);
    assert!(
        heap::with_heap(&mut run.probe_vm().host_context(), |h| h.set_number_scalar(
            dead_table,
            1.0,
            vm::Value::Float(1.0)
        ))
        .is_err()
    );
    let before = heap::stats(&mut run.probe_vm().host_context())
        .unwrap()
        .collections;
    to(&mut run, write, 1);
    let value = run.probe_vm().stack()[0].clone();
    let GuestClass::Table(table) = class(run.probe_vm(), &value) else {
        panic!("late table not issued");
    };
    assert_ne!(dead_table.slot(), table.slot());
    assert_eq!(
        heap::saved_tail_state(&mut run.probe_vm().host_context()).unwrap(),
        Some(tail)
    );
    to(&mut run, collect, 1);
    assert_eq!(
        heap::with_heap(&mut run.probe_vm().host_context(), |h| h
            .number_value(table, 1.0))
        .unwrap(),
        vm::Value::Float(41.0)
    );
    to(&mut run, cold.commit, 0);
    assert_eq!(
        heap::stats(&mut run.probe_vm().host_context())
            .unwrap()
            .collections,
        before + 2
    );
    assert!(
        heap::saved_tail_state(&mut run.probe_vm().host_context())
            .unwrap()
            .is_none()
    );
    let committed = run.probe_vm().stack()[0].clone();
    same(run.probe_vm(), &value, table);
    same(run.probe_vm(), &committed, table);
    finish(&mut run, 73.0);
    println!(
        "ordinary tail before allocation: {tail:?}, old slot {}, new slot {}, child collection delta=2",
        dead_table.slot(),
        table.slot()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn strict_fixed_module_owner_scheduler_retains_only_reachable_graph() {
    use crate::heap::{self, GuestClass, LuaHeap};
    use fixed_module_support::*;
    for (mode, expected_delta) in [
        ("full", 1),
        ("omitted", 0),
        ("saved-mark", 1),
        ("ordinary-tail", 2),
        ("auto-due", 2),
    ] {
        let bundle = bundle(SCOPE_CASE);
        let [cold, hot] = bundle.request_sites();
        let caller_collect = ips(&bundle, "lua_internal::collect")[0];
        let mut run = stepper(bundle);
        to(&mut run, cold.commit, 0);
        let value = run.probe_vm().stack().last().unwrap().clone();
        let GuestClass::Table(cache) = class(run.probe_vm(), &value) else {
            panic!("commit did not return the issued table");
        };
        to(&mut run, caller_collect, 0);
        let [watch, child, unrelated] = std::array::from_fn(|_| {
            let v = heap::publish_guest(&mut run.probe_vm().host_context()).unwrap();
            let GuestClass::Table(table) = class(run.probe_vm(), &v) else {
                panic!("diagnostic table not issued");
            };
            table
        });
        let watcher_frame = heap::with_heap(&mut run.probe_vm().host_context(), |h| {
            let mode = h.alloc()?;
            h.set_mode_scalar(mode, vm::Value::string("v"))?;
            h.set_metatable(watch, Some(mode))?;
            let frame = h.enter_roots(1)?;
            h.write_root(frame, 0, watch)?;
            h.set_number_edge(cache, 2.0, child)?;
            h.set_number_edge(watch, 1.0, cache)?;
            h.set_number_edge(watch, 2.0, child)?;
            h.set_number_edge(watch, 3.0, unrelated)?;
            Ok(frame)
        })
        .unwrap();
        let before = heap::stats(&mut run.probe_vm().host_context())
            .unwrap()
            .collections;
        let packet = crate::host_owner::allocation_safepoint_roots(
            &mut run.probe_vm().host_context(),
            &vm::Value::array(vec![]),
        )
        .unwrap();
        let exact = crate::host_owner::SchedulerRoots::Exact(&packet);
        match mode {
            "omitted" => {}
            "full" => to(&mut run, caller_collect + 4, 0),
            "saved-mark" => {
                heap::with_heap(&mut run.probe_vm().host_context(), |h| {
                    h.scheduler_set_stepmul(1);
                    Ok(())
                })
                .unwrap();
                assert!(
                    !heap::scheduler_step_with_roots(&mut run.probe_vm().host_context(), 1, exact)
                        .unwrap()
                );
                assert!(heap::saved_mark_watch(&run.probe_vm().host_context()).is_some());
                to(&mut run, caller_collect + 4, 0);
            }
            "ordinary-tail" => {
                heap::collect_until_published(&mut run.probe_vm().host_context()).unwrap();
                let tail = heap::saved_tail_state(&mut run.probe_vm().host_context())
                    .unwrap()
                    .unwrap();
                assert!(tail.cursor < tail.dead_len);
                let fresh = heap::publish_guest(&mut run.probe_vm().host_context()).unwrap();
                assert!(matches!(
                    class(run.probe_vm(), &fresh),
                    GuestClass::Table(_)
                ));
                to(&mut run, caller_collect + 4, 0);
                assert!(!matches!(
                    class(run.probe_vm(), &fresh),
                    GuestClass::Table(_)
                ));
            }
            "auto-due" => {
                heap::with_heap(&mut run.probe_vm().host_context(), |h| {
                    h.scheduler_restart(0);
                    h.scheduler_step_threshold(0);
                    Ok(())
                })
                .unwrap();
                heap::publish_with_safepoint_roots(&mut run.probe_vm().host_context(), exact)
                    .unwrap();
                let mut host = run.probe_vm().host_context();
                assert_eq!(heap::stats(&mut host).unwrap().collections, before);
                assert_eq!(
                    heap::saved_tail_state(&mut host).unwrap().unwrap().phase,
                    heap::SavedTailPhase::Release
                );
                assert_eq!(
                    heap::number_edge_watch(&host, watch, 1.0).and_then(|e| e.value_slot),
                    Some(cache.slot())
                );
                assert_eq!(
                    heap::number_edge_watch(&host, watch, 2.0).and_then(|e| e.value_slot),
                    Some(child.slot())
                );
                assert_eq!(
                    heap::number_edge_watch(&host, watch, 3.0).and_then(|e| e.value_slot),
                    None
                );
                to(&mut run, caller_collect + 4, 0);
            }
            _ => unreachable!(),
        }
        let host = run.probe_vm().host_context();
        let observed =
            |key| heap::number_edge_watch(&host, watch, key).and_then(|edge| edge.value_slot);
        assert_eq!(observed(1.0), Some(cache.slot()), "{mode}: cache weak cell");
        assert_eq!(
            observed(2.0),
            Some(child.slot()),
            "{mode}: strong descendant weak cell"
        );
        assert_eq!(
            observed(3.0),
            (expected_delta == 0).then_some(unrelated.slot()),
            "{mode}: orphan weak cell"
        );
        assert_eq!(
            host.scope_state::<LuaHeap>().unwrap().stats().collections,
            before + expected_delta,
            "{mode}"
        );
        println!(
            "{mode}: cache/subtree reachable; complete delta {expected_delta}; orphan {:?}",
            observed(3.0)
        );
        heap::with_heap(&mut run.probe_vm().host_context(), |h| {
            h.leave_roots(watcher_frame)
        })
        .unwrap();
        to(&mut run, hot.hit, 0);
        let hit = run.probe_vm().stack()[0].clone();
        same(run.probe_vm(), &hit, cache);
        finish(&mut run, 73.0);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn strict_fixed_module_owner_root_cap_rejects_allocation_without_mutation() {
    use crate::heap::{self, LuaHeap};
    use fixed_module_support::*;
    use std::num::NonZeroU64;
    for width in [14, 15] {
        let bundle = bundle("write-first-read-second.lua");
        let allocate = ips(&bundle, "lua_internal::new_table_at_safepoint")[0];
        let mut run = stepper(bundle);
        to(&mut run, allocate, 1);
        let (frame, before, scheduler) = heap::with_heap(&mut run.probe_vm().host_context(), |h| {
            let frame = h.enter_roots(width)?;
            Ok((frame, h.stats(), h.scheduler_state()))
        })
        .unwrap();
        if width == 14 {
            to(&mut run, allocate + 4, 1);
            heap::with_heap(&mut run.probe_vm().host_context(), |h| h.leave_roots(frame)).unwrap();
            finish(&mut run, 73.0);
        } else {
            let error = (0..8)
                .find_map(|_| run.resume_fuel(NonZeroU64::MIN).err())
                .expect("allocation escaped cap");
            assert!(
                error.to_string().contains("lua heap root capacity"),
                "{error}"
            );
            let host = run.probe_vm().host_context();
            let heap = host.scope_state::<LuaHeap>().unwrap();
            assert_eq!(heap.stats(), before);
            assert_eq!(heap.scheduler_state(), scheduler);
            assert!(run.run().is_err());
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn strict_fixed_module_owner_fails_closed_on_tail_at_commit() {
    use crate::heap;
    use fixed_module_support::*;
    use std::num::NonZeroU64;
    let bundle = bundle("write-first-read-second.lua");
    let [cold, _] = bundle.request_sites();
    let mut run = stepper(bundle);
    to(&mut run, cold.commit - 4, 0);
    let host = &mut run.probe_vm().host_context();
    heap::publish_guest(host).unwrap();
    heap::collect_until_published(host).unwrap();
    let tail = heap::saved_tail_state(host).unwrap().unwrap();
    assert_eq!(tail.phase, heap::SavedTailPhase::Release);
    let error = (0..8)
        .find_map(|_| run.resume_fuel(NonZeroU64::MIN).err())
        .expect("commit accepted a published tail");
    assert!(error.to_string().contains("sweep"), "{error}");
    assert!(root(run.probe_vm()).is_none());
    assert_eq!(
        heap::saved_tail_state(&mut run.probe_vm().host_context()).unwrap(),
        Some(tail)
    );
    assert!(run.run().is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn strict_fixed_module_owner_commit_rejects_wrong_carrier_and_wrong_site() {
    use crate::heap::{self, HeapError};
    use fixed_module_support::*;
    use std::sync::Arc;
    use vm::Value;
    let bundle = bundle("write-first-read-second.lua");
    let [cold, hot] = bundle.request_sites();
    let mut foreign = stepper(bundle.clone());
    to(&mut foreign, cold.commit - 4, 0);
    let foreign = foreign.probe_vm().stack()[1].clone();
    let mut run = stepper(bundle);
    to(&mut run, cold.commit - 4, 0);
    let vm = run.probe_vm();
    let original = vm.stack()[1].clone();
    let Value::Array(carrier) = &original else {
        panic!("missing child return")
    };
    let forged = Value::Array(Arc::new(carrier.as_ref().clone()));
    let program = std::ptr::from_ref(vm.program());
    let scope = vm.execution_scope().resources().arena_id();
    for value in [&foreign, &forged, &Value::Bool(false)] {
        assert_eq!(
            heap::with_heap(&mut vm.host_context(), |h| h.module_cache_dispatch(
                program,
                scope,
                0,
                cold.commit,
                1,
                Some(value)
            )),
            Err(HeapError::StaleHandle)
        );
    }
    for (ip, op, depth, data) in [
        (cold.begin, 0, 0, None),
        (hot.commit, 1, 0, Some(&original)),
        (cold.commit, 1, 1, Some(&original)),
    ] {
        assert!(
            heap::with_heap(&mut vm.host_context(), |h| h
                .module_cache_dispatch(program, scope, depth, ip, op, data))
            .is_err()
        );
    }
    assert!(root(vm).is_none());
    to(&mut run, cold.commit, 0);
    assert!(root(run.probe_vm()).is_some());
    finish(&mut run, 73.0);
}

#[cfg(target_os = "linux")]
#[test]
fn strict_fixed_module_owner_rejects_private_tail_before_allocation() {
    use crate::heap::{self, LuaHeap, TailOrigin};
    use fixed_module_support::*;
    use std::num::NonZeroU64;
    let bundle = bundle("write-first-read-second.lua");
    let allocate = ips(&bundle, "lua_internal::new_table_at_safepoint")[0];
    let mut run = stepper(bundle);
    to(&mut run, allocate, 1);
    let host = &mut run.probe_vm().host_context();
    heap::publish_guest(host).unwrap();
    heap::collect_pending_finalizers(host).unwrap();
    assert_eq!(
        host.scope_state::<LuaHeap>().unwrap().sweep_tail_origin(),
        Some(TailOrigin::Finalizer)
    );
    let tail = heap::saved_tail_state(host).unwrap().unwrap();
    assert!(tail.cursor < tail.dead_len);
    let before = heap::stats(host).unwrap();
    let error = (0..8)
        .find_map(|_| run.resume_fuel(NonZeroU64::MIN).err())
        .expect("allocation crossed a private tail");
    assert_eq!(error.to_string(), "host error: lua sweep is still pending");
    let mut host = run.probe_vm().host_context();
    assert_eq!(heap::stats(&mut host).unwrap(), before);
    assert_eq!(heap::saved_tail_state(&mut host).unwrap(), Some(tail));
    assert!(root(run.probe_vm()).is_none());
}

#[cfg(target_os = "linux")]
#[test]
fn strict_fixed_module_owner_preserves_original_full_collect_error() {
    use crate::heap::{self, LuaHeap};
    use fixed_module_support::*;
    use std::num::NonZeroU64;
    let bundle = bundle("write-first-read-second.lua");
    let collect = ips(&bundle, "lua_internal::collect")[0];
    let mut run = stepper(bundle);
    to(&mut run, collect, 1);
    let frame = run
        .probe_vm()
        .host_context()
        .scope_state::<LuaHeap>()
        .unwrap()
        .current_frame()
        .unwrap();
    let before = heap::with_heap(&mut run.probe_vm().host_context(), |h| {
        h.enter_roots(15)?;
        Ok(h.stats())
    })
    .unwrap();
    let error = (0..8)
        .find_map(|_| run.resume_fuel(NonZeroU64::MIN).err())
        .expect("child full accepted a 17-slot packet");
    assert_eq!(error.to_string(), "host error: lua heap root capacity");
    let mut host = run.probe_vm().host_context();
    assert_eq!(heap::stats(&mut host).unwrap(), before);
    assert_eq!(
        host.scope_state::<LuaHeap>()
            .unwrap()
            .rooted_table(frame, 0),
        Ok(None)
    );
    assert!(run.resume_fuel(NonZeroU64::MIN).is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn strict_fixed_module_owner_keeps_ready_root_on_guest_caller_error() {
    use crate::heap;
    use fixed_module_support::*;
    use std::num::NonZeroU64;
    let bundle = bundle("write-first-read-second.lua");
    let [_, hot] = bundle.request_sites();
    let read = ips(&bundle, "lua_internal::read_number")[0];
    let mut run = stepper(bundle);
    to(&mut run, hot.hit, 0);
    let table = root(run.probe_vm()).unwrap();
    let value = run.probe_vm().stack()[0].clone();
    to(&mut run, read, 0);
    heap::with_heap(&mut run.probe_vm().host_context(), |h| {
        h.clear_number_edge(table, 1.0)
    })
    .unwrap();
    let error = (0..8)
        .find_map(|_| run.resume_fuel(NonZeroU64::MIN).err())
        .expect("checked numeric read accepted missing field");
    assert!(matches!(error, vm::VmError::HostError(_)));
    assert_eq!(root(run.probe_vm()), Some(table));
    same(run.probe_vm(), &value, table);
    assert!(run.resume_fuel(NonZeroU64::MIN).is_err());
    run.close().unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn strict_fixed_module_owner_rejects_a_reused_slot_generation() {
    use crate::heap::{self, GuestClass, HeapError};
    use fixed_module_support::*;
    let bundle = bundle("write-first-read-second.lua");
    let [cold, _] = bundle.request_sites();
    let allocate = ips(&bundle, "lua_internal::new_table_at_safepoint")[0];
    let mut run = stepper(bundle);
    to(&mut run, allocate, 1);
    let old = heap::publish_guest(&mut run.probe_vm().host_context()).unwrap();
    let GuestClass::Table(old_table) = class(run.probe_vm(), &old) else {
        panic!("old carrier was not issued");
    };
    heap::scheduler_collect(&mut run.probe_vm().host_context()).unwrap();
    to(&mut run, cold.commit - 4, 0);
    let issued = run.probe_vm().stack()[1].clone();
    let GuestClass::Table(new_table) = class(run.probe_vm(), &issued) else {
        panic!("new carrier was not issued");
    };
    assert_eq!(old_table.slot(), new_table.slot());
    assert_ne!(old_table, new_table);
    let vm = run.probe_vm();
    let program = std::ptr::from_ref(vm.program());
    let scope = vm.execution_scope().resources().arena_id();
    assert_eq!(
        heap::with_heap(&mut vm.host_context(), |h| h.module_cache_dispatch(
            program,
            scope,
            0,
            cold.commit,
            1,
            Some(&old)
        )),
        Err(HeapError::StaleHandle)
    );
    assert!(root(vm).is_none());
    to(&mut run, cold.commit, 0);
    assert_eq!(root(run.probe_vm()), Some(new_table));
    finish(&mut run, 73.0);
}

#[test]
fn strict_ipairs_dense_table_reads_in_iteration_order() {
    // Doubling before each pair makes the result depend on iteration order.
    let source = "local total = 0\nlocal t = {4, 7, 9}\nfor i, v in ipairs(t) do\n  total = total + total\n  total = total + i\n  total = total + v\nend\nreturn total\n";
    super::run_program(super::compile_source(source), LuaCollection::Enabled, 50);
}

#[test]
fn strict_ipairs_stops_at_first_hole_and_reads_updated_values() {
    for (source, expected) in [
        (
            "local total = 0\nlocal t = {}\nfor i, v in ipairs(t) do\n  total = total + i\n  total = total + v\nend\nreturn total\n",
            0,
        ),
        (
            "local total = 0\nlocal t = {4, 7, 9}\nt[2] = nil\nfor i, v in ipairs(t) do\n  total = total + i\n  total = total + v\nend\nreturn total\n",
            5,
        ),
        (
            "local total = 0\nlocal t = {4, 7, 9}\nt[2] = 9\nfor i, v in ipairs(t) do\n  total = total + i\n  total = total + v\nend\nreturn total\n",
            28,
        ),
        (
            "local total = 0\nlocal values = {2, 5}\nfor index, item in ipairs(values) do\n  total = total + item\n  total = total + index\nend\nreturn total\n",
            10,
        ),
    ] {
        super::run_program(
            super::compile_source(source),
            LuaCollection::Enabled,
            expected,
        );
    }
}

#[test]
fn strict_ipairs_refuses_a_visible_lua52_lexical_environment() {
    use super::{Phase, PlanErrorKind, catalog, plan};

    let source = "local total = 0\nlocal t = {4, 5}\nlocal _ENV = {}\nfor i, v in ipairs(t) do\n  total = total + v\nend\nreturn total\n";
    let err = plan::seal_source(source, &catalog()).expect_err("ipairs uses the visible _ENV");
    assert_eq!(err.phase, Phase::Plan);
    assert_eq!(err.span.start as usize, source.find("for i, v").unwrap());
    assert_eq!(
        err.span.end as usize,
        source.find("end\nreturn").unwrap() + 3
    );
    assert_eq!(
        err.kind,
        PlanErrorKind::UnsupportedStatement {
            shape: "generic for"
        }
    );
}

#[test]
fn strict_ipairs_ignores_environment_names_outside_their_lua52_role() {
    let tail = "for i, v in ipairs(t) do\n  total = total + v\nend\n";
    for source in [
        format!("local total = 0\nlocal t = {{4, 5}}\n{tail}local _ENV = {{}}\nreturn total\n"),
        format!("local total = 0\nlocal t = {{4, 5}}\nlocal _G = {{}}\n{tail}return total\n"),
        format!("local total = 0\nlocal t = {{4, 5}}\ndo\n  local _ENV = {{}}\nend\n{tail}return total\n"),
        "local total = 0\nlocal t = {4, 5}\nfor i, _ENV in ipairs(t) do\n  total = total + _ENV\nend\nreturn total\n".to_string(),
    ] {
        super::run_program(super::compile_source(&source), LuaCollection::Enabled, 9);
    }
    super::run_program(
        super::compile_source("local _ENV = 9\nreturn _ENV\n"),
        LuaCollection::Enabled,
        9,
    );
}

#[test]
fn strict_ipairs_proves_the_first_empty_slot_after_ordered_writes() {
    let dense_32 = ["1"; 32].join(", ");
    let tail =
        "for i, v in ipairs(t) do\n  total = total + i\n  total = total + v\nend\nreturn total\n";
    for (setup, expected) in [
        ("local t = {4}\nt[2] = 7\nt[3] = 9\n".to_string(), 26),
        ("local t = {4, 7, 9}\nt[3] = nil\n".to_string(), 14),
        (
            "local t = {}\nt[1] = 4\nt[2] = 7\nt[3] = 9\n".to_string(),
            26,
        ),
        (format!("local t = {{{dense_32}}}\n"), 560),
        (format!("local t = {{{dense_32}, 1}}\nt[33] = nil\n"), 560),
        ("local t = {4}\nt[33] = 99\n".to_string(), 5),
    ] {
        let source = format!("local total = 0\n{setup}{tail}");
        super::run_program(
            super::compile_source(&source),
            LuaCollection::Enabled,
            expected,
        );
    }
}

#[test]
fn strict_ipairs_refuses_unproved_prefix_values_and_bodies() {
    use super::{Phase, PlanErrorKind, catalog, plan};

    let dense_32 = ["1"; 32].join(", ");
    let dense_33 = format!("local t = {{{dense_32}, 1}}\n");
    for (setup, body) in [
        (dense_33.as_str(), "total = total + v"),
        (
            "local t = {4, 7}\nlocal value = 9\nt[2] = value\n",
            "total = total + v",
        ),
        ("local t = {4, 7}\n", "t[2] = 9"),
    ] {
        let source = format!(
            "local total = 0\n{setup}for i, v in ipairs(t) do\n  {body}\nend\nreturn total\n"
        );
        let err = plan::seal_source(&source, &catalog()).unwrap_err();
        assert_eq!(err.phase, Phase::Plan, "{source}");
        assert_eq!(
            err.span.start as usize,
            source.find("for i, v").unwrap(),
            "{source}"
        );
        assert_eq!(
            err.span.end as usize,
            source.find("end\nreturn").unwrap() + 3,
            "{source}"
        );
        assert_eq!(
            err.kind,
            PlanErrorKind::UnsupportedStatement {
                shape: "generic for"
            },
            "{source}"
        );
    }
}

#[test]
fn strict_ipairs_allows_writes_to_a_distinct_table() {
    let source = "local t = {4, 7}\nlocal other = {0}\nfor i, v in ipairs(t) do\n  other[1] = v\nend\nlocal value = other[1]\nreturn value\n";
    super::run_program(super::compile_source(source), LuaCollection::Enabled, 7);
}

#[test]
fn strict_ipairs_keeps_generic_iterator_refusals_for_unproved_sources() {
    use super::{Phase, PlanErrorKind, catalog, plan};

    let cases = [
        (
            "local total = 0\nlocal t = {4, 7, 9}\nlocal ipairs = 0\nfor i, v in ipairs(t) do\n  total = total + v\nend\nreturn total\n",
            PlanErrorKind::UnsupportedStatement {
                shape: "generic for",
            },
        ),
        (
            "local total = 0\nlocal t = {4, 7, 9}\nlocal alias = t\nfor i, v in ipairs(t) do\n  total = total + v\nend\nreturn total\n",
            PlanErrorKind::UnsupportedExpression {
                shape: "local initializer aliases another local",
            },
        ),
        (
            "local total = 0\nlocal t = {4, 7, 9}\nfor i, v in ipairs(unknown) do\n  total = total + v\nend\nreturn total\n",
            PlanErrorKind::UnsupportedStatement {
                shape: "generic for",
            },
        ),
        (
            "local total = 0\nlocal t = {4, 7, 9}\nfor i, v in next, t do\n  total = total + v\nend\nreturn total\n",
            PlanErrorKind::UnsupportedStatement {
                shape: "generic for",
            },
        ),
        (
            "local total = 0\nlocal t = {4, 7, 9}\nfor i, v in ipairs(t) do\n  t[1] = 6\n  total = total + v\nend\nreturn total\n",
            PlanErrorKind::UnsupportedStatement {
                shape: "generic for",
            },
        ),
    ];
    for (source, expected) in cases {
        let error = plan::seal_source(source, &catalog()).unwrap_err();
        assert_eq!(error.phase, Phase::Plan, "{source}\n{error}");
        assert_eq!(error.kind, expected, "{source}\n{error}");
    }
}

// ---------------------------------------------------------------------------
// Guest-source evidence for the remaining host-injection review arms.
// ---------------------------------------------------------------------------

/// A completed cycle before the weak orphan exists must be produced by the
/// guest, not by completing a cycle through the host. The source sets pause,
/// collects its four caller tables through the ordinary source collect, and
/// only then allocates the weak-only orphan and the selected safepoint table.
#[test]
fn strict_source_collect_arms_the_below_threshold_safepoint() {
    use super::plan::{self, BuiltinOp, CallablePlan, HostOrigin};
    use vm::{OpCode, Value, VmStatus};

    const SOURCE: &str = "\
local root = {}
local child = {}
root.child = child
local weak = {}
local mode = {}
mode.__mode = 'v'
setmetatable(weak, mode)
collectgarbage('setpause', 200)
collectgarbage('collect')
do
  local orphan = {}
  weak[1] = orphan
end
local t = {7.0}
return 9.0
";

    let sealed =
        plan::seal_source(SOURCE, &super::catalog()).expect("guest collect before the allocation seals");
    let Some(CallablePlan::AllocationSafepoint(safepoint)) = sealed.callable() else {
        panic!("the guest-height source must select the allocation safepoint");
    };
    let roots = safepoint
        .roots
        .iter()
        .map(|binding| sealed.bindings()[*binding].name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(roots, ["root", "child", "weak", "mode"]);
    assert_eq!(
        sealed.calls()[safepoint.alloc as usize].origin,
        HostOrigin::SafepointNewTable,
    );
    let collect_sites = sealed
        .sites()
        .iter()
        .filter(|site| site.decision.op() == BuiltinOp::CollectGarbageCollect)
        .collect::<Vec<_>>();
    assert_eq!(
        collect_sites.len(),
        1,
        "the only collection before the selected allocation is the guest statement"
    );
    let collect_roots = collect_sites[0]
        .roots
        .iter()
        .map(|binding| sealed.bindings()[*binding].name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        collect_roots,
        ["root", "child", "weak", "mode"],
        "the guest collect stages the four live caller tables"
    );

    let program = super::compile_source(SOURCE);
    let code = super::decode_vmbc(&program.code);
    let call_ip = |name: &str| {
        let index = super::import_index(&program, name);
        code.iter()
            .find(|(_, op, args)| *op == OpCode::Call && super::call_import(args) == index)
            .map(|(ip, _, _)| *ip)
            .unwrap_or_else(|| panic!("no {name} call is projected"))
    };
    let collect_ip = call_ip("lua_internal::collect");
    let alloc_ip = call_ip("lua_internal::new_table_at_safepoint");
    let edge_ip = {
        let index = super::import_index(&program, "lua_internal::set_edge");
        code.iter()
            .filter(|(ip, op, args)| {
                *ip > alloc_ip && *op == OpCode::Call && super::call_import(args) == index
            })
            .map(|(ip, _, _)| *ip)
            .next()
            .expect("the immediate numeric write follows the constructor")
    };
    assert!(
        collect_ip < alloc_ip && alloc_ip < edge_ip,
        "the guest collect completes before the selected constructor"
    );

    let mut vm = {
        let mut vm = vm::Vm::new(program);
        let mut registry = vm::HostFunctionRegistry::empty();
        crate::host_owner::register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut vm).unwrap();
        crate::host_owner::install(&mut vm, crate::host_owner::Collection::Enabled).unwrap();
        vm
    };
    vm.set_fuel_check_interval(1).unwrap();

    fn step_until(vm: &mut vm::Vm, done: impl Fn(&vm::Vm) -> bool, label: &str) {
        for _ in 0..200_000 {
            if done(vm) {
                return;
            }
            vm.set_fuel(1);
            assert_eq!(
                vm.run().expect("guest source step"),
                VmStatus::Yielded,
                "{label}"
            );
        }
        panic!("{label}: pause point not reached");
    }
    let scheduler = |vm: &mut vm::Vm| {
        let mut host = vm.host_context();
        crate::heap::with_heap(&mut host, |heap| Ok(heap.scheduler_state()))
            .expect("scheduler record")
    };

    step_until(
        &mut vm,
        |vm| vm.call_depth() == 0 && vm.ip() > collect_ip,
        "after the guest collect",
    );
    let collected = scheduler(&mut vm);
    let collections_after_collect = {
        let mut host = vm.host_context();
        crate::heap::stats(&mut host).expect("stats after the guest collect").collections
    };
    assert_eq!(
        collections_after_collect, 1,
        "the guest collect itself completed exactly one cycle"
    );
    assert_eq!(collected.pause, 200, "the guest statement set pause 200");
    assert_eq!(
        collected.threshold,
        (collected.estimate / 100).saturating_mul(u64::from(collected.pause)),
        "completion installs the upstream (estimate/100)*pause threshold"
    );
    assert!(
        collected.threshold > collected.logical_total,
        "the guest cycle leaves the scheduler strictly below threshold: threshold {} total {}",
        collected.threshold,
        collected.logical_total
    );
    {
        let mut host = vm.host_context();
        assert!(
            !crate::heap::saved_sweep_tail(&mut host).expect("tail after the guest collect"),
            "a completed guest collect publishes no saved tail"
        );
        assert_eq!(
            crate::heap::saved_mark_query(&host),
            None,
            "a completed guest collect leaves no saved mark"
        );
    }

    step_until(
        &mut vm,
        |vm| vm.call_depth() == 0 && vm.ip() == alloc_ip,
        "immediately before the selected allocation",
    );
    let armed = scheduler(&mut vm);
    assert_eq!(
        (armed.pause, armed.threshold, armed.debt, armed.estimate),
        (
            collected.pause,
            collected.threshold,
            collected.debt,
            collected.estimate
        ),
        "the below-threshold orphan allocation advances no scheduler phase"
    );
    assert!(
        armed.threshold > armed.logical_total,
        "the selected allocation starts strictly below threshold: threshold {} total {}",
        armed.threshold,
        armed.logical_total
    );
    {
        let [Value::Array(packet)] = vm.stack() else {
            panic!("the selected allocation stages one packed root set: {:?}", vm.stack());
        };
        assert_eq!(packet.len(), 4, "the guest packet advertises the four caller tables");
    }
    let (weak, orphan) = {
        use crate::heap::{GuestClass, LuaHeap};

        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        let tables = crate::heap::live_tables(&host)
            .into_iter()
            .collect::<Vec<_>>();
        let weak = tables
            .iter()
            .copied()
            .find(|table| crate::heap::number_edge_watch(&host, *table, 1.0).is_some())
            .expect("the weak owner holds the orphan entry");
        let orphan = heap.number_value(weak, 1.0).expect("weak[1] reads");
        assert!(
            matches!(heap.guest_class(&orphan), GuestClass::Table(_)),
            "the weak-only orphan is a live issued table before the selected allocation"
        );
        (weak, orphan)
    };
    {
        use crate::heap::GuestClass;

        let host = vm.host_context();
        let heap = host.scope_state::<crate::heap::LuaHeap>().expect("owner heap");
        let issued = match heap.guest_class(&orphan) {
            GuestClass::Table(table) => table,
            other => panic!("the orphan must be an issued table: {other:?}"),
        };
        assert_eq!(
            heap.number_value(weak, 1.0).expect("weak[1] reads"),
            orphan,
            "the guest write kept the orphan under weak[1]"
        );
        assert!(heap.slot_is_live(issued.slot()));
    }

    step_until(
        &mut vm,
        |vm| vm.call_depth() == 0 && vm.ip() == edge_ip,
        "immediately before the immediate numeric write",
    );
    let at_edge = scheduler(&mut vm);
    assert_eq!(
        (at_edge.pause, at_edge.threshold, at_edge.debt, at_edge.estimate),
        (
            armed.pause,
            armed.threshold,
            armed.debt,
            armed.estimate
        ),
        "the below-threshold allocation advances no scheduler phase"
    );
    let result = {
        let alloc_pos = code
            .iter()
            .position(|(ip, _, _)| *ip == alloc_ip)
            .expect("the constructor instruction");
        let (_, store_op, store_args) = code.get(alloc_pos + 1).expect("the result store");
        assert_eq!(*store_op, OpCode::Stloc, "the issued result lands in a local");
        let value = vm.locals()[usize::from(store_args[0])].clone();
        let host = vm.host_context();
        let heap = host.scope_state::<crate::heap::LuaHeap>().expect("owner heap");
        let crate::heap::GuestClass::Table(table) = heap.guest_class(&value) else {
            panic!("the result local must name the issued table: {value:?}");
        };
        table
    };
    {
        use crate::heap::GuestClass;

        let host = vm.host_context();
        let heap = host.scope_state::<crate::heap::LuaHeap>().expect("owner heap");
        assert_eq!(
            heap.number_value(weak, 1.0).expect("weak[1] reads"),
            orphan,
            "the not-due allocation publishes no weak clearing"
        );
        assert!(matches!(heap.guest_class(&orphan), GuestClass::Table(_)));
        assert_eq!(
            heap.number_value(result, 1.0).expect("the pending entry reads"),
            Value::Null,
            "the immediate write has not executed yet"
        );
    }
    {
        let mut host = vm.host_context();
        assert!(
            !crate::heap::saved_sweep_tail(&mut host).expect("tail after the allocation"),
            "a not-due allocation starts no pulse and no tail"
        );
        assert_eq!(
            crate::heap::saved_mark_query(&host),
            None,
            "no mark is opened by a not-due allocation"
        );
    }
    vm.set_fuel(1);
    assert_eq!(
        vm.run().expect("the immediate numeric write"),
        VmStatus::Yielded,
        "one instruction step executes only the write"
    );
    {
        let host = vm.host_context();
        let heap = host.scope_state::<crate::heap::LuaHeap>().expect("owner heap");
        assert_eq!(
            heap.number_value(result, 1.0).expect("the written entry reads"),
            Value::Float(7.0),
            "the actual SetEdge(1.0, 7.0) executed"
        );
    }
    vm.clear_fuel();
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Float(9.0)]);
    {
        let mut host = vm.host_context();
        let stats = crate::heap::stats(&mut host).expect("final stats");
        assert_eq!(
            stats.collections, 1,
            "the below-threshold allocation starts no second cycle"
        );
        let host = vm.host_context();
        let heap = host.scope_state::<crate::heap::LuaHeap>().expect("owner heap");
        assert!(
            matches!(heap.guest_class(&orphan), crate::heap::GuestClass::Table(_)),
            "the weak-only orphan survives the not-due allocation"
        );
    }
}

/// The guest allocation pulse itself must park the Release tail: `restart(0)`
/// makes the next selected allocation due, the weak-only orphan is written by
/// source, and the published tail stops before Release drains it.
#[test]
fn strict_source_allocation_pulse_parks_a_release_tail() {
    use super::plan::{self, CallablePlan};
    use vm::{OpCode, Value, VmStatus};

    const SOURCE: &str = "\
local root = {}
local child = {}
root.child = child
local weak = {}
local mode = {}
mode.__mode = 'v'
setmetatable(weak, mode)
collectgarbage('restart', 0)
do
  local orphan = {}
  weak[1] = orphan
end
local t = {7.0}
return 9.0
";

    let sealed =
        plan::seal_source(SOURCE, &super::catalog()).expect("guest restart before the allocation seals");
    let Some(CallablePlan::AllocationSafepoint(safepoint)) = sealed.callable() else {
        panic!("the guest-height source must select the allocation safepoint");
    };
    let roots = safepoint
        .roots
        .iter()
        .map(|binding| sealed.bindings()[*binding].name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(roots, ["root", "child", "weak", "mode"]);

    let program = super::compile_source(SOURCE);
    let code = super::decode_vmbc(&program.code);
    let alloc_ip = {
        let index = super::import_index(&program, "lua_internal::new_table_at_safepoint");
        code.iter()
            .find(|(_, op, args)| *op == OpCode::Call && super::call_import(args) == index)
            .map(|(ip, _, _)| *ip)
            .expect("one selected allocation")
    };
    let mut vm = {
        let mut vm = vm::Vm::new(program);
        let mut registry = vm::HostFunctionRegistry::empty();
        crate::host_owner::register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut vm).unwrap();
        crate::host_owner::install(&mut vm, crate::host_owner::Collection::Enabled).unwrap();
        vm
    };
    vm.set_fuel_check_interval(1).unwrap();
    fn step_until(vm: &mut vm::Vm, done: impl Fn(&vm::Vm) -> bool, label: &str) {
        for _ in 0..200_000 {
            if done(vm) {
                return;
            }
            vm.set_fuel(1);
            assert_eq!(
                vm.run().expect("guest source step"),
                VmStatus::Yielded,
                "{label}"
            );
        }
        panic!("{label}: pause point not reached");
    }
    step_until(
        &mut vm,
        |vm| vm.call_depth() == 0 && vm.ip() == alloc_ip,
        "immediately before the due selected allocation",
    );
    let due = {
        let mut host = vm.host_context();
        crate::heap::with_heap(&mut host, |heap| Ok(heap.scheduler_state())).expect("scheduler")
    };
    assert_eq!(due.pause, 200);
    assert_eq!(due.estimate, 0);
    assert_eq!(
        due.threshold, due.logical_total,
        "the guest restart(0) arms the threshold at the current total"
    );
    {
        let [Value::Array(packet)] = vm.stack() else {
            panic!("the due allocation stages one packed root set: {:?}", vm.stack());
        };
        assert_eq!(packet.len(), 4);
    }
    let weak = {
        use crate::heap::{GuestClass, LuaHeap};

        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        let weak = crate::heap::live_tables(&host)
            .into_iter()
            .find(|table| crate::heap::number_edge_watch(&host, *table, 1.0).is_some())
            .expect("the weak owner holds the orphan entry");
        assert!(
            matches!(
                heap.guest_class(&heap.number_value(weak, 1.0).expect("weak[1] reads")),
                GuestClass::Table(_)
            ),
            "the source allocated the weak-only orphan before the due allocation"
        );
        weak
    };
    vm.set_fuel(1);
    assert_eq!(
        vm.run().expect("the due selected allocation"),
        VmStatus::Yielded,
        "one instruction step executes the allocation and its pulse"
    );
    assert!(vm.ip() > alloc_ip, "the allocation executed");
    vm.set_fuel(1);
    assert_eq!(
        vm.run().expect("store the issued allocation result"),
        VmStatus::Yielded
    );
    let result = {
        let alloc_pos = code
            .iter()
            .position(|(ip, _, _)| *ip == alloc_ip)
            .expect("the constructor instruction");
        let (_, store_op, store_args) = code.get(alloc_pos + 1).expect("the result store");
        assert_eq!(*store_op, OpCode::Stloc);
        vm.locals()[usize::from(store_args[0])].clone()
    };
    let (stats, tail, marked_result) = {
        let mut host = vm.host_context();
        let stats = crate::heap::stats(&mut host).expect("stats after the pulse");
        let tail = crate::heap::saved_tail_state(&mut host)
            .expect("tail after the pulse")
            .expect("the guest allocation pulse parks the Release tail");
        assert_eq!(tail.phase, crate::heap::SavedTailPhase::Release);
        assert_eq!((tail.cursor, tail.dead_len), (0, 1), "one judged-dead orphan; {tail:?}");
        assert_eq!(crate::heap::saved_mark_query(&host), None);
        let heap = host.scope_state::<crate::heap::LuaHeap>().expect("owner heap");
        let crate::heap::GuestClass::Table(table) = heap.guest_class(&result) else {
            panic!("the result local must name the issued table: {result:?}");
        };
        (stats, tail, crate::heap::table_marked(&host, table))
    };
    assert_eq!(stats.collections, 0, "publication alone reports no completion");
    assert!(marked_result, "the pulse marks the issued result before publication");
    {
        let host = vm.host_context();
        let heap = host.scope_state::<crate::heap::LuaHeap>().expect("owner heap");
        assert_eq!(
            heap.number_value(weak, 1.0).expect("weak[1] reads"),
            Value::Null,
            "publication clears the weak-only orphan"
        );
    }
    vm.clear_fuel();
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Float(9.0)]);
    assert_eq!(
        tail.cursor, 0,
        "the parked Release tail is still at its first dead slot"
    );
}

/// A weak entry cleared by a real guest collect must then read nil through the
/// private staged read. The source performs the clearing collection itself;
/// the host never removes the edge.
#[test]
fn strict_source_collect_clears_the_pending_table_argument() {
    use super::plan::{self, CallablePlan};
    use vm::{OpCode, Value, VmStatus};

    const SOURCE: &str = "\
local weak = {}
local mode = {}
mode.__mode = 'v'
setmetatable(weak, mode)
do
  local target = {}
  local child = {}
  local orphan = {}
  target.child = child
  weak[1] = target
  weak[2] = child
  weak[3] = orphan
  weak['1'] = 7
  weak.note = 7
end
collectgarbage('collect')
local function sweep()
  collectgarbage('collect')
  return nil
end
setmetatable(rawget(weak, 1), (sweep()))
collectgarbage('collect')
return 41
";

    let sealed = plan::seal_source(SOURCE, &super::catalog())
        .expect("the guest collect before the pending read seals");
    let Some(CallablePlan::PendingTableArgument(pending)) = sealed.callable() else {
        panic!("the guest-height source must select the pending table argument");
    };
    assert_eq!(
        pending.roots.len(),
        2,
        "the staged read keeps weak and mode only"
    );

    let program = super::compile_source(SOURCE);
    let code = super::decode_vmbc(&program.code);
    let read_ip = {
        let index = super::import_index(
            &program,
            super::plan::pending_table_argument::PENDING_READ_HOST,
        );
        code.iter()
            .find(|(_, op, args)| *op == OpCode::Call && super::call_import(args) == index)
            .map(|(ip, _, _)| *ip)
            .expect("one private staged read")
    };
    let callvalue_ip = code
        .iter()
        .find(|(_, op, _)| *op == OpCode::CallValue)
        .map(|(ip, _, _)| *ip)
        .expect("one lexical child call");
    let consumer_ip = {
        let index = super::import_index(&program, "lua_internal::set_metatable");
        code.iter()
            .filter(|(ip, op, args)| {
                *ip > callvalue_ip && *op == OpCode::Call && super::call_import(args) == index
            })
            .map(|(ip, _, _)| *ip)
            .next()
            .expect("one real consumer after the child")
    };
    assert!(read_ip < callvalue_ip && callvalue_ip < consumer_ip);

    let mut vm = {
        let mut vm = vm::Vm::new(program);
        let mut registry = vm::HostFunctionRegistry::empty();
        crate::host_owner::register(&mut registry).unwrap();
        registry.bind_vm_cached(&mut vm).unwrap();
        crate::host_owner::install(&mut vm, crate::host_owner::Collection::Enabled).unwrap();
        vm
    };
    vm.set_fuel_check_interval(1).unwrap();
    fn step_until(vm: &mut vm::Vm, done: impl Fn(&vm::Vm) -> bool, label: &str) {
        for _ in 0..200_000 {
            if done(vm) {
                return;
            }
            vm.set_fuel(1);
            assert_eq!(
                vm.run().expect("guest source step"),
                VmStatus::Yielded,
                "{label}"
            );
        }
        panic!("{label}: pause point not reached");
    }
    step_until(
        &mut vm,
        |vm| vm.call_depth() == 0 && vm.ip() > read_ip,
        "after the private staged read",
    );
    assert_eq!(
        vm.stack().last(),
        Some(&Value::Null),
        "the staged read returns the guest-cleared nil"
    );
    let (collections, weak) = {
        use crate::heap::LuaHeap;

        let mut host = vm.host_context();
        let stats = crate::heap::stats(&mut host).expect("stats after the staged read");
        let heap = host.scope_state::<LuaHeap>().expect("owner heap");
        let weak = crate::heap::live_tables(&host)
            .into_iter()
            .find(|table| crate::heap::number_edge_watch(&host, *table, 1.0).is_some())
            .expect("the weak owner keeps its cleared entry record");
        assert_eq!(
            heap.number_value(weak, 1.0).expect("weak[1] reads"),
            Value::Null,
            "the guest collect cleared weak[1]"
        );
        assert_eq!(
            heap.number_value(weak, 2.0).expect("weak[2] reads"),
            Value::Null,
            "the guest collect cleared weak[2]"
        );
        assert_eq!(
            heap.number_value(weak, 3.0).expect("weak[3] reads"),
            Value::Null,
            "the guest collect cleared weak[3]"
        );
        (stats.collections, weak)
    };
    assert_eq!(
        collections, 1,
        "the prefix guest collect ran before the staged read"
    );

    step_until(
        &mut vm,
        |vm| vm.call_depth() == 0 && vm.ip() == callvalue_ip,
        "the child packet after the nil read",
    );
    {
        let stack = vm.stack();
        let packet = stack.last().expect("child packet operand");
        let width = match packet {
            Value::Array(values) => values.len(),
            other => panic!("child packet is not a packed array: {other:?}"),
        };
        assert_eq!(width, 2, "the nil staged read appends no root");
    }
    step_until(
        &mut vm,
        |vm| vm.call_depth() == 0 && vm.ip() == consumer_ip,
        "the nil branch consumer pause",
    );
    {
        let mut host = vm.host_context();
        let stats = crate::heap::stats(&mut host).expect("stats at the consumer");
        assert_eq!(stats.collections, 2, "the child collection ran once");
        assert_eq!(stats.peak_roots, 2, "weak and mode only");
        assert_eq!(stats.live_roots, 0, "the child frame is back at baseline");
        assert_eq!(stats.last_marked, 2, "weak and mode were marked");
        let heap = host.scope_state::<crate::heap::LuaHeap>().expect("owner heap");
        assert_eq!(
            heap.number_value(weak, 1.0).expect("weak[1] reads"),
            Value::Null,
            "the guest-cleared entry stays nil through the child collection"
        );
    }
    vm.clear_fuel();
    let error = vm
        .run()
        .expect_err("the nil owner must reach the original consumer error");
    assert!(
        matches!(error, vm::VmError::HostError(ref message)
            if message.contains("metatable owner is not a live Lua table")),
        "{error}"
    );
}

/// The fixed-module entry grammar admits only request locals and numeric
/// writes. A watcher graph needs another local table, so the seal refuses it at
/// the exact initializer span.
#[test]
fn strict_fixed_module_entry_refuses_a_watcher_graph() {
    use super::plan;

    const NAME: &[u8] = b"pd_fixed_bundle_fixture";
    const MODULE: &str = "local t = {41}\ncollectgarbage('collect')\nreturn t\n";
    const WATCH_LOCAL: &str = "\
local a = require('pd_fixed_bundle_fixture')
a[1] = 73
local watch = {}
local b = require('pd_fixed_bundle_fixture')
return b[1]
";
    const WATCH_COLLECT: &str = "\
local a = require('pd_fixed_bundle_fixture')
a[1] = 73
collectgarbage('collect')
local b = require('pd_fixed_bundle_fixture')
return b[1]
";
    for (source, offending, line, message) in [
        (
            WATCH_LOCAL,
            "{}",
            3,
            "expected direct unshadowed literal require",
        ),
        (
            WATCH_COLLECT,
            "collectgarbage('collect')",
            3,
            "outside the fixed-module entry grammar",
        ),
    ] {
        let error = plan::fixed_module::seal_bundle(source, NAME, MODULE).unwrap_err();
        assert_eq!(error.origin, plan::fixed_module::Origin::Main);
        assert_eq!(error.phase, "Plan");
        assert_eq!(error.message, message, "{source}");
        let start = error.span.start as usize;
        let end = error.span.end as usize;
        assert_eq!(&source[start..end], offending, "{source}");
        assert_eq!(
            source[..start].matches('\n').count() + 1,
            line,
            "{source}"
        );
    }
}

/// The fixed-module runner's failure rollback has no guest-visible trigger:
/// the admitted grammar has no error-producing statement, writes are validated
/// numeric literals, keys are in 1..=16, the module shape is fixed, and a
/// returned field is proven initialized at Plan.
#[test]
fn strict_fixed_module_guest_grammar_cannot_raise_the_runner_failure() {
    use super::plan;

    const NAME: &[u8] = b"pd_fixed_bundle_fixture";
    const MODULE: &str = "local t = {41}\ncollectgarbage('collect')\nreturn t\n";
    const MAIN_VALID: &str = "\
local a = require('pd_fixed_bundle_fixture')
a[1] = 73
local b = require('pd_fixed_bundle_fixture')
return b[1]
";
    const ERROR_CALL: &str = "\
local a = require('pd_fixed_bundle_fixture')
a[1] = 73
error('boom')
local b = require('pd_fixed_bundle_fixture')
return b[1]
";
    const STRING_WRITE: &str = "\
local a = require('pd_fixed_bundle_fixture')
a[1] = 'boom'
local b = require('pd_fixed_bundle_fixture')
return b[1]
";
    const KEY_SEVENTEEN: &str = "\
local a = require('pd_fixed_bundle_fixture')
a[17] = 1
local b = require('pd_fixed_bundle_fixture')
return b[1]
";
    const RETURN_MISSING_FIELD: &str = "\
local a = require('pd_fixed_bundle_fixture')
a[1] = 73
local b = require('pd_fixed_bundle_fixture')
return b[2]
";
    const MODULE_ERROR: &str = "\
local t = {41}
error('boom')
collectgarbage('collect')
return t
";
    const MODULE_STEP: &str = "\
local t = {41}
collectgarbage('step')
return t
";
    for (source, module, offending, line, origin, phase, message) in [
        (
            ERROR_CALL,
            MODULE,
            "error('boom')",
            3,
            plan::fixed_module::Origin::Main,
            "Plan",
            "outside the fixed-module entry grammar",
        ),
        (
            STRING_WRITE,
            MODULE,
            "'boom'",
            2,
            plan::fixed_module::Origin::Main,
            "Plan",
            "expected a finite numeric literal",
        ),
        (
            KEY_SEVENTEEN,
            MODULE,
            "17",
            2,
            plan::fixed_module::Origin::Main,
            "Plan",
            "expected a fixed numeric key",
        ),
        (
            RETURN_MISSING_FIELD,
            MODULE,
            "b[2]",
            4,
            plan::fixed_module::Origin::Main,
            "Plan",
            "numeric return field is not initialized",
        ),
        (
            MAIN_VALID,
            MODULE_ERROR,
            "local t = {41}\nerror('boom')\ncollectgarbage('collect')\nreturn t",
            1,
            plan::fixed_module::Origin::Module,
            "Plan",
            "expected table initializer, full collection and return",
        ),
        (
            MAIN_VALID,
            MODULE_STEP,
            "collectgarbage('step')",
            2,
            plan::fixed_module::Origin::Module,
            "Plan",
            "expected direct unshadowed full collection",
        ),
    ] {
        let error = plan::fixed_module::seal_bundle(source, NAME, module).unwrap_err();
        assert_eq!(error.origin, origin, "{source}\n{error:?}");
        assert_eq!(error.phase, phase, "{source}\n{error:?}");
        assert_eq!(error.message, message, "{source}\n{error:?}");
        let text = if origin == plan::fixed_module::Origin::Main {
            source
        } else {
            module
        };
        let start = error.span.start as usize;
        let end = error.span.end as usize;
        assert_eq!(&text[start..end], offending, "{text}\n{error:?}");
        assert_eq!(text[..start].matches('\n').count() + 1, line);
    }
}
