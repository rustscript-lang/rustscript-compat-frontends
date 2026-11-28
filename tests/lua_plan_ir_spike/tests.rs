// RED→GREEN acceptance for the sealed plan-to-IR weak-table spike.
// Included into the spike module root so exact selectors stay
// `lua_plan_ir_spike::<test_name>`.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use vm::{
    CompileSourceFileOptions, CompiledProgram, FrontendImportSyntax, FrontendIr, HostApiCatalog,
    HostFunctionRegistry, ModuleImport, ParseError, SourceFlavor, SourcePathError, SourcePlugin,
    Value, Vm, VmStatus, VmYieldReason,
};

use crate::lua_plan_ir_spike::hosts::{CollectionDecision, CollectionWitness};
use crate::lua_plan_ir_spike::plan::{
    BuiltinOp, Phase, PlanError, PlanErrorKind, PlannedUnit, S1A_CAPS,
};

const FIXTURE_SOURCE: &str = include_str!("../fixtures/luajit/file-entry-weak-self-cycle.lua");

fn profile() -> &'static plan::Profile {
    plan::s1a_profile()
}

fn catalog() -> Arc<HostApiCatalog> {
    static CATALOG: OnceLock<Arc<HostApiCatalog>> = OnceLock::new();
    Arc::clone(CATALOG.get_or_init(|| hosts::exact_catalog(profile())))
}

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/file-entry-weak-self-cycle.lua")
}

fn analyzed(source: &str) -> plan::Unit {
    plan::analyze(source).unwrap_or_else(|error| panic!("analyze failed: {error}"))
}

fn planned(source: &str) -> PlannedUnit {
    let unit = analyzed(source);
    let draft = plan::plan(&unit, &catalog(), profile())
        .unwrap_or_else(|error| panic!("plan failed: {error}"));
    plan::validate_plan(&unit, &catalog(), profile(), draft)
        .unwrap_or_else(|error| panic!("validation failed: {error}"))
}

fn plan_error(source: &str) -> PlanError {
    let unit = analyzed(source);
    match plan::plan(&unit, &catalog(), profile()) {
        Ok(_) => panic!("source planned successfully but a refusal was expected:\n{source}"),
        Err(error) => error,
    }
}

fn assert_refusal(source: &str, check: impl FnOnce(&PlanError)) {
    let error = plan_error(source);
    check(&error);
    // No PlannedUnit exists on the refusal path, so no emitter input and no
    // projected import list can exist either.
    assert_eq!(error.phase, Phase::Plan, "{error}");
}

fn span_of(source: &str, needle: &str) -> u32 {
    u32::try_from(
        source
            .find(needle)
            .unwrap_or_else(|| panic!("missing {needle}")),
    )
    .unwrap()
}

// ---------------------------------------------------------------------------
// Test-only source plugin: an explicitly import-free planning interface.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PluginMutation {
    None,
    RawLenAlt,
}

struct SpikePlugin {
    mutation: PluginMutation,
}

static NORMAL_PLUGIN: SpikePlugin = SpikePlugin {
    mutation: PluginMutation::None,
};
static ALT_PLUGIN: SpikePlugin = SpikePlugin {
    mutation: PluginMutation::RawLenAlt,
};

impl SpikePlugin {
    fn lower(&self, source: &str) -> Result<FrontendIr, ParseError> {
        let unit = plan::analyze_with_caps(source, profile().caps).map_err(plugin_error)?;
        let catalog = catalog();
        let draft = plan::plan(&unit, &catalog, profile()).map_err(plugin_error)?;
        let planned =
            plan::validate_plan(&unit, &catalog, profile(), draft).map_err(plugin_error)?;
        let planned = match self.mutation {
            PluginMutation::None => planned,
            PluginMutation::RawLenAlt => {
                replace_rawlen(&unit, planned, hosts::RAW_LEN_ALT).map_err(plugin_error)?
            }
        };
        emit::emit(&planned)
            .map_err(|error| ParseError::at_line(1, format!("spike emit failed: {error}")))
    }
}

impl SourcePlugin for SpikePlugin {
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
        self.lower(source)
    }

    fn parse_module_imports(
        &self,
        _source: &str,
        _path: &std::path::Path,
    ) -> Result<Vec<ModuleImport>, SourcePathError> {
        // This interface is import-free by construction. Any guest `require`
        // is refused by the planner at its exact spec span.
        Ok(Vec::new())
    }
}

fn compile_fixture(plugin: &'static dyn SourcePlugin) -> CompiledProgram {
    let options = CompileSourceFileOptions::new()
        .with_source_plugin(plugin)
        .with_host_api_catalog(catalog());
    vm::compile_source_file_with_options(fixture_path(), options)
        .unwrap_or_else(|error| panic!("spike compile failed: {error}"))
}

fn plugin_error(error: PlanError) -> ParseError {
    ParseError::at_line(error.line as usize, error.to_string())
}

fn replace_rawlen(
    unit: &plan::Unit,
    plan: PlannedUnit,
    name: &str,
) -> Result<PlannedUnit, PlanError> {
    let catalog = catalog();
    let site = plan
        .sites()
        .iter()
        .find(|site| site.decision.op() == BuiltinOp::RawLen)
        .expect("rawlen site");
    let id = site.id;
    let span = site.callee_span;
    let target = plan::resolve_target(
        &catalog,
        profile(),
        name,
        span,
        unit.position(span).unwrap(),
    )?;
    plan.replace_site_target(unit, &catalog, profile(), id, target)
}

// ---------------------------------------------------------------------------
// Runtime harness: one Program and one Core VM per runtime case.
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct RunOutcome {
    status: VmStatus,
    result: Option<i64>,
    witness: CollectionWitness,
    live_nodes: u32,
    live_roots: u32,
    peak_roots: u32,
}

fn exact_int(value: &Value) -> Option<i64> {
    match value {
        Value::Int(number) => Some(*number),
        Value::Float(number)
            if number.is_finite()
                && number.fract() == 0.0
                && number.abs() <= 9_007_199_254_740_992.0 =>
        {
            Some(*number as i64)
        }
        _ => None,
    }
}

