"""Trusted launcher for one locally installed signed service payload."""
import argparse
import grp
import hashlib
import json
import os
import platform
import pwd
import re
import sys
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


def check_guard_identity():
    for lookup in (pwd.getpwuid, grp.getgrgid):
        try:
            lookup(4014)
        except KeyError:
            continue
        raise ValueError("host already assigns the guard identity")


def preflight(action):
    if os.geteuid() or platform.machine() != "x86_64" or platform.system() != "Linux":
        raise ValueError("requires the Linux x86-64 installer")
    trusted([TRUST, *TRUST.parents, BUNDLE, *BUNDLE.parents, *BUNDLE.rglob("*")])
    verify_bundle(BUNDLE, TRUST)
    if action == "stop":
        return
    check_guard_identity()
    if shutil.disk_usage("/var/lib").free < 4 * 1024 ** 3:
        raise ValueError("insufficient storage")
    for port in (18443, 18444):
        with socket.socket() as check:
            check.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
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


def socket_unit(name, port, properties, command):
    options = ["NoNewPrivileges=yes", "ProtectSystem=strict", "ProtectHome=yes",
               "PrivateTmp=yes", *properties]
    subprocess.run(["systemd-run", "--collect", "--unit=checklist-local-" + name,
                    f"--socket-property=ListenStream=127.0.0.1:{port}",
                    *("--property=" + opt for opt in options), *command], env=ENV, check=True)


def open_ingress():
    namespace = subprocess.check_output(
        ["docker", "inspect", "-f", "{{.NetworkSettings.SandboxKey}}",
         "checklist-local-installation-1"], env=ENV, text=True).strip()
    if not re.fullmatch(r"/(?:var/)?run/docker/netns/[a-f0-9]+", namespace):
        raise ValueError("missing isolated network namespace")
    socket_unit("api", 18443, ["DynamicUser=yes", "CapabilityBoundingSet=", "NetworkNamespacePath=" + namespace],
                ["/usr/lib/systemd/systemd-socket-proxyd", "127.0.0.1:18443"])
    handoff = STATE / "private/state/handoff"
    socket_unit("edge", 18444, ["PrivateNetwork=yes",
                               "CapabilityBoundingSet=CAP_SETUID CAP_SETGID CAP_SETPCAP",
                               "RestrictAddressFamilies=AF_UNIX",
                               f"BindReadOnlyPaths={handoff}:/run/checklist-guard"],
                ["/usr/bin/setpriv", "--reuid=4014", "--regid=4014", "--clear-groups",
                 "--no-new-privs", "--bounding-set=-all", BUNDLE / "checklist-guard", "--activated"])
    # These modules have just been verified against the release key.
    sys.path.insert(0, str(BUNDLE / "source"))
    from client import connect
    from provision import verify
    from services import wait
    public = STATE / "public"
    doc = verify(public, (public / "pin").read_text())
    wait(lambda: connect(doc, "api"))
    wait(lambda: connect(doc, "edge"))


def close_ingress():
    for kind in ("socket", "service"):
        for role in ("api", "edge"):
            unit = f"checklist-local-{role}.{kind}"
            state = subprocess.check_output(["systemctl", "show", "-p", "LoadState",
                                             "--value", unit], env=ENV, text=True).strip()
            if state != "not-found":
                subprocess.run(["systemctl", "stop", unit], env=ENV, check=True)


def operate(action):
    cmd = ["docker", "compose", "--env-file", "/dev/null", "-f", BUNDLE / "compose.yaml"]
    env = dict(ENV, LOCAL_ACTION=action)
    preflight(action)
    if action == "stop":
        close_ingress()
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
        open_ingress()
    except BaseException:
        try:
            close_ingress()
        finally:
            subprocess.run([*cmd, "stop"], env=env, check=True)
        raise


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("action", choices=("new", "start", "stop"))
    operate(parser.parse_args().action)
