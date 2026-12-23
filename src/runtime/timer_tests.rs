//! Focused unit tests for the Compat ES5 timer backend.
//!
//! Every test drives the real production descriptors from
//! [`super::timer_host_module`] through a fixture catalog and a compiled
//! fixture program, so slot assignment, admission, cancellation and the
//! post-script drain are exercised through the real owned dispatch and the
//! real `take_arg` handoff. No guest JavaScript is needed: the fixture emits
//! the exact IR the timer frontend slice emits.
//!
//! The drain runs on the *source* VM (`drain(&mut machine)`), which is what
//! lets a callback's captured realm carrier stay valid, and it re-selects the
//! next due slot after every callback — so the `nested`/`cancel_target`
//! fixture cases prove that a timer registered inside a callback runs in the
//! same drain and that a slot cancelled inside a callback never fires.

use std::sync::{Arc, Mutex};

use vm::compiler::ir::ClosureExpr;
use vm::{
    CallOutcome, CallReturn, Expr as E, FrontendIr, HostApiCatalog, HostFunction,
    HostFunctionRegistry, HostFunctionSchema, HostParamSchema, HostParamPassing, HostTypeSchema,
    ParseError, SourcePlugin, Stmt as S, TypeSchema as T, Value, Vm, VmError, VmStatus,
};

use super::{ES5_TIMER_SLOTS, Es5TimerBackend, extend_catalog, install_es5_timer_backend, timer_host_module};

const FIXTURE_ID: &str = "es5-timer-backend-fixture";

fn note_schema() -> HostFunctionSchema {
    HostFunctionSchema::with_return(
        "timer_fixture::note",
        vec![HostParamSchema::value("value", HostTypeSchema::Int)],
        HostTypeSchema::Unit,
    )
}

fn fixture_catalog() -> Arc<HostApiCatalog> {
    let base = HostApiCatalog::builder()
        .build()
        .expect("empty base catalog");
    let base = extend_catalog(&base);
    let mut builder = HostApiCatalog::builder();
    for resource in base.resources() {
        builder.resource(resource.clone());
    }
    for schema in base.structs() {
        builder.named_struct(schema.clone());
    }
    for function in base.functions() {
        builder.function(function.clone());
    }
    builder.function(note_schema());
    Arc::new(builder.build().expect("fixture catalog should build"))
}

struct Note(Arc<Mutex<Vec<i64>>>);

impl HostFunction for Note {
    fn call(&mut self, _: &mut Vm, args: &[Value]) -> vm::VmResult<CallOutcome> {
        if let Some(Value::Int(value)) = args.first() {
            self.0.lock().unwrap().push(*value);
        }
        Ok(CallOutcome::Return(CallReturn::one(Value::Null)))
    }
}

/// One scripted timer registration.
struct Registration {
    delay_ms: i64,
    /// Value the callback passes to `timer_fixture::note` when it fires.
    payload: i64,
}

struct Fixture {
    registrations: Vec<Registration>,
    /// Extra `clearTimeout` arguments emitted after every registration; the
    /// handle slot of the first registration is always slot 0, so `E::Var(0)`
    /// cancels it.
    cancels: Vec<E>,
    /// Note the returned handle after each registration so slot assignment is
    /// observable in the fixture's own trace.
    note_handles: bool,
    /// When set, the *first* registration's callback cancels this slot id
    /// before running. Slot ids are the registration indices (lowest-free
    /// assignment), so an `i32` literal is enough.
    cancel_target: Option<i32>,
    /// Timer the first registration's callback registers for itself. It is
    /// emitted inside the callback body, so it proves the drain observes
    /// registrations made while draining.
    nested: Option<Registration>,
}

fn next_slot(ir: &mut FrontendIr) -> u16 {
    let index = u16::try_from(ir.locals).expect("fixture slot fits u16");
    ir.locals += 1;
    index
}

impl SourcePlugin for Fixture {
    fn descriptor(&self) -> vm::SourceFrontendDescriptor {
        vm::SourceFrontendDescriptor {
            id: vm::FrontendId::new(FIXTURE_ID),
            extensions: &["timerfixture"],
            typing_policy: vm::FrontendTypingPolicy::Strict,
            supports_ownership_checking: true,
        }
    }

