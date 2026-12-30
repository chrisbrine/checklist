#!/usr/bin/env python3
"""Time-balanced service-gate group packing and timing summary (CL-822).

  service_gates_plan.py pack --slots N [--target SECONDS] -- GATE...
      Print one space-separated gate group per line. Keeps Cargo-invoking gates
      on group 0 (the writable build lane), separates durable-PG gates from
      fast-PG gates, and packs each partition by measured runtime inside the
      1,050 s group limit.
  service_gates_plan.py waves --slots N [--target SECONDS] -- GATE...
      Print the number of parallel waves needed across N slots.
  service_gates_plan.py summarize REPORT_DIR
      Read per-group JSON timing reports and print group, gate and PostgreSQL
      storage details.
"""

import argparse
import json
import math
from pathlib import Path
import re
import sys

GROUP_LIMIT_SECONDS = 1050
DEFAULT_GROUP_TARGET_SECONDS = 500
DEFAULT_UNKNOWN_SECONDS = 90

# CL-1017: every gate (including media_intake, s3_backend, integrations_pg,
# object_lifecycle, and store_admission) uses prebuilt executables and is
# portable across read-only test slots.
BUILD_LANE_GATES = frozenset()

# Must match has_durable_pg=true in service-gates-remote.sh. Keeping durable-PG
# gates in separate groups avoids forcing fsync=on across fast-PG gates.
DURABLE_PG_GATES = frozenset({"backup_records"})

# Conservative calibrated gate runtimes in seconds (~1.3x headroom over
# quiet-window Nalgrove Dec 2026 measurements) inside the 1,050 s group limit.
GATE_ESTIMATES_SECONDS = {
    "activity": 230,
    "authority": 50,
    "backup_capture": 45,
    "backup_records": 85,
    "browser_media_review": 55,
    "browser_owner_writes": 10,
    "browser_reader": 25,
    "browser_reader_m2": 20,
    "browser_reader_m3": 10,
    "browser_requests": 80,
    "browser_ticket_records": 15,
    "browser_tickets": 10,
    "browser_workspace_overview": 5,
    "browser_workspace_people": 10,
    "catalog": 85,
    "catalog_scoped": 135,
    "cl1006_batch_and_keyset": 20,
    "client_protocol": 125,
    "communication": 75,
    "container_folder": 20,
    "identity": 50,
    "incremental_backups": 85,
    "integrations_pg": 35,
    "job_wakeups": 95,
    "large_board": 30,
    "mcp_recovery_roles": 20,
    "media_authoring": 45,
    "media_decisions": 30,
    "media_decisions_terminal": 55,
    "media_intake": 115,
    "native_capture": 30,
    "native_cli": 70,
    "native_container": 30,
    "native_desktop": 45,
    "native_handoff": 40,
    "native_t3": 10,
    "object_lifecycle": 10,
    "object_retention": 115,
    "owner_agents": 25,
    "owner_inbox": 10,
    "owner_slice": 25,
    "parity_communication": 40,
    "parity_media": 50,
    "parity_projects": 25,
    "parity_storage": 130,
    "parity_storage_access": 10,
    "parity_streams": 50,
    "parity_workflow": 45,
    "pass31": 25,
    "pass32_33": 20,
    "pass34": 35,
    "pass35": 35,
    "pass36_delivery_resume": 35,
    "pass36_skill_catalog": 20,
    "pass36_triage_handoff": 20,
    "pass39_reads_bounds": 30,
    "pass39_related_impact": 30,
    "pass39_startup_feeds": 15,
    "pass40_context_recovery": 15,
    "pass43_cl888": 35,
    "project_transfer": 35,
    "projects": 105,
    "reference_layout": 70,
    "retention_job_scope": 20,
    "retention_records": 45,
    "review": 120,
    "s3_backend": 35,
    "scenarios": 135,
    "server_base": 40,
    "sql_plans": 40,
    "store_admission": 75,
    "ticket_context_parity": 25,
    "triages": 95,
    "upload_reconcile": 55,
    "workflow_effort_compare": 50,
    "workload_budgets": 35,
    "workspace_routes": 5,
}


