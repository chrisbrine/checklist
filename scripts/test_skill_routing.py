#!/usr/bin/env python3
"""Standalone intent-routing, handoff-distinction and budget tests for the Checklist skill (CL-727)."""
from __future__ import annotations

from collections import deque
from pathlib import Path
import re
import shutil
import sys
import unittest

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

from skill_install_fixture import REPO, SKILL, SkillInstallFixture  # noqa: E402
import skill_references  # noqa: E402

SKILL_AUDIT_RS = REPO / 'server/crates/checklist-difftest/tests/pass36_skill_catalog/skill_audit.rs'
ROLE_GUIDES = ('quick-start.md', 'worker-guide.md', 'coordinator-guide.md', 'reviewer-guide.md')

# (intent_label, expected_read_tools, expected_write_tools, expected_guides, max_tool_hops)
INTENT_SPECS = (
    ('Named ticket', ('project_resolve', 'task_context'), ('work_claim', 'work_scope_adjust', 'work_checkpoint'),
     ('quick-start.md', 'review-route.md'), 1),
    ('Assigned work', ('project_resolve', 'my_work', 'changes_list', 'task_list'),
     ('work_claim', 'work_checkpoint', 'message_ack'), ('worker-guide.md',), 1),
    ('Resume', ('service_info', 'work_resume', 'changes_list', 'command_status'),
     ('work_claim', 'work_takeover', 'triage_orchestrate', 'policy_acknowledge', 'message_ack'),
     ('claims.md', 'orchestration-handover.md'), 1),
    ('Actionable inbox', ('session_inbox', 'message_mentions_prepare', 'message_delivery_list'),
     ('message_ack', 'message_send'), ('messages-workflow.md',), 1),
    ('Parallel planning', ('triage_parallel_suggest', 'work_reservations_preview', 'task_bulk_edit'),
     ('triage_orchestrate', 'group_membership', 'task_bulk_edit', 'batch_prepare', 'batch_claim',
      'work_claim', 'work_wait_record'), ('coordinator-guide.md', 'coordinate-triages.md'), 1),
    ('Triage overview', ('triage_overview', 'work_wait_list', 'work_health_get'),
     ('triage_orchestrate', 'wait_notice_prepare', 'wait_notice_send', 'message_send', 'work_takeover'),
     ('coordinate-health.md', 'coordinate-waiters.md'), 1),
    ('Cooperative handoff', ('work_handoff_prepare', 'session_list'),
     ('work_handoff_offer', 'work_handoff', 'work_handoff_accept'), ('handoffs.md',), 1),
    ('Delegation', ('task_context', 'session_list', 'work_reservations_preview'),
     ('work_delegate', 'work_child_accept', 'work_release'), ('handoffs.md',), 1),
    ('Submission', ('work_submit_prepare', 'work_validate', 'task_context'),
     ('attachment_add', 'work_source_capture', 'work_submit', 'batch_submit'),
     ('submission.md', 'reports.md'), 1),
    ('Independent review', ('task_context', 'review_batch_inputs', 'review_context', 'review_prepare'),
     ('work_claim', 'batch_claim', 'review_prepare_assessment', 'work_validate', 'review_evidence_add',
      'review_record', 'batch_review_record', 'review_draft_save', 'review_draft_submit'),
     ('reviewer-guide.md', 'review.md'), 1),
    ('Triage outcome', ('triage_outcome', 'wait_notice_prepare'),
     ('wait_notice_send', 'batch_complete_passing', 'task_complete', 'batch_retriage_remaining',
      'triage_orchestrate'), ('closeout.md',), 1),
)

ROUTE_COMPARE_SPECS = (
    ('Cooperative handoff', ('work_handoff_prepare', 'session_list'),
     ('work_handoff_offer', 'work_handoff', 'work_handoff_accept'),
     ('offer moves nothing', 'ends the holder claim', 'triage stays separate')),
    ('Reasoned takeover', ('work_resume', 'task_context', 'work_health_get'), ('work_takeover',),
     ('ends prior claim and delegated children', 're-capture before submit')),
    ('Child delegation', ('task_context', 'session_list', 'work_reservations_preview'),
     ('work_delegate', 'work_child_accept'),
     ('parent keeps its claim', 'launches nothing', 'work_release')),
    ('Triage orchestration', ('triage_overview', 'work_resume', 'work_handoff_prepare', 'service_info'),
     ('triage_orchestrate',), ('moves coordination only', 'never individual ticket claims')),
)


