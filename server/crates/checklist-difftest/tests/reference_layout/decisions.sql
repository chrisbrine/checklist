-- CL-712 oracle: the reference predicates of the five proof consumers, written
-- once over a layout's refs_to. The loader replaces @schema@ with the layout and
-- @unproven@ with its unproven-source table. Consumer-specific exclusions (own
-- sources, journals, LIMIT) apply after these predicates and are unchanged.
CREATE FUNCTION @schema@.epic_delete_blocked(project text, epic text, history text[],
                                             OUT unproven boolean, OUT referenced boolean)
LANGUAGE sql STABLE AS $$
    -- checklist-store-projects/src/epics/delete.rs proven_references
    SELECT EXISTS (SELECT 1 FROM @unproven@),
           EXISTS (SELECT 1 FROM @schema@.refs_to(array_append(history, epic)) r
                   WHERE NOT (r.source_project_id IS NOT DISTINCT FROM project
                              AND ((r.source_kind = 'record' AND r.source_id = epic)
                                   OR (r.source_kind = 'event' AND r.source_id = ANY(history)))))
$$;

CREATE FUNCTION @schema@.history_candidates(project text, keys text[]) RETURNS SETOF text
LANGUAGE sql STABLE AS $$
    -- checklist-store-retention retention_records/history_candidates.sql
    SELECT r.source_id FROM @schema@.refs_to(keys) r
    WHERE r.source_kind = 'event' AND r.source_project_id = project
    UNION
    SELECT u.source_id::text FROM @unproven@ u
    WHERE u.source_kind = 'event' AND u.source_project_id = project
$$;

CREATE FUNCTION @schema@.purge_edges(keys text[]) RETURNS SETOF text
LANGUAGE sql STABLE AS $$
    -- checklist-store-retention retention_records/purge_edges.sql (indexed part)
    SELECT DISTINCT r.source_id || '|' || coalesce(r.source_project_id, '~') || '|' || r.target
    FROM @schema@.refs_to(keys) r WHERE r.source_kind = 'record'
$$;

CREATE FUNCTION @schema@.object_referrers(object_id text, object_key text) RETURNS SETOF text
LANGUAGE sql STABLE AS $$
    -- checklist-store-retention retention_records/objects.sql shared_reference
    SELECT DISTINCT coalesce(r.source_project_id, '~') || '|' || r.source_id
    FROM @schema@.refs_to(ARRAY[object_id, object_key]) r WHERE r.source_kind = 'record'
$$;

CREATE FUNCTION @schema@.media_unknown_sources(project text, selected text[]) RETURNS SETOF text
LANGUAGE sql STABLE AS $$
    -- checklist-store-media-decisions engine/deletion_edges.sql unknown_sources
    SELECT coalesce(r.source_project_id, '~') || '|' || r.source_id
    FROM @schema@.refs_to(selected) r WHERE r.source_kind = 'record'
    UNION
    SELECT coalesce(project, '~') || '|' || u.source_id FROM @unproven@ u
    WHERE u.source_kind = 'record' AND (u.source_project_id = project OR u.source_project_id IS NULL)
$$;

CREATE FUNCTION @schema@.decision_rows() RETURNS TABLE (consumer text, probe integer, result text)
LANGUAGE sql STABLE AS $$
    SELECT 'epic_delete', p.id, d.unproven::text || '/' || d.referenced::text
    FROM refproto.probes p
    CROSS JOIN LATERAL @schema@.epic_delete_blocked(p.project, p.keys[1], p.keys[2:]) d
    UNION ALL
    SELECT 'history', p.id, (SELECT string_agg(c, ',' ORDER BY c COLLATE "C")
                             FROM @schema@.history_candidates(p.project, p.keys) c)
    FROM refproto.probes p
    UNION ALL
    SELECT 'purge', p.id, (SELECT string_agg(c, ',' ORDER BY c COLLATE "C")
                           FROM @schema@.purge_edges(p.keys) c)
    FROM refproto.probes p
    UNION ALL
    SELECT 'object', p.id, (SELECT string_agg(c, ',' ORDER BY c COLLATE "C")
                            FROM @schema@.object_referrers(p.keys[1], coalesce(p.keys[2], p.keys[1])) c)
    FROM refproto.probes p
    UNION ALL
    SELECT 'media', p.id, (SELECT string_agg(c, ',' ORDER BY c COLLATE "C")
                           FROM @schema@.media_unknown_sources(p.project, p.keys) c)
    FROM refproto.probes p
$$;
