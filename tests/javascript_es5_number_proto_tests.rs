//! `Number(value)`, `Number.prototype.toString(radix)`,
//! `Number.prototype.toFixed`, `Number.prototype.toExponential`,
//! `Number.prototype.toPrecision`, and `String(value)` on the certified,
//! JIT-disabled interpreter.
//!
//! The tests pin the bounded ES5 semantics implemented by these call paths:
//!
//! * `Number(value)` is `+0` with no argument, otherwise the bounded ToNumber
//!   (Number, Null, Boolean, String through the accepted StringNumericLiteral
//!   parser, and NaN for Undefined and Object).
//! * `Number.prototype.toFixed` rounds the exact binary64 value to fixed
//!   decimal, with Micro's half-away-from-zero rule and the admitted 0..100
//!   digit range.
//! * `Number.prototype.toPrecision` emits the requested significant digits,
//!   uses Micro's fixed/scientific cutover, and admits precision 1..100.
//! * `Number.prototype.toExponential` emits Micro's shortest exponent form
//!   when digits are omitted, or rounds exact binary64 digits half away from
//!   zero for explicit precision in 0..=100.
//! * `Number.prototype.toString(radix)` reuses the accepted ES5 9.8.1
//!   shortest-digit producer for radix 10 and converts the integer part by
//!   exact repeated division for radix 2..=36.
//! * `String(value)` is the empty String with no argument, otherwise the
//!   bounded ToString through the accepted Number and fixed-scalar producers.
//!
//! Every value is compared inside the guest, so the assertion never depends on
//! a host-side projection of a guest String.

use vm::Value;

fn machine(source: &str) -> vm::Vm {
    pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_source(source)
        .unwrap_or_else(|error| panic!("source={source:?} {error:?}"))
}

fn run(source: &str) -> Value {
    let mut machine = machine(source);
    machine.set_fuel(10_000_000);
    let status = machine.run();
    eprintln!(
        "NUMBER_PROTO_VM source={source:?} status={status:?} stack={:?}",
        machine.stack()
    );
    assert_eq!(
        status.unwrap_or_else(|error| panic!("source={source:?} {error:?}")),
        vm::VmStatus::Halted,
        "{source}"
    );
    machine.stack().last().expect("completion").clone()
}

fn code(source: &str) -> i64 {
    let result = run(source);
    let Value::Map(map) = result else {
        panic!("boxed value: {result:?}");
    };
    match map.get(&Value::string("number")) {
        Some(Value::Float(number)) => *number as i64,
        Some(Value::Int(number)) => *number,
        other => panic!("case: {other:?}\nsource={source:?}"),
    }
}

/// One guest program that walks every accepted value and reports the index of
/// the first mismatch. Each `else if` keeps a single failing case visible.
#[test]
fn number_string_calls_and_number_to_string_values() {
    let source = "var n=0;\
if(!(Number()===0))n=1;\
else if(!(Number(\"12\")===12))n=2;\
else if(!(Number(\" 3.5 \")===3.5))n=3;\
else if(!(Number(null)===0))n=4;\
else if(!(Number(undefined)!==Number(undefined)))n=5;\
else if(!(Number(\"abc\")!==Number(\"abc\")))n=6;\
else if(!(Number(true)===1))n=7;\
else if(!(Number(\"\")===0))n=8;\
else if(!((255).toString(16)===\"ff\"))n=9;\
else if(!((255).toString(2)===\"11111111\"))n=10;\
else if(!((255).toString(36)===\"73\"))n=11;\
else if(!((-255).toString(16)===\"-ff\"))n=12;\
else if(!((9007199254740991).toString(16)===\"1fffffffffffff\"))n=13;\
else if(!((0.1).toString()===\"0.1\"))n=14;\
else if(!((123.456).toString()===\"123.456\"))n=15;\
else if(!((-0).toString()===\"0\"))n=16;\
else if(!((1e21).toString()===\"1e+21\"))n=17;\
else if(!((1e20).toString()===\"100000000000000000000\"))n=18;\
else if(!((1e-7).toString()===\"1e-7\"))n=19;\
else if(!((0.000001).toString()===\"0.000001\"))n=20;\
else if(!((0/0).toString()===\"NaN\"))n=21;\
else if(!((1/0).toString()===\"Infinity\"))n=22;\
else if(!((-1/0).toString()===\"-Infinity\"))n=23;\
else if(!((5).toString()===\"5\"))n=24;\
else if(!((5).toString(undefined)===\"5\"))n=25;\
else if(!((5).toString(10)===\"5\"))n=26;\
else if(!((5).toString(10.9)===\"5\"))n=27;\
else if(!(String()===\"\"))n=28;\
else if(!(String(12)===\"12\"))n=29;\
else if(!(String(null)===\"null\"))n=30;\
else if(!(String(undefined)===\"undefined\"))n=31;\
else if(!(String(\"x\")===\"x\"))n=32;\
else if(!(String(true)===\"true\"))n=33;\
else if(!(String(0.1)===\"0.1\"))n=34;\
n;";
    assert_eq!(code(source), 0, "first failing index");
}

