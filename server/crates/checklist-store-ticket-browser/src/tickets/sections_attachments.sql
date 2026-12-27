SELECT jsonb_build_object('id',a.id,'project_id',a.project_id,'task_id',a.task_id,
  'version',COALESCE(original.object_version,a.revision)::text,'sha256',encode(COALESCE(original.sha256,a.sha256),'hex'),
  'media_type',CASE WHEN a.details->>'content_type' IN ('image/png','image/jpeg','image/webp',
     'image/gif','application/pdf','text/plain','audio/mpeg','video/mp4','video/webm','audio/wav','audio/ogg')
     THEN a.details->>'content_type' ELSE 'application/octet-stream' END,
  'display_name',a.name,'availability',a.availability,'preview_available',preview.version IS NOT NULL,
  'preview',CASE WHEN preview.version IS NOT NULL THEN
     jsonb_build_object('version',preview.version,'sha256',preview.sha256) END)
 FROM checklist.attachments a LEFT JOIN LATERAL (
    SELECT o.object_version,o.sha256 FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
    WHERE (r.project_id,r.ticket_id,r.ref_id)=(a.project_id,a.task_id,a.id) AND r.ref_kind='attachment'
      AND r.representation='original' AND r.active AND o.state='available'
      AND o.project_id=r.project_id AND o.ticket_id=r.ticket_id
      AND o.bucket_role='managed' AND o.provider_version IS NULL
    ORDER BY o.object_version DESC,o.id LIMIT 1
 ) original ON true
 LEFT JOIN LATERAL (
    SELECT o.object_version::text AS version,encode(o.sha256,'hex') AS sha256
    FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
    WHERE (r.project_id,r.ticket_id,r.ref_id)=(a.project_id,a.task_id,a.id) AND r.ref_kind='attachment'
      AND r.representation='preview' AND r.active AND o.state='available'
      AND o.project_id=r.project_id AND o.ticket_id=r.ticket_id
      AND o.bucket_role='managed' AND o.provider_version IS NULL
    ORDER BY o.object_version DESC,o.id LIMIT 1
 ) preview ON true WHERE a.project_id=$1 AND a.task_id=$2 AND NOT a.unlinked ORDER BY a.id LIMIT $3 OFFSET $4
