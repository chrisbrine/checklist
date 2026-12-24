SELECT w.task_id::text, COALESCE(w.details->'handoff'->'touched_paths', '[]'::jsonb) AS touched_paths
FROM checklist.workflow_records w
WHERE w.project_id = $1::text AND w.family = 'checkpoint' AND w.task_id = ANY($2::text[])
ORDER BY w.created_at DESC, w.id DESC LIMIT 150
