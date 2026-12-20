-- CL-782 phase B: every reader of epic_incoming_refs (L0) reads through one gate that
-- selects L0 or the compact L3 layout (070243). Readers use L3 only after an operator sets
-- epic_ref_layout.readers to 'l3', which needs a completed backfill whose latest finished
-- validation found no difference; setting 'l0' is the instant rollback (no deploy). Dual
-- write keeps both layouts equal at every snapshot, so a flip between two statements of
-- one transaction changes no answer. Only functions and two columns of the one-row
-- epic_ref_layout change, so the migration takes milliseconds on any store.
SET LOCAL search_path TO checklist, pg_catalog;

ALTER TABLE epic_ref_layout
    ADD COLUMN readers text NOT NULL DEFAULT 'l0' CHECK (readers IN ('l0', 'l3')),
    ADD COLUMN readers_since timestamptz,
    ADD CONSTRAINT epic_ref_layout_readers_since_check CHECK (readers = 'l0' OR readers_since IS NOT NULL);

-- Whether readers use L3: chosen by the operator, L3 maintained and its validation still
-- standing (a later failing run or a disable sends every reader back to L0 at once).
-- Consumers call it as an uncorrelated scalar subquery, so it runs once per statement.
CREATE FUNCTION epic_ref_reads_l3() RETURNS boolean
LANGUAGE sql STABLE SET search_path = checklist, pg_catalog AS $$
    SELECT coalesce((SELECT l.readers = 'l3' AND l.l3_writes AND l.validated_run IS NOT NULL
                     FROM epic_ref_layout l WHERE l.singleton), false)
$$;

-- Every edge to one target string: (source project, kind, source, target). Without SET
-- options the planner inlines it into the calling statement, so each arm is planned as an
-- index probe on the caller's key, and the gate prunes the unused layout once per statement
-- (One-Time Filter). L3 finds a target's value edges through epic_ref_edges (target, source)
-- and the sources whose shape holds it as a key through epic_ref_shape_keys (target, shape).
-- The dictionary probe and each shape's sources are OFFSET 0 subqueries, so they stay
-- index probes under a caller's LIMIT: a common JSON key fans out to many sources, and that
-- estimate would otherwise make a sequential scan look cheap for the first row.
-- source_kind keeps the default collation of L0's column, so a caller's kind filter stays
-- an index condition there.
CREATE FUNCTION epic_refs_to(wanted text)
RETURNS TABLE (source_project_id text, source_kind text, source_id text, target text)
LANGUAGE sql STABLE AS $$
    SELECT r.source_project_id::text, r.source_kind, r.source_id::text, r.target::text
    FROM checklist.epic_incoming_refs r
    WHERE r.target = wanted AND NOT (SELECT checklist.epic_ref_reads_l3())
    UNION ALL
    SELECT s.source_project_id, s.source_kind, s.source_id, t.target::text
    FROM (SELECT d.id, d.target FROM checklist.epic_ref_targets d
          WHERE d.target = wanted AND (SELECT checklist.epic_ref_reads_l3()) OFFSET 0) t
    CROSS JOIN LATERAL (
        SELECT v.source_project_id::text, v.source_kind COLLATE "default" AS source_kind, v.source_id::text
        FROM checklist.epic_ref_edges e JOIN checklist.epic_ref_sources v ON v.id = e.source
        WHERE e.target = t.id
        UNION ALL
        SELECT k.source_project_id::text, k.source_kind COLLATE "default", k.source_id::text
        FROM checklist.epic_ref_shape_keys h
        CROSS JOIN LATERAL (SELECT w.source_project_id, w.source_kind, w.source_id
                            FROM checklist.epic_ref_sources w WHERE w.shape = h.shape OFFSET 0) k
        WHERE h.target = t.id
    ) s
$$;

-- Every target of one source (a NULL project names the projectless scope), through the
-- same gate; inlined like epic_refs_to. Each target string is one primary-key probe.
CREATE FUNCTION epic_refs_from(kind text, source text, project text) RETURNS TABLE (target text)
LANGUAGE sql STABLE AS $$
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
$$;

-- The operator's reader switch. 'l3' refuses (55000) unless L3 is maintained, its backfill
-- completed and the latest finished validation run passed against that backfill; 'l0' is
-- always allowed. Returns the layout readers use from now on.
CREATE FUNCTION epic_ref_set_readers(layout text) RETURNS text
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    state record;
    latest record;
