-- Reasons are clear_object_reason_v2 evaluated for the whole candidate set in one
-- plan (CL-761): ticket checks run once per ticket, global proof state once, and each
-- object check is one indexed probe. Keep the order and meaning of each branch equal
-- to clear_object_reason_v2; the cleanup worker rechecks every item with it.
WITH mark AS MATERIALIZED (
    SELECT statement_timestamp() AS at
), candidates AS MATERIALIZED (
    SELECT o.id,o.object_version,o.revision AS object_revision,o.size,encode(o.sha256,'hex') AS sha256,o.retain_until AS due_at,
           o.kind,o.display_name,o.state AS physical_state,t.id::text AS ticket_id,
           t.revision AS ticket_revision,p.policy_revision,p.settings_revision,
           p.id::text AS project_id
    FROM checklist.projects p
    JOIN checklist.tickets t ON t.project_id=p.id
    JOIN checklist.objects o ON (o.project_id,o.ticket_id)=(t.project_id,t.id)
    WHERE p.id=$2 AND o.bucket_role='managed'
      AND o.state IN ('available','trash_pending','trashed') AND o.retain_until IS NOT NULL
      AND ($4::text IS NULL OR t.id=$4) AND ($5::text IS NULL OR o.kind=$5)
      AND ($6::timestamptz IS NULL OR o.retain_until <= $6)
    ORDER BY o.retain_until,o.id LIMIT 20001
), proof AS MATERIALIZED (
    SELECT NOT EXISTS (SELECT FROM checklist.epic_reference_fence WHERE singleton AND index_ready)
           OR EXISTS (SELECT FROM checklist.epic_unproven_sources) AS unproved
), ticket_state AS MATERIALIZED (
    SELECT t.id::text AS ticket_id,
           coalesce(t.closed_at IS NOT NULL
                    AND (t.purged OR s.category IN ('done','completed','canceled','cancelled')),false) AS closed,
           t.active_attempt_id IS NOT NULL OR t.details->>'active_verification_request_id' IS NOT NULL
           OR EXISTS (
               SELECT FROM checklist.attempts a WHERE (a.project_id,a.task_id)=(t.project_id,t.id)
                 AND a.state='active'
           ) OR EXISTS (
               SELECT FROM checklist.review_requests r WHERE (r.project_id,r.task_id)=(t.project_id,t.id)
                 AND r.state NOT IN ('pass','reject','passed','rejected','closed','canceled','cancelled',
                     'superseded','resolved','waived','returned','evidence_missing','not_run','blocked')
           ) OR EXISTS (
               SELECT FROM checklist.workflow_records w WHERE (w.project_id=t.project_id OR w.project_id IS NULL)
                 AND w.family='source_execution' AND COALESCE(w.task_id,w.details->>'task_id')=t.id
                 AND (COALESCE(w.state,w.details->>'state') IN ('queued','running','interrupted','unknown')
                      OR w.details->'process_stop_unverified'='true'::jsonb)
           ) OR EXISTS (
               SELECT FROM checklist.human_requests h WHERE (h.project_id,h.task_id)=(t.project_id,t.id)
                 AND h.state NOT IN ('answered','canceled','cancelled','superseded','resolved')
           ) AS work_pending
    FROM (SELECT DISTINCT ticket_id FROM candidates) c
    JOIN checklist.tickets t ON (t.project_id,t.id)=($2,c.ticket_id)
    LEFT JOIN checklist.statuses s ON (s.project_id,s.id)=(t.project_id,t.status_id)
), inventory AS MATERIALIZED (
    SELECT c.*, CASE
           WHEN c.physical_state='trash_pending' THEN 'removal_in_flight'
           WHEN c.physical_state='trashed' THEN 'protected_trash'
           WHEN NOT k.closed THEN 'ticket_open'
           WHEN o.state<>'available' THEN 'unavailable'
           WHEN k.work_pending THEN 'ticket_work_pending'
           WHEN o.hold OR EXISTS (
               SELECT FROM checklist.storage_holds h WHERE h.object_id=o.id AND h.state='active'
                 AND (h.expires_at IS NULL OR h.expires_at>mark.at)
           ) OR EXISTS (
               SELECT FROM checklist.object_references r
               JOIN checklist.storage_holds h ON (h.project_id,h.attachment_id)=(r.project_id,r.ref_id)
               WHERE r.object_id=o.id AND r.active AND r.ref_kind='attachment' AND h.state='active'
                 AND (h.expires_at IS NULL OR h.expires_at>mark.at)
           ) THEN 'active_hold'
           WHEN EXISTS (
               SELECT FROM checklist.transfer_grants g WHERE g.object_id=o.id AND g.method='GET'
                 AND (g.expires_at>mark.at OR EXISTS (SELECT FROM checklist.transfer_admissions a WHERE a.grant_id=g.id
                                                 AND a.finished_at IS NULL AND a.deadline>mark.at))
           ) THEN 'active_reader'
           WHEN EXISTS (
               SELECT FROM checklist.object_references r WHERE r.object_id=o.id AND r.active
                 AND NOT (r.ref_kind='object_series' AND r.representation='current'
                          AND r.ref_id=o.object_series_id::text
                          AND r.project_id IS NOT DISTINCT FROM o.project_id
                          AND r.ticket_id IS NOT DISTINCT FROM o.ticket_id)
           ) THEN 'active_reference'
           WHEN proof.unproved THEN 'reference_unproved'
           WHEN EXISTS (
               SELECT FROM (VALUES (o.id::text),(o.object_key)) named(target)
               CROSS JOIN LATERAL (
                   SELECT e.source_kind, e.source_id
                   FROM checklist.epic_refs_to_values(named.target) e
                   UNION ALL
                   SELECT e.source_kind, e.source_id
                   FROM (SELECT d.target::text AS target
                         FROM (SELECT t.id, t.target FROM checklist.epic_ref_targets t WHERE t.target=named.target OFFSET 0) d
                         WHERE EXISTS (SELECT 1 FROM checklist.epic_ref_shape_keys h WHERE h.target=d.id) LIMIT 1) sk
                   CROSS JOIN LATERAL checklist.epic_refs_to_keys_if_any(sk.target) e
               ) e
               WHERE e.source_kind='record' AND e.source_id<>checklist.epic_reference_source_id('objects','record',jsonb_build_object('id',o.id))
                 AND NOT EXISTS (
                     SELECT FROM checklist.storage_holds h WHERE h.object_id=o.id
                       AND e.source_id=checklist.epic_reference_source_id('storage_holds','record',to_jsonb(h))
                 )
                 AND NOT EXISTS (
                     SELECT FROM checklist.object_references r WHERE r.object_id=o.id
                       AND ((r.ref_kind='object_series' AND r.representation='current'
                             AND r.ref_id=o.object_series_id::text
                             AND r.project_id IS NOT DISTINCT FROM o.project_id
                             AND r.ticket_id IS NOT DISTINCT FROM o.ticket_id) OR NOT r.active)
                       AND e.source_id=checklist.epic_reference_source_id('object_references','record',to_jsonb(r))
                 )
           ) THEN 'retained_reference'
           WHEN o.retain_until>mark.at THEN 'not_due'
           WHEN NOT EXISTS (
               -- OFFSET 0 keeps one index probe per object. Without it PostgreSQL 19 may
               -- hash every cleanup generation's backup proof rows in memory.
               SELECT FROM checklist.backup_objects b JOIN checklist.cleanup_backup_generations g ON g.id=b.backup_id
               JOIN checklist.backup_generations generation ON generation.id=g.id
               JOIN checklist.objects m ON m.id=generation.manifest_object
               WHERE b.object_id=o.id AND (b.size,b.sha256)=(o.size,o.sha256)
                 AND b.provider_version IS NULL AND m.bucket_role='operator_recovery'
                 AND m.state='available' AND m.sha256=generation.manifest_sha256
               OFFSET 0
           ) AND NOT checklist.object_sealed_backup_exists(o.id,o.size,o.sha256) THEN 'backup_required'
           END AS reason
    FROM candidates c JOIN checklist.objects o ON o.id=c.id JOIN ticket_state k ON k.ticket_id=c.ticket_id
    CROSS JOIN mark CROSS JOIN proof
    WHERE (SELECT count(*) FROM candidates)<=20000
), sealed AS (
    SELECT coalesce(jsonb_agg((to_jsonb(i)-'physical_state') || jsonb_build_object('state',
           CASE WHEN i.physical_state='trash_pending' THEN 'trash_pending'
                WHEN i.physical_state='trashed' THEN 'trashed'
                WHEN i.reason IS NULL THEN 'eligible'
                WHEN i.reason='not_due' THEN 'future'
                ELSE 'held' END) ORDER BY i.due_at,i.id), '[]'::jsonb) AS doc,
           coalesce(sum(i.size),0)::bigint AS bytes
    FROM inventory i
)
INSERT INTO checklist.clear_schedules
    (id,project_id,scope_digest,query_digest,item_count,logical_bytes,created_at,expires_at,manifest,manifest_digest)
SELECT $1,$2,$3,$7,jsonb_array_length(doc),bytes,mark.at,mark.at+interval '30 minutes',doc,
       sha256(convert_to(jsonb_build_array($1::uuid,$2::text,encode($3::bytea,'hex'),encode($7::bytea,'hex'),bytes,
                                  extract(epoch FROM mark.at),doc)::text,'UTF8'))
FROM sealed CROSS JOIN mark WHERE (SELECT count(*) FROM candidates)<=20000
RETURNING id,project_id::text,item_count,logical_bytes::bigint,expires_at,encode(manifest_digest,'hex') AS digest
