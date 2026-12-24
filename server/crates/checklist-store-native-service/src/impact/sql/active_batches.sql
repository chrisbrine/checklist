SELECT b.id::text AS batch_id, b.revision::bigint AS batch_revision, b.triage_id::text,
       m.task_id::text, t.key AS task_key, COALESCE(m.snapshot->'file_scopes', '[]'::jsonb) AS file_scopes
FROM checklist.batches b
JOIN checklist.batch_members m ON m.project_id = b.project_id AND m.batch_id = b.id
JOIN checklist.tickets t ON t.project_id = m.project_id AND t.id = m.task_id
 AND NOT t.purged AND NOT t.trashed AND NOT t.archived
LEFT JOIN checklist.statuses s ON s.project_id = t.project_id AND s.id = t.status_id
WHERE b.project_id = $1::text AND b.phase = 'implementation'
  AND COALESCE(s.category, 'unknown') NOT IN ('done', 'completed', 'cancelled')
  AND NOT EXISTS (SELECT 1 FROM checklist.workflow_records w
    WHERE w.project_id = b.project_id AND w.family IN ('batch_claim', 'batch_disposition') AND w.parent_id = b.id)
  AND NOT EXISTS (SELECT 1 FROM checklist.attempts a
    WHERE a.project_id = b.project_id AND a.details ? 'batch_id' AND a.details->>'batch_id' = b.id)
ORDER BY b.created_at DESC NULLS LAST, b.id DESC, m.ordinal ASC LIMIT 200
