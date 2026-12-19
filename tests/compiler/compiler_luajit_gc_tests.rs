//! Candidate file entry for weak-value collection.
//!
//! The legacy dialect entry stays a separate plugin. These tests do not
//! lock its current result. They read frozen `.lua` bytes from disk through
//! `compile_source_file_with_options`, lower with the verified candidate, and
//! bind that same typed catalog's exact bodies. `HostFunctionRegistry::empty()`
//! is not a fallback.
//!
//! The function-wrapped pair is the same frozen source. Its direct
//! `return rawlen(weak)` is the function-tail slice: one lexically unbound
//! builtin call, packed as one value. Those tests install the opt-in host
//! step trace. A name stored first and then returned is the existing value
//! path, not this slice. A lexically bound `rawlen` is not the builtin and
//! is not executed as a general callable.
//!
//! Terminal `return collectgarbage('step', n)` execution covers amounts `1`,
//! `2048`, and `2147483647`, plus the string `"2048"`. Plan-phase refusals
//! cover `0`, a negative literal, a name, an arithmetic amount, a shadowed
//! `collectgarbage`, and an amount above `2147483647`, each at its source span.
//! A float, a leading-zero integer, a plus-signed string, and a space-padded
//! string fail the terminal spelling proof and are refused on the call. A
//! hexadecimal literal is refused earlier, as a non-decimal number, on the
//! argument token.

#[allow(dead_code)]
#[path = "../../src/frontends/lua/ast.rs"]
mod ast;
#[allow(dead_code)]
#[path = "../luajit_heap_runtime/candidate.rs"]
mod candidate;
#[allow(dead_code)]
#[path = "../../src/frontends/lua/lexer.rs"]
mod lexer;
#[allow(dead_code)]
#[path = "../../src/frontends/lua/parser.rs"]
mod parser;
#[allow(dead_code)]
#[path = "../../src/frontends/lua/resolve.rs"]
mod resolve;

#[path = "compiler_luajit_gc_tests/core_pre_close.rs"]
mod core_pre_close;

#[path = "compiler_luajit_gc_tests/root_transfer.rs"]
mod root_transfer;

use super::heap;

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use vm::{
    CompileSourceFileOptions, FrontendImportSyntax, FrontendIr, HostFunctionRegistry, ParseError,
    SourceFlavor, SourcePlugin, Value, VmStatus,
};

struct CandidateFilePlugin;

impl SourcePlugin for CandidateFilePlugin {
    fn flavor(&self) -> SourceFlavor {
        SourceFlavor::Lua
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["lua"]
    }

    fn import_syntax(&self) -> FrontendImportSyntax {
        FrontendImportSyntax::Lua
    }

    fn parse_source(&self, source: &str) -> Result<FrontendIr, ParseError> {
        candidate::lower(source, catalog())
    }
}

fn catalog() -> &'static Arc<vm::HostApiCatalog> {
    static CATALOG: OnceLock<Arc<vm::HostApiCatalog>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let mut builder = vm::HostApiBuilder::new();
        candidate::install_schemas(&mut builder);
        Arc::new(builder.build().expect("candidate catalog"))
    })
}

fn candidate_options() -> CompileSourceFileOptions {
    CompileSourceFileOptions::new()
        .with_source_plugin(&CandidateFilePlugin)
        .with_host_api_catalog(Arc::clone(catalog()))
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit")
        .join(name)
}

fn legacy_lua_compile_options() -> CompileSourceFileOptions {
    static LEGACY_LUA_PLUGIN: pd_vm_compat_frontends::LuaPlugin = pd_vm_compat_frontends::LuaPlugin;
    CompileSourceFileOptions::new()
        .with_source_plugin(&pd_vm_compat_frontends::JAVASCRIPT_PLUGIN)
        .with_source_plugin(&LEGACY_LUA_PLUGIN)
}

fn import_names(program: &vm::Program) -> Vec<String> {
    program
        .imports
        .iter()
        .map(|import| import.name.clone())
        .collect()
}

fn compile_file(path: &Path) -> vm::CompiledProgram {
    vm::compile_source_file_with_options(path, candidate_options()).unwrap_or_else(|err| {
        panic!(
            "candidate file entry failed for {}: {err:?}",
            path.display()
        )
    })
}

fn assert_production_is_not_candidate(path: &Path) {
    match vm::compile_source_file_with_options(path, legacy_lua_compile_options()) {
        Ok(compiled) => {
            let names = import_names(&compiled.program);
            assert!(
                !names.iter().any(|name| name == candidate::COLLECT),
                "the legacy dialect entry emitted the candidate collect import: {names:?}"
            );
        }
        Err(error) => {
            // The legacy lowerer refuses this weak-table syntax before it emits
            // any import. That refusal must be the Lua frontend's own parse
            // error: a loader rejection means the harness lost its plugin
            // selection, and an I/O failure means the fixture never reached the
            // lowerer, so either would make this assertion test nothing.
            match error {
                vm::SourcePathError::Source(vm::SourceError::Parse(_))
                | vm::SourcePathError::SourceWithMap {
                    error: vm::SourceError::Parse(_),
                    ..
                } => {}
                other => panic!(
                    "the legacy dialect entry must refuse {} with a Lua parse error, got {other:?}",
                    path.display()
                ),
            }
        }
    }
}

fn assert_empty_registry_does_not_bind(program: &vm::Program) {
    let mut vm = vm::Vm::new(program.clone());
    let registry = HostFunctionRegistry::empty();
    let error = registry
        .bind_vm_cached(&mut vm)
        .expect_err("empty registry must not bind this program");
    assert!(
        matches!(error, vm::VmError::UnboundImport(_)),
        "empty registry did not fail closed: {error}"
    );
}

fn bind_exact(vm: &mut vm::Vm) {
    let mut registry = HostFunctionRegistry::empty();
    candidate::register(&mut registry, catalog()).expect("exact catalog register");
    registry.bind_vm_cached(vm).expect("exact catalog bind");
}

struct Arm {
    stack: Vec<Value>,
    imports: Vec<String>,
    collections: u32,
    live_nodes_after: u32,
    notes: Vec<candidate::CollectNote>,
    issued: usize,
    issued_alive_at_collect: Vec<bool>,
    callee_left: bool,
    frame_after: Option<(u32, u32)>,
    steps: Vec<candidate::HostStep>,
    trace_truncated: bool,
}

fn run_bound(path: &Path) -> Arm {
    run_file(path, false)
}

fn run_observed(path: &Path) -> Arm {
    run_file(path, true)
}

fn run_file(path: &Path, observe_host_steps: bool) -> Arm {
    let compiled = compile_file(path);
    let imports = import_names(&compiled.program);
    assert_empty_registry_does_not_bind(&compiled.program);
    let mut vm = vm::Vm::new(compiled.program);
    bind_exact(&mut vm);
    vm.host_context()
        .scope_state_or_insert_with(candidate::ReturnWitness::default)
        .expect("install collect witness");
    if observe_host_steps {
        vm.host_context()
            .scope_state_or_insert_with(candidate::HostStepTrace::default)
            .expect("install host step trace");
    }
    let status = vm
        .run()
        .unwrap_or_else(|err| panic!("{}: vm run failed: {err}", path.display()));
    assert_eq!(status, VmStatus::Halted, "{}", path.display());
    let stack = vm.stack().to_vec();
    let witness = vm
        .host_context()
        .scope_state::<candidate::ReturnWitness>()
        .expect("collect witness")
        .clone();
    let (steps, trace_truncated) = if observe_host_steps {
        let host = vm.host_context();
        let trace = host
            .scope_state::<candidate::HostStepTrace>()
            .expect("host step trace");
        (trace_prefix(trace), trace.truncated)
    } else {
        (Vec::new(), false)
    };
    let stats = heap::stats(&mut vm.host_context()).expect("heap stats");
    let frame_after = heap::with_heap(&mut vm.host_context(), |heap| {
        Ok(heap.current_frame().map(|frame| frame.parts()))
    })
    .expect("frame after run");
    Arm {
        stack,
        imports,
        collections: stats.collections,
        live_nodes_after: stats.live_nodes,
        notes: witness.collects,
        issued: witness.issued.len(),
        issued_alive_at_collect: witness.issued_alive_at_collect,
        callee_left: witness.callee_left,
        frame_after,
        steps,
        trace_truncated,
    }
}

fn one_float(stack: &[Value]) -> f64 {
    match stack {
        [Value::Float(number)] => *number,
        other => panic!("expected one float return, got {other:?}"),
    }
}

