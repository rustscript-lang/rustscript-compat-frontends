// Acceptance for production strict Lua planning and execution.
// Included into the spike module root so exact selectors stay
// `lua_plan_ir_spike::<test_name>`.

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, OnceLock};

use pd_vm_compat_frontends::{
    LuaCollection, install_lua_runtime, register_lua_hosts, strict_lua_compile_options,
};
use vm::{
    CompiledProgram, HostApiCatalog, HostFunctionRegistry, SourceFlavor, Value, Vm, VmStatus,
    VmYieldReason,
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

#[test]
fn strict_gc_numeric_string_draft_is_validated_against_source() {
    // Escapes make the token text differ from the decoded AST bytes.
    let source = "do\n collectgarbage('setpause', '\\x31\\x36')\nend\n";
    let unit = analyzed(source);
    let token = "'\\x31\\x36'";
    let start = span_of(source, token);
    let expect_span = (start, start + token.len() as u32);
    for text in ["16", "bad", "0x10"] {
        let draft = plan::plan(&unit, &catalog(), profile()).expect("numeric string plans");
        let changed = plan::corrupt_draft(draft, plan::DraftCorruption::GcDataString(text));
        let result = plan::validate_plan(&unit, &catalog(), profile(), changed);
        if text == "16" {
            result.expect("the same decoded bytes still seal");
        } else {
            let error = result.expect_err("changed literal must not seal");
            assert_eq!(error.phase, Phase::Validate);
            assert_eq!((error.span.start, error.span.end), expect_span, "{error}");
            if text == "bad" {
                assert_eq!(error.kind, PlanErrorKind::UnsupportedCall {
                    shape: "collectgarbage data requires a numeric string",
                });
            } else {
                assert!(matches!(error.kind, PlanErrorKind::ShapeMismatch { .. }), "{error}");
            }
        }
    }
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
// Compile the real file with the production strict plugin.
// ---------------------------------------------------------------------------

fn compile_fixture() -> CompiledProgram {
    vm::compile_source_file_with_options(fixture_path(), strict_lua_compile_options().unwrap())
        .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
}

/// Compile an inline source through the production strict plugin, which is the
/// only path that reaches `seal_source`.
fn compile_source(source: &str) -> vm::Program {
    vm::compile_source_with_flavor_and_options(
        source,
        SourceFlavor::Lua,
        strict_lua_compile_options().unwrap(),
    )
    .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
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
            catalogs::NEW_TABLE,
            catalogs::SET_EDGE,
            catalogs::SET_METATABLE,
            catalogs::COLLECT,
            catalogs::RAW_LEN,
            catalogs::RETURN_SCALAR,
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

    let compiled = compile_fixture();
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
    run_program(compiled.program, LuaCollection::Enabled, 1);
    run_program(disabled_program, LuaCollection::Disabled, 2);
}

mod tests {
    use super::*;
    use vm::{HostImportSchema, HostParamPassing, HostTypeSchema::Unknown};

    #[test]
    fn object_key_rawget_plan_emits_exact_schema_and_rejects_shadowed_forms() {
        const RAW_GET: &str = "lua_internal::raw_get_object";
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/luajit/strict-object-key/original.lua");
        let source = std::fs::read_to_string(&path).unwrap();
        let plan = planned(&source);
        let imports = plan.project_imports().unwrap();
        assert_eq!(
            imports
                .iter()
                .map(|import| import.name.as_str())
                .collect::<Vec<_>>(),
            [
                catalogs::NEW_TABLE,
                catalogs::SET_EDGE,
                RAW_GET,
                catalogs::RETURN_SCALAR
            ],
        );
        let expected = HostImportSchema::from_function(
            &catalog(),
            catalog().function(RAW_GET).expect("canonical rawget host"),
        );
        assert_eq!(
            expected
                .params
                .iter()
                .map(|param| (param.name.as_str(), &param.schema, param.passing))
                .collect::<Vec<_>>(),
            [
                ("owner", &Unknown, HostParamPassing::Value),
                ("key", &Unknown, HostParamPassing::Value)
            ],
        );
        assert_eq!(expected.return_type, Unknown);
        assert_eq!(imports[2].schema, expected);
        assert_eq!(imports[2].arity, 2);

        let program =
            vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
                .unwrap()
                .program;
        for (index, import) in imports.iter().enumerate() {
            assert_eq!(program.imports[index].name, import.name);
            assert_eq!(program.imports[index].arity, import.arity);
            assert_eq!(
                program.host_import_schemas()[index].as_ref(),
                Some(&import.schema)
            );
        }
        assert_eq!(program.imports.len(), imports.len());
        let mut vm = bind_program(program, LuaCollection::Enabled);
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        assert_eq!(vm.stack(), &[Value::string("original-value")]);

        use plan::DraftCorruption::{WrongObjectIndexBinding, WrongObjectLookupBindings};
        for (mutation, bad_binding, offset) in [
            (
                WrongObjectIndexBinding(2),
                2,
                source.find("[original]").unwrap() + 1,
            ),
            (
                WrongObjectLookupBindings { owner: 1, key: 0 },
                1,
                source.rfind("owner").unwrap(),
            ),
            (
                WrongObjectLookupBindings { owner: 0, key: 2 },
                2,
                source.rfind("original").unwrap(),
            ),
        ] {
            let error = corruption_error(&source, mutation);
            assert_eq!(
                error.kind,
                PlanErrorKind::ForeignBinding {
                    binding: bad_binding
                }
            );
            assert_eq!(error.span.start, offset as u32);
        }

        let prelude = "local owner = {}\nlocal key = {}\n";
        assert_refusal(
            &format!("{prelude}local rawget = {{}}\nreturn rawget(owner, key)"),
            |error| {
                assert!(
                    matches!(&error.kind, PlanErrorKind::ShadowedBuiltin { spelling, binding: 2 } if spelling == "rawget")
                );
                assert_eq!(
                    error.span.start,
                    (prelude.len() + "local rawget = {}\nreturn ".len()) as u32
                );
            },
        );
        assert_refusal(&format!("{prelude}return rawget(owner)"), |error| {
            assert_eq!(
                error.kind,
                PlanErrorKind::WrongArity {
                    expected: 2,
                    actual: 1
                }
            );
        });
        for tail in [
            "local function f(rawget) return rawget(owner, key) end",
            "local function rawget(a, b) end\nreturn rawget(owner, key)",
            "function rawget(a, b) end\nreturn rawget(owner, key)",
            "owner[global_key] = 'value'",
            "owner[next(owner)] = 'value'",
            "owner[{}] = 'value'",
            "owner[key] = {}",
            "rawget(owner, key)",
            "return rawget(owner, {})",
            "return rawget(owner, 'key')",
            "return rawget(global_owner, key)",
            "return lua_internal.raw_get_object(owner, key)",
        ] {
            assert_refusal(&format!("{prelude}{tail}"), |_| {});
        }
        let alias = include_str!("../fixtures/luajit/strict-object-key/alias-original.lua");
        assert_refusal(alias, |error| {
            assert_eq!(error.span.start, span_of(alias, "= original\n") + 2);
        });
    }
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
    // `repeat` is still refused; the one-armed `if` is a planned statement now.
    let source = "local weak = {}\nrepeat\n  weak[1] = weak\nuntil true\n";
    assert_refusal(source, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedStatement { shape: "repeat" },
            "{error}"
        );
        assert_eq!(error.span.start, span_of(source, "repeat"));
    });
}

#[test]
fn unsupported_expression_refuses_at_planned_span() {
    // The alias is the sibling refusal that stays forever: `local b = a` copies
    // a binding instead of installing a fresh value, so the next commit that
    // widens the value set must not touch this case. Arithmetic is planned now,
    // so it moved to the addition admission tests.
    let alias = "local weak = {}\nlocal a = 1\nlocal b = a\nreturn rawlen(weak)\n";
    assert_refusal(alias, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "local initializer aliases another local"
            },
            "{error}"
        );
        assert_eq!(error.span.start, span_of(alias, "a\nreturn"), "{error}");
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
    // A table-local key with a table-local value is an admitted object-key
    // store, so the refusal must come from a key the planner cannot name at
    // all: a suffixed key expression reaches `plan_index_key` and stops there.
    let source = "local weak = {}\nlocal other = {}\nweak[other.field] = weak\n";
    assert_refusal(source, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedTarget {
                shape: "non-literal index key"
            },
            "{error}"
        );
        assert_eq!(error.span.start, span_of(source, "other.field"));
    });
}

// ---------------------------------------------------------------------------
// E. The one-armed `if`: structural descent, a nested emit buffer, a real run.
// ---------------------------------------------------------------------------

/// The accepted witness. The condition is the same `next(owner) == nil` shape
/// the terminal return already admits, and the body is straight-line, so the
/// plan seals, validates, emits and runs. The empty table makes the condition
/// true; the pre-filled one makes it false, so both paths are exercised.
#[test]
fn one_armed_if_plans_seals_emits_and_runs() {
    let taken = "local t = {}\nif next(t) == nil then\n  local mode = {}\n  setmetatable(t, mode)\nend\nreturn rawlen(t)\n";
    let plan = planned(taken);
    assert_eq!(
        (plan.budget().ast_nodes, plan.budget().plan_nodes),
        (19, 19),
        "the condition and the body descend one-to-one"
    );
    assert_eq!(plan.budget().blocks, 1, "one body block");
    assert_eq!(plan.budget().instructions, 5);
    assert_eq!(plan.budget().bindings, 2);
    assert_eq!(
        plan.budget().locals,
        3,
        "two bindings plus one ignored slot"
    );
    assert_eq!(plan.budget().call_sites, 3, "next, setmetatable, rawlen");
    assert_eq!(plan.budget().host_calls, 6);
    assert_eq!(
        plan.bindings()
            .iter()
            .map(|binding| binding.name.as_str())
            .collect::<Vec<_>>(),
        ["t", "mode"],
        "the condition's table is declared before the body's scope opens"
    );

    let ir = emit::emit(&plan).expect("emit real Core IR");
    assert!(
        ir.stmts
            .iter()
            .any(|stmt| matches!(stmt, vm::Stmt::IfElse { .. })),
        "the branch must survive into the IR"
    );
    assert!(
        matches!(ir.stmts.last(), Some(vm::Stmt::Expr { .. })),
        "the return stays the chunk's terminal expression"
    );
    run_program(compile_source(taken), LuaCollection::Enabled, 0);

    // The same branch, not taken: the body must not run and the outer flow
    // must still reach its own terminal.
    let skipped = "local t = {}\nlocal held = {}\nt[1] = held\nif next(t) == nil then\n  local mode = {}\n  setmetatable(t, mode)\nend\nreturn rawlen(t)\n";
    let skipped_plan = planned(skipped);
    assert_eq!(skipped_plan.budget().blocks, 1);
    emit::emit(&skipped_plan).expect("emit the skipped-branch IR");
    run_program(compile_source(skipped), LuaCollection::Enabled, 1);
}

#[test]
fn numeric_less_than_executes_only_the_taken_body() {
    for (initial, expected) in [(0, 1.0), (3, 3.0)] {
        let source = format!("local n = {initial}\nif n < 3 then\n  n = n + 1\nend\nreturn n\n");
        assert_eq!(run_value(&source), Value::Float(expected), "{source}");
        let plan = planned(&source);
        let budget = plan.budget();
        assert_eq!((budget.ast_nodes, budget.plan_nodes), (13, 13));
        assert_eq!(budget.instructions, 4);
        assert_eq!(budget.blocks, 1);
        assert_eq!(budget.locals, 1);
        assert_eq!(budget.bindings, 1);
        assert_eq!(budget.call_sites, 0);
        assert_eq!(budget.host_calls, 1, "only ReturnScalar");

        let program = compile_source(&source);
        let instructions = decode_vmbc(&program.code);
        let [comparison] = instructions
            .windows(2)
            .filter(|pair| pair[0].1 == vm::OpCode::Clt)
            .collect::<Vec<_>>()[..] else {
            panic!("expected one comparison: {}", vm::disassemble_program(&program));
        };
        let (_, branch, operands) = &comparison[1];
        assert_eq!(*branch, vm::OpCode::Brfalse);
        let increment_ip = instructions.iter().find(|(_, op, _)| *op == vm::OpCode::Add).unwrap().0;
        assert!(jump_target(operands) > increment_ip, "{}", vm::disassemble_program(&program));
    }
}

#[test]
fn two_armed_if_charges_both_arms_to_the_static_budget() {
    let source = "local n = 0\nif n < 1 then\n n = 1\nelse\n n = 10\n n = n - 1\nend\nreturn n\n";
    let plan = planned(source);
    let budget = plan.budget();
    assert_eq!(budget.instructions, 6, "branch plus all three arm stores");
    assert_eq!(budget.blocks, 2);
    assert_eq!((budget.ast_nodes, budget.plan_nodes), (19, 19));
    assert_eq!((budget.bindings, budget.locals, budget.call_sites, budget.host_calls), (1, 1, 0, 1));
    emit::emit(&plan).expect("emitter agrees with the static instruction budget");

    let plan = planned("local n = 0\nif n < 1 then else end\nreturn n\n");
    assert_eq!(plan.budget().blocks, 2, "even an empty else is a block");
    assert_eq!(plan.budget().instructions, 3, "one branch, no arm instructions");
    assert_eq!((plan.budget().ast_nodes, plan.budget().plan_nodes), (8, 8));
}

#[test]
fn two_armed_if_emits_disjoint_native_paths_and_runs_both() {
    for (initial, expected) in [(0, 1.0), (2, 10.0)] {
        let source = format!("local n = {initial}\nif n < 1 then n = 1 else n = 10 end\nreturn n\n");
        let program = compile_source(&source);
        if initial == 0 {
            let ops = decode_vmbc(&program.code);
            let [branch] = ops.iter().filter(|(_, op, _)| *op == vm::OpCode::Brfalse).collect::<Vec<_>>()[..] else {
                panic!("expected exactly one false branch: {}", vm::disassemble_program(&program));
            };
            let [skip_else] = ops.iter().filter(|(_, op, _)| *op == vm::OpCode::Br).collect::<Vec<_>>()[..] else {
                panic!("expected exactly one jump over else: {}", vm::disassemble_program(&program));
            };
            let false_target = jump_target(&branch.2);
            let join = jump_target(&skip_else.2);
            assert!(branch.0 < skip_else.0 && skip_else.0 < false_target && false_target < join);
            let arm_loads = ops.iter()
                .filter(|(ip, op, _)| *op == vm::OpCode::Ldc && *ip > branch.0 && *ip < join)
                .map(|(ip, _, operand)| {
                    let index = u32::from_le_bytes(operand.as_slice().try_into().unwrap());
                    (*ip, &program.constants[index as usize])
                })
                .collect::<Vec<_>>();
            let [(then_ip, then_value), (else_ip, else_value)] = arm_loads.as_slice() else {
                panic!("expected exactly one literal load per arm: {arm_loads:?}");
            };
            assert_eq!(*then_value, &Value::Float(1.0));
            assert!(*then_ip < skip_else.0);
            assert_eq!(*else_value, &Value::Float(10.0));
            assert_eq!(*else_ip, false_target);
            for value in [Value::Float(1.0), Value::Float(10.0)] {
                assert_eq!(program.constants.iter().filter(|constant| **constant == value).count(), 1);
            }
        }
        let mut vm = bind_program(program, LuaCollection::Enabled);
        assert_eq!(vm.run().expect("vm run"), VmStatus::Halted);
        assert_eq!(vm.stack(), &[Value::Float(expected)]);
    }
}

#[test]
fn numeric_for_witnesses_halt_with_exact_stacks() {
    for (source, expected) in [
        ("local n = 0; for i = 1, 3 do n = n + i end; return n", 6.0),
        ("local n = 0; for i = 3, 1 do n = n + i end; return n", 0.0),
        ("local n = 0; for i = 3, 1, -1 do n = n + i end; return n", 6.0),
        ("local t = {}; for i = 1, 3 do t[i] = i end; local x = t[2]; return x", 2.0),
        ("local n = 0; for i = 1, 32, 1 do n = n + 1 end; return n", 32.0),
    ] {
        assert_eq!(run_value(source), Value::Float(expected), "{source}");
    }
}

#[test]
fn numeric_for_decodes_to_one_native_back_edge_with_static_budget() {
    use vm::OpCode::*;

    let source = "local n = 0; for i = 1, 3 do n = n + i end; return n";
    let budget = planned(source).budget();
    assert_eq!((budget.blocks, budget.bindings, budget.locals), (1, 2, 3));
    // The 128-instruction cap bounds static plan size, including one copy
    // of the body. The loop's five statements are init, for, visible index
    // copy, body assignment and step. The local and return bring it to seven.
    assert_eq!(S1A_CAPS.instructions, 128);
    assert_eq!(budget.instructions, 7);
    assert_eq!(budget.instructions - 2, 5);

    let program = compile_source(source);
    let code = decode_vmbc(&program.code);
    let test = code.iter().position(|(_, op, _)| *op == Clt).unwrap() - 2;
    let back_edges = code.iter().filter(|(ip, op, operands)| {
        matches!(op, Br | Brfalse) && jump_target(operands) < *ip
    }).collect::<Vec<_>>();
    let [back_edge] = back_edges.as_slice() else { panic!("expected one back edge") };
    assert_eq!(back_edge.1, Br);
    assert_eq!(jump_target(&back_edge.2), code[test].0);
    let back = code.iter().position(|entry| entry.0 == back_edge.0).unwrap();
    let region = &code[test..=back];
    assert_eq!(region.iter().map(|entry| entry.1).collect::<Vec<_>>(), [
        Ldc, Ldloc, Clt, Not, Brfalse,
        Ldloc, Stloc, Ldloc, Ldloc, Add, Stloc,
        Ldloc, Ldc, Add, Stloc, Br,
    ]);
    assert_eq!(jump_target(&region[4].2), code[back + 1].0);
    assert_eq!(region[1].2, region[5].2, "copy from the hidden counter");
    assert_eq!(region[1].2, region[14].2, "step updates the hidden counter");
    assert_eq!(region[6].2, region[8].2, "body uses the visible copy");
    assert_ne!(region[1].2, region[6].2);

    let calls = code.iter().filter(|(_, op, _)| *op == Call).collect::<Vec<_>>();
    let [finish] = calls.as_slice() else { panic!("expected only the terminal host call") };
    assert!(finish.0 > back_edge.0);
    assert_eq!(call_import(&finish.2), import_index(&program, "lua_internal::return_scalar"));

    // Runtime instructions, separately from the planning cap: each taken
    // iteration traverses the whole region; the last false check skips it.
    assert_eq!(region.len(), 16);
    let false_check = 5;
    assert_eq!(3 * region.len() + false_check, 53);
    assert_eq!(test + 3 * region.len() + false_check + code.len() - (back + 1), 64);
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
        let source = format!("{prefix} {edit} local n = 0; for i = 1, rawlen(t) do {body} end; return n");
        assert_eq!(run_value(&source), Value::Float(want), "{source}");
    }
    // The exact trip count also drives post-loop numeric reads, including
    // writes keyed by the visible index.
    assert_eq!(run_value("local t = {1, 2}; local dst = {}; for i = 1, rawlen(t) do dst[i] = i end; local n = dst[2]; return n"), Value::Float(2.0));
}

#[test]
fn numeric_for_exact_rawlen_is_one_call_before_the_back_edge_target() {
    use vm::OpCode::*;

    let source = "local t = {1, 2}; t[3] = 3; local n = 0; for i = 1, rawlen(t) do n = n + 1 end; return n";
    let program = compile_source(source);
    let code = decode_vmbc(&program.code);
    let raw_len = import_index(&program, "lua_internal::raw_len");
    let calls = code.iter().enumerate().filter(|(_, (_, op, operand))| {
        *op == Call && call_import(operand) == raw_len
    }).collect::<Vec<_>>();
    let [(call, (_, _, operands))] = calls.as_slice() else { panic!("expected exactly one rawlen call") };
    assert_eq!(operands[2], 1);
    let back_edges = code.iter().filter(|(ip, op, operands)| {
        matches!(op, Br | Brfalse) && jump_target(operands) < *ip
    }).collect::<Vec<_>>();
    let [back] = back_edges.as_slice() else { panic!("expected one back edge") };
    assert_eq!(back.1, Br);
    let test = code.iter().position(|(ip, _, _)| *ip == jump_target(&back.2)).unwrap();
    assert!(*call < test, "the back edge must not execute rawlen again");
    assert_eq!(code[*call + 1].1, Stloc);
    assert_eq!(code[test].1, Ldloc);
    assert_eq!(code[test].2, code[*call + 1].2, "the condition reads the saved limit");
    assert_eq!(code[test + 2].1, Clt);
}

#[test]
fn numeric_for_exact_rawlen_refusals_name_the_unproved_fact() {
    for (prefix, offending, reason) in [
        ("local t = {}; local n = 0; if n < 1 then t[1] = 1 end;", "rawlen(t)", "the next key may be present"),
        ("local t = {1, 2}; local n = 0; if n < 1 then t[1] = nil end;", "rawlen(t)", "a key below the prefix may be missing"),
        ("local t = {}; local m = {}; setmetatable(t, m); setmetatable(t, nil);", "rawlen(t)", "the table may have had a metatable set"),
        ("local t = 'abc';", "rawlen(t)", "string local"),
        ("local t = 7;", "rawlen(t)", "number local"),
        ("local original = {1}; local t = original;", "original;", "local initializer aliases another local"),
    ] {
        let source = format!("{prefix} local total = 0; for i = 1, rawlen(t) do total = total + 1 end; return total");
        let error = plan::seal_source(&source, &catalog()).unwrap_err();
        assert_eq!(error.phase, Phase::Plan);
        let start = if offending == "original;" { source.find(offending).unwrap() as u32 } else { span_of(&source, offending) };
        assert_eq!((error.span.start, error.span.end), (start, start + offending.trim_end_matches(';').len() as u32), "{error}");
        assert!(error.to_string().contains(reason), "{error}");
        if offending == "rawlen(t)" {
            assert!(error.to_string().contains("numeric for rawlen bound requires an exact length"), "{error}");
        }
    }

    let loop_stmt = "for i = -32, rawlen(t) do total = total + 1 end";
    let source = format!("local t = {{1}}; local total = 0; {loop_stmt}; return total");
    let error = plan::seal_source(&source, &catalog()).unwrap_err();
    assert_eq!(error.kind, PlanErrorKind::UnsupportedStatement { shape: "numeric for exceeds 32 trips" });
    let start = span_of(&source, loop_stmt);
    assert_eq!((error.span.start, error.span.end), (start, start + loop_stmt.len() as u32));
}

#[test]
fn numeric_for_exact_rawlen_is_reproved_at_seal() {
    // Moving the write from key 3 to key 2 makes key 2 conditionally absent.
    // The length proof must refuse at the header before the shape comparison
    // can notice that the draft's literal write key differs from source.
    let source = "local t = {1}; t[3] = 3; local n = 0; if n < 1 then t[2] = nil end; for i = 1, rawlen(t) do n = n + 1 end; return n";
    let error = corruption_error(source, plan::DraftCorruption::NumberReadMovesWriteToAnotherKey);
    assert_eq!(error.phase, Phase::Validate);
    assert_eq!(error.kind, PlanErrorKind::UnsupportedExpression {
        shape: "numeric for rawlen bound requires an exact length: a key below the prefix may be missing",
    });
    let start = span_of(source, "rawlen(t)");
    assert_eq!((error.span.start, error.span.end), (start, start + 9));
}

#[test]
fn numeric_for_binds_its_own_read_only_index() {
    let source = "local i = 20; local n = 0; for i = -1.5, 1 do n = n + i end; n = n + i; return n";
    let plan = planned(source);
    let ir = emit::emit(&plan).expect("emit numeric for");
    assert_eq!(ir.stmts.iter().filter(|stmt| matches!(stmt, vm::Stmt::For { .. })).count(), 1);
    assert_eq!(run_value(source), Value::Float(18.5));
}

#[test]
fn numeric_for_refuses_capture_at_the_index_use() {
    for (source, line, column) in [
        ("for i = 1, 2 do\n  local function f() return i end\nend", 2, 29),
        (
            "local t = {}\nfor i = 1, 2 do\n  t[1] = function() return i end\nend",
            3,
            28,
        ),
    ] {
        let start = span_of(source, "return i") + 7;
        assert_refusal(source, |error| {
            assert_eq!(error.span, ast::Span { start, end: start + 1 });
            assert_eq!((error.line, error.column), (line, column));
            assert!(matches!(
                error.kind,
                PlanErrorKind::UnsupportedExpression {
                    shape: "numeric for index cannot be captured"
                }
            ));
        });
    }
}

#[test]
fn numeric_for_refuses_unsupported_function_shapes_without_an_index_capture() {
    let source = "for i = 1, 2 do local function f(i) return i end end";
    assert_refusal(source, |error| {
        assert_eq!(error.span.start, span_of(source, "local function"));
        assert!(matches!(
            error.kind,
            PlanErrorKind::UnsupportedStatement {
                shape: "non-assignment statement in numeric for body"
            }
        ));
    });

    let source = "local t = {}; for i = 1, 2 do t[1] = function(i) return i end end";
    assert_refusal(source, |error| {
        assert_eq!(error.span.start, span_of(source, "function(i)"));
        assert!(matches!(
            error.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "value expression"
            }
        ));
    });
}

#[test]
fn numeric_for_rejects_unproved_headers_and_bodies_at_their_spans() {
    for (loop_source, offending, shape) in [
        ("for i = n, 2 do end", "n,", "numeric for bound must be a finite decimal literal in -32..=32"),
        ("for i = 1, 1e999 do end", "1e999", "numeric for bound must be a finite decimal literal in -32..=32"),
        ("for i = -33, 1 do end", "-33", "numeric for bound must be a finite decimal literal in -32..=32"),
        ("for i = 1, 2, 0 do end", "0 do", "numeric for step must be the literal 1 or -1"),
        ("for i = 1, 2, 1.0 do end", "1.0", "numeric for step must be the literal 1 or -1"),
        ("for i = 0, 32 do end", "for i", "numeric for exceeds 32 trips"),
        ("for i = 1, 2 do i = 9 end", "i = 9", "numeric for index is read-only"),
        ("for i = 1, 2 do continue end", "continue", "continue in numeric for body"),
        ("for i = 1, 2 do return n end", "return n end", "return in numeric for body"),
        ("for i = 1, 2 do local x = 1 end", "local x", "non-assignment statement in numeric for body"),
        ("for i = 1, 2 do for j = 1, 2 do end end", "for j", "nested loop in numeric for body"),
        ("do for i = 1, 2 do end end", "for i", "numeric for must be at chunk top level"),
        ("for i = 1, 2 do end; for j = 1, 2 do end", "for j", "second numeric for in chunk"),
    ] {
        let source = format!("local n = 0; {loop_source}; return n");
        assert_refusal(&source, |error| {
            assert_eq!(error.span.start, span_of(&source, offending), "{source}: {error}");
            match error.kind {
                PlanErrorKind::UnsupportedStatement { shape: actual }
                | PlanErrorKind::UnsupportedExpression { shape: actual }
                | PlanErrorKind::UnsupportedTarget { shape: actual } => assert_eq!(actual, shape, "{source}"),
                _ => panic!("{source}: {error}"),
            }
        });
    }

    // A breaking numeric-for body is a stricter subset. The failing statement
    // is named by the first layer that judges it: the AST target/condition gate
    // for table writes, returns, local declarations and non-numeric conditions,
    // and the plan class re-proof (which recurses through `do`/`if`) for reads,
    // forged values and the loop-index write rule.
    for (loop_source, offending, shape) in [
        (
            "local t = {1}; for i = 1, 2 do t[1] = i; if i < 2 then break end end",
            "t[1]",
            "table write in scalar numeric for body",
        ),
        (
            "local t = {1}; for i = 1, 2 do t.k = i; if i < 2 then break end end",
            "t.k",
            "table write in scalar numeric for body",
        ),
        (
            "local t = {1}; for i = 1, 2 do do t[1] = i end; if i < 2 then break end end",
            "t[1]",
            "table write in scalar numeric for body",
        ),
        (
            "local t = {1}; for i = 1, 2 do n = t[1]; if i < 2 then break end end",
            "t[1]",
            "table read in scalar numeric for body",
        ),
        (
            "local t = {1}; for i = 1, 2 do do n = t[1] end; if i < 2 then break end end",
            "t[1]",
            "table read in scalar numeric for body",
        ),
        (
            "for i = 1, 2 do if i < 2 then return n else break end end",
            "return n",
            "return in numeric for body",
        ),
        (
            "for i = 1, 2 do local x = 1; break end",
            "local x",
            "non-assignment statement in numeric for body",
        ),
        (
            "for i = 1, 2 do if i == 2 then break end end",
            "i == 2",
            "if condition in scalar numeric for body must be a numeric <",
        ),
        (
            "for i = 1, 2 do if i < 2 then i = 2 else break end end",
            "i = 2",
            "numeric for index is read-only",
        ),
        (
            "for i = 1, 2 do do i = 9 end; break end",
            "i = 9",
            "numeric for index is read-only",
        ),
    ] {
        let source = format!("local n = 0; {loop_source}; return n");
        assert_refusal(&source, |error| {
            assert_eq!(error.span.start, span_of(&source, offending), "{source}: {error}");
            match error.kind {
                PlanErrorKind::UnsupportedStatement { shape: actual }
                | PlanErrorKind::UnsupportedExpression { shape: actual }
                | PlanErrorKind::UnsupportedTarget { shape: actual } => assert_eq!(actual, shape, "{source}"),
                _ => panic!("{source}: {error}"),
            }
        });
    }
}

#[test]
fn mixed_loops_name_the_loop_that_already_occupies_the_quota() {
    let while_loop = "while n < 1 do n = n + 1 end";
    let for_loop = "for i = 1, 2 do end";
    for (first, second, shape) in [
        (while_loop, for_loop, "a while already occupies the chunk's one loop"),
        (for_loop, while_loop, "a numeric for already occupies the chunk's one loop"),
    ] {
        let source = format!("local n = 0; {first}; {second}; return n");
        let start = span_of(&source, second);
        assert_refusal(&source, |error| {
            assert_eq!(error.kind, PlanErrorKind::UnsupportedStatement { shape });
            assert_eq!((error.span.start, error.span.end), (start, start + second.len() as u32));
        });
    }
}

#[test]
fn bounded_loops_admit_numeric_key_userdata_stores() {
    for body in [
        "for i = 1, 2 do t[1] = u end",
        "local i = 1; while i < 3 do t[1] = u; i = i + 1 end",
    ] {
        let source = format!("local t = {{}}; local u = newproxy(false); {body}; return rawequal(t[1], u)");
        assert_eq!(run_value(&source), Value::Bool(true), "{source}");
    }
}

#[test]
fn numeric_for_userdata_writes_invalidate_a_number_proof_on_taken_trips() {
    let source = "local t = {42}; local u = newproxy(false); for i = 1, 2 do t[1] = u end; local n = t[1]; return n";
    let start = span_of(source, "t[1]; return n");
    assert_refusal(source, |error| {
        assert_eq!(error.span, ast::Span { start, end: start + 4 });
        assert!(matches!(
            error.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "this key holds a non-number at the read"
            }
        ));
    });
    let source = source.replace("i = 1, 2", "i = 2, 1");
    assert_eq!(run_value(&source), Value::Float(42.0));
}

#[test]
fn bounded_while_runs_as_a_native_loop_and_charges_static_budget() {
    let witness = "local n = 0\nwhile n < 3 do\n  n = n + 1\nend\nreturn n\n";
    let plan = planned(witness);
    let ir = emit::emit(&plan).expect("emit bounded while");
    assert_eq!(count_add_exprs(&ir.stmts), 1);
    let budget = plan.budget();
    assert_eq!(budget.source_bytes, 52);
    assert_eq!((budget.ast_nodes, budget.plan_nodes), (13, 13));
    assert_eq!((budget.blocks, budget.bindings, budget.locals), (1, 1, 1));
    assert_eq!(
        (budget.instructions, budget.call_sites, budget.host_calls),
        (4, 0, 1)
    );
    let loop_shape = plan::ast_chunk_shape(witness).unwrap();
    assert_eq!(
        loop_shape
            .iter()
            .map(|(kind, _, _)| kind.split('(').next().unwrap())
            .collect::<Vec<_>>(),
        [
            "StmtLocal",
            "ExprNumber",
            "StmtWhile",
            "ExprNumericLt",
            "ExprName",
            "ExprNumber",
            "StmtAssign",
            "TargetName",
            "ExprBinaryAdd",
            "ExprName",
            "ExprNumber",
            "BlockEnd",
            "StmtReturn",
            "ExprName"
        ],
    );
    assert_eq!(loop_shape[2], ("StmtWhile".into(), 12, 42));
    assert_eq!(loop_shape[11], ("BlockEnd".into(), 12, 42));

    for (source, expected) in [
        (witness, 3.0),
        (
            "local n = 3\nwhile n < 3 do\n  n = n + 1\nend\nreturn n\n",
            3.0,
        ),
        (
            "local n = 0\nwhile n < 32 do\n  n = n + 1\nend\nreturn n\n",
            32.0,
        ),
        (
            "local n = 32\nwhile n < 0 do\n  n = n + 1\nend\nreturn n\n",
            32.0,
        ),
    ] {
        let program = compile_source(source);
        let instructions = decode_vmbc(&program.code);
        let pos = instructions
            .iter()
            .position(|(_, op, _)| *op == vm::OpCode::Clt)
            .unwrap();
        let loop_region = &instructions[pos - 2..pos + 7];
        assert_eq!(
            loop_region.iter().map(|entry| entry.1).collect::<Vec<_>>(),
            [
                vm::OpCode::Ldloc,
                vm::OpCode::Ldc,
                vm::OpCode::Clt,
                vm::OpCode::Brfalse,
                vm::OpCode::Ldloc,
                vm::OpCode::Ldc,
                vm::OpCode::Add,
                vm::OpCode::Stloc,
                vm::OpCode::Br
            ],
            "{}",
            vm::disassemble_program(&program)
        );
        assert_eq!(
            loop_region[0].2, loop_region[4].2,
            "test and update load the same slot"
        );
        assert_eq!(
            loop_region[0].2, loop_region[7].2,
            "the update stores to that slot"
        );
        assert_eq!(jump_target(&loop_region[3].2), instructions[pos + 7].0);
        assert_eq!(jump_target(&loop_region[8].2), loop_region[0].0);
        assert_eq!(
            instructions
                .iter()
                .filter(|(_, op, _)| *op == vm::OpCode::Add)
                .count(),
            1
        );
        assert_eq!(
            instructions
                .iter()
                .filter(|(ip, op, operands)| {
                    matches!(op, vm::OpCode::Br | vm::OpCode::Brfalse)
                        && jump_target(operands) < *ip
                })
                .count(),
            1
        );
        assert_eq!(run_value(source), Value::Float(expected), "{source}");
    }
}

#[test]
fn bounded_while_seal_rejects_a_forged_nonprogressing_increment() {
    let source = "local n = 0\nwhile n < 3 do n = n + 1 end\nreturn n\n";
    let error = corruption_error(source, plan::DraftCorruption::WhileIncrementZero);
    assert_eq!(error.phase, Phase::Validate);
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedExpression {
            shape: "while increment must be counter + 1"
        },
    );
    let step = span_of(source, "1 end");
    assert_eq!((error.span.start, error.span.end), (step, step + 1));
}

#[test]
fn bounded_while_seal_refuses_a_forged_inner_loop_at_its_span() {
    let source = "local n = 0\nwhile n < 3 do n = n + 1 end\nreturn n\n";
    let error = corruption_error(source, plan::DraftCorruption::WhileNested);
    assert_eq!(error.phase, Phase::Validate);
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedStatement {
            shape: "while must be at chunk top level"
        },
    );
    let nested = span_of(source, "n = n + 1");
    assert_eq!((error.span.start, error.span.end), (nested, nested + 9));
}

#[test]
fn ignored_slot_seal_names_the_while_owner_at_the_later_discard() {
    let source = "local t = {}\nlocal n = 0\nwhile n < 3 do n = n + 1 end\nsetmetatable(t, t)\nrawlen(t)\nreturn n\n";
    assert_eq!(run_value(source), Value::Float(3.0));
    let error = corruption_error(source, plan::DraftCorruption::MoveDiscardIntoWhile);
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedStatement {
            shape: "discarded value after a while body that owns the ignored slot"
        },
        "{error}"
    );
    let later_discard = span_of(source, "rawlen(t)");
    assert_eq!((error.span.start, error.span.end), (later_discard, later_discard + 9));
}

#[test]
fn ignored_slot_while_source_names_the_while_owner_at_the_later_discard() {
    let source = "local t = {}\nlocal n = 0\nwhile n < 3 do\n  n = n + 1\n  t[n] = n\nend\nrawlen(t)\nreturn n\n";
    assert_refusal(source, |error| {
        assert_eq!(error.phase, Phase::Plan, "{error}");
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedStatement {
                shape: "discarded value after a while body that owns the ignored slot"
            },
            "{error}"
        );
        let later_discard = span_of(source, "rawlen(t)");
        assert_eq!((error.span.start, error.span.end), (later_discard, later_discard + 9));
    });
}

#[test]
fn bounded_while_index_write_runs_in_source_order() {
    let source = "local t = {}\nlocal n = 0\nwhile n < 3 do\n  n = n + 1\n  t[n] = n\nend\nreturn rawlen(t)\n";
    let plan = planned(source);
    let budget = plan.budget();
    assert_eq!((budget.ast_nodes, budget.plan_nodes), (22, 22));
    assert_eq!((budget.blocks, budget.bindings, budget.locals), (1, 2, 3));
    assert_eq!((budget.instructions, budget.call_sites, budget.host_calls), (6, 1, 4));
    let target = span_of(source, "t[n]");
    let calls = plan.calls();
    assert_eq!(calls[0].origin, plan::HostOrigin::Compiler(plan::CompilerOp::NewTable));
    assert_eq!(calls[1].origin, plan::HostOrigin::Compiler(plan::CompilerOp::SetEdge));
    assert_eq!((calls[1].span.start, calls[1].span.end), (target, target + 4));
    assert_eq!(calls[2].origin, plan::HostOrigin::Source(0));
    assert_eq!(plan.sites()[0].decision.op(), BuiltinOp::RawLen);
    assert_eq!(calls[3].origin, plan::HostOrigin::Compiler(plan::CompilerOp::ReturnScalar));

    let program = compile_source(source);
    let instructions = decode_vmbc(&program.code);
    let compare = instructions.iter().position(|(_, op, _)| *op == vm::OpCode::Clt).unwrap();
    let (_, branch, operands) = &instructions[compare + 1];
    assert_eq!(*branch, vm::OpCode::Brfalse);
    let exit = jump_target(operands);
    let edge_import = import_index(&program, "lua_internal::set_edge");
    let edges = instructions.iter().filter(|(_, op, operands)| *op == vm::OpCode::Call && call_import(operands) == edge_import).collect::<Vec<_>>();
    let [edge] = edges.as_slice() else { panic!("expected one edge call: {edges:?}") };
    let back_edges = instructions.iter().filter(|(ip, op, operands)| matches!(op, vm::OpCode::Br | vm::OpCode::Brfalse) && jump_target(operands) < *ip).collect::<Vec<_>>();
    let [back] = back_edges.as_slice() else { panic!("expected one back edge: {back_edges:?}") };
    assert_eq!(back.1, vm::OpCode::Br);
    assert_eq!(jump_target(&back.2), instructions[compare - 2].0);
    assert!(instructions[compare + 1].0 < edge.0 && edge.0 < back.0 && back.0 < exit);

    assert_eq!(run_value(source), Value::Float(3.0));
    let zero = source.replace("local n = 0", "local n = 3");
    assert_eq!(run_value(&zero), Value::Float(0.0));
    let swapped = source.replace("n = n + 1\n  t[n] = n", "t[n] = n\n  n = n + 1");
    assert_eq!(run_value(&swapped), Value::Float(2.0));
    assert_eq!(run_value(&swapped.replace("rawlen(t)", "n")), Value::Float(3.0));
}

#[test]
fn numeric_list_constructor_emits_ordered_numeric_writes() {
    let declaration = "local t = {1, 2, 3}";
    let plan = planned(declaration);
    let budget = plan.budget();
    assert_eq!((budget.blocks, budget.bindings, budget.locals), (1, 1, 1));
    assert_eq!((budget.ast_nodes, budget.plan_nodes), (8, 8));
    assert_eq!((budget.instructions, budget.call_sites, budget.host_calls), (5, 0, 4));
    let [alloc, writes @ ..] = plan.calls() else { panic!("missing allocation") };
    assert_eq!(alloc.origin, plan::HostOrigin::Compiler(plan::CompilerOp::NewTable));
    for (write, item) in writes.iter().zip(["1", "2", "3"]) {
        assert_eq!(write.origin, plan::HostOrigin::Compiler(plan::CompilerOp::SetEdge));
        let start = span_of(declaration, item);
        assert_eq!((write.span.start, write.span.end), (start, start + 1));
    }
    let source = format!("{declaration}\nreturn rawlen(t)");
    let program = compile_source(&source);
    assert_eq!(program.imports.iter().map(|import| import.name.as_str()).collect::<Vec<_>>(),
        [catalogs::NEW_TABLE, catalogs::SET_EDGE, catalogs::RAW_LEN, catalogs::RETURN_SCALAR]);
    let instructions = decode_vmbc(&program.code);
    let calls = instructions.iter().filter(|(_, op, _)| *op == vm::OpCode::Call)
        .map(|(_, _, args)| (call_import(args), args[2])).collect::<Vec<_>>();
    assert_eq!(calls, [(0, 0), (1, 3), (1, 3), (1, 3), (2, 1), (3, 1)]);
    let mut vm = bind_program(program, LuaCollection::Enabled);
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Float(3.0)]);
}

#[test]
fn numeric_list_constructor_refuses_unsupported_fields_and_positions() {
    for (source, refused) in [
        ("local t = {1, field = 2}", "field = 2"),
        ("local t = {1, [2] = 3}", "2] = 3"),
        ("local t = {1, 'two'}", "'two'"),
        ("local t = {1, {2}}", "{2}"),
        ("local t = {1, f()}", "f()"),
        ("local n = 2\nlocal t = {1, n}", "n"),
        ("local t = {1, 1 + 1}", "1 + 1"),
        ("local t = {1, 1e999}", "1e999"),
        ("local t = {1, 0x2}", "0x2"),
        ("local t = {1,}", ","),
        ("local t = {1;}", ";"),
        ("local t = {}\nt.field = {1, 2}", "{1, 2}"),
        ("return {1, 2}", "{1, 2}"),
        ("return rawlen({1, 2})", "{1, 2}"),
    ] {
        let error = plan_error(source);
        let start = u32::try_from(source.rfind(refused).unwrap()).unwrap();
        let end = start + u32::try_from(refused.len()).unwrap();
        assert_eq!(error.phase, Phase::Plan, "{source}: {error}");
        assert_eq!((error.span.start, error.span.end), (start, end), "{source}: {error}");
    }
    let hole = "local t = {1,,2}";
    let error = plan::analyze(hole).expect_err("hole must fail parsing");
    assert_eq!(error.phase, Phase::Analyze);
    assert_eq!(error.span.start, span_of(hole, ",,") + 1);
}

#[test]
fn numeric_table_read_binds_a_number() {
    let source = "local t = {}\nt[1] = 6\nlocal n = t[1.0]\nn = t[1]\nreturn n\n";
    assert_eq!(run_value(source), Value::Float(6.0));
}

#[test]
fn numeric_list_seeds_exact_numeric_read_keys() {
    let source = "local t = {1, 2, 3}; local x = t[2]; return x";
    let program = compile_source(source);
    let imports = program
        .imports
        .iter()
        .map(|import| import.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        imports,
        [
            catalogs::NEW_TABLE,
            catalogs::SET_EDGE,
            NUMBER_READ_HOST,
            catalogs::RETURN_SCALAR
        ]
    );
    let instructions = decode_vmbc(&program.code);
    let calls = instructions
        .iter()
        .filter(|(_, op, _)| *op == vm::OpCode::Call)
        .map(|(_, _, args)| (call_import(args), args[2]))
        .collect::<Vec<_>>();
    assert_eq!(calls, [(0, 0), (1, 3), (1, 3), (1, 3), (2, 2), (3, 1)]);
    let mut vm = bind_program(program, LuaCollection::Enabled);
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Float(2.0)]);
    assert_eq!(
        run_value(&source.replace("t[2]", "t[1]")),
        Value::Float(1.0)
    );
    assert_eq!(
        run_value(&source.replace("t[2]", "t[3]")),
        Value::Float(3.0)
    );

    let missing = source.replace("t[2]", "t[4]");
    let error = plan_error(&missing);
    let start = span_of(&missing, "t[4]");
    assert_eq!((error.span.start, error.span.end), (start, start + 4));
    assert_eq!(error.phase, Phase::Plan);
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedExpression {
            shape: "this key is missing at the read"
        }
    );
}

#[test]
fn numeric_list_constructor_read_respects_later_writes() {
    let source = "local t = {1, 2, 3}\nt[2] = 8.5\nlocal x = t[2.0]\nreturn x";
    assert_eq!(run_value(source), Value::Float(8.5));
    for (write, shape) in [
        ("nil", "this key is missing at the read"),
        ("'x'", "this key holds a non-number at the read"),
    ] {
        let source = source.replace("8.5", write);
        let error = plan_error(&source);
        let start = span_of(&source, "t[2.0]");
        assert_eq!((error.span.start, error.span.end), (start, start + 6));
        assert_eq!(error.phase, Phase::Plan);
        assert_eq!(error.kind, PlanErrorKind::UnsupportedExpression { shape });
    }
}

#[test]
fn numeric_list_preserves_object_key_hold_summary() {
    let source = "local t = {1, 2, 3}\nlocal key = {4}\nreturn rawget(t, key)";
    assert_eq!(run_value(source), Value::Null);
    let prefix = "local t = {1, 2, 3}\nlocal key = {}\nlocal value = {4}\nt[key] = value\n";
    let live = format!("{prefix}return rawget(t, key)");
    let unit = analyzed(&live);
    let draft = plan::plan(&unit, &catalog(), profile()).unwrap();
    let error = plan::validate_plan(&unit, &catalog(), profile(), draft).unwrap_err();
    assert_eq!(error.phase, Phase::Validate);
    assert_eq!(error.span.start, span_of(&live, "rawget(t, key)"));
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedCall {
            shape: "rawget key may hold a table value",
        }
    );
    let overwritten = format!("{prefix}t[key] = 'visible'\nreturn rawget(t, key)");
    assert_eq!(
        run_value(&overwritten),
        Value::String(Arc::new("visible".into()))
    );
}

const NUMBER_READ_ARITHMETIC: &str = include_str!("../fixtures/luajit/strict-number-read/arithmetic.lua");
const NUMBER_READ_FORWARDING: &str = include_str!("../fixtures/luajit/strict-number-read/anti-forwarding.lua");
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
    let source = "local t = table.pack(11, 22, 33); t.n = 1; local a, b, c = table.unpack(t); return c";
    assert_eq!(run_value(source), Value::Float(33.0));
    let catalog = catalog();
    let sealed = plan::seal_source(source, &catalog).unwrap();
    let [.., plan::PlanStmt::UnpackLocals {
        operands,
        positions: plan::unpack::Fixed::Triple(positions),
        ..
    }, plan::PlanStmt::Return { .. }] = sealed.chunk().stmts.as_slice() else {
        panic!("expected a three-position unpack statement");
    };
    assert_eq!(operands.receiver.1, 0);
    assert!(matches!(positions.map(|(_, result)| result), [
        plan::unpack::ResultPlan::Number { key: 1, .. },
        plan::unpack::ResultPlan::Number { key: 2, .. },
        plan::unpack::ResultPlan::Number { key: 3, .. },
    ]));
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
        ("table.pack(11, nil, 33); t[2] = 22", "t, nil, nil", "c", 33.0),
        ("table.pack(11, 22, 33); t.n = 1", "t, nil", "c", 33.0),
        ("table.pack(11, 22); t[0] = 7", "t", "b", 22.0),
        ("table.pack(11, 22); t[0] = 7", "t, 0, nil", "a", 7.0),
        ("table.pack(11); t[0] = 7", "t, 0, 0", "a", 7.0),
        ("table.pack(11); t[2147483647] = 77", "t, 2147483647, 2147483647", "a", 77.0),
    ] {
        let source = format!(
            "local t = {prefix}; local a, b, c = table.unpack({args}); return {result}"
        );
        assert_eq!(run_value(&source), Value::Float(expected), "{source}");
    }
    for (prefix, args, result, length) in [
        ("table.pack(11, 22, 33); t[3] = nil", "t, nil", "c", 0.0),
        ("table.pack(11); t[1] = nil", "t, nil, nil", "a", 0.0),
        ("table.pack(11, nil, 33)", "t, nil, 3", "b", 0.0),
        ("table.pack(11, 0, 33)", "t, nil, 3", "b", 1.0),
        ("table.pack(11); t[2147483647] = 77", "t, 2147483647, 2147483647", "c", 0.0),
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
        let source = format!(
            "local t = {init}; t.n = 1; local a, b = table.unpack(t, 2, 3); return b"
        );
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
fn unpack_packed_adjusts_holes_empty_intervals_and_maximum_key() {
    for (args, range, names, observed, expected, reads) in [
        ("11, nil, 33", "2, 2", "a", "a", 0.0, false),
        ("11, 0, 33", "2, 2", "a", "a", 1.0, true),
        ("11", "2, 1", "a", "a", 0.0, false),
        ("11", "2147483647, 2147483647", "a, b, c", "c", 0.0, false),
    ] {
        let source = format!(
            "local t = table.pack({args}); local {names} = table.unpack(t, {range}); local m = {{7}}; m[1] = {observed}; return rawlen(m)"
        );
        assert_eq!(run_value(&source), Value::Float(expected), "{source}");
        let program = compile_source(&source);
        assert_eq!(program.imports.iter().any(|i| i.name == NUMBER_READ_HOST), reads);
        assert!(!program.constants.contains(&Value::Float(2147483647.0)));
    }
    let at_cap = "local t = table.pack(11); local a = table.unpack(t, 1, 32); return a";
    assert_eq!(run_value(at_cap), Value::Float(11.0));
    let above_cap = "local t = table.pack(11); local a = table.unpack(t, 1, 33); return 0";
    assert_unpack_refusal(above_cap, "table.unpack(t, 1, 33)", "table.unpack range width exceeds 32");
}

#[test]
fn unpack_packed_checks_explicit_bounds_before_receiver_state() {
    let receiver = "table.unpack requires an ordinary table local in the same block";
    let meta = "table.unpack receiver may have had a metatable set";
    for prefix in ["", "local m = {}; setmetatable(t, m);"] {
        for args in [
            "t, false", "t, 1.5, 2", "t, 1, 2147483648", "t, nil, false",
            "t, nil, nil, nil", "t, 0x1, 2", "t, 1 + 0, 2", "t, -1, 2",
        ] {
            let source = format!("local t = table.pack(11); {prefix} local a = table.unpack({args}); return 0");
            assert_unpack_refusal(&source, "t", receiver);
        }
    }
    for prefix in ["setmetatable(t, m);", "setmetatable(t, m); setmetatable(t, nil);"] {
        for args in ["t", "t, nil, nil", "t, nil, 33", "t, 1, 33"] {
            let source = format!("local t = table.pack(11, nil, 33); local m = {{}}; {prefix} local a = table.unpack({args}); return 0");
            assert_unpack_refusal(&source, "t", meta);
        }
    }
    let source = "local t = table.pack(11); local table = {}; local a = table.unpack(t, 1, 1); return 0";
    assert_unpack_refusal(source, "table", "table.unpack requires an unshadowed table namespace");
    let source = "local t = table.pack(11); local t = 2; local a = table.unpack(t, 1, 1); return 0";
    assert_unpack_refusal(source, "t", receiver);
    let source = "local t = table.pack(11); local a, b, c, d, e = table.unpack(t, 1, 1); return 0";
    let err = seal_refusal(source);
    let declaration = "local a, b, c, d, e = table.unpack(t, 1, 1)";
    let start = span_of(source, declaration);
    assert_eq!(err.phase, Phase::Plan);
    assert_eq!((err.span.start, err.span.end), (start, start + declaration.len() as u32));
    assert_eq!(err.kind, PlanErrorKind::UnsupportedStatement { shape: "local declaration width" });
}

#[test]
fn unpack_packed_keeps_alias_rebinding_and_other_call_routes_closed() {
    let call = "table.unpack(t, 1, 1)";
    for (tail, offending, kind) in [
        ("local alias = t; local a = table.unpack(alias, 1, 1); return 0", "t; local a", PlanErrorKind::UnsupportedExpression { shape: "local initializer aliases another local" }),
        ("t = {}; local a = table.unpack(t, 1, 1); return 0", "t = {}", PlanErrorKind::UnsupportedTarget { shape: "table local is not a number assignment target" }),
        ("do local a = table.unpack(t, 1, 1) end; return 0", call, PlanErrorKind::UnsupportedExpression { shape: "table.unpack requires a direct top-level local initializer in an ordinary chunk" }),
        ("return table.unpack(t, 1, 1)", call, PlanErrorKind::UnsupportedCall { shape: "method or complex call chain" }),
        ("local a = 1; a = table.unpack(t, 1, 1); return a", call, PlanErrorKind::UnsupportedExpression { shape: "number local assignment value must be a decimal number literal, not a compound expression" }),
        ("local a = (table.unpack(t, 1, 1)); return 0", "(table.unpack(t, 1, 1))", PlanErrorKind::UnsupportedExpression { shape: "non-table local initializer" }),
    ] {
        let source = format!("local t = table.pack(11); {tail}");
        let start = span_of(&source, offending);
        let len = if offending.starts_with("t") && offending != call { 1 } else { offending.len() as u32 };
        let err = seal_refusal(&source);
        assert_eq!(err.phase, Phase::Plan, "{source}: {err}");
        assert_eq!((err.span.start, err.span.end), (start, start + len), "{source}");
        assert_eq!(err.kind, kind, "{source}");
    }
}

#[test]
fn unpack_packed_uses_existing_numeric_write_guard() {
    let prefix = "local t = table.pack(11); t['1'] = 7;";
    let source = format!("{prefix} local a = table.unpack(t, 1, 1); return a");
    assert_unpack_refusal(&source, "'1'", "numeric-looking string write key is not admitted with numeric table reads");
    let source = format!("{prefix} local a = table.unpack(t, 2, 2); local m = {{7}}; m[1] = a; return rawlen(m)");
    assert_eq!(run_value(&source), Value::Float(0.0));
}

#[test]
fn unpack_revalidates_packed_and_constructor_origin_independently() {
    let catalog = catalog();
    for names in ["a", "a, b", "a, b, c"] {
        let ordinary = format!("local t = {{11, 22}}; local {names} = table.unpack(t, 3, 3); return 0");
        let packed = format!("local t = table.pack(11, 22); local {names} = table.unpack(t, 3, 3); return 0");
        let ordinary_unit = analyzed(&ordinary);
        let packed_unit = analyzed(&packed);
        let ordinary_draft = || plan::plan(&ordinary_unit, &catalog, profile()).unwrap();
        let packed_draft = || plan::plan(&packed_unit, &catalog, profile()).unwrap();
        plan::validate_number_reads(&ordinary_draft()).unwrap();
        plan::validate_number_reads(&packed_draft()).unwrap();
        for (source, draft) in [
            (&ordinary, plan::swap_unpack_producer_for_test(ordinary_draft(), &packed_draft())),
            (&packed, plan::swap_unpack_producer_for_test(packed_draft(), &ordinary_draft())),
        ] {
            let err = plan::validate_number_reads(&draft).unwrap_err();
            let start = span_of(source, "table.unpack(") + "table.unpack(".len() as u32;
            assert_eq!(err.phase, Phase::Validate);
            assert_eq!((err.span.start, err.span.end), (start, start + 1));
            assert_eq!(err.kind, PlanErrorKind::UnsupportedExpression { shape: "table.unpack requires an ordinary table local in the same block" });
        }
    }
}

#[test]
fn unpack_packed_revalidates_zero_read_proof() {
    let call = "table.unpack(t, 2, 2)";
    let source = format!("local t = table.pack(11, nil); t[2] = nil; local a, b, c = {call}; return 0");
    let catalog = catalog();
    let unit = analyzed(&source);
    let draft = plan::plan(&unit, &catalog, profile()).unwrap();
    plan::validate_number_reads(&draft).unwrap();
    assert!(!compile_source(&source).imports.iter().any(|i| i.name == NUMBER_READ_HOST));
    let forged = plan::mutate_unpack_triple_for_test(draft, plan::UnpackTripleMutation::PopulateMissingKey);
    let err = plan::validate_number_reads(&forged).unwrap_err();
    let start = span_of(&source, call);
    assert_eq!(err.phase, Phase::Validate);
    assert_eq!((err.span.start, err.span.end), (start, start + call.len() as u32));
    assert_eq!(err.kind, PlanErrorKind::UnsupportedExpression { shape: "table.unpack results disagree with the three-position proof" });
}

#[test]
fn unpack_packed_revalidates_all_nil_bounds_with_zero_reads() {
    let call = "table.unpack(t, nil, nil)";
    let source = format!("local t = table.pack(11); t[1] = nil; local a, b, c = {call}; return 0");
    let catalog = catalog();
    let unit = analyzed(&source);
    let draft = plan::plan(&unit, &catalog, profile()).unwrap();
    plan::validate_number_reads(&draft).unwrap();
    assert!(!compile_source(&source).imports.iter().any(|i| i.name == NUMBER_READ_HOST));
    let forged = plan::mutate_unpack_triple_for_test(draft, plan::UnpackTripleMutation::PopulateMissingKey);
    let err = plan::validate_number_reads(&forged).unwrap_err();
    let start = span_of(&source, call);
    assert_eq!(err.phase, Phase::Validate);
    assert_eq!((err.span.start, err.span.end), (start, start + call.len() as u32));
    assert_eq!(err.kind, PlanErrorKind::UnsupportedExpression { shape: "table.unpack results disagree with the three-position proof" });
}

#[test]
fn unpack_four_locals_reads_ordered_values_after_collection() {
    let source = "\
        local t = {99, 21, 31, 41, 51, 61}\n\
        t[5] = 71\n\
        collectgarbage('collect')\n\
        local a, b, c, t = table.unpack(t, 2, 6)\n\
        local n = a - b\n\
        n = n - c\n\
        n = n - c\n\
        n = n + t\n\
        n = n + t\n\
        n = n + t\n\
        return n\n";
    assert_eq!(run_value(source), Value::Float(121.0));
    let program = compile_source(source);
    let read = import_index(&program, NUMBER_READ_HOST);
    let ops = decode_vmbc(&program.code);
    let mut keys = Vec::new();
    for window in ops.windows(4) {
        let [
            (_, load, _),
            (_, ldc, constant),
            (_, call, args),
            (_, store, _),
        ] = window
        else {
            unreachable!();
        };
        if *call == vm::OpCode::Call && call_import(args) == read {
            assert_eq!(
                (*load, *ldc, *store),
                (vm::OpCode::Ldloc, vm::OpCode::Ldc, vm::OpCode::Stloc)
            );
            assert_eq!(args[2], 2);
            let index = u32::from_le_bytes(constant.as_slice().try_into().unwrap());
            keys.push(program.constants[index as usize].clone());
        }
    }
    assert_eq!(keys, [2.0, 3.0, 4.0, 5.0].map(Value::Float));
}

#[test]
fn unpack_four_locals_adjusts_absent_and_padded_positions() {
    for (setup, args, lengths, reads) in [
        (
            "local t = table.pack(10, nil, 30, 40, 50);",
            "t, nil, 5",
            [1, 0, 1, 1],
            3,
        ),
        ("local t = {10, 20, 30};", "t, nil, nil", [1, 1, 1, 0], 3),
        ("local t = {10, 20, 30};", "t, 1, 4", [1, 1, 1, 0], 3),
        ("local t = {10, 20, 30, 40};", "t, 4, 3", [0, 0, 0, 0], 0),
        (
            "local t = {}; t[2147483647] = 10;",
            "t, 2147483647, 2147483647",
            [1, 0, 0, 0],
            1,
        ),
    ] {
        for (position, len) in ["a", "b", "c", "d"].into_iter().zip(lengths) {
            let source = format!(
                "{setup} local a, b, c, d = table.unpack({args}); local m = {{7}}; m[1] = {position}; return rawlen(m)"
            );
            assert_eq!(run_value(&source), Value::Float(f64::from(len)), "{source}");
            let program = compile_source(&source);
            let import = program
                .imports
                .iter()
                .position(|item| item.name == NUMBER_READ_HOST);
            let actual = decode_vmbc(&program.code)
                .iter()
                .filter(|(_, op, args)| {
                    *op == vm::OpCode::Call && import == Some(call_import(args))
                })
                .count();
            assert_eq!(actual, reads, "{source}");
            assert_eq!(import.is_some(), reads != 0, "{source}");
        }
    }
}

#[test]
fn unpack_four_locals_keeps_source_guards() {
    let declaration = "local a, b, c, d = table.unpack(t)";
    for statement in [
        "local a, b, c, d, e = table.unpack(t)",
        "local a, b, c, a = table.unpack(t)",
        "local a, b, c, d = (table.unpack(t))",
        "local a, b, c, d = table['unpack'](t)",
        "local a, b, c, d = table.unpack(t), 1",
        "local a, b, c, d = 1, 2, 3, 4",
        declaration,
    ] {
        let statement_block = if statement == declaration {
            format!("do {statement} end")
        } else {
            statement.into()
        };
        let source = format!("local t = {{1, 2, 3, 4}}; {statement_block}; return 0");
        let err = seal_refusal(&source);
        let start = span_of(&source, statement);
        assert_eq!(err.phase, Phase::Plan, "{source}");
        assert_eq!(
            (err.span.start, err.span.end),
            (start, start + statement.len() as u32),
            "{source}"
        );
        assert_eq!(
            err.kind,
            PlanErrorKind::UnsupportedStatement {
                shape: "local declaration width"
            },
            "{source}"
        );
    }
    for (prefix, args, offending, shape) in [
        (
            "local t = {1, 2, 3, 4}; t[4] = 'bad';",
            "t, 1, 4",
            "table.unpack(t, 1, 4)",
            "table.unpack fourth key must be definitely numeric or absent",
        ),
        (
            "local t = {1, 2, 3, 4}; t[4] = 'bad';",
            "t, 1, 33",
            "table.unpack(t, 1, 33)",
            "table.unpack range width exceeds 32",
        ),
        (
            "local t = table.pack(1, 2, nil, 4);",
            "t",
            "t",
            "table.unpack default end requires a proven unique sequence border",
        ),
        (
            "local t = {1, 2, 3, 4}; local m = {}; setmetatable(t, m);",
            "t",
            "t",
            "table.unpack receiver may have had a metatable set",
        ),
        (
            "local t = {1, 2, 3, 4}; local table = {};",
            "t",
            "table",
            "table.unpack requires an unshadowed table namespace",
        ),
        (
            "local t = {1, 2, 3, 4}; local _ENV = {};",
            "t",
            "table",
            "table.unpack requires an unshadowed table namespace",
        ),
    ] {
        let source = format!("{prefix} local a, b, c, d = table.unpack({args}); return 0");
        assert_unpack_refusal(&source, offending, shape);
    }
    // The guard is lexical and applies only to the four-target route.
    for source in [
        "local t = {1, 2, 3, 4}; do local _ENV = {} end; local a, b, c, d = table.unpack(t); return d",
        "local t = {1, 2, 3, 4}; local a, b, c, _ENV = table.unpack(t); return _ENV",
        "local t = {4}; local _ENV = {}; local a = table.unpack(t); return a",
    ] {
        assert_eq!(run_value(source), Value::Float(4.0));
    }
}

#[test]
fn unpack_four_locals_revalidates_the_fourth_binding_key_and_read_order() {
    use plan::UnpackQuadMutation::{FourthBinding, FourthKey, SwapLastReads};
    let source = "local t = {10, 20, 30, 40}; local a, b, c, dest = table.unpack(t); return dest";
    let unit = analyzed(source);
    let catalog = catalog();
    let make_draft = || plan::plan(&unit, &catalog, profile()).unwrap();
    let sealed = plan::validate_plan(&unit, &catalog, profile(), make_draft()).unwrap();
    let budget = sealed.budget();
    assert_eq!(
        (budget.bindings, budget.locals, budget.instructions),
        (5, 9, 15)
    );
    assert_eq!((budget.call_sites, budget.host_calls), (4, 10));
    for (mutation, offending, expected) in [
        (
            FourthBinding(3),
            "dest",
            PlanErrorKind::LocalDeclarationMismatch { binding: 3 },
        ),
        (
            FourthKey(5),
            "table.unpack(t)",
            PlanErrorKind::UnsupportedExpression {
                shape: "table.unpack results disagree with the four-position proof",
            },
        ),
        (
            SwapLastReads,
            "table.unpack(t)",
            PlanErrorKind::CallOwnerMismatch { call: 8 },
        ),
    ] {
        let forged = plan::mutate_unpack_quad_for_test(make_draft(), mutation);
        let err = plan::validate_plan(&unit, &catalog, profile(), forged).unwrap_err();
        let start = span_of(source, offending);
        assert_eq!(err.phase, Phase::Validate);
        assert_eq!(
            (err.span.start, err.span.end),
            (start, start + offending.len() as u32)
        );
        assert_eq!(err.kind, expected);
    }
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
    assert_eq!((budget.bindings, budget.locals, budget.instructions), (5, 8, 19));
    assert_eq!((budget.call_sites, budget.host_calls), (3, 10));
    let plan::PlanStmt::UnpackLocals { operands, positions: plan::unpack::Fixed::Triple(positions), .. } = &sealed.chunk().stmts[1] else {
        panic!("expected a single three-position unpack statement");
    };
    assert_eq!(operands.receiver.1, 0);
    assert_eq!(positions.map(|(binding, _)| binding), [1, 2, 3]);
    assert!(matches!(positions.map(|(_, result)| result), [
        plan::unpack::ResultPlan::Number { key: 2, .. },
        plan::unpack::ResultPlan::Number { key: 3, .. },
        plan::unpack::ResultPlan::Number { key: 4, .. },
    ]));
    for (names, expr) in [("t, b, c", "t - b"), ("a, t, c", "a - t"), ("a, b, t", "a - b")] {
        let third = if names.ends_with('t') { "t" } else { "c" };
        let source = format!("local t = {{11, 23, 47}}; local {names} = table.unpack(t); local n = {expr}; n = n + {third}; return n");
        assert_eq!(run_value(&source), Value::Float(35.0), "{source}");
    }
}

#[test]
fn unpack_three_locals_applies_ordered_nil_adjustment() {
    for (prefix, args, lengths, reads) in [
        ("local t = {0, 2, 3};", "t, nil, nil", [1, 1, 1], 3),
        ("local t = {0, 2};", "t", [1, 1, 0], 2),
        ("local t = {0, 2, 3}; t[2] = nil;", "t, 1, 3", [1, 0, 1], 2),
        ("local t = {0, 2, 3};", "t, 3, 2", [0, 0, 0], 0),
        ("local t = {0, 2, 3}; t[4] = 'ignored';", "t, 1, 32", [1, 1, 1], 3),
        ("local t = {}; t[2147483647] = 0;", "t, 2147483647, 2147483647", [1, 0, 0], 1),
        ("local t = {}; t[2147483646] = 0;", "t, 2147483647, 2147483647", [0, 0, 0], 0),
    ] {
        for (position, len) in ["a", "b", "c"].into_iter().zip(lengths) {
            let source = format!("{prefix} local a, b, c = table.unpack({args}); local m = {{7}}; m[1] = {position}; return rawlen(m)");
            assert_eq!(run_value(&source), Value::Float(f64::from(len)), "{source}");
            let program = compile_source(&source);
            let import = program.imports.iter().position(|item| item.name == NUMBER_READ_HOST);
            let actual = decode_vmbc(&program.code).iter().filter(|(_, op, args)| {
                *op == vm::OpCode::Call && import == Some(call_import(args))
            }).count();
            assert_eq!(actual, reads, "{source}");
        }
    }
}

#[test]
fn unpack_three_locals_checks_source_positions_and_bounds() {
    for statement in [
        "local a, b, c = 1, 2, 3",
        "local a, b, c, d, e = table.unpack(t)",
        "local a, b, a = table.unpack(t)",
        "local a, b, c = (table.unpack(t))",
        "local a, b, c = table.unpack(t), 1",
    ] {
        let source = format!("local t = {{}}; {statement}; return 0");
        let err = seal_refusal(&source);
        let start = span_of(&source, statement);
        assert_eq!(err.phase, Phase::Plan, "{source}");
        assert_eq!((err.span.start, err.span.end), (start, start + statement.len() as u32));
        assert_eq!(err.kind, PlanErrorKind::UnsupportedStatement { shape: "local declaration width" });
    }
    let statement = "local a, b, c = table.unpack(t)";
    let source = format!("local t = {{}}; do {statement} end; return 0");
    let err = seal_refusal(&source);
    let start = span_of(&source, statement);
    assert_eq!(err.phase, Phase::Plan);
    assert_eq!((err.span.start, err.span.end), (start, start + statement.len() as u32));
    assert_eq!(err.kind, PlanErrorKind::UnsupportedStatement { shape: "local declaration width" });

    let source = "local t = {}; const dest, b, c = table.unpack(t); return 0";
    let err = seal_refusal(source);
    let start = span_of(source, "dest");
    assert_eq!(err.phase, Phase::Plan);
    assert_eq!((err.span.start, err.span.end), (start, start + 4));
    assert_eq!(err.kind, PlanErrorKind::UnsupportedStatement { shape: "const local" });

    for (source, span, shape) in [
        ("local t = table.pack(10, nil, 30); local a, b, c = table.unpack(t); return 0", "t", "table.unpack default end requires a proven unique sequence border"),
        ("local t = {}; local m = {}; setmetatable(t, m); local a, b, c = table.unpack(t); return 0", "t", "table.unpack receiver may have had a metatable set"),
        ("local t = {0, 2, 3}; t[4] = 'ignored'; local a, b, c = table.unpack(t, 1, 33); return 0", "table.unpack(t, 1, 33)", "table.unpack range width exceeds 32"),
        ("local t = {0, 2}; t[3] = 'bad'; local a, b, c = table.unpack(t, 1, 33); return 0", "table.unpack(t, 1, 33)", "table.unpack range width exceeds 32"),
        ("local t = {0, 2}; t[3] = 'bad'; local a, b, c = table.unpack(t, 1, 32); return 0", "table.unpack(t, 1, 32)", "table.unpack third key must be definitely numeric or absent"),
        ("local t = {0, 2, 3}; t['1'] = 7; local a, b, c = table.unpack(t); return 0", "'1'", "numeric-looking string write key is not admitted with numeric table reads"),
    ] {
        assert_unpack_refusal(source, span, shape);
    }
    for source in [
        "local t = {}; local a = 1; local b = 2; local c = 3; a, b, c = table.unpack(t); return 0",
        "local t = {}; return table.unpack(t)",
        "local t = {}; return rawlen(table.unpack(t))",
    ] {
        assert_eq!(seal_refusal(source).phase, Phase::Plan, "{source}");
    }
}

#[test]
fn unpack_three_locals_revalidates_bindings_keys_and_read_order() {
    use plan::UnpackTripleMutation::{SwapLastReads, ThirdBinding, ThirdKey};
    let source = "local t = {10, 20, 30}; local t, b, dest = table.unpack(t); return dest";
    let unit = analyzed(source);
    let catalog = catalog();
    let make_draft = || plan::plan(&unit, &catalog, profile()).unwrap();
    let expr = "table.unpack(t)";
    let err = plan::validate_unpack_in_special_route_for_test(&make_draft()).unwrap_err();
    assert_eq!(err.phase, Phase::Validate);
    assert_eq!((err.span.start, err.span.end), (span_of(source, expr), span_of(source, expr) + expr.len() as u32));
    assert_eq!(err.kind, PlanErrorKind::UnsupportedExpression { shape: "table.unpack requires a direct top-level local initializer in an ordinary chunk" });
    for (mutation, offending, expected) in [
        (ThirdBinding(2), "dest", PlanErrorKind::LocalDeclarationMismatch { binding: 2 }),
        (ThirdKey(4), expr, PlanErrorKind::UnsupportedExpression { shape: "table.unpack results disagree with the three-position proof" }),
        (SwapLastReads, expr, PlanErrorKind::CallOwnerMismatch { call: 6 }),
    ] {
        let forged = plan::mutate_unpack_triple_for_test(make_draft(), mutation);
        let err = plan::validate_plan(&unit, &catalog, profile(), forged).unwrap_err();
        let start = span_of(source, offending);
        assert_eq!(err.phase, Phase::Validate);
        assert_eq!((err.span.start, err.span.end), (start, start + offending.len() as u32));
        assert_eq!(err.kind, expected);
    }
}

#[test]
fn unpack_three_locals_revalidates_zero_read_proof() {
    let call = "table.unpack(t, 2147483647, 2147483647)";
    let source = format!("local t = {{}}; t[2147483646] = 0; t[2147483647] = nil; local a, b, c = {call}; return 0");
    let catalog = catalog();
    let sealed = plan::seal_source(&source, &catalog).unwrap();
    assert_eq!(sealed.budget().call_sites, 0);
    for binding in &sealed.bindings()[1..] {
        assert_eq!(binding.kind, plan::BindingKindPlan::ScalarLocal(plan::ScalarClass::Nil));
    }
    let program = compile_source(&source);
    assert!(!program.imports.iter().any(|item| item.name == NUMBER_READ_HOST));
    assert_eq!(run_value(&source), Value::Float(0.0));
    let unit = analyzed(&source);
    let draft = plan::plan(&unit, &catalog, profile()).unwrap();
    plan::validate_number_reads(&draft).unwrap();
    let forged = plan::mutate_unpack_triple_for_test(draft, plan::UnpackTripleMutation::PopulateMissingKey);
    let err = plan::validate_number_reads(&forged).unwrap_err();
    let start = span_of(&source, call);
    assert_eq!(err.phase, Phase::Validate);
    assert_eq!((err.span.start, err.span.end), (start, start + call.len() as u32));
    assert_eq!(err.kind, PlanErrorKind::UnsupportedExpression { shape: "table.unpack results disagree with the three-position proof" });

    let source = "local t = {11, 23}; local dst = {}; for i = 1, rawlen(t) do dst[i] = i end; local a, b, c = table.unpack(dst, 4, 6); return 0";
    assert_eq!(run_value(source), Value::Float(0.0));
    let ambiguous = "local t = {11}; t[3] = 23; local dst = {}; for i = 1, rawlen(t) do dst[i] = i end; local a, b, c = table.unpack(dst, 4, 6); return 0";
    assert_eq!(seal_refusal(ambiguous).phase, Phase::Plan);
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
fn unpack_two_locals_pads_and_ignores_unselected_positions() {
    for (prefix, args, position, expected, reads) in [
        ("local t = {10, 20};", "t, nil, 1", "b", 0.0, 1),
        ("local t = {10, 20}; t.n = 0;", "t, 2, nil", "b", 0.0, 1),
        ("local t = {10, 20}; t[1] = nil;", "t, 1, 2", "a", 0.0, 1),
        ("local t = {10, 20}; t[2] = nil;", "t, 1, 2", "b", 0.0, 1),
        ("local t = {10, 20}; t['1'] = 99;", "t, 2, 1", "a", 0.0, 0),
        ("local t = {10, 20}; t['1'] = 99;", "t, 2, 1", "b", 0.0, 0),
        ("local t = {};", "t", "a", 0.0, 0),
        (
            "local t = {}; t[2147483647] = 71;",
            "t, 2147483647, 2147483647",
            "b",
            0.0,
            1,
        ),
        (
            "local t = {10, 20}; t[3] = 'ignored';",
            "t, 1, 32",
            "b",
            1.0,
            2,
        ),
    ] {
        let source = format!(
            "{prefix} local a, b = table.unpack({args}); local m = {{7}}; m[1] = {position}; return rawlen(m)"
        );
        assert_eq!(run_value(&source), Value::Float(expected), "{source}");
        let program = compile_source(&source);
        let import = program
            .imports
            .iter()
            .position(|item| item.name == NUMBER_READ_HOST);
        let actual = decode_vmbc(&program.code)
            .iter()
            .filter(|(_, op, args)| *op == vm::OpCode::Call && import == Some(call_import(args)))
            .count();
        assert_eq!(actual, reads, "{source}");
    }
    assert_eq!(
        run_value(
            "local t = {}; t[2147483646] = 71; t[2147483647] = 83; local a, b = table.unpack(t, 2147483646, 2147483647); local n = a - b; return n"
        ),
        Value::Float(-12.0)
    );
    assert_eq!(
        run_value("local t = {10, 20}; t[4] = 40; local a, b = table.unpack(t, 1, 2); return b"),
        Value::Float(20.0)
    );
}

#[test]
fn unpack_two_locals_checks_binding_shape_and_bounds() {
    for source in [
        "local a, b = 1, 2; return 0",
        "local t = {}; local a, a = table.unpack(t); return 0",
        "local t = {}; local a, b, c, d, e = table.unpack(t); return 0",
        "local t = {}; local a, b = table.unpack(t), 1; return 0",
        "local t = {}; local a, b = (table.unpack(t)); return 0",
        "local t = {}; do local a, b = table.unpack(t) end; return 0",
        "local t = {}; local a = 1; local b = 2; a, b = table.unpack(t); return 0",
        "local t = {}; return table.unpack(t)",
    ] {
        assert_eq!(seal_refusal(source).phase, Phase::Plan, "{source}");
    }
    let source = "local t = {}; const dest, b = table.unpack(t); return 0";
    let err = seal_refusal(source);
    assert_eq!(err.phase, Phase::Plan);
    assert_eq!(
        (err.span.start, err.span.end),
        (span_of(source, "dest"), span_of(source, "dest") + 4)
    );
    assert_eq!(
        err.kind,
        PlanErrorKind::UnsupportedStatement {
            shape: "const local"
        }
    );
    for (source, span, shape) in [
        (
            "local table = {}; local t = {}; local a, b = table.unpack(t); return 0",
            "table",
            "table.unpack requires an unshadowed table namespace",
        ),
        (
            "local t = table.pack(10, nil, 30); local a, b = table.unpack(t); return 0",
            "t",
            "table.unpack default end requires a proven unique sequence border",
        ),
        (
            "local t = {}; local m = {}; setmetatable(t, m); local a, b = table.unpack(t, 2, 1); return 0",
            "t",
            "table.unpack receiver may have had a metatable set",
        ),
        (
            "local t = {10, 20}; t[4] = 40; local a, b = table.unpack(t); return 0",
            "t",
            "table.unpack default end requires a proven unique sequence border",
        ),
        (
            "local t = {10, 20}; local a, b = table.unpack(t, 1, 33); return 0",
            "table.unpack(t, 1, 33)",
            "table.unpack range width exceeds 32",
        ),
        (
            "local t = {}; local a, b = table.unpack(t, 9, -1); return 0",
            "-1",
            "table.unpack end requires nil or a nonnegative decimal i32 integer literal",
        ),
        (
            "local t = {10}; t[2] = 'bad'; local a, b = table.unpack(t, 1, 2); return 0",
            "table.unpack(t, 1, 2)",
            "table.unpack second key must be definitely numeric or absent",
        ),
        (
            "local t = {10, 20}; t[\"1\"] = 99; local a, b = table.unpack(t); return 0",
            "\"1\"",
            "numeric-looking string write key is not admitted with numeric table reads",
        ),
    ] {
        assert_unpack_refusal(source, span, shape);
    }

    let source = "local t = {10, 20}; local t, b = table.unpack(t); local n = t - b; return n";
    assert_eq!(run_value(source), Value::Float(-10.0));
    let unit = analyzed(source);
    let catalog = catalog();
    let make_draft = || plan::plan(&unit, &catalog, profile()).unwrap();
    let route = plan::validate_unpack_in_special_route_for_test(&make_draft()).unwrap_err();
    let start = span_of(source, "table.unpack(t)");
    assert_eq!(route.phase, Phase::Validate);
    assert_eq!((route.span.start, route.span.end), (start, start + 15));
    assert_eq!(
        route.kind,
        PlanErrorKind::UnsupportedExpression {
            shape: "table.unpack requires a direct top-level local initializer in an ordinary chunk"
        }
    );

    use plan::UnpackPairMutation::{ReverseCalls, SecondBinding, SecondKey};
    for (mutation, expected) in [
        (
            SecondBinding(1),
            PlanErrorKind::LocalDeclarationMismatch { binding: 1 },
        ),
        (
            SecondKey(3),
            PlanErrorKind::UnsupportedExpression {
                shape: "table.unpack results disagree with the two-position proof",
            },
        ),
        (ReverseCalls, PlanErrorKind::CallOwnerMismatch { call: 4 }),
    ] {
        let invalid = plan::mutate_unpack_pair_for_test(make_draft(), mutation);
        let err = plan::validate_plan(&unit, &catalog, profile(), invalid).unwrap_err();
        assert_eq!(err.phase, Phase::Validate);
        assert_eq!(err.kind, expected);
        if !matches!(mutation, SecondBinding(_)) {
            assert_eq!((err.span.start, err.span.end), (start, start + 15));
        }
    }
}

#[test]
fn unpack_local_reads_the_first_adjusted_number() {
    for (source, expected) in [
        ("local t = {10, 20}\nlocal n = table.unpack(t)\nreturn n", 10.0),
        ("local t = {10, 20}; local n = table.unpack(t, 2); return n", 20.0),
        ("local t = {10, 20}; t.n = 0; local n = table.unpack(t, nil, nil); return n", 10.0),
        ("local t = {}; t[0] = 30; local n = table.unpack(t, 0, 0); return n", 30.0),
        ("local t = {}; t[2147483647] = 40; local n = table.unpack(t, 2147483647, 2147483647); return n", 40.0),
        ("local t = {}; t[1] = 10; t[3] = 30; local n = table.unpack(t, 1, 32); return n", 10.0),
        ("local t = {10}; t[2] = 'other'; local n = table.unpack(t, 1, 2); return n", 10.0),
    ] {
        assert_eq!(run_value(source), Value::Float(expected), "{source}");
    }
    // More than one independent single-local declaration is still scalar.
    assert_eq!(run_value("local t = {10, 20}; local a = table.unpack(t); local b = table.unpack(t, 2); local n = a + b; return n"), Value::Float(30.0));
}

#[test]
fn unpack_local_adjusts_empty_and_missing_to_nil() {
    for source in [
        "local t = {}; local n = table.unpack(t); local m = {}; m[1] = 7; m[1] = n; return rawlen(m)",
        "local t = {}; t[1] = 'other'; local n = table.unpack(t, 1, 0); local m = {}; m[1] = 7; m[1] = n; return rawlen(m)",
        "local t = {10, 20}; t[1] = nil; local n = table.unpack(t, 1, 2); local m = {}; m[1] = 7; m[1] = n; return rawlen(m)",
        "local t = {}; t[2] = 20; local n = table.unpack(t, 1, 2); local m = {}; m[1] = 7; m[1] = n; return rawlen(m)",
    ] {
        assert_eq!(run_value(source), Value::Float(0.0), "{source}");
        // The witness uses rawlen(m) to observe deletion. In a separate
        // program without the observer, unpack must emit neither operation.
        let no_observer = source.replace("return rawlen(m)", "return 0");
        let program = compile_source(&no_observer);
        assert!(!program.imports.iter().any(|import| matches!(import.name.as_str(), NUMBER_READ_HOST | "lua_internal::raw_len")));
    }
}

#[test]
fn unpack_explicit_range_keeps_legacy_scalar_rawlen_loop() {
    let prefix = "local t = {1}; t[3] = 3; local n = 0; for i = 1, rawlen(t) do n = n + 1 end;";
    assert_eq!(run_value(&format!("{prefix} return n")), Value::Float(1.0));
    assert_eq!(run_value(&format!("{prefix} local x = t[1]; return x")), Value::Float(1.0));
    for result in ["n", "x"] {
        let source = format!("{prefix} local x = table.unpack(t, 1, 1); return {result}");
        assert_eq!(run_value(&source), Value::Float(1.0), "{source}");
    }
    let default_end = format!("{prefix} local x = table.unpack(t); return x");
    assert_unpack_refusal(&default_end, "t", "table.unpack default end requires a proven unique sequence border");

    let dense = "local t = {1, 2}; local dst = {}; for i = 1, rawlen(t) do dst[i] = i end; local x = table.unpack(dst, 2, 2); return x";
    assert_eq!(run_value(dense), Value::Float(2.0));
    let sparse = "local t = {1}; t[3] = 3; local dst = {}; for i = 1, rawlen(t) do dst[i] = i end; local x = table.unpack(dst, 1, 1); return x";
    assert_unpack_refusal(sparse, "rawlen(t)", "numeric for rawlen bound requires a proven unique table border: a key above the border is present");
    let length = format!("{prefix} local x = table.unpack(t, 1, 1); return #t");
    assert_unpack_refusal(&length, "rawlen(t)", "numeric for rawlen bound requires a proven unique table border: a key above the border is present");
}

#[test]
fn unpack_numeric_read_shares_the_numeric_string_write_guard() {
    let prefix = "local t = {10}; t[\"1\"] = 'x';";
    let shape = "numeric-looking string write key is not admitted with numeric table reads";
    let direct = format!("{prefix} local n = t[1]; return n");
    assert_unpack_refusal(&direct, "\"1\"", shape);
    let unpack = format!("{prefix} local n = table.unpack(t); return n");
    assert_unpack_refusal(&unpack, "\"1\"", shape);

    for range in ["2, 1", "2, 2"] {
        let source = format!("{prefix} local n = table.unpack(t, {range}); local m = {{7}}; m[1] = n; return rawlen(m)");
        assert_eq!(run_value(&source), Value::Float(0.0), "{source}");
        let program = compile_source(&source);
        assert!(!program.imports.iter().any(|import| import.name == NUMBER_READ_HOST));
    }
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
    assert_eq!((refusal.span.start, refusal.span.end), (start, start + offending.len() as u32), "{source}: {refusal}");
    assert_eq!(refusal.kind, PlanErrorKind::UnsupportedExpression { shape }, "{source}");
}

#[test]
fn unpack_local_checks_bounds_before_adjusting() {
    let start = "table.unpack start requires nil or a nonnegative decimal i32 integer literal";
    let end = "table.unpack end requires nil or a nonnegative decimal i32 integer literal";
    for value in ["-1", "1.0", "1e0", "0x1", "2147483648", "'1'", "(1)", "true", "1LL"] {
        let source = format!("local t = {{}}; local n = table.unpack(t, {value}, false); return 0");
        assert_unpack_refusal(&source, value, start);
        let source = format!("local t = {{}}; local n = table.unpack(t, 9, {value}); return 0");
        assert_unpack_refusal(&source, value, end);
    }
    for constructor in ["{}", "{10}"] {
        let source = format!("local t = {constructor}; local n = table.unpack(t, 1, 33); return 0");
        assert_unpack_refusal(&source, "table.unpack(t, 1, 33)", "table.unpack range width exceeds 32");
    }
    let source = "local t = {}; local n = table.unpack(t, 0, 2147483647); return 0";
    assert_unpack_refusal(source, "table.unpack(t, 0, 2147483647)", "table.unpack range width exceeds 32");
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
    assert_unpack_refusal("local table = {}; local t = {}; local n = table.unpack(t); return 0", "table", "table.unpack requires an unshadowed table namespace");
    for (source, receiver) in [
        ("local n = table.unpack(global); return 0", "global"),
        ("local n = table.unpack({10}, true); return 0", "{10}"),
        ("local t = table.pack(10); local n = table.unpack(t, false); return 0", "t"),
        ("local t = 5; local n = table.unpack(t); return 0", "t"),
    ] {
        assert_unpack_refusal(source, receiver, "table.unpack requires an ordinary table local in the same block");
    }
    assert_eq!(seal_refusal("local t = {10}; local alias = t; local n = table.unpack(alias); return 0").phase, Phase::Plan);
    for prefix in ["setmetatable(t, m);", "setmetatable(t, m); setmetatable(t, nil);"] {
        let source = format!("local t = {{10}}; local m = {{}}; {prefix} local n = table.unpack(t, 2, 1); return 0");
        assert_unpack_refusal(&source, "t", "table.unpack receiver may have had a metatable set");
    }
    assert_unpack_refusal(
        "local t = {10}; local m = {}; setmetatable(t, m); local n = table.unpack(t, false); return 0",
        "t", "table.unpack receiver may have had a metatable set",
    );
    let sparse = "local t = {10}; t[3] = 30; local n = table.unpack(t, 1, nil); return n";
    assert_unpack_refusal(sparse, "nil", "table.unpack default end requires a proven unique sequence border");
    let mixed = "local t = {}; local k = 1; if k < 2 then t[1] = 10 end; local n = table.unpack(t, 1, 2); return 0";
    let refusal = seal_refusal(mixed);
    assert_eq!(refusal.phase, Phase::Plan);
    assert_eq!(refusal.kind, PlanErrorKind::UnsupportedExpression { shape: "table.unpack first key must be definitely numeric or absent" });
}

#[test]
fn unpack_local_revalidates_proof_route_and_shape() {
    use plan::UnpackMutation::{ChangeKey, ChangeResult, SwapBounds};

    let source = "local t = {10, 20}; local n = table.unpack(t, 1, 2); return n";
    let unit = analyzed(source);
    let catalog = catalog();
    let draft = || plan::plan(&unit, &catalog, profile()).unwrap();
    let span = span_of(source, "table.unpack");
    let check = |refusal: PlanError| {
        assert_eq!(refusal.phase, Phase::Validate);
        assert_eq!((refusal.span.start, refusal.span.end), (span, span + "table.unpack(t, 1, 2)".len() as u32));
        refusal.kind
    };
    let refused = plan::validate_plan(&unit, &catalog, profile(), plan::mutate_unpack_for_test(draft(), SwapBounds)).unwrap_err();
    assert!(matches!(check(refused), PlanErrorKind::ShapeMismatch { .. }));
    let refused = plan::validate_plan(&unit, &catalog, profile(), plan::mutate_unpack_for_test(draft(), ChangeKey)).unwrap_err();
    let disagreement = PlanErrorKind::UnsupportedExpression { shape: "table.unpack result disagrees with the first-key proof" };
    assert_eq!(check(refused), disagreement);
    // Bypass inventory/refcount validation to reach the result proof even
    // when changing the result also removes the reference to its call.
    let refused = plan::validate_number_reads(&plan::mutate_unpack_for_test(draft(), ChangeResult)).unwrap_err();
    assert_eq!(check(refused), disagreement);
    let refused = plan::validate_unpack_in_special_route_for_test(&draft()).unwrap_err();
    assert_eq!(check(refused), PlanErrorKind::UnsupportedExpression { shape: "table.unpack requires a direct top-level local initializer in an ordinary chunk" });
}

#[test]
fn pack_local_preserves_arity_positions_and_mutable_n() {
    assert_eq!(run_value("local t = table.pack(10, nil, 20, nil); local n = t.n; local v = t[3]; local result = n + v; return result"), Value::Float(24.0));
    assert_eq!(run_value("local t = table.pack(); local n = t.n; return n"), Value::Float(0.0));
    assert_eq!(run_value("local t = table.pack(nil); local n = t.n; return n"), Value::Float(1.0));
    assert_eq!(run_value("local t = table.pack(nil, 10); t.n = 9; local n = t.n; local v = t[2]; local result = n + v; return result"), Value::Float(19.0));
}

#[test]
fn pack_local_rejects_unqualified_shapes_and_revalidates_its_ledger() {
    for source in [
        "local table = {}; local t = table.pack(1); return 0",
        "local t = table['pack'](1); return 0",
        "local t = table:pack(1); return 0",
        "local t = (table.pack(1)); return 0",
        "do local t = table.pack(1) end; return 0",
        "local t = table.pack(1); local u = table.pack(2); return 0",
        "return table.pack(1)",
        "local t, u = table.pack(1); return 0",
        "local t = table.pack(1), 2; return 0",
        "local t = table.pack(- -1); return 0",
        "local t = table.pack(-(1)); return 0",
        "local t = table.pack((-1)); return 0",
        "local t = table.pack(-0x1); return 0",
        "local t = table.pack(-1e999); return 0",
        "local t = table.pack(-1 ^ 2); return 0",
        "local v = 1; local t = table.pack(-v); return 0",
        "local t = table.pack(0x1); return 0",
        "local t = table.pack(1e999); return 0",
        "local t = table.pack(1 + 2); return 0",
        "local t = table.pack(true); return 0",
        r"local t = table.pack('\xff'); return 0",
        "local v = 1; local t = table.pack(v); return 0",
    ] {
        assert_eq!(seal_refusal(source).phase, Phase::Plan, "{source}");
    }
    let width_33 = format!("local t = table.pack({}); return 0", ["nil"; 33].join(", "));
    let refusal = seal_refusal(&width_33);
    assert_eq!(refusal.phase, Phase::Plan);
    assert!(format!("{refusal:?}").contains("width exceeds 32"));

    let source = "local t = table.pack(-0, nil, 20); local n = t.n; return n";
    let unit = analyzed(source);
    let catalog = catalog();
    let draft = || plan::plan(&unit, &catalog, profile()).unwrap();
    plan::validate_plan(&unit, &catalog, profile(), draft()).unwrap();
    let forged = plan::edit_pack_arguments_for_test(draft(), |args| args.swap(0, 1));
    let refusal = plan::validate_plan(&unit, &catalog, profile(), forged).unwrap_err();
    assert_eq!(refusal.phase, Phase::Validate);
    assert!(matches!(refusal.kind, PlanErrorKind::ShapeMismatch { .. }));

    // Keep every position and span, changing only the sign bit that numeric
    // equality would ignore. The source reproof must refuse at the pack call.
    let forged = plan::edit_pack_arguments_for_test(draft(), |args| args[0].1 = plan::PackLiteral::Number(0.0_f64.to_bits()));
    let refusal = plan::validate_plan(&unit, &catalog, profile(), forged).unwrap_err();
    assert_eq!(refusal.phase, Phase::Validate);
    let call = "table.pack(-0, nil, 20)";
    assert_eq!(refusal.span.start, span_of(source, call));
    assert_eq!(refusal.span.end, span_of(source, call) + call.len() as u32);
    assert!(matches!(refusal.kind, PlanErrorKind::ShapeMismatch { .. }));
}

#[test]
fn pack_text_preserves_typed_slots_across_full_collection() {
    use crate::heap::{GuestClass, LuaHeap};
    use vm::{HostTypeSchema, OpCode};

    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-pack-text.lua");
    let program = vm::compile_source_file_with_options(path, strict_lua_compile_options().unwrap())
        .expect("UTF-8 pack file compiles")
        .program;
    let name = "lua_internal::pack_table_text";
    let pack = import_index(&program, name);
    assert!(program.imports.iter().all(|i| i.name != "lua_internal::pack_table"));
    let schema = program.host_import_schemas()[pack].as_ref().unwrap();
    assert_eq!(schema.return_type, HostTypeSchema::Unknown);
    assert_eq!(
        schema.params.iter().map(|p| (p.name.as_str(), &p.schema)).collect::<Vec<_>>(),
        [("values", &HostTypeSchema::Unknown), ("n", &HostTypeSchema::Float)],
    );
    let decoded = decode_vmbc(&program.code);
    let call_ip = |index| {
        let [(ip, _, operands)] = decoded.iter().filter(|(_, op, operands)| {
            *op == OpCode::Call && call_import(operands) == index
        }).collect::<Vec<_>>()[..] else { panic!("expected one call for import {index}") };
        (*ip, operands[2])
    };
    assert_eq!(call_ip(pack).1, 2);
    let collect = import_index(&program, "lua_internal::collect");
    let (collect_ip, _) = call_ip(collect);
    let (read_ip, _) = call_ip(import_index(&program, NAMED_READ_HOST));
    let mut vm = pause_before_length(&program, collect_ip);
    let observe = |vm: &mut Vm, owner: &Value| {
        let mut host = vm.host_context();
        let heap = host.scope_state_mut::<LuaHeap>().unwrap();
        let GuestClass::Table(table) = heap.guest_class(owner) else { panic!("expected live table") };
        assert_eq!(heap.named_value(table, "n").unwrap(), Value::Float(6.0));
        for (key, expected) in [
            (1.0, Value::Null), (2.0, Value::string("")), (3.0, Value::Float(7.0)),
            (4.0, Value::string("猫")), (5.0, Value::string("a\0b")), (6.0, Value::Null),
        ] {
            assert_eq!(heap.number_value(table, key).unwrap(), expected, "key {key}");
        }
        (table, heap.stats().collections)
    };
    let before = {
        let [Value::Array(roots)] = vm.stack() else { panic!("expected root packet") };
        assert_eq!(roots.len(), 1);
        let owner = roots.iter().next().unwrap().clone();
        observe(&mut vm, &owner)
    };
    for _ in 0..128 {
        vm.set_fuel(2);
        assert_eq!(vm.run().unwrap(), VmStatus::Yielded);
        if vm.ip() == read_ip {
            break;
        }
    }
    assert_eq!(vm.ip(), read_ip);
    let [owner, Value::String(key)] = vm.stack() else { panic!("expected named read operands") };
    assert_eq!(key.as_ref(), "n");
    let owner = owner.clone();
    assert_eq!(observe(&mut vm, &owner), (before.0, before.1 + 1));
    drop(owner);
    vm.clear_fuel();
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Float(6.0)]);
}

#[test]
fn pack_text_empty_string_counts_for_length_but_not_numeric_unpack() {
    let prefix = "local t = table.pack(11, '', 33); collectgarbage('collect');";
    assert_eq!(run_value(&format!("{prefix} return #t")), Value::Float(3.0));
    assert_eq!(run_value(&format!("{prefix} local n = table.unpack(t, 3, 3); return n")), Value::Float(33.0));
    assert_eq!(run_value(&format!("{prefix} return rawlen(t)")), Value::Float(3.0));
    // Only this authorized shape changes: one destination, one explicit equal
    // positive bound pair, and a pack-original string still at that key now
    // yields the original bytes instead of the numeric refusal. Numeric reads,
    // holes and genuinely mixed ranges keep the established refusals below.
    let unpack = format!("{prefix} local text = table.unpack(t, 2, 2); return text");
    assert_eq!(run_value(&unpack), Value::string(""));
    let mixed = format!("{prefix} local text = table.unpack(t, 2, 3); return 0");
    let error = seal_refusal(&mixed);
    let start_bound = span_of(&mixed, "(t, 2, 3)") + "(t, ".len() as u32;
    assert_eq!(error.phase, Phase::Plan);
    assert_eq!((error.span.start, error.span.end), (start_bound, start_bound + 1));
    assert_eq!(error.kind, PlanErrorKind::UnsupportedExpression {
        shape: "table.unpack first key must be definitely numeric or absent",
    });
    let indexed = format!("{prefix} local n = t[2]; return n");
    let error = seal_refusal(&indexed);
    assert_eq!(error.phase, Phase::Plan);
    assert_eq!(&indexed[error.span.start as usize..error.span.end as usize], "t[2]");
    assert_eq!(error.kind, PlanErrorKind::UnsupportedExpression { shape: "this key holds a non-number at the read" });
    for tail in ["return #t", "return rawlen(t)"] {
        let sparse = format!("local t = table.pack('', nil, 33); {tail}");
        let error = seal_refusal(&sparse);
        assert_eq!(error.phase, Phase::Plan);
        assert!(format!("{error:?}").contains("unique sequence border"));
    }
}

#[test]
fn pack_text_keeps_scope_width_and_single_call_limits() {
    assert_eq!(run_value("local _ENV = {}; local t = table.pack(7); return 0"), Value::Float(0.0));
    assert_eq!(run_value("do local _ENV = {} end; local t = table.pack('text'); return 0"), Value::Float(0.0));
    assert_eq!(run_value("local _ENV = table.pack('text'); local n = _ENV.n; return n"), Value::Float(1.0));
    let width_32 = format!("local t = table.pack({}, ''); local n = t.n; return n", ["nil"; 31].join(", "));
    assert_eq!(run_value(&width_32), Value::Float(32.0));
    let width_33 = format!("local t = table.pack({}, ''); return 0", ["nil"; 32].join(", "));
    let error = seal_refusal(&width_33);
    assert_eq!(error.phase, Phase::Plan);
    assert!(format!("{error:?}").contains("width exceeds 32"));
    for (source, token) in [
        ("local _ENV = {}; local t = table.pack('x'); return 0", "table"),
        ("local table = {}; local t = table.pack('x'); return 0", "table"),
        (r"local t = table.pack('ok', '\xFF'); return 0", r"'\xFF'"),
        ("local t = table.pack('', true); return 0", "true"),
        ("local v = 'x'; local t = table.pack('', v); return 0", "v"),
        ("local t = table.pack(5); local u = table.pack('x'); return 0", "table.pack('x')"),
        ("local t = table.pack('x'); local u = table.pack(5); return 0", "table.pack(5)"),
    ] {
        let error = seal_refusal(source);
        assert_eq!(error.phase, Phase::Plan, "{source}");
        assert_eq!(&source[error.span.start as usize..error.span.end as usize], token, "{error:?}");
        assert!(error.span.start as usize >= source.find("table.pack(").unwrap());
    }
    assert_eq!(run_value(r"local t = table.pack('\xC3\xA9'); local n = t.n; return n"), Value::Float(1.0));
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
    assert_eq!(&source[error.span.start as usize..error.span.end as usize], r"table.pack(nil, 'a\0b', -0)");
}

#[test]
fn pack_local_isolates_all_sequence_length_consumers() {
    for (tail, operand) in [
        ("return #t", "t"),
        ("local n = #t; return n", "t"),
        ("local n = 0; n = #t; return n", "t"),
        ("return rawlen(t)", "rawlen(t)"),
        ("local n = 0; for i = 1, rawlen(t) do n = n + 1 end; return n", "rawlen(t)"),
    ] {
        let dense = format!("local t = table.pack(10, 20, nil)\n{tail}");
        assert_eq!(run_value(&dense), Value::Float(2.0), "{tail}");
        let sparse = format!("local t = table.pack(10, nil, 20, nil)\n{tail}");
        let refusal = seal_refusal(&sparse);
        assert_eq!(refusal.phase, Phase::Plan);
        assert!(format!("{refusal:?}").contains("unique sequence border"));
        assert_eq!(&sparse[refusal.span.start as usize..refusal.span.end as usize], operand);
        assert!(refusal.span.start as usize >= sparse.find('\n').unwrap());
    }
    assert_eq!(run_value("local t = table.pack(nil, nil); return rawlen(t)"), Value::Float(0.0));
    assert_eq!(run_value("local t = table.pack(10, nil); return rawlen(t)"), Value::Float(1.0));
    assert_eq!(run_value("local t = {}; t[3] = 20; return rawlen(t)"), Value::Float(0.0));
}

#[test]
fn pack_local_rechecks_border_after_mutation() {
    for tail in ["return #t", "return rawlen(t)", "local n = 0; for i = 1, rawlen(t) do n = n + 1 end; return n"] {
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
            assert!(format!("{refusal:?}").contains("unique sequence border"), "{refusal:?}");
        }
    }
}

#[test]
fn pack_local_roots_and_private_imports_are_composed() {
    use vm::{HostImportSchema, HostTypeSchema};
    let source = "local t = table.pack(10, nil, 20); collectgarbage('collect'); local n = t.n; local v = t[3]; local result = n + v; return result";
    let sealed = planned(source);
    assert_eq!(sealed.sites()[0].roots, vec![0]);
    let program = compile_source(source);
    let name = "lua_internal::pack_table";
    let pack = import_index(&program, name);
    let named = import_index(&program, NAMED_READ_HOST);
    let numeric = import_index(&program, NUMBER_READ_HOST);
    assert!(pack < named && named < numeric);
    let pack_catalog = host_owner::pack_table_catalog().unwrap();
    let schema = program.host_import_schemas()[pack].as_ref().unwrap();
    assert_eq!(*schema, HostImportSchema::from_function(&pack_catalog, pack_catalog.function(name).unwrap()));
    assert_eq!(schema.params.iter().map(|p| (p.name.as_str(), p.schema.clone())).collect::<Vec<_>>(), [("values", HostTypeSchema::Unknown), ("n", HostTypeSchema::Float)]);
    assert_eq!(schema.return_type, HostTypeSchema::Unknown);
    assert!(catalog().function(name).is_none());
    assert_eq!(run_value(source), Value::Float(23.0));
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
        ("local t = table.pack(11, '', 33); local text = table.unpack(t, 2, 2); return text", ""),
        ("local t = table.pack(nil, '猫', 33); local text = table.unpack(t, 2, 2); return text", "猫"),
        ("local t = table.pack(nil, 'café', 33); local text = table.unpack(t, 2, 2); return text", "café"),
    ] {
        let value = run_value(source);
        assert_eq!(value, Value::string(want), "{source}");
        // An empty string is a real string result here; nil must not stand in.
        assert_ne!(value, Value::Null, "{source}");
    }
}

// The committed fixture repeats the same shape through the real strict file
// entry, so the file path, not only an inline source string, is exercised.
#[test]
fn strict_fixture_single_local_text_unpack_returns_the_original_bytes() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-unpack-text.lua");
    let program =
        vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
            .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
            .program;
    let mut runtime = bind_program(program, LuaCollection::Enabled);
    assert_eq!(runtime.run().expect("vm run"), VmStatus::Halted);
    assert_eq!(runtime.stack(), [Value::string("a\0b")]);
}

// The emitted read must consult the live packed table, not a literal. A heap
// witness writes a different string under the selected key while the VM is
// paused before the read; only the live-slot read can observe it. This proves
// the read route and does not widen the source rule that refuses any upstream
// overwrite of the selected key.
#[test]
fn single_local_text_unpack_reads_the_live_heap_slot() {
    use crate::heap::{GuestClass, LuaHeap};

    let source =
        "local t = table.pack(nil, 'a\\0b', 33); local text = table.unpack(t, 2, 2); return text";
    let program = compile_source(source);
    let read = import_index(&program, "lua_internal::raw_get_object");
    let decoded = decode_vmbc(&program.code);
    let [(ip, _, args)] = decoded
        .iter()
        .filter(|(_, op, args)| *op == vm::OpCode::Call && call_import(args) == read)
        .collect::<Vec<_>>()[..]
    else {
        panic!("expected one raw_get_object call");
    };
    assert_eq!(args[2], 2);
    let mut paused = pause_before_length(&program, *ip);
    {
        let [owner, Value::Float(key)] = paused.stack() else {
            panic!("expected the staged owner and key")
        };
        assert_eq!(*key, 2.0);
        let owner = owner.clone();
        let mut host = paused.host_context();
        let heap = host.scope_state_mut::<LuaHeap>().unwrap();
        let GuestClass::Table(table) = heap.guest_class(&owner) else {
            panic!("expected the issued table")
        };
        assert_eq!(heap.number_value(table, 2.0).unwrap(), Value::string("a\0b"));
        heap.set_number_scalar(table, 2.0, Value::string("witness"))
            .unwrap();
    }
    paused.set_fuel(1_000);
    assert_eq!(paused.run().unwrap(), VmStatus::Halted);
    assert_eq!(paused.stack(), [Value::string("witness")]);
}

#[test]
fn single_local_text_unpack_refuses_unproven_shapes_and_slots() {
    let shape = "table.unpack first key must be definitely numeric or absent";
    let start = |source: &str| {
        let at = span_of(source, "table.unpack(t, ") + "table.unpack(t, ".len() as u32;
        (at, at + 1)
    };
    // One definite write to another key keeps the selected slot's provenance;
    // every source below destroys or never establishes it.
    for source in [
        // A constructor receiver carries no pack provenance at the slot.
        "local t = {}; t[1] = 11; t[2] = 'x'; t[3] = 33; local text = table.unpack(t, 2, 2); return 0",
        // The selected key was rewritten, even with the same string value.
        "local t = table.pack(nil, 'a\\0b', 33); t[2] = 'a\\0b'; local text = table.unpack(t, 2, 2); return 0",
        "local t = table.pack(nil, 'a\\0b', 33); t[2] = 'other'; local text = table.unpack(t, 2, 2); return 0",
        // An unknown numeric-key write may hit the selected slot, so it clears
        // every pack-text provenance even when the local is the neighbor.
        "local t = table.pack(nil, 'a\\0b', 33); local k = 3; t[k] = 44; local text = table.unpack(t, 2, 2); return 0",
        // One branch rewrites the selected key; the joined state keeps both.
        "local t = table.pack(nil, 'a\\0b', 33); local b = 1; if b < 2 then t[2] = 'x' end; local text = table.unpack(t, 2, 2); return 0",
        // The text route needs both explicit bounds to name the same key.
        "local t = table.pack(nil, 'a\\0b', 33, 44); local text = table.unpack(t, 2, 3); return 0",
        // Multiple destinations keep the numeric-or-absent rule.
        "local t = table.pack(nil, 'a\\0b', 33); local a, b = table.unpack(t, 2, 2); return 0",
    ] {
        let refusal = seal_refusal(source);
        assert_eq!(refusal.phase, Phase::Plan, "{source}: {refusal}");
        assert_eq!(
            refusal.kind,
            PlanErrorKind::UnsupportedExpression { shape },
            "{source}: {refusal}"
        );
        assert_eq!(
            (refusal.span.start, refusal.span.end),
            start(source),
            "{source}: {refusal}"
        );
    }
    // Default bounds cover the receiver or a nil literal, never the text route.
    assert_unpack_refusal(
        "local t = table.pack('a\\0b', 33); local text = table.unpack(t); return 0",
        "t",
        shape,
    );
    assert_unpack_refusal(
        "local t = table.pack('a\\0b', 33); local text = table.unpack(t, nil, 2); return 0",
        "nil",
        shape,
    );
    // Writing the selected slot as a number keeps the already-approved numeric
    // read on its own route; this change does not touch it.
    assert_eq!(
        run_value(
            "local t = table.pack(nil, 'a\\0b', 33); t[2] = 7; local n = table.unpack(t, 2, 2); return n"
        ),
        Value::Float(7.0),
    );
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
fn single_local_text_unpack_admits_only_a_direct_return_of_the_result() {
    let consumer =
        "the packed-text unpack result only returns directly; other uses need their own proof";
    // The binding may stay unused.
    assert_eq!(
        run_value(
            "local t = table.pack(nil, 'a\\0b', 33); local text = table.unpack(t, 2, 2); return 0"
        ),
        Value::Float(0.0),
    );
    // The direct return of the NUL-bearing bytes is the one admitted consumer.
    assert_eq!(
        run_value(
            "local t = table.pack(nil, 'a\\0b', 33); local text = table.unpack(t, 2, 2); return text"
        ),
        Value::string("a\0b"),
    );
    // Length and a write value have no proof this round, so they are refused
    // at the use site instead of riding the shared string local's consumers.
    for (source, offending) in [
        (
            "local t = table.pack(nil, 'a\\0b', 33); local text = table.unpack(t, 2, 2); return #text",
            "text",
        ),
        (
            "local t = table.pack(nil, 'a\\0b', 33); t[3] = 44; local text = table.unpack(t, 2, 2); t[3] = text; return 0",
            "text",
        ),
    ] {
        assert_unpack_refusal(source, offending, consumer);
    }
    // Concatenation is already refused at Plan by the existing result-bound
    // rule, because the read carries no proven byte bound; the shared string
    // local's concatenation consumer never opens for it.
    let concat = "local t = table.pack(nil, 'a\\0b', 33); local text = table.unpack(t, 2, 2); local c = text .. 'x'; return c";
    let refusal = seal_refusal(concat);
    assert_eq!(refusal.phase, Phase::Plan, "{refusal}");
    let at = span_of(concat, "text .. 'x'");
    assert_eq!(
        (refusal.span.start, refusal.span.end),
        (at, at + "text .. 'x'".len() as u32),
        "{refusal}"
    );
    assert_eq!(
        refusal.kind,
        PlanErrorKind::UnsupportedExpression {
            shape: "string concatenation requires a proven result bound of at most 8192 bytes",
        },
        "{refusal}"
    );
}

// The packed-slot read happens after one completed full collection, reads the
// pack-issued table at that key, and leaves no saved sweep tail behind.
#[test]
fn single_local_text_unpack_reads_after_one_completed_collection() {
    use crate::heap::{GuestClass, LuaHeap};

    let source = "local t = table.pack(nil, 'a\\0b', nil); collectgarbage('collect'); local text = table.unpack(t, 2, 2); return text";
    let program = compile_source(source);
    let read = import_index(&program, "lua_internal::raw_get_object");
    let decoded = decode_vmbc(&program.code);
    let [(ip, _, _)] = decoded
        .iter()
        .filter(|(_, op, args)| *op == vm::OpCode::Call && call_import(args) == read)
        .collect::<Vec<_>>()[..]
    else {
        panic!("expected one raw_get_object call");
    };
    // Locate the only full-collection call by its import, not by an assumed
    // instruction ordinal, and require the read to follow it in this program.
    let collect = import_index(&program, "lua_internal::collect");
    let collects = decoded
        .iter()
        .filter(|(_, op, args)| *op == vm::OpCode::Call && call_import(args) == collect)
        .collect::<Vec<_>>();
    let [(collect_ip, _, _)] = collects.as_slice() else {
        panic!("expected exactly one collect call");
    };
    assert!(collect_ip < ip);
    let mut paused = pause_before_length(&program, *ip);
    {
        let [owner, Value::Float(key)] = paused.stack() else {
            panic!("expected the staged owner and key")
        };
        assert_eq!(*key, 2.0);
        let owner = owner.clone();
        let mut host = paused.host_context();
        let heap = host.scope_state_mut::<LuaHeap>().unwrap();
        assert_eq!(heap.stats().collections, 1, "one completed collection");
        assert!(
            heap.saved_tail_state().is_none(),
            "a completed collection leaves no saved sweep tail"
        );
        let GuestClass::Table(table) = heap.guest_class(&owner) else {
            panic!("expected the issued pack table")
        };
        assert_eq!(heap.number_value(table, 2.0).unwrap(), Value::string("a\0b"));
    }
    paused.set_fuel(1_000);
    assert_eq!(paused.run().unwrap(), VmStatus::Halted);
    assert_eq!(paused.stack(), [Value::string("a\0b")]);
}

// One ordinary numeric `rawget` and one single-slot text unpack share the
// object-key host import. Each shape keeps its own source and ownership
// certificate, and exchanging them is refused at Validate.
#[test]
fn single_local_text_unpack_shares_the_object_key_import_with_ordinary_rawget() {
    use vm::HostImportSchema;

    let name = "lua_internal::raw_get_object";
    let source = "local t = table.pack(nil, 'a\\0b', 33)\nlocal u = {}\nu[1] = 'k'\nlocal s = rawget(u, 1)\ncollectgarbage('collect')\nlocal text = table.unpack(t, 2, 2)\nreturn text\n";
    let sealed = planned(source);
    let calls = sealed
        .calls()
        .iter()
        .filter(|call| call.target.name == name)
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 2, "both shapes reach the same import");
    let [source_call, text_call] = calls.as_slice() else {
        panic!("expected the source and compiler owners");
    };
    assert!(
        matches!(source_call.origin, plan::HostOrigin::Source(_)),
        "{source_call:?}"
    );
    assert_eq!(
        text_call.origin,
        plan::HostOrigin::Compiler(plan::CompilerOp::ReadPackedText)
    );
    assert_ne!(source_call.id, text_call.id);
    // Both signatures agree with the one host schema already in the catalog,
    // so a name lookup cannot mask a mismatched compiler-op schema.
    let prof = profile();
    let spec = prof
        .compiler_op(plan::CompilerOp::ReadPackedText)
        .expect("the packed-text op has a profile entry");
    let canonical = prof
        .target_spec(name)
        .expect("the host import is in the profile");
    assert_eq!(spec.name, canonical.name);
    assert_eq!(spec.params, canonical.params);
    assert_eq!(spec.return_type, canonical.return_type);
    let program = compile_source(source);
    let import = import_index(&program, name);
    assert_eq!(
        program
            .imports
            .iter()
            .filter(|import| import.name == name)
            .count(),
        1,
        "one shared import"
    );
    let catalog = catalog();
    let function = catalog.function(name).unwrap();
    assert_eq!(
        program.host_import_schemas()[import].as_ref().unwrap(),
        &HostImportSchema::from_function(&catalog, function),
    );
    let decoded = decode_vmbc(&program.code);
    let emitted = decoded
        .iter()
        .filter(|(_, op, args)| *op == vm::OpCode::Call && call_import(args) == import)
        .count();
    assert_eq!(emitted, 2, "one call per shape");
    assert_eq!(run_value(source), Value::string("a\0b"));
    // The benign swap of the two ownership certificates is rejected.
    let unit = analyzed(source);
    let draft = || plan::plan(&unit, &catalog, profile()).unwrap();
    plan::validate_plan(&unit, &catalog, profile(), draft()).expect("the source seals");
    let error = plan::validate_plan(
        &unit,
        &catalog,
        profile(),
        plan::swap_raw_get_object_owners_for_test(draft()),
    )
    .expect_err("swapped ownership must not seal");
    assert_eq!(error.phase, Phase::Validate, "{error}");
}

#[test]
fn single_local_text_unpack_reseals_its_key_type_and_target() {
    let source =
        "local t = table.pack(nil, 'a\\0b', 33); local text = table.unpack(t, 2, 2); return text";
    let unit = analyzed(source);
    let catalog = catalog();
    let draft = || plan::plan(&unit, &catalog, profile()).unwrap();
    plan::validate_plan(&unit, &catalog, profile(), draft()).expect("the source seals");
    let span = span_of(source, "table.unpack");
    let check = |refusal: PlanError| {
        assert_eq!(refusal.phase, Phase::Validate, "{refusal}");
        assert_eq!(
            (refusal.span.start, refusal.span.end),
            (span, span + "table.unpack(t, 2, 2)".len() as u32),
            "{refusal}"
        );
        refusal.kind
    };
    let disagreement = PlanErrorKind::UnsupportedExpression {
        shape: "table.unpack result disagrees with the first-key proof",
    };
    // Same span, wrong key: the text class keeps but names another slot.
    let refused = plan::validate_plan(
        &unit,
        &catalog,
        profile(),
        plan::mutate_unpack_text_for_test(draft(), &catalog, plan::UnpackTextMutation::Key(3)),
    )
    .unwrap_err();
    assert_eq!(check(refused), disagreement);
    // Bypass the reference inventory to reach the result proof for a type
    // change that drops the call reference.
    let refused = plan::validate_number_reads(&plan::mutate_unpack_text_for_test(
        draft(),
        &catalog,
        plan::UnpackTextMutation::Type,
    ))
    .unwrap_err();
    assert_eq!(check(refused), disagreement);
    // A text result wired to the numeric read is not the same certificate.
    let refused = plan::validate_plan(
        &unit,
        &catalog,
        profile(),
        plan::mutate_unpack_text_for_test(draft(), &catalog, plan::UnpackTextMutation::Target),
    )
    .unwrap_err();
    assert_eq!(refused.phase, Phase::Validate, "{refused}");
}

#[test]
fn named_number_field_observes_live_heap_and_keeps_exact_schemas() {
    use crate::heap::{GuestClass, LuaHeap};
    use vm::{HostImportSchema, HostTypeSchema};
    let source = "local t = {2}; t.n = 11; local n = t.n; local v = t[1]; return n";
    let sealed = planned(source);
    assert!(sealed.sites().is_empty());
    assert_eq!(sealed.budget().call_sites, 2);
    let [call] = sealed
        .calls()
        .iter()
        .filter(|call| call.target.name == NAMED_READ_HOST)
        .collect::<Vec<_>>()[..]
    else {
        panic!("expected exactly one named read call");
    };
    assert_eq!(
        call.origin,
        plan::HostOrigin::Compiler(plan::CompilerOp::ReadNamedNumber)
    );
    let start = span_of(source, " = t.n") + 3;
    assert_eq!((call.span.start, call.span.end), (start, start + 3));
    let program = compile_source(source);
    let named = import_index(&program, NAMED_READ_HOST);
    let numeric = import_index(&program, NUMBER_READ_HOST);
    assert_ne!(named, numeric);
    for (index, key_type, catalog) in [
        (
            named,
            HostTypeSchema::String,
            host_owner::named_number_catalog().unwrap(),
        ),
        (numeric, HostTypeSchema::Float, catalog()),
    ] {
        let schema = program.host_import_schemas()[index].as_ref().unwrap();
        let function = catalog.function(&program.imports[index].name).unwrap();
        assert_eq!(schema, &HostImportSchema::from_function(&catalog, function));
        assert_eq!(schema.return_type, HostTypeSchema::Float);
        let [owner, key] = schema.params.as_slice() else {
            panic!("expected two parameters")
        };
        assert_eq!(
            (owner.name.as_str(), &owner.schema),
            ("owner", &HostTypeSchema::Unknown)
        );
        assert_eq!((key.name.as_str(), &key.schema), ("key", &key_type));
    }
    let decoded = decode_vmbc(&program.code);
    let [(ip, _, args)] = decoded
        .iter()
        .filter(|(_, op, args)| *op == vm::OpCode::Call && call_import(args) == named)
        .collect::<Vec<_>>()[..]
    else {
        panic!("expected one VMBC named call");
    };
    assert_eq!(args[2], 2);
    assert_eq!(run_value(source), Value::Float(11.0));
    let mut registry = HostFunctionRegistry::empty();
    host_owner::register(&mut registry).unwrap();
    let mut paused = (1..=96)
        .find_map(|fuel| {
            let mut vm = Vm::new(program.clone());
            registry.bind_vm_cached(&mut vm).unwrap();
            host_owner::install(&mut vm, host_owner::Collection::Enabled).unwrap();
            vm.set_fuel_check_interval(1).unwrap();
            vm.set_fuel(fuel);
            (vm.run().unwrap() == VmStatus::Yielded && vm.ip() == *ip).then_some(vm)
        })
        .expect("yield immediately before the named read");
    assert_eq!(paused.last_yield_reason(), Some(VmYieldReason::Fuel));
    assert_eq!(paused.call_depth(), 0);
    let [owner, Value::String(key)] = paused.stack() else {
        panic!("expected staged receiver and name")
    };
    assert_eq!(key.as_ref(), "n");
    let owner = owner.clone();
    {
        let mut host = paused.host_context();
        let heap = host.scope_state_mut::<LuaHeap>().unwrap();
        let GuestClass::Table(table) = heap.guest_class(&owner) else {
            panic!("expected issued table")
        };
        assert_eq!(heap.named_value(table, "n").unwrap(), Value::Float(11.0));
        heap.set_named_scalar(table, "n", Value::Float(37.5))
            .unwrap();
    }
    paused.set_fuel(1_000);
    assert_eq!(paused.run().unwrap(), VmStatus::Halted);
    assert_eq!(paused.stack(), &[Value::Float(37.5)]);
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

#[test]
fn concat_admits_bounded_reads_and_preserves_the_terminal_scalar_path() {
    assert_eq!(run_value("return 'literal' .. ''"), Value::string("literal"));
    let source = RAWGET_STRING_WITNESS.replace("return a", "local s = a .. b\nreturn s");
    assert_eq!(run_value(&source), Value::string("lefttail"));
    let source = RAWGET_STRING_WITNESS.replace("return a", "return a .. b");
    let program = compile_source(&source);
    let concat = import_index(&program, "lua_internal::concat_strings");
    let finish = import_index(&program, catalogs::RETURN_SCALAR);
    assert_eq!(program.imports[concat].return_type, vm::ValueType::String);
    let calls: Vec<_> = decode_vmbc(&program.code).into_iter()
        .filter(|(_, op, _)| *op == vm::OpCode::Call)
        .map(|(_, _, args)| (call_import(&args), args[2])).collect();
    assert_eq!(calls[calls.len() - 2..], [(concat, 2), (finish, 1)]);
    assert_eq!(run_value(&source), Value::string("lefttail"));
}

#[test]
fn concat_self_is_bounded_in_utf8_bytes_and_does_not_overwrite_its_operand() {
    let original = "é".repeat(1024);
    let source = format!("local a = '{original}'; local b = a .. a; return b .. b");
    assert_eq!(run_value(&source), Value::string("é".repeat(4096)));
    let source = source.replace("return b .. b", "local c = b .. b; return c .. a");
    let error = seal_refusal(&source);
    let start = span_of(&source, "c .. a");
    assert_eq!((error.span.start, error.span.end), (start, start + 6));
    assert_eq!(error.phase, Phase::Plan);
    assert_eq!(error.kind, PlanErrorKind::UnsupportedExpression {
        shape: "string concatenation requires a proven result bound of at most 8192 bytes",
    });
}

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
fn concat_keeps_unrelated_refusals() {
    assert_concat_refusal(
        "local n = 1 + ('a' .. 'b')",
        "('a' .. 'b')",
        "number operand is a parenthesized expression",
    );

    let source = "local s = 'a'; s ..= 'b'";
    let error = seal_refusal(source);
    let at = "s ..= 'b'";
    let start = span_of(source, at);
    assert_eq!(error.phase, Phase::Plan, "{error}");
    assert_eq!(
        (error.span.start, error.span.end),
        (start, start + at.len() as u32),
        "{error}"
    );
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedStatement {
            shape: "compound assignment",
        },
        "{error}"
    );
}

#[test]
fn concat_uses_the_maximum_length_of_possible_table_writes() {
    let prefix = "local t = {}; t[1] = 'a'; local n = 1; if n < 2 then t[n] = 'long' end; local a = rawget(t, 1);";
    assert_eq!(run_value(&format!("{prefix} return a .. a")), Value::string("longlong"));
    let long = "é".repeat(2049);
    let source = prefix.replace("long", &long);
    let source = format!("{source} return a .. a");
    let error = seal_refusal(&source);
    let start = span_of(&source, "a .. a");
    assert_eq!((error.span.start, error.span.end), (start, start + 6));
    assert_eq!(error.kind, PlanErrorKind::UnsupportedExpression {
        shape: "string concatenation requires a proven result bound of at most 8192 bytes",
    });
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
        ("t[1] = 'before'; local n = 0; if n < 1 then t[1] = 'after' end", "after"),
    ] {
        let source = format!("local t = {{}}; {body}; local s = rawget(t, 1); return s");
        assert_eq!(run_value(&source), Value::string(value));
    }
}

#[test]
fn rawget_string_local_refuses_unproved_keys_at_the_lookup() {
    for (body, key, shape) in [
        ("", "1", "this key is missing at the read"),
        ("t[1] = 'old'; t[1] = nil", "1", "this key is missing at the read"),
        ("t[1] = 5", "1", "this key holds a number at the read"),
        ("t[1] = {}", "1", "this key holds a non-string, non-number at the read"),
        ("local u = newproxy(false); t[1] = u", "1", "this key holds a non-string, non-number at the read"),
        ("local n = 0; if n < 1 then t[1] = 'maybe' end", "1", "not every path establishes a string at this key"),
        ("t[1] = 'old'; local n = 1; t[n] = nil", "1", "not every path establishes a string at this key"),
        ("local m = {}; setmetatable(t, m); t[1] = 'old'", "1", "the read table may have had a metatable set"),
        ("local k = {}; local v = {}; t[k] = 'old'; t[k] = v", "k", "this key holds a non-string, non-number at the read"),
    ] {
        let call = format!("rawget(t, {key})");
        let source = format!("local t = {{}}; {body}; local s = {call}; return s");
        let error = seal_refusal(&source);
        let start = span_of(&source, &call);
        assert_eq!(error.phase, Phase::Plan, "{source}");
        assert_eq!((error.span.start, error.span.end), (start, start + call.len() as u32), "{source}");
        assert_eq!(error.kind, PlanErrorKind::UnsupportedCall { shape }, "{source}");
    }
}

#[test]
fn rawget_string_local_refuses_a_numeric_local_key_even_with_a_string_entry() {
    let source = "local t = {}; local n = 1; t[1] = 'old'; local s = rawget(t, n); return s";
    let error = seal_refusal(source);
    let key = span_of(source, "n)");
    assert_eq!(error.phase, Phase::Plan);
    assert_eq!(error.kind, PlanErrorKind::UnsupportedCall {
        shape: "a rawget string initializer requires a finite decimal literal key or a table local",
    });
    assert_eq!((error.span.start, error.span.end), (key, key + 1));
}

#[test]
fn rawget_cannot_reassign_a_string_local() {
    let prefix = "local t = {}; local k = {}; t[k] = 'old';";
    for initializer in ["'literal'", "rawget(t, k)"] {
        let source = format!("{prefix} local s = {initializer}\ns = rawget(t, k)");
        let error = seal_refusal(&source);
        let target = span_of(&source, "\ns = rawget(t, k)") + 1;
        assert_eq!(error.phase, Phase::Plan);
        assert_eq!(error.kind, PlanErrorKind::UnsupportedTarget {
            shape: "string locals cannot be reassigned",
        });
        assert_eq!((error.span.start, error.span.end), (target, target + 1));
    }
}

#[test]
fn rawget_string_local_seal_rederives_the_written_key() {
    let source = "local t = {}; t[1] = 's'; local s = rawget(t, 1); return s";
    let error = corruption_error(source, plan::DraftCorruption::NumberReadMovesWriteToAnotherKey);
    let start = span_of(source, "rawget(t, 1)");
    assert_eq!(error.phase, Phase::Validate);
    assert_eq!((error.span.start, error.span.end), (start, start + 12));
    assert_eq!(error.kind, PlanErrorKind::UnsupportedCall { shape: "this key is missing at the read" });
}

#[test]
fn rawget_string_local_reads_the_replacement_from_the_heap() {
    use crate::heap::{GuestClass, LuaHeap};

    let source = RAWGET_STRING_WITNESS.replace("return a", "local s = a .. b\nreturn s");
    let program = compile_source(&source);
    let read = import_index(&program, "lua_internal::raw_get_object");
    let instruction = decode_vmbc(&program.code);
    let calls = instruction.iter().filter(|(_, op, args)| {
        *op == vm::OpCode::Call && call_import(args) == read
    }).collect::<Vec<_>>();
    let [(_, _, first_args), (ip, _, second_args)] = calls[..] else {
        panic!("expected two rawget calls")
    };
    assert_eq!((first_args[2], second_args[2]), (2, 2));
    assert_eq!(run_value(&source), Value::string("lefttail"));

    let mut registry = HostFunctionRegistry::empty();
    host_owner::register(&mut registry).unwrap();
    let mut paused = (1..=96).find_map(|fuel| {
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
    }).expect("yield immediately before the second rawget");
    assert_eq!(paused.call_depth(), 0);
    let [owner, key] = paused.stack() else { panic!("rawget operands not staged") };
    let (owner, key) = (owner.clone(), key.clone());
    {
        let mut host = paused.host_context();
        let heap = host.scope_state_mut::<LuaHeap>().unwrap();
        let (GuestClass::Table(owner), GuestClass::Table(key)) =
            (heap.guest_class(&owner), heap.guest_class(&key)) else {
            panic!("rawget operands must be issued tables")
        };
        assert_eq!(heap.object_value(owner, key).unwrap(), Value::string("tail"));
        heap.set_object_scalar(owner, key, Value::string("swap")).unwrap();
    }
    paused.set_fuel(1_000);
    assert_eq!(paused.run().unwrap(), VmStatus::Halted);
    assert_eq!(paused.stack(), &[Value::string("leftswap")]);
}

#[test]
fn numeric_table_read_after_native_loop_preserves_values_and_call_order() {
    let source = NUMBER_READ_ARITHMETIC;
    let plan = planned(source);
    let control = planned(&source.replace("t[1]", "11").replace("t[3]", "15"));
    assert_eq!(plan.budget().host_calls, control.budget().host_calls + 2);
    assert_eq!(plan.budget().call_sites, control.budget().call_sites + 2);
    assert_eq!(plan.budget().locals, control.budget().locals);
    assert_eq!(plan.budget().instructions, control.budget().instructions);
    let read_spans = plan.calls().iter().filter(|call| call.target.name == NUMBER_READ_HOST)
        .map(|call| (call.span.start, call.span.end)).collect::<Vec<_>>();
    assert_eq!(read_spans, ["t[1]", "t[3]"].map(|at| (span_of(source, at), span_of(source, at) + 4)));

    let program = compile_source(source);
    let imports = program.imports.iter().map(|import| import.name.as_str()).collect::<Vec<_>>();
    assert_eq!(imports, [catalogs::NEW_TABLE, catalogs::SET_EDGE, NUMBER_READ_HOST, catalogs::RETURN_SCALAR]);
    assert_eq!(program.imports[2].return_type, vm::ValueType::Float);
    assert_eq!(program.imports[2].arity, 2);
    let instructions = decode_vmbc(&program.code);
    let calls = instructions.iter().filter(|(_, op, _)| *op == vm::OpCode::Call)
        .map(|(ip, _, operands)| (*ip, call_import(operands), operands[2])).collect::<Vec<_>>();
    assert_eq!(calls.iter().map(|(_, import, argc)| (*import, *argc)).collect::<Vec<_>>(),
        [(0, 0), (1, 3), (2, 2), (2, 2), (3, 1)]);
    let (back_ip, _, back_operands) = instructions.iter().find(|(ip, op, operands)| {
        *op == vm::OpCode::Br && jump_target(operands) < *ip
    }).expect("native backward branch");
    assert!(jump_target(back_operands) < calls[1].0 && calls[1].0 < *back_ip && *back_ip < calls[2].0);
    assert!(!program.constants.iter().any(|value| matches!(value, Value::Float(4.0 | 11.0 | 15.0))));
    let mut vm = bind_program(program, LuaCollection::Enabled);
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Float(4.0)]);
}

#[test]
fn numeric_table_read_observes_a_heap_write_after_the_source_store() {
    assert_live_number_read(NUMBER_READ_FORWARDING, 11.0);
}

#[test]
fn unpack_local_reads_live_heap_through_existing_schema() {
    let source = "local t = {10, 20}; local n = table.unpack(t); return n";
    let direct = "local t = {10, 20}; local n = t[1]; return n";
    let catalog = catalog();
    let unpack = plan::seal_source(source, &catalog).unwrap();
    let ordinary = plan::seal_source(direct, &catalog).unwrap();
    assert_eq!(unpack.budget().host_calls, ordinary.budget().host_calls);
    assert_eq!(unpack.budget().call_sites, ordinary.budget().call_sites);
    assert_eq!(unpack.budget().instructions, ordinary.budget().instructions);
    assert_eq!(unpack.budget().blocks, ordinary.budget().blocks);
    assert_eq!(unpack.budget().bindings, ordinary.budget().bindings);
    assert_eq!(unpack.budget().locals, ordinary.budget().locals);
    assert_eq!(catalog.fingerprint().as_u64(), 0x4d4e_d1ac_8a4d_eade);
    let unpacked = compile_source(source);
    let ordinary = compile_source(direct);
    assert_eq!(unpacked.imports, ordinary.imports);
    assert_eq!(unpacked.host_import_schemas(), ordinary.host_import_schemas());
    assert_eq!(decode_vmbc(&unpacked.code), decode_vmbc(&ordinary.code));
    assert_live_number_read(source, 10.0);
}

#[test]
fn unpack_two_locals_stages_live_reads_before_publishing() {
    use crate::heap::{GuestClass, LuaHeap};

    let source = "local t = {10, 20}; local t, b = table.unpack(t); local n = t - b; return n";
    assert_eq!(run_value(source), Value::Float(-10.0));
    let program = compile_source(source);
    let read = import_index(&program, NUMBER_READ_HOST);
    let instructions = decode_vmbc(&program.code);
    let reads: Vec<_> = instructions
        .iter()
        .enumerate()
        .filter(|(_, (_, op, args))| *op == vm::OpCode::Call && call_import(args) == read)
        .collect();
    let [
        (first, (first_ip, _, first_args)),
        (second, (second_ip, _, second_args)),
    ] = reads.as_slice()
    else {
        panic!("expected exactly two numeric reads");
    };
    assert_eq!((first_args[2], second_args[2]), (2, 2));
    assert_eq!(instructions[*first + 1].1, vm::OpCode::Stloc);
    assert_eq!(instructions[*second + 1].1, vm::OpCode::Stloc);
    let first_stage = &instructions[*first + 1].2;
    let second_stage = &instructions[*second + 1].2;
    assert_ne!(first_stage, second_stage);
    let publish: Vec<_> = instructions[*second + 2..]
        .windows(2)
        .filter(|window| window[0].1 == vm::OpCode::Ldloc && window[1].1 == vm::OpCode::Stloc)
        .take(2)
        .collect();
    assert_eq!(publish.len(), 2);
    assert_eq!(
        (&publish[0][0].2, &publish[1][0].2),
        (first_stage, second_stage)
    );

    let mut registry = HostFunctionRegistry::empty();
    host_owner::register(&mut registry).unwrap();
    let mut paused = (1..=64)
        .find_map(|fuel| {
            let mut vm = Vm::new(program.clone());
            registry.bind_vm_cached(&mut vm).unwrap();
            host_owner::install(&mut vm, host_owner::Collection::Enabled).unwrap();
            vm.set_fuel_check_interval(1).unwrap();
            vm.set_fuel(fuel);
            (vm.run().unwrap() == VmStatus::Yielded && vm.ip() == *first_ip).then_some(vm)
        })
        .expect("fuel stop at the first numeric read");
    assert_eq!(paused.last_yield_reason(), Some(VmYieldReason::Fuel));
    let [owner, Value::Float(1.0)] = paused.stack() else {
        panic!("first read operands not staged")
    };
    let owner = owner.clone();
    {
        let mut host = paused.host_context();
        let heap = host.scope_state_mut::<LuaHeap>().unwrap();
        let GuestClass::Table(table) = heap.guest_class(&owner) else {
            panic!("expected issued table")
        };
        assert_eq!(heap.number_value(table, 1.0).unwrap(), Value::Float(10.0));
        assert_eq!(heap.number_value(table, 2.0).unwrap(), Value::Float(20.0));
        heap.set_number_scalar(table, 1.0, Value::Float(37.5))
            .unwrap();
        heap.set_number_scalar(table, 2.0, Value::Float(23.0))
            .unwrap();
    }
    for _ in 0..64 {
        if paused.ip() == *second_ip {
            break;
        }
        paused.set_fuel(2);
        assert_eq!(paused.run().unwrap(), VmStatus::Yielded);
    }
    assert_eq!(paused.ip(), *second_ip);
    assert_eq!(paused.last_yield_reason(), Some(VmYieldReason::Fuel));
    assert_eq!(paused.stack(), &[owner, Value::Float(2.0)]);
    paused.set_fuel(1_000);
    assert_eq!(paused.run().unwrap(), VmStatus::Halted);
    assert_eq!(paused.stack(), &[Value::Float(14.5)]);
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

#[test]
fn unpack_packed_three_locals_stages_live_reads_before_publishing() {
    assert_three_unpack_live_reads(
        "local t = table.pack(11, 22, 33); local t, b, c = table.unpack(t, 1, 3); return c",
        [11.0, 22.0, 33.0],
        33.0,
        47.5,
    );
}

fn assert_three_unpack_live_reads(source: &str, values: [f64; 3], initial: f64, updated: f64) {
    use crate::heap::{GuestClass, LuaHeap};
    use vm::OpCode::{Call, Ldloc, Stloc};

    assert_eq!(run_value(source), Value::Float(initial));
    let program = compile_source(source);
    let read = import_index(&program, NUMBER_READ_HOST);
    let code = decode_vmbc(&program.code);
    let reads = code.iter().enumerate().filter(|(_, (_, op, args))| {
        *op == Call && call_import(args) == read
    }).collect::<Vec<_>>();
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
    let published = code[*third + 2..].windows(2).filter(|w| w[0].1 == Ldloc && w[1].1 == Stloc).take(3).collect::<Vec<_>>();
    assert_eq!(published.iter().map(|w| &w[0].2).collect::<Vec<_>>(), stages.iter().collect::<Vec<_>>());
    let targets = published.iter().map(|w| &w[1].2).collect::<Vec<_>>();
    assert!(targets[0] != targets[1] && targets[0] != targets[2] && targets[1] != targets[2]);
    for (_, op, args) in &code[*first + 1..=*third] {
        assert!(*op != Stloc || !targets.contains(&args), "premature destination store");
    }

    let mut registry = HostFunctionRegistry::empty();
    host_owner::register(&mut registry).unwrap();
    let mut paused = (1..=96).find_map(|fuel| {
        let mut vm = Vm::new(program.clone());
        registry.bind_vm_cached(&mut vm).unwrap();
        host_owner::install(&mut vm, host_owner::Collection::Enabled).unwrap();
        vm.set_fuel_check_interval(1).unwrap();
        vm.set_fuel(fuel);
        (vm.run().unwrap() == VmStatus::Yielded && vm.ip() == code[*first].0).then_some(vm)
    }).expect("fuel stop at first read");
    let [owner, Value::Float(1.0)] = paused.stack() else { panic!("first read operands") };
    let owner = owner.clone();
    for (i, key) in [(*second, 2.0), (*third, 3.0)] {
        for _ in 0..64 {
            if paused.ip() == code[i].0 { break; }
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
        let GuestClass::Table(table) = heap.guest_class(&owner) else { panic!("expected issued table") };
        assert_eq!(heap.number_value(table, 3.0).unwrap(), Value::Float(values[2]));
        heap.set_number_scalar(table, 3.0, Value::Float(47.5)).unwrap();
    }
    assert_eq!(paused.locals()[usize::from(stages[0][0])], Value::Float(values[0]));
    assert_eq!(paused.locals()[usize::from(stages[1][0])], Value::Float(values[1]));
    paused.set_fuel(1_000);
    assert_eq!(paused.run().unwrap(), VmStatus::Halted);
    assert_eq!(paused.stack(), &[Value::Float(updated)]);
}

fn assert_live_number_read(source: &str, initial: f64) {
    use crate::heap::{GuestClass, LuaHeap};

    let program = compile_source(source);
    let read = import_index(&program, NUMBER_READ_HOST);
    let instructions = decode_vmbc(&program.code);
    let [(ip, _, args)] = instructions.iter().filter(|(_, op, args)| {
        *op == vm::OpCode::Call && call_import(args) == read
    }).collect::<Vec<_>>()[..] else { panic!("expected exactly one read call") };
    assert_eq!(args[2], 2);
    assert!(!program.constants.iter().any(|value| matches!(value, Value::Float(37.5))));
    if source == NUMBER_READ_FORWARDING {
        assert!(!program.constants.iter().any(|value| matches!(value, Value::Float(11.0))));
    }
    assert_eq!(run_value(source), Value::Float(initial));

    // Bind the included production owner so the test can access its private
    // heap type; the library's separately compiled type has a different TypeId.
    let mut registry = HostFunctionRegistry::empty();
    host_owner::register(&mut registry).unwrap();
    let mut paused = (1..=64).find_map(|fuel| {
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
    }).expect("yield immediately before the read call");
    assert_eq!(paused.call_depth(), 0);
    let [owner, Value::Float(1.0)] = paused.stack() else { panic!("read operands not staged") };
    let owner = owner.clone();
    {
        let mut host = paused.host_context();
        let heap = host.scope_state_mut::<LuaHeap>().unwrap();
        let GuestClass::Table(table) = heap.guest_class(&owner) else { panic!("expected issued table") };
        assert_eq!(heap.number_value(table, 1.0).unwrap(), Value::Float(initial));
        heap.set_number_scalar(table, 1.0, Value::Float(37.5)).unwrap();
    }
    paused.set_fuel(1_000);
    assert_eq!(paused.run().unwrap(), VmStatus::Halted);
    assert_eq!(paused.stack(), &[Value::Float(37.5)]);
}

#[test]
fn numeric_table_read_seal_rederives_the_written_key() {
    let source = NUMBER_READ_FORWARDING;
    let unit = analyzed(source);
    let draft = plan::plan(&unit, &catalog(), profile()).unwrap();
    let draft = plan::corrupt_draft(draft, plan::DraftCorruption::NumberReadMovesWriteToAnotherKey);
    let error = plan::validate_plan(&unit, &catalog(), profile(), draft).unwrap_err();
    let start = span_of(source, "local x = ") + 10;
    assert_eq!(error.phase, Phase::Validate);
    assert_eq!((error.span.start, error.span.end), (start, start + 4));
    assert_eq!(error.kind, PlanErrorKind::UnsupportedExpression { shape: "this key is missing at the read" });
}

#[test]
fn numeric_table_read_proof_rejects_a_rebinding_in_a_corrupted_draft() {
    let source = "local t = {}\nt[1] = 1\nlocal n = 0\nn = 1\nlocal x = t[1]\nreturn x\n";
    let unit = analyzed(source);
    let read = span_of(source, "local x = ") + 10;
    for fresh_table in [false, true] {
        let draft = plan::plan(&unit, &catalog(), profile()).unwrap();
        plan::validate_number_reads(&draft).unwrap();
        let draft = plan::corrupt_draft(
            draft,
            plan::DraftCorruption::NumberReadRebindsTable { fresh_table },
        );
        let error = plan::validate_number_reads(&draft).expect_err("the read lost its table entry");
        assert_eq!(error.phase, Phase::Validate);
        assert_eq!((error.span.start, error.span.end), (read, read + 4));
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "this key is missing at the read",
            }
        );
    }
}

#[test]
fn numeric_table_read_proof_refuses_numeric_looking_string_keys() {
    let source = "local t = {}\nt[1] = 1\nt[\"1\"] = 'x'\nlocal x = t[1]\nreturn x\n";
    let error = plan_error(source);
    let key = span_of(source, "\"1\"");
    assert_eq!(error.phase, Phase::Plan);
    assert_eq!((error.span.start, error.span.end), (key, key + 3));
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedExpression {
            shape: "numeric-looking string write key is not admitted with numeric table reads",
        }
    );
    assert_eq!(run_value(&source.replace("\"1\"", "\"name\"")), Value::Float(1.0));
}

#[test]
fn numeric_table_read_refuses_unproved_values_at_the_read() {
    let missing = "this key is missing at the read";
    let other = "this key holds a non-number at the read";
    let mixed = "not every path establishes a number at this key";
    for (prefix, key, shape) in [
        ("", "1", missing),
        ("t[1] = 3\nt[1] = nil\n", "1", missing),
        ("local i = 1\nwhile i < 1 do t[1] = i; i = i + 1 end\n", "1", missing),
        ("local i = 0\nwhile i < 3 do t[i] = i; i = i + 1 end\n", "3", missing),
        ("t[1] = 3\nlocal s = 'x'\nt[1] = s\n", "1", other),
        ("local u = newproxy(false)\nt[1] = u\n", "1", other),
        ("t[1] = {}\n", "1", other),
        ("if 0 < 1 then t[1] = 3 end\n", "1", mixed),
        ("t[1] = 3\nlocal i = 1\nt[i] = nil\n", "1", mixed),
        ("t[1] = 3\nlocal i = 1\n", "i", "a numeric table read requires a finite decimal literal key"),
        ("t[1] = 3\n", "1e999", "a numeric table read requires a finite decimal literal key"),
        ("t[1] = 3\n", "0x1", "a numeric table read requires a finite decimal literal key"),
        ("t[1] = 3\nlocal m = {}\nif 0 < 1 then setmetatable(t,m) end\n", "1", "the read table may have had a metatable set"),
        ("t[1] = 3\nlocal m = {}\nsetmetatable(t,m)\nsetmetatable(t,nil)\n", "1", "the read table may have had a metatable set"),
    ] {
        let read = format!("t[{key}]");
        let stem = format!("local t = {{}}\n{prefix}local x = ");
        let source = format!("{stem}{read}\nreturn x\n");
        let err = plan_error(&source);
        assert_eq!(err.phase, Phase::Plan);
        assert_eq!(err.kind, PlanErrorKind::UnsupportedExpression { shape }, "{source}");
        assert_eq!((err.span.start, err.span.end), (stem.len() as u32, (stem.len() + read.len()) as u32), "{source}");
    }
}

#[test]
fn numeric_table_read_refuses_other_positions_and_non_number_targets() {
    let position = "numeric table reads are only admitted in a local initializer or number-local assignment";
    for (tail, needle, expected) in [
        ("return t[1]", "t[1]", PlanErrorKind::UnsupportedExpression { shape: position }),
        ("return t[1] + 1", "t[1]", PlanErrorKind::UnsupportedExpression { shape: position }),
        ("local x = (t[1])", "t[1]", PlanErrorKind::UnsupportedExpression { shape: position }),
        ("if t[1] then end", "t[1]", PlanErrorKind::UnsupportedExpression { shape: position }),
        ("while t[1] < 2 do end", "t[1]", PlanErrorKind::UnsupportedExpression { shape: position }),
        ("local x = t[1] + 1", "t[1]", PlanErrorKind::UnsupportedExpression { shape: position }),
        ("return rawlen(t[1])", "t[1]", PlanErrorKind::UnsupportedExpression { shape: position }),
        ("t[2] = t[1]", "t[1]", PlanErrorKind::UnsupportedExpression { shape: position }),
        ("local x = g[1]", "g[1]", PlanErrorKind::UnsupportedExpression { shape: "a numeric table read requires a local initialized with {}" }),
        ("local s = 'x'\ns = t[1]", "s = t[1]", PlanErrorKind::UnsupportedTarget { shape: "string locals cannot be reassigned" }),
    ] {
        let prefix = "local t = {}\nt[1] = 1\n";
        let source = format!("{prefix}{tail}\n");
        let err = plan_error(&source);
        assert_eq!(err.kind, expected, "{source}");
        let start = prefix.len() as u32 + span_of(tail, needle);
        let width = if needle.starts_with("s = ") { 1 } else { needle.len() as u32 };
        assert_eq!((err.span.start, err.span.end), (start, start + width), "{source}");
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
fn numeric_for_tracks_exact_numeric_keys() {
    let source = "local t = {}; for i = 3, 1, -1 do t[i] = i end; local x = t[2]; return x";
    assert_eq!(run_value(source), Value::Float(2.0));
    let zero = source.replace("3, 1, -1", "1, 3, -1");
    assert_refusal(&zero, |error| {
        assert_eq!(error.span.start, span_of(&zero, "t[2]"));
        assert_eq!(error.kind, PlanErrorKind::UnsupportedExpression { shape: "this key is missing at the read" });
    });
}

#[test]
fn numeric_for_summarizes_only_taken_object_key_writes() {
    let source = "local o = {}; local k = {}; local v = {}; for i = 1, 2 do o[k] = v end; return rawget(o, k)";
    let zero = source.replace("1, 2", "2, 1");
    assert_eq!(run_value(&zero), Value::Null);
    let error = seal_refusal(source);
    assert_eq!(error.phase, Phase::Validate);
    assert_eq!(error.span.start, span_of(source, "rawget(o, k)"));
    assert_eq!(error.kind, PlanErrorKind::UnsupportedCall { shape: "rawget key may hold a table value" });
    let overwritten = source.replace("o[k] = v", "o[k] = v; o[k] = \"text\"");
    assert_eq!(run_value(&overwritten), Value::string("text"));
}

#[test]
fn bounded_while_rawget_summary_applies_only_executed_writes() {
    let source = "local o = {}\nlocal k = {}\nlocal v = {}\nlocal n = 0\nwhile n < 1 do\n  o[k] = v\n  n = n + 1\nend\nreturn rawget(o, k)\n";
    let zero = source.replace("local n = 0", "local n = 1");
    assert_eq!(run_value(&zero), Value::Null);
    let error = seal_refusal(source);
    assert_eq!(error.phase, Phase::Validate);
    assert_eq!(error.kind, PlanErrorKind::UnsupportedCall { shape: "rawget key may hold a table value" });
    let call = span_of(source, "rawget(o, k)");
    assert_eq!((error.span.start, error.span.end), (call, call + 12));

    let overwritten = source.replace("o[k] = v", "o[k] = v\n  o[k] = \"s\"");
    assert_eq!(run_value(&overwritten), Value::string("s"));
}

#[test]
fn bounded_while_refuses_a_second_counter_write_at_the_second_span() {
    let source = "local n = 0\nwhile n < 3 do n = n + 1\n  n = n + 1 end\nreturn n\n";
    assert_refusal(source, |error| {
        assert_eq!(error.phase, Phase::Plan);
        assert_eq!(error.kind, PlanErrorKind::UnsupportedStatement { shape: "while counter permits no other write" });
        let second = source.rfind("n = n + 1").unwrap() as u32;
        assert_eq!((error.span.start, error.span.end), (second, second + 9));
    });
}

#[test]
fn bounded_while_refuses_unproved_loops_at_the_offending_span() {
    let prefix = "local n = 0\n";
    let loop_stmt = "while n < 3 do n = n + 1 end";
    let cases = [
        (
            format!("{prefix}{loop_stmt}\nwhile n < 4 do n = n + 1 end"),
            "while n < 4 do n = n + 1 end",
            "second while",
        ),
        (
            format!("{prefix}do {loop_stmt} end"),
            loop_stmt,
            "top level",
        ),
        (
            format!("{prefix}if n < 3 then {loop_stmt} end"),
            loop_stmt,
            "top level",
        ),
        (
            format!("{prefix}while n <= 3 do n = n + 1 end"),
            "n <= 3",
            "condition",
        ),
        (format!("{loop_stmt}\n{prefix}"), "n", "earlier local"),
        (
            format!("local n = false\n{loop_stmt}"),
            "n",
            "boolean local",
        ),
        (format!("local n = 0 + 0\n{loop_stmt}"), "0 + 0", "start"),
        (format!("local n = 0.0\n{loop_stmt}"), "0.0", "start"),
        (format!("local n = 33\n{loop_stmt}"), "33", "start"),
        (
            format!("{prefix}local limit = 3\nwhile n < limit do n = n + 1 end"),
            "limit do",
            "limit",
        ),
        (
            format!("{prefix}while n < 3e0 do n = n + 1 end"),
            "3e0",
            "limit",
        ),
        (
            format!("{prefix}while n < 33 do n = n + 1 end"),
            "33",
            "limit",
        ),
        (
            format!("{prefix}while n < 3 do end"),
            "while n < 3 do end",
            "body",
        ),
        (
            format!("{prefix}while n < 3 do n = 1 end"),
            "1 end",
            "increment",
        ),
        (
            format!("{prefix}while n < 3 do n = n - 1 end"),
            "n - 1",
            "increment",
        ),
        (
            format!("{prefix}while n < 3 do n = n + 0 end"),
            "0 end",
            "increment",
        ),
        (
            format!("{prefix}while n < 3 do n = n + 1.0 end"),
            "1.0",
            "increment",
        ),
        (
            format!("{prefix}local m = 0\nwhile n < 3 do m = n + 1 end"),
            "while n < 3 do m = n + 1 end",
            "while body must contain exactly one counter assignment",
        ),
        (
            format!("{prefix}local m = 0\nwhile n < 3 do n = m + 1 end"),
            "m + 1",
            "counter",
        ),
        (
            format!("{prefix}while n < 3 do n = n + 1\nlocal m = 1 end"),
            "local m = 1",
            "local declaration in while body",
        ),
        (
            format!("{prefix}local t = {{}}\nwhile n < 3 do rawlen(t) end"),
            "rawlen(t)",
            "call in while body",
        ),
        (
            format!("{prefix}local t = {{}}\nwhile n < 3 do t[1] = n end"),
            "while n < 3 do t[1] = n end",
            "while body must contain exactly one counter assignment",
        ),
        (
            format!("{prefix}local t = {{}}\nwhile n < 3 do t.x = n end"),
            "t.x",
            "field target in while body",
        ),
        (
            format!("{prefix}local m = 0\nwhile n < 3 do n, m = 1, 2 end"),
            "n, m = 1, 2",
            "assignment width in while body",
        ),
        (
            format!("{prefix}while n < 3 do do n = n + 1 end end"),
            "do n = n + 1 end",
            "nested block in while body",
        ),
        (
            format!("{prefix}while n < 3 do if n < 2 then n = n + 1 end end"),
            "if n < 2 then n = n + 1 end",
            "nested block in while body",
        ),
        (
            format!("{prefix}while n < 3 do goto exit end\n::exit::"),
            "goto exit",
            "non-assignment statement in while body",
        ),
        (
            format!("{prefix}while n < 3 do break end"),
            "break",
            "break in while body",
        ),
        (
            format!("{prefix}while n < 3 do continue end"),
            "continue",
            "continue in while body",
        ),
        (
            format!("{prefix}while n < 3 do return n end"),
            "return n",
            "return in while body",
        ),
        (
            format!("{prefix}while n < 3 do while n < 2 do n = n + 1 end end"),
            "while n < 2",
            "nested loop in while body",
        ),
        (
            format!("{prefix}n = 1\n{loop_stmt}"),
            "n = 1",
            "other write",
        ),
        (
            format!("{prefix}{loop_stmt}\nn = 1"),
            "n = 1",
            "other write",
        ),
        (
            format!("{prefix}{loop_stmt}\nif n < 4 then do n = 1 end end"),
            "n = 1",
            "other write",
        ),
    ];
    for (source, offending, reason) in cases {
        assert_refusal(&source, |error| {
            let expected_start = if offending == "n" {
                span_of(&source, "while n") + "while ".len() as u32
            } else {
                span_of(&source, offending)
            };
            assert_eq!(error.span.start, expected_start, "{source}: {error}");
            assert!(error.to_string().contains(reason), "{source}: {error}");
        });
    }
}

#[test]
fn numeric_less_than_refuses_non_number_operands_at_their_spans() {
    for (prelude, operand, description) in [
        ("", "\"3\"", "a string"),
        ("local s = \"3\"\n", "s", "a string local"),
        ("", "true", "a boolean"),
        ("local b = true\n", "b", "a boolean local"),
        ("", "nil", "nil"),
        ("local z = nil\n", "z", "a nil local"),
        ("", "{}", "a table constructor"),
        ("local t = {}\n", "t", "a table local"),
        ("local u = newproxy(false)\n", "u", "a userdata local"),
        ("", "g", "a global name"),
        ("local t = {}\n", "rawlen(t)", "a call"),
        ("local t = {}\n", "t[1]", "an index"),
        ("local t = {}\n", "t.x", "a field expression"),
        ("", "-1", "a unary expression"),
        ("local n = 1\n", "(n)", "a parenthesized expression"),
        ("local n = 1\n", "n + 1", "a nested binary expression"),
    ] {
        for rhs in [false, true] {
            let guard = if rhs { format!("1 < {operand}") } else { format!("{operand} < 1") };
            let source = format!("{prelude}if {guard} then end\n");
            assert_refusal(&source, |error| {
                let PlanErrorKind::UnsupportedExpression { shape } = error.kind else {
                    panic!("{source}: {error}");
                };
                let expected = if operand == "t[1]" {
                    "numeric table reads are only admitted in a local initializer or number-local assignment".to_owned()
                } else {
                    format!("number operand is {description}")
                };
                assert_eq!(shape, expected, "{source}");
                let start = span_of(&source, &guard) + if rhs { 4 } else { 0 };
                assert_eq!((error.span.start, error.span.end), (start, start + operand.len() as u32), "{source}");
            });
        }
    }

    // The strict chunk refuses an ordinary function initializer before it
    // can plan the captured operand in that function's body.
    let captured = "local n = 1\nlocal f = function() if n < 3 then end end\n";
    assert_refusal(captured, |error| {
        assert_eq!(error.kind, PlanErrorKind::UnsupportedExpression { shape: "non-table local initializer" });
        assert_eq!(error.span.start, span_of(captured, "function()"));
    });
}

#[test]
fn numeric_less_than_admits_only_one_comparison_step() {
    for (guard, shape) in [
        ("n < 3 < 4", "if condition has more than one comparison"),
        ("n <= 3", "if condition does not support the <= operator"),
        ("n > 3", "if condition does not support the > operator"),
        ("n >= 3", "if condition does not support the >= operator"),
        ("n == 3", "if condition compares against a non-nil value"),
    ] {
        let source = format!("local n = 2\nif {guard} then end\nreturn n\n");
        let start = span_of(&source, guard);
        let end = start + guard.len() as u32;
        assert_refusal(&source, |error| {
            assert_eq!(error.kind, PlanErrorKind::UnsupportedExpression { shape });
            assert_eq!((error.span.start, error.span.end), (start, end));
        });
        let error = plan::seal_branch_structure(&analyzed(&source)).unwrap_err();
        assert_eq!(error.phase, Phase::Validate);
        assert_eq!(error.kind, PlanErrorKind::BranchCondition { shape });
        assert_eq!((error.span.start, error.span.end), (start, end));
    }
    for (guard, expected) in [("n < n", 4.0), ("3 < n", 5.0), ("2.5 < 4.1", 5.0)] {
        let source = format!("local n = 4\nif {guard} then n = n + 1 end\nreturn n\n");
        assert_eq!(run_value(&source), Value::Float(expected), "{source}");
    }
}

#[test]
fn numeric_less_than_is_not_a_value_expression() {
    for source in [
        "local n = 1 < 2\n",
        "local n = 1\nn = 1 < 2\n",
        "local t = {}\nt[1 < 2] = 3\n",
        "return 1 < 2\n",
    ] {
        assert_refusal(source, |error| {
            let start = span_of(source, "1 < 2");
            assert_eq!((error.span.start, error.span.end), (start, start + 5), "{source}: {error}");
        });
    }
}

#[test]
fn numeric_less_than_seal_checks_the_operand_class() {
    let source = "local s = \"x\"\nlocal n = 0\nif n < 3 then n = n + 1 end\nreturn n\n";
    let unit = analyzed(source);
    let draft = plan::plan(&unit, &catalog(), profile()).expect("the numeric control plans");
    let forged = plan::corrupt_draft(draft, plan::DraftCorruption::NumericLtOperandBinding(0));
    let error = plan::validate_plan(&unit, &catalog(), profile(), forged)
        .expect_err("a string local is not a numeric comparison operand");
    assert_eq!(error.phase, Phase::Validate);
    assert_eq!(error.kind, PlanErrorKind::UnsupportedExpression {
        shape: "comparison operand is not a number literal or a number local",
    });
    let start = span_of(source, "n < 3");
    assert_eq!((error.span.start, error.span.end), (start, start + 1));
}

#[test]
fn numeric_less_than_preserves_the_branch_body_call_site() {
    let source = "local t = {}\nif 0 < 3 then rawlen(t) end\nreturn next(t) == nil\n";
    let plan = planned(source);
    let [body_site, return_site] = plan.sites() else {
        panic!("expected only the body and return sites: {:?}", plan.sites());
    };
    assert_eq!(body_site.decision, plan::SiteDecision::Admit(BuiltinOp::RawLen));
    assert_eq!(body_site.span.start, span_of(source, "rawlen(t)"));
    assert_eq!(return_site.decision, plan::SiteDecision::Admit(BuiltinOp::NextIsEmpty));
    assert!(body_site.call < return_site.call);
    assert_eq!(plan.budget().host_calls, 4, "NewTable, RawLen, NextIsEmpty, ReturnScalar");
    assert_eq!(run_value(source), Value::Bool(true));
}

/// The body must live inside the branch, not be flattened into the parent
/// statement list: `emit_block`/`emit_stmt` append straight into `self.stmts`,
/// so a naive copy would emit an empty branch whose body runs unconditionally.
#[test]
fn one_armed_if_emits_the_body_inside_the_branch() {
    let source = "local t = {}\nif next(t) == nil then\n  local mode = {}\n  setmetatable(t, mode)\nend\nreturn rawlen(t)\n";
    let program = compile_source(source);
    assert!(
        program.script_functions.is_empty(),
        "this witness has one root region only"
    );
    let ops = decode_vmbc(&program.code);
    let brfalse = ops
        .iter()
        .filter(|(_, op, _)| *op == vm::OpCode::Brfalse)
        .map(|(ip, _, operands)| (*ip, jump_target(operands)))
        .collect::<Vec<_>>();
    let [(branch_ip, target)] = brfalse.as_slice() else {
        panic!("exactly one branch instruction, got {brfalse:?}");
    };
    let (branch_ip, target) = (*branch_ip, *target);
    assert!(
        target > branch_ip + 5,
        "the branch must skip a non-empty body: {branch_ip} -> {target}"
    );

    let set_metatable = import_index(&program, catalogs::SET_METATABLE);
    let sites = |import: usize| {
        ops.iter()
            .filter(|(_, op, operands)| *op == vm::OpCode::Call && call_import(operands) == import)
            .map(|(ip, _, _)| *ip)
            .collect::<Vec<_>>()
    };
    let inside = sites(set_metatable)
        .into_iter()
        .filter(|ip| *ip > branch_ip && *ip < target)
        .count();
    assert_eq!(inside, 1, "the body call is inside the branch");
    assert_eq!(
        sites(set_metatable).len(),
        1,
        "the body call is emitted exactly once"
    );

    // The body's allocation (`local mode = {}`) must also sit inside the
    // branch: `t`'s allocation precedes the condition, `mode`'s is the only
    // table construction between the branch and its target.
    let new_table = import_index(&program, catalogs::NEW_TABLE);
    let allocations = sites(new_table);
    assert_eq!(
        allocations
            .iter()
            .filter(|ip| **ip > branch_ip && **ip < target)
            .count(),
        1,
        "the body's allocation is inside the branch: {allocations:?}"
    );
    assert_eq!(
        allocations.len(),
        2,
        "t and mode are the only tables constructed"
    );

    // The condition and the terminal stay outside the branch.
    let next = import_index(&program, catalogs::NEXT);
    assert_eq!(
        sites(next).into_iter().filter(|ip| *ip < branch_ip).count(),
        1,
        "the condition is the last host call before the branch"
    );
    let raw_len = import_index(&program, catalogs::RAW_LEN);
    assert_eq!(
        sites(raw_len).len(),
        1,
        "the terminal raw_len call is emitted exactly once"
    );
    assert!(
        sites(raw_len).into_iter().all(|ip| ip > target),
        "the terminal call follows the whole branch"
    );
}

#[test]
fn two_armed_if_accepts_empty_arms_and_a_next_condition() {
    let source = "local t = {}\nlocal n = 0\nif next(t) == nil then n = n + 1 else end\nreturn n\n";
    let plan = planned(source);
    assert_eq!(plan.budget().call_sites, 1, "next is the only source call");
    run_program(compile_source(source), LuaCollection::Enabled, 1);

    let source = "local n = 0\nif n < 1 then else n = 1 end\nreturn n\n";
    run_program(compile_source(source), LuaCollection::Enabled, 0);
}

#[test]
fn two_armed_if_refuses_non_numeric_arm_statements() {
    for (stmt, shape) in [
        ("local other = {}", "local declaration in if/else arm"),
        ("setmetatable(t, t)", "call in if/else arm"),
        ("t[1] = t", "indexed assignment in if/else arm"),
        ("t.key = t", "field assignment in if/else arm"),
        ("if n < 1 then end", "nested if in if/else arm"),
        ("return n", "return in if/else arm"),
        ("n, n = 1, 2", "assignment width in if/else arm"),
    ] {
        for (then_arm, else_arm) in [(stmt, ""), ("", stmt)] {
            let source = format!("local t = {{}}\nlocal n = 0\nif n < 1 then\n{then_arm}\nelse\n{else_arm}\nend\nreturn n\n");
            assert_refusal(&source, |error| {
                assert_eq!(error.kind, PlanErrorKind::UnsupportedStatement { shape }, "{error}");
                assert_eq!(error.span.start, span_of(&source, stmt));
            });
        }
    }

    // Even a dominating discard does not permit calls in two-armed branches.
    let source = "local t = {}\nsetmetatable(t, t)\nif next(t) == nil then\nsetmetatable(t, t)\nelse\nsetmetatable(t, t)\nend\n";
    assert_refusal(source, |error| {
        assert_eq!(error.kind, PlanErrorKind::UnsupportedStatement { shape: "call in if/else arm" });
        assert_eq!(error.line, 4);
    });
}

#[test]
fn two_armed_if_seal_keeps_discard_ownership_arm_local() {
    let source = "local t = {}\nif next(t) == nil then\nsetmetatable(t, t)\nsetmetatable(t, nil)\nend\n";
    let error = corruption_error(source, plan::DraftCorruption::MoveIfDiscardToElse);
    assert_eq!(error.kind, PlanErrorKind::UnsupportedStatement { shape: "discarded value after an if body that owns the ignored slot" }, "{error}");
    assert_eq!(error.span.start, span_of(source, "setmetatable(t, nil)"));
}

#[test]
fn while_refuses_a_counter_write_in_else() {
    let source = "local n = 0\nif n < 0 then else n = 2 end\nwhile n < 3 do n = n + 1 end\nreturn n\n";
    assert_refusal(source, |error| {
        assert_eq!(error.kind, PlanErrorKind::UnsupportedStatement { shape: "while counter permits no other write" }, "{error}");
        assert_eq!(error.span.start, span_of(source, "n = 2"));
    });
}

#[test]
fn one_armed_if_refuses_elseif() {
    let with_elseif = "local t = {}\nif next(t) == nil then\n  local mode = {}\nelseif next(t) == nil then\n  local other = {}\nend\n";
    assert_refusal(with_elseif, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedStatement {
                shape: "if with elseif"
            },
            "{error}"
        );
        assert_eq!(error.span.start, span_of(with_elseif, "if next(t)"));
    });
}

#[test]
fn one_armed_if_refuses_a_condition_that_is_neither_nil_nor_numeric_comparison() {
    let prelude = "local t = {}\n";
    for (condition, shape) in [
        ("true", "if condition must be a numeric < or an == against nil"),
        ("t ~= nil", "if condition does not support the ~= operator"),
        ("1 ^ 2", "if condition uses a binary operator outside the supported comparisons"),
        ("1 + 2 + 3", "if condition has an unsupported chain of binary operators"),
        ("next(t)", "if condition must be a numeric < or an == against nil"),
    ] {
        let source = format!("{prelude}if {condition} then\n  local mode = {{}}\nend\n");
        assert_refusal(&source, |error| {
            assert_eq!(error.kind, PlanErrorKind::UnsupportedExpression { shape }, "{error}");
            assert_eq!(error.span.start, span_of(&source, condition), "{error}");
        });
    }

    // A comparison against nil whose left side is not `next` reaches the
    // nil-comparison guard rather than the shape guard.
    let rawlen = format!("{prelude}if rawlen(t) == nil then\n  local mode = {{}}\nend\n");
    assert_refusal(&rawlen, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedCall {
                shape: "requires an if condition of the form next(owner) == nil"
            },
            "{error}"
        );
        assert_eq!(error.span.start, span_of(&rawlen, "rawlen(t)"));
    });

    // `next` on something that is not a plan-local table.
    let literal = format!("{prelude}if next({{}}) == nil then\n  local mode = {{}}\nend\n");
    assert_refusal(&literal, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedCall {
                shape: "next requires one table local"
            },
            "{error}"
        );
        assert_eq!(error.span.start, span_of(&literal, "next({})"));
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

/// The shared ignored slot is declared where the first discarded value is
/// emitted, and an `if` body owns its own emit buffer. A later discarded value
/// on the fall-through path would then assign a slot that path never declared,
/// which Core refuses at compile time. The planner refuses it first so every
/// sealed plan still compiles.
#[test]
fn one_armed_if_refuses_a_body_that_owns_the_shared_ignored_slot() {
    let source = "local t = {}\nif next(t) == nil then\n  setmetatable(t, t)\nend\nrawlen(t)\n";
    assert_refusal(source, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedStatement {
                shape: "discarded value after an if body that owns the ignored slot"
            },
            "{error}"
        );
        assert_eq!(error.span.start, span_of(source, "rawlen(t)"));
    });

    // The neighbouring shape seals: with no later discarded value the slot's
    // declaration stays inside the branch, which is the only path that reads
    // it, so the plan compiles and runs.
    let sealed = "local t = {}\nlocal mode = {}\nif next(t) == nil then\n  setmetatable(t, mode)\nend\nreturn rawlen(t)\n";
    let plan = planned(sealed);
    assert_eq!(
        plan.budget().locals,
        3,
        "two bindings plus one ignored slot"
    );
    run_program(compile_source(sealed), LuaCollection::Enabled, 0);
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

#[test]
fn one_armed_if_seal_refuses_a_forged_else() {
    let source = "local n = 0\nif n < 1 then n = 1 end\nreturn n\n";
    let error = corruption_error(source, plan::DraftCorruption::AddEmptyElse);
    assert!(matches!(error.kind, PlanErrorKind::ShapeMismatch { .. }), "{error}");
    assert_eq!(error.span.start, span_of(source, "return n"));
}

/// The seal owns the branch boundary independently of the planner. This draft
/// moves the body's last statement to immediately after the `if` while every
/// declaration stays outside the branch, so node kinds, spans, call order and
/// every budget counter are unchanged. `build_draft` never produces this
/// draft; the test moves the statement through the same `DraftCorruption`
/// seam as the other negative controls. Only a boundary in the shape vectors
/// can tell the two positions apart.
#[test]
fn one_armed_if_seal_refuses_a_statement_moved_out_of_the_branch() {
    let source = "local t = {}\nlocal held = {}\nt[1] = held\nif next(t) == nil then\n  local mode = {}\n  setmetatable(t, mode)\n  t[2] = held\nend\nreturn rawlen(t)\n";

    // Control: untouched, the same source plans and seals.
    let unit = analyzed(source);
    let draft = plan::plan(&unit, &catalog(), profile()).expect("control draft");
    plan::validate_plan(&unit, &catalog(), profile(), draft).expect("control seals");

    let error = corruption_error(source, plan::DraftCorruption::MoveIfBodyTailAfterIf);
    let PlanErrorKind::ShapeMismatch {
        ast_shape,
        plan_shape,
    } = &error.kind
    else {
        panic!("expected the boundary to break the shape, got {error}");
    };
    assert!(
        ast_shape.starts_with("StmtAssign@"),
        "the AST still has the store inside the arm: {error}"
    );
    assert!(
        plan_shape.starts_with("BlockEnd@"),
        "the plan reports the branch end where the store now sits: {error}"
    );
    assert_eq!(
        error.span.start,
        span_of(source, "t[2] = held"),
        "the refusal points at the moved statement: {error}"
    );
}

/// The seal checks the arm structure from the AST alone. `build_draft` refuses
/// `else` and `elseif` before a draft exists, so the only way to exercise the
/// seal's own pass is to run the exact function `seal_draft` calls on the unit
/// it inspects. The planner's refusals keep their own messages; this proves
/// the seal would refuse the same shape without them.
#[test]
fn one_armed_if_seal_checks_arm_structure_on_the_ast() {
    let prelude = "local t = {}\n";

    // `elseif` is folded into the arm vector by the parser, so a second arm is
    // how the seal sees it.
    let with_elseif = format!(
        "{prelude}if next(t) == nil then\n  local mode = {{}}\nelseif next(t) == nil then\n  local other = {{}}\nend\n"
    );
    let error = plan::seal_branch_structure(&analyzed(&with_elseif))
        .expect_err("the seal accepted an elseif");
    assert_eq!(error.phase, Phase::Validate, "{error}");
    assert_eq!(
        error.kind,
        PlanErrorKind::BranchArmCount { arms: 2 },
        "{error}"
    );
    assert_eq!(
        error.span.start,
        span_of(&with_elseif, "if next(t)"),
        "{error}"
    );

    for prefix in ["", "do\n"] {
        let suffix = if prefix.is_empty() { "" } else { "end\n" };
        let source = format!("{prelude}{prefix}if next(t) == nil then else\nlocal other = {{}}\nend\n{suffix}");
        let error = plan::seal_branch_structure(&analyzed(&source))
            .expect_err("the seal admitted a local declaration in an else arm");
        assert_eq!(error.phase, Phase::Validate, "{error}");
        assert_eq!(error.kind, PlanErrorKind::UnsupportedStatement { shape: "local declaration in if/else arm" }, "{error}");
        assert_eq!(error.span.start, span_of(&source, "local other"), "{error}");
    }

    // A condition that is not a nil comparison and one that is not a direct
    // call are distinct refusals. `rawlen(t) == nil` is syntactically a call
    // compared against nil, so this form check admits it on purpose: proving
    // `rawlen` is not `next` is the site decision's job.
    for (condition, shape) in [
        ("true", "if condition must be a numeric < or an == against nil"),
        ("t == nil", "if condition is not a single direct call"),
        ("0 <= 3", "if condition does not support the <= operator"),
    ] {
        let source = format!("{prelude}if {condition} then\n  local mode = {{}}\nend\n");
        let error = plan::seal_branch_structure(&analyzed(&source)).unwrap_err();
        assert_eq!(
            error.kind,
            PlanErrorKind::BranchCondition { shape },
            "{condition}: {error}"
        );
        assert_eq!(error.span.start, span_of(&source, condition), "{error}");
    }

    // Either admitted condition may have an empty else, but not an elseif.
    for condition in ["next(t) == nil", "0 < 3"] {
        let witness = format!("{prelude}if {condition} then\nend\n");
        plan::seal_branch_structure(&analyzed(&witness)).expect("the witness keeps its arm");

        let source = format!("{prelude}if {condition} then else end\n");
        plan::seal_branch_structure(&analyzed(&source)).expect("empty else is admitted");

        let source = format!("{prelude}if {condition} then elseif {condition} then end\n");
        let error = plan::seal_branch_structure(&analyzed(&source)).unwrap_err();
        assert_eq!(error.phase, Phase::Validate);
        assert_eq!(error.kind, PlanErrorKind::BranchArmCount { arms: 2 }, "{source}");
        assert_eq!(error.span.start, span_of(&source, "if "));
    }
}

/// The producer bypasses `seal_draft` and keeps its own one-armed policy,
/// even for a prefix that would be admitted as an ordinary strict chunk.
#[test]
fn producer_prefix_else_is_refused_by_the_seal_not_the_planner() {
    // Two parameters route `seal_source` to `producer::seal`, not the
    // one-parameter userdata seal.
    let source = "local t = {}\nif next(t) == nil then else end\nlocal function produce(state, phase)\n  return state - phase, 99\nend\nlocal observed = produce(1, 2)\nreturn \"producer-prefix\"\n";
    let error = seal_refusal(source);
    assert_eq!(
        error.kind,
        PlanErrorKind::BranchElseBody,
        "the seal must refuse the unrepresented else instead of deferring to the planner: {error}"
    );
    assert_eq!(error.span.start, span_of(source, "if next(t)"), "{error}");

    // Control: the same prefix with one then arm and no else is representable
    // and seals, so the refusal is about the unrepresented else, not the `if`.
    let then_only = "local t = {}\nlocal held = {}\nif next(t) == nil then\n  t[1] = held\nend\nlocal function produce(state, phase)\n  return state - phase, 99\nend\nlocal observed = produce(1, 2)\nreturn \"producer-prefix\"\n";
    plan::seal_source(then_only, &catalog()).expect("the then-only prefix arm must seal");
}

/// The admitted neighbour of the refusal above: a table-local key with a
/// table-local value plans and validates as one indexed assignment whose three
/// operands are local references, and whose edge is the set-edge compiler call.
/// Nothing here goes through a RawGetObject site, so this pins the store shape
/// itself rather than a later rawget witness.
#[test]
fn table_keyed_store_with_a_table_value_plans_a_local_index_assign() {
    fn local_at(expr: &plan::ExprPlan, source: &str, needle: &str, binding: usize) {
        let plan::ExprPlan::Local {
            binding: actual,
            use_span,
            ..
        } = expr
        else {
            panic!("{needle}: not a local reference");
        };
        assert_eq!(*actual, binding, "{needle}: binding");
        assert_eq!(
            use_span.start,
            span_of(source, needle),
            "{needle}: use site"
        );
    }

    let source = "local weak = {}\nlocal other = {}\nweak[other] = weak\n";
    let plan = planned(source);
    let mut stores = plan.chunk().stmts.iter().filter_map(|stmt| match stmt {
        plan::PlanStmt::Assign {
            span,
            target,
            value,
            edge,
        } => Some((*span, target, value, *edge)),
        _ => None,
    });
    let (span, target, value, edge) = stores.next().expect("one indexed assignment");
    assert!(stores.next().is_none(), "exactly one indexed assignment");
    assert_eq!(span.start, span_of(source, "weak[other]"), "the store");

    let plan::TargetPlan::Index {
        span: target_span,
        table,
        key,
    } = target
    else {
        panic!("the store target is not an index");
    };
    assert_eq!(target_span.start, span_of(source, "weak[other]"));
    local_at(table, source, "weak[other]", 0);
    local_at(key, source, "other]", 1);
    local_at(value, source, "weak\n", 0);

    let call = plan
        .calls()
        .iter()
        .find(|call| call.id == edge)
        .expect("the store edge is a planned host call");
    assert_eq!(
        call.origin,
        plan::HostOrigin::Compiler(plan::CompilerOp::SetEdge),
        "the store is one set-edge call"
    );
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

#[test]
fn catalog_absence_and_schema_decoys_refuse_without_fallback() {
    let rawlen_at = span_of(FIXTURE_SOURCE, "rawlen(weak)");

    assert_catalog_refusal(catalogs::CatalogVariant::MissingRawLen, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::MissingCatalogEntry {
                name: catalogs::RAW_LEN.to_string()
            },
            "{error}"
        );
        assert_eq!(error.span.start, rawlen_at);
    });

    assert_catalog_refusal(catalogs::CatalogVariant::RawLenWrongArity, |error| {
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
    assert_catalog_refusal(catalogs::CatalogVariant::RawLenWrongReturn, |error| {
        assert!(
            matches!(
                error.kind,
                PlanErrorKind::CatalogSchemaMismatch { ref name, .. } if name == catalogs::RAW_LEN
            ),
            "{error}"
        );
        assert_eq!(error.span.start, rawlen_at);
    });

    assert_catalog_refusal(catalogs::CatalogVariant::DuplicateRawLen, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::DuplicateCatalogIdentity {
                name: catalogs::RAW_LEN.to_string()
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

    let first_program = compile_fixture();
    let second_program = compile_fixture();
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
    let compiled = compile_fixture();
    let mut vm = bind_program(compiled.program, LuaCollection::Enabled);

    fn snapshot(vm: &mut Vm) -> (usize, Vec<Value>, usize) {
        (
            vm.ip(),
            vm.stack().to_vec(),
            vm.host_context().resource_count(),
        )
    }
    let before = snapshot(&mut vm);
    assert_eq!(before, (0, Vec::new(), 0));
    let [op, lo, hi, 0, ..] = vm.program().code.as_slice() else {
        panic!("missing entry call")
    };
    assert_eq!(*op, vm::OpCode::Call as u8);
    let import = usize::from(u16::from_le_bytes([*lo, *hi]));
    assert_eq!(vm.program().imports[import].name, catalogs::NEW_TABLE);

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
    assert_eq!(after_first.2, 1, "one entry table was published");

    vm.set_fuel(1_000_000);
    assert_eq!(vm.run().expect("refueled run"), VmStatus::Halted);
    assert!(vm.ip() > paused.0, "refuel did not advance IP");
    assert_eq!(
        vm.stack(),
        &[Value::Float(1.0)],
        "guest result is only accepted after Halted"
    );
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
        strict_lua_compile_options().unwrap(),
    )
    .expect("root-cap witness compiles")
    .program;
    run_program(program, LuaCollection::Enabled, 0);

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
    let draft = plan::plan(&unit, &catalog(), profile())
        .expect("a scalar local initializer is admitted");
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

/// The validator must notice a live userdata on its own, not rely on the
/// planner's source-time refusal. The visible set is checked *before* the
/// table-class filter, so a forged draft that gives a live collection root the
/// userdata class is refused with `WrongRoots`; filtering first would drop the
/// handle and leave the branch unable to fire.
#[test]
fn collection_roots_refuse_a_forged_visible_userdata() {
    use plan::DraftCorruption::VisibleUserdataRoot;
    let source =
        "local a = {}\ncollectgarbage('collect')\nlocal u = newproxy(false)\nreturn rawlen(a)\n";
    assert!(
        plan::seal_source(source, &catalog()).is_ok(),
        "the control seals while the handle is declared after the collection"
    );

    let unit = analyzed(source);
    let draft = plan::plan(&unit, &catalog(), profile()).expect("the control plans");
    let forged = plan::corrupt_draft(draft, VisibleUserdataRoot);
    let error = plan::validate_plan(&unit, &catalog(), profile(), forged)
        .expect_err("a visible userdata root must not seal");
    assert_eq!(error.phase, Phase::Validate, "{error}");
    assert_eq!(error.kind, PlanErrorKind::WrongRoots { site: 0 }, "{error}");
    let moved = span_of(source, "return rawlen(a)");
    assert_eq!(
        (error.span.start, error.span.end),
        (moved, moved + 16),
        "{error}"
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

/// The subset admits a number-to-number store only. Each refusal names the
/// target's declared class, and a value that is not a decimal number literal
/// names the class it carries; `n = n` is the alias the subset never admits.
#[test]
fn name_assignment_only_admits_a_decimal_number_literal_into_a_number_local() {
    let alias = "local n = 1\nn = n\nreturn n\n";
    assert_refusal(alias, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "number local assignment value must be a decimal number literal, not a number local"
            },
            "{error}"
        );
        assert_eq!(error.span.start, span_of(alias, "n\nreturn"), "{error}");
    });

    let string = "local n = 1\nn = \"s\"\nreturn n\n";
    assert_refusal(string, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "number local assignment value must be a decimal number literal, not a string"
            },
            "{error}"
        );
        assert_eq!(error.span.start, span_of(string, "\"s\""), "{error}");
    });

    let table = "local t = {}\nt = 1\n";
    assert_refusal(table, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedTarget {
                shape: "table local is not a number assignment target"
            },
            "{error}"
        );
        assert_eq!(error.span.start, span_of(table, "t = 1"), "{error}");
    });

    let userdata = "local u = newproxy(false)\nu = 1\n";
    assert_refusal(userdata, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedTarget {
                shape: "userdata local is not a number assignment target"
            },
            "{error}"
        );
        assert_eq!(error.span.start, span_of(userdata, "u = 1"), "{error}");
    });

    for (source, shape) in [
        (
            "local s = \"x\"\ns = 1\n",
            "string locals cannot be reassigned",
        ),
        (
            "local b = true\nb = 1\n",
            "boolean local is not a number assignment target",
        ),
        (
            "local z = nil\nz = 1\n",
            "nil local is not a number assignment target",
        ),
    ] {
        assert_refusal(source, |error| {
            assert_eq!(
                error.kind,
                PlanErrorKind::UnsupportedTarget { shape },
                "{error}"
            );
        });
    }

    // A string local is still not a return value: only a number local is. The
    // return rule names the position instead of reaching the call path.
    let returns_string = "local s = \"x\"\nreturn s\n";
    assert_refusal(returns_string, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "non-call return value"
            },
            "{error}"
        );
        assert_eq!(error.span.start, span_of(returns_string, "s\n"), "{error}");
    });
}

/// A single `+` over two number literals is a real operator node, not a folded
/// constant: the ledger counts statement, operator and both literals, and the
/// IR keeps `Expr::Add` over two constants.
#[test]
fn literal_addition_plans_an_operator_node_and_runs() {
    // The delta is exactly the operator: a lone literal is (2,2).
    let literal = planned("local total = 1\n");
    assert_eq!(
        (literal.budget().ast_nodes, literal.budget().plan_nodes),
        (2, 2)
    );
    assert_eq!(literal.budget().instructions, 1);

    let bare = "local total = 1 + 2\n";
    let plan = planned(bare);
    assert_eq!(
        (plan.budget().ast_nodes, plan.budget().plan_nodes),
        (4, 4),
        "statement, operator and both literals descend one-to-one"
    );
    assert_eq!(plan.budget().instructions, 1, "one local declaration");
    assert_eq!(plan.budget().host_calls, 0, "an addition is native IR");
    assert_eq!(plan.budget().call_sites, 0);

    let source = "local total = 1 + 2\nreturn total\n";
    let plan = planned(source);
    assert_eq!((plan.budget().ast_nodes, plan.budget().plan_nodes), (6, 6));
    assert_eq!(plan.budget().instructions, 2);
    assert_eq!(
        plan.budget().host_calls,
        1,
        "the only host call is the return's ReturnScalar"
    );

    let [plan::PlanStmt::Local { value, .. }, plan::PlanStmt::Return { .. }] =
        plan.chunk().stmts.as_slice()
    else {
        panic!("unexpected plan for `local total = 1 + 2`: {:?}", plan.chunk());
    };
    let plan::ExprPlan::BinaryAdd { span, lhs, rhs } = value else {
        panic!("a literal folded over the operator: {value:?}");
    };
    let start = span_of(source, "1 + 2");
    assert_eq!((span.start, span.end), (start, start + 5), "the chain span");
    assert!(
        matches!(lhs.as_ref(), plan::ExprPlan::Number { span, value } if *value == 1.0 && span.start == start),
        "{lhs:?}"
    );
    assert!(
        matches!(rhs.as_ref(), plan::ExprPlan::Number { span, value } if *value == 2.0 && span.start == start + 4),
        "{rhs:?}"
    );

    let ir = emit::emit(&plan).expect("emit the addition");
    let vm::Stmt::Let { expr, .. } = &ir.stmts[0] else {
        panic!("unexpected IR: {:?}", ir.stmts);
    };
    let vm::Expr::Add(lhs, rhs) = expr else {
        panic!("expected one Expr::Add, got {expr:?}");
    };
    assert!(
        matches!(**lhs, vm::Expr::Float(value) if value == 1.0)
            && matches!(**rhs, vm::Expr::Float(value) if value == 2.0),
        "literal operands stay two constants: {expr:?}"
    );

    assert_eq!(run_value(source), Value::Float(3.0));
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

    let [plan::PlanStmt::Local { .. }, set, plan::PlanStmt::Return { .. }] =
        plan.chunk().stmts.as_slice()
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

/// Every operand class other than a decimal literal or a number local is
/// refused at the operand's own span, naming the class it carries.
///
/// A `String` operand is the one that matters most: Core's `binary_add_op` has
/// a `(String, String)` arm that concatenates, so `"1" + "2"` would succeed
/// with `"12"`. The userdata local is refused because the emitter would turn
/// its handle into a float.
#[test]
fn addition_refuses_every_operand_class_at_the_operand_span() {
    let cases: [(&str, &str, &str); 13] = [
        (
            "local total = \"x\" + 1\n",
            "\"x\" + 1",
            "number operand is a string",
        ),
        (
            "local s = \"x\"\nlocal total = s + 1\n",
            "s + 1",
            "number operand is a string local",
        ),
        (
            "local total = true + 1\n",
            "true + 1",
            "number operand is a boolean",
        ),
        (
            "local b = true\nlocal total = b + 1\n",
            "b + 1",
            "number operand is a boolean local",
        ),
        (
            "local total = nil + 1\n",
            "nil + 1",
            "number operand is nil",
        ),
        (
            "local z = nil\nlocal total = z + 1\n",
            "z + 1",
            "number operand is a nil local",
        ),
        (
            "local total = {} + 1\n",
            "{} + 1",
            "number operand is a table constructor",
        ),
        (
            "local t = {}\nlocal total = t + 1\n",
            "t + 1",
            "number operand is a table local",
        ),
        (
            "local u = newproxy(false)\nlocal total = u + 1\n",
            "u + 1",
            "number operand is a userdata local",
        ),
        (
            "local total = g + 1\n",
            "g + 1",
            "number operand is a global name",
        ),
        (
            "local weak = {}\nlocal total = rawlen(weak) + 1\n",
            "rawlen(weak) + 1",
            "number operand is a call",
        ),
        (
            "local t = {}\nlocal total = t[1] + 1\n",
            "t[1] + 1",
            "numeric table reads are only admitted in a local initializer or number-local assignment",
        ),
        (
            "local total = -1 + 1\n",
            "-1 + 1",
            "number operand is a unary expression",
        ),
    ];
    for (source, needle, shape) in cases {
        assert_refusal(source, |error| {
            assert_eq!(
                error.kind,
                PlanErrorKind::UnsupportedExpression { shape },
                "{source}: {error}"
            );
            assert_eq!(
                error.span.start,
                span_of(source, needle),
                "{source}: the refusal must sit at the operand"
            );
        });
    }

    // A captured name needs a function body, and this planner never plans one:
    // the function expression is refused where it is installed, before the `+`
    // inside it can be planned. The operand arm still names it for the seal,
    // which re-derives the class from a draft it did not build.
    let captured = "local n = 1\nlocal f = function() return n + 1 end\n";
    assert_refusal(captured, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "non-table local initializer"
            },
            "{error}"
        );
        assert_eq!(error.span.start, span_of(captured, "function()"), "{error}");
    });
}

/// A longer chain has no prefix span, unadmitted operators still fail,
/// and the right-associative spine is a different node.
#[test]
fn numeric_arithmetic_refuses_other_chain_shapes() {
    for (source, needle, shape) in [
        (
            "local total = 1 + 2 + 3\nreturn total\n",
            "1 + 2 + 3",
            "binary chain with more than one operator",
        ),
        (
            "local total = 1 * 2\nreturn total\n",
            "1 * 2",
            "binary chain operator is not addition or subtraction",
        ),
        (
            "local total = 1 - 2 + 3\nreturn total\n",
            "1 - 2 + 3",
            "binary chain with more than one operator",
        ),
        (
            "local total = 1 + 2 * 3\nreturn total\n",
            "2 * 3",
            "number operand is a nested binary expression",
        ),
        (
            "local total = (1) + 2\nreturn total\n",
            "(1) + 2",
            "number operand is a parenthesized expression",
        ),
    ] {
        assert_refusal(source, |error| {
            assert_eq!(
                error.kind,
                PlanErrorKind::UnsupportedExpression { shape },
                "{source}: {error}"
            );
            assert_eq!(error.span.start, span_of(source, needle), "{source}");
        });
    }

    let concat = "local total = 1 .. 2\nreturn total\n";
    assert_refusal(concat, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "string concatenation requires two proven strings; numeric coercion is not admitted"
            },
            "{error}"
        );
        let start = span_of(concat, "1 .. 2");
        assert_eq!((error.span.start, error.span.end), (start, start + 1));
    });
    let pow = "local total = 1 ^ 2\nreturn total\n";
    assert_refusal(pow, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "right-associative binary operator"
            },
            "{error}"
        );
        assert_eq!(error.span.start, span_of(pow, "1 ^ 2"), "{error}");
    });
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

/// The ledger must be able to tell the operator from a literal at the same
/// span, because the AST fallback `AstOther("expr")` could not.
#[test]
fn a_literal_cannot_impersonate_the_operator_node() {
    let source = "local n = 1 + 2\nreturn n\n";
    let shape = plan::ast_chunk_shape(source).expect("ast shape");
    let operator = span_of(source, "1 + 2");
    assert_eq!(
        shape[1],
        (
            "ExprBinaryAdd".to_string(),
            operator,
            operator + "1 + 2".len() as u32
        ),
        "the operator is its own ledger entry at the chain span: {shape:?}"
    );
    assert!(
        !shape
            .iter()
            .any(|(kind, start, _)| kind.starts_with("ExprNumber") && *start == operator + 2),
        "the right operand keeps its own span and kind: {shape:?}"
    );
    assert!(
        shape[2].0.starts_with("ExprNumber("),
        "the left operand follows the operator: {shape:?}"
    );
    assert_eq!(shape[2].1, operator);
    assert!(shape[3].0.starts_with("ExprNumber("));
    assert!(shape[3].1 > operator, "the operands stay in source order");

    // A literal-only program never produces an operator entry at any span, so
    // no literal shape can stand in for one.
    assert!(
        plan::ast_chunk_shape("local n = 1\nreturn n\n")
            .expect("ast shape")
            .iter()
            .all(|(kind, ..)| kind != "ExprBinaryAdd")
    );
}

/// A return observes a number local or a call; an addition is neither.
#[test]
fn returning_an_addition_is_refused_as_a_non_call_return_value() {
    let source = "local n = 1\nreturn n + 1\n";
    assert_refusal(source, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "non-call return value"
            },
            "{error}"
        );
        assert_eq!(error.span.start, span_of(source, "n + 1"), "{error}");
    });
}

/// A return observes a number local or a call. Every other name class is
/// refused at the returned name itself, without reaching the call path's
/// diagnostic.
#[test]
fn returning_a_non_number_local_is_refused_as_a_non_call_return_value() {
    let cases = [
        ("local s = \"x\"\nreturn s\n", "return s"),
        ("local b = true\nreturn b\n", "return b"),
        ("local z = nil\nreturn z\n", "return z"),
        ("local u = newproxy(false)\nreturn u\n", "return u"),
    ];
    for (source, needle) in cases {
        assert_refusal(source, |error| {
            assert_eq!(
                error.kind,
                PlanErrorKind::UnsupportedExpression {
                    shape: "non-call return value"
                },
                "{source}: {error}"
            );
            assert_eq!(
                error.span.start,
                span_of(source, needle) + "return ".len() as u32,
                "{source}: the refusal must sit on the returned name"
            );
        });
    }
}

/// The seal must not read a `Local` return value as a number just because the
/// planner only ever builds one from a number local. The host's
/// `return_scalar` answers a string too and the operand's schema is `Unknown`,
/// so nothing outside the plan says which class came back: the seal needs its
/// own class check, not just the use-site identity check that follows it.
#[test]
fn forged_return_of_a_string_local_is_refused_by_the_seal() {
    use plan::DraftCorruption::ReturnLocalClass;

    let source = "local s = \"x\"\nlocal n = 1\nreturn n\n";
    assert!(
        plan::seal_source(source, &catalog()).is_ok(),
        "the control returns the number local"
    );
    let unit = analyzed(source);
    let draft = plan::plan(&unit, &catalog(), profile()).expect("the control plans");
    let forged = plan::corrupt_draft(draft, ReturnLocalClass(0));
    let error = plan::validate_plan(&unit, &catalog(), profile(), forged)
        .expect_err("a string local must not seal as a return value");
    assert_eq!(error.phase, Phase::Validate, "{error}");
    assert_eq!(
        error.kind,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "number local or call return value".into(),
            plan_shape: "ScalarLocal(String)".into(),
        },
        "{error}"
    );
    let returned = span_of(source, "return n") + 7;
    assert_eq!(
        (error.span.start, error.span.end),
        (returned, returned + 1),
        "the refusal sits on the returned value: {error}"
    );
}

/// A bare decimal return is a native constant plus exactly one compiler call.
/// No source site, no alternate host read and no second value path may appear.
#[test]
fn terminal_decimal_literal_has_only_the_scalar_return_call() {
    use plan::DraftCorruption::TerminalDecimalPayload;
    use plan::{CompilerOp, HostOrigin};

    let source = "return 42";
    let sealed = planned(source);
    assert!(
        sealed.sites().is_empty(),
        "a number token is not a source call"
    );
    assert_eq!(sealed.calls().len(), 1, "{:?}", sealed.calls());
    assert_eq!(
        sealed.calls()[0].origin,
        HostOrigin::Compiler(CompilerOp::ReturnScalar),
        "the only call is the scalar return"
    );
    assert_eq!(sealed.calls()[0].target.name, catalogs::RETURN_SCALAR);
    assert_eq!(
        (sealed.calls()[0].span.start, sealed.calls()[0].span.end),
        (0, 9),
        "the call sits on the terminal statement"
    );
    assert_eq!(sealed.budget().host_calls, 1);
    assert_eq!(sealed.budget().call_sites, 0);

    let program = compile_source(source);
    assert_eq!(
        program
            .imports
            .iter()
            .map(|import| import.name.as_str())
            .collect::<Vec<_>>(),
        [catalogs::RETURN_SCALAR]
    );
    let instructions = decode_vmbc(&program.code);
    let calls = instructions
        .iter()
        .filter(|(_, op, _)| *op == vm::OpCode::Call)
        .map(|(_, _, args)| (call_import(args), usize::from(args[2])))
        .collect::<Vec<_>>();
    assert_eq!(
        calls,
        [(0, 1)],
        "exactly one one-argument ReturnScalar call: {instructions:?}"
    );
    assert_eq!(run_value(source), Value::Float(42.0));

    // The seal must prove the payload, not only the number node kind. A draft
    // that keeps the token's span and kind but carries another binary64 is
    // refused at the intended decimal return check, before the shape ledger
    // can answer with a generic number-kind mismatch.
    let unit = analyzed(source);
    let control = plan::plan(&unit, &catalog(), profile()).expect("the control plans");
    plan::validate_plan(&unit, &catalog(), profile(), control).expect("the control seals");
    let forged = plan::corrupt_draft(
        plan::plan(&unit, &catalog(), profile()).expect("a second control plans"),
        TerminalDecimalPayload(43.0f64.to_bits()),
    );
    let error = plan::validate_plan(&unit, &catalog(), profile(), forged)
        .expect_err("a different payload at the same token must not seal");
    assert_eq!(error.phase, Phase::Validate, "{error}");
    assert_eq!(
        error.kind,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "finite decimal number literal return value".into(),
            plan_shape: format!("planned payload 43.0 bits {:#x}", 43.0f64.to_bits()),
        },
        "{error}"
    );
    let token = span_of(source, "42");
    assert_eq!(
        (error.span.start, error.span.end),
        (token, token + 2),
        "the refusal sits on the returned token: {error}"
    );
}

/// The token's own span, decimal kind and binary64 bits are what the position
/// admits. Every other numeric spelling and every non-finite conversion stays
/// outside it, and the seal re-reads the token kind so a forged draft cannot
/// substitute a non-decimal spelling at the same bytes.
#[test]
fn terminal_decimal_literal_stays_within_its_source_shape() {
    let source = "return 42";
    let sealed = planned(source);
    let [plan::PlanStmt::Return { value, .. }] = sealed.chunk().stmts.as_slice() else {
        panic!("unexpected plan shape: {:?}", sealed.chunk());
    };
    let plan::ExprPlan::Number {
        span,
        value: planned_value,
    } = value
    else {
        panic!("expected the number variant: {value:?}");
    };
    assert_eq!(
        (span.start, span.end),
        (7, 9),
        "the planned value keeps the token's own span"
    );
    assert_eq!(
        planned_value.to_bits(),
        42.0f64.to_bits(),
        "the planned value keeps the token's binary64 payload"
    );
    assert_eq!(
        plan::ast_chunk_shape(source).expect("ast shape"),
        [
            ("StmtReturn".to_string(), 0, 9),
            (format!("ExprNumber({})", 42.0f64.to_bits()), 7, 9),
        ],
        "the ledger carries the statement span and the token span and bits"
    );

    // An addition or multiplication is not a return value here, and the
    // whole operator expression is refused as one.
    for (source, operator) in [("return 1 + 1", "1 + 1"), ("return 42 * 2", "42 * 2")] {
        let error = seal_refusal(source);
        let start = span_of(source, operator);
        assert_eq!(error.phase, Phase::Plan, "{source}: {error}");
        assert_eq!(
            (error.span.start, error.span.end),
            (start, start + operator.len() as u32),
            "{source}: {error}"
        );
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "non-call return value",
            },
            "{source}: {error}"
        );
    }

    // Parentheses, unary spelling and every non-decimal or cdata suffix kind
    // stay on the existing call path and refuse at the whole expression.
    for (source, expression) in [
        ("return (42)", "(42)"),
        ("return -42", "-42"),
        ("return 1LL", "1LL"),
        ("return 0b11", "0b11"),
        ("return 0x10", "0x10"),
        ("return 0x1p1", "0x1p1"),
        ("return 1.5i", "1.5i"),
    ] {
        let error = seal_refusal(source);
        let start = span_of(source, expression);
        assert_eq!(error.phase, Phase::Plan, "{source}: {error}");
        assert_eq!(
            (error.span.start, error.span.end),
            (start, start + expression.len() as u32),
            "{source}: {error}"
        );
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedCall {
                shape: "non-chain call expression",
            },
            "{source}: {error}"
        );
    }

    // A decimal exponent that overflows binary64 reaches the same token but
    // cannot be returned: the new position is admitted only when finite.
    for (source, literal) in [("return 1e400", "1e400"), ("return 1e999", "1e999")] {
        let error = seal_refusal(source);
        let start = span_of(source, literal);
        assert_eq!(error.phase, Phase::Plan, "{source}: {error}");
        assert_eq!(
            (error.span.start, error.span.end),
            (start, start + literal.len() as u32),
            "{source}: {error}"
        );
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "non-finite number literal",
            },
            "{source}: {error}"
        );
    }

    // Width and placement are the statement rules around the new value shape.
    for (source, needle, shape) in [
        ("return 1, 2", "return 1, 2", "return width"),
        ("do return 42 end", "return 42", "return inside do"),
    ] {
        let error = seal_refusal(source);
        let start = span_of(source, needle);
        assert_eq!(error.phase, Phase::Plan, "{source}: {error}");
        assert_eq!(
            (error.span.start, error.span.end),
            (start, start + needle.len() as u32),
            "{source}: {error}"
        );
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedStatement { shape },
            "{source}: {error}"
        );
    }

    // A unit whose bytes spell a signed-64 token over the same statement and
    // value spans must not seal a decimal draft. Every plan node, span, call
    // and budget counter is unchanged; only the re-read token kind differs, so
    // the shape ledger's coalesced number entry cannot be the check that
    // answers.
    let control = "return 4e1";
    let changed = "return 1LL";
    let unit = analyzed(control);
    let changed_unit = analyzed(changed);
    let draft = plan::plan(&unit, &catalog(), profile()).expect("the decimal control plans");
    let forged = plan::retarget_terminal_decimal_draft(draft, &changed_unit);
    let error = plan::validate_plan(&changed_unit, &catalog(), profile(), forged)
        .expect_err("a cdata token at the same bytes must not seal");
    assert_eq!(error.phase, Phase::Validate, "{error}");
    assert_eq!(
        error.kind,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "finite decimal number literal return value".into(),
            plan_shape: "Signed64 numeric token".into(),
        },
        "{error}"
    );
    assert_eq!(
        (error.span.start, error.span.end),
        (7, 10),
        "the refusal sits on the substituted token: {error}"
    );
}

/// `local b = a` copies a binding instead of installing a fresh value, and the
/// public path refuses it at the alias before any draft exists.
#[test]
fn local_alias_initializer_is_refused_at_the_alias() {
    let source = "local a = 1\nlocal b = a\n";
    assert_refusal(source, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "local initializer aliases another local"
            },
            "{error}"
        );
        let start = span_of(source, "a\n");
        assert_eq!((error.span.start, error.span.end), (start, start + 1), "{error}");
    });
}

/// The seal must refuse the same initializer shape without trusting the
/// planner to have done so: the declaration walk re-derives the class from the
/// initializer and reports the declaration mismatch at the aliasing statement.
#[test]
fn forged_alias_initializer_is_refused_by_the_seal() {
    let control = "local a = 1\nlocal b = 2\nreturn b\n";
    let unit = analyzed(control);
    let draft = plan::plan(&unit, &catalog(), profile()).expect("the control plans");
    let forged = plan::corrupt_draft(draft, plan::DraftCorruption::AliasInitializer);
    let error = plan::validate_plan(&unit, &catalog(), profile(), forged)
        .expect_err("an alias initializer must not validate");
    assert_eq!(error.phase, Phase::Validate, "{error}");
    assert_eq!(
        error.kind,
        PlanErrorKind::LocalDeclarationMismatch { binding: 1 },
        "{error}"
    );
    assert_eq!(
        error.span.start,
        span_of(control, "local b = 2"),
        "the refusal sits on the declaration that aliases: {error}"
    );
}

/// The witness cannot be folded: 42 appears nowhere in the source, and dropping
/// either operator leaves 41. The artifact therefore carries two real `Add`
/// instructions, one per operator.
#[test]
fn repeated_addition_halts_with_42_and_two_real_add_instructions() {
    let source = "local n = 1\nn = n + 1\nn = n + 40\nreturn n\n";
    assert!(
        !source.contains("42"),
        "the expected value must not appear in the source"
    );
    assert_eq!(run_value(source), Value::Float(42.0));

    let plan = planned(source);
    assert_eq!(
        (plan.budget().ast_nodes, plan.budget().plan_nodes),
        (14, 14),
        "two statements' worth of operator nodes, no folding"
    );
    assert_eq!(plan.budget().instructions, 4);
    assert_eq!(plan.budget().host_calls, 1);

    let program = compile_source(source);
    let adds = decode_vmbc(&program.code)
        .into_iter()
        .filter(|(_, op, _)| *op == vm::OpCode::Add)
        .count();
    assert_eq!(adds, 2, "one real add per written operator");
}

#[test]
fn subtraction_runs_as_native_bytecode_inside_and_outside_while() {
    let source = "local base = 11\nlocal total = base - 1\nlocal n = 0\nwhile n < 3 do\n  n = n + 1\n  total = total - 1.5\nend\nreturn total\n";
    let zero_trip = source.replace("local n = 0", "local n = 3");
    for (source, expected) in [(source, 5.5), (zero_trip.as_str(), 10.0)] {
        assert_eq!(run_value(source), Value::Float(expected), "{source}");

        let plan = planned(source);
        let budget = plan.budget();
        assert_eq!(budget.source_bytes, 117);
        assert_eq!((budget.ast_nodes, budget.plan_nodes), (24, 24));
        assert_eq!((budget.blocks, budget.bindings, budget.locals), (1, 3, 3));
        assert_eq!(
            (budget.instructions, budget.call_sites, budget.host_calls),
            (7, 0, 1)
        );
        let shape = plan::ast_chunk_shape(source).unwrap();
        for expr in ["base - 1", "total - 1.5"] {
            let start = span_of(source, expr);
            assert!(shape.contains(&("ExprBinarySub".into(), start, start + expr.len() as u32)));
        }

        let program = compile_source(source);
        assert_eq!(
            program.imports.iter().map(|import| import.name.as_str()).collect::<Vec<_>>(),
            ["lua_internal::return_scalar"]
        );
        let instructions = decode_vmbc(&program.code);
        let subs = instructions
            .iter()
            .filter_map(|(ip, op, _)| (*op == vm::OpCode::Sub).then_some(*ip))
            .collect::<Vec<_>>();
        let [init_sub, loop_sub] = subs[..] else {
            panic!("expected two native Sub instructions: {}", vm::disassemble_program(&program));
        };
        let back_edges = instructions
            .iter()
            .filter(|(_, op, _)| *op == vm::OpCode::Br)
            .map(|(ip, _, operands)| (jump_target(operands), *ip))
            .filter(|(target, ip)| target < ip)
            .collect::<Vec<_>>();
        let [(head, back)] = back_edges[..] else {
            panic!("expected one loop back edge: {}", vm::disassemble_program(&program));
        };
        assert!(init_sub < head && head < loop_sub && loop_sub < back);
    }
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
            vm::Stmt::While { condition, body, .. } => in_expr(condition) + count_add_exprs(body),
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
        PlanErrorKind::UnsupportedExpression { shape: "while condition must be counter < limit" },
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

/// The numeric key is the other dispatched form. It stores a string, nil, a
/// live table target or a number. A bool is still a class the dispatcher has no
/// arm for: `set_edge` keys the write by the runtime value, and there is no
/// numeric-key bool arm to widen the planner to.
#[test]
fn numeric_key_number_write_is_stored_and_bool_stays_refused() {
    assert_eq!(
        run_value("local t = {}\nt[1] = 2\nreturn rawlen(t)\n"),
        Value::Float(1.0),
        "the numeric record is a sequence border"
    );
    assert_run_bool("local t = {}\nt[1] = 2\nreturn next(t) == nil\n", false);
    // Removing the numeric record returns the border to 0.
    assert_eq!(
        run_value("local t = {}\nt[1] = 2\nt[1] = nil\nreturn rawlen(t)\n"),
        Value::Float(0.0)
    );
    // A number under the numeric key is a different type from the userdata, so
    // the identity comparison answers false rather than faulting.
    assert_run_bool(
        "local t = {}\nlocal u = newproxy(false)\nt[1] = 2\nreturn rawequal(t[1], u)\n",
        false,
    );

    let boolean = "local t = {}\nt[1] = true\nreturn rawlen(t)\n";
    assert_refusal(boolean, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedTarget {
                shape: "numeric key write does not admit a boolean"
            },
            "{error}"
        );
        assert_eq!((error.span.start, error.span.end), (13, 17), "{error}");
        assert_eq!(
            error.to_string(),
            "Plan refusal at bytes 13..17 (line 2, column 1): UnsupportedTarget { shape: \"numeric key write does not admit a boolean\" }"
        );
    });

    // The same decision follows a binding: the class is what the runtime
    // dispatcher keys on, so a boolean held in a local must be refused exactly
    // where the literal is, at the target's span.
    let indirect = "local t = {}\nlocal b = true\nt[1] = b\nreturn rawlen(t)\n";
    assert_refusal(indirect, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedTarget {
                shape: "numeric key write does not admit a boolean"
            },
            "{error}"
        );
        assert_eq!(
            (error.span.start, error.span.end),
            (span_of(indirect, "t[1]"), span_of(indirect, "t[1]") + 4),
            "{error}"
        );
    });

    for accepted in [
        "local t = {}\nt[1] = \"v\"\nreturn rawlen(t)\n",
        "local t = {}\nt[1] = nil\nreturn rawlen(t)\n",
        "local t = {}\nlocal v = {}\nt[1] = v\nreturn rawlen(t)\n",
    ] {
        assert!(
            plan::seal_source(accepted, &catalog()).is_ok(),
            "an accepted numeric-key write was refused:\n{accepted}"
        );
    }
}

/// The structure walk runs on the AST, so it must descend into every block a
/// statement owns, not only the blocks the planner can plan today. A `while`
/// or a function body the planner refuses is still walked, so an `else` inside
/// it cannot hide behind an unplanned statement.
#[test]
fn branch_structure_walk_descends_into_every_block_owning_statement() {
    let prelude = "local t = {}\n";
    let arm = "  if next(t) == nil then\n  else\n    local b = {}\n  end\n";
    let cases = [
        format!("{prelude}do\n{arm}end\n"),
        format!("{prelude}while true do\n{arm}end\n"),
        format!("{prelude}repeat\n{arm}until true\n"),
        format!("{prelude}for i = 1, 2 do\n{arm}end\n"),
        format!("{prelude}for k in t do\n{arm}end\n"),
        format!("{prelude}local function f()\n{arm}end\n"),
        format!("{prelude}function g()\n{arm}end\n"),
    ];
    for source in cases {
        let error = plan::seal_branch_structure(&analyzed(&source))
            .expect_err("the walk skipped a nested else");
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedStatement { shape: "local declaration in if/else arm" },
            "source:\n{source}\n{error}"
        );
        assert_eq!(
            error.span.start,
            span_of(&source, "local b"),
            "source:\n{source}\n{error}"
        );
    }
}

/// No source-level program reaches the userdata-receiver hole the predicate
/// used to allow: the planner refuses a userdata local as an operand, and as a
/// target receiver, before any predicate sees it. This pins that anchor so the
/// "not reachable from source" claim is a test rather than a reading.
#[test]
fn userdata_local_is_not_a_source_level_table_receiver() {
    let next_owner = "local t = {}\nlocal ud = newproxy(false)\nif next(ud) == nil then\n  local mode = {}\nend\nreturn rawlen(t)\n";
    assert_refusal(next_owner, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "userdata local is not a guest value"
            },
            "{error}"
        );
        assert_eq!(
            error.span.start,
            span_of(next_owner, "ud) == nil"),
            "{error}"
        );
    });

    let receiver = "local ud = newproxy(false)\nud[1] = \"v\"\nreturn";
    assert_refusal(receiver, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "userdata local is not a guest value"
            },
            "{error}"
        );
        assert_eq!(error.span.start, span_of(receiver, "ud[1]"), "{error}");
    });

    let key = "local t = {}\nlocal ud = newproxy(false)\nt[ud] = \"v\"\nreturn rawlen(t)\n";
    assert_refusal(key, |error| {
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "userdata local is not a guest value"
            },
            "{error}"
        );
        assert_eq!(error.span.start, span_of(key, "ud] ="), "{error}");
    });
}

/// The predicate that stood in for "this operand is a table" matched any local,
/// so a draft whose receiver names a userdata binding was vouched for. The
/// runtime rejects that handle, so the seal must refuse it as a receiver rather
/// than let an unrelated binding check happen to catch it first.
#[test]
fn userdata_write_receiver_is_refused_by_the_table_predicate() {
    let source = include_str!("../fixtures/luajit/strict-userdata/identity-distinct.lua");

    // Control: the untouched fixture still plans, seals and runs to its
    // terminal observer.
    let unit = analyzed(source);
    let draft = plan::plan(&unit, &catalog(), profile()).expect("control draft");
    plan::validate_plan(&unit, &catalog(), profile(), draft).expect("control seals");

    let error = corruption_error(source, plan::DraftCorruption::UserdataWriteReceiver);
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedTarget {
            shape: "write receiver is a userdata local"
        },
        "{error}"
    );
    assert_eq!(
        error.span.start,
        span_of(source, "t[1] = original"),
        "{error}"
    );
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

/// `rawget(o, k)` can only carry a Lua string or nil back. A table stored under
/// an object key makes the host fault, and relaxing the host would only move
/// the failure into `ReturnScalar`, which accepts scalars. The planner refuses
/// it instead, keyed on the one pair the runtime would read.
#[test]
fn rawget_of_a_table_value_is_refused_at_the_rawget_site() {
    let source = "local o = {}\nlocal k = {}\nlocal v = {}\no[k] = v\nreturn rawget(o, k)\n";
    let error = seal_refusal(source);
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedCall {
            shape: "rawget key may hold a table value"
        },
        "{error}"
    );
    assert_eq!(error.phase, Phase::Validate, "{error}");
    let call = span_of(source, "rawget(o, k)");
    assert_eq!(
        (error.span.start, error.span.end),
        (call, call + 12),
        "{error}"
    );
    assert_eq!(
        error.to_string(),
        "Validate refusal at bytes 55..67 (line 5, column 8): UnsupportedCall { shape: \"rawget key may hold a table value\" }"
    );

    // A table constructor at the object key never reaches this pass: the
    // object-key value rule refuses the write itself, so a table *local* is the
    // only way an admitted write can store a table there.
    let literal = "local o = {}\nlocal k = {}\no[k] = {}\nreturn rawget(o, k)\n";
    let error = seal_refusal(literal);
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedExpression {
            shape: "object-key value requires a string, nil or table local"
        },
        "{error}"
    );

    // A write inside the single-armed `if` body may or may not have run, so the
    // pair may hold a table at the return and the summary keeps it refused.
    let conditional = "local o = {}\nlocal k = {}\nlocal v = {}\nlocal e = {}\n\
if next(e) == nil then o[k] = v end\nreturn rawget(o, k)\n";
    let error = seal_refusal(conditional);
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedCall {
            shape: "rawget key may hold a table value"
        },
        "{error}"
    );

    // Neighbouring controls: the shapes whose stored value cannot be a table
    // stay accepted at the same site, and each answers the value it stored.
    for (accepted, expected) in [
        // No write at the key at all.
        (
            "local o = {}\nlocal k = {}\nreturn rawget(o, k)\n",
            Value::Null,
        ),
        // A string at the key.
        (
            "local o = {}\nlocal k = {}\no[k] = \"s\"\nreturn rawget(o, k)\n",
            Value::string("s"),
        ),
        // A nil write removes the record.
        (
            "local o = {}\nlocal k = {}\no[k] = nil\nreturn rawget(o, k)\n",
            Value::Null,
        ),
        // A table at a different object key.
        (
            "local o = {}\nlocal k = {}\nlocal j = {}\nlocal v = {}\no[j] = v\nreturn rawget(o, k)\n",
            Value::Null,
        ),
        // A table later displaced by an unconditional string at the same key.
        (
            "local o = {}\nlocal k = {}\nlocal v = {}\no[k] = v\no[k] = \"s\"\nreturn rawget(o, k)\n",
            Value::string("s"),
        ),
    ] {
        assert!(
            plan::seal_source(accepted, &catalog()).is_ok(),
            "an accepted rawget was refused:\n{accepted}"
        );
        assert_eq!(run_value(accepted), expected, "{accepted}");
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

/// The index key is dispatched by its runtime value, so both walks judge it by
/// class. A string or number key is admitted whether it is a literal or a
/// scalar local; a boolean or nil key is refused at the key's own span, because
/// `set_edge` would otherwise fall to the object arm and fault there.
#[test]
fn index_key_is_judged_by_class_in_both_walks() {
    // Admitted by class: a string local and a number local key both store the
    // write, so the table is non-empty afterwards.
    for source in [
        "local t = {}\nlocal k = \"a\"\nt[k] = 2\nreturn next(t) == nil\n",
        "local t = {}\nlocal k = 1\nt[k] = 2\nreturn next(t) == nil\n",
    ] {
        assert_run_bool(source, false);
    }

    // Refused at plan time, at the key's own span.
    for (source, shape) in [
        (
            "local t = {}\nlocal k = true\nt[k] = 2\n",
            "index key is a boolean value",
        ),
        (
            "local t = {}\nlocal k = nil\nt[k] = 2\n",
            "index key is a nil value",
        ),
    ] {
        let error = plan_error(source);
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedTarget { shape },
            "{source}"
        );
        assert_eq!(error.phase, Phase::Plan, "{error}");
        let key = span_of(source, "k] = 2");
        assert_eq!(
            (error.span.start, error.span.end),
            (key, key + 1),
            "the refusal is at the key, not the target: {error}"
        );
    }

    // The validation walk re-derives the same rule from the draft: the admitted
    // control with its key pointed at the boolean local is refused with the same
    // shape, at the same span.
    let source = "local b = true\nlocal k = 1\nlocal t = {}\nt[k] = 2\nreturn rawlen(t)\n";
    let unit = analyzed(source);
    let draft = plan::plan(&unit, &catalog(), profile()).expect("the class control plans");
    let forged = plan::corrupt_draft(draft, plan::DraftCorruption::WrongObjectIndexBinding(0));
    let error = plan::validate_plan(&unit, &catalog(), profile(), forged)
        .expect_err("a boolean key must not validate");
    assert_eq!(error.phase, Phase::Validate, "{error}");
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedTarget {
            shape: "index key is a boolean value"
        },
        "{error}"
    );
    let key = span_of(source, "k] = 2");
    assert_eq!((error.span.start, error.span.end), (key, key + 1), "{error}");
}

/// The object-key arm stores a live table, a string or nil and faults on every
/// other class, so the value rule is a class rule in both walks. A string or
/// nil held in a local is admitted exactly where the literal is; a number and a
/// boolean are refused at the value's own span.
#[test]
fn object_key_value_is_judged_by_class_in_both_walks() {
    // A string local and a nil local reach the same admission as the literals.
    assert_eq!(
        run_value("local t = {}\nlocal k = {}\nlocal s = \"v\"\nt[k] = s\nreturn rawget(t, k)\n"),
        Value::string("v")
    );
    assert_eq!(
        run_value("local t = {}\nlocal k = {}\nlocal z = nil\nt[k] = z\nreturn rawget(t, k)\n"),
        Value::Null
    );
    // A table local keeps its admission.
    assert_run_bool(
        "local t = {}\nlocal k = {}\nlocal v = {}\nt[k] = v\nreturn next(t) == nil\n",
        false,
    );

    for (source, needle, offset, len, shape) in [
        (
            "local t = {}\nlocal k = {}\nlocal n = 1\nt[k] = n\nreturn rawlen(t)\n",
            "t[k] = n",
            7,
            1,
            "object-key value requires a string, nil or table local",
        ),
        (
            "local t = {}\nlocal k = {}\nlocal b = true\nt[k] = b\nreturn rawlen(t)\n",
            "t[k] = b",
            7,
            1,
            "object-key value requires a string, nil or table local",
        ),
        (
            "local t = {}\nlocal k = {}\nt[k] = true\nreturn rawlen(t)\n",
            "t[k] = true",
            7,
            4,
            "object-key value requires a string, nil or table local",
        ),
    ] {
        let error = plan_error(source);
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedExpression { shape },
            "{source}"
        );
        assert_eq!(error.phase, Phase::Plan, "{error}");
        let value = span_of(source, needle) + offset;
        assert_eq!(
            (error.span.start, error.span.end),
            (value, value + len),
            "the refusal is at the value: {error}"
        );
    }

    // The validation walk re-derives the rule: the admitted control with its
    // value pointed at the boolean local is refused at the value's span.
    let source = "local b = true\nlocal t = {}\nlocal k = {}\nt[k] = \"v\"\nreturn rawlen(t)\n";
    let unit = analyzed(source);
    let draft = plan::plan(&unit, &catalog(), profile()).expect("the class control plans");
    let forged = plan::corrupt_draft(draft, plan::DraftCorruption::ObjectKeyValueBinding(0));
    let error = plan::validate_plan(&unit, &catalog(), profile(), forged)
        .expect_err("a boolean object-key value must not validate");
    assert_eq!(error.phase, Phase::Validate, "{error}");
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedExpression {
            shape: "object-key value requires a string, nil or table local"
        },
        "{error}"
    );
    let value = span_of(source, "\"v\"");
    assert_eq!(
        (error.span.start, error.span.end),
        (value, value + 3),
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

/// One row per host operation that requires a live table.
///
/// The scalar local is now admitted, so every one of these positions can spell
/// its operand as a `Local`. The host faults on each of them, so the plan must
/// refuse the shape before it seals. Each row uses a fresh source and pins the
/// refusal kind, the class the message names, and the operand's own span — not
/// the statement's — so a reader can tell which value the plan rejected.
///
/// Four of these rows are the shapes that reached the host before this rule
/// existed: a field write receiver, a `setmetatable` owner, a `setmetatable`
/// target, and a `rawlen` operand. The rest are the neighbouring positions the
/// same predicate now guards.
#[test]
fn scalar_operand_is_refused_at_plan_time_by_every_table_operation() {
    #[derive(Clone, Copy, Debug)]
    enum Refusal {
        Target(&'static str),
        Call(&'static str),
        Expression(&'static str),
    }

    struct Row {
        operation: &'static str,
        source: &'static str,
        /// A unique fragment that starts at the offending operand.
        at: &'static str,
        refusal: Refusal,
    }

    let rows = [
        Row {
            operation: "field write receiver (number)",
            source: "local n = 1\nlocal t = {}\nn.x = 2\n",
            at: "n.x = 2",
            refusal: Refusal::Target("write receiver is a number local"),
        },
        Row {
            operation: "index write receiver (string)",
            source: "local s = \"v\"\nlocal t = {}\ns[1] = 2\n",
            at: "s[1] = 2",
            refusal: Refusal::Target("write receiver is a string local"),
        },
        Row {
            operation: "write receiver (nil)",
            source: "local z = nil\nlocal t = {}\nz.k = 2\n",
            at: "z.k = 2",
            refusal: Refusal::Target("write receiver is a nil local"),
        },
        Row {
            operation: "setmetatable owner (number)",
            source: "local n = 1\nlocal t = {}\nsetmetatable(n, t)\n",
            at: "n, t)",
            refusal: Refusal::Call("table operand is a number local"),
        },
        Row {
            operation: "setmetatable target (boolean)",
            source: "local t = {}\nlocal b = true\nsetmetatable(t, b)\n",
            at: "b)",
            refusal: Refusal::Call("table operand is a boolean local"),
        },
        Row {
            operation: "rawlen operand (number)",
            source: "local n = 1\nreturn rawlen(n)\n",
            at: "n)",
            refusal: Refusal::Call("table operand is a number local"),
        },
        Row {
            operation: "rawlen operand (boolean)",
            source: "local b = true\nreturn rawlen(b)\n",
            at: "b)",
            refusal: Refusal::Call("table operand is a boolean local"),
        },
        Row {
            operation: "rawlen operand (nil)",
            source: "local z = nil\nreturn rawlen(z)\n",
            at: "z)",
            refusal: Refusal::Call("table operand is a nil local"),
        },
        Row {
            operation: "rawget owner",
            source: "local n = 1\nlocal k = {}\nreturn rawget(n, k)\n",
            at: "n, k)",
            refusal: Refusal::Call("table operand is a number local"),
        },
        Row {
            operation: "rawget object key",
            source: "local t = {}\nlocal n = 1\nreturn rawget(t, n)\n",
            at: "n)",
            refusal: Refusal::Call("table operand is a number local"),
        },
        Row {
            operation: "next owner",
            source: "local n = 1\nreturn next(n) == nil\n",
            at: "n) == nil",
            refusal: Refusal::Call("table operand is a number local"),
        },
        Row {
            operation: "rawequal observation operand",
            source: "local n = 1\nlocal u = newproxy(false)\nreturn rawequal(n[1], u)\n",
            at: "n[1], u)",
            refusal: Refusal::Expression("table operand is a number local"),
        },
    ];

    let mut failures = Vec::new();
    for row in rows {
        let unit = analyzed(row.source);
        let error = match plan::plan(&unit, &catalog(), profile()) {
            Ok(_) => {
                failures.push(format!(
                    "{}: the plan admitted a scalar receiver the host rejects",
                    row.operation
                ));
                continue;
            }
            Err(error) => error,
        };
        if error.phase != Phase::Plan {
            failures.push(format!(
                "{}: the refusal is not at plan time: {error}",
                row.operation
            ));
            continue;
        }
        let wrong = match row.refusal {
            Refusal::Target(shape) => match &error.kind {
                PlanErrorKind::UnsupportedTarget { shape: seen } if *seen == shape => None,
                _ => Some(shape),
            },
            Refusal::Call(shape) => match &error.kind {
                PlanErrorKind::UnsupportedCall { shape: seen } if *seen == shape => None,
                _ => Some(shape),
            },
            Refusal::Expression(shape) => match &error.kind {
                PlanErrorKind::UnsupportedExpression { shape: seen } if *seen == shape => None,
                _ => Some(shape),
            },
        };
        if let Some(expected) = wrong {
            failures.push(format!(
                "{}: expected {expected:?}, got {:?}",
                row.operation, error.kind
            ));
            continue;
        }
        // The operand, not the statement: one byte, starting where the
        // offending name starts.
        let start = span_of(row.source, row.at);
        if (error.span.start, error.span.end) != (start, start + 1) {
            failures.push(format!(
                "{}: the refusal does not name the operand: {error}",
                row.operation
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "scalar receiver refusals:\n{}",
        failures.join("\n")
    );
}

#[test]
fn terminal_string_length_has_one_exact_length_call() {
    use vm::{HostImportSchema, HostParamPassing, HostTypeSchema};

    let source = r#"local rawlen = 99; local s = "é\0"; return #s"#;
    let sealed = planned(source);
    assert!(sealed.sites().is_empty(), "the operator is not a source call");
    assert_eq!(sealed.calls().len(), 2);
    assert_eq!(sealed.budget().host_calls, 2);
    assert_eq!(sealed.budget().call_sites, 0);
    assert_eq!(sealed.calls()[0].origin, plan::HostOrigin::StringLength);
    assert_eq!(sealed.calls()[0].span.start, span_of(source, "#s"));
    assert_eq!(sealed.calls()[0].span.end, span_of(source, "#s") + 2);

    let program = compile_source(source);
    assert_eq!(program.imports.len(), 2);
    assert_eq!(program.imports[0].name, "lua_internal::raw_len");
    assert_eq!(program.imports[1].name, catalogs::RETURN_SCALAR);
    let schema = program.host_import_schemas()[0].as_ref().unwrap();
    let catalog = catalog();
    let existing = catalog.function("lua_internal::raw_len").unwrap();
    assert_eq!(schema, &HostImportSchema::from_function(&catalog, existing));
    let [param] = schema.params.as_slice() else {
        panic!("raw_len must take exactly one operand");
    };
    assert_eq!(param.name, "value");
    assert_eq!(param.schema, HostTypeSchema::Unknown);
    assert_eq!(param.passing, HostParamPassing::Value);
    assert_eq!(schema.return_type, HostTypeSchema::Float);
    let calls = decode_vmbc(&program.code)
        .into_iter()
        .filter(|(_, op, _)| *op == vm::OpCode::Call)
        .map(|(_, _, args)| (call_import(&args), args[2]))
        .collect::<Vec<_>>();
    assert_eq!(calls, [(0, 1), (1, 1)]);
    let mut vm = bind_program(program, LuaCollection::Enabled);
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Float(3.0)]);

    let rawget = RAWGET_STRING_WITNESS.replace("return a", "return #a");
    assert_eq!(run_value(&rawget), Value::Float(4.0));
    let concat = RAWGET_STRING_WITNESS.replace("return a", "local s = a .. b; return #s");
    assert_eq!(run_value(&concat), Value::Float(8.0));
}

#[test]
fn terminal_string_length_refuses_unproved_operands() {
    for (source, operand) in [
        ("local n = 1; return #n", "n"),
        ("local b = true; return #b", "b"),
        ("local u = newproxy(false); return #u", "u"),
        ("return #nil", "nil"),
        ("return #global", "global"),
        ("return #('a')", "('a')"),
        ("return #('a' .. 'b')", "('a' .. 'b')"),
        ("return #f()", "f()"),
    ] {
        let error = seal_refusal(source);
        let start = source.rfind(operand).unwrap() as u32;
        assert_eq!(error.phase, Phase::Plan, "{source}: {error}");
        assert_eq!(
            (error.span.start, error.span.end),
            (start, start + operand.len() as u32),
            "{source}: {error}"
        );
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "string length requires a string literal or a proven string local",
            },
            "{source}: {error}"
        );
    }

    // A table operand that cannot prove a unique border is refused for that
    // fact rather than for the string class this operator used to demand alone:
    // keys one and two are present, key three is not, and key four is.
    let source = "local t = {1, 2}; t[4] = 1; return #t";
    let error = seal_refusal(source);
    let start = span_of(source, "#t") + 1;
    assert_eq!(error.phase, Phase::Plan);
    assert_eq!(
        (error.span.start, error.span.end),
        (start, start + 1),
        "{error}"
    );
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedExpression {
            shape: BORDER_ABOVE_PRESENT,
        }
    );

    let source = r"return #'\255'";
    let error = seal_refusal(source);
    assert_eq!(error.phase, Phase::Plan);
    assert_eq!((error.span.start, error.span.end), (8, 14));
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedExpression {
            shape: "non-UTF-8 string literal",
        }
    );

    for source in [
        "local n = #'abc'",
        "local n = 1; n = #'abc'",
        "if #'abc' then end",
        "for i = 1, #'abc' do end",
        "do return #'abc' end",
        "return #'abc' + 1",
        "return #'abc', #'def'",
    ] {
        assert_eq!(seal_refusal(source).phase, Phase::Plan, "{source}");
    }

    let source = "local rawlen = 99; local s = 'abc'; return rawlen(s)";
    assert!(matches!(
        seal_refusal(source).kind,
        PlanErrorKind::ShadowedBuiltin { spelling, .. } if spelling == "rawlen"
    ));
}

#[test]
fn terminal_string_length_is_reproved_at_seal() {
    let source = "local s = 'abc'; local n = 9; return #s";
    let changed = "local s = 'abc'; local n = 9; return #n";
    let unit = analyzed(source);
    let changed_unit = analyzed(changed);
    let catalog = catalog();
    let draft = plan::plan(&unit, &catalog, profile()).expect("valid string length draft");
    plan::validate_plan(&unit, &catalog, profile(), draft).expect("original draft seals");

    let draft = plan::plan(&unit, &catalog, profile()).unwrap();
    let forged = plan::retarget_string_length_draft(draft, &changed_unit);
    let error = plan::validate_plan(&changed_unit, &catalog, profile(), forged)
        .expect_err("a resolved numeric operand with matching spans must not seal");
    let start = span_of(changed, "#n") + 1;
    assert_eq!(error.phase, Phase::Validate);
    assert_eq!((error.span.start, error.span.end), (start, start + 1));
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedExpression {
            shape: "string length requires a string literal or a proven string local",
        },
    );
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

#[test]
fn terminal_table_length_reads_the_live_prefix() {
    use vm::{HostImportSchema, HostParamPassing, HostTypeSchema};

    // A dense list whose prefix ends at two, with `rawlen` shadowed by a guest
    // scalar: the operator must reach the host body directly and must not read
    // the guest binding of that name.
    let source = "local rawlen = 99; local t = {1, 2}; return #t";
    let sealed = planned(source);
    assert!(sealed.sites().is_empty(), "the operator is not a source call");
    let length = sealed
        .calls()
        .iter()
        .filter(|call| call.target.name == catalogs::RAW_LEN)
        .collect::<Vec<_>>();
    assert_eq!(length.len(), 1, "exactly one length call");
    assert_eq!(length[0].origin, plan::HostOrigin::TableLength);
    assert_eq!(
        (length[0].span.start, length[0].span.end),
        (span_of(source, "#t"), span_of(source, "#t") + 2)
    );
    assert_eq!(sealed.calls().len(), 5);
    assert_eq!(sealed.budget().host_calls, 5);
    assert_eq!(sealed.budget().call_sites, 0);

    let program = compile_source(source);
    assert_eq!(
        program
            .imports
            .iter()
            .map(|import| import.name.as_str())
            .collect::<Vec<_>>(),
        [
            catalogs::NEW_TABLE,
            catalogs::SET_EDGE,
            catalogs::RAW_LEN,
            catalogs::RETURN_SCALAR
        ]
    );
    let schema = program.host_import_schemas()[2].as_ref().unwrap();
    let catalog = catalog();
    let existing = catalog.function(catalogs::RAW_LEN).unwrap();
    assert_eq!(schema, &HostImportSchema::from_function(&catalog, existing));
    let [param] = schema.params.as_slice() else {
        panic!("raw_len must take exactly one operand");
    };
    assert_eq!(param.name, "value");
    assert_eq!(param.schema, HostTypeSchema::Unknown);
    assert_eq!(param.passing, HostParamPassing::Value);
    assert_eq!(schema.return_type, HostTypeSchema::Float);

    let instructions = decode_vmbc(&program.code);
    let calls = instructions
        .iter()
        .filter(|(_, op, _)| *op == vm::OpCode::Call)
        .map(|(_, _, args)| (call_import(args), args[2]))
        .collect::<Vec<_>>();
    assert_eq!(calls, [(0, 0), (1, 3), (1, 3), (2, 1), (3, 1)]);
    let [(read_ip, _, _)] = instructions
        .iter()
        .filter(|(_, op, args)| *op == vm::OpCode::Call && call_import(args) == 2)
        .collect::<Vec<_>>()[..]
    else {
        panic!("expected exactly one length call")
    };

    // The length is a runtime read, not a folded constant: pause immediately
    // before the call, append a tail key through the heap, and resume. The
    // admitted program still holds its two proven keys, so the appended key is
    // a third prefix key and the border moves to three.
    assert_eq!(
        run_with_appended_length_key(program, *read_ip),
        [Value::Float(3.0)]
    );

    // The admitted borders the planner can prove, run end to end.
    for (source, want) in [
        ("local t = {}; return #t", 0.0),
        ("local t = {1, 2}; return #t", 2.0),
        ("local t = {1, 2, 3}; t[3] = nil; return #t", 2.0),
        ("local t = {1, 2, 3}; t[3] = nil; t[2] = nil; return #t", 1.0),
        ("local t = {1, 2}; t[4] = nil; return #t", 2.0),
        (
            "local t = {}; for i = 1, 2 do t[i] = i end; return #t",
            2.0,
        ),
    ] {
        assert_eq!(run_value(source), Value::Float(want), "{source}");
    }
}

#[test]
fn terminal_table_length_with_absent_metamethod_reads_live_border() {
    let source = "local t = {1, 2}; local m = {}; setmetatable(t, m); return #t";
    assert_eq!(run_value(source), Value::Float(2.0));
    let program = compile_source(source);
    let [read_ip] = decode_vmbc(&program.code)
        .iter()
        .filter(|(_, op, args)| {
            *op == vm::OpCode::Call && program.imports[call_import(args)].name == catalogs::RAW_LEN
        })
        .map(|(ip, _, _)| *ip)
        .collect::<Vec<_>>()[..]
    else {
        panic!("expected exactly one runtime length call");
    };
    assert_eq!(
        run_with_appended_length_key(program, read_ip),
        [Value::Float(3.0)]
    );

    for (prefix, want) in [
        (r#"m.__len = 41; m["__l\x65n"] = nil;"#, 2.0),
        (r#"m["__l\x65n"] = false; m.__len = nil;"#, 2.0),
        ("local other = {}; other.__len = 41;", 2.0),
        ("t[3] = 3;", 3.0),
    ] {
        let source = format!("local t = {{1, 2}}; local m = {{}}; setmetatable(t, m); {prefix} return #t");
        assert_eq!(run_value(&source), Value::Float(want), "{source}");
    }
}

#[test]
fn terminal_table_length_with_absent_metamethod_limits_effects() {
    let declarations = "local t = {1, 2}; local m = {};";
    let attached = format!("{declarations} setmetatable(t, m);");
    for prefix in [
        format!("{attached} m.__len = false;"),
        format!(r#"{attached} m["__l\x65n"] = 41;"#),
        format!(r#"{attached} local k = "__len"; m[k] = 41; m.__len = nil;"#),
        format!("{attached} local other = {{}}; m.__len = 41; other.__len = nil;"),
        format!("{attached} local other = {{}}; setmetatable(t, other);"),
        format!("{declarations} setmetatable(t, t);"),
        format!("{attached} local other = {{}}; setmetatable(m, other);"),
        format!("{declarations} m.__metatable = false; setmetatable(t, m);"),
        format!("{attached} m.__mode = 'v';"),
        format!("{attached} m.__len = false; collectgarbage('collect');"),
        format!("{attached} m.__mode = 'v'; collectgarbage('collect');"),
        format!("{attached} collectgarbage('step', 1);"),
        format!("{attached} collectgarbage('collect'); collectgarbage('collect');"),
        format!("{declarations} collectgarbage('collect'); setmetatable(t, m);"),
        format!("{attached} local n = 0; if n < 1 then m.__len = nil end;"),
        format!("{attached} for i = 1, 2 do t[i] = i end;"),
    ] {
        assert_eq!(run_value(&format!("{prefix} return 7")), Value::Float(7.0));
        let source = format!("{prefix} return #t");
        let refusal = plan_error(&source);
        let receiver = source.len() as u32 - 1;
        assert_eq!(refusal.phase, Phase::Plan, "{source}");
        assert_eq!((refusal.span.start, refusal.span.end), (receiver, receiver + 1), "{source}");
        assert_eq!(refusal.kind, PlanErrorKind::UnsupportedExpression { shape: BORDER_METATABLE }, "{source}");
    }

    for suffix in [
        "local n = #t; return n",
        "local n = 0; n = #t; return n",
        "local n = t[1]; return n",
        "local n = t.x; return n",
        "local n = table.unpack(t); return n",
        "for i = 1, rawlen(t) do t[i] = i end; return 7",
    ] {
        let source = format!("local t = {{}}; t[1] = 1; t.x = 5; local m = {{}}; setmetatable(t, m); {suffix}");
        let refusal = plan_error(&source);
        assert_eq!(refusal.phase, Phase::Plan, "{source}");
        assert!(matches!(refusal.kind, PlanErrorKind::UnsupportedExpression { shape } if shape.contains("may have had a metatable set")), "{source}: {refusal}");
    }
}

fn table_length_after_collect_reads_live_border(fixture: &str) -> Vm {
    use crate::heap::{GuestClass, LuaHeap};

    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit")
        .join(fixture);
    let program =
        vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
            .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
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

#[test]
fn terminal_table_length_after_collect_reads_live_border() {
    let mut paused = table_length_after_collect_reads_live_border("table-length-after-collect.lua");
    // Changing only the stored border at the real read site distinguishes
    // reading the surviving table from forwarding a precomputed number.
    append_length_key(&mut paused);
    paused.set_fuel(1_000);
    assert_eq!(paused.run().unwrap(), VmStatus::Halted);
    assert_eq!(paused.stack(), [Value::Float(3.0)]);
}

#[test]
fn local_table_length_after_collect_reads_once_before_arithmetic() {
    use crate::heap::{GuestClass, LuaHeap};

    let fixture = "local-length-after-collect.lua";
    let mut vm = table_length_after_collect_reads_live_border(fixture);
    append_length_key(&mut vm);
    vm.set_fuel(1_000);
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(vm.stack(), [Value::Float(43.0)]);

    let mut vm = table_length_after_collect_reads_live_border(fixture);
    let instructions = decode_vmbc(&vm.program().code);
    let read = instructions
        .iter()
        .position(|(ip, _, _)| *ip == vm.ip())
        .unwrap();
    let [(_, vm::OpCode::Stloc, args), (after_store, _, _), ..] = &instructions[read + 1..] else {
        panic!("the result of the length read must be stored in a local");
    };
    let slot = usize::from(args[0]);
    let [receiver] = vm.stack() else {
        panic!("length receiver not staged");
    };
    let receiver = receiver.clone();
    let GuestClass::Table(table) = vm
        .host_context()
        .scope_state_mut::<LuaHeap>()
        .unwrap()
        .guest_class(&receiver)
    else {
        panic!("expected the issued table");
    };
    drop(receiver);
    vm.set_fuel(2);
    assert_eq!(vm.run().unwrap(), VmStatus::Yielded);
    assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
    assert_eq!(vm.ip(), *after_store);
    assert!(vm.stack().is_empty());
    assert_eq!(vm.locals()[slot], Value::Float(2.0));
    {
        let mut host = vm.host_context();
        let heap = host.scope_state_mut::<LuaHeap>().unwrap();
        heap.set_number_scalar(table, 3.0, Value::Float(3.0))
            .unwrap();
        assert_eq!(heap.raw_sequence_len(table).unwrap(), 3.0);
    }
    vm.set_fuel(1_000);
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(vm.stack(), [Value::Float(42.0)]);
}

#[test]
fn local_table_length_survives_a_later_full_collection() {
    use crate::heap::{GuestClass, LuaHeap};

    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/local-length-later-collect.lua");
    let program =
        vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
            .unwrap_or_else(|error| panic!("strict compile failed: {error}"))
            .program;
    let collect = import_index(&program, catalogs::COLLECT);
    let length = import_index(&program, catalogs::RAW_LEN);
    let code = decode_vmbc(&program.code);
    let calls = code
        .iter()
        .enumerate()
        .filter(|(_, (_, op, args))| {
            *op == vm::OpCode::Call && [collect, length].contains(&call_import(args))
        })
        .map(|(i, (_, _, args))| (i, call_import(args), args[2]))
        .collect::<Vec<_>>();
    let [
        (first, first_op, 1),
        (read, read_op, 1),
        (second, second_op, 1),
    ] = calls[..]
    else {
        panic!("expected full collection, one length read, and full collection: {calls:?}");
    };
    assert_eq!((first_op, read_op, second_op), (collect, length, collect));
    let (_, vm::OpCode::Stloc, store) = &code[read + 1] else {
        panic!("the length must be stored in a local");
    };
    let length_slot = usize::from(store[0]);
    let mut paused = pause_before_length(&program, code[first].0);
    let [Value::Array(roots)] = paused.stack() else {
        panic!("expected the first collection root packet");
    };
    let carriers = roots.iter().cloned().collect::<Vec<_>>();
    let [receiver, meta] = carriers.as_slice() else {
        panic!("expected only the receiver and metatable roots");
    };
    let (table, metatable, initial_collections) = {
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

    paused.set_fuel((read - first) as u64);
    assert_eq!(paused.run().unwrap(), VmStatus::Yielded);
    assert_eq!(paused.last_yield_reason(), Some(VmYieldReason::Fuel));
    assert_eq!(paused.ip(), code[read].0);
    let [receiver] = paused.stack() else {
        panic!("expected the receiver at the length call");
    };
    let receiver = receiver.clone();
    {
        let mut host = paused.host_context();
        let heap = host.scope_state_mut::<LuaHeap>().unwrap();
        assert_eq!(heap.stats().collections, initial_collections + 1);
        assert!(matches!(heap.guest_class(&receiver), GuestClass::Table(id) if id == table));
        assert_eq!(heap.metatable(table).unwrap(), Some(metatable));
        assert_eq!(heap.named_value(metatable, "__len").unwrap(), Value::Null);
        assert_eq!(heap.raw_sequence_len(table).unwrap(), 2.0);
    }
    drop(receiver);

    paused.set_fuel((second - read) as u64);
    assert_eq!(paused.run().unwrap(), VmStatus::Yielded);
    assert_eq!(paused.last_yield_reason(), Some(VmYieldReason::Fuel));
    assert_eq!(paused.ip(), code[second].0);
    assert_eq!(paused.locals()[length_slot], Value::Float(2.0));
    let [Value::Array(roots)] = paused.stack() else {
        panic!("expected the second collection root packet");
    };
    let carriers = roots.iter().cloned().collect::<Vec<_>>();
    let [receiver, meta] = carriers.as_slice() else {
        panic!("the saved scalar must not enter the collection root packet");
    };
    {
        let mut host = paused.host_context();
        let heap = host.scope_state_mut::<LuaHeap>().unwrap();
        assert!(matches!(heap.guest_class(receiver), GuestClass::Table(id) if id == table));
        assert!(matches!(heap.guest_class(meta), GuestClass::Table(id) if id == metatable));
        assert_eq!(heap.raw_sequence_len(table).unwrap(), 3.0);
        assert_eq!(heap.stats().collections, initial_collections + 1);
    }
    drop(carriers);

    paused.set_fuel(1_000);
    assert_eq!(paused.run().unwrap(), VmStatus::Halted);
    assert_eq!(paused.stack(), [Value::Float(42.0)]);
    let mut host = paused.host_context();
    let heap = host.scope_state_mut::<LuaHeap>().unwrap();
    assert_eq!(heap.stats().collections, initial_collections + 2);
}

#[test]
fn local_table_length_after_collect_reproves_the_border_at_seal() {
    let prefix =
        "local t = {1, 2, 3}; local m = {}; setmetatable(t, m); collectgarbage('collect');";
    let source = format!("{prefix} t[4] = nil; local n = #t; return n");
    let changed = format!("{prefix} t[2] = nil; local n = #t; return n");
    let unit = analyzed(&source);
    let changed_unit = analyzed(&changed);
    let catalog = catalog();
    let draft = || plan::plan(&unit, &catalog, profile()).unwrap();
    plan::validate_plan(&unit, &catalog, profile(), draft()).unwrap();
    let forged = plan::retarget_table_length_delete_draft(draft(), &changed_unit, 2.0);
    let refusal = plan::validate_plan(&changed_unit, &catalog, profile(), forged)
        .expect_err("a numeric hole at the initializer must not seal");
    assert_eq!(refusal.phase, Phase::Validate);
    let receiver = span_of(&changed, "#t") + 1;
    assert_eq!(
        (refusal.span.start, refusal.span.end),
        (receiver, receiver + 1)
    );
    assert_eq!(
        refusal.kind,
        PlanErrorKind::UnsupportedExpression {
            shape: BORDER_ABOVE_PRESENT
        }
    );
}

#[test]
fn terminal_table_length_with_absent_metamethod_reproved_at_seal() {
    for collection in ["", "collectgarbage('collect'); "] {
        let prefix =
            format!("local t = {{1, 2, 3}}; local m = {{}}; setmetatable(t, m); {collection}");
        let source = format!("{prefix}t[4] = nil; return #t");
        let changed = format!("{prefix}t[2] = nil; return #t");
        let unit = analyzed(&source);
        let changed_unit = analyzed(&changed);
        let catalog = catalog();
        let draft = || plan::plan(&unit, &catalog, profile()).expect("valid fallback draft");
        plan::validate_plan(&unit, &catalog, profile(), draft()).expect("original draft seals");
        let forged = plan::retarget_table_length_delete_draft(draft(), &changed_unit, 2.0);
        let refusal = plan::validate_plan(&changed_unit, &catalog, profile(), forged)
            .expect_err("a matching prefix with a numeric hole must not seal");
        assert_eq!(refusal.phase, Phase::Validate);
        let receiver = span_of(&changed, "#t") + 1;
        assert_eq!(
            (refusal.span.start, refusal.span.end),
            (receiver, receiver + 1)
        );
        assert_eq!(
            refusal.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: BORDER_ABOVE_PRESENT
            }
        );
        assert_eq!(plan_error(&changed).kind, refusal.kind);
    }
}

#[test]
fn terminal_table_length_after_detach_reads_live_border() {
    use crate::heap::{GuestClass, LuaHeap};

    let source = "local t={10,20}\nlocal m={}\nm.__len=41\nsetmetatable(t,m)\nsetmetatable(t,nil)\nreturn #t\n";
    let program = compile_source(source);
    let set = import_index(&program, catalogs::SET_METATABLE);
    let read = import_index(&program, catalogs::RAW_LEN);
    let instructions = decode_vmbc(&program.code);
    let calls = instructions
        .iter()
        .filter(|(_, op, args)| *op == vm::OpCode::Call && [set, read].contains(&call_import(args)))
        .map(|(ip, _, args)| (*ip, call_import(args), args[2]))
        .collect::<Vec<_>>();
    let [(_, attach, 2), (detach_ip, detach, 2), (read_ip, length, 1)] = calls[..] else {
        panic!("expected two metatable calls followed by the single length read: {calls:?}");
    };
    assert_eq!((attach, detach, length), (set, set, read));
    let mut paused = pause_before_length(&program, detach_ip);
    let [table_value, Value::Null] = paused.stack() else {
        panic!("expected the issued receiver and nil staged for detach");
    };
    let table_value = table_value.clone();
    let (table, old_meta) = {
        let mut host = paused.host_context();
        let heap = host.scope_state_mut::<LuaHeap>().unwrap();
        let GuestClass::Table(table) = heap.guest_class(&table_value) else {
            panic!("expected the issued receiver");
        };
        let old_meta = heap.metatable(table).unwrap().expect("attached before detach");
        assert_eq!(heap.named_value(old_meta, "__len").unwrap(), Value::Float(41.0));
        (table, old_meta)
    };
    // In this straight-line span each opcode, including the bound host
    // detach, consumes one interpreter tick before decode.
    let ticks = instructions
        .iter()
        .filter(|(ip, _, _)| (detach_ip..read_ip).contains(ip))
        .count();
    paused.set_fuel(ticks as u64);
    assert_eq!(paused.run().unwrap(), VmStatus::Yielded);
    assert_eq!(paused.last_yield_reason(), Some(VmYieldReason::Fuel));
    assert_eq!(paused.ip(), read_ip);
    assert_eq!(paused.call_depth(), 0);
    assert_eq!(paused.stack(), [table_value]);
    {
        let mut host = paused.host_context();
        let heap = host.scope_state_mut::<LuaHeap>().unwrap();
        assert_eq!(heap.metatable(table).unwrap(), None);
        assert_eq!(heap.named_value(old_meta, "__len").unwrap(), Value::Float(41.0));
    }
    append_length_key(&mut paused);
    paused.set_fuel(1_000);
    assert_eq!(paused.run().unwrap(), VmStatus::Halted);
    assert_eq!(paused.stack(), [Value::Float(3.0)]);
    println!("same VM: detach at {detach_ip}, raw_len at {read_ip}; metatable nil, original __len = 41; appended key 3, Halt {:?}", paused.stack());
}

#[test]
fn terminal_table_length_after_detach_limits_effects() {
    let setup = "local t = {10, 20}; local m = {};";
    let detach = "setmetatable(t, m); setmetatable(t, nil);";
    for (prefix, want) in [
        (format!("{setup} {detach}"), 2.0),
        (format!("{setup} t[4] = 40; {detach} t[4] = nil;"), 2.0),
        (format!("{setup} t[1] = nil; {detach} t[1] = 10; t[3] = 30;"), 3.0),
    ] {
        assert_eq!(run_value(&format!("{prefix} return #t")), Value::Float(want));
    }
    for (prefix, shape) in [
        (format!("{setup} t[4] = 40; {detach}"), BORDER_ABOVE_PRESENT),
        (format!("{setup} {detach} t[4] = 40;"), BORDER_ABOVE_PRESENT),
        (format!("{setup} {detach} t[1] = nil;"), BORDER_ABOVE_PRESENT),
        (format!("{setup} m.__metatable = false; {detach}"), BORDER_METATABLE),
        (format!("{setup} m.__mode = 'v'; {detach}"), BORDER_METATABLE),
        (format!("{setup} m.__len = 41; setmetatable(t, m); setmetatable(m, nil);"), BORDER_METATABLE),
        (format!("{setup} {detach} m.__len = 41; setmetatable(t, m);"), BORDER_METATABLE),
        (format!("{setup} {detach} setmetatable(t, nil);"), BORDER_METATABLE),
        (format!("{setup} collectgarbage('stop'); {detach}"), BORDER_METATABLE),
        (format!("{setup} {detach} collectgarbage('restart');"), BORDER_METATABLE),
        (format!("{setup} do {detach} end"), BORDER_METATABLE),
    ] {
        let source = format!("{prefix} return #t");
        let refusal = seal_refusal(&source);
        let receiver = span_of(&source, "#t") + 1;
        assert_eq!(refusal.phase, Phase::Plan, "{source}");
        assert_eq!((refusal.span.start, refusal.span.end), (receiver, receiver + 1), "{source}");
        assert_eq!(refusal.kind, PlanErrorKind::UnsupportedExpression { shape }, "{source}");
    }
    let source = format!("{setup} {detach} local n = #t; return n");
    let refusal = seal_refusal(&source);
    assert_eq!(refusal.phase, Phase::Plan);
    assert_eq!(refusal.kind, PlanErrorKind::UnsupportedExpression { shape: BORDER_METATABLE });
}

#[test]
fn terminal_table_length_after_detach_reproves_at_seal() {
    let source = "local t = {1, 2, 3}; local m = {}; m.__len = 41; setmetatable(t, m); setmetatable(t, nil); t[4] = nil; return #t";
    let changed = source.replace("t[4]", "t[2]");
    let unit = analyzed(source);
    let changed_unit = analyzed(&changed);
    let catalog = catalog();
    let draft = || plan::plan(&unit, &catalog, profile()).expect("valid detach draft");
    plan::validate_plan(&unit, &catalog, profile(), draft()).expect("original draft seals");
    let forged = plan::retarget_table_length_delete_draft(draft(), &changed_unit, 2.0);
    let refusal = plan::validate_plan(&changed_unit, &catalog, profile(), forged)
        .expect_err("a detached table with a numeric hole must not seal");
    let receiver = span_of(&changed, "#t") + 1;
    assert_eq!(refusal.phase, Phase::Validate);
    assert_eq!((refusal.span.start, refusal.span.end), (receiver, receiver + 1));
    assert_eq!(refusal.kind, PlanErrorKind::UnsupportedExpression { shape: BORDER_ABOVE_PRESENT });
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

#[test]
fn assigned_table_length_reads_the_live_prefix() {
    let source = "local t = {10, 20}; local n = 90; do n = #t end; return n";
    let sealed = planned(source);
    assert!(sealed.sites().is_empty());
    let calls = sealed.calls();
    let [length] = calls
        .iter()
        .filter(|call| call.origin == plan::HostOrigin::TableLength)
        .collect::<Vec<_>>()[..]
    else {
        panic!("expected one table length site");
    };
    assert_eq!(length.target.name, catalogs::RAW_LEN);
    let start = span_of(source, "#t");
    assert_eq!((length.span.start, length.span.end), (start, start + 2));

    // The compiler may discard a dead sentinel before the call. Check the
    // original destination in emitted IR, and the replacement in the live VM.
    let ir = emit::emit(&sealed).expect("emit the length rebinding");
    let [.., vm::Stmt::Let {
        index: declared,
        expr: vm::Expr::Float(sentinel),
        ..
    }, vm::Stmt::Assign {
        kind: vm::AssignmentKind::Set,
        index: assigned,
        ..
    }, vm::Stmt::Expr { .. }] = ir.stmts.as_slice()
    else {
        panic!("expected a declaration followed by a rebinding");
    };
    assert_eq!(*sentinel, 90.0);
    assert_eq!(assigned, declared);

    let program = compile_source(source);
    let import = import_index(&program, catalogs::RAW_LEN);
    let catalog = catalog();
    let existing = catalog.function(catalogs::RAW_LEN).unwrap();
    assert_eq!(program.imports[import].arity, 1);
    assert_eq!(
        program.host_import_schemas()[import].as_ref().unwrap(),
        &vm::HostImportSchema::from_function(&catalog, existing)
    );
    let decoded = decode_vmbc(&program.code);
    let [(ip, _, args)] = decoded
        .iter()
        .filter(|(_, op, args)| *op == vm::OpCode::Call && call_import(args) == import)
        .collect::<Vec<_>>()[..]
    else {
        panic!("expected one raw_len call");
    };
    assert_eq!(args[2], 1);

    for (append, want) in [(false, 2.0), (true, 3.0)] {
        let mut paused = pause_before_length(&program, *ip);
        assert_eq!(paused.stack().len(), 1, "the operand is staged");
        if append {
            append_length_key(&mut paused);
        }
        paused.set_fuel(1_000);
        assert_eq!(paused.run().unwrap(), VmStatus::Halted);
        assert_eq!(paused.stack(), [Value::Float(want)]);
    }

    // Read the inner result before leaving its scope, then read the untouched outer n.
    let shadow = "local t = {1, 2}; local n = 90; local total = 0; do local n = 80; n = #t; total = total + n end; total = total + n; return total";
    assert_eq!(run_value(shadow), Value::Float(92.0));
}

#[test]
fn assigned_table_length_reuses_border_proof_and_seal() {
    for (source, want) in [
        ("local t = {1, 2, 3}; t[3] = nil; local n = 90; n = #t; return n", 2.0),
        ("local t = {}; local n = 90; n = #t; return n", 0.0),
        ("local t = {1, 2, 3}; local n = 90; n = #t; t[2] = nil; return n", 3.0),
    ] {
        assert_eq!(run_value(source), Value::Float(want), "{source}");
    }
    for (source, shape) in [
        ("local t = {1, 2, 3}; t[2] = nil; local n = 90; n = #t; return n", BORDER_ABOVE_PRESENT),
        ("local t = {1}; local m = {}; setmetatable(t, m); local n = 90; n = #t; return n", BORDER_METATABLE),
    ] {
        let error = seal_refusal(source);
        let start = span_of(source, "#t") + 1;
        assert_eq!(error.phase, Phase::Plan, "{source}: {error}");
        assert_eq!((error.span.start, error.span.end), (start, start + 1));
        assert_eq!(error.kind, PlanErrorKind::UnsupportedExpression { shape });
    }

    let dense = "local a = {1, 2, 3, 4}; a[4] = nil; local t = {}; for i = 1, rawlen(a) do t[i] = i end; local n = 90; n = #t; return n";
    let hole = dense.replace("a[4]", "a[2]");
    assert_eq!(run_value(dense), Value::Float(3.0));
    let error = seal_refusal(&hole);
    let start = span_of(&hole, "rawlen(a)");
    assert_eq!(error.phase, Phase::Plan);
    assert_eq!((error.span.start, error.span.end), (start, start + 9));
    assert_eq!(error.kind, PlanErrorKind::UnsupportedExpression {
        shape: "numeric for rawlen bound requires a proven unique table border: a key above the border is present",
    });
    let no_length = hole.replace("local n = 90; n = #t; return n", "return rawlen(t)");
    assert_eq!(run_value(&no_length), Value::Float(1.0));

    for (source, target, shape) in [
        ("local t = {1, 2, 3}; t[2] = nil; local n = false; n = #t; return n", "n = #", "boolean local is not a number assignment target"),
        ("local t = {1}; local n = {}; n = #t; return rawlen(n)", "n = #", "table local is not a number assignment target"),
        ("local t = {1}; n = #t; return #t", "n = #", "global name assignment target"),
        ("local t = {1}; for i = 1, 1 do i = #t end; return #t", "i = #", "numeric for index is read-only"),
    ] {
        let error = seal_refusal(source);
        let start = span_of(source, target);
        assert_eq!(error.phase, Phase::Plan, "{source}: {error}");
        assert_eq!((error.span.start, error.span.end), (start, start + 1));
        assert_eq!(error.kind, PlanErrorKind::UnsupportedTarget { shape });
    }
    for excluded in [
        "local s = 'abc'; local n = 90; n = #s; return n",
        "local n = 90; n = #'abc'; return n",
        "local n = 90; n = #{1}; return n",
        "local t = {1}; local n = 90; n = #(t); return n",
        "local t = {1}; local n = 90; n = (#t); return n",
        "local t = {1}; local n = 90; n = #t + 1; return n",
        "local t = {1}; local n = 90; n, n = #t, 1; return n",
        "local t = {1}; t.field = #t; return #t",
    ] {
        assert_eq!(seal_refusal(excluded).phase, Phase::Plan, "{excluded}");
    }
    let counter = "local t = {1}; local n = 0; while n < 2 do n = n + 1; n = #t end; return n";
    let error = seal_refusal(counter);
    let start = span_of(counter, "n = #t");
    assert_eq!(error.phase, Phase::Plan);
    assert_eq!((error.span.start, error.span.end), (start, start + 6));
    assert_eq!(error.kind, PlanErrorKind::UnsupportedStatement { shape: "while counter permits no other write" });

    let source = "local u = {}; local t = {1, 2, 3}; t[4] = nil; local n = 90; n = #t; return n";
    let unit = analyzed(source);
    let catalog = catalog();
    let draft = plan::plan(&unit, &catalog, profile()).unwrap();
    plan::validate_plan(&unit, &catalog, profile(), draft).unwrap();
    for (changed, key, binding_changed) in [
        (source.replace("t[4]", "t[2]"), 2.0, false),
        (source.replace("#t", "#u"), 4.0, true),
    ] {
        let changed_unit = analyzed(&changed);
        let draft = plan::plan(&unit, &catalog, profile()).unwrap();
        let forged = plan::retarget_table_length_delete_draft(draft, &changed_unit, key);
        let error = plan::validate_plan(&changed_unit, &catalog, profile(), forged)
            .expect_err("the seal must reprove the assignment's operand and border");
        let start = span_of(source, "#t") + 1;
        assert_eq!(error.phase, Phase::Validate);
        assert_eq!((error.span.start, error.span.end), (start, start + 1));
        if binding_changed {
            assert!(matches!(error.kind, PlanErrorKind::ForeignBinding { .. }), "{error}");
        } else {
            assert_eq!(error.kind, PlanErrorKind::UnsupportedExpression { shape: BORDER_ABOVE_PRESENT });
        }
    }
}

const ASSIGNMENT_PREFIX_CONTROL: &str = "local t = {1, 2}\nlocal n = 90\ndo n =  1 end\n";
const ASSIGNMENT_SAFEPOINT_TAIL: &str = "local last = {7.0}\nreturn 9.0\n";

#[test]
fn assigned_table_length_stays_out_of_specialized_prefixes() {
    use plan::CallablePlan;

    let catalog = catalog();
    let mut admitted = Vec::new();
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
        let control = format!("{ASSIGNMENT_PREFIX_CONTROL}{tail}");
        let sealed = plan::seal_source(&control, &catalog)
            .unwrap_or_else(|error| panic!("{route} control must seal: {error}"));
        assert!(
            matches!(
                (route, sealed.callable()),
                ("producer", Some(CallablePlan::FloatProducer(_)))
                    | ("zero-argument collect", Some(CallablePlan::ZeroArgCollect(_)))
                    | ("pending table argument", Some(CallablePlan::PendingTableArgument(_)))
                    | ("allocation safepoint", Some(CallablePlan::AllocationSafepoint(_)))
            ),
            "{route} control must select the specialized seal"
        );

        let source = control.replacen("n =  1", "n = #t", 1);
        match plan::plan_specialized_prefix_for_test(&source, &catalog, route) {
            Ok(_) => admitted.push(route),
            Err(error) => {
                let start = span_of(&source, "#t");
                assert_eq!(error.phase, Phase::Plan, "{route}: {error}");
                assert_eq!((error.span.start, error.span.end), (start, start + 2), "{route}: {error}");
                assert_eq!(error.kind, PlanErrorKind::UnsupportedExpression {
                    shape: "number local assignment value must be a decimal number literal, not a compound expression",
                }, "{route}: {error}");
            }
        }
    }
    assert!(admitted.is_empty(), "specialized planning admitted n = #t: {admitted:?}");

    // The safepoint's existing fallback can still seal this as an ordinary
    // chunk, where the dense table receives both proof passes.
    let source = format!("{ASSIGNMENT_PREFIX_CONTROL}{ASSIGNMENT_SAFEPOINT_TAIL}")
        .replacen("n =  1", "n = #t", 1);
    assert!(plan::seal_source(&source, &catalog).unwrap().callable().is_none());
}

#[test]
fn assigned_table_length_specialized_seal_rejects_the_assignment_draft() {
    let catalog = catalog();
    let control = format!("{ASSIGNMENT_PREFIX_CONTROL}{ASSIGNMENT_SAFEPOINT_TAIL}");
    let source = control.replacen("n =  1", "n = #t", 1);
    let unit = analyzed(&source);
    let draft = || plan::plan(&unit, &catalog, profile()).expect("ordinary assignment plans");
    plan::validate_plan(&unit, &catalog, profile(), draft()).expect("ordinary assignment seals");
    let safepoint = plan::seal_source(&control, &catalog).expect("safepoint control seals");
    let error = plan::validate_prefix_in_safepoint_for_test(&catalog, draft(), safepoint)
        .expect_err("allocation safepoint Validate admitted the ordinary n = #t draft");
    let start = span_of(&source, "#t");
    assert_eq!(error.phase, Phase::Validate);
    assert_eq!((error.span.start, error.span.end), (start, start + 2));
    assert_eq!(error.kind, PlanErrorKind::UnsupportedExpression {
        shape: "table length assignment requires the ordinary whole-chunk seal",
    });
}

#[test]
fn local_table_length_reads_the_live_prefix() {
    use vm::HostImportSchema;

    let source = "local t = {10,20}; local n = #t; n = n + 1; return n";
    let sealed = planned(source);
    assert!(sealed.sites().is_empty(), "the operator is not a source call");
    let calls = sealed.calls();
    assert_eq!(calls.len(), 5);
    let length = &calls[3];
    assert_eq!(length.origin, plan::HostOrigin::TableLength);
    assert_eq!(length.target.name, catalogs::RAW_LEN);
    assert_eq!(
        (length.span.start, length.span.end),
        (span_of(source, "#t"), span_of(source, "#t") + 2)
    );

    let program = compile_source(source);
    let import = program
        .imports
        .iter()
        .position(|import| import.name == catalogs::RAW_LEN)
        .expect("existing raw_len import");
    let catalog = catalog();
    let existing = catalog.function(catalogs::RAW_LEN).unwrap();
    assert_eq!(
        program.host_import_schemas()[import].as_ref().unwrap(),
        &HostImportSchema::from_function(&catalog, existing)
    );
    let decoded = decode_vmbc(&program.code);
    let [(ip, _, args)] = decoded
        .iter()
        .filter(|(_, op, args)| *op == vm::OpCode::Call && call_import(args) == import)
        .collect::<Vec<_>>()[..]
    else {
        panic!("expected exactly one raw_len call");
    };
    assert_eq!(args[2], 1);
    assert_eq!(run_value(source), Value::Float(3.0));
    assert_eq!(run_with_appended_length_key(program, *ip), [Value::Float(4.0)]);
}

#[test]
fn local_table_length_reuses_border_proof_and_seal() {
    for (source, want) in [
        ("local t = {}; local n = #t; return n", 0.0),
        ("local t = {1, 2, 3}; t[3] = nil; local n = #t; return n", 2.0),
        // The initializer reads at this point, before the later hole exists.
        ("local t = {1, 2, 3}; local n = #t; t[2] = nil; return n", 3.0),
        // The initializer refers to the previous binding, not its own slot.
        ("local t = {1, 2}; local t = #t; return t", 2.0),
    ] {
        assert_eq!(run_value(source), Value::Float(want), "{source}");
    }
    for (source, shape) in [
        ("local t = {1, 2, 3}; t[2] = nil; local n = #t; return n", BORDER_ABOVE_PRESENT),
        ("local t = {1}; local m = {}; setmetatable(t, m); local n = #t; return n", BORDER_METATABLE),
    ] {
        let error = seal_refusal(source);
        let start = span_of(source, "#t") + 1;
        assert_eq!(error.phase, Phase::Plan, "{source}: {error}");
        assert_eq!((error.span.start, error.span.end), (start, start + 1));
        assert_eq!(error.kind, PlanErrorKind::UnsupportedExpression { shape });
    }

    let source = "local u = {}; local t = {1, 2, 3}; t[4] = nil; local n = #t; return n";
    let unit = analyzed(source);
    let catalog = catalog();
    let draft = plan::plan(&unit, &catalog, profile()).unwrap();
    plan::validate_plan(&unit, &catalog, profile(), draft).unwrap();

    let changed = source.replace("t[4]", "t[2]");
    let changed_unit = analyzed(&changed);
    let draft = plan::plan(&unit, &catalog, profile()).unwrap();
    let forged = plan::retarget_table_length_delete_draft(draft, &changed_unit, 2.0);
    let error = plan::validate_plan(&changed_unit, &catalog, profile(), forged)
        .expect_err("the seal must re-derive the border before binding n");
    let start = span_of(source, "#t") + 1;
    assert_eq!(error.phase, Phase::Validate);
    assert_eq!((error.span.start, error.span.end), (start, start + 1));
    assert_eq!(error.kind, PlanErrorKind::UnsupportedExpression { shape: BORDER_ABOVE_PRESENT });

    // Both names refer to real tables with unique borders. The unchanged
    // draft nevertheless refers to the wrong binding for this source use.
    let switched = source.replace("#t", "#u");
    let switched_unit = analyzed(&switched);
    let draft = plan::plan(&unit, &catalog, profile()).unwrap();
    let forged = plan::retarget_table_length_delete_draft(draft, &switched_unit, 4.0);
    let error = plan::validate_plan(&switched_unit, &catalog, profile(), forged)
        .expect_err("the seal must match the operand to the resolver's binding");
    assert_eq!(error.phase, Phase::Validate);
    assert_eq!((error.span.start, error.span.end), (start, start + 1));
    assert!(matches!(error.kind, PlanErrorKind::ForeignBinding { .. }), "{error}");

    for excluded in [
        "local s = 'abc'; local n = #s; return n",
        "local n = #'abc'; return n",
        "local n = #{1}; return n",
        "local t = {1}; local n = #(t); return n",
        "local t = {1}; local n = #t + 1; return n",
    ] {
        assert_eq!(seal_refusal(excluded).phase, Phase::Plan, "{excluded}");
    }

    let dense = "local a = {1, 2, 3, 4}; a[4] = nil; local t = {}; for i = 1, rawlen(a) do t[i] = i end; local n = #t; return n";
    let hole = dense.replace("a[4]", "a[2]");
    assert_eq!(run_value(dense), Value::Float(3.0));
    let error = seal_refusal(&hole);
    let start = span_of(&hole, "rawlen(a)");
    assert_eq!(error.phase, Phase::Plan);
    assert_eq!((error.span.start, error.span.end), (start, start + 9));
    assert_eq!(error.kind, PlanErrorKind::UnsupportedExpression {
        shape: "numeric for rawlen bound requires a proven unique table border: a key above the border is present",
    });
    let no_length = hole.replace("local n = #t; return n", "return rawlen(t)");
    assert_eq!(run_value(&no_length), Value::Float(1.0));
}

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
        ("local t = {1, 2}; t[1] = nil; return #t", BORDER_ABOVE_PRESENT),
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

#[test]
fn terminal_table_length_is_reproved_at_seal() {
    // `t[4] = nil` deletes a key that was already absent, so the border stays
    // three. The changed source spells the same width and deletes key two
    // instead, leaving three present above the first gap.
    let source = "local t = {1, 2, 3}; t[4] = nil; return #t";
    let changed = "local t = {1, 2, 3}; t[2] = nil; return #t";
    let unit = analyzed(source);
    let changed_unit = analyzed(changed);
    let catalog = catalog();
    let draft = plan::plan(&unit, &catalog, profile()).expect("valid table length draft");
    plan::validate_plan(&unit, &catalog, profile(), draft).expect("original draft seals");
    assert_eq!(run_value(source), Value::Float(3.0));

    let draft = plan::plan(&unit, &catalog, profile()).unwrap();
    let forged = plan::retarget_table_length_delete_draft(draft, &changed_unit, 2.0);
    let error = plan::validate_plan(&changed_unit, &catalog, profile(), forged)
        .expect_err("a stale border proof with matching spans must not seal");
    let start = span_of(changed, "#t") + 1;
    assert_eq!(error.phase, Phase::Validate);
    assert_eq!((error.span.start, error.span.end), (start, start + 1));
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedExpression {
            shape: BORDER_ABOVE_PRESENT,
        },
    );

    // The same source is refused for the same fact while planning, so the seal
    // refusal is the re-derived border proof and not a shape reconciliation.
    let planned_refusal = plan_error(changed);
    assert_eq!(planned_refusal.phase, Phase::Plan);
    assert_eq!(planned_refusal.kind, error.kind);
}

/// A numeric-for `rawlen` bound in a chunk whose terminal `#t` needs a unique
/// border must itself agree on both runtimes. Strict Lua answers the first
/// prefix, LuaJIT keeps probing past a hole, so a dense bound or a deleted
/// suffix has one trip count everywhere and an interior hole has none.
#[test]
fn terminal_table_length_requires_unique_rawlen_loop_bound() {
    for source in [
        "local a = {1, 2, 3}; local t = {}; for i = 1, rawlen(a) do t[i] = i end; return #t",
        "local a = {1, 2, 3, 4}; a[4] = nil; local t = {}; for i = 1, rawlen(a) do t[i] = i end; return #t",
    ] {
        assert_eq!(run_value(source), Value::Float(3.0), "{source}");
    }

    // Key two is deleted but keys three and four stay present: the first
    // prefix is one and LuaJIT's border is four, so both the loop and the
    // future `#t` are unprovable and the bound is refused at its own span.
    let hole = "local a = {1, 2, 3, 4}; a[2] = nil; local t = {}; for i = 1, rawlen(a) do t[i] = i end; return #t";
    let expected = PlanErrorKind::UnsupportedExpression {
        shape: "numeric for rawlen bound requires a proven unique table border: a key above the border is present",
    };
    let error = plan_error(hole);
    assert_eq!(error.phase, Phase::Plan);
    assert_eq!(error.kind, expected, "{error}");
    let start = span_of(hole, "rawlen(a)");
    assert_eq!((error.span.start, error.span.end), (start, start + 9), "{error}");
    assert_eq!(plan_error(hole).kind, expected, "the Plan refusal is stable");

    // The seal re-derives the same fact: the draft was planned from a
    // suffix delete and only the bound-table delete key moves, at the same
    // width and with every span and node kind left in place.
    let dense = "local a = {1, 2, 3, 4}; a[4] = nil; local t = {}; for i = 1, rawlen(a) do t[i] = i end; return #t";
    let changed = "local a = {1, 2, 3, 4}; a[2] = nil; local t = {}; for i = 1, rawlen(a) do t[i] = i end; return #t";
    let unit = analyzed(dense);
    let changed_unit = analyzed(changed);
    let catalog = catalog();
    let draft = plan::plan(&unit, &catalog, profile()).expect("valid bound draft");
    plan::validate_plan(&unit, &catalog, profile(), draft).expect("clean bound draft seals");
    let draft = plan::plan(&unit, &catalog, profile()).unwrap();
    let forged = plan::retarget_table_length_delete_draft(draft, &changed_unit, 2.0);
    let error = plan::validate_plan(&changed_unit, &catalog, profile(), forged)
        .expect_err("a suffix-delete bound proof must not seal an interior delete");
    assert_eq!(error.phase, Phase::Validate);
    assert_eq!(error.kind, expected, "{error}");
    let start = span_of(changed, "rawlen(a)");
    assert_eq!((error.span.start, error.span.end), (start, start + 9), "{error}");
    assert_eq!(plan_error(changed).kind, expected, "{error}");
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
    format!(
        "{ZERO_ARG_COLLECT_PREFIX}local function sweep()\n{body}\nend\nreturn {tail}\n"
    )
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

#[test]
fn strict_lexical_table_result_compiles_across_child_and_caller_collection() {
    use vm::{OpCode, TypeSchema};

    let program = compile_source(LEXICAL_TABLE_RESULT_SOURCE);
    let code = decode_vmbc(&program.code);
    let regions = &program.function_regions;
    assert_eq!(regions.len(), 2, "one caller and one lexical child");
    let caller = regions
        .iter()
        .find(|region| region.prototype_id.is_none())
        .expect("caller region");
    let child = regions
        .iter()
        .find(|region| region.prototype_id.is_some())
        .expect("child region");
    let prototype = &program.callable_prototypes[child.prototype_id.unwrap() as usize];
    assert!(
        prototype.capture_slots.is_empty(),
        "the child has no captures"
    );
    let Some(TypeSchema::Callable { result, .. }) = &prototype.schema else {
        panic!("expected a typed child prototype: {prototype:?}");
    };
    assert_eq!(
        result.as_ref(),
        &TypeSchema::Array(Box::new(TypeSchema::Unknown))
    );

    let in_region = |ip: usize, region: &vm::FunctionRegion| {
        (region.start_ip as usize..region.end_ip as usize).contains(&ip)
    };
    let calls: Vec<_> = code
        .iter()
        .enumerate()
        .filter(|(_, (_, op, _))| matches!(op, OpCode::CallValue | OpCode::CallScript))
        .collect();
    let [(call_index, (call_ip, OpCode::CallValue, args))] = calls.as_slice() else {
        panic!("expected one lexical CallValue, got {calls:?}");
    };
    assert!(in_region(*call_ip, caller));
    assert_eq!(prototype.arity, 0);
    assert_eq!(args.as_slice(), &[0]);
    let (store_ip, store_op, _) = &code[call_index + 1];
    assert!(in_region(*store_ip, caller));
    assert_eq!(
        *store_op,
        OpCode::Stloc,
        "store the returned value in the caller"
    );

    let collect_import = import_index(&program, "lua_internal::collect");
    let collections: Vec<_> = code
        .iter()
        .filter_map(|(ip, op, args)| {
            (*op == OpCode::Call && call_import(args) == collect_import).then_some(*ip)
        })
        .collect();
    assert_eq!(
        collections.len(),
        2,
        "one explicit collection per activation"
    );
    assert_eq!(
        collections
            .iter()
            .filter(|&&ip| in_region(ip, child))
            .count(),
        1
    );
    assert_eq!(
        collections
            .iter()
            .filter(|&&ip| in_region(ip, caller) && ip > *store_ip)
            .count(),
        1
    );
}

#[test]
fn strict_lexical_table_result_reproves_return_binding_before_emission() {
    let validate = plan::lexical_table_result::validate_return_binding_for_test;
    let source = LEXICAL_TABLE_RESULT_SOURCE;
    let catalog = catalog();
    validate(source, &catalog, false).expect("unmodified draft");
    let err = validate(source, &catalog, true).unwrap_err();
    let start = span_of(source, "return t") + "return ".len() as u32;
    assert_eq!(err.phase, Phase::Validate);
    assert!(matches!(err.kind, PlanErrorKind::ShapeMismatch { .. }));
    assert_eq!((err.span.start, err.span.end), (start, start + 1));
}

#[test]
fn strict_zero_arg_collect_value_call_refuses_unproved_shapes() {
    let good_body = "  collectgarbage('collect')\n  return 41";
    let standard = zero_arg_source(good_body, "sweep()");

    // Control: the admitted shape seals through the production entry.
    plan::seal_source(&standard, &catalog()).expect("control zero-arg collect seals");

    let top_level_if = format!(
        "{ZERO_ARG_COLLECT_PREFIX}local gate = {{}}\nif next(gate) == nil then\n  local inner = {{}}\nend\nlocal function sweep()\n  collectgarbage('collect')\n  return 41\nend\nreturn sweep()\n"
    );
    let nested_do_if = format!(
        "{ZERO_ARG_COLLECT_PREFIX}local gate = {{}}\ndo\n  if next(gate) == nil then\n    local inner = {{}}\n  end\nend\nlocal function sweep()\n  collectgarbage('collect')\n  return 41\nend\nreturn sweep()\n"
    );

    let refusals = [
        (
            "if prefix",
            top_level_if.clone(),
            PlanErrorKind::UnsupportedStatement {
                shape: "if in zero-argument collect prefix",
            },
        ),
        (
            "nested do if prefix",
            nested_do_if.clone(),
            PlanErrorKind::UnsupportedStatement {
                shape: "if in zero-argument collect prefix",
            },
        ),
        (
            "shadowed collectgarbage",
            format!(
                "local collectgarbage = {{}}\n{standard}"
            ),
            PlanErrorKind::ShadowedBuiltin {
                spelling: "collectgarbage".into(),
                binding: 0,
            },
        ),
        (
            "count mode",
            zero_arg_source("  collectgarbage('count')\n  return 41", "sweep()"),
            PlanErrorKind::UnsupportedStatement {
                shape: "collectgarbage mode",
            },
        ),
        (
            "missing mode",
            zero_arg_source("  collectgarbage()\n  return 41", "sweep()"),
            PlanErrorKind::UnsupportedStatement {
                shape: "collectgarbage('collect') literal mode",
            },
        ),
        (
            "extra collect statement",
            zero_arg_source(
                "  collectgarbage('collect')\n  collectgarbage('collect')\n  return 41",
                "sweep()",
            ),
            PlanErrorKind::UnsupportedStatement {
                shape: "collect then finite decimal return",
            },
        ),
        (
            "arithmetic return",
            zero_arg_source(
                "  collectgarbage('collect')\n  return 41 + 1",
                "sweep()",
            ),
            PlanErrorKind::UnsupportedStatement {
                shape: "one finite decimal return token",
            },
        ),
        (
            "non-finite return",
            zero_arg_source("  collectgarbage('collect')\n  return 1e999", "sweep()"),
            PlanErrorKind::UnsupportedStatement {
                shape: "non-finite number literal",
            },
        ),
        (
            "captured return",
            zero_arg_source("  collectgarbage('collect')\n  return child", "sweep()"),
            PlanErrorKind::UnsupportedStatement {
                shape: "one finite decimal return token",
            },
        ),
        (
            "call with an argument",
            zero_arg_source(good_body, "sweep(1)"),
            PlanErrorKind::WrongArity {
                expected: 0,
                actual: 1,
            },
        ),
        (
            "wrong callee binding",
            zero_arg_source(good_body, "root()"),
            PlanErrorKind::UnsupportedCall {
                shape: "terminal call to the declared lexical function",
            },
        ),
        (
            "guest parameter",
            format!(
                "{ZERO_ARG_COLLECT_PREFIX}local function sweep(x)\n  collectgarbage('collect')\n  return 41\nend\nreturn sweep()\n"
            ),
            PlanErrorKind::UnsupportedStatement {
                shape: "local function",
            },
        ),
        (
            "vararg",
            format!(
                "{ZERO_ARG_COLLECT_PREFIX}local function sweep(...)\n  collectgarbage('collect')\n  return 41\nend\nreturn sweep()\n"
            ),
            PlanErrorKind::UnsupportedStatement {
                shape: "local function",
            },
        ),
    ];

    for (name, source, expected) in refusals {
        let error = plan::seal_source(&source, &catalog())
            .err()
            .unwrap_or_else(|| panic!("{name}: the source was sealed"));
        assert_eq!(error.phase, Phase::Plan, "{name}: {error}");
        assert_eq!(error.kind, expected, "{name}: {error}");
    }

    for (name, source) in [
        ("if prefix", &top_level_if),
        ("nested do if prefix", &nested_do_if),
    ] {
        let error = plan::seal_source(source, &catalog())
            .err()
            .unwrap_or_else(|| panic!("{name}: the source was sealed"));
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedStatement {
                shape: "if in zero-argument collect prefix",
            },
            "{name}: {error}"
        );
        assert_eq!(
            error.span.start,
            span_of(source, "if next(gate)"),
            "{name}: the refusal must name the branch, not the declaration"
        );
    }

    // The frozen sixteen-slot packet still admits its exact width.
    let mut sixteen = String::new();
    for index in 0..16 {
        sixteen.push_str(&format!("local t{index} = {{}}\n"));
    }
    sixteen.push_str(
        "local function sweep()\n  collectgarbage('collect')\n  return 41\nend\nreturn sweep()\n",
    );
    let sealed = plan::seal_source(&sixteen, &catalog()).expect("sixteen roots fit the packet");
    let collect = sealed
        .sites()
        .iter()
        .find(|site| site.decision.op() == BuiltinOp::CollectGarbageCollect)
        .expect("one ordinary collection site");
    assert_eq!(collect.roots.len(), 16, "the packet is exactly full");

    // Seventeen visible caller tables exceed the frozen sixteen-slot packet.
    let mut crowded = String::new();
    for index in 0..17 {
        crowded.push_str(&format!("local t{index} = {{}}\n"));
    }
    crowded.push_str("local function sweep()\n  collectgarbage('collect')\n  return 41\nend\nreturn sweep()\n");
    let error = plan::seal_source(&crowded, &catalog())
        .expect_err("seventeen roots must exceed the packet cap");
    assert_eq!(error.phase, Phase::Plan, "{error}");
    assert_eq!(
        error.kind,
        PlanErrorKind::CapExceeded {
            cap: "collection_roots",
            used: 17,
            limit: 16,
        },
        "{error}"
    );
}

#[test]
fn strict_zero_arg_collect_value_call_reproves_caller_roots_at_seal() {
    let source = zero_arg_source(
        "  collectgarbage('collect')\n  return 41",
        "sweep()",
    );
    let unit = analyzed(&source);
    let sealed = plan::seal_source(&source, &catalog()).expect("control seals");
    let collect_start = span_of(&source, "collectgarbage('collect')");
    let collect_end = collect_start + u32::try_from("collectgarbage('collect')".len()).unwrap();

    // The operation proof is the first thing the re-read associates with the
    // checked site. A site relabelled as the count mode while the child
    // statement still spells `collectgarbage('collect')` must be refused at
    // the whole collect span by the seal itself, not deferred to the shared
    // site pass.
    let error = plan::zero_arg_collect::seal_with_forged_site_operation(
        &unit,
        &catalog(),
        profile(),
    )
    .expect_err("a forged site operation must not reach emission");
    assert_eq!(error.phase, Phase::Validate, "{error}");
    assert_eq!(
        (error.span.start, error.span.end),
        (collect_start, collect_end),
        "the operation refusal must name the re-read collect span: {error}"
    );
    assert!(
        matches!(
            &error.kind,
            PlanErrorKind::ShapeMismatch { ast_shape, .. }
                if ast_shape == "collectgarbage('collect') operation"
        ),
        "{error}"
    );

    // The callee evidence is separate: the site still claims the collect
    // decision and the right span, but its callee name was forged. The seal's
    // re-read of the unshadowed `collectgarbage` use must reject it.
    let error = plan::zero_arg_collect::seal_with_forged_site_callee(
        &unit,
        &catalog(),
        profile(),
    )
    .expect_err("a forged site callee must not reach emission");
    assert_eq!(error.phase, Phase::Validate, "{error}");
    assert_eq!(
        (error.span.start, error.span.end),
        (collect_start, collect_end),
        "the callee refusal must name the re-read collect span: {error}"
    );
    assert!(
        matches!(
            &error.kind,
            PlanErrorKind::ShapeMismatch { ast_shape, .. }
                if ast_shape == "collectgarbage('collect') callee"
        ),
        "{error}"
    );

    // The single literal argument is separate again: same operation, same
    // callee, but the site's argument value was forged to the count mode.
    let error = plan::zero_arg_collect::seal_with_forged_site_argument(
        &unit,
        &catalog(),
        profile(),
    )
    .expect_err("a forged site argument must not reach emission");
    assert_eq!(error.phase, Phase::Validate, "{error}");
    assert_eq!(
        (error.span.start, error.span.end),
        (collect_start, collect_end),
        "the argument refusal must name the re-read collect span: {error}"
    );
    assert!(
        matches!(
            &error.kind,
            PlanErrorKind::ShapeMismatch { ast_shape, .. }
                if ast_shape == "collectgarbage('collect') argument"
        ),
        "{error}"
    );

    // The sealed plan and the checked site must name one collect operation.
    // Point the plan field at the caller's last host call while the site record
    // keeps the child collection: Validate must bind both and refuse.
    let finish = u32::try_from(sealed.calls().len() - 1).expect("call count fits");
    let error = plan::zero_arg_collect::seal_with_swapped_collect_call(&unit, &catalog(), profile())
        .expect_err("a swapped collect operation must not reach emission");
    assert_eq!(error.phase, Phase::Validate, "{error}");
    assert_eq!(
        error.kind,
        PlanErrorKind::CallOwnerMismatch { call: finish },
        "{error}"
    );

    // Keep every shape and ledger gate: same root count, same call and site
    // records. Replace the needed `mode` root with the expired `do` local.
    let error = plan::zero_arg_collect::seal_with_stale_root(&unit, &catalog(), profile())
        .expect_err("an expired binding must not stand in for a live root");
    assert_eq!(error.phase, Phase::Validate, "{error}");
    let orphan = unit
        .resolution()
        .bindings
        .iter()
        .position(|binding| binding.name == b"orphan")
        .expect("fixture orphan binding");
    assert!(
        matches!(error.kind, PlanErrorKind::RootNotLive { binding, .. } if binding == orphan),
        "{error}"
    );
}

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

#[test]
fn strict_allocation_safepoint_reproves_live_roots_and_suffix() {
    use plan::{CallablePlan, CompilerOp, HostOrigin};

    let source = ALLOCATION_SAFEPOINT_SOURCE;
    let sealed = plan::seal_source(source, &catalog()).expect("allocation safepoint seals");
    let Some(CallablePlan::AllocationSafepoint(safepoint)) = sealed.callable() else {
        panic!("the selected shape must be the allocation safepoint");
    };

    // Binding identity: the penultimate one-local is the fresh table local
    // declared by exactly that name, and it is live at the terminal return.
    assert_eq!(sealed.bindings()[safepoint.binding].name, "t");
    assert_eq!(
        sealed.bindings()[safepoint.binding].kind,
        plan::BindingKindPlan::TableLocal
    );
    assert_eq!(
        sealed.bindings()[safepoint.binding].decl_span,
        safepoint.name_span
    );

    // The exact packet is the four visible caller tables. The `do` local is
    // expired, so it can neither be a root nor keep the weak orphan alive.
    let names = safepoint
        .roots
        .iter()
        .map(|binding| sealed.bindings()[*binding].name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, ["root", "child", "weak", "mode"]);
    assert!(
        safepoint
            .roots
            .iter()
            .all(|binding| sealed.bindings()[*binding].kind.is_table()),
        "the packet admits tables only"
    );

    // The selected constructor is the one private operation. The immediate
    // write and the terminal return keep the ordinary compiler operations.
    assert_eq!(
        sealed.calls()[safepoint.alloc as usize].origin,
        HostOrigin::SafepointNewTable
    );
    assert_eq!(
        sealed.calls()[safepoint.alloc as usize].target.name,
        "lua_internal::new_table_at_safepoint"
    );
    assert_eq!(
        sealed.calls()[safepoint.alloc as usize].target.params,
        [vm::HostTypeSchema::Unknown]
    );
    assert_eq!(
        sealed.calls()[safepoint.edge as usize].origin,
        HostOrigin::Compiler(CompilerOp::SetEdge)
    );
    assert_eq!(
        sealed.calls()[safepoint.finish as usize].origin,
        HostOrigin::Compiler(CompilerOp::ReturnScalar)
    );

    // Suffix confinement: no source call site, hence no collection or other
    // host-bearing observation, sits between the constructor and the return.
    for site in sealed.sites() {
        assert!(
            site.span.start < safepoint.table_span.start || site.span.end > safepoint.return_span.end,
            "site {:?} sits inside the satisfiable suffix",
            site.span
        );
    }
    // The constructor, the immediate write and the terminal return are the
    // contiguous last three plan calls.
    let calls = sealed.calls();
    assert_eq!(
        calls.len(),
        usize::try_from(safepoint.finish).unwrap() + 1,
        "the terminal return is the last plan call"
    );
    assert_eq!((calls.len() - 3) as u32, safepoint.alloc);
    assert_eq!((calls.len() - 2) as u32, safepoint.edge);

    // The emitted program carries the exact private import once, with the
    // one-argument packed root packet. The prefix's own constructors keep the
    // original zero-argument `new_table`.
    let program = compile_source(source);
    assert_eq!(
        program
            .imports
            .iter()
            .filter(|import| import.name == "lua_internal::new_table_at_safepoint")
            .count(),
        1
    );
    let alloc_index = import_index(&program, "lua_internal::new_table_at_safepoint");
    assert_eq!(program.imports[alloc_index].arity, 1);
    let zero_arg = import_index(&program, "lua_internal::new_table");
    assert_eq!(program.imports[zero_arg].arity, 0);
    let code = decode_vmbc(&program.code);
    let edge_index = import_index(&program, "lua_internal::set_edge");
    let finish_index = import_index(&program, "lua_internal::return_scalar");
    let mut constructor = None;
    let mut write = None;
    let mut finish = None;
    for (ip, op, args) in &code {
        if *op != vm::OpCode::Call {
            continue;
        }
        let import = call_import(args);
        if import == alloc_index {
            assert_eq!(args[2], 1, "the constructor receives one root packet");
            assert!(constructor.is_none(), "exactly one selected allocation");
            constructor = Some(*ip);
        } else if constructor.is_some() && write.is_none() && import == edge_index {
            write = Some(*ip);
        } else if write.is_some() && finish.is_none() && import == finish_index {
            finish = Some(*ip);
        }
    }
    let (constructor, write, finish) = (
        constructor.expect("constructor"),
        write.expect("immediate write"),
        finish.expect("terminal return"),
    );
    assert!(constructor < write && write < finish);
    // Nothing but the result store sits between the constructor and the
    // immediate write.
    let constructor_pos = code
        .iter()
        .position(|(ip, _, _)| *ip == constructor)
        .unwrap();
    let next = code.get(constructor_pos + 1).unwrap();
    assert_eq!(next.1, vm::OpCode::Stloc, "the result is installed directly");
    let write_pos = code
        .iter()
        .position(|(ip, _, _)| *ip == write)
        .unwrap();
    for (_, op, _) in &code[constructor_pos + 1..write_pos] {
        assert!(
            matches!(
                op,
                vm::OpCode::Ldc | vm::OpCode::Ldloc | vm::OpCode::Stloc
            ),
            "only the result store and constant/register loads may sit before the \
             immediate write, got {op:?}"
        );
    }
    assert!(
        write_pos > constructor_pos + 1,
        "the immediate write follows the result store with no host call between"
    );

    // The private name is deliberately absent from the main catalog: it
    // exists only through the separately fingerprinted exact catalog.
    assert!(
        catalog()
            .function("lua_internal::new_table_at_safepoint")
            .is_none()
    );
    assert!(
        crate::host_owner::allocation_safepoint_catalog()
            .unwrap()
            .function("lua_internal::new_table_at_safepoint")
            .is_some()
    );

    // Near miss: two elements is not the selected shape, so it falls back to
    // the unchanged zero-argument constructor and no private import.
    let two = "local t = {1.0, 2.0}\nreturn 9.0\n";
    let fallback = compile_source(two);
    assert!(
        fallback
            .imports
            .iter()
            .all(|import| import.name != "lua_internal::new_table_at_safepoint"),
        "a near miss must keep the original plan"
    );
    let plain = import_index(&fallback, "lua_internal::new_table");
    assert_eq!(fallback.imports[plain].arity, 0);
    let plain_calls = decode_vmbc(&fallback.code)
        .into_iter()
        .filter(|(_, op, args)| *op == vm::OpCode::Call && call_import(args) == plain)
        .count();
    assert_eq!(plain_calls, 1, "the unchanged constructor still runs once");

    // A non-straight-line prefix is not selected. The source keeps the
    // original strict plan, its original diagnostics after that path decides,
    // and the unchanged zero-argument constructor. The seal never owns a
    // branch it cannot emit.
    let branch = "if 1.0 < 2.0 then\n  local ok = {}\nend\nlocal t = {7.0}\nreturn 9.0\n";
    let branch_plan = plan::seal_source(branch, &catalog())
        .expect("a non-straight prefix keeps the original strict plan");
    assert!(
        branch_plan.callable().is_none(),
        "the allocation seal must not claim a branch prefix"
    );
    let branch_program = compile_source(branch);
    assert!(
        branch_program
            .imports
            .iter()
            .all(|import| import.name != "lua_internal::new_table_at_safepoint"),
        "the original plan projects no private constructor"
    );
    let plain = import_index(&branch_program, "lua_internal::new_table");
    assert_eq!(branch_program.imports[plain].arity, 0);
    assert_eq!(
        decode_vmbc(&branch_program.code)
            .into_iter()
            .filter(|(_, op, args)| *op == vm::OpCode::Call && call_import(args) == plain)
            .count(),
        2,
        "the prefix and the penultimate constructor both keep the ordinary import"
    );

    // Sixteen visible caller tables plus the reserved result exceed the batch,
    // so the seal does not claim the source. The executable source keeps the
    // original zero-argument constructor and stays runnable.
    let sixteen_tables = {
        let mut source = String::new();
        for index in 0..16 {
            source.push_str(&format!("local t{index} = {{}}\n"));
        }
        source.push_str("local t = {7.0}\nreturn 9.0\n");
        source
    };
    let sixteen_plan = plan::seal_source(&sixteen_tables, &catalog())
        .expect("sixteen caller roots keep the original strict plan");
    assert!(
        sixteen_plan.callable().is_none(),
        "the result room is charged before the seal selects a packet"
    );
    let sixteen_program = compile_source(&sixteen_tables);
    assert!(
        sixteen_program
            .imports
            .iter()
            .all(|import| import.name != "lua_internal::new_table_at_safepoint"),
        "sixteen caller roots project no private constructor"
    );
    let plain = import_index(&sixteen_program, "lua_internal::new_table");
    assert_eq!(sixteen_program.imports[plain].arity, 0);

    // Seventeen visible tables exceed the charge even more and similarly fall
    // back to the completely original path.
    let seventeen_tables = {
        let mut source = String::new();
        for index in 0..17 {
            source.push_str(&format!("local t{index} = {{}}\n"));
        }
        source.push_str("local t = {7.0}\nreturn 9.0\n");
        source
    };
    let seventeen_plan = plan::seal_source(&seventeen_tables, &catalog())
        .expect("seventeen caller roots keep the original strict plan");
    assert!(seventeen_plan.callable().is_none());
    let seventeen_program = compile_source(&seventeen_tables);
    assert!(
        seventeen_program
            .imports
            .iter()
            .all(|import| import.name != "lua_internal::new_table_at_safepoint")
    );
    let plain = import_index(&seventeen_program, "lua_internal::new_table");
    assert_eq!(seventeen_program.imports[plain].arity, 0);

    // A source whose original plan exactly fills the instruction cap still
    // compiles. The seal's one extra packed-packet instruction would exceed
    // that cap, so only the added budget charge disqualifies it and the whole
    // original path must be restored.
    let mut packed = String::from("local t = {}\n");
    for _ in 0..123 {
        packed.push_str("t[1] = 1.0\n");
    }
    packed.push_str("local u = {7.0}\nreturn 9.0\n");
    let packed_plan = plan::seal_source(&packed, &catalog())
        .expect("the original plan is exactly at the instruction cap");
    assert!(
        packed_plan.callable().is_none(),
        "only the seal's added packing charge exceeds the cap"
    );
    assert_eq!(packed_plan.budget().instructions, S1A_CAPS.instructions);
    let packed_program = compile_source(&packed);
    assert!(
        packed_program
            .imports
            .iter()
            .all(|import| import.name != "lua_internal::new_table_at_safepoint"),
        "the budget-only fallback projects no private constructor"
    );

    // A same-width substitution of an earlier, expired lexical binding keeps
    // every span and payload of the selected local but names the wrong
    // resolver identity. The seal must refuse it at Validate and never hand an
    // inconsistent package to emission.
    let unit = analyzed(source);
    let stale = plan::allocation_safepoint::seal_with_stale_binding(&unit, &catalog());
    let error = stale.expect_err("a same-width expired binding must be refused");
    assert_eq!(error.phase, Phase::Validate, "{error}");
    assert!(
        matches!(error.kind, PlanErrorKind::ShapeMismatch { .. }),
        "the seal re-reads the constructor binding identity: {error}"
    );
}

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

#[test]
fn strict_pending_table_argument_reproves_packet_and_suffix() {

    for child_arg in ["sweep()", "(sweep())"] {
        let source = pending_table_source(child_arg);
        let sealed = plan::seal_source(&source, &catalog()).expect("pending-table source seals");
        let collect_sites = sealed
            .sites()
            .iter()
            .filter(|site| site.decision.op() == BuiltinOp::CollectGarbageCollect)
            .collect::<Vec<_>>();
        assert_eq!(collect_sites.len(), 2, "child and second source collections");
        for site in &collect_sites {
            let names = site
                .roots
                .iter()
                .map(|binding| sealed.bindings()[*binding].name.as_str())
                .collect::<Vec<_>>();
            // The staged table is not a lexical binding, so neither packet can
            // alias it; the second packet is exactly the lexical tables.
            assert_eq!(names, ["weak", "mode"], "{source}\n{site:?}");
        }
        let first = sealed
            .calls()
            .iter()
            .find(|call| call.origin == plan::HostOrigin::PendingTableRead)
            .expect("one private staged read");
        assert_eq!(
            first.target.name,
            plan::pending_table_argument::PENDING_READ_HOST
        );
        assert_eq!(sealed.budget().bindings, 6, "{source}");
        // The prefix's own `setmetatable(weak, mode)` site plus the four suffix
        // source sites: staged read, child collect, consumer, second collect.
        assert_eq!(sealed.budget().call_sites, 5, "{source}");
    }

    // Fifteen lexical roots plus the staged table are exactly the frozen width.
    let mut fifteen = String::new();
    for index in 0..13 {
        fifteen.push_str(&format!("local fill{index} = {{}}\n"));
    }
    fifteen.push_str(&pending_table_source("sweep()"));
    let sealed = plan::seal_source(&fifteen, &catalog()).expect("15 + 1 fits the packet");
    let packet = sealed
        .sites()
        .iter()
        .find(|site| site.decision.op() == BuiltinOp::CollectGarbageCollect)
        .expect("one first packet");
    assert_eq!(packet.roots.len(), 15);

    // Sixteen lexical roots plus the staged table exceed the frozen width
    // before emission.
    let mut sixteen = String::new();
    for index in 0..14 {
        sixteen.push_str(&format!("local fill{index} = {{}}\n"));
    }
    sixteen.push_str(&pending_table_source("sweep()"));
    let error = plan::seal_source(&sixteen, &catalog()).expect_err("16 + 1 must refuse");
    assert_eq!(error.phase, Phase::Plan, "{error}");
    assert_eq!(
        error.kind,
        PlanErrorKind::CapExceeded {
            cap: "collection_roots",
            used: 17,
            limit: 16,
        },
        "{error}"
    );

    // The unextended zero-argument path still admits its full sixteen roots.
    let mut zero_arg_sixteen = String::new();
    for index in 0..16 {
        zero_arg_sixteen.push_str(&format!("local t{index} = {{}}\n"));
    }
    zero_arg_sixteen
        .push_str("local function sweep()\n  collectgarbage('collect')\n  return 41\nend\nreturn sweep()\n");
    plan::seal_source(&zero_arg_sixteen, &catalog()).expect("old sixteen-root call still seals");

    // Near misses: every rewrite either fails the structural route or the
    // seal's own re-derivation.
    let standard = pending_table_source("sweep()");
    let refusals = [
        (
            "shadowed rawget",
            format!("local rawget = {{}}\n{standard}"),
            PlanErrorKind::ShadowedBuiltin {
                spelling: "rawget".into(),
                binding: 0,
            },
        ),
        (
            "shadowed setmetatable",
            format!("local setmetatable = {{}}\n{standard}"),
            PlanErrorKind::ShadowedBuiltin {
                spelling: "setmetatable".into(),
                binding: 0,
            },
        ),
        (
            "different callee",
            pending_table_source("mode()"),
            PlanErrorKind::UnsupportedCall {
                shape: "consumer argument calls the declared lexical function",
            },
        ),
        (
            "child returns a number",
            format!(
                "{PENDING_TABLE_PREFIX}local function sweep()\n  collectgarbage('collect')\n  return 41\nend\nsetmetatable(rawget(weak, 1), sweep())\ncollectgarbage('collect')\nreturn 41\n"
            ),
            PlanErrorKind::UnsupportedStatement {
                shape: "one nil return token",
            },
        ),
        (
            "wrong numeric key",
            format!(
                "{PENDING_TABLE_PREFIX}local function sweep()\n  collectgarbage('collect')\n  return nil\nend\nsetmetatable(rawget(weak, 2), sweep())\ncollectgarbage('collect')\nreturn 41\n"
            ),
            PlanErrorKind::UnsupportedStatement {
                shape: "staged key is exactly one",
            },
        ),
        (
            "second write to the staged key",
            format!(
                "{PENDING_TABLE_PREFIX}local second = {{}}\nweak[1] = second\nlocal function sweep()\n  collectgarbage('collect')\n  return nil\nend\nsetmetatable(rawget(weak, 1), sweep())\ncollectgarbage('collect')\nreturn 41\n"
            ),
            PlanErrorKind::UnsupportedStatement {
                shape: "pending-table key is written more than once",
            },
        ),
        (
            "target aliases a live root",
            "local weak = {}\nlocal mode = {}\nmode.__mode = 'v'\nsetmetatable(weak, mode)\nweak[1] = weak\nlocal function sweep()\n  collectgarbage('collect')\n  return nil\nend\nsetmetatable(rawget(weak, 1), sweep())\ncollectgarbage('collect')\nreturn 41\n".to_owned(),
            PlanErrorKind::UnsupportedStatement {
                shape: "pending-table target aliases the live packet",
            },
        ),
        (
            "no weak-value metatable",
            "local weak = {}\ndo\n  local target = {}\n  weak[1] = target\nend\nlocal function sweep()\n  collectgarbage('collect')\n  return nil\nend\nsetmetatable(rawget(weak, 1), sweep())\ncollectgarbage('collect')\nreturn 41\n".to_owned(),
            PlanErrorKind::UnsupportedStatement {
                shape: "pending-table owner is not a weak-value table",
            },
        ),
    ];
    for (name, source, expected) in refusals {
        let error = plan::seal_source(&source, &catalog())
            .err()
            .unwrap_or_else(|| panic!("{name}: the source was sealed"));
        assert_eq!(error.phase, Phase::Plan, "{name}: {error}");
        assert_eq!(error.kind, expected, "{name}: {error}");
    }

    // The frozen terminal payload is anchored by value bits at Plan. Alternate
    // spellings of 41 all seal; any other literal is refused at its own token.
    for spelling in ["return 41", "return 41.0", "return 41e0"] {
        let source = pending_table_source("sweep()").replace("return 41", spelling);
        plan::seal_source(&source, &catalog())
            .unwrap_or_else(|error| panic!("{spelling} must seal: {error}"));
    }
    for (spelling, literal) in [("return 42", "42"), ("return 41.5", "41.5")] {
        let source = pending_table_source("sweep()").replace("return 41", spelling);
        let error = plan::seal_source(&source, &catalog())
            .err()
            .unwrap_or_else(|| panic!("{spelling} was sealed"));
        assert_eq!(error.phase, Phase::Plan, "{spelling}: {error}");
        assert_eq!(
            error.kind,
            PlanErrorKind::UnsupportedStatement {
                shape: "pending-table terminal return is not 41.0",
            },
            "{spelling}: {error}"
        );
        assert_eq!(
            &source[error.span.start as usize..error.span.end as usize],
            literal,
            "{spelling}: terminal refusal span drifted: {error}"
        );
    }
    // A negated literal is not a decimal token, so the shape route does not
    // admit it at all.
    let negated = pending_table_source("sweep()").replace("return 41", "return -41");
    assert!(plan::seal_source(&negated, &catalog()).is_err());

    // Business near misses for the ordered prefix proof. Each source used to
    // seal because only direct literal key-one writes and any `__mode` write
    // next to any `setmetatable` were counted. The exact bytes at the refusal
    // span are asserted so a wider or shifted gate cannot pass silently.
    let business_refusals = [
        (
            "indirect overlapping key",
            "local weak = {}\nlocal mode = {}\nmode.__mode = 'v'\nsetmetatable(weak, mode)\ndo\n  local target = {}\n  weak[1] = target\n  local key = 1\n  weak[key] = {}\nend\n".to_string(),
            PlanErrorKind::UnsupportedStatement {
                shape: "pending-table write key is not a literal",
            },
            "key",
        ),
        (
            "constructor implicit list key",
            "local weak = {1}\nlocal mode = {}\nmode.__mode = 'v'\nsetmetatable(weak, mode)\ndo\n  local target = {}\n  weak[1] = target\nend\n".to_string(),
            PlanErrorKind::UnsupportedStatement {
                shape: "pending-table owner constructor has unproven keys",
            },
            "{1}",
        ),
        (
            "mode written after the install",
            "local weak = {}\nlocal mode = {}\nsetmetatable(weak, mode)\nmode.__mode = 'v'\ndo\n  local target = {}\n  weak[1] = target\nend\n".to_string(),
            PlanErrorKind::UnsupportedStatement {
                shape: "pending-table mode is written after the metatable install",
            },
            "mode.__mode",
        ),
        (
            "final metatable is not weak",
            "local weak = {}\nlocal mode = {}\nlocal other = {}\nmode.__mode = 'v'\nsetmetatable(weak, other)\ndo\n  local target = {}\n  weak[1] = target\nend\n".to_string(),
            PlanErrorKind::UnsupportedStatement {
                shape: "pending-table owner is not a weak-value table",
            },
            "setmetatable",
        ),
    ];
    for (name, prefix, expected, needle) in business_refusals {
        let source = format!("{prefix}{PENDING_TABLE_SUFFIX}");
        let error = plan::seal_source(&source, &catalog())
            .err()
            .unwrap_or_else(|| panic!("{name}: the source was sealed"));
        assert_eq!(error.phase, Phase::Plan, "{name}: {error}");
        assert_eq!(error.kind, expected, "{name}: {error}");
        assert_eq!(
            &source[error.span.start as usize..error.span.end as usize],
            needle,
            "{name}: refusal span drifted: {error}"
        );
    }

    // Same spans, different fact: only Validate's drafted-prefix comparison
    // sees that the drafted value names the mode table. The AST proof and
    // node-shape walk still match, so no earlier gate may claim this refusal.
    let unit = analyzed(&standard);
    let error = plan::pending_table_argument::seal_with_swapped_staged_value(
        &unit,
        &catalog(),
        profile(),
    )
    .expect_err("a same-span binding swap must not seal");
    assert_eq!(error.phase, Phase::Validate, "{error}");
    assert!(
        matches!(error.kind, PlanErrorKind::ShapeMismatch { .. }),
        "{error}"
    );
    assert_eq!(
        &standard[error.span.start as usize..error.span.end as usize],
        "weak[1]",
        "{error}"
    );

    // A second same-span mutation changes the emitted install's first operand.
    // The catalog, site record and node shape still agree, so the semantic
    // prefix comparison is the only gate that can bind it back to the owner.
    let error = plan::pending_table_argument::seal_with_swapped_install_owner(
        &unit,
        &catalog(),
        profile(),
    )
    .expect_err("a same-span install owner swap must not seal");
    assert_eq!(error.phase, Phase::Validate, "{error}");
    assert!(
        matches!(error.kind, PlanErrorKind::CallOwnerMismatch { .. }),
        "{error}"
    );
    assert_eq!(
        &standard[error.span.start as usize..error.span.end as usize],
        "setmetatable(weak, mode)",
        "{error}"
    );

    // A third same-span mutation changes the emitted install's *second* operand
    // (the metatable) from the proven mode table to the issued target local. The
    // catalog, site record and node shape still agree; only Validate's
    // drafted-prefix comparison can bind it back to the proven metatable, so the
    // receipt names that gate explicitly.
    let error = plan::pending_table_argument::seal_with_swapped_install_mode(
        &unit,
        &catalog(),
        profile(),
    )
    .expect_err("a same-span install metatable swap must not seal");
    assert_eq!(error.phase, Phase::Validate, "{error}");
    assert!(
        matches!(error.kind, PlanErrorKind::CallOwnerMismatch { .. }),
        "the install-argument gate must claim the refusal: {error}"
    );
    assert_eq!(
        &standard[error.span.start as usize..error.span.end as usize],
        "setmetatable(weak, mode)",
        "{error}"
    );

    // The staged read and suffix are independent of the prefix witness: a
    // forged collect decision, a stale packet root and a swapped read call are
    // all refused at Validate.
    let error = plan::pending_table_argument::seal_with_forged_site_operation(
        &unit,
        &catalog(),
        profile(),
    )
    .expect_err("a forged collect decision must not seal");
    assert_eq!(error.phase, Phase::Validate, "{error}");

    let error = plan::pending_table_argument::seal_with_stale_root(&unit, &catalog(), profile())
        .expect_err("an expired staged target must not stand in for a live root");
    assert_eq!(error.phase, Phase::Validate, "{error}");
    assert!(
        matches!(error.kind, PlanErrorKind::RootNotLive { .. }),
        "{error}"
    );

    let finish = u32::try_from(
        plan::seal_source(&standard, &catalog())
            .expect("control seals")
            .calls()
            .len()
            - 1,
    )
    .expect("call count fits");
    let error = plan::pending_table_argument::seal_with_swapped_read_call(
        &unit,
        &catalog(),
        profile(),
    )
    .expect_err("a swapped private read must not seal");
    assert_eq!(error.phase, Phase::Validate, "{error}");
    assert_eq!(
        error.kind,
        PlanErrorKind::CallOwnerMismatch { call: finish },
        "{error}"
    );

    // The staged read span is the exact source `rawget(weak, 1)` operand.
    let read_start = span_of(&standard, "rawget(weak, 1)");
    assert_eq!(
        plan::seal_source(&standard, &catalog())
            .unwrap()
            .calls()
            .iter()
            .find(|call| call.origin == plan::HostOrigin::PendingTableRead)
            .unwrap()
            .span
            .start,
        read_start
    );

    // Test-only controls over the same emitted graph. Production emission has
    // one fixed order and one fixed conditional append, so the controls rewrite
    // the IR in this test module; no plan field or production switch exists.
    fn call_order(ir: &vm::FrontendIr, read_name: &str) -> (usize, usize) {
        let read = ir
            .functions
            .iter()
            .position(|function| function.name == read_name)
            .expect("private read import");
        let mut child = None;
        let mut staged = None;
        for (index, stmt) in ir.stmts.iter().enumerate() {
            let expr = match stmt {
                vm::Stmt::Let { expr, .. }
                | vm::Stmt::Assign { expr, .. }
                | vm::Stmt::Expr { expr, .. } => expr,
                _ => continue,
            };
            if matches!(expr, vm::Expr::LocalCall(..)) {
                child.get_or_insert(index);
            }
            if matches!(expr, vm::Expr::Call(target, ..) if usize::from(*target) == read) {
                staged.get_or_insert(index);
            }
        }
        (
            child.expect("real child call statement"),
            staged.expect("private read statement"),
        )
    }

    fn strip_staged_append(ir: &mut vm::FrontendIr) {
        for stmt in &mut ir.stmts {
            let vm::Stmt::Let { expr, .. } = stmt else {
                continue;
            };
            let vm::Expr::LocalCall(_, _, args, _) = expr else {
                continue;
            };
            let Some(vm::Expr::IfElse { then_expr, .. }) = args.first() else {
                continue;
            };
            let base = (**then_expr).clone();
            args[0] = base;
            return;
        }
        panic!("no conditional staged packet");
    }

    let production = plan::seal_source(&standard, &catalog()).expect("control seals");
    let production_ir = emit::emit(&production).expect("control emits");
    let (child, staged) = call_order(
        &production_ir,
        plan::pending_table_argument::PENDING_READ_HOST,
    );
    assert!(staged < child, "production stages the read before the child");
    assert!(
        format!("{:?}", production_ir.stmts).contains("IfElse"),
        "the staged table is appended conditionally"
    );

    // Both controls below rewrite the emitted IR in place and compare only its
    // statement shape and call order. They are never executed by the VM; they
    // stand in for a de-rooted and a reversed emission so the ordering gate has
    // a witness independent of any runtime effect.
    let mut without_ir = emit::emit(&production).expect("control emits");
    strip_staged_append(&mut without_ir);
    let (child, staged) = call_order(
        &without_ir,
        plan::pending_table_argument::PENDING_READ_HOST,
    );
    assert!(staged < child, "the read is still staged first");
    assert!(
        !format!("{:?}", without_ir.stmts).contains("IfElse"),
        "without the staged root the packet has no conditional append"
    );

    let mut reverse_ir = emit::emit(&production).expect("reverse control emits");
    let (child, staged) = call_order(
        &reverse_ir,
        plan::pending_table_argument::PENDING_READ_HOST,
    );
    reverse_ir.stmts.swap(child, staged);
    let (child, staged) = call_order(
        &reverse_ir,
        plan::pending_table_argument::PENDING_READ_HOST,
    );
    assert!(
        child < staged,
        "the test-only reverse control evaluates the child before the read"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn strict_fixed_module_compiles_real_sources_and_certifies_both_arms() {
    use fixed_module::{compile_bundle, read_and_seal_bundle};
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/luajit/strict-fixed-module");
    let input = read_and_seal_bundle(&base.join("write-first-read-second.lua"), "pd_fixed_bundle_fixture", &base.join("module.lua")).unwrap();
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
        ("module_begin", vec![vm::HostTypeSchema::Int], vm::HostTypeSchema::Bool, [first.begin, second.begin]),
        ("module_commit", vec![vm::HostTypeSchema::Int, array.clone()], array.clone(), [first.commit, second.commit]),
        ("module_hit", vec![vm::HostTypeSchema::Int], array, [first.hit, second.hit]),
    ] {
        let id = import_index(program, &format!("lua_internal::{name}"));
        let schema = program.host_import_schemas()[id].as_ref().unwrap();
        assert_eq!(schema.params.iter().map(|p| p.schema.clone()).collect::<Vec<_>>(), args);
        assert_eq!(schema.return_type, result);
        for resume in ips {
            let (_, op, operands) = decoded.iter().find(|(ip, _, _)| *ip + 4 == resume).unwrap();
            assert_eq!((*op, call_import(operands), usize::from(operands[2])), (vm::OpCode::Call, id, args.len()));
        }
    }
    assert_eq!(decoded.iter().filter(|(_, op, args)| *op == vm::OpCode::CallValue && args == &[0]).count(), 2);
    println!("fixed module: {first:?}, {second:?}; one child and exact typed imports\n{}", vm::disassemble_program(program));
}

#[cfg(target_os = "linux")]
#[test]
fn strict_fixed_module_sources_encode_the_shipped_artifact() {
    use fixed_module::{compile_bundle, read_and_seal_bundle};
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/luajit/strict-fixed-module");
    let input = read_and_seal_bundle(&base.join("after-last-local-and-collect.lua"), "pd_fixed_bundle_fixture", &base.join("module.lua")).unwrap();
    let bundle = compile_bundle(input).unwrap();
    // The shipped artifact is the Core encoding of the very same bundle, so the
    // current compilation must reproduce its bytes without any stored program.
    let encoded = vm::vmbc::encode_program(bundle.program()).unwrap();
    let shipped = include_bytes!("../fixtures/luajit/strict-fixed-module/after-last-local-and-collect.vmbc");
    assert_eq!(encoded.len(), shipped.len(), "shipped fixed-module artifact length");
    let drift = encoded.iter().zip(shipped.iter()).position(|(current, frozen)| current != frozen);
    assert_eq!(drift, None, "first byte where the current compilation leaves the shipped artifact");
    assert_eq!(encoded.as_slice(), shipped.as_slice(), "current compilation must encode the shipped fixed-module artifact");
    println!("fixed module artifact reproduced: {} bytes", encoded.len());
}

#[cfg(target_os = "linux")]
#[test]
fn strict_fixed_module_compiles_snapshot_without_reopening_sources() {
    use fixed_module::{compile_bundle, read_and_seal_bundle};
    let root = std::env::temp_dir().join(format!("sealed-module-snapshot-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::create_dir(&root).unwrap();
    let main = root.join("main.lua");
    let module = root.join("module.lua");
    std::fs::write(&main, include_str!("../fixtures/luajit/strict-fixed-module/write-first-read-second.lua")).unwrap();
    std::fs::write(&module, include_str!("../fixtures/luajit/strict-fixed-module/module.lua")).unwrap();
    let snapshot = read_and_seal_bundle(&main, "pd_fixed_bundle_fixture", &module).unwrap();
    std::fs::write(&main, "not the original main").unwrap();
    std::fs::remove_file(&module).unwrap();
    assert_eq!(compile_bundle(snapshot).unwrap().program().script_functions.len(), 1);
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
const NUMERIC_FOR_BREAK_SOURCE: &str =
    include_str!("../fixtures/luajit/numeric-for-break.lua");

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

/// The `break` must leave through the `For` exit, after `post`, not back to the
/// head: the forward branch targets the instruction after the back edge, and
/// the hidden-counter `Add` sits between the branch and that target. This reads
/// only the candidate's compiled code; no rejected or historical bytecode is
/// decoded or run.
#[test]
fn numeric_for_break_emits_forward_exit_past_the_post() {
    let source =
        "local n = 0\nfor i = 3, 1, -1 do\n  n = n + i\n  if i < 3 then break end\nend\nreturn n\n";
    let program = compile_source(source);
    let code = decode_vmbc(&program.code);
    let mut back_edge: Option<(usize, usize)> = None;
    let mut forward: Vec<(usize, usize)> = Vec::new();
    for (ip, op, operands) in &code {
        if *op != vm::OpCode::Br {
            continue;
        }
        let target = jump_target(operands);
        if target < *ip {
            assert!(
                back_edge.replace((*ip, target)).is_none(),
                "expected exactly one backward Br (the For back edge):\n{}",
                vm::disassemble_program(&program)
            );
        } else {
            forward.push((*ip, target));
        }
    }
    let (back_ip, back_target) = back_edge.expect("the For back edge");
    let back_pos = code
        .iter()
        .position(|entry| entry.0 == back_ip)
        .expect("back edge in the decode");
    let end_ip = code[back_pos + 1].0;
    assert_eq!(
        jump_target(&code[back_pos].2),
        back_target,
        "the back edge's own target"
    );
    let exits: Vec<usize> = forward
        .iter()
        .copied()
        .filter(|(ip, target)| *ip < back_ip && *target == end_ip)
        .map(|(ip, _)| ip)
        .collect();
    let [break_ip] = exits.as_slice() else {
        panic!(
            "expected exactly one forward Br to the instruction after the back edge ({end_ip}):\n{}",
            vm::disassemble_program(&program)
        );
    };
    // `post` is the hidden-counter increment: the last Add before the back edge.
    let post_ip = code[..back_pos]
        .iter()
        .rev()
        .find_map(|(ip, op, _)| (*op == vm::OpCode::Add).then_some(*ip))
        .expect("the For post add before the back edge");
    assert!(
        *break_ip < post_ip && post_ip < end_ip,
        "break at {break_ip} must jump over the post at {post_ip} to {end_ip}"
    );
    assert_eq!(run_value(source), Value::Float(5.0));
}

/// The same fixture through the public file-entry CLI, with its default fuel
/// and with `--fuel 1`. The default stream must be exactly the halt line; the
/// fuelled stream may interleave recharge lines but must end with one halt and
/// the same stack.
#[test]
fn numeric_for_break_file_entry_public_cli_default_and_fuel_one() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/numeric-for-break.lua");
    let cli = env!("CARGO_BIN_EXE_pd-vm-compat-run");

    let default = Command::new(cli)
        .arg(&fixture)
        .output()
        .expect("launch the production CLI");
    assert!(
        default.status.success(),
        "default run failed: {:?} stderr={:?}",
        default.status,
        default.stderr
    );
    assert!(default.stderr.is_empty(), "default stderr: {:?}", default.stderr);
    assert_eq!(default.stdout, b"vm halted\nstack: [Float(16.0)]\n");
    eprintln!(
        "default: status={:?} stdout={:?} stderr={:?}",
        default.status, default.stdout, default.stderr
    );

    let fuelled = Command::new(cli)
        .arg(&fixture)
        .arg("--fuel")
        .arg("1")
        .output()
        .expect("launch the production CLI with --fuel 1");
    assert!(
        fuelled.status.success(),
        "--fuel 1 run failed: {:?} stderr={:?}",
        fuelled.status,
        fuelled.stderr
    );
    assert!(fuelled.stderr.is_empty(), "--fuel 1 stderr: {:?}", fuelled.stderr);
    let text = String::from_utf8(fuelled.stdout.clone()).expect("utf-8 CLI stdout");
    assert!(
        text.contains("vm yielded, recharged 1 fuel, resuming..."),
        "--fuel 1 produced no recharge line: {text:?}"
    );
    assert_eq!(
        text.matches("vm halted").count(),
        1,
        "--fuel 1 must end with exactly one halt: {text:?}"
    );
    assert!(
        text.ends_with("vm halted\nstack: [Float(16.0)]\n"),
        "--fuel 1 final stack changed: {text:?}"
    );
    eprintln!(
        "--fuel 1: status={:?} stdout={:?} stderr={:?}",
        fuelled.status, fuelled.stdout, fuelled.stderr
    );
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

/// Every row stops at compile time; nothing here is loaded or run. The shapes
/// and spans are the same ones a `break` body reports: the no-break body joins
/// one refusal class instead of a second one. Rows 1-3 are the mixed
/// object-write/read bodies that stay unproven, 4 names the condition class,
/// 5-11 the statement/value classes, and 12-13 pin the untouched `while` and
/// generic-`for` rules.
#[test]
fn numeric_for_scalar_control_refuses_unproven_bodies() {
    for (loop_source, offending, shape) in [
        (
            "local t = {1}; for i = 1, 2 do t[1] = i; if i < 2 then n = n + 1 end end",
            "t[1]",
            "table write in scalar numeric for body",
        ),
        (
            "local t = {1}; for i = 1, 2 do do t[1] = i end; if i < 2 then n = n + 1 end end",
            "t[1]",
            "table write in scalar numeric for body",
        ),
        (
            "local t = {1}; for i = 1, 2 do if i < 2 then n = t[1] end end",
            "t[1]",
            "table read in scalar numeric for body",
        ),
        (
            "for i = 1, 2 do if i == 2 then n = n + 1 end end",
            "i == 2",
            "if condition in scalar numeric for body must be a numeric <",
        ),
        (
            "for i = 1, 2 do if i < 2 then local x = 1 end end",
            "local x",
            "non-assignment statement in numeric for body",
        ),
        (
            "for i = 1, 2 do if i < 2 then return n end end",
            "return n",
            "return in numeric for body",
        ),
        (
            "for i = 1, 2 do if i < 2 then continue end end",
            "continue",
            "continue in numeric for body",
        ),
        (
            "for i = 1, 2 do do for j = 1, 2 do end end end",
            "for j",
            "nested loop in numeric for body",
        ),
        (
            "for i = 1, 4 do if i < 3 then if i < 2 then n = n + i end end end",
            "if i < 2",
            "nested if",
        ),
        (
            "local m = 0; for i = 1, 2 do if i < 2 then n, m = 1, 2 end end",
            "n, m",
            "assignment width in numeric for body",
        ),
        (
            "for i = 1, 2 do if i < 2 then n.k = 1 end end",
            "n.k",
            "table write in scalar numeric for body",
        ),
        (
            "while n < 2 do if n < 1 then n = n + 1 end end",
            "if n < 1",
            "nested block in while body",
        ),
        (
            "local t = {1}; for k, v in ipairs(t) do if k < 2 then n = n + v end end",
            "if k < 2",
            "non-assignment statement in numeric for body",
        ),
    ] {
        let source = format!("local n = 0; {loop_source}; return n");
        assert_refusal(&source, |error| {
            assert_eq!(
                error.span.start,
                span_of(&source, offending),
                "{source}: {error}"
            );
            match error.kind {
                PlanErrorKind::UnsupportedStatement { shape: actual }
                | PlanErrorKind::UnsupportedExpression { shape: actual }
                | PlanErrorKind::UnsupportedTarget { shape: actual } => {
                    assert_eq!(actual, shape, "{source}")
                }
                _ => panic!("{source}: {error}"),
            }
        });
    }
}

/// The same fixture through the public file-entry CLI, with its default fuel
/// and with `--fuel 1`. The default stream must be exactly the halt line; the
/// fuelled stream may only add recharge lines, must end with one halt, and must
/// report the same stack.
#[test]
fn numeric_for_scalar_control_file_entry_public_cli_default_and_fuel_one() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/numeric-for-scalar-control.lua");
    let cli = env!("CARGO_BIN_EXE_pd-vm-compat-run");

    let default = Command::new(cli)
        .arg(&fixture)
        .output()
        .expect("launch the production CLI");
    assert!(
        default.status.success(),
        "default run failed: {:?} stderr={:?}",
        default.status,
        default.stderr
    );
    assert!(default.stderr.is_empty(), "default stderr: {:?}", default.stderr);
    assert_eq!(default.stdout, b"vm halted\nstack: [Float(43.0)]\n");
    eprintln!(
        "default: status={:?} stdout={:?} stderr={:?}",
        default.status, default.stdout, default.stderr
    );

    let fuelled = Command::new(cli)
        .arg(&fixture)
        .arg("--fuel")
        .arg("1")
        .output()
        .expect("launch the production CLI with --fuel 1");
    assert!(
        fuelled.status.success(),
        "--fuel 1 run failed: {:?} stderr={:?}",
        fuelled.status,
        fuelled.stderr
    );
    assert!(fuelled.stderr.is_empty(), "--fuel 1 stderr: {:?}", fuelled.stderr);
    let text = String::from_utf8(fuelled.stdout.clone()).expect("utf-8 CLI stdout");
    assert!(
        text.contains("vm yielded, recharged 1 fuel, resuming..."),
        "--fuel 1 produced no recharge line: {text:?}"
    );
    assert_eq!(
        text.matches("vm halted").count(),
        1,
        "--fuel 1 must end with exactly one halt: {text:?}"
    );
    assert!(
        text.ends_with("vm halted\nstack: [Float(43.0)]\n"),
        "--fuel 1 final stack changed: {text:?}"
    );
    // Only recharge lines may join the halt and its stack: any other line means
    // the fuelled run printed something the default run does not.
    for line in text.lines() {
        assert!(
            matches!(
                line,
                "vm yielded, recharged 1 fuel, resuming..."
                    | "vm halted"
                    | "stack: [Float(43.0)]"
            ),
            "--fuel 1 printed an unexpected line: {line:?} in {text:?}"
        );
    }
    eprintln!(
        "--fuel 1: status={:?} stdout={:?} stderr={:?}",
        fuelled.status, fuelled.stdout, fuelled.stderr
    );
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
const WEAK_STRING_WITNESS: &str =
    include_str!("../fixtures/luajit/strict-weak-string/weak-v.lua");
const ROOTED_DELETE_WITNESS: &str =
    include_str!("../fixtures/luajit/strict-weak-lookup-rooted-delete/child-lookup-delete.lua");
const FIXED_MODULE_ENTRY: &str =
    include_str!("../fixtures/luajit/strict-fixed-module/after-negative-write-and-collect.lua");
const FIXED_MODULE_TEXT: &str =
    include_str!("../fixtures/luajit/strict-fixed-module/module.lua");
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
            .replace("setmetatable(child_watch, mt)", "setmetatable(child_watch, _ENV)"),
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
        let refusal = plan::fixed_module::seal_bundle(
            FIXED_MODULE_ENTRY,
            FIXED_MODULE_NAME,
            &shadowed,
        )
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
    let clean = "local t = {1, 2, 3}\nlocal mt = {}\nsetmetatable(t, mt)\nsetmetatable(t, nil)\nreturn #t";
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

const RAWGET_ENV_SHAPE: &str = "a rawget string read requires the implicit root environment at the call";

#[test]
fn rawget_string_local_rejects_visible_environment() {
    let plan = planned(RAWGET_ENV_WITNESS);
    // The positive takes the RawGetObject string-read route; it is not a
    // `rawlen` or another table read that happens to plan.
    assert!(
        plan.project_imports()
            .expect("the positive projects its imports")
            .iter()
            .any(|import| import.name == "lua_internal::raw_get_object"),
        "the positive must prove a rawget string read"
    );
    assert!(
        plan::seal_source(RAWGET_ENV_WITNESS, &catalog()).is_ok(),
        "approved rawget positive no longer seals"
    );
    // `ownr` and `_ENV` both spell four bytes, so this variant moves no span.
    let shadowed = RAWGET_ENV_WITNESS.replace("ownr", "_ENV");
    let error = seal_refusal(&shadowed);
    assert_eq!(error.phase, Phase::Plan, "{error}\n{shadowed}");
    let start = span_of(&shadowed, "rawget(");
    assert_eq!(
        (error.span.start, error.span.end),
        (start, start + "rawget".len() as u32),
        "{error}\n{shadowed}"
    );
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedCall {
            shape: RAWGET_ENV_SHAPE
        },
        "{error}\n{shadowed}"
    );
}

#[test]
fn rawget_string_local_rederives_visible_environment_at_seal() {
    // The two units differ only in the declared name: both spell four bytes,
    // so every planned span and node kind still reconciles and only the seal's
    // own environment proof can refuse the forged draft.
    let changed = RAWGET_ENV_WITNESS.replace("ownr", "_ENV");
    let clean_unit = analyzed(RAWGET_ENV_WITNESS);
    let changed_unit = analyzed(&changed);
    let catalog = catalog();
    let draft = plan::plan(&clean_unit, &catalog, profile()).expect("clean draft");
    plan::validate_plan(&clean_unit, &catalog, profile(), draft).expect("clean draft seals");
    let draft = plan::plan(&clean_unit, &catalog, profile()).expect("clean draft again");
    let forged = plan::retarget_terminal_decimal_draft(draft, &changed_unit);
    let error = plan::validate_number_reads(&forged)
        .expect_err("the seal re-derives the visible environment");
    assert_eq!(error.phase, Phase::Validate, "{error}");
    let start = span_of(&changed, "rawget(");
    assert_eq!(
        (error.span.start, error.span.end),
        (start, start + "rawget".len() as u32),
        "{error}\n{changed}"
    );
    assert_eq!(
        error.kind,
        PlanErrorKind::UnsupportedCall {
            shape: RAWGET_ENV_SHAPE
        },
        "{error}"
    );
}
