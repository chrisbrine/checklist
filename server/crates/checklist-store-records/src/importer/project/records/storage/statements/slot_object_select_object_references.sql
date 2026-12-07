SELECT o.id FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
WHERE r.project_id=$1 AND r.ref_id=$2 AND r.ref_kind='attachment' AND r.representation='original'
  AND r.active AND o.state='available' AND o.sha256=$3 AND o.size=$4
