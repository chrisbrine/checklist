"""Independently rebuild the trigger-owned read models from verified rows."""

from types import SimpleNamespace

from epic_references import COMPACT_REFERENCE_TABLES
from postgres import relation
from received import verify_paired


DERIVED_READS = {
    "media_terminal_links": """
        SELECT project_id, CASE family WHEN 'media_round' THEN id ELSE round_id END AS round_id,
            task_id, '-infinity'::timestamptz AS linked_at, NULL::timestamptz AS unlinked_at,
            count(*)::integer AS ref_count
        FROM checklist.media_records
        WHERE task_id IS NOT NULL AND (family='media_round' OR (family='media_item' AND round_id IS NOT NULL))
        GROUP BY 1,2,3
    """,
    "agents_ticket_recipients": """
        SELECT project_id,sort_task AS task_id,recipient,count(*) AS copies
        FROM checklist.agents_received_rows WHERE visible AND sort_task<>''
        GROUP BY project_id,sort_task,recipient
    """,
    "agents_roster_sessions": """
        WITH scopes AS (
            SELECT project_id,session_id FROM checklist.session_projects
            UNION
            SELECT project_id,recipient FROM checklist.agents_received_rows WHERE visible
        )
        SELECT p.project_id,s.id AS session_id,'unknown' AS machine_id,false AS is_current,
               NULL::timestamptz AS verified_seen,
               jsonb_build_object('session_id',s.id,'machine_id',NULL,
                 'label',COALESCE(NULLIF(left(s.details->>'label',128),''),
                                  initcap(left(s.provider,64)) || ' · ' || left(s.id,8)),
                 'provider',left(s.provider,64),'state','fenced',
                 'last_observed_at',NULL,'observation_state','unknown') AS item
        FROM scopes p JOIN checklist.sessions s ON s.id=p.session_id
    """,
    "agents_roster_computers": """
        SELECT DISTINCT project_id,machine_id,'Computer unknown' AS label,NULL::timestamptz AS contact
        FROM checklist.agents_roster_sessions WHERE project_id<>'' AND machine_id='unknown'
    """,
    "event_fence_counters": """
        SELECT COALESCE(e.project_id,'') AS project_id,f.family,
               max(e.seq) AS max_seq,
               COALESCE(max(e.seq) FILTER (WHERE e.visibility='project'),0) AS project_max_seq,
               COALESCE(max(e.seq) FILTER (WHERE e.visibility IN ('project','owner')),0) AS owner_max_seq,
               count(*) AS event_count
        FROM checklist.events e
        CROSS JOIN LATERAL (
            SELECT ''::text COLLATE "C" AS family
            UNION ALL
            SELECT e.entity_kind COLLATE "C" WHERE e.entity_kind IS NOT NULL AND e.entity_kind<>''
        ) f
        GROUP BY 1,2
    """,
    "ticket_category_counters": """
        SELECT t.project_id,
               checklist.ticket_counter_bucket(
                   t.trashed,
                   t.archived,
                   checklist.ticket_counter_category(t.readiness, s.category)
               ) AS bucket,
               checklist.ticket_counter_category(t.readiness, s.category) AS status_category,
               count(*) AS ticket_count
        FROM checklist.tickets t
        LEFT JOIN checklist.statuses s
          ON (s.project_id, s.id) = (t.project_id, t.status_id)
        WHERE NOT t.purged
        GROUP BY 1,2,3
    """,
}


