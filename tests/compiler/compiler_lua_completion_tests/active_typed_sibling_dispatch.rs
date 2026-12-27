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
//! The receiver identity checks in this file use `Arc::ptr_eq` against the
//! exact array Arc `tick` issued, for both the A and B subframe receiver
//! parameters. They are not content or type comparisons. The in-body
//! collection also reads back the receiver's metatable, its raw `__call`
//! generation, the stored callable `Weak`, and the issued carrier Arc after
//! the real collection, so the exclusive subgraph reachable only through the
//! receiver is proven readable and identity-equal without adding a root.
//!
//! Two non-overlapping contrasts run the same B stage:
//! - retain A's original three-slot frame across B's identical in-body
//!   collection (A alive, B alive; B's exit reveals A; A's later exact retire
//!   is followed by the real collection that releases it);
//! - retire A normally but omit B's in-body collection entirely. B still
//!   enters, still issues its one shared weak orphan, and still runs its own
//!   second dynamic call; only the in-body collector is dropped.
//!
//! All three successful arms issue that one shared weak orphan at the same
//! position of the same B body, before the optional in-body collection: one
//! fresh self-cycle table at B's own frame top, named only by a weak edge in
//! the prepare frame's own weak-value table under one independent key. No
//! root, marker, `Arc` clone, or later allocation stands in for it. In the two
//! positive arms the same body's one real collection consumes that exact
//! record, clears that weak edge, and expires the original generation inside
//! B; the later sweep samples the same handle already cleared. Only the
//! omission arm keeps the edge intact across B's return, and its later sweep
//! observes the same handle alive and unrooted with no collection in between,
//! then clears that edge and expires that generation.
//!
//! The two controls are orthogonal and sample the live state separately
//! before and after each call (top frame, root-slot count, real queue head, B
//! pending/settled/generation/token): the original two-item reader sees the
//! real one-item B and refuses it before any pop, flag write, or root-frame
//! write (business RED); a raw `__call` replacement after B's successful read
//! is recorded as its own real heap write and refused by the exclusive commit
//! before it pops or opens a root frame.

use vm::vm::VmFrameContinuation;
use vm::{OpCode, Value, VmError, VmStatus, VmYieldReason};

use crate::heap::{GuestClass, RootFrameId};

use super::active_typed_callback_root_retirement::{SweepRecord, take_retirement, token_borrows};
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

