-- CL-803 phase C: convert every L0-referencing helper, backfill guard, L3 disable/reset guard,
-- and parity validator to dynamic SQL so no catalog function breaks after epic_incoming_refs is
-- dropped (070258), while remaining fully functional during/after an online L0 rollback rebuild.
SET LOCAL search_path TO checklist, pg_catalog;

CREATE OR REPLACE FUNCTION epic_ref_l0_existing(kind text, source entity_id, project entity_id) RETURNS text[]
LANGUAGE plpgsql STABLE SET search_path = checklist, pg_catalog AS $$
DECLARE existing text[];
BEGIN
    IF to_regclass('checklist.epic_incoming_refs') IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000',
            MESSAGE = 'epic_incoming_refs is retired; run checklist.epic_ref_l0_rebuild_prepare() first';
    END IF;
    IF project IS NULL THEN
        EXECUTE 'SELECT array_agg(e.target::text) FROM checklist.epic_incoming_refs e
                 WHERE e.source_project_id IS NULL AND e.source_kind = $1 AND e.source_id = $2'
        INTO existing USING kind, source;
    ELSE
        EXECUTE 'SELECT array_agg(e.target::text) FROM checklist.epic_incoming_refs e
                 WHERE e.source_project_id = $1 AND e.source_kind = $2 AND e.source_id = $3'
        INTO existing USING project, kind, source;
    END IF;
    RETURN existing;
END $$;

CREATE OR REPLACE FUNCTION epic_ref_l0_delete(kind text, source entity_id, project entity_id, targets text[])
RETURNS void LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
BEGIN
    IF to_regclass('checklist.epic_incoming_refs') IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000',
            MESSAGE = 'epic_incoming_refs is retired; run checklist.epic_ref_l0_rebuild_prepare() first';
    END IF;
    IF project IS NULL AND targets IS NULL THEN
        EXECUTE 'DELETE FROM checklist.epic_incoming_refs
                 WHERE source_project_id IS NULL AND source_kind = $1 AND source_id = $2'
        USING kind, source;
    ELSIF targets IS NULL THEN
        EXECUTE 'DELETE FROM checklist.epic_incoming_refs
                 WHERE source_project_id = $1 AND source_kind = $2 AND source_id = $3'
        USING project, kind, source;
    ELSIF project IS NULL THEN
        EXECUTE 'DELETE FROM checklist.epic_incoming_refs
                 WHERE source_project_id IS NULL AND source_kind = $1 AND source_id = $2
                   AND target = ANY($3)'
        USING kind, source, targets;
    ELSE
        EXECUTE 'DELETE FROM checklist.epic_incoming_refs
                 WHERE source_project_id = $1 AND source_kind = $2 AND source_id = $3
                   AND target = ANY($4)'
        USING project, kind, source, targets;
    END IF;
END
$$;

CREATE FUNCTION epic_ref_l0_replace(kind text, source entity_id, project entity_id, tokens text[])
RETURNS void LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    existing_tokens text[];
    removed_tokens text[];
    added_tokens text[];
BEGIN
    existing_tokens := epic_ref_l0_existing(kind, source, project);
    IF existing_tokens IS NULL THEN
        IF cardinality(tokens) > 0 THEN
            EXECUTE 'INSERT INTO checklist.epic_incoming_refs (source_kind, source_id, source_project_id, target)
                     SELECT $1, $2, $3, unnest($4) ON CONFLICT DO NOTHING'
            USING kind, source, project, tokens;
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
        PERFORM epic_ref_l0_delete(kind, source, project, removed_tokens);
    END IF;
    IF added_tokens IS NOT NULL THEN
        EXECUTE 'INSERT INTO checklist.epic_incoming_refs (source_kind, source_id, source_project_id, target)
                 SELECT $1, $2, $3, unnest($4) ON CONFLICT DO NOTHING'
        USING kind, source, project, added_tokens;
    END IF;
END
$$;

CREATE OR REPLACE FUNCTION epic_ref_l0_next_source(after text[]) RETURNS text[]
LANGUAGE plpgsql STABLE SET search_path = checklist, pg_catalog AS $$
DECLARE
    found text[];
