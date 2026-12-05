use std::{path::Path, process::Command};

use pd_vm_compat_frontends::{LuaCollection, strict_lua_compile_options};
use vm::{
    Debugger, JitConfig, OpCode, Program, ResourceHandle, Value, Vm, VmStatus, VmYieldReason,
};

use crate::heap::{self, GuestClass, LuaHeap, LuaTableResource, TableRef};
use crate::host_owner::{self, Collection, NEW_TABLE_WITH_CALL_ROOTS};

const SOURCE: &str = include_str!("../fixtures/luajit/running-call-allocation-gc.lua");

const FIXTURE: &str = "tests/fixtures/luajit/running-call-allocation-gc.lua";

#[test]
fn source_cli_and_bound_vm_complete_three_cycles() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE);
    let cli = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(&path)
        .output()
        .expect("launch the production CLI");
    let compiled =
        vm::compile_source_file_with_options(&path, strict_lua_compile_options().unwrap());
    assert!(
        cli.status.success() && compiled.is_ok(),
        "strict source admission: CLI {:?}: {}; source API: {:?}",
        cli.status.code(),
        String::from_utf8_lossy(&cli.stderr),
        compiled.as_ref().err(),
    );
    assert_eq!(cli.stdout, b"vm halted\nstack: [Float(58.0)]\n");
    let program = compiled.unwrap().program;
    let mut vm = super::bind_program(program.clone(), LuaCollection::Enabled);
    assert_eq!(
        LuaCollection::run_vm(&mut vm, None).unwrap(),
        VmStatus::Halted
    );
    assert_eq!(vm.stack(), &[Value::Float(58.0)]);
    observe_three_cycles(program);
}

#[derive(Clone, Copy)]
struct Cut {
    ip: usize,
    next: usize,
    depth: usize,
    dest: usize,
}

struct Cuts {
    sites: [Cut; 3],
    call: usize,
    caller_return: usize,
    child_return: usize,
}

fn cuts(program: &Program) -> Cuts {
    let code = super::decode_vmbc(&program.code);
    let child = program
        .function_regions
        .iter()
        .find(|region| region.prototype_id.is_some())
        .unwrap();
    let in_child = |ip| (child.start_ip as usize..child.end_ip as usize).contains(&ip);
    let allocation = super::import_index(program, NEW_TABLE_WITH_CALL_ROOTS);
    let schema = program.host_import_schemas()[allocation].as_ref().unwrap();
    let catalog = host_owner::running_call_gc_catalog().unwrap();
    let array = vm::HostTypeSchema::Array(Box::new(vm::HostTypeSchema::Unknown));
    assert_eq!(schema.name, NEW_TABLE_WITH_CALL_ROOTS);
    assert_eq!(schema.arity(), 1);
    assert_eq!(schema.params[0].name, "roots");
    assert_eq!(schema.params[0].passing, vm::HostParamPassing::Value);
    assert_eq!(schema.params[0].schema, array);
    assert_eq!(schema.return_type, array);
    assert_eq!(schema.fingerprint, catalog.fingerprint());
    let [first, third, second]: [Cut; 3] = code
        .windows(2)
        .filter_map(|pair| {
            let [(ip, op, args), (next, store, local)] = pair else {
                unreachable!()
            };
            if *op != OpCode::Call || super::call_import(args) != allocation {
                return None;
            }
            assert_eq!(args[2], 1);
            assert_eq!(*store, OpCode::Stloc);
            Some(Cut {
                ip: *ip,
                next: *next,
                depth: usize::from(in_child(*ip)),
                dest: usize::from(local[0]),
            })
        })
        .collect::<Vec<_>>()
        .try_into()
        .unwrap_or_else(|_| panic!("three private allocation hosts"));
    assert_eq!([first.depth, second.depth, third.depth], [0, 1, 0]);
    let [(call, _, args)] = code
        .iter()
        .filter(|(_, op, _)| *op == OpCode::CallValue)
        .collect::<Vec<_>>()[..]
    else {
        panic!("one CallValue")
    };
    assert_eq!(args[0], 4);
    let caller_return = call + 1 + OpCode::CallValue.operand_len();
    let [(child_return, _, _)] = code
        .iter()
        .filter(|(ip, op, _)| *op == OpCode::Ret && in_child(*ip))
        .collect::<Vec<_>>()[..]
    else {
        panic!("one child Ret")
    };
    assert!(first.next < *call && caller_return < third.ip && second.next < *child_return);
    Cuts {
        sites: [first, second, third],
        call: *call,
        caller_return,
        child_return: *child_return,
    }
}

fn bound(program: Program, mode: Collection) -> Vm {
    let mut vm = Vm::new_with_jit_config(
        program,
        JitConfig {
            enabled: false,
            ..JitConfig::default()
        },
    );
    let mut registry = vm::HostFunctionRegistry::empty();
    host_owner::register(&mut registry).unwrap();
    registry.bind_vm_cached(&mut vm).unwrap();
    if matches!(mode, Collection::Disabled) {
        host_owner::install(&mut vm, mode).unwrap();
    }
    vm.set_fuel_check_interval(1).unwrap();
    vm
}

