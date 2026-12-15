#!/usr/bin/env python3
"""Deterministic manifest, digest and server contract of a Checklist skill package (CL-330).

The digest is SHA-256 over `relative/path NUL sha256 LF` lines in sorted path order.
The Rust MCP shim (`checklist-cli-host` `skill_status/tree.rs`) computes the same value.
"""
from __future__ import annotations
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import sys

import skill_references

RECEIPT_NAME = '.checklist-skill-receipt.json'
IGNORED_FILES = frozenset({RECEIPT_NAME, '.DS_Store'})
DEFAULT_SERVER_VERSION = '0.1.0'
DEFAULT_MCP_PROTOCOL = '2026-07-28'
CONTRACT_SOURCES = (
    (
        'server_version',
        'server/Cargo.toml',
        r'^\[workspace\.package\]\s*(?:[^[]*?)^version\s*=\s*"([^"]+)"',
        DEFAULT_SERVER_VERSION,
    ),
    (
        'mcp_protocol',
        'server/crates/checklist-client-transport/src/mcp.rs',
        r'^pub const PROTOCOL:\s*&str\s*=\s*"([^"]+)";',
        DEFAULT_MCP_PROTOCOL,
    ),
)


def skill_name(skill_root: Path) -> str | None:
    """The `name` value of the SKILL.md front matter, or None."""
    try:
        text = (skill_root / 'SKILL.md').read_text(errors='replace')
    except OSError:
        return None
    front = re.match(r'^---\r?\n(.*?)\r?\n---\r?\n', text, re.S)
    if not front:
        return None
    match = re.search(r'^name:\s*["\']?([^"\'\s#]+)', front.group(1), re.M)
    return match.group(1) if match else None


def package_files(skill_root: Path) -> dict[str, str]:
    """Map each regular file (relative POSIX path) to its SHA-256; refuse links and odd files."""
    files: dict[str, str] = {}
    for directory, folders, names in os.walk(skill_root, followlinks=False):
        folders.sort()
        base = Path(directory)
        for name in folders:
            if (base / name).is_symlink():
                raise ValueError(f'symbolic link in skill folder: {base / name}')
        for name in sorted(names):
            path = base / name
            relative = path.relative_to(skill_root).as_posix()
            if relative in IGNORED_FILES or name == '.DS_Store':
                continue
            if not stat.S_ISREG(path.lstat().st_mode):
                raise ValueError(f'not a regular file in skill folder: {path}')
            files[relative] = hashlib.sha256(path.read_bytes()).hexdigest()
    return files


def manifest_digest(files: dict[str, str]) -> str:
    digest = hashlib.sha256()
    for relative in sorted(files):
        digest.update(relative.encode() + b'\0' + files[relative].encode() + b'\n')
    return digest.hexdigest()


def server_contract(repo_root: Path) -> dict[str, str]:
    """The server version and MCP protocol of the checkout at `repo_root` (not the live server)."""
    contract: dict[str, str] = {}
    for key, relative, pattern, default in CONTRACT_SOURCES:
        try:
            text = (repo_root / relative).read_text()
        except OSError:
            contract[key] = default
            continue
        match = re.search(pattern, text, re.M | re.S)
        contract[key] = match.group(1) if match else default
    return contract


def skill_version_label(digest: str, server_version: str) -> str:
    """`<server_version>+<first 12 digest hex>`; the Rust shim builds the same label."""
    return f'{server_version}+{digest[:12]}'


def linked_references(files: dict[str, str]) -> list[str]:
    return sorted(path for path in files if path.startswith('references/') and path.endswith('.md'))


def package_manifest(skill_root: Path, repo_root: Path) -> dict:
    """Digest, version, contract, files and validation errors of one skill package."""
    errors = skill_references.package_errors(skill_root)
    contract = server_contract(repo_root)
    files: dict[str, str] = {}
    if not skill_references.package_root_errors(skill_root):
        try:
            files = package_files(skill_root.resolve())
        except (OSError, ValueError) as error:
            errors = [*errors, str(error)]
    digest = manifest_digest(files) if files else None
    return {
        'skill': skill_name(skill_root) if files else None,
        'digest': digest,
        'skill_version': skill_version_label(digest, contract['server_version']) if digest else None,
        'server_contract': contract,
        'file_count': len(files),
        'linked_references': linked_references(files),
        'files': files,
        'valid': not errors,
        'errors': errors,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--repo', type=Path, default=Path(__file__).resolve().parents[1],
                        help='repository root that supplies the server contract')
    parser.add_argument('--package', type=Path, default=None,
                        help='skill package folder (default: <repo>/skills/checklist)')
    args = parser.parse_args(argv)
    repo = args.repo.resolve()
    package = (args.package or repo / 'skills/checklist').resolve()
    manifest = package_manifest(package, repo)
    print(json.dumps(manifest, sort_keys=True))
    return 0 if manifest['valid'] else 1


if __name__ == '__main__':
    sys.exit(main())
