"""Read the pristine destination schema, application rows and authority."""

import hashlib
from itertools import groupby, zip_longest
import re

from derived import COMPACT_RULES, DERIVED_READS, VIEW_READS, verify_derived
from evidence import canonical, decode, exact, require
from move_limits import LIMITS
from postgres import literal, relation
from received import verify_received
from record_contract import wire_integer

CUTOVER_SQL = """
SELECT json_build_object(
    'server',i.server_id,'incarnation',i.incarnation,'mode',i.admission_mode,
    'source_snapshot',encode(b.source_snapshot_id,'hex'),'source_fence',b.source_fence_id,
    'target_incarnation',b.target_incarnation,'promoted',b.promoted_at IS NOT NULL,
    'semantic_write_seen',b.semantic_write_seen,'external_effect_admitted',b.external_effect_admitted,
    'uncertain',EXISTS(SELECT FROM checklist.deliveries WHERE external_outcome='unknown')
                OR EXISTS(SELECT FROM checklist.operations WHERE outcome_unknown)
                OR EXISTS(SELECT FROM checklist.worker_jobs WHERE state IN ('ready','leased')),
    'sealed', m.singleton IS NOT NULL,
    'manifest_sha256',encode(m.manifest_digest,'hex'),
    'fence_sha256',encode(m.source_fence_digest,'hex'),
    'build',encode(m.target_build,'hex'),
    'move_snapshot',encode(m.source_snapshot,'hex'),
    'projected',encode(m.projected_digest,'hex'),
    'approved',m.approved_evidence IS NOT NULL,
    'namespace_verified',m.namespace_verified,
    'verification_run',v.details->>'run_id',
    'verifier_build',v.details->>'verifier_build',
    'namespace_sha256',encode(sha256(uuid_send(m.namespace_token)),'hex')
)
FROM checklist.installation i LEFT JOIN checklist.promotion_boundary b ON b.target_incarnation=i.incarnation
LEFT JOIN checklist.move_import m ON m.target_incarnation=i.incarnation
LEFT JOIN checklist.internal_receipts v ON v.id='move-independent-verification' AND v.family='move_verification'
"""


def read_cutover(db, destination):
    row = db.one(CUTOVER_SQL)
    require(row["server"] == destination["server"] and row["incarnation"] == destination["incarnation"],
            "disposable target identity differs")
    return row


def verify_authority(db, max_source, generated_orders):
    counts = db.one("""
        SELECT json_build_object(
            'live_sessions', (SELECT count(*) FROM checklist.sessions WHERE state<>'fenced'),
            'live_session_projects', (SELECT count(*) FROM checklist.session_projects WHERE status<>'fenced'),
            'active_attempts', (SELECT count(*) FROM checklist.attempts WHERE state='active'),
            'deliverable', (SELECT count(*) FROM checklist.deliveries WHERE state<>'quarantined'),
            'default_events', (SELECT count(*) FROM checklist.events_default),
            'retired_epics',(SELECT count(*) FROM checklist.retired_epic_targets),
            'invalid_epic_fence',(SELECT count(*) FROM checklist.epic_reference_fence WHERE NOT index_ready),
            'invalid_removal_fence',(SELECT count(*) FROM checklist.store_removal_fence WHERE epoch<>0))
    """)
    require(db.one("SELECT json_build_array((SELECT count(*) FROM checklist.store_removal_fence),"
                   "(SELECT count(*) FROM checklist.epic_reference_fence))") == [1, 1],
            "missing initial proof fence")
    require(not any(counts.values()), "unexpected authority, work, proof or default event rows")
    verify_empty_state(db)
    allocator = db.one("SELECT json_build_array(last_value::text,is_called) FROM checklist.record_storage_order")
    number, used = allocator
    max_order = max(0, max_source)
    if generated_orders:
        require(used is True and exact(wire_integer(number), max(generated_orders)) and min(generated_orders) == max_order + 1
                and exact(len(generated_orders), wire_integer(number) - max_order), "generated storage allocator differs")
    else:
        require(used is False and exact(number, str(max_order + 1)), "record storage allocator differs")
    return counts


