#!/usr/bin/env python3
"""Install and diagnose the Checklist worker skill for Claude, Codex and Gemini (CL-423/CL-330).

Claude loads `~/.claude/skills/checklist`, Codex loads `~/.agents/skills/checklist`,
and Gemini/Antigravity loads `~/.gemini/config/skills/checklist` (linked from T3
profiles when present). Writes a receipt with skill version, SHA-256 digest, server
contract and file hashes, and validates the installed manifest and linked references.

Rules for each target folder:
- No folder: install (only when the host's discovery route is available).
- A receipt whose files still match it: replace (or `current` when the files,
  manifest and server contract already equal the source).
- A receipt whose files differ: the user changed the copy; skip and report.
- No receipt and `SKILL.md` front matter says `name: checklist`: replace,
  even if the copy was changed; the old copy goes to the Trash. The changed
  copy is kept rule applies once a receipt exists.
- An old folder moves to the Trash with a unique name; nothing is deleted.
  A read-only old folder gives a read-only new copy.
- Missing skills never start another runtime or change permissions.

`--status` and `--preview` read only. `--apply` changes available targets.
Exit 0 when no target failed, 1 on failure (or drift with `--fail-on-drift`), 2 on bad source.
"""
import argparse, datetime, json, os, re, shutil, stat, subprocess, sys, uuid
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
if str(REPO_ROOT / 'scripts') not in sys.path: sys.path.insert(0, str(REPO_ROOT / 'scripts'))
import skill_references as sr  # noqa: E402

APP_SOURCE, REPO_SOURCE = Path('/Applications/Checklist.app/Contents/Resources/skills/checklist'), REPO_ROOT / 'skills/checklist'
DEFAULT_SOURCE = REPO_SOURCE if (REPO_SOURCE / 'SKILL.md').is_file() else APP_SOURCE
RECEIPT, SKILL_NAME, HEX64, TRASH_TOOL = '.checklist-skill-receipt.json', 'checklist', re.compile(r'^[0-9a-f]{64}$'), Path('/usr/bin/trash')
HOSTS = (('claude', Path('.claude/skills/checklist')), ('codex', Path('.agents/skills/checklist')), ('gemini', Path('.gemini/config/skills/checklist')))
ROUTES = {'claude': 'claude_user_skills', 'codex': 'codex_user_skills', 'gemini': 'gemini_antigravity_skills'}


class SkillError(Exception):
    pass


def tree_files(root):
    try: return sr.package_files(root)
    except ValueError as error: raise SkillError(str(error)) from error


def source_build(source):
    try: v = json.loads((source.parent.parent / 'build-info.json').read_text())
    except (OSError, ValueError): return None
    return {k: v.get(k) for k in ('version', 'build_number', 'build_id', 'source_fingerprint')} if isinstance(v, dict) else None


def difference(expected, actual):
    return {'changed': sorted(p for p in expected.keys() & actual.keys() if expected[p] != actual[p]),
            'missing': sorted(expected.keys() - actual.keys()), 'added': sorted(actual.keys() - expected.keys())}


def read_receipt(target):
    path = target / RECEIPT
    if not path.exists(): return None
    value = json.loads(path.read_text())
    files = value.get('files') if isinstance(value, dict) else None
    if not isinstance(files, dict) or not all(isinstance(k, str) and isinstance(v, str) for k, v in files.items()):
        raise ValueError('receipt has no file hash map')
    return value


def inspect_t3_antigravity(home, global_skills):
    root = home / '.t3/userdata/providers/antigravity'
    if not root.is_dir(): return None
    resolved = global_skills.resolve() if global_skills.exists() else None
    counts = {'total': 0, 'linked_to_global': 0, 'unlinked': 0, 'unlinked_with_checklist': 0}
    for entry in sorted(root.iterdir()):
        if not (HEX64.match(entry.name) and entry.is_dir()): continue
        counts['total'] += 1
        skills_dir = entry / 'config/skills'
        if resolved is not None and skills_dir.exists() and skills_dir.resolve() == resolved: counts['linked_to_global'] += 1
        else:
            counts['unlinked'] += 1
            counts['unlinked_with_checklist'] += int((skills_dir / SKILL_NAME / 'SKILL.md').is_file())
    return counts if counts['total'] else None


