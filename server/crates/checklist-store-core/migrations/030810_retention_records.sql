SET LOCAL search_path TO checklist, pg_catalog;

-- Reuse the corpus fence for records that can affect retention without an
-- event. Retained previews can still protect related records and bytes.
DO $$
DECLARE
    source_table text;
BEGIN
    FOREACH source_table IN ARRAY ARRAY[
        'commands','operations','payloads','payload_parts','cleanup_previews',
        'storage_jobs','storage_job_items','storage_job_descriptor_pages',
        'owner_proofs','uploads','object_removal_intents','transfer_grants',
        'transfer_admissions','backup_capture_barriers','backup_capture_locators',
        'backup_generations','backup_objects','backup_object_pins',
        'portable_exports','portable_export_items','delivery_effect_attempts',
        'worker_jobs','historical_file_scopes','reservations','manifest_contributors',
        'query_snapshots','project_cleanup_heads'
    ] LOOP
        EXECUTE format(
            'CREATE TRIGGER retention_proof_lock BEFORE INSERT OR UPDATE OR DELETE ON %I
             FOR EACH STATEMENT EXECUTE FUNCTION lock_epic_references()', source_table);
    END LOOP;
END
$$;

-- A link can be newly published for an older object. Record the link time
-- atomically and leave pre-existing links without a fabricated activity time.
ALTER TABLE object_references ADD COLUMN linked_at timestamptz;
ALTER TABLE object_references ALTER COLUMN linked_at SET DEFAULT clock_timestamp();
CREATE INDEX object_references_ticket_activity_idx
    ON object_references(project_id,ticket_id,linked_at)
    WHERE active AND linked_at IS NOT NULL;

-- Exact token matching. PostgreSQL decodes JSON escapes before comparing;
-- quoted substrings, numeric literals and longer IDs do not count.
CREATE FUNCTION retention_references(doc jsonb, keys text[])
RETURNS boolean LANGUAGE sql IMMUTABLE STRICT
SET search_path = checklist, pg_catalog AS $$
    SELECT EXISTS (
        SELECT FROM jsonb_path_query(doc, 'strict $.**') AS tree(token)
        WHERE CASE jsonb_typeof(token)
            WHEN 'object' THEN token ?| keys
            WHEN 'string' THEN (token #>> '{}') COLLATE "C" = ANY(keys)
            ELSE false END
    )
$$;

-- A null projection means the detached body cannot be proved unrelated.
CREATE FUNCTION retention_receipt_payload(payload_key uuid)
RETURNS jsonb LANGUAGE plpgsql STABLE STRICT
SET search_path = checklist, pg_catalog AS $$
DECLARE
    expected payloads%ROWTYPE;
    raw bytea;
    ordinals integer[];
BEGIN
    SELECT * INTO expected FROM payloads WHERE id=payload_key;
    IF NOT FOUND THEN RETURN NULL; END IF;
    SELECT string_agg(data,''::bytea ORDER BY ordinal), array_agg(ordinal ORDER BY ordinal)
      INTO raw, ordinals FROM payload_parts WHERE payload_id=payload_key;
    IF ordinals IS DISTINCT FROM ARRAY(SELECT generate_series(0,expected.part_count-1))
       OR octet_length(raw) IS DISTINCT FROM expected.bytes
       OR sha256(raw) IS DISTINCT FROM expected.sha256 THEN RETURN NULL; END IF;
    RETURN convert_from(raw,'UTF8')::jsonb;
EXCEPTION WHEN data_exception OR program_limit_exceeded THEN
    RETURN NULL;
END
$$;

CREATE INDEX retention_cleanup_due_idx
    ON storage_jobs(project_id,task_id,kind,state,updated_at,id)
    WHERE kind IN ('archive_cleanup','ticket_object_delete');

CREATE INDEX retention_pass_order_idx ON storage_jobs(project_id,storage_order DESC)
    WHERE kind='ticket_cleanup_pass';