fn run_program(program: vm::Program, decision: CollectionDecision) -> RunOutcome {
    let mut vm = Vm::new(program);
    hosts::install_heap(&mut vm).expect("install the test-owned heap path");
    let mut registry = HostFunctionRegistry::empty();
    hosts::register_exact(&mut registry, &catalog()).expect("exact host registration");
    registry
        .bind_vm_cached(&mut vm)
        .expect("exact schema binding");
    vm.host_context()
        .scope_state_or_insert_with(|| decision)
        .expect("collection decision");
    vm.host_context()
        .scope_state_or_insert_with(CollectionWitness::default)
        .expect("collection witness");
    let status = vm.run().expect("vm run");
    let result = match vm.stack() {
        [value] => exact_int(value),
        _ => None,
    };
    let witness = *vm
        .host_context()
        .scope_state::<CollectionWitness>()
        .expect("collection witness");
    let heap_stats = heap::stats(&mut vm.host_context()).expect("real heap stats");
    RunOutcome {
        status,
        result,
        witness,
        live_nodes: heap_stats.live_nodes,
        live_roots: heap_stats.live_roots,
        peak_roots: heap_stats.peak_roots,
    }
}

fn program_shape(program: &vm::Program) -> Vec<String> {
    let mut shape = vec![
        format!("locals={}", program.local_count),
        format!("code={}", program.code.len()),
        format!("imports={}", program.imports.len()),
    ];
    for (import, schema) in program.imports.iter().zip(program.host_import_schemas()) {
        shape.push(format!(
            "import:{}:{}:{:?}",
            import.name, import.arity, import.return_type
        ));
        shape.push(format!("schema:{schema:?}"));
    }
    shape
}

fn assert_exact_int(value: &Value, expected: i64) {
    assert_eq!(
        exact_int(value),
        Some(expected),
        "guest result was not the exact integer {expected}: {value:?}"
    );
}

// ---------------------------------------------------------------------------
// A. Happy fixture: plan → exact schemas → real IR → runtime 1 / 2.
// ---------------------------------------------------------------------------

