-- CL-696: index the reads that background workers repeat, so they stop scanning
-- storage_job_items. Each index is built inside this migration transaction with a
-- plain CREATE INDEX: a SHARE lock, so writers of the two tables wait and reads go
-- on. On a production-shaped copy (1.72 M items) the build took about 35 s.
SET LOCAL search_path TO checklist, pg_catalog;
SET LOCAL maintenance_work_mem = '256MB';

-- The index key of one reference token: a 64-bit hash of its bytes, the hash
-- that hash partitioning uses. Equal tokens have equal keys, so an index probe
-- finds a superset of the exact matches; the match rechecks each candidate.
-- An 8-byte key keeps the index small and fits any token length.
CREATE FUNCTION reference_token_key(token text) RETURNS bigint
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
RETURN hashtextextended(token COLLATE "C", 0);

-- The keys of every token the storage-job reference match reads in a JSON
-- document: each string value and each object key, at any depth
-- (`strict $.**`, as in `job_edges.sql`).
CREATE FUNCTION reference_tokens(doc jsonb) RETURNS bigint[]
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
BEGIN ATOMIC
    SELECT COALESCE(array_agg(DISTINCT checklist.reference_token_key(token.value)), '{}')
    FROM jsonb_path_query(doc, 'strict $.**') AS node(value)
    CROSS JOIN LATERAL (
        SELECT key FROM jsonb_object_keys(
            CASE jsonb_typeof(node.value) WHEN 'object' THEN node.value ELSE '{}'::jsonb END) AS key
        UNION ALL
        SELECT node.value #>> '{}' WHERE jsonb_typeof(node.value) = 'string'
    ) AS token(value);
END;

-- The index keys of a target list, to probe the token indexes. A planner
-- folds this call on a constant list, so it can estimate the probe.
CREATE FUNCTION reference_token_keys(targets text[]) RETURNS bigint[]
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
BEGIN ATOMIC
    SELECT array_agg(checklist.reference_token_key(target)) FROM unnest(targets) AS target;
END;

-- A storage-job header as the reference match reads it: every column. Times
-- render in UTC, as in every store transaction, so the document and its index
-- keys never depend on the session time zone. A new storage_jobs column changes
-- every document, so the migration that adds one rebuilds storage_jobs_reference_idx.
CREATE FUNCTION storage_job_document(job storage_jobs) RETURNS jsonb
LANGUAGE sql IMMUTABLE PARALLEL SAFE SET TimeZone = 'UTC'
RETURN to_jsonb(job);

-- The retained headers the match reads (`job_edges.sql` excludes these kinds).
CREATE INDEX storage_jobs_reference_idx ON storage_jobs
    USING gin (reference_tokens(storage_job_document(storage_jobs)))
    WHERE kind NOT IN ('ticket_object_delete','ticket_cleanup_pass');

-- Every item descriptor; the match joins the retained headers.
CREATE INDEX storage_job_items_reference_idx ON storage_job_items
    USING gin (reference_tokens(descriptor));

-- Items that wait for a backup of their object (`requeue_backup_waiters`).
CREATE INDEX storage_job_items_backup_wait_idx ON storage_job_items (job_id)
    WHERE state = 'retained' AND reason = 'backup_required';
