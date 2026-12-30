"""Exercise the process and storage boundaries of a poll with signed inputs."""
import json
import os
import socket
import sys
from pathlib import Path
from unittest.mock import patch

from channel_client import REPO, manifest
from session import launch
from stage_release import digest
from storage import Busy, save
from test_support import SignedCase


class Recovery(SignedCase):
    def check_resume_retry(self):
        self.assertEqual(self.state()["pending"]["phase"], "resume_pending")
        self.assertEqual(self.floor(), 0)
        installed = self.layout.previous()
        self.assertNotEqual(installed.name, "release-old")
        before = self.log.read_text()
        self.files.clear()
        self.assertEqual(self.tick()["status"], "updated")
        self.assertEqual(self.log.read_text(), before + "resume\n")
        self.assertEqual(self.layout.previous(), installed)
        self.assertEqual(self.floor(), 6)
        self.assertNotIn("pending", self.state())
        self.assertNotIn("rollback", before)

    def test_failed_final_save_after_admission_does_not_revert(self):
        self.host(manifest.LINUX)

        def write(path, state):
            if "pending" not in state:
                self.assertEqual(self.log.read_text().split()[-1], "resume")
                raise OSError("disk full")
            save(path, state)

        with patch("update.save", write), self.assertRaisesRegex(OSError, "disk full"):
            self.tick()
        self.check_resume_retry()

    def test_interruption_before_resume_retries_only_resume(self):
        self.host(manifest.LINUX)
        with patch("update.resume", side_effect=SystemExit), self.assertRaises(SystemExit):
            self.tick()
        self.assertNotIn("resume", self.log.read_text())
        self.check_resume_retry()

    def test_crash_after_first_executable_blocks_both_launches(self):
        self.host(manifest.WINDOWS)
        real = Path.replace

        def replace(path, target):
            result = real(path, target)
            if path.name == "checklist.exe":
                raise SystemExit("lost process")
            return result

        # A process exit bypasses the normal in-process exception handler.
        with patch.object(Path, "replace", replace), patch("update.recover", side_effect=SystemExit):
            with self.assertRaises(SystemExit):
                self.tick()
        root = self.layout.root
        self.assertTrue((root / "checklist.exe").read_bytes().startswith(b"MZ"))
        self.assertEqual((root / "checklist-relay.exe").read_bytes(), b"previous")
        with patch("session.sys.platform", "win32"), patch("session.subprocess.call") as child:
            for program in ("checklist", "checklist-relay"):
                with self.assertRaisesRegex(Busy, "recovery"):
                    launch(root, program, [])
            child.assert_not_called()
        self.files.clear()
        with self.assertRaises(ValueError):
            self.tick()
        self.unchanged()


class Pennyford(SignedCase):
    def test_signed_archive_installs_extracted_shim_and_checks_broker(self):
        sys.path.insert(0, str(REPO / "deploy/clients/pennyford"))
        import relay
        import release
        root = self.layout.root
        self.enterContext(patch("update.PENNYFORD_LOCK", root / "relay.lock"))
        self.enterContext(patch.multiple(relay.profile, RUN=root, RELEASES=root))
        self.enterContext(patch.object(relay, "SETTINGS", root / "profile.json"))
        self.enterContext(patch.object(release, "protected"))
        self.enterContext(patch.object(relay, "enrolled"))
        self.enterContext(patch.object(relay, "Registry"))
        project = "12345678-1234-4123-b123-123456789012"
        identity = dict(server_id="host", incarnation="1")
        profile = dict(projects={"test": project}, installation=identity, providers=["codex"])
        relay.SETTINGS.write_text(json.dumps(profile))
        previous = self.layout.previous()
        binary = previous / "checklist"
        binary.chmod(0o755)
        release.configure(previous, profile, digest(binary).hex(), None)
        self.config.update(pennyford=True, sockets=list(map(str, relay.sockets())))
        for path in relay.sockets():
            self.enterContext(socket.socket(socket.AF_UNIX)).bind(str(path))
        self.fake_link_owner()
        with patch.object(relay, "command", return_value=b"") as command:
            command.side_effect = [b"", b"", json.dumps(dict(**identity, caller=dict(home_project_id=project))).encode()]
            self.assertEqual(self.tick()["status"], "updated")
            self.assertEqual(command.call_args.args[-1], "connect")
        current = release.active(root)
        self.assertNotEqual(previous, current)
        pin = release.config(current)["shim_sha256"]
        self.assertEqual(pin, digest(current / "checklist").hex())
        self.assertNotEqual(pin, self.doc["artifacts"]["cli"][manifest.STATIC]["sha256"])
        self.assertEqual((current / "checklist.previous").read_bytes(), b"previous")

    def fake_link_owner(self):
        real = Path.lstat

        def owned(path):
            info = list(real(path))
            info[4] = 0
            return os.stat_result(info)

        self.enterContext(patch.object(Path, "lstat", owned))
