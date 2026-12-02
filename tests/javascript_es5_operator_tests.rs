//! P5-A production expressions; oracle rows are original ES5 source, not IR.
use pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog as reference_array_effective_catalog;
use pd_vm_compat_frontends::{JAVASCRIPT_ES5_PLUGIN, javascript_es5_flavor};
use std::collections::{BTreeMap, BTreeSet};
use vm::{HostFunctionRegistry, Value, VmStatus};
// Reuse only the existing test-only observer, never an owning test target.
#[path = "javascript_es5/arity_observer.rs"]
mod observer;

fn field(value: &Value, key: &str) -> Value {
    let Value::Map(map) = value else {
        panic!("boxed result: {value:?}")
    };
    map.get(&Value::string(key)).expect("box field").clone()
}

fn grant_required_builtins(registry: &mut HostFunctionRegistry, program: &vm::Program) {
    let mut namespaced = BTreeMap::new();
    for namespace in vm::builtin_namespace_specs() {
        for member in namespace.members {
            let builtin = vm::resolve_builtin_namespace_call(namespace.namespace, member.name)
                .expect("listed namespace member");
            let name = format!("{}::{}", namespace.namespace, member.name);
            let index = builtin.call_index();
            assert!(
                namespaced.insert(index, (name, builtin)).is_none(),
                "multiple namespace members claim builtin index {index:#06x}"
            );
        }
    }

    // Core-only builtins and the installed host imports are not in this table.
    let mut required = BTreeSet::new();
    let mut ip = 0;
    while ip < program.code.len() {
        let opcode = vm::OpCode::try_from(program.code[ip]).expect("compiled opcode");
        let end = ip + 1 + opcode.operand_len();
        assert!(end <= program.code.len(), "truncated instruction at {ip}");
        if opcode == vm::OpCode::Call {
            let index = u16::from_le_bytes(
                program.code[ip + 1..ip + 3].try_into().expect("Call index"),
            );
            if namespaced.contains_key(&index) {
                required.insert(index);
            }
        }
        ip = end;
    }
    for prototype in &program.callable_prototypes {
        if let vm::CallableTarget::HostImport(index) = prototype.target
            && namespaced.contains_key(&index)
        {
            required.insert(index);
        }
    }

    let mut granted = BTreeSet::new();
    for index in &required {
        let (name, builtin) = &namespaced[index];
        assert_eq!(
            vm::BuiltinFunction::from_namespaced_name(name),
            Some(*builtin)
        );
        registry
            .allow_builtin(name.as_str())
            .expect("required builtin");
        granted.insert(*index);
    }
    assert_eq!(granted, required, "grants must match required builtin indices");
}

