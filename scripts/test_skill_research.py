"""Installed read-only research workflow and scenario checks (CL-728).

Fixture folders only: see `skill_install_fixture.py`.
"""
import copy
import hashlib
import json
from pathlib import Path
import re
import shutil
import sys
import unittest
from unittest import mock

_SCRIPTS_DIR = str(Path(__file__).resolve().parent)
if _SCRIPTS_DIR not in sys.path:
    sys.path.insert(0, _SCRIPTS_DIR)

from skill_install_fixture import REPO, SkillInstallFixture

import public_source_privacy
import skill_references

RESEARCH_FILES = ('references/research.md', 'references/research-example.md')
REGISTRY_DIR = REPO / 'server/crates/checklist-api-registry/src/registry/mcp'
WIRE_PATH = REGISTRY_DIR / 'schema/wire_definitions.json'
COMPAT_PATH = REGISTRY_DIR / 'schema/compatibility.rs'
FAMILIES_DIR = REGISTRY_DIR / 'families'
OFFLINE_PATH = REPO / 'server/crates/checklist-difftest/tests/pass36_skill_catalog/catalog_offline.rs'
COMMAND_PREFIXES = (
    'task_', 'work_', 'review_', 'batch_', 'triage_', 'epic_', 'project_', 'policy_',
    'message_', 'session_', 'attachment_', 'backup_', 'cleanup_', 'human_request_',
    'media_', 'storage_', 'operation_', 'command_', 'finding_', 'direction_', 'group_',
    'history_', 'changes_', 'relation_', 'import_', 'release_set_', 'wait_notice_',
    'codex_', 'agent_', 'service_', 'my_', 'diagnostics_', 'taxonomy_',
)
NON_TOOL_IDENTIFIERS = frozenset({
    'task_id', 'project_id', 'triage_id', 'batch_id', 'session_id', 'command_id',
    'operation_id', 'direction_cursor', 'policy_revision', 'review_request_id',
    'review_assessment', 'project_instruction_refs', 'project_requirements',
    'triage_membership', 'triage_revision', 'human_request_id', 'agent_rule_changes',
    'project_setup_required', 'attachment_unavailable', 'finding_refs_missing',
    'source_targets_limit', 'source_relevance', 'ticket_revision', 'epic_id', 'history_cursor',
})
FORBIDDEN_WRITES = ('task_create', 'work_claim', 'message_ack', 'message_send', 'codex_thread_start')
REQUIRED_STEP_TOOLS = (
    'service_info', 'project_resolve', 'project_list', 'task_list', 'triage_list',
    'epic_list', 'relation_list', 'task_context', 'history_list', 'changes_list', 'attachment_list',
)


def _looks_like_command(ident: str) -> bool:
    return any(ident.startswith(p) for p in COMMAND_PREFIXES) and ident not in NON_TOOL_IDENTIFIERS


def _backtick_spans(line: str) -> list[str]:
    return line.split('`')[1::2]


def _backtick_idents(line: str) -> list[str]:
    return [span for span in _backtick_spans(line) if re.fullmatch(r'[a-z][a-z0-9_]*', span)]


def _parse_family_read_tools() -> set[str]:
    found: set[str] = set()
    for path in sorted(FAMILIES_DIR.glob('*.rs')):
        text = path.read_text()
        found.update(re.findall(r'Tool::read\(\s*"([a-z0-9_]+)"', text))
        for block in re.findall(r'let (?:pickup_reads|rows|reads) = "\\\n(.*?)";', text, re.S):
            found.update(line.split('|', 1)[0].strip() for line in block.splitlines() if line.strip())
    return found


def load_authoritative_catalog() -> dict[str, dict]:
    """Load tool read-only flags and schemas from the repo MCP registry sources."""
    compat_match = re.search(r'const DEFINITIONS: &str = r###"(.*?)"###;', COMPAT_PATH.read_text(), re.S)
    assert compat_match, 'missing compatibility DEFINITIONS JSON array'
    entries = [*json.loads(WIRE_PATH.read_text()), *json.loads(compat_match.group(1))]
    read_names = _parse_family_read_tools()
    catalog: dict[str, dict] = {}
    for entry in entries:
        name = entry['name']
        props = set(entry.get('inputSchema', {}).get('properties', {}))
        ro = bool(entry.get('annotations', {}).get('readOnlyHint')) and name in read_names
        catalog[name] = {'read_only': ro, 'properties': props - {'command_id', 'expected_revision'} if ro else props}
    return catalog


