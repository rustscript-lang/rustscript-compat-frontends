//! Real producer/consumer generation checks. No replacement JS evaluator.
use super::*;

struct ConsumerPlugin {
    binding: &'static str,
    stale: bool,
}
impl vm::SourcePlugin for ConsumerPlugin {
    fn descriptor(&self) -> vm::SourceFrontendDescriptor {
        vm::SourceFrontendDescriptor {
            id: vm::FrontendId::new("javascript-es5-stale-consumer"),
            extensions: &["js"],
            typing_policy: vm::FrontendTypingPolicy::Strict,
            supports_ownership_checking: true,
        }
    }
    fn parse_source(
        &self,
        source: &str,
        context: &vm::SourceFrontendContext<'_>,
    ) -> Result<vm::FrontendIr, vm::ParseError> {
        let mut ir = JAVASCRIPT_ES5_PLUGIN.parse_source(source, context)?;
        let mut ctx = heap_cycle_ctx(&ir)?;
        ctx.carrier = heap_cycle_carrier(&ir)?;
        let binding = heap_binding_index(&ir, self.binding)?;
        // Use the paired store and root refresh, including the actual Normal
        // guard when property access or dispatch can complete abruptly.
        let sites = pending_store_site::sites(&ir, binding, ctx.root_write)
            .map_err(|err| heap_rejection(err.to_owned()))?;
        let site = pending_store_site::unique(&sites)
            .ok_or_else(|| heap_rejection("unique rooted consumer binding".to_owned()))?;
        let (end, replay) = if let Some(normal) = site.pending {
            let begin = ir.stmts[..site.top]
                .iter()
                .enumerate()
                .skip_while(|(_, stmt)| !matches!(stmt, vm::Stmt::Let { index, .. } if *index == normal))
                .find_map(|(at, stmt)| matches!(stmt,
                    vm::Stmt::Let { expr: vm::Expr::Call(target, _, args, None, None), .. }
                        if *target == ctx.node_begin && matches!(args.first(), Some(vm::Expr::Var(c)) if *c == ctx.carrier)
                ).then_some(at))
                .ok_or_else(|| heap_rejection("consumer initializer reservation".to_owned()))?;
            let publish = heap_helper_index(&ir, HEAP_NODE_PUBLISH_NAME)?;
            let vm::Expr::Var(stored) = site.assigned else {
                return Err(heap_rejection("consumer initializer handoff".to_owned()));
            };
            let mut producer = Vec::new();
            heap_tree_stmts(&ir.stmts[begin..site.top], &mut producer);
            let published = producer.iter().any(|stmt| matches!(stmt,
                vm::Stmt::Let { index, expr: vm::Expr::Call(target, _, _, _, _), .. }
                    if *target == publish && (*index == stored || producer.iter().any(|handoff| matches!(handoff,
                        vm::Stmt::Assign { index: dest, expr: vm::Expr::Var(from), .. }
                            if *dest == stored && from == index)))
            ));
            if !published {
                return Err(heap_rejection(
                    "actual published consumer binding".to_owned(),
                ));
            }
            let clear = heap_helper_index(&ir, HEAP_ROOT_CLEAR_NAME)?;
            let mut end = site.after_anchor();
            while matches!(ir.stmts.get(end), Some(vm::Stmt::Let {
                expr: vm::Expr::Call(target, _, _, None, None), ..
            }) if *target == clear)
            {
                end += 1;
            }
            let mut replay = ir.stmts[begin..end].to_vec();
            for stmt in &mut replay {
                heap_replay_assign(stmt);
            }
            (end, Some(replay))
        } else {
            (site.after_anchor(), None)
        };
        let suffix = ir.stmts.split_off(end);
        let replay_binding = |ir: &mut vm::FrontendIr| -> Result<(), vm::ParseError> {
            if let Some(stmts) = &replay {
                ir.stmts.extend(stmts.iter().cloned());
                Ok(())
            } else {
                heap_replay_binding(ir, binding, ctx.node_begin, ctx.root_enter, ctx.root_write)
            }
        };
        let (old, oldslot, oldgen) = consumer_identity(&mut ir, &ctx, binding, "consumer-old")?;
        let key_slot = if self.binding == "o" {
            let base =
                heap_cycle_base(&mut ir, &ctx, ctx.carrier, oldslot, oldgen, "consumer-old")?;
            Some(heap_object_row_key(
                &mut ir,
                ctx.read,
                ctx.decode,
                ctx.carrier,
                base,
                0,
                "consumer-key",
            )?)
        } else {
            None
        };
        replay_binding(&mut ir)?;
        heap_cycle_collect(&mut ir, &ctx, ctx.carrier, "consumer-reuse")?;
        if let Some(key_slot) = key_slot {
            heap_reorder_free_pair(&mut ir, &ctx, oldslot, key_slot)?;
        }
        replay_binding(&mut ir)?;
        let (newbox, newslot, newgen) = consumer_identity(&mut ir, &ctx, binding, "consumer-new")?;
        // Both objects are deliberately unregistered diagnostic copies for
        // identity only; production consumers below receive the chosen box.

        for (a, b, equal) in [(oldslot, newslot, true), (oldgen, newgen, false)] {
            let comparison = vm::Expr::Eq(Box::new(vm::Expr::Var(a)), Box::new(vm::Expr::Var(b)));
            ir.stmts.push(vm::Stmt::Expr {
                expr: heap_guest_call(
                    vm::BuiltinFunction::Assert.call_index(),
                    vec![if equal {
                        comparison
                    } else {
                        vm::Expr::Not(Box::new(comparison))
                    }],
                ),
                line: 1,
            });
        }
        let generation_diff = vm::Expr::Eq(
            Box::new(vm::Expr::Var(newgen)),
            Box::new(vm::Expr::Add(
                Box::new(vm::Expr::Var(oldgen)),
                Box::new(vm::Expr::Int(1)),
            )),
        );
        ir.stmts.push(vm::Stmt::Expr {
            expr: heap_guest_call(
                vm::BuiltinFunction::Assert.call_index(),
                vec![generation_diff],
            ),
            line: 1,
        });
        ir.stmts.push(vm::Stmt::Assign {
            kind: vm::AssignmentKind::Set,
            index: binding,
            expr: vm::Expr::Var(if self.stale { old } else { newbox }),
            line: 1,
        });
        ir.stmts.push(vm::Stmt::Expr {
            expr: vm::Expr::String("consumer-ready".to_owned()),
            line: 1,
        });
        ir.stmts.extend(suffix);
        Ok(ir)
    }
}
fn consumer_identity(
    ir: &mut vm::FrontendIr,
    ctx: &HeapCycleCtx,
    binding: u16,
    tag: &str,
) -> Result<(u16, u16, u16), vm::ParseError> {
    // Field projections may consume part of the box. Read the diagnostic
    // copy so replay and the guarded suffix still see the whole binding.
    let copy = heap_cycle_take(ir, tag)?;
    ir.stmts.push(vm::Stmt::Let {
        index: copy,
        declared_schema: Some(vm::TypeSchema::Named(
            "__CompatEs5Primitive".to_owned(),
            Vec::new(),
        )),
        expr: vm::Expr::Var(binding),
        line: 1,
    });
    heap_cycle_identity(ir, ctx, copy, tag)
}

