"""Trash route of the skill installer: `/workspaces/.trash/` in containers, `~/.Trash` on macOS (CL-330).

These tests call the Trash module in process with a fixture container Trash and a fixture
home, so they never write to the real home or the shared container Trash.
"""
import os
import unittest
from unittest import mock

from skill_install_fixture import SkillInstallFixture, files_of

from skill_install import trash
from skill_install.common import SkillError


class TrashRouteTests(SkillInstallFixture):
    def setUp(self):
        super().setUp()
        self.container_trash = self.root / 'workspaces/.trash'
        self.copy = self.home / '.claude/skills/checklist'
        self.old_copy(self.copy)
        self.kept = files_of(self.copy)
        environment = {key: value for key, value in os.environ.items() if key != 'CHECKLIST_TRASH_DIR'}
        for patcher in (mock.patch.dict(os.environ, environment, clear=True),
                        mock.patch.object(trash, 'CONTAINER_TRASH', self.container_trash)):
            patcher.start()
            self.addCleanup(patcher.stop)

    def move_on(self, platform):
        with mock.patch.object(trash.sys, 'platform', platform):
            return trash.move_to_trash(self.copy, 'claude', self.home)

    def test_route_is_home_trash_on_macos_and_container_trash_on_linux(self):
        self.assertEqual(trash.trash_root('darwin', self.home), self.home / '.Trash')
        with self.assertRaisesRegex(SkillError, 'no Trash route on this host'):
            trash.trash_root('linux', self.home)
        self.container_trash.mkdir(parents=True)
        self.assertEqual(trash.trash_root('linux', self.home), self.container_trash)
        self.assertEqual(trash.trash_root('darwin', self.home), self.home / '.Trash')

    def test_container_replacement_moves_the_old_copy_to_the_container_trash(self):
        self.container_trash.mkdir(parents=True)
        moved = self.move_on('linux')
        self.assertEqual(moved.parent, self.container_trash)
        self.assertTrue(moved.name.startswith('checklist-skill-claude-'))
        self.assertEqual(files_of(moved), self.kept)
        self.assertFalse(self.copy.exists())
        self.assertFalse((self.home / '.Trash').exists(), 'a container never uses ~/.Trash')

    def test_macos_replacement_moves_the_old_copy_to_the_home_trash(self):
        self.container_trash.mkdir(parents=True)
        moved = self.move_on('darwin')
        self.assertEqual(moved.parent, self.home / '.Trash')
        self.assertEqual(files_of(moved), self.kept)
        self.assertEqual(list(self.container_trash.iterdir()), [])

    def test_linux_without_a_container_trash_refuses_and_keeps_the_copy(self):
        with self.assertRaisesRegex(SkillError, 'no Trash route on this host'):
            self.move_on('linux')
        self.assertEqual(files_of(self.copy), self.kept)
        self.assertFalse((self.home / '.Trash').exists())

    def test_explicit_trash_folder_overrides_the_platform_route(self):
        self.container_trash.mkdir(parents=True)
        os.environ['CHECKLIST_TRASH_DIR'] = str(self.trash)
        moved = self.move_on('linux')
        self.assertEqual(moved.parent, self.trash)
        self.assertEqual(list(self.container_trash.iterdir()), [])


if __name__ == '__main__':
    unittest.main()