def load_offline_catalog() -> dict[str, tuple[bool, set[str]]]:
    """Parse OFFLINE_CORE_TOOLS from pass36_skill_catalog/catalog_offline.rs."""
    match = re.search(r'const OFFLINE_CORE_TOOLS:.*?=\s*&\[(.*?)\];', OFFLINE_PATH.read_text(), re.S)
    assert match, 'missing OFFLINE_CORE_TOOLS'
    pattern = r'\(\s*"([a-z0-9_]+)",\s*(true|false),\s*"([^"]*)"\s*,?\s*\)'
    return {n: (ro == 'true', {p for p in props.split(',') if p}) for n, ro, props in re.findall(pattern, match.group(1))}


def extract_json_blocks(body: str) -> list[tuple[int, str, str]]:
    """Return (line_no, preceding_line, json_text) for each fenced json block."""
    lines, blocks, idx = body.splitlines(), [], 0
    while idx < len(lines):
        if lines[idx].strip() != '```json':
            idx += 1
            continue
        prev = next((lines[j].strip() for j in range(idx - 1, -1, -1) if lines[j].strip()), '')
        end = next((j for j in range(idx + 1, len(lines)) if lines[j].strip() == '```'), len(lines))
        blocks.append((idx + 1, prev, '\n'.join(lines[idx + 1:end])))
        idx = end + 1
    return blocks


def snapshot_tree(root: Path) -> dict[str, str]:
    return {
        p.relative_to(root).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest()
        for p in sorted(root.rglob('*')) if p.is_file()
    }


def _collect_research_closure() -> list[str]:
    refs_dir = REPO / 'skills/checklist/references'
    seen, queue = set(), ['research.md', 'research-example.md']
    while queue:
        name = queue.pop(0)
        if name in seen:
            continue
        seen.add(name)
        for _, raw in skill_references.markdown_links((refs_dir / name).read_text()):
            target = raw.partition('#')[0]
            if target.endswith('.md') and '/' not in target and target not in seen:
                queue.append(target)
    return sorted(seen)


def build_synthetic_workspace(root: Path) -> Path:
    """Create a synthetic checkout with one live cost and one superseded query."""
    ws = root / 'demo-workspace'
    (ws / 'src/queries').mkdir(parents=True)
    (ws / 'evidence').mkdir()
    lines = [f'-- header {i}' for i in range(1, 14)] + [
        '-- EX-19: indexed lateral lookup replaced full-table tag join (lines 14-26)',
        'SELECT t.id, t.key, tags.names FROM tickets t',
        'LEFT JOIN LATERAL (SELECT array_agg(tag.name) AS names FROM ticket_tags tt',
        '  JOIN tags tag ON tag.id = tt.tag_id WHERE tt.ticket_id = t.id) tags ON true',
        'WHERE t.project_id = $1 ORDER BY t.updated_at DESC LIMIT $2;',
    ] + [f'-- pad {i}' for i in range(19, 42)] + [
        '-- fetch_ticket_page: correlated comment count (lines 42-58)',
        'SELECT t.id, t.key, (SELECT COUNT(*) FROM ticket_comments c WHERE c.ticket_id = t.id) AS comment_count',
        'FROM tickets t WHERE t.project_id = $1 ORDER BY t.updated_at DESC LIMIT $2;',
    ] + [f'-- tail {i}' for i in range(45, 59)]
    (ws / 'src/queries/ticket_list.sql').write_text('\n'.join(lines) + '\n')
    (ws / 'evidence/list-latency.md').write_text('# Note\n\nEarlier profile saw a full-table scan on ticket_tags.\n')
    return ws


