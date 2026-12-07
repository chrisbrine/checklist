SELECT jsonb_build_object('reference_id',$2::text,'attachment_id',h.attachment_id,
   'name',o.display_name,'size',o.size,'sha256',encode(o.sha256,'hex'),
   'object_version',o.object_version,
   'availability',CASE WHEN o.state='available' AND o.provider_version IS NULL
       AND NOT EXISTS (SELECT FROM checklist.object_removal_intents d
                       WHERE d.object_id=o.id AND d.state='admitted')
       THEN 'available' ELSE 'unavailable' END)
FROM checklist.storage_holds h
JOIN checklist.objects o ON o.id=h.object_id AND o.project_id=h.project_id
WHERE h.project_id=$1 AND h.id=$2 AND h.owner_reference_id=$3
  AND h.state='active' AND (h.expires_at IS NULL OR h.expires_at>clock_timestamp())
  AND o.bucket_role='managed' AND h.attachment_id IS NOT NULL
