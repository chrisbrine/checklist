-- CL-803 phase C: post-retirement reader switching, retirement gate refresh, and orphan
-- dictionary (epic_ref_targets) / shape (epic_ref_shapes, epic_ref_shape_keys) garbage
-- collection for the compact L3 layout.
SET LOCAL search_path TO checklist, pg_catalog;

-- Single-CTE dictionary resolution: probes existing tokens via JOIN unnest (Index Only Scan on
-- epic_ref_targets_target_key at scale) and inserts missing tokens in bytewise COLLATE "C" order.
CREATE OR REPLACE FUNCTION epic_ref_target_ids(tokens text[]) RETURNS bigint[]
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    n integer := cardinality(tokens);
    found bigint[];
BEGIN
    IF n = 0 THEN
        RETURN ARRAY[]::bigint[];
    END IF;
    WITH hit AS MATERIALIZED (
        SELECT t.id, t.target::text AS target
        FROM unnest(tokens) tok
        JOIN epic_ref_targets t ON t.target = tok COLLATE "C"
    ), ins AS (
        INSERT INTO epic_ref_targets (target)
        SELECT tok FROM unnest(tokens) tok
        WHERE NOT EXISTS (SELECT 1 FROM hit h WHERE h.target = tok COLLATE "C")
        ORDER BY tok COLLATE "C"
        ON CONFLICT (target) DO NOTHING RETURNING id
    )
    SELECT coalesce(array_agg(u.id ORDER BY u.id), ARRAY[]::bigint[]) INTO found
    FROM (SELECT id FROM hit UNION ALL SELECT id FROM ins) u;
    IF cardinality(found) < n THEN
        SELECT coalesce(array_agg(t.id ORDER BY t.id), ARRAY[]::bigint[]) INTO found
        FROM unnest(tokens) tok
        JOIN epic_ref_targets t ON t.target = tok COLLATE "C";
    END IF;
    IF cardinality(found) <> n THEN
        RAISE EXCEPTION USING ERRCODE = '40001', MESSAGE = 'reference dictionary changed concurrently';
    END IF;
    RETURN found;
END
$$;

-- Compute sorted keys and digest in one query.
CREATE OR REPLACE FUNCTION epic_ref_shape_id(keys text[]) RETURNS bigint
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    sorted text[];
    sum sha256_digest;
    found bigint;
BEGIN
    IF cardinality(keys) = 0 THEN
        RETURN NULL;
    END IF;
    SELECT array_agg(s.k),
           sha256(convert_to(array_to_string(array_agg(encode(convert_to(s.k, 'UTF8'), 'hex')), ','), 'UTF8'))
    INTO sorted, sum
    FROM (SELECT k COLLATE "C" AS k FROM unnest(keys) k ORDER BY 1) s;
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

-- L3-only apply with val_digest fast path and single-scan edge diff.
CREATE OR REPLACE FUNCTION epic_ref_l3_apply(kind text, source text, project text, keys text[], vals text[])
RETURNS void LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    sid bigint;
    cur_shape bigint;
    cur_digest bytea;
    form bigint;
    val_only text[];
    vdigest bytea;
    want bigint[];
    have bigint[];