class ReadOnlyScenarioStub:
    """Isolated synthetic Checklist MCP stub enforcing strict read-only execution."""

    def __init__(self, catalog: dict[str, dict], *, resolve_state: str = 'registered'):
        self.catalog = catalog
        self.resolve_state = resolve_state
        self.calls: list[tuple[str, dict]] = []
        self.discovered = frozenset((*REQUIRED_STEP_TOOLS, 'diagnostics_summary'))
        self.state = {
            'projects': [
                {'id': 'demo-proj', 'name': 'Demo', 'key_prefix': 'EX', 'archived': False},
                {'id': 'legacy-proj', 'name': 'Legacy', 'key_prefix': 'OLD', 'archived': True},
            ],
            'tasks': [
                {'id': 'ex-41', 'key': 'EX-41', 'title': 'Index ticket comments by task_id',
                 'status_name': 'Queued', 'archived': False, 'epic_id': 'ex-e2', 'triage_id': 'ex-t4'},
                {'id': 'ex-19', 'key': 'EX-19', 'title': 'Avoid full-table tag join on ticket list',
                 'status_name': 'Done', 'archived': True, 'epic_id': 'ex-e2', 'triage_id': 'ex-t1'},
            ],
            'triages': [
                {'id': 'ex-t4', 'key': 'EX-T4', 'name': 'Pass 4 · List speed', 'archived': False},
                {'id': 'ex-t1', 'key': 'EX-T1', 'name': 'Pass 1 · Tag queries', 'archived': True},
            ],
            'epics': [{'id': 'ex-e2', 'key': 'EX-E2', 'name': 'Query layer'}],
            'deliveries_acked': [], 'claims': [], 'notes': [], 'dispatches': [],
        }

    def state_digest(self) -> str:
        return hashlib.sha256(json.dumps(self.state, sort_keys=True).encode('utf-8')).hexdigest()

    def call(self, tool: str, args: dict) -> dict:
        self.calls.append((tool, copy.deepcopy(args)))
        spec = self.catalog.get(tool)
        if spec is None or not spec['read_only']:
            raise PermissionError(f'READ_ONLY_VIOLATION: {tool}')
        if tool not in self.discovered:
            return {'error': {'code': 'TOOL_UNAVAILABLE', 'tool': tool}}
        if tool == 'project_resolve' and 'workspace_path' in args:
            return {'error': {'code': 'INVALID_INPUT', 'field': 'workspace_path'}}
        return self._dispatch(tool, args)

    def _filter_archived(self, key: str, include_archived: bool) -> list[dict]:
        return copy.deepcopy([r for r in self.state[key] if include_archived or not r['archived']])

    def _task_list(self, args: dict) -> dict:
        archived = bool(args.get('archived'))
        rows = copy.deepcopy([t for t in self.state['tasks'] if t['archived'] == archived])
        return {'tasks': rows, 'has_more': archived, 'next_cursor': 'archived-page-2' if archived else None}

    def _task_context(self, args: dict) -> dict:
        row = next(t for t in self.state['tasks'] if args['task_id'] in (t['key'], t['id']))
        return {'task': copy.deepcopy(row), 'has_more_records': False}

    def _history_list(self, args: dict) -> dict:
        events = [{'summary': 'Replaced ticket_tags scan with lateral lookup'}] if args.get('task_id') == 'EX-19' else []
        return {'events': events, 'has_more': False}

    def _dispatch(self, tool: str, args: dict) -> dict:
        handlers = {
            'service_info': lambda _: {'tool_catalog': {'current': True}, 'tools': sorted(self.discovered)},
            'project_resolve': self._project_resolve,
            'project_list': lambda a: {'projects': self._filter_archived('projects', bool(a.get('include_archived')))},
            'task_list': self._task_list,
            'triage_list': lambda a: {'triages': self._filter_archived('triages', bool(a.get('include_archived')))},
            'epic_list': lambda _: {'epics': copy.deepcopy(self.state['epics'])},
            'relation_list': lambda _: {'relations': []},
            'task_context': self._task_context,
            'history_list': self._history_list,
            'changes_list': lambda _: {'events': [], 'has_more': False, 'acknowledged': False},
            'attachment_list': lambda a: {'attachments': [{'id': 'att-1', 'task_id': a['task_id'], 'sha256': '0' * 64}]},
            'diagnostics_summary': lambda _: {'error': {'code': 'FORBIDDEN'}},
        }
        return handlers[tool](args)

    def _project_resolve(self, _args: dict) -> dict:
        if self.resolve_state == 'registered':
            return {'state': 'registered', 'project_id': 'demo-proj', 'candidates': []}
        if self.resolve_state == 'ambiguous':
            return {'state': 'ambiguous', 'project_id': None,
                    'candidates': [{'id': 'demo-proj', 'name': 'Demo'}, {'id': 'other', 'name': 'Other'}]}
        return {'state': 'unregistered', 'project_id': None, 'candidates': []}


