"""Paths, errors, file hashes and receipt reading shared by the skill installer modules."""
import json
from pathlib import Path

import skill_manifest

from . import REPO_ROOT

INSTALLER = REPO_ROOT / 'script/install_skill.py'
REPO_SOURCE = REPO_ROOT / 'skills/checklist'
APP_SOURCE = Path('/Applications/Checklist.app/Contents/Resources/skills/checklist')
RECEIPT = skill_manifest.RECEIPT_NAME
SKILL_NAME = 'checklist'


class SkillError(Exception):
    pass


def default_source():
    """This checkout's skill, or the installed legacy app's copy when the checkout has none."""
    return REPO_SOURCE if (REPO_SOURCE / 'SKILL.md').is_file() else APP_SOURCE


def tree_files(root):
    """Map each regular file (relative POSIX path) to its SHA-256; refuse links and odd files."""
    try:
        return skill_manifest.package_files(root)
    except ValueError as error:
        raise SkillError(str(error)) from error


def source_build(source):
    info = source.parent.parent / 'build-info.json'
    try:
        value = json.loads(info.read_text())
    except (OSError, ValueError):
        return None
    if not isinstance(value, dict):
        return None
    return {key: value.get(key) for key in ('version', 'build_number', 'build_id', 'source_fingerprint')}


def difference(expected, actual):
    return {
        'changed': sorted(path for path in expected.keys() & actual.keys() if expected[path] != actual[path]),
        'missing': sorted(expected.keys() - actual.keys()),
        'added': sorted(actual.keys() - expected.keys()),
    }


def read_receipt(target):
    path = target / RECEIPT
    if not path.exists():
        return None
    value = json.loads(path.read_text())
    files = value.get('files') if isinstance(value, dict) else None
    if not isinstance(files, dict) or not all(isinstance(k, str) and isinstance(v, str) for k, v in files.items()):
        raise ValueError('receipt has no file hash map')
    return value
