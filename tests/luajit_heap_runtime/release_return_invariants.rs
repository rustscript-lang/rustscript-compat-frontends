use crate::heap::{
    self, HeapError, HeapLimits, LuaHeap, RootFrameId, SavedTailPhase, StepOutcome, TableRef,
};
use crate::support::with_idle_vm;
use vm::{HostContext, Value};

struct Fixture {
    caller: RootFrameId,
    callee: RootFrameId,
    value: Value,
    table: TableRef,
}

fn fixture(host: &mut HostContext<'_>) -> Fixture {
    heap::install(host, HeapLimits::production()).expect("install heap");
    let (caller, callee) = heap::with_heap(host, |heap| {
        Ok((heap.enter_roots(1)?, heap.enter_roots(1)?))
    })
    .expect("direct caller and callee");
    let value = heap::publish_guest(host).expect("issue the returned table");
    let table = heap::with_heap(host, |heap| match heap.guest_class(&value) {
        heap::GuestClass::Table(table) => Ok(table),
        _ => Err(HeapError::StaleHandle),
    })
    .expect("issued identity");
    heap::with_heap(host, |heap| heap.write_root(callee, 0, table))
        .expect("liveness through the mark");
    for _ in 0..2 {
        heap::with_heap(host, LuaHeap::alloc).expect("allocate a dead slot");
    }
    heap::open_fixed_step(host).expect("open cycle");
    assert!(matches!(
        heap::step_fixed_frames(host, 1_000).expect("publish weak edges"),
        StepOutcome::Published { .. }
    ));
    Fixture {
        caller,
        callee,
        value,
        table,
    }
}

fn pause_in_release(host: &mut HostContext<'_>, cursor: u32) {
    if cursor != 0 {
        assert_eq!(
            heap::step_fixed_frames(host, u64::from(cursor)).expect("advance Release"),
            StepOutcome::Paused { tail: true }
        );
    }
    assert_eq!(
        heap::saved_tail_state(host).expect("read saved tail"),
        Some(heap::SavedTailState {
            phase: SavedTailPhase::Release,
            cursor: cursor as usize,
            dead_len: 2,
            live_roots: 0,
        })
    );
}

#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    tail: Option<heap::SavedTailState>,
    accounting: Option<(u32, u32)>,
    meter: heap::ScanMeter,
    publications: u64,
    stats: heap::HeapStats,
    caller: Option<TableRef>,
    callee: Option<TableRef>,
    top: Option<RootFrameId>,
}

fn snapshot(host: &mut HostContext<'_>, fixture: &Fixture) -> Snapshot {
    Snapshot {
        tail: heap::saved_tail_state(host).expect("tail"),
        accounting: heap::saved_tail_accounting(host).expect("accounting"),
        meter: heap::copy_scan_meter(host).expect("meter"),
        publications: heap::with_heap(host, |heap| Ok(*heap.release_return_count_for_test()))
            .expect("publications"),
        stats: heap::stats(host).expect("stats"),
        caller: heap::rooted_table(host, fixture.caller, 0).expect("caller slot"),
        callee: heap::rooted_table(host, fixture.callee, 0).expect("callee slot"),
        top: heap::with_heap(host, |heap| Ok(heap.current_frame())).expect("top frame"),
    }
}

#[test]
fn exhausted_release_tail_refuses_before_write() {
    for cursor in [2, 0] {
        with_idle_vm(|vm| {
            let mut host = vm.host_context();
            let graph = fixture(&mut host);
            pause_in_release(&mut host, cursor);
            let before = snapshot(&mut host, &graph);
            assert_eq!(before.caller, None);
            assert_eq!(before.callee, Some(graph.table));
            assert_eq!(
                heap::publish_release_return_root(&mut host, graph.caller, 0, &graph.value),
                Err(HeapError::SweepPending),
                "Release at cursor {cursor} does not have an active suffix"
            );
            assert_eq!(snapshot(&mut host, &graph), before);
        });
    }
}

#[test]
fn publisher_error_propagates_and_skips_observation() {
    with_idle_vm(|vm| {
        let mut host = vm.host_context();
        let graph = fixture(&mut host);
        pause_in_release(&mut host, 1);
        let before = snapshot(&mut host, &graph);
        // Pass real preflight, then give the real publisher an invalid destination.
        let mut called = false;
        let mut observation = None;
        let result = heap::finish_release_return_with(
            &mut host,
            graph.caller,
            0,
            std::slice::from_ref(&graph.value),
            Some(&mut observation),
            |host, caller, slot, value| {
                called = true;
                assert_eq!(caller, graph.caller);
                assert_eq!(slot, 0);
                assert_eq!(snapshot(host, &graph), before);
                heap::publish_release_return_root(host, caller, 1, value)
            },
        );
        assert!(called, "valid preflight must reach the publisher");
        assert_eq!(result, Err(HeapError::StaleFrame));
        assert_eq!(snapshot(&mut host, &graph), before);
        assert_eq!(observation, None, "failed publication must not record");
    });
}

