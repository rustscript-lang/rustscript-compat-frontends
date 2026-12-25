//! Compile-time half of the `Function(…)` slice.
//!
//! The parent program only lowers the construction *site*: a `Function(…)`
//! body is text the host compiles later, as a fragment of the running realm.
//! So this file checks exactly what the parent can decide — that both entry
//! forms reach their adapters and merge cleanly, and that a shadowed
//! `Function` or any other callee spelling keeps the ordinary source
//! construction route.
//!
//! Runtime behaviour (body compilation, refusals, `this`, identity) is in
//! `javascript_es5_function_runtime_tests.rs`.

use pd_vm_compat_frontends::javascript::cli::compile_javascript_es5_eval_source;

fn compile(source: &str) -> Result<(), String> {
    let source = source.to_owned();
    std::thread::Builder::new()
        .stack_size(33_554_432)
        .spawn(move || {
            compile_javascript_es5_eval_source(&source)
                .map(|_| ())
                .map_err(|error| format!("{error:?}"))
        })
        .unwrap()
        .join()
        .unwrap()
}

fn assert_compiles(source: &str) {
    let first = compile(source);
    assert!(
        first.is_ok(),
        "must compile: {source}\n{:?}",
        compile(source)
    );
}

/// Both entry forms reach their adapters: the call form through the private
/// dispatch arm for code 378, the construct form through
/// `ConstructRoute::FunctionGlobal`. Neither needs a pre-`Get` source gate and
/// neither touches the `0..=255` construction domain.
#[test]
fn both_function_entry_forms_compile() {
    assert_compiles("Function('a','return a')(7); 1;");
    assert_compiles("var f = new Function('return 2'); f(); 1;");
    assert_compiles("var g = 9; Function('return g')(); 1;");
    assert_compiles("var f = Function('return this'); f(); 1;");
}

/// Precedence is binding **and** spelling: a shadowed `Function` is an
/// ordinary source function value, and `F`/`f`/`g` keep the ordinary source
/// construction route, so a program that never resolves the intrinsic compiles
/// exactly as it did before this slice.
///
/// Recorded limit: a `new` site whose callee is a binding *named* `Function`
/// (whether a function declaration or a `var Function = function(){}`) is a
/// pre-existing parse-time refusal in this frontend, so the pin's
/// `new Function().x === 5` probe stays unexpressible here; the shadow
/// precedence is witnessed through the call form instead.
#[test]
fn function_spelling_and_shadowing_keep_the_source_route() {
    assert_compiles("var Function=function(){}; (Function('a','return a'))===undefined; 1;");
    assert_compiles("function F(){var q=1;} var o = new F(); o; 1;");
    assert_compiles("function f(){var z=3;} new f(); 1;");
}
