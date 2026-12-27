// Acceptance for production strict Lua planning and execution.
// Included into the spike module root so exact selectors stay
// `lua_plan_ir_spike::<test_name>`.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use pd_vm_compat_frontends::{LuaCollection, install_lua_runtime, register_lua_hosts};
use vm::{
    CompiledProgram, HostApiCatalog, HostFunctionRegistry, Value, Vm, VmStatus, VmYieldReason,
};

use plan::{BuiltinOp, Phase, PlanError, PlanErrorKind, PlannedUnit, S1A_CAPS};

const FIXTURE_SOURCE: &str = include_str!("../fixtures/luajit/file-entry-weak-self-cycle.lua");

fn profile() -> &'static plan::Profile {
    plan::s1a_profile()
}

fn catalog() -> Arc<HostApiCatalog> {
    static CATALOG: OnceLock<Arc<HostApiCatalog>> = OnceLock::new();
    Arc::clone(CATALOG.get_or_init(catalogs::exact_catalog))
}

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/file-entry-weak-self-cycle.lua")
}

fn analyzed(source: &str) -> plan::Unit<'_> {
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
// Compile fixtures through the private sealed planner/emitter test plugin.
// ---------------------------------------------------------------------------

struct SealedPlanPlugin;

static SEALED_PLAN_PLUGIN: SealedPlanPlugin = SealedPlanPlugin;

impl vm::SourcePlugin for SealedPlanPlugin {
    fn descriptor(&self) -> vm::SourceFrontendDescriptor {
        vm::SourceFrontendDescriptor {
            id: pd_vm_compat_frontends::LUA_FRONTEND_ID,
            extensions: &["lua"],
            typing_policy: vm::FrontendTypingPolicy::Dynamic,
            supports_ownership_checking: false,
        }
    }

    fn parse_source(
        &self,
        source: &str,
        _context: &vm::SourceFrontendContext<'_>,
    ) -> Result<vm::FrontendIr, vm::ParseError> {
        let planned = plan::seal_source(source, &catalog())
            .map_err(|err| vm::ParseError::new(err.to_string()))?;
        emit::emit(&planned).map_err(|err| vm::ParseError::new(format!("{err:?}")))
    }

    fn parse_module_imports(
        &self,
        _source: &str,
        _path: &std::path::Path,
        _context: &vm::SourceFrontendContext<'_>,
    ) -> Result<Vec<vm::ModuleImport>, vm::SourcePathError> {
        Ok(Vec::new())
    }
}

fn sealed_plan_compile_options() -> vm::CompileSourceFileOptions {
    vm::CompileSourceFileOptions::new().with_source_plugin(&SEALED_PLAN_PLUGIN)
}

fn compile_fixture() -> CompiledProgram {
    vm::compile_source_file_with_options(fixture_path(), sealed_plan_compile_options())
        .unwrap_or_else(|error| panic!("sealed plan compile failed: {error}"))
}

/// Compile an inline source through the private sealed plan/emit test plugin.
fn compile_source(source: &str) -> vm::Program {
    vm::compile_source_with_flavor_and_options(
        source,
        pd_vm_compat_frontends::LUA_FLAVOR,
        sealed_plan_compile_options(),
    )
    .unwrap_or_else(|error| panic!("sealed plan compile failed: {error}"))
    .program
}

/// One decoded VMBC instruction: absolute ip, opcode and its raw operands.
type Decoded = (usize, vm::OpCode, Vec<u8>);

fn decode_vmbc(code: &[u8]) -> Vec<Decoded> {
    let mut ip = 0;
    let mut out = Vec::new();
    while ip < code.len() {
        let op = vm::OpCode::try_from(code[ip]).expect("known opcode");
        let next = ip + 1 + op.operand_len();
        out.push((ip, op, code[ip + 1..next].to_vec()));
        ip = next;
    }
    out
}

/// The static `Call` operand is `import:u16` little-endian then `argc:u8`.
fn call_import(operands: &[u8]) -> usize {
    usize::from(operands[0]) | (usize::from(operands[1]) << 8)
}

fn import_index(program: &vm::Program, name: &str) -> usize {
    program
        .imports
        .iter()
        .position(|import| import.name == name)
        .unwrap_or_else(|| panic!("program has no {name} import"))
}

fn jump_target(operands: &[u8]) -> usize {
    usize::try_from(u32::from_le_bytes(
        operands.try_into().expect("u32 operand"),
    ))
    .expect("target fits usize")
}