#[test]
fn active_suffix_publishes_then_records() {
    for observe in [false, true] {
        with_idle_vm(|vm| {
            let mut host = vm.host_context();
            let graph = fixture(&mut host);
            pause_in_release(&mut host, 1);
            let mut expected = snapshot(&mut host, &graph);
            let mut observation = None;
            assert_eq!(expected.publications, 0);
            assert_eq!(expected.stats.live_roots, 1);
            heap::finish_release_return(
                &mut host,
                graph.caller,
                0,
                std::slice::from_ref(&graph.value),
                observe.then_some(&mut observation),
            )
            .expect("publish one issued marked table in an active suffix");
            expected.caller = Some(graph.table);
            expected.stats.live_roots = 2; // Derived occupancy, not the tail's scanned count.
            expected.publications = 1;
            assert_eq!(snapshot(&mut host, &graph), expected);
            assert_eq!(observation, observe.then_some(graph.table));

            assert_eq!(
                heap::finish_release_return(
                    &mut host,
                    graph.caller,
                    0,
                    std::slice::from_ref(&graph.value),
                    Some(&mut observation),
                ),
                Err(HeapError::SweepPending),
                "the published slot is no longer empty"
            );
            assert_eq!(snapshot(&mut host, &graph), expected);
            assert_eq!(observation, observe.then_some(graph.table));
            assert!(matches!(
                heap::step_fixed_frames(&mut host, 1_000).expect("resume tail"),
                StepOutcome::Completed(_)
            ));
            assert_eq!(
                heap::rooted_table(&mut host, graph.caller, 0),
                Ok(Some(graph.table))
            );
        });
    }
}

#[test]
fn invalid_batches_do_not_publish_partially() {
    with_idle_vm(|vm| {
        let mut host = vm.host_context();
        let graph = fixture(&mut host);
        pause_in_release(&mut host, 1);
        let before = snapshot(&mut host, &graph);
        let mut observation = None;
        let Value::Array(issued) = &graph.value else {
            panic!("fixture must carry a table");
        };
        // An unissued array after a long, valid prefix takes precedence over arity.
        let mut batch = vec![graph.value.clone(); 40];
        batch.push(Value::Array(std::sync::Arc::new(issued.as_ref().clone())));
        for (values, error) in [
            (batch.as_slice(), HeapError::StaleHandle),
            (&batch[..2], HeapError::SweepPending),
            (&batch[..40], HeapError::SweepPending),
            (&[][..], HeapError::SweepPending),
            (&[Value::Float(3.0)][..], HeapError::SweepPending),
            (&batch[40..], HeapError::StaleHandle),
        ] {
            let result = heap::finish_release_return(
                &mut host,
                graph.caller,
                0,
                values,
                Some(&mut observation),
            );
            assert_eq!(
                snapshot(&mut host, &graph),
                before,
                "refused batch wrote state"
            );
            assert_eq!(result, Err(error));
            assert_eq!(observation, None);
        }
    });
}

#[test]
fn publication_counter_overflow_refuses_before_publish() {
    with_idle_vm(|vm| {
        let mut host = vm.host_context();
        let graph = fixture(&mut host);
        pause_in_release(&mut host, 1);
        heap::with_heap(&mut host, |heap| {
            *heap.release_return_count_for_test() = u64::MAX;
            Ok(())
        })
        .expect("seed the real publication counter at its limit");
        let before = snapshot(&mut host, &graph);
        assert_eq!(before.publications, u64::MAX);
        let mut observation = None;
        let result = heap::finish_release_return(
            &mut host,
            graph.caller,
            0,
            std::slice::from_ref(&graph.value),
            Some(&mut observation),
        );
        assert_eq!(result, Err(HeapError::ReleaseReturnCountOverflow));
        assert_eq!(snapshot(&mut host, &graph), before);
        assert_eq!(observation, None);
        assert_eq!(
            heap::finish_release_return_with(
                &mut host,
                graph.caller,
                0,
                std::slice::from_ref(&graph.value),
                Some(&mut observation),
                |_, _, _, _| panic!("overflow must refuse before invoking the publisher"),
            ),
            Err(HeapError::ReleaseReturnCountOverflow)
        );
        assert_eq!(snapshot(&mut host, &graph), before);
        assert_eq!(observation, None);
    });
}