#[test]
fn happy_weak_table_plan_emits_exact_schemas_and_runs_1_or_2() {
    let plan = planned(FIXTURE_SOURCE);

    let imports = plan.project_imports().expect("project imports");
    let names = imports
        .iter()
        .map(|import| import.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        vec![
            hosts::NEW_TABLE,
            hosts::SET_EDGE,
            hosts::SET_METATABLE,
            hosts::COLLECT,
            hosts::RAW_LEN,
            hosts::RETURN_SCALAR,
        ],
        "first-use import order changed"
    );
    for import in &imports {
        let catalog = catalog();
        let function = catalog
            .function(&import.name)
            .unwrap_or_else(|| panic!("missing catalog entry {}", import.name));
        assert_eq!(
            import.schema,
            vm::HostImportSchema::from_function(&catalog, function),
            "planned schema is not the exact catalog schema for {}",
            import.name
        );
        assert_eq!(import.arity as usize, function.params.len());
        assert_eq!(import.return_type, function.return_type);
    }

    assert_eq!(plan.budget().instructions, 13, "plan instruction count");
    assert_eq!(plan.budget().source_bytes, 255);
    assert_eq!(
        (plan.budget().ast_nodes, plan.budget().plan_nodes),
        (48, 48)
    );
    assert_eq!(plan.budget().host_calls, 14);
    assert_eq!(plan.sites()[1].roots, [0, 1, 2]);
    assert_eq!(
        plan.bindings()
            .iter()
            .map(|b| b.name.as_str())
            .collect::<Vec<_>>(),
        ["weak", "mode", "held", "orphan"]
    );
    assert_eq!(plan.budget().bindings, 4, "four chunk/do locals");
    assert_eq!(plan.budget().call_sites, 3, "setmetatable, collect, rawlen");
    assert_eq!(
        plan.budget().locals,
        5,
        "four bindings plus one ignored slot"
    );

    let ir = emit::emit(&plan).expect("emit real Core IR");
    assert_eq!(ir.stmts.len(), 13);
    assert_eq!(
        ir.functions
            .iter()
            .map(|function| function.name.as_str())
            .collect::<Vec<_>>(),
        names,
        "IR declarations must be exactly the planned imports"
    );

    let compiled = compile_fixture(&NORMAL_PLUGIN);
    let program_names = compiled
        .program
        .imports
        .iter()
        .map(|import| import.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(program_names, names, "program imports differ from plan");
    for (index, import) in imports.iter().enumerate() {
        let program_import = &compiled.program.imports[index];
        assert_eq!(program_import.name, import.name);
        assert_eq!(program_import.arity, import.arity);
        assert_eq!(program_import.return_type, coarse(&import.return_type));
        let schema = compiled.program.host_import_schemas()[index]
            .as_ref()
            .unwrap_or_else(|| panic!("import {} has no full schema", import.name));
        assert_eq!(schema, &import.schema, "program schema is not exact");
    }

    // Binding gate: an empty registry cannot bind this program by name/arity.
    let mut unbound = Vm::new(compiled.program.clone());
    let error = HostFunctionRegistry::empty()
        .bind_vm_cached(&mut unbound)
        .expect_err("empty registry must not bind catalog imports");
    assert!(matches!(error, vm::VmError::UnboundImport(_)), "{error:?}");

    // One compiled Program, cloned for the second explicit host decision. The
    // source, plan and IR are identical; only CollectionDecision changes.
    let disabled_program = compiled.program.clone();
    assert_eq!(
        program_shape(&compiled.program),
        program_shape(&disabled_program),
        "the two runtime cases must share one program structure"
    );
    let enabled = run_program(compiled.program, CollectionDecision { enabled: true });
    let disabled = run_program(disabled_program, CollectionDecision { enabled: false });

    assert_eq!(enabled.status, VmStatus::Halted);
    assert_eq!(enabled.result, Some(1), "collected weak pair must be 1");
    assert_eq!(disabled.status, VmStatus::Halted);
    assert_eq!(disabled.result, Some(2), "uncollected weak pair must be 2");

    // Semantic weak-reference witness: `held` is reachable from a chunk-local
    // root, so `weak[1] = held` stays. The anonymous `orphan` is reachable
    // only through the weak-valued entry `weak[2]`; with `__mode = 'v'` and
    // collection enabled its node is swept and the entry is cleared, giving
    // rawlen 1. With the explicit collection decision disabled the orphan
    // survives, so both entries remain and rawlen is 2.
    assert_eq!(enabled.witness.collect_calls, 1);
    assert_eq!(enabled.witness.collections, 1);
    assert_eq!(
        enabled.witness.live_nodes_after, 3,
        "weak, mode and held stay live"
    );
    assert_eq!(enabled.witness.set_metatable_calls, 1);
    assert_eq!(enabled.witness.raw_len_calls, 1);
    assert_eq!(
        disabled.witness.collect_calls, 1,
        "host decision still runs"
    );
    assert_eq!(disabled.witness.collections, 0, "collection disabled");
    assert_eq!(
        disabled.witness.live_nodes_after, 0,
        "no post-collection sample was taken"
    );
    assert_eq!(disabled.witness.raw_len_calls, 1);
    assert_eq!((enabled.live_nodes, disabled.live_nodes), (3, 4));
    assert_eq!((enabled.live_roots, disabled.live_roots), (0, 0));
    assert_eq!((enabled.peak_roots, disabled.peak_roots), (3, 0));
}

fn coarse(schema: &vm::HostTypeSchema) -> vm::ValueType {
    match schema {
        vm::HostTypeSchema::Float => vm::ValueType::Float,
        vm::HostTypeSchema::String => vm::ValueType::String,
        vm::HostTypeSchema::Bool => vm::ValueType::Bool,
        _ => vm::ValueType::Unknown,
    }
}

#[test]
fn empty_statement_is_skipped_with_exact_span_and_reason() {
    let source = ";\nlocal weak = {}\nreturn rawlen(weak)\n";
    let plan = planned(source);
    let skipped = plan
        .chunk()
        .stmts
        .iter()
        .find_map(|stmt| match stmt {
            plan::PlanStmt::Skipped { span, reason } => Some((*span, *reason)),
            _ => None,
        })
        .expect("one skipped empty statement");
    assert_eq!(skipped.0.start, span_of(source, ";"));
    assert_eq!(skipped.1, plan::SkipReason::EmptyStatement);
    // The skipped node is not an emitted instruction but still has exactly one
    // plan node, so the structural budget counts it.
    assert_eq!(plan.budget().instructions, 2);
    assert_eq!(plan.budget().ast_nodes, 7);
    assert_eq!(plan.budget().plan_nodes, 7);
}

// ---------------------------------------------------------------------------
// B. Shadowing of every admitted builtin refuses at the resolved use span.
// ---------------------------------------------------------------------------

#[test]
fn shadowed_builtin_refuses_at_resolved_use_span() {
    let cases = [
        (
            "setmetatable",
            "local weak = {}\nlocal setmetatable = weak\nlocal mode = {}\nsetmetatable(weak, mode)\n",
        ),
        (
            "collectgarbage",
            "local weak = {}\nlocal collectgarbage = weak\ncollectgarbage(\"collect\")\n",
        ),
        (
            "rawlen",
            "local weak = {}\nlocal rawlen = weak\nreturn rawlen(weak)\n",
        ),
    ];
    for (spelling, source) in cases {
        let expected = span_of(source, spelling) + spelling.len() as u32;
        let call_at = source
            .rfind(&format!("{spelling}("))
            .expect("shadowed call") as u32;
        assert_refusal(source, |error| {
            assert_eq!(
                error.kind,
                PlanErrorKind::ShadowedBuiltin {
                    spelling: spelling.to_string(),
                    binding: 1,
                },
                "{error}"
            );
            assert_eq!(
                error.span.start, call_at,
                "span is not the resolved use span"
            );
            assert!(error.span.start >= expected);
        });
    }
}

#[test]
fn parameter_shadowed_builtin_refuses_at_resolved_use_span() {
    let cases = [
        (
            "setmetatable",
            "local function sample(setmetatable)\n  local weak = {}\n  local mode = {}\n  setmetatable(weak, mode)\nend\n",
        ),
        (
            "collectgarbage",
            "local function sample(collectgarbage)\n  collectgarbage(\"collect\")\nend\n",
        ),
        (
            "rawlen",
            "local function sample(rawlen)\n  local weak = {}\n  return rawlen(weak)\nend\n",
        ),
    ];
    for (spelling, source) in cases {
        let call_at = source
            .find(&format!("{spelling}("))
            .expect("shadowed parameter call") as u32;
        assert_refusal(source, |error| {
            assert_eq!(
                error.kind,
                PlanErrorKind::ShadowedBuiltin {
                    spelling: spelling.to_string(),
                    binding: 1,
                },
                "{error}"
            );
            assert_eq!(error.span.start, call_at);
        });
    }
}

// ---------------------------------------------------------------------------
// C. Builtin write/assignment target refuses at the planned target span.
// ---------------------------------------------------------------------------

#[test]
fn builtin_write_target_refuses_at_planned_span() {
    for spelling in ["setmetatable", "collectgarbage", "rawlen"] {
        let source = format!("local weak = {{}}\n{spelling} = weak\n");
        let target_at = span_of(&source, spelling);
        assert_refusal(&source, |error| {
            assert_eq!(
                error.kind,
                PlanErrorKind::BuiltinWrite {
                    spelling: spelling.to_string()
                },
                "{error}"
            );
            assert_eq!(error.span.start, target_at);
        });
    }
}

// ---------------------------------------------------------------------------
// D. Unsupported statement / expression / call / target shapes.
// ---------------------------------------------------------------------------

#[test]
fn unsupported_statement_refuses_at_planned_span() {
    let source = "local weak = {}\nif true then\n  weak[1] = weak\nend\n";
    assert_refusal(source, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedStatement { shape: "if" },
            "{error}"
        );
        assert_eq!(error.span.start, span_of(source, "if true"));
    });
}