/// 15.7.4.2 step 3: `ToInteger(radix)` outside `2..=36` throws the guest
/// RangeError with the upstream message. `NaN` is not inside the domain even
/// though both bound comparisons are false, and `null` converts to `+0`. The
/// value formatting never runs first, so a NaN/Infinity receiver with a bad
/// radix throws as well.
#[test]
fn number_to_string_out_of_range_radix_is_range_error() {
    let source = "var n=0;\
try{(5).toString(1);}catch(e){if(e.name===\"RangeError\"&&e.message===\"radix must be between 2 and 36\")n=n+1;}\
try{(5).toString(37);}catch(e){if(e.name===\"RangeError\"&&e.message===\"radix must be between 2 and 36\")n=n+1;}\
try{(5).toString(0);}catch(e){if(e.name===\"RangeError\"&&e.message===\"radix must be between 2 and 36\")n=n+1;}\
try{(5).toString(-1);}catch(e){if(e.name===\"RangeError\"&&e.message===\"radix must be between 2 and 36\")n=n+1;}\
try{(5).toString(null);}catch(e){if(e.name===\"RangeError\"&&e.message===\"radix must be between 2 and 36\")n=n+1;}\
try{(5).toString(\"abc\");}catch(e){if(e.name===\"RangeError\"&&e.message===\"radix must be between 2 and 36\")n=n+1;}\
try{(5).toString(0/0);}catch(e){if(e.name===\"RangeError\"&&e.message===\"radix must be between 2 and 36\")n=n+1;}\
try{(0).toString(0/0);}catch(e){if(e.name===\"RangeError\"&&e.message===\"radix must be between 2 and 36\")n=n+1;}\
try{(0/0).toString(1);}catch(e){if(e.name===\"RangeError\"&&e.message===\"radix must be between 2 and 36\")n=n+1;}\
try{(1/0).toString(1);}catch(e){if(e.name===\"RangeError\"&&e.message===\"radix must be between 2 and 36\")n=n+1;}\
n;";
    assert_eq!(
        code(source),
        10,
        "every invalid radix throws the RangeError"
    );
}

/// In-domain fractional radix is `ToInteger`'d toward zero, so both ends of
/// the accepted interval keep working. A non-Number receiver still keeps the
/// ordinary TypeError: the receiver check precedes the radix check.
#[test]
fn number_to_string_radix_truncation_and_receiver_type_error() {
    let source = "var n=0;\
if((5).toString(10.9)===\"5\")n=n+1;\
if((5).toString(36.9)===\"5\")n=n+1;\
if((35).toString(36.9)===\"z\")n=n+1;\
try{(5).toString.call(null);}catch(e){if(e.name===\"TypeError\")n=n+1;}\
if(Number.prototype.toString.call(5)===\"5\")n=n+1;\
n;";
    assert_eq!(
        code(source),
        5,
        "truncated radix accepted, receiver TypeError kept"
    );
}

