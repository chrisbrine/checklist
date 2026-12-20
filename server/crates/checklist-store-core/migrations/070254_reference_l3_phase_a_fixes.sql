-- CL-782: fixes to the CL-769 phase A layout (review 8fc4c144, advice 1-5) before any
-- reader uses L3. Every change replaces a function or a grant; no table changes.
SET LOCAL search_path TO checklist, pg_catalog;

-- Advice 3: new dictionary strings are inserted in bytewise order, so two writers that add
-- the same new strings lock the unique index entries in the same order and never deadlock
-- (40P01). Otherwise as 070244.
CREATE OR REPLACE FUNCTION epic_ref_target_ids(tokens text[]) RETURNS bigint[]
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
            ORDER BY token COLLATE "C"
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

-- Advice 2: a new set without keys and values removes the source, as epic_ref_l3_apply
-- does; the incremental path would keep an L3 source row without edges. Otherwise as 070244.
CREATE OR REPLACE FUNCTION epic_ref_l3_update(kind text, source text, project text, keys text[], vals text[],
                                              removed text[], added text[])
RETURNS void LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    src record;
BEGIN
    IF removed IS NULL AND added IS NULL THEN
        RETURN;
    END IF;
    SELECT * INTO src FROM epic_ref_source(kind, source, project);
    IF src.id IS NULL OR (cardinality(keys) = 0 AND cardinality(vals) = 0)
       OR src.shape IS DISTINCT FROM epic_ref_shape_id(keys) THEN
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

-- Whether the backfill that a run started is still the current one: L3 maintained, the
-- same backfill_started_at, and its walks present (a rebuild deletes them).
CREATE FUNCTION epic_ref_backfill_current(generation timestamptz) RETURNS boolean
LANGUAGE sql STABLE SET search_path = checklist, pg_catalog AS $$
    SELECT coalesce((SELECT l.l3_writes AND l.backfill_started_at = generation
                     FROM epic_ref_layout l WHERE l.singleton), false)
       AND EXISTS (SELECT FROM epic_ref_backfill)
$$;

-- Whether the operator stopped the backfill or the run's time is up.
CREATE FUNCTION epic_ref_backfill_paused(started timestamptz, max_seconds integer) RETURNS boolean
LANGUAGE sql STABLE SET search_path = checklist, pg_catalog AS $$
    SELECT coalesce((SELECT l.backfill_stop FROM epic_ref_layout l WHERE l.singleton), false)
        OR coalesce(clock_timestamp() - started > max_seconds * interval '1 second', false)
$$;

-- Seconds to sleep after a batch: pause_ratio times its duration, or longer while its WAL
-- rate exceeds max_wal_mb_per_s; at most 10.
CREATE FUNCTION epic_ref_backfill_pause(batch_start timestamptz, wal_start pg_lsn, pause_ratio double precision,
                                        max_wal_mb_per_s double precision) RETURNS double precision
LANGUAGE sql VOLATILE SET search_path = checklist, pg_catalog AS $$
    SELECT least(10.0, greatest(worked * pause_ratio,
        (pg_current_wal_insert_lsn() - wal_start)::double precision / (max_wal_mb_per_s * 1048576.0) - worked))
    FROM (SELECT extract(epoch FROM clock_timestamp() - batch_start)::double precision AS worked) w
$$;

-- Advice 1: a backfill run belongs to the backfill it started or resumed (backfill_started_at).
-- A rebuild, retire or disable while the run sleeps between batches clears that stamp, so the
-- waking run stops instead of stamping backfill_completed_at on an emptied L3. Completion
-- also needs the run's walks to exist and be done. Resuming an unfinished backfill clears a
-- stale completion and its validation. Otherwise as 070246.
CREATE OR REPLACE PROCEDURE epic_ref_backfill_run(batch integer DEFAULT 200, pause_ratio double precision DEFAULT 1.0,
                                                  max_wal_mb_per_s double precision DEFAULT 8.0,
                                                  max_seconds integer DEFAULT NULL)
LANGUAGE plpgsql AS $$
DECLARE
    walk text;
    generation timestamptz;
    started timestamptz := clock_timestamp();
    batch_start timestamptz;
    wal_start pg_lsn;
    batches bigint := 0;
    conflicts bigint := 0;
