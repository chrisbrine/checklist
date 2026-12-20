-- CL-769 phase A: online, resumable, throttled L3 backfill (docs/server/reference-index-
-- layout-study.md section 6, step 3) and the operator switch. Run by an operator, never by
-- the server: CALL checklist.epic_ref_backfill_run(...) (deploy/nalgrove/reference-l3-backfill.md).
--
-- The backfill makes each source's L3 edge set exactly its epic_incoming_refs set, which
-- stays authoritative. It re-reads the source row (FOR SHARE, so no concurrent update or
-- delete lands between the read and the write) only to learn which of those targets are
-- the document's keys and so belong in its shape. Targets that the current document would
-- not produce (move-import Epic proofs, rows indexed by older trigger versions) are kept as
-- values and counted as drift. Sources with no structural row are copied last from L0.
SET LOCAL search_path TO checklist, pg_catalog;

-- Copy one source row's L0 edge set into L3; drift when the document would index another set.
CREATE FUNCTION epic_ref_backfill_source(kind text, family text, masked text[], doc jsonb,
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
    IF project IS NULL THEN
        indexed := ARRAY(SELECT e.target::text FROM epic_incoming_refs e
                         WHERE e.source_project_id IS NULL AND e.source_kind = kind AND e.source_id = source);
    ELSE
        indexed := ARRAY(SELECT e.target::text FROM epic_incoming_refs e
                         WHERE e.source_project_id = project AND e.source_kind = kind AND e.source_id = source);
    END IF;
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

-- One batch of a structural table in primary-key order, its rows locked FOR SHARE.
-- Kind and masked columns come from the table's epic_ref_row trigger arguments.
CREATE FUNCTION epic_ref_backfill_rows(walk text, batch integer) RETURNS integer
LANGUAGE plpgsql SET search_path = checklist, pg_catalog SET TimeZone = 'UTC' SET DateStyle = 'ISO, YMD' AS $$
DECLARE
    progress record;
    args text[];
    key_list text;
    key_params text;
    key_text text;
    item record;
    outcome record;
    last_key text[];
    n integer := 0;
    drifted integer := 0;
    carried bigint := 0;
BEGIN
    SELECT b.after_key, b.done INTO progress FROM epic_ref_backfill b WHERE b.source_table = walk FOR UPDATE;
    IF NOT FOUND OR progress.done THEN
        RETURN 0;
    END IF;
    SELECT (string_to_array(encode(t.tgargs, 'escape'), '\000'))[1:t.tgnargs] INTO args
    FROM pg_trigger t
    WHERE t.tgrelid = format('checklist.%I', walk)::regclass AND t.tgname = 'epic_ref_row' AND t.tgparentid = 0;
    SELECT string_agg(format('t.%I', a.attname), ', ' ORDER BY k.ord),
           string_agg(format('$1[%s]::%s', k.ord, format_type(a.atttypid, a.atttypmod)), ', ' ORDER BY k.ord),
           string_agg(format('t.%I::text', a.attname), ', ' ORDER BY k.ord)
    INTO key_list, key_params, key_text
    FROM pg_index i CROSS JOIN LATERAL unnest(i.indkey::int2[]) WITH ORDINALITY k(attnum, ord)
    JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum
    WHERE i.indrelid = format('checklist.%I', walk)::regclass AND i.indisprimary;
    PERFORM 1 FROM epic_reference_fence WHERE singleton FOR SHARE;
    FOR item IN EXECUTE format(
        'SELECT to_jsonb(t) AS doc, ARRAY[%s] AS pk FROM checklist.%I t %s ORDER BY %s LIMIT $2 FOR SHARE',
        key_text, walk,
        CASE WHEN progress.after_key IS NULL THEN '' ELSE format('WHERE (%s) > (%s)', key_list, key_params) END,
        key_list)
    USING progress.after_key, batch
    LOOP
        SELECT * INTO outcome FROM epic_ref_backfill_source(
            CASE WHEN walk = 'events' OR args[1] = 'event' THEN 'event' ELSE 'record' END,
            walk, args[2:], item.doc);
        n := n + 1;
        drifted := drifted + outcome.drift::integer;
        carried := carried + outcome.carried;
        last_key := item.pk;
    END LOOP;
    UPDATE epic_ref_backfill b
    SET after_key = coalesce(last_key, b.after_key), done = n < batch, rows_read = b.rows_read + n,
        drift_sources = b.drift_sources + drifted, carried_edges = b.carried_edges + carried,
        updated_at = clock_timestamp()
    WHERE b.source_table = walk;
    RETURN n;
END
$$;

-- The next indexed L0 source after `after` (segment, project, kind, source) in unique-index
-- order: every scoped source first, then the NULL-scope ones; NULL when none is left.
-- One index descent per call, so a walk never reads every edge row.
CREATE FUNCTION epic_ref_l0_next_source(after text[]) RETURNS text[]
LANGUAGE plpgsql STABLE SET search_path = checklist, pg_catalog AS $$
DECLARE
    found text[];
BEGIN
    IF after IS NULL THEN
        SELECT ARRAY['scoped', e.source_project_id, e.source_kind, e.source_id] INTO found
        FROM epic_incoming_refs e WHERE e.source_project_id IS NOT NULL
        ORDER BY e.source_project_id, e.source_kind, e.source_id LIMIT 1;
    ELSIF after[1] = 'scoped' THEN
        SELECT ARRAY['scoped', e.source_project_id, e.source_kind, e.source_id] INTO found
        FROM epic_incoming_refs e
        WHERE (e.source_project_id, e.source_kind, e.source_id) > (after[2], after[3], after[4])
        ORDER BY e.source_project_id, e.source_kind, e.source_id LIMIT 1;
    END IF;
    IF found IS NOT NULL THEN
        RETURN found;
    END IF;
    IF after IS NULL OR after[1] = 'scoped' THEN
        SELECT ARRAY['null', NULL, e.source_kind, e.source_id] INTO found
        FROM epic_incoming_refs e WHERE e.source_project_id IS NULL
        ORDER BY e.source_kind, e.source_id LIMIT 1;
    ELSE
        SELECT ARRAY['null', NULL, e.source_kind, e.source_id] INTO found
        FROM epic_incoming_refs e
        WHERE e.source_project_id IS NULL AND (e.source_kind, e.source_id) > (after[3], after[4])
        ORDER BY e.source_kind, e.source_id LIMIT 1;
    END IF;
    RETURN found;
END
$$;

-- One source's L0 targets, by its (segment, project, kind, source) key.
CREATE FUNCTION epic_ref_l0_targets(key text[]) RETURNS text[]
LANGUAGE sql STABLE SET search_path = checklist, pg_catalog AS $$
    SELECT ARRAY(
        SELECT e.target::text FROM epic_incoming_refs e
        WHERE e.source_project_id = key[2] AND e.source_kind = key[3] AND e.source_id = key[4]
        UNION ALL
        SELECT e.target::text FROM epic_incoming_refs e
        WHERE key[2] IS NULL AND e.source_project_id IS NULL AND e.source_kind = key[3] AND e.source_id = key[4])
$$;

-- One batch of the last walk: copy L0 sources that no structural row produced as values.
CREATE FUNCTION epic_ref_backfill_orphans(batch integer) RETURNS integer
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    progress record;
    key text[];
    last_key text[];
    targets text[];
    n integer := 0;
    copied bigint := 0;
BEGIN
    SELECT b.after_key, b.done INTO progress FROM epic_ref_backfill b
    WHERE b.source_table = 'epic_incoming_refs' FOR UPDATE;
    IF NOT FOUND OR progress.done THEN
        RETURN 0;
    END IF;
    PERFORM 1 FROM epic_reference_fence WHERE singleton FOR SHARE;
    key := progress.after_key;
    WHILE n < batch LOOP
        key := epic_ref_l0_next_source(key);
        EXIT WHEN key IS NULL;
        n := n + 1;
        last_key := key;
        CONTINUE WHEN (SELECT s.id FROM epic_ref_source(key[3], key[4], key[2]) s) IS NOT NULL;
        targets := epic_ref_l0_targets(key);
        PERFORM epic_ref_l3_add_values(key[3], key[4], key[2], targets);
        copied := copied + cardinality(targets);
    END LOOP;
    UPDATE epic_ref_backfill b
    SET after_key = coalesce(last_key, b.after_key), done = n < batch, rows_read = b.rows_read + n,
        carried_edges = b.carried_edges + copied, updated_at = clock_timestamp()
    WHERE b.source_table = 'epic_incoming_refs';
    RETURN n;
END
$$;

-- The operator's rollout row and the backfill walks, created on first use and after a
-- rebuild: every structural table in name order, then the walk over L0 itself.
CREATE FUNCTION epic_ref_backfill_prepare() RETURNS void
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
BEGIN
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

-- One backfill batch of the named walk (see epic_ref_backfill).
CREATE FUNCTION epic_ref_backfill_step(walk text, batch integer) RETURNS integer
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
BEGIN
    IF NOT epic_ref_l3_enabled() THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'L3 writes are off; run epic_ref_l3_rebuild() first';
    END IF;
    IF walk = 'epic_incoming_refs' THEN
        RETURN epic_ref_backfill_orphans(batch);
    END IF;
    RETURN epic_ref_backfill_rows(walk, batch);
END
$$;

-- Run the backfill until it completes, is stopped (UPDATE checklist.epic_ref_layout SET
-- backfill_stop = true) or max_seconds pass; CALL it again to resume. Each batch is its own
-- transaction with a 200 ms lock timeout, so the backfill waits for production and never the
-- other way round for long; a batch that meets a lock or serialization conflict is retried
-- later. After each batch it pauses pause_ratio times the batch's time, and longer when the
-- batch wrote WAL faster than max_wal_mb_per_s.
CREATE PROCEDURE epic_ref_backfill_run(batch integer DEFAULT 200, pause_ratio double precision DEFAULT 1.0,
                                       max_wal_mb_per_s double precision DEFAULT 8.0,
                                       max_seconds integer DEFAULT NULL)
LANGUAGE plpgsql AS $$
DECLARE
    walk text;
    started timestamptz := clock_timestamp();
    batch_start timestamptz;
    wal_start pg_lsn;
    worked double precision;
    batches bigint := 0;
    conflicts bigint := 0;
BEGIN
    IF NOT checklist.epic_ref_l3_enabled() THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'L3 writes are off; run checklist.epic_ref_l3_rebuild() first';
    END IF;
    PERFORM checklist.epic_ref_backfill_prepare();
    UPDATE checklist.epic_ref_layout
    SET backfill_stop = false, backfill_started_at = coalesce(backfill_started_at, now()) WHERE singleton;
    COMMIT;
    LOOP
        SELECT b.source_table INTO walk FROM checklist.epic_ref_backfill b
        WHERE NOT b.done ORDER BY b.ordinal LIMIT 1;
        IF walk IS NULL THEN
            UPDATE checklist.epic_ref_layout SET backfill_completed_at = coalesce(backfill_completed_at, now())
            WHERE singleton AND l3_writes;
            COMMIT;
            RAISE NOTICE 'epic_ref backfill complete: % batches, % conflicts retried', batches, conflicts;
            RETURN;
        END IF;
        EXIT WHEN NOT checklist.epic_ref_l3_enabled()
            OR (SELECT l.backfill_stop FROM checklist.epic_ref_layout l WHERE l.singleton)
            OR clock_timestamp() - started > max_seconds * interval '1 second';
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
        worked := extract(epoch FROM clock_timestamp() - batch_start);
        PERFORM pg_sleep(least(10.0, greatest(worked * pause_ratio,
            (pg_current_wal_insert_lsn() - wal_start)::double precision / (max_wal_mb_per_s * 1048576.0) - worked)));
        COMMIT;
    END LOOP;
    RAISE NOTICE 'epic_ref backfill paused at %: % batches, % conflicts retried; CALL again to resume',
        walk, batches, conflicts;
END
$$;

-- Stop maintaining L3 at once, without a deploy (for example if L3 writes fail). L3 is then
-- stale: a new epic_ref_l3_rebuild(), backfill and validation must follow before any use.
CREATE FUNCTION epic_ref_l3_disable() RETURNS void
LANGUAGE sql SET search_path = checklist, pg_catalog AS $$
    INSERT INTO epic_ref_layout (l3_writes, backfill_stop) VALUES (false, true)
    ON CONFLICT (singleton) DO UPDATE
    SET l3_writes = false, backfill_stop = true, backfill_started_at = NULL,
        backfill_completed_at = NULL, validated_run = NULL
$$;

-- Empty L3 under the exclusive corpus fence (it waits for every reference writer, so none is
-- half-written) and reset the rollout state, with L3 maintenance on or off afterwards.
CREATE FUNCTION epic_ref_l3_reset(keep_writing boolean) RETURNS void
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
BEGIN
    PERFORM 1 FROM epic_reference_fence WHERE singleton FOR UPDATE;
    TRUNCATE epic_ref_edges, epic_ref_sources, epic_ref_shape_keys, epic_ref_shapes, epic_ref_targets;
    DELETE FROM epic_ref_backfill;
    INSERT INTO epic_ref_layout (l3_writes, backfill_stop) VALUES (keep_writing, NOT keep_writing)
    ON CONFLICT (singleton) DO UPDATE
    SET l3_writes = excluded.l3_writes, backfill_stop = excluded.backfill_stop, backfill_started_at = NULL,
        backfill_completed_at = NULL, validated_run = NULL;
END
$$;

-- Empty L3 and maintain it again from now on; the backfill then starts from the beginning.
CREATE FUNCTION epic_ref_l3_rebuild() RETURNS void
LANGUAGE sql SET search_path = checklist, pg_catalog AS $$
    SELECT epic_ref_l3_reset(true)
$$;

-- Phase A rollback: stop L3 maintenance and empty L3. epic_incoming_refs, which every reader
-- still uses, is untouched; dropping the empty tables is a later forward migration.
CREATE FUNCTION epic_ref_l3_retire() RETURNS void
LANGUAGE sql SET search_path = checklist, pg_catalog AS $$
    SELECT epic_ref_l3_reset(false)
$$;

REVOKE EXECUTE ON FUNCTION epic_ref_backfill_source(text, text, text[], jsonb), epic_ref_backfill_rows(text, integer),
    epic_ref_backfill_orphans(integer), epic_ref_backfill_step(text, integer), epic_ref_backfill_prepare(),
    epic_ref_l3_disable(), epic_ref_l3_reset(boolean), epic_ref_l3_rebuild(), epic_ref_l3_retire() FROM PUBLIC;
REVOKE EXECUTE ON PROCEDURE epic_ref_backfill_run(integer, double precision, double precision, integer) FROM PUBLIC;
