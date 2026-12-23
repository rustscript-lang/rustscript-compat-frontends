//! ES5 `setTimeout` / `clearTimeout` owned host module and timer backend.
//!
//! Pinned MicroQuickJS exposes two globals: `setTimeout(callback, delay)`
//! returns a live-timer slot `0..16` and raises `too many timers` once sixteen
//! timers are live together, and `clearTimeout(handle)` silently accepts
//! unknown or out-of-range handles. Both sides of that contract are *host*
//! work: the guest only coerces the argument (`ToInt32`) in its own IR, and
//! everything else — slot assignment, admission, cancellation, and the
//! post-script drain — lives here in Compat.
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
//!   delay_ms: Int) -> Int` reserves the lowest free slot, records the
//!   transferred callback in that slot, and returns the slot number. On any
//!   failure the reservation is released and the callback is restored, so a
//!   rejected registration never consumes a slot. The argument order is the
//!   pinned MicroQuickJS one: `setTimeout(callback, delay)`, callback first,
//!   which is also the order the guest lowerer emits.
//! - `compat_timer::clear_timeout(slot: Int) -> Bool` cancels a live slot and
//!   reports whether it really released one. An unknown, already-cancelled, or
//!   out-of-range slot is a silent success (`false`), as the pinned reference
//!   behaves; the guest uses that answer only to decide whether a permanent
//!   pin may be dropped, and the guest-visible `clearTimeout` result stays
//!   `undefined`.
//!
//! [`Es5TimerBackend`] owns every accepted registration **as the transferred
//! callable value itself**, not as an isolated callback VM. This frontend's
//! realm heap is a VM-owned host resource (the B1 owned-array carrier), and the
//! adapter closure every call site emits captures that carrier, so a callback
//! can only ever execute on the VM that created it: Core's
//! `spawn_owned_callable_vm` builds a fresh resource table and would reject the
//! captured handle with `resource_handle_wrong_table` before the body runs.
//! The backend is the sole admission authority (`ES5_TIMER_SLOTS`), so the
//! sixteenth-live cap is enforced atomically with the insertion. Slots are
//! integers, not byte-offsets: `reserve()` picks the lowest free id in `0..16`,
//! and the set_timeout handler binds the oldest outstanding reservation to the
//! incoming callable.
//!
//! The drain is *not* a `TimerBackend` implementation: it needs the halted
//! source VM, so it is [`Es5TimerBackend::drain`], which takes `&mut Vm` and
//! drives the stored adapter through the public `Vm::start_callable` entry
//! point. Because the adapter is invoked on the VM that created it, the
//! captured carrier handle and the callback's own realm bindings stay valid.
//!
//! Drain semantics (the pinned reference's one round, without wall-clock
//! sleeps):
//!
//! - Each step re-selects the *lowest* `(due_ms, id)` slot that is still live,
//!   so a callback cannot drain twice and a slot cancelled from inside a
//!   callback is skipped instead of firing.
//! - A callback that registers another timer (`setTimeout` inside a callback)
//!   is observed by the next step and runs in the *same* drain, in due order,
//!   which is how the pinned reference's queue behaves.
//! - Fuel is recharged before every callback, because the source run consumed
//!   the script's budget; a callback therefore never fails for lack of fuel.
//! - A callback failure is reported on stderr, recorded in a bounded diagnostic
//!   log with the slot it came from ([`Es5TimerBackend::callback_failures`]),
//!   and does not stop the rest of the drain.
//!
//! Realm-reference lifetime: the transferred value this backend holds is a
//! Core adapter whose captures are guest references (`ref_slot` +
//! `generation`). The realm collector cannot see the Core value, so the
//! frontend pins each registered callback record in the permanent bottom
//! intrinsic frame (`prelude::timer::pin_callback`). That frame is released
//! only by owner teardown, so the references stay generation-valid across
//! collections and across the post-Halt drain, including records registered
//! by a callback whose own activation frame has already left. `clearTimeout`
//! drops the pin for a slot only when this backend reports that it really
//! released one (`Ok(true)`).
//!
//! The drain hands a slot id back to the lowest-free producer *before* it
//! starts that callback, exactly as the pinned reference's queue does, so a
//! `setTimeout` inside the body legitimately reuses the running id and rewrites
//! that slot's pin. The running callback therefore cannot rely on the slot pin
//! for the duration of its body: the emitted adapter pins *itself* at a
//! separate running entry (`prelude::timer::running_pin`,
//! `timer_pin_base + TIMER_RUNNING_PIN`), which lies outside the `0..16` handle
//! domain, so no registration can overwrite it and no `clearTimeout` can clear
//! it. Nothing in this backend depends on the realm's allocator state.
//! A callback's *own* `throw` is reported correctly whenever its body does
//! run: the emitted adapter raises the realm's fatal
//! `uncaught JavaScript throw` host error, and the drain records it against
//! the slot and continues.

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
    HostParamPassing, HostParamSchema, HostTypeSchema, OwnedHostCall, OwnedHostContext, Value, Vm,
    VmError, VmResult,
};

