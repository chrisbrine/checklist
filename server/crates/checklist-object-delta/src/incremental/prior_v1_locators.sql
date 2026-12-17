SELECT DISTINCT ON (b.object_id, b.sha256)
       b.object_id, b.sha256::bytea, b.locator
FROM checklist.backup_objects b
JOIN checklist.backup_generations g ON g.id = b.backup_id
WHERE b.object_id = ANY($1)
  AND b.provider_version IS NULL
  AND g.state = 'complete'
  AND g.verified_at IS NOT NULL
  AND g.cleanup_proof_order IS NOT NULL
ORDER BY b.object_id, b.sha256, g.cleanup_proof_order DESC