fn execute(source: &str, native: bool, observation: Option<observer::Observer>) -> Vec<Value> {
    let start = std::time::Instant::now();
    let catalog = reference_array_effective_catalog();
    let mut options = vm::CompileSourceFileOptions::new().with_host_api_catalog(catalog.clone());
    let forced_collection = !native
        && observation
            .as_ref()
            .is_some_and(|observer| observer.force_gc && observer.collect);
    let flavor = if let Some(observation) = observation {
        options = options.with_source_plugin(Box::leak(Box::new(observation)));
        vm::SourceFlavor::Plugin(vm::FrontendId::new("javascript-es5-arity-observe"))
    } else {
        options = options.with_source_plugin(&JAVASCRIPT_ES5_PLUGIN);
        javascript_es5_flavor()
    };
    eprintln!("P5_PHASE source-compile source={source:?}");
    let compiled = vm::compile_source_with_flavor_and_options_with_capture_certification(
        source, flavor, options,
    )
    .unwrap_or_else(|error| panic!("compile {source:?}: {error:?}"));
    let mut machine = compiled.into_vm().expect("source VM");
    if !native {
        machine.set_jit_config(vm::JitConfig {
            enabled: false,
            ..*machine.jit_config()
        });
        assert!(!machine.jit_config().enabled);
        let counts = (machine.aot_exec_count(), machine.jit_native_exec_count());
        assert_eq!(counts, (0, 0));
        eprintln!(
            "P5_INTERPRETER_BEFORE source={source:?} jit_enabled=false aot_exec={} jit_exec={}",
            counts.0, counts.1
        );
    }
    pd_vm_compat_frontends::runtime::array::initialize_typescript_owned_arrays(
        &mut machine,
        pd_vm_compat_frontends::runtime::array::OwnedArrayLimits::default(),
    )
    .expect("realm init");
    let mut registry = HostFunctionRegistry::restricted();
    pd_vm_compat_frontends::runtime::array::typescript_array_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("arrays");
    pd_vm_compat_frontends::runtime::array::typescript_owned_array_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("owners");
    pd_vm_compat_frontends::runtime::array::typescript_array_snapshot_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("snapshots");
    pd_vm_compat_frontends::runtime::scalar_math::typescript_scalar_math_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("math");
    pd_vm_compat_frontends::runtime::scalar_error::typescript_error_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("scalar-error adapter should match the effective catalog");
    grant_required_builtins(&mut registry, machine.program());
    registry.bind_vm_cached(&mut machine).expect("registry");
    machine.set_fuel(10_000_000);
    eprintln!(
        "P5_PHASE source-compiled seconds={}",
        start.elapsed().as_secs_f64()
    );
    if native {
        let phase = std::time::Instant::now();
        eprintln!("P5_PHASE native-compile");
        machine.compile_aot().expect("native compile");
        eprintln!(
            "P5_PHASE native-compiled seconds={}",
            phase.elapsed().as_secs_f64()
        );
    }
    let phase = std::time::Instant::now();
    let first = machine.run();
    // Forced collection can exhaust the probe budget. Continue that same VM
    // once, without changing the initial budget or accepting a second yield.
    let result = if forced_collection && matches!(first, Ok(VmStatus::Yielded)) {
        const RESUME_FUEL: u64 = 90_000_000;
        let reason = machine.last_yield_reason();
        let remaining = machine.get_fuel();
        eprintln!(
            "P5_FUEL source={source:?} first={first:?} reason={reason:?} remaining={remaining:?} ip={}",
            machine.ip()
        );
        assert_eq!(reason, Some(vm::VmYieldReason::Fuel));
        assert_eq!(remaining, Some(0));
        machine.add_fuel(RESUME_FUEL).expect("bounded fuel credit");
        assert_eq!(machine.get_fuel(), Some(RESUME_FUEL));
        let resumed = machine.resume();
        eprintln!(
            "P5_FUEL source={source:?} credit={RESUME_FUEL} resumed={resumed:?} reason={:?} remaining={:?} ip={}",
            machine.last_yield_reason(),
            machine.get_fuel(),
            machine.ip()
        );
        resumed
    } else {
        first
    };
    assert_eq!(
        result.unwrap_or_else(|e| panic!(
            "run {source:?}: {e:?}; ip={}; stack={:?}; frames={:?}",
            machine.ip(),
            machine.stack(),
            machine.execution_frames()
        )),
        VmStatus::Halted
    );
    eprintln!(
        "P5_PHASE executed seconds={}",
        phase.elapsed().as_secs_f64()
    );
    if native {
        let count = machine.aot_exec_count();
        let info = machine.dump_aot_info();
        eprintln!("P5_OPERATOR_NATIVE actual_vm_aot_exec_count={count}\n{info}");
        assert!(count > 0 && info.contains("lowering=ssa"), "{info}");
    }
    if !native {
        assert!(!machine.jit_config().enabled);
        let counts = (machine.aot_exec_count(), machine.jit_native_exec_count());
        assert_eq!(counts, (0, 0));
        eprintln!(
            "P5_INTERPRETER_AFTER source={source:?} jit_enabled=false aot_exec={} jit_exec={}",
            counts.0, counts.1
        );
    }
    let stack = machine.stack().to_vec();
    let resources = machine.host_context().resource_count();
    if resources > 0 {
        assert_eq!(resources, 1);
        let stats = pd_vm_compat_frontends::runtime::array::owned_array_runtime_stats(&mut machine)
            .expect("owner stats");
        assert_eq!((stats.pending, stats.registered), (0, 1));
    }
    machine.reset_for_reuse().expect("reset");
    assert_eq!(machine.host_context().resource_count(), 0);
    assert!(
        pd_vm_compat_frontends::runtime::array::owned_array_runtime_stats(&mut machine).is_none()
    );
    eprintln!("P5_RESET resources=0 owner_directory=absent");
    stack
}
fn run(source: &str) -> Value {
    execute(source, false, None)
        .last()
        .expect("source result")
        .clone()
}
fn assert_bool(value: &Value, expected: bool) {
    assert_eq!(field(value, "tag"), Value::Int(2));
    assert_eq!(field(value, "flag"), Value::Bool(expected));
}
fn assert_number(value: &Value, expected: f64) {
    assert_eq!(field(value, "tag"), Value::Int(3));
    let Value::Float(actual) = field(value, "number") else {
        panic!("Float payload")
    };
    if expected.is_nan() {
        assert!(actual.is_nan());
    } else {
        assert_eq!(actual.to_bits(), expected.to_bits());
    }
}
fn refuse(source: &str, fragment: &str) {
    let options = vm::CompileSourceFileOptions::new()
        .with_source_plugin(&JAVASCRIPT_ES5_PLUGIN)
        .with_host_api_catalog(reference_array_effective_catalog());
    let error = match vm::compile_source_with_flavor_and_options(
        source,
        javascript_es5_flavor(),
        options,
    ) {
        Ok(_) => panic!("must refuse: {source}"),
        Err(error) => format!("{error:?}"),
    };
    assert!(
        error.contains(fragment) && error.contains("span: Some"),
        "{source}: {error}"
    );
    eprintln!("P5_PROFILE_REFUSAL source={source:?} error={error}");
}

