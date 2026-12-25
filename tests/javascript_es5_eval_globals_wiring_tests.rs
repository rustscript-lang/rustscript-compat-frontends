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
//! End-to-end execution of the realm fragment is gated on a Core host-import
//! slot boundary, not on guest types: on the pinned Core head `append_fragment`
//! adopts guest type declarations by declared name, so the realm fragment
//! merges and installs, but the appended host imports have no slot on a
//! positionally-bound VM (`InvalidCall` at the first appended slot); see
//! `javascript_es5_eval_runtime_tests.rs` for that boundary.

use std::collections::BTreeMap;

use pd_vm_compat_frontends::javascript::{JAVASCRIPT_ES5_FRAGMENT_PLUGIN, JAVASCRIPT_ES5_PLUGIN};
use pd_vm_compat_frontends::runtime::eval::{
    extend_catalog, fragment_compile_options, PinnedGlobals, RootLayout, BIND_GLOBALS_FUNCTION,
    BIND_ROOT_LAYOUT_FUNCTION, EVAL_INDIRECT_FUNCTION, REALM_CARRIER_FUNCTION,
    REALM_GLOBALS_FUNCTION,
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
    let options = fragment_compile_options(pinned).expect("fragment catalog");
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

/// A layout whose manifest encoding outgrows the catalog description cap
/// (`MAX_HOST_DESCRIPTION_LEN`, 4096 bytes).
fn overflowing_manifest() -> PinnedGlobals {
    PinnedGlobals {
        count: 600,
        entries: (0..600)
            .map(|i| (format!("g{i}"), i64::from(i)))
            .collect::<BTreeMap<_, _>>(),
    }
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

/// The layout string a parent hands to `compat_eval::bind_root_layout`.
fn published_root_layout(ir: &vm::FrontendIr) -> Option<RootLayout> {
    let bind = function_index(ir, BIND_ROOT_LAYOUT_FUNCTION)?;
    for statement in &ir.stmts {
        let vm::Stmt::Expr { expr, .. } = statement else {
            continue;
        };
        let vm::Expr::Call(index, _, args, _, _) = expr else {
            continue;
        };
        if *index != bind {
            continue;
        }
        let [vm::Expr::String(layout)] = args.as_slice() else {
            return None;
        };
        return RootLayout::decode(layout);
    }
    None
}

#[test]
fn parent_publishes_the_root_layout_a_fragment_must_pin() {
    let ir = parent_ir("var x=1;load('a.js');print(x)");
    assert!(
        has_function(&ir, BIND_ROOT_LAYOUT_FUNCTION),
        "the enclosing program must import the root-layout handoff"
    );
    let layout = published_root_layout(&ir).expect("the script publishes its root layout");
    let print = *layout
        .entries
        .get("print")
        .expect("global print has a permanent root");
    let load = *layout
        .entries
        .get("load")
        .expect("global load has a permanent root");
    assert!(print >= 0 && load >= 0, "both roots are allocated");
    assert!(
        layout.capacity > print && layout.capacity > load,
        "every root entry lies inside the published frame capacity: {layout:?}"
    );
}

#[test]
fn root_layout_encoding_round_trips() {
    let layout = RootLayout {
        capacity: 7,
        entries: [("print".to_owned(), 5), ("load".to_owned(), 6)]
            .into_iter()
            .collect(),
    };
    let encoded = layout.encode();
    assert_eq!(encoded, "7|load=6|print=5");
    assert_eq!(RootLayout::decode(&encoded), Some(layout));
    assert_eq!(
        RootLayout::decode("7"),
        Some(RootLayout {
            capacity: 7,
            entries: Default::default(),
        })
    );
    assert_eq!(RootLayout::decode(""), None);
    assert_eq!(
        RootLayout::decode("7|a=1|a=2"),
        None,
        "duplicate keys fail closed"
    );
    assert_eq!(RootLayout::decode("x|a=1"), None);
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

/// A nested `globalThis`-property write already records the script binding as
/// an environment entry. That must not suppress the layout publication: the
/// fragment still has to be pinned, or the binding lives in the parent
/// environment with no layout any eval fragment can read.
#[test]
fn nested_global_this_write_still_publishes_the_layout_for_eval() {
    let ir = parent_ir("var x=1;function f(){var saved=globalThis;saved.x=2;}f();(1,eval)('x')");
    assert!(
        has_function(&ir, BIND_GLOBALS_FUNCTION),
        "the layout must be published even when every binding is already a source binding"
    );
    let layout = published_layout(&ir).expect("the script publishes its environment layout");
    let decoded = PinnedGlobals::decode(&layout).expect("the layout round-trips");
    assert!(
        decoded.entries.contains_key("x"),
        "the nested globalThis write must not leave `x` out of the layout"
    );
    assert_eq!(
        decoded.count as usize,
        decoded.entries.len(),
        "the published layout covers exactly its entries: {layout:?}"
    );
}

/// The manifest rides in a catalog description capped at 4096 bytes. A realm
/// with a larger layout must surface a typed error (mapped to the guest's
/// compile failure), never panic in the host.
#[test]
fn layout_larger_than_the_catalog_cap_is_a_typed_error() {
    let manifest = overflowing_manifest();
    let encoded = manifest.encode();
    assert!(
        encoded.len() > 4096,
        "the manifest must outgrow the description cap: {} bytes",
        encoded.len()
    );
    let error = fragment_compile_options(Some(&manifest))
        .expect_err("an over-long manifest is refused, not panicked on");
    let message = error.to_string();
    assert!(message.contains("description"), "{message}");
    assert!(message.contains("4096"), "{message}");
    fragment_compile_options(None).expect("the unpinned catalog still builds");
}
