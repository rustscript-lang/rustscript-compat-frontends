//! M0 production Lua controls, using the CLI's compile options and exact binder.

use std::path::Path;

use pd_vm_compat_frontends::LuaCollection;
use vm::{JitConfig, Program, Value, Vm, VmStatus};

#[allow(dead_code)]
mod cli {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/bin/pd-vm-compat-run.rs"
    ));

    pub(super) fn compile(path: &std::path::Path) -> (vm::Program, usize) {
        let compiled =
            vm::compile_source_file_with_options(path, strict_compile_options()).unwrap();
        (
            compiled.program.with_local_count(compiled.locals),
            compiled.locals,
        )
    }

    pub(super) fn bind(guest: &mut Vm) {
        guest.set_runtime_print_sink(|rendered| print!("{rendered}"));
        bind_imports(guest).unwrap();
    }
}

const HIGH_THRESHOLD: u32 = 100_000_000;
const CASES: [(&str, f64); 5] = [
    ("aggregate", 313856.0),
    ("nosort", 313853.0),
    ("arith", 65375500.5),
    ("half", 148180.0),
    ("count", 4000.0),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Off,
    Default,
    Observe,
}

impl Mode {
    const ALL: [Self; 3] = [Self::Off, Self::Default, Self::Observe];

    fn config(self) -> JitConfig {
        let default = JitConfig::default();
        match self {
            Self::Off => JitConfig {
                enabled: false,
                ..default
            },
            Self::Default => default,
            Self::Observe => JitConfig {
                hot_loop_threshold: HIGH_THRESHOLD,
                ..default
            },
        }
    }

    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Default => "default",
            Self::Observe => "observe",
        }
    }
}

fn fixture(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/lua-cpu-profile")
        .join(name)
        .join("run.lua")
}

fn new_guest(program: &Program, config: JitConfig) -> Vm {
    let mut guest = Vm::new_with_jit_config(program.clone(), config);
    cli::bind(&mut guest);
    guest
}

fn execute(guest: &mut Vm) -> Vec<Value> {
    let status = LuaCollection::run_vm(guest, None).expect("execute Lua");
    assert_eq!(status, VmStatus::Halted);
    LuaCollection::product_values(guest).expect("read Lua results")
}

fn mode_identity(mode: Mode, before: &JitConfig, after: &JitConfig, native: u64) -> bool {
    match mode {
        Mode::Off => !before.enabled && !after.enabled && native == 0,
        Mode::Default => before.enabled && *before == JitConfig::default(),
        Mode::Observe => {
            before.enabled
                && after.enabled
                && before.hot_loop_threshold == HIGH_THRESHOLD
                && after.hot_loop_threshold == HIGH_THRESHOLD
                && native == 0
        }
    }
}

#[derive(Debug)]
struct Rejection {
    reason: String,
    frame_key: u64,
    frame_slots: usize,
    root_ip: usize,
    line: Option<u32>,
}

impl std::fmt::Display for Rejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} (frame_key={} slots={} ip={} line={:?})",
            self.reason, self.frame_key, self.frame_slots, self.root_ip, self.line
        )
    }
}

fn first_rejection(program: &Program, snapshot: &vm::JitSnapshot) -> Option<Rejection> {
    snapshot.attempts.iter().find_map(|attempt| {
        let reason = attempt.result.as_ref().err()?.message();
        // At the pinned Core revision, u64::MAX is root; 0 is prototype 0.
        let frame_slots = if attempt.frame_key == u64::MAX {
            program.local_count
        } else {
            program.callable_prototypes[attempt.frame_key as usize].frame_local_count
        };
        Some(Rejection {
            reason,
            frame_key: attempt.frame_key,
            frame_slots,
            root_ip: attempt.root_ip,
            line: attempt.line,
        })
    })
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
#[path = "fixtures/lua-cpu-profile/support/measure.rs"]
mod measure;

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
#[test]
#[ignore = "explicit release CPU measurement"]
fn profile_cpu_matrix() {
    assert!(!cfg!(debug_assertions), "use cargo test --release");
    measure::matrix();
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "full-size workloads; use cargo test --release"
)]
fn profile_modes_and_results() {
    if !JitConfig::default().enabled {
        eprintln!("three-mode control requires Core native JIT support");
        return;
    }
    for (name, expected) in CASES {
        let (program, locals) = cli::compile(&fixture(name));
        for mode in Mode::ALL {
            let mut guest = new_guest(&program, mode.config());
            let before = *guest.jit_config();
            let values = execute(&mut guest);
            if name == "count" {
                // Comparison count depends on the algorithm, not the Lua result contract.
                assert!(
                    matches!(values.as_slice(), [Value::Float(count)] if (1.0..=expected).contains(count)),
                    "{name}/{mode:?}: expected a comparison count up to {expected}, got {values:?}"
                );
                println!("I1 count/{mode:?} result={values:?}");
            } else {
                assert_eq!(values, [Value::Float(expected)], "{name}/{mode:?}");
            }
            let snapshot = guest.jit_snapshot();
            let native = guest.jit_native_exec_count();
            assert!(
                mode_identity(mode, &before, &snapshot.config, native),
                "{name}: invalid {mode:?} identity: {before:?} -> {:?}, native={native}",
                snapshot.config
            );
            let first_rejection = first_rejection(guest.program(), &snapshot);
            let rejection = first_rejection.as_ref().map(ToString::to_string);
            println!(
                "{name}/{mode:?}: root_slots={locals} enabled={}->{} attempts={} traces={} native={native} first_rejection={rejection:?}",
                before.enabled,
                snapshot.config.enabled,
                snapshot.attempts.len(),
                snapshot.traces.len()
            );
            if mode == Mode::Default {
                if !snapshot.config.enabled {
                    assert!(
                        first_rejection.is_some(),
                        "{name}: disabled without a rejection"
                    );
                }
                if matches!(name, "nosort" | "arith") {
                    assert!(
                        native > 0,
                        "{name}: expected a real native positive control"
                    );
                }
            } else {
                assert!(snapshot.attempts.is_empty() && snapshot.traces.is_empty());
                // Real zero-native executions, fed to the opposite control's oracle.
                let wrong = if mode == Mode::Off {
                    Mode::Observe
                } else {
                    Mode::Off
                };
                assert!(!mode_identity(wrong, &before, &snapshot.config, native));
            }
        }
    }
}
