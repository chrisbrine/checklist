-- Statement 4 of MediaItemRead: current rework link for the item's decision.
SELECT CASE WHEN t.id IS NULL THEN 'worker_reason' ELSE 'ticket' END AS kind,
       t.id::text AS task_id,
       t.key::text AS task_key,
       t.title AS task_title,
       s.name AS task_status_name,
       CASE WHEN t.id IS NULL THEN r.details->>'follow_up_reason' END AS reason
FROM checklist.media_records r
LEFT JOIN checklist.tickets t
  ON (t.project_id, t.id) = (r.project_id, r.task_id)
 AND NOT t.trashed AND NOT t.purged
LEFT JOIN checklist.statuses s ON (s.project_id, s.id) = (t.project_id, t.status_id)
WHERE r.project_id = $1 AND r.family = 'media_rework_link' AND r.item_id = $2
  AND r.details->>'decision_id' = $3
  AND (t.id IS NOT NULL OR (r.task_id IS NULL AND r.state = 'worker_reason'))
ORDER BY (t.id IS NOT NULL) DESC, r.storage_order
LIMIT 1
