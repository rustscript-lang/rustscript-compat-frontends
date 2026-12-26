"""Test-only synthetic drivers and receipts; never use these for measurements."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("pairs.py")
DRIVER = '''#!{python}
import json
import os
from pathlib import Path
import sys

path = Path(sys.argv[0])
log = Path(os.environ["TEST_LAUNCH_LOG"])
count = sum(json.loads(line)[0] == str(path) for line in log.read_text().splitlines())
with log.open("a") as out:
    print(json.dumps([str(path), os.environ["M0_CASE"], os.environ["M0_MODE"]]), file=out)
assert sys.argv[1:] == ["profile_cpu_matrix", "--exact", "--ignored", "--nocapture", "--test-threads=1"]
assert "M0_PROFILE_STAGE" not in os.environ
case = os.environ["M0_CASE"]
mode = os.environ["M0_MODE"]
fault = os.environ.get("TEST_FAULT")
base = {cpu}
ns = base + (int(os.environ.get("TEST_DELTA", "0")) if count == 3 else 0)
prefix = f"M0\\t{{case}}\\t"
print("running 0 tests" if fault == "zero" else "running 1 test")
print("test profile_cpu_matrix ... " + prefix + "-\\tcompile\\t10\\t20\\t30\\troot_slots=8")
print(prefix + mode + "\\tbind\\t10\\t20\\t30\\t")
inactive = mode == "off" and fault != "jit"
flag = "false" if inactive else "true"
threshold = 100000000 if mode == "observe" or fault == "jit" else 8
kind = "interpreter" if inactive else ("observation" if threshold == 100000000 else "enabled-without-native")
result = 0 if fault == "result" else {{"nosort": 313853, "aggregate": 313856}}[case]
details = [f"result={{result}}", f"class={{kind}}", f"enabled_before={{flag}}", f"enabled_after={{flag}}", f"threshold={{threshold}}"]
keys = "attempts traces compile_ns native attempts_delta traces_delta compile_ns_delta native_delta exits loopbacks".split()
details.extend(key + "=0" for key in keys)
details.append("first_rejection=None")
print(prefix + f"{{mode}}\\tfirst\\t{{ns}}\\t20\\t30\\t" + "\\t".join(details))
print("ok\\n\\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out; finished in 0.01s")
if fault == "identity":
    path.touch()
sys.exit(7 if fault == "exit" else 0)
'''


class TestPairs(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.driver = self.make_driver("baseline", 100)
        self.fixtures = self.make_fixtures("baseline-fixtures")
        self.log = self.root / "launches.jsonl"
        self.log.touch()
        self.cpu = min(os.sched_getaffinity(0))

    def make_driver(self, name, cpu):
        path = self.root / name
        path.write_text(DRIVER.format(python=sys.executable, cpu=cpu))
        path.chmod(0o755)
        return path

    def make_fixtures(self, name):
        root = self.root / name
        for case in ("nosort", "aggregate"):
            fixture = root / case / "run.lua"
            fixture.parent.mkdir(parents=True)
            fixture.write_bytes(b"return 313853\n")
        return root

    def invoke(self, run="aa", driver=None, fixtures=None, mode="off", extra=(), **env_vars):
        env = dict(os.environ, TEST_LAUNCH_LOG=str(self.log), M0_PROFILE_STAGE="first", **env_vars)
        return subprocess.run(
            [sys.executable, "-B", str(SCRIPT), str(driver or self.driver),
             "--fixture-root", str(fixtures or self.fixtures), "--cpu", str(self.cpu),
             "--run", run, "--case", "nosort", "--mode", mode, *extra],
            env=env, capture_output=True, text=True, timeout=10,
        )

    def rows(self, result):
        return [json.loads(line) for line in result.stdout.splitlines()]

    def test_aa_noise_boundary_is_inclusive(self):
        result = self.invoke(TEST_DELTA="10")
        self.assertEqual(result.returncode, 0, result.stderr)
        header, *children, summary, complete = self.rows(result)
        self.assertEqual(header["affinity"], [self.cpu])
        self.assertEqual(len(children), 10)
        self.assertEqual([row["side"] for row in children], list("ABABBAABBA"))
        self.assertTrue(all(row["driver"]["path"] == str(self.driver) for row in children))
        self.assertAlmostEqual(summary["epsilon"], 0.10)
        self.assertEqual(complete, {"kind": "complete", "exit": 0})

    def test_aa_excess_noise_exits_two(self):
        result = self.invoke(TEST_DELTA="11")
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertEqual(self.rows(result)[-1], {"kind": "complete", "exit": 2})

    def test_failed_child_preserves_raw_receipt(self):
        for fault, diagnostic in (("zero", "selector"), ("exit", "exit 7"),
                                  ("result", "result"), ("jit", "JIT mode identity"),
                                  ("identity", "artifact changed")):
            with self.subTest(fault=fault):
                result = self.invoke(TEST_FAULT=fault)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn(diagnostic, result.stderr)
                header, child = self.rows(result)
                self.assertEqual(child["exit"], 7 if fault == "exit" else 0)
                self.assertIn("test result:", child["stdout"])
                self.assertEqual(child["side"], "A")

    def prepare_ab(self):
        candidate = self.make_driver("candidate", 75)
        fixtures = self.make_fixtures("candidate-fixtures")
        receipts = [self.root / name for name in ("aa-baseline", "aa-candidate")]
        for receipt, driver, root in zip(receipts, (self.driver, candidate), (self.fixtures, fixtures)):
            aa = self.invoke(driver=driver, fixtures=root)
            self.assertEqual(aa.returncode, 0, aa.stderr)
            receipt.write_text(aa.stdout)
        self.log.write_text("")
        return candidate, fixtures, *receipts

    def ab(self, candidate, fixtures, aa_a, aa_b, extra=()):
        return self.invoke(run="ab", extra=("--candidate-driver", str(candidate),
                                           "--candidate-fixture-root", str(fixtures),
                                           "--aa-baseline", str(aa_a), "--aa-candidate", str(aa_b), *extra))

    def assert_refused(self, result, diagnostic):
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(diagnostic, result.stderr)
        self.assertEqual(result.stdout, "")
        self.assertEqual(self.log.read_text(), "")

    def test_ab_changes_only_the_build_and_pairs_in_acquisition_order(self):
        candidate, fixtures, aa_a, aa_b = self.prepare_ab()
        result = self.ab(candidate, fixtures, aa_a, aa_b)
        self.assertEqual(result.returncode, 0, result.stderr)
        header, *children, summary, complete = self.rows(result)
        self.assertEqual(header["baseline"]["fixture_root"], str(self.fixtures))
        self.assertEqual(header["candidate"]["fixture_root"], str(fixtures))
        self.assertEqual([row["pair"] for row in children], [None, None, 1, 1, 2, 2, 3, 3, 4, 4])
        expected_launches = [[str(self.driver if side == "A" else candidate), "nosort", "off"]
                             for side in "ABABBAABBA"]
        self.assertEqual([json.loads(line) for line in self.log.read_text().splitlines()], expected_launches)
        self.assertEqual(summary["ratios"], {"AB": [0.75, 0.75], "BA": [0.75, 0.75]})
        self.assertTrue(summary["qualified_for_comparison"])
        self.assertEqual(complete["exit"], 0)

    def test_ab_requires_two_receipts_one_mode_and_distinct_artifacts(self):
        candidate, fixtures, aa_a, aa_b = self.prepare_ab()
        self.assert_refused(self.invoke(run="ab"), "requires --candidate-driver")
        self.assert_refused(self.invoke(extra=("--candidate-driver", str(candidate))), "only valid with --run ab")
        self.assert_refused(self.ab(candidate, fixtures, aa_a, aa_b, ("--mode", "observe")), "exactly one --mode")
        self.assert_refused(self.ab(candidate, fixtures, aa_a, self.root / "missing"), "A/A candidate")
        self.assert_refused(self.ab(self.driver, fixtures, aa_a, aa_b), "distinct driver artifacts")
        alias = self.root / "hardlink"
        alias.hardlink_to(self.driver)
        self.assert_refused(self.ab(alias, fixtures, aa_a, aa_b), "distinct driver artifacts")

    def test_ab_checks_live_artifact_and_fixture_identity_on_both_sides(self):
        candidate, fixtures, aa_a, aa_b = self.prepare_ab()
        self.assert_refused(self.ab(candidate, fixtures, aa_b, aa_a), "A/A baseline: source identity")
        entry = fixtures / "nosort" / "run.lua"
        entry.write_bytes(b"return 313853 -- same result, different bytes\n")
        self.assert_refused(self.ab(candidate, fixtures, aa_a, aa_b), "fixture bytes differ")
        (self.fixtures / "nosort" / "run.lua").write_bytes(entry.read_bytes())
        self.assert_refused(self.ab(candidate, fixtures, aa_a, aa_b), "A/A baseline: source identity")
        entry.write_bytes(b"return 313853\n")
        (self.fixtures / "nosort" / "run.lua").write_bytes(entry.read_bytes())
        candidate.touch()
        self.assert_refused(self.ab(candidate, fixtures, aa_a, aa_b), "A/A candidate: source identity")

    def test_ab_reconstructs_candidate_aa_from_raw_children(self):
        candidate, fixtures, aa_a, aa_b = self.prepare_ab()
        good = aa_b.read_text()
        for fault, diagnostic in (("empty", "empty receipt"), ("truncated", "incomplete"),
                                  ("partial_group", "incomplete"), ("duplicate", "schedule"),
                                  ("wrong_cpu", "CPU affinity"), ("wrong_mode", "missing nosort/off"),
                                  ("wrong_case", "missing nosort/off"), ("zero", "selector"),
                                  ("exit", "child exit 7"), ("result", "wrong Lua result"),
                                  ("jit", "JIT mode identity"), ("parsed", "stage record"),
                                  ("forged", "A/A noise exceeds"), ("rejected", "completion")):
            with self.subTest(fault=fault):
                rows = [json.loads(line) for line in good.splitlines()]
                if fault == "empty":
                    rows.clear()
                elif fault == "truncated":
                    rows.pop()
                elif fault == "partial_group":
                    del rows[5]
                elif fault == "duplicate":
                    rows[5] = rows[4]
                elif fault == "wrong_cpu":
                    rows[0]["affinity"] = [self.cpu + 1]
                elif fault == "wrong_mode":
                    rows[0]["modes"] = ["observe"]
                elif fault == "wrong_case":
                    rows[0]["cases"] = ["aggregate"]
                elif fault == "zero":
                    rows[1]["stdout"] = rows[1]["stdout"].replace("running 1 test", "running 0 tests")
                elif fault == "exit":
                    rows[1]["exit"] = 7
                elif fault == "result":
                    rows[1]["stdout"] = rows[1]["stdout"].replace("result=313853", "result=0")
                elif fault == "jit":
                    rows[1]["stdout"] = rows[1]["stdout"].replace("enabled_before=false", "enabled_before=true")
                elif fault == "parsed":
                    rows[1]["stages"][2]["cpu_ns"] = 76
                elif fault == "forged":
                    rows[4]["stdout"] = rows[4]["stdout"].replace("first\t75\t", "first\t95\t")
                    rows[4]["stages"][2]["cpu_ns"] = 95
                elif fault == "rejected":
                    rows[-1]["exit"] = 2
                aa_b.write_text("".join(json.dumps(row) + "\n" for row in rows))
                result = self.ab(candidate, fixtures, aa_a, aa_b)
                self.assertIn("A/A candidate:", result.stderr)
                self.assert_refused(result, diagnostic)


if __name__ == "__main__":
    unittest.main()
