"""Skill install checks use only temporary home, source and Trash folders (CL-423)."""
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import skill_references


REPO = Path(__file__).resolve().parents[1]
SCRIPT = REPO / 'script/install_skill.py'
SKILL = '---\nname: checklist\ndescription: fixture\n---\n# Checklist\n'


def files_of(root):
    return {path.relative_to(root).as_posix(): path.read_text()
            for path in sorted(root.rglob('*')) if path.is_file()}


class InstallSkillTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        # Read-only fixtures must stay removable by the temporary-folder cleanup.
        self.addCleanup(lambda: [os.chmod(p, os.lstat(p).st_mode | stat.S_IWUSR)
                                 for p in [self.root, *self.root.rglob('*')] if not p.is_symlink()])
        self.home = self.root / 'home';self.home.mkdir()
        resources = self.root / 'Checklist.app/Contents/Resources'
        self.source = resources / 'skills/checklist'
        (self.source / 'references').mkdir(parents=True)
        (self.source / 'SKILL.md').write_text(SKILL + 'new rule\n[Work](references/work.md)\n')
        (self.source / 'references/work.md').write_text('new work\n')
        (resources / 'build-info.json').write_text(json.dumps({'version': '0.0.1.9', 'build_number': 999,
                                                               'build_id': 'fixture', 'source_fingerprint': 'f' * 64}))
        self.claude = self.home / '.claude/skills/checklist'
        self.codex = self.home / '.agents/skills/checklist'
        self.gemini = self.home / '.gemini/config/skills/checklist'
        self.environment = {key: value for key, value in os.environ.items() if key != 'CHECKLIST_TRASH_DIR'}
        self.environment['HOME'] = str(self.home)

    def run_script(self, *arguments, source=None):
        result = subprocess.run([sys.executable, str(SCRIPT), *arguments, '--source', str(source or self.source)],
                                env=self.environment, capture_output=True, text=True, timeout=60)
        rows = [json.loads(line) for line in result.stdout.splitlines() if line.strip()]
        return result, {row.get('host'): row for row in rows}

    def old_copy(self, target, skill=SKILL + 'old rule\n', read_only=False):
        (target / 'references').mkdir(parents=True)
        (target / 'SKILL.md').write_text(skill)
        (target / 'references/work.md').write_text('old work\n')
        if read_only:
            for path in [*target.rglob('*'), target]:
                os.chmod(path, os.stat(path).st_mode & ~(stat.S_IWUSR | stat.S_IWGRP | stat.S_IWOTH))

    def trash_entries(self):
        trash = self.home / '.Trash'
        return sorted(trash.iterdir()) if trash.exists() else []

    def test_preview_plans_installs_and_writes_nothing(self):
        before_mode = os.stat(self.home).st_mode
        result, rows = self.run_script('--preview')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual({rows['claude']['action'], rows['codex']['action']}, {'install'})
        self.assertEqual(rows['gemini']['action'], 'unavailable');self.assertFalse(rows['gemini']['route_available'])
        self.assertEqual((rows['claude']['path'], rows['codex']['path']), (str(self.claude), str(self.codex)))
        self.assertEqual(rows['claude']['source_build']['build_number'], 999);self.assertFalse(rows['claude']['applied'])
        self.assertEqual(rows['claude']['skill_digest'], rows['claude']['source_tree_sha256'])
        self.assertIn('0.0.1.9+', rows['claude']['skill_version'])
        self.assertEqual(rows['claude']['server_contract'], skill_references.server_contract(REPO))
        self.assertIn('--apply', rows['claude']['recovery_instruction'])
        for d in ('.claude', '.agents', '.gemini'): self.assertFalse((self.home / d).exists())
        self.assertEqual(os.stat(self.home).st_mode, before_mode)

    def test_apply_installs_both_hosts_with_receipt_then_reports_current(self):
        result, rows = self.run_script('--apply')
        self.assertEqual(result.returncode, 0, result.stderr)
        for host, target in [('claude', self.claude), ('codex', self.codex)]:
            self.assertEqual(rows[host]['action'], 'installed');self.assertTrue(rows[host]['applied'])
            self.assertTrue(rows[host]['manifest_valid'] and rows[host]['contract_match']);self.assertIsNone(rows[host]['recovery_instruction'])
            copied = files_of(target);receipt = json.loads(copied.pop('.checklist-skill-receipt.json'))
            self.assertEqual(copied, files_of(self.source))
            self.assertEqual(receipt['source_build']['build_number'], 999)
            self.assertEqual(receipt['server_contract'], skill_references.server_contract(REPO))
            self.assertEqual((receipt['linked_references'], sorted(receipt['files'])), (['references/work.md'], ['SKILL.md', 'references/work.md']))
            self.assertEqual(receipt['tree_sha256'], rows[host]['source_tree_sha256'])
            self.assertEqual((receipt['skill_digest'], rows[host]['target_tree_sha256']), (rows[host]['skill_digest'], rows[host]['source_tree_sha256']))
            self.assertEqual(list(target.parent.iterdir()), [target], 'no incoming folder remains')
        result, rows = self.run_script('--apply')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual({rows['claude']['action'], rows['codex']['action']}, {'current'})
        self.assertIsNone(rows['claude']['recovery_instruction']);self.assertEqual(self.trash_entries(), [])

    def test_stale_copy_with_matching_receipt_moves_to_trash_and_is_replaced(self):
        self.run_script('--apply')
        (self.source / 'SKILL.md').write_text(
            SKILL + 'newer rule\n[Work](references/work.md)\n[Orch](references/orchestration.md)\n')
        (self.source / 'references/orchestration.md').write_text('new file\n')
        result, rows = self.run_script('--preview')
        self.assertEqual(rows['claude']['action'], 'replace')
        self.assertEqual(rows['claude']['difference'], {'added': [], 'changed': ['SKILL.md'],
                                                        'missing': ['references/orchestration.md']})
        self.assertIn('newer', (self.source / 'SKILL.md').read_text())
        self.assertNotIn('newer', (self.claude / 'SKILL.md').read_text(), 'preview changed nothing')
        result, rows = self.run_script('--apply')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual({rows['claude']['action'], rows['codex']['action']}, {'replaced'})
        self.assertIn('newer rule', (self.claude / 'SKILL.md').read_text())
        self.assertTrue((self.codex / 'references/orchestration.md').is_file())
        trashed = self.trash_entries()
        self.assertEqual(len(trashed), 2);self.assertEqual(len({path.name for path in trashed}), 2)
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
        self.assertEqual(rows['claude']['action'], 'skip');self.assertFalse(rows['claude']['applied'])
        self.assertEqual(rows['claude']['status'], 'locally_modified')
        self.assertIn('local edits', rows['claude']['recovery_instruction'])
        self.assertIn('user change', rows['claude']['reason'])
        self.assertEqual(result.stderr.splitlines(), [
            f"Checklist skill for claude not updated: {rows['claude']['reason']}; {self.claude}"])
        self.assertEqual(rows['claude']['difference'], {'added': ['mine.md'], 'changed': ['references/work.md'],
                                                        'missing': []})
        self.assertEqual((self.claude / 'references/work.md').read_text(), 'my local change\n')
        self.assertEqual(rows['codex']['action'], 'replaced')
        self.assertEqual(len(self.trash_entries()), 1)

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
            self.assertEqual((target / 'SKILL.md').read_text(), SKILL + 'new rule\n[Work](references/work.md)\n')
            for path in [target, *target.rglob('*')]:
                self.assertFalse(os.stat(path).st_mode & stat.S_IWUSR, str(path) + ' stays read-only')
            trashed = Path(rows[host]['trashed_to'])
            self.assertEqual(trashed.parent, self.home / '.Trash')
            self.assertEqual((trashed / 'references/work.md').read_text(), 'old work\n')
            self.assertTrue(os.stat(trashed).st_mode & stat.S_IWUSR, 'the Trash copy is user-writable')

    def test_foreign_copy_without_receipt_is_skipped(self):
        self.old_copy(self.claude, skill='---\nname: other-skill\n---\nnot ours\n')
        (self.codex.parent).mkdir(parents=True);(self.codex).symlink_to(self.claude)
        result, rows = self.run_script('--apply')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(rows['claude']['action'], 'skip');self.assertIn("'other-skill'", rows['claude']['reason'])
        self.assertEqual(rows['codex']['action'], 'skip');self.assertIn('link', rows['codex']['reason'])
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
        leftovers = list(self.claude.parent.glob('.checklist-incoming-*'))
        self.assertEqual(len(leftovers), 1)
        leftover = leftovers[0]
        kept = files_of(leftover)
        self.assertEqual(kept['SKILL.md'], SKILL + 'new rule\n[Work](references/work.md)\n')
        warning = f'Checklist skill for claude has a leftover incoming folder; kept at {leftover}'
        self.assertEqual(rows['claude']['leftover_incoming'], [str(leftover)])
        self.assertEqual(result.stderr.splitlines(), [warning])
        self.environment['CHECKLIST_TRASH_DIR'] = str(self.home / '.Trash')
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

    def test_invalid_source_still_reports_existing_leftovers_without_changing_them(self):
        warnings = []
        for host, target in [('claude', self.claude), ('codex', self.codex)]:
            incoming = target.parent / '.checklist-incoming-fixture'
            self.old_copy(incoming)
            warnings.append(f'Checklist skill for {host} has a leftover incoming folder; kept at {incoming}')
        kept = files_of(self.home)
        other = self.root / 'other';other.mkdir()
        (other / 'SKILL.md').write_text('---\nname: other\n---\n')
        for mode in ('--preview', '--apply'):
            for source in (self.root / 'missing-source', other):
                with self.subTest(mode=mode, source=source):
                    result, rows = self.run_script(mode, source=source)
                    self.assertEqual(result.returncode, 2, result.stderr)
                    self.assertEqual(rows[None]['action'], 'refused')
                    self.assertEqual(result.stderr.splitlines(), warnings)
                    self.assertEqual(files_of(self.home), kept)
                    self.assertFalse(self.claude.exists());self.assertFalse(self.codex.exists())

    def test_unreadable_receipt_is_skipped(self):
        self.old_copy(self.claude)
        (self.claude / '.checklist-skill-receipt.json').write_text('{broken')
        result, rows = self.run_script('--apply')
        self.assertEqual(rows['claude']['action'], 'skip');self.assertIn('receipt is unreadable', rows['claude']['reason'])
        self.assertEqual(rows['codex']['action'], 'installed')

    def test_source_that_is_not_the_checklist_skill_is_refused(self):
        other = self.root / 'other';other.mkdir()
        (other / 'SKILL.md').write_text('---\nname: other\n---\n')
        result = subprocess.run([sys.executable, str(SCRIPT), '--apply', '--source', str(other)],
                                env=self.environment, capture_output=True, text=True, timeout=60)
        self.assertEqual(result.returncode, 2)
        self.assertEqual(json.loads(result.stdout)['action'], 'refused')
        self.assertFalse((self.home / '.claude').exists())

    def test_install_script_calls_skill_install_after_installed_verification_and_never_fails(self):
        script = (REPO / 'script/build_and_run.sh').read_text()
        call = script.index('script/install_skill.py')
        self.assertLess(script.index('script/install_recovery.py" "$ROOT_DIR" "$DEST"'), call)
        self.assertLess(script.index('echo "Installed $DEST"'), call)
        self.assertGreater(call, script.index('case "$MODE" in --stage|--rebuild-stage|--clean-stage) echo "Staged'))
        line = script[script.rindex('\n', 0, call):script.index('\n', call)]
        self.assertIn('--apply', line);self.assertIn('skill-install.jsonl', line);self.assertIn('||', line)

    def test_install_hook_forwards_skip_warnings_without_failing(self):
        self.old_copy(self.claude, skill='---\nname: other-skill\n---\nnot ours\n')
        result = self.run_install_hook()
        self.assertEqual(result.returncode, 0, result.stderr)
        report = self.root / 'capture/skill-install.jsonl'
        rows = {row['host']: row for row in map(json.loads, report.read_text().splitlines())}
        self.assertEqual(rows['claude']['action'], 'skip')
        self.assertEqual(result.stderr.splitlines(), [
            f"Checklist skill for claude not updated: {rows['claude']['reason']}; {self.claude}"])
        self.assertEqual((self.root / 'capture/skill-install.stderr').read_text(), result.stderr)
        self.assertIn('Skill install report: ' + str(report), result.stdout)

    def test_install_hook_does_not_fail_when_skill_install_fails(self):
        self.old_copy(self.claude)
        blocked_trash = self.home / 'blocked-trash'
        blocked_trash.write_text('not a folder\n')
        self.environment['CHECKLIST_TRASH_DIR'] = str(blocked_trash)
        result = self.run_install_hook()
        self.assertEqual(result.returncode, 0, result.stderr)
        report = self.root / 'capture/skill-install.jsonl'
        rows = {row['host']: row for row in map(json.loads, report.read_text().splitlines())}
        self.assertEqual(rows['claude']['action'], 'failed')
        self.assertIn('Warning: the Checklist skill copies were not all installed; report: ' + str(report),
                      result.stderr)
        self.assertIn(rows['claude']['leftover_incoming'][0], result.stderr)

    def run_install_hook(self):
        script = (REPO / 'script/build_and_run.sh').read_text()
        hook = script[script.index('# CL-423:'):script.index('POST_INSTALL_CLEANUP_ATTEMPT=')]
        capture = self.root / 'capture';capture.mkdir()
        environment = dict(self.environment, ROOT_DIR=str(REPO),
                           DEST=str(self.source.parents[3]), CAPTURE_DIR=str(capture))
        return subprocess.run(['/bin/bash', '-e', '-c', hook], env=environment,
                              capture_output=True, text=True, timeout=60)

    def test_real_skill_installs_standalone_with_valid_links_and_examples(self):
        real_source = REPO / 'skills/checklist'
        (self.home / '.gemini/config/skills').mkdir(parents=True)
        result, rows = self.run_script('--apply', source=real_source)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual({rows['claude']['action'], rows['codex']['action'], rows['gemini']['action']}, {'installed'})
        self.assertEqual(skill_references.index_errors(REPO), [])
        self.assertEqual(skill_references.operation_table_errors(REPO), [])
        self.assertEqual(skill_references.repo_link_errors(REPO), [])
        validator = REPO / 'scripts/skill_references.py'
        manifest = json.loads(subprocess.run(
            [sys.executable, str(validator), '--package', str(real_source), '--manifest'],
            env=self.environment, capture_output=True, text=True, check=True, timeout=60).stdout)
        self.assertTrue(manifest['valid']);self.assertEqual(manifest['digest'], rows['claude']['skill_digest'])
        for target in (real_source, self.claude, self.codex, self.gemini):
            errors = skill_references.package_errors(target)
            self.assertEqual(errors, [], f'standalone package errors in {target}: {errors}')
            cli = subprocess.run([sys.executable, str(validator), '--package', str(target)],
                                 env=self.environment, capture_output=True, text=True, timeout=60)
            self.assertEqual(cli.returncode, 0, cli.stderr)
            self.assertIn('skill_references ok:', cli.stdout)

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
        self.assertTrue(any('escapes standalone skill package' in e for e in link_errors), link_errors)
        self.assertTrue(any('missing link target' in e for e in link_errors), link_errors)
        self.assertTrue(any('missing heading anchor' in e for e in link_errors), link_errors)
        self.assertTrue(any('concrete private receipt path' in e for e in link_errors), link_errors)
        example_errors = skill_references.example_errors(broken)
        self.assertTrue(any('expected_sha256 does not match' in e for e in example_errors), example_errors)

    def test_package_cli_rejects_missing_non_dir_and_empty_directories(self):
        validator = REPO / 'scripts/skill_references.py'
        missing = self.root / 'definitely-missing-skill'
        file_path = self.root / 'not-a-dir.md'
        file_path.write_text('# Not a directory\n')
        empty = self.root / 'empty-skill'
        empty.mkdir()
        cases = (
            (missing, 'does not exist'),
            (file_path, 'not a directory'),
            (empty, 'missing SKILL.md'),
        )
        for target, expected in cases:
            with self.subTest(target=target.name):
                self.assertTrue(any(expected in e for e in skill_references.package_errors(target)))
                self.assertTrue(any(expected in e for e in skill_references.package_link_errors(target)))
                cli = subprocess.run([sys.executable, str(validator), '--package', str(target)],
                                     env=self.environment, capture_output=True, text=True, timeout=60)
                self.assertNotEqual(cli.returncode, 0, cli.stdout)
                self.assertIn(expected, cli.stderr)

    def test_package_cli_rejects_unlinked_reference_oversized_files_and_escaping_links(self):
        validator = REPO / 'scripts/skill_references.py'
        pkg = self.root / 'standalone-negative'
        (pkg / 'references').mkdir(parents=True)
        (pkg / 'SKILL.md').write_text(
            SKILL + '[Work](references/work.md)\n[Escape](../../docs/outside.md)\n' + ('x' * 1500) + '\n')
        (pkg / 'references/work.md').write_text('# Work\n' + ('y' * 4100) + '\n')
        (pkg / 'references/orphan.md').write_text('# Orphan\n')
        cli = subprocess.run([sys.executable, str(validator), '--package', str(pkg)],
                             env=self.environment, capture_output=True, text=True, timeout=60)
        self.assertNotEqual(cli.returncode, 0, cli.stdout)
        self.assertIn('does not link references/orphan.md', cli.stderr)
        self.assertIn('SKILL.md: exceeds 1500 B budget', cli.stderr)
        self.assertIn('references/work.md: exceeds 4096 B budget', cli.stderr)
        self.assertIn('escapes standalone skill package', cli.stderr)

    def test_installed_skill_provides_self_contained_quick_start_and_role_guides(self):
        result, _ = self.run_script('--apply', source=REPO / 'skills/checklist')
        self.assertEqual(result.returncode, 0, result.stderr)
        expected = {
            'quick-start.md': ('project_resolve', 'project_list', 'task_context', 'work_claim', 'work_checkpoint',
                               'message_send', 'work_source_capture', 'work_submit', 'command_status', 'work_takeover', 'next_action'),
            'worker-guide.md': ('work_claim', 'work_checkpoint', 'work_source_capture', 'work_submit', 'work_takeover', 'silence never releases a claim'),
            'coordinator-guide.md': ('task_bulk_edit', 'expected_membership', 'batch_prepare', 'batch_submit',
                                     'review_draft_submit', 'work_takeover', 'failed-only rechecks'),
            'reviewer-guide.md': ('review_prepare', 'review_context', 'review_evidence_add', 'review_record', 'review_draft_save',
                                  'review_draft_submit', 'batch_prepare', 'batch_review_record', 'failed-only rechecks'),
        }
        for target in (self.claude, self.codex):
            skill_text = (target / 'SKILL.md').read_text()
            for name, terms in expected.items():
                self.assertIn(f'references/{name}', skill_text)
                body = (target / 'references' / name).read_text();lowered = body.lower()
                for term in terms: self.assertIn(term.lower(), lowered, f'{name} missing {term}')
                self.assertNotIn('agent_message_send', body);self.assertNotIn('agent_resolve', body);self.assertIn('command_id', body)

    def run_status(self, *arguments, source=None):
        res = subprocess.run([sys.executable, str(SCRIPT), '--status', *arguments, '--source', str(source or self.source)],
                             env=self.environment, capture_output=True, text=True, timeout=60)
        return res, json.loads(res.stdout)

    def test_status_reports_digest_contract_gemini_t3_discovery_and_single_recovery(self):
        before_mode = os.stat(self.home).st_mode
        res, rep = self.run_status('--fail-on-drift')
        self.assertEqual((res.returncode, rep['all_available_current']), (1, False))
        self.assertEqual((rep['hosts']['gemini']['status'], rep['hosts']['gemini']['route_available']), ('unavailable', False))
        self.assertIn('--apply', rep['recovery_instruction'])
        self.assertEqual(os.stat(self.home).st_mode, before_mode);self.assertFalse((self.home / '.gemini').exists())
        (self.home / '.gemini/config/skills').mkdir(parents=True)
        linked = self.home / f'.t3/userdata/providers/antigravity/{"a" * 64}/config';linked.mkdir(parents=True)
        (linked / 'skills').symlink_to(self.home / '.gemini/config/skills')
        (self.home / f'.t3/userdata/providers/antigravity/{"b" * 64}/config/skills').mkdir(parents=True)
        self.old_copy(self.home / '.codex/skills/checklist')
        apply_res, rows = self.run_script('--apply')
        self.assertEqual(apply_res.returncode, 0, apply_res.stderr)
        self.assertEqual({rows[h]['action'] for h in ('claude', 'codex', 'gemini')}, {'installed'})
        res, rep = self.run_status('--fail-on-drift')
        self.assertEqual((res.returncode, rep['all_available_current'], rep['recovery_instruction']), (0, True, None))
        self.assertEqual(rep['hosts']['gemini']['t3_profiles'], {'total': 2, 'linked_to_global': 1, 'unlinked': 1, 'unlinked_with_checklist': 0})
        self.assertEqual(rep['hosts']['codex']['alternate_discovery']['skill_name'], 'checklist')

    def test_contract_drift_broken_source_and_symlink_diagnostics(self):
        (self.home / '.gemini/config/skills').mkdir(parents=True);self.run_script('--apply')
        res, rep = self.run_status('--server-version', '9.9.9', '--fail-on-drift')
        self.assertEqual((res.returncode, rep['hosts']['claude']['status'], rep['hosts']['claude']['contract_match']), (1, 'stale', False))
        self.assertIn('9.9.9/', rep['recovery_instruction'])
        apply_res, rows = self.run_script('--apply', '--server-version', '9.9.9')
        self.assertEqual(apply_res.returncode, 0, apply_res.stderr)
        self.assertEqual({rows[h]['action'] for h in ('claude', 'codex', 'gemini')}, {'replaced'});self.assertEqual(len(self.trash_entries()), 3)
        (self.gemini / 'references/work.md').write_text('local gemini edit\n')
        (self.source / 'SKILL.md').write_text(SKILL + 'v3\n[Work](references/work.md)\n')
        _, rows = self.run_script('--apply', '--server-version', '9.9.9')
        self.assertEqual((rows['gemini']['status'], rows['claude']['action']), ('locally_modified', 'replaced'))
        self.assertEqual((self.gemini / 'references/work.md').read_text(), 'local gemini edit\n')
        res, rep = self.run_status('--server-version', '9.9.9', '--fail-on-drift')
        self.assertEqual(res.returncode, 1);self.assertIn('local edits', rep['recovery_instruction'])
        broken = self.root / 'broken-source';(broken / 'references').mkdir(parents=True)
        (broken / 'SKILL.md').write_text(SKILL + 'no link\n');(broken / 'references/orphan.md').write_text('# Orphan\n')
        bad_res, bad_rows = self.run_script('--apply', source=broken)
        self.assertEqual((bad_res.returncode, bad_rows[None]['action']), (2, 'refused'))
        self.assertIn('manifest failed validation', bad_rows[None]['reason'])
        link_home = self.root / 'link-home';(link_home / '.claude/skills').mkdir(parents=True)
        (link_home / '.claude/skills/checklist').symlink_to(self.source)
        res, lrep = self.run_status('--home', str(link_home))
        self.assertEqual((res.returncode, lrep['hosts']['claude']['status'], lrep['hosts']['claude']['contract_match'], lrep['hosts']['claude']['availability']),
                         (0, 'symlinked', True, 'available'))


if __name__ == '__main__':
    unittest.main()
