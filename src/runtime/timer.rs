//! ES5 `setTimeout` / `clearTimeout` owned host module and timer backend.
//!
//! Pinned MicroQuickJS exposes two globals: `setTimeout(delay, callback)` returns
//! a live-timer slot `0..16` and raises `too many timers` once sixteen timers
//! are live together, and `clearTimeout(handle)` silently accepts unknown or
//! out-of-range handles. Both sides of that contract are *host* work: the guest
//! only coerces the argument (`ToInt32`) in its own IR, and everything else —
//! slot assignment, admission, cancellation, and the post-script drain — lives
//! here in Compat.
//!
//! The module is explicitly opt-in. It is not part of the shared runtime
//! catalog: a program that never mentions `setTimeout` does not import it,
//! and callers that compile the timers must compose [`extend_catalog`] into
//! the catalog they already pass the frontend and install
//! [`timer_host_module`] from that same catalog.
//!
//! Guest protocol:
//!
//! - `compat_timer::set_timeout(callback: Callable{Bool->Unknown} TakeOwned,
//!   delay_ms: Int) -> Int` reserves the lowest free slot, hands the transferred
//!   callback to [`vm::register_owned_timer`] (which owns the isolated callback
//!   VM and its rollback contract), and returns the slot number. On any failure
//!   the reservation is released, so a rejected registration never consumes a
//!   slot. The argument order is the pinned MicroQuickJS one:
//!   `setTimeout(callback, delay)`, callback first.
//! - `compat_timer::clear_timeout(slot: Int) -> Unit` cancels a live slot. An
//!   unknown, already-cancelled, or out-of-range slot is a silent success, as
//!   the pinned reference behaves.
//!
//! [`Es5TimerBackend`] owns every accepted [`vm::TimerRegistration`]; it is the
//! sole admission authority (`max_pending == max_running == 16`), so the
//! sixteenth-live cap is enforced atomically with the insertion. Slots are
//! integers, not byte-offsets: `reserve()` picks the lowest free id in `0..16`,
//! and `register()` binds the oldest outstanding reservation to the incoming
//! registration.
//!
//! The drain is *not* part of [`vm::TimerBackend`]. Compat owns the process
//! entrypoint, so after `vm::cli::run_with_args` returns it calls
//! [`Es5TimerBackend::drain`], which pops slots ordered by `(due_ms, id)`,
//! drives each callback through `OwnedTimerCallback::start(false)`, discards
//! the result, and drops the slot. No wall-clock sleep is performed: every
//! registered timer runs exactly once, in due order.
//!
//! A callback that fails is reported on stderr and also kept in a bounded
//! diagnostic log with the slot it came from
//! ([`Es5TimerBackend::callback_failures`]), so in-process callers can
//! observe a failure without capturing the process-wide stderr stream.
//!
//! Boundary inherited from Core's owned-callback VM: this frontend's realm
//! heap is a VM-owned host resource (the B1 owned-array carrier). A transferred
//! ES5 callback captures that carrier, and `spawn_owned_callable_vm` creates a
//! fresh resource table, so the callback VM rejects the handle with
//! `resource_handle_wrong_table` before the body runs. The backend, slot table,
//! admission, cancellation and drain are complete and correct; executing ES5
//! callback bodies needs the realm to cross into the callback VM (a Core or
//! frontend-representation change, not a timer-backend one).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use vm::host_extension::{
    HostAdapterDescriptor, HostBindingDescriptor, HostBindingKind, HostFunctionDescriptor,
    HostModuleDescriptor, HostResourceTypeMeta, guest_resource_effects,
};
use vm::{
    CallOutcome, CallReturn, HostFunctionSchema, HostOwnedAdapterFactory, HostOwnedFunction,
    HostParamPassing, HostParamSchema, HostTypeSchema, OwnedHostCall, OwnedHostContext,
    TimerBackend, TimerCallbackError, TimerConfig, TimerHostExt, TimerRegistration,
    Value, Vm, VmError, VmResult, register_owned_timer,
};

/// Live timer capacity of the pinned ES5 surface. Exactly sixteen handles may
/// be live at once; the seventeenth live registration raises `too many timers`.
pub const ES5_TIMER_SLOTS: usize = 16;

