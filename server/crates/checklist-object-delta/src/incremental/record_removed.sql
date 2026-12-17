INSERT INTO checklist.backup_generation_deltas(
    backup_id, object_id, change, sha256, size, locator, source_locator, verified_at
)
SELECT $1, s.object_id, 'removed', s.sha256, s.size, s.locator, s.source_locator, clock_timestamp()
FROM checklist.backup_sealed_objects s
LEFT JOIN checklist.objects o
  ON o.id = s.object_id
 AND o.bucket_role = 'managed'
 AND o.state IN ('available', 'trashed')
 AND o.sha256 = s.sha256
 AND o.size = s.size
WHERE s.first_proof_order IS NOT NULL
  AND s.first_proof_order <= $2
  AND (s.removed_before_proof_order IS NULL OR s.removed_before_proof_order > $2)
  AND s.retiring_by_backup_id IS NULL
  AND o.id IS NULL
ON CONFLICT (backup_id, object_id) DO NOTHING