#[test]
fn file_entry_weak_self_cycle_collects_orphan_and_omitted_keeps_both_slots() {
    let collect_path = fixture("file-entry-weak-self-cycle.lua");
    let omitted_path = fixture("file-entry-weak-self-cycle-omitted.lua");
    assert_production_is_not_candidate(&collect_path);
    assert_production_is_not_candidate(&omitted_path);

    let collected = run_bound(&collect_path);
    let omitted = run_bound(&omitted_path);

    assert!(
        collected
            .imports
            .iter()
            .any(|name| name == candidate::COLLECT),
        "collect file did not import {}: {:?}",
        candidate::COLLECT,
        collected.imports
    );
    assert!(
        !omitted
            .imports
            .iter()
            .any(|name| name == candidate::COLLECT),
        "omitted file imported collect: {:?}",
        omitted.imports
    );
    assert_eq!(one_float(&collected.stack), 1.0);
    assert_eq!(one_float(&omitted.stack), 2.0);
    assert_eq!(collected.collections, 1);
    assert_eq!(omitted.collections, 0);
    assert_eq!(collected.notes.len(), 1);
    assert!(omitted.notes.is_empty());

    let note = &collected.notes[0];
    assert_eq!(note.swept, 1);
    assert_eq!(note.live_nodes, 3);
    assert_eq!(note.marked_nodes, 3);
    assert_eq!(collected.live_nodes_after, 3);
    assert_eq!(omitted.live_nodes_after, 4);

    // Chunk locals do not emit `root_issued`. An empty issued list is not a
    // per-node identity, so this test does not claim a TableRef for the orphan.
    assert_eq!(collected.issued, 0);
    assert_eq!(omitted.issued, 0);
}

#[test]
fn file_entry_collect_body_absent_rejects_at_bind() {
    let path = fixture("file-entry-weak-self-cycle.lua");
    let compiled = compile_file(&path);
    assert!(
        import_names(&compiled.program)
            .iter()
            .any(|name| name == candidate::COLLECT),
        "program did not import collect"
    );
    let mut vm = vm::Vm::new(compiled.program);
    let mut registry = HostFunctionRegistry::empty();
    candidate::register_except(&mut registry, catalog(), Some(candidate::COLLECT))
        .expect("register without collect");
    let error = registry
        .bind_vm_cached(&mut vm)
        .expect_err("missing collect body must reject before guest run");
    match error {
        vm::VmError::UnboundImport(name) => assert_eq!(name, candidate::COLLECT),
        other => panic!("bind did not reject the missing collect body: {other}"),
    }
}

fn derived_lua(label: &str, source: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "lua52-file-return-rawlen-{label}-{}.lua",
        std::process::id()
    ));
    std::fs::write(&path, source).expect("write derived lua in the process temp dir");
    path
}

fn with_direct_rawlen_replaced(fixture_name: &str, replacement: &str) -> String {
    let frozen = std::fs::read_to_string(fixture(fixture_name)).expect("read frozen lua");
    let derived = frozen.replacen("  return rawlen(weak)\n", replacement, 1);
    assert_ne!(
        derived, frozen,
        "{fixture_name} did not contain the direct rawlen return"
    );
    derived
}

fn rawlen_import_count(imports: &[String]) -> usize {
    imports
        .iter()
        .filter(|name| name.as_str() == candidate::RAW_LEN)
        .count()
}

fn assert_one_rawlen_while_callee_then_retire(arm: &Arm) {
    assert_eq!(rawlen_import_count(&arm.imports), 1);
    let rawlen_at = arm
        .steps
        .iter()
        .position(|step| matches!(step, candidate::HostStep::RawLen { .. }))
        .expect("RAW_LEN did not run");
    let finish_at = arm
        .steps
        .iter()
        .position(|step| matches!(step, candidate::HostStep::FinishReturn { .. }))
        .expect("FINISH_RETURN did not run");
    let retire_at = arm
        .steps
        .iter()
        .position(|step| matches!(step, candidate::HostStep::RetireCallee { .. }))
        .expect("RETIRE_CALLEE did not run");
    assert!(
        rawlen_at < finish_at && finish_at < retire_at,
        "host order was not RAW_LEN then FINISH_RETURN then RETIRE_CALLEE: {:?}",
        arm.steps
    );
    assert_eq!(
        arm.steps
            .iter()
            .filter(|step| matches!(step, candidate::HostStep::RawLen { .. }))
            .count(),
        1,
        "RAW_LEN ran more than once: {:?}",
        arm.steps
    );
    let candidate::HostStep::RawLen { frame: Some(frame) } = arm.steps[rawlen_at] else {
        panic!(
            "RAW_LEN ran after the callee frame had left: {:?}",
            arm.steps
        );
    };
    match arm.steps[finish_at] {
        candidate::HostStep::FinishReturn { frame_alive: true } => {}
        other => panic!("FINISH_RETURN saw no live callee frame: {other:?}"),
    }
    match arm.steps[retire_at] {
        candidate::HostStep::RetireCallee {
            left: true,
            retired: Some(retired),
            frame_after: None,
        } => assert_eq!(retired, frame, "retired a different frame than RAW_LEN saw"),
        other => panic!("callee frame was not retired: {other:?}"),
    }
    assert!(
        !arm.trace_truncated,
        "observation trace truncated a three-event file arm: {:?}",
        arm.steps
    );
    assert!(arm.callee_left, "witness did not record callee retirement");
    assert_eq!(
        arm.frame_after, None,
        "root frame still current after the arm"
    );
}

/// Original file pair. The parent lowerer stops at the function-tail call
/// before Core compile or bind. A passing run returns one float, collects
/// only the collect arm, and leaves the callee frame retired.
#[test]
fn file_entry_function_rawlen_collects_weak_tail_and_omitted_keeps_both() {
    let collect_path = fixture("file-entry-weak-collect.lua");
    let omitted_path = fixture("file-entry-weak-collect-omitted.lua");
    assert_production_is_not_candidate(&collect_path);
    assert_production_is_not_candidate(&omitted_path);

    let collected = run_observed(&collect_path);
    let omitted = run_observed(&omitted_path);

    assert_eq!(one_float(&collected.stack), 1.0);
    assert_eq!(one_float(&omitted.stack), 2.0);
    assert_eq!(rawlen_import_count(&collected.imports), 1);
    assert_eq!(rawlen_import_count(&omitted.imports), 1);
    assert!(
        collected
            .imports
            .iter()
            .any(|name| name == candidate::COLLECT)
    );
    assert!(
        !omitted
            .imports
            .iter()
            .any(|name| name == candidate::COLLECT),
        "omitted arm imported collect"
    );

    assert_eq!(collected.collections, 1);
    assert_eq!(omitted.collections, 0);
    assert_eq!(collected.notes.len(), 1);
    assert!(omitted.notes.is_empty());
    let note = &collected.notes[0];
    assert_eq!(note.swept, 1);
    assert_eq!(note.live_nodes, 3);
    assert_eq!(note.marked_nodes, 3);
    assert_eq!(collected.live_nodes_after, 3);
    assert_eq!(omitted.live_nodes_after, 4);
    assert_eq!(collected.issued_alive_at_collect, vec![true]);

    // Function locals are rooted. The weak-only anonymous tail is not one of
    // those roots; the length and the swept node are its live/dead evidence.
    assert_eq!(collected.issued, 3);
    assert_eq!(omitted.issued, 3);
    assert_one_rawlen_while_callee_then_retire(&collected);
    assert_one_rawlen_while_callee_then_retire(&omitted);
}

/// Same frozen bodies, except the length is stored and the name is returned.
/// That path already lowers. It is not the direct-return RED.
#[test]
fn file_entry_function_rawlen_local_store_returns_same_lengths() {
    let collect_path = derived_lua(
        "local-store-collect",
        &with_direct_rawlen_replaced(
            "file-entry-weak-collect.lua",
            "  local measured = rawlen(weak)\n  return measured\n",
        ),
    );
    let omitted_path = derived_lua(
        "local-store-omitted",
        &with_direct_rawlen_replaced(
            "file-entry-weak-collect-omitted.lua",
            "  local measured = rawlen(weak)\n  return measured\n",
        ),
    );
    let collected = run_observed(&collect_path);
    let omitted = run_observed(&omitted_path);
    let _ = std::fs::remove_file(&collect_path);
    let _ = std::fs::remove_file(&omitted_path);

    assert_eq!(one_float(&collected.stack), 1.0);
    assert_eq!(one_float(&omitted.stack), 2.0);
    assert_eq!(collected.collections, 1);
    assert_eq!(omitted.collections, 0);
    assert_eq!(collected.notes.len(), 1);
    assert!(omitted.notes.is_empty());
    assert_one_rawlen_while_callee_then_retire(&collected);
    assert_one_rawlen_while_callee_then_retire(&omitted);
}

/// Parentheses around the whole call are still the one builtin, not a new
/// return expression.
#[test]
fn file_entry_parenthesized_rawlen_return_is_one_float() {
    let collect_path = derived_lua(
        "paren-collect",
        &with_direct_rawlen_replaced("file-entry-weak-collect.lua", "  return (rawlen(weak))\n"),
    );
    let omitted_path = derived_lua(
        "paren-omitted",
        &with_direct_rawlen_replaced(
            "file-entry-weak-collect-omitted.lua",
            "  return (rawlen(weak))\n",
        ),
    );
    let collected = run_observed(&collect_path);
    let omitted = run_observed(&omitted_path);
    let _ = std::fs::remove_file(&collect_path);
    let _ = std::fs::remove_file(&omitted_path);

    assert_eq!(one_float(&collected.stack), 1.0);
    assert_eq!(one_float(&omitted.stack), 2.0);
    assert_eq!(collected.collections, 1);
    assert_eq!(omitted.collections, 0);
    assert_one_rawlen_while_callee_then_retire(&collected);
    assert_one_rawlen_while_callee_then_retire(&omitted);
}

