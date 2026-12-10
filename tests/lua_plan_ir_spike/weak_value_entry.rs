use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use crate::heap::{
    self, GuestClass, HeapError, HeapLimits, HeapStats, LuaHeap, LuaTableResource, ScanMeter,
    TableRef,
};
use crate::host_owner::{self, Collection};
use pd_vm_compat_frontends::STRICT_LUA_PLUGIN;
use vm::{
    Expr, HostFunctionRegistry, HostTypeSchema as Host, OpCode, Program, ResourceHandle,
    SourcePlugin, Stmt, Value, Vm, VmStatus, VmYieldReason,
};

use super::*;

const COLLECT_BYTES: usize = 326;
const COLLECT_PATH: &str = "tests/fixtures/luajit/strict-weak-value-entry";
const PENDING_READ_HOST: &str = plan::pending_table_argument::PENDING_READ_HOST;

#[test]
fn signed_pack_survives_collection_while_weak_peer_is_reclaimed() {
    let program = roundtrip(&compile(&fixture("signed-pack")));
    let ips = decoded_call_ips(&program, "lua_internal::collect", 1);
    let [collect_ip] = ips.as_slice() else {
        panic!("expected exactly one collection: {ips:?}");
    };
    let mut vm = bind_vm(program, Collection::Enabled);
    run_until_ip(&mut vm, *collect_ip, "before signed pack collection");
    let (weak, pack) = {
        let [Value::Array(roots)] = host_call_stack_tail(&vm, "lua_internal::collect", 1) else {
            panic!("expected one root packet");
        };
        let [weak, _mode, pack] = roots.as_slice() else {
            panic!("expected weak table, metatable, and packed table roots");
        };
        (weak.clone(), pack.clone())
    };
    let weak = Issued::read(&mut vm, weak);
    let pack = Issued::read(&mut vm, pack);
    let orphan = inspect(&mut vm, |heap| heap.number_value(weak.table, 1.0).unwrap());
    let orphan = Issued::read(&mut vm, orphan);
    assert_eq!(inspect(&mut vm, |heap| heap.stats().collections), 0);

    vm.clear_fuel();
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Float(0.0)]);
    assert_eq!(inspect(&mut vm, |heap| heap.stats().collections), 1);
    weak.assert_live(&mut vm);
    pack.assert_live(&mut vm);
    orphan.assert_closed(&mut vm);
    inspect(&mut vm, |heap| {
        assert_eq!(heap.number_value(weak.table, 1.0).unwrap(), Value::Null);
        assert_eq!(
            heap.named_value(pack.table, "n").unwrap(),
            Value::Float(7.0)
        );
        for (key, expected) in [(2.0, -7.0f64), (4.0, -12.5), (5.0, -0.0), (6.0, 0.0)] {
            let Value::Float(actual) = heap.number_value(pack.table, key).unwrap() else {
                panic!("missing numeric packed position {key}");
            };
            assert_eq!(
                actual.to_bits(),
                expected.to_bits(),
                "packed position {key}"
            );
        }
        for key in [3.0, 7.0] {
            assert_eq!(heap.number_value(pack.table, key).unwrap(), Value::Null);
        }
    });
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(COLLECT_PATH)
        .join(format!("{name}.lua"))
}

struct FixtureDir(PathBuf);

impl Drop for FixtureDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn compile(path: &Path) -> Program {
    vm::compile_source_file_with_options(path, strict_lua_compile_options().unwrap())
        .unwrap()
        .program
}

fn roundtrip(program: &Program) -> Program {
    vm::vmbc::decode_program(&vm::vmbc::encode_program(program).unwrap()).unwrap()
}

fn same_carrier(a: &Value, b: &Value) {
    assert!(
        matches!((a, b), (Value::Array(a), Value::Array(b)) if Arc::ptr_eq(a, b)),
        "carrier identity mismatch: {a:?} vs {b:?}"
    );
}

fn inspect<R>(vm: &mut Vm, f: impl FnOnce(&LuaHeap) -> R) -> R {
    f(vm.host_context().scope_state::<LuaHeap>().unwrap())
}

fn edit_heap<R>(vm: &mut Vm, f: impl FnOnce(&mut LuaHeap) -> Result<R, HeapError>) -> R {
    heap::with_heap(&mut vm.host_context(), f).unwrap()
}

#[derive(Clone)]
struct Issued {
    value: Value,
    table: TableRef,
    token: ResourceHandle,
}

impl Issued {
    fn read(vm: &mut Vm, value: Value) -> Self {
        let (table, token) = inspect(vm, |heap| {
            let GuestClass::Table(table) = heap.guest_class(&value) else {
                panic!("expected issued table, got {value:?}");
            };
            let token = ResourceHandle::from_raw(heap.published_token(table).unwrap()).unwrap();
            (table, token)
        });
        let issued = Self {
            value,
            table,
            token,
        };
        issued.assert_live(vm);
        issued
    }

    fn assert_live(&self, vm: &mut Vm) {
        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().unwrap();
        assert!(matches!(heap.guest_class(&self.value), GuestClass::Table(t) if t == self.table));
        assert_eq!(
            heap.slot_generation(self.table.slot()),
            Some(self.table.generation())
        );
        assert_eq!(heap.published_token(self.table), Ok(self.token.raw()));
        assert_eq!(
            host.borrow_resource_with_key::<LuaTableResource>(self.token, &LuaTableResource::key())
                .unwrap()
                .get()
                .table(),
            self.table
        );
    }

    fn assert_closed(&self, vm: &mut Vm) {
        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().unwrap();
        assert_eq!(
            heap.published_token(self.table),
            Err(HeapError::StaleHandle)
        );
        assert_ne!(
            heap.slot_generation(self.table.slot()),
            Some(self.table.generation())
        );
        let Err(error) =
            host.borrow_resource_with_key::<LuaTableResource>(self.token, &LuaTableResource::key())
        else {
            panic!("original token remained borrowable");
        };
        assert!(
            matches!(
                error.kind(),
                vm::HostContextErrorKind::Resource(e)
                    if e.code() == vm::resource::ResourceErrorCode::ResourceAlreadyClosed
            ),
            "unexpected borrow error: {error}"
        );
    }

    fn assert_stale_after_reuse(&self, vm: &mut Vm) {
        let host = vm.host_context();
        let heap = host.scope_state::<LuaHeap>().unwrap();
        assert_eq!(
            heap.published_token(self.table),
            Err(HeapError::StaleHandle)
        );
        assert_ne!(
            heap.slot_generation(self.table.slot()),
            Some(self.table.generation())
        );
        let Err(error) =
            host.borrow_resource_with_key::<LuaTableResource>(self.token, &LuaTableResource::key())
        else {
            panic!("reused-slot original token remained borrowable");
        };
        assert!(
            matches!(
                error.kind(),
                vm::HostContextErrorKind::Resource(e)
                    if e.code() == vm::resource::ResourceErrorCode::ResourceStale
            ),
            "unexpected post-reuse borrow error: {error}"
        );
    }
}

fn bind_vm(program: Program, collection: Collection) -> Vm {
    let mut vm = Vm::new_with_jit_config(
        program,
        vm::JitConfig {
            enabled: false,
            ..Default::default()
        },
    );
    let mut registry = HostFunctionRegistry::empty();
    host_owner::register(&mut registry).unwrap();
    registry.bind_vm_cached(&mut vm).unwrap();
    host_owner::install(&mut vm, collection).unwrap();
    vm.set_fuel_check_interval(1).unwrap();
    vm
}

fn step_one(vm: &mut Vm) -> VmStatus {
    vm.set_fuel(1);
    vm.run().unwrap()
}

fn run_until_ip(vm: &mut Vm, target_ip: usize, label: &str) {
    for _ in 0..100_000 {
        if vm.call_depth() == 0 && vm.ip() == target_ip {
            return;
        }
        let status = step_one(vm);
        assert_eq!(status, VmStatus::Yielded, "{label}: {status:?}");
        assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
    }
    panic!("{label}: did not reach ip {target_ip}");
}

fn run_to_halt_skipping_ip(vm: &mut Vm, skipped_ip: usize, label: &str) {
    for _ in 0..10_000 {
        assert_ne!(
            vm.ip(),
            skipped_ip,
            "{label}: must short-circuit past ip {skipped_ip}"
        );
        match step_one(vm) {
            VmStatus::Yielded => {
                assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
            }
            VmStatus::Halted => return,
            other => panic!("{label}: unexpected status: {other:?}"),
        }
    }
    panic!("{label}: did not halt within step budget");
}

