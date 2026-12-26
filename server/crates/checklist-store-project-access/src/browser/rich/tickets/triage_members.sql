SELECT t.id::text FROM checklist.triage_memberships m
 JOIN checklist.tickets t ON (t.project_id,t.id)=(m.project_id,m.task_id)
 JOIN checklist.statuses s ON (s.project_id,s.id)=(t.project_id,t.status_id)
 WHERE m.project_id=$1 AND m.triage_id=$2 AND m.exited_at IS NULL AND NOT t.trashed AND NOT t.purged
 ORDER BY CASE s.category WHEN 'active' THEN 0 WHEN 'review' THEN 1 WHEN 'queued' THEN 2
    WHEN 'blocked' THEN 3 WHEN 'parked' THEN 4 WHEN 'done' THEN 5 ELSE 6 END,
    t.sort_order,t.storage_order LIMIT $3 OFFSET $4
