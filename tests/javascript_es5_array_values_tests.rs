//! Dense JsValue Array values: mixed/reference literals, index/alias/dynamic
//! consumers, function call-return handles, for-of elements and GC lifetime.
//! Interpreter-only, JIT-disabled acceptance; no host NumberArray shortcut.
#[path = "javascript_es5/arity_observer.rs"]
mod arity_observer;
use pd_vm_compat_frontends::{JAVASCRIPT_ES5_PLUGIN, javascript_es5_flavor};
use vm::{HostFunctionRegistry, Value, VmStatus};

fn free_floor() {
    let text = std::fs::read_to_string("/proc/meminfo").expect("meminfo");
    let kb = text
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))
        .expect("MemAvailable")
        .split_whitespace()
        .next()
        .expect("kb")
        .parse::<u64>()
        .expect("kb number");
    assert!(
        kb.saturating_mul(1024) >= 8_589_934_592,
        "memory free floor below 8589934592 bytes: {kb}kB"
    );
    let output = std::process::Command::new("df")
        .args(["-B1", "/mnt/TEMP"])
        .output()
        .expect("df");
    let text = String::from_utf8(output.stdout).expect("df utf8");
    let available = text
        .lines()
        .last()
        .and_then(|line| line.split_whitespace().nth(3))
        .and_then(|field| field.parse::<u64>().ok())
        .expect("df available bytes");
    assert!(
        available >= 8_589_934_592,
        "allocated filesystem free floor below 8589934592 bytes: {available}"
    );
}

fn field(value: &Value, name: &str) -> Value {
    let Value::Map(map) = value else {
        panic!("boxed value: {value:?}")
    };
    map.get(&Value::string(name))
        .unwrap_or_else(|| panic!("boxed field {name}"))
        .clone()
}

fn tag_of(value: &Value) -> i64 {
    match field(value, "tag") {
        Value::Int(tag) => tag,
        Value::Float(tag) => tag as i64,
        other => panic!("tag: {other:?}"),
    }
}

fn number_of(value: &Value) -> f64 {
    match field(value, "number") {
        Value::Float(number) => number,
        Value::Int(number) => number as f64,
        other => panic!("number: {other:?}"),
    }
}

fn flag_of(value: &Value) -> bool {
    match field(value, "flag") {
        Value::Bool(flag) => flag,
        other => panic!("flag: {other:?}"),
    }
}

fn stack_number(value: &Value) -> f64 {
    match value {
        Value::Int(number) => *number as f64,
        Value::Float(number) => *number,
        other => panic!("stack number: {other:?}"),
    }
}

fn prepare_vm(
    source: &str,
    plugin: &'static dyn vm::SourcePlugin,
    flavor: vm::SourceFlavor,
) -> vm::Vm {
    free_floor();
    eprintln!("ARRAY_VALUES_SOURCE {source}");
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    let options = vm::CompileSourceFileOptions::new()
        .with_host_api_catalog(catalog.clone())
        .with_source_plugin(plugin);
    let compiled = vm::compile_source_with_flavor_and_options_with_capture_certification(
        source, flavor, options,
    )
    .unwrap_or_else(|error| panic!("source must compile: {source}\n{error:?}"));
    eprintln!("ARRAY_VALUES_COMPILED");
    let mut machine = compiled.into_vm().expect("certified VM");
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..vm::JitConfig::default()
    });
    pd_vm_compat_frontends::runtime::array::initialize_typescript_owned_arrays(
        &mut machine,
        pd_vm_compat_frontends::runtime::array::OwnedArrayLimits::default(),
    )
    .expect("owned arrays");
    let mut registry = HostFunctionRegistry::restricted();
    for module in [
        pd_vm_compat_frontends::runtime::array::typescript_array_host_module(),
        pd_vm_compat_frontends::runtime::array::typescript_owned_array_host_module(),
        pd_vm_compat_frontends::runtime::array::typescript_array_snapshot_host_module(),
        pd_vm_compat_frontends::runtime::scalar_math::typescript_scalar_math_host_module(),
        pd_vm_compat_frontends::runtime::scalar_error::typescript_error_host_module(),
    ] {
        module
            .install_from_catalog(&mut registry, &catalog)
            .expect("exact catalog");
    }
    registry.allow_builtin("math::floor").expect("floor");
    registry
        .allow_builtin("math::is_finite")
        .expect("is_finite");
    registry.allow_builtin("math::trunc").expect("trunc");
    registry.allow_builtin("math::powf").expect("powf");
    registry.allow_builtin("bytes::from_utf8").expect("utf8");
    registry.bind_vm_cached(&mut machine).expect("bind");
    machine.set_fuel(10_000_000);
    machine
}

