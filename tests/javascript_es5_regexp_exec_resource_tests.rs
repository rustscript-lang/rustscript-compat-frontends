//! Host-side counter witnesses for the complete limited `RegExp.prototype.exec`.
//!
//! Every allocation in the measured source is production behaviour. The
//! test-only plugin inserts the existing private observer
//! `__compat_es5_heap_observe` plus a forced collection
//! `__compat_es5_heap_collect` immediately before the guest's final
//! statement, so the guest's own final content check runs after a real
//! collection. It reports allocations-since-GC, raw heap end and the
//! external active-root-capacity selector before and after that collection.
//! 6/14 frame capacities are sampled separately by the temporary in-frame probe
//! (removed before the frozen candidate); these observations are external
//! counters and never claim to observe a short-lived helper frame.

use pd_vm_compat_frontends::{
    JAVASCRIPT_ES5_PLUGIN, javascript_es5_cli_compile_options,
};
use vm::{Value, VmStatus};

const HEAP_MAKE_NAME: &str = "__compat_ref_make";
const HEAP_OBSERVE_NAME: &str = "__compat_es5_heap_observe";
const HEAP_COLLECT_NAME: &str = "__compat_es5_heap_collect";

const OBSERVE_LIVE_NODES: i64 = 0;
const OBSERVE_HEAP_END: i64 = 3;
const OBSERVE_ACTIVE_ROOT_CAPACITY: i64 = 4;
const OBSERVE_COLLECTIONS: i64 = 5;
const OBSERVE_ALLOCATIONS_SINCE_GC: i64 = 6;
const OBSERVE_NODE_CELLS: i64 = 7;

const TAIL_BEFORE: [i64; 6] = [
    OBSERVE_HEAP_END,
    OBSERVE_ALLOCATIONS_SINCE_GC,
    OBSERVE_LIVE_NODES,
    OBSERVE_NODE_CELLS,
    OBSERVE_ACTIVE_ROOT_CAPACITY,
    OBSERVE_COLLECTIONS,
];
const TAIL_AFTER: [i64; 5] = [
    OBSERVE_COLLECTIONS,
    OBSERVE_LIVE_NODES,
    OBSERVE_NODE_CELLS,
    OBSERVE_HEAP_END,
    OBSERVE_ACTIVE_ROOT_CAPACITY,
];

const PLUGIN_ID: &str = "javascript-es5-regexp-exec-resource";

struct ExecResourcePlugin;

fn rejection(message: String) -> vm::ParseError {
    vm::ParseError::at_span(vm::compiler::source_map::Span::new(0, 0, 0), message)
}

fn helper_index(ir: &vm::FrontendIr, name: &str) -> Result<u16, vm::ParseError> {
    ir.functions
        .iter()
        .find(|function| function.name == name)
        .map(|function| function.index)
        .ok_or_else(|| rejection(format!("exec resource witness requires helper '{name}'")))
}

fn fresh_slot(ir: &mut vm::FrontendIr) -> Result<u16, vm::ParseError> {
    let slot = u16::try_from(ir.locals)
        .map_err(|_| rejection("exec resource witness slot space exhausted".to_owned()))?;
    ir.locals += 1;
    Ok(slot)
}

fn observe_call(observe: u16, carrier: u16, which: i64) -> vm::Expr {
    vm::Expr::Call(
        observe,
        Vec::new(),
        vec![
            vm::Expr::Var(carrier),
            vm::Expr::Int(which),
            vm::Expr::Int(0),
        ],
        None,
        None,
    )
}

fn observation(ir: &mut vm::FrontendIr, observe: u16, carrier: u16, which: i64) -> Result<Vec<vm::Stmt>, vm::ParseError> {
    let out = fresh_slot(ir)?;
    Ok(vec![
        vm::Stmt::Let {
            index: out,
            declared_schema: Some(vm::TypeSchema::Int),
            expr: observe_call(observe, carrier, which),
            line: 1,
        },
        vm::Stmt::Expr {
            expr: vm::Expr::Var(out),
            line: 1,
        },
    ])
}

