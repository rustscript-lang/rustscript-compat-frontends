//! Lowering-level wiring for indirect `eval` over the enclosing realm's
//! globals.
//!
//! These assertions are cheap (one parse per compile, no codegen, no VM).
//! They pin the contract the runtime slice needs:
//!
//! * a program that names `eval` publishes every script binding into the
//!   realm's shared environment, then hands the packed handle and the
//!   name→entry layout to `compat_eval::bind_globals`;
//! * a fragment compiled against that layout reads and writes those entries
//!   through the realm's own environment helpers, pinned to the parent's
//!   entry count, and imports `compat_eval::realm_globals` for the handle;
//! * a fragment that references no enclosing global keeps the primitive route
//!   and the exact cost/IR it had before, and a source that publishes no
//!   script binding keeps its pre-`eval` IR unchanged.
//!
//! End-to-end execution of the realm fragment is still refused by Core's
//! `append_fragment` named-struct merge (`AppendError::NamedStructConflict`
//! over rank-derived `__guest_type_*` names); see
//! `javascript_es5_eval_runtime_tests.rs` for that boundary.

use std::collections::BTreeMap;

use pd_vm_compat_frontends::javascript::{JAVASCRIPT_ES5_FRAGMENT_PLUGIN, JAVASCRIPT_ES5_PLUGIN};
use pd_vm_compat_frontends::runtime::eval::{
    extend_catalog, fragment_compile_options, PinnedGlobals, BIND_GLOBALS_FUNCTION,
    EVAL_INDIRECT_FUNCTION, REALM_CARRIER_FUNCTION, REALM_GLOBALS_FUNCTION,
};

fn eval_catalog() -> std::sync::Arc<vm::HostApiCatalog> {
    extend_catalog(&pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog())
}

fn parent_ir(source: &str) -> vm::FrontendIr {
    let catalog = eval_catalog();
    let context = vm::SourceFrontendContext {
        source_id: 0,
        original_path: None,
        phase: vm::compiler::ParsePhase::Standalone,
        host_api_catalog: Some(&catalog),
        imports: &[],
    };
    vm::SourcePlugin::parse_source(&JAVASCRIPT_ES5_PLUGIN, source, &context)
        .unwrap_or_else(|error| panic!("parent must lower: {source}\n{error}"))
}

fn fragment_ir(
    source: &str,
    pinned: Option<&PinnedGlobals>,
) -> Result<vm::FrontendIr, vm::ParseError> {
    let options = fragment_compile_options(pinned);
    let catalog = options.host_api_catalog().expect("fragment catalog");
    let context = vm::SourceFrontendContext {
        source_id: 0,
        original_path: None,
        phase: vm::compiler::ParsePhase::Standalone,
        host_api_catalog: Some(catalog),
        imports: &[],
    };
    vm::SourcePlugin::parse_source(&JAVASCRIPT_ES5_FRAGMENT_PLUGIN, source, &context)
}

fn function_index(ir: &vm::FrontendIr, name: &str) -> Option<u16> {
    ir.functions
        .iter()
        .find(|function| function.name == name)
        .map(|function| function.index)
}

fn has_function(ir: &vm::FrontendIr, name: &str) -> bool {
    function_index(ir, name).is_some()
}

/// The layout string the enclosing program hands to `compat_eval::bind_globals`.
fn published_layout(ir: &vm::FrontendIr) -> Option<String> {
    let bind = function_index(ir, BIND_GLOBALS_FUNCTION)?;
    for statement in &ir.stmts {
        let vm::Stmt::Let { expr, .. } = statement else {
            continue;
        };
        let vm::Expr::Call(index, _, args, _, _) = expr else {
            continue;
        };
        if *index != bind {
            continue;
        }
        match args.as_slice() {
            [vm::Expr::Var(_), vm::Expr::String(layout)] => return Some(layout.clone()),
            _ => return None,
        }
    }
    None
}

/// The layout a program with no shared environment would publish.
fn manifest_for(entries: &[(&str, i64)], count: i64) -> PinnedGlobals {
    PinnedGlobals {
        count,
        entries: entries
            .iter()
            .map(|(name, entry)| ((*name).to_owned(), *entry))
            .collect::<BTreeMap<_, _>>(),
    }
}

