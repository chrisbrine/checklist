-- CL-712: the current layout (checklist.epic_incoming_refs) behind the same
-- interface as the compact prototypes, for the oracle and the benchmark.
CREATE SCHEMA l0_current;

CREATE FUNCTION l0_current.refs_to(wanted text[])
RETURNS TABLE (source_project_id text, source_kind text, source_id text, target text)
LANGUAGE sql STABLE AS $$
    SELECT e.source_project_id::text, e.source_kind::text, e.source_id::text, e.target::text
    FROM checklist.epic_incoming_refs e
    WHERE e.target = ANY(wanted)
$$;

CREATE FUNCTION l0_current.refs_from(p_kind text, p_source text, p_project text) RETURNS SETOF text
LANGUAGE sql STABLE AS $$
    SELECT e.target::text FROM checklist.epic_incoming_refs e
    WHERE e.source_project_id = p_project AND e.source_kind = p_kind AND e.source_id = p_source
    UNION ALL
    SELECT e.target::text FROM checklist.epic_incoming_refs e
    WHERE p_project IS NULL AND e.source_project_id IS NULL AND e.source_kind = p_kind AND e.source_id = p_source
$$;

CREATE VIEW l0_current.all_edges AS
SELECT e.source_project_id::text, e.source_kind::text, e.source_id::text, e.target::text
FROM checklist.epic_incoming_refs e;