fn pause(vm: &mut Vm, ip: usize, depth: usize) {
    let limit = 2 * vm.program().code.len();
    for _ in 0..limit {
        vm.set_fuel(1);
        assert_eq!(
            Collection::run_vm(vm, None).unwrap(),
            VmStatus::Yielded,
            "before {ip} at depth {depth}"
        );
        assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Fuel));
        if (vm.ip(), vm.call_depth()) == (ip, depth) {
            return;
        }
    }
    panic!("did not reach {ip} at depth {depth}");
}

fn halt(vm: &mut Vm, expected: f64) {
    vm.clear_fuel();
    assert_eq!(Collection::run_vm(vm, None).unwrap(), VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Float(expected)]);
}

#[derive(Debug, PartialEq, Eq)]
struct Sample {
    stats: heap::HeapStats,
    meter: heap::ScanMeter,
    resources: usize,
    committed: u64,
    scheduler: heap::SchedulerState,
}

fn sample(vm: &mut Vm) -> Sample {
    let host = vm.host_context();
    let owner = host.scope_state::<LuaHeap>().expect("production owner");
    Sample {
        stats: owner.stats(),
        meter: owner.scan_meter(),
        resources: host.resource_count(),
        committed: owner.safepoint_committed(),
        scheduler: owner.scheduler_state(),
    }
}

fn packet(vm: &Vm) -> Vec<Value> {
    let [Value::Array(packet)] = vm.stack() else {
        panic!("exactly one staged root packet: {:?}", vm.stack())
    };
    packet.to_vec()
}

fn output(vm: &Vm) -> Value {
    let [value @ Value::Array(_)] = vm.stack() else {
        panic!("exactly one table result: {:?}", vm.stack())
    };
    value.clone()
}

fn same_carrier(a: &Value, b: &Value) -> bool {
    matches!((a, b), (Value::Array(a), Value::Array(b)) if std::sync::Arc::ptr_eq(a, b))
}

fn checked(vm: &mut Vm, value: &Value) -> TableRef {
    let host = vm.host_context();
    let owner = host.scope_state::<LuaHeap>().unwrap();
    match owner.guest_class(value) {
        GuestClass::Table(table) => table,
        _ => panic!("expected original live issued carrier: {value:?}"),
    }
}

fn get(vm: &mut Vm, table: TableRef) -> Value {
    vm.host_context()
        .scope_state::<LuaHeap>()
        .unwrap()
        .number_value(table, 1.0)
        .unwrap()
}

fn token(vm: &mut Vm, table: TableRef) -> ResourceHandle {
    let host = vm.host_context();
    let raw = host
        .scope_state::<LuaHeap>()
        .unwrap()
        .published_token(table)
        .unwrap();
    let handle = ResourceHandle::from_raw(raw).unwrap();
    let payload = host
        .borrow_resource_with_key::<LuaTableResource>(handle, &LuaTableResource::key())
        .unwrap();
    assert_eq!(payload.get().table(), table);
    handle
}

fn retired(vm: &mut Vm, table: TableRef, token: ResourceHandle) {
    let host = vm.host_context();
    assert_ne!(
        host.scope_state::<LuaHeap>()
            .unwrap()
            .slot_generation(table.slot()),
        Some(table.generation())
    );
    assert!(
        host.borrow_resource_with_key::<LuaTableResource>(token, &LuaTableResource::key())
            .is_err()
    );
}

fn completed_site(vm: &mut Vm, site: usize, cut: Cut, roots: u64, live: u32) -> Value {
    let pre = sample(vm);
    pause(vm, cut.next, cut.depth);
    let post = sample(vm);
    assert_eq!(
        post.stats.collections,
        pre.stats.collections + 1,
        "A{site} collection meter"
    );
    assert_eq!(
        post.meter.mark_passes,
        pre.meter.mark_passes + 1,
        "A{site} mark meter"
    );
    assert_eq!(
        post.meter.ordinary_root_submissions,
        pre.meter.ordinary_root_submissions + 1,
        "A{site} root submissions"
    );
    assert_eq!(
        post.meter.parked_root_batch_accepts,
        pre.meter.parked_root_batch_accepts + roots,
        "A{site} root entries"
    );
    assert_eq!(
        post.meter.pending_finalizer_scan_slots,
        pre.meter.pending_finalizer_scan_slots
    );
    assert_eq!(post.committed, 0, "A{site} served the committed allocation");
    assert_eq!(
        (
            post.stats.live_nodes,
            post.stats.last_marked,
            post.resources
        ),
        (live, live, live as usize)
    );
    assert_eq!((post.stats.root_slots, post.stats.live_roots), (0, 0));
    assert!(
        heap::saved_tail_state(&mut vm.host_context())
            .unwrap()
            .is_none()
    );
    assert!(heap::saved_mark_query(&vm.host_context()).is_none());
    output(vm)
}

