SELECT jsonb_build_object(
    'attachment_id',a.id,'attachment_revision',a.revision,'object_id',o.id,
    'object_version',o.object_version,'size',o.size,'sha256',encode(o.sha256,'hex'),
    'name',o.display_name,'project_id',a.project_id,'task_id',a.task_id,
    'recorded_at',statement_timestamp())
FROM checklist.attachments a
JOIN checklist.object_references r ON (r.project_id,r.ticket_id,r.ref_id)=(a.project_id,a.task_id,a.id)
    AND r.ref_kind='attachment' AND r.representation='original' AND r.active
JOIN checklist.objects o ON (o.project_id,o.ticket_id,o.id)=(r.project_id,r.ticket_id,r.object_id)
WHERE a.project_id=$1 AND a.task_id=$2
  AND EXISTS (SELECT 1 FROM jsonb_array_elements($3::jsonb) ref
      WHERE ref->>'artifact_id'=a.id AND ref->>'sha256'=encode(o.sha256,'hex'))
  AND a.mode='managed' AND a.availability='available' AND NOT a.unlinked
  AND o.state='available' AND o.bucket_role='managed' AND o.provider_version IS NULL
  AND (a.size,a.sha256)=(o.size,o.sha256)
  AND NOT EXISTS (SELECT 1 FROM checklist.object_references competing
        JOIN checklist.objects version ON version.id=competing.object_id
        WHERE (competing.project_id,competing.ticket_id,competing.ref_id,
               competing.ref_kind,competing.representation)
             =(r.project_id,r.ticket_id,r.ref_id,r.ref_kind,r.representation)
          AND competing.object_id<>r.object_id AND (competing.active OR version.object_version=o.object_version))
ORDER BY a.id
FOR SHARE OF a,r,o
