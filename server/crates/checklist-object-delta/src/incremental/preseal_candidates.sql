WITH preseal_page AS (
    SELECT o.id, o.bucket, o.state, o.bucket_role, o.object_key, o.trash_key,
           o.provider_version, o.trash_provider_version, o.size, o.sha256
    FROM checklist.objects o
    WHERE o.id >= $2
    ORDER BY o.id
    LIMIT 2049
), numbered AS (
    SELECT p.*, row_number() OVER (ORDER BY id) = 2049 AS resume
    FROM preseal_page p
), matches AS (
    SELECT o.id, o.bucket,
           CASE WHEN o.state = 'trashed' THEN o.trash_key ELSE o.object_key END AS key,
           o.size::bigint AS size, o.sha256::bytea AS sha256, o.resume,
           row_number() OVER (ORDER BY id) AS slot
    FROM numbered o
    WHERE o.resume OR (
        o.bucket_role = 'managed'
        AND o.state IN ('available', 'trashed')
        AND o.bucket = $1
        AND o.provider_version IS NULL
        AND (o.state <> 'trashed'
             OR (o.trash_key IS NOT NULL AND o.trash_provider_version IS NULL))
        AND (SELECT s.retiring_by_backup_id IS NOT NULL
                    OR (s.size = o.size AND s.removed_before_proof_order IS NULL)
             FROM checklist.backup_sealed_objects s
             WHERE s.object_id = o.id AND s.sha256 = o.sha256) IS NOT TRUE
    )
)
SELECT id, bucket, key, size, sha256, resume OR slot = $3 AS resume
FROM matches
WHERE slot <= $3
ORDER BY id
