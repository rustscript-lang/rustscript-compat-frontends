//! EvalError / ReferenceError direct single-String message slice.

use pd_vm_compat_frontends::{
    JAVASCRIPT_ES5_PLUGIN, javascript_es5_flavor,
    runtime::{array, scalar_error, scalar_math},
};
use vm::SourcePlugin;

const EVAL_HELPER: &str = "__compat_es5_eval_error_one";
const REFERENCE_HELPER: &str = "__compat_es5_reference_error_one";
const CONSTRUCT_HELPER: &str = "__compat_es5_construct";

fn helper(class: &str) -> &'static str {
    match class {
        "EvalError" => EVAL_HELPER,
        "ReferenceError" => REFERENCE_HELPER,
        _ => panic!("unexpected class {class}"),
    }
}

fn parse(source: &str, catalog: &vm::HostApiCatalog) -> Result<vm::FrontendIr, vm::ParseError> {
    JAVASCRIPT_ES5_PLUGIN.parse_source(
        source,
        &vm::SourceFrontendContext {
            source_id: 0,
            original_path: None,
            phase: vm::ParsePhase::Standalone,
            host_api_catalog: Some(catalog),
            imports: &[],
        },
    )
}

fn install(catalog: &std::sync::Arc<vm::HostApiCatalog>, machine: &mut vm::Vm) {
    let mut registry = vm::HostFunctionRegistry::new();
    let mut modules = vec![
        array::typescript_array_host_module(),
        array::typescript_owned_array_host_module(),
        array::typescript_array_snapshot_host_module(),
        scalar_math::typescript_scalar_math_host_module(),
    ];
    if !catalog
        .functions_named("typescript::throw_error")
        .is_empty()
    {
        modules.push(scalar_error::typescript_error_host_module());
    }
    for module in modules {
        module
            .install_from_catalog(&mut registry, catalog)
            .unwrap();
    }
    registry.bind_vm_cached(machine).unwrap();
    array::initialize_typescript_owned_arrays(machine, Default::default()).unwrap();
}

fn run_with_catalog(source: &str, catalog: &std::sync::Arc<vm::HostApiCatalog>) -> vm::Value {
    let options = vm::CompileSourceFileOptions::new()
        .with_source_plugin(&JAVASCRIPT_ES5_PLUGIN)
        .with_host_api_catalog(catalog.clone());
    let mut machine = vm::compile_source_with_flavor_and_options_with_capture_certification(
        source,
        javascript_es5_flavor(),
        options,
    )
    .unwrap_or_else(|error| panic!("{source}\n{error:?}"))
    .into_vm()
    .unwrap();
    install(catalog, &mut machine);
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(40_000_000);
    let status = machine.run();
    assert!(
        matches!(status, Ok(vm::VmStatus::Halted)),
        "{source}\n{status:?} stack={:?}",
        machine.stack()
    );
    assert_eq!(
        (machine.aot_exec_count(), machine.jit_native_exec_count()),
        (0, 0),
        "{source}"
    );
    machine.stack().last().unwrap().clone()
}

fn run_production(source: &str) -> vm::Value {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    run_with_catalog(source, &catalog)
}

fn guest_flag(source: &str) {
    let value = run_production(source);
    let vm::Value::Map(map) = value else {
        panic!("full box: {value:?}\n{source}");
    };
    assert_eq!(
        map.get(&vm::Value::string("tag")),
        Some(&vm::Value::Int(2)),
        "{source}"
    );
    assert_eq!(
        map.get(&vm::Value::string("flag")),
        Some(&vm::Value::Bool(true)),
        "{source}"
    );
}

fn class_entry(class: &str, entry: &str) -> (String, String) {
    let source = match entry {
        "call" => format!("{class}"),
        "new" => format!("new ({class})"),
        _ => panic!("unexpected entry {entry}"),
    };
    (helper(class).to_owned(), source)
}

fn plain_string_sites_are_admitted(class: &str) {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    for source in [
        format!("{class}('plain');"),
        format!("new ({class})('plain');"),
    ] {
        let ir = parse(&source, &catalog).unwrap_or_else(|error| panic!("{source}\n{error:?}"));
        assert_eq!(
            ir.functions.iter().filter(|f| f.name == helper(class)).count(),
            1,
            "{source}"
        );
    }
}