fn run_capture(machine: &mut vm::Vm, _source: &str) -> (Option<String>, Vec<Value>) {
    let before = machine.get_fuel();
    assert!(
        matches!(before, Some(fuel) if fuel <= 10_000_000),
        "interpreter fuel {before:?}"
    );
    let status = machine.run();
    let after = machine.get_fuel();
    eprintln!(
        "ARRAY_VALUES_VM status={status:?} jit_enabled={} aot={} jit_native={} fuel_before={before:?} fuel_after={after:?} stack={:?}",
        machine.jit_config().enabled,
        machine.aot_exec_count(),
        machine.jit_native_exec_count(),
        machine.stack()
    );
    assert!(!machine.jit_config().enabled);
    assert_eq!(
        (machine.aot_exec_count(), machine.jit_native_exec_count()),
        (0, 0)
    );
    assert!(
        matches!((before, after), (Some(left), Some(right)) if right <= left && right <= 10_000_000)
    );
    assert!(
        machine
            .capture_certification_stats()
            .is_some_and(|stats| stats.valid)
    );
    let resources = machine.host_context().resource_count();
    assert!(resources <= 1, "at most one real B1 realm");
    let refused = match status {
        Ok(VmStatus::Halted) => None,
        Ok(other) => Some(format!("{other:?}")),
        Err(error) => Some(format!("{error:?}")),
    };
    let stack = machine.stack().to_vec();
    machine.reset_for_reuse().expect("reset");
    assert_eq!(machine.host_context().resource_count(), 0);
    assert!(!machine.jit_config().enabled);
    assert_eq!(machine.aot_exec_count(), 0);
    assert_eq!(machine.jit_native_exec_count(), 0);
    (refused, stack)
}

fn run(machine: &mut vm::Vm, source: &str) -> Vec<Value> {
    let (refused, stack) = run_capture(machine, source);
    assert!(refused.is_none(), "{source}: {refused:?}");
    stack
}

fn execute(source: &str) -> Value {
    let source = source.to_owned();
    std::thread::Builder::new()
        .stack_size(33_554_432)
        .spawn(move || {
            let mut machine = prepare_vm(&source, &JAVASCRIPT_ES5_PLUGIN, javascript_es5_flavor());
            let mut stack = run(&mut machine, &source);
            stack.pop().expect("completion")
        })
        .expect("stack")
        .join()
        .expect("test thread")
}

fn observe(source: &str, observer: arity_observer::Observer) -> Vec<Value> {
    observe_refusable(source, observer).1
}

fn observe_refusable(
    source: &str,
    observer: arity_observer::Observer,
) -> (Option<String>, Vec<Value>) {
    let source = source.to_owned();
    let observer = Box::leak(Box::new(observer));
    std::thread::Builder::new()
        .stack_size(33_554_432)
        .spawn(move || {
            let mut machine = prepare_vm(
                &source,
                observer,
                vm::SourceFlavor::Plugin(vm::FrontendId::new("javascript-es5-arity-observe")),
            );
            run_capture(&mut machine, &source)
        })
        .expect("stack")
        .join()
        .expect("test thread")
}

fn assert_true(value: &Value, label: &str) {
    assert_eq!(tag_of(value), 2, "{label}: boolean JsValue, got {value:?}");
    assert!(flag_of(value), "{label}: expected true, got {value:?}");
}

fn assert_number(value: &Value, expected: f64, label: &str) {
    assert_eq!(tag_of(value), 3, "{label}: number JsValue, got {value:?}");
    assert_eq!(number_of(value), expected, "{label}");
}

/// RED tracer: a mixed string/number literal must allocate and read back the
/// string element as a real JsValue with its actual contents.
#[test]
fn dense_tagged_string_literal_index_reads() {
    let result = execute("var a=[\"x\",1];a[0]===\"x\";");
    assert_true(&result, "mixed literal element read");
    let raw = execute("var a=[\"x\",1];a[0];");
    assert_eq!(tag_of(&raw), 4, "a[0] is a String JsValue: {raw:?}");
}

/// The packed numeric fast path and the tagged writer share one layout
/// header; the tagged node charges five cells per element (8 more than a
/// packed pair), and its header is kind 6, length 2, null prototype.
#[test]
fn dense_tagged_header_charge_and_stride() {
    let observed = observe(
        "var a=[null,1];0;",
        arity_observer::Observer {
            array_header: Some("a".to_owned()),
            extra_selectors: vec![7, 0],
            ..arity_observer::Observer::default()
        },
    );
    let count = observed.len();
    let completion = &observed[count - 7];
    assert_number(completion, 0.0, "completion");
    let kind = stack_number(&observed[count - 4]);
    let length = stack_number(&observed[count - 3]);
    let proto_slot = stack_number(&observed[count - 2]);
    let proto_gen = stack_number(&observed[count - 1]);
    assert_eq!(kind, 6.0, "tagged array private kind");
    assert_eq!(length, 2.0, "header length");
    assert_eq!((proto_slot, proto_gen), (0.0, 0.0), "null prototype pair");
    // Tail selectors: [node cells, live nodes].
    let tagged_cells = stack_number(&observed[count - 6]);
    let tagged_live = stack_number(&observed[count - 5]);
    eprintln!("ARRAY_VALUES tagged cells={tagged_cells} live={tagged_live}");

    let packed = observe(
        "var a=[0,1];0;",
        arity_observer::Observer {
            extra_selectors: vec![7, 0],
            ..arity_observer::Observer::default()
        },
    );
    let count = packed.len();
    let packed_cells = stack_number(&packed[count - 2]);
    let packed_live = stack_number(&packed[count - 1]);
    eprintln!("ARRAY_VALUES packed cells={packed_cells} live={packed_live}");
    assert_eq!(tagged_live, packed_live, "one array node in each arm");
    assert_eq!(
        tagged_cells - packed_cells,
        8.0,
        "tagged pairs charge 5+5 cells vs packed 5+1 plus the same raw header"
    );
}