#[test]
fn original_source_vectors_interpreted() {
    for line in include_str!("fixtures/javascript_es5/operators.jsonl").lines() {
        let row: serde_json::Value = serde_json::from_str(line).expect("source vector");
        let source = row["source"].as_str().expect("source");
        let actual = run(source);
        let expected = &row["expect"];
        if let Some(b) = expected.as_bool() {
            assert_bool(&actual, b);
        } else if let Some(n) = expected.as_f64() {
            assert_number(&actual, n);
        } else {
            assert_number(
                &actual,
                match expected.as_str().expect("special number") {
                    "-0" => -0.0,
                    "NaN" => f64::NAN,
                    "Infinity" => f64::INFINITY,
                    "-Infinity" => f64::NEG_INFINITY,
                    other => panic!("unknown encoding {other}"),
                },
            );
        }
        eprintln!("P5_VECTOR id={} actual={actual:?}", row["id"]);
    }
}

#[test]
fn conditional_binding_kinds_are_conservative_in_all_source_positions() {
    for (row, source) in [
        "var x=1; false && (x=false); x+1;",
        "var x=1; true || (x=false); x+1;",
        "function f(){'use strict';var x=1; false && (x=false); x+1;} f();",
        "function f(){'use strict';return;var x=1; false && (x=false); x+1;} f();",
    ]
    .into_iter()
    .enumerate()
    {
        let value = std::thread::Builder::new().stack_size(33_554_432).spawn(move || {
            let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source).expect("exact migrated Add source");
            assert!(!machine.jit_config().enabled);
            assert_eq!((machine.aot_exec_count(),machine.jit_native_exec_count()),(0,0));
            machine.set_fuel(10_000_000);
            let status=machine.run();
            eprintln!("ADD140B_OPERATOR_VM {}",serde_json::json!({"source":source,"status":format!("{status:?}"),"stack":format!("{:?}",machine.stack()),"jit_enabled":machine.jit_config().enabled,"aot":machine.aot_exec_count(),"jit":machine.jit_native_exec_count()}));
            assert_eq!(status.unwrap(),VmStatus::Halted);
            assert!(!machine.jit_config().enabled);
            assert_eq!((machine.aot_exec_count(),machine.jit_native_exec_count()),(0,0));
            let value=machine.stack().last().expect("source result").clone();
            assert!(machine.capture_certification_stats().unwrap().valid);
            machine.reset_for_reuse().unwrap();
            if machine.scope_reset_pending() {
                let mut cx=std::task::Context::from_waker(std::task::Waker::noop());
                assert!(matches!(machine.poll_reset_for_reuse(&mut cx),std::task::Poll::Ready(Ok(()))));
            }
            assert!(!machine.scope_reset_pending());
            assert_eq!(machine.host_context().resource_count(),0);
            assert!(!machine.capture_certification_stats().unwrap().valid);
            assert!(pd_vm_compat_frontends::runtime::array::owned_array_runtime_stats(&mut machine).is_none());
            eprintln!("ADD140B_OPERATOR_RESET source={source:?} resources=0 pending=false owned_retired=true cert=false");
            value
        }).unwrap().join().unwrap();
        if row < 2 {
            assert_number(&value, 2.0);
        } else {
            let Value::Map(b) = value else {
                panic!("Undefined box")
            };
            assert_eq!(b.get(&Value::string("tag")), Some(&Value::Int(0)));
        }
        let script = format!(
            "let v=(0,eval)({});console.log(JSON.stringify({{kind:typeof v,value:v===undefined?null:v}}));",
            serde_json::to_string(source).unwrap()
        );
        let out = std::process::Command::new("node")
            .args(["-e", &script])
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap(),
            if row < 2 {
                serde_json::json!({"kind":"number","value":2})
            } else {
                serde_json::json!({"kind":"undefined","value":null})
            }
        );
        eprintln!(
            "ADD140_LEGACY_NODE {}",
            serde_json::json!({"source":source,"argv":["node","-e",script],"rc":out.status.code(),"stdout":String::from_utf8_lossy(&out.stdout)})
        );
    }
    // BASE135B and current both admit these exact originals. Skipped writes
    // leave Undefined; the invalid call/get raises a guest TypeError.
    fn uncaught(source: &'static str) {
        std::thread::Builder::new().stack_size(33_554_432).spawn(move || {
            let mut machine = pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source).expect("exact original compiles");
            machine.set_jit_config(vm::JitConfig { enabled: false, ..*machine.jit_config() });
            assert!(!machine.jit_config().enabled);
            let before = (machine.aot_exec_count(), machine.jit_native_exec_count());
            assert_eq!(before, (0, 0));
            machine.set_fuel(10_000_000);
            let status = machine.run();
            let after = (machine.aot_exec_count(), machine.jit_native_exec_count());
            assert_eq!(after, (0, 0));
            assert!(!machine.jit_config().enabled);
            eprintln!("P5_CONDITIONAL_UNCAUGHT source={source:?} status={status:?} before={before:?} after={after:?}");
            assert!(format!("{:?}", status.expect_err("exact uncaught guest throw")).contains("uncaught JavaScript throw"));
            machine.reset_for_reuse().unwrap();
            if machine.scope_reset_pending() {
                let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
                assert!(matches!(machine.poll_reset_for_reuse(&mut cx), std::task::Poll::Ready(Ok(()))));
            }
            assert_eq!(machine.host_context().resource_count(), 0);
        }).unwrap().join().unwrap();
    }
    uncaught("var f; false && (f=function(){'use strict';}); f();");
    uncaught("var o; false && (o={}); o.a;");
    for source in [
        "var f; false && (f=function(){'use strict';}); var ok=false;try{f();}catch(e){ok=e.name==='TypeError';}ok&&f===undefined;",
        "var o; false && (o={}); var ok=false;try{o.a;}catch(e){ok=e.name==='TypeError';}ok&&o===undefined;",
        "var f; false && (f=function(){'use strict';}); typeof f==='undefined'&&f===undefined;",
        "var o; false && (o={}); typeof o==='undefined'&&o===undefined;",
        "var f; true && (f=function(){'use strict';return 7;}); f()===7;",
        "var o; true && (o={a:7}); o.a===7;",
    ] {
        assert_bool(&run(source), true);
    }
}

