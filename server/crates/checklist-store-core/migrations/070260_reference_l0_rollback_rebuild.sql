-- CL-803 phase C: online L0 rollback rebuild from L3 after epic_incoming_refs retirement
-- (070258). Recreates epic_incoming_refs, installs layout-aware dual writers under the
-- exclusive epic_reference_fence, and copies every L3 source into L0 in resumable throttled
-- batches. Reader switching (epic_ref_set_readers) lives in 070261.
SET LOCAL search_path TO checklist, pg_catalog;

-- Install layout-aware dual-write versions of index_epic_reference_source,
-- epic_ref_forget_events, and epic_ref_l3_add_values when an operator starts an online L0
-- rollback rebuild (epic_ref_l0_rebuild_prepare).
CREATE FUNCTION epic_ref_install_dual_writers() RETURNS void
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $fn$
BEGIN
    IF to_regclass('checklist.epic_incoming_refs') IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000',
            MESSAGE = 'cannot install L0 dual writers while epic_incoming_refs does not exist';
    END IF;
    EXECUTE $ddl$CREATE OR REPLACE FUNCTION checklist.epic_ref_l3_add_values(kind text, source text, project text, targets text[])
    RETURNS void LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $body$
    DECLARE
        write_l3 boolean := true; write_l0 boolean := false; distinct_targets text[]; src record; ids bigint[];
    BEGIN
        IF cardinality(targets) = 0 THEN RETURN; END IF;
        SELECT l.l3_writes, l.l0_writes INTO write_l3, write_l0 FROM epic_ref_layout l WHERE l.singleton;
        IF NOT FOUND THEN write_l3 := true; write_l0 := false; END IF;
        IF NOT write_l3 AND NOT write_l0 THEN RETURN; END IF;
        distinct_targets := ARRAY(SELECT DISTINCT t COLLATE "C" FROM unnest(targets) t ORDER BY 1);
        IF write_l3 THEN
            ids := epic_ref_target_ids(distinct_targets);
            SELECT * INTO src FROM epic_ref_source(kind, source, project);
            IF src.id IS NULL THEN src.id := epic_ref_source_insert(kind, source, project, NULL);
            ELSE UPDATE epic_ref_sources s SET val_digest = NULL WHERE s.id = src.id AND s.val_digest IS NOT NULL; END IF;
            INSERT INTO epic_ref_edges (source, target)
            SELECT src.id, i FROM unnest(ids) i
            WHERE src.shape IS NULL OR NOT EXISTS (SELECT FROM epic_ref_shape_keys k WHERE k.shape = src.shape AND k.target = i)
            ON CONFLICT DO NOTHING;
        END IF;
        IF write_l0 THEN
            EXECUTE 'INSERT INTO checklist.epic_incoming_refs (source_kind, source_id, source_project_id, target) SELECT $1, $2, $3, unnest($4) ON CONFLICT DO NOTHING'
            USING kind, source, project, distinct_targets;
        END IF;
    END $body$$ddl$;
    EXECUTE $ddl$CREATE OR REPLACE FUNCTION checklist.index_epic_reference_source(kind text, source checklist.entity_id, project checklist.entity_id, envelope jsonb)
    RETURNS void LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $body$
    DECLARE
        write_l3 boolean := true;
        write_l0 boolean := false;
        proof record;
        tokens text[];
    BEGIN
        SELECT l.l3_writes, l.l0_writes INTO write_l3, write_l0 FROM epic_ref_layout l WHERE l.singleton;
        IF NOT FOUND THEN write_l3 := true; write_l0 := false; END IF;
        IF envelope IS NULL THEN
            IF write_l0 THEN PERFORM epic_ref_l0_delete(kind, source, project, NULL); END IF;
            IF EXISTS (SELECT 1 FROM epic_unproven_sources) THEN PERFORM epic_ref_unproven_set(kind, source, project, NULL); END IF;
            IF write_l3 THEN PERFORM epic_ref_l3_apply(kind, source, project, ARRAY[]::text[], ARRAY[]::text[]); END IF;
            RETURN;
        END IF;
        SELECT * INTO proof FROM epic_reference_tokens(envelope);
        IF proof.reason IS NOT NULL THEN
            IF EXISTS (SELECT 1 FROM retired_epic_targets) THEN
                RAISE EXCEPTION USING ERRCODE='23503', MESSAGE='cannot prove references against retired Epic targets';
            END IF;
            IF write_l0 THEN PERFORM epic_ref_l0_delete(kind, source, project, NULL); END IF;
            PERFORM epic_ref_unproven_set(kind, source, project, proof.reason);
            IF write_l3 THEN PERFORM epic_ref_l3_apply(kind, source, project, ARRAY[]::text[], ARRAY[]::text[]); END IF;
            RETURN;
        END IF;
        IF EXISTS (SELECT 1 FROM retired_epic_targets) THEN
            tokens := ARRAY(SELECT k COLLATE "C" FROM unnest(proof.keys) k UNION SELECT v COLLATE "C" FROM unnest(proof.vals) v);
            IF EXISTS (SELECT 1 FROM retired_epic_targets WHERE target = ANY(tokens)) THEN
                RAISE EXCEPTION USING ERRCODE='23503', MESSAGE='reference to a retired Epic or event';
            END IF;
        END IF;
        IF EXISTS (SELECT 1 FROM epic_unproven_sources) THEN PERFORM epic_ref_unproven_set(kind, source, project, NULL); END IF;
        IF write_l3 THEN PERFORM epic_ref_l3_apply(kind, source, project, proof.keys, proof.vals); END IF;
        IF write_l0 THEN
            IF tokens IS NULL THEN
                tokens := ARRAY(SELECT k COLLATE "C" FROM unnest(proof.keys) k UNION SELECT v COLLATE "C" FROM unnest(proof.vals) v);
            END IF;
            PERFORM epic_ref_l0_replace(kind, source, project, tokens);
        END IF;
    END
    $body$$ddl$;
    EXECUTE $ddl$CREATE OR REPLACE FUNCTION checklist.epic_ref_forget_events(project checklist.entity_id, sources text[], l3 boolean)
    RETURNS void LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $body$
    DECLARE
        write_l0 boolean := coalesce((SELECT l.l0_writes FROM epic_ref_layout l WHERE l.singleton), false);
    BEGIN
        IF project IS NULL THEN
            IF write_l0 THEN
                EXECUTE 'DELETE FROM checklist.epic_incoming_refs WHERE source_project_id IS NULL AND source_kind = ''event'' AND source_id = ANY($1)' USING sources;
            END IF;
            DELETE FROM epic_unproven_sources WHERE source_project_id IS NULL AND source_kind = 'event' AND source_id = ANY(sources);
            IF l3 THEN
                WITH dropped AS (DELETE FROM epic_ref_sources s WHERE s.source_project_id IS NULL AND s.source_kind = 'event' AND s.source_id = ANY(sources) RETURNING s.id)
                DELETE FROM epic_ref_edges e WHERE e.source = ANY(ARRAY(SELECT d.id FROM dropped d));
            END IF;
            RETURN;
        END IF;
        IF write_l0 THEN
            EXECUTE 'DELETE FROM checklist.epic_incoming_refs WHERE source_project_id = $1 AND source_kind = ''event'' AND source_id = ANY($2)' USING project, sources;
        END IF;
        DELETE FROM epic_unproven_sources WHERE source_project_id = project AND source_kind = 'event' AND source_id = ANY(sources);
        IF l3 THEN
            WITH dropped AS (DELETE FROM epic_ref_sources s WHERE s.source_project_id = project AND s.source_kind = 'event' AND s.source_id = ANY(sources) RETURNING s.id)
            DELETE FROM epic_ref_edges e WHERE e.source = ANY(ARRAY(SELECT d.id FROM dropped d));
        END IF;
    END
    $body$$ddl$;