fn observe_three_cycles(program: Program) {
    let layout = cuts(&program);
    let [a1, a2, a3] = layout.sites;
    let mut vm = bound(program, Collection::Enabled);
    pause(&mut vm, a1.ip, 0);
    let [weak, keep, arg0]: [Value; 3] = packet(&vm).try_into().unwrap();
    let weak_table = checked(&mut vm, &weak);
    let keep_table = checked(&mut vm, &keep);
    let first = checked(&mut vm, &arg0);
    let first_token = token(&mut vm, first);
    assert_eq!(get(&mut vm, keep_table), Value::Float(17.0));
    assert_eq!(get(&mut vm, first), Value::Float(41.0));
    let orphan_value = get(&mut vm, weak_table);
    let orphan = checked(&mut vm, &orphan_value);
    let orphan_token = token(&mut vm, orphan);
    let arg1 = completed_site(&mut vm, 1, a1, 4, 5);
    let later = checked(&mut vm, &arg1);
    let later_token = token(&mut vm, later);
    assert_eq!(get(&mut vm, weak_table), Value::Null);
    retired(&mut vm, orphan, orphan_token);
    let snapshot = sample(&mut vm);
    assert_eq!(snapshot.meter.weak_values_cleared, 1);
    assert_eq!(snapshot.meter.token_closes, 1);
    let code = super::decode_vmbc(&vm.program().code);
    assert_eq!(
        code.iter()
            .filter(|(_, op, args)| *op == OpCode::Call
                && super::call_import(args) < vm.program().imports.len())
            .count(),
        26
    );

    pause(&mut vm, layout.call, 0);
    let [Value::Callable(_), sa, sb, sw, sk] = vm.stack() else {
        panic!("real callable and four physical arguments")
    };
    for (actual, expect) in [(sa, &arg0), (sb, &arg1), (sw, &weak), (sk, &keep)] {
        assert!(same_carrier(actual, expect));
    }
    assert!(same_carrier(&vm.locals()[a1.dest], &arg1));
    pause(&mut vm, a2.ip, 1);
    let frame = vm.execution_frames().pop().unwrap();
    assert_eq!(
        frame.continuation,
        vm::vm::VmFrameContinuation::ResumeBytecode {
            return_ip: layout.caller_return
        }
    );
    assert_eq!(frame.operand_stack_base, 0);
    let roots = packet(&vm);
    assert_eq!(roots.len(), 4);
    for (actual, expect) in roots.iter().zip([&weak, &keep, &arg0, &arg1]) {
        assert!(same_carrier(actual, expect));
        assert!(
            vm.locals()[frame.local_base..frame.local_base + frame.local_count]
                .iter()
                .any(|local| same_carrier(local, expect))
        );
    }
    let result = completed_site(&mut vm, 2, a2, 5, 6);
    let result_table = checked(&mut vm, &result);
    assert_eq!(token(&mut vm, first), first_token);
    assert_eq!(token(&mut vm, later), later_token);
    pause(&mut vm, layout.child_return, 1);
    assert!(same_carrier(&output(&vm), &result));
    assert_eq!(get(&mut vm, result_table), Value::Float(41.0));
    pause(&mut vm, layout.caller_return, 0);
    assert!(same_carrier(&output(&vm), &result));
    pause(&mut vm, a3.ip, 0);
    let roots = packet(&vm);
    assert_eq!(roots.len(), 3);
    for (actual, expect) in roots.iter().zip([&weak, &keep, &result]) {
        assert!(same_carrier(actual, expect));
    }
    let probe = completed_site(&mut vm, 3, a3, 4, 5);
    checked(&mut vm, &probe);
    assert_eq!(checked(&mut vm, &result), result_table);
    retired(&mut vm, first, first_token);
    retired(&mut vm, later, later_token);
    halt(&mut vm, 58.0);
}

fn compile() -> Program {
    super::compile_source(SOURCE)
}

#[test]
fn sealed_root_recipe_refuses_wrong_roles() {
    let catalog = super::catalog();
    super::plan::seal_source(SOURCE, &catalog)
        .expect("production running-call route must precede producer");
    for (site, marker) in ["{})", "local probe = {}", "local r = {}"]
        .into_iter()
        .enumerate()
    {
        let start = SOURCE.rfind(marker).unwrap() as u32;
        let expected = if site == 0 {
            start + 2
        } else {
            start + marker.len() as u32
        };
        for change in [0, 1, 2, 3] {
            let diagnostic = super::plan::running_call_gc::seal_with_forged_packet(
                SOURCE,
                &catalog,
                site,
                |packet| match change {
                    0 => {
                        packet.pop();
                    }
                    1 => packet.swap(0, 1),
                    2 => packet[0] = packet[1],
                    _ => {
                        packet.extend_from_slice(&packet.clone());
                    }
                },
            )
            .unwrap_err();
            assert_eq!(diagnostic.phase, super::Phase::Validate);
            assert_eq!(
                (diagnostic.span.start, diagnostic.span.end),
                (start, expected)
            );
        }
    }
    for (from, to, offending) in [
        ("build(first, {})", "build(keep, {})", "keep, {})"),
        ("rawlen(b)", "rawlen(a)", "a)"),
        ("return r\n", "return a\n", "a\n"),
        ("r[1] = a[1]", "r[1] = a[2]", "2] +"),
        ("result[1] + keep[1]", "result[1] + weak[1]", "weak[1] +"),
        ("rawlen(probe)", "rawlen(result)", "result)\n"),
    ] {
        let source = SOURCE.replace(from, to);
        let error = super::plan::seal_source(&source, &super::catalog()).unwrap_err();
        let start = source.rfind(offending).unwrap() as u32;
        let len = offending
            .bytes()
            .take_while(u8::is_ascii_alphanumeric)
            .count() as u32;
        assert_eq!(
            (error.phase, error.span.start, error.span.end),
            (super::Phase::Plan, start, start + len),
            "{error}"
        );
    }
    let renamed = SOURCE
        .replace("weak", "bag")
        .replace("first", "early")
        .replace("17", "123")
        .replace("41", "456");
    let mut vm = bound(super::compile_source(&renamed), Collection::Enabled);
    halt(&mut vm, 579.0);
}

