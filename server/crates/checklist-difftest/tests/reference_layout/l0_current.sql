-- CL-712 / CL-803: independent flat shadow oracle behind the same interface as the
-- compact prototypes and production L3, maintained by refproto.maintain_row().
CREATE SCHEMA l0_current;

CREATE TABLE l0_current.refs (
    source_kind text COLLATE "C" NOT NULL CHECK (source_kind IN ('record', 'event')),
    source_id text COLLATE "C" NOT NULL,
    source_project_id text COLLATE "C",
    target text COLLATE "C" NOT NULL,
    UNIQUE NULLS NOT DISTINCT (source_project_id, source_kind, source_id, target)
);
CREATE INDEX refs_target_idx ON l0_current.refs (target, source_kind, source_id);

CREATE FUNCTION l0_current.apply(p_kind text, p_source text, p_project text, keys text[], vals text[])
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    tokens text[];
BEGIN
    IF p_project IS NULL THEN
        DELETE FROM l0_current.refs
        WHERE source_project_id IS NULL AND source_kind = p_kind AND source_id = p_source;
    ELSE
        DELETE FROM l0_current.refs
        WHERE source_project_id = p_project AND source_kind = p_kind AND source_id = p_source;
    END IF;
    tokens := ARRAY(SELECT k COLLATE "C" FROM unnest(keys) k UNION SELECT v COLLATE "C" FROM unnest(vals) v);
    IF cardinality(tokens) > 0 THEN
        INSERT INTO l0_current.refs (source_kind, source_id, source_project_id, target)
        SELECT p_kind, p_source, p_project, unnest(tokens);
    END IF;
END
$$;

CREATE FUNCTION l0_current.refs_to(wanted text[])
RETURNS TABLE (source_project_id text, source_kind text, source_id text, target text)
LANGUAGE sql STABLE AS $$
    SELECT e.source_project_id::text, e.source_kind::text, e.source_id::text, e.target::text
    FROM (SELECT w COLLATE "C" AS t FROM unnest(wanted) w OFFSET 0) q
    CROSS JOIN LATERAL (
        SELECT r.source_project_id, r.source_kind, r.source_id, r.target
        FROM l0_current.refs r WHERE r.target = q.t
    ) e
$$;

CREATE FUNCTION l0_current.refs_from(p_kind text, p_source text, p_project text) RETURNS SETOF text
LANGUAGE sql STABLE AS $$
    SELECT e.target::text FROM l0_current.refs e
    WHERE e.source_project_id = p_project AND e.source_kind = p_kind AND e.source_id = p_source
    UNION ALL
    SELECT e.target::text FROM l0_current.refs e
    WHERE p_project IS NULL AND e.source_project_id IS NULL AND e.source_kind = p_kind AND e.source_id = p_source
$$;

CREATE VIEW l0_current.all_edges AS
SELECT e.source_project_id::text, e.source_kind::text, e.source_id::text, e.target::text
FROM l0_current.refs e;