/// A lexical binding hides the builtin. This slice refuses that return. It
/// does not run the bound name as a general callable.
#[test]
fn file_entry_shadowed_rawlen_return_does_not_call_builtin() {
    let path = derived_lua(
        "shadowed",
        "local function sample()\n  local weak = {}\n  local rawlen = weak\n  return rawlen(weak)\nend\nreturn sample()\n",
    );
    let error = match vm::compile_source_file_with_options(&path, candidate_options()) {
        Ok(_) => panic!("bound rawlen compiled as the builtin"),
        Err(err) => format!("{err:?}"),
    };
    let _ = std::fs::remove_file(&path);
    assert!(
        error.contains("Lua expression not lowered yet"),
        "bound rawlen did not use the existing unsupported branch: {error}"
    );
    assert!(
        error.contains("line: 4"),
        "refusal was not the return of the bound name: {error}"
    );
    assert!(
        !error.contains(candidate::RAW_LEN),
        "bound rawlen still selected the builtin import: {error}"
    );
}

/// Chunk `return rawlen("\\255\\0a")` through the candidate file plugin.
///
/// The length is three bytes. This probe does not install a heap, a
/// `ReturnWitness`, or the host-step trace, and it does not call `stats` or
/// `with_heap`. Those helpers would create the heap the assertion is about.
fn string_rawlen_file() -> PathBuf {
    derived_lua("string-rawlen", "return rawlen(\"\\255\\0a\")\n")
}

fn bind_exact_without_scope_state(path: &Path) -> (vm::Vm, Vec<String>) {
    let compiled = compile_file(path);
    let imports = import_names(&compiled.program);
    assert_empty_registry_does_not_bind(&compiled.program);
    let mut vm = vm::Vm::new(compiled.program);
    bind_exact(&mut vm);
    assert!(
        vm.host_context().scope_state::<heap::LuaHeap>().is_none(),
        "bind installed a heap before guest run"
    );
    assert!(
        vm.host_context()
            .scope_state::<candidate::ReturnWitness>()
            .is_none(),
        "bind installed a witness before guest run"
    );
    (vm, imports)
}

fn assert_one_rawlen_float(imports: &[String], stack: &[Value], number: f64) {
    assert_eq!(rawlen_import_count(imports), 1, "imports: {imports:?}");
    assert_eq!(stack, &[Value::Float(number)]);
}

/// Parent observation creates scope state that was absent before the run.
/// The fixed path leaves both options empty after a real `RAW_LEN`.
#[test]
fn rawlen_observation_string_file_leaves_heap_and_witness_absent() {
    let path = string_rawlen_file();
    let (mut vm, imports) = bind_exact_without_scope_state(&path);
    let status = vm
        .run()
        .unwrap_or_else(|err| panic!("string rawlen run failed: {err}"));
    assert_eq!(status, VmStatus::Halted);
    let stack = vm.stack().to_vec();
    let heap_present = vm.host_context().scope_state::<heap::LuaHeap>().is_some();
    let witness_present = vm
        .host_context()
        .scope_state::<candidate::ReturnWitness>()
        .is_some();
    let _ = std::fs::remove_file(&path);

    assert_one_rawlen_float(&imports, &stack, 3.0);
    assert!(
        vm.host_context()
            .scope_state::<candidate::HostStepTrace>()
            .is_none(),
        "string rawlen installed the opt-in trace"
    );
    assert!(
        !heap_present && !witness_present,
        "string rawlen installed scope state that was not there before the run: heap={heap_present} witness={witness_present}"
    );
}

/// A witness installed by the test is not a license to append host steps.
/// String `rawlen` also must not create the heap just to read a frame.
#[test]
fn rawlen_observation_installed_witness_does_not_log_string_steps() {
    let path = string_rawlen_file();
    let (mut vm, imports) = bind_exact_without_scope_state(&path);
    vm.host_context()
        .scope_state_or_insert_with(candidate::ReturnWitness::default)
        .expect("install legacy witness");
    let status = vm
        .run()
        .unwrap_or_else(|err| panic!("string rawlen run failed: {err}"));
    assert_eq!(status, VmStatus::Halted);
    let stack = vm.stack().to_vec();
    let witness = vm
        .host_context()
        .scope_state::<candidate::ReturnWitness>()
        .expect("legacy witness")
        .clone();
    let heap_present = vm.host_context().scope_state::<heap::LuaHeap>().is_some();
    let _ = std::fs::remove_file(&path);

    assert_one_rawlen_float(&imports, &stack, 3.0);
    assert!(
        vm.host_context()
            .scope_state::<candidate::HostStepTrace>()
            .is_none(),
        "string rawlen installed the opt-in trace beside the legacy witness"
    );
    assert!(
        witness.host_steps.is_empty(),
        "string rawlen appended unbounded host steps: {:?}",
        witness.host_steps
    );
    assert!(
        !heap_present,
        "string rawlen created a heap while a legacy witness was already installed"
    );
}

/// Table `rawlen` needs the heap for the raw border. That heap is the table
/// operation, not an observation side effect, so the old witness stays absent.
#[test]
fn rawlen_observation_table_file_does_not_install_witness() {
    let path = derived_lua("table-rawlen", "return rawlen({})\n");
    let (mut vm, imports) = bind_exact_without_scope_state(&path);
    let status = vm
        .run()
        .unwrap_or_else(|err| panic!("table rawlen run failed: {err}"));
    assert_eq!(status, VmStatus::Halted);
    let stack = vm.stack().to_vec();
    let heap_present = vm.host_context().scope_state::<heap::LuaHeap>().is_some();
    let witness_present = vm
        .host_context()
        .scope_state::<candidate::ReturnWitness>()
        .is_some();
    let _ = std::fs::remove_file(&path);

    assert_one_rawlen_float(&imports, &stack, 0.0);
    assert!(
        heap_present,
        "table rawlen did not keep the heap its border read needs"
    );
    assert!(
        !witness_present,
        "table rawlen installed a witness while recording the border"
    );
    assert!(
        vm.host_context()
            .scope_state::<candidate::HostStepTrace>()
            .is_none(),
        "table rawlen installed the opt-in trace"
    );
}

/// Function-tail string `rawlen` still finishes and retires through the
/// existing witness fields. Those three events must not fall back to the
/// unbounded `host_steps` log when the trace is not installed.
#[test]
fn rawlen_observation_function_string_does_not_append_witness_steps() {
    let path = derived_lua(
        "function-string-rawlen",
        "local function sample()\n  return rawlen(\"\\255\\0a\")\nend\nreturn sample()\n",
    );
    let (mut vm, imports) = bind_exact_without_scope_state(&path);
    vm.host_context()
        .scope_state_or_insert_with(candidate::ReturnWitness::default)
        .expect("install legacy witness");
    let status = vm
        .run()
        .unwrap_or_else(|err| panic!("function string rawlen run failed: {err}"));
    assert_eq!(status, VmStatus::Halted);
    let stack = vm.stack().to_vec();
    let witness = vm
        .host_context()
        .scope_state::<candidate::ReturnWitness>()
        .expect("legacy witness")
        .clone();
    let _ = std::fs::remove_file(&path);

    assert_one_rawlen_float(&imports, &stack, 3.0);
    assert!(
        vm.host_context()
            .scope_state::<candidate::HostStepTrace>()
            .is_none(),
        "function rawlen installed the opt-in trace"
    );
    assert!(
        witness.host_steps.is_empty(),
        "function rawlen appended unbounded host steps without a trace: {:?} callee_left={}",
        witness.host_steps,
        witness.callee_left
    );
}

fn install_trace(vm: &mut vm::Vm) {
    vm.host_context()
        .scope_state_or_insert_with(candidate::HostStepTrace::default)
        .expect("install host step trace");
}

fn copied_trace(vm: &mut vm::Vm) -> candidate::HostStepTrace {
    let host = vm.host_context();
    *host
        .scope_state::<candidate::HostStepTrace>()
        .expect("host step trace")
}

fn trace_prefix(trace: &candidate::HostStepTrace) -> Vec<candidate::HostStep> {
    trace
        .steps
        .iter()
        .take(usize::from(trace.len))
        .copied()
        .flatten()
        .collect()
}

fn assert_scope_has_neither_heap_nor_witness(vm: &mut vm::Vm) {
    assert!(
        vm.host_context().scope_state::<heap::LuaHeap>().is_none(),
        "string rawlen installed a heap"
    );
    assert!(
        vm.host_context()
            .scope_state::<candidate::ReturnWitness>()
            .is_none(),
        "string rawlen installed a witness"
    );
}

/// Opt-in trace, no heap and no old witness. The string has no frame, so the
/// recorded frame is absent. This does not call `stats` or `with_heap`.
#[test]
fn rawlen_observation_string_trace_records_absent_frame() {
    let path = string_rawlen_file();
    let (mut vm, imports) = bind_exact_without_scope_state(&path);
    install_trace(&mut vm);
    let status = vm
        .run()
        .unwrap_or_else(|err| panic!("traced string rawlen run failed: {err}"));
    assert_eq!(status, VmStatus::Halted);
    let stack = vm.stack().to_vec();
    let trace = copied_trace(&mut vm);
    assert_scope_has_neither_heap_nor_witness(&mut vm);
    let _ = std::fs::remove_file(&path);

    assert_one_rawlen_float(&imports, &stack, 3.0);
    assert!(!trace.truncated, "one rawlen truncated the trace");
    assert_eq!(
        trace_prefix(&trace),
        vec![candidate::HostStep::RawLen { frame: None }]
    );
}

