#!/usr/bin/env python3
"""Generate and drift-check the compact Checklist MCP tool index from Rust catalog sources."""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import re
import sys
from typing import NamedTuple

from public_source_privacy import private_identifiers
import skill_references

INDEX_FILE, LOOKUP_FILE = 'tool-index.md', 'tool-index-lookup.md'
SETS = (('Work', 'WORK'), ('Coordination', 'COORDINATION'), ('Review', 'REVIEW'), ('Admin', 'ADMIN'))
SECTIONS = (
    ('tool-index-work.md', 'Work', 'Work: discovery, tickets, claims and submission', 'quick-start.md:changes_list,my_work,service_info start-work.md:project_list,project_resolve,task_context,task_create,task_edit,task_find_related,task_get,task_list claims.md:work_checkpoint,work_claim,work_impact_preview,work_release,work_scope_adjust coordinate-health.md:work_health_respond submission.md:work_resume,work_source_capture,work_submit,work_submit_prepare,work_takeover,work_validate mcp-usage.md:policy_acknowledge'),
    ('tool-index-work-comms.md', 'Work', 'Work: attachments, notes, requests and operations', 'reports.md:attachment_add work.md:attachment_list,attachment_read,attachment_read_release,attachment_update messages-workflow.md:message_ack,message_delivery_list,message_mentions_prepare,message_send,session_inbox messages.md:history_list,session_attach_task,session_update requests.md:human_request_cancel,human_request_create,human_request_get,human_request_revise,human_request_snooze driven-helpers.md:command_status,operation_get,operation_wait'),
    ('tool-index-work-integrations.md', 'Work', 'Work: external items and integration checks', 'external-intake.md:external_item_get,external_item_link,external_item_unlink,integration_check_start,integration_list,integration_status'),
    ('tool-index-coordination.md', 'Coordination', 'Coordination: Triages, Epics, relations and taxonomy', 'coordinate-epics.md:epic_create,epic_delete,epic_edit,epic_list orchestration.md:group_membership,triage_create,triage_edit,triage_list,triage_orchestrate,triage_outcome,triage_overview,triage_parallel_suggest,triage_transition administration.md:relation_list,taxonomy_get'),
    ('tool-index-coordination-batches.md', 'Coordination', 'Coordination: batches, bulk edits, transitions and completion', 'coordinate-batches.md:batch_claim,batch_complete_passing,batch_discard,batch_get,batch_list,batch_prepare,batch_release,batch_retriage_remaining,batch_submit review-route.md:review_request coordinate-triages.md:release_set_complete,task_complete administration.md:task_archive,task_bulk_edit,task_bulk_undo,task_link,task_transition'),
    ('tool-index-coordination-flow.md', 'Coordination', 'Coordination: handoffs, delegation, waits, health and recovery', 'orchestration-handover.md:work_child_accept,work_delegate,work_handoff,work_handoff_accept,work_handoff_offer,work_handoff_prepare coordinate-waiters.md:wait_notice_prepare,wait_notice_send,work_wait_list,work_wait_record coordinate-health.md:work_health_get claims.md:work_recover coordinate-batches.md:work_reservations_preview coordinate-contact.md:session_list driven-sessions.md:codex_thread_start coordinate-policy.md:direction_waive,orchestrator_designation_apply_answer'),
    ('tool-index-review.md', 'Review', 'Review: context, drafts, verdicts, evidence and findings', 'review-claim.md:review_context,review_prepare review-evidence.md:review_evidence_add,review_prepare_assessment,source_execution_get review-verdicts.md:finding_severity_set,finding_waive,review_draft_save,review_draft_submit,review_record review-batches.md:batch_review_record,review_batch_inputs'),
    ('tool-index-admin.md', 'Admin', 'Admin: projects, policy, taxonomy and workspace binding', 'setup.md:project_create,project_workspace_bind coordinate-policy.md:policy_apply,policy_get,policy_preview,policy_propose administration.md:project_archive,project_edit,project_icon_clear,project_icon_import,project_settings_get,project_settings_save,relation_import,status_create,status_edit,status_retire,tag_create,tag_edit,tag_retire'),
    ('tool-index-admin-storage.md', 'Admin', 'Admin: storage, cleanup, backups, diagnostics and imports', 'diagnose.md:diagnostics_summary administration.md:archive_storage_settings,attachment_cleanup_preview,attachment_missing_list,attachment_missing_settle,backup_create,backup_incomplete_preview,backup_incomplete_retire,backup_retention_apply_answer,backup_retention_status,cleanup_job_cancel,cleanup_job_get,cleanup_job_list,cleanup_job_retry,import_commit,import_preview,import_receipt_get,import_rollback,storage_missing_list,storage_missing_settle,ticket_cleanup_receipts'),
    ('tool-index-admin-media.md', 'Admin', 'Admin: media types, rounds and intake', 'administration-media.md:media_intake_capture,media_intake_confirm,media_intake_get,media_intake_preview,media_intake_revise,media_item_link_task,media_round_archive,media_round_cancel,media_round_create,media_round_get,media_round_link_task,media_round_list,media_type_adopt,media_type_adopt_starter,media_type_create,media_type_get,media_type_list,media_type_restore,media_type_retire,media_type_revise'),
    ('tool-index-admin-media-ops.md', 'Admin', 'Admin: media publish, suggestions, decisions and rework', 'administration-media.md:media_decision_list,media_follow_up_record,media_rework_create,media_rework_preview,media_round_delete,media_round_deletion_get,media_round_finish,media_round_publish,media_round_successor,media_suggest'),
    ('tool-index-admin-integrations.md', 'Admin', 'Admin: integration accounts, links and schedule', 'external-intake.md:integration_connect,integration_connection_edit,integration_disconnect,integration_link_create,integration_link_edit,integration_link_preview,integration_link_remove,integration_providers,integration_scopes_list,integration_settings_save,integration_writeback_done'),
)
STOPWORDS = frozenset('a an and as at by for from in into its of on or own that the this to with would your'.split())
CLAUSE_RE = re.compile(r'\s+(?:against|with|from|without|for|by|at|on|in|as|after|before|over|through|between|that|which|whose|when|where|into)\s+')


