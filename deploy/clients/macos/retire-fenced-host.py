#!/usr/bin/python3 -IB
"""Archive one inactive, refresh-fenced Mac supervisor before fresh signed enrollment."""

import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import uuid

MACHINE = Path("/Library/ChecklistMachine")
LABEL = "system/com.checklist.mac-supervisor"
ORIGIN = "https://checklist.nalgrove.home.arpa:8443"


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def unique(pairs):
    result = dict(pairs)
    require(len(result) == len(pairs), "duplicate receipt field")
    return result


def checked_file(path):
    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and
            (info.st_uid, info.st_gid, stat.S_IMODE(info.st_mode)) == (0, 0, 0o600),
            "unexpected machine state ownership or mode")
    check_acl(path)
    return path


def check_acl(path):
    listing = subprocess.check_output(["/bin/ls", "-lde", str(path)], timeout=5)
    require(len(listing.splitlines()) == 1, "unexpected machine state ACL")


def wire_id(value):
    return isinstance(value, str) and str(uuid.UUID(value)) == value and uuid.UUID(value).int != 0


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
        with checked_file(MACHINE / (name + ".json")).open("rb") as source:
            raw = source.read(65537)
            require(len(raw) <= 65536, "oversized receipt")
            records[name] = raw
    verify(records, args)


def inactive():
    status = subprocess.run(["/bin/launchctl", "print", LABEL], timeout=10, capture_output=True)
    if status.returncode == 113:
        return True
    require(status.returncode == 0 and re.search(rb"(?m)^\s*state = not running$", status.stdout)
            and not re.search(rb"(?m)^\s*pid = ", status.stdout), "supervisor is active or unknown")
    return False


def protected_dir(path, mode=None):
    info = path.lstat()
    require(stat.S_ISDIR(info.st_mode) and (info.st_uid, info.st_gid) == (0, 0)
            and not info.st_mode & 0o022, "unexpected installation directory")
    require(mode is None or stat.S_IMODE(info.st_mode) == mode, "directory mode differs")
    check_acl(path)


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
