SELECT t.project_id, m.task_id::text
FROM unnest($1::text[], $2::text[]) AS t(project_id, triage_id)
CROSS JOIN LATERAL (
    SELECT task_id
    FROM checklist.triage_memberships
    WHERE project_id = t.project_id AND triage_id = t.triage_id AND exited_at IS NULL
    LIMIT 200
) m
