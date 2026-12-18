"""Installed skill manifest, standalone package checks and the shared digest vector (CL-330).

Fixture folders only: see `skill_install_fixture.py`.
"""
import json
import subprocess
import sys
import unittest

from skill_install_fixture import REPO, SKILL, SkillInstallFixture

import skill_manifest
import skill_references

VALIDATOR = REPO / 'scripts/skill_references.py'
MANIFEST = REPO / 'scripts/skill_manifest.py'
# The Rust shim test `checklist-cli-skill-status` `tests::digest_matches_the_python_vector` asserts the same value.
VECTOR_DIGEST = '274c6e7df3842fc53f565bbe5e565dca5a687f20191b0c34059ae8fe9e5d8896'
ROLE_GUIDE_TERMS = {
    'quick-start.md': ('project_resolve', 'project_list', 'task_context', 'work_claim', 'work_checkpoint',
                       'message_send', 'work_source_capture', 'work_submit', 'command_status',
                       'work_takeover', 'next_action'),
    'worker-guide.md': ('work_claim', 'work_checkpoint', 'work_source_capture', 'work_submit', 'work_takeover',
                        'silence never releases a claim'),
    'coordinator-guide.md': ('task_bulk_edit', 'expected_membership', 'batch_prepare', 'batch_submit',
                             'review_draft_submit', 'work_takeover', 'failed-only rechecks'),
    'reviewer-guide.md': ('review_prepare', 'review_context', 'review_evidence_add', 'review_record',
                          'review_draft_save', 'review_draft_submit', 'batch_prepare', 'batch_review_record',
                          'failed-only rechecks'),
}


