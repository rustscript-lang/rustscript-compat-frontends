use std::{path::Path, process::Command};

use pd_vm_compat_frontends::{LuaCollection, strict_lua_compile_options};
use vm::{
    Debugger, JitConfig, OpCode, Program, ResourceHandle, Value, Vm, VmStatus, VmYieldReason,
};

use crate::heap::{self, GuestClass, LuaHeap, LuaTableResource, TableRef};
use crate::host_owner::{self, Collection, NEW_TABLE_WITH_CALL_ROOTS};

const FIXTURE: &str = "tests/fixtures/luajit/parallel-assignment-allocation-gc.lua";
const SOURCE: &str = include_str!("../fixtures/luajit/parallel-assignment-allocation-gc.lua");

fn source_program() -> Program {
    compile_file(&Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE))
}

fn compile_file(path: &Path) -> Program {
    vm::compile_source_file_with_options(path, strict_lua_compile_options().unwrap())
        .expect("strict source API admits the assignment fixture")
        .program
}

#[test]
fn file_cli_and_source_api_write_original_and_retire() {
    let cli = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE))
        .output()
        .expect("launch the production CLI");
    assert!(
        cli.status.success(),
        "CLI {:?}: {}",
        cli.status.code(),
        String::from_utf8_lossy(&cli.stderr)
    );
    assert!(cli.stderr.is_empty());
    assert_eq!(cli.stdout, b"vm halted\nstack: [Float(23.0)]\n");
    let program = source_program();
    static_source_certificate(&program);
    let mut vm = super::bind_program(program.clone(), LuaCollection::Enabled);
    assert_eq!(
        LuaCollection::run_vm(&mut vm, None).unwrap(),
        VmStatus::Halted
    );
    assert_eq!(vm.stack(), &[Value::Float(23.0)]);
    observe(program, Mode::Enabled, Pause::Fuel);
}

fn static_source_certificate(program: &Program) {
    let artifact = vm::vmbc::encode_program(program).unwrap();
    let decoded = vm::vmbc::decode_program(&artifact).unwrap();
    assert_eq!(program.imports, decoded.imports);
    assert_eq!(program.host_import_schemas(), decoded.host_import_schemas());
    assert_eq!(program.code, decoded.code);
    let _ = layout(&decoded);
    println!(
        "decoded ordered imports: {:#?}",
        decoded.host_import_schemas()
    );
    if let Some(path) = std::env::var_os("LUA_ASSIGNMENT_EVIDENCE_SOURCE") {
        use std::io::Write;
        let path = Path::new(&path);
        assert!(path.is_absolute());
        assert_eq!(std::fs::read(path).unwrap(), SOURCE.as_bytes());
        let frozen = compile_file(path);
        let bytes = vm::vmbc::encode_program(&frozen).unwrap();
        let frozen_decoded = vm::vmbc::decode_program(&bytes).unwrap();
        assert_eq!(
            frozen_decoded.host_import_schemas(),
            decoded.host_import_schemas()
        );
        assert_eq!(frozen_decoded.code, decoded.code);
        let _ = layout(&frozen_decoded);
        println!(
            "frozen ordinary source: {path:?}; decoded instructions: {:#?}",
            super::decode_vmbc(&frozen_decoded.code)
        );
        let tmp = std::env::temp_dir();
        assert!(tmp.is_absolute());
        std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(tmp.join("source-exact-decoded.vmbc"))
            .unwrap()
            .write_all(&bytes)
            .unwrap();
    }
}

#[derive(Clone, Copy, Debug)]
struct HostSite {
    ip: usize,
    next: usize,
    argc: usize,
}

struct Layout {
    a: HostSite,
    b: HostSite,
    meta: HostSite,
    marker: HostSite,
    left: HostSite,
    call: usize,
    entry: usize,
    ret: usize,
    right: usize,
    right_slot: usize,
    params: [u16; 4],
    prototype: u32,
}

