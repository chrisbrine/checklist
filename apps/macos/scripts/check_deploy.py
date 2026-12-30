"""Validate the actual desktop inputs and run packaging tests on every upload."""
import argparse
from pathlib import Path
import subprocess
import sys

from affected_checks import affected_tests
from stage import PACKAGE, ROOT, sources
from web_assets import verify_desktop


def check_inputs(root):
    paths = ("apps/desktop/Cargo.lock", "apps/desktop/src/main.rs", "apps/macos/Package.swift",
             "apps/macos/Bridge/Owner.swift", "apps/macos/Bridge/Recovery.swift",
             "apps/macos/Sources/ChecklistTransport/PrivateFileStore.swift",
             "apps/macos/Sources/ChecklistQuickCapture/QuickCaptureShortcut.swift",
             "apps/macos/Bundle/WebApp.sha256", "scripts/release/test_vectors.json")
    for name in paths:
        path = root / name
        if not affected_tests([name]) or path.is_symlink() or not path.is_file():
            raise ValueError(f"Missing or unsafe desktop input {name}")


def check():
    check_inputs(ROOT)
    before = sources()
    verify_desktop(PACKAGE / "WebApp")
    subprocess.run([sys.executable, "-B", "-m", "unittest", "discover", "-s", "scripts", "-p", "test_*.py"],
                   check=True, cwd=PACKAGE)
    if before != sources():
        raise ValueError("Desktop inputs changed during qualification")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check-only", action="store_true")
    parser.parse_args()
    check()