impl vm::SourcePlugin for ExecResourcePlugin {
    fn descriptor(&self) -> vm::SourceFrontendDescriptor {
        let mut descriptor = vm::SourcePlugin::descriptor(&JAVASCRIPT_ES5_PLUGIN);
        descriptor.id = vm::FrontendId::new(PLUGIN_ID);
        descriptor
    }

    fn parse_source(
        &self,
        source: &str,
        context: &vm::SourceFrontendContext<'_>,
    ) -> Result<vm::FrontendIr, vm::ParseError> {
        let mut ir = vm::SourcePlugin::parse_source(&JAVASCRIPT_ES5_PLUGIN, source, context)?;
        let observe = helper_index(&ir, HEAP_OBSERVE_NAME)?;
        let make = helper_index(&ir, HEAP_MAKE_NAME)?;
        let collect = helper_index(&ir, HEAP_COLLECT_NAME)?;
        let mut carriers = Vec::new();
        for stmt in &ir.stmts {
            if let vm::Stmt::Let {
                index,
                declared_schema: None,
                expr: vm::Expr::Call(target, _, args, _, _),
                ..
            } = stmt
                && *target == make
                && args.len() == 1
            {
                carriers.push(*index);
            }
        }
        let [carrier] = carriers.as_slice() else {
            return Err(rejection(format!(
                "exec resource witness requires exactly one realm carrier, found {}",
                carriers.len()
            )));
        };
        let carrier = *carrier;
        let mut tail = Vec::new();
        for which in TAIL_BEFORE {
            tail.extend(observation(&mut ir, observe, carrier, which)?);
        }
        let ack = fresh_slot(&mut ir)?;
        tail.push(vm::Stmt::Let {
            index: ack,
            declared_schema: Some(vm::TypeSchema::Int),
            expr: vm::Expr::Call(collect, Vec::new(), vec![vm::Expr::Var(carrier)], None, None),
            line: 1,
        });
        for which in TAIL_AFTER {
            tail.extend(observation(&mut ir, observe, carrier, which)?);
        }
        // Insert before the guest's final expression statement so that
        // expression -- the guest's own content check -- executes after the
        // forced real collection. (A synthetic trailing statement emitted by
        // the frontend may follow the final expression in ir.stmts.)
        let split = ir
            .stmts
            .iter()
            .rposition(|stmt| matches!(stmt, vm::Stmt::Expr { .. }))
            .ok_or_else(|| rejection("exec resource witness: no final guest expression".to_owned()))?;
        ir.stmts.splice(split..split, tail);
        Ok(ir)
    }
}

fn with_stack<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .name("regexp-exec-resource".to_owned())
        .stack_size(33 * 1024 * 1024)
        .spawn(work)
        .expect("resource witness thread")
        .join()
        .expect("resource witness thread panicked")
}

fn install_public_cli(machine: &mut vm::Vm) {
    let catalog = pd_vm_compat_frontends::runtime::cli::reference_array_cli_effective_catalog();
    let mut registry = vm::HostFunctionRegistry::new();
    pd_vm_compat_frontends::runtime::array::typescript_array_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("array host module");
    pd_vm_compat_frontends::runtime::array::typescript_owned_array_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("owned array host module");
    pd_vm_compat_frontends::runtime::array::typescript_array_snapshot_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("array snapshot host module");
    pd_vm_compat_frontends::runtime::scalar_math::typescript_scalar_math_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("scalar math host module");
    pd_vm_compat_frontends::runtime::scalar_error::typescript_error_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("scalar error host module");
    registry
        .bind_vm_cached(machine)
        .expect("public CLI registry should bind");
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    pd_vm_compat_frontends::runtime::array::initialize_typescript_owned_arrays(
        machine,
        pd_vm_compat_frontends::runtime::array::OwnedArrayLimits::default(),
    )
    .expect("owned array initialization");
    machine.set_fuel(10_000_000);
}

#[derive(Clone, Copy)]
struct Counters {
    heap_end: i64,
    allocations_since_gc: i64,
    live_before: i64,
    cells_before: i64,
    active_root_capacity: i64,
    collections_before: i64,
    collections_after: i64,
    live_after: i64,
    cells_after: i64,
    heap_end_after: i64,
    active_root_capacity_after: i64,
}