#[test]
fn selected_original_box_is_not_reconstructed() {
    let values = execute(
        "var a=-0;var r=a&&7;",
        false,
        Some(observer::Observer {
            reads: vec!["a".into(), "r".into()],
            ..Default::default()
        }),
    );
    let [Value::Map(a), Value::Map(r)] = &values[values.len() - 2..] else {
        panic!("original maps")
    };
    assert!(
        std::sync::Arc::ptr_eq(a, r),
        "selected left keeps its original boxed map"
    );
    let values = execute(
        "var a={s:'live'};var r=a||{};",
        false,
        Some(observer::Observer {
            reads: vec!["a".into(), "r".into()],
            force_gc: true,
            collect: true,
            ..Default::default()
        }),
    );
    let [Value::Map(a), Value::Map(r)] = &values[values.len() - 2..] else {
        panic!("original maps")
    };
    assert!(
        std::sync::Arc::ptr_eq(a, r),
        "managed selected left keeps its original boxed map"
    );
}

#[test]
fn conditional_array_lengths_never_become_false_exact_bounds() {
    // Unknown static lengths are admitted; the runtime index uses the actual array.
    assert_number(&run("var a=[1]; false && (a=[]); a[0];"), 1.0);
    assert_eq!(
        field(&run("var a=[]; true || (a=[7]); a[0];"), "tag"),
        Value::Int(0)
    );
    assert_eq!(
        field(
            &run("function f(){'use strict';return;var a=[]; false && (a=[7]); a[0];} f();"),
            "tag"
        ),
        Value::Int(0)
    );
    // Observe the write itself through an explicit readback.
    assert_number(&run("var a=[1]; false && (a=[]); a[0]=7; a[0];"), 7.0);
    assert_number(&run("var a=[1]; false && (a=[7]); a[0];"), 1.0);
    assert_number(&run("var a=[1]; true && (a=[7]); a[0];"), 7.0);
    assert_bool(&run("var a=[1]; false && (a=[]); !a;"), false);
}

