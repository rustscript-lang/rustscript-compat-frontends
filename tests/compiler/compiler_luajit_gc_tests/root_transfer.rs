//! Root-transfer collection witnesses for the three exits that were missing
//! from the GC tests: a normal return, a `pcall` error, and a goto out of a
//! block. The host calls are the existing `lua_root_enter` / `lua_root_handoff`
//! / `lua_root_finish` protocol. Collection is the guest `collect`, not process
//! exit and not a reset.

#[allow(dead_code)]
#[path = "../../../src/frontends/lua/ast.rs"]
mod ast;
#[allow(dead_code)]
#[path = "../../../src/frontends/lua/lexer.rs"]
mod lexer;
#[allow(dead_code)]
#[path = "../../../src/frontends/lua/lower.rs"]
mod lower;
#[allow(dead_code)]
#[path = "../../../src/frontends/lua/parser.rs"]
mod parser;
#[allow(dead_code)]
#[path = "../../../src/frontends/lua/resolve.rs"]
mod resolve;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use vm::compiler::HostCallResolver;
use vm::{
    CallOutcome, CallReturn, CompileSourceFileOptions, FrontendIr, HostApiBuilder, HostApiCatalog,
    HostFunction, HostFunctionSchema, HostParamSchema, HostTypeSchema, ParseError, SourcePlugin,
    Value, Vm, VmError, VmStatus,
};

use crate::heap;

const FUEL_BUDGET: u64 = 1_000_000;
const FUEL_CHECK_INTERVAL: u32 = 1;

struct TransferPlugin;

static TRANSFER_PLUGIN: TransferPlugin = TransferPlugin;

impl SourcePlugin for TransferPlugin {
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
    ) -> Result<FrontendIr, ParseError> {
        let resolver = HostCallResolver::new(catalog());
        lower::lower_source_with_roots(source, Some(&resolver))
    }
}

fn catalog() -> &'static Arc<HostApiCatalog> {
    static CATALOG: OnceLock<Arc<HostApiCatalog>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let mut builder = HostApiBuilder::new();
        builder.function(HostFunctionSchema::with_return(
            "newtable",
            Vec::new(),
            HostTypeSchema::Unknown,
        ));
        builder.function(HostFunctionSchema::with_return(
            "collect",
            Vec::new(),
            HostTypeSchema::Int,
        ));
        builder.function(HostFunctionSchema::with_return(
            "note",
            vec![HostParamSchema::value("value", HostTypeSchema::Unknown)],
            HostTypeSchema::Bool,
        ));
        builder.function(HostFunctionSchema::with_return(
            "mark",
            vec![HostParamSchema::value("label", HostTypeSchema::String)],
            HostTypeSchema::Int,
        ));
        for (name, arity) in [
            ("lua_root_enter", 1usize),
            ("lua_root_handoff", 2),
            ("lua_root_formal", 4),
            ("lua_root_discard", 3),
            ("lua_root_finish", 3),
        ] {
            builder.function(HostFunctionSchema::with_return(
                name,
                (0..arity)
                    .map(|index| {
                        HostParamSchema::value(format!("arg{index}"), HostTypeSchema::Unknown)
                    })
                    .collect(),
                HostTypeSchema::Unknown,
            ));
        }
        Arc::new(builder.build().expect("root transfer catalog"))
    })
}

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("luajit")
        .join("completion")
        .join(name)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    NewTable,
    Collect,
    Note,
    Mark,
    Enter,
    Handoff,
    Formal,
    Discard,
    Finish,
}

#[derive(Clone, Debug)]
struct EnterRecord {
    child: (u32, u32),
    parent: Option<(u32, u32)>,
}

#[derive(Clone, Debug)]
struct CollectSnapshot {
    live_before: u32,
    live_after: u32,
    peak_nodes: u32,
    collections_before: u32,
    collections_after: u32,
    live_frames: usize,
    current_is_chunk: bool,
    alive_after: Vec<bool>,
}

#[derive(Clone, Debug)]
struct NoteRecord {
    table: heap::TableRef,
    alive: bool,
    rooted: bool,
}

