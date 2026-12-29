"""Nalgrove post-update hook. Send a release pin, never a credential or broker state."""

import hashlib
import json
import re
import subprocess
from pathlib import Path

RECEIPT = Path("/opt/fleet/stacks/ai-agents/shared/run/checklist-deploy-status.json")
ACTIVE = Path("/opt/checklist/release/checklist")
SSH = ["/usr/bin/docker", "exec", "agent-claude-1", "ssh", "-o", "BatchMode=yes",
       "-o", "ConnectTimeout=8", "-o", "ServerAliveInterval=15",
       "-o", "ServerAliveCountMax=3", "pennyford-linux"]


def approved(receipt):
    if receipt.get("state") != "succeeded":
        return None
    pin = receipt.get("client_sha256")
    if not isinstance(pin, str) or not re.fullmatch("[0-9a-f]{64}", pin):
        raise ValueError("invalid Checklist deployment receipt")
    return pin


def main():
    pin = approved(json.loads(RECEIPT.read_bytes()))
    if not pin:
        print("No completed Nalgrove deploy. Keeping the active relay.")
        return
    with ACTIVE.open("rb") as binary:
        if hashlib.file_digest(binary, "sha256").hexdigest() != pin:
            raise ValueError("deploy receipt and active Nalgrove client differ")
    result = subprocess.run([*SSH, "sudo -n /usr/bin/python3 -IB "
                             "/usr/local/lib/checklist-relay/relay.py update " + pin],
                            timeout=600, stdin=subprocess.DEVNULL)
    if result.returncode == 255:
        print("Pennyford offline. Retry on the next Fleet sync.")
    else:
        result.check_returncode()


if __name__ == "__main__":
    main()
