SELECT 1 FROM checklist.attachments a JOIN checklist.objects o ON o.project_id=a.project_id
WHERE o.id=$1 AND a.id=$2 AND a.task_id=o.ticket_id AND a.mode='managed' AND NOT a.unlinked
FOR UPDATE OF a