#[test]
fn eval_error_plain_string_sites_are_admitted() {
    plain_string_sites_are_admitted("EvalError");
}

#[test]
fn reference_error_plain_string_sites_are_admitted() {
    plain_string_sites_are_admitted("ReferenceError");
}

#[test]
fn eval_and_reference_string_entries_preserve_messages() {
    for class in ["EvalError", "ReferenceError"] {
        let source = format!(
            r#"
var e1 = {class}('alpha');
var e2 = new ({class})('beta');
var e3 = {class}('x');
var e4 = new ({class})('x');
var e5 = {class}('');
var e6 = new ({class})('');
var text = '\u96EA\u0000\uD800';
var e7 = {class}(text);
var e8 = new ({class})(text);
var e9 = {class}();
var e10 = new {class}();
var ok = true;
ok = ok && e1.message === 'alpha';
ok = ok && e2.message === 'beta';
ok = ok && e3.message === 'x';
ok = ok && e4.message === 'x';
ok = ok && e5.message === '';
ok = ok && e6.message === '';
ok = ok && e7.message === text;
ok = ok && e8.message === text;
ok = ok && e9.message === '';
ok = ok && e10.message === '';
ok = ok && text.length === 3;
ok = ok && e7.message.length === 3;
ok = ok && e7.message !== '\u96EA\u0000\uD801';
ok;
"#,
            class = class
        );
        guest_flag(&source);
    }
}

#[test]
fn eval_and_reference_public_prototypes_are_distinct() {
    guest_flag(
        r#"
var evalInstance = new (EvalError)('eval-msg');
var referenceInstance = new (ReferenceError)('ref-msg');
var evalProto = Object.getPrototypeOf(evalInstance);
var referenceProto = Object.getPrototypeOf(referenceInstance);
var errorProto = Object.getPrototypeOf(new Error('boom'));
var ok = true;
ok = ok && evalInstance.message === 'eval-msg';
ok = ok && referenceInstance.message === 'ref-msg';
ok = ok && evalProto === EvalError.prototype;
ok = ok && referenceProto === ReferenceError.prototype;
ok = ok && evalProto !== referenceProto;
ok = ok && Object.getPrototypeOf(evalProto) === errorProto;
ok = ok && Object.getPrototypeOf(referenceProto) === errorProto;
ok = ok && !evalInstance.hasOwnProperty('message');
ok = ok && !referenceInstance.hasOwnProperty('message');
ok = ok && !evalInstance.hasOwnProperty('name');
ok = ok && !referenceInstance.hasOwnProperty('name');
ok;
"#,
    );
}

#[test]
fn eval_reference_string_live_function_and_catch_sites() {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    for class in ["EvalError", "ReferenceError"] {
        let target = helper(class);
        let sites = [
            (
                format!(
                    "function make(s){{ return {class}(s); }} var e = make('fn-call'); e.message === 'fn-call';"
                ),
                "fn-call",
            ),
            (
                format!(
                    "function make(s){{ return new ({class})(s); }} var e = make('fn-new'); e.message === 'fn-new';"
                ),
                "fn-new",
            ),
            (
                format!(
                    "var e; try {{ throw 1; }} catch (x) {{ e = {class}('script-catch'); }} e.message === 'script-catch';"
                ),
                "script-catch",
            ),
            (
                format!(
                    "function make(){{ try {{ throw 1; }} catch (x) {{ return new ({class})('fn-catch'); }} }} var e = make(); e.message === 'fn-catch';"
                ),
                "fn-catch",
            ),
        ];
        for (source, _expected) in sites {
            let ir = parse(&source, &catalog).unwrap_or_else(|error| panic!("{source}\n{error:?}"));
            assert_eq!(
                ir.functions.iter().filter(|f| f.name == target).count(),
                1,
                "{source}"
            );
            assert!(
                !ir.functions.iter().any(|f| f.name == CONSTRUCT_HELPER),
                "{source}"
            );
            guest_flag(&source);
        }
    }
}

