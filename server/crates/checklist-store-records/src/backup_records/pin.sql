UPDATE checklist.backup_generations
SET pinned=$2,upgrade_protection=CASE WHEN $3 THEN NULL ELSE upgrade_protection END,revision=revision+1
WHERE id=$1 AND state NOT IN ('retiring','retired')
  AND (NOT $3 OR (upgrade_protection='historical' AND
      id IS DISTINCT FROM (
          SELECT g.id FROM checklist.backup_generations g
          JOIN checklist.objects m ON m.id=g.manifest_object AND m.sha256=g.manifest_sha256
          WHERE g.state='complete' AND g.verified_at IS NOT NULL
            AND m.bucket_role='operator_recovery' AND m.state='available'
          ORDER BY g.created_at DESC,g.id COLLATE "C" LIMIT 1)))
RETURNING upgrade_protection
