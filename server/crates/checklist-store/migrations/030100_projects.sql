-- Keep the proof index in the same transaction as its structural sources.
SET LOCAL search_path TO checklist, pg_catalog;

INSERT INTO epic_reference_fence (singleton,index_ready) VALUES (true,false);
INSERT INTO project_work_fences (project_id) SELECT id FROM projects ON CONFLICT DO NOTHING;
INSERT INTO project_removal_fences (project_id) SELECT id FROM projects ON CONFLICT DO NOTHING;

CREATE COLLATION ticket_search_default (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE COLLATION ticket_search_turkish (provider = icu, locale = 'tr-u-ks-level2', deterministic = false);
CREATE COLLATION ticket_search_azeri (provider = icu, locale = 'az-u-ks-level2', deterministic = false);
CREATE COLLATION ticket_label_order (provider = icu, locale = 'und-u-kn', deterministic = false);

CREATE FUNCTION ticket_contains(haystack text, needle_pattern text, locale text)
RETURNS boolean LANGUAGE sql IMMUTABLE STRICT
SET search_path = checklist, pg_catalog AS $$
    SELECT CASE split_part(replace(lower(locale),'_','-'),'-',1)
        WHEN 'tr' THEN haystack COLLATE ticket_search_turkish LIKE needle_pattern
        WHEN 'az' THEN haystack COLLATE ticket_search_azeri LIKE needle_pattern
        ELSE haystack COLLATE ticket_search_default LIKE needle_pattern
    END
$$;

-- Lock before the allocator touches installation, even for commands in other
-- fragments. Retention never deletes evidence while an Epic proof holds the row.
CREATE FUNCTION lock_epic_references() RETURNS trigger LANGUAGE plpgsql
SET search_path = checklist, pg_catalog AS $$
BEGIN
    PERFORM singleton FROM epic_reference_fence WHERE singleton FOR SHARE;
    RETURN NULL;
END
$$;
CREATE TRIGGER epic_references_before_event_allocation
    BEFORE UPDATE OF event_head ON installation
    FOR EACH STATEMENT EXECUTE FUNCTION lock_epic_references();

CREATE FUNCTION index_epic_reference_source(kind text, source entity_id, project entity_id, envelope jsonb)
RETURNS void LANGUAGE plpgsql
SET search_path = checklist, pg_catalog AS $$
DECLARE
    logical_payload text;
    source_payloads uuid[];
    payload_key uuid;
    reason text;
    tokens text[];
    payload_data bytea;
    expected_count integer;
    actual_count integer;
    expected_size bigint;
    expected_digest bytea;
    projection jsonb := jsonb_build_array(envelope);
BEGIN
    -- Separate the NULL case so both paths can seek the source prefix of
    -- the existing unique indexes. IS NOT DISTINCT FROM scans retained rows.
    IF project IS NULL THEN
        DELETE FROM epic_incoming_refs
        WHERE source_project_id IS NULL AND source_kind = kind AND source_id = source;
        DELETE FROM epic_unproven_sources
        WHERE source_project_id IS NULL AND source_kind = kind AND source_id = source;
    ELSE
        DELETE FROM epic_incoming_refs
        WHERE source_project_id = project AND source_kind = kind AND source_id = source;
        DELETE FROM epic_unproven_sources
        WHERE source_project_id = project AND source_kind = kind AND source_id = source;
    END IF;
    IF envelope IS NULL THEN RETURN; END IF;

    IF octet_length(envelope::text) > 2000000 THEN
        reason := 'payload_too_large';
    END IF;
    -- Chunk-backed records have an independent original byte count and digest.
    source_payloads := ARRAY[
        (envelope->>'payload_id')::uuid,
        (envelope->>'form_payload_id')::uuid
    ];
    FOREACH payload_key IN ARRAY source_payloads LOOP
        CONTINUE WHEN payload_key IS NULL OR reason IS NOT NULL;
        SELECT bytes,part_count,sha256 INTO expected_size,expected_count,expected_digest
        FROM payloads WHERE id=payload_key;
        IF expected_size > 2000000 THEN
            reason := 'payload_too_large';
            CONTINUE;
        END IF;
        SELECT string_agg(data,''::bytea ORDER BY ordinal),count(*)
        INTO payload_data,actual_count
        FROM payload_parts WHERE payload_id=payload_key AND ordinal<expected_count;
        IF expected_size IS NULL OR actual_count <> expected_count
            OR octet_length(payload_data) IS DISTINCT FROM expected_size
            OR sha256(payload_data) IS DISTINCT FROM expected_digest THEN
            reason := 'invalid_payload';
            CONTINUE;
        END IF;
        BEGIN
            logical_payload := convert_from(payload_data,'UTF8');
            projection := projection || jsonb_build_array(logical_payload::jsonb);
        EXCEPTION WHEN data_exception THEN
            reason := 'invalid_payload';
        END;
    END LOOP;
    IF reason IS NOT NULL THEN
        -- Once a target is retired an unprovable publication cannot establish
        -- that it avoids all retired targets.
        IF EXISTS (SELECT 1 FROM retired_epic_targets) THEN
            RAISE EXCEPTION USING ERRCODE='23503', MESSAGE='cannot prove references against retired Epic targets';
        END IF;
        INSERT INTO epic_unproven_sources VALUES (kind,source,project,reason);
        RETURN;
    END IF;

    -- Index literal strings and dictionary keys, including nested keys.
    WITH RECURSIVE walk(value, key) AS (
        SELECT projection, NULL::text
        UNION ALL
        SELECT children.value, children.key FROM walk
        CROSS JOIN LATERAL (
            SELECT item.value,item.key
            FROM jsonb_each(CASE jsonb_typeof(walk.value) WHEN 'object' THEN walk.value ELSE '{}'::jsonb END) item
            UNION ALL
            SELECT item.value,NULL::text
            FROM jsonb_array_elements(CASE jsonb_typeof(walk.value) WHEN 'array' THEN walk.value ELSE '[]'::jsonb END) item
        ) children
    ), candidates AS (
        SELECT key AS target FROM walk WHERE key IS NOT NULL
        UNION
        SELECT value #>> '{}' FROM walk WHERE jsonb_typeof(value)='string'
    )
    SELECT array_agg(target COLLATE "C") INTO tokens
    FROM candidates WHERE octet_length(target) BETWEEN 1 AND 512;

    IF EXISTS (SELECT 1 FROM retired_epic_targets WHERE target = ANY(tokens)) THEN
        RAISE EXCEPTION USING ERRCODE='23503', MESSAGE='reference to a retired Epic or event';
    END IF;
    INSERT INTO epic_incoming_refs (source_kind,source_id,source_project_id,target)
        SELECT kind,source,project,unnest(tokens);
END
$$;

-- Only Epic rows and events can be excluded from their own deletion proof.
-- Namespace other sources so equal legacy IDs in different families are kept.
CREATE FUNCTION epic_reference_source_id(family text, kind text, doc jsonb)
RETURNS entity_id LANGUAGE sql IMMUTABLE STRICT
SET search_path = checklist, pg_catalog AS $$
    SELECT CASE
        WHEN family='epics' OR kind='event' THEN doc->>'id'
        ELSE 'source:' || encode(sha256(convert_to(
            jsonb_build_array(family,CASE family
                WHEN 'batch_members' THEN jsonb_build_array(doc->'batch_id',doc->'ordinal')
                WHEN 'ticket_tags' THEN jsonb_build_array(doc->'ticket_id',doc->'tag_id')
                WHEN 'object_references' THEN jsonb_build_array(doc->'object_id',doc->'ref_kind',doc->'ref_id',doc->'representation')
                WHEN 'conversation_participants' THEN jsonb_build_array(doc->'conversation_id',doc->'session_id')
                ELSE doc->'id' END)::text,'UTF8')),'hex')
        END
$$;

CREATE FUNCTION epic_reference_document(kind text, doc jsonb)
RETURNS jsonb LANGUAGE sql STABLE STRICT
SET search_path = checklist, pg_catalog AS $$
    SELECT CASE WHEN kind='event' AND doc->>'kind'='epic_deleted'
        AND doc->>'entity_id'=doc->>'project_id' AND doc->'payload'->>'deleted'='true'
        AND EXISTS(SELECT 1 FROM retired_epic_targets WHERE target=doc->'payload'->>'epic_id')
        THEN doc #- '{payload,epic_id}' ELSE doc END
$$;

CREATE FUNCTION maintain_epic_reference_row() RETURNS trigger LANGUAGE plpgsql
SET search_path = checklist, pg_catalog AS $$
DECLARE
    doc jsonb;
    project entity_id;
    source entity_id;
    kind text := CASE WHEN TG_TABLE_NAME='events' OR TG_ARGV[0]='event' THEN 'event' ELSE 'record' END;
BEGIN
    IF TG_OP <> 'INSERT' THEN
        doc := to_jsonb(OLD);
        project := CASE WHEN TG_TABLE_NAME='projects' THEN doc->>'id' ELSE doc->>'project_id' END;
        source := epic_reference_source_id(TG_TABLE_NAME,kind,doc);
        PERFORM index_epic_reference_source(kind,source,project,NULL);
    END IF;
    IF TG_OP <> 'DELETE' THEN
        doc := to_jsonb(NEW);
        project := CASE WHEN TG_TABLE_NAME='projects' THEN doc->>'id' ELSE doc->>'project_id' END;
        source := epic_reference_source_id(TG_TABLE_NAME,kind,doc);
        PERFORM index_epic_reference_source(kind,source,project,epic_reference_document(kind,doc));
    END IF;
    RETURN NULL;
END
$$;

-- Partitioned-table row triggers propagate to later event partitions. Baseline
-- records may already exist when the 3A migration runs, so index them before
-- publishing readiness. Auth, transport, and command-result snapshots are
-- outside the structural history index.
DO $$
DECLARE
    source_table text;
    source_kind text;
BEGIN
    FOREACH source_table IN ARRAY ARRAY[
        'projects','statuses','tags','epics','triages','tickets','ticket_tags','relations',
        'triage_memberships','triage_orchestrations','attempts','manifests','review_requests','reviews',
        'findings','human_requests','request_responses','direction_dispositions','conversations',
        'conversation_participants','messages','handoffs','deliveries','attachments','objects',
        'object_references','storage_holds','project_revisions','batches','batch_members',
        'workflow_records','import_records','media_records','events'
    ] LOOP
        source_kind := CASE WHEN source_table='events' THEN 'event' ELSE 'record' END;
        EXECUTE format(
            'CREATE TRIGGER epic_ref_lock BEFORE INSERT OR UPDATE OR DELETE ON %I
             FOR EACH STATEMENT EXECUTE FUNCTION lock_epic_references()',source_table);
        EXECUTE format(
            'CREATE TRIGGER epic_ref_row AFTER INSERT OR UPDATE OR DELETE ON %I
             FOR EACH ROW EXECUTE FUNCTION maintain_epic_reference_row(%L)',source_table,source_kind);
        EXECUTE format(
            'SELECT index_epic_reference_source(%L,epic_reference_source_id(%L,%L,doc),
               doc->>%L,epic_reference_document(%L,doc))
             FROM %I t CROSS JOIN LATERAL (SELECT to_jsonb(t) doc) source',
            source_kind,source_table,source_kind,
            CASE WHEN source_table='projects' THEN 'id' ELSE 'project_id' END,
            source_kind,source_table);
    END LOOP;
END
$$;

UPDATE epic_reference_fence SET index_ready=true WHERE singleton;
