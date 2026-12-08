#!/usr/bin/env python3
"""Exercise installer and public pairing preparation without root or a native launch."""

import hashlib
import json
import os
import pathlib
import plistlib
import stat
import subprocess
import sys
import tomllib
import unittest

HERE = pathlib.Path(__file__).resolve().parent
BUNDLE = pathlib.Path("/Applications/Checklist.app")
LIVE_CLI = "/Library/ChecklistMachine/checklist"
LIVE_LOG = "/Library/ChecklistMachine/supervisor.log"
LEGACY_CLI = str(BUNDLE / "Contents/MacOS/checklist")
ORIGIN = "https://checklist.nalgrove.home.arpa:8443"
SERVER = "00000000-0000-4000-8000-000000000001"
INCARNATION = "00000000-0000-4000-8000-000000000002"
PROJECT = "00000000-0000-4000-8000-000000000003"
# The public Caddy local root that signs the production origin (SHA-256 ab6b7044...a75470).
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
CLAUDE = '{"mcpServers":{"checklist":{"command":"%s","args":["mcp"]},"other":{"command":"/example"}}}\n' % LEGACY_CLI
# Claude Code's user file: other top-level keys, no final newline, mode 0640 (kept by the installer).
CLAUDE_CODE = json.dumps({"numStartups": 3, "mcpServers": {"checklist": {"type": "stdio", "command": LEGACY_CLI,
                          "args": ["mcp"], "env": {}}, "other": {"command": "/example"}},
                          "projects": {"/x": {"mcpServers": {}}}, "name": "caf\u00e9"}, indent=2, ensure_ascii=False)
SUPERVISED = ["--server", ORIGIN, "mcp", "--supervised", "--tool-timeout-secs", "60"]
CODEX = ('[mcp_servers.other]\ncommand = "/example"\n\n[mcp_servers.checklist]\n'
         f'command = "{LEGACY_CLI}"\nargs = ["--server", "{ORIGIN}", "mcp"]\n\n[features]\nexample = true\n')