fn run_observed(source: &str) -> (bool, Counters) {
    let plugin: &'static ExecResourcePlugin = Box::leak(Box::new(ExecResourcePlugin));
    let options = javascript_es5_cli_compile_options().with_source_plugin(plugin);
    let issued = vm::compile_source_with_flavor_and_options_with_capture_certification(
        source,
        vm::SourceFlavor::Plugin(vm::FrontendId::new(PLUGIN_ID)),
        options,
    )
    .expect("exec resource witness compilation");
    let mut machine = issued.into_vm().expect("exec resource witness VM");
    install_public_cli(&mut machine);
    match machine.run() {
        Ok(VmStatus::Halted) => {}
        Ok(other) => panic!("exec resource witness did not halt: {other:?}"),
        Err(error) => panic!(
            "exec resource witness run failed: {error:?} ip={} stack={:?}",
            machine.ip(),
            machine.stack()
        ),
    }
    assert_eq!(machine.aot_exec_count(), 0);
    assert_eq!(machine.jit_native_exec_count(), 0);
    let stack = machine.stack();
    // The observation/collection tail is inserted before the guest's final
    // expression statement, so the eleven tail readings (six before, five
    // after the forced collection) sit immediately below the guest value in
    // the final stack. Locate the boxed guest result (tag 2) from the top and
    // take the eleven values below it; anything the frontend emits after the
    // final expression does not disturb that adjacency.
    let guest_at = stack
        .iter()
        .rposition(|value| {
            matches!(value, Value::Map(fields) if fields.get(&Value::string("tag")) == Some(&Value::Int(2)))
        })
        .expect("boxed guest result present");
    assert!(
        guest_at >= 11,
        "eleven tail readings must precede the guest result: stack={stack:?}"
    );
    let tail = &stack[guest_at - 11..guest_at];
    let guest = &stack[guest_at];
    let int_at = |value: &Value| match value {
        Value::Int(number) => *number,
        Value::Float(number) => *number as i64,
        other => panic!("observe selector returned {other:?}"),
    };
    let Value::Map(fields) = guest else {
        panic!("guest result is not a boxed value: {guest:?} stack={stack:?}");
    };
    assert_eq!(
        fields.get(&Value::string("tag")),
        Some(&Value::Int(2)),
        "guest result tag"
    );
    let flag = fields
        .get(&Value::string("flag"))
        .and_then(|item| match item {
            Value::Bool(value) => Some(*value),
            _ => None,
        })
        .expect("boxed Boolean flag");
    (
        flag,
        Counters {
            heap_end: int_at(&tail[0]),
            allocations_since_gc: int_at(&tail[1]),
            live_before: int_at(&tail[2]),
            cells_before: int_at(&tail[3]),
            active_root_capacity: int_at(&tail[4]),
            collections_before: int_at(&tail[5]),
            collections_after: int_at(&tail[6]),
            live_after: int_at(&tail[7]),
            cells_after: int_at(&tail[8]),
            heap_end_after: int_at(&tail[9]),
            active_root_capacity_after: int_at(&tail[10]),
        },
    )
}

/// Fixed-shape retained comparison: one `/a/` literal, one pre-created input
/// String reused by every call, and one fixed-length slots Array (made by a
/// capture-free helper so its result stays Dynamic) that is rooted for the
/// whole run. Only the loop bound varies with the execution count, so the
/// source shape, capabilities and declared activation roots are identical
/// for 0/1/2/3 calls. The final statement -- the only value the host reads --
/// runs after the plugin's forced collection and re-checks every slot:
/// filled slots must hold the tagged result Array with length/[0]/index/
/// input matching the reused input, and unfilled slots must still be null.
fn retained_source(calls: usize) -> String {
    format!(
        "var r=/a/;\nvar inp=\"a\";\nfunction makeSlots(){{return [null,null,null];}}\nvar slots=makeSlots();\nvar i=0;\nwhile(i<{calls}){{slots[i]=r.exec(inp);i=i+1;}}\n(({calls}===0&&slots[0]===null)||({calls}>0&&slots[0]!==null&&Array.isArray(slots[0])&&slots[0].length===1&&slots[0][0]===\"a\"&&slots[0].index===0&&slots[0].input===inp))&&(({calls}<2&&slots[1]===null)||({calls}>=2&&slots[1]!==null&&Array.isArray(slots[1])&&slots[1].length===1&&slots[1][0]===\"a\"&&slots[1].index===0&&slots[1].input===inp))&&(({calls}<3&&slots[2]===null)||({calls}>=3&&slots[2]!==null&&Array.isArray(slots[2])&&slots[2].length===1&&slots[2][0]===\"a\"&&slots[2].index===0&&slots[2].input===inp));\n"
    )
}