/// `Number.prototype.toFixed` follows pinned Micro's exact binary64 fixed
/// rounding, including half-away-from-zero ties, negative rounded zero,
/// non-finite values, and the `1e21` free-format cutoff.
#[test]
fn number_to_fixed_matches_fixed_micro_values() {
    let source = r#"var n=0;
if((0.1).toFixed(20)!=="0.10000000000000000555")n=1;
else if((1.005).toFixed(2)!=="1.00")n=2;
else if((-1.005).toFixed(2)!=="-1.00")n=3;
else if((1.125).toFixed(2)!=="1.13")n=4;
else if((-1.125).toFixed(2)!=="-1.13")n=5;
else if((2.55).toFixed(1)!=="2.5")n=6;
else if((1.25).toFixed(1)!=="1.3")n=7;
else if((-1.25).toFixed(1)!=="-1.3")n=8;
else if((-1e-10).toFixed(0)!=="-0")n=9;
else if((-0).toFixed(2)!=="0.00")n=10;
else if((0/0).toFixed(2)!=="NaN")n=11;
else if((1/0).toFixed(2)!=="Infinity")n=12;
else if((-1/0).toFixed(2)!=="-Infinity")n=13;
else if((123.456).toFixed(2)!=="123.46")n=14;
else if((1).toFixed(20)!=="1.00000000000000000000")n=15;
else if((1e20).toFixed(0)!=="100000000000000000000")n=16;
else if((1e21).toFixed(0)!=="1e+21")n=17;
else if((1).toFixed()!=="1")n=18;
else if((5e-324).toFixed(20)!=="0.00000000000000000000")n=19;
else if((2.5e-7).toFixed(20)!=="0.00000025000000000000")n=20;
else if((1.999).toFixed(2)!=="2.00")n=21;
else if((9007199254740991).toFixed(0)!=="9007199254740991")n=22;
else if((1e21-131072).toFixed(0)!=="999999999999999868928")n=23;
else if((-1e21+131072).toFixed(2)!=="-999999999999999868928.00")n=24;
else if((-1e21).toFixed(20)!=="-1e+21")n=25;
n;"#;
    assert_eq!(code(source), 0, "first fixed-format mismatch");
}

#[test]
fn number_to_fixed_remains_absent_when_unreferenced() {
    assert_eq!(
        code("('toFixed' in Number.prototype)?1:0;"),
        0,
        "unused formatter leaves no Number-prototype row"
    );
}

#[test]
fn number_to_fixed_to_integer_digits_and_range_error() {
    let source = r#"var n=0;
if((1).toFixed() === "1")n=n+1;
if((1).toFixed(undefined)==="1")n=n+1;
if((1).toFixed(0/0)==="1")n=n+1;
if((1).toFixed(null)==="1")n=n+1;
if((1).toFixed(false)==="1")n=n+1;
if((1).toFixed(true)==="1.0")n=n+1;
if((1).toFixed(2.9)==="1.00")n=n+1;
if((1).toFixed(-0.9)==="1")n=n+1;
if((1).toFixed(20.9)==="1.00000000000000000000")n=n+1;
if((1).toFixed(21)==="1.000000000000000000000")n=n+1;
if((1).toFixed(100).length===102&&(1).toFixed(100).substring(0,3)==="1.0")n=n+1;
if((0/0).toFixed(21)==="NaN")n=n+1;
if((1).toFixed("2")==="1.00")n=n+1;
var errors=0;
try{(1).toFixed(-1);}catch(err1){if(err1.name==="RangeError"&&err1.message==="invalid number of digits")errors=errors+1;}
try{(1).toFixed(101);}catch(err2){if(err2.name==="RangeError"&&err2.message==="invalid number of digits")errors=errors+1;}
try{(1).toFixed(1/0);}catch(err3){if(err3.name==="RangeError"&&err3.message==="invalid number of digits")errors=errors+1;}
try{(1).toFixed(-1/0);}catch(err4){if(err4.name==="RangeError"&&err4.message==="invalid number of digits")errors=errors+1;}
n===13&&errors===4?0:1;"#;
    assert_eq!(code(source), 0, "ToInteger defaults, truncation and bounds");
}

