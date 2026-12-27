//! Root-frame identity, exhaustion, and cross-heap lifetime.
//!
//! TypeScript's carrier resolves a root frame against the heap that owns it,
//! and a node generation is refused once it cannot advance past the maximum.
//! These tests use that identity rule only: Lua tables, closures, upvalues,
//! and userdata stay on this heap's existing root quota. A passing test is a
//! collection count plus which objects are still alive, not an error alone.

use super::{
    HeapError, HeapLimits, LuaHeap, PublishHalt, RootFrameId, SavedTailPhase, SavedTailState,
    ScanMeter, TableRef, TailResume,
};
use vm::Value;

fn limits() -> HeapLimits {
    HeapLimits {
        nodes: 8,
        roots: 8,
        edges: 4,
        max_generation: 8,
    }
}

fn heap() -> LuaHeap {
    LuaHeap::new(limits())
}

struct Quiet {
    root_slots: u32,
    live_roots: u32,
    frame: Option<RootFrameId>,
    meter: ScanMeter,
    tail: Option<SavedTailState>,
}

fn quiet(heap: &LuaHeap) -> Quiet {
    let stats = heap.stats();
    Quiet {
        root_slots: stats.root_slots,
        live_roots: stats.live_roots,
        frame: heap.current_frame(),
        meter: heap.scan_meter(),
        tail: heap.saved_tail_state(),
    }
}

fn assert_unchanged(heap: &LuaHeap, before: &Quiet) {
    let after = quiet(heap);
    assert_eq!(after.root_slots, before.root_slots, "root storage");
    assert_eq!(after.live_roots, before.live_roots, "live roots");
    assert_eq!(after.frame, before.frame, "top frame");
    assert_eq!(after.meter, before.meter, "scan meter");
    assert_eq!(after.tail, before.tail, "sweep tail");
}

fn finish(heap: &mut LuaHeap, before_collections: u32) -> super::CollectReport {
    let report = heap.collect();
    assert_eq!(
        heap.stats().collections,
        before_collections + 1,
        "the oracle is a completed collection, not a refused constructor"
    );
    report
}

fn enter_plain(heap: &mut LuaHeap, keep: TableRef) -> Result<RootFrameId, HeapError> {
    let frame = heap.enter_roots(1)?;
    heap.write_root(frame, 0, keep)?;
    Ok(frame)
}

fn enter_shared(heap: &mut LuaHeap, keep: TableRef) -> Result<RootFrameId, HeapError> {
    heap.enter_shared_roots(&[keep], &[])
}

fn enter_capture(heap: &mut LuaHeap, keep: TableRef) -> Result<RootFrameId, HeapError> {
    let closure = heap.alloc_closure()?;
    heap.enter_capture_roots(closure, keep, false)
}

fn enter_collect(heap: &mut LuaHeap, keep: TableRef) -> Result<RootFrameId, HeapError> {
    let tables = [keep];
    let prepared = heap.prepare_collect_roots(&tables)?;
    heap.install_collect_roots(prepared)
        .ok_or(HeapError::NoRootFrame)
}

fn foreign_leave_must_not_drop(
    enter: fn(&mut LuaHeap, TableRef) -> Result<RootFrameId, HeapError>,
) {
    let mut local = heap();
    let mut foreign = heap();
    let keep = local.alloc().expect("local table");
    let local_frame = enter(&mut local, keep).expect("local frame");
    let foreign_keep = foreign.alloc().expect("foreign table");
    let foreign_frame = enter(&mut foreign, foreign_keep).expect("foreign frame");
    assert_eq!(
        local_frame.parts(),
        foreign_frame.parts(),
        "the two heaps issued the same index and generation"
    );
    let before = quiet(&local);
    let collections = local.stats().collections;
    let left = local.leave_roots(foreign_frame);
    let after_refusal = quiet(&local);
    let report = finish(&mut local, collections);
    assert!(
        local.alive(keep),
        "a frame issued by another heap must not retire this heap's root"
    );
    assert_eq!(report.live_nodes, 1, "only the local root survives");
    assert_eq!(report.marked_nodes, 1);
    assert_eq!(left, Err(HeapError::WrongDomain));
    assert_eq!(after_refusal.root_slots, before.root_slots);
    assert_eq!(after_refusal.live_roots, before.live_roots);
    assert_eq!(after_refusal.frame, before.frame);
    assert_eq!(after_refusal.meter, before.meter);
    assert_eq!(after_refusal.tail, before.tail);
    local
        .write_root(local_frame, 0, keep)
        .expect("frame still accepts its own root");
    local
        .leave_roots(local_frame)
        .expect("issuing heap can still leave");
}