def discover_gemini(home, info):
    config_root, skills_root = home / '.gemini/config', home / '.gemini/config/skills'
    profiles = inspect_t3_antigravity(home, skills_root)
    if profiles: info['t3_profiles'] = profiles
    if not config_root.is_dir():
        return {**info, 'route_available': False, 'unavailable_reason': 'Gemini/Antigravity config root (~/.gemini/config) is not present on this host'}
    info['host_root_present'] = True
    if (skills_root.exists() or skills_root.is_symlink()) and not skills_root.is_dir():
        return {**info, 'route_available': False, 'unavailable_reason': 'Gemini/Antigravity skills path (~/.gemini/config/skills) is not a usable folder'}
    return info


def discover_host(host, home):
    info = {'discovery_route': ROUTES[host], 'route_available': True, 'host_root_present': False}
    if host == 'claude': return {**info, 'host_root_present': (home / '.claude').is_dir()}
    if host == 'gemini': return discover_gemini(home, info)
    info['host_root_present'] = (home / '.agents').is_dir() or (home / '.codex').is_dir()
    alt = home / '.codex/skills/checklist'
    if not (alt.exists() or alt.is_symlink()): return info
    obs = {'path': str(alt), 'present': True, 'is_symlink': alt.is_symlink()}
    if alt.is_dir():
        obs['skill_name'] = sr.skill_name(alt)
        try: obs['digest'] = sr.manifest_digest(tree_files(alt.resolve()))
        except (OSError, SkillError): obs['digest'] = None
    return {**info, 'alternate_discovery': obs}


def recovery_for(row, ctx):
    status = row['status']
    if status in ('current', 'installed', 'replaced'): return None
    cmd = f"python3 script/install_skill.py --apply --source {ctx['source']}"
    spec = f"{ctx['skill_version']}, contract {ctx['contract']['server_version']}/{ctx['contract']['mcp_protocol']}"
    if status == 'unavailable':
        return f'Configure Gemini/Antigravity (~/.gemini/config) on this host, then run `{cmd}`; no runtime was started and no permissions were changed.'
    if status == 'locally_modified':
        return f"Review local edits in {row['path']}, move or merge them, then run `{cmd}` to restore ({spec})."
    if status in ('foreign', 'unreadable_receipt', 'unreadable', 'symlinked'):
        return f"Inspect unmanaged entry at {row['path']} (move to Trash if replacing), then run `{cmd}`."
    return f'Run `{cmd}` to install the matching Checklist skill ({spec}).'


def finish_plan(row, ctx, **updates):
    result = {'discoverable': False, 'contract_match': False, 'manifest_valid': False, 'manifest_errors': [], **row, **updates}
    result['recovery_instruction'] = recovery_for(result, ctx)
    return result


def inspect_symlink(row, target, ctx):
    if target.is_symlink() and target.is_dir() and sr.skill_name(target.resolve()) == SKILL_NAME:
        resolved = target.resolve()
        errors = sr.package_errors(resolved)
        try: digest = sr.manifest_digest(tree_files(resolved))
        except (OSError, SkillError): digest = None
        matched = digest == ctx['digest'] and not errors
        return finish_plan(row, ctx, symlink_target=str(resolved), target_tree_sha256=digest, status='symlinked',
                           discoverable=not errors, contract_match=matched, manifest_valid=not errors,
                           manifest_errors=errors, availability='available' if matched else 'drifted')
    return finish_plan(row, ctx, status='foreign', availability='unavailable')


def plan_receipted(row, current, receipt, errors, ctx):
    base = dict(row, receipt_tree_sha256=sr.manifest_digest(receipt['files']), receipt_build=receipt.get('source_build'),
                installed_skill_version=receipt.get('skill_version'), installed_server_contract=receipt.get('server_contract'),
                manifest_valid=not errors, manifest_errors=errors)
    if current != receipt['files']:
        return finish_plan(base, ctx, action='skip', status='locally_modified', availability='modified',
                           discoverable=sr.skill_name(Path(row['path'])) == SKILL_NAME,
                           difference=difference(receipt['files'], current), reason='the files differ from the receipt (a user change); not replaced')
    contract_ok = receipt.get('server_contract') == ctx['contract']
    if current == ctx['files'] and contract_ok and not errors:
        return finish_plan(base, ctx, action='current', status='current', availability='available', discoverable=True,
                           contract_match=True, reason='the receipt, manifest and server contract match the source')
    if current == ctx['files'] and errors:
        return finish_plan(base, ctx, action='replace', status='invalid_manifest', availability='drifted',
                           reason='the receipt matches, but installed manifest validation failed')
    same_files = current == ctx['files']
    reason = 'the receipt server contract differs from the current contract; the copy is stale' if same_files else 'the receipt matches; the copy is stale'
    extra = {} if same_files else {'difference': difference(ctx['files'], current)}
    return finish_plan(base, ctx, action='replace', status='stale', availability='drifted', discoverable=not errors, reason=reason, **extra)