VIEW_READS = {
    "cleanup_backup_generations": """
        SELECT id,cleanup_proof_order
        FROM checklist.backup_generations
        WHERE cleanup_proof_order IS NOT NULL AND state IN ('complete')
    """,
    "operation_semantic_commits": """
        SELECT o.id AS operation_id, c.principal, c.command_id, c.state AS receipt_state, c.replay_until
        FROM checklist.operations o
        JOIN checklist.installation i ON i.incarnation=o.incarnation
        JOIN checklist.commands c ON (c.principal,c.command_id,c.incarnation,c.method) =
                                     (o.principal,o.command_id,o.incarnation,o.method)
        WHERE c.semantic_committed
          AND (c.project_id,c.digest,c.legacy_digest) IS NOT DISTINCT FROM
              (o.project_id,o.intent_digest,o.legacy_intent_digest)
    """,
    "media_deletion_journal_members": """
        WITH descriptors AS (
            SELECT job_id,section,descriptor,
                descriptor->CASE WHEN section='kept_attachments' THEN 'attachment_id' ELSE 'id' END AS member,
                descriptor->>'family' AS family
            FROM checklist.storage_job_items
            WHERE section IN ('delete_records','delete_attachments','delete_captures','kept_attachments')
              AND (descriptor->>'borrowed' IS NULL OR descriptor->>'borrowed'<>'true')
        ), sources AS (
            SELECT *, CASE WHEN section='delete_records' THEN 'media_records'
                           WHEN section='delete_captures' AND family='Hold' THEN 'storage_holds'
                           WHEN section IN ('delete_attachments','kept_attachments') THEN 'attachments' END AS relation
            FROM descriptors
        )
        SELECT job_id,section,member #>> '{}' AS id,
            CASE WHEN section='delete_records' THEN family
                 WHEN section<>'delete_captures' THEN 'attachment'
                 WHEN family='Hold' THEN 'storage_hold' ELSE 'storage_job' END AS kind,
            CASE WHEN section='kept_attachments' THEN false
                 WHEN section='delete_attachments' THEN descriptor->'task_id'='null'::jsonb
                 ELSE true END AS target,
            CASE WHEN relation IS NOT NULL THEN 'source:' || encode(sha256(convert_to(
                jsonb_build_array(relation,member)::text,'UTF8')),'hex') END AS source_id
        FROM sources
    """,
}


def verify_derived(db):
    reports = {}
    for name, expected in (DERIVED_READS | VIEW_READS).items():
        sql = f"""
            WITH reference AS ({expected}), pairs AS (
                SELECT 0 AS side,to_jsonb(actual) AS row FROM {relation(name)} actual
                UNION ALL SELECT 1,to_jsonb(reference) FROM reference
            ), numbered AS (
                SELECT side,row,row_number() OVER (PARTITION BY row::text,side) AS duplicate FROM pairs
            )
            SELECT json_build_array(side,row) FROM numbered ORDER BY row::text COLLATE "C",duplicate,side
        """
        reports[name] = verify_paired(db, sql, f"{name} derived parity differs")
    return reports


# CL-769: target-schema rules for the compact reference layout, which the reference trigger and
# the importer dual write. Its tables are verified by verify_compact_layout (their edge sets equal
# the verified epic_incoming_refs proof); the operator's rollout state starts empty.
COMPACT_RULES = SimpleNamespace(
    columns={fields[0]: frozenset(fields[1:]) for fields in map(str.split, """
epic_ref_edges source target
epic_ref_shape_keys shape target
epic_ref_shapes digest id key_strings
epic_ref_sources id shape source_id source_kind source_project_id
epic_ref_targets id target
""".strip().splitlines())},
    routes={"verify_compact_layout": set(COMPACT_REFERENCE_TABLES)},
    sequences=dict.fromkeys(("epic_ref_shapes_id_seq", "epic_ref_sources_id_seq", "epic_ref_targets_id_seq"),
                            "Identity allocator of the compact reference layout, which its proof verifies."),
    fresh_sequences={"epic_ref_validation_runs_id_seq": "Destination-only allocator for compact reference validation runs.",
                     "epic_ref_retirement_receipts_id_seq": "Destination-only allocator for L0 retirement receipts (CL-782)."},
    empty_relations=dict.fromkeys(
        "epic_ref_backfill epic_ref_layout epic_ref_retirement_receipts epic_ref_validation_diffs epic_ref_validation_runs".split(),
        "Operator rollout state of the compact reference layout starts empty."),
)
