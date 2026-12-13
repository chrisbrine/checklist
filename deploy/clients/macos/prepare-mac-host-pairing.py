#!/usr/bin/python3
"""Prepare public, exact input for a signed Mac machine approval."""

import argparse
import base64
import hashlib
import json
import os
import pathlib
import plistlib
import re
import stat
import subprocess
import uuid

ORIGIN = "https://checklist.nalgrove.home.arpa:8443"
SCOPES = {"claude": ("claude", "claude_desktop"), "codex": ("codex", "codex_desktop"),
          "codex_cli": ("codex", "codex_cli"), "claude_mac": ("claude", "claude_mac"),
          "codex_mac": ("codex", "codex_mac"), "gemini_mac": ("gemini", "gemini_mac")}
APP = pathlib.Path("/Applications/Checklist.app")
SIGNER = APP / "Contents/MacOS/ChecklistApp"
SOCKET = pathlib.Path("/Library/ChecklistMachine/pairing.sock")
PEM = re.compile(r"-----BEGIN CERTIFICATE-----\n((?:[A-Za-z0-9+/]{1,64}={0,2}\n)+)-----END CERTIFICATE-----\n?")


def require(valid, reason):
    if not valid:
        raise ValueError(reason)


def identifier(value):
    return isinstance(value, str) and re.fullmatch(r"[0-9A-Za-z_.-]{1,160}", value) is not None


def wire_uuid(value):
    return isinstance(value, str) and uuid.UUID(value).int != 0 and str(uuid.UUID(value)) == value


def digest(value):
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) is not None


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode()


def unique(pairs):
    result = dict(pairs)
    require(len(result) == len(pairs), "duplicate provisioning key")
    return result


def pinned_root(pem):
    """Null keeps platform trust; a string must be one self-signed CA certificate (the installer's rule)."""
    if pem is None:
        return
    match = PEM.fullmatch(pem) if isinstance(pem, str) and len(pem) <= 8192 else None
    require(match is not None, "the pinned server root must be one PEM certificate")
    base64.b64decode(match.group(1).replace("\n", ""), validate=True)
    text = subprocess.run(["/usr/bin/openssl", "x509", "-noout", "-text"], input=pem.encode(), check=True,
                          timeout=10, capture_output=True).stdout.decode()
    names = [re.findall(rf"(?m)^\s*{field}: (.*)$", text) for field in ("Issuer", "Subject")]
    require(re.search(r"Basic Constraints:(?: critical)?\n\s*CA:TRUE", text) is not None and
            len(names[0]) == 1 and names[0] == names[1], "the pinned server root is not a self-signed CA")


def provisioning(path, installed_digest):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as source:
        info = os.fstat(source.fileno())
        require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1, "unexpected provisioning file type")
        require(info.st_uid == os.getuid() and info.st_mode & 0o022 == 0, "unprotected provisioning input")
        content = source.read(65537)
    require(len(content) <= 65536, "provisioning exceeds its size limit")
    config = json.loads(content, object_pairs_hook=unique)
    require(digest(installed_digest) and hashlib.sha256(canonical(config) + b"\n").hexdigest() == installed_digest,
            "provisioning differs from the root install receipt")
    require(isinstance(config, dict) and
            {"origin", "installation", "ca_pem", "grants"} <= config.keys() <=
            {"origin", "installation", "ca_pem", "grants", "cli_installation", "project_id"},
            "unexpected provisioning fields")
    require(config["origin"] == ORIGIN, "unexpected origin")
    pinned_root(config["ca_pem"])
    installation = config["installation"]
    require(set(installation) == {"server_id", "incarnation"} and all(map(wire_uuid, installation.values())),
            "invalid server installation pins")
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
    root = ["checklist-cli-workspace-v1", grant["root_ref"], str(info.st_dev), str(info.st_ino)]
    require(stat.S_ISDIR(info.st_mode) and hashlib.sha256(canonical(root)).hexdigest() == grant["root_fingerprint"],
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
    policy = '=anchor apple generic and identifier "org.checklist.app" and certificate leaf[subject.OU] = "M97PTQ2G59"'
    subprocess.run(["/usr/bin/codesign", "--verify", "--strict", "-R", policy, str(APP)],
                   check=True, timeout=10, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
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
