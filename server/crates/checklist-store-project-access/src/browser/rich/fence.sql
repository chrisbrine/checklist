-- One newest-first probe per (project, kind) on events_kind_scope_idx, so NULL-kind
-- history is never scanned (CL-690). Only that index supplies the -seq order.
-- $1 projects, $2 entity kinds, $3 owner visibility, $4 agent families, $5 agent selector.
SELECT COALESCE((SELECT max(e.seq) FROM unnest($1::text[]) AS scope(project_id)
    CROSS JOIN unnest($2::text[]) AS family(kind)
    CROSS JOIN LATERAL (SELECT seq FROM checklist.events
      WHERE project_id=scope.project_id AND entity_kind=family.kind
        AND entity_kind IS NOT NULL AND (visibility='project' OR ($3 AND visibility='owner'))
      ORDER BY -seq LIMIT 1) e),0),
    event_window_epoch,extract(epoch FROM transaction_timestamp())::bigint,
    COALESCE((SELECT sum(revision)::text FROM checklist.agents_scope_revision
      WHERE project_id=ANY($1::text[]) AND family=ANY($4::text[])
        AND ($5::text IS NULL OR selector=$5 OR family='computers')),'0')
FROM checklist.installation WHERE singleton
