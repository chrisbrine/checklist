SELECT id::text,
       details || jsonb_build_object(
           'id', id, 'revision', revision, 'task_id', task_id,
           'manifest_id', manifest_id, 'gate', gate, 'state', state
       )
FROM checklist.review_requests
WHERE project_id = $1 AND id = ANY($2::text[])