#[test]
fn eval_reference_string_lexical_controls_keep_old_routes() {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    for class in ["EvalError", "ReferenceError"] {
        let target = helper(class);
        for source in [
            format!("var {class} = function(s){{return s;}}; {class}('shadow');"),
            format!("function f({class}){{return {class}('shadow');}} f(function(s){{return s;}});"),
            format!("try {{ throw function(s){{return s;}}; }} catch ({class}) {{ {class}('shadow'); }}"),
            format!(
                "function f(){{function {class}(s){{return {{value:s}};}} return new {class}('shadow');}} f();"
            ),
            format!("function f(){{return 1; {class}('dead'); new {class}('dead');}} f();"),
            format!("var E = {class}; E('x');"),
            format!("{class}.call(null);"),
        ] {
            let ir = parse(&source, &catalog).unwrap_or_else(|error| panic!("{source}\n{error:?}"));
            assert!(
                !ir.functions.iter().any(|f| f.name == target),
                "{source}"
            );
        }
    }
}

#[test]
fn eval_reference_dynamic_string_is_evaluated_once() {
    for class in ["EvalError", "ReferenceError"] {
        for entry in ["call", "new"] {
            let (_, finalized) = class_entry(class, entry);
            let source = format!(
                r#"
var count = 0;
var e = {entry}((count = count + 1, 'dynamic'));
e.message === 'dynamic' && count === 1;
"#,
                entry = finalized
            );
            guest_flag(&source);
        }
    }
}

#[test]
fn eval_reference_abrupt_actual_keeps_identity() {
    for class in ["EvalError", "ReferenceError"] {
        for entry in ["call", "new"] {
            let (_, finalized) = class_entry(class, entry);
            let source = format!(
                r#"
var seen = 0;
function arg() {{ throw 37; }}
try {{ {entry}(arg()); seen = -1; }} catch (actual) {{ seen = actual; }}
seen === 37;
"#,
                entry = finalized
            );
            guest_flag(&source);
        }
    }
}

#[test]
fn eval_reference_dynamic_non_string_is_guest_type_error() {
    for class in ["EvalError", "ReferenceError"] {
        for entry in ["call", "new"] {
            let (_, finalized) = class_entry(class, entry);
            let source = format!(
                r#"
function pass(x) {{ return x; }}
var input = {{calls: 0, toString: function () {{ "use strict"; this.calls = this.calls + 1; return 'text'; }}, valueOf: function () {{ "use strict"; this.calls = this.calls + 1; return 'value'; }}}};
var caught = false;
try {{ {entry}(pass(input)); }} catch (e2) {{
    if (Object.getPrototypeOf(e2) !== TypeError.prototype) throw 'prototype';
    if (e2.message !== '') throw 'message';
    caught = true;
}}
caught && input.calls === 0;
"#,
                entry = finalized
            );
            guest_flag(&source);
        }
    }
}

#[test]
fn eval_reference_static_non_string_stays_refused() {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    for class in ["EvalError", "ReferenceError"] {
        for source in [
            format!("{class}(42);"),
            format!("new ({class})(null);"),
            format!("{class}({{}});"),
            format!("new ({class})('x', 'y');"),
            format!("{class}(...['x']);"),
            format!("new {class}<string>('x');"),
            format!("function f(){{return {class}(42);}} f();"),
        ] {
            parse(&source, &catalog).expect_err(&source);
        }
    }
}

#[test]
fn eval_reference_literal_new_needs_no_throw_adapter() {
    let catalog = pd_vm_compat_frontends::reference_array_effective_catalog();
    assert!(
        catalog
            .functions_named("typescript::throw_error")
            .is_empty()
    );
    for class in ["EvalError", "ReferenceError"] {
        let target = helper(class);
        let source = format!("var e = new ({class})((('literal'))); e;");
        let ir = parse(&source, &catalog).unwrap_or_else(|error| panic!("{source}\n{error:?}"));
        assert_eq!(
            ir.functions.iter().filter(|f| f.name == target).count(),
            1,
            "{source}"
        );
        let value = run_with_catalog(&source, &catalog);
        let vm::Value::Map(map) = value else {
            panic!("expected boxed instance: {value:?}");
        };
        assert_eq!(
            map.get(&vm::Value::string("tag")),
            Some(&vm::Value::Int(5)),
            "{source}"
        );
    }
}

