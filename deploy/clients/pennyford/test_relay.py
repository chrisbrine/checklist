"""Tests use no installed state, credentials, service manager, Docker or network."""

import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, patch

import forward
import profile_config as profile
import release
import relay

IDENTITY = {"server_id": "10000000-0000-4000-8000-000000000001",
            "incarnation": "10000000-0000-4000-8000-000000000002"}
PROJECT = "10000000-0000-4000-8000-000000000003"
SETTINGS = {"capabilities": profile.WORKER, "installation": IDENTITY, "providers": list(profile.PROVIDERS),
            "projects": {"one": PROJECT, "two": "10000000-0000-4000-8000-000000000004"}}


def scratch():
    return Path(tempfile.mkdtemp(dir=os.environ["TMPDIR"]))


class Releases(unittest.TestCase):
    def setUp(self):
        self.root = scratch()
        self.source = self.root / "feed"
        self.service = Mock()
        self.pin = self.publish(b"first")
        self.patch = patch.object(release, "protected")
        self.patch.start()
        self.addCleanup(self.patch.stop)
        real = Path.lstat

        def lstat(path):
            values = list(real(path))
            values[stat.ST_UID] = 0
            return os.stat_result(values)

        self.enterContext(patch.object(Path, "lstat", lstat))

    def publish(self, data):
        incoming = self.root / "incoming"
        incoming.write_bytes(data)
        incoming.chmod(0o755)
        incoming.replace(self.source)
        return hashlib.sha256(data).hexdigest()

    def switch(self, pin):
        return release.switch(self.root, self.source, SETTINGS, pin, self.service)

    def test_sync_preserves_the_running_inode_and_rechecks_after_same_hash_replacement(self):
        self.assertEqual(self.switch(self.pin), "updated")
        first = release.active(self.root)
        self.assertEqual(self.switch(self.pin), "current")
        self.service.restart.assert_called_once()
        self.assertEqual(self.switch(self.publish(b"second")), "updated")
        second = release.active(self.root)
        previous = release.config(second)["previous_shim"]
        self.assertTrue(Path(previous["path"]).samefile(first / "checklist"))
        self.assertEqual(previous["sha256"], self.pin)
        self.assertTrue((second / "checklist").samefile(self.source))
        self.assertEqual(self.switch(self.publish(b"second")), "updated")
        self.assertEqual(self.service.restart.call_count, 3)

    def test_only_configured_queries_reach_a_pinned_executable(self):
        self.switch(self.pin)
        path = release.active(self.root) / "queries"
        self.assertTrue((path / "two").samefile(self.source))
        self.assertFalse((path / "typo").exists())

    def test_interrupted_activation_restores_before_next_check(self):
        self.switch(self.pin)
        saved = release.active(self.root)
        candidate = self.publish(b"next")
        self.service.restart.side_effect = KeyboardInterrupt()
        with self.assertRaises(KeyboardInterrupt):
            self.switch(candidate)
        self.service.restart.side_effect = None
        with self.assertRaises(ValueError):
            self.switch("bad pin")
        self.assertEqual(release.active(self.root), saved)
        self.assertFalse((self.root / "pending").exists())

    def test_partial_sync_and_pin_mismatch_leave_active_release_unmodified(self):
        self.switch(self.pin)
        first = release.active(self.root)
        self.publish(b"incomplete")
        with self.assertRaisesRegex(ValueError, "approved"):
            self.switch(self.pin)
        self.assertEqual(release.active(self.root), first)
        self.service.restart.assert_called_once()

    def test_failed_update_restarts_the_old_service(self):
        self.switch(self.pin)
        self.service.restart.side_effect = [RuntimeError("not ready"), None]
        with self.assertRaisesRegex(RuntimeError, "not ready"):
            self.switch(self.publish(b"second"))
        self.assertEqual(release.config(release.active(self.root))["shim_sha256"], self.pin)
        self.assertEqual(self.service.restart.call_count, 3)

    def test_initial_failure_leaves_no_active_release(self):
        self.service.restart.side_effect = RuntimeError("bad")
        with self.assertRaises(RuntimeError):
            self.switch(self.pin)
        self.assertIsNone(release.active(self.root))
        self.service.stop.assert_called_once()

    def test_executable_and_ownership_checks(self):
        self.source.chmod(0o600)
        with self.assertRaisesRegex(ValueError, "executable"):
            self.switch(self.pin)
        (self.root / "current").symlink_to("../not-a-release")
        with self.assertRaisesRegex(ValueError, "unexpected"):
            release.active(self.root)