def verify_empty_state(db, *, except_tables=()):
    tables = sorted(EMPTY_RELATIONS.keys() - set(except_tables))
    predicates = ", ".join(f"EXISTS (SELECT FROM {relation(table)})" for table in tables)
    observed = db.one(f"SELECT json_build_array({predicates})")
    require(len(observed) == len(tables), "empty target comparison is missing relations")
    present = [table for table, found in zip(tables, observed) if found is not False]
    require(not present, "unexpected destination-only rows: " + ", ".join(present))
    for name in FRESH_SEQUENCES:
        state = db.one(f"SELECT json_build_array(last_value::text,is_called) FROM {relation(name)}")
        require(exact(state, ["1", False]), f"destination allocator is not pristine: {name}")


def verify_no_measurement_checkpoints(db):
    require(db.one("SELECT to_jsonb(NOT EXISTS (SELECT FROM checklist.internal_receipts "
                   "WHERE family='move_measurement'))") is True, "fresh import contains a saved measurement")


def verify_payloads(db, referenced):
    rows = db.rows("""
        SELECT json_build_array(p.id,p.bytes,p.part_count,encode(p.sha256,'hex'),f.ordinal,encode(f.data,'hex'))
        FROM checklist.payloads p LEFT JOIN checklist.payload_parts f ON p.id=f.payload_id
        ORDER BY p.id, f.ordinal
    """)
    count, total, largest = 0, 0, 0
    observed = set()
    for ident, parts in groupby(rows, key=lambda row: row[0]):
        require(ident in referenced, "unreferenced imported payload")
        observed.add(ident)
        digest = hashlib.sha256()
        seen, bytes_ = 0, 0
        for _id, size, declared, expected, ordinal, data in parts:
            if ordinal is not None:
                require(exact(ordinal, seen), "payload part order differs")
                chunk = bytes.fromhex(data)
                require(len(chunk) == min(LIMITS["payload_part_bytes"], size - bytes_), "payload part size differs")
                digest.update(chunk)
                seen += 1
                bytes_ += len(chunk)
                largest = max(largest, len(chunk))
        require(exact((size, declared, expected), (bytes_, seen, digest.hexdigest())),
                "ordered payload bytes or digest differs")
        count += 1
        total += bytes_
    require(observed == referenced, "missing referenced imported payload")
    return {"payloads": count, "bytes": str(total), "largest_part": str(largest)}


# These read the rows used by the four application surfaces with their ordered
# joins and filters. The source side uses SQLite expectations built without
# PostgreSQL, including scoped source order and the required authority fence.
def verify_application(db, ledger):
    reports = {"agents_received": verify_received(db)} | verify_derived(db)
    for name, target_sql, expected_sql in APPLICATION_READS:
        digest = hashlib.sha256()
        expected = (decode(row) for row, in ledger.db.execute(expected_sql))
        count = 0
        for seen, wanted in zip_longest(db.rows(target_sql), expected):
            require(seen is not None and exact(seen, wanted), f"{name} query parity differs")
            digest.update(canonical(seen) + b"\n")
            count += 1
        reports[name] = {"rows": count, "sha256": digest.hexdigest()}
    return reports


OVERVIEW_SOURCE = """
     FROM expected h JOIN expected p ON p.kind='projects'
          AND p.key=json_array(h.fields->>'$.project_id')
     LEFT JOIN expected t ON t.kind='tickets'
          AND t.key=json_array(h.fields->>'$.project_id',h.fields->>'$.task_id')
     WHERE h.kind='human_requests' AND h.fields->>'$.state'
           NOT IN ('answered','canceled','cancelled','superseded','resolved')
     ORDER BY CAST(h.fields->>'$.storage_order' AS INTEGER)
"""


