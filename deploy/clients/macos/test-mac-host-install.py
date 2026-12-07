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
LEGACY_CLI = str(BUNDLE / "Contents/MacOS/checklist")
ORIGIN = "https://checklist.nalgrove.home.arpa:8443"
SERVER = "00000000-0000-4000-8000-000000000001"
INCARNATION = "00000000-0000-4000-8000-000000000002"
PROJECT = "00000000-0000-4000-8000-000000000003"
CLAUDE = '{"mcpServers":{"checklist":{"command":"%s","args":["mcp"]},"other":{"command":"/example"}}}\n' % LEGACY_CLI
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

        dry = self.run_command(install + ["--dry-run"])
        self.assertEqual(dry.returncode, 0, dry.stderr)
        for path, mode in ((target, "0755"), (target / "checklist", "0755"), (target / "config.json", "0600"),
                           (launchd, "0644"), (claude, "0600"), (codex, "0600")):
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

        applied = self.run_command(install)
        self.assertEqual(applied.returncode, 0, applied.stderr)
        self.assertEqual(hashlib.sha256((target / "checklist").read_bytes()).hexdigest(), digest)
        for path, mode in ((target, 0o755), (target / "checklist", 0o755), (target / "config.json", 0o600),
                           (launchd, 0o644), (claude, 0o600), (codex, 0o600)):
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), mode)
        self.assertFalse((target / "attestor.pkcs8").exists())
        self.assertEqual(json.loads((target / "config.json").read_text()), config)
        daemon = plistlib.loads(launchd.read_bytes())
        self.assertFalse(daemon["Disabled"])
        self.assertTrue(daemon["RunAtLoad"])
        self.assertFalse(daemon["KeepAlive"])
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
        rerun = self.run_command(install)
        self.assertEqual((rerun.returncode, rerun.stdout), (0, ""), rerun.stderr)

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
