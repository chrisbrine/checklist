SELECT c.object_id,c.locator::jsonb,c.size::bigint,c.sha256::bytea,c.dispatch_at,
       b.object_id IS NOT NULL AS copied
FROM checklist.backup_capture_locators c
LEFT JOIN checklist.backup_objects b
  ON b.backup_id=$1::checklist.entity_id AND b.object_id=c.object_id
WHERE c.backup_id=$1::checklist.entity_id AND c.released_at IS NULL
  AND c.object_id>$2
ORDER BY c.object_id LIMIT $3
