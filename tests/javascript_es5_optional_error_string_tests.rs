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
    else_len: usize,
    then_single_assign: bool,
    /// Destination of the single `Assign` in the true branch. The unary-minus
    /// guard is recognized by this slot's preceding zero-Number initializer,
    /// not by the shape alone: the local store guard has the same shape.
    assign_target: Option<u16>,
    order: usize,
}

#[derive(Clone, Debug)]
struct NegFound {
    projection_slot: Option<u16>,
    guards: Vec<GuardFrame>,
}

#[derive(Clone, Debug)]
struct MatchInfo {
    order: usize,
    value_slot: Option<u16>,
    err_clears: Vec<(usize, u16)>,
}

#[derive(Clone, Debug)]
struct HelperCall {
    order: usize,
    target: u16,
    result_slot: Option<u16>,
}

#[derive(Default)]
struct NegScan {
    order: usize,
    in_err: bool,
    guards: Vec<GuardFrame>,
    negs: Vec<NegFound>,
    normal_inits: Vec<(usize, u16)>,
    /// `Let` bindings of the zero-Number record (`tag` 3, `number` 0.0) that
    /// seeds the unary guard's result temp.
    zero_inits: Vec<(usize, u16)>,
    err_clears: Vec<(usize, u16)>,
    result_matches: Vec<MatchInfo>,
    helper_calls: Vec<HelperCall>,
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
            if is_zero_number_record(expr) {
                scan.zero_inits.push((scan.order, *index));
            }
            if let vm::Expr::Call(target, _, _, _, _) = expr {
                scan.helper_calls.push(HelperCall {
                    order: scan.order,
                    target: *target,
                    result_slot: Some(*index),
                });
            }
            scan_expr(expr, scan);
        }
        S::Assign { index, expr, .. } => {
            if scan.in_err && matches!(expr, vm::Expr::Bool(false)) {
                scan.err_clears.push((scan.order, *index));
            }
            if let vm::Expr::Call(target, _, _, _, _) = expr {
                scan.helper_calls.push(HelperCall {
                    order: scan.order,
                    target: *target,
                    result_slot: Some(*index),
                });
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
            let assign_target = match then_branch.as_slice() {
                [S::Assign { index, .. }] => Some(*index),
                _ => None,
            };
            let frame = GuardFrame {
                slot: match condition {
                    vm::Expr::Var(slot) => Some(*slot),
                    _ => None,
                },
                else_len: else_branch.len(),
                then_single_assign: assign_target.is_some(),
                assign_target,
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
            let projection_slot = projection_get_slot(inner);
            scan.negs.push(NegFound {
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
            value_slot,
            ok_expr,
            err_expr,
            ..
        } => {
            let order = scan.order;
            scan.result_matches.push(MatchInfo {
                order,
                value_slot: Some(*value_slot),
                err_clears: Vec::new(),
            });
            scan_expr(value, scan);
            let saved = scan.in_err;
            scan.in_err = false;
            scan_expr(ok_expr, scan);
            scan.in_err = saved;
            let saved = scan.in_err;
            scan.in_err = true;
            let err_start = scan.err_clears.len();
            scan_expr(err_expr, scan);
            scan.in_err = saved;
            let err_clears: Vec<_> = scan.err_clears.drain(err_start..).collect();
            if let Some(info) = scan.result_matches.last_mut() {
                info.err_clears = err_clears;
            }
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

/// The number projection is exactly the builtin `Get` call on a local and the
/// literal key `"number"`. Matching any two-argument call would also accept an
/// unrelated helper with a `"number"` argument.
fn projection_get_slot(expr: &vm::Expr) -> Option<u16> {
    let vm::Expr::Call(index, _, args, _, _) = expr else {
        return None;
    };
    if *index != vm::BuiltinFunction::Get.call_index() || args.len() != 2 {
        return None;
    }
    match (&args[0], &args[1]) {
        (vm::Expr::Var(slot), vm::Expr::String(key)) if key == "number" => Some(*slot),
        _ => None,
    }
}

/// True when `expr` builds the boxed Number zero (`tag` 3, `number` 0.0).
/// `lower_primitive_unary` seeds its guarded result temp with this record; the
/// plain local store guard never does.
fn is_zero_number_record(expr: &vm::Expr) -> bool {
    fn walk(expr: &vm::Expr, tag: &mut bool, number: &mut bool) {
        let vm::Expr::Call(index, _, args, _, _) = expr else {
            return;
        };
        if *index == vm::BuiltinFunction::Set.call_index() && args.len() == 3 {
            if let vm::Expr::String(key) = &args[1] {
                match (key.as_str(), &args[2]) {
                    ("tag", vm::Expr::Int(value)) if *value == 3 => *tag = true,
                    ("number", vm::Expr::Float(value))
                        if value.to_bits() == 0.0_f64.to_bits() =>
                    {
                        *number = true;
                    }
                    _ => {}
                }
            }
        }
        for arg in args {
            walk(arg, tag, number);
        }
    }
    let mut tag = false;
    let mut number = false;
    walk(expr, &mut tag, &mut number);
    tag && number
}

/// The unary-minus pending guard: a single `Assign` to a temp that was seeded
/// with the zero-Number record immediately before the branch. A single-assign
/// store guard has the same statement shape but writes an ordinary local, so
/// only this seed identifies the unary result temp.
fn unary_guard(frame: &GuardFrame, scan: &NegScan) -> bool {
    frame.else_len == 0
        && frame.then_single_assign
        && frame.slot.is_some()
        && frame.assign_target.is_some_and(|target| {
            scan.zero_inits
                .iter()
                .any(|(order, slot)| *slot == target && *order < frame.order)
        })
}

fn projected_negs<'a>(scan: &'a NegScan) -> Vec<&'a NegFound> {
    scan.negs
        .iter()
        .filter(|neg| neg.projection_slot.is_some())
        .collect()
}

fn class_helper_index(ir: &vm::FrontendIr, class: &str) -> u16 {
    let name = helper(class);
    let matching: Vec<_> = ir
        .functions
        .iter()
        .filter(|function| function.name == name)
        .collect();
    assert_eq!(
        matching.len(),
        1,
        "{class}: expected exactly one {name} declaration, found {:?}",
        ir.functions
            .iter()
            .map(|function| function.name.as_str())
            .collect::<Vec<_>>()
    );
    matching[0].index
}

fn assert_dynamic_neg_guarded(ir: &vm::FrontendIr, class: &str) {
    let helper_index = class_helper_index(ir, class);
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
        .find(|frame| unary_guard(frame, &scan))
        .unwrap_or_else(|| {
            panic!(
                "{class}: Neg is not inside the unary pending guard \
                 (guards={:?})",
                neg.guards
            )
        });
    let pending = guard
        .slot
        .unwrap_or_else(|| panic!("{class}: unary guard condition must be a Var"));

    let calls: Vec<_> = scan
        .helper_calls
        .iter()
        .filter(|call| call.target == helper_index)
        .collect();
    assert_eq!(
        calls.len(),
        1,
        "{class}: expected exactly one {} call, found {}",
        helper(class),
        calls.len()
    );
    let result_slot = calls[0]
        .result_slot
        .unwrap_or_else(|| panic!("{class}: the {} result must bind a local", helper(class)));
    let info = scan
        .result_matches
        .iter()
        .find(|info| info.value_slot == Some(result_slot))
        .unwrap_or_else(|| {
            panic!(
                "{class}: no ResultMatch scrutinees the {} result slot {result_slot}",
                helper(class)
            )
        });
    assert!(
        calls[0].order < info.order,
        "{class}: the {} call must precede its ResultMatch",
        helper(class)
    );
    assert!(
        info.order < guard.order,
        "{class}: the projected store must follow the construct ResultMatch"
    );
    assert!(
        scan.normal_inits
            .iter()
            .any(|(order, slot)| *slot == pending && *order < guard.order),
        "{class}: guard slot {pending} must carry the activation's Bool(true) pending normal"
    );
    assert!(
        info.err_clears
            .iter()
            .any(|(order, slot)| *slot == pending && *order < guard.order),
        "{class}: the {} ResultMatch Err branch must clear pending slot {pending}, clears={:?}",
        helper(class),
        info.err_clears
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
        .filter(|frame| unary_guard(frame, &scan))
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

/// The alias comes from `var A = Array`, whose initializer runs only when
/// `flag` is true. `constructor_alias` keeps it because it sees only the
/// initializer span and the write record, not whether that branch executes.
/// Sol's exact `n = -(...)` witness keeps its value through the local store's
/// own pending guard even when the unary guard is missing, so the RED here is
/// the emitted IR: the projection Neg must be inside the unary result's
/// zero-seeded pending branch. The runtime half pins that the guarded form
/// still completes with `n = 7` and no fault when `f(false, 42)` means the
/// `Array` initializer was skipped.
fn assert_alias_neg_guarded(ir: &vm::FrontendIr) {
    let scan = neg_scan(guest_impl(ir));
    let projected = projected_negs(&scan);
    assert_eq!(
        projected.len(),
        1,
        "exactly one number projection Neg in the guest body"
    );
    let neg = projected[0];
    let guard = neg
        .guards
        .iter()
        .rev()
        .find(|frame| unary_guard(frame, &scan))
        .unwrap_or_else(|| {
            panic!(
                "a conditionally initialized constructor alias must keep the \
                 unary pending guard (guards={:?})",
                neg.guards
            )
        });
    let pending = guard
        .slot
        .expect("unary guard condition must be a Var");
    assert!(
        scan.normal_inits
            .iter()
            .any(|(order, slot)| *slot == pending && *order < guard.order),
        "guard slot {pending} must carry the activation's Bool(true) pending normal"
    );
}

#[test]
fn eval_reference_neg_conditional_alias_construct_keeps_pending() {
    let source = "function f(flag, A) { if (flag === true) { var A = Array; } var n = 7; try { n = -(new A(1), 1); } catch (e) {} return n; } f(false, 42);";
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    let ir = parse(source, &catalog).unwrap_or_else(|error| panic!("{source}\n{error:?}"));
    assert_alias_neg_guarded(&ir);
    let value = run_production(source);
    assert_eq!(
        boxed_number(&value, source).to_bits(),
        7.0_f64.to_bits(),
        "{source}\nconditional alias construction must keep the pending guard"
    );
}
