SELECT c.object_id, c.locator::jsonb, c.size::bigint, c.sha256::bytea, c.dispatch_at
FROM checklist.backup_capture_locators c
WHERE c.backup_id = $1::checklist.entity_id
  AND c.released_at IS NULL
  AND ($2::uuid IS NULL OR c.object_id > $2)
ORDER BY c.object_id
LIMIT $3