class Fixture(unittest.TestCase):
    def test_installer_and_pairing(self):
        prefix = pathlib.Path(sys.argv[1]).resolve(strict=True)
        self.assertEqual(list(prefix.iterdir()), [])
        config = self.fixture(prefix)
        provision = prefix / "provision.json"
        provision.write_text(json.dumps(config))
        cli = prefix / BUNDLE.relative_to("/") / "Contents/MacOS/checklist"
        digest = hashlib.sha256(cli.read_bytes()).hexdigest()
        install = [str(HERE / "install-mac-host.sh"), "--test-prefix", str(prefix),
                   "--provision", str(provision), "--cli-sha256", digest, "--client-python", sys.executable]
        target = prefix / "Library/ChecklistMachine"
        launchd = prefix / "Library/LaunchDaemons/com.checklist.mac-supervisor.plist"
        claude = prefix / "client-home/Library/Application Support/Claude/claude_desktop_config.json"
        codex = prefix / "client-home/.codex/config.toml"
        claude_code = prefix / "client-home/.claude.json"

        dry = self.run_command(install + ["--dry-run"])
        self.assertEqual(dry.returncode, 0, dry.stderr)
        for path, mode in ((target, "0755"), (target / "checklist", "0755"), (target / "config.json", "0600"),
                           (launchd, "0644"), (target / "supervisor.log", "0640"), (claude, "0600"),
                           (codex, "0600"), (claude_code, "0640")):
            self.assertIn(f"{mode} {path}\n", dry.stdout)
        self.assertFalse(target.exists())
        self.assertEqual(claude.read_text(), CLAUDE)
        self.assertEqual(codex.read_text(), CODEX)

        codex.write_text(CODEX.replace(LEGACY_CLI, "/unexpected"))
        refused = self.run_command(install)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("unexpected Codex Checklist entry", refused.stderr)
        self.assertFalse(target.exists())
        self.assertEqual(claude.read_text(), CLAUDE)
        codex.write_text(CODEX)
        self.check_claude_code_refusals(install, claude_code, target)

        applied = self.run_command(install)
        self.assertEqual(applied.returncode, 0, applied.stderr)
        self.assertEqual(hashlib.sha256((target / "checklist").read_bytes()).hexdigest(), digest)
        for path, mode in ((target, 0o755), (target / "checklist", 0o755), (target / "config.json", 0o600),
                           (launchd, 0o644), (target / "supervisor.log", 0o640), (claude, 0o600), (codex, 0o600)):
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), mode)
        self.assertFalse((target / "attestor.pkcs8").exists())
        self.assertEqual(json.loads((target / "config.json").read_text()), config)
        daemon = plistlib.loads(launchd.read_bytes())
        self.assertFalse(daemon["Disabled"])
        self.assertTrue(daemon["RunAtLoad"])
        self.assertFalse(daemon["KeepAlive"])
        self.assertEqual((daemon["StandardErrorPath"], daemon["StandardOutPath"]), (LIVE_LOG, LIVE_LOG))
        claude_entries = json.loads(claude.read_text())["mcpServers"]
        codex_config = tomllib.loads(codex.read_text())
        self.assertEqual(claude_entries["other"], {"command": "/example"})
        self.assertEqual(codex_config["mcp_servers"]["other"], {"command": "/example"})
        self.assertEqual(codex_config["features"], {"example": True})
        self.assertEqual(claude_entries["checklist"]["command"], LIVE_CLI)
        self.assertEqual(codex_config["mcp_servers"]["checklist"]["command"], LIVE_CLI)
        for path, previous in ((claude, json.loads(CLAUDE)["mcpServers"]["checklist"]),
                               (codex, tomllib.loads(CODEX)["mcp_servers"]["checklist"])):
            backup = path.with_name("." + path.name + ".checklist-previous.json")
            self.assertEqual(stat.S_IMODE(backup.stat().st_mode), 0o600)
            self.assertEqual(json.loads(backup.read_text()), previous)
        self.assertEqual(claude_code.read_text(), json.dumps(dict(json.loads(CLAUDE_CODE), mcpServers={
            "checklist": {"type": "stdio", "command": LIVE_CLI, "args": SUPERVISED, "env": {}},
            "other": {"command": "/example"}}), indent=2, ensure_ascii=False))
        self.assertEqual(stat.S_IMODE(claude_code.stat().st_mode), 0o640)
        backup = claude_code.with_name("..claude.json.checklist-previous.json")
        self.assertEqual(json.loads(backup.read_text()), json.loads(CLAUDE_CODE)["mcpServers"]["checklist"])
        rerun = self.run_command(install)
        self.assertEqual((rerun.returncode, rerun.stdout), (0, ""), rerun.stderr)
        self.check_upgrade(install, target, launchd, digest, daemon)
        config = self.check_replacement(install, provision, target, config)

        protected_cli = target / "checklist"
        subprocess.run(["/bin/chmod", "+a", "everyone allow write", str(protected_cli)], check=True, timeout=5)
        writable_acl = self.run_command(install + ["--dry-run"])
        self.assertNotEqual(writable_acl.returncode, 0)
        self.assertIn("path has an extended ACL", writable_acl.stderr)
        subprocess.run(["/bin/chmod", "-N", str(protected_cli)], check=True, timeout=5)

        codex.parent.rename(codex.parent.with_name(".codex.original"))
        codex.parent.symlink_to(codex.parent.with_name(".codex.original"), target_is_directory=True)
        symlink = self.run_command(install + ["--dry-run"])
        self.assertNotEqual(symlink.returncode, 0)
        self.assertIn("unprotected client config path", symlink.stderr)
        self.check_pairing(provision, config, hashlib.sha256((target / "config.json").read_bytes()).hexdigest())

    def check_claude_code_refusals(self, install, claude_code, target):
        """Malformed JSON, a foreign entry or a symlink in ~/.claude.json stops the install with no change."""
        real = claude_code.with_name("claude-code.real")
        for label, prepare in (("JSONDecodeError", lambda: claude_code.write_text(CLAUDE_CODE + "}")),
                               ("unexpected Claude Checklist entry",
                                lambda: claude_code.write_text(CLAUDE_CODE.replace(LEGACY_CLI, "/unexpected"))),
                               ("unprotected client config path",
                                lambda: (claude_code.rename(real), claude_code.symlink_to(real)))):
            prepare()
            prepared = claude_code.read_bytes()
            refused = self.run_command(install)
            self.assertNotEqual(refused.returncode, 0)
            self.assertIn(label, refused.stderr)
            self.assertFalse(target.exists())
            self.assertEqual(claude_code.read_bytes(), prepared)
            if claude_code.is_symlink():
                real.replace(claude_code)
            claude_code.write_text(CLAUDE_CODE)
            claude_code.chmod(0o640)

    def check_upgrade(self, install, target, launchd, digest, daemon):
        # An earlier protected CLI and plist (without the log keys) are replaced in place.
        cli = target / "checklist"
        cli.write_bytes(cli.read_bytes() + b"\0")
        launchd.write_bytes(plistlib.dumps({k: v for k, v in daemon.items() if not k.startswith("Standard")}))
        upgraded = self.run_command(install)
        self.assertEqual(upgraded.returncode, 0, upgraded.stderr)
        for path, mode in ((cli, "0755"), (launchd, "0644")):
            self.assertIn(f"{mode} {path}\n", upgraded.stdout)
        self.assertNotIn("supervisor.log", upgraded.stdout)
        self.assertEqual(hashlib.sha256(cli.read_bytes()).hexdigest(), digest)
        self.assertEqual(stat.S_IMODE(cli.stat().st_mode), 0o755)
        self.assertEqual(plistlib.loads(launchd.read_bytes()), daemon)
        # The provisioning is not replaceable, and an unprotected log is refused.
        config = target / "config.json"
        original = config.read_bytes()
        config.write_bytes(b"{}\n")
        changed = self.run_command(install + ["--dry-run"])
        self.assertNotEqual(changed.returncode, 0)
        self.assertIn("destination differs", changed.stderr)
        config.write_bytes(original)
        log = target / "supervisor.log"
        log.chmod(0o644)
        loose = self.run_command(install + ["--dry-run"])
        self.assertNotEqual(loose.returncode, 0)
        self.assertIn("supervisor log differs", loose.stderr)
        log.chmod(0o640)

    def check_replacement(self, install, provision, target, config):
        """An unpaired machine may take a new pinned root; nothing else changes and pairing state blocks it."""
        replace = install + ["--replace-provisioning"]
        def attempt(value, extra=(), args=replace):
            provision.write_text(json.dumps(dict(config, **value)))
            return self.run_command(args + list(extra))
        self.assertIn("destination differs", attempt({"ca_pem": PINNED_ROOT}, args=install).stderr)
        self.assertIn("change only the pinned server root", attempt({"ca_pem": PINNED_ROOT, "project_id": SERVER}).stderr)
        self.assertIn("one PEM certificate", attempt({"ca_pem": PINNED_ROOT * 2}).stderr)
        leaf = subprocess.run(["/usr/bin/openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt",
                               "ec_paramgen_curve:prime256v1", "-nodes", "-keyout", "/dev/null", "-subj",
                               "/CN=Fixture", "-days", "1"], check=True, capture_output=True, text=True).stdout
        self.assertIn("not a self-signed CA", attempt({"ca_pem": leaf}).stderr)
        pending = target / "pairing-pending.json"
        pending.write_text("{}")
        pending.chmod(0o600)
        self.assertIn("has pairing state", attempt({"ca_pem": PINNED_ROOT}).stderr)
        pending.rename(target / "pairing-pending.aside")
        replaced = attempt({"ca_pem": PINNED_ROOT})
        self.assertEqual(replaced.returncode, 0, replaced.stderr)
        self.assertIn(f"0600 {target / 'config.json'}\n", replaced.stdout)
        pinned = dict(config, ca_pem=PINNED_ROOT)
        self.assertEqual(json.loads((target / "config.json").read_text()), pinned)
        self.assertEqual(stat.S_IMODE((target / "config.json").stat().st_mode), 0o600)
        rerun = self.run_command(install)
        self.assertEqual((rerun.returncode, rerun.stdout), (0, ""), rerun.stderr)
        return pinned

    def fixture(self, prefix):
        app = prefix / BUNDLE.relative_to("/")
        app.parent.mkdir()
        subprocess.run(["/usr/bin/ditto", str(BUNDLE), str(app)], check=True, timeout=30)
        (prefix / "Library/LaunchDaemons").mkdir(parents=True)
        home = prefix / "client-home"
        claude = home / "Library/Application Support/Claude"
        codex = home / ".codex"
        claude.mkdir(parents=True)
        codex.mkdir()
        (claude / "claude_desktop_config.json").write_text(CLAUDE)
        (codex / "config.toml").write_text(CODEX)
        (home / ".claude.json").write_text(CLAUDE_CODE)
        (home / ".claude.json").chmod(0o640)
        workspace = prefix / "workspace"
        workspace.mkdir()
        info = workspace.stat()
        root = ["checklist-cli-workspace-v1", "fixture", str(info.st_dev), str(info.st_ino)]
        fingerprint = hashlib.sha256(json.dumps(root, separators=(",", ":")).encode()).hexdigest()
        grant = {"provider": "claude", "uid": os.getuid(), "gid": os.getgid(), "workspace_path": str(workspace),
                 "native_installation": PROJECT, "workspace_id": "fixture", "root_ref": "fixture",
                 "root_fingerprint": fingerprint, "roles": ["worker"], "capabilities": ["full"]}
        return {"origin": ORIGIN, "installation": {"server_id": SERVER, "incarnation": INCARNATION},
                "ca_pem": None, "grants": [grant], "project_id": PROJECT}

    def check_pairing(self, provision, config, installed_digest):
        command = ["/usr/bin/python3", "-IB", str(HERE / "prepare-mac-host-pairing.py"), "--provision", str(provision),
                   "--fingerprint", "1" * 64, "--issuer", "mac-fixture", "--project", PROJECT,
                   "--config-sha256", installed_digest]
        prepared = self.run_command(command)
        self.assertEqual(prepared.returncode, 0, prepared.stderr)
        machine = json.loads(prepared.stdout)["body"]["machine"]
        self.assertEqual(machine["providers"], ["claude"])
        self.assertEqual(machine["workspaces"][0]["capabilities"], ["full"])
        self.assertEqual(machine["workspaces"][0]["binding_scope"], "claude_desktop")
        config["grants"][0]["root_fingerprint"] = "0" * 64
        provision.write_text(json.dumps(config))
        changed = self.run_command(command)
        self.assertEqual(changed.returncode, 1)
        self.assertEqual(changed.stdout, "")

    def run_command(self, command):
        return subprocess.run(command, capture_output=True, text=True, timeout=35)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: test-mac-host-install.py <existing empty private fixture root>")
    unittest.main(argv=sys.argv[:1])