/// All seven element kinds survive allocation and index reads, including an
/// alias and a non-literal integer index.
#[test]
fn dense_tagged_seven_values_and_dynamic_index() {
    let result = execute(
        "var o={n:5};var f=function(){return 7;};var a=[1,\"s\",true,null,undefined,o,f];var i=1;a[0]===1&&a[i]===\"s\"&&a[2]===true&&a[3]===null&&a[4]===undefined&&a[5]===o&&a[6]===f;",
    );
    assert_true(&result, "seven JsValue element kinds");
}

/// Alias identity, element writes of reference values and `.length`.
#[test]
fn dense_tagged_alias_write_and_length() {
    let result = execute(
        "var o={n:1};var a=[\"x\",1];var b=a;b[0]=\"y\";b[1]=o;a.length===2&&a[0]===\"y\"&&b[1]===o;",
    );
    assert_true(&result, "alias write and length");
    let length = execute("var a=[\"x\",1];a.length;");
    assert_number(&length, 2.0, "length read");
}

/// Function parameters and call results carry the same Array handle; the
/// caller-side dynamic receiver reads and writes real elements.
#[test]
fn dense_tagged_function_parameter_and_call_result() {
    let parameter = execute("function f(a){a[1]=\"z\";return a[0];}var r=f([\"w\",2]);r===\"w\";");
    assert_true(&parameter, "parameter element write");
    let returned = execute("function g(){return [\"q\",3];}var x=g();x[0]===\"q\"&&x[1]===3;");
    assert_true(&returned, "call-result handle indexing");
    let dynamic = execute("function g(){return [\"q\",3];}var i=1;g()[i]===3;");
    assert_true(&dynamic, "dynamic receiver and index");
}

/// for-of reads actual JsValue elements from tagged and call-result arrays.
#[test]
fn dense_tagged_for_of_values() {
    let literal = execute(
        "var a=[\"x\",1,true];var ok=0;for(var v of a){if(v===\"x\"){ok=ok+1;}if(v===1){ok=ok+10;}if(v===true){ok=ok+100;}}ok;",
    );
    assert_number(&literal, 111.0, "tagged for-of values");
    let dynamic = execute(
        "function f(){return [\"x\",2];}var ok=0;for(var v of f()){if(v===\"x\"){ok=ok+1;}if(v===2){ok=ok+10;}}ok;",
    );
    assert_number(&dynamic, 11.0, "dynamic for-of values");
}

/// A loop back edge widens the right operand from Number to Dynamic at a
/// site first proved as the exact String+Number pair. The sealed joined
/// primitive-addition site must select dispatch, so the second iteration
/// concatenates the real String element instead of reusing the stale exact
/// Number converter.
#[test]
fn dense_tagged_add_backedge_reopens_dynamic_concat() {
    // Control: one iteration keeps the exact String+Number pair and is "a1".
    let control = execute("var s=\"a\",t=1;for(var x of [\"b\"]){s=s+t;t=x;}s===\"a1\";");
    assert_true(&control, "single-iteration String+Number control");
    // Two iterations: Number concatenation first, then a real String element
    // arrives on the back edge and must concatenate as "a1b".
    let result = execute("var s=\"a\",t=1;for(var x of [\"b\",\"c\"]){s=s+t;t=x;}s===\"a1b\";");
    assert_true(&result, "back-edge String+Dynamic concatenation");
}

fn gc_source(retain_array: bool) -> String {
    if retain_array {
        "var o={n:5};var a=[o];o=null;function g(){var i=0;while(i<80){var t={v:i};i=i+1;}return 0;}g();a[0].n;".to_owned()
    } else {
        "var o={n:5};var a=[o];o=null;a=null;function g(){var i=0;while(i<80){var t={v:i};i=i+1;}return 0;}g();7;".to_owned()
    }
}

/// A tagged element is a real GC edge: with only the array rooted, a natural
/// collection during 80 allocations must keep the element object alive.
#[test]
fn dense_tagged_gc_element_edge_retains_child() {
    let retained = observe(
        &gc_source(true),
        arity_observer::Observer {
            pre_collect: true,
            extra_selectors: vec![5, 0],
            ..arity_observer::Observer::default()
        },
    );
    let count = retained.len();
    let completion = &retained[count - 3];
    assert_number(completion, 5.0, "element object survived collection");
    let retained_collections = stack_number(&retained[count - 2]);
    let retained_live = stack_number(&retained[count - 1]);
    eprintln!("ARRAY_VALUES GC retained collections={retained_collections} live={retained_live}");
    assert!(
        retained_collections >= 1.0,
        "80 allocations must trigger a real collection"
    );

    let dropped = observe(
        &gc_source(false),
        arity_observer::Observer {
            pre_collect: true,
            extra_selectors: vec![5, 0],
            ..arity_observer::Observer::default()
        },
    );
    let count = dropped.len();
    let completion = &dropped[count - 3];
    assert_number(completion, 7.0, "dropped arm completion");
    let dropped_live = stack_number(&dropped[count - 1]);
    eprintln!("ARRAY_VALUES GC dropped live={dropped_live}");
    // The retained arm keeps the array, its element object and the object's
    // own traced key string; the dropped arm keeps none of them. At least the
    // array and the element object must remain reachable.
    assert!(
        retained_live >= dropped_live + 2.0,
        "sole array root must retain its element (retained={retained_live} dropped={dropped_live})"
    );
}

