SELECT w.id::text, w.task_id::text, w.parent_id::text AS attempt_id, w.revision::bigint,
       COALESCE(w.state, '') AS state, w.details->>'sha256' AS sha256,
       w.details->>'base_revision' AS base_revision, (w.details->>'acceptance_revision')::bigint AS acceptance_revision,
       COALESCE(w.details->'instruction_refs', '[]'::jsonb) AS instruction_refs
FROM checklist.workflow_records w
WHERE w.project_id = $1::text AND w.family = 'source_capture' AND w.task_id = ANY($2::text[])
ORDER BY w.created_at DESC, w.id DESC LIMIT 150
