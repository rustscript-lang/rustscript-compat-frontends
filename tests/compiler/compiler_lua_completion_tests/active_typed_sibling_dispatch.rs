//! Sequential dispatch of the last published typed head in one VM.
//!
//! A keeps the original two-item read port and the existing exclusive commit.
//! Its finalizer rewrites the receiver's real raw `__call` through the
//! existing heap write port while it executes. After A returns and its
//! three-slot frame is released, the parent continuation reads the single
//! remaining published head B, takes B's replacement closure through the
//! exact Core typed return, commits it with the same typed local, and executes
//! the parent's own second `CallValue(2)`. B performs one real collection in
//! its own body and then retires its own three roots; a later collection sees
//! B expired and the run reaches the real guest completion.
//!
//! The two controls are orthogonal:
//! - the original two-item reader sees the real one-item B and refuses it
//!   before any pop, flag write, or root-frame write (business RED);
//! - a raw `__call` replacement after B's successful read is refused by the
//!   exclusive commit before it pops or opens a root frame.

use vm::{Value, VmError, VmStatus};

use crate::heap::GuestClass;

use super::active_typed_callback_root_retirement::{take_retirement, token_borrows};
use super::{
    Arm, ArmRun, PublishedPrepareRecord, assert_resumed_call_site, heap_query, published_pending,
    published_prepared, published_slot_generation, run_arm, typed_callback_entries,
    userdata_callable_schema,
};

fn assert_halted(run: &ArmRun) {
    assert!(
        matches!(run.status, Ok(VmStatus::Halted)),
        "{}: the run must halt normally, got {:?}",
        run.arm.label(),
        run.status
    );
}

fn read_record(run: &ArmRun) -> &super::SiblingReadRecord {
    assert_eq!(
        run.witness.sibling_reads.len(),
        1,
        "{}: exactly one single-head read must run, saw {}",
        run.arm.label(),
        run.witness.sibling_reads.len()
    );
    &run.witness.sibling_reads[0]
}

fn swap_record(run: &ArmRun) -> &super::SiblingSwapRecord {
    assert_eq!(
        run.witness.sibling_swaps.len(),
        1,
        "{}: exactly one in-body raw __call write must run",
        run.arm.label()
    );
    &run.witness.sibling_swaps[0]
}

fn collect_record(run: &ArmRun) -> &super::SiblingCollectRecord {
    assert_eq!(
        run.witness.sibling_collects.len(),
        1,
        "{}: exactly one in-body collection must run",
        run.arm.label()
    );
    &run.witness.sibling_collects[0]
}

fn prepare(run: &ArmRun) -> PublishedPrepareRecord {
    published_prepared(run).clone()
}

fn assert_patch(run: &ArmRun) {
    // The one exact `produce` static is shared by both stages; its program
    // schema carries the exact callable return Core validates, and the same
    // typed local receives both stores.
    super::assert_producer_import(run);
    let patch = &run.patch;
    let typed_local = patch
        .typed_local
        .unwrap_or_else(|| panic!("{}: no sibling typed local", run.arm.label()));
    assert_eq!(
        patch.declared_schema,
        Some(userdata_callable_schema()),
        "{}: the shared typed local must declare the exact callable schema",
        run.arm.label()
    );
    assert!(
        patch.target_declared && patch.alternate_declared && patch.other_declared,
        "{}: all three real closures must carry their declared schemas",
        run.arm.label()
    );
    assert!(
        patch.sibling_swap_inside && patch.sibling_collect,
        "{}: both in-body host calls must be inserted",
        run.arm.label()
    );
    assert_eq!(
        patch.sibling_calls.len(),
        2,
        "{}: the parent must carry exactly two real dynamic calls",
        run.arm.label()
    );
    for (index, call) in patch.sibling_calls.iter().enumerate() {
        assert_eq!(
            call.argc,
            2,
            "{}: call {index} must be CallValue(2)",
            run.arm.label()
        );
        assert_eq!(
            call.typed_callee,
            typed_local,
            "{}: call {index} must use the same typed local",
            run.arm.label()
        );
        assert_eq!(
            call.written_callee,
            run.patch.parent_parameters[0],
            "{}: call {index} must retarget the written cb parameter",
            run.arm.label()
        );
        assert_eq!(
            call.arg_slots[0],
            run.patch.parent_parameters[5],
            "{}: call {index} must pass the receiver slot",
            run.arm.label()
        );
    }
    assert_eq!(
        patch.sibling_calls[0].arg_slots[1],
        run.patch.parent_parameters[6],
        "{}: the first call must pass A's typed token",
        run.arm.label()
    );
    assert_eq!(
        patch.sibling_calls[1].arg_slots[1],
        run.patch.parent_parameters[7],
        "{}: the second call must pass B's real token",
        run.arm.label()
    );
    assert!(
        patch.continuation_rewritten,
        "{}: the real lowered continuation must be retained",
        run.arm.label()
    );
}