#[test]
fn enter_roots_frame_is_not_accepted_by_another_heap() {
    foreign_leave_must_not_drop(enter_plain);
}

#[test]
fn enter_shared_roots_frame_is_not_accepted_by_another_heap() {
    foreign_leave_must_not_drop(enter_shared);
}

#[test]
fn enter_capture_roots_frame_is_not_accepted_by_another_heap() {
    foreign_leave_must_not_drop(enter_capture);
}

#[test]
fn install_collect_roots_frame_is_not_accepted_by_another_heap() {
    foreign_leave_must_not_drop(enter_collect);
}

#[test]
fn foreign_frame_does_not_root_table_closure_upvalue_or_userdata() {
    let mut local = heap();
    let mut foreign = heap();
    let frame = local.enter_roots(4).expect("local frame");
    let other = foreign.enter_roots(4).expect("foreign frame");
    assert_eq!(frame.parts(), other.parts());
    let keep = local.alloc().expect("control table");
    let table = local.alloc().expect("table");
    let closure = local.alloc_closure().expect("closure");
    let cell = local.alloc_upvalue().expect("upvalue");
    let userdata = local.alloc_userdata().expect("userdata");
    local.write_root(frame, 0, keep).expect("control root");
    let collections = local.stats().collections;
    let wrote_table = local.write_root(other, 1, table);
    let wrote_closure = local.write_closure_root(other, 1, closure);
    let wrote_cell = local.write_upvalue_root(other, 2, cell);
    let wrote_userdata = local.write_userdata_root(other, 3, userdata);
    let report = finish(&mut local, collections);
    assert!(local.alive(keep), "control stays on the issuing frame");
    assert!(!local.alive(table), "foreign frame must not root a table");
    assert!(
        !local.closure_alive(closure),
        "foreign frame must not root a closure"
    );
    assert!(
        !local.upvalue_alive(cell),
        "foreign frame must not root an upvalue"
    );
    assert!(
        !local.userdata_alive(userdata),
        "foreign frame must not root userdata"
    );
    assert_eq!(report.live_nodes, 1);
    assert_eq!(wrote_table, Err(HeapError::WrongDomain));
    assert_eq!(wrote_closure, Err(HeapError::WrongDomain));
    assert_eq!(wrote_cell, Err(HeapError::WrongDomain));
    assert_eq!(wrote_userdata, Err(HeapError::WrongDomain));
    assert_eq!(local.rooted_table(frame, 0).unwrap(), Some(keep));
}

#[test]
fn foreign_clear_does_not_drop_the_issuing_frame_root() {
    let mut local = heap();
    let mut foreign = heap();
    let keep = local.alloc().expect("table");
    let frame = enter_plain(&mut local, keep).expect("frame");
    let other_keep = foreign.alloc().expect("foreign table");
    let other = enter_plain(&mut foreign, other_keep).expect("foreign frame");
    assert_eq!(frame.parts(), other.parts());
    let before = quiet(&local);
    let cleared = local.clear_root(other, 0);
    assert_unchanged(&local, &before);
    let collections = local.stats().collections;
    let report = finish(&mut local, collections);
    assert!(local.alive(keep));
    assert_eq!(report.live_nodes, 1);
    assert_eq!(cleared, Err(HeapError::WrongDomain));
}

