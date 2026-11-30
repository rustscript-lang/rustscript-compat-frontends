//! Whole-child-body certification for every stage that carries a child.
//!
//! `certify_child_body` walks the child from its entry to `Ret` against one
//! exact straight-line plan. It is not tied to the second issuance any more:
//! the read, select, handoff, metatable-root and child-metatable-write stages
//! all certify the same body, because a branch that no round takes, a deleted
//! assertion block, a relocated peer allocation or a rebound peer binding is
//! invisible to the loan record (`Getter -> Store -> Written`) once the first
//! dispatch has published. Every negative below is therefore refused at the
//! first dispatch, with the owner still parked in `HandedOff`.

use super::float_producer::decode;
use super::userdata_finalizer_complete::state;
use super::userdata_finalizer_invoke::{bind, checked_program, pause, snapshot};
use super::userdata_finalizer_metatable_root::{remove_code, splice_code};
use super::*;
use crate::{heap, host_owner};
use vm::{OpCode, ResourceHandle};

/// The certification refusal every mutation must hit, before the first
/// dispatch can publish anything.
const CHILD: &str = "dispatch requires the sealed child metatable write";

/// One stage's certified child shape and its existing terminal halt.
struct Stage {
    file: &'static str,
    /// Core places the child frame anywhere, so the body is pinned relative to
    /// the prototype's parameter slot: `t` is the next slot and `other` the one
    /// after it.
    param_slot: u8,
    /// The peer binding ID the child's allocation names.
    peer: u32,
    /// The `get_rooted_finalizer_metatable` import the child calls.
    getter: u16,
    /// Whether this stage's certified completion site records a reclaim peer,
    /// which the host allocates typed instead of as a bare child peer.
    reclaims_peer: bool,
    /// The state the unchanged artifact already halts in.
    halt: &'static str,
    stack: HaltStack,
}

/// What the artifact leaves on the stack at its halt.
#[derive(Clone, Copy)]
enum HaltStack {
    Empty,
    /// The read artifact returns the retained original userdata handle.
    RetainedUserdata,
}

const CHILD_METATABLE_WRITE: Stage = Stage {
    file: "finalizer-child-metatable-write.lua",
    param_slot: 2,
    peer: 4,
    getter: 10,
    reclaims_peer: false,
    halt: "Completed",
    stack: HaltStack::Empty,
};

const METATABLE_ROOT: Stage = Stage {
    file: "finalizer-metatable-root.lua",
    param_slot: 3,
    peer: 5,
    getter: 12,
    reclaims_peer: true,
    halt: "Retired",
    stack: HaltStack::Empty,
};

const METATABLE_READ: Stage = Stage {
    file: "finalizer-metatable-read.lua",
    param_slot: 3,
    peer: 5,
    getter: 12,
    reclaims_peer: true,
    halt: "Retired",
    stack: HaltStack::RetainedUserdata,
};

const SETTLED_FRESH_SELECT: Stage = Stage {
    file: "finalizer-settled-fresh-select.lua",
    param_slot: 3,
    peer: 5,
    getter: 12,
    reclaims_peer: true,
    halt: "Retired",
    stack: HaltStack::Empty,
};

const SETTLED_FRESH_HANDOFF: Stage = Stage {
    file: "finalizer-settled-fresh-handoff.lua",
    param_slot: 3,
    peer: 5,
    getter: 12,
    reclaims_peer: true,
    halt: "FreshHandedOff",
    stack: HaltStack::Empty,
};

fn fixture(file: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/strict-userdata")
        .join(file)
}

fn emitted(stage: &Stage) -> Program {
    checked_program(&emit(&Scratch::new(), &fixture(stage.file)))
}

/// The decoded child, located by the plan every stage shares.
struct Child {
    /// Index of the child's first instruction in the decoded program.
    first: usize,
    param_slot: u8,
    /// Index of the `Ldc` naming the peer allocation's binding ID.
    peer_ldc: usize,
    /// Index of the `Call(2, 1)` that allocates the peer.
    peer: usize,
    /// Index of the `Call(<getter>, 1)` the write depends on.
    getter: usize,
}