#[test]
fn parent_publishes_the_environment_layout_it_allocated() {
    let ir = parent_ir("var x=41;(1,eval)('x')===41");
    for name in [
        EVAL_INDIRECT_FUNCTION,
        REALM_CARRIER_FUNCTION,
        REALM_GLOBALS_FUNCTION,
        BIND_GLOBALS_FUNCTION,
        "__compat_es5_global_env_get",
        "__compat_es5_global_env_pack",
    ] {
        assert!(
            has_function(&ir, name),
            "the enclosing realm must emit {name}: {:?}",
            ir.functions.iter().map(|f| &f.name).collect::<Vec<_>>()
        );
    }
    let layout = published_layout(&ir).expect("the script publishes its environment layout");
    let decoded = PinnedGlobals::decode(&layout).expect("the layout round-trips");
    assert_eq!(
        decoded,
        manifest_for(&[("x", 0)], 1),
        "`x` is the first published entry and the environment holds exactly this binding"
    );
}

#[test]
fn fragment_reads_the_published_entry_and_imports_the_handle() {
    let manifest = manifest_for(&[("x", 0)], 1);
    let ir = fragment_ir("x", Some(&manifest)).expect("a published global is lowerable");
    assert!(
        has_function(&ir, REALM_GLOBALS_FUNCTION),
        "the fragment takes the packed environment handle from the eval host"
    );
    assert!(
        has_function(&ir, "__compat_es5_global_env_get"),
        "the fragment emits the realm's own environment reader"
    );
    assert!(
        has_function(&ir, "__compat_es5_global_env_pack"),
        "the reader asserts the pinned entry count through the pack helper"
    );
}

#[test]
fn fragment_writes_the_published_entry() {
    let manifest = manifest_for(&[("x", 0)], 1);
    let ir = fragment_ir("x=5", Some(&manifest)).expect("a published global is assignable");
    assert!(
        has_function(&ir, "__compat_es5_global_env_set"),
        "an assignment to an enclosing global lands in the shared environment"
    );
}

/// A fragment that references no enclosing global keeps the primitive route:
/// no environment, no realm — the same cheap path every non-eval source takes.
#[test]
fn fragment_without_a_global_reference_keeps_the_primitive_route() {
    let manifest = manifest_for(&[("x", 0)], 1);
    let ir = fragment_ir("1+1", Some(&manifest)).expect("1+1 is lowerable");
    assert!(
        !has_function(&ir, "__compat_es5_global_env_get"),
        "1+1 publishes and reads no environment"
    );
    assert!(
        !has_function(&ir, REALM_GLOBALS_FUNCTION),
        "1+1 needs no environment handle"
    );
}

/// Without a published layout the name is not a global of the realm, and the
/// fragment refuses it at lowering instead of reading a wrong entry.
#[test]
fn fragment_refuses_a_global_the_enclosing_program_never_published() {
    let error = fragment_ir("nope", None).expect_err("an unpublished name is refused");
    assert!(
        error.to_string().contains("unknown local 'nope'"),
        "the refusal names the unresolved identifier: {error}"
    );
    let manifest = manifest_for(&[("x", 0)], 1);
    let error = fragment_ir("nope", Some(&manifest)).expect_err("an unpublished name is refused");
    assert!(
        error.to_string().contains("nope"),
        "the refusal names the unresolved identifier: {error}"
    );
}

/// A program that names `eval` but publishes no script binding keeps the IR
/// it had before `eval` became observable: no environment, no layout call.
#[test]
fn program_without_script_bindings_publishes_nothing() {
    let ir = parent_ir("(1,eval)('1+1')===2");
    assert!(
        !has_function(&ir, BIND_GLOBALS_FUNCTION),
        "nothing to publish means no environment and no layout call"
    );
    assert!(
        !has_function(&ir, "__compat_es5_global_env_pack"),
        "no environment is allocated"
    );
}

#[test]
fn layout_encoding_round_trips() {
    let manifest = manifest_for(&[("alpha", 0), ("beta", 3)], 7);
    let encoded = manifest.encode();
    assert_eq!(encoded, "7|alpha=0|beta=3");
    assert_eq!(PinnedGlobals::decode(&encoded), Some(manifest));
    assert_eq!(
        PinnedGlobals::decode("7"),
        Some(PinnedGlobals {
            count: 7,
            entries: BTreeMap::new(),
        })
    );
    assert_eq!(PinnedGlobals::decode(""), None);
    assert_eq!(PinnedGlobals::decode("7|a=1|a=2"), None, "duplicate names fail closed");
    assert_eq!(PinnedGlobals::decode("x|a=1"), None);
}
