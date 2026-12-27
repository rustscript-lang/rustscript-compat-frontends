# Lua CPU baseline (M0)

These are the full-size CHJ-129 inputs. Keep each `run.lua` in its own directory: the strict Lua catalog can discover modules next to the entry file. `count` is a comparator diagnostic and is never a timed workload. Its expected result depends on the sorting algorithm; the other four checksums are shared with LuaJIT.

From the Compat checkout, with the pinned Rust toolchain on `PATH` and `CARGO_HOME`, `CARGO_TARGET_DIR` and all three temp variables set to the assigned paths:

```sh
cargo build --release --offline --locked --bin pd-vm-compat-run
cargo test --release --offline --locked --test lua_cpu_profile -- profile_modes_and_results --exact --nocapture
taskset -c "$CPU" cargo test --release --offline --locked --test lua_cpu_profile -- profile_cpu_matrix --ignored --exact --nocapture --test-threads=1
```

Use an allowed Linux CPU (`os.sched_getaffinity(0)`), record its topology and the environment, and run in a quiet window. Record Compat and the locked Core revision, toolchain and Cargo flags, fixture bytes, and the exact test executable (Cargo reports its path). The measurement test compiles each case once and uses its `Program` for three fresh VMs, with the CLI's compile options and exact host binder. `off` means `enabled=false`; `observe` is still enabled at threshold 100,000,000. Default starts unmodified and may disable itself during execution. Its native execution delta, enabled transition and first rejection are independent observations. Active slots are from the rejecting frame, not necessarily the root.

The `M0` rows contain process CPU and monotonic wall nanoseconds and process peak RSS to date (KiB, not an interval delta). Compile includes the frontend and Core compilation; bind includes the Program clone, VM creation and exact binding. Execution includes the production Lua run and result projection, including any native compilation; it excludes assertion, snapshot, I/O and reset. After `reset_for_reuse()` on the same VM, warmup requires two consecutive passes with no increase in recording attempts, traces, trace native compile time (`compile_ns`), or region native compile time (`region_compile_ns`). Each execution row records cumulative counts and per-pass deltas. Warmup stops after at most ten passes. Once ready, all four `reuse-*` passes must have zero deltas for those four counters. Only `warm-batch` qualifies for a warm sample; `adaptive-batch` preserves all four observations but qualifies none, and `adaptive-warmup-limit` has no reuse samples.

### Fresh-process pairs

Use the exact release test executables from two independent builds, `$BASELINE_DRIVER` and `$CANDIDATE_DRIVER`. Point `$BASELINE_FIXTURES` and `$CANDIDATE_FIXTURES` to the `tests/fixtures/lua-cpu-profile` directories **in the respective build checkouts**: the test embeds its build checkout path, so these options identify the inputs and do not redirect the test. Keep both checkouts and executables unchanged from A/A through A/B. Retain the original build receipts binding each executable to its Compat revision, Core pin, toolchain and flags; the runner checks file metadata and fixture bytes, not build provenance or host isolation.

Run A/A separately for each build, then A/B, on the same CPU without builds or profiler runs in the measurement window. Each invocation requires an explicit `--phase first` or `--phase warm`. For example, to compare `nosort/off` in each phase, retain separate receipts:

```sh
STEPS=tests/fixtures/lua-cpu-profile/support/pairs.py
for phase in first warm; do
  python3 -B "$STEPS" "$BASELINE_DRIVER" --fixture-root "$BASELINE_FIXTURES" \
    --cpu "$CPU" --run aa --phase "$phase" --case nosort --mode off > "$TMPDIR/aa-baseline-$phase.jsonl" &&
  python3 -B "$STEPS" "$CANDIDATE_DRIVER" --fixture-root "$CANDIDATE_FIXTURES" \
    --cpu "$CPU" --run aa --phase "$phase" --case nosort --mode off > "$TMPDIR/aa-candidate-$phase.jsonl" &&
  python3 -B "$STEPS" "$BASELINE_DRIVER" --fixture-root "$BASELINE_FIXTURES" \
    --candidate-driver "$CANDIDATE_DRIVER" --candidate-fixture-root "$CANDIDATE_FIXTURES" \
    --aa-baseline "$TMPDIR/aa-baseline-$phase.jsonl" --aa-candidate "$TMPDIR/aa-candidate-$phase.jsonl" \
    --cpu "$CPU" --run ab --phase "$phase" --case nosort --mode off > "$TMPDIR/ab-$phase.jsonl" || break
done
```

