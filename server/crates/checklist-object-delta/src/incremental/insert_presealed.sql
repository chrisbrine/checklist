INSERT INTO checklist.backup_sealed_objects(
    object_id, sha256, size, locator, source_locator,
    sealed_at, verified_at
)
SELECT id, sha, sz, loc, src, clock_timestamp(), clock_timestamp()
FROM unnest($1::uuid[], $2::bytea[], $3::bigint[], $4::text[], $5::jsonb[])
     AS t(id, sha, sz, loc, src)
ON CONFLICT (object_id, sha256) DO NOTHING