#[derive(Clone, Debug)]
struct GuardFrame {
    slot: Option<u16>,
    then_len: usize,
    else_len: usize,
    then_single_assign: bool,
    order: usize,
}

#[derive(Clone, Debug)]
struct NegFound {
    order: usize,
    projection_slot: Option<u16>,
    guards: Vec<GuardFrame>,
}

#[derive(Default)]
struct NegScan {
    order: usize,
    in_err: bool,
    guards: Vec<GuardFrame>,
    negs: Vec<NegFound>,
    normal_inits: Vec<(usize, u16)>,
    err_clears: Vec<(usize, u16)>,
    result_matches: Vec<usize>,
}

fn scan_stmts(statements: &[vm::Stmt], scan: &mut NegScan) {
    for statement in statements {
        scan_stmt(statement, scan);
    }
}

fn scan_stmt(statement: &vm::Stmt, scan: &mut NegScan) {
    use vm::Stmt as S;
    scan.order += 1;
    match statement {
        S::Let { index, expr, .. } => {
            if matches!(expr, vm::Expr::Bool(true)) {
                scan.normal_inits.push((scan.order, *index));
            }
            scan_expr(expr, scan);
        }
        S::Assign { index, expr, .. } => {
            if scan.in_err && matches!(expr, vm::Expr::Bool(false)) {
                scan.err_clears.push((scan.order, *index));
            }
            scan_expr(expr, scan);
        }
        S::Expr { expr, .. } => scan_expr(expr, scan),
        S::IfElse {
            condition,
            then_branch,
            else_branch,
            ..
        } => {
            scan_expr(condition, scan);
            let frame = GuardFrame {
                slot: match condition {
                    vm::Expr::Var(slot) => Some(*slot),
                    _ => None,
                },
                then_len: then_branch.len(),
                else_len: else_branch.len(),
                then_single_assign: then_branch.len() == 1
                    && matches!(&then_branch[0], S::Assign { .. }),
                order: scan.order,
            };
            scan.guards.push(frame.clone());
            scan_stmts(then_branch, scan);
            scan.guards.pop();
            scan.guards.push(frame);
            scan_stmts(else_branch, scan);
            scan.guards.pop();
        }
        S::While { condition, body, .. } => {
            scan_expr(condition, scan);
            scan_stmts(body, scan);
        }
        S::For {
            init,
            condition,
            post,
            body,
            ..
        } => {
            scan_stmt(init, scan);
            scan_expr(condition, scan);
            scan_stmt(post, scan);
            scan_stmts(body, scan);
        }
        S::ClosureLet { closure, .. } => scan_expr(&closure.body, scan),
        S::Noop { .. }
        | S::FuncDecl { .. }
        | S::Break { .. }
        | S::Continue { .. }
        | S::Drop { .. } => {}
    }
}

