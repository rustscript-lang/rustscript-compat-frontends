//! Phase A: inspect the private header of the actual guest-caught Error,
//! while the guest still reads and formats the legacy public message.
use pd_vm_compat_frontends::JAVASCRIPT_ES5_PLUGIN;
use vm::{BuiltinFunction as B, Expr as E, SourcePlugin, Stmt as S, TypeSchema as T, Value};

#[derive(Clone, Copy)]
enum Pair {
    OwnRow(i64),
    EmptyString,
    Absent,
}

struct Observer(Pair);
static ROW_ZERO: Observer = Observer(Pair::OwnRow(0));
static ROW_ONE: Observer = Observer(Pair::OwnRow(1));
static EMPTY_STRING: Observer = Observer(Pair::EmptyString);
static ABSENT: Observer = Observer(Pair::Absent);
const ID: &str = "javascript-es5-error-message-pair-observer";

fn call(index: u16, args: Vec<E>) -> E {
    E::Call(index, vec![], args, None, None)
}

fn field(index: u16, name: &str) -> E {
    call(
        B::Get.call_index(),
        vec![E::Borrow(Box::new(E::Var(index))), E::String(name.into())],
    )
}

fn eq(a: E, b: E) -> E {
    E::Eq(Box::new(a), Box::new(b))
}

// Collapse the checks into one raw Int result, retaining the first failing
// check and avoiding a checked lookup on an absent pair.
fn check(condition: E, failure: i64, next: E) -> E {
    E::IfElse {
        condition: Box::new(condition),
        then_expr: Box::new(next),
        else_expr: Box::new(E::Int(failure)),
    }
}

fn bind(ir: &mut vm::FrontendIr, expr: E) -> u16 {
    let index = u16::try_from(ir.locals).expect("observer local");
    ir.locals += 1;
    ir.stmts.push(S::Let {
        index,
        declared_schema: Some(T::Int),
        expr,
        line: 1,
    });
    index
}

impl SourcePlugin for Observer {
    fn descriptor(&self) -> vm::SourceFrontendDescriptor {
        let mut descriptor = JAVASCRIPT_ES5_PLUGIN.descriptor();
        descriptor.id = vm::FrontendId::new(ID);
        descriptor
    }

    fn parse_source(
        &self,
        source: &str,
        context: &vm::SourceFrontendContext<'_>,
    ) -> Result<vm::FrontendIr, vm::ParseError> {
        let mut ir = JAVASCRIPT_ES5_PLUGIN.parse_source(source, context)?;
        let helper = |name| {
            ir.functions
                .iter()
                .find(|f| f.name == name)
                .expect(name)
                .index
        };
        let checked = helper("__compat_es5_checked_base");
        let read = helper("__compat_ref_read");
        let decode = helper("__compat_es5_decode_int");
        let decode_generation = helper("__compat_es5_decode_u32");
        let make = helper("__compat_ref_make");
        let carrier = ir
            .stmts
            .iter()
            .find_map(|s| match s {
                S::Let {
                    index,
                    expr: E::Call(target, ..),
                    ..
                } if *target == make => Some(*index),
                _ => None,
            })
            .expect("realm carrier");
        let binding = |name| {
            ir.local_bindings
                .iter()
                .find(|(n, _)| n == name)
                .expect(name)
                .1
        };
        let caught = binding("caught");
        let visible = binding("visible");
        let base_of = |slot, generation| call(checked, vec![E::Var(carrier), slot, generation]);
        let cell = |base, offset, decoder| {
            let address = E::Add(Box::new(base), Box::new(E::Int(offset)));
            let raw = call(read, vec![E::Var(carrier), address]);
            call(
                decoder,
                vec![E::Div(Box::new(raw), Box::new(E::Float(1.0)))],
            )
        };
        let base = bind(
            &mut ir,
            base_of(field(caught, "ref_slot"), field(caught, "generation")),
        );
        let at = |offset| cell(E::Var(base), offset, decode);
        // Error header: kind, generation, flags/count, prototype pair, message pair.
        let slot = bind(&mut ir, at(5));
        let generation = bind(&mut ir, cell(E::Var(base), 6, decode_generation));
        let string_cell = |offset| cell(base_of(E::Var(slot), E::Var(generation)), offset, decode);
        let check_pair = match self.0 {
            Pair::Absent => check(
                eq(E::Var(slot), E::Int(0)),
                3,
                check(eq(E::Var(generation), E::Int(0)), 3, E::Int(0)),
            ),
            expected => {
                let content = match expected {
                    Pair::OwnRow(row) => {
                        // The public read was checked against the expected text in
                        // guest code. Prove it, the actual legacy row payload, and
                        // the private edge all name the very same checked String.
                        let row = 7 + row * 7;
                        check(
                            eq(at(row + 2), E::Int(4 * 16 + 5)),
                            5,
                            check(
                                eq(at(row + 5), E::Var(slot)),
                                6,
                                check(
                                    eq(
                                        cell(E::Var(base), row + 6, decode_generation),
                                        E::Var(generation),
                                    ),
                                    6,
                                    check(
                                        eq(field(visible, "ref_slot"), E::Var(slot)),
                                        7,
                                        check(
                                            eq(field(visible, "generation"), E::Var(generation)),
                                            7,
                                            E::Int(0),
                                        ),
                                    ),
                                ),
                            ),
                        )
                    }
                    Pair::EmptyString => check(eq(string_cell(2), E::Int(0)), 8, E::Int(0)),
                    Pair::Absent => unreachable!(),
                };
                check(
                    E::Lt(Box::new(E::Int(0)), Box::new(E::Var(generation))),
                    3,
                    check(eq(string_cell(0), E::Int(2)), 4, content),
                )
            }
        };
        let flags = E::Mod(Box::new(at(2)), Box::new(E::Int(8)));
        ir.stmts.push(S::Expr {
            expr: check(
                eq(at(0), E::Int(3)),
                1,
                check(eq(flags, E::Int(7)), 2, check_pair),
            ),
            line: 1,
        });
        Ok(ir)
    }
}

