//! S1n: installed-global rows on the globalThis object (design §9, T1-T19).
//!
//! Every expectation below is literal and derived from the design's §5.3 row
//! proof and §5.1 `installed_now` table, never from a run.
use pd_vm_compat_frontends::javascript::cli::{
    compile_javascript_es5_eval_source, compile_javascript_es5_source,
};
use vm::{Value, Vm, VmStatus};

fn parse(source: &str) -> Result<vm::FrontendIr, vm::ParseError> {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    let context = vm::SourceFrontendContext {
        source_id: 0,
        original_path: None,
        phase: vm::compiler::ParsePhase::Standalone,
        host_api_catalog: Some(&catalog),
        imports: &[],
    };
    vm::SourcePlugin::parse_source(
        &pd_vm_compat_frontends::JAVASCRIPT_ES5_PLUGIN,
        source,
        &context,
    )
}

fn run_machine(mut machine: Vm, source: &str, fuel: u64) -> Value {
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..vm::JitConfig::default()
    });
    machine.set_fuel(fuel);
    let status = machine
        .run()
        .unwrap_or_else(|error| panic!("guest execution: {error:?}; stack={:?}", machine.stack()));
    assert_eq!(status, VmStatus::Halted, "{source}");
    machine.stack().last().expect("completion value").clone()
}

fn execute(source: &str) -> Value {
    let machine: Vm = compile_javascript_es5_source(source)
        .unwrap_or_else(|error| panic!("source must compile: {source}\n{error:?}"));
    run_machine(machine, source, 10_000_000)
}

/// The eval surface needs the `compat_eval` catalog and host module;
/// `compile_javascript_es5_source` does not install them, and calling `eval`
/// against it throws at run time. T16 uses this harness.
fn execute_eval(source: &str) -> Value {
    let machine: Vm = compile_javascript_es5_eval_source(source)
        .unwrap_or_else(|error| panic!("source must compile: {source}\n{error:?}"));
    run_machine(machine, source, 10_000_000)
}

fn assert_bool_result(result: Value, source: &str, expected: bool) {
    let Value::Map(fields) = result else {
        panic!("boxed Boolean result: {result:?}");
    };
    assert_eq!(
        fields.get(&Value::string("tag")),
        Some(&Value::Int(2)),
        "{source} => {fields:?}"
    );
    assert_eq!(
        fields.get(&Value::string("flag")),
        Some(&Value::Bool(expected)),
        "{source}"
    );
}

fn assert_guest_bool(source: &str, expected: bool) {
    assert_bool_result(execute(source), source, expected);
}

fn assert_guest_bool_eval(source: &str, expected: bool) {
    assert_bool_result(execute_eval(source), source, expected);
}

/// The §9.4 boundary sources seed 224/225 script rows, so their finite
/// prologue work outruns the 10M fuel slice the guest harness starts with.
/// The 256 policy is a compile-time disable, so this only raises the run
/// budget; a yielded run is still a failure, never a pass.
fn assert_guest_bool_with_fuel(source: &str, expected: bool, fuel: u64) {
    let machine: Vm = compile_javascript_es5_source(source)
        .unwrap_or_else(|error| panic!("source must compile: {source}\n{error:?}"));
    assert_bool_result(run_machine(machine, source, fuel), source, expected);
}

/// The design's §9.4 all-demanded prelude: the 28 gated names this frontend
/// can install, plus the four unconditional ones in the row table.
const ALL_DEMANDED_PRELUDE: &str = "Math;JSON;Number;Boolean;String;Array;ArrayBuffer;Uint8ClampedArray;Int8Array;Uint8Array;Int16Array;Uint16Array;Int32Array;Uint32Array;Float32Array;Float64Array;parseInt;parseFloat;isNaN;isFinite;EvalError;ReferenceError;SyntaxError;URIError;InternalError;RangeError;TypeError;Object;";

