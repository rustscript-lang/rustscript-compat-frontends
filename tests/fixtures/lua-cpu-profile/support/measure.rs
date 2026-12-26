//! Linux release-only measurement; the ordinary test never uses these clocks.

use std::ffi::{c_char, c_int, c_long, c_void};
use std::time::Instant;

use super::{CASES, Mode, cli, execute, fixture, mode_identity, new_guest};
use vm::{Value, Vm};

#[repr(C)]
struct Timespec {
    seconds: c_long,
    nanoseconds: c_long,
}

unsafe extern "C" {
    fn clock_gettime(clock: c_int, time: *mut Timespec) -> c_int;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
}

fn cpu_ns() -> u64 {
    const CLOCK_PROCESS_CPUTIME_ID: c_int = 2; // Linux ABI
    let mut time = Timespec {
        seconds: 0,
        nanoseconds: 0,
    };
    // SAFETY: Linux timespec layout on this target; time is writable.
    assert_eq!(
        unsafe { clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &mut time) },
        0
    );
    time.seconds as u64 * 1_000_000_000 + time.nanoseconds as u64
}

// Only used in a dedicated profiler child, with the test sampler preloaded.
fn sampler(stage: &str, event: &std::ffi::CStr) {
    if std::env::var("M0_PROFILE_STAGE").as_deref() != Ok(stage) {
        return;
    }
    // SAFETY: resolve one of the sampler's two documented void(void) hooks.
    unsafe {
        let address = dlsym(std::ptr::null_mut(), event.as_ptr());
        assert!(!address.is_null(), "sampler hook missing: {event:?}");
        std::mem::transmute::<*mut c_void, unsafe extern "C" fn()>(address)();
    }
}

fn timed<T>(stage: &str, f: impl FnOnce() -> T) -> (T, u64, u128) {
    sampler(stage, c"sample_start");
    let wall = Instant::now();
    let cpu = cpu_ns();
    let output = f();
    let cpu = cpu_ns() - cpu;
    let wall = wall.elapsed().as_nanos();
    sampler(stage, c"sample_end");
    (output, cpu, wall)
}

fn rss_kib() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .expect("peak RSS")
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

