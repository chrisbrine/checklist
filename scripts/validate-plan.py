#!/usr/bin/env python3
"""Read-only checks for the prepared public planning package, not product tests."""
from __future__ import annotations
import argparse
import copy
import hashlib
import json
from pathlib import Path
import re
import struct
import sys
from urllib.parse import unquote

from jsonschema import Draft202012Validator, FormatChecker
import yaml

from public_source_privacy import private_identifiers

ROOT = Path(__file__).resolve().parents[1]


def public_files() -> set[Path]:
    files = {ROOT / p for p in ('README.md', 'AGENTS.md', 'LICENSE', '.gitignore')}
    files.update((ROOT / 'docs').glob('*.md'))
    files.update((ROOT / 'docs/reviews').glob('*-public-*.md'))
    files.update((ROOT / 'docs/design').glob('public-*.png'))
    files.update(ROOT / p for p in ('docs/design/README.md', 'docs/design/prompts.json'))
    files.update(ROOT / p for p in ('Resources/AppIcon/README.md', 'Resources/AppIcon/source.png', 'Resources/AppIcon.icns'))
    for directory in ('contracts', 'examples', 'skills', 'plugins', 'templates', 'scripts'):
        files.update(p for p in (ROOT / directory).rglob('*') if p.is_file() and '__pycache__' not in p.parts)
    return {p.resolve() for p in files}


def headings(path: Path) -> set[str]:
    used: dict[str, int] = {}
    result: set[str] = set()
    for title in re.findall(r'^#{1,6}\s+(.+?)\s*#*$', path.read_text(), re.M):
        slug = re.sub(r'[`*_~]', '', title).lower()
        slug = re.sub(r'[^\w\-\s]', '', slug)
        slug = re.sub(r'\s', '-', slug)
        ordinal = used.get(slug, 0)
        used[slug] = ordinal + 1
        result.add(slug if ordinal == 0 else f'{slug}-{ordinal}')
    return result


def synthetic_project_cleanup_errors(body: str) -> list[int]:
    """Flag affirmative project-archive cleanup guidance, not ticket archive tests.

    This is a narrow prose regression guard, not proof of runtime isolation.
    Keep paragraphs together so wrapped runner briefs receive the same check.
    """
    lines = []
    project = r'synthetic(?:[ \t\n-]+test)?[ \t\n-]+projects?'
    archive = r'archiv(?:e|es|ed|ing)'
    for paragraph in re.finditer(r'[^\n]+(?:\n(?!\n)[^\n]+)*', body):
        text = paragraph.group().lower()
        if not re.search(project, text):
            continue
        # Explicit prohibitions are guidance we want to retain. Strip just the
        # negated action, so a later affirmative instruction still gets caught.
        text = re.sub(r"(?:never|do not|don't|must not|cannot|not)\s+"
                      r'(?:be\s+|retain(?:ed)?\s+by\s+)?' + archive, '', text)
        if (re.search(archive + r'\s+(?:it|them|(?:the\s+)?' + project + r')\b', text)
                or re.search(project + r'\s+(?:(?:must|should)\s+be|is|are)\s+' + archive + r'\b', text)):
            lines.append(body.count('\n', 0, paragraph.start()) + 1)
    return lines


SKILL_RULE_TEXT = {
    'skills/checklist/SKILL.md': (
        "the orchestrator holds the Triage and gets all of its messages; each thread claims its own ticket and gets that ticket's messages.",
        'An orchestrator adds a ticket that it creates during a pass',
        'docs/triage-orchestrators.md',
    ),
    'skills/checklist/references/setup.md': (
        "the orchestrator holds the Triage and gets all of its messages; each thread claims its own ticket and gets that ticket's messages.",
        'An orchestrator adds a ticket that it creates during a pass',
        'docs/triage-orchestrators.md',
    ),
    'skills/checklist/references/coordinate.md': (
        'a NOT SHOWN or FAIL item is never submitted as a limitation alone',
        'measured step times of the current round',
        'every unproven item that can move the time',
        'Run no Swift build, store copy or package run beside a store copy or live backup',
        'Record `sysctl -n vm.loadavg`',
        'At the start of each turn, check whether a session or subthread',
        'Pick the reasoning effort for each task',
        'record the provider per run',
        'A gate script stops on the first failed step',
        'An install script reads the post-install report',
        'Prove a fix under the conditions where the defect appears',
    ),
    'skills/checklist/references/review.md': (
        'a NOT SHOWN or FAIL item is never submitted as a limitation alone',
    ),
    'skills/checklist/references/driven-sessions.md': (
        'writes its hand-in skeleton first (`notes.md`, `files.json`)',
        'a package small enough for its limit',
        "packages a stopped helper's work from its report",
        'A helper can start its own subagents for independent parts',
        '## Reads that run as operations',
    ),
}


def backticked(text: str) -> set[str]:
    return set(re.findall(r'`([a-z_]+)`', text))


def skill_reference_errors(root: Path) -> list[str]:
    """Keep the shared skill rules, its reference index and its operation read table consistent."""
    errors = []
    for rel, rules in SKILL_RULE_TEXT.items():
        body = (root / rel).read_text()
        errors += [f'{rel}: missing process rule: {rule}' for rule in rules if rule not in body]
    index = (root / 'skills/checklist/SKILL.md').read_text()
    for path in sorted((root / 'skills/checklist/references').glob('*.md')):
        if f'references/{path.name}' not in index:
            errors.append(f'skills/checklist/SKILL.md: does not link references/{path.name}')
    contract = (root / 'docs/mcp-contract.md').read_text()
    reads = re.search(r'Read operations run exactly as their synchronous reads.*?(?=\. A backup capture)', contract, re.S)
    always = re.search(r'The service always uses this route for .*?(?=\. `project_edit`)', contract, re.S)
    body = (root / 'skills/checklist/references/driven-sessions.md').read_text()
    section = re.search(r'^## Reads that run as operations\n(.*?)(?=^## )', body, re.M | re.S)
    if not (reads and always and section):
        return errors + ['Cannot compare the skill operation read table with docs/mcp-contract.md']
    rows = re.findall(r'^\| `([a-z_]+)` \| (always|input) \|', section.group(1), re.M)
    if len(rows) != len({name for name, _ in rows}):
        errors.append('driven-sessions.md: operation read table repeats a method')
    read_names = backticked(reads.group(0))
    expected = {name: 'always' if name in backticked(always.group(0)) else 'input' for name in read_names}
    if dict(rows) != expected:
        difference = sorted(set(dict(rows).items()) ^ set(expected.items()))
        errors.append(f'driven-sessions.md: operation read table differs from docs/mcp-contract.md: {difference}')
    return errors


