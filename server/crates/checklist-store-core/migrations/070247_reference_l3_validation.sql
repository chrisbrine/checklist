-- CL-769 phase A: online validation of L3 against epic_incoming_refs (docs/server/
-- reference-index-layout-study.md section 6, step 4). Run by an operator after the backfill:
-- CALL checklist.epic_ref_validate_run(...). A run walks every L0 source and compares its
-- count and SHA-256 of hex-sorted targets (the move_verify REFERENCE_PROOFS form) with L3's,
-- both read in one statement snapshot; dual write keeps the two equal at every snapshot.
-- It then walks every L3 source for sources that L0 lacks and for dangling rows. A run with
-- zero differences, started after a completed backfill that is still current, is recorded
-- in epic_ref_layout.validated_run, which a later reader cutover requires.
SET LOCAL search_path TO checklist, pg_catalog;

-- One L3 source's targets: its edge rows' strings plus its shape's keys.
CREATE FUNCTION epic_ref_l3_targets(sid bigint) RETURNS SETOF text
LANGUAGE sql STABLE SET search_path = checklist, pg_catalog AS $$
    SELECT t.target::text FROM epic_ref_edges e JOIN epic_ref_targets t ON t.id = e.target
    WHERE e.source = sid
    UNION ALL
    SELECT t.target::text FROM epic_ref_sources s
    JOIN epic_ref_shape_keys k ON k.shape = s.shape
    JOIN epic_ref_targets t ON t.id = k.target
    WHERE s.id = sid
$$;

-- Count and SHA-256 of the hex-encoded targets in bytewise order.
CREATE FUNCTION epic_ref_proof(targets text[], OUT n bigint, OUT digest text)
LANGUAGE sql IMMUTABLE SET search_path = checklist, pg_catalog AS $$
    SELECT count(*), encode(sha256(convert_to(coalesce(string_agg(
        encode(convert_to(t, 'UTF8'), 'hex'), ',' ORDER BY t COLLATE "C"), ''), 'UTF8')), 'hex')
    FROM unnest(targets) t
$$;

CREATE FUNCTION epic_ref_record_diff(run bigint, kind text, key text[], detail jsonb) RETURNS void
LANGUAGE sql SET search_path = checklist, pg_catalog AS $$
    -- Count every difference; keep the first 1,000 for inspection.
    UPDATE epic_ref_validation_runs r SET differences = r.differences + 1 WHERE r.id = run;
    INSERT INTO epic_ref_validation_diffs (run, kind, source_project_id, source_kind, source_id, detail)
    SELECT run, kind, key[2], key[3], key[4], detail
    WHERE (SELECT count(*) FROM epic_ref_validation_diffs d WHERE d.run = epic_ref_record_diff.run) < 1000;
$$;

-- One batch of L0 sources, each compared with its L3 edge set in one snapshot.
CREATE FUNCTION epic_ref_validate_l0(run bigint, batch integer) RETURNS integer
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    key text[];
    last_key text[];
    cmp record;
    n integer := 0;
    edges bigint := 0;
BEGIN
    SELECT r.after_key INTO key FROM epic_ref_validation_runs r WHERE r.id = run FOR UPDATE;
    WHILE n < batch LOOP
        key := epic_ref_l0_next_source(key);
        EXIT WHEN key IS NULL;
        n := n + 1;
        last_key := key;
        SELECT a.n AS l0_n, a.digest AS l0_digest, b.n AS l3_n, b.digest AS l3_digest INTO cmp
        FROM epic_ref_proof(epic_ref_l0_targets(key)) a,
             epic_ref_proof(ARRAY(SELECT epic_ref_l3_targets(s.id)
                                  FROM epic_ref_source(key[3], key[4], key[2]) s)) b;
        edges := edges + cmp.l0_n;
        CONTINUE WHEN (cmp.l0_n, cmp.l0_digest) = (cmp.l3_n, cmp.l3_digest);
        PERFORM epic_ref_record_diff(run, CASE WHEN cmp.l3_n = 0 THEN 'missing_l3' ELSE 'content' END, key,
            jsonb_build_object('l0_count', cmp.l0_n, 'l3_count', cmp.l3_n,
                               'l0_digest', cmp.l0_digest, 'l3_digest', cmp.l3_digest));
    END LOOP;
    UPDATE epic_ref_validation_runs r
    SET after_key = CASE WHEN n < batch THEN NULL ELSE last_key END,
        walk = CASE WHEN n < batch THEN 'l3' ELSE 'l0' END,
        sources_l0 = r.sources_l0 + n, edges_l0 = r.edges_l0 + edges
    WHERE r.id = run;
    RETURN n;
