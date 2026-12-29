#!/usr/bin/python3
"""Prepare public, exact input for a signed Mac machine approval."""

import argparse
import hashlib
import importlib.util
import json
import os
import pathlib
import plistlib
import re
import stat
import subprocess
import sys

_SPEC = importlib.util.spec_from_file_location(
    "mac_host_security", pathlib.Path(__file__).resolve(strict=True).with_name("mac_host_security.py")
)
security = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(security)

ORIGIN = security.ORIGIN
SCOPES = {"claude": ("claude", "claude_desktop"), "codex": ("codex", "codex_desktop"),
          "codex_cli": ("codex", "codex_cli"), "claude_mac": ("claude", "claude_mac"),
          "codex_mac": ("codex", "codex_mac"), "gemini_mac": ("gemini", "gemini_mac")}
APP = pathlib.Path("/Applications/Checklist.app")
SIGNER = APP / "Contents/MacOS/ChecklistApp"
SOCKET = pathlib.Path("/Library/ChecklistMachine/pairing.sock")

require = security.require
identifier = security.identifier
wire_uuid = security.valid_uuid
digest = security.digest
canonical = security.canonical_json
unique = security.unique
pinned_root = security.pinned_root


def provisioning(path, installed_digest):
    content = security.read_file(
        path, security.CONFIG_LIMIT, uid=os.getuid(), no_group_other_write=True
    )
    config = json.loads(content, object_pairs_hook=unique)
    require(digest(installed_digest) and hashlib.sha256(canonical(config) + b"\n").hexdigest() == installed_digest,
            "provisioning differs from the root install receipt")
    security.validate_provisioning_envelope(config)
    return config


def workspace(grant, project):
    provider, scope = SCOPES[grant["provider"]]
    require(grant["roles"] == ["worker"] and grant["capabilities"] == ["full"],
            "expected the worker role and exactly [full]")
    required = ("workspace_id", "root_ref")
    require(all(identifier(grant[name]) for name in required) and digest(grant["root_fingerprint"]),
            "invalid workspace identifiers or fingerprint")
    if scope.endswith("_mac"):
        require(re.fullmatch(r"mac-[0-9a-f]{40}-[0-9A-Za-z_.-]+", grant["root_ref"]), "missing client build pin")
    path = grant["workspace_path"]
    require(os.path.isabs(path) and os.path.realpath(path) == path and path != "/",
            "workspace path must be canonical")
    info = os.stat(path)
    require(stat.S_ISDIR(info.st_mode) and security.workspace_digest(grant["root_ref"], info) == grant["root_fingerprint"],
            "workspace fingerprint changed")
    return provider, {"id": grant["workspace_id"], "project_id": project, "root_ref": grant["root_ref"],
                      "root_fingerprint": grant["root_fingerprint"], "permission": "write",
                      "binding_scope": scope, "capabilities": ["full"]}


def prepare(config, fingerprint, issuer, project):
    require(digest(fingerprint) and identifier(issuer) and wire_uuid(project),
            "invalid public attestor, machine issuer or project ID")
    pin = config.get("project_id")
    require(pin is None or pin == project, "approval project differs from the root wake pin")
    rows = config["grants"]
    require(isinstance(rows, list) and 1 <= len(rows) <= 32, "expected one to 32 approved Mac workspace grants")
    grants = [workspace(grant, project) for grant in rows]
    providers, entries = zip(*grants)
    require(pin == project or all(entry["binding_scope"].endswith("_cli") for entry in entries),
            "desktop grants need an exact project pin")
    for key in ("id", "root_ref"):
        require(len({entry[key] for entry in entries}) == len(entries), "workspace grant IDs and root refs must be distinct")
    return {"origin": config["origin"], "installation": config["installation"],
            "body": {"purpose": "machine_enroll",
                     "target": {"issuer_id": issuer, "fingerprint": fingerprint, "purpose": "machine_attestation"},
                     "machine": {"providers": sorted(set(providers)), "workspaces": list(entries)}}}


def approved_app(digest_value, issuer, epoch):
    require(wire_uuid(issuer) and re.fullmatch(r"[1-9][0-9]{0,18}", epoch), "invalid owner authority pins")
    security.verify_codesign(APP, "org.checklist.app", timeout=10)
    with (APP / "Contents/Info.plist").open("rb") as source:
        permits = plistlib.load(source).get("ChecklistMachineApprovalPermits", [])
    matching = [entry for entry in permits if entry.get("intent_sha256") == digest_value
                and entry.get("owner_issuer") == issuer and entry.get("authority_epoch") == epoch]
    require(len(matching) == 1, "installed signer lacks this exact approval permit")
    info = SOCKET.lstat()
    require(stat.S_ISSOCK(info.st_mode) and info.st_uid == os.getuid() and stat.S_IMODE(info.st_mode) == 0o600,
            "protected pairing receiver is unavailable")


def pair(intent, args):
    payload = canonical(intent)
    secret_free_digest = hashlib.sha256(payload).hexdigest()
    approved_app(secret_free_digest, args.owner_issuer, args.authority_epoch)
    result = subprocess.run([str(SIGNER), "--approve-mac-machine", secret_free_digest,
                             args.owner_issuer, args.authority_epoch],
                            input=payload + b"\n", stdout=subprocess.DEVNULL,
                            stderr=subprocess.DEVNULL, timeout=60)
    require(result.returncode == 0, "signed app pairing result requires reconciliation")
    print('{"paired":true}')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--provision", required=True, help="same public provisioning input used by the installer")
    parser.add_argument("--fingerprint", required=True, help="public SHA-256 reported by the root initializer")
    parser.add_argument("--config-sha256", required=True, help="public SHA-256 of the exact root-installed provisioning")
    parser.add_argument("--issuer", required=True)
    parser.add_argument("--project", required=True)
    parser.add_argument("--pair", action="store_true", help="invoke the installed exact approval signer")
    parser.add_argument("--owner-issuer")
    parser.add_argument("--authority-epoch")
    args = parser.parse_args()
    try:
        config = provisioning(args.provision, args.config_sha256)
        intent = prepare(config, args.fingerprint, args.issuer, args.project)
        if args.pair:
            pair(intent, args)
        else:
            print(canonical(intent).decode())
    except (ValueError, TypeError, OSError, KeyError, subprocess.SubprocessError):
        parser.exit(1, "Mac pairing refused or unavailable. Reconcile any prior signed approval before retrying.\n")


if __name__ == "__main__":
    main()
