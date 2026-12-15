"""Shared fixture for the skill installer tests (CL-423/CL-330).

Each test uses a temporary home, source and Trash folder. Nothing touches the real home or
the shared container Trash: every installer run gets `HOME` and `CHECKLIST_TRASH_DIR` set to
temporary folders.
"""
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import unittest

REPO = Path(__file__).resolve().parents[1]
SCRIPT = REPO / 'script/install_skill.py'
RECEIPT = '.checklist-skill-receipt.json'
SKILL = '---\nname: checklist\ndescription: fixture\n---\n# Checklist\n'
NEW_SKILL = SKILL + 'new rule\n[Work](references/work.md)\n'
for folder in (REPO / 'script', REPO / 'scripts'):
    if str(folder) not in sys.path:
        sys.path.insert(0, str(folder))


def files_of(root):
    return {path.relative_to(root).as_posix(): path.read_text()
            for path in sorted(root.rglob('*')) if path.is_file()}


def make_writable(root):
    """Let the temporary-folder cleanup remove read-only fixtures."""
    for path in [root, *root.rglob('*')]:
        if not path.is_symlink():
            os.chmod(path, os.lstat(path).st_mode | stat.S_IWUSR)


class SkillInstallFixture(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        self.addCleanup(make_writable, self.root)
        self.home = self.root / 'home'
        (self.home / '.claude').mkdir(parents=True)
        (self.home / '.agents').mkdir()
        resources = self.root / 'Checklist.app/Contents/Resources'
        self.source = resources / 'skills/checklist'
        (self.source / 'references').mkdir(parents=True)
        (self.source / 'SKILL.md').write_text(NEW_SKILL)
        (self.source / 'references/work.md').write_text('new work\n')
        build = {'version': '0.0.1.9', 'build_number': 999, 'build_id': 'fixture', 'source_fingerprint': 'f' * 64}
        (resources / 'build-info.json').write_text(json.dumps(build))
        self.claude = self.home / '.claude/skills/checklist'
        self.codex = self.home / '.agents/skills/checklist'
        self.gemini = self.home / '.gemini/config/skills/checklist'
        self.trash = self.root / 'trash'
        self.environment = dict(os.environ, HOME=str(self.home), CHECKLIST_TRASH_DIR=str(self.trash))

    def run_script(self, *arguments, source=None, cwd=None):
        result = subprocess.run([sys.executable, str(SCRIPT), *arguments, '--source', str(source or self.source)],
                                env=self.environment, capture_output=True, text=True, timeout=60, cwd=cwd)
        rows = [json.loads(line) for line in result.stdout.splitlines() if line.strip()]
        return result, {row.get('host'): row for row in rows}

    def run_status(self, *arguments, source=None, cwd=None):
        result = subprocess.run(
            [sys.executable, str(SCRIPT), '--status', *arguments, '--source', str(source or self.source)],
            env=self.environment, capture_output=True, text=True, timeout=60, cwd=cwd)
        return result, json.loads(result.stdout)

    def old_copy(self, target, skill=SKILL + 'old rule\n', read_only=False):
        (target / 'references').mkdir(parents=True)
        (target / 'SKILL.md').write_text(skill)
        (target / 'references/work.md').write_text('old work\n')
        if read_only:
            for path in [*target.rglob('*'), target]:
                os.chmod(path, os.stat(path).st_mode & ~(stat.S_IWUSR | stat.S_IWGRP | stat.S_IWOTH))

    def trash_entries(self):
        return sorted(self.trash.iterdir()) if self.trash.exists() else []
