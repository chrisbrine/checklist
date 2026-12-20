-- Quarantine both rows of an interrupted upload that may not publish (CL-784).
WITH object AS (
    UPDATE checklist.objects SET state = 'quarantined', revision = revision + 1,
        updated_at = clock_timestamp()
    WHERE id = $2 AND state = 'verifying'
    RETURNING id
)
UPDATE checklist.uploads u SET state = 'quarantined', revision = u.revision + 1
FROM object WHERE u.id = $1 AND u.object_id = object.id