fn repeated_string_rawlen_source(calls: usize) -> String {
    let mut source = String::new();
    for index in 1..=calls {
        source.push_str(&format!("local n{index} = rawlen(\"\\255\\0a\")\n"));
    }
    source.push_str(&format!("return n{calls}\n"));
    source
}

/// More real `RAW_LEN` calls than the fixed buffer. The prefix stays, the
/// flag records the drop, and the last length is still the guest result.
#[test]
fn rawlen_observation_string_trace_keeps_prefix_when_calls_exceed_capacity() {
    let calls = candidate::HOST_STEP_TRACE_CAP + 1;
    let path = derived_lua(
        "string-rawlen-over-cap",
        &repeated_string_rawlen_source(calls),
    );
    let (mut vm, imports) = bind_exact_without_scope_state(&path);
    install_trace(&mut vm);
    let status = vm
        .run()
        .unwrap_or_else(|err| panic!("over-cap string rawlen run failed: {err}"));
    assert_eq!(status, VmStatus::Halted);
    let stack = vm.stack().to_vec();
    let trace = copied_trace(&mut vm);
    assert_scope_has_neither_heap_nor_witness(&mut vm);
    let _ = std::fs::remove_file(&path);

    assert_eq!(rawlen_import_count(&imports), 1, "imports: {imports:?}");
    assert_eq!(stack, &[Value::Float(3.0)]);
    assert!(trace.truncated, "calls above the cap did not set the flag");
    assert_eq!(usize::from(trace.len), candidate::HOST_STEP_TRACE_CAP);
    let prefix = trace_prefix(&trace);
    assert_eq!(prefix.len(), candidate::HOST_STEP_TRACE_CAP);
    assert!(
        prefix
            .iter()
            .all(|step| matches!(step, candidate::HostStep::RawLen { frame: None })),
        "prefix was not the first string rawlen steps: {prefix:?}"
    );
}

fn repeated_function_rawlen_source(calls: usize) -> String {
    let mut body = String::from("local function sample()\n  local anchor = {}\n");
    for index in 1..=calls {
        body.push_str(&format!("  local n{index} = rawlen(\"\\255\\0a\")\n"));
    }
    body.push_str(&format!("  return n{calls}\nend\nreturn sample()\n"));
    body
}

/// The same buffer receives finish and retire. Past the cap, the prefix is
/// the early `RAW_LEN` steps, not a ring that would still hold those two.
#[test]
fn rawlen_observation_function_trace_drops_later_events_after_prefix() {
    let calls = candidate::HOST_STEP_TRACE_CAP + 1;
    let path = derived_lua(
        "function-rawlen-over-cap",
        &repeated_function_rawlen_source(calls),
    );
    let (mut vm, imports) = bind_exact_without_scope_state(&path);
    install_trace(&mut vm);
    let status = vm
        .run()
        .unwrap_or_else(|err| panic!("over-cap function rawlen run failed: {err}"));
    assert_eq!(status, VmStatus::Halted);
    let stack = vm.stack().to_vec();
    let trace = copied_trace(&mut vm);
    let _ = std::fs::remove_file(&path);

    assert_eq!(rawlen_import_count(&imports), 1, "imports: {imports:?}");
    assert_eq!(stack, &[Value::Float(3.0)]);
    assert!(trace.truncated);
    let prefix = trace_prefix(&trace);
    assert_eq!(prefix.len(), candidate::HOST_STEP_TRACE_CAP);
    assert!(
        prefix
            .iter()
            .all(|step| matches!(step, candidate::HostStep::RawLen { frame: Some(_) })),
        "prefix kept a later finish or retire instead of the first rawlen steps: {prefix:?}"
    );
}

#[test]
fn terminal_collect_refuses_live_table_locals() {
    use pd_vm_compat_frontends::strict_lua_compile_options;

    for (label, args) in [("explicit", "'collect'"), ("omitted", ""), ("nil", "nil")] {
        let source = format!("local held = {{}}\nreturn collectgarbage({args})\n");
        let path = derived_lua(&format!("terminal-collect-rooted-{label}"), &source);
        let result =
            vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap());
        std::fs::remove_file(&path).unwrap();
        let Err(error) = result else {
            panic!("terminal full collection admitted a live table local: {source}");
        };
        assert!(
            error
                .to_string()
                .contains("call not admitted as a return value"),
            "{source}: {error}"
        );
    }
}

#[test]
fn terminal_collect_explicit_returns_zero_and_collects() {
    assert_terminal_collect("strict-terminal-collect-explicit.lua");
}

#[test]
fn terminal_collect_omitted_returns_zero_and_collects() {
    assert_terminal_collect("strict-terminal-collect-omitted.lua");
}

#[test]
fn terminal_collect_nil_returns_zero_and_collects() {
    assert_terminal_collect("strict-terminal-collect-nil.lua");
}

#[test]
fn parenthesized_terminal_collect_keeps_current_frame_tables() {
    for mode in ["explicit", "omitted", "nil"] {
        let name = format!("strict-parenthesized-collect-{mode}.lua");
        assert_terminal_collect_graph(&name, true);

        let source = std::fs::read_to_string(fixture(&name)).unwrap();
        let (prefix, result) = source.trim_end().rsplit_once("return (").unwrap();
        let bare = format!("{prefix}return {}\n", result.strip_suffix(')').unwrap());
        let path = derived_lua(&format!("parenthesized-collect-bare-{mode}"), &bare);
        let result = vm::compile_source_file_with_options(
            &path,
            pd_vm_compat_frontends::strict_lua_compile_options().unwrap(),
        );
        std::fs::remove_file(path).unwrap();
        let Err(error) = result else {
            panic!("bare tail admitted the same live graph: {bare}");
        };
        assert!(
            error
                .to_string()
                .contains("call not admitted as a return value"),
            "{error}"
        );
    }
}

fn assert_terminal_collect(fixture_name: &str) {
    assert_terminal_collect_graph(fixture_name, false);
}

fn assert_terminal_collect_graph(fixture_name: &str, rooted: bool) {
    use crate::host_owner::{self, Collection};
    use pd_vm_compat_frontends::strict_lua_compile_options;
    use vm::{JitConfig, OpCode, ValueType, Vm, VmYieldReason};

    let program = vm::compile_source_file_with_options(
        fixture(fixture_name),
        strict_lua_compile_options().unwrap(),
    )
    .unwrap_or_else(|error| {
        panic!("{fixture_name} must compile through the source file entry: {error}")
    })
    .program;
    let mut ip = 0;
    let mut collect = None;
    while ip < program.code.len() {
        let op = OpCode::try_from(program.code[ip]).unwrap();
        let next = ip + 1 + op.operand_len();
        if op == OpCode::Call {
            let [lo, hi, argc] = program.code[ip + 1..next] else {
                panic!("bad call operands at {ip}");
            };
            if let Some(import) = program
                .imports
                .get(usize::from(u16::from_le_bytes([lo, hi])))
                && import.name == "lua_internal::collect"
            {
                assert_eq!(
                    (argc, import.arity, &import.return_type),
                    (1, 1, &ValueType::Float)
                );
                assert!(
                    collect.replace((ip, next)).is_none(),
                    "duplicate collect call"
                );
            }
        }
        ip = next;
    }
    let (before, after) = collect.expect("missing production full collection call");
    let mut vm = Vm::new_with_jit_config(
        program,
        JitConfig {
            enabled: false,
            ..JitConfig::default()
        },
    );
    let mut registry = HostFunctionRegistry::empty();
    host_owner::register(&mut registry).unwrap();
    registry.bind_vm_cached(&mut vm).unwrap();
    host_owner::install(&mut vm, Collection::Enabled).unwrap();
    vm.set_fuel_check_interval(1).unwrap();
    let stop_at = |vm: &mut Vm, target| {
        for _ in 0..256 {
            vm.set_fuel(1);
            assert_eq!(vm.run().unwrap(), VmStatus::Yielded);
            assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
            if vm.ip() == target {
                assert_eq!(vm.call_depth(), 0);
                return;
            }
        }
        panic!("did not reach instruction {target}");
    };
    stop_at(&mut vm, before);
    let [Value::Array(packet)] = vm.stack() else {
        panic!("expected one roots packet: {:?}", vm.stack());
    };
    let carriers = packet.as_slice().to_vec();
    let tables = heap::live_tables(&vm.host_context());
    let [weak, mode, held, orphan] = tables.as_slice() else {
        panic!("expected the original four issued table identities: {tables:?}");
    };
    if rooted {
        let identities: Vec<_> = carriers
            .iter()
            .map(|value| {
                host_owner::table_identity(&mut vm, value).expect("checked original table carrier")
            })
            .collect();
        let expected =
            [weak, mode, held].map(|table| (table.domain(), table.slot(), table.generation()));
        assert_eq!(identities, expected, "current-frame root packet");
        assert_eq!(
            heap::number_edge_watch(&vm.host_context(), *weak, 1.0)
                .unwrap()
                .value_slot,
            Some(held.slot())
        );
        assert_eq!(
            heap::number_edge_watch(&vm.host_context(), *weak, 2.0)
                .unwrap()
                .value_slot,
            Some(orphan.slot())
        );
    } else {
        assert!(carriers.is_empty(), "tail roots: {carriers:?}");
    }
    // Only non-owning identities survive when the VM resumes.
    drop(carriers);
    let stats = heap::stats(&mut vm.host_context()).unwrap();
    assert_eq!((stats.collections, stats.live_nodes), (0, 4));

    stop_at(&mut vm, after);
    assert_eq!(vm.stack(), &[Value::Float(0.0)]);
    {
        let mut host = vm.host_context();
        assert!(!heap::saved_sweep_tail(&mut host).unwrap());
        let stats = heap::stats(&mut host).unwrap();
        assert_eq!(
            (stats.collections, stats.live_nodes),
            (1, if rooted { 3 } else { 0 })
        );
        if rooted {
            assert_eq!(heap::live_tables(&host), [*weak, *mode, *held]);
            assert_eq!(
                heap::number_edge_watch(&host, *weak, 1.0)
                    .unwrap()
                    .value_slot,
                Some(held.slot())
            );
            // Weak clearing can preserve a cursor gap. The guest read must
            // return nil even if the physical key record remains.
            let heap = host.scope_state::<heap::LuaHeap>().unwrap();
            assert_eq!(heap.number_value(*weak, 2.0).unwrap(), Value::Null);
        }
    }
    vm.clear_fuel();
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Float(0.0)]);
    assert_eq!(heap::stats(&mut vm.host_context()).unwrap().collections, 1);
}