fn post_read_swap_record(run: &ArmRun) -> &super::SiblingPostReadSwapRecord {
    assert_eq!(
        run.witness.sibling_post_read_swaps.len(),
        1,
        "{}: exactly one post-read raw __call write must run",
        run.arm.label()
    );
    &run.witness.sibling_post_read_swaps[0]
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

/// The one shared weak orphan the last published B body issues.
fn body_weak_record(run: &ArmRun) -> &super::SiblingBodyWeakRecord {
    assert_eq!(
        run.witness.sibling_body_weaks.len(),
        1,
        "{}: B's body must issue exactly one shared weak orphan",
        run.arm.label()
    );
    &run.witness.sibling_body_weaks[0]
}

/// B's body issues the shared weak orphan at the same tail position in all
/// three successful arms. It is written into the prepare frame's own
/// weak-value table under one independent key, so only that weak edge and no
/// root names it once B returns.
fn assert_body_weak_issued_inside_b(run: &ArmRun) {
    let prepared = prepare(run);
    let record = body_weak_record(run);
    let frame_b = run.witness.commits[1].outcome.as_ref().expect("B commit").0;
    assert_eq!(
        record.frame,
        frame_b,
        "{}: the shared weak orphan is issued inside the B commit frame",
        run.arm.label()
    );
    assert_eq!(
        record.top,
        Some(frame_b),
        "{}: the B commit frame is still the top root frame at issue",
        run.arm.label()
    );
    assert_eq!(
        record.weak_table,
        prepared.weak_table,
        "{}: the orphan reuses the one prepare-frame weak-value table",
        run.arm.label()
    );
    assert_eq!(
        record.weak_key,
        super::SIBLING_ORPHAN_KEY,
        "{}: the orphan occupies one independent weak key",
        run.arm.label()
    );
    assert_eq!(
        (record.orphan_slot, record.orphan_generation),
        (record.orphan.slot(), record.orphan.generation()),
        "{}: the record keeps the orphan's full slot and generation",
        run.arm.label()
    );
    assert!(
        record.weak_matches,
        "{}: the weak edge stores the same issued table identity",
        run.arm.label()
    );
    assert!(
        record.alive,
        "{}: the issued orphan is alive inside B",
        run.arm.label()
    );
    assert!(
        !record.rooted,
        "{}: the issued orphan is not entered into any root frame",
        run.arm.label()
    );
    assert_eq!(
        record.roots_after,
        record.roots_before,
        "{}: issuing the shared orphan writes no root slot",
        run.arm.label()
    );
    assert!(
        record.prepare_weak_rooted,
        "{}: the shared weak container is rooted by the prepare frame, not by this body",
        run.arm.label()
    );
    assert!(
        record.orphan != prepared.weak_table
            && record.orphan != prepared.receiver
            && record.orphan != prepared.sentinel
            && record.orphan != prepared.receiver_child,
        "{}: the shared orphan is a fresh issued table",
        run.arm.label()
    );
    if let Some(collect) = run.witness.sibling_collects.first() {
        assert_eq!(
            record.orphan,
            collect.orphan,
            "{}: the in-body collector consumes the same shared orphan this body issued",
            run.arm.label()
        );
        assert_eq!(
            record.weak_table,
            collect.weak_table,
            "{}: the in-body collector consumes the same shared weak table and key",
            run.arm.label()
        );
    }
}

/// The same shared weak orphan is observed at the one real later sweep.
///
/// When B collected inside its own body (`collected_inside_b`), that one
/// collection already cleared the original weak edge and expired the original
/// generation; the later sweep must see exactly that and must not replace it.
/// When B omitted its in-body collection, the sweep samples the same original
/// handle alive and weakly reachable with no collection since the issue, then
/// clears that edge and expires that generation itself.
fn assert_body_weak_swept(
    sweep: &SweepRecord,
    body: &super::SiblingBodyWeakRecord,
    collected_inside_b: bool,
) {
    let before = sweep
        .body_orphan_before
        .as_ref()
        .unwrap_or_else(|| panic!("the later sweep must observe the shared weak orphan"));
    let after = sweep.body_orphan_after.as_ref().unwrap_or_else(|| {
        panic!("the later sweep must observe the shared weak orphan after it collects")
    });
    assert_eq!(
        before.handle, body.orphan,
        "the later sweep samples the same original handle B issued"
    );
    assert_eq!(
        (before.handle.slot(), before.handle.generation()),
        (body.orphan_slot, body.orphan_generation),
        "the original slot and generation are unchanged across B's return"
    );
    assert_eq!(
        (before.weak_table, before.weak_key),
        (body.weak_table, body.weak_key),
        "the same weak container and key hold the edge"
    );
    assert!(
        !before.rooted,
        "the shared orphan is never rooted outside B"
    );
    assert!(
        before.prepare_weak_rooted,
        "the shared weak container is still the prepare frame's own root"
    );
    assert_ne!(
        sweep.orphan, body.orphan,
        "the sweep's own new orphan is a separate table, never a substitute for B's"
    );
    if collected_inside_b {
        assert!(
            before.weak_cleared && !before.weak_matches,
            "B's in-body collection already cleared the shared weak edge"
        );
        assert!(
            !before.alive && !before.slot_matches,
            "B's in-body collection already expired the original generation"
        );
        assert_eq!(
            before.collections_before,
            before.collections_at_issue + 1,
            "exactly one collection (B's own) ran between the issue and the sweep"
        );
        assert!(
            after.weak_cleared && !after.alive,
            "the later sweep leaves the already-cleared edge and generation alone"
        );
        // A positive arm does not require the old generation to stay live or
        // the later generation to stay fixed; only that the original handle
        // is not live.
        assert_ne!(
            after.generation,
            Some(body.orphan_generation),
            "the original generation remains invalid after the later sweep"
        );
    } else {
        assert!(
            before.weak_matches && !before.weak_cleared,
            "the original weak edge still names the same issued table"
        );
        assert!(
            before.slot_matches && before.alive,
            "the shared orphan is alive after B returned and before the sweep collects"
        );
        assert_eq!(
            before.collections_before, before.collections_at_issue,
            "no collection ran between B's issue and this sweep (issue {}, before {})",
            before.collections_at_issue, before.collections_before
        );
        assert!(
            after.weak_cleared,
            "that one real sweep clears the original weak edge"
        );
        assert!(
            !after.alive,
            "the original generation is dead after that sweep"
        );
        assert_ne!(
            after.generation,
            Some(body.orphan_generation),
            "the original slot's generation changes at that sweep"
        );
    }
}

fn assert_patch(run: &ArmRun, expect_collect: bool) {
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
        patch.sibling_swap_inside,
        "{}: the first finalizer's real raw __call write must be inserted",
        run.arm.label()
    );
    assert_eq!(
        patch.sibling_collect,
        expect_collect,
        "{}: the in-body collection insertion must match this arm",
        run.arm.label()
    );
    assert!(
        patch.sibling_body_orphan,
        "{}: the shared weak orphan call must be inserted in every sibling arm",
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
        (Some(read.expected_top), Some(read.expected_top)),
        "{}: B's read starts and ends on the required top frame",
        run.arm.label()
    );
    assert_eq!(
        read.roots_before,
        read.roots_after,
        "{}: B's read writes no root slot",
        run.arm.label()
    );
    let successor_record = (
        u64::try_from(prepared.successor_raw).expect("B token"),
        prepared.successor.slot(),
        prepared.successor.generation(),
    );
    assert_eq!(
        read.head_before,
        Some(successor_record),
        "{}: the real queue head before B's read is B",
        run.arm.label()
    );
    assert_eq!(
        read.head_after,
        read.head_before,
        "{}: B's read does not move the real queue head",
        run.arm.label()
    );
    assert_eq!(
        read.generation_before,
        Some(prepared.successor.generation()),
        "{}: B's slot starts at its prepared generation",
        run.arm.label()
    );
    assert_eq!(
        read.generation_after,
        read.generation_before,
        "{}: B's read does not advance its generation",
        run.arm.label()
    );
    assert!(
        read.token_open_before && read.token_open_after,
        "{}: B's real token borrows before and after its read",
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
        assert!(
            callee.receiver_matches_issued,
            "{}: callee {index} receiver parameter is not the exact issued carrier Arc",
            run.arm.label()
        );
        assert!(
            matches!(callee.parameter_values[0], Some(Value::Array(_))),
            "{}: callee {index} first formal is the carrier array",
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

/// B really collects inside its own body. The identical collection code runs
/// in both contrasts; only the expected A lifetime differs.
fn assert_collect_inside_b(run: &ArmRun, a_survives_its_own_frame: bool) {
    let prepared = prepare(run);
    let swap = swap_record(run);
    let record = collect_record(run);
    let b_commit = &run.witness.commits[1];
    let frame_b = b_commit.outcome.as_ref().expect("B commit").0;
    // The business requirement: B's optional in-body collection runs only
    // after the same body issued the one shared weak orphan into the prepare
    // frame's weak table. The collector must consume that already-issued
    // record and the edge must read back as the same issued table.
    let body_before = record.body_weak_before.as_ref().unwrap_or_else(|| {
        panic!(
            "{}: B's in-body collector must run after the shared weak orphan was issued into the same weak table",
            run.arm.label()
        )
    });
    let body_issued = body_weak_record(run);
    assert_eq!(
        body_before.frame,
        frame_b,
        "{}: the shared weak orphan was issued in the same B commit frame as the collector",
        run.arm.label()
    );
    assert_eq!(
        body_before.top,
        Some(frame_b),
        "{}: the shared weak orphan was issued while the B frame was top",
        run.arm.label()
    );
    assert_eq!(
        body_before.handle,
        body_issued.orphan,
        "{}: the collector consumes the exact handle the body issued",
        run.arm.label()
    );
    assert_eq!(
        (body_before.handle.slot(), body_before.handle.generation()),
        (body_issued.orphan_slot, body_issued.orphan_generation),
        "{}: the collector sees the issued slot and generation unchanged",
        run.arm.label()
    );
    assert_eq!(
        (body_before.weak_table, body_before.weak_key),
        (body_issued.weak_table, body_issued.weak_key),
        "{}: the collector consumes the same weak container and key the body wrote",
        run.arm.label()
    );
    assert!(
        body_before.weak_matches,
        "{}: the shared weak edge reads back as the same issued table at the collector's start",
        run.arm.label()
    );
    assert!(
        body_before.slot_matches && body_before.alive,
        "{}: the shared orphan's original generation is live at the collector's start",
        run.arm.label()
    );
    assert!(
        !body_before.rooted,
        "{}: the shared orphan is still unrooted at the collector's start",
        run.arm.label()
    );
    assert!(
        body_before.prepare_weak_rooted,
        "{}: the shared weak container is rooted by the prepare frame, not by B",
        run.arm.label()
    );
    assert_eq!(
        body_before.collections_at_issue,
        record.collections_before,
        "{}: no collection ran between the shared orphan's issue and this collector",
        run.arm.label()
    );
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
        "{}: the shared weak orphan is not rooted at the collector's start",
        run.arm.label()
    );
    assert_ne!(
        record.orphan,
        record.weak_table,
        "{}: the shared orphan and its weak container are distinct tables",
        run.arm.label()
    );
    assert_eq!(
        record.weak_table,
        prepared.weak_table,
        "{}: the collector consumes the prepare frame's one shared weak-value table",
        run.arm.label()
    );
    assert!(
        record.orphan != prepared.weak_table
            && record.orphan != prepared.receiver
            && record.orphan != prepared.sentinel
            && record.orphan != prepared.receiver_child,
        "{}: the shared orphan is a distinct issued table",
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
        "{}: B's one real collection clears the shared weak edge and expires the original handle",
        run.arm.label()
    );
    assert_ne!(
        record.orphan_generation_after,
        Some(body_issued.orphan_generation),
        "{}: the original handle's generation changes at the in-body collection",
        run.arm.label()
    );

    assert!(
        record.a_alive_before,
        "{}: A is still alive before the in-body collection",
        run.arm.label()
    );
    assert_eq!(
        record.a_generation_before,
        prepared.userdata.generation(),
        "{}: A's slot starts at its prepared generation",
        run.arm.label()
    );
    assert!(
        record.a_token_open_before,
        "{}: A's typed token still borrows before the in-body collection",
        run.arm.label()
    );
    if a_survives_its_own_frame {
        // The retained-A contrast keeps A's original three-slot frame open,
        // so the exact same collection must not reclaim A.
        assert!(
            record.a_alive_after,
            "{}: A survives because its own three-slot frame is still open",
            run.arm.label()
        );
        assert_eq!(
            record.a_generation_after,
            prepared.userdata.generation(),
            "{}: A's generation does not advance while its frame roots it",
            run.arm.label()
        );
        assert!(
            record.a_token_open_after,
            "{}: A's real token stays open while its frame roots it",
            run.arm.label()
        );
    } else {
        assert!(
            !record.a_alive_after,
            "{}: the old A generation is collected inside B",
            run.arm.label()
        );
        assert_eq!(
            record.a_generation_after,
            prepared.userdata.generation() + 1,
            "{}: A's slot advances exactly one generation",
            run.arm.label()
        );
        assert!(
            !record.a_token_open_after,
            "{}: A's typed token is retired by the in-body collection",
            run.arm.label()
        );
    }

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

    // The exclusive subgraph reachable only through the issued receiver is
    // still readable after the real collection and keeps exactly the same
    // identities. The callable witness is a Weak, so this observation adds no
    // strong reference of its own.
    assert_eq!(
        record.receiver_metatable_after,
        Some(prepared.receiver_metatable),
        "{}: the receiver's metatable identity survives the collection",
        run.arm.label()
    );
    assert_eq!(
        record.receiver_closure_after,
        Some(swap.new_closure),
        "{}: the raw __call generation under that metatable survives",
        run.arm.label()
    );
    let alternate = run.pick().second.clone();
    let Value::Callable(alternate_arc) = &alternate else {
        panic!(
            "{}: the alternate candidate is not callable",
            run.arm.label()
        );
    };
    assert!(
        record
            .receiver_callable_after
            .as_ref()
            .and_then(|weak| weak.upgrade())
            .is_some_and(|callable| std::sync::Arc::ptr_eq(&callable, alternate_arc)),
        "{}: the stored callable is the live exact alternate Arc after the collection",
        run.arm.label()
    );
    assert!(
        record.receiver_carrier_is_issued,
        "{}: the receiver's issued carrier is the same array Arc after the collection",
        run.arm.label()
    );
    assert!(
        record.receiver_rooted_in_prepare,
        "{}: the receiver is rooted by its existing prepare-frame slot, not by this body",
        run.arm.label()
    );
    assert!(
        record.sentinel_rooted_in_prepare,
        "{}: the original independent outer sentinel is still rooted by the prepare frame",
        run.arm.label()
    );
    assert_eq!(
        record.receiver_child_after,
        Some(prepared.receiver_child),
        "{}: the receiver's exclusive child subgraph keeps its exact identity",
        run.arm.label()
    );
    assert!(
        record.receiver_child_self_cycle,
        "{}: the exclusive child subgraph's self-cycle is still readable",
        run.arm.label()
    );
    assert!(
        record.receiver_child_alive,
        "{}: the exclusive child is alive after the real collection",
        run.arm.label()
    );
    assert!(
        !record.receiver_child_rooted,
        "{}: the exclusive child subgraph did not become a root of this body",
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
    assert_patch(&run, true);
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
            "issue-b-orphan-enter",
            "collect-b-enter",
            "parent-after-b",
            "done",
        ],
        "sibling: the host-call order must be A read/commit/call/retire, then B read/commit/call/collect/retire"
    );
    assert_a_stage(&run);
    assert_swap_inside_a(&run);
    assert_b_stage(&run);
    assert_collect_inside_b(&run, false);
    assert_body_weak_issued_inside_b(&run);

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
    let body = body_weak_record(&run).clone();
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
    assert_body_weak_swept(sweep, &body, true);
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
    assert_eq!(
        read.expected_top, prepared.root_frame,
        "old-reader-red: the caller required the prepare frame"
    );
    assert_eq!(
        read.roots_before, read.roots_after,
        "old-reader-red: the refused read writes no root slot"
    );
    let successor_record = (
        u64::try_from(prepared.successor_raw).expect("B token"),
        prepared.successor.slot(),
        prepared.successor.generation(),
    );
    assert_eq!(
        read.head_before,
        Some(successor_record),
        "old-reader-red: the real queue head before the call is B"
    );
    assert_eq!(
        read.head_after, read.head_before,
        "old-reader-red: the real queue head after the call is unchanged"
    );
    assert_eq!(
        read.generation_before,
        Some(prepared.successor.generation()),
        "old-reader-red: B's generation before the call"
    );
    assert_eq!(
        read.generation_after, read.generation_before,
        "old-reader-red: B's generation after the call is unchanged"
    );
    assert!(
        read.token_open_before && read.token_open_after,
        "old-reader-red: B's real token borrows before and after the call"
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

    // The real post-read write happened between the read and the commit, and
    // the commit's own pre-sample must already see that installed generation.
    let prepared_record = prepare(&run);
    let post_read = post_read_swap_record(&run).clone();
    assert_eq!(
        post_read.receiver, prepared_record.receiver,
        "post-read-replaced: the post-read write targets the issued receiver"
    );
    assert_eq!(
        post_read.metatable, prepared_record.receiver_metatable,
        "post-read-replaced: the post-read write targets the receiver's own metatable"
    );
    assert_eq!(
        post_read.old_closure,
        Some(swap_closure),
        "post-read-replaced: the post-read write replaces the generation the read resolved"
    );
    assert_ne!(
        post_read.new_closure, swap_closure,
        "post-read-replaced: the post-read write installs a different generation"
    );
    assert!(
        post_read.arc_matches_target,
        "post-read-replaced: the installed generation holds the parent's exact target Arc"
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
    assert_eq!(
        b_attempt.action_closure,
        (
            post_read.new_closure.domain(),
            post_read.new_closure.slot(),
            post_read.new_closure.generation(),
        ),
        "post-read-replaced: the commit pre-sample is immediately after the post-read write"
    );

    // Independent samples around the refused commit call. The pre-sample is
    // taken inside the commit body after the post-read write; the post-sample
    // is a separate read after the refusal returns.
    let successor_tuple = (
        u64::try_from(prepared.successor_raw).expect("B token"),
        prepared.successor.slot(),
        prepared.successor.generation(),
    );
    let userdata_tuple = (
        u64::try_from(prepared.userdata_raw).expect("A token"),
        prepared.userdata.slot(),
        prepared.userdata.generation(),
    );
    assert_eq!(
        a_commit.top_before,
        Some(prepared.root_frame),
        "post-read-replaced: A's commit starts on the prepare frame"
    );
    assert_eq!(
        a_commit.top_after,
        Some(frame_a),
        "post-read-replaced: A's successful commit opens its own frame"
    );
    assert_eq!(
        a_commit.roots_after,
        a_commit.roots_before + 3,
        "post-read-replaced: A's commit writes exactly three roots"
    );
    assert_eq!(
        a_commit.real_head_before,
        Some(userdata_tuple),
        "post-read-replaced: A's commit starts with A at the real queue head"
    );
    assert_eq!(
        a_commit.real_head_after,
        Some(successor_tuple),
        "post-read-replaced: A's commit leaves B at the real queue head"
    );
    assert_eq!(
        (
            a_commit.successor_pending_before,
            a_commit.successor_pending_after,
            a_commit.successor_settled_before,
            a_commit.successor_settled_after
        ),
        (Some(true), Some(true), Some(false), Some(false)),
        "post-read-replaced: A's commit does not touch B's pending/settled flags"
    );
    assert_eq!(
        a_commit.successor_generation_after, a_commit.successor_generation_before,
        "post-read-replaced: A's commit does not advance B's generation"
    );
    assert!(
        a_commit.successor_token_open_before && a_commit.successor_token_open_after,
        "post-read-replaced: B's token still borrows across A's commit"
    );
    assert_eq!(
        b_attempt.top_before,
        Some(prepared.root_frame),
        "post-read-replaced: the refused commit starts on the prepare frame"
    );
    assert_eq!(
        b_attempt.top_after, b_attempt.top_before,
        "post-read-replaced: the refused commit opens no root frame"
    );
    assert_eq!(
        b_attempt.roots_before, b_attempt.roots_after,
        "post-read-replaced: the refused commit writes no root slot"
    );
    assert_eq!(
        b_attempt.real_head_before,
        Some(successor_tuple),
        "post-read-replaced: the refused commit pre-sample sees B at the real head"
    );
    assert_eq!(
        b_attempt.real_head_after, b_attempt.real_head_before,
        "post-read-replaced: the refused commit leaves the real head unchanged"
    );
    assert_eq!(
        (
            b_attempt.successor_pending_before,
            b_attempt.successor_pending_after,
            b_attempt.successor_settled_before,
            b_attempt.successor_settled_after
        ),
        (Some(true), Some(true), Some(false), Some(false)),
        "post-read-replaced: the refused commit leaves B's pending/settled flags unchanged"
    );
    assert_eq!(
        b_attempt.successor_generation_after, b_attempt.successor_generation_before,
        "post-read-replaced: the refused commit leaves B's generation unchanged"
    );
    assert!(
        b_attempt.successor_token_open_before && b_attempt.successor_token_open_after,
        "post-read-replaced: B's token still borrows across the refused commit"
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

/// Contrast 1: A's original three-slot commit frame stays open across B's
/// read, commit, and the identical in-body collection. A therefore survives
/// that collection; B's own exit reveals A as the top frame, and only A's
/// later exact retire followed by a real collection releases A.
#[test]
fn sibling_dispatch_retained_a_roots_survive_b_body_collection() {
    let mut run = run_arm(Arm::SiblingRetainedARoots);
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
        "retained-a: the replacement finalizer must run through the parent's own second call"
    );
    assert_patch(&run, true);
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
            "issue-b-orphan-enter",
            "collect-b-enter",
            "parent-after-b",
            "done",
        ],
        "retained-a: A stays committed, then B reads/commits/calls/collects/retires"
    );
    assert_a_stage(&run);
    assert_swap_inside_a(&run);
    assert_b_stage(&run);
    assert_collect_inside_b(&run, true);
    assert_body_weak_issued_inside_b(&run);

    let prepared = prepare(&run);
    let frame_a = run.witness.commits[0]
        .outcome
        .as_ref()
        .expect("retained-a: A commit")
        .0;
    let frame_b = run.witness.commits[1]
        .outcome
        .as_ref()
        .expect("retained-a: B commit")
        .0;
    let read = read_record(&run);
    assert_eq!(
        read.expected_top, frame_a,
        "retained-a: B's read requires A's still-open commit frame"
    );
    assert_eq!(
        (read.top_before, read.top_after),
        (Some(frame_a), Some(frame_a)),
        "retained-a: B's read starts and ends on A's frame"
    );
    assert_eq!(
        run.witness.commits[0].successor_pending_after,
        Some(true),
        "retained-a: A's commit leaves B pending"
    );

    let values = run
        .exit()
        .unwrap_or_else(|| panic!("retained-a: no guest completion, got {:?}", run.status));
    assert_eq!(
        values.len(),
        3,
        "retained-a: [true] plus the parent result and receiver"
    );
    assert_eq!(values[0], Value::Bool(true));
    assert_eq!(values[1], Value::Bool(true));
    assert!(
        matches!(&values[2], Value::Array(items)
            if matches!(run.witness.issued_table.as_ref(), Some(Value::Array(issued))
                if std::sync::Arc::ptr_eq(items, issued))),
        "retained-a: the chunk returns the exact issued receiver carrier"
    );

    let body = body_weak_record(&run).clone();
    let scope = take_retirement(&mut run);
    assert_eq!(
        scope.retires.len(),
        2,
        "retained-a: B and then the original A each retire exactly once"
    );
    let b_exit = &scope.retires[0];
    let a_exit = &scope.retires[1];
    assert_eq!(
        b_exit.expected_userdata, prepared.successor,
        "retained-a: B's retire releases B's commit"
    );
    assert_eq!(b_exit.frame, frame_b, "retained-a: B retires its own frame");
    assert_eq!(
        (b_exit.top_before, b_exit.top_after),
        (frame_b, frame_a),
        "retained-a: B's exit explicitly reveals A's still-open frame"
    );
    assert_eq!(
        a_exit.expected_userdata, prepared.userdata,
        "retained-a: the second retire releases the original A commit"
    );
    assert_eq!(
        a_exit.frame, frame_a,
        "retained-a: the second retire is A's"
    );
    assert_eq!(
        (a_exit.top_before, a_exit.top_after),
        (frame_a, prepared.root_frame),
        "retained-a: A's exact retire reveals the prepare frame"
    );
    for exit in [b_exit, a_exit] {
        assert_eq!(
            exit.roots_after,
            exit.roots_before - 3,
            "retained-a: each retire shortens the root vector by exactly three slots"
        );
        assert_eq!(
            exit.collections_before, exit.collections_after,
            "retained-a: retire does not collect"
        );
        assert_eq!(
            exit.scan_before, exit.scan_after,
            "retained-a: retire does not advance a scan"
        );
        assert!(!exit.tail_before && !exit.tail_after);
        assert!(!exit.mark_before && !exit.mark_after);
        assert!(
            exit.token_open_before,
            "retained-a: the commit's token still borrows before retire"
        );
        assert!(
            exit.stale_userdata && exit.stale_closure && exit.stale_receiver,
            "retained-a: the retired frame's three roots are stale"
        );
        assert_eq!(
            (exit.weak_before, exit.receiver_before, exit.sentinel_before),
            (prepared.weak_table, prepared.receiver, prepared.sentinel),
            "retained-a: the prepare frame's independent roots stay exact"
        );
        assert_eq!(
            (exit.weak_after, exit.receiver_after, exit.sentinel_after),
            (exit.weak_before, exit.receiver_before, exit.sentinel_before),
            "retained-a: retire does not change the prepare frame's independent roots"
        );
    }

    let sweep = scope
        .sweep
        .as_ref()
        .unwrap_or_else(|| panic!("retained-a: the final guest collection must run"));
    assert_eq!(
        sweep.collections_after,
        sweep.collections_before + 1,
        "retained-a: the final guest collection is one real collection"
    );
    assert!(
        sweep.orphan_alive_before && sweep.weak_cleared && sweep.orphan_dead,
        "retained-a: the later real collection clears its independent new orphan"
    );
    assert_body_weak_swept(sweep, &body, true);
    assert!(
        sweep.userdata_alive_before,
        "retained-a: A is unrooted but still alive at the later real collection"
    );
    assert_eq!(
        sweep.userdata_generation_before,
        prepared.userdata.generation(),
        "retained-a: A's generation is still the prepared one before that collection"
    );
    assert!(
        !sweep.userdata_alive_after,
        "retained-a: the later real collection releases A after its exact retire"
    );
    assert_eq!(
        sweep.userdata_generation_after,
        prepared.userdata.generation() + 1,
        "retained-a: A's slot advances exactly one generation at that collection"
    );
    assert!(
        sweep.userdata_token_open_before && !sweep.userdata_token_open_after,
        "retained-a: A's real token closes only at that collection"
    );
    assert!(
        !sweep.successor_alive && !sweep.successor_token_open,
        "retained-a: B is also released by the later collection"
    );
    assert!(
        sweep.receiver_alive,
        "retained-a: the prepare frame's receiver root survives the final collection"
    );
    assert_eq!(
        sweep.queue_len, 0,
        "retained-a: no owner is left queued after the final collection"
    );

    assert_eq!(
        heap_query(&mut run.vm, |heap| Ok(heap.current_frame())),
        Some(prepared.root_frame),
        "retained-a: the outer prepare frame must remain top after the run"
    );
    assert!(
        published_pending(&mut run).is_empty(),
        "retained-a: the pending queue is empty after both commits"
    );
    assert_eq!(
        published_slot_generation(&mut run, prepared.userdata),
        prepared.userdata.generation() + 1,
        "retained-a: A's final generation is observable after the run"
    );
    assert!(
        !token_borrows(&mut run, prepared.userdata_raw),
        "retained-a: A's real token is closed after the final collection"
    );

    let all_entries = typed_callback_entries(&run);
    let finalizer_entries: Vec<_> = all_entries
        .iter()
        .copied()
        .filter(|entry| entry.label == "target-enter" || entry.label == "alternate-enter")
        .collect();
    assert_eq!(
        finalizer_entries.len(),
        2,
        "retained-a: exactly two finalizer entries"
    );
    assert_eq!(
        run.labels()
            .iter()
            .filter(|label| **label == "alternate-enter")
            .count(),
        1,
        "retained-a: the replacement finalizer must not re-enter"
    );
}

/// Contrast 2: A retires normally, but B's body does not collect at all. B
/// still enters, still issues the one shared weak orphan into the prepare
/// frame's weak table, and still runs its own second dynamic call; only the
/// in-body collector is dropped. That orphan and A therefore both stay alive
/// until the later real collection, which clears the same weak edge and expires
/// the same generation.
#[test]
fn sibling_dispatch_without_b_body_collection_defers_reclamation() {
    let mut run = run_arm(Arm::SiblingNoBodyCollection);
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
        "no-b-collect: the replacement finalizer must still run"
    );
    assert_patch(&run, false);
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
            "issue-b-orphan-enter",
            "parent-after-b",
            "done",
        ],
        "no-b-collect: B enters and returns, but its body never calls collect_b"
    );
    assert_a_stage(&run);
    assert_swap_inside_a(&run);
    assert_b_stage(&run);
    assert!(
        run.witness.sibling_collects.is_empty(),
        "no-b-collect: no in-body collection record may exist"
    );
    assert!(
        !run.witness
            .entries
            .iter()
            .any(|entry| entry.label == super::COLLECT_B_ENTRY_LABEL),
        "no-b-collect: the collect_b static never runs"
    );
    assert_body_weak_issued_inside_b(&run);

    let prepared = prepare(&run);
    let frame_a = run.witness.commits[0]
        .outcome
        .as_ref()
        .expect("no-b-collect: A commit")
        .0;
    let frame_b = run.witness.commits[1]
        .outcome
        .as_ref()
        .expect("no-b-collect: B commit")
        .0;

    let values = run
        .exit()
        .unwrap_or_else(|| panic!("no-b-collect: no guest completion, got {:?}", run.status));
    assert_eq!(values.len(), 3);
    assert_eq!(values[0], Value::Bool(true));
    assert_eq!(values[1], Value::Bool(true));
    assert!(
        matches!(&values[2], Value::Array(items)
            if matches!(run.witness.issued_table.as_ref(), Some(Value::Array(issued))
                if std::sync::Arc::ptr_eq(items, issued))),
        "no-b-collect: the chunk returns the exact issued receiver carrier"
    );

    let body = body_weak_record(&run).clone();
    let scope = take_retirement(&mut run);
    assert_eq!(
        scope.retires.len(),
        2,
        "no-b-collect: A and B each retire exactly once"
    );
    let a_exit = &scope.retires[0];
    let b_exit = &scope.retires[1];
    assert_eq!(
        a_exit.expected_userdata, prepared.userdata,
        "no-b-collect: the first retire is A's"
    );
    assert_eq!(a_exit.frame, frame_a);
    assert_eq!(
        (a_exit.top_before, a_exit.top_after),
        (frame_a, prepared.root_frame),
        "no-b-collect: A's retire reveals the prepare frame"
    );
    assert_eq!(
        b_exit.expected_userdata, prepared.successor,
        "no-b-collect: the second retire is B's"
    );
    assert_eq!(b_exit.frame, frame_b);
    assert_eq!(
        (b_exit.top_before, b_exit.top_after),
        (frame_b, prepared.root_frame),
        "no-b-collect: B's retire reveals the prepare frame"
    );
    for exit in [a_exit, b_exit] {
        assert_eq!(
            exit.roots_after,
            exit.roots_before - 3,
            "no-b-collect: each retire shortens the root vector by exactly three slots"
        );
        assert_eq!(
            exit.collections_before, exit.collections_after,
            "no-b-collect: retire does not collect"
        );
        assert!(exit.token_open_before);
        assert!(exit.stale_userdata && exit.stale_closure && exit.stale_receiver);
    }

    let sweep = scope
        .sweep
        .as_ref()
        .unwrap_or_else(|| panic!("no-b-collect: the final guest collection must run"));
    assert_eq!(
        sweep.collections_after,
        sweep.collections_before + 1,
        "no-b-collect: only the later guest collection runs"
    );
    assert!(
        sweep.orphan_alive_before && sweep.weak_cleared && sweep.orphan_dead,
        "no-b-collect: the later real collection creates and clears its own new orphan"
    );
    assert_body_weak_swept(sweep, &body, false);
    assert!(
        sweep.userdata_alive_before,
        "no-b-collect: A survives to the later real collection because B did not collect"
    );
    assert_eq!(
        sweep.userdata_generation_before,
        prepared.userdata.generation(),
        "no-b-collect: A's generation is still the prepared one before that collection"
    );
    assert!(
        !sweep.userdata_alive_after,
        "no-b-collect: the later real collection releases A"
    );
    assert_eq!(
        sweep.userdata_generation_after,
        prepared.userdata.generation() + 1,
        "no-b-collect: A's slot advances exactly one generation at that collection"
    );
    assert!(
        sweep.userdata_token_open_before && !sweep.userdata_token_open_after,
        "no-b-collect: A's token stays open until that collection"
    );
    assert!(
        !sweep.successor_alive && !sweep.successor_token_open,
        "no-b-collect: B is released by the same later collection"
    );
    assert!(
        sweep.receiver_alive,
        "no-b-collect: the prepare frame's receiver root survives the final collection"
    );
    assert_eq!(sweep.queue_len, 0);

    assert_eq!(
        heap_query(&mut run.vm, |heap| Ok(heap.current_frame())),
        Some(prepared.root_frame),
        "no-b-collect: the outer prepare frame must remain top after the run"
    );
    assert!(
        published_pending(&mut run).is_empty(),
        "no-b-collect: the pending queue is empty after both commits"
    );
    assert!(
        !token_borrows(&mut run, prepared.userdata_raw),
        "no-b-collect: A's real token is closed after the final collection"
    );

    let all_entries = typed_callback_entries(&run);
    let finalizer_entries: Vec<_> = all_entries
        .iter()
        .copied()
        .filter(|entry| entry.label == "target-enter" || entry.label == "alternate-enter")
        .collect();
    assert_eq!(
        finalizer_entries.len(),
        2,
        "no-b-collect: exactly two finalizer entries, both real"
    );
    assert_eq!(
        run.labels()
            .iter()
            .filter(|label| **label == "alternate-enter")
            .count(),
        1,
        "no-b-collect: the replacement finalizer ran exactly once"
    );
}