#[test]
fn unsupported_expression_refuses_at_planned_span() {
    let source = "local weak = {}\nlocal total = 1 + 2\nreturn rawlen(weak)\n";
    assert_refusal(source, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "non-table local initializer"
            },
            "{error}"
        );
        assert_eq!(error.span.start, span_of(source, "1 + 2"));
    });
}

#[test]
fn unsupported_call_shape_refuses_at_planned_span() {
    let unknown = "local weak = {}\npcall(weak)\n";
    assert_refusal(unknown, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedCall {
                shape: "unknown callee"
            },
            "{error}"
        );
        assert_eq!(error.span.start, span_of(unknown, "pcall"));
    });

    let method = "local weak = {}\nweak:foo()\n";
    assert_refusal(method, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedCall {
                shape: "method or complex call chain"
            },
            "{error}"
        );
        assert_eq!(error.span.start, span_of(method, "weak:foo"));
    });
}

#[test]
fn unsupported_target_refuses_at_planned_span() {
    let source = "local weak = {}\nlocal other = {}\nweak[other] = weak\n";
    assert_refusal(source, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedTarget {
                shape: "non-literal index key"
            },
            "{error}"
        );
        assert_eq!(error.span.start, span_of(source, "other]"));
    });
}

#[test]
fn imports_are_refused_at_the_spec_span() {
    let source = "local field = require(\"lua_internal::probe\")\n";
    let error = plan::analyze(source).expect_err("imports are refused before planning");
    assert_eq!(error.phase, Phase::Analyze);
    assert_eq!(
        error.kind,
        PlanErrorKind::ImportRefused {
            spec: "lua_internal::probe".to_string()
        },
        "{error}"
    );
    assert_eq!(error.span.start, span_of(source, "\"lua_internal"));
}

// ---------------------------------------------------------------------------
// E. Limits: exact-at-cap accepts; first over-cap rejects with counters.
// ---------------------------------------------------------------------------

fn assert_cap(source: &str, cap: &'static str) {
    let unit = analyzed(source);
    let error = plan::plan(&unit, &catalog(), profile()).expect_err("over-cap source planned");
    match error.kind {
        PlanErrorKind::CapExceeded {
            cap: actual,
            used,
            limit,
        } => {
            assert_eq!(actual, cap, "first overflow was not {cap}: {error}");
            assert_eq!(limit, cap_limit(cap));
            assert_eq!(used, limit + 1, "{error}");
        }
        other => panic!("unexpected refusal for {cap}: {other:?}"),
    }
}

fn cap_limit(cap: &str) -> u32 {
    match cap {
        "source_bytes" => S1A_CAPS.source_bytes,
        "blocks" => S1A_CAPS.blocks,
        "bindings" => S1A_CAPS.bindings,
        "call_sites" => S1A_CAPS.call_sites,
        "host_calls" => S1A_CAPS.host_calls_absolute,
        "ast_nodes" => S1A_CAPS.ast_nodes,
        "plan_nodes" => S1A_CAPS.plan_nodes,
        "instructions" => S1A_CAPS.instructions,
        "locals" => S1A_CAPS.locals,
        _ => panic!("unknown cap {cap}"),
    }
}