BEGIN
    IF project IS NULL THEN
        SELECT s.id, s.shape, s.val_digest INTO sid, cur_shape, cur_digest FROM epic_ref_sources s
        WHERE s.source_project_id IS NULL AND s.source_kind = kind AND s.source_id = source;
    ELSE
        SELECT s.id, s.shape, s.val_digest INTO sid, cur_shape, cur_digest FROM epic_ref_sources s
        WHERE s.source_project_id = project AND s.source_kind = kind AND s.source_id = source;
    END IF;
    IF cardinality(keys) = 0 AND cardinality(vals) = 0 THEN
        IF sid IS NOT NULL THEN
            DELETE FROM epic_ref_edges e WHERE e.source = sid;
            DELETE FROM epic_ref_sources s WHERE s.id = sid;
        END IF;
        RETURN;
    END IF;
    form := epic_ref_shape_id(keys);
    SELECT coalesce(array_agg(q.v), ARRAY[]::text[]),
           coalesce(sha256(convert_to(array_to_string(
               array_agg(encode(convert_to(q.v, 'UTF8'), 'hex')), ','), 'UTF8')), '\x'::bytea)
    INTO val_only, vdigest
    FROM (SELECT v COLLATE "C" AS v FROM unnest(vals) v
          EXCEPT SELECT k COLLATE "C" FROM unnest(keys) k ORDER BY 1) q;
    IF sid IS NOT NULL AND cur_digest IS NOT NULL
       AND cur_shape IS NOT DISTINCT FROM form AND cur_digest = vdigest THEN
        RETURN;
    END IF;
    want := epic_ref_target_ids(val_only);
    IF sid IS NULL THEN
        INSERT INTO epic_ref_sources (source_kind, source_id, source_project_id, shape, val_digest)
        VALUES (kind, source, project, form, vdigest)
        ON CONFLICT DO NOTHING RETURNING id INTO sid;
        IF sid IS NULL THEN
            RAISE EXCEPTION USING ERRCODE = '40001', MESSAGE = 'reference source changed concurrently';
        END IF;
        have := ARRAY[]::bigint[];
    ELSE
        IF cur_shape IS DISTINCT FROM form OR cur_digest IS DISTINCT FROM vdigest THEN
            UPDATE epic_ref_sources s SET shape = form, val_digest = vdigest WHERE s.id = sid;
        END IF;
        SELECT coalesce(array_agg(e.target), ARRAY[]::bigint[]) INTO have
        FROM epic_ref_edges e WHERE e.source = sid;
        IF cardinality(have) > 0 THEN
            DELETE FROM epic_ref_edges e WHERE e.source = sid AND NOT (e.target = ANY(want));
        END IF;
    END IF;
    IF cardinality(want) > 0 THEN
        INSERT INTO epic_ref_edges (source, target)
        SELECT sid, w FROM unnest(want) w WHERE NOT (w = ANY(have));
    END IF;
END
$$;

-- Retained for signature compatibility; delegates to epic_ref_l3_apply so val_digest stays exact.
CREATE OR REPLACE FUNCTION epic_ref_l3_update(kind text, source text, project text, keys text[], vals text[],
                                              removed text[], added text[])
RETURNS void LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
BEGIN
    IF removed IS NULL AND added IS NULL THEN
        RETURN;
    END IF;
    PERFORM epic_ref_l3_apply(kind, source, project, keys, vals);
END
$$;

-- Gated reader switch: 'l0' refuses (55000) unless epic_incoming_refs exists and its online
-- rebuild + zero-diff validation have completed; on pass, installs L0-capable readers and flips.
CREATE OR REPLACE FUNCTION epic_ref_set_readers(layout text) RETURNS text
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    state record;
    latest record;
    l0_exists boolean := to_regclass('checklist.epic_incoming_refs') IS NOT NULL;
