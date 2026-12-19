SELECT project_id::text, task_id::text
FROM (
    SELECT project_id, task_id,
           row_number() OVER (
               PARTITION BY project_id
               ORDER BY bool_or(state = 'active') DESC, max(started_at) DESC NULLS LAST
           ) AS rn
    FROM checklist.attempts
    WHERE session_id = $1 AND project_id = ANY($2::text[])
    GROUP BY project_id, task_id
) ranked
WHERE rn <= 100
