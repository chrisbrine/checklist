SELECT w.task_id::text, w.details->'handoff'->'touched_paths' AS touched_paths
FROM checklist.workflow_records w
JOIN checklist.tickets t ON t.project_id = w.project_id AND t.id = w.task_id
 AND NOT t.purged AND NOT t.trashed AND NOT t.archived
WHERE w.project_id = $1::text AND w.family = 'checkpoint' AND w.task_id IS NOT NULL
  AND jsonb_typeof(w.details->'handoff'->'touched_paths') = 'array'
ORDER BY w.created_at DESC, w.id DESC LIMIT 500
