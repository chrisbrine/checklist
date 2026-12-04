"""Capture only native launch fields from the two published Linux pins."""

import base64
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import selectors
import shutil
import subprocess
import sys
import tarfile
from tempfile import TemporaryFile
import time
from urllib.request import urlopen
from uuid import uuid4


PINS = {
    "claude": (
        "2.1.304",
        "@anthropic-ai/claude-code-linux-x64/-/claude-code-linux-x64-2.1.304.tgz",
        "yZ/zZk3y7e0zbkMs740y9Z+bs40MmWApwM9qHQ8Adis01SycQlyaZnHYhB/+UOeFJcL+hzbiIGCIyuTKyL2U7Q==",
        "package/claude",
    ),
    "codex": (
        "0.166.0-alpha.5.1",
        "@openai/codex/-/codex-0.166.0-alpha.5.1-linux-x64.tgz",
        "kEWhbHuBW7oVcT13kjVxrn3ycK1mxQ/ohEMiTAZhrkZePrs37gVu/XN9M2PMDpr9RY41Rt/+O+Zl5vnNYCM62w==",
        "package/vendor/x86_64-unknown-linux-musl/bin/codex",
    ),
}


def package(root, provider):
    version, name, integrity, file = PINS[provider]
    archive = root / f"{provider}-{version}.tgz"
    digest = hashlib.sha512()
    with urlopen(f"https://registry.npmjs.org/{name}", timeout=20) as response, archive.open("xb") as out:
        size = 0
        while block := response.read(1024 * 1024):
            size += len(block)
            if size > 192 * 1024 * 1024:
                raise RuntimeError("provider archive exceeds fixture limit")
            digest.update(block)
            out.write(block)
    if base64.b64encode(digest.digest()).decode() != integrity:
        raise RuntimeError("provider archive integrity mismatch")
    binary = root / provider
    with tarfile.open(archive, "r:gz") as tar:
        entry = tar.getmember(file)
        if not entry.isfile() or entry.size > 512 * 1024 * 1024:
            raise RuntimeError("unexpected provider package member")
        with tar.extractfile(entry) as contents, binary.open("xb") as out:
            shutil.copyfileobj(contents, out)
    binary.chmod(0o755)
    return binary, version


def reap(child):
    if child.poll() is None:
        child.terminate()
    try:
        return child.wait(timeout=3)
    except subprocess.TimeoutExpired:
        child.kill()
        return child.wait(timeout=3)


@contextmanager
def provider_process(args, workspace, env):
    with TemporaryFile() as stderr, subprocess.Popen(
        args, cwd=workspace, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=stderr,
    ) as child:
        try:
            yield child
        except Exception as error:
            running = child.poll() is None
            status = reap(child)
            fd = stderr.fileno()
            size = os.fstat(fd).st_size
            tail = os.pread(fd, 8192, max(0, size - 8192))
            diagnostic = tail.decode(errors="replace").strip() or "(empty)"
            stopped = " after cleanup" if running else ""
            raise RuntimeError(f"{error}; provider exit status {status}{stopped}; stderr:\n{diagnostic}") from error
        finally:
            reap(child)


class Protocol:
    def __init__(self, child):
        self.child = child
        self.pending = b""

    def send(self, value):
        self.child.stdin.write(json.dumps(value).encode() + b"\n")
        self.child.stdin.flush()

    def wait(self, expected):
        deadline = time.monotonic() + 20
        with selectors.DefaultSelector() as selector:
            selector.register(self.child.stdout, selectors.EVENT_READ)
            while time.monotonic() < deadline:
                while b"\n" in self.pending:
                    line, self.pending = self.pending.split(b"\n", 1)
                    value = json.loads(line)
                    if expected(value):
                        return value
                if not selector.select(max(0, deadline - time.monotonic())):
                    break
                chunk = os.read(self.child.stdout.fileno(), 64 * 1024)
                if not chunk:
                    break
                self.pending += chunk
                if len(self.pending) > 512 * 1024:
                    raise RuntimeError("provider JSON line exceeds fixture limit")
        raise RuntimeError("pinned provider did not return the expected native event")


def codex_observation(wire, workspace, profile, version):
    wire.send({"id": 1, "method": "initialize", "params": {
        "clientInfo": {"name": "checklist-qualification", "version": "1"},
        "capabilities": {"experimentalApi": True},
    }})
    wire.wait(lambda frame: frame.get("id") == 1 and "result" in frame)
    wire.send({"method": "initialized"})
    wire.send({"id": 2, "method": "thread/start", "params": {"cwd": str(workspace), "ephemeral": False}})
    reply = wire.wait(lambda frame: frame.get("id") == 2)
    thread = reply["result"]["thread"]
    fields = ("id", "cwd", "path")
    return {"source": "codex_app_server", "version": version, "request_id": 2,
            "thread_id": thread["id"], "rollout_home": str(profile),
            "reply": {"id": 2, "result": {"thread": {k: thread[k] for k in fields}}}}


def claude_observation(wire, session):
    event = wire.wait(lambda frame: frame.get("type") == "system" and frame.get("subtype") == "init")
    fields = ("type", "subtype", "claude_code_version", "session_id", "cwd")
    return {"source": "claude_stream", "launch_id": session, "event": {k: event[k] for k in fields}}


def capture(root, provider):
    binary, version = package(root, provider)
    workspace = root / f"{provider}-workspace"
    profile = root / f"{provider}-profile"
    workspace.mkdir()
    profile.mkdir()
    # Child-only provider profiles. The runner passes no owner home or provider credential.
    env = {"PATH": "/usr/bin:/bin", "HOME": str(profile)}
    if provider == "claude":
        env.update({
            "CLAUDE_CONFIG_DIR": str(profile),
            "ANTHROPIC_BASE_URL": "http://127.0.0.1:1",
            "ANTHROPIC_API_KEY": "synthetic-fixture",
            "DISABLE_NONESSENTIAL_TRAFFIC": "1",
        })
        session = str(uuid4())
        args = [
            "-p", "--verbose", "--output-format", "stream-json", "--session-id", session,
            "--setting-sources", "", "--no-session-persistence", "Synthetic launch only",
        ]
    else:
        env["CODEX_HOME"] = str(profile)
        args = ["app-server", "--listen", "stdio://"]
    version_text = subprocess.check_output([binary, "--version"], env=env, cwd=workspace, timeout=10)
    if version not in version_text.decode().split():
        raise RuntimeError(f"{provider} binary did not report its pin")
    with provider_process([binary, *args], workspace, env) as child:
        wire = Protocol(child)
        if provider == "claude":
            return claude_observation(wire, session)
        return codex_observation(wire, workspace, profile, version)


if __name__ == "__main__":
    scratch = Path(sys.argv[1]).resolve(strict=True) / f"6a-pins-{uuid4()}"
    scratch.mkdir(mode=0o700)
    for provider in PINS:
        report = capture(scratch, provider)
        print(json.dumps(report), flush=True)
