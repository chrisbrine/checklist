SELECT w.task_id::text, w.details->'instruction_refs' AS instruction_refs
FROM checklist.workflow_records w
WHERE w.project_id = $1::text AND w.family = 'source_capture' AND w.task_id IS NOT NULL
  AND jsonb_typeof(w.details->'instruction_refs') = 'array'
ORDER BY w.task_id, w.created_at, w.id LIMIT 500
