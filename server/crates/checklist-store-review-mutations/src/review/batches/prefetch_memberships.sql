SELECT task_id::text,
       details || jsonb_build_object('id', id, 'task_id', task_id, 'joined_at', joined_at)
FROM checklist.triage_memberships
WHERE project_id = $1 AND triage_id = $2 AND task_id = ANY($3::text[]) AND exited_at IS NULL