fn scan_expr(expr: &vm::Expr, scan: &mut NegScan) {
    use vm::Expr as E;
    scan.order += 1;
    match expr {
        E::Neg(inner) => {
            let projection_slot = match inner.as_ref() {
                E::Call(_, _, args, _, _) if args.len() == 2 => match (&args[0], &args[1]) {
                    (E::Var(slot), E::String(key)) if key == "number" => Some(*slot),
                    _ => None,
                },
                _ => None,
            };
            scan.negs.push(NegFound {
                order: scan.order,
                projection_slot,
                guards: scan.guards.clone(),
            });
            scan_expr(inner, scan);
        }
        E::Add(a, b)
        | E::Sub(a, b)
        | E::Mul(a, b)
        | E::Div(a, b)
        | E::Mod(a, b)
        | E::Eq(a, b)
        | E::Lt(a, b)
        | E::Gt(a, b)
        | E::And(a, b)
        | E::Or(a, b) => {
            scan_expr(a, scan);
            scan_expr(b, scan);
        }
        E::Not(a) | E::ToOwned(a) | E::Borrow(a) | E::BorrowMut(a) => scan_expr(a, scan),
        E::Call(_, _, args, _, _) | E::LocalCall(_, _, args, _) | E::ModuleCall(_, _, args, _) => {
            for arg in args {
                scan_expr(arg, scan);
            }
        }
        E::IfElse {
            condition,
            then_expr,
            else_expr,
        } => {
            scan_expr(condition, scan);
            scan_expr(then_expr, scan);
            scan_expr(else_expr, scan);
        }
        E::Block { stmts, expr } => {
            scan_stmts(stmts, scan);
            scan_expr(expr, scan);
        }
        E::ResultConstruct { payload, .. } => scan_expr(payload, scan),
        E::ResultQuery { value, .. } | E::ResultTry { value, .. } | E::ResultConvert { value, .. } => {
            scan_expr(value, scan)
        }
        E::ResultMatch {
            value,
            ok_expr,
            err_expr,
            ..
        } => {
            scan.result_matches.push(scan.order);
            scan_expr(value, scan);
            let saved = scan.in_err;
            scan.in_err = false;
            scan_expr(ok_expr, scan);
            scan.in_err = saved;
            let saved = scan.in_err;
            scan.in_err = true;
            scan_expr(err_expr, scan);
            scan.in_err = saved;
        }
        E::OptionalGet { container, key, .. } => {
            scan_expr(container, scan);
            scan_expr(key, scan);
        }
        E::OptionUnwrapOr { value, fallback, .. } => {
            scan_expr(value, scan);
            scan_expr(fallback, scan);
        }
        E::Match {
            value,
            arms,
            default,
            ..
        } => {
            scan_expr(value, scan);
            for (_, arm) in arms {
                scan_expr(arm, scan);
            }
            scan_expr(default, scan);
        }
        E::Closure(closure) => scan_expr(&closure.body, scan),
        E::ClosureCall(closure, args) => {
            scan_expr(&closure.body, scan);
            for arg in args {
                scan_expr(arg, scan);
            }
        }
        E::ResultMethod {
            receiver, argument, ..
        }
        | E::OptionMethod {
            receiver, argument, ..
        } => {
            scan_expr(receiver, scan);
            scan_expr(argument, scan);
        }
        E::OptionConstruct { payload, .. } => {
            if let Some(payload) = payload {
                scan_expr(payload, scan);
            }
        }
        E::OptionMatch {
            value,
            some_expr,
            none_expr,
            ..
        } => {
            scan_expr(value, scan);
            scan_expr(some_expr, scan);
            scan_expr(none_expr, scan);
        }
        _ => {}
    }
}

fn neg_scan(body: &vm::compiler::ir::FunctionImpl) -> NegScan {
    let mut scan = NegScan::default();
    scan_stmts(&body.body_stmts, &mut scan);
    scan_expr(&body.body_expr, &mut scan);
    scan
}

/// The source function is emitted as one private guest wrapper. Parsing a
/// single-function source keeps that wrapper unambiguous without naming any
/// generated helper index.
fn guest_impl(ir: &vm::FrontendIr) -> &vm::compiler::ir::FunctionImpl {
    let matching: Vec<_> = ir
        .functions
        .iter()
        .filter(|function| {
            ir.function_impls.contains_key(&function.index)
                && function.args == ["carrier", "env", "this_value", "args", "mode"]
        })
        .collect();
    assert_eq!(
        matching.len(),
        1,
        "expected exactly one guest function body, found declarations {:?}",
        ir.functions
            .iter()
            .map(|function| function.name.as_str())
            .collect::<Vec<_>>()
    );
    &ir.function_impls[&matching[0].index]
}

fn projected_negs<'a>(scan: &'a NegScan) -> Vec<&'a NegFound> {
    scan.negs
        .iter()
        .filter(|neg| neg.projection_slot.is_some())
        .collect()
}

