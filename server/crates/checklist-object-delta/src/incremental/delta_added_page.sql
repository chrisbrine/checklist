SELECT d.object_id, d.source_locator::jsonb, d.locator, d.size::bigint, d.sha256::bytea,
       bo.object_id IS NOT NULL AS has_backup_object
FROM checklist.backup_generation_deltas d
LEFT JOIN checklist.backup_objects bo
  ON bo.backup_id = d.backup_id AND bo.object_id = d.object_id
WHERE d.backup_id = $1::checklist.entity_id
  AND d.change = 'added'
  AND ($2::uuid IS NULL OR d.object_id > $2)
ORDER BY d.object_id
LIMIT $3
