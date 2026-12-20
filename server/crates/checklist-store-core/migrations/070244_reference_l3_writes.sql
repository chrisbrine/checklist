-- CL-769 phase A: maintenance of the L3 reference layout (070243), shared by the dual
-- write (070245), the importer's Epic proofs and the backfill (070246). Every set
-- operation on target strings compares bytewise (COLLATE "C"), as entity_id does.
SET LOCAL search_path TO checklist, pg_catalog;

-- Whether L3 is maintained: from the migration on, until epic_ref_l3_disable().
CREATE FUNCTION epic_ref_l3_enabled() RETURNS boolean
LANGUAGE sql STABLE SET search_path = checklist, pg_catalog AS $$
    SELECT coalesce((SELECT l.l3_writes FROM epic_ref_layout l WHERE l.singleton), true)
$$;

-- The keys and the string values of a source's reference projection (its envelope plus
-- every valid detached payload), each distinct and 1..512 bytes, or the reason the source
-- cannot be proved. The same projection, checks and walk as index_epic_reference_source in
-- 070218, which indexed keys and values together; the union of both arrays is that set.
CREATE FUNCTION epic_reference_tokens(envelope jsonb, OUT reason text, OUT keys text[], OUT vals text[])
LANGUAGE plpgsql STABLE SET search_path = checklist, pg_catalog AS $$
DECLARE
    -- Cast before the size check, as 070218 does, so a malformed ID raises the same error.
    source_payloads uuid[] := ARRAY[(envelope->>'payload_id')::uuid, (envelope->>'form_payload_id')::uuid];
    projection jsonb := jsonb_build_array(envelope);
    payload_key uuid;
    payload_data bytea;
    expected_count integer;
    actual_count integer;
    expected_size bigint;
    expected_digest bytea;