fn caught_pair(
    setup: &str,
    operation: &str,
    name: &str,
    message: &str,
    shape: &str,
    observer: &'static Observer,
) {
    use pd_vm_compat_frontends::runtime::{array, cli, scalar_error, scalar_math};
    let source = format!(
        r#"
        {setup}
        var caught;
        try {{ {operation} }} catch (e) {{ caught = e; }}
        if (caught === undefined) throw 'no catch';
        if (caught.name !== '{name}') throw 'wrong name';
        var visible = caught.message;
        if (visible !== '{message}') throw 'wrong public message';
        {shape}
        caught;
    "#
    );
    std::thread::Builder::new().stack_size(33_554_432).spawn(move || {
        let catalog = cli::reference_array_cli_effective_catalog();
        let options = vm::CompileSourceFileOptions::new()
            .with_source_plugin(observer)
            .with_host_api_catalog(catalog.clone());
        let compiled = vm::compile_source_with_flavor_and_options_with_capture_certification(
            &source, vm::SourceFlavor::Plugin(vm::FrontendId::new(ID)), options,
        ).unwrap_or_else(|error| panic!("guest compilation: {error:?}\n{source}"));
        let mut machine = compiled.into_vm().expect("certified interpreter VM");
        let mut registry = vm::HostFunctionRegistry::new();
        for module in [array::typescript_array_host_module(), array::typescript_owned_array_host_module(),
            array::typescript_array_snapshot_host_module(), scalar_math::typescript_scalar_math_host_module(),
            scalar_error::typescript_error_host_module()] {
            module.install_from_catalog(&mut registry, &catalog).expect("production adapter");
        }
        for builtin in ["math::floor", "math::sqrt", "math::round", "math::powf", "math::is_nan", "math::is_finite"] {
            registry.allow_builtin(builtin).expect("production builtin");
        }
        registry.bind_vm_cached(&mut machine).expect("production registry");
        array::initialize_typescript_owned_arrays(&mut machine, array::OwnedArrayLimits::default()).expect("owned arrays");
        machine.set_jit_config(vm::JitConfig { enabled: false, ..*machine.jit_config() });
        machine.set_fuel(40_000_000);
        let status = machine.run();
        assert!(matches!(status, Ok(vm::VmStatus::Halted)), "{status:?} {:?}\n{source}", machine.stack());
        assert_eq!(machine.aot_exec_count(), 0);
        assert_eq!(machine.jit_native_exec_count(), 0);
        assert_eq!(machine.stack().last(), Some(&Value::Int(0)),
            "{source}\nobserver: 1=kind 2=brand 3=presence 4=String kind 5=row attributes 6=row pair 7=public identity 8=empty content");
    }).unwrap().join().unwrap();
}

const OWN: &str = "if (!caught.hasOwnProperty('message')) throw 'missing own message';";
const INHERITED: &str = "if (caught.hasOwnProperty('message')) throw 'unexpected own message';";