def plan_existing(row, target, ctx):
    try: current = tree_files(target)
    except (OSError, SkillError) as error:
        return finish_plan(row, ctx, action='skip', status='unreadable', availability='unavailable',
                           manifest_errors=[str(error)], reason=f'cannot read the target: {error}')
    row.update(target_tree_sha256=sr.manifest_digest(current), read_only=not (os.stat(target).st_mode & stat.S_IWUSR))
    errors = sr.package_errors(target)
    try: receipt = read_receipt(target)
    except (OSError, ValueError) as error:
        return finish_plan(row, ctx, action='skip', status='unreadable_receipt', availability='unavailable',
                           manifest_valid=not errors, manifest_errors=errors, reason=f'the receipt is unreadable ({error}); not replaced')
    if receipt is not None: return plan_receipted(row, current, receipt, errors, ctx)
    name = sr.skill_name(target)
    if name != SKILL_NAME:
        return finish_plan(row, ctx, action='skip', status='foreign', availability='unavailable', manifest_valid=not errors,
                           manifest_errors=errors, reason=f'no receipt and SKILL.md names {name!r}, not {SKILL_NAME!r}; not replaced')
    suffix = '' if current != ctx['files'] else ' (files already equal the source; adds a receipt)'
    return finish_plan(row, ctx, action='replace', status='unmanaged', availability='drifted', discoverable=not errors,
                       manifest_valid=not errors, manifest_errors=errors, difference=difference(ctx['files'], current),
                       reason='no receipt; SKILL.md names the checklist skill' + suffix)


def plan_target(host, home, target, ctx):
    discovery = discover_host(host, home)
    row = {'host': host, 'path': str(target), 'source': str(ctx['source']), 'source_build': ctx['build'], 'applied': False,
           'skill_version': ctx['skill_version'], 'skill_digest': ctx['digest'], 'source_tree_sha256': ctx['digest'],
           'server_contract': ctx['contract'], 'linked_references_count': len(ctx['linked_refs']),
           **{k: v for k, v in discovery.items() if k != 'unavailable_reason'}}
    if not discovery['route_available']:
        return finish_plan(row, ctx, action='unavailable', status='unavailable', availability='unavailable', reason=discovery['unavailable_reason'])
    if target.is_symlink() or (target.exists() and not target.is_dir()):
        return inspect_symlink(dict(row, action='skip', reason='the target is a link or not a folder; not managed by this script'), target, ctx)
    if not target.exists():
        return finish_plan(row, ctx, action='install', status='missing', availability='missing', reason='no skill folder')
    return plan_existing(row, target, ctx)


def set_writable(root, writable):
    write_bits = stat.S_IWUSR | stat.S_IWGRP | stat.S_IWOTH
    for directory, _, names in os.walk(root, topdown=writable):
        paths = [Path(directory), *(Path(directory) / n for n in names)] if writable else [*(Path(directory) / n for n in names), Path(directory)]
        for path in paths:
            if not path.is_symlink():
                mode = os.lstat(path).st_mode
                os.chmod(path, (mode | stat.S_IWUSR) if writable else (mode & ~write_bits))


def move_to_trash(path, host, home):
    test_trash = os.environ.get('CHECKLIST_TRASH_DIR')
    trash = Path(test_trash) if test_trash else home / '.Trash'
    stamp = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%SZ')
    destination = trash / f'{path.name}-skill-{host}-{stamp}-{uuid.uuid4().hex[:8]}'
    try:
        trash.mkdir(parents=True, exist_ok=True); path.rename(destination); return destination
    except OSError:
        if test_trash: raise
        if not TRASH_TOOL.exists(): raise SkillError('no Trash route for ' + str(path))
        out = subprocess.run([str(TRASH_TOOL), '--stopOnError', '--verbose', str(path)], text=True, capture_output=True, check=True, timeout=45).stdout
        prefix = f'# Moved "{path}" to "'
        for line in out.splitlines():
            if line.startswith(prefix) and line.endswith('"'): return Path(line[len(prefix):-1])
        raise SkillError('the Trash move did not report a location: ' + out.strip())


