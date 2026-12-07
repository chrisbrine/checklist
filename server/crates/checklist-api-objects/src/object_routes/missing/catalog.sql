-- The move retains historical catalogs as content-addressed import blobs.
-- Seek receipt IDs before decoding descriptors or looking up exact loss receipts.
WITH receipts AS MATERIALIZED (
    SELECT id, revision, details, payload_id
    FROM checklist.internal_receipts
    WHERE id > ($1::text COLLATE "C") AND ($3::text IS NULL OR id=$3)
      AND id LIKE 'backup-historical-catalog:%'
      AND project_id IS NULL AND family = 'legacy_backup_catalog' AND state = 'historical'
    ORDER BY id LIMIT $2
), descriptors AS MATERIALIZED (
    SELECT r.id, CASE WHEN r.payload_id IS NULL THEN r.details::jsonb
        WHEN p.bytes <= 262144 THEN checklist.retention_receipt_payload(r.payload_id)
        END AS body
    FROM receipts r LEFT JOIN checklist.payloads p ON p.id = r.payload_id
), catalogs AS MATERIALIZED (
    SELECT id, body->>'path' AS path, body->>'sha256' AS sha256, body->>'size' AS size
    FROM descriptors
    WHERE jsonb_typeof(body->'path') = 'string' AND octet_length(body->>'path') <= 1024
      AND jsonb_typeof(body->'sha256') = 'string' AND body->>'sha256' ~ '^[a-f0-9]{64}$'
      AND jsonb_typeof(body->'size') = 'number' AND pg_input_is_valid(body->>'size', 'bigint')
      AND body->>'size' ~ '^[0-9]+$'
)
SELECT r.id::text AS id, false AS active, NULL::uuid AS object, NULL::text AS representation,
       jsonb_build_object('family', 'historical_backup_catalog', 'record_id', r.id, 'revision', r.revision,
           'relative_path', c.path, 'sha256', c.sha256, 'size', c.size::bigint, 'bucket', m.bucket,
           'catalog_key', locator.key,
           'catalog_loss_id', CASE WHEN imported.verified AND NOT EXISTS (
               SELECT FROM checklist.backup_generations g
               WHERE g.id IN (locator.backup_id, lower(locator.backup_id))
               AND (g.pinned OR g.upgrade_protection IN ('current','prepared')
                   OR (g.state='complete' AND g.verified_at IS NOT NULL))
           ) THEN locator.loss_id END,
           'settled_loss', CASE WHEN l.details->>'authority' = 'metadata:' || r.id || ':historical_catalog'
              AND l.details->>'family' = 'historical_backup_catalog' AND l.details->>'record_id' = r.id
              AND l.details->>'relative_path' = c.path AND l.details->>'kind' = 'file'
              AND l.details->>'expected_sha256' = c.sha256 AND l.details->>'expected_size' = c.size
              AND l.details->'format' = '1'::jsonb AND l.details->'executable' = 'false'::jsonb
              AND l.details->>'link_target' IS NULL AND l.details->>'project_id' IS NULL
              AND l.details->>'task_id' IS NULL AND octet_length(l.details->>'found_at') <= 40
              THEN jsonb_build_object('found_at', l.details->'found_at',
                  'last_known_sha256', l.details->'last_known_sha256',
                  'last_known_size', l.details->'last_known_size') END) AS requirement
FROM receipts r
LEFT JOIN catalogs c ON c.id = r.id
LEFT JOIN checklist.move_import m ON m.singleton AND m.namespace_verified
LEFT JOIN LATERAL (
    SELECT substring(r.id FROM length('backup-historical-catalog:')+1) AS backup_id,
           CASE WHEN m.target_incarnation IS NOT NULL THEN
               format('system/imports/%s/%s/%s', m.target_incarnation, encode(m.manifest_digest, 'hex'), c.sha256)
           END AS key,
           'storage-managed-loss:' || encode(sha256(
               convert_to('metadata:' || r.id || ':historical_catalog', 'UTF8') || '\x00'::bytea ||
               convert_to(c.path, 'UTF8') || '\x00'::bytea || convert_to('file', 'UTF8') || '\x00'::bytea ||
               convert_to(c.sha256, 'UTF8') || '\x00'::bytea || convert_to(c.size, 'UTF8') ||
               '\x00'::bytea || convert_to('0', 'UTF8') || '\x00'::bytea), 'hex') AS loss_id
) locator ON c.id IS NOT NULL
LEFT JOIN checklist.move_import_objects imported ON imported.object_key=locator.key
    AND encode(imported.digest,'hex')=c.sha256 AND imported.bytes=c.size::bigint
LEFT JOIN checklist.workflow_records l ON c.id IS NOT NULL AND l.project_id IS NULL AND l.task_id IS NULL
    AND l.family = 'legacy_managed_loss' AND l.state = 'historical'
    AND l.id = locator.loss_id
ORDER BY r.id