/// The call argument carrying the transferred callback in both adapters.
/// Pinned MicroQuickJS `mqjs` (`setTimeout(callback, delay)`) puts the
/// callback first and the delay second; `clearTimeout` takes the handle first.
const TIMER_CALLBACK_ARG: usize = 0;
/// The call argument carrying the millisecond delay.
const TIMER_DELAY_ARG: usize = 1;

/// Milliseconds from `CLOCK_MONOTONIC`, the registration ordering clock.
///
/// The value is only compared between registrations in the same process, so
/// the epoch (boot) is irrelevant and cannot move backwards.
fn monotonic_millis() -> i64 {
    #[repr(C)]
    struct Timespec {
        sec: i64,
        nsec: i64,
    }
    unsafe extern "C" {
        fn clock_gettime(clk_id: i32, tp: *mut Timespec) -> i32;
    }
    const CLOCK_MONOTONIC: i32 = 1;
    let mut spec = Timespec { sec: 0, nsec: 0 };
    let rc = unsafe { clock_gettime(CLOCK_MONOTONIC, &mut spec) };
    if rc != 0 || spec.sec < 0 || spec.nsec < 0 {
        return 0;
    }
    spec.sec
        .saturating_mul(1_000)
        .saturating_add(spec.nsec / 1_000_000)
}

/// One callback failure recorded by the backend, in drain order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimerCallbackFailure {
    /// The slot the failing callback was drained from. `-1` marks a failure
    /// reported outside a Compat drain round (the generic Core reporting path).
    pub slot: i32,
    pub message: String,
}

/// Capacity of the bounded callback-failure log. The ES5 slot ceiling; a
/// longer log would only record failures the source can no longer correlate
/// with a live handle.
const FAILURE_LOG_CAPACITY: usize = ES5_TIMER_SLOTS;

/// One backend-owned live slot.
struct Slot {
    id: i32,
    /// Deadline on the monotonic registration clock. Draining orders by
    /// `(due_ms, id)`; there is no wall-clock wait.
    due_ms: i64,
    callback: vm::OwnedTimerCallback,
}

/// Mutable backend state, kept under one lock so admission, the slot table,
/// and the reservation queue can never disagree.
#[derive(Default)]
struct TimerState {
    live: Vec<Slot>,
    /// Slot ids handed out by [`Es5TimerBackend::reserve`] whose registration
    /// has not completed yet. A failure releases the reservation.
    reservations: VecDeque<i32>,
}

/// Compat-owned timer backend for the ES5 two-function surface.
///
/// Every accepted registration is held here, including its isolated callback
/// VM, so the embedder can cancel by slot ([`Self::cancel`]) and drain after
/// the source script returns ([`Self::drain`]).
pub struct Es5TimerBackend {
    state: Mutex<TimerState>,
    running: AtomicUsize,
    /// Bounded log of callback failures, in drain order.
    ///
    /// stderr stays the reporting channel (`report_callback_error` always
    /// writes it). This bounded copy exists so diagnostics and in-process
    /// tests can observe a callback failure — and which slot produced it —
    /// without capturing a process-wide stderr stream.
    callback_failures: Mutex<Vec<TimerCallbackFailure>>,
}

impl Default for Es5TimerBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl Es5TimerBackend {
    /// Admission limits carried on every registration: the sixteen-slot ES5
    /// cap, enforced atomically with insertion.
    pub const CONFIG: TimerConfig = TimerConfig {
        max_pending: ES5_TIMER_SLOTS,
        max_running: ES5_TIMER_SLOTS,
    };