BEGIN
    IF NOT checklist.epic_ref_l3_enabled() THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'L3 writes are off; run checklist.epic_ref_l3_rebuild() first';
    END IF;
    PERFORM checklist.epic_ref_backfill_prepare();
    UPDATE checklist.epic_ref_layout l
    SET backfill_stop = false, backfill_started_at = coalesce(l.backfill_started_at, now()),
        backfill_completed_at = CASE WHEN pending.walks THEN NULL ELSE l.backfill_completed_at END,
        validated_run = CASE WHEN pending.walks THEN NULL ELSE l.validated_run END
    FROM (SELECT EXISTS (SELECT FROM checklist.epic_ref_backfill b WHERE NOT b.done) AS walks) pending
    WHERE l.singleton RETURNING l.backfill_started_at INTO generation;
    COMMIT;
    LOOP
        IF NOT checklist.epic_ref_backfill_current(generation) THEN
            RAISE NOTICE 'epic_ref backfill stopped: L3 was rebuilt, retired or disabled while it ran';
            RETURN;
        END IF;
        SELECT b.source_table INTO walk FROM checklist.epic_ref_backfill b
        WHERE NOT b.done ORDER BY b.ordinal LIMIT 1;
        IF walk IS NULL THEN
            UPDATE checklist.epic_ref_layout SET backfill_completed_at = coalesce(backfill_completed_at, now())
            WHERE singleton AND checklist.epic_ref_backfill_current(generation);
            COMMIT;
            RAISE NOTICE 'epic_ref backfill complete: % batches, % conflicts retried', batches, conflicts;
            RETURN;
        END IF;
        EXIT WHEN checklist.epic_ref_backfill_paused(started, max_seconds);
        batch_start := clock_timestamp();
        wal_start := pg_current_wal_insert_lsn();
        BEGIN
            PERFORM set_config('lock_timeout', '200ms', true);
            PERFORM checklist.epic_ref_backfill_step(walk, batch);
            batches := batches + 1;
        EXCEPTION WHEN serialization_failure OR deadlock_detected OR lock_not_available THEN
            conflicts := conflicts + 1;
        END;
        COMMIT;
        PERFORM pg_sleep(checklist.epic_ref_backfill_pause(batch_start, wal_start, pause_ratio, max_wal_mb_per_s));
        COMMIT;
    END LOOP;
    RAISE NOTICE 'epic_ref backfill paused at %: % batches, % conflicts retried; CALL again to resume',
        walk, batches, conflicts;
END
$$;

REVOKE EXECUTE ON FUNCTION epic_ref_backfill_current(timestamptz), epic_ref_backfill_paused(timestamptz, integer),
    epic_ref_backfill_pause(timestamptz, pg_lsn, double precision, double precision) FROM PUBLIC;

-- Advice 4: the rollout tables are written only by the operator's commands (migration
-- role). Default privileges gave the API role writes; keep only reads for everyone else.
-- deploy/nalgrove/README.md repeats this after its schema-wide grant.
DO $grants$
DECLARE
    grantee text;
BEGIN
    FOR grantee IN
        SELECT DISTINCT CASE WHEN a.grantee = 0 THEN 'PUBLIC' ELSE a.grantee::regrole::text END
        FROM pg_class c CROSS JOIN LATERAL aclexplode(c.relacl) a
        WHERE c.oid IN ('checklist.epic_ref_layout'::regclass, 'checklist.epic_ref_backfill'::regclass,
                        'checklist.epic_ref_validation_runs'::regclass, 'checklist.epic_ref_validation_diffs'::regclass)
          AND a.privilege_type IN ('INSERT', 'UPDATE', 'DELETE', 'TRUNCATE')
          AND a.grantee <> c.relowner
    LOOP
        EXECUTE format('REVOKE INSERT, UPDATE, DELETE, TRUNCATE ON checklist.epic_ref_layout,
            checklist.epic_ref_backfill, checklist.epic_ref_validation_runs,
            checklist.epic_ref_validation_diffs FROM %s', grantee);
    END LOOP;
END
$grants$;
