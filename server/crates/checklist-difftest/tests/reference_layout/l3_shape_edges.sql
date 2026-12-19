-- CL-712 layout L3: L1 plus shared structural keys. A source names its key set
-- (shapes.sql); only its string values that are not also its keys get edge
-- rows. Requires dictionary.sql and shapes.sql for schema l3_shape_edges.
CREATE TABLE l3_shape_edges.sources (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    source_kind text COLLATE "C" NOT NULL CHECK (source_kind IN ('record','event')),
    source_id checklist.entity_id NOT NULL,
    source_project_id checklist.entity_id REFERENCES checklist.projects,
    shape bigint,
    UNIQUE NULLS NOT DISTINCT (source_project_id, source_kind, source_id)
);
CREATE INDEX l3_shape_edges_shape_idx ON l3_shape_edges.sources (shape);
CREATE TABLE l3_shape_edges.edges (
    source bigint NOT NULL,
    target bigint NOT NULL,
    PRIMARY KEY (source, target)
);
CREATE INDEX l3_shape_edges_target_idx ON l3_shape_edges.edges (target, source);

CREATE FUNCTION l3_shape_edges.source_key(kind text, source text, project text) RETURNS bigint
LANGUAGE sql STABLE AS $$
    SELECT s.id FROM l3_shape_edges.sources s
    WHERE s.source_project_id = project AND s.source_kind = kind AND s.source_id = source
    UNION ALL
    SELECT s.id FROM l3_shape_edges.sources s
    WHERE project IS NULL AND s.source_project_id IS NULL AND s.source_kind = kind AND s.source_id = source
$$;

CREATE FUNCTION l3_shape_edges.apply(kind text, source text, project text, keys text[], vals text[])
RETURNS void LANGUAGE plpgsql SET search_path = l3_shape_edges, checklist, pg_catalog AS $$
DECLARE
    sid bigint := source_key(kind, source, project);
    form bigint := shape_id(target_ids(ARRAY(SELECT DISTINCT unnest(keys))));
    want bigint[] := target_ids(ARRAY(SELECT unnest(vals) EXCEPT SELECT unnest(keys)));
    have bigint[];
BEGIN
    IF sid IS NULL THEN
        IF form IS NOT NULL OR cardinality(want) > 0 THEN
            INSERT INTO sources (source_kind, source_id, source_project_id, shape)
            VALUES (kind, source, project, form) RETURNING id INTO sid;
            INSERT INTO edges (source, target) SELECT sid, unnest(want);
        END IF;
        RETURN;
    END IF;
    IF form IS NULL AND cardinality(want) = 0 THEN
        DELETE FROM edges e WHERE e.source = sid;
        DELETE FROM sources s WHERE s.id = sid;
        RETURN;
    END IF;
    UPDATE sources s SET shape = form WHERE s.id = sid AND s.shape IS DISTINCT FROM form;
    SELECT coalesce(array_agg(e.target ORDER BY e.target), '{}') INTO have
    FROM edges e WHERE e.source = sid;
    IF have <> want THEN
        DELETE FROM edges e WHERE e.source = sid
          AND e.target IN (SELECT unnest(have) EXCEPT SELECT unnest(want));
        INSERT INTO edges (source, target)
        SELECT sid, t FROM (SELECT unnest(want) EXCEPT SELECT unnest(have)) added(t);
    END IF;
END
$$;

-- Values come from edge rows, keys from the shapes that hold them. A value
-- that is also a key of the same source is stored only in its shape, so the
-- two branches never return the same edge.
CREATE FUNCTION l3_shape_edges.refs_to(wanted text[])
RETURNS TABLE (source_project_id text, source_kind text, source_id text, target text)
LANGUAGE sql STABLE AS $$
    SELECT s.source_project_id::text, s.source_kind, s.source_id::text, t.target::text
    FROM l3_shape_edges.targets t
    JOIN l3_shape_edges.edges e ON e.target = t.id
    JOIN l3_shape_edges.sources s ON s.id = e.source
    WHERE t.target = ANY(wanted)
    UNION ALL
    SELECT s.source_project_id::text, s.source_kind, s.source_id::text, t.target::text
    FROM l3_shape_edges.targets t
    JOIN l3_shape_edges.shape_keys k ON k.target = t.id
    JOIN l3_shape_edges.sources s ON s.shape = k.shape
    WHERE t.target = ANY(wanted)
$$;

CREATE FUNCTION l3_shape_edges.refs_from(p_kind text, p_source text, p_project text) RETURNS SETOF text
LANGUAGE sql STABLE AS $$
    WITH s AS (SELECT l3_shape_edges.source_key(p_kind, p_source, p_project) AS id)
    SELECT t.target::text
    FROM s JOIN l3_shape_edges.edges e ON e.source = s.id
    JOIN l3_shape_edges.targets t ON t.id = e.target
    UNION ALL
    SELECT t.target::text
    FROM s JOIN l3_shape_edges.sources src ON src.id = s.id
    JOIN l3_shape_edges.shapes h ON h.id = src.shape
    CROSS JOIN LATERAL unnest(h.keys) u(id)
    JOIN l3_shape_edges.targets t ON t.id = u.id
$$;

CREATE VIEW l3_shape_edges.all_edges AS
SELECT s.source_project_id::text, s.source_kind, s.source_id::text, t.target::text
FROM l3_shape_edges.edges e
JOIN l3_shape_edges.sources s ON s.id = e.source
JOIN l3_shape_edges.targets t ON t.id = e.target
UNION ALL
SELECT s.source_project_id::text, s.source_kind, s.source_id::text, t.target::text
FROM l3_shape_edges.sources s
JOIN l3_shape_edges.shape_keys k ON k.shape = s.shape
JOIN l3_shape_edges.targets t ON t.id = k.target;
