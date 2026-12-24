#!/usr/bin/env python3
"""Tests for time-balanced service-gate group packing and summary reporting (CL-822)."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from affected import SERVICE_GATES
import service_gates_plan as plan

SCRIPTS = Path(__file__).resolve().parent
LOCAL = (SCRIPTS / "service-gates.sh").read_text()
REMOTE = (SCRIPTS / "service-gates-remote.sh").read_text()


class GatePlanSyncTests(unittest.TestCase):
    def test_every_registered_gate_has_a_measured_estimate(self):
        missing = sorted(set(SERVICE_GATES) - set(plan.GATE_ESTIMATES_SECONDS))
        self.assertEqual(missing, [], "add measured estimates in service_gates_plan.py")
        for gate, seconds in plan.GATE_ESTIMATES_SECONDS.items():
            self.assertGreater(seconds, 0, gate)
            self.assertLess(seconds, plan.GROUP_LIMIT_SECONDS, gate)

    def test_durable_pg_set_matches_remote_runner(self):
        config = REMOTE.split("\nconfigure_gates() {", 1)[1].split("\n}\n", 1)[0] + "\n}\n"
        script = (
            "configure_gates() {" + config + '\nfor g; do configure_gates "$g"; '
            'echo "$g=$has_durable_pg"; done\n'
        )
        result = subprocess.run(
            ["bash", "-euc", script, "--", *sorted(SERVICE_GATES)],
            capture_output=True, text=True, timeout=20,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        remote_durable = {
            line.split("=", 1)[0] for line in result.stdout.splitlines() if line.endswith("=true")
        }
        self.assertEqual(plan.DURABLE_PG_GATES, frozenset(remote_durable))


REPORT_WORKER = r'''
set -euo pipefail
root=$1 run_id=$2 shared=$3 role=$4
shift 4
selected=()
while [[ $1 != -- ]]; do selected+=("$1"); shift; done
mkdir -p "$shared/group-reports"
python3 -B - "$shared/group-reports/$run_id.json" "$run_id" "$role" "${selected[@]}" <<'PY'
import json, sys
from pathlib import Path
dest, run_id, role, *gates = sys.argv[1:]
Path(dest).write_text(json.dumps({
    "run": run_id, "role": role, "slot": 1, "status": 0,
    "elapsed_s": 12, "test_elapsed_s": 10, "limit_s": 1050,
    "pg_data": "/mnt/pool/scratch/checklist-tests/gates/runs/" + run_id + "/pgdata",
    "pg_storage": "hdd-bulk", "pg_durability": "off", "gates": gates,
    "gate_timings": [{"gate": g, "status": "ok", "elapsed_s": 10} for g in gates],
}))
PY
printf 'ran %s: %s\n' "$role" "${selected[*]}"
'''


class GatePackingTests(unittest.TestCase):
    def test_full_default_run_fits_every_group_inside_limit_and_isolates_durability(self):
        all_gates = sorted(SERVICE_GATES)
        groups = plan.pack_groups(all_gates, slots=3)
        flattened = [gate for group in groups for gate in group]
        self.assertCountEqual(flattened, all_gates)
        self.assertGreater(len(groups), 3)
        self.assertEqual(set(groups[0]), set(plan.BUILD_LANE_GATES))
        for group in groups:
            est = plan.group_estimate(group)
            self.assertLess(est, plan.GROUP_LIMIT_SECONDS, group)
            if len(group) > 1:
                self.assertLessEqual(est, plan.DEFAULT_GROUP_TARGET_SECONDS, group)
            durable = set(group) & plan.DURABLE_PG_GATES
            if durable:
                self.assertEqual(set(group), durable, f"mixed durable and fast gates: {group}")
        for giant in ("reference_layout", "move_import", "browser_reader_m2"):
            owner = [group for group in groups if giant in group]
            self.assertEqual(owner, [[giant]], f"{giant} should run in its own group")
        durable_indices = [i for i, group in enumerate(groups) if set(group) & plan.DURABLE_PG_GATES]
        self.assertEqual(len(durable_indices), 2)
        self.assertGreaterEqual(durable_indices[1] - durable_indices[0], 3, groups)

    def test_object_lifecycle_and_store_admission_are_portable(self):
        self.assertNotIn("object_lifecycle", plan.BUILD_LANE_GATES)
        self.assertNotIn("store_admission", plan.BUILD_LANE_GATES)
        groups = plan.pack_groups(["s3_backend", "object_lifecycle", "store_admission"], slots=3)
        self.assertEqual(groups[0], ["s3_backend"])
        self.assertEqual(len(groups), 3)
        self.assertCountEqual([group[0] for group in groups[1:]], ["object_lifecycle", "store_admission"])

    def test_single_slot_still_splits_over_budget_runs_into_bounded_groups(self):
        groups = plan.pack_groups(sorted(SERVICE_GATES), slots=1)
        self.assertGreater(len(groups), 5)
        for group in groups:
            self.assertLess(plan.group_estimate(group), plan.GROUP_LIMIT_SECONDS)
        self.assertEqual(plan.wave_count(sorted(SERVICE_GATES), slots=1), len(groups))

    def test_small_fast_run_expands_across_parallel_slots(self):
        groups = plan.pack_groups(["identity", "owner_slice", "native_t3"], slots=3)
        self.assertEqual(len(groups), 3)
        self.assertCountEqual([group[0] for group in groups], ["identity", "owner_slice", "native_t3"])

    def test_multi_wave_worker_pool_runs_all_groups_and_prints_summary(self):
        dispatcher = LOCAL[LOCAL.index("\ngate_groups() {"):LOCAL.index('\nif [[ ${1:-} == --help')]
        dispatcher = dispatcher.replace('[[ ! -f $ready ]]', 'false')
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            (root / "runs/fixture").mkdir(parents=True)
            env = dict(
                os.environ,
                CHECKLIST_SERVICE_GATE_SLOTS="2",
                CHECKLIST_GATE_PLANNER=(SCRIPTS / "service_gates_plan.py").read_text(),
            )
            gates = ["s3_backend", "reference_layout", "move_import", "browser_reader_m2", "activity"]
            result = subprocess.run(
                ["bash", "-c", "sleep() { :; }\n" + dispatcher + '\nrun_gate_groups "$@"',
                 "--", str(root), "fixture", REPORT_WORKER, *gates],
                capture_output=True, text=True, timeout=20, env=env,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            for gate in gates:
                self.assertIn(gate, result.stdout)
            self.assertIn("Service gate timing summary (5 group(s), limit 1050s):", result.stdout)
            self.assertIn("storage=hdd-bulk durability=off", result.stdout)
            self.assertIn("all 5 group(s) within 1050s", result.stdout)
            self.assertTrue((root / ".Trash/fixture/group-reports").is_dir())

    def test_missing_planner_fails_loudly_without_falling_back_to_single(self):
        dispatcher = LOCAL[LOCAL.index("\ngate_groups() {"):LOCAL.index('\nif [[ ${1:-} == --help')]
        with tempfile.TemporaryDirectory() as empty_cwd:
            env = {k: v for k, v in os.environ.items() if k != "CHECKLIST_GATE_PLANNER"}
            result = subprocess.run(
                ["bash", "-c", dispatcher + '\nrun_gate_groups "$@"',
                 "--", "/nonexistent", "fixture", "echo should-not-run", "activity", "projects"],
                cwd=empty_cwd, capture_output=True, text=True, timeout=15, env=env,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("Missing service_gates_plan.py helper.", result.stderr)
            self.assertEqual(result.stdout, "")


class SummaryFormatTests(unittest.TestCase):
    def test_summary_flags_over_limit_group_and_sorts_s5_last(self):
        reports = [
            {
                "run": "r-s5", "role": "test", "slot": 1, "status": 0,
                "elapsed_s": 50, "test_elapsed_s": 40, "limit_s": 1050,
                "pg_data": "/hdd/s5/pgdata", "pg_storage": "hdd-bulk", "pg_durability": "default",
                "gates": ["scenarios"], "gate_timings": [{"gate": "scenarios", "status": "ok", "elapsed_s": 39}],
            },
            {
                "run": "r-2", "role": "test", "slot": 2, "status": 124,
                "elapsed_s": 1070, "test_elapsed_s": 1055, "limit_s": 1050,
                "pg_data": "/ssd/2/pgdata", "pg_storage": "ssd-scratch", "pg_durability": "off",
                "gates": ["reference_layout"],
                "gate_timings": [{"gate": "reference_layout", "status": "failed", "elapsed_s": 1055}],
            },
            {
                "run": "r-1", "role": "build", "slot": 1, "status": 0,
                "elapsed_s": 120, "test_elapsed_s": 90, "limit_s": 1050,
                "pg_data": "none", "pg_storage": "none", "pg_durability": "none",
                "gates": ["server_base"],
                "gate_timings": [{"gate": "server_base", "status": "ok", "elapsed_s": 88}],
            },
        ]
        summary = plan.format_summary(reports)
        self.assertLess(summary.index("group r-1 "), summary.index("group r-2 "))
        self.assertLess(summary.index("group r-2 "), summary.index("group r-s5 "))
        self.assertIn("test=1055s/1050s OVER-LIMIT", summary)
        self.assertIn("pg: data=/hdd/s5/pgdata storage=hdd-bulk durability=default", summary)
        self.assertIn("limit check: FAILED (r-2 (1055s/1050s))", summary)


if __name__ == "__main__":
    unittest.main()