#[test]
fn limits_accept_exact_cap_and_reject_first_overflow() {
    // source_bytes: exactly 8192, then 8193.
    let base = "local weak = {}\nreturn rawlen(weak)\n";
    let pad = usize::try_from(S1A_CAPS.source_bytes).unwrap() - base.len();
    assert!(pad > 2);
    let mut exact = base.to_string();
    exact.push_str("--");
    exact.push_str(&"x".repeat(pad - 2));
    assert_eq!(exact.len(), S1A_CAPS.source_bytes as usize);
    let exact_plan = planned(&exact);
    assert_eq!(exact_plan.budget().source_bytes, S1A_CAPS.source_bytes);
    let mut over = exact.clone();
    over.push('x');
    assert_eq!(over.len(), S1A_CAPS.source_bytes as usize + 1);
    plan::work_probe::reset();
    let oversized = plan::analyze(&over).expect_err("source cap precedes parsing");
    assert_eq!(
        plan::work_probe::snapshot(),
        plan::work_probe::WorkCounts::default()
    );
    // Positive control: the same probe observes all four work stages on a valid unit.
    let _ = planned(base);
    assert_eq!(
        plan::work_probe::snapshot(),
        plan::work_probe::WorkCounts {
            parse: 1,
            resolve: 1,
            source_copy: 1,
            shadow_scan: 1,
            plan_steps: 6,
        }
    );
    assert_eq!(oversized.phase, Phase::Analyze);
    assert_eq!(
        oversized.kind,
        PlanErrorKind::CapExceeded {
            cap: "source_bytes",
            used: 8193,
            limit: 8192
        }
    );

    // blocks: 16 nested `do` accepted, 17 refused.
    let nested = |depth: usize| {
        format!(
            "local weak = {{}}\n{}{}weak[1] = weak\n{}\n",
            "do ".repeat(depth),
            "",
            "end ".repeat(depth)
        )
    };
    let depth_plan = planned(&nested(usize::try_from(S1A_CAPS.blocks).unwrap()));
    assert_eq!(depth_plan.budget().blocks, S1A_CAPS.blocks);
    assert_cap(
        &nested(usize::try_from(S1A_CAPS.blocks).unwrap() + 1),
        "blocks",
    );

    // ast_nodes and plan_nodes: two locals plus 126 writes are exactly at both
    // structural caps and at the instruction cap.
    let writes = usize::try_from(S1A_CAPS.instructions).unwrap() - 2;
    let structural_exact = format!(
        "local weak = {{}}\nlocal held = {{}}\n{}",
        "weak[1] = held\n".repeat(writes)
    );
    let structural_plan = planned(&structural_exact);
    assert_eq!(structural_plan.budget().ast_nodes, S1A_CAPS.ast_nodes);
    assert_eq!(structural_plan.budget().plan_nodes, S1A_CAPS.plan_nodes);
    assert_eq!(structural_plan.budget().instructions, S1A_CAPS.instructions);
    let ast_over = format!("{structural_exact}do end\n");
    assert_cap(&ast_over, "ast_nodes");

    // bindings: exactly 80 locals accepted; the 81st binding refuses first.
    let locals_exact = (1..=S1A_CAPS.bindings)
        .map(|index| format!("local a{index} = {{}}\n"))
        .collect::<String>();
    let locals_plan = planned(&locals_exact);
    assert_eq!(locals_plan.budget().bindings, S1A_CAPS.bindings);
    assert_eq!(locals_plan.budget().locals, S1A_CAPS.locals);
    let locals_over = (1..=S1A_CAPS.bindings + 1)
        .map(|index| format!("local a{index} = {{}}\n"))
        .collect::<String>();
    assert_cap(&locals_over, "bindings");

    // call_sites: exactly 64 direct calls accepted; the 65th refuses.
    let calls_exact = format!(
        "local weak = {{}}\n{}",
        "rawlen(weak)\n".repeat(S1A_CAPS.call_sites as usize)
    );
    let calls_plan = planned(&calls_exact);
    assert_eq!(calls_plan.budget().call_sites, S1A_CAPS.call_sites);
    let calls_over = format!(
        "local weak = {{}}\n{}",
        "rawlen(weak)\n".repeat(S1A_CAPS.call_sites as usize + 1)
    );
    assert_cap(&calls_over, "call_sites");

    // instructions: 64 locals and 64 call statements fill the call cap and sit
    // exactly at the instruction cap; one extra write is the first overflow.
    let call_block = format!(
        "{}{}",
        (1..S1A_CAPS.call_sites)
            .map(|index| format!("local a{index} = {{}}\n"))
            .collect::<String>(),
        "local weak = {}\n"
    );
    let mut instruction_source = call_block.clone();
    instruction_source.push_str(&"rawlen(weak)\n".repeat(S1A_CAPS.call_sites as usize));
    let instructions_plan = planned(&instruction_source);
    assert_eq!(instructions_plan.budget().call_sites, S1A_CAPS.call_sites);
    assert_eq!(instructions_plan.budget().bindings, S1A_CAPS.call_sites);
    assert_eq!(
        instructions_plan.budget().instructions,
        S1A_CAPS.instructions
    );
    let instructions_over = format!("{instruction_source}weak[1] = weak\n");
    assert_cap(&instructions_over, "instructions");

    // locals: 80 locals are exactly at the binding and slot caps; one ignored
    // slot on top of 80 bindings is the first local-slot overflow.
    let slots_over = format!(
        "{}{}rawlen(weak)\n",
        (1..S1A_CAPS.locals)
            .map(|index| format!("local a{index} = {{}}\n"))
            .collect::<String>(),
        "local weak = {}\n"
    );
    assert_cap(&slots_over, "locals");
}

// ---------------------------------------------------------------------------
// F. Catalog/schema identity gates.
// ---------------------------------------------------------------------------

fn assert_catalog_refusal(variant: hosts::CatalogVariant, check: impl FnOnce(&PlanError)) {
    let unit = analyzed(FIXTURE_SOURCE);
    let broken = hosts::build_catalog(profile(), variant).expect("variant catalog");
    let error = plan::plan(&unit, &broken, profile()).expect_err("broken catalog planned");
    check(&error);
}

#[test]
fn catalog_absence_and_schema_decoys_refuse_without_fallback() {
    let rawlen_at = span_of(FIXTURE_SOURCE, "rawlen(weak)");

    assert_catalog_refusal(hosts::CatalogVariant::MissingRawLen, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::MissingCatalogEntry {
                name: hosts::RAW_LEN.to_string()
            },
            "{error}"
        );
        assert_eq!(error.span.start, rawlen_at);
    });

    assert_catalog_refusal(hosts::CatalogVariant::RawLenWrongArity, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::WrongArity {
                expected: 1,
                actual: 2
            },
            "{error}"
        );
        assert_eq!(error.span.start, rawlen_at);
    });

    // Same name, same arity, different return schema: a schema-less decoy must
    // not be accepted by name/arity.
    assert_catalog_refusal(hosts::CatalogVariant::RawLenWrongReturn, |error| {
        assert!(
            matches!(
                error.kind,
                PlanErrorKind::CatalogSchemaMismatch { ref name, .. } if name == hosts::RAW_LEN
            ),
            "{error}"
        );
        assert_eq!(error.span.start, rawlen_at);
    });

    assert_catalog_refusal(hosts::CatalogVariant::DuplicateRawLen, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::DuplicateCatalogIdentity {
                name: hosts::RAW_LEN.to_string()
            },
            "{error}"
        );
        assert_eq!(error.span.start, rawlen_at);
    });
}

// ---------------------------------------------------------------------------
// G. Exhaustiveness mutations fail validation before emission.
// ---------------------------------------------------------------------------

#[test]
fn plan_validation_rejects_mutations_before_emission() {
    use plan::DraftCorruption::*;
    for (mutation, expected) in [
        (
            DeleteSite(2),
            PlanErrorKind::OutOfRangeReference {
                what: "site",
                value: 2,
                len: 2,
            },
        ),
        (DuplicateSite(0), PlanErrorKind::DuplicateSite { site: 0 }),
        (
            UnreferencedSite,
            PlanErrorKind::UnreferencedSite { site: 3 },
        ),
        (
            OutOfRangeSiteReference,
            PlanErrorKind::OutOfRangeReference {
                what: "site",
                value: 99,
                len: 3,
            },
        ),
        (
            DuplicateSiteReference,
            PlanErrorKind::DuplicateSiteReference { site: 1 },
        ),
        (
            WrongLocalSlot,
            PlanErrorKind::LocalDeclarationMismatch { binding: 1 },
        ),
        (
            OutOfRangeCall,
            PlanErrorKind::OutOfRangeReference {
                what: "host call",
                value: 14,
                len: 14,
            },
        ),
    ] {
        assert_eq!(
            corruption_error(FIXTURE_SOURCE, mutation).kind,
            expected,
            "{mutation:?}"
        );
    }
}

