"""Trusted launcher for one locally installed signed service payload."""
import argparse
import hashlib
import json
import os
import platform
import shutil
import socket
import subprocess
from pathlib import Path

BUNDLE = Path("/opt/checklist-local")
STATE = Path("/var/lib/checklist-local")
TRUST = Path("/etc/checklist-local/release.pub")
ENV = {"PATH": "/usr/bin:/bin", "HOME": "/root", "DOCKER_HOST": "unix:///var/run/docker.sock"}


def verify_bundle(bundle, trust):
    subprocess.run(["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-inkey", trust,
                    "-in", bundle / "manifest", "-sigfile", bundle / "signature"],
                   check=True, env=ENV, capture_output=True)
    files = json.loads((bundle / "manifest").read_bytes())
    actual = {str(path.relative_to(bundle)) for path in bundle.rglob("*") if path.is_file()}
    if set(files) | {"signature", "manifest"} != actual:
        raise ValueError("unexpected package contents")
    for name, expected in files.items():
        with (bundle / name).open("rb") as stream:
            if hashlib.file_digest(stream, "sha256").hexdigest() != expected:
                raise ValueError("package integrity check failed")


def trusted(items):
    for path in items:
        st = path.lstat()
        if path.is_symlink() or st.st_uid or st.st_mode & 0o022:
            raise ValueError("installation path is not operator controlled")


def preflight(action):
    if os.geteuid() or platform.machine() != "x86_64" or platform.system() != "Linux":
        raise ValueError("requires the Linux x86-64 installer")
    trusted([TRUST, *TRUST.parents, BUNDLE, *BUNDLE.parents, *BUNDLE.rglob("*")])
    verify_bundle(BUNDLE, TRUST)
    if action == "stop":
        return
    if shutil.disk_usage("/var/lib").free < 4 * 1024 ** 3:
        raise ValueError("insufficient storage")
    for port in (18443, 18444):
        with socket.socket() as check:
            check.bind(("127.0.0.1", port))
    if action == "new":
        if STATE.exists():
            raise ValueError("existing state, choose start or recovery")
        subprocess.run(["docker", "image", "load", "-i", BUNDLE / "images.tar"],
                       env=ENV, check=True)
    for line in (BUNDLE / "compose.yaml").read_text().splitlines():
        if "@sha256:" in line:
            subprocess.run(["docker", "image", "inspect", line.split()[-1]], env=ENV,
                           capture_output=True, check=True)


def operate(action):
    cmd = ["docker", "compose", "--env-file", "/dev/null", "-f", BUNDLE / "compose.yaml"]
    env = dict(ENV, LOCAL_ACTION=action)
    preflight(action)
    if action == "stop":
        subprocess.run([*cmd, "stop"], env=env, check=True)
        return
    subprocess.run([*cmd, "config", "--quiet"], env=env, check=True)
    if action == "new":
        STATE.mkdir(mode=0o755)
        (STATE / "private").mkdir(mode=0o700)
        (STATE / "private/state").mkdir(mode=0o700)
        (STATE / "public").mkdir(mode=0o755)
        for directory in (STATE, STATE / "public"):
            directory.chmod(0o755)
    trusted([STATE, *STATE.parents, STATE / "private", STATE / "private/state", STATE / "public"])
    if action == "start" and not (STATE / "public/pin").is_file():
        raise ValueError("incomplete setup, preserve both directories for recovery")
    try:
        subprocess.run([*cmd, "up", "--pull", "never", "--wait", "--wait-timeout", "210"],
                       env=env, check=True)
    except subprocess.CalledProcessError:
        subprocess.run([*cmd, "stop"], env=env, check=True)
        raise


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("action", choices=("new", "start", "stop"))
    operate(parser.parse_args().action)