fn replace_rawlen(
    unit: &plan::Unit<'_>,
    plan: PlannedUnit,
    name: &str,
) -> Result<PlannedUnit, PlanError> {
    let catalog = if name == catalogs::RAW_LEN_ALT {
        Arc::new(catalogs::build_catalog(catalogs::CatalogVariant::AlternateRawLen).unwrap())
    } else {
        catalog()
    };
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

fn bind_program(program: vm::Program, collection: LuaCollection) -> Vm {
    let mut vm = Vm::new(program);
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("canonical host registration");
    registry
        .bind_vm_cached(&mut vm)
        .expect("exact schema binding");
    install_lua_runtime(&mut vm, collection).expect("canonical per-VM state");
    vm
}

/// Binds the same hosts without installing the per-VM runtime, which is what
/// Core's file runner does before the first host call bootstraps it.
fn bind_cold_program(program: vm::Program) -> Vm {
    let mut vm = Vm::new(program);
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("canonical host registration");
    registry
        .bind_vm_cached(&mut vm)
        .expect("exact schema binding");
    vm
}

fn run_program(program: vm::Program, collection: LuaCollection, expected: i64) {
    let mut vm = bind_program(program, collection);
    assert_eq!(vm.run().expect("vm run"), VmStatus::Halted);
    let [result] = vm.stack() else {
        panic!("unexpected stack: {:?}", vm.stack())
    };
    assert_exact_int(result, expected);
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

fn coarse(schema: &vm::HostTypeSchema) -> vm::ValueType {
    match schema {
        vm::HostTypeSchema::Float => vm::ValueType::Float,
        vm::HostTypeSchema::String => vm::ValueType::String,
        vm::HostTypeSchema::Bool => vm::ValueType::Bool,
        _ => vm::ValueType::Unknown,
    }
}

// ---------------------------------------------------------------------------
// B. Shadowing of every admitted builtin refuses at the resolved use span.
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// D. Unsupported statement / expression / call / target shapes.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// E. The one-armed `if`: structural descent, a nested emit buffer, a real run.
// ---------------------------------------------------------------------------

#[test]
fn two_armed_if_charges_both_arms_to_the_static_budget() {
    let source = "local n = 0\nif n < 1 then\n n = 1\nelse\n n = 10\n n = n - 1\nend\nreturn n\n";
    let plan = planned(source);
    let budget = plan.budget();
    assert_eq!(budget.instructions, 6, "branch plus all three arm stores");
    assert_eq!(budget.blocks, 2);
    assert_eq!((budget.ast_nodes, budget.plan_nodes), (19, 19));
    assert_eq!(
        (
            budget.bindings,
            budget.locals,
            budget.call_sites,
            budget.host_calls
        ),
        (1, 1, 0, 1)
    );
    emit::emit(&plan).expect("emitter agrees with the static instruction budget");

    let plan = planned("local n = 0\nif n < 1 then else end\nreturn n\n");
    assert_eq!(plan.budget().blocks, 2, "even an empty else is a block");
    assert_eq!(
        plan.budget().instructions,
        3,
        "one branch, no arm instructions"
    );
    assert_eq!((plan.budget().ast_nodes, plan.budget().plan_nodes), (8, 8));
}

#[test]
fn numeric_for_witnesses_halt_with_exact_stacks() {
    for (source, expected) in [
        ("local n = 0; for i = 1, 3 do n = n + i end; return n", 6.0),
        ("local n = 0; for i = 3, 1 do n = n + i end; return n", 0.0),
        (
            "local n = 0; for i = 3, 1, -1 do n = n + i end; return n",
            6.0,
        ),
        (
            "local t = {}; for i = 1, 3 do t[i] = i end; local x = t[2]; return x",
            2.0,
        ),
        (
            "local n = 0; for i = 1, 32, 1 do n = n + 1 end; return n",
            32.0,
        ),
    ] {
        assert_eq!(run_value(source), Value::Float(expected), "{source}");
    }
}

#[test]
fn numeric_for_exact_rawlen_halts_and_snapshots_the_limit() {
    let prefix = "local t = {1, 2}; t[3] = 3;";
    for (edit, body, want) in [
        ("", "n = n + 1", 3.0),
        ("t[1] = nil;", "n = n + 1", 0.0),
        ("t[2] = nil;", "n = n + 1", 1.0),
        ("", "n = n + 1; t[3] = nil", 3.0),
        ("t[4] = 'x';", "n = n + 1", 4.0),
        ("t[\"4\"] = 'x';", "n = n + 1", 3.0),
    ] {
        let source =
            format!("{prefix} {edit} local n = 0; for i = 1, rawlen(t) do {body} end; return n");
        assert_eq!(run_value(&source), Value::Float(want), "{source}");
    }
    // The exact trip count also drives post-loop numeric reads, including
    // writes keyed by the visible index.
    assert_eq!(
        run_value(
            "local t = {1, 2}; local dst = {}; for i = 1, rawlen(t) do dst[i] = i end; local n = dst[2]; return n"
        ),
        Value::Float(2.0)
    );
}

#[test]
fn numeric_for_binds_its_own_read_only_index() {
    let source = "local i = 20; local n = 0; for i = -1.5, 1 do n = n + i end; n = n + i; return n";
    let plan = planned(source);
    let ir = emit::emit(&plan).expect("emit numeric for");
    assert_eq!(
        ir.stmts
            .iter()
            .filter(|stmt| matches!(stmt, vm::Stmt::For { .. }))
            .count(),
        1
    );
    assert_eq!(run_value(source), Value::Float(18.5));
}

#[test]
fn bounded_loops_admit_numeric_key_userdata_stores() {
    for body in [
        "for i = 1, 2 do t[1] = u end",
        "local i = 1; while i < 3 do t[1] = u; i = i + 1 end",
    ] {
        let source =
            format!("local t = {{}}; local u = newproxy(false); {body}; return rawequal(t[1], u)");
        assert_eq!(run_value(&source), Value::Bool(true), "{source}");
    }
}

#[test]
fn numeric_table_read_binds_a_number() {
    let source = "local t = {}\nt[1] = 6\nlocal n = t[1.0]\nn = t[1]\nreturn n\n";
    assert_eq!(run_value(source), Value::Float(6.0));
}

const NUMBER_READ_ARITHMETIC: &str =
    include_str!("../fixtures/luajit/strict-number-read/arithmetic.lua");
const NUMBER_READ_FORWARDING: &str =
    include_str!("../fixtures/luajit/strict-number-read/anti-forwarding.lua");
const NUMBER_READ_HOST: &str = "lua_internal::read_number";

#[test]
fn named_number_field_binds_from_dot_and_literal_writes() {
    for (source, want) in [
        ("local t = {}; t.n = 11; local n = t.n; return n", 11.0),
        ("local t = {}; t['n'] = 21; local n = t.n; return n", 21.0),
        (
            "local t = {}; t.n = 1; t['n'] = 31; local n = t.n; return n",
            31.0,
        ),
        (
            "local t = {}; do t.n = 41 end; local n = t.n; return n",
            41.0,
        ),
    ] {
        assert_eq!(run_value(source), Value::Float(want), "{source}");
    }
}

const NAMED_READ_HOST: &str = "lua_internal::read_named_number";

fn assert_named_read_refusal(source: &str, error: PlanError, phase: Phase, shape: &'static str) {
    let start = source.rfind("t.n").unwrap() as u32;
    assert_eq!(error.phase, phase, "{source}: {error}");
    assert_eq!(
        (error.span.start, error.span.end),
        (start, start + 3),
        "{source}: {error}"
    );
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedExpression { shape },
        "{source}: {error}"
    );
}

#[test]
fn named_number_field_proves_presence_type_and_binding_identity() {
    let missing = "this key is missing at the read";
    let non_number = "this key holds a non-number at the read";
    for (source, why) in [
        ("local t = {}; local n = t.n; return n", missing),
        (
            "local t = {}; t.n = 7; t['n'] = nil; local n = t.n; return n",
            missing,
        ),
        (
            "local t = {}; t['n'] = 7; t.n = '7'; local n = t.n; return n",
            non_number,
        ),
        (
            "local t = {}; t.n = true; local n = t.n; return n",
            non_number,
        ),
        (
            "local t = {}; t.n = 1; do local t = {}; local n = t.n end; return 4",
            missing,
        ),
        (
            "local t = {}; do local t = {}; t.n = 1 end; local n = t.n; return n",
            missing,
        ),
        (
            "local t = {}; local k = 'n'; t[k] = 7; local n = t.n; return n",
            "not every path establishes a number at this key",
        ),
        (
            "local t = {}; t.n = 7; local k = 'n'; t[k] = nil; local n = t.n; return n",
            "not every path establishes a number at this key",
        ),
    ] {
        assert_named_read_refusal(source, seal_refusal(source), Phase::Plan, why);
    }
    for (source, want) in [
        (
            "local t = {}; t.n = 7; do local t = {}; t.n = 8 end; local n = t.n; return n",
            7.0,
        ),
        (
            "local t = {}; t['\\110'] = 29; local n = t.n; return n",
            29.0,
        ),
        (
            "local t = { 7 }; t.n = 8; t['1'] = 'x'; local n = t.n; return n",
            8.0,
        ),
        (
            "local t = {}; local k = 'n'; t[k] = nil; t.n = 3; local n = t.n; return n",
            3.0,
        ),
    ] {
        assert_eq!(run_value(source), Value::Float(want), "{source}");
    }
    let both = "local t = { 7 }; t.n = 8; t['1'] = 'x'; local n = t.n; local a = t[1]; return a";
    assert_eq!(
        seal_refusal(both).kind,
        PlanErrorKind::UnsupportedExpression {
            shape: "numeric-looking string write key is not admitted with numeric table reads",
        }
    );
}

#[test]
fn named_number_field_tracks_flow_and_metatable_direction() {
    for (control, source, want) in [
        (
            include_str!("../fixtures/luajit/strict-named-read/loop-write-control.lua"),
            include_str!("../fixtures/luajit/strict-named-read/loop-write-read.lua"),
            Some(7.0),
        ),
        (
            include_str!("../fixtures/luajit/strict-named-read/loop-no-trip-control.lua"),
            include_str!("../fixtures/luajit/strict-named-read/loop-no-trip-read.lua"),
            None,
        ),
        (
            include_str!("../fixtures/luajit/strict-named-read/branch-scalar-control.lua"),
            include_str!("../fixtures/luajit/strict-named-read/branch-scalar-read.lua"),
            Some(7.0),
        ),
        (
            include_str!("../fixtures/luajit/strict-named-read/nested-write-control.lua"),
            include_str!("../fixtures/luajit/strict-named-read/nested-write-read.lua"),
            Some(7.0),
        ),
    ] {
        assert_eq!(run_value(control), Value::Float(4.0));
        if let Some(want) = want {
            assert_eq!(run_value(source), Value::Float(want));
        } else {
            assert_named_read_refusal(
                source,
                seal_refusal(source),
                Phase::Plan,
                "this key is missing at the read",
            );
        }
    }
    // The same one-armed prefix halts without a read. The proof must not
    // turn its conditional write into an unconditional numeric fact.
    let branch = "local t = {}\nlocal k = 1\nif k < 2 then t.n = 7 end\n";
    assert_eq!(run_value(&format!("{branch}return 4")), Value::Float(4.0));
    let source = format!("{branch}local n = t.n; return n");
    assert_named_read_refusal(
        &source,
        seal_refusal(&source),
        Phase::Plan,
        "not every path establishes a number at this key",
    );
    let source = branch.replace("local k", "t.n = 3\nlocal k") + "local n = t.n; return n";
    assert_eq!(run_value(&source), Value::Float(7.0));

    let source = "local t = {}; local m = {}; local v = {}; v.n = 7; m.__index = v; setmetatable(t, m); local n = t.n; return n";
    let weak = "local t = {}; local m = {}; t.n = 7; m.__mode = 'v'; setmetatable(t, m); local n = t.n; return n";
    let detached = "local t = {}; local m = {}; t.n = 7; setmetatable(t, m); setmetatable(t, nil); local n = t.n; return n";
    for source in [source, weak, detached] {
        assert_eq!(
            run_value(&source.replace("local n = t.n; return n", "return 4")),
            Value::Float(4.0)
        );
        assert_named_read_refusal(
            source,
            seal_refusal(source),
            Phase::Plan,
            "the read table may have had a metatable set",
        );
    }
    assert_eq!(
        run_value(
            "local t = {}; local m = {}; m.n = 7; setmetatable(t, m); local n = m.n; return n"
        ),
        Value::Float(7.0)
    );
}

#[test]
fn unpack_packed_default_ignores_mutated_n_and_reads_in_order() {
    let source =
        "local t = table.pack(11, 22, 33); t.n = 1; local a, b, c = table.unpack(t); return c";
    assert_eq!(run_value(source), Value::Float(33.0));
    let catalog = catalog();
    let sealed = plan::seal_source(source, &catalog).unwrap();
    let [
        ..,
        plan::PlanStmt::UnpackLocals {
            operands,
            positions: plan::unpack::Fixed::Triple(positions),
            ..
        },
        plan::PlanStmt::Return { .. },
    ] = sealed.chunk().stmts.as_slice()
    else {
        panic!("expected a three-position unpack statement");
    };
    assert_eq!(operands.receiver.1, 0);
    assert!(matches!(
        positions.map(|(_, result)| result),
        [
            plan::unpack::ResultPlan::Number { key: 1, .. },
            plan::unpack::ResultPlan::Number { key: 2, .. },
            plan::unpack::ResultPlan::Number { key: 3, .. },
        ]
    ));
}

#[test]
fn unpack_packed_optional_end_preserves_border_refusal_spans() {
    let shape = "table.unpack default end requires a proven unique sequence border";
    for (args, span) in [("t", "t"), ("t, nil", "t"), ("t, nil, nil", "nil")] {
        let source = format!(
            "local t = table.pack(11, nil, 33); local a, b, c = table.unpack({args}); return 0"
        );
        assert_unpack_refusal(&source, span, shape);
    }
    let prefix = "local t = table.pack(11, 22, 33); local k = 4; t[k] = 44;";
    let refused = format!("{prefix} local a, b, c = table.unpack(t, nil, nil); return 0");
    assert_unpack_refusal(&refused, "nil", shape);
    let explicit = format!(
        "{prefix} t[1] = 11; t[2] = 22; t[3] = 33; local a, b, c = table.unpack(t, nil, 3); return c"
    );
    assert_eq!(run_value(&explicit), Value::Float(33.0));
}

#[test]
fn unpack_packed_optional_bounds_follow_writes_and_pad_with_nil() {
    for (prefix, args, result, expected) in [
        (
            "table.pack(11, nil, 33); t[2] = 22",
            "t, nil, nil",
            "c",
            33.0,
        ),
        ("table.pack(11, 22, 33); t.n = 1", "t, nil", "c", 33.0),
        ("table.pack(11, 22); t[0] = 7", "t", "b", 22.0),
        ("table.pack(11, 22); t[0] = 7", "t, 0, nil", "a", 7.0),
        ("table.pack(11); t[0] = 7", "t, 0, 0", "a", 7.0),
        (
            "table.pack(11); t[2147483647] = 77",
            "t, 2147483647, 2147483647",
            "a",
            77.0,
        ),
    ] {
        let source =
            format!("local t = {prefix}; local a, b, c = table.unpack({args}); return {result}");
        assert_eq!(run_value(&source), Value::Float(expected), "{source}");
    }
    for (prefix, args, result, length) in [
        ("table.pack(11, 22, 33); t[3] = nil", "t, nil", "c", 0.0),
        ("table.pack(11); t[1] = nil", "t, nil, nil", "a", 0.0),
        ("table.pack(11, nil, 33)", "t, nil, 3", "b", 0.0),
        ("table.pack(11, 0, 33)", "t, nil, 3", "b", 1.0),
        (
            "table.pack(11); t[2147483647] = 77",
            "t, 2147483647, 2147483647",
            "c",
            0.0,
        ),
    ] {
        let source = format!(
            "local t = {prefix}; local a, b, c = table.unpack({args}); local m = {{7}}; m[1] = {result}; return rawlen(m)"
        );
        assert_eq!(run_value(&source), Value::Float(length), "{source}");
    }
}

#[test]
fn unpack_packed_default_end_checks_full_width_before_selected_keys() {
    let call = "table.unpack(t, nil, nil)";
    for end in [32, 33] {
        // The nonnumeric last key establishes the border even though no
        // destination selects it.
        let mut prefix = String::from("local t = table.pack(11, 22, 33);");
        for key in 4..end {
            prefix.push_str(&format!(" t[{key}] = 7;"));
        }
        prefix.push_str(&format!(" t[{end}] = 'unselected';"));
        let source = format!("{prefix} local a, b, c = {call}; return c");
        let width = "table.unpack range width exceeds 32";
        if end == 32 {
            assert_eq!(run_value(&source), Value::Float(33.0));
        } else {
            assert_unpack_refusal(&source, call, width);
        }
        let source = format!("{prefix} t[3] = 'selected'; local a, b, c = {call}; return 0");
        let shape = if end == 32 {
            "table.unpack third key must be definitely numeric or absent"
        } else {
            width
        };
        assert_unpack_refusal(&source, call, shape);
    }
}

#[test]
fn unpack_packed_bounds_ignore_mutated_n_and_unselected_strings() {
    for init in ["{11, 22, 33}", "table.pack(11, 22, 33)"] {
        let source =
            format!("local t = {init}; t.n = 1; local a, b = table.unpack(t, 2, 3); return b");
        assert_eq!(run_value(&source), Value::Float(33.0));
    }
    let source = "local t = table.pack(11, 22, 33); t[4] = 'ignored'; local a, b, c = table.unpack(t, 1, 4); return c";
    assert_eq!(run_value(source), Value::Float(33.0));
    let selected = "local t = table.pack(11, 22, 33); t[3] = 'bad'; local a, b, c = table.unpack(t, 1, 4); return 0";
    assert_unpack_refusal(
        selected,
        "table.unpack(t, 1, 4)",
        "table.unpack third key must be definitely numeric or absent",
    );
}

#[test]
fn unpack_packed_uses_existing_numeric_write_guard() {
    let prefix = "local t = table.pack(11); t['1'] = 7;";
    let source = format!("{prefix} local a = table.unpack(t, 1, 1); return a");
    assert_unpack_refusal(
        &source,
        "'1'",
        "numeric-looking string write key is not admitted with numeric table reads",
    );
    let source = format!(
        "{prefix} local a = table.unpack(t, 2, 2); local m = {{7}}; m[1] = a; return rawlen(m)"
    );
    assert_eq!(run_value(&source), Value::Float(0.0));
}

#[test]
fn unpack_three_locals_reads_three_ordered_positions() {
    let source = "\
        local t = {1, 2, 30, 400, 5}\n\
        local t, b, c = table.unpack(t, 2, 4)\n\
        local n = t + t\n\
        n = n + t\n\
        n = n + b\n\
        n = n + b\n\
        n = n + c\n\
        return n\n";
    assert_eq!(run_value(source), Value::Float(466.0));
    let catalog = catalog();
    let sealed = plan::seal_source(source, &catalog).unwrap();
    let budget = sealed.budget();
    assert_eq!(
        (budget.bindings, budget.locals, budget.instructions),
        (5, 8, 19)
    );
    assert_eq!((budget.call_sites, budget.host_calls), (3, 10));
    let plan::PlanStmt::UnpackLocals {
        operands,
        positions: plan::unpack::Fixed::Triple(positions),
        ..
    } = &sealed.chunk().stmts[1]
    else {
        panic!("expected a single three-position unpack statement");
    };
    assert_eq!(operands.receiver.1, 0);
    assert_eq!(positions.map(|(binding, _)| binding), [1, 2, 3]);
    assert!(matches!(
        positions.map(|(_, result)| result),
        [
            plan::unpack::ResultPlan::Number { key: 2, .. },
            plan::unpack::ResultPlan::Number { key: 3, .. },
            plan::unpack::ResultPlan::Number { key: 4, .. },
        ]
    ));
    for (names, expr) in [
        ("t, b, c", "t - b"),
        ("a, t, c", "a - t"),
        ("a, b, t", "a - b"),
    ] {
        let third = if names.ends_with('t') { "t" } else { "c" };
        let source = format!(
            "local t = {{11, 23, 47}}; local {names} = table.unpack(t); local n = {expr}; n = n + {third}; return n"
        );
        assert_eq!(run_value(&source), Value::Float(35.0), "{source}");
    }
}

#[test]
fn unpack_two_locals_reads_two_ordered_positions() {
    let source =
        "local t = {10, 20, 30}; local a, b = table.unpack(t, 2, 3); local n = a - b; return n";
    assert_eq!(run_value(source), Value::Float(-10.0));
    let catalog = catalog();
    let sealed = plan::seal_source(source, &catalog).unwrap();
    let budget = sealed.budget();
    assert_eq!(
        (budget.bindings, budget.locals, budget.instructions),
        (4, 6, 11)
    );
    assert_eq!((budget.call_sites, budget.host_calls), (2, 7));
    let pair = sealed
        .chunk()
        .stmts
        .iter()
        .find(|stmt| matches!(stmt, plan::PlanStmt::UnpackLocals { .. }))
        .unwrap();
    let plan::PlanStmt::UnpackLocals {
        operands,
        positions: plan::unpack::Fixed::Pair(positions),
        ..
    } = pair
    else {
        unreachable!()
    };
    assert_eq!(positions.map(|(binding, _)| binding), [1, 2]);
    assert_eq!(operands.receiver.1, 0);
    assert!(matches!(
        positions.map(|(_, result)| result),
        [
            plan::unpack::ResultPlan::Number { key: 2, .. },
            plan::unpack::ResultPlan::Number { key: 3, .. }
        ]
    ));
    assert_eq!(
        run_value(
            "local t = {11, 20, 30}; local a, b = table.unpack(t); t[1] = 91; t[2] = 92; local n = a - b; return n"
        ),
        Value::Float(-9.0)
    );
    let source = "local t = {11, 23}; local dst = {}; for i = 1, rawlen(t) do dst[i] = i end; local a, b = table.unpack(dst); local n = a - b; return n";
    assert_eq!(run_value(source), Value::Float(-1.0));
    let source = "local t = {1}; t[3] = 3; local n = 0; for i = 1, rawlen(t) do n = n + 1 end; local a, b = table.unpack(t, 2, 1); return n";
    assert_eq!(run_value(source), Value::Float(1.0));
}

#[test]
fn unpack_local_reads_the_first_adjusted_number() {
    for (source, expected) in [
        (
            "local t = {10, 20}\nlocal n = table.unpack(t)\nreturn n",
            10.0,
        ),
        (
            "local t = {10, 20}; local n = table.unpack(t, 2); return n",
            20.0,
        ),
        (
            "local t = {10, 20}; t.n = 0; local n = table.unpack(t, nil, nil); return n",
            10.0,
        ),
        (
            "local t = {}; t[0] = 30; local n = table.unpack(t, 0, 0); return n",
            30.0,
        ),
        (
            "local t = {}; t[2147483647] = 40; local n = table.unpack(t, 2147483647, 2147483647); return n",
            40.0,
        ),
        (
            "local t = {}; t[1] = 10; t[3] = 30; local n = table.unpack(t, 1, 32); return n",
            10.0,
        ),
        (
            "local t = {10}; t[2] = 'other'; local n = table.unpack(t, 1, 2); return n",
            10.0,
        ),
    ] {
        assert_eq!(run_value(source), Value::Float(expected), "{source}");
    }
    // More than one independent single-local declaration is still scalar.
    assert_eq!(
        run_value(
            "local t = {10, 20}; local a = table.unpack(t); local b = table.unpack(t, 2); local n = a + b; return n"
        ),
        Value::Float(30.0)
    );
}

#[test]
fn unpack_explicit_range_keeps_legacy_scalar_rawlen_loop() {
    let prefix = "local t = {1}; t[3] = 3; local n = 0; for i = 1, rawlen(t) do n = n + 1 end;";
    assert_eq!(run_value(&format!("{prefix} return n")), Value::Float(1.0));
    assert_eq!(
        run_value(&format!("{prefix} local x = t[1]; return x")),
        Value::Float(1.0)
    );
    for result in ["n", "x"] {
        let source = format!("{prefix} local x = table.unpack(t, 1, 1); return {result}");
        assert_eq!(run_value(&source), Value::Float(1.0), "{source}");
    }
    let default_end = format!("{prefix} local x = table.unpack(t); return x");
    assert_unpack_refusal(
        &default_end,
        "t",
        "table.unpack default end requires a proven unique sequence border",
    );

    let dense = "local t = {1, 2}; local dst = {}; for i = 1, rawlen(t) do dst[i] = i end; local x = table.unpack(dst, 2, 2); return x";
    assert_eq!(run_value(dense), Value::Float(2.0));
    let sparse = "local t = {1}; t[3] = 3; local dst = {}; for i = 1, rawlen(t) do dst[i] = i end; local x = table.unpack(dst, 1, 1); return x";
    assert_unpack_refusal(
        sparse,
        "rawlen(t)",
        "numeric for rawlen bound requires a proven unique table border: a key above the border is present",
    );
    let length = format!("{prefix} local x = table.unpack(t, 1, 1); return #t");
    assert_unpack_refusal(
        &length,
        "rawlen(t)",
        "numeric for rawlen bound requires a proven unique table border: a key above the border is present",
    );
}

fn assert_unpack_refusal(source: &str, offending: &str, shape: &'static str) {
    let refusal = seal_refusal(source);
    let start = if offending == "t" {
        source.find("table.unpack(t").unwrap() + "table.unpack(".len()
    } else if offending == "table" {
        source.rfind("table.unpack").unwrap()
    } else {
        source.rfind(offending).unwrap()
    } as u32;
    assert_eq!(refusal.phase, Phase::Plan, "{source}: {refusal}");
    assert_eq!(
        (refusal.span.start, refusal.span.end),
        (start, start + offending.len() as u32),
        "{source}: {refusal}"
    );
    assert_eq!(
        refusal.kind,
        PlanErrorKind::UnsupportedExpression { shape },
        "{source}"
    );
}

#[test]
fn unpack_local_checks_bounds_before_adjusting() {
    let start = "table.unpack start requires nil or a nonnegative decimal i32 integer literal";
    let end = "table.unpack end requires nil or a nonnegative decimal i32 integer literal";
    for value in [
        "-1",
        "1.0",
        "1e0",
        "0x1",
        "2147483648",
        "'1'",
        "(1)",
        "true",
        "1LL",
    ] {
        let source = format!("local t = {{}}; local n = table.unpack(t, {value}, false); return 0");
        assert_unpack_refusal(&source, value, start);
        let source = format!("local t = {{}}; local n = table.unpack(t, 9, {value}); return 0");
        assert_unpack_refusal(&source, value, end);
    }
    for constructor in ["{}", "{10}"] {
        let source = format!("local t = {constructor}; local n = table.unpack(t, 1, 33); return 0");
        assert_unpack_refusal(
            &source,
            "table.unpack(t, 1, 33)",
            "table.unpack range width exceeds 32",
        );
    }
    let source = "local t = {}; local n = table.unpack(t, 0, 2147483647); return 0";
    assert_unpack_refusal(
        source,
        "table.unpack(t, 0, 2147483647)",
        "table.unpack range width exceeds 32",
    );
}

#[test]
fn unpack_local_limits_scope_receiver_and_layout() {
    for source in [
        "local t = {}; local n = (table.unpack(t)); return 0",
        "local t = {}; local n = table['unpack'](t); return 0",
        "local t = {}; local n = table:unpack(t); return 0",
        "local t = {}; local n = table.unpack(t)[1]; return 0",
        "local t = {}; local n = table.unpack(t), 2; return 0",
        "local t = {}; local n, m, p, q, r = table.unpack(t); return 0",
        "local t = {}; do local n = table.unpack(t) end; return 0",
        "local t = {}; local n = 1; n = table.unpack(t); return n",
        "local t = {}; return table.unpack(t)",
        "local t = {}; local n = table.unpack(t); return n",
    ] {
        assert_eq!(seal_refusal(source).phase, Phase::Plan, "{source}");
    }
    assert_unpack_refusal(
        "local table = {}; local t = {}; local n = table.unpack(t); return 0",
        "table",
        "table.unpack requires an unshadowed table namespace",
    );
    for (source, receiver) in [
        ("local n = table.unpack(global); return 0", "global"),
        ("local n = table.unpack({10}, true); return 0", "{10}"),
        (
            "local t = table.pack(10); local n = table.unpack(t, false); return 0",
            "t",
        ),
        ("local t = 5; local n = table.unpack(t); return 0", "t"),
    ] {
        assert_unpack_refusal(
            source,
            receiver,
            "table.unpack requires an ordinary table local in the same block",
        );
    }
    assert_eq!(
        seal_refusal("local t = {10}; local alias = t; local n = table.unpack(alias); return 0")
            .phase,
        Phase::Plan
    );
    for prefix in [
        "setmetatable(t, m);",
        "setmetatable(t, m); setmetatable(t, nil);",
    ] {
        let source = format!(
            "local t = {{10}}; local m = {{}}; {prefix} local n = table.unpack(t, 2, 1); return 0"
        );
        assert_unpack_refusal(
            &source,
            "t",
            "table.unpack receiver may have had a metatable set",
        );
    }
    assert_unpack_refusal(
        "local t = {10}; local m = {}; setmetatable(t, m); local n = table.unpack(t, false); return 0",
        "t",
        "table.unpack receiver may have had a metatable set",
    );
    let sparse = "local t = {10}; t[3] = 30; local n = table.unpack(t, 1, nil); return n";
    assert_unpack_refusal(
        sparse,
        "nil",
        "table.unpack default end requires a proven unique sequence border",
    );
    let mixed = "local t = {}; local k = 1; if k < 2 then t[1] = 10 end; local n = table.unpack(t, 1, 2); return 0";
    let refusal = seal_refusal(mixed);
    assert_eq!(refusal.phase, Phase::Plan);
    assert_eq!(
        refusal.kind,
        PlanErrorKind::UnsupportedExpression {
            shape: "table.unpack first key must be definitely numeric or absent"
        }
    );
}

#[test]
fn pack_local_preserves_arity_positions_and_mutable_n() {
    assert_eq!(
        run_value(
            "local t = table.pack(10, nil, 20, nil); local n = t.n; local v = t[3]; local result = n + v; return result"
        ),
        Value::Float(24.0)
    );
    assert_eq!(
        run_value("local t = table.pack(); local n = t.n; return n"),
        Value::Float(0.0)
    );
    assert_eq!(
        run_value("local t = table.pack(nil); local n = t.n; return n"),
        Value::Float(1.0)
    );
    assert_eq!(
        run_value(
            "local t = table.pack(nil, 10); t.n = 9; local n = t.n; local v = t[2]; local result = n + v; return result"
        ),
        Value::Float(19.0)
    );
}

#[test]
fn pack_text_keeps_scope_width_and_single_call_limits() {
    assert_eq!(
        run_value("local _ENV = {}; local t = table.pack(7); return 0"),
        Value::Float(0.0)
    );
    assert_eq!(
        run_value("do local _ENV = {} end; local t = table.pack('text'); return 0"),
        Value::Float(0.0)
    );
    assert_eq!(
        run_value("local _ENV = table.pack('text'); local n = _ENV.n; return n"),
        Value::Float(1.0)
    );
    let width_32 = format!(
        "local t = table.pack({}, ''); local n = t.n; return n",
        ["nil"; 31].join(", ")
    );
    assert_eq!(run_value(&width_32), Value::Float(32.0));
    let width_33 = format!(
        "local t = table.pack({}, ''); return 0",
        ["nil"; 32].join(", ")
    );
    let error = seal_refusal(&width_33);
    assert_eq!(error.phase, Phase::Plan);
    assert!(format!("{error:?}").contains("width exceeds 32"));
    for (source, token) in [
        (
            "local _ENV = {}; local t = table.pack('x'); return 0",
            "table",
        ),
        (
            "local table = {}; local t = table.pack('x'); return 0",
            "table",
        ),
        (r"local t = table.pack('ok', '\xFF'); return 0", r"'\xFF'"),
        ("local t = table.pack('', true); return 0", "true"),
        ("local v = 'x'; local t = table.pack('', v); return 0", "v"),
        (
            "local t = table.pack(5); local u = table.pack('x'); return 0",
            "table.pack('x')",
        ),
        (
            "local t = table.pack('x'); local u = table.pack(5); return 0",
            "table.pack(5)",
        ),
    ] {
        let error = seal_refusal(source);
        assert_eq!(error.phase, Phase::Plan, "{source}");
        assert_eq!(
            &source[error.span.start as usize..error.span.end as usize],
            token,
            "{error:?}"
        );
        assert!(error.span.start as usize >= source.find("table.pack(").unwrap());
    }
    assert_eq!(
        run_value(r"local t = table.pack('\xC3\xA9'); local n = t.n; return n"),
        Value::Float(1.0)
    );
}

#[test]
fn pack_text_seal_rechecks_decoded_bytes_and_call_owner() {
    let source = r"local t = table.pack(nil, 'a\0b', -0); return 0";
    let unit = analyzed(source);
    let catalog = catalog();
    let draft = || plan::plan(&unit, &catalog, profile()).unwrap();
    plan::validate_plan(&unit, &catalog, profile(), draft()).unwrap();
    let forged_text = plan::edit_pack_arguments_for_test(draft(), |args| {
        args[1].1 = plan::PackLiteral::Text("a\0c".into());
    });
    let forged_call = plan::retarget_text_pack_for_test(draft(), &catalog);
    let error = plan::validate_plan(&unit, &catalog, profile(), forged_text).unwrap_err();
    assert_eq!(error.phase, Phase::Validate);
    assert!(matches!(error.kind, PlanErrorKind::ShapeMismatch { .. }));
    let error = plan::validate_plan(&unit, &catalog, profile(), forged_call).unwrap_err();
    assert_eq!(error.phase, Phase::Validate);
    assert_eq!(error.kind, PlanErrorKind::CallOwnerMismatch { call: 0 });
    assert_eq!(
        &source[error.span.start as usize..error.span.end as usize],
        r"table.pack(nil, 'a\0b', -0)"
    );
}

#[test]
fn pack_local_isolates_all_sequence_length_consumers() {
    for (tail, operand) in [
        ("return #t", "t"),
        ("local n = #t; return n", "t"),
        ("local n = 0; n = #t; return n", "t"),
        ("return rawlen(t)", "rawlen(t)"),
        (
            "local n = 0; for i = 1, rawlen(t) do n = n + 1 end; return n",
            "rawlen(t)",
        ),
    ] {
        let dense = format!("local t = table.pack(10, 20, nil)\n{tail}");
        assert_eq!(run_value(&dense), Value::Float(2.0), "{tail}");
        let sparse = format!("local t = table.pack(10, nil, 20, nil)\n{tail}");
        let refusal = seal_refusal(&sparse);
        assert_eq!(refusal.phase, Phase::Plan);
        assert!(format!("{refusal:?}").contains("unique sequence border"));
        assert_eq!(
            &sparse[refusal.span.start as usize..refusal.span.end as usize],
            operand
        );
        assert!(refusal.span.start as usize >= sparse.find('\n').unwrap());
    }
    assert_eq!(
        run_value("local t = table.pack(nil, nil); return rawlen(t)"),
        Value::Float(0.0)
    );
    assert_eq!(
        run_value("local t = table.pack(10, nil); return rawlen(t)"),
        Value::Float(1.0)
    );
    assert_eq!(
        run_value("local t = {}; t[3] = 20; return rawlen(t)"),
        Value::Float(0.0)
    );
}

#[test]
fn pack_local_rechecks_border_after_mutation() {
    for tail in [
        "return #t",
        "return rawlen(t)",
        "local n = 0; for i = 1, rawlen(t) do n = n + 1 end; return n",
    ] {
        for (prefix, want) in [
            ("local t = table.pack(10, nil, 30); t[2] = 20", 3.0),
            ("local t = table.pack(10, nil, 30); t[3] = nil", 1.0),
            ("local t = table.pack(10, 20, 30); t[3] = nil", 2.0),
        ] {
            assert_eq!(run_value(&format!("{prefix}; {tail}")), Value::Float(want));
        }
        for prefix in [
            "local t = table.pack(10, 20, 30); t[2] = nil",
            "local t = table.pack(10, 20); t[4] = 40",
            "local t = table.pack(10, 20, 30); local b = 1; if b < 2 then t[2] = nil end",
        ] {
            let refusal = seal_refusal(&format!("{prefix}; {tail}"));
            assert_eq!(refusal.phase, Phase::Plan);
            assert!(
                format!("{refusal:?}").contains("unique sequence border"),
                "{refusal:?}"
            );
        }
    }
}

// One local, one explicit equal positive bound pair, and a pack-original
// UTF-8 string still at that key. The value has to come from the original
// table, so a full collection and an adjacent definite write change nothing.
#[test]
fn single_local_text_unpack_reads_the_original_packed_slot() {
    for source in [
        "local t = table.pack(nil, 'a\\0b', nil); local text = table.unpack(t, 2, 2); return text",
        "local t = table.pack(nil, 'a\\0b', nil); collectgarbage('collect'); local text = table.unpack(t, 2, 2); return text",
        "local t = table.pack(nil, 'a\\0b', 33); t[3] = 44; local text = table.unpack(t, 2, 2); return text",
        "local t = table.pack(nil, 'a\\0b', 33); local b = 1; if b < 2 then t[3] = 44 end; local text = table.unpack(t, 2, 2); return text",
    ] {
        assert_eq!(run_value(source), Value::string("a\0b"), "{source}");
    }
}

#[test]
fn single_local_text_unpack_preserves_empty_and_utf8_bytes() {
    for (source, want) in [
        (
            "local t = table.pack(11, '', 33); local text = table.unpack(t, 2, 2); return text",
            "",
        ),
        (
            "local t = table.pack(nil, '猫', 33); local text = table.unpack(t, 2, 2); return text",
            "猫",
        ),
        (
            "local t = table.pack(nil, 'café', 33); local text = table.unpack(t, 2, 2); return text",
            "café",
        ),
    ] {
        let value = run_value(source);
        assert_eq!(value, Value::string(want), "{source}");
        // An empty string is a real string result here; nil must not stand in.
        assert_ne!(value, Value::Null, "{source}");
    }
}

#[test]
fn single_local_text_unpack_rechecks_namespace_and_environment() {
    // A later scalar local named `table` shadows the builtin at the call.
    assert_unpack_refusal(
        "local t = table.pack(nil, 'a\\0b', 33); local table = 5; local text = table.unpack(t, 2, 2); return 0",
        "table",
        "table.unpack requires an unshadowed table namespace",
    );
    // A visible lexical `_ENV` means `table` may not reach the builtin.
    assert_unpack_refusal(
        "local t = table.pack(nil, 'a\\0b', 33); local _ENV = {}; local text = table.unpack(t, 2, 2); return 0",
        "table",
        "table.unpack requires an unshadowed table namespace",
    );
}

#[test]
fn named_number_field_reproves_shape_routes_and_value_at_validate() {
    let catalog = catalog();
    let source = "local t = {}; t.n = 7; t.m = 8; local n = t.n; return n";
    let unit = analyzed(source);
    let draft = || plan::plan(&unit, &catalog, profile()).unwrap();
    plan::validate_plan(&unit, &catalog, profile(), draft()).unwrap();
    let wrong_name = plan::retarget_named_read_for_test(draft(), &unit, "m", false);
    let error = plan::validate_plan(&unit, &catalog, profile(), wrong_name).unwrap_err();
    let start = source.rfind("t.n").unwrap() as u32;
    assert_eq!(error.phase, Phase::Validate);
    assert_eq!((error.span.start, error.span.end), (start, start + 3));
    assert!(
        matches!(error.kind, PlanErrorKind::ShapeMismatch { .. }),
        "{error}"
    );

    let changed = source.replacen("t.n = 7", "t.z = 7", 1);
    let changed_unit = analyzed(&changed);
    let missing = "this key is missing at the read";
    assert_named_read_refusal(&changed, seal_refusal(&changed), Phase::Plan, missing);
    let matching_shape = plan::retarget_named_read_for_test(draft(), &changed_unit, "z", true);
    let error =
        plan::validate_plan(&changed_unit, &catalog, profile(), matching_shape).unwrap_err();
    assert_named_read_refusal(&changed, error, Phase::Validate, missing);

    const PREFIX: &str = "local t = {}\nt.n = 7\nlocal n =   1\n";
    const SCOPE: &str =
        "named number reads require a local initializer in the ordinary whole-chunk seal";
    for (route, tail) in [
        (
            "producer",
            include_str!("../fixtures/luajit/strict-float-producer/w1.lua"),
        ),
        (
            "zero-argument collect",
            "local function sweep()\n  collectgarbage('collect')\n  return 41\nend\nreturn sweep()\n",
        ),
        (
            "pending table argument",
            "\
local weak = {}
local mode = {}
mode.__mode = 'v'
setmetatable(weak, mode)
do
  local target = {}
  weak[1] = target
end
local function sweep()
  collectgarbage('collect')
  return nil
end
setmetatable(rawget(weak, 1), (sweep()))
collectgarbage('collect')
return 41
",
        ),
        ("allocation safepoint", ASSIGNMENT_SAFEPOINT_TAIL),
    ] {
        let control = format!("{PREFIX}{tail}");
        let sealed = plan::plan_specialized_prefix_for_test(&control, &catalog, route)
            .unwrap_or_else(|error| panic!("{route} control: {error}"));
        assert!(matches!(
            (route, sealed.callable()),
            ("producer", Some(plan::CallablePlan::FloatProducer(_)))
                | (
                    "zero-argument collect",
                    Some(plan::CallablePlan::ZeroArgCollect(_))
                )
                | (
                    "pending table argument",
                    Some(plan::CallablePlan::PendingTableArgument(_))
                )
                | (
                    "allocation safepoint",
                    Some(plan::CallablePlan::AllocationSafepoint(_))
                )
        ));
        let source = control.replacen("  1", "t.n", 1);
        let error = plan::plan_specialized_prefix_for_test(&source, &catalog, route).unwrap_err();
        assert_named_read_refusal(&source, error, Phase::Plan, SCOPE);
        if route == "allocation safepoint" {
            let unit = analyzed(&source);
            let draft = || plan::plan(&unit, &catalog, profile()).unwrap();
            assert!(
                plan::validate_plan(&unit, &catalog, profile(), draft())
                    .unwrap()
                    .callable()
                    .is_none()
            );
            let error =
                plan::validate_prefix_in_safepoint_for_test(&catalog, draft(), sealed).unwrap_err();
            assert_named_read_refusal(&source, error, Phase::Validate, SCOPE);
        }
    }
}

#[test]
fn named_number_field_refuses_other_source_positions() {
    for tail in [
        "local n = t['n']; return n",
        "local n = 0; n = t.n; return n",
        "return t.n",
        "return rawlen(t.n)",
        "local n = t.n + 1; return n",
        "local n = (t.n); return n",
        "local n = t.n.other; return n",
        "local n = (t).n; return n",
        "local n = t.__n; return n",
    ] {
        let source = format!("local t = {{}}; t.n = 7; t.__n = 9; {tail}");
        let error = seal_refusal(&source);
        assert_eq!(error.phase, Phase::Plan, "{source}: {error}");
        assert!(
            matches!(
                error.kind,
                PlanErrorKind::UnsupportedExpression { .. } | PlanErrorKind::UnsupportedCall { .. }
            ),
            "{source}: {error}"
        );
        let start = source.len() - tail.len();
        assert!(error.span.start as usize >= start, "{source}: {error}");
    }
}

const RAWGET_STRING_WITNESS: &str = "local t = {}\nlocal k1 = {}\nlocal k2 = {}\nt[k1] = 'left'\nt[k2] = 'tail'\nlocal a = rawget(t, k1)\nlocal b = rawget(t, k2)\nreturn a\n";

fn assert_concat_refusal(source: &str, at: &str, shape: &'static str) {
    let error = seal_refusal(source);
    let start = source.rfind(at).unwrap() as u32;
    assert_eq!(error.phase, Phase::Plan, "{source}: {error}");
    assert_eq!(
        (error.span.start, error.span.end),
        (start, start + at.len() as u32),
        "{source}: {error}"
    );
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedExpression { shape },
        "{source}: {error}"
    );
}

