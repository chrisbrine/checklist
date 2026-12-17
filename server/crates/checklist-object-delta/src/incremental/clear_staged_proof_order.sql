WITH page AS (
    SELECT s.object_id, s.sha256
    FROM checklist.backup_sealed_objects s
    WHERE s.first_proof_order = $1
    ORDER BY s.object_id
    LIMIT $2
),
cleared AS (
    UPDATE checklist.backup_sealed_objects s
    SET first_proof_order = NULL,
        first_backup_id = CASE
            WHEN s.first_backup_id = $3::checklist.entity_id THEN NULL
            ELSE s.first_backup_id
        END
    FROM page p
    WHERE s.object_id = p.object_id
      AND s.sha256 = p.sha256
      AND s.first_proof_order = $1
    RETURNING s.object_id
)
SELECT count(*)::bigint FROM cleared
