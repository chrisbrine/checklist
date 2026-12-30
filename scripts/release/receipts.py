"""Attest a native Mac build or an independently qualified nightly."""
import argparse
import hashlib
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

from bundles import programs, write_tar
from manifest import DARWIN, canonical, describe, verify_directory
from signatures import (authenticate, decode, matches, read_key, require, sign_document,
                        signing_options)


def mac_evidence(stage, commit):
    matches(commit, "[0-9a-f]{40}")
    items = {}
    for component in ("cli", "relay", "desktop"):
        files, _ = programs(stage, component, DARWIN)
        items[component] = {name: describe(path)["sha256"] for name, path in files.items()}
    return dict(kind="mac-codesign-v1", commit_sha=commit,
                inventory_sha256=hashlib.sha256(canonical(items)).hexdigest())


def verify_app(app):
    subprocess.run(["/usr/bin/codesign", "--verify", "--deep", "--strict",
                    "-R=anchor apple generic", str(app)], check=True)


def verify_mac_archive(stage, scratch):
    files, programs_in_app = programs(stage, "desktop", DARWIN)
    archive = scratch / "desktop.tar.gz"
    with archive.open("xb") as stream:
        write_tar(stream, files, programs_in_app)
    with tarfile.open(archive) as packed:
        packed.extractall(scratch, filter="data")
    for name in programs_in_app:
        require((scratch / name).stat().st_mode & 0o777 == 0o755, "lost executable mode")
    verify_app(scratch / "Checklist.app")


def check_mac(stage, commit):
    require(sys.platform == "darwin", "attest on the signing Mac")
    evidence = mac_evidence(stage, commit)
    verify_app(stage / "desktop" / DARWIN / "Checklist.app")
    scratch = Path(tempfile.mkdtemp(prefix="checklist-app-verify-", dir=Path.home()))
    try:
        verify_mac_archive(stage, scratch)
    finally:
        scratch.rename(Path.home() / ".Trash" / scratch.name)
    require(evidence == mac_evidence(stage, commit), "Mac inputs changed during verification")
    return evidence


def qualification(doc):
    require(doc["stream"] == "nightly", "can only qualify nightly")
    return dict(kind="nightly-qualified-v1", commit_sha=doc["commit_sha"],
                manifest_sha256=hashlib.sha256(canonical(doc)).hexdigest())


def attest(path, evidence, key_id, key):
    document = dict(evidence, signing_key_id=key_id)
    signature = sign_document(document, key)
    with path.open("xb") as out:
        out.write(canonical(document))
    with Path(str(path) + ".sig").open("xb") as out:
        out.write(signature)


def check_receipt(path, expected, pins):
    document = authenticate(path.read_bytes(), Path(str(path) + ".sig").read_bytes(), pins)
    document.pop("signing_key_id")
    require(document == expected, "receipt does not cover this build")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    signing_options(parser)
    parser.add_argument("--output", required=True, type=Path)
    modes = parser.add_subparsers(dest="mode", required=True)
    mac = modes.add_parser("mac")
    mac.add_argument("--staging-dir", type=Path, required=True)
    mac.add_argument("--commit-sha", required=True)
    qualified = modes.add_parser("qualified")
    qualified.add_argument("--directory", type=Path, required=True)
    qualified.add_argument("--pins", type=Path, required=True)
    args = parser.parse_args()
    if args.mode == "mac":
        evidence = check_mac(args.staging_dir, args.commit_sha)
    else:
        doc = verify_directory(args.directory, decode(args.pins.read_bytes()), "nightly", 0)
        evidence = qualification(doc)
    key = read_key(args.signing_key_file, "CHECKLIST_ATTESTATION_KEY_B64")
    attest(args.output, evidence, args.signing_key_id, key)


if __name__ == "__main__":
    main()
