#!/usr/bin/env python3
"""Standalone package, link, budget, coverage, and schema checks for CL-730 context-reuse docs."""
from __future__ import annotations

import json
from pathlib import Path
import re
import sys
import unittest

REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO / 'scripts'))

import skill_references as sr

SKILL_ROOT = REPO / 'skills/checklist'
RULES_DOC = SKILL_ROOT / 'references/context-reuse.md'
EXAMPLES_DOC = SKILL_ROOT / 'references/context-reuse-examples.md'
WIRE_DEFS = REPO / 'server/crates/checklist-api-registry/src/registry/mcp/schema/wire_definitions.json'
COMPAT_DEFS = REPO / 'server/crates/checklist-api-registry/src/registry/mcp/schema/compatibility.rs'

READ_IGNORED_FIELDS = frozenset({'command_id', 'expected_revision'})


def load_published_read_schemas() -> dict[str, dict]:
    """Load read-only tool inputSchemas from the server's wire and compatibility definitions."""
    defs = {item['name']: item for item in json.loads(WIRE_DEFS.read_text())}
    compat_raw = COMPAT_DEFS.read_text()
    match = re.search(r'const DEFINITIONS: &str = r###"(.*)"###;', compat_raw, re.S)
    assert match, 'cannot locate compatibility DEFINITIONS JSON array'
    for item in json.loads(match.group(1)):
        defs[item['name']] = item
    published: dict[str, dict] = {}
    for name, item in defs.items():
        if not item.get('annotations', {}).get('readOnlyHint'):
            continue
        schema = json.loads(json.dumps(item['inputSchema']))
        props = schema.get('properties', {})
        for field in READ_IGNORED_FIELDS:
            if field == 'expected_revision' and name in {'policy_preview', 'review_prepare', 'work_resume'}:
                continue
            if field == 'command_id' and name == 'command_status':
                continue
            props.pop(field, None)
        schema['required'] = [
            key for key in schema.get('required', []) if key in props
        ]
        published[name] = schema
    return published


def extract_json_examples(path: Path) -> list[tuple[int, str, dict]]:
    """Return (line_no, tool_name, parsed_payload) for every fenced JSON example."""
    lines = path.read_text().splitlines()
    found: list[tuple[int, str, dict]] = []
    idx = 0
    while idx < len(lines):
        if lines[idx].strip() != '```json':
            idx += 1
            continue
        start = idx
        end = start + 1
        while end < len(lines) and lines[end].strip() != '```':
            end += 1
        prev_line = next((lines[k].strip() for k in range(start - 1, -1, -1) if lines[k].strip()), '')
        idents = re.findall(r'`([a-z][a-z0-9_]*)`', prev_line)
        assert idents, f'{path.name}:{start + 1}: missing tool name on preceding line'
        tool = idents[-1]
        payload = json.loads('\n'.join(lines[start + 1:end]))
        assert isinstance(payload, dict), f'{path.name}:{start + 1}: JSON example must be an object'
        found.append((start + 1, tool, payload))
        idx = end + 1
    return found


def check_value_type(schema: dict, value, label: str) -> None:
    """Validate primitive, enum, array, and nested object constraints."""
    expected = schema.get('type')
    if expected == 'string':
        assert isinstance(value, str), f'{label}: expected string'
        if 'enum' in schema:
            assert value in schema['enum'], f'{label}: {value!r} not in {schema["enum"]}'
    elif expected == 'boolean':
        assert isinstance(value, bool), f'{label}: expected boolean'
    elif expected == 'integer':
        assert isinstance(value, int) and not isinstance(value, bool), f'{label}: expected integer'
        if 'minimum' in schema:
            assert value >= schema['minimum'], f'{label}: below minimum {schema["minimum"]}'
        if 'maximum' in schema:
            assert value <= schema['maximum'], f'{label}: above maximum {schema["maximum"]}'
    elif expected == 'array':
        assert isinstance(value, list), f'{label}: expected array'
        if 'items' in schema:
            for i, elem in enumerate(value):
                check_value_type(schema['items'], elem, f'{label}[{i}]')
    elif expected == 'object':
        assert isinstance(value, dict), f'{label}: expected object'
        validate_object_schema(schema, value, label)


