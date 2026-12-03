SET LOCAL search_path TO checklist, pg_catalog;

-- One sealed capture can occupy an isolated destination incarnation.
CREATE TABLE move_import (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    target_incarnation uuid NOT NULL,
    source_incarnation uuid NOT NULL,
    source_snapshot sha256_digest NOT NULL,
    source_fence uuid NOT NULL,
    source_fence_digest sha256_digest NOT NULL,
    source_capture_manifest sha256_digest NOT NULL,
    manifest_digest sha256_digest NOT NULL,
    target_build sha256_digest NOT NULL,
    bucket text NOT NULL,
    object_namespace sha256_digest NOT NULL,
    namespace_token uuid NOT NULL,
    namespace_verified boolean NOT NULL DEFAULT false,
    staging_budget byte_count NOT NULL CHECK (staging_budget > 0),
    reserved_bytes byte_count NOT NULL DEFAULT 0 CHECK (reserved_bytes < staging_budget),
    projected_digest sha256_digest,
    approved_evidence sha256_digest,
    CHECK (target_incarnation <> source_incarnation),
    CHECK (approved_evidence IS NULL OR projected_digest IS NOT NULL)
);

-- Verified final copies are published into application rows after byte I/O.
-- For a multipart object, no part may be sent before its exact upload ID commits.
CREATE TABLE move_import_objects (
    object_key text COLLATE "C" PRIMARY KEY,
    digest sha256_digest NOT NULL,
    bytes byte_count NOT NULL,
    upload_id text,
    verified boolean NOT NULL DEFAULT false,
    CHECK (NOT verified OR upload_id IS NULL)
);

CREATE TABLE move_import_parts (
    path text COLLATE "C" PRIMARY KEY,
    digest sha256_digest NOT NULL,
    bytes byte_count NOT NULL,
    row_count byte_count NOT NULL,
    object_key text COLLATE "C",
    CHECK (object_key IS NULL OR row_count = 0)
);

-- RFC 8785 source rows are private binary history. Keys and canonical JSON can
-- contain a Unicode NUL that PostgreSQL text and jsonb cannot represent.
CREATE TABLE move_import_rows (
    part text COLLATE "C" NOT NULL REFERENCES move_import_parts(path),
    ordinal bigint NOT NULL CHECK (ordinal > 0),
    identity bytea NOT NULL,
    source_order bigint UNIQUE,
    line bytea NOT NULL CHECK (octet_length(line) BETWEEN 2 AND 16777216),
    PRIMARY KEY (part,ordinal),
    UNIQUE (identity)
);

-- The existing cutover helper may still be used for non-move installs. An
-- importing installation with a sealed bundle requires its recorded evidence.
CREATE FUNCTION reject_unverified_move_promotion() RETURNS trigger
LANGUAGE plpgsql SET search_path TO checklist, pg_catalog AS $$
BEGIN
    IF EXISTS (
        SELECT FROM move_import
        WHERE target_incarnation = NEW.target_incarnation
          AND (source_snapshot <> NEW.source_snapshot_id OR source_fence <> NEW.source_fence_id
               OR projected_digest IS NULL OR NOT namespace_verified
               OR (NEW.promoted_at IS NOT NULL AND approved_evidence IS NULL))
    ) THEN
        RAISE EXCEPTION 'move promotion evidence required' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER require_move_promotion_evidence
    BEFORE INSERT OR UPDATE ON promotion_boundary
    FOR EACH ROW EXECUTE FUNCTION reject_unverified_move_promotion();

-- Private overflow preserves old receipt envelopes for the recovery and
-- parity readers. Imported jobs remain outside native dispatch.
ALTER TABLE storage_jobs ADD COLUMN legacy_payload_id uuid REFERENCES payloads;