BEGIN
    IF octet_length(envelope::text) > 2000000 THEN
        reason := 'payload_too_large';
        RETURN;
    END IF;
    FOREACH payload_key IN ARRAY source_payloads LOOP
        CONTINUE WHEN payload_key IS NULL;
        SELECT p.bytes, p.part_count, p.sha256 INTO expected_size, expected_count, expected_digest
        FROM payloads p WHERE p.id = payload_key;
        IF expected_size > 2000000 THEN
            reason := 'payload_too_large';
            RETURN;
        END IF;
        SELECT string_agg(pp.data, ''::bytea ORDER BY pp.ordinal), count(*)
        INTO payload_data, actual_count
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
    ), tokens AS (
        SELECT key COLLATE "C" AS token, true AS is_key FROM walk WHERE key IS NOT NULL
        UNION ALL
        SELECT (value #>> '{}') COLLATE "C", false FROM walk WHERE jsonb_typeof(value) = 'string'
    )
    SELECT coalesce(array_agg(DISTINCT token) FILTER (WHERE is_key), ARRAY[]::text[]),
           coalesce(array_agg(DISTINCT token) FILTER (WHERE NOT is_key), ARRAY[]::text[])
    INTO keys, vals
    FROM tokens WHERE octet_length(token) BETWEEN 1 AND 512;
END
$$;

-- The sorted dictionary IDs of distinct tokens, adding the missing ones. Under READ
-- COMMITTED a token that a concurrent writer committed after this statement's snapshot is
-- found by the last SELECT. A token still invisible (REPEATABLE READ) fails with 40001 and
-- the command retries; no edge is ever written without its dictionary row.
CREATE FUNCTION epic_ref_target_ids(tokens text[]) RETURNS bigint[]
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    found bigint[];
    added bigint[];
BEGIN
    IF cardinality(tokens) = 0 THEN
        RETURN ARRAY[]::bigint[];
    END IF;
    SELECT coalesce(array_agg(t.id), ARRAY[]::bigint[]) INTO found
    FROM epic_ref_targets t WHERE t.target = ANY(tokens);
    IF cardinality(found) < cardinality(tokens) THEN
        WITH inserted AS (
            INSERT INTO epic_ref_targets (target)
            SELECT token FROM unnest(tokens) token
            WHERE NOT EXISTS (SELECT FROM epic_ref_targets t WHERE t.target = token)
            ON CONFLICT (target) DO NOTHING RETURNING id)
        SELECT coalesce(array_agg(i.id), ARRAY[]::bigint[]) INTO added FROM inserted i;
        found := found || added;
    END IF;
    IF cardinality(found) < cardinality(tokens) THEN
        SELECT coalesce(array_agg(t.id), ARRAY[]::bigint[]) INTO found
        FROM epic_ref_targets t WHERE t.target = ANY(tokens);
    END IF;
    IF cardinality(found) <> cardinality(tokens) THEN
        RAISE EXCEPTION USING ERRCODE = '40001', MESSAGE = 'reference dictionary changed concurrently';
    END IF;
    RETURN ARRAY(SELECT i FROM unnest(found) i ORDER BY i);
END
$$;

-- The shape of a source's distinct keys, adding it when new; NULL for no keys. A shape is
-- found by the SHA-256 of its hex-encoded keys in bytewise order and confirmed exactly by
-- its stored key strings, so known shapes never touch the dictionary. Only the inserting
-- transaction writes a shape's key rows, so a visible shape always has all of them.
CREATE FUNCTION epic_ref_shape_id(keys text[]) RETURNS bigint
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    sorted text[];
    sum bytea;
    found bigint;
BEGIN
    IF cardinality(keys) = 0 THEN
        RETURN NULL;
    END IF;
    sorted := ARRAY(SELECT k COLLATE "C" FROM unnest(keys) k ORDER BY 1);
    sum := sha256(convert_to(array_to_string(
        ARRAY(SELECT encode(convert_to(k, 'UTF8'), 'hex') FROM unnest(sorted) k), ','), 'UTF8'));
    SELECT s.id INTO found FROM epic_ref_shapes s WHERE s.digest = sum AND s.key_strings = sorted;
    IF found IS NOT NULL THEN
        RETURN found;
    END IF;
    INSERT INTO epic_ref_shapes (digest, key_strings) VALUES (sum, sorted)
    ON CONFLICT (digest) DO NOTHING RETURNING id INTO found;
    IF found IS NOT NULL THEN
        INSERT INTO epic_ref_shape_keys (shape, target) SELECT found, unnest(epic_ref_target_ids(sorted));
        RETURN found;
    END IF;
    SELECT s.id INTO found FROM epic_ref_shapes s WHERE s.digest = sum AND s.key_strings = sorted;
    IF found IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '40001', MESSAGE = 'reference shapes changed concurrently';
    END IF;
    RETURN found;
END
$$;

-- One source's L3 row, through the unique (project, kind, source) index; a NULL project
-- matches only the NULL-scope row.
CREATE FUNCTION epic_ref_source(kind text, source text, project text, OUT id bigint, OUT shape bigint)
LANGUAGE sql STABLE SET search_path = checklist, pg_catalog AS $$
    SELECT s.id, s.shape FROM epic_ref_sources s
    WHERE s.source_project_id = project AND s.source_kind = kind AND s.source_id = source
    UNION ALL
    SELECT s.id, s.shape FROM epic_ref_sources s
    WHERE project IS NULL AND s.source_project_id IS NULL AND s.source_kind = kind AND s.source_id = source
$$;

-- A new L3 source row. A concurrent writer of the same source wins; this one retries.
CREATE FUNCTION epic_ref_source_insert(kind text, source text, project text, form bigint) RETURNS bigint
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    sid bigint;
BEGIN
    INSERT INTO epic_ref_sources (source_kind, source_id, source_project_id, shape)
    VALUES (kind, source, project, form)
    ON CONFLICT DO NOTHING RETURNING id INTO sid;
    IF sid IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '40001', MESSAGE = 'reference source changed concurrently';
    END IF;
    RETURN sid;
END
$$;

-- Make a source's L3 edge set exactly keys plus vals: keys become its shape, and each
-- value that is not also a key becomes one edge row. Empty keys and vals remove the source.
CREATE FUNCTION epic_ref_l3_apply(kind text, source text, project text, keys text[], vals text[])
RETURNS void LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    src record;
    form bigint;
    want bigint[];
    have bigint[];
BEGIN
    SELECT * INTO src FROM epic_ref_source(kind, source, project);
    IF cardinality(keys) = 0 AND cardinality(vals) = 0 THEN
        IF src.id IS NOT NULL THEN
            DELETE FROM epic_ref_edges e WHERE e.source = src.id;
            DELETE FROM epic_ref_sources s WHERE s.id = src.id;
        END IF;
        RETURN;
    END IF;
    form := epic_ref_shape_id(keys);
    want := epic_ref_target_ids(ARRAY(
        SELECT v COLLATE "C" FROM unnest(vals) v EXCEPT SELECT k COLLATE "C" FROM unnest(keys) k));
    IF src.id IS NULL THEN
        src.id := epic_ref_source_insert(kind, source, project, form);
        INSERT INTO epic_ref_edges (source, target) SELECT src.id, unnest(want);
        RETURN;
    END IF;
    IF src.shape IS DISTINCT FROM form THEN
        UPDATE epic_ref_sources s SET shape = form WHERE s.id = src.id;
    END IF;
    SELECT coalesce(array_agg(e.target ORDER BY e.target), ARRAY[]::bigint[]) INTO have
    FROM epic_ref_edges e WHERE e.source = src.id;
    IF have <> want THEN
        DELETE FROM epic_ref_edges e WHERE e.source = src.id
          AND e.target = ANY(ARRAY(SELECT unnest(have) EXCEPT SELECT unnest(want)));
        INSERT INTO epic_ref_edges (source, target)
        SELECT src.id, added FROM (SELECT unnest(want) EXCEPT SELECT unnest(have)) a(added);
    END IF;
END
$$;

-- The dual write's change to a source whose L0 set existed: nothing when the set is the
-- same; only the added and removed values when the shape is the same (with L3 equal to L0
-- before the write, no key of an unchanged shape is ever added or removed); otherwise, or
-- when L3 does not hold the source yet, the full apply.
CREATE FUNCTION epic_ref_l3_update(kind text, source text, project text, keys text[], vals text[],
                                   removed text[], added text[])
RETURNS void LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    src record;
BEGIN
    IF removed IS NULL AND added IS NULL THEN
        RETURN;
    END IF;
    SELECT * INTO src FROM epic_ref_source(kind, source, project);
    IF src.id IS NULL OR src.shape IS DISTINCT FROM epic_ref_shape_id(keys) THEN
        PERFORM epic_ref_l3_apply(kind, source, project, keys, vals);
        RETURN;
    END IF;
    IF removed IS NOT NULL THEN
        DELETE FROM epic_ref_edges e
        USING epic_ref_targets t
        WHERE e.source = src.id AND e.target = t.id AND t.target = ANY(removed);
    END IF;
    IF added IS NOT NULL THEN
        INSERT INTO epic_ref_edges (source, target)
        SELECT src.id, unnest(epic_ref_target_ids(added))
        ON CONFLICT DO NOTHING;
    END IF;
END
$$;

-- Add targets to a source's L3 edge set without removing any, as a value unless the
-- source's shape already holds it as a key. The importer's Epic proofs and the backfill's
-- copy of sources without a structural row use it.
CREATE FUNCTION epic_ref_l3_add_values(kind text, source text, project text, targets text[])
RETURNS void LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    src record;
    ids bigint[];
BEGIN
    IF cardinality(targets) = 0 OR NOT epic_ref_l3_enabled() THEN
        RETURN;
    END IF;
    ids := epic_ref_target_ids(ARRAY(SELECT DISTINCT t COLLATE "C" FROM unnest(targets) t));
    SELECT * INTO src FROM epic_ref_source(kind, source, project);
    IF src.id IS NULL THEN
        src.id := epic_ref_source_insert(kind, source, project, NULL);
    END IF;
    INSERT INTO epic_ref_edges (source, target)
    SELECT src.id, i FROM unnest(ids) i
    WHERE src.shape IS NULL
       OR NOT EXISTS (SELECT FROM epic_ref_shape_keys k WHERE k.shape = src.shape AND k.target = i)
    ON CONFLICT DO NOTHING;
END
$$;
