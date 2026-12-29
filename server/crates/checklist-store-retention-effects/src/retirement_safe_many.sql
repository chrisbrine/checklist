SELECT 'claim'::text AS kind, task_id::text AS task_id
FROM checklist.attempts
WHERE project_id = $1 AND task_id = ANY($2::text[]) AND state = 'active'
UNION ALL
SELECT 'claim'::text, task_id::text
FROM checklist.review_requests
WHERE project_id = $1 AND task_id = ANY($2::text[])
  AND state IN ('claimed', 'active', 'human_pending')
UNION ALL
SELECT 'source'::text, COALESCE(task_id, details->>'task_id')::text
FROM checklist.workflow_records
WHERE project_id = $1 AND family = 'source_execution'
  AND COALESCE(task_id, details->>'task_id') = ANY($2::text[])
  AND (COALESCE(state, details->>'state') IN ('queued', 'running', 'interrupted')
       OR details->'process_stop_unverified' = 'true'::jsonb)
UNION ALL
SELECT 'source'::text, COALESCE(task_id, details->>'task_id')::text
FROM checklist.workflow_records
WHERE project_id IS NULL AND family = 'source_execution'
  AND COALESCE(task_id, details->>'task_id') = ANY($2::text[])
  AND (COALESCE(state, details->>'state') IN ('queued', 'running', 'interrupted')
       OR details->'process_stop_unverified' = 'true'::jsonb)
