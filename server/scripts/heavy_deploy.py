"""Production deploy runs as a heavy-job blocker (CL-775).

The Checklist deploy daemon publishes its latest run in a world-readable
status file (`/shared/run/checklist-deploy-status.json` in agent containers,
`/opt/fleet/stacks/ai-agents/shared/run/...` on the Nalgrove host). A run whose
state is not terminal and that has no finished_at is active: deploy builds,
migration rehearsals and protected backups share md0 with the tests. The
daemon itself is always active, so its service state is never consulted.
"""

import json
import time
from datetime import datetime, timezone
from pathlib import Path

import heavy_budget

TERMINAL_STATES = {"succeeded", "failed", "cancelled"}


def _started(text):
    try:
        return datetime.fromisoformat(str(text).replace("Z", "+00:00")).astimezone(timezone.utc).timestamp()
    except ValueError:
        return None


def status_file(budget):
    """Return the first configured deploy status file that exists, or None."""
    for path in budget.get("deploy_status_files", []):
        if Path(path).exists():
            return Path(path)
    return None


def run_is_active(status):
    state = str(status.get("state"))
    return not (state in TERMINAL_STATES or state.startswith("succeeded_") or status.get("finished_at"))


def blocker(budget, now=None):
    """Return a description of an active deploy run, or None when none is active."""
    path = status_file(budget)
    if path is None:
        return None
    try:
        status = json.loads(path.read_text())
    except (OSError, ValueError) as error:
        return f"deploy status {path} unreadable ({error})"
    if not isinstance(status, dict) or not run_is_active(status):
        return None
    now = time.time() if now is None else now
    started = _started(status.get("started_at"))
    max_age = float(budget["deploy_max_age_hours"]) * 3600
    if started is not None and now - started > max_age:
        return None
    since = heavy_budget.stamp(started) if started is not None else "an unknown time"
    return (f"deploy run {str(status.get('run_id'))[:8]} {status.get('state')} "
            f"(stage {status.get('stage')}, started {since})")