class ToolEntry(NamedTuple):
    name: str; tool_set: str; read_only: bool; required: tuple[str, ...]; purpose: str; section: str; route: str


def _classification_map() -> tuple[dict[str, tuple[str, str, str]], list[str]]:
    mapping, errors = {}, []
    for filename, tool_set, _, spec in SECTIONS:
        for group in spec.split():
            route, names = group.split(':', 1)
            for name in names.split(','):
                if name in mapping:
                    errors.append(f'duplicate classification entry: {name}')
                mapping[name] = (tool_set, filename, route)
    return mapping, errors


def load_tool_sets(repo: Path) -> tuple[dict[str, tuple[str, ...]], list[str]]:
    src = (repo / 'server/crates/checklist-wire/src/catalog_sets.rs').read_text()
    sets, seen, errors = {}, set(), []
    for label, const in SETS:
        match = re.search(rf'const {const}: &\[&str\] = &\[(.*?)\];', src, re.S)
        items = tuple(re.findall(r'"([a-z0-9_]+)"', match.group(1))) if match else ()
        if not match:
            errors.append(f'catalog_sets.rs: missing {const}')
        errors.extend(f'catalog_sets.rs: duplicate tool {n}' for n in items if n in seen)
        seen.update(items)
        sets[label] = items
    return sets, errors


