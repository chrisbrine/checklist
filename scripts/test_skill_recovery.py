"""Standalone budget, link, privacy, JSON, and decision-tree tests for CL-731 recovery references."""
import json
from pathlib import Path
import re
import shutil
import sys
import unittest
from unittest import mock

_SCRIPTS = str(Path(__file__).resolve().parent)
if _SCRIPTS not in sys.path:
    sys.path.insert(0, _SCRIPTS)

from skill_install_fixture import REPO, SKILL, SkillInstallFixture
import skill_references

SKILL_ROOT = REPO / 'skills/checklist'
RECOVERY_FILES = ('recovery.md', 'recovery-claims.md', 'recovery-coordination.md')
WRITE_TOOLS = frozenset({'work_handoff_accept', 'work_takeover', 'work_claim', 'work_checkpoint'})
HEX_TOKEN = re.compile(r'[0-9a-f]{64}', re.I)

SYMPTOM_SECTIONS = {
    'recovery-claims.md': (
        'Still-running writer',
        'Lost claim token',
        'Operation timeout or unknown outcome',
    ),
    'recovery-coordination.md': (
        'Acknowledged but unanswered request',
        'Partial review return',
        'Stale catalog',
        'Ambiguous or unregistered project',
    ),
}
REQUIRED_LABELS = ('- **First read**:', '- **Evidence**:', '- **Next action**:', '- **Stop/escalate**:', '- **Rules**:')
REQUIRED_HUB_TERMS = (
    'recovery.next_action',
    'reconciliation',
    'Waiting',
    'Replay identical admitted command',
    'Cooperative handoff',
    'Reasoned takeover',
    'Silence, delivery, or timeout never grants authority',
    'Verify actual writer state',
    'Preserve passing cases',
    'workspace_path',
    'Omit `command_id` on new writes',
)


def _split_sections(text: str) -> dict[str, str]:
    sections: dict[str, str] = {}
    matches = list(re.finditer(r'^## (.+)$', text, re.M))
    for index, match in enumerate(matches):
        end = matches[index + 1].start() if index + 1 < len(matches) else len(text)
        sections[match.group(1).strip()] = text[match.end():end]
    return sections


def _inline_calls(text: str) -> list[tuple[str, dict]]:
    calls: list[tuple[str, dict]] = []
    for match in re.finditer(r'`([a-z_]+)\((\{[^`]+\})\)`', text):
        calls.append((match.group(1), json.loads(match.group(2))))
    return calls


class RecoverySkillReferenceTests(SkillInstallFixture):
    def test_recovery_references_meet_budget_link_privacy_and_json_rules(self):
        resolved = SKILL_ROOT.resolve()
        for name in RECOVERY_FILES:
            path = resolved / 'references' / name
            self.assertTrue(path.is_file(), f'missing {path}')
            size = path.stat().st_size
            self.assertLessEqual(size, skill_references.REFERENCE_MAX_BYTES, f'{name} is {size} B')
            rel = f'references/{name}'
            self.assertEqual(skill_references._file_link_errors(path, resolved, rel), [])
            self.assertEqual(skill_references._file_example_errors(path, resolved, rel), [])
            body = path.read_text()
            self.assertIsNone(HEX_TOKEN.search(body), f'{name} must never contain a 64-hex secret token')
            for tool, args in _inline_calls(body):
                self.assertIsInstance(args, dict, (name, tool))
                if tool in WRITE_TOOLS:
                    self.assertNotIn('command_id', args, f'{name}: write example {tool} must omit command_id')
            for block in re.findall(r'```json\n(.*?)\n```', body, re.S):
                parsed = json.loads(block)
                self.assertIsInstance(parsed, dict)
                if 'expected_revision' in parsed:
                    self.assertNotIn('command_id', parsed, f'{name}: fresh write block must omit command_id')

    def test_recovery_trees_cover_all_seven_symptoms_four_modes_and_invariants(self):
        hub = (SKILL_ROOT / 'references/recovery.md').read_text()
        for term in REQUIRED_HUB_TERMS:
            self.assertIn(term, hub, f'recovery.md missing required rule/term: {term}')
        for filename, headings in SYMPTOM_SECTIONS.items():
            body = (SKILL_ROOT / 'references' / filename).read_text()
            sections = _split_sections(body)
            for heading in headings:
                self.assertIn(heading, sections, f'{filename} missing section {heading!r}')
                slug = skill_references._heading_slug(heading)
                self.assertIn(f'{filename}#{slug}', hub, f'recovery.md missing router link to {filename}#{slug}')
                section = sections[heading]
                for label in REQUIRED_LABELS:
                    self.assertIn(label, section, f'{filename} :: {heading} missing {label}')

    def test_recovery_index_reaches_split_parts_in_standalone_package(self):
        pkg = self.root / 'recovery-pkg'
        refs = pkg / 'references'
        refs.mkdir(parents=True)
        (pkg / 'SKILL.md').write_text(SKILL + '- [Recovery](references/recovery.md)\n')
        queue = list(RECOVERY_FILES)
        seen: set[str] = set()
        while queue:
            name = queue.pop(0)
            if name in seen:
                continue
            seen.add(name)
            src = SKILL_ROOT / 'references' / name
            shutil.copy2(src, refs / name)
            for _, target in skill_references.markdown_links(src.read_text()):
                file_part = target.split('#', 1)[0]
                if file_part.endswith('.md') and file_part not in seen:
                    queue.append(file_part)
        without_recovery = tuple(x for x in skill_references.REFERENCE_INDEXES if x != 'recovery.md')
        with mock.patch.object(skill_references, 'REFERENCE_INDEXES', without_recovery):
            without_index = skill_references.package_index_errors(pkg)
        self.assertTrue(any('recovery-claims.md' in err for err in without_index), without_index)
        self.assertTrue(any('recovery-coordination.md' in err for err in without_index), without_index)
        extended = tuple(dict.fromkeys((*skill_references.REFERENCE_INDEXES, 'recovery.md')))
        with mock.patch.object(skill_references, 'REFERENCE_INDEXES', extended):
            self.assertEqual(skill_references.package_budget_errors(pkg), [])
            self.assertEqual(skill_references.package_link_errors(pkg), [])
            self.assertEqual(skill_references.example_errors(pkg), [])
            self.assertEqual(
                [e for e in skill_references.package_index_errors(pkg) if 'recovery-' in e],
                [],
            )

    def test_negative_recovery_fixtures_fail_closed(self):
        bad = self.root / 'bad-recovery'
        (bad / 'references').mkdir(parents=True)
        (bad / 'SKILL.md').write_text(SKILL + '[Recovery](references/recovery.md)\n')
        (bad / 'references/recovery.md').write_text(
            '# Recovery\n[Escape](../../docs/outside.md)\n[Broken](recovery.md#missing-anchor)\n'
            'See /evidence/checklist/2026-12-24-private-receipt.md\n'
            '```json\n{"broken": }\n```\n' + ('z' * 4100) + '\n'
        )
        budget = skill_references.package_budget_errors(bad)
        links = skill_references.package_link_errors(bad)
        examples = skill_references.example_errors(bad)
        self.assertTrue(any('exceeds 4096 B budget' in e for e in budget), budget)
        self.assertTrue(any('escapes standalone skill package' in e for e in links), links)
        self.assertTrue(any('missing heading anchor' in e for e in links), links)
        self.assertTrue(any('concrete private receipt path' in e for e in links), links)
        self.assertTrue(any('invalid JSON example' in e for e in examples), examples)


if __name__ == '__main__':
    unittest.main()