def discard(incoming, host, home):
    try:
        if incoming.exists(): set_writable(incoming, True); return str(move_to_trash(incoming, host, home))
    except (OSError, SkillError, subprocess.SubprocessError) as error: return f'kept at {incoming}: {error}'
    return None


def stage_copy(row, ctx, incoming):
    incoming.parent.mkdir(parents=True, exist_ok=True); incoming.mkdir()
    for rel in ctx['files']:
        dest = incoming / rel; dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ctx['source'] / rel, dest); os.chmod(dest, 0o644)
    if tree_files(incoming) != ctx['files']: raise SkillError('the copied files do not match the source hashes')
    receipt = {'skill': SKILL_NAME, 'host': row['host'], 'source': str(ctx['source']), 'source_build': ctx['build'],
               'skill_version': ctx['skill_version'], 'skill_digest': ctx['digest'], 'tree_sha256': ctx['digest'],
               'server_contract': ctx['contract'], 'linked_references': ctx['linked_refs'], 'manifest_valid': True,
               'files': ctx['files'], 'installed_at': datetime.datetime.now(datetime.timezone.utc).isoformat(timespec='seconds')}
    (incoming / RECEIPT).write_text(json.dumps(receipt, indent=2, sort_keys=True) + '\n')


def restore_trashed(trashed, target):
    if trashed is None or target.exists(): return False
    try: trashed.rename(target); return True
    except OSError: return False


def publish_staged(row, target, incoming, trashed, ctx):
    trashed_str = str(trashed) if trashed else None
    try: incoming.rename(target)
    except OSError as error:
        restored = restore_trashed(trashed, target)
        return dict(row, action='failed', status='failed', trashed_to=trashed_str,
                    reason=f'cannot put the new copy in place: {error}; old copy restored: {restored}; new copy kept at {incoming}')
    if row.get('read_only'): set_writable(target, False)
    installed, errors = tree_files(target), sr.package_errors(target)
    if installed != ctx['files'] or errors:
        return dict(row, action='failed', status='failed', manifest_valid=not errors, manifest_errors=errors,
                    trashed_to=trashed_str, reason='installed manifest verification failed: ' + '; '.join(errors or ['hash mismatch']))
    done = 'installed' if row['action'] == 'install' else 'replaced'
    return dict(row, action=done, status=done, availability='available', discoverable=True, contract_match=True,
                manifest_valid=True, manifest_errors=[], recovery_instruction=None, applied=True,
                target_tree_sha256=sr.manifest_digest(installed), installed_skill_version=ctx['skill_version'],
                installed_server_contract=ctx['contract'], trashed_to=trashed_str)


def apply_target(row, ctx, home):
    target = Path(row['path'])
    incoming = target.parent / f'.{target.name}-incoming-{uuid.uuid4().hex[:8]}'
    try: stage_copy(row, ctx, incoming)
    except (OSError, SkillError) as error:
        return dict(row, action='failed', status='failed', reason=f'cannot prepare the new copy: {error}', discarded_copy=discard(incoming, row['host'], home))
    trashed = None
    if row['action'] == 'replace':
        try: set_writable(target, True); trashed = move_to_trash(target, row['host'], home)
        except (OSError, SkillError, subprocess.SubprocessError) as error:
            if row.get('read_only') and target.exists(): set_writable(target, False)
            return dict(row, action='failed', status='failed', reason=f'cannot move the old copy to the Trash: {error}', discarded_copy=discard(incoming, row['host'], home))
    return publish_staged(row, target, incoming, trashed, ctx)


def report_leftover_incoming(host, target):
    incoming = [str(p) for p in sorted(target.parent.glob('.checklist-incoming-*')) if p.is_dir()]
    for path in incoming:
        print(f'Checklist skill for {host} has a leftover incoming folder; kept at {path}', file=sys.stderr, flush=True)
    return incoming


