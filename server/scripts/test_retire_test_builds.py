"""Only retire proven, superseded tests under the warm Cargo profile locks."""

import contextlib
import fcntl
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import time
import unittest
from unittest.mock import patch

import retire_test_builds as cleanup
from service_gates_trash import make_fixture_dir


@unittest.skipUnless(sys.platform.startswith("linux"), "Linux Cargo profile")
class TestBuilds(unittest.TestCase):
    def setUp(self):
        root = make_fixture_dir(self, "checklist-outputs-")
        self.trash = root / "trash"
        self.trash.mkdir()
        self.profile = root / "target/debug"
        self.profile.mkdir(parents=True)
        (self.profile.parent / "CACHEDIR.TAG").write_bytes(cleanup.TAG)
        for lock in cleanup.LOCKS:
            (self.profile / lock).touch()
        self.now = time.time() + cleanup.IDLE + 60
        self.first = self.unit(1)
        self.second = self.unit(2)
        self.third = self.unit(3)

    def unit(self, index, *, library=False, features="[]"):
        package, target = ("checklist-cli", "checklist_cli") if library else ("checklist-difftest", "activity")
        marker = ("test-lib-" if library else "test-integration-test-") + target
        suffix = f"{index:016x}"
        path = self.profile / "deps" / f"{target}-{suffix}"
        path.parent.mkdir(exist_ok=True)
        path.write_bytes(b"test")
        path.chmod(0o755)
        path.with_suffix(".d").write_text(f"{path}.d: crates/{package}/src/test.rs")
        folder = self.profile / ".fingerprint" / f"{package}-{suffix}"
        folder.mkdir(parents=True)
        for name in (marker, "dep-" + marker, "invoked.timestamp"):
            (folder / name).touch()
        (folder / (marker + ".json")).write_text(json.dumps(dict(
            features=features, profile=1, target=1, path=1, rustflags=[], config=1)))
        old = self.now - cleanup.IDLE * 2 + index
        for entry in (path, path.with_suffix(".d"), folder, *folder.iterdir()):
            os.utime(entry, (old, old))
        return folder, path.with_suffix(".d"), path

    def sweep(self, apply=True, cap=0):
        cleanup.sweep(self.profile, self.trash, apply, cap, self.now)

    def test_whole_units_and_only_superseded_versions(self):
        old_lib = self.unit(4, library=True)
        self.unit(5, library=True)
        self.unit(6, library=True)
        alternate = self.unit(7, features="other")
        unknown = self.profile / "deps/helper-0000000000000001"
        unknown.write_text("keep")
        self.sweep(False)
        self.sweep(cap=1000)
        self.assertFalse(list(self.trash.iterdir()))
        self.sweep()
        holder, = self.trash.iterdir()
        for item in self.first + old_lib:
            self.assertFalse(item.exists())
            self.assertTrue((holder / item.relative_to(self.profile)).exists())
        for item in self.second + self.third + alternate + (unknown,):
            self.assertTrue(item.exists())
        self.sweep()
        self.assertEqual(len(list(self.trash.iterdir())), 1)

    def test_reject_links_foreign_data_and_missing_proof(self):
        os.link(self.first[-1], self.profile / "linked")
        self.sweep()
        self.assertTrue(self.first[0].exists())
        link = self.profile.parent / "alias"
        link.symlink_to(self.profile)
        with self.assertRaises(ValueError):
            cleanup.sweep(link, self.trash, True, 0, self.now)
        (self.profile.parent / "CACHEDIR.TAG").write_bytes(b"other")
        with self.assertRaises(ValueError):
            self.sweep()

    def test_read_recently_or_extra_fingerprint_content_is_kept(self):
        binary = self.first[-1]
        modified = binary.stat().st_mtime
        os.utime(binary, (self.now - 60, modified))
        self.sweep()
        os.utime(binary, (modified, modified))
        (self.first[0] / "unexpected").touch()
        self.sweep()
        self.assertFalse(list(self.trash.iterdir()))

    def test_held_lock_or_process_reference_stops_retirement(self):
        for name in cleanup.LOCKS:
            with (self.profile / name).open("r+") as lock:
                fcntl.flock(lock, fcntl.LOCK_EX)
                self.sweep()
                self.assertTrue(self.first[0].exists())
        with subprocess.Popen([sys.executable, "-c", "input()"], cwd=self.profile,
                              stdin=subprocess.PIPE, text=True) as proc:
            try:
                self.sweep()
                self.assertTrue(self.first[0].exists())
            finally:
                proc.communicate("\n", timeout=5)

    def test_partial_failure_reports_error_and_invalidates_before_binary(self):
        with patch.object(cleanup, "_rename_noreplace", side_effect=self.fail_second):
            with self.assertRaisesRegex(OSError, "fixture refusal"):
                self.sweep()
        self.assertFalse(self.first[0].exists())
        self.assertTrue(self.first[-1].exists())
        self.assertTrue(self.second[0].exists())
        errors = io.StringIO()
        with contextlib.redirect_stderr(errors):
            self.sweep()
        pending, = self.profile.glob(".pending-*")
        self.assertIn(str(pending), errors.getvalue())
        self.assertIn(self.first[-1].name, pending.read_text())
        self.assertTrue(self.first[-1].exists())

    def test_replacement_after_fingerprint_is_kept(self):
        fingerprint, _, binary = self.first
        rename = cleanup._rename_noreplace

        def replace(source, dest):
            moved = rename(source, dest)
            if source == fingerprint:
                binary.rename(self.profile / "previous")
                binary.write_bytes(b"new executable")
            return moved

        with patch.object(cleanup, "_rename_noreplace", side_effect=replace):
            with self.assertRaisesRegex(ValueError, "Changed before retirement"):
                self.sweep()
        self.assertEqual(binary.read_bytes(), b"new executable")
        self.assertTrue(self.first[1].exists())

    def test_replacement_inside_rename_is_restored(self):
        binary = self.first[-1]
        rename = cleanup._rename_noreplace

        def replace(source, dest):
            if source == binary:
                binary.rename(self.profile / "previous")
                binary.write_bytes(b"replacement")
            return rename(source, dest)

        with patch.object(cleanup, "_rename_noreplace", side_effect=replace):
            with self.assertRaisesRegex(ValueError, "Restored replacement"):
                self.sweep()
        self.assertEqual(binary.read_bytes(), b"replacement")

    def test_reader_after_inventory_keeps_the_whole_unit(self):
        _, units = cleanup.candidates(self.profile, self.now - cleanup.IDLE)
        with self.first[-1].open("rb") as reader:
            cleanup.retire(units, self.profile, self.trash)
            self.assertEqual(reader.read(), b"test")
        self.assertTrue(all(p.exists() for p in self.first))

    def test_open_fingerprint_member_keeps_the_whole_unit(self):
        _, units = cleanup.candidates(self.profile, self.now - cleanup.IDLE)
        for member in self.first[0].iterdir():
            with self.subTest(member=member.name), member.open("rb"):
                cleanup.retire(units, self.profile, self.trash)
                self.assertTrue(member.exists())
                self.assertTrue(all(p.exists() for p in self.first))

    def test_swapped_fingerprint_member_inside_rename_restores_directory(self):
        folder = self.first[0]
        child = folder / "invoked.timestamp"
        rename = cleanup._rename_noreplace

        def replace(source, dest):
            if source == folder:
                child.rename(self.profile / "previous")
                child.write_text("new invocation")
            return rename(source, dest)

        with patch.object(cleanup, "_rename_noreplace", side_effect=replace):
            with self.assertRaisesRegex(ValueError, "Restored replacement"):
                self.sweep()
        self.assertEqual(child.read_text(), "new invocation")
        self.assertTrue(all(p.exists() for p in self.first))

    def test_new_fingerprint_member_inside_rename_stays_in_profile(self):
        folder = self.first[0]
        rename = cleanup._rename_noreplace

        def insert(source, dest):
            if source == folder:
                (folder / "in-progress").write_text("new data")
            return rename(source, dest)

        with patch.object(cleanup, "_rename_noreplace", side_effect=insert):
            with self.assertRaisesRegex(ValueError, "Restored replacement"):
                self.sweep()
        self.assertEqual((folder / "in-progress").read_text(), "new data")
        self.assertTrue(all(p.exists() for p in self.first))
        self.assertEqual(len(list(self.profile.glob(".pending-*"))), 1)

    def fail_second(self, path, destination):
        if path.suffix == ".d":
            raise OSError("fixture refusal")
        path.rename(destination)
        return True

    def test_replaced_before_move_fails_closed(self):
        _, units = cleanup.candidates(self.profile, self.now - cleanup.IDLE)
        self.first[-1].write_bytes(b"replacement")
        with self.assertRaisesRegex(ValueError, "Changed before retirement"):
            cleanup.retire(units, self.profile, self.trash)
        self.assertTrue(self.first[0].exists())

    def test_fingerprint_content_changed_in_place_fails_closed(self):
        _, units = cleanup.candidates(self.profile, self.now - cleanup.IDLE)
        (self.first[0] / "invoked.timestamp").write_text("new invocation")
        with self.assertRaisesRegex(ValueError, "Changed before retirement"):
            cleanup.retire(units, self.profile, self.trash)
        self.assertTrue(all(path.exists() for path in self.first))


