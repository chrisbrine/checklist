-- Avoid redundant DELETE passes and full token rewrites when updating Epic reference sources.
SET LOCAL search_path TO checklist, pg_catalog;

CREATE OR REPLACE FUNCTION index_epic_reference_source(kind text, source entity_id, project entity_id, envelope jsonb)
RETURNS void LANGUAGE plpgsql
SET search_path = checklist, pg_catalog AS $$
DECLARE
    logical_payload text;
    source_payloads uuid[];
    payload_key uuid;
    reason text;
    existing_reason text;
    tokens text[];
    existing_tokens text[];
    removed_tokens text[];
    added_tokens text[];
    payload_data bytea;
    expected_count integer;
    actual_count integer;
    expected_size bigint;
    expected_digest bytea;
    projection jsonb := jsonb_build_array(envelope);
BEGIN
    IF envelope IS NULL THEN
        -- Separate the NULL case so both paths seek the leading prefix of
        -- the existing NULLS NOT DISTINCT unique indexes.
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
        RETURN;
    END IF;

    IF octet_length(envelope::text) > 2000000 THEN
        reason := 'payload_too_large';
    END IF;

    source_payloads := ARRAY[
        (envelope->>'payload_id')::uuid,
        (envelope->>'form_payload_id')::uuid
    ];
    FOREACH payload_key IN ARRAY source_payloads LOOP
        EXIT WHEN reason IS NOT NULL;
        CONTINUE WHEN payload_key IS NULL;
        SELECT p.bytes, p.part_count, p.sha256
        INTO expected_size, expected_count, expected_digest
        FROM payloads p WHERE p.id = payload_key;
        IF expected_size > 2000000 THEN
            reason := 'payload_too_large';
            EXIT;
        END IF;
        SELECT string_agg(pp.data, ''::bytea ORDER BY pp.ordinal), count(*)
        INTO payload_data, actual_count
        FROM payload_parts pp WHERE pp.payload_id = payload_key AND pp.ordinal < expected_count;
        IF expected_size IS NULL OR actual_count <> expected_count
            OR octet_length(payload_data) IS DISTINCT FROM expected_size
            OR sha256(payload_data) IS DISTINCT FROM expected_digest THEN
            reason := 'invalid_payload';
            EXIT;
        END IF;
        BEGIN
            logical_payload := convert_from(payload_data, 'UTF8');
            projection := projection || jsonb_build_array(logical_payload::jsonb);
        EXCEPTION WHEN data_exception THEN
            reason := 'invalid_payload';
        END;
    END LOOP;

    IF reason IS NOT NULL THEN
        IF EXISTS (SELECT 1 FROM retired_epic_targets) THEN
            RAISE EXCEPTION USING ERRCODE='23503', MESSAGE='cannot prove references against retired Epic targets';
        END IF;
        IF project IS NULL THEN
            IF EXISTS (
                SELECT 1 FROM epic_incoming_refs
                WHERE source_project_id IS NULL AND source_kind = kind AND source_id = source
            ) THEN
                DELETE FROM epic_incoming_refs
                WHERE source_project_id IS NULL AND source_kind = kind AND source_id = source;
            END IF;
            SELECT u.reason INTO existing_reason FROM epic_unproven_sources u
            WHERE u.source_project_id IS NULL AND u.source_kind = kind AND u.source_id = source;
            IF existing_reason IS DISTINCT FROM reason THEN
                IF existing_reason IS NOT NULL THEN
                    DELETE FROM epic_unproven_sources
                    WHERE source_project_id IS NULL AND source_kind = kind AND source_id = source;
                END IF;
                INSERT INTO epic_unproven_sources (source_kind, source_id, source_project_id, reason)
                VALUES (kind, source, project, reason);
            END IF;
        ELSE
            IF EXISTS (
                SELECT 1 FROM epic_incoming_refs
                WHERE source_project_id = project AND source_kind = kind AND source_id = source
            ) THEN
                DELETE FROM epic_incoming_refs
                WHERE source_project_id = project AND source_kind = kind AND source_id = source;
            END IF;
            SELECT u.reason INTO existing_reason FROM epic_unproven_sources u
            WHERE u.source_project_id = project AND u.source_kind = kind AND u.source_id = source;
            IF existing_reason IS DISTINCT FROM reason THEN
                IF existing_reason IS NOT NULL THEN
                    DELETE FROM epic_unproven_sources
                    WHERE source_project_id = project AND source_kind = kind AND source_id = source;
                END IF;
                INSERT INTO epic_unproven_sources (source_kind, source_id, source_project_id, reason)
                VALUES (kind, source, project, reason);
            END IF;
        END IF;
        RETURN;
    END IF;

    WITH RECURSIVE walk(value, key) AS (
        SELECT projection, NULL::text
        UNION ALL
        SELECT children.value, children.key FROM walk
        CROSS JOIN LATERAL (
            SELECT item.value, item.key
            FROM jsonb_each(CASE jsonb_typeof(walk.value) WHEN 'object' THEN walk.value ELSE '{}'::jsonb END) item
            UNION ALL
            SELECT item.value, NULL::text
            FROM jsonb_array_elements(CASE jsonb_typeof(walk.value) WHEN 'array' THEN walk.value ELSE '[]'::jsonb END) item
        ) children
    ), candidates AS (
        SELECT key COLLATE "C" AS target FROM walk WHERE key IS NOT NULL
        UNION
        SELECT (value #>> '{}') COLLATE "C" FROM walk WHERE jsonb_typeof(value) = 'string'
    )
    SELECT coalesce(array_agg(target), ARRAY[]::text[]) INTO tokens
    FROM candidates WHERE octet_length(target) BETWEEN 1 AND 512;

    IF EXISTS (SELECT 1 FROM retired_epic_targets WHERE target = ANY(tokens)) THEN
        RAISE EXCEPTION USING ERRCODE='23503', MESSAGE='reference to a retired Epic or event';
    END IF;

    IF project IS NULL THEN
        IF EXISTS (
            SELECT 1 FROM epic_unproven_sources
            WHERE source_project_id IS NULL AND source_kind = kind AND source_id = source
        ) THEN
            DELETE FROM epic_unproven_sources
            WHERE source_project_id IS NULL AND source_kind = kind AND source_id = source;
        END IF;
        SELECT array_agg(e.target::text) INTO existing_tokens
        FROM epic_incoming_refs e
        WHERE e.source_project_id IS NULL AND e.source_kind = kind AND e.source_id = source;
    ELSE
        IF EXISTS (
            SELECT 1 FROM epic_unproven_sources
            WHERE source_project_id = project AND source_kind = kind AND source_id = source
        ) THEN
            DELETE FROM epic_unproven_sources
            WHERE source_project_id = project AND source_kind = kind AND source_id = source;
        END IF;
        SELECT array_agg(e.target::text) INTO existing_tokens
        FROM epic_incoming_refs e
        WHERE e.source_project_id = project AND e.source_kind = kind AND e.source_id = source;
    END IF;

    IF existing_tokens IS NULL THEN
        IF cardinality(tokens) > 0 THEN
            INSERT INTO epic_incoming_refs (source_kind, source_id, source_project_id, target)
            SELECT kind, source, project, unnest(tokens);
        END IF;
        RETURN;
    END IF;

    SELECT
        array_agg(o.old_t) FILTER (WHERE n.new_t IS NULL),
        array_agg(n.new_t) FILTER (WHERE o.old_t IS NULL)
    INTO removed_tokens, added_tokens
    FROM unnest(existing_tokens) AS o(old_t)
    FULL OUTER JOIN unnest(tokens) AS n(new_t)
        ON o.old_t COLLATE "C" = n.new_t COLLATE "C";

    IF removed_tokens IS NOT NULL THEN
        IF project IS NULL THEN
            DELETE FROM epic_incoming_refs
            WHERE source_project_id IS NULL AND source_kind = kind AND source_id = source
              AND target = ANY(removed_tokens);
        ELSE
            DELETE FROM epic_incoming_refs
            WHERE source_project_id = project AND source_kind = kind AND source_id = source
              AND target = ANY(removed_tokens);
        END IF;
    END IF;

    IF added_tokens IS NOT NULL THEN
        INSERT INTO epic_incoming_refs (source_kind, source_id, source_project_id, target)
        SELECT kind, source, project, unnest(added_tokens);
    END IF;
END
$$;

CREATE OR REPLACE FUNCTION maintain_epic_reference_row() RETURNS trigger LANGUAGE plpgsql
SET search_path = checklist, pg_catalog AS $$
DECLARE
    old_doc jsonb;
    new_doc jsonb;
    old_project entity_id;
    new_project entity_id;
    old_source entity_id;
    new_source entity_id;
    kind text := CASE WHEN TG_TABLE_NAME='events' OR TG_ARGV[0]='event' THEN 'event' ELSE 'record' END;
BEGIN
    IF TG_OP = 'DELETE' THEN
        old_doc := to_jsonb(OLD);
        old_project := CASE WHEN TG_TABLE_NAME='projects' THEN old_doc->>'id' ELSE old_doc->>'project_id' END;
        old_source := epic_reference_source_id(TG_TABLE_NAME, kind, old_doc);
        PERFORM index_epic_reference_source(kind, old_source, old_project, NULL);
        RETURN NULL;
    END IF;

    new_doc := to_jsonb(NEW);
    new_project := CASE WHEN TG_TABLE_NAME='projects' THEN new_doc->>'id' ELSE new_doc->>'project_id' END;
    new_source := epic_reference_source_id(TG_TABLE_NAME, kind, new_doc);

    IF TG_OP = 'UPDATE' THEN
        old_doc := to_jsonb(OLD);
        old_project := CASE WHEN TG_TABLE_NAME='projects' THEN old_doc->>'id' ELSE old_doc->>'project_id' END;
        old_source := epic_reference_source_id(TG_TABLE_NAME, kind, old_doc);
        IF old_project IS DISTINCT FROM new_project OR old_source IS DISTINCT FROM new_source THEN
            PERFORM index_epic_reference_source(kind, old_source, old_project, NULL);
        END IF;
    END IF;

    PERFORM index_epic_reference_source(kind, new_source, new_project, epic_reference_document(kind, new_doc));
    RETURN NULL;
END
$$;