END
$$;

-- One ID range of L3 sources: sources without L0 edges, edges without their source or
-- target row, and sources without their shape. Past the last source, check the shapes.
CREATE FUNCTION epic_ref_validate_l3(run bigint, batch integer) RETURNS integer
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    lo bigint;
    hi bigint;
    last boolean;
    edges_hi bigint;
    bad record;
    n integer;
BEGIN
    SELECT coalesce(r.after_key[1]::bigint, 0) INTO lo FROM epic_ref_validation_runs r WHERE r.id = run FOR UPDATE;
    hi := lo + batch;
    -- The last range also covers edges past the highest source ID; every range is one bounded
    -- index range, so the walk reads each edge row once.
    last := hi >= (SELECT coalesce(max(s.id), 0) FROM epic_ref_sources s);
    edges_hi := CASE WHEN last THEN 9223372036854775807 ELSE hi END;
    SELECT count(*) INTO n FROM epic_ref_sources s WHERE s.id > lo AND s.id <= hi;
    FOR bad IN
        SELECT ARRAY['', s.source_project_id, s.source_kind, s.source_id] AS key FROM epic_ref_sources s
        WHERE s.id > lo AND s.id <= hi
          AND NOT EXISTS (SELECT FROM epic_incoming_refs e WHERE e.source_project_id = s.source_project_id
                          AND e.source_kind = (s.source_kind COLLATE "default") AND e.source_id = s.source_id)
          AND NOT EXISTS (SELECT FROM epic_incoming_refs e WHERE s.source_project_id IS NULL
                          AND e.source_project_id IS NULL
                          AND e.source_kind = (s.source_kind COLLATE "default") AND e.source_id = s.source_id)
    LOOP
        PERFORM epic_ref_record_diff(run, 'missing_l0', bad.key, '{}');
    END LOOP;
    FOR bad IN
        SELECT jsonb_build_object('source', e.source, 'target', e.target) AS detail FROM epic_ref_edges e
        WHERE e.source > lo AND e.source <= edges_hi
          AND (NOT EXISTS (SELECT FROM epic_ref_sources s WHERE s.id = e.source)
               OR NOT EXISTS (SELECT FROM epic_ref_targets t WHERE t.id = e.target))
        UNION ALL
        SELECT jsonb_build_object('source', s.id, 'shape', s.shape) FROM epic_ref_sources s
        WHERE s.id > lo AND s.id <= hi AND s.shape IS NOT NULL
          AND NOT EXISTS (SELECT FROM epic_ref_shapes h WHERE h.id = s.shape)
    LOOP
        PERFORM epic_ref_record_diff(run, 'dangling', NULL, bad.detail);
    END LOOP;
    IF NOT last THEN
        UPDATE epic_ref_validation_runs r
        SET after_key = ARRAY[hi::text], sources_l3 = r.sources_l3 + n WHERE r.id = run;
        RETURN n;
    END IF;
    FOR bad IN
        SELECT jsonb_build_object('shape', h.id) AS detail FROM epic_ref_shapes h
        WHERE h.key_strings IS DISTINCT FROM ARRAY(
                SELECT t.target::text FROM epic_ref_shape_keys k JOIN epic_ref_targets t ON t.id = k.target
                WHERE k.shape = h.id ORDER BY t.target COLLATE "C")
           OR h.digest IS DISTINCT FROM sha256(convert_to(array_to_string(
                ARRAY(SELECT encode(convert_to(k, 'UTF8'), 'hex') FROM unnest(h.key_strings) k), ','), 'UTF8'))
    LOOP
        PERFORM epic_ref_record_diff(run, 'shape', NULL, bad.detail);
    END LOOP;
    UPDATE epic_ref_validation_runs r
    SET after_key = NULL, walk = 'done', sources_l3 = r.sources_l3 + n WHERE r.id = run;
    RETURN n;
END
$$;

