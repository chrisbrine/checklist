-- One newest-first probe per kind on events_kind_scope_idx (CL-690). Only that index
-- supplies the -seq order. $1 project.
SELECT COALESCE((SELECT max(e.seq) FROM unnest('{task,status,project}'::text[]) AS family(kind)
    CROSS JOIN LATERAL (SELECT seq FROM checklist.events WHERE project_id=$1
      AND entity_kind=family.kind AND entity_kind IS NOT NULL AND visibility='project'
      ORDER BY -seq LIMIT 1) e),0),
    event_window_epoch,extract(epoch from statement_timestamp())::bigint
FROM checklist.installation WHERE singleton