def gate_estimate(gate):
    return GATE_ESTIMATES_SECONDS.get(gate, DEFAULT_UNKNOWN_SECONDS)


def group_estimate(gates):
    return sum(gate_estimate(gate) for gate in gates)


def pack_partition(gates, target_seconds):
    """Longest-processing-time first packing into bins up to target_seconds."""
    bins = []
    for gate in sorted(gates, key=lambda name: (-gate_estimate(name), name)):
        est = gate_estimate(gate)
        fitting = [
            (total, index) for index, (total, _members) in enumerate(bins)
            if total + est <= target_seconds
        ]
        if fitting:
            _, best = min(fitting)
            total, members = bins[best]
            bins[best] = (total + est, [*members, gate])
        else:
            bins.append((est, [gate]))
    return [members for _total, members in bins]


def split_two(members):
    """Split a multi-gate bin into two balanced bins using LPT."""
    left, right = [], []
    left_total = right_total = 0
    for gate in sorted(members, key=lambda name: (-gate_estimate(name), name)):
        est = gate_estimate(gate)
        if left_total <= right_total:
            left.append(gate)
            left_total += est
        else:
            right.append(gate)
            right_total += est
    return left, right


def expand_for_slots(portable_bins, desired_portable):
    """Split the heaviest multi-gate bins until parallel slots are utilized."""
    bins = list(portable_bins)
    while len(bins) < desired_portable:
        splittable = [
            (group_estimate(members), len(members), index)
            for index, members in enumerate(bins) if len(members) > 1
        ]
        if not splittable:
            break
        _, _, widest = max(splittable)
        left, right = split_two(bins.pop(widest))
        bins.extend((left, right))
    return bins


def pack_groups(gates, slots=3, target_seconds=DEFAULT_GROUP_TARGET_SECONDS):
    """Pack gates into time-balanced groups respecting build-lane and PG durability."""
    unique = list(dict.fromkeys(gates))
    if not unique:
        return []
    build_lane = sorted(
        (gate for gate in unique if gate in BUILD_LANE_GATES),
        key=lambda name: (-gate_estimate(name), name),
    )
    durable = [gate for gate in unique if gate in DURABLE_PG_GATES and gate not in BUILD_LANE_GATES]
    fast = [gate for gate in unique if gate not in BUILD_LANE_GATES and gate not in DURABLE_PG_GATES]

    build_bins = [build_lane] if build_lane else []
    portable_bins = pack_partition(durable, target_seconds) + pack_partition(fast, target_seconds)
    desired = min(max(slots, 1), len(unique)) - len(build_bins)
    if desired > len(portable_bins):
        portable_bins = expand_for_slots(portable_bins, desired)
    portable_bins.sort(key=lambda members: (-group_estimate(members), members[0]))
    return build_bins + portable_bins


def wave_count(gates, slots=3, target_seconds=DEFAULT_GROUP_TARGET_SECONDS):
    groups = pack_groups(gates, slots=slots, target_seconds=target_seconds)
    if not groups:
        return 0
    return math.ceil(len(groups) / max(slots, 1))


def report_sort_key(report):
    run = str(report.get("run", ""))
    match = re.search(r"-(\d+)(-retry)?$", run)
    if match:
        return (0, int(match.group(1)), 1 if match.group(2) else 0, run)
    if run.endswith("-s5") or run.endswith("-s5-retry"):
        return (1, 0, 1 if run.endswith("-retry") else 0, run)
    return (2, 0, 0, run)


def tests_text(report):
    status = report.get("status", "?")
    return "ok" if status == 0 else f"FAILED (exit {status})"


def cleanup_text(report):
    """How the cleanup of a group ended. A worker that died in it leaves "not finished"."""
    result = report.get("cleanup", "not reported")
    seconds = f" ({report['cleanup_s']}s)" if "cleanup_s" in report else ""
    return (result if result in ("ok", "not reported") else result.upper()) + seconds