/// Live timer capacity of the pinned ES5 surface. Exactly sixteen handles may
/// be live at once; the seventeenth live registration raises `too many timers`.
pub const ES5_TIMER_SLOTS: usize = 16;

/// Fuel recharged before each drained callback.
///
/// The source run already spent the script's budget (and the CLI may have
/// configured that budget at all), so a callback is given a fresh deterministic
/// budget of its own instead of inheriting an exhausted one.
pub const TIMER_CALLBACK_FUEL: u64 = 100_000_000;

/// The call argument carrying the transferred callback in the adapter.
/// Pinned MicroQuickJS `mqjs` (`setTimeout(callback, delay)`) puts the
/// callback first and the delay second, and the guest lowerer emits exactly
/// that order; `clearTimeout` takes the handle first.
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
    /// The slot the failing callback was drained from.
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
    /// The transferred adapter callable, still owned by the source VM.
    callable: Value,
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
/// Every accepted registration is held here as its transferred adapter
/// callable, so the embedder can cancel by slot ([`Self::cancel`]) and drain
/// after the source script returns ([`Self::drain`]) on the source VM.
pub struct Es5TimerBackend {
    state: Mutex<TimerState>,
    running: AtomicUsize,
    /// Bounded log of callback failures, in drain order.
    ///
    /// stderr stays the reporting channel (`record_callback_failure` always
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

    /// Binds the reservation `id` to a live slot holding `callable`.
    ///
    /// The caller reserved `id` first, so a failure here can only come from a
    /// slot that was already cancelled in between; the reservation is released
    /// and `too many timers` is reported exactly as `reserve` does.
    pub fn register(&self, id: i32, delay: Duration, callable: Value) -> VmResult<()> {
        let mut state = self.lock();
        let reserved = state
            .reservations
            .iter()
            .position(|slot| *slot == id)
            .map(|position| state.reservations.remove(position));
        if reserved.is_none() {
            return Err(VmError::HostError("too many timers".to_string()));
        }
        let delay_ms = i64::try_from(delay.as_millis()).unwrap_or(i64::MAX);
        state.live.push(Slot {
            id,
            due_ms: monotonic_millis().saturating_add(delay_ms),
            callable,
        });
        Ok(())
    }

    /// Cancels one slot and reports whether it really released a live one.
    /// Unknown, out-of-range, and already-cancelled handles are silent
    /// successes (`Ok(false)`), and so is the slot of the callback whose body
    /// is currently running: the drain already took that slot out of the table,
    /// so a callback clearing itself released nothing.
    ///
    /// A slot that a running callback cancels is removed here, and the drain
    /// re-selects from the remaining live slots, so the cancelled callback
    /// never fires.
    pub fn cancel(&self, id: i32) -> VmResult<bool> {
        if !(0..ES5_TIMER_SLOTS as i32).contains(&id) {
            return Ok(false);
        }
        let mut state = self.lock();
        let removed = state
            .live
            .iter()
            .position(|slot| slot.id == id)
            .map(|position| state.live.remove(position));
        Ok(removed.is_some())
    }

    /// Number of slots still registered (live or waiting to be drained).
    pub fn pending_count(&self) -> usize {
        self.lock().live.len()
    }