#[test]
fn terminal_large_step_returns_the_production_bool() {
    assert_terminal_large_step("strict-terminal-large-step.lua", Value::Float(1024.0));
}

#[test]
fn terminal_large_step_accepts_the_decimal_string_literal() {
    assert_terminal_large_step(
        "strict-terminal-large-step-string.lua",
        Value::string("1024"),
    );
}

#[test]
fn terminal_large_step_string_preserves_admission_boundaries() {
    use pd_vm_compat_frontends::strict_lua_compile_options;

    for (label, source, diagnostic) in [
        (
            "step-hex-string",
            "return collectgarbage('step', '0x400')",
            "call not admitted as a return value",
        ),
        (
            "step-leading-zero-string",
            "return collectgarbage('step', '01024')",
            "call not admitted as a return value",
        ),
        (
            "step-nonempty-chunk",
            "local t = {}\nreturn collectgarbage('step', '1024')",
            "call not admitted as a return value",
        ),
    ] {
        let path = derived_lua(label, source);
        let result =
            vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap());
        std::fs::remove_file(&path).unwrap();
        let Err(error) = result else {
            panic!("terminal step admitted {source:?}");
        };
        assert!(error.to_string().contains(diagnostic), "{source}: {error}");
    }
}

#[test]
fn terminal_large_step_admits_proven_decimal_amounts() {
    for amount in ["1", "2048", "2147483647"] {
        let source = format!("return collectgarbage('step', {amount})");
        let path = derived_lua(&format!("terminal-step-{amount}"), &source);
        let expected = Value::Float(amount.parse().unwrap());
        assert_terminal_large_step_at(&path, expected);
        std::fs::remove_file(&path).unwrap();
    }
}

#[test]
fn terminal_large_step_admits_the_decimal_string_2048() {
    let source = "return collectgarbage('step', '2048')";
    let path = derived_lua("terminal-step-string-2048", source);
    assert_terminal_large_step_at(&path, Value::string("2048"));
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn terminal_large_step_refuses_a_float_literal() {
    // `1024.0` is a decimal float, so the non-decimal gate does not see it.
    // Only an integer token reaches `proven_terminal_step_amount`, and the
    // return-admission gate then refuses the call rather than the float token.
    assert_unproven_step_spelling(
        "float",
        "return collectgarbage('step', 1024.0)",
        "1024.0",
        StepSpan::Call,
        "call not admitted as a return value",
    );
}

#[test]
fn terminal_large_step_refuses_a_hexadecimal_literal() {
    // `0x400` is not a decimal number. `plan_value` refuses it before
    // `proven_terminal_step_amount` can reject the spelling, so the diagnostic
    // span is the argument token and the shape is the earlier gate's.
    assert_unproven_step_spelling(
        "hex",
        "return collectgarbage('step', 0x400)",
        "0x400",
        StepSpan::Amount,
        "non-decimal number literal",
    );
}

#[test]
fn terminal_large_step_refuses_a_leading_zero_integer() {
    // `01024` stays an integer token. No earlier number gate names the leading
    // zero; the spelling proof rejects it and the return-admission gate
    // refuses the call.
    assert_unproven_step_spelling(
        "leading-zero",
        "return collectgarbage('step', 01024)",
        "01024",
        StepSpan::Call,
        "call not admitted as a return value",
    );
}

#[test]
fn terminal_large_step_refuses_a_plus_signed_decimal_string() {
    // The GC numeric-string parser strips a leading plus, so this string is a
    // legal step datum. The terminal proof does not treat `+1024` as
    // canonical, and the return-admission gate refuses the call.
    assert_unproven_step_spelling(
        "plus-string",
        "return collectgarbage('step', '+1024')",
        "'+1024'",
        StepSpan::Call,
        "call not admitted as a return value",
    );
}

#[test]
fn terminal_large_step_refuses_a_whitespace_padded_decimal_string() {
    // The GC numeric-string parser trims surrounding spaces, so this string is
    // a legal step datum. The terminal proof does not, and the return-admission
    // gate refuses the call.
    assert_unproven_step_spelling(
        "spaced-string",
        "return collectgarbage('step', ' 1024 ')",
        "' 1024 '",
        StepSpan::Call,
        "call not admitted as a return value",
    );
}

#[test]
fn terminal_large_step_refuses_unproven_amounts_at_plan_spans() {
    use pd_vm_compat_frontends::strict_lua_compile_options;

    let cases = [
        (
            "zero",
            "return collectgarbage('step', 0)",
            StepSpan::Call,
            "call not admitted as a return value",
        ),
        (
            "negative",
            "return collectgarbage('step', -1)",
            StepSpan::Amount,
            "negative collectgarbage argument",
        ),
        (
            "name",
            "return collectgarbage('step', n)",
            StepSpan::Amount,
            "global name value",
        ),
        (
            "arithmetic",
            "return collectgarbage('step', 1 + 1)",
            StepSpan::Amount,
            "value expression",
        ),
        (
            "shadowed",
            "local collectgarbage = {}\nreturn collectgarbage('step', 1024)",
            StepSpan::Callee,
            "ShadowedBuiltin",
        ),
        (
            "above-max",
            "return collectgarbage('step', 2147483648)",
            StepSpan::Call,
            "call not admitted as a return value",
        ),
    ];
    for (label, source, which, diagnostic) in cases {
        let (start, end) = terminal_step_span(source, which);
        let path = derived_lua(&format!("terminal-step-refuse-{label}"), source);
        let result =
            vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap());
        std::fs::remove_file(&path).unwrap();
        let Err(error) = result else {
            panic!("terminal step admitted {source:?}");
        };
        let message = error.to_string();
        let span = format!("Plan refusal at bytes {start}..{end} ");
        assert!(
            message.contains(&span),
            "{source}\n{message}\nexpected {span}"
        );
        assert!(message.contains(diagnostic), "{source}\n{message}");
    }
}

enum StepSpan {
    Call,
    Amount,
    Callee,
}

/// The refused node's span, taken from the fixture bytes rather than a
/// hardcoded offset.
fn terminal_step_span(source: &str, which: StepSpan) -> (usize, usize) {
    match which {
        StepSpan::Call => {
            let start = source.rfind("collectgarbage").expect("call");
            let end = source[start..].find(')').expect("call end") + start + 1;
            (start, end)
        }
        StepSpan::Amount => {
            let marker = "collectgarbage('step', ";
            let start = source.rfind(marker).expect("amount") + marker.len();
            let end = source[start..].find(')').expect("amount end") + start;
            (start, end)
        }
        StepSpan::Callee => {
            let start = source.rfind("collectgarbage").expect("callee");
            (start, start + "collectgarbage".len())
        }
    }
}

