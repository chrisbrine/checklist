SELECT r.representation FROM checklist.object_references r
JOIN checklist.objects o ON o.id=r.object_id
WHERE r.project_id=$1 AND r.ticket_id=$2 AND r.ref_kind='attachment' AND r.ref_id=$3
  AND r.object_id=$4 AND o.object_version=$5
  AND (r.representation='original' OR (r.representation='preview' AND $6='preview'))
LIMIT 2
