SELECT a.id::text, a.availability, encode(a.sha256, 'hex') AS sha256, a.unlinked, a.details
FROM checklist.attachments a
WHERE a.project_id = $1 AND a.task_id = $2 AND a.id = ANY($3::text[])
  AND a.mode = 'external_reference'
FOR SHARE OF a