#[test]
fn exhausted_generation_does_not_reissue_or_keep_a_new_table() {
    let mut heap = heap();
    let control_frame = heap.enter_roots(1).expect("control frame");
    let control = heap.alloc().expect("control");
    heap.write_root(control_frame, 0, control)
        .expect("root control");
    heap.plant_next_frame_generation(u32::MAX);
    let fresh = heap.alloc().expect("fresh");
    let before = quiet(&heap);
    let collections = heap.stats().collections;
    let first = heap.enter_roots(1);
    assert_eq!(first, Err(HeapError::GenerationExhausted));
    assert_unchanged(&heap, &before);
    let report = finish(&mut heap, collections);
    assert!(heap.alive(control), "the already rooted control stays");
    assert!(
        !heap.alive(fresh),
        "an exhausted reissue must not keep the new table"
    );
    assert_eq!(report.live_nodes, 1);
    assert_eq!(report.marked_nodes, 1);
    heap.write_root(control_frame, 0, control)
        .expect("control frame still writable");
    heap.clear_root(control_frame, 0)
        .expect("control frame still clearable");
    heap.leave_roots(control_frame)
        .expect("control frame still leaves");
    let drained = heap.collect();
    assert_eq!(drained.live_nodes, 0);
    assert!(!heap.alive(control));
    assert_eq!(heap.stats().collections, collections + 2);
}

#[test]
fn shared_capture_and_collect_entry_refuse_exhausted_generation() {
    let mut shared = heap();
    shared.plant_next_frame_generation(u32::MAX);
    let shared_table = shared.alloc().expect("shared table");
    let before_shared = quiet(&shared);
    let shared_collections = shared.stats().collections;
    let shared_entered = shared.enter_shared_roots(&[shared_table], &[]);
    assert_eq!(shared_entered, Err(HeapError::GenerationExhausted));
    assert_unchanged(&shared, &before_shared);
    let shared_report = finish(&mut shared, shared_collections);
    assert!(!shared.alive(shared_table));
    assert_eq!(shared_report.live_nodes, 0);

    let mut capture = heap();
    capture.plant_next_frame_generation(u32::MAX);
    let capture_table = capture.alloc().expect("capture table");
    let capture_closure = capture.alloc_closure().expect("capture closure");
    let before_capture = quiet(&capture);
    let capture_collections = capture.stats().collections;
    let capture_entered = capture.enter_capture_roots(capture_closure, capture_table, false);
    assert_eq!(capture_entered, Err(HeapError::GenerationExhausted));
    assert_unchanged(&capture, &before_capture);
    let capture_report = finish(&mut capture, capture_collections);
    assert!(!capture.alive(capture_table));
    assert!(!capture.closure_alive(capture_closure));
    assert_eq!(capture_report.live_nodes, 0);

    let mut collect_heap = heap();
    let control_frame = collect_heap.enter_roots(1).expect("control");
    let control = collect_heap.alloc().expect("control table");
    collect_heap
        .write_root(control_frame, 0, control)
        .expect("root control");
    collect_heap.plant_next_frame_generation(u32::MAX);
    let fresh = collect_heap.alloc().expect("collect table");
    let before_collect = quiet(&collect_heap);
    let collect_collections = collect_heap.stats().collections;
    let tables = [fresh];
    let prepared = collect_heap.prepare_collect_roots(&tables);
    assert_eq!(
        prepared.as_ref().map(|_| ()),
        Err(&HeapError::GenerationExhausted)
    );
    assert_unchanged(&collect_heap, &before_collect);
    let collect_report = finish(&mut collect_heap, collect_collections);
    assert!(collect_heap.alive(control));
    assert!(!collect_heap.alive(fresh));
    assert_eq!(collect_report.live_nodes, 1);
    collect_heap
        .leave_roots(control_frame)
        .expect("control frame still leaves after a refused collect entry");
}

#[test]
fn reentry_after_leave_does_not_let_the_old_id_keep_a_new_table() {
    let mut heap = heap();
    let control = heap.alloc().expect("control");
    let outer = heap.enter_roots(1).expect("outer");
    heap.write_root(outer, 0, control).expect("root control");
    let first = heap.enter_roots(1).expect("first");
    heap.leave_roots(first).expect("leave first");
    let fresh = heap.alloc().expect("fresh");
    let second = heap.enter_roots(1).expect("second");
    assert_ne!(first.parts(), second.parts());
    let collections = heap.stats().collections;
    let wrote = heap.write_root(first, 0, fresh);
    let report = finish(&mut heap, collections);
    assert!(heap.alive(control));
    assert!(!heap.alive(fresh));
    assert_eq!(
        report.live_nodes, 1,
        "only the outer control is a live node"
    );
    assert_eq!(wrote, Err(HeapError::StaleFrame));
    let _ = second;
}

