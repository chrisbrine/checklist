INSERT INTO checklist.backup_objects(backup_id,object_id,sha256,size,locator,verified_at)
SELECT c.backup_id,c.object_id,c.sha256,c.size,body.locator,clock_timestamp()
FROM unnest($2::uuid[],$3::text[]) AS body(object_id,locator)
CROSS JOIN LATERAL (
    SELECT c.backup_id,c.object_id,c.sha256,c.size
    FROM checklist.backup_capture_locators c
    WHERE c.backup_id=$1::checklist.entity_id AND c.object_id=body.object_id
      AND c.dispatch_at IS NOT NULL AND c.released_at IS NULL
    OFFSET 0
) c
