SELECT jsonb_build_object('backup_id',g.id,'status',g.state,'format','checklist-store-snapshot',
            'storage_format',g.storage_format,
            'manifest_sha256',encode(g.manifest_sha256,'hex'),'captured_at',g.created_at,
            'verified_at',g.verified_at,'object_count',g.object_count,'logical_bytes',g.logical_bytes)
       || jsonb_strip_nulls(jsonb_build_object(
            'parent_backup_id',g.parent_backup_id,
            'end_lsn',g.end_lsn,
            'base_backup_name',g.base_backup_name,
            'object_manifest_digest',encode(g.object_manifest_digest,'hex'),
            'telemetry',g.details->'telemetry'))
FROM checklist.backup_generations g
JOIN checklist.objects m ON m.id=g.manifest_object AND m.sha256=g.manifest_sha256
WHERE g.id=$1 AND g.state='complete' AND g.verified_at IS NOT NULL
    AND m.bucket_role='operator_recovery' AND m.state='available'