class InstallSkillPackageTests(SkillInstallFixture):
    def run_tool(self, tool, *arguments):
        return subprocess.run([sys.executable, str(tool), *map(str, arguments)], env=self.environment,
                              capture_output=True, text=True, timeout=60)

    def test_digest_matches_the_vector_shared_with_the_rust_shim(self):
        vector = self.root / 'vector'
        (vector / 'references').mkdir(parents=True)
        (vector / 'SKILL.md').write_text(
            '---\nname: checklist\ndescription: vector\n---\n# Vector\n[Work](references/work.md)\n')
        (vector / 'references/work.md').write_text('# Work\n')
        (vector / '.checklist-skill-receipt.json').write_text('{}')
        files = skill_manifest.package_files(vector)
        self.assertEqual(sorted(files), ['SKILL.md', 'references/work.md'], 'the receipt is not hashed')
        self.assertEqual(skill_manifest.manifest_digest(files), VECTOR_DIGEST)

    def test_real_skill_installs_standalone_with_valid_links_and_examples(self):
        real_source = REPO / 'skills/checklist'
        (self.home / '.gemini/config/skills').mkdir(parents=True)
        result, rows = self.run_script('--apply', source=real_source)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual({rows[host]['action'] for host in ('claude', 'codex', 'gemini')}, {'installed'})
        self.assertEqual(skill_references.index_errors(REPO), [])
        self.assertEqual(skill_references.operation_table_errors(REPO), [])
        self.assertEqual(skill_references.repo_link_errors(REPO), [])
        manifest_run = self.run_tool(MANIFEST, '--package', real_source)
        self.assertEqual(manifest_run.returncode, 0, manifest_run.stderr)
        manifest = json.loads(manifest_run.stdout)
        self.assertTrue(manifest['valid'])
        self.assertEqual(manifest['digest'], rows['claude']['skill_digest'])
        self.assertEqual(manifest['skill_version'], rows['claude']['skill_version'])
        for target in (real_source, self.claude, self.codex, self.gemini):
            errors = skill_references.package_errors(target)
            self.assertEqual(errors, [], f'standalone package errors in {target}: {errors}')
            cli = self.run_tool(VALIDATOR, '--package', target)
            self.assertEqual(cli.returncode, 0, cli.stderr)
            self.assertIn('skill_references ok:', cli.stdout)
        for target in (self.claude, self.codex, self.gemini):
            receipt = json.loads((target / '.checklist-skill-receipt.json').read_text())
            self.assertEqual(receipt['linked_references'], manifest['linked_references'])
            self.assertTrue(all((target / ref).is_file() for ref in receipt['linked_references']))

    def test_installed_skill_provides_self_contained_quick_start_and_role_guides(self):
        result, _ = self.run_script('--apply', source=REPO / 'skills/checklist')
        self.assertEqual(result.returncode, 0, result.stderr)
        for target in (self.claude, self.codex):
            skill_text = (target / 'SKILL.md').read_text()
            for name, terms in ROLE_GUIDE_TERMS.items():
                self.assertIn(f'references/{name}', skill_text)
                body = (target / 'references' / name).read_text()
                lowered = body.lower()
                for term in terms:
                    self.assertIn(term.lower(), lowered, f'{name} missing {term}')
                self.assertNotIn('agent_message_send', body)
                self.assertNotIn('agent_resolve', body)
                self.assertIn('command_id', body)

    def test_package_validator_rejects_escaping_links_private_receipts_and_bad_examples(self):
        broken = self.root / 'broken-skill'
        (broken / 'references').mkdir(parents=True)
        (broken / 'SKILL.md').write_text(
            SKILL + '[Bad](../../docs/outside.md)\n[Missing](references/nope.md)\n'
                    '[BadAnchor](references/work.md#no-such-heading)\n')
        (broken / 'references/work.md').write_text(
            '# Work\nSee /evidence/nalgrove/2026-12-13-private-receipt.md\n\n'
            '```json\n{"expected_sha256": "0000", "source": {"kind": "report_text", "text": "hi\\n"}}\n```\n')
        link_errors = skill_references.package_link_errors(broken)
        for expected in ('escapes standalone skill package', 'missing link target', 'missing heading anchor',
                         'concrete private receipt path'):
            self.assertTrue(any(expected in error for error in link_errors), (expected, link_errors))
        example_errors = skill_references.example_errors(broken)
        self.assertTrue(any('expected_sha256 does not match' in e for e in example_errors), example_errors)
        manifest = skill_manifest.package_manifest(broken, REPO)
        self.assertFalse(manifest['valid'])
        self.assertEqual(manifest['linked_references'], ['references/work.md'])

    def test_package_cli_rejects_missing_non_dir_and_empty_directories(self):
        missing = self.root / 'definitely-missing-skill'
        file_path = self.root / 'not-a-dir.md'
        file_path.write_text('# Not a directory\n')
        empty = self.root / 'empty-skill'
        empty.mkdir()
        for target, expected in ((missing, 'does not exist'), (file_path, 'not a directory'),
                                 (empty, 'missing SKILL.md')):
            with self.subTest(target=target.name):
                self.assertTrue(any(expected in e for e in skill_references.package_errors(target)))
                self.assertTrue(any(expected in e for e in skill_references.package_link_errors(target)))
                cli = self.run_tool(VALIDATOR, '--package', target)
                self.assertNotEqual(cli.returncode, 0, cli.stdout)
                self.assertIn(expected, cli.stderr)
                manifest_run = self.run_tool(MANIFEST, '--package', target)
                self.assertEqual(manifest_run.returncode, 1, manifest_run.stdout)
                self.assertFalse(json.loads(manifest_run.stdout)['valid'])

    def test_package_cli_rejects_unlinked_reference_oversized_files_and_escaping_links(self):
        pkg = self.root / 'standalone-negative'
        (pkg / 'references').mkdir(parents=True)
        (pkg / 'SKILL.md').write_text(
            SKILL + '[Work](references/work.md)\n[Escape](../../docs/outside.md)\n' + ('x' * 1500) + '\n')
        (pkg / 'references/work.md').write_text('# Work\n' + ('y' * 4100) + '\n')
        (pkg / 'references/orphan.md').write_text('# Orphan\n')
        cli = self.run_tool(VALIDATOR, '--package', pkg)
        self.assertNotEqual(cli.returncode, 0, cli.stdout)
        self.assertIn('does not link references/orphan.md', cli.stderr)
        self.assertIn('SKILL.md: exceeds 1500 B budget', cli.stderr)
        self.assertIn('references/work.md: exceeds 4096 B budget', cli.stderr)
        self.assertIn('escapes standalone skill package', cli.stderr)


if __name__ == '__main__':
    unittest.main()
