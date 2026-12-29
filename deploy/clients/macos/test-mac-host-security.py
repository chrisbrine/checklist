"""Unit tests for shared Mac host security helpers and installer safety invariants."""

import argparse
import importlib.util
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import MagicMock, patch

HERE = Path(__file__).resolve().parent
_SPEC = importlib.util.spec_from_file_location("mac_host_security", HERE / "mac_host_security.py")
security = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(security)

PINNED_ROOT = """-----BEGIN CERTIFICATE-----
MIIBojCCAUigAwIBAgIPIgSqaxsDr6MYqHdCPPalMAoGCCqGSM49BAMCMDAxLjAs
BgNVBAMTJUNhZGR5IExvY2FsIEF1dGhvcml0eSAtIDIwMjYgRUNDIFJvb3QwHhcN
MjYxMTI5MjMxMDI2WhcNMzYxMDA3MjMxMDI2WjAwMS4wLAYDVQQDEyVDYWRkeSBM
b2NhbCBBdXRob3JpdHkgLSAyMDI2IEVDQyBSb290MFkwEwYHKoZIzj0CAQYIKoZI
zj0DAQcDQgAEGxVgAFQnH+CxEn/xNftHDTqGoN4j1FltkG4/dy7p6L0kc+QCKfAM
yMJwm58BOFHYyAneU7XUtWc4w6G/zWb1cKNFMEMwDgYDVR0PAQH/BAQDAgEGMBIG
A1UdEwEB/wQIMAYBAf8CAQEwHQYDVR0OBBYEFGNAglYYY9ZdxCQoyMlyXfrHndz4
MAoGCCqGSM49BAMCA0gAMEUCIQDpOtUmmM4YBAE6NNEjbMHsen+9/3nN3mUJoJ52
T4Z3awIgBZRAAOoTCeLSV1UMdwGOwJGlc5URdcAHRV6EXFWiy78=
-----END CERTIFICATE-----
"""


def load_installer_module():
    script = (HERE / "install-mac-host.sh").read_text(encoding="utf-8")
    _, body = script.split("<<'PY'\n", 1)
    source = body.rsplit("\nPY", 1)[0]
    namespace = {"__name__": "install_mac_host_test", "__file__": str(HERE / "install-mac-host.sh")}
    exec(compile(source, str(HERE / "install-mac-host.sh"), "exec"), namespace)
    return namespace


INSTALLER = load_installer_module()


def scratch():
    return Path(tempfile.mkdtemp(dir=os.environ.get("TMPDIR")))


class SecurityHelperTests(unittest.TestCase):
    def test_identifiers_uuids_digests_and_unique_keys(self):
        good_uuid = "a0000000-0000-4000-8000-00000000000b"
        self.assertTrue(security.valid_uuid(good_uuid))
        for bad in ("00000000-0000-0000-0000-000000000000", "not-a-uuid", good_uuid.upper(), 123):
            self.assertFalse(security.valid_uuid(bad))
        self.assertTrue(security.identifier("mac-host_1.2"))
        self.assertFalse(security.identifier("../bad"))
        self.assertTrue(security.digest("a" * 64))
        self.assertFalse(security.digest("A" * 64))
        with self.assertRaises(security.ValidationError):
            security.unique([("a", 1), ("a", 2)])

    def test_pinned_root_and_provisioning_envelope(self):
        self.assertIsNone(security.pinned_root(None))
        root_sha = security.pinned_root(PINNED_ROOT)
        self.assertTrue(security.digest(root_sha))
        with self.assertRaises(security.ValidationError):
            security.pinned_root(PINNED_ROOT * 2)
        leaf = subprocess.run(
            ["/usr/bin/openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt",
             "ec_paramgen_curve:prime256v1", "-nodes", "-keyout", "/dev/null",
             "-subj", "/CN=LeafFixture", "-addext", "basicConstraints=CA:FALSE", "-days", "1"],
            check=True, capture_output=True, text=True,
        ).stdout
        with self.assertRaises(security.ValidationError):
            security.pinned_root(leaf)
        env = {
            "origin": security.ORIGIN,
            "installation": {
                "server_id": "10000000-0000-4000-8000-000000000001",
                "incarnation": "10000000-0000-4000-8000-000000000002",
            },
            "ca_pem": PINNED_ROOT,
            "grants": [],
        }
        self.assertEqual(security.validate_provisioning_envelope(env), root_sha)

    def test_read_file_refuses_symlinks_oversize_and_wrong_mode(self):
        root = scratch()
        target = root / "config.json"
        target.write_bytes(b"{}")
        target.chmod(0o600)
        self.assertEqual(security.read_file(target, 16, mode=0o600, no_group_other_write=True), b"{}")
        with self.assertRaises(security.ValidationError):
            security.read_file(target, 1)
        link = root / "link.json"
        link.symlink_to(target)
        with self.assertRaises(OSError):
            security.read_file(link, 16)


