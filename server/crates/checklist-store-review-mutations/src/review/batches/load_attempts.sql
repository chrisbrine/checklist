SELECT id::text,
       details || jsonb_build_object('task_id', task_id, 'phase', phase, 'state', state)
FROM checklist.attempts
WHERE project_id = $1 AND id = ANY($2::text[])
