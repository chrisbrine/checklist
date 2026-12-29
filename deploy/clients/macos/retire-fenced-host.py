#!/usr/bin/python3 -IB
"""Archive one inactive, refresh-fenced Mac supervisor before fresh signed enrollment."""

import argparse
import fcntl
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys

_SEC = importlib.util.spec_from_file_location(
    "mac_host_security", Path(__file__).resolve(strict=True).with_name("mac_host_security.py")
)
security = importlib.util.module_from_spec(_SEC)
_SEC.loader.exec_module(security)

MACHINE = Path("/Library/ChecklistMachine")
LABEL = "system/com.checklist.mac-supervisor"
ORIGIN = security.ORIGIN

require = security.require
unique = security.unique
wire_id = security.valid_uuid


def checked_file(path):
    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and
            (info.st_uid, info.st_gid, stat.S_IMODE(info.st_mode)) == (0, 0, 0o600),
            "unexpected machine state ownership or mode")
    security.check_acl(path, timeout=5)
    return path


def verify(records, args):
    config = records["config"]
    require(hashlib.sha256(config).hexdigest() == args.config_sha256, "installed provisioning changed")
    data = {key: json.loads(raw, object_pairs_hook=unique) for key, raw in records.items()}
    require(wire_id(args.computer) and data["computer-id"] == args.computer, "computer changed")
    require(data["config"]["origin"] == ORIGIN and wire_id(args.project) and
            data["config"]["project_id"] == args.project, "project or origin changed")
    check_receipts(data, args.used_approval)


def check_receipts(data, used):
    saved = data["credentials"]
    require(set(saved) == {"origin", "credentials", "expires_at"} and saved["origin"] == ORIGIN and
            type(saved["expires_at"]) is int and saved["expires_at"] > 0 and saved["credentials"] is None,
            "expected the explicit empty refresh fence")
    attempt = data["pairing-pending"]
    require(set(attempt) == {"state", "approval_id", "command_id"} and attempt["state"] == "pending" and
            wire_id(used) and attempt["approval_id"] == used and
            wire_id(attempt["command_id"]), "original pairing receipt changed")


def confirm(args):
    records = {}
    for name in ("config", "credentials", "pairing-pending", "computer-id"):
        path = MACHINE / (name + ".json")
        security.check_acl(path, timeout=5)
        records[name] = security.read_file(path, security.CONFIG_LIMIT, owner=(0, 0), mode=0o600)
    verify(records, args)


def inactive():
    status = subprocess.run(["/bin/launchctl", "print", LABEL], timeout=10, capture_output=True)
    if status.returncode == 113:
        return True
    require(status.returncode == 0 and re.search(rb"(?m)^\s*state = not running$", status.stdout)
            and not re.search(rb"(?m)^\s*pid = ", status.stdout), "supervisor is active or unknown")
    return False


def protected_dir(path, mode=None):
    security.protected_directory(path, (0, 0), mode)


def retire(args):
    require(os.geteuid() == 0, "requires owner sudo")
    protected_dir(MACHINE.parent)
    protected_dir(MACHINE, 0o755)
    os.umask(0o077)
    with checked_file(MACHINE / "lease").open("rb+") as lease:
        fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
        confirm(args)
        unloaded = inactive()
        if not args.archive:
            print("Inactive refresh fence confirmed. No changes.")
            return
        if not unloaded:
            subprocess.run(["/bin/launchctl", "bootout", LABEL], check=True, timeout=30)
        require(inactive(), "wait for supervisor unload and check again")
        confirm(args)
        archive = MACHINE.parent / ("ChecklistRecovery-" + args.used_approval)
        archive.mkdir(mode=0o700)
        protected_dir(archive, 0o700)
        MACHINE.rename(archive / MACHINE.name)
        print("Protected recovery directory", archive)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for field in ("config-sha256", "computer", "project", "used-approval"):
        parser.add_argument("--" + field, required=True)
    parser.add_argument("--archive", action="store_true", help="archive after reconciling the used approval")
    try:
        retire(parser.parse_args())
    except (ValueError, KeyError, OSError, TypeError, subprocess.SubprocessError) as error:
        parser.exit(1, "Mac retirement refused. " + type(error).__name__ + ". Check the original receipts and lease.\n")
