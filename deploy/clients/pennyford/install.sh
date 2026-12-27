#!/bin/bash
# Run only on the named host with a reviewed deployment package.
set -euo pipefail
cd "$(dirname "$0")"
dest=/usr/local/lib/checklist-relay
units=/etc/systemd/system
[[ $EUID = 0 ]] || { echo 'Run as the Linux host administrator.' >&2; exit 1; }
case "${1:-}" in
  receiver)
    [[ -d /opt/fleet/pennyford && -x /opt/fleet/ai-agents/shared/bin/checklist ]]
    install -d -m 0755 "$dest"
    install -d -m 0755 /opt/fleet/ai-agents/shared/run
    install -m 0644 profile_config.py release.py registration.py relay.py "$dest/"
    install -m 0644 checklist-container-host.service "$units/"
    ;;
  sender)
    [[ -f /opt/fleet/stacks/ai-agents/shared/run/checklist-deploy-status.json ]]
    install -d -m 0755 "$dest"
    install -m 0644 forward.py "$dest/"
    for job in fleet-align fleet-pc-updates; do
      install -d -m 0755 "$units/$job.service.d"
      install -m 0644 checklist-relay.conf "$units/$job.service.d/"
    done
    ;;
  *) echo 'usage: install.sh receiver | sender' >&2; exit 2 ;;
esac
systemctl daemon-reload
