"""Keep the desktop release identical to the reviewed, content-addressed web package."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import sys
import time

PACKAGE = Path(__file__).resolve().parents[1]
MANIFEST = "asset-manifest.json"


def reviewed():
    digest = (PACKAGE / "Bundle/WebApp.sha256").read_text().strip()
    if not re.fullmatch("[0-9a-f]{64}", digest):
        raise ValueError("Invalid reviewed web release digest")
    return digest


def content(path):
    if not stat.S_ISREG(path.lstat().st_mode) or path.stat().st_size > 32 * 1024 * 1024:
        raise ValueError(f"Invalid web file {path.name}")
    return path.read_bytes()


def verify(root):
    if not stat.S_ISDIR(root.lstat().st_mode):
        raise ValueError("Expected a web release directory")
    manifest = content(root / MANIFEST)
    if hashlib.sha256(manifest).hexdigest() != reviewed():
        raise ValueError("The web release differs from the reviewed build")
    names = {MANIFEST}
    for entry in json.loads(manifest)["files"]:
        name = entry["path"]
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}", name) or name in names or ".." in name:
            raise ValueError("Unsafe web asset name")
        names.add(name)
        data = content(root / name)
        if len(data) != entry["bytes"] or hashlib.sha256(data).hexdigest() != entry["sha256"]:
            raise ValueError(f"Web asset changed: {name}")
    if names != set(os.listdir(root)):
        raise ValueError("Unexpected files in the web release")
    return len(names) - 1


def verify_desktop(root):
    count = verify(root)
    required = {"desktop-adapter.js", "host.js", "index.html", "main.js",
                "checklist_web_core.js", "checklist_web_core_bg.wasm"}
    if not required.issubset(os.listdir(root)):
        raise ValueError("Missing desktop entry point or shared Wasm core")
    if not content(root / "checklist_web_core_bg.wasm").startswith(b"\0asm\x01\0\0\0"):
        raise ValueError("Invalid shared Wasm core")
    return count


def copy_release(source, destination):
    started = time.monotonic()
    verify(source)
    shutil.copytree(source, destination, symlinks=True)
    count = verify(destination)
    print(f"Copied and verified {count} web assets in {time.monotonic() - started:.3f} s")
    return reviewed()


def stage(resources):
    source = Path(os.environ.get("CHECKLIST_WEB_APP_DIR", PACKAGE / "WebApp"))
    return copy_release(source, resources / "WebApp")


if __name__ == "__main__":
    if len(sys.argv) == 2:
        verify(Path(sys.argv[1]))
    else:
        copy_release(Path(sys.argv[1]), Path(sys.argv[2]))