APPLICATION_READS = [
    ("overview_requests", """
     SELECT json_build_array(h.project_id,h.id,COALESCE(t.key,''),p.name)
     FROM checklist.human_requests h JOIN checklist.projects p ON p.id=h.project_id
     LEFT JOIN checklist.tickets t ON (t.project_id,t.id)=(h.project_id,h.task_id)
     WHERE h.state NOT IN ('answered','canceled','cancelled','superseded','resolved')
     ORDER BY h.storage_order
     """, """
     SELECT json_array(h.fields->>'$.project_id',h.fields->>'$.id',COALESCE(t.fields->>'$.key',''),p.fields->>'$.name')
     """ + OVERVIEW_SOURCE),
    ("ticket_facets", """
     WITH members AS (
       SELECT t.project_id,t.id,t.status_id FROM checklist.tickets t
       LEFT JOIN checklist.statuses s ON (s.project_id,s.id)=(t.project_id,t.status_id)
       WHERE NOT (t.purged OR t.trashed OR t.archived)
         AND COALESCE(s.category,'') NOT IN ('done','completed','canceled','cancelled')
     ), counts AS (
       SELECT project_id,'status' AS facet,status_id AS value,count(*) AS n FROM members GROUP BY project_id,status_id
       UNION ALL
       SELECT m.project_id,'tag',x.tag_id,count(*) FROM members m
       JOIN checklist.ticket_tags x ON (x.project_id,x.ticket_id)=(m.project_id,m.id)
       GROUP BY m.project_id,x.tag_id
     )
     SELECT json_build_array(project_id,facet,value,n) FROM counts
     ORDER BY project_id COLLATE "C",facet COLLATE "C",value COLLATE "C" NULLS FIRST
     """, """
     WITH members AS (
       SELECT t.fields->>'$.project_id' AS project, t.fields->>'$.id' AS id,
              t.fields->>'$.status_id' AS status FROM expected t
       LEFT JOIN expected s ON s.kind='statuses' AND s.key=json_array(t.fields->>'$.project_id',t.fields->>'$.status_id')
       WHERE t.kind='tickets' AND NOT ((t.fields->>'$.purged') OR (t.fields->>'$.trashed') OR (t.fields->>'$.archived'))
         AND COALESCE(s.fields->>'$.category','') NOT IN ('done','completed','canceled','cancelled')
     ), counts AS (
       SELECT project,'status' AS facet,status AS value,count(*) AS n FROM members GROUP BY project,status
       UNION ALL
       SELECT m.project,'tag',x.fields->>'$.tag_id',count(*) FROM members m
       JOIN expected x ON x.kind='ticket_tags' AND x.fields->>'$.project_id'=m.project AND x.fields->>'$.ticket_id'=m.id
       GROUP BY m.project,x.fields->>'$.tag_id'
     )
     SELECT json_array(project,facet,value,n) FROM counts ORDER BY project,facet,value
     """),
    ("inbox_projection", """
     SELECT json_build_array(p.session_id,p.inbox_ordinal,p.project_id,d.id,d.external_outcome)
     FROM checklist.session_projects p LEFT JOIN checklist.deliveries d
       ON (d.recipient_session_id,d.project_id)=(p.session_id,p.project_id)
     WHERE p.status='fenced' AND (d.id IS NULL OR d.state='quarantined')
     ORDER BY p.session_id COLLATE "C",p.inbox_ordinal,d.storage_order NULLS FIRST
     """, """
     WITH projects AS (
       SELECT fields->>'$.session_id' AS session, fields->>'$.project_id' AS project,
              fields->>'$.inbox_ordinal' AS ordinal FROM expected WHERE kind='session_projects'
     ), deliveries AS (
       SELECT fields->>'$.recipient_session_id' AS session, fields->>'$.project_id' AS project,
              fields->>'$.id' AS id, fields->>'$.external_outcome' AS outcome,
              CAST(fields->>'$.storage_order' AS INTEGER) AS ordinal FROM expected WHERE kind='deliveries'
     )
     SELECT json_array(p.session,p.ordinal,p.project,d.id,d.outcome) FROM projects p
     LEFT JOIN deliveries d USING(session,project) ORDER BY p.session,p.ordinal,d.ordinal
     """),
    ("command_replay", """
     SELECT json_build_array(c.principal,c.command_id,c.legacy_digest,c.state,c.semantic_committed::int,
        c.receipt_kind,CASE WHEN c.state='expired' THEN 'expired' WHEN c.state='accepted' THEN 'pending'
                           WHEN c.result IS NOT NULL OR c.payload_id IS NOT NULL THEN 'stored' ELSE 'missing' END)
     FROM checklist.commands c JOIN checklist.legacy_command_ids l ON l.command_id=c.command_id::uuid
     ORDER BY c.principal COLLATE "C",c.command_id COLLATE "C"
     """, """
     SELECT json_array(fields->>'$.principal',fields->>'$.command_id',fields->>'$.legacy_digest',
       fields->>'$.state',fields->>'$.semantic_committed',fields->>'$.receipt_kind',
       CASE fields->>'$.state' WHEN 'expired' THEN 'expired' WHEN 'accepted' THEN 'pending'
            ELSE CASE WHEN fields->>'$._body'='74234e98afe7498fb5daf1f36ac2d78acc339464f950703b8c019892f982b90b'
                      THEN 'missing' ELSE 'stored' END END)
     FROM expected WHERE kind='commands' ORDER BY fields->>'$.principal',fields->>'$.command_id'
     """),
]


