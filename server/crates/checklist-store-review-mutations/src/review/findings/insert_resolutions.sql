INSERT INTO checklist.workflow_records
    (id, project_id, task_id, family, revision, parent_id, state, actor, created_at, details)
SELECT u.id, $1, $2, 'finding_resolution', 1, u.parent_id, u.state, $3, statement_timestamp(), u.details
FROM unnest($4::text[], $5::text[], $6::text[], $7::jsonb[])
     AS u(id, parent_id, state, details)
