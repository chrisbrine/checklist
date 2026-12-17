UPDATE checklist.backup_capture_locators
SET released_at = clock_timestamp()
WHERE backup_id = $1::checklist.entity_id
  AND object_id = ANY($2)
  AND released_at IS NULL
