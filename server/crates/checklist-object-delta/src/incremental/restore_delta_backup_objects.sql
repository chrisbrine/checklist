INSERT INTO checklist.backup_objects(backup_id, object_id, sha256, size, locator, verified_at)
SELECT d.backup_id, d.object_id, d.sha256, d.size, d.locator, clock_timestamp()
FROM checklist.backup_generation_deltas d
WHERE d.backup_id = $1::checklist.entity_id
  AND d.change = 'added'
  AND d.object_id = ANY($2)
ON CONFLICT (backup_id, object_id) DO NOTHING