/// The first stage keeps the original two-item witness and the existing
/// exclusive commit.
fn assert_a_stage(run: &ArmRun) {
    let prepared = prepare(run);
    assert_eq!(
        run.witness.producers.len(),
        1,
        "{}: only the A stage records a two-item ProducerRecord",
        run.arm.label()
    );
    let producer = &run.witness.producers[0];
    let expected_queue = vec![
        (
            u64::try_from(prepared.userdata_raw).expect("A token"),
            prepared.userdata.slot(),
            prepared.userdata.generation(),
        ),
        (
            u64::try_from(prepared.successor_raw).expect("B token"),
            prepared.successor.slot(),
            prepared.successor.generation(),
        ),
    ];
    assert_eq!(
        producer.userdata,
        prepared.userdata,
        "{}: A read the published head",
        run.arm.label()
    );
    assert_eq!(
        producer.raw_token,
        prepared.userdata_raw,
        "{}: A read the head's real token",
        run.arm.label()
    );
    assert_eq!(
        producer.metatable,
        prepared.finalizer_metatable,
        "{}: A read the shared finalizer metatable",
        run.arm.label()
    );
    assert_eq!(
        producer.receiver,
        prepared.receiver,
        "{}: A followed raw __gc to the issued receiver",
        run.arm.label()
    );
    assert!(
        producer.payload_is_head && producer.token_still_open,
        "{}: A's actual payload and token are the published head's",
        run.arm.label()
    );
    assert_eq!(
        producer.published_count,
        2,
        "{}: both owners are published for A",
        run.arm.label()
    );
    assert_eq!(
        producer.queue_len,
        2,
        "{}: both owners are queued for A",
        run.arm.label()
    );
    assert_eq!(
        producer.queue_before,
        expected_queue,
        "{}: A starts from A then B",
        run.arm.label()
    );
    assert_eq!(
        producer.queue_after,
        expected_queue,
        "{}: the two-item read port leaves A then B queued",
        run.arm.label()
    );
    assert_eq!(
        (producer.pending_before, producer.pending_after),
        ([true, true], [true, true]),
        "{}: both owners stay pending across A's read",
        run.arm.label()
    );
    assert_eq!(
        (producer.settled_before, producer.settled_after),
        ([false, false], [false, false]),
        "{}: neither owner is settled by A's read",
        run.arm.label()
    );
    assert_eq!(
        (producer.top_frame_before, producer.top_frame_after),
        (Some(prepared.root_frame), Some(prepared.root_frame)),
        "{}: A's read opens no root frame",
        run.arm.label()
    );
    let target = run.pick().chosen.clone();
    let target_arc = match &target {
        Value::Callable(arc) => arc,
        _ => panic!("{}: the fixture target is not callable", run.arm.label()),
    };
    assert_eq!(
        producer.returned_prototype,
        target_arc.prototype_id,
        "{}: A's read returned the target closure",
        run.arm.label()
    );

    assert_eq!(
        run.witness.commits.len(),
        2,
        "{}: both exclusive commits must run",
        run.arm.label()
    );
    let a_commit = &run.witness.commits[0];
    assert!(
        a_commit.payload_is_head && a_commit.weak_matches_callable,
        "{}: A's commit takes the head and its exact stored Arc",
        run.arm.label()
    );
    assert_eq!(
        a_commit.taken_userdata,
        Some(prepared.userdata),
        "{}: A's commit takes A",
        run.arm.label()
    );
    let (frame_a, roots_a) = a_commit
        .outcome
        .as_ref()
        .unwrap_or_else(|error| panic!("{}: A's commit refused: {error}", run.arm.label()));
    assert_eq!(
        *roots_a,
        3,
        "{}: A's commit writes three roots",
        run.arm.label()
    );
    assert_eq!(
        a_commit.action_closure,
        (
            prepared
                .call_closure
                .expect("the raw __call must exist")
                .domain(),
            prepared
                .call_closure
                .expect("the raw __call must exist")
                .slot(),
            prepared
                .call_closure
                .expect("the raw __call must exist")
                .generation(),
        ),
        "{}: A's commit roots the original target generation",
        run.arm.label()
    );
    let Value::Callable(a_callable) = &a_commit.callable else {
        panic!("{}: A's commit operand is not callable", run.arm.label());
    };
    assert!(
        std::sync::Arc::ptr_eq(a_callable, target_arc),
        "{}: A's commit operand is the exact target Arc",
        run.arm.label()
    );
    let _ = frame_a;
}

