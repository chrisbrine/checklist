INSERT INTO checklist.backup_sealed_objects(
    object_id, sha256, size, locator, source_locator,
    first_backup_id, sealed_at, verified_at
)
SELECT c.object_id, c.sha256, c.size, body.locator, c.locator,
       c.backup_id, clock_timestamp(), clock_timestamp()
FROM unnest($2::uuid[], $3::text[]) AS body(object_id, locator)
JOIN checklist.backup_capture_locators c
  ON c.backup_id = $1::checklist.entity_id
 AND c.object_id = body.object_id
 AND c.dispatch_at IS NOT NULL
 AND c.released_at IS NULL
ON CONFLICT (object_id, sha256) DO UPDATE
SET first_backup_id = COALESCE(checklist.backup_sealed_objects.first_backup_id, EXCLUDED.first_backup_id),
    verified_at = EXCLUDED.verified_at
WHERE checklist.backup_sealed_objects.retiring_by_backup_id IS NULL
