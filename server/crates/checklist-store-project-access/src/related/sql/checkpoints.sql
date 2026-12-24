SELECT w.id::text,
       w.task_id::text,
       COALESCE(w.details->'open_issues', '[]'::jsonb) AS open_issues
FROM checklist.workflow_records w
WHERE w.project_id = $1::text
  AND w.family = 'checkpoint'
  AND w.task_id = ANY($2::text[])
ORDER BY w.task_id, w.created_at DESC, w.id DESC
LIMIT 100