fn child(program: &Program, stage: &Stage) -> Child {
    let code = decode(program);
    let function = &program.script_functions[0];
    let entry = function.entry_ip as usize;
    assert_eq!(
        function.end_ip as usize,
        program.code.len(),
        "{}: the child is the last function",
        stage.file
    );
    let first = code
        .iter()
        .position(|insn| insn.ip == entry)
        .expect("the child entry is an instruction boundary");
    let body = &code[first..];
    assert_eq!(
        body.len(),
        33,
        "{}: the child body stays one exact 33-instruction plan",
        stage.file
    );
    let [param_slot] = program.callable_prototypes[0].parameter_slots[..] else {
        panic!("{}: one child parameter", stage.file)
    };
    let param_slot = u8::try_from(param_slot).unwrap();
    assert_eq!(
        param_slot, stage.param_slot,
        "{}: parameter slot",
        stage.file
    );
    // `new_table; stloc t`, then `ldc peer; call alloc_userdata_local 1;
    // stloc other`: the peer binding follows the parameter slot, so the same
    // derivation covers the stage whose frame starts one slot lower.
    let (table, other) = (param_slot + 1, param_slot + 2);
    assert_eq!((body[0].op, body[0].args), (OpCode::Call, &[1, 0, 0][..]));
    assert_eq!((body[1].op, body[1].args), (OpCode::Stloc, &[table][..]));
    assert_eq!(body[2].op, OpCode::Ldc);
    assert_eq!(
        program.constants[body[2].addr()],
        Value::Float(f64::from(stage.peer)),
        "{}: peer binding ID",
        stage.file
    );
    assert_eq!((body[3].op, body[3].args), (OpCode::Call, &[2, 0, 1][..]));
    assert_eq!((body[4].op, body[4].args), (OpCode::Stloc, &[other][..]));
    let mut getter_args = stage.getter.to_le_bytes().to_vec();
    getter_args.push(1);
    let getter = body
        .iter()
        .position(|insn| insn.op == OpCode::Call && insn.args == getter_args)
        .expect("one child metatable getter");
    assert_eq!(
        (body[getter - 1].op, body[getter - 1].args[0]),
        (OpCode::Ldloc, param_slot),
        "{}: the getter reads the proxy",
        stage.file
    );
    Child {
        first,
        param_slot,
        peer_ldc: first + 2,
        peer: first + 3,
        getter: first + getter,
    }
}

/// `Ldloc proxy; Ldc 79; Ceq; Brfalse <fall through>; Br <after the store>`
/// three instructions before the getter. No userdata carries ID 79 in either
/// round, so the branch is never taken and the body still reaches the write.
fn with_never_taken_branch(program: &Program, shape: &Child) -> Program {
    let code = decode(program);
    let at = code[shape.getter - 3].ip;
    let mut changed = program.clone();
    changed.constants.push(Value::Float(79.0));
    let id = u32::try_from(changed.constants.len() - 1).unwrap();
    let mut branch = vec![OpCode::Ldloc as u8, shape.param_slot, OpCode::Ldc as u8];
    branch.extend_from_slice(&id.to_le_bytes());
    branch.push(OpCode::Ceq as u8);
    // Two absolute branch targets follow, so the block is
    // `branch.len() + 10` bytes long.
    let len = u32::try_from(branch.len() + 10).unwrap();
    branch.push(OpCode::Brfalse as u8);
    branch.extend_from_slice(&(u32::try_from(at).unwrap() + len).to_le_bytes());
    branch.push(OpCode::Br as u8);
    let skip = u32::try_from(code[shape.getter + 5].ip).unwrap() + len;
    branch.extend_from_slice(&skip.to_le_bytes());
    splice_code(&changed, at, &branch)
}

/// The `Ldloc t; Ldc 1; Ldloc proxy; Call(userdata_rawequal_number, 3);
/// Call(assert, 1)` block: the child's 15th to 19th instruction.
fn without_assert_block(program: &Program, shape: &Child) -> Program {
    let code = decode(program);
    let (first, last) = (shape.first + 14, shape.first + 18);
    assert_eq!(
        (code[first].op, code[first].args[0]),
        (OpCode::Ldloc, shape.param_slot + 1)
    );
    assert_eq!(code[first + 1].op, OpCode::Ldc);
    assert_eq!(program.constants[code[first + 1].addr()], Value::Float(1.0));
    assert_eq!(
        (code[first + 2].op, code[first + 2].args[0]),
        (OpCode::Ldloc, shape.param_slot)
    );
    assert_eq!(
        (code[first + 3].op, code[first + 3].args),
        (OpCode::Call, &[4, 0, 3][..])
    );
    assert_eq!(
        (code[last].op, code[last].args),
        (OpCode::Call, &[0xa1, 0xff, 1][..])
    );
    let at = code[first].ip;
    let end = code[last].ip + 1 + code[last].args.len();
    remove_code(program, at, end - at)
}