Each group pre-runs A and B, then retains all four adjacent pairs in `AB, BA, AB, BA` order. `first` uses only the first-execution process-CPU value and does not run reuse. For `warm`, each child supplies the arithmetic mean of its four `reuse-*` process-CPU values. First execution and warmup do not contribute to that mean. The runner replays the warmup and batch decision from the JIT counter deltas; any adaptive or invalid child fails the comparison without dropping or replacing a pair. The summary reports the CPU samples for A and B in pair order, B/A ratios by order, and the median and range across the four pairs. Raw child receipts retain the individual stages, wall time, peak RSS, JIT observations and exit.

A/A repeats the same artifact, mode and phase; it exits 2 if any group's maximum deviation of B/A from 1 exceeds 10%. A/B compares distinct artifacts in exactly one explicit mode and phase, and requires a separate, complete A/A receipt for each build with that same phase. Before any A/B launch, the runner verifies the CPU, cases, mode, live build identity, exact fixture bytes and zero A/A completion; it replays the raw child protocol and acquisition order and recomputes both noise bands. Older receipts are not schema 2, and old drivers lack the mandatory region fields. Rebuild the driver with the updated measurement source for every M1 combination (baseline, Compat-only, Core-only, and combined); do not fill in missing region fields. Older logs remain historical evidence for the execution they actually recorded.

`qualified_for_comparison: true` and a zero final exit mean the selected phase has valid input and samples. Assess gains, direction agreement and regressions separately against the two same-phase noise bands and the M1 criteria. Keep the JSONL and controller exit code together; a partial file is not a completed run. `--run reuse --phase warm` remains a single-artifact diagnostic with `--fixture-root`, without a noise band or qualification. A `warm-batch` in any mode does not by itself imply native execution or acceleration. The paired runner neither builds artifacts nor enables profiling.

Run the standard-library protocol tests with `python3 -B "$STEPS_DIR/test_pairs.py" -v` (where `STEPS_DIR=tests/fixtures/lua-cpu-profile/support`). They use only synthetic test drivers and do not produce measurement evidence.

### Independent diagnostics

- Run the real CLI with `--jit-dump --jit-dump-no-code`, separately with `--jit-hot-loop 100000000`. Run the comparator input separately, including under the pinned LuaJIT. For LuaJIT timing, run the same fixture, N and record order; increase whole-batch repetitions, not N, if CPU resolution is insufficient.
- Probe `perf stat -e task-clock true`. If access is denied, reuse `sampling.c` and `pc.py` from the CHJ-129 evidence. Build the former in the assigned temp directory with `cc -O2 -shared -fPIC … -o "$TMPDIR/sampling.so"`. Launch the exact ignored selector directly with `LD_PRELOAD`, `PCFILE`, `M0_CASE`, `M0_MODE`, `M0_COLD_ONLY=1`, and `M0_PROFILE_STAGE=compile` or `first`. The driver invokes the historical `sample_start`/`sample_end` hooks only around that stage. Preserve the unmodified addresses and maps; adapt the main executable's path to the symbolizer's `probe` alias in a copy if needed. Compare `count × 1 ms` to the stage CPU time; reject the distribution on a timer warning, saturation, or coverage outside 90–110%. Keep unresolved samples and don't attribute libc percentages to specific call sites without additional evidence.
