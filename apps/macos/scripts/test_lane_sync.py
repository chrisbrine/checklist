import contextlib
import io
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import lane_sync


SCRIPTS = Path(__file__).resolve().parent
WARM = ["--exclude", "apps/macos/.build", "--exclude", ".local"]


def write(path, text="x"):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)


def executable(path, text):
    write(path, "#!/usr/bin/env bash\n" + text)
    path.chmod(0o755)


class Fixture(unittest.TestCase):
    def setUp(self):
        self.root = Path(tempfile.mkdtemp(prefix="checklist-lane-sync-")).resolve()
        self.addCleanup(self.retire)
        self.source, self.lane, self.trash = self.root / "source", self.root / "lane", self.root / "trash"
        for folder in (self.source, self.lane, self.trash):
            folder.mkdir()

    def retire(self):
        """Move the fixture to Trash; nothing is deleted."""
        trash = Path("/workspaces/.trash") if Path("/workspaces/.trash").is_dir() else Path.home() / ".Trash"
        trash.mkdir(exist_ok=True)
        shutil.move(str(self.root), str(trash / self.root.name))

    def sync(self, *extra):
        return lane_sync.main(["sync", str(self.source), str(self.lane), str(self.root / "scratch"), *WARM, *extra])

    def tree(self, root, *excluded):
        return {path: kind for path, kind in lane_sync.entries(str(root), set(excluded)).items()}


