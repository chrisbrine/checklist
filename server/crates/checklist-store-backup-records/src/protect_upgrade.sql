UPDATE checklist.backup_generations g
SET upgrade_protection = CASE
        WHEN g.upgrade_protection IS NULL OR g.upgrade_protection = 'historical' THEN 'prepared'
        ELSE g.upgrade_protection
    END,
    revision = CASE
        WHEN g.upgrade_protection IS NULL OR g.upgrade_protection = 'historical' THEN g.revision + 1
        ELSE g.revision
    END
FROM checklist.backup_capture_barriers b, checklist.objects m, checklist.installation i
WHERE i.singleton
  AND g.id = $1
  AND g.state = 'complete'
  AND g.verified_at IS NOT NULL
  AND g.cleanup_proof_order IS NOT NULL
  AND b.backup_id = g.id
  AND b.state = 'published'
  AND g.applied_event_head = b.source_head
  AND b.source_head < i.event_head
  AND jsonb_typeof(b.capture_metadata) = 'object'
  AND jsonb_typeof(b.capture_metadata->'incarnation') = 'string'
  AND b.capture_metadata->>'incarnation' = i.incarnation::text
  AND m.id = g.manifest_object
  AND m.bucket_role = 'operator_recovery'
  AND m.state = 'available'
  AND m.sha256 = g.manifest_sha256
RETURNING g.id::text, g.upgrade_protection::text, g.revision::bigint
