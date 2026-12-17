SELECT c.object_id, c.locator::jsonb AS source, b.locator, b.size::bigint, b.sha256::bytea
FROM checklist.backup_capture_locators c
JOIN checklist.backup_objects b
  ON b.backup_id = $1::checklist.entity_id AND b.object_id = c.object_id
WHERE c.backup_id = $1::checklist.entity_id AND c.object_id > $2
ORDER BY c.object_id
LIMIT $3
