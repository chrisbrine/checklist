SELECT a.id::text, encode(a.sha256, 'hex') AS sha256, a.details, o.id AS object_id
FROM checklist.attachments a
JOIN checklist.object_references r
  ON r.project_id = a.project_id AND r.ticket_id = a.task_id
 AND r.ref_kind = 'attachment' AND r.ref_id = a.id
 AND r.representation = 'original' AND r.active
JOIN checklist.objects o ON o.id = r.object_id
WHERE a.project_id = $1 AND a.task_id = $2 AND a.id = ANY($3::text[])
  AND a.mode = 'managed' AND a.availability = 'available' AND NOT a.unlinked
  AND o.project_id = a.project_id AND o.ticket_id = a.task_id
  AND o.bucket_role = 'managed' AND o.state = 'available'
  AND o.sha256 = a.sha256 AND o.size = a.size
FOR SHARE OF a, r, o
