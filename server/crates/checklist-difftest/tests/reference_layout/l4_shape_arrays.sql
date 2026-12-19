-- CL-712 layout L4: L2 plus shared structural keys. One row per source holds
-- its key-set shape and the sorted IDs of its other string values (GIN).
-- Requires dictionary.sql and shapes.sql for schema l4_shape_arrays.
CREATE TABLE l4_shape_arrays.sources (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    source_kind text COLLATE "C" NOT NULL CHECK (source_kind IN ('record','event')),
    source_id checklist.entity_id NOT NULL,
    source_project_id checklist.entity_id REFERENCES checklist.projects,
    shape bigint,
    targets bigint[] NOT NULL,
    UNIQUE NULLS NOT DISTINCT (source_project_id, source_kind, source_id)
);
CREATE INDEX l4_shape_arrays_shape_idx ON l4_shape_arrays.sources (shape);
CREATE INDEX l4_shape_arrays_targets_idx ON l4_shape_arrays.sources USING gin (targets);

CREATE FUNCTION l4_shape_arrays.source_key(kind text, source text, project text) RETURNS bigint
LANGUAGE sql STABLE AS $$
    SELECT s.id FROM l4_shape_arrays.sources s
    WHERE s.source_project_id = project AND s.source_kind = kind AND s.source_id = source
    UNION ALL
    SELECT s.id FROM l4_shape_arrays.sources s
    WHERE project IS NULL AND s.source_project_id IS NULL AND s.source_kind = kind AND s.source_id = source
$$;

CREATE FUNCTION l4_shape_arrays.apply(kind text, source text, project text, keys text[], vals text[])
RETURNS void LANGUAGE plpgsql SET search_path = l4_shape_arrays, checklist, pg_catalog AS $$
DECLARE
    sid bigint := source_key(kind, source, project);
    form bigint := shape_id(target_ids(ARRAY(SELECT DISTINCT unnest(keys))));
    want bigint[] := target_ids(ARRAY(SELECT unnest(vals) EXCEPT SELECT unnest(keys)));
BEGIN
    IF sid IS NULL THEN
        IF form IS NOT NULL OR cardinality(want) > 0 THEN
            INSERT INTO sources (source_kind, source_id, source_project_id, shape, targets)
            VALUES (kind, source, project, form, want);
        END IF;
    ELSIF form IS NULL AND cardinality(want) = 0 THEN
        DELETE FROM sources s WHERE s.id = sid;
    ELSE
        UPDATE sources s SET shape = form, targets = want
        WHERE s.id = sid AND (s.shape IS DISTINCT FROM form OR s.targets IS DISTINCT FROM want);
    END IF;
END
$$;

CREATE FUNCTION l4_shape_arrays.refs_to(wanted text[])
RETURNS TABLE (source_project_id text, source_kind text, source_id text, target text)
LANGUAGE sql STABLE AS $$
    SELECT s.source_project_id::text, s.source_kind, s.source_id::text, t.target::text
    FROM l4_shape_arrays.targets t
    JOIN l4_shape_arrays.sources s ON s.targets @> ARRAY[t.id]
    WHERE t.target = ANY(wanted)
    UNION ALL
    SELECT s.source_project_id::text, s.source_kind, s.source_id::text, t.target::text
    FROM l4_shape_arrays.targets t
    JOIN l4_shape_arrays.shape_keys k ON k.target = t.id
    JOIN l4_shape_arrays.sources s ON s.shape = k.shape
    WHERE t.target = ANY(wanted)
$$;

CREATE FUNCTION l4_shape_arrays.refs_from(p_kind text, p_source text, p_project text) RETURNS SETOF text
LANGUAGE sql STABLE AS $$
    SELECT t.target::text
    FROM l4_shape_arrays.sources s
    LEFT JOIN l4_shape_arrays.shapes h ON h.id = s.shape
    CROSS JOIN LATERAL unnest(s.targets || coalesce(h.keys, '{}')) u(id)
    JOIN l4_shape_arrays.targets t ON t.id = u.id
    WHERE s.id = l4_shape_arrays.source_key(p_kind, p_source, p_project)
$$;

CREATE VIEW l4_shape_arrays.all_edges AS
SELECT s.source_project_id::text, s.source_kind, s.source_id::text, t.target::text
FROM l4_shape_arrays.sources s
LEFT JOIN l4_shape_arrays.shapes h ON h.id = s.shape
CROSS JOIN LATERAL unnest(s.targets || coalesce(h.keys, '{}')) u(id)
JOIN l4_shape_arrays.targets t ON t.id = u.id;