#[test]
fn concat_refuses_unproved_operands() {
    for (source, at, shape) in [
        (
            "return 's' .. false",
            "false",
            "string concatenation requires a string literal or a proven string local",
        ),
        (
            "local t = {}; return t .. 's'",
            "t",
            "string concatenation requires a string literal or a proven string local",
        ),
        (
            "local n = 2; return 's' .. n",
            "n",
            "string concatenation requires two proven strings; numeric coercion is not admitted",
        ),
    ] {
        assert_concat_refusal(source, at, shape);
    }
}

#[test]
fn concat_refusals_name_the_position_rule() {
    for (source, at) in [
        ("local t = {}; t.field = 'a' .. 'b'", "'a' .. 'b'"),
        ("local t = {}; t[1] = 'a' .. 'b'", "'a' .. 'b'"),
        ("local s = 'a'; s = s .. 'b'", "s .. 'b'"),
        ("if 'a' .. 'b' then end", "'a' .. 'b'"),
        ("for i = 1, 'a' .. 'b' do end", "'a' .. 'b'"),
    ] {
        assert_concat_refusal(
            source,
            at,
            "string concatenation is only admitted as a local initializer or terminal return value",
        );
    }
}

#[test]
fn concat_refusals_name_the_while_condition_position() {
    assert_concat_refusal(
        "while 'a' .. 'b' do end",
        "'a' .. 'b'",
        "string concatenation is only admitted as a local initializer or terminal return value",
    );
}

#[test]
fn concat_refusals_name_the_numeric_for_start_position() {
    assert_concat_refusal(
        "for i = 'a' .. 'b', 10 do end",
        "'a' .. 'b'",
        "string concatenation is only admitted as a local initializer or terminal return value",
    );
}

#[test]
fn concat_refusals_name_the_numeric_for_step_position() {
    assert_concat_refusal(
        "for i = 1, 10, 'a' .. 'b' do end",
        "'a' .. 'b'",
        "string concatenation is only admitted as a local initializer or terminal return value",
    );
}

#[test]
fn concat_refuses_parenthesized_operands_at_the_operand() {
    assert_concat_refusal(
        "return ('a') .. ('b')",
        "('a')",
        "string concatenation does not admit parenthesized operands",
    );
}

#[test]
fn concat_refuses_chains_at_the_inner_expression() {
    assert_concat_refusal(
        "return 'a' .. 'b' .. 'c'",
        "'b' .. 'c'",
        "string concatenation chains are not admitted; bind an inner result to a local first",
    );
}

#[test]
fn rawget_string_local_returns_the_first_object_key_value() {
    assert_eq!(run_value(RAWGET_STRING_WITNESS), Value::string("left"));
}

#[test]
fn rawget_string_local_proves_numeric_key_writes_in_order() {
    for (body, value) in [
        ("t[1] = {}; local s = 'ok'; t[1] = s", "ok"),
        ("t[1] = 'zero'; for i = 2, 1 do t[1] = 5 end", "zero"),
        ("for i = 1, 2 do t[i] = 'loop' end", "loop"),
        (
            "t[1] = 'before'; local n = 0; if n < 1 then t[1] = 'after' end",
            "after",
        ),
    ] {
        let source = format!("local t = {{}}; {body}; local s = rawget(t, 1); return s");
        assert_eq!(run_value(&source), Value::string(value));
    }
}

#[test]
fn numeric_table_read_observes_a_heap_write_after_the_source_store() {
    assert_live_number_read(NUMBER_READ_FORWARDING, 11.0);
}

#[test]
fn unpack_three_locals_stages_live_reads_before_publishing() {
    assert_three_unpack_live_reads(
        "local t = {10, 20, 30}; local t, b, c = table.unpack(t); local n = t - b; n = n + c; return n",
        [10.0, 20.0, 30.0],
        20.0,
        37.5,
    );
}

fn assert_three_unpack_live_reads(source: &str, values: [f64; 3], initial: f64, updated: f64) {
    use crate::heap::{GuestClass, LuaHeap};
    use vm::OpCode::{Call, Ldloc, Stloc};

    assert_eq!(run_value(source), Value::Float(initial));
    let program = compile_source(source);
    let read = import_index(&program, NUMBER_READ_HOST);
    let code = decode_vmbc(&program.code);
    let reads = code
        .iter()
        .enumerate()
        .filter(|(_, (_, op, args))| *op == Call && call_import(args) == read)
        .collect::<Vec<_>>();
    let [(first, (_, _, a)), (second, (_, _, b)), (third, (_, _, c))] = reads.as_slice() else {
        panic!("expected exactly three reads");
    };
    assert_eq!([a[2], b[2], c[2]], [2; 3]);
    let owner_slot = &code[*first - 2].2;
    let stages = [*first, *second, *third].map(|i| {
        assert_eq!(code[i - 2].1, Ldloc);
        assert_eq!(&code[i - 2].2, owner_slot);
        assert_eq!(code[i + 1].1, Stloc);
        code[i + 1].2.clone()
    });
    assert!(stages[0] != stages[1] && stages[0] != stages[2] && stages[1] != stages[2]);
    let published = code[*third + 2..]
        .windows(2)
        .filter(|w| w[0].1 == Ldloc && w[1].1 == Stloc)
        .take(3)
        .collect::<Vec<_>>();
    assert_eq!(
        published.iter().map(|w| &w[0].2).collect::<Vec<_>>(),
        stages.iter().collect::<Vec<_>>()
    );
    let targets = published.iter().map(|w| &w[1].2).collect::<Vec<_>>();
    assert!(targets[0] != targets[1] && targets[0] != targets[2] && targets[1] != targets[2]);
    for (_, op, args) in &code[*first + 1..=*third] {
        assert!(
            *op != Stloc || !targets.contains(&args),
            "premature destination store"
        );
    }

    let mut registry = HostFunctionRegistry::empty();
    host_owner::register(&mut registry).unwrap();
    let mut paused = (1..=96)
        .find_map(|fuel| {
            let mut vm = Vm::new(program.clone());
            registry.bind_vm_cached(&mut vm).unwrap();
            host_owner::install(&mut vm, host_owner::Collection::Enabled).unwrap();
            vm.set_fuel_check_interval(1).unwrap();
            vm.set_fuel(fuel);
            (vm.run().unwrap() == VmStatus::Yielded && vm.ip() == code[*first].0).then_some(vm)
        })
        .expect("fuel stop at first read");
    let [owner, Value::Float(1.0)] = paused.stack() else {
        panic!("first read operands")
    };
    let owner = owner.clone();
    for (i, key) in [(*second, 2.0), (*third, 3.0)] {
        for _ in 0..64 {
            if paused.ip() == code[i].0 {
                break;
            }
            paused.set_fuel(2);
            assert_eq!(paused.run().unwrap(), VmStatus::Yielded);
        }
        assert_eq!(paused.ip(), code[i].0);
        assert_eq!(paused.last_yield_reason(), Some(VmYieldReason::Fuel));
        assert_eq!(paused.stack(), &[owner.clone(), Value::Float(key)]);
    }
    {
        let mut host = paused.host_context();
        let heap = host.scope_state_mut::<LuaHeap>().unwrap();
        let GuestClass::Table(table) = heap.guest_class(&owner) else {
            panic!("expected issued table")
        };
        assert_eq!(
            heap.number_value(table, 3.0).unwrap(),
            Value::Float(values[2])
        );
        heap.set_number_scalar(table, 3.0, Value::Float(47.5))
            .unwrap();
    }
    assert_eq!(
        paused.locals()[usize::from(stages[0][0])],
        Value::Float(values[0])
    );
    assert_eq!(
        paused.locals()[usize::from(stages[1][0])],
        Value::Float(values[1])
    );
    paused.set_fuel(1_000);
    assert_eq!(paused.run().unwrap(), VmStatus::Halted);
    assert_eq!(paused.stack(), &[Value::Float(updated)]);
}

