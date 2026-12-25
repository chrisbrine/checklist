"""Run deployment checks and retain evidence for the fixed debug workspace.

Receipt acceptance rule (CL-849):
- Every verified receipt records ``test_scope`` as ``"whole_suite"`` (unfiltered
  ``swift test`` across all targets) or ``"affected_tests"`` (filtered subset
  from ``--check-only``, with ``selected_targets``).
- ``--check-only`` may reuse a verified ``whole_suite`` or ``affected_tests``
  receipt when inputs, toolchain and debug product SHA-256 match and no
  ``CHECKLIST_*`` environment variable or private fixture is present.
- Install (prepare) accepts only a verified ``whole_suite`` receipt under the
  same strict conditions. An ``affected_tests`` receipt is never accepted for an
  install (even after an earlier whole-suite pass); install falls back to the
  full unfiltered Swift suite and writes a fresh ``whole_suite`` receipt.
"""

import argparse
from collections import namedtuple
import hashlib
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
WHOLE_SUITE = "whole_suite"
AFFECTED_TESTS = "affected_tests"
HEX_SHA256 = re.compile(r"^[0-9a-f]{64}$")
PYTHON_TEST_MODULES = (
    "test_stage.py",
    "test_web_assets.py",
    "test_owner_confirmation.py",
    "test_affected_checks.py",
    "test_lane_sync.py",
    "test_check_deploy.py",
)

LoadedReceipt = namedtuple("LoadedReceipt", ("data", "sha256", "error"))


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