    fn parse_source(
        &self,
        _: &str,
        context: &vm::SourceFrontendContext<'_>,
    ) -> Result<FrontendIr, ParseError> {
        let mut ir = FrontendIr {
            stmts: vec![],
            locals: 0,
            local_bindings: vec![],
            struct_schemas: Default::default(),
            unknown_type_spans: vec![],
            functions: vec![],
            function_impls: Default::default(),
            stmt_sources: vec![],
            function_sources: Default::default(),
            use_declarations: vec![],
            implicit_extern_names: vec![],
            host_api_metadata: None,
            semantic_index: None,
            parsed_semantic_index: None,
            catalog_visibility: None,
            lexer_tokens: vec![],
        };
        let note = context.install_host_function(&mut ir, "timer_fixture::note", 1)?;
        let set_timeout = context.install_host_function(&mut ir, "compat_timer::set_timeout", 2)?;
        // An installed-but-unused import carries no resolved schema in the
        // compiled program, so only declare the canceller when the fixture
        // actually calls it.
        let clear_timeout = if self.cancels.is_empty() && self.cancel_target.is_none() {
            0
        } else {
            context.install_host_function(&mut ir, "compat_timer::clear_timeout", 1)?
        };
        let zero_args = T::Callable {
            params: vec![],
            result: Box::new(T::Unknown),
        };
        let bool_arg = T::Callable {
            params: vec![T::Bool],
            result: Box::new(T::Unknown),
        };
        let handle_slots: Vec<u16> = (0..self.registrations.len())
            .map(|_| next_slot(&mut ir))
            .collect();
        for (index, registration) in self.registrations.iter().enumerate() {
            // The armed (first) registration can carry a callback body that
            // cancels an already-live slot and registers a timer of its own.
            // Both calls are emitted inside that closure, which is what makes
            // them drain-time behaviour rather than script-time behaviour.
            let mut extra_stmts: Vec<S> = Vec::new();
            let mut body_stmts: Vec<S> = Vec::new();
            let mut capture_copies: Vec<(u16, u16)> = Vec::new();
            if index == 0 {
                if let Some(target) = self.cancel_target {
                    body_stmts.push(S::Expr {
                        expr: E::Call(
                            clear_timeout,
                            vec![],
                            vec![E::Int(i64::from(target))],
                            None,
                            None,
                        ),
                        line: 1,
                    });
                }
                if let Some(nested) = &self.nested {
                    let nested_callback = next_slot(&mut ir);
                    let nested_captured = next_slot(&mut ir);
                    let nested_parameter = next_slot(&mut ir);
                    let nested_adapter = next_slot(&mut ir);
                    extra_stmts.push(S::Let {
                        index: nested_callback,
                        declared_schema: Some(zero_args.clone()),
                        expr: E::Closure(ClosureExpr {
                            param_slots: vec![],
                            capture_copies: vec![],
                            body: Box::new(E::Call(
                                note,
                                vec![],
                                vec![E::Int(nested.payload)],
                                None,
                                None,
                            )),
                        }),
                        line: 1,
                    });
                    extra_stmts.push(S::Let {
                        index: nested_adapter,
                        declared_schema: Some(bool_arg.clone()),
                        expr: E::Closure(ClosureExpr {
                            param_slots: vec![nested_parameter],
                            capture_copies: vec![(nested_callback, nested_captured)],
                            body: Box::new(E::LocalCall(nested_captured, vec![], vec![], None)),
                        }),
                        line: 1,
                    });
                    let captured_adapter = next_slot(&mut ir);
                    capture_copies.push((nested_adapter, captured_adapter));
                    body_stmts.push(S::Expr {
                        expr: E::Call(
                            set_timeout,
                            vec![],
                            vec![E::Var(captured_adapter), E::Int(nested.delay_ms)],
                            None,
                            None,
                        ),
                        line: 1,
                    });
                }
            }
            ir.stmts.append(&mut extra_stmts);
            let callback = next_slot(&mut ir);
            let captured = next_slot(&mut ir);
            let parameter = next_slot(&mut ir);
            let adapter = next_slot(&mut ir);
            let note_call = E::Call(
                note,
                vec![],
                vec![E::Int(registration.payload)],
                None,
                None,
            );
            let body = if body_stmts.is_empty() {
                note_call
            } else {
                E::Block {
                    stmts: body_stmts,
                    expr: Box::new(note_call),
                }
            };
            ir.stmts.push(S::Let {
                index: callback,
                declared_schema: Some(zero_args.clone()),
                expr: E::Closure(ClosureExpr {
                    param_slots: vec![],
                    capture_copies,
                    body: Box::new(body),
                }),
                line: 1,
            });
            ir.stmts.push(S::Let {
                index: adapter,
                declared_schema: Some(bool_arg.clone()),
                expr: E::Closure(ClosureExpr {
                    param_slots: vec![parameter],
                    capture_copies: vec![(callback, captured)],
                    body: Box::new(E::LocalCall(captured, vec![], vec![], None)),
                }),
                line: 1,
            });
            ir.stmts.push(S::Let {
                index: handle_slots[index],
                declared_schema: Some(T::Int),
                expr: E::Call(
                    set_timeout,
                    vec![],
                    vec![E::Var(adapter), E::Int(registration.delay_ms)],
                    None,
                    None,
                ),
                line: 1,
            });
            if self.note_handles {
                ir.stmts.push(S::Expr {
                    expr: E::Call(
                        note,
                        vec![],
                        vec![E::Var(handle_slots[index])],
                        None,
                        None,
                    ),
                    line: 1,
                });
            }
        }
        if !self.cancels.is_empty() {
            for cancel in &self.cancels {
                ir.stmts.push(S::Expr {
                    expr: E::Call(clear_timeout, vec![], vec![cancel.clone()], None, None),
                    line: 1,
                });
            }
        }
        ir.stmts.push(S::Expr {
            expr: handle_slots
                .last()
                .map_or(E::Int(0), |slot| E::Var(*slot)),
            line: 1,
        });
        Ok(ir)
    }
}