fn dropped_source(calls: usize) -> String {
    // The source shape and its activation roots are identical for every count;
    // only the loop bound differs. Each result is dropped at the next
    // iteration or at return, so a forced collection must reclaim all of them.
    format!(
        "var r=/a/;\nfunction hit(re,count){{var ok=true;var i=0;while(i<count){{var e=re.exec(\"a\");ok=ok&&e!==null&&e.index===0&&e.input===\"a\"&&e[0]===\"a\";i=i+1;}}return ok;}}\nvar ok=hit(r,{calls});\nok;\n"
    )
}

fn cyclic_source(calls: usize) -> String {
    // Same equivalent shape as the dropped family; the result row points back
    // at the Array, so only an existing row edge can reclaim the cycle.
    format!(
        "var r=/a/;\nfunction hit(re,count){{var ok=true;var i=0;while(i<count){{var e=re.exec(\"a\");e.input=e;ok=ok&&e.input===e&&e[0]===\"a\";i=i+1;}}return ok;}}\nvar ok=hit(r,{calls});\nok;\n"
    )
}

fn print_counters(label: &str, counters: &Counters) {
    println!(
        "{label} heap_end={} alloc_since={} live_before={} cells_before={} root_capacity={} collections_before={} collections_after={} live_after={} cells_after={} heap_end_after={} root_capacity_after={}",
        counters.heap_end,
        counters.allocations_since_gc,
        counters.live_before,
        counters.cells_before,
        counters.active_root_capacity,
        counters.collections_before,
        counters.collections_after,
        counters.live_after,
        counters.cells_after,
        counters.heap_end_after,
        counters.active_root_capacity_after
    );
}

#[test]
fn exec_marginal_retained_results() {
    // 0/1/2/3 executions of one fixed loop shape over one reused input into
    // one always-rooted fixed-length slots Array. The guest flag already
    // re-checks every retained result after the forced collection. The
    // post-collection live node marginal must be equal and positive; cell,
    // heap-end and root metrics are reported separately (requested model,
    // pre-GC occupancy, post-GC live, raw heap end, root capacity) and the
    // external active-root capacity must stay constant because the source
    // shape and declared activation roots do not vary with the loop bound.
    with_stack(|| {
        let mut runs = Vec::new();
        for calls in 0..4 {
            let (flag, counters) = run_observed(&retained_source(calls));
            print_counters(&format!("EXEC_RETAINED calls={calls}"), &counters);
            assert!(flag, "retained post-collection guest content check calls={calls}");
            assert_eq!(
                counters.collections_after,
                counters.collections_before + 1,
                "forced collection must increment the real collection counter calls={calls}"
            );
            runs.push(counters);
        }
        for calls in 1..4 {
            let live = runs[calls].live_after - runs[calls - 1].live_after;
            let cells = runs[calls].cells_after - runs[calls - 1].cells_after;
            let heap = runs[calls].heap_end - runs[calls - 1].heap_end;
            println!("EXEC_RETAINED_MARGINAL calls={calls} live={live} cells={cells} heap_end={heap}");
            assert!(live > 0, "retained live node marginal must be positive: {live}");
            assert!(cells > 0, "retained node cell marginal must be positive: {cells}");
            // Raw heap end is a high-water mark: a later iteration may reuse a
            // freed block and leave it flat, so it is reported, not forced to
            // an equal positive marginal.
            assert!(
                runs[calls].heap_end >= runs[calls - 1].heap_end,
                "raw heap end must not shrink: {heap}"
            );
        }
        let live_marginals: Vec<i64> = (1..4)
            .map(|calls| runs[calls].live_after - runs[calls - 1].live_after)
            .collect();
        let cell_marginals: Vec<i64> = (1..4)
            .map(|calls| runs[calls].cells_after - runs[calls - 1].cells_after)
            .collect();
        assert!(
            live_marginals.windows(2).all(|pair| pair[0] == pair[1]),
            "retained live node marginals must be equal: {live_marginals:?}"
        );
        assert!(
            cell_marginals.iter().all(|marginal| *marginal > 0),
            "retained node cell marginals must be positive: {cell_marginals:?}"
        );
        // Selector 4 is the external active-root capacity. With one fixed
        // loop shape, one reused input and one always-rooted slots Array,
        // the declared activation roots do not change with the execution
        // count, so the capacity must be exactly constant before and after
        // the forced collection -- not merely non-shrinking.
        assert!(
            runs.windows(2).all(|pair| pair[0].active_root_capacity == pair[1].active_root_capacity),
            "pre-collection active root capacity must be constant: {:?}",
            runs.iter()
                .map(|run| run.active_root_capacity)
                .collect::<Vec<_>>()
        );
        assert!(
            runs.windows(2)
                .all(|pair| pair[0].active_root_capacity_after == pair[1].active_root_capacity_after),
            "post-collection active root capacity must be constant: {:?}",
            runs.iter()
                .map(|run| run.active_root_capacity_after)
                .collect::<Vec<_>>()
        );
    });
}

