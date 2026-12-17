SELECT r.active FROM checklist.object_references r
JOIN checklist.attachments a ON a.project_id=r.project_id AND a.id=r.ref_id AND a.task_id=r.ticket_id
WHERE r.project_id=$1 AND r.ticket_id=$2 AND r.ref_kind='attachment' AND r.ref_id=$3
  AND r.object_id=$4 AND NOT a.unlinked AND a.mode='managed' AND r.representation=$5
  AND (CASE WHEN r.active THEN r.representation='preview' OR a.availability='available' ELSE $6 END)
FOR SHARE OF a,r