fn decoded_call_ips(program: &Program, name: &str, expected_argc: u8) -> Vec<usize> {
    let index = import_index(program, name);
    decode_vmbc(&program.code)
        .into_iter()
        .filter_map(|(ip, op, args)| {
            (op == OpCode::Call && call_import(&args) == index && args[2] == expected_argc)
                .then_some(ip)
        })
        .collect()
}

fn host_call_stack_tail<'a>(vm: &'a Vm, name: &str, expected_argc: usize) -> &'a [Value] {
    let ip = vm.ip();
    let width = 1 + OpCode::Call.operand_len();
    let [op, lo, hi, argc] = vm.program().code[ip..ip + width] else {
        panic!("expected Call at {ip}");
    };
    assert_eq!(op, OpCode::Call as u8);
    let index = usize::from(u16::from_le_bytes([lo, hi]));
    let schema = vm.program().host_import_schemas()[index].as_ref().unwrap();
    assert_eq!(
        (schema.name.as_str(), schema.arity(), usize::from(argc)),
        (name, expected_argc, expected_argc)
    );
    let len = vm.stack().len();
    &vm.stack()[len.checked_sub(expected_argc).unwrap()..]
}

fn rewrite_read_key_const(program: &Program, read_ip: usize, new_key: f64) -> Program {
    let code = decode_vmbc(&program.code);
    let pos = code
        .iter()
        .position(|(ip, op, _)| *ip == read_ip && *op == OpCode::Call)
        .expect("decoded read call");
    assert!(pos >= 2, "need owner load and key load before read call");
    let (key_ip, key_op, key_args) = &code[pos - 1];
    assert_eq!(*key_op, OpCode::Ldc, "expected Ldc for numeric key");
    let old_idx = usize::try_from(u32::from_le_bytes([
        key_args[0],
        key_args[1],
        key_args[2],
        key_args[3],
    ]))
    .unwrap();
    assert_eq!(program.constants[old_idx], Value::Float(1.0));

    let mut mutated = roundtrip(program);
    let new_idx = u32::try_from(mutated.constants.len()).unwrap();
    mutated.constants.push(Value::Float(new_key));
    mutated.code[*key_ip + 1..*key_ip + 5].copy_from_slice(&new_idx.to_le_bytes());
    roundtrip(&mutated)
}

fn decoded_read_owner_load(program: &Program, read_ip: usize) -> (usize, u8) {
    let code = decode_vmbc(&program.code);
    let pos = code
        .iter()
        .position(|(ip, op, _)| *ip == read_ip && *op == OpCode::Call)
        .expect("decoded read call");
    assert!(pos >= 2, "need owner load and key load before read call");
    let (owner_ip, owner_op, owner_args) = &code[pos - 2];
    assert_eq!(*owner_op, OpCode::Ldloc, "expected Ldloc for owner");
    (*owner_ip, owner_args[0])
}

