"""Verify shared dev/test feature unification across affected.py and service-gates-remote.sh (CL-850)."""

from pathlib import Path
import subprocess
import tomllib
import unittest
from unittest.mock import patch

import affected
from affected_web import DEV_FEATURES_FLAG, DEV_FEATURES_PKG
from test_affected import PACKAGES, ROOT


SCRIPTS = Path(__file__).resolve().parent
SERVER = SCRIPTS.parent
REMOTE = (SCRIPTS / "service-gates-remote.sh").read_text()


class DevFeatureUnificationTests(unittest.TestCase):
    def test_dev_features_manifest_keeps_release_builds_untouched(self):
        manifest = tomllib.loads((SERVER / "crates" / DEV_FEATURES_PKG / "Cargo.toml").read_text())
        self.assertEqual(manifest.get("features", {}).get("default"), [])
        self.assertNotIn("lib", manifest)
        self.assertNotIn("bin", manifest)
        for name, spec in manifest.get("dependencies", {}).items():
            self.assertIsInstance(spec, dict, name)
            self.assertTrue(spec.get("optional"), f"{name} must be optional")
        for section in ("dev-dependencies", "build-dependencies"):
            self.assertNotIn(section, manifest)

    def test_every_non_wasm_affected_cargo_command_unifies_dev_features(self):
        samples = (
            ({"crates/checklist-domain/src/lib.rs"}, "check", False),
            ({"crates/checklist-store/src/lib.rs"}, "build", False),
            ({"crates/checklist-difftest/tests/catalog.rs"}, "test", False),
            ({f"crates/{DEV_FEATURES_PKG}/Cargo.toml"}, "test", False),
            (set(), "test", True),
        )
        for paths, mode, all_requested in samples:
            with self.subTest(paths=paths, mode=mode, all_requested=all_requested):
                with patch("affected.workspace_packages", return_value=PACKAGES):
                    _, commands, _ = affected.plan(ROOT, paths, mode, all_requested)
                cargo_cmds = [c for c in commands if c[0] == "cargo" and "--target" not in c]
                self.assertTrue(cargo_cmds)
                for cmd in cargo_cmds:
                    feat_idx = cmd.index("--features")
                    features = set(cmd[feat_idx + 1].split(","))
                    self.assertIn(DEV_FEATURES_FLAG, features)
                    if "--workspace" not in cmd:
                        pkgs = {v for f, v in zip(cmd, cmd[1:]) if f == "-p"}
                        self.assertIn(DEV_FEATURES_PKG, pkgs)

    def test_dev_features_manifest_selects_whole_workspace_and_never_joins_packages(self):
        dev_pkg = {
            "name": DEV_FEATURES_PKG,
            "manifest_path": str(ROOT / "crates" / DEV_FEATURES_PKG / "Cargo.toml"),
            "dependencies": [{"path": str(ROOT / "crates/checklist-domain")}],
            "targets": [],
        }
        with patch("affected.workspace_packages", return_value=[*PACKAGES, dev_pkg]):
            reason, commands, _ = affected.plan(ROOT, {f"crates/{DEV_FEATURES_PKG}/Cargo.toml"}, "test")
            self.assertIn(f"crates/{DEV_FEATURES_PKG}/Cargo.toml", reason)
            self.assertTrue(any("--workspace" in c for c in commands))
            _, domain_cmds, _ = affected.plan(ROOT, {"crates/checklist-domain/src/lib.rs"}, "build")
        for cmd in domain_cmds:
            pkgs = [v for f, v in zip(cmd, cmd[1:]) if f == "-p"]
            self.assertEqual(pkgs.count(DEV_FEATURES_PKG), 1)

    def test_service_gate_builder_consolidates_binaries_and_unifies_unit_helpers(self):
        body = REMOTE.split(": > /build-run/cargo-messages.json", 1)[1].split("\n        ' --", 1)[0]
        body = body.replace("/build-run/cargo-messages.json", "/dev/null")
        stub = 'cargo() { printf "%s\\n" "$*" >&2; }; trap() { :; };\n'
        result = subprocess.run(
            [
                "bash", "-euc", stub + body, "--",
                "checklist", "checklist-transfer-edge", "checklist-server",
                "native-capture", "store-admission", "--",
                "--features", f"{DEV_FEATURES_FLAG},checklist-difftest/assembled-3i",
                "--test", "parity_projects", "--test", "s3_backend",
            ],
            capture_output=True, text=True, timeout=12,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        lines = [line for line in result.stderr.splitlines() if line.startswith(("build ", "test "))]
        self.assertEqual(len(lines), 3, lines)
        self.assertIn("build --locked --workspace --message-format=json", lines[0])
        self.assertIn("--bin checklist --bin checklist-transfer-edge --bin checklist-server", lines[0])
        self.assertIn(f"--features {DEV_FEATURES_FLAG},checklist-difftest/assembled-3i", lines[0])
        self.assertIn("--test parity_projects --test s3_backend", lines[0])
        for helper_line, pkg in zip(lines[1:], ("checklist-cli-capture", "checklist-store-runtime")):
            self.assertIn(f"test --locked -p {pkg} --lib --no-run --message-format=json", helper_line)
            self.assertIn(f"-p {DEV_FEATURES_PKG} --features {DEV_FEATURES_FLAG}", helper_line)


if __name__ == "__main__":
    unittest.main()
