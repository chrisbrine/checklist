#!/usr/bin/env python3
"""Consistency, link, example and standalone-package checks for the shared Checklist skill."""
from __future__ import annotations
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import sys
from urllib.parse import unquote

from public_source_privacy import private_identifiers

REFERENCES = 'skills/checklist/references'
# CL-619, CL-620, CL-467 and CL-635: a reference index that SKILL.md links may link the parts of a split reference.
REFERENCE_INDEXES = (
    'work.md',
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
SKILL_MAX_BYTES = 1_500
REFERENCE_MAX_BYTES = 4_096
IGNORED_MANIFEST_FILES = frozenset({'.checklist-skill-receipt.json', '.DS_Store'})
DEFAULT_SERVER_VERSION = '0.1.0'
DEFAULT_MCP_PROTOCOL = '2026-07-28'


def skill_name(skill_root: Path) -> str | None:
    try:
        front = re.match(r'^---\r?\n(.*?)\r?\n---\r?\n', (skill_root / 'SKILL.md').read_text(errors='replace'), re.S)
    except OSError:
        return None
    m = re.search(r'^name:\s*["\']?([^"\'\s#]+)', front.group(1), re.M) if front else None
    return m.group(1) if m else None


def package_files(skill_root: Path) -> dict[str, str]:
    files: dict[str, str] = {}
    for directory, folders, names in os.walk(skill_root, followlinks=False):
        folders.sort(); base = Path(directory)
        for name in folders:
            if (base / name).is_symlink(): raise ValueError(f'symbolic link in skill folder: {base / name}')
        for name in sorted(names):
            path = base / name; rel = path.relative_to(skill_root).as_posix()
            if rel in IGNORED_MANIFEST_FILES or name == '.DS_Store': continue
            if not stat.S_ISREG(path.lstat().st_mode): raise ValueError(f'not a regular file in skill folder: {path}')
            files[rel] = hashlib.sha256(path.read_bytes()).hexdigest()
    return files


def manifest_digest(files: dict[str, str]) -> str:
    digest = hashlib.sha256()
    for rel in sorted(files):
        digest.update(rel.encode() + b'\0' + files[rel].encode() + b'\n')
    return digest.hexdigest()


def server_contract(repo_root: Path | None = None) -> dict[str, str]:
    root = (repo_root or Path(__file__).resolve().parents[1]).resolve()
    specs = (('server_version', 'server/Cargo.toml', r'^\[workspace\.package\]\s*(?:[^[]*?)^version\s*=\s*"([^"]+)"', DEFAULT_SERVER_VERSION),
             ('mcp_protocol', 'server/crates/checklist-client-transport/src/mcp.rs', r'^pub const PROTOCOL:\s*&str\s*=\s*"([^"]+)";', DEFAULT_MCP_PROTOCOL))
    out: dict[str, str] = {}
    for key, rel, pat, default in specs:
        try:
            match = re.search(pat, (root / rel).read_text(), re.M | re.S)
            out[key] = match.group(1) if match else default
        except OSError:
            out[key] = default
    return out


def skill_version_label(digest: str, *, server_version: str = DEFAULT_SERVER_VERSION, source_build: dict | None = None) -> str:
    base = source_build.get('version') if isinstance(source_build, dict) else None
    return f'{base if isinstance(base, str) and base else server_version}+{digest[:12]}'


def package_manifest(skill_root: Path, *, repo_root: Path | None = None, ignore_files: set[str] | frozenset[str] = frozenset()) -> dict:
    errors, contract, files = package_errors(skill_root, ignore_files=ignore_files), server_contract(repo_root), {}
    if not package_root_errors(skill_root):
        try:
            files = package_files(skill_root.resolve())
        except (OSError, ValueError) as error:
            errors = [*errors, str(error)]
    digest = manifest_digest(files) if files else None
    ver = skill_version_label(digest, server_version=contract['server_version']) if digest else None
    refs = sorted(r for r in files if r.startswith('references/') and r.endswith('.md'))
    return {'skill': skill_name(skill_root) if files else None, 'digest': digest, 'skill_version': ver,
            'server_contract': contract, 'file_count': len(files), 'linked_references': refs,
            'files': files, 'valid': not errors, 'errors': errors}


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


def package_root_errors(skill_root: Path) -> list[str]:
    """Fail closed when a skill package path does not exist, is not a directory, or lacks SKILL.md."""
    root = skill_root.resolve()
    if not root.exists():
        return [f'{root}: skill package directory does not exist']
    if not root.is_dir():
        return [f'{root}: skill package path is not a directory']
    if not (root / 'SKILL.md').is_file():
        return [f'{root}: missing SKILL.md']
    return []


def package_index_errors(skill_root: Path, *, skill_label: str = 'SKILL.md') -> list[str]:
    """SKILL.md links every reference in references/, directly or through a linked reference index."""
    root_errors = package_root_errors(skill_root)
    if root_errors:
        return root_errors
    root = skill_root.resolve()
    references = root / 'references'
    if not references.is_dir():
        return []
    index = (root / 'SKILL.md').read_text()
    linked = [name for name in REFERENCE_INDEXES if f'references/{name}' in index]
    for name in linked:
        part_index = references / name
        if part_index.is_file():
            parts = re.findall(r'\]\(([a-z0-9-]+\.md)', part_index.read_text())
            index += ' '.join(f'references/{part}' for part in parts)
    return [f'{skill_label}: does not link {path.relative_to(root).as_posix()}'
            for path in sorted(references.rglob('*.md')) if path.relative_to(root).as_posix() not in index]


def package_budget_errors(skill_root: Path) -> list[str]:
    """Ensure SKILL.md and reference files stay within standalone size budgets."""
    root_errors = package_root_errors(skill_root)
    if root_errors:
        return root_errors
    root = skill_root.resolve()
    errors: list[str] = []
    skill_size = (root / 'SKILL.md').stat().st_size
    if skill_size > SKILL_MAX_BYTES:
        errors.append(f'SKILL.md: exceeds {SKILL_MAX_BYTES} B budget ({skill_size} B)')
    references = root / 'references'
    if references.is_dir():
        for path in sorted(references.rglob('*.md')):
            size = path.stat().st_size
            if size > REFERENCE_MAX_BYTES:
                rel = path.relative_to(root).as_posix()
                errors.append(f'{rel}: exceeds {REFERENCE_MAX_BYTES} B budget ({size} B)')
    return errors


def index_errors(root: Path) -> list[str]:
    """SKILL.md links every reference, directly or through a reference index that it links."""
    return package_index_errors(root / 'skills/checklist', skill_label='skills/checklist/SKILL.md')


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


def _check_package_files(
    skill_root: Path,
    checker,
    *,
    ignore_files: set[str] | frozenset[str] = frozenset(),
) -> list[str]:
    root_errors = package_root_errors(skill_root)
    if root_errors:
        return root_errors
    root = skill_root.resolve()
    errors: list[str] = []
    for path in sorted(root.rglob('*.md')):
        rel = path.relative_to(root).as_posix()
        if rel not in ignore_files:
            errors += checker(path, root, rel)
    return errors


def _file_example_errors(path: Path, _root: Path, rel: str) -> list[str]:
    errors: list[str] = []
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


def example_errors(skill_root: Path) -> list[str]:
    """Check JSON code blocks and report_text expected_sha256 examples inside a skill package."""
    return _check_package_files(skill_root, _file_example_errors)


def _file_link_errors(path: Path, root: Path, rel: str) -> list[str]:
    errors: list[str] = []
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
        elif not destination.exists():
            errors.append(f'{rel}:{line}: missing link target: {raw}')
        elif fragment and destination.suffix == '.md' and fragment not in markdown_anchors(destination):
            errors.append(f'{rel}:{line}: missing heading anchor: {raw}')
    return errors


def package_link_errors(skill_root: Path, *, ignore_files: set[str] | frozenset[str] = frozenset()) -> list[str]:
    """Validate that a skill package is self-contained with valid internal links and no private receipts."""
    return _check_package_files(skill_root, _file_link_errors, ignore_files=ignore_files)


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


def package_errors(skill_root: Path, *, ignore_files: set[str] | frozenset[str] = frozenset()) -> list[str]:
    """Validate a standalone skill package root, reference index, size budgets, internal links and examples."""
    root_errors = package_root_errors(skill_root)
    if root_errors:
        return root_errors
    return (
        package_index_errors(skill_root)
        + package_budget_errors(skill_root)
        + package_link_errors(skill_root, ignore_files=ignore_files)
        + example_errors(skill_root)
    )


def skill_reference_errors(root: Path, rule_text: dict[str, tuple[str, ...]]) -> list[str]:
    """Keep the shared skill rules, its reference index and its operation read table consistent."""
    return rule_errors(root, rule_text) + index_errors(root) + operation_table_errors(root)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--repo', type=Path, default=Path(__file__).resolve().parents[1], help='repository root')
    parser.add_argument('--package', type=Path, default=None, help='standalone installed skill directory to validate')
    parser.add_argument('--ignore-file', action='append', default=[],
                        help='skill-relative path to exclude during standalone link validation')
    parser.add_argument('--manifest', action='store_true', help='print JSON skill manifest')
    args = parser.parse_args(argv)
    ignore = set(args.ignore_file)
    if args.manifest:
        m = package_manifest((args.package or (args.repo / 'skills/checklist')).resolve(), repo_root=args.repo, ignore_files=ignore)
        print(json.dumps(m, sort_keys=True)); return 0 if m['valid'] else 1
    errors: list[str] = []
    if args.package is not None:
        package = args.package.resolve()
        errors += package_errors(package, ignore_files=ignore)
    else:
        repo = args.repo.resolve()
        skill = repo / 'skills/checklist'
        errors += operation_table_errors(repo)
        errors += repo_link_errors(repo)
        root_errors = package_root_errors(skill)
        if root_errors:
            errors += root_errors
        else:
            errors += index_errors(repo)
            errors += package_budget_errors(skill)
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
