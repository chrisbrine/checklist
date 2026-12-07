"""Prove durability of the disposable S5 Garage from the leased gate host."""

from contextlib import ExitStack
from functools import partial
import os
from pathlib import Path
import re
import select
import socket
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "src/move_verify"))

from evidence import Refusal, canonical, decode, exact, require
from garage_durability import (HASH, PHASES, docker, open_storage_paths, process_generation, require_bucket,
                               require_local_storage_files, serve_receipts)


ROOT = Path("/srv/scratch/checklist-gates/runs")
UUID_TEXT = r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}"
RUN = re.compile(UUID_TEXT + r"-(?:s5|[1-4])(?:-retry)?")
ATTEMPT = re.compile("attempt-" + UUID_TEXT)
SOCKET_NAME = "s5-garage.sock"
STOP_NAME = "s5-garage.stop"
TOKEN_PATH = "/run/checklist-gate-garage-admin"


class Fixture:
    def __init__(self, run, slot, postgres, image):
        require(RUN.fullmatch(run) and slot in {"1", "2", "3", "4"} and HASH.fullmatch(postgres)
                and image.startswith("sha256:") and HASH.fullmatch(image[7:]), "invalid S5 gate identity")
        self.run = run
        self.slot = slot
        self.name = "checklist-gates-" + run
        self.network = "container:" + postgres
        self.image = image
        self.work = ROOT / run
        require(self.work.resolve(strict=True) == self.work, "S5 gate directory was redirected")
        self.config = self.work / "garage.toml"
        self.storage = ROOT / (run + "-s5") / "scratch/garage"
        self.token = self.work / "garage-admin-token"
        self.labels = {"org.checklist.test": "1", "com.docker.compose.project": self.name,
                       "checklist.service-gates.run": self.name, "checklist.service-gates.slot": slot}
        self.mounts = [["/etc/garage.toml", str(self.config), "bind", False],
                       [TOKEN_PATH, str(self.token), "bind", False],
                       ["/var/lib/garage", str(self.storage), "bind", True]]
        self.open_storage = partial(open_storage_paths, host_config=self.config, host_storage=self.storage)

    def stopping(self):
        return (self.work / STOP_NAME).exists()

    def inspect(self):
        fields = ('{"id":{{json .Id}},"pid":{{.State.Pid}},"image":{{json .Image}},'
                  '"name":{{json .Name}},"path":{{json .Path}},"args":{{json .Args}},'
                  '"labels":{{json .Config.Labels}},"network":{{json .HostConfig.NetworkMode}},'
                  '"mounts":{{json .Mounts}},"logging":"{{range .Config.Env}}'
                  '{{if eq . "RUST_LOG=off"}}off{{end}}{{end}}"}')
        container = decode(docker("inspect", "--type", "container", "--format", fields, self.name + "-garage"))
        require(container["name"] == "/" + self.name + "-garage" and container["pid"] > 0
                and HASH.fullmatch(container["id"]) and container["image"] == self.image
                and container["network"] == self.network and container["logging"] == "off"
                and container["path"] == "/garage" and container["args"] == ["server"]
                and all(container["labels"].get(key) == value for key, value in self.labels.items()),
                "Garage does not belong to the leased S5 slot")
        mounts = [[entry[key] for key in ("Destination", "Source", "Type", "RW")]
                  for entry in container["mounts"]]
        require(exact(sorted(mounts), sorted(self.mounts)), "S5 Garage mounts differ from its private gate paths")
        return container

    def create(self):
        args = ["create", "--rm", "--pull", "never", "--memory", "512m", "--memory-swap", "512m",
                "--name", self.name + "-garage", "--network", self.network, "-e", "RUST_LOG=off",
                "-e", "GARAGE_RPC_SECRET=" + f"{1:064x}"]
        for name, value in self.labels.items():
            args += ["--label", f"{name}={value}"]
        for target, source, _, writable in self.mounts:
            bind = f"type=bind,src={source},dst={target}"
            args += ["--mount", bind if writable else bind + ",readonly"]
        return docker(*args, self.image, "/garage", "server").strip().decode("ascii")

    def recreate(self):
        require(not self.stopping(), "S5 gate is stopping")
        original = self.inspect()
        previous = process_generation(original["pid"])
        with self.open_storage(original, require_handles=False) as (checked, _):
            logs = docker("logs", "--", original["id"], merge_stderr=True)
            require(not re.search(rb"x(-|%2d)amz(-|%2d)signature", logs, re.I),
                    "S5 Garage output included a request signature")
            docker("stop", "-t", "5", original["id"])
        wait_for_removal(original["id"])
        require(not self.stopping(), "S5 gate is stopping")
        created = self.create()
        require(HASH.fullmatch(created), "S5 Garage returned an invalid replacement identity")
        require(not self.stopping(), "S5 gate is stopping")
        docker("start", created)
        wait_for_garage(created)
        current = self.inspect()
        generation = process_generation(current["pid"])
        require(current["id"] == created and created != original["id"] and previous != generation,
                "S5 Garage recreation did not replace the checked container and process")
        return current, generation, checked


