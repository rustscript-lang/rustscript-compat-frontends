# Lua CPU baseline (M0)

These are the full-size CHJ-129 inputs. Keep each `run.lua` in its own directory: the strict Lua catalog can discover modules next to the entry file. `count` is a comparator diagnostic and is never a timed workload. Its expected result depends on the sorting algorithm; the other four checksums are shared with LuaJIT.

From the Compat checkout, with the pinned Rust toolchain on `PATH` and `CARGO_HOME`, `CARGO_TARGET_DIR` and all three temp variables set to the assigned paths:

```sh
cargo build --release --offline --locked --bin pd-vm-compat-run
cargo test --release --offline --locked --test lua_cpu_profile -- profile_modes_and_results --exact --nocapture
taskset -c "$CPU" cargo test --release --offline --locked --test lua_cpu_profile -- profile_cpu_matrix --ignored --exact --nocapture --test-threads=1
```

Use an allowed Linux CPU (`os.sched_getaffinity(0)`), record its topology and the environment, and run in a quiet window. Record Compat and the locked Core revision, toolchain and Cargo flags, fixture bytes, and the exact test executable (Cargo reports its path). The measurement test compiles each case once and uses its `Program` for three fresh VMs, with the CLI's compile options and exact host binder. `off` means `enabled=false`; `observe` is still enabled at threshold 100,000,000. Default starts unmodified and may disable itself during execution. Its native execution delta, enabled transition and first rejection are independent observations. Active slots are from the rejecting frame, not necessarily the root.

The `M0` rows contain process CPU and monotonic wall nanoseconds and process peak RSS to date (KiB, not an interval delta). Compile includes the frontend and Core compilation; bind includes the Program clone, VM creation and exact binding. Execution includes the production Lua run and result projection, including any native compilation; it excludes assertion, snapshot, I/O and reset. Warmup requires two consecutive reuse passes with no new recording attempts, traces, or native compile time. Only `warm-batch` licenses a warm summary. `adaptive-batch` keeps all observations but classifies none as warm; `adaptive-warmup-limit` emits no warm measurements.

### Fresh-process pairs

Use the exact release test executables from two independent builds, `$BASELINE_DRIVER` and `$CANDIDATE_DRIVER`. Point `$BASELINE_FIXTURES` and `$CANDIDATE_FIXTURES` to the `tests/fixtures/lua-cpu-profile` directories **in the respective build checkouts**: the test embeds its build checkout path, so these options identify the inputs and do not redirect the test. Keep both checkouts and executables unchanged from A/A through A/B. Retain the original build receipts binding each executable to its Compat revision, Core pin, toolchain and flags; the runner checks file metadata and fixture bytes, not build provenance or host isolation.

Run A/A first for each build, then A/B, on the same CPU without builds or profiler runs in the measurement window. For example, to compare just `nosort/off`:

```sh
STEPS=tests/fixtures/lua-cpu-profile/support/pairs.py
python3 -B "$STEPS" "$BASELINE_DRIVER" --fixture-root "$BASELINE_FIXTURES" \
  --cpu "$CPU" --run aa --case nosort --mode off > "$TMPDIR/aa-baseline.jsonl" &&
python3 -B "$STEPS" "$CANDIDATE_DRIVER" --fixture-root "$CANDIDATE_FIXTURES" \
  --cpu "$CPU" --run aa --case nosort --mode off > "$TMPDIR/aa-candidate.jsonl" &&
python3 -B "$STEPS" "$BASELINE_DRIVER" --fixture-root "$BASELINE_FIXTURES" \
  --candidate-driver "$CANDIDATE_DRIVER" --candidate-fixture-root "$CANDIDATE_FIXTURES" \
  --aa-baseline "$TMPDIR/aa-baseline.jsonl" --aa-candidate "$TMPDIR/aa-candidate.jsonl" \
  --cpu "$CPU" --run ab --case nosort --mode off > "$TMPDIR/ab.jsonl"
```

Each cold group pre-runs A and B, then retains all four adjacent pairs in `AB, BA, AB, BA` order. Ratios always use B/A and use the `first` process-CPU stage; the raw child receipts retain the other stages, wall time, peak RSS, JIT observations and exit. A/A repeats the same mode and artifact and exits 2 if any group's maximum deviation from 1 exceeds 10%. Use `--case` and `--mode` to qualify only selected groups; preserve refused receipts and use a quieter window if needed.

A/B now compares revisions with exactly one explicit mode on both sides. The historical M0 `off` versus `default` A/B receipts are mode diagnostics, not revision comparisons. A/B requires two complete, current-schema A/A JSONL receipts with zero completion status. Before any launch it checks the requested CPU, cases, mode, build identity and exact fixture bytes, replays each receipt's child protocol and order, and recomputes noise from the first-stage CPU values. Older receipts lack the required identity and completion records. `qualified_for_comparison: true` and a zero final exit mean that this cold comparison has valid inputs and data; assess gains, direction agreement and any regressions separately against the two noise bands and the M1 criteria. Keep the JSONL and the controller's actual exit code together; do not use a partial file as a completed run.

`--run reuse` remains a single-artifact diagnostic with `--fixture-root`. It does not supply a noise band or qualification, and `warm-batch` does not imply native execution. The paired runner neither builds artifacts nor enables profiling.

Run the standard-library protocol tests with `python3 -B "$STEPS_DIR/test_pairs.py" -v` (where `STEPS_DIR=tests/fixtures/lua-cpu-profile/support`). They use only synthetic test drivers and do not produce measurement evidence.

### Independent diagnostics

- Run the real CLI with `--jit-dump --jit-dump-no-code`, separately with `--jit-hot-loop 100000000`. Run the comparator input separately, including under the pinned LuaJIT. For LuaJIT timing, run the same fixture, N and record order; increase whole-batch repetitions, not N, if CPU resolution is insufficient.
- Probe `perf stat -e task-clock true`. If access is denied, reuse `sampling.c` and `pc.py` from the CHJ-129 evidence. Build the former in the assigned temp directory with `cc -O2 -shared -fPIC … -o "$TMPDIR/sampling.so"`. Launch the exact ignored selector directly with `LD_PRELOAD`, `PCFILE`, `M0_CASE`, `M0_MODE`, `M0_COLD_ONLY=1`, and `M0_PROFILE_STAGE=compile` or `first`. The driver invokes the historical `sample_start`/`sample_end` hooks only around that stage. Preserve the unmodified addresses and maps; adapt the main executable's path to the symbolizer's `probe` alias in a copy if needed. Compare `count × 1 ms` to the stage CPU time; reject the distribution on a timer warning, saturation, or coverage outside 90–110%. Keep unresolved samples and don't attribute libc percentages to specific call sites without additional evidence.
