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
), inventory AS MATERIALIZED (
    SELECT c.*, CASE
           WHEN c.physical_state='trash_pending' THEN 'removal_in_flight'
           WHEN c.physical_state='trashed' THEN 'protected_trash'
           WHEN NOT EXISTS (
               SELECT FROM checklist.tickets t
               LEFT JOIN checklist.statuses s ON (s.project_id,s.id)=(t.project_id,t.status_id)
               WHERE t.project_id=c.project_id AND t.id=c.ticket_id AND t.closed_at IS NOT NULL
                   AND (t.purged OR s.category IN ('done','completed','canceled','cancelled'))
           ) THEN 'ticket_open'
           ELSE checklist.clear_object_reason_v2(o,mark.at)
           END AS reason
    FROM candidates c JOIN checklist.objects o ON o.id=c.id CROSS JOIN mark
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