#[derive(Clone, Copy, Debug)]
enum Omission {
    Arg0,
    A,
    B,
    Keep,
    Result,
    Newborn,
}

impl Omission {
    const ALL: [Self; 6] = [
        Self::Arg0,
        Self::A,
        Self::B,
        Self::Keep,
        Self::Result,
        Self::Newborn,
    ];
}

fn observe_omission(program: Program, omission: Omission) {
    let layout = cuts(&program);
    let [a1, a2, a3] = layout.sites;
    let (site, cut, column, later_allocation, import, refusal) = match omission {
        Omission::Arg0 => (
            0,
            a1,
            Some(2),
            Some(a2),
            NEW_TABLE_WITH_CALL_ROOTS,
            "allocation safepoint requires a live issued table root",
        ),
        Omission::A => (
            1,
            a2,
            Some(2),
            None,
            "lua_internal::read_number",
            "numeric read owner is not a live Lua table",
        ),
        Omission::B => (
            1,
            a2,
            Some(3),
            None,
            "lua_internal::raw_len",
            "rawlen operand is not a live Lua table",
        ),
        Omission::Keep => (
            1,
            a2,
            Some(1),
            Some(a3),
            NEW_TABLE_WITH_CALL_ROOTS,
            "allocation safepoint requires a live issued table root",
        ),
        Omission::Result => (
            2,
            a3,
            Some(2),
            None,
            "lua_internal::read_number",
            "numeric read owner is not a live Lua table",
        ),
        Omission::Newborn => (
            1,
            a2,
            None,
            None,
            "lua_internal::set_edge",
            "edge source is not a live Lua table",
        ),
    };
    let mut vm = bound(program, Collection::Enabled);
    pause(&mut vm, cut.ip, cut.depth);
    let roots = packet(&vm);
    assert_eq!(
        roots.len(),
        [3, 4, 3][site],
        "{omission:?}: original packet width"
    );
    let control = checked(&mut vm, &roots[0]);
    let control_token = token(&mut vm, control);
    let original = column.map(|index| {
        let table = checked(&mut vm, &roots[index]);
        assert_ne!(table, control);
        (table, token(&mut vm, table))
    });
    let before = sample(&mut vm);
    assert_eq!(before.stats.collections, site as u32);
    assert_eq!(before.committed, 0);
    assert!(
        heap::saved_tail_state(&mut vm.host_context())
            .unwrap()
            .is_none()
    );
    assert!(heap::saved_mark_query(&vm.host_context()).is_none());
    vm.host_context()
        .scope_state_or_insert_with(|| {
            heap::CallRootOmission::from(original.map(|(table, _)| table))
        })
        .unwrap();

    pause(&mut vm, cut.next, cut.depth);
    let after = sample(&mut vm);
    assert_eq!(
        after.stats.collections,
        before.stats.collections + 1,
        "{omission:?}: completed collection"
    );
    assert_eq!(after.meter.mark_passes, before.meter.mark_passes + 1);
    assert_eq!(
        after.meter.ordinary_root_submissions,
        before.meter.ordinary_root_submissions + 1
    );
    let (table, handle) = vm
        .host_context()
        .scope_state::<heap::CallRootOmission>()
        .unwrap()
        .as_ref()
        .unwrap();
    if let Some(original) = original {
        assert_eq!((table, handle), original);
    }
    let carrier = column.map_or_else(|| output(&vm), |index| roots[index].clone());
    {
        let host = vm.host_context();
        let owner = host.scope_state::<LuaHeap>().unwrap();
        assert_ne!(
            owner.slot_generation(table.slot()),
            Some(table.generation()),
            "{omission:?}: omitted generation should be reclaimed"
        );
        assert!(
            !matches!(owner.guest_class(&carrier), GuestClass::Table(_)),
            "{omission:?}: stale carrier"
        );
        let Err(error) =
            host.borrow_resource_with_key::<LuaTableResource>(handle, &LuaTableResource::key())
        else {
            panic!("{omission:?}: original typed token still open");
        };
        assert!(
            matches!(error.kind(), vm::HostContextErrorKind::Resource(error) if error.code() == vm::resource::ResourceErrorCode::ResourceAlreadyClosed),
            "{omission:?}: {error}"
        );
    }
    assert_eq!(checked(&mut vm, &roots[0]), control);
    assert_eq!(token(&mut vm, control), control_token);
    assert_eq!(get(&mut vm, control), Value::Null);
    assert_eq!(
        after.meter.parked_root_batch_accepts,
        before.meter.parked_root_batch_accepts + roots.len() as u64
    );
    let live = [4, 5, 4][site];
    assert_eq!(
        (
            after.stats.live_nodes,
            after.stats.last_marked,
            after.resources
        ),
        (live, live, live as usize)
    );
    assert_eq!(
        (
            after.stats.root_slots,
            after.stats.live_roots,
            after.committed
        ),
        (0, 0, 0)
    );

    // The first access to arg0/keep is validation at the *next* allocation;
    // it must reject the stale entry before committing another allocation.
    let staged = if let Some(next) = later_allocation {
        pause(&mut vm, next.ip, next.depth);
        packet(&vm).iter().any(|arg| same_carrier(arg, &carrier))
    } else {
        let import_index = super::import_index(vm.program(), import);
        let (ip, _, operands) = super::decode_vmbc(&vm.program().code)
            .into_iter()
            .find(|(ip, op, args)| {
                *ip >= cut.next && *op == OpCode::Call && super::call_import(args) == import_index
            })
            .expect("decoded access to the omitted table");
        pause(&mut vm, ip, cut.depth);
        let argc = usize::from(operands[2]);
        let schema = vm.program().host_import_schemas()[import_index]
            .as_ref()
            .expect("typed host import schema");
        assert_eq!(argc, schema.arity(), "{omission:?}: {import} arity");
        // Nested calls can have pending outer-call operands below their arguments.
        let stack = vm.stack();
        let arg_start = stack
            .len()
            .checked_sub(argc)
            .expect("current host arguments staged on the stack");
        let owner = stack[arg_start..]
            .first()
            .expect("current host owner argument");
        same_carrier(owner, &carrier)
    };
    assert!(staged, "{omission:?}: original carrier staged at {import}");
    let pre_access = sample(&mut vm);
    vm.clear_fuel();
    let error = Collection::run_vm(&mut vm, None)
        .expect_err("later typed access must reject the stale carrier");
    assert!(
        matches!(&error, vm::VmError::HostError(message) if message == refusal),
        "{omission:?}: unexpected error from {import}: {error}"
    );
    assert_eq!(
        sample(&mut vm),
        pre_access,
        "{omission:?}: rejected access must not change the heap"
    );
    println!(
        "{omission:?} at A{}: collection +1, original generation and typed token retired, live control retained; {import}: {error}",
        site + 1
    );
}