/// The first finalizer really rewrites the raw `__call` from its own body.
fn assert_swap_inside_a(run: &ArmRun) {
    let prepared = prepare(run);
    let swap = swap_record(run);
    let target = run.pick().chosen.clone();
    let alternate = run.pick().second.clone();
    let (Value::Callable(target_arc), Value::Callable(alternate_arc)) = (&target, &alternate)
    else {
        panic!(
            "{}: the fixture candidates are not callables",
            run.arm.label()
        );
    };
    assert_eq!(
        swap.receiver,
        prepared.receiver,
        "{}: the swap targets the issued receiver",
        run.arm.label()
    );
    assert_eq!(
        swap.metatable,
        prepared.receiver_metatable,
        "{}: the swap rewrites the receiver's own metatable",
        run.arm.label()
    );
    assert_eq!(
        swap.old_closure,
        prepared.call_closure,
        "{}: the swap replaces the original bound target generation",
        run.arm.label()
    );
    assert_ne!(
        swap.new_closure,
        prepared.call_closure.expect("bound target"),
        "{}: the swap installs a new closure generation",
        run.arm.label()
    );
    assert!(
        swap.arc_matches_alternate && swap.arc_matches_note,
        "{}: the installed Arc is the exact guest alternate Arc",
        run.arm.label()
    );
    assert_eq!(
        swap.executing_prototype,
        Some(target_arc.prototype_id),
        "{}: the swap ran inside the target finalizer, not the alternate",
        run.arm.label()
    );
    assert_eq!(
        swap.parent_prototype,
        run.mark("parent-enter").last_prototype,
        "{}: the replacement Arc came from the real suspended parent frame",
        run.arm.label()
    );
    assert!(
        swap.parent_parameter_slot.is_some(),
        "{}: the parent's own second parameter is the replacement slot",
        run.arm.label()
    );
    let alt = &run
        .witness
        .sibling_reads
        .first()
        .expect("the B read must follow the swap")
        .callable;
    assert!(
        std::sync::Weak::ptr_eq(
            alt.as_ref().expect("the B read callable"),
            &std::sync::Arc::downgrade(alternate_arc)
        ),
        "{}: B's read resolved the exact alternate Arc",
        run.arm.label()
    );
    assert_eq!(
        run.witness.sibling_reads[0].closure,
        Some(swap.new_closure),
        "{}: B's read resolved the generation the first finalizer installed",
        run.arm.label()
    );
}