/// Plan-phase refusal of one terminal step spelling.
///
/// `spelling` is the argument text in `source`, including quotes when the
/// argument is a string literal. Its span is derived from those bytes. When an
/// earlier gate refuses the argument, that span is the diagnostic span;
/// otherwise the return-admission gate reports the call, which must cover it.
fn assert_unproven_step_spelling(
    label: &str,
    source: &str,
    spelling: &str,
    refused: StepSpan,
    diagnostic: &str,
) {
    use pd_vm_compat_frontends::strict_lua_compile_options;

    let argument = terminal_step_span(source, StepSpan::Amount);
    assert_eq!(
        &source[argument.0..argument.1],
        spelling,
        "argument span must come from the source bytes"
    );
    let (start, end) = match refused {
        StepSpan::Amount => {
            let span = terminal_step_span(source, refused);
            assert_eq!(span, argument);
            span
        }
        StepSpan::Call => {
            let (start, end) = terminal_step_span(source, refused);
            assert!(
                start < argument.0 && argument.1 < end,
                "call span {start}..{end} must cover the argument {argument:?}"
            );
            (start, end)
        }
        StepSpan::Callee => panic!("a spelling refusal is not a callee span"),
    };
    let path = derived_lua(&format!("terminal-step-refuse-{label}"), source);
    let result = vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap());
    std::fs::remove_file(&path).unwrap();
    let Err(error) = result else {
        panic!("terminal step admitted {source:?}");
    };
    let message = error.to_string();
    // These fixtures are one physical line, so the reported column is the
    // byte offset plus one.
    let column = start + 1;
    let expected = format!(
        "Plan refusal at bytes {start}..{end} (line 1, column {column}): \
         UnsupportedExpression {{ shape: \"{diagnostic}\" }}"
    );
    assert!(
        message.starts_with(&expected),
        "{source}\n{message}\nexpected {expected}"
    );
}

fn assert_terminal_large_step(fixture_name: &str, expected_data: Value) {
    assert_terminal_large_step_at(&fixture(fixture_name), expected_data);
}

fn assert_terminal_large_step_at(path: &Path, expected_data: Value) {
    use pd_vm_compat_frontends::{
        LuaCollection, install_lua_runtime, register_lua_hosts, strict_lua_compile_options,
    };
    use vm::{JitConfig, OpCode, ValueType, Vm, VmYieldReason};

    let compiled =
        vm::compile_source_file_with_options(path, strict_lua_compile_options().unwrap())
            .expect("terminal step source file must compile");
    let program = compiled.program;
    // The 1024 integer and its decimal string keep the artifact captured
    // before this amount range was widened.
    if expected_data == Value::Float(1024.0) || expected_data == Value::string("1024") {
        assert_eq!(
            program.code.as_slice(),
            &[2, 0, 0, 0, 0, 17, 165, 255, 0, 17, 0, 0, 2, 17, 1, 0, 1, 1]
        );
        assert_eq!(
            program.constants.as_slice(),
            std::slice::from_ref(&expected_data)
        );
    }
    let mut ip = 0;
    let mut step = None;
    while ip < program.code.len() {
        let op = OpCode::try_from(program.code[ip]).unwrap();
        let next = ip + 1 + op.operand_len();
        if op == OpCode::Call {
            let [lo, hi, arity] = program.code[ip + 1..next] else {
                panic!("bad call operands at {ip}");
            };
            if let Some(import) = program
                .imports
                .get(usize::from(u16::from_le_bytes([lo, hi])))
                && import.name == "lua_internal::collectgarbage_step"
            {
                assert_eq!(
                    (arity, import.arity, &import.return_type),
                    (2, 2, &ValueType::Bool)
                );
                assert!(step.replace((ip, next)).is_none(), "duplicate step call");
            }
        }
        ip = next;
    }
    let (before, after) = step.expect("missing production step call");
    let mut vm = Vm::new_with_jit_config(
        program.with_local_count(compiled.locals),
        JitConfig {
            enabled: false,
            ..JitConfig::default()
        },
    );
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).unwrap();
    registry.bind_vm_cached(&mut vm).unwrap();
    install_lua_runtime(&mut vm, LuaCollection::Enabled).unwrap();
    vm.set_fuel_check_interval(1).unwrap();
    let mut stop_at = |target| {
        for _ in 0..128 {
            vm.set_fuel(1);
            assert_eq!(
                LuaCollection::run_vm(&mut vm, None).unwrap(),
                VmStatus::Yielded
            );
            assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
            if vm.ip() == target {
                assert_eq!(vm.call_depth(), 0);
                return vm.stack().to_vec();
            }
        }
        panic!("did not reach instruction {target}");
    };
    let operands = stop_at(before);
    let [data, Value::Array(roots)] = operands.as_slice() else {
        panic!("unexpected step operands: {operands:?}");
    };
    assert_eq!(*data, expected_data);
    assert!(roots.is_empty());
    drop(operands);
    let result = stop_at(after);
    assert_eq!(result, [Value::Bool(true)]);
    vm.set_fuel(1_024);
    assert_eq!(
        LuaCollection::run_vm(&mut vm, None).unwrap(),
        VmStatus::Halted
    );
    assert_eq!(vm.stack(), result, "return must preserve the host Boolean");
}

/// Carrier B witnesses. Real `.lua` goes through the production strict plugin,
/// Core, and the VM. The heap is the compat-private `LuaHeap` installed by
/// `scope_state_or_insert_with` and reached only through the existing typed
/// host. There is no second carrier probe.
mod carrier_b {
    use super::fixture;
    use super::heap::{self, HeapStats, LuaHeap, ScanMeter, TableRef};
    use super::super::host_owner::{self, Collection};
    use std::path::Path;
    use vm::{JitConfig, Program, SourceFlavor, Value, Vm, VmError, VmStatus};