#[derive(Clone, Debug, Default)]
struct Witness {
    enters: Vec<EnterRecord>,
    stack: Vec<heap::RootFrameId>,
    tables: Vec<heap::TableRef>,
    published: Vec<heap::TableRef>,
    marks: Vec<String>,
    collect: Option<CollectSnapshot>,
    note: Option<NoteRecord>,
}

struct TransferHost {
    op: Op,
    witness: Arc<Mutex<Witness>>,
}

fn host_fault(message: impl Into<String>) -> VmError {
    VmError::HostError(message.into())
}

fn heap_fault(error: heap::HeapError) -> VmError {
    host_fault(format!("lua root transfer: {error}"))
}

fn frame_token(frame: heap::RootFrameId) -> Value {
    let (index, generation) = frame.parts();
    Value::array(vec![
        Value::Int(i64::from(index)),
        Value::Int(i64::from(generation)),
    ])
}

fn decode_frame_token(value: &Value) -> Result<heap::RootFrameId, VmError> {
    let Value::Array(parts) = value else {
        return Err(host_fault("root frame token is not a private array"));
    };
    let [Value::Int(index), Value::Int(generation)] = parts.as_slice() else {
        return Err(host_fault("root frame token is not index plus generation"));
    };
    let index = u32::try_from(*index).map_err(|_| host_fault("root frame index is not a u32"))?;
    let generation =
        u32::try_from(*generation).map_err(|_| host_fault("root frame generation is not a u32"))?;
    Ok(heap::RootFrameId::from_parts(index, generation))
}

fn u32_arg(value: &Value, what: &str) -> Result<u32, VmError> {
    let Value::Int(number) = value else {
        return Err(host_fault(format!("{what} is not an integer")));
    };
    u32::try_from(*number).map_err(|_| host_fault(format!("{what} is not a u32")))
}

fn current_frame(host: &mut vm::HostContext<'_>) -> Result<Option<heap::RootFrameId>, VmError> {
    heap::with_heap(host, |heap| Ok(heap.current_frame())).map_err(heap_fault)
}

fn names_current(
    host: &mut vm::HostContext<'_>,
    frame: heap::RootFrameId,
) -> Result<bool, VmError> {
    heap::with_heap(host, |heap| match heap.current_frame() {
        None => Ok(false),
        Some(current) => heap.root_frames_match(current, frame),
    })
    .map_err(heap_fault)
}

fn names_same(
    host: &mut vm::HostContext<'_>,
    left: heap::RootFrameId,
    right: heap::RootFrameId,
) -> Result<bool, VmError> {
    heap::with_heap(host, |heap| heap.root_frames_match(left, right)).map_err(heap_fault)
}

fn classify_table(
    host: &mut vm::HostContext<'_>,
    value: &Value,
) -> Result<heap::TableRef, VmError> {
    match heap::with_heap(host, |heap| Ok(heap.guest_class(value))).map_err(heap_fault)? {
        heap::GuestClass::Table(table) => Ok(table),
        other => Err(host_fault(format!(
            "value is not an issued table: {other:?}"
        ))),
    }
}

fn rooted_table(
    host: &mut vm::HostContext<'_>,
    frame: heap::RootFrameId,
    slot: u32,
) -> Result<Option<heap::TableRef>, VmError> {
    heap::with_heap(host, |heap| heap.rooted_table(frame, slot)).map_err(heap_fault)
}

fn one_handoff_table(
    host: &mut vm::HostContext<'_>,
    completion: &Value,
) -> Result<Option<heap::TableRef>, VmError> {
    let Value::Array(items) = completion else {
        return Err(host_fault("root completion is not a private array"));
    };
    let Some(Value::Bool(ok)) = items.first() else {
        return Err(host_fault("root completion has no Boolean status"));
    };
    if *ok {
        let carriers: Vec<_> = items[1..]
            .iter()
            .filter(|value| matches!(value, Value::Array(_)))
            .collect();
        if carriers.len() > 1 {
            return Err(host_fault(
                "a table value in a normal completion has no root in this slice",
            ));
        }
        return match carriers.first() {
            Some(payload) => Ok(Some(classify_table(host, payload)?)),
            None => Ok(None),
        };
    }
    if items.len() != 2 {
        return Err(host_fault(
            "error completion must carry exactly one payload",
        ));
    }
    if matches!(items[1], Value::Array(_)) {
        Ok(Some(classify_table(host, &items[1])?))
    } else {
        Ok(None)
    }
}