/// Decodes the exact straight-line instruction window between the return of
/// B's static commit `Call` and the parent's own second `CallValue(2)`.
///
/// `boundary_ticks` is the number of interpreter loop-head ticks between the
/// already advanced commit resume address and the terminal `CallValue`
/// opcode, counted at instruction boundaries from the same compiled program.
/// It is not a byte distance and never a previously observed total budget.
struct DecodedBFuelWindow {
    parent_prototype: u32,
    commit_ip: usize,
    resume_ip: usize,
    call_ip: usize,
    return_ip: usize,
    boundary_ticks: u64,
    instructions: Vec<(usize, OpCode)>,
}

fn decode_b_fuel_window(compiled: &super::CompiledArm) -> DecodedBFuelWindow {
    let program = &compiled.program;
    let code = &program.code;
    let commit_import = u16::try_from(
        program
            .imports
            .iter()
            .position(|import| import.name == super::COMMIT_IMPORT)
            .expect("the sibling program has a commit import"),
    )
    .expect("the commit import fits the static call operand");
    let commit_sites = super::decoded_host_calls(program, commit_import);
    assert_eq!(
        commit_sites.len(),
        2,
        "the sibling parent must own exactly the A and B static commit calls, saw {commit_sites:?}"
    );
    let (a_commit_ip, _, a_owner) = commit_sites[0];
    let (b_commit_ip, b_argc, b_owner) = commit_sites[1];
    assert!(
        a_commit_ip < b_commit_ip,
        "the two static commits must be in program order"
    );
    assert_eq!(b_argc, 3, "the B commit Call carries three arguments");
    assert_eq!(
        a_owner, b_owner,
        "both commits must be owned by one parent region"
    );
    let parent_prototype = b_owner.expect("the B commit must be inside a function region");
    let mut parent_calls: Vec<_> = compiled
        .call_sites
        .iter()
        .filter(|site| site.owner == Some(parent_prototype) && site.argc == 2)
        .copied()
        .collect();
    parent_calls.sort_by_key(|site| site.ip);
    assert_eq!(
        parent_calls.len(),
        2,
        "the parent must own exactly two decoded CallValue(2) sites, saw {parent_calls:?}"
    );
    assert!(
        parent_calls[0].ip < b_commit_ip,
        "the first dynamic call must precede the B commit"
    );
    let call = parent_calls[1];
    assert!(
        b_commit_ip < call.ip,
        "the B commit must precede the parent's second dynamic call"
    );
    assert_eq!(
        call.return_ip,
        call.ip + 2,
        "CallValue carries exactly one argc operand byte"
    );
    let resume_ip = b_commit_ip + 1 + OpCode::Call.operand_len();
    assert_eq!(
        OpCode::try_from(code[b_commit_ip]).expect("B commit opcode"),
        OpCode::Call,
        "the decoded B commit site must be a static Call"
    );
    assert!(
        code.get(resume_ip).is_some(),
        "the B commit resume address must be inside the program"
    );
    let mut cursor = resume_ip;
    let mut instructions = Vec::new();
    while cursor < call.ip {
        let op = OpCode::try_from(code[cursor])
            .unwrap_or_else(|_| panic!("invalid opcode {} in the B continuation", code[cursor]));
        assert!(
            !matches!(
                op,
                OpCode::Ret
                    | OpCode::Br
                    | OpCode::Brfalse
                    | OpCode::Call
                    | OpCode::CallValue
                    | OpCode::CallScript
            ),
            "the B continuation must stay straight-line and single-metered; found {} at {cursor}",
            op.mnemonic()
        );
        let next = cursor + 1 + op.operand_len();
        assert!(
            next <= call.ip,
            "instruction {} at {cursor} crosses the terminal CallValue",
            op.mnemonic()
        );
        instructions.push((cursor, op));
        cursor = next;
    }
    assert_eq!(
        cursor, call.ip,
        "the decoded instruction boundaries must land exactly on the second CallValue"
    );
    assert_eq!(
        OpCode::try_from(code[call.ip]).expect("terminal opcode"),
        OpCode::CallValue
    );
    assert_eq!(
        code[call.ip + 1],
        2,
        "the terminal dynamic call takes two arguments"
    );
    DecodedBFuelWindow {
        parent_prototype,
        commit_ip: b_commit_ip,
        resume_ip,
        call_ip: call.ip,
        return_ip: call.return_ip,
        boundary_ticks: u64::try_from(instructions.len())
            .expect("the boundary count fits a fuel budget"),
        instructions,
    }
}