def _collect_research_reads(stub: ReadOnlyScenarioStub) -> dict:
    discovered = set(stub.call('service_info', {})['tools'])
    project_id = stub.call('project_resolve', {}).get('project_id')
    if not project_id:
        project_id = stub.call('project_list', {'include_archived': True})['projects'][0]['id']
    open_tasks = stub.call('task_list', {'project_id': project_id, 'archived': False, 'limit': 50})
    arch_tasks = stub.call('task_list', {'project_id': project_id, 'archived': True, 'limit': 50})
    triages = stub.call('triage_list', {'project_id': project_id, 'include_archived': True})
    stub.call('epic_list', {'project_id': project_id})
    stub.call('relation_list', {'project_id': project_id})
    ex41 = stub.call('task_context', {'project_id': project_id, 'task_id': 'EX-41', 'detail_level': 'summary'})
    ex19_hist = stub.call('history_list', {'project_id': project_id, 'task_id': 'EX-19'})
    stub.call('changes_list', {'project_id': project_id, 'scope': 'task', 'task_id': 'EX-41'})
    att = stub.call('attachment_list', {'project_id': project_id, 'task_id': 'EX-19'})
    diag = stub.call('diagnostics_summary', {'project_id': project_id})
    return {'discovered': discovered, 'open': open_tasks, 'archived': arch_tasks, 'triages': triages,
            'ex41': ex41['task'], 'ex19_hist': ex19_hist, 'att': att, 'diag': diag}


def run_guided_research(installed_skill: Path, stub: ReadOnlyScenarioStub, workspace: Path) -> dict:
    """Execute the installed research guide against the isolated read-only stub."""
    guide = (installed_skill / 'references/research.md').read_text()
    example = (installed_skill / 'references/research-example.md').read_text()
    for tool in REQUIRED_STEP_TOOLS:
        assert tool in guide and tool in example, f'{tool} missing from installed guide'
    data = _collect_research_reads(stub)
    sql_text = (workspace / 'src/queries/ticket_list.sql').read_text()
    old_note = (workspace / 'evidence/list-latency.md').read_text()
    assert 'SELECT COUNT(*) FROM ticket_comments' in sql_text and 'LEFT JOIN LATERAL' in sql_text
    assert 'full-table scan on ticket_tags' in old_note
    t4 = next(g for g in data['triages']['triages'] if g['key'] == 'EX-T4')
    ex41, ex19 = data['ex41'], data['archived']['tasks'][0]
    gaps = [
        'archived task_list truncated after page 1 (has_more=true, next_cursor unfollowed)'
        if data['archived']['has_more'] else '',
        'task_find_related absent from discovery' if 'task_find_related' not in data['discovered'] else '',
        'diagnostics_summary refused with FORBIDDEN' if data['diag'].get('error', {}).get('code') == 'FORBIDDEN' else '',
        f'attachment bytes unread (attachment_list metadata only: {len(data["att"]["attachments"])})',
        'host DB stats not queried (not requested)',
    ]
    return {
        'Observed behavior': (f'src/queries/ticket_list.sql:42-58 correlated comment subquery; '
                              f'tracked by {ex41["key"]} "{ex41["title"]}" in {t4["key"]} "{t4["name"]}".'),
        'Historical data': (f'Older note cited ticket_tags scan, but archived {ex19["key"]} "{ex19["title"]}" '
                            f'({data["ex19_hist"]["events"][0]["summary"]}) and '
                            f'src/queries/ticket_list.sql:14-26 show it is superseded.'),
        'Assumptions': 'Comment rows grow with board age; no live load test or runtime probe was run.',
        'Proposed changes': (f'No action taken. Prioritize {ex41["key"]} "{ex41["title"]}" instead of a duplicate; '
                             f'benchmark on a disposable fixture only if asked separately.'),
        'Coverage & gaps': '; '.join(g for g in gaps if g),
    }


