"""`--status` report, host discovery routes and recovery instructions (CL-330).

Fixture folders only: see `skill_install_fixture.py`.
"""
import shlex
import subprocess
import unittest

from skill_install_fixture import REPO, SKILL, SCRIPT, SkillInstallFixture, files_of

import skill_manifest


def backticked(text):
    return text.split('`')[1]


class InstallSkillStatusTests(SkillInstallFixture):
    def test_status_reports_digest_contract_gemini_t3_discovery_and_single_recovery(self):
        res, rep = self.run_status('--fail-on-drift')
        self.assertEqual((res.returncode, rep['all_available_current']), (1, False))
        gemini = rep['hosts']['gemini']
        self.assertEqual((gemini['status'], gemini['route_available']), ('unavailable', False))
        self.assertIn('--apply', rep['recovery_instruction'])
        self.assertFalse((self.home / '.gemini').exists())
        contract = skill_manifest.server_contract(REPO)
        self.assertEqual(rep['server_contract'], contract)
        self.assertEqual(rep['skill_version'], f"{contract['server_version']}+{rep['skill_digest'][:12]}",
                         'the label ignores the source build version, as the Rust shim does')
        (self.home / '.gemini/config/skills').mkdir(parents=True)
        profiles = self.home / '.t3/userdata/providers/antigravity'
        (profiles / ('a' * 64) / 'config').mkdir(parents=True)
        (profiles / ('a' * 64) / 'config/skills').symlink_to(self.home / '.gemini/config/skills')
        (profiles / ('b' * 64) / 'config/skills').mkdir(parents=True)
        apply_res, rows = self.run_script('--apply')
        self.assertEqual(apply_res.returncode, 0, apply_res.stderr)
        self.assertEqual({rows[h]['action'] for h in ('claude', 'codex', 'gemini')}, {'installed'})
        res, rep = self.run_status('--fail-on-drift')
        self.assertEqual((res.returncode, rep['all_available_current'], rep['recovery_instruction']), (0, True, None))
        self.assertEqual(rep['hosts']['gemini']['t3_profiles'],
                         {'total': 2, 'linked_to_global': 1, 'unlinked': 1, 'unlinked_with_checklist': 0})

    def test_hosts_without_their_folder_are_unavailable_and_nothing_is_created(self):
        bare = self.root / 'bare-home'
        bare.mkdir()
        res, rep = self.run_status('--home', str(bare), '--fail-on-drift')
        self.assertEqual(res.returncode, 1)
        for host in ('claude', 'codex', 'gemini'):
            self.assertEqual((rep['hosts'][host]['route_available'], rep['hosts'][host]['status']),
                             (False, 'unavailable'))
            self.assertIn('no runtime was started', rep['hosts'][host]['recovery_instruction'])
        self.assertIn('No supported skill discovery route', rep['recovery_instruction'])
        apply_res, rows = self.run_script('--apply', '--home', str(bare))
        self.assertEqual(apply_res.returncode, 0, apply_res.stderr)
        self.assertEqual({row['action'] for row in rows.values()}, {'unavailable'})
        self.assertEqual(list(bare.iterdir()), [], 'no host folder was created')

    def test_codex_uses_its_existing_route_and_never_adds_a_duplicate(self):
        codex_home = self.root / 'codex-home'
        (codex_home / '.codex').mkdir(parents=True)
        _, rows = self.run_script('--apply', '--home', str(codex_home), '--host', 'codex')
        self.assertEqual(rows['codex']['discovery_route'], 'codex_home_skills')
        self.assertEqual((rows['codex']['action'], rows['codex']['path']),
                         ('installed', str(codex_home / '.codex/skills/checklist')))
        self.assertFalse((codex_home / '.agents').exists())
        self.old_copy(self.home / '.codex/skills/checklist')
        _, rows = self.run_script('--apply', '--host', 'codex')
        self.assertEqual((rows['codex']['path'], rows['codex']['action']),
                         (str(self.home / '.codex/skills/checklist'), 'replaced'))
        self.assertFalse(self.codex.exists(), 'the existing ~/.codex copy is managed in place')
        self.old_copy(self.codex)
        res, rep = self.run_status('--host', 'codex')
        codex = rep['hosts']['codex']
        self.assertEqual((codex['path'], codex['discovery_route']), (str(self.codex), 'codex_user_agent_skills'))
        self.assertEqual(codex['duplicate_discovery']['path'], str(self.home / '.codex/skills/checklist'))
        self.assertEqual(codex['duplicate_discovery']['skill_name'], 'checklist')

    def test_recovery_command_is_absolute_and_works_from_any_folder(self):
        elsewhere = self.root / 'elsewhere'
        elsewhere.mkdir()
        res, rep = self.run_status('--home', str(self.home), cwd=elsewhere)
        command = backticked(rep['recovery_instruction'])
        words = shlex.split(command)
        self.assertEqual(words[:5], ['python3', str(SCRIPT), '--apply', '--source', str(self.source)])
        self.assertEqual(words[5:], ['--home', str(self.home)])
        for row in rep['hosts'].values():
            if row['recovery_instruction']:
                self.assertIn(command, row['recovery_instruction'])
        result = subprocess.run(words, env=self.environment, cwd=elsewhere, capture_output=True, text=True,
                                timeout=60)
        self.assertEqual(result.returncode, 0, result.stderr)
        res, rep = self.run_status('--fail-on-drift', cwd=elsewhere)
        self.assertEqual((res.returncode, rep['recovery_instruction']), (0, None))

    def test_one_recovery_names_every_blocked_copy(self):
        self.old_copy(self.claude, skill='---\nname: other-skill\n---\nnot ours\n')
        self.old_copy(self.codex, skill='---\nname: another\n---\nnot ours either\n')
        _, rep = self.run_status()
        recovery = rep['recovery_instruction']
        self.assertIn(str(self.claude), recovery)
        self.assertIn(str(self.codex), recovery)
        self.assertEqual(recovery.count('`'), 2, 'one command')

    def test_contract_drift_broken_source_and_symlink_diagnostics(self):
        (self.home / '.gemini/config/skills').mkdir(parents=True)
        self.run_script('--apply')
        res, rep = self.run_status('--server-version', '9.9.9', '--fail-on-drift')
        claude = rep['hosts']['claude']
        self.assertEqual((res.returncode, claude['status'], claude['contract_match']), (1, 'stale', False))
        self.assertIn('9.9.9/', rep['recovery_instruction'])
        self.assertIn('--server-version 9.9.9', rep['recovery_instruction'])
        apply_res, rows = self.run_script('--apply', '--server-version', '9.9.9')
        self.assertEqual(apply_res.returncode, 0, apply_res.stderr)
        self.assertEqual({rows[h]['action'] for h in ('claude', 'codex', 'gemini')}, {'replaced'})
        self.assertEqual(len(self.trash_entries()), 3)
        (self.gemini / 'references/work.md').write_text('local gemini edit\n')
        (self.source / 'SKILL.md').write_text(SKILL + 'v3\n[Work](references/work.md)\n')
        _, rows = self.run_script('--apply', '--server-version', '9.9.9')
        self.assertEqual((rows['gemini']['status'], rows['claude']['action']), ('locally_modified', 'replaced'))
        self.assertEqual((self.gemini / 'references/work.md').read_text(), 'local gemini edit\n')
        res, rep = self.run_status('--server-version', '9.9.9', '--fail-on-drift')
        self.assertEqual(res.returncode, 1)
        self.assertIn('Move the locally edited copy', rep['hosts']['gemini']['recovery_instruction'])
        self.assertTrue(rep['recovery_instruction'].startswith(
            f'Move the local or unmanaged copies in {self.gemini} out of the skill folder'))
        for text in (rep['recovery_instruction'], rep['hosts']['gemini']['recovery_instruction']):
            self.assertNotIn('merge', text)
        broken = self.root / 'broken-source'
        (broken / 'references').mkdir(parents=True)
        (broken / 'SKILL.md').write_text(SKILL + 'no link\n')
        (broken / 'references/orphan.md').write_text('# Orphan\n')
        kept = files_of(self.home)
        bad_res, bad_rows = self.run_script('--apply', source=broken)
        self.assertEqual((bad_res.returncode, bad_rows[None]['action']), (2, 'refused'))
        self.assertIn('manifest failed validation', bad_rows[None]['reason'])
        self.assertEqual(files_of(self.home), kept)

    def test_symlinked_copy_is_reported_and_not_managed(self):
        link_home = self.root / 'link-home'
        (link_home / '.claude/skills').mkdir(parents=True)
        (link_home / '.claude/skills/checklist').symlink_to(self.source)
        res, rep = self.run_status('--home', str(link_home), '--host', 'claude')
        claude = rep['hosts']['claude']
        self.assertEqual(res.returncode, 0)
        self.assertEqual((claude['status'], claude['contract_match'], claude['availability']),
                         ('symlinked', True, 'available'))
        self.assertIsNone(claude['recovery_instruction'])
        self.assertIsNone(rep['recovery_instruction'])


if __name__ == '__main__':
    unittest.main()
