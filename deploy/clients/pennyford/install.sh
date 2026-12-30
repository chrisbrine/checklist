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
    # Replace an old sender in place, without installing any new drop-ins.
    install -d -m 0755 "$dest"
    install -m 0644 forward.py "$dest/"
    echo "Sender retired. Configure the pull timer on the receiving host."
    ;;
  *) echo 'usage: install.sh receiver | sender' >&2; exit 2 ;;
esac
systemctl daemon-reload