fn assert_live_number_read(source: &str, initial: f64) {
    use crate::heap::{GuestClass, LuaHeap};

    let program = compile_source(source);
    let read = import_index(&program, NUMBER_READ_HOST);
    let instructions = decode_vmbc(&program.code);
    let [(ip, _, args)] = instructions
        .iter()
        .filter(|(_, op, args)| *op == vm::OpCode::Call && call_import(args) == read)
        .collect::<Vec<_>>()[..]
    else {
        panic!("expected exactly one read call")
    };
    assert_eq!(args[2], 2);
    assert!(
        !program
            .constants
            .iter()
            .any(|value| matches!(value, Value::Float(37.5)))
    );
    if source == NUMBER_READ_FORWARDING {
        assert!(
            !program
                .constants
                .iter()
                .any(|value| matches!(value, Value::Float(11.0)))
        );
    }
    assert_eq!(run_value(source), Value::Float(initial));

    // Bind the included production owner so the test can access its private
    // heap type; the library's separately compiled type has a different TypeId.
    let mut registry = HostFunctionRegistry::empty();
    host_owner::register(&mut registry).unwrap();
    let mut paused = (1..=64)
        .find_map(|fuel| {
            let mut vm = Vm::new(program.clone());
            registry.bind_vm_cached(&mut vm).unwrap();
            host_owner::install(&mut vm, host_owner::Collection::Enabled).unwrap();
            vm.set_fuel_check_interval(1).unwrap();
            vm.set_fuel(fuel);
            if vm.run().unwrap() == VmStatus::Yielded && vm.ip() == *ip {
                assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
                Some(vm)
            } else {
                None
            }
        })
        .expect("yield immediately before the read call");
    assert_eq!(paused.call_depth(), 0);
    let [owner, Value::Float(1.0)] = paused.stack() else {
        panic!("read operands not staged")
    };
    let owner = owner.clone();
    {
        let mut host = paused.host_context();
        let heap = host.scope_state_mut::<LuaHeap>().unwrap();
        let GuestClass::Table(table) = heap.guest_class(&owner) else {
            panic!("expected issued table")
        };
        assert_eq!(
            heap.number_value(table, 1.0).unwrap(),
            Value::Float(initial)
        );
        heap.set_number_scalar(table, 1.0, Value::Float(37.5))
            .unwrap();
    }
    paused.set_fuel(1_000);
    assert_eq!(paused.run().unwrap(), VmStatus::Halted);
    assert_eq!(paused.stack(), &[Value::Float(37.5)]);
}

#[test]
fn numeric_table_read_refuses_unproved_values_at_the_read() {
    let missing = "this key is missing at the read";
    let other = "this key holds a non-number at the read";
    let mixed = "not every path establishes a number at this key";
    for (prefix, key, shape) in [
        ("", "1", missing),
        ("t[1] = 3\nt[1] = nil\n", "1", missing),
        (
            "local i = 1\nwhile i < 1 do t[1] = i; i = i + 1 end\n",
            "1",
            missing,
        ),
        (
            "local i = 0\nwhile i < 3 do t[i] = i; i = i + 1 end\n",
            "3",
            missing,
        ),
        ("t[1] = 3\nlocal s = 'x'\nt[1] = s\n", "1", other),
        ("local u = newproxy(false)\nt[1] = u\n", "1", other),
        ("t[1] = {}\n", "1", other),
        ("if 0 < 1 then t[1] = 3 end\n", "1", mixed),
        ("t[1] = 3\nlocal i = 1\nt[i] = nil\n", "1", mixed),
        (
            "t[1] = 3\nlocal i = 1\n",
            "i",
            "a numeric table read requires a finite decimal literal key",
        ),
        (
            "t[1] = 3\n",
            "1e999",
            "a numeric table read requires a finite decimal literal key",
        ),
        (
            "t[1] = 3\n",
            "0x1",
            "a numeric table read requires a finite decimal literal key",
        ),
        (
            "t[1] = 3\nlocal m = {}\nif 0 < 1 then setmetatable(t,m) end\n",
            "1",
            "the read table may have had a metatable set",
        ),
        (
            "t[1] = 3\nlocal m = {}\nsetmetatable(t,m)\nsetmetatable(t,nil)\n",
            "1",
            "the read table may have had a metatable set",
        ),
    ] {
        let read = format!("t[{key}]");
        let stem = format!("local t = {{}}\n{prefix}local x = ");
        let source = format!("{stem}{read}\nreturn x\n");
        let err = plan_error(&source);
        assert_eq!(err.phase, Phase::Plan);
        assert_eq!(
            err.kind,
            PlanErrorKind::UnsupportedExpression { shape },
            "{source}"
        );
        assert_eq!(
            (err.span.start, err.span.end),
            (stem.len() as u32, (stem.len() + read.len()) as u32),
            "{source}"
        );
    }
}

#[test]
fn numeric_table_read_keeps_identity_and_definite_overwrites() {
    let source = "local t = {}\nlocal u = {}\nt[0] = 'old'\ndo t[0.0] = 7 end\nt[1] = 'other key'\nu[0] = 'other owner'\nlocal x = t[-0]\nreturn x\n";
    assert_eq!(run_value(source), Value::Float(7.0));
    let source = "local t = {}\nt[1] = 2\nlocal x = t[1]\nt[2] = x\nlocal y = t[2]\nreturn y\n";
    assert_eq!(run_value(source), Value::Float(2.0));
    let source = "local t = {}\nt[1] = 7\nlocal i = 3\nwhile i < 3 do t[1] = 'unreached'; i = i + 1 end\nlocal x = t[1]\nreturn x\n";
    assert_eq!(run_value(source), Value::Float(7.0));
    let source = "local t = {}\nt[1] = 7\nif 0 < 1 then t[1] = 8 end\nlocal x = 0\nif 1 < 0 then x = 2 else x = t[1] end\nreturn x\n";
    assert_eq!(run_value(source), Value::Float(8.0));
}

#[test]
fn bounded_while_refuses_a_second_counter_write_at_the_second_span() {
    let source = "local n = 0\nwhile n < 3 do n = n + 1\n  n = n + 1 end\nreturn n\n";
    assert_refusal(source, |error| {
        assert_eq!(error.phase, Phase::Plan);
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedStatement {
                shape: "while counter permits no other write"
            }
        );
        let second = source.rfind("n = n + 1").unwrap() as u32;
        assert_eq!((error.span.start, error.span.end), (second, second + 9));
    });
}

#[test]
fn one_armed_if_refuses_a_body_that_cannot_leave_the_branch() {
    let prelude = "local t = {}\nif next(t) == nil then\n";
    // (body, shape, whether the offending span is the last occurrence)
    for (body, shape, need_last) in [
        ("  return rawlen(t)\n", "return inside if", false),
        ("  if next(t) == nil then\n  end\n", "nested if", true),
    ] {
        let source = format!("{prelude}{body}end\nreturn rawlen(t)\n");
        assert_refusal(&source, |error| {
            assert_eq!(
                error.kind,
                PlanErrorKind::UnsupportedStatement { shape },
                "{error}"
            );
            let needle = if need_last {
                source.rfind("if next(t)").expect("inner if")
            } else {
                source.find("return rawlen").expect("body return")
            };
            assert_eq!(error.span.start, u32::try_from(needle).unwrap(), "{shape}");
        });
    }
}

#[test]
fn ignored_slot_admits_discards_dominated_by_the_first() {
    for source in [
        "local t = {}\nif 1 < 2 then\n  rawlen(t)\n  rawlen(t)\nend\nreturn rawlen(t)\n",
        "local t = {}\nrawlen(t)\nif 1 < 2 then\n  rawlen(t)\nend\nreturn rawlen(t)\n",
    ] {
        assert_eq!(run_value(source), Value::Float(0.0), "{source}");
    }
}

