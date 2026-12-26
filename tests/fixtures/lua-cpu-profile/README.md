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

Use the executable reported for the above Cargo test as `$DRIVER`. Run A/A first, then A/B, without other builds or profiler runs in the measurement window:

```sh
STEPS=tests/fixtures/lua-cpu-profile/support/pairs.py
python3 -B "$STEPS" "$DRIVER" --cpu "$CPU" --run aa > "$TMPDIR/aa.jsonl"
# Only proceed after a zero exit; otherwise keep the receipt and use a quieter CPU/window.
python3 -B "$STEPS" "$DRIVER" --cpu "$CPU" --run ab > "$TMPDIR/ab.jsonl"
```

A/A repeats the same mode on both sides. In M0 A/B compares `off` (A) and unmodified `default` (B) with the same artifact and fixture. Each group pre-runs each side, then retains all four AB/BA pairs; ratios always use B/A, and A/A exits 2 when any group's maximum deviation from 1 exceeds 10%. Narrow a rerun with `--case` and (for A/A) `--mode`; record its CPU separately. `--run reuse` collects isolated single-lane warmup/reuse receipts. The paired runner does not build artifacts or enable profiling.

### Independent diagnostics

- Run the real CLI with `--jit-dump --jit-dump-no-code`, separately with `--jit-hot-loop 100000000`. Run the comparator input separately, including under the pinned LuaJIT. For LuaJIT timing, run the same fixture, N and record order; increase whole-batch repetitions, not N, if CPU resolution is insufficient.
- Probe `perf stat -e task-clock true`. If access is denied, reuse `sampling.c` and `pc.py` from the CHJ-129 evidence. Build the former in the assigned temp directory with `cc -O2 -shared -fPIC … -o "$TMPDIR/sampling.so"`. Launch the exact ignored selector directly with `LD_PRELOAD`, `PCFILE`, `M0_CASE`, `M0_MODE`, `M0_COLD_ONLY=1`, and `M0_PROFILE_STAGE=compile` or `first`. The driver invokes the historical `sample_start`/`sample_end` hooks only around that stage. Preserve the unmodified addresses and maps; adapt the main executable's path to the symbolizer's `probe` alias in a copy if needed. Compare `count × 1 ms` to the stage CPU time; reject the distribution on a timer warning, saturation, or coverage outside 90–110%. Keep unresolved samples and don't attribute libc percentages to specific call sites without additional evidence.
