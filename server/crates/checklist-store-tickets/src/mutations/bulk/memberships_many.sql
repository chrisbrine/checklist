SELECT task_id::text,
       jsonb_build_object('id', id, 'triage_id', triage_id, 'task_id', task_id, 'revision', revision)
FROM checklist.triage_memberships
WHERE project_id = $1 AND task_id = ANY($2::text[]) AND exited_at IS NULL