/// The second stage reads the unique current head B, commits it with the same
/// typed local and the existing exclusive commit, and executes the second real
/// `CallValue(2)` into the replacement closure.
fn assert_b_stage(run: &ArmRun) {
    let prepared = prepare(run);
    let swap = swap_record(run);
    let read = read_record(run);
    assert_eq!(
        read.requested,
        prepared.successor,
        "{}: the continuation requested the fixture successor B",
        run.arm.label()
    );
    assert_eq!(
        read.requested_raw,
        prepared.successor_raw,
        "{}: the continuation requested B's real token",
        run.arm.label()
    );
    assert_eq!(
        read.payload,
        Some(prepared.successor),
        "{}: B's actual typed payload is B",
        run.arm.label()
    );
    assert_eq!(
        read.payload_raw,
        prepared.successor_raw,
        "{}: B's token names B",
        run.arm.label()
    );
    assert_eq!(
        read.actual_head,
        Some(prepared.successor),
        "{}: the unique current queue head is B",
        run.arm.label()
    );
    assert_eq!(
        read.actual_raw,
        Some(u64::try_from(prepared.successor_raw).expect("B token")),
        "{}: the current head's raw token is B's",
        run.arm.label()
    );
    assert_eq!(
        read.queue_before.len(),
        1,
        "{}: the queue has exactly one owner at B's read",
        run.arm.label()
    );
    assert_eq!(
        read.queue_after,
        read.queue_before,
        "{}: B's read does not move the queue",
        run.arm.label()
    );
    assert_eq!(
        (read.top_before, read.top_after),
        (Some(prepared.root_frame), Some(prepared.root_frame)),
        "{}: B's read starts and ends on the released A frame",
        run.arm.label()
    );
    assert_eq!(
        (read.pending_before, read.pending_after),
        (Some(true), Some(true)),
        "{}: B stays pending across its read",
        run.arm.label()
    );
    assert_eq!(
        (read.settled_before, read.settled_after),
        (Some(false), Some(false)),
        "{}: B is unsettled across its read",
        run.arm.label()
    );
    assert!(
        read.receiver_is_issued && read.receiver_class == GuestClass::Table(prepared.receiver),
        "{}: B's receiver operand is the exact issued carrier",
        run.arm.label()
    );
    assert_eq!(
        read.metatable,
        Some(prepared.finalizer_metatable),
        "{}: B keeps the shared finalizer metatable",
        run.arm.label()
    );
    assert_eq!(
        read.published_count,
        Some(1),
        "{}: exactly one owner remains published",
        run.arm.label()
    );
    assert!(
        read.read_error.is_none() && read.old_reader_error.is_none(),
        "{}: the single-head read succeeded",
        run.arm.label()
    );

    let b_commit = &run.witness.commits[1];
    assert!(
        b_commit.payload_is_head && b_commit.weak_matches_callable,
        "{}: B's commit takes the head and the exact read Arc",
        run.arm.label()
    );
    let alternate = run.pick().second.clone();
    let Value::Callable(alternate_arc) = &alternate else {
        panic!(
            "{}: the alternate candidate is not callable",
            run.arm.label()
        );
    };
    let Value::Callable(b_callable) = &b_commit.callable else {
        panic!("{}: B's commit operand is not callable", run.arm.label());
    };
    assert!(
        std::sync::Arc::ptr_eq(b_callable, alternate_arc),
        "{}: B's commit operand is the exact alternate Arc",
        run.arm.label()
    );
    assert!(
        std::sync::Weak::ptr_eq(
            read.callable.as_ref().expect("the B read Weak"),
            &std::sync::Arc::downgrade(alternate_arc)
        ),
        "{}: B's single-head read Weak names the exact alternate Arc",
        run.arm.label()
    );
    assert_eq!(
        b_commit.token_raw,
        prepared.successor_raw,
        "{}: B's commit uses B's real token",
        run.arm.label()
    );
    assert_eq!(
        b_commit.taken_userdata,
        Some(prepared.successor),
        "{}: B's commit takes B",
        run.arm.label()
    );
    assert_eq!(
        b_commit.action_closure,
        (
            swap.new_closure.domain(),
            swap.new_closure.slot(),
            swap.new_closure.generation(),
        ),
        "{}: B's commit re-read the replacement generation",
        run.arm.label()
    );
    assert_eq!(
        b_commit.receiver_class,
        GuestClass::Table(prepared.receiver),
        "{}: B's commit receiver is the issued carrier",
        run.arm.label()
    );
    let (frame_b, roots_b) = b_commit
        .outcome
        .as_ref()
        .unwrap_or_else(|error| panic!("{}: B's commit refused: {error}", run.arm.label()));
    assert_eq!(
        *roots_b,
        3,
        "{}: B's commit writes its own three roots",
        run.arm.label()
    );

    // Both real CallValue(2) instructions have their own site and parent
    // continuation. The function asserts exactly one matching site each.
    let (return_ip_a, caller_a) = assert_resumed_call_site(run, "target-enter");
    let (return_ip_b, caller_b) = assert_resumed_call_site(run, "alternate-enter");
    assert_ne!(
        return_ip_a,
        return_ip_b,
        "{}: the two stages resume at different instruction positions",
        run.arm.label()
    );
    assert_eq!(
        (caller_a, caller_b),
        (
            run.mark("parent-enter").last_prototype.unwrap(),
            run.mark("parent-enter").last_prototype.unwrap()
        ),
        "{}: both calls are owned by the same parent prototype",
        run.arm.label()
    );
    assert_eq!(
        run.mark("parent-after").frame_len,
        run.mark("parent-enter").frame_len,
        "{}: the parent resumes at its own depth after the first call",
        run.arm.label()
    );
    assert_eq!(
        run.mark("parent-after-b").frame_len,
        run.mark("parent-enter").frame_len,
        "{}: the parent resumes at its own depth after the second call",
        run.arm.label()
    );
    let parent_sites: Vec<_> = run
        .call_sites
        .iter()
        .filter(|site| site.owner == run.mark("parent-enter").last_prototype && site.argc == 2)
        .collect();
    assert_eq!(
        parent_sites.len(),
        2,
        "{}: the parent owns exactly two compiled CallValue(2) sites",
        run.arm.label()
    );
    let site_a = parent_sites
        .iter()
        .find(|site| site.return_ip == return_ip_a)
        .unwrap_or_else(|| {
            panic!(
                "{}: no call site resumes at A's continuation",
                run.arm.label()
            )
        });
    let site_b = parent_sites
        .iter()
        .find(|site| site.return_ip == return_ip_b)
        .unwrap_or_else(|| {
            panic!(
                "{}: no call site resumes at B's continuation",
                run.arm.label()
            )
        });
    assert!(
        site_a.ip < site_b.ip,
        "{}: the first stage's instruction precedes the second stage's",
        run.arm.label()
    );

    let target = run.pick().chosen.clone();
    let target_prototype = match &target {
        Value::Callable(arc) => arc.prototype_id,
        _ => panic!("{}: target not callable", run.arm.label()),
    };
    let alternate_prototype = alternate_arc.prototype_id;
    let callees: Vec<_> = run
        .witness
        .marks
        .iter()
        .filter_map(|mark| mark.callee.as_ref())
        .collect();
    assert_eq!(
        callees.len(),
        2,
        "{}: exactly two finalizer frames entered",
        run.arm.label()
    );
    assert_eq!(
        callees[0].prototype_id,
        target_prototype,
        "{}: the first entered frame is the target",
        run.arm.label()
    );
    assert_eq!(
        callees[1].prototype_id,
        alternate_prototype,
        "{}: the second entered frame is the alternate",
        run.arm.label()
    );
    for (index, callee) in callees.iter().enumerate() {
        assert_eq!(
            callee.parameter_slots.len(),
            2,
            "{}: callee {index} declares two formal slots",
            run.arm.label()
        );
        assert_eq!(
            callee.parameter_values.len(),
            2,
            "{}: callee {index} has two real formals",
            run.arm.label()
        );
        assert_eq!(
            callee.parameter_values[0]
                .as_ref()
                .map(|value| match value {
                    Value::Array(items) => items.iter().all(|v| matches!(v, Value::Int(_))),
                    _ => false,
                }),
            Some(true),
            "{}: callee {index} received the issued Array<Int> carrier",
            run.arm.label()
        );
        assert_eq!(
            callee.parameter_values[1],
            Some(Value::Int(if index == 0 {
                prepared.userdata_raw
            } else {
                prepared.successor_raw
            })),
            "{}: callee {index} received its own real typed token",
            run.arm.label()
        );
    }
    assert_eq!(
        callees[1].token.parts,
        (
            prepared.successor.domain(),
            prepared.successor.slot(),
            prepared.successor.generation(),
        ),
        "{}: B's formal token borrows B",
        run.arm.label()
    );
    assert_eq!(
        callees[1].token.rebound_parts,
        callees[1].token.parts,
        "{}: the heap borrow names the same B payload",
        run.arm.label()
    );
    let _ = (frame_b, alternate_prototype);
}

