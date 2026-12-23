-- CL-803 phase C: retire epic_incoming_refs (L0) after the L3 reader soak.
-- On any populated store, refuses (55000) unless epic_ref_retirement_receipts has a row and
-- epic_ref_l0_retirement_check() passes for the receipt's soak (default 7 days). On an empty
-- store (new test/move destination), proceeds cleanly to L3-only while leaving rollout tables
-- empty. Stops all L0 reads and writes, adds metadata-only val_digest on epic_ref_sources to
-- skip unchanged L3 re-indexes, replaces epic_refs_to/epic_refs_from with pure L3-only SQL,
-- and drops checklist.epic_incoming_refs and its indexes (instant).
SET LOCAL search_path TO checklist, pg_catalog;

DO $retire_gate$
DECLARE
    receipt record;
    soak_iv interval := interval '7 days';
BEGIN
    IF EXISTS (SELECT 1 FROM checklist.epic_incoming_refs)
       OR EXISTS (SELECT 1 FROM checklist.epic_ref_layout)
       OR EXISTS (SELECT 1 FROM checklist.epic_ref_sources)
       OR EXISTS (SELECT 1 FROM checklist.projects) THEN
        SELECT r.id, r.evidence INTO receipt FROM checklist.epic_ref_retirement_receipts r
        ORDER BY r.id DESC LIMIT 1;
        IF NOT FOUND THEN
            RAISE EXCEPTION USING ERRCODE = '55000',
                MESSAGE = 'L0 retirement refused: no epic_ref_retirement_receipts receipt recorded; run checklist.epic_ref_retire_l0() first';
        END IF;
        IF receipt.evidence IS NULL OR jsonb_typeof(receipt.evidence) <> 'object' THEN
            RAISE EXCEPTION USING ERRCODE = '55000',
                MESSAGE = 'L0 retirement refused: malformed epic_ref_retirement_receipts evidence';
        END IF;
        IF receipt.evidence ? 'soak' THEN
            IF jsonb_typeof(receipt.evidence->'soak') <> 'string' THEN
                RAISE EXCEPTION USING ERRCODE = '55000',
                    MESSAGE = 'L0 retirement refused: malformed soak in retirement receipt';
            END IF;
            BEGIN
                soak_iv := (receipt.evidence->>'soak')::interval;
            EXCEPTION WHEN invalid_text_representation OR datetime_field_overflow OR data_exception THEN
                RAISE EXCEPTION USING ERRCODE = '55000',
                    MESSAGE = 'L0 retirement refused: malformed soak in retirement receipt';
            END;
        END IF;
        PERFORM checklist.epic_ref_l0_retirement_check(soak_iv);
    END IF;
END
$retire_gate$;

-- Metadata-only instant column (no index rebuild inside the deploy fence): SHA-256 of sorted
-- hex value-only tokens ('\x' when value-less; NULL on pre-070258 rows or after add_values).
ALTER TABLE epic_ref_sources ADD COLUMN val_digest bytea;

-- Extend rollout state for L0 retirement, optional online L0 rollback rebuild, and orphan GC.
-- Fresh databases keep epic_ref_layout empty (move_verify empty_relations).
ALTER TABLE epic_ref_layout
    ALTER COLUMN readers SET DEFAULT 'l3',
    ALTER COLUMN readers_since SET DEFAULT now(),
    ADD COLUMN l0_writes boolean NOT NULL DEFAULT false,
    ADD COLUMN l0_retired_at timestamptz,
    ADD COLUMN l0_rebuild_started_at timestamptz,
    ADD COLUMN l0_rebuild_completed_at timestamptz,
    ADD COLUMN l0_rebuild_after_id bigint NOT NULL DEFAULT 0 CHECK (l0_rebuild_after_id >= 0),
    ADD COLUMN l0_rebuild_stop boolean NOT NULL DEFAULT false,
    ADD COLUMN l0_validated_run bigint REFERENCES epic_ref_validation_runs,
    ADD COLUMN gc_target_after_id bigint NOT NULL DEFAULT 0 CHECK (gc_target_after_id >= 0),
    ADD COLUMN gc_stop boolean NOT NULL DEFAULT false;

ALTER TABLE epic_ref_validation_runs ADD COLUMN l0_rebuild_completed_at timestamptz;

UPDATE epic_ref_layout
SET l0_writes = false, l0_retired_at = now(), l0_rebuild_started_at = NULL,
    l0_rebuild_completed_at = NULL, l0_rebuild_after_id = 0, l0_rebuild_stop = false,
    l0_validated_run = NULL