/// The pause-independent facts both boundary arms must show: one real fuel
/// yield, one B commit, an unopened B body and B's still-open three-slot root
/// frame with the exact prepared identities.
fn assert_b_commit_pause_common(
    pause: &super::SiblingFuelPauseSnapshot,
    window: &DecodedBFuelWindow,
    expected_budget: u64,
) -> (super::PublishedPrepareRecord, RootFrameId) {
    assert!(
        matches!(&pause.status, Ok(VmStatus::Yielded)),
        "the boundary run must return the Core yielded status: {:?}",
        pause.status
    );
    assert_eq!(
        pause.yield_reason,
        Some(VmYieldReason::Fuel),
        "the boundary run must carry the real fuel reason"
    );
    assert_eq!(
        pause.fuel,
        Some(0),
        "the exact boundary budget must be consumed"
    );
    let armed = pause
        .arm
        .as_ref()
        .unwrap_or_else(|| panic!("the B commit must arm fuel exactly once"));
    assert_eq!(
        (armed.commit_index, armed.commit_ip, armed.resume_ip),
        (1, window.commit_ip, window.resume_ip),
        "fuel must be armed after the decoded B commit Call and before its next instruction"
    );
    assert_eq!(
        armed.budget, expected_budget,
        "the armed budget must be the decoded boundary count"
    );
    assert_eq!(
        armed.interval, 1,
        "the boundary slice requires the one-tick interval"
    );
    let prepared = pause
        .witness
        .prepared
        .clone()
        .expect("the sibling pause must follow the prepared A/B state");
    assert_eq!(
        pause.witness.commits.len(),
        2,
        "A and B must each commit exactly once before the pause"
    );
    let b_commit = &pause.witness.commits[1];
    assert_eq!(
        b_commit.taken_userdata,
        Some(prepared.successor),
        "the second commit must take the prepared successor B"
    );
    assert!(
        b_commit.outcome.is_ok(),
        "the second commit must have succeeded"
    );
    assert_eq!(
        pause
            .witness
            .commits
            .iter()
            .filter(|commit| commit.taken_userdata == Some(prepared.successor))
            .count(),
        1,
        "B's userdata must be taken by exactly one commit"
    );
    let labels: Vec<&str> = pause
        .witness
        .entries
        .iter()
        .map(|entry| entry.label.as_str())
        .collect();
    assert_eq!(
        labels
            .iter()
            .filter(|label| **label == "published-commit-enter")
            .count(),
        2,
        "the two commit bodies must have entered, saw {labels:?}"
    );
    for absent in ["alternate-enter", "issue-b-orphan-enter", "collect-b-enter"] {
        assert_eq!(
            labels.iter().filter(|label| **label == absent).count(),
            0,
            "B's body must not have started at this pause; saw {labels:?}"
        );
    }
    let frame_b = b_commit
        .outcome
        .as_ref()
        .ok()
        .map(|(frame, _roots)| *frame)
        .expect("B's commit must have opened its three-slot root frame");
    assert_eq!(
        pause.current_root,
        Some(frame_b),
        "B's commit root frame must still be the top root frame"
    );
    assert_eq!(
        pause.root_slots, b_commit.roots_after,
        "the root vector must still hold exactly the roots B's commit wrote"
    );
    assert_eq!(
        pause.rooted_b_userdata,
        Some(prepared.successor),
        "B's root slot 0 must still hold B's userdata"
    );
    let swap = pause
        .witness
        .sibling_swaps
        .first()
        .expect("A's in-body swap must have run");
    assert_eq!(
        pause.rooted_b_closure,
        Some(swap.new_closure),
        "B's root slot 1 must still hold the replacement closure A installed"
    );
    assert_eq!(
        pause.rooted_b_table,
        Some(prepared.receiver),
        "B's root slot 2 must still hold the issued receiver"
    );
    assert!(
        pause.pending.is_empty(),
        "both published owners must already be committed, saw {:?}",
        pause.pending
    );
    assert!(
        pause.b_token_open,
        "B's real token must still borrow through the open commit frame"
    );
    (prepared, frame_b)
}