    const SEED_FRAGMENT: &str = "\
local weak = setmetatable({}, { __mode = \"v\" })
local function seed()
  local t = {}
  t.self = t
  weak[1] = t
end
seed()
collectgarbage(\"collect\")
assert(weak[1] == nil)
";

    const ADMITTED_WEAK_VALUE_CYCLE: &str = "\
local weak = {}
local mode = {}
local strong = {}
mode.__mode = \"v\"
setmetatable(weak, mode)
do
    local orphan = {}
    orphan.self = orphan
    weak[1] = orphan
    local held = {}
    held.self = held
    strong[1] = held
end
collectgarbage(\"collect\")
return rawget(weak, 1) == nil and rawget(strong, 1) ~= nil and 1 or 0
";

    const STAGED_ARGUMENT: &str = "\
local weak = {}
local mode = {}
mode.__mode = 'v'
setmetatable(weak, mode)
do
  local target = {}
  local child = {}
  local orphan = {}
  target.child = child
  weak[1] = target
  weak[2] = child
  weak[3] = orphan
  weak['1'] = 7
  weak.note = 7
end
local function sweep()
  collectgarbage('collect')
  return nil
end
setmetatable(rawget(weak, 1), (sweep()))
collectgarbage('collect')
return 41
";

    fn compile_source(source: &str) -> Result<Program, String> {
        match vm::compile_source_with_flavor_and_options(
            source,
            SourceFlavor::Lua,
            pd_vm_compat_frontends::strict_lua_compile_options().expect("strict options"),
        ) {
            Ok(compiled) => Ok(compiled.program.with_local_count(compiled.locals)),
            Err(error) => Err(error.to_string()),
        }
    }

    fn compile_file(path: &Path) -> Program {
        let compiled = vm::compile_source_file_with_options(
            path,
            pd_vm_compat_frontends::strict_lua_compile_options().expect("strict options"),
        )
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        compiled.program.with_local_count(compiled.locals)
    }

    fn bind(program: Program) -> Vm {
        let mut vm = Vm::new_with_jit_config(
            program,
            JitConfig {
                enabled: false,
                ..JitConfig::default()
            },
        );
        let mut registry = vm::HostFunctionRegistry::empty();
        host_owner::register(&mut registry).expect("typed host");
        registry.bind_vm_cached(&mut vm).expect("bind host");
        host_owner::install(&mut vm, Collection::Enabled).expect("install heap");
        vm.clear_fuel();
        vm
    }

    fn run_program(program: Program) -> Vm {
        let mut vm = bind(program);
        let status = Collection::run_vm(&mut vm, None).unwrap_or_else(|error| {
            panic!("production run failed: {error:?}");
        });
        assert_eq!(status, VmStatus::Halted, "stack: {:?}", vm.stack());
        vm
    }

    fn run_source(source: &str) -> Vm {
        run_program(compile_source(source).unwrap_or_else(|error| panic!("{error}")))
    }

    fn stats(vm: &mut Vm) -> HeapStats {
        heap::stats(&mut vm.host_context()).expect("heap stats")
    }

    fn meter(vm: &mut Vm) -> ScanMeter {
        vm.host_context()
            .scope_state::<LuaHeap>()
            .expect("carrier heap")
            .scan_meter()
    }

    fn live(vm: &mut Vm) -> Vec<TableRef> {
        heap::live_tables(&vm.host_context())
    }

    fn assert_real_collection(vm: &mut Vm) {
        let stats = stats(vm);
        let meter = meter(vm);
        assert!(
            stats.collections >= 1,
            "collection counter did not move: {stats:?}"
        );
        assert!(
            stats.live_nodes < stats.peak_nodes,
            "live nodes did not drop below the high water: {stats:?}"
        );
        assert!(
            meter.mark_passes > 0 || meter.node_slot_visits > 0,
            "no mark/sweep scan was metered: {meter:?}"
        );
        assert_eq!(
            heap::pending_finalizer_count(&mut vm.host_context()).expect("finalizer queue"),
            0,
            "an ordinary table collection must not queue a finalizer"
        );
    }

    #[test]
    fn object_key_write_is_visible_through_the_original_and_its_alias() {
        let mut vm = run_program(compile_file(&fixture("strict-object-key/original.lua")));
        assert_eq!(vm.stack(), &[Value::string("original-value")]);
        let original_stats = stats(&mut vm);
        assert!(original_stats.live_nodes >= 2, "owner and key must be heap nodes: {original_stats:?}");
        let tables = live(&mut vm);
        assert!(tables.len() >= 2);
        assert!(tables.iter().all(|table| table.domain() == tables[0].domain()));

        let mut alias = run_program(compile_file(&fixture("strict-object-key/alias-original.lua")));
        assert_eq!(alias.stack(), &[Value::string("original-value")]);
        let alias_stats = stats(&mut alias);
        assert!(
            alias_stats.live_nodes >= 2,
            "owner and aliased key must be heap nodes: {alias_stats:?}"
        );
        let alias_tables = live(&mut alias);
        assert!(alias_tables.len() >= 2);
        assert!(alias_tables.iter().all(|table| table.domain() == alias_tables[0].domain()));
    }

    /// A local named `_ENV` makes `rawget` a field of that environment, so the
    /// object-key alias seal declines and the ordinary planner keeps its alias
    /// refusal. The plan message cites the initializer name. The entry then
    /// reports the first line of that statement. Both spans come from the
    /// rewritten fixture bytes.
    #[test]
    fn object_key_alias_with_local_env_keeps_the_alias_refusal() {
        let fixture = std::fs::read_to_string(fixture("strict-object-key/alias-original.lua"))
            .expect("alias fixture");
        assert_eq!(
            fixture.matches("absent").count(),
            1,
            "absent must be the one unused local"
        );
        let source = fixture.replacen("absent", "_ENV", 1);
        let marker = "= original";
        let start = source.find(marker).expect("alias initializer") + "= ".len();
        let end = start + "original".len();
        assert_eq!(&source[start..end], "original");
        let line_start = source[..start]
            .rfind('\n')
            .map(|index| index + 1)
            .unwrap_or(0);
        let line_end = source[start..]
            .find('\n')
            .map(|offset| start + offset)
            .unwrap_or(source.len());
        let error = match vm::compile_source_with_flavor_and_options(
            &source,
            SourceFlavor::Lua,
            pd_vm_compat_frontends::strict_lua_compile_options().expect("strict options"),
        ) {
            Ok(_) => panic!("local _ENV must not take the object-key alias seal"),
            Err(error) => error,
        };
        let parse = match error {
            vm::SourcePathError::Source(vm::SourceError::Parse(parse))
            | vm::SourcePathError::SourceWithMap {
                error: vm::SourceError::Parse(parse),
                ..
            } => parse,
            other => panic!("expected a plan refusal, got {other:?}"),
        };
        let span_text = format!("Plan refusal at bytes {start}..{end} ");
        assert!(
            parse.message.starts_with(&span_text),
            "{source}\n{}",
            parse.message
        );
        assert!(
            parse.message.contains(
                "UnsupportedExpression { shape: \"local initializer aliases another local\" }"
            ),
            "{source}\n{}",
            parse.message
        );
        let span = parse.span.expect("plan span");
        assert_eq!(span.lo, line_start, "{source}\n{}", parse.message);
        assert_eq!(span.hi, line_end, "{source}\n{}", parse.message);
        assert_eq!(
            parse.line,
            source[..start].matches('\n').count() + 1,
            "{source}"
        );
    }

    #[test]
    fn weak_value_self_cycle_collects_while_keep_alive_survives() {
        let mut vm = run_source(ADMITTED_WEAK_VALUE_CYCLE);
        assert_eq!(
            vm.stack(),
            &[Value::Float(1.0)],
            "weak[1] must be nil and the strong keep-alive must remain"
        );
        assert_real_collection(&mut vm);
        let surviving = live(&mut vm);
        assert!(
            !surviving.is_empty(),
            "the keep-alive table must still be a live heap node"
        );
    }

    #[test]
    fn plan_seed_fragment_fails_in_the_planner_not_the_heap() {
        let error = compile_source(SEED_FRAGMENT).expect_err("exact seed fragment");
        assert!(
            error.contains("Plan refusal") || error.contains("Parse"),
            "the seed fragment must fail before the carrier, not inside the heap: {error}"
        );
        assert!(
            !error.contains("lua heap"),
            "a planner refusal must not be reported as a heap fault: {error}"
        );
    }

    #[test]
    fn staged_argument_stays_valid_across_the_child_collection() {
        let mut vm = run_source(STAGED_ARGUMENT);
        assert_eq!(vm.stack(), &[Value::Float(41.0)]);
        let stats = stats(&mut vm);
        assert!(
            stats.collections >= 2,
            "the child collect and the later source collect must both be recorded: {stats:?}"
        );
        assert!(
            stats.live_nodes < stats.peak_nodes,
            "the unrooted orphan must be reclaimed, not merely reset: {stats:?}"
        );
        assert!(meter(&mut vm).mark_passes > 0, "the child collect must scan");
    }

    #[test]
    fn reset_and_a_second_vm_do_not_share_collected_objects() {
        let mut first = run_source(ADMITTED_WEAK_VALUE_CYCLE);
        assert_real_collection(&mut first);
        let first_live = live(&mut first);
        assert!(!first_live.is_empty());
        let first_domain = first_live[0].domain();

        let mut second = run_source(ADMITTED_WEAK_VALUE_CYCLE);
        let second_live = live(&mut second);
        assert!(!second_live.is_empty());
        assert_ne!(second_live[0].domain(), first_domain);
        {
            let host = second.host_context();
            let second_heap = host.scope_state::<LuaHeap>().unwrap();
            assert!(
                second_live.iter().all(|table| second_heap.alive(*table)),
                "the second VM must keep its own tables"
            );
            assert!(
                first_live.iter().all(|table| !second_heap.alive(*table)),
                "the second VM must reject the first VM's handles"
            );
        }

        first.reset_for_reuse().expect("start reset");
        let waker = std::task::Waker::noop();
        let mut context = std::task::Context::from_waker(&waker);
        match first.poll_reset_for_reuse(&mut context) {
            std::task::Poll::Ready(Ok(())) => {}
            other => panic!("reset did not finish: {other:?}"),
        }
        assert!(
            first.host_context().scope_state::<LuaHeap>().is_none(),
            "reset replaces the scope; it is not the collection proof"
        );
        {
            let host = second.host_context();
            let second_after = host.scope_state::<LuaHeap>().unwrap();
            assert!(
                second_live.iter().all(|table| second_after.alive(*table)),
                "resetting the first VM must not collect the second VM's objects"
            );
        }
    }

    #[test]
    fn weak_key_and_weak_value_use_different_objects() {
        let mut values = run_source(ADMITTED_WEAK_VALUE_CYCLE);
        assert_eq!(values.stack(), &[Value::Float(1.0)]);
        let value_domain = live(&mut values)[0].domain();

        let mut keys = run_program(compile_file(&fixture(
            "strict-weak-object-key/backref-k-collect.lua",
        )));
        assert_eq!(
            keys.stack(),
            &[Value::Bool(false)],
            "a back-reference must keep the weak key; the value is a different object"
        );
        let kept = stats(&mut keys);
        assert!(kept.collections >= 1, "the weak-key collect must run: {kept:?}");
        assert_eq!(
            kept.live_nodes, kept.peak_nodes,
            "the back-reference must keep every node: {kept:?}"
        );
        assert!(meter(&mut keys).mark_passes > 0);
        assert_ne!(live(&mut keys)[0].domain(), value_domain);

        let mut cleared = run_program(compile_file(&fixture(
            "strict-weak-object-key/plain-k-collect.lua",
        )));
        assert_eq!(
            cleared.stack(),
            &[Value::Bool(true)],
            "a weak key with no back-reference must be cleared"
        );
        assert_real_collection(&mut cleared);
    }

    /// `__mode = "kv"` with a weak key and a weak value that are not the same
    /// object. A strong root of one side is not a back-reference: the entry is
    /// cleared and the unreachable side is reclaimed. A strong back-reference
    /// from either side keeps the entry, and that collection reclaims nothing.
    #[test]
    fn weak_kv_retains_an_entry_only_with_a_strong_back_reference_on_either_side() {
        fn run_kv(name: &str) -> Vm {
            let path = fixture(&format!("strict-weak-kv/{name}"));
            let source = std::fs::read_to_string(&path).expect("kv fixture");
            assert!(
                source.contains("local key = {}") && source.contains("local value = {}"),
                "{name} must allocate the weak key and the weak value as different objects"
            );
            assert!(
                source.contains("owner[key] = value") && !source.contains("owner[key] = key"),
                "{name} must not store the key as its own value"
            );
            assert!(source.contains("mode.__mode = 'kv'"), "{name}");
            run_program(compile_file(&path))
        }

        let mut cleared = run_kv("plain-collect.lua");
        assert_eq!(
            cleared.stack(),
            &[Value::Bool(true)],
            "a kv entry with no strong back-reference must be cleared"
        );
        let cleared_stats = stats(&mut cleared);
        assert!(
            cleared_stats.collections >= 1,
            "the clear must be a recorded collection: {cleared_stats:?}"
        );
        assert_eq!(
            cleared_stats.live_nodes + 2,
            cleared_stats.peak_nodes,
            "the distinct key and value must both be reclaimed: {cleared_stats:?}"
        );
        assert!(meter(&mut cleared).mark_passes > 0);

        let mut anchored = run_kv("anchor-only-collect.lua");
        assert_eq!(
            anchored.stack(),
            &[Value::Bool(true)],
            "anchoring the value without a back-reference must still clear the entry"
        );
        let anchored_stats = stats(&mut anchored);
        assert!(anchored_stats.collections >= 1, "{anchored_stats:?}");
        assert_eq!(
            anchored_stats.live_nodes + 1,
            anchored_stats.peak_nodes,
            "only the unreferenced key is reclaimed: {anchored_stats:?}"
        );
        assert!(anchored_stats.live_nodes >= 4, "{anchored_stats:?}");

        for (name, side) in [
            ("value-backref-collect.lua", "value"),
            ("key-backref-collect.lua", "key"),
        ] {
            let mut kept = run_kv(name);
            assert_eq!(
                kept.stack(),
                &[Value::Bool(false)],
                "a strong back-reference from the {side} must keep the kv entry"
            );
            let kept_stats = stats(&mut kept);
            assert!(
                kept_stats.collections >= 1,
                "retention is observed after a real collection, not by skipping it: {kept_stats:?}"
            );
            assert_eq!(
                kept_stats.live_nodes, kept_stats.peak_nodes,
                "the {side} back-reference must keep every node: {kept_stats:?}"
            );
            assert!(
                kept_stats.live_nodes >= 5,
                "owner, mode, anchor, key and value are five distinct nodes: {kept_stats:?}"
            );
            assert!(meter(&mut kept).mark_passes > 0, "{side}");
        }
    }

    #[test]
    fn weak_string_survives_collection_of_a_different_orphan() {
        let mut vm = run_program(compile_file(&fixture("strict-weak-string/weak-v.lua")));
        assert!(
            format!("{:?}", vm.stack()).contains("a\\0b")
                || format!("{:?}", vm.stack()).contains("a\0b"),
            "weak string must be retained: {:?}",
            vm.stack()
        );
        assert_real_collection(&mut vm);
    }

    #[test]
    fn stop_does_not_cancel_the_host_node_quota() {
        let stopped = compile_file(&fixture("strict-stop-node-quota/stopped.lua"));
        let collected = compile_file(&fixture("strict-stop-node-quota/collected.lua"));

        let mut tight = bind(stopped.clone());
        constrain_nodes(&mut tight, 5);
        let refused = Collection::run_vm(&mut tight, None);
        assert!(
            matches!(&refused, Err(VmError::HostError(message)) if message == "lua heap node capacity"),
            "stop must not free a node to satisfy the hard quota: {refused:?}"
        );
        let stopped_stats = stats(&mut tight);
        assert_eq!(stopped_stats.collections, 0, "{stopped_stats:?}");
        assert!(
            tight.host_context()
                .scope_state::<LuaHeap>()
                .unwrap()
                .scheduler_state()
                .stopped()
        );

        let mut room = bind(stopped);
        constrain_nodes(&mut room, 6);
        assert_eq!(
            Collection::run_vm(&mut room, None).expect("six nodes"),
            VmStatus::Halted
        );
        assert_eq!(room.stack(), &[Value::Float(9.0)]);
        assert_eq!(stats(&mut room).collections, 0);

        let mut reclaimed = bind(collected);
        constrain_nodes(&mut reclaimed, 5);
        assert_eq!(
            Collection::run_vm(&mut reclaimed, None).expect("collect reclaims the orphan"),
            VmStatus::Halted
        );
        assert_eq!(reclaimed.stack(), &[Value::Float(9.0)]);
        let reclaimed_stats = stats(&mut reclaimed);
        assert!(
            reclaimed_stats.collections >= 1,
            "the same quota succeeds only because collect reclaimed a node: {reclaimed_stats:?}"
        );
    }

    fn constrain_nodes(vm: &mut Vm, nodes: u32) {
        let mut host = vm.host_context();
        let heap = host.scope_state_mut::<LuaHeap>().expect("installed heap");
        let mut limits = heap.limits_for_test();
        limits.nodes = nodes;
        heap.constrain_capture_limits(limits);
    }

    /// One VM. Guest `setstepmul` writes a non-default value, then guest `step`
    /// runs on that same scheduler. `lim = 10 * stepmul`, so stepmul 1 cannot
    /// finish the eight-table chain; a fresh scheduler still at 200 could.
    #[test]
    fn guest_setstepmul_then_step_uses_the_same_scheduler() {
        const WRITTEN_STEPMUL: u32 = 1;
        let mut vm = bind(compile_file(&fixture(
            "strict-same-vm-step/setstepmul-then-step.lua",
        )));
        let before = vm
            .host_context()
            .scope_state::<LuaHeap>()
            .expect("heap before the guest calls")
            .scheduler_state();
        assert_eq!(before.stepmul, 200, "this VM's scheduler starts at the default");
        assert_eq!(before.debt, 0);
        assert_eq!(
            Collection::run_vm(&mut vm, None).expect("guest setstepmul then step"),
            VmStatus::Halted
        );
        assert_eq!(vm.stack(), &[Value::Float(9.0)]);
        let after = vm
            .host_context()
            .scope_state::<LuaHeap>()
            .expect("heap after the guest calls")
            .scheduler_state();
        assert_eq!(
            after.stepmul, WRITTEN_STEPMUL,
            "the guest write must replace 200; observing the default is not a write"
        );
        assert_eq!(
            after.pause, before.pause,
            "the step must not replace this scheduler with a fresh record"
        );
        assert_ne!(
            after.threshold, before.threshold,
            "the step must move this scheduler's threshold, not a replacement record: {after:?}"
        );
        assert_eq!(
            after.logical_total, after.threshold,
            "a progressing pause settles threshold to this heap's total: {after:?}"
        );
        let mark = heap::saved_mark_query(&vm.host_context());
        assert!(
            mark.is_some(),
            "stepmul 1 gives lim 10, so this step must pause the live chain on the same scheduler: {mark:?} {after:?}"
        );
    }

    #[test]
    fn paused_step_accepts_a_barrier_write_on_the_lua_heap() {
        let mut vm = run_source("return collectgarbage('count')\n");
        assert!(matches!(vm.stack(), [Value::Float(_)]));
        let (owner, sentinel) = {
            let mut host = vm.host_context();
            let heap = host.scope_state_mut::<LuaHeap>().expect("lua-installed heap");
            assert_eq!(heap.scheduler_set_stepmul(1), 200);
            let owner = heap.alloc().expect("owner");
            let kept = heap.alloc().expect("already reachable child");
            heap.set_edge(owner, 1, kept).expect("owner edge before the scan");
            let sentinel = heap.alloc().expect("sentinel");
            let mut previous = sentinel;
            for key in 0..48 {
                let next = heap.alloc().expect("sentinel chain");
                heap.set_edge(previous, key, next)
                    .expect("sentinel edge before the scan");
                previous = next;
            }
            (owner, sentinel)
        };
        let roots = [owner, sentinel];
        let before = stats(&mut vm);
        let mut paused = false;
        let mut owner_black = false;
        for _ in 0..32 {
            let completed =
                host_owner::step_exact_for_test(&mut vm.host_context(), 1, &roots).expect("guest step");
            if completed {
                break;
            }
            paused = true;
            let host = vm.host_context();
            if heap::table_marked(&host, owner) && !heap::table_in_gray(&host, owner) {
                owner_black = true;
                break;
            }
        }
        assert!(paused, "stepmul 1 must pause before the cycle finishes");
        assert!(
            owner_black,
            "the owner must be black while the scan is still open: {:?}",
            heap::saved_mark_watch(&vm.host_context())
        );
        assert_eq!(
            stats(&mut vm).collections,
            before.collections,
            "reaching a black owner must not be a collection event"
        );

        let child = {
            let mut host = vm.host_context();
            let heap = host.scope_state_mut::<LuaHeap>().unwrap();
            let before_marks = heap.scan_meter().parked_barrier_marks;
            let child = heap.alloc().expect("white child during the parked scan");
            assert!(
                !heap.table_marked(child),
                "a node allocated during the pause starts white"
            );
            heap.set_edge(owner, 1_000, child)
                .expect("the mutation barrier must accept the write");
            assert!(
                heap.table_marked(child),
                "the mutation barrier must shade the new child of a black owner"
            );
            assert!(
                heap.scan_meter().parked_barrier_marks > before_marks,
                "the shade must be metered as a barrier write: {:?}",
                heap.scan_meter()
            );
            assert!(heap.alive(owner) && heap.alive(child));
            child
        };
        assert!(
            vm.host_context()
                .scope_state::<LuaHeap>()
                .unwrap()
                .alive(child),
            "the barrier write must not drop the new child"
        );
        assert_eq!(
            stats(&mut vm).collections,
            before.collections,
            "the barrier write is not a collection"
        );
    }
}
