"""Install, replace, keep and skip rules of the skill installer (CL-423/CL-330).

Fixture folders only: see `skill_install_fixture.py`.
"""
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import unittest

from skill_install_fixture import NEW_SKILL, RECEIPT, REPO, SCRIPT, SKILL, SkillInstallFixture, files_of

import skill_manifest


class InstallSkillTests(SkillInstallFixture):
    def test_preview_plans_installs_and_writes_nothing(self):
        before = files_of(self.home)
        before_mode = os.stat(self.home).st_mode
        result, rows = self.run_script('--preview')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual({rows['claude']['action'], rows['codex']['action']}, {'install'})
        self.assertEqual(rows['gemini']['action'], 'unavailable')
        self.assertFalse(rows['gemini']['route_available'])
        self.assertEqual((rows['claude']['path'], rows['codex']['path']), (str(self.claude), str(self.codex)))
        self.assertEqual(rows['claude']['source_build']['build_number'], 999)
        self.assertFalse(rows['claude']['applied'])
        self.assertEqual(rows['claude']['skill_digest'], rows['claude']['source_tree_sha256'])
        contract = skill_manifest.server_contract(REPO)
        self.assertEqual(rows['claude']['server_contract'], contract)
        digest = rows['claude']['skill_digest']
        expected_version = skill_manifest.skill_version_label(digest, contract['server_version'])
        self.assertEqual(rows['claude']['skill_version'], expected_version)
        self.assertIn('--apply', rows['claude']['recovery_instruction'])
        self.assertEqual(files_of(self.home), before)
        self.assertFalse((self.home / '.gemini').exists())
        self.assertEqual(os.stat(self.home).st_mode, before_mode)

    def test_apply_installs_both_hosts_with_receipt_then_reports_current(self):
        result, rows = self.run_script('--apply')
        self.assertEqual(result.returncode, 0, result.stderr)
        for host, target in [('claude', self.claude), ('codex', self.codex)]:
            row = rows[host]
            self.assertEqual(row['action'], 'installed')
            self.assertTrue(row['applied'])
            self.assertTrue(row['manifest_valid'] and row['contract_match'])
            self.assertIsNone(row['recovery_instruction'])
            copied = files_of(target)
            receipt = json.loads(copied.pop(RECEIPT))
            self.assertEqual(copied, files_of(self.source))
            self.assertEqual(receipt['source_build']['build_number'], 999)
            self.assertEqual(receipt['server_contract'], skill_manifest.server_contract(REPO))
            self.assertEqual(receipt['installer'], str(SCRIPT))
            self.assertEqual(receipt['source'], str(self.source))
            self.assertEqual(receipt['linked_references'], ['references/work.md'])
            self.assertEqual(sorted(receipt['files']), ['SKILL.md', 'references/work.md'])
            self.assertEqual(receipt['tree_sha256'], row['source_tree_sha256'])
            self.assertEqual(receipt['skill_digest'], row['skill_digest'])
            self.assertEqual(row['target_tree_sha256'], row['source_tree_sha256'])
            self.assertEqual(list(target.parent.iterdir()), [target], 'no incoming folder remains')
        result, rows = self.run_script('--apply')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual({rows['claude']['action'], rows['codex']['action']}, {'current'})
        self.assertIsNone(rows['claude']['recovery_instruction'])
        self.assertEqual(self.trash_entries(), [])

    def test_stale_copy_with_matching_receipt_moves_to_trash_and_is_replaced(self):
        self.run_script('--apply')
        (self.source / 'SKILL.md').write_text(
            SKILL + 'newer rule\n[Work](references/work.md)\n[Orch](references/orchestration.md)\n')
        (self.source / 'references/orchestration.md').write_text('new file\n')
        result, rows = self.run_script('--preview')
        self.assertEqual(rows['claude']['action'], 'replace')
        self.assertEqual(rows['claude']['status'], 'stale')
        self.assertEqual(rows['claude']['difference'],
                         {'added': [], 'changed': ['SKILL.md'], 'missing': ['references/orchestration.md']})
        self.assertNotIn('newer', (self.claude / 'SKILL.md').read_text(), 'preview changed nothing')
        result, rows = self.run_script('--apply')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual({rows['claude']['action'], rows['codex']['action']}, {'replaced'})
        self.assertIn('newer rule', (self.claude / 'SKILL.md').read_text())
        self.assertTrue((self.codex / 'references/orchestration.md').is_file())
        trashed = self.trash_entries()
        self.assertEqual(len(trashed), 2)
        self.assertEqual(len({path.name for path in trashed}), 2)
        self.assertEqual({rows['claude']['trashed_to'], rows['codex']['trashed_to']}, set(map(str, trashed)))
        for path in trashed:
            self.assertIn('new rule', (path / 'SKILL.md').read_text())

    def test_user_changed_copy_with_receipt_is_kept_and_reported(self):
        self.run_script('--apply')
        (self.source / 'SKILL.md').write_text(SKILL + 'newer rule\n[Work](references/work.md)\n')
        (self.claude / 'references/work.md').write_text('my local change\n')
        (self.claude / 'mine.md').write_text('added by the user\n')
        result, rows = self.run_script('--apply')
        self.assertEqual(result.returncode, 0, result.stderr)
        claude = rows['claude']
        self.assertEqual((claude['action'], claude['status'], claude['applied']), ('skip', 'locally_modified', False))
        recovery = claude['recovery_instruction']
        self.assertIn(f'Move the locally edited copy {self.claude} out of the skill folder', recovery)
        self.assertNotIn('merge', recovery, 'merging inside the copy never lets --apply replace it')
        self.assertIn('user change', claude['reason'])
        self.assertEqual(result.stderr.splitlines(),
                         [f"Checklist skill for claude not updated: {claude['reason']}; {self.claude}"])
        self.assertEqual(claude['difference'], {'added': ['mine.md'], 'changed': ['references/work.md'], 'missing': []})
        self.assertEqual((self.claude / 'references/work.md').read_text(), 'my local change\n')
        self.assertEqual(rows['codex']['action'], 'replaced')
        self.assertEqual(len(self.trash_entries()), 1)
        kept = self.root / 'kept-edits'
        self.claude.rename(kept)
        result, rows = self.run_script('--apply')
        self.assertEqual((result.returncode, rows['claude']['action']), (0, 'installed'), result.stderr)
        self.assertEqual((kept / 'references/work.md').read_text(), 'my local change\n')
        res, rep = self.run_status('--fail-on-drift')
        self.assertEqual((res.returncode, rep['all_available_current']), (0, True))

    def test_read_only_copy_without_receipt_is_replaced_and_stays_read_only(self):
        self.old_copy(self.claude, read_only=True)
        self.old_copy(self.codex, skill='---\nname: "checklist"\n---\nold codex\n', read_only=True)
        result, rows = self.run_script('--preview')
        self.assertEqual({rows['claude']['action'], rows['codex']['action']}, {'replace'})
        self.assertTrue(rows['claude']['read_only'])
        result, rows = self.run_script('--apply')
        self.assertEqual(result.returncode, 0, result.stderr)
        for host, target in [('claude', self.claude), ('codex', self.codex)]:
            self.assertEqual(rows[host]['action'], 'replaced')
            self.assertEqual((target / 'SKILL.md').read_text(), NEW_SKILL)
            for path in [target, *target.rglob('*')]:
                self.assertFalse(os.stat(path).st_mode & stat.S_IWUSR, f'{path} stays read-only')
            trashed = Path(rows[host]['trashed_to'])
            self.assertEqual(trashed.parent, self.trash)
            self.assertEqual((trashed / 'references/work.md').read_text(), 'old work\n')
            self.assertTrue(os.stat(trashed).st_mode & stat.S_IWUSR, 'the Trash copy is user-writable')

    def test_foreign_copy_without_receipt_is_skipped(self):
        self.old_copy(self.claude, skill='---\nname: other-skill\n---\nnot ours\n')
        self.codex.parent.mkdir(parents=True)
        self.codex.symlink_to(self.claude)
        result, rows = self.run_script('--apply')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(rows['claude']['action'], 'skip')
        self.assertIn("'other-skill'", rows['claude']['reason'])
        self.assertEqual(rows['codex']['action'], 'skip')
        self.assertIn('link', rows['codex']['reason'])
        self.assertEqual(result.stderr.splitlines(), [
            f"Checklist skill for {host} not updated: {rows[host]['reason']}; {target}"
            for host, target in [('claude', self.claude), ('codex', self.codex)]])
        self.assertIn('not ours', (self.claude / 'SKILL.md').read_text())
        self.assertEqual(self.trash_entries(), [])

    def test_failed_trash_move_leftover_is_reported_on_every_run_and_kept(self):
        self.old_copy(self.claude)
        blocked_trash = self.home / 'blocked-trash'
        blocked_trash.write_text('a file prevents the fixture Trash folder from being created\n')
        self.environment['CHECKLIST_TRASH_DIR'] = str(blocked_trash)
        result, rows = self.run_script('--apply')
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(rows['claude']['action'], 'failed')
        self.assertIn('old work', (self.claude / 'references/work.md').read_text(), 'the old copy stays')
        leftovers = list(self.claude.parent.glob('.checklist-incoming-*'))
        self.assertEqual(len(leftovers), 1)
        leftover = leftovers[0]
        kept = files_of(leftover)
        self.assertEqual(kept['SKILL.md'], NEW_SKILL)
        warning = f'Checklist skill for claude has a leftover incoming folder; kept at {leftover}'
        self.assertEqual(rows['claude']['leftover_incoming'], [str(leftover)])
        self.assertEqual(result.stderr.splitlines(), [warning])
        self.environment['CHECKLIST_TRASH_DIR'] = str(self.trash)
        for mode in ('--preview', '--apply'):
            with self.subTest(mode=mode):
                result, rows = self.run_script(mode)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(rows['claude']['leftover_incoming'], [str(leftover)])
                self.assertEqual(result.stderr.splitlines(), [warning])
                self.assertEqual(files_of(leftover), kept, 'leftover contents are kept')

    def test_help_explains_replacement_without_receipt_and_changed_copy_protection(self):
        result = subprocess.run([sys.executable, str(SCRIPT), '--help'], env=self.environment,
                                capture_output=True, text=True, timeout=60)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('No receipt and `SKILL.md` front matter says `name: checklist`: replace', result.stdout)
        self.assertIn('even if the copy was changed; the old copy goes to the Trash', result.stdout)
        self.assertIn('copy is kept rule applies once a receipt exists', result.stdout)
        self.assertIn('`/workspaces/.trash/` in containers and `~/.Trash` on macOS', result.stdout)

    def test_invalid_source_still_reports_existing_leftovers_without_changing_them(self):
        warnings = []
        for host, target in [('claude', self.claude), ('codex', self.codex)]:
            incoming = target.parent / '.checklist-incoming-fixture'
            self.old_copy(incoming)
            warnings.append(f'Checklist skill for {host} has a leftover incoming folder; kept at {incoming}')
        kept = files_of(self.home)
        other = self.root / 'other'
        other.mkdir()
        (other / 'SKILL.md').write_text('---\nname: other\n---\n')
        for mode in ('--preview', '--apply'):
            for source in (self.root / 'missing-source', other):
                with self.subTest(mode=mode, source=source):
                    result, rows = self.run_script(mode, source=source)
                    self.assertEqual(result.returncode, 2, result.stderr)
                    self.assertEqual(rows[None]['action'], 'refused')
                    self.assertEqual(result.stderr.splitlines(), warnings)
                    self.assertEqual(files_of(self.home), kept)
                    self.assertFalse(self.claude.exists())
                    self.assertFalse(self.codex.exists())

    def test_unreadable_receipt_is_skipped(self):
        self.old_copy(self.claude)
        (self.claude / RECEIPT).write_text('{broken')
        result, rows = self.run_script('--apply')
        self.assertEqual(rows['claude']['action'], 'skip')
        self.assertIn('receipt is unreadable', rows['claude']['reason'])
        self.assertEqual(rows['codex']['action'], 'installed')


if __name__ == '__main__':
    unittest.main()