fn corruption_error(source: &str, mutation: plan::DraftCorruption) -> PlanError {
    let unit = analyzed(source);
    let draft = plan::plan(&unit, &catalog(), profile()).unwrap();
    let changed = plan::corrupt_draft(draft, mutation);
    let error = plan::validate_plan(&unit, &catalog(), profile(), changed)
        .expect_err("corrupt draft sealed");
    assert_eq!(error.phase, Phase::Validate);
    error
}

#[test]
fn plan_validation_rejects_changed_binding_identity() {
    let source = "local weak = {}\nlocal held = {}\nreturn rawlen(weak)\n";
    let error = corruption_error(source, plan::DraftCorruption::WrongBinding);
    assert_eq!(error.kind, PlanErrorKind::ForeignBinding { binding: 1 });
    assert_eq!(error.span.start, source.rfind("weak").unwrap() as u32);
}

// ---------------------------------------------------------------------------
// H. Sealed target mutation: the emitter follows the plan, not the source.
// ---------------------------------------------------------------------------

#[test]
fn sealed_target_mutation_is_followed_by_emitter() {
    let unit = analyzed(FIXTURE_SOURCE);
    let plan = replace_rawlen(&unit, planned(FIXTURE_SOURCE), hosts::RAW_LEN_ALT)
        .expect("same-schema target must reseal");

    let ir = emit::emit(&plan).expect("emit mutated plan");
    let names = ir
        .functions
        .iter()
        .map(|function| function.name.as_str())
        .collect::<Vec<_>>();
    assert!(names.contains(&hosts::RAW_LEN_ALT), "{names:?}");
    assert!(!names.contains(&hosts::RAW_LEN), "{names:?}");
    // The source still spells `rawlen`; the catalog still holds `raw_len`.
    assert!(FIXTURE_SOURCE.contains("rawlen(weak)"));
    assert!(catalog().function(hosts::RAW_LEN).is_some());

    // Program-level proof through the same real compile pipeline.
    let compiled = compile_fixture(&ALT_PLUGIN);
    let program_names = compiled
        .program
        .imports
        .iter()
        .map(|import| import.name.as_str())
        .collect::<Vec<_>>();
    assert!(
        program_names.contains(&hosts::RAW_LEN_ALT),
        "{program_names:?}"
    );
    assert!(
        !program_names.contains(&hosts::RAW_LEN),
        "{program_names:?}"
    );

    let outcome = run_program(compiled.program, CollectionDecision { enabled: true });
    assert_eq!(outcome.status, VmStatus::Halted);
    // `raw_len_alt` returns rawlen + 100. The guest result proves the mutated
    // planned target's exact body ran, not the source spelling's body.
    assert_eq!(outcome.result, Some(101));
    assert_eq!(outcome.witness.raw_len_calls, 1);
}

#[test]
fn sealed_target_mutation_with_wrong_operands_is_refused() {
    let unit = analyzed(FIXTURE_SOURCE);
    for (target, reason) in [
        (hosts::SET_EDGE, "wrong arity"),
        (
            hosts::COLLECT,
            "same arity and result, different parameter schema",
        ),
        (
            hosts::RETURN_SCALAR,
            "same arity and parameters, different result",
        ),
    ] {
        let error = replace_rawlen(&unit, planned(FIXTURE_SOURCE), target).expect_err(reason);
        assert_eq!(error.phase, Phase::Validate);
        assert_eq!(
            error.kind,
            PlanErrorKind::WrongSiteTarget { site: 2 },
            "{reason}"
        );
        assert_eq!((error.line, error.column), (15, 8));
    }
}

// ---------------------------------------------------------------------------
// I. Determinism without checksum evidence.
// ---------------------------------------------------------------------------

#[test]
fn deterministic_plan_and_ir_structure() {
    let first = planned(FIXTURE_SOURCE);
    let second = planned(FIXTURE_SOURCE);

    assert_eq!(first.profile_id(), second.profile_id());
    assert_eq!(first.caps(), second.caps());
    assert_eq!(first.budget(), second.budget());
    assert_eq!(first.chunk(), second.chunk());
    assert_eq!(first.bindings(), second.bindings());
    assert_eq!(first.sites(), second.sites());
    assert_eq!(first.calls(), second.calls());
    assert_eq!(
        first.project_imports().expect("first imports"),
        second.project_imports().expect("second imports")
    );
    let first_ir = emit::emit(&first).expect("first emit");
    let second_ir = emit::emit(&second).expect("second emit");
    assert_eq!(
        format!("{:?}", first_ir.stmts),
        format!("{:?}", second_ir.stmts)
    );
    assert_eq!(first_ir.functions.len(), second_ir.functions.len());
    for (first, second) in first_ir.functions.iter().zip(&second_ir.functions) {
        assert_eq!(first.name, second.name);
        assert_eq!(first.arity, second.arity);
        assert_eq!(first.return_type, second.return_type);
    }

    let first_program = compile_fixture(&NORMAL_PLUGIN);
    let second_program = compile_fixture(&NORMAL_PLUGIN);
    assert_eq!(
        program_shape(&first_program.program),
        program_shape(&second_program.program)
    );
}

// ---------------------------------------------------------------------------
// J. Fuel: zero-fuel retry makes no progress; refuel invokes every host once.
// ---------------------------------------------------------------------------

