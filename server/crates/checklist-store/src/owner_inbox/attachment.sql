SELECT jsonb_build_object('attachment_id',a.id,'attachment_revision',a.revision,
    'object_version',o.object_version,'sha256',encode(o.sha256,'hex'),'name',o.display_name,
    'project_id',h.project_id,'task_id',h.task_id)
FROM target h JOIN checklist.attachments a
  ON (a.project_id,a.task_id,a.id)=(h.project_id,h.task_id,h.target_attachment_id)
JOIN checklist.object_references r ON (r.project_id,r.ticket_id,r.ref_id)=(a.project_id,a.task_id,a.id)
  AND r.ref_kind='attachment' AND r.representation='original' AND r.active
JOIN checklist.objects o ON o.id=r.object_id AND (o.project_id,o.ticket_id)=(a.project_id,a.task_id)
WHERE a.mode='managed' AND a.availability='available' AND NOT a.unlinked
  AND o.state='available' AND o.bucket_role='managed' AND o.provider_version IS NULL
  AND (a.size,a.sha256)=(o.size,o.sha256) AND h.target_digest=o.sha256
