WITH page AS (
    SELECT d.object_id, d.sha256, d.source_locator
    FROM checklist.backup_generation_deltas d
    WHERE d.backup_id = $1::checklist.entity_id
      AND d.change = 'added'
      AND ($2::uuid IS NULL OR d.object_id > $2)
    ORDER BY d.object_id
    LIMIT $3
),
stamped AS (
    UPDATE checklist.backup_sealed_objects s
    SET first_proof_order = $4,
        first_backup_id = COALESCE(s.first_backup_id, $1::checklist.entity_id),
        source_locator = p.source_locator
    FROM page p
    WHERE s.object_id = p.object_id
      AND s.sha256 = p.sha256
      AND s.first_proof_order IS NULL
      AND s.retiring_by_backup_id IS NULL
    RETURNING s.object_id
)
SELECT (SELECT object_id FROM page ORDER BY object_id DESC LIMIT 1) AS last_id,
       (SELECT count(*)::bigint FROM page) AS scanned,
       (SELECT count(*)::bigint FROM stamped) AS updated
