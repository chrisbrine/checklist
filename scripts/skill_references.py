#!/usr/bin/env python3
"""Consistency, link, example and standalone-package checks for the shared Checklist skill."""
from __future__ import annotations
import argparse
import hashlib
import json
from pathlib import Path
import re
import sys
from urllib.parse import unquote

from public_source_privacy import private_identifiers

REFERENCES = 'skills/checklist/references'
# CL-619, CL-620 and CL-467: a reference index that SKILL.md links may link the parts of a split reference.
REFERENCE_INDEXES = (
    'driven-sessions.md',
    'coordinate.md',
    'orchestration.md',
    'administration.md',
    'review.md',
    'recommended-practices.md',
)
OPERATION_READ_TABLE = f'{REFERENCES}/driven-helpers.md'
REPO_ENTRY_POINTS = ('README.md', 'AGENTS.md', 'docs/implementation-status.md')
PRIVATE_RECEIPT_PATH = re.compile(r'/evidence/[A-Za-z0-9_.-]+/\d{4}-\d{2}-\d{2}-[A-Za-z0-9_.-]+\.(?:md|log|json)')


def backticked(text: str) -> set[str]:
    return set(re.findall(r'`([a-z_]+)`', text))


def _heading_slug(title: str) -> str:
    cleaned = re.sub(r'[`*_~]', '', title).lower()
    return re.sub(r'\s', '-', re.sub(r'[^\w\-\s]', '', cleaned))


def markdown_anchors(path: Path) -> set[str]:
    counts: dict[str, int] = {}
    anchors: set[str] = set()
    for match in re.finditer(r'^#{1,6}\s+(.+?)\s*#*$', path.read_text(), re.M):
        base = _heading_slug(match.group(1))
        seen = counts.get(base, 0)
        counts[base] = seen + 1
        anchors.add(base if seen == 0 else f'{base}-{seen}')
    return anchors


def markdown_links(body: str) -> list[tuple[int, str]]:
    found: list[tuple[int, str]] = []
    for match in re.finditer(r'!?\[[^\]\n]*\]\((<[^>]+>|[^)\n]+)\)', body):
        raw = unquote(match.group(1).strip().strip('<>'))
        if re.match(r'^[A-Za-z][A-Za-z0-9+.-]*://', raw) or raw.startswith(('mailto:', 'app:')):
            continue
        found.append((body.count('\n', 0, match.start()) + 1, raw))
    return found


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


def example_errors(skill_root: Path) -> list[str]:
    """Check JSON code blocks and report_text expected_sha256 examples inside a skill package."""
    errors: list[str] = []
    root = skill_root.resolve()
    for path in sorted(root.rglob('*.md')):
        rel = path.relative_to(root).as_posix()
        body = path.read_text()
        for match in re.finditer(r'```json\n(.*?)\n```', body, re.S):
            line = body.count('\n', 0, match.start()) + 1
            try:
                value = json.loads(match.group(1))
            except json.JSONDecodeError as error:
                errors.append(f'{rel}:{line}: invalid JSON example: {error}')
                continue
            if isinstance(value, dict) and isinstance(value.get('source'), dict):
                source = value['source']
                if source.get('kind') == 'report_text' and isinstance(source.get('text'), str):
                    digest = hashlib.sha256(source['text'].encode('utf-8')).hexdigest()
                    if value.get('expected_sha256') != digest:
                        errors.append(f'{rel}:{line}: report_text expected_sha256 does not match text digest')
    return errors


def package_link_errors(skill_root: Path, *, ignore_files: set[str] | frozenset[str] = frozenset()) -> list[str]:
    """Validate that a skill package is self-contained with valid internal links and no private receipts."""
    errors: list[str] = []
    root = skill_root.resolve()
    for path in sorted(root.rglob('*.md')):
        rel = path.relative_to(root).as_posix()
        if rel in ignore_files:
            continue
        body = path.read_text()
        for label, match in private_identifiers(body):
            line = body.count('\n', 0, match.start()) + 1
            errors.append(f'{rel}:{line}: concrete private identifier ({label})')
        for match in PRIVATE_RECEIPT_PATH.finditer(body):
            line = body.count('\n', 0, match.start()) + 1
            errors.append(f'{rel}:{line}: concrete private receipt path')
        for line, raw in markdown_links(body):
            target, _, fragment = raw.partition('#')
            destination = (path.parent / target).resolve() if target else path
            if not destination.is_relative_to(root):
                errors.append(f'{rel}:{line}: link escapes standalone skill package: {raw}')
                continue
            if not destination.exists():
                errors.append(f'{rel}:{line}: missing link target: {raw}')
                continue
            if fragment and destination.suffix == '.md' and fragment not in markdown_anchors(destination):
                errors.append(f'{rel}:{line}: missing heading anchor: {raw}')
    return errors


def repo_link_errors(root: Path) -> list[str]:
    """Validate links and anchors across repository entry points and docs/agents rule files."""
    resolved = root.resolve()
    files = [resolved / rel for rel in REPO_ENTRY_POINTS] + sorted((resolved / 'docs/agents').glob('*.md'))
    errors: list[str] = []
    for path in files:
        rel = path.relative_to(resolved).as_posix()
        body = path.read_text()
        for label, match in private_identifiers(body):
            line = body.count('\n', 0, match.start()) + 1
            errors.append(f'{rel}:{line}: concrete private identifier ({label})')
        for line, raw in markdown_links(body):
            target, _, fragment = raw.partition('#')
            destination = (path.parent / target).resolve() if target else path
            if not destination.is_relative_to(resolved) or not destination.exists():
                errors.append(f'{rel}:{line}: missing repository link: {raw}')
                continue
            if fragment and destination.suffix == '.md' and fragment not in markdown_anchors(destination):
                errors.append(f'{rel}:{line}: missing repository heading anchor: {raw}')
    return errors


def skill_reference_errors(root: Path, rule_text: dict[str, tuple[str, ...]]) -> list[str]:
    """Keep the shared skill rules, its reference index and its operation read table consistent."""
    return rule_errors(root, rule_text) + index_errors(root) + operation_table_errors(root)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--repo', type=Path, default=Path(__file__).resolve().parents[1], help='repository root')
    parser.add_argument('--package', type=Path, default=None, help='standalone installed skill directory to validate')
    parser.add_argument('--ignore-file', action='append', default=[],
                        help='skill-relative path to exclude during standalone link validation')
    args = parser.parse_args(argv)
    ignore = set(args.ignore_file)
    errors: list[str] = []
    if args.package is not None:
        package = args.package.resolve()
        errors += package_link_errors(package, ignore_files=ignore)
        errors += example_errors(package)
    else:
        repo = args.repo.resolve()
        skill = repo / 'skills/checklist'
        errors += index_errors(repo)
        errors += operation_table_errors(repo)
        errors += repo_link_errors(repo)
        errors += package_link_errors(skill, ignore_files=ignore)
        errors += example_errors(skill)
    if errors:
        for item in errors:
            print(item, file=sys.stderr)
        return 1
    target = str(args.package.resolve()) if args.package is not None else str(args.repo.resolve())
    print(f'skill_references ok: {target}')
    return 0


if __name__ == '__main__':
    sys.exit(main())