fn row(
    case: &str,
    mode: &str,
    phase: &str,
    cpu: u64,
    wall: u128,
    details: std::fmt::Arguments<'_>,
) {
    println!(
        "M0\t{case}\t{mode}\t{phase}\t{cpu}\t{wall}\t{}\t{details}",
        rss_kib()
    );
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counters {
    attempts: usize,
    traces: usize,
    compile_ns: u64,
    region_compile_ns: u64,
    native: u64,
}

impl Counters {
    fn increment(self, previous: Self) -> Self {
        Self {
            attempts: self
                .attempts
                .checked_sub(previous.attempts)
                .expect("attempts regressed"),
            traces: self
                .traces
                .checked_sub(previous.traces)
                .expect("traces regressed"),
            compile_ns: self
                .compile_ns
                .checked_sub(previous.compile_ns)
                .expect("compile ns regressed"),
            region_compile_ns: self
                .region_compile_ns
                .checked_sub(previous.region_compile_ns)
                .expect("region compile ns regressed"),
            native: self
                .native
                .checked_sub(previous.native)
                .expect("native executions regressed"),
        }
    }

    fn adapted(self) -> bool {
        self.attempts != 0
            || self.traces != 0
            || self.compile_ns != 0
            || self.region_compile_ns != 0
    }
}

#[cfg(test)]
#[test]
fn region_only_compile_delta_is_adaptive() {
    let previous = Counters {
        region_compile_ns: 11,
        ..Counters::default()
    };
    let current = Counters {
        region_compile_ns: 14,
        ..previous
    };
    let delta = current.increment(previous);
    assert_eq!(delta.region_compile_ns, 3);
    assert!(delta.adapted(), "region-only compilation is adaptive");
    assert!(!current.increment(current).adapted());
}

fn pass(
    case: &str,
    mode: Mode,
    guest: &mut Vm,
    expected: f64,
    phase: &str,
    previous: Counters,
) -> Counters {
    let before = *guest.jit_config();
    let (values, cpu, wall) = timed(phase, || execute(guest));
    assert_eq!(values, [Value::Float(expected)], "{case}/{mode:?}/{phase}");
    let snapshot = guest.jit_snapshot();
    let after = snapshot.config;
    let counts = Counters {
        attempts: snapshot.attempts.len(),
        traces: snapshot.traces.len(),
        compile_ns: guest.jit_native_compile_time_ns(),
        region_compile_ns: guest.jit_native_region_compile_time_ns(),
        native: guest.jit_native_exec_count(),
    };
    let delta = counts.increment(previous);
    if phase == "first" {
        assert!(
            mode_identity(mode, &before, &after, delta.native),
            "{case}/{mode:?}: invalid mode identity"
        );
    }
    let rejection = super::first_rejection(guest.program(), &snapshot).map(|r| r.to_string());
    let class = match mode {
        Mode::Off => "interpreter",
        Mode::Observe => "observation",
        Mode::Default if delta.native > 0 => "native",
        Mode::Default if !after.enabled => "disabled-on-path",
        Mode::Default => "enabled-without-native",
    };
    if mode != Mode::Default {
        assert!(mode_identity(mode, &before, &after, delta.native));
        assert!(!delta.adapted());
    }
    row(
        case,
        mode.name(),
        phase,
        cpu,
        wall,
        format_args!(
            "result={expected}\tclass={class}\tenabled_before={}\tenabled_after={}\tthreshold={}\tattempts={}\ttraces={}\tcompile_ns={}\tregion_compile_ns={}\tnative={}\tattempts_delta={}\ttraces_delta={}\tcompile_ns_delta={}\tregion_compile_ns_delta={}\tnative_delta={}\texits={}\tloopbacks={}\tfirst_rejection={rejection:?}",
            before.enabled,
            after.enabled,
            before.hot_loop_threshold,
            counts.attempts,
            counts.traces,
            counts.compile_ns,
            counts.region_compile_ns,
            counts.native,
            delta.attempts,
            delta.traces,
            delta.compile_ns,
            delta.region_compile_ns,
            delta.native,
            snapshot.metrics.trace_exit_count,
            snapshot.metrics.native_loop_back_count,
        ),
    );
    counts
}

fn reuse(case: &str, mode: Mode, guest: &mut Vm, expected: f64, mut previous: Counters) {
    let mut quiet = 0;
    for i in 1..=10 {
        guest.reset_for_reuse().expect("reset production VM");
        let next = pass(
            case,
            mode,
            guest,
            expected,
            &format!("warmup-{i}"),
            previous,
        );
        quiet = if next.increment(previous).adapted() {
            0
        } else {
            quiet + 1
        };
        previous = next;
        if quiet == 2 {
            let mut adapted = false;
            for i in 1..=4 {
                guest.reset_for_reuse().expect("reset production VM");
                let next = pass(case, mode, guest, expected, &format!("reuse-{i}"), previous);
                adapted |= next.increment(previous).adapted();
                previous = next;
            }
            let status = if adapted {
                "adaptive-batch"
            } else {
                "warm-batch"
            };
            println!("M0-WARM\t{case}\t{}\t{status}", mode.name());
            return;
        }
    }
    println!("M0-WARM\t{case}\t{}\tadaptive-warmup-limit", mode.name());
}

pub(super) fn matrix() {
    let only_case = std::env::var("M0_CASE").ok();
    let only_mode = std::env::var("M0_MODE").ok();
    let cold_only = std::env::var_os("M0_COLD_ONLY").is_some();
    let profile = std::env::var("M0_PROFILE_STAGE").ok();
    assert!(only_case.as_ref().is_none_or(|case| {
        CASES
            .iter()
            .any(|(name, _)| name == case && name != &"count")
    }));
    assert!(
        only_mode
            .as_ref()
            .is_none_or(|name| Mode::ALL.iter().any(|mode| mode.name() == name))
    );
    if let Some(stage) = &profile {
        assert!(cold_only && only_case.is_some() && only_mode.is_some());
        assert!(stage == "compile" || stage == "first");
    }
    for (case, expected) in CASES {
        // Comparator count is a separate semantic diagnostic, never timed.
        if case == "count" || only_case.as_deref().is_some_and(|only| only != case) {
            continue;
        }
        let path = fixture(case);
        let ((program, locals), cpu, wall) = timed("compile", || cli::compile(&path));
        row(
            case,
            "-",
            "compile",
            cpu,
            wall,
            format_args!("root_slots={locals}"),
        );
        for mode in Mode::ALL {
            if only_mode.as_deref().is_some_and(|only| only != mode.name()) {
                continue;
            }
            let (mut guest, cpu, wall) = timed("bind", || new_guest(&program, mode.config()));
            row(case, mode.name(), "bind", cpu, wall, format_args!(""));
            let previous = pass(
                case,
                mode,
                &mut guest,
                expected,
                "first",
                Counters::default(),
            );
            if !cold_only {
                reuse(case, mode, &mut guest, expected, previous);
            }
        }
    }
}