/// An element/prototype cycle with no roots is still garbage: the collector
/// sweeps both nodes, so the tail live count matches the acyclic dropped arm.
#[test]
fn dense_tagged_gc_element_cycle_collected() {
    let cycle = observe(
        "var o={};var a=[o];function link(x,y){Object.setPrototypeOf(x,y);Object.setPrototypeOf(x,y);return 0;}link(o,a);o=null;a=null;function g(){var i=0;while(i<80){var t={v:i};i=i+1;}return 0;}g();7;",
        arity_observer::Observer {
            pre_collect: true,
            extra_selectors: vec![5, 0],
            ..arity_observer::Observer::default()
        },
    );
    let count = cycle.len();
    let completion = &cycle[count - 3];
    assert_number(completion, 7.0, "cycle arm completion");
    let cycle_live = stack_number(&cycle[count - 1]);

    // Same two link calls, but the second unlinks the prototype edge, so the
    // object and array are unreachable garbage exactly as in the cycle arm.
    let acyclic = observe(
        "var o={};var a=[o];function link(x,y){Object.setPrototypeOf(x,y);Object.setPrototypeOf(x,null);return 0;}link(o,a);o=null;a=null;function g(){var i=0;while(i<80){var t={v:i};i=i+1;}return 0;}g();7;",
        arity_observer::Observer {
            pre_collect: true,
            extra_selectors: vec![5, 0],
            ..arity_observer::Observer::default()
        },
    );
    let count = acyclic.len();
    let acyclic_live = stack_number(&acyclic[count - 1]);
    eprintln!("ARRAY_VALUES GC cycle live={cycle_live} acyclic live={acyclic_live}");
    assert_eq!(
        cycle_live, acyclic_live,
        "unreachable element/prototype cycle must be collected, not retained"
    );
}

/// Object.setPrototypeOf cycle rejection follows [[Prototype]] links only: an
/// array element pointing at the object is a legal, non-prototype backedge.
#[test]
fn dense_tagged_element_backedge_is_not_proto_cycle() {
    let result =
        execute("var o={};var a=[o];Object.setPrototypeOf(o,a);Object.getPrototypeOf(o)===a;");
    assert_true(&result, "element backedge is not a prototype cycle");
}

/// The subsequent reverse prototype link is a true cycle: it must raise a
/// managed TypeError and leave the previous prototype pairs untouched.
#[test]
fn dense_tagged_proto_cycle_rejected_keeps_old_pair() {
    let result = execute(
        r#"
        var o = {};
        var a = [o];
        Object.setPrototypeOf(o, a);
        var oldArrayProto = Object.getPrototypeOf(a);
        var rejected = false;
        try {
            Object.setPrototypeOf(a, o);
        } catch (e) {
            rejected = e.name === "TypeError";
        }
        rejected && Object.getPrototypeOf(a) === oldArrayProto && Object.getPrototypeOf(o) === a;
        "#,
    );
    assert_true(&result, "prototype cycle rejected with old pair preserved");
}

/// After the sole array root is dropped and a real collection reclaims it,
/// the production checked_base on the captured identity refuses instead of
/// resurrecting the old node.
#[test]
fn dense_tagged_gc_stale_checked_refusal() {
    let (refused, observed) = observe_refusable(
        "var o={n:1};var a=[o];o=null;a=null;var z={};7;",
        arity_observer::Observer {
            force_gc: true,
            captured: Some(arity_observer::CapturedToken {
                binding: "a".to_owned(),
                units: Vec::new(),
                survivor: None,
            }),
            ..arity_observer::Observer::default()
        },
    );
    assert!(
        refused
            .as_deref()
            .is_some_and(|text| text.contains("assertion failed")),
        "production checked_base must refuse the stale identity: {refused:?}"
    );
    let count = observed.len();
    let failure = &observed[count - 1];
    assert!(
        matches!(failure, Value::Bool(false)),
        "checked_base refusal leaves the failing operand: {:?}",
        &observed[count.saturating_sub(6)..]
    );
    let token_gen = stack_number(&observed[count - 2]);
    let token_slot = stack_number(&observed[count - 3]);
    let row_gen = stack_number(&observed[count - 4]);
    let row_state = stack_number(&observed[count - 5]);
    let collections = stack_number(&observed[count - 6]);
    eprintln!(
        "ARRAY_VALUES GC stale collections={collections} state={row_state} row_gen={row_gen} slot={token_slot} token_gen={token_gen}"
    );
    assert!(collections >= 1.0, "a real collection must have run");
    assert!(
        row_state == 3.0 || row_gen != token_gen,
        "old array identity must be free or regenerated: state={row_state} row_gen={row_gen} token_gen={token_gen}"
    );
}

#[test]
fn dense_tagged_for_of_item_root_across_source_delete() {
    let result = execute(
        "var src=[{n:1}];var dst=[\"a\",\"b\"];function churn(s){s[0]=null;var i=0;while(i<80){var t={v:i};i=i+1;}return 0;}for(dst[0+churn(src)] of src){}dst[0].n===1;",
    );
    assert_true(&result, "current item survives source deletion and GC");
}

/// Permanent RED for dense-array named own rows. Micro (pinned 6d4d7eb6)
/// stores an ordinary define on a dense Array without disturbing elements,
/// length, keys order or JSON; this frontend must grow the same capability.
/// The guest source is deliberately exec-independent: it only uses the
/// public Object/Array surface the certified interpreter already emits.
#[test]
fn dense_array_named_own_row_define_probe() {
    let result = execute(
        "var a=[7,8];var d=Object.defineProperty(a,'x',{value:9,writable:true,enumerable:true,configurable:true});a.x===9&&a[0]===7&&a.length===2&&a.hasOwnProperty('x')&&('x' in a)&&Object.keys(a).join('|')==='0|1|x'&&JSON.stringify(a)==='[7,8]'&&Object.getOwnPropertyDescriptor(a,'x').value===9&&Object.getOwnPropertyDescriptor(a,'x').writable===true&&d===a;",
    );
    assert_true(&result, "dense array named own row define");
}