macro_rules! cases {
    ($($test:ident: $setup:literal, $operation:literal, $name:literal, $message:literal, $shape:expr, $observer:expr;)*) => {$ (
        #[test]
        fn $test() {
            caught_pair($setup, $operation, $name, $message, $shape, $observer);
        }
    )*};
}

cases! {
    arguments_subscript: "function f(){ arguments[5]=9; }", "f(1);", "TypeError", "invalid array subscript", OWN, &ROW_ZERO;
    arguments_length: "function f(){ arguments.length=-1; }", "f(5,6);", "TypeError", "invalid array length", OWN, &ROW_ZERO;
    array_negative_length: "", "new Array(-1);", "RangeError", "invalid array length", OWN, &ROW_ZERO;
    array_above_maximum_length: "", "new Array(1073741824);", "RangeError", "invalid array length", OWN, &ROW_ZERO;
    array_buffer_range: "", "new ArrayBuffer(-1);", "RangeError", "invalid array index", OWN, &ROW_ZERO;
    array_buffer_call: "", "ArrayBuffer(1);", "TypeError", "must be called with new", OWN, &ROW_ZERO;
    array_buffer_receiver: "var id=function(x){return x;};", "id(ArrayBuffer.prototype).byteLength;", "TypeError", "expected an ArrayBuffer", OWN, &ROW_ZERO;
    typed_array_range: "var b = new ArrayBuffer(4);", "new Uint8Array(b, 3, 2);", "RangeError", "invalid length", OWN, &ROW_ZERO;
    typed_array_type: "", "new Float64Array({byteLength: 16});", "TypeError", "unsupported object class", OWN, &ROW_ZERO;
    typed_array_subscript: "var v = new Uint8Array(new ArrayBuffer(1));", "v[1] = 3;", "TypeError", "invalid array subscript", OWN, &ROW_ZERO;
    typed_array_missing_setter: "var v = new Uint8Array(new ArrayBuffer(1));", "v.buffer = null;", "TypeError", "not a function", OWN, &ROW_ZERO;
    radix: "", "(5).toString(1);", "RangeError", "radix must be between 2 and 36", OWN, &ROW_ZERO;
    sort_comparator: "var a=[];", "a.sort(null);", "TypeError", "not a function", OWN, &ROW_ZERO;
    callback_not_callable: "", "[1].map(1);", "TypeError", "not a function", OWN, &ROW_ZERO;
    callback_empty_reduce: "var cb=function(){throw 42;};", "[].reduce(cb);", "TypeError", "empty array", OWN, &ROW_ZERO;
    callback_mutates_length: "var id=function(x){return x;}; var a=id([4,5]); var count={owner:a,valueOf:function(){'use strict';this.owner.push(6);return 1;}};", "a.splice(0,count,9);", "TypeError", "array length was modified", OWN, &ROW_ZERO;
    json_bad_number: "", "JSON.parse('1e+');", "SyntaxError", "invalid number literal", concat!("if (!caught.hasOwnProperty('name')) throw 'missing own name'; if (Object.getPrototypeOf(caught) !== Object.getPrototypeOf(TypeError.prototype)) throw 'wrong prototype'; ", "if (!caught.hasOwnProperty('message')) throw 'missing own message';"), &ROW_ONE;
    json_bad_token: "", "JSON.parse('nul');", "SyntaxError", "unexpected character", "if (!caught.hasOwnProperty('name') || !caught.hasOwnProperty('message')) throw 'missing own row';", &ROW_ONE;
    constructed_error: "var original = new Error(\"boom\");", "throw original;", "Error", "boom", "if (caught !== original) throw 'wrong identity'; if (Object.getPrototypeOf(caught) !== Object.getPrototypeOf(TypeError.prototype)) throw 'wrong prototype'; if (!caught.hasOwnProperty('message')) throw 'missing own message'; if (caught.toString() !== 'Error: boom') throw 'wrong formatting';", &ROW_ZERO;
    empty_type_error: "", "throw new TypeError();", "TypeError", "", "if (Object.getPrototypeOf(caught) !== TypeError.prototype) throw 'wrong prototype';", &EMPTY_STRING;
    empty_range_error: "", "throw new RangeError();", "RangeError", "", "if (Object.getPrototypeOf(caught) !== RangeError.prototype) throw 'wrong prototype';", &EMPTY_STRING;
    empty_optional_error: "", "throw new EvalError();", "EvalError", "", INHERITED, &ABSENT;
    empty_uri_adapter_error: "", "decodeURIComponent('%');", "URIError", "", INHERITED, &ABSENT;
}