/// `break` never reaches the planner: the analysis stage already refuses a
/// break with no enclosing loop, so `plan_stmt`'s `break` arm stays
/// unreachable for this profile and its refusal is an admission, not a plan
/// one. This pins that ordering rather than pretending the planner sees it.
#[test]
fn one_armed_if_break_is_refused_before_planning() {
    let source = "local t = {}\nif next(t) == nil then\n  break\nend\nreturn rawlen(t)\n";
    let error = plan::analyze(source).expect_err("a break outside a loop was admitted");
    assert_eq!(error.phase, Phase::Analyze, "{error}");
    assert_eq!((error.span.start, error.span.end), (38, 43), "{error}");
    assert_eq!((error.line, error.column), (3, 3), "{error}");
    let PlanErrorKind::Admission { message } = &error.kind else {
        panic!("{error}");
    };
    assert_eq!(
        message,
        "resolve error: BreakOutsideLoop { span: Span { start: 38, end: 43 } }"
    );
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
    let oversized = plan::analyze(&over).expect_err("source cap precedes parsing");
    // Give G0 a lexically invalid input of the same size: the byte cap still
    // wins, so a syntax refusal cannot mask the early guard.
    over.replace_range(..1, "@");
    assert_eq!(plan::analyze(&over).unwrap_err(), oversized);
    assert_eq!(oversized.phase, Phase::Analyze);
    assert_eq!(
        oversized.kind,
        PlanErrorKind::CapExceeded {
            cap: "source_bytes",
            used: 8193,
            limit: 8192
        }
    );

    // blocks: 19 nested `do` accepted, 20 refused.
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

fn assert_catalog_refusal(variant: catalogs::CatalogVariant, check: impl FnOnce(&PlanError)) {
    let unit = analyzed(FIXTURE_SOURCE);
    let broken = catalogs::build_catalog(variant).expect("variant catalog");
    let error = plan::plan(&unit, &broken, profile()).expect_err("broken catalog planned");
    check(&error);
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
    let catalog_with_decoy =
        catalogs::build_catalog(catalogs::CatalogVariant::AlternateRawLen).unwrap();
    let draft = plan::plan(&unit, &catalog_with_decoy, profile()).unwrap();
    let baseline = plan::validate_plan(&unit, &catalog_with_decoy, profile(), draft).unwrap();
    let plan = replace_rawlen(&unit, baseline, catalogs::RAW_LEN_ALT)
        .expect("same-schema target must reseal");

    let ir = emit::emit(&plan).expect("emit mutated plan");
    let names = ir
        .functions
        .iter()
        .map(|function| function.name.as_str())
        .collect::<Vec<_>>();
    assert!(names.contains(&catalogs::RAW_LEN_ALT), "{names:?}");
    assert!(!names.contains(&catalogs::RAW_LEN), "{names:?}");
    // The source still spells `rawlen`; the catalog still holds `raw_len`.
    assert!(FIXTURE_SOURCE.contains("rawlen(weak)"));
    assert!(catalog().function(catalogs::RAW_LEN).is_some());

    // The return's nested call must use the new exact target, not merely
    // declare it. The decoy has no runtime adapter.
    let Some(vm::Stmt::Expr {
        expr: vm::Expr::Call(_, _, args, _, _),
        ..
    }) = ir.stmts.last()
    else {
        panic!("missing emitted scalar return");
    };
    let [vm::Expr::Call(index, _, _, Some(resolution), _)] = args.as_slice() else {
        panic!("missing resolved call in return: {args:?}");
    };
    assert_eq!(
        ir.functions[usize::from(*index)].name,
        catalogs::RAW_LEN_ALT
    );
    assert_eq!(resolution.name, catalogs::RAW_LEN_ALT);
    assert_eq!(resolution.fingerprint, catalog_with_decoy.fingerprint());
}

#[test]
fn sealed_target_mutation_with_wrong_operands_is_refused() {
    let unit = analyzed(FIXTURE_SOURCE);
    for (target, reason) in [
        (catalogs::SET_EDGE, "wrong arity"),
        (
            catalogs::COLLECT,
            "same arity and result, different parameter schema",
        ),
        (
            catalogs::RETURN_SCALAR,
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

// ---------------------------------------------------------------------------
// J. Fuel: zero-fuel retry makes no progress; refuel invokes every host once.
// ---------------------------------------------------------------------------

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
    let unit = analyzed(source);
    let error = plan::plan(&unit, &catalog(), &profile).unwrap_err();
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
    let unit = analyzed(&source);
    let error = plan::plan(&unit, &catalog(), &narrow).unwrap_err();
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
            shape: "table local is not a number assignment target"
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
    let shadowed = planned(
        "local a = {}\ndo local a = {}\ncollectgarbage('collect')\nend\ncollectgarbage('collect')\nreturn rawlen(a)",
    );
    assert_eq!(shadowed.sites()[0].roots, [0, 1]);
    assert_eq!(shadowed.sites()[1].roots, [0]);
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

/// The cap is the heap's real root capacity, so after the table filter it counts
/// tables only. A scalar local beside sixteen tables neither consumes a slot nor
/// appears in the array, and a seventeenth table still lands on the same
/// `CapExceeded` that the no-scalar program gets.
#[test]
fn collection_root_capacity_counts_tables_only() {
    let with_scalar = |count: usize| {
        let mut text = (0..count)
            .map(|id| format!("local a{id} = {{}}\n"))
            .collect::<String>();
        text.push_str("local s = \"x\"\ncollectgarbage('collect')\nreturn rawlen(a0)\n");
        text
    };

    let at_cap = with_scalar(16);
    let sealed = planned(&at_cap);
    assert_eq!(sealed.sites()[0].roots, (0..16).collect::<Vec<_>>());
    let scalar = sealed
        .bindings()
        .iter()
        .find(|binding| !binding.kind.is_table())
        .expect("the scalar local is declared");
    assert_eq!(scalar.name, "s");
    assert!(scalar.kind.is_guest_value());

    // Eighteen live bindings, seventeen of them tables: the count is 17, not 18.
    let too_many = with_scalar(17);
    assert_eq!(
        plan_error(&too_many).kind,
        PlanErrorKind::CapExceeded {
            cap: "collection_roots",
            used: 17,
            limit: 16,
        }
    );
}

/// The value-class split has to be a fact, not a coincidence: a scalar local
/// must never reach the `collectgarbage` root array, whose entries
/// `host_owner::collect` requires to be live tables and faults on otherwise.
/// The scalar initializer is admitted now, so this is the success arm: the
/// roots are exactly the sixteen table bindings and nothing else. Both halves
/// matter — the omission cannot land by the count alone either.
#[test]
fn scalar_local_never_enters_the_collection_roots() {
    let mut source = (0..16)
        .map(|id| format!("local t{id} = {{}}\n"))
        .collect::<String>();
    source.push_str("local n = 1\ncollectgarbage('collect')\nreturn rawlen(t0)\n");

    let unit = analyzed(&source);
    let draft =
        plan::plan(&unit, &catalog(), profile()).expect("a scalar local initializer is admitted");
    let planned = plan::validate_plan(&unit, &catalog(), profile(), draft)
        .expect("a scalar admission must still seal");
    let site = planned
        .sites()
        .iter()
        .find(|site| site.decision.op() == BuiltinOp::CollectGarbageCollect)
        .expect("the collection site is planned");
    assert_eq!(site.roots, (0..16).collect::<Vec<_>>());
    assert!(
        site.roots
            .iter()
            .all(|&id| planned.bindings()[id].kind.is_table()),
        "{:?}",
        site.roots
            .iter()
            .map(|&id| planned.bindings()[id].kind)
            .collect::<Vec<_>>()
    );
    let scalar = planned
        .bindings()
        .iter()
        .find(|binding| !binding.kind.is_table())
        .expect("the scalar local is declared");
    assert_eq!(scalar.name, "n");
    assert!(
        !site.roots.contains(&scalar.id),
        "the scalar local entered the collection roots: {:?}",
        site.roots
    );
}

/// A number local is a variable once it can be rebound. The witness pins the
/// eight counters, the exact three-statement IR and the halt: the rebinding is
/// observable only through `ReturnScalar`, so `[Float(2.0)]` is what proves the
/// slot was written rather than a second slot declared.
#[test]
fn number_local_assignment_rebinds_its_slot_and_returns_the_new_value() {
    let source = "local n = 1\nn = 2\nreturn n\n";
    let plan = planned(source);
    assert_eq!(
        (plan.budget().ast_nodes, plan.budget().plan_nodes),
        (7, 7),
        "declaration, target, value and return name descend one-to-one"
    );
    assert_eq!(plan.budget().instructions, 3);
    assert_eq!(plan.budget().bindings, 1);
    assert_eq!(
        plan.budget().locals,
        1,
        "a name rebinding declares no ignored slot"
    );
    assert_eq!(
        plan.budget().host_calls,
        1,
        "the only host call is the return's ReturnScalar"
    );
    assert_eq!(plan.budget().call_sites, 0);
    assert_eq!(plan.budget().blocks, 0);

    let ir = emit::emit(&plan).expect("emit the rebinding");
    let [
        vm::Stmt::Let { .. },
        vm::Stmt::Assign {
            kind: vm::AssignmentKind::Set,
            ..
        },
        vm::Stmt::Expr { .. },
    ] = ir.stmts.as_slice()
    else {
        panic!("unexpected IR for `n = 2`: {:?}", ir.stmts);
    };

    assert_eq!(
        run_value(source),
        Value::Float(2.0),
        "the rebinding is visible through ReturnScalar"
    );
}

/// The rebinding counts are pinned: the operator adds one AST node and one plan
/// node and no instruction, no host call and no binding.
#[test]
fn addition_rebinds_a_number_local_with_the_pinned_counts() {
    let source = "local n = 1\nn = n + 1\nreturn n\n";
    let plan = planned(source);
    assert_eq!(
        (plan.budget().ast_nodes, plan.budget().plan_nodes),
        (9, 9),
        "declaration, target, operator, both operands and the return name"
    );
    assert_eq!(plan.budget().instructions, 3);
    assert_eq!(plan.budget().bindings, 1);
    assert_eq!(plan.budget().locals, 1);
    assert_eq!(plan.budget().host_calls, 1, "only ReturnScalar");
    assert_eq!(plan.budget().call_sites, 0);
    assert_eq!(plan.budget().blocks, 0);

    let [
        plan::PlanStmt::Local { .. },
        set,
        plan::PlanStmt::Return { .. },
    ] = plan.chunk().stmts.as_slice()
    else {
        panic!("unexpected plan for `n = n + 1`: {:?}", plan.chunk());
    };
    let plan::PlanStmt::SetLocal { value, .. } = set else {
        panic!("the rebinding is not a SetLocal: {set:?}");
    };
    let plan::ExprPlan::BinaryAdd { lhs, rhs, .. } = value else {
        panic!("the rebinding lost its operator: {value:?}");
    };
    assert!(
        matches!(lhs.as_ref(), plan::ExprPlan::Local { .. }),
        "the left operand is the number local: {lhs:?}"
    );
    assert!(
        matches!(rhs.as_ref(), plan::ExprPlan::Number { value, .. } if *value == 1.0),
        "{rhs:?}"
    );

    let ir = emit::emit(&plan).expect("emit the rebinding");
    let [
        vm::Stmt::Let { .. },
        vm::Stmt::Assign {
            kind: vm::AssignmentKind::Set,
            expr: vm::Expr::Add(..),
            ..
        },
        vm::Stmt::Expr { .. },
    ] = ir.stmts.as_slice()
    else {
        panic!("unexpected IR for `n = n + 1`: {:?}", ir.stmts);
    };

    assert_eq!(run_value(source), Value::Float(2.0));
}

/// The operator is native Core IR: it marks no host call and projects no
/// import, so the same program with and without `+` has the same call and
/// import lists while the IR differs by exactly one `Expr::Add`.
#[test]
fn addition_adds_no_call_and_no_import() {
    let with = planned("local n = 1\nn = n + 1\nreturn n\n");
    let without = planned("local n = 1\nn = 2\nreturn n\n");
    assert_eq!(with.budget().host_calls, without.budget().host_calls);
    assert_eq!(with.budget().call_sites, without.budget().call_sites);
    assert_eq!(
        with.calls().len(),
        without.calls().len(),
        "an addition must not append a host call"
    );
    assert_eq!(
        with.calls()
            .iter()
            .map(|call| call.target.name.clone())
            .collect::<Vec<_>>(),
        without
            .calls()
            .iter()
            .map(|call| call.target.name.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        with.project_imports().expect("imports"),
        without.project_imports().expect("imports")
    );

    let ir = emit::emit(&with).expect("emit the addition");
    assert_eq!(
        count_add_exprs(&ir.stmts),
        1,
        "the IR carries exactly one Expr::Add"
    );
    assert_eq!(
        count_add_exprs(&emit::emit(&without).expect("emit the literal").stmts),
        0
    );
}

/// Count `Expr::Add` nodes anywhere in a statement tree.
fn count_add_exprs(stmts: &[vm::Stmt]) -> usize {
    fn in_expr(expr: &vm::Expr) -> usize {
        match expr {
            vm::Expr::Add(lhs, rhs) => 1 + in_expr(lhs) + in_expr(rhs),
            _ => 0,
        }
    }
    stmts
        .iter()
        .map(|stmt| match stmt {
            vm::Stmt::Let { expr, .. }
            | vm::Stmt::Assign { expr, .. }
            | vm::Stmt::Expr { expr, .. } => in_expr(expr),
            vm::Stmt::IfElse {
                condition,
                then_branch,
                else_branch,
                ..
            } => in_expr(condition) + count_add_exprs(then_branch) + count_add_exprs(else_branch),
            vm::Stmt::While {
                condition, body, ..
            } => in_expr(condition) + count_add_exprs(body),
            _ => 0,
        })
        .sum()
}

/// The exact marker nesting decides the block budget. The second handoff
/// artifact spends the whole shipped block limit and the third marker adds
/// three levels. The fourth marker owns the remaining four levels, so the
/// completion artifact keeps its own nineteen blocks and the retirement
/// artifact is the one that lands on the shipped cap.
#[test]
fn settled_fresh_marker_budget_is_pinned_to_nineteen_blocks() {
    let invoke =
        include_str!("../fixtures/luajit/strict-userdata/finalizer-settled-fresh-invoke.lua");
    let complete =
        include_str!("../fixtures/luajit/strict-userdata/finalizer-settled-fresh-complete.lua");
    let sealed = |source: &str| plan::seal_source(source, &catalog()).expect("sealed source");
    assert_eq!(
        sealed(invoke).budget().blocks,
        16,
        "the second handoff artifact"
    );
    assert_eq!(
        sealed(complete).budget().blocks,
        19,
        "the third marker adds three levels"
    );
    assert_eq!(sealed(complete).budget().blocks, 19);

    // One more top-level statement is refused by the sealed shape, not by a
    // cap: the statement-count router only admits the exact marker prefixes.
    // The cap boundary itself is the generic `blocks` case above: 19 nested
    // scopes are accepted and the 20th is the first overflow.
    let sixteen = complete.replacen(
        "do do do end end end\nreturn",
        "do do do end end end\ndo end\nreturn",
        1,
    );
    assert_ne!(sixteen, complete);
    let error = plan::seal_source(&sixteen, &catalog()).unwrap_err();
    assert!(matches!(
        error.kind,
        PlanErrorKind::UnsupportedStatement { .. }
    ));
}

/// The retirement suffix is the completion artifact plus one depth-four
/// marker. That marker is the fourth scope level, so the sealed source spends
/// four more blocks than the completion artifact and lands exactly on the
/// shipped limit.
#[test]
fn settled_fresh_retire_marker_budget_is_pinned_to_twenty_three_blocks() {
    let complete =
        include_str!("../fixtures/luajit/strict-userdata/finalizer-settled-fresh-complete.lua");
    let retire =
        include_str!("../fixtures/luajit/strict-userdata/finalizer-settled-fresh-retire.lua");
    let sealed = |source: &str| plan::seal_source(source, &catalog()).expect("sealed source");
    // Without its own marker the retirement source is the completion artifact.
    assert_eq!(
        retire.replacen(
            "do do do end end end\ndo do do do end end end end\nreturn",
            "do do do end end end\nreturn",
            1
        ),
        complete
    );
    assert_eq!(
        sealed(retire).budget().blocks,
        23,
        "the fourth marker adds four levels"
    );
    assert_eq!(sealed(retire).budget().blocks, S1A_CAPS.blocks);
    // Only the marker and its one call move: four nodes, one instruction, one
    // call site and the retirement host call. Nothing is declared.
    let (base, next) = (sealed(complete).budget(), sealed(retire).budget());
    assert_eq!(base.blocks, 19, "the completion artifact keeps its budget");
    assert_eq!(next.blocks, base.blocks + 4, "one block per marker level");
    assert_eq!(
        (next.ast_nodes, next.plan_nodes),
        (base.ast_nodes + 4, base.plan_nodes + 4)
    );
    assert_eq!(next.instructions, base.instructions + 1);
    assert_eq!(next.call_sites, base.call_sites + 1);
    assert_eq!(next.host_calls, base.host_calls + 1);
    assert_eq!(
        (next.locals, next.bindings),
        (base.locals, base.bindings),
        "the retirement reuses the shared ignored slot"
    );
    for (name, used, limit) in [
        ("ast_nodes", next.ast_nodes, S1A_CAPS.ast_nodes),
        ("plan_nodes", next.plan_nodes, S1A_CAPS.plan_nodes),
        ("instructions", next.instructions, S1A_CAPS.instructions),
        ("call_sites", next.call_sites, S1A_CAPS.call_sites),
        ("locals", next.locals, S1A_CAPS.locals),
        ("bindings", next.bindings, S1A_CAPS.bindings),
        ("source_bytes", next.source_bytes, S1A_CAPS.source_bytes),
    ] {
        assert!(used <= limit, "{name}: {used} > {limit}");
    }
}

/// Every other shape of the fourth marker is refused by the planner, before
/// any VM exists. The statement-count router admits the exact marker prefix
/// only, and the fourth level must be empty.
#[test]
fn settled_fresh_retire_source_seal_requires_the_fourth_marker() {
    let retire =
        include_str!("../fixtures/luajit/strict-userdata/finalizer-settled-fresh-retire.lua");
    let seal = |source: &str| plan::seal_source(source, &catalog());
    let count = |source: &str| {
        plan::analyze_with_caps(source, S1A_CAPS)
            .unwrap()
            .chunk()
            .body
            .stmts
            .len()
    };
    let refuse = |from: &'static str, to: &'static str, shape: &'static str| {
        let changed = retire.replacen(from, to, 1);
        assert_ne!(retire, changed, "{from:?} -> {to:?}");
        // The source still parses and resolves as sixteen statements; only
        // the sealed shape refuses it.
        assert_eq!(count(&changed), 16, "{to:?}");
        match seal(&changed) {
            Err(error) => assert_eq!(
                error.kind,
                PlanErrorKind::UnsupportedStatement { shape },
                "{to:?}"
            ),
            Ok(_) => panic!("{to:?} was sealed"),
        }
    };
    let marker = "do do do end end end\ndo do do do end end end end\nreturn";
    for (to, shape) in [
        (
            "do do do end end end\ndo do do end end end\nreturn",
            "nested empty finalizer marker",
        ),
        (
            "do do do end end end\ndo local extra = 0 end\nreturn",
            "nested empty finalizer marker",
        ),
        (
            "do do do end end end\ndo ; end\nreturn",
            "nested empty finalizer marker",
        ),
        (
            "do do do end end end\ndo do do do end end end end\nreturn true",
            "exact finalizer continuation",
        ),
    ] {
        refuse(marker, to, shape);
    }
    // The trailing group must open at level one: a call in its place is not
    // the exact continuation the router admits.
    refuse(
        "do end\ndo do end end\ndo do do end end end\ndo do do do end end end end\nreturn",
        "collectgarbage(\"collect\")\ndo do end end\ndo do do end end end\ndo do do do end end end end\nreturn",
        "exact finalizer continuation",
    );
    // A misplaced depth-one marker: the trailing group must start at level
    // one, so a level-two opener is refused at its own body.
    refuse(
        "do end\ndo do end end\ndo do do end end end\ndo do do do end end end end\nreturn",
        "do do end end\ndo end\ndo do do end end end\ndo do do do end end end end\nreturn",
        "nested empty finalizer marker",
    );
}

/// The reclamation suffix is the retirement artifact plus the guest's second
/// edge clear and one plain collection. Neither statement opens a block, so
/// the sealed source keeps the retirement artifact's twenty-three blocks and
/// lands exactly on the shipped cap; only nodes, instructions, call sites and
/// host calls move.
#[test]
fn settled_fresh_reclaim_marker_budget_is_pinned_to_twenty_three_blocks() {
    let retire =
        include_str!("../fixtures/luajit/strict-userdata/finalizer-settled-fresh-retire.lua");
    let reclaim =
        include_str!("../fixtures/luajit/strict-userdata/finalizer-settled-fresh-reclaim.lua");
    let sealed = |source: &str| plan::seal_source(source, &catalog()).expect("sealed source");
    assert_eq!(
        plan::analyze_with_caps(reclaim, S1A_CAPS)
            .unwrap()
            .chunk()
            .body
            .stmts
            .len(),
        18,
        "the fifth group adds exactly two top-level statements"
    );
    assert_eq!(
        sealed(reclaim).budget().blocks,
        23,
        "neither appended statement opens a block"
    );
    assert_eq!(sealed(reclaim).budget().blocks, S1A_CAPS.blocks);
    let (base, next) = (sealed(retire).budget(), sealed(reclaim).budget());
    assert_eq!(next.blocks, base.blocks, "no block is added");
    assert_eq!(
        (next.ast_nodes, next.plan_nodes),
        (base.ast_nodes + 9, base.plan_nodes + 9),
        "five clear operands and four collection operands"
    );
    assert_eq!(next.instructions, base.instructions + 2);
    assert_eq!(next.call_sites, base.call_sites + 1, "one guest collection");
    assert_eq!(next.host_calls, base.host_calls + 2);
    assert_eq!(
        (next.locals, next.bindings),
        (base.locals, base.bindings),
        "the clear and the collection declare nothing"
    );
    for (name, used, limit) in [
        ("ast_nodes", next.ast_nodes, S1A_CAPS.ast_nodes),
        ("plan_nodes", next.plan_nodes, S1A_CAPS.plan_nodes),
        ("instructions", next.instructions, S1A_CAPS.instructions),
        ("call_sites", next.call_sites, S1A_CAPS.call_sites),
        ("host_calls", next.host_calls, S1A_CAPS.host_calls_absolute),
        ("locals", next.locals, S1A_CAPS.locals),
        ("bindings", next.bindings, S1A_CAPS.bindings),
        ("source_bytes", next.source_bytes, S1A_CAPS.source_bytes),
    ] {
        assert!(used <= limit, "{name}: {used} > {limit}");
    }
}

/// Every other shape of the fifth group is refused by the planner, before any
/// VM exists. The statement-count router admits the exact eighteen-statement
/// prefix only, the trailing clear must be slot one, and the marker group
/// must still be the exact four-level nesting.
#[test]
fn settled_fresh_reclaim_source_seal_requires_the_fifth_group() {
    let reclaim =
        include_str!("../fixtures/luajit/strict-userdata/finalizer-settled-fresh-reclaim.lua");
    let seal = |source: &str| plan::seal_source(source, &catalog());
    let count = |source: &str| {
        plan::analyze_with_caps(source, S1A_CAPS)
            .unwrap()
            .chunk()
            .body
            .stmts
            .len()
    };
    let refuse = |from: &'static str, to: &'static str, statements: usize, shape: &'static str| {
        let changed = reclaim.replacen(from, to, 1);
        assert_ne!(reclaim, changed, "{from:?} -> {to:?}");
        assert_eq!(count(&changed), statements, "{to:?}");
        match seal(&changed) {
            Err(error) => assert_eq!(
                error.kind,
                PlanErrorKind::UnsupportedStatement { shape },
                "{to:?}"
            ),
            Ok(_) => panic!("{to:?} was sealed"),
        }
    };
    let group = "keep[1] = nil\ncollectgarbage(\"collect\")\nreturn";
    // The trailing collection is gone: seventeen statements fall back to the
    // retirement router, which refuses the extra clear.
    refuse(
        group,
        "keep[1] = nil\nreturn",
        17,
        "exact finalizer continuation",
    );
    // The pair is swapped: eighteen statements, wrong shape.
    refuse(
        group,
        "collectgarbage(\"collect\")\nkeep[1] = nil\nreturn",
        18,
        "exact finalizer continuation",
    );
    // A non-empty return is not the empty terminal statement.
    refuse(
        group,
        "keep[1] = nil\ncollectgarbage(\"collect\")\nreturn true",
        18,
        "exact finalizer continuation",
    );
    // The trailing clear must target literal slot one.
    let wrong_slot = reclaim.replacen(
        "end\nkeep[1] = nil\ncollectgarbage(\"collect\")\nreturn",
        "end\nkeep[2] = nil\ncollectgarbage(\"collect\")\nreturn",
        1,
    );
    assert_eq!(count(&wrong_slot), 18);
    match seal(&wrong_slot) {
        Err(error) => assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedTarget {
                shape: "literal integer slot 1"
            }
        ),
        Ok(_) => panic!("the wrong-slot clear was sealed"),
    }
    // The trailing clear must store nil.
    refuse(
        "end\nkeep[1] = nil\ncollectgarbage(\"collect\")\nreturn",
        "end\nkeep[1] = 1\ncollectgarbage(\"collect\")\nreturn",
        18,
        "keep[1] = nil",
    );
    // A five-level marker where the group expects four refuses at its body.
    refuse(
        "do do do do end end end end\nkeep[1] = nil",
        "do do do do do end end end end end\nkeep[1] = nil",
        18,
        "nested empty finalizer marker",
    );
    // The trailing collection must still be the literal collect mode.
    let stepped = reclaim.replacen(
        "keep[1] = nil\ncollectgarbage(\"collect\")\nreturn",
        "keep[1] = nil\ncollectgarbage(\"step\")\nreturn",
        1,
    );
    assert_eq!(count(&stepped), 18);
    match seal(&stepped) {
        Err(error) => assert!(
            matches!(error.kind, PlanErrorKind::UnsupportedExpression { .. }),
            "{:?}",
            error.kind
        ),
        Ok(_) => panic!("the stepped collection was sealed"),
    }
}

// ---------------------------------------------------------------------------
// K. User-visible diagnostics: one rendered shape, named planner seals, and
// one admission message. Each assertion pins whole text, not a substring.
// ---------------------------------------------------------------------------

fn seal_refusal(source: &str) -> PlanError {
    plan::seal_source(source, &catalog()).expect_err("the source was sealed")
}

/// `PlanError`'s Display is the only surface every planning refusal shares.
/// Pin its phase word, exact byte range and kind once so a format change
/// cannot ripple silently across every planning diagnostic.
#[test]
fn plan_error_display_pins_the_phase_bytes_and_kind() {
    let source = "local weak = {}\nrepeat\n  weak[1] = weak\nuntil true\n";
    let error = plan_error(source);
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedStatement { shape: "repeat" },
        "{error}"
    );
    assert_eq!(error.phase, Phase::Plan, "{error}");
    assert_eq!((error.span.start, error.span.end), (16, 50), "{error}");
    assert_eq!((error.line, error.column), (2, 1), "{error}");
    assert_eq!(
        error.to_string(),
        "Plan refusal at bytes 16..50 (line 2, column 1): UnsupportedStatement { shape: \"repeat\" }"
    );

    // The same statement position with the neighbouring unsupported shape. Both
    // cases share the phase word, byte framing and position, so only the shape
    // differs: together they show the shape travels through the diagnostic
    // instead of being a literal every refusal would render as `repeat`.
    let looping = "local weak = {}\nwhile true do\n  weak[1] = weak\nend\n";
    let loop_error = plan_error(looping);
    assert_eq!(
        loop_error.kind,
        PlanErrorKind::UnsupportedExpression {
            shape: "while condition must be counter < limit"
        },
        "{loop_error}"
    );
    assert_eq!(loop_error.phase, Phase::Plan, "{loop_error}");
    assert_eq!(
        (loop_error.span.start, loop_error.span.end),
        (22, 26),
        "{loop_error}"
    );
    assert_eq!((loop_error.line, loop_error.column), (2, 7), "{loop_error}");
    assert_eq!(
        loop_error.to_string(),
        "Plan refusal at bytes 22..26 (line 2, column 7): UnsupportedExpression { shape: \"while condition must be counter < limit\" }"
    );
}

/// The install path admits only a child body that ends in the `error(byte
/// string, 0)` Result. A plain return reaches the finalizer check itself and
/// must not be mistaken for the neighbouring payload refusal.
#[test]
fn finalizer_install_requires_the_sealed_result_error_body() {
    let source = "local u = newproxy(true)\nlocal function check(proxy)\n    local t = {}\n    local other = newproxy(false)\n    t[1] = proxy\n    assert(rawequal(t[1], proxy))\n    return check\nend\nlocal mt = getmetatable(u)\nmt.__gc = check\nreturn";
    let error = seal_refusal(source);
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedStatement {
            shape: "sealed userdata Result-error body"
        },
        "{error}"
    );
    assert_eq!((error.span.start, error.span.end), (57, 171), "{error}");
    assert_eq!((error.line, error.column), (3, 5), "{error}");
    assert_eq!(
        error.to_string(),
        "Plan refusal at bytes 57..171 (line 3, column 5): UnsupportedStatement { shape: \"sealed userdata Result-error body\" }"
    );

    // The neighbouring terminal check is a different message: the same body
    // ending in `error` reaches the exact-payload refusal, not this one.
    let payload = source.replace("    return check", "    error(\"boom\", 0)");
    assert_ne!(payload, source);
    let neighbouring = seal_refusal(&payload);
    assert_eq!(
        neighbouring.kind,
        PlanErrorKind::UnsupportedStatement {
            shape: "exact userdata finalizer error payload"
        },
        "{neighbouring}"
    );
}

