"""Install or replace one host's skill copy from a verified staged copy (CL-423/CL-330).

The new copy is staged next to the target, the old copy moves to the Trash, the staged copy
is renamed into place and the installed manifest is checked again on disk.
"""
import datetime
import json
import os
from pathlib import Path
import shutil
import subprocess
import uuid

import skill_manifest
import skill_references

from .common import INSTALLER, RECEIPT, SKILL_NAME, SkillError, tree_files
from .trash import discard, make_read_only, make_user_writable, move_to_trash


def copy_skill(source, destination, source_files):
    destination.mkdir()
    for relative in source_files:
        target = destination / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source / relative, target)
        os.chmod(target, 0o644)
    copied = tree_files(destination)
    if copied != source_files:
        raise SkillError('the copied files do not match the source hashes')


def write_receipt(row, ctx, incoming):
    receipt = {
        'skill': SKILL_NAME,
        'host': row['host'],
        'installer': str(INSTALLER),
        'source': str(ctx['source']),
        'source_build': ctx['build'],
        'skill_version': ctx['skill_version'],
        'skill_digest': ctx['digest'],
        'tree_sha256': ctx['digest'],
        'server_contract': ctx['contract'],
        'linked_references': ctx['linked_refs'],
        'manifest_valid': True,
        'files': ctx['files'],
        'installed_at': datetime.datetime.now(datetime.timezone.utc).isoformat(timespec='seconds'),
    }
    (incoming / RECEIPT).write_text(json.dumps(receipt, indent=2, sort_keys=True) + '\n')


def retire_old_copy(row, home):
    """Move the replaced copy to the Trash; keep it read-only when the move fails."""
    target = Path(row['path'])
    try:
        make_user_writable(target)
        return move_to_trash(target, row['host'], home)
    except (OSError, SkillError, subprocess.SubprocessError):
        if row.get('read_only') and target.exists():
            make_read_only(target)
        raise


def restore_trashed(trashed, target):
    if trashed is None or target.exists():
        return False
    try:
        shutil.move(str(trashed), str(target))
    except OSError:
        return False
    return True


def verify_installed(row, target, trashed_to, ctx):
    installed = tree_files(target)
    errors = skill_references.package_errors(target)
    if installed != ctx['files'] or errors:
        detail = '; '.join(errors or ['hash mismatch'])
        return dict(row, action='failed', status='failed', manifest_valid=not errors, manifest_errors=errors,
                    trashed_to=trashed_to, reason=f'installed manifest verification failed: {detail}')
    done = 'installed' if row['action'] == 'install' else 'replaced'
    return dict(row, action=done, status=done, availability='available', discoverable=True,
                contract_match=True, manifest_valid=True, manifest_errors=[], recovery_instruction=None,
                applied=True, target_tree_sha256=skill_manifest.manifest_digest(installed),
                installed_skill_version=ctx['skill_version'], installed_server_contract=ctx['contract'],
                trashed_to=trashed_to)


def publish(row, incoming, trashed, ctx):
    target = Path(row['path'])
    trashed_to = str(trashed) if trashed else None
    try:
        incoming.rename(target)
    except OSError as error:
        restored = restore_trashed(trashed, target)
        reason = (f'cannot put the new copy in place: {error}; old copy restored: {restored}; '
                  f'new copy kept at {incoming}')
        return dict(row, action='failed', status='failed', trashed_to=trashed_to, reason=reason)
    if row.get('read_only'):
        make_read_only(target)
    return verify_installed(row, target, trashed_to, ctx)


def apply_target(row, ctx, home):
    target = Path(row['path'])
    incoming = target.parent / f'.{target.name}-incoming-{uuid.uuid4().hex[:8]}'
    try:
        target.parent.mkdir(parents=True, exist_ok=True)
        copy_skill(ctx['source'], incoming, ctx['files'])
        write_receipt(row, ctx, incoming)
    except (OSError, SkillError) as error:
        return dict(row, action='failed', status='failed', reason=f'cannot prepare the new copy: {error}',
                    discarded_copy=discard(incoming, row['host'], home))
    trashed = None
    if row['action'] == 'replace':
        try:
            trashed = retire_old_copy(row, home)
        except (OSError, SkillError, subprocess.SubprocessError) as error:
            return dict(row, action='failed', status='failed',
                        reason=f'cannot move the old copy to the Trash: {error}',
                        discarded_copy=discard(incoming, row['host'], home))
    return publish(row, incoming, trashed, ctx)
