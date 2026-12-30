#!/usr/bin/env python3
"""Tests for mac_stage_and_install.sh uptime: late quit and auto-relaunch on swap or rollback (CL-932)."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parent
SCRIPT = SCRIPTS / "mac_stage_and_install.sh"
BUNDLE_SHA = "a" * 64


def write_exec(path, body):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("#!/usr/bin/env bash\n" + body)
    path.chmod(0o755)


class MacInstallUptimeTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(tempfile.mkdtemp(prefix="checklist-mac-install-")).resolve()
        trash_dir = Path("/workspaces/.trash")
        if not trash_dir.is_dir():
            trash_dir = Path.home() / ".Trash"
            trash_dir.mkdir(exist_ok=True)
        self.addCleanup(lambda: self.root.exists() and shutil.move(str(self.root), str(trash_dir / self.root.name)))
        self.apps = self.root / "Applications"
        self.home = self.root / "home"
        self.repo = self.root / "repo"
        self.shims = self.root / "shims"
        self.log = self.root / "events.log"
        for d in (self.apps, self.home / ".Trash", self.repo / "apps/macos/scripts",
                  self.repo / "script", self.shims):
            d.mkdir(parents=True, exist_ok=True)
        self.cli = self.root / "checklist"
        self.cli.write_text("cli")
        self.cli.chmod(0o755)
        self._install_existing_app()
        self._install_repo_stubs()
        self._install_shims()
        self.script = self.root / "mac_stage_and_install.sh"
        patched = (
            SCRIPT.read_text()
            .replace("/Applications", str(self.apps))
            .replace("/usr/libexec/PlistBuddy", str(self.shims / "PlistBuddy"))
            .replace(
                "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister",
                str(self.shims / "lsregister"),
            )
        )
        self.script.write_text(patched)
        self.script.chmod(0o755)

    def _install_existing_app(self):
        app = self.apps / "Checklist.app/Contents"
        (app / "MacOS").mkdir(parents=True)
        (app / "Resources").mkdir(parents=True)
        (app / "MacOS/ChecklistApp").write_text("old-app")
        (app / "Info.plist").write_text("org.checklist.app")

    def _install_repo_stubs(self):
        staged = self.root / "stage-work/Checklist.app/Contents"
        (staged / "MacOS").mkdir(parents=True)
        (staged / "Resources/WebApp").mkdir(parents=True)
        write_exec(staged / "MacOS/ChecklistApp", "exit 0\n")
        write_exec(staged / "MacOS/checklist", "exit 0\n")
        write_exec(self.shims / "uuidgen", "echo disposable\n")
        (staged / "Resources/AppIcon.icns").write_text("icon")
        (self.repo / "apps/macos/scripts/stage.py").write_text(
            f'from pathlib import Path\n'
            f'Path({str(self.log)!r}).open("a").write("stage\\n")\n'
            f'print("Stage: {staged.parent}")\n'
            f'print("Signed bundle SHA-256: {BUNDLE_SHA}")\n'
            f'def verify_no_keychain_imports(path):\n'
            f'    Path({str(self.log)!r}).open("a").write("keychain_check\\n")\n'
        )
        (self.repo / "apps/macos/scripts/web_assets.py").write_text(
            f'import os, sys\n'
            f'from pathlib import Path\n'
            f'Path({str(self.log)!r}).open("a").write("web_assets\\n")\n'
            f'if os.environ.get("FAIL_WEB_ASSETS") == "1": sys.exit(1)\n'
        )
        (self.repo / "script/retire_old_bundles.py").write_text("import sys; sys.exit(0)\n")

    def _install_shims(self):
        log = str(self.log)
        write_exec(self.shims / "security", 'echo "  1) 0123456789ABCDEF0123456789ABCDEF01234567 \\"Developer ID Application: Test (M97PTQ2G59)\\""\n')
        write_exec(self.shims / "PlistBuddy", 'echo "org.checklist.app"\n')
        write_exec(self.shims / "lsregister", 'exit 0\n')
        write_exec(self.shims / "ditto", f'printf "ditto\\n" >> {log}\ncp -R "$1" "$2"\n')
        write_exec(self.shims / "codesign", f'if [[ "$1" == -d ]]; then echo "TeamIdentifier=M97PTQ2G59"; exit 0; fi\nprintf "codesign_verify %s\\n" "$4" >> {log}\nexit 0\n')
        write_exec(self.shims / "pgrep", f'printf "pgrep\\n" >> {log}\nif [[ "${{APP_RUNNING:-0}}" == 1 && ! -f {self.root}/stopped ]]; then exit 0; fi\nexit 1\n')
        write_exec(self.shims / "osascript", f'printf "quit\\n" >> {log}\ntouch {self.root}/stopped\nexit 0\n')
        write_exec(self.shims / "pkill", f'printf "pkill\\n" >> {log}\nexit 0\n')
        write_exec(self.shims / "lipo", f'printf "lipo\\n" >> {log}\nif [[ "${{FAIL_LIPO:-0}}" == 1 ]]; then echo "arm64"; else echo "arm64 x86_64"; fi\n')
        write_exec(self.shims / "open", f'printf "open %s\\n" "$*" >> {log}\nexit 0\n')

    def _run_install(self, *args, **extra_env):
        env = {
            **os.environ,
            "HOME": str(self.home),
            "PATH": f"{self.shims}:{os.environ['PATH']}",
            "FLEET_SIGNING_KEYCHAIN": str(self.root / "fake.keychain"),
            **extra_env,
        }
        return subprocess.run(
            ["bash", str(self.script), str(self.repo), str(self.cli), *args],
            cwd=self.root, env=env, capture_output=True, text=True, timeout=30, check=False,
        )

    def _events(self):
        return self.log.read_text().splitlines() if self.log.exists() else []

    def test_failed_desktop_continuity_stops_install_before_swap(self):
        binaries = self.root / "stage-work/Checklist.app/Contents/MacOS"
        write_exec(binaries / "checklist", '[[ "$1" == "--version" ]]\n')
        write_exec(binaries / "ChecklistApp", f'echo "$1" >> {self.log}\n[[ "$1" == "--smoke-test" ]]\n')
        write_exec(self.shims / "uuidgen", "echo disposable\n")
        result = self._run_install("", "install", APP_RUNNING="1")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self._events(), ["stage", "--verify-continuity", "--smoke-test"])
        self.assertEqual((self.apps / "Checklist.app/Contents/MacOS/ChecklistApp").read_text(), "old-app")
        self.assertTrue((self.home / ".Trash/stage-work-disposable").is_dir())

    def test_desktop_check_only_retires_stage_without_touching_installation(self):
        binaries = self.root / "stage-work/Checklist.app/Contents/MacOS"
        write_exec(binaries / "checklist", '[[ "$1" == "--version" ]]\n')
        write_exec(binaries / "ChecklistApp", f'echo "$1" >> {self.log}\n')
        write_exec(self.shims / "uuidgen", "echo disposable\n")
        result = self._run_install("", "verify", APP_RUNNING="1")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self._events(), ["stage", "--verify-continuity", "--smoke-test"])
        self.assertTrue((self.home / ".Trash/stage-work-disposable/Checklist.app").is_dir())
        self.assertEqual((self.apps / "Checklist.app/Contents/MacOS/ChecklistApp").read_text(), "old-app")

    def test_disposable_fixture_runs_on_the_same_signed_stage(self):
        binaries = self.root / "stage-work/Checklist.app/Contents/MacOS"
        write_exec(binaries / "checklist", '[[ "$1" == "--version" ]]\n')
        write_exec(binaries / "ChecklistApp", f'echo "$*" >> {self.log}\n')
        write_exec(self.shims / "uuidgen", "echo disposable\n")
        self.cli = self.root / "products/checklist"
        write_exec(self.cli, "exit 0\n")
        fixture = self.root / "fixture.pem"
        fixture.write_text("fixture CA")
        result = self._run_install("", "verify", APP_RUNNING="1")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self._events(), ["stage", "--verify-continuity", "--smoke-test",
                                          f"--smoke-test --fixture-ca {fixture}"])

    def test_running_app_quits_only_after_checks_and_relaunches_after_swap(self):
        res = self._run_install(APP_RUNNING="1")
        self.assertEqual(res.returncode, 0, res.stderr)
        events = self._events()
        self.assertLess(events.index("keychain_check"), events.index("quit"))
        self.assertLess(events.index("web_assets"), events.index("quit"))
        self.assertLess(events.index("lipo"), events.index(f"open -g -a {self.apps}/Checklist.app"))
        self.assertIn("exit 0", (self.apps / "Checklist.app/Contents/MacOS/ChecklistApp").read_text())

    def test_non_running_app_does_not_quit_or_relaunch(self):
        res = self._run_install(APP_RUNNING="0")
        self.assertEqual(res.returncode, 0, res.stderr)
        events = self._events()
        self.assertNotIn("quit", events)
        self.assertFalse([e for e in events if e.startswith("open ")])
        self.assertIn("exit 0", (self.apps / "Checklist.app/Contents/MacOS/ChecklistApp").read_text())

    def test_rollback_after_swap_restores_and_relaunches_when_running(self):
        res = self._run_install(APP_RUNNING="1", FAIL_LIPO="1")
        self.assertNotEqual(res.returncode, 0)
        events = self._events()
        self.assertIn("quit", events)
        self.assertIn(f"open -g -a {self.apps}/Checklist.app", events)
        self.assertEqual((self.apps / "Checklist.app/Contents/MacOS/ChecklistApp").read_text(), "old-app")

    def test_rollback_after_swap_does_not_relaunch_when_not_running(self):
        res = self._run_install(APP_RUNNING="0", FAIL_LIPO="1")
        self.assertNotEqual(res.returncode, 0)
        events = self._events()
        self.assertFalse([e for e in events if e.startswith("open ")])
        self.assertEqual((self.apps / "Checklist.app/Contents/MacOS/ChecklistApp").read_text(), "old-app")

    def test_pre_swap_failure_never_quits_running_app(self):
        res = self._run_install(APP_RUNNING="1", FAIL_WEB_ASSETS="1")
        self.assertNotEqual(res.returncode, 0)
        events = self._events()
        self.assertNotIn("pgrep", events)
        self.assertNotIn("quit", events)
        self.assertEqual((self.apps / "Checklist.app/Contents/MacOS/ChecklistApp").read_text(), "old-app")


if __name__ == "__main__":
    unittest.main()