BEGIN
    IF to_regclass('checklist.epic_incoming_refs') IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000',
            MESSAGE = 'epic_incoming_refs is retired; run checklist.epic_ref_l0_rebuild_prepare() first';
    END IF;
    IF after IS NULL THEN
        EXECUTE 'SELECT ARRAY[''scoped'', e.source_project_id::text, e.source_kind::text, e.source_id::text]
                 FROM checklist.epic_incoming_refs e WHERE e.source_project_id IS NOT NULL
                 ORDER BY e.source_project_id, e.source_kind, e.source_id LIMIT 1'
        INTO found;
    ELSIF after[1] = 'scoped' THEN
        EXECUTE 'SELECT ARRAY[''scoped'', e.source_project_id::text, e.source_kind::text, e.source_id::text]
                 FROM checklist.epic_incoming_refs e
                 WHERE (e.source_project_id, e.source_kind, e.source_id) > ($1, $2, $3)
                 ORDER BY e.source_project_id, e.source_kind, e.source_id LIMIT 1'
        INTO found USING after[2], after[3], after[4];
    END IF;
    IF found IS NOT NULL THEN
        RETURN found;
    END IF;
    IF after IS NULL OR after[1] = 'scoped' THEN
        EXECUTE 'SELECT ARRAY[''null'', NULL, e.source_kind::text, e.source_id::text]
                 FROM checklist.epic_incoming_refs e WHERE e.source_project_id IS NULL
                 ORDER BY e.source_kind, e.source_id LIMIT 1'
        INTO found;
    ELSE
        EXECUTE 'SELECT ARRAY[''null'', NULL, e.source_kind::text, e.source_id::text]
                 FROM checklist.epic_incoming_refs e
                 WHERE e.source_project_id IS NULL AND (e.source_kind, e.source_id) > ($1, $2)
                 ORDER BY e.source_kind, e.source_id LIMIT 1'
        INTO found USING after[3], after[4];
    END IF;
    RETURN found;
END
$$;

CREATE OR REPLACE FUNCTION epic_ref_l0_targets(key text[]) RETURNS text[]
LANGUAGE plpgsql STABLE SET search_path = checklist, pg_catalog AS $$
DECLARE
    targets text[];
BEGIN
    IF to_regclass('checklist.epic_incoming_refs') IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000',
            MESSAGE = 'epic_incoming_refs is retired; run checklist.epic_ref_l0_rebuild_prepare() first';
    END IF;
    IF key[2] IS NULL THEN
        EXECUTE 'SELECT coalesce(array_agg(e.target::text), ARRAY[]::text[])
                 FROM checklist.epic_incoming_refs e
                 WHERE e.source_project_id IS NULL AND e.source_kind = $1 AND e.source_id = $2'
        INTO targets USING key[3], key[4];
    ELSE
        EXECUTE 'SELECT coalesce(array_agg(e.target::text), ARRAY[]::text[])
                 FROM checklist.epic_incoming_refs e
                 WHERE e.source_project_id = $1 AND e.source_kind = $2 AND e.source_id = $3'
        INTO targets USING key[2], key[3], key[4];
    END IF;
    RETURN targets;
END
$$;

-- Backfill helpers kept L0-safe via dynamic helpers.
CREATE OR REPLACE FUNCTION epic_ref_backfill_source(kind text, family text, masked text[], doc jsonb,
                                                    OUT drift boolean, OUT carried integer)
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    row_doc jsonb := epic_reference_masked(doc, masked);
    source entity_id := epic_reference_source_id(family, kind, row_doc);
    project entity_id := row_doc->>CASE WHEN family = 'projects' THEN 'id' ELSE 'project_id' END;
    proof record;
    indexed text[];
    walked text[];