fn assert_dynamic_neg_guarded(ir: &vm::FrontendIr, class: &str) {
    let body = guest_impl(ir);
    let scan = neg_scan(body);
    let projected = projected_negs(&scan);
    assert_eq!(
        projected.len(),
        1,
        "{class}: exactly one number projection Neg in the guest body"
    );
    let neg = projected[0];
    let guard = neg
        .guards
        .iter()
        .rev()
        .find(|frame| frame.else_len == 0)
        .unwrap_or_else(|| panic!("{class}: Neg is not inside a pending-normal true branch"));
    assert!(
        guard.then_single_assign,
        "{class}: pending-normal true branch must be the single projected store, then_len={}",
        guard.then_len
    );
    let normal = guard
        .slot
        .unwrap_or_else(|| panic!("{class}: pending-normal branch condition must be a Var"));
    assert!(
        scan.normal_inits
            .iter()
            .any(|(order, slot)| *slot == normal && *order < neg.order),
        "{class}: guard slot {normal} must carry the activation's Bool(true) pending normal"
    );
    assert!(
        scan.err_clears
            .iter()
            .any(|(order, slot)| *slot == normal && *order < guard.order),
        "{class}: the construct Err branch must clear the same pending normal {normal} before the store"
    );
    assert!(
        scan.result_matches.iter().any(|order| *order < guard.order),
        "{class}: the projected store must follow the construct ResultMatch (actual and construct evaluation)"
    );
}

fn assert_literal_neg_keeps_fast_path(ir: &vm::FrontendIr, class: &str) {
    let body = guest_impl(ir);
    let scan = neg_scan(body);
    let projected = projected_negs(&scan);
    assert_eq!(
        projected.len(),
        1,
        "{class}: exactly one number projection Neg in the guest body"
    );
    let neg = projected[0];
    let unary_guards = neg
        .guards
        .iter()
        .filter(|frame| {
            frame.else_len == 0 && frame.then_single_assign && frame.slot.is_some()
        })
        .count();
    assert_eq!(
        unary_guards, 0,
        "{class}: a proven-literal construct must keep the original Number fast path"
    );
}

fn boxed_number(value: &vm::Value, source: &str) -> f64 {
    let vm::Value::Map(map) = value else {
        panic!("expected a boxed Number: {value:?}\n{source}");
    };
    assert_eq!(
        map.get(&vm::Value::string("tag")),
        Some(&vm::Value::Int(3)),
        "{source}"
    );
    match map.get(&vm::Value::string("number")) {
        Some(vm::Value::Float(number)) => *number,
        other => panic!("unexpected Number payload {other:?}\n{source}"),
    }
}

fn neg_dynamic_source(class: &str) -> String {
    format!(
        "function evalNeg{class}(s){{ var a = s; var n = 7; var suffix = 0; var after = 0; try {{ n = -(new ({class})(a), suffix = 1, 1); }} catch (e) {{ }} after = 1; return n; }} evalNeg{class}('ok');",
        class = class
    )
}

#[test]
fn eval_reference_neg_dynamic_construct_is_guarded() {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    for class in ["EvalError", "ReferenceError"] {
        let source = neg_dynamic_source(class);
        let ir = parse(&source, &catalog).unwrap_or_else(|error| panic!("{source}\n{error:?}"));
        assert_dynamic_neg_guarded(&ir, class);
        eprintln!(
            "NEG296_GUARDED class={class} target={} present={}",
            helper(class),
            ir.functions.iter().any(|function| function.name == helper(class))
        );
    }
}

#[test]
fn eval_reference_neg_dynamic_construct_runtime() {
    for class in ["EvalError", "ReferenceError"] {
        let string_source = format!(
            "function evalNeg{class}(s){{ var a = s; var n = 7; var suffix = 0; var after = 0; try {{ n = -(new ({class})(a), suffix = 1, 1); }} catch (e) {{ }} after = 1; return n === -1 && suffix === 1 && after === 1; }} evalNeg{class}('ok');",
            class = class
        );
        guest_flag(&string_source);
        eprintln!("NEG296_STRING class={class} n=-1 suffix=1 after=1");

        let non_string_source = format!(
            "function evalNeg{class}(s){{ var a = s; var n = 7; var suffix = 0; var after = 0; var ok = false; try {{ n = -(new ({class})(a), suffix = 1, 1); }} catch (e) {{ if (Object.getPrototypeOf(e) !== TypeError.prototype) throw 'prototype'; if (e.message !== '') throw 'message'; ok = true; }} after = 1; return n === 7 && suffix === 0 && after === 1 && ok; }} evalNeg{class}(42);",
            class = class
        );
        guest_flag(&non_string_source);
        eprintln!(
            "NEG296_NON_STRING class={class} n=7 suffix=0 after=1 TypeError_empty_message=true"
        );
    }
}