def unique_object_pairs(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate receipt field: {key}")
        result[key] = value
    return result


def load_receipt():
    try:
        info = RECEIPT.lstat()
        if not stat.S_ISREG(info.st_mode):
            return LoadedReceipt({}, None, "receipt is not a regular file")
        raw = RECEIPT.read_bytes()
    except FileNotFoundError:
        return LoadedReceipt({}, None, "receipt missing")
    except OSError:
        return LoadedReceipt({}, None, "receipt unreadable")
    try:
        value = json.loads(raw.decode("utf-8"), object_pairs_hook=unique_object_pairs)
    except (UnicodeDecodeError, ValueError):
        return LoadedReceipt({}, None, "receipt damaged")
    if not isinstance(value, dict):
        return LoadedReceipt({}, None, "receipt damaged")
    return LoadedReceipt(value, hashlib.sha256(raw).hexdigest(), None)


def regular_receipt_sha():
    try:
        if not stat.S_ISREG(RECEIPT.lstat().st_mode):
            return None
        return sha(RECEIPT)
    except OSError:
        return None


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


def valid_inputs_map(value):
    return (isinstance(value, dict) and bool(value)
            and all(isinstance(k, str) and bool(k) and isinstance(v, str) and bool(v)
                    for k, v in value.items()))


def valid_scope(previous):
    scope = previous.get("test_scope")
    if scope == WHOLE_SUITE:
        return previous.get("selected_targets") is None
    if scope == AFFECTED_TESTS:
        targets = previous.get("selected_targets")
        return isinstance(targets, list) and bool(targets) and all(isinstance(t, str) and bool(t) for t in targets)
    return False


def valid_receipt_fields(previous):
    product_sha = previous.get("product_sha256")
    return (valid_scope(previous) and valid_inputs_map(previous.get("inputs"))
            and isinstance(product_sha, str) and HEX_SHA256.fullmatch(product_sha) is not None)


def receipt_problem(previous, *, check_only, toolchain):
    if not isinstance(previous, dict) or not previous:
        return "receipt missing or damaged"
    if previous.get("verified") is not True:
        return "receipt unverified"
    if not valid_receipt_fields(previous):
        return "receipt damaged"
    if previous.get("toolchain") != toolchain:
        return "toolchain differs"
    if not check_only and previous["test_scope"] != WHOLE_SUITE:
        return f"receipt scope {previous['test_scope']} does not satisfy install (requires {WHOLE_SUITE})"
    return None


def all_test_targets(manifest):
    return sorted(target["name"] for target in manifest["targets"] if target["type"] == "test")


def selected_tests(check_only, previous, current, toolchain, lock_fds=()):
    if receipt_problem(previous, check_only=check_only, toolchain=toolchain) is not None:
        return None
    earlier = previous["inputs"]
    changed = {name for name in current.keys() | earlier.keys() if earlier.get(name) != current.get(name)}
    if not changed:
        return []
    if not check_only or changed & {"Package.swift", "Package.resolved"}:
        return None
    manifest = json.loads(output("Swift target inventory", SWIFT, "package", "dump-package", lock_fds=lock_fds))
    selected = affected_tests(manifest, changed)
    if not selected or selected == all_test_targets(manifest):
        return None
    return selected


def default_test_inputs():
    private_fixtures = ROOT / ".local/server/reports/10A-container-issuers"
    return not (private_fixtures.exists() or private_fixtures.is_symlink()) and not any(
        name.startswith("CHECKLIST_") for name in os.environ
    )


def binary_problem(binary, expected_sha):
    if not artifact_stamp(binary):
        return "debug product missing"
    if sha(binary) != expected_sha:
        return "debug product SHA-256 differs"
    return None


def reuse_problem(check_only, standard, loaded, current, toolchain, binary):
    if not standard:
        return "custom CHECKLIST_* environment or private fixture present"
    if loaded.error is not None:
        return loaded.error
    problem = receipt_problem(loaded.data, check_only=check_only, toolchain=toolchain)
    if problem is not None:
        return problem
    if loaded.data["inputs"] != current:
        return "deployment inputs differ"
    problem = binary_problem(binary, loaded.data["product_sha256"])
    if problem is not None:
        return problem
    if loaded.sha256 is None or regular_receipt_sha() != loaded.sha256:
        return "receipt changed during verification"
    return None


def try_reuse(check_only, standard, loaded, current, toolchain, binary):
    reason = reuse_problem(check_only, standard, loaded, current, toolchain, binary)
    if reason is not None:
        return reason
    if inputs() != current:
        raise ValueError("Deployment inputs changed while checking the previous receipt")
    scope = loaded.data["test_scope"]
    print(
        f"Reusing verified {scope} receipt {RECEIPT} "
        f"(receipt SHA-256 {loaded.sha256}, product SHA-256 {loaded.data['product_sha256']}): "
        "Swift and Python checks already passed for these exact inputs",
        flush=True,
    )
    return None


def build_receipt(current, toolchain, digest, selected):
    record = {
        "inputs": current,
        "product_sha256": digest,
        "test_scope": WHOLE_SUITE if selected is None else AFFECTED_TESTS,
        "toolchain": toolchain,
        "verified": True,
    }
    if selected is not None:
        record["selected_targets"] = list(selected)
    return record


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
        loaded = load_receipt()
        binary = product(lock_fds)
        standard = default_test_inputs()
        reason = try_reuse(check_only, standard, loaded, current, toolchain, binary)
        if reason is None:
            return
        selected = selected_tests(check_only, loaded.data, current, toolchain, lock_fds) if standard else None
        if selected == []:
            selected = None
        if not check_only:
            print(f"Install not reusing receipt ({reason}); running all Swift test targets", flush=True)
        if standard:
            write_receipt({**loaded.data, "verified": False})
        swift_checks(binary, selected, lock_fds)
        run("Python deployment checks", [sys.executable, "-B", "-m", "unittest", *PYTHON_TEST_MODULES],
            cwd=PACKAGE / "scripts",
            lock_fds=lock_fds)
        if inputs() != current:
            raise ValueError("Deployment inputs changed while running checks")
        digest = sha(binary)
        print(f"Swift debug product SHA-256 {digest}", flush=True)
        if standard:
            write_receipt(build_receipt(current, toolchain, digest, selected))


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
