INSERT INTO checklist.relations AS r
    (project_id, id, revision, source_task_id, target_task_id, relation, required, state, created_at)
SELECT $1, u.id, 1, $2, u.target, u.relation, u.required, 'active', statement_timestamp()
FROM unnest($3::text[], $4::text[], $5::text[], $6::boolean[])
     AS u(id, target, relation, required)
RETURNING r.details || jsonb_strip_nulls(jsonb_build_object(
    'id', r.id,
    'project_id', r.project_id,
    'revision', r.revision,
    'source_task_id', r.source_task_id,
    'target_task_id', CASE WHEN r.state <> 'unresolved'
                            AND r.details->>'original_target_task_id' IS NULL
                           THEN r.target_task_id END,
    'relation', r.relation,
    'required', r.required,
    'state', r.state,
    'created_at', r.created_at
))
