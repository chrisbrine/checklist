SELECT object_id, source_locator, locator, size, sha256 FROM (
    (SELECT s.object_id,
            COALESCE(rel.source_locator, s.source_locator)::jsonb AS source_locator,
            s.locator, s.size::bigint, s.sha256::bytea
     FROM checklist.backup_sealed_objects s
     LEFT JOIN checklist.backup_generation_deltas rem
       ON rem.backup_id = $1::checklist.entity_id
      AND rem.object_id = s.object_id
      AND rem.change = 'removed'
     LEFT JOIN checklist.backup_generation_deltas rel
       ON rel.backup_id = $1::checklist.entity_id
      AND rel.object_id = s.object_id
      AND rel.change = 'relocated'
     WHERE $2::bigint IS NOT NULL
       AND s.first_proof_order IS NOT NULL
       AND s.first_proof_order <= $2
       AND (s.removed_before_proof_order IS NULL OR s.removed_before_proof_order > $2)
       AND s.retiring_by_backup_id IS NULL
       AND rem.object_id IS NULL
       AND ($3::uuid IS NULL OR s.object_id > $3)
     ORDER BY s.object_id
     LIMIT $4)
    UNION ALL
    (SELECT d.object_id, d.source_locator::jsonb, d.locator, d.size::bigint, d.sha256::bytea
     FROM checklist.backup_generation_deltas d
     WHERE d.backup_id = $1::checklist.entity_id
       AND d.change = 'added'
       AND ($3::uuid IS NULL OR d.object_id > $3)
     ORDER BY d.object_id
     LIMIT $4)
) page
ORDER BY object_id
LIMIT $4
