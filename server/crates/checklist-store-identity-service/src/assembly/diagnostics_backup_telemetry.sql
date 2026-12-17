WITH latest AS (
    SELECT g.id, g.storage_format, g.verified_at, g.object_count, g.logical_bytes,
           g.parent_backup_id, g.end_lsn, g.base_backup_name,
           encode(g.object_manifest_digest, 'hex') AS object_manifest_digest,
           g.details->'telemetry' AS telemetry
    FROM checklist.backup_generations g
    JOIN checklist.objects m ON m.id = g.manifest_object AND m.sha256 = g.manifest_sha256
    WHERE g.state = 'complete' AND g.verified_at IS NOT NULL
      AND m.bucket_role = 'operator_recovery' AND m.state = 'available'
    ORDER BY g.completed_at DESC, g.id DESC
    LIMIT 1
)
SELECT jsonb_strip_nulls(jsonb_build_object(
    'latest_generation', (
        SELECT jsonb_strip_nulls(jsonb_build_object(
            'backup_id', id,
            'storage_format', storage_format,
            'verified_at', verified_at,
            'object_count', object_count,
            'logical_bytes', logical_bytes,
            'parent_backup_id', parent_backup_id,
            'end_lsn', end_lsn,
            'base_backup_name', base_backup_name,
            'object_manifest_digest', object_manifest_digest,
            'telemetry', telemetry
        )) FROM latest
    ),
    'sealed_object_count', (
        SELECT count(*)::bigint FROM checklist.backup_sealed_objects
        WHERE retiring_by_backup_id IS NULL AND removed_before_proof_order IS NULL
    ),
    'active_capture_locks', (
        SELECT count(*)::bigint FROM checklist.backup_capture_locators
        WHERE released_at IS NULL
    )
))