#[test]
fn number_to_exponential_matches_fixed_micro_values() {
    let source = r#"var n=0;
if((1).toExponential()!=="1e+0")n=1;
else if((0.1).toExponential()!=="1e-1")n=2;
else if((1e-7).toExponential()!=="1e-7")n=3;
else if((1e21).toExponential()!=="1e+21")n=4;
else if((-1).toExponential()!=="-1e+0")n=5;
else if((1).toExponential(2)!=="1.00e+0")n=6;
else if((0.1).toExponential(2)!=="1.00e-1")n=7;
else if((1.25).toExponential(1)!=="1.3e+0")n=8;
else if((-1.25).toExponential(1)!=="-1.3e+0")n=9;
else if((1.005).toExponential(2)!=="1.00e+0")n=10;
else if((9.999).toExponential(2)!=="1.00e+1")n=11;
else if((0).toExponential(3)!=="0.000e+0")n=12;
else if((-0).toExponential(2)!=="0.00e+0")n=13;
else if((0/0).toExponential()!=="NaN")n=14;
else if((1/0).toExponential(2)!=="Infinity")n=15;
else if((-1/0).toExponential(2)!=="-Infinity")n=16;
else if((5e-324).toExponential(2)!=="4.94e-324")n=17;
else if((1e-308).toExponential(2)!=="1.00e-308")n=18;
else if((1e308).toExponential(2)!=="1.00e+308")n=19;
else if((1.7976931348623157e308).toExponential(20)!=="1.79769313486231570815e+308")n=20;
n;"#;
    assert_eq!(code(source), 0, "first exponential-format mismatch");
}

#[test]
fn number_to_exponential_to_integer_digits_and_range_error() {
    let source = r#"var n=0;
if((1).toExponential(undefined)==="1e+0")n=n+1;
if((1).toExponential(null)==="1e+0")n=n+1;
if((1).toExponential(false)==="1e+0")n=n+1;
if((1).toExponential(true)==="1.0e+0")n=n+1;
if((1).toExponential(2.9)==="1.00e+0")n=n+1;
if((1).toExponential(-0.9)==="1e+0")n=n+1;
if((1).toExponential(0/0)==="1e+0")n=n+1;
if((1).toExponential("2")==="1.00e+0")n=n+1;
if((1).toExponential(100).length===105)n=n+1;
if((0/0).toExponential(101)==="NaN")n=n+1;
if((1/0).toExponential(101)==="Infinity")n=n+1;
var errors=0;
try{(1).toExponential(-1);}catch(e1){if(e1.name==="RangeError"&&e1.message==="invalid number of digits")errors=errors+1;}
try{(1).toExponential(101);}catch(e2){if(e2.name==="RangeError"&&e2.message==="invalid number of digits")errors=errors+1;}
try{(1).toExponential(1/0);}catch(e3){if(e3.name==="RangeError"&&e3.message==="invalid number of digits")errors=errors+1;}
try{(1).toExponential(-1/0);}catch(e4){if(e4.name==="RangeError"&&e4.message==="invalid number of digits")errors=errors+1;}
n===11&&errors===4?0:1;"#;
    assert_eq!(
        code(source),
        0,
        "ToInteger defaults, truncation, and bounds"
    );
}

