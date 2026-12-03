SELECT o.bucket, o.object_key, o.revision::bigint AS object_revision,
       a.revision::bigint AS attachment_revision
FROM checklist.objects o
JOIN checklist.object_references r ON r.object_id=o.id AND r.project_id=o.project_id AND r.ticket_id=o.ticket_id
JOIN checklist.attachments a ON a.id=r.ref_id AND a.project_id=o.project_id AND a.task_id=o.ticket_id
WHERE o.id=$1 AND o.project_id=$2 AND o.ticket_id=$3 AND o.object_version=$4 AND o.size=$5 AND o.sha256=$6
  AND o.kind='source_capture' AND o.state='available' AND o.bucket_role='managed'
  AND o.provider_version IS NULL
  AND r.active AND r.ref_kind='attachment' AND r.representation='original' AND r.ref_id=$7
  AND a.mode='managed' AND a.availability='available' AND NOT a.unlinked AND a.size=o.size AND a.sha256=o.sha256