#[test]
fn syntactic_rhs_is_validated_even_when_skipped_or_post_return() {
    for source in [
        "false && missing;",
        "true || missing;",
        "!missing;",
        "function f(){'use strict';return;false && missing;} f();",
        "if(false){var x=true || missing;}",
    ] {
        refuse(source, "unknown local 'missing'");
    }
    for (source, expected) in [
        ("false && (1%true);", Some(false)),
        ("true || (1%true);", Some(true)),
        (
            "function f(){'use strict';return;false && (1%true);} f();",
            None,
        ),
    ] {
        let value = run(source);
        if let Some(expected) = expected {
            assert_bool(&value, expected);
        } else {
            assert_eq!(field(&value, "tag"), Value::Int(0));
        }
    }
    for source in [
        "false && (1%({}));",
        "true || (1%({}));",
        "function f(){'use strict';return;false && (1%({}));} f();",
    ] {
        refuse(source, "numeric");
    }
    // Already admitted on the accepted baseline, independently of remainder.
    assert!(
        pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source("1 ? 2 : 3;")
            .is_ok()
    );
    assert_eq!(field(&run("1 ? new Object() : 3;"), "tag"), Value::Int(5));
    // P6-A admits this runtime if. Completion and branch behavior are in
    // javascript_es5_control_flow_tests; this only retires the obsolete refusal.
    vm::compile_source_with_flavor_and_options(
        "if(1){var x=1;}",
        javascript_es5_flavor(),
        vm::CompileSourceFileOptions::new()
            .with_source_plugin(&JAVASCRIPT_ES5_PLUGIN)
            .with_host_api_catalog(reference_array_effective_catalog()),
    )
    .expect("runtime if is admitted");
    let source = "false && (1=='1');";
    let mut machine =
        pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source).unwrap();
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    assert!(!machine.jit_config().enabled);
    assert_eq!(
        (machine.aot_exec_count(), machine.jit_native_exec_count()),
        (0, 0)
    );
    machine.set_fuel(10_000_000);
    let status = machine.run();
    eprintln!(
        "EQ147_LEGACY_VM source={source:?} status={status:?} stack={:?}",
        machine.stack()
    );
    assert_eq!(status.unwrap(), VmStatus::Halted);
    assert_bool(machine.stack().last().unwrap(), false);
    assert_eq!(
        (machine.aot_exec_count(), machine.jit_native_exec_count()),
        (0, 0)
    );
    assert!(machine.capture_certification_stats().unwrap().valid);
    machine.reset_for_reuse().unwrap();
    assert!(!machine.scope_reset_pending());
    assert_eq!(machine.host_context().resource_count(), 0);
    assert!(!machine.capture_certification_stats().unwrap().valid);
    assert!(
        pd_vm_compat_frontends::runtime::array::owned_array_runtime_stats(&mut machine).is_none()
    );
    let script = format!(
        "console.log(JSON.stringify({{kind:typeof (0,eval)({0}),value:(0,eval)({0})}}));",
        serde_json::to_string(source).unwrap()
    );
    let version = std::process::Command::new("timeout")
        .args(["15", "node", "--version"])
        .output()
        .unwrap();
    let node = std::process::Command::new("timeout")
        .args(["15", "node", "-e", &script])
        .output()
        .unwrap();
    eprintln!(
        "EQ147_LEGACY_NODE {}",
        serde_json::json!({"source":source,"script":script,"rc":node.status.code(),"stdout":String::from_utf8_lossy(&node.stdout),"stderr":String::from_utf8_lossy(&node.stderr),"version":String::from_utf8_lossy(&version.stdout)})
    );
    assert!(version.status.success() && node.status.success() && node.stderr.is_empty());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&node.stdout).unwrap(),
        serde_json::json!({"kind":"boolean","value":false})
    );
    let admitted = "false && (1 in 1);";
    let mut admitted_machine =
        pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(admitted).unwrap();
    admitted_machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*admitted_machine.jit_config()
    });
    admitted_machine.set_fuel(10_000_000);
    assert_eq!(admitted_machine.run().unwrap(), VmStatus::Halted);
    assert_bool(admitted_machine.stack().last().unwrap(), false);
}