def task_create_triage_errors(root: Path) -> list[str]:
    """CL-411: the contract and the tool catalog agree on the optional task_create Triage field."""
    errors = []
    row = re.search(r'^\| `task_create` \|.*$', (root / 'docs/mcp-contract.md').read_text(), re.M)
    if not row or 'triage_id' not in row.group(0) or '`triage_membership`' not in row.group(0):
        errors.append('docs/mcp-contract.md: task_create row does not state triage_id and triage_membership')
    catalog = (root / 'Sources/ChecklistCore/Catalog.swift').read_text()
    fields = re.search(r'"task_create":\[([^\]]*)\]', catalog)
    if not fields or '"triage_id"' not in fields.group(1):
        errors.append('Sources/ChecklistCore/Catalog.swift: task_create fields do not include triage_id')
    return errors


def check() -> dict:
    errors: list[str] = []
    selected = public_files()
    report: dict = {'scope': 'public planning artifacts only; no product or host execution'}
    validators = {}
    examples = {}
    negatives = 0

    def reject(name: str, value: dict, label: str) -> None:
        nonlocal negatives
        if validators[name].is_valid(value):
            errors.append(f'{name}: invalid {label} was accepted')
        negatives += 1

    for path in sorted((ROOT / 'contracts').glob('*.schema.json')):
        name = path.name.removesuffix('.schema.json')
        schema = json.loads(path.read_text())
        Draft202012Validator.check_schema(schema)
        validator = Draft202012Validator(schema, format_checker=FormatChecker())
        example = json.loads((ROOT / 'examples' / f'{name}.json').read_text())
        validators[name], examples[name] = validator, example
        errors.extend(f'{name}: {e.message}' for e in validator.iter_errors(example))
        invalid = copy.deepcopy(example)
        if isinstance(invalid, list):
            invalid[0]['unknown_field'] = True
        else:
            invalid['unknown_field'] = True
        reject(name, invalid, 'unknown field')

    for section, field, value in (('designate', 'session_id', ' '),
                                  ('designate', 'expected_revision', -1),
                                  ('revoke', 'session_id', 'foreign'),
                                  ('revoke', 'action', 'designate')):
        bad = copy.deepcopy(examples['checklist-orchestrator'])
        bad[section][field] = value
        reject('checklist-orchestrator', bad, f'{section} with invalid {field}')
    orchestrator = examples['checklist-orchestrator']
    for field in ('project_id', 'command_id', 'request_id', 'response_id'):
        bad = copy.deepcopy(orchestrator)
        del bad['apply_answer'][field]
        reject('checklist-orchestrator', bad, 'apply_answer missing ' + field)
    for field in ('session_id', 'answer_text', 'question', 'option_label', 'expected_revision'):
        bad = copy.deepcopy(orchestrator)
        bad['apply_answer'][field] = 'caller-supplied value'
        reject('checklist-orchestrator', bad, 'apply_answer with ' + field)
    for field, value in (('status', 'designated'), ('already_applied', 'false')):
        bad = copy.deepcopy(orchestrator)
        bad['applied'][field] = value
        reject('checklist-orchestrator', bad, 'applied with invalid ' + field)
    for field, value in (('source', 'agent'), ('answered_at', 0), ('answer_text', ' ')):
        bad = copy.deepcopy(orchestrator)
        bad['current']['designation']['owner_confirmation'][field] = value
        reject('checklist-orchestrator', bad, 'owner confirmation with invalid ' + field)
    designation = orchestrator['current']['designation']
    confirmation = designation['owner_confirmation']
    for field in ('request_id', 'response_id'):
        if orchestrator['apply_answer'][field] != orchestrator['applied'][field] or orchestrator['applied'][field] != confirmation[field]:
            errors.append(f'checklist-orchestrator: applied reply and owner confirmation must keep the original {field}')
    if designation['session_id'] != orchestrator['applied']['session_id']:
        errors.append('checklist-orchestrator: Settings must show the designated session from the reply')
    for name in ('work-authority-operation', 'batch-review-operation'):
        operation = examples[name]
        if operation['command_id'] != operation['data']['command_id']:
            errors.append(f'{name}: acceptance must preserve the original command_id')
        for field in ('result', 'claim_token'):
            invalid = copy.deepcopy(operation)
            invalid['data'][field] = 'premature result'
            reject(name, invalid, 'accepted operation with ' + field)
    wrong_method = copy.deepcopy(examples['batch-review-operation'])
    wrong_method['data']['method'] = 'review_record'
    reject('batch-review-operation', wrong_method, 'individual verdict method')

    holds = examples['service-hold-status']
    boundary = copy.deepcopy(holds)
    boundary['recent'][0]['duration_ms'] = 1000
    reject('service-hold-status', boundary, 'hold at the one-second threshold')
    active_as_recent = copy.deepcopy(holds)
    active_as_recent['recent'][0]['active'] = True
    reject('service-hold-status', active_as_recent, 'active hold in recent completions')
    recent_as_active = copy.deepcopy(holds)
    recent_as_active['active'].append(recent_as_active['recent'].pop())
    reject('service-hold-status', recent_as_active, 'completed hold in active list')

    for name, fields in [('group-reference', ('key', 'name')), ('agent-message-subject', ('key', 'title', 'project_name'))]:
        for field in fields:
            bad = copy.deepcopy(examples[name]); bad.pop(field)
            reject(name, bad, 'missing ' + field)
    for field in ('command_id', 'error_code', 'failed_at', 'reason', 'next_step', 'required_free_bytes'):
        bad = copy.deepcopy(examples['backup-capacity-attention'])
        bad.pop(field)
        reject('backup-capacity-attention', bad, 'missing ' + field)
    bad = copy.deepcopy(examples['backup-capacity-attention'])
    bad['reason'] = 'snapshot_deadline'
    reject('backup-capacity-attention', bad, 'deadline with capacity error code')
    for section, field in [('listing', 'missing_count'), ('settlement', 'original_loss'),
                           ('backup_missing_attachment_attention', 'attachment_id'),
                           ('backup_missing_attachment_attention', 'request_id'), ('dismiss', 'failure_id'),
                           ('dismissed', 'dismissal')]:
        bad = copy.deepcopy(examples['attachment-original-loss'])
        bad[section].pop(field)
        reject('attachment-original-loss', bad, section + ' missing ' + field)
    bad = copy.deepcopy(examples['attachment-original-loss'])
    bad['settlement']['original_loss']['last_known_size'] = -1
    reject('attachment-original-loss', bad, 'negative last known size')
    bad = copy.deepcopy(examples['attachment-original-loss'])
    bad['dismissed']['dismissal']['origin'] = 'agent'
    reject('attachment-original-loss', bad, 'agent dismissal provenance')

    attachment_attention = copy.deepcopy(examples['attachment-original-loss'])
    attention = attachment_attention['backup_missing_attachment_attention']
    attention.update(family='attachment_original', record_id=attention['attachment_id'],
                     relative_path='objects/synthetic/original.png')
    if not validators['attachment-original-loss'].is_valid(attachment_attention):
        errors.append('attachment-original-loss: new named attention must retain the older attachment shape')

    managed_loss = 'storage-managed-file-loss'
    for section, field in (
        ('listing', 'families'), ('settle', 'record_id'), ('settle', 'relative_path'),
        ('settlement', 'loss'), ('settlement', 'capture_state'),
        ('backup_missing_attachment_attention', 'source_capture_id'),
        ('backup_missing_attachment_attention', 'failure_id'),
        ('backup_missing_attachment_attention', 'note_project_id'),
    ):
        bad = copy.deepcopy(examples[managed_loss])
        bad[section].pop(field)
        reject(managed_loss, bad, section + ' missing ' + field)
    managed_dismissed = copy.deepcopy(examples[managed_loss])
    managed_dismissed['backup_missing_attachment_attention']['dismissal'] = copy.deepcopy(
        examples['attachment-original-loss']['dismissed']['dismissal'])
    if not validators[managed_loss].is_valid(managed_dismissed):
        errors.append('storage-managed-file-loss: owner dismissal must preserve the named failure')
    managed_dismissed['backup_missing_attachment_attention']['dismissal']['origin'] = 'agent'
    reject(managed_loss, managed_dismissed, 'agent dismissal of managed attention')
    for path in ('/source-captures/outside', 'objects/../icons/example.png', 'objects//example'):
        bad = copy.deepcopy(examples[managed_loss])
        bad['settle']['relative_path'] = path
        reject(managed_loss, bad, 'unsafe managed relative path')
    bad = copy.deepcopy(examples[managed_loss])
    bad['settlement']['loss'].pop('last_known_sha256')
    reject(managed_loss, bad, 'capture loss missing recorded digest')
    bad = copy.deepcopy(examples[managed_loss])
    bad['listing']['files'][0].update(state='uncheckable', relative_path=None)
    reject(managed_loss, bad, 'uncheckable entry missing reason')
    good = copy.deepcopy(examples[managed_loss])
    good['listing']['files'][0].update(state='uncheckable', relative_path=None, reason='record_uncheckable')
    good['listing'].update(missing_count=0, unsettled_count=0, uncheckable_count=1)
    good['listing']['families']['source_capture'].update(missing_count=0, unsettled_count=0, uncheckable_count=1)
    if not validators[managed_loss].is_valid(good):
        errors.append('storage-managed-file-loss: uncheckable entry must allow a null path')
    nested_capture = copy.deepcopy(examples[managed_loss])
    manifest_id = '00000000-0000-0000-0000-000000000006'
    for row in (nested_capture['listing']['files'][0], nested_capture['settle'], nested_capture['settlement']):
        row['authority_record_id'] = manifest_id
    if not validators[managed_loss].is_valid(nested_capture):
        errors.append('storage-managed-file-loss: nested capture must accept its authority record ID')
    nested_capture['settle']['family'] = 'project_icon'
    reject(managed_loss, nested_capture, 'nested source authority on another family')
    for section, field, value in [('preview', 'path', '/synthetic/outside-backups'),
                                  ('retire', 'include_unrecorded', True),
                                  ('retire', 'preview_sha256', 'not-an-exact-preview'),
                                  ('retire', 'command_id', 'not-a-uuid')]:
        bad = copy.deepcopy(examples['backup-incomplete-retirement'])
        bad[section]['params'][field] = value
        reject('backup-incomplete-retirement', bad, section + ' ' + field)
    for section in ('preview', 'retire'):
        bad = copy.deepcopy(examples['backup-incomplete-retirement'])
        bad[section]['params'].pop('project_id')
        reject('backup-incomplete-retirement', bad, section + ' missing worker project')
    for field in ('project_id', 'round_id', 'expected_revision', 'reason', 'command_id'):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad['delete']['params'].pop(field)
        reject('media-round-deletion', bad, 'delete missing ' + field)
    for field, value in (('reason', ' \n\t'), ('expected_revision', 0),
                         ('expected_revision', True), ('command_id', 'not-a-uuid'),
                         ('origin', 'human_ui')):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad['delete']['params'][field] = value
        reject('media-round-deletion', bad, 'delete invalid ' + field)
    for section, field, value in (('read', 'command_id', '00000000-0000-4000-8000-000000000903'),
                                   ('read', 'limit', 201), ('read', 'cursor', '')):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad[section]['params'][field] = value
        reject('media-round-deletion', bad, section + ' unsupported ' + field)
    for field, value in (('deleted', True), ('deletion_state', 'completed'),
                         ('removed_records', -1), ('total_records', 0),
                         ('expected_revision', 0), ('title', 'Private round')):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad['deletion_in_progress'][field] = value
        reject('media-round-deletion', bad, 'round deletion progress invalid ' + field)
    bad = copy.deepcopy(examples['media-round-deletion'])
    bad.pop('deletion_in_progress')
    reject('media-round-deletion', bad, 'missing deleting round example')
    deleting = examples['media-round-deletion']['deletion_in_progress']
    if deleting['removed_records'] > deleting['total_records']:
        errors.append('media-round-deletion: removed records exceed the owned graph size')
    for field, value in (('content_base64', 'c3ludGhldGlj'), ('title', 'Original round title')):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad['result'][field] = value
        reject('media-round-deletion', bad, 'content-bearing result ' + field)
    for field, value in (('status', 'deleted'), ('relative_path', '/synthetic/outside-store'),
                         ('relative_path', 'objects/../outside-store')):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad['result']['files'][0][field] = value
        reject('media-round-deletion', bad, 'file invalid ' + field)
    bad = copy.deepcopy(examples['media-round-deletion'])
    bad['result']['counts']['media_item'] = -1
    reject('media-round-deletion', bad, 'negative record count')
    for section in ('accepted', 'operation_get', 'operation_wait', 'operation_wait_failed', 'operation_result'):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad.pop(section)
        reject('media-round-deletion', bad, 'missing operation example ' + section)
    for section, field, value in (
            ('accepted', 'command_outcome', 'completed'),
            ('operation_get', 'method', 'media_round_delete'),
            ('operation_wait', 'method', 'operation_get')):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad[section][field] = value
        reject('media-round-deletion', bad, section + ' invalid ' + field)
    for section in ('operation_get', 'operation_wait'):
        for field, value in (('operation_id', 'not-a-uuid'), ('command_id', '00000000-0000-4000-8000-000000000903')):
            bad = copy.deepcopy(examples['media-round-deletion'])
            bad[section]['params'][field] = value
            reject('media-round-deletion', bad, section + ' invalid ' + field)
    for value in (-1, 46, True):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad['operation_wait']['params']['timeout_seconds'] = value
        reject('media-round-deletion', bad, 'invalid operation wait duration')
    for field in ('command_id', 'operation_id'):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad['operation_wait_failed']['error']['details'].pop(field)
        reject('media-round-deletion', bad, 'wait failure missing ' + field)
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad['operation_wait_failed']['error']['details'][field] = 'not-a-uuid'
        reject('media-round-deletion', bad, 'wait failure invalid ' + field)
    bad = copy.deepcopy(examples['media-round-deletion'])
    bad['operation_result']['data']['state'] = 'running'
    reject('media-round-deletion', bad, 'completion claim for running operation')
    bad = copy.deepcopy(examples['media-round-deletion'])
    bad['operation_expired']['error']['details'].pop('command_id')
    reject('media-round-deletion', bad, 'expired receipt without original command ID')
    bad = copy.deepcopy(examples['media-round-deletion'])
    bad['operation_expired']['error']['code'] = 'OPERATION_INTERRUPTED'
    reject('media-round-deletion', bad, 'interruption presented as receipt expiry')
    for state, field, added in (('success', 'result', 'title'), ('failure', 'error', 'record_id')):
        bad = copy.deepcopy(examples['media-round-deletion'])
        projected = bad['projected_operations'][state][field]['data' if state == 'success' else 'details']
        projected[added] = 'Original private value'
        reject('media-round-deletion', bad, 'original content in projected ' + state)
        projected.pop(added)
        projected.pop('result_redacted')
        reject('media-round-deletion', bad, 'missing redaction marker in projected ' + state)
    owner_expiry = json.loads((ROOT / 'examples/agent-project-commands.json').read_text())['owner_selected_file_expiry']
    expired_schema = validators['media-round-deletion'].schema['properties']['operation_expired']
    if not validators['media-round-deletion'].evolve(schema=expired_schema).is_valid(owner_expiry['expired']):
        errors.append('agent-project-commands: invalid selected-file preview expiry')
    preview_input = owner_expiry['request']['params']
    if (owner_expiry['request']['method'] != 'media_intake_preview' or not preview_input.get('sources')
            or owner_expiry['read']['method'] != 'operation_get'
            or preview_input['project_id'] != owner_expiry['read']['params']['project_id']
            or preview_input['command_id'] != owner_expiry['expired']['error']['details']['command_id']):
        errors.append('agent-project-commands: selected-file expiry must read the original preview operation and command')
    bad = copy.deepcopy(examples['media-round-deletion'])
    bad['accepted']['data']['result'] = copy.deepcopy(bad['operation_result']['data']['result'])
    reject('media-round-deletion', bad, 'fabricated result for queued operation')
    for field, value in (
            ('state', 'succeeded'),
            ('waiting_reason', 'backup_capture'),
            ('finished_at', '2026-11-01T12:00:06Z'),
            ('result', examples['media-round-deletion']['operation_result']['data']['result'])):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad['operation_running']['data'][field] = value
        reject('media-round-deletion', bad, 'completion claim during a history pass: ' + field)
    bad = copy.deepcopy(examples['media-round-deletion'])
    bad['operation_running']['data'].pop('started_at')
    reject('media-round-deletion', bad, 'history pass without start time')
    for section in ('accepted', 'operation_result'):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad[section]['write_admission']['locked'] = 'false'
        reject('media-round-deletion', bad, section + ' invalid write-admission Boolean')
    bad = copy.deepcopy(examples['media-round-deletion'])
    bad['operation_result']['data']['result']['write_admission']['revision'] = -1
    reject('media-round-deletion', bad, 'negative terminal write-admission revision')
    bad = copy.deepcopy(examples['media-round-deletion'])
    bad['operation_result']['data']['result']['write_admission']['permission_token'] = 'not authority'
    reject('media-round-deletion', bad, 'unknown terminal write-admission authority field')
    for field in ('attachment_id', 'task_id', 'task_key', 'status', 'reason'):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad['result']['kept_attachments'][0].pop(field)
        reject('media-round-deletion', bad, 'kept attachment missing ' + field)
    for field, value in (('status', 'moved'), ('reason', 'moved_to_trash'), ('title', 'Private ticket title')):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad['result']['kept_attachments'][0][field] = value
        reject('media-round-deletion', bad, 'invalid kept attachment ' + field)
    for field in ('kept_attachments', 'preparation_seconds', 'preparation_timings'):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad['result'].pop(field)
        reject('media-round-deletion', bad, 'summary missing ' + field)
    bad = copy.deepcopy(examples['media-round-deletion'])
    bad['result']['preparation_seconds'] = -1
    reject('media-round-deletion', bad, 'negative preparation duration')
    for field in ('graph_seconds', 'references_seconds', 'cleanup_seconds', 'history_seconds'):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad['result']['preparation_timings'][field] = -1
        reject('media-round-deletion', bad, 'negative preparation phase ' + field)
    for field in ('error', 'finished_at'):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad['operation_failure']['data'].pop(field)
        reject('media-round-deletion', bad, 'failed operation missing ' + field)
    bad = copy.deepcopy(examples['media-round-deletion'])
    bad['operation_failure']['data']['state'] = 'succeeded'
    reject('media-round-deletion', bad, 'failed operation claims success')
    bad = copy.deepcopy(examples['media-round-deletion'])
    bad['operation_failure']['data']['error'].pop('details')
    reject('media-round-deletion', bad, 'context refusal missing details')
    for field in ('check', 'record_type', 'record_id'):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad['operation_failure']['data']['error']['details'].pop(field)
        reject('media-round-deletion', bad, 'context refusal missing ' + field)
        for value in ('', ' \n\t', 0):
            bad = copy.deepcopy(examples['media-round-deletion'])
            bad['operation_failure']['data']['error']['details'][field] = value
            reject('media-round-deletion', bad, 'context refusal invalid ' + field)
    for field in ('payload', 'path', 'title', 'body'):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad['operation_failure']['data']['error']['details'][field] = 'synthetic content'
        reject('media-round-deletion', bad, 'content-bearing refusal ' + field)
    for field in ('preparation_seconds', 'preparation_timings'):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad['operation_failure']['data']['error']['details'].pop(field)
        reject('media-round-deletion', bad, 'unpaired refusal timing ' + field)
    for value in (-1, True):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad['operation_failure']['data']['error']['details']['preparation_seconds'] = value
        reject('media-round-deletion', bad, 'invalid refusal preparation duration')
    for field in ('graph_seconds', 'references_seconds', 'cleanup_seconds', 'history_seconds'):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad['operation_failure']['data']['error']['details']['preparation_timings'].pop(field)
        reject('media-round-deletion', bad, 'refusal missing preparation phase ' + field)
        for value in (-1, True):
            bad = copy.deepcopy(examples['media-round-deletion'])
            bad['operation_failure']['data']['error']['details']['preparation_timings'][field] = value
            reject('media-round-deletion', bad, 'invalid refusal preparation phase ' + field)
    bad = copy.deepcopy(examples['media-round-deletion'])
    bad['operation_failure']['data']['error']['details']['preparation_timings']['unknown_phase'] = 0
    reject('media-round-deletion', bad, 'unknown refusal preparation phase')
    for section in ('operation_successor_refusal', 'operation_attachment_reference_refusal'):
        for field in ('record_id', 'record_type'):
            bad = copy.deepcopy(examples['media-round-deletion'])
            bad[section]['data']['error']['details'].pop(field)
            reject('media-round-deletion', bad, section + ' missing ' + field)
        for field, value in (('record_id', ' '), ('record_type', 'media_item'), ('title', 'Private record title')):
            bad = copy.deepcopy(examples['media-round-deletion'])
            bad[section]['data']['error']['details'][field] = value
            reject('media-round-deletion', bad, section + ' invalid ' + field)
    for field in ('code', 'message'):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad['operation_work_limit']['data']['error'].pop(field)
        reject('media-round-deletion', bad, 'work refusal missing ' + field)
    bad = copy.deepcopy(examples['media-round-deletion'])
    bad['operation_work_limit']['data']['error']['code'] = 'PURGE_LIMIT'
    reject('media-round-deletion', bad, 'wrong code for current media work refusal')
    bad = copy.deepcopy(examples['media-round-deletion'])
    bad['operation_work_limit']['data']['result'] = copy.deepcopy(bad['operation_result']['data']['result'])
    reject('media-round-deletion', bad, 'work refusal claiming deletion')
    history_limit = copy.deepcopy(examples['media-round-deletion'])
    history_limit['operation_work_limit']['data']['error']['message'] = (
        'A matched history row exceeds the 16 MiB work limit for one pass. The round remains present.')
    if not validators['media-round-deletion'].is_valid(history_limit):
        errors.append('media-round-deletion: a named history limit was rejected')
    for field, value in (('format', 2), ('state', 'active'), ('owner_kind', 'task'),
                         ('attachment_owner_id', '00000000-0000-0000-0000-000000000908')):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad['retained_capture_history'][field] = value
        reject('media-round-deletion', bad, 'invalid capture history ' + field)
    for field in ('format', 'state', 'round_id', 'owner_id', 'owner_kind'):
        bad = copy.deepcopy(examples['media-round-deletion'])
        bad['retained_capture_history'].pop(field)
        reject('media-round-deletion', bad, 'capture history missing ' + field)
    for label, transform in (
            ('no kept ticket attachments', lambda value: value['result'].update(kept_attachments=[])),
            ('zero wait duration', lambda value: value['operation_wait']['params'].update(timeout_seconds=0)),
            ('minimal capture history', lambda value: value.update(retained_capture_history={
                'format': 1, 'state': 'round_deleted', 'round_id': value['result']['round_id']})),
            ('terminal replay', lambda value: value['accepted'].update(data=copy.deepcopy(value['operation_result']['data'])))):
        valid = copy.deepcopy(examples['media-round-deletion'])
        transform(valid)
        if not validators['media-round-deletion'].is_valid(valid):
            errors.append('media-round-deletion: valid ' + label + ' was rejected')
    legacy = copy.deepcopy(examples['media-round-deletion'])
    for summary in (legacy['result'], legacy['operation_result']['data']['result']['data']):
        summary['kept_attachments'] = []
        summary.pop('preparation_seconds')
        summary.pop('preparation_timings')
    if not validators['media-round-deletion'].is_valid(legacy):
        errors.append('media-round-deletion: valid legacy receipt without invented timings was rejected')
    for label, details in (
            ('metadata observation', {'check': 'untracked_writer', 'record_type': 'metadata', 'record_id': 'data_version'}),
            ('temporary journal', {'check': 'change_journal_overflow', 'record_type': 'journal', 'record_id': 'media_delete_synthetic'}),
            ('future check name', {'check': 'future_dependency_check', 'record_type': 'record', 'record_id': 'synthetic-record'})):
        valid = copy.deepcopy(examples['media-round-deletion'])
        valid['operation_failure']['data']['error']['details'].update(details)
        if not validators['media-round-deletion'].is_valid(valid):
            errors.append('media-round-deletion: valid ' + label + ' was rejected')
    early = copy.deepcopy(examples['media-round-deletion'])
    details = early['operation_failure']['data']['error']['details']
    details['check'] = 'planned_record_missing'
    details.pop('preparation_seconds')
    details.pop('preparation_timings')
    if not validators['media-round-deletion'].is_valid(early):
        errors.append('media-round-deletion: valid early refusal without invented timings was rejected')
    other_error = copy.deepcopy(examples['media-round-deletion'])
    other_error['operation_failure']['data']['error'] = {'code': 'MEDIA_ROUND_NOT_CLOSED', 'message': 'The synthetic round is open.'}
    if not validators['media-round-deletion'].is_valid(other_error):
        errors.append('media-round-deletion: another refusal incorrectly requires context diagnostics')
    limit_replay = copy.deepcopy(examples['media-round-deletion'])
    limit_replay['accepted']['data'] = limit_replay['operation_work_limit']['data']
    limit_replay['accepted']['command_id'] = limit_replay['accepted']['data']['command_id']
    if not validators['media-round-deletion'].is_valid(limit_replay):
        errors.append('media-round-deletion: replay of a work refusal was rejected')
    legacy_failure = copy.deepcopy(examples['media-round-deletion'])
    legacy_failure['accepted']['data'] = legacy_failure.pop('operation_failure')['data']
    legacy_failure['accepted']['data']['error']['details'] = {}
    if not validators['media-round-deletion'].is_valid(legacy_failure):
        errors.append('media-round-deletion: exact replay of a legacy failed operation was rejected')
    for kind, key in [('triage', 'DEMO-E1'), ('epic', 'DEMO-T1'), ('triage', 'DEMO-T0')]:
        bad = copy.deepcopy(examples['group-reference']); bad.update(kind=kind, key=key)
        reject('group-reference', bad, 'wrong group key kind or number')
    for rel in ('skills/checklist/SKILL.md', 'plugins/checklist/skills/checklist-assistant/SKILL.md',
                'templates/project/AGENTS.checklist.md', 'templates/project/CLAUDE.checklist.md'):
        if 'KEY "Title"' not in (ROOT / rel).read_text():
            errors.append(rel + ': missing key/title reporting guidance')

    identity = examples['assistant-identity']
    grant = examples['assistant-grant']
    settings = examples['project-settings']
    for field, value in [('provider', 'uninstalled-client'), ('roles', ['implementer']),
                         ('permissions', ['human_approval']), ('personality_summary', 'App-created persona'),
                         ('agent_profile_id', '7595ed81-c2dc-4dbd-a7de-442856a86103'), ('state', 'active')]:
        bad = copy.deepcopy(identity); bad[field] = value
        reject('assistant-identity', bad, field)
    bad = copy.deepcopy(identity); bad['identity_provenance'] = 'host_verified'
    reject('assistant-identity', bad, 'verified host identity without proof receipt')
    bad = copy.deepcopy(identity); bad['verification_receipt_id'] = '7595ed81-c2dc-4dbd-a7de-442856a86103'
    reject('assistant-identity', bad, 'proof receipt on host-reported identity')
    for field, value in [('access_mode', 'worker'), ('surface', 'invented'), ('grant_revision', 0),
                         ('agent_profile_id', '7595ed81-c2dc-4dbd-a7de-442856a86103')]:
        bad = copy.deepcopy(grant); bad[field] = value
        reject('assistant-grant', bad, field)
    bad = copy.deepcopy(grant); bad['projects'][0]['claim_work'] = True
    reject('assistant-grant', bad, 'work authority')
    bad = copy.deepcopy(grant); bad['projects'].append(copy.deepcopy(bad['projects'][0]))
    reject('assistant-grant', bad, 'identical duplicate membership')
    bad = copy.deepcopy(grant); bad['projects'][0].pop('receive_messages')
    reject('assistant-grant', bad, 'missing direct-message permission')
    for field in ('assistant_id', 'agent_profile_id', 'personality_summary'):
        bad = copy.deepcopy(examples['project-binding']); bad[field] = 'not-a-worker-identity'
        reject('project-binding', bad, f'worker binding {field}')
    direct = copy.deepcopy(grant)
    direct['projects'][0]['receive_messages'] = True
    direct['projects'][0]['receive_notifications'] = False
    if not validators['assistant-grant'].is_valid(direct):
        errors.append('Direct-message grant must be independent of ticket updates')
    future = copy.deepcopy(grant); future['adapter_registry_id'] = 'future.client'
    if not validators['assistant-grant'].is_valid(future):
        errors.append('Future adapter reference must be shape-valid data, never an enabled implementation')

    for change in ('remove_work', 'remote_icon', 'credential', 'bad_uuid'):
        bad = copy.deepcopy(settings)
        if change == 'remove_work': bad['capture']['enabled_kinds'] = ['bug']
        elif change == 'remote_icon': bad['identity']['icon']['url'] = 'https://example.invalid/avatar'
        elif change == 'credential': bad['pairing_secret'] = 'not-a-real-secret'
        else: bad['project_id'] = 'invalid'
        reject('project-settings', bad, change)
    for field, value in [('request_spec', {}), ('purpose', 'questions'), ('blocking_scope', 'task'), ('target', {})]:
        bad = copy.deepcopy(examples['human-request']); bad[field] = value
        reject('human-request', bad, field)
    for field, value in [('type', 'single_choice'), ('type', 'long_text')]:
        bad = copy.deepcopy(examples['human-request']); bad['questions'][0][field] = value
        reject('human-request', bad, value)
    bad = copy.deepcopy(examples['human-request']); bad['questions'][0]['label'] = bad['questions'][0].pop('prompt')
    reject('human-request', bad, 'label instead of prompt')
    bad = copy.deepcopy(examples['human-request']); bad['file_requests'][0]['kind'] = 'file_or_directory'
    reject('human-request', bad, 'file_or_directory instead of either')

    recovery = examples['triage-note-recovery']
    for field, value in [('id', '00000000-0000-0000-0000-000000000608'),
                         ('delivery_id', '00000000-0000-0000-0000-000000000608'),
                         ('state', 'queued'), ('recipient_role', 'handler'),
                         ('binding_authorization_generation', '')]:
        bad = copy.deepcopy(recovery); bad['message']['delivery_omissions'][0][field] = value
        reject('triage-note-recovery', bad, 'missed-copy omission ' + field)
    for field in ('message_id', 'project_id', 'recipient_session_id', 'triage_id',
                  'orchestration_id', 'reason', 'recipient_display', 'binding_authorization_generation'):
        bad = copy.deepcopy(recovery); bad['request']['continuation_deliveries'][1].pop(field)
        reject('triage-note-recovery', bad, 'request omission missing ' + field)
    for field, value in [('missed_notes_delivered', recovery['pickup']['missed_notes_delivered'] * 51), ('missed_notes_delivered', 1),
                         ('saved_notes_delivered', True), ('missed_note_delivery_has_more', 1)]:
        bad = copy.deepcopy(recovery); bad['pickup'][field] = value
        reject('triage-note-recovery', bad, 'missed-note pickup ' + field)
    bad = copy.deepcopy(recovery); bad['request']['continuation_deliveries'][0].pop('id')
    reject('triage-note-recovery', bad, 'queued delivery without a receipt ID')
    omission = recovery['message']['delivery_omissions'][0]
    if (recovery['message']['id'] != recovery['request']['continuation_message_id']
            or omission['message_id'] != recovery['message']['id']
            or recovery['request']['continuation_deliveries'][1] != omission):
        errors.append('Triage missed-note recovery example: send-time omission anchors disagree')

    triage = examples['triage-orchestrator']
    bad = copy.deepcopy(triage); bad['triage']['orchestrator'] = None
    reject('triage-orchestrator', bad, 'orchestrated Triage without an orchestrator')
    bad = copy.deepcopy(triage); bad['triage']['state'] = 'plan'
    reject('triage-orchestrator', bad, 'plan with an orchestrator')
    bad = copy.deepcopy(triage); bad['triage']['phase'] = 'review'
    reject('triage-orchestrator', bad, 'fixed Triage phase')
    bad = copy.deepcopy(triage); bad['note']['audience'] = 'everyone'
    reject('triage-orchestrator', bad, 'unknown audience')
    bad = copy.deepcopy(triage); bad['note']['recipient'] = {'kind': 'session', 'session_id': bad['note']['deliveries'][0]['recipient_session_id']}
    reject('triage-orchestrator', bad, 'recipient combined with audience')
    recipients = [d['recipient_session_id'] for d in triage['note']['deliveries']]
    if len(recipients) != len(set(recipients)):
        errors.append('Triage orchestrator example: more than one delivery for one session')
    if len({m['task_id'] for m in triage['members']}) != len(triage['members']):
        errors.append('Triage orchestrator example: duplicate member ticket')

    project_id = examples['project-binding']['project_id']
    if settings['project_id'] != project_id or any(g['project_id'] != project_id for g in grant['projects']):
        errors.append('Synthetic project settings/grants/binding disagree')
    if grant['assistant_id'] != identity['assistant_id'] or grant['adapter_registry_id'] != identity['adapter_registry_id']:
        errors.append('Grant does not reference the synthetic host-owned assistant identity/adapter')
    if len({g['project_id'] for g in grant['projects']}) != len(grant['projects']):
        errors.append('Conflicting duplicate project membership in example; service must reject keyed duplicates')
    if settings['capture']['default_kind'] not in settings['capture']['enabled_kinds']:
        errors.append('Default capture kind is disabled')
    taxonomy = examples['taxonomy']
    statuses = {s['id']: s for s in taxonomy['statuses']}
    if len(statuses) != len(taxonomy['statuses']): errors.append('Duplicate status ID')
    for edge in taxonomy['transitions']:
        if edge['from'] not in statuses or edge['to'] not in statuses: errors.append('Unknown transition target')
    for category, status_id in taxonomy['defaults'].items():
        if status_id not in statuses or statuses[status_id]['category'] != category:
            errors.append('Invalid category default')
    if settings['references']['taxonomy_revision'] != taxonomy['revision']:
        errors.append('Settings taxonomy revision mismatch')
    if len([s for s in statuses.values() if s['category'] == 'deferred']) < 2:
        errors.append('Synthetic taxonomy must preserve multiple Parked types')
    policy = examples['project-policy']
    for role in policy['roles'].values():
        if not set(role['providers']) <= set(policy['allowed_providers']): errors.append('Role provider not permitted')
        if role['preferred_provider'] is not None and role['preferred_provider'] not in role['providers']:
            errors.append('Preferred provider is ineligible')

    skills = {'skills/checklist/SKILL.md': 'checklist',
              'plugins/checklist/skills/checklist-assistant/SKILL.md': 'checklist-assistant'}
    for rel, expected in skills.items():
        text = (ROOT / rel).read_text()
        front = re.match(r'^---\n(.*?)\n---\n', text, re.S)
        metadata = yaml.safe_load(front.group(1)) if front else None
        if not isinstance(metadata, dict) or metadata.get('name') != expected:
            errors.append(f'{rel}: wrong/missing generic skill name')
        elif not isinstance(metadata.get('description'), str) or not 1 <= len(metadata['description']) <= 1024:
            errors.append(f'{rel}: invalid description')

    package = ROOT / 'plugins/checklist'
    manifest = json.loads((package / '.codex-plugin/plugin.json').read_text())
    for field in ('skills', 'mcpServers'):
        target = (package / manifest[field]).resolve()
        if not manifest[field].startswith('./') or not target.is_relative_to(package) or not target.exists():
            errors.append(f'Plugin {field} path escapes/is missing')
    server = json.loads((package / '.mcp.json').read_text())['mcpServers']['checklist']
    if server['type'] != 'stdio' or server['args'] != ['mcp', '--assistant', '--project', '@enabled']:
        errors.append('Local plugin must use restricted assistant access to owner-enabled projects')
    if server['command'] != '/Applications/Checklist.app/Contents/MacOS/checklist':
        errors.append('Unexpected planned app executable')

    links = 0
    for path in sorted(selected):
        if not path.exists(): errors.append(f'Missing public file: {path.relative_to(ROOT)}'); continue
        if path.suffix in {'.png', '.icns'}: continue
        if path.suffix == '.json': json.loads(path.read_text())
        body = path.read_text()
        for label, match in private_identifiers(body):
            line = body.count('\n', 0, match.start()) + 1
            errors.append(f'Concrete private identifier ({label}): {path.relative_to(ROOT)}:{line}')
        if path.suffix in {'.md', '.json'} and (
                path.name == 'AGENTS.md' or path.relative_to(ROOT).parts[0]
                in {'docs', 'skills', 'examples', 'templates'}):
            for line in synthetic_project_cleanup_errors(body):
                errors.append(f'Synthetic project archive cleanup guidance: {path.relative_to(ROOT)}:{line}; use a disposable test slot and destroy it')
        if path.suffix != '.md': continue
        if re.search(r'^(<<<<<<<|=======|>>>>>>>)', body, re.M): errors.append(f'Conflict marker: {path.relative_to(ROOT)}')
        if any(line.rstrip() != line for line in body.splitlines()): errors.append(f'Trailing whitespace: {path.relative_to(ROOT)}')
        for match in re.finditer(r'!?\[[^\]\n]*\]\((<[^>]+>|[^)\n]+)\)', body):
            target = unquote(match.group(1).strip().strip('<>'))
            if re.match(r'^[A-Za-z][A-Za-z0-9+.-]*://', target) or target.startswith(('mailto:', 'app:')): continue
            target, _, fragment = target.partition('#')
            line = None; line_ref = re.match(r'^(.*):(\d+)$', target)
            if line_ref: target, line = line_ref.group(1), int(line_ref.group(2))
            destination = (path.parent / target).resolve() if target else path
            permitted = destination in selected or (destination.is_dir() and any(p.is_relative_to(destination) for p in selected))
            if not destination.exists() or not permitted:
                errors.append(f'Nonpublic/missing link: {path.relative_to(ROOT)} -> {target}'); continue
            links += 1
            if line and (not destination.is_file() or line > len(destination.read_text().splitlines())):
                errors.append(f'Line reference out of range: {path.relative_to(ROOT)}')
            if fragment and destination.suffix == '.md' and fragment not in headings(destination):
                errors.append(f'Heading missing: {path.relative_to(ROOT)} -> {target}#{fragment}')

    errors += skill_reference_errors(ROOT)
    errors += task_create_triage_errors(ROOT)

    concept_data = json.loads((ROOT / 'docs/design/prompts.json').read_text())
    outputs = [v for v in concept_data['outputs'] if v.get('selected')]
    if len(outputs) != 2: errors.append('Expected two current public synthetic concepts')
    for output in outputs:
        path = ROOT / 'docs/design' / output['path']; data = path.read_bytes()
        if path.resolve() not in selected or not path.name.startswith('public-'):
            errors.append('Private image in public provenance')
        if data[:8] != b'\x89PNG\r\n\x1a\n' or list(struct.unpack('>II', data[16:24])) != output['pixels']:
            errors.append('Image dimensions/format differ from recorded output')
        if hashlib.sha256(data).hexdigest() != output['sha256']:
            errors.append('Image pixels changed after provenance capture')
        if not output.get('prompt') or not output.get('prompt_is_sanitized'):
            errors.append('Missing sanitized public prompt provenance')

    report.update({'schema_example_pairs': len(validators), 'invalid_shape_cases_rejected': negatives,
                   'public_files': len(selected), 'public_markdown_links': links,
                   'generic_skills': list(skills.values()), 'selected_public_concepts': len(outputs),
                   'plugin_status': 'prepared structure only; executable/host/event qualification unverified',
                   'semantic_status': 'example references checked; runtime invariants remain acceptance gates',
                   'errors': errors})
    return report


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--list-files', action='store_true', help='List candidate public files; not a Git staging assertion')
    args = parser.parse_args()
    if args.list_files:
        print('\n'.join(str(p.relative_to(ROOT)) for p in sorted(public_files())))
        return 0
    result = check()
    print(json.dumps(result, indent=2))
    return bool(result['errors'])


if __name__ == '__main__':
    sys.exit(main())