class InstallerSafetyTests(unittest.TestCase):
    def test_stop_service_uses_time_sleep_not_bin_sleep_subprocess(self):
        calls = []
        with patch.dict(INSTALLER, {
            "command": lambda args, **kw: calls.append(args),
            "service_loaded": MagicMock(side_effect=[True, True, False]),
        }), patch.object(INSTALLER["time"], "sleep") as nap, \
             patch.object(INSTALLER["subprocess"], "run") as subrun:
            INSTALLER["stop_service"]()
        self.assertEqual(calls, [["/bin/launchctl", "bootout", "system/" + INSTALLER["LABEL"]]])
        self.assertEqual(nap.call_count, 2)
        nap.assert_called_with(0.25)
        subrun.assert_not_called()

    def test_publish_and_create_log_clean_staging_and_fds_on_error(self):
        root = scratch()
        dest = root / "checklist"
        stage = root / ".checklist.checklist-install"
        with self.assertRaisesRegex(RuntimeError, "verify boom"):
            INSTALLER["publish"](dest, b"payload", 0o600, verify=lambda _: (_ for _ in ()).throw(RuntimeError("verify boom")))
        self.assertFalse(stage.exists())
        self.assertFalse(dest.exists())
        with patch.object(os, "fdopen", side_effect=OSError("fdopen failed")), \
             patch.object(os, "close", wraps=os.close) as closed:
            with self.assertRaises(OSError):
                INSTALLER["publish"](dest, b"payload", 0o600)
            self.assertGreaterEqual(closed.call_count, 1)
        self.assertFalse(stage.exists())

        log = root / "supervisor.log"
        with patch.object(os, "fchown", side_effect=PermissionError("no chown")):
            with self.assertRaises(PermissionError):
                INSTALLER["create_log"](log, (0, 0))
        self.assertFalse(log.exists())

    def test_client_update_cleans_stage_file_and_fd_on_error(self):
        root = scratch()
        home = root / "home"
        home.mkdir(mode=0o700)
        cfg = home / ".claude.json"
        cfg.write_text('{"mcpServers":{}}\n')
        cfg.chmod(0o600)
        # Execute the CLIENT update() function in isolation to verify stage cleanup on error.
        marker = "def plan(changes):"
        client_defs = INSTALLER["CLIENT"].split(marker, 1)[0]
        ns = {}
        with patch.object(sys, "argv", ["client", str(home), "write", security.ORIGIN, "/cli", "/app", "{}", "{}", "null"]):
            exec(compile(client_defs, "CLIENT", "exec"), ns)
        stage = home / "..claude.json.checklist-install"
        with patch.object(os, "replace", side_effect=OSError("replace failed")):
            with self.assertRaises(OSError):
                ns["update"](cfg, cfg.read_bytes(), b'{"mcpServers":{"checklist":{}}}\n')
        self.assertFalse(stage.exists())

    def _ctx(self, root, *, daemon_exists=True):
        daemon = root / "com.checklist.mac-supervisor.plist"
        if daemon_exists:
            daemon.write_bytes(b"plist")
        machine = root / "ChecklistMachine"
        machine.mkdir()
        return dict(
            fixture=False, daemon=daemon, machine=machine,
            computer_id=machine / "computer-id.json", log=machine / "supervisor.log",
            log_owner=(0, 0), bundle=root / "Checklist.app", home=root / "home",
            user=(501, 20), owner=(0, 0), config=b"{}\n", server_root=None,
            args=argparse.Namespace(replace_provisioning=False, client_python=sys.executable),
            create_machine=False, pending=[], new_log=False,
            client_templates=["{}", ""], client_pins=[None, None, None],
        )

    def test_upgrade_client_failure_never_stops_running_supervisor(self):
        root = scratch()
        ctx = self._ctx(root)
        stop = MagicMock()
        start = MagicMock()
        with patch.dict(INSTALLER, {
            "service_loaded": MagicMock(return_value=True),
            "client": MagicMock(side_effect=subprocess.CalledProcessError(1, ["python3"], stderr=b"bad config")),
            "stop_service": stop,
            "start_service": start,
        }):
            with self.assertRaises(subprocess.CalledProcessError):
                INSTALLER["apply_installation"](ctx)
        stop.assert_not_called()
        start.assert_not_called()

    def test_upgrade_post_stop_and_polling_failures_restart_supervisor(self):
        cases = (
            ("publish_error", "_publish_machine_state", RuntimeError("init failed"), ["client", "stop"]),
            ("stop_poll_timeout", "stop_service", subprocess.TimeoutExpired(["/bin/launchctl", "print"], 10), ["client"]),
            ("stop_poll_interrupt", "stop_service", KeyboardInterrupt(), ["client"]),
        )
        for name, failing_step, error, prefix in cases:
            with self.subTest(case=name):
                ctx = self._ctx(scratch())
                order = []
                hooks = {
                    "service_loaded": MagicMock(return_value=True),
                    "client": MagicMock(side_effect=lambda *a, **kw: order.append("client")),
                    "stop_service": MagicMock(side_effect=lambda: order.append("stop")),
                    "start_service": MagicMock(side_effect=lambda d: order.append(("start", d))),
                }
                hooks[failing_step] = MagicMock(side_effect=error)
                with patch.dict(INSTALLER, hooks), self.assertRaises(type(error)):
                    INSTALLER["apply_installation"](ctx)
                self.assertEqual(order, [*prefix, ("start", ctx["daemon"])])

    def test_scripts_do_not_prepend_script_dir_or_shadow_stdlib(self):
        sandbox = scratch()
        for name in (
            "mac_host_security.py",
            "prepare-mac-host-pairing.py",
            "retire-fenced-host.py",
            "install-mac-host.sh",
        ):
            shutil.copy2(HERE / name, sandbox / name)
        for shadowed in ("base64.py", "uuid.py"):
            (sandbox / shadowed).write_text("raise RuntimeError('stdlib shadowed!')\n", encoding="utf-8")
        probe = (
            "import pathlib, runpy, sys\n"
            "sandbox = pathlib.Path(sys.argv[1])\n"
            "for name in ('prepare-mac-host-pairing.py', 'retire-fenced-host.py'):\n"
            "    ns = runpy.run_path(str(sandbox / name))\n"
            "    assert str(sandbox) not in sys.path, (name, sys.path)\n"
            "    assert ns['ORIGIN'].startswith('https://')\n"
            "text = (sandbox / 'install-mac-host.sh').read_text(encoding='utf-8')\n"
            "source = text.split(\"<<'PY'\\n\", 1)[1].rsplit('\\nPY', 1)[0]\n"
            "ns = {'__name__': 'install_probe', '__file__': str(sandbox / 'install-mac-host.sh')}\n"
            "exec(compile(source, str(sandbox / 'install-mac-host.sh'), 'exec'), ns)\n"
            "assert str(sandbox) not in sys.path, sys.path\n"
            "assert ns['ORIGIN'].startswith('https://')\n"
        )
        subprocess.run(
            [sys.executable, "-I", "-B", "-c", probe, str(sandbox)],
            check=True,
            capture_output=True,
            text=True,
        )


if __name__ == "__main__":
    unittest.main()
