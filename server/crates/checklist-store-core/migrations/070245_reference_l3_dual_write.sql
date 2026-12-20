-- CL-769 phase A: dual write (docs/server/reference-index-layout-study.md section 6, step 2).
-- index_epic_reference_source walks the envelope once, splits keys from values, keeps
-- epic_incoming_refs exactly as 070218 did (it stays authoritative for every reader), and
-- writes the same edge set into L3 in the same call, under the same shared
-- epic_reference_fence that the statement trigger epic_ref_lock already holds.
-- maintain_epic_reference_row (070220) is unchanged, including its skipped rebuilds.
-- The L0 statements are 070218's, moved into three helpers; each helper keeps the separate
-- NULL-scope statement so every path seeks the leading prefix of the NULLS NOT DISTINCT
-- unique indexes.
SET LOCAL search_path TO checklist, pg_catalog;

-- A source's indexed L0 targets, or NULL when it has none.
CREATE FUNCTION epic_ref_l0_existing(kind text, source entity_id, project entity_id) RETURNS text[]
LANGUAGE plpgsql STABLE SET search_path = checklist, pg_catalog AS $$
DECLARE
    existing text[];
BEGIN
    IF project IS NULL THEN
        SELECT array_agg(e.target::text) INTO existing FROM epic_incoming_refs e
        WHERE e.source_project_id IS NULL AND e.source_kind = kind AND e.source_id = source;
    ELSE
        SELECT array_agg(e.target::text) INTO existing FROM epic_incoming_refs e
        WHERE e.source_project_id = project AND e.source_kind = kind AND e.source_id = source;
    END IF;
    RETURN existing;
END
$$;

-- Delete a source's L0 rows: the named targets, or every one when targets is NULL.
CREATE FUNCTION epic_ref_l0_delete(kind text, source entity_id, project entity_id, targets text[])
RETURNS void LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
BEGIN
    IF project IS NULL AND targets IS NULL THEN
        DELETE FROM epic_incoming_refs
        WHERE source_project_id IS NULL AND source_kind = kind AND source_id = source;
    ELSIF targets IS NULL THEN
        DELETE FROM epic_incoming_refs
        WHERE source_project_id = project AND source_kind = kind AND source_id = source;
    ELSIF project IS NULL THEN
        DELETE FROM epic_incoming_refs
        WHERE source_project_id IS NULL AND source_kind = kind AND source_id = source
          AND target = ANY(targets);
    ELSE
        DELETE FROM epic_incoming_refs
        WHERE source_project_id = project AND source_kind = kind AND source_id = source
          AND target = ANY(targets);
    END IF;
END
$$;

-- Record why a source is unproven, or clear it (reason NULL). Writes only on a change.
CREATE FUNCTION epic_ref_unproven_set(kind text, source entity_id, project entity_id, reason text)
RETURNS void LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    existing_reason text;
BEGIN
    IF project IS NULL THEN
        SELECT u.reason INTO existing_reason FROM epic_unproven_sources u
        WHERE u.source_project_id IS NULL AND u.source_kind = kind AND u.source_id = source;
    ELSE
        SELECT u.reason INTO existing_reason FROM epic_unproven_sources u
        WHERE u.source_project_id = project AND u.source_kind = kind AND u.source_id = source;
    END IF;
    IF existing_reason IS NOT DISTINCT FROM reason THEN
        RETURN;
    END IF;
    IF existing_reason IS NOT NULL AND project IS NULL THEN
        DELETE FROM epic_unproven_sources
        WHERE source_project_id IS NULL AND source_kind = kind AND source_id = source;
    ELSIF existing_reason IS NOT NULL THEN
        DELETE FROM epic_unproven_sources
        WHERE source_project_id = project AND source_kind = kind AND source_id = source;
    END IF;
    IF reason IS NOT NULL THEN
        INSERT INTO epic_unproven_sources (source_kind, source_id, source_project_id, reason)
        VALUES (kind, source, project, reason);
    END IF;
END
$$;

CREATE OR REPLACE FUNCTION index_epic_reference_source(kind text, source entity_id, project entity_id, envelope jsonb)
RETURNS void LANGUAGE plpgsql
SET search_path = checklist, pg_catalog AS $$
DECLARE
    l3 boolean := epic_ref_l3_enabled();
    proof record;
    tokens text[];
    existing_tokens text[];
    removed_tokens text[];
    added_tokens text[];
BEGIN
    IF envelope IS NULL THEN
        PERFORM epic_ref_l0_delete(kind, source, project, NULL);
        PERFORM epic_ref_unproven_set(kind, source, project, NULL);
        IF l3 THEN
            PERFORM epic_ref_l3_apply(kind, source, project, ARRAY[]::text[], ARRAY[]::text[]);
        END IF;
        RETURN;
    END IF;

    SELECT * INTO proof FROM epic_reference_tokens(envelope);

    IF proof.reason IS NOT NULL THEN
        IF EXISTS (SELECT 1 FROM retired_epic_targets) THEN
            RAISE EXCEPTION USING ERRCODE='23503', MESSAGE='cannot prove references against retired Epic targets';
        END IF;
        IF epic_ref_l0_existing(kind, source, project) IS NOT NULL THEN
            PERFORM epic_ref_l0_delete(kind, source, project, NULL);
        END IF;
        PERFORM epic_ref_unproven_set(kind, source, project, proof.reason);
        IF l3 THEN
            PERFORM epic_ref_l3_apply(kind, source, project, ARRAY[]::text[], ARRAY[]::text[]);
        END IF;
        RETURN;
    END IF;

    tokens := ARRAY(SELECT k COLLATE "C" FROM unnest(proof.keys) k
                    UNION SELECT v COLLATE "C" FROM unnest(proof.vals) v);
    IF EXISTS (SELECT 1 FROM retired_epic_targets WHERE target = ANY(tokens)) THEN
        RAISE EXCEPTION USING ERRCODE='23503', MESSAGE='reference to a retired Epic or event';
    END IF;
    PERFORM epic_ref_unproven_set(kind, source, project, NULL);
    existing_tokens := epic_ref_l0_existing(kind, source, project);

    IF existing_tokens IS NULL THEN
        IF l3 THEN
            PERFORM epic_ref_l3_apply(kind, source, project, proof.keys, proof.vals);
        END IF;
        IF cardinality(tokens) > 0 THEN
            INSERT INTO epic_incoming_refs (source_kind, source_id, source_project_id, target)
            SELECT kind, source, project, unnest(tokens);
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
    IF l3 THEN
        PERFORM epic_ref_l3_update(kind, source, project, proof.keys, proof.vals, removed_tokens, added_tokens);
    END IF;
    IF removed_tokens IS NOT NULL THEN
        PERFORM epic_ref_l0_delete(kind, source, project, removed_tokens);
    END IF;
    IF added_tokens IS NOT NULL THEN
        INSERT INTO epic_incoming_refs (source_kind, source_id, source_project_id, target)
        SELECT kind, source, project, unnest(added_tokens);
    END IF;
END
$$;
