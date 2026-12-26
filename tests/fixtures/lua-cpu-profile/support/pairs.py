#!/usr/bin/env python3
"""Collect fresh process CPU pairs, preserving acquisition order and failures."""

import argparse
from fractions import Fraction
import json
import os
from pathlib import Path
import re
import stat
import statistics
import subprocess
from typing import Any

EXPECTED = {"aggregate": 313856, "nosort": 313853, "arith": 65375500.5, "half": 148180}
MODES = ("off", "default", "observe")
PHASES = ("first", "warm")
SELECTOR = ("profile_cpu_matrix", "--exact", "--ignored", "--nocapture", "--test-threads=1")
TEST_PREFIX = "test profile_cpu_matrix ... "
TEST_OK = re.compile(r"test result: ok\. 1 passed; 0 failed; 0 ignored; 0 measured; "
                     r"[0-9]+ filtered out; finished in [0-9]+(?:\.[0-9]+)?s")
ADAPTATION_COUNTERS = ("attempts", "traces", "compile_ns", "region_compile_ns")
COUNTERS = (*ADAPTATION_COUNTERS, "native")
ORDERS = ("AB", "BA", "AB", "BA")
LIMIT = Fraction(1, 10)
SCHEMA = 2


def require(condition, message):
    if not condition:
        raise ValueError(message)


def artifact(path):
    info = path.stat()
    require(stat.S_ISREG(info.st_mode) and os.access(path, os.X_OK), f"not an executable file: {path}")
    return dict(path=str(path), dev=info.st_dev, inode=info.st_ino, size=info.st_size,
                mtime_ns=info.st_mtime_ns, ctime_ns=info.st_ctime_ns)


def fixture_bytes(root, case):
    path = root / case / "run.lua"
    require(path.resolve(strict=True) == path and path.is_file(), f"not a regular fixture: {path}")
    return path.read_bytes().hex()


def source(driver, fixture_root, cases) -> dict[str, Any]:
    return dict(driver=artifact(driver), fixture_root=str(fixture_root),
                fixtures={case: fixture_bytes(fixture_root, case) for case in cases})


def check_source(build, cases):
    driver = Path(build["driver"]["path"])
    root = Path(build["fixture_root"])
    require(artifact(driver) == build["driver"], f"artifact changed: {driver}")
    for case in cases:
        require(fixture_bytes(root, case) == build["fixtures"][case],
                f"fixture changed: {root / case / 'run.lua'}")


def unsigned(raw):
    require(re.fullmatch(r"[0-9]+", raw) is not None, f"invalid unsigned field: {raw!r}")
    return int(raw)


def stage_from_payload(payload):
    case, mode, phase, cpu, wall, rss, *fields = payload.split("\t")
    details = {}
    for field in ([] if fields == [""] else fields):
        key, sep, value = field.partition("=")
        require(sep and key and key not in details, f"invalid stage detail: {field!r}")
        details[key] = value
    cpu, wall, rss = map(unsigned, (cpu, wall, rss))
    require(min(cpu, wall, rss) > 0, "non-positive stage CPU/wall/RSS")
    return dict(case=case, mode=mode, phase=phase, cpu_ns=cpu, wall_ns=wall, peak_rss_kib=rss,
                details=details)


def check_execution(details, case, mode, previous):
    require(float(details["result"]) == EXPECTED[case], "wrong Lua result")
    before, after = details["enabled_before"], details["enabled_after"]
    threshold = unsigned(details["threshold"])
    counts = tuple(unsigned(details[key]) for key in COUNTERS)
    deltas = tuple(unsigned(details[key + "_delta"]) for key in COUNTERS)
    require(counts == tuple(a + b for a, b in zip(previous, deltas)), "inconsistent JIT counters")
    native_delta = deltas[-1]
    exits, loopbacks = (unsigned(details[key]) for key in ("exits", "loopbacks"))
    rejection = details["first_rejection"]
    if mode == "off":
        valid = (before, after, threshold) == ("false", "false", 8)
        classification = "interpreter"
    elif mode == "observe":
        valid = (before, after, threshold) == ("true", "true", 100_000_000)
        classification = "observation"
    else:
        valid = (threshold == 8 and before in ("true", "false") and after in ("true", "false")
                 and (before == "true" or after == "false")
                 and (after == "true" or rejection not in ("", "None")))
        classification = ("native" if native_delta else
                          "disabled-on-path" if after == "false" else "enabled-without-native")
    if mode != "default":
        valid = valid and not any(counts) and exits == loopbacks == 0 and rejection == "None"
    require(valid and details["class"] == classification, f"wrong JIT mode identity for {mode}")
    return counts, any(deltas[:-1])