def validate_object_schema(schema: dict, payload: dict, label: str) -> None:
    """Validate required keys, additionalProperties=false, and field schemas."""
    props = schema.get('properties', {})
    for req in schema.get('required', []):
        assert req in payload, f'{label}: missing required field {req!r}'
    if schema.get('additionalProperties') is False:
        extra = sorted(set(payload) - set(props))
        assert not extra, f'{label}: undeclared properties {extra}'
    for key, val in payload.items():
        if key in props:
            check_value_type(props[key], val, f'{label}.{key}')


class ContextReuseSkillTests(unittest.TestCase):
    def test_budgets_links_privacy_and_json_syntax(self) -> None:
        for path in (RULES_DOC, EXAMPLES_DOC):
            self.assertTrue(path.is_file(), f'missing {path}')
            size = path.stat().st_size
            self.assertLessEqual(size, sr.REFERENCE_MAX_BYTES, f'{path.name}: {size} B > {sr.REFERENCE_MAX_BYTES} B')
            rel = path.relative_to(SKILL_ROOT).as_posix()
            self.assertEqual(sr._file_link_errors(path, SKILL_ROOT.resolve(), rel), [])
            self.assertEqual(sr._file_example_errors(path, SKILL_ROOT.resolve(), rel), [])
        self.assertIn('(context-reuse-examples.md)', RULES_DOC.read_text())
        self.assertIn('(context-reuse.md)', EXAMPLES_DOC.read_text())

    def test_examples_match_published_schemas(self) -> None:
        schemas = load_published_read_schemas()
        examples = extract_json_examples(EXAMPLES_DOC)
        self.assertGreaterEqual(len(examples), 10)
        for line_no, tool, payload in examples:
            self.assertIn(tool, schemas, f'line {line_no}: {tool!r} absent from read schemas')
            self.assertNotIn('command_id', payload, f'line {line_no}: read example must omit command_id')
            validate_object_schema(schemas[tool], payload, f'{EXAMPLES_DOC.name}:{line_no}({tool})')

    def test_examples_cover_all_six_techniques(self) -> None:
        by_tool: dict[str, list[dict]] = {}
        for _, tool, payload in extract_json_examples(EXAMPLES_DOC):
            by_tool.setdefault(tool, []).append(payload)
        checks = (
            ('named task_context read', by_tool.get('task_context', []), lambda p: 'task_id' in p and 'context_versions' not in p),
            ('scoped my_work without suggestions', by_tool.get('my_work', []), lambda p: p.get('include_suggestions') is False and 'project_id' in p),
            ('selected task_list fields', by_tool.get('task_list', []), lambda p: bool(p.get('fields'))),
            ('unarchived triage_list read', by_tool.get('triage_list', []), lambda p: p.get('include_archived') is False),
            ('warm task_context context_versions', by_tool.get('task_context', []), lambda p: isinstance(p.get('context_versions'), dict)),
            ('triage_overview changed_only delta', by_tool.get('triage_overview', []), lambda p: p.get('changed_only') is True and 'since_cursor' in p),
            ('changes_list triage cursor', by_tool.get('changes_list', []), lambda p: 'cursor' in p and 'triage_id' in p),
            ('changes_list task last_resume', by_tool.get('changes_list', []), lambda p: p.get('start_from') == 'last_resume' and 'cursor' in p),
        )
        for label, payloads, predicate in checks:
            self.assertTrue(any(predicate(p) for p in payloads), f'missing example: {label}')

    def test_rules_cover_safety_invalidation_visibility_and_fallbacks(self) -> None:
        text = RULES_DOC.read_text()
        required_phrases = (
            'Never reuse a version when the corresponding content is unavailable',
            'Cold starts',
            'Lost content after compaction',
            'Expired cursors',
            'Changed permissions',
            'Policy or tag changes',
            'Explicit history requests',
            'unresolved_directions',
            'pending_requests',
            'unresolved_findings',
            'relevant evidence',
            'Fallbacks for unavailable tools',
            'CURSOR_RESET',
            'ANCHOR_UNAVAILABLE',
        )
        for phrase in required_phrases:
            self.assertIn(phrase, text, f'context-reuse.md missing required guidance: {phrase!r}')


if __name__ == '__main__':
    unittest.main()
