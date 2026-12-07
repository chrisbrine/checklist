"""Exercise the S5 runner boundary without a Docker daemon."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import nullcontext
from io import BytesIO, StringIO
import os
from pathlib import Path
import socket
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
import unittest
from unittest.mock import Mock, patch

from evidence import Refusal, canonical, decode
import s5_durability as s5


RUN = "12345678-1234-1234-1234-123456789abc-2"
ATTEMPT = "attempt-12345678-1234-1234-1234-123456789abc"
BUCKET = "a" * 64
OLD = "b" * 64
NEW = "c" * 64
POSTGRES = "d" * 64
IMAGE = "sha256:" + "e" * 64


def connect_to_host(peer, path):
    expires = time.monotonic() + 5
    while True:
        try:
            peer.connect(path)
            return
        except (FileNotFoundError, ConnectionRefusedError):
            if time.monotonic() >= expires:
                raise
            time.sleep(0.01)


class S5Durability(unittest.TestCase):
    def test_isolated_worker_and_retry_use_the_same_fixture_scope(self):
        base = RUN.rsplit("-", 1)[0]
        for suffix in ("s5", "s5-retry"):
            run = f"{base}-{suffix}"
            (s5.ROOT / run).mkdir()
            fixture = s5.Fixture(run, "2", POSTGRES, IMAGE)
            self.assertEqual(fixture.name, "checklist-gates-" + run)
            self.assertEqual(fixture.work, s5.ROOT / run)
        with self.assertRaises(Refusal):
            s5.Fixture(base + "-s6", "2", POSTGRES, IMAGE)

    def setUp(self):
        temporary = self.enterContext(TemporaryDirectory(dir="/tmp"))
        root = Path(temporary).resolve()
        (root / RUN).mkdir()
        self.enterContext(patch.object(s5, "ROOT", root))
        self.fixture = s5.Fixture(RUN, "2", POSTGRES, IMAGE)

    def inspected(self):
        fixture = self.fixture
        mounts = [dict(zip(("Destination", "Source", "Type", "RW"), row, strict=True)) for row in fixture.mounts]
        return {"id": OLD, "pid": 4, "name": "/" + fixture.name + "-garage", "image": IMAGE,
                "network": fixture.network, "logging": "off", "path": "/garage", "args": ["server"],
                "labels": fixture.labels, "mounts": mounts}

    def test_observation_pins_name_labels_image_namespace_and_disposable_mounts(self):
        current = self.inspected()
        mutations = ({"name": "/checklist-garage-1"}, {"image": "sha256:" + OLD}, {"network": "host"},
                     {"labels": {}}, {"mounts": current["mounts"][:-1]}, {"logging": ""})
        with patch.object(s5, "docker", return_value=canonical(current)) as docker:
            self.assertEqual(self.fixture.inspect(), current)
            self.assertEqual(docker.call_args.args[-1], self.fixture.name + "-garage")
            for change in mutations:
                with self.subTest(change=change), self.assertRaises(Refusal):
                    docker.return_value = canonical(current | change)
                    self.fixture.inspect()

    def test_recreation_requires_a_new_container_and_process_and_keeps_private_binds(self):
        old = self.inspected()
        new = old | {"id": NEW, "pid": 5}
        self.fixture.inspect = Mock(side_effect=[old, new, old, old])
        self.fixture.open_storage = Mock(side_effect=lambda *_, **__: nullcontext(("checked", [])))
        with (patch.object(s5, "docker", side_effect=[b"", b"", (NEW + "\n").encode(), b""] * 2) as docker,
              patch.object(s5, "process_generation", side_effect=[[4, 80], [5, 81], [4, 80], [4, 80]]),
              patch.object(s5, "wait_for_removal") as retired, patch.object(s5, "wait_for_garage") as ready):
            self.assertEqual(self.fixture.recreate(), (new, [5, 81], "checked"))
            docker.assert_any_call("stop", "-t", "5", OLD)
            docker.assert_any_call("start", NEW)
            retired.assert_called_once_with(OLD)
            ready.assert_called_once_with(NEW)
            created = docker.call_args_list[2].args
            self.assertIn("org.checklist.test=1", created)
            self.assertIn(f"type=bind,src={self.fixture.storage},dst=/var/lib/garage", created)
            self.assertIn(f"container:{POSTGRES}", created)
            self.assertFalse(any("/var/run/docker.sock" in item for item in created))
            with self.assertRaisesRegex(Refusal, "did not replace"):
                self.fixture.recreate()

    def test_relay_carries_one_header_and_five_receipts_on_the_private_socket(self):
        def exchange(listener):
            peer, _ = listener.accept()
            with peer:
                peer.settimeout(5)
                with peer.makefile("rb") as request:
                    self.assertEqual(s5.header(request), (ATTEMPT, BUCKET))
                    peer.sendall(b"preflight\n")
                    for phase in s5.PHASES:
                        self.assertEqual(request.readline(64), phase)
                        peer.sendall(phase)

        path = str(self.fixture.work / s5.SOCKET_NAME)
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener, ThreadPoolExecutor() as worker:
            listener.settimeout(5)
            listener.bind(path)
            listener.listen(1)
            result = worker.submit(exchange, listener)
            process = subprocess.run(
                [sys.executable, "-IB", str(Path(s5.__file__)), "relay", path],
                env=os.environ | {"MOVE_VERIFY_ATTEMPT": ATTEMPT, "MOVE_VERIFY_GARAGE_BUCKET_ID": BUCKET},
                input=b"".join(s5.PHASES), capture_output=True, timeout=8,
            )
            result.result(timeout=5)
        self.assertEqual(process.returncode, 0, process.stderr)
        self.assertEqual(process.stdout, b"preflight\n" + b"".join(s5.PHASES))

    def test_teardown_marker_prevents_replacement_creation(self):
        self.fixture.inspect = Mock(return_value=self.inspected())
        self.fixture.open_storage = Mock(return_value=nullcontext(("checked", [])))
        self.fixture.stopping = Mock(side_effect=[False, True])
        with (patch.object(s5, "docker", return_value=b"") as docker,
              patch.object(s5, "process_generation", return_value=[4, 80]),
              patch.object(s5, "wait_for_removal"), self.assertRaisesRegex(Refusal, "gate is stopping")):
            self.fixture.recreate()
        self.assertEqual([operation.args[0] for operation in docker.call_args_list], ["logs", "stop"])

    def test_host_accepts_a_fresh_attempt_after_a_disconnect(self):
        next_attempt = "attempt-12345678-1234-1234-1234-123456789abd"
        path = str(self.fixture.work / s5.SOCKET_NAME)

        def observe(_fixture, attempt, bucket, request, reply):
            s5.serve_receipts(lambda: None, attempt, bucket, {}, [], current={},
                              request=request, reply=reply)

        with (ThreadPoolExecutor() as worker, patch.object(s5, "observe", side_effect=observe),
              patch("garage_durability.check_paths"), patch.object(s5.sys, "stderr", StringIO())):
            host = worker.submit(s5.host, self.fixture)
            try:
                with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as peer:
                    peer.settimeout(5)
                    connect_to_host(peer, path)
                    peer.sendall(canonical([ATTEMPT, BUCKET]) + b"\n")
                    with peer.makefile("rb") as replies:
                        self.assertEqual(decode(replies.readline())["attempt"], ATTEMPT)
                with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as peer:
                    peer.settimeout(5)
                    peer.connect(path)
                    peer.sendall(canonical([next_attempt, NEW]) + b"\n" + b"".join(s5.PHASES))
                    with peer.makefile("rb") as replies:
                        phases = [decode(line) for line in replies]
                self.assertEqual([proof["phase"] for proof in phases],
                                 ["preflight", *(p.decode().strip() for p in s5.PHASES)])
                self.assertTrue(all((proof["attempt"], proof["bucket_id"]) == (next_attempt, NEW) for proof in phases))
            finally:
                (self.fixture.work / s5.STOP_NAME).touch()
            host.result(timeout=5)

    def test_header_refuses_wrong_scope_and_incomplete_message(self):
        for data in (canonical([ATTEMPT, BUCKET]), canonical(["production", BUCKET]) + b"\n",
                     canonical([ATTEMPT, "bad-bucket"]) + b"\n",
                     canonical({"attempt": ATTEMPT, "bucket": BUCKET}) + b"\n"):
            with self.subTest(data=data), self.assertRaises(Refusal):
                s5.header(BytesIO(data))