def parse_markdown_table(text: str) -> dict[str, list[str]]:
    """Parse pipe-table rows keyed by first column text (excluding header and separator)."""
    rows: dict[str, list[str]] = {}
    in_table = False
    for raw in text.splitlines():
        line = raw.strip()
        if not line.startswith('|') or not line.endswith('|'):
            in_table = False
            continue
        cells = [cell.strip() for cell in line.strip('|').split('|')]
        if all(re.fullmatch(r':?-{2,}:?', cell) for cell in cells):
            in_table = True
            continue
        if in_table and cells:
            rows[cells[0]] = cells
    return rows


def shortest_hop_map(skill_root: Path) -> tuple[dict[str, int], dict[str, list[str]]]:
    """BFS shortest paths from SKILL.md using only internal links inside `skill_root`."""
    root = skill_root.resolve()
    distances: dict[str, int] = {'SKILL.md': 0}
    paths: dict[str, list[str]] = {'SKILL.md': ['SKILL.md']}
    queue: deque[str] = deque(['SKILL.md'])
    while queue:
        current = queue.popleft()
        src = root / current
        for _, raw in skill_references.markdown_links(src.read_text()):
            target, _, _ = raw.partition('#')
            dest = (src.parent / target).resolve() if target else src
            if not dest.is_relative_to(root) or not dest.is_file():
                continue
            rel = dest.relative_to(root).as_posix()
            if rel not in distances:
                distances[rel] = distances[current] + 1
                paths[rel] = [*paths[current], rel]
                queue.append(rel)
    return distances, paths


def shortest_hops_to_token(skill_root: Path, distances: dict[str, int], token: str) -> int | None:
    """Minimum hop count from SKILL.md to a reachable markdown file citing `token`."""
    best: int | None = None
    for rel, hops in sorted(distances.items(), key=lambda item: (item[1], item[0])):
        if best is not None and hops >= best:
            break
        if token in (skill_root / rel).read_text():
            best = hops
    return best


def rust_reference_indexes() -> tuple[str, ...]:
    body = SKILL_AUDIT_RS.read_text()
    match = re.search(r'const REFERENCE_INDEXES:\s*&\[&str\]\s*=\s*&\[(.*?)\];', body, re.S)
    if not match:
        raise AssertionError('REFERENCE_INDEXES not found in skill_audit.rs')
    return tuple(re.findall(r'"([^"]+)"', match.group(1)))


