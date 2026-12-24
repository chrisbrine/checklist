SELECT w.task_id::text, w.details->'handoff'->'touched_paths' AS touched_paths
FROM checklist.workflow_records w
WHERE w.project_id = $1::text AND w.family = 'checkpoint' AND w.task_id IS NOT NULL
  AND jsonb_typeof(w.details->'handoff'->'touched_paths') = 'array'
ORDER BY w.task_id, w.created_at, w.id LIMIT 500