#[test]
fn same_heap_parts_still_root_the_issuing_frame() {
    let mut heap = heap();
    let frame = heap.enter_roots(1).expect("frame");
    let (index, generation) = frame.parts();
    let rebuilt = RootFrameId::from_parts(index, generation);
    let table = heap.alloc().expect("table");
    heap.write_root(rebuilt, 0, table)
        .expect("IR pair roots this heap");
    let report = heap.collect();
    assert!(heap.alive(table));
    assert_eq!(report.live_nodes, 1);
    assert_eq!(heap.stats().collections, 1);
    heap.clear_root(rebuilt, 0).expect("same pair clears");
    heap.leave_roots(rebuilt).expect("same pair leaves");
}

#[test]
fn same_frame_keeps_each_object_kind_until_clear_or_leave() {
    let mut heap = heap();
    let frame = heap.enter_roots(4).expect("frame");
    let table = heap.alloc().expect("table");
    let closure = heap.alloc_closure().expect("closure");
    let cell = heap.alloc_upvalue().expect("upvalue");
    let userdata = heap.alloc_userdata().expect("userdata");
    heap.write_root(frame, 0, table).expect("table root");
    heap.write_closure_root(frame, 1, closure)
        .expect("closure root");
    heap.write_upvalue_root(frame, 2, cell)
        .expect("upvalue root");
    heap.write_userdata_root(frame, 3, userdata)
        .expect("userdata root");
    let kept = heap.collect();
    assert_eq!(kept.live_nodes, 4);
    assert!(heap.alive(table));
    assert!(heap.closure_alive(closure));
    assert!(heap.upvalue_alive(cell));
    assert!(heap.userdata_alive(userdata));
    heap.clear_root(frame, 0).expect("clear table");
    let cleared = heap.collect();
    assert!(!heap.alive(table));
    assert_eq!(cleared.live_nodes, 3);
    assert!(heap.closure_alive(closure));
    heap.leave_roots(frame).expect("leave");
    let dropped = heap.collect();
    assert_eq!(dropped.live_nodes, 0);
    assert!(!heap.closure_alive(closure));
    assert!(!heap.upvalue_alive(cell));
    assert!(!heap.userdata_alive(userdata));
    assert_eq!(heap.stats().collections, 3);
}

#[test]
fn full_root_capacity_does_not_mutate_or_keep_the_new_table() {
    let mut heap = LuaHeap::new(HeapLimits {
        nodes: 4,
        roots: 1,
        edges: 1,
        max_generation: 4,
    });
    let frame = heap.enter_roots(1).expect("only root slot");
    let keep = heap.alloc().expect("control");
    heap.write_root(frame, 0, keep).expect("root control");
    let fresh = heap.alloc().expect("fresh");
    let before = quiet(&heap);
    let refused = heap.enter_roots(1);
    assert_eq!(refused, Err(HeapError::RootCapacity));
    assert_unchanged(&heap, &before);
    let collections = heap.stats().collections;
    let report = finish(&mut heap, collections);
    assert!(heap.alive(keep));
    assert!(!heap.alive(fresh));
    assert_eq!(report.live_nodes, 1);
    heap.leave_roots(frame).expect("still leaves");
}

#[test]
fn slot_past_width_and_non_top_leave_do_not_change_liveness() {
    let mut heap = heap();
    let outer_table = heap.alloc().expect("outer");
    let outer = heap.enter_roots(1).expect("outer frame");
    heap.write_root(outer, 0, outer_table).expect("root outer");
    let inner = heap.enter_roots(1).expect("inner frame");
    let extra = heap.alloc().expect("extra");
    let before = quiet(&heap);
    let wide = heap.write_root(inner, 1, extra);
    let retired = heap.leave_roots(outer);
    assert_eq!(wide, Err(HeapError::StaleFrame));
    assert_eq!(retired, Err(HeapError::StaleFrame));
    assert_unchanged(&heap, &before);
    let collections = heap.stats().collections;
    let report = finish(&mut heap, collections);
    assert!(heap.alive(outer_table));
    assert!(!heap.alive(extra));
    assert_eq!(report.live_nodes, 1);
    heap.leave_roots(inner).expect("top still leaves");
    heap.leave_roots(outer)
        .expect("outer leaves after the top is gone");
}