class SkillRoutingTests(SkillInstallFixture):
    def install_standalone_copy(self) -> Path:
        """Install skills/checklist into a temp home and copy it outside any repo checkout."""
        (self.home / '.gemini/config/skills').mkdir(parents=True, exist_ok=True)
        result, rows = self.run_script('--apply', source=REPO / 'skills/checklist')
        self.assertEqual(result.returncode, 0, f'{result.stdout}\n{result.stderr}')
        self.assertEqual({rows[h]['action'] for h in ('claude', 'codex', 'gemini')}, {'installed'})
        standalone = self.root / 'isolated-no-repo/checklist'
        shutil.copytree(self.claude, standalone)
        self.assertFalse((standalone.parent / '.git').exists())
        self.assertFalse((standalone.parent / 'docs').exists())
        return standalone

    def test_standalone_package_budgets_and_reference_integrity(self):
        standalone = self.install_standalone_copy()
        for target in (standalone, self.claude, self.codex, self.gemini):
            self.assertEqual(skill_references.package_errors(target), [])
        skill_path = standalone / 'SKILL.md'
        self.assertLessEqual(skill_path.stat().st_size, skill_references.SKILL_MAX_BYTES)
        for ref in sorted((standalone / 'references').rglob('*.md')):
            self.assertLessEqual(ref.stat().st_size, skill_references.REFERENCE_MAX_BYTES, ref.name)
        skill_text = skill_path.read_text()
        self.assertIn('KEY "Title"', skill_text)
        self.assertIn('omit `command_id`', skill_text.lower())
        for guide in ROLE_GUIDES:
            self.assertIn(f'references/{guide}', skill_text)

    def test_all_eleven_intents_route_from_skill_entry_point(self):
        standalone = self.install_standalone_copy()
        distances, _ = shortest_hop_map(standalone)
        self.assertEqual(distances.get('references/routing.md'), 1)
        self.assertEqual(distances.get('references/handoffs.md'), 1)
        skill_rows = parse_markdown_table((standalone / 'SKILL.md').read_text())
        self.assertGreaterEqual(len(skill_rows), 5, 'SKILL.md must keep a compact intent table')
        routing_rows = parse_markdown_table((standalone / 'references/routing.md').read_text())
        for intent, read_tools, write_tools, guides, max_hops in INTENT_SPECS:
            with self.subTest(intent=intent):
                self.assertIn(intent, routing_rows, f'missing intent row: {intent}')
                _, read_col, write_col, guide_col = routing_rows[intent]
                for tool in read_tools:
                    self.assertIn(f'`{tool}`', read_col, f'{intent} read column missing {tool}')
                    hops = shortest_hops_to_token(standalone, distances, f'`{tool}`')
                    self.assertIsNotNone(hops, f'{tool} unreachable from SKILL.md')
                    self.assertLessEqual(hops, max_hops, f'{tool} took {hops} hops from SKILL.md')
                for tool in write_tools:
                    self.assertIn(f'`{tool}`', write_col, f'{intent} write column missing {tool}')
                for guide in guides:
                    self.assertIn(f'({guide})', guide_col, f'{intent} missing link to {guide}')
                    self.assertIn(f'references/{guide}', distances)
                    self.assertLessEqual(distances[f'references/{guide}'], 2)
        self.assertIn('none until acting', routing_rows['Assigned work'][2].lower())
        self.assertIn('none during read', routing_rows['Triage overview'][2].lower())

    def test_handoff_takeover_delegation_and_triage_distinctions_and_invariants(self):
        standalone = self.install_standalone_copy()
        distances, _ = shortest_hop_map(standalone)
        self.assertEqual(distances.get('references/handoffs.md'), 1)
        body = (standalone / 'references/handoffs.md').read_text()
        table = parse_markdown_table(body)
        for route, read_tools, write_tools, phrases in ROUTE_COMPARE_SPECS:
            with self.subTest(route=route):
                self.assertIn(route, table)
                _, _, read_col, write_col, result_col = table[route]
                for tool in read_tools:
                    self.assertIn(f'`{tool}`', read_col)
                for tool in write_tools:
                    self.assertIn(f'`{tool}`', write_col)
                lowered_row = f'{write_col} {result_col}'.lower()
                for phrase in phrases:
                    self.assertIn(phrase, lowered_row)
        lowered = body.lower()
        for invariant in (
            'credential-free',
            'never exposes `claim_token`',
            'silence',
            'work_scope_adjust',
            'file_scopes',
            'reviewer independence',
            'cannot review',
            'human_request_create',
            'agent_rule_changes',
        ):
            self.assertIn(invariant, lowered, f'handoffs.md missing invariant: {invariant}')

    def test_missing_capability_guidance_for_restricted_catalogs(self):
        standalone = self.install_standalone_copy()
        distances, _ = shortest_hop_map(standalone)
        self.assertEqual(distances.get('references/routing.md'), 1)
        self.assertEqual(distances.get('references/tool-sets.md'), 2)
        routing_text = (standalone / 'references/routing.md').read_text()
        tool_sets_text = (standalone / 'references/tool-sets.md').read_text()
        scenarios = {
            'read_only_cli': ('READ_ONLY_CLI_CHANNEL', 'service_info'),
            'role_grant_missing': ('Coordination/Review/Admin', 'no grant'),
            'owner_only_rules': ('Needs agent_rule_changes (else CODE)', 'human_request_create'),
            'stale_or_older_server': ('tool_catalog.current', 'task_context', 'task_list', 'triage_list',
                                      'session_inbox'),
        }
        for name, markers in scenarios.items():
            with self.subTest(scenario=name):
                for marker in markers:
                    self.assertIn(marker, routing_text, f'{name}: routing.md missing {marker}')
        self.assertIn('lacks a grant', tool_sets_text.replace('you lack a grant', 'lacks a grant'))
        self.assertIn('discovered tools only', (standalone / 'SKILL.md').read_text().lower())

    def test_reference_index_lists_match_and_negative_fixtures_fail(self):
        self.assertEqual(skill_references.REFERENCE_INDEXES, rust_reference_indexes())
        self.assertIn('routing.md', skill_references.REFERENCE_INDEXES)
        broken = self.root / 'broken-routing'
        (broken / 'references').mkdir(parents=True)
        (broken / 'SKILL.md').write_text(SKILL + '[Route](references/routing.md)\n')
        (broken / 'references/routing.md').write_text(
            '# Route\n[Missing](missing.md)\n' + ('a' * (skill_references.REFERENCE_MAX_BYTES + 1)) + '\n')
        (broken / 'references/orphan.md').write_text('# Orphan\n')
        errors = skill_references.package_errors(broken)
        for expected in ('does not link references/orphan.md', 'exceeds 4096 B budget',
                         'missing link target: missing.md'):
            self.assertTrue(any(expected in err for err in errors), (expected, errors))


if __name__ == '__main__':
    unittest.main()
