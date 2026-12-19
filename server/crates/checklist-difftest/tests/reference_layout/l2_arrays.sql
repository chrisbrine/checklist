-- CL-712 layout L2: one row per source holding its sorted target IDs, with a
-- GIN index for the target -> source direction. Exact: the array holds
-- dictionary IDs, not hashes. Requires dictionary.sql for schema l2_arrays.
CREATE TABLE l2_arrays.sources (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    source_kind text COLLATE "C" NOT NULL CHECK (source_kind IN ('record','event')),
    source_id checklist.entity_id NOT NULL,
    source_project_id checklist.entity_id REFERENCES checklist.projects,
    targets bigint[] NOT NULL,
    UNIQUE NULLS NOT DISTINCT (source_project_id, source_kind, source_id)
);
CREATE INDEX l2_arrays_targets_idx ON l2_arrays.sources USING gin (targets);

CREATE FUNCTION l2_arrays.source_key(kind text, source text, project text) RETURNS bigint
LANGUAGE sql STABLE AS $$
    SELECT s.id FROM l2_arrays.sources s
    WHERE s.source_project_id = project AND s.source_kind = kind AND s.source_id = source
    UNION ALL
    SELECT s.id FROM l2_arrays.sources s
    WHERE project IS NULL AND s.source_project_id IS NULL AND s.source_kind = kind AND s.source_id = source
$$;

CREATE FUNCTION l2_arrays.apply(kind text, source text, project text, keys text[], vals text[])
RETURNS void LANGUAGE plpgsql SET search_path = l2_arrays, checklist, pg_catalog AS $$
DECLARE
    sid bigint := source_key(kind, source, project);
    want bigint[] := target_ids(ARRAY(SELECT unnest(keys) UNION SELECT unnest(vals)));
BEGIN
    IF sid IS NULL THEN
        IF cardinality(want) > 0 THEN
            INSERT INTO sources (source_kind, source_id, source_project_id, targets)
            VALUES (kind, source, project, want);
        END IF;
    ELSIF cardinality(want) = 0 THEN
        DELETE FROM sources s WHERE s.id = sid;
    ELSE
        UPDATE sources s SET targets = want WHERE s.id = sid AND s.targets IS DISTINCT FROM want;
    END IF;
END
$$;

CREATE FUNCTION l2_arrays.refs_to(wanted text[])
RETURNS TABLE (source_project_id text, source_kind text, source_id text, target text)
LANGUAGE sql STABLE AS $$
    SELECT s.source_project_id::text, s.source_kind, s.source_id::text, t.target::text
    FROM l2_arrays.targets t
    JOIN l2_arrays.sources s ON s.targets @> ARRAY[t.id]
    WHERE t.target = ANY(wanted)
$$;

CREATE FUNCTION l2_arrays.refs_from(p_kind text, p_source text, p_project text) RETURNS SETOF text
LANGUAGE sql STABLE AS $$
    SELECT t.target::text
    FROM l2_arrays.sources s
    CROSS JOIN LATERAL unnest(s.targets) u(id)
    JOIN l2_arrays.targets t ON t.id = u.id
    WHERE s.id = l2_arrays.source_key(p_kind, p_source, p_project)
$$;

CREATE VIEW l2_arrays.all_edges AS
SELECT s.source_project_id::text, s.source_kind, s.source_id::text, t.target::text
FROM l2_arrays.sources s
CROSS JOIN LATERAL unnest(s.targets) u(id)
JOIN l2_arrays.targets t ON t.id = u.id;