/// B really collects inside its own body: the old A generation expires, the
/// running B/receiver survive, and B's three roots stay intact.
fn assert_collect_inside_b(run: &ArmRun) {
    let prepared = prepare(run);
    let swap = swap_record(run);
    let record = collect_record(run);
    let b_commit = &run.witness.commits[1];
    let frame_b = b_commit.outcome.as_ref().expect("B commit").0;
    assert_eq!(
        record.frame,
        frame_b,
        "{}: the collection runs inside the B commit frame",
        run.arm.label()
    );
    assert_eq!(
        record.top,
        Some(frame_b),
        "{}: the B commit frame is still the top root frame",
        run.arm.label()
    );
    assert_eq!(
        record.queue_len,
        0,
        "{}: both published owners were committed before the collection",
        run.arm.label()
    );
    assert_eq!(
        record.published_count,
        0,
        "{}: no owner remains published",
        run.arm.label()
    );
    assert!(
        !record.orphan_rooted,
        "{}: the independent weak orphan is not rooted",
        run.arm.label()
    );
    assert_ne!(
        record.orphan,
        record.weak_table,
        "{}: the orphan and its weak witness are distinct tables",
        run.arm.label()
    );
    assert!(
        record.orphan != prepared.weak_table
            && record.orphan != prepared.receiver
            && record.orphan != prepared.sentinel
            && record.weak_table != prepared.weak_table,
        "{}: the in-body orphan and weak witness are fresh tables",
        run.arm.label()
    );
    assert_eq!(
        (
            record.roots_before,
            record.roots_after_create,
            record.roots_after_clear
        ),
        (
            record.roots_before,
            record.roots_before,
            record.roots_before
        ),
        "{}: the collection pass does not change the root count",
        run.arm.label()
    );
    assert_eq!(
        record.collections_after,
        record.collections_before + 1,
        "{}: exactly one real collection runs inside B",
        run.arm.label()
    );
    assert!(
        record.weak_cleared && record.orphan_dead,
        "{}: the real collection clears the independent weak orphan",
        run.arm.label()
    );

    assert!(
        record.a_alive_before,
        "{}: A is still alive before the in-body collection",
        run.arm.label()
    );
    assert!(
        !record.a_alive_after,
        "{}: the old A generation is collected inside B",
        run.arm.label()
    );
    assert_eq!(
        record.a_generation_before,
        prepared.userdata.generation(),
        "{}: A's slot starts at its prepared generation",
        run.arm.label()
    );
    assert_eq!(
        record.a_generation_after,
        prepared.userdata.generation() + 1,
        "{}: A's slot advances exactly one generation",
        run.arm.label()
    );
    assert!(
        record.a_token_open_before && !record.a_token_open_after,
        "{}: A's typed token is retired by the in-body collection",
        run.arm.label()
    );

    assert!(
        record.b_alive && record.b_token_open,
        "{}: the running B and its typed token stay alive",
        run.arm.label()
    );
    assert_eq!(
        record.b_generation,
        prepared.successor.generation(),
        "{}: the running B keeps its generation",
        run.arm.label()
    );
    assert!(
        record.receiver_alive && record.sentinel_alive,
        "{}: the rooted receiver and independent sentinel stay alive",
        run.arm.label()
    );
    assert_eq!(
        record.frame_userdata,
        Some(prepared.successor),
        "{}: B's frame still roots B",
        run.arm.label()
    );
    assert_eq!(
        record.frame_closure,
        Some(swap.new_closure),
        "{}: B's frame still roots the replacement closure",
        run.arm.label()
    );
    assert_eq!(
        record.frame_receiver,
        Some(prepared.receiver),
        "{}: B's frame still roots the issued receiver",
        run.arm.label()
    );
}