class LaneSyncTests(Fixture):
    def test_removed_retyped_and_changed_entries_move_to_trash_and_build_folders_stay(self):
        write(self.source / "apps/macos/Package.swift", "new")
        write(self.source / "apps/macos/name with spaces\nand newline.txt", "kept")
        write(self.source / "apps/macos/was-file/inner.swift")
        write(self.source / "apps/macos/was-dir", "now a file")
        write(self.source / "apps/macos/added.swift")
        (self.source / "apps/macos/link").symlink_to("Package.swift")
        write(self.lane / "apps/macos/Package.swift", "old")
        write(self.lane / "apps/macos/name with spaces\nand newline.txt", "kept")
        write(self.lane / "apps/macos/was-file", "a file")
        write(self.lane / "apps/macos/was-dir/inner.swift")
        write(self.lane / "apps/macos/CL-703 removed sentinel.txt")
        write(self.lane / "apps/macos/gone/gone/deeper/file.swift")
        write(self.lane / "apps/macos/scripts/__pycache__/stage.cpython-39.pyc")
        (self.lane / "apps/macos/link").symlink_to("added.swift")
        write(self.lane / "apps/macos/.build/debug/ChecklistApp", "warm")
        write(self.lane / ".local/cli/server/target/release/checklist", "warm")

        self.assertEqual(self.sync("--retire-to", str(self.trash)), 0)

        self.assertEqual(lane_sync.differences(str(self.source), str(self.lane), {"apps/macos/.build", ".local"}), [])
        self.assertEqual((self.lane / "apps/macos/.build/debug/ChecklistApp").read_text(), "warm")
        self.assertEqual((self.lane / ".local/cli/server/target/release/checklist").read_text(), "warm")
        self.assertEqual(os.readlink(self.lane / "apps/macos/link"), "Package.swift")
        [retired] = list(self.trash.iterdir())
        self.assertTrue(retired.name.startswith("checklist-scratch-"))
        self.assertFalse((self.root / "scratch").exists())
        moved = self.tree(retired / "removed")
        for path in ("apps/macos/CL-703 removed sentinel.txt", "apps/macos/gone/gone/deeper/file.swift",
                     "apps/macos/scripts/__pycache__/stage.cpython-39.pyc", "apps/macos/was-file",
                     "apps/macos/was-dir/inner.swift"):
            self.assertIn(path, moved)
        self.assertEqual((retired / "replaced/apps/macos/Package.swift").read_text(), "old")
        self.assertEqual(os.readlink(retired / "replaced/apps/macos/link"), "added.swift")

    def test_equal_lane_leaves_nothing_in_trash(self):
        write(self.source / "apps/macos/Package.swift")
        write(self.lane / "apps/macos/Package.swift")
        self.assertEqual(self.sync("--retire-to", str(self.trash)), 0)
        self.assertEqual(list(self.trash.iterdir()), [])
        self.assertEqual(sorted(p.name for p in (self.root / "scratch").iterdir()), ["removed", "replaced"])

    def test_a_used_scratch_folder_is_refused(self):
        write(self.source / "a")
        (self.root / "scratch/removed").mkdir(parents=True)
        self.assertEqual(self.sync(), 2)
        self.assertFalse((self.lane / "a").exists())

    def test_an_existing_scratch_folder_with_a_file_is_refused(self):
        write(self.source / "a")
        write(self.root / "scratch/preexisting.txt", "keep")
        self.assertEqual(self.sync(), 2)
        self.assertFalse((self.lane / "a").exists())
        self.assertEqual((self.root / "scratch/preexisting.txt").read_text(), "keep")

    def test_a_folder_holding_a_build_folder_keeps_it_and_moves_the_rest(self):
        write(self.source / "README")
        write(self.lane / "apps/macos/Sources/Old.swift")
        write(self.lane / "apps/macos/.build/warm", "warm")
        self.assertEqual(self.sync(), 0)
        self.assertEqual((self.lane / "apps/macos/.build/warm").read_text(), "warm")
        self.assertFalse((self.lane / "apps/macos/Sources").exists())
        self.assertTrue((self.root / "scratch/removed/apps/macos/Sources/Old.swift").is_file())

    def test_a_build_folder_parent_that_the_source_retypes_is_refused(self):
        write(self.source / "apps", "a file")
        write(self.lane / "apps/macos/.build/warm", "warm")
        self.assertEqual(self.sync(), 2)
        self.assertEqual((self.lane / "apps/macos/.build/warm").read_text(), "warm")

    def test_diff_reports_each_kind_of_difference_and_ignores_build_folders(self):
        write(self.source / "same")
        write(self.lane / "same")
        self.assertEqual(lane_sync.main(["diff", str(self.source), str(self.lane), *WARM]), 0)
        write(self.lane / "apps/macos/.build/x")
        write(self.lane / ".local/y")
        self.assertEqual(lane_sync.main(["diff", str(self.source), str(self.lane), *WARM]), 0)
        write(self.source / "added")
        write(self.source / "changed", "new")
        write(self.lane / "changed", "old")
        write(self.source / "retyped/inner")
        write(self.lane / "retyped")
        write(self.lane / "removed dir/file")
        found = lane_sync.differences(str(self.source), str(self.lane), {"apps/macos/.build", ".local"})
        self.assertEqual(found, ["removed removed dir", "removed removed dir/file", "added added",
                                 "changed changed", "type retyped", "added retyped/inner"])
        self.assertEqual(lane_sync.main(["diff", str(self.source), str(self.lane), *WARM]), 1)

    def _hold_lock(self, lock_path):
        holder = subprocess.Popen(
            [sys.executable, "-c",
             "import fcntl, sys; f = open(sys.argv[1], 'a+'); fcntl.flock(f, fcntl.LOCK_EX); "
             "print('locked', flush=True); sys.stdin.read()",
             str(lock_path)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
        )
        self.assertEqual(holder.stdout.readline().strip(), "locked")
        return holder

    def test_sync_refuses_when_mac_deploy_lock_held_and_succeeds_with_lease_or_free_lock(self):
        lock_path = self.lane.parent / ".mac-deploy.lock"
        lock_path.touch()
        write(self.source / "apps/macos/Package.swift", "new")
        write(self.lane / "apps/macos/Package.swift", "old")

        holder = self._hold_lock(lock_path)
        try:
            env_without_lease = {k: v for k, v in os.environ.items() if k != "FLEET_CHECKLIST_MAC_LEASE_FD"}
            err = io.StringIO()
            with patch.dict(os.environ, env_without_lease, clear=True), contextlib.redirect_stderr(err):
                self.assertEqual(self.sync(), 2)
            self.assertIn("Mac deployment holds .mac-deploy.lock", err.getvalue())
            self.assertEqual((self.lane / "apps/macos/Package.swift").read_text(), "old")
            self.assertFalse((self.root / "scratch").exists())

            with patch.dict(os.environ, {"FLEET_CHECKLIST_MAC_LEASE_FD": "9"}):
                self.assertEqual(self.sync(), 0)
            self.assertEqual((self.lane / "apps/macos/Package.swift").read_text(), "new")
        finally:
            holder.stdin.close()
            holder.stdout.close()
            holder.wait(timeout=10)

        write(self.source / "apps/macos/Package.swift", "after-release")
        env_without_lease = {k: v for k, v in os.environ.items() if k != "FLEET_CHECKLIST_MAC_LEASE_FD"}
        with patch.dict(os.environ, env_without_lease, clear=True):
            rc = lane_sync.main(["sync", str(self.source), str(self.lane), str(self.root / "scratch-free"), *WARM])
        self.assertEqual(rc, 0)
        self.assertEqual((self.lane / "apps/macos/Package.swift").read_text(), "after-release")


class DriverTests(Fixture):
    """Run the shell scripts with shims for the Mac-only tools."""

    def home_layout(self):
        home = self.root / "home"
        cache = home / "Library/Caches/ChecklistBuild"
        (home / ".Trash").mkdir(parents=True)
        cache.mkdir(parents=True)
        shims = self.root / "shims"
        executable(shims / "lockf", 'shift; shift; [[ "$1" == "-s" || "$1" == "-k" ]] && shift; exit 0\n')
        # Keep the real home for an rsync wrapper that resolves its binary through $HOME.
        executable(shims / "rsync", f'HOME={Path.home()} exec {shutil.which("rsync")} "$@"\n')
        return home, cache, shims

    def run_script(self, script, args, home, shims, **extra):
        env = {**os.environ, "HOME": str(home), "PATH": f"{shims}:{os.environ['PATH']}", **extra}
        lease = os.open(self.root / "lease", os.O_CREAT | os.O_WRONLY)
        self.addCleanup(os.close, lease)
        # A deploy run exports its own lease descriptor, which this child does not inherit.
        env["FLEET_CHECKLIST_MAC_LEASE_FD"] = str(lease)
        return subprocess.run(["bash", str(script), *args], env=env, pass_fds=(lease,), capture_output=True,
                              text=True, timeout=120)

    def test_remote_driver_syncs_without_delete_runs_checks_and_the_cli_step(self):
        home, cache, shims = self.home_layout()
        incoming = cache / "incoming.TEST01"
        repo = cache / "repo"
        log = self.root / "calls.log"
        stub = f'printf "%s\\n" "$(basename "$0") $*" >> {log}\n'
        write(incoming / "source/apps/macos/scripts/check_deploy.py", f"import os, sys\nopen({str(log)!r}, 'a')"
              ".write('check_deploy ' + ' '.join(sys.argv[1:]) + ' cwd=' + os.getcwd() + '\\n')\n")
        executable(incoming / "source/apps/macos/scripts/build_mac_cli.sh", stub)
        write(incoming / "cli/server/Cargo.lock")
        shutil.copy(SCRIPTS / "lane_sync.py", incoming / "lane_sync.py")
        driver = (SCRIPTS / "deploy_mac_remote.sh").read_text().replace("/usr/bin/lockf", str(shims / "lockf"))
        write(incoming / "run.sh", driver)
        write(repo / "apps/macos/CL-703-removed-sentinel.txt")
        write(repo / "apps/macos/.build/warm", "warm")
        write(repo / ".local/cli/server/target/warm", "warm")

        result = self.run_script(incoming / "run.sh", [str(incoming), "a" * 40, "check"], home, shims)

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"Check-only run passed for {'a' * 40}", result.stdout)
        self.assertFalse(incoming.exists())
        trash = sorted(p.name for p in (home / ".Trash").iterdir())
        self.assertTrue(trash[0].startswith("checklist-swift-lane-"), trash)
        self.assertTrue((home / ".Trash" / trash[0] / "removed/apps/macos/CL-703-removed-sentinel.txt").is_file())
        self.assertEqual(trash[1], "incoming.TEST01")
        self.assertEqual((repo / "apps/macos/.build/warm").read_text(), "warm")
        self.assertEqual((repo / ".local/cli/server/target/warm").read_text(), "warm")
        calls = log.read_text().splitlines()
        self.assertEqual(calls[0], f"check_deploy --check-only cwd={repo / 'apps/macos'}")
        self.assertEqual(calls[1], f"build_mac_cli.sh {incoming}/cli/server {incoming}/cli")

    def test_cli_build_syncs_the_rust_lane_and_keeps_target_warm(self):
        home, cache, shims = self.home_layout()
        scripts = self.root / "scripts"
        for name in ("build_mac_cli.sh", "lane_sync.py", "bounded.py"):
            write(scripts / name, (SCRIPTS / name).read_text())
        cargo_log = self.root / "cargo.log"
        executable(shims / "sw_vers", "echo 27.0.1\n")
        executable(shims / "xcrun", "echo 27.3\n")
        executable(shims / "rustc", "echo rustc 1.99.0\n")
        executable(shims / "shasum", 'echo "feed  $3"\n')
        executable(shims / "cargo", '[[ "$1" == -V ]] && { echo cargo 1.99.0; exit 0; }\n'
                   f'echo "$* strip=${{CARGO_PROFILE_RELEASE_STRIP:-}}" >> {cargo_log}\n'
                   '[[ "$1" == build ]] || exit 0\n'
                   'mkdir -p target/aarch64-apple-darwin/release\n'
                   'printf "#!/bin/sh\\necho checklist 9.9.9\\n" > target/aarch64-apple-darwin/release/checklist\n'
                   'chmod +x target/aarch64-apple-darwin/release/checklist\n')
        lane = cache / "repo/.local/cli/server"
        write(lane / "target/warm", "warm")
        write(lane / "crates/gone/gone/src/deep/lib.rs")
        write(lane / "Cargo.lock", "old")
        export = self.root / "export/server"
        write(export / "Cargo.lock", "new")
        write(export / "crates/kept/src/lib.rs")

        result = self.run_script(scripts / "build_mac_cli.sh", [str(export), str(self.root / "cli")], home, shims)

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("checklist 9.9.9 feed  target/aarch64-apple-darwin/release/checklist", result.stdout)
        self.assertEqual(lane_sync.differences(str(export), str(lane), {"target"}), [])
        self.assertEqual((lane / "target/warm").read_text(), "warm")
        [retired] = list((home / ".Trash").iterdir())
        self.assertTrue((retired / "removed/crates/gone/gone/src/deep/lib.rs").is_file())
        self.assertEqual((retired / "replaced/Cargo.lock").read_text(), "old")
        self.assertEqual(cargo_log.read_text().splitlines(), [
            "fetch --locked --target aarch64-apple-darwin strip=",
            "build --offline --locked --release --target aarch64-apple-darwin -p checklist-cli strip=none"])

    def test_prepare_and_install_verify_lane_diff_without_delete(self):
        home, cache, shims = self.home_layout()
        incoming = cache / "incoming.TEST02"
        repo = cache / "repo"
        log = self.root / "install.log"
        sha = "b" * 40
        write(incoming / "source/apps/macos/scripts/check_deploy.py", f"open({str(log)!r}, 'a').write('prepare\\n')\n")
        executable(incoming / "source/apps/macos/scripts/mac_stage_and_install.sh",
                   f'printf "install %s %s\\n" "$1" "$2" >> {log}\n')
        shutil.copy(SCRIPTS / "lane_sync.py", incoming / "lane_sync.py")
        driver = (SCRIPTS / "deploy_mac_remote.sh").read_text().replace("/usr/bin/lockf", str(shims / "lockf"))
        write(incoming / "run.sh", driver)
        write(repo / "apps/macos/old-before-prepare.txt", "old")

        prep = self.run_script(incoming / "run.sh", [str(incoming), sha, "prepare"], home, shims)
        self.assertEqual(prep.returncode, 0, prep.stderr)
        self.assertEqual((incoming / "checked-source").read_text().strip(), sha)
        trash = sorted(p.name for p in (home / ".Trash").iterdir())
        self.assertTrue(trash and trash[0].startswith("checklist-swift-lane-"), trash)
        self.assertTrue((home / ".Trash" / trash[0] / "removed/apps/macos/old-before-prepare.txt").is_file())

        # Tampering with the lane after prepare must fail closed before staging/install.
        write(repo / "apps/macos/tampered.txt", "drift")
        bad = self.run_script(incoming / "run.sh", [str(incoming), sha, "install"], home, shims)
        self.assertNotEqual(bad.returncode, 0)
        self.assertIn("Mac source changed after the unsigned checks", bad.stderr)
        self.assertEqual(log.read_text().splitlines(), ["prepare"])
        self.assertFalse(incoming.exists())

        # A clean prepare followed by install runs mac_stage_and_install.sh and retires incoming.
        incoming2 = cache / "incoming.TEST03"
        write(incoming2 / "source/apps/macos/scripts/check_deploy.py", f"open({str(log)!r}, 'a').write('prepare2\\n')\n")
        executable(incoming2 / "source/apps/macos/scripts/mac_stage_and_install.sh",
                   f'printf "install %s %s\\n" "$1" "$2" >> {log}\n')
        shutil.copy(SCRIPTS / "lane_sync.py", incoming2 / "lane_sync.py")
        write(incoming2 / "run.sh", driver)
        prep2 = self.run_script(incoming2 / "run.sh", [str(incoming2), sha, "prepare"], home, shims)
        self.assertEqual(prep2.returncode, 0, prep2.stderr)
        inst = self.run_script(incoming2 / "run.sh", [str(incoming2), sha, "install"], home, shims)
        self.assertEqual(inst.returncode, 0, inst.stderr)
        self.assertFalse(incoming2.exists())
        self.assertEqual(log.read_text().splitlines(), [
            "prepare", "prepare2", f"install {repo} /Library/ChecklistMachine/checklist"])

    def test_no_deploy_script_passes_delete_to_rsync(self):
        for name in ("deploy_mac.sh", "deploy_mac_remote.sh", "build_mac_cli.sh", "lane_sync.py"):
            code = [line for line in (SCRIPTS / name).read_text().splitlines() if not line.lstrip().startswith("#")]
            self.assertFalse([line for line in code if "--delete" in line and "rsync" in line], name)
        launcher = (SCRIPTS / "deploy_mac.sh").read_text()
        self.assertIn('cp "$tools/lane_sync.py" "$tmp_export/lane_sync.py"', launcher)


if __name__ == "__main__":
    sys.exit(unittest.main())
