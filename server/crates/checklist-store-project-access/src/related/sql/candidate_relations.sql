SELECT r.id::text,
       r.source_task_id::text AS owner_task_id,
       'outgoing'::text AS direction,
       r.relation,
       COALESCE(r.required, false) AS required,
       t.id::text AS other_task_id,
       t.key AS other_key,
       t.title AS other_title,
       COALESCE(s.category, 'unknown') AS other_status_category
FROM checklist.relations r
JOIN checklist.tickets t
  ON t.project_id = r.project_id AND t.id = r.target_task_id
 AND NOT t.purged AND NOT t.trashed AND ($3::boolean OR NOT t.archived)
LEFT JOIN checklist.statuses s ON s.project_id = t.project_id AND s.id = t.status_id
WHERE r.project_id = $1::text
  AND r.source_task_id = ANY($2::text[])
  AND r.state = 'active'
UNION ALL
SELECT r.id::text,
       r.target_task_id::text AS owner_task_id,
       'incoming'::text AS direction,
       r.relation,
       COALESCE(r.required, false) AS required,
       t.id::text AS other_task_id,
       t.key AS other_key,
       t.title AS other_title,
       COALESCE(s.category, 'unknown') AS other_status_category
FROM checklist.relations r
JOIN checklist.tickets t
  ON t.project_id = r.project_id AND t.id = r.source_task_id
 AND NOT t.purged AND NOT t.trashed AND ($3::boolean OR NOT t.archived)
LEFT JOIN checklist.statuses s ON s.project_id = t.project_id AND s.id = t.status_id
WHERE r.project_id = $1::text
  AND r.target_task_id = ANY($2::text[])
  AND r.state = 'active'
LIMIT 200