fn capacity_source(bindings: usize, expected_rows: usize) -> String {
    let mut source = String::from(ALL_DEMANDED_PRELUDE);
    for index in 0..bindings {
        source.push_str(&format!("var v{index}=0;"));
    }
    source.push_str(&format!("Object.keys(globalThis).length==={expected_rows}"));
    source
}

// ---------------------------------------------------------------------------
// §9.1 Membership (the S1n movement)
// ---------------------------------------------------------------------------

#[test]
fn t1_script_only_program_keys_literal() {
    assert_guest_bool(
        "var x=1;Object.keys(globalThis).join()==='globalThis,Object,TypeError,Infinity,NaN,undefined,x'",
        true,
    );
}

#[test]
fn t2_math_and_parseint_program_keys_literal() {
    assert_guest_bool(
        "var n=parseInt('3');var k=Math.abs(-1);Object.keys(globalThis).join()==='globalThis,Object,Math,TypeError,parseInt,Infinity,NaN,undefined,n,k'",
        true,
    );
}

#[test]
fn t3_own_property_and_in_answer_the_installed_set() {
    assert_guest_bool(
        "Math.abs(-1);globalThis.hasOwnProperty('Math') && ('Math' in globalThis) && !globalThis.hasOwnProperty('Number') && !('Number' in globalThis)",
        true,
    );
}

#[test]
fn t4_parse_int_row_value_is_the_bare_builtin() {
    assert_guest_bool(
        "parseInt('3');globalThis.hasOwnProperty('parseInt') && globalThis.parseInt===parseInt",
        true,
    );
}

#[test]
fn t5_alias_view_keeps_self_row_first_and_object_second() {
    assert_guest_bool(
        "var a=globalThis;Object.keys(a).indexOf('Object')===1 && Object.keys(a).indexOf('globalThis')===0",
        true,
    );
}

#[test]
fn t6_computed_key_read_sees_the_seeded_row() {
    // The design's §9.1 literal said `typeof globalThis[j]==='function'`, but
    // this frontend classifies `Math` as `Kind::Object` (`lower_get`'s
    // BuiltinMath arm), so the truthful literal is `'object'`.
    assert_guest_bool(
        "var j='Math';var k=Math.abs(-1);globalThis[j]===globalThis.Math && typeof globalThis[j]==='object'",
        true,
    );
}

#[test]
fn t7_number_stays_absent_without_demand() {
    assert_guest_bool(
        "var j='Number';var k=Object.keys(globalThis).join();!globalThis.hasOwnProperty('Number') && !('Number' in globalThis) && globalThis[j]===undefined && k.indexOf('Number')<0",
        true,
    );
}

#[test]
fn t8_host_catalog_globals_stay_absent() {
    assert_guest_bool(
        "var k=Object.keys(globalThis).join();!globalThis.hasOwnProperty('Function') && !globalThis.hasOwnProperty('Date') && k.indexOf('Function')<0",
        true,
    );
}

#[test]
fn t9_uri_globals_keep_values_without_rows() {
    assert_guest_bool(
        "encodeURI('a b');globalThis.encodeURI===encodeURI && !globalThis.hasOwnProperty('encodeURI')",
        true,
    );
}

// ---------------------------------------------------------------------------
// §9.2 Value agreement: the row seed equals the static read
// ---------------------------------------------------------------------------

#[test]
fn rows_agree_with_static_reads_for_each_value_family() {
    assert_guest_bool("Math.abs(-1);globalThis.Math===Math", true);
    assert_guest_bool("parseInt('3');globalThis.parseInt===parseInt", true);
    assert_guest_bool(
        "globalThis.undefined===undefined && globalThis.NaN!==globalThis.NaN && globalThis.Infinity===1/0",
        true,
    );
    assert_guest_bool("globalThis.TypeError===TypeError", true);
}

// ---------------------------------------------------------------------------
// §9.3 Order, shadowing and duplicates
// ---------------------------------------------------------------------------

