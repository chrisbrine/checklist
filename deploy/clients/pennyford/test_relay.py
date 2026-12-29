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
from registration import CHECK, Registry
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

    def registry(self, initial):
        path = self.root / "mcp.json"
        path.write_text(json.dumps({"mcpServers": initial}))
        return Registry(path, Mock())

    def test_conflict_precedes_start_on_first_install_and_upgrade(self):
        registry = self.registry({"checklist": {"command": "other"}})
        for prior in (None, self.pin):
            if prior:
                self.switch(self.publish(b"first"))
            saved = release.active(self.root)
            self.service.reset_mock()
            with self.assertRaises(ValueError):
                release.switch(self.root, self.source, SETTINGS, self.publish(b"new"), self.service, registry)
            self.assertEqual(release.active(self.root), saved)
            self.service.restart.assert_not_called()

    def fail_registration(self, error):
        before = {"existing": {"command": "keep"}}
        registry = self.registry(before)
        inode = str(registry.path.stat().st_ino).encode()
        previous = release.active(self.root)
        restored = profile.MCP if previous else None
        registry.docker.side_effect = [
            inode, json.dumps(profile.MCP), b"no", error,
            inode, json.dumps(restored), b"", b"yes",
        ]
        with self.assertRaises(type(error)):
            release.switch(self.root, self.source, SETTINGS, self.publish(b"new"), self.service, registry)
        if isinstance(error, KeyboardInterrupt):
            self.assertTrue((self.root / "pending").exists())
            release.recover(self.root, self.service, registry)
        self.assertEqual(release.active(self.root), previous)
        self.assertFalse((self.root / "pending").exists())
        expected = {**before, "checklist": profile.MCP} if previous else before
        self.assertEqual(json.loads(registry.path.read_bytes())["mcpServers"], expected)
        self.assertEqual(sum(call.args[0] == "fleet-agent" for call in registry.docker.call_args_list), 2)

    def test_sync_failure_stops_an_initial_install(self):
        self.fail_registration(subprocess.CalledProcessError(1, "sync-mcp"))
        self.service.stop.assert_called_once()

    def test_sync_failure_rolls_back_an_upgrade(self):
        self.switch(self.pin)
        self.fail_registration(subprocess.CalledProcessError(1, "sync-mcp"))
        self.assertEqual(self.service.restart.call_count, 3)

    def test_interrupted_sync_recovers_before_the_next_update(self):
        self.switch(self.pin)
        self.fail_registration(KeyboardInterrupt())

    def test_failed_restart_does_not_touch_working_providers_after_kit_refresh(self):
        self.switch(self.pin)
        saved = release.active(self.root)
        registry = self.registry({"unrelated": {}})
        registry.docker.return_value = str(registry.path.stat().st_ino).encode()
        self.service.restart.side_effect = [RuntimeError("host failed"), None]
        with self.assertRaisesRegex(RuntimeError, "host failed"):
            release.switch(self.root, self.source, SETTINGS, self.publish(b"new"), self.service, registry)
        registry.docker.assert_called_once_with("stat", "-c", "%i", "/shared/mcp.json")
        self.assertEqual(release.active(self.root), saved)
        self.assertFalse((self.root / "pending").exists())

    def test_partial_first_sync_always_reconciles_other_tools_and_retains_pending_on_failure(self):
        registry = self.registry({"existing": {"command": "keep"}})
        inode = str(registry.path.stat().st_ino).encode()
        registry.docker.side_effect = [inode, json.dumps(profile.MCP), b"no", KeyboardInterrupt()]
        with self.assertRaises(KeyboardInterrupt):
            release.switch(self.root, self.source, SETTINGS, self.pin, self.service, registry)
        registry.docker.side_effect = [inode, b"null", RuntimeError("cannot finish sync")]
        with self.assertRaisesRegex(RuntimeError, "cannot finish sync"):
            release.recover(self.root, self.service, registry)
        self.assertTrue((self.root / "pending").exists())
        self.assertIsNone(release.active(self.root))
        registry.docker.side_effect = [inode, b"null", b"", b"yes"]
        release.recover(self.root, self.service, registry)
        self.assertFalse((self.root / "pending").exists())
        self.assertEqual(sum(c.args[0] == "fleet-agent" for c in registry.docker.call_args_list), 3)
        self.assertEqual(json.loads(registry.path.read_bytes())["mcpServers"], {"existing": {"command": "keep"}})

    def test_stale_bind_mount_aborts_before_mutating_and_avoids_recovery_loop(self):
        self.switch(self.pin)
        saved = release.active(self.root)
        self.service.reset_mock()
        before = {"existing": {"command": "keep"}}
        registry = self.registry(before)
        registry.docker.return_value = b"999999999"
        with self.assertRaisesRegex(RuntimeError, "stale MCP file mount"):
            release.switch(self.root, self.source, SETTINGS, self.publish(b"next"), self.service, registry)
        self.assertEqual(release.active(self.root), saved)
        self.assertEqual(list(self.root.glob("release-*")), [saved])
        self.service.restart.assert_not_called()
        self.service.stop.assert_not_called()
        self.assertFalse((self.root / "pending").exists())
        self.assertEqual(json.loads(registry.path.read_bytes())["mcpServers"], before)
        self.assertEqual(registry.docker.call_count, 1)

    def test_failed_stage_and_rollback_clean_up_stage_dirs_and_fsync_parent(self):
        with patch.object(release, "verify", side_effect=[None, ValueError("bad stage")]), \
             patch.object(release, "fsync_dir", wraps=release.fsync_dir) as synced:
            with self.assertRaisesRegex(ValueError, "bad stage"):
                release.switch(self.root, self.source, SETTINGS, self.pin, self.service)
            self.assertEqual(list(self.root.glob("release-*")), [])
            self.assertGreaterEqual(synced.call_count, 1)
        self.service.restart.side_effect = RuntimeError("start failed")
        with self.assertRaisesRegex(RuntimeError, "start failed"):
            self.switch(self.pin)
        self.assertEqual(list(self.root.glob("release-*")), [])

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
            self.assertTrue({"project_create", "work_resume", "work_submit_prepare", "work_validate",
                             "work_release"}.issubset(data["capabilities"]))
            self.assertFalse({"full", "work_source_capture", "project_workspace_bind", "service_info",
                              "command_status", "operation_get", "operation_wait"} & set(data["capabilities"]))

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

    def test_busy_does_not_switch_or_register(self):
        with patch.object(release, "protected"), patch.object(Path, "read_bytes", return_value=b"{}"), \
             patch.object(relay, "command", return_value=b"in use"), \
             patch.object(release, "switch") as switch, patch.object(relay, "Registry") as register:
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

    def test_all_three_sockets_must_change_identity_before_ready(self):
        old = ((1, 10, 100), (1, 11, 100), (1, 12, 100))
        partial = ((1, 10, 100), (1, 11, 100), (1, 99, 200))
        fresh = ((1, 20, 200), (1, 21, 200), (1, 22, 200))
        service = relay.Service(SETTINGS)
        reply = json.dumps({**IDENTITY, "caller": {"home_project_id": PROJECT}}).encode()
        with patch.object(relay, "socket_generation", side_effect=[partial, fresh]), \
             patch.object(relay.time, "sleep") as nap, patch.object(relay, "command", return_value=reply):
            service.ready(old)
        nap.assert_called_once_with(0.1)
        stats = [Mock(st_mode=stat.S_IFSOCK | 0o660, st_dev=1, st_ino=10 + i, st_ctime_ns=100 + i)
                 for i in range(3)]
        with patch.object(Path, "lstat", side_effect=stats):
            self.assertEqual(relay.socket_generation(), ((1, 10, 100), (1, 11, 101), (1, 12, 102)))

    def test_ssh_keepalives_and_concurrent_lock_handling(self):
        self.assertIn("ServerAliveInterval=15", forward.SSH)
        self.assertIn("ServerAliveCountMax=3", forward.SSH)
        lock_file = scratch() / "relay.lock"
        with patch.object(relay, "Path", return_value=lock_file), \
             patch.object(relay.os, "geteuid", return_value=0), \
             patch.object(relay.fcntl, "flock", side_effect=BlockingIOError):
            with patch.object(relay.sys, "argv", ["relay.py", "update", "a" * 64]):
                relay.main()
            with patch.object(relay.sys, "argv", ["relay.py", "prepare", "a" * 64, "--project", "one=" + PROJECT]):
                with self.assertRaises(SystemExit) as exited:
                    relay.main()
                self.assertEqual(exited.exception.code, 1)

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