impl TransferHost {
    fn enter(&self, vm: &mut Vm, args: &[Value]) -> vm::VmResult<CallOutcome> {
        let [width] = args else {
            return Err(host_fault("root enter expects one width"));
        };
        let width = u32_arg(width, "root frame width")?;
        let mut host = vm.host_context();
        let parent = current_frame(&mut host)?;
        let frame =
            heap::with_heap(&mut host, |heap| heap.enter_roots(width)).map_err(heap_fault)?;
        let mut state = self.witness.lock().expect("root transfer witness");
        state.enters.push(EnterRecord {
            child: frame.parts(),
            parent: parent.map(heap::RootFrameId::parts),
        });
        state.stack.push(frame);
        Ok(CallOutcome::Return(CallReturn::one(frame_token(frame))))
    }

    fn handoff(&self, vm: &mut Vm, args: &[Value]) -> vm::VmResult<CallOutcome> {
        let [completion, frame_value] = args else {
            return Err(host_fault(
                "root handoff expects completion and caller frame",
            ));
        };
        let own = decode_frame_token(frame_value)?;
        let mut host = vm.host_context();
        let child = current_frame(&mut host)?
            .ok_or_else(|| host_fault("handoff has no child root frame"))?;
        let parent = {
            let state = self.witness.lock().expect("root transfer witness");
            state
                .enters
                .iter()
                .find(|record| record.child == child.parts())
                .map(|record| record.parent)
                .ok_or_else(|| host_fault("callee root frame has no enter witness"))?
        };
        if parent != Some(own.parts()) {
            return Err(host_fault(
                "handoff parent is not the parent recorded at enter",
            ));
        }
        if rooted_table(&mut host, own, 0)?.is_some() {
            return Err(host_fault(
                "the reserved parent handoff root slot is not empty",
            ));
        }
        let table = one_handoff_table(&mut host, completion)?;
        if let Some(table) = table {
            heap::with_heap(&mut host, |heap| heap.write_root(own, 0, table))
                .map_err(heap_fault)?;
            self.witness
                .lock()
                .expect("root transfer witness")
                .published
                .push(table);
        }
        heap::with_heap(&mut host, |heap| heap.leave_roots(child)).map_err(heap_fault)?;
        let top = current_frame(&mut host)?;
        let retired_onto_caller = match top {
            None => false,
            Some(top) => names_same(&mut host, top, own)?,
        };
        if !retired_onto_caller {
            return Err(host_fault("callee frame was not retired onto the caller"));
        }
        let mut state = self.witness.lock().expect("root transfer witness");
        if state.stack.last().copied() != Some(child) {
            return Err(host_fault(
                "handoff retired a frame that was not the top frame",
            ));
        }
        state.stack.pop();
        Ok(CallOutcome::Return(CallReturn::one(completion.clone())))
    }

    fn formal(&self, vm: &mut Vm, args: &[Value]) -> vm::VmResult<CallOutcome> {
        let [value, frame_value, temp, formal] = args else {
            return Err(host_fault(
                "root formal expects value, frame, temp and formal slots",
            ));
        };
        let own = decode_frame_token(frame_value)?;
        let temp = u32_arg(temp, "temp root slot")?;
        let formal = u32_arg(formal, "formal root slot")?;
        let mut host = vm.host_context();
        if !names_current(&mut host, own)? {
            return Err(host_fault(
                "the formal receiver is not the current parent frame",
            ));
        }
        if matches!(value, Value::Array(_)) {
            let table = classify_table(&mut host, value)?;
            if rooted_table(&mut host, own, temp)? != Some(table) {
                return Err(host_fault(
                    "the formal receive requires the exact reserved temp root",
                ));
            }
            if rooted_table(&mut host, own, formal)?.is_some() {
                return Err(host_fault("the reserved formal root slot is not empty"));
            }
            heap::with_heap(&mut host, |heap| heap.write_root(own, formal, table))
                .map_err(heap_fault)?;
            heap::with_heap(&mut host, |heap| heap.clear_root(own, temp)).map_err(heap_fault)?;
        } else if rooted_table(&mut host, own, temp)?.is_some() {
            return Err(host_fault(
                "the formal receive did not consume the reserved temp root",
            ));
        }
        Ok(CallOutcome::Return(CallReturn::one(Value::Int(0))))
    }