/// The resumed half: the same VM must halt once with the original guest
/// completion, B must enter and retire exactly once, no commit may repeat and
/// the final real collection must still release B.
fn assert_sibling_pause_resumed_once(paused: &mut super::SiblingFuelPauseRun) {
    let run = &mut paused.run;
    assert!(
        matches!(&run.status, Ok(VmStatus::Halted)),
        "the resumed VM must reach the guest completion, got {:?}",
        run.status
    );
    run.assert_fuel();
    assert_eq!(
        run.witness.commits.len(),
        2,
        "the resume must not commit either finalizer again"
    );
    let prepared = prepare(run).clone();
    let b_commit = run.witness.commits[1].clone();
    let frame_b = b_commit.outcome.as_ref().expect("B commit").0;
    let values = run
        .exit()
        .unwrap_or_else(|| panic!("sibling fuel: no guest completion, got {:?}", run.status));
    assert_eq!(
        values.len(),
        3,
        "sibling fuel: [true] plus the parent result and receiver"
    );
    assert_eq!(values[0], Value::Bool(true));
    assert_eq!(values[1], Value::Bool(true));
    assert!(
        matches!(&values[2], Value::Array(items)
            if matches!(run.witness.issued_table.as_ref(), Some(Value::Array(issued))
                if std::sync::Arc::ptr_eq(items, issued))),
        "sibling fuel: the chunk returns the exact issued receiver carrier"
    );
    assert_eq!(
        run.witness.call_result,
        Some(Value::Bool(true)),
        "sibling fuel: the second compiled CallValue stored the alternate's Bool return"
    );
    assert!(
        run.witness.host_true_beside_call,
        "sibling fuel: a host true must still sit beside the second call result"
    );
    let body = body_weak_record(run).clone();
    let scope = take_retirement(run);
    assert_eq!(
        scope.retires.len(),
        2,
        "sibling fuel: A and B must each retire exactly once"
    );
    let a_exit = &scope.retires[0];
    let b_exit = &scope.retires[1];
    assert_eq!(a_exit.expected_userdata, prepared.userdata);
    assert_eq!(b_exit.expected_userdata, prepared.successor);
    assert_eq!(
        b_exit.frame, frame_b,
        "sibling fuel: the second retire drops the B commit frame"
    );
    assert_eq!(
        (b_exit.top_before, b_exit.top_after),
        (frame_b, prepared.root_frame),
        "sibling fuel: B's retire only drops B's three-slot frame"
    );
    for exit in [a_exit, b_exit] {
        assert_eq!(
            exit.roots_after,
            exit.roots_before - 3,
            "sibling fuel: each retire shortens the root vector by exactly its three slots"
        );
        assert_eq!(
            exit.collections_before, exit.collections_after,
            "sibling fuel: retire does not collect"
        );
        assert_eq!(
            exit.scan_before, exit.scan_after,
            "sibling fuel: retire does not advance a scan"
        );
        assert!(exit.token_open_before);
        assert!(exit.stale_userdata && exit.stale_closure && exit.stale_receiver);
    }
    let sweep = scope
        .sweep
        .as_ref()
        .unwrap_or_else(|| panic!("sibling fuel: the final guest collection must run"));
    assert_eq!(
        sweep.collections_after,
        sweep.collections_before + 1,
        "sibling fuel: the final guest collection is one real collection"
    );
    assert!(
        sweep.weak_cleared && sweep.orphan_dead && sweep.prepare_key_still_null,
        "sibling fuel: the final collection clears its independent weak orphan"
    );
    assert_body_weak_swept(sweep, &body, true);
    assert!(
        !sweep.successor_alive && !sweep.successor_token_open,
        "sibling fuel: after B's retire the final collection expires B"
    );
    assert_eq!(
        sweep.successor_generation,
        prepared.successor.generation() + 1,
        "sibling fuel: B's slot advances exactly one generation after its retire"
    );
    assert!(
        sweep.receiver_alive,
        "sibling fuel: the prepare frame's receiver root survives the final collection"
    );
    assert_eq!(
        sweep.queue_len, 0,
        "sibling fuel: no owner is left queued after the final collection"
    );
    assert_eq!(
        heap_query(&mut run.vm, |heap| Ok(heap.current_frame())),
        Some(prepared.root_frame),
        "sibling fuel: the outer prepare frame must remain top after resume"
    );
    assert!(
        published_pending(run).is_empty(),
        "sibling fuel: the pending queue is empty after both commits"
    );
    assert_eq!(
        published_slot_generation(run, prepared.successor),
        prepared.successor.generation() + 1,
        "sibling fuel: B's final generation is observable after resume"
    );
    assert!(
        !token_borrows(run, prepared.successor_raw),
        "sibling fuel: B's real token is closed after the final collection"
    );
    let all_entries = typed_callback_entries(run);
    let finalizer_entries: Vec<_> = all_entries
        .iter()
        .copied()
        .filter(|entry| entry.label == "target-enter" || entry.label == "alternate-enter")
        .collect();
    assert_eq!(
        finalizer_entries.len(),
        2,
        "sibling fuel: exactly two finalizer entries, saw {:?}",
        run.witness.entries
    );
    assert_eq!(
        finalizer_entries
            .iter()
            .filter(|entry| entry.label == "alternate-enter")
            .count(),
        1,
        "sibling fuel: the replacement finalizer ran exactly once"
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
        "sibling fuel: each in-body host call runs once in its own finalizer frame"
    );
}

