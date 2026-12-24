SELECT r.source_task_id::text,
       r.target_task_id::text,
       r.relation,
       COALESCE(r.required, false) AS required
FROM checklist.relations r
WHERE r.project_id = $1::text
  AND r.source_task_id = ANY($2::text[])
  AND r.state = 'active'
UNION ALL
SELECT r.source_task_id::text,
       r.target_task_id::text,
       r.relation,
       COALESCE(r.required, false) AS required
FROM checklist.relations r
WHERE r.project_id = $1::text
  AND r.target_task_id = ANY($2::text[])
  AND r.source_task_id <> ALL($2::text[])
  AND r.state = 'active'
LIMIT 200
