SELECT r.id::text, r.revision::bigint, r.source_task_id::text AS owner_task_id, r.relation,
       t.id::text AS other_task_id, t.key AS other_key
FROM checklist.relations r
JOIN checklist.tickets t ON t.project_id = r.project_id AND t.id = r.target_task_id
 AND NOT t.purged AND NOT t.trashed AND NOT t.archived
WHERE r.project_id = $1::text AND r.source_task_id = ANY($2::text[]) AND r.state = 'active'
UNION ALL
SELECT r.id::text, r.revision::bigint, r.target_task_id::text AS owner_task_id, r.relation,
       t.id::text AS other_task_id, t.key AS other_key
FROM checklist.relations r
JOIN checklist.tickets t ON t.project_id = r.project_id AND t.id = r.source_task_id
 AND NOT t.purged AND NOT t.trashed AND NOT t.archived
WHERE r.project_id = $1::text AND r.target_task_id = ANY($2::text[]) AND r.state = 'active'
LIMIT 200