#[test]
fn sibling_dispatch_executes_the_last_published_head_after_the_first_retires() {
    let mut run = run_arm(Arm::SiblingDispatch);
    run.assert_fuel();
    assert_halted(&run);
    assert_eq!(
        run.labels(),
        [
            "parent-enter",
            "target-enter",
            "parent-after",
            "alternate-enter",
            "parent-after-b",
            "done"
        ],
        "sibling: the replacement finalizer must run through the parent's own second call"
    );
    assert_patch(&run);
    let entry_order: Vec<&str> = run
        .witness
        .entries
        .iter()
        .map(|entry| entry.label.as_str())
        .collect();
    assert_eq!(
        entry_order,
        [
            "chunk-mode",
            "parent-enter",
            "producer-enter",
            "precommit-admit-enter",
            "published-commit-enter",
            "target-enter",
            "swap-inside-enter",
            "parent-after",
            "producer-enter",
            "published-commit-enter",
            "alternate-enter",
            "collect-b-enter",
            "parent-after-b",
            "done",
        ],
        "sibling: the host-call order must be A read/commit/call/retire, then B read/commit/call/collect/retire"
    );
    assert_a_stage(&run);
    assert_swap_inside_a(&run);
    assert_b_stage(&run);
    assert_collect_inside_b(&run);

    let prepared = prepare(&run);
    let b_commit = run.witness.commits[1].clone();
    let frame_b = b_commit.outcome.as_ref().expect("B commit").0;
    let values = run
        .exit()
        .unwrap_or_else(|| panic!("sibling: no guest completion, got {:?}", run.status));
    assert_eq!(
        values.len(),
        3,
        "sibling: [true] plus the parent result and receiver"
    );
    assert_eq!(values[0], Value::Bool(true));
    assert_eq!(values[1], Value::Bool(true));
    assert!(
        matches!(&values[2], Value::Array(items)
            if matches!(run.witness.issued_table.as_ref(), Some(Value::Array(issued))
                if std::sync::Arc::ptr_eq(items, issued))),
        "sibling: the chunk returns the exact issued receiver carrier"
    );
    assert_eq!(
        run.witness.call_result,
        Some(Value::Bool(true)),
        "sibling: the second compiled CallValue stored the alternate's Bool return"
    );
    assert!(
        run.witness.host_true_beside_call,
        "sibling: a host true must still sit beside the second call result"
    );
    let scope = take_retirement(&mut run);
    assert_eq!(
        scope.retires.len(),
        2,
        "sibling: A and B must each retire exactly once"
    );
    let a_exit = &scope.retires[0];
    let b_exit = &scope.retires[1];
    assert_eq!(
        a_exit.expected_userdata, prepared.userdata,
        "sibling: the first retire releases A's commit"
    );
    assert_eq!(
        b_exit.expected_userdata, prepared.successor,
        "sibling: the second retire releases B's commit"
    );
    assert_eq!(
        a_exit.prepare_frame, prepared.root_frame,
        "sibling: A's retire reveals the prepare frame"
    );
    assert_eq!(
        (a_exit.top_before, a_exit.top_after),
        (a_exit.frame, prepared.root_frame),
        "sibling: A's retire only drops A's three-slot frame"
    );
    assert_eq!(
        b_exit.frame, frame_b,
        "sibling: the second retire drops the B commit's frame"
    );
    assert_eq!(
        (b_exit.top_before, b_exit.top_after),
        (frame_b, prepared.root_frame),
        "sibling: B's retire only drops B's three-slot frame"
    );
    for exit in [a_exit, b_exit] {
        assert_eq!(
            exit.roots_after,
            exit.roots_before - 3,
            "sibling: each retire shortens the root vector by exactly its three slots"
        );
        assert_eq!(
            exit.collections_before, exit.collections_after,
            "sibling: retire does not collect"
        );
        assert_eq!(
            exit.scan_before, exit.scan_after,
            "sibling: retire does not advance a scan"
        );
        assert!(!exit.tail_before && !exit.tail_after);
        assert!(!exit.mark_before && !exit.mark_after);
        assert!(
            exit.token_open_before,
            "sibling: the commit's token must still borrow before retire"
        );
        assert!(
            exit.stale_userdata && exit.stale_closure && exit.stale_receiver,
            "sibling: the retired frame's three roots are stale"
        );
        assert_eq!(
            (exit.weak_before, exit.receiver_before, exit.sentinel_before),
            (prepared.weak_table, prepared.receiver, prepared.sentinel),
            "sibling: the prepare frame's independent roots stay exact"
        );
        assert_eq!(
            (exit.weak_after, exit.receiver_after, exit.sentinel_after),
            (exit.weak_before, exit.receiver_before, exit.sentinel_before),
            "sibling: retire does not change the prepare frame's independent roots"
        );
    }
    let sweep = scope
        .sweep
        .as_ref()
        .unwrap_or_else(|| panic!("sibling: the final guest collection must run"));
    assert_eq!(
        sweep.collections_after,
        sweep.collections_before + 1,
        "sibling: the final guest collection is one real collection"
    );
    assert!(
        sweep.weak_cleared && sweep.orphan_dead && sweep.prepare_key_still_null,
        "sibling: the final collection clears its independent weak orphan"
    );
    assert!(
        !sweep.successor_alive && !sweep.successor_token_open,
        "sibling: after B's retire the final collection expires B"
    );
    assert_eq!(
        sweep.successor_generation,
        prepared.successor.generation() + 1,
        "sibling: B's slot advances exactly one generation after its retire"
    );
    assert!(
        sweep.receiver_alive,
        "sibling: the prepare frame's receiver root survives the final collection"
    );
    assert_eq!(
        sweep.queue_len, 0,
        "sibling: no owner is left queued after the final collection"
    );

    assert_eq!(
        heap_query(&mut run.vm, |heap| Ok(heap.current_frame())),
        Some(prepared.root_frame),
        "sibling: the outer prepare frame must remain top after the run"
    );
    assert!(
        published_pending(&mut run).is_empty(),
        "sibling: the pending queue is empty after both commits"
    );
    assert_eq!(
        published_slot_generation(&mut run, prepared.successor),
        prepared.successor.generation() + 1,
        "sibling: B's final generation is observable after the run"
    );
    assert!(
        !token_borrows(&mut run, prepared.successor_raw),
        "sibling: B's real token is closed after the final collection"
    );

    // The finalizer ran exactly twice, each prototype once, and the last
    // collection re-entered neither. This is the anti-reentry evidence: no
    // third typed callback entry exists and the alternate marker is unique.
    let all_entries = typed_callback_entries(&run);
    let entries: Vec<_> = all_entries
        .iter()
        .copied()
        .filter(|entry| entry.label == "target-enter" || entry.label == "alternate-enter")
        .collect();
    assert_eq!(
        entries.len(),
        2,
        "sibling: exactly two finalizer entries, saw {:?}",
        run.witness.entries
    );
    let swap_entries: Vec<_> = all_entries
        .iter()
        .copied()
        .filter(|entry| entry.label == super::SWAP_INSIDE_ENTRY_LABEL)
        .collect();
    let collect_entries: Vec<_> = all_entries
        .iter()
        .copied()
        .filter(|entry| entry.label == super::COLLECT_B_ENTRY_LABEL)
        .collect();
    assert_eq!(
        (swap_entries.len(), collect_entries.len()),
        (1, 1),
        "sibling: each in-body host call runs once in its own finalizer frame"
    );
    let alternate = run.pick().second.clone();
    let alternate_id = match &alternate {
        Value::Callable(arc) => arc.prototype_id,
        _ => panic!("sibling: alternate not callable"),
    };
    let target = run.pick().chosen.clone();
    let target_id = match &target {
        Value::Callable(arc) => arc.prototype_id,
        _ => panic!("sibling: target not callable"),
    };
    assert_eq!(
        (entries[0].prototype_id, entries[1].prototype_id),
        (Some(target_id), Some(alternate_id)),
        "sibling: the two entries are the target then the alternate"
    );
    assert_eq!(
        (
            swap_entries[0].prototype_id,
            collect_entries[0].prototype_id
        ),
        (Some(target_id), Some(alternate_id)),
        "sibling: each in-body call runs under its own finalizer prototype"
    );
    assert_eq!(
        (
            swap_entries[0].frame_len,
            collect_entries[0].frame_len,
            entries[0].frame_len
        ),
        (
            entries[0].frame_len,
            entries[1].frame_len,
            entries[0].frame_len
        ),
        "sibling: the in-body calls share their finalizer's real frame depth"
    );
    assert_eq!(
        (entries[0].label.as_str(), entries[1].label.as_str()),
        ("target-enter", "alternate-enter"),
        "sibling: each entry is the closure's own first marker"
    );
    assert_eq!(
        run.labels()
            .iter()
            .filter(|label| **label == "alternate-enter")
            .count(),
        1,
        "sibling: the replacement finalizer must not re-enter"
    );
}

