import json
import socket
import subprocess
import sys
from pathlib import Path
from unittest.mock import patch

from channel_client import REPO, manifest
from bundles import SERVER
from storage import lease
from test_support import SignedCase


class Switch(SignedCase):
    def test_server_gates_one_pointer_and_retirement(self):
        self.host(manifest.LINUX)
        self.assertEqual(self.tick()["status"], "updated")
        self.assertIn("--require-web", self.commands[0])
        self.assertTrue(self.commands[0][2].endswith("check-preparation.py"))
        self.assertEqual(self.log.read_text().split(), [
            "preflight", "fence", "backup", "migrate", "answers", "schema",
            "stop", "start", "health", "resume"])
        active = self.layout.previous()
        for name in SERVER:
            self.assertEqual((active / name).read_bytes(), (self.stage / "server-bundle/linux-amd64" / name).read_bytes())
        self.assertTrue((active / "web-bundle/asset-manifest.json").is_file())
        self.assertTrue(list(self.layout.trash.glob("*release-old/checklist")))
        self.assertEqual(self.floor(), 6)

    def test_failed_gates_restore_and_retry(self):
        self.host(manifest.LINUX)
        for action in ("preflight", "backup", "migrate", "answers", "health"):
            with self.subTest(action=action):
                self.fail.write_text(action)
                with self.assertRaises(subprocess.CalledProcessError):
                    self.tick()
                self.unchanged()
        self.assertEqual(self.log.read_text().split()[-5:], ["stop", "rollback", "start", "restored", "resume"])
        self.fail.write_text("")
        self.assertEqual(self.tick()["status"], "updated")

    def test_schema_blocks_server_and_clients(self):
        for target in (manifest.LINUX, manifest.STATIC, manifest.WINDOWS):
            self.host(target)
            self.schema.write_text("070268")
            with self.assertRaisesRegex(ValueError, "schema"):
                self.tick()
            self.unchanged()
            self.assertNotIn("stop", self.log.read_text().split())

    def test_linux_active_socket_and_guard_lock(self):
        with socket.socket(socket.AF_UNIX) as listener, socket.socket(socket.AF_UNIX) as caller:
            listener.bind(self.config["sockets"][0])
            listener.listen()
            caller.connect(self.config["sockets"][0])
            peer, _ = listener.accept()
            with peer:
                self.assertEqual(self.tick()["status"], "deferred")
        (self.layout.root / ".sessions.lock").touch()
        with lease(self.layout.root / ".sessions.lock", shared=True):
            self.assertEqual(self.tick()["status"], "deferred")
        self.fail.write_text("fence")
        self.assertEqual(self.tick()["status"], "deferred")
        self.assertFalse(any(row[0] == "systemctl" for row in self.commands))
        self.unchanged()
        self.fail.write_text("")
        self.assertEqual(self.tick()["status"], "updated")
        self.assertTrue(any(row[-1] == "--version" for row in self.commands))
        self.assertTrue(any(row[-1] == "--help" for row in self.commands))

    def test_linux_failed_start_restores_old_broker(self):
        attempts = []

        def run(args, **kwargs):
            if args[:2] == ["systemctl", "start"]:
                attempts.append(self.layout.previous().name)
                if len(attempts) == 1:
                    raise RuntimeError("startup failed")
            return self.command(args, **kwargs)

        with patch("host.run", run), self.assertRaisesRegex(RuntimeError, "startup failed"):
            self.tick()
        self.assertEqual(len(attempts), 2)
        self.assertEqual(attempts[1], "release-old")
        self.unchanged()

    def test_interrupted_recovery_retains_state_until_retry(self):
        self.fail.write_text("health rollback")
        with self.assertRaises(subprocess.CalledProcessError):
            self.tick()
        self.assertIn("pending", self.state())
        self.assertEqual(self.floor(), 0)
        self.fail.write_text("")
        self.files.clear()
        with self.assertRaises(ValueError):
            self.tick()
        self.unchanged()

    def test_mac_signed_supervisor_launch_and_rollback(self):
        self.host(manifest.DARWIN)
        sys.path.insert(0, str(REPO / "deploy/clients/macos"))
        self.fail.write_text("health")
        with patch("mac_host_security.verify_codesign") as sign, patch("host.subprocess.run", wraps=subprocess.run) as run:
            # Delegate hooks to their actual child process, simulate launchd only.
            original = run._mock_wraps
            run.side_effect = lambda args, **kw: (subprocess.CompletedProcess(args, 0) if args[0] == "/bin/launchctl"
                                                  else original(args, **kw))
            with self.assertRaises(subprocess.CalledProcessError):
                self.tick()
            sign.assert_called_once()
        self.unchanged()
        actions = [args[1] for args in self.commands if args[0] == "/bin/launchctl"]
        self.assertEqual(actions, ["bootout", "bootstrap", "print"] * 2)

    def test_gate_cannot_replace_signed_files(self):
        self.host(manifest.LINUX)
        self.hook.write_text(self.hook.read_text() + """
if action == 'answers':
    (pathlib.Path(sys.argv[2]) / 'web-bundle/main.js').write_bytes(b'bad')
""")
        with self.assertRaisesRegex(ValueError, "staged contents changed"):
            self.tick()
        self.unchanged()

    def test_missing_or_damaged_state_never_resets_floor(self):
        self.layout.state.rename(self.layout.root / "saved")
        with self.assertRaises(ValueError):
            self.tick()
        self.layout.state.write_text(json.dumps({"target": manifest.STATIC, "floors": {}}))
        with self.assertRaises(KeyError):
            self.tick()
        self.assertFalse(self.http.requests)


class Windows(SignedCase):
    def setUp(self):
        super().setUp()
        self.host(manifest.WINDOWS)

    def test_locked_first_or_second_exe_defers_without_partial_install(self):
        original = Path.replace
        for name in ("checklist.exe", "checklist-relay.exe"):
            def replace(path, target):
                if path.name == name and path.parent.name.startswith("release-"):
                    error = PermissionError("sharing violation")
                    error.winerror = 32
                    raise error
                return original(path, target)
            with self.subTest(name=name), patch.object(Path, "replace", replace):
                self.assertEqual(self.tick()["status"], "deferred")
                self.unchanged()
        self.assertEqual(self.tick()["status"], "updated")
        for name in ("checklist.exe", "checklist-relay.exe"):
            self.assertTrue((self.layout.root / name).read_bytes().startswith(b"MZ"))
            self.assertTrue(list(self.layout.trash.glob("*/" + name + ".old")))

    def test_windows_tasklist_and_failed_binary_probe(self):
        with patch("host.run", lambda args, **kw: b'"Checklist.EXE","1"' if args[0] == "tasklist.exe"
                   else self.command(args, **kw)):
            self.assertEqual(self.tick()["status"], "deferred")
        self.unchanged()

        def run(args, **kwargs):
            if args[-1] == "--help" and Path(args[0]).read_bytes() != b"previous":
                raise RuntimeError("bad relay")
            return self.command(args, **kwargs)

        with patch("host.run", run), self.assertRaisesRegex(RuntimeError, "bad relay"):
            self.tick()
        self.unchanged()
