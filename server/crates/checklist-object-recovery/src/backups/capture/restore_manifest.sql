SELECT m.bucket,m.object_key,m.size::bigint,m.sha256::bytea,g.created_at
FROM checklist.backup_generations g
JOIN checklist.objects m ON m.id=g.manifest_object
JOIN checklist.operations o ON o.id=$2 AND o.incarnation=$3 AND o.state='running'
JOIN checklist.storage_holds h ON h.object_id=m.id AND h.state='active'
     AND h.kind='restore_backup' AND h.id='restore:'||o.id::text AND h.owner_reference_id=g.id
WHERE g.id=$1 AND g.state='complete' AND g.verified_at IS NOT NULL AND g.manifest_sha256=m.sha256
  AND m.bucket_role='operator_recovery' AND m.state='available' AND m.provider_version IS NULL
  AND o.method IN ('restore_create','restore_preview')
  AND (h.expires_at IS NULL OR h.expires_at>clock_timestamp())
