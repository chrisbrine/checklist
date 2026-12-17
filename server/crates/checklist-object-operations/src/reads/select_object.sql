SELECT r.object_id FROM checklist.object_references r
JOIN checklist.objects o ON o.id=r.object_id
WHERE r.project_id=$1 AND r.ticket_id=$2 AND r.ref_kind='attachment' AND r.ref_id=$3
  AND r.representation=$4
  AND (CASE WHEN $5::bigint IS NULL THEN r.active ELSE o.object_version=$5 END)
LIMIT 2
