SELECT r.object_id FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
WHERE r.ref_kind='attachment' AND r.ref_id=$1 AND r.project_id=$2 AND r.representation='original' AND r.active
  AND ($3::bytea IS NULL OR o.sha256=$3) AND ($4::bigint IS NULL OR o.size=$4)
  AND ($5::text IS NULL OR o.ticket_id=$5)