END
$fn$;

-- Install dual-arm L0/L3 reader functions when an operator switches readers to 'l0' after a
-- validated online L0 rebuild.
CREATE FUNCTION epic_ref_install_dual_readers() RETURNS void
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $fn$
BEGIN
    IF to_regclass('checklist.epic_incoming_refs') IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000',
            MESSAGE = 'cannot install L0 readers while epic_incoming_refs does not exist';
    END IF;
    EXECUTE $ddl$CREATE OR REPLACE FUNCTION checklist.epic_refs_to(wanted text)
    RETURNS TABLE (source_project_id text, source_kind text, source_id text, target text)
    LANGUAGE sql STABLE AS $body$
        SELECT r.source_project_id::text, r.source_kind, r.source_id::text, r.target::text
        FROM checklist.epic_incoming_refs r
        WHERE r.target = wanted AND NOT (SELECT checklist.epic_ref_reads_l3())
        UNION ALL
        SELECT s.source_project_id, s.source_kind, s.source_id, t.target::text
        FROM (SELECT d.id, d.target FROM checklist.epic_ref_targets d
              WHERE d.target = wanted AND (SELECT checklist.epic_ref_reads_l3()) OFFSET 0) t
        CROSS JOIN LATERAL (
            SELECT v.source_project_id::text, v.source_kind COLLATE "default" AS source_kind, v.source_id::text
            FROM checklist.epic_ref_edges e
            CROSS JOIN LATERAL (SELECT w.source_project_id, w.source_kind, w.source_id
                                FROM checklist.epic_ref_sources w WHERE w.id = e.source OFFSET 0) v
            WHERE e.target = t.id
            UNION ALL
            SELECT k.source_project_id::text, k.source_kind COLLATE "default", k.source_id::text
            FROM checklist.epic_ref_shape_keys h
            CROSS JOIN LATERAL (SELECT w.source_project_id, w.source_kind, w.source_id
                                FROM checklist.epic_ref_sources w WHERE w.shape = h.shape OFFSET 0) k
            WHERE h.target = t.id
        ) s
    $body$$ddl$;
    EXECUTE $ddl$CREATE OR REPLACE FUNCTION checklist.epic_refs_from(kind text, source text, project text)
    RETURNS TABLE (target text)
    LANGUAGE sql STABLE AS $body$
        SELECT r.target::text FROM checklist.epic_incoming_refs r
        WHERE r.source_project_id = project AND r.source_kind = kind AND r.source_id = source
          AND NOT (SELECT checklist.epic_ref_reads_l3())
        UNION ALL
        SELECT r.target::text FROM checklist.epic_incoming_refs r
        WHERE project IS NULL AND r.source_project_id IS NULL AND r.source_kind = kind AND r.source_id = source
          AND NOT (SELECT checklist.epic_ref_reads_l3())
        UNION ALL
        SELECT (SELECT t.target::text FROM checklist.epic_ref_targets t WHERE t.id = x.target)
        FROM ((SELECT v.id, v.shape FROM checklist.epic_ref_sources v
               WHERE v.source_project_id = project AND v.source_kind = kind AND v.source_id = source
               UNION ALL
               SELECT v.id, v.shape FROM checklist.epic_ref_sources v
               WHERE project IS NULL AND v.source_project_id IS NULL AND v.source_kind = kind AND v.source_id = source)
              OFFSET 0) s
        CROSS JOIN LATERAL (
            SELECT e.target FROM checklist.epic_ref_edges e WHERE e.source = s.id
            UNION ALL
            SELECT h.target FROM checklist.epic_ref_shape_keys h WHERE h.shape = s.shape
        ) x
        WHERE (SELECT checklist.epic_ref_reads_l3())
    $body$$ddl$;