# Explicit inventory for the target tables participating in the move. Every
# row returned by Ledger is checked for unhandled cells. Other routes use
# explicit projections for the journal, allocator, objects and proof fences.
SCHEMA_COLUMNS = {fields[0]: frozenset(fields[1:]) for fields in map(str.split, """
agents_received_rows message_id project_id receipt recipient sort_id sort_task sort_time visible
agents_roster_computers contact label machine_id project_id
agents_roster_sessions is_current item machine_id project_id session_id verified_seen
agents_ticket_recipients copies project_id recipient task_id
attachments artifact_id availability created_at details id keep_original mode name project_id revision sha256 size task_id unlinked
attempts authority_epoch authority_incarnation authorization_generation details ended_at gate health_progress_at id manifest_id parent_attempt_id phase policy_revision principal project_id return_triage_id review_request_id revision session_id started_at state task_id token_epoch token_verifier
backup_generations applied_event_head base_backup_name cleanup_proof_order completed_at created_at details end_lsn id logical_bytes manifest_object manifest_role manifest_sha256 object_count object_manifest_digest parent_backup_id pinned receipt_command_id receipt_principal retirement revision state storage_format upgrade_protection verified_at
batch_members batch_id expected_revision ordinal project_id snapshot task_id
batches created_at details digest id phase policy_revision project_id revision triage_id triage_revision
cleanup_previews applied_job_id created_at details expires_at historical id payload_id plan_fingerprint preview_id project_id revision settings_revision task_id task_revision
commands admitted_at command_id digest incarnation legacy_digest media_redaction_job_id method outcome_code payload_id principal project_id protected_refcount receipt_kind replay_until result semantic_committed state terminal_at write_xid
conversation_participants conversation_id generation project_id session_id
conversations created_at details id owner_participant project_id revision
deliveries acknowledged_at created_at deduplication_ref details external_outcome hook_state id message_id project_id provider_effect_id push_state recipient_attempt_id recipient_generation recipient_role recipient_session_id revision state storage_order updated_at
direction_dispositions actor attempt_id created_at details direction_id disposition id project_id revision task_id
epic_reference_fence index_ready singleton
epic_unproven_sources reason source_id source_kind source_project_id
epics archived created_at details id key name project_id revision storage_order updated_at
event_fence_counters event_count family max_seq owner_max_seq project_id project_max_seq
event_ids id occurred_at seq
events actor entity_id entity_kind entity_revision id kind occurred_at owner_proof_id payload project_id seq visibility visibility_key
findings created_at details first_review_id gate id latest_resolution_id project_id revision severity state task_id
handoffs accepted_attempt_id created_at details from_attempt_id id project_id revision state target_domain target_generation target_session_id task_id
historical_file_scopes attempt_id canonical_path declared_path ordinal permission project_id
human_requests blocking created_at details form form_revision id owner_snoozed project_id requester_generation requester_kind requester_label requester_session_id revision state storage_order target_attachment_id target_digest target_manifest_id task_id updated_at
import_records details id import_receipt_id payload_id project_id receipt_family revision source_digest source_family source_id source_namespace
installation admission_mode authority_epoch backup_keep_count codex_desktop_activated_at event_floor event_head event_window_epoch incarnation integration_check_interval_hours integration_settings_revision server_id singleton
internal_receipts created_at details family id payload_id project_id revision state subject_id
legacy_command_ids command_id
manifest_contributors execution_domain manifest_id ordinal principal project_id session_id snapshot
manifests acceptance_revision attempt_id created_at details digest id payload_id policy_revision project_id revision task_id
media_records authored_at details family id item_id origin owner_proof_id payload_id project_id revision round_id state storage_order task_id type_id
media_terminal_links linked_at project_id ref_count round_id task_id unlinked_at
messages audience author author_kind author_session_id body content_source conversation_id created_at details effective_audience epic_id id kind origin owner_proof_id pickup_pending project_id reply_to requires_action revision storage_order task_id triage_id
move_import approved_evidence bucket manifest_digest namespace_token namespace_verified object_namespace projected_digest reserved_bytes singleton source_capture_manifest source_fence source_fence_digest source_incarnation source_snapshot staging_budget target_build target_incarnation
move_import_objects bytes digest object_key upload_id verified
move_import_parts bytes digest object_key path row_count
move_import_rows identity line ordinal part source_order
object_references active linked_at object_id project_id ref_id ref_kind representation ticket_id
objects bucket bucket_role created_at display_name hold id kind object_key object_series_id object_version project_id provider_version retain_until revision sha256 size state ticket_id trash_expires_at trash_key trash_provider_version trashed_at updated_at
operations captured_removal_epoch command_id created_at error_command_id error_receipt_kind first_terminal grant_generation id incarnation intent intent_digest intent_payload_id interruption_code interruption_replay_until legacy_intent_digest method outcome_unknown principal project_id recoverable removal_scope revision started_at state terminal_at write_xid
orchestrator_head confirmation_seq current_designation_id grant_id last_revocation_seq revision singleton
payload_parts data ordinal payload_id
payloads bytes id part_count sha256
project_cleanup_heads first_receipt_id pass_results planning project_id
project_removal_fences epoch project_id
project_revisions created_at details family id payload_id project_id revision version
project_work_fences project_id
projects agent_rule_changes archived closed_days closed_purge_enabled context_revision created_at details done_evidence_enabled id key_prefix name next_epic_number next_ticket_number next_triage_number policy_revision revision settings_revision storage_order taxonomy_revision updated_at
promotion_boundary external_effect_admitted promoted_at semantic_write_seen singleton source_fence_id source_snapshot_id target_incarnation
recipient_targets details expires_at generation id issued_at profile_id project_id revision session_id source_principal source_scope
relations created_at details id project_id relation required revision source_task_id state target_task_id
request_responses created_at form_revision id origin payload project_id proof_id request_id revision
retired_epic_targets target
review_requests closed_at created_at details gate id manifest_id prior_request_id project_id revision state task_id
reviews actor created_at details gate id manifest_id project_id review_request_id revision supersedes_verdict_id task_id verdict
session_projects generation inbox_ordinal project_id session_id status workspace_id
sessions authorization_generation conversation_proof_location details ended_at id last_seen machine_id native_conversation_id native_installation native_subagent_id parent_session_id principal provider reported_conversation_uuid reported_uuid_collision revision state
statuses category color id name project_id retired revision sort_order storage_order updated_at
storage_holds attachment_id details expires_at id kind object_id owner_reference_id project_id revision state
storage_job_descriptor_pages first_item item_count job_id last_backup_proof_order legacy_backup_seen_rowid legacy_copy_retry_consumed page_generation page_id project_id
storage_job_items descriptor job_id object_id ordinal reason reference_match section sha256 size state
storage_jobs cause cleared_bytes completed_at created_at descriptor_page_generation details id item_count kind last_backup_proof_order last_error_code legacy_backup_seen_rowid legacy_copy_retry_consumed legacy_payload_id media_round_id parent_command_id parent_principal processed_count project_id retained_bytes revision round_family selected_bytes state storage_order summary task_id updated_at
store_removal_fence epoch singleton
tags color id name project_id retired revision sort_order storage_order
ticket_category_counters bucket project_id status_category ticket_count
ticket_tags project_id tag_id ticket_id
tickets active_attempt_id archived assigned_owner assigned_session_id brief close_activity_at closed_at created_at current_manifest_id details epic_id health_due_at id key kind priority project_id purged purged_at readiness revision sort_order status_id storage_order title trashed updated_at
triage_memberships actor details exit_id exit_reason exited_at id joined_at project_id revision task_id triage_id
triage_orchestrations authorization_generation details ended_at id prior_id project_id revision session_id started_at state triage_id
triages archived created_at details id key name project_id revision storage_order updated_at
workflow_records actor created_at details family id parent_id payload_id project_id revision state task_id
""".strip().splitlines())} | COMPACT_RULES.columns