BEGIN
    SELECT * INTO proof FROM epic_reference_tokens(epic_reference_document(kind, row_doc));
    indexed := coalesce(epic_ref_l0_existing(kind, source, project), ARRAY[]::text[]);
    walked := ARRAY(SELECT k COLLATE "C" FROM unnest(proof.keys) k
                    UNION SELECT v COLLATE "C" FROM unnest(proof.vals) v);
    PERFORM epic_ref_l3_apply(kind, source, project,
        ARRAY(SELECT k COLLATE "C" FROM unnest(proof.keys) k
              INTERSECT SELECT i COLLATE "C" FROM unnest(indexed) i),
        indexed);
    carried := cardinality(ARRAY(SELECT i COLLATE "C" FROM unnest(indexed) i
                                 EXCEPT SELECT w COLLATE "C" FROM unnest(walked) w));
    drift := carried > 0 OR cardinality(walked) <> cardinality(indexed);
END
$$;

CREATE OR REPLACE FUNCTION epic_ref_backfill_prepare() RETURNS void
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
BEGIN
    IF to_regclass('checklist.epic_incoming_refs') IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000',
            MESSAGE = 'epic_incoming_refs is retired; L3 is the sole reference index';
    END IF;
    INSERT INTO epic_ref_layout DEFAULT VALUES ON CONFLICT DO NOTHING;
    IF EXISTS (SELECT FROM epic_ref_backfill) THEN
        RETURN;
    END IF;
    INSERT INTO epic_ref_backfill (source_table, ordinal)
    SELECT c.relname, row_number() OVER (ORDER BY c.relname COLLATE "C")
    FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid
    WHERE t.tgname = 'epic_ref_row' AND t.tgparentid = 0
      AND c.relnamespace = 'checklist'::regnamespace;
    INSERT INTO epic_ref_backfill (source_table, ordinal)
    SELECT 'epic_incoming_refs', count(*) + 1 FROM epic_ref_backfill;
END
$$;

-- Never allow disabling or emptying L3 unless epic_incoming_refs is rebuilt and readers use l0.
CREATE OR REPLACE FUNCTION epic_ref_l3_disable() RETURNS void
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    state record;
BEGIN
    SELECT * INTO state FROM epic_ref_layout l WHERE l.singleton FOR UPDATE;
    IF to_regclass('checklist.epic_incoming_refs') IS NULL
       OR state.l0_writes IS NOT TRUE
       OR state.l0_rebuild_completed_at IS NULL
       OR state.readers IS DISTINCT FROM 'l0' THEN
        RAISE EXCEPTION USING ERRCODE = '55000',
            MESSAGE = 'cannot disable L3 until epic_incoming_refs is rebuilt and readers are switched to l0 via checklist.epic_ref_set_readers(''l0'')';
    END IF;
    UPDATE epic_ref_layout
    SET l3_writes = false, backfill_stop = true, backfill_started_at = NULL, backfill_completed_at = NULL,
        validated_run = NULL, l0_validated_run = NULL, readers = 'l0',
        readers_since = coalesce(readers_since, now())
    WHERE singleton;
END
$$;

CREATE OR REPLACE FUNCTION epic_ref_l3_reset(keep_writing boolean) RETURNS void
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    state record;
BEGIN
    PERFORM 1 FROM epic_reference_fence WHERE singleton FOR UPDATE;
    SELECT * INTO state FROM epic_ref_layout l WHERE l.singleton FOR UPDATE;
    IF to_regclass('checklist.epic_incoming_refs') IS NULL
       OR state.l0_writes IS NOT TRUE
       OR state.l0_rebuild_completed_at IS NULL
       OR state.readers IS DISTINCT FROM 'l0' THEN
        RAISE EXCEPTION USING ERRCODE = '55000',
            MESSAGE = 'cannot reset L3 until epic_incoming_refs is rebuilt and readers are switched to l0 via checklist.epic_ref_set_readers(''l0'')';
    END IF;
    TRUNCATE epic_ref_edges, epic_ref_sources, epic_ref_shape_keys, epic_ref_shapes, epic_ref_targets
        RESTART IDENTITY;
    DELETE FROM epic_ref_backfill;
    UPDATE epic_ref_layout
    SET l3_writes = coalesce(keep_writing, false), backfill_stop = NOT coalesce(keep_writing, false),
        backfill_started_at = NULL, backfill_completed_at = NULL, validated_run = NULL,
        l0_validated_run = NULL, readers = 'l0', readers_since = coalesce(readers_since, now())
    WHERE singleton;