/// One `Nop` before the peer `Ldc`, so the allocation site moves without
/// changing what the child does.
fn with_relocated_peer(program: &Program, shape: &Child) -> Program {
    let code = decode(program);
    assert_eq!(
        (code[shape.peer].op, code[shape.peer].args),
        (OpCode::Call, &[2, 0, 1][..]),
        "the relocated site is the certified peer allocation"
    );
    splice_code(program, code[shape.peer_ldc].ip, &[OpCode::Nop as u8])
}

/// The peer `Ldc` names `1.0` instead of the certified binding ID.
fn with_rebound_peer(program: &Program, shape: &Child) -> Program {
    let code = decode(program);
    assert_eq!(
        (code[shape.peer].op, code[shape.peer].args),
        (OpCode::Call, &[2, 0, 1][..]),
        "the rebound binding feeds the certified peer allocation"
    );
    let one = program
        .constants
        .iter()
        .position(|value| *value == Value::Float(1.0))
        .expect("Float(1.0)");
    let mut changed = program.clone();
    let at = code[shape.peer_ldc].ip;
    changed.code[at + 1..at + 5].copy_from_slice(&u32::try_from(one).unwrap().to_le_bytes());
    changed
}

/// The first dispatch refuses the mutated body and publishes nothing: the
/// owner stays in `HandedOff` with its watermark byte-identical.
fn refused_at_first_dispatch(label: &str, artifact: Program) {
    let checked = checked_program(&artifact);
    let code = decode(&checked);
    let issues: Vec<usize> = code
        .iter()
        .enumerate()
        .filter_map(|(index, insn)| {
            (insn.op == OpCode::Call && insn.args == [8, 0, 1]).then_some(index)
        })
        .collect();
    assert_eq!(issues.len(), 1, "{label}: the stage dispatches once");
    let issue_ip = code[issues[0]].ip;
    let mut vm = bind(checked);
    pause(&mut vm, issue_ip, 0);
    let before = snapshot(&mut vm);
    vm.recharge_fuel(4096).unwrap();
    match vm.run() {
        Err(VmError::HostError(message)) if message == CHILD => {}
        Err(error) => panic!("{label}: expected {CHILD:?}, got {error:?}"),
        Ok(status) => panic!(
            "{label}: the mutant certified and ran to {status:?}, owner in {:?}",
            state(&mut vm)
        ),
    }
    assert_eq!(
        state(&mut vm),
        None,
        "{label}: the owner stayed in HandedOff, never CompletionIssued or a fresh state"
    );
    assert_eq!(
        host_owner::finalizer_handoff(&vm.host_context()),
        Some((before.action, before.frame)),
        "{label}: the handoff watermark is unchanged"
    );
    let mut host = vm.host_context();
    assert_eq!(
        heap::pending_finalizer_count(&mut host).unwrap(),
        0,
        "{label}: nothing is queued"
    );
    assert_eq!(
        heap::pending_finalizer_published_count(&mut host).unwrap(),
        0,
        "{label}: nothing is published"
    );
    assert_eq!(
        host_owner::userdata_local_tokens(&host).len(),
        1,
        "{label}: only the original userdata local exists"
    );
    let graph = host.scope_state::<heap::LuaHeap>().unwrap();
    assert_eq!(graph.stats().collections, 1, "{label}");
    assert_eq!(
        graph.stats().live_roots,
        2,
        "{label}: the two-slot handoff frame is untouched"
    );
    println!("{label}: refused at certification with {CHILD}");
}