#[test]
fn t10_shadowed_math_has_one_row_at_its_declaration_position() {
    assert_guest_bool(
        "var Math=5;Object.keys(globalThis).join()==='globalThis,Object,TypeError,Infinity,NaN,undefined,Math'",
        true,
    );
}

#[test]
fn t11_shadowed_math_row_and_binding_agree_two_way() {
    assert_guest_bool("var Math=5;Math===5 && globalThis.Math===5", true);
}

#[test]
fn t12_global_this_binding_adds_no_second_self_row() {
    assert_guest_bool(
        "var saved=globalThis;var globalThis=5;Object.keys(saved).join()==='globalThis,Object,TypeError,Infinity,NaN,undefined,saved' && typeof globalThis==='number' && globalThis===5 && saved.globalThis===5",
        true,
    );
}

#[test]
fn t13_delete_removes_only_the_row() {
    assert_guest_bool(
        "var x=1;delete globalThis.x;var k=Object.keys(globalThis).join();k.indexOf('x')<0 && globalThis.x===undefined && x===1",
        true,
    );
}

// ---------------------------------------------------------------------------
// §9.4 Capacity, ceiling and the fragment exclusion
// ---------------------------------------------------------------------------

#[test]
fn t14_two_hundred_twenty_four_bindings_sit_exactly_at_the_ceiling() {
    // 32 installed names + 224 script bindings = 256, the largest seeding
    // configuration (the ceiling refuses `> 256`, not `>= 256`).
    assert_guest_bool_with_fuel(&capacity_source(224, 256), true, 1_500_000_000);
}

#[test]
fn t15_two_hundred_twenty_five_bindings_disable_seeding() {
    // 32 + 225 = 257 exceeds the ceiling: the rows revert to today's
    // `1 + |B|` = 226, with no guest assert and no halt.
    assert_guest_bool_with_fuel(&capacity_source(225, 226), true, 1_500_000_000);
}

#[test]
fn t16_a_fragment_adds_no_rows() {
    // The fragment names globalThis and a gated builtin, so its own seeding
    // gate would be true; the parent-write is visible as a duplicate Math row.
    assert_guest_bool_eval(
        "var a=Object.keys(globalThis).length;Math.abs(-1);(1,eval)('globalThis;Math.abs(-1);1');Object.keys(globalThis).length===a && globalThis.hasOwnProperty('Math')",
        true,
    );
}

#[test]
fn t17_i1_seeding_creates_no_numeric_or_environment_demand() {
    assert_guest_bool(
        "globalThis.hasOwnProperty('parseInt')===false && Object.keys(globalThis).join()==='globalThis,Object,TypeError,Infinity,NaN,undefined'",
        true,
    );
    let ir = parse("globalThis;").expect("globalThis compiles");
    assert!(
        !ir.functions.iter().any(|f| matches!(
            f.name.as_str(),
            "__compat_es5_numeric_call" | "__compat_es5_global_env_get"
        )),
        "S1n must not install the numeric dispatcher or the shared global env"
    );
}

#[test]
fn t18_unmentioned_program_still_pays_nothing() {
    let quiet = compile_javascript_es5_source("1;").expect("1; compiles");
    assert!(
        !quiet
            .program()
            .constants
            .contains(&Value::string("globalThis")),
        "a program that never mentions globalThis must not pay a globalThis constant"
    );
    let quiet_ir = parse("1;").expect("1; compiles");
    assert!(
        !quiet_ir
            .functions
            .iter()
            .any(|f| f.name == "__compat_es5_intrinsic_bootstrap"),
        "a plain script must not install the ordinary realm bootstrap"
    );
    let mentioned = parse("globalThis;").expect("globalThis compiles");
    assert!(
        mentioned
            .functions
            .iter()
            .any(|f| f.name == "__compat_es5_intrinsic_bootstrap"),
        "control: a direct globalThis mention must install the bootstrap"
    );
}

