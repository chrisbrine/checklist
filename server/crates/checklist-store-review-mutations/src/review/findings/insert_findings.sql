INSERT INTO checklist.findings
    (project_id, id, revision, task_id, gate, severity, state, first_review_id, created_at, details)
SELECT $1, u.id, 1, $2, $3, u.severity, 'open', $4, statement_timestamp(), u.details
FROM unnest($5::text[], $6::text[], $7::jsonb[])
     AS u(id, severity, details)
RETURNING id::text, task_id::text AS task, gate, severity, state, revision::bigint, details