#[test]
fn foreign_handle_is_not_rooted_and_occupied_slot_is_not_displaced() {
    let mut local = heap();
    let mut foreign = heap();
    let frame = local.enter_roots(1).expect("frame");
    let keep = local.alloc().expect("occupant");
    local.write_root(frame, 0, keep).expect("occupy");
    let foreign_table = foreign.alloc().expect("foreign handle");
    let before = quiet(&local);
    let refused = local.write_root(frame, 0, foreign_table);
    assert_eq!(refused, Err(HeapError::WrongDomain));
    assert_unchanged(&local, &before);
    let occupied = local.pending_finalizer_root_slot(frame, 0);
    assert_eq!(
        occupied,
        Err(HeapError::Scope(
            "lua pending finalizer root slot is occupied".to_string()
        ))
    );
    assert_unchanged(&local, &before);
    let collections = local.stats().collections;
    let report = finish(&mut local, collections);
    assert!(local.alive(keep));
    assert!(
        foreign.alive(foreign_table),
        "the foreign handle stays on its own heap"
    );
    assert_eq!(local.rooted_table(frame, 0).unwrap(), Some(keep));
    assert_eq!(report.live_nodes, 1);
}

#[test]
fn stale_write_during_a_parked_mark_does_not_move_the_meter() {
    let mut heap = heap();
    let frame = heap.enter_roots(1).expect("frame");
    let keep = heap.alloc().expect("keep");
    let extra = heap.alloc().expect("extra");
    heap.write_root(frame, 0, keep).expect("root");
    heap.open_private_step().expect("park mark");
    let before = quiet(&heap);
    let stale = RootFrameId::from_parts(frame.parts().0, frame.parts().1.wrapping_add(1));
    let refused = heap.write_root(stale, 0, extra);
    assert_eq!(refused, Err(HeapError::StaleFrame));
    assert_unchanged(&heap, &before);
    assert_eq!(heap.rooted_table(frame, 0).unwrap(), Some(keep));
    heap.abandon_mark();
    let collections = heap.stats().collections;
    let report = finish(&mut heap, collections);
    assert!(heap.alive(keep));
    assert!(!heap.alive(extra));
    assert_eq!(report.live_nodes, 1);
}

#[test]
fn foreign_write_during_a_parked_mark_does_not_keep_the_object() {
    let mut local = heap();
    let mut foreign = heap();
    let frame = local.enter_roots(2).expect("local");
    let other = foreign.enter_roots(2).expect("foreign");
    assert_eq!(frame.parts(), other.parts());
    let keep = local.alloc().expect("keep");
    let extra = local.alloc().expect("extra");
    local.write_root(frame, 0, keep).expect("root");
    local.open_private_step().expect("park mark");
    let before = quiet(&local);
    let wrote = local.write_root(other, 1, extra);
    assert_eq!(wrote, Err(HeapError::WrongDomain));
    assert_unchanged(&local, &before);
    local.abandon_mark();
    let collections = local.stats().collections;
    let report = finish(&mut local, collections);
    assert!(local.alive(keep));
    assert!(
        !local.alive(extra),
        "a foreign frame must not root through a parked mark"
    );
    assert_eq!(report.live_nodes, 1);
    assert_eq!(report.marked_nodes, 1);
}

#[test]
fn two_vms_do_not_accept_each_others_issued_frame() {
    crate::support::with_idle_vm(|left| {
        crate::support::with_idle_vm(|right| {
            let limits = HeapLimits::production();
            heap_install(left, limits);
            heap_install(right, limits);
            let frame_left = heap_enter(left, 1);
            let frame_right = heap_enter(right, 1);
            assert_eq!(frame_left.parts(), frame_right.parts());
            let rooted_token = heap_publish(right);
            let rooted = borrowed_table(right, &rooted_token);
            heap_write(right, frame_right, rooted);
            let dropped_token = heap_publish(right);
            let dropped = borrowed_table(right, &dropped_token);
            let left_id = frame_left;
            let refused = heap_leave(right, left_id);
            let report = heap_collect(right);
            assert!(
                token_open(right, &rooted_token),
                "the issuing VM's rooted token stays open"
            );
            assert!(
                !token_open(right, &dropped_token),
                "the unrooted token is closed by the same collection"
            );
            assert!(heap_alive(right, rooted));
            assert!(!heap_alive(right, dropped));
            assert!(report.live_nodes >= 1);
            assert_eq!(refused, Err(HeapError::WrongDomain));
        });
    });
}