FRESH_SEQUENCES = {
    "cleanup_backup_proof_order": "Destination-only allocator for fresh cleanup proofs.",
    "roster_machine_host_history_id_seq": "Destination-only allocator for machine host reports.",
} | COMPACT_RULES.fresh_sequences

EMPTY_RELATIONS = {
    "agents_scope_revision": "Destination-local cursor revisions begin at the empty frontier.",
    "event_partition_retirement_approvals": "Partition retirement approval belongs to this installation.",
    "ticket_search_grams": "Unused derived index starts empty.",
} | COMPACT_RULES.empty_relations
for reason, names in (
    ("Fresh native identity and authority only.", """
        auth_challenges auth_enrollments auth_tokens identity_broker_sessions identity_challenge_bindings
        identity_browser_read_holds identity_browser_readers identity_machines identity_owner_recoveries
        identity_owner_state identity_token_families identity_workspace_capabilities issuer_bindings issuer_keys
        legacy_principal_bindings native_conversations orchestrator_designations owner_proofs project_grants workspace_grants"""),
    ("Owner-approved workspace and local file references are bound to the destination.", "owner_file_references owner_workspaces"),
    ("Destination workers supply roster role statements after enrollment.", "roster_attempt_roles roster_orchestration_roles roster_session_roles"),
    ("Destination machine enrollment supplies host records and capability history.", """
        machine_capability_history roster_host_history roster_machine_host_history roster_physical_hosts"""),
    ("Operational state starts empty. Retained semantics use the typed history tables.", """
        backup_capture_barriers backup_capture_locators backup_generation_deltas backup_object_pins backup_objects external_items
        backup_retention_confirmations backup_sealed_objects clear_schedule_items clear_schedules delivery_effect_attempts integration_actions
        integration_check_run_observers integration_check_runs integration_connections integration_links media_terminal_grant_changes media_terminal_grant_epoch object_removal_intents portable_export_items portable_exports
        query_snapshots reservation_path_prefixes reservation_storage reservations retention_record_proofs transfer_admissions transfer_grants uploads worker_jobs"""),
):
    EMPTY_RELATIONS.update(dict.fromkeys(names.split(), reason))