fn compile_fixture(fixture: &'static Fixture, catalog: &Arc<HostApiCatalog>) -> vm::Program {
    vm::compile_source_with_flavor_and_options(
        "es5 timer backend fixture",
        vm::SourceFlavor::Plugin(vm::FrontendId::new(FIXTURE_ID)),
        vm::CompileSourceFileOptions::new()
            .with_source_plugin(fixture)
            .with_host_api_catalog(Arc::clone(catalog)),
    )
    .unwrap_or_else(|error| panic!("fixture rejected: {error:?}"))
    .program
}

fn run_fixture(fixture: Fixture) -> (Arc<Es5TimerBackend>, Vec<i64>, Result<VmStatus, VmError>) {
    let fixture: &'static Fixture = Box::leak(Box::new(fixture));
    let catalog = fixture_catalog();
    let program = compile_fixture(fixture, &catalog);
    let notes = Arc::new(Mutex::new(Vec::new()));
    let backend = Arc::new(Es5TimerBackend::new());
    let mut registry = HostFunctionRegistry::restricted();
    timer_host_module()
        .install_from_catalog(&mut registry, &catalog)
        .expect("timer descriptors should install from the fixture catalog");
    let schema = vm::catalog_import_schemas(&catalog, "timer_fixture::note")
        .into_iter()
        .next()
        .expect("note import schema");
    let sink = Arc::clone(&notes);
    registry
        .register_catalog(schema, move || Box::new(Note(Arc::clone(&sink))))
        .expect("note adapter should register");
    registry.authorize_registered_builtin_import("timer_fixture::note");

    let mut machine = Vm::new(program);
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..Default::default()
    });
    machine.set_fuel(10_000_000);
    registry
        .bind_vm_cached(&mut machine)
        .expect("fixture adapters should bind");
    install_es5_timer_backend(&mut machine, Arc::clone(&backend));
    let status = machine.run();
    // The product only drains a halted script (`run_javascript_es5_with_timers`
    // and the CLI file route both stop before the drain when the run failed),
    // and `Vm::start_callable` requires a halted VM, so an aborted fixture run
    // leaves its registrations undrained exactly as the file route does.
    if matches!(status, Ok(VmStatus::Halted)) {
        backend.drain(&mut machine);
    }
    let notes = notes.lock().unwrap().clone();
    (backend, notes, status)
}

