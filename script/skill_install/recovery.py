"""One actionable recovery instruction per host and one for the whole report (CL-330).

Commands name the installer and the source by absolute path, so they work from any folder.
The Rust MCP shim (`checklist-cli-host` `skill_status/recovery.rs`) words the report's
instruction the same way and always adds `--server-version` and `--mcp-protocol` with the live
server contract (CL-683). A changed or unmanaged copy is moved aside, never merged in place:
`--apply` keeps skipping it while it stays.
"""
import shlex

from .common import INSTALLER

HOST_LABELS = {'claude': 'Claude', 'codex': 'Codex', 'gemini': 'Gemini/Antigravity'}
SETTLED = ('current', 'installed', 'replaced')
UNMANAGED = ('foreign', 'unreadable_receipt', 'unreadable', 'symlinked')
NO_ROUTE = (
    'No supported skill discovery route is available on this host (Claude ~/.claude, '
    'Codex ~/.agents or ~/.codex, Gemini ~/.gemini/config); set one up, then {run}.'
)


def apply_command(ctx):
    words = ['python3', str(INSTALLER), '--apply', '--source', str(ctx['source'])]
    return shlex.join(words + ctx['command_options'])


def target_spec(ctx):
    contract = ctx['contract']
    return f"{ctx['skill_version']}, contract {contract['server_version']}/{contract['mcp_protocol']}"


def recovery_for(row, ctx):
    status = row['status']
    if status in SETTLED or (status == 'symlinked' and row['contract_match']):
        return None
    command = apply_command(ctx)
    if status == 'unavailable':
        return (
            f"Set up {HOST_LABELS[row['host']]} on this host ({row['reason']}), then run `{command}`; "
            'no runtime was started and no permissions were changed.'
        )
    if status == 'locally_modified':
        return (
            f"Move the locally edited copy {row['path']} out of the skill folder (to the Trash, or "
            f"elsewhere to keep edits), then run `{command}` to restore ({target_spec(ctx)})."
        )
    if status in UNMANAGED:
        return f"Inspect unmanaged entry at {row['path']} (move to Trash if replacing), then run `{command}`."
    return f'Run `{command}` to install the matching Checklist skill ({target_spec(ctx)}).'


def overall_recovery(rows, ctx):
    """None when every available host is current; otherwise one instruction that names every host
    to install and every copy to review. The Rust MCP shim builds the same sentence."""
    available = [row for row in rows if row['route_available']]
    run = f'run `{apply_command(ctx)}`'
    if not available:
        return NO_ROUTE.format(run=run)
    updates = [row['host'] for row in available if row['action'] in ('install', 'replace')]
    review = [row['path'] for row in available if row['action'] == 'skip' and not row['contract_match']]
    if not updates and not review:
        return None
    return recovery_sentence(updates, review, run, target_spec(ctx))


def recovery_sentence(updates, review, run, target):
    hosts = f" for {', '.join(updates)}" if updates else ''
    if not review:
        return f'To install the matching Checklist skill ({target}){hosts}, {run}.'
    return (
        f"Move the local or unmanaged copies in {', '.join(review)} out of the skill folder (to the "
        f'Trash, or elsewhere to keep edits; the installer never replaces them), then {run} '
        f'to install the matching Checklist skill ({target}){hosts}.'
    )