#[test]
fn exec_marginal_dropped_results_reclaimed() {
    // The same template drops each result at the helper return. Raw heap end
    // grows per call while the forced collection returns live nodes and cells
    // to the zero-call control: allocated occupancy and post-GC live are
    // reported separately.
    with_stack(|| {
        let mut runs = Vec::new();
        for calls in 0..4 {
            let (flag, counters) = run_observed(&dropped_source(calls));
            print_counters(&format!("EXEC_DROPPED calls={calls}"), &counters);
            assert!(flag, "dropped guest content check calls={calls}");
            assert_eq!(
                counters.collections_after,
                counters.collections_before + 1,
                "forced collection must increment the real collection counter calls={calls}"
            );
            runs.push(counters);
        }
        for calls in 1..4 {
            let heap = runs[calls].heap_end - runs[calls - 1].heap_end;
            println!("EXEC_DROPPED_MARGINAL calls={calls} heap_end={heap}");
            // Raw heap end may stay flat when the collector freed a block the
            // next iteration reuses; it is a high-water mark, not a live
            // allocation counter. It must not shrink.
            assert!(
                runs[calls].heap_end >= runs[0].heap_end,
                "dropped raw heap end must stay at least the zero-call high-water: {heap}"
            );
            // Allocating iterations must leave occupancy before the forced
            // collection (the value may shrink again when a natural GC runs
            // during the loop, so the post-collect equality below is the
            // stronger reclamation proof).
            assert!(
                runs[calls].live_before >= runs[0].live_before,
                "dropped pre-collect live occupancy must be at least the zero-call baseline: {} vs {}",
                runs[calls].live_before,
                runs[0].live_before
            );
            assert_eq!(
                runs[calls].live_after, runs[0].live_after,
                "dropped results must not stay live after collection calls={calls}"
            );
            assert_eq!(
                runs[calls].cells_after, runs[0].cells_after,
                "dropped result cells must not stay live after collection calls={calls}"
            );
        }
    });
}

#[test]
fn exec_cyclic_result_reclaimed_after_collection() {
    // A result whose `input` row points back at the Array forms a cycle only
    // reachable from a helper-local; after return and a real collection the
    // cycle must be reclaimed through the existing row edge, and the positive
    // in-cycle content check must have been true.
    with_stack(|| {
        let (flag, zero) = run_observed(&cyclic_source(0));
        print_counters("EXEC_CYCLE calls=0", &zero);
        let (cycle_flag, one) = run_observed(&cyclic_source(1));
        print_counters("EXEC_CYCLE calls=1", &one);
        assert!(flag && cycle_flag, "cyclic content check");
        assert!(
            one.collections_after > one.collections_before,
            "forced collection counter must grow across the cycle case"
        );
        assert_eq!(
            one.live_after, zero.live_after,
            "a dropped cyclic result must not stay live after collection"
        );
        assert_eq!(one.cells_after, zero.cells_after, "cyclic result cells reclaimed");
    });
}


