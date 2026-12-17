WITH page AS MATERIALIZED (
    SELECT id FROM checklist.backup_generations g
    WHERE g.state NOT IN ('retiring','retired')
      AND ($1::timestamptz IS NULL OR (g.created_at=$1 AND g.id COLLATE "C">$2))
    ORDER BY g.created_at DESC,g.id COLLATE "C" LIMIT $3
 ), older AS MATERIALIZED (
    SELECT id FROM checklist.backup_generations g
    WHERE g.state NOT IN ('retiring','retired') AND g.created_at<$1
    ORDER BY g.created_at DESC,g.id COLLATE "C"
    LIMIT ($3 - (SELECT count(*) FROM page))
 )
 SELECT g.id::text,g.revision::bigint,g.state,g.created_at,g.manifest_sha256::bytea AS digest,
        g.pinned,g.upgrade_protection AS protection,
        g.state='complete' AND g.verified_at IS NOT NULL AND m.id IS NOT NULL AS verified,
        CASE WHEN m.id IS NOT NULL AND (g.state='complete' OR (
              g.state='incomplete'
              AND m.bucket='checklist-recovery' AND m.provider_version IS NULL
              AND g.id ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
              AND m.object_key='system/backups/'||g.id||'/manifest/'||m.id::text
        )) THEN jsonb_build_object('object_id',m.id,'bucket',m.bucket,
            'key',m.object_key,'object_revision',m.revision,'provider_version',m.provider_version,
            'size',m.size,'sha256',encode(m.sha256,'hex')) END AS locator,
        (COALESCE(dc.active, false)
         OR g.state='capturing'
         OR EXISTS(SELECT FROM checklist.backup_capture_barriers b
                   JOIN checklist.backup_generations active ON active.id=b.backup_id
                   WHERE b.state IN ('draining','capturing')
                     AND active.parent_backup_id=g.id)) AS direct_capture,
        (EXISTS(SELECT FROM checklist.storage_holds h WHERE h.kind='restore_backup'
                AND h.state='active' AND h.owner_reference_id=g.id)
         OR EXISTS(SELECT FROM checklist.backup_object_pins p
                   WHERE p.backup_id=g.id AND p.released_at IS NULL)) AS in_use
 FROM (SELECT id FROM page UNION ALL SELECT id FROM older) scanned
 JOIN checklist.backup_generations g ON g.id=scanned.id
 LEFT JOIN checklist.objects m ON m.id=g.manifest_object AND m.bucket_role='operator_recovery'
       AND m.state='available' AND g.manifest_sha256=m.sha256
 LEFT JOIN LATERAL (
     SELECT true AS active FROM checklist.backup_capture_locators c
      WHERE c.object_id=g.manifest_object AND c.released_at IS NULL
     LIMIT 1
 ) dc ON g.manifest_object IS NOT NULL
 ORDER BY g.created_at DESC,g.id COLLATE "C"