BEGIN
    IF layout IS NULL OR layout NOT IN ('l0', 'l3') THEN
        RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'readers must be l0 or l3';
    END IF;
    IF layout = 'l0' THEN
        IF NOT l0_exists THEN
            RAISE EXCEPTION USING ERRCODE = '55000',
                MESSAGE = 'L0 rollback refused: epic_incoming_refs is retired; run checklist.epic_ref_l0_rebuild_prepare() first';
        END IF;
        SELECT * INTO state FROM epic_ref_layout l WHERE l.singleton FOR UPDATE;
        IF NOT FOUND OR state.l0_writes IS NOT TRUE OR state.l0_rebuild_completed_at IS NULL THEN
            RAISE EXCEPTION USING ERRCODE = '55000',
                MESSAGE = 'L0 rollback refused: complete epic_ref_l0_rebuild_run before switching readers to l0';
        END IF;
        SELECT * INTO latest FROM epic_ref_validation_runs r WHERE r.finished_at IS NOT NULL
        ORDER BY r.id DESC LIMIT 1;
        IF state.l0_validated_run IS NULL OR latest.id IS DISTINCT FROM state.l0_validated_run
           OR latest.differences IS DISTINCT FROM 0
           OR latest.l0_rebuild_completed_at IS DISTINCT FROM state.l0_rebuild_completed_at THEN
            RAISE EXCEPTION USING ERRCODE = '55000',
                MESSAGE = 'L0 rollback refused: a passing latest validation run against the completed L0 rebuild is required';
        END IF;
        PERFORM epic_ref_install_dual_readers();
        UPDATE epic_ref_layout l
        SET readers = 'l0',
            readers_since = CASE WHEN l.readers = 'l0' THEN coalesce(l.readers_since, now()) ELSE now() END
        WHERE l.singleton;
        RETURN 'l0';
    END IF;
    INSERT INTO epic_ref_layout (l3_writes, readers, readers_since) VALUES (true, 'l3', now())
    ON CONFLICT (singleton) DO NOTHING;
    SELECT * INTO state FROM epic_ref_layout l WHERE l.singleton FOR UPDATE;
    IF l0_exists THEN
        SELECT * INTO latest FROM epic_ref_validation_runs r WHERE r.finished_at IS NOT NULL
        ORDER BY r.id DESC LIMIT 1;
        IF state.l3_writes IS NOT TRUE THEN
            RAISE EXCEPTION USING ERRCODE = '55000',
                MESSAGE = 'L3 readers need L3 writes enabled';
        END IF;
        IF state.readers IS DISTINCT FROM 'l3'
           AND (latest.id IS NULL OR latest.differences IS DISTINCT FROM 0
                OR (latest.id IS DISTINCT FROM state.validated_run
                    AND latest.id IS DISTINCT FROM state.l0_validated_run)) THEN
            RAISE EXCEPTION USING ERRCODE = '55000',
                MESSAGE = 'L3 readers need a passing latest validation run';
        END IF;
    END IF;
    UPDATE epic_ref_layout l
    SET readers = 'l3',
        readers_since = CASE WHEN l.readers = 'l3' THEN coalesce(l.readers_since, now()) ELSE now() END
    WHERE l.singleton;
    RETURN 'l3';
END
$$;

-- Refuse re-running retirement check when L0 is already retired; allow it again if L0 was rebuilt.
CREATE OR REPLACE FUNCTION epic_ref_l0_retirement_check(soak interval DEFAULT interval '7 days') RETURNS jsonb
LANGUAGE plpgsql STABLE SET search_path = checklist, pg_catalog AS $$
DECLARE
    state record;
    run record;
    backup record;
    missing text;
    run_matches boolean;
