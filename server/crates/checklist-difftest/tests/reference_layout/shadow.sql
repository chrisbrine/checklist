-- CL-712 prototype maintenance. refproto.index_source repeats the control flow
-- and token walk of checklist.index_epic_reference_source (070218) and
-- maintain_epic_reference_row (070220), and writes one compact layout instead
-- of epic_incoming_refs. Unproven sources go to refproto.unproven_sources so the
-- oracle can compare them with checklist.epic_unproven_sources.
CREATE SCHEMA refproto;
CREATE TABLE refproto.unproven_sources (LIKE checklist.epic_unproven_sources INCLUDING ALL);
-- Oracle probes and the decisions each layout reached for them.
CREATE TABLE refproto.probes (id integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY, project text, keys text[] NOT NULL);
CREATE TABLE refproto.decisions (layout text NOT NULL, consumer text NOT NULL, probe integer NOT NULL, result text);

-- The keys and the string values of a projection, each distinct, 1..512 bytes.
CREATE FUNCTION refproto.document_tokens(projection jsonb, OUT keys text[], OUT vals text[])
LANGUAGE sql IMMUTABLE AS $$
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
    )
    SELECT
        ARRAY(SELECT DISTINCT key COLLATE "C" FROM walk
              WHERE key IS NOT NULL AND octet_length(key) BETWEEN 1 AND 512),
        ARRAY(SELECT DISTINCT (value #>> '{}') COLLATE "C" FROM walk
              WHERE jsonb_typeof(value) = 'string' AND octet_length(value #>> '{}') BETWEEN 1 AND 512)
$$;

CREATE FUNCTION refproto.apply(layout text, kind text, source text, project text, keys text[], vals text[])
RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    CASE layout
        WHEN 'l0_current' THEN PERFORM l0_current.apply(kind, source, project, keys, vals);
        WHEN 'l1_edges' THEN PERFORM l1_edges.apply(kind, source, project, keys, vals);
        WHEN 'l2_arrays' THEN PERFORM l2_arrays.apply(kind, source, project, keys, vals);
        WHEN 'l3_shape_edges' THEN PERFORM l3_shape_edges.apply(kind, source, project, keys, vals);
        WHEN 'l4_shape_arrays' THEN PERFORM l4_shape_arrays.apply(kind, source, project, keys, vals);
    END CASE;
END
$$;

-- The reason a detached payload or an oversized envelope cannot be proved, or
-- NULL with the full projection (envelope plus valid detached payloads).
CREATE FUNCTION refproto.projection(envelope jsonb, OUT reason text, OUT projection jsonb)
LANGUAGE plpgsql STABLE SET search_path = checklist, pg_catalog AS $$
DECLARE
    payload_key uuid;
    payload_data bytea;
    expected_count integer;
    actual_count integer;
    expected_size bigint;
    expected_digest bytea;
BEGIN
    projection := jsonb_build_array(envelope);
    IF octet_length(envelope::text) > 2000000 THEN
        reason := 'payload_too_large';
        RETURN;
    END IF;
    FOREACH payload_key IN ARRAY ARRAY[(envelope->>'payload_id')::uuid, (envelope->>'form_payload_id')::uuid] LOOP
        CONTINUE WHEN payload_key IS NULL;
        SELECT p.bytes, p.part_count, p.sha256 INTO expected_size, expected_count, expected_digest
        FROM payloads p WHERE p.id = payload_key;
        IF expected_size > 2000000 THEN
            reason := 'payload_too_large';
            RETURN;
        END IF;
        SELECT string_agg(pp.data, ''::bytea ORDER BY pp.ordinal), count(*) INTO payload_data, actual_count
        FROM payload_parts pp WHERE pp.payload_id = payload_key AND pp.ordinal < expected_count;
        IF expected_size IS NULL OR actual_count <> expected_count
            OR octet_length(payload_data) IS DISTINCT FROM expected_size
            OR sha256(payload_data) IS DISTINCT FROM expected_digest THEN
            reason := 'invalid_payload';
            RETURN;
        END IF;
        BEGIN
            projection := projection || jsonb_build_array(convert_from(payload_data, 'UTF8')::jsonb);
        EXCEPTION WHEN data_exception THEN
            reason := 'invalid_payload';
            RETURN;
        END;
    END LOOP;
END
$$;

CREATE FUNCTION refproto.set_unproven(kind text, source text, project text, why text)
RETURNS void LANGUAGE sql AS $$
    DELETE FROM refproto.unproven_sources u
    WHERE u.source_project_id IS NOT DISTINCT FROM project AND u.source_kind = kind AND u.source_id = source
      AND u.reason IS DISTINCT FROM why;
    INSERT INTO refproto.unproven_sources (source_kind, source_id, source_project_id, reason)
    SELECT kind, source, project, why WHERE why IS NOT NULL
    ON CONFLICT DO NOTHING;
$$;

CREATE FUNCTION refproto.index_source(layout text, kind text, source text, project text, envelope jsonb)
RETURNS void LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    proof record;
    tokens record;
BEGIN
    IF envelope IS NULL THEN
        PERFORM refproto.apply(layout, kind, source, project, '{}', '{}');
        PERFORM refproto.set_unproven(kind, source, project, NULL);
        RETURN;
    END IF;
    SELECT * INTO proof FROM refproto.projection(envelope);
    IF proof.reason IS NOT NULL THEN
        IF EXISTS (SELECT 1 FROM retired_epic_targets) THEN
            RAISE EXCEPTION USING ERRCODE='23503', MESSAGE='cannot prove references against retired Epic targets';
        END IF;
        PERFORM refproto.apply(layout, kind, source, project, '{}', '{}');
        PERFORM refproto.set_unproven(kind, source, project, proof.reason);
        RETURN;
    END IF;
    SELECT * INTO tokens FROM refproto.document_tokens(proof.projection);
    IF EXISTS (SELECT 1 FROM retired_epic_targets
               WHERE target = ANY(tokens.keys) OR target = ANY(tokens.vals)) THEN
        RAISE EXCEPTION USING ERRCODE='23503', MESSAGE='reference to a retired Epic or event';
    END IF;
    PERFORM refproto.set_unproven(kind, source, project, NULL);
    PERFORM refproto.apply(layout, kind, source, project, tokens.keys, tokens.vals);
END
$$;