END
$$;

CREATE FUNCTION epic_ref_validate_l3_dangling(run bigint, lo bigint, hi bigint, edges_hi bigint)
RETURNS void LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE bad jsonb;
BEGIN
    FOR bad IN
        SELECT jsonb_build_object('source', e.source, 'target', e.target) FROM epic_ref_edges e
        WHERE e.source > lo AND e.source <= edges_hi
          AND (NOT EXISTS (SELECT FROM epic_ref_sources s WHERE s.id = e.source)
               OR NOT EXISTS (SELECT FROM epic_ref_targets t WHERE t.id = e.target))
        UNION ALL
        SELECT jsonb_build_object('source', s.id, 'shape', s.shape) FROM epic_ref_sources s
        WHERE s.id > lo AND s.id <= hi AND s.shape IS NOT NULL
          AND NOT EXISTS (SELECT FROM epic_ref_shapes h WHERE h.id = s.shape)
    LOOP PERFORM epic_ref_record_diff(run, 'dangling', NULL, bad); END LOOP;
END $$;

CREATE FUNCTION epic_ref_validate_l3_shapes(run bigint)
RETURNS void LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE bad jsonb;
BEGIN
    FOR bad IN
        SELECT jsonb_build_object('shape', h.id) FROM epic_ref_shapes h
        WHERE h.key_strings IS DISTINCT FROM ARRAY(
                SELECT t.target::text FROM epic_ref_shape_keys k JOIN epic_ref_targets t ON t.id = k.target
                WHERE k.shape = h.id ORDER BY t.target COLLATE "C")
           OR h.digest IS DISTINCT FROM sha256(convert_to(array_to_string(
                ARRAY(SELECT encode(convert_to(k, 'UTF8'), 'hex') FROM unnest(h.key_strings) k), ','), 'UTF8'))
    LOOP PERFORM epic_ref_record_diff(run, 'shape', NULL, bad); END LOOP;
END $$;

-- Validation: uses dynamic SQL for epic_incoming_refs and validates either an L0 rollback rebuild
-- or a post-rollback L3 backfill.
CREATE OR REPLACE FUNCTION epic_ref_validate_l3(run bigint, batch integer) RETURNS integer
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    lo bigint;
    hi bigint;
    last boolean;
    edges_hi bigint;
    bad record;
    n integer;
BEGIN
    IF to_regclass('checklist.epic_incoming_refs') IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000',
            MESSAGE = 'epic_incoming_refs is retired; run checklist.epic_ref_l0_rebuild_prepare() first';
    END IF;
    SELECT coalesce(r.after_key[1]::bigint, 0) INTO lo FROM epic_ref_validation_runs r WHERE r.id = run FOR UPDATE;
    hi := lo + batch;
    last := hi >= (SELECT coalesce(max(s.id), 0) FROM epic_ref_sources s);
    edges_hi := CASE WHEN last THEN 9223372036854775807 ELSE hi END;
    SELECT count(*) INTO n FROM epic_ref_sources s WHERE s.id > lo AND s.id <= hi;
    FOR bad IN EXECUTE $q$
        SELECT ARRAY['', s.source_project_id::text, s.source_kind::text, s.source_id::text] AS key
        FROM checklist.epic_ref_sources s
        WHERE s.id > $1 AND s.id <= $2
          AND NOT EXISTS (SELECT FROM checklist.epic_incoming_refs e WHERE e.source_project_id = s.source_project_id
                          AND e.source_kind = (s.source_kind COLLATE "default") AND e.source_id = s.source_id)
          AND NOT EXISTS (SELECT FROM checklist.epic_incoming_refs e WHERE s.source_project_id IS NULL
                          AND e.source_project_id IS NULL
                          AND e.source_kind = (s.source_kind COLLATE "default") AND e.source_id = s.source_id)
    $q$ USING lo, hi
    LOOP
        PERFORM epic_ref_record_diff(run, 'missing_l0', bad.key, '{}');
    END LOOP;
    PERFORM epic_ref_validate_l3_dangling(run, lo, hi, edges_hi);
    IF NOT last THEN
        UPDATE epic_ref_validation_runs r
        SET after_key = ARRAY[hi::text], sources_l3 = r.sources_l3 + n WHERE r.id = run;
        RETURN n;
    END IF;
    PERFORM epic_ref_validate_l3_shapes(run);
    UPDATE epic_ref_validation_runs r
    SET after_key = NULL, walk = 'done', sources_l3 = r.sources_l3 + n WHERE r.id = run;
    RETURN n;
