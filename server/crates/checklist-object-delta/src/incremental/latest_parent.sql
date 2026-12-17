SELECT g.id::text, g.cleanup_proof_order
FROM checklist.backup_generations g
JOIN checklist.objects m ON m.id = g.manifest_object AND m.sha256 = g.manifest_sha256
WHERE g.state = 'complete'
  AND g.verified_at IS NOT NULL
  AND g.cleanup_proof_order IS NOT NULL
  AND g.storage_format = 'incremental_v2'
  AND m.bucket_role = 'operator_recovery'
  AND m.state = 'available'
ORDER BY g.cleanup_proof_order DESC
LIMIT 1
