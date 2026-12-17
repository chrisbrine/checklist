SELECT count(*)::bigint
FROM unnest($2::text[]) AS wanted(locator)
JOIN checklist.backup_sealed_objects s
  ON s.locator = wanted.locator
 AND s.retiring_by_backup_id = $1::checklist.entity_id
WHERE NOT EXISTS (
      SELECT 1 FROM checklist.backup_generations other
      WHERE other.id <> $1::checklist.entity_id
        AND other.state IN ('complete', 'retiring')
        AND other.storage_format = 'incremental_v2'
        AND other.cleanup_proof_order IS NOT NULL
        AND s.first_proof_order IS NOT NULL
        AND s.first_proof_order <= other.cleanup_proof_order
        AND (s.removed_before_proof_order IS NULL
             OR s.removed_before_proof_order > other.cleanup_proof_order)
  )
  AND NOT EXISTS (
      SELECT 1 FROM checklist.backup_generations cap
      LEFT JOIN checklist.backup_generations parent ON parent.id = cap.parent_backup_id
      WHERE cap.id <> $1::checklist.entity_id
        AND cap.state = 'capturing'
        AND cap.storage_format = 'incremental_v2'
        AND (
            (parent.cleanup_proof_order IS NOT NULL
             AND s.first_proof_order IS NOT NULL
             AND s.first_proof_order <= parent.cleanup_proof_order
             AND (s.removed_before_proof_order IS NULL
                  OR s.removed_before_proof_order > parent.cleanup_proof_order))
            OR EXISTS (
                SELECT 1 FROM checklist.backup_generation_deltas d
                WHERE d.backup_id = cap.id AND d.object_id = s.object_id
                  AND d.sha256 = s.sha256 AND d.change = 'added'
            )
        )
  )
  AND NOT EXISTS (
      SELECT 1 FROM checklist.backup_capture_locators c
      WHERE c.object_id = s.object_id AND c.released_at IS NULL
  )
  AND NOT EXISTS (
      SELECT 1 FROM checklist.backup_object_pins p
      WHERE p.object_id = s.object_id AND p.released_at IS NULL
  )