/// With the install present the child's Result payload must be exactly
/// `[0, 255]`. Both a printable payload and the adjacent `\000\254` reach
/// this check; only `\000\255` seals.
#[test]
fn finalizer_install_requires_the_exact_error_payload() {
    let source = "local u = newproxy(true)\nlocal function check(proxy)\n    local t = {}\n    local other = newproxy(false)\n    t[1] = proxy\n    assert(rawequal(t[1], proxy))\n    error(\"boom\", 0)\nend\nlocal mt = getmetatable(u)\nmt.__gc = check\nreturn";
    let error = seal_refusal(source);
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedStatement {
            shape: "exact userdata finalizer error payload"
        },
        "{error}"
    );
    assert_eq!((error.span.start, error.span.end), (57, 175), "{error}");
    assert_eq!((error.line, error.column), (3, 5), "{error}");
    assert_eq!(
        error.to_string(),
        "Plan refusal at bytes 57..175 (line 3, column 5): UnsupportedStatement { shape: \"exact userdata finalizer error payload\" }"
    );

    let adjacent = source.replace("error(\"boom\", 0)", "error(\"\\000\\254\", 0)");
    assert_ne!(adjacent, source);
    assert_eq!(
        seal_refusal(&adjacent).kind,
        PlanErrorKind::UnsupportedStatement {
            shape: "exact userdata finalizer error payload"
        }
    );

    // The accepted payload seals, so the refusal above is about the bytes and
    // not about the terminal shape. A plain return is the different message.
    let accepted = source.replace("error(\"boom\", 0)", "error(\"\\000\\255\", 0)");
    assert_ne!(accepted, source);
    assert!(
        plan::seal_source(&accepted, &catalog()).is_ok(),
        "the exact [0, 255] payload must seal"
    );
    let body = source.replace("    error(\"boom\", 0)", "    return check");
    assert_ne!(body, source);
    assert_eq!(
        seal_refusal(&body).kind,
        PlanErrorKind::UnsupportedStatement {
            shape: "sealed userdata Result-error body"
        }
    );
}

/// An unclassified global `require` is refused by the natural-language
/// admission table, before any plan exists. Pin its whole message and span.
#[test]
fn admission_refusal_pins_the_global_require_message() {
    let source = "local spec = \"x\"\nrequire(spec)\n";
    let error = plan::analyze(source).expect_err("the global require was admitted");
    assert_eq!(error.phase, Phase::Analyze, "{error}");
    assert_eq!(
        error.kind,
        PlanErrorKind::Admission {
            message: "global require call is not an import".to_string()
        },
        "{error}"
    );
    assert_eq!((error.span.start, error.span.end), (17, 30), "{error}");
    assert_eq!((error.line, error.column), (2, 1), "{error}");
    assert_eq!(
        error.to_string(),
        "Analyze refusal at bytes 17..30 (line 2, column 1): Admission { message: \"global require call is not an import\" }"
    );

    // A declared static import takes the earlier ImportRefused path, so this
    // admission anchor is not satisfied by any import-shaped source.
    let declared = "local probe = require(\"two words\")\n";
    assert_eq!(
        plan::analyze(declared)
            .expect_err("the static import was admitted")
            .kind,
        PlanErrorKind::ImportRefused {
            spec: "two words".to_string()
        }
    );
}

// ---------------------------------------------------------------------------
// I. The write forms and receivers the runtime would fault on.
// ---------------------------------------------------------------------------

/// `host_owner::set_edge` stores a `Value::Float` under a named key. The heap
/// already held a scalar there — `write_edge` stores `EdgeValue::Scalar` and
/// `named_value` returns it unchanged — so only the dispatcher and the heap's
/// typed assertion were narrower than the store. A named key is not a sequence
/// index, so `rawlen` stays 0 while the entry is still a key `next` reports.
#[test]
fn named_key_number_write_is_stored_and_observed() {
    assert_eq!(
        run_value("local t = {}\nt.k = 1\nreturn rawlen(t)\n"),
        Value::Float(0.0),
        "a named key is not a sequence index"
    );
    // The bracket spelling reaches the same named-key arm of the dispatcher.
    assert_eq!(
        run_value("local t = {}\nt[\"k\"] = 1\nreturn rawlen(t)\n"),
        Value::Float(0.0)
    );
    // A named entry is a key whatever class of value sits under it.
    assert_run_bool("local t = {}\nt.k = 1\nreturn next(t) == nil\n", false);
    // A later nil write removes the record again, so the table is empty.
    assert_run_bool(
        "local t = {}\nt.k = 1\nt.k = nil\nreturn next(t) == nil\n",
        true,
    );
    // The neighbouring value classes the dispatcher accepts still seal, and the
    // one value the heap's mode parser reads, a string, stays accepted there.
    for accepted in [
        "local t = {}\nt.k = \"v\"\nreturn rawlen(t)\n",
        "local t = {}\nt.k = true\nreturn rawlen(t)\n",
        "local t = {}\nt.k = nil\nreturn rawlen(t)\n",
        "local t = {}\nlocal v = {}\nt.k = v\nreturn rawlen(t)\n",
        "local t = {}\nt.__mode = \"k\"\nreturn rawlen(t)\n",
    ] {
        assert!(
            plan::seal_source(accepted, &catalog()).is_ok(),
            "an accepted named-key write was refused:\n{accepted}"
        );
    }
}

// ---------------------------------------------------------------------------
// L. The three remaining source-reachable runtime faults.
// ---------------------------------------------------------------------------

/// Compile one strict program and run it to its single return value.
fn run_value(source: &str) -> Value {
    let program = compile_source(source);
    let mut vm = bind_program(program, LuaCollection::Enabled);
    assert_eq!(vm.run().expect("vm run"), VmStatus::Halted);
    let [result] = vm.stack() else {
        panic!("unexpected stack: {:?}", vm.stack());
    };
    result.clone()
}

fn assert_run_bool(source: &str, expected: bool) {
    assert_eq!(run_value(source), Value::Bool(expected), "{source}");
}

/// `next(t) == nil` asks a question about keys. The runtime answered it by
/// decoding the stored value too, and a userdata, closure or cell edge made that
/// decode fail with "next key is not a guest key" — a sealed program the runtime
/// rejected. Table and string values already decoded, so they are controls here.
#[test]
fn next_is_empty_does_not_decode_the_stored_value() {
    let cases: [(&str, bool); 6] = [
        // No entry at all.
        ("local t = {}\nreturn next(t) == nil\n", true),
        // One numeric entry whose value is a userdata handle.
        (
            "local t = {}\nlocal u = newproxy(false)\nt[1] = u\nreturn next(t) == nil\n",
            false,
        ),
        // One numeric entry whose value is a table.
        (
            "local t = {}\nlocal h = {}\nt[1] = h\nreturn next(t) == nil\n",
            false,
        ),
        // One numeric entry whose value is a string.
        ("local t = {}\nt[1] = \"a\"\nreturn next(t) == nil\n", false),
        // One named entry whose value is a string.
        ("local t = {}\nt.k = \"a\"\nreturn next(t) == nil\n", false),
        // The only key was cleared, so the table is empty again.
        (
            "local t = {}\nt[1] = \"a\"\nt[1] = nil\nreturn next(t) == nil\n",
            true,
        ),
    ];
    for (source, expected) in cases {
        assert_run_bool(source, expected);
    }
}

/// The `rawget` value summary is keyed by one owner binding and one key binding,
/// and only a write with an object key can put a table at such a pair. A numeric
/// key is an `ExprPlan::Number`, so `scan_rawget_block` skips that write, and the
/// object-key value rule still refuses a number under an *object* key. A
/// numeric-valued write therefore neither marks nor clears the pair a `rawget`
/// reads: it is a different key, not a second way to store a scalar there. This
/// pins that a numeric key and a table-valued key are never confused.
#[test]
fn numeric_number_write_does_not_disturb_the_rawget_value_summary() {
    // A numeric entry elsewhere does not make the rawget site refuse.
    assert_eq!(
        run_value("local o = {}\nlocal k = {}\no[1] = 2\nreturn rawget(o, k)\n"),
        Value::Null
    );

    // A table at the object key marks the pair. The later numeric write is
    // another key, so it does not clear that mark and the site stays refused.
    let error = seal_refusal(
        "local o = {}\nlocal k = {}\nlocal v = {}\no[k] = v\no[1] = 2\nreturn rawget(o, k)\n",
    );
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedCall {
            shape: "rawget key may hold a table value"
        },
        "{error}"
    );

    // A number under the object key is still the object-key value rule's own
    // refusal, so a numeric value cannot be mistaken for a table at that pair.
    let error = seal_refusal("local o = {}\nlocal k = {}\no[k] = 2\nreturn rawget(o, k)\n");
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedExpression {
            shape: "object-key value requires a string, nil or table local"
        },
        "{error}"
    );
}

/// `rawequal` compares identity. A table value stored under the numeric index is
/// simply a different value from the userdata, so the answer is `false`; the
/// runtime rejected the program because it assumed a userdata edge.
#[test]
fn rawequal_of_a_non_userdata_edge_answers_false() {
    let cases: [(&str, bool); 5] = [
        // A table edge.
        (
            "local t = {}\nlocal h = {}\nlocal u = newproxy(false)\nt[1] = h\nreturn rawequal(t[1], u)\n",
            false,
        ),
        // A string edge.
        (
            "local t = {}\nlocal u = newproxy(false)\nt[1] = \"s\"\nreturn rawequal(t[1], u)\n",
            false,
        ),
        // No edge at all: nil is not the userdata.
        (
            "local t = {}\nlocal u = newproxy(false)\nreturn rawequal(t[1], u)\n",
            false,
        ),
        // The same userdata.
        (
            "local t = {}\nlocal u = newproxy(false)\nt[1] = u\nreturn rawequal(t[1], u)\n",
            true,
        ),
        // A different userdata.
        (
            "local t = {}\nlocal u = newproxy(false)\nlocal w = newproxy(false)\nt[1] = w\nreturn rawequal(t[1], u)\n",
            false,
        ),
    ];
    for (source, expected) in cases {
        assert_run_bool(source, expected);
    }
}

/// A weak-value table keeps a numeric entry across a real collection.
///
/// `sweep::value_dead` answers `false` for every `EdgeValue::Scalar`, so
/// `sweep::decide` keeps the record: a number has no identity for the
/// collector to lose, and `__mode = "v"` must not clear it. `rawlen` is the
/// sequence reader this subset admits, and it skips a cursor gap, so a
/// surviving border of 1 distinguishes a kept numeric value from a cleared
/// one; `next` separately reports the same record as a guest key. The
/// `rawequal` run reads the surviving number through the numeric-key reader
/// and answers `false` instead of faulting on the scalar class.
#[test]
fn weak_value_table_keeps_a_numeric_value_across_collection() {
    let source = r#"
local mt = {}
mt.__mode = "v"
local t = {}
setmetatable(t, mt)
t[1] = 42
collectgarbage("collect")
return rawlen(t)
"#;
    assert_exact_int(&run_value(source), 1);
    assert_run_bool(
        &source.replace("return rawlen(t)", "return next(t) == nil"),
        false,
    );

    let read = r#"
local mt = {}
mt.__mode = "v"
local t = {}
setmetatable(t, mt)
t[1] = 42
collectgarbage("collect")
local u = newproxy(false)
return rawequal(t[1], u)
"#;
    assert_run_bool(read, false);
}

/// A weak-key table keeps a numeric key across a real collection.
///
/// `sweep::key_ok` is unconditionally `true` for `EdgeKey::Number`; a numeric
/// key is not a heap node and no mark bit can drop it. The string value also
/// keeps the record on the strong side, so only the key's survival is at
/// issue. `rawlen` reads the numeric key back as a sequence entry, and `next`
/// reports it as a guest key.
#[test]
fn weak_key_table_keeps_a_numeric_key_across_collection() {
    let source = r#"
local mt = {}
mt.__mode = "k"
local t = {}
setmetatable(t, mt)
t[1] = "sentinel"
collectgarbage("collect")
return rawlen(t)
"#;
    assert_exact_int(&run_value(source), 1);
    assert_run_bool(
        &source.replace("return rawlen(t)", "return next(t) == nil"),
        false,
    );
}

/// `__mode` is an ordinary named field for the value rule.
///
/// A non-string mode is legal Lua: the collector ignores it, which disables
/// weak mode. The heap's mode reader parses only a string, so a number and a
/// boolean are both stored and both leave the table strong. Refusing only the
/// number, as the earlier parser-fault rule did, made two writes with identical
/// Lua semantics depend on their value class; both are admitted and pinned
/// here. `next(mt)` shows the write is a real entry, and the `"k"` control
/// shows the same program still drops the dead key once a string mode is
/// stored.
#[test]
fn non_string_mode_writes_are_stored_and_inert() {
    assert_run_bool(
        "local mt = {}\nmt.__mode = 1\nreturn next(mt) == nil\n",
        false,
    );
    assert_run_bool(
        "local mt = {}\nmt[\"__mode\"] = 2\nreturn next(mt) == nil\n",
        false,
    );
    assert_run_bool(
        "local mt = {}\nmt.__mode = true\nreturn next(mt) == nil\n",
        false,
    );

    let weak_key = "local mt = {}\nmt.__mode = @mode@\nlocal t = {}\nsetmetatable(t, mt)\ndo\n  local k = {}\n  t[k] = 'sentinel'\nend\ncollectgarbage('collect')\nreturn next(t) == nil\n";
    for mode in ["1", "true"] {
        assert_run_bool(&weak_key.replace("@mode@", mode), false);
    }
    assert_run_bool(&weak_key.replace("@mode@", "'k'"), true);
}

/// The one border `#t` may answer: every key in `1..=n` is present on every
/// path and every positive integral key above `n` is absent on every path.
const BORDER_ABOVE_PRESENT: &str =
    "table length requires a proven unique sequence border: a key above the border is present";
const BORDER_ABOVE_MAY: &str =
    "table length requires a proven unique sequence border: a key above the border may be present";
const BORDER_BELOW_MAY: &str =
    "table length requires a proven unique sequence border: a key below the border may be missing";
const BORDER_UNKNOWN: &str = "table length requires a proven unique sequence border: an unknown key write may leave any key present";
const BORDER_METATABLE: &str =
    "table length requires a proven unique sequence border: the table may have had a metatable set";

fn table_length_after_collect_reads_live_border(fixture: &str) -> Vm {
    use crate::heap::{GuestClass, LuaHeap};

    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit")
        .join(fixture);
    let program = vm::compile_source_file_with_options(&path, sealed_plan_compile_options())
        .unwrap_or_else(|error| panic!("sealed plan compile failed: {error}"))
        .program;
    let collect = import_index(&program, catalogs::COLLECT);
    let read = import_index(&program, catalogs::RAW_LEN);
    let instructions = decode_vmbc(&program.code);
    let calls = instructions
        .iter()
        .filter(|(_, op, args)| {
            *op == vm::OpCode::Call && [collect, read].contains(&call_import(args))
        })
        .map(|(ip, _, args)| (*ip, call_import(args), args[2]))
        .collect::<Vec<_>>();
    let [(collect_ip, collect_call, 1), (read_ip, length_call, 1)] = calls[..] else {
        panic!("expected a single full collection followed by a single length call: {calls:?}");
    };
    assert_eq!((collect_call, length_call), (collect, read));

    let mut paused = pause_before_length(&program, collect_ip);
    let [Value::Array(roots)] = paused.stack() else {
        panic!("expected the collection root packet");
    };
    let carriers = roots.iter().cloned().collect::<Vec<_>>();
    let [receiver, meta] = carriers.as_slice() else {
        panic!("expected only the receiver and metatable roots");
    };
    let (table, metatable, collections) = {
        let mut host = paused.host_context();
        let heap = host.scope_state_mut::<LuaHeap>().unwrap();
        let (GuestClass::Table(table), GuestClass::Table(metatable)) =
            (heap.guest_class(receiver), heap.guest_class(meta))
        else {
            panic!("expected two issued table roots");
        };
        assert_eq!(heap.metatable(table).unwrap(), Some(metatable));
        (table, metatable, heap.stats().collections)
    };
    drop(carriers);
    let ticks = instructions
        .iter()
        .filter(|(ip, _, _)| (collect_ip..read_ip).contains(ip))
        .count();
    paused.set_fuel(ticks as u64);
    assert_eq!(paused.run().unwrap(), VmStatus::Yielded);
    assert_eq!(paused.last_yield_reason(), Some(VmYieldReason::Fuel));
    assert_eq!(paused.ip(), read_ip);
    let [receiver] = paused.stack() else {
        panic!("expected the receiver staged at the length call");
    };
    let receiver = receiver.clone();
    {
        let mut host = paused.host_context();
        let heap = host.scope_state_mut::<LuaHeap>().unwrap();
        assert_eq!(heap.stats().collections, collections + 1);
        assert!(
            matches!(heap.guest_class(&receiver), GuestClass::Table(actual) if actual == table)
        );
        assert_eq!(heap.metatable(table).unwrap(), Some(metatable));
        assert_eq!(heap.named_value(metatable, "__len").unwrap(), Value::Null);
    }
    drop(receiver);
    paused
}