def overall_recovery(rows, ctx):
    available = [r for r in rows if r['route_available']]
    if not available:
        return f"No supported host discovery route is available; configure a supported host and run `python3 script/install_skill.py --apply --source {ctx['source']}`."
    updates, blocked = [], []
    for row in available:
        if row['action'] in ('install', 'replace'): updates.append(row['host'])
        elif row['action'] == 'skip' and not row['contract_match']: blocked.append(row)
    if not updates: return recovery_for(blocked[0], ctx) if blocked else None
    cmd = f"python3 script/install_skill.py --apply --source {ctx['source']}"
    spec = f"{ctx['skill_version']}, contract {ctx['contract']['server_version']}/{ctx['contract']['mcp_protocol']}"
    extra = f", and review unmanaged or local edits in {', '.join(r['path'] for r in blocked)}" if blocked else ''
    return f"Run `{cmd}` to install the matching Checklist skill ({spec}) for {', '.join(updates)}{extra}."


def load_source(source, server_version, mcp_protocol):
    if not source.is_dir(): raise SkillError('the source skill folder does not exist: ' + str(source))
    if sr.skill_name(source) != SKILL_NAME: raise SkillError('the source SKILL.md does not name the checklist skill: ' + str(source))
    files, errors = tree_files(source), sr.package_errors(source)
    if errors: raise SkillError('the source skill manifest failed validation: ' + '; '.join(errors))
    build, contract = source_build(source), sr.server_contract(REPO_ROOT)
    contract['server_version'] = server_version or contract['server_version']
    contract['mcp_protocol'] = mcp_protocol or contract['mcp_protocol']
    digest = sr.manifest_digest(files)
    return {'source': source, 'files': files, 'digest': digest, 'build': build, 'contract': contract,
            'linked_refs': sorted(r for r in files if r.startswith('references/') and r.endswith('.md')),
            'skill_version': sr.skill_version_label(digest, server_version=contract['server_version'], source_build=build)}


def parse_args(argv):
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    m = p.add_mutually_exclusive_group(required=True)
    m.add_argument('--status', action='store_true'); m.add_argument('--preview', action='store_true'); m.add_argument('--apply', action='store_true')
    p.add_argument('--source', type=Path, default=DEFAULT_SOURCE); p.add_argument('--home', type=Path, default=None)
    p.add_argument('--host', action='append', choices=[h for h, _ in HOSTS]); p.add_argument('--server-version', default=None)
    p.add_argument('--mcp-protocol', default=None); p.add_argument('--fail-on-drift', action='store_true')
    return p.parse_args(argv)


def run_host(host, target, home, ctx, args):
    row = plan_target(host, home, target, ctx)
    if args.apply and row['action'] in ('install', 'replace'): row = apply_target(row, ctx, home)
    if row['action'] == 'skip' and not args.status:
        print(f"Checklist skill for {host} not updated: {row['reason']}; {row['path']}", file=sys.stderr, flush=True)
    incoming = report_leftover_incoming(host, target)
    return {**row, 'leftover_incoming': incoming} if incoming else row


def emit_output(rows, ctx, args):
    if args.status:
        recovery = overall_recovery(rows, ctx)
        print(json.dumps({'skill': SKILL_NAME, 'source': str(ctx['source']), 'skill_version': ctx['skill_version'],
                          'skill_digest': ctx['digest'], 'server_contract': ctx['contract'], 'source_build': ctx['build'],
                          'source_manifest_valid': True, 'linked_references_count': len(ctx['linked_refs']),
                          'all_available_current': recovery is None, 'recovery_instruction': recovery,
                          'hosts': {r['host']: r for r in rows}}, sort_keys=True), flush=True)
        return 1 if (args.fail_on_drift and recovery is not None) else 0
    for row in rows: print(json.dumps(row, sort_keys=True), flush=True)
    return 1 if any(r['action'] == 'failed' for r in rows) else 0


def main(argv=None):
    args = parse_args(argv)
    source, home = args.source.expanduser().resolve(), (args.home or Path.home()).expanduser()
    selected = [(h, rel) for h, rel in HOSTS if not args.host or h in args.host]
    try: ctx = load_source(source, args.server_version, args.mcp_protocol)
    except (OSError, SkillError) as error:
        for host, rel in selected: report_leftover_incoming(host, home / rel)
        print(json.dumps({'action': 'refused', 'source': str(source), 'reason': str(error)}), flush=True)
        return 2
    rows = [run_host(host, home / rel, home, ctx, args) for host, rel in selected]
    return emit_output(rows, ctx, args)


if __name__ == '__main__':
    sys.exit(main())