#[test]
fn omissions_reclaim_original_live_tables() {
    let program = compile();
    observe_three_cycles(program.clone());
    for omission in Omission::ALL {
        observe_omission(program.clone(), omission);
    }
    observe_three_cycles(program);
}

#[test]
fn paused_mark_and_tail_share_one_bounded_allowance() {
    let low = SOURCE.replace("'setstepmul', 200", "'setstepmul', 3");
    let program = super::compile_source(&low);
    let [a1, a2, a3] = cuts(&program).sites;
    let mut vm = bound(program, Collection::Enabled);
    pause(&mut vm, a1.ip, 0);
    let pre = sample(&mut vm);
    pause(&mut vm, a1.next, 0);
    let after = sample(&mut vm);
    assert_eq!(after.stats.collections, 0);
    assert_eq!(after.committed, pre.committed + 1);
    assert!(heap::saved_mark_query(&vm.host_context()).is_some());
    assert!(after.meter.node_slot_visits - pre.meter.node_slot_visits <= 30);
    pause(&mut vm, a2.ip, 1);
    let pre = sample(&mut vm);
    pause(&mut vm, a2.next, 1);
    let after = sample(&mut vm);
    assert_eq!(after.stats.collections, 0);
    assert_eq!(after.committed, pre.committed + 1);
    assert!(after.meter.node_slot_visits - pre.meter.node_slot_visits <= 30);
    assert!(after.meter.ordinary_root_submissions - pre.meter.ordinary_root_submissions <= 1);
    pause(&mut vm, a3.next, 0);
    assert_eq!(sample(&mut vm).stats.live_roots, 0);
    halt(&mut vm, 59.0);

    for stop_child in [false, true] {
        old_tail_is_only_resumed(stop_child);
    }
    for physical in [31, 32, 33] {
        bounded_physical_gate(physical);
    }
    for physical in [31, 32] {
        bounded_saved_tail_gate(physical);
    }
    for occupied in [32, 33] {
        bounded_edge_gate(occupied);
    }
    for stepmul in ["0", "2147483647"] {
        let source = SOURCE.replace("'setstepmul', 200", &format!("'setstepmul', {stepmul}"));
        observe_three_cycles(super::compile_source(&source));
    }
}