fn consumer_run(
    source: &str,
    binding: &'static str,
    stale: bool,
    expected_tag: i64,
    number: Option<f64>,
) {
    let plugin = Box::leak(Box::new(ConsumerPlugin { binding, stale }));
    let compilation = vm::compile_source_with_flavor_and_options_with_capture_certification(
        source,
        vm::SourceFlavor::Plugin(vm::FrontendId::new("javascript-es5-stale-consumer")),
        vm::CompileSourceFileOptions::new()
            .with_source_plugin(plugin)
            .with_host_api_catalog(heap_catalog()),
    )
    .expect("actual consumer compiles");
    let mut machine = compilation.into_vm().expect("certified consumer VM");
    pd_vm_compat_frontends::runtime::array::initialize_typescript_owned_arrays(
        &mut machine,
        pd_vm_compat_frontends::runtime::array::OwnedArrayLimits::default(),
    )
    .expect("B1");
    let mut registry = transaction_registry();
    allow_heap_builtin_gaps(
        &mut registry,
        machine.program(),
        &["math::floor", "bytes::from_utf8"],
    );
    registry.bind_vm_cached(&mut machine).expect("bind");
    machine.set_fuel(10_000_000);
    let outcome = machine.run();
    let phase = machine
        .stack()
        .iter()
        .position(|v| *v == Value::string("consumer-ready"))
        .expect("same-slot/same-kind generation assertions must pass before the actual consumer");
    let evidence = heap_stale_ints(&machine.stack()[phase - 4..phase]);
    assert_eq!(evidence[0], evidence[2]);
    assert_eq!(evidence[3], evidence[1] + 1);
    if stale {
        assert!(
            matches!(&outcome,Err(vm::VmError::HostError(m)) if m.contains("assertion failed")),
            "stale actual {binding} consumer: {outcome:?}"
        );
    } else {
        assert_eq!(
            *outcome.as_ref().expect("fresh consumer halt"),
            VmStatus::Halted
        );
        let value = machine.stack().last().expect("actual result");
        assert_eq!(heap_box_tag(value), expected_tag);
        if let Some(number) = number {
            assert_eq!(heap_box_number(value), number);
        }
        if expected_tag == 2 {
            let Value::Map(fields) = value else {
                unreachable!()
            };
            assert_eq!(fields.get(&Value::string("flag")), Some(&Value::Bool(true)));
        }
    }
    eprintln!(
        "P2_ACTUAL_CONSUMER binding={binding} stale={stale} evidence={evidence:?} outcome={outcome:?}"
    );
    machine.reset_for_reuse().expect("reset stale/fresh VM");
    assert_eq!(machine.host_context().resource_count(), 0);
}
#[test]
fn p2_stale_actual_array_read_and_write_consumers() {
    for (source, want) in [
        ("var a=[7];var result=a[0];result;", 7.0),
        ("var a=[7];a[0]=9;var result=a[0];result;", 9.0),
    ] {
        for stale in [true, false] {
            consumer_run(source, "a", stale, 3, Some(want));
        }
    }
}
#[test]
fn p2_stale_actual_string_equality_consumer() {
    for stale in [true, false] {
        consumer_run(
            "var s=\"\\uD800\\0\";var result=s===\"\\uD800\\0\";result;",
            "s",
            stale,
            2,
            None,
        );
    }
}
#[test]
fn p2_stale_actual_object_get_and_function_dispatch_consumers() {
    for stale in [true, false] {
        consumer_run(
            "var o={k:7};var result=o.k;result;",
            "o",
            stale,
            3,
            Some(7.0),
        );
        consumer_run(
            "var f=function(){\"use strict\";return 7;};var result=f();result;",
            "f",
            stale,
            3,
            Some(7.0),
        );
    }
}