#[test]
fn number_to_exponential_receiver_metadata_apply_and_coexistence() {
    let source = r#"var n=0;
if(typeof (3).toExponential==="function")n=n+1;
if((3).toExponential(2)==="3.00e+0")n=n+1;
if(Number.prototype.toExponential.call(3,2)==="3.00e+0")n=n+1;
if(Number.prototype.toExponential.apply(3,[2])==="3.00e+0")n=n+1;
if(Number.prototype.toExponential===Number.prototype.toExponential)n=n+1;
if(Number.prototype.toExponential.length===1)n=n+1;
if(Number.prototype.toExponential.name==="toExponential")n=n+1;
if(Number.prototype.hasOwnProperty("toExponential"))n=n+1;
if(new ArrayBuffer(8).byteLength===8&&(255).toString(16)==="ff"&&(1).toExponential()==="1e+0")n=n+1;
var errors=0;try{Number.prototype.toExponential.call({},2);}catch(e1){if(e1.name==="TypeError")errors=errors+1;}
try{Number.prototype.toExponential.call("3",2);}catch(e2){if(e2.name==="TypeError")errors=errors+1;}
n===9&&errors===2?0:1;"#;
    assert_eq!(
        code(source),
        0,
        "receiver brand, metadata, call/apply, and intrinsic coexistence"
    );
}

#[test]
fn number_formatters_coexist_with_arraybuffer_and_array_reverse() {
    let source = r#"function significant(x){return x.toPrecision(3);}
var buffer=new ArrayBuffer(8);
var reversed=[1,2].reverse();
var n=0;
if(buffer.byteLength!==8)n=1;
else if((255).toString(16)!=="ff")n=2;
else if((1.25).toFixed(2)!=="1.25")n=3;
else if((1.25).toExponential(1)!=="1.3e+0")n=4;
else if((1.25).toPrecision(3)!=="1.25")n=5;
else if(significant(1.25)!=="1.25")n=6;
else if(reversed[0]!==2||reversed[1]!==1)n=7;
n;"#;
    assert_eq!(
        code(source),
        0,
        "ArrayBuffer, Number formatters, and Array#reverse retain distinct dispatch codes"
    );
}

#[test]
fn number_to_exponential_remains_absent_when_unreferenced() {
    assert_eq!(
        code("('toExponential' in Number.prototype)?1:0;"),
        0,
        "unused formatter leaves no Number-prototype row"
    );
}

#[test]
fn number_to_exponential_function_body_gate_handles_named_and_computed_access() {
    let source = r#"function named(x){return x.toExponential(1);}
function computed(x){return x["toExponential"](2);}
var n=0;
if(named(1)!=="1.0e+0")n=1;
else if(computed(1)!=="1.00e+0")n=2;
n;"#;
    assert_eq!(
        code(source),
        0,
        "body member references select the formatter"
    );
}

#[test]
fn number_to_fixed_receiver_autoboxing_and_metadata() {
    let source = r#"var n=0;
if(typeof (3).toFixed==="function")n=n+1;
if((3).toFixed(2)==="3.00")n=n+1;
if(Number.prototype.toFixed.call(3,2)==="3.00")n=n+1;
if(Number.prototype.toFixed.apply(3,[2])==="3.00")n=n+1;
if(new ArrayBuffer(8).byteLength===8&&(1).toFixed(2)==="1.00")n=n+1;
if(new ArrayBuffer(8).byteLength===8&&(255).toString(16)==="ff")n=n+1;
if(Number.prototype.toFixed===Number.prototype.toFixed)n=n+1;
if(Number.prototype.toFixed.length===1)n=n+1;
if(Number.prototype.toFixed.name==="toFixed")n=n+1;
if(Number.prototype.hasOwnProperty("toFixed"))n=n+1;
var errors=0;
try{Number.prototype.toFixed.call({},2);}catch(err1){if(err1.name==="TypeError")errors=errors+1;}
try{Number.prototype.toFixed.call("3",2);}catch(err2){if(err2.name==="TypeError")errors=errors+1;}
try{Number.prototype.toFixed.call({},-1);}catch(err3){if(err3.name==="TypeError")errors=errors+1;}
n===10&&errors===3?0:1;"#;
    assert_eq!(
        code(source),
        0,
        "receiver brand, method identity and metadata"
    );
}

