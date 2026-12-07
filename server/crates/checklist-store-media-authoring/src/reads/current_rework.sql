SELECT jsonb_strip_nulls(jsonb_build_object('link_id',r.id,
   'kind',CASE WHEN t.id IS NULL THEN 'worker_reason' ELSE 'ticket' END,
   'task_id',t.id,'task_key',t.key,'reason',CASE WHEN t.id IS NULL THEN r.details->>'follow_up_reason' END))
FROM checklist.media_records r LEFT JOIN checklist.tickets t
  ON (t.project_id,t.id)=(r.project_id,r.task_id) AND NOT t.trashed AND NOT t.purged
WHERE r.project_id=$1 AND r.item_id=$2 AND r.family='media_rework_link' AND r.details->>'decision_id'=$3
  AND (t.id IS NOT NULL OR (r.task_id IS NULL AND r.state='worker_reason'))
ORDER BY (t.id IS NOT NULL) DESC,r.storage_order LIMIT 1
