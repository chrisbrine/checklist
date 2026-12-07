SELECT 1
FROM checklist.objects o
JOIN checklist.uploads u ON u.object_id=o.id
WHERE o.project_id=$1 AND o.id=$2 AND o.ticket_id IS NOT DISTINCT FROM $3::text
  AND o.object_series_id=$4 AND o.object_version=$5 AND o.size=$6 AND encode(o.sha256,'hex')=$7
  AND o.bucket_role='managed' AND o.state='reserved'
  AND u.id=$8 AND u.issuer_id=$9 AND u.state='reserved' AND u.expires_at=$10::text::timestamptz
  AND u.previous_object_id IS NOT DISTINCT FROM (
      SELECT r.object_id FROM checklist.object_references r
      WHERE r.ref_kind='object_series' AND r.ref_id=o.object_series_id::text
        AND r.representation='current' AND r.active
  )
FOR UPDATE OF o