def load_registered_names(repo: Path) -> set[str]:
    names: set[str] = set()
    for rel, pair_re, var_re, keep in (
        ('server/crates/checklist-store-media-authoring/src/lib.rs', r'(\w+)\s*=>\s*"(media_[a-z0-9_]+)"', r'\b([A-Z]\w+)\b', False),
        ('server/crates/checklist-domain/src/media_decisions/mod.rs', r'(\w+)\s*=>\s*"(media_[a-z0-9_]+)"', r'\b([A-Z]\w+)\b', True),
        ('server/crates/checklist-domain/src/media_intake/mod.rs', r'Self::(\w+)\s*=>\s*"(media_[a-z0-9_]+)"', r'Self::(\w+)', False),
    ):
        src = (repo / rel).read_text()
        marked = set(re.findall(var_re, re.search(r'pub fn worker.*?\}', src, re.S).group(0)))
        names.update(n for v, n in re.findall(pair_re, src) if (v in marked) == keep)
    for path in sorted((repo / 'server/crates/checklist-api-catalog/src/families').glob('*.rs')):
        if not path.name.endswith('_tests.rs'):
            cleaned = re.sub(r'\.property\(\s*"[a-z0-9_]+"', '', path.read_text().split('#[cfg(test)]', 1)[0])
            for pat in (r'Tool::(?:read|write|workflow|command)\(\s*"([a-z0-9_]+)"', r'(?:^|\n|")([a-z][a-z0-9_]+)\|', r'\(\s*"([a-z][a-z0-9_]+)"\s*,'):
                names.update(re.findall(pat, cleaned))
    int_cat = (repo / 'server/crates/checklist-api-catalog/src/families/integrations/catalog.rs').read_text()
    names.update(re.findall(r'\(\s*"(integration_[a-z0-9_]+)"\s*,', int_cat))
    for rel, const in (('server/crates/checklist-client-transport/src/mcp.rs', 'SOURCE_TOOL'), ('server/crates/checklist-cli-container-relay/src/workspace_bind.rs', 'TOOL')):
        names.add(re.search(rf'pub const {const}: &str = "([a-z0-9_]+)"', (repo / rel).read_text()).group(1))
    return names


def load_contract_rules(repo: Path) -> tuple[dict[str, tuple[str, ...]], set[str], set[str]]:
    src = (repo / 'server/crates/checklist-wire/src/catalog_contract.rs').read_text()
    body = re.search(r'const REQUIRED_FIELDS:.*?=\s*&\[(.*?)\n\];', src, re.S).group(1)
    required = {t: tuple(re.findall(r'"([a-z0-9_]+)"', f)) for ts, f in re.findall(r'\(\s*&\[(.*?)\],\s*&\[(.*?)\],?\s*\)', body, re.S) for t in re.findall(r'"([a-z0-9_]+)"', ts)}
    ign = re.search(r'pub fn ignored_revision\(.*?\n\}', src, re.S).group(0)
    keep_read = set(re.findall(r'"([a-z0-9_]+)"', re.search(r'!matches!\(name,(.*?)\)', ign, re.S).group(1)))
    ign_write = set(re.findall(r'"([a-z0-9_]+)"', re.search(r'\|\|\s*matches!\(\s*name,(.*?)\)', ign, re.S).group(1)))
    return required, keep_read, ign_write


def load_raw_definitions(repo: Path) -> dict[str, tuple[bool, tuple[str, ...], str]]:
    wire = json.loads((repo / 'server/crates/checklist-api-catalog/src/schema/wire_definitions.json').read_text())
    compat_src = (repo / 'server/crates/checklist-api-catalog/src/schema/compatibility.rs').read_text()
    compat = json.loads(re.search(r'const DEFINITIONS: &str = r###"(.*?)"###;', compat_src, re.S).group(1))
    defs = {d['name']: (bool(d.get('annotations', {}).get('readOnlyHint', False)), tuple(d['inputSchema'].get('required', [])), d['description']) for d in wire + compat}
    work_src = (repo / 'server/crates/checklist-api-catalog/src/families/work.rs').read_text()
    defs['work_handoff'] = (False, tuple(re.search(r'let handoff = words\("([^"]+)"\)', work_src).group(1).split()[1:]), re.search(r'Tool::write\("work_handoff".*?\.described\("([^"]+)"\)', work_src, re.S).group(1))
    for name, rel, fn_re, desc_re in (
        ('work_source_capture', 'server/crates/checklist-client-transport/src/mcp.rs', r'pub fn source_tool\(\).*?\n\}', r'labelled\(SOURCE_TOOL,\s*"([^"]+)"\)'),
        ('project_workspace_bind', 'server/crates/checklist-cli-container-relay/src/workspace_bind.rs', r'pub fn schema\(\).*?\n\}', r'labelled\(TOOL,\s*"([^"]+)"\)'),
    ):
        block = re.search(fn_re, (repo / rel).read_text(), re.S).group(0)
        defs[name] = (False, tuple(re.findall(r'"([a-z0-9_]+)"', re.search(r'"required":\[(.*?)\]', block).group(1))), re.search(desc_re, block).group(1))
    return defs