// Rebind only A1 in this independent projection to the original exact
// safepoint host. Roundtrip to force fresh decoded instruction metadata.
fn project_old_a1(mut program: Program, a1: Cut) -> Program {
    let catalog = host_owner::allocation_safepoint_catalog().unwrap();
    let old = host_owner::NEW_TABLE_AT_SAFEPOINT;
    let function = catalog.function(old).unwrap();
    let existing = super::import_index(&program, NEW_TABLE_WITH_CALL_ROOTS);
    let mut import = program.imports[existing].clone();
    import.name = old.into();
    let index = u16::try_from(program.imports.len()).unwrap();
    program.imports.push(import);
    program.code[a1.ip + 1..a1.ip + 3].copy_from_slice(&index.to_le_bytes());
    let mut schemas = program
        .host_import_schemas()
        .iter()
        .cloned()
        .map(Option::unwrap)
        .collect::<Vec<_>>();
    schemas.push(vm::HostImportSchema::from_function(&catalog, function));
    let frozen =
        vm::vmbc::encode_program(&program.with_host_import_schemas(schemas).unwrap()).unwrap();
    vm::vmbc::decode_program(&frozen).unwrap()
}

fn old_tail_is_only_resumed(stop_child: bool) {
    let source = if stop_child {
        SOURCE.replacen("collectgarbage('restart', 0)", "collectgarbage('stop')", 1)
    } else {
        SOURCE.to_string()
    };
    let program = super::compile_source(&source);
    let [a1, a2, a3] = cuts(&program).sites;
    let mut vm = bound(project_old_a1(program, a1), Collection::Enabled);
    pause(&mut vm, a1.ip, 0);
    let roots = packet(&vm);
    let weak = checked(&mut vm, &roots[0]);
    let value = get(&mut vm, weak);
    let orphan = checked(&mut vm, &value);
    let orphan_token = token(&mut vm, orphan);
    pause(&mut vm, a1.next, 0);
    let tail = heap::saved_tail_state(&mut vm.host_context())
        .unwrap()
        .expect("legacy publication parks dead suffix");
    assert!(tail.dead_len > 0);
    assert_eq!(get(&mut vm, weak), Value::Null);
    assert_eq!(sample(&mut vm).stats.collections, 0);
    pause(&mut vm, a2.ip, 1);
    let before = sample(&mut vm);
    pause(&mut vm, a2.next, 1);
    let after = sample(&mut vm);
    let result = output(&vm);
    let result_table = checked(&mut vm, &result);
    assert!(!heap::table_marked(&vm.host_context(), result_table));
    assert_eq!(
        after.meter.ordinary_root_submissions,
        before.meter.ordinary_root_submissions
    );
    assert_eq!(after.meter.mark_passes, before.meter.mark_passes);
    if stop_child {
        assert_eq!(
            heap::saved_tail_state(&mut vm.host_context()).unwrap(),
            Some(tail)
        );
        assert_eq!(after.stats.collections, 0);
        pause(&mut vm, a3.ip, 0);
        assert_eq!(get(&mut vm, result_table), Value::Float(41.0));
        let before = sample(&mut vm);
        pause(&mut vm, a3.next, 0);
        let after = sample(&mut vm);
        assert_eq!(after.stats.collections, 1);
        assert_eq!(
            after.meter.ordinary_root_submissions,
            before.meter.ordinary_root_submissions
        );
        assert_eq!(after.meter.mark_passes, before.meter.mark_passes);
    } else {
        assert_eq!(after.stats.collections, 1);
    }
    assert!(
        heap::saved_tail_state(&mut vm.host_context())
            .unwrap()
            .is_none()
    );
    retired(&mut vm, orphan, orphan_token);
    halt(&mut vm, 58.0);
}

fn bounded_physical_gate(after_slots: u32) {
    let program = compile();
    let [a1, ..] = cuts(&program).sites;
    let mut vm = bound(program, Collection::Enabled);
    pause(&mut vm, a1.ip, 0);
    let before = sample(&mut vm).stats.node_slots;
    for _ in before + 1..after_slots {
        heap::publish_guest(&mut vm.host_context()).unwrap();
    }
    pause(&mut vm, a1.next, 0);
    let got = sample(&mut vm);
    assert_eq!(got.stats.node_slots, after_slots);
    assert_eq!(got.stats.collections, u32::from(after_slots <= 32));
    if after_slots == 33 {
        assert_eq!(got.meter.node_slot_visits, 0);
    }
}

fn bounded_saved_tail_gate(slots: u32) {
    let program = compile();
    let [a1, a2, _] = cuts(&program).sites;
    let mut vm = bound(project_old_a1(program, a1), Collection::Enabled);
    pause(&mut vm, a1.ip, 0);
    let initial = sample(&mut vm).stats.node_slots;
    for _ in initial + 1..slots {
        heap::publish_guest(&mut vm.host_context()).unwrap();
    }
    pause(&mut vm, a2.ip, 1);
    let before = sample(&mut vm);
    assert_eq!(before.stats.node_slots, slots);
    let tail = heap::saved_tail_state(&mut vm.host_context())
        .unwrap()
        .unwrap();
    if slots == 31 {
        pause(&mut vm, a2.next, 1);
        assert_eq!(sample(&mut vm).stats.node_slots, 32);
        assert_eq!(sample(&mut vm).stats.collections, 1);
    } else {
        vm.clear_fuel();
        let error = Collection::run_vm(&mut vm, None).unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&heap::HeapError::SweepPending.to_string()),
            "{error}"
        );
        assert_eq!(sample(&mut vm), before);
        assert_eq!(
            heap::saved_tail_state(&mut vm.host_context()).unwrap(),
            Some(tail)
        );
    }
}