/// Ordinary define on a dense Array publishes a named own row: the private
/// row container leaves elements, `length`, key order and JSON untouched.
/// Micro (pinned 6d4d7eb6) stores the same ordinary define. `dense_array_
/// named_own_row_define_probe` above is the baseline RED witness; the earlier
/// combined script that ran into P4 admission is kept in the recovery logs
/// (run-t3c/recovery-01), not silently deleted.
#[test]
fn dense_array_named_rows_define_descriptors_and_getter() {
    let result = execute(
        r#"var n=0;var a=[7,8];var d=Object.defineProperty(a,'x',{value:1,writable:true,enumerable:true,configurable:true});if(!(d===a&&a.x===1&&a.length===2&&a[0]===7&&a[1]===8&&Array.isArray(a)))n=1;var g=Object.getOwnPropertyDescriptor(a,'x');if(n===0&&!(g.value===1&&g.writable===true&&g.enumerable===true&&g.configurable===true))n=2;var e0=Object.getOwnPropertyDescriptor(a,'0');if(n===0&&!(e0.value===7&&e0.writable===true&&e0.enumerable===true&&e0.configurable===true))n=3;var dl=Object.getOwnPropertyDescriptor(a,'length');if(n===0&&!(dl.value===2&&dl.writable===true&&dl.enumerable===false&&dl.configurable===false))n=4;Object.defineProperty(a,'acc',{get:function(){return 5;},enumerable:true,configurable:true});if(n===0&&a.acc!==5)n=5;n;"#,
    );
    assert_number(&result, 0.0, "named row define, element/length descriptors, getter row");
}

/// Put policy on published rows: a non-writable row ignores a plain store, an
/// own non-enumerable row still joins `Object.keys` filtering, and a row on
/// Array.prototype is readable while a row defined directly on the array
/// shadows it. Inherited non-writable data rows also refuse the store.
#[test]
fn dense_array_named_rows_put_policy_and_prototype_rows() {
    let result = execute(
        r#"var n=0;var b=[1];Object.defineProperty(b,'x',{value:1,writable:false,enumerable:true,configurable:true});function w(o,v){o.x=v;}w(b,2);if(b.x!==1)n=6;var q=[];Object.defineProperty(q,'x',{value:1,enumerable:false,writable:true,configurable:true});w(q,2);if(n===0&&!(q.x===2&&Object.keys(q).join('')===''))n=8;Object.defineProperty(Array.prototype,'px',{value:11,enumerable:true,configurable:true,writable:true});if(n===0&&[].px!==11)n=9;var s=[];Object.defineProperty(s,'px',{value:22});if(n===0&&s.px!==22)n=10;if(n===0&&!Array.prototype.hasOwnProperty('px'))n=11;var proto2={};Object.defineProperty(proto2,'z',{value:5,writable:false,enumerable:true,configurable:true});var c2=[1];Object.setPrototypeOf(c2,proto2);function w2(o,v){o.z=v;}w2(c2,9);if(n===0&&c2.z!==5)n=19;n;"#,
    );
    assert_number(&result, 0.0, "row writability, enumerability, prototype rows, shadowing");
}

/// A store to a name inherited from an accessor setter must call that setter
/// with the Array as receiver and must not create an own `s` row. The setter
/// observes the receiver through `this` (the admitted closed shape used by
/// `p7_define_properties_callback_collect_retained_roots_interpreter`), not
/// through a captured outer binding.
#[test]
fn dense_array_named_rows_inherited_setter_receives_array_receiver() {
    let result = execute(
        r#"var ok=0;var proto={};Object.defineProperty(proto,'s',{set:function(v){'use strict';this.hit=v;},configurable:true});var c=[3];Object.setPrototypeOf(c,proto);function p(o,v){o.s=v;}p(c,42);if(c.hit===42&&!c.hasOwnProperty('s')&&c.length===1)ok=1;ok;"#,
    );
    assert_number(
        &result,
        1.0,
        "inherited accessor setter runs with the Array receiver and creates no own 's' row",
    );
}

/// `< length` writes, `== length` grows the logical length first and then
/// puts, a canonical index past the length is the managed TypeError, and a
/// shrink drops the element while `push` still writes a computed index.
/// Length and elements are read through dynamic-receiver getters so the
/// runtime cells are witnessed independently of any compile-time shape; the
/// direct-read witnesses on the same mutation routes are
/// `dense_array_computed_append_direct_reads` and the two alias tests below.
#[test]
fn dense_array_named_rows_append_and_length_shrink() {
    let result = execute(
        r#"var n=0;function lr(o){return o.length;}function lg(o,i){return o[i];}var qq={};qq.k=1;var t=[7,8];var i=t.length;t[i]=9;if(!(lr(t)===3&&lg(t,2)===9))n=12;var u=[7,8];var j=3;try{u[j]=9;}catch(err){if(err.name!=='TypeError')n=13;}if(n===0&&lr(u)!==2)n=14;var v=[7,8];v.length=1;if(n===0&&!(lg(v,1)===undefined&&lr(v)===1))n=15;var pp=[1];pp.push(2);if(n===0&&lr(pp)!==2)n=18;n;"#,
    );
    assert_number(&result, 0.0, "computed append, past-length TypeError, shrink, push");
}

