SELECT w.project_id::text, w.id::text, w.task_id::text, w.parent_id::text,
       to_char(w.created_at AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"')
FROM unnest($1::text[], $2::text[]) AS a(project_id, attempt_id)
CROSS JOIN LATERAL (
    SELECT project_id, id, task_id, parent_id, created_at
    FROM checklist.workflow_records
    WHERE project_id = a.project_id
      AND family = 'checkpoint'
      AND parent_id = a.attempt_id
    ORDER BY created_at DESC, id DESC
    LIMIT 1
) w
ORDER BY w.created_at DESC, w.id DESC
LIMIT 1