// ---------------------------------------------------------------------------
// The Boolean/String predicate is the global gate only, never a
// `.constructor`-only primitive carrier read.
// ---------------------------------------------------------------------------

#[test]
fn t19_constructor_only_reads_do_not_install_boolean_or_string_rows() {
    assert_guest_bool(
        "var c=(true).constructor;var d=('x').constructor;!globalThis.hasOwnProperty('Boolean') && !('Boolean' in globalThis) && !globalThis.hasOwnProperty('String') && !('String' in globalThis) && Object.keys(globalThis).indexOf('Boolean')<0 && Object.keys(globalThis).indexOf('String')<0",
        true,
    );
}

// ---------------------------------------------------------------------------
// §9.5 Storage identity: one canonical value for a script binding and its
// globalThis row, through untracked receivers, derived aliases and computed
// keys. Each expectation is the witness program plus the agreement read.
// ---------------------------------------------------------------------------

#[test]
fn t20_parameter_receiver_write_reaches_the_script_binding() {
    // `o` is not a tracked globalThis receiver: the write is only recognized
    // when the run-time dispatch sees the argument is the global object.
    assert_guest_bool(
        "var x=1;function f(o){o.x=2;}f(globalThis);x===2 && globalThis.x===2",
        true,
    );
}

#[test]
fn t21_derived_alias_computed_write_reaches_the_script_binding() {
    assert_guest_bool(
        "var x=1;var g=globalThis;globalThis['x']=5;x===5 && globalThis.x===5",
        true,
    );
}

#[test]
fn t22_computed_key_write_reaches_the_script_binding() {
    assert_guest_bool(
        "var x=1;globalThis['x'+'']=7;x===7 && globalThis.x===7",
        true,
    );
}

#[test]
fn t23_eval_fragment_write_reaches_the_script_binding() {
    // The enclosing realm publishes every script binding into the shared
    // environment for indirect eval, and the fragment's bare assignment writes
    // that entry; the bare read in the parent must observe it.
    assert_guest_bool_eval("var x=1;(1,eval)('x=3');x===3", true);
}

#[test]
fn t24_delete_detaches_the_row_but_keeps_the_es5_var_binding() {
    // A script `var` binding is not a property of the global object, so
    // deleting the mirrored row cannot delete the binding: the row detaches
    // (the existing `delete globalThis.<name>` contract) and the bare name
    // keeps its value.
    assert_guest_bool(
        "var x=1;var d=delete globalThis.x;typeof x==='number' && x===1 && d===true && typeof globalThis.x==='undefined'",
        true,
    );
}

#[test]
fn t25_closure_alias_computed_write_reaches_the_script_binding() {
    assert_guest_bool(
        "var x=1;var g=globalThis;function f(){g['x']=9;}f();x===9 && globalThis.x===9",
        true,
    );
}

#[test]
fn t26_ordinary_object_writes_leave_script_bindings_alone() {
    // The receiver identity check must keep every unrelated object write
    // ordinary, even when the written key equals a script binding name.
    assert_guest_bool(
        "var x=1;function f(o){o.x=2;}var o={};f(o);x===1 && o.x===2 && globalThis.x===1",
        true,
    );
}

#[test]
fn t27_bare_write_after_alias_write_keeps_both_sides_agreeing() {
    assert_guest_bool(
        "var x=1;function f(o){o.x=2;}f(globalThis);x=3;x===3 && globalThis.x===3",
        true,
    );
}

#[test]
fn t28_write_recreating_a_detached_row_keeps_the_binding_detached() {
    // The identity dispatch is gated on the pre-write own row, so a write that
    // recreates a row deleted earlier keeps today's detach contract: the new
    // property does not re-attach the script binding.
    assert_guest_bool(
        "var x=1;var g=globalThis;delete g.x;function f(o){o.x=17;}f(g);x===1 && g.x===17",
        true,
    );
}