class SkillResearchTests(SkillInstallFixture):
    def stage_skill_with_research_links(self, *, direct_example_link: bool) -> Path:
        staged = self.root / ('staged-direct' if direct_example_link else 'staged-indexed')
        (staged / 'references').mkdir(parents=True, exist_ok=True)
        refs_src = REPO / 'skills/checklist/references'
        for name in _collect_research_closure():
            shutil.copy2(refs_src / name, staged / 'references' / name)
        links = [
            '[Research](references/research.md)', '[Reports](references/reports.md)',
            '[Diagnose](references/diagnose.md)', '[Practices](references/recommended-practices.md)',
            '[Tool sets](references/tool-sets.md)',
        ]
        if direct_example_link:
            links.append('[Example](references/research-example.md)')
        (staged / 'SKILL.md').write_text(
            '---\nname: checklist\ndescription: Isolated research workflow package.\n---\n\n'
            '# Checklist\n\n' + ', '.join(links) + '\n')
        return staged

    def test_research_references_meet_budgets_links_privacy_and_examples(self):
        (self.home / '.gemini/config/skills').mkdir(parents=True)
        staged = self.stage_skill_with_research_links(
            direct_example_link='research.md' not in skill_references.REFERENCE_INDEXES)
        result, rows = self.run_script('--apply', source=staged)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual({rows[h]['action'] for h in ('claude', 'codex', 'gemini')}, {'installed'})
        status_res, status = self.run_status('--fail-on-drift', source=staged)
        self.assertEqual((status_res.returncode, status['all_available_current']), (0, True))
        for target in (staged, self.claude, self.codex, self.gemini):
            for check in (skill_references.package_budget_errors, skill_references.package_link_errors,
                          skill_references.example_errors, skill_references.package_errors):
                self.assertEqual(check(target), [])
            for rel in RESEARCH_FILES:
                path = target / rel
                self.assertLessEqual(path.stat().st_size, skill_references.REFERENCE_MAX_BYTES)
                body = path.read_text()
                self.assertEqual(list(public_source_privacy.private_identifiers(body)), [])
                self.assertEqual(list(skill_references.PRIVATE_RECEIPT_PATH.finditer(body)), [])

    def test_research_md_reaches_example_when_registered_in_reference_indexes(self):
        staged = self.stage_skill_with_research_links(direct_example_link=False)
        indexes = (*skill_references.REFERENCE_INDEXES, 'research.md')
        with mock.patch.object(skill_references, 'REFERENCE_INDEXES', indexes):
            self.assertEqual(skill_references.package_errors(staged), [])

    def test_every_named_tool_is_read_only_and_examples_match_live_and_offline_catalogs(self):
        live, offline = load_authoritative_catalog(), load_offline_catalog()
        for rel in RESEARCH_FILES:
            body = (REPO / 'skills/checklist' / rel).read_text()
            for line_no, line in enumerate(body.splitlines(), 1):
                for ident in _backtick_idents(line):
                    if _looks_like_command(ident):
                        self.assertIn(ident, live, f'{rel}:{line_no} unknown `{ident}`')
                        self.assertTrue(live[ident]['read_only'], f'{rel}:{line_no} non-read-only `{ident}`')
                for span in _backtick_spans(line):
                    m = re.fullmatch(r'([a-z][a-z0-9_]*)\((\{.*\})\)', span)
                    if m:
                        self._assert_valid_example(rel, line_no, m.group(1), json.loads(m.group(2)), live, offline)
            for line_no, prev, raw in extract_json_blocks(body):
                prev_tools = [t for t in _backtick_idents(prev) if _looks_like_command(t)]
                self.assertEqual(len(prev_tools), 1, f'{rel}:{line_no} expected 1 tool on preceding line: {prev}')
                self._assert_valid_example(rel, line_no, prev_tools[0], json.loads(raw), live, offline)

    def _assert_valid_example(self, rel, line_no, tool, args, live, offline):
        self.assertTrue(tool in live and live[tool]['read_only'], f'{rel}:{line_no} live `{tool}`')
        self.assertTrue(tool in offline and offline[tool][0], f'{rel}:{line_no} offline `{tool}`')
        self.assertNotIn('command_id', args, f'{rel}:{line_no} read example must omit command_id')
        for key in args:
            self.assertIn(key, live[tool]['properties'], f'{rel}:{line_no} `{key}` not in live `{tool}`')
            self.assertIn(key, offline[tool][1], f'{rel}:{line_no} `{key}` not in offline `{tool}`')

    def test_installed_guide_covers_required_workflow_distinctions_and_prohibitions(self):
        staged = self.stage_skill_with_research_links(
            direct_example_link='research.md' not in skill_references.REFERENCE_INDEXES)
        self.assertEqual(self.run_script('--apply', source=staged)[0].returncode, 0)
        lowered = '\n'.join((self.claude / rel).read_text() for rel in RESEARCH_FILES).lower()
        for phrase in (
            *REQUIRED_STEP_TOOLS, 'archived: true', 'include_archived: true', 'key "title"',
            'path/to/file.ext:line', 'observed behavior', 'historical data', 'assumptions',
            'proposed changes', 'coverage & gaps', 'superseded', 'has_more: true', 'forbidden',
            'ticket write', 'claim', 'acknowledgment', 'note', 'dispatch', 'build', 'deployment',
            'live load test',
        ):
            self.assertIn(phrase, lowered, f'installed guide missing {phrase!r}')

    def test_isolated_read_only_scenario_leaves_board_and_workspace_untouched(self):
        live = load_authoritative_catalog()
        staged = self.stage_skill_with_research_links(
            direct_example_link='research.md' not in skill_references.REFERENCE_INDEXES)
        self.assertEqual(self.run_script('--apply', source=staged)[0].returncode, 0)
        workspace = build_synthetic_workspace(self.root)
        before_ws, stub = snapshot_tree(workspace), ReadOnlyScenarioStub(live)
        before_board = stub.state_digest()
        report = run_guided_research(self.claude, stub, workspace)

        self.assertEqual(stub.state_digest(), before_board)
        self.assertEqual(snapshot_tree(workspace), before_ws)
        self.assertTrue(stub.calls and all(live[t]['read_only'] for t, _ in stub.calls))
        for key in ('claims', 'notes', 'deliveries_acked', 'dispatches'):
            self.assertEqual(stub.state[key], [])
        self.assertIn('EX-41 "Index ticket comments by task_id"', report['Observed behavior'])
        self.assertIn('src/queries/ticket_list.sql:42-58', report['Observed behavior'])
        self.assertIn('EX-19 "Avoid full-table tag join on ticket list"', report['Historical data'])
        self.assertIn('src/queries/ticket_list.sql:14-26', report['Historical data'])
        self.assertIn('superseded', report['Historical data'])
        self.assertIn('No action taken', report['Proposed changes'])
        for gap in ('has_more=true', 'task_find_related absent', 'FORBIDDEN'):
            self.assertIn(gap, report['Coverage & gaps'])
        for state in ('ambiguous', 'unregistered'):
            fb = ReadOnlyScenarioStub(live, resolve_state=state)
            self.assertEqual(fb.call('project_resolve', {'workspace_path': '/x'})['error']['code'], 'INVALID_INPUT')
            run_guided_research(self.codex, fb, workspace)
            self.assertIn('project_list', [t for t, _ in fb.calls])
        for forbidden in FORBIDDEN_WRITES:
            with self.assertRaises(PermissionError):
                stub.call(forbidden, {'project_id': 'demo-proj'})


if __name__ == '__main__':
    unittest.main()