BEGIN
    IF to_regclass('checklist.epic_incoming_refs') IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'L0 retirement refused: epic_incoming_refs is already retired';
    END IF;
    SELECT * INTO state FROM epic_ref_layout l WHERE l.singleton;
    SELECT * INTO run FROM epic_ref_validation_runs r WHERE r.finished_at IS NOT NULL ORDER BY r.id DESC LIMIT 1;
    SELECT b.id, b.completed_at INTO backup FROM backup_generations b
    WHERE b.state = 'complete' AND b.verified_at IS NOT NULL AND b.completed_at > run.finished_at
    ORDER BY b.completed_at, b.id LIMIT 1;
    run_matches := state.validated_run IS NOT NULL AND run.id = state.validated_run
        AND run.differences = 0
        AND ((state.backfill_completed_at IS NOT NULL AND run.backfill_completed_at = state.backfill_completed_at)
             OR (state.l0_rebuild_completed_at IS NOT NULL AND run.l0_rebuild_completed_at = state.l0_rebuild_completed_at));
    missing := CASE
        WHEN soak IS NULL OR soak < interval '1 day' THEN 'the soak must be at least one day'
        WHEN state.readers IS DISTINCT FROM 'l3' OR NOT epic_ref_reads_l3() THEN 'readers do not use L3'
        WHEN state.readers_since IS NULL OR state.readers_since > now() - soak THEN 'readers have used L3 for less than the soak'
        WHEN NOT coalesce(run_matches, false)
            THEN 'the latest finished validation run did not pass on the current backfill'
        WHEN run.started_at IS NULL OR run.started_at < state.readers_since THEN 'no passing validation started after readers moved to L3'
        WHEN backup.id IS NULL THEN 'no verified backup generation completed after that validation'
    END;
    IF missing IS NOT NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'L0 retirement refused: ' || missing;
    END IF;
    RETURN jsonb_build_object('readers_since', state.readers_since, 'soak', soak::text,
        'validated_run', run.id, 'validation_finished_at', run.finished_at,
        'backfill_completed_at', coalesce(state.backfill_completed_at, state.l0_rebuild_completed_at),
        'edges_l0', run.edges_l0, 'sources_l0', run.sources_l0,
        'backup_generation', backup.id, 'backup_completed_at', backup.completed_at);
END
$$;

-- One bounded GC step under the exclusive epic_reference_fence. Removes up to `batch` orphan
-- shapes (with their epic_ref_shape_keys) first; once no full batch of orphan shapes remains,
-- scans a bounded window of epic_ref_targets from the resumable cursor gc_target_after_id and
-- deletes up to `batch` targets referenced by neither epic_ref_edges nor epic_ref_shape_keys.
CREATE FUNCTION epic_ref_gc_orphans_step(batch integer DEFAULT 500,
                                         OUT shapes_deleted integer,
                                         OUT targets_deleted integer,
                                         OUT done boolean)
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    after_id bigint := 0;
    window_size integer;
    scanned_count integer := 0;
    window_max bigint;
    deleted_max bigint;
    next_after_id bigint := 0;
BEGIN
    IF batch IS NULL OR batch < 1 THEN
        RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'batch must be at least 1';
    END IF;
    PERFORM 1 FROM epic_reference_fence WHERE singleton FOR UPDATE;

    WITH orphan_shapes AS (
        SELECT h.id FROM epic_ref_shapes h
        WHERE NOT EXISTS (SELECT 1 FROM epic_ref_sources s WHERE s.shape = h.id)
        ORDER BY h.id LIMIT batch
    ), dropped_keys AS (
        DELETE FROM epic_ref_shape_keys k WHERE k.shape IN (SELECT id FROM orphan_shapes)
    ), dropped_shapes AS (
        DELETE FROM epic_ref_shapes h WHERE h.id IN (SELECT id FROM orphan_shapes)
        RETURNING h.id
    )
    SELECT count(*)::integer INTO shapes_deleted FROM dropped_shapes;

    IF shapes_deleted = batch THEN
        targets_deleted := 0;
        done := false;
        RETURN;
    END IF;

    SELECT coalesce(l.gc_target_after_id, 0) INTO after_id FROM epic_ref_layout l WHERE l.singleton FOR UPDATE;
    after_id := coalesce(after_id, 0);
    window_size := greatest(batch * 4, 2000);

    WITH target_window AS MATERIALIZED (
        SELECT t.id FROM epic_ref_targets t WHERE t.id > after_id ORDER BY t.id LIMIT window_size
    ), window_stats AS (
        SELECT count(*)::integer AS scanned, max(id) AS hi FROM target_window
    ), orphan_targets AS (
        SELECT w.id FROM target_window w
        WHERE NOT EXISTS (SELECT 1 FROM epic_ref_edges e WHERE e.target = w.id)
          AND NOT EXISTS (SELECT 1 FROM epic_ref_shape_keys k WHERE k.target = w.id)
        ORDER BY w.id LIMIT batch
    ), dropped_targets AS (
        DELETE FROM epic_ref_targets t WHERE t.id IN (SELECT id FROM orphan_targets)
        RETURNING t.id
    )
    SELECT ws.scanned, ws.hi, count(dt.id)::integer, max(dt.id)
    INTO scanned_count, window_max, targets_deleted, deleted_max
    FROM window_stats ws LEFT JOIN dropped_targets dt ON true
    GROUP BY ws.scanned, ws.hi;

    IF targets_deleted = batch THEN
        next_after_id := deleted_max;
        done := false;
    ELSIF scanned_count < window_size THEN
        next_after_id := 0;
        done := true;
    ELSE
        next_after_id := window_max;
        done := false;
    END IF;

    UPDATE epic_ref_layout SET gc_target_after_id = next_after_id WHERE singleton;
    IF NOT FOUND AND NOT done THEN
        INSERT INTO epic_ref_layout (gc_target_after_id) VALUES (next_after_id)
        ON CONFLICT (singleton) DO UPDATE SET gc_target_after_id = excluded.gc_target_after_id;
    END IF;