fn foreign_name_that_misses(local: &LuaHeap) -> RootFrameId {
    let mut foreign = heap();
    let first = foreign.enter_roots(1).expect("foreign first");
    foreign.leave_roots(first).expect("foreign leave");
    let other = foreign.enter_roots(1).expect("foreign second");
    if let Some(local_frame) = local.current_frame() {
        assert_ne!(
            other.parts(),
            local_frame.parts(),
            "the foreign name must not collide with the local top"
        );
    }
    other
}

fn refuse_foreign_name(local: &mut LuaHeap, other: RootFrameId, fresh: TableRef) {
    assert_eq!(local.leave_roots(other), Err(HeapError::WrongDomain));
    assert_eq!(
        local.write_root(other, 0, fresh),
        Err(HeapError::WrongDomain)
    );
    assert_eq!(local.clear_root(other, 0), Err(HeapError::WrongDomain));
    assert_eq!(
        local.release_return_destination(other, 0),
        Err(HeapError::WrongDomain)
    );
    assert_eq!(
        local.retire_published_root_frame(other).map(|_| ()),
        Err(HeapError::WrongDomain)
    );
}

#[test]
fn a_noncolliding_foreign_frame_is_wrong_domain_before_lookup() {
    let mut local = heap();
    let keep = local.alloc().expect("keep");
    let frame = enter_plain(&mut local, keep).expect("frame");
    let other = foreign_name_that_misses(&local);
    let fresh = local.alloc().expect("fresh");
    let before = quiet(&local);
    refuse_foreign_name(&mut local, other, fresh);
    assert_unchanged(&local, &before);
    assert_eq!(local.rooted_table(frame, 0).unwrap(), Some(keep));
    let collections = local.stats().collections;
    let report = finish(&mut local, collections);
    assert!(local.alive(keep));
    assert!(!local.alive(fresh));
    assert_eq!(report.live_nodes, 1);
}

#[test]
fn an_empty_heap_refuses_a_foreign_frame_before_no_frame_or_sweep() {
    let mut local = heap();
    let other = foreign_name_that_misses(&local);
    let fresh = local.alloc().expect("fresh");
    let before = quiet(&local);
    refuse_foreign_name(&mut local, other, fresh);
    assert_unchanged(&local, &before);
    assert!(local.current_frame().is_none());
    let collections = local.stats().collections;
    let report = finish(&mut local, collections);
    assert!(!local.alive(fresh));
    assert_eq!(report.live_nodes, 0);
}

#[test]
fn a_foreign_frame_is_wrong_domain_before_either_sweep_phase() {
    let mut local = heap();
    let frame = local.enter_roots(4).expect("frame");
    let keep = local.alloc().expect("keep");
    let extra = local.alloc().expect("extra");
    local.write_root(frame, 0, keep).expect("root");
    let other = foreign_name_that_misses(&local);
    let marked = local.mark_and_doomed_tokens();
    assert!(matches!(
        local.halt_at_publish(marked.modes),
        PublishHalt::Published { .. }
    ));
    let release = local.saved_tail_state().expect("release tail");
    assert_eq!(release.phase, SavedTailPhase::Release);
    assert_eq!(release.dead_len, 1);
    let before_release = quiet(&local);
    refuse_foreign_name(&mut local, other, extra);
    assert_unchanged(&local, &before_release);
    assert_eq!(local.saved_tail_state(), Some(release));

    assert!(matches!(local.resume_sweep_tail(2), TailResume::Paused));
    let roots = local.saved_tail_state().expect("roots tail");
    assert_eq!(roots.phase, SavedTailPhase::Roots);
    let before_roots = quiet(&local);
    refuse_foreign_name(&mut local, other, extra);
    assert_unchanged(&local, &before_roots);
    assert_eq!(local.saved_tail_state(), Some(roots));
    assert!(matches!(
        local.resume_sweep_tail(u64::MAX),
        TailResume::Completed(_)
    ));
    assert!(local.saved_tail_state().is_none());
    assert!(local.alive(keep));
    assert!(!local.alive(extra));

    let collections = local.stats().collections;
    let report = finish(&mut local, collections);
    assert!(local.alive(keep));
    assert!(!local.alive(extra));
    assert_eq!(report.live_nodes, 1);
}