#[test]
fn eval_reference_neg_literal_control_keeps_fast_path() {
    let catalog = pd_vm_compat_frontends::reference_array_effective_catalog();
    assert!(
        catalog
            .functions_named("typescript::throw_error")
            .is_empty()
    );
    // Definition only: the script owns no top-level call, so it needs no
    // uncaught throw channel and the reference catalog must stay sufficient.
    for class in ["EvalError", "ReferenceError"] {
        let definition = format!(
            "function evalNeg{class}(){{ var n = 7; n = -(new ({class})('literal'), 1); return n; }}",
            class = class
        );
        let ir = parse(&definition, &catalog)
            .unwrap_or_else(|error| panic!("{definition}\n{error:?}"));
        assert_literal_neg_keeps_fast_path(&ir, class);
        eprintln!("NEG296_LITERAL_FAST_PATH class={class} throw_error_absent=true");
    }
    // The same guest body still evaluates -1 when the script calls it.
    let cli = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    for class in ["EvalError", "ReferenceError"] {
        let source = format!(
            "function evalNeg{class}(){{ var n = 7; n = -(new ({class})('literal'), 1); return n; }} evalNeg{class}();",
            class = class
        );
        let value = run_with_catalog(&source, &cli);
        assert_eq!(
            boxed_number(&value, &source).to_bits(),
            (-1.0_f64).to_bits(),
            "{source}"
        );
        eprintln!("NEG296_LITERAL_VALUE class={class} value=-1");
    }
}

#[test]
fn eval_reference_neg_shadowed_source_construct_throws_37() {
    for class in ["EvalError", "ReferenceError"] {
        let source = format!(
            "function evalNeg{class}(){{ function {class}(s){{ throw 37; }} var a = 'ok'; var n = 7; var suffix = 0; var after = 0; var caught = 0; try {{ n = -(new ({class})(a), suffix = 1, 1); }} catch (e) {{ caught = e; }} after = 1; return n === 7 && suffix === 0 && after === 1 && caught === 37; }} evalNeg{class}();",
            class = class
        );
        guest_flag(&source);
        eprintln!(
            "NEG296_SHADOWED_SOURCE class={class} n=7 suffix_skipped=true caught=37"
        );
    }
}

#[test]
fn eval_reference_neg_catch_same_name_keeps_refusal() {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    for class in ["EvalError", "ReferenceError"] {
        let direct = format!("new ({class})(42);");
        let direct_error = parse(&direct, &catalog).expect_err(&direct);
        for source in [
            format!("function f(){{ try {{ throw 1; }} catch ({class}) {{ new ({class})(42); }} }} f();"),
            format!("function f(){{ try {{ throw function(s){{return s;}}; }} catch ({class}) {{ return -(new ({class})('x'), 1); }} }} f();"),
        ] {
            let error = parse(&source, &catalog).expect_err(&source);
            assert_eq!(
                error.message, direct_error.message,
                "{source}\nshadowed catch must preserve the original refusal"
            );
            eprintln!("NEG296_CATCH_REFUSAL class={class} message={:?}", error.message);
        }
    }
}

#[test]
fn eval_reference_plain_call_and_dynamic_new_need_throw_adapter() {
    let catalog = pd_vm_compat_frontends::reference_array_effective_catalog();
    assert!(
        catalog
            .functions_named("typescript::throw_error")
            .is_empty()
    );
    for class in ["EvalError", "ReferenceError"] {
        for source in [
            format!("var s = 'literal'; new ({class})(s);"),
            format!("{class}('literal');"),
        ] {
            let error = parse(&source, &catalog).expect_err(&source);
            assert!(
                error.message.contains("typescript::throw_error"),
                "{source}: {error:?}"
            );
        }
    }
}