#[test]
fn slots_are_lowest_free_and_drain_orders_by_due_time() {
    let (backend, notes, status) = run_fixture(Fixture {
        registrations: vec![
            Registration {
                delay_ms: 30,
                payload: 1,
            },
            Registration {
                delay_ms: 10,
                payload: 2,
            },
            Registration {
                delay_ms: 20,
                payload: 3,
            },
        ],
        cancels: Vec::new(),
        note_handles: true,
        cancel_target: None,
        nested: None,
    });
    assert_eq!(status.expect("fixture halts"), VmStatus::Halted);
    // Registration-time notes record the returned handles, which are the
    // lowest free slots 0, 1, 2. The callback notes then follow the drain
    // order: 10 ms (payload 2), 20 ms (payload 3), 30 ms (payload 1).
    assert_eq!(notes, vec![0, 1, 2, 2, 3, 1]);
    assert_eq!(backend.pending_count(), 0);
    assert_eq!(backend.running_count(), 0);
}

#[test]
fn cancelled_slot_does_not_fire_and_unknown_handles_are_silent() {
    let mut fixture = Fixture {
        registrations: vec![Registration {
            delay_ms: 0,
            payload: 7,
        }],
        cancels: Vec::new(),
        note_handles: true,
        cancel_target: None,
        nested: None,
    };
    // After registration 0 (slot 0), cancel the live slot and two handles
    // that do not exist. Every `clearTimeout` reports its release on the
    // import result and none of them raises.
    fixture.cancels = vec![E::Var(0), E::Int(99), E::Int(-1)];
    let (backend, notes, status) = run_fixture(fixture);
    assert_eq!(status.expect("fixture halts"), VmStatus::Halted);
    // Only the handle note remains: the cancelled callback never ran.
    assert_eq!(notes, vec![0]);
    assert_eq!(backend.pending_count(), 0);
}

#[test]
fn seventeenth_live_timer_raises_too_many_timers() {
    let registrations = (0..=ES5_TIMER_SLOTS)
        .map(|_| Registration {
            delay_ms: 0,
            payload: 1,
        })
        .collect();
    let (backend, notes, status) = run_fixture(Fixture {
        registrations,
        cancels: Vec::new(),
        note_handles: true,
        cancel_target: None,
        nested: None,
    });
    let error = status.expect_err("the seventeenth live timer must fail");
    let message = format!("{error}");
    assert!(
        message.contains("too many timers"),
        "unexpected error: {message}"
    );
    // The first sixteen registrations succeeded and are still live; the
    // aborted script never reaches a drain (the product's failing-script path
    // exits first), so only the handle notes exist.
    assert_eq!(notes, (0..16).collect::<Vec<i64>>());
    assert_eq!(backend.pending_count(), ES5_TIMER_SLOTS);
}

#[test]
fn drain_runs_same_deadline_timers_in_slot_order() {
    let registrations = (0..4)
        .map(|payload| Registration {
            delay_ms: 0,
            payload,
        })
        .collect();
    let (_, notes, status) = run_fixture(Fixture {
        registrations,
        cancels: Vec::new(),
        note_handles: false,
        cancel_target: None,
        nested: None,
    });
    assert_eq!(status.expect("fixture halts"), VmStatus::Halted);
    assert_eq!(notes, vec![0, 1, 2, 3]);
}