def compute_required(name: str, read_only: bool, raw_req: tuple[str, ...], extra_req: tuple[str, ...], keep_read: set[str], ign_write: set[str]) -> tuple[str, ...]:
    fields = set(raw_req) | set(extra_req)
    if name != 'command_status':
        fields.discard('command_id')
    if (read_only and name not in keep_read) or (name in ign_write):
        fields.discard('expected_revision')
    return tuple(sorted(fields, key=lambda f: (0 if f == 'project_id' else 1, f)))


def shorten_purpose(description: str, limit: int = 64) -> str:
    text = re.split(r'(?:\.\s+|;\s+)', re.sub(r'\s*\([^)]*\)', '', re.sub(r'\s+', ' ', description).strip()), maxsplit=1)[0].rstrip('.')
    if len(text) > limit and ': ' in text and len(text.split(': ', 1)[0]) >= 16:
        text = text.split(': ', 1)[0]
    if len(text) > limit:
        cuts = [m.start() for m in CLAUSE_RE.finditer(text) if 22 <= m.start() <= limit]
        if cuts:
            text = text[:cuts[-1]]
        else:
            words = text[:limit].rsplit(' ', 1)[0].split()
            while len(words) > 3 and words[-1].lower().rstrip(',;:-') in STOPWORDS:
                words.pop()
            text = ' '.join(words)
    return text.rstrip(',;:- ').replace('|', '/')


def load_catalog(repo: Path) -> tuple[dict[str, ToolEntry], list[str]]:
    sets, errors = load_tool_sets(repo)
    registered, raw_defs = load_registered_names(repo), load_raw_definitions(repo)
    extra_req, keep_read, ign_write = load_contract_rules(repo)
    routes, route_errors = _classification_map()
    errors.extend(route_errors)
    set_by_tool = {name: label for label, names in sets.items() for name in names}
    errors.extend(f'unclassified registered tool (missing from catalog_sets.rs): {n}' for n in sorted(registered - set(set_by_tool)))
    errors.extend(f'missing or renamed tool in catalog_sets.rs (not registered): {n}' for n in sorted(set(set_by_tool) - registered))
    errors.extend(f'unclassified tool (missing section/route classification): {n}' for n in sorted(set(set_by_tool) - set(routes)))
    errors.extend(f'stale classification entry (not in catalog): {n}' for n in sorted(set(routes) - set(set_by_tool)))
    entries: dict[str, ToolEntry] = {}
    for name in sorted(set_by_tool):
        if name not in raw_defs:
            errors.append(f'missing wire or source definition: {name}')
        elif name in routes:
            exp_set, section, route = routes[name]
            if exp_set != set_by_tool[name]:
                errors.append(f'misclassified set for {name}: index={exp_set}, catalog={set_by_tool[name]}')
            else:
                ro, raw_req, desc = raw_defs[name]
                req = compute_required(name, ro, raw_req, extra_req.get(name, ()), keep_read, ign_write)
                entries[name] = ToolEntry(name, exp_set, ro, req, shorten_purpose(desc), section, route)
    return entries, errors


def _render_section(filename: str, tool_set: str, title: str, tools: list[ToolEntry]) -> str:
    rows = [f'| `{e.name}` | {", ".join(f"`{f}`" for f in e.required) if e.required else "—"} | {e.purpose} | [{e.route.removesuffix(".md")}]({e.route}) |' for e in tools]
    tail = ['', 'Workspace brokers allow `path` instead of `staged_upload` on `import_preview` and `import_commit`.'] if filename == 'tool-index-admin-storage.md' else []
    head = [f'# {title}', '', f'Generated from maintained catalog (`{tool_set}`, {len(tools)} tools). Back: [tool index]({INDEX_FILE}) · [lookup guide]({LOOKUP_FILE}).', 'Confirm live presence and schema via current discovery; omit `command_id` on new writes. Grants no authority.', '', '| Tool | Required selectors | Purpose | Route |', '| --- | --- | --- | --- |']
    return '\n'.join(head + rows + tail) + '\n'