WHERE singleton;

CREATE OR REPLACE FUNCTION epic_ref_l3_enabled() RETURNS boolean
LANGUAGE sql STABLE SET search_path = checklist, pg_catalog AS $$
    SELECT CASE
        WHEN to_regclass('checklist.epic_incoming_refs') IS NULL THEN true
        ELSE coalesce((SELECT l.l3_writes FROM epic_ref_layout l WHERE l.singleton), true)
    END
$$;

CREATE OR REPLACE FUNCTION epic_ref_reads_l3() RETURNS boolean
LANGUAGE sql STABLE SET search_path = checklist, pg_catalog AS $$
    SELECT CASE
        WHEN to_regclass('checklist.epic_incoming_refs') IS NULL THEN true
        ELSE coalesce((SELECT l.readers = 'l3' AND l.l3_writes FROM epic_ref_layout l WHERE l.singleton), true)
    END
$$;

-- L3 helper updates (epic_ref_target_ids, epic_ref_shape_id, epic_ref_l3_apply,
-- epic_ref_l3_update) follow in 070261 to keep every migration file compact and modular.

-- Steady-state L3-only value edge insertion (importer proofs / tests). Clears val_digest on an
-- existing source so a later reindex never treats the extra edges as unchanged. An online L0
-- rollback rebuild (070260) replaces this with the layout-aware dual-write version.
CREATE OR REPLACE FUNCTION epic_ref_l3_add_values(kind text, source text, project text, targets text[])
RETURNS void LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    distinct_targets text[];
    src record;
    ids bigint[];
BEGIN
    IF cardinality(targets) = 0 THEN
        RETURN;
    END IF;
    distinct_targets := ARRAY(SELECT DISTINCT t COLLATE "C" FROM unnest(targets) t ORDER BY 1);
    ids := epic_ref_target_ids(distinct_targets);
    SELECT * INTO src FROM epic_ref_source(kind, source, project);
    IF src.id IS NULL THEN
        src.id := epic_ref_source_insert(kind, source, project, NULL);
    ELSE
        UPDATE epic_ref_sources s SET val_digest = NULL WHERE s.id = src.id AND s.val_digest IS NOT NULL;
    END IF;
    INSERT INTO epic_ref_edges (source, target)
    SELECT src.id, i FROM unnest(ids) i
    WHERE src.shape IS NULL
       OR NOT EXISTS (SELECT FROM epic_ref_shape_keys k WHERE k.shape = src.shape AND k.target = i)
    ON CONFLICT DO NOTHING;
END
$$;

-- Steady-state L3-only reference indexing. Inlines the non-detached JSON walk, shape lookup,
-- val_digest fast path, and edge diff so cold backends avoid compiling five separate PL/pgSQL
-- functions, never touch epic_ref_layout, and skip unproven/detached-payload paths unless needed.
-- An online L0 rollback rebuild (070260) replaces this with the layout-aware dual-write version.
CREATE OR REPLACE FUNCTION index_epic_reference_source(kind text, source entity_id, project entity_id, envelope jsonb)
RETURNS void LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    proof record;
    keys text[];
    val_only text[];
    sdigest sha256_digest;
    vdigest bytea;
    sid bigint;
    cur_shape bigint;
    cur_digest bytea;
    form bigint;
    want bigint[];
    have bigint[];