BEGIN
    IF layout IS NULL OR layout NOT IN ('l0', 'l3') THEN
        RAISE EXCEPTION USING ERRCODE = '22023', MESSAGE = 'readers must be l0 or l3';
    END IF;
    INSERT INTO epic_ref_layout DEFAULT VALUES ON CONFLICT DO NOTHING;
    SELECT * INTO state FROM epic_ref_layout l WHERE l.singleton FOR UPDATE;
    SELECT * INTO latest FROM epic_ref_validation_runs r WHERE r.finished_at IS NOT NULL
    ORDER BY r.id DESC LIMIT 1;
    IF layout = 'l3' AND (NOT state.l3_writes OR state.backfill_completed_at IS NULL
        OR state.validated_run IS NULL OR latest.id IS DISTINCT FROM state.validated_run
        OR latest.differences IS DISTINCT FROM 0
        OR latest.backfill_completed_at IS DISTINCT FROM state.backfill_completed_at) THEN
        RAISE EXCEPTION USING ERRCODE = '55000',
            MESSAGE = 'L3 readers need a completed backfill and a passing latest validation run';
    END IF;
    UPDATE epic_ref_layout l SET readers = layout,
        readers_since = CASE WHEN l.readers = layout THEN coalesce(l.readers_since, now()) ELSE now() END
    WHERE l.singleton;
    RETURN layout;
END
$$;

-- As 070246, and readers return to L0 with the stop.
CREATE OR REPLACE FUNCTION epic_ref_l3_disable() RETURNS void
LANGUAGE sql SET search_path = checklist, pg_catalog AS $$
    INSERT INTO epic_ref_layout (l3_writes, backfill_stop) VALUES (false, true)
    ON CONFLICT (singleton) DO UPDATE
    SET l3_writes = false, backfill_stop = true, backfill_started_at = NULL, backfill_completed_at = NULL,
        validated_run = NULL, readers = 'l0', readers_since = now()
$$;

-- As 070246, and readers return to L0. RESTART IDENTITY starts the new L3 at ID 1, so the
-- next validation does not walk the emptied low ID ranges (CL-769 review advice 5).
CREATE OR REPLACE FUNCTION epic_ref_l3_reset(keep_writing boolean) RETURNS void
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
BEGIN
    PERFORM 1 FROM epic_reference_fence WHERE singleton FOR UPDATE;
    TRUNCATE epic_ref_edges, epic_ref_sources, epic_ref_shape_keys, epic_ref_shapes, epic_ref_targets
        RESTART IDENTITY;
    DELETE FROM epic_ref_backfill;
    INSERT INTO epic_ref_layout (l3_writes, backfill_stop) VALUES (keep_writing, NOT keep_writing)
    ON CONFLICT (singleton) DO UPDATE
    SET l3_writes = excluded.l3_writes, backfill_stop = excluded.backfill_stop, backfill_started_at = NULL,
        backfill_completed_at = NULL, validated_run = NULL, readers = 'l0', readers_since = now();
END
$$;

-- As 070247; a finished run that revokes the validation also sends readers back to L0.
CREATE OR REPLACE FUNCTION epic_ref_validation_close(run bigint) RETURNS bigint
LANGUAGE sql SET search_path = checklist, pg_catalog AS $$
    UPDATE epic_ref_validation_runs r SET finished_at = now() WHERE r.id = run AND r.walk = 'done';
    UPDATE epic_ref_layout l
    SET validated_run = CASE WHEN l.l3_writes AND r.differences = 0
                                  AND r.backfill_completed_at = l.backfill_completed_at THEN r.id END,
        readers = CASE WHEN l.l3_writes AND r.differences = 0
                            AND r.backfill_completed_at = l.backfill_completed_at THEN l.readers ELSE 'l0' END,
        readers_since = CASE WHEN l.l3_writes AND r.differences = 0
                                  AND r.backfill_completed_at = l.backfill_completed_at THEN l.readers_since
                             WHEN l.readers = 'l3' THEN now() ELSE l.readers_since END
    FROM epic_ref_validation_runs r
    WHERE l.singleton AND r.id = run AND r.walk = 'done';
    SELECT r.differences FROM epic_ref_validation_runs r WHERE r.id = run;
$$;

REVOKE EXECUTE ON FUNCTION epic_ref_set_readers(text) FROM PUBLIC;
