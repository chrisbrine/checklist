import io
import os
import plistlib
import socket
import subprocess
import sys
import tarfile
import tempfile
import unittest
import urllib.error
from pathlib import Path
from unittest.mock import Mock, patch

from channel_client import Feed, REPO, manifest
from session import launch
from sockets_ready import generation, wait_ready
from stage_release import extract_tar
from storage import Busy, lease, save
from test_support import SignedCase


class Guards(unittest.TestCase):
    def setUp(self):
        self.root = Path(tempfile.mkdtemp(dir=os.environ["TMPDIR"]))

    def test_redirect_never_forwards_authorization_or_follows_http(self):
        with patch.dict(os.environ, GITEA_TOKEN="test-only"):
            feed = Feed(manifest.PROVIDERS[0])
        for url in ("https://cdn.example.invalid/download", "http://example.invalid"):
            error = urllib.error.HTTPError(feed.base, 302, "redirect", {"Location": url}, io.BytesIO())
            with patch("forge.urllib.request.build_opener") as build:
                send = build.return_value.open
                send.side_effect = [error, OSError("offline")]
                with self.assertRaises((ValueError, OSError)):
                    feed.metadata("channel-testing", "channel-testing.json")
                self.assertTrue(send.call_args_list[0].args[0].has_header("Authorization"))
                self.assertEqual(send.call_count, 2 if url.startswith("https:") else 1)
                if send.call_count == 2:
                    self.assertFalse(send.call_args.args[0].has_header("Authorization"))

    def test_tar_traversal_and_symlink(self):
        stage = self.root / "candidate"
        stage.mkdir()
        for index, name in enumerate(("../escape", "web-bundle/../../escape", "checklist-server")):
            archive = self.root / f"{index}.tar.gz"
            with tarfile.open(archive, "w:gz") as output:
                item = tarfile.TarInfo(name)
                item.size = 1
                if index == 2:
                    item.type = tarfile.SYMTYPE
                    item.linkname = "../escape"
                output.addfile(item, io.BytesIO(b"x"))
            with self.assertRaises(ValueError):
                extract_tar(archive, stage, ("checklist-server",), "web-bundle/")
            self.assertFalse((self.root / "escape").exists())

    def test_real_session_lease_blocks_update_and_concurrent_launch(self):
        lock = self.root / ".sessions.lock"
        lock.touch()
        floors = {s: dict(sequence=0, version=f"0.0.0-{s}.00000000.0") for s in manifest.STREAMS}
        save(self.root / ".channel.json", dict(target=manifest.STATIC, floors=floors))

        def actual(args):
            self.assertEqual(args[-1], "--help")
            with self.assertRaises(Busy), lease(lock):
                self.fail("writer admitted")
            return 0

        with patch("session.subprocess.call", actual), lease(lock, shared=True):
            self.assertEqual(launch(self.root, "checklist", ["--help"]), 0)
        with lease(lock), self.assertRaises(Busy):
            launch(self.root, "checklist", [])

    def test_stale_socket_and_fresh_rebind(self):
        path = str(self.root / "broker")
        with socket.socket(socket.AF_UNIX) as sock:
            sock.bind(path)
            prior = generation([path])
            self.assertTrue(prior)
            with patch("sockets_ready.time.sleep"), self.assertRaises(RuntimeError):
                wait_ready([path], prior)
        Path(path).rename(self.root / "old")
        with socket.socket(socket.AF_UNIX) as sock:
            sock.bind(path)
            wait_ready([path], prior)

    def test_timer_templates_and_windows_gate(self):
        clients = REPO / "deploy/clients"
        plist = plistlib.loads((clients / "macos/com.checklist.channel-update.plist").read_bytes())
        self.assertEqual(plist["StartInterval"], 900)
        self.assertTrue(plist["ProgramArguments"][2].endswith("/deploy/updater/update.py"))
        self.assertIn("OnUnitInactiveSec=15min", (clients / "linux/checklist-update@.timer").read_text())
        schema = self.root / "schema"
        schema.write_text("070269")
        command = [sys.executable, "-IB", clients / "windows/gate.py", schema, "schema",
                   self.root, self.root, self.root / "manifest"]
        self.assertEqual(subprocess.check_output(command).strip(), b"070269")


class AdditionalChecks(SignedCase):
    def test_busy_file_and_update_lock(self):
        self.config["busy_files"] = [str(self.hook)]
        self.assertEqual(self.tick()["status"], "deferred")
        self.unchanged()
        with lease(self.layout.root / ".update.lock"):
            self.assertEqual(self.tick()["status"], "deferred")

    def test_stale_sockets_restore_broker(self):
        self.sockets.side_effect = [RuntimeError("stale socket"), None]
        with self.assertRaisesRegex(RuntimeError, "stale socket"):
            self.tick()
        self.unchanged()

    def test_prep_failure_never_touches_services(self):
        self.host(manifest.LINUX)
        with patch("host.run", Mock(side_effect=RuntimeError("preparation failed"))):
            with self.assertRaisesRegex(RuntimeError, "preparation failed"):
                self.tick()
        self.unchanged()
        self.assertFalse(self.log.exists())