/// Expected strings in this group were checked against pinned Micro 6d4d7eb6.
#[test]
fn number_to_precision_matches_fixed_micro_midpoint_values() {
    let source = r#"var n=0;
if((1.25).toPrecision(2)!=="1.3")n=1;
else if((-1.25).toPrecision(2)!=="-1.3")n=2;
else if((2.55).toPrecision(2)!=="2.5")n=3;
n;"#;
    assert_eq!(
        code(source),
        0,
        "positive and negative half-away rounding matches Micro"
    );
}

#[test]
fn number_to_precision_carries_into_a_new_exponent() {
    assert_eq!(
        code("(1.999).toPrecision(3)===\"2.00\"?0:1;"),
        0,
        "rounding a run of nines increments the decimal exponent"
    );
}

#[test]
fn number_to_precision_formats_multiple_significant_digits() {
    assert_eq!(
        code("(123.456).toPrecision(5)===\"123.46\"?0:1;"),
        0,
        "rounding retains the requested significant-digit count"
    );
}

#[test]
fn number_to_precision_uses_fixed_lower_exponent_cutover() {
    assert_eq!(
        code("(0.000001).toPrecision(1)===\"0.000001\"?0:1;"),
        0,
        "exponent -6 remains fixed notation"
    );
}

#[test]
fn number_to_precision_matches_fixed_micro_exponential_and_special_values() {
    let source = r#"var n=0;
if((0.0000001).toPrecision(1)!=="1e-7")n=1;
else if((1e20).toPrecision(1)!=="1e+20")n=2;
else if((1e21).toPrecision(1)!=="1e+21")n=3;
else if((-0).toPrecision(3)!=="0.00")n=4;
else if((0/0).toPrecision(3)!=="NaN")n=5;
else if((1/0).toPrecision(3)!=="Infinity")n=6;
else if((-1/0).toPrecision(3)!=="-Infinity")n=7;
n;"#;
    assert_eq!(
        code(source),
        0,
        "scientific cutover and special values follow fixed Micro"
    );
}

#[test]
fn number_to_precision_formats_smallest_subnormal() {
    assert_eq!(
        code("(5e-324).toPrecision(1)===\"5e-324\"?0:1;"),
        0,
        "smallest subnormal uses the fixed-Micro significant digit"
    );
}

#[test]
fn number_to_precision_pads_to_one_hundred_digits() {
    assert_eq!(
        code("(1).toPrecision(100).length===101?0:1;"),
        0,
        "precision 100 emits one digit and 99 fractional zeroes"
    );
}

#[test]
fn number_to_precision_defaults_truncates_and_checks_range() {
    let source = r#"var n=0;
if((5).toPrecision()==="5")n=n+1;
if((5).toPrecision(undefined)==="5")n=n+1;
if((1).toPrecision("2.9")==="1.0")n=n+1;
if((12.3).toPrecision(3.9)==="12.3")n=n+1;
if((1).toPrecision(true)==="1")n=n+1;
if((1/0).toPrecision(0)==="Infinity")n=n+1;
if((0/0).toPrecision(101)==="NaN")n=n+1;
var errors=0;
try{(1).toPrecision(0);}catch(err1){if(err1.name==="RangeError"&&err1.message==="invalid number of digits")errors=errors+1;}
try{(1).toPrecision(101);}catch(err2){if(err2.name==="RangeError"&&err2.message==="invalid number of digits")errors=errors+1;}
try{(1).toPrecision(-1);}catch(err3){if(err3.name==="RangeError"&&err3.message==="invalid number of digits")errors=errors+1;}
try{(1).toPrecision(1/0);}catch(err4){if(err4.name==="RangeError"&&err4.message==="invalid number of digits")errors=errors+1;}
try{(1).toPrecision(0/0);}catch(err5){if(err5.name==="RangeError"&&err5.message==="invalid number of digits")errors=errors+1;}
n===7&&errors===5?0:1;"#;
    assert_eq!(
        code(source),
        0,
        "ToInteger, defaulting, and precision range"
    );
}

#[test]
fn number_to_precision_call_forwards_its_argument() {
    let source = r#"var n=0;
if((3).toPrecision(2)==="3.0")n=n+1;
if(Number.prototype.toPrecision.call(3,2)==="3.0")n=n+1;
n===2?0:1;"#;
    assert_eq!(
        code(source),
        0,
        "Number.prototype.toPrecision.call forwards its precision"
    );
}