RELATION_EXCLUSIONS = FRESH_SEQUENCES | EMPTY_RELATIONS

SPECIAL_RELATIONS = {"events_default": "Default event partition is required empty.",
                     "record_storage_order": "Storage frontier checked against source ordinals."} | COMPACT_RULES.sequences
SPECIAL_KINDS = dict.fromkeys(VIEW_READS, "v") | dict.fromkeys(FRESH_SEQUENCES | COMPACT_RULES.sequences, "S") | {
    "events": "p", "record_storage_order": "S",
}

NON_LEDGER_ROUTES = {
    "verify_derived": set(DERIVED_READS),
    "verify_received": {"agents_received_rows"},
    "verify_journal": {"installation", "move_import", "move_import_parts", "promotion_boundary"},
    "Streams": {"move_import_rows"},
    "verify_garage": {"move_import_objects", "objects", "object_references"},
    "verify_payloads": {"payload_parts", "payloads"},
    "verify_authority": {"epic_reference_fence", "retired_epic_targets", "store_removal_fence"},
} | COMPACT_RULES.routes

SCHEMA_SQL = """
SELECT json_build_array(c.relname,c.relkind,a.attname,
    CASE WHEN base_ns.nspname='checklist' THEN base.relname WHEN base.oid IS NOT NULL THEN '<outside checklist>' END)
FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
LEFT JOIN pg_catalog.pg_inherits i ON i.inhrelid=c.oid
LEFT JOIN pg_catalog.pg_class base ON base.oid=i.inhparent
LEFT JOIN pg_catalog.pg_namespace base_ns ON base_ns.oid=base.relnamespace
LEFT JOIN pg_catalog.pg_attribute a ON a.attrelid=c.oid AND a.attnum>0 AND NOT a.attisdropped
WHERE n.nspname='checklist' AND c.relkind IN ('r','p','v','m','f','S')
"""


