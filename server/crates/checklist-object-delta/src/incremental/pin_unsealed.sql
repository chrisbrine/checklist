INSERT INTO checklist.backup_capture_locators(backup_id, object_id, size, sha256, locator)
SELECT $1, o.id, o.size, o.sha256,
       jsonb_build_object('bucket', o.bucket, 'key',
           CASE WHEN o.state = 'trashed' THEN o.trash_key ELSE o.object_key END)
FROM checklist.objects o
LEFT JOIN checklist.backup_sealed_objects s
  ON s.object_id = o.id AND s.sha256 = o.sha256 AND s.size = o.size
 AND s.retiring_by_backup_id IS NULL
 AND s.removed_before_proof_order IS NULL
WHERE o.bucket_role = 'managed'
  AND o.state IN ('available', 'trashed')
  AND s.object_id IS NULL
  AND NOT EXISTS (
      SELECT 1 FROM checklist.backup_sealed_objects r
      WHERE r.object_id = o.id AND r.sha256 = o.sha256
        AND r.retiring_by_backup_id IS NOT NULL
  )