def wait_for_removal(container):
    expires = time.monotonic() + 10
    while docker("ps", "-aq", "--no-trunc", "--filter", f"id={container}", timeout=3).strip():
        require(time.monotonic() < expires, "old S5 Garage container did not leave the slot")
        time.sleep(0.2)


def wait_for_garage(container):
    expires = time.monotonic() + 30
    while True:
        try:
            docker("exec", container, "/garage", "health", "--quiet", timeout=3)
            return
        except subprocess.SubprocessError:
            require(time.monotonic() < expires, "S5 Garage did not become ready after recreation")
            time.sleep(0.2)


def observe(fixture, attempt, bucket, request, reply):
    current, generation, checked = fixture.recreate()
    with ExitStack() as resources:
        pidfd = os.pidfd_open(current["pid"])
        resources.callback(os.close, pidfd)
        poll = select.poll()
        poll.register(pidfd, select.POLLIN)

        def check():
            require(not fixture.stopping(), "S5 gate is stopping")
            require(exact(fixture.inspect(), current) and process_generation(current["pid"]) == generation
                    and not poll.poll(0), "S5 Garage changed after recreation")

        check()
        storage, paths = resources.enter_context(fixture.open_storage(current))
        require(exact(storage, checked), "S5 Garage write configuration changed at recreation")
        node = require_bucket(current["id"], bucket)
        for fd, _, _ in paths:
            require_local_storage_files(fd)
        deployment = storage | {"node": node, "container": current["id"], "process": generation}
        serve_receipts(check, attempt, bucket, deployment, paths, current=current,
                       open_current=fixture.open_storage, request=request, reply=reply)


def header(request):
    data = request.readline(160)
    require(data.endswith(b"\n"), "invalid S5 Garage request")
    values = decode(data)
    require(type(values) is list and len(values) == 2 and all(type(value) is str for value in values),
            "invalid S5 Garage request")
    attempt, bucket = values
    require(ATTEMPT.fullmatch(attempt) and HASH.fullmatch(bucket), "invalid S5 Garage attempt or bucket")
    return attempt, bucket


def host(fixture):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
        listener.settimeout(1)
        old_mask = os.umask(0o177)
        try:
            listener.bind(str(fixture.work / SOCKET_NAME))
        finally:
            os.umask(old_mask)
        listener.listen(1)
        expires = time.monotonic() + 900
        while (peer := accept_gate(listener, fixture, expires)) is not None:
            serve_peer(fixture, peer)


def serve_peer(fixture, peer):
    with peer:
        peer.settimeout(120)
        try:
            with peer.makefile("rb") as request, peer.makefile("w", encoding="ascii") as reply:
                observe(fixture, *header(request), request, reply)
        except (Refusal, OSError, ValueError, subprocess.SubprocessError) as error:
            detail = str(error) if isinstance(error, Refusal) else type(error).__name__
            print(f"S5 Garage attempt: {detail}", file=sys.stderr)


def accept_gate(listener, fixture, expires):
    while not fixture.stopping() and time.monotonic() < expires:
        try:
            return listener.accept()[0]
        except TimeoutError:
            pass
    return None


def relay(path):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as peer:
        peer.settimeout(120)
        peer.connect(path)
        peer.sendall(canonical([os.environ["MOVE_VERIFY_ATTEMPT"], os.environ["MOVE_VERIFY_GARAGE_BUCKET_ID"]]) + b"\n")
        with peer.makefile("rb") as replies:
            for phase in (b"", *PHASES):
                if phase:
                    require(sys.stdin.buffer.readline(64) == phase, "unexpected S5 Garage phase")
                    peer.sendall(phase)
                reply = replies.readline(65537)
                require(len(reply) <= 65536 and reply.endswith(b"\n"), "S5 Garage did not return a full receipt")
                sys.stdout.buffer.write(reply)
                sys.stdout.buffer.flush()
            require(replies.read(1) == b"", "unexpected trailing S5 Garage output")


if __name__ == "__main__":
    try:
        if sys.argv[1] == "host":
            host(Fixture(*sys.argv[2:]))
        else:
            require(sys.argv[1] == "relay" and len(sys.argv) == 3, "invalid S5 Garage helper arguments")
            relay(sys.argv[2])
    except Exception as error:
        print(str(error) if isinstance(error, Refusal) else type(error).__name__, file=sys.stderr)
        sys.exit(1)
