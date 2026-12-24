SELECT r.target_task_id::text AS related_task_id
FROM checklist.relations r
JOIN checklist.tickets t ON t.project_id = r.project_id AND t.id = r.target_task_id
 AND NOT t.purged AND NOT t.trashed AND NOT t.archived
WHERE r.project_id = $1::text AND r.source_task_id = ANY($2::text[]) AND r.state = 'active'
UNION
SELECT r.source_task_id::text AS related_task_id
FROM checklist.relations r
JOIN checklist.tickets t ON t.project_id = r.project_id AND t.id = r.source_task_id
 AND NOT t.purged AND NOT t.trashed AND NOT t.archived
WHERE r.project_id = $1::text AND r.target_task_id = ANY($2::text[]) AND r.state = 'active'
LIMIT 200