@unittest.skipUnless(Path("/shared/bin/fleet-task").is_file() and Path("/workspaces/.trash").is_dir(),
                     "Fleet workspace")
class RunnerTests(unittest.TestCase):
    def test_task_wrapper_retires_failed_and_interrupted_fixtures(self):
        root = make_fixture_dir(self, "checklist-runner-")
        runner = root / "affected.sh"
        runner.write_text(Path(__file__).with_name("affected.sh").read_text())
        (root / "retire_test_builds.py").write_text("print('preview stub')\n")
        (root / "affected.py").write_text(
            "import os, signal, sys, tempfile\n"
            "from pathlib import Path\n"
            "work = Path(tempfile.gettempdir())\n"
            "print(work, flush=True)\n"
            "(work / 'partial').write_text('fixture')\n"
            "if 'interrupt' in sys.argv: os.kill(os.getpid(), signal.SIGTERM)\n"
            "sys.exit(17)\n"
        )
        env = os.environ.copy()
        for key in ("TMPDIR", "TMP", "TEMP", "CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"):
            env.pop(key, None)
        for mode, expected in (("failure", 17), ("interrupt", 143)):
            result = subprocess.run(["sh", runner, "--run", mode], env=env, check=False,
                                    capture_output=True, text=True, timeout=45)
            self.assertEqual(result.returncode, expected, result.stderr)
            notice, path = result.stdout.splitlines()
            self.assertEqual(notice, "preview stub")
            self.assertFalse(Path(path).exists())
            self.assertTrue((cleanup.WORKSPACE_TRASH / Path(path).name / "partial").is_file())
