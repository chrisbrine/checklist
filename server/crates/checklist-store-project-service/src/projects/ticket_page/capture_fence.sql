-- Newest event per covered project and installation-wide (CL-690): one probe each on
-- events_scope_newest_idx. Only that index supplies the -seq order, and the IS NULL
-- probe orders by project_id too because IS NULL fixes no sort key. $1 projects.
SELECT GREATEST(
    COALESCE((SELECT max(seq) FROM unnest($1::text[]) AS coverage(id)
        CROSS JOIN LATERAL (SELECT seq FROM checklist.events WHERE project_id=coverage.id
          ORDER BY -seq LIMIT 1) e),0),
    COALESCE((SELECT seq FROM checklist.events WHERE project_id IS NULL
      ORDER BY project_id,-seq LIMIT 1),0)),
    event_window_epoch,extract(epoch from statement_timestamp())::bigint,
    COALESCE(pg_collation_actual_version('checklist.ticket_search_default'::regcollation),'unknown')
FROM checklist.installation WHERE singleton