class Registration(unittest.TestCase):
    def setUp(self):
        self.root = scratch()
        self.path = self.root / "mcp.json"
        self.before = {"mcpServers": {"existing": {"command": "keep"}}}
        self.path.write_text(json.dumps(self.before))
        self.inode = self.path.stat().st_ino
        self.enterContext(patch.object(release, "protected"))
        self.settings = None
        self.syncs = 0
        self.registry = Registry(self.path, self.docker)

    def docker(self, program, *args, **kwargs):
        actual = json.loads(self.path.read_bytes())["mcpServers"].get("checklist")
        if program == "stat":
            return str(self.path.stat().st_ino).encode()
        if program == "jq":
            return json.dumps(actual).encode()
        if program == "python3":
            self.assertEqual(json.loads(args[4]), self.registry.providers)
            return b"yes" if json.loads(args[3]) == self.settings else b"no"
        self.assertEqual((program, args), ("fleet-agent", ("sync-mcp",)))
        self.syncs += 1
        self.settings = actual

    def test_registration_preserves_other_tools_backup_and_the_file_bind(self):
        self.assertFalse(self.registry.inspect())
        self.registry.register()
        backup = self.path.with_name(".mcp.json.bak")
        self.assertEqual(json.loads(backup.read_bytes()), self.before)
        self.assertEqual(stat.S_IMODE(backup.stat().st_mode), 0o600)
        self.registry.register()
        self.assertTrue(self.registry.inspect())
        self.assertEqual(self.syncs, 1)
        self.registry.register(add=False)
        self.assertEqual(self.path.stat().st_ino, self.inode)
        self.assertEqual(json.loads(self.path.read_bytes()), self.before)
        self.assertEqual(json.loads(backup.read_bytes())["mcpServers"]["checklist"], profile.MCP)

    def test_check_parses_provider_subsets_and_exact_launch(self):
        paths = [self.root / name for name in (".claude.json", ".codex/config.toml", ".gemini/config/mcp_config.json")]
        for path in paths:
            path.parent.mkdir(exist_ok=True, parents=True)

        def write(index, args, name="checklist"):
            entry = {"command": profile.CLIENT, "args": args}
            if index == 1:
                contents = f'[mcp_servers.{name}]\ncommand = "{profile.CLIENT}"\nargs = {json.dumps(args)}'
            else:
                if index == 0:
                    entry["type"] = "stdio"
                contents = json.dumps({"mcpServers": {name: entry}})
            paths[index].write_text(contents)

        def matches(providers=None):
            argv = ["python3", "-IB", "-c", CHECK, json.dumps(profile.MCP)]
            if providers is not None:
                argv.append(json.dumps(providers))
            return subprocess.check_output(argv, env={**os.environ, "HOME": str(self.root)}).strip() == b"yes"

        for i in range(3):
            write(i, profile.MCP["args"])
        self.assertTrue(matches())
        for i in range(3):
            write(i, ["--version"])
            self.assertFalse(matches())
            write(i, profile.MCP["args"], "other")
            self.assertFalse(matches())
            write(i, profile.MCP["args"])
        paths[1].write_text("malformed = [")
        self.assertFalse(matches())
        self.assertTrue(matches(["claude", "gemini"]))
        self.assertFalse(matches([]))
        self.assertFalse(matches(["unknown"]))
        with self.assertRaises(ValueError):
            Registry(self.path, self.docker, providers=[])
        with self.assertRaises(ValueError):
            Registry(self.path, self.docker, providers=["unknown"])
