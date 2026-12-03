#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
if (( $# > 1 )) || [[ ${1:-} != "" && $1 != --check ]]; then
    printf 'Usage: %s [--check]\n' "$0" >&2
    exit 2
fi

# Only this launcher uses checklist-test-<UUID>. Even on a shared daemon,
# an active project's completed initializer must stay with its running peers.
python3 - <<'SWEEP'
from collections import defaultdict
from datetime import datetime, timedelta, timezone
import json
import re
import subprocess

label = "label=org.checklist.test=1"
project_key = "com.docker.compose.project"
project_pattern = re.compile(r"checklist-test-[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}")
cutoff = datetime.now(timezone.utc) - timedelta(hours=1)
groups = defaultdict(list)

def docker(*args, check=True):
    return subprocess.run(
        ["docker", *args], check=check, text=True, stdout=subprocess.PIPE, timeout=15
    ).stdout.splitlines()

def scan(kind, identity, created, fields=""):
    flags = {"container": ["-aq", "--no-trunc"], "network": ["-q", "--no-trunc"], "volume": ["-q"]}
    rows = docker(kind, "ls", *flags[kind], "--filter", label)
    labels = ".Config.Labels" if kind == "container" else ".Labels"
    project = '{{json (index ' + labels + ' "' + project_key + '")}}'
    template = '[{{json ' + identity + '}},' + project + ',{{json ' + created + '}}' + fields + ']'
    for name in rows:
        for row in docker(kind, "inspect", "--format", template, name, check=False):
            ident, owner, *state = json.loads(row)
            if owner and project_pattern.fullmatch(owner):
                groups[owner].append((kind, ident, state))

def old(value):
    return bool(value) and datetime.fromisoformat(value).astimezone(timezone.utc) < cutoff

def eligible(kind, state):
    if kind != "container":
        return old(state[0])
    created, status, finished = state
    return status in {"created", "exited", "dead"} and old(created) and (
        not finished or finished.startswith("0001-") or old(finished)
    )

scan("container", ".Id", ".Created", ",{{json .State.Status}},{{json .State.FinishedAt}}")
scan("network", ".Id", ".Created")
scan("volume", ".Name", ".CreatedAt")
for owner, resources in groups.items():
    if not all(eligible(kind, state) for kind, _, state in resources):
        continue
    peers = set(docker("container", "ls", "-aq", "--no-trunc", "--filter", f"label={project_key}={owner}"))
    if peers != {ident for kind, ident, _ in resources if kind == "container"}:
        continue
    for kind, ident, _ in resources:
        # Without force, Docker refuses a running container and attached resources.
        flags = ["--volumes"] if kind == "container" else []
        docker(kind, "rm", *flags, ident, check=False)
SWEEP

project=checklist-test-$(uuidgen | tr '[:upper:]' '[:lower:]')
compose=(docker compose --project-name "$project")
child=
cleanup() {
    local status=$1
    trap - EXIT
    trap '' HUP INT TERM
    if [[ -n $child ]]; then
        kill -TERM "$child" 2>/dev/null || true
        wait "$child" || true
    fi
    "${compose[@]}" down -v --remove-orphans --rmi local || {
        if (( status == 0 )); then status=1; fi
    }
    exit "$status"
}
trap 'cleanup "$?"' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
printf 'Checklist test project %s\n' "$project"
up=(up --build)
if [[ ${1:-} == --check ]]; then up+=(-d); fi
"${compose[@]}" "${up[@]}" &
child=$!
status=0
wait "$child" || status=$?
child=
if [[ ${1:-} == --check ]] && (( status == 0 )); then
    address=$("${compose[@]}" port server 8080)
    curl --fail --silent --show-error --retry 8 --retry-connrefused --retry-delay 1 \
        --max-time 3 --retry-max-time 15 --cacert data/server/server.pem \
        --resolve "localhost:${address##*:}:127.0.0.1" \
        --output /dev/null "https://localhost:${address##*:}/healthz" || status=$?
fi
cleanup "$status"
