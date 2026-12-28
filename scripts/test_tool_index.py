"""Unit, determinism, lookup and negative-mutation tests for scripts/generate_tool_index.py (CL-729)."""
from __future__ import annotations

import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

REPO = Path(__file__).resolve().parents[1]
SCRIPTS = REPO / 'scripts'
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))

import generate_tool_index as gen  # noqa: E402
import skill_references  # noqa: E402

CATALOG_SOURCES = (
    'server/crates/checklist-wire/src/catalog_sets.rs',
    'server/crates/checklist-wire/src/catalog_contract.rs',
    'server/crates/checklist-api-catalog/src/schema/wire_definitions.json',
    'server/crates/checklist-api-catalog/src/schema/compatibility.rs',
    'server/crates/checklist-api-catalog/src/families/work.rs',
    'server/crates/checklist-api-catalog/src/families/projects.rs',
    'server/crates/checklist-api-catalog/src/families/communication.rs',
    'server/crates/checklist-api-catalog/src/families/storage.rs',
    'server/crates/checklist-api-catalog/src/families/host.rs',
    'server/crates/checklist-api-catalog/src/families/integrations.rs',
    'server/crates/checklist-api-catalog/src/families/integrations/catalog.rs',
    'server/crates/checklist-store-media-authoring/src/lib.rs',
    'server/crates/checklist-domain/src/media_decisions/mod.rs',
    'server/crates/checklist-domain/src/media_intake/mod.rs',
    'server/crates/checklist-client-transport/src/mcp.rs',
    'server/crates/checklist-cli-container-relay/src/workspace_bind.rs',
)


def _copy_fixture_repo(dest: Path) -> Path:
    for rel in (*CATALOG_SOURCES, 'AGENTS.md'):
        target = dest / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(REPO / rel, target)
    shutil.copytree(REPO / 'skills/checklist', dest / 'skills/checklist')
    return dest


def _dir_digests(folder: Path) -> dict[str, str]:
    return {
        p.name: hashlib.sha256(p.read_bytes()).hexdigest()
        for p in sorted(folder.glob('tool-index*.md'))
    }


def _run_cli(*args: str, unset_session: bool = False) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    if unset_session:
        for key in list(env):
            if any(tok in key for tok in ('SESSION', 'CODEX', 'CLAUDE', 'GEMINI', 'ANTIGRAVITY', 'T3_')):
                env.pop(key, None)
    return subprocess.run(
        [sys.executable, '-B', str(SCRIPTS / 'generate_tool_index.py'), *args],
        capture_output=True, text=True, timeout=60, env=env,
    )


