WITH task_groups AS (
    SELECT project_id, array_agg(task_id) AS task_ids
    FROM unnest($1::text[], $2::text[]) AS t(project_id, task_id)
    GROUP BY project_id
)
SELECT g.project_id, r.id::text
FROM task_groups g
CROSS JOIN LATERAL (
    SELECT id
    FROM checklist.human_requests
    WHERE project_id = g.project_id AND task_id = ANY(g.task_ids)
    ORDER BY created_at DESC, id DESC
    LIMIT 200
) r