#[test]
fn old_two_item_reader_refuses_the_real_single_head_b_without_mutating_it() {
    let mut run = run_arm(Arm::SiblingOldReaderRefused);
    match &run.status {
        Err(VmError::HostError(message)) => {
            assert!(
                message
                    .contains("lua typed published head read requires exactly two queued owners"),
                "old-reader-red: the refusal must be the original two-item check, got {message}"
            );
        }
        other => panic!("old-reader-red: expected the original reader's refusal, got {other:?}"),
    }
    assert_eq!(
        run.labels(),
        ["parent-enter", "target-enter", "parent-after"],
        "old-reader-red: B must never enter a frame"
    );
    let prepared = prepare(&run);
    let read = read_record(&run);
    assert_eq!(
        read.requested, prepared.successor,
        "old-reader-red: the reader was asked for the real B"
    );
    assert_eq!(
        read.payload,
        Some(prepared.successor),
        "old-reader-red: the actual typed payload is B"
    );
    assert_eq!(
        read.queue_before,
        vec![(
            u64::try_from(prepared.successor_raw).expect("B token"),
            prepared.successor.slot(),
            prepared.successor.generation(),
        )],
        "old-reader-red: the real queue is the single owner B"
    );
    assert_eq!(
        read.queue_after, read.queue_before,
        "old-reader-red: the refused read does not move the queue"
    );
    assert_eq!(
        (read.pending_before, read.pending_after),
        (Some(true), Some(true)),
        "old-reader-red: B stays pending"
    );
    assert_eq!(
        (read.settled_before, read.settled_after),
        (Some(false), Some(false)),
        "old-reader-red: B stays unsettled"
    );
    assert_eq!(
        (read.top_before, read.top_after),
        (Some(prepared.root_frame), Some(prepared.root_frame)),
        "old-reader-red: the refused read opens no root frame"
    );
    assert!(
        read.actual_head.is_none() && read.actual_raw.is_none(),
        "old-reader-red: the old reader returned no credential"
    );
    let error = read
        .old_reader_error
        .as_ref()
        .expect("old-reader-red: the exact refusal must be recorded");
    assert!(
        error.contains("requires exactly two queued owners"),
        "old-reader-red: recorded refusal {error}"
    );

    assert_eq!(
        run.witness.commits.len(),
        1,
        "old-reader-red: only A's commit may run"
    );
    let a_commit = &run.witness.commits[0];
    let frame_a = a_commit.outcome.as_ref().expect("A commit").0;
    assert_eq!(
        a_commit.taken_userdata,
        Some(prepared.userdata),
        "old-reader-red: A's commit ran first"
    );

    let scope = take_retirement(&mut run);
    assert_eq!(
        scope.retires.len(),
        1,
        "old-reader-red: A's retire ran before the refusal"
    );
    assert_eq!(scope.retires[0].frame, frame_a);
    assert_eq!(
        scope.retires[0].expected_userdata, prepared.userdata,
        "old-reader-red: the first retire is A's"
    );
    assert!(
        scope.sweep.is_none(),
        "old-reader-red: the guest path never reaches the final collection"
    );

    assert_eq!(
        published_pending(&mut run),
        vec![(
            u64::try_from(prepared.successor_raw).expect("B token"),
            prepared.successor.slot(),
            prepared.successor.generation(),
        )],
        "old-reader-red: B is still the pending head"
    );
    assert_eq!(
        heap_query(&mut run.vm, |heap| Ok(heap.current_frame())),
        Some(prepared.root_frame),
        "old-reader-red: the released A frame leaves the prepare frame top"
    );
    assert_eq!(
        heap_query(&mut run.vm, |heap| Ok(heap.stats().root_slots)),
        scope.retires[0].roots_after,
        "old-reader-red: the refused read writes no root"
    );
    assert!(
        published_slot_generation(&mut run, prepared.successor) == prepared.successor.generation(),
        "old-reader-red: B's generation is unchanged"
    );
    assert!(
        token_borrows(&mut run, prepared.successor_raw),
        "old-reader-red: B's real token still borrows"
    );
    assert!(
        run.witness.sibling_collects.is_empty(),
        "old-reader-red: B's in-body collection never runs"
    );
}