fn pause_before_length(program: &vm::Program, read_ip: usize) -> Vm {
    let mut registry = HostFunctionRegistry::empty();
    host_owner::register(&mut registry).unwrap();
    let paused = (1..=64)
        .find_map(|fuel| {
            let mut vm = Vm::new(program.clone());
            registry.bind_vm_cached(&mut vm).unwrap();
            host_owner::install(&mut vm, host_owner::Collection::Enabled).unwrap();
            vm.set_fuel_check_interval(1).unwrap();
            vm.set_fuel(fuel);
            if vm.run().unwrap() == VmStatus::Yielded && vm.ip() == read_ip {
                assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
                Some(vm)
            } else {
                None
            }
        })
        .expect("yield immediately before the length call");
    assert_eq!(paused.call_depth(), 0);
    paused
}

fn append_length_key(paused: &mut Vm) {
    let [value] = paused.stack() else {
        panic!("length operand not staged")
    };
    let value = value.clone();
    {
        use crate::heap::{GuestClass, LuaHeap};

        let mut host = paused.host_context();
        let heap = host.scope_state_mut::<LuaHeap>().unwrap();
        let GuestClass::Table(table) = heap.guest_class(&value) else {
            panic!("expected the issued table")
        };
        assert_eq!(heap.raw_sequence_len(table).unwrap(), 2.0);
        heap.set_number_scalar(table, 3.0, Value::Float(3.0))
            .unwrap();
        assert_eq!(heap.raw_sequence_len(table).unwrap(), 3.0);
    }
}

fn run_with_appended_length_key(program: vm::Program, read_ip: usize) -> Vec<Value> {
    let mut paused = pause_before_length(&program, read_ip);
    append_length_key(&mut paused);
    paused.set_fuel(1_000);
    assert_eq!(paused.run().unwrap(), VmStatus::Halted);
    paused.stack().to_vec()
}

const ASSIGNMENT_PREFIX_CONTROL: &str = "local t = {1, 2}\nlocal n = 90\ndo n =  1 end\n";
const ASSIGNMENT_SAFEPOINT_TAIL: &str = "local last = {7.0}\nreturn 9.0\n";

#[test]
fn terminal_table_length_refuses_ambiguous_or_metatable_shapes() {
    for (source, shape) in [
        // Missing key one: the border may skip it.
        ("local t = {}; t[2] = 1; return #t", BORDER_ABOVE_PRESENT),
        // An interior hole under later present keys: four elements, key two
        // deleted, so the first prefix stops at one and three still exists.
        (
            "local t = {1, 2, 3, 4}; t[2] = nil; return #t",
            BORDER_ABOVE_PRESENT,
        ),
        // A deleted first key leaves the second one above the border.
        (
            "local t = {1, 2}; t[1] = nil; return #t",
            BORDER_ABOVE_PRESENT,
        ),
        // A loop write is tracked per trip, so keys nine and ten are known
        // present and the first gap is the border.
        (
            "local t = {}; for i = 9, 10 do t[i] = i end; return #t",
            BORDER_ABOVE_PRESENT,
        ),
        // A branch may add the next key on one path only.
        (
            "local t = {1, 2}; local n = 0; if n < 1 then t[3] = 1 end; return #t",
            BORDER_ABOVE_MAY,
        ),
        // A branch may delete a key below the prefix on one path only.
        (
            "local t = {1, 2}; local n = 0; if n < 1 then t[1] = nil end; return #t",
            BORDER_BELOW_MAY,
        ),
        // A non-literal numeric key write may hit any key.
        (
            "local t = {1, 2}; local n = 1; t[n] = 1; return #t",
            BORDER_UNKNOWN,
        ),
        // A present __len prevents the raw numeric fallback.
        (
            "local t = {1, 2}; local m = {}; setmetatable(t, m); m.__len = false; return #t",
            BORDER_METATABLE,
        ),
        // A branch may attach one on one path only.
        (
            "local t = {1, 2}; local m = {}; local n = 0; if n < 1 then setmetatable(t, m) end; return #t",
            BORDER_METATABLE,
        ),
        // A definitely present key above the border outranks a key that is
        // only present on one path, no matter which map entry is visited first.
        (
            "local t = {1}; t[4] = 4; local n = 0; if n < 1 then t[5] = 5 end; return #t",
            BORDER_ABOVE_PRESENT,
        ),
        // Without that definite key the uncertain later key keeps its own,
        // older message.
        (
            "local t = {1}; local n = 0; if n < 1 then t[5] = 5 end; return #t",
            BORDER_ABOVE_MAY,
        ),
    ] {
        let error = seal_refusal(source);
        let start = source.rfind('t').unwrap() as u32;
        assert_eq!(error.phase, Phase::Plan, "{source}: {error}");
        assert_eq!(
            (error.span.start, error.span.end),
            (start, start + 1),
            "{source}: {error}"
        );
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedExpression { shape },
            "{source}: {error}"
        );
    }

    // The mixed draft above planned forty-eight times must always pick the
    // definite key: each plan builds a fresh map with a fresh iteration order,
    // and a diagnostic that depends on that order is not a diagnostic.
    let mixed = "local t = {1}; t[4] = 4; local n = 0; if n < 1 then t[5] = 5 end; return #t";
    for _ in 0..48 {
        let error = seal_refusal(mixed);
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: BORDER_ABOVE_PRESENT,
            },
            "{error}"
        );
    }
}

/// `rawlen` of a string is a value the host can honour: it answers the byte
/// length. The plan therefore admits a string local and refuses only the
/// scalar classes the host cannot read as bytes, which is the `rawlen` half of
/// the receiver rule and keeps the admitted shape from faulting.
#[test]
fn rawlen_of_a_string_local_answers_its_byte_length() {
    let source = "local s = \"abc\"\nreturn rawlen(s)\n";
    assert!(
        plan::seal_source(source, &catalog()).is_ok(),
        "a string operand is one the host can honour"
    );
    assert_eq!(run_value(source), Value::Float(3.0));

    // The table operand stays the sequence reader the subset already had.
    assert_eq!(
        run_value("local t = {}\nt[1] = 2\nreturn rawlen(t)\n"),
        Value::Float(1.0)
    );
}

