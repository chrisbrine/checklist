WITH floor AS (
    SELECT COALESCE(max(g.cleanup_proof_order), 0) AS committed
    FROM checklist.backup_generations g
),
page AS (
    SELECT s.object_id, s.sha256
    FROM checklist.backup_sealed_objects s
    CROSS JOIN floor f
    WHERE s.first_proof_order = $1
      AND s.first_proof_order > f.committed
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
      AND NOT EXISTS (
          SELECT 1 FROM checklist.backup_generations g
          WHERE g.cleanup_proof_order = $1
      )
      AND EXISTS (
          SELECT 1 FROM checklist.backup_generations g
          WHERE g.id = $3::checklist.entity_id
            AND g.state = 'capturing'
      )
    RETURNING s.object_id
)
SELECT count(*)::bigint FROM cleared