def _render_hub(entries: dict[str, ToolEntry], by_sec: dict[str, list[ToolEntry]]) -> str:
    cnt = {label: sum(1 for e in entries.values() if e.tool_set == label) for label, _ in SETS}
    sz = {k: len(v) for k, v in by_sec.items()}
    intents = (
        '| Startup & status | `service_info`, `project_resolve`, `project_list`, `my_work`, `changes_list` | [work](tool-index-work.md) | [quick-start](quick-start.md) |',
        '| Tickets & claims | `task_context`, `task_list`, `task_create`, `task_edit`, `work_claim`, `work_checkpoint`, `work_scope_adjust` | [work](tool-index-work.md) | [claims](claims.md) |',
        '| Preflight | `work_submit_prepare`, `work_validate`, `work_handoff_prepare`, `work_reservations_preview`, `wait_notice_prepare`, `message_mentions_prepare`, `review_prepare`, `review_prepare_assessment`, `batch_prepare` | [lookup](tool-index-lookup.md) | [submission](submission.md) |',
        '| Capture & files | `work_source_capture`, `work_submit`, `attachment_add`, `attachment_list`, `attachment_read`, `attachment_read_release` | [work](tool-index-work.md), [comms](tool-index-work-comms.md) | [work](work.md) |',
        '| Handoffs | `work_handoff_prepare`, `work_handoff_offer`, `work_handoff_accept`, `work_handoff`, `work_delegate`, `work_child_accept` | [flow](tool-index-coordination-flow.md) | [handover](orchestration-handover.md) |',
        '| Waits & health | `work_wait_list`, `work_wait_record`, `wait_notice_prepare`, `wait_notice_send`, `work_health_get`, `work_health_respond` | [flow](tool-index-coordination-flow.md) | [waiters](coordinate-waiters.md) |',
        '| Recovery & ops | `work_resume`, `command_status`, `operation_get`, `operation_wait`, `work_takeover`, `work_recover`, `policy_acknowledge` | [work](tool-index-work.md), [comms](tool-index-work-comms.md) | [quick-start](quick-start.md) |',
        '| Notes & requests | `session_inbox`, `session_list`, `message_send`, `message_ack`, `history_list`, `human_request_create`, `human_request_get` | [comms](tool-index-work-comms.md) | [messages](messages-workflow.md) |',
        '| Triages & batches | `triage_overview`, `triage_orchestrate`, `triage_parallel_suggest`, `triage_outcome`, `group_membership`, `batch_prepare`, `task_complete` | [coord](tool-index-coordination.md), [batches](tool-index-coordination-batches.md) | [orchestration](orchestration.md) |',
        '| Review | `review_context`, `review_prepare_assessment`, `review_evidence_add`, `review_record`, `review_draft_save`, `finding_waive` | [review](tool-index-review.md) | [review](review.md) |',
        '| Admin & media | `project_create`, `project_workspace_bind`, `policy_get`, `diagnostics_summary`, `backup_create`, `media_round_get`, `media_suggest` | [admin](tool-index-admin.md), [media](tool-index-admin-media.md) | [admin](administration.md) |',
        '| External intake | `integration_providers`, `integration_connect`, `integration_link_create`, `integration_check_start`, `integration_status`, `external_item_get` | [intake](tool-index-work-integrations.md), [setup](tool-index-admin-integrations.md) | [intake](external-intake.md) |',
    )
    return '\n'.join([
        '# Compact MCP tool index', '',
        f'Generated deterministically from the maintained Checklist catalog ({len(entries)} tools across 4 sets).',
        '**Non-authority boundary:** grants no authority, holds no host credentials or private paths, and never replaces live discovery. Confirm via current MCP discovery before calling; omit `command_id` on new writes. See [lookup](tool-index-lookup.md), [tool sets](tool-sets.md).', '',
        '## By tool set', '', '| Set | Count | Sections |', '| --- | ---: | --- |',
        f'| Work | {cnt["Work"]} | [tickets](tool-index-work.md) ({sz["tool-index-work.md"]}), [comms/ops](tool-index-work-comms.md) ({sz["tool-index-work-comms.md"]}), [intake](tool-index-work-integrations.md) ({sz["tool-index-work-integrations.md"]}) |',
        f'| Coordination | {cnt["Coordination"]} | [Triages/Epics](tool-index-coordination.md) ({sz["tool-index-coordination.md"]}), [batches/bulk](tool-index-coordination-batches.md) ({sz["tool-index-coordination-batches.md"]}), [handoffs/waits](tool-index-coordination-flow.md) ({sz["tool-index-coordination-flow.md"]}) |',
        f'| Review | {cnt["Review"]} | [context/verdicts](tool-index-review.md) ({sz["tool-index-review.md"]}) |',
        f'| Admin | {cnt["Admin"]} | [projects/policy](tool-index-admin.md) ({sz["tool-index-admin.md"]}), [storage/backups](tool-index-admin-storage.md) ({sz["tool-index-admin-storage.md"]}), [media](tool-index-admin-media.md) ({sz["tool-index-admin-media.md"]}), [media ops](tool-index-admin-media-ops.md) ({sz["tool-index-admin-media-ops.md"]}), [integrations](tool-index-admin-integrations.md) ({sz["tool-index-admin-integrations.md"]}) |', '',
        '## By intent', '', '| Intent | Key tools | Section | Route |', '| --- | --- | --- | --- |', *intents,
    ]) + '\n'