END
$$;

-- Resumable, throttled orphan GC sweep across all shapes and targets. Commits after every short
-- batch (200 ms lock_timeout, retrying lock/deadlock/serialization conflicts) and pauses
-- pause_ratio times the batch duration between batches.
CREATE PROCEDURE epic_ref_gc_orphans_run(batch integer DEFAULT 500,
                                         pause_ratio double precision DEFAULT 1.0,
                                         max_seconds integer DEFAULT NULL)
LANGUAGE plpgsql AS $$
DECLARE
    started timestamptz := clock_timestamp();
    batch_start timestamptz;
    worked double precision;
    eff_pause double precision := greatest(0.0, coalesce(pause_ratio, 0.0));
    step_out record;
    total_shapes bigint := 0;
    total_targets bigint := 0;
    batches bigint := 0;
    conflicts bigint := 0;
    finished boolean := false;
BEGIN
    IF batch IS NULL OR batch < 1 THEN
        RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'batch must be at least 1';
    END IF;
    UPDATE checklist.epic_ref_layout SET gc_stop = false WHERE singleton;
    COMMIT;
    LOOP
        EXIT WHEN coalesce((SELECT l.gc_stop FROM checklist.epic_ref_layout l WHERE l.singleton), false)
            OR coalesce(clock_timestamp() - started > max_seconds * interval '1 second', false);
        batch_start := clock_timestamp();
        BEGIN
            PERFORM set_config('lock_timeout', '200ms', true);
            SELECT * INTO step_out FROM checklist.epic_ref_gc_orphans_step(batch);
            total_shapes := total_shapes + step_out.shapes_deleted;
            total_targets := total_targets + step_out.targets_deleted;
            batches := batches + 1;
            finished := step_out.done;
        EXCEPTION WHEN serialization_failure OR deadlock_detected OR lock_not_available THEN
            conflicts := conflicts + 1;
            finished := false;
        END;
        COMMIT;
        IF finished THEN
            RAISE NOTICE 'epic_ref orphan GC complete: % shapes, % targets removed in % batches (% conflicts retried)',
                total_shapes, total_targets, batches, conflicts;
            RETURN;
        END IF;
        worked := extract(epoch FROM clock_timestamp() - batch_start);
        PERFORM pg_sleep(least(10.0, worked * eff_pause));
        COMMIT;
    END LOOP;
    RAISE NOTICE 'epic_ref orphan GC paused: % shapes, % targets removed in % batches (% conflicts retried); CALL again to resume',
        total_shapes, total_targets, batches, conflicts;
END
$$;

REVOKE EXECUTE ON FUNCTION epic_ref_gc_orphans_step(integer) FROM PUBLIC;
REVOKE EXECUTE ON PROCEDURE epic_ref_gc_orphans_run(integer, double precision, integer) FROM PUBLIC;
