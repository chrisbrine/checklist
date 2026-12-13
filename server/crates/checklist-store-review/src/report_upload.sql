SELECT a.id::text,o.id,a.details FROM checklist.uploads u
   JOIN checklist.objects o ON o.id=u.object_id
   JOIN checklist.object_references r ON r.object_id=o.id AND r.ref_kind='attachment'
      AND r.representation='original' AND r.active AND r.project_id=o.project_id AND r.ticket_id=o.ticket_id
   JOIN checklist.attachments a ON a.project_id=r.project_id AND a.id=r.ref_id AND a.task_id=r.ticket_id
   JOIN checklist.installation i ON i.singleton
 WHERE u.id=$1 AND o.project_id=$2 AND o.ticket_id=$3 AND u.principal=$4
   AND u.issuer_id=$5 AND u.issuer_generation=$6 AND u.incarnation=i.incarnation
   AND u.authority_epoch=i.authority_epoch AND u.state='published' AND u.previous_object_id IS NULL
   AND o.state='available' AND o.bucket_role='managed' AND o.sha256=$7 AND o.size=$8
   AND a.sha256=o.sha256 AND a.size=o.size AND a.mode='managed' AND a.availability='available'
   AND NOT a.unlinked AND a.details->>'author'=$4
 FOR UPDATE OF a FOR SHARE OF u,o,r
