SELECT id::text, task_id::text AS task, gate, severity, state, revision::bigint, details
FROM checklist.findings
WHERE project_id = $1 AND id = ANY($2::text[])