END
$fn$;

-- Prepare an online L0 rollback rebuild from L3: under the exclusive fence, recreate
-- checklist.epic_incoming_refs with its exact schema, unique constraint, target index and grants,
-- install dual writers, and enable live L0 write-through while rebuilding.
CREATE FUNCTION epic_ref_l0_rebuild_prepare() RETURNS void
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    cur_readers text;
    grantee text;
BEGIN
    PERFORM 1 FROM epic_reference_fence WHERE singleton FOR UPDATE;
    IF NOT epic_ref_l3_enabled() THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'L3 writes must be active to rebuild L0 from L3';
    END IF;
    SELECT l.readers INTO cur_readers FROM epic_ref_layout l WHERE l.singleton FOR UPDATE;
    IF cur_readers = 'l0' THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'switch readers to l3 before restarting an L0 rebuild';
    END IF;
    IF to_regclass('checklist.epic_incoming_refs') IS NULL THEN
        EXECUTE 'CREATE TABLE checklist.epic_incoming_refs (
            source_kind text NOT NULL CHECK (source_kind IN (''record'', ''event'')),
            source_id checklist.entity_id NOT NULL,
            source_project_id checklist.entity_id REFERENCES checklist.projects,
            target checklist.entity_id NOT NULL,
            UNIQUE NULLS NOT DISTINCT (source_project_id, source_kind, source_id, target)
        )';
        EXECUTE 'CREATE INDEX epic_incoming_target_idx
            ON checklist.epic_incoming_refs (target, source_kind, source_id)';
        FOR grantee IN
            SELECT DISTINCT CASE WHEN a.grantee = 0 THEN 'PUBLIC' ELSE a.grantee::regrole::text END
            FROM pg_class c CROSS JOIN LATERAL aclexplode(c.relacl) a
            WHERE c.oid = 'checklist.epic_ref_sources'::regclass
              AND a.privilege_type IN ('INSERT', 'UPDATE', 'DELETE')
              AND a.grantee <> c.relowner
        LOOP
            EXECUTE format('GRANT SELECT, INSERT, DELETE ON checklist.epic_incoming_refs TO %s', grantee);
        END LOOP;
        FOR grantee IN
            SELECT DISTINCT CASE WHEN a.grantee = 0 THEN 'PUBLIC' ELSE a.grantee::regrole::text END
            FROM pg_class c CROSS JOIN LATERAL aclexplode(c.relacl) a
            WHERE c.oid = 'checklist.epic_ref_sources'::regclass
              AND a.privilege_type = 'SELECT'
              AND a.grantee <> c.relowner
        LOOP
            EXECUTE format('GRANT SELECT ON checklist.epic_incoming_refs TO %s', grantee);
        END LOOP;
    ELSE
        EXECUTE 'TRUNCATE checklist.epic_incoming_refs';
    END IF;
    PERFORM epic_ref_install_dual_writers();
    INSERT INTO epic_ref_layout (l3_writes, readers, readers_since, l0_writes,
        l0_rebuild_started_at, l0_rebuild_completed_at, l0_rebuild_after_id,
        l0_rebuild_stop, validated_run, l0_validated_run)
    VALUES (true, 'l3', now(), true, now(), NULL, 0, false, NULL, NULL)
    ON CONFLICT (singleton) DO UPDATE
    SET l0_writes = true, l0_rebuild_started_at = now(), l0_rebuild_completed_at = NULL,
        l0_rebuild_after_id = 0, l0_rebuild_stop = false, validated_run = NULL,
        l0_validated_run = NULL;