#[test]
fn fuel_zero_retry_makes_no_progress_and_refuel_runs_once() {
    // The first fixture bytecode instruction is the zero-argument new_table import.
    // No claim is made about mapping later host boundaries to planned sites.
    let compiled = compile_fixture(&NORMAL_PLUGIN);
    let mut vm = Vm::new(compiled.program);
    hosts::install_heap(&mut vm).expect("heap");
    let mut registry = HostFunctionRegistry::empty();
    hosts::register_exact(&mut registry, &catalog()).expect("registration");
    registry.bind_vm_cached(&mut vm).expect("binding");
    vm.host_context()
        .scope_state_or_insert_with(|| CollectionDecision { enabled: true })
        .expect("decision");
    vm.host_context()
        .scope_state_or_insert_with(CollectionWitness::default)
        .expect("witness");

    fn snapshot(vm: &mut Vm) -> (usize, Vec<Value>, CollectionWitness, heap::HeapStats) {
        let ip = vm.ip();
        let stack = vm.stack().to_vec();
        let host = &mut vm.host_context();
        (
            ip,
            stack,
            *host.scope_state::<CollectionWitness>().unwrap(),
            heap::stats(host).unwrap(),
        )
    }
    let before = snapshot(&mut vm);
    assert_eq!(before.0, 0);
    assert_eq!(before.2, CollectionWitness::default());
    assert_eq!(before.3.live_nodes, 0);
    let [op, lo, hi, 0, ..] = vm.program().code.as_slice() else {
        panic!("missing entry call")
    };
    assert_eq!(*op, vm::OpCode::Call as u8);
    let import = usize::from(u16::from_le_bytes([*lo, *hi]));
    assert_eq!(vm.program().imports[import].name, hosts::NEW_TABLE);

    vm.set_fuel(0);
    assert_eq!(vm.run().expect("initial zero-fuel run"), VmStatus::Yielded);
    assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
    let paused = snapshot(&mut vm);
    assert_eq!(
        paused, before,
        "first host instruction made progress before yielding"
    );

    vm.set_fuel(0);
    assert_eq!(vm.run().expect("zero-fuel retry"), VmStatus::Yielded);
    assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
    assert_eq!(snapshot(&mut vm), paused, "zero-fuel retry made progress");

    vm.set_fuel(1);
    assert_eq!(vm.run().expect("one-unit refuel"), VmStatus::Yielded);
    assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
    let after_first = snapshot(&mut vm);
    assert_eq!(after_first.0, 1 + vm::OpCode::Call.operand_len());
    assert_eq!(after_first.1.len(), 1);
    assert_eq!(
        after_first.2,
        CollectionWitness {
            allocations: 1,
            entry_allocations: 1,
            ..CollectionWitness::default()
        }
    );
    assert_eq!(after_first.3.live_nodes, 1);

    vm.set_fuel(1_000_000);
    assert_eq!(vm.run().expect("refueled run"), VmStatus::Halted);
    assert!(vm.ip() > paused.0, "refuel did not advance IP");
    assert_eq!(
        vm.stack(),
        &[Value::Float(1.0)],
        "guest result is only accepted after Halted"
    );
    let finished = vm
        .host_context()
        .scope_state::<CollectionWitness>()
        .copied()
        .expect("witness");
    assert_eq!(finished.collections, 1, "collection ran exactly once");
    assert_eq!(finished.collect_calls, 1);
    assert_eq!(finished.set_metatable_calls, 1);
    assert_eq!(finished.raw_len_calls, 1);
    assert_eq!(finished.live_nodes_after, 3);
    assert_eq!(finished.entry_allocations, 1, "entry new_table ran once");
    assert_eq!(finished.allocations, 4);
    assert_eq!(finished.edge_writes, 6);
    assert_eq!(finished.returns, 1);
}

// Keep the exact-int helper exercised on the witnessed value.
#[test]
fn exact_integer_witness_accepts_only_integral_values() {
    assert_exact_int(&Value::Float(1.0), 1);
    assert_exact_int(&Value::Int(2), 2);
    assert_eq!(exact_int(&Value::Float(1.5)), None);
    assert_eq!(exact_int(&Value::String("1".to_string().into())), None);
}

#[test]
fn foreign_unit_with_matching_geometry_cannot_seal() {
    let original = analyzed("collectgarbage('collect')\n");
    let foreign = analyzed("collectgarbage('restart')\n");
    assert_eq!(original.source_len(), foreign.source_len());
    let draft = plan::plan(&original, &catalog(), profile()).unwrap();
    let error = plan::validate_plan(&foreign, &catalog(), profile(), draft)
        .expect_err("same-geometry foreign unit sealed");
    assert_eq!(error.phase, Phase::Validate);
    assert_eq!(error.kind, PlanErrorKind::ForeignUnit);
}

#[test]
fn plan_node_and_host_call_bounds_are_independent() {
    let source = "local weak = {}\ndo end\n";
    let profile = profile().with_caps(plan::Caps {
        plan_nodes: 2,
        ..S1A_CAPS
    });
    let accepted = analyzed("local weak = {}\n");
    let draft = plan::plan(&accepted, &catalog(), &profile).unwrap();
    assert_eq!(
        plan::validate_plan(&accepted, &catalog(), &profile, draft)
            .unwrap()
            .budget()
            .plan_nodes,
        2
    );
    let error = plan::plan(&analyzed(source), &catalog(), &profile).unwrap_err();
    assert_eq!(
        error.kind,
        PlanErrorKind::CapExceeded {
            cap: "plan_nodes",
            used: 3,
            limit: 2
        }
    );
    let narrow_source = profile.with_caps(plan::Caps {
        source_bytes: 15,
        ..S1A_CAPS
    });
    assert_eq!(
        plan::analyze_with_caps("local weak = {}", narrow_source.caps)
            .unwrap()
            .source_len(),
        15
    );
    assert_eq!(
        plan::analyze_with_caps("local weak = {}\n", narrow_source.caps)
            .unwrap_err()
            .phase,
        Phase::Analyze
    );
    let error = plan::plan(&accepted, &catalog(), &narrow_source).unwrap_err();
    assert_eq!(
        error.kind,
        PlanErrorKind::CapExceeded {
            cap: "source_bytes",
            used: 16,
            limit: 15
        }
    );

    let source = format!("local weak = {{}}\n{}", "weak.field = {}\n".repeat(127));
    let expanded = planned(&source);
    assert_eq!(expanded.budget().instructions, 128);
    assert_eq!(expanded.budget().host_calls, 255);
    assert_eq!(
        expanded.budget().host_calls,
        expanded.caps().host_call_reachable_max()
    );
    assert!(expanded.budget().host_calls < expanded.caps().host_calls_absolute);
    let narrow = plan::s1a_profile().with_caps(plan::Caps {
        host_calls_absolute: 254,
        ..S1A_CAPS
    });
    let error = plan::plan(&analyzed(&source), &catalog(), &narrow).unwrap_err();
    assert_eq!(
        error.kind,
        PlanErrorKind::CapExceeded {
            cap: "host_calls",
            used: 255,
            limit: 254
        }
    );
    let error = plan_error(&format!("{source}weak.field = {{}}\n"));
    assert_eq!(
        error.kind,
        PlanErrorKind::CapExceeded {
            cap: "instructions",
            used: 129,
            limit: 128
        }
    );
}

