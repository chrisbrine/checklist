"""Tests for server/scripts/check-cross-platform.sh (CL-1033)."""

from pathlib import Path
import subprocess
import unittest

SCRIPT = Path(__file__).resolve().with_name("check-cross-platform.sh")


class CheckCrossPlatformTests(unittest.TestCase):
    def run_script(self, *args):
        return subprocess.run(
            ["sh", str(SCRIPT), *args],
            check=True,
            capture_output=True,
            text=True,
        )

    def test_dry_run_checks_and_tests_cli_and_relay(self):
        lines = self.run_script("--dry-run").stdout.splitlines()
        self.assertGreaterEqual(len(lines), 4)
        self.assertIn("cargo check --manifest-path", lines[0])
        self.assertIn("-p checklist-cli ", lines[0])
        self.assertIn("-p checklist-client-session", lines[0])
        self.assertIn("apps/relay/Cargo.toml", lines[1])
        self.assertIn("cargo test --manifest-path", lines[2])
        self.assertIn("apps/relay/Cargo.toml", lines[3])

    def test_check_only_and_explicit_target_skip_tests_and_check_target(self):
        lines = self.run_script(
            "--dry-run", "--check-only", "--target", "x86_64-pc-windows-msvc"
        ).stdout.splitlines()
        self.assertEqual(len(lines), 4)
        self.assertTrue(all("cargo test" not in line for line in lines))
        self.assertIn("--target x86_64-pc-windows-msvc", lines[2])
        self.assertIn("apps/relay/Cargo.toml", lines[3])
        self.assertIn("--target x86_64-pc-windows-msvc", lines[3])

    def test_unknown_flag_fails(self):
        result = subprocess.run(
            ["sh", str(SCRIPT), "--bogus"],
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(result.returncode, 0)


if __name__ == "__main__":
    unittest.main()