def schema_relations(db):
    actual = {}
    for name, kind, column, parent in db.rows(SCHEMA_SQL):
        found_kind, found_parent, columns = actual.setdefault(name, (kind, parent, set()))
        require((found_kind, found_parent) == (kind, parent), "ambiguous target relation inheritance")
        if column is not None:
            columns.add(column)
    return actual


def verify_schema(db, ledger_tables):
    unmatched = ledger_tables.union(*NON_LEDGER_ROUTES.values()).symmetric_difference(SCHEMA_COLUMNS)
    require(not unmatched, "target relation has no comparison route: " + ", ".join(sorted(unmatched)))
    check_schema(schema_relations(db))


def check_schema(actual):
    declared = SCHEMA_COLUMNS.keys() | RELATION_EXCLUSIONS.keys() | SPECIAL_RELATIONS.keys() | VIEW_READS.keys()
    drift = declared - actual.keys()
    for name, (kind, parent, columns) in actual.items():
        if parent == "events" and kind == "r" and (name == "events_default"
                or re.fullmatch(r"events_[0-9]{4}_(0[1-9]|1[0-2])", name)):
            expected_columns = SCHEMA_COLUMNS["events"]
        else:
            expected_kind = SPECIAL_KINDS.get(name, "r")
            if name not in declared or parent is not None or kind != expected_kind or name == "events_default":
                drift.add(name)
                continue
            expected_columns = SCHEMA_COLUMNS.get(name, columns)
        drift.update(f"{name}.{column}" for column in columns ^ expected_columns)
    require(not drift, "target schema requires a comparison rule: " + ", ".join(sorted(drift)))


def verify_empty_destination(db, destination):
    actual = schema_relations(db)
    check_schema(actual)
    seeds = {
        "installation": f"server_id={literal(destination['server'])}::uuid AND "
                        f"incarnation={literal(destination['incarnation'])}::uuid AND "
                        "admission_mode='importing' AND event_head=0 AND event_floor=0 AND event_window_epoch=0"
                        " AND authority_epoch=1 AND backup_keep_count=2 AND codex_desktop_activated_at IS NULL AND integration_check_interval_hours=48 AND integration_settings_revision=1",
        "epic_reference_fence": "singleton AND index_ready",
        "store_removal_fence": "singleton AND epoch=0",
    }
    checks = []
    for name, (kind, parent, _) in actual.items():
        if parent is not None or kind == "v":
            continue
        table = relation(name)
        if kind == "S":
            residue = f"(SELECT last_value<>1 OR is_called FROM {table})"
        elif name in seeds:
            residue = f"(SELECT count(*)<>1 OR NOT coalesce(bool_and({seeds[name]}),false) FROM {table})"
        else:
            residue = f"EXISTS (SELECT FROM {table})"
        checks.append(f"SELECT {literal(name)} AS name WHERE {residue}")
    rows = list(db.rows("SELECT to_jsonb(name) FROM (" + " UNION ALL ".join(checks) + ") AS residue ORDER BY name"))
    require(not rows, "destination is not freshly initialized: " + ", ".join(rows))
