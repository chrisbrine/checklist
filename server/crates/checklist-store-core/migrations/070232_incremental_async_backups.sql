-- CL-704: asynchronous, incremental backups with content-addressed sealed
-- objects, delta-only generation bookkeeping, and WAL-checkpoint metadata.
SET LOCAL search_path TO checklist, pg_catalog;

ALTER TABLE backup_generations
    ADD COLUMN parent_backup_id entity_id CONSTRAINT backup_generations_parent_backup_fk REFERENCES backup_generations,
    ADD COLUMN storage_format text NOT NULL DEFAULT 'full_v1'
        CHECK (storage_format IN ('full_v1', 'incremental_v2')),
    ADD COLUMN end_lsn text,
    ADD COLUMN base_backup_name text,
    ADD COLUMN object_manifest_digest sha256_digest;

CREATE INDEX backup_generations_parent_backup_idx
    ON backup_generations(parent_backup_id)
    WHERE parent_backup_id IS NOT NULL;

CREATE TABLE backup_sealed_objects (
    object_id uuid NOT NULL CONSTRAINT backup_sealed_objects_object_fk REFERENCES objects,
    sha256 sha256_digest NOT NULL,
    size byte_count NOT NULL,
    locator text NOT NULL
        CHECK (locator = 'system/objects/' || object_id::text || '/' || encode(sha256, 'hex')),
    source_locator small_json NOT NULL,
    first_backup_id entity_id CONSTRAINT backup_sealed_objects_first_backup_fk REFERENCES backup_generations,
    first_proof_order bigint,
    removed_before_proof_order bigint,
    retiring_by_backup_id entity_id CONSTRAINT backup_sealed_objects_retiring_backup_fk REFERENCES backup_generations,
    sealed_at timestamptz NOT NULL,
    verified_at timestamptz NOT NULL,
    CONSTRAINT backup_sealed_objects_pk PRIMARY KEY (object_id, sha256),
    CHECK (first_proof_order IS NULL OR first_proof_order > 0),
    CHECK (removed_before_proof_order IS NULL OR first_proof_order IS NULL
        OR removed_before_proof_order > first_proof_order)
);

CREATE INDEX backup_sealed_objects_live_idx
    ON backup_sealed_objects(object_id)
    WHERE removed_before_proof_order IS NULL AND retiring_by_backup_id IS NULL;

CREATE INDEX backup_sealed_objects_first_order_idx
    ON backup_sealed_objects(first_proof_order, object_id)
    WHERE first_proof_order IS NOT NULL;

CREATE INDEX backup_sealed_objects_removed_order_idx
    ON backup_sealed_objects(removed_before_proof_order, object_id)
    WHERE removed_before_proof_order IS NOT NULL;

CREATE INDEX backup_sealed_objects_retiring_idx
    ON backup_sealed_objects(retiring_by_backup_id, object_id)
    WHERE retiring_by_backup_id IS NOT NULL;

CREATE INDEX backup_sealed_objects_first_backup_idx
    ON backup_sealed_objects(first_backup_id)
    WHERE first_backup_id IS NOT NULL;

CREATE TABLE backup_generation_deltas (
    backup_id entity_id NOT NULL CONSTRAINT backup_generation_deltas_backup_fk REFERENCES backup_generations,
    object_id uuid NOT NULL CONSTRAINT backup_generation_deltas_object_fk REFERENCES objects,
    change text NOT NULL CHECK (change IN ('added', 'removed', 'relocated')),
    sha256 sha256_digest NOT NULL,
    size byte_count NOT NULL,
    locator text NOT NULL,
    source_locator small_json NOT NULL,
    verified_at timestamptz NOT NULL,
    CONSTRAINT backup_generation_deltas_pk PRIMARY KEY (backup_id, object_id)
);

CREATE INDEX backup_generation_deltas_object_idx
    ON backup_generation_deltas(object_id, backup_id);

CREATE TRIGGER retention_proof_lock
    BEFORE INSERT OR UPDATE OR DELETE ON backup_sealed_objects
    FOR EACH STATEMENT EXECUTE FUNCTION lock_epic_references();

CREATE TRIGGER retention_proof_lock
    BEFORE INSERT OR UPDATE OR DELETE ON backup_generation_deltas
    FOR EACH STATEMENT EXECUTE FUNCTION lock_epic_references();

CREATE FUNCTION object_sealed_backup_exists(
    target_id uuid,
    target_size byte_count,
    target_sha256 sha256_digest
) RETURNS boolean
LANGUAGE sql STABLE SET search_path = pg_catalog, checklist AS $$
    SELECT EXISTS (
        SELECT FROM backup_sealed_objects s
        JOIN cleanup_backup_generations g ON s.first_proof_order IS NOT NULL
          AND s.first_proof_order <= g.cleanup_proof_order
          AND (s.removed_before_proof_order IS NULL
               OR s.removed_before_proof_order > g.cleanup_proof_order)
        JOIN backup_generations generation ON generation.id = g.id
        JOIN objects m ON m.id = generation.manifest_object
        WHERE s.object_id = target_id
          AND (s.size, s.sha256) = (target_size, target_sha256)
          AND s.retiring_by_backup_id IS NULL
          AND generation.storage_format = 'incremental_v2'
          AND m.bucket_role = 'operator_recovery'
          AND m.state = 'available'
          AND m.sha256 = generation.manifest_sha256
    )
$$;

CREATE FUNCTION clear_object_reason_v2(target objects, at_time timestamptz) RETURNS text
LANGUAGE sql STABLE SET search_path = pg_catalog, checklist AS $$
    SELECT CASE
      WHEN base.reason = 'backup_required'
       AND object_sealed_backup_exists(target.id, target.size, target.sha256) THEN NULL
      ELSE base.reason
    END
    FROM (SELECT clear_object_reason(target, at_time) AS reason) base
$$;