#[test]
fn number_to_precision_apply_forwards_its_argument() {
    let source = r#"var n=0;
if((3).toPrecision(2)==="3.0")n=n+1;
if(Number.prototype.toPrecision.apply(3,[2])==="3.0")n=n+1;
n===2?0:1;"#;
    assert_eq!(
        code(source),
        0,
        "Number.prototype.toPrecision.apply forwards its argument array"
    );
}

#[test]
fn number_to_precision_function_metadata_and_enumerability() {
    let source = r#"var n=0;
if(Number.prototype.toPrecision.length===1)n=n+1;
if(Number.prototype.toPrecision.name==="toPrecision")n=n+1;
if(Number.prototype.hasOwnProperty("toPrecision"))n=n+1;
if(Object.keys(Number.prototype).join("|").indexOf("toPrecision")>=0)n=n+1;
n===4?0:1;"#;
    assert_eq!(
        code(source),
        0,
        "function metadata and enumerable Number-prototype descriptor"
    );
}

#[test]
fn number_to_precision_primitive_receiver_throws_type_error() {
    let source = r#"var errors=0;
try{Number.prototype.toPrecision.call({},2);}catch(err1){if(err1.name==="TypeError")errors=errors+1;}
try{Number.prototype.toPrecision.call("3",2);}catch(err2){if(err2.name==="TypeError")errors=errors+1;}
try{Number.prototype.toPrecision.call({},0);}catch(err3){if(err3.name==="TypeError")errors=errors+1;}
errors===3?0:1;"#;
    assert_eq!(
        code(source),
        0,
        "only primitive Number receivers pass the brand check"
    );
}

#[test]
fn number_to_precision_remains_absent_when_unreferenced() {
    assert_eq!(
        code("('toPrecision' in Number.prototype)?1:0;"),
        0,
        "unused significant-digit formatter leaves no Number-prototype row"
    );
}

#[test]
fn number_to_precision_coexists_with_array_reverse() {
    let source = r#"var r=[1,2].reverse();
var ok=r[0]===2&&r[1]===1;
ok&&(1).toPrecision(2)==="1.0"&&(1.2345).toPrecision(2)==="1.2"?0:1;"#;
    assert_eq!(
        code(source),
        0,
        "toPrecision code stays clear of Array.prototype.reverse"
    );
}

/// The bounded part of 15.7.4.2 refuses digit conversion it cannot compute
/// exactly. Those shapes are outside the admitted domain and keep the older
/// TypeError, which is also why they are listed apart from the radix rule.
#[test]
fn number_to_string_unimplemented_formatting_stays_type_error() {
    let source = "var n=0;\
try{(0.1).toString(16);}catch(e){if(e.name===\"TypeError\")n=n+1;}\
try{(5.5).toString(2);}catch(e){if(e.name===\"TypeError\")n=n+1;}\
try{(1e21).toString(16);}catch(e){if(e.name===\"TypeError\")n=n+1;}\
n;";
    assert_eq!(code(source), 3, "out-of-domain formatting keeps TypeError");
}

/// `new Number(...)` / `new String(...)` are upstream runtime TypeError
/// forms, not frontend refusals. The pinned engine allocates no wrapper
/// object; it throws a catchable TypeError, and this slice keeps only the
/// name (`TypeError`), not the exact message text.
#[test]
fn number_and_string_construction_runtime_type_error() {
    for source in [
        "var c=0;try{new Number(1);}catch(e){if(e.name===",
        "var c=0;try{new String(\"x\");}catch(e){if(e.name===",
    ] {
        let script = format!("{} \"TypeError\")c=1;}}c;", source);
        assert_eq!(
            code(&script),
            1,
            "construction must throw TypeError: {script}"
        );
        eprintln!("NUMBER_PROTO_CTOR source={script:?} runtime=TypeError");
    }
}