class ToolIndexTests(unittest.TestCase):
    def test_real_catalog_passes_check_and_matches_budgets_and_boundaries(self):
        self.assertEqual(gen.verify_index(REPO), [])
        for unset in (False, True):
            res = _run_cli('--check', unset_session=unset)
            self.assertEqual(res.returncode, 0, res.stderr)
            self.assertIn('tool-index ok', res.stdout)
        refs = REPO / skill_references.REFERENCES
        entries, errors = gen.load_catalog(REPO)
        self.assertEqual(errors, [])
        self.assertEqual(len(entries), 193)
        self.assertNotIn('agent_resolve', entries)
        self.assertNotIn('agent_message_send', entries)
        hub = (refs / gen.INDEX_FILE).read_text()
        lookup = (refs / gen.LOOKUP_FILE).read_text()
        for label in ('Work', 'Coordination', 'Review', 'Admin'):
            self.assertIn(f'| {label} |', hub)
        for phrase in ('grants no authority', 'no host credentials or private paths', 'current mcp discovery'):
            self.assertIn(phrase, hub.lower())
        for phrase in ('names-only host', 'searchable host', 'when a capability is absent', 'grants no authority'):
            self.assertIn(phrase, lookup.lower())
        for path in sorted(refs.glob('tool-index*.md')):
            self.assertLessEqual(path.stat().st_size, skill_references.REFERENCE_MAX_BYTES, path.name)

    def test_repeated_generation_is_byte_deterministic(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            out_a = root / 'a' / 'references'
            out_b = root / 'b' / 'references'
            gen.generate_index(REPO, out_a)
            gen.generate_index(REPO, out_b)
            self.assertEqual(_dir_digests(out_a), _dir_digests(out_b))
            self.assertEqual(_dir_digests(out_a), _dir_digests(REPO / skill_references.REFERENCES))

    def test_lookup_on_names_only_and_searchable_hosts_without_full_scan(self):
        refs = REPO / skill_references.REFERENCES
        entries, _ = gen.load_catalog(REPO)
        bare_names = frozenset(entries)
        searchable_catalog = {name: f'{e.tool_set}: {e.purpose}' for name, e in entries.items()}
        hub_text = (refs / gen.INDEX_FILE).read_text()
        lookup_text = (refs / gen.LOOKUP_FILE).read_text()
        scenarios = {
            'Service status': ('service_info', 'project_resolve', 'diagnostics_summary'),
            'Handoffs': ('work_handoff_prepare', 'work_handoff_offer', 'work_handoff_accept', 'work_handoff'),
            'Waits': ('work_wait_list', 'work_wait_record', 'wait_notice_prepare', 'wait_notice_send'),
            'Preparation tools': ('work_submit_prepare', 'work_validate', 'work_handoff_prepare', 'review_prepare_assessment', 'batch_prepare'),
            'Recovery': ('work_resume', 'command_status', 'operation_wait', 'work_takeover', 'work_recover'),
        }
        for scenario, targets in scenarios.items():
            row_match = re.search(rf'^\|\s*{re.escape(scenario)}\s*\|([^\n]+)$', lookup_text, re.M)
            self.assertIsNotNone(row_match, f'missing scenario {scenario}')
            row = row_match.group(1)
            # Names-only host: locate target names via lookup/index without scanning all 176 schemas.
            linked_sections = set(re.findall(r'\]\((tool-index-[a-z-]+\.md)\)', row))
            self.assertTrue(linked_sections, f'{scenario} should link target section(s)')
            section_text = '\n'.join((refs / fn).read_text() for fn in linked_sections)
            opened_names_only = [t for t in targets if t in bare_names and f'`{t}`' in section_text]
            self.assertEqual(tuple(opened_names_only), targets, f'names-only lookup failed for {scenario}')
            self.assertLess(len(opened_names_only), len(entries) // 10)
            # Searchable host: set prefix + intent terms find targets directly from descriptions.
            for tool in targets:
                self.assertIn(f'`{tool}`', row + hub_text)
                self.assertTrue(searchable_catalog[tool].startswith(f'{entries[tool].tool_set}: '))

    def test_negative_missing_and_renamed_methods(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = _copy_fixture_repo(Path(tmp))
            work_path = repo / skill_references.REFERENCES / 'tool-index-work.md'
            orig_work = work_path.read_text()
            work_path.write_text('\n'.join(l for l in orig_work.splitlines() if '`work_resume`' not in l) + '\n')
            errs = gen.verify_index(repo)
            self.assertTrue(any('missing method' in e and 'work_resume' in e for e in errs), errs)
            work_path.write_text(orig_work.replace('`work_resume`', '`work_resume_v2`'))
            errs = gen.verify_index(repo)
            self.assertTrue(any('renamed or removed method' in e and 'work_resume_v2' in e for e in errs), errs)
            self.assertTrue(any('missing method' in e and 'work_resume' in e for e in errs), errs)

    def test_negative_changed_required_selectors(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = _copy_fixture_repo(Path(tmp))
            work_path = repo / skill_references.REFERENCES / 'tool-index-work.md'
            orig_work = work_path.read_text()
            work_path.write_text(orig_work.replace(
                '| `work_claim` | `project_id`, `expected_revision`, `task_id` |',
                '| `work_claim` | `project_id`, `task_id` |',
            ))
            errs = gen.verify_index(repo)
            self.assertTrue(any('changed required selectors' in e and 'work_claim' in e for e in errs), errs)
            self.assertNotEqual(_run_cli('--repo', str(repo), '--check').returncode, 0)
            work_path.write_text(orig_work)
            contract = repo / 'server/crates/checklist-wire/src/catalog_contract.rs'
            contract.write_text(contract.read_text().replace(
                '(&["work_claim"], &["task_id", "expected_revision"]),',
                '(&["work_claim"], &["task_id", "expected_revision", "claim_nonce"]),',
            ))
            errs = gen.verify_index(repo)
            self.assertTrue(any('changed required selectors' in e and 'work_claim' in e for e in errs), errs)

    def test_negative_unclassified_entries_in_catalog_and_index(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = _copy_fixture_repo(Path(tmp))
            work_rs = repo / 'server/crates/checklist-api-catalog/src/families/work.rs'
            work_rs.write_text(work_rs.read_text().replace(
                'Tool::workflow("work_release", &[]).roles(WR),',
                'Tool::workflow("work_release", &[]).roles(WR),\n        Tool::workflow("work_unclassified_probe", &[]).roles(WR),',
            ))
            errs = gen.verify_index(repo)
            self.assertTrue(any('unclassified registered tool' in e and 'work_unclassified_probe' in e for e in errs), errs)
            sets_rs = repo / 'server/crates/checklist-wire/src/catalog_sets.rs'
            sets_rs.write_text(sets_rs.read_text().replace(
                '"work_validate",',
                '"work_unclassified_probe",\n    "work_validate",',
            ))
            errs = gen.verify_index(repo)
            self.assertTrue(any('unclassified tool (missing section/route classification)' in e and 'work_unclassified_probe' in e for e in errs), errs)

    def test_negative_broken_links_unlinked_section_budget_and_privacy(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = _copy_fixture_repo(Path(tmp))
            refs = repo / skill_references.REFERENCES
            hub = refs / gen.INDEX_FILE
            orig_hub = hub.read_text()
            # 1. Broken file link, escaping link, bad anchor, and unlinked split file
            mutated = orig_hub.replace('(tool-index-review.md)', '(missing-target.md)')
            mutated += '\n[Escape](../../../AGENTS.md) [BadAnchor](work.md#no-such-heading)\n'
            hub.write_text(mutated)
            errs = gen.verify_index(repo)
            for needle in ('broken reference: missing-target.md', 'broken reference: ../../../AGENTS.md',
                           'broken reference anchor: work.md#no-such-heading',
                           'does not link split section tool-index-review.md'):
                self.assertTrue(any(needle in e for e in errs), (needle, errs))
            # 2. Unknown tool cited in intent / lookup table
            hub.write_text(orig_hub.replace('`service_info`', '`service_info_renamed`', 1))
            errs = gen.verify_index(repo)
            self.assertTrue(any('unknown tool reference `service_info_renamed`' in e for e in errs), errs)
            hub.write_text(orig_hub)
            # 3. Budget overflow (> 4096 B) and private identifier / receipt leak
            review = refs / 'tool-index-review.md'
            orig_rev = review.read_text()
            review.write_text(
                orig_rev + '\n' + '/' + 'Users/alice/private ' + '/' + 'evidence/nalgrove/2026-12-24-secret.md\n'
                + ('x' * 2000) + '\n'
            )
            errs = gen.verify_index(repo)
            self.assertTrue(any('exceeds 4096 B budget' in e for e in errs), errs)
            self.assertTrue(any('private identifier (home_path)' in e for e in errs), errs)
            self.assertTrue(any('private receipt path' in e for e in errs), errs)


if __name__ == '__main__':
    unittest.main()