END
$$;

CREATE FUNCTION epic_ref_l0_rebuild_current(generation timestamptz) RETURNS boolean
LANGUAGE sql STABLE SET search_path = checklist, pg_catalog AS $$
    SELECT to_regclass('checklist.epic_incoming_refs') IS NOT NULL
       AND coalesce((SELECT l.l3_writes AND l.l0_writes AND l.l0_rebuild_started_at = generation
                     FROM epic_ref_layout l WHERE l.singleton), false)
$$;

CREATE FUNCTION epic_ref_l0_rebuild_paused(started timestamptz, max_seconds integer) RETURNS boolean
LANGUAGE sql STABLE SET search_path = checklist, pg_catalog AS $$
    SELECT coalesce((SELECT l.l0_rebuild_stop FROM epic_ref_layout l WHERE l.singleton), false)
        OR coalesce(clock_timestamp() - started > max_seconds * interval '1 second', false)
$$;

-- One short batch of online L0 rebuild under the exclusive epic_reference_fence so concurrent
-- writers cannot race a source between read and insert. Returns the number of L3 sources copied.
CREATE FUNCTION epic_ref_l0_rebuild_step(batch integer DEFAULT 200) RETURNS integer
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    state record;
    batch_ids bigint[];
    last_id bigint;
    n integer;
BEGIN
    IF batch IS NULL OR batch < 1 THEN
        RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'batch must be at least 1';
    END IF;
    IF to_regclass('checklist.epic_incoming_refs') IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000',
            MESSAGE = 'epic_incoming_refs is retired; run checklist.epic_ref_l0_rebuild_prepare() first';
    END IF;
    PERFORM 1 FROM epic_reference_fence WHERE singleton FOR UPDATE;
    SELECT * INTO state FROM epic_ref_layout l WHERE l.singleton FOR UPDATE;
    IF NOT FOUND OR state.l0_writes IS NOT TRUE OR state.l3_writes IS NOT TRUE
       OR state.l0_rebuild_started_at IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000',
            MESSAGE = 'L0 rebuild is not active; run checklist.epic_ref_l0_rebuild_prepare() first';
    END IF;
    IF state.l0_rebuild_completed_at IS NOT NULL THEN
        RETURN 0;
    END IF;
    SELECT array_agg(s.id ORDER BY s.id), max(s.id) INTO batch_ids, last_id
    FROM (SELECT id FROM epic_ref_sources WHERE id > state.l0_rebuild_after_id ORDER BY id LIMIT batch) s;
    n := coalesce(cardinality(batch_ids), 0);
    IF n > 0 THEN
        EXECUTE $q$
            INSERT INTO checklist.epic_incoming_refs (source_kind, source_id, source_project_id, target)
            SELECT s.source_kind COLLATE "default", s.source_id, s.source_project_id, t.target
            FROM checklist.epic_ref_sources s
            JOIN checklist.epic_ref_edges e ON e.source = s.id
            JOIN checklist.epic_ref_targets t ON t.id = e.target
            WHERE s.id = ANY($1)
            UNION ALL
            SELECT s.source_kind COLLATE "default", s.source_id, s.source_project_id, t.target
            FROM checklist.epic_ref_sources s
            JOIN checklist.epic_ref_shape_keys k ON k.shape = s.shape
            JOIN checklist.epic_ref_targets t ON t.id = k.target
            WHERE s.id = ANY($1)
            ON CONFLICT DO NOTHING
        $q$ USING batch_ids;
    END IF;
    UPDATE epic_ref_layout
    SET l0_rebuild_after_id = coalesce(last_id, l0_rebuild_after_id),
        l0_rebuild_completed_at = CASE WHEN n < batch THEN coalesce(l0_rebuild_completed_at, now())
                                       ELSE l0_rebuild_completed_at END
    WHERE singleton;
    RETURN n;