fn layout(program: &Program) -> Layout {
    let code = super::decode_vmbc(&program.code);
    assert_eq!(program.function_regions.len(), 2);
    let child = program
        .function_regions
        .iter()
        .find(|r| r.prototype_id.is_some())
        .unwrap();
    let prototype = child.prototype_id.unwrap();
    let proto = &program.callable_prototypes[prototype as usize];
    assert_eq!(proto.arity, 4);
    assert!(proto.capture_slots.is_empty() && proto.capture_source_slots.is_empty());
    let params: [u16; 4] = proto.parameter_slots.clone().try_into().unwrap();
    assert_eq!(
        params
            .into_iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        4
    );
    let entry = child.start_ip as usize;
    let inside = |ip| (entry..child.end_ip as usize).contains(&ip);
    let host_sites = |name| {
        let id = super::import_index(program, name);
        let schema = program.host_import_schemas()[id].as_ref().unwrap();
        code.windows(2)
            .filter_map(|pair| {
                let [(ip, op, args), (next, ..)] = pair else {
                    unreachable!()
                };
                if *op != OpCode::Call || super::call_import(args) != id {
                    return None;
                }
                let argc = usize::from(args[2]);
                assert_eq!(argc, schema.arity());
                Some(HostSite {
                    ip: *ip,
                    next: *next,
                    argc,
                })
            })
            .collect::<Vec<_>>()
    };
    let [b, a]: [HostSite; 2] = host_sites(NEW_TABLE_WITH_CALL_ROOTS).try_into().unwrap();
    assert!(inside(a.ip) && !inside(b.ip));
    assert_eq!([a.argc, b.argc], [1, 1]);
    let allocation = super::import_index(program, NEW_TABLE_WITH_CALL_ROOTS);
    let schema = program.host_import_schemas()[allocation].as_ref().unwrap();
    let array = vm::HostTypeSchema::Array(Box::new(vm::HostTypeSchema::Unknown));
    assert_eq!(schema.params[0].name, "roots");
    assert_eq!(schema.params[0].passing, vm::HostParamPassing::Value);
    assert_eq!(schema.params[0].schema, array);
    assert_eq!(schema.return_type, array);
    assert_eq!(
        schema.fingerprint,
        host_owner::running_call_gc_catalog().unwrap().fingerprint()
    );
    let [meta]: [HostSite; 1] = host_sites("lua_internal::set_metatable")
        .try_into()
        .unwrap();
    let [(call, OpCode::CallValue, args)] = code
        .iter()
        .filter(|(_, op, _)| matches!(op, OpCode::CallValue | OpCode::CallScript))
        .collect::<Vec<_>>()[..]
    else {
        panic!("one lexical call")
    };
    assert_eq!(args.as_slice(), &[4]);
    assert!(!inside(*call));
    let call_index = code.iter().position(|(ip, ..)| ip == call).unwrap();
    let saved_slots = code[call_index - 3..call_index]
        .iter()
        .map(|(_, op, args)| {
            assert_eq!(*op, OpCode::Ldloc);
            args[0]
        })
        .collect::<Vec<_>>();
    let right = *call + 1 + OpCode::CallValue.operand_len();
    let (_, store, dest) = code.iter().find(|(ip, _, _)| *ip == right).unwrap();
    assert_eq!(*store, OpCode::Stloc);
    let right_slot = usize::from(dest[0]);
    let [(ret, _, _)] = code
        .iter()
        .filter(|(ip, op, _)| inside(*ip) && *op == OpCode::Ret)
        .collect::<Vec<_>>()[..]
    else {
        panic!("one child return")
    };
    let edges = host_sites("lua_internal::set_edge");
    assert_eq!(edges.len(), 6);
    let [left] = edges
        .iter()
        .copied()
        .filter(|s| (right..b.ip).contains(&s.ip))
        .collect::<Vec<_>>()[..]
    else {
        panic!("one assignment write after local commit")
    };
    let [marker] = edges
        .iter()
        .copied()
        .filter(|s| inside(s.ip))
        .collect::<Vec<_>>()[..]
    else {
        panic!("one child marker write")
    };
    assert!(a.ip < marker.ip && marker.ip < *ret && meta.ip < *call);
    assert_eq!([left.argc, marker.argc], [3, 3]);
    let (_, op, loc) = code.iter().find(|(ip, ..)| *ip == left.next).unwrap();
    assert_eq!(*op, OpCode::Stloc);
    assert_ne!(usize::from(loc[0]), right_slot);
    assert!(
        code.iter()
            .filter(|(ip, ..)| (left.next..entry).contains(ip))
            .all(|(_, op, args)| { *op != OpCode::Ldloc || !saved_slots.contains(&args[0]) })
    );
    Layout {
        a,
        b,
        meta,
        marker,
        left,
        call: *call,
        entry,
        ret: *ret,
        right,
        right_slot,
        params,
        prototype,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Enabled,
    Disabled,
    Stopped,
}

#[derive(Clone, Copy)]
enum Pause {
    Fuel,
    EpochWithDebugger,
}

struct Run {
    vm: Vm,
    debugger: Option<Debugger>,
    pause: Pause,
    visits: Vec<(usize, usize)>,
}

impl Run {
    fn new(program: Program, mode: Mode, pause: Pause) -> Self {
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
        if mode == Mode::Disabled {
            host_owner::install(&mut vm, Collection::Disabled).unwrap();
        }
        vm.set_fuel_check_interval(1).unwrap();
        let debugger = matches!(pause, Pause::EpochWithDebugger).then(Debugger::new);
        Self {
            vm,
            debugger,
            pause,
            visits: Vec::new(),
        }
    }

    fn run(&mut self) -> Result<VmStatus, vm::VmError> {
        Collection::run_vm(&mut self.vm, None)
    }

    fn at(&mut self, ip: usize, depth: usize) {
        for _ in 0..2 * self.vm.program().code.len() {
            self.vm.set_fuel(1);
            assert_eq!(
                self.run().unwrap(),
                VmStatus::Yielded,
                "before {ip} at depth {depth}"
            );
            assert_eq!(self.vm.last_yield_reason(), Some(VmYieldReason::Fuel));
            let current = (self.vm.ip(), self.vm.call_depth());
            if self.visits.last() != Some(&current) {
                self.visits.push(current);
            }
            if current == (ip, depth) {
                return;
            }
        }
        panic!("did not reach {ip} at depth {depth}");
    }

    fn epoch(&mut self) {
        if !matches!(self.pause, Pause::EpochWithDebugger) {
            return;
        }
        let ip = self.vm.ip();
        let before = sample(&mut self.vm);
        let frames = self.vm.execution_frames();
        let stack = self.vm.stack().to_vec();
        let locals = self.vm.locals().to_vec();
        self.vm.clear_fuel();
        self.vm.set_epoch_check_interval(1).unwrap();
        self.vm.set_epoch_deadline(0).unwrap();
        assert_eq!(self.run().unwrap(), VmStatus::Yielded);
        assert_eq!(self.vm.last_yield_reason(), Some(VmYieldReason::Epoch));
        assert_eq!(self.vm.ip(), ip);
        assert_eq!(self.vm.execution_frames(), frames);
        let unchanged = |original: &[Value], actual: &[Value]| {
            assert_eq!(original, actual);
            assert!(
                original
                    .iter()
                    .zip(actual)
                    .all(|(a, b)| !matches!(a, Value::Array(_)) || same(a, b))
            );
        };
        unchanged(&stack, self.vm.stack());
        unchanged(&locals, self.vm.locals());
        assert_eq!(sample(&mut self.vm), before);
        self.vm
            .set_epoch_deadline(2 * self.vm.program().code.len() as u64)
            .unwrap();
    }

    fn halt(&mut self, expected: f64) {
        self.vm.clear_fuel();
        self.vm.clear_epoch_deadline();
        // Debugger::new() enters an interactive prompt on a budget yield;
        // resume the already inspected VM through its non-yielding suffix.
        assert_eq!(
            Collection::run_vm(&mut self.vm, self.debugger.as_mut()).unwrap(),
            VmStatus::Halted
        );
        assert_eq!(self.vm.stack(), &[Value::Float(expected)]);
    }
}

fn same(a: &Value, b: &Value) -> bool {
    matches!((a, b), (Value::Array(a), Value::Array(b)) if std::sync::Arc::ptr_eq(a, b))
}

fn args(vm: &Vm, site: HostSite) -> &[Value] {
    assert_eq!(vm.ip(), site.ip);
    let stack = vm.stack();
    &stack[stack
        .len()
        .checked_sub(site.argc)
        .expect("current encoded host arguments")..]
}

fn packet(vm: &Vm, site: HostSite) -> Vec<Value> {
    let [Value::Array(values)] = args(vm, site) else {
        panic!("one array packet")
    };
    values.to_vec()
}

fn output(vm: &Vm) -> Value {
    let [value @ Value::Array(_)] = vm.stack() else {
        panic!("one returned table carrier")
    };
    value.clone()
}

#[derive(Debug, PartialEq, Eq)]
struct Sample {
    stats: heap::HeapStats,
    meter: heap::ScanMeter,
    resources: usize,
    committed: u64,
    scheduler: heap::SchedulerState,
    logical_bytes: u64,
}

fn sample(vm: &mut Vm) -> Sample {
    inspect(vm, |owner, resources| Sample {
        stats: owner.stats(),
        meter: owner.scan_meter(),
        resources,
        committed: owner.safepoint_committed(),
        scheduler: owner.scheduler_state(),
        logical_bytes: owner.logical_bytes(),
    })
}

fn inspect<T>(vm: &mut Vm, read: impl FnOnce(&LuaHeap, usize) -> T) -> T {
    let host = vm.host_context();
    read(
        host.scope_state::<LuaHeap>().unwrap(),
        host.resource_count(),
    )
}

struct Issued {
    value: Value,
    table: TableRef,
    token: ResourceHandle,
}

impl Issued {
    fn capture(vm: &mut Vm, value: Value) -> Self {
        let table = inspect(vm, |owner, _| match owner.guest_class(&value) {
            GuestClass::Table(table) => table,
            _ => panic!("expected a live issued carrier"),
        });
        let token = inspect(vm, |owner, _| {
            ResourceHandle::from_raw(owner.published_token(table).unwrap()).unwrap()
        });
        let issued = Self {
            value,
            table,
            token,
        };
        issued.live(vm);
        issued
    }

    fn same(&self, value: &Value) {
        assert!(
            same(&self.value, value),
            "same backing carrier for {:?}",
            self.table
        );
    }

    fn live(&self, vm: &mut Vm) {
        let host = vm.host_context();
        let owner = host.scope_state::<LuaHeap>().unwrap();
        assert!(
            matches!(owner.guest_class(&self.value), GuestClass::Table(table) if table == self.table)
        );
        assert_eq!(owner.published_token(self.table).unwrap(), self.token.raw());
        let resource = host
            .borrow_resource_with_key::<LuaTableResource>(self.token, &LuaTableResource::key())
            .unwrap();
        assert_eq!(resource.get().table(), self.table);
    }

    fn closed(&self, vm: &mut Vm) {
        let host = vm.host_context();
        let owner = host.scope_state::<LuaHeap>().unwrap();
        assert_ne!(
            owner.slot_generation(self.table.slot()),
            Some(self.table.generation())
        );
        assert!(!matches!(
            owner.guest_class(&self.value),
            GuestClass::Table(_)
        ));
        let Err(err) =
            host.borrow_resource_with_key::<LuaTableResource>(self.token, &LuaTableResource::key())
        else {
            panic!("original typed resource is still open")
        };
        assert!(
            matches!(err.kind(), vm::HostContextErrorKind::Resource(e) if e.code() == vm::resource::ResourceErrorCode::ResourceAlreadyClosed),
            "{err}"
        );
    }
}

struct Originals {
    w: Issued,
    mt: Issued,
    t: Issued,
    k: Issued,
    f: Issued,
    orphan: Issued,
}

fn number(vm: &mut Vm, t: &Issued, key: f64) -> Value {
    inspect(vm, |owner, _| owner.number_value(t.table, key).unwrap())
}

fn edge(vm: &mut Vm, source: &Issued, k: &Issued) -> Option<TableRef> {
    inspect(vm, |owner, _| {
        owner.object_edge(source.table, k.table).unwrap()
    })
}

fn start(run: &mut Run, l: &Layout) -> Originals {
    run.at(l.meta.ip, 0);
    let [w, mt] = args(&run.vm, l.meta) else {
        panic!("metatable installation args")
    };
    let (w, mt) = (w.clone(), mt.clone());
    let w = Issued::capture(&mut run.vm, w);
    let mt = Issued::capture(&mut run.vm, mt);
    run.at(l.call, 0);
    let [Value::Callable(callable), sw, t, k, f] = run.vm.stack() else {
        panic!("staged CallValue and four carriers")
    };
    assert_eq!(callable.prototype_id, l.prototype);
    assert!(callable.env.is_none());
    w.same(sw);
    let (t, k, f) = (t.clone(), k.clone(), f.clone());
    let t = Issued::capture(&mut run.vm, t);
    let k = Issued::capture(&mut run.vm, k);
    let f = Issued::capture(&mut run.vm, f);
    let lookup = number(&mut run.vm, &w, 2.0);
    let orphan = Issued::capture(&mut run.vm, lookup);
    let identities = [&w, &mt, &t, &k, &f, &orphan];
    assert_eq!(
        identities
            .iter()
            .map(|v| v.table.slot())
            .collect::<std::collections::HashSet<_>>()
            .len(),
        6
    );
    assert!(
        identities
            .iter()
            .all(|v| v.table.domain() == w.table.domain())
    );
    t.same(&number(&mut run.vm, &w, 1.0));
    inspect(&mut run.vm, |owner, _| {
        assert_eq!(owner.metatable(w.table).unwrap(), Some(mt.table));
        assert!(
            matches!(owner.named_value(mt.table, "__mode").unwrap(), Value::String(v) if &*v == "v")
        );
        orphan.same(&owner.named_value(orphan.table, "self").unwrap());
        for v in [&t, &k, &f] {
            assert_eq!(owner.metatable(v.table).unwrap(), None);
        }
    });
    assert_eq!(edge(&mut run.vm, &t, &k), None);
    t.same(&run.vm.locals()[l.right_slot]);
    run.epoch();
    run.at(l.entry, 1);
    let frames = run.vm.execution_frames();
    let frame = frames.last().unwrap();
    assert_eq!(
        frame.continuation,
        vm::vm::VmFrameContinuation::ResumeBytecode { return_ip: l.right }
    );
    assert_eq!(frame.operand_stack_base, 0);
    for (slot, value) in l.params.into_iter().zip([&w, &t, &k, &f]) {
        value.same(&run.vm.locals()[frame.local_base + usize::from(slot)]);
    }
    run.epoch();
    run.at(l.a.ip, 1);
    let p = packet(&run.vm, l.a);
    assert_eq!(p.len(), 4);
    for (actual, expected) in p.iter().zip([&w, &t, &k, &f]) {
        expected.same(actual);
    }
    t.same(&run.vm.locals()[l.right_slot]);
    run.epoch();
    Originals {
        w,
        mt,
        t,
        k,
        f,
        orphan,
    }
}

fn assert_idle(vm: &mut Vm) {
    let s = sample(vm);
    assert_eq!((s.stats.root_slots, s.stats.live_roots), (0, 0));
    assert!(heap::saved_mark_query(&vm.host_context()).is_none());
    assert!(
        heap::saved_tail_state(&mut vm.host_context())
            .unwrap()
            .is_none()
    );
}

fn collected(vm: &mut Vm, before: &Sample, accepted: u64, live: u32, cleared: u64, closed: u64) {
    let after = sample(vm);
    assert_eq!(after.stats.collections - before.stats.collections, 1);
    assert_eq!(after.meter.mark_passes - before.meter.mark_passes, 1);
    assert_eq!(
        after.meter.ordinary_root_submissions - before.meter.ordinary_root_submissions,
        1
    );
    assert_eq!(
        after.meter.parked_root_batch_accepts - before.meter.parked_root_batch_accepts,
        accepted
    );
    assert_eq!(
        after.meter.weak_values_cleared - before.meter.weak_values_cleared,
        cleared
    );
    assert_eq!(after.meter.token_closes - before.meter.token_closes, closed);
    assert!(after.meter.node_slot_visits > before.meter.node_slot_visits);
    assert_eq!(
        (
            after.stats.live_nodes,
            after.stats.last_marked,
            after.resources
        ),
        (live, live, live as usize)
    );
    assert_eq!(after.committed, 0);
    assert_idle(vm);
    println!(
        "allocation cycle: accepted {accepted}, live {live}, weak clears {cleared}, closed {closed}; before {before:?}, after {after:?}"
    );
}

fn stop(vm: &mut Vm) {
    heap::with_heap(&mut vm.host_context(), |owner| {
        owner.scheduler_stop();
        Ok(())
    })
    .unwrap();
}

fn no_collection(vm: &mut Vm, before: &Sample, mode: Mode) {
    let after = sample(vm);
    assert_eq!(after.stats.collections, before.stats.collections);
    assert_eq!(after.meter, before.meter);
    assert_eq!(after.stats.live_nodes, before.stats.live_nodes + 1);
    assert_eq!(after.resources, before.resources + 1);
    assert_eq!(
        after.committed,
        before.committed + u64::from(mode == Mode::Stopped)
    );
    assert!(after.logical_bytes > before.logical_bytes);
    assert_idle(vm);
}

fn before_left(run: &mut Run, l: &Layout, old: &Originals, n: &Issued) {
    run.at(l.ret, 1);
    n.same(&output(&run.vm));
    old.t.same(&run.vm.locals()[l.right_slot]);
    assert_eq!(number(&mut run.vm, n, 1.0), Value::Float(23.0));
    run.epoch();
    run.at(l.right, 0);
    n.same(&output(&run.vm));
    old.t.same(&run.vm.locals()[l.right_slot]);
    run.epoch();
    run.at(l.left.ip, 0);
    n.same(&run.vm.locals()[l.right_slot]);
    for (actual, expected) in args(&run.vm, l.left).iter().zip([&old.t, &old.k, &old.f]) {
        expected.same(actual);
    }
    run.epoch();
}

fn observe(program: Program, mode: Mode, pause: Pause) -> Sample {
    let l = layout(&program);
    let mut run = Run::new(program, mode, pause);
    let old = start(&mut run, &l);
    assert_idle(&mut run.vm);
    if mode == Mode::Stopped {
        stop(&mut run.vm);
    }
    let pre_a = sample(&mut run.vm);
    assert_eq!(pre_a.stats.live_nodes, 6);
    run.at(l.a.next, 1);
    let value = output(&run.vm);
    let n = Issued::capture(&mut run.vm, value);
    if mode == Mode::Enabled {
        collected(&mut run.vm, &pre_a, 5, 6, 1, 1);
        assert_eq!(number(&mut run.vm, &old.w, 2.0), Value::Null);
        old.orphan.closed(&mut run.vm);
    } else {
        no_collection(&mut run.vm, &pre_a, mode);
        old.orphan.same(&number(&mut run.vm, &old.w, 2.0));
    }
    for v in [&old.w, &old.mt, &old.t, &old.k, &old.f, &n] {
        v.live(&mut run.vm);
    }
    old.t.same(&number(&mut run.vm, &old.w, 1.0));
    before_left(&mut run, &l, &old, &n);
    assert_eq!(edge(&mut run.vm, &old.t, &old.k), None);
    assert_eq!(edge(&mut run.vm, &n, &old.k), None);
    run.at(l.left.next, 0);
    old.t.same(&output(&run.vm));
    assert_eq!(edge(&mut run.vm, &old.t, &old.k), Some(old.f.table));
    old.f.same(&inspect(&mut run.vm, |heap, _| {
        heap.object_value(old.t.table, old.k.table).unwrap()
    }));
    assert_eq!(edge(&mut run.vm, &n, &old.k), None);
    n.same(&run.vm.locals()[l.right_slot]);

    run.at(l.b.ip, 0);
    let [w, fresh]: [Value; 2] = packet(&run.vm, l.b).try_into().unwrap();
    old.w.same(&w);
    n.same(&fresh);
    assert_idle(&mut run.vm);
    if mode == Mode::Stopped {
        stop(&mut run.vm);
    }
    let pre_b = sample(&mut run.vm);
    run.at(l.b.next, 0);
    let result = output(&run.vm);
    let probe = Issued::capture(&mut run.vm, result);
    if mode == Mode::Enabled {
        collected(&mut run.vm, &pre_b, 3, 4, 1, 3);
        assert_eq!(number(&mut run.vm, &old.w, 1.0), Value::Null);
        for v in [&old.t, &old.k, &old.f] {
            v.closed(&mut run.vm);
        }
    } else {
        no_collection(&mut run.vm, &pre_b, mode);
        for v in [&old.t, &old.k, &old.f, &old.orphan] {
            v.live(&mut run.vm);
        }
        old.t.same(&number(&mut run.vm, &old.w, 1.0));
        old.orphan.same(&number(&mut run.vm, &old.w, 2.0));
        assert_eq!(edge(&mut run.vm, &old.t, &old.k), Some(old.f.table));
        assert_eq!(edge(&mut run.vm, &n, &old.k), None);
    }
    run.halt(if mode == Mode::Enabled { 23.0 } else { 25.0 });
    for v in [&old.w, &old.mt, &n, &probe] {
        v.live(&mut run.vm);
    }
    assert_eq!(number(&mut run.vm, &n, 1.0), Value::Float(23.0));
    assert_idle(&mut run.vm);
    let s = sample(&mut run.vm);
    let milestones = [
        (l.call, 0),
        (l.entry, 1),
        (l.a.ip, 1),
        (l.marker.ip, 1),
        (l.ret, 1),
        (l.right, 0),
        (l.left.ip, 0),
        (l.b.ip, 0),
    ];
    assert_eq!(
        run.visits
            .into_iter()
            .filter(|p| milestones.contains(p))
            .collect::<Vec<_>>(),
        milestones
    );
    assert_eq!(
        s.stats.collections,
        if mode == Mode::Enabled { 2 } else { 0 }
    );
    println!(
        "CallValue={}, A={}, Ret={}, right={}, left={}, B={}; final {s:?}",
        l.call, l.a.ip, l.ret, l.right, l.left.ip, l.b.ip
    );
    s
}

#[test]
fn each_pending_or_newborn_omission_has_real_collection_and_typed_error() {
    let program = source_program();
    let control = observe(program.clone(), Mode::Enabled, Pause::Fuel);
    let l = layout(&program);
    for (index, refusal) in [
        (Some(0), "edge source is not a live Lua table"),
        (Some(1), "object edge key is not a live issued Lua table"),
        (
            Some(2),
            "object edge target requires a Lua string, nil or live issued table",
        ),
        (None, "edge source is not a live Lua table"),
    ] {
        let mut run = Run::new(program.clone(), Mode::Enabled, Pause::Fuel);
        let old = start(&mut run, &l);
        let pending = [&old.t, &old.k, &old.f];
        let omitted = index.map(|i| pending[i]);
        let before = sample(&mut run.vm);
        run.vm
            .host_context()
            .scope_state_or_insert_with(|| heap::CallRootOmission::from(omitted.map(|v| v.table)))
            .unwrap();
        run.at(l.a.next, 1);
        let n = output(&run.vm);
        // The owner counts actual accepts, so an omitted entry reduces the
        // accepted batch to four, without changing its staged input width.
        collected(
            &mut run.vm,
            &before,
            4,
            5,
            1 + u64::from(index == Some(0)),
            2,
        );
        old.orphan.closed(&mut run.vm);
        assert_eq!(number(&mut run.vm, &old.w, 2.0), Value::Null);
        let (table, token) = run
            .vm
            .host_context()
            .scope_state::<heap::CallRootOmission>()
            .unwrap()
            .as_ref()
            .unwrap();
        if let Some(original) = omitted {
            assert_eq!((table, token), (original.table, original.token));
        }
        let lost = Issued {
            value: omitted.map_or_else(|| n.clone(), |v| v.value.clone()),
            table,
            token,
        };
        lost.closed(&mut run.vm);
        for v in [&old.w, &old.mt, &old.t, &old.k, &old.f] {
            if v.table != lost.table {
                v.live(&mut run.vm);
            }
        }
        let consumer = if omitted.is_some() {
            let n = Issued::capture(&mut run.vm, n);
            before_left(&mut run, &l, &old, &n);
            if index != Some(1) {
                assert_eq!(edge(&mut run.vm, &n, &old.k), None);
                if index != Some(0) {
                    assert_eq!(edge(&mut run.vm, &old.t, &old.k), None);
                }
            }
            l.left
        } else {
            run.at(l.marker.ip, 1);
            old.t.same(&run.vm.locals()[l.right_slot]);
            lost.same(&args(&run.vm, l.marker)[0]);
            assert_eq!(edge(&mut run.vm, &old.t, &old.k), None);
            l.marker
        };
        assert_eq!(run.vm.ip(), consumer.ip);
        let before_error = sample(&mut run.vm);
        let caller = run.vm.locals()[l.right_slot].clone();
        run.vm.clear_fuel();
        let error = run.run().unwrap_err();
        assert!(
            matches!(&error, vm::VmError::HostError(message) if message == refusal),
            "{index:?}: {error}"
        );
        assert_eq!(sample(&mut run.vm), before_error);
        assert!(same(&run.vm.locals()[l.right_slot], &caller));
        println!(
            "omission {index:?}: lost {table:?}, closed {token:?}, consumer IP {}: {error}",
            consumer.ip
        );
    }
    assert_eq!(observe(program, Mode::Enabled, Pause::Fuel), control);
}

#[test]
fn assignment_survives_fuel_and_epoch_without_replaying() {
    let program = source_program();
    let fuel = observe(program.clone(), Mode::Enabled, Pause::Fuel);
    let epoch = observe(program, Mode::Enabled, Pause::EpochWithDebugger);
    assert_eq!(fuel, epoch);
}

struct QuotaFill;
impl vm::resource::HostResource for QuotaFill {}

#[test]
fn rhs_quota_fault_precedes_both_assignment_stores() {
    let program = source_program();
    let l = layout(&program);
    let mut run = Run::new(program, Mode::Enabled, Pause::Fuel);
    let old = start(&mut run, &l);
    let quota = vm::resource::handle::DEFAULT_MAX_RESOURCES;
    for _ in sample(&mut run.vm).resources..quota {
        run.vm.host_context().push_resource(QuotaFill).unwrap();
    }
    let frames = run.vm.execution_frames();
    let pre = sample(&mut run.vm);
    assert_eq!(pre.resources, quota);
    run.vm.clear_fuel();
    let error = run.run().unwrap_err();
    assert!(
        error.to_string().contains("resource_limit_exceeded"),
        "{error:?}"
    );
    assert_eq!(run.vm.execution_frames(), frames);
    old.t.same(&run.vm.locals()[l.right_slot]);
    assert_eq!(edge(&mut run.vm, &old.t, &old.k), None);
    // The pre-commit rollback can increase reserved slot high-water but
    // leaves live occupancy, graph, progress and all collection work intact.
    let post = sample(&mut run.vm);
    assert_eq!(post.stats.live_nodes, pre.stats.live_nodes);
    assert_eq!(post.stats.live_edges, pre.stats.live_edges);
    assert_eq!(post.stats.collections, pre.stats.collections);
    assert_eq!(post.stats.last_marked, pre.stats.last_marked);
    assert_eq!(post.meter, pre.meter);
    assert_eq!(post.scheduler, pre.scheduler);
    assert_eq!(post.committed, pre.committed);
    assert_eq!(post.resources, pre.resources);
    for v in [&old.w, &old.mt, &old.t, &old.k, &old.f, &old.orphan] {
        v.live(&mut run.vm);
    }
    old.t.same(&number(&mut run.vm, &old.w, 1.0));
    old.orphan.same(&number(&mut run.vm, &old.w, 2.0));
    assert_idle(&mut run.vm);
}

#[test]
fn disabled_collection_keeps_assignment_graph_without_retirement() {
    let program = source_program();
    let disabled = observe(program.clone(), Mode::Disabled, Pause::Fuel);
    let stopped = observe(program, Mode::Stopped, Pause::Fuel);
    assert_eq!(disabled.stats, stopped.stats);
    assert_eq!(disabled.meter, stopped.meter);
    assert_eq!((disabled.committed, stopped.committed), (0, 2));
}

#[test]
fn parallel_assignment_seal_checks_roles_versions_packet_and_caps() {
    use super::ast::Span;
    use super::plan::parallel_assignment_gc::{
        Effect, ParallelAssignmentGc, Slot, ValuePlan, seal_mutated,
    };
    use super::plan::{self, Budget, Caps, HostCallPlan, Phase, PlanErrorKind, S1A_CAPS};
    let catalog = super::catalog();
    let sealed = plan::seal_source(SOURCE, &catalog).unwrap();
    assert_eq!(
        sealed.budget(),
        Budget {
            source_bytes: 449,
            blocks: 3,
            bindings: 9,
            call_sites: 8,
            host_calls: 22,
            ast_nodes: 82,
            plan_nodes: 82,
            instructions: 24,
            locals: 18,
        }
    );
    let renamed = SOURCE
        .replace("weak", "watched")
        .replace("key", "object_key")
        .replace("make", "produce")
        .replace("local t =", "local current =")
        .replace(" = t\n", " = current\n")
        .replace("t[object_key], t", "current[object_key], current")
        .replace("return t[1]", "return current[1]");
    let renamed = format!("-- trivia\n{renamed}");
    let renamed_plan = plan::seal_source(&renamed, &catalog).unwrap();
    assert_eq!(
        sealed.project_imports().unwrap(),
        renamed_plan.project_imports().unwrap()
    );
    observe(super::compile_source(&renamed), Mode::Enabled, Pause::Fuel);

    // These near misses must retain the diagnostic from the original source route.
    for (old, new) in [
        ("t[key], t", "t[first], t"),
        ("= first, make()", "= key, make()"),
        ("return fresh", "return t"),
        ("return fresh", "return fresh, fresh"),
        ("fresh[1]", "fresh[2]"),
        ("fresh[1] = 23", "fresh[1] = 24"),
        ("setmetatable(weak, mt)", "setmetatable(t, mt)"),
        ("rawlen(probe)", "rawlen(first)"),
        ("t[key], t", "t[key], key"),
        ("t[key], t", "t[1], t"),
        ("t[key], t", "t[key], t, first"),
        ("first, make()", "first, make(), t"),
        ("first, make()", "first, (make)()"),
    ] {
        let source = SOURCE.replace(old, new);
        let err = plan::seal_source(&source, &catalog).unwrap_err();
        let start = source.find("local function").unwrap();
        let end = start + source[start..].find("\nend").unwrap() + "\nend".len();
        assert_eq!(
            (err.phase, err.kind, err.span, err.line, err.column),
            (
                Phase::Plan,
                PlanErrorKind::UnsupportedStatement {
                    shape: "local function",
                },
                Span::new(start, end),
                14,
                1,
            ),
            "{new}"
        );
    }
    // The original route diagnoses lexical shadowing before the local function.
    let shadowed = SOURCE
        .replace("local first = {}", "local collectgarbage = {}")
        .replace("= first, make()", "= collectgarbage, make()");
    let err = plan::seal_source(&shadowed, &catalog).unwrap_err();
    let callee = shadowed.find("collectgarbage(").unwrap();
    assert_eq!(
        (err.phase, err.kind, err.span, err.line, err.column),
        (
            Phase::Plan,
            PlanErrorKind::ShadowedBuiltin {
                spelling: "collectgarbage".into(),
                binding: 4,
            },
            Span::new(callee, callee + "collectgarbage".len()),
            19,
            1,
        )
    );

    type Mutation = fn(&mut ParallelAssignmentGc, &mut [HostCallPlan]);
    let assignment = SOURCE.find("t[key], t =").unwrap();
    let fresh = SOURCE.find("local fresh = {}").unwrap();
    let returned = SOURCE.find("return fresh").unwrap() + "return ".len();
    let allocator = fresh + "local fresh = ".len();
    let mutations: [(usize, &str, Mutation); 10] = [
        (assignment, "t", |p, _| {
            let action = p
                .caller
                .iter_mut()
                .find(|a| matches!(a.1, Effect::Table(Slot::SavedReceiver(_), _)))
                .unwrap();
            let Effect::Table(_, ValuePlan::Read(Slot::Before(id))) = &mut action.1 else {
                panic!()
            };
            action.1 = Effect::Table(Slot::SavedReceiver(*id), ValuePlan::Read(Slot::After(*id)));
        }),
        (assignment + 2, "key", |p, _| {
            let a = p
                .caller
                .iter_mut()
                .find(|a| matches!(a.1, Effect::Table(Slot::SavedKey, _)))
                .unwrap();
            let Effect::Table(slot, _) = &mut a.1 else {
                panic!()
            };
            *slot = Slot::SavedFirst;
        }),
        (assignment, "t[key]", |p, _| {
            let a = p.caller.iter_mut().find(|a| matches!(&a.1, Effect::Discard(_, ValuePlan::Host(_, v)) if matches!(v.first(), Some(ValuePlan::Read(Slot::SavedReceiver(_)))))).unwrap();
            let Effect::Discard(_, ValuePlan::Host(_, v)) = &mut a.1 else {
                panic!()
            };
            let ValuePlan::Read(Slot::SavedReceiver(id)) = v[0] else {
                panic!()
            };
            v[0] = ValuePlan::Read(Slot::After(id));
        }),
        (fresh, "local fresh = {}", |p, _| p.params.swap(1, 2)),
        (returned, "fresh", |p, _| p.returned.1 = Slot::Carry(0)),
        (fresh, "local fresh = {}", |p, _| {
            let Effect::Table(_, ValuePlan::Host(_, args)) = &mut p.child[0].1 else {
                panic!()
            };
            let ValuePlan::Packet(roots) = &mut args[0] else {
                panic!()
            };
            roots.swap(0, 1);
        }),
        (allocator, "{}", |_, calls| {
            let a = calls
                .iter_mut()
                .find(|c| c.target.name == NEW_TABLE_WITH_CALL_ROOTS)
                .unwrap();
            a.target.schema.params[0].name = "different".into();
        }),
        (allocator, "{}", |_, calls| {
            let a = calls
                .iter_mut()
                .find(|c| c.target.name == NEW_TABLE_WITH_CALL_ROOTS)
                .unwrap();
            a.id += 1;
        }),
        (allocator, "{}", |_, calls| {
            let a = calls
                .iter_mut()
                .find(|c| c.target.name == NEW_TABLE_WITH_CALL_ROOTS)
                .unwrap();
            a.column += 1;
        }),
        (assignment + "t[key], ".len(), "t", |p, _| {
            let action = p
                .caller
                .iter_mut()
                .find(|a| matches!(a.1, Effect::Rebind(..)))
                .unwrap();
            let Effect::Rebind(slot, _) = &mut action.1 else {
                panic!()
            };
            *slot = Slot::SavedFirst;
        }),
    ];
    for (start, text, change) in mutations {
        let err = seal_mutated(SOURCE, &catalog, S1A_CAPS, change).unwrap_err();
        assert_eq!(
            (err.phase, err.span),
            (Phase::Validate, Span::new(start, start + text.len())),
            "{err}"
        );
    }

    let at_cap = Caps {
        collection_roots: 5,
        locals: 19,
        ..S1A_CAPS
    };
    let capped = seal_mutated(SOURCE, &catalog, at_cap, |_, _| {}).unwrap();
    assert_eq!(capped.budget().locals, 18);
    for (caps, cap, used, limit) in [
        (
            Caps {
                collection_roots: 4,
                ..at_cap
            },
            "collection_roots",
            5,
            4,
        ),
        (
            Caps {
                locals: 18,
                ..at_cap
            },
            "locals",
            19,
            18,
        ),
    ] {
        let err = seal_mutated(SOURCE, &catalog, caps, |_, _| {}).unwrap_err();
        assert_eq!(err.kind, PlanErrorKind::CapExceeded { cap, used, limit });
    }
}