/// The audit shapes in one place, now that a table can hold a number.
///
/// Every admitted shape must either be refused at plan time or answered with a
/// value: a `.lua` file the CLI accepts may not fault for these reasons. The two
/// write shapes that used to be refused because the dispatcher had no arm now
/// carry a positive witness — the value they store, read back through the one
/// observation the subset has for it — instead of a changed expectation.
#[test]
fn admitted_surface_has_no_source_reachable_runtime_fault() {
    #[derive(Clone, Copy)]
    enum Expected {
        Refused(&'static str),
        Bool(bool),
        Float(f64),
    }

    let cases: [(&str, &str, Expected); 10] = [
        (
            "F1 named key writes a number",
            "local t = {}\nt.k = 1\nreturn rawlen(t)\n",
            Expected::Float(0.0),
        ),
        (
            "F2 numeric key writes a number",
            "local t = {}\nt[1] = 2\nreturn rawlen(t)\n",
            Expected::Float(1.0),
        ),
        (
            "F3 numeric key writes a boolean",
            "local t = {}\nt[1] = true\nreturn rawlen(t)\n",
            Expected::Refused(
                "UnsupportedTarget { shape: \"numeric key write does not admit a boolean\" }",
            ),
        ),
        (
            "F4 next decodes a userdata value",
            "local t = {}\nlocal u = newproxy(false)\nt[1] = u\nreturn next(t) == nil\n",
            Expected::Bool(false),
        ),
        (
            "F5 rawget returns a table value",
            "local o = {}\nlocal k = {}\nlocal v = {}\no[k] = v\nreturn rawget(o, k)\n",
            Expected::Refused("UnsupportedCall { shape: \"rawget key may hold a table value\" }"),
        ),
        (
            "F6 rawequal meets a table value",
            "local t = {}\nlocal h = {}\nlocal u = newproxy(false)\nt[1] = h\nreturn rawequal(t[1], u)\n",
            Expected::Bool(false),
        ),
        (
            "numeric __mode is stored but never parsed",
            "local t = {}\nt.__mode = 1\nreturn next(t) == nil\n",
            Expected::Bool(false),
        ),
        // The numeric record is a key, not a value class the key count skips.
        (
            "a numeric key holding a number is an entry",
            "local t = {}\nt[1] = 2\nreturn next(t) == nil\n",
            Expected::Bool(false),
        ),
        (
            "a named key holding a number is an entry",
            "local t = {}\nt.k = 1\nreturn next(t) == nil\n",
            Expected::Bool(false),
        ),
        // A number under the numeric index is not the userdata, so identity
        // answers false instead of a userdata-only read faulting.
        (
            "F6 rawequal meets a number",
            "local t = {}\nlocal u = newproxy(false)\nt[1] = 2\nreturn rawequal(t[1], u)\n",
            Expected::Bool(false),
        ),
    ];

    for (name, source, expected) in cases {
        match expected {
            Expected::Refused(kind) => {
                let error = plan::seal_source(source, &catalog())
                    .err()
                    .unwrap_or_else(|| panic!("{name}: the source was sealed"));
                let rendered = error.to_string();
                assert!(
                    rendered.ends_with(&format!(": {kind}")),
                    "{name}: expected {kind}, got {rendered}"
                );
            }
            Expected::Bool(value) => {
                assert_eq!(run_value(source), Value::Bool(value), "{name}");
            }
            Expected::Float(value) => {
                assert!(
                    plan::seal_source(source, &catalog()).is_ok(),
                    "{name}: the source was refused"
                );
                assert_eq!(run_value(source), Value::Float(value), "{name}");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Zero-argument collecting function value call: near-miss guards and seal
// root re-proof.
// ---------------------------------------------------------------------------

const ZERO_ARG_COLLECT_PREFIX: &str = "\
local root = {}
local child = {}
root.child = child
local weak = {}
local mode = {}
mode.__mode = 'v'
setmetatable(weak, mode)
do
  local orphan = {}
  weak[1] = orphan
end
";

fn zero_arg_source(body: &str, tail: &str) -> String {
    format!("{ZERO_ARG_COLLECT_PREFIX}local function sweep()\n{body}\nend\nreturn {tail}\n")
}

const LEXICAL_TABLE_RESULT_SOURCE: &str = "\
local function make()
  local t = {41}
  collectgarbage('collect')
  return t
end
local result = make()
collectgarbage('collect')
return result[1]
";

// ---------------------------------------------------------------------------
// The sealed first allocation safepoint: re-proved roots and suffix confinement.
// ---------------------------------------------------------------------------

const ALLOCATION_SAFEPOINT_SOURCE: &str = "\
local root = {}
local child = {}
root.child = child
local weak = {}
local mode = {}
mode.__mode = 'v'
setmetatable(weak, mode)
do
  local orphan = {}
  weak[1] = orphan
end
local t = {7.0}
return 9.0
";

// ---------------------------------------------------------------------------
// Pending table argument: staged read, conditional packet root and suffix
// re-proof.
// ---------------------------------------------------------------------------

const PENDING_TABLE_PREFIX: &str = "\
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
end
";

fn pending_table_source(child_arg: &str) -> String {
    format!(
        "{PENDING_TABLE_PREFIX}local function sweep()\n  collectgarbage('collect')\n  return nil\nend\nsetmetatable(rawget(weak, 1), {child_arg})\ncollectgarbage('collect')\nreturn 41\n"
    )
}

const PENDING_TABLE_SUFFIX: &str = "\
local function sweep()
  collectgarbage('collect')
  return nil
end
setmetatable(rawget(weak, 1), sweep())
collectgarbage('collect')
return 41
";

#[cfg(target_os = "linux")]
#[test]
fn strict_fixed_module_compiles_real_sources_and_certifies_both_arms() {
    use fixed_module::{compile_bundle, read_and_seal_bundle};
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-fixed-module");
    let input = read_and_seal_bundle(
        &base.join("write-first-read-second.lua"),
        "pd_fixed_bundle_fixture",
        &base.join("module.lua"),
    )
    .unwrap();
    let bundle = compile_bundle(input).unwrap();
    let program = bundle.program();
    let decoded = decode_vmbc(&program.code);
    let [first, second] = bundle.request_sites();
    assert_eq!(program.script_functions.len(), 1);
    assert_eq!(program.callable_prototypes.len(), 1);
    assert_eq!(program.root_callable_bindings.len(), 1);
    assert!(first.begin < first.commit && first.commit < first.hit && first.hit < second.begin);
    let array = vm::HostTypeSchema::Array(Box::new(vm::HostTypeSchema::Unknown));
    for (name, args, result, ips) in [
        (
            "module_begin",
            vec![vm::HostTypeSchema::Int],
            vm::HostTypeSchema::Bool,
            [first.begin, second.begin],
        ),
        (
            "module_commit",
            vec![vm::HostTypeSchema::Int, array.clone()],
            array.clone(),
            [first.commit, second.commit],
        ),
        (
            "module_hit",
            vec![vm::HostTypeSchema::Int],
            array,
            [first.hit, second.hit],
        ),
    ] {
        let id = import_index(program, &format!("lua_internal::{name}"));
        let schema = program.host_import_schemas()[id].as_ref().unwrap();
        assert_eq!(
            schema
                .params
                .iter()
                .map(|p| p.schema.clone())
                .collect::<Vec<_>>(),
            args
        );
        assert_eq!(schema.return_type, result);
        for resume in ips {
            let (_, op, operands) = decoded.iter().find(|(ip, _, _)| *ip + 4 == resume).unwrap();
            assert_eq!(
                (*op, call_import(operands), usize::from(operands[2])),
                (vm::OpCode::Call, id, args.len())
            );
        }
    }
    assert_eq!(
        decoded
            .iter()
            .filter(|(_, op, args)| *op == vm::OpCode::CallValue && args == &[0])
            .count(),
        2
    );
    println!(
        "fixed module: {first:?}, {second:?}; one child and exact typed imports\n{}",
        vm::disassemble_program(program)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn strict_fixed_module_sources_encode_the_shipped_artifact() {
    use fixed_module::{compile_bundle, read_and_seal_bundle};
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-fixed-module");
    let input = read_and_seal_bundle(
        &base.join("after-last-local-and-collect.lua"),
        "pd_fixed_bundle_fixture",
        &base.join("module.lua"),
    )
    .unwrap();
    let bundle = compile_bundle(input).unwrap();
    // The shipped artifact is the Core encoding of the very same bundle, so the
    // current compilation must reproduce its bytes without any stored program.
    let encoded = vm::vmbc::encode_program(bundle.program()).unwrap();
    let shipped =
        include_bytes!("../fixtures/luajit/strict-fixed-module/after-last-local-and-collect.vmbc");
    assert_eq!(
        encoded.len(),
        shipped.len(),
        "shipped fixed-module artifact length"
    );
    let drift = encoded
        .iter()
        .zip(shipped.iter())
        .position(|(current, frozen)| current != frozen);
    assert_eq!(
        drift, None,
        "first byte where the current compilation leaves the shipped artifact"
    );
    assert_eq!(
        encoded.as_slice(),
        shipped.as_slice(),
        "current compilation must encode the shipped fixed-module artifact"
    );
    println!("fixed module artifact reproduced: {} bytes", encoded.len());
}

#[cfg(target_os = "linux")]
#[test]
fn strict_fixed_module_compiles_snapshot_without_reopening_sources() {
    use fixed_module::{compile_bundle, read_and_seal_bundle};
    let root = std::env::temp_dir().join(format!(
        "sealed-module-snapshot-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&root).unwrap();
    let main = root.join("main.lua");
    let module = root.join("module.lua");
    std::fs::write(
        &main,
        include_str!("../fixtures/luajit/strict-fixed-module/write-first-read-second.lua"),
    )
    .unwrap();
    std::fs::write(
        &module,
        include_str!("../fixtures/luajit/strict-fixed-module/module.lua"),
    )
    .unwrap();
    let snapshot = read_and_seal_bundle(&main, "pd_fixed_bundle_fixture", &module).unwrap();
    std::fs::write(&main, "not the original main").unwrap();
    std::fs::remove_file(&module).unwrap();
    assert_eq!(
        compile_bundle(snapshot)
            .unwrap()
            .program()
            .script_functions
            .len(),
        1
    );
}

// ---------------------------------------------------------------------------
// M. Numeric `for` with an early `break`.
// ---------------------------------------------------------------------------

/// `break` on the `i == 4` trip must stop the accumulator at `1 + 2 + 3 = 6`,
/// and the trailing `n = n + 10` must then run, so the returned value is
/// `16.0`: the assertion observes both the pre-break accumulation and the
/// statement after the loop on the one production `run_value` path. The program
/// is admitted only through the strict production plugin: if the planner still
/// refuses the `if`/`else` arm (or the `break`) inside a numeric `for` body,
/// nothing is emitted, no VM is bound, and this assertion is the observation of
/// that refusal.
#[test]
fn numeric_for_break_fixture_runs_in_strict_vm() {
    let source = include_str!("../fixtures/luajit/numeric-for-break.lua");
    assert_eq!(run_value(source), Value::Float(16.0), "{source}");
}

/// The same 106-byte fixture through the inline-source lane, so the file entry
/// and this test share one source text.
const NUMERIC_FOR_BREAK_SOURCE: &str = include_str!("../fixtures/luajit/numeric-for-break.lua");

/// Scalar bodies with `break`, in the contract's order. Row 1 keeps a statement
/// after the exit: `do break end; n = n + 100` must skip the rest of that trip,
/// so a loop that only updates the visible index without honouring the Core
/// `Break` cannot pass. Rows 3-8 exercise write-then-break, an unreachable
/// `else` arm, a zero-trip header whose `break` never runs, a descending step,
/// and the two `do`/`if` nestings.
#[test]
fn numeric_for_break_scalar_body_runs_exact_trips() {
    for (source, expected) in [
        (
            "local n = 0; for i = 1, 3 do do break end; n = n + 100 end; return n",
            0.0,
        ),
        (NUMERIC_FOR_BREAK_SOURCE, 16.0),
        (
            "local n = 0; for i = 1, 3 do n = n + i; break end; return n",
            1.0,
        ),
        (
            "local n = 0; for i = 1, 3 do if i < 9 then n = n + i else break end end; return n",
            6.0,
        ),
        (
            "local n = 0; for i = 3, 1 do n = n + 1; break end; n = n + 10; return n",
            10.0,
        ),
        (
            "local n = 0; for i = 3, 1, -1 do n = n + i; if i < 3 then break end end; return n",
            5.0,
        ),
        (
            "local n = 0; for i = 1, 10 do do if i < 4 then n = n + i else break end end end; return n",
            6.0,
        ),
        (
            "local n = 0; for i = 1, 10 do if i < 4 then n = n + i else do break end end end; return n",
            6.0,
        ),
    ] {
        assert_eq!(run_value(source), Value::Float(expected), "{source}");
    }
}

// ---------------------------------------------------------------------------
// N. Numeric `for` with a scalar `if`/`do` body and no `break`.
// ---------------------------------------------------------------------------

/// The same 90-byte fixture `numeric-for-break.lua`'s sibling runs through the
/// production strict VM: the body is the scalar subset but carries **no**
/// `break`, so admission must follow the statement classes rather than the
/// presence of an early exit. The after-`if` write runs on every trip, so
/// `1 + 2 + 10*4 = 43.0`.
#[test]
fn numeric_for_scalar_control_fixture_runs_in_strict_vm() {
    let source = include_str!("../fixtures/luajit/numeric-for-scalar-control.lua");
    assert_eq!(run_value(source), Value::Float(43.0), "{source}");
}

/// Business rows for the same admission rule, one shape per line: `then`-only
/// and `then`/`else` arms that are both taken and not taken, `do` alone, `do`
/// wrapping `if`, `if` wrapping `do`, a zero-trip header, a descending step,
/// and the after-`if` write on every trip. The last row is the control: an
/// ordinary numeric `for` body with table writes and no control-flow statement
/// must keep its original proof, not be re-judged by the new scalar path.
#[test]
fn numeric_for_scalar_control_runs_without_a_break() {
    for (source, expected) in [
        (
            "local n = 0; for i = 1, 4 do if i < 3 then n = n + i end n = n + 10 end; return n",
            43.0,
        ),
        (
            "local n = 0; for i = 1, 3 do if i < 2 then n = n + 1 else n = n + 100 end end; return n",
            201.0,
        ),
        (
            "local n = 0; for i = 1, 2 do if i < 9 then n = n + i else n = n + 100 end end; return n",
            3.0,
        ),
        (
            "local n = 0; for i = 1, 3 do do n = n + i end end; return n",
            6.0,
        ),
        (
            "local n = 0; for i = 1, 4 do do if i < 3 then n = n + 1 end end n = n + 10 end; return n",
            42.0,
        ),
        (
            "local n = 0; for i = 1, 3 do if i < 3 then do n = n + 1 end end end; return n",
            2.0,
        ),
        (
            "local n = 0; for i = 3, 1 do if i < 2 then n = n + i end end; n = n + 10; return n",
            10.0,
        ),
        (
            "local n = 0; for i = 3, 1, -1 do if i < 3 then n = n + i end end; return n",
            3.0,
        ),
        (
            "local n = 0; local t = {1}; for i = 1, 2 do t[1] = i end; n = t[1]; return n",
            2.0,
        ),
    ] {
        assert_eq!(run_value(source), Value::Float(expected), "{source}");
    }
}

// ---------------------------------------------------------------------------
// Lua 5.2 lexical `_ENV` seams in the bounded source seals.
//
// A free builtin name reads the environment that is lexically visible at the
// callee. The witnesses below may rename every local and parameter, so the
// environment is a name, not a syntax token: when a declaration of `_ENV`
// covers the call the builtin proof is gone and the source must keep the
// ordinary shape/plan refusal. Every source in this section is only planned:
// no guest executes and no artifact is emitted.
// ---------------------------------------------------------------------------

const TABLE_LENGTH_WITNESS: &str =
    include_str!("../fixtures/luajit/strict-table-length/after-collect.lua");
const LOCAL_LENGTH_WITNESS: &str =
    include_str!("../fixtures/luajit/local-length-after-collect.lua");
const WEAK_STRING_WITNESS: &str = include_str!("../fixtures/luajit/strict-weak-string/weak-v.lua");
const ROOTED_DELETE_WITNESS: &str =
    include_str!("../fixtures/luajit/strict-weak-lookup-rooted-delete/child-lookup-delete.lua");
const FIXED_MODULE_ENTRY: &str =
    include_str!("../fixtures/luajit/strict-fixed-module/after-negative-write-and-collect.lua");
const FIXED_MODULE_TEXT: &str = include_str!("../fixtures/luajit/strict-fixed-module/module.lua");
const FIXED_MODULE_NIL_TEXT: &str =
    include_str!("../fixtures/luajit/strict-fixed-module/module-collect-nil.lua");

const FIXED_MODULE_NAME: &[u8] = b"pd_fixed_bundle_fixture";

/// The refusal stays the ordinary shape/plan error at the plan phase; no new
/// diagnostic and no dedicated migration branch is introduced for `_ENV`.
fn assert_environment_refused(source: &str) {
    let error = plan_error(source);
    assert_eq!(error.phase, Phase::Plan, "{error}\n{source}");
    assert!(
        matches!(
            error.kind,
            PlanErrorKind::UnsupportedExpression { .. }
                | PlanErrorKind::UnsupportedStatement { .. }
                | PlanErrorKind::UnsupportedTarget { .. }
                | PlanErrorKind::UnsupportedCall { .. }
                | PlanErrorKind::ShadowedBuiltin { .. }
        ),
        "{error}\n{source}"
    );
    assert!(
        plan::seal_source(source, &catalog()).is_err(),
        "the sealed entry admitted a visible `_ENV`:\n{source}"
    );
}

#[test]
fn table_length_witness_rejects_every_environment_role() {
    assert!(
        plan::seal_source(TABLE_LENGTH_WITNESS, &catalog()).is_ok(),
        "approved positive no longer seals"
    );
    let variants = [
        TABLE_LENGTH_WITNESS
            .replace("local m = {}", "local _ENV = {}")
            .replace("m.__len = length", "_ENV.__len = length")
            .replace("setmetatable(t, m)", "setmetatable(t, _ENV)"),
        TABLE_LENGTH_WITNESS
            .replace("local t = {7, 11}", "local _ENV = {7, 11}")
            .replace("setmetatable(t, m)", "setmetatable(_ENV, m)")
            .replace("return #t", "return #_ENV"),
        TABLE_LENGTH_WITNESS
            .replace("length(first, second)", "length(_ENV, second)")
            .replace("return first[1]", "return _ENV[1]"),
        TABLE_LENGTH_WITNESS
            .replace("length(first, second)", "length(first, _ENV)")
            .replace("second[2]", "_ENV[2]"),
        TABLE_LENGTH_WITNESS
            .replace("local function length(", "local function _ENV(")
            .replace("m.__len = length", "m.__len = _ENV"),
    ];
    for source in variants {
        assert_environment_refused(&source);
    }
}

#[test]
fn local_length_after_collect_rejects_the_visible_environment_at_both_calls() {
    assert!(
        plan::seal_source(LOCAL_LENGTH_WITNESS, &catalog()).is_ok(),
        "approved positive no longer seals"
    );
    let attach_covered = LOCAL_LENGTH_WITNESS
        .replace("local m = {}", "local _ENV = {}")
        .replace("setmetatable(t, m)", "setmetatable(t, _ENV)");
    let collect_covered = LOCAL_LENGTH_WITNESS.replace(
        "collectgarbage('collect')",
        "local _ENV = {}\ncollectgarbage('collect')",
    );
    for source in [attach_covered, collect_covered] {
        assert_environment_refused(&source);
    }
}

#[test]
fn local_length_after_collect_rederives_the_environment_at_seal() {
    // The two units differ only in the declared name: both spell four bytes,
    // so every planned span and node kind still reconciles and only the seal's
    // own environment proof can refuse the forged draft.
    let clean = "local t = {7, 11}\nlocal mtmt = {}\nsetmetatable(t, mtmt)\ncollectgarbage('collect')\nlocal n = #t\nlocal result = n + 40\nreturn result";
    let changed = clean.replace("mtmt", "_ENV");
    let clean_unit = analyzed(clean);
    let changed_unit = analyzed(&changed);
    let catalog = catalog();
    let draft = plan::plan(&clean_unit, &catalog, profile()).expect("clean draft");
    plan::validate_plan(&clean_unit, &catalog, profile(), draft).expect("clean draft seals");
    let draft = plan::plan(&clean_unit, &catalog, profile()).expect("clean draft again");
    let forged = plan::retarget_terminal_decimal_draft(draft, &changed_unit);
    let error = plan::validate_number_reads(&forged)
        .expect_err("the seal re-derives the visible environment");
    assert_eq!(error.phase, Phase::Validate, "{error}");
    assert!(
        matches!(error.kind, PlanErrorKind::UnsupportedExpression { .. }),
        "{error}"
    );
}

#[test]
fn weak_string_source_read_rejects_every_visible_environment_role() {
    assert!(
        plan::seal_source(WEAK_STRING_WITNESS, &catalog()).is_ok(),
        "approved positive no longer seals"
    );
    let variants = [
        WEAK_STRING_WITNESS
            .replace("local mode = {}", "local _ENV = {}")
            .replace("mode.__mode", "_ENV.__mode")
            .replace("setmetatable(watch, mode)", "setmetatable(watch, _ENV)"),
        WEAK_STRING_WITNESS
            .replace("local watch = {}", "local _ENV = {}")
            .replace("watch[1] = value", "_ENV[1] = value")
            .replace("setmetatable(watch, mode)", "setmetatable(_ENV, mode)")
            .replace("rawget(watch, 1)", "rawget(_ENV, 1)"),
        WEAK_STRING_WITNESS
            .replace("local seen = rawget", "local _ENV = rawget")
            .replace("return seen", "return _ENV"),
    ];
    for source in variants {
        assert_environment_refused(&source);
    }
}

#[test]
fn weak_string_source_read_rederives_the_environment_at_seal() {
    let changed = WEAK_STRING_WITNESS
        .replace("local mode = {}", "local _ENV = {}")
        .replace("mode.__mode", "_ENV.__mode")
        .replace("setmetatable(watch, mode)", "setmetatable(watch, _ENV)");
    let clean_unit = analyzed(WEAK_STRING_WITNESS);
    let changed_unit = analyzed(&changed);
    let catalog = catalog();
    let draft = plan::plan(&clean_unit, &catalog, profile()).expect("clean draft");
    plan::validate_plan(&clean_unit, &catalog, profile(), draft).expect("clean draft seals");
    let draft = plan::plan(&clean_unit, &catalog, profile()).expect("clean draft again");
    let forged = plan::retarget_terminal_decimal_draft(draft, &changed_unit);
    let error = plan::validate_number_reads(&forged)
        .expect_err("the seal re-derives the visible environment");
    assert_eq!(error.phase, Phase::Validate, "{error}");
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedCall {
            shape: "the read table may have had a metatable set"
        },
        "{error}"
    );
}

#[test]
fn rooted_lookup_delete_rejects_every_visible_environment_role() {
    assert!(
        plan::seal_source(ROOTED_DELETE_WITNESS, &catalog()).is_ok(),
        "approved positive no longer seals"
    );
    let variants = [
        ROOTED_DELETE_WITNESS
            .replace("local mt = {}", "local _ENV = {}")
            .replace("mt.__mode", "_ENV.__mode")
            .replace("setmetatable(watch, mt)", "setmetatable(watch, _ENV)")
            .replace(
                "setmetatable(child_watch, mt)",
                "setmetatable(child_watch, _ENV)",
            ),
        ROOTED_DELETE_WITNESS
            .replace("local watch = {}", "local _ENV = {}")
            .replace("setmetatable(watch, mt)", "setmetatable(_ENV, mt)")
            .replace("watch[1] = target", "_ENV[1] = target")
            .replace("rawget(watch, 1)", "rawget(_ENV, 1)"),
        ROOTED_DELETE_WITNESS
            .replace("local target = {}", "local _ENV = {}")
            .replace("watch[1] = target", "watch[1] = _ENV")
            .replace("target.back = child", "_ENV.back = child")
            .replace("target.back = nil", "_ENV.back = nil"),
    ];
    for source in variants {
        assert_environment_refused(&source);
    }
}

#[test]
fn fixed_module_entry_rejects_a_visible_environment_before_the_second_request() {
    plan::fixed_module::validate_entry(FIXED_MODULE_ENTRY, FIXED_MODULE_NAME)
        .expect("approved positive no longer validates");
    let shadowed = "local _ENV = require('pd_fixed_bundle_fixture')\n_ENV[1] = -7.0\nlocal b = require('pd_fixed_bundle_fixture')\nreturn b[1]";
    let refusal = plan::fixed_module::validate_entry(shadowed, FIXED_MODULE_NAME)
        .expect_err("the second request reads the visible environment");
    assert_eq!(refusal.phase, "Plan", "{refusal:?}");
    assert_eq!(
        refusal.message, "expected direct unshadowed literal require",
        "{refusal:?}"
    );
    assert_eq!(
        plan::fixed_module::seal_bundle(shadowed, FIXED_MODULE_NAME, FIXED_MODULE_TEXT)
            .err()
            .map(|refusal| refusal.message),
        Some("expected direct unshadowed literal require")
    );
}

#[test]
fn fixed_module_child_rejects_a_visible_environment_for_every_collect_spelling() {
    let default_collect = "local t = {41}\ncollectgarbage()\nreturn t";
    for module in [FIXED_MODULE_TEXT, FIXED_MODULE_NIL_TEXT, default_collect] {
        plan::fixed_module::seal_bundle(FIXED_MODULE_ENTRY, FIXED_MODULE_NAME, module)
            .unwrap_or_else(|refusal| panic!("approved positive no longer seals: {refusal:?}"));
        let shadowed = module
            .replace("local t = {41}", "local _ENV = {41}")
            .replace("return t", "return _ENV");
        let refusal =
            plan::fixed_module::seal_bundle(FIXED_MODULE_ENTRY, FIXED_MODULE_NAME, &shadowed)
                .expect_err("the module collection reads the visible environment");
        assert_eq!(refusal.phase, "Plan", "{refusal:?}\n{shadowed}");
        assert_eq!(
            refusal.message, "expected direct unshadowed full collection",
            "{refusal:?}\n{shadowed}"
        );
    }
}

#[test]
fn fixed_module_entry_ignores_an_environment_outside_its_lexical_role() {
    // A block request named `_ENV` expires with its block, before the second
    // request and the collection.
    let block_scoped = "do\n  local _ENV = require('pd_fixed_bundle_fixture')\n  _ENV[1] = 5\nend\ncollectgarbage('collect')\nlocal b = require('pd_fixed_bundle_fixture')\nreturn b[1]";
    plan::fixed_module::validate_entry(block_scoped, FIXED_MODULE_NAME)
        .expect("a block-scoped `_ENV` is out of view at the later calls");
    // The second request is itself named `_ENV`; its own initializer and every
    // earlier call precede the binding's visibility.
    let own_initializer = "do\n  local a = require('pd_fixed_bundle_fixture')\n  a[1] = 5\nend\ncollectgarbage('collect')\nlocal _ENV = require('pd_fixed_bundle_fixture')\nreturn _ENV[1]";
    plan::fixed_module::validate_entry(own_initializer, FIXED_MODULE_NAME)
        .expect("an initializer is read before its binding becomes visible");
}

/// The shared environment predicate is the one proof every source plan and
/// every seal re-derivation calls, including the fixed-module grammar that
/// never builds a `Unit`. Exercise it directly on resolver metadata: the
/// interval is half open, only the declaring function counts, and only the
/// exact `_ENV` spelling blocks the builtin.
#[test]
fn implicit_environment_guard_uses_the_declaring_function_and_half_open_range() {
    use resolve::{Binding, BindingKind};

    fn binding(name: &[u8], function_id: u32, visible_from: u32, visible_to: u32) -> Binding {
        Binding {
            name: name.to_vec(),
            span: ast::Span {
                start: visible_from,
                end: visible_from,
            },
            kind: BindingKind::Local,
            scope_id: 0,
            function_id,
            visible_from,
            visible_to,
            const_binding: false,
        }
    }
    fn resolution(bindings: Vec<Binding>) -> resolve::Resolution {
        resolve::Resolution {
            bindings,
            labels: Vec::new(),
            gotos: Vec::new(),
            imports: Vec::new(),
            uses: Vec::new(),
            errors: Vec::new(),
            limits: Vec::new(),
        }
    }
    fn callee(start: u32) -> ast::Span {
        ast::Span {
            start,
            end: start + 1,
        }
    }

    // `visible_from` is included and `visible_to` is excluded.
    let root = resolution(vec![binding(b"_ENV", 0, 10, 20)]);
    assert!(plan::has_no_visible_env(&root, callee(9), 0));
    assert!(!plan::has_no_visible_env(&root, callee(10), 0));
    assert!(!plan::has_no_visible_env(&root, callee(19), 0));
    assert!(plan::has_no_visible_env(&root, callee(20), 0));

    // A declaration in another function is not this callee's environment; this
    // is why the root-only proof must never be applied to a child callee.
    let child = resolution(vec![binding(b"_ENV", 1, 10, 20)]);
    assert!(plan::has_no_visible_env(&child, callee(15), 0));
    assert!(!plan::has_no_visible_env(&child, callee(15), 1));

    // Only the exact environment spelling blocks the builtin proof.
    let other = resolution(vec![binding(b"env", 0, 10, 20)]);
    assert!(plan::has_no_visible_env(&other, callee(15), 0));

    let empty = resolution(Vec::new());
    assert!(plan::has_no_visible_env(&empty, callee(0), 0));
}

/// The terminal length proof may detach a metatable with `setmetatable(t, nil)`.
/// The detaching call is the same free builtin match, so a visible `_ENV`
/// covering the attachment must also refuse the proof instead of assuming the
/// detach happened.
#[test]
fn terminal_length_after_detach_rejects_a_visible_environment() {
    let clean =
        "local t = {1, 2, 3}\nlocal mt = {}\nsetmetatable(t, mt)\nsetmetatable(t, nil)\nreturn #t";
    assert!(
        plan::seal_source(clean, &catalog()).is_ok(),
        "approved detach positive no longer seals"
    );
    let shadowed = clean
        .replace("local mt = {}", "local _ENV = {}")
        .replace("setmetatable(t, mt)", "setmetatable(t, _ENV)");
    assert_environment_refused(&shadowed);
}

// ---------------------------------------------------------------------------
// The generic `rawget(a, b)` string read shares the same builtin proof.
//
// `number_read::check_rawget` admits a local initializer whose origin and
// decision are `LocalInitializer` and `RawGetObject`, and its table facts say
// nothing about which function the free `rawget` name reads. A visible lexical
// `_ENV` at the callee removes that proof, so the ordinary plan refusal must
// stay for this route too, in the planner and in the seal re-derivation.
// ---------------------------------------------------------------------------

const RAWGET_ENV_WITNESS: &str =
    "local ownr = {}\nlocal kk = {}\nownr[kk] = 'left'\nlocal text = rawget(ownr, kk)\nreturn text";

const RAWGET_ENV_SHAPE: &str =
    "a rawget string read requires the implicit root environment at the call";
