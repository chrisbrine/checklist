SELECT o.id,o.bucket,o.object_key AS key,o.object_version::bigint AS version,
       o.display_name AS name,o.size::bigint,encode(o.sha256,'hex') AS sha256
FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
WHERE r.project_id=$1 AND r.ref_kind='media_item_target' AND r.ref_id=$2
  AND r.representation='original' AND r.active AND r.object_id=$3
  AND o.project_id=r.project_id AND o.ticket_id IS NOT DISTINCT FROM r.ticket_id
  AND o.ticket_id IS NOT DISTINCT FROM $4::text
  AND o.object_version=$5 AND o.size=$6 AND encode(o.sha256,'hex')=$7
  AND o.bucket_role='managed' AND o.kind='media' AND o.state='available' AND o.provider_version IS NULL
  AND NOT EXISTS (SELECT 1 FROM checklist.object_removal_intents d
                  WHERE d.object_id=o.id AND d.state='admitted')
FOR SHARE OF o,r