END
$$;

REVOKE EXECUTE ON FUNCTION epic_ref_validate_l3_dangling(bigint, bigint, bigint, bigint),
    epic_ref_validate_l3_shapes(bigint) FROM PUBLIC;

CREATE OR REPLACE FUNCTION epic_ref_validation_open() RETURNS bigint
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    layout record;
    run bigint;
BEGIN
    IF to_regclass('checklist.epic_incoming_refs') IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000',
            MESSAGE = 'epic_incoming_refs is retired; run checklist.epic_ref_l0_rebuild_prepare() first';
    END IF;
    SELECT * INTO layout FROM epic_ref_layout l WHERE l.singleton FOR UPDATE;
    IF NOT FOUND OR layout.l3_writes IS NOT TRUE OR layout.l0_writes IS NOT TRUE THEN
        RAISE EXCEPTION USING ERRCODE = '55000',
            MESSAGE = 'both L3 and L0 writes must be active to validate parity';
    END IF;
    IF layout.l0_rebuild_started_at IS NOT NULL AND layout.l0_rebuild_completed_at IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'complete the L0 rebuild before validating';
    END IF;
    IF layout.l0_rebuild_completed_at IS NULL AND layout.backfill_completed_at IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'complete the L3 backfill or L0 rebuild before validating';
    END IF;
    UPDATE epic_ref_validation_runs r SET finished_at = now()
    WHERE r.finished_at IS NULL
      AND (r.backfill_completed_at IS DISTINCT FROM layout.backfill_completed_at
           OR r.l0_rebuild_completed_at IS DISTINCT FROM layout.l0_rebuild_completed_at);
    SELECT r.id INTO run FROM epic_ref_validation_runs r WHERE r.finished_at IS NULL ORDER BY r.id DESC LIMIT 1;
    IF run IS NULL THEN
        INSERT INTO epic_ref_validation_runs (backfill_completed_at, l0_rebuild_completed_at)
        VALUES (layout.backfill_completed_at, layout.l0_rebuild_completed_at) RETURNING id INTO run;
    END IF;
    RETURN run;
END
$$;

CREATE OR REPLACE FUNCTION epic_ref_validation_close(run bigint) RETURNS bigint
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    r record;
    l record;
    l0_ok boolean;
    l3_ok boolean;
BEGIN
    UPDATE epic_ref_validation_runs vr SET finished_at = now()
    WHERE vr.id = run AND vr.walk = 'done'
    RETURNING * INTO r;
    IF NOT FOUND THEN
        RETURN (SELECT vr.differences FROM epic_ref_validation_runs vr WHERE vr.id = run);
    END IF;
    SELECT * INTO l FROM epic_ref_layout WHERE singleton FOR UPDATE;
    IF FOUND THEN
        l0_ok := to_regclass('checklist.epic_incoming_refs') IS NOT NULL
            AND l.l0_writes IS TRUE AND l.l3_writes IS TRUE
            AND r.differences = 0
            AND l.l0_rebuild_completed_at IS NOT NULL
            AND r.l0_rebuild_completed_at = l.l0_rebuild_completed_at;
        l3_ok := l.l3_writes IS TRUE
            AND r.differences = 0
            AND l.backfill_completed_at IS NOT NULL
            AND r.backfill_completed_at = l.backfill_completed_at;
        UPDATE epic_ref_layout
        SET l0_validated_run = CASE WHEN l0_ok THEN r.id ELSE NULL END,
            validated_run = CASE WHEN l3_ok OR l0_ok THEN r.id ELSE NULL END
        WHERE singleton;
    END IF;
    RETURN r.differences;
END
$$;