    fn discard(&self, vm: &mut Vm, args: &[Value]) -> vm::VmResult<CallOutcome> {
        let [_sequence, frame_value, temp] = args else {
            return Err(host_fault(
                "root discard expects sequence, frame and temp slot",
            ));
        };
        let own = decode_frame_token(frame_value)?;
        let temp = u32_arg(temp, "temp root slot")?;
        let mut host = vm.host_context();
        if !names_current(&mut host, own)? {
            return Err(host_fault("the discard receiver is not the current frame"));
        }
        heap::with_heap(&mut host, |heap| heap.clear_root(own, temp)).map_err(heap_fault)?;
        Ok(CallOutcome::Return(CallReturn::one(Value::Int(0))))
    }

    fn finish(&self, vm: &mut Vm, args: &[Value]) -> vm::VmResult<CallOutcome> {
        let [completion, frame_value, _formal] = args else {
            return Err(host_fault(
                "root finish expects completion, frame and formal slot",
            ));
        };
        let own = decode_frame_token(frame_value)?;
        let mut host = vm.host_context();
        if !names_current(&mut host, own)? {
            return Err(host_fault("the finishing frame is not the current frame"));
        }
        let parent = {
            let state = self.witness.lock().expect("root transfer witness");
            state
                .enters
                .iter()
                .find(|record| record.child == own.parts())
                .map(|record| record.parent)
                .ok_or_else(|| host_fault("finish has no enter witness"))?
        };
        let carried = matches!(
            completion,
            Value::Array(items)
                if items.iter().skip(1).any(|item| matches!(item, Value::Array(_)))
        );
        if carried {
            let where_ = if parent.is_some() { "block" } else { "chunk" };
            return Err(host_fault(format!(
                "the {where_} finish refuses a table in a normal completion: that exit has no root slot"
            )));
        }
        heap::with_heap(&mut host, |heap| heap.leave_roots(own)).map_err(heap_fault)?;
        let top = current_frame(&mut host)?.map(heap::RootFrameId::parts);
        if top != parent {
            return Err(host_fault("finish did not retire onto the recorded parent"));
        }
        let mut state = self.witness.lock().expect("root transfer witness");
        let stacked = state.stack.last().copied();
        let same_top = match stacked {
            None => false,
            Some(stacked) => names_same(&mut host, stacked, own)?,
        };
        if !same_top {
            return Err(host_fault(
                "finish retired a frame that was not the top frame",
            ));
        }
        state.stack.pop();
        Ok(CallOutcome::Return(CallReturn::one(completion.clone())))
    }

    fn collect(&self, vm: &mut Vm) -> vm::VmResult<CallOutcome> {
        let mut host = vm.host_context();
        let before = heap::with_heap(&mut host, |heap| Ok(heap.stats())).map_err(heap_fault)?;
        let current = current_frame(&mut host)?;
        let (live_frames, current_is_chunk, tables) = {
            let state = self.witness.lock().expect("root transfer witness");
            let chunk = state
                .enters
                .iter()
                .find(|record| record.parent.is_none())
                .map(|record| record.child);
            (
                state.stack.len(),
                current.map(heap::RootFrameId::parts) == chunk,
                state.tables.clone(),
            )
        };
        heap::collect(&mut host).map_err(heap_fault)?;
        let after = heap::with_heap(&mut host, |heap| Ok(heap.stats())).map_err(heap_fault)?;
        let mut alive_after = Vec::with_capacity(tables.len());
        for table in &tables {
            let alive =
                heap::with_heap(&mut host, |heap| Ok(heap.alive(*table))).map_err(heap_fault)?;
            alive_after.push(alive);
        }
        self.witness.lock().expect("root transfer witness").collect = Some(CollectSnapshot {
            live_before: before.live_nodes,
            live_after: after.live_nodes,
            peak_nodes: after.peak_nodes,
            collections_before: before.collections,
            collections_after: after.collections,
            live_frames,
            current_is_chunk,
            alive_after,
        });
        Ok(CallOutcome::Return(CallReturn::one(Value::Int(0))))
    }