def _render_lookup(total: int) -> str:
    return '\n'.join([
        '# Tool lookup and discovery confirmation', '',
        f'Back: [tool index]({INDEX_FILE}) · [tool sets](tool-sets.md) · [MCP usage](mcp-usage.md).',
        '**Grants no authority.** Contains no host credentials or private paths. Live MCP discovery is always authoritative.', '',
        '## Names-only hosts vs searchable hosts', '',
        f'- **Names-only host** (lazy list with bare names and no description search): read [tool index](tool-index.md) or call `service_info` once for `tool_index.sets`, open only the 1 matching section file, then inspect schemas only for the 1–3 tools you will call. Never scan all {total} schemas.',
        '- **Searchable host** (MCP tool search over names and descriptions): search by set prefix (`Work:`, `Coordination:`, `Review:`, `Admin:`) or exact name from the intent map, then inspect only the targeted schemas.', '',
        '## Worked lookups without opening every schema', '',
        '| Scenario | Names-only host path | Searchable host query | Target tools to inspect | Route |', '| --- | --- | --- | --- | --- |',
        '| Service status | `service_info` -> [work](tool-index-work.md), [storage](tool-index-admin-storage.md) | `Work: service_info` or `Admin: diagnostics` | `service_info`, `project_resolve`, `diagnostics_summary` | [diagnose](diagnose.md) |',
        '| Handoffs | Intent map -> [coord-flow](tool-index-coordination-flow.md) | `Coordination: handoff` or `delegate` | `work_handoff_prepare`, `work_handoff_offer`, `work_handoff_accept`, `work_handoff`, `work_delegate`, `work_child_accept` | [handover](orchestration-handover.md) |',
        '| Waits | Intent map -> [coord-flow](tool-index-coordination-flow.md) | `Coordination: wait` | `work_wait_list`, `work_wait_record`, `wait_notice_prepare`, `wait_notice_send` | [waiters](coordinate-waiters.md) |',
        '| Preparation tools | Intent map -> [work](tool-index-work.md), [comms](tool-index-work-comms.md), [coord-flow](tool-index-coordination-flow.md), [batches](tool-index-coordination-batches.md), [review](tool-index-review.md) | `prepare`, `preview` or `validate` | `work_submit_prepare`, `work_validate`, `work_handoff_prepare`, `work_reservations_preview`, `wait_notice_prepare`, `message_mentions_prepare`, `review_prepare`, `review_prepare_assessment`, `batch_prepare` | [submission](submission.md) |',
        '| Recovery | Intent map -> [work](tool-index-work.md), [comms](tool-index-work-comms.md), [coord-flow](tool-index-coordination-flow.md) | `Work: recovery` or `receipt` or `takeover` | `work_resume`, `command_status`, `operation_get`, `operation_wait`, `work_takeover`, `work_recover`, `policy_acknowledge` | [quick-start](quick-start.md) |', '',
        '## Confirming tools and schemas via current discovery', '',
        '1. Check live presence in current MCP discovery (`tools/list`, host search, or exact schema file) before calling any tool.',
        '2. Call `service_info` to check `tool_catalog.current`, `changed_tools`, live `tool_index`, and `worker_skill`; if `tool_catalog.current` is `false`, start a new conversation to refresh schemas.',
        '3. Read the live schema for exact optional fields, enums, and broker adaptations (`attachment_add`, `import_preview`, `import_commit`, `media_intake_preview`). Omit `command_id` on new writes; reuse it only for identical unknown-outcome retries.', '',
        '## When a capability is absent', '',
        '- **Tool omitted from discovery:** you lack that role or grant (reviewer verdicts, orchestrator `triage_orchestrate`, or broker-local `work_source_capture`/`project_workspace_bind` without workspace access). Do not guess arguments or retry.',
        '- **Refused with `HUMAN_CHANNEL_REQUIRED`, `FORBIDDEN`, or `POLICY_DENIED`:** check `agent_rule_changes=owner_only` or revoked grants; ask the owner via `human_request_create` or report the gap.',
        '- **Refused with `READ_ONLY_CLI_CHANNEL`:** use authenticated MCP rather than the read-only CLI for writes.',
        '- **Missing required route:** report the exact missing tool or refusal code and stop instead of bypassing authority.',
    ]) + '\n'