BEGIN
    IF envelope IS NULL THEN
        IF EXISTS (SELECT 1 FROM epic_unproven_sources) THEN
            PERFORM epic_ref_unproven_set(kind, source, project, NULL);
        END IF;
        IF project IS NULL THEN
            DELETE FROM epic_ref_sources s WHERE s.source_project_id IS NULL AND s.source_kind = kind AND s.source_id = source RETURNING s.id INTO sid;
        ELSE
            DELETE FROM epic_ref_sources s WHERE s.source_project_id = project AND s.source_kind = kind AND s.source_id = source RETURNING s.id INTO sid;
        END IF;
        IF sid IS NOT NULL THEN DELETE FROM epic_ref_edges e WHERE e.source = sid; END IF;
        RETURN;
    END IF;
    IF envelope->>'payload_id' IS NOT NULL OR envelope->>'form_payload_id' IS NOT NULL
       OR octet_length(envelope::text) > 2000000 THEN
        SELECT * INTO proof FROM epic_reference_tokens(envelope);
        IF proof.reason IS NOT NULL THEN
            IF EXISTS (SELECT 1 FROM retired_epic_targets) THEN
                RAISE EXCEPTION USING ERRCODE='23503', MESSAGE='cannot prove references against retired Epic targets';
            END IF;
            PERFORM epic_ref_unproven_set(kind, source, project, proof.reason);
            PERFORM epic_ref_l3_apply(kind, source, project, ARRAY[]::text[], ARRAY[]::text[]);
            RETURN;
        END IF;
        IF EXISTS (SELECT 1 FROM retired_epic_targets) AND EXISTS (
            SELECT 1 FROM retired_epic_targets WHERE target = ANY(proof.keys) OR target = ANY(proof.vals)) THEN
            RAISE EXCEPTION USING ERRCODE='23503', MESSAGE='reference to a retired Epic or event';
        END IF;
        IF EXISTS (SELECT 1 FROM epic_unproven_sources) THEN PERFORM epic_ref_unproven_set(kind, source, project, NULL); END IF;
        PERFORM epic_ref_l3_apply(kind, source, project, proof.keys, proof.vals);
        RETURN;
    END IF;
    WITH RECURSIVE walk(v, k) AS (
        SELECT jsonb_build_array(envelope), NULL::text
        UNION ALL
        SELECT c.v, c.k FROM walk CROSS JOIN LATERAL (
            SELECT i.value AS v, i.key AS k FROM jsonb_each(CASE jsonb_typeof(walk.v) WHEN 'object' THEN walk.v ELSE '{}'::jsonb END) i
            UNION ALL
            SELECT i.value, NULL::text FROM jsonb_array_elements(CASE jsonb_typeof(walk.v) WHEN 'array' THEN walk.v ELSE '[]'::jsonb END) i
        ) c
    ), tok AS (
        SELECT token, bool_or(is_key) AS is_key FROM (
            SELECT k COLLATE "C" AS token, true AS is_key FROM walk WHERE k IS NOT NULL
            UNION ALL
            SELECT (v #>> '{}') COLLATE "C", false FROM walk WHERE jsonb_typeof(v) = 'string'
        ) raw WHERE octet_length(token) BETWEEN 1 AND 512 GROUP BY token
    )
    SELECT coalesce(array_agg(token ORDER BY token) FILTER (WHERE is_key), ARRAY[]::text[]),
           sha256(convert_to(array_to_string(array_agg(encode(convert_to(token, 'UTF8'), 'hex') ORDER BY token) FILTER (WHERE is_key), ','), 'UTF8')),
           coalesce(array_agg(token ORDER BY token) FILTER (WHERE NOT is_key), ARRAY[]::text[]),
           coalesce(sha256(convert_to(array_to_string(array_agg(encode(convert_to(token, 'UTF8'), 'hex') ORDER BY token) FILTER (WHERE NOT is_key), ','), 'UTF8')), '\x'::bytea)
    INTO keys, sdigest, val_only, vdigest FROM tok;
    IF EXISTS (SELECT 1 FROM retired_epic_targets) AND EXISTS (
        SELECT 1 FROM retired_epic_targets WHERE target = ANY(keys) OR target = ANY(val_only)) THEN
        RAISE EXCEPTION USING ERRCODE='23503', MESSAGE='reference to a retired Epic or event';
    END IF;
    IF EXISTS (SELECT 1 FROM epic_unproven_sources) THEN PERFORM epic_ref_unproven_set(kind, source, project, NULL); END IF;
    IF project IS NULL THEN
        SELECT s.id, s.shape, s.val_digest INTO sid, cur_shape, cur_digest FROM epic_ref_sources s
        WHERE s.source_project_id IS NULL AND s.source_kind = kind AND s.source_id = source;
    ELSE
        SELECT s.id, s.shape, s.val_digest INTO sid, cur_shape, cur_digest FROM epic_ref_sources s
        WHERE s.source_project_id = project AND s.source_kind = kind AND s.source_id = source;
    END IF;
    IF cardinality(keys) = 0 AND cardinality(val_only) = 0 THEN
        IF sid IS NOT NULL THEN
            DELETE FROM epic_ref_edges e WHERE e.source = sid;
            DELETE FROM epic_ref_sources s WHERE s.id = sid;
        END IF;
        RETURN;
    END IF;
    IF cardinality(keys) > 0 THEN
        SELECT s.id INTO form FROM epic_ref_shapes s WHERE s.digest = sdigest AND s.key_strings = keys;
        IF form IS NULL THEN
            INSERT INTO epic_ref_shapes (digest, key_strings) VALUES (sdigest, keys)
            ON CONFLICT (digest) DO NOTHING RETURNING id INTO form;
            IF form IS NOT NULL THEN
                INSERT INTO epic_ref_shape_keys (shape, target) SELECT form, unnest(epic_ref_target_ids(keys));
            ELSE
                SELECT s.id INTO form FROM epic_ref_shapes s WHERE s.digest = sdigest AND s.key_strings = keys;
                IF form IS NULL THEN
                    RAISE EXCEPTION USING ERRCODE = '40001', MESSAGE = 'reference shapes changed concurrently';
                END IF;
            END IF;
        END IF;
    END IF;
    IF sid IS NOT NULL AND cur_digest IS NOT NULL AND cur_shape IS NOT DISTINCT FROM form AND cur_digest = vdigest THEN
        RETURN;
    END IF;
    want := epic_ref_target_ids(val_only);
    IF sid IS NULL THEN
        INSERT INTO epic_ref_sources (source_kind, source_id, source_project_id, shape, val_digest)
        VALUES (kind, source, project, form, vdigest) ON CONFLICT DO NOTHING RETURNING id INTO sid;
        IF sid IS NULL THEN RAISE EXCEPTION USING ERRCODE = '40001', MESSAGE = 'reference source changed concurrently'; END IF;
        have := ARRAY[]::bigint[];
    ELSE
        IF cur_shape IS DISTINCT FROM form OR cur_digest IS DISTINCT FROM vdigest THEN
            UPDATE epic_ref_sources s SET shape = form, val_digest = vdigest WHERE s.id = sid;
        END IF;
        SELECT coalesce(array_agg(e.target), ARRAY[]::bigint[]) INTO have FROM epic_ref_edges e WHERE e.source = sid;
        IF cardinality(have) > 0 THEN DELETE FROM epic_ref_edges e WHERE e.source = sid AND NOT (e.target = ANY(want)); END IF;
    END IF;
    IF cardinality(want) > 0 THEN
        INSERT INTO epic_ref_edges (source, target) SELECT sid, w FROM unnest(want) w WHERE NOT (w = ANY(have));
    END IF;
END
$$;

-- Steady-state L3-only set-based event reference removal (CL-776). An online L0 rollback
-- rebuild (070260) replaces this with the dual-write version.
CREATE OR REPLACE FUNCTION epic_ref_forget_events(project entity_id, sources text[], l3 boolean)
RETURNS void LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
BEGIN
    IF project IS NULL THEN
        IF EXISTS (SELECT 1 FROM epic_unproven_sources) THEN
            DELETE FROM epic_unproven_sources
            WHERE source_project_id IS NULL AND source_kind = 'event' AND source_id = ANY(sources);
        END IF;
        IF l3 THEN
            WITH dropped AS (
                DELETE FROM epic_ref_sources s
                WHERE s.source_project_id IS NULL AND s.source_kind = 'event' AND s.source_id = ANY(sources)
                RETURNING s.id)
            DELETE FROM epic_ref_edges e WHERE e.source = ANY(ARRAY(SELECT d.id FROM dropped d));
        END IF;
        RETURN;
    END IF;
    IF EXISTS (SELECT 1 FROM epic_unproven_sources) THEN
        DELETE FROM epic_unproven_sources
        WHERE source_project_id = project AND source_kind = 'event' AND source_id = ANY(sources);
    END IF;
    IF l3 THEN
        WITH dropped AS (
            DELETE FROM epic_ref_sources s
            WHERE s.source_project_id = project AND s.source_kind = 'event' AND s.source_id = ANY(sources)
            RETURNING s.id)
        DELETE FROM epic_ref_edges e WHERE e.source = ANY(ARRAY(SELECT d.id FROM dropped d));
    END IF;
END
$$;

-- Pure inlined L3-only relation functions (no epic_incoming_refs arm; works when epic_ref_layout
-- is empty on fresh stores). Both source lookups fence via OFFSET 0 so callers with project/kind
-- filters always probe epic_ref_sources_pkey / epic_ref_sources_shape_idx instead of scanning all
-- sources in a project. An online L0 rollback installs dual-arm versions in 070260.
CREATE OR REPLACE FUNCTION epic_refs_to(wanted text)
RETURNS TABLE (source_project_id text, source_kind text, source_id text, target text)
LANGUAGE sql STABLE AS $$
    SELECT s.source_project_id, s.source_kind, s.source_id, t.target::text
    FROM (SELECT d.id, d.target FROM checklist.epic_ref_targets d
          WHERE d.target = wanted OFFSET 0) t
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
$$;

CREATE OR REPLACE FUNCTION epic_refs_from(kind text, source text, project text) RETURNS TABLE (target text)
LANGUAGE sql STABLE AS $$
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
$$;

-- Avoid calling non-inlined SQL helpers (epic_reference_masked, epic_reference_document,
-- epic_reference_source_id, epic_reference_token_shape) on rows that do not need masking,
-- composite keys, or epic_deleted scrubbing; every branch matches 070220 identically.
CREATE OR REPLACE FUNCTION maintain_epic_reference_row() RETURNS trigger
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    kind text := CASE WHEN TG_TABLE_NAME = 'events' OR TG_ARGV[0] = 'event' THEN 'event' ELSE 'record' END;
    masked text[] := CASE WHEN TG_NARGS > 1 THEN TG_ARGV[1:TG_NARGS-1] ELSE NULL END;
    before_row jsonb;
    after_row jsonb;
    before_source entity_id;
    after_source entity_id;
    before_project entity_id;
    after_project entity_id;
    doc jsonb;
BEGIN
    IF TG_OP <> 'INSERT' THEN
        before_row := to_jsonb(OLD);
        IF masked IS NOT NULL THEN before_row := epic_reference_masked(before_row, masked); END IF;
        before_source := CASE
            WHEN TG_TABLE_NAME = 'epics' OR kind = 'event' THEN before_row->>'id'
            WHEN TG_TABLE_NAME IN ('batch_members', 'ticket_tags', 'object_references', 'conversation_participants')
                THEN epic_reference_source_id(TG_TABLE_NAME, kind, before_row)
            ELSE 'source:' || encode(sha256(convert_to(jsonb_build_array(TG_TABLE_NAME, before_row->'id')::text, 'UTF8')), 'hex')
        END;
        before_project := before_row->>CASE WHEN TG_TABLE_NAME = 'projects' THEN 'id' ELSE 'project_id' END;
    END IF;
    IF TG_OP = 'DELETE' THEN
        PERFORM index_epic_reference_source(kind, before_source, before_project, NULL);
        RETURN NULL;
    END IF;
    after_row := to_jsonb(NEW);
    IF masked IS NOT NULL THEN after_row := epic_reference_masked(after_row, masked); END IF;
    after_source := CASE
        WHEN TG_TABLE_NAME = 'epics' OR kind = 'event' THEN after_row->>'id'
        WHEN TG_TABLE_NAME IN ('batch_members', 'ticket_tags', 'object_references', 'conversation_participants')
            THEN epic_reference_source_id(TG_TABLE_NAME, kind, after_row)
        ELSE 'source:' || encode(sha256(convert_to(jsonb_build_array(TG_TABLE_NAME, after_row->'id')::text, 'UTF8')), 'hex')
    END;
    after_project := after_row->>CASE WHEN TG_TABLE_NAME = 'projects' THEN 'id' ELSE 'project_id' END;
    IF TG_OP = 'UPDATE' THEN
        IF before_source IS DISTINCT FROM after_source OR before_project IS DISTINCT FROM after_project THEN
            PERFORM index_epic_reference_source(kind, before_source, before_project, NULL);
        ELSIF kind = 'record'
            AND after_row->>'payload_id' IS NULL AND after_row->>'form_payload_id' IS NULL
            AND octet_length(before_row::text) <= 2000000 AND octet_length(after_row::text) <= 2000000
            AND NOT EXISTS (
                SELECT 1 FROM jsonb_each(before_row) b FULL OUTER JOIN jsonb_each(after_row) a ON a.key = b.key
                WHERE (CASE WHEN jsonb_typeof(b.value) IN ('number','boolean') THEN 'null'::jsonb ELSE b.value END)
                      IS DISTINCT FROM
                      (CASE WHEN jsonb_typeof(a.value) IN ('number','boolean') THEN 'null'::jsonb ELSE a.value END)
            ) THEN
            RETURN NULL;
        END IF;
    END IF;
    doc := CASE WHEN kind = 'event' AND after_row->>'kind' = 'epic_deleted'
                THEN epic_reference_document(kind, after_row) ELSE after_row END;
    PERFORM index_epic_reference_source(kind, after_source, after_project, doc);
    RETURN NULL;
END
$$;

-- Instant drop of L0 table and both indexes (epic_incoming_refs_..._key and epic_incoming_target_idx).
DROP TABLE checklist.epic_incoming_refs;
