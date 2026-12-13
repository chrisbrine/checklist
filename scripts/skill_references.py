"""Consistency checks for the shared Checklist skill: rule text, reference index and operation read table."""
from __future__ import annotations
from pathlib import Path
import re

REFERENCES = 'skills/checklist/references'
# CL-619 and CL-620: a reference index that SKILL.md links may link the parts of a split reference.
REFERENCE_INDEXES = ('driven-sessions.md', 'coordinate.md', 'orchestration.md')
OPERATION_READ_TABLE = f'{REFERENCES}/driven-helpers.md'


def backticked(text: str) -> set[str]:
    return set(re.findall(r'`([a-z_]+)`', text))


def rule_errors(root: Path, rule_text: dict[str, tuple[str, ...]]) -> list[str]:
    """Each named file keeps its required process rule text."""
    errors = []
    for rel, rules in rule_text.items():
        body = (root / rel).read_text()
        errors += [f'{rel}: missing process rule: {rule}' for rule in rules if rule not in body]
    return errors


def index_errors(root: Path) -> list[str]:
    """SKILL.md links every reference, directly or through a reference index that it links."""
    index = (root / 'skills/checklist/SKILL.md').read_text()
    linked = [name for name in REFERENCE_INDEXES if f'references/{name}' in index]
    for name in linked:
        parts = re.findall(r'\]\(([a-z0-9-]+\.md)', (root / REFERENCES / name).read_text())
        index += ' '.join(f'references/{part}' for part in parts)
    return [f'skills/checklist/SKILL.md: does not link references/{path.name}'
            for path in sorted((root / REFERENCES).glob('*.md')) if f'references/{path.name}' not in index]


def operation_table_errors(root: Path) -> list[str]:
    """The skill operation read table matches the contract's read and always-operation lists."""
    contract = (root / 'docs/mcp-contract.md').read_text()
    reads = re.search(r'Read operations run exactly as their synchronous reads.*?(?=\. A backup capture)', contract, re.S)
    always = re.search(r'The service always uses this route for .*?(?=\. `project_edit`)', contract, re.S)
    body = (root / OPERATION_READ_TABLE).read_text()
    section = re.search(r'^## Reads that run as operations\n(.*?)(?=^## |\Z)', body, re.M | re.S)
    if not (reads and always and section):
        return ['Cannot compare the skill operation read table with docs/mcp-contract.md']
    errors = []
    rows = re.findall(r'^\| `([a-z_]+)` \| (always|input) \|', section.group(1), re.M)
    if len(rows) != len({name for name, _ in rows}):
        errors.append(f'{OPERATION_READ_TABLE}: operation read table repeats a method')
    expected = {name: 'always' if name in backticked(always.group(0)) else 'input' for name in backticked(reads.group(0))}
    if dict(rows) != expected:
        difference = sorted(set(dict(rows).items()) ^ set(expected.items()))
        errors.append(f'{OPERATION_READ_TABLE}: operation read table differs from docs/mcp-contract.md: {difference}')
    return errors


def skill_reference_errors(root: Path, rule_text: dict[str, tuple[str, ...]]) -> list[str]:
    """Keep the shared skill rules, its reference index and its operation read table consistent."""
    return rule_errors(root, rule_text) + index_errors(root) + operation_table_errors(root)