    /// Number of callbacks the drain is currently executing.
    pub fn running_count(&self) -> usize {
        self.running.load(Ordering::Relaxed)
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

    /// Removes and returns the live slot with the smallest `(due_ms, id)`.
    ///
    /// Selecting one slot at a time (instead of taking the whole queue up
    /// front) is what makes cancellation and nested registration work inside
    /// a drain: a slot the caller cancelled is no longer in `live`, and a timer
    /// registered by a callback is already there when the next step looks.
    fn next_due(&self) -> Option<Slot> {
        let mut state = self.lock();
        let position = state
            .live
            .iter()
            .enumerate()
            .min_by_key(|(_, slot)| (slot.due_ms, slot.id))
            .map(|(position, _)| position)?;
        Some(state.live.remove(position))
    }

    /// Runs every live callback once, in `(due_ms, id)` order, with
    /// [`TIMER_CALLBACK_FUEL`] recharged before each one.
    ///
    /// `machine` must be the halted source VM the callables were transferred
    /// from: the adapter callable and its captured realm carrier belong to that
    /// VM's resource table, so it is the only VM that can execute them, and
    /// `Vm::start_callable` refuses a VM whose frames are still live. A script
    /// that *failed* therefore never reaches this call: both product routes
    /// report the error and stop before draining, so no callback of a failing
    /// script runs.
    pub fn drain(&self, machine: &mut Vm) {
        self.drain_with_fuel(machine, TIMER_CALLBACK_FUEL);
    }

    /// [`Self::drain`] with an explicit per-callback fuel recharge.
    pub fn drain_with_fuel(&self, machine: &mut Vm, fuel: u64) {
        while let Some(slot) = self.next_due() {
            machine.set_fuel(fuel);
            self.running.fetch_add(1, Ordering::Relaxed);
            let outcome = machine.start_callable(slot.callable.clone(), &[Value::Bool(false)]);
            self.running.fetch_sub(1, Ordering::Relaxed);
            if let Err(error) = outcome {
                // The rendered form carries the callback's source line, which
                // is the only location a drained callback can be reported at.
                let message = vm::render_vm_error(machine, &error);
                self.record_callback_failure(slot.id, message);
            }
            drop(slot);
        }
    }

    /// Cancels every live slot and clears outstanding reservations.
    ///
    /// The stored callables are simply dropped: they belong to a VM, and a
    /// shutdown VM releases them through the ordinary lifecycle.
    pub fn shutdown(&self) -> VmResult<()> {
        let mut state = self.lock();
        state.reservations.clear();
        state.live.clear();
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

/// Installs the Compat [`Es5TimerHandle`] for one VM.
///
/// The Core timer runtime is deliberately *not* installed: this backend owns
/// its callables directly and executes them on the source VM, so no
/// `TimerHostState`, no `max_pending` registration path, and no isolated
/// callback VM is involved.
pub fn install_es5_timer_backend(machine: &mut Vm, backend: Arc<Es5TimerBackend>) {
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
        HostTypeSchema::Bool,
    )
    .with_description(
        "Cancels one ES5 timer slot; unknown handles are silent, reports whether one was released",
    )
}

struct SetTimeout;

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
        // The adapter callable is taken (not cloned) so the guest cannot keep
        // a second reference to a callback the host now owns. Every failure
        // after this point restores it exactly once.
        let callback = call.take_arg(TIMER_CALLBACK_ARG)?;
        if !matches!(callback, Value::Callable(_)) {
            call.restore_arg(TIMER_CALLBACK_ARG, callback)?;
            return Err(VmError::TypeMismatch("callable"));
        }
        let slot = match backend.reserve() {
            Ok(slot) => slot,
            Err(error) => {
                call.restore_arg(TIMER_CALLBACK_ARG, callback)?;
                return Err(error);
            }
        };
        match backend.register(slot, Duration::from_millis(delay_ms as u64), callback.clone()) {
            Ok(()) => Ok(CallOutcome::Return(CallReturn::one(Value::Int(
                i64::from(slot),
            )))),
            Err(error) => {
                call.restore_arg(TIMER_CALLBACK_ARG, callback)?;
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
        let released = backend.cancel(slot)?;
        // The Bool is the host's release report: the guest keeps the callback's
        // permanent pin unless this says the slot really left the table. The
        // guest-visible `clearTimeout` result stays `undefined`; the frontend
        // maps it in its own IR.
        Ok(CallOutcome::Return(CallReturn::one(Value::Bool(
            released,
        ))))
    }
}

struct SetTimeoutFactory;

impl HostOwnedAdapterFactory for SetTimeoutFactory {
    fn create(&self, _context: OwnedHostContext<'_>) -> Box<dyn HostOwnedFunction> {
        Box::new(SetTimeout)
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
