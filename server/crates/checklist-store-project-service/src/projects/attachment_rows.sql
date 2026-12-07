SELECT jsonb_strip_nulls(jsonb_build_object(
    'id',a.id,'project_id',a.project_id,'task_id',a.task_id,'artifact_id',a.artifact_id,
    'revision',a.revision,'name',a.name,'mode',a.mode,'availability',a.availability,
    'size',a.size,'sha256',encode(a.sha256,'hex'),'keep_original',a.keep_original,'unlinked',a.unlinked,
    'preview_available',EXISTS(
        SELECT 1 FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
        WHERE r.project_id=a.project_id AND r.ticket_id=a.task_id AND r.ref_kind='attachment'
            AND r.ref_id=a.id AND r.representation='preview' AND r.active AND o.state='available'),
    'description',a.details->>'description','author',a.details->>'author','origin',a.details->>'origin',
    'local_reference',CASE WHEN local.local_ref IS NOT NULL
        THEN $6::jsonb || jsonb_build_object('local_ref',local.local_ref,'kind',local.kind) END))
FROM checklist.attachments a
LEFT JOIN checklist.owner_file_references local ON (local.project_id,local.attachment_id,local.revision)=(a.project_id,a.id,a.revision)
    AND local.workspace_revision=$5 AND (local.sha256,local.size)=(a.sha256,a.size)
    AND a.mode='external_reference' AND a.availability='available'
WHERE a.project_id=$1 AND a.task_id=$2 AND NOT a.unlinked
ORDER BY a.id LIMIT $3 OFFSET $4
