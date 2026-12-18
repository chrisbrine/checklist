"""Run deployment checks and retain evidence for the fixed debug workspace."""

import argparse
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import time

from affected_checks import affected_tests
from bounded import LANE, run_bounded, swift_lane
from stage import PACKAGE, ROOT, sha, sources


SWIFT = "/usr/bin/swift"
RECEIPT = ROOT / ".local/build/mac-debug-check.json"
COMMAND = ["/usr/bin/nice", "-n", "15", SWIFT]
BUILD_FLAGS = ["--scratch-path", str(LANE), "-Xswiftc", "-warnings-as-errors"]


def inputs():
    result = sources()
    paths = (PACKAGE / "Tests").rglob("*")
    result.update({p.relative_to(PACKAGE).as_posix(): sha(p) for p in paths if p.is_file()})
    verifier = ROOT / "server/crates/checklist-difftest/src/move_verify"
    result.update({p.relative_to(ROOT).as_posix(): sha(p) for p in verifier.rglob("*.py")})
    resolved = PACKAGE / "Package.resolved"
    if resolved.is_file():
        result[resolved.name] = sha(resolved)
    return result


def output(label, *args, lock_fds=()):
    started = time.monotonic()
    try:
        result = subprocess.run(args, cwd=PACKAGE, check=True, capture_output=True, timeout=30, pass_fds=lock_fds)
        return result.stdout.decode().strip()
    finally:
        print(f"{label} {time.monotonic() - started:.2f} s", flush=True)


def run(label, args, cwd=PACKAGE, *, lock_fds=()):
    print(label, flush=True)
    code = run_bounded(900, args, cwd=cwd, lock_fds=lock_fds)
    if code:
        raise subprocess.CalledProcessError(code, args)


def receipt():
    try:
        value = json.loads(RECEIPT.read_text())
        return value if isinstance(value, dict) else {}
    except (ValueError, FileNotFoundError):
        return {}


def write_receipt(value):
    RECEIPT.parent.mkdir(parents=True, exist_ok=True)
    pending = RECEIPT.with_suffix(".pending")
    pending.write_text(json.dumps(value, sort_keys=True) + "\n")
    pending.replace(RECEIPT)


def product(lock_fds):
    location = output("Swift debug product lookup", SWIFT, "build", *BUILD_FLAGS, "--show-bin-path", lock_fds=lock_fds)
    directory = Path(location).resolve()
    if not directory.is_relative_to(LANE.resolve()):
        raise ValueError("SwiftPM's product directory is outside the fixed Swift workspace")
    return directory / "ChecklistApp"


def artifact_stamp(path):
    try:
        info = path.lstat()
    except FileNotFoundError:
        return None
    if not stat.S_ISREG(info.st_mode) or not info.st_mode & stat.S_IXUSR:
        raise ValueError("SwiftPM's app product must be a regular executable")
    return info.st_ino, info.st_mtime_ns, info.st_ctime_ns, info.st_size


def selected_tests(check_only, previous, current, toolchain, lock_fds=()):
    earlier = previous.get("inputs")
    if not check_only or previous.get("verified") is not True or previous.get("toolchain") != toolchain:
        return None
    if not isinstance(earlier, dict):
        return None
    changed = {name for name in current.keys() | earlier.keys() if earlier.get(name) != current.get(name)}
    if not changed:
        return []
    if changed & {"Package.swift", "Package.resolved"}:
        return None
    manifest = json.loads(output("Swift target inventory", SWIFT, "package", "dump-package", lock_fds=lock_fds))
    return affected_tests(manifest, changed)


def default_test_inputs():
    private_fixtures = ROOT / ".local/server/reports/10A-container-issuers"
    return not private_fixtures.exists() and not any(name.startswith("CHECKLIST_") for name in os.environ)


def test_command(selected):
    args = [*COMMAND, "test", *BUILD_FLAGS]
    if selected:
        args += ["--filter", "^(" + "|".join(map(re.escape, selected)) + r")\."]
    return args


def swift_checks(binary, selected, lock_fds=()):
    before = artifact_stamp(binary)
    if selected != []:
        label = "Swift tests " + (", ".join(selected) if selected else "all targets")
        run(label, test_command(selected), lock_fds=lock_fds)
    after = artifact_stamp(binary)
    if after is None or after == before:
        run("Swift debug product build", [*COMMAND, "build", *BUILD_FLAGS, "--product", "ChecklistApp"],
            lock_fds=lock_fds)
        if artifact_stamp(binary) is None:
            raise ValueError("SwiftPM did not produce ChecklistApp")
    else:
        print(f"Swift tests linked {binary}", flush=True)


def check_deploy(check_only):
    with swift_lane(LANE) as lock_fds:
        current = inputs()
        swift_version = output("Swift toolchain lookup", SWIFT, "--version", lock_fds=lock_fds)
        toolchain = [swift_version, os.environ.get("DEVELOPER_DIR"), sys.version]
        previous = receipt()
        binary = product(lock_fds)
        standard = default_test_inputs()
        selected = selected_tests(check_only and standard, previous, current, toolchain, lock_fds)
        if (selected == [] and previous.get("verified") is True and current == previous.get("inputs") and artifact_stamp(binary)
                and sha(binary) == previous.get("product_sha256")):
            if inputs() != current:
                raise ValueError("Deployment inputs changed while checking the previous receipt")
            print("Swift and Python checks already passed for these exact inputs", flush=True)
            return
        if selected == []:
            selected = None
        if standard:
            write_receipt({**previous, "verified": False})
        swift_checks(binary, selected, lock_fds)
        run("Python deployment checks", [sys.executable, "-B", "-m", "unittest",
            "test_stage.py", "test_owner_confirmation.py", "test_affected_checks.py", "test_lane_sync.py"],
            cwd=PACKAGE / "scripts",
            lock_fds=lock_fds)
        if inputs() != current:
            raise ValueError("Deployment inputs changed while running checks")
        digest = sha(binary)
        print(f"Swift debug product SHA-256 {digest}", flush=True)
        if standard:
            write_receipt({"inputs": current, "toolchain": toolchain, "product_sha256": digest, "verified": True})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check-only", action="store_true")
    try:
        check_deploy(parser.parse_args().check_only)
        return 0
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(f"Deployment checks failed: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