/// Fuel pause exactly before B's own `CallValue(2)`: the parent has not taken
/// the three evaluated operands and B has not been entered. One add-fuel and
/// one resume on the same VM must then finish the original run.
#[test]
fn sibling_dispatch_fuel_pause_before_b_callvalue_resumes_once() {
    let compiled = super::compile_arm(super::Arm::SiblingDispatch);
    let window = decode_b_fuel_window(&compiled);
    eprintln!(
        "LUA_SIBLING_FUEL arm=before-b-callvalue parent={} commit_ip={} resume_ip={} call_ip={} return_ip={} boundary_ticks={} instructions={:?}",
        window.parent_prototype,
        window.commit_ip,
        window.resume_ip,
        window.call_ip,
        window.return_ip,
        window.boundary_ticks,
        window.instructions,
    );
    let budget = window.boundary_ticks;
    let mut paused = super::run_sibling_fuel_pause(compiled, budget);
    let (prepared, _frame_b) = assert_b_commit_pause_common(&paused.pause, &window, budget);

    assert_eq!(
        paused.pause.ip, window.call_ip,
        "the parent must stop on the exact B CallValue opcode"
    );
    assert_eq!(
        paused.pause.frames.len(),
        2,
        "the pause before B's call must still have only the chunk and parent frames"
    );
    let parent_frame = paused
        .pause
        .frames
        .last()
        .expect("the parent frame must be top");
    assert_eq!(
        parent_frame.prototype_id,
        Some(window.parent_prototype),
        "the top execution frame must still be the parent"
    );
    assert_eq!(
        paused.pause.frames[0].prototype_id, None,
        "the outer frame must be the compiled chunk"
    );
    let chunk_call = paused
        .run
        .call_sites
        .iter()
        .find(|site| site.owner.is_none() && site.argc == 9)
        .expect("the chunk's own parent call must be decoded");
    assert_eq!(
        parent_frame.continuation,
        VmFrameContinuation::ResumeBytecode {
            return_ip: chunk_call.return_ip
        },
        "the parent frame must still carry its real chunk continuation"
    );
    let base = parent_frame.operand_stack_base;
    assert_eq!(
        paused.pause.stack.len(),
        base + 3,
        "the three evaluated operands must still be on the parent stack"
    );
    let Value::Callable(callee) = &paused.pause.stack[base] else {
        panic!(
            "the first pending operand must be the B callable, saw {:?}",
            paused.pause.stack[base]
        );
    };
    let Value::Callable(alternate) = &paused.pause.witness.commits[1].callable else {
        panic!("B's commit operand is not callable");
    };
    assert!(
        std::sync::Arc::ptr_eq(callee, alternate),
        "the pending callable must be the exact alternate Arc B committed"
    );
    let Value::Array(receiver) = &paused.pause.stack[base + 1] else {
        panic!(
            "the second pending operand must be the receiver array, saw {:?}",
            paused.pause.stack[base + 1]
        );
    };
    let Some(Value::Array(issued)) = paused.pause.witness.issued_table.as_ref() else {
        panic!("the issued receiver carrier must be an array");
    };
    assert!(
        std::sync::Arc::ptr_eq(receiver, issued),
        "the pending receiver must be the exact issued carrier Arc"
    );
    assert_eq!(
        paused.pause.stack[base + 2],
        Value::Int(prepared.successor_raw),
        "the third pending operand must be B's real token"
    );
    assert_ne!(
        Some(paused.pause.ip),
        paused.pause.b_entry_ip,
        "the pause must be before B's prototype entry"
    );
    assert_sibling_pause_resumed_once(&mut paused);
}