def render_files(entries: dict[str, ToolEntry]) -> dict[str, str]:
    by_sec: dict[str, list[ToolEntry]] = {fn: [] for fn, _, _, _ in SECTIONS}
    for entry in sorted(entries.values(), key=lambda item: item.name):
        by_sec[entry.section].append(entry)
    files = {INDEX_FILE: _render_hub(entries, by_sec), LOOKUP_FILE: _render_lookup(len(entries))}
    return files | {fn: _render_section(fn, ts, title, by_sec[fn]) for fn, ts, title, _ in SECTIONS}


def _check_table_drift(refs_dir: Path, entries: dict[str, ToolEntry]) -> list[str]:
    errors, seen = [], {}
    for filename, tool_set, _, _ in SECTIONS:
        path = refs_dir / filename
        if not path.is_file():
            continue
        for match in re.finditer(r'^\|\s*`([a-z0-9_]+)`\s*\|\s*([^|]+?)\s*\|', path.read_text(), re.M):
            name, sel_text = match.group(1), match.group(2).strip()
            selectors = () if sel_text == '—' else tuple(re.findall(r'`([a-z0-9_]+)`', sel_text))
            if name in seen:
                errors.append(f'{filename}: duplicate method `{name}` (also in {seen[name]})')
            seen[name] = filename
            entry = entries.get(name)
            if entry is None:
                errors.append(f'{filename}: renamed or removed method `{name}` not in catalog')
            elif entry.tool_set != tool_set or entry.section != filename:
                errors.append(f'{filename}: misclassified method `{name}` (expected {entry.section})')
            elif selectors != entry.required:
                errors.append(f'{filename}: changed required selectors for `{name}`: index={list(selectors)}, catalog={list(entry.required)}')
    return errors + [f'missing method in generated index: `{n}`' for n in sorted(set(entries) - set(seen))]


def _check_file_links(path: Path, name: str, body: str, skill_root: Path) -> list[str]:
    errors: list[str] = []
    for line, target in skill_references.markdown_links(body):
        file_part, _, anchor = target.partition('#')
        dest = (path.parent / file_part).resolve() if file_part else path.resolve()
        if not dest.is_relative_to(skill_root) or not dest.exists():
            errors.append(f'{name}:{line}: broken reference: {target}')
        elif anchor and dest.suffix == '.md' and anchor not in skill_references.markdown_anchors(dest):
            errors.append(f'{name}:{line}: broken reference anchor: {target}')
    return errors