def result_lines(ordered):
    """The last lines: which tests failed, and which cleanup is not confirmed."""
    failed = [report.get("run", "unknown") for report in ordered if tests_text(report) != "ok"]
    unclean = [report.get("run", "unknown") for report in ordered if report.get("cleanup", "ok") != "ok"]
    lines = [f"  tests: {'FAILED in ' + ', '.join(failed) if failed else 'ok in all groups'}"]
    if unclean:
        lines.append(f"  cleanup: NOT CONFIRMED in {', '.join(unclean)}, so this run does not end with 0")
    else:
        lines.append("  cleanup: nothing left behind")
    return lines


def is_confirmed(reports):
    return all(report.get("status") == 0 and report.get("cleanup", "ok") == "ok" for report in reports)


def format_summary(reports):
    """Render per-group and per-gate wall times and PostgreSQL data locations."""
    ordered = sorted(reports, key=report_sort_key)
    lines = [f"Service gate timing summary ({len(ordered)} group(s), limit {GROUP_LIMIT_SECONDS}s):"]
    over_limit = []
    for report in ordered:
        run = report.get("run", "unknown")
        role = report.get("role", "?")
        slot = report.get("slot", "?")
        status = report.get("status", "?")
        test_s = int(report.get("test_elapsed_s", 0))
        total_s = int(report.get("elapsed_s", 0))
        limit_s = int(report.get("limit_s", GROUP_LIMIT_SECONDS))
        pg_data = report.get("pg_data") or "none"
        pg_storage = report.get("pg_storage") or "none"
        pg_durability = report.get("pg_durability") or "none"
        within = "within-limit" if test_s <= limit_s else "OVER-LIMIT"
        if test_s > limit_s:
            over_limit.append(f"{run} ({test_s}s/{limit_s}s)")
        gates_list = " ".join(report.get("gates", ()))
        lines.append(
            f"  group {run} (role={role}, slot={slot}, status={status}, "
            f"test={test_s}s/{limit_s}s {within}, total={total_s}s): {gates_list}"
        )
        lines.append(f"    result: tests {tests_text(report)}, cleanup {cleanup_text(report)}")
        lines.extend(f"      left behind: {issue}" for issue in report.get("cleanup_issues", ()))
        lines.append(f"    pg: data={pg_data} storage={pg_storage} durability={pg_durability}")
        for entry in report.get("gate_timings", ()):
            lines.append(
                f"    gate {entry.get('gate', '?')}: {entry.get('elapsed_s', '?')}s ({entry.get('status', '?')})"
            )
    if over_limit:
        lines.append(f"  limit check: FAILED ({', '.join(over_limit)})")
    else:
        lines.append(f"  limit check: all {len(ordered)} group(s) within {GROUP_LIMIT_SECONDS}s")
    return "\n".join(lines + result_lines(ordered))


def read_reports(folder):
    return [json.loads(path.read_text()) for path in sorted(Path(folder).glob("*.json"))]


def parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="action", required=True)
    for name in ("pack", "waves"):
        cmd = sub.add_parser(name)
        cmd.add_argument("--slots", type=int, default=3)
        cmd.add_argument("--target", type=int, default=DEFAULT_GROUP_TARGET_SECONDS)
        cmd.add_argument("gates", nargs="*")
    summary = sub.add_parser("summarize")
    summary.add_argument("report_dir")
    return parser.parse_args(argv)


def main(argv=None):
    args = parse_args(sys.argv[1:] if argv is None else argv)
    if args.action == "pack":
        for members in pack_groups(args.gates, slots=args.slots, target_seconds=args.target):
            print(" ".join(members))
        return 0
    if args.action == "waves":
        print(wave_count(args.gates, slots=args.slots, target_seconds=args.target))
        return 0
    reports = read_reports(args.report_dir)
    if reports:
        print(format_summary(reports))
    # The launcher must not end with 0 when a report says otherwise.
    return 0 if is_confirmed(reports) else 1


if __name__ == "__main__":
    raise SystemExit(main())
