WITH seal_page AS (
    SELECT s.object_id, s.sha256, s.size, s.locator, s.first_backup_id,
           s.first_proof_order, s.retiring_by_backup_id,
           row_number() OVER (ORDER BY s.object_id, s.sha256) = 2049 AS resume
    FROM checklist.backup_sealed_objects s
    WHERE (s.object_id, s.sha256) >= ($1, $2::bytea)
    ORDER BY s.object_id, s.sha256
    LIMIT 2049
), orphans AS (
    SELECT s.object_id, s.sha256::bytea AS sha256, s.locator, s.resume,
           row_number() OVER (ORDER BY s.object_id, s.sha256) AS slot
    FROM seal_page s
    WHERE NOT EXISTS (
        SELECT 1 FROM checklist.backup_capture_barriers b
        WHERE b.state IN ('draining', 'capturing')
    )
    AND NOT EXISTS (
        SELECT 1 FROM checklist.backup_generations g
        WHERE g.state = 'retiring'
    )
    AND (s.resume OR (
        s.first_backup_id IS NULL
        AND s.first_proof_order IS NULL
        AND s.retiring_by_backup_id IS NULL
        AND NOT EXISTS (
            SELECT 1 FROM checklist.objects o
            WHERE o.id = s.object_id AND o.sha256 = s.sha256 AND o.size = s.size
              AND o.bucket_role = 'managed' AND o.state IN ('available', 'trashed')
        )
        AND NOT EXISTS (
            SELECT 1 FROM checklist.backup_generation_deltas d
            WHERE d.object_id = s.object_id AND d.sha256 = s.sha256
        )
        AND NOT EXISTS (
            SELECT 1 FROM checklist.backup_capture_locators c
            WHERE c.object_id = s.object_id AND c.released_at IS NULL
        )
        AND NOT EXISTS (
            SELECT 1 FROM checklist.backup_object_pins p
            WHERE p.object_id = s.object_id AND p.released_at IS NULL
        )
    ))
)
SELECT object_id, sha256, locator, resume OR slot = $3 AS resume
FROM orphans
WHERE slot <= $3
ORDER BY object_id, sha256