#[test]
fn scalar_logical_sources_remain_heap_free() {
    // Construct and execute without a realm catalog or runtime initialization.
    let compiled = vm::compile_source_with_flavor_and_options(
        "var x=0; !(x=x+1) || (0 && 7);",
        javascript_es5_flavor(),
        vm::CompileSourceFileOptions::new().with_source_plugin(&JAVASCRIPT_ES5_PLUGIN),
    )
    .expect("heap-free compile");
    let mut machine = vm::Vm::new(compiled.program);
    assert_eq!(
        machine.run().expect("heap-free execution"),
        VmStatus::Halted
    );
    assert_eq!(machine.host_context().resource_count(), 0);
    assert_number(machine.stack().last().expect("result"), 0.0);
}

fn native_worker(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(33_554_432)
        .spawn(f)
        .expect("native worker")
        .join()
        .expect("native assertions");
}

#[test]
fn runtime_tags_and_selected_operands_native_ssa() {
    native_worker(|| {
        let source = "function n(x){'use strict';return !x;} function a(x,y){'use strict';return x&&y;} function o(x,y){'use strict';return x||y;} var bt=n(true);var bf=n(false);var nz=n(-0);var pz=n(0);var nan=n(0/0);var num=n(7);var es=n('');var ns=n('\\uD800\\0');var z=a(-0,7);var q=a(0/0,7);var t=o(0,true);var object={s:'live'};var r=a(object,object);var same=r===object;var x=0;false&&(x=1);true&&(x=2);var s='\\uD800\\0';var keep=s||'replacement';";
        let names = [
            "bt", "bf", "nz", "pz", "nan", "num", "es", "ns", "z", "q", "t", "same", "x",
        ];
        let values = execute(
            source,
            true,
            Some(observer::Observer {
                reads: names.into_iter().map(str::to_owned).collect(),
                string: Some(("keep".into(), 2)),
                force_gc: true,
                ..Default::default()
            }),
        );
        assert_eq!(
            &values[values.len() - 3..],
            &[Value::Float(2.0), Value::Float(55296.0), Value::Float(0.0)]
        );
        let tail = &values[values.len() - names.len() - 3..values.len() - 3];
        for (i, expected) in [false, true, true, true, true, false, true, false]
            .into_iter()
            .enumerate()
        {
            assert_bool(&tail[i], expected);
        }
        assert_number(&tail[8], -0.0);
        assert_number(&tail[9], f64::NAN);
        assert_bool(&tail[10], true);
        assert_bool(&tail[11], true);
        assert_number(&tail[12], 2.0);
    });
}