def _check_file_privacy_and_tools(name: str, body: str, entries: dict[str, ToolEntry]) -> list[str]:
    errors = [f'{name}:{body.count(chr(10), 0, m.start()) + 1}: private identifier ({lbl})' for lbl, m in private_identifiers(body)]
    errors.extend(f'{name}:{body.count(chr(10), 0, m.start()) + 1}: private receipt path' for m in skill_references.PRIVATE_RECEIPT_PATH.finditer(body))
    col_pat = r'^\|[^|]+\|([^|]+)\|' if name == INDEX_FILE else (r'^\|(?:[^|]+\|){3}([^|]+)\|' if name == LOOKUP_FILE else None)
    if col_pat:
        for col in re.findall(col_pat, body, re.M):
            errors.extend(f'{name}: unknown tool reference `{t}`' for t in re.findall(r'`([a-z][a-z0-9_]+)`', col) if t not in entries)
    return errors


def _check_files(refs_dir: Path, names: set[str], entries: dict[str, ToolEntry]) -> list[str]:
    errors, skill_root = [], refs_dir.parent.resolve()
    hub = refs_dir / INDEX_FILE
    hub_links = set(re.findall(r'\]\(([a-z0-9-]+\.md)', hub.read_text())) if hub.is_file() else set()
    for name in sorted(names):
        path = refs_dir / name
        if not path.is_file():
            continue
        raw = path.read_bytes()
        if len(raw) > skill_references.REFERENCE_MAX_BYTES:
            errors.append(f'{name}: exceeds {skill_references.REFERENCE_MAX_BYTES} B budget ({len(raw)} B)')
        if name != INDEX_FILE and name not in hub_links:
            errors.append(f'{INDEX_FILE}: does not link split section {name}')
        body = raw.decode('utf-8')
        errors.extend(_check_file_links(path, name, body, skill_root) + _check_file_privacy_and_tools(name, body, entries))
    return errors


def verify_index(repo: Path, refs_dir: Path | None = None) -> list[str]:
    refs = (refs_dir or repo / skill_references.REFERENCES).resolve()
    entries, errors = load_catalog(repo)
    expected = render_files(entries)
    actual = {p.name for p in refs.glob('tool-index*.md')} if refs.is_dir() else set()
    errors.extend(f'unexpected stale tool-index file: {n}' for n in sorted(actual - set(expected)))
    errors.extend(f'missing generated file: {n}' for n in sorted(expected) if not (refs / n).is_file())
    errors.extend(_check_table_drift(refs, entries) + _check_files(refs, actual | set(expected), entries))
    errors.extend(f'{n}: content out of date (regenerate with scripts/generate_tool_index.py)' for n, c in sorted(expected.items()) if (refs / n).is_file() and (refs / n).read_text() != c)
    return errors


def generate_index(repo: Path, refs_dir: Path | None = None) -> dict[str, int]:
    refs = (refs_dir or repo / skill_references.REFERENCES).resolve()
    entries, errors = load_catalog(repo)
    if errors:
        raise ValueError('\n'.join(errors))
    refs.mkdir(parents=True, exist_ok=True)
    sizes: dict[str, int] = {}
    for name, content in sorted(render_files(entries).items()):
        data = content.encode('utf-8')
        if len(data) > skill_references.REFERENCE_MAX_BYTES:
            raise ValueError(f'{name}: exceeds {skill_references.REFERENCE_MAX_BYTES} B ({len(data)} B)')
        (refs / name).write_bytes(data)
        sizes[name] = len(data)
    return sizes


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--repo', type=Path, default=Path(__file__).resolve().parents[1])
    p.add_argument('--out', type=Path, default=None)
    p.add_argument('--check', action='store_true', help='verify generated files without writing')
    args = p.parse_args(argv)
    repo, refs = args.repo.resolve(), (args.out.resolve() if args.out else None)
    if not args.check:
        for name, size in generate_index(repo, refs).items():
            print(f'wrote {name} ({size} B)')
    errors = verify_index(repo, refs)
    if errors:
        print('\n'.join(errors), file=sys.stderr)
        return 1
    print('tool-index ok')
    return 0


if __name__ == '__main__':
    sys.exit(main())
