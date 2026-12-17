INSERT INTO checklist.backup_generation_deltas(
    backup_id, object_id, change, sha256, size, locator, source_locator, verified_at
)
SELECT c.backup_id, c.object_id, 'added', c.sha256, c.size, body.locator, c.locator, clock_timestamp()
FROM unnest($2::uuid[], $3::text[]) AS body(object_id, locator)
JOIN checklist.backup_capture_locators c
  ON c.backup_id = $1::checklist.entity_id
 AND c.object_id = body.object_id
 AND c.dispatch_at IS NOT NULL
 AND c.released_at IS NULL
ON CONFLICT (backup_id, object_id) DO NOTHING