#[test]
fn typeof_branch_cache_utf16_and_return_alias_survive_forced_collection() {
    for source in [
        "var x=1;false&&typeof x;var s=typeof x;",
        "var x=1;true||typeof x;var s=typeof x;",
        "var x=1;false&&(true&&typeof x);var s=typeof x;",
        "var x=1;var s=true&&(false||typeof x);typeof x;",
        "var x=1;var s=true&&typeof x;typeof x;",
        "function f(x){'use strict';var r=true&&typeof x;typeof x;return r;}var s=f(1);",
    ] {
        let values = execute(
            source,
            false,
            Some(observer::Observer {
                string: Some(("s".into(), 6)),
                force_gc: true,
                collect: true,
                ..Default::default()
            }),
        );
        let expected: Vec<_> = std::iter::once(Value::Float(6.0))
            .chain("number".encode_utf16().map(|u| Value::Float(f64::from(u))))
            .collect();
        assert_eq!(&values[values.len() - 7..], expected.as_slice());
    }
}

#[test]
fn selected_utf16_payload_is_original() {
    let values = execute(
        "var original='\\uD800\\0';var s=original||'unused';original=null;",
        false,
        Some(observer::Observer {
            string: Some(("s".into(), 2)),
            force_gc: true,
            collect: true,
            ..Default::default()
        }),
    );
    assert_eq!(
        &values[values.len() - 3..],
        &[Value::Float(2.0), Value::Float(55296.0), Value::Float(0.0)]
    );
}

#[test]
fn skipped_rhs_payload_allocations_and_type_name_cache_do_not_run() {
    let stats = |source| {
        let values = execute(
            source,
            false,
            Some(observer::Observer {
                stats: true,
                ..Default::default()
            }),
        );
        values[values.len() - 3..].to_vec()
    };
    let baseline = stats("var s='anchor';");
    assert_eq!(stats("var s='anchor';false&&'unused';"), baseline);
    assert_eq!(stats("var s='anchor';true||'unused';"), baseline);
    assert_eq!(stats("var s='anchor';false&&typeof s;"), baseline);
}

#[test]
fn selected_transitive_aliases_survive_and_last_alias_release_reclaims() {
    let source = "function f(a){'use strict';return a&&a;}var original={child:{s:'payload'}};var r=f(original);original=null;var junk={s:'pressure'};junk=null;var same=r.child.s==='payload';";
    let values = execute(
        source,
        false,
        Some(observer::Observer {
            reads: vec!["same".into()],
            force_gc: true,
            collect: true,
            stats: true,
            ..Default::default()
        }),
    );
    assert_bool(&values[values.len() - 4], true);
    let live = values[values.len() - 3].clone();
    let released = execute(
        "function f(a){'use strict';return a&&a;}var original={child:{s:'payload'}};var r=f(original);original=null;r=null;",
        false,
        Some(observer::Observer {
            force_gc: true,
            collect: true,
            stats: true,
            ..Default::default()
        }),
    );
    assert!(matches!((live,&released[released.len()-3]),(Value::Int(a),Value::Int(b)) if a>*b));
}
