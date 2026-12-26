#!/usr/bin/env python3
"""Collect fresh process CPU pairs, preserving acquisition order and failures."""

import argparse
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
EXPECTED = {"aggregate": 313856, "nosort": 313853, "arith": 65375500.5, "half": 148180}
MODES = ("off", "default", "observe")


def run_child(args, case, mode, label):
    env = {k: v for k, v in os.environ.items() if not k.startswith("M0_")}
    cmd = [str(args.driver), "profile_cpu_matrix", "--exact", "--ignored", "--nocapture", "--test-threads=1"]
    env.update(M0_CASE=case, M0_MODE=mode)
    if args.run != "reuse":
        env["M0_COLD_ONLY"] = "1"
    try:
        child = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=900)
    except subprocess.TimeoutExpired as error:
        emit(dict(label=label, case=case, mode=mode, argv=cmd, cpu=args.cpu,
                  timeout_seconds=error.timeout, stdout=error.stdout.decode(errors="replace") if error.stdout else "",
                  stderr=error.stderr.decode(errors="replace") if error.stderr else ""))
        raise
    row = dict(label=label, case=case, mode=mode, argv=cmd,
               env={k: v for k, v in env.items() if k.startswith("M0_")},
               cpu=args.cpu, exit=child.returncode, stdout=child.stdout, stderr=child.stderr)
    stages = []
    try:
        for line in child.stdout.splitlines():
            prefix, marker, payload = line.partition("M0\t")
            if marker and prefix in ("", "test profile_cpu_matrix ... "):
                task, lane, phase, cpu, wall, rss, *fields = payload.split("\t")
                stages.append(dict(case=task, mode=lane, phase=phase, cpu_ns=int(cpu),
                                   wall_ns=int(wall), peak_rss_kib=int(rss),
                                   details=dict(item.split("=", 1) for item in fields if item)))
    finally:
        row["stages"] = stages
        emit(row)
    if child.returncode != 0 or "test result: ok. 1 passed; 0 failed" not in child.stdout:
        raise RuntimeError(f"failed {case}/{mode}/{label}; see raw record")
    if [stage["phase"] for stage in stages[:3]] != ["compile", "bind", "first"]:
        raise RuntimeError(f"missing or misordered stages for {case}/{mode}/{label}")
    if args.run != "reuse" and len(stages) != 3:
        raise RuntimeError("paired timing included reuse")
    if any(stage["case"] != case or stage["mode"] != ("-" if stage["phase"] == "compile" else mode)
           or stage["cpu_ns"] <= 0 or stage["wall_ns"] <= 0 or stage["peak_rss_kib"] <= 0
           for stage in stages):
        raise RuntimeError(f"invalid stage data for {case}/{mode}/{label}")
    if any(float(stage["details"]["result"]) != EXPECTED[case] for stage in stages[2:]):
        raise RuntimeError(f"wrong results for {case}/{mode}/{label}")
    return stages[2]["cpu_ns"]


def emit(row):
    print(json.dumps(row, ensure_ascii=False), flush=True)


def pairs(args, case, a, b):
    for side, mode in (("A", a), ("B", b)):
        run_child(args, case, mode, f"prerun-{side}")
    ratios = {"AB": [], "BA": []}
    for index in range(1, 5):
        order = "AB" if index % 2 else "BA"
        ns = {side: run_child(args, case, a if side == "A" else b,
                              f"{a}-{b}/{index}/{order}/{side}") for side in order}
        ratios[order].append(ns["B"] / ns["A"])
    all_ratios = ratios["AB"] + ratios["BA"]
    epsilon = max(abs(v - 1) for v in all_ratios) if a == b else None
    emit(dict(case=case, a=a, b=b, pairs=4, ratios=ratios, median=statistics.median(all_ratios),
              minimum=min(all_ratios), maximum=max(all_ratios), epsilon=epsilon))
    return epsilon


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("driver", type=lambda p: Path(p).resolve())
    parser.add_argument("--cpu", required=True, type=int)
    parser.add_argument("--run", required=True, choices=("aa", "ab", "reuse"))
    parser.add_argument("--case", action="append", choices=EXPECTED)
    parser.add_argument("--mode", action="append", choices=MODES)
    args = parser.parse_args()
    if args.cpu not in os.sched_getaffinity(0):
        parser.error("CPU outside current affinity")
    if args.run == "ab" and args.mode:
        parser.error("AB compares off/default; do not set --mode")
    if os.environ.get("LD_PRELOAD") or os.environ.get("LD_AUDIT"):
        parser.error("timing process must not use loader instrumentation")
    os.sched_setaffinity(0, {args.cpu})
    emit(dict(run=args.run, affinity=sorted(os.sched_getaffinity(0)), driver=str(args.driver),
              fixture_root=str(ROOT), argv=sys.argv))
    qualified = True
    for case in (args.case or EXPECTED):
        if args.run == "ab":
            pairs(args, case, "off", "default")
        else:
            for mode in (args.mode or MODES):
                if args.run == "reuse":
                    run_child(args, case, mode, "reuse")
                else:
                    epsilon = pairs(args, case, mode, mode)
                    qualified &= epsilon is not None and epsilon <= 0.10
    return 0 if qualified else 2


if __name__ == "__main__":
    raise SystemExit(main())