#[test]
fn post_read_replacement_is_refused_before_the_commit_pops_or_opens_a_frame() {
    let mut run = run_arm(Arm::SiblingPostReadReplaced);
    match &run.status {
        Err(VmError::HostError(message)) => assert!(
            message.contains("typed published commit refused: TokenMismatch"),
            "post-read-replaced: expected the exclusive commit's Arc refusal, got {message}"
        ),
        other => panic!("post-read-replaced: expected a commit refusal, got {other:?}"),
    }
    assert_eq!(
        run.labels(),
        ["parent-enter", "target-enter", "parent-after"],
        "post-read-replaced: B must never enter a frame"
    );
    let prepared = prepare(&run);
    let read_head = read_record(&run).actual_head;
    let read_closure = read_record(&run).closure;
    let swap_closure = swap_record(&run).new_closure;
    let swap_old = swap_record(&run).old_closure;
    assert_eq!(
        read_head,
        Some(prepared.successor),
        "post-read-replaced: the read really saw B before the replacement"
    );
    assert_eq!(
        read_closure,
        Some(swap_closure),
        "post-read-replaced: the read resolved the pre-replacement generation"
    );
    assert_ne!(
        swap_old,
        Some(swap_closure),
        "post-read-replaced: the in-body write installed a new generation"
    );

    assert_eq!(
        run.witness.commits.len(),
        2,
        "post-read-replaced: the second exclusive commit must be attempted"
    );
    let a_commit = &run.witness.commits[0];
    let frame_a = a_commit.outcome.as_ref().expect("A commit").0;
    assert!(
        a_commit.outcome.is_ok() && a_commit.taken_userdata == Some(prepared.userdata),
        "post-read-replaced: A's commit succeeded first"
    );
    let b_attempt = &run.witness.commits[1];
    assert_eq!(
        b_attempt.outcome,
        Err("TokenMismatch".to_string()),
        "post-read-replaced: the exclusive commit must refuse the stale Arc"
    );
    assert!(
        b_attempt.payload_is_head,
        "post-read-replaced: B was still the head at the attempted commit"
    );
    assert!(
        !b_attempt.weak_matches_callable,
        "post-read-replaced: the committed operand no longer matches the live raw edge"
    );
    assert_eq!(
        b_attempt.taken_userdata, None,
        "post-read-replaced: the refused commit takes nothing"
    );
    let edge = heap_query(&mut run.vm, |heap| {
        heap.named_closure_edge(prepared.receiver_metatable, "__call")
    });
    assert_eq!(
        b_attempt.action_closure,
        (edge.domain(), edge.slot(), edge.generation()),
        "post-read-replaced: the commit re-read the post-read replacement generation"
    );
    assert_ne!(
        b_attempt.action_closure,
        (
            swap_closure.domain(),
            swap_closure.slot(),
            swap_closure.generation(),
        ),
        "post-read-replaced: the live edge is no longer the generation the read resolved"
    );

    let scope = take_retirement(&mut run);
    assert_eq!(scope.retires.len(), 1, "post-read-replaced: only A retired");
    assert_eq!(scope.retires[0].frame, frame_a);
    assert_eq!(
        scope.retires[0].expected_userdata, prepared.userdata,
        "post-read-replaced: the retire is A's"
    );
    assert!(
        scope.sweep.is_none(),
        "post-read-replaced: the guest path never reaches the final collection"
    );

    assert_eq!(
        published_pending(&mut run),
        vec![(
            u64::try_from(prepared.successor_raw).expect("B token"),
            prepared.successor.slot(),
            prepared.successor.generation(),
        )],
        "post-read-replaced: B must stay the unique pending head"
    );
    assert!(
        published_slot_generation(&mut run, prepared.successor) == prepared.successor.generation(),
        "post-read-replaced: B's generation is unchanged"
    );
    assert!(
        token_borrows(&mut run, prepared.successor_raw),
        "post-read-replaced: B's token stays open"
    );
    assert_eq!(
        heap_query(&mut run.vm, |heap| Ok(heap.current_frame())),
        Some(prepared.root_frame),
        "post-read-replaced: the refusal opens no B root frame"
    );
    assert_eq!(
        heap_query(&mut run.vm, |heap| Ok(heap.stats().root_slots)),
        scope.retires[0].roots_after,
        "post-read-replaced: the refusal writes no root"
    );
    assert!(
        run.witness.sibling_collects.is_empty(),
        "post-read-replaced: B's in-body collection never runs"
    );
}