/// The unchanged artifact still certifies and reaches its existing halt. The
/// child's peer allocation is observed as the child produces it, before any
/// later collection reclaims it: bare for the child-metatable-write stage, and
/// holding the typed token at the `reclaim_peer` ordinal for the four
/// retirement stages, whose host allocation is typed for the same ordinal.
fn accepted_control(stage: &Stage) {
    let program = emitted(stage);
    let shape = child(&program, stage);
    assert_eq!(
        program.constants[decode(&program)[shape.peer_ldc].addr()],
        Value::Float(f64::from(stage.peer))
    );
    let peer_ip = decode(&program)[shape.peer + 1].ip;
    let mut vm = bind(program);
    pause(&mut vm, peer_ip, 1);
    let peer = {
        let host = vm.host_context();
        let peer = *host_owner::userdata_local_tokens(&host)
            .get(&stage.peer)
            .unwrap_or_else(|| panic!("{}: the child allocated its peer", stage.file));
        let graph = host
            .scope_state::<heap::LuaHeap>()
            .expect("the child frame owns a heap");
        assert!(
            graph.userdata_alive(peer),
            "{}: the child peer allocation came out alive",
            stage.file
        );
        // A stage without a retirement suffix records only the certified
        // `child_peer`; its allocation stays bare. A retirement stage records
        // the same ordinal as `reclaim_peer`, which the host allocates typed.
        assert_eq!(
            graph.published_userdata_token(peer).is_ok(),
            stage.reclaims_peer,
            "{}: child_peer stays bare and reclaim_peer is typed",
            stage.file
        );
        peer
    };
    vm.recharge_fuel(4096).unwrap();
    assert_eq!(
        vm.run().unwrap(),
        VmStatus::Halted,
        "{}: the certified body reaches its halt",
        stage.file
    );
    assert_eq!(vm.call_depth(), 0, "{}", stage.file);
    match stage.stack {
        HaltStack::Empty => assert!(vm.stack().is_empty(), "{}", stage.file),
        HaltStack::RetainedUserdata => {
            let [Value::Int(raw)] = vm.stack() else {
                panic!(
                    "{}: one retained userdata handle, got {:?}",
                    stage.file,
                    vm.stack()
                )
            };
            assert!(
                u64::try_from(*raw).is_ok_and(|raw| ResourceHandle::from_raw(raw).is_ok()),
                "{}: the handle is a live resource",
                stage.file
            );
        }
    }
    assert_eq!(state(&mut vm), Some(stage.halt), "{}", stage.file);
    let token = if stage.reclaims_peer {
        "the typed token at the reclaim_peer ordinal"
    } else {
        "no typed token"
    };
    println!(
        "{}: certified and halted in {}; peer {:?} was alive with {token}",
        stage.file, stage.halt, peer
    );
}

#[test]
fn child_metatable_write_stage_refuses_a_never_taken_branch() {
    let stage = &CHILD_METATABLE_WRITE;
    let program = emitted(stage);
    let shape = child(&program, stage);
    refused_at_first_dispatch(
        "child-metatable-write branch",
        with_never_taken_branch(&program, &shape),
    );
}

#[test]
fn metatable_root_stage_refuses_a_deleted_assertion_block() {
    let stage = &METATABLE_ROOT;
    let program = emitted(stage);
    let shape = child(&program, stage);
    refused_at_first_dispatch(
        "metatable-root assert deletion",
        without_assert_block(&program, &shape),
    );
}

#[test]
fn metatable_read_stage_refuses_a_relocated_peer_allocation() {
    let stage = &METATABLE_READ;
    let program = emitted(stage);
    let shape = child(&program, stage);
    refused_at_first_dispatch(
        "metatable-read relocated peer",
        with_relocated_peer(&program, &shape),
    );
}

#[test]
fn settled_fresh_select_stage_refuses_a_rebound_peer_binding() {
    let stage = &SETTLED_FRESH_SELECT;
    let program = emitted(stage);
    let shape = child(&program, stage);
    refused_at_first_dispatch(
        "settled-fresh-select rebound peer",
        with_rebound_peer(&program, &shape),
    );
}

#[test]
fn settled_fresh_handoff_stage_refuses_a_never_taken_branch() {
    let stage = &SETTLED_FRESH_HANDOFF;
    let program = emitted(stage);
    let shape = child(&program, stage);
    refused_at_first_dispatch(
        "settled-fresh-handoff branch",
        with_never_taken_branch(&program, &shape),
    );
}

#[test]
fn child_metatable_write_stage_still_reaches_its_halt() {
    accepted_control(&CHILD_METATABLE_WRITE);
}

#[test]
fn metatable_root_stage_still_reaches_its_halt() {
    accepted_control(&METATABLE_ROOT);
}

#[test]
fn metatable_read_stage_still_reaches_its_halt() {
    accepted_control(&METATABLE_READ);
}

#[test]
fn settled_fresh_select_stage_still_reaches_its_halt() {
    accepted_control(&SETTLED_FRESH_SELECT);
}

#[test]
fn settled_fresh_handoff_stage_still_reaches_its_halt() {
    accepted_control(&SETTLED_FRESH_HANDOFF);
}