class Fleet(unittest.TestCase):
    def test_no_failed_incomplete_or_malformed_receipt_can_be_forwarded(self):
        pin = "a" * 64
        self.assertEqual(forward.approved({"state": "succeeded", "client_sha256": pin}), pin)
        for state in ("running", "failed", "succeeded_web_closed", None):
            self.assertIsNone(forward.approved({"state": state, "client_sha256": pin}))
        for invalid in ("", None, pin + ";whoami", pin.upper()):
            with self.assertRaises(ValueError):
                forward.approved({"state": "succeeded", "client_sha256": invalid})

    def test_root_check_rejects_unsafe_entries(self):
        for mode, owner in ((0o100777, 0), (0o100755, 1000), (0o120755, 0)):
            with self.subTest(mode=mode, owner=owner), self.assertRaises(ValueError):
                with patch.object(Path, "lstat", side_effect=[
                    Mock(st_uid=0, st_mode=0o40755), Mock(st_uid=owner, st_mode=mode)
                ]):
                    release.protected(Path("/client"))

    def test_only_explicit_workspace_bindings_and_distinct_local_issuers(self):
        host = profile.host_config(SETTINGS, Path("/release"), "a" * 64)
        self.assertEqual(len(host["issuers"]), 3)
        for entry in host["issuers"]:
            provider = entry["provider"]
            data = profile.pairing(SETTINGS, provider, host["shim_sha256"])
            self.assertEqual(entry["name"], "pennyford-t3code-" + provider)
            self.assertEqual(entry["name"], data["issuer_id"])
            self.assertEqual(entry["workspaces"], [ws["path"] for ws in data["workspaces"]])
            self.assertEqual(data["installation"], IDENTITY)
            self.assertEqual(entry["codex_shared_app_server"], provider == "codex")
            self.assertEqual(data["workspaces"][0]["project_id"], PROJECT)
            self.assertNotIn("machine_credentials", data)
            self.assertTrue({"work_claim", "task_context", "work_submit",
                             "message_send", "session_inbox"}.issubset(data["capabilities"]))
            self.assertNotIn("full", data["capabilities"])

    def test_no_traversal_symlinks_aliases_or_repeated_workspaces(self):
        root = scratch()
        (root / "one").mkdir()
        (root / "other").symlink_to(root / "one")
        valid = "one=" + PROJECT
        with patch.object(profile, "PROJECTS", root):
            self.assertEqual(profile.projects([valid]), {"one": PROJECT})
            for pairs in ([], [valid, valid], ["other=" + PROJECT], ["one=bad"],
                          ["../one=" + PROJECT], ["a/b=" + PROJECT]):
                with self.assertRaises(ValueError):
                    profile.projects(pairs)

    def test_registration_preserves_other_tools_and_the_file_bind(self):
        root = scratch()
        path = root / "mcp.json"
        path.write_text('{"mcpServers":{"existing":{"command":"keep"}}}')
        inode = path.stat().st_ino
        with patch.object(relay, "KIT", root), patch.object(release, "protected"), \
             patch.object(relay, "registered", side_effect=[False, True, True]), \
             patch.object(relay, "command", return_value=json.dumps(profile.MCP)) as run:
            relay.register()
            relay.register()
        self.assertEqual(path.stat().st_ino, inode)
        self.assertEqual(json.loads(path.read_bytes())["mcpServers"]["existing"], {"command": "keep"})
        self.assertEqual(sum("sync-mcp" in call.args for call in run.call_args_list), 1)
        with self.assertRaises(ValueError):
            relay.merge_mcp({"mcpServers": {"checklist": {"command": "other"}}})

    def test_busy_does_not_switch_or_register(self):
        with patch.object(release, "protected"), patch.object(Path, "read_bytes", return_value=b"{}"), \
             patch.object(relay, "command", return_value=b"in use"), \
             patch.object(release, "switch") as switch, patch.object(relay, "register") as register:
            relay.update("a" * 64)
            switch.assert_not_called()
            register.assert_not_called()

    def test_health_checks_installation_and_home_project(self):
        service = relay.Service(SETTINGS)
        with patch.object(relay, "socket_generation", return_value=1), patch.object(relay, "command") as run:
            reply = {**IDENTITY, "caller": {"home_project_id": PROJECT}}
            run.return_value = json.dumps(reply)
            service.ready()
            self.assertIn("/workspaces/one", run.call_args.args)
            for wrong in ({"caller": {}}, {"incarnation": "changed"}):
                run.return_value = json.dumps({**reply, **wrong})
                with self.assertRaises(RuntimeError):
                    service.ready()

    def test_stale_sockets_do_not_prove_a_restart(self):
        with patch.object(relay, "socket_generation", return_value=9), patch.object(relay.time, "sleep"), \
             patch.object(relay, "command") as run, self.assertRaisesRegex(RuntimeError, "sockets"):
            relay.Service(SETTINGS).restart()
        run.assert_called_once_with("systemctl", "restart", relay.UNIT)

    def test_offline_is_deferred_and_receiver_errors_are_visible(self):
        receipt = json.dumps({"state": "succeeded", "client_sha256": "a"*64})
        client = scratch() / "active"
        client.write_bytes(b"deployed")
        self.enterContext(patch.object(forward, "ACTIVE", client))
        with patch.object(Path, "read_bytes", return_value=receipt), self.assertRaises(ValueError):
            forward.main()
        receipt = receipt.replace("a"*64, hashlib.sha256(b"deployed").hexdigest())
        with patch.object(Path, "read_bytes", return_value=receipt), patch.object(subprocess, "run") as run:
            run.return_value = subprocess.CompletedProcess([], 255)
            forward.main()
            run.return_value = subprocess.CompletedProcess([], 1)
            with self.assertRaises(subprocess.CalledProcessError):
                forward.main()