    pub fn new() -> Self {
        Self {
            state: Mutex::new(TimerState::default()),
            running: AtomicUsize::new(0),
            callback_failures: Mutex::new(Vec::new()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TimerState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Reserves the lowest free slot id in `0..16`.
    ///
    /// The reservation is the *only* producer of the `too many timers` error,
    /// so the message text is the pinned reference's and appears nowhere else.
    pub fn reserve(&self) -> VmResult<i32> {
        let mut state = self.lock();
        if state.live.len() + state.reservations.len() >= ES5_TIMER_SLOTS {
            return Err(VmError::HostError("too many timers".to_string()));
        }
        let id = (0..ES5_TIMER_SLOTS as i32)
            .find(|id| {
                !state.live.iter().any(|slot| slot.id == *id)
                    && !state.reservations.contains(id)
            })
            .ok_or_else(|| VmError::HostError("too many timers".to_string()))?;
        state.reservations.push_back(id);
        Ok(id)
    }

    /// Releases a reservation whose registration never completed.
    ///
    /// Silent when the id is unknown, already registered, or out of range:
    /// the rollback path can run after a registration that already consumed
    /// its reservation, and must not disturb that live slot.
    pub fn release(&self, id: i32) {
        let mut state = self.lock();
        if let Some(position) = state.reservations.iter().position(|slot| *slot == id) {
            state.reservations.remove(position);
        }
    }

    /// Cancels one slot. Unknown, out-of-range, and already-cancelled handles
    /// are silent successes (`Ok(false)`).
    pub fn cancel(&self, id: i32) -> VmResult<bool> {
        let removed = if (0..ES5_TIMER_SLOTS as i32).contains(&id) {
            let mut state = self.lock();
            state
                .live
                .iter()
                .position(|slot| slot.id == id)
                .map(|position| state.live.remove(position))
        } else {
            None
        };
        let Some(mut slot) = removed else {
            return Ok(false);
        };
        slot.callback.cancel()?;
        drop(slot);
        Ok(true)
    }

    /// Snapshot of the bounded callback-failure log, in drain order.
    ///
    /// stderr reporting is unchanged; this is the diagnostic copy.
    pub fn callback_failures(&self) -> Vec<TimerCallbackFailure> {
        self.callback_failures
            .lock()
            .map(|log| log.clone())
            .unwrap_or_default()
    }

    /// Drops the diagnostic copy. stderr reporting is unaffected.
    pub fn clear_callback_failures(&self) {
        if let Ok(mut log) = self.callback_failures.lock() {
            log.clear();
        }
    }

    /// Records one failure on stderr and in the bounded diagnostic log.
    fn record_callback_failure(&self, slot: i32, message: String) {
        if let Ok(mut log) = self.callback_failures.lock()
            && log.len() < FAILURE_LOG_CAPACITY
        {
            log.push(TimerCallbackFailure {
                slot,
                message: message.clone(),
            });
        }
        eprintln!("compat timer callback error: {message}");
    }

    /// Runs every live callback once, in `(due_ms, id)` order, then drops the
    /// slots.
    ///
    /// The callback's `premature` flag is not observable through the ES5
    /// adapter, so `false` is passed unconditionally. Every registered timer
    /// runs exactly once; a callback failure is recorded against its slot id
    /// and does not stop the rest of the drain.
    pub fn drain(&self) {
        let mut slots = {
            let mut state = self.lock();
            std::mem::take(&mut state.live)
        };
        if slots.is_empty() {
            return;
        }
        slots.sort_by(|left, right| {
            (left.due_ms, left.id)
                .cmp(&(right.due_ms, right.id))
        });
        for mut slot in slots {
            self.running.fetch_add(1, Ordering::Relaxed);
            let outcome = slot.callback.start(false);
            self.running.fetch_sub(1, Ordering::Relaxed);
            if let Err(error) = outcome {
                self.record_callback_failure(slot.id, error.to_string());
            }
            drop(slot);
        }
    }
}

impl TimerBackend for Es5TimerBackend {
    fn register(&self, registration: TimerRegistration) -> VmResult<()> {
        let mut state = self.lock();
        if state.live.len() >= ES5_TIMER_SLOTS || state.live.len() >= registration.max_pending {
            return Err(VmError::HostError("too many timers".to_string()));
        }
        let id = state
            .reservations
            .pop_front()
            .or_else(|| {
                (0..ES5_TIMER_SLOTS as i32)
                    .find(|id| !state.live.iter().any(|slot| slot.id == *id))
            })
            .ok_or_else(|| VmError::HostError("too many timers".to_string()))?;
        let delay_ms = i64::try_from(registration.delay.as_millis()).unwrap_or(i64::MAX);
        state.live.push(Slot {
            id,
            due_ms: monotonic_millis().saturating_add(delay_ms),
            callback: registration.callback,
        });
        Ok(())
    }

    fn pending_count(&self) -> usize {
        self.lock().live.len()
    }

    fn running_count(&self) -> usize {
        self.running.load(Ordering::Relaxed)
    }

    fn report_callback_error(&self, error: TimerCallbackError) {
        self.record_callback_failure(-1, error.error.to_string());
    }

    fn shutdown(&self) -> VmResult<()> {
        let slots = {
            let mut state = self.lock();
            state.reservations.clear();
            std::mem::take(&mut state.live)
        };
        for mut slot in slots {
            slot.callback.cancel()?;
        }
        Ok(())
    }
}

/// VM module state carrying the one backend the handlers reach.
///
/// The handlers resolve it through `host_context().module_state()`, so a
/// descriptor factory never captures a cross-hook `Arc` and the catalog
/// install path stays stateless.
pub struct Es5TimerHandle {
    backend: Arc<Es5TimerBackend>,
}

impl Es5TimerHandle {
    pub fn new(backend: Arc<Es5TimerBackend>) -> Self {
        Self { backend }
    }

    pub fn backend(&self) -> Arc<Es5TimerBackend> {
        Arc::clone(&self.backend)
    }
}

/// Installs the Core timer runtime (state-only: the guest never calls
/// `timer::*`) and the Compat handle for one VM.
///
/// `register_owned_timer` requires the installed [`vm::TimerHostState`],
/// because that is where the admission limits and the backend come from.
pub fn install_es5_timer_runtime(machine: &mut Vm, backend: Arc<Es5TimerBackend>) {
    machine.install_timer_runtime(
        Arc::clone(&backend) as Arc<dyn TimerBackend>,
        Es5TimerBackend::CONFIG,
    );
    machine
        .host_context()
        .set_module_state(Es5TimerHandle::new(backend));
}

fn timer_backend(call: &mut OwnedHostCall<'_>) -> VmResult<Arc<Es5TimerBackend>> {
    let context = call.vm().host_context();
    let handle = context
        .module_state::<Es5TimerHandle>()
        .ok_or_else(|| VmError::HostError("compat timer runtime is not installed".to_string()))?;
    Ok(handle.backend())
}

fn set_timeout_schema() -> HostFunctionSchema {
    HostFunctionSchema::with_return(
        "compat_timer::set_timeout",
        vec![
            HostParamSchema::with_passing(
                "callback",
                HostTypeSchema::Callable {
                    params: vec![HostTypeSchema::Bool],
                    result: Box::new(HostTypeSchema::Unknown),
                },
                HostParamPassing::TakeOwned,
            ),
            HostParamSchema::value("delay_ms", HostTypeSchema::Int),
        ],
        HostTypeSchema::Int,
    )
    .with_description("Registers an owned one-shot ES5 timer callback")
}

fn clear_timeout_schema() -> HostFunctionSchema {
    HostFunctionSchema::with_return(
        "compat_timer::clear_timeout",
        vec![HostParamSchema::value("slot", HostTypeSchema::Int)],
        HostTypeSchema::Unit,
    )
    .with_description("Cancels one ES5 timer slot; unknown handles are silent")
}

struct SetTimeout {
    registry: vm::HostFunctionRegistry,
}

impl HostOwnedFunction for SetTimeout {
    fn call(&mut self, call: &mut OwnedHostCall<'_>) -> VmResult<CallOutcome> {
        let delay_ms = match call.arg(TIMER_DELAY_ARG) {
            Some(Value::Int(value)) => *value,
            _ => return Err(VmError::TypeMismatch("ES5 timer delay")),
        };
        // The guest already applies ToInt32 and clamps negative results to
        // zero; a direct embedding call keeps the pinned reference's
        // past-due-means-due-now behavior instead of failing.
        let delay_ms = delay_ms.max(0);
        let backend = timer_backend(call)?;
        let slot = backend.reserve()?;
        let registration = register_owned_timer(
            call,
            &self.registry,
            TIMER_CALLBACK_ARG,
            Duration::from_millis(delay_ms as u64),
            None,
        );
        match registration {
            Ok(_) => Ok(CallOutcome::Return(CallReturn::one(Value::Int(
                i64::from(slot),
            )))),
            Err(error) => {
                backend.release(slot);
                Err(error)
            }
        }
    }
}

struct ClearTimeout;

impl HostOwnedFunction for ClearTimeout {
    fn call(&mut self, call: &mut OwnedHostCall<'_>) -> VmResult<CallOutcome> {
        let slot = match call.arg(0) {
            Some(Value::Int(value)) => {
                // The slot space is 0..16, so a value outside `i32` is
                // out-of-range by definition and cancels nothing.
                i32::try_from(*value).unwrap_or(-1)
            }
            _ => -1,
        };
        let backend = timer_backend(call)?;
        backend.cancel(slot)?;
        // Unit is the logical "nothing to return"; the frontend maps it to the
        // guest `undefined` record exactly as the `print` slice does.
        Ok(CallOutcome::Return(CallReturn::one(Value::Null)))
    }
}

struct SetTimeoutFactory;

impl HostOwnedAdapterFactory for SetTimeoutFactory {
    fn create(&self, context: OwnedHostContext<'_>) -> Box<dyn HostOwnedFunction> {
        Box::new(SetTimeout {
            registry: context.registry().clone(),
        })
    }
}

struct ClearTimeoutFactory;

impl HostOwnedAdapterFactory for ClearTimeoutFactory {
    fn create(&self, _context: OwnedHostContext<'_>) -> Box<dyn HostOwnedFunction> {
        Box::new(ClearTimeout)
    }
}

static SET_TIMEOUT_FACTORY: SetTimeoutFactory = SetTimeoutFactory;
static CLEAR_TIMEOUT_FACTORY: ClearTimeoutFactory = ClearTimeoutFactory;

fn set_timeout_descriptor() -> HostFunctionDescriptor {
    let schema = set_timeout_schema();
    let effects = guest_resource_effects(&schema);
    HostFunctionDescriptor {
        schema,
        binding: HostBindingDescriptor {
            kind: HostBindingKind::Owned,
        },
        adapter: HostAdapterDescriptor::Owned(&SET_TIMEOUT_FACTORY),
        effects,
        resource_types: Vec::new(),
    }
}

fn clear_timeout_descriptor() -> HostFunctionDescriptor {
    let schema = clear_timeout_schema();
    let effects = guest_resource_effects(&schema);
    HostFunctionDescriptor {
        schema,
        binding: HostBindingDescriptor {
            kind: HostBindingKind::Owned,
        },
        adapter: HostAdapterDescriptor::Owned(&CLEAR_TIMEOUT_FACTORY),
        effects,
        resource_types: Vec::new(),
    }
}

const TIMER_FUNCTIONS: &[fn() -> HostFunctionDescriptor] =
    &[set_timeout_descriptor, clear_timeout_descriptor];

/// `compat_timer` owned module: `set_timeout` and `clear_timeout`.
pub fn timer_host_module() -> HostModuleDescriptor {
    const RESOURCES: &[fn() -> HostResourceTypeMeta] = &[];
    HostModuleDescriptor {
        name: "compat_timer",
        functions: TIMER_FUNCTIONS,
        resources: RESOURCES,
    }
}

/// Copy `base` and add the two ES5 timer signatures.
///
/// The two catalogs differ only by those functions, so a source that never
/// installs the host keeps the caller's original catalog fingerprint.
pub fn extend_catalog(base: &vm::HostApiCatalog) -> Arc<vm::HostApiCatalog> {
    let mut builder = vm::HostApiCatalog::builder();
    for resource in base.resources() {
        builder.resource(resource.clone());
    }
    for schema in base.structs() {
        builder.named_struct(schema.clone());
    }
    for function in base.functions() {
        builder.function(function.clone());
    }
    for factory in TIMER_FUNCTIONS {
        builder.function((*factory)().schema);
    }
    Arc::new(
        builder
            .build()
            .expect("ES5 timer module extends a valid catalog"),
    )
}

#[cfg(test)]
#[path = "timer_tests.rs"]
mod timer_tests;