fn bounded_edge_gate(occupied: u32) {
    let program = compile();
    let [a1, ..] = cuts(&program).sites;
    let mut vm = bound(program, Collection::Enabled);
    pause(&mut vm, a1.ip, 0);
    let roots = packet(&vm);
    let keep = checked(&mut vm, &roots[1]);
    let initial = sample(&mut vm).stats.edge_slots;
    for j in initial..occupied {
        heap::with_heap(&mut vm.host_context(), |heap| {
            heap.set_number_scalar(keep, f64::from(j) + 2.0, Value::Float(0.0))
        })
        .unwrap();
    }
    assert_eq!(sample(&mut vm).stats.edge_slots, occupied);
    pause(&mut vm, a1.next, 0);
    assert_eq!(sample(&mut vm).stats.collections, u32::from(occupied <= 32));
}

#[test]
fn stopping_and_not_due_do_not_run_the_collector() {
    let stopped = SOURCE.replace("collectgarbage('restart', 0)", "collectgarbage('stop')");
    for (source, mode) in [
        (stopped.as_str(), Collection::Enabled),
        (SOURCE, Collection::Disabled),
    ] {
        let mut vm = bound(super::compile_source(source), mode);
        halt(&mut vm, 59.0);
        let observed = sample(&mut vm);
        assert_eq!(
            (
                observed.stats.collections,
                observed.stats.live_nodes,
                observed.resources
            ),
            (0, 8, 8)
        );
        assert_eq!(
            observed.committed,
            if matches!(mode, Collection::Enabled) {
                3
            } else {
                0
            }
        );
        assert_eq!(observed.meter, heap::ScanMeter::default());
    }
    for bracket in [false, true] {
        let program = compile();
        let [a1, ..] = cuts(&program).sites;
        let mut vm = bound(program, Collection::Enabled);
        pause(&mut vm, a1.ip, 0);
        let mut host = vm.host_context();
        if bracket {
            heap::scheduler_enter_finalizer(&mut host).unwrap();
        } else {
            heap::with_heap(&mut host, |heap| {
                heap.scheduler_set_pause(1000);
                heap.scheduler_restart(-1);
                Ok(())
            })
            .unwrap();
        }
        let before = sample(&mut vm);
        pause(&mut vm, a1.next, 0);
        let after = sample(&mut vm);
        assert_eq!(before.meter, after.meter);
        assert_eq!(before.committed + 1, after.committed);
        assert_eq!(before.resources + 1, after.resources);
    }
}

#[test]
fn fuel_and_epoch_preserve_pending_call_roots() {
    let program = compile();
    let [a1, a2, a3] = cuts(&program).sites;
    let mut vm = bound(program.clone(), Collection::Enabled);
    pause(&mut vm, a1.ip, 0);
    assert_eq!(packet(&vm).len(), 3);
    pause(&mut vm, a2.ip, 1);
    let before = sample(&mut vm);
    let roots = packet(&vm);
    let frames = vm.execution_frames();
    let locals = vm.locals().to_vec();
    vm.clear_fuel();
    vm.set_epoch_check_interval(1).unwrap();
    vm.set_epoch_deadline(0).unwrap();
    assert_eq!(
        Collection::run_vm(&mut vm, None).unwrap(),
        VmStatus::Yielded
    );
    assert_eq!(vm.last_yield_reason(), Some(VmYieldReason::Epoch));
    assert_eq!(vm.ip(), a2.ip);
    assert_eq!(vm.execution_frames(), frames);
    assert_eq!(vm.locals(), locals);
    assert!(
        roots
            .iter()
            .zip(packet(&vm))
            .all(|(a, b)| same_carrier(a, &b))
    );
    assert_eq!(sample(&mut vm), before);
    vm.clear_epoch_deadline();
    pause(&mut vm, a3.ip, 0);
    vm.clear_fuel();
    assert_eq!(
        Collection::run_vm(&mut vm, Some(&mut Debugger::new())).unwrap(),
        VmStatus::Halted
    );
    assert_eq!(vm.stack(), &[Value::Float(58.0)]);
    let mut uninterrupted = bound(program, Collection::Enabled);
    halt(&mut uninterrupted, 58.0);
    assert_eq!(sample(&mut vm), sample(&mut uninterrupted));
}

struct QuotaFill;
impl vm::resource::HostResource for QuotaFill {}

