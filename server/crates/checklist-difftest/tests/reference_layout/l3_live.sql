-- CL-769: the production L3 layout (migrations 070243-070247), which the production
-- trigger and the importer maintain themselves, behind the oracle's layout interface.
CREATE SCHEMA l3_live;

CREATE FUNCTION l3_live.refs_to(wanted text[])
RETURNS TABLE (source_project_id text, source_kind text, source_id text, target text)
LANGUAGE sql STABLE AS $$
    SELECT s.source_project_id::text, s.source_kind::text, s.source_id::text, t.target::text
    FROM checklist.epic_ref_targets t
    JOIN checklist.epic_ref_edges e ON e.target = t.id
    JOIN checklist.epic_ref_sources s ON s.id = e.source
    WHERE t.target = ANY(wanted)
    UNION ALL
    SELECT s.source_project_id::text, s.source_kind::text, s.source_id::text, t.target::text
    FROM checklist.epic_ref_targets t
    JOIN checklist.epic_ref_shape_keys k ON k.target = t.id
    JOIN checklist.epic_ref_sources s ON s.shape = k.shape
    WHERE t.target = ANY(wanted)
$$;

CREATE FUNCTION l3_live.refs_from(p_kind text, p_source text, p_project text) RETURNS SETOF text
LANGUAGE sql STABLE AS $$
    SELECT checklist.epic_ref_l3_targets(s.id) FROM checklist.epic_ref_source(p_kind, p_source, p_project) s
$$;

CREATE VIEW l3_live.all_edges AS
SELECT s.source_project_id::text, s.source_kind::text, s.source_id::text, t.target::text
FROM checklist.epic_ref_edges e
JOIN checklist.epic_ref_sources s ON s.id = e.source
JOIN checklist.epic_ref_targets t ON t.id = e.target
UNION ALL
SELECT s.source_project_id::text, s.source_kind::text, s.source_id::text, t.target::text
FROM checklist.epic_ref_sources s
JOIN checklist.epic_ref_shape_keys k ON k.shape = s.shape
JOIN checklist.epic_ref_targets t ON t.id = k.target;
