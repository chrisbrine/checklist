SELECT backup_id, bucket, locator FROM (
    (SELECT b.backup_id::text AS backup_id, m.bucket, b.locator, g.cleanup_proof_order
     FROM checklist.backup_objects b
     JOIN checklist.backup_generations g ON g.id = b.backup_id
     JOIN checklist.objects m ON m.id = g.manifest_object
     WHERE b.object_id = $1 AND b.size = $2 AND b.sha256 = $3 AND b.provider_version IS NULL
       AND g.state = 'complete' AND g.cleanup_proof_order IS NOT NULL AND g.verified_at IS NOT NULL
       AND m.state = 'available' AND m.bucket_role = 'operator_recovery' AND m.sha256 = g.manifest_sha256
       AND ($4::text IS NULL OR b.backup_id = $4)
     ORDER BY g.cleanup_proof_order DESC LIMIT 1)
    UNION ALL
    (SELECT g.id::text AS backup_id, m.bucket, s.locator, g.cleanup_proof_order
     FROM checklist.backup_sealed_objects s
     JOIN checklist.backup_generations g
       ON g.storage_format = 'incremental_v2'
      AND g.state = 'complete' AND g.cleanup_proof_order IS NOT NULL AND g.verified_at IS NOT NULL
      AND s.first_proof_order IS NOT NULL AND s.first_proof_order <= g.cleanup_proof_order
      AND (s.removed_before_proof_order IS NULL OR s.removed_before_proof_order > g.cleanup_proof_order)
     JOIN checklist.objects m ON m.id = g.manifest_object
     WHERE s.object_id = $1 AND s.size = $2 AND s.sha256 = $3
       AND s.retiring_by_backup_id IS NULL
       AND m.state = 'available' AND m.bucket_role = 'operator_recovery' AND m.sha256 = g.manifest_sha256
       AND ($4::text IS NULL OR g.id = $4)
     ORDER BY g.cleanup_proof_order DESC LIMIT 1)
) proof
ORDER BY cleanup_proof_order DESC
LIMIT 1