CREATE FUNCTION epic_ref_validate_step(run bigint, batch integer) RETURNS integer
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
BEGIN
    IF (SELECT r.walk FROM epic_ref_validation_runs r WHERE r.id = run) = 'l0' THEN
        RETURN epic_ref_validate_l0(run, batch);
    END IF;
    RETURN epic_ref_validate_l3(run, batch);
END
$$;

-- The unfinished run for the current backfill, or a new one. A run left from an earlier
-- backfill (L3 rebuilt or disabled since) is closed unvalidated.
CREATE FUNCTION epic_ref_validation_open() RETURNS bigint
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    layout record;
    run bigint;
BEGIN
    SELECT * INTO layout FROM epic_ref_layout l WHERE l.singleton FOR UPDATE;
    UPDATE epic_ref_validation_runs r SET finished_at = now()
    WHERE r.finished_at IS NULL AND r.backfill_completed_at IS DISTINCT FROM layout.backfill_completed_at;
    IF NOT layout.l3_writes OR layout.backfill_completed_at IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'complete the L3 backfill before validating';
    END IF;
    SELECT r.id INTO run FROM epic_ref_validation_runs r WHERE r.finished_at IS NULL ORDER BY r.id DESC LIMIT 1;
    IF run IS NULL THEN
        INSERT INTO epic_ref_validation_runs (backfill_completed_at)
        VALUES (layout.backfill_completed_at) RETURNING id INTO run;
    END IF;
    RETURN run;
END
$$;

-- Finish a walked run. It becomes the layout's validation when it found no difference and
-- the backfill it checked is still the current one; any other finished run revokes an
-- earlier validation, so only the latest run counts.
CREATE FUNCTION epic_ref_validation_close(run bigint) RETURNS bigint
LANGUAGE sql SET search_path = checklist, pg_catalog AS $$
    UPDATE epic_ref_validation_runs r SET finished_at = now() WHERE r.id = run AND r.walk = 'done';
    UPDATE epic_ref_layout l
    SET validated_run = CASE WHEN l.l3_writes AND r.differences = 0
                              AND r.backfill_completed_at = l.backfill_completed_at THEN r.id END
    FROM epic_ref_validation_runs r
    WHERE l.singleton AND r.id = run AND r.walk = 'done';
    SELECT r.differences FROM epic_ref_validation_runs r WHERE r.id = run;
$$;

-- Validate until done, or until max_seconds pass (CALL again to resume). Each batch is its
-- own short read transaction, followed by a pause of pause_ratio times its duration.
CREATE PROCEDURE epic_ref_validate_run(batch integer DEFAULT 500, pause_ratio double precision DEFAULT 1.0,
                                       max_seconds integer DEFAULT NULL)
LANGUAGE plpgsql AS $$
DECLARE
    run bigint := checklist.epic_ref_validation_open();
    started timestamptz := clock_timestamp();
    batch_start timestamptz;
    differences bigint;
BEGIN
    COMMIT;
    WHILE (SELECT r.walk FROM checklist.epic_ref_validation_runs r WHERE r.id = run) <> 'done' LOOP
        IF clock_timestamp() - started > max_seconds * interval '1 second' THEN
            RAISE NOTICE 'epic_ref validation run % paused; CALL again to resume', run;
            RETURN;
        END IF;
        batch_start := clock_timestamp();
        PERFORM checklist.epic_ref_validate_step(run, batch);
        COMMIT;
        PERFORM pg_sleep(least(10.0, extract(epoch FROM clock_timestamp() - batch_start) * pause_ratio));
        COMMIT;
    END LOOP;
    differences := checklist.epic_ref_validation_close(run);
    COMMIT;
    RAISE NOTICE 'epic_ref validation run % finished with % differences', run, differences;
END
$$;

REVOKE EXECUTE ON FUNCTION epic_ref_record_diff(bigint, text, text[], jsonb), epic_ref_validate_l0(bigint, integer),
    epic_ref_validate_l3(bigint, integer), epic_ref_validate_step(bigint, integer),
    epic_ref_validation_open(), epic_ref_validation_close(bigint) FROM PUBLIC;
REVOKE EXECUTE ON PROCEDURE epic_ref_validate_run(integer, double precision, integer) FROM PUBLIC;
