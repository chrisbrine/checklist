#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
if [[ ${1:-} == --help || ${1:-} == -h ]]; then
    echo "Usage: $0 [--all | --base COMMIT]"
    echo 'Run the affected PostgreSQL and Garage gates on Nalgrove.'
    exit 0
fi
case $#:${1:-} in
    0:|1:--all|2:--base) ;;
    *) echo "Usage: $0 [--all | --base COMMIT]" >&2; exit 2 ;;
esac
selection=$(./scripts/affected.sh --mode test --service-gates "$@")
if [[ -z $selection ]]; then
    echo 'No affected service gates.'
    exit 0
fi
gates=()
while IFS= read -r gate; do gates+=("$gate"); done <<< "$selection"

started=$SECONDS
root=/srv/scratch/checklist-gates
run=$(uuidgen | tr '[:upper:]' '[:lower:]')
remote=(ssh -o BatchMode=yes -o ConnectTimeout=8 -o ServerAliveInterval=10 -o ServerAliveCountMax=3)
bounded() { perl -e 'alarm shift; exec @ARGV or die $!' "$@"; }

echo "Nalgrove service gates: ${gates[*]}"
# Ship working-tree sources, including untracked inputs from pending packages.
# Exclude ignored build outputs and omit locally deleted paths.
git -C .. ls-files -z --cached --others --exclude-standard -- server |
    python3 -c '
from pathlib import Path
import os
import sys
import tarfile

with tarfile.open(fileobj=sys.stdout.buffer, mode="w|") as archive:
    for name in dict.fromkeys(sys.stdin.buffer.read().split(b"\0")):
        path = Path("..") / os.fsdecode(name)
        if name and path.is_file() and not path.is_symlink():
            archive.add(path, arcname=os.fsdecode(name), recursive=False)
' |
    bounded 60 "${remote[@]}" -T Nalgrove \
        "umask 077; mkdir -p '$root/runs/$run' && cat > '$root/runs/$run/source.tar'"

# A remote terminal sends Ctrl-C to the remote process group and hangs it up
# if the SSH connection drops. The remote EXIT trap owns container cleanup.
printf -v remote_command 'bash -c %q -- %q %q' "$(cat scripts/service-gates-remote.sh)" "$root" "$run"
for gate in "${gates[@]}"; do printf -v remote_command '%s %q' "$remote_command" "$gate"; done
status=0
bounded 1440 "${remote[@]}" -tt Nalgrove "$remote_command" || status=$?
echo "Service gates wall time (including upload): $((SECONDS - started))s"
exit "$status"