def check_reuse(adaptation, warmup, status):
    # Reconstruct the earliest point at which two consecutive passes were quiet.
    ready = next((i for i in range(2, warmup + 1) if not any(adaptation[i - 2:i])), None)
    require(ready == (None if status == "adaptive-warmup-limit" else warmup),
            "reuse warmup disagrees with JIT counters")
    if ready is not None:
        expected = "adaptive-batch" if any(adaptation[warmup:]) else "warm-batch"
        require(status == expected, "reuse status disagrees with JIT counters")


def parse_child(row, case, mode, cold):
    require(type(row["exit"]) is int and row["exit"] == 0, f"child exit {row['exit']}")
    require(isinstance(row["stdout"], str) and isinstance(row["stderr"], str), "invalid child output type")
    lines = row["stdout"].splitlines()
    running = [line for line in lines if re.fullmatch(r"running [0-9]+ tests?", line)]
    outcomes = [line for line in lines if line.startswith("test result:")]
    tests = [i for i, line in enumerate(lines) if line.startswith(TEST_PREFIX)]
    require(running == ["running 1 test"] and len(tests) == len(outcomes) == 1
            and TEST_OK.fullmatch(outcomes[0]), "selector did not run and pass exactly one test")
    start, end = tests[0], lines.index(outcomes[0])
    require(lines.index(running[0]) < start < end, "misordered selector output")
    stage_lines = []
    warm = []
    for i, line in enumerate(lines):
        if i == start:
            line = line.removeprefix(TEST_PREFIX)
        if line.startswith("M0\t"):
            stage_lines.append((i, stage_from_payload(line[3:])))
        if line.startswith("M0-WARM\t"):
            warm.append((i, line.split("\t")[1:]))
    stages = [stage for _, stage in stage_lines]
    phases = [stage["phase"] for stage in stages]
    require(phases[:3] == ["compile", "bind", "first"], "missing or misordered cold stages")
    last = (warm or stage_lines)[-1][0]
    # With --test-threads=1 libtest prints the first stage on the selector line
    # and the test's own status on the line after its stdout.
    require(start == stage_lines[0][0] and stage_lines[-1][0] <= last < end
            and [line for line in lines[last + 1:end] if line] == ["ok"], "invalid selector output")
    if cold:
        require(len(stages) == 3 and not warm, "cold run included reuse")
    else:
        require(len(warm) == 1 and warm[0][1][:2] == [case, mode] and len(warm[0][1]) == 3
                and warm[0][1][2] in ("warm-batch", "adaptive-batch", "adaptive-warmup-limit"),
                "missing or invalid reuse status")
        rest = phases[3:]
        warmup = 0
        while warmup < len(rest) and rest[warmup] == f"warmup-{warmup + 1}":
            warmup += 1
        require(2 <= warmup <= 10 and
                (rest[warmup:] == [] and warmup == 10 if warm[0][1][2] == "adaptive-warmup-limit"
                 else rest[warmup:] == [f"reuse-{i}" for i in range(1, 5)]), "invalid reuse stages")
    for stage in stages:
        require(stage["case"] == case and stage["mode"] == ("-" if stage["phase"] == "compile" else mode),
                "wrong case or mode in stage")
    require(unsigned(stages[0]["details"]["root_slots"]) >= 0, "invalid root slots")
    if mode == "default":
        require(stages[2]["details"]["enabled_before"] == "true", "wrong JIT mode identity for default")
    previous = (0,) * len(COUNTERS)
    adaptation = []
    for stage in stages[2:]:
        previous, adapted = check_execution(stage["details"], case, mode, previous)
        adaptation.append(adapted)
    status = None if cold else warm[0][1][2]
    if not cold:
        check_reuse(adaptation[1:], warmup, status)
    return stages, status