#[test]
fn source_cli_admits_only_the_cleanup_witness() {
    let work = std::env::temp_dir().join(format!(
        "weak-value-entry-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    fs::create_dir_all(&work).unwrap();
    let cleanup = FixtureDir(work);
    let output = cleanup.0.join("collect.vmbc");
    let cli_emit = |path: &Path| {
        Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
            .arg(path)
            .arg("--emit-vmbc")
            .arg(&output)
            .output()
            .unwrap()
    };

    // 1. Three GC near-misses: both production seal_source and CLI must keep the parent refusal.
    for (name, bytes, start, end, line) in [
        ("weak-keys", 326usize, 263u32, 325u32, 15u32),
        ("strong-owner", 301, 238, 300, 14),
        ("still-rooted", 343, 280, 342, 16),
    ] {
        let path = fixture(name);
        let source = fs::read_to_string(&path).unwrap();
        assert_eq!(source.len(), bytes, "{name}");
        let err = plan::seal_source(&source, &catalog()).expect_err(name);
        assert_eq!(err.phase, Phase::Plan, "{name}: {err}");
        assert_eq!(
            (err.span.start, err.span.end, err.line, err.column),
            (start, end, line, 8),
            "{name}"
        );
        assert_eq!(
            err.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "non-call return value",
            },
            "{name}"
        );
        if output.exists() {
            fs::remove_file(&output).unwrap();
        }
        let refused = cli_emit(&path);
        assert_eq!(refused.status.code(), Some(1), "{name}");
        assert!(refused.stdout.is_empty() && !output.exists(), "{name}");
        let stderr = String::from_utf8_lossy(&refused.stderr);
        let expected = format!(
            r#"Plan refusal at bytes {start}..{end} (line {line}, column 8): UnsupportedExpression {{ shape: \"non-call return value\" }}"#
        );
        assert!(stderr.contains(&expected), "{name}: {stderr}");
    }

    // 2. Five alternate-spelling near-misses via production plan::seal_source.
    let collect_path = fixture("collect");
    let collect_source = fs::read_to_string(&collect_path).unwrap();
    assert_eq!(collect_source.len(), COLLECT_BYTES);
    let alt_variants = [
        (
            "ne-bang",
            collect_source.replacen("~= nil", "!= nil", 1),
            326usize,
            263u32,
            325u32,
        ),
        (
            "and-and-first",
            collect_source.replacen("nil and rawget", "nil && rawget", 1),
            325,
            263,
            324,
        ),
        (
            "and-and-second",
            collect_source.replacen("nil and 1", "nil && 1", 1),
            325,
            263,
            324,
        ),
        (
            "or-or",
            collect_source.replacen("1 or 0", "1 || 0", 1),
            326,
            263,
            325,
        ),
        (
            "all-alternate",
            collect_source
                .replacen("nil and rawget", "nil && rawget", 1)
                .replacen("~= nil", "!= nil", 1)
                .replacen("nil and 1", "nil && 1", 1)
                .replacen("1 or 0", "1 || 0", 1),
            324,
            263,
            323,
        ),
    ];
    for (name, source, bytes, start, end) in alt_variants {
        assert_eq!(source.len(), bytes, "{name}");
        let err = plan::seal_source(&source, &catalog()).expect_err(name);
        assert_eq!(err.phase, Phase::Plan, "{name}: {err}");
        assert_eq!(
            (err.span.start, err.span.end, err.line, err.column),
            (start, end, 15, 8),
            "{name}"
        );
        assert_eq!(
            err.kind,
            PlanErrorKind::UnsupportedExpression {
                shape: "non-call return value",
            },
            "{name}"
        );
    }

    // 3. Positive witness seals and verifies budget, sites, imports, fingerprints, IR, CLI, and bytecode.
    let planned = plan::seal_source(&collect_source, &catalog()).expect("collect.lua must seal");
    let budget = planned.budget();
    assert_eq!(budget.source_bytes, COLLECT_BYTES as u32);
    assert_eq!(budget.blocks, 2);
    assert_eq!(budget.bindings, 5);
    assert_eq!(budget.call_sites, 4);
    assert_eq!(budget.host_calls, 15);
    assert_eq!(budget.locals, 6);
    assert_eq!(budget.ast_nodes, budget.plan_nodes);
    assert_eq!(budget.instructions, 13);

    let collect_sites = planned
        .sites()
        .iter()
        .filter(|site| site.decision.op() == BuiltinOp::CollectGarbageCollect)
        .collect::<Vec<_>>();
    assert_eq!(collect_sites.len(), 1);
    assert_eq!(collect_sites[0].roots, vec![0, 1, 2]);

    let read_calls = planned
        .calls()
        .iter()
        .filter(|call| call.target.name == PENDING_READ_HOST)
        .collect::<Vec<_>>();
    assert_eq!(read_calls.len(), 2, "two distinct read_pending_table calls");
    assert_ne!(read_calls[0].id, read_calls[1].id);
    assert_eq!(read_calls[0].target, read_calls[1].target);

    let Some(plan::PlanStmt::Return {
        value: plan::ExprPlan::WeakValueEntryCheck(check),
        ..
    }) = planned.chunk().stmts.last()
    else {
        panic!("expected sealed WeakValueEntryCheck terminal return");
    };
    assert_eq!(check.weak.call, read_calls[0].id);
    assert_eq!(check.strong.call, read_calls[1].id);
    assert_ne!(check.weak.call, check.strong.call);
    let expected_ops = [
        (279u32, 281u32, "=="),
        (286, 289, "and"),
        (308, 310, "~="),
        (315, 318, "and"),
        (321, 323, "or"),
    ];
    for (actual, (start, end, spelling)) in check.operator_spans.iter().zip(expected_ops) {
        assert_eq!((actual.start, actual.end), (start, end));
        assert_eq!(&collect_source[start as usize..end as usize], spelling);
    }
    assert_eq!((check.weak.owner, check.weak.expect_nil), (0, true));
    assert_eq!((check.strong.owner, check.strong.expect_nil), (2, false));
    assert_eq!(check.weak.key.to_bits(), 1.0f64.to_bits());
    assert_eq!(check.strong.key.to_bits(), 1.0f64.to_bits());

    // Draft forgery seam: every tampered draft must fail in Validate.
    let unit = analyzed(&collect_source);
    for forgery in [
        plan::weak_value_entry::Forgery::SwapOwners,
        plan::weak_value_entry::Forgery::ChangeKey,
        plan::weak_value_entry::Forgery::SwapPolarity,
        plan::weak_value_entry::Forgery::TamperOperatorSpan,
        plan::weak_value_entry::Forgery::ReuseCallId,
        plan::weak_value_entry::Forgery::SwapCallOrigin,
        plan::weak_value_entry::Forgery::TamperImportSchema,
        plan::weak_value_entry::Forgery::DropRightSide,
        plan::weak_value_entry::Forgery::ExpandCollectRoots,
    ] {
        let err = plan::weak_value_entry::seal_with_forgery(&unit, &catalog(), profile(), forgery)
            .expect_err(&format!("forgery {forgery:?} must be rejected"));
        assert_eq!(err.phase, Phase::Validate, "{forgery:?}: {err}");
    }

    let main_catalog = host_owner::catalog().unwrap();
    let pending_catalog = host_owner::pending_table_catalog().unwrap();
    assert_eq!(main_catalog.fingerprint().as_u64(), 5570620328088824542);
    assert_eq!(pending_catalog.fingerprint().as_u64(), 7610163918941730988);
    assert_eq!(pending_catalog.functions().len(), 1);
    for (existing, expected) in [
        (
            host_owner::table_field_callable::catalog()
                .unwrap()
                .fingerprint(),
            18339148018919435846,
        ),
        (
            host_owner::nested_table_field_chain::catalog()
                .unwrap()
                .fingerprint(),
            15041199502491396364,
        ),
        (
            host_owner::nested_table_field_chain::detached_inner_capture::catalog()
                .unwrap()
                .fingerprint(),
            12244578721446073876,
        ),
        (
            host_owner::mutable_number_upvalue::catalog()
                .unwrap()
                .fingerprint(),
            7728110387525105302,
        ),
    ] {
        assert_eq!(existing.as_u64(), expected);
    }
    for name in [
        "lua_internal::set_edge",
        "lua_internal::set_metatable",
        "lua_internal::collect",
        "lua_internal::return_scalar",
    ] {
        let expected_schema = vm::HostImportSchema::from_function(
            &main_catalog,
            main_catalog.function(name).expect(name),
        );
        let matching = planned
            .calls()
            .iter()
            .filter(|call| call.target.name == name)
            .collect::<Vec<_>>();
        assert!(!matching.is_empty(), "expected {name} in plan calls");
        for call in matching {
            assert_eq!(call.target.schema, expected_schema, "{name}");
        }
    }
    let pending_schema = vm::HostImportSchema::from_function(
        &pending_catalog,
        pending_catalog
            .function(PENDING_READ_HOST)
            .expect("pending read schema"),
    );
    for call in &read_calls {
        assert_eq!(call.target.params, vec![Host::Unknown, Host::Float]);
        assert_eq!(call.target.return_type, Host::Unknown);
        assert_eq!(call.target.schema, pending_schema);
        assert_eq!(
            call.target.schema.fingerprint,
            pending_catalog.fingerprint()
        );
    }

    let ir = STRICT_LUA_PLUGIN.parse_source(&collect_source).unwrap();
    assert_eq!(ir.locals, 6);
    let Some(Stmt::Expr {
        expr: Expr::Call(_, _, args, Some(res), _),
        ..
    }) = ir.stmts.last()
    else {
        panic!("expected terminal ReturnScalar call");
    };
    assert_eq!(res.name, "lua_internal::return_scalar");
    assert_eq!(args.len(), 1);
    let Expr::IfElse {
        condition,
        then_expr,
        else_expr,
    } = &args[0]
    else {
        panic!("expected Expr::IfElse return value, got {:?}", args[0]);
    };
    assert!(matches!(then_expr.as_ref(), Expr::Float(v) if v.to_bits() == 1.0f64.to_bits()));
    assert!(matches!(else_expr.as_ref(), Expr::Float(v) if v.to_bits() == 0.0f64.to_bits()));
    let Expr::And(lhs, rhs) = condition.as_ref() else {
        panic!("expected short-circuit Expr::And, got {condition:?}");
    };
    assert!(matches!(
        lhs.as_ref(),
        Expr::Eq(call, null) if matches!(call.as_ref(), Expr::Call(_, _, _, Some(r), _) if r.name == PENDING_READ_HOST) && matches!(null.as_ref(), Expr::Null)
    ));
    assert!(matches!(
        rhs.as_ref(),
        Expr::Not(inner) if matches!(inner.as_ref(), Expr::Eq(call, null) if matches!(call.as_ref(), Expr::Call(_, _, _, Some(r), _) if r.name == PENDING_READ_HOST) && matches!(null.as_ref(), Expr::Null))
    ));

    // File compile vs CLI emit + run.
    let program = compile(&collect_path);
    let encoded = vm::vmbc::encode_program(&program).unwrap();
    if output.exists() {
        fs::remove_file(&output).unwrap();
    }
    let emitted = cli_emit(&collect_path);
    assert!(
        emitted.status.success(),
        "{}",
        String::from_utf8_lossy(&emitted.stderr)
    );
    assert!(emitted.stderr.is_empty());
    assert_eq!(fs::read(&output).unwrap(), encoded);

    let run_out = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(&collect_path)
        .output()
        .unwrap();
    assert!(
        run_out.status.success(),
        "{}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    assert!(run_out.stderr.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&run_out.stdout),
        "vm halted\nstack: [Float(1.0)]\n"
    );

    // Decode VMBC bytecode structure.
    let decoded = roundtrip(&program);
    let read_ips = decoded_call_ips(&decoded, PENDING_READ_HOST, 2);
    assert_eq!(read_ips.len(), 2);
    let ret_ips = decoded_call_ips(&decoded, "lua_internal::return_scalar", 1);
    assert_eq!(ret_ips.len(), 1);
    let ops = decode_vmbc(&decoded.code);
    let first_idx = ops.iter().position(|(ip, ..)| *ip == read_ips[0]).unwrap();
    let second_idx = ops.iter().position(|(ip, ..)| *ip == read_ips[1]).unwrap();
    let ret_idx = ops.iter().position(|(ip, ..)| *ip == ret_ips[0]).unwrap();
    assert!(first_idx < second_idx && second_idx < ret_idx);
    let first_import = call_import(&ops[first_idx].2);
    let second_import = call_import(&ops[second_idx].2);
    assert_eq!(first_import, second_import);
    assert_eq!(
        decoded.host_import_schemas()[first_import].as_ref(),
        Some(&pending_schema)
    );
    // Both reads load local owner + Float(1.0) key.
    for idx in [first_idx, second_idx] {
        assert_eq!(ops[idx - 2].1, OpCode::Ldloc);
        assert_eq!(ops[idx - 1].1, OpCode::Ldc);
        let cidx = usize::try_from(u32::from_le_bytes([
            ops[idx - 1].2[0],
            ops[idx - 1].2[1],
            ops[idx - 1].2[2],
            ops[idx - 1].2[3],
        ]))
        .unwrap();
        assert_eq!(decoded.constants[cidx], Value::Float(1.0));
    }
    assert_ne!(ops[first_idx - 2].2[0], ops[second_idx - 2].2[0]);
    // Between first read and second read: Null comparison and short-circuit Brfalse skipping second read.
    let has_null_ldc = |slice: &[(usize, OpCode, Vec<u8>)]| {
        slice.iter().any(|(_, op, args)| {
            if *op != OpCode::Ldc {
                return false;
            }
            let cidx =
                usize::try_from(u32::from_le_bytes([args[0], args[1], args[2], args[3]])).unwrap();
            decoded.constants[cidx] == Value::Null
        })
    };
    let between = &ops[first_idx + 1..second_idx];
    assert!(has_null_ldc(between), "left comparison must load Null");
    assert!(between.iter().any(|(_, op, _)| *op == OpCode::Ceq));
    let short_circuit = between
        .iter()
        .find(|(_, op, _)| *op == OpCode::Brfalse)
        .expect("short-circuit Brfalse after left comparison");
    assert!(jump_target(&short_circuit.2) > read_ips[1]);
    // After second read and before return_scalar: Null comparison, Not, and Float(1.0) / Float(0.0) loads merging at return_scalar.
    let tail = &ops[second_idx + 1..ret_idx];
    assert!(has_null_ldc(tail), "right comparison must load Null");
    assert!(tail.iter().any(|(_, op, _)| *op == OpCode::Ceq));
    assert!(tail.iter().any(|(_, op, _)| *op == OpCode::Not));
    let tail_merge = tail
        .iter()
        .rfind(|(_, op, _)| *op == OpCode::Br)
        .expect("then branch jumps to merge before return_scalar");
    assert_eq!(jump_target(&tail_merge.2), ret_ips[0]);
    let tail_floats = tail
        .iter()
        .filter_map(|(_, op, args)| {
            if *op != OpCode::Ldc {
                return None;
            }
            let cidx =
                usize::try_from(u32::from_le_bytes([args[0], args[1], args[2], args[3]])).unwrap();
            match decoded.constants[cidx] {
                Value::Float(v) => Some(v),
                _ => None,
            }
        })
        .collect::<Vec<_>>();
    assert!(tail_floats.contains(&1.0) && tail_floats.contains(&0.0));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ObsPoint {
    Setup,
    ScopeExited,
    Collect,
    PublishedReleased,
    WeakRead,
    StrongRead,
    Halt,
}

struct FiveTables {
    weak: Issued,
    mode: Issued,
    strong: Issued,
    orphan: Issued,
    held: Issued,
}

impl FiveTables {
    fn read_at_setup(vm: &mut Vm, weak_slot: u8, strong_slot: u8) -> Self {
        let weak_val = vm.locals()[usize::from(weak_slot)].clone();
        let strong_val = vm.locals()[usize::from(strong_slot)].clone();
        let weak = Issued::read(vm, weak_val);
        let strong = Issued::read(vm, strong_val);
        let (mode_val, orphan_val, held_val) = inspect(vm, |heap| {
            let mode = heap.metatable(weak.table).unwrap().expect("weak metatable");
            (
                heap.issued_value(mode).unwrap(),
                heap.number_value(weak.table, 1.0).unwrap(),
                heap.number_value(strong.table, 1.0).unwrap(),
            )
        });
        let mode = Issued::read(vm, mode_val);
        let orphan = Issued::read(vm, orphan_val);
        let held = Issued::read(vm, held_val);
        let slots = [
            weak.table.slot(),
            mode.table.slot(),
            strong.table.slot(),
            orphan.table.slot(),
            held.table.slot(),
        ];
        for i in 0..slots.len() {
            for j in i + 1..slots.len() {
                assert_ne!(slots[i], slots[j], "five distinct table slots");
            }
        }
        inspect(vm, |heap| {
            assert_eq!(heap.metatable(weak.table), Ok(Some(mode.table)));
            assert_eq!(
                heap.named_value(mode.table, "__mode"),
                Ok(Value::string("v"))
            );
            assert_eq!(
                heap.named_value(orphan.table, "self"),
                Ok(orphan.value.clone())
            );
            assert_eq!(heap.named_value(held.table, "self"), Ok(held.value.clone()));
            let w1 = heap.number_value(weak.table, 1.0).unwrap();
            let s1 = heap.number_value(strong.table, 1.0).unwrap();
            same_carrier(&w1, &orphan.value);
            same_carrier(&s1, &held.value);
        });
        Self {
            weak,
            mode,
            strong,
            orphan,
            held,
        }
    }

    fn as_named(&self) -> [(&'static str, &Issued); 5] {
        [
            ("weak", &self.weak),
            ("mode", &self.mode),
            ("strong", &self.strong),
            ("orphan", &self.orphan),
            ("held", &self.held),
        ]
    }
}

#[derive(Clone, Copy)]
struct PointExpectation {
    live_nodes: u32,
    live_edges: u32,
    edge_slots: u32,
    packed_roots: usize,
    root_slots: u32,
    live_roots: u32,
    peak_roots: u32,
    collections: u32,
    last_marked: u32,
    weak_values_cleared: u64,
    token_closes: u64,
    weak1_has_gap: bool,
    live_marked: bool,
    orphan_alive: bool,
}

fn observe_point(
    vm: &mut Vm,
    lane: &str,
    point: ObsPoint,
    tables: &FiveTables,
    packed_roots: &[(u32, u32)],
    expected: PointExpectation,
) -> (HeapStats, ScanMeter, usize) {
    let (stats, meter, resources) = host_owner::snapshot(vm);
    assert_eq!(
        stats.live_nodes, expected.live_nodes,
        "{lane}/{point:?} live_nodes"
    );
    assert_eq!(
        stats.live_edges, expected.live_edges,
        "{lane}/{point:?} live_edges"
    );
    assert_eq!(
        stats.edge_slots, expected.edge_slots,
        "{lane}/{point:?} edge_slots"
    );
    assert_eq!(
        packed_roots.len(),
        expected.packed_roots,
        "{lane}/{point:?} packed_roots"
    );
    assert_eq!(
        stats.root_slots, expected.root_slots,
        "{lane}/{point:?} root_slots"
    );
    assert_eq!(
        stats.live_roots, expected.live_roots,
        "{lane}/{point:?} live_roots"
    );
    assert_eq!(
        stats.peak_roots, expected.peak_roots,
        "{lane}/{point:?} peak_roots"
    );
    assert_eq!(
        stats.collections, expected.collections,
        "{lane}/{point:?} collections"
    );
    assert_eq!(
        stats.last_marked, expected.last_marked,
        "{lane}/{point:?} last_marked"
    );
    assert_eq!(
        meter.weak_values_cleared, expected.weak_values_cleared,
        "{lane}/{point:?} weak_values_cleared"
    );
    assert_eq!(
        meter.token_closes, expected.token_closes,
        "{lane}/{point:?} token_closes"
    );

    let (gap, table_states) = inspect(vm, |heap| {
        assert!(
            heap.saved_tail_state().is_none(),
            "{lane}/{point:?}: no parked tail"
        );
        let gap = heap.number_cursor_gap(tables.weak.table, 1.0);
        if expected.weak1_has_gap {
            assert!(
                matches!(gap, Some((_, generation)) if generation == tables.weak.table.generation()),
                "{lane}/{point:?}: expected physical weak[1] cursor gap, got {gap:?}"
            );
        } else {
            assert_eq!(
                gap, None,
                "{lane}/{point:?}: expected no weak[1] cursor gap"
            );
        }
        let mut states = Vec::with_capacity(5);
        for (name, issued) in tables.as_named() {
            let slot = issued.table.slot();
            let orig_gen = issued.table.generation();
            let stored_gen = heap.slot_generation(slot);
            let alive = heap.alive(issued.table);
            let marked = heap.table_marked(issued.table);
            if name == "orphan" && !expected.orphan_alive {
                assert_eq!(
                    stored_gen,
                    Some(orig_gen.checked_add(1).unwrap()),
                    "{lane}/{point:?}: orphan generation must advance"
                );
                assert!(!alive, "{lane}/{point:?}: orphan must not be alive");
                assert!(
                    !marked,
                    "{lane}/{point:?}: reclaimed orphan must not be marked"
                );
            } else {
                assert_eq!(
                    stored_gen,
                    Some(orig_gen),
                    "{lane}/{point:?}: {name} generation must stay original"
                );
                assert!(alive, "{lane}/{point:?}: {name} must be alive");
                let expect_marked = if name == "orphan" {
                    false
                } else {
                    expected.live_marked
                };
                assert_eq!(
                    marked, expect_marked,
                    "{lane}/{point:?}: {name} marked bit mismatch"
                );
            }
            states.push((name, slot, orig_gen, stored_gen, alive, marked));
        }
        (gap, states)
    });

    println!(
        "obs lane={lane} point={point:?} ip={} live_nodes={} edges={}/{} packed_roots={packed_roots:?} roots={}/{} peak_roots={} collections={} last_marked={} weak_cleared={} token_closes={} resources={} weak1_gap={gap:?} tables={table_states:?}",
        vm.ip(),
        stats.live_nodes,
        stats.live_edges,
        stats.edge_slots,
        stats.live_roots,
        stats.root_slots,
        stats.peak_roots,
        stats.collections,
        stats.last_marked,
        meter.weak_values_cleared,
        meter.token_closes,
        resources,
    );
    (stats, meter, resources)
}

fn decoded_observation_ips(program: &Program) -> (usize, usize, usize, usize, usize, usize) {
    let set_edge_ips = decoded_call_ips(program, "lua_internal::set_edge", 3);
    let collect_ips = decoded_call_ips(program, "lua_internal::collect", 1);
    let read_ips = decoded_call_ips(program, PENDING_READ_HOST, 2);
    assert_eq!(
        (set_edge_ips.len(), collect_ips.len(), read_ips.len()),
        (5, 1, 2)
    );
    let ops = decode_vmbc(&program.code);
    let last_edge_pos = ops
        .iter()
        .position(|(ip, op, _)| *ip == set_edge_ips[4] && *op == OpCode::Call)
        .expect("fifth set_edge call");
    assert_eq!(
        ops[last_edge_pos + 1].1,
        OpCode::Stloc,
        "discard after strong[1]=held"
    );
    let setup_ip = ops[last_edge_pos + 1].0;
    let scope_exited_ip = ops[last_edge_pos + 2].0;
    let collect_pos = ops
        .iter()
        .position(|(ip, op, _)| *ip == collect_ips[0] && *op == OpCode::Call)
        .expect("collect call");
    let collect_ip = ops[collect_pos].0;
    let published_released_ip = ops[collect_pos + 1].0;
    let weak_read_ip = read_ips[0];
    let strong_read_ip = read_ips[1];
    assert!(
        setup_ip < scope_exited_ip
            && scope_exited_ip < collect_ip
            && collect_ip < published_released_ip
            && published_released_ip < weak_read_ip
            && weak_read_ip < strong_read_ip
    );
    (
        setup_ip,
        scope_exited_ip,
        collect_ip,
        published_released_ip,
        weak_read_ip,
        strong_read_ip,
    )
}

fn read_packed_roots(vm: &mut Vm, tables: &FiveTables) -> Vec<(u32, u32)> {
    let packed_roots = {
        let tail = host_call_stack_tail(vm, "lua_internal::collect", 1);
        let Value::Array(arr) = &tail[0] else {
            panic!("expected packed root array, got {:?}", tail[0]);
        };
        arr.as_ref().clone()
    };
    assert_eq!(
        packed_roots.len(),
        3,
        "exact root packet {{weak, mode, strong}}"
    );
    same_carrier(&packed_roots[0], &tables.weak.value);
    same_carrier(&packed_roots[1], &tables.mode.value);
    same_carrier(&packed_roots[2], &tables.strong.value);
    let mut ids = Vec::with_capacity(3);
    for root in &packed_roots {
        let id = host_owner::table_identity(vm, root).expect("live table root");
        assert_ne!(
            id,
            (
                tables.orphan.table.domain(),
                tables.orphan.table.slot(),
                tables.orphan.table.generation()
            )
        );
        assert_ne!(
            id,
            (
                tables.held.table.domain(),
                tables.held.table.slot(),
                tables.held.table.generation()
            )
        );
        ids.push((id.1, id.2));
    }
    assert_eq!(
        ids,
        vec![
            (tables.weak.table.slot(), tables.weak.table.generation()),
            (tables.mode.table.slot(), tables.mode.table.generation()),
            (tables.strong.table.slot(), tables.strong.table.generation()),
        ]
    );
    ids
}

fn bind_vm_with_limits(program: Program, limits: HeapLimits) -> Vm {
    let mut vm = bind_vm(program, Collection::Enabled);
    edit_heap(&mut vm, |h| {
        h.constrain_capture_limits(limits);
        Ok(())
    });
    vm
}

fn verify_quotas_and_slot_reuse(
    program: &Program,
    collect_ip: usize,
    weak_read_ip: usize,
    strong_read_ip: usize,
) {
    let tight = HeapLimits {
        nodes: 5,
        roots: 3,
        edges: 5,
        ..HeapLimits::production()
    };

    // 1. Exact minimum quota (5 nodes, 3 roots, 5 occupied edges) completes normally.
    {
        let mut vm = bind_vm_with_limits(program.clone(), tight);
        vm.clear_fuel();
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        assert_eq!(vm.stack(), &[Value::Float(1.0)]);
        let (stats, meter, _) = host_owner::snapshot(&mut vm);
        assert_eq!(
            (
                stats.collections,
                stats.live_nodes,
                stats.live_edges,
                stats.edge_slots,
                stats.live_roots,
                stats.root_slots,
                stats.peak_nodes,
                stats.peak_roots,
                stats.peak_edges,
            ),
            (1, 4, 3, 4, 0, 0, 5, 3, 5)
        );
        assert_eq!((meter.weak_values_cleared, meter.token_closes), (1, 1));
    }

    // 2. Root quota boundary: roots=2 refuses at collect_ip, roots=3 succeeds.
    {
        let mut vm = bind_vm(program.clone(), Collection::Enabled);
        run_until_ip(&mut vm, collect_ip, "root quota 2 at collect");
        edit_heap(&mut vm, |h| {
            h.constrain_capture_limits(HeapLimits {
                roots: 2,
                ..h.limits_for_test()
            });
            Ok(())
        });
        let before = host_owner::snapshot(&mut vm);
        vm.clear_fuel();
        let err = vm.run().expect_err("roots=2 must refuse 3 packed roots");
        assert!(
            err.to_string()
                .contains(&HeapError::RootCapacity.to_string()),
            "{err}"
        );
        assert_eq!(host_owner::snapshot(&mut vm), before);
        assert_eq!(before.0.collections, 0);
        assert_eq!(
            (
                before.0.live_nodes,
                before.0.live_edges,
                before.0.edge_slots
            ),
            (5, 5, 5)
        );
        assert_eq!(
            (
                before.0.root_slots,
                before.0.live_roots,
                before.0.peak_roots
            ),
            (0, 0, 0)
        );
    }
    {
        let mut vm = bind_vm(program.clone(), Collection::Enabled);
        run_until_ip(&mut vm, collect_ip, "root quota 3 at collect");
        edit_heap(&mut vm, |h| {
            h.constrain_capture_limits(HeapLimits {
                roots: 3,
                ..h.limits_for_test()
            });
            Ok(())
        });
        vm.clear_fuel();
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        assert_eq!(vm.stack(), &[Value::Float(1.0)]);
        let (stats, _, _) = host_owner::snapshot(&mut vm);
        assert_eq!(
            (
                stats.collections,
                stats.peak_roots,
                stats.root_slots,
                stats.live_roots
            ),
            (1, 3, 0, 0)
        );
    }

    // 3. checked_add overflow guard on root frame width (start + u32::MAX overflows without wraparound).
    {
        let mut vm = bind_vm(program.clone(), Collection::Enabled);
        edit_heap(&mut vm, |h| {
            let frame = h.enter_roots(1)?;
            assert_eq!(h.enter_roots(u32::MAX), Err(HeapError::RootCapacity));
            assert_eq!((h.stats().root_slots, h.stats().live_roots), (1, 0));
            h.leave_roots(frame)?;
            assert_eq!((h.stats().root_slots, h.stats().live_roots), (0, 0));
            Ok(())
        });
    }

    // 4. Node quota boundary (nodes=4): 5th table allocation refuses, keeping prior prefix state.
    {
        let mut vm = bind_vm_with_limits(program.clone(), HeapLimits { nodes: 4, ..tight });
        vm.clear_fuel();
        let err = vm.run().expect_err("nodes=4 must refuse 5th table");
        assert!(
            err.to_string()
                .contains(&HeapError::NodeCapacity.to_string()),
            "{err}"
        );
        let (stats, _, _) = host_owner::snapshot(&mut vm);
        assert_eq!(
            (
                stats.collections,
                stats.live_nodes,
                stats.node_slots,
                stats.live_edges,
                stats.edge_slots
            ),
            (0, 4, 4, 3, 3)
        );
    }

    // 5. Edge quota boundary (edges=4): 5th edge write refuses, keeping prior prefix state.
    {
        let mut vm = bind_vm_with_limits(program.clone(), HeapLimits { edges: 4, ..tight });
        vm.clear_fuel();
        let err = vm.run().expect_err("edges=4 must refuse 5th edge");
        assert!(
            err.to_string()
                .contains(&HeapError::EdgeCapacity.to_string()),
            "{err}"
        );
        let (stats, _, _) = host_owner::snapshot(&mut vm);
        assert_eq!(
            (
                stats.collections,
                stats.live_nodes,
                stats.node_slots,
                stats.live_edges,
                stats.edge_slots
            ),
            (0, 5, 5, 4, 4)
        );
    }

    // 6. Post-collection occupied-edge quota: 3 live / 4 occupied includes weak[1] cursor gap.
    {
        let mut vm = bind_vm_with_limits(program.clone(), tight);
        run_until_ip(
            &mut vm,
            weak_read_ip,
            "post-collect edge quota at weak read",
        );
        let weak_val = host_call_stack_tail(&vm, PENDING_READ_HOST, 2)[0].clone();
        let weak = Issued::read(&mut vm, weak_val);
        let strong_val = vm.locals()[2].clone();
        let strong = Issued::read(&mut vm, strong_val);
        let held_val = inspect(&mut vm, |h| h.number_value(strong.table, 1.0).unwrap());
        let held = Issued::read(&mut vm, held_val);
        inspect(&mut vm, |h| {
            let s = h.stats();
            assert_eq!((s.live_edges, s.edge_slots), (3, 4));
            assert!(h.number_cursor_gap(weak.table, 1.0).is_some());
            assert_eq!(s.edge_slots.checked_add(1), Some(tight.edges));
        });
        // 5th occupied slot uses remaining capacity while preserving the weak[1] cursor gap.
        edit_heap(&mut vm, |h| h.set_number_edge(weak.table, 2.0, held.table));
        inspect(&mut vm, |h| {
            let s = h.stats();
            assert_eq!((s.live_edges, s.edge_slots), (4, 5));
            assert!(h.number_cursor_gap(weak.table, 1.0).is_some());
        });
        // 6th insert hits occupied_edges == 5 and reclaims the weak[1] cursor gap.
        edit_heap(&mut vm, |h| h.set_number_edge(weak.table, 3.0, held.table));
        inspect(&mut vm, |h| {
            let s = h.stats();
            assert_eq!((s.live_edges, s.edge_slots), (5, 5));
            assert_eq!(h.number_cursor_gap(weak.table, 1.0), None);
        });
        // Once occupied_edges == 5 with no gap left, the next insert refuses with EdgeCapacity.
        let at_cap = host_owner::snapshot(&mut vm);
        let err = heap::with_heap(&mut vm.host_context(), |h| {
            h.set_number_edge(weak.table, 4.0, held.table)
        })
        .expect_err("no edge capacity or cursor gap remains");
        assert_eq!(err, HeapError::EdgeCapacity);
        assert_eq!(host_owner::snapshot(&mut vm), at_cap);
    }

    // 7. Slot reuse after orphan reclamation under tight nodes=5: old orphan handle & token remain stale.
    {
        let (weak_owner_load_ip, weak_owner_slot) = decoded_read_owner_load(program, weak_read_ip);
        let mut vm = bind_vm_with_limits(program.clone(), tight);
        run_until_ip(&mut vm, collect_ip, "slot reuse before collect");
        let (_, strong_owner_slot) = decoded_read_owner_load(program, strong_read_ip);
        let tables = FiveTables::read_at_setup(&mut vm, weak_owner_slot, strong_owner_slot);
        let orphan = tables.orphan.clone();

        run_until_ip(&mut vm, weak_owner_load_ip, "slot reuse after collect");
        inspect(&mut vm, |h| {
            let s = h.stats();
            assert_eq!((s.collections, s.live_nodes, s.node_slots), (1, 4, 5));
            assert_eq!(h.free_slot_count(), 1);
            assert_eq!(
                h.slot_generation(orphan.table.slot()),
                Some(orphan.table.generation().checked_add(1).unwrap())
            );
        });
        orphan.assert_closed(&mut vm);

        // Reallocate under nodes=5: must reuse orphan's freed slot at generation + 1.
        let reused_val = heap::publish_guest(&mut vm.host_context()).unwrap();
        let reused = Issued::read(&mut vm, reused_val);
        assert_eq!(reused.table.slot(), orphan.table.slot());
        assert_eq!(
            reused.table.generation(),
            orphan.table.generation().checked_add(1).unwrap()
        );
        inspect(&mut vm, |h| {
            let s = h.stats();
            assert_eq!((s.live_nodes, s.node_slots), (5, 5));
            assert_eq!(h.free_slot_count(), 0);
            assert!(!h.alive(orphan.table));
            assert_eq!(
                h.number_value(orphan.table, 1.0),
                Err(HeapError::StaleHandle)
            );
            assert!(matches!(h.guest_class(&orphan.value), GuestClass::Unissued));
            assert!(h.alive(reused.table));
        });
        reused.assert_live(&mut vm);
        orphan.assert_stale_after_reuse(&mut vm);

        // One more allocation exceeds tight nodes=5 without free slots.
        assert_eq!(
            heap::publish_guest(&mut vm.host_context()),
            Err(HeapError::NodeCapacity)
        );

        // Even with orphan's physical slot now live at generation 2, injecting old orphan at weak_read_ip still faults.
        vm.set_local(weak_owner_slot, orphan.value.clone()).unwrap();
        run_until_ip(
            &mut vm,
            weak_read_ip,
            "reused slot stale orphan at weak read",
        );
        let snap = host_owner::snapshot(&mut vm);
        vm.clear_fuel();
        let err = vm
            .run()
            .expect_err("stale orphan carrier must still fault after slot reuse");
        assert!(
            err.to_string()
                .contains("pending read owner is not a live Lua table"),
            "{err}"
        );
        assert_eq!(host_owner::snapshot(&mut vm), snap);
        println!(
            "quota_reuse_ok tight=(5,3,5) reused_slot={} old_gen={} new_gen={}",
            reused.table.slot(),
            orphan.table.generation(),
            reused.table.generation()
        );
    }
}

#[test]
fn real_collection_reclaims_only_the_weak_self_cycle() {
    let program = roundtrip(&compile(&fixture("collect")));
    let (
        setup_ip,
        scope_exited_ip,
        collect_ip,
        published_released_ip,
        weak_read_ip,
        strong_read_ip,
    ) = decoded_observation_ips(&program);

    let mut vm = bind_vm(program.clone(), Collection::Enabled);

    let (_, weak_slot) = decoded_read_owner_load(&program, weak_read_ip);
    let (_, strong_slot) = decoded_read_owner_load(&program, strong_read_ip);

    // Point 1: Setup (all 5 tables and 5 fields populated, metatable installed, before do exit).
    run_until_ip(&mut vm, setup_ip, "point 1 Setup");
    let tables = FiveTables::read_at_setup(&mut vm, weak_slot, strong_slot);
    let pre_expect = PointExpectation {
        live_nodes: 5,
        live_edges: 5,
        edge_slots: 5,
        packed_roots: 0,
        root_slots: 0,
        live_roots: 0,
        peak_roots: 0,
        collections: 0,
        last_marked: 0,
        weak_values_cleared: 0,
        token_closes: 0,
        weak1_has_gap: false,
        live_marked: false,
        orphan_alive: true,
    };
    observe_point(
        &mut vm,
        "enabled",
        ObsPoint::Setup,
        &tables,
        &[],
        pre_expect,
    );

    // Point 2: ScopeExited (after do block exit; residual Core locals are not Lua roots).
    run_until_ip(&mut vm, scope_exited_ip, "point 2 ScopeExited");
    observe_point(
        &mut vm,
        "enabled",
        ObsPoint::ScopeExited,
        &tables,
        &[],
        pre_expect,
    );

    // Point 3: Collect (at collect_ip before execution; packed roots == {weak, mode, strong}).
    run_until_ip(&mut vm, collect_ip, "point 3 Collect");
    let packed_root_ids = read_packed_roots(&mut vm, &tables);
    let (before_stats, before_meter, before_resources) = observe_point(
        &mut vm,
        "enabled",
        ObsPoint::Collect,
        &tables,
        &packed_root_ids,
        PointExpectation {
            packed_roots: 3,
            ..pre_expect
        },
    );

    // Point 4: Published/Released (immediately after lua_internal::collect returns).
    assert_eq!(step_one(&mut vm), VmStatus::Yielded);
    assert_eq!(vm.ip(), published_released_ip);
    let post_expect = PointExpectation {
        live_nodes: 4,
        live_edges: 3,
        edge_slots: 4,
        packed_roots: 0,
        root_slots: 0,
        live_roots: 0,
        peak_roots: 3,
        collections: before_stats.collections + 1,
        last_marked: 4,
        weak_values_cleared: before_meter.weak_values_cleared + 1,
        token_closes: before_meter.token_closes + 1,
        weak1_has_gap: true,
        live_marked: true,
        orphan_alive: false,
    };
    let after_snap = observe_point(
        &mut vm,
        "enabled",
        ObsPoint::PublishedReleased,
        &tables,
        &[],
        post_expect,
    );
    assert_eq!(after_snap.2, before_resources - 1);
    inspect(&mut vm, |heap| {
        assert_eq!(heap.number_value(tables.weak.table, 1.0), Ok(Value::Null));
        let s1 = heap.number_value(tables.strong.table, 1.0).unwrap();
        same_carrier(&s1, &tables.held.value);
        assert_eq!(
            heap.named_value(tables.held.table, "self"),
            Ok(tables.held.value.clone())
        );
    });
    tables.weak.assert_live(&mut vm);
    tables.mode.assert_live(&mut vm);
    tables.strong.assert_live(&mut vm);
    tables.held.assert_live(&mut vm);
    tables.orphan.assert_closed(&mut vm);

    // Point 5: WeakRead (real read_pending_table(weak, 1.0) -> Value::Null).
    run_until_ip(&mut vm, weak_read_ip, "point 5 WeakRead");
    let left_args = host_call_stack_tail(&vm, PENDING_READ_HOST, 2).to_vec();
    same_carrier(&left_args[0], &tables.weak.value);
    assert_eq!(left_args[1], Value::Float(1.0));
    assert_eq!(step_one(&mut vm), VmStatus::Yielded);
    assert_eq!(vm.stack().last(), Some(&Value::Null));
    assert_eq!(
        observe_point(
            &mut vm,
            "enabled",
            ObsPoint::WeakRead,
            &tables,
            &[],
            post_expect,
        ),
        after_snap
    );

    // Point 6: StrongRead (real read_pending_table(strong, 1.0) -> original live held carrier).
    run_until_ip(&mut vm, strong_read_ip, "point 6 StrongRead");
    let right_args = host_call_stack_tail(&vm, PENDING_READ_HOST, 2).to_vec();
    same_carrier(&right_args[0], &tables.strong.value);
    assert_eq!(right_args[1], Value::Float(1.0));
    assert_eq!(step_one(&mut vm), VmStatus::Yielded);
    same_carrier(vm.stack().last().unwrap(), &tables.held.value);
    assert_eq!(
        observe_point(
            &mut vm,
            "enabled",
            ObsPoint::StrongRead,
            &tables,
            &[],
            post_expect,
        ),
        after_snap
    );

    // Point 7: Halt ([Float(1.0)]).
    vm.clear_fuel();
    assert_eq!(vm.run().unwrap(), VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Float(1.0)]);
    assert_eq!(
        observe_point(
            &mut vm,
            "enabled",
            ObsPoint::Halt,
            &tables,
            &[],
            post_expect,
        ),
        after_snap
    );

    // Disabled collection lane: same source and read sites, zero cycles/closes/gaps,
    // left read returns orphan -> Eq(..., Null) is false -> skips strong_read_ip -> Halt [Float(0.0)].
    let mut disabled = bind_vm(program.clone(), Collection::Disabled);
    run_until_ip(&mut disabled, setup_ip, "disabled Setup");
    let d_tables = FiveTables::read_at_setup(&mut disabled, weak_slot, strong_slot);
    let d_snap = observe_point(
        &mut disabled,
        "disabled",
        ObsPoint::Setup,
        &d_tables,
        &[],
        pre_expect,
    );
    run_until_ip(&mut disabled, scope_exited_ip, "disabled ScopeExited");
    assert_eq!(
        observe_point(
            &mut disabled,
            "disabled",
            ObsPoint::ScopeExited,
            &d_tables,
            &[],
            pre_expect,
        ),
        d_snap
    );
    run_until_ip(&mut disabled, collect_ip, "disabled Collect");
    let d_packed = read_packed_roots(&mut disabled, &d_tables);
    assert_eq!(
        observe_point(
            &mut disabled,
            "disabled",
            ObsPoint::Collect,
            &d_tables,
            &d_packed,
            PointExpectation {
                packed_roots: 3,
                ..pre_expect
            },
        ),
        d_snap
    );
    assert_eq!(step_one(&mut disabled), VmStatus::Yielded);
    assert_eq!(disabled.ip(), published_released_ip);
    assert_eq!(
        observe_point(
            &mut disabled,
            "disabled",
            ObsPoint::PublishedReleased,
            &d_tables,
            &[],
            pre_expect,
        ),
        d_snap
    );
    run_until_ip(&mut disabled, weak_read_ip, "disabled WeakRead");
    let d_left_args = host_call_stack_tail(&disabled, PENDING_READ_HOST, 2).to_vec();
    same_carrier(&d_left_args[0], &d_tables.weak.value);
    assert_eq!(d_left_args[1], Value::Float(1.0));
    assert_eq!(step_one(&mut disabled), VmStatus::Yielded);
    same_carrier(disabled.stack().last().unwrap(), &d_tables.orphan.value);
    assert_eq!(
        observe_point(
            &mut disabled,
            "disabled",
            ObsPoint::WeakRead,
            &d_tables,
            &[],
            pre_expect,
        ),
        d_snap
    );
    run_to_halt_skipping_ip(&mut disabled, strong_read_ip, "disabled lane");
    assert_eq!(disabled.stack(), &[Value::Float(0.0)]);
    assert_eq!(
        observe_point(
            &mut disabled,
            "disabled",
            ObsPoint::Halt,
            &d_tables,
            &[],
            pre_expect,
        ),
        d_snap
    );
    d_tables.weak.assert_live(&mut disabled);
    d_tables.mode.assert_live(&mut disabled);
    d_tables.strong.assert_live(&mut disabled);
    d_tables.orphan.assert_live(&mut disabled);
    d_tables.held.assert_live(&mut disabled);

    // Quotas (root=3, node/edge checked_add boundaries) and orphan slot reuse stale check.
    verify_quotas_and_slot_reuse(&program, collect_ip, weak_read_ip, strong_read_ip);
}

#[test]
fn terminal_reads_use_the_staged_owner_and_numeric_slot() {
    let program = roundtrip(&compile(&fixture("collect")));
    let read_ips = decoded_call_ips(&program, PENDING_READ_HOST, 2);
    assert_eq!(read_ips.len(), 2);
    let weak_read_ip = read_ips[0];
    let strong_read_ip = read_ips[1];

    let setup_at_weak = || {
        let mut vm = bind_vm(program.clone(), Collection::Enabled);
        run_until_ip(&mut vm, weak_read_ip, "setup at weak read");
        let tail = host_call_stack_tail(&vm, PENDING_READ_HOST, 2).to_vec();
        assert_eq!(tail[1], Value::Float(1.0));
        let weak = Issued::read(&mut vm, tail[0].clone());
        let strong_val = vm.locals()[2].clone();
        let strong = Issued::read(&mut vm, strong_val);
        let held_val = inspect(&mut vm, |h| h.number_value(strong.table, 1.0).unwrap());
        let held = Issued::read(&mut vm, held_val);
        (vm, weak, strong, held)
    };

    // Case A: backfill weak[1] = held -> left read returns held, short-circuits, Halt [Float(0.0)].
    {
        let (mut vm, weak, _strong, held) = setup_at_weak();
        edit_heap(&mut vm, |h| h.set_number_edge(weak.table, 1.0, held.table));
        assert_eq!(step_one(&mut vm), VmStatus::Yielded);
        same_carrier(vm.stack().last().unwrap(), &held.value);
        run_to_halt_skipping_ip(&mut vm, strong_read_ip, "case A backfill weak[1]");
        assert_eq!(vm.stack(), &[Value::Float(0.0)]);
    }

    // Case B: keep weak[1] nil, set weak[2] = held -> key 1 still reads Value::Null, Halt [Float(1.0)].
    {
        let (mut vm, weak, _strong, held) = setup_at_weak();
        edit_heap(&mut vm, |h| h.set_number_edge(weak.table, 2.0, held.table));
        assert_eq!(step_one(&mut vm), VmStatus::Yielded);
        assert_eq!(vm.stack().last(), Some(&Value::Null));
        vm.clear_fuel();
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        assert_eq!(vm.stack(), &[Value::Float(1.0)]);
    }

    // Case C: pass left, stop at strong read, move strong[1] to strong[2] -> right reads Value::Null, Halt [Float(0.0)].
    {
        let mut vm = bind_vm(program.clone(), Collection::Enabled);
        run_until_ip(&mut vm, strong_read_ip, "at strong read");
        let tail = host_call_stack_tail(&vm, PENDING_READ_HOST, 2).to_vec();
        assert_eq!(tail[1], Value::Float(1.0));
        let strong = Issued::read(&mut vm, tail[0].clone());
        let held_val = inspect(&mut vm, |h| h.number_value(strong.table, 1.0).unwrap());
        let held = Issued::read(&mut vm, held_val);
        edit_heap(&mut vm, |h| {
            h.set_number_edge(strong.table, 2.0, held.table)?;
            h.clear_number_edge(strong.table, 1.0)
        });
        let before_cols = host_owner::snapshot(&mut vm).0.collections;
        assert_eq!(step_one(&mut vm), VmStatus::Yielded);
        assert_eq!(vm.stack().last(), Some(&Value::Null));
        vm.clear_fuel();
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        assert_eq!(host_owner::snapshot(&mut vm).0.collections, before_cols);
        assert_eq!(vm.stack(), &[Value::Float(0.0)]);
    }

    // Case D1: stale owner carrier (real reclaimed orphan injected at weak read) -> checked-owner fault.
    {
        let collect_ips = decoded_call_ips(&program, "lua_internal::collect", 1);
        assert_eq!(collect_ips.len(), 1);
        let collect_ip = collect_ips[0];
        let (weak_owner_load_ip, weak_owner_slot) = decoded_read_owner_load(&program, weak_read_ip);
        assert!(collect_ip < weak_owner_load_ip && weak_owner_load_ip < weak_read_ip);

        let mut vm = bind_vm(program.clone(), Collection::Enabled);
        run_until_ip(&mut vm, collect_ip, "stale owner before collect");
        let packed_roots = {
            let tail = host_call_stack_tail(&vm, "lua_internal::collect", 1);
            let Value::Array(arr) = &tail[0] else {
                panic!("expected packed root array, got {:?}", tail[0]);
            };
            arr.as_ref().clone()
        };
        assert_eq!(packed_roots.len(), 3);
        let weak = Issued::read(&mut vm, packed_roots[0].clone());
        let orphan_val = inspect(&mut vm, |heap| heap.number_value(weak.table, 1.0).unwrap());
        let orphan = Issued::read(&mut vm, orphan_val);
        let before_cols = host_owner::snapshot(&mut vm).0.collections;

        run_until_ip(&mut vm, weak_owner_load_ip, "stale owner before weak load");
        assert_eq!(host_owner::snapshot(&mut vm).0.collections, before_cols + 1);
        orphan.assert_closed(&mut vm);

        vm.set_local(weak_owner_slot, orphan.value.clone()).unwrap();
        run_until_ip(&mut vm, weak_read_ip, "stale owner at weak read");
        {
            let tail = host_call_stack_tail(&vm, PENDING_READ_HOST, 2);
            same_carrier(&tail[0], &orphan.value);
            assert_eq!(tail[1], Value::Float(1.0));
        }
        orphan.assert_closed(&mut vm);

        let snap = host_owner::snapshot(&mut vm);
        vm.clear_fuel();
        let err = vm.run().expect_err("stale owner must fault");
        assert!(
            err.to_string()
                .contains("pending read owner is not a live Lua table"),
            "{err}"
        );
        assert_eq!(host_owner::snapshot(&mut vm), snap);
    }

    // Case D2: non-finite numeric key -> checked-key fault.
    for bad_key in [f64::NAN, f64::INFINITY] {
        let bad_program = rewrite_read_key_const(&program, weak_read_ip, bad_key);
        let mut vm = bind_vm(bad_program, Collection::Enabled);
        run_until_ip(&mut vm, weak_read_ip, "non-finite key at weak read");
        let snap = host_owner::snapshot(&mut vm);
        vm.clear_fuel();
        let err = vm.run().expect_err("non-finite key must fault");
        assert!(
            err.to_string()
                .contains("pending read requires a finite numeric key"),
            "{err}"
        );
        assert_eq!(host_owner::snapshot(&mut vm), snap);
    }
}

#[test]
fn real_read_at_key_two_returns_non_nil_while_key_one_is_nil() {
    let program = roundtrip(&compile(&fixture("collect")));
    let read_ips = decoded_call_ips(&program, PENDING_READ_HOST, 2);
    assert_eq!(read_ips.len(), 2);
    let weak_read_ip = read_ips[0];
    let strong_read_ip = read_ips[1];

    // Baseline witness: unmodified program reaches weak_read_ip with (weak, Float(1.0)) and weak[1] == nil.
    {
        let mut base_vm = bind_vm(program.clone(), Collection::Enabled);
        run_until_ip(&mut base_vm, weak_read_ip, "baseline at weak read");
        let tail = host_call_stack_tail(&base_vm, PENDING_READ_HOST, 2).to_vec();
        assert_eq!(tail[1], Value::Float(1.0));
        let weak = Issued::read(&mut base_vm, tail[0].clone());
        inspect(&mut base_vm, |h| {
            assert_eq!(h.number_value(weak.table, 1.0), Ok(Value::Null));
        });
    }

    // Key-2 witness: rewrite only the real weak read key from 1.0 to 2.0, independently encode/decode.
    let orig_bytes = vm::vmbc::encode_program(&program).unwrap();
    let key2_program = rewrite_read_key_const(&program, weak_read_ip, 2.0);
    let key2_bytes = vm::vmbc::encode_program(&key2_program).unwrap();
    assert_ne!(key2_bytes, orig_bytes);
    let key2_program = vm::vmbc::decode_program(&key2_bytes).unwrap();
    let key2_ops = decode_vmbc(&key2_program.code);
    let key2_pos = key2_ops
        .iter()
        .position(|(ip, op, _)| *ip == weak_read_ip && *op == OpCode::Call)
        .expect("decoded key-2 weak read call");
    let key2_cidx = usize::try_from(u32::from_le_bytes([
        key2_ops[key2_pos - 1].2[0],
        key2_ops[key2_pos - 1].2[1],
        key2_ops[key2_pos - 1].2[2],
        key2_ops[key2_pos - 1].2[3],
    ]))
    .unwrap();
    assert_eq!(key2_program.constants[key2_cidx], Value::Float(2.0));
    let key2_import = call_import(&key2_ops[key2_pos].2);
    assert_eq!(
        key2_program.host_import_schemas()[key2_import]
            .as_ref()
            .unwrap()
            .fingerprint,
        host_owner::pending_table_catalog().unwrap().fingerprint()
    );
    let mut vm = bind_vm(key2_program, Collection::Enabled);
    run_until_ip(&mut vm, weak_read_ip, "key2 at weak read");
    let tail = host_call_stack_tail(&vm, PENDING_READ_HOST, 2).to_vec();
    assert_eq!(tail[1], Value::Float(2.0));
    let weak = Issued::read(&mut vm, tail[0].clone());
    let strong_val = vm.locals()[2].clone();
    let strong = Issued::read(&mut vm, strong_val);
    let held_val = inspect(&mut vm, |h| h.number_value(strong.table, 1.0).unwrap());
    let held = Issued::read(&mut vm, held_val);

    // Keep weak[1] nil and install live held at weak[2].
    inspect(&mut vm, |h| {
        assert_eq!(h.number_value(weak.table, 1.0), Ok(Value::Null));
    });
    edit_heap(&mut vm, |h| h.set_number_edge(weak.table, 2.0, held.table));
    inspect(&mut vm, |h| {
        assert_eq!(h.number_value(weak.table, 1.0), Ok(Value::Null));
    });
    let snap = host_owner::snapshot(&mut vm);

    // Execute the real read_pending_table host call at key 2.0: must return live held carrier (non-nil).
    assert_eq!(step_one(&mut vm), VmStatus::Yielded);
    let returned = vm.stack().last().expect("read result");
    assert_ne!(returned, &Value::Null);
    same_carrier(returned, &held.value);
    assert_eq!(host_owner::snapshot(&mut vm), snap);

    // Native Eq(held, Null) is false -> short-circuit skips second read IP -> Halt [Float(0.0)].
    run_to_halt_skipping_ip(&mut vm, strong_read_ip, "key-2 non-nil read");
    assert_eq!(vm.stack(), &[Value::Float(0.0)]);
}