fn failed_quota(program: Program) -> Vm {
    let [_, a2, _] = cuts(&program).sites;
    let mut vm = bound(program, Collection::Enabled);
    pause(&mut vm, a2.ip, 1);
    let (frame, occupancy) = (vm.execution_frames(), sample(&mut vm));
    let dest = frame[0].local_base + a2.dest;
    let old = vm.locals()[dest].clone();
    let quota = vm::resource::handle::DEFAULT_MAX_RESOURCES;
    for _ in occupancy.resources..quota {
        vm.host_context().push_resource(QuotaFill).unwrap();
    }
    vm.clear_fuel();
    let error = Collection::run_vm(&mut vm, None).unwrap_err();
    assert!(
        error.to_string().contains("resource_limit_exceeded"),
        "{error}"
    );
    let after = sample(&mut vm);
    assert_eq!(
        after.stats.live_nodes, occupancy.stats.live_nodes,
        "A2 allocation rollback occupancy"
    );
    assert_eq!(after.stats.live_edges, occupancy.stats.live_edges);
    assert_eq!(
        (after.stats.root_slots, after.stats.live_roots),
        (0, 0),
        "A2 error root baseline"
    );
    assert_eq!(after.resources, quota);
    assert_eq!(after.committed, occupancy.committed);
    assert_eq!(after.scheduler, occupancy.scheduler);
    assert_eq!(after.meter, occupancy.meter);
    assert_eq!(vm.execution_frames(), frame);
    assert_eq!(vm.locals()[dest], old);
    vm
}

#[test]
fn allocation_failure_rolls_back_and_error_leaves_no_roots() {
    failed_quota(compile());
    let program = compile();
    let [a1, ..] = cuts(&program).sites;
    let mut vm = bound(program, Collection::Enabled);
    pause(&mut vm, a1.ip, 0);
    let roots = packet(&vm);
    let weak = checked(&mut vm, &roots[0]);
    let carrier = get(&mut vm, weak);
    let orphan = checked(&mut vm, &carrier);
    let foreign = vm.host_context().push_resource(QuotaFill).unwrap().handle();
    heap::with_heap(&mut vm.host_context(), |heap| {
        heap.unbind_token(orphan)?;
        heap.bind_token(orphan, foreign.raw())
    })
    .unwrap();
    let before = sample(&mut vm);
    let dest = vm.locals()[a1.dest].clone();
    vm.clear_fuel();
    let error = Collection::run_vm(&mut vm, Some(&mut Debugger::new())).unwrap_err();
    assert!(
        error.to_string().contains("resource_type_mismatch"),
        "{error}"
    );
    let after = sample(&mut vm);
    assert_eq!(
        (after.stats.root_slots, after.stats.live_roots),
        (0, 0),
        "A1 error root baseline"
    );
    assert_eq!(after.stats.live_nodes, before.stats.live_nodes + 1);
    assert_eq!(after.committed, before.committed + 1);
    assert_eq!(after.stats.collections, before.stats.collections);
    assert_eq!(
        after.meter.weak_values_cleared,
        before.meter.weak_values_cleared
    );
    // The scan meter counts the attempted close; neither token is retired.
    assert_eq!(after.meter.token_closes, before.meter.token_closes + 1);
    assert_eq!(after.resources, before.resources + 1);
    assert!(same_carrier(&get(&mut vm, weak), &carrier));
    assert_eq!(vm.locals()[a1.dest], dest);
}

#[test]
fn reset_and_separate_scope_reject_old_carriers() {
    let program = compile();
    let [a1, ..] = cuts(&program).sites;
    let mut first = bound(program.clone(), Collection::Enabled);
    pause(&mut first, a1.ip, 0);
    let original = packet(&first)[0].clone();
    let old_table = checked(&mut first, &original);
    let old_token = token(&mut first, old_table);
    halt(&mut first, 58.0);
    let mut second = bound(program.clone(), Collection::Enabled);
    pause(&mut second, a1.ip, 0);
    let local = packet(&second)[0].clone();
    assert_ne!(checked(&mut second, &local).domain(), old_table.domain());
    let before = sample(&mut second);
    for invalid in [
        Value::array(vec![original.clone()]),
        Value::array(vec![local.clone(), local.clone()]),
        Value::array(vec![Value::array(vec![])]),
        Value::array(vec![Value::Float(1.0)]),
    ] {
        assert!(
            host_owner::allocation_safepoint_roots(&mut second.host_context(), &invalid).is_err()
        );
    }
    assert_eq!(sample(&mut second), before);
    halt(&mut second, 58.0);
    first.reset_for_reuse().unwrap();
    assert!(
        first
            .host_context()
            .borrow_resource_with_key::<LuaTableResource>(old_token, &LuaTableResource::key())
            .is_err()
    );
    pause(&mut first, a1.ip, 0);
    assert!(
        host_owner::allocation_safepoint_roots(
            &mut first.host_context(),
            &Value::array(vec![original])
        )
        .is_err()
    );
    halt(&mut first, 58.0);
    assert_eq!(sample(&mut first), sample(&mut second));

    let mut errored = failed_quota(program);
    errored.reset_for_reuse().unwrap();
    assert_eq!(errored.host_context().resource_count(), 0);
    halt(&mut errored, 58.0);
    assert_eq!(sample(&mut errored), sample(&mut second));
}