#[test]
fn builtin_diagnostics_follow_binding_and_physical_coordinates() {
    for newline in ["\r", "\n", "\r\n", "\n\r"] {
        let source = format!("-- π{newline}local a = {{}}{newline}  rawlen = a");
        let error = plan_error(&source);
        assert_eq!(
            error.kind,
            PlanErrorKind::BuiltinWrite {
                spelling: "rawlen".into()
            }
        );
        assert_eq!((error.line, error.column), (3, 3));
        assert_eq!(
            error.span,
            ast::Span::new(
                source.find("rawlen").unwrap(),
                source.find("rawlen").unwrap() + 6
            )
        );
        let source = format!("local a = {{}}{newline}  a.field = a{newline}  return rawlen(a)");
        let ir = emit::emit(&planned(&source)).unwrap();
        let [
            vm::Stmt::Let { line: 1, .. },
            vm::Stmt::Let { line: 2, .. },
            vm::Stmt::Expr { line: 3, .. },
        ] = ir.stmts.as_slice()
        else {
            panic!("wrong IR lines: {:?}", ir.stmts);
        };
    }
    for source in ["function rawlen.field() end", "function rawlen:field() end"] {
        assert_eq!(
            plan_error(source).kind,
            PlanErrorKind::UnsupportedStatement {
                shape: "function declaration"
            }
        );
    }
    assert_eq!(
        plan_error("function rawlen() end").kind,
        PlanErrorKind::BuiltinWrite {
            spelling: "rawlen".into()
        }
    );
    assert_eq!(
        plan_error("local rawlen = {}\nrawlen = {}").kind,
        PlanErrorKind::UnsupportedTarget {
            shape: "local name assignment target"
        }
    );
    assert_eq!(
        plan_error("local t = {}\nt.key = rawlen").kind,
        PlanErrorKind::UnsupportedExpression {
            shape: "global name value"
        }
    );
    let local_builtins = planned(
        "local rawlen = {}\nlocal _G = {}\nlocal _ENV = {}\n_G.rawlen = rawlen\n_ENV.rawlen = rawlen\nrawlen.rawlen = rawlen",
    );
    assert_eq!(local_builtins.budget().instructions, 6);
}

#[test]
fn collection_roots_reject_foreign_expired_and_future_bindings() {
    use plan::DraftCorruption::*;
    assert_eq!(
        corruption_error(FIXTURE_SOURCE, ExpiredRoot).kind,
        PlanErrorKind::RootNotLive {
            site: 1,
            binding: 3
        }
    );
    assert_eq!(
        corruption_error(FIXTURE_SOURCE, ForeignRoot).kind,
        PlanErrorKind::RootNotLive {
            site: 1,
            binding: 999
        }
    );
    let source = format!(
        "{}local future = {{}}\nreturn rawlen(weak)\n",
        FIXTURE_SOURCE.split("return rawlen").next().unwrap()
    );
    assert_eq!(
        corruption_error(&source, FutureRoot).kind,
        PlanErrorKind::RootNotLive {
            site: 1,
            binding: 4
        }
    );
}

#[test]
fn collection_root_capacity_matches_real_heap_at_16_and_refuses_17() {
    let source = |count| {
        let mut text = (0..count)
            .map(|id| format!("local a{id} = {{}}\n"))
            .collect::<String>();
        text.push_str("collectgarbage('collect')\nreturn rawlen(a0)\n");
        text
    };
    let at_cap = source(16);
    assert_eq!(
        planned(&at_cap).sites()[0].roots,
        (0..16).collect::<Vec<_>>()
    );
    let program = vm::compile_source_with_flavor_and_options(
        &at_cap,
        SourceFlavor::Lua,
        CompileSourceFileOptions::new()
            .with_source_plugin(&NORMAL_PLUGIN)
            .with_host_api_catalog(catalog()),
    )
    .expect("root-cap witness compiles")
    .program;
    let outcome = run_program(program, CollectionDecision { enabled: true });
    assert_eq!(outcome.status, VmStatus::Halted);
    assert_eq!(outcome.result, Some(0));
    assert_eq!(outcome.witness.collections, 1);
    assert_eq!(
        (outcome.live_nodes, outcome.peak_roots, outcome.live_roots),
        (16, 16, 0)
    );

    let too_many = source(17);
    let expected = PlanErrorKind::CapExceeded {
        cap: "collection_roots",
        used: 17,
        limit: 16,
    };
    assert_eq!(plan_error(&too_many).kind, expected);
    let widened = profile().with_caps(plan::Caps {
        collection_roots: 17,
        ..S1A_CAPS
    });
    let unit = plan::analyze_with_caps(&too_many, widened.caps).unwrap();
    let error = plan::plan(&unit, &catalog(), &widened).expect_err("custom cap cannot widen heap");
    assert_eq!(error.phase, Phase::Plan);
    assert_eq!(error.kind, expected);
    assert_eq!((error.line, error.column), (18, 1));
}
