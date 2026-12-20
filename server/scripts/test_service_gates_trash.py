"""Tests for the shared server/scripts fixture directory helper (CL-795, CL-797)."""

import errno
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

import service_gates_trash
from service_gates_trash import make_fixture_dir, retire_sync_fixture


class FixtureTrashTests(unittest.TestCase):
    def setUp(self):
        self.sandbox = make_fixture_dir(self, "checklist-trash-test-")

    def _layout(self, fixture_rel: str, *, with_workspace_trash: bool = True):
        workspace_trash = self.sandbox / ("workspaces-trash" if with_workspace_trash else "missing-trash")
        if with_workspace_trash:
            workspace_trash.mkdir(exist_ok=True)
        fixture = self.sandbox / fixture_rel
        fixture.mkdir(parents=True)
        fake_home = self.sandbox / "home"
        fake_home.mkdir(exist_ok=True)
        return fixture, workspace_trash, fake_home

    def test_make_fixture_dir_uses_tmpdir_not_home(self):
        custom_tmp = self.sandbox / "custom-tmp"
        custom_tmp.mkdir()
        saved_tempdir = tempfile.tempdir

        def restore_tempdir():
            tempfile.tempdir = saved_tempdir

        self.addCleanup(restore_tempdir)
        tempfile.tempdir = None
        with mock.patch.dict(os.environ, {"TMPDIR": str(custom_tmp)}):
            fixture = make_fixture_dir(self, "checklist-unit-")
        self.assertEqual(fixture.parent, custom_tmp.resolve())
        self.assertTrue(fixture.is_dir())

    def test_under_fleet_task_leaves_fixture_in_tmpdir(self):
        fleet_trash = self.sandbox / ".trash"
        fleet_trash.mkdir()
        fixture, _unused, fake_home = self._layout(".fleet-task-v2-sample/checklist-sqlx-watch-abc")

        moved = retire_sync_fixture(
            fixture, workspace_trash=fleet_trash, home=fake_home, platform="linux",
        )
        self.assertIsNone(moved)
        self.assertTrue(fixture.is_dir())
        self.assertEqual(list(fleet_trash.iterdir()), [])
        self.assertFalse((fake_home / ".Trash").exists())

    def test_outside_fleet_task_renames_into_workspace_trash_on_same_mount(self):
        fixture, workspace_trash, fake_home = self._layout("plain-tmp/checklist-sqlx-watch-def")
        (fixture / "marker.txt").write_text("ok")

        moved = retire_sync_fixture(
            fixture, workspace_trash=workspace_trash, home=fake_home, platform="linux",
        )
        self.assertEqual(moved, workspace_trash / fixture.name)
        self.assertFalse(fixture.exists())
        self.assertEqual((moved / "marker.txt").read_text(), "ok")
        self.assertFalse((fake_home / ".Trash").exists())

    def test_outside_fleet_task_uses_home_trash_on_macos_without_workspace_trash(self):
        fixture, missing_trash, fake_home = self._layout(
            "plain-tmp/checklist-gate-sync-ghi", with_workspace_trash=False,
        )

        moved = retire_sync_fixture(
            fixture, workspace_trash=missing_trash, home=fake_home, platform="darwin",
        )
        self.assertEqual(moved, fake_home / ".Trash" / fixture.name)
        self.assertFalse(fixture.exists())
        self.assertTrue(moved.is_dir())

    def test_outside_fleet_task_on_linux_without_workspace_trash_leaves_fixture(self):
        fixture, missing_trash, fake_home = self._layout(
            "plain-tmp/checklist-gate-sync-jkl", with_workspace_trash=False,
        )

        moved = retire_sync_fixture(
            fixture, workspace_trash=missing_trash, home=fake_home, platform="linux",
        )
        self.assertIsNone(moved)
        self.assertTrue(fixture.is_dir())
        self.assertFalse((fake_home / ".Trash").exists())

    def test_cross_mount_rename_leaves_fixture_without_deleting_or_using_home_trash(self):
        fixture, workspace_trash, fake_home = self._layout("plain-tmp/checklist-sqlx-watch-mno")

        with mock.patch.object(
            service_gates_trash, "_rename_noreplace", side_effect=OSError(errno.EXDEV, "cross-device"),
        ):
            moved = retire_sync_fixture(
                fixture, workspace_trash=workspace_trash, home=fake_home, platform="linux",
            )
        self.assertIsNone(moved)
        self.assertTrue(fixture.is_dir())
        self.assertEqual(list(workspace_trash.iterdir()), [])
        self.assertFalse((fake_home / ".Trash").exists())

    def _collision_layout(self, suffix: str):
        fixture, workspace_trash, fake_home = self._layout(f"plain-tmp/checklist-gate-sync-{suffix}")
        (fixture / "marker.txt").write_text("fixture")
        existing = workspace_trash / fixture.name
        existing.mkdir()
        return fixture, workspace_trash, fake_home, existing, existing.stat()

    def _assert_collision_kept_both(self, moved, fixture, existing, before):
        after = existing.stat()
        self.assertTrue(existing.is_dir())
        self.assertEqual((after.st_ino, after.st_dev), (before.st_ino, before.st_dev))
        self.assertEqual(list(existing.iterdir()), [])
        if moved is None:
            self.assertEqual((fixture / "marker.txt").read_text(), "fixture")
            return
        self.assertNotEqual(moved, existing)
        self.assertFalse(moved.is_relative_to(existing))
        self.assertTrue(moved.is_relative_to(existing.parent))
        self.assertFalse(fixture.exists())
        self.assertEqual((moved / "marker.txt").read_text(), "fixture")

    def test_collision_with_existing_empty_trash_dir_never_replaces_it(self):
        fixture, workspace_trash, fake_home, existing, before = self._collision_layout("pqr")

        moved = retire_sync_fixture(
            fixture, workspace_trash=workspace_trash, home=fake_home, platform=sys.platform,
        )
        self._assert_collision_kept_both(moved, fixture, existing, before)
        self.assertIsNotNone(moved)
        self.assertTrue(moved.parent.name.startswith(f"{fixture.name}-"))

    def test_collision_without_native_noreplace_uses_unique_folder(self):
        fixture, workspace_trash, fake_home, existing, before = self._collision_layout("stu")

        with mock.patch.object(service_gates_trash, "_native_noreplace", return_value=None):
            moved = retire_sync_fixture(
                fixture, workspace_trash=workspace_trash, home=fake_home, platform="linux",
            )
        self._assert_collision_kept_both(moved, fixture, existing, before)
        self.assertEqual(moved.parent.parent, workspace_trash)

    def test_native_noreplace_refuses_an_existing_empty_dir(self):
        if service_gates_trash._native_noreplace(sys.platform) is None:
            self.skipTest("no no-replace rename on this platform")
        source = self.sandbox / "source-dir"
        target = self.sandbox / "target-dir"
        source.mkdir()
        target.mkdir()
        before = target.stat().st_ino
        try:
            with self.assertRaises(FileExistsError):
                service_gates_trash._rename_noreplace(source, target)
        finally:
            self.assertTrue(source.is_dir())
            self.assertEqual(target.stat().st_ino, before)

    def test_unique_folder_cross_mount_leaves_fixture_in_place(self):
        fixture, workspace_trash, fake_home = self._layout("plain-tmp/checklist-sqlx-watch-vwx")
        (fixture / "marker.txt").write_text("fixture")

        with mock.patch.object(service_gates_trash, "_native_noreplace", return_value=None), \
                mock.patch.object(os, "rename", side_effect=OSError(errno.EXDEV, "cross-device")):
            moved = retire_sync_fixture(
                fixture, workspace_trash=workspace_trash, home=fake_home, platform="linux",
            )
        self.assertIsNone(moved)
        self.assertEqual((fixture / "marker.txt").read_text(), "fixture")

    def test_missing_fixture_returns_none(self):
        missing = self.sandbox / "does-not-exist"
        self.assertIsNone(retire_sync_fixture(missing))


if __name__ == "__main__":
    unittest.main()
