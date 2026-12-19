-- Persisted reference proofs for oversized record sources (CL-713).
--
-- A record whose detached payload is over 2,000,000 bytes stays outside the structural
-- index as an `epic_unproven_sources` row with reason `payload_too_large`. A retention
-- proof used to resolve each such source ID across five record families and stream and
-- parse its whole body on every plan. A row here keeps, per source, the resolved record
-- (`family`, `record_id`) and what one exact read of its body proved: the payload's ID,
-- size, SHA-256 and part count, a fingerprint of the part row versions, the extraction
-- version, and the 64-bit hash of every decoded JSON string of 1 to 512 bytes in the body.
-- `matched_tokens` lists the tokens an exact read found in that same body.
--
-- The planner uses a row only while every one of those facts still describes the current
-- record, and reads the record's envelope exactly each time. Anything else (no row, another
-- version or binding, a changed payload or part) is revalidated exactly, and the planner
-- then replaces the row. The rows are derived data: the table starts empty and the planner
-- deletes rows whose source is no longer an oversized record source.
--
-- Additive and idempotent. On production (3,883 payloads, 89 over 2,000,000 bytes, no
-- oversized record source) it runs in well under a second; only `payloads_oversized_idx`
-- reads a table, and it holds a SHARE lock on `payloads` while it builds.
SET LOCAL search_path TO checklist, pg_catalog;

-- The guard keeps the migration safe to run again; the move verifier reads the table
-- definition from the CREATE TABLE line, so it stays at the start of a line.
DO $$
BEGIN
IF to_regclass('checklist.retention_record_proofs') IS NULL THEN
CREATE TABLE checklist.retention_record_proofs (
    source_project_id entity_id NOT NULL,
    source_id entity_id NOT NULL,
    extraction_version smallint NOT NULL CHECK (extraction_version > 0),
    family text COLLATE "C" NOT NULL CHECK (family IN (
        'manifests', 'project_revisions', 'workflow_records', 'import_records', 'media_records'
    )),
    record_id entity_id NOT NULL,
    payload_id uuid NOT NULL,
    payload_bytes bigint NOT NULL CHECK (payload_bytes > 2000000),
    payload_sha256 sha256_digest NOT NULL,
    payload_parts integer NOT NULL CHECK (payload_parts BETWEEN 1 AND 64),
    parts_fingerprint sha256_digest NOT NULL,
    token_hashes bigint[] NOT NULL CHECK (array_position(token_hashes, NULL) IS NULL),
    matched_tokens text[] NOT NULL DEFAULT '{}' CHECK (array_position(matched_tokens, NULL) IS NULL),
    verified_at timestamptz NOT NULL DEFAULT statement_timestamp(),
    CONSTRAINT retention_record_proofs_pk PRIMARY KEY (source_project_id, source_id)
);
END IF;
END $$;

-- A plan probes the hashes of its targets through this index (`large_record_proof_hits.sql`),
-- so it reads only the matching proofs and never detoasts the other token arrays.
CREATE INDEX IF NOT EXISTS retention_record_proofs_tokens_idx
    ON checklist.retention_record_proofs USING gin (token_hashes) WITH (fastupdate = off);

-- Only a record with a payload over 2,000,000 bytes can be an oversized record source, so
-- resolving one starts from these payloads instead of every row of the five families.
CREATE INDEX IF NOT EXISTS payloads_oversized_idx
    ON checklist.payloads (id) WHERE bytes > 2000000;

-- Every role that reads the oversized source markers reads the proofs; every role that writes
-- the markers (record writers and the retention planner) also writes them.
DO $$
DECLARE grantee text;
BEGIN
    FOR grantee IN
        SELECT DISTINCT r.rolname
        FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        CROSS JOIN LATERAL aclexplode(c.relacl) a
        JOIN pg_roles r ON r.oid = a.grantee
        WHERE n.nspname = 'checklist' AND c.relname = 'epic_unproven_sources'
          AND a.privilege_type = 'SELECT'
    LOOP
        EXECUTE format('GRANT SELECT ON TABLE checklist.retention_record_proofs TO %I', grantee);
    END LOOP;
    FOR grantee IN
        SELECT DISTINCT r.rolname
        FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        CROSS JOIN LATERAL aclexplode(c.relacl) a
        JOIN pg_roles r ON r.oid = a.grantee
        WHERE n.nspname = 'checklist' AND c.relname = 'epic_unproven_sources'
          AND a.privilege_type IN ('INSERT', 'UPDATE', 'DELETE')
    LOOP
        EXECUTE format(
            'GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE checklist.retention_record_proofs TO %I',
            grantee
        );
    END LOOP;
END $$;
