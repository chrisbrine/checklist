-- CL-776: remove deleted events' reference rows once per statement, not once per row.
-- Deleting an Epic deletes its history events (up to 10,000) inside the 250 ms deletion
-- budget. The row trigger re-indexed each deleted event alone (four PL/pgSQL calls and
-- their index probes per row, 0.4-2 s for 10,000 events), so large Epics were refused.
-- events now keeps epic_ref_row for INSERT and UPDATE only. A statement trigger reads the
-- deleted rows from its transition table and, per source project, removes exactly what
-- index_epic_reference_source(kind, source, project, NULL) removes for each row: the
-- source's epic_incoming_refs rows, its epic_unproven_sources row and, while L3 is
-- maintained (070245 dual write), its epic_ref_sources row with its epic_ref_edges.
-- An event's source is its id and its project is its project_id (epic_reference_source_id).
-- Like epic_ref_lock, the statement trigger is on the partitioned parent: every event
-- writer goes through checklist.events, and partitions are only ever dropped whole.
SET LOCAL search_path TO checklist, pg_catalog;

-- Remove every reference row of the named event sources in one project scope (NULL: the
-- projectless scope). Each statement walks the unique (project, kind, source) index once
-- for the whole array; the NULL scope keeps its own statements so it seeks the IS NULL
-- prefix of the NULLS NOT DISTINCT indexes, as epic_ref_l0_delete does.
CREATE OR REPLACE FUNCTION epic_ref_forget_events(project entity_id, sources text[], l3 boolean)
RETURNS void LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
BEGIN
    IF project IS NULL THEN
        DELETE FROM epic_incoming_refs
        WHERE source_project_id IS NULL AND source_kind = 'event' AND source_id = ANY(sources);
        DELETE FROM epic_unproven_sources
        WHERE source_project_id IS NULL AND source_kind = 'event' AND source_id = ANY(sources);
        IF l3 THEN
            WITH dropped AS (
                DELETE FROM epic_ref_sources s
                WHERE s.source_project_id IS NULL AND s.source_kind = 'event' AND s.source_id = ANY(sources)
                RETURNING s.id)
            DELETE FROM epic_ref_edges e WHERE e.source = ANY(ARRAY(SELECT d.id FROM dropped d));
        END IF;
        RETURN;
    END IF;
    DELETE FROM epic_incoming_refs
    WHERE source_project_id = project AND source_kind = 'event' AND source_id = ANY(sources);
    DELETE FROM epic_unproven_sources
    WHERE source_project_id = project AND source_kind = 'event' AND source_id = ANY(sources);
    IF l3 THEN
        WITH dropped AS (
            DELETE FROM epic_ref_sources s
            WHERE s.source_project_id = project AND s.source_kind = 'event' AND s.source_id = ANY(sources)
            RETURNING s.id)
        DELETE FROM epic_ref_edges e WHERE e.source = ANY(ARRAY(SELECT d.id FROM dropped d));
    END IF;
END
$$;

-- AFTER DELETE ... FOR EACH STATEMENT on events, with the deleted rows as gone. A
-- statement that deletes nothing reads an empty transition table and changes nothing.
CREATE OR REPLACE FUNCTION forget_epic_reference_events() RETURNS trigger
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
DECLARE
    l3 boolean := epic_ref_l3_enabled();
    scope record;
BEGIN
    FOR scope IN
        SELECT g.project_id AS project, array_agg(g.id::text) AS sources FROM gone g GROUP BY g.project_id
    LOOP
        PERFORM epic_ref_forget_events(scope.project, scope.sources, l3);
    END LOOP;
    RETURN NULL;
END
$$;

-- Same name, function and arguments as before, without DELETE; the partitions' clones
-- follow the parent. The backfill still finds events through epic_ref_row.
DROP TRIGGER IF EXISTS epic_ref_row ON events;
CREATE TRIGGER epic_ref_row AFTER INSERT OR UPDATE ON events
    FOR EACH ROW EXECUTE FUNCTION maintain_epic_reference_row('event');
DROP TRIGGER IF EXISTS epic_ref_gone ON events;
CREATE TRIGGER epic_ref_gone AFTER DELETE ON events REFERENCING OLD TABLE AS gone
    FOR EACH STATEMENT EXECUTE FUNCTION forget_epic_reference_events();
