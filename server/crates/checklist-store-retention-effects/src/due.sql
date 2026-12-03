WITH candidates AS (
    SELECT t.id,t.updated_at,t.closed_at,t.close_activity_at,p.closed_days,p.closed_purge_enabled,
        p.done_evidence_enabled AND s.category IN ('done','completed')
          AND NOT EXISTS (SELECT FROM checklist.storage_jobs j
             WHERE (j.project_id,j.task_id)=(t.project_id,t.id) AND j.kind='ticket_object_delete'
               AND j.cause='done_evidence' AND (j.details->>'task_revision')::bigint=t.revision
               AND (j.details->>'settings_revision')::bigint=p.settings_revision) AS done_evidence,
        t.project_id
    FROM checklist.tickets t
    JOIN checklist.statuses s ON (s.project_id,s.id)=(t.project_id,t.status_id)
    JOIN checklist.projects p ON p.id=t.project_id
    WHERE t.project_id=$1 AND ($2::text IS NULL OR t.id>$2) AND ($3::text IS NULL OR t.id=$3)
      AND NOT t.purged AND t.closed_at IS NOT NULL
      AND s.category IN ('done','completed','canceled','cancelled')
)
SELECT t.id::text,t.done_evidence AND NOT due.purge AS done_evidence
FROM candidates t
CROSS JOIN LATERAL (
    SELECT t.closed_purge_enabled AND t.updated_at IS NOT NULL AND COALESCE(
      GREATEST(t.updated_at,t.close_activity_at,(
        SELECT max(e.occurred_at) FROM checklist.events e
        WHERE e.project_id=t.project_id AND e.entity_id=t.id
           AND e.kind NOT IN ('ticket_evidence_cleanup_outcome','task_purged',
                              'attachment_original_cleaned','attachment_original_missing')
           AND e.kind NOT LIKE 'archive_cleanup_%'
      ), (
        SELECT max(m.created_at) FROM checklist.messages m
        WHERE m.project_id=t.project_id AND m.task_id=t.id
      ), (
        SELECT max(a.created_at) FROM checklist.attachments a
        WHERE a.project_id=t.project_id AND a.task_id=t.id
      ), (
        SELECT max(r.linked_at) FROM checklist.object_references r
        WHERE r.project_id=t.project_id AND r.ticket_id=t.id AND r.active AND r.linked_at IS NOT NULL
      ))+(t.closed_days*interval '24 hours')<=statement_timestamp(),false) AS purge
) due
WHERE t.done_evidence OR due.purge
ORDER BY t.id LIMIT $4
