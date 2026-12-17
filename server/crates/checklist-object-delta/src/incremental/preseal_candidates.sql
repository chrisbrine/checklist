SELECT o.id, o.bucket,
       CASE WHEN o.state = 'trashed' THEN o.trash_key ELSE o.object_key END AS key,
       o.size::bigint AS size, o.sha256::bytea AS sha256
FROM checklist.objects o
LEFT JOIN checklist.backup_sealed_objects s
  ON s.object_id = o.id AND s.sha256 = o.sha256 AND s.size = o.size
 AND s.retiring_by_backup_id IS NULL AND s.removed_before_proof_order IS NULL
WHERE o.bucket_role = 'managed'
  AND o.state IN ('available', 'trashed')
  AND o.bucket = $1
  AND o.provider_version IS NULL
  AND (o.state <> 'trashed'
       OR (o.trash_key IS NOT NULL AND o.trash_provider_version IS NULL))
  AND s.object_id IS NULL
  AND NOT EXISTS (
      SELECT 1 FROM checklist.backup_sealed_objects r
      WHERE r.object_id = o.id AND r.sha256 = o.sha256
        AND r.retiring_by_backup_id IS NOT NULL
  )
ORDER BY o.id
LIMIT $2