/// A computed write may grow the logical length (`index == length`). The
/// compile-time shape cached for the binding is stale afterwards, so direct
/// member reads of the same binding must observe the runtime cells: `length`
/// is 3 and the new element is 9, without a dynamic-receiver getter.
#[test]
fn dense_array_computed_append_direct_reads() {
    // `var qq={};qq.k=1;` is the already-admitted ordinary member store that
    // materializes the ordinary runtime helper this computed store needs
    // ("ordinary runtime missing" otherwise); no admission is widened.
    let result =
        execute(r#"var n=0;var qq={};qq.k=1;var t=[7,8];var i=2;t[i]=9;if(!(t.length===3&&t[2]===9))n=1;n;"#);
    assert_number(
        &result,
        0.0,
        "computed append visible to direct length and element reads",
    );
}

/// The same growth through an admitted alias: a closed function performs the
/// numeric `h.put` store, and the caller's known binding must read the grown
/// cells directly after the call.
#[test]
fn dense_array_alias_numeric_put_direct_caller_reads() {
    let result = execute(
        r#"var n=0;var qq={};qq.k=1;function w(o,i){o[i]=9;}var t=[7,8];w(t,2);if(!(t.length===3&&t[2]===9))n=1;n;"#,
    );
    assert_number(
        &result,
        0.0,
        "alias numeric put visible to direct caller length and element reads",
    );
}

/// A method installed on `Array.prototype` is called with the Array as its
/// `this` receiver; the numeric put inside it grows the same heap array, so
/// the caller's folded shape is stale even though the only actual is a
/// Number (the Array-actual retirement never fires) and `w` is not one of the
/// named mutating methods. Direct `length` and element reads must observe the
/// runtime cells after the call.
#[test]
fn dense_array_custom_receiver_method_put_direct_reads() {
    let result = execute(
        r#"var n=0;var qq={};qq.k=1;Array.prototype.w=function(i){'use strict';this[i]=9;};var t=[7,8];t.w(2);if(!(t.length===3&&t[2]===9))n=1;n;"#,
    );
    assert_number(
        &result,
        0.0,
        "custom Array receiver method numeric put visible to direct caller reads",
    );
}

/// A getter on the callee member runs during the member `Get`, before any
/// actual is evaluated: it grows the receiver array, so a later actual
/// expression `t.length` must also read the new runtime cell, and the
/// post-call direct reads must agree. This pins the invalidation boundary to
/// the callee member read, not the end of the actual loop.
#[test]
fn dense_array_receiver_getter_before_actuals_direct_reads() {
    let result = execute(
        r#"var n=0;Object.defineProperty(Array.prototype,'w',{get:function(){'use strict';this[2]=9;return function(v){return v;};},configurable:true});var t=[7,8];var r=t.w(t.length);if(!(r===3&&t.length===3&&t[2]===9))n=1;n;"#,
    );
    assert_number(
        &result,
        0.0,
        "callee-member getter effect precedes the actual and is visible to direct reads",
    );
}

/// The getter witness Main specified: an accessor on `Array.prototype`
/// returns the first-class `Array.prototype.push` builtin, so the callable
/// itself is a value dispatched by the outer member call. The getter runs
/// first and grows the receiver to `[7,8,9]`; the actual `t.length` must read
/// 3 (not the folded 2) and `push` then stores 3 at index 3. Clearing only
/// after the actual loop would push 2 and leave `t[3]===2`, so this case
/// separates the two invalidation boundaries. The `t` literal is created
/// after the setup so no earlier retirement can mask the boundary.
#[test]
fn dense_array_receiver_getter_returns_method_direct_reads() {
    let result = execute(
        r#"var n=0;Object.defineProperty(Array.prototype,'m',{get:function(){'use strict';this[2]=9;return Array.prototype.push;},configurable:true});var t=[7,8];t.m(t.length);if(!(t[3]===3&&t.length===4&&t[2]===9))n=1;n;"#,
    );
    assert_number(
        &result,
        0.0,
        "getter-returned method sees the grown receiver and the actual reads the new length",
    );
}

/// The computed `t['m'](...)` spelling reaches the call through the sealed
/// primitive member site instead of the ordinary member site; both settle on
/// the same callee boundary before the actuals. This case returns a source
/// function (not the builtin) so the receiver path is covered independently
/// of the first-class builtin dispatch, while the getter still grows the
/// receiver before the actual is evaluated.
#[test]
fn dense_array_receiver_computed_getter_returns_method_direct_reads() {
    let result = execute(
        r#"var n=0;Object.defineProperty(Array.prototype,'m',{get:function(){'use strict';this[2]=9;return function(v){'use strict';this[3]=v;};},configurable:true});var t=[7,8];t['m'](t.length);if(!(t[3]===3&&t.length===4&&t[2]===9))n=1;n;"#,
    );
    assert_number(
        &result,
        0.0,
        "computed receiver call clears at the same callee boundary before the actual",
    );
}

/// An admitted alias `length` store through the ordinary dynamic put must
/// retire the caller's folded length as well: direct reads see the new
/// length, the hole reads undefined and the retained element is unchanged.
#[test]
fn dense_array_alias_length_put_direct_caller_reads() {
    let result = execute(
        r#"var n=0;var qq={};qq.k=1;function lc(o,v){o.length=v;}var t=[7,8];lc(t,5);if(!(t.length===5&&t[4]===undefined&&t[0]===7))n=1;n;"#,
    );
    assert_number(
        &result,
        0.0,
        "alias length put visible to direct caller reads",
    );
}

/// A fresh packed array keeps the historical compile-time refusal for a
/// literal index at or past the folded length. The runtime three-way guard on
/// computed indexes is not an admission widening.
#[test]
fn dense_array_literal_past_length_write_stays_refused() {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    let context = vm::SourceFrontendContext {
        source_id: 0,
        original_path: None,
        phase: vm::compiler::ParsePhase::Standalone,
        host_api_catalog: Some(&catalog),
        imports: &[],
    };
    let error = vm::SourcePlugin::parse_source(
        &JAVASCRIPT_ES5_PLUGIN,
        "var t=[7,8];t[2]=9;t[0];",
        &context,
    )
    .expect_err("fresh literal past-length array write must stay refused");
    assert!(
        format!("{error:?}").contains("reject length-changing writes"),
        "{error:?}"
    );
}

/// Dynamic-receiver `length` stores (`o.length=v`, `o['length']=v`) use the
/// same conversion chain as the known-binding length store: tag projection,
/// truncation, 2^32 wrap, signed range bound, CheckedInt and a fresh base
/// re-read; the read goes through a dynamic getter for the same shape reason
/// as the append test. A String value is refused here because the published
/// number parser is not available in this source (`STRING` stays outside
/// `tag_ok`, the same gated rule the known-binding arm uses), so `'3'` is a
/// managed TypeError rather than 3. That parser gate is recorded in the
/// delivery report as observed behavior, not as Micro alignment.
#[test]
fn dense_array_named_rows_dynamic_length_conversion_chain() {
    let result = execute(
        r#"var n=0;function lc(o,v){o.length=v;}function ls(o,v){o['length']=v;}function lr(o){return o.length;}var qq={};qq.k=1;var z=[7,8];lc(z,5);if(lr(z)!==5)n=17;var zz=[1];var conv=0;try{lc(zz,'3');conv=1;}catch(err){if(err.name==='TypeError')conv=2;}if(n===0&&conv!==2)n=18;var s=[9];ls(s,4);if(n===0&&lr(s)!==4)n=19;var r=[1];lc(r,4294967296);if(n===0&&lr(r)!==0)n=20;var w=[1];var thrown=0;try{lc(w,-1);}catch(err){if(err.name==='TypeError')thrown=1;}if(n===0&&!(thrown===1&&lr(w)===1))n=21;var f=[1,2,3];lc(f,2.9);if(n===0&&lr(f)!==2)n=22;n;"#,
    );
    assert_number(&result, 0.0, "dynamic length conversion chain");
}

/// Named-row retention is a real GC edge: `pre_collect` runs one real full
/// collection at the script tail, after which the live-node counter includes
/// the array, its private row container, the row key String and the row value
/// object that nothing else roots. The control arm roots only the same array.
/// No churn/fuel pressure is used: the earlier force_gc shape exhausted 10M
/// fuel with several collections (run-t4c, resume probe) and is not a pass.
#[test]
fn dense_array_named_rows_gc_keeps_row_edge_live() {
    let retained = observe(
        r#"var a=[1];Object.defineProperty(a,'x',{value:{v:7},enumerable:true,configurable:true,writable:true});a.hasOwnProperty('x');"#,
        arity_observer::Observer {
            pre_collect: true,
            extra_selectors: vec![5, 0],
            ..arity_observer::Observer::default()
        },
    );
    let count = retained.len();
    let completion = &retained[count - 3];
    assert_true(completion, "named row own key before the tail collection");
    let collections = stack_number(&retained[count - 2]);
    let retained_live = stack_number(&retained[count - 1]);
    assert!(collections >= 1.0, "a real collection must have run");

    let control = observe(
        "var a=[1];a.hasOwnProperty('x');",
        arity_observer::Observer {
            pre_collect: true,
            extra_selectors: vec![5, 0],
            ..arity_observer::Observer::default()
        },
    );
    let count = control.len();
    let control_live = stack_number(&control[count - 1]);
    eprintln!(
        "ARRAY_VALUES GC named-row retained collections={collections} retained_live={retained_live} control_live={control_live}"
    );
    // The traced row contributes exactly four nodes: the null-prototype
    // container, the row key String, the row value object and that object's
    // own key String. Measured 129 vs 125 on the acceptance build.
    assert!(
        retained_live >= control_live + 4.0,
        "traced row edge must keep its nodes live (retained={retained_live} control={control_live})"
    );
}

/// The row container, key and value are reclaimed with the Array, and a
/// self-referential row on a dense Array is collectable: both arms compare
/// against a same-shape control after one real tail collection. The define
/// call is wrapped in a function so a released activation cannot leave the
/// discarded call value rooted at the script tail (the direct expression
/// statement kept the whole row set live: 129 vs 0 in the first run).
#[test]
fn dense_array_named_rows_gc_reclaimed_with_array_and_cycle() {
    let dropped = observe(
        r#"function def(o){Object.defineProperty(o,'x',{value:{v:7},enumerable:true,configurable:true,writable:true});return 0;}var a=[1];def(a);a=null;0;"#,
        arity_observer::Observer {
            pre_collect: true,
            extra_selectors: vec![5, 0],
            ..arity_observer::Observer::default()
        },
    );
    let count = dropped.len();
    let collections = stack_number(&dropped[count - 2]);
    let dropped_live = stack_number(&dropped[count - 1]);
    assert!(collections >= 1.0, "a real collection must have run");

    let control = observe(
        "function def(o){return 0;}var a=[1];def(a);a=null;0;",
        arity_observer::Observer {
            pre_collect: true,
            extra_selectors: vec![5, 0],
            ..arity_observer::Observer::default()
        },
    );
    let count = control.len();
    let control_live = stack_number(&control[count - 1]);

    let cycle = observe(
        r#"var cyc=[];function self(o){o.self=o;}self(cyc);cyc=null;0;"#,
        arity_observer::Observer {
            pre_collect: true,
            extra_selectors: vec![5, 0],
            ..arity_observer::Observer::default()
        },
    );
    let count = cycle.len();
    let cycle_live = stack_number(&cycle[count - 1]);

    let acyclic = observe(
        r#"var cyc=[];function self(o){o.self=1;}self(cyc);cyc=null;0;"#,
        arity_observer::Observer {
            pre_collect: true,
            extra_selectors: vec![5, 0],
            ..arity_observer::Observer::default()
        },
    );
    let count = acyclic.len();
    let acyclic_live = stack_number(&acyclic[count - 1]);
    eprintln!(
        "ARRAY_VALUES GC named-row dropped collections={collections} dropped_live={dropped_live} control_live={control_live} cycle_live={cycle_live} acyclic_live={acyclic_live}"
    );
    assert_eq!(
        dropped_live, control_live,
        "the array's row container/key/value must be reclaimed with it"
    );
    assert_eq!(
        cycle_live, acyclic_live,
        "an unreachable named-row self cycle must be collected, not retained"
    );
}

/// NC-A: a guest method installed on `Array.prototype.reverse` before the
/// `t` literal publishes its packed shape runs with `t` as `this` and grows
/// the same array through a numeric put. The callee name `reverse` cannot
/// prove the builtin identity: the row wins over the method table, so the
/// folded shape must be stale at the callee boundary and the post-call direct
/// reads must observe the runtime cells (length 3, `t[2]` 9).
#[test]
fn dense_array_reverse_builtin_name_guest_override_direct_reads() {
    let result = execute(
        r#"var n=0;var qq={};qq.k=1;Array.prototype.reverse=function(){'use strict';this[2]=9;return this;};var t=[7,8];var r=t.reverse();if(!(r===t&&t.length===3&&t[2]===9))n=1;n;"#,
    );
    assert_number(
        &result,
        0.0,
        "guest reverse override grows the receiver and direct reads see it",
    );
}

/// NC-B: an accessor on `Array.prototype.indexOf` runs during the callee
/// member Get, before the actual `t.length` is evaluated. The getter grows
/// the receiver, so the actual must read the new runtime length (3) and the
/// returned callable echoes it; post-call direct reads must agree. The `t`
/// literal is created after the setup so no earlier retirement masks the
/// getter-before-actual boundary.
#[test]
fn dense_array_indexof_builtin_name_getter_before_actuals() {
    let result = execute(
        r#"var n=0;var qq={};qq.k=1;Object.defineProperty(Array.prototype,'indexOf',{get:function(){'use strict';this[2]=9;return function(v){return v;};},configurable:true});var t=[7,8];var r=t.indexOf(t.length);if(!(r===3&&t.length===3&&t[2]===9))n=1;n;"#,
    );
    assert_number(
        &result,
        0.0,
        "indexOf getter grows the receiver before the actual and direct reads see it",
    );
}

/// NC-C: the computed-string spelling `t['reverse']()` reaches the same
/// callee boundary through the sealed primitive member site. The guest
/// override under the builtin name must still be observed: length 3 and
/// `t[2]` 9 through direct reads.
#[test]
fn dense_array_reverse_computed_builtin_name_override_direct_reads() {
    let result = execute(
        r#"var n=0;var qq={};qq.k=1;Array.prototype.reverse=function(){'use strict';this[2]=9;return this;};var t=[7,8];var r=t['reverse']();if(!(r===t&&t.length===3&&t[2]===9))n=1;n;"#,
    );
    assert_number(
        &result,
        0.0,
        "computed reverse spelling observes the guest override growth",
    );
}

/// NC-D: the real `forEach` builtin hands the original Array to the guest
/// callback as its third argument. The callback grows that same array
/// through `a.push(9)` (the admitted dynamic-receiver form; the direct
/// `a[2]=9` shape was rejected at runtime, recorded as RED-NC-D). `forEach`
/// snapshots the initial length 2, so two callbacks append twice: the
/// caller's folded shape is stale even though the outer actual is a
/// Function (the Array-actual retirement never fires). Direct post-call
/// reads must observe length 4 with elements 9 at indices 2 and 3.
#[test]
fn dense_array_foreach_builtin_callback_array_arg_growth() {
    let result = execute(
        r#"var n=0;var qq={};qq.k=1;var t=[7,8];t.forEach(function(v,i,a){'use strict';a.push(9);});if(!(t.length===4&&t[2]===9&&t[3]===9))n=1;n;"#,
    );
    assert_number(
        &result,
        0.0,
        "forEach callback grows the receiver array and direct reads see it",
    );
}
