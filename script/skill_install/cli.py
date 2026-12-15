"""Command line flow of `script/install_skill.py` (CL-423/CL-330)."""
import argparse
import json
from pathlib import Path
import sys

import skill_manifest
import skill_references

from . import REPO_ROOT
from .apply import apply_target
from .common import INSTALLER, SKILL_NAME, SkillError, default_source, source_build, tree_files
from .discovery import HOSTS, discover_host
from .plan import plan_target
from .recovery import overall_recovery


def parse_args(argv, description):
    parser = argparse.ArgumentParser(description=description,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--status', action='store_true', help='read only; print one JSON report for all hosts')
    mode.add_argument('--preview', action='store_true', help='read only; print the plan')
    mode.add_argument('--apply', action='store_true', help='install or replace the available targets')
    parser.add_argument('--source', type=Path, default=default_source(), help='skill folder to copy')
    parser.add_argument('--home', type=Path, default=None, help='home folder (default: $HOME)')
    parser.add_argument('--host', action='append', choices=HOSTS, help='only this host (repeatable)')
    parser.add_argument('--server-version', default=None, help='server version to match (default: checkout)')
    parser.add_argument('--mcp-protocol', default=None, help='MCP protocol to match (default: checkout)')
    parser.add_argument('--fail-on-drift', action='store_true',
                        help='with --status, exit 1 when a recovery instruction is reported')
    return parser.parse_args(argv)


def command_options(args):
    """Options that the recovery command repeats, so it acts on the same home, hosts and contract."""
    options = []
    if args.home is not None:
        options += ['--home', str(args.home.expanduser().resolve())]
    for host in args.host or []:
        options += ['--host', host]
    if args.server_version:
        options += ['--server-version', args.server_version]
    if args.mcp_protocol:
        options += ['--mcp-protocol', args.mcp_protocol]
    return options


def load_source(source, args):
    if not source.is_dir():
        raise SkillError('the source skill folder does not exist: ' + str(source))
    if skill_manifest.skill_name(source) != SKILL_NAME:
        raise SkillError('the source SKILL.md does not name the checklist skill: ' + str(source))
    files = tree_files(source)
    errors = skill_references.package_errors(source)
    if errors:
        raise SkillError('the source skill manifest failed validation: ' + '; '.join(errors))
    contract = skill_manifest.server_contract(REPO_ROOT)
    contract['server_version'] = args.server_version or contract['server_version']
    contract['mcp_protocol'] = args.mcp_protocol or contract['mcp_protocol']
    digest = skill_manifest.manifest_digest(files)
    return {
        'source': source,
        'files': files,
        'digest': digest,
        'build': source_build(source),
        'contract': contract,
        'linked_refs': skill_manifest.linked_references(files),
        'skill_version': skill_manifest.skill_version_label(digest, contract['server_version']),
        'command_options': command_options(args),
    }


def report_leftover_incoming(host, target):
    incoming = [str(path) for path in sorted(target.parent.glob('.checklist-incoming-*'))
                if path.is_dir()]
    for path in incoming:
        print(f'Checklist skill for {host} has a leftover incoming folder; kept at {path}',
              file=sys.stderr, flush=True)
    return incoming


def run_host(host, home, ctx, args):
    row = plan_target(host, home, ctx)
    if args.apply and row['action'] in ('install', 'replace'):
        row = apply_target(row, ctx, home)
    if row['action'] == 'skip' and not args.status:
        print(f"Checklist skill for {host} not updated: {row['reason']}; {row['path']}",
              file=sys.stderr, flush=True)
    incoming = report_leftover_incoming(host, Path(row['path']))
    if incoming:
        row['leftover_incoming'] = incoming
    return row


def status_report(rows, ctx):
    recovery = overall_recovery(rows, ctx)
    return {
        'skill': SKILL_NAME,
        'installer': str(INSTALLER),
        'source': str(ctx['source']),
        'skill_version': ctx['skill_version'],
        'skill_digest': ctx['digest'],
        'server_contract': ctx['contract'],
        'source_build': ctx['build'],
        'source_manifest_valid': True,
        'linked_references_count': len(ctx['linked_refs']),
        'all_available_current': recovery is None,
        'recovery_instruction': recovery,
        'hosts': {row['host']: row for row in rows},
    }


def emit(rows, ctx, args):
    if args.status:
        report = status_report(rows, ctx)
        print(json.dumps(report, sort_keys=True), flush=True)
        return 1 if args.fail_on_drift and report['recovery_instruction'] is not None else 0
    for row in rows:
        print(json.dumps(row, sort_keys=True), flush=True)
    return 1 if any(row['action'] == 'failed' for row in rows) else 0


def main(argv=None, description=None):
    args = parse_args(argv, description)
    source = args.source.expanduser().resolve()
    home = (args.home or Path.home()).expanduser()
    hosts = [host for host in HOSTS if not args.host or host in args.host]
    try:
        ctx = load_source(source, args)
    except (OSError, SkillError) as error:
        for host in hosts:
            report_leftover_incoming(host, discover_host(host, home)['target'])
        print(json.dumps({'action': 'refused', 'source': str(source), 'reason': str(error)}), flush=True)
        return 2
    rows = [run_host(host, home, ctx, args) for host in hosts]
    return emit(rows, ctx, args)
