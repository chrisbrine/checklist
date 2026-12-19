-- CL-712 layout L1: compact source IDs + deduplicated targets, one B-tree edge
-- row per (source, target), indexed in both directions. Requires dictionary.sql
-- for schema l1_edges.
CREATE TABLE l1_edges.sources (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    source_kind text COLLATE "C" NOT NULL CHECK (source_kind IN ('record','event')),
    source_id checklist.entity_id NOT NULL,
    source_project_id checklist.entity_id REFERENCES checklist.projects,
    UNIQUE NULLS NOT DISTINCT (source_project_id, source_kind, source_id)
);
CREATE TABLE l1_edges.edges (
    source bigint NOT NULL,
    target bigint NOT NULL,
    PRIMARY KEY (source, target)
);
CREATE INDEX l1_edges_target_idx ON l1_edges.edges (target, source);

CREATE FUNCTION l1_edges.source_key(kind text, source text, project text) RETURNS bigint
LANGUAGE sql STABLE AS $$
    SELECT s.id FROM l1_edges.sources s
    WHERE s.source_project_id = project AND s.source_kind = kind AND s.source_id = source
    UNION ALL
    SELECT s.id FROM l1_edges.sources s
    WHERE project IS NULL AND s.source_project_id IS NULL AND s.source_kind = kind AND s.source_id = source
$$;

-- Make the source's complete edge set keys union vals; empty removes the source.
CREATE FUNCTION l1_edges.apply(kind text, source text, project text, keys text[], vals text[])
RETURNS void LANGUAGE plpgsql SET search_path = l1_edges, checklist, pg_catalog AS $$
DECLARE
    sid bigint := source_key(kind, source, project);
    want bigint[] := target_ids(ARRAY(SELECT unnest(keys) UNION SELECT unnest(vals)));
    have bigint[];
BEGIN
    IF sid IS NULL THEN
        IF cardinality(want) > 0 THEN
            INSERT INTO sources (source_kind, source_id, source_project_id)
            VALUES (kind, source, project) RETURNING id INTO sid;
            INSERT INTO edges (source, target) SELECT sid, unnest(want);
        END IF;
        RETURN;
    END IF;
    SELECT coalesce(array_agg(e.target ORDER BY e.target), '{}') INTO have
    FROM edges e WHERE e.source = sid;
    IF have = want THEN
        RETURN;
    END IF;
    DELETE FROM edges e WHERE e.source = sid
      AND e.target IN (SELECT unnest(have) EXCEPT SELECT unnest(want));
    INSERT INTO edges (source, target)
    SELECT sid, t FROM (SELECT unnest(want) EXCEPT SELECT unnest(have)) added(t);
    IF cardinality(want) = 0 THEN
        DELETE FROM sources s WHERE s.id = sid;
    END IF;
END
$$;

-- Target -> source direction (every proof consumer).
CREATE FUNCTION l1_edges.refs_to(wanted text[])
RETURNS TABLE (source_project_id text, source_kind text, source_id text, target text)
LANGUAGE sql STABLE AS $$
    SELECT s.source_project_id::text, s.source_kind, s.source_id::text, t.target::text
    FROM l1_edges.targets t
    JOIN l1_edges.edges e ON e.target = t.id
    JOIN l1_edges.sources s ON s.id = e.source
    WHERE t.target = ANY(wanted)
$$;

-- Source -> target direction (the trigger's diff read).
CREATE FUNCTION l1_edges.refs_from(p_kind text, p_source text, p_project text) RETURNS SETOF text
LANGUAGE sql STABLE AS $$
    SELECT t.target::text
    FROM l1_edges.edges e JOIN l1_edges.targets t ON t.id = e.target
    WHERE e.source = l1_edges.source_key(p_kind, p_source, p_project)
$$;

CREATE VIEW l1_edges.all_edges AS
SELECT s.source_project_id::text, s.source_kind, s.source_id::text, t.target::text
FROM l1_edges.edges e
JOIN l1_edges.sources s ON s.id = e.source
JOIN l1_edges.targets t ON t.id = e.target;