def sample_cpu_ns(stages, status, phase):
    if phase == "first":
        return Fraction(stages[2]["cpu_ns"])
    require(status == "warm-batch", f"warm phase requires warm-batch, got {status}")
    return Fraction(sum(stage["cpu_ns"] for stage in stages[-4:]), 4)


def emit(row):
    print(json.dumps(row, ensure_ascii=False, allow_nan=False), flush=True)


def child_fields(build, cpu, case, mode, phase, side, pair, order) -> dict[str, Any]:
    env = dict(M0_CASE=case, M0_MODE=mode)
    if phase == "first":
        env["M0_COLD_ONLY"] = "1"
    return dict(kind="child", driver=build["driver"], cpu=cpu, case=case, mode=mode, phase=phase,
                side=side, pair=pair, order=order, argv=[build["driver"]["path"], *SELECTOR], env=env)


def run_child(build, cpu, case, mode, phase, side, pair=None, order=None):
    check_source(build, (case,))
    row = child_fields(build, cpu, case, mode, phase, side, pair, order)
    env = {k: v for k, v in os.environ.items() if not k.startswith("M0_")}
    env.update(row["env"])
    row.update(exit=None, stdout="", stderr="")
    try:
        child = subprocess.run(row["argv"], env=env, capture_output=True, text=True,
                               encoding="utf-8", errors="backslashreplace", timeout=900)
        row.update(exit=child.returncode, stdout=child.stdout, stderr=child.stderr)
        row["stages"], row["warm_status"] = parse_child(row, case, mode, cold=phase == "first")
    except subprocess.TimeoutExpired as error:
        row.update(timeout_seconds=error.timeout,
                   stdout=(error.stdout or b"").decode(errors="backslashreplace"),
                   stderr=(error.stderr or b"").decode(errors="backslashreplace"))
        raise ValueError("child timed out") from error
    except OSError as error:
        row["launch_error"] = str(error)
        raise
    finally:
        emit(row)
        check_source(build, (case,))
    return row


def schedule():
    for side in "AB":
        yield side, None, None
    for pair, order in enumerate(ORDERS, 1):
        for side in order:
            yield side, pair, order


def summarize(case, mode, phase, samples, aa):
    ratios = {"AB": [], "BA": []}
    absolute = {"A": [], "B": []}
    for order, (first, second) in zip(ORDERS, zip(samples[2::2], samples[3::2]), strict=True):
        a, b = (first, second) if order == "AB" else (second, first)
        absolute["A"].append(float(a))
        absolute["B"].append(float(b))
        ratios[order].append(b / a)
    values = ratios["AB"] + ratios["BA"]
    epsilon = max(abs(value - 1) for value in values) if aa else None
    return dict(kind="summary", case=case, mode=mode, phase=phase, pairs=len(ORDERS), cpu_ns=absolute,
                ratios={order: list(map(float, group)) for order, group in ratios.items()},
                median=float(statistics.median(values)), minimum=float(min(values)), maximum=float(max(values)),
                epsilon=None if epsilon is None else float(epsilon)), epsilon


def same_record(actual, expected):
    # JSON equality keeps booleans and integers distinct in receipt fields.
    return json.dumps(actual, sort_keys=True, allow_nan=False) == json.dumps(expected, sort_keys=True)


def object_fields(items):
    result = {}
    for key, value in items:
        require(key not in result, f"duplicate JSON key: {key}")
        result[key] = value
    return result


def selections(items, allowed):
    require(isinstance(items, list) and items and
            all(isinstance(item, str) and item in allowed for item in items), "invalid case or mode selection")
    return unique(items)