    fn note(&self, vm: &mut Vm, args: &[Value]) -> vm::VmResult<CallOutcome> {
        let [value] = args else {
            return Err(host_fault("note expects one value"));
        };
        let mut host = vm.host_context();
        let table = classify_table(&mut host, value)?;
        let alive = heap::with_heap(&mut host, |heap| Ok(heap.alive(table))).map_err(heap_fault)?;
        let current = current_frame(&mut host)?;
        let rooted = match current {
            Some(frame) => {
                let slot0 = rooted_table(&mut host, frame, 0)?;
                let slot1 = rooted_table(&mut host, frame, 1)?;
                slot0 == Some(table) || slot1 == Some(table)
            }
            None => false,
        };
        self.witness.lock().expect("root transfer witness").note = Some(NoteRecord {
            table,
            alive,
            rooted,
        });
        Ok(CallOutcome::Return(CallReturn::one(Value::Bool(
            alive && rooted,
        ))))
    }

    fn new_table(&self, vm: &mut Vm) -> vm::VmResult<CallOutcome> {
        let mut host = vm.host_context();
        let issued = heap::publish_guest(&mut host).map_err(heap_fault)?;
        let table = classify_table(&mut host, &issued)?;
        self.witness
            .lock()
            .expect("root transfer witness")
            .tables
            .push(table);
        Ok(CallOutcome::Return(CallReturn::one(issued)))
    }

    fn mark(&self, args: &[Value]) -> vm::VmResult<CallOutcome> {
        let [Value::String(label)] = args else {
            return Err(host_fault("mark expects one string"));
        };
        self.witness
            .lock()
            .expect("root transfer witness")
            .marks
            .push(label.as_str().to_string());
        Ok(CallOutcome::Return(CallReturn::one(Value::Int(0))))
    }
}

impl HostFunction for TransferHost {
    fn call(&mut self, vm: &mut Vm, args: &[Value]) -> vm::VmResult<CallOutcome> {
        match self.op {
            Op::NewTable => self.new_table(vm),
            Op::Collect => self.collect(vm),
            Op::Note => self.note(vm, args),
            Op::Mark => self.mark(args),
            Op::Enter => self.enter(vm, args),
            Op::Handoff => self.handoff(vm, args),
            Op::Formal => self.formal(vm, args),
            Op::Discard => self.discard(vm, args),
            Op::Finish => self.finish(vm, args),
        }
    }
}

struct Run {
    values: Vec<Value>,
    witness: Witness,
    final_stats: heap::HeapStats,
}

fn bind(vm: &mut Vm, name: &str, op: Op, witness: &Arc<Mutex<Witness>>) {
    vm.bind_function(
        name,
        Box::new(TransferHost {
            op,
            witness: Arc::clone(witness),
        }),
    );
}

fn drive(name: &str) -> Run {
    let path = fixture_path(name);
    let compiled = vm::compile_source_file_with_options(
        &path,
        CompileSourceFileOptions::new().with_source_plugin(&TRANSFER_PLUGIN),
    )
    .unwrap_or_else(|error| panic!("{name}: compile failed: {error:?}"));
    let mut vm = Vm::new_with_jit_config(
        compiled.program,
        vm::JitConfig {
            enabled: false,
            hot_loop_threshold: 8,
            max_trace_len: 256,
        },
    );
    let witness = Arc::new(Mutex::new(Witness::default()));
    for (host_name, op) in [
        ("newtable", Op::NewTable),
        ("collect", Op::Collect),
        ("note", Op::Note),
        ("mark", Op::Mark),
        ("lua_root_enter", Op::Enter),
        ("lua_root_handoff", Op::Handoff),
        ("lua_root_formal", Op::Formal),
        ("lua_root_discard", Op::Discard),
        ("lua_root_finish", Op::Finish),
    ] {
        bind(&mut vm, host_name, op, &witness);
    }
    vm.set_fuel_check_interval(FUEL_CHECK_INTERVAL)
        .unwrap_or_else(|error| panic!("{name}: fuel interval: {error}"));
    vm.set_fuel(FUEL_BUDGET);
    let status = vm.run();
    let stack = vm.stack().to_vec();
    let final_stats = {
        let mut host = vm.host_context();
        heap::with_heap(&mut host, |heap| Ok(heap.stats())).expect("final heap stats")
    };
    let status = status.unwrap_or_else(|error| panic!("{name}: vm failed: {error}"));
    assert_eq!(status, VmStatus::Halted, "{name}: vm did not halt");
    let [Value::Array(items)] = stack.as_slice() else {
        panic!("{name}: expected one completion, stack={stack:?}");
    };
    assert_eq!(
        items.first(),
        Some(&Value::Bool(true)),
        "{name}: completion is not a normal return: {items:?}"
    );
    Run {
        values: items[1..].to_vec(),
        witness: witness.lock().expect("root transfer witness").clone(),
        final_stats,
    }
}

