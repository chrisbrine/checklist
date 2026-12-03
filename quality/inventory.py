#!/usr/bin/env python3
"""Write a candidate inventory to stdout. Leave both registries untouched."""

from hashlib import sha256
import os
from pathlib import Path
import signal
import subprocess
import sys
from time import monotonic

ROOT = Path(__file__).resolve().parent.parent
LINUX_TARGETS = ("aarch64-unknown-linux-musl", "x86_64-unknown-linux-musl")
INPUT_ROOTS = ("server", "apps/macos", "quality", "Sources", "Tests", "Packages/ChecklistShared")
INPUT_FILES = ("Package.swift", "Package.resolved", "docs/server/architecture.md")


def fingerprint():
    files = [ROOT / path for path in INPUT_FILES]
    for tree in INPUT_ROOTS:
        for directory, subdirs, names in os.walk(ROOT / tree):
            subdirs[:] = [name for name in subdirs if name not in {
                ".build", ".git", ".swiftpm", "__pycache__", "target",
            }]
            files.extend(Path(directory) / name for name in names)
    digest = sha256()
    for path in sorted(files):
        name = os.fsencode(path.relative_to(ROOT))
        digest.update(len(name).to_bytes(8, "big"))
        digest.update(name)
        digest.update(sha256(path.read_bytes()).digest())
    return digest.hexdigest()


def run(label, args, timeout, env=None):
    start = monotonic()
    with subprocess.Popen(
        args, cwd=ROOT / "server", env=env, stdout=subprocess.PIPE, start_new_session=True,
    ) as process:
        try:
            output, _ = process.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.communicate()
            raise
        finally:
            print(f"{label} took {monotonic() - start:.2f}s", file=sys.stderr)
        if process.returncode:
            raise subprocess.CalledProcessError(process.returncode, args, output=output)
    return output


def main():
    env = os.environ.copy()
    env.setdefault("CARGO_TARGET_DIR", str(ROOT / "server/target/lane-quality"))
    env.setdefault("CARGO_BUILD_JOBS", "4")
    env["CARGO_NET_OFFLINE"] = "true"
    prior = fingerprint()
    installed = set(run("rustup target list", ["rustup", "target", "list", "--installed"], 30).decode().splitlines())
    flags = []
    for target in LINUX_TARGETS:
        if target in installed:
            flags.extend(("--clippy-target", target))
        else:
            print(f"Linux inventory pending for {target}: target is not installed", file=sys.stderr)
    try:
        inventory = run(
            "compiler inventory",
            ["nice", "-n", "10", "sh", "scripts/check-quality.sh", "--emit-baseline",
             "--clippy-assembled", *flags],
            1800, env,
        )
    except subprocess.CalledProcessError as error:
        sys.stderr.buffer.write(error.output)
        raise
    if fingerprint() != prior:
        raise SystemExit("project inputs changed during inventory collection")
    print(f"inventory input SHA-256 {prior}", file=sys.stderr)
    sys.stdout.buffer.write(inventory)


if __name__ == "__main__":
    main()
