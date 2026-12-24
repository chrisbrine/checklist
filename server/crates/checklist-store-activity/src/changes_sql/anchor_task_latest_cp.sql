SELECT id::text,
       to_char(created_at AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
       COALESCE(details->>'attempt_id', parent_id::text)
FROM checklist.workflow_records
WHERE project_id = $1
  AND family = 'checkpoint'
  AND task_id = $2
ORDER BY created_at DESC, id DESC
LIMIT 1