def run_header(run, cpu, cases, modes, phase, baseline):
    return dict(kind="run", schema=SCHEMA, run=run, affinity=[cpu], cases=cases, modes=modes,
                phase=phase, baseline=baseline)


def verify_aa(path, side_name, build, cpu, cases, mode, phase):
    try:
        with path.open(encoding="utf-8") as stream:
            rows = [json.loads(line, object_pairs_hook=object_fields) for line in stream]
        require(rows, "empty receipt")
        require(all(isinstance(row, dict) for row in rows), "receipt rows must be JSON objects")
        header = rows[0]
        require(header.get("kind") == "run" and header.get("run") == "aa"
                and same_record(header.get("schema"), SCHEMA), "expected a current A/A receipt header")
        require(same_record(header.get("affinity"), [cpu]), "CPU affinity mismatch")
        require(header.get("phase") == phase, "phase mismatch")
        aa_cases = selections(header.get("cases"), EXPECTED)
        aa_modes = selections(header.get("modes"), MODES)
        for case in cases:
            require(case in aa_cases and mode in aa_modes, f"missing {case}/{mode}")
        aa_source = source(Path(build["driver"]["path"]), Path(build["fixture_root"]), aa_cases)
        selected_source = dict(aa_source, fixtures={case: aa_source["fixtures"][case] for case in cases})
        require(same_record(build, selected_source) and
                same_record(header.get("baseline"), aa_source), "source identity mismatch")
        expected_header = run_header("aa", cpu, aa_cases, aa_modes, phase, aa_source)
        require(same_record(header, expected_header), "invalid A/A receipt header")
        positions = list(schedule())
        require(len(rows) == 2 + len(aa_cases) * len(aa_modes) * (len(positions) + 1),
                "incomplete receipt or unexpected extra records")
        require(same_record(rows[-1], dict(kind="complete", exit=0)), "invalid or rejected A/A completion")
        selected = {}
        records = iter(rows[1:-1])
        for case in aa_cases:
            for aa_mode in aa_modes:
                samples = []
                for side, pair, order in positions:
                    row = next(records)
                    expected = child_fields(aa_source, cpu, case, aa_mode, phase, side, pair, order)
                    require(same_record({key: row.get(key) for key in expected}, expected),
                            f"child schedule or identity mismatch for {case}/{aa_mode}")
                    stages, status = parse_child(row, case, aa_mode, cold=phase == "first")
                    require(same_record(row, dict(expected, exit=0, stdout=row["stdout"],
                                                  stderr=row["stderr"], stages=stages, warm_status=status)),
                            "invalid child stage record")
                    samples.append(sample_cpu_ns(stages, status, phase))
                summary, epsilon = summarize(case, aa_mode, phase, samples, aa=True)
                require(epsilon is not None and epsilon <= LIMIT, f"A/A noise exceeds 10% for {case}/{aa_mode}")
                require(same_record(next(records), summary), f"invalid summary for {case}/{aa_mode}")
                if case in cases and aa_mode == mode:
                    selected[case] = summary["epsilon"]
        check_source(aa_source, aa_cases)
        return dict(path=str(path), phase=phase, epsilon=selected)
    except (KeyError, ValueError, TypeError, OSError, OverflowError, RecursionError) as error:
        raise ValueError(f"A/A {side_name}: {error}") from error


def pairs(builds, cpu, case, mode, phase):
    for build in builds.values():
        check_source(build, (case,))
    try:
        samples = []
        for side, pair, order in schedule():
            row = run_child(builds[side], cpu, case, mode, phase, side, pair, order)
            samples.append(sample_cpu_ns(row["stages"], row["warm_status"], phase))
        return samples
    finally:
        for build in builds.values():
            check_source(build, (case,))