fn assert_caller_collect(name: &str, run: &Run) {
    let snap = run
        .witness
        .collect
        .as_ref()
        .unwrap_or_else(|| panic!("{name}: collect did not run"));
    assert!(
        snap.collections_after >= 1,
        "{name}: collections must record the caller collect"
    );
    assert_eq!(
        snap.collections_after,
        snap.collections_before + 1,
        "{name}: the caller collect is one collection"
    );
    assert!(
        snap.live_after < snap.live_before,
        "{name}: live_nodes must drop, before={} after={}",
        snap.live_before,
        snap.live_after
    );
    assert!(
        snap.live_after < snap.peak_nodes,
        "{name}: live_nodes must stay under peak_nodes, live={} peak={}",
        snap.live_after,
        snap.peak_nodes
    );
    assert_eq!(
        snap.live_frames, 1,
        "{name}: the callee or block frame must be retired before collect"
    );
    assert!(
        snap.current_is_chunk,
        "{name}: collect must run on the chunk frame, not a leaked callee"
    );
    assert_eq!(
        snap.alive_after.iter().filter(|alive| **alive).count(),
        1,
        "{name}: exactly one issued table may still occupy a node: {:?}",
        snap.alive_after
    );
    let note = run
        .witness
        .note
        .as_ref()
        .unwrap_or_else(|| panic!("{name}: note did not run"));
    assert!(note.alive, "{name}: the handed-off table was not readable");
    assert!(
        note.rooted,
        "{name}: the handed-off table was not in the caller root"
    );
    assert_eq!(run.values, vec![Value::Bool(true)], "{name}: note result");
    assert_eq!(run.final_stats.collections, snap.collections_after);
    assert_eq!(run.final_stats.live_nodes, snap.live_after);
    assert_eq!(run.final_stats.peak_nodes, snap.peak_nodes);
    assert!(
        run.witness.enters.len() > snap.live_frames,
        "{name}: a callee frame was entered and must not still be live"
    );
}

#[test]
fn root_normal_return_publishes_to_the_caller_and_collects_the_callee_table() {
    let run = drive("root-return-collect.lua");
    assert_caller_collect("normal return", &run);
    assert_eq!(run.witness.tables.len(), 2);
    assert!(
        run.witness
            .published
            .contains(&run.witness.note.as_ref().unwrap().table),
        "the readable table must be the one the handoff published"
    );
}

#[test]
fn root_pcall_error_keeps_the_error_object_and_retires_the_callee_frame() {
    let run = drive("root-pcall-collect.lua");
    assert_caller_collect("pcall error", &run);
    assert_eq!(run.witness.tables.len(), 2);
    let noted = run.witness.note.as_ref().unwrap().table;
    assert!(
        run.witness.published.contains(&noted),
        "the error object must still be the published handoff table"
    );
}

#[test]
fn root_goto_leaves_the_block_frame_and_keeps_the_label_table() {
    let run = drive("root-goto-collect.lua");
    assert_caller_collect("goto", &run);
    assert!(
        run.witness.marks.is_empty(),
        "the mark after goto must not run: {:?}",
        run.witness.marks
    );
    assert_eq!(run.witness.tables.len(), 2);
    assert!(
        run.witness
            .published
            .contains(&run.witness.note.as_ref().unwrap().table),
        "the table still in scope at the label must be a published handoff"
    );
}

#[test]
fn root_goto_into_a_local_is_still_refused() {
    let source = "goto skip\nlocal hidden = 1\n::skip::\nreturn hidden\n";
    let error = lower::lower_source_with_roots(source, None).expect_err("jump into a local");
    assert!(
        error.message.contains("jump into the scope of local"),
        "unexpected refusal: {}",
        error.message
    );
}
