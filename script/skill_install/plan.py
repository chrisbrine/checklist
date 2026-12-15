"""Read-only plan for one host's skill folder: install, replace, current or skip (CL-423/CL-330).

- No folder: install (only when the host's discovery route is available).
- A receipt whose files still match it: replace, or `current` when the files, manifest and
  server contract already equal the source.
- A receipt whose files differ: the user changed the copy; skip and report.
- No receipt and `SKILL.md` names the checklist skill: replace. Anything else: skip.
"""
import os
from pathlib import Path
import stat

import skill_manifest
import skill_references

from .common import SKILL_NAME, SkillError, difference, read_receipt, tree_files
from .discovery import discover_host
from .recovery import recovery_for

LINK_REASON = 'the target is a link or not a folder; not managed by this script'


def finish_plan(row, ctx, **updates):
    result = {
        'discoverable': False,
        'contract_match': False,
        'manifest_valid': False,
        'manifest_errors': [],
        **row,
        **updates,
    }
    result['recovery_instruction'] = recovery_for(result, ctx)
    return result


def base_row(host, discovery, ctx):
    row = {
        'host': host,
        'path': str(discovery['target']),
        'source': str(ctx['source']),
        'source_build': ctx['build'],
        'applied': False,
        'skill_version': ctx['skill_version'],
        'skill_digest': ctx['digest'],
        'source_tree_sha256': ctx['digest'],
        'server_contract': ctx['contract'],
        'linked_references_count': len(ctx['linked_refs']),
    }
    row.update((key, value) for key, value in discovery.items() if key not in ('target', 'unavailable_reason'))
    return row


def plan_target(host, home, ctx):
    """Decide one host's target without changing anything."""
    discovery = discover_host(host, home)
    target = discovery['target']
    row = base_row(host, discovery, ctx)
    if not discovery['route_available']:
        return finish_plan(row, ctx, action='unavailable', status='unavailable', availability='unavailable',
                           reason=discovery['unavailable_reason'])
    if target.is_symlink() or (target.exists() and not target.is_dir()):
        return inspect_link(dict(row, action='skip', reason=LINK_REASON), target, ctx)
    if not target.exists():
        return finish_plan(row, ctx, action='install', status='missing', availability='missing',
                           reason='no skill folder')
    return plan_existing(row, target, ctx)


def inspect_link(row, target, ctx):
    """Report a linked checklist skill without managing it; anything else is foreign."""
    resolved = target.resolve()
    if not (target.is_symlink() and target.is_dir() and skill_manifest.skill_name(resolved) == SKILL_NAME):
        return finish_plan(row, ctx, status='foreign', availability='unavailable')
    errors = skill_references.package_errors(resolved)
    try:
        digest = skill_manifest.manifest_digest(tree_files(resolved))
    except (OSError, SkillError):
        digest = None
    matched = digest == ctx['digest'] and not errors
    return finish_plan(row, ctx, status='symlinked', symlink_target=str(resolved), target_tree_sha256=digest,
                       availability='available' if matched else 'drifted', discoverable=not errors,
                       contract_match=matched, manifest_valid=not errors, manifest_errors=errors)


def plan_existing(row, target, ctx):
    try:
        current = tree_files(target)
    except (OSError, SkillError) as error:
        return finish_plan(row, ctx, action='skip', status='unreadable', availability='unavailable',
                           manifest_errors=[str(error)], reason=f'cannot read the target: {error}')
    row['target_tree_sha256'] = skill_manifest.manifest_digest(current)
    row['read_only'] = not os.stat(target).st_mode & stat.S_IWUSR
    errors = skill_references.package_errors(target)
    try:
        receipt = read_receipt(target)
    except (OSError, ValueError) as error:
        return finish_plan(row, ctx, action='skip', status='unreadable_receipt', availability='unavailable',
                           manifest_valid=not errors, manifest_errors=errors,
                           reason=f'the receipt is unreadable ({error}); not replaced')
    if receipt is not None:
        return plan_receipted(row, current, receipt, errors, ctx)
    return plan_unreceipted(row, target, current, errors, ctx)


def plan_unreceipted(row, target, current, errors, ctx):
    name = skill_manifest.skill_name(target)
    if name != SKILL_NAME:
        return finish_plan(row, ctx, action='skip', status='foreign', availability='unavailable',
                           manifest_valid=not errors, manifest_errors=errors,
                           reason=f'no receipt and SKILL.md names {name!r}, not {SKILL_NAME!r}; not replaced')
    reason = 'no receipt; SKILL.md names the checklist skill'
    if current == ctx['files']:
        reason += ' (files already equal the source; adds a receipt)'
    return finish_plan(row, ctx, action='replace', status='unmanaged', availability='drifted',
                       discoverable=not errors, manifest_valid=not errors, manifest_errors=errors,
                       difference=difference(ctx['files'], current), reason=reason)


def plan_receipted(row, current, receipt, errors, ctx):
    base = dict(
        row,
        receipt_tree_sha256=skill_manifest.manifest_digest(receipt['files']),
        receipt_build=receipt.get('source_build'),
        installed_skill_version=receipt.get('skill_version'),
        installed_server_contract=receipt.get('server_contract'),
        manifest_valid=not errors,
        manifest_errors=errors,
    )
    if current != receipt['files']:
        return finish_plan(base, ctx, action='skip', status='locally_modified', availability='modified',
                           discoverable=skill_manifest.skill_name(Path(row['path'])) == SKILL_NAME,
                           difference=difference(receipt['files'], current),
                           reason='the files differ from the receipt (a user change); not replaced')
    same_files = current == ctx['files']
    if same_files and receipt.get('server_contract') == ctx['contract'] and not errors:
        return finish_plan(base, ctx, action='current', status='current', availability='available',
                           discoverable=True, contract_match=True,
                           reason='the receipt, manifest and server contract match the source')
    if same_files and errors:
        return finish_plan(base, ctx, action='replace', status='invalid_manifest', availability='drifted',
                           reason='the receipt matches, but installed manifest validation failed')
    return plan_stale(base, current, same_files, errors, ctx)


def plan_stale(base, current, same_files, errors, ctx):
    extra = {}
    if same_files:
        reason = 'the receipt server contract differs from the current contract; the copy is stale'
    else:
        reason = 'the receipt matches; the copy is stale'
        extra['difference'] = difference(ctx['files'], current)
    return finish_plan(base, ctx, action='replace', status='stale', availability='drifted',
                       discoverable=not errors, reason=reason, **extra)
