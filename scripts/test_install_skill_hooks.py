"""The legacy `script/build_and_run.sh` install hook runs the skill installer and never fails (CL-423).

Fixture folders only: see `skill_install_fixture.py`.
"""
import json
import subprocess
import unittest

from skill_install_fixture import REPO, SkillInstallFixture


class InstallSkillHookTests(SkillInstallFixture):
    def run_install_hook(self):
        script = (REPO / 'script/build_and_run.sh').read_text()
        hook = script[script.index('# CL-423:'):script.index('POST_INSTALL_CLEANUP_ATTEMPT=')]
        capture = self.root / 'capture'
        capture.mkdir()
        environment = dict(self.environment, ROOT_DIR=str(REPO), DEST=str(self.source.parents[3]),
                           CAPTURE_DIR=str(capture))
        return subprocess.run(['/bin/bash', '-e', '-c', hook], env=environment,
                              capture_output=True, text=True, timeout=60)

    def report_rows(self):
        report = self.root / 'capture/skill-install.jsonl'
        return report, {row['host']: row for row in map(json.loads, report.read_text().splitlines())}

    def test_install_script_calls_skill_install_after_installed_verification_and_never_fails(self):
        script = (REPO / 'script/build_and_run.sh').read_text()
        call = script.index('script/install_skill.py')
        self.assertLess(script.index('script/install_recovery.py" "$ROOT_DIR" "$DEST"'), call)
        self.assertLess(script.index('echo "Installed $DEST"'), call)
        self.assertGreater(call, script.index('case "$MODE" in --stage|--rebuild-stage|--clean-stage) echo "Staged'))
        line = script[script.rindex('\n', 0, call):script.index('\n', call)]
        self.assertIn('--apply', line)
        self.assertIn('skill-install.jsonl', line)
        self.assertIn('||', line)

    def test_install_hook_forwards_skip_warnings_without_failing(self):
        self.old_copy(self.claude, skill='---\nname: other-skill\n---\nnot ours\n')
        result = self.run_install_hook()
        self.assertEqual(result.returncode, 0, result.stderr)
        report, rows = self.report_rows()
        self.assertEqual(rows['claude']['action'], 'skip')
        self.assertEqual(result.stderr.splitlines(),
                         [f"Checklist skill for claude not updated: {rows['claude']['reason']}; {self.claude}"])
        self.assertEqual((self.root / 'capture/skill-install.stderr').read_text(), result.stderr)
        self.assertIn('Skill install report: ' + str(report), result.stdout)

    def test_install_hook_does_not_fail_when_skill_install_fails(self):
        self.old_copy(self.claude)
        blocked_trash = self.home / 'blocked-trash'
        blocked_trash.write_text('not a folder\n')
        self.environment['CHECKLIST_TRASH_DIR'] = str(blocked_trash)
        result = self.run_install_hook()
        self.assertEqual(result.returncode, 0, result.stderr)
        report, rows = self.report_rows()
        self.assertEqual(rows['claude']['action'], 'failed')
        self.assertIn('Warning: the Checklist skill copies were not all installed; report: ' + str(report),
                      result.stderr)
        self.assertIn(rows['claude']['leftover_incoming'][0], result.stderr)


if __name__ == '__main__':
    unittest.main()
