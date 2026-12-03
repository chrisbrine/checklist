SELECT o.object_version::bigint AS version
FROM checklist.objects o JOIN checklist.uploads u ON u.object_id=o.id
JOIN checklist.project_grants g ON g.project_id=o.project_id AND g.issuer_id=u.issuer_id
CROSS JOIN checklist.installation i
WHERE o.id=$1 AND o.project_id=$2 AND o.ticket_id=$3
  AND o.kind='source_capture' AND o.bucket_role='managed' AND o.state='available'
  AND u.state='published' AND u.issuer_id=$4 AND u.issuer_generation=$5
  AND g.revoked_at IS NULL AND u.grant_generation=g.generation
  AND i.singleton AND u.incarnation=i.incarnation AND u.authority_epoch=i.authority_epoch
  AND u.previous_object_id IS NULL AND u.ticket_revision=$9
  AND o.object_version=$6 AND o.size=$7 AND o.sha256=$8
FOR UPDATE OF o