def unique(items):
    require(len(items) == len(set(items)), "duplicate case or mode")
    return items


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("driver", type=Path)
    parser.add_argument("--fixture-root", required=True, type=Path)
    parser.add_argument("--cpu", required=True, type=int)
    parser.add_argument("--run", required=True, choices=("aa", "ab", "reuse"))
    parser.add_argument("--phase", required=True, choices=PHASES)
    parser.add_argument("--case", action="append", choices=EXPECTED)
    parser.add_argument("--mode", action="append", choices=MODES)
    parser.add_argument("--candidate-driver", type=Path)
    parser.add_argument("--candidate-fixture-root", type=Path)
    parser.add_argument("--aa-baseline", type=Path)
    parser.add_argument("--aa-candidate", type=Path)
    args = parser.parse_args()
    try:
        require(args.cpu in os.sched_getaffinity(0), "CPU outside current affinity")
        require(not (os.environ.get("LD_PRELOAD") or os.environ.get("LD_AUDIT")),
                "timing process must not use loader instrumentation")
        require(args.run != "reuse" or args.phase == "warm", "reuse requires --phase warm")
        cases = unique(args.case or list(EXPECTED))
        if args.run == "ab":
            require(all((args.candidate_driver, args.candidate_fixture_root, args.aa_baseline, args.aa_candidate)),
                    "AB requires --candidate-driver, --candidate-fixture-root, --aa-baseline and --aa-candidate")
            require(args.mode and len(args.mode) == 1, "AB requires exactly one --mode")
        else:
            require(not any((args.candidate_driver, args.candidate_fixture_root, args.aa_baseline, args.aa_candidate)),
                    "candidate and A/A receipt options are only valid with --run ab")
        modes = unique(args.mode or list(MODES))
        baseline = source(args.driver.resolve(strict=True), args.fixture_root.resolve(strict=True), cases)
        builds = {"A": baseline, "B": baseline}
        aa_a, aa_b = {}, {}
        header = run_header(args.run, args.cpu, cases, modes, args.phase, baseline)
        if args.run == "ab":
            candidate = source(args.candidate_driver.resolve(strict=True),
                               args.candidate_fixture_root.resolve(strict=True), cases)
            a, b = baseline["driver"], candidate["driver"]
            require(a["path"] != b["path"] and (a["dev"], a["inode"]) != (b["dev"], b["inode"]),
                    "AB requires distinct driver artifacts")
            for case in cases:
                require(baseline["fixtures"][case] == candidate["fixtures"][case], f"fixture bytes differ for {case}")
            aa_a = verify_aa(args.aa_baseline.absolute(), "baseline", baseline, args.cpu, cases, modes[0], args.phase)
            aa_b = verify_aa(args.aa_candidate.absolute(), "candidate", candidate, args.cpu, cases, modes[0], args.phase)
            builds["B"] = candidate
            header.update(candidate=candidate, aa_baseline=aa_a, aa_candidate=aa_b)
        elif args.run == "reuse":
            header.update(qualified_for_comparison=False)
        for build in builds.values():
            check_source(build, cases)
        os.sched_setaffinity(0, {args.cpu})
        require(os.sched_getaffinity(0) == {args.cpu}, "could not bind requested CPU")
        emit(header)
        qualified = True
        for case in cases:
            for mode in modes:
                if args.run == "reuse":
                    run_child(baseline, args.cpu, case, mode, args.phase, "A")
                    continue
                samples = pairs(builds, args.cpu, case, mode, args.phase)
                summary, epsilon = summarize(case, mode, args.phase, samples, aa=args.run == "aa")
                if epsilon is not None:
                    qualified &= epsilon <= LIMIT
                else:
                    summary.update(qualified_for_comparison=True, aa_baseline_epsilon=aa_a["epsilon"][case],
                                   aa_candidate_epsilon=aa_b["epsilon"][case])
                emit(summary)
        for build in builds.values():
            check_source(build, cases)
        rc = 0 if qualified else 2
        emit(dict(kind="complete", exit=rc))
        return rc
    except (KeyError, ValueError, OSError, OverflowError) as error:
        parser.exit(1, f"pairs.py: {error}\n")


if __name__ == "__main__":
    raise SystemExit(main())