/// A timer registered from inside a callback runs in the same drain, and a
/// slot cancelled from inside a callback never fires.
#[test]
fn drain_honours_cancellation_and_nested_registration_from_a_callback() {
    // Slots: A=0 (0 ms), B=1 (0 ms), C=2 (20 ms). A's callback cancels B and
    // registers D at 0 ms; D's deadline is later than A's but earlier than
    // C's 20 ms, so the drain order is A, D, C — B never runs.
    let (backend, notes, status) = run_fixture(Fixture {
        registrations: vec![
            Registration {
                delay_ms: 0,
                payload: 10,
            },
            Registration {
                delay_ms: 0,
                payload: 20,
            },
            Registration {
                delay_ms: 20,
                payload: 30,
            },
        ],
        cancels: Vec::new(),
        note_handles: false,
        cancel_target: Some(1),
        nested: Some(Registration {
            delay_ms: 0,
            payload: 40,
        }),
    });
    assert_eq!(status.expect("fixture halts"), VmStatus::Halted);
    assert_eq!(notes, vec![10, 40, 30]);
    assert_eq!(backend.pending_count(), 0);
}

/// `extend_catalog` adds exactly the two timer signatures and never drops a
/// base function, so the timer catalog is a distinct fingerprint.
#[test]
fn timer_catalog_is_the_shared_catalog_plus_two_exact_signatures() {
    let base = crate::runtime::cli::reference_array_cli_effective_catalog();
    let timer = extend_catalog(&base);
    assert_eq!(
        timer.functions().len(),
        base.functions().len() + 2,
        "the timer catalog must add exactly the two timer signatures"
    );
    for function in base.functions() {
        assert!(
            timer.functions().contains(function),
            "base function {} was dropped from the timer catalog",
            function.name
        );
    }
    for name in ["compat_timer::set_timeout", "compat_timer::clear_timeout"] {
        assert_eq!(
            timer.functions_named(name).len(),
            1,
            "{name} must be declared exactly once"
        );
    }
    assert_ne!(timer.as_ref(), base.as_ref());
}

/// The timer module installs only from the extended catalog: the untouched
/// base catalog has no timer signatures, so the install must be refused.
#[test]
fn timer_module_refuses_to_install_from_the_base_catalog() {
    let timer_catalog = extend_catalog(&crate::runtime::cli::reference_array_cli_effective_catalog());
    let mut registry = HostFunctionRegistry::new();
    timer_host_module()
        .install_from_catalog(&mut registry, &timer_catalog)
        .expect("timer descriptors install from the timer catalog");
    let base = crate::runtime::cli::reference_array_cli_effective_catalog();
    let mut base_registry = HostFunctionRegistry::new();
    assert!(
        timer_host_module()
            .install_from_catalog(&mut base_registry, &base)
            .is_err(),
        "the timer module must not install from the untouched base catalog"
    );
}

#[test]
fn cancel_by_slot_is_silent_outside_the_slot_range() {
    let backend = Es5TimerBackend::new();
    assert!(!backend.cancel(-1).expect("cancel is infallible here"));
    assert!(!backend.cancel(16).expect("cancel is infallible here"));
    assert!(!backend.cancel(7).expect("cancel is infallible here"));
    assert_eq!(backend.pending_count(), 0);
}

#[test]
fn catalog_publishes_the_two_exact_signatures() {
    let catalog = timer_host_module()
        .catalog()
        .expect("timer module catalog should build");
    let names: Vec<String> = catalog
        .functions()
        .iter()
        .map(|function| function.name.clone())
        .collect();
    assert_eq!(
        names,
        vec!["compat_timer::set_timeout", "compat_timer::clear_timeout"]
    );
    let set_timeout = &catalog.functions()[0];
    assert_eq!(set_timeout.params[0].passing, HostParamPassing::TakeOwned);
    assert_eq!(
        set_timeout.params[0].ty,
        HostTypeSchema::Callable {
            params: vec![HostTypeSchema::Bool],
            result: Box::new(HostTypeSchema::Unknown),
        }
    );
    assert_eq!(set_timeout.params[1].ty, HostTypeSchema::Int);
    assert_eq!(set_timeout.return_type, HostTypeSchema::Int);
    let clear = &catalog.functions()[1];
    assert_eq!(clear.params[0].ty, HostTypeSchema::Int);
    assert_eq!(clear.return_type, HostTypeSchema::Bool);
}