/// Fuel pause immediately after B's real child frame is installed, before its
/// first instruction. The same VM must then finish the original run once.
#[test]
fn sibling_dispatch_fuel_pause_after_b_frame_install_resumes_once() {
    let compiled = super::compile_arm(super::Arm::SiblingDispatch);
    let window = decode_b_fuel_window(&compiled);
    eprintln!(
        "LUA_SIBLING_FUEL arm=after-b-frame-install parent={} commit_ip={} resume_ip={} call_ip={} return_ip={} boundary_ticks={} budget={} instructions={:?}",
        window.parent_prototype,
        window.commit_ip,
        window.resume_ip,
        window.call_ip,
        window.return_ip,
        window.boundary_ticks,
        window.boundary_ticks + 1,
        window.instructions,
    );
    let budget = window.boundary_ticks + 1;
    let mut paused = super::run_sibling_fuel_pause(compiled, budget);
    let (prepared, _frame_b) = assert_b_commit_pause_common(&paused.pause, &window, budget);

    let alternate_prototype = paused
        .pause
        .b_prototype
        .expect("the B commit callable must have a prototype");
    let entry_ip = paused
        .pause
        .b_entry_ip
        .expect("the B prototype must resolve to a real script entry");
    assert_eq!(
        paused.pause.ip, entry_ip,
        "the pause must be exactly at B's prototype entry"
    );
    assert_eq!(
        paused.pause.frames.len(),
        3,
        "the installed B frame must sit on the chunk and parent frames"
    );
    let parent_frame = &paused.pause.frames[1];
    assert_eq!(
        parent_frame.prototype_id,
        Some(window.parent_prototype),
        "the parent frame must still be the caller of the installed B frame"
    );
    let child = paused
        .pause
        .frames
        .last()
        .expect("the installed B frame must be top");
    assert_eq!(
        child.prototype_id,
        Some(alternate_prototype),
        "the installed frame must be B's own prototype"
    );
    assert_eq!(
        child.continuation,
        VmFrameContinuation::ResumeBytecode {
            return_ip: window.return_ip
        },
        "the B frame must resume at the parent CallValue's next instruction"
    );
    assert_eq!(
        paused.pause.stack.len(),
        parent_frame.operand_stack_base,
        "CallValue must have consumed exactly the three pending operands"
    );
    let prototype = &paused.run.prototypes[alternate_prototype as usize];
    assert_eq!(
        prototype.parameter_slots.len(),
        2,
        "B's prototype must declare its two real parameters"
    );
    assert!(
        child.local_count > prototype.parameter_slots[1] as usize,
        "the installed B frame must contain its declared parameter slots"
    );
    let first_slot = child.local_base + prototype.parameter_slots[0] as usize;
    let second_slot = child.local_base + prototype.parameter_slots[1] as usize;
    let Value::Array(child_receiver) = &paused.pause.locals[first_slot] else {
        panic!(
            "B's first formal must be the receiver array, saw {:?}",
            paused.pause.locals[first_slot]
        );
    };
    let Some(Value::Array(issued)) = paused.pause.witness.issued_table.as_ref() else {
        panic!("the issued receiver carrier must be an array");
    };
    assert!(
        std::sync::Arc::ptr_eq(child_receiver, issued),
        "B's first formal must be the exact issued carrier Arc"
    );
    assert_eq!(
        paused.pause.locals[second_slot],
        Value::Int(prepared.successor_raw),
        "B's second formal must be its real token"
    );
    assert_sibling_pause_resumed_once(&mut paused);
}