#[test]
fn a_retired_name_matches_without_authorizing_a_write() {
    let mut local = heap();
    let issued = local.enter_roots(1).expect("frame");
    let keep = local.alloc().expect("keep");
    local.write_root(issued, 0, keep).expect("root");
    local.leave_roots(issued).expect("leave");
    let name = RootFrameId::from_parts(issued.parts().0, issued.parts().1);
    assert_eq!(local.root_frames_match(issued, name), Ok(true));
    let fresh = local.alloc().expect("fresh");
    let before = quiet(&local);
    assert_eq!(local.write_root(name, 0, fresh), Err(HeapError::StaleFrame));
    assert_eq!(
        local.write_root(issued, 0, fresh),
        Err(HeapError::StaleFrame)
    );
    assert_unchanged(&local, &before);
    let collections = local.stats().collections;
    let report = finish(&mut local, collections);
    assert!(!local.alive(fresh));
    assert!(!local.alive(keep));
    assert_eq!(report.live_nodes, 0);
}

#[test]
fn zero_generation_does_not_reissue_or_keep_a_new_table() {
    let mut local = heap();
    let control_frame = local.enter_roots(1).expect("control frame");
    let control = local.alloc().expect("control");
    local
        .write_root(control_frame, 0, control)
        .expect("root control");
    local.plant_next_frame_generation(0);
    let fresh = local.alloc().expect("fresh");
    let before = quiet(&local);
    let collections = local.stats().collections;
    assert_eq!(local.enter_roots(1), Err(HeapError::GenerationExhausted));
    assert_unchanged(&local, &before);
    let report = finish(&mut local, collections);
    assert!(local.alive(control));
    assert!(!local.alive(fresh));
    assert_eq!(report.live_nodes, 1);
    local
        .leave_roots(control_frame)
        .expect("control frame still leaves");
}

fn heap_install(vm: &mut vm::Vm, limits: HeapLimits) {
    let mut host = vm.host_context();
    crate::heap::install(&mut host, limits).expect("install");
}

fn heap_enter(vm: &mut vm::Vm, width: u32) -> RootFrameId {
    let mut host = vm.host_context();
    crate::heap::with_heap(&mut host, |heap| heap.enter_roots(width)).expect("enter")
}

fn heap_publish(vm: &mut vm::Vm) -> Value {
    let mut host = vm.host_context();
    crate::heap::publish(&mut host).expect("publish")
}

fn heap_write(vm: &mut vm::Vm, frame: RootFrameId, table: TableRef) {
    let mut host = vm.host_context();
    crate::heap::with_heap(&mut host, |heap| heap.write_root(frame, 0, table)).expect("write")
}

fn heap_leave(vm: &mut vm::Vm, frame: RootFrameId) -> Result<(), HeapError> {
    let mut host = vm.host_context();
    crate::heap::with_heap(&mut host, |heap| heap.leave_roots(frame))
}

fn heap_collect(vm: &mut vm::Vm) -> super::CollectReport {
    let mut host = vm.host_context();
    crate::heap::collect(&mut host).expect("collect")
}

fn heap_alive(vm: &mut vm::Vm, table: TableRef) -> bool {
    let mut host = vm.host_context();
    crate::heap::with_heap(&mut host, |heap| Ok(heap.alive(table))).expect("alive")
}

fn borrowed_table(vm: &mut vm::Vm, value: &Value) -> TableRef {
    let Value::Int(raw) = value else {
        panic!("published value is not a token");
    };
    let token = vm::ResourceHandle::from_raw(u64::try_from(*raw).expect("raw")).expect("handle");
    let host = vm.host_context();
    let key = crate::heap::LuaTableResource::key();
    host.borrow_resource_with_key::<crate::heap::LuaTableResource>(token, &key)
        .expect("open token")
        .table()
}

fn token_open(vm: &mut vm::Vm, value: &Value) -> bool {
    let Value::Int(raw) = value else {
        return false;
    };
    let Ok(raw) = u64::try_from(*raw) else {
        return false;
    };
    let Ok(token) = vm::ResourceHandle::from_raw(raw) else {
        return false;
    };
    let host = vm.host_context();
    let key = crate::heap::LuaTableResource::key();
    host.borrow_resource_with_key::<crate::heap::LuaTableResource>(token, &key)
        .is_ok()
}