END
$$;

-- Resumable, throttled online L0 rebuild from L3. Commits every short batch (200 ms lock_timeout,
-- retrying lock/deadlock/serialization conflicts).
CREATE PROCEDURE epic_ref_l0_rebuild_run(batch integer DEFAULT 200, pause_ratio double precision DEFAULT 1.0,
                                         max_wal_mb_per_s double precision DEFAULT 8.0,
                                         max_seconds integer DEFAULT NULL)
LANGUAGE plpgsql AS $$
DECLARE
    generation timestamptz;
    done_at timestamptz;
    started timestamptz := clock_timestamp();
    batch_start timestamptz;
    wal_start pg_lsn;
    eff_pause double precision := greatest(0.0, coalesce(pause_ratio, 0.0));
    eff_wal double precision := coalesce(max_wal_mb_per_s, 8.0);
    batches bigint := 0;
    conflicts bigint := 0;
BEGIN
    IF batch IS NULL OR batch < 1 THEN
        RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'batch must be at least 1';
    END IF;
    IF eff_wal <= 0 THEN
        RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'max_wal_mb_per_s must be positive';
    END IF;
    IF to_regclass('checklist.epic_incoming_refs') IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000',
            MESSAGE = 'epic_incoming_refs is retired; run checklist.epic_ref_l0_rebuild_prepare() first';
    END IF;
    UPDATE checklist.epic_ref_layout
    SET l0_rebuild_stop = false
    WHERE singleton AND l0_writes AND l3_writes AND l0_rebuild_started_at IS NOT NULL
    RETURNING l0_rebuild_started_at, l0_rebuild_completed_at INTO generation, done_at;
    IF generation IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000',
            MESSAGE = 'L0 rebuild is not active; run checklist.epic_ref_l0_rebuild_prepare() first';
    END IF;
    COMMIT;
    LOOP
        IF NOT checklist.epic_ref_l0_rebuild_current(generation) THEN
            RAISE NOTICE 'epic_ref L0 rebuild stopped: state changed while it ran';
            RETURN;
        END IF;
        SELECT l.l0_rebuild_completed_at INTO done_at FROM checklist.epic_ref_layout l WHERE l.singleton;
        IF done_at IS NOT NULL THEN
            RAISE NOTICE 'epic_ref L0 rebuild complete: % batches, % conflicts retried', batches, conflicts;
            RETURN;
        END IF;
        EXIT WHEN checklist.epic_ref_l0_rebuild_paused(started, max_seconds);
        batch_start := clock_timestamp();
        wal_start := pg_current_wal_insert_lsn();
        BEGIN
            PERFORM set_config('lock_timeout', '200ms', true);
            PERFORM checklist.epic_ref_l0_rebuild_step(batch);
            batches := batches + 1;
        EXCEPTION WHEN serialization_failure OR deadlock_detected OR lock_not_available THEN
            conflicts := conflicts + 1;
        END;
        COMMIT;
        PERFORM pg_sleep(checklist.epic_ref_backfill_pause(batch_start, wal_start, eff_pause, eff_wal));
        COMMIT;
    END LOOP;
    RAISE NOTICE 'epic_ref L0 rebuild paused: % batches, % conflicts retried; CALL again to resume',
        batches, conflicts;
END
$$;

REVOKE EXECUTE ON FUNCTION epic_ref_install_dual_writers(), epic_ref_install_dual_readers(),
    epic_ref_l0_rebuild_prepare(), epic_ref_l0_rebuild_current(timestamptz),
    epic_ref_l0_rebuild_paused(timestamptz, integer), epic_ref_l0_rebuild_step(integer) FROM PUBLIC;
REVOKE EXECUTE ON PROCEDURE epic_ref_l0_rebuild_run(integer, double precision, double precision, integer) FROM PUBLIC;
